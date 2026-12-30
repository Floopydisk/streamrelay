//! Fail-open, zero-brick per-process network capture & steering engine for Windows.
//!
//! Two complementary fail-open layers ensure ONLY apps enabled in Broadcast App Patchbay are
//! steered while ALL other Windows processes retain 100% native internet access, and no crash
//! or exit can ever leave behind dangling firewall/WFP/route rules:
//!
//! 1. **Per-Process Local Proxy (`SOCKS5` + `HTTP CONNECT`)**: Always available without Admin
//!    or drivers. Identifies the exact connecting Windows `.exe` via Win32 `GetExtendedTcpTable`,
//!    pins selected Tier 1 broadcast apps to the active Primary ISP (`IP_UNICAST_IF`), bypasses
//!    Dante/LAN destinations, and leaves non-selected apps completely untouched.
//! 2. **Optional Dynamic WinDivert Transparent Per-Process Steering**: Dynamically loads
//!    `WinDivert.dll` via `libloading` ONLY if installed & enabled. Uses a session-scoped kernel
//!    handle (which the OS kernel automatically closes on exit or crash -> zero brick risk!),
//!    excludes Dante/RFC1918/loopback at the kernel filter level, re-injects all non-selected
//!    processes untouched in microseconds, and pins selected Tier 1 apps onto the active Primary
//!    WAN NIC (`IfIdx` + source IPv4 + checksum recalc) with an automatic fail-open circuit breaker.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::iface::{connect_pinned_tcp, is_destination_excluded};
use crate::process::{TrafficClass, classify_process};
use crate::state::{AppRuleConfig, CaptureViewModel, ExclusionConfig};

/// Live lock-free policy snapshot read on the hot packet/connection path.
#[derive(Debug, Clone, Default)]
pub struct CaptureRoutingState {
    pub primary_if_index: u32,
    pub primary_local_ip: Option<Ipv4Addr>,
    pub secondary_if_index: u32,
    pub secondary_local_ip: Option<Ipv4Addr>,
    pub relay_port: u16,
    pub rules: Vec<AppRuleConfig>,
    pub exclusions: ExclusionConfig,
    /// Map of active Windows PID -> executable name (refreshed continuously by dataplane).
    pub pid_to_exe: HashMap<u32, String>,
}

/// Atomic telemetry & status shared between the capture engines and the UI snapshot builder.
pub struct CaptureEngineHandle {
    routing: Arc<ArcSwap<CaptureRoutingState>>,
    transparent_desired: Arc<AtomicBool>,
    transparent_active: Arc<AtomicBool>,
    windivert_detected: Arc<AtomicBool>,
    steered_packets: Arc<AtomicU64>,
    bypassed_packets: Arc<AtomicU64>,
    active_proxy_flows: Arc<AtomicU64>,
    proxy_addr: Arc<ArcSwap<String>>,
    status_note: Arc<ArcSwap<String>>,
}

impl CaptureEngineHandle {
    pub fn new(proxy_addr: String, transparent_desired: bool, dll_hint: &str) -> Arc<Self> {
        let detected = locate_windivert_dll(dll_hint).is_some();
        Arc::new(Self {
            routing: Arc::new(ArcSwap::from_pointee(CaptureRoutingState::default())),
            transparent_desired: Arc::new(AtomicBool::new(transparent_desired)),
            transparent_active: Arc::new(AtomicBool::new(false)),
            windivert_detected: Arc::new(AtomicBool::new(detected)),
            steered_packets: Arc::new(AtomicU64::new(0)),
            bypassed_packets: Arc::new(AtomicU64::new(0)),
            active_proxy_flows: Arc::new(AtomicU64::new(0)),
            proxy_addr: Arc::new(ArcSwap::from_pointee(proxy_addr)),
            status_note: Arc::new(ArcSwap::from_pointee(if detected {
                "Fail-open per-process proxy active; WinDivert.dll ready for transparent mode".into()
            } else {
                "Fail-open per-process proxy + local ingests active (place WinDivert.dll beside exe for transparent mode)".into()
            })),
        })
    }

    pub fn update_routing(&self, next: CaptureRoutingState) {
        self.routing.store(Arc::new(next));
    }

    pub fn set_transparent_desired(&self, enabled: bool) {
        self.transparent_desired.store(enabled, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> CaptureViewModel {
        let t_enabled = self.transparent_desired.load(Ordering::Relaxed);
        let t_active = self.transparent_active.load(Ordering::Relaxed);
        let wd_found = self.windivert_detected.load(Ordering::Relaxed);
        let mode_label = if t_active {
            "Transparent (WinDivert · Fail-Open) + Proxy".into()
        } else {
            "Per-Process Proxy + Direct Ingests (Fail-Open)".into()
        };
        CaptureViewModel {
            mode_label,
            proxy_addr: (**self.proxy_addr.load()).clone(),
            transparent_enabled: t_enabled,
            transparent_active: t_active,
            windivert_detected: wd_found,
            steered_packets: self.steered_packets.load(Ordering::Relaxed),
            bypassed_packets: self.bypassed_packets.load(Ordering::Relaxed),
            active_proxy_flows: self.active_proxy_flows.load(Ordering::Relaxed),
            status_note: (**self.status_note.load()).clone(),
        }
    }
}

/// Spawns both the always-on per-process SOCKS5/HTTP CONNECT proxy and the optional fail-open
/// WinDivert transparent per-process supervisor.
pub fn spawn_capture_engines(
    handle: Arc<CaptureEngineHandle>,
    dll_hint: String,
    shutdown: watch::Receiver<bool>,
) {
    // 1. Always-on fail-open Per-Process SOCKS5 + HTTP CONNECT proxy
    let proxy_handle = Arc::clone(&handle);
    let proxy_sd = shutdown.clone();
    tokio::spawn(async move {
        run_per_process_proxy(proxy_handle, proxy_sd).await;
    });

    // 2. Optional Fail-Open WinDivert Transparent Capture Supervisor (dedicated OS thread)
    let wd_handle = Arc::clone(&handle);
    let wd_sd = shutdown;
    std::thread::Builder::new()
        .name("stream-bond-windivert".into())
        .spawn(move || {
            run_windivert_supervisor(wd_handle, dll_hint, wd_sd);
        })
        .ok();
}

/// Looks up the owning Windows PID for a local IPv4 TCP socket `(local_ip, local_port)`.
#[cfg(windows)]
pub fn lookup_tcp_owner_pid(local_ip: Ipv4Addr, local_port: u16) -> Option<u32> {
    use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_ALL,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET;

    let target_port_be = u32::from(local_port.to_be());
    let target_ip_ne = u32::from_ne_bytes(local_ip.octets());

    let mut size: u32 = 64 * 1024;
    let mut buf = vec![0u8; size as usize];

    for _ in 0..3 {
        let rc = unsafe {
            GetExtendedTcpTable(
                buf.as_mut_ptr().cast(),
                &mut size,
                0,
                AF_INET as u32,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            )
        };
        if rc == ERROR_INSUFFICIENT_BUFFER {
            buf.resize(size as usize + 4096, 0);
            continue;
        }
        if rc != 0 {
            return None;
        }
        let table = unsafe { &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID) };
        let count = table.dwNumEntries as usize;
        let rows = unsafe { std::slice::from_raw_parts(table.table.as_ptr(), count) };
        for row in rows {
            if (row.dwLocalPort & 0xFFFF) == target_port_be
                && (row.dwLocalAddr == target_ip_ne || row.dwLocalAddr == 0)
            {
                return Some(row.dwOwningPid);
            }
        }
        return None;
    }
    None
}

/// Looks up the owning Windows PID for a local IPv4 UDP socket `(local_ip, local_port)`.
#[cfg(windows)]
pub fn lookup_udp_owner_pid(local_ip: Ipv4Addr, local_port: u16) -> Option<u32> {
    use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedUdpTable, MIB_UDPTABLE_OWNER_PID, UDP_TABLE_OWNER_PID,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET;

    let target_port_be = u32::from(local_port.to_be());
    let target_ip_ne = u32::from_ne_bytes(local_ip.octets());

    let mut size: u32 = 32 * 1024;
    let mut buf = vec![0u8; size as usize];

    for _ in 0..3 {
        let rc = unsafe {
            GetExtendedUdpTable(
                buf.as_mut_ptr().cast(),
                &mut size,
                0,
                AF_INET as u32,
                UDP_TABLE_OWNER_PID,
                0,
            )
        };
        if rc == ERROR_INSUFFICIENT_BUFFER {
            buf.resize(size as usize + 4096, 0);
            continue;
        }
        if rc != 0 {
            return None;
        }
        let table = unsafe { &*(buf.as_ptr() as *const MIB_UDPTABLE_OWNER_PID) };
        let count = table.dwNumEntries as usize;
        let rows = unsafe { std::slice::from_raw_parts(table.table.as_ptr(), count) };
        for row in rows {
            if (row.dwLocalPort & 0xFFFF) == target_port_be
                && (row.dwLocalAddr == target_ip_ne || row.dwLocalAddr == 0)
            {
                return Some(row.dwOwningPid);
            }
        }
        return None;
    }
    None
}

#[cfg(not(windows))]
pub fn lookup_tcp_owner_pid(_local_ip: Ipv4Addr, _local_port: u16) -> Option<u32> {
    None
}

#[cfg(not(windows))]
pub fn lookup_udp_owner_pid(_local_ip: Ipv4Addr, _local_port: u16) -> Option<u32> {
    None
}

async fn run_per_process_proxy(
    handle: Arc<CaptureEngineHandle>,
    mut shutdown: watch::Receiver<bool>,
) {
    let bind_addr = (**handle.proxy_addr.load()).clone();
    let listener = match TcpListener::bind(&bind_addr).await {
        Ok(l) => l,
        Err(err) => {
            warn!(addr = %bind_addr, "per-process local proxy failed to bind ({err}); continuing without proxy");
            return;
        }
    };
    info!(addr = %bind_addr, "fail-open per-process SOCKS5/HTTP proxy listening");

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() { break; }
            }
            res = listener.accept() => {
                let Ok((client, peer)) = res else { continue; };
                let h = Arc::clone(&handle);
                tokio::spawn(async move {
                    h.active_proxy_flows.fetch_add(1, Ordering::Relaxed);
                    if let Err(err) = handle_proxy_client(client, peer, Arc::clone(&h)).await {
                        debug!(%peer, "proxy session ended: {err:#}");
                    }
                    h.active_proxy_flows.fetch_sub(1, Ordering::Relaxed);
                });
            }
        }
    }
}

async fn handle_proxy_client(
    mut client: TcpStream,
    peer: SocketAddr,
    handle: Arc<CaptureEngineHandle>,
) -> anyhow::Result<()> {
    let _ = client.set_nodelay(true);

    // Identify the exact Windows process connecting to the local proxy!
    let owner_exe = match peer.ip() {
        IpAddr::V4(v4) => lookup_tcp_owner_pid(v4, peer.port()).and_then(|pid| {
            let st = handle.routing.load();
            st.pid_to_exe.get(&pid).cloned()
        }),
        IpAddr::V6(_) => None,
    };

    let mut first = [0u8; 1];
    client.read_exact(&mut first).await?;

    let (target_host, target_port, is_socks5) = if first[0] == 0x05 {
        // SOCKS5 handshake
        let mut nmethods = [0u8; 1];
        client.read_exact(&mut nmethods).await?;
        let mut methods = vec![0u8; nmethods[0] as usize];
        client.read_exact(&mut methods).await?;
        client.write_all(&[0x05, 0x00]).await?; // NO AUTH

        let mut req_hdr = [0u8; 4];
        client.read_exact(&mut req_hdr).await?;
        if req_hdr[1] != 0x01 {
            // Only CONNECT
            client
                .write_all(&[0x05, 0x07, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await?;
            return Ok(());
        }
        let host = match req_hdr[3] {
            0x01 => {
                let mut ip = [0u8; 4];
                client.read_exact(&mut ip).await?;
                Ipv4Addr::from(ip).to_string()
            }
            0x03 => {
                let mut len = [0u8; 1];
                client.read_exact(&mut len).await?;
                let mut dom = vec![0u8; len[0] as usize];
                client.read_exact(&mut dom).await?;
                String::from_utf8_lossy(&dom).into_owned()
            }
            _ => {
                client
                    .write_all(&[0x05, 0x08, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                    .await?;
                return Ok(());
            }
        };
        let mut port_bytes = [0u8; 2];
        client.read_exact(&mut port_bytes).await?;
        let port = u16::from_be_bytes(port_bytes);
        (host, port, true)
    } else {
        // HTTP CONNECT handshake ("CONNECT host:port HTTP/1.1\r\n...\r\n\r\n")
        let mut req_buf = vec![first[0]];
        let mut tmp = [0u8; 1024];
        while !req_buf.windows(4).any(|w| w == b"\r\n\r\n") && req_buf.len() < 4096 {
            let n = client.read(&mut tmp).await?;
            if n == 0 {
                return Ok(());
            }
            req_buf.extend_from_slice(&tmp[..n]);
        }
        let header_str = String::from_utf8_lossy(&req_buf);
        let first_line = header_str.lines().next().unwrap_or("");
        let mut parts = first_line.split_whitespace();
        let method = parts.next().unwrap_or("");
        let authority = parts.next().unwrap_or("");
        if !method.eq_ignore_ascii_case("CONNECT") {
            client
                .write_all(b"HTTP/1.1 405 Method Not Allowed\r\n\r\n")
                .await?;
            return Ok(());
        }
        let (host, port_s) = authority.rsplit_once(':').unwrap_or((authority, "443"));
        let port = port_s.parse::<u16>().unwrap_or(443);
        (host.to_string(), port, false)
    };

    let dest_addr = tokio::net::lookup_host((target_host.as_str(), target_port))
        .await?
        .find(|a| a.is_ipv4())
        .ok_or_else(|| anyhow::anyhow!("DNS lookup returned no IPv4 for {target_host}"))?;

    let st = handle.routing.load();
    let dst_excluded = is_destination_excluded(dest_addr.ip(), dest_addr.port(), &st.exclusions);
    let proc_class = owner_exe
        .as_deref()
        .map(|exe| classify_process(exe, &st.rules, &st.exclusions))
        .unwrap_or(TrafficClass::Tier2Standard);

    // Strictly steer ONLY enabled Tier 1 broadcast apps onto Primary ISP; bypass Dante/LAN & leave all other processes untouched!
    let upstream = if dst_excluded || proc_class == TrafficClass::ExcludedDante {
        handle.bypassed_packets.fetch_add(1, Ordering::Relaxed);
        TcpStream::connect(dest_addr).await?
    } else if proc_class == TrafficClass::Tier1Broadcast {
        handle.steered_packets.fetch_add(1, Ordering::Relaxed);
        match connect_pinned_tcp(dest_addr, st.primary_local_ip, st.primary_if_index).await {
            Ok(s) => s,
            Err(_) => {
                // Fail-open fallback: never break connectivity if pinning fails!
                TcpStream::connect(dest_addr).await?
            }
        }
    } else {
        handle.bypassed_packets.fetch_add(1, Ordering::Relaxed);
        TcpStream::connect(dest_addr).await?
    };

    if is_socks5 {
        client
            .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await?;
    } else {
        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await?;
    }

    let mut upstream = upstream;
    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    Ok(())
}

fn locate_windivert_dll(hint: &str) -> Option<PathBuf> {
    if !hint.trim().is_empty() {
        let p = PathBuf::from(hint.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let beside = dir.join("WinDivert.dll");
            if beside.is_file() {
                return Some(beside);
            }
        }
    }
    let cwd = PathBuf::from("WinDivert.dll");
    if cwd.is_file() {
        return Some(cwd);
    }
    #[cfg(windows)]
    {
        let sys32 = PathBuf::from(r"C:\Windows\System32\WinDivert.dll");
        if sys32.is_file() {
            return Some(sys32);
        }
    }
    None
}

/// Optional fail-open WinDivert transparent per-process capture supervisor.
/// Guaranteed fail-open: never modifies OS routing/registry, excludes Dante/LAN/loopback at the
/// kernel filter layer, passes all non-selected processes untouched, and immediately releases the
/// handle on toggle-off, error, or process exit.
#[cfg(windows)]
fn run_windivert_supervisor(
    handle: Arc<CaptureEngineHandle>,
    dll_hint: String,
    shutdown: watch::Receiver<bool>,
) {
    use std::ffi::CString;
    use std::os::raw::{c_char, c_int, c_uint, c_void};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct WinDivertDataNetwork {
        if_idx: u32,
        sub_if_idx: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct WinDivertAddress {
        timestamp: i64,
        flags: u64,
        network: WinDivertDataNetwork,
        _reserved: [u8; 56],
    }

    type FnOpen = unsafe extern "C" fn(*const c_char, c_int, i16, u64) -> *mut c_void;
    type FnRecv =
        unsafe extern "C" fn(*mut c_void, *mut c_void, c_uint, *mut c_uint, *mut WinDivertAddress) -> c_int;
    type FnSend =
        unsafe extern "C" fn(*mut c_void, *const c_void, c_uint, *mut c_uint, *const WinDivertAddress) -> c_int;
    type FnCalcCsum =
        unsafe extern "C" fn(*mut c_void, c_uint, *mut WinDivertAddress, u64) -> c_int;
    type FnClose = unsafe extern "C" fn(*mut c_void) -> c_int;

    const INVALID_HANDLE: *mut c_void = (-1isize) as *mut c_void;

    loop {
        if *shutdown.borrow() {
            break;
        }
        if !handle.transparent_desired.load(Ordering::Relaxed) {
            handle.transparent_active.store(false, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(350));
            continue;
        }

        let Some(dll_path) = locate_windivert_dll(&dll_hint) else {
            handle.windivert_detected.store(false, Ordering::Relaxed);
            handle.transparent_active.store(false, Ordering::Relaxed);
            handle.status_note.store(Arc::new(
                "Transparent capture paused (fail-open): place WinDivert.dll + WinDivert64.sys beside stream-bond-agent.exe".into(),
            ));
            std::thread::sleep(Duration::from_secs(2));
            continue;
        };
        handle.windivert_detected.store(true, Ordering::Relaxed);

        let lib = match unsafe { libloading::Library::new(&dll_path) } {
            Ok(l) => l,
            Err(err) => {
                handle.status_note.store(Arc::new(format!(
                    "WinDivert load failed (fail-open active): {err}"
                )));
                std::thread::sleep(Duration::from_secs(3));
                continue;
            }
        };

        let open_fn: libloading::Symbol<'_, FnOpen> = match unsafe { lib.get(b"WinDivertOpen\0") } {
            Ok(f) => f,
            Err(_) => {
                std::thread::sleep(Duration::from_secs(3));
                continue;
            }
        };
        let recv_fn: libloading::Symbol<'_, FnRecv> = match unsafe { lib.get(b"WinDivertRecv\0") } {
            Ok(f) => f,
            Err(_) => {
                std::thread::sleep(Duration::from_secs(3));
                continue;
            }
        };
        let send_fn: libloading::Symbol<'_, FnSend> = match unsafe { lib.get(b"WinDivertSend\0") } {
            Ok(f) => f,
            Err(_) => {
                std::thread::sleep(Duration::from_secs(3));
                continue;
            }
        };
        let csum_fn: libloading::Symbol<'_, FnCalcCsum> =
            match unsafe { lib.get(b"WinDivertHelperCalcChecksums\0") } {
                Ok(f) => f,
                Err(_) => {
                    std::thread::sleep(Duration::from_secs(3));
                    continue;
                }
            };
        let close_fn: libloading::Symbol<'_, FnClose> =
            match unsafe { lib.get(b"WinDivertClose\0") } {
                Ok(f) => f,
                Err(_) => {
                    std::thread::sleep(Duration::from_secs(3));
                    continue;
                }
            };

        let relay_port = handle.routing.load().relay_port;
        let filter_str = format!(
            "outbound and ip and !loopback and !impostor and (tcp or udp) \
             and ip.DstAddr != 127.0.0.0/8 and ip.DstAddr != 10.0.0.0/8 \
             and ip.DstAddr != 172.16.0.0/12 and ip.DstAddr != 192.168.0.0/16 \
             and ip.DstAddr != 169.254.0.0/16 \
             and udp.DstPort != 319 and udp.DstPort != 320 and udp.DstPort != 4440 \
             and udp.DstPort != 5353 and udp.DstPort != 14336 and udp.DstPort != 14337 \
             and udp.DstPort != {relay_port}"
        );
        let c_filter = CString::new(filter_str).unwrap();
        // WINDIVERT_LAYER_NETWORK = 0, priority = 0, flags = 0
        let wd_handle = unsafe { open_fn(c_filter.as_ptr(), 0, 0, 0) };
        if wd_handle.is_null() || wd_handle == INVALID_HANDLE {
            handle.transparent_active.store(false, Ordering::Relaxed);
            handle.status_note.store(Arc::new(
                "Transparent capture needs Administrator privileges (failing open safely — proxy & ingests active)".into(),
            ));
            std::thread::sleep(Duration::from_secs(3));
            continue;
        }

        handle.transparent_active.store(true, Ordering::Relaxed);
        handle.status_note.store(Arc::new(
            "WinDivert transparent per-process capture LIVE (Dante & non-selected apps untouched)".into(),
        ));
        info!("WinDivert transparent per-process capture active (fail-open session handle)");

        let mut pkt = vec![0u8; 65535];
        let mut flow_cache: HashMap<(u8, Ipv4Addr, u16), (TrafficClass, Instant)> = HashMap::new();

        while !*shutdown.borrow() && handle.transparent_desired.load(Ordering::Relaxed) {
            let mut pkt_len: c_uint = 0;
            let mut addr: WinDivertAddress = unsafe { std::mem::zeroed() };
            let ok = unsafe {
                recv_fn(
                    wd_handle,
                    pkt.as_mut_ptr().cast(),
                    pkt.len() as c_uint,
                    &mut pkt_len,
                    &mut addr,
                )
            };
            if ok == 0 || pkt_len < 20 {
                // Fail-open circuit breaker: exit capture loop cleanly on error.
                warn!("WinDivertRecv returned error — releasing handle (fail-open)");
                break;
            }

            let slice = &mut pkt[..pkt_len as usize];
            let ihl = ((slice[0] & 0x0F) as usize) * 4;
            let proto = slice[9]; // 6 = TCP, 17 = UDP
            if ihl >= 20 && slice.len() >= ihl + 4 && (proto == 6 || proto == 17) {
                let src_ip = Ipv4Addr::new(slice[12], slice[13], slice[14], slice[15]);
                let src_port = u16::from_be_bytes([slice[ihl], slice[ihl + 1]]);
                let now = Instant::now();

                let class = match flow_cache.get(&(proto, src_ip, src_port)) {
                    Some((c, ts)) if now.saturating_duration_since(*ts) < Duration::from_secs(2) => {
                        *c
                    }
                    _ => {
                        let pid = if proto == 6 {
                            lookup_tcp_owner_pid(src_ip, src_port)
                        } else {
                            lookup_udp_owner_pid(src_ip, src_port)
                        };
                        let st = handle.routing.load();
                        let c = pid
                            .and_then(|p| st.pid_to_exe.get(&p))
                            .map(|exe| classify_process(exe, &st.rules, &st.exclusions))
                            .unwrap_or(TrafficClass::Tier2Standard);
                        if flow_cache.len() > 4096 {
                            flow_cache.clear();
                        }
                        flow_cache.insert((proto, src_ip, src_port), (c, now));
                        c
                    }
                };

                if class == TrafficClass::Tier1Broadcast {
                    let st = handle.routing.load();
                    if st.primary_if_index != 0 && addr.network.if_idx != st.primary_if_index {
                        addr.network.if_idx = st.primary_if_index;
                        if let Some(new_src) = st.primary_local_ip {
                            if !new_src.is_unspecified() && !new_src.is_loopback() {
                                slice[12..16].copy_from_slice(&new_src.octets());
                                unsafe {
                                    csum_fn(slice.as_mut_ptr().cast(), pkt_len, &mut addr, 0);
                                }
                            }
                        }
                    }
                    handle.steered_packets.fetch_add(1, Ordering::Relaxed);
                } else {
                    // Non-selected apps & Dante are re-injected 100% UNTOUCHED!
                    handle.bypassed_packets.fetch_add(1, Ordering::Relaxed);
                }
            }

            let mut send_len: c_uint = 0;
            unsafe {
                send_fn(
                    wd_handle,
                    slice.as_ptr().cast(),
                    pkt_len,
                    &mut send_len,
                    &addr,
                );
            }
        }

        unsafe {
            close_fn(wd_handle);
        }
        handle.transparent_active.store(false, Ordering::Relaxed);
        info!("WinDivert handle closed cleanly (100% native OS routing restored)");
    }
}

#[cfg(not(windows))]
fn run_windivert_supervisor(
    handle: Arc<CaptureEngineHandle>,
    _dll_hint: String,
    _shutdown: watch::Receiver<bool>,
) {
    handle.transparent_active.store(false, Ordering::Relaxed);
}
