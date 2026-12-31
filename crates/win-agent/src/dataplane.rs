use std::collections::{HashMap, VecDeque};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use arc_swap::ArcSwap;
use bytes::Bytes;
use proto::{
    ADMIN_STREAM_ID, MAX_PAYLOAD_LEN, PacketFlags, PacketHeader, ProbePayload, RelayAdminRequest,
    RelayAdminResponse, RelayTargetSpec, ReorderBuffer, ReorderConfig, TrafficTier,
    decode_admin_response, decode_packet_auth, decode_probe_payload, encode_admin_request,
    encode_packet_auth, encode_probe_payload,
};
use steering::{
    LinkHealthState, PrioritySteeringQueue, QueueConfig, QueuedPacket, SteeringMode,
    SteeringPolicy, WanRole,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::capture::{CaptureEngineHandle, CaptureRoutingState, spawn_capture_engines};
use crate::iface::{WanSocketPool, bind_local_udp_ingest_socket, enumerate_interfaces};
use crate::process::{
    RunningProcessSnapshot, TrafficClass, classify_process, has_explicit_disabled_rule,
    is_dante_process, scan_running_processes,
};
use crate::state::{
    ActionFeedback, AgentConfig, AppRuleConfig, AppViewModel, ControlCommand, DetectedInterface,
    EventLogEntry, IngestConfig, IngestViewModel, LiveSnapshot, RemoteRelayViewModel, RuntimeState,
    WanConfig, WanViewModel,
};

struct IngestFrame {
    stream_id: u32,
    app_exe: String,
    explicit_tier1: bool,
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
    AdminResponse {
        response: RelayAdminResponse,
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

/// Tracks the currently active or recently completed UI action so controls can show
/// deterministic In Progress -> Completed / Error states with RPC timeout protection.
struct ActionStateTracker {
    id: String,
    status: String, // "idle" | "in-progress" | "completed" | "error"
    message: String,
    busy: bool,
    pending_rpc_req_id: Option<u64>,
    updated_at: Instant,
}

impl Default for ActionStateTracker {
    fn default() -> Self {
        Self {
            id: String::new(),
            status: "idle".into(),
            message: String::new(),
            busy: false,
            pending_rpc_req_id: None,
            updated_at: Instant::now(),
        }
    }
}

impl ActionStateTracker {
    fn begin(&mut self, id: &str, message: impl Into<String>, rpc_req_id: Option<u64>, now: Instant) {
        self.id = id.to_string();
        self.status = "in-progress".into();
        self.message = message.into();
        self.busy = true;
        self.pending_rpc_req_id = rpc_req_id;
        self.updated_at = now;
    }

    fn complete(&mut self, id: &str, message: impl Into<String>, now: Instant) {
        self.id = id.to_string();
        self.status = "completed".into();
        self.message = message.into();
        self.busy = false;
        self.pending_rpc_req_id = None;
        self.updated_at = now;
    }

    fn fail(&mut self, id: &str, message: impl Into<String>, now: Instant) {
        self.id = id.to_string();
        self.status = "error".into();
        self.message = message.into();
        self.busy = false;
        self.pending_rpc_req_id = None;
        self.updated_at = now;
    }

    fn dismiss(&mut self) {
        self.id.clear();
        self.status = "idle".into();
        self.message.clear();
        self.busy = false;
        self.pending_rpc_req_id = None;
    }

    fn resolve_rpc(&mut self, req_id: u64, ok: bool, message: String, now: Instant) {
        let matches_pending = self.pending_rpc_req_id.is_some_and(|pending| pending == req_id)
            || (self.busy && matches!(self.id.as_str(), "apply-endpoint" | "set-token" | "sync-relay"));
        if !matches_pending {
            return;
        }
        let id = self.id.clone();
        if ok {
            self.complete(&id, message, now);
        } else {
            self.fail(&id, message, now);
        }
    }

    fn tick(&mut self, now: Instant) {
        if self.busy && self.pending_rpc_req_id.is_some()
            && now.saturating_duration_since(self.updated_at) >= Duration::from_millis(4500)
        {
            let id = self.id.clone();
            self.fail(
                &id,
                "Cloud relay did not respond within 4.5s — verify host:port, UDP 41000, and STREAM_BOND_AUTH_TOKEN",
                now,
            );
        } else if self.status == "completed"
            && now.saturating_duration_since(self.updated_at) >= Duration::from_millis(4500)
        {
            self.dismiss();
        }
    }

    fn to_feedback(&self) -> ActionFeedback {
        ActionFeedback {
            id: self.id.clone(),
            status: self.status.clone(),
            message: self.message.clone(),
            busy: self.busy,
        }
    }
}

use crate::app_icons::InstalledAppIndex;

/// Detects high-priority broadcast control frames and video keyframes for optional
/// Selective Burst Redundancy (SRT control packets, H.264/HEVC IDR/SPS/PPS, MPEG-TS RAI).
pub fn detect_keyframe_or_control(protocol: &str, payload: &[u8]) -> bool {
    if payload.is_empty() {
        return false;
    }
    if protocol.eq_ignore_ascii_case("udp") {
        if (payload[0] & 0x80) != 0 && payload[0] != 0x47 {
            return true;
        }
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
/// fail-open per-process capture, remote Linux relay Castr hot-reload, and live UI snapshots.
pub async fn run_dataplane(
    state: Arc<RuntimeState>,
    mut cmd_rx: mpsc::Receiver<ControlCommand>,
    mut shutdown: watch::Receiver<bool>,
) {
    let initial_cfg = state.current_config();
    let shared_auth_key: Arc<ArcSwap<Vec<u8>>> =
        Arc::new(ArcSwap::from_pointee(initial_cfg.relay.auth_token.as_bytes().to_vec()));

    let capture_handle = CaptureEngineHandle::new(
        initial_cfg.capture.proxy_listen_addr.clone(),
        initial_cfg.capture.transparent_enabled,
        &initial_cfg.capture.windivert_dll_path,
    );
    spawn_capture_engines(
        Arc::clone(&capture_handle),
        initial_cfg.capture.windivert_dll_path.clone(),
        shutdown.clone(),
    );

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
    let mut last_socket_rebind: HashMap<String, Instant> = HashMap::new();
    let mut seq_counters: HashMap<u32, u64> = HashMap::new();
    let mut reset_epochs: HashMap<u32, u64> = HashMap::new();
    let mut remote_relay = RemoteRelayViewModel::default();
    let mut action_tracker = ActionStateTracker::default();
    let mut relay_was_connected = false;
    let mut probe_seq: u64 = 1;
    let mut admin_req_seq: u64 = 1;
    let mut dante_bypassed_frames: u64 = 0;
    let mut ui_tick_counter: u64 = 0;

    let (wan_rx_tx, mut wan_rx_rx) = mpsc::channel::<WanRxEvent>(4096);
    let (ingest_tx, mut ingest_rx) = mpsc::channel::<IngestFrame>(4096);
    let (host_scan_tx, mut host_scan_rx) =
        mpsc::channel::<(RunningProcessSnapshot, Vec<DetectedInterface>)>(4);
    let mut host_scan_in_flight = false;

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
    let mut installed_apps = InstalledAppIndex::scan();

    // Auto-discover genuinely installed/running broadcast apps on first run (when apps list is empty)
    if initial_cfg.apps.is_empty() {
        let discovered =
            installed_apps.discover_broadcast_apps(&running_procs, &initial_cfg.exclusions);
        if !discovered.is_empty() {
            let names: Vec<String> = discovered.iter().map(|a| a.display_name.clone()).collect();
            let mut next_cfg = (*initial_cfg).clone();
            next_cfg.apps = discovered;
            if let Err(err) = state.swap_config(next_cfg.clone(), true) {
                warn!("failed to persist discovered broadcast apps: {err:#}");
                let _ = state.swap_config(next_cfg, false);
            }
            push_event(
                &mut events,
                "ok",
                format!(
                    "Detected {} installed broadcast app(s): {}",
                    names.len(),
                    names.join(", ")
                ),
            );
        } else {
            push_event(
                &mut events,
                "info",
                "No known broadcast apps detected yet — use Scan Installed Apps or Add Application",
            );
        }
    }

    let startup_cfg = state.current_config();
    let now = Instant::now();
    for wan in &startup_cfg.wans {
        policy.upsert_wan(&wan.id, wan.enabled, now);
    }
    reconcile_sockets_and_listeners(
        &startup_cfg.wans,
        &detected_nics,
        &startup_cfg.exclusions,
        &mut wan_pool,
        &mut wan_rx_tasks,
        &wan_rx_tx,
        &shared_auth_key,
        &mut pending_probes,
    );
    reconcile_ingest_listeners(&startup_cfg.ingests, &mut ingest_pool, &ingest_tx);

    let relay_resolver = RelayResolver::default();
    let resolved_initial = relay_resolver
        .resolve_with_short_timeout(&startup_cfg.relay.endpoint, Duration::from_millis(1500))
        .await;

    sync_capture_routing(
        &startup_cfg,
        &policy,
        &wan_pool,
        &running_procs,
        resolved_initial,
        &capture_handle,
    );

    // Auto-connect immediately on startup: probe every active WAN and request relay status
    // right away without waiting for periodic intervals.
    if let Some(relay_addr) = resolved_initial {
        send_probe_burst(
            &startup_cfg,
            relay_addr,
            &mut policy,
            &wan_pool,
            &mut pending_probes,
            &mut probe_seq,
            &mut events,
        )
        .await;
        admin_req_seq = admin_req_seq.wrapping_add(1);
        let init_req = RelayAdminRequest::GetStatus {
            req_id: admin_req_seq,
        };
        send_admin_request(
            &init_req,
            &policy,
            &wan_pool,
            None,
            true,
            relay_addr,
            startup_cfg.relay.auth_token.as_bytes(),
        )
        .await;
    }

    let mut current_probe_interval_ms = startup_cfg.relay.probe_interval_ms.max(100);
    let mut probe_tick = tokio::time::interval(Duration::from_millis(current_probe_interval_ms));
    probe_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut return_flush_tick = tokio::time::interval(Duration::from_millis(15));
    return_flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut ui_tick = tokio::time::interval(Duration::from_millis(250));
    ui_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut proc_tick = tokio::time::interval(Duration::from_millis(1500));
    proc_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut relay_sync_tick = tokio::time::interval(Duration::from_secs(5));
    relay_sync_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    publish_ui_snapshot(
        &state,
        &mut policy,
        &wan_pool,
        &mut wan_inbound_rates,
        &stream_stats,
        &remote_relay,
        &action_tracker,
        false,
        &capture_handle,
        dante_bypassed_frames,
        &detected_nics,
        &running_procs,
        &mut installed_apps,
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
                let cmd_now = Instant::now();
                let endpoint_before = state.current_config().relay.endpoint.clone();
                let auth_before = state.current_config().relay.auth_token.clone();

                // Intercept remote Linux relay admin RPC commands and dispatch over UDP tunnel
                let pending_admin_req: Option<(&'static str, String, RelayAdminRequest)> = match &cmd {
                    ControlCommand::RelayFetchStatus => {
                        admin_req_seq = admin_req_seq.wrapping_add(1);
                        Some((
                            "sync-relay",
                            "Syncing live status from cloud relay...".into(),
                            RelayAdminRequest::GetStatus { req_id: admin_req_seq },
                        ))
                    }
                    ControlCommand::RelayUpsertTarget { stream_id, name, protocol, remote_addr } => {
                        admin_req_seq = admin_req_seq.wrapping_add(1);
                        Some((
                            "push-target",
                            format!("Pushing target #{stream_id} ({remote_addr}) to cloud relay..."),
                            RelayAdminRequest::UpsertTarget {
                                req_id: admin_req_seq,
                                target: RelayTargetSpec {
                                    stream_id: *stream_id,
                                    name: name.clone(),
                                    protocol: protocol.clone(),
                                    remote_addr: remote_addr.clone(),
                                    reconnect_backoff_ms: 500,
                                },
                            },
                        ))
                    }
                    ControlCommand::RelayRemoveTarget { stream_id } => {
                        admin_req_seq = admin_req_seq.wrapping_add(1);
                        Some((
                            "remove-target",
                            format!("Removing outbound target #{stream_id} on cloud relay..."),
                            RelayAdminRequest::RemoveTarget {
                                req_id: admin_req_seq,
                                stream_id: *stream_id,
                            },
                        ))
                    }
                    ControlCommand::RelayUpdateReorder { max_window, max_jitter_delay_ms } => {
                        admin_req_seq = admin_req_seq.wrapping_add(1);
                        Some((
                            "update-reorder",
                            format!("Updating relay reorder buffer ({max_window} pkts / {max_jitter_delay_ms} ms)..."),
                            RelayAdminRequest::UpdateReorder {
                                req_id: admin_req_seq,
                                max_window: *max_window,
                                max_jitter_delay_ms: *max_jitter_delay_ms,
                            },
                        ))
                    }
                    _ => None,
                };

                if let Some((action_id, progress_msg, req)) = pending_admin_req {
                    let req_id = match &req {
                        RelayAdminRequest::GetStatus { req_id }
                        | RelayAdminRequest::UpsertTarget { req_id, .. }
                        | RelayAdminRequest::RemoveTarget { req_id, .. }
                        | RelayAdminRequest::UpdateReorder { req_id, .. } => *req_id,
                    };
                    let cfg = state.current_config();
                    let resolved = match relay_resolver.resolve_now(&cfg.relay.endpoint) {
                        Some(addr) => Some(addr),
                        None => {
                            relay_resolver
                                .resolve_with_short_timeout(
                                    &cfg.relay.endpoint,
                                    Duration::from_millis(1500),
                                )
                                .await
                        }
                    };
                    if let Some(relay_addr) = resolved {
                        action_tracker.begin(action_id, progress_msg, Some(req_id), cmd_now);
                        let broadcast_unsynced = matches!(req, RelayAdminRequest::GetStatus { .. }) && !remote_relay.synced;
                        send_admin_request(
                            &req,
                            &policy,
                            &wan_pool,
                            None,
                            broadcast_unsynced,
                            relay_addr,
                            cfg.relay.auth_token.as_bytes(),
                        ).await;
                    } else {
                        action_tracker.fail(
                            action_id,
                            format!("Could not resolve relay endpoint '{}'", cfg.relay.endpoint),
                            cmd_now,
                        );
                        push_event(&mut events, "warn", "Cannot reach cloud relay endpoint for remote config update");
                    }
                } else {
                    handle_control_command(
                        cmd,
                        &state,
                        &mut policy,
                        &mut queue,
                        &mut wan_pool,
                        &mut wan_rx_tasks,
                        &wan_rx_tx,
                        &shared_auth_key,
                        &mut pending_probes,
                        &mut ingest_pool,
                        &ingest_tx,
                        &capture_handle,
                        &mut detected_nics,
                        &mut running_procs,
                        &mut installed_apps,
                        &mut events,
                        &mut action_tracker,
                    );
                }

                let cfg_after = state.current_config();
                let endpoint_changed = cfg_after.relay.endpoint != endpoint_before;
                let auth_changed = cfg_after.relay.auth_token != auth_before;
                if endpoint_changed || auth_changed {
                    let action_id = if auth_changed && !endpoint_changed {
                        "set-token"
                    } else {
                        "apply-endpoint"
                    };
                    if endpoint_changed {
                        relay_resolver.invalidate();
                    }
                    pending_probes.clear();
                    relay_was_connected = false;
                    remote_relay.synced = false;
                    remote_relay.last_message = "Connecting to cloud relay...".into();
                    shared_auth_key.store(Arc::new(cfg_after.relay.auth_token.as_bytes().to_vec()));
                    if let Some(relay_addr) = relay_resolver
                        .resolve_with_short_timeout(
                            &cfg_after.relay.endpoint,
                            Duration::from_millis(1500),
                        )
                        .await
                    {
                        send_probe_burst(
                            &cfg_after,
                            relay_addr,
                            &mut policy,
                            &wan_pool,
                            &mut pending_probes,
                            &mut probe_seq,
                            &mut events,
                        ).await;
                        admin_req_seq = admin_req_seq.wrapping_add(1);
                        let req = RelayAdminRequest::GetStatus { req_id: admin_req_seq };
                        action_tracker.begin(
                            action_id,
                            if action_id == "set-token" {
                                format!("Authenticating with {}...", cfg_after.relay.endpoint)
                            } else {
                                format!("Connecting to {}...", cfg_after.relay.endpoint)
                            },
                            Some(admin_req_seq),
                            Instant::now(),
                        );
                        send_admin_request(
                            &req,
                            &policy,
                            &wan_pool,
                            None,
                            true,
                            relay_addr,
                            cfg_after.relay.auth_token.as_bytes(),
                        ).await;
                    } else {
                        action_tracker.fail(
                            action_id,
                            format!("Saved, but could not resolve '{}'", cfg_after.relay.endpoint),
                            Instant::now(),
                        );
                    }
                }
                let next_interval = cfg_after.relay.probe_interval_ms.max(100);
                if next_interval != current_probe_interval_ms {
                    current_probe_interval_ms = next_interval;
                    probe_tick = tokio::time::interval(Duration::from_millis(current_probe_interval_ms));
                    probe_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                }

                let cur_relay_addr = relay_resolver.cached_addr(&cfg_after.relay.endpoint);
                sync_capture_routing(
                    &cfg_after,
                    &policy,
                    &wan_pool,
                    &running_procs,
                    cur_relay_addr,
                    &capture_handle,
                );
                drain_policy_events(&mut policy, &mut events);
                publish_ui_snapshot(
                    &state,
                    &mut policy,
                    &wan_pool,
                    &mut wan_inbound_rates,
                    &stream_stats,
                    &remote_relay,
                    &action_tracker,
                    (ui_tick_counter / 2) % 2 == 1,
                    &capture_handle,
                    dante_bypassed_frames,
                    &detected_nics,
                    &running_procs,
                    &mut installed_apps,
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

                            // Immediately complete relay handshake & UI sync on initial connect or reconnect
                            if !relay_was_connected || !remote_relay.synced {
                                let cfg = state.current_config();
                                if !relay_was_connected {
                                    relay_was_connected = true;
                                    push_event(
                                        &mut events,
                                        "ok",
                                        format!(
                                            "Connected to cloud relay {} via {} ({:.0} ms)",
                                            cfg.relay.endpoint, wan_id, rtt_ms
                                        ),
                                    );
                                }
                                if let Some(relay_addr) = relay_resolver.resolve_now(&cfg.relay.endpoint) {
                                    admin_req_seq = admin_req_seq.wrapping_add(1);
                                    let req = RelayAdminRequest::GetStatus { req_id: admin_req_seq };
                                    send_admin_request(
                                        &req,
                                        &policy,
                                        &wan_pool,
                                        Some(wan_id.as_str()),
                                        false,
                                        relay_addr,
                                        cfg.relay.auth_token.as_bytes(),
                                    ).await;
                                }
                                publish_ui_snapshot(
                                    &state,
                                    &mut policy,
                                    &wan_pool,
                                    &mut wan_inbound_rates,
                                    &stream_stats,
                                    &remote_relay,
                                    &action_tracker,
                                    (ui_tick_counter / 2) % 2 == 1,
                                    &capture_handle,
                                    dante_bypassed_frames,
                                    &detected_nics,
                                    &running_procs,
                                    &mut installed_apps,
                                    &events,
                                    received_at,
                                );
                            }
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
                                ..ReorderConfig::default()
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
                    WanRxEvent::AdminResponse { response } => {
                        let RelayAdminResponse::Status {
                            req_id,
                            ok,
                            message,
                            uptime_secs,
                            config_revision,
                            bind_addr,
                            max_window,
                            max_jitter_delay_ms,
                            targets,
                            streams,
                        } = response;
                        let now_resp = Instant::now();
                        let target_count = targets.len();
                        let changed = remote_relay.config_revision != config_revision
                            || (!message.is_empty() && message != "OK");
                        remote_relay = RemoteRelayViewModel {
                            synced: true,
                            uptime_secs,
                            config_revision,
                            bind_addr,
                            max_window,
                            max_jitter_delay_ms,
                            last_message: message.clone(),
                            targets,
                            streams,
                        };
                        let feedback_msg = if message == "OK" || message.is_empty() {
                            format!(
                                "Cloud relay synced (Rev #{config_revision} · {target_count} target{})",
                                if target_count == 1 { "" } else { "s" }
                            )
                        } else {
                            message.clone()
                        };
                        action_tracker.resolve_rpc(req_id, ok, feedback_msg, now_resp);
                        if changed && message != "OK" {
                            push_event(
                                &mut events,
                                if ok { "ok" } else { "warn" },
                                format!("Cloud Relay: {message}"),
                            );
                        }
                        publish_ui_snapshot(
                            &state,
                            &mut policy,
                            &wan_pool,
                            &mut wan_inbound_rates,
                            &stream_stats,
                            &remote_relay,
                            &action_tracker,
                            (ui_tick_counter / 2) % 2 == 1,
                            &capture_handle,
                            dante_bypassed_frames,
                            &detected_nics,
                            &running_procs,
                            &mut installed_apps,
                            &events,
                            now_resp,
                        );
                    }
                }
            }
            Some(first_frame) = ingest_rx.recv() => {
                let cfg = state.current_config();
                let relay_addr = relay_resolver.resolve_now(&cfg.relay.endpoint);

                let mut batch = Vec::with_capacity(64);
                batch.push(first_frame);
                while batch.len() < 64 {
                    match ingest_rx.try_recv() {
                        Ok(f) => batch.push(f),
                        Err(_) => break,
                    }
                }

                for frame in batch {
                    let class = classify_process(&frame.app_exe, &cfg.apps, &cfg.exclusions);
                    if class == TrafficClass::ExcludedDante {
                        dante_bypassed_frames += 1;
                        debug!(exe = %frame.app_exe, "bypassed Dante local audio frame");
                        continue;
                    }
                    // Honor explicit ingest tier="tier1" unless the user intentionally toggled
                    // that application rule OFF in Broadcast App Patchbay.
                    let is_tier1 = class == TrafficClass::Tier1Broadcast
                        || (frame.explicit_tier1
                            && !has_explicit_disabled_rule(&frame.app_exe, &cfg.apps));

                    if frame.is_stream_reset {
                        queue.purge_stream(frame.stream_id);
                        let epoch_slot = reset_epochs.entry(frame.stream_id).or_insert(0);
                        *epoch_slot = epoch_slot.saturating_add(1).max(now_unix_us()).max(1);
                        let epoch = *epoch_slot;
                        if let Some(addr) = relay_addr {
                            send_stream_reset(
                                frame.stream_id,
                                epoch,
                                is_tier1,
                                &wan_pool,
                                addr,
                                cfg.relay.auth_token.as_bytes(),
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
                }

                if let Some(addr) = relay_addr {
                    drain_tx_queue(
                        &cfg,
                        addr,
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

                // Automatic stale-socket port rotation: if a bound WAN has missed many
                // consecutive probes (e.g. ISP dropped and returned with a blackholed CGNAT
                // or router conntrack entry), rotate to a fresh ephemeral local UDP port.
                let stale_miss_threshold = cfg.steering.missed_probes_down.max(3).saturating_mul(3);
                let stale_wans: Vec<String> = policy
                    .telemetry_snapshots(now)
                    .into_iter()
                    .filter(|(t, _)| t.enabled && t.missed_probes >= stale_miss_threshold)
                    .map(|(t, _)| t.wan_id)
                    .collect();
                for wan_id in stale_wans {
                    let recently_rotated = last_socket_rebind
                        .get(&wan_id)
                        .is_some_and(|ts| now.saturating_duration_since(*ts) < Duration::from_secs(15));
                    if !recently_rotated && wan_pool.get(&wan_id).is_some() {
                        if rotate_wan_socket(
                            &wan_id,
                            &mut wan_pool,
                            &mut wan_rx_tasks,
                            &wan_rx_tx,
                            &shared_auth_key,
                            &mut pending_probes,
                        ) {
                            last_socket_rebind.insert(wan_id.clone(), now);
                            relay_resolver.trigger_background_refresh(&cfg.relay.endpoint);
                            push_event(
                                &mut events,
                                "info",
                                format!("Rotated local UDP port on WAN '{wan_id}' to refresh NAT/conntrack"),
                            );
                        }
                    }
                }

                // Send fresh authenticated probe over every active WAN socket (never blocks on DNS).
                if let Some(relay_addr) = relay_resolver.resolve_now(&cfg.relay.endpoint) {
                    send_probe_burst(
                        &cfg,
                        relay_addr,
                        &mut policy,
                        &wan_pool,
                        &mut pending_probes,
                        &mut probe_seq,
                        &mut events,
                    ).await;
                }

                // Detect relay loss so auto-reconnect immediately re-syncs status once the relay returns.
                let any_active_link = policy
                    .telemetry_snapshots(now)
                    .iter()
                    .any(|(t, _)| t.enabled && t.probes_acked > 0 && t.health != LinkHealthState::Down);
                if !any_active_link && relay_was_connected {
                    relay_was_connected = false;
                    remote_relay.synced = false;
                    remote_relay.last_message = "Reconnecting to cloud relay...".into();
                    push_event(
                        &mut events,
                        "warn",
                        format!("Cloud relay {} unreachable — auto-reconnecting...", cfg.relay.endpoint),
                    );
                }
            }
            _ = relay_sync_tick.tick() => {
                // Periodically refresh remote relay targets & stream telemetry live
                let cfg = state.current_config();
                if let Some(relay_addr) = relay_resolver.resolve_now(&cfg.relay.endpoint) {
                    admin_req_seq = admin_req_seq.wrapping_add(1);
                    let req = RelayAdminRequest::GetStatus { req_id: admin_req_seq };
                    send_admin_request(
                        &req,
                        &policy,
                        &wan_pool,
                        None,
                        !remote_relay.synced,
                        relay_addr,
                        cfg.relay.auth_token.as_bytes(),
                    ).await;
                }
            }
            _ = proc_tick.tick() => {
                // Offload Win32 process snapshot + adapter enumeration to a blocking worker thread
                // so OS syscalls never stall live UDP packet forwarding.
                if !host_scan_in_flight {
                    host_scan_in_flight = true;
                    let exclusions = state.current_config().exclusions.clone();
                    let scan_tx = host_scan_tx.clone();
                    tokio::task::spawn_blocking(move || {
                        let procs = scan_running_processes();
                        let nics = enumerate_interfaces(&exclusions);
                        let _ = scan_tx.blocking_send((procs, nics));
                    });
                }
            }
            Some((next_procs, next_nics)) = host_scan_rx.recv() => {
                host_scan_in_flight = false;
                let cfg = state.current_config();
                running_procs = next_procs;
                detected_nics = next_nics;
                // Auto-reconcile WAN sockets on NIC hot-plug, wake-from-sleep, or DHCP IP renewal!
                let (added, removed) = reconcile_sockets_and_listeners(
                    &cfg.wans,
                    &detected_nics,
                    &cfg.exclusions,
                    &mut wan_pool,
                    &mut wan_rx_tasks,
                    &wan_rx_tx,
                    &shared_auth_key,
                    &mut pending_probes,
                );
                if !added.is_empty() || !removed.is_empty() {
                    push_event(
                        &mut events,
                        "info",
                        format!(
                            "Auto-reconciled NIC/DHCP change live (rebound: {:?}, pruned: {:?})",
                            added, removed
                        ),
                    );
                    if !added.is_empty() {
                        // Refresh DNS asynchronously while keeping last-known-good IP and probe immediately
                        relay_resolver.trigger_background_refresh(&cfg.relay.endpoint);
                        if let Some(relay_addr) = relay_resolver.resolve_now(&cfg.relay.endpoint) {
                            send_probe_burst(
                                &cfg,
                                relay_addr,
                                &mut policy,
                                &wan_pool,
                                &mut pending_probes,
                                &mut probe_seq,
                                &mut events,
                            ).await;
                            if !remote_relay.synced {
                                admin_req_seq = admin_req_seq.wrapping_add(1);
                                let req = RelayAdminRequest::GetStatus { req_id: admin_req_seq };
                                send_admin_request(
                                    &req,
                                    &policy,
                                    &wan_pool,
                                    None,
                                    true,
                                    relay_addr,
                                    cfg.relay.auth_token.as_bytes(),
                                ).await;
                            }
                        }
                    }
                }
                let cur_relay_addr = relay_resolver.cached_addr(&cfg.relay.endpoint);
                sync_capture_routing(
                    &cfg,
                    &policy,
                    &wan_pool,
                    &running_procs,
                    cur_relay_addr,
                    &capture_handle,
                );
            }
            _ = ui_tick.tick() => {
                ui_tick_counter = ui_tick_counter.wrapping_add(1);
                let tick_now = Instant::now();
                action_tracker.tick(tick_now);
                let cfg = state.current_config();
                if let Some(relay_addr) = relay_resolver.resolve_now(&cfg.relay.endpoint) {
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
                let cur_relay_addr = relay_resolver.cached_addr(&cfg.relay.endpoint);
                sync_capture_routing(
                    &cfg,
                    &policy,
                    &wan_pool,
                    &running_procs,
                    cur_relay_addr,
                    &capture_handle,
                );
                publish_ui_snapshot(
                    &state,
                    &mut policy,
                    &wan_pool,
                    &mut wan_inbound_rates,
                    &stream_stats,
                    &remote_relay,
                    &action_tracker,
                    (ui_tick_counter / 2) % 2 == 1,
                    &capture_handle,
                    dante_bypassed_frames,
                    &detected_nics,
                    &running_procs,
                    &mut installed_apps,
                    &events,
                    tick_now,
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

fn sync_capture_routing(
    cfg: &AgentConfig,
    policy: &SteeringPolicy,
    wan_pool: &WanSocketPool,
    running_procs: &RunningProcessSnapshot,
    relay_addr: Option<SocketAddr>,
    capture_handle: &CaptureEngineHandle,
) {
    let resolve_wan_if = |wan_id: Option<&str>| -> (u32, Option<Ipv4Addr>) {
        let Some(id) = wan_id else {
            return (0, None);
        };
        if let Some(bound) = wan_pool.get(id) {
            let ip = bound.effective_bind_ip.parse::<Ipv4Addr>().ok();
            (bound.if_index, ip)
        } else {
            (0, None)
        }
    };

    let (primary_if_index, primary_local_ip) = resolve_wan_if(policy.active_tier1_wan());
    let (secondary_if_index, secondary_local_ip) = resolve_wan_if(policy.active_tier2_wan());

    capture_handle.update_routing(CaptureRoutingState {
        primary_if_index,
        primary_local_ip,
        secondary_if_index,
        secondary_local_ip,
        relay_port: relay_addr.map(|a| a.port()).unwrap_or(41000),
        rules: cfg.apps.clone(),
        exclusions: cfg.exclusions.clone(),
        pid_to_exe: running_procs.pid_to_exe_map(),
    });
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
    shared_auth_key: &Arc<ArcSwap<Vec<u8>>>,
    pending_probes: &mut HashMap<(String, u64), Instant>,
    ingest_pool: &mut HashMap<u32, ManagedIngest>,
    ingest_tx: &mpsc::Sender<IngestFrame>,
    capture_handle: &CaptureEngineHandle,
    detected_nics: &mut Vec<DetectedInterface>,
    running_procs: &mut RunningProcessSnapshot,
    installed_apps: &mut InstalledAppIndex,
    events: &mut VecDeque<EventLogEntry>,
    action_tracker: &mut ActionStateTracker,
) {
    let now = Instant::now();
    let mut cfg = (*state.current_config()).clone();
    let mut persist = false;

    match cmd {
        ControlCommand::ToggleAppTunnel { exe_name, tunneled } => {
            if is_dante_process(&exe_name, &cfg.exclusions) {
                let msg = format!("Blocked tunnel toggle for '{exe_name}': Dante audio is strictly local LAN");
                action_tracker.fail("toggle-app", msg.clone(), now);
                push_event(events, "warn", msg);
                return;
            }
            if let Some(rule) = cfg
                .apps
                .iter_mut()
                .find(|a| a.exe_name.eq_ignore_ascii_case(&exe_name))
            {
                rule.tunneled = tunneled;
                persist = true;
                let msg = format!(
                    "{} ({}) -> {} live",
                    rule.display_name,
                    rule.exe_name,
                    if tunneled {
                        "Tier 1 Tunneled (Primary ISP)"
                    } else {
                        "Bypassed (Untouched Native Path)"
                    }
                );
                action_tracker.complete("toggle-app", msg.clone(), now);
                push_event(events, "info", msg);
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
                action_tracker.fail("add-app", "Enter an executable filename (e.g. obs64.exe)", now);
                return;
            }
            if is_dante_process(trimmed, &cfg.exclusions) {
                let msg = format!("Refused to add '{trimmed}': Dante audio processes cannot be WAN-tunneled");
                action_tracker.fail("add-app", msg.clone(), now);
                push_event(events, "warn", msg);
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
            let msg = format!("Added live per-process rule for '{trimmed}'");
            action_tracker.complete("add-app", msg.clone(), now);
            push_event(events, "ok", msg);
        }
        ControlCommand::RemoveAppRule { exe_name } => {
            let before = cfg.apps.len();
            cfg.apps
                .retain(|a| !a.exe_name.eq_ignore_ascii_case(&exe_name));
            if cfg.apps.len() != before {
                persist = true;
                let msg = format!("Removed custom app rule '{exe_name}'");
                action_tracker.complete("remove-app", msg.clone(), now);
                push_event(events, "info", msg);
            }
        }
        ControlCommand::AddWanLink {
            name,
            interface_name,
            local_ip,
        } => {
            let clean_name = name.trim();
            if clean_name.is_empty() {
                action_tracker.fail("add-wan", "Enter a WAN link name before binding", now);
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
            let msg = format!("Bound WAN channel '{clean_name}' live without restarting streams");
            action_tracker.complete("add-wan", msg.clone(), now);
            push_event(events, "ok", msg);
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
                pending_probes.retain(|(id, _), _| id != &wan_id);
                persist = true;
                action_tracker.complete("remove-wan", format!("Removed WAN link '{wan_id}' live"), now);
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
                    let msg = format!("Updated failover priority for '{wan_id}' live");
                    action_tracker.complete("reorder-wan", msg.clone(), now);
                    push_event(events, "info", msg);
                }
            }
        }
        ControlCommand::ToggleWanEnabled { wan_id, enabled } => {
            if let Some(w) = cfg.wans.iter_mut().find(|w| w.id == wan_id) {
                w.enabled = enabled;
                policy.upsert_wan(&wan_id, enabled, now);
                if !enabled {
                    pending_probes.retain(|(id, _), _| id != &wan_id);
                }
                persist = true;
                let msg = format!(
                    "WAN '{}' {} live",
                    w.name,
                    if enabled { "enabled" } else { "disabled" }
                );
                action_tracker.complete("toggle-wan", msg.clone(), now);
                push_event(events, if enabled { "ok" } else { "warn" }, msg);
            }
        }
        ControlCommand::SetPrimaryWan { wan_id } => {
            if let Some(wan_name) = cfg.wans.iter().find(|w| w.id == wan_id).map(|w| w.name.clone()) {
                if cfg.steering.secondary_wan.as_deref() == Some(wan_id.as_str()) {
                    cfg.steering.secondary_wan = cfg.steering.primary_wan.clone();
                }
                cfg.steering.primary_wan = Some(wan_id.clone());
                policy.set_primary_wan(cfg.steering.primary_wan.clone(), now);
                policy.set_secondary_wan(cfg.steering.secondary_wan.clone(), now);
                persist = true;
                action_tracker.complete("set-primary", format!("Assigned '{wan_name}' as Primary WAN live"), now);
            }
        }
        ControlCommand::SetSecondaryWan { wan_id } => {
            if let Some(wan_name) = cfg.wans.iter().find(|w| w.id == wan_id).map(|w| w.name.clone()) {
                if cfg.steering.primary_wan.as_deref() == Some(wan_id.as_str()) {
                    cfg.steering.primary_wan = cfg.steering.secondary_wan.clone();
                }
                cfg.steering.secondary_wan = Some(wan_id.clone());
                policy.set_primary_wan(cfg.steering.primary_wan.clone(), now);
                policy.set_secondary_wan(cfg.steering.secondary_wan.clone(), now);
                persist = true;
                action_tracker.complete("set-secondary", format!("Assigned '{wan_name}' as Secondary WAN live"), now);
            }
        }
        ControlCommand::SetSteeringMode { mode } => {
            cfg.steering.mode = mode;
            policy.set_mode(mode, now);
            persist = true;
            let mode_label = match mode {
                SteeringMode::PrimarySecondarySplit => "Primary + Secondary Split",
                SteeringMode::FailoverOnly => "Failover Only",
                SteeringMode::SelectiveBurstRedundancy => "Selective Burst Redundancy",
            };
            action_tracker.complete("steering-mode", format!("Steering mode switched to {mode_label} live"), now);
        }
        ControlCommand::UpdateRelayEndpoint { endpoint } => {
            let trimmed = endpoint.trim();
            if trimmed.is_empty() {
                action_tracker.fail("apply-endpoint", "Enter a valid relay host:port (e.g. relay.example.com:41000)", now);
            } else {
                let unchanged = cfg.relay.endpoint == trimmed;
                cfg.relay.endpoint = trimmed.to_string();
                persist = true;
                push_event(
                    events,
                    "info",
                    format!("Updated cloud relay endpoint live -> {trimmed}"),
                );
                if unchanged {
                    action_tracker.complete("apply-endpoint", format!("Relay endpoint verified ({trimmed})"), now);
                }
            }
        }
        ControlCommand::UpdateRelayAuthToken { auth_token } => {
            let trimmed = auth_token.trim().to_string();
            let unchanged = cfg.relay.auth_token == trimmed;
            cfg.relay.auth_token = trimmed;
            shared_auth_key.store(Arc::new(cfg.relay.auth_token.as_bytes().to_vec()));
            persist = true;
            let msg = if cfg.relay.auth_token.is_empty() {
                "Cleared relay pre-shared auth token live"
            } else {
                "Updated relay pre-shared auth token live"
            };
            push_event(events, "ok", msg);
            if unchanged {
                action_tracker.complete("set-token", msg, now);
            }
        }
        ControlCommand::SetTransparentCapture { enabled } => {
            cfg.capture.transparent_enabled = enabled;
            capture_handle.set_transparent_desired(enabled);
            persist = true;
            let msg = if enabled {
                "Enabled fail-open WinDivert transparent per-process capture live"
            } else {
                "Switched to fail-open Proxy + Direct Ingest capture live"
            };
            action_tracker.complete("toggle-capture", msg, now);
            push_event(events, if enabled { "ok" } else { "info" }, msg);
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
            let msg = format!(
                "Applied failover policy live (loss {:.1}%, RTT {:.0} ms, hold {}s, Tier 2 cap {} kbps)",
                cfg.steering.loss_failover_pct,
                cfg.steering.rtt_failover_ms,
                cfg.steering.recovery_stability_secs,
                cfg.steering.tier2_max_kbps
            );
            action_tracker.complete("apply-policy", msg.clone(), now);
            push_event(events, "ok", msg);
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
                shared_auth_key,
                pending_probes,
            );
            let msg = format!("Scanned network adapters ({} IPv4 NICs detected)", detected_nics.len());
            action_tracker.complete("refresh-nics", msg.clone(), now);
            push_event(events, "info", msg);
        }
        ControlCommand::RefreshProcesses => {
            *running_procs = scan_running_processes();
            *installed_apps = InstalledAppIndex::scan();
            let msg = "Refreshed running Windows processes & application icons".to_string();
            action_tracker.complete("refresh-procs", msg.clone(), now);
            push_event(events, "info", msg);
        }
        ControlCommand::ScanInstalledApps => {
            *running_procs = scan_running_processes();
            *installed_apps = InstalledAppIndex::scan();
            let discovered = installed_apps.discover_broadcast_apps(running_procs, &cfg.exclusions);
            let mut added_names = Vec::new();
            for app in discovered {
                if !cfg
                    .apps
                    .iter()
                    .any(|existing| existing.exe_name.eq_ignore_ascii_case(&app.exe_name))
                {
                    added_names.push(app.display_name.clone());
                    cfg.apps.push(app);
                }
            }
            if !added_names.is_empty() {
                persist = true;
                let msg = format!(
                    "Found {} new broadcast app(s): {}",
                    added_names.len(),
                    added_names.join(", ")
                );
                action_tracker.complete("scan-apps", msg.clone(), now);
                push_event(events, "ok", msg);
            } else if cfg.apps.is_empty() {
                let msg = "Scan complete — no supported broadcast apps found (use Add Application for custom tools)".to_string();
                action_tracker.complete("scan-apps", msg.clone(), now);
                push_event(events, "info", msg);
            } else {
                let msg = format!(
                    "Scan complete — all {} detected broadcast app(s) are up to date",
                    cfg.apps.len()
                );
                action_tracker.complete("scan-apps", msg.clone(), now);
                push_event(events, "info", msg);
            }
        }
        ControlCommand::ClearEvents => {
            events.clear();
            push_event(events, "info", "Telemetry log cleared");
            action_tracker.complete("clear-events", "Event log cleared", now);
        }
        ControlCommand::DismissActionFeedback => {
            action_tracker.dismiss();
            return;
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
            capture_handle.set_transparent_desired(disk_cfg.capture.transparent_enabled);
            shared_auth_key.store(Arc::new(disk_cfg.relay.auth_token.as_bytes().to_vec()));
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
                shared_auth_key,
                pending_probes,
            );
            reconcile_ingest_listeners(&cfg.ingests, ingest_pool, ingest_tx);
            let msg = format!(
                "Hot-reloaded win-agent.toml (rev #{}) without restarting streams",
                state.revision()
            );
            action_tracker.complete("disk-reload", msg.clone(), now);
            push_event(events, "ok", msg);
            return;
        }
        ControlCommand::RelayFetchStatus
        | ControlCommand::RelayUpsertTarget { .. }
        | ControlCommand::RelayRemoveTarget { .. }
        | ControlCommand::RelayUpdateReorder { .. } => {}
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
            shared_auth_key,
            pending_probes,
        );
        reconcile_ingest_listeners(&cfg.ingests, ingest_pool, ingest_tx);
    }
}

#[allow(clippy::too_many_arguments)]
fn reconcile_sockets_and_listeners(
    wans: &[WanConfig],
    detected_nics: &[DetectedInterface],
    exclusions: &crate::state::ExclusionConfig,
    wan_pool: &mut WanSocketPool,
    wan_rx_tasks: &mut HashMap<String, JoinHandle<()>>,
    wan_rx_tx: &mpsc::Sender<WanRxEvent>,
    shared_auth_key: &Arc<ArcSwap<Vec<u8>>>,
    pending_probes: &mut HashMap<(String, u64), Instant>,
) -> (Vec<String>, Vec<String>) {
    let (added, removed) = wan_pool.reconcile(wans, detected_nics, exclusions);
    for id in &removed {
        pending_probes.retain(|(wid, _), _| wid != id);
        if let Some(handle) = wan_rx_tasks.remove(id) {
            handle.abort();
        }
    }
    for id in &added {
        if let Some(bound) = wan_pool.get(id) {
            let handle = spawn_wan_rx_task(
                id.clone(),
                Arc::clone(&bound.socket),
                wan_rx_tx.clone(),
                Arc::clone(shared_auth_key),
            );
            wan_rx_tasks.insert(id.clone(), handle);
        }
    }
    (added, removed)
}

fn rotate_wan_socket(
    wan_id: &str,
    wan_pool: &mut WanSocketPool,
    wan_rx_tasks: &mut HashMap<String, JoinHandle<()>>,
    wan_rx_tx: &mpsc::Sender<WanRxEvent>,
    shared_auth_key: &Arc<ArcSwap<Vec<u8>>>,
    pending_probes: &mut HashMap<(String, u64), Instant>,
) -> bool {
    if !wan_pool.rebind_wan(wan_id) {
        return false;
    }
    pending_probes.retain(|(wid, _), _| wid != wan_id);
    if let Some(old) = wan_rx_tasks.remove(wan_id) {
        old.abort();
    }
    if let Some(bound) = wan_pool.get(wan_id) {
        let handle = spawn_wan_rx_task(
            wan_id.to_string(),
            Arc::clone(&bound.socket),
            wan_rx_tx.clone(),
            Arc::clone(shared_auth_key),
        );
        wan_rx_tasks.insert(wan_id.to_string(), handle);
    }
    true
}

fn spawn_wan_rx_task(
    wan_key: String,
    sock: Arc<tokio::net::UdpSocket>,
    tx: mpsc::Sender<WanRxEvent>,
    auth: Arc<ArcSwap<Vec<u8>>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut buf = vec![0u8; 9000];
        // IMPORTANT: On Windows (Winsock), sending UDP probes to a restarting or offline
        // relay produces ICMP Port Unreachable -> recv_from returns WSAECONNRESET (10054).
        // Never exit this loop on transient errors, otherwise the WAN can never auto-reconnect!
        loop {
            let len = match sock.recv_from(&mut buf).await {
                Ok((len, _)) => len,
                Err(err) => match err.kind() {
                    std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::WouldBlock
                    | std::io::ErrorKind::Interrupted => continue,
                    _ => {
                        debug!(wan = %wan_key, "transient WAN UDP recv_from error: {err}");
                        tokio::time::sleep(Duration::from_millis(15)).await;
                        continue;
                    }
                },
            };
            let rx_at = Instant::now();
            let key_guard = auth.load();
            if let Ok(pkt) = decode_packet_auth(&buf[..len], &key_guard) {
                if pkt.header.flags.contains(PacketFlags::PROBE_ACK) {
                    if let Ok(probe) = decode_probe_payload(&pkt.payload) {
                        let _ = tx.try_send(WanRxEvent::ProbeAck {
                            wan_id: wan_key.clone(),
                            probe_id: probe.probe_id,
                            received_at: rx_at,
                        });
                    }
                } else if pkt.header.stream_id == ADMIN_STREAM_ID
                    && pkt.header.flags.contains(PacketFlags::CONTROL)
                {
                    if let Ok(resp) = decode_admin_response(&pkt.payload) {
                        let _ = tx.try_send(WanRxEvent::AdminResponse { response: resp });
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
    })
}

#[allow(clippy::too_many_arguments)]
async fn send_probe_burst(
    cfg: &AgentConfig,
    relay_addr: SocketAddr,
    policy: &mut SteeringPolicy,
    wan_pool: &WanSocketPool,
    pending_probes: &mut HashMap<(String, u64), Instant>,
    probe_seq: &mut u64,
    events: &mut VecDeque<EventLogEntry>,
) {
    let now = Instant::now();
    let auth = cfg.relay.auth_token.as_bytes();
    for (wan_id, wire_wan_id, sock) in wan_pool.active_sockets() {
        let pid = *probe_seq;
        *probe_seq = probe_seq.wrapping_add(1);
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
        if let Ok(wire) = encode_packet_auth(&hdr, &payload, auth) {
            if let Some(tracker) = policy.tracker_mut(&wan_id) {
                tracker.record_probe_sent();
            }
            match sock.send_to(&wire, relay_addr).await {
                Ok(_) => {
                    pending_probes.insert((wan_id, pid), now);
                }
                Err(err) => {
                    debug!(wan = %wan_id, "probe send_to failed ({err}); counting as immediate probe loss");
                    policy.record_probe_timeout(&wan_id, now);
                }
            }
        }
    }
    drain_policy_events(policy, events);
}

#[allow(clippy::too_many_arguments)]
async fn send_admin_request(
    req: &RelayAdminRequest,
    policy: &SteeringPolicy,
    wan_pool: &WanSocketPool,
    preferred_wan: Option<&str>,
    broadcast_all_when_unsynced: bool,
    relay_addr: SocketAddr,
    auth_key: &[u8],
) {
    let Ok(payload) = encode_admin_request(req) else {
        return;
    };
    let mut candidate_wans: Vec<String> = Vec::new();
    if let Some(pref) = preferred_wan {
        candidate_wans.push(pref.to_string());
    }
    for wan_id in policy.select_paths(true, true).target_wans {
        if !candidate_wans.iter().any(|w| w == &wan_id) {
            candidate_wans.push(wan_id);
        }
    }
    for (wan_id, _, _) in wan_pool.active_sockets() {
        if !candidate_wans.iter().any(|w| w == &wan_id) {
            candidate_wans.push(wan_id);
        }
    }
    for wan_id in candidate_wans {
        if let Some(bound) = wan_pool.get(&wan_id) {
            let hdr = PacketHeader::new(
                PacketFlags::new(PacketFlags::CONTROL),
                TrafficTier::Tier1Broadcast,
                ADMIN_STREAM_ID,
                bound.wire_wan_id,
                0,
                now_unix_us(),
                payload.len() as u16,
            );
            if let Ok(wire) = encode_packet_auth(&hdr, &payload, auth_key) {
                if bound.socket.send_to(&wire, relay_addr).await.is_ok()
                    && !broadcast_all_when_unsynced
                {
                    break;
                }
            }
        }
    }
}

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
    let sock = match bind_local_udp_ingest_socket(&ingest.listen_addr) {
        Ok(s) => s,
        Err(err) => {
            warn!(addr = %ingest.listen_addr, "unable to bind local UDP ingest: {err:#}");
            return;
        }
    };
    let explicit_tier1 = ingest.tier.eq_ignore_ascii_case("tier1");
    info!(
        stream_id = ingest.stream_id,
        addr = %ingest.listen_addr,
        name = %ingest.name,
        "bidirectional local UDP/SRT stream ingest listening (4MB buffers, CONNRESET disabled)"
    );
    let mut buf = vec![0u8; 65536];
    let mut last_peer: Option<SocketAddr> = None;
    let mut last_rx_at: Option<Instant> = None;

    loop {
        tokio::select! {
            _ = sd.changed() => {
                if *sd.borrow() { break; }
            }
            res = sock.recv_from(&mut buf) => {
                match res {
                    Ok((n, peer)) if n > 0 => {
                        let now = Instant::now();
                        let peer_changed = last_peer != Some(peer);
                        let idle_restarted = last_rx_at
                            .is_some_and(|ts| now.saturating_duration_since(ts) >= Duration::from_secs(4));
                        if peer_changed || idle_restarted {
                            info!(
                                stream_id = ingest.stream_id,
                                %peer,
                                peer_changed,
                                idle_restarted,
                                "UDP/SRT encoder session started or resumed — emitting STREAM_RESET"
                            );
                            let _ = tx.try_send(IngestFrame {
                                stream_id: ingest.stream_id,
                                app_exe: ingest.app_exe.clone(),
                                explicit_tier1,
                                is_keyframe_hint: true,
                                is_stream_reset: true,
                                payload: Vec::new(),
                            });
                        }
                        last_peer = Some(peer);
                        last_rx_at = Some(now);
                        let slice = &buf[..n];
                        let is_keyframe_hint = detect_keyframe_or_control("udp", slice);
                        let _ = tx.try_send(IngestFrame {
                            stream_id: ingest.stream_id,
                            app_exe: ingest.app_exe.clone(),
                            explicit_tier1,
                            is_keyframe_hint,
                            is_stream_reset: false,
                            payload: slice.to_vec(),
                        });
                    }
                    Ok(_) => {}
                    Err(err) => match err.kind() {
                        std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::Interrupted => continue,
                        _ => {
                            debug!(stream_id = ingest.stream_id, "transient local UDP ingest recv_from error: {err}");
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    },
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
    let explicit_tier1 = ingest.tier.eq_ignore_ascii_case("tier1");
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
                    let _ = tx.send(IngestFrame {
                        stream_id: ingest.stream_id,
                        app_exe: ingest.app_exe.clone(),
                        explicit_tier1,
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
                                explicit_tier1,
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
    epoch: u64,
    is_tier1: bool,
    wan_pool: &WanSocketPool,
    relay_addr: SocketAddr,
    auth_key: &[u8],
) {
    let tier = if is_tier1 {
        TrafficTier::Tier1Broadcast
    } else {
        TrafficTier::Tier2Standard
    };
    // Broadcast STREAM_RESET across ALL active bound WAN sockets (twice each) so the cloud
    // relay always resynchronizes promptly even during packet loss or mid-failover.
    // The relay deduplicates duplicate copies using the monotonic `epoch`.
    for (_, wire_wan_id, sock) in wan_pool.active_sockets() {
        let hdr = PacketHeader::new(
            PacketFlags::new(PacketFlags::CONTROL | PacketFlags::STREAM_RESET),
            tier,
            stream_id,
            wire_wan_id,
            epoch,
            now_unix_us(),
            0,
        );
        if let Ok(wire) = encode_packet_auth(&hdr, &[], auth_key) {
            let _ = sock.send_to(&wire, relay_addr).await;
            let _ = sock.send_to(&wire, relay_addr).await;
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
    let active_socks = wan_pool.active_sockets();
    if active_socks.is_empty() {
        // No physical WAN socket is currently bound; do not accumulate stale backlog.
        queue.clear();
        return;
    }

    let auth_key = cfg.relay.auth_token.as_bytes();
    let mut processed = 0usize;
    while processed < 512 {
        let now = Instant::now();
        let Some(pkt) = queue.dequeue(now) else {
            break;
        };
        processed += 1;

        let decision = policy.select_paths(pkt.is_tier1, pkt.is_keyframe_or_control);
        let tier = if pkt.is_tier1 {
            TrafficTier::Tier1Broadcast
        } else {
            TrafficTier::Tier2Standard
        };

        let st = stream_stats.entry(pkt.stream_id).or_default();
        st.last_tier1 = pkt.is_tier1;

        let seq_entry = seq_counters.entry(pkt.stream_id).or_insert(1);
        for chunk in pkt.payload.chunks(MAX_PAYLOAD_LEN) {
            let seq_no = *seq_entry;
            *seq_entry = seq_entry.wrapping_add(1);

            let mut sent_any = false;
            let mut sent_wan_id: Option<&str> = None;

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
                if let Ok(wire) = encode_packet_auth(&hdr, chunk, auth_key) {
                    if bound.socket.send_to(&wire, relay_addr).await.is_ok() {
                        policy.record_tx_bytes(wan_id, wire.len(), now);
                        sent_any = true;
                        if sent_wan_id.is_none() {
                            sent_wan_id = Some(wan_id.as_str());
                        }
                    }
                }
            }

            // Fail-safe fallback: if the policy-selected WAN was unbound or returned an OS
            // send error (e.g. ENETUNREACH before probe timeout triggered failover), transmit
            // immediately over any surviving bound WAN socket instead of silently dropping!
            if !sent_any {
                for (fallback_id, wire_wan_id, sock) in &active_socks {
                    if decision.target_wans.iter().any(|w| w == fallback_id) {
                        continue;
                    }
                    let mut flags = PacketFlags::new(PacketFlags::DATA);
                    if pkt.is_keyframe_or_control {
                        flags = flags.with(PacketFlags::KEYFRAME_HINT);
                    }
                    let hdr = PacketHeader::new(
                        flags,
                        tier,
                        pkt.stream_id,
                        *wire_wan_id,
                        seq_no,
                        now_unix_us(),
                        chunk.len() as u16,
                    );
                    if let Ok(wire) = encode_packet_auth(&hdr, chunk, auth_key) {
                        if sock.send_to(&wire, relay_addr).await.is_ok() {
                            policy.record_tx_bytes(fallback_id, wire.len(), now);
                            sent_any = true;
                            sent_wan_id = Some(fallback_id.as_str());
                            break;
                        }
                    }
                }
            }

            if sent_any {
                st.tx_packets += 1;
                if let Some(used_id) = sent_wan_id {
                    st.last_wan_label = cfg
                        .wans
                        .iter()
                        .find(|w| w.id == used_id)
                        .map(|w| w.name.clone())
                        .unwrap_or_else(|| used_id.to_string());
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
    remote_relay: &RemoteRelayViewModel,
    action_tracker: &ActionStateTracker,
    busy_sweep: bool,
    capture_handle: &CaptureEngineHandle,
    dante_bypassed_frames: u64,
    detected_nics: &[DetectedInterface],
    running_procs: &RunningProcessSnapshot,
    installed_apps: &mut InstalledAppIndex,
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

            let (effective_bind_ip, if_index) = wan_pool
                .get(&w.id)
                .map(|b| (b.effective_bind_ip.clone(), b.if_index))
                .unwrap_or_else(|| (w.local_ip.clone(), 0));

            WanViewModel {
                id: w.id.clone(),
                name: w.name.clone(),
                interface_name: w.interface_name.clone(),
                local_ip: w.local_ip.clone(),
                effective_bind_ip,
                if_index,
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
            let is_tier1 = class != TrafficClass::ExcludedDante
                && (class == TrafficClass::Tier1Broadcast
                    || (ing.tier.eq_ignore_ascii_case("tier1")
                        && !has_explicit_disabled_rule(&ing.app_exe, &cfg.apps)));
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
            let pid_count = running_procs.matching_pid_count(&a.exe_name);
            let exe_path = running_procs
                .path_for_exe(&a.exe_name)
                .map(str::to_string)
                .or_else(|| installed_apps.resolve_exe_path(&a.exe_name, Some(&a.display_name)))
                .unwrap_or_default();
            AppViewModel {
                display_name: a.display_name.clone(),
                exe_name: a.exe_name.clone(),
                exe_path,
                category: a.category.clone(),
                tunneled: a.tunneled,
                running: pid_count > 0,
                pid_count,
                is_preset: false,
            }
        })
        .collect();

    let dante_excluded_interfaces = detected_nics.iter().filter(|n| n.is_dante_excluded).count();

    let relay_state = if any_relay_ack {
        "connected".to_string()
    } else if action_tracker.busy
        && matches!(
            action_tracker.id.as_str(),
            "apply-endpoint" | "set-token" | "sync-relay"
        )
    {
        "connecting".to_string()
    } else {
        "offline".to_string()
    };

    state.publish_snapshot(LiveSnapshot {
        relay_endpoint: cfg.relay.endpoint.clone(),
        relay_auth_configured: !cfg.relay.auth_token.is_empty(),
        relay_connected: any_relay_ack,
        relay_state,
        action_feedback: action_tracker.to_feedback(),
        busy_sweep,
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
        remote_relay: remote_relay.clone(),
        capture: capture_handle.snapshot(),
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

#[derive(Clone)]
struct CachedRelayEndpoint {
    endpoint: String,
    addr: SocketAddr,
    resolved_at: Instant,
}

/// Non-blocking DNS resolver for the cloud relay endpoint.
/// Always serves the last-known-good IPv4 address on the packet hot path while refreshing
/// expired entries asynchronously in the background (with a 3s timeout), so Windows DNS
/// outages can never freeze packet forwarding, probing, or failover recovery.
#[derive(Clone, Default)]
struct RelayResolver {
    cache: Arc<ArcSwap<Option<CachedRelayEndpoint>>>,
    in_flight: Arc<AtomicBool>,
}

impl RelayResolver {
    fn cached_addr(&self, endpoint: &str) -> Option<SocketAddr> {
        if let Ok(addr) = endpoint.parse::<SocketAddr>() {
            return Some(addr);
        }
        let guard = self.cache.load();
        if let Some(c) = guard.as_ref() {
            if c.endpoint == endpoint {
                return Some(c.addr);
            }
        }
        None
    }

    fn resolve_now(&self, endpoint: &str) -> Option<SocketAddr> {
        if let Ok(addr) = endpoint.parse::<SocketAddr>() {
            return Some(addr);
        }
        let guard = self.cache.load();
        if let Some(c) = guard.as_ref() {
            if c.endpoint == endpoint {
                if c.resolved_at.elapsed() >= Duration::from_secs(30) {
                    self.trigger_background_refresh(endpoint);
                }
                return Some(c.addr);
            }
        }
        self.trigger_background_refresh(endpoint);
        None
    }

    fn invalidate(&self) {
        self.cache.store(Arc::new(None));
    }

    fn trigger_background_refresh(&self, endpoint: &str) {
        if endpoint.parse::<SocketAddr>().is_ok() || endpoint.trim().is_empty() {
            return;
        }
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let ep = endpoint.to_string();
        let cache = Arc::clone(&self.cache);
        let in_flight = Arc::clone(&self.in_flight);
        tokio::spawn(async move {
            let found_addr = match tokio::time::timeout(
                Duration::from_secs(3),
                tokio::net::lookup_host(ep.as_str()),
            )
            .await
            {
                Ok(Ok(mut addrs)) => addrs.find(|a| a.is_ipv4()),
                _ => None,
            };
            if let Some(addr) = found_addr {
                cache.store(Arc::new(Some(CachedRelayEndpoint {
                    endpoint: ep,
                    addr,
                    resolved_at: Instant::now(),
                })));
            }
            in_flight.store(false, Ordering::Release);
        });
    }

    async fn resolve_with_short_timeout(
        &self,
        endpoint: &str,
        timeout: Duration,
    ) -> Option<SocketAddr> {
        if let Ok(addr) = endpoint.parse::<SocketAddr>() {
            self.cache.store(Arc::new(Some(CachedRelayEndpoint {
                endpoint: endpoint.to_string(),
                addr,
                resolved_at: Instant::now(),
            })));
            return Some(addr);
        }
        let res = tokio::time::timeout(timeout, tokio::net::lookup_host(endpoint)).await;
        if let Ok(Ok(mut addrs)) = res {
            if let Some(addr) = addrs.find(|a| a.is_ipv4()) {
                self.cache.store(Arc::new(Some(CachedRelayEndpoint {
                    endpoint: endpoint.to_string(),
                    addr,
                    resolved_at: Instant::now(),
                })));
                return Some(addr);
            }
        }
        self.cached_addr(endpoint)
    }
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
