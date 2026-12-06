mod config_watcher;
mod dataplane;
mod iface;
mod process;
mod state;

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use clap::Parser;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use steering::{LinkHealthState, SteeringMode, WanRole};
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use crate::state::{AgentConfig, ControlCommand, LiveSnapshot, RuntimeState};

slint::include_modules!();

#[derive(Debug, Parser)]
#[command(
    name = "stream-bond-agent",
    about = "Zero-restart Dual-ISP broadcast stream steering agent & Slint UI for Windows"
)]
struct Cli {
    /// Path to hot-reloadable win-agent.toml configuration file
    #[arg(short, long, default_value = "config/win-agent.toml")]
    config: PathBuf,

    /// Run headless without opening the Slint desktop UI
    #[arg(long)]
    headless: bool,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .compact()
        .init();

    let cli = Cli::parse();
    let initial_cfg = AgentConfig::load_or_default(&cli.config)?;
    let state = Arc::new(RuntimeState::new(cli.config.clone(), initial_cfg));

    let (cmd_tx, cmd_rx) = mpsc::channel::<ControlCommand>(256);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Background Tokio runtime powers the zero-restart dataplane, UDP probing,
    // local stream ingests, and win-agent.toml file watcher.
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
        dataplane::run_dataplane(bg_state, cmd_rx, bg_shutdown).await;
    });

    if cli.headless {
        info!(config = %cli.config.display(), "running stream-bond-agent in headless mode");
        rt.block_on(async {
            let _ = tokio::signal::ctrl_c().await;
        });
        let _ = shutdown_tx.send(true);
        return Ok(());
    }

    // Launch native Slint desktop control console on the main UI thread.
    let ui = MainWindow::new()?;
    wire_ui_callbacks(&ui, cmd_tx);

    // Bridge live watch snapshots from the Tokio dataplane into Slint's event loop.
    let ui_weak = ui.as_weak();
    let mut snap_rx = state.subscribe_snapshots();
    let mut bridge_shutdown = shutdown_rx.clone();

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
                            apply_snapshot_to_ui(&window, &snap);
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

fn wire_ui_callbacks(ui: &MainWindow, cmd_tx: mpsc::Sender<ControlCommand>) {
    let logic = ui.global::<Logic>();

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
        logic.on_update_relay_endpoint(move |endpoint| {
            let _ = tx.try_send(ControlCommand::UpdateRelayEndpoint {
                endpoint: endpoint.to_string(),
            });
        });
    }
    {
        let tx = cmd_tx.clone();
        logic.on_refresh_interfaces(move || {
            let _ = tx.try_send(ControlCommand::RefreshInterfaces);
        });
    }
    {
        let tx = cmd_tx.clone();
        logic.on_refresh_processes(move || {
            let _ = tx.try_send(ControlCommand::RefreshProcesses);
        });
    }
    {
        let tx = cmd_tx;
        logic.on_clear_events(move || {
            let _ = tx.try_send(ControlCommand::ClearEvents);
        });
    }
}

fn apply_snapshot_to_ui(ui: &MainWindow, snap: &LiveSnapshot) {
    let data = ui.global::<AppData>();

    data.set_relay_endpoint(snap.relay_endpoint.clone().into());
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
    data.set_config_revision(snap.config_revision as i32);
    data.set_dante_excluded_nics(snap.dante_excluded_interfaces as i32);
    data.set_dante_excluded_procs(snap.dante_excluded_processes as i32);

    let wan_items: Vec<WanItem> = snap
        .wans
        .iter()
        .map(|w| {
            let (status_label, status_tone) = match (w.role, w.health) {
                (WanRole::Disabled, _) => ("DISABLED", "muted"),
                (WanRole::Down, _) | (_, LinkHealthState::Down) => ("DOWN", "alert"),
                (WanRole::PrimaryActive, _) => ("PRIMARY ACTIVE", "ok"),
                (WanRole::FailoverActive, _) => ("FAILOVER ACTIVE", "warn"),
                (WanRole::PrimaryRecovering, _) => ("RECOVERING", "warn"),
                (WanRole::Degraded, _) | (_, LinkHealthState::Degraded) => ("DEGRADED", "warn"),
                (WanRole::StandbySecondary, _) => ("STANDBY · TIER 2", "cyan"),
            };
            WanItem {
                id: w.id.clone().into(),
                name: w.name.clone().into(),
                interface_name: w.interface_name.clone().into(),
                local_ip: w.local_ip.clone().into(),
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
    data.set_wans(ModelRc::from(Rc::new(VecModel::from(wan_items))));

    let nic_items: Vec<NicCandidate> = snap
        .detected_nics
        .iter()
        .take(8)
        .map(|n| NicCandidate {
            name: n.name.clone().into(),
            ipv4: n.ipv4.clone().into(),
            is_dante_excluded: n.is_dante_excluded,
            exclusion_reason: n.exclusion_reason.clone().into(),
        })
        .collect();
    data.set_detected_nics(ModelRc::from(Rc::new(VecModel::from(nic_items))));

    let app_items: Vec<AppItem> = snap
        .apps
        .iter()
        .map(|a| {
            let lower = a.exe_name.to_ascii_lowercase();
            let icon_kind = if lower.contains("vmix") {
                "vmix"
            } else if lower.contains("obs") {
                "obs"
            } else if lower.contains("mixlr") {
                "mixlr"
            } else if lower.contains("sam") {
                "sam"
            } else {
                "custom"
            };
            AppItem {
                display_name: a.display_name.clone().into(),
                exe_name: a.exe_name.clone().into(),
                category: a.category.clone().into(),
                icon_kind: icon_kind.into(),
                tunneled: a.tunneled,
                running: a.running,
                pid_count: a.pid_count as i32,
                is_preset: a.is_preset,
            }
        })
        .collect();
    data.set_apps(ModelRc::from(Rc::new(VecModel::from(app_items))));

    let candidates: Vec<SharedString> = snap
        .running_candidates
        .iter()
        .take(6)
        .map(|s| s.clone().into())
        .collect();
    data.set_running_candidates(ModelRc::from(Rc::new(VecModel::from(candidates))));

    let ev_items: Vec<EventItem> = snap
        .events
        .iter()
        .take(8)
        .map(|e| EventItem {
            timestamp: e.timestamp.clone().into(),
            severity: e.severity.clone().into(),
            message: e.message.clone().into(),
        })
        .collect();
    data.set_events(ModelRc::from(Rc::new(VecModel::from(ev_items))));
}

fn format_bitrate(kbps: f64) -> String {
    if kbps >= 1000.0 {
        format!("{:.1} Mbps", kbps / 1000.0)
    } else {
        format!("{:.0} kbps", kbps)
    }
}
