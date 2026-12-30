use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use bytes::Bytes;
use serde::{Deserialize, Serialize};

/// Configuration for the multi-path reorder and deduplication engine.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ReorderConfig {
    /// Maximum number of buffered future packets held waiting for missing predecessors.
    pub max_window: usize,
    /// Maximum time to wait for a missing sequence number before advancing past the gap.
    pub max_jitter_delay: Duration,
    /// If no packet has been emitted for this long and an older sequence arrives (e.g. after
    /// client restart), automatically resynchronize sequence tracking instead of dropping forever.
    #[serde(default = "default_idle_resync")]
    pub idle_resync_timeout: Duration,
}

fn default_idle_resync() -> Duration {
    Duration::from_secs(10)
}

impl Default for ReorderConfig {
    fn default() -> Self {
        Self {
            max_window: 2048,
            max_jitter_delay: Duration::from_millis(60),
            idle_resync_timeout: Duration::from_secs(10),
        }
    }
}

/// Telemetry counters produced by [`ReorderBuffer`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReorderMetrics {
    pub packets_emitted: u64,
    pub in_order_packets: u64,
    pub reordered_packets: u64,
    pub duplicates_dropped: u64,
    pub gaps_skipped: u64,
    pub resyncs: u64,
    pub buffered_count: usize,
}

struct BufferedFrame {
    payload: Bytes,
    arrived_at: Instant,
}

/// Sequence-based out-of-order reassembly buffer with duplicate suppression, bounded jitter wait,
/// and automatic idle-gap resynchronization after sender restarts.
pub struct ReorderBuffer {
    config: ReorderConfig,
    next_expected_seq: Option<u64>,
    last_emitted_at: Option<Instant>,
    pending: BTreeMap<u64, BufferedFrame>,
    recent_emitted: VecDeque<u64>,
    metrics: ReorderMetrics,
}

impl ReorderBuffer {
    pub fn new(config: ReorderConfig) -> Self {
        Self {
            config,
            next_expected_seq: None,
            last_emitted_at: None,
            pending: BTreeMap::new(),
            recent_emitted: VecDeque::with_capacity(config.max_window.max(64)),
            metrics: ReorderMetrics::default(),
        }
    }

    pub fn update_config(&mut self, config: ReorderConfig) {
        self.config = config;
    }

    pub fn metrics(&self) -> ReorderMetrics {
        let mut m = self.metrics;
        m.buffered_count = self.pending.len();
        m
    }

    pub fn next_expected_seq(&self) -> Option<u64> {
        self.next_expected_seq
    }

    /// Resets sequence synchronization for a fresh encoder session while preserving lifetime counters.
    pub fn reset(&mut self) {
        self.next_expected_seq = None;
        self.last_emitted_at = None;
        self.pending.clear();
        self.recent_emitted.clear();
    }

    /// Inserts a received packet payload at `seq_no` and returns all newly ready payloads in order.
    pub fn push(&mut self, seq_no: u64, payload: Bytes, now: Instant) -> Vec<Bytes> {
        let mut ready = Vec::new();

        let expected = match self.next_expected_seq {
            None => {
                self.next_expected_seq = Some(seq_no.wrapping_add(1));
                self.last_emitted_at = Some(now);
                self.record_emitted(seq_no);
                self.metrics.in_order_packets += 1;
                self.metrics.packets_emitted += 1;
                ready.push(payload);
                return ready;
            }
            Some(exp) => exp,
        };

        if seq_no < expected {
            // Check whether the stream was idle long enough that this represents a restarted sender.
            if let Some(last) = self.last_emitted_at {
                if now.saturating_duration_since(last) >= self.config.idle_resync_timeout {
                    self.pending.clear();
                    self.recent_emitted.clear();
                    self.next_expected_seq = Some(seq_no.wrapping_add(1));
                    self.last_emitted_at = Some(now);
                    self.record_emitted(seq_no);
                    self.metrics.resyncs += 1;
                    self.metrics.in_order_packets += 1;
                    self.metrics.packets_emitted += 1;
                    ready.push(payload);
                    return ready;
                }
            }
            // Late or duplicate packet from a slower backup path or burst redundancy copy.
            self.metrics.duplicates_dropped += 1;
            return ready;
        }

        if seq_no == expected {
            self.metrics.in_order_packets += 1;
            self.metrics.packets_emitted += 1;
            self.record_emitted(seq_no);
            self.last_emitted_at = Some(now);
            self.next_expected_seq = Some(seq_no.wrapping_add(1));
            ready.push(payload);
            self.drain_contiguous(&mut ready, now);
            return ready;
        }

        // Future packet (seq_no > expected): deduplicate if already buffered.
        if self.pending.contains_key(&seq_no) {
            self.metrics.duplicates_dropped += 1;
            return ready;
        }

        self.pending.insert(
            seq_no,
            BufferedFrame {
                payload,
                arrived_at: now,
            },
        );

        while self.pending.len() > self.config.max_window {
            self.advance_past_gap(&mut ready, now);
        }

        ready
    }

    /// Flushes buffered frames whose predecessor gap has exceeded `max_jitter_delay`.
    pub fn flush_expired(&mut self, now: Instant) -> Vec<Bytes> {
        let mut ready = Vec::new();
        loop {
            let expired = match self.pending.first_key_value() {
                Some((_, frame)) => {
                    now.saturating_duration_since(frame.arrived_at) >= self.config.max_jitter_delay
                }
                None => false,
            };
            if !expired {
                break;
            }
            self.advance_past_gap(&mut ready, now);
        }
        ready
    }

    fn advance_past_gap(&mut self, ready: &mut Vec<Bytes>, now: Instant) {
        if let Some((first_seq, frame)) = self.pending.pop_first() {
            if let Some(expected) = self.next_expected_seq {
                if first_seq > expected {
                    self.metrics.gaps_skipped += first_seq - expected;
                }
            }
            self.metrics.reordered_packets += 1;
            self.metrics.packets_emitted += 1;
            self.record_emitted(first_seq);
            self.last_emitted_at = Some(now);
            self.next_expected_seq = Some(first_seq.wrapping_add(1));
            ready.push(frame.payload);
            self.drain_contiguous(ready, now);
        }
    }

    fn drain_contiguous(&mut self, ready: &mut Vec<Bytes>, now: Instant) {
        while let Some(expected) = self.next_expected_seq {
            if let Some(frame) = self.pending.remove(&expected) {
                self.metrics.reordered_packets += 1;
                self.metrics.packets_emitted += 1;
                self.record_emitted(expected);
                self.last_emitted_at = Some(now);
                self.next_expected_seq = Some(expected.wrapping_add(1));
                ready.push(frame.payload);
            } else {
                break;
            }
        }
    }

    fn record_emitted(&mut self, seq: u64) {
        if self.recent_emitted.len() >= self.config.max_window.max(64) {
            self.recent_emitted.pop_front();
        }
        self.recent_emitted.push_back(seq);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reorders_out_of_order_and_drops_duplicates() {
        let mut rb = ReorderBuffer::new(ReorderConfig {
            max_window: 16,
            max_jitter_delay: Duration::from_millis(50),
            idle_resync_timeout: Duration::from_secs(10),
        });
        let t0 = Instant::now();

        assert_eq!(rb.push(1, Bytes::from_static(b"p1"), t0), vec![Bytes::from_static(b"p1")]);
        assert!(rb.push(1, Bytes::from_static(b"p1"), t0).is_empty());
        assert!(rb.push(3, Bytes::from_static(b"p3"), t0).is_empty());
        assert!(rb.push(3, Bytes::from_static(b"p3"), t0).is_empty());
        let emitted = rb.push(2, Bytes::from_static(b"p2"), t0);
        assert_eq!(
            emitted,
            vec![Bytes::from_static(b"p2"), Bytes::from_static(b"p3")]
        );

        let m = rb.metrics();
        assert_eq!(m.packets_emitted, 3);
        assert_eq!(m.duplicates_dropped, 2);
        assert_eq!(m.gaps_skipped, 0);
        assert_eq!(m.buffered_count, 0);
    }

    #[test]
    fn skips_permanent_gap_after_jitter_timeout() {
        let mut rb = ReorderBuffer::new(ReorderConfig {
            max_window: 16,
            max_jitter_delay: Duration::from_millis(40),
            idle_resync_timeout: Duration::from_secs(10),
        });
        let t0 = Instant::now();

        assert_eq!(rb.push(10, Bytes::from_static(b"a"), t0).len(), 1);
        assert!(rb.push(12, Bytes::from_static(b"c"), t0).is_empty());
        assert!(rb.push(13, Bytes::from_static(b"d"), t0).is_empty());
        assert!(rb.flush_expired(t0 + Duration::from_millis(20)).is_empty());

        let flushed = rb.flush_expired(t0 + Duration::from_millis(45));
        assert_eq!(
            flushed,
            vec![Bytes::from_static(b"c"), Bytes::from_static(b"d")]
        );
        assert_eq!(rb.metrics().gaps_skipped, 1);
    }

    #[test]
    fn resyncs_after_idle_gap_when_sender_restarts() {
        let mut rb = ReorderBuffer::new(ReorderConfig {
            max_window: 16,
            max_jitter_delay: Duration::from_millis(40),
            idle_resync_timeout: Duration::from_secs(5),
        });
        let t0 = Instant::now();
        assert_eq!(rb.push(5000, Bytes::from_static(b"old"), t0).len(), 1);
        // Immediate older packet is dropped as duplicate
        assert!(rb.push(1, Bytes::from_static(b"dup"), t0 + Duration::from_secs(1)).is_empty());
        // After 6s idle gap, restarted sender starting at seq 1 resyncs cleanly
        let resynced = rb.push(1, Bytes::from_static(b"fresh"), t0 + Duration::from_secs(6));
        assert_eq!(resynced, vec![Bytes::from_static(b"fresh")]);
        assert_eq!(rb.metrics().resyncs, 1);
    }
}
