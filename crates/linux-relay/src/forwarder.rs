use std::collections::HashMap;
use std::time::Duration;

use anyhow::Result;
use bytes::Bytes;
use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ForwardProtocol {
    Udp,
    Tcp,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TargetConfig {
    pub stream_id: u32,
    pub name: String,
    pub protocol: ForwardProtocol,
    pub remote_addr: String,
    #[serde(default = "default_backoff_ms")]
    pub reconnect_backoff_ms: u64,
}

fn default_backoff_ms() -> u64 {
    500
}

#[derive(Debug, Clone)]
pub struct ForwarderConfig {
    pub targets: Vec<TargetConfig>,
}

/// Manages persistent outbound stream forwarders toward Castr (SRT/UDP/RTMP) and
/// dedicated broadcast audio endpoints (Mixlr / SAM) keyed by `stream_id`.
pub struct ForwarderPool {
    senders: HashMap<u32, mpsc::Sender<Bytes>>,
}

impl ForwarderPool {
    pub async fn new(config: ForwarderConfig) -> Result<Self> {
        let mut senders = HashMap::new();
        for target in config.targets {
            let (tx, rx) = mpsc::channel::<Bytes>(4096);
            let stream_id = target.stream_id;
            match target.protocol {
                ForwardProtocol::Udp => {
                    tokio::spawn(run_udp_forwarder(target, rx));
                }
                ForwardProtocol::Tcp => {
                    tokio::spawn(run_tcp_forwarder(target, rx));
                }
            }
            senders.insert(stream_id, tx);
        }
        Ok(Self { senders })
    }

    pub async fn forward(&self, stream_id: u32, payload: Bytes) {
        if let Some(tx) = self.senders.get(&stream_id) {
            if tx.try_send(payload).is_err() {
                warn!(stream_id, "outbound forwarder queue full; dropping frame");
            }
        } else {
            debug!(stream_id, "no configured outbound target for stream_id");
        }
    }
}

async fn run_udp_forwarder(target: TargetConfig, mut rx: mpsc::Receiver<Bytes>) {
    let sock = match UdpSocket::bind("0.0.0.0:0").await {
        Ok(s) => s,
        Err(err) => {
            warn!(target = %target.name, "failed to bind outbound UDP forwarder: {err}");
            return;
        }
    };
    info!(
        stream_id = target.stream_id,
        target = %target.name,
        remote = %target.remote_addr,
        "UDP/SRT outbound forwarder ready"
    );

    while let Some(payload) = rx.recv().await {
        if let Err(err) = sock.send_to(&payload, &target.remote_addr).await {
            debug!(
                stream_id = target.stream_id,
                remote = %target.remote_addr,
                "UDP send error: {err}"
            );
        }
    }
}

async fn run_tcp_forwarder(target: TargetConfig, mut rx: mpsc::Receiver<Bytes>) {
    let backoff = Duration::from_millis(target.reconnect_backoff_ms.max(100));
    let mut stream: Option<TcpStream> = None;

    info!(
        stream_id = target.stream_id,
        target = %target.name,
        remote = %target.remote_addr,
        "TCP/RTMP persistent outbound forwarder ready"
    );

    while let Some(payload) = rx.recv().await {
        if stream.is_none() {
            match TcpStream::connect(&target.remote_addr).await {
                Ok(s) => {
                    let _ = s.set_nodelay(true);
                    info!(
                        stream_id = target.stream_id,
                        remote = %target.remote_addr,
                        "connected persistent TCP outbound session"
                    );
                    stream = Some(s);
                }
                Err(err) => {
                    debug!(
                        stream_id = target.stream_id,
                        remote = %target.remote_addr,
                        "TCP connect failed ({err}); retrying after backoff"
                    );
                    tokio::time::sleep(backoff).await;
                    continue;
                }
            }
        }

        if let Some(s) = stream.as_mut() {
            if let Err(err) = s.write_all(&payload).await {
                warn!(
                    stream_id = target.stream_id,
                    remote = %target.remote_addr,
                    "TCP outbound write failed ({err}); will reconnect seamlessly"
                );
                stream = None;
            }
        }
    }
}
