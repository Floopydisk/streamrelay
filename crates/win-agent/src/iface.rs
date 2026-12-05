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

/// Live bound UDP socket paired with its numeric wire `wan_id` and configured bind IP.
pub struct BoundWanSocket {
    pub wan_id: String,
    pub wire_wan_id: u16,
    pub local_ip: String,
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

    /// Reconciles active WAN sockets in place against the latest live `WanConfig` list.
    /// Returns `(added_ids, removed_ids)`.
    pub fn reconcile(&mut self, wans: &[WanConfig]) -> (Vec<String>, Vec<String>) {
        let mut desired: HashMap<&str, &WanConfig> = HashMap::new();
        for w in wans {
            if w.enabled {
                desired.insert(w.id.as_str(), w);
            }
        }

        let mut removed = Vec::new();
        let existing_ids: Vec<String> = self.sockets.keys().cloned().collect();
        for id in existing_ids {
            let needs_drop = match desired.get(id.as_str()) {
                None => true,
                Some(cfg) => self
                    .sockets
                    .get(&id)
                    .is_some_and(|bound| bound.local_ip != cfg.local_ip),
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
            let wire_id = *self.wire_id_map.entry(w.id.clone()).or_insert_with(|| {
                let id = self.next_wire_id;
                self.next_wire_id = self.next_wire_id.wrapping_add(1).max(1);
                id
            });

            match bind_wan_udp_socket(&w.local_ip) {
                Ok(sock) => {
                    info!(
                        wan_id = %w.id,
                        name = %w.name,
                        bind_ip = %w.local_ip,
                        wire_wan_id = wire_id,
                        "bound WAN socket live"
                    );
                    self.sockets.insert(
                        w.id.clone(),
                        BoundWanSocket {
                            wan_id: w.id.clone(),
                            wire_wan_id: wire_id,
                            local_ip: w.local_ip.clone(),
                            socket: Arc::new(sock),
                        },
                    );
                    added.push(w.id.clone());
                }
                Err(err) => {
                    warn!(
                        wan_id = %w.id,
                        bind_ip = %w.local_ip,
                        "failed to bind WAN socket on configured IP ({err:#}); falling back to 0.0.0.0"
                    );
                    if let Ok(sock) = bind_wan_udp_socket("0.0.0.0") {
                        self.sockets.insert(
                            w.id.clone(),
                            BoundWanSocket {
                                wan_id: w.id.clone(),
                                wire_wan_id: wire_id,
                                local_ip: w.local_ip.clone(),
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
    let ip: Ipv4Addr = local_ip
        .parse()
        .unwrap_or(Ipv4Addr::UNSPECIFIED);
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
}
