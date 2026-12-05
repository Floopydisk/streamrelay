use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::info;

use crate::probe::{LinkHealthState, LinkTelemetry, ProbeTracker, WanLinkId};

/// Steering behavior controlling bandwidth usage vs. redundancy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteeringMode {
    /// Default: Tier 1 broadcast on Primary ISP, Tier 2/other traffic on Secondary ISP,
    /// with instant automatic failover if Primary degrades or drops.
    PrimarySecondarySplit,
    /// Routes all tunneled traffic through Primary and only touches Secondary on failover.
    FailoverOnly,
    /// Steady-state Primary + Secondary split, plus burst packet duplication to Secondary
    /// whenever Primary shows early degradation or for keyframe/control bursts.
    SelectiveBurstRedundancy,
}

impl Default for SteeringMode {
    fn default() -> Self {
        Self::PrimarySecondarySplit
    }
}

/// Logical role assigned to a WAN link in the live routing table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WanRole {
    PrimaryActive,
    PrimaryRecovering,
    StandbySecondary,
    FailoverActive,
    Degraded,
    Down,
    Disabled,
}

/// Configurable thresholds and anti-flapping hysteresis settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyConfig {
    pub mode: SteeringMode,
    pub primary_wan: Option<WanLinkId>,
    pub secondary_wan: Option<WanLinkId>,
    pub loss_failover_pct: f64,
    pub rtt_failover_ms: f64,
    pub missed_probes_down: u32,
    pub recovery_stability_secs: u64,
    pub burst_redundancy_loss_pct: f64,
    pub burst_redundancy_rtt_ms: f64,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            mode: SteeringMode::PrimarySecondarySplit,
            primary_wan: Some("lifi".to_string()),
            secondary_wan: Some("platinum-index".to_string()),
            loss_failover_pct: 4.0,
            rtt_failover_ms: 180.0,
            missed_probes_down: 3,
            recovery_stability_secs: 8,
            burst_redundancy_loss_pct: 1.5,
            burst_redundancy_rtt_ms: 95.0,
        }
    }
}

/// Routing decision returned for a single outbound packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteeringDecision {
    /// Primary target WAN link(s). Normally length 1; length 2 only during selective burst redundancy.
    pub target_wans: Vec<WanLinkId>,
    pub duplicated: bool,
}

/// Structured audit entry for failover, recovery, or live topology change.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailoverEvent {
    pub severity: String,
    pub summary: String,
}

/// Live steering policy controller supporting zero-restart WAN add/remove, role changes,
/// fast failover, and anti-flapping recovery hysteresis.
pub struct SteeringPolicy {
    config: PolicyConfig,
    links: BTreeMap<WanLinkId, ProbeTracker>,
    active_tier1_wan: Option<WanLinkId>,
    active_tier2_wan: Option<WanLinkId>,
    /// Tracks when the preferred Primary WAN first became Healthy after a failover,
    /// enforcing `recovery_stability_secs` hysteresis before switching Tier 1 back.
    primary_healthy_since: Option<Instant>,
    events: Vec<FailoverEvent>,
}

impl SteeringPolicy {
    pub fn new(config: PolicyConfig) -> Self {
        Self {
            config,
            links: BTreeMap::new(),
            active_tier1_wan: None,
            active_tier2_wan: None,
            primary_healthy_since: None,
            events: Vec::new(),
        }
    }

    pub fn config(&self) -> &PolicyConfig {
        &self.config
    }

    pub fn active_tier1_wan(&self) -> Option<&str> {
        self.active_tier1_wan.as_deref()
    }

    pub fn active_tier2_wan(&self) -> Option<&str> {
        self.active_tier2_wan.as_deref()
    }

    pub fn is_in_failover(&self) -> bool {
        match (&self.config.primary_wan, &self.active_tier1_wan) {
            (Some(preferred), Some(active)) => preferred != active,
            _ => false,
        }
    }

    pub fn primary_recovery_remaining_secs(&self, now: Instant) -> Option<u64> {
        if !self.is_in_failover() {
            return None;
        }
        let since = self.primary_healthy_since?;
        let required = Duration::from_secs(self.config.recovery_stability_secs);
        let elapsed = now.duration_since(since);
        if elapsed >= required {
            Some(0)
        } else {
            Some((required - elapsed).as_secs() + 1)
        }
    }

    /// Registers or updates a WAN link live without disturbing other active paths.
    pub fn upsert_wan(&mut self, wan_id: impl Into<String>, enabled: bool, now: Instant) {
        let id = wan_id.into();
        if let Some(existing) = self.links.get_mut(&id) {
            existing.set_enabled(enabled);
        } else {
            self.links.insert(id.clone(), ProbeTracker::new(id.clone(), enabled));
            self.push_event("info", format!("Added WAN link '{id}' (enabled={enabled})"));
        }
        self.recompute_routes(now);
    }

    /// Removes a WAN link live, immediately migrating any active traffic to a healthy survivor.
    pub fn remove_wan(&mut self, wan_id: &str, now: Instant) {
        if self.links.remove(wan_id).is_some() {
            if self.config.primary_wan.as_deref() == Some(wan_id) {
                self.config.primary_wan = None;
            }
            if self.config.secondary_wan.as_deref() == Some(wan_id) {
                self.config.secondary_wan = None;
            }
            self.push_event("warn", format!("Removed WAN link '{wan_id}' from active pool"));
            self.recompute_routes(now);
        }
    }

    pub fn set_primary_wan(&mut self, wan_id: Option<WanLinkId>, now: Instant) {
        self.config.primary_wan = wan_id.clone();
        self.primary_healthy_since = None;
        self.push_event(
            "info",
            format!(
                "Primary ISP assigned to {}",
                wan_id.as_deref().unwrap_or("auto")
            ),
        );
        self.recompute_routes(now);
    }

    pub fn set_secondary_wan(&mut self, wan_id: Option<WanLinkId>, now: Instant) {
        self.config.secondary_wan = wan_id.clone();
        self.push_event(
            "info",
            format!(
                "Secondary ISP assigned to {}",
                wan_id.as_deref().unwrap_or("auto")
            ),
        );
        self.recompute_routes(now);
    }

    pub fn set_mode(&mut self, mode: SteeringMode, now: Instant) {
        self.config.mode = mode;
        self.push_event("info", format!("Steering mode changed to {mode:?}"));
        self.recompute_routes(now);
    }

    pub fn update_config(&mut self, config: PolicyConfig, now: Instant) {
        self.config = config;
        self.recompute_routes(now);
    }

    pub fn tracker_mut(&mut self, wan_id: &str) -> Option<&mut ProbeTracker> {
        self.links.get_mut(wan_id)
    }

    pub fn record_probe_ack(&mut self, wan_id: &str, rtt_ms: f64, now: Instant) {
        if let Some(t) = self.links.get_mut(wan_id) {
            t.record_probe_ack(rtt_ms, now);
        }
        self.recompute_routes(now);
    }

    pub fn record_probe_timeout(&mut self, wan_id: &str, now: Instant) {
        if let Some(t) = self.links.get_mut(wan_id) {
            t.record_probe_timeout();
        }
        self.recompute_routes(now);
    }

    pub fn record_tx_bytes(&mut self, wan_id: &str, bytes: usize, now: Instant) {
        if let Some(t) = self.links.get_mut(wan_id) {
            t.record_tx_bytes(bytes, now);
        }
    }

    pub fn drain_events(&mut self) -> Vec<FailoverEvent> {
        std::mem::take(&mut self.events)
    }

    /// Re-evaluates active Tier 1 and Tier 2 WAN assignments with anti-flapping hysteresis.
    pub fn recompute_routes(&mut self, now: Instant) {
        let prev_tier1 = self.active_tier1_wan.clone();
        let preferred_primary = self.config.primary_wan.clone();
        let preferred_secondary = self.config.secondary_wan.clone();

        let primary_health = preferred_primary
            .as_deref()
            .and_then(|id| self.link_health(id));

        // 1. Determine active Tier 1 link (broadcast streams).
        let new_tier1 = match (preferred_primary.as_deref(), primary_health) {
            (Some(prim), Some(LinkHealthState::Healthy)) => {
                if prev_tier1.as_deref() == Some(prim) || prev_tier1.is_none() {
                    self.primary_healthy_since = None;
                    Some(prim.to_string())
                } else {
                    // We are currently failed over; wait for hysteresis stability window
                    // unless the current failover link itself is no longer healthy.
                    let current_still_healthy = prev_tier1
                        .as_deref()
                        .and_then(|id| self.link_health(id))
                        == Some(LinkHealthState::Healthy);

                    if !current_still_healthy {
                        self.primary_healthy_since = None;
                        Some(prim.to_string())
                    } else {
                        let since = *self.primary_healthy_since.get_or_insert(now);
                        let stability = Duration::from_secs(self.config.recovery_stability_secs);
                        if now.duration_since(since) >= stability {
                            self.primary_healthy_since = None;
                            Some(prim.to_string())
                        } else {
                            prev_tier1.clone()
                        }
                    }
                }
            }
            (Some(prim), Some(LinkHealthState::Degraded | LinkHealthState::Down)) => {
                self.primary_healthy_since = None;
                // Prefer healthy secondary, else best healthy link, else best degraded link.
                self.pick_best_fallback(Some(prim))
                    .or_else(|| {
                        if self.is_enabled(prim) {
                            Some(prim.to_string())
                        } else {
                            None
                        }
                    })
            }
            _ => {
                self.primary_healthy_since = None;
                self.pick_best_fallback(None)
            }
        };

        if new_tier1 != prev_tier1 {
            match (&prev_tier1, &new_tier1) {
                (Some(old), Some(new)) => {
                    let is_return = preferred_primary.as_deref() == Some(new.as_str());
                    let sev = if is_return { "ok" } else { "alert" };
                    let msg = if is_return {
                        format!("Primary '{new}' stabilized — restored Tier 1 broadcast from '{old}'")
                    } else {
                        format!("FAILOVER: Shifted Tier 1 broadcast from '{old}' -> '{new}'")
                    };
                    info!("{msg}");
                    self.push_event(sev, msg);
                }
                (None, Some(new)) => {
                    self.push_event("ok", format!("Active Tier 1 broadcast path bound to '{new}'"));
                }
                (Some(old), None) => {
                    self.push_event(
                        "alert",
                        format!("No healthy WAN available after losing '{old}'"),
                    );
                }
                (None, None) => {}
            }
        }

        self.active_tier1_wan = new_tier1.clone();

        // 2. Determine active Tier 2 link (non-broadcast / background traffic).
        self.active_tier2_wan = match self.config.mode {
            SteeringMode::FailoverOnly => new_tier1,
            SteeringMode::PrimarySecondarySplit | SteeringMode::SelectiveBurstRedundancy => {
                if let Some(sec) = preferred_secondary.as_deref() {
                    if self.is_usable(sec) {
                        Some(sec.to_string())
                    } else {
                        self.pick_best_fallback(new_tier1.as_deref())
                            .or(new_tier1)
                    }
                } else {
                    self.pick_best_fallback(new_tier1.as_deref())
                        .or(new_tier1)
                }
            }
        };
    }

    /// Computes which WAN link(s) should transmit an outbound packet right now.
    pub fn select_paths(&self, is_tier1: bool, is_keyframe_or_control: bool) -> SteeringDecision {
        if !is_tier1 {
            return SteeringDecision {
                target_wans: self.active_tier2_wan.iter().cloned().collect(),
                duplicated: false,
            };
        }

        let Some(primary_active) = self.active_tier1_wan.as_ref() else {
            return SteeringDecision {
                target_wans: Vec::new(),
                duplicated: false,
            };
        };

        if self.config.mode == SteeringMode::SelectiveBurstRedundancy {
            let needs_burst = is_keyframe_or_control || self.is_burst_triggered(primary_active);
            if needs_burst {
                if let Some(backup) = self.pick_best_fallback(Some(primary_active)) {
                    if backup != *primary_active {
                        return SteeringDecision {
                            target_wans: vec![primary_active.clone(), backup],
                            duplicated: true,
                        };
                    }
                }
            }
        }

        SteeringDecision {
            target_wans: vec![primary_active.clone()],
            duplicated: false,
        }
    }

    pub fn wan_role(&self, wan_id: &str) -> WanRole {
        let Some(tracker) = self.links.get(wan_id) else {
            return WanRole::Disabled;
        };
        if !tracker.is_enabled() {
            return WanRole::Disabled;
        }
        let health = tracker.evaluate_health(
            self.config.loss_failover_pct,
            self.config.rtt_failover_ms,
            self.config.missed_probes_down,
        );
        if health == LinkHealthState::Down {
            return WanRole::Down;
        }
        if self.active_tier1_wan.as_deref() == Some(wan_id) {
            if self.config.primary_wan.as_deref() == Some(wan_id) {
                return WanRole::PrimaryActive;
            }
            return WanRole::FailoverActive;
        }
        if self.config.primary_wan.as_deref() == Some(wan_id) && self.primary_healthy_since.is_some()
        {
            return WanRole::PrimaryRecovering;
        }
        if health == LinkHealthState::Degraded {
            return WanRole::Degraded;
        }
        WanRole::StandbySecondary
    }

    pub fn telemetry_snapshots(&mut self, now: Instant) -> Vec<(LinkTelemetry, WanRole)> {
        let loss_t = self.config.loss_failover_pct;
        let rtt_t = self.config.rtt_failover_ms;
        let miss_t = self.config.missed_probes_down;

        let ids: Vec<String> = self.links.keys().cloned().collect();
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let role = self.wan_role(&id);
            if let Some(t) = self.links.get_mut(&id) {
                out.push((t.snapshot(now, loss_t, rtt_t, miss_t), role));
            }
        }
        out
    }

    fn is_burst_triggered(&self, wan_id: &str) -> bool {
        let Some(t) = self.links.get(wan_id) else {
            return false;
        };
        t.loss_pct() >= self.config.burst_redundancy_loss_pct
            || t.rtt_ms() >= self.config.burst_redundancy_rtt_ms
            || t.consecutive_missed() > 0
    }

    fn link_health(&self, wan_id: &str) -> Option<LinkHealthState> {
        self.links.get(wan_id).map(|t| {
            t.evaluate_health(
                self.config.loss_failover_pct,
                self.config.rtt_failover_ms,
                self.config.missed_probes_down,
            )
        })
    }

    fn is_enabled(&self, wan_id: &str) -> bool {
        self.links.get(wan_id).is_some_and(|t| t.is_enabled())
    }

    fn is_usable(&self, wan_id: &str) -> bool {
        matches!(
            self.link_health(wan_id),
            Some(LinkHealthState::Healthy | LinkHealthState::Degraded)
        )
    }

    fn pick_best_fallback(&self, exclude: Option<&str>) -> Option<WanLinkId> {
        // First try preferred secondary if it is healthy and not excluded.
        if let Some(sec) = self.config.secondary_wan.as_deref() {
            if exclude != Some(sec) && self.link_health(sec) == Some(LinkHealthState::Healthy) {
                return Some(sec.to_string());
            }
        }

        // Next pick highest-scoring Healthy link.
        let best_healthy = self
            .links
            .iter()
            .filter(|(id, _)| exclude != Some(id.as_str()))
            .filter(|(id, _)| self.link_health(id) == Some(LinkHealthState::Healthy))
            .max_by(|(_, a), (_, b)| a.quality_score().total_cmp(&b.quality_score()))
            .map(|(id, _)| id.clone());
        if best_healthy.is_some() {
            return best_healthy;
        }

        // Finally fall back to highest-scoring Degraded link rather than blackholing.
        self.links
            .iter()
            .filter(|(id, _)| exclude != Some(id.as_str()))
            .filter(|(id, _)| self.link_health(id) == Some(LinkHealthState::Degraded))
            .max_by(|(_, a), (_, b)| a.quality_score().total_cmp(&b.quality_score()))
            .map(|(id, _)| id.clone())
    }

    fn push_event(&mut self, severity: &str, summary: String) {
        self.events.push(FailoverEvent {
            severity: severity.to_string(),
            summary,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn immediate_failover_and_anti_flapping_hysteresis() {
        let mut cfg = PolicyConfig::default();
        cfg.recovery_stability_secs = 8;
        let mut policy = SteeringPolicy::new(cfg);
        let t0 = Instant::now();

        policy.upsert_wan("lifi", true, t0);
        policy.upsert_wan("platinum-index", true, t0);
        // Warm up baseline healthy probes so sliding loss window reflects steady-state operation
        for i in 0..20 {
            let ts = t0 + Duration::from_millis(i * 100);
            policy.record_probe_ack("lifi", 15.0, ts);
            policy.record_probe_ack("platinum-index", 22.0, ts);
        }

        assert_eq!(policy.active_tier1_wan(), Some("lifi"));
        assert_eq!(policy.active_tier2_wan(), Some("platinum-index"));

        // Primary misses probes -> immediate failover to Platinum Index
        let fail_t = t0 + Duration::from_secs(3);
        policy.record_probe_timeout("lifi", fail_t);
        assert_eq!(policy.active_tier1_wan(), Some("platinum-index"));
        assert!(policy.is_in_failover());

        // Primary recovers with 500ms healthy probes; first clear the historical timeout
        // from the sliding window, then verify it waits the full 8s stability window before returning.
        let mut cursor = fail_t + Duration::from_millis(500);
        for _ in 0..19 {
            policy.record_probe_ack("lifi", 16.0, cursor);
            cursor += Duration::from_millis(500);
        }
        // Now the next healthy probe brings loss to 0% and starts the 8s hysteresis stability window
        let healthy_start = cursor;
        policy.record_probe_ack("lifi", 16.0, healthy_start);
        assert_eq!(policy.active_tier1_wan(), Some("platinum-index"));

        for s in 1..8 {
            policy.record_probe_ack("lifi", 16.0, healthy_start + Duration::from_secs(s));
            assert_eq!(policy.active_tier1_wan(), Some("platinum-index"));
        }

        // After full 8s stability window, Tier 1 cleanly returns to Lifi
        policy.record_probe_ack("lifi", 16.0, healthy_start + Duration::from_secs(8));
        assert_eq!(policy.active_tier1_wan(), Some("lifi"));
        assert!(!policy.is_in_failover());
    }

    #[test]
    fn selective_burst_duplicates_only_when_degraded_or_keyframe() {
        let mut cfg = PolicyConfig::default();
        cfg.mode = SteeringMode::SelectiveBurstRedundancy;
        let mut policy = SteeringPolicy::new(cfg);
        let t0 = Instant::now();

        policy.upsert_wan("lifi", true, t0);
        policy.upsert_wan("platinum-index", true, t0);
        policy.record_probe_ack("lifi", 20.0, t0);
        policy.record_probe_ack("platinum-index", 24.0, t0);

        // Steady-state regular frame: 1x bandwidth (no duplication)
        let steady = policy.select_paths(true, false);
        assert!(!steady.duplicated);
        assert_eq!(steady.target_wans, vec!["lifi"]);

        // Keyframe hint: selective duplication across both links
        let keyframe = policy.select_paths(true, true);
        assert!(keyframe.duplicated);
        assert_eq!(keyframe.target_wans, vec!["lifi", "platinum-index"]);
    }

    #[test]
    fn live_wan_removal_migrates_without_drop() {
        let mut policy = SteeringPolicy::new(PolicyConfig::default());
        let t0 = Instant::now();
        policy.upsert_wan("lifi", true, t0);
        policy.upsert_wan("platinum-index", true, t0);
        policy.record_probe_ack("lifi", 14.0, t0);
        policy.record_probe_ack("platinum-index", 19.0, t0);

        policy.remove_wan("lifi", t0 + Duration::from_secs(1));
        assert_eq!(policy.active_tier1_wan(), Some("platinum-index"));
    }
}
