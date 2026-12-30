use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Parser;
use linux_relay::{LiveRelayController, RelayConfig, start_relay_with_config_path};
use tokio::sync::watch;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "stream-bond-relay",
    version,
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
            auth_enabled = !config.ingress.auth_token.is_empty(),
            "relay configuration is valid"
        );
        return Ok(());
    }

    info!(
        bind = %config.ingress.bind_addr,
        targets = config.targets.len(),
        auth_enabled = !config.ingress.auth_token.is_empty(),
        max_window = config.reorder.max_window,
        max_jitter_ms = config.reorder.max_jitter_delay_ms,
        "starting stream-bond cloud relay"
    );

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let running =
        start_relay_with_config_path(config, Some(cli.config.clone()), shutdown_rx).await?;
    info!(local_addr = %running.local_addr, "stream-bond cloud relay active (remote hot-reload armed)");

    wait_for_signals(Arc::clone(&running.controller)).await;
    info!("shutdown signal received — draining stream-bond relay");
    let _ = shutdown_tx.send(true);
    let _ = running.join_handle.await;
    info!("stream-bond relay stopped cleanly");
    Ok(())
}

async fn wait_for_signals(controller: Arc<LiveRelayController>) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm =
            signal(SignalKind::terminate()).expect("failed to register SIGTERM handler");
        let mut sighup = signal(SignalKind::hangup()).expect("failed to register SIGHUP handler");
        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => break,
                _ = sigterm.recv() => break,
                _ = sighup.recv() => {
                    if let Err(err) = controller.reload_from_disk() {
                        tracing::warn!("SIGHUP reload failed (keeping existing config): {err:#}");
                    }
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = controller;
        let _ = tokio::signal::ctrl_c().await;
    }
}
