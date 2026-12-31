use std::collections::VecDeque;
use std::time::Instant;

use serde::{Deserialize, Serialize};

/// Packet item queued for priority WAN transmission.
#[derive(Debug, Clone)]
pub struct QueuedPacket {
    pub stream_id: u32,
    pub is_tier1: bool,
    pub is_keyframe_or_control: bool,
    pub payload: Vec<u8>,
}

/// Shaping and capacity bounds for the Tier 1 / Tier 2 priority queue.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct QueueConfig {
    pub tier1_capacity: usize,
    pub tier2_capacity: usize,
    /// Optional token-bucket cap for Tier 2 outbound throughput (kbps) so background
    /// traffic cannot starve broadcast encoders on shared links.
    pub tier2_max_kbps: u64,
}

impl Default for QueueConfig {
    fn default() -> Self {
        Self {
            tier1_capacity: 4096,
            tier2_capacity: 1024,
            tier2_max_kbps: 25_000,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct QueueMetrics {
    pub tier1_enqueued: u64,
    pub tier1_dropped: u64,
    pub tier2_enqueued: u64,
    pub tier2_dropped: u64,
    pub tier2_throttled: u64,
}

/// Strict priority queue giving Tier 1 live broadcast packets unconditional precedence
/// over Tier 2 background/standard traffic, with token-bucket shaping on Tier 2.
pub struct PrioritySteeringQueue {
    config: QueueConfig,
    tier1: VecDeque<QueuedPacket>,
    tier2: VecDeque<QueuedPacket>,
    tier2_tokens_bytes: f64,
    last_refill: Instant,
    metrics: QueueMetrics,
}

impl PrioritySteeringQueue {
    pub fn new(config: QueueConfig) -> Self {
        let burst_bytes = ((config.tier2_max_kbps as f64) * 125.0).max(16_384.0);
        Self {
            config,
            tier1: VecDeque::with_capacity(config.tier1_capacity.min(512)),
            tier2: VecDeque::with_capacity(config.tier2_capacity.min(256)),
            tier2_tokens_bytes: burst_bytes,
            last_refill: Instant::now(),
            metrics: QueueMetrics::default(),
        }
    }

    pub fn update_config(&mut self, config: QueueConfig) {
        self.config = config;
    }

    pub fn enqueue(&mut self, packet: QueuedPacket) -> bool {
        if packet.is_tier1 {
            if self.config.tier1_capacity == 0 {
                self.metrics.tier1_dropped += 1;
                return false;
            }
            if self.tier1.len() >= self.config.tier1_capacity {
                // Head-drop oldest stale packet so live broadcast keyframes & SRT handshakes
                // are never blocked behind stale pre-outage backlog.
                self.tier1.pop_front();
                self.metrics.tier1_dropped += 1;
            }
            self.metrics.tier1_enqueued += 1;
            self.tier1.push_back(packet);
            true
        } else {
            if self.config.tier2_capacity == 0 {
                self.metrics.tier2_dropped += 1;
                return false;
            }
            if self.tier2.len() >= self.config.tier2_capacity {
                self.tier2.pop_front();
                self.metrics.tier2_dropped += 1;
            }
            self.metrics.tier2_enqueued += 1;
            self.tier2.push_back(packet);
            true
        }
    }

    /// Removes all queued frames for `stream_id` (invoked on STREAM_RESET / encoder reconnect).
    pub fn purge_stream(&mut self, stream_id: u32) {
        self.tier1.retain(|p| p.stream_id != stream_id);
        self.tier2.retain(|p| p.stream_id != stream_id);
    }

    /// Clears all queued packets (e.g., when no WAN or relay address is reachable).
    pub fn clear(&mut self) {
        self.tier1.clear();
        self.tier2.clear();
    }

    /// Dequeues the next packet to transmit, always draining Tier 1 first before considering Tier 2.
    pub fn dequeue(&mut self, now: Instant) -> Option<QueuedPacket> {
        if let Some(p) = self.tier1.pop_front() {
            return Some(p);
        }

        let next_len = self.tier2.front()?.payload.len() as f64;
        self.refill_tokens(now);
        if self.config.tier2_max_kbps == 0 || self.tier2_tokens_bytes >= next_len {
            self.tier2_tokens_bytes = (self.tier2_tokens_bytes - next_len).max(0.0);
            self.tier2.pop_front()
        } else {
            self.metrics.tier2_throttled += 1;
            None
        }
    }

    pub fn len(&self) -> usize {
        self.tier1.len() + self.tier2.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tier1.is_empty() && self.tier2.is_empty()
    }

    pub fn metrics(&self) -> QueueMetrics {
        self.metrics
    }

    fn refill_tokens(&mut self, now: Instant) {
        let dt = now.saturating_duration_since(self.last_refill).as_secs_f64();
        self.last_refill = now;
        let bytes_per_sec = (self.config.tier2_max_kbps as f64) * 125.0; // kbps -> bytes/sec
        let max_burst = bytes_per_sec.max(16_384.0);
        self.tier2_tokens_bytes = (self.tier2_tokens_bytes + dt * bytes_per_sec).min(max_burst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strictly_prioritizes_tier1_over_tier2() {
        let mut q = PrioritySteeringQueue::new(QueueConfig::default());
        let now = Instant::now();

        q.enqueue(QueuedPacket {
            stream_id: 99,
            is_tier1: false,
            is_keyframe_or_control: false,
            payload: vec![2; 100],
        });
        q.enqueue(QueuedPacket {
            stream_id: 1,
            is_tier1: true,
            is_keyframe_or_control: true,
            payload: vec![1; 100],
        });

        let first = q.dequeue(now).unwrap();
        assert!(first.is_tier1);
        assert_eq!(first.stream_id, 1);

        let second = q.dequeue(now).unwrap();
        assert!(!second.is_tier1);
        assert_eq!(second.stream_id, 99);
    }
}
