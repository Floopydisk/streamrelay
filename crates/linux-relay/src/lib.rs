pub mod aggregator;
pub mod forwarder;
pub mod receiver;

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

use crate::aggregator::{AggregatorConfig, ReturnRouteTable, StreamAggregator};
use crate::forwarder::{ForwarderConfig, ForwarderPool, TargetConfig};
use crate::receiver::MultiPathReceiver;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayConfig {
    pub ingress: IngressConfig,
    pub reorder: ReorderSection,
    #[serde(default)]
    pub targets: Vec<TargetConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngressConfig {
    pub bind_addr: String,
    #[serde(default = "default_sock_buf")]
    pub socket_recv_buffer_bytes: usize,
    #[serde(default = "default_sock_buf")]
    pub socket_send_buffer_bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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

/// Handle to a running relay instance (useful for both CLI daemon and end-to-end tests).
pub struct RunningRelay {
    pub local_addr: SocketAddr,
    pub join_handle: tokio::task::JoinHandle<()>,
}

/// Starts the full bidirectional multi-path cloud relay and returns its bound UDP address
/// and completion handle.
pub async fn start_relay(
    config: RelayConfig,
    shutdown_rx: watch::Receiver<bool>,
) -> Result<RunningRelay> {
    let receiver = MultiPathReceiver::bind(
        &config.ingress.bind_addr,
        config.ingress.socket_recv_buffer_bytes,
        config.ingress.socket_send_buffer_bytes,
    )
    .await?;
    let local_addr = receiver.local_addr()?;
    let ingress_socket = receiver.shared_socket();

    let return_routes = Arc::new(ReturnRouteTable::default());
    let (ingress_tx, ingress_rx) = mpsc::channel(8192);

    let forwarders = Arc::new(
        ForwarderPool::new(
            ForwarderConfig {
                targets: config.targets.clone(),
            },
            ingress_socket,
            Arc::clone(&return_routes),
            shutdown_rx.clone(),
        )
        .await?,
    );

    let aggregator = StreamAggregator::new(
        AggregatorConfig {
            max_window: config.reorder.max_window,
            max_jitter_delay_ms: config.reorder.max_jitter_delay_ms,
            metrics_interval_secs: config.reorder.metrics_interval_secs,
        },
        forwarders,
        return_routes,
    );

    let mut rx_shutdown = shutdown_rx.clone();
    let recv_task = tokio::spawn(async move {
        if let Err(err) = receiver.run(ingress_tx, &mut rx_shutdown).await {
            warn!("receiver exited with error: {err:#}");
        }
    });

    let mut agg_shutdown = shutdown_rx;
    let agg_task = tokio::spawn(async move {
        aggregator.run(ingress_rx, &mut agg_shutdown).await;
    });

    let join_handle = tokio::spawn(async move {
        let _ = recv_task.await;
        let _ = agg_task.await;
        info!("stream-bond relay tasks stopped cleanly");
    });

    Ok(RunningRelay {
        local_addr,
        join_handle,
    })
}
