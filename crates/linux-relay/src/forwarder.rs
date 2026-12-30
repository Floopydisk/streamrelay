use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Result;
use bytes::Bytes;
use proto::{MAX_PAYLOAD_LEN, PacketFlags, PacketHeader, TrafficTier, encode_packet};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use crate::aggregator::ReturnRouteTable;
use crate::receiver::now_unix_us;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ForwardProtocol {
    Udp,
    Tcp,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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

/// Manages persistent bidirectional outbound stream forwarders toward Castr (SRT/UDP/RTMP)
/// and dedicated broadcast audio endpoints (Mixlr / SAM) keyed by `stream_id`.
pub struct ForwarderPool {
    senders: HashMap<u32, mpsc::Sender<Bytes>>,
}

impl ForwarderPool {
    pub async fn new(
        config: ForwarderConfig,
        ingress_socket: Arc<UdpSocket>,
        return_routes: Arc<ReturnRouteTable>,
        shutdown: watch::Receiver<bool>,
    ) -> Result<Self> {
        let mut senders = HashMap::new();
        for target in config.targets {
            let (tx, rx) = mpsc::channel::<Bytes>(4096);
            let stream_id = target.stream_id;
            let sock = Arc::clone(&ingress_socket);
            let routes = Arc::clone(&return_routes);
            let sd = shutdown.clone();
            match target.protocol {
                ForwardProtocol::Udp => {
                    tokio::spawn(run_udp_forwarder(target, rx, sock, routes, sd));
                }
                ForwardProtocol::Tcp => {
                    tokio::spawn(run_tcp_forwarder(target, rx, sock, routes, sd));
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

async fn send_return_bytes(
    ingress_socket: &UdpSocket,
    return_routes: &ReturnRouteTable,
    stream_id: u32,
    return_seq: &AtomicU64,
    data: &[u8],
) {
    let targets = return_routes.return_targets(stream_id);
    if targets.is_empty() {
        return;
    }

    for chunk in data.chunks(MAX_PAYLOAD_LEN) {
        let seq_no = return_seq.fetch_add(1, Ordering::Relaxed);
        for (idx, (wan_id, dest_addr)) in targets.iter().enumerate() {
            let mut flags = PacketFlags::new(PacketFlags::DATA | PacketFlags::RETURN_PATH);
            if idx > 0 {
                flags = flags.with(PacketFlags::DUPLICATE);
            }
            let hdr = PacketHeader::new(
                flags,
                TrafficTier::Tier1Broadcast,
                stream_id,
                *wan_id,
                seq_no,
                now_unix_us(),
                chunk.len() as u16,
            );
            if let Ok(wire) = encode_packet(&hdr, chunk) {
                let _ = ingress_socket.send_to(&wire, dest_addr).await;
            }
        }
    }
}

async fn run_udp_forwarder(
    target: TargetConfig,
    mut rx: mpsc::Receiver<Bytes>,
    ingress_socket: Arc<UdpSocket>,
    return_routes: Arc<ReturnRouteTable>,
    mut shutdown: watch::Receiver<bool>,
) {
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
        "bidirectional UDP/SRT outbound forwarder ready"
    );

    let return_seq = AtomicU64::new(1);
    let mut recv_buf = vec![0u8; 4096];

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
            maybe_payload = rx.recv() => {
                let Some(payload) = maybe_payload else {
                    break;
                };
                if let Err(err) = sock.send_to(&payload, &target.remote_addr).await {
                    debug!(
                        stream_id = target.stream_id,
                        remote = %target.remote_addr,
                        "UDP send error: {err}"
                    );
                }
            }
            res = sock.recv_from(&mut recv_buf) => {
                if let Ok((n, _src)) = res {
                    if n > 0 {
                        send_return_bytes(
                            &ingress_socket,
                            &return_routes,
                            target.stream_id,
                            &return_seq,
                            &recv_buf[..n],
                        ).await;
                    }
                }
            }
        }
    }
}

async fn run_tcp_forwarder(
    target: TargetConfig,
    mut rx: mpsc::Receiver<Bytes>,
    ingress_socket: Arc<UdpSocket>,
    return_routes: Arc<ReturnRouteTable>,
    mut shutdown: watch::Receiver<bool>,
) {
    let backoff = Duration::from_millis(target.reconnect_backoff_ms.max(100));
    let return_seq = Arc::new(AtomicU64::new(1));

    info!(
        stream_id = target.stream_id,
        target = %target.name,
        remote = %target.remote_addr,
        "bidirectional TCP/RTMP persistent outbound forwarder ready"
    );

    let mut active_writer: Option<tokio::net::tcp::OwnedWriteHalf> = None;
    let mut active_reader_task: Option<tokio::task::JoinHandle<()>> = None;

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
            maybe_payload = rx.recv() => {
                let Some(payload) = maybe_payload else {
                    break;
                };

                if active_writer.is_none() {
                    match TcpStream::connect(&target.remote_addr).await {
                        Ok(stream) => {
                            let _ = stream.set_nodelay(true);
                            info!(
                                stream_id = target.stream_id,
                                remote = %target.remote_addr,
                                "connected persistent bidirectional TCP outbound session"
                            );
                            let (mut rd, wr) = stream.into_split();
                            let sock = Arc::clone(&ingress_socket);
                            let routes = Arc::clone(&return_routes);
                            let seq = Arc::clone(&return_seq);
                            let sid = target.stream_id;
                            let mut sd_rd = shutdown.clone();
                            let reader = tokio::spawn(async move {
                                let mut buf = vec![0u8; 4096];
                                loop {
                                    tokio::select! {
                                        _ = sd_rd.changed() => {
                                            if *sd_rd.borrow() { break; }
                                        }
                                        res = rd.read(&mut buf) => {
                                            match res {
                                                Ok(0) | Err(_) => break,
                                                Ok(n) => {
                                                    send_return_bytes(&sock, &routes, sid, &seq, &buf[..n]).await;
                                                }
                                            }
                                        }
                                    }
                                }
                            });
                            active_writer = Some(wr);
                            active_reader_task = Some(reader);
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

                if let Some(wr) = active_writer.as_mut() {
                    if let Err(err) = wr.write_all(&payload).await {
                        warn!(
                            stream_id = target.stream_id,
                            remote = %target.remote_addr,
                            "TCP outbound write failed ({err}); will reconnect seamlessly"
                        );
                        active_writer = None;
                        if let Some(h) = active_reader_task.take() {
                            h.abort();
                        }
                    }
                }
            }
        }
    }

    if let Some(h) = active_reader_task.take() {
        h.abort();
    }
}
