#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use clap::Parser;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use steering::{LinkHealthState, SteeringMode, WanRole};
use tokio::sync::{mpsc, watch};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use win_agent::app_icons::NativeIconCache;
use win_agent::state::{AgentConfig, ControlCommand, LiveSnapshot, RuntimeState};
use win_agent::{config_watcher, dataplane};

slint::include_modules!();

const DEFAULT_WIN_AGENT_TOML: &str = include_str!("../../../config/win-agent.toml");
const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Parser)]
#[command(
    name = "stream-bond-agent",
    version,
    about = "Zero-restart Dual-ISP broadcast stream steering agent & Slint UI for Windows"
)]
struct Cli {
    /// Path to hot-reloadable win-agent.toml configuration file.
    /// Defaults to ./config/win-agent.toml if present, otherwise %APPDATA%\StreamBond\win-agent.toml.
    #[arg(short, long)]
    config: Option<PathBuf>,

    /// Run headless without opening the Slint desktop UI
    #[arg(long)]
    headless: bool,
}

/// Keeps persistent `Rc<VecModel<T>>` instances alive so live 250ms telemetry updates mutate rows
/// in-place via `set_row_data` instead of destroying & recreating Slint components (preserving
/// open card menus, hover states, and eliminating 4Hz UI flicker).
struct PersistentUiModels {
    wans: Rc<VecModel<WanItem>>,
    ingests: Rc<VecModel<IngestItem>>,
    remote_targets: Rc<VecModel<RelayTargetItem>>,
    detected_nics: Rc<VecModel<NicCandidate>>,
    apps: Rc<VecModel<AppItem>>,
    running_candidates: Rc<VecModel<SharedString>>,
    events: Rc<VecModel<EventItem>>,
    icon_cache: NativeIconCache,
}

impl PersistentUiModels {
    fn attach(ui: &MainWindow) -> Self {
        let data = ui.global::<AppData>();
        let wans = Rc::new(VecModel::default());
        let ingests = Rc::new(VecModel::default());
        let remote_targets = Rc::new(VecModel::default());
        let detected_nics = Rc::new(VecModel::default());
        let apps = Rc::new(VecModel::default());
        let running_candidates = Rc::new(VecModel::default());
        let events = Rc::new(VecModel::default());

        data.set_wans(ModelRc::from(Rc::clone(&wans)));
        data.set_ingests(ModelRc::from(Rc::clone(&ingests)));
        data.set_remote_targets(ModelRc::from(Rc::clone(&remote_targets)));
        data.set_detected_nics(ModelRc::from(Rc::clone(&detected_nics)));
        data.set_apps(ModelRc::from(Rc::clone(&apps)));
        data.set_running_candidates(ModelRc::from(Rc::clone(&running_candidates)));
        data.set_events(ModelRc::from(Rc::clone(&events)));

        Self {
            wans,
            ingests,
            remote_targets,
            detected_nics,
            apps,
            running_candidates,
            events,
            icon_cache: NativeIconCache::default(),
        }
    }
}

fn sync_vec_model<T: Clone + 'static>(model: &VecModel<T>, next: Vec<T>) {
    let cur_len = model.row_count();
    let new_len = next.len();
    let common = cur_len.min(new_len);
    for (i, item) in next.into_iter().enumerate() {
        if i < common {
            model.set_row_data(i, item);
        } else {
            model.push(item);
        }
    }
    while model.row_count() > new_len {
        model.remove(model.row_count() - 1);
    }
}

/// Win32 single-instance named mutex guard preventing duplicate agents from colliding on local ports.
#[cfg(windows)]
struct SingleInstanceGuard {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl SingleInstanceGuard {
    fn acquire() -> Option<Self> {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
        use windows_sys::Win32::System::Threading::CreateMutexW;

        let name: Vec<u16> = OsStr::new("Local\\StreamBondAgentSingleInstance")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let h = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
            if h.is_null() {
                return Some(Self { handle: std::ptr::null_mut() });
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(h);
                return None;
            }
            Some(Self { handle: h })
        }
    }
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.handle);
            }
        }
    }
}

fn resolve_config_path(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(p) = explicit {
        return p;
    }
    let local_dev = PathBuf::from("config/win-agent.toml");
    if local_dev.exists() {
        return local_dev;
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        let user_cfg = PathBuf::from(appdata)
            .join("StreamBond")
            .join("win-agent.toml");
        if !user_cfg.exists() {
            if let Some(parent) = user_cfg.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&user_cfg, DEFAULT_WIN_AGENT_TOML);
        }
        return user_cfg;
    }
    local_dev
}

fn init_logging(headless: bool) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    if !headless && !cfg!(debug_assertions) {
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            let log_dir = PathBuf::from(local_app_data).join("StreamBond").join("logs");
            if std::fs::create_dir_all(&log_dir).is_ok() {
                let log_path = log_dir.join("stream-bond-agent.log");
                // Rotate log file at 5 MB to prevent unbounded disk growth over long runs
                if let Ok(meta) = std::fs::metadata(&log_path) {
                    if meta.len() >= MAX_LOG_BYTES {
                        let backup = log_dir.join("stream-bond-agent.log.old");
                        let _ = std::fs::remove_file(&backup);
                        let _ = std::fs::rename(&log_path, &backup);
                    }
                }
                if let Ok(file) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(log_path)
                {
                    let _ = tracing_subscriber::fmt()
                        .with_env_filter(filter)
                        .with_ansi(false)
                        .with_target(false)
                        .with_writer(std::sync::Mutex::new(file))
                        .compact()
                        .try_init();
                    return;
                }
            }
        }
    }
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .compact()
        .try_init();
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    init_logging(cli.headless);

    #[cfg(windows)]
    let _instance_guard = match SingleInstanceGuard::acquire() {
        Some(g) => g,
        None => {
            warn!("Another Stream.Bond instance is already running; exiting duplicate launch cleanly.");
            return Ok(());
        }
    };

    let config_path = resolve_config_path(cli.config);
    let initial_cfg = AgentConfig::load_or_default(&config_path)?;
    let state = Arc::new(RuntimeState::new(config_path.clone(), initial_cfg));

    let (cmd_tx, cmd_rx) = mpsc::channel::<ControlCommand>(256);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("stream-bond-rt")
        .build()?;

    let bg_state = Arc::clone(&state);
    let bg_cmd_tx = cmd_tx.clone();
    let bg_shutdown = shutdown_rx.clone();

    rt.spawn(async move {
        if let Err(err) = config_watcher::spawn_config_watcher(
            Arc::clone(&bg_state),
            bg_cmd_tx,
            bg_shutdown.clone(),
        ) {
            warn!("config file watcher disabled: {err:#}");
        }
        // Crash-isolated dataplane task: logs any unexpected panic without killing the host or UI.
        let handle = tokio::spawn(dataplane::run_dataplane(bg_state, cmd_rx, bg_shutdown));
        if let Err(join_err) = handle.await {
            error!("dataplane exited abnormally: {join_err}");
        }
    });

    if cli.headless {
        info!(config = %config_path.display(), "running stream-bond-agent in headless mode");
        rt.block_on(async {
            let _ = tokio::signal::ctrl_c().await;
        });
        let _ = shutdown_tx.send(true);
        return Ok(());
    }

    let ui = MainWindow::new()?;
    let models = Rc::new(RefCell::new(PersistentUiModels::attach(&ui)));
    wire_ui_callbacks(&ui, cmd_tx, Rc::clone(&models));

    let ui_weak = ui.as_weak();
    let mut snap_rx = state.subscribe_snapshots();
    let mut bridge_shutdown = shutdown_rx.clone();

    let first_snap = snap_rx.borrow_and_update().clone();
    if !first_snap.relay_endpoint.is_empty() {
        apply_snapshot_to_ui(&ui, &first_snap, &mut models.borrow_mut());
    }

    // Store models in thread_local on the UI thread for zero-recreation in-place row updates.
    thread_local! {
        static UI_MODELS: RefCell<Option<Rc<RefCell<PersistentUiModels>>>> = const { RefCell::new(None) };
    }
    UI_MODELS.with(|slot| *slot.borrow_mut() = Some(Rc::clone(&models)));

    rt.spawn(async move {
        loop {
            tokio::select! {
                _ = bridge_shutdown.changed() => {
                    if *bridge_shutdown.borrow() {
                        break;
                    }
                }
                res = snap_rx.changed() => {
                    if res.is_err() {
                        break;
                    }
                    let snap = snap_rx.borrow_and_update().clone();
                    let weak = ui_weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(window) = weak.upgrade() {
                            UI_MODELS.with(|slot| {
                                if let Some(ref m) = *slot.borrow() {
                                    apply_snapshot_to_ui(&window, &snap, &mut m.borrow_mut());
                                }
                            });
                        }
                    });
                }
            }
        }
    });

    ui.run()?;

    info!("UI closed — gracefully stopping dataplane");
    let _ = shutdown_tx.send(true);
    rt.shutdown_timeout(std::time::Duration::from_secs(2));
    Ok(())
}

fn set_pending_ui_action(ui_weak: &slint::Weak<MainWindow>, id: &str, message: &str) {
    if let Some(window) = ui_weak.upgrade() {
        let data = window.global::<AppData>();
        data.set_action_id(id.into());
        data.set_action_status("in-progress".into());
        data.set_action_message(message.into());
        data.set_action_busy(true);
    }
}

fn wire_ui_callbacks(
    ui: &MainWindow,
    cmd_tx: mpsc::Sender<ControlCommand>,
    models: Rc<RefCell<PersistentUiModels>>,
) {
    let logic = ui.global::<Logic>();
    let ui_weak = ui.as_weak();

    {
        let tx = cmd_tx.clone();
        logic.on_toggle_app_tunnel(move |exe, tunneled| {
            let _ = tx.try_send(ControlCommand::ToggleAppTunnel {
                exe_name: exe.to_string(),
                tunneled,
            });
        });
    }
    {
        let tx = cmd_tx.clone();
        logic.on_add_app_rule(move |display_name, exe_name| {
            let _ = tx.try_send(ControlCommand::AddAppRule {
                display_name: display_name.to_string(),
                exe_name: exe_name.to_string(),
                category: "Custom Application".into(),
                tunneled: true,
            });
        });
    }
    {
        let tx = cmd_tx.clone();
        logic.on_remove_app_rule(move |exe_name| {
            let _ = tx.try_send(ControlCommand::RemoveAppRule {
                exe_name: exe_name.to_string(),
            });
        });
    }
    {
        let tx = cmd_tx.clone();
        logic.on_add_wan_link(move |name, iface, local_ip| {
            let _ = tx.try_send(ControlCommand::AddWanLink {
                name: name.to_string(),
                interface_name: iface.to_string(),
                local_ip: local_ip.to_string(),
            });
        });
    }
    {
        let tx = cmd_tx.clone();
        logic.on_remove_wan_link(move |wan_id| {
            let _ = tx.try_send(ControlCommand::RemoveWanLink {
                wan_id: wan_id.to_string(),
            });
        });
    }
    {
        let tx = cmd_tx.clone();
        logic.on_reorder_wan(move |wan_id, move_up| {
            let _ = tx.try_send(ControlCommand::ReorderWan {
                wan_id: wan_id.to_string(),
                move_up,
            });
        });
    }
    {
        let tx = cmd_tx.clone();
        logic.on_toggle_wan_enabled(move |wan_id, enabled| {
            let _ = tx.try_send(ControlCommand::ToggleWanEnabled {
                wan_id: wan_id.to_string(),
                enabled,
            });
        });
    }
    {
        let tx = cmd_tx.clone();
        logic.on_set_primary_wan(move |wan_id| {
            let _ = tx.try_send(ControlCommand::SetPrimaryWan {
                wan_id: wan_id.to_string(),
            });
        });
    }
    {
        let tx = cmd_tx.clone();
        logic.on_set_secondary_wan(move |wan_id| {
            let _ = tx.try_send(ControlCommand::SetSecondaryWan {
                wan_id: wan_id.to_string(),
            });
        });
    }
    {
        let tx = cmd_tx.clone();
        logic.on_set_steering_mode(move |mode_str| {
            let mode = match mode_str.as_str() {
                "failover" => SteeringMode::FailoverOnly,
                "burst" => SteeringMode::SelectiveBurstRedundancy,
                _ => SteeringMode::PrimarySecondarySplit,
            };
            let _ = tx.try_send(ControlCommand::SetSteeringMode { mode });
        });
    }
    {
        let tx = cmd_tx.clone();
        let weak = ui_weak.clone();
        logic.on_update_relay_endpoint(move |endpoint| {
            set_pending_ui_action(&weak, "apply-endpoint", "Updating cloud relay endpoint...");
            let _ = tx.try_send(ControlCommand::UpdateRelayEndpoint {
                endpoint: endpoint.to_string(),
            });
        });
    }
    {
        let tx = cmd_tx.clone();
        let weak = ui_weak.clone();
        logic.on_update_relay_auth_token(move |token| {
            set_pending_ui_action(&weak, "set-token", "Updating pre-shared auth token...");
            let _ = tx.try_send(ControlCommand::UpdateRelayAuthToken {
                auth_token: token.to_string(),
            });
        });
    }
    {
        let tx = cmd_tx.clone();
        logic.on_set_transparent_capture(move |enabled| {
            let _ = tx.try_send(ControlCommand::SetTransparentCapture { enabled });
        });
    }
    {
        let tx = cmd_tx.clone();
        let weak = ui_weak.clone();
        logic.on_update_policy_thresholds(move |loss, rtt, missed, recovery, tier2| {
            set_pending_ui_action(&weak, "apply-policy", "Applying failover policy thresholds...");
            let loss_failover_pct = loss.trim().parse::<f64>().unwrap_or(4.0);
            let rtt_failover_ms = rtt.trim().parse::<f64>().unwrap_or(180.0);
            let missed_probes_down = missed.trim().parse::<u32>().unwrap_or(3);
            let recovery_stability_secs = recovery.trim().parse::<u64>().unwrap_or(8);
            let tier2_max_kbps = tier2.trim().parse::<u64>().unwrap_or(25_000);
            let _ = tx.try_send(ControlCommand::UpdatePolicyThresholds {
                loss_failover_pct,
                rtt_failover_ms,
                missed_probes_down,
                recovery_stability_secs,
                tier2_max_kbps,
            });
        });
    }
    {
        let tx = cmd_tx.clone();
        let weak = ui_weak.clone();
        logic.on_relay_fetch_status(move || {
            set_pending_ui_action(&weak, "sync-relay", "Syncing live status from cloud relay...");
            let _ = tx.try_send(ControlCommand::RelayFetchStatus);
        });
    }
    {
        let tx = cmd_tx.clone();
        let weak = ui_weak.clone();
        logic.on_relay_upsert_target(move |id_str, name, protocol, remote_addr| {
            set_pending_ui_action(&weak, "push-target", "Pushing outbound target to cloud relay...");
            let stream_id = id_str.trim().parse::<u32>().unwrap_or(1);
            let _ = tx.try_send(ControlCommand::RelayUpsertTarget {
                stream_id,
                name: name.to_string(),
                protocol: protocol.to_string(),
                remote_addr: remote_addr.to_string(),
            });
        });
    }
    {
        let tx = cmd_tx.clone();
        let weak = ui_weak.clone();
        logic.on_relay_remove_target(move |stream_id| {
            if stream_id >= 0 {
                set_pending_ui_action(&weak, "remove-target", "Removing target on cloud relay...");
                let _ = tx.try_send(ControlCommand::RelayRemoveTarget {
                    stream_id: stream_id as u32,
                });
            }
        });
    }
    {
        let tx = cmd_tx.clone();
        let weak = ui_weak.clone();
        logic.on_relay_update_reorder(move |win_s, jit_s| {
            set_pending_ui_action(&weak, "update-reorder", "Updating relay reorder buffer...");
            let max_window = win_s.trim().parse::<usize>().unwrap_or(2048);
            let max_jitter_delay_ms = jit_s.trim().parse::<u64>().unwrap_or(60);
            let _ = tx.try_send(ControlCommand::RelayUpdateReorder {
                max_window,
                max_jitter_delay_ms,
            });
        });
    }
    {
        let tx = cmd_tx.clone();
        let weak = ui_weak.clone();
        logic.on_refresh_interfaces(move || {
            set_pending_ui_action(&weak, "refresh-nics", "Scanning host network adapters...");
            let _ = tx.try_send(ControlCommand::RefreshInterfaces);
        });
    }
    {
        let tx = cmd_tx.clone();
        let weak = ui_weak.clone();
        let m = Rc::clone(&models);
        logic.on_refresh_processes(move || {
            set_pending_ui_action(&weak, "refresh-procs", "Refreshing running processes...");
            m.borrow_mut().icon_cache.clear_misses();
            let _ = tx.try_send(ControlCommand::RefreshProcesses);
        });
    }
    {
        let tx = cmd_tx.clone();
        let weak = ui_weak.clone();
        let m = Rc::clone(&models);
        logic.on_scan_installed_apps(move || {
            set_pending_ui_action(&weak, "scan-apps", "Scanning workstation for broadcast apps...");
            m.borrow_mut().icon_cache.clear_misses();
            let _ = tx.try_send(ControlCommand::ScanInstalledApps);
        });
    }
    {
        let tx = cmd_tx.clone();
        let weak = ui_weak.clone();
        logic.on_clear_events(move || {
            set_pending_ui_action(&weak, "clear-events", "Clearing event log...");
            let _ = tx.try_send(ControlCommand::ClearEvents);
        });
    }
    {
        let tx = cmd_tx;
        let weak = ui_weak;
        logic.on_dismiss_action_feedback(move || {
            if let Some(window) = weak.upgrade() {
                let data = window.global::<AppData>();
                data.set_action_id("".into());
                data.set_action_status("idle".into());
                data.set_action_message("".into());
                data.set_action_busy(false);
            }
            let _ = tx.try_send(ControlCommand::DismissActionFeedback);
        });
    }
}

fn apply_snapshot_to_ui(ui: &MainWindow, snap: &LiveSnapshot, models: &mut PersistentUiModels) {
    let data = ui.global::<AppData>();

    data.set_relay_endpoint(snap.relay_endpoint.clone().into());
    data.set_relay_auth_configured(snap.relay_auth_configured);
    data.set_relay_connected(snap.relay_connected);
    if !snap.relay_state.is_empty() {
        data.set_relay_state(snap.relay_state.clone().into());
    }
    data.set_action_id(snap.action_feedback.id.clone().into());
    if !snap.action_feedback.status.is_empty() {
        data.set_action_status(snap.action_feedback.status.clone().into());
    }
    data.set_action_message(snap.action_feedback.message.clone().into());
    data.set_action_busy(snap.action_feedback.busy);
    data.set_busy_sweep(snap.busy_sweep);
    if !snap.system_status_label.is_empty() {
        data.set_system_status_label(snap.system_status_label.clone().into());
        data.set_system_status_tone(snap.system_status_tone.clone().into());
    }
    data.set_steering_mode(
        match snap.steering_mode {
            SteeringMode::PrimarySecondarySplit => "split",
            SteeringMode::FailoverOnly => "failover",
            SteeringMode::SelectiveBurstRedundancy => "burst",
        }
        .into(),
    );
    data.set_in_failover(snap.in_failover);
    data.set_active_tier1_label(snap.active_tier1_label.clone().into());
    data.set_active_tier2_label(snap.active_tier2_label.clone().into());
    data.set_recovery_note(
        snap.recovery_countdown_secs
            .map(|s| format!("Primary '{}' stabilizing ({s}s)", snap.primary_wan_label))
            .unwrap_or_default()
            .into(),
    );
    data.set_total_bitrate_text(format_bitrate(snap.total_outbound_kbps).into());
    data.set_total_inbound_text(format_bitrate(snap.total_inbound_kbps).into());
    data.set_config_revision(snap.config_revision as i32);
    data.set_dante_excluded_nics(snap.dante_excluded_interfaces as i32);
    data.set_dante_excluded_procs(snap.dante_excluded_processes as i32);
    data.set_dante_bypassed_frames(snap.dante_bypassed_frames as i32);
    data.set_dante_processes_text(snap.dante_processes_list.join(", ").into());
    data.set_dante_ports_text(
        snap.dante_ports_list
            .iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join(", ")
            .into(),
    );
    data.set_local_cidrs_text(snap.local_lan_cidrs_list.join(", ").into());

    data.set_policy_loss_failover(format!("{:.1}", snap.policy_loss_failover_pct).into());
    data.set_policy_rtt_failover(format!("{:.0}", snap.policy_rtt_failover_ms).into());
    data.set_policy_missed_down(snap.policy_missed_probes_down.to_string().into());
    data.set_policy_recovery_secs(snap.policy_recovery_stability_secs.to_string().into());
    data.set_policy_tier2_kbps(snap.policy_tier2_max_kbps.to_string().into());

    // Remote Linux Relay Live State
    data.set_remote_relay_synced(snap.remote_relay.synced);
    data.set_remote_relay_uptime(format_uptime(snap.remote_relay.uptime_secs).into());
    data.set_remote_relay_rev(snap.remote_relay.config_revision as i32);
    data.set_remote_relay_jitter_ms(snap.remote_relay.max_jitter_delay_ms.to_string().into());
    data.set_remote_relay_window(snap.remote_relay.max_window.to_string().into());
    data.set_remote_relay_status_msg(snap.remote_relay.last_message.clone().into());

    // Fail-Open Capture Engine Live State
    data.set_capture_mode_label(snap.capture.mode_label.clone().into());
    data.set_capture_proxy_addr(snap.capture.proxy_addr.clone().into());
    data.set_capture_transparent_enabled(snap.capture.transparent_enabled);
    data.set_capture_transparent_active(snap.capture.transparent_active);
    data.set_capture_windivert_detected(snap.capture.windivert_detected);
    data.set_capture_steered_packets(snap.capture.steered_packets as i32);
    data.set_capture_bypassed_packets(snap.capture.bypassed_packets as i32);
    data.set_capture_status_note(snap.capture.status_note.clone().into());

    let wan_items: Vec<WanItem> = snap
        .wans
        .iter()
        .map(|w| {
            let (status_label, status_tone) = match (w.role, w.health) {
                (WanRole::Disabled, _) => ("Disabled", "muted"),
                (WanRole::Down, _) | (_, LinkHealthState::Down) => ("Down", "alert"),
                (WanRole::PrimaryActive, _) => ("Primary Active", "ok"),
                (WanRole::FailoverActive, _) => ("Failover Active", "warn"),
                (WanRole::PrimaryRecovering, _) => ("Recovering", "warn"),
                (WanRole::Degraded, _) | (_, LinkHealthState::Degraded) => ("Degraded", "warn"),
                (WanRole::StandbySecondary, _) => ("Standby · Tier 2", "cyan"),
            };
            WanItem {
                id: w.id.clone().into(),
                name: w.name.clone().into(),
                interface_name: w.interface_name.clone().into(),
                local_ip: w.effective_bind_ip.clone().into(),
                enabled: w.enabled,
                is_primary: w.is_configured_primary,
                is_secondary: w.is_configured_secondary,
                status_label: status_label.into(),
                status_tone: status_tone.into(),
                rtt_text: if w.rtt_ms > 0.0 {
                    format!("{:.1} ms", w.rtt_ms).into()
                } else {
                    "—".into()
                },
                jitter_text: if w.rtt_ms > 0.0 {
                    format!("{:.1} ms", w.jitter_ms).into()
                } else {
                    "—".into()
                },
                loss_text: format!("{:.1}%", w.loss_pct).into(),
                bitrate_text: format_bitrate(w.outbound_kbps).into(),
                quality_score: w.quality_score as f32,
            }
        })
        .collect();
    sync_vec_model(&models.wans, wan_items);

    let ingest_items: Vec<IngestItem> = snap
        .ingests
        .iter()
        .map(|ing| IngestItem {
            stream_id: ing.stream_id as i32,
            name: ing.name.clone().into(),
            protocol: ing.protocol.clone().into(),
            listen_addr: ing.listen_addr.clone().into(),
            app_exe: ing.app_exe.clone().into(),
            is_tier1: ing.is_tier1,
            active_wan: ing.active_wan.clone().into(),
            tx_packets: ing.tx_packets as i32,
            rx_packets: ing.rx_packets as i32,
        })
        .collect();
    sync_vec_model(&models.ingests, ingest_items);

    let remote_target_items: Vec<RelayTargetItem> = snap
        .remote_relay
        .targets
        .iter()
        .map(|t| {
            let st = snap
                .remote_relay
                .streams
                .iter()
                .find(|s| s.stream_id == t.stream_id);
            RelayTargetItem {
                stream_id: t.stream_id as i32,
                name: t.name.clone().into(),
                protocol: t.protocol.to_ascii_uppercase().into(),
                remote_addr: t.remote_addr.clone().into(),
                emitted_packets: st.map(|s| s.packets_emitted as i32).unwrap_or(0),
                path_switches: st.map(|s| s.path_switches as i32).unwrap_or(0),
                out_kb: st.map(|s| (s.bytes_forwarded_out / 1024) as i32).unwrap_or(0),
                in_kb: st.map(|s| (s.bytes_returned_in / 1024) as i32).unwrap_or(0),
            }
        })
        .collect();
    sync_vec_model(&models.remote_targets, remote_target_items);

    let nic_items: Vec<NicCandidate> = snap
        .detected_nics
        .iter()
        .take(10)
        .map(|n| NicCandidate {
            name: n.name.clone().into(),
            ipv4: n.ipv4.clone().into(),
            is_dante_excluded: n.is_dante_excluded,
            exclusion_reason: n.exclusion_reason.clone().into(),
        })
        .collect();
    sync_vec_model(&models.detected_nics, nic_items);

    let app_items: Vec<AppItem> = snap
        .apps
        .iter()
        .map(|a| {
            let native_icon = models.icon_cache.get_or_extract(&a.exe_path);
            let has_native_icon = native_icon.is_some();
            AppItem {
                display_name: a.display_name.clone().into(),
                exe_name: a.exe_name.clone().into(),
                exe_path: a.exe_path.clone().into(),
                category: a.category.clone().into(),
                icon_kind: "custom".into(),
                native_icon: native_icon.unwrap_or_default(),
                has_native_icon,
                tunneled: a.tunneled,
                running: a.running,
                pid_count: a.pid_count as i32,
                is_preset: a.is_preset,
            }
        })
        .collect();
    sync_vec_model(&models.apps, app_items);

    let candidates: Vec<SharedString> = snap
        .running_candidates
        .iter()
        .take(6)
        .map(|s| s.clone().into())
        .collect();
    sync_vec_model(&models.running_candidates, candidates);

    let ev_items: Vec<EventItem> = snap
        .events
        .iter()
        .take(40)
        .map(|e| EventItem {
            timestamp: e.timestamp.clone().into(),
            severity: e.severity.clone().into(),
            message: e.message.clone().into(),
        })
        .collect();
    sync_vec_model(&models.events, ev_items);
}

fn format_bitrate(kbps: f64) -> String {
    if kbps >= 1000.0 {
        format!("{:.1} Mbps", kbps / 1000.0)
    } else {
        format!("{:.0} kbps", kbps)
    }
}

fn format_uptime(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{}m {}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}
