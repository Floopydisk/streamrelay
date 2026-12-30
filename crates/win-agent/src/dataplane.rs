use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use proto::{
    MAX_PAYLOAD_LEN, PacketFlags, PacketHeader, ProbePayload, ReorderBuffer, ReorderConfig,
    TrafficTier, decode_packet, decode_probe_payload, encode_packet, encode_probe_payload,
};
use steering::{
    LinkHealthState, PrioritySteeringQueue, QueueConfig, QueuedPacket, SteeringPolicy, WanRole,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::iface::{WanSocketPool, enumerate_interfaces};
use crate::process::{
    RunningProcessSnapshot, TrafficClass, classify_process, is_dante_process,
    scan_running_processes,
};
use crate::state::{
    AgentConfig, AppRuleConfig, AppViewModel, ControlCommand, DetectedInterface, EventLogEntry,
    IngestConfig, IngestViewModel, LiveSnapshot, RuntimeState, WanConfig, WanViewModel,
};

struct IngestFrame {
    stream_id: u32,
    app_exe: String,
    is_keyframe_hint: bool,
    is_stream_reset: bool,
    payload: Vec<u8>,
}

enum WanRxEvent {
    ProbeAck {
        wan_id: String,
        probe_id: u64,
        received_at: Instant,
    },
    ReturnData {
        wan_id: String,
        stream_id: u32,
        seq_no: u64,
        payload: Bytes,
        received_at: Instant,
    },
}

struct ManagedIngest {
    config: IngestConfig,
    return_tx: mpsc::Sender<Bytes>,
    shutdown_tx: watch::Sender<bool>,
    handle: JoinHandle<()>,
}

#[derive(Default)]
struct StreamRuntimeStats {
    tx_packets: u64,
    rx_packets: u64,
    last_wan_label: String,
    last_tier1: bool,
}

#[derive(Default)]
struct WanInboundRate {
    samples: VecDeque<(Instant, usize)>,
}

impl WanInboundRate {
    fn record(&mut self, bytes: usize, now: Instant) {
        self.samples.push_back((now, bytes));
        self.prune(now);
    }

    fn kbps(&mut self, now: Instant) -> f64 {
        self.prune(now);
        let total: usize = self.samples.iter().map(|(_, b)| *b).sum();
        (total as f64 * 8.0) / (2.0 * 1000.0)
    }

    fn prune(&mut self, now: Instant) {
        let cutoff = Duration::from_secs(2);
        while let Some((ts, _)) = self.samples.front() {
            if now.saturating_duration_since(*ts) > cutoff {
                self.samples.pop_front();
            } else {
                break;
            }
        }
    }
}

const PRESET_EXES: &[&str] = &["vmix64.exe", "obs64.exe", "mixlr.exe", "sambc.exe"];

/// Detects high-priority broadcast control frames and video keyframes for optional
/// Selective Burst Redundancy (SRT control packets, H.264/HEVC IDR/SPS/PPS, MPEG-TS RAI).
pub fn detect_keyframe_or_control(protocol: &str, payload: &[u8]) -> bool {
    if payload.is_empty() {
        return false;
    }
    if protocol.eq_ignore_ascii_case("udp") {
        // SRT control packet has bit 31 = 1 (MSB of first byte set): handshake, ACK, NAK, keepalive.
        if (payload[0] & 0x80) != 0 && payload[0] != 0x47 {
            return true;
        }
        // MPEG-TS packet sync byte 0x47: check adaptation field Random Access Indicator (bit 6 of byte 5).
        if payload.len() >= 6 && payload[0] == 0x47 {
            let adaptation_field_ctrl = (payload[3] >> 4) & 0x03;
            if (adaptation_field_ctrl == 2 || adaptation_field_ctrl == 3)
                && payload[4] > 0
                && (payload[5] & 0x40) != 0
            {
                return true;
            }
        }
    }
    // Annex-B H.264 IDR (NAL 5), SPS (7), PPS (8) start code scan on first 64 bytes
    let scan_len = payload.len().min(64);
    if scan_len >= 5 {
        for i in 0..(scan_len - 4) {
            if payload[i] == 0x00 && payload[i + 1] == 0x00 && payload[i + 2] == 0x01 {
                let nal = payload[i + 3] & 0x1F;
                if matches!(nal, 5 | 7 | 8) {
                    return true;
                }
            }
        }
    }
    false
}

/// Core async Windows dataplane orchestrating zero-restart WAN & ingest reconciliation,
/// continuous end-to-end relay probing, priority steering, bidirectional forwarding,
/// and live UI telemetry snapshots.
pub async fn run_dataplane(
    state: Arc<RuntimeState>,
    mut cmd_rx: mpsc::Receiver<ControlCommand>,
    mut shutdown: watch::Receiver<bool>,
) {
    let initial_cfg = state.current_config();
    let mut policy = SteeringPolicy::new(initial_cfg.to_policy_config());
    let mut queue = PrioritySteeringQueue::new(QueueConfig {
        tier2_max_kbps: initial_cfg.steering.tier2_max_kbps,
        ..QueueConfig::default()
    });
    let mut wan_pool = WanSocketPool::new();
    let mut wan_rx_tasks: HashMap<String, JoinHandle<()>> = HashMap::new();
    let mut ingest_pool: HashMap<u32, ManagedIngest> = HashMap::new();
    let mut return_reorders: HashMap<u32, ReorderBuffer> = HashMap::new();
    let mut stream_stats: HashMap<u32, StreamRuntimeStats> = HashMap::new();
    let mut wan_inbound_rates: HashMap<String, WanInboundRate> = HashMap::new();
    let mut pending_probes: HashMap<(String, u64), Instant> = HashMap::new();
    let mut seq_counters: HashMap<u32, u64> = HashMap::new();
    let mut probe_seq: u64 = 1;
    let mut dante_bypassed_frames: u64 = 0;

    let (wan_rx_tx, mut wan_rx_rx) = mpsc::channel::<WanRxEvent>(4096);
    let (ingest_tx, mut ingest_rx) = mpsc::channel::<IngestFrame>(4096);

    let mut events: VecDeque<EventLogEntry> = VecDeque::with_capacity(64);
    push_event(
        &mut events,
        "ok",
        format!(
            "Stream.Bond agent started (relay {}, zero-restart hot reload active)",
            initial_cfg.relay.endpoint
        ),
    );

    let mut detected_nics = enumerate_interfaces(&initial_cfg.exclusions);
    let mut running_procs = scan_running_processes();

    let now = Instant::now();
    for wan in &initial_cfg.wans {
        policy.upsert_wan(&wan.id, wan.enabled, now);
    }
    reconcile_sockets_and_listeners(
        &initial_cfg.wans,
        &detected_nics,
        &initial_cfg.exclusions,
        &mut wan_pool,
        &mut wan_rx_tasks,
        &wan_rx_tx,
    );
    reconcile_ingest_listeners(&initial_cfg.ingests, &mut ingest_pool, &ingest_tx);

    // Cached resolved relay SocketAddr (refreshed every 30s or immediately on endpoint change)
    let mut cached_relay_addr: Option<(String, SocketAddr, Instant)> = None;
    let _ = get_or_resolve_relay_addr(&initial_cfg.relay.endpoint, &mut cached_relay_addr).await;

    let mut current_probe_interval_ms = initial_cfg.relay.probe_interval_ms.max(100);
    let mut probe_tick = tokio::time::interval(Duration::from_millis(current_probe_interval_ms));
    let mut return_flush_tick = tokio::time::interval(Duration::from_millis(15));
    let mut ui_tick = tokio::time::interval(Duration::from_millis(250));
    let mut proc_tick = tokio::time::interval(Duration::from_secs(3));

    publish_ui_snapshot(
        &state,
        &mut policy,
        &wan_pool,
        &mut wan_inbound_rates,
        &stream_stats,
        dante_bypassed_frames,
        &detected_nics,
        &running_procs,
        &events,
        Instant::now(),
    );

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
            Some(cmd) = cmd_rx.recv() => {
                let endpoint_before = state.current_config().relay.endpoint.clone();
                handle_control_command(
                    cmd,
                    &state,
                    &mut policy,
                    &mut queue,
                    &mut wan_pool,
                    &mut wan_rx_tasks,
                    &wan_rx_tx,
                    &mut ingest_pool,
                    &ingest_tx,
                    &mut detected_nics,
                    &mut running_procs,
                    &mut events,
                );
                let cfg_after = state.current_config();
                if cfg_after.relay.endpoint != endpoint_before {
                    cached_relay_addr = None;
                    let _ = get_or_resolve_relay_addr(&cfg_after.relay.endpoint, &mut cached_relay_addr).await;
                }
                let next_interval = cfg_after.relay.probe_interval_ms.max(100);
                if next_interval != current_probe_interval_ms {
                    current_probe_interval_ms = next_interval;
                    probe_tick = tokio::time::interval(Duration::from_millis(current_probe_interval_ms));
                }
                drain_policy_events(&mut policy, &mut events);
                publish_ui_snapshot(
                    &state,
                    &mut policy,
                    &wan_pool,
                    &mut wan_inbound_rates,
                    &stream_stats,
                    dante_bypassed_frames,
                    &detected_nics,
                    &running_procs,
                    &events,
                    Instant::now(),
                );
            }
            Some(rx_ev) = wan_rx_rx.recv() => {
                match rx_ev {
                    WanRxEvent::ProbeAck { wan_id, probe_id, received_at } => {
                        if let Some(sent_at) = pending_probes.remove(&(wan_id.clone(), probe_id)) {
                            let rtt_ms = received_at.saturating_duration_since(sent_at).as_secs_f64() * 1000.0;
                            policy.record_probe_ack(&wan_id, rtt_ms, received_at);
                            drain_policy_events(&mut policy, &mut events);
                        }
                    }
                    WanRxEvent::ReturnData { wan_id, stream_id, seq_no, payload, received_at } => {
                        wan_inbound_rates
                            .entry(wan_id)
                            .or_default()
                            .record(payload.len(), received_at);
                        let rb = return_reorders.entry(stream_id).or_insert_with(|| {
                            ReorderBuffer::new(ReorderConfig {
                                max_window: 1024,
                                max_jitter_delay: Duration::from_millis(45),
                            })
                        });
                        let ready = rb.push(seq_no, payload, received_at);
                        if !ready.is_empty() {
                            let st = stream_stats.entry(stream_id).or_default();
                            if let Some(managed) = ingest_pool.get(&stream_id) {
                                for chunk in ready {
                                    st.rx_packets += 1;
                                    let _ = managed.return_tx.try_send(chunk);
                                }
                            }
                        }
                    }
                }
            }
            Some(frame) = ingest_rx.recv() => {
                let cfg = state.current_config();
                let class = classify_process(&frame.app_exe, &cfg.apps, &cfg.exclusions);
                if class == TrafficClass::ExcludedDante {
                    dante_bypassed_frames += 1;
                    debug!(exe = %frame.app_exe, "bypassed Dante local audio frame");
                    continue;
                }
                let is_tier1 = class == TrafficClass::Tier1Broadcast;
                if frame.is_stream_reset {
                    if let Some(relay_addr) = get_or_resolve_relay_addr(&cfg.relay.endpoint, &mut cached_relay_addr).await {
                        send_stream_reset(
                            frame.stream_id,
                            is_tier1,
                            &policy,
                            &wan_pool,
                            relay_addr,
                        ).await;
                    }
                    seq_counters.insert(frame.stream_id, 1);
                    if let Some(rb) = return_reorders.get_mut(&frame.stream_id) {
                        rb.reset();
                    }
                    continue;
                }

                queue.enqueue(QueuedPacket {
                    stream_id: frame.stream_id,
                    is_tier1,
                    is_keyframe_or_control: frame.is_keyframe_hint,
                    payload: frame.payload,
                });
                if let Some(relay_addr) = get_or_resolve_relay_addr(&cfg.relay.endpoint, &mut cached_relay_addr).await {
                    drain_tx_queue(
                        &cfg,
                        relay_addr,
                        &mut queue,
                        &mut policy,
                        &wan_pool,
                        &mut seq_counters,
                        &mut stream_stats,
                    ).await;
                }
            }
            _ = return_flush_tick.tick() => {
                let now = Instant::now();
                for (&stream_id, rb) in &mut return_reorders {
                    let ready = rb.flush_expired(now);
                    if !ready.is_empty() {
                        let st = stream_stats.entry(stream_id).or_default();
                        if let Some(managed) = ingest_pool.get(&stream_id) {
                            for chunk in ready {
                                st.rx_packets += 1;
                                let _ = managed.return_tx.try_send(chunk);
                            }
                        }
                    }
                }
            }
            _ = probe_tick.tick() => {
                let cfg = state.current_config();
                let now = Instant::now();
                let timeout = Duration::from_millis(cfg.relay.probe_timeout_ms.max(250));

                // Expire timed-out probes
                let expired: Vec<(String, u64)> = pending_probes
                    .iter()
                    .filter(|(_, sent)| now.saturating_duration_since(**sent) >= timeout)
                    .map(|(k, _)| k.clone())
                    .collect();
                for key in expired {
                    pending_probes.remove(&key);
                    policy.record_probe_timeout(&key.0, now);
                }
                drain_policy_events(&mut policy, &mut events);

                // Send fresh probe over every active WAN socket
                if let Some(relay_addr) = get_or_resolve_relay_addr(&cfg.relay.endpoint, &mut cached_relay_addr).await {
                    for (wan_id, wire_wan_id, sock) in wan_pool.active_sockets() {
                        let pid = probe_seq;
                        probe_seq = probe_seq.wrapping_add(1);
                        let payload = encode_probe_payload(&ProbePayload {
                            probe_id: pid,
                            client_tx_us: now_unix_us(),
                            relay_rx_us: 0,
                            relay_tx_us: 0,
                        });
                        let hdr = PacketHeader::new(
                            PacketFlags::new(PacketFlags::PROBE | PacketFlags::CONTROL),
                            TrafficTier::Tier1Broadcast,
                            0,
                            wire_wan_id,
                            pid,
                            now_unix_us(),
                            payload.len() as u16,
                        );
                        if let Ok(wire) = encode_packet(&hdr, &payload) {
                            if let Some(tracker) = policy.tracker_mut(&wan_id) {
                                tracker.record_probe_sent();
                            }
                            if sock.send_to(&wire, relay_addr).await.is_ok() {
                                pending_probes.insert((wan_id, pid), now);
                            }
                        }
                    }
                }
            }
            _ = proc_tick.tick() => {
                let cfg = state.current_config();
                running_procs = scan_running_processes();
                detected_nics = enumerate_interfaces(&cfg.exclusions);
            }
            _ = ui_tick.tick() => {
                let cfg = state.current_config();
                if let Some(relay_addr) = get_or_resolve_relay_addr(&cfg.relay.endpoint, &mut cached_relay_addr).await {
                    drain_tx_queue(
                        &cfg,
                        relay_addr,
                        &mut queue,
                        &mut policy,
                        &wan_pool,
                        &mut seq_counters,
                        &mut stream_stats,
                    ).await;
                }
                publish_ui_snapshot(
                    &state,
                    &mut policy,
                    &wan_pool,
                    &mut wan_inbound_rates,
                    &stream_stats,
                    dante_bypassed_frames,
                    &detected_nics,
                    &running_procs,
                    &events,
                    Instant::now(),
                );
            }
        }
    }

    for (_, handle) in wan_rx_tasks {
        handle.abort();
    }
    for (_, managed) in ingest_pool {
        let _ = managed.shutdown_tx.send(true);
        managed.handle.abort();
    }
    info!("dataplane stopped cleanly");
}

#[allow(clippy::too_many_arguments)]
fn handle_control_command(
    cmd: ControlCommand,
    state: &Arc<RuntimeState>,
    policy: &mut SteeringPolicy,
    queue: &mut PrioritySteeringQueue,
    wan_pool: &mut WanSocketPool,
    wan_rx_tasks: &mut HashMap<String, JoinHandle<()>>,
    wan_rx_tx: &mpsc::Sender<WanRxEvent>,
    ingest_pool: &mut HashMap<u32, ManagedIngest>,
    ingest_tx: &mpsc::Sender<IngestFrame>,
    detected_nics: &mut Vec<DetectedInterface>,
    running_procs: &mut RunningProcessSnapshot,
    events: &mut VecDeque<EventLogEntry>,
) {
    let now = Instant::now();
    let mut cfg = (*state.current_config()).clone();
    let mut persist = false;

    match cmd {
        ControlCommand::ToggleAppTunnel { exe_name, tunneled } => {
            if is_dante_process(&exe_name, &cfg.exclusions) {
                push_event(
                    events,
                    "warn",
                    format!("Blocked tunnel toggle for '{exe_name}': Dante audio is strictly local LAN"),
                );
                return;
            }
            if let Some(rule) = cfg
                .apps
                .iter_mut()
                .find(|a| a.exe_name.eq_ignore_ascii_case(&exe_name))
            {
                rule.tunneled = tunneled;
                persist = true;
                push_event(
                    events,
                    "info",
                    format!(
                        "{} ({}) -> {} live",
                        rule.display_name,
                        rule.exe_name,
                        if tunneled {
                            "Tier 1 Tunneled (Primary ISP)"
                        } else {
                            "Tier 2 Bypass (Secondary ISP)"
                        }
                    ),
                );
            }
        }
        ControlCommand::AddAppRule {
            display_name,
            exe_name,
            category,
            tunneled,
        } => {
            let trimmed = exe_name.trim();
            if trimmed.is_empty() {
                return;
            }
            if is_dante_process(trimmed, &cfg.exclusions) {
                push_event(
                    events,
                    "warn",
                    format!("Refused to add '{trimmed}': Dante audio processes cannot be WAN-tunneled"),
                );
                return;
            }
            if let Some(existing) = cfg
                .apps
                .iter_mut()
                .find(|a| a.exe_name.eq_ignore_ascii_case(trimmed))
            {
                existing.tunneled = tunneled;
            } else {
                let label = if display_name.trim().is_empty() {
                    trimmed.trim_end_matches(".exe").to_string()
                } else {
                    display_name.trim().to_string()
                };
                cfg.apps.push(AppRuleConfig {
                    display_name: label,
                    exe_name: trimmed.to_string(),
                    tunneled,
                    category: if category.trim().is_empty() {
                        "Custom Application".into()
                    } else {
                        category
                    },
                });
            }
            persist = true;
            push_event(
                events,
                "ok",
                format!("Added live app rule for '{trimmed}' (tunneled={tunneled})"),
            );
        }
        ControlCommand::RemoveAppRule { exe_name } => {
            let before = cfg.apps.len();
            cfg.apps
                .retain(|a| !a.exe_name.eq_ignore_ascii_case(&exe_name));
            if cfg.apps.len() != before {
                persist = true;
                push_event(events, "info", format!("Removed custom app rule '{exe_name}'"));
            }
        }
        ControlCommand::AddWanLink {
            name,
            interface_name,
            local_ip,
        } => {
            let clean_name = name.trim();
            if clean_name.is_empty() {
                return;
            }
            let slug = slugify_id(clean_name);
            let mut unique_id = slug.clone();
            let mut n = 2;
            while cfg.wans.iter().any(|w| w.id == unique_id) {
                unique_id = format!("{slug}-{n}");
                n += 1;
            }
            let ip = if local_ip.trim().is_empty() {
                "0.0.0.0".to_string()
            } else {
                local_ip.trim().to_string()
            };
            let iface = if interface_name.trim().is_empty() {
                "Auto".to_string()
            } else {
                interface_name.trim().to_string()
            };
            let next_prio = cfg.wans.iter().map(|w| w.priority).max().unwrap_or(0) + 1;
            cfg.wans.push(WanConfig {
                id: unique_id.clone(),
                name: clean_name.to_string(),
                interface_name: iface,
                local_ip: ip,
                enabled: true,
                priority: next_prio,
            });
            policy.upsert_wan(&unique_id, true, now);
            persist = true;
            push_event(
                events,
                "ok",
                format!("Hot-added WAN connection '{clean_name}' without restarting streams"),
            );
        }
        ControlCommand::RemoveWanLink { wan_id } => {
            if cfg.wans.iter().any(|w| w.id == wan_id) {
                cfg.wans.retain(|w| w.id != wan_id);
                if cfg.steering.primary_wan.as_deref() == Some(wan_id.as_str()) {
                    cfg.steering.primary_wan = cfg
                        .wans
                        .iter()
                        .find(|w| w.enabled)
                        .map(|w| w.id.clone());
                }
                if cfg.steering.secondary_wan.as_deref() == Some(wan_id.as_str()) {
                    cfg.steering.secondary_wan = cfg
                        .wans
                        .iter()
                        .find(|w| {
                            w.enabled
                                && Some(w.id.as_str()) != cfg.steering.primary_wan.as_deref()
                        })
                        .map(|w| w.id.clone());
                }
                policy.remove_wan(&wan_id, now);
                policy.update_config(cfg.to_policy_config(), now);
                persist = true;
            }
        }
        ControlCommand::ReorderWan { wan_id, move_up } => {
            if let Some(pos) = cfg.wans.iter().position(|w| w.id == wan_id) {
                let target = if move_up {
                    pos.saturating_sub(1)
                } else {
                    (pos + 1).min(cfg.wans.len().saturating_sub(1))
                };
                if target != pos {
                    cfg.wans.swap(pos, target);
                    for (idx, w) in cfg.wans.iter_mut().enumerate() {
                        w.priority = (idx + 1) as u32;
                    }
                    persist = true;
                    push_event(
                        events,
                        "info",
                        format!("Reordered WAN priority for '{wan_id}' live"),
                    );
                }
            }
        }
        ControlCommand::ToggleWanEnabled { wan_id, enabled } => {
            if let Some(w) = cfg.wans.iter_mut().find(|w| w.id == wan_id) {
                w.enabled = enabled;
                policy.upsert_wan(&wan_id, enabled, now);
                persist = true;
                push_event(
                    events,
                    if enabled { "ok" } else { "warn" },
                    format!(
                        "WAN '{}' {} live",
                        w.name,
                        if enabled { "enabled" } else { "disabled" }
                    ),
                );
            }
        }
        ControlCommand::SetPrimaryWan { wan_id } => {
            if cfg.wans.iter().any(|w| w.id == wan_id) {
                if cfg.steering.secondary_wan.as_deref() == Some(wan_id.as_str()) {
                    cfg.steering.secondary_wan = cfg.steering.primary_wan.clone();
                }
                cfg.steering.primary_wan = Some(wan_id.clone());
                policy.set_primary_wan(cfg.steering.primary_wan.clone(), now);
                policy.set_secondary_wan(cfg.steering.secondary_wan.clone(), now);
                persist = true;
            }
        }
        ControlCommand::SetSecondaryWan { wan_id } => {
            if cfg.wans.iter().any(|w| w.id == wan_id) {
                if cfg.steering.primary_wan.as_deref() == Some(wan_id.as_str()) {
                    cfg.steering.primary_wan = cfg.steering.secondary_wan.clone();
                }
                cfg.steering.secondary_wan = Some(wan_id.clone());
                policy.set_primary_wan(cfg.steering.primary_wan.clone(), now);
                policy.set_secondary_wan(cfg.steering.secondary_wan.clone(), now);
                persist = true;
            }
        }
        ControlCommand::SetSteeringMode { mode } => {
            cfg.steering.mode = mode;
            policy.set_mode(mode, now);
            persist = true;
        }
        ControlCommand::UpdateRelayEndpoint { endpoint } => {
            let trimmed = endpoint.trim();
            if !trimmed.is_empty() {
                cfg.relay.endpoint = trimmed.to_string();
                persist = true;
                push_event(
                    events,
                    "info",
                    format!("Updated cloud relay endpoint live -> {trimmed}"),
                );
            }
        }
        ControlCommand::UpdatePolicyThresholds {
            loss_failover_pct,
            rtt_failover_ms,
            missed_probes_down,
            recovery_stability_secs,
            tier2_max_kbps,
        } => {
            cfg.steering.loss_failover_pct = loss_failover_pct.clamp(0.5, 50.0);
            cfg.steering.rtt_failover_ms = rtt_failover_ms.clamp(20.0, 2000.0);
            cfg.steering.missed_probes_down = missed_probes_down.clamp(1, 20);
            cfg.steering.recovery_stability_secs = recovery_stability_secs.clamp(1, 120);
            cfg.steering.tier2_max_kbps = tier2_max_kbps;
            policy.update_config(cfg.to_policy_config(), now);
            queue.update_config(QueueConfig {
                tier2_max_kbps: cfg.steering.tier2_max_kbps,
                ..QueueConfig::default()
            });
            persist = true;
            push_event(
                events,
                "ok",
                format!(
                    "Applied failover policy live (loss {:.1}%, RTT {:.0} ms, hysteresis {}s, Tier 2 cap {} kbps)",
                    cfg.steering.loss_failover_pct,
                    cfg.steering.rtt_failover_ms,
                    cfg.steering.recovery_stability_secs,
                    cfg.steering.tier2_max_kbps
                ),
            );
        }
        ControlCommand::RefreshInterfaces => {
            *detected_nics = enumerate_interfaces(&cfg.exclusions);
            reconcile_sockets_and_listeners(
                &cfg.wans,
                detected_nics,
                &cfg.exclusions,
                wan_pool,
                wan_rx_tasks,
                wan_rx_tx,
            );
            push_event(
                events,
                "info",
                format!("Refreshed network adapters ({} IPv4 NICs found)", detected_nics.len()),
            );
        }
        ControlCommand::RefreshProcesses => {
            *running_procs = scan_running_processes();
            push_event(events, "info", "Refreshed live running Windows processes");
        }
        ControlCommand::ClearEvents => {
            events.clear();
            push_event(events, "info", "Telemetry log cleared");
        }
        ControlCommand::ApplyConfigFromDisk(disk_cfg) => {
            let old_ids: Vec<String> = cfg.wans.iter().map(|w| w.id.clone()).collect();
            for old_id in old_ids {
                if !disk_cfg.wans.iter().any(|w| w.id == old_id) {
                    policy.remove_wan(&old_id, now);
                }
            }
            for w in &disk_cfg.wans {
                policy.upsert_wan(&w.id, w.enabled, now);
            }
            policy.update_config(disk_cfg.to_policy_config(), now);
            queue.update_config(QueueConfig {
                tier2_max_kbps: disk_cfg.steering.tier2_max_kbps,
                ..QueueConfig::default()
            });
            cfg = disk_cfg;
            if let Err(err) = state.swap_config(cfg.clone(), false) {
                warn!("failed to swap config from disk: {err:#}");
            }
            reconcile_sockets_and_listeners(
                &cfg.wans,
                detected_nics,
                &cfg.exclusions,
                wan_pool,
                wan_rx_tasks,
                wan_rx_tx,
            );
            reconcile_ingest_listeners(&cfg.ingests, ingest_pool, ingest_tx);
            push_event(
                events,
                "ok",
                format!(
                    "Hot-reloaded win-agent.toml (rev #{}) without restarting streams",
                    state.revision()
                ),
            );
            return;
        }
    }

    if persist {
        if let Err(err) = state.swap_config(cfg.clone(), true) {
            warn!("failed to persist config change: {err:#}");
            let _ = state.swap_config(cfg.clone(), false);
        }
        reconcile_sockets_and_listeners(
            &cfg.wans,
            detected_nics,
            &cfg.exclusions,
            wan_pool,
            wan_rx_tasks,
            wan_rx_tx,
        );
        reconcile_ingest_listeners(&cfg.ingests, ingest_pool, ingest_tx);
    }
}

fn reconcile_sockets_and_listeners(
    wans: &[WanConfig],
    detected_nics: &[DetectedInterface],
    exclusions: &crate::state::ExclusionConfig,
    wan_pool: &mut WanSocketPool,
    wan_rx_tasks: &mut HashMap<String, JoinHandle<()>>,
    wan_rx_tx: &mpsc::Sender<WanRxEvent>,
) {
    let (added, removed) = wan_pool.reconcile(wans, detected_nics, exclusions);
    for id in removed {
        if let Some(handle) = wan_rx_tasks.remove(&id) {
            handle.abort();
        }
    }
    for id in added {
        if let Some(bound) = wan_pool.get(&id) {
            let sock = Arc::clone(&bound.socket);
            let tx = wan_rx_tx.clone();
            let wan_key = id.clone();
            let handle = tokio::spawn(async move {
                let mut buf = vec![0u8; 2048];
                while let Ok((len, _)) = sock.recv_from(&mut buf).await {
                    let rx_at = Instant::now();
                    if let Ok(pkt) = decode_packet(&buf[..len]) {
                        if pkt.header.flags.contains(PacketFlags::PROBE_ACK) {
                            if let Ok(probe) = decode_probe_payload(&pkt.payload) {
                                let _ = tx.try_send(WanRxEvent::ProbeAck {
                                    wan_id: wan_key.clone(),
                                    probe_id: probe.probe_id,
                                    received_at: rx_at,
                                });
                            }
                        } else if pkt.header.flags.contains(PacketFlags::DATA)
                            && pkt.header.flags.contains(PacketFlags::RETURN_PATH)
                        {
                            let _ = tx.try_send(WanRxEvent::ReturnData {
                                wan_id: wan_key.clone(),
                                stream_id: pkt.header.stream_id,
                                seq_no: pkt.header.seq_no,
                                payload: pkt.payload,
                                received_at: rx_at,
                            });
                        }
                    }
                }
            });
            wan_rx_tasks.insert(id, handle);
        }
    }
}

/// Zero-restart reconciliation of local UDP & TCP broadcast stream ingests.
/// Unchanged ingests remain running untouched; added/changed/removed ingests update in place.
fn reconcile_ingest_listeners(
    ingests: &[IngestConfig],
    pool: &mut HashMap<u32, ManagedIngest>,
    ingest_tx: &mpsc::Sender<IngestFrame>,
) {
    let desired: HashMap<u32, &IngestConfig> =
        ingests.iter().map(|i| (i.stream_id, i)).collect();

    let existing_ids: Vec<u32> = pool.keys().copied().collect();
    for sid in existing_ids {
        let needs_restart = match desired.get(&sid) {
            None => true,
            Some(cfg) => pool.get(&sid).is_some_and(|m| m.config != **cfg),
        };
        if needs_restart {
            if let Some(old) = pool.remove(&sid) {
                let _ = old.shutdown_tx.send(true);
                old.handle.abort();
            }
        }
    }

    for ingest in ingests {
        if pool.contains_key(&ingest.stream_id) {
            continue;
        }
        let (return_tx, return_rx) = mpsc::channel::<Bytes>(2048);
        let (sd_tx, sd_rx) = watch::channel(false);
        let tx = ingest_tx.clone();
        let cfg = ingest.clone();

        let handle = if cfg.protocol.eq_ignore_ascii_case("tcp") {
            tokio::spawn(run_tcp_ingest(cfg.clone(), tx, return_rx, sd_rx))
        } else {
            tokio::spawn(run_udp_ingest(cfg.clone(), tx, return_rx, sd_rx))
        };

        pool.insert(
            ingest.stream_id,
            ManagedIngest {
                config: cfg,
                return_tx,
                shutdown_tx: sd_tx,
                handle,
            },
        );
    }
}

async fn run_udp_ingest(
    ingest: IngestConfig,
    tx: mpsc::Sender<IngestFrame>,
    mut return_rx: mpsc::Receiver<Bytes>,
    mut sd: watch::Receiver<bool>,
) {
    let Ok(sock) = UdpSocket::bind(&ingest.listen_addr).await else {
        warn!(addr = %ingest.listen_addr, "unable to bind local UDP ingest");
        return;
    };
    info!(
        stream_id = ingest.stream_id,
        addr = %ingest.listen_addr,
        name = %ingest.name,
        "bidirectional local UDP/SRT stream ingest listening"
    );
    let mut buf = vec![0u8; 4096];
    let mut last_peer: Option<SocketAddr> = None;

    loop {
        tokio::select! {
            _ = sd.changed() => {
                if *sd.borrow() { break; }
            }
            res = sock.recv_from(&mut buf) => {
                if let Ok((n, peer)) = res {
                    if n > 0 {
                        last_peer = Some(peer);
                        let slice = &buf[..n];
                        let is_keyframe_hint = detect_keyframe_or_control("udp", slice);
                        let _ = tx.try_send(IngestFrame {
                            stream_id: ingest.stream_id,
                            app_exe: ingest.app_exe.clone(),
                            is_keyframe_hint,
                            is_stream_reset: false,
                            payload: slice.to_vec(),
                        });
                    }
                }
            }
            Some(ret_bytes) = return_rx.recv() => {
                if let Some(peer) = last_peer {
                    let _ = sock.send_to(&ret_bytes, peer).await;
                }
            }
        }
    }
}

async fn run_tcp_ingest(
    ingest: IngestConfig,
    tx: mpsc::Sender<IngestFrame>,
    mut return_rx: mpsc::Receiver<Bytes>,
    mut sd: watch::Receiver<bool>,
) {
    let Ok(listener) = TcpListener::bind(&ingest.listen_addr).await else {
        warn!(addr = %ingest.listen_addr, "unable to bind local TCP ingest");
        return;
    };
    info!(
        stream_id = ingest.stream_id,
        addr = %ingest.listen_addr,
        name = %ingest.name,
        "bidirectional local TCP/RTMP stream ingest listening"
    );

    let mut active_writer: Option<tokio::net::tcp::OwnedWriteHalf> = None;
    let mut active_reader: Option<JoinHandle<()>> = None;

    loop {
        tokio::select! {
            _ = sd.changed() => {
                if *sd.borrow() { break; }
            }
            res = listener.accept() => {
                if let Ok((stream, peer)) = res {
                    let _ = stream.set_nodelay(true);
                    info!(
                        stream_id = ingest.stream_id,
                        %peer,
                        name = %ingest.name,
                        "encoder connected to local TCP ingest"
                    );
                    if let Some(old_rd) = active_reader.take() {
                        old_rd.abort();
                    }
                    // Notify relay of fresh TCP stream session
                    let _ = tx.send(IngestFrame {
                        stream_id: ingest.stream_id,
                        app_exe: ingest.app_exe.clone(),
                        is_keyframe_hint: true,
                        is_stream_reset: true,
                        payload: Vec::new(),
                    }).await;

                    let (mut rd, wr) = stream.into_split();
                    active_writer = Some(wr);

                    let tx_conn = tx.clone();
                    let exe = ingest.app_exe.clone();
                    let stream_id = ingest.stream_id;
                    active_reader = Some(tokio::spawn(async move {
                        let mut buf = vec![0u8; MAX_PAYLOAD_LEN];
                        while let Ok(n) = rd.read(&mut buf).await {
                            if n == 0 {
                                break;
                            }
                            let slice = &buf[..n];
                            let is_keyframe_hint = detect_keyframe_or_control("tcp", slice);
                            let _ = tx_conn.send(IngestFrame {
                                stream_id,
                                app_exe: exe.clone(),
                                is_keyframe_hint,
                                is_stream_reset: false,
                                payload: slice.to_vec(),
                            }).await;
                        }
                    }));
                }
            }
            Some(ret_bytes) = return_rx.recv() => {
                if let Some(wr) = active_writer.as_mut() {
                    if wr.write_all(&ret_bytes).await.is_err() {
                        active_writer = None;
                    }
                }
            }
        }
    }

    if let Some(rd) = active_reader.take() {
        rd.abort();
    }
}

async fn send_stream_reset(
    stream_id: u32,
    is_tier1: bool,
    policy: &SteeringPolicy,
    wan_pool: &WanSocketPool,
    relay_addr: SocketAddr,
) {
    let decision = policy.select_paths(is_tier1, true);
    let tier = if is_tier1 {
        TrafficTier::Tier1Broadcast
    } else {
        TrafficTier::Tier2Standard
    };
    for wan_id in decision.target_wans {
        if let Some(bound) = wan_pool.get(&wan_id) {
            let hdr = PacketHeader::new(
                PacketFlags::new(PacketFlags::CONTROL | PacketFlags::STREAM_RESET),
                tier,
                stream_id,
                bound.wire_wan_id,
                0,
                now_unix_us(),
                0,
            );
            if let Ok(wire) = encode_packet(&hdr, &[]) {
                let _ = bound.socket.send_to(&wire, relay_addr).await;
            }
        }
    }
}

async fn drain_tx_queue(
    cfg: &AgentConfig,
    relay_addr: SocketAddr,
    queue: &mut PrioritySteeringQueue,
    policy: &mut SteeringPolicy,
    wan_pool: &WanSocketPool,
    seq_counters: &mut HashMap<u32, u64>,
    stream_stats: &mut HashMap<u32, StreamRuntimeStats>,
) {
    let mut processed = 0usize;
    while processed < 128 {
        let now = Instant::now();
        let Some(pkt) = queue.dequeue(now) else {
            break;
        };
        processed += 1;

        let decision = policy.select_paths(pkt.is_tier1, pkt.is_keyframe_or_control);
        if decision.target_wans.is_empty() {
            continue;
        }

        let tier = if pkt.is_tier1 {
            TrafficTier::Tier1Broadcast
        } else {
            TrafficTier::Tier2Standard
        };

        let st = stream_stats.entry(pkt.stream_id).or_default();
        st.last_tier1 = pkt.is_tier1;
        if let Some(primary_id) = decision.target_wans.first() {
            st.last_wan_label = cfg
                .wans
                .iter()
                .find(|w| w.id == *primary_id)
                .map(|w| w.name.clone())
                .unwrap_or_else(|| primary_id.clone());
        }

        // Allocate a unique monotonic seq_no PER CHUNK before replicating across target WANs.
        let seq_entry = seq_counters.entry(pkt.stream_id).or_insert(1);
        for chunk in pkt.payload.chunks(MAX_PAYLOAD_LEN) {
            let seq_no = *seq_entry;
            *seq_entry = seq_entry.wrapping_add(1);
            st.tx_packets += 1;

            for (idx, wan_id) in decision.target_wans.iter().enumerate() {
                let Some(bound) = wan_pool.get(wan_id) else {
                    continue;
                };
                let mut flags = PacketFlags::new(PacketFlags::DATA);
                if pkt.is_keyframe_or_control {
                    flags = flags.with(PacketFlags::KEYFRAME_HINT);
                }
                if decision.duplicated && idx > 0 {
                    flags = flags.with(PacketFlags::DUPLICATE);
                }
                let hdr = PacketHeader::new(
                    flags,
                    tier,
                    pkt.stream_id,
                    bound.wire_wan_id,
                    seq_no,
                    now_unix_us(),
                    chunk.len() as u16,
                );
                if let Ok(wire) = encode_packet(&hdr, chunk) {
                    if bound.socket.send_to(&wire, relay_addr).await.is_ok() {
                        policy.record_tx_bytes(wan_id, wire.len(), now);
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn publish_ui_snapshot(
    state: &Arc<RuntimeState>,
    policy: &mut SteeringPolicy,
    wan_pool: &WanSocketPool,
    wan_inbound_rates: &mut HashMap<String, WanInboundRate>,
    stream_stats: &HashMap<u32, StreamRuntimeStats>,
    dante_bypassed_frames: u64,
    detected_nics: &[DetectedInterface],
    running_procs: &RunningProcessSnapshot,
    events: &VecDeque<EventLogEntry>,
    now: Instant,
) {
    let cfg = state.current_config();
    let telemetry_map: HashMap<String, (steering::LinkTelemetry, WanRole)> = policy
        .telemetry_snapshots(now)
        .into_iter()
        .map(|(t, role)| (t.wan_id.clone(), (t, role)))
        .collect();

    let mut total_outbound_kbps = 0.0;
    let mut total_inbound_kbps = 0.0;
    let mut any_relay_ack = false;
    let mut any_healthy = false;

    let wans: Vec<WanViewModel> = cfg
        .wans
        .iter()
        .map(|w| {
            let (tel, role) = telemetry_map.get(&w.id).cloned().unwrap_or_else(|| {
                (
                    steering::LinkTelemetry {
                        wan_id: w.id.clone(),
                        enabled: w.enabled,
                        health: LinkHealthState::Down,
                        rtt_ms: 0.0,
                        jitter_ms: 0.0,
                        loss_pct: 0.0,
                        outbound_kbps: 0.0,
                        missed_probes: 0,
                        quality_score: 0.0,
                        probes_sent: 0,
                        probes_acked: 0,
                    },
                    if w.enabled {
                        WanRole::StandbySecondary
                    } else {
                        WanRole::Disabled
                    },
                )
            });
            if tel.probes_acked > 0 && tel.health != LinkHealthState::Down {
                any_relay_ack = true;
            }
            if tel.enabled && tel.health == LinkHealthState::Healthy {
                any_healthy = true;
            }
            let inbound_kbps = wan_inbound_rates
                .entry(w.id.clone())
                .or_default()
                .kbps(now);
            total_outbound_kbps += tel.outbound_kbps;
            total_inbound_kbps += inbound_kbps;

            let effective_bind_ip = wan_pool
                .get(&w.id)
                .map(|b| b.effective_bind_ip.clone())
                .unwrap_or_else(|| w.local_ip.clone());

            WanViewModel {
                id: w.id.clone(),
                name: w.name.clone(),
                interface_name: w.interface_name.clone(),
                local_ip: w.local_ip.clone(),
                effective_bind_ip,
                enabled: w.enabled,
                is_configured_primary: cfg.steering.primary_wan.as_deref() == Some(w.id.as_str()),
                is_configured_secondary: cfg.steering.secondary_wan.as_deref()
                    == Some(w.id.as_str()),
                role,
                health: tel.health,
                rtt_ms: tel.rtt_ms,
                jitter_ms: tel.jitter_ms,
                loss_pct: tel.loss_pct,
                outbound_kbps: tel.outbound_kbps,
                inbound_kbps,
                quality_score: tel.quality_score,
                probes_sent: tel.probes_sent,
                probes_acked: tel.probes_acked,
            }
        })
        .collect();

    let in_failover = policy.is_in_failover();
    let (system_status_label, system_status_tone) = if !any_relay_ack {
        ("Relay Offline".to_string(), "alert".to_string())
    } else if in_failover {
        ("Failover Active".to_string(), "warn".to_string())
    } else if !any_healthy {
        ("Link Degraded".to_string(), "warn".to_string())
    } else {
        ("System Active".to_string(), "ok".to_string())
    };

    let label_for = |wan_id: Option<&str>| -> String {
        wan_id
            .and_then(|id| cfg.wans.iter().find(|w| w.id == id).map(|w| w.name.clone()))
            .unwrap_or_else(|| "Unassigned".into())
    };

    let active_tier1_label = label_for(policy.active_tier1_wan());
    let active_tier2_label = label_for(policy.active_tier2_wan());

    let ingests: Vec<IngestViewModel> = cfg
        .ingests
        .iter()
        .map(|ing| {
            let class = classify_process(&ing.app_exe, &cfg.apps, &cfg.exclusions);
            let is_tier1 = class == TrafficClass::Tier1Broadcast;
            let st = stream_stats.get(&ing.stream_id);
            let active_wan = st
                .filter(|s| !s.last_wan_label.is_empty())
                .map(|s| s.last_wan_label.clone())
                .unwrap_or_else(|| {
                    if is_tier1 {
                        active_tier1_label.clone()
                    } else {
                        active_tier2_label.clone()
                    }
                });
            IngestViewModel {
                stream_id: ing.stream_id,
                name: ing.name.clone(),
                protocol: ing.protocol.to_ascii_uppercase(),
                listen_addr: ing.listen_addr.clone(),
                app_exe: ing.app_exe.clone(),
                is_tier1,
                active_wan,
                tx_packets: st.map(|s| s.tx_packets).unwrap_or(0),
                rx_packets: st.map(|s| s.rx_packets).unwrap_or(0),
            }
        })
        .collect();

    let apps: Vec<AppViewModel> = cfg
        .apps
        .iter()
        .map(|a| {
            let pids = running_procs.pids_for_exe(&a.exe_name);
            let exe_path = running_procs
                .path_for_exe(&a.exe_name)
                .map(str::to_string)
                .or_else(|| crate::app_icons::resolve_installed_exe_path(&a.exe_name))
                .unwrap_or_default();
            let is_preset = PRESET_EXES
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&a.exe_name));
            AppViewModel {
                display_name: a.display_name.clone(),
                exe_name: a.exe_name.clone(),
                exe_path,
                category: a.category.clone(),
                tunneled: a.tunneled,
                running: !pids.is_empty(),
                pid_count: pids.len(),
                is_preset,
            }
        })
        .collect();

    let dante_excluded_interfaces = detected_nics.iter().filter(|n| n.is_dante_excluded).count();

    state.publish_snapshot(LiveSnapshot {
        relay_endpoint: cfg.relay.endpoint.clone(),
        relay_connected: any_relay_ack,
        system_status_label,
        system_status_tone,
        steering_mode: cfg.steering.mode,
        in_failover,
        primary_wan_label: label_for(cfg.steering.primary_wan.as_deref()),
        active_tier1_label,
        active_tier2_label,
        recovery_countdown_secs: policy.primary_recovery_remaining_secs(now),
        dante_excluded_interfaces,
        dante_excluded_processes: cfg.exclusions.dante_processes.len(),
        dante_processes_list: cfg.exclusions.dante_processes.clone(),
        dante_ports_list: cfg.exclusions.dante_ports.clone(),
        local_lan_cidrs_list: cfg.exclusions.local_lan_cidrs.clone(),
        dante_bypassed_frames,
        policy_loss_failover_pct: cfg.steering.loss_failover_pct,
        policy_rtt_failover_ms: cfg.steering.rtt_failover_ms,
        policy_missed_probes_down: cfg.steering.missed_probes_down,
        policy_recovery_stability_secs: cfg.steering.recovery_stability_secs,
        policy_tier2_max_kbps: cfg.steering.tier2_max_kbps,
        config_revision: state.revision(),
        total_outbound_kbps,
        total_inbound_kbps,
        wans,
        ingests,
        detected_nics: detected_nics.to_vec(),
        apps,
        running_candidates: running_procs.selectable_candidates(&cfg.exclusions),
        events: events.iter().cloned().collect(),
    });
}

fn drain_policy_events(policy: &mut SteeringPolicy, events: &mut VecDeque<EventLogEntry>) {
    for ev in policy.drain_events() {
        push_event(events, ev.severity, ev.summary);
    }
}

fn push_event(
    events: &mut VecDeque<EventLogEntry>,
    severity: impl Into<String>,
    message: impl Into<String>,
) {
    if events.len() >= 40 {
        events.pop_back();
    }
    events.push_front(EventLogEntry::now(severity, message));
}

async fn get_or_resolve_relay_addr(
    endpoint: &str,
    cache: &mut Option<(String, SocketAddr, Instant)>,
) -> Option<SocketAddr> {
    let now = Instant::now();
    if let Some((cached_ep, addr, resolved_at)) = cache.as_ref() {
        if cached_ep == endpoint && now.saturating_duration_since(*resolved_at) < Duration::from_secs(30) {
            return Some(*addr);
        }
    }
    if let Ok(addr) = endpoint.parse::<SocketAddr>() {
        *cache = Some((endpoint.to_string(), addr, now));
        return Some(addr);
    }
    let mut addrs = tokio::net::lookup_host(endpoint).await.ok()?;
    let addr = addrs.find(|a| a.is_ipv4())?;
    *cache = Some((endpoint.to_string(), addr, now));
    Some(addr)
}

fn slugify_id(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

fn now_unix_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
}
