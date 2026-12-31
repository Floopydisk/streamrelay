export interface CapabilityItem {
  number: string;
  title: string;
  category: string;
  summary: string;
  detail: string;
  span: 'wide' | 'narrow';
}

export interface WireField {
  id: string;
  label: string;
  bytes: string;
  offset: string;
  valueSample: string;
  description: string;
}

export interface DeploymentTarget {
  id: 'windows-client' | 'linux-relay' | 'windows-relay' | 'docker';
  label: string;
  shortLabel: string;
  quickCommand: string;
  platformNote: string;
  summary: string;
  installLabel: string;
  installCommand: string;
  reloadLabel: string;
  reloadCommand: string;
  configPath: string;
  highlights: string[];
}

export interface SafeguardRow {
  risk: string;
  mitigation: string;
  layer: string;
}

export interface ComparisonRow {
  criterion: string;
  streamBond: string;
  commercial: string;
}

export interface ReleaseArtifact {
  name: string;
  platform: string;
  contents: string;
  format: string;
}

export interface WorkspaceCrate {
  name: string;
  binaryOrLib: string;
  role: string;
}

export type FaqCategory = 'all' | 'dante' | 'gateways' | 'docker' | 'operations';

export interface FaqItem {
  id: string;
  category: Exclude<FaqCategory, 'all'>;
  categoryLabel: string;
  question: string;
  answer: string[];
  codeSnippet?: {
    label: string;
    code: string;
  };
}

export const REPO_URL = 'https://github.com/Floopydisk/streamrelay';
export const RELEASES_URL = 'https://github.com/Floopydisk/streamrelay/releases/latest';
const FALLBACK_VERSION = '0.1.4'; // x-release-please-version
export const VERSION_NUM =
  typeof __APP_VERSION__ === 'string' && __APP_VERSION__.length > 0
    ? __APP_VERSION__
    : FALLBACK_VERSION;
export const CURRENT_VERSION = `v${VERSION_NUM}`;

export const HERO_FACTS = [
  {
    value: 'Zero-Restart',
    label: 'Live WAN & config hot-reload',
    note: 'Add adapters, switch primary ISP, or toggle apps mid-broadcast',
  },
  {
    value: '100% Isolated',
    label: 'Dante VSC local LAN bypass',
    note: 'Audio processes, clock ports, and private subnets never enter WAN tunnels',
  },
  {
    value: 'CRC32 + Auth',
    label: 'Authenticated SBND wire framing',
    note: 'Per-packet integrity, sequence deduplication, and major-version checks',
  },
  {
    value: 'MIT Open Source',
    label: 'Self-hosted with zero data caps',
    note: 'Run on your own EC2, Oracle Cloud, Windows Server, or Docker host',
  },
];

export const COMPARISON_ROWS: ComparisonRow[] = [
  {
    criterion: 'Bandwidth & Data Caps',
    streamBond: 'Unlimited — pay only for your own VPS/cloud egress (e.g. OCI Free Tier or EC2)',
    commercial: 'Monthly per-GB tiers or throttling on multi-hour 1080p60 / 4K broadcasts',
  },
  {
    criterion: 'Dante Local Studio Audio',
    streamBond: 'Hard-excluded by process, port, and RFC 1918 subnet; never touches WAN tunnels',
    commercial: 'Full-system VPN adapters can disrupt PTP clock sync or local audio discovery',
  },
  {
    criterion: 'Live Mid-Stream Changes',
    streamBond: 'Zero-restart ArcSwap hot-reload for NICs, Primary/Secondary ISP, and app rules',
    commercial: 'Often requires disconnecting the tunnel or restarting the client service',
  },
  {
    criterion: 'Relay Hosting & Privacy',
    streamBond: 'Self-hosted Linux systemd, Windows Server Service, or minimal Docker container',
    commercial: 'Closed third-party relay servers outside your infrastructure',
  },
  {
    criterion: 'Bandwidth Efficiency',
    streamBond: 'Primary + Secondary Split by default; Selective Burst duplicates keyframes only',
    commercial: 'Redundant mode frequently doubles upload usage across the entire broadcast',
  },
];

export const CAPABILITIES: CapabilityItem[] = [
  {
    number: '01.',
    title: 'Zero-Restart Live Hot-Reload',
    category: 'Workstation & Relay Runtime',
    summary:
      'Reconfigure network links, swap primary and secondary ISPs, adjust failover thresholds, or edit TOML configuration files directly on disk while live broadcasts stay on air.',
    detail:
      'Powered by lock-free ArcSwap state snapshots and native OS file watchers on both Windows and Linux. Adding a USB tether or unplugging Ethernet reconciles bound sockets in place without dropping active encoder sessions.',
    span: 'wide',
  },
  {
    number: '02.',
    title: 'Native Broadcast App Discovery',
    category: 'Per-Process Steering',
    summary:
      'Scans the workstation for actually installed and running broadcast tools—vMix, OBS Studio, Mixlr, SAM Broadcaster, EasyWorship—and extracts their authentic Windows application icons.',
    detail:
      'No bloated hardcoded lists. Toggle any detected application or custom executable between Tier 1 protected tunneling and native bypass live.',
    span: 'narrow',
  },
  {
    number: '03.',
    title: 'Mandatory Dante Audio & LAN Safety',
    category: 'Studio Network Isolation',
    summary:
      'Hard-excludes Dante Virtual Soundcard services, audio clock ports, and RFC 1918 local LAN/VLAN ranges from packet interception.',
    detail:
      'Console audio feeds into vMix, OBS, and Mixlr stay pinned to their local interface so WAN routing changes never induce audio clock drift or jitter.',
    span: 'narrow',
  },
  {
    number: '04.',
    title: 'Dual-Mode Capture & Bidirectional Ingest',
    category: 'Windows Dataplane',
    summary:
      'Pairs fail-open WinDivert transparent per-process capture with dedicated local UDP/SRT and TCP/RTMP ingest listeners that preserve return-path handshakes across link cutovers.',
    detail:
      'If a primary fiber link fails mid-event, the relay keeps the single upstream session to Castr or your radio server continuous while packets shift cleanly to the backup ISP.',
    span: 'wide',
  },
  {
    number: '05.',
    title: 'Cross-Platform Self-Hosted Relay',
    category: 'Linux · Windows Server · Docker',
    summary:
      'Deploy the same headless Rust relay binary on Amazon Linux / Ubuntu via systemd, on Windows Server as a native auto-restarting Windows Service, or via minimal multi-stage Docker images on GHCR.',
    detail:
      'Includes remote authenticated Admin RPC so operators can inspect relay uptime, adjust reorder jitter windows, and add or remove Castr ingest targets straight from the desktop app.',
    span: 'wide',
  },
  {
    number: '06.',
    title: 'Resilient Auto-Connect & Hysteresis',
    category: 'Link Probing & Recovery',
    summary:
      'Automatically connects to the saved relay when the workstation restarts, wakes from sleep, or receives a new DHCP lease—with Winsock WSAECONNRESET protection so offline relays never stall recovery.',
    detail:
      'Continuous end-to-end UDP probing measures EWMA RTT, RFC 3550 jitter, and sliding-window packet loss, holding recovery for a configurable stability window to prevent link flapping.',
    span: 'narrow',
  },
];

export const WIRE_FIELDS: WireField[] = [
  {
    id: 'magic',
    label: 'Magic',
    bytes: '4 B',
    offset: '0..4',
    valueSample: '0x53424E44 ("SBND")',
    description:
      'Fixed 4-byte protocol framing signature that immediately rejects stray UDP scans or non-Stream.Bond datagrams before deserialization.',
  },
  {
    id: 'version-flags',
    label: 'Ver + Flags',
    bytes: '2 B',
    offset: '4..6',
    valueSample: 'v1 · DATA | KEYFRAME',
    description:
      'Protocol version byte paired with bitflags identifying DATA, PROBE, PROBE_ACK, CONTROL, RETURN_PATH, STREAM_RESET, DUPLICATE, and KEYFRAME_HINT frames.',
  },
  {
    id: 'tier',
    label: 'Tier',
    bytes: '1 B',
    offset: '6..7',
    valueSample: 'Tier1Broadcast',
    description:
      'Separates protected Tier 1 broadcast flows from Tier 2 standard background traffic so congestion shaping never starves live encoders.',
  },
  {
    id: 'stream-wan',
    label: 'Stream + WAN ID',
    bytes: '6 B',
    offset: '8..14',
    valueSample: 'stream=1 · wan=2',
    description:
      'Identifies the logical outbound destination stream and the originating physical WAN socket for return-path routing and per-ISP telemetry.',
  },
  {
    id: 'seq',
    label: 'Sequence No',
    bytes: '8 B',
    offset: '14..22',
    valueSample: 'seq=00048192',
    description:
      'Monotonic per-stream sequence counter used by the relay reorder buffer to suppress duplicate burst packets and restore in-order delivery across paths.',
  },
  {
    id: 'timestamp',
    label: 'Timestamp',
    bytes: '8 B',
    offset: '22..30',
    valueSample: '1767110421840 µs',
    description:
      'Microsecond transmit timestamp enabling accurate one-way jitter estimation (RFC 3550) and round-trip latency tracking on each ISP path.',
  },
  {
    id: 'integrity',
    label: 'CRC32 + Auth',
    bytes: '4 B + Tag',
    offset: 'Header + Trailer',
    valueSample: 'CRC32 verified',
    description:
      'Hardware-accelerated CRC32 checksum combined with optional pre-shared token authentication protecting tunnel payloads, probes, and remote admin RPCs.',
  },
];

export const DEPLOYMENT_TARGETS: DeploymentTarget[] = [
  {
    id: 'linux-relay',
    label: 'Linux Server (EC2 / OCI)',
    shortLabel: 'Linux Relay',
    quickCommand: 'sudo bash deploy/amazon-linux/setup-relay.sh',
    platformNote: 'Amazon Linux 2 / 2023 · Ubuntu · systemd daemon',
    summary:
      'Bootstrap a dedicated cloud relay on AWS EC2 or Oracle Cloud Free Tier in one idempotent command. Tunes kernel UDP socket buffers, creates an unprivileged service user, and runs under systemd.',
    installLabel: 'One-step Amazon Linux bootstrap',
    installCommand: `sudo bash deploy/amazon-linux/setup-relay.sh
# Open inbound UDP 41000 in your Security Group / firewall`,
    reloadLabel: 'Zero-downtime config reload (automatic on save or via SIGHUP)',
    reloadCommand: `sudo nano /etc/stream-bond/relay.toml
sudo systemctl reload stream-bond-relay.service
journalctl -u stream-bond-relay.service -f`,
    configPath: '/etc/stream-bond/relay.toml',
    highlights: [
      'Headless binary with zero GUI or display dependencies',
      'Automatic inotify disk watcher plus SIGHUP reload support',
      'Single persistent upstream connection toward Castr SRT / RTMP',
    ],
  },
  {
    id: 'docker',
    label: 'Docker / Coolify (GHCR)',
    shortLabel: 'Docker',
    quickCommand:
      'docker run -d --name stream-bond-relay --restart unless-stopped -p 41000:41000/udp -e STREAM_BOND_AUTH_TOKEN=auto ghcr.io/floopydisk/stream-bond-relay:latest',
    platformNote: 'Distroless Debian Non-Root Image · Zero shell or file mount required',
    summary:
      'Deploy straight to Coolify, Portainer, Railway, or Docker without shell or filesystem access. Pass your pre-shared key via STREAM_BOND_AUTH_TOKEN, or set it to "auto" to generate a secure 32-character token on boot and print it in container logs.',
    installLabel: 'Run headless container with env vars (no volume mount or shell needed)',
    installCommand: `docker run -d \\
  --name stream-bond-relay \\
  --restart unless-stopped \\
  -p 41000:41000/udp \\
  -p 41001:41001/tcp \\
  -e STREAM_BOND_AUTH_TOKEN="auto" \\
  -e STREAM_BOND_BIND_ADDR="0.0.0.0:41000" \\
  -e STREAM_BOND_HEALTH_ADDR="0.0.0.0:41001" \\
  ghcr.io/floopydisk/stream-bond-relay:latest`,
    reloadLabel: 'Check HTTP /health, view startup token in logs, or send SIGHUP',
    reloadCommand: `# Verify live relay health JSON (also used by Docker HEALTHCHECK):
curl -s http://localhost:41001/health
# Read the printed STREAM_BOND_AUTH_TOKEN from startup logs:
docker logs stream-bond-relay`,
    configPath: 'Env vars (STREAM_BOND_AUTH_TOKEN) or /etc/streambond/linux-relay.toml',
    highlights: [
      'Zero shell or filesystem access required — configure entirely via environment variables',
      'Built-in HTTP /health, /healthz & /readyz endpoint on 41001/tcp + distroless HEALTHCHECK',
      'Set STREAM_BOND_AUTH_TOKEN=auto to auto-generate and log a copyable 32-char secret',
    ],
  },
  {
    id: 'windows-relay',
    label: 'Windows Server Service',
    shortLabel: 'Windows Service',
    quickCommand: '.\\setup-relay.ps1 -Port 41000',
    platformNote: 'Windows Server 2019 / 2022 / Windows 11 · Native SCM Background Service',
    summary:
      'Run the relay silently in the background on a Windows VPS or colocation server. The bundled PowerShell script installs the StreamBondRelay Windows Service with crash auto-recovery, rotating 5 MB logs, and firewall rules.',
    installLabel: 'Install & start background Windows Service (Admin PowerShell)',
    installCommand: `# Extract stream-bond-relay-${CURRENT_VERSION}-x86_64-pc-windows-msvc.zip, then run:
.\\setup-relay.ps1`,
    reloadLabel: 'Zero-downtime disk reload (auto-watched or via SCM PARAMCHANGE)',
    reloadCommand: `# Editing linux-relay.toml reloads automatically, or trigger manually:
.\\setup-relay.ps1 -Reload
Get-Content "C:\\ProgramData\\StreamBond\\relay\\relay.log" -Tail 40 -Wait`,
    configPath: 'C:\\ProgramData\\StreamBond\\relay\\linux-relay.toml',
    highlights: [
      'Native Windows Service Control Manager integration (--service)',
      'Automatic 2-second crash restart policy and UDP 41000 firewall rule',
      'Native ReadDirectoryChangesW hot-reload plus sc.exe paramchange',
    ],
  },
  {
    id: 'windows-client',
    label: 'Windows Workstation',
    shortLabel: 'Windows App',
    quickCommand: `.\\StreamBond-Setup-${VERSION_NUM}-x64.exe --silent`,
    platformNote: 'Windows 10 / 11 x64 · Native Slint UI · Static CRT (No VC++ Redistributable)',
    summary:
      'Install the standalone single-EXE setup wizard on your broadcast workstation. Configuration is preserved in %APPDATA%\\StreamBond\\win-agent.toml across upgrades and reconnects automatically after reboots.',
    installLabel: 'Interactive or silent workstation installation',
    installCommand: `# Run the GUI installer (or pass --silent for unattended deployment)
.\\StreamBond-Setup-${VERSION_NUM}-x64.exe
.\\StreamBond-Setup-${VERSION_NUM}-x64.exe --silent`,
    reloadLabel: 'Live config hot-reload (no restart required)',
    reloadCommand: `# Edit configuration directly — changes apply within 250 ms
notepad "$env:APPDATA\\StreamBond\\win-agent.toml"`,
    configPath: '%APPDATA%\\StreamBond\\win-agent.toml',
    highlights: [
      'Dynamic installed app scan with native OS icons',
      'Live Primary / Secondary ISP assignment & failover telemetry',
      'Embedded remote relay manager for adding Castr SRT/RTMP targets',
    ],
  },
];

export const SAFEGUARDS: SafeguardRow[] = [
  {
    risk: 'Primary ISP drops mid-broadcast',
    mitigation:
      'End-to-end probe timeouts shift Tier 1 packets to the surviving WAN socket while the relay maintains the upstream Castr session.',
    layer: 'Steering Policy + Relay Aggregator',
  },
  {
    risk: 'Unstable ISP flaps repeatedly',
    mitigation:
      'Configurable hysteresis requires sustained healthy probes (default 5–10 s) before failing back to the Primary ISP.',
    layer: 'Anti-Flapping Hysteresis',
  },
  {
    risk: 'Dante local audio drifts or stutters',
    mitigation:
      'Hard exclusion guards block Dante Virtual Soundcard processes, audio clock ports, and private LAN/VLAN subnets from WAN tunneling.',
    layer: 'Capture & Interface Guards',
  },
  {
    risk: 'Relay restarts or workstation boots before DHCP',
    mitigation:
      'Winsock WSAECONNRESET recovery keeps UDP listeners alive; NIC reconciliation clears stale DNS and immediately re-probes on lease renewal.',
    layer: 'Windows Dataplane',
  },
  {
    risk: 'Unbounded egress bills on multi-hour 4K events',
    mitigation:
      'Primary + Secondary Split avoids 2x steady-state duplication, duplicating only keyframes or control packets when Selective Burst is enabled.',
    layer: 'Bandwidth-Efficient Steering',
  },
  {
    risk: 'Shared regional colocation / upstream bleed',
    mitigation:
      'Scores links using continuous end-to-end RTT, RFC 3550 jitter, and loss to the relay rather than trusting local NIC link-up state.',
    layer: 'End-to-End Probe Tracker',
  },
];

export const FAQ_ITEMS: FaqItem[] = [
  {
    id: 'dante-firewall-ports',
    category: 'dante',
    categoryLabel: 'Dante & Audio Firewall',
    question: 'Which firewall ports and exclusions are needed so Dante Virtual Soundcard never drops audio?',
    answer: [
      'Stream.Bond automatically hard-excludes Dante Virtual Soundcard processes (such as DanteVirtualSoundcard.exe and Audinate services), Dante control/audio ports, and private LAN/VLAN subnets (10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 169.254.0.0/16) from WAN packet capture and tunneling.',
      'On Windows Defender Firewall, keep your dedicated Dante audio NIC set to the Private network profile and ensure local UDP traffic is allowed for PTP clock sync (UDP 319, 320), mDNS discovery (UDP 5353), Dante control/monitoring (UDP 4440, 4444, 4455, 8700–8800), and unicast audio flows (UDP 14336–14600). Never configure a default gateway on the Dante-only adapter.',
    ],
    codeSnippet: {
      label: 'Verify Dante exclusions in win-agent.toml',
      code: `[exclusions]
dante_processes = ["DanteVirtualSoundcard.exe", "DanteController.exe", "conmon_cmm.exe"]
dante_ports = [319, 320, 4440, 4444, 4455, 5353, 8700, 8800]
local_lan_cidrs = ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "169.254.0.0/16"]`,
    },
  },
  {
    id: 'dante-interface-pinning',
    category: 'dante',
    categoryLabel: 'Dante & Audio Firewall',
    question: 'Can WinDivert transparent capture accidentally intercept local audio sent from Dante into vMix or OBS?',
    answer: [
      'No. Dante Virtual Soundcard delivers audio from the local audio NIC directly into Windows WASAPI/ASIO audio buffers, while its network traffic stays on private LAN/VLAN addresses that Stream.Bond explicitly bypasses before capture rules are evaluated.',
      'Even if transparent capture is enabled for vMix64.exe or obs64.exe, only outbound internet destinations outside excluded LAN CIDRs are eligible for steering—and transparent capture is designed fail-open so disabling or unloading it never interrupts local studio audio.',
    ],
  },
  {
    id: 'dual-isp-gateway-metrics',
    category: 'gateways',
    categoryLabel: 'Dual-ISP & Gateways',
    question: 'How should I configure Windows interface metrics and gateways when two ISPs are connected at once?',
    answer: [
      'For Stream.Bond tunnel traffic, the Windows agent binds a dedicated UDP socket directly to each WAN adapter IP and sets the outbound interface via IP_UNICAST_IF, so each ISP sends probes and bonded packets out its own gateway even when Windows prefers one default route.',
      'For non-tunneled OS traffic (Tier 2 / native bypass), set a lower manual interface metric on your preferred Secondary ISP (for example metric 15 on Secondary, metric 25 on Primary) and disable Automatic Metric on both WAN NICs. That keeps Windows updates and browsers off your Primary broadcast fiber while leaving the Dante NIC with no default gateway at all.',
    ],
    codeSnippet: {
      label: 'Inspect and set explicit Windows interface metrics (Admin PowerShell)',
      code: `# View current IPv4 interface indices and metrics
Get-NetIPInterface -AddressFamily IPv4 | Sort-Object InterfaceMetric

# Prefer Secondary ISP for non-tunneled OS traffic while Stream.Bond pins Primary for streams
Set-NetIPInterface -InterfaceAlias "Ethernet-Secondary" -AutomaticMetric Disabled -InterfaceMetric 15
Set-NetIPInterface -InterfaceAlias "Ethernet-Primary"   -AutomaticMetric Disabled -InterfaceMetric 25`,
    },
  },
  {
    id: 'dual-isp-dhcp-reconcile',
    category: 'gateways',
    categoryLabel: 'Dual-ISP & Gateways',
    question: 'What happens if a secondary ISP renews its DHCP lease or I plug in a 5G USB hotspot mid-broadcast?',
    answer: [
      'Stream.Bond periodically inspects active Windows IPv4 adapters and automatically reconciles its WAN socket pool whenever an interface gains a new IP, loses link, or gets plugged in.',
      'When a new WAN socket binds or rebinds, the agent clears cached relay DNS, immediately sends an authenticated probe burst over the new interface, and brings it into the steering pool without restarting the app or dropping active streams.',
    ],
  },
  {
    id: 'docker-no-shell-token',
    category: 'docker',
    categoryLabel: 'Docker & Relay',
    question: 'How do I set or get the pre-shared auth token in Docker or Coolify without shell or filesystem access?',
    answer: [
      'The official GHCR relay image runs on gcr.io/distroless/cc-debian12:nonroot for minimal attack surface, so it intentionally has no interactive shell or editor inside the container. You never need to open a container terminal or edit linux-relay.toml to configure authentication.',
      'Instead, set STREAM_BOND_AUTH_TOKEN in your platform environment variables (Coolify, Portainer, Railway, or docker run -e). Provide your own secret string—or set STREAM_BOND_AUTH_TOKEN=auto and the relay will generate a cryptographically random 32-character hex token on startup and print it in a banner in the container logs ready to paste into the Windows desktop app.',
      'Once your Windows client connects, you can manage Castr SRT/RTMP targets and jitter-buffer settings remotely via authenticated Admin RPC—or pre-seed targets with STREAM_BOND_TARGETS.',
    ],
    codeSnippet: {
      label: 'Zero-mount environment variables (Coolify / Portainer / Railway)',
      code: `# Provide your own key, or use "auto" to print a generated token in container logs
STREAM_BOND_AUTH_TOKEN=auto
STREAM_BOND_BIND_ADDR=0.0.0.0:41000
STREAM_BOND_HEALTH_ADDR=0.0.0.0:41001
STREAM_BOND_MAX_JITTER_MS=60
# Optional pre-seeded targets: id=proto://host:port|Name;...
STREAM_BOND_TARGETS=1=udp://ingest.castr.io:9000|Castr SRT`,
    },
  },
  {
    id: 'docker-relay-config',
    category: 'docker',
    categoryLabel: 'Docker & Relay',
    question: 'If I do mount linux-relay.toml in Docker, how do I keep live disk hot-reload working?',
    answer: [
      'Mounts are optional when using environment variables or remote Admin RPC. If you prefer managing a TOML file on the host, mount the parent directory (-v $(pwd)/relay-config:/etc/streambond) rather than mounting a single file path directly. Editors such as vim, nano, and VS Code save atomically by replacing the file inode, which breaks single-file bind mounts.',
      'With a directory mount, stream-bond-relay receives native Linux inotify events on every edit and reloads targets and jitter-buffer settings within 250 ms without restarting the container or dropping live Castr sessions. Environment-supplied STREAM_BOND_AUTH_TOKEN values remain pinned across reloads.',
    ],
    codeSnippet: {
      label: 'docker-compose.yml with env auth token and optional directory mount',
      code: `services:
  stream-bond-relay:
    image: ghcr.io/floopydisk/stream-bond-relay:latest
    restart: unless-stopped
    ports:
      - "41000:41000/udp"
    environment:
      - STREAM_BOND_AUTH_TOKEN=\${STREAM_BOND_AUTH_TOKEN:-auto}
      - STREAM_BOND_BIND_ADDR=0.0.0.0:41000
    volumes:
      - ./relay-config:/etc/streambond
    sysctls:
      - net.core.rmem_max=16777216
      - net.core.wmem_max=16777216`,
    },
  },
  {
    id: 'docker-udp-firewall',
    category: 'docker',
    categoryLabel: 'Docker & Relay',
    question: 'Which cloud firewall ports and authentication settings are required for the Docker or Linux relay?',
    answer: [
      'Only one inbound port is required on your relay host: UDP 41000 (or whichever port you set in STREAM_BOND_BIND_ADDR / [ingress].bind_addr). Outbound TCP/UDP access from the relay to your Castr SRT/RTMP or radio ingest endpoints must be permitted.',
      'Always set a strong pre-shared key via STREAM_BOND_AUTH_TOKEN (or [ingress].auth_token) on both the relay and Windows client. Every data packet, health probe, and remote Admin RPC command is authenticated before processing, and malformed or unauthenticated UDP scans are dropped immediately.',
    ],
  },
  {
    id: 'auto-reconnect-outage',
    category: 'operations',
    categoryLabel: 'Operations & Recovery',
    question: 'Does the Windows client reconnect automatically after a PC reboot or temporary relay restart?',
    answer: [
      'Yes. Your relay endpoint, authentication token, WAN definitions, and broadcast application rules are stored in %APPDATA%\\StreamBond\\win-agent.toml and loaded automatically whenever stream-bond-agent starts.',
      'The UDP receive loop explicitly survives Windows Winsock WSAECONNRESET (ICMP Port Unreachable) errors when the relay is temporarily offline or restarting, continuously probing until the relay answers and immediately syncing remote relay status on the first probe acknowledgment.',
    ],
  },
  {
    id: 'windows-server-vs-linux',
    category: 'operations',
    categoryLabel: 'Operations & Recovery',
    question: 'Should I run the relay on Linux, Docker, or Windows Server?',
    answer: [
      'All three run the exact same Rust relay engine. Linux (Amazon Linux on AWS EC2 or Ubuntu on Oracle Cloud Free Tier) and Docker are typically the lowest-cost choices with generous egress and simple systemd or container lifecycle management.',
      'If your organization already operates Windows Server hosts, the Windows relay package bundles setup-relay.ps1 to install StreamBondRelay as a native background Windows Service with automatic crash restart, rotating 5 MB logs, Windows Firewall rules, and live disk reload via ReadDirectoryChangesW or sc.exe paramchange.',
    ],
  },
];

export const RELEASE_ARTIFACTS: ReleaseArtifact[] = [
  {
    name: `StreamBond-Setup-${VERSION_NUM}-x64.exe`,
    platform: 'Windows x64 Workstation',
    contents: 'Single-EXE GUI installer with embedded agent, icon, shortcuts & uninstaller',
    format: 'Executable',
  },
  {
    name: `stream-bond-agent-${CURRENT_VERSION}-x86_64-pc-windows-msvc.zip`,
    platform: 'Windows x64 Portable',
    contents: 'Portable stream-bond-agent.exe, sample win-agent.toml, README',
    format: 'ZIP Archive',
  },
  {
    name: `stream-bond-relay-${CURRENT_VERSION}-x86_64-pc-windows-msvc.zip`,
    platform: 'Windows Server x64',
    contents: 'stream-bond-relay.exe, linux-relay.toml, setup-relay.ps1 Windows Service script',
    format: 'ZIP Archive',
  },
  {
    name: `stream-bond-relay-${CURRENT_VERSION}-x86_64-unknown-linux-gnu.tar.gz`,
    platform: 'Linux x64 Server',
    contents: 'Headless stream-bond-relay binary, linux-relay.toml, setup-relay.sh',
    format: 'Tarball',
  },
  {
    name: `ghcr.io/floopydisk/stream-bond-relay:${CURRENT_VERSION}`,
    platform: 'OCI / Docker (linux/amd64)',
    contents: 'Minimal multi-stage headless relay container image',
    format: 'Container',
  },
];

export const WORKSPACE_CRATES: WorkspaceCrate[] = [
  {
    name: 'crates/proto',
    binaryOrLib: 'Library',
    role: 'SBND wire framing, CRC32 & pre-shared authentication, probe payloads, reorder/dedup buffer, and handshake major-version verification.',
  },
  {
    name: 'crates/steering',
    binaryOrLib: 'Library',
    role: 'OS-agnostic EWMA RTT/jitter/loss probe tracker, Primary/Secondary steering policy with hysteresis, and Tier 1 / Tier 2 priority queue.',
  },
  {
    name: 'crates/win-agent',
    binaryOrLib: 'stream-bond-agent.exe',
    role: 'Native Windows Slint desktop console, ArcSwap zero-restart controller, dynamic app/icon discovery, fail-open WinDivert capture, and dual-WAN UDP dataplane.',
  },
  {
    name: 'crates/linux-relay',
    binaryOrLib: 'stream-bond-relay',
    role: 'Cross-platform headless relay daemon (Linux systemd + Windows Service), live disk watcher, remote admin RPC, reorder aggregator, and SRT/RTMP forwarder pool.',
  },
  {
    name: 'crates/win-installer',
    binaryOrLib: 'StreamBond-Setup.exe',
    role: 'Self-contained Rust Windows setup wizard embedding the compressed agent, configuration template, Start Menu/Desktop shortcuts, and registry uninstaller.',
  },
];
