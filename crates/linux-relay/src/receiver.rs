use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use bytes::Bytes;
use proto::{
    ADMIN_STREAM_ID, Packet, PacketFlags, PacketHeader, ProbePayload, TrafficTier,
    decode_packet_auth, decode_probe_payload, encode_packet_auth, encode_probe_payload,
};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use crate::aggregator::ReturnRouteTable;

/// Decoded inbound data/control packet tagged with the source WAN socket address.
#[derive(Debug)]
pub struct InboundDatagram {
    pub src_addr: SocketAddr,
    pub packet: Packet,
}

/// Authenticated remote management request received from `win-agent`.
#[derive(Debug)]
pub struct AdminDatagram {
    pub src_addr: SocketAddr,
    pub wan_id: u16,
    pub payload: Bytes,
}

/// Multi-path UDP ingress receiver that authenticates every packet, answers end-to-end health
/// probes immediately, dispatches remote admin RPCs, and feeds data frames to the aggregator.
pub struct MultiPathReceiver {
    socket: Arc<UdpSocket>,
    auth_key: Arc<[u8]>,
    return_routes: Option<Arc<ReturnRouteTable>>,
}

impl MultiPathReceiver {
    pub async fn bind(
        bind_addr: &str,
        recv_buf: usize,
        send_buf: usize,
        auth_key: Arc<[u8]>,
    ) -> Result<Self> {
        let addr: SocketAddr = bind_addr
            .parse()
            .with_context(|| format!("invalid UDP bind address '{bind_addr}'"))?;
        let domain = if addr.is_ipv4() {
            Domain::IPV4
        } else {
            Domain::IPV6
        };
        let raw = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))
            .context("failed to create UDP socket")?;
        raw.set_reuse_address(true).ok();
        raw.set_recv_buffer_size(recv_buf).ok();
        raw.set_send_buffer_size(send_buf).ok();
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawSocket;
            use windows_sys::Win32::Networking::WinSock::WSAIoctl;
            const SIO_UDP_CONNRESET: u32 = 0x9800_000C;
            let enable: u32 = 0;
            let mut bytes_returned: u32 = 0;
            unsafe {
                let _ = WSAIoctl(
                    raw.as_raw_socket() as usize,
                    SIO_UDP_CONNRESET,
                    (&enable as *const u32).cast(),
                    std::mem::size_of::<u32>() as u32,
                    std::ptr::null_mut(),
                    0,
                    &mut bytes_returned,
                    std::ptr::null_mut(),
                    None,
                );
            }
        }
        raw.set_nonblocking(true)
            .context("failed to mark UDP socket nonblocking")?;
        raw.bind(&addr.into())
            .with_context(|| format!("failed to bind UDP ingress on {addr}"))?;

        let std_sock: std::net::UdpSocket = raw.into();
        let socket = Arc::new(UdpSocket::from_std(std_sock)?);
        info!(local_addr = %socket.local_addr()?, "multi-path UDP ingress listening");
        Ok(Self {
            socket,
            auth_key,
            return_routes: None,
        })
    }

    pub fn with_return_routes(mut self, return_routes: Arc<ReturnRouteTable>) -> Self {
        self.return_routes = Some(return_routes);
        self
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.socket.local_addr()?)
    }

    pub fn shared_socket(&self) -> Arc<UdpSocket> {
        Arc::clone(&self.socket)
    }

    pub async fn run(
        self,
        tx: mpsc::Sender<InboundDatagram>,
        admin_tx: mpsc::Sender<AdminDatagram>,
        shutdown: &mut watch::Receiver<bool>,
    ) -> Result<()> {
        let mut buf = vec![0u8; 9000];
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                res = self.socket.recv_from(&mut buf) => {
                    let (len, src) = match res {
                        Ok(v) => v,
                        Err(err) => {
                            if err.kind() == std::io::ErrorKind::ConnectionReset {
                                debug!("ignoring UDP WSAECONNRESET (disconnected peer ICMP): {err}");
                            } else {
                                warn!("UDP recv_from error: {err}");
                            }
                            continue;
                        }
                    };
                    let rx_us = now_unix_us();
                    let packet = match decode_packet_auth(&buf[..len], &self.auth_key) {
                        Ok(p) => p,
                        Err(err) => {
                            debug!(%src, "dropped malformed or unauthenticated packet: {err}");
                            continue;
                        }
                    };

                    if packet.header.flags.contains(PacketFlags::PROBE) {
                        self.handle_probe(&packet, src, rx_us).await;
                        continue;
                    }

                    if packet.header.stream_id == ADMIN_STREAM_ID
                        && packet.header.flags.contains(PacketFlags::CONTROL)
                    {
                        let _ = admin_tx.try_send(AdminDatagram {
                            src_addr: src,
                            wan_id: packet.header.wan_id,
                            payload: packet.payload,
                        });
                        continue;
                    }

                    if packet.header.flags.contains(PacketFlags::DATA)
                        || packet.header.flags.contains(PacketFlags::STREAM_RESET)
                    {
                        if tx.try_send(InboundDatagram { src_addr: src, packet }).is_err() {
                            warn!(%src, "aggregator ingress channel saturated; dropping frame");
                        }
                    }
                }
            }
        }
        Ok(())
    }

    async fn handle_probe(&self, packet: &Packet, src: SocketAddr, rx_us: u64) {
        if let Some(ref routes) = self.return_routes {
            routes.observe_wan_addr(packet.header.wan_id, src, Instant::now());
        }
        let Ok(probe) = decode_probe_payload(&packet.payload) else {
            debug!(%src, "malformed probe payload");
            return;
        };
        let ack_payload = encode_probe_payload(&ProbePayload {
            probe_id: probe.probe_id,
            client_tx_us: probe.client_tx_us,
            relay_rx_us: rx_us,
            relay_tx_us: now_unix_us(),
        });
        let ack_hdr = PacketHeader::new(
            PacketFlags::new(PacketFlags::PROBE_ACK | PacketFlags::CONTROL),
            TrafficTier::Tier1Broadcast,
            packet.header.stream_id,
            packet.header.wan_id,
            packet.header.seq_no,
            now_unix_us(),
            ack_payload.len() as u16,
        );
        if let Ok(wire) = encode_packet_auth(&ack_hdr, &ack_payload, &self.auth_key) {
            if let Err(err) = self.socket.send_to(&wire, src).await {
                debug!(%src, "failed to send probe ACK: {err}");
            }
        }
    }
}

pub fn now_unix_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
}
