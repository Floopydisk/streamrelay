pub mod aggregator;
pub mod forwarder;
pub mod health;
pub mod receiver;

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use proto::{
    ADMIN_STREAM_ID, PacketFlags, PacketHeader, RelayAdminRequest, RelayAdminResponse,
    RelayTargetSpec, TrafficTier, decode_admin_request, encode_admin_response, encode_packet_auth,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

use crate::aggregator::{AggregatorConfig, ReturnRouteTable, SharedStreamTelemetry, StreamAggregator};
use crate::forwarder::{ForwardProtocol, ForwarderConfig, ForwarderPool, TargetConfig};
pub use crate::health::{HealthSnapshot, probe_health_endpoint};
use crate::receiver::{AdminDatagram, MultiPathReceiver, now_unix_us};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayConfig {
    pub ingress: IngressConfig,
    pub reorder: ReorderSection,
    #[serde(default)]
    pub targets: Vec<TargetConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngressConfig {
    pub bind_addr: String,
    /// Optional HTTP health check bind address (e.g. `0.0.0.0:41001`) serving `/health`, `/healthz`, `/readyz`.
    #[serde(default)]
    pub health_bind_addr: Option<String>,
    /// Optional pre-shared key authenticating tunnel data, probes, and remote Castr admin RPCs.
    #[serde(default)]
    pub auth_token: String,
    #[serde(default = "default_sock_buf")]
    pub socket_recv_buffer_bytes: usize,
    #[serde(default = "default_sock_buf")]
    pub socket_send_buffer_bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReorderSection {
    #[serde(default = "default_max_window")]
    pub max_window: usize,
    #[serde(default = "default_max_jitter_ms")]
    pub max_jitter_delay_ms: u64,
    #[serde(default = "default_metrics_interval")]
    pub metrics_interval_secs: u64,
}

fn default_sock_buf() -> usize {
    8 * 1024 * 1024
}
fn default_max_window() -> usize {
    2048
}
fn default_max_jitter_ms() -> u64 {
    60
}
fn default_metrics_interval() -> u64 {
    10
}

impl Default for IngressConfig {
    fn default() -> Self {
        Self {
            bind_addr: "0.0.0.0:41000".into(),
            health_bind_addr: None,
            auth_token: String::new(),
            socket_recv_buffer_bytes: default_sock_buf(),
            socket_send_buffer_bytes: default_sock_buf(),
        }
    }
}

impl Default for ReorderSection {
    fn default() -> Self {
        Self {
            max_window: default_max_window(),
            max_jitter_delay_ms: default_max_jitter_ms(),
            metrics_interval_secs: default_metrics_interval(),
        }
    }
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            ingress: IngressConfig::default(),
            reorder: ReorderSection::default(),
            targets: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LoadedRelayConfig {
    pub config: RelayConfig,
    pub config_exists_on_disk: bool,
    pub auth_source: &'static str,
    pub auto_generated_token: Option<String>,
    pub env_auth_override: Option<String>,
}

/// Resolves the relay config path, honoring `STREAM_BOND_CONFIG` when the CLI uses the default path.
pub fn resolve_config_path(cli_path: PathBuf, default_path: &str) -> PathBuf {
    if cli_path == Path::new(default_path) {
        if let Ok(env_path) = std::env::var("STREAM_BOND_CONFIG") {
            let trimmed = env_path.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
    }
    cli_path
}

impl RelayConfig {
    /// Loads relay configuration from `path` (falling back to built-in defaults if the file
    /// does not exist) and applies environment variable and CLI overrides so containers can be
    /// configured without shell or filesystem access.
    ///
    /// Supported environment variables:
    /// - `STREAM_BOND_BIND_ADDR`: UDP ingress bind address (e.g. `0.0.0.0:41000`)
    /// - `STREAM_BOND_HEALTH_ADDR`: HTTP health check bind address (e.g. `0.0.0.0:41001`, or `disabled`)
    /// - `STREAM_BOND_AUTH_TOKEN`: pre-shared auth token, or `auto` to generate one and print it to logs
    /// - `STREAM_BOND_AUTO_TOKEN`: `1` / `true` to auto-generate a token if none is configured
    /// - `STREAM_BOND_MAX_WINDOW`: reorder window size in packets (64..=16384)
    /// - `STREAM_BOND_MAX_JITTER_MS`: max jitter delay in milliseconds (5..=500)
    /// - `STREAM_BOND_TARGETS`: optional semicolon-separated targets, e.g.
    ///   `1=udp://us-east.castr.io:9000|Castr Primary;2=tcp://live.castr.io:1935|Castr Vertical`
    pub fn load_with_env_overrides(
        path: &Path,
        cli_bind: Option<&str>,
        cli_auth_token: Option<&str>,
        cli_health_bind: Option<&str>,
    ) -> Result<LoadedRelayConfig> {
        let (mut config, config_exists_on_disk) = if path.exists() {
            let raw = std::fs::read_to_string(path)
                .with_context(|| format!("failed to read relay config {}", path.display()))?;
            let parsed: RelayConfig = toml::from_str(&raw)
                .with_context(|| format!("failed to parse relay config {}", path.display()))?;
            (parsed, true)
        } else {
            let mut defaults = RelayConfig::default();
            defaults.ingress.health_bind_addr = Some("0.0.0.0:41001".into());
            (defaults, false)
        };

        // Bind address precedence: CLI --bind > STREAM_BOND_BIND_ADDR > config file > default
        if let Ok(env_bind) = std::env::var("STREAM_BOND_BIND_ADDR") {
            let trimmed = env_bind.trim();
            if !trimmed.is_empty() {
                config.ingress.bind_addr = trimmed.to_string();
            }
        }
        if let Some(bind) = cli_bind.map(str::trim).filter(|s| !s.is_empty()) {
            config.ingress.bind_addr = bind.to_string();
        }

        // HTTP health bind precedence: CLI --health-bind > STREAM_BOND_HEALTH_ADDR > config file
        config.ingress.health_bind_addr = config
            .ingress
            .health_bind_addr
            .as_deref()
            .and_then(parse_optional_health_addr);
        if let Ok(env_health) = std::env::var("STREAM_BOND_HEALTH_ADDR") {
            config.ingress.health_bind_addr = parse_optional_health_addr(&env_health);
        }
        if let Some(cli_health) = cli_health_bind {
            config.ingress.health_bind_addr = parse_optional_health_addr(cli_health);
        }

        // Reorder tuning overrides
        if let Ok(win_raw) = std::env::var("STREAM_BOND_MAX_WINDOW") {
            if let Ok(win) = win_raw.trim().parse::<usize>() {
                config.reorder.max_window = win.clamp(64, 16384);
            } else if !win_raw.trim().is_empty() {
                warn!("ignoring invalid STREAM_BOND_MAX_WINDOW='{win_raw}'");
            }
        }
        if let Ok(jit_raw) = std::env::var("STREAM_BOND_MAX_JITTER_MS") {
            if let Ok(jit) = jit_raw.trim().parse::<u64>() {
                config.reorder.max_jitter_delay_ms = jit.clamp(5, 500);
            } else if !jit_raw.trim().is_empty() {
                warn!("ignoring invalid STREAM_BOND_MAX_JITTER_MS='{jit_raw}'");
            }
        }

        // Optional outbound targets via STREAM_BOND_TARGETS
        if let Ok(targets_raw) = std::env::var("STREAM_BOND_TARGETS") {
            let parsed = parse_env_targets(&targets_raw);
            if !parsed.is_empty() {
                config.targets = parsed;
            }
        }

        // Auth token precedence: CLI --auth-token > STREAM_BOND_AUTH_TOKEN > config file
        let mut auth_source: &'static str = if !config.ingress.auth_token.trim().is_empty() {
            "config-file"
        } else {
            "none"
        };
        let mut auto_generated_token: Option<String> = None;
        let mut env_auth_override: Option<String> = None;

        let env_token = std::env::var("STREAM_BOND_AUTH_TOKEN")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let cli_token = cli_auth_token
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let auto_flag = std::env::var("STREAM_BOND_AUTO_TOKEN")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));

        if let Some(tok) = cli_token {
            if tok.eq_ignore_ascii_case("auto") {
                let generated = generate_auth_token();
                config.ingress.auth_token = generated.clone();
                auto_generated_token = Some(generated.clone());
                env_auth_override = Some(generated);
                auth_source = "auto-generated";
            } else {
                config.ingress.auth_token = tok.clone();
                env_auth_override = Some(tok);
                auth_source = "cli";
            }
        } else if let Some(tok) = env_token {
            if tok.eq_ignore_ascii_case("auto") {
                let generated = generate_auth_token();
                config.ingress.auth_token = generated.clone();
                auto_generated_token = Some(generated.clone());
                env_auth_override = Some(generated);
                auth_source = "auto-generated";
            } else {
                config.ingress.auth_token = tok.clone();
                env_auth_override = Some(tok);
                auth_source = "env";
            }
        } else if config.ingress.auth_token.trim().is_empty() && auto_flag {
            let generated = generate_auth_token();
            config.ingress.auth_token = generated.clone();
            auto_generated_token = Some(generated.clone());
            env_auth_override = Some(generated);
            auth_source = "auto-generated";
        } else {
            config.ingress.auth_token = config.ingress.auth_token.trim().to_string();
        }

        Ok(LoadedRelayConfig {
            config,
            config_exists_on_disk,
            auth_source,
            auto_generated_token,
            env_auth_override,
        })
    }
}

/// Logs clear container-friendly guidance for the active pre-shared auth token configuration.
pub fn print_startup_auth_notice(loaded: &LoadedRelayConfig) {
    if let Some(ref token) = loaded.auto_generated_token {
        println!();
        println!("========================================================================");
        println!(" Stream.Bond Relay Pre-Shared Auth Token (auto-generated):");
        println!("   {token}");
        println!(" Paste this into Stream.Bond -> Cloud Relay -> Pre-Shared Auth Token.");
        println!(" To keep a fixed token across restarts, set STREAM_BOND_AUTH_TOKEN.");
        println!("========================================================================");
        println!();
        info!(
            auth_source = loaded.auth_source,
            auth_token = %token,
            "auto-generated pre-shared auth token active"
        );
    } else if loaded.auth_source == "none" {
        warn!(
            "relay running without an auth token; set STREAM_BOND_AUTH_TOKEN=<secret> \
             (or STREAM_BOND_AUTH_TOKEN=auto) in your container environment to secure ingress"
        );
    } else {
        info!(
            auth_source = loaded.auth_source,
            "pre-shared auth token loaded (zero-filesystem env/CLI override supported)"
        );
    }
}

pub fn parse_optional_health_addr(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "disabled" | "none" | "off" | "false" | "0"
        )
    {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn parse_env_targets(raw: &str) -> Vec<TargetConfig> {
    let mut out = Vec::new();
    for entry in raw.split(';') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let Some((id_part, rest)) = entry.split_once('=') else {
            warn!("ignoring malformed STREAM_BOND_TARGETS entry '{entry}' (expected id=proto://host:port|name)");
            continue;
        };
        let Ok(stream_id) = id_part.trim().parse::<u32>() else {
            warn!("ignoring STREAM_BOND_TARGETS entry with invalid stream_id '{id_part}'");
            continue;
        };
        let (addr_part, name_part) = match rest.split_once('|') {
            Some((a, n)) => (a.trim(), n.trim()),
            None => (rest.trim(), ""),
        };
        let (protocol, remote_addr) = if let Some(addr) = addr_part.strip_prefix("tcp://") {
            (ForwardProtocol::Tcp, addr.trim().to_string())
        } else if let Some(addr) = addr_part.strip_prefix("udp://") {
            (ForwardProtocol::Udp, addr.trim().to_string())
        } else {
            (ForwardProtocol::Udp, addr_part.to_string())
        };
        if remote_addr.is_empty() {
            continue;
        }
        let name = if name_part.is_empty() {
            format!("Target #{stream_id}")
        } else {
            name_part.to_string()
        };
        out.push(TargetConfig {
            stream_id,
            name,
            protocol,
            remote_addr,
            reconnect_backoff_ms: 500,
        });
    }
    out.sort_by_key(|t| t.stream_id);
    out
}

fn generate_auth_token() -> String {
    let mut bytes = [0u8; 16];
    let mut filled = false;

    #[cfg(unix)]
    {
        use std::io::Read;
        if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
            if file.read_exact(&mut bytes).is_ok() {
                filled = true;
            }
        }
    }

    if !filled {
        let now_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let pid = std::process::id() as u64;
        for chunk in bytes.chunks_exact_mut(8).enumerate() {
            let (idx, slice) = chunk;
            let state = RandomState::new();
            let mut hasher = state.build_hasher();
            hasher.write_u64(now_nanos.wrapping_add(idx as u64));
            hasher.write_u64(pid);
            slice.copy_from_slice(&hasher.finish().to_le_bytes());
        }
    }

    let mut hex = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

impl From<&TargetConfig> for RelayTargetSpec {
    fn from(t: &TargetConfig) -> Self {
        Self {
            stream_id: t.stream_id,
            name: t.name.clone(),
            protocol: match t.protocol {
                ForwardProtocol::Udp => "udp".into(),
                ForwardProtocol::Tcp => "tcp".into(),
            },
            remote_addr: t.remote_addr.clone(),
            reconnect_backoff_ms: t.reconnect_backoff_ms,
        }
    }
}

impl From<&RelayTargetSpec> for TargetConfig {
    fn from(s: &RelayTargetSpec) -> Self {
        Self {
            stream_id: s.stream_id,
            name: s.name.clone(),
            protocol: if s.protocol.eq_ignore_ascii_case("tcp") {
                ForwardProtocol::Tcp
            } else {
                ForwardProtocol::Udp
            },
            remote_addr: s.remote_addr.clone(),
            reconnect_backoff_ms: s.reconnect_backoff_ms.max(100),
        }
    }
}

/// Live shared state enabling zero-restart hot-reload from SIGHUP, disk watcher, Windows SCM, or authenticated client RPC.
pub struct LiveRelayController {
    config_path: Option<PathBuf>,
    env_auth_override: Option<String>,
    config: RwLock<RelayConfig>,
    revision: AtomicU64,
    last_self_write_ms: AtomicU64,
    started_at: Instant,
    forwarders: Arc<ForwarderPool>,
    reorder_tx: watch::Sender<AggregatorConfig>,
    telemetry: Arc<SharedStreamTelemetry>,
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl LiveRelayController {
    pub fn health_snapshot(&self) -> HealthSnapshot {
        let cfg = self.config.read().unwrap().clone();
        let active_streams = self.telemetry.snapshot_all().len();
        HealthSnapshot {
            uptime_secs: self.started_at.elapsed().as_secs(),
            config_revision: self.revision.load(Ordering::Relaxed),
            bind_addr: cfg.ingress.bind_addr,
            auth_enabled: !cfg.ingress.auth_token.is_empty(),
            target_count: cfg.targets.len(),
            active_streams,
            max_window: cfg.reorder.max_window,
            max_jitter_delay_ms: cfg.reorder.max_jitter_delay_ms,
        }
    }

    pub fn snapshot_status(&self, req_id: u64, ok: bool, message: String) -> RelayAdminResponse {
        let cfg = self.config.read().unwrap().clone();
        let mut streams = self.telemetry.snapshot_all();
        for s in &mut streams {
            let (out_b, in_b) = self.forwarders.stats_for(s.stream_id);
            s.bytes_forwarded_out = out_b;
            s.bytes_returned_in = in_b;
        }
        RelayAdminResponse::Status {
            req_id,
            ok,
            message,
            uptime_secs: self.started_at.elapsed().as_secs(),
            config_revision: self.revision.load(Ordering::Relaxed),
            bind_addr: cfg.ingress.bind_addr,
            max_window: cfg.reorder.max_window,
            max_jitter_delay_ms: cfg.reorder.max_jitter_delay_ms,
            targets: cfg.targets.iter().map(RelayTargetSpec::from).collect(),
            streams,
        }
    }

    pub fn upsert_target(&self, spec: RelayTargetSpec) -> Result<String> {
        if spec.remote_addr.trim().is_empty() {
            anyhow::bail!("remote_addr cannot be empty");
        }
        let target = TargetConfig::from(&spec);
        let msg = format!(
            "Hot-loaded target #{} '{}' ({} -> {}) live",
            target.stream_id, target.name, spec.protocol, target.remote_addr
        );
        {
            let mut cfg = self.config.write().unwrap();
            if let Some(existing) = cfg
                .targets
                .iter_mut()
                .find(|t| t.stream_id == target.stream_id)
            {
                *existing = target.clone();
            } else {
                cfg.targets.push(target.clone());
                cfg.targets.sort_by_key(|t| t.stream_id);
            }
            self.persist_locked(&cfg);
        }
        self.forwarders.upsert_target(target);
        self.revision.fetch_add(1, Ordering::Relaxed);
        info!("{msg}");
        Ok(msg)
    }

    pub fn remove_target(&self, stream_id: u32) -> Result<String> {
        {
            let mut cfg = self.config.write().unwrap();
            cfg.targets.retain(|t| t.stream_id != stream_id);
            self.persist_locked(&cfg);
        }
        self.forwarders.remove_target(stream_id);
        self.revision.fetch_add(1, Ordering::Relaxed);
        let msg = format!("Removed outbound target #{stream_id} live without restarting relay");
        info!("{msg}");
        Ok(msg)
    }

    pub fn update_reorder(&self, max_window: usize, max_jitter_delay_ms: u64) -> Result<String> {
        let clamped_win = max_window.clamp(64, 16384);
        let clamped_jitter = max_jitter_delay_ms.clamp(5, 500);
        let metrics_secs = {
            let mut cfg = self.config.write().unwrap();
            cfg.reorder.max_window = clamped_win;
            cfg.reorder.max_jitter_delay_ms = clamped_jitter;
            self.persist_locked(&cfg);
            cfg.reorder.metrics_interval_secs
        };
        let _ = self.reorder_tx.send(AggregatorConfig {
            max_window: clamped_win,
            max_jitter_delay_ms: clamped_jitter,
            metrics_interval_secs: metrics_secs,
        });
        self.revision.fetch_add(1, Ordering::Relaxed);
        let msg = format!(
            "Updated relay reorder buffer live (window={clamped_win}, jitter={clamped_jitter}ms)"
        );
        info!("{msg}");
        Ok(msg)
    }

    /// Hot-reloads targets & reorder settings from disk (used by file watcher, SIGHUP, and Windows SCM).
    pub fn reload_from_disk(&self) -> Result<()> {
        let Some(path) = self.config_path.as_ref() else {
            return Ok(());
        };
        if !path.exists() {
            return Ok(());
        }
        let raw = std::fs::read_to_string(path)?;
        let disk_cfg: RelayConfig = toml::from_str(&raw)?;
        self.forwarders.reconcile_targets(&disk_cfg.targets);
        let _ = self.reorder_tx.send(AggregatorConfig {
            max_window: disk_cfg.reorder.max_window,
            max_jitter_delay_ms: disk_cfg.reorder.max_jitter_delay_ms,
            metrics_interval_secs: disk_cfg.reorder.metrics_interval_secs,
        });
        {
            let mut cfg = self.config.write().unwrap();
            cfg.targets = disk_cfg.targets;
            cfg.reorder = disk_cfg.reorder;
            if let Some(ref env_token) = self.env_auth_override {
                cfg.ingress.auth_token = env_token.clone();
            }
        }
        self.revision.fetch_add(1, Ordering::Relaxed);
        info!(path = %path.display(), "hot-reloaded relay config live from disk");
        Ok(())
    }

    /// Returns true if the relay itself just persisted the config file via remote RPC,
    /// preventing redundant self-triggered file-watcher reloads.
    pub fn is_recent_self_write(&self) -> bool {
        let last = self.last_self_write_ms.load(Ordering::Relaxed);
        if last == 0 {
            return false;
        }
        now_epoch_ms().saturating_sub(last) < 1_500
    }

    fn persist_locked(&self, cfg: &RelayConfig) {
        let Some(path) = self.config_path.as_ref() else {
            return;
        };
        match toml::to_string_pretty(cfg) {
            Ok(rendered) => {
                self.last_self_write_ms
                    .store(now_epoch_ms(), Ordering::Relaxed);
                if let Err(err) = std::fs::write(path, rendered) {
                    warn!(path = %path.display(), "could not persist live relay config ({err}); running in memory");
                }
            }
            Err(err) => warn!("failed to serialize relay config: {err}"),
        }
    }
}

/// Watches the relay TOML config file on disk (Windows ReadDirectoryChangesW / Linux inotify)
/// and hot-reloads targets and reorder settings live without restarting or dropping active streams.
pub fn spawn_relay_config_watcher(
    config_path: PathBuf,
    controller: Arc<LiveRelayController>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let watch_dir = config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let target_name = config_path.file_name().map(|s| s.to_os_string());

    let (fs_tx, mut fs_rx) = mpsc::channel::<()>(16);

    let mut watcher: RecommendedWatcher =
        notify::recommended_watcher(move |res: notify::Result<Event>| {
            if let Ok(event) = res {
                let interesting =
                    matches!(event.kind, EventKind::Modify(_) | EventKind::Create(_));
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
                    // Debounce rapid editor write/rename cycles (Notepad, VS Code, PowerShell Set-Content).
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    while fs_rx.try_recv().is_ok() {}

                    if controller.is_recent_self_write() {
                        continue;
                    }

                    if let Err(err) = controller.reload_from_disk() {
                        warn!(
                            path = %config_path.display(),
                            "ignoring invalid relay config edit (keeping existing config): {err:#}"
                        );
                    }
                }
            }
        }
    });

    Ok(())
}

/// Handle to a running relay instance (useful for both CLI daemon and end-to-end tests).
pub struct RunningRelay {
    pub local_addr: SocketAddr,
    pub health_addr: Option<SocketAddr>,
    pub controller: Arc<LiveRelayController>,
    pub join_handle: tokio::task::JoinHandle<()>,
}

/// Starts the full bidirectional multi-path cloud relay with live remote admin RPC support.
pub async fn start_relay(
    config: RelayConfig,
    shutdown_rx: watch::Receiver<bool>,
) -> Result<RunningRelay> {
    start_relay_with_config_path(config, None, shutdown_rx).await
}

pub async fn start_relay_with_config_path(
    config: RelayConfig,
    config_path: Option<PathBuf>,
    shutdown_rx: watch::Receiver<bool>,
) -> Result<RunningRelay> {
    start_relay_with_options(config, config_path, None, shutdown_rx).await
}

pub async fn start_relay_with_options(
    config: RelayConfig,
    config_path: Option<PathBuf>,
    env_auth_override: Option<String>,
    shutdown_rx: watch::Receiver<bool>,
) -> Result<RunningRelay> {
    let auth_key: Arc<[u8]> = Arc::from(config.ingress.auth_token.as_bytes());
    let receiver = MultiPathReceiver::bind(
        &config.ingress.bind_addr,
        config.ingress.socket_recv_buffer_bytes,
        config.ingress.socket_send_buffer_bytes,
        Arc::clone(&auth_key),
    )
    .await?;
    let local_addr = receiver.local_addr()?;
    let ingress_socket = receiver.shared_socket();

    let return_routes = Arc::new(ReturnRouteTable::default());
    let receiver = receiver.with_return_routes(Arc::clone(&return_routes));
    let shared_telemetry = Arc::new(SharedStreamTelemetry::default());
    let (ingress_tx, ingress_rx) = mpsc::channel(8192);
    let (admin_tx, mut admin_rx) = mpsc::channel::<AdminDatagram>(128);

    let forwarders = Arc::new(
        ForwarderPool::new(
            ForwarderConfig {
                targets: config.targets.clone(),
            },
            Arc::clone(&ingress_socket),
            Arc::clone(&return_routes),
            Arc::clone(&auth_key),
            shutdown_rx.clone(),
        )
        .await?,
    );

    let initial_agg_cfg = AggregatorConfig {
        max_window: config.reorder.max_window,
        max_jitter_delay_ms: config.reorder.max_jitter_delay_ms,
        metrics_interval_secs: config.reorder.metrics_interval_secs,
    };
    let (reorder_tx, reorder_rx) = watch::channel(initial_agg_cfg);

    let health_bind_addr = config
        .ingress
        .health_bind_addr
        .as_deref()
        .and_then(parse_optional_health_addr);

    let controller = Arc::new(LiveRelayController {
        config_path,
        env_auth_override,
        config: RwLock::new(config),
        revision: AtomicU64::new(1),
        last_self_write_ms: AtomicU64::new(0),
        started_at: Instant::now(),
        forwarders: Arc::clone(&forwarders),
        reorder_tx,
        telemetry: Arc::clone(&shared_telemetry),
    });

    let (health_addr, health_task) = if let Some(ref bind) = health_bind_addr {
        let (addr, task) =
            health::spawn_health_server(bind, Arc::clone(&controller), shutdown_rx.clone()).await?;
        (Some(addr), Some(task))
    } else {
        (None, None)
    };

    let aggregator = StreamAggregator::new(
        initial_agg_cfg,
        reorder_rx,
        forwarders,
        return_routes,
        shared_telemetry,
    );

    let mut rx_shutdown = shutdown_rx.clone();
    let recv_task = tokio::spawn(async move {
        if let Err(err) = receiver.run(ingress_tx, admin_tx, &mut rx_shutdown).await {
            warn!("receiver exited with error: {err:#}");
        }
    });

    let mut agg_shutdown = shutdown_rx.clone();
    let agg_task = tokio::spawn(async move {
        aggregator.run(ingress_rx, &mut agg_shutdown).await;
    });

    // Authenticated Remote Admin RPC loop (handles live Castr target updates from win-agent)
    let admin_ctrl = Arc::clone(&controller);
    let admin_sock = Arc::clone(&ingress_socket);
    let admin_auth = Arc::clone(&auth_key);
    let mut admin_shutdown = shutdown_rx;
    let admin_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = admin_shutdown.changed() => {
                    if *admin_shutdown.borrow() { break; }
                }
                maybe_req = admin_rx.recv() => {
                    let Some(ad) = maybe_req else { break; };
                    let Ok(req) = decode_admin_request(&ad.payload) else {
                        warn!(src = %ad.src_addr, "invalid admin RPC payload");
                        continue;
                    };
                    let resp = match req {
                        RelayAdminRequest::GetStatus { req_id } => {
                            admin_ctrl.snapshot_status(req_id, true, "OK".into())
                        }
                        RelayAdminRequest::UpsertTarget { req_id, target } => {
                            match admin_ctrl.upsert_target(target) {
                                Ok(msg) => admin_ctrl.snapshot_status(req_id, true, msg),
                                Err(err) => admin_ctrl.snapshot_status(req_id, false, format!("{err:#}")),
                            }
                        }
                        RelayAdminRequest::RemoveTarget { req_id, stream_id } => {
                            match admin_ctrl.remove_target(stream_id) {
                                Ok(msg) => admin_ctrl.snapshot_status(req_id, true, msg),
                                Err(err) => admin_ctrl.snapshot_status(req_id, false, format!("{err:#}")),
                            }
                        }
                        RelayAdminRequest::UpdateReorder { req_id, max_window, max_jitter_delay_ms } => {
                            match admin_ctrl.update_reorder(max_window, max_jitter_delay_ms) {
                                Ok(msg) => admin_ctrl.snapshot_status(req_id, true, msg),
                                Err(err) => admin_ctrl.snapshot_status(req_id, false, format!("{err:#}")),
                            }
                        }
                    };
                    if let Ok(payload) = encode_admin_response(&resp) {
                        let hdr = PacketHeader::new(
                            PacketFlags::new(PacketFlags::CONTROL | PacketFlags::RETURN_PATH),
                            TrafficTier::Tier1Broadcast,
                            ADMIN_STREAM_ID,
                            ad.wan_id,
                            0,
                            now_unix_us(),
                            payload.len() as u16,
                        );
                        if let Ok(wire) = encode_packet_auth(&hdr, &payload, &admin_auth) {
                            let _ = admin_sock.send_to(&wire, ad.src_addr).await;
                        }
                    }
                }
            }
        }
    });

    let join_handle = tokio::spawn(async move {
        let _ = recv_task.await;
        let _ = agg_task.await;
        let _ = admin_task.await;
        if let Some(task) = health_task {
            let _ = task.await;
        }
        info!("stream-bond relay tasks stopped cleanly");
    });

    Ok(RunningRelay {
        local_addr,
        health_addr,
        controller,
        join_handle,
    })
}
