use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use anyhow::{Context, Result};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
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

/// Enumerates active IPv4 network adapters on the workstation and flags Dante / local audio NICs.
pub fn enumerate_interfaces(exclusions: &ExclusionConfig) -> Vec<DetectedInterface> {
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
        let lower_name = iface.name.to_ascii_lowercase();
        let keyword_hit = exclusions
            .dante_interface_keywords
            .iter()
            .find(|kw| lower_name.contains(&kw.to_ascii_lowercase()))
            .cloned();

        let (is_dante_excluded, reason) = if let Some(kw) = keyword_hit {
            (true, format!("Dante/Audio keyword '{kw}'"))
        } else if v4.is_link_local() {
            (true, "Link-local 169.254.0.0/16 (Dante/APIPA)".into())
        } else {
            (false, String::new())
        };

        out.push(DetectedInterface {
            name: iface.name,
            ipv4: v4.to_string(),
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

/// Resolves the concrete bind IPv4 for a WAN config, honoring explicit IPs and automatically
/// matching `interface_name` against live non-Dante NICs when `local_ip` is `"0.0.0.0"`.
/// Returns `None` if the target interface is locked by Dante audio isolation.
pub fn resolve_wan_bind_ip(
    wan: &WanConfig,
    detected_nics: &[DetectedInterface],
    exclusions: &ExclusionConfig,
) -> Option<String> {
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
            return Some(configured.to_string());
        }
    }

    // Auto-resolve interface IPv4 by matching adapter name (non-Dante only)
    if let Some(nic) = detected_nics.iter().find(|n| {
        !n.is_dante_excluded && n.name.eq_ignore_ascii_case(wan.interface_name.trim())
    }) {
        return Some(nic.ipv4.clone());
    }

    Some("0.0.0.0".to_string())
}

/// Live bound UDP socket paired with its numeric wire `wan_id` and effective bind IP.
pub struct BoundWanSocket {
    pub wan_id: String,
    pub wire_wan_id: u16,
    pub configured_ip: String,
    pub effective_bind_ip: String,
    pub socket: Arc<UdpSocket>,
}

/// Zero-restart pool of bound per-WAN UDP sockets.
/// Adding, disabling, or removing a WAN updates only the affected socket while
/// leaving all other active WAN sockets untouched.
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
        let mut desired: HashMap<&str, (&WanConfig, String)> = HashMap::new();
        for w in wans {
            if w.enabled {
                if let Some(bind_ip) = resolve_wan_bind_ip(w, detected_nics, exclusions) {
                    desired.insert(w.id.as_str(), (w, bind_ip));
                }
            }
        }

        let mut removed = Vec::new();
        let existing_ids: Vec<String> = self.sockets.keys().cloned().collect();
        for id in existing_ids {
            let needs_drop = match desired.get(id.as_str()) {
                None => true,
                Some((cfg, target_bind)) => self.sockets.get(&id).is_some_and(|bound| {
                    bound.configured_ip != cfg.local_ip || bound.effective_bind_ip != *target_bind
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
            let Some((_, target_bind)) = desired.get(w.id.as_str()) else {
                continue;
            };
            let wire_id = *self.wire_id_map.entry(w.id.clone()).or_insert_with(|| {
                let id = self.next_wire_id;
                self.next_wire_id = self.next_wire_id.wrapping_add(1).max(1);
                id
            });

            match bind_wan_udp_socket(target_bind) {
                Ok(sock) => {
                    let actual_ip = sock
                        .local_addr()
                        .map(|a| a.ip().to_string())
                        .unwrap_or_else(|_| target_bind.clone());
                    info!(
                        wan_id = %w.id,
                        name = %w.name,
                        bind_ip = %actual_ip,
                        wire_wan_id = wire_id,
                        "bound WAN socket live"
                    );
                    self.sockets.insert(
                        w.id.clone(),
                        BoundWanSocket {
                            wan_id: w.id.clone(),
                            wire_wan_id: wire_id,
                            configured_ip: w.local_ip.clone(),
                            effective_bind_ip: actual_ip,
                            socket: Arc::new(sock),
                        },
                    );
                    added.push(w.id.clone());
                }
                Err(err) => {
                    warn!(
                        wan_id = %w.id,
                        bind_ip = %target_bind,
                        "failed to bind WAN socket on '{target_bind}' ({err:#}); falling back to 0.0.0.0"
                    );
                    if let Ok(sock) = bind_wan_udp_socket("0.0.0.0") {
                        self.sockets.insert(
                            w.id.clone(),
                            BoundWanSocket {
                                wan_id: w.id.clone(),
                                wire_wan_id: wire_id,
                                configured_ip: w.local_ip.clone(),
                                effective_bind_ip: "0.0.0.0".into(),
                                socket: Arc::new(sock),
                            },
                        );
                        added.push(w.id.clone());
                    }
                }
            }
        }

        (added, removed)
    }
}

fn bind_wan_udp_socket(local_ip: &str) -> Result<UdpSocket> {
    let ip: Ipv4Addr = local_ip.parse().unwrap_or(Ipv4Addr::UNSPECIFIED);
    let addr = SocketAddr::from((ip, 0));
    let raw = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
        .context("creating WAN UDP socket")?;
    raw.set_reuse_address(true).ok();
    raw.set_send_buffer_size(4 * 1024 * 1024).ok();
    raw.set_recv_buffer_size(4 * 1024 * 1024).ok();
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
                ipv4: "192.168.10.24".into(),
                is_dante_excluded: false,
                exclusion_reason: String::new(),
            },
            DetectedInterface {
                name: "Dante Audio VLAN".into(),
                ipv4: "169.254.18.40".into(),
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
            resolve_wan_bind_ip(&lifi, &nics, &excl).as_deref(),
            Some("192.168.10.24")
        );

        let dante_wan = WanConfig {
            id: "bad".into(),
            name: "Dante".into(),
            interface_name: "Dante Audio VLAN".into(),
            local_ip: "169.254.18.40".into(),
            enabled: true,
            priority: 9,
        };
        assert!(resolve_wan_bind_ip(&dante_wan, &nics, &excl).is_none());
    }
}
