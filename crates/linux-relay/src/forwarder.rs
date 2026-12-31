use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use bytes::Bytes;
use proto::{MAX_PAYLOAD_LEN, PacketFlags, PacketHeader, TrafficTier, encode_packet_auth};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

enum ForwarderMsg {
    Data(Bytes),
    ResetSession,
}

struct ManagedForwarder {
    config: TargetConfig,
    tx: mpsc::Sender<ForwarderMsg>,
    shutdown_tx: watch::Sender<bool>,
    bytes_out: Arc<AtomicU64>,
    bytes_in: Arc<AtomicU64>,
}

/// Dynamic, zero-restart pool of bidirectional outbound stream forwarders toward Castr
/// (SRT/UDP/RTMP) and dedicated broadcast audio endpoints (Mixlr / SAM) keyed by `stream_id`.
pub struct ForwarderPool {
    ingress_socket: Arc<UdpSocket>,
    return_routes: Arc<ReturnRouteTable>,
    auth_key: Arc<[u8]>,
    global_shutdown: watch::Receiver<bool>,
    entries: RwLock<HashMap<u32, ManagedForwarder>>,
}

impl ForwarderPool {
    pub async fn new(
        config: ForwarderConfig,
        ingress_socket: Arc<UdpSocket>,
        return_routes: Arc<ReturnRouteTable>,
        auth_key: Arc<[u8]>,
        global_shutdown: watch::Receiver<bool>,
    ) -> Result<Self> {
        let pool = Self {
            ingress_socket,
            return_routes,
            auth_key,
            global_shutdown,
            entries: RwLock::new(HashMap::new()),
        };
        pool.reconcile_targets(&config.targets);
        Ok(pool)
    }

    /// Reconciles outbound forwarders in place: untouched streams stay live without interruption.
    pub fn reconcile_targets(&self, targets: &[TargetConfig]) {
        let desired: HashMap<u32, &TargetConfig> =
            targets.iter().map(|t| (t.stream_id, t)).collect();
        let Ok(mut map) = self.entries.write() else {
            return;
        };

        let existing_ids: Vec<u32> = map.keys().copied().collect();
        for sid in existing_ids {
            let needs_stop = match desired.get(&sid) {
                None => true,
                Some(cfg) => map.get(&sid).is_some_and(|m| m.config != **cfg),
            };
            if needs_stop {
                if let Some(old) = map.remove(&sid) {
                    let _ = old.shutdown_tx.send(true);
                }
            }
        }

        for target in targets {
            if !map.contains_key(&target.stream_id) {
                let managed = self.spawn_managed(target.clone());
                map.insert(target.stream_id, managed);
            }
        }
    }

    pub fn upsert_target(&self, target: TargetConfig) {
        let Ok(mut map) = self.entries.write() else {
            return;
        };
        if let Some(existing) = map.get(&target.stream_id) {
            if existing.config == target {
                return;
            }
        }
        if let Some(old) = map.remove(&target.stream_id) {
            let _ = old.shutdown_tx.send(true);
        }
        let managed = self.spawn_managed(target.clone());
        map.insert(target.stream_id, managed);
    }

    pub fn remove_target(&self, stream_id: u32) {
        if let Ok(mut map) = self.entries.write() {
            if let Some(old) = map.remove(&stream_id) {
                let _ = old.shutdown_tx.send(true);
            }
        }
    }

    pub fn stats_for(&self, stream_id: u32) -> (u64, u64) {
        let Ok(map) = self.entries.read() else {
            return (0, 0);
        };
        map.get(&stream_id)
            .map(|m| {
                (
                    m.bytes_out.load(Ordering::Relaxed),
                    m.bytes_in.load(Ordering::Relaxed),
                )
            })
            .unwrap_or((0, 0))
    }

    pub async fn forward(&self, stream_id: u32, payload: Bytes) {
        let tx = {
            let Ok(map) = self.entries.read() else {
                return;
            };
            map.get(&stream_id).map(|m| m.tx.clone())
        };
        if let Some(tx) = tx {
            if tx.try_send(ForwarderMsg::Data(payload)).is_err() {
                warn!(stream_id, "outbound forwarder queue full; dropping frame");
            }
        } else {
            debug!(stream_id, "no configured outbound target for stream_id");
        }
    }

    /// Resets the upstream transport session for `stream_id` (invoked on client `STREAM_RESET`
    /// so reconnecting RTMP/SRT encoders start on a clean upstream socket without stale state).
    pub async fn reset_stream(&self, stream_id: u32) {
        let tx = {
            let Ok(map) = self.entries.read() else {
                return;
            };
            map.get(&stream_id).map(|m| m.tx.clone())
        };
        if let Some(tx) = tx {
            let _ = tx.try_send(ForwarderMsg::ResetSession);
        }
    }

    fn spawn_managed(&self, target: TargetConfig) -> ManagedForwarder {
        let (tx, rx) = mpsc::channel::<ForwarderMsg>(4096);
        let (local_sd_tx, local_sd_rx) = watch::channel(false);
        let bytes_out = Arc::new(AtomicU64::new(0));
        let bytes_in = Arc::new(AtomicU64::new(0));

        let sock = Arc::clone(&self.ingress_socket);
        let routes = Arc::clone(&self.return_routes);
        let auth = Arc::clone(&self.auth_key);
        let global_sd = self.global_shutdown.clone();
        let b_out = Arc::clone(&bytes_out);
        let b_in = Arc::clone(&bytes_in);

        match target.protocol {
            ForwardProtocol::Udp => {
                tokio::spawn(run_udp_forwarder(
                    target.clone(),
                    rx,
                    sock,
                    routes,
                    auth,
                    b_out,
                    b_in,
                    local_sd_rx,
                    global_sd,
                ));
            }
            ForwardProtocol::Tcp => {
                tokio::spawn(run_tcp_forwarder(
                    target.clone(),
                    rx,
                    sock,
                    routes,
                    auth,
                    b_out,
                    b_in,
                    local_sd_rx,
                    global_sd,
                ));
            }
        }

        ManagedForwarder {
            config: target,
            tx,
            shutdown_tx: local_sd_tx,
            bytes_out,
            bytes_in,
        }
    }
}

async fn send_return_bytes(
    ingress_socket: &UdpSocket,
    return_routes: &ReturnRouteTable,
    auth_key: &[u8],
    stream_id: u32,
    return_seq: &AtomicU64,
    bytes_in: &AtomicU64,
    data: &[u8],
) {
    let targets = return_routes.return_targets(stream_id);
    if targets.is_empty() {
        return;
    }

    bytes_in.fetch_add(data.len() as u64, Ordering::Relaxed);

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
            if let Ok(wire) = encode_packet_auth(&hdr, chunk, auth_key) {
                let _ = ingress_socket.send_to(&wire, dest_addr).await;
            }
        }
    }
}

#[cfg(windows)]
fn disable_udp_connreset(raw_socket: std::os::windows::io::RawSocket) {
    use windows_sys::Win32::Networking::WinSock::WSAIoctl;
    const SIO_UDP_CONNRESET: u32 = 0x9800_000C;
    let enable: u32 = 0;
    let mut bytes_returned: u32 = 0;
    unsafe {
        let _ = WSAIoctl(
            raw_socket as usize,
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

fn bind_outbound_udp_socket() -> Result<UdpSocket> {
    let raw = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    raw.set_send_buffer_size(4 * 1024 * 1024).ok();
    raw.set_recv_buffer_size(4 * 1024 * 1024).ok();
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        disable_udp_connreset(raw.as_raw_socket());
    }
    raw.set_nonblocking(true)?;
    let bind_addr: SocketAddr = "0.0.0.0:0".parse()?;
    raw.bind(&bind_addr.into())?;
    let std_sock: std::net::UdpSocket = raw.into();
    Ok(UdpSocket::from_std(std_sock)?)
}

/// Non-blocking DNS cache for outbound UDP targets (e.g. Castr SRT ingest hostnames).
/// Serves the last-known-good IP immediately while refreshing expired DNS asynchronously
/// so transient DNS glitches never stall or drop live SRT forwarding.
#[derive(Clone, Default)]
struct UdpTargetResolver {
    cached: Arc<RwLock<Option<(SocketAddr, Instant)>>>,
    in_flight: Arc<AtomicBool>,
}

impl UdpTargetResolver {
    async fn resolve_initial(&self, remote_addr: &str) -> Option<SocketAddr> {
        if let Ok(addr) = remote_addr.parse::<SocketAddr>() {
            if let Ok(mut g) = self.cached.write() {
                *g = Some((addr, Instant::now()));
            }
            return Some(addr);
        }
        let res = tokio::time::timeout(
            Duration::from_secs(3),
            tokio::net::lookup_host(remote_addr),
        )
        .await;
        if let Ok(Ok(mut addrs)) = res {
            if let Some(addr) = addrs.find(|a| a.is_ipv4()) {
                if let Ok(mut g) = self.cached.write() {
                    *g = Some((addr, Instant::now()));
                }
                return Some(addr);
            }
        }
        None
    }

    fn resolve_now(&self, remote_addr: &str) -> Option<SocketAddr> {
        if let Ok(addr) = remote_addr.parse::<SocketAddr>() {
            return Some(addr);
        }
        if let Ok(g) = self.cached.read() {
            if let Some((addr, at)) = *g {
                if at.elapsed() >= Duration::from_secs(30) {
                    self.spawn_refresh(remote_addr.to_string());
                }
                return Some(addr);
            }
        }
        self.spawn_refresh(remote_addr.to_string());
        None
    }

    fn spawn_refresh(&self, remote_addr: String) {
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let cached = Arc::clone(&self.cached);
        let in_flight = Arc::clone(&self.in_flight);
        tokio::spawn(async move {
            let res = tokio::time::timeout(
                Duration::from_secs(3),
                tokio::net::lookup_host(remote_addr.as_str()),
            )
            .await;
            if let Ok(Ok(mut addrs)) = res {
                if let Some(addr) = addrs.find(|a| a.is_ipv4()) {
                    if let Ok(mut g) = cached.write() {
                        *g = Some((addr, Instant::now()));
                    }
                }
            }
            in_flight.store(false, Ordering::Release);
        });
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_udp_forwarder(
    target: TargetConfig,
    mut rx: mpsc::Receiver<ForwarderMsg>,
    ingress_socket: Arc<UdpSocket>,
    return_routes: Arc<ReturnRouteTable>,
    auth_key: Arc<[u8]>,
    bytes_out: Arc<AtomicU64>,
    bytes_in: Arc<AtomicU64>,
    mut local_sd: watch::Receiver<bool>,
    mut global_sd: watch::Receiver<bool>,
) {
    let mut sock = match bind_outbound_udp_socket() {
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
        "bidirectional UDP/SRT outbound forwarder ready (non-blocking cached DNS, 4MB buffers)"
    );

    let resolver = UdpTargetResolver::default();
    let _ = resolver.resolve_initial(&target.remote_addr).await;

    let return_seq = AtomicU64::new(1);
    let mut recv_buf = vec![0u8; 65536];
    let mut forwarded_in_session = false;

    loop {
        tokio::select! {
            _ = local_sd.changed() => { if *local_sd.borrow() { break; } }
            _ = global_sd.changed() => { if *global_sd.borrow() { break; } }
            maybe_msg = rx.recv() => {
                let Some(msg) = maybe_msg else { break; };
                match msg {
                    ForwarderMsg::ResetSession => {
                        return_seq.store(1, Ordering::Relaxed);
                        if forwarded_in_session {
                            // Rebind outbound ephemeral UDP port so upstream SRT ingest (e.g. Castr)
                            // treats the reconnecting encoder as a brand-new 5-tuple session.
                            match bind_outbound_udp_socket() {
                                Ok(new_sock) => {
                                    sock = new_sock;
                                    forwarded_in_session = false;
                                    info!(
                                        stream_id = target.stream_id,
                                        target = %target.name,
                                        "rebound outbound UDP forwarder port on STREAM_RESET"
                                    );
                                }
                                Err(err) => {
                                    warn!(
                                        stream_id = target.stream_id,
                                        "failed to rebind UDP forwarder on reset ({err}); keeping existing socket"
                                    );
                                }
                            }
                        }
                    }
                    ForwarderMsg::Data(payload) => {
                        if let Some(dest) = resolver.resolve_now(&target.remote_addr) {
                            match sock.send_to(&payload, dest).await {
                                Ok(n) => {
                                    forwarded_in_session = true;
                                    bytes_out.fetch_add(n as u64, Ordering::Relaxed);
                                }
                                Err(err) => {
                                    debug!(stream_id = target.stream_id, %dest, "UDP send error: {err}");
                                }
                            }
                        }
                    }
                }
            }
            res = sock.recv_from(&mut recv_buf) => {
                match res {
                    Ok((n, _src)) if n > 0 => {
                        send_return_bytes(
                            &ingress_socket,
                            &return_routes,
                            &auth_key,
                            target.stream_id,
                            &return_seq,
                            &bytes_in,
                            &recv_buf[..n],
                        ).await;
                    }
                    Ok(_) => {}
                    Err(err) => match err.kind() {
                        std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::Interrupted => continue,
                        _ => {
                            debug!(stream_id = target.stream_id, "transient outbound UDP recv_from error: {err}");
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    },
                }
            }
        }
    }
    info!(stream_id = target.stream_id, target = %target.name, "UDP forwarder stopped");
}

#[allow(clippy::too_many_arguments)]
async fn run_tcp_forwarder(
    target: TargetConfig,
    mut rx: mpsc::Receiver<ForwarderMsg>,
    ingress_socket: Arc<UdpSocket>,
    return_routes: Arc<ReturnRouteTable>,
    auth_key: Arc<[u8]>,
    bytes_out: Arc<AtomicU64>,
    bytes_in: Arc<AtomicU64>,
    mut local_sd: watch::Receiver<bool>,
    mut global_sd: watch::Receiver<bool>,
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
    let (closed_tx, mut closed_rx) = mpsc::channel::<u64>(8);
    let mut conn_gen: u64 = 0;

    loop {
        tokio::select! {
            _ = local_sd.changed() => { if *local_sd.borrow() { break; } }
            _ = global_sd.changed() => { if *global_sd.borrow() { break; } }
            Some(closed_gen) = closed_rx.recv() => {
                if closed_gen == conn_gen && active_writer.is_some() {
                    info!(
                        stream_id = target.stream_id,
                        remote = %target.remote_addr,
                        "upstream TCP peer closed — clearing half-open writer for clean reconnect"
                    );
                    active_writer = None;
                    if let Some(h) = active_reader_task.take() {
                        h.abort();
                    }
                }
            }
            maybe_msg = rx.recv() => {
                let Some(msg) = maybe_msg else { break; };
                let payload = match msg {
                    ForwarderMsg::ResetSession => {
                        return_seq.store(1, Ordering::Relaxed);
                        if active_writer.take().is_some() {
                            info!(
                                stream_id = target.stream_id,
                                remote = %target.remote_addr,
                                "closed previous upstream TCP session on STREAM_RESET for fresh handshake"
                            );
                        }
                        if let Some(h) = active_reader_task.take() {
                            h.abort();
                        }
                        continue;
                    }
                    ForwarderMsg::Data(p) => p,
                };

                // Try up to 2 attempts so if a stale socket fails on write, we reconnect and retry the frame.
                for attempt in 0..2 {
                    if active_writer.is_none() {
                        match tokio::time::timeout(
                            Duration::from_secs(5),
                            TcpStream::connect(&target.remote_addr),
                        )
                        .await
                        {
                            Ok(Ok(stream)) => {
                                let _ = stream.set_nodelay(true);
                                conn_gen = conn_gen.wrapping_add(1);
                                let this_gen = conn_gen;
                                info!(
                                    stream_id = target.stream_id,
                                    remote = %target.remote_addr,
                                    "connected persistent bidirectional TCP outbound session"
                                );
                                let (mut rd, wr) = stream.into_split();
                                let sock = Arc::clone(&ingress_socket);
                                let routes = Arc::clone(&return_routes);
                                let auth = Arc::clone(&auth_key);
                                let seq = Arc::clone(&return_seq);
                                let b_in = Arc::clone(&bytes_in);
                                let sid = target.stream_id;
                                let c_tx = closed_tx.clone();
                                let mut l_sd = local_sd.clone();
                                let mut g_sd = global_sd.clone();
                                let reader = tokio::spawn(async move {
                                    let mut buf = vec![0u8; 4096];
                                    loop {
                                        tokio::select! {
                                            _ = l_sd.changed() => { if *l_sd.borrow() { break; } }
                                            _ = g_sd.changed() => { if *g_sd.borrow() { break; } }
                                            res = rd.read(&mut buf) => {
                                                match res {
                                                    Ok(0) | Err(_) => {
                                                        let _ = c_tx.try_send(this_gen);
                                                        break;
                                                    }
                                                    Ok(n) => {
                                                        send_return_bytes(&sock, &routes, &auth, sid, &seq, &b_in, &buf[..n]).await;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                });
                                active_writer = Some(wr);
                                active_reader_task = Some(reader);
                            }
                            Ok(Err(err)) => {
                                debug!(
                                    stream_id = target.stream_id,
                                    remote = %target.remote_addr,
                                    "TCP connect failed ({err}); retrying after backoff"
                                );
                                tokio::time::sleep(backoff).await;
                                break;
                            }
                            Err(_) => {
                                warn!(
                                    stream_id = target.stream_id,
                                    remote = %target.remote_addr,
                                    "TCP connect timed out after 5s; retrying after backoff"
                                );
                                tokio::time::sleep(backoff).await;
                                break;
                            }
                        }
                    }

                    if let Some(wr) = active_writer.as_mut() {
                        match wr.write_all(&payload).await {
                            Ok(()) => {
                                bytes_out.fetch_add(payload.len() as u64, Ordering::Relaxed);
                                break;
                            }
                            Err(err) => {
                                warn!(
                                    stream_id = target.stream_id,
                                    remote = %target.remote_addr,
                                    attempt,
                                    "TCP outbound write failed ({err}); reconnecting"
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
        }
    }

    if let Some(h) = active_reader_task.take() {
        h.abort();
    }
    info!(stream_id = target.stream_id, target = %target.name, "TCP forwarder stopped");
}
