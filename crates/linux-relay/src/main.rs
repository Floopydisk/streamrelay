mod aggregator;
mod forwarder;
mod receiver;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Parser;
use serde::Deserialize;
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use crate::aggregator::{AggregatorConfig, StreamAggregator};
use crate::forwarder::{ForwarderConfig, ForwarderPool, TargetConfig};
use crate::receiver::MultiPathReceiver;

#[derive(Debug, Parser)]
#[command(
    name = "stream-bond-relay",
    about = "Terminal-only multi-path UDP stream bonding relay for Amazon Linux / OCI"
)]
struct Cli {
    /// Path to the relay TOML configuration file
    #[arg(short, long, default_value = "config/linux-relay.toml")]
    config: PathBuf,

    /// Optional override for the UDP ingress bind address (e.g. 0.0.0.0:41000)
    #[arg(long)]
    bind: Option<String>,

    /// Validate configuration and exit
    #[arg(long)]
    validate_config: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RelayConfig {
    pub ingress: IngressConfig,
    pub reorder: ReorderSection,
    #[serde(default)]
    pub targets: Vec<TargetConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IngressConfig {
    pub bind_addr: String,
    #[serde(default = "default_sock_buf")]
    pub socket_recv_buffer_bytes: usize,
    #[serde(default = "default_sock_buf")]
    pub socket_send_buffer_bytes: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ReorderSection {
    #[serde(default = "default_max_window")]
    pub max_window: usize,
    #[serde(default = "default_max_jitter_ms")]
    pub max_jitter_delay_ms: u64,
    #[serde(default = "default_metrics_interval")]
    pub metrics_interval_secs: u64,
}

fn default_sock_buf() -> usize {
    8 * 1024 * 1024
}
fn default_max_window() -> usize {
    2048
}
fn default_max_jitter_ms() -> u64 {
    60
}
fn default_metrics_interval() -> u64 {
    10
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .compact()
        .init();

    let cli = Cli::parse();
    let raw = std::fs::read_to_string(&cli.config)
        .with_context(|| format!("failed to read relay config {}", cli.config.display()))?;
    let mut config: RelayConfig = toml::from_str(&raw)
        .with_context(|| format!("failed to parse relay config {}", cli.config.display()))?;

    if let Some(bind) = cli.bind {
        config.ingress.bind_addr = bind;
    }

    if cli.validate_config {
        info!(
            bind = %config.ingress.bind_addr,
            targets = config.targets.len(),
            "relay configuration is valid"
        );
        return Ok(());
    }

    info!(
        bind = %config.ingress.bind_addr,
        targets = config.targets.len(),
        max_window = config.reorder.max_window,
        max_jitter_ms = config.reorder.max_jitter_delay_ms,
        "starting stream-bond cloud relay"
    );

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (ingress_tx, ingress_rx) = mpsc::channel(8192);

    let forwarders = Arc::new(
        ForwarderPool::new(ForwarderConfig {
            targets: config.targets.clone(),
        })
        .await?,
    );

    let receiver = MultiPathReceiver::bind(
        &config.ingress.bind_addr,
        config.ingress.socket_recv_buffer_bytes,
        config.ingress.socket_send_buffer_bytes,
    )
    .await?;

    let aggregator = StreamAggregator::new(
        AggregatorConfig {
            max_window: config.reorder.max_window,
            max_jitter_delay_ms: config.reorder.max_jitter_delay_ms,
            metrics_interval_secs: config.reorder.metrics_interval_secs,
        },
        forwarders,
    );

    let mut rx_shutdown = shutdown_rx.clone();
    let recv_task = tokio::spawn(async move {
        if let Err(err) = receiver.run(ingress_tx, &mut rx_shutdown).await {
            warn!("receiver exited with error: {err:#}");
        }
    });

    let mut agg_shutdown = shutdown_rx.clone();
    let agg_task = tokio::spawn(async move {
        aggregator.run(ingress_rx, &mut agg_shutdown).await;
    });

    wait_for_shutdown_signal().await;
    info!("shutdown signal received — draining stream-bond relay");
    let _ = shutdown_tx.send(true);

    let _ = recv_task.await;
    let _ = agg_task.await;
    info!("stream-bond relay stopped cleanly");
    Ok(())
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm =
            signal(SignalKind::terminate()).expect("failed to register SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
