use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use proto::{PacketFlags, ReorderBuffer, ReorderConfig};
use tokio::sync::{mpsc, watch};
use tracing::info;

use crate::forwarder::ForwarderPool;
use crate::receiver::InboundDatagram;

#[derive(Debug, Clone, Copy)]
pub struct AggregatorConfig {
    pub max_window: usize,
    pub max_jitter_delay_ms: u64,
    pub metrics_interval_secs: u64,
}

/// Active return route entry for a stream so upstream responses (SRT ACKs, RTMP handshakes)
/// always flow back to the client's currently active WAN endpoint even mid-failover.
#[derive(Debug, Clone)]
pub struct ActiveReturnRoute {
    pub primary_src: SocketAddr,
    pub primary_wan_id: u16,
    pub backup_srcs: Vec<(u16, SocketAddr, Instant)>,
    pub updated_at: Instant,
}

/// Thread-safe routing table mapping `stream_id` -> live client WAN socket address(es).
#[derive(Default)]
pub struct ReturnRouteTable {
    inner: RwLock<HashMap<u32, ActiveReturnRoute>>,
}

impl ReturnRouteTable {
    pub fn observe(&self, stream_id: u32, wan_id: u16, src: SocketAddr, now: Instant) {
        let Ok(mut map) = self.inner.write() else {
            return;
        };
        let entry = map.entry(stream_id).or_insert_with(|| ActiveReturnRoute {
            primary_src: src,
            primary_wan_id: wan_id,
            backup_srcs: Vec::new(),
            updated_at: now,
        });

        if entry.primary_wan_id != wan_id {
            // Preserve previous path as backup for a short window during failover/bursts
            let prev = (entry.primary_wan_id, entry.primary_src, entry.updated_at);
            entry.backup_srcs.retain(|(id, _, _)| *id != prev.0 && *id != wan_id);
            entry.backup_srcs.push(prev);
        }
        entry.primary_wan_id = wan_id;
        entry.primary_src = src;
        entry.updated_at = now;
        entry
            .backup_srcs
            .retain(|(_, _, ts)| now.saturating_duration_since(*ts) < Duration::from_secs(30));
    }

    /// Returns the active client WAN endpoint for return traffic, plus an optional fresh backup
    /// endpoint if a duplicate/failover path was recently active.
    pub fn return_targets(&self, stream_id: u32) -> Vec<(u16, SocketAddr)> {
        let Ok(map) = self.inner.read() else {
            return Vec::new();
        };
        let Some(route) = map.get(&stream_id) else {
            return Vec::new();
        };
        let mut out = vec![(route.primary_wan_id, route.primary_src)];
        let now = Instant::now();
        if let Some((b_wan, b_addr, _)) = route
            .backup_srcs
            .iter()
            .find(|(_, _, ts)| now.saturating_duration_since(*ts) < Duration::from_secs(5))
        {
            out.push((*b_wan, *b_addr));
        }
        out
    }
}

struct StreamState {
    reorder: ReorderBuffer,
    last_wan_id: Option<u16>,
    last_src: Option<SocketAddr>,
    path_switches: u64,
}

/// Aggregates packets arriving across multiple Windows WAN paths per `stream_id`,
/// deduplicates burst copies, smooths out-of-order arrival skew, maintains live return routes,
/// and emits a single uninterrupted byte stream into [`ForwarderPool`].
pub struct StreamAggregator {
    config: AggregatorConfig,
    forwarders: Arc<ForwarderPool>,
    return_routes: Arc<ReturnRouteTable>,
    streams: HashMap<u32, StreamState>,
}

impl StreamAggregator {
    pub fn new(
        config: AggregatorConfig,
        forwarders: Arc<ForwarderPool>,
        return_routes: Arc<ReturnRouteTable>,
    ) -> Self {
        Self {
            config,
            forwarders,
            return_routes,
            streams: HashMap::new(),
        }
    }

    pub async fn run(
        mut self,
        mut rx: mpsc::Receiver<InboundDatagram>,
        shutdown: &mut watch::Receiver<bool>,
    ) {
        let mut flush_tick = tokio::time::interval(Duration::from_millis(10));
        let mut metrics_tick =
            tokio::time::interval(Duration::from_secs(self.config.metrics_interval_secs.max(1)));

        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                maybe_dgram = rx.recv() => {
                    let Some(dgram) = maybe_dgram else {
                        break;
                    };
                    self.handle_datagram(dgram).await;
                }
                _ = flush_tick.tick() => {
                    self.flush_all_expired().await;
                }
                _ = metrics_tick.tick() => {
                    self.log_health_summary();
                }
            }
        }
    }

    async fn handle_datagram(&mut self, dgram: InboundDatagram) {
        let now = Instant::now();
        let stream_id = dgram.packet.header.stream_id;
        let wan_id = dgram.packet.header.wan_id;
        let seq_no = dgram.packet.header.seq_no;
        let flags = dgram.packet.header.flags;

        // Always update the live return route table so upstream responses reach the active WAN.
        self.return_routes
            .observe(stream_id, wan_id, dgram.src_addr, now);

        let reorder_cfg = ReorderConfig {
            max_window: self.config.max_window,
            max_jitter_delay: Duration::from_millis(self.config.max_jitter_delay_ms),
        };

        let state = self.streams.entry(stream_id).or_insert_with(|| StreamState {
            reorder: ReorderBuffer::new(reorder_cfg),
            last_wan_id: None,
            last_src: None,
            path_switches: 0,
        });

        if flags.contains(PacketFlags::STREAM_RESET) {
            info!(
                stream_id,
                wan_id,
                src = %dgram.src_addr,
                "received STREAM_RESET — resetting reorder sequence window for new session"
            );
            state.reorder.reset();
            if !flags.contains(PacketFlags::DATA) {
                return;
            }
        }

        if let Some(prev_wan) = state.last_wan_id {
            if prev_wan != wan_id && !flags.contains(PacketFlags::DUPLICATE) {
                state.path_switches += 1;
                info!(
                    stream_id,
                    from_wan = prev_wan,
                    to_wan = wan_id,
                    src = %dgram.src_addr,
                    "absorbed client-side WAN path switch without resetting outbound stream"
                );
            }
        }
        if !flags.contains(PacketFlags::DUPLICATE) {
            state.last_wan_id = Some(wan_id);
            state.last_src = Some(dgram.src_addr);
        }

        let ready = state.reorder.push(seq_no, dgram.packet.payload, now);
        for payload in ready {
            self.forwarders.forward(stream_id, payload).await;
        }
    }

    async fn flush_all_expired(&mut self) {
        let now = Instant::now();
        let mut to_forward = Vec::new();
        for (&stream_id, state) in &mut self.streams {
            let ready = state.reorder.flush_expired(now);
            for payload in ready {
                to_forward.push((stream_id, payload));
            }
        }
        for (stream_id, payload) in to_forward {
            self.forwarders.forward(stream_id, payload).await;
        }
    }

    fn log_health_summary(&self) {
        if self.streams.is_empty() {
            info!("relay idle: waiting for Windows agent streams/probes");
            return;
        }
        for (&stream_id, state) in &self.streams {
            let m = state.reorder.metrics();
            info!(
                stream_id,
                active_wan = ?state.last_wan_id,
                emitted = m.packets_emitted,
                reordered = m.reordered_packets,
                deduped = m.duplicates_dropped,
                gaps_skipped = m.gaps_skipped,
                buffered = m.buffered_count,
                path_switches = state.path_switches,
                "stream reorder telemetry"
            );
        }
    }
}
