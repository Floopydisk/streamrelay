use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Stable identifier for a configured WAN link (e.g. `"lifi"`, `"platinum-index"`).
pub type WanLinkId = String;

/// Health classification derived from continuous end-to-end probes to the cloud relay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LinkHealthState {
    Healthy,
    Degraded,
    Down,
}

/// Snapshot of live end-to-end telemetry for a single WAN path.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkTelemetry {
    pub wan_id: WanLinkId,
    pub enabled: bool,
    pub health: LinkHealthState,
    pub rtt_ms: f64,
    pub jitter_ms: f64,
    pub loss_pct: f64,
    pub outbound_kbps: f64,
    pub missed_probes: u32,
    pub quality_score: f64,
    pub probes_sent: u64,
    pub probes_acked: u64,
}

/// Sliding-window probe & throughput tracker for one WAN interface.
#[derive(Debug, Clone)]
pub struct ProbeTracker {
    wan_id: WanLinkId,
    enabled: bool,
    ewma_rtt_ms: Option<f64>,
    jitter_ms: f64,
    last_rtt_ms: Option<f64>,
    /// Sliding window of recent probe outcomes (`true` = ACKed, `false` = timed out/lost).
    window: VecDeque<bool>,
    window_size: usize,
    consecutive_missed: u32,
    consecutive_acked: u32,
    was_down: bool,
    probes_sent: u64,
    probes_acked: u64,
    last_ack_at: Option<Instant>,
    /// Rolling 1-second byte counter buckets for outbound bitrate calculation.
    tx_samples: VecDeque<(Instant, usize)>,
}

impl ProbeTracker {
    pub fn new(wan_id: impl Into<String>, enabled: bool) -> Self {
        Self {
            wan_id: wan_id.into(),
            enabled,
            ewma_rtt_ms: None,
            jitter_ms: 0.0,
            last_rtt_ms: None,
            window: VecDeque::with_capacity(32),
            window_size: 20,
            consecutive_missed: 0,
            consecutive_acked: 0,
            was_down: false,
            probes_sent: 0,
            probes_acked: 0,
            last_ack_at: None,
            tx_samples: VecDeque::new(),
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.consecutive_missed = 0;
            self.consecutive_acked = 0;
            self.was_down = false;
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn record_probe_sent(&mut self) {
        self.probes_sent += 1;
    }

    /// Records a successful probe ACK with measured round-trip time in milliseconds.
    pub fn record_probe_ack(&mut self, rtt_ms: f64, now: Instant) {
        self.probes_acked += 1;
        self.consecutive_missed = 0;
        self.consecutive_acked = self.consecutive_acked.saturating_add(1);
        self.last_ack_at = Some(now);

        let rtt = rtt_ms.max(0.1);
        if self.was_down && self.consecutive_acked >= 3 {
            // Link has cleanly recovered from a full outage (3 consecutive ACKs):
            // clear pre-outage failure history so it enters normal hysteresis recovery
            // immediately instead of remaining stuck Degraded for 10+ seconds.
            self.was_down = false;
            self.window.clear();
            for _ in 0..3 {
                self.window.push_back(true);
            }
            self.ewma_rtt_ms = Some(rtt);
            self.jitter_ms = 0.0;
            self.last_rtt_ms = Some(rtt);
            return;
        }

        if let Some(prev) = self.last_rtt_ms {
            let delta = (rtt - prev).abs();
            // RFC 3550 smoothed jitter estimator
            self.jitter_ms += (delta - self.jitter_ms) / 16.0;
        }
        self.last_rtt_ms = Some(rtt);

        self.ewma_rtt_ms = Some(match self.ewma_rtt_ms {
            Some(old) => old * 0.75 + rtt * 0.25,
            None => rtt,
        });

        self.push_outcome(true);
    }

    /// Records a probe that timed out without an ACK from the relay.
    pub fn record_probe_timeout(&mut self) {
        self.consecutive_acked = 0;
        self.consecutive_missed = self.consecutive_missed.saturating_add(1);
        if self.consecutive_missed >= 3 {
            self.was_down = true;
        }
        self.push_outcome(false);
    }

    /// Records outbound payload bytes transmitted over this WAN link.
    pub fn record_tx_bytes(&mut self, bytes: usize, now: Instant) {
        self.tx_samples.push_back((now, bytes));
        self.prune_tx_samples(now);
    }

    pub fn outbound_kbps(&mut self, now: Instant) -> f64 {
        self.prune_tx_samples(now);
        let total_bytes: usize = self.tx_samples.iter().map(|(_, b)| *b).sum();
        // Window spans 2 seconds for smooth bitrate readout.
        (total_bytes as f64 * 8.0) / (2.0 * 1000.0)
    }

    pub fn loss_pct(&self) -> f64 {
        if self.window.is_empty() {
            return 0.0;
        }
        let lost = self.window.iter().filter(|ok| !**ok).count();
        (lost as f64 / self.window.len() as f64) * 100.0
    }

    pub fn rtt_ms(&self) -> f64 {
        self.ewma_rtt_ms.unwrap_or(0.0)
    }

    pub fn jitter_ms(&self) -> f64 {
        self.jitter_ms
    }

    pub fn consecutive_missed(&self) -> u32 {
        self.consecutive_missed
    }

    pub fn last_ack_at(&self) -> Option<Instant> {
        self.last_ack_at
    }

    /// Evaluates current health state against policy thresholds.
    pub fn evaluate_health(
        &self,
        loss_failover_pct: f64,
        rtt_failover_ms: f64,
        missed_probes_down: u32,
    ) -> LinkHealthState {
        if !self.enabled {
            return LinkHealthState::Down;
        }
        if self.consecutive_missed >= missed_probes_down {
            return LinkHealthState::Down;
        }
        if self.probes_acked == 0 && self.probes_sent >= u64::from(missed_probes_down) {
            return LinkHealthState::Down;
        }
        let loss = self.loss_pct();
        let rtt = self.rtt_ms();
        if loss >= loss_failover_pct || rtt >= rtt_failover_ms || self.consecutive_missed > 0 {
            return LinkHealthState::Degraded;
        }
        LinkHealthState::Healthy
    }

    /// Returns a 0..=100 composite link score where 100 is ideal.
    pub fn quality_score(&self) -> f64 {
        if !self.enabled {
            return 0.0;
        }
        if self.probes_acked == 0 && self.probes_sent > 0 {
            return 0.0;
        }
        let loss_penalty = self.loss_pct() * 6.0;
        let rtt_penalty = (self.rtt_ms() / 4.0).min(45.0);
        let jitter_penalty = (self.jitter_ms * 1.2).min(20.0);
        let miss_penalty = (self.consecutive_missed as f64) * 20.0;
        (100.0 - loss_penalty - rtt_penalty - jitter_penalty - miss_penalty).clamp(0.0, 100.0)
    }

    pub fn snapshot(
        &mut self,
        now: Instant,
        loss_failover_pct: f64,
        rtt_failover_ms: f64,
        missed_probes_down: u32,
    ) -> LinkTelemetry {
        let health = self.evaluate_health(loss_failover_pct, rtt_failover_ms, missed_probes_down);
        let outbound_kbps = self.outbound_kbps(now);
        LinkTelemetry {
            wan_id: self.wan_id.clone(),
            enabled: self.enabled,
            health,
            rtt_ms: self.rtt_ms(),
            jitter_ms: self.jitter_ms(),
            loss_pct: self.loss_pct(),
            outbound_kbps,
            missed_probes: self.consecutive_missed,
            quality_score: self.quality_score(),
            probes_sent: self.probes_sent,
            probes_acked: self.probes_acked,
        }
    }

    fn push_outcome(&mut self, ok: bool) {
        if self.window.len() >= self.window_size {
            self.window.pop_front();
        }
        self.window.push_back(ok);
    }

    fn prune_tx_samples(&mut self, now: Instant) {
        let cutoff = Duration::from_secs(2);
        while let Some((ts, _)) = self.tx_samples.front() {
            if now.duration_since(*ts) > cutoff {
                self.tx_samples.pop_front();
            } else {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_ewma_rtt_loss_and_down_transition() {
        let mut tracker = ProbeTracker::new("lifi", true);
        let t0 = Instant::now();

        for i in 0..5 {
            tracker.record_probe_sent();
            tracker.record_probe_ack(18.0 + (i as f64), t0 + Duration::from_millis(i * 500));
        }
        assert_eq!(
            tracker.evaluate_health(4.0, 180.0, 3),
            LinkHealthState::Healthy
        );
        assert!(tracker.quality_score() > 80.0);

        tracker.record_probe_timeout();
        assert_eq!(
            tracker.evaluate_health(4.0, 180.0, 3),
            LinkHealthState::Degraded
        );
        tracker.record_probe_timeout();
        tracker.record_probe_timeout();
        assert_eq!(tracker.evaluate_health(4.0, 180.0, 3), LinkHealthState::Down);
    }

    #[test]
    fn unacknowledged_link_is_marked_down_after_threshold() {
        let mut tracker = ProbeTracker::new("dead-nic", true);
        for _ in 0..3 {
            tracker.record_probe_sent();
        }
        assert_eq!(tracker.evaluate_health(4.0, 180.0, 3), LinkHealthState::Down);
        assert_eq!(tracker.quality_score(), 0.0);
    }

    #[test]
    fn recovers_promptly_after_full_outage() {
        let mut tracker = ProbeTracker::new("lifi", true);
        let t0 = Instant::now();
        for i in 0..5 {
            tracker.record_probe_sent();
            tracker.record_probe_ack(20.0, t0 + Duration::from_millis(i * 500));
        }
        for _ in 0..10 {
            tracker.record_probe_sent();
            tracker.record_probe_timeout();
        }
        assert_eq!(tracker.evaluate_health(4.0, 180.0, 3), LinkHealthState::Down);

        // Internet returns: 3 consecutive ACKs should clear pre-outage losses
        for i in 0..3 {
            tracker.record_probe_sent();
            tracker.record_probe_ack(22.0, t0 + Duration::from_secs(10) + Duration::from_millis(i * 500));
        }
        assert_eq!(
            tracker.evaluate_health(4.0, 180.0, 3),
            LinkHealthState::Healthy
        );
        assert_eq!(tracker.loss_pct(), 0.0);
    }
}
