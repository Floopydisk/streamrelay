#[cfg(windows)]
mod windows_service;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Parser;
use linux_relay::{
    LiveRelayController, RelayConfig, spawn_relay_config_watcher, start_relay_with_config_path,
};
use tokio::sync::watch;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Parser)]
#[command(
    name = "stream-bond-relay",
    version,
    about = "Cross-platform multi-path UDP stream bonding relay for Linux and Windows servers"
)]
struct Cli {
    /// Path to the relay TOML configuration file
    #[arg(short, long, default_value = "config/linux-relay.toml")]
    config: PathBuf,

    /// Optional override for the UDP ingress bind address (e.g. 0.0.0.0:41000)
    #[arg(long)]
    bind: Option<String>,

    /// Validate configuration and exit
    #[arg(long)]
    validate_config: bool,

    /// Run in the background as a native Windows Service (launched by Windows Service Control Manager)
    #[arg(long)]
    service: bool,

    /// Optional path to a rotating log file (recommended for Windows Service / background daemons)
    #[arg(long)]
    log_file: Option<PathBuf>,
}

fn init_logging(log_file: Option<&Path>) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    if let Some(path) = log_file {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(meta) = std::fs::metadata(path) {
            if meta.len() >= MAX_LOG_BYTES {
                let backup = PathBuf::from(format!("{}.old", path.display()));
                let _ = std::fs::remove_file(&backup);
                let _ = std::fs::rename(path, &backup);
            }
        }
        if let Ok(file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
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

    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .compact()
        .try_init();
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    init_logging(cli.log_file.as_deref());

    if cli.service {
        #[cfg(windows)]
        {
            return windows_service::run_windows_service(cli.config, cli.bind);
        }
        #[cfg(not(windows))]
        {
            anyhow::bail!("--service is only supported on Windows; use systemd on Linux");
        }
    }

    let raw = std::fs::read_to_string(&cli.config)
        .with_context(|| format!("failed to read relay config {}", cli.config.display()))?;
    let mut config: RelayConfig = toml::from_str(&raw)
        .with_context(|| format!("failed to parse relay config {}", cli.config.display()))?;

    if let Some(bind) = cli.bind {
        config.ingress.bind_addr = bind;
    }

    if cli.validate_config {
        info!(
            bind = %config.ingress.bind_addr,
            targets = config.targets.len(),
            auth_enabled = !config.ingress.auth_token.is_empty(),
            "relay configuration is valid"
        );
        return Ok(());
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to initialize Tokio runtime")?;

    rt.block_on(async move {
        info!(
            bind = %config.ingress.bind_addr,
            targets = config.targets.len(),
            auth_enabled = !config.ingress.auth_token.is_empty(),
            max_window = config.reorder.max_window,
            max_jitter_ms = config.reorder.max_jitter_delay_ms,
            "starting stream-bond cloud relay"
        );

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let running = start_relay_with_config_path(
            config,
            Some(cli.config.clone()),
            shutdown_rx.clone(),
        )
        .await?;

        if let Err(err) = spawn_relay_config_watcher(
            cli.config.clone(),
            Arc::clone(&running.controller),
            shutdown_rx.clone(),
        ) {
            warn!("could not start relay config file watcher ({err:#}); manual reload remains active");
        }

        info!(
            local_addr = %running.local_addr,
            config = %cli.config.display(),
            "stream-bond cloud relay active (live disk hot-reload + remote RPC armed)"
        );

        wait_for_signals(Arc::clone(&running.controller)).await;
        info!("shutdown signal received — draining stream-bond relay");
        let _ = shutdown_tx.send(true);
        let _ = running.join_handle.await;
        info!("stream-bond relay stopped cleanly");
        Ok(())
    })
}

async fn wait_for_signals(controller: Arc<LiveRelayController>) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm =
            signal(SignalKind::terminate()).expect("failed to register SIGTERM handler");
        let mut sighup = signal(SignalKind::hangup()).expect("failed to register SIGHUP handler");
        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => break,
                _ = sigterm.recv() => break,
                _ = sighup.recv() => {
                    if let Err(err) = controller.reload_from_disk() {
                        warn!("SIGHUP reload failed (keeping existing config): {err:#}");
                    }
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = controller;
        let _ = tokio::signal::ctrl_c().await;
    }
}
