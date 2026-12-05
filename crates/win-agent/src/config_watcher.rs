use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

use crate::state::{AgentConfig, ControlCommand, RuntimeState};

/// Watches `win-agent.toml` for external edits and pushes validated configuration
/// updates into the live command bus without restarting the agent or dropping streams.
pub fn spawn_config_watcher(
    state: Arc<RuntimeState>,
    cmd_tx: mpsc::Sender<ControlCommand>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let target_path: PathBuf = state.config_path().to_path_buf();
    let watch_dir = target_path
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let target_name = target_path
        .file_name()
        .map(|s| s.to_os_string());

    let (fs_tx, mut fs_rx) = mpsc::channel::<()>(16);

    let mut watcher: RecommendedWatcher =
        notify::recommended_watcher(move |res: notify::Result<Event>| {
            if let Ok(event) = res {
                let interesting = matches!(
                    event.kind,
                    EventKind::Modify(_) | EventKind::Create(_)
                );
                if !interesting {
                    return;
                }
                let matches_target = target_name.as_ref().is_none_or(|name| {
                    event
                        .paths
                        .iter()
                        .any(|p| p.file_name().is_some_and(|n| n == name))
                });
                if matches_target {
                    let _ = fs_tx.try_send(());
                }
            }
        })?;

    if watch_dir.exists() {
        watcher.watch(&watch_dir, RecursiveMode::NonRecursive)?;
    }

    tokio::spawn(async move {
        // Keep watcher alive inside this task until shutdown.
        let _watcher_guard = watcher;

        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                maybe_ev = fs_rx.recv() => {
                    if maybe_ev.is_none() {
                        break;
                    }
                    // Debounce rapid editor write-and-rename cycles.
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    while fs_rx.try_recv().is_ok() {}

                    if state.is_recent_self_write() {
                        continue;
                    }

                    match AgentConfig::load_or_default(&target_path) {
                        Ok(cfg) => {
                            info!(path = %target_path.display(), "hot-reloaded win-agent.toml from disk");
                            let _ = cmd_tx.send(ControlCommand::ApplyConfigFromDisk(cfg)).await;
                        }
                        Err(err) => {
                            warn!(path = %target_path.display(), "ignoring invalid config edit: {err:#}");
                        }
                    }
                }
            }
        }
    });

    Ok(())
}
