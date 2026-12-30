use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use arc_swap::ArcSwap;
use chrono::Local;
use proto::{RelayStreamTelemetry, RelayTargetSpec};
use serde::{Deserialize, Serialize};
use steering::{LinkHealthState, PolicyConfig, SteeringMode, WanRole};
use tokio::sync::watch;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    pub relay: RelayConfig,
    #[serde(default)]
    pub capture: CaptureConfig,
    pub steering: SteeringConfig,
    pub exclusions: ExclusionConfig,
    #[serde(default)]
    pub ingests: Vec<IngestConfig>,
    #[serde(default)]
    pub wans: Vec<WanConfig>,
    #[serde(default)]
    pub apps: Vec<AppRuleConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayConfig {
    pub endpoint: String,
    #[serde(default)]
    pub auth_token: String,
    #[serde(default = "default_probe_interval_ms")]
    pub probe_interval_ms: u64,
    #[serde(default = "default_probe_timeout_ms")]
    pub probe_timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureConfig {
    #[serde(default = "default_proxy_addr")]
    pub proxy_listen_addr: String,
    #[serde(default)]
    pub transparent_enabled: bool,
    #[serde(default)]
    pub windivert_dll_path: String,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            proxy_listen_addr: default_proxy_addr(),
            transparent_enabled: false,
            windivert_dll_path: String::new(),
        }
    }
}

fn default_proxy_addr() -> String {
    "127.0.0.1:10808".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SteeringConfig {
    #[serde(default)]
    pub mode: SteeringMode,
    pub primary_wan: Option<String>,
    pub secondary_wan: Option<String>,
    #[serde(default = "default_loss_failover")]
    pub loss_failover_pct: f64,
    #[serde(default = "default_rtt_failover")]
    pub rtt_failover_ms: f64,
    #[serde(default = "default_missed_down")]
    pub missed_probes_down: u32,
    #[serde(default = "default_recovery_secs")]
    pub recovery_stability_secs: u64,
    #[serde(default = "default_burst_loss")]
    pub burst_redundancy_loss_pct: f64,
    #[serde(default = "default_burst_rtt")]
    pub burst_redundancy_rtt_ms: f64,
    #[serde(default = "default_tier2_max_kbps")]
    pub tier2_max_kbps: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExclusionConfig {
    #[serde(default)]
    pub dante_processes: Vec<String>,
    #[serde(default)]
    pub dante_interface_keywords: Vec<String>,
    #[serde(default)]
    pub dante_ports: Vec<u16>,
    #[serde(default)]
    pub local_lan_cidrs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestConfig {
    pub stream_id: u32,
    pub name: String,
    pub protocol: String,
    pub listen_addr: String,
    pub app_exe: String,
    pub tier: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WanConfig {
    pub id: String,
    pub name: String,
    pub interface_name: String,
    pub local_ip: String,
    pub enabled: bool,
    #[serde(default = "default_priority")]
    pub priority: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppRuleConfig {
    pub display_name: String,
    pub exe_name: String,
    pub tunneled: bool,
    #[serde(default)]
    pub category: String,
}

fn default_probe_interval_ms() -> u64 {
    500
}
fn default_probe_timeout_ms() -> u64 {
    1200
}
fn default_loss_failover() -> f64 {
    4.0
}
fn default_rtt_failover() -> f64 {
    180.0
}
fn default_missed_down() -> u32 {
    3
}
fn default_recovery_secs() -> u64 {
    8
}
fn default_burst_loss() -> f64 {
    1.5
}
fn default_burst_rtt() -> f64 {
    95.0
}
fn default_tier2_max_kbps() -> u64 {
    25_000
}
fn default_priority() -> u32 {
    10
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            relay: RelayConfig {
                endpoint: "127.0.0.1:41000".into(),
                auth_token: String::new(),
                probe_interval_ms: 500,
                probe_timeout_ms: 1200,
            },
            capture: CaptureConfig::default(),
            steering: SteeringConfig {
                mode: SteeringMode::PrimarySecondarySplit,
                primary_wan: Some("lifi".into()),
                secondary_wan: Some("platinum-index".into()),
                loss_failover_pct: 4.0,
                rtt_failover_ms: 180.0,
                missed_probes_down: 3,
                recovery_stability_secs: 8,
                burst_redundancy_loss_pct: 1.5,
                burst_redundancy_rtt_ms: 95.0,
                tier2_max_kbps: 25_000,
            },
            exclusions: ExclusionConfig {
                dante_processes: vec![
                    "DanteVirtualSoundcard.exe".into(),
                    "DanteControlMonitor.exe".into(),
                    "DanteController.exe".into(),
                    "ConMon.exe".into(),
                    "AudinateDanteService.exe".into(),
                ],
                dante_interface_keywords: vec![
                    "dante".into(),
                    "audinate".into(),
                    "aes67".into(),
                    "audio-vlan".into(),
                ],
                dante_ports: vec![319, 320, 4440, 4444, 4455, 5353, 8700, 8800, 14336, 14337],
                local_lan_cidrs: vec![
                    "10.0.0.0/8".into(),
                    "172.16.0.0/12".into(),
                    "192.168.0.0/16".into(),
                    "169.254.0.0/16".into(),
                    "127.0.0.0/8".into(),
                ],
            },
            ingests: vec![],
            wans: vec![
                WanConfig {
                    id: "lifi".into(),
                    name: "Lifi".into(),
                    interface_name: "Ethernet".into(),
                    local_ip: "0.0.0.0".into(),
                    enabled: true,
                    priority: 1,
                },
                WanConfig {
                    id: "platinum-index".into(),
                    name: "Platinum Index".into(),
                    interface_name: "Ethernet 2".into(),
                    local_ip: "0.0.0.0".into(),
                    enabled: true,
                    priority: 2,
                },
            ],
            apps: vec![
                AppRuleConfig {
                    display_name: "vMix".into(),
                    exe_name: "vMix64.exe".into(),
                    tunneled: true,
                    category: "Video · Castr (YT/FB/X/TG)".into(),
                },
                AppRuleConfig {
                    display_name: "OBS Studio".into(),
                    exe_name: "obs64.exe".into(),
                    tunneled: true,
                    category: "Video · Castr (IG/TikTok)".into(),
                },
                AppRuleConfig {
                    display_name: "Mixlr".into(),
                    exe_name: "Mixlr.exe".into(),
                    tunneled: true,
                    category: "Audio · Live Radio".into(),
                },
                AppRuleConfig {
                    display_name: "SAM Broadcaster".into(),
                    exe_name: "SAMBC.exe".into(),
                    tunneled: true,
                    category: "Audio · Broadcast Automation".into(),
                },
            ],
        }
    }
}

impl AgentConfig {
    pub fn to_policy_config(&self) -> PolicyConfig {
        PolicyConfig {
            mode: self.steering.mode,
            primary_wan: self.steering.primary_wan.clone(),
            secondary_wan: self.steering.secondary_wan.clone(),
            loss_failover_pct: self.steering.loss_failover_pct,
            rtt_failover_ms: self.steering.rtt_failover_ms,
            missed_probes_down: self.steering.missed_probes_down,
            recovery_stability_secs: self.steering.recovery_stability_secs,
            burst_redundancy_loss_pct: self.steering.burst_redundancy_loss_pct,
            burst_redundancy_rtt_ms: self.steering.burst_redundancy_rtt_ms,
        }
    }

    pub fn load_or_default(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let parsed: Self =
            toml::from_str(&raw).with_context(|| format!("parsing config {}", path.display()))?;
        Ok(parsed)
    }
}

/// Commands dispatched live from the Slint UI or config file watcher (zero-restart).
#[derive(Debug, Clone)]
pub enum ControlCommand {
    ToggleAppTunnel {
        exe_name: String,
        tunneled: bool,
    },
    AddAppRule {
        display_name: String,
        exe_name: String,
        category: String,
        tunneled: bool,
    },
    RemoveAppRule {
        exe_name: String,
    },
    AddWanLink {
        name: String,
        interface_name: String,
        local_ip: String,
    },
    RemoveWanLink {
        wan_id: String,
    },
    ReorderWan {
        wan_id: String,
        move_up: bool,
    },
    ToggleWanEnabled {
        wan_id: String,
        enabled: bool,
    },
    SetPrimaryWan {
        wan_id: String,
    },
    SetSecondaryWan {
        wan_id: String,
    },
    SetSteeringMode {
        mode: SteeringMode,
    },
    UpdateRelayEndpoint {
        endpoint: String,
    },
    UpdateRelayAuthToken {
        auth_token: String,
    },
    SetTransparentCapture {
        enabled: bool,
    },
    UpdatePolicyThresholds {
        loss_failover_pct: f64,
        rtt_failover_ms: f64,
        missed_probes_down: u32,
        recovery_stability_secs: u64,
        tier2_max_kbps: u64,
    },
    /// Live remote control commands forwarded to the running Linux cloud relay (zero-restart Castr hot-load).
    RelayFetchStatus,
    RelayUpsertTarget {
        stream_id: u32,
        name: String,
        protocol: String,
        remote_addr: String,
    },
    RelayRemoveTarget {
        stream_id: u32,
    },
    RelayUpdateReorder {
        max_window: usize,
        max_jitter_delay_ms: u64,
    },
    RefreshInterfaces,
    RefreshProcesses,
    ClearEvents,
    ApplyConfigFromDisk(AgentConfig),
}

#[derive(Debug, Clone)]
pub struct DetectedInterface {
    pub name: String,
    pub description: String,
    pub ipv4: String,
    pub if_index: u32,
    pub link_up: bool,
    pub is_dante_excluded: bool,
    pub exclusion_reason: String,
}

#[derive(Debug, Clone)]
pub struct WanViewModel {
    pub id: String,
    pub name: String,
    pub interface_name: String,
    pub local_ip: String,
    pub effective_bind_ip: String,
    pub if_index: u32,
    pub enabled: bool,
    pub is_configured_primary: bool,
    pub is_configured_secondary: bool,
    pub role: WanRole,
    pub health: LinkHealthState,
    pub rtt_ms: f64,
    pub jitter_ms: f64,
    pub loss_pct: f64,
    pub outbound_kbps: f64,
    pub inbound_kbps: f64,
    pub quality_score: f64,
    pub probes_sent: u64,
    pub probes_acked: u64,
}

#[derive(Debug, Clone)]
pub struct IngestViewModel {
    pub stream_id: u32,
    pub name: String,
    pub protocol: String,
    pub listen_addr: String,
    pub app_exe: String,
    pub is_tier1: bool,
    pub active_wan: String,
    pub tx_packets: u64,
    pub rx_packets: u64,
}

#[derive(Debug, Clone, Default)]
pub struct RemoteRelayViewModel {
    pub synced: bool,
    pub uptime_secs: u64,
    pub config_revision: u64,
    pub bind_addr: String,
    pub max_window: usize,
    pub max_jitter_delay_ms: u64,
    pub last_message: String,
    pub targets: Vec<RelayTargetSpec>,
    pub streams: Vec<RelayStreamTelemetry>,
}

#[derive(Debug, Clone, Default)]
pub struct CaptureViewModel {
    pub mode_label: String,
    pub proxy_addr: String,
    pub transparent_enabled: bool,
    pub transparent_active: bool,
    pub windivert_detected: bool,
    pub steered_packets: u64,
    pub bypassed_packets: u64,
    pub active_proxy_flows: u64,
    pub status_note: String,
}

#[derive(Debug, Clone)]
pub struct AppViewModel {
    pub display_name: String,
    pub exe_name: String,
    pub exe_path: String,
    pub category: String,
    pub tunneled: bool,
    pub running: bool,
    pub pid_count: usize,
    pub is_preset: bool,
}

#[derive(Debug, Clone)]
pub struct EventLogEntry {
    pub timestamp: String,
    pub severity: String,
    pub message: String,
}

impl EventLogEntry {
    pub fn now(severity: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            timestamp: Local::now().format("%H:%M:%S").to_string(),
            severity: severity.into(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LiveSnapshot {
    pub relay_endpoint: String,
    pub relay_auth_configured: bool,
    pub relay_connected: bool,
    pub system_status_label: String,
    pub system_status_tone: String,
    pub steering_mode: SteeringMode,
    pub in_failover: bool,
    pub primary_wan_label: String,
    pub active_tier1_label: String,
    pub active_tier2_label: String,
    pub recovery_countdown_secs: Option<u64>,
    pub dante_excluded_interfaces: usize,
    pub dante_excluded_processes: usize,
    pub dante_processes_list: Vec<String>,
    pub dante_ports_list: Vec<u16>,
    pub local_lan_cidrs_list: Vec<String>,
    pub dante_bypassed_frames: u64,
    pub policy_loss_failover_pct: f64,
    pub policy_rtt_failover_ms: f64,
    pub policy_missed_probes_down: u32,
    pub policy_recovery_stability_secs: u64,
    pub policy_tier2_max_kbps: u64,
    pub config_revision: u64,
    pub total_outbound_kbps: f64,
    pub total_inbound_kbps: f64,
    pub wans: Vec<WanViewModel>,
    pub ingests: Vec<IngestViewModel>,
    pub remote_relay: RemoteRelayViewModel,
    pub capture: CaptureViewModel,
    pub detected_nics: Vec<DetectedInterface>,
    pub apps: Vec<AppViewModel>,
    pub running_candidates: Vec<String>,
    pub events: Vec<EventLogEntry>,
}

/// Lock-free / watch-driven shared runtime state supporting zero-restart hot updates.
pub struct RuntimeState {
    config_path: PathBuf,
    config: ArcSwap<AgentConfig>,
    revision: AtomicU64,
    last_self_write_ms: AtomicU64,
    snapshot_tx: watch::Sender<Arc<LiveSnapshot>>,
}

impl RuntimeState {
    pub fn new(config_path: PathBuf, initial: AgentConfig) -> Self {
        let (snapshot_tx, _) = watch::channel(Arc::new(LiveSnapshot::default()));
        Self {
            config_path,
            config: ArcSwap::from_pointee(initial),
            revision: AtomicU64::new(1),
            last_self_write_ms: AtomicU64::new(0),
            snapshot_tx,
        }
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    pub fn current_config(&self) -> Arc<AgentConfig> {
        self.config.load_full()
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }

    pub fn swap_config(&self, next: AgentConfig, persist: bool) -> Result<u64> {
        if persist {
            if let Some(parent) = self.config_path.parent() {
                if !parent.as_os_str().is_empty() {
                    let _ = std::fs::create_dir_all(parent);
                }
            }
            let rendered = toml::to_string_pretty(&next).context("serializing win-agent.toml")?;
            self.last_self_write_ms
                .store(now_epoch_ms(), Ordering::Relaxed);
            std::fs::write(&self.config_path, rendered)
                .with_context(|| format!("writing {}", self.config_path.display()))?;
        }
        self.config.store(Arc::new(next));
        Ok(self.revision.fetch_add(1, Ordering::Relaxed) + 1)
    }

    pub fn is_recent_self_write(&self) -> bool {
        let last = self.last_self_write_ms.load(Ordering::Relaxed);
        now_epoch_ms().saturating_sub(last) < 1200
    }

    pub fn publish_snapshot(&self, snapshot: LiveSnapshot) {
        let _ = self.snapshot_tx.send(Arc::new(snapshot));
    }

    pub fn subscribe_snapshots(&self) -> watch::Receiver<Arc<LiveSnapshot>> {
        self.snapshot_tx.subscribe()
    }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
