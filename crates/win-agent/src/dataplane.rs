use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use proto::{
    MAX_PAYLOAD_LEN, PacketFlags, PacketHeader, ProbePayload, TrafficTier, decode_packet,
    decode_probe_payload, encode_packet, encode_probe_payload,
};
use steering::{
    LinkHealthState, PrioritySteeringQueue, QueueConfig, QueuedPacket, SteeringPolicy, WanRole,
};
use tokio::io::AsyncReadExt;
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
    IngestConfig, LiveSnapshot, RuntimeState, WanConfig, WanViewModel,
};

struct IngestFrame {
    stream_id: u32,
    app_exe: String,
    is_keyframe_hint: bool,
    payload: Vec<u8>,
}

struct ProbeAckEvent {
    wan_id: String,
    probe_id: u64,
    received_at: Instant,
}

const PRESET_EXES: &[&str] = &["vmix64.exe", "obs64.exe", "mixlr.exe", "sambc.exe"];

/// Core async Windows dataplane orchestrating zero-restart WAN reconciliation,
/// continuous end-to-end relay probing, priority steering, local ingest forwarding,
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
    let mut pending_probes: HashMap<(String, u64), Instant> = HashMap::new();
    let mut seq_counters: HashMap<u32, u64> = HashMap::new();
    let mut probe_seq: u64 = 1;

    let (ack_tx, mut ack_rx) = mpsc::channel::<ProbeAckEvent>(512);
    let (ingest_tx, mut ingest_rx) = mpsc::channel::<IngestFrame>(4096);

    let mut events: VecDeque<EventLogEntry> = VecDeque::with_capacity(64);
    push_event(
        &mut events,
        "ok",
        format!(
            "stream-bond agent started (relay {}, zero-restart hot reload active)",
            initial_cfg.relay.endpoint
        ),
    );

    let now = Instant::now();
    for wan in &initial_cfg.wans {
        policy.upsert_wan(&wan.id, wan.enabled, now);
    }
    reconcile_sockets_and_listeners(
        &initial_cfg.wans,
        &mut wan_pool,
        &mut wan_rx_tasks,
        &ack_tx,
    );

    spawn_ingest_listeners(&initial_cfg.ingests, &ingest_tx, &shutdown);

    let mut detected_nics = enumerate_interfaces(&initial_cfg.exclusions);
    let mut running_procs = scan_running_processes();

    let mut probe_tick = tokio::time::interval(Duration::from_millis(
        initial_cfg.relay.probe_interval_ms.max(200),
    ));
    let mut ui_tick = tokio::time::interval(Duration::from_millis(250));
    let mut proc_tick = tokio::time::interval(Duration::from_secs(3));

    publish_ui_snapshot(
        &state,
        &mut policy,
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
                handle_control_command(
                    cmd,
                    &state,
                    &mut policy,
                    &mut queue,
                    &mut wan_pool,
                    &mut wan_rx_tasks,
                    &ack_tx,
                    &mut detected_nics,
                    &mut running_procs,
                    &mut events,
                );
                drain_policy_events(&mut policy, &mut events);
                publish_ui_snapshot(
                    &state,
                    &mut policy,
                    &detected_nics,
                    &running_procs,
                    &events,
                    Instant::now(),
                );
            }
            Some(ack) = ack_rx.recv() => {
                if let Some(sent_at) = pending_probes.remove(&(ack.wan_id.clone(), ack.probe_id)) {
                    let rtt_ms = ack.received_at.saturating_duration_since(sent_at).as_secs_f64() * 1000.0;
                    policy.record_probe_ack(&ack.wan_id, rtt_ms, ack.received_at);
                    drain_policy_events(&mut policy, &mut events);
                }
            }
            Some(frame) = ingest_rx.recv() => {
                let cfg = state.current_config();
                let class = classify_process(&frame.app_exe, &cfg.apps, &cfg.exclusions);
                if class == TrafficClass::ExcludedDante {
                    debug!(exe = %frame.app_exe, "bypassed Dante local audio frame");
                    continue;
                }
                let is_tier1 = class == TrafficClass::Tier1Broadcast;
                queue.enqueue(QueuedPacket {
                    stream_id: frame.stream_id,
                    is_tier1,
                    is_keyframe_or_control: frame.is_keyframe_hint,
                    payload: frame.payload,
                });
                drain_tx_queue(
                    &cfg,
                    &mut queue,
                    &mut policy,
                    &wan_pool,
                    &mut seq_counters,
                ).await;
            }
            _ = probe_tick.tick() => {
                let cfg = state.current_config();
                let now = Instant::now();
                let timeout = Duration::from_millis(cfg.relay.probe_timeout_ms.max(400));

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
                if let Ok(relay_addr) = resolve_relay_addr(&cfg.relay.endpoint).await {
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
                drain_tx_queue(
                    &cfg,
                    &mut queue,
                    &mut policy,
                    &wan_pool,
                    &mut seq_counters,
                ).await;
                publish_ui_snapshot(
                    &state,
                    &mut policy,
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
    ack_tx: &mpsc::Sender<ProbeAckEvent>,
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
                        .find(|w| w.enabled && Some(w.id.as_str()) != cfg.steering.primary_wan.as_deref())
                        .map(|w| w.id.clone());
                }
                policy.remove_wan(&wan_id, now);
                policy.update_config(cfg.to_policy_config(), now);
                persist = true;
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
        ControlCommand::RefreshInterfaces => {
            *detected_nics = enumerate_interfaces(&cfg.exclusions);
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
            // Reconcile policy with newly added/removed WANs from TOML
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
            reconcile_sockets_and_listeners(&cfg.wans, wan_pool, wan_rx_tasks, ack_tx);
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
        reconcile_sockets_and_listeners(&cfg.wans, wan_pool, wan_rx_tasks, ack_tx);
    }
}

fn reconcile_sockets_and_listeners(
    wans: &[WanConfig],
    wan_pool: &mut WanSocketPool,
    wan_rx_tasks: &mut HashMap<String, JoinHandle<()>>,
    ack_tx: &mpsc::Sender<ProbeAckEvent>,
) {
    let (added, removed) = wan_pool.reconcile(wans);
    for id in removed {
        if let Some(handle) = wan_rx_tasks.remove(&id) {
            handle.abort();
        }
    }
    for id in added {
        if let Some(bound) = wan_pool.get(&id) {
            let sock = Arc::clone(&bound.socket);
            let tx = ack_tx.clone();
            let wan_key = id.clone();
            let handle = tokio::spawn(async move {
                let mut buf = vec![0u8; 2048];
                while let Ok((len, _)) = sock.recv_from(&mut buf).await {
                    let rx_at = Instant::now();
                    if let Ok(pkt) = decode_packet(&buf[..len]) {
                        if pkt.header.flags.contains(PacketFlags::PROBE_ACK) {
                            if let Ok(probe) = decode_probe_payload(&pkt.payload) {
                                let _ = tx
                                    .try_send(ProbeAckEvent {
                                        wan_id: wan_key.clone(),
                                        probe_id: probe.probe_id,
                                        received_at: rx_at,
                                    });
                            }
                        }
                    }
                }
            });
            wan_rx_tasks.insert(id, handle);
        }
    }
}

async fn drain_tx_queue(
    cfg: &AgentConfig,
    queue: &mut PrioritySteeringQueue,
    policy: &mut SteeringPolicy,
    wan_pool: &WanSocketPool,
    seq_counters: &mut HashMap<u32, u64>,
) {
    let Ok(relay_addr) = resolve_relay_addr(&cfg.relay.endpoint).await else {
        return;
    };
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

        let seq_entry = seq_counters.entry(pkt.stream_id).or_insert(1);
        let seq_no = *seq_entry;
        *seq_entry = seq_entry.wrapping_add(1);

        let tier = if pkt.is_tier1 {
            TrafficTier::Tier1Broadcast
        } else {
            TrafficTier::Tier2Standard
        };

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
            for chunk in pkt.payload.chunks(MAX_PAYLOAD_LEN) {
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

fn spawn_ingest_listeners(
    ingests: &[IngestConfig],
    ingest_tx: &mpsc::Sender<IngestFrame>,
    shutdown: &watch::Receiver<bool>,
) {
    for ingest in ingests.iter().cloned() {
        let tx = ingest_tx.clone();
        let mut sd = shutdown.clone();
        if ingest.protocol.eq_ignore_ascii_case("tcp") {
            tokio::spawn(async move {
                let Ok(listener) = TcpListener::bind(&ingest.listen_addr).await else {
                    warn!(addr = %ingest.listen_addr, "unable to bind local TCP ingest");
                    return;
                };
                info!(
                    stream_id = ingest.stream_id,
                    addr = %ingest.listen_addr,
                    name = %ingest.name,
                    "local TCP stream ingest listening"
                );
                loop {
                    tokio::select! {
                        _ = sd.changed() => { if *sd.borrow() { break; } }
                        res = listener.accept() => {
                            if let Ok((mut stream, _)) = res {
                                let tx_conn = tx.clone();
                                let exe = ingest.app_exe.clone();
                                let stream_id = ingest.stream_id;
                                tokio::spawn(async move {
                                    let mut buf = vec![0u8; MAX_PAYLOAD_LEN];
                                    while let Ok(n) = stream.read(&mut buf).await {
                                        if n == 0 {
                                            break;
                                        }
                                        let _ = tx_conn.send(IngestFrame {
                                            stream_id,
                                            app_exe: exe.clone(),
                                            is_keyframe_hint: false,
                                            payload: buf[..n].to_vec(),
                                        }).await;
                                    }
                                });
                            }
                        }
                    }
                }
            });
        } else {
            tokio::spawn(async move {
                let Ok(sock) = UdpSocket::bind(&ingest.listen_addr).await else {
                    warn!(addr = %ingest.listen_addr, "unable to bind local UDP ingest");
                    return;
                };
                info!(
                    stream_id = ingest.stream_id,
                    addr = %ingest.listen_addr,
                    name = %ingest.name,
                    "local UDP stream ingest listening"
                );
                let mut buf = vec![0u8; 2048];
                loop {
                    tokio::select! {
                        _ = sd.changed() => { if *sd.borrow() { break; } }
                        res = sock.recv_from(&mut buf) => {
                            if let Ok((n, _)) = res {
                                let _ = tx.try_send(IngestFrame {
                                    stream_id: ingest.stream_id,
                                    app_exe: ingest.app_exe.clone(),
                                    is_keyframe_hint: false,
                                    payload: buf[..n].to_vec(),
                                });
                            }
                        }
                    }
                }
            });
        }
    }
}

fn publish_ui_snapshot(
    state: &Arc<RuntimeState>,
    policy: &mut SteeringPolicy,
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
            total_outbound_kbps += tel.outbound_kbps;
            WanViewModel {
                id: w.id.clone(),
                name: w.name.clone(),
                interface_name: w.interface_name.clone(),
                local_ip: w.local_ip.clone(),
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
                quality_score: tel.quality_score,
            }
        })
        .collect();

    let label_for = |wan_id: Option<&str>| -> String {
        wan_id
            .and_then(|id| cfg.wans.iter().find(|w| w.id == id).map(|w| w.name.clone()))
            .unwrap_or_else(|| "Unassigned".into())
    };

    let apps: Vec<AppViewModel> = cfg
        .apps
        .iter()
        .map(|a| {
            let pids = running_procs.pids_for_exe(&a.exe_name);
            let is_preset = PRESET_EXES
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&a.exe_name));
            AppViewModel {
                display_name: a.display_name.clone(),
                exe_name: a.exe_name.clone(),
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
        steering_mode: cfg.steering.mode,
        in_failover: policy.is_in_failover(),
        primary_wan_label: label_for(cfg.steering.primary_wan.as_deref()),
        active_tier1_label: label_for(policy.active_tier1_wan()),
        active_tier2_label: label_for(policy.active_tier2_wan()),
        recovery_countdown_secs: policy.primary_recovery_remaining_secs(now),
        dante_excluded_interfaces,
        dante_excluded_processes: cfg.exclusions.dante_processes.len(),
        config_revision: state.revision(),
        total_outbound_kbps,
        wans,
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

async fn resolve_relay_addr(endpoint: &str) -> Result<SocketAddr, std::io::Error> {
    if let Ok(addr) = endpoint.parse::<SocketAddr>() {
        return Ok(addr);
    }
    let mut addrs = tokio::net::lookup_host(endpoint).await?;
    addrs
        .find(|a| a.is_ipv4())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no IPv4 relay address"))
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
