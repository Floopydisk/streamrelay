#[cfg(windows)]
mod windows_service;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Parser;
use linux_relay::{
    LiveRelayController, RelayConfig, parse_optional_health_addr, print_startup_auth_notice,
    probe_health_endpoint, resolve_config_path, spawn_relay_config_watcher,
    start_relay_with_options,
};
use tokio::sync::watch;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
const DEFAULT_CONFIG_PATH: &str = "config/linux-relay.toml";

#[derive(Debug, Parser)]
#[command(
    name = "stream-bond-relay",
    version,
    about = "Cross-platform multi-path UDP stream bonding relay for Linux and Windows servers"
)]
struct Cli {
    /// Path to the relay TOML configuration file (or set STREAM_BOND_CONFIG)
    #[arg(short, long, default_value = DEFAULT_CONFIG_PATH)]
    config: PathBuf,

    /// Optional override for the UDP ingress bind address (or set STREAM_BOND_BIND_ADDR)
    #[arg(long)]
    bind: Option<String>,

    /// Optional pre-shared auth token override (or "auto" to generate one; or set STREAM_BOND_AUTH_TOKEN)
    #[arg(long)]
    auth_token: Option<String>,

    /// Optional override for the HTTP health check bind address (or set STREAM_BOND_HEALTH_ADDR, or "disabled")
    #[arg(long)]
    health_bind: Option<String>,

    /// Probe the running relay HTTP health endpoint and exit 0 if healthy (used by Docker HEALTHCHECK)
    #[arg(long)]
    healthcheck: bool,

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

    let config_path = resolve_config_path(cli.config, DEFAULT_CONFIG_PATH);

    if cli.healthcheck {
        let probe_addr = cli
            .health_bind
            .as_deref()
            .and_then(parse_optional_health_addr)
            .or_else(|| {
                std::env::var("STREAM_BOND_HEALTH_ADDR")
                    .ok()
                    .as_deref()
                    .and_then(parse_optional_health_addr)
            })
            .or_else(|| {
                RelayConfig::load_with_env_overrides(&config_path, None, None, None)
                    .ok()
                    .and_then(|l| l.config.ingress.health_bind_addr)
            })
            .unwrap_or_else(|| "127.0.0.1:41001".into());
        let body = probe_health_endpoint(&probe_addr)?;
        println!("{body}");
        return Ok(());
    }

    if cli.service {
        #[cfg(windows)]
        {
            return windows_service::run_windows_service(
                config_path,
                cli.bind,
                cli.auth_token,
                cli.health_bind,
            );
        }
        #[cfg(not(windows))]
        {
            anyhow::bail!("--service is only supported on Windows; use systemd on Linux");
        }
    }

    let loaded = RelayConfig::load_with_env_overrides(
        &config_path,
        cli.bind.as_deref(),
        cli.auth_token.as_deref(),
        cli.health_bind.as_deref(),
    )?;
    let config = loaded.config.clone();

    if cli.validate_config {
        info!(
            bind = %config.ingress.bind_addr,
            health_bind = config.ingress.health_bind_addr.as_deref().unwrap_or("disabled"),
            targets = config.targets.len(),
            auth_enabled = !config.ingress.auth_token.is_empty(),
            auth_source = loaded.auth_source,
            config_on_disk = loaded.config_exists_on_disk,
            "relay configuration is valid"
        );
        return Ok(());
    }

    print_startup_auth_notice(&loaded);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to initialize Tokio runtime")?;

    rt.block_on(async move {
        info!(
            bind = %config.ingress.bind_addr,
            targets = config.targets.len(),
            auth_enabled = !config.ingress.auth_token.is_empty(),
            auth_source = loaded.auth_source,
            config_on_disk = loaded.config_exists_on_disk,
            max_window = config.reorder.max_window,
            max_jitter_ms = config.reorder.max_jitter_delay_ms,
            "starting stream-bond cloud relay"
        );

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let running = start_relay_with_options(
            config,
            Some(config_path.clone()),
            loaded.env_auth_override.clone(),
            shutdown_rx.clone(),
        )
        .await?;

        if loaded.config_exists_on_disk {
            if let Err(err) = spawn_relay_config_watcher(
                config_path.clone(),
                Arc::clone(&running.controller),
                shutdown_rx.clone(),
            ) {
                warn!("could not start relay config file watcher ({err:#}); manual reload remains active");
            }
        }

        info!(
            local_addr = %running.local_addr,
            health_addr = running
                .health_addr
                .map(|a| format!("http://{a}/health"))
                .unwrap_or_else(|| "disabled".into()),
            config = %config_path.display(),
            "stream-bond cloud relay active (remote RPC + health endpoint + env/disk reload armed)"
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
