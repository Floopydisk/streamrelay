use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use anyhow::{Context, Result};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::{TcpSocket, TcpStream, UdpSocket};
use tracing::{info, warn};

use crate::state::{DetectedInterface, ExclusionConfig, WanConfig};

/// Parsed IPv4 CIDR block used for strict local LAN / VLAN bypass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ipv4Cidr {
    network: u32,
    mask: u32,
}

impl Ipv4Cidr {
    pub fn parse(spec: &str) -> Option<Self> {
        let (ip_str, prefix_str) = spec.split_once('/')?;
        let ip: Ipv4Addr = ip_str.parse().ok()?;
        let prefix: u32 = prefix_str.parse().ok()?;
        if prefix > 32 {
            return None;
        }
        let mask = if prefix == 0 {
            0
        } else {
            u32::MAX << (32 - prefix)
        };
        Some(Self {
            network: u32::from(ip) & mask,
            mask,
        })
    }

    pub fn contains(&self, ip: Ipv4Addr) -> bool {
        (u32::from(ip) & self.mask) == self.network
    }
}

/// Evaluates whether a destination IP/port belongs to Dante audio or a local LAN/VLAN
/// and therefore must bypass WAN tunneling.
pub fn is_destination_excluded(ip: IpAddr, port: u16, exclusions: &ExclusionConfig) -> bool {
    if exclusions.dante_ports.contains(&port) {
        return true;
    }
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_loopback() || v4.is_link_local() || v4.is_multicast() {
                return true;
            }
            exclusions
                .local_lan_cidrs
                .iter()
                .filter_map(|c| Ipv4Cidr::parse(c))
                .any(|cidr| cidr.contains(v4))
        }
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_multicast(),
    }
}

/// Enumerates active IPv4 network adapters on the workstation with true friendly names,
/// `IfIndex` (for Winsock `IP_UNICAST_IF` physical NIC pinning), link status, and Dante flagging.
#[cfg(windows)]
pub fn enumerate_interfaces(exclusions: &ExclusionConfig) -> Vec<DetectedInterface> {
    use windows_sys::Win32::Foundation::ERROR_BUFFER_OVERFLOW;
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut buf_len: u32 = 16 * 1024;
    let mut buf = vec![0u8; buf_len as usize];

    let rc = unsafe {
        GetAdaptersAddresses(
            AF_INET as u32,
            flags,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut buf_len,
        )
    };
    let rc = if rc == ERROR_BUFFER_OVERFLOW {
        buf.resize(buf_len as usize, 0);
        unsafe {
            GetAdaptersAddresses(
                AF_INET as u32,
                flags,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut buf_len,
            )
        }
    } else {
        rc
    };

    if rc != 0 {
        return enumerate_interfaces_fallback(exclusions);
    }

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut ptr = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;

    while !ptr.is_null() {
        let adapter = unsafe { &*ptr };
        let if_index = unsafe { adapter.Anonymous1.Anonymous.IfIndex };
        let friendly = unsafe { read_pwstr(adapter.FriendlyName) };
        let desc = unsafe { read_pwstr(adapter.Description) };
        // IfOperStatusUp == 1 in Windows MIB_IF_OPER_STATUS
        let link_up = adapter.OperStatus == 1;

        let mut ua = adapter.FirstUnicastAddress;
        while !ua.is_null() {
            let unicast = unsafe { &*ua };
            let sa = unicast.Address.lpSockaddr;
            if !sa.is_null() {
                let family = unsafe { (*sa).sa_family };
                if family == AF_INET {
                    let sin = unsafe { &*(sa as *const SOCKADDR_IN) };
                    let bytes = unsafe { sin.sin_addr.S_un.S_addr.to_ne_bytes() };
                    let v4 = Ipv4Addr::from(bytes);
                    if !v4.is_loopback() {
                        let key = format!("{friendly}@{v4}");
                        if seen.insert(key) {
                            let (is_dante_excluded, reason) =
                                classify_dante_nic(&friendly, &desc, v4, exclusions);
                            out.push(DetectedInterface {
                                name: friendly.clone(),
                                description: desc.clone(),
                                ipv4: v4.to_string(),
                                if_index,
                                link_up,
                                is_dante_excluded,
                                exclusion_reason: reason,
                            });
                        }
                    }
                }
            }
            ua = unicast.Next;
        }
        ptr = adapter.Next;
    }

    out.sort_by(|a, b| {
        a.is_dante_excluded
            .cmp(&b.is_dante_excluded)
            .then_with(|| b.link_up.cmp(&a.link_up))
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

#[cfg(windows)]
unsafe fn read_pwstr(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    unsafe {
        while *ptr.add(len) != 0 && len < 512 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

#[cfg(not(windows))]
pub fn enumerate_interfaces(exclusions: &ExclusionConfig) -> Vec<DetectedInterface> {
    enumerate_interfaces_fallback(exclusions)
}

fn enumerate_interfaces_fallback(exclusions: &ExclusionConfig) -> Vec<DetectedInterface> {
    let Ok(addrs) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    for iface in addrs {
        let IpAddr::V4(v4) = iface.ip() else {
            continue;
        };
        if v4.is_loopback() {
            continue;
        }
        let key = format!("{}@{}", iface.name, v4);
        if !seen.insert(key) {
            continue;
        }
        let (is_dante_excluded, reason) = classify_dante_nic(&iface.name, "", v4, exclusions);
        out.push(DetectedInterface {
            name: iface.name,
            description: String::new(),
            ipv4: v4.to_string(),
            if_index: 0,
            link_up: true,
            is_dante_excluded,
            exclusion_reason: reason,
        });
    }

    out.sort_by(|a, b| {
        a.is_dante_excluded
            .cmp(&b.is_dante_excluded)
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

fn classify_dante_nic(
    name: &str,
    description: &str,
    v4: Ipv4Addr,
    exclusions: &ExclusionConfig,
) -> (bool, String) {
    let lower_name = name.to_ascii_lowercase();
    let lower_desc = description.to_ascii_lowercase();
    let keyword_hit = exclusions
        .dante_interface_keywords
        .iter()
        .find(|kw| {
            let k = kw.to_ascii_lowercase();
            lower_name.contains(&k) || lower_desc.contains(&k)
        })
        .cloned();

    if let Some(kw) = keyword_hit {
        (true, format!("Dante/Audio keyword '{kw}'"))
    } else if v4.is_link_local() {
        (true, "Link-local 169.254.0.0/16 (Dante/APIPA)".into())
    } else {
        (false, String::new())
    }
}

/// Resolves the concrete `(bind_ipv4, if_index)` for a WAN config, honoring explicit IPs and
/// matching friendly adapter names against live non-Dante NICs. Returns `None` if locked by Dante.
pub fn resolve_wan_binding(
    wan: &WanConfig,
    detected_nics: &[DetectedInterface],
    exclusions: &ExclusionConfig,
) -> Option<(String, u32)> {
    let lower_iface = wan.interface_name.to_ascii_lowercase();
    if exclusions
        .dante_interface_keywords
        .iter()
        .any(|kw| lower_iface.contains(&kw.to_ascii_lowercase()))
    {
        warn!(
            wan_id = %wan.id,
            iface = %wan.interface_name,
            "refusing to bind WAN socket on Dante-excluded audio interface"
        );
        return None;
    }

    let configured = wan.local_ip.trim();
    if !configured.is_empty() && configured != "0.0.0.0" {
        if let Ok(ip) = configured.parse::<Ipv4Addr>() {
            if ip.is_link_local() {
                warn!(
                    wan_id = %wan.id,
                    ip = %configured,
                    "refusing to bind WAN socket on link-local 169.254/16 address (Dante/APIPA)"
                );
                return None;
            }
            if let Some(nic) = detected_nics
                .iter()
                .find(|n| !n.is_dante_excluded && n.ipv4 == configured)
            {
                if !nic.link_up {
                    return None;
                }
                return Some((configured.to_string(), nic.if_index));
            }
            return Some((configured.to_string(), 0));
        }
    }

    // Match by friendly adapter name or description (non-Dante only, requiring link_up).
    let trimmed_iface = wan.interface_name.trim();
    let is_auto = trimmed_iface.is_empty()
        || trimmed_iface.eq_ignore_ascii_case("auto")
        || trimmed_iface.eq_ignore_ascii_case("default");

    if !is_auto {
        if let Some(nic) = detected_nics.iter().find(|n| {
            !n.is_dante_excluded
                && n.link_up
                && (n.name.eq_ignore_ascii_case(trimmed_iface)
                    || (!n.description.is_empty()
                        && n.description.eq_ignore_ascii_case(trimmed_iface)))
        }) {
            return Some((nic.ipv4.clone(), nic.if_index));
        }
        // If host NICs were enumerated and the explicitly named adapter is down or absent,
        // do NOT fall back to 0.0.0.0 (which would leak probes onto the surviving ISP and
        // make a dead WAN falsely appear healthy).
        if !detected_nics.is_empty() {
            return None;
        }
    }

    Some(("0.0.0.0".to_string(), 0))
}

/// Compatibility helper returning just the resolved IPv4 string.
pub fn resolve_wan_bind_ip(
    wan: &WanConfig,
    detected_nics: &[DetectedInterface],
    exclusions: &ExclusionConfig,
) -> Option<String> {
    resolve_wan_binding(wan, detected_nics, exclusions).map(|(ip, _)| ip)
}

/// Pins a Winsock IPv4 socket to a specific Windows adapter `IfIndex` via `IP_UNICAST_IF`
/// so Windows routes egress directly out that physical NIC's gateway regardless of route metrics.
#[cfg(windows)]
pub fn apply_windows_unicast_if(raw_socket: std::os::windows::io::RawSocket, if_index: u32) {
    use windows_sys::Win32::Networking::WinSock::{IPPROTO_IP, setsockopt};
    // WinSock IP_UNICAST_IF == 31, expects interface index in network byte order (big-endian).
    const IP_UNICAST_IF: i32 = 31;
    if if_index == 0 {
        return;
    }
    let idx_be = if_index.to_be();
    let rc = unsafe {
        setsockopt(
            raw_socket as usize,
            IPPROTO_IP,
            IP_UNICAST_IF,
            (&idx_be as *const u32).cast(),
            std::mem::size_of::<u32>() as i32,
        )
    };
    if rc != 0 {
        warn!(if_index, rc, "setsockopt(IP_UNICAST_IF) returned non-zero");
    }
}

/// Disables Winsock `SIO_UDP_CONNRESET` on a UDP socket so ICMP Port Unreachable packets
/// (e.g., from a restarting cloud relay or closing local encoder like vMix/OBS) never poison
/// `recv_from` with `WSAECONNRESET (10054)` or stall IOCP readiness.
#[cfg(windows)]
pub fn disable_udp_connreset(raw_socket: std::os::windows::io::RawSocket) {
    use windows_sys::Win32::Networking::WinSock::WSAIoctl;
    // IOC_IN | IOC_VENDOR | 12 == 0x9800000C (SIO_UDP_CONNRESET)
    const SIO_UDP_CONNRESET: u32 = 0x9800_000C;
    let enable: u32 = 0; // FALSE
    let mut bytes_returned: u32 = 0;
    let rc = unsafe {
        WSAIoctl(
            raw_socket as usize,
            SIO_UDP_CONNRESET,
            (&enable as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
            std::ptr::null_mut(),
            0,
            &mut bytes_returned,
            std::ptr::null_mut(),
            None,
        )
    };
    if rc != 0 {
        warn!(rc, "WSAIoctl(SIO_UDP_CONNRESET=FALSE) returned non-zero");
    }
}

/// Dials an outbound TCP stream pinned to a specific local WAN IPv4 + Windows `IfIndex`.
pub async fn connect_pinned_tcp(
    remote: SocketAddr,
    local_ip: Option<Ipv4Addr>,
    if_index: u32,
) -> Result<TcpStream> {
    if remote.is_ipv4() {
        let sock = TcpSocket::new_v4()?;
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawSocket;
            apply_windows_unicast_if(sock.as_raw_socket(), if_index);
        }
        #[cfg(not(windows))]
        let _ = if_index;

        if let Some(ip) = local_ip {
            if !ip.is_unspecified() && !ip.is_loopback() {
                let _ = sock.bind(SocketAddr::from((ip, 0)));
            }
        }
        let stream = sock.connect(remote).await?;
        let _ = stream.set_nodelay(true);
        Ok(stream)
    } else {
        let stream = TcpStream::connect(remote).await?;
        let _ = stream.set_nodelay(true);
        Ok(stream)
    }
}

/// Live bound UDP socket paired with its numeric wire `wan_id`, effective bind IP, and OS `if_index`.
pub struct BoundWanSocket {
    pub wan_id: String,
    pub wire_wan_id: u16,
    pub configured_ip: String,
    pub effective_bind_ip: String,
    pub if_index: u32,
    pub socket: Arc<UdpSocket>,
}

/// Zero-restart pool of bound per-WAN UDP sockets pinned via `IP_UNICAST_IF`.
pub struct WanSocketPool {
    sockets: HashMap<String, BoundWanSocket>,
    next_wire_id: u16,
    wire_id_map: HashMap<String, u16>,
}

impl Default for WanSocketPool {
    fn default() -> Self {
        Self::new()
    }
}

impl WanSocketPool {
    pub fn new() -> Self {
        Self {
            sockets: HashMap::new(),
            next_wire_id: 1,
            wire_id_map: HashMap::new(),
        }
    }

    pub fn get(&self, wan_id: &str) -> Option<&BoundWanSocket> {
        self.sockets.get(wan_id)
    }

    pub fn active_sockets(&self) -> Vec<(String, u16, Arc<UdpSocket>)> {
        self.sockets
            .values()
            .map(|b| (b.wan_id.clone(), b.wire_wan_id, Arc::clone(&b.socket)))
            .collect()
    }

    /// Reconciles active WAN sockets in place against the latest live `WanConfig` list
    /// and detected host NICs. Returns `(added_ids, removed_ids)`.
    pub fn reconcile(
        &mut self,
        wans: &[WanConfig],
        detected_nics: &[DetectedInterface],
        exclusions: &ExclusionConfig,
    ) -> (Vec<String>, Vec<String>) {
        let mut desired: HashMap<&str, (&WanConfig, String, u32)> = HashMap::new();
        for w in wans {
            if w.enabled {
                if let Some((bind_ip, if_index)) = resolve_wan_binding(w, detected_nics, exclusions)
                {
                    desired.insert(w.id.as_str(), (w, bind_ip, if_index));
                }
            }
        }

        let mut removed = Vec::new();
        let existing_ids: Vec<String> = self.sockets.keys().cloned().collect();
        for id in existing_ids {
            let needs_drop = match desired.get(id.as_str()) {
                None => true,
                Some((cfg, target_bind, target_idx)) => self.sockets.get(&id).is_some_and(|bound| {
                    bound.configured_ip != cfg.local_ip
                        || bound.effective_bind_ip != *target_bind
                        || bound.if_index != *target_idx
                }),
            };
            if needs_drop {
                self.sockets.remove(&id);
                removed.push(id);
            }
        }

        let mut added = Vec::new();
        for w in wans {
            if !w.enabled || self.sockets.contains_key(&w.id) {
                continue;
            }
            let Some((_, target_bind, target_idx)) = desired.get(w.id.as_str()) else {
                continue;
            };
            let wire_id = *self.wire_id_map.entry(w.id.clone()).or_insert_with(|| {
                let id = self.next_wire_id;
                self.next_wire_id = self.next_wire_id.wrapping_add(1).max(1);
                id
            });

            match bind_wan_udp_socket(target_bind, *target_idx) {
                Ok(sock) => {
                    let actual_ip = sock
                        .local_addr()
                        .map(|a| a.ip().to_string())
                        .unwrap_or_else(|_| target_bind.clone());
                    info!(
                        wan_id = %w.id,
                        name = %w.name,
                        bind_ip = %actual_ip,
                        if_index = *target_idx,
                        wire_wan_id = wire_id,
                        "bound WAN socket live (IP_UNICAST_IF pinned)"
                    );
                    self.sockets.insert(
                        w.id.clone(),
                        BoundWanSocket {
                            wan_id: w.id.clone(),
                            wire_wan_id: wire_id,
                            configured_ip: w.local_ip.clone(),
                            effective_bind_ip: actual_ip,
                            if_index: *target_idx,
                            socket: Arc::new(sock),
                        },
                    );
                    added.push(w.id.clone());
                }
                Err(err) => {
                    warn!(
                        wan_id = %w.id,
                        bind_ip = %target_bind,
                        "failed to bind WAN socket on '{target_bind}' ({err:#}); waiting for NIC recovery"
                    );
                }
            }
        }

        (added, removed)
    }

    /// Rebinds an active WAN socket to a fresh ephemeral local UDP port on the same IP & IfIndex.
    /// This breaks stale ISP CGNAT / router firewall conntrack mappings after an internet drop.
    pub fn rebind_wan(&mut self, wan_id: &str) -> bool {
        let Some(existing) = self.sockets.get(wan_id) else {
            return false;
        };
        let bind_ip = existing.effective_bind_ip.clone();
        let if_index = existing.if_index;
        match bind_wan_udp_socket(&bind_ip, if_index) {
            Ok(sock) => {
                let new_port = sock.local_addr().map(|a| a.port()).unwrap_or(0);
                if let Some(slot) = self.sockets.get_mut(wan_id) {
                    slot.socket = Arc::new(sock);
                }
                info!(
                    wan_id = %wan_id,
                    bind_ip = %bind_ip,
                    if_index,
                    new_port,
                    "rotated WAN UDP socket to fresh ephemeral port (NAT/conntrack refresh)"
                );
                true
            }
            Err(err) => {
                warn!(
                    wan_id = %wan_id,
                    bind_ip = %bind_ip,
                    "failed to rotate WAN UDP socket ({err:#}); keeping existing socket"
                );
                false
            }
        }
    }
}

/// Binds a local UDP ingest socket (e.g. `127.0.0.1:19001` for vMix/OBS SRT) with 4 MB
/// socket buffers and Windows `SIO_UDP_CONNRESET` disabled so encoder restarts never stall I/O.
pub fn bind_local_udp_ingest_socket(listen_addr: &str) -> Result<UdpSocket> {
    let addr: SocketAddr = listen_addr
        .parse()
        .with_context(|| format!("invalid UDP ingest listen address '{listen_addr}'"))?;
    let domain = if addr.is_ipv4() {
        Domain::IPV4
    } else {
        Domain::IPV6
    };
    let raw = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))
        .context("creating local UDP ingest socket")?;
    raw.set_reuse_address(true).ok();
    raw.set_send_buffer_size(4 * 1024 * 1024).ok();
    raw.set_recv_buffer_size(4 * 1024 * 1024).ok();
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        disable_udp_connreset(raw.as_raw_socket());
    }
    raw.set_nonblocking(true)?;
    raw.bind(&addr.into())
        .with_context(|| format!("binding local UDP ingest on {addr}"))?;
    let std_sock: std::net::UdpSocket = raw.into();
    Ok(UdpSocket::from_std(std_sock)?)
}

fn bind_wan_udp_socket(local_ip: &str, if_index: u32) -> Result<UdpSocket> {
    let ip: Ipv4Addr = local_ip.parse().unwrap_or(Ipv4Addr::UNSPECIFIED);
    let addr = SocketAddr::from((ip, 0));
    let raw = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
        .context("creating WAN UDP socket")?;
    raw.set_reuse_address(true).ok();
    raw.set_send_buffer_size(4 * 1024 * 1024).ok();
    raw.set_recv_buffer_size(4 * 1024 * 1024).ok();
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        disable_udp_connreset(raw.as_raw_socket());
        apply_windows_unicast_if(raw.as_raw_socket(), if_index);
    }
    #[cfg(not(windows))]
    let _ = if_index;

    raw.set_nonblocking(true)?;
    raw.bind(&addr.into())
        .with_context(|| format!("binding WAN socket to {addr}"))?;
    let std_sock: std::net::UdpSocket = raw.into();
    Ok(UdpSocket::from_std(std_sock)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AgentConfig;

    #[test]
    fn excludes_dante_ports_and_local_lans() {
        let excl = AgentConfig::default().exclusions;
        assert!(is_destination_excluded(
            IpAddr::V4(Ipv4Addr::new(192, 168, 10, 50)),
            1935,
            &excl
        ));
        assert!(is_destination_excluded(
            IpAddr::V4(Ipv4Addr::new(169, 254, 12, 34)),
            5000,
            &excl
        ));
        assert!(is_destination_excluded(
            IpAddr::V4(Ipv4Addr::new(54, 10, 20, 30)),
            14336,
            &excl
        ));
        assert!(!is_destination_excluded(
            IpAddr::V4(Ipv4Addr::new(54, 10, 20, 30)),
            41000,
            &excl
        ));
    }

    #[test]
    fn refuses_dante_nic_binding_and_resolves_adapter_ip() {
        let excl = AgentConfig::default().exclusions;
        let nics = vec![
            DetectedInterface {
                name: "Ethernet".into(),
                description: "Realtek 2.5GbE".into(),
                ipv4: "192.168.10.24".into(),
                if_index: 12,
                link_up: true,
                is_dante_excluded: false,
                exclusion_reason: String::new(),
            },
            DetectedInterface {
                name: "Dante Audio VLAN".into(),
                description: "Audinate Audio NIC".into(),
                ipv4: "169.254.18.40".into(),
                if_index: 19,
                link_up: true,
                is_dante_excluded: true,
                exclusion_reason: "Dante".into(),
            },
        ];

        let lifi = WanConfig {
            id: "lifi".into(),
            name: "Lifi".into(),
            interface_name: "Ethernet".into(),
            local_ip: "0.0.0.0".into(),
            enabled: true,
            priority: 1,
        };
        assert_eq!(
            resolve_wan_binding(&lifi, &nics, &excl),
            Some(("192.168.10.24".to_string(), 12))
        );

        let dante_wan = WanConfig {
            id: "bad".into(),
            name: "Dante".into(),
            interface_name: "Dante Audio VLAN".into(),
            local_ip: "169.254.18.40".into(),
            enabled: true,
            priority: 9,
        };
        assert!(resolve_wan_binding(&dante_wan, &nics, &excl).is_none());

        // Missing or disconnected explicitly named NIC must NOT leak onto 0.0.0.0
        let unplugged = WanConfig {
            id: "usb".into(),
            name: "USB Tether".into(),
            interface_name: "Ethernet 5".into(),
            local_ip: "0.0.0.0".into(),
            enabled: true,
            priority: 3,
        };
        assert!(resolve_wan_binding(&unplugged, &nics, &excl).is_none());
    }
}
