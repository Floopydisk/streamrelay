# System Architecture: Dual-ISP Stream Steering & Bonding Relay (`stream-relay`)

## 1. Overview & Goals

`stream-bond` is a self-hosted, zero-restart network steering and bonding system written in **Rust**. It routes live broadcast traffic from a **Windows** workstation (**Alienware Aurora R16**) across multiple independent Internet Service Providers (ISPs)—specifically **Lifi** and **Platinum Index**—to a **Linux cloud relay** (**Amazon Linux on AWS EC2** or **Oracle Cloud Free Tier**), which aggregates/reassembles the feed and forwards a single continuous stream to **Castr** (while also supporting dedicated broadcast audio/radio endpoints).

### Key Design Goals
* **Zero-restart live operation:** Add, remove, enable, disable, or reorder WAN connections, change Primary/Secondary ISP assignments, or toggle per-application tunneling rules **while live streams are running**—without restarting the agent, relay, or streaming software.
* **No vendor data caps or per-GB fees:** Avoid third-party bonding subscriptions and free-tier quotas that choke on multi-hour near-4K video streams.
* **Per-process prioritization & WAN steering:** Prioritize protected broadcast applications (**Tier 1**) over background/non-stream traffic (**Tier 2**), route Tier 1 streams primarily through a user-selected **Primary ISP**, and allow **Secondary ISP** (and other links) to carry non-streaming/other-device traffic while standing by for instant failover.
* **Real-time local audio safety:** Keep **Dante Virtual Soundcard (DVS)** isolated on its local LAN/VLAN audio path and strictly outside WAN packet interception/tunneling.
* **Simple cloud deployment:** Provide a terminal-only **Amazon Linux** relay binary paired with a **single automated setup script**.

---

## 2. Target Workload & Network Topology

### 2.1 Workstation & Broadcast Stack (Windows — Aurora R16)
* **Video & Multi-Platform Encoders:**
  * **vMix** (`vMix64.exe`) → via **Castr** to **YouTube**, **Facebook**, **Twitter/X**, and **Telegram**.
  * **OBS** (`obs64.exe`) → via **Castr** to **Instagram** and **TikTok**.
* **Audio / Radio Broadcasters:**
  * **Mixlr**
  * **SAM Broadcaster**
* **Local Audio-over-IP:**
  * **Dante Virtual Soundcard (DVS):** Receives mixed audio for the online audience over local LAN/VLAN. **Must never be tunneled or intercepted by WAN bonding/steering.**
* **Other / Background Traffic (Tier 2):** Browsers, OS/app updaters, cloud syncs, and non-broadcast traffic or other devices sharing secondary WAN capacity.

### 2.2 Dual-ISP & Infrastructure Considerations
* **Separate ISPs:** **Lifi** and **Platinum Index** operate as independent ISP connections, each capable of sustaining required near-4K streaming bandwidth under healthy conditions (except when a link drops, degrades, or experiences upstream faults).
* **Shared Regional / Datacenter Infrastructure Risk:** Because major regional facilities (such as shared colocation/datacenter hubs like Rack Centre) can underpin multiple providers in an axis, physical or routing bleed/correlated latency spikes remain possible even across distinct ISPs. The system treats WAN links as logically independent paths with continuous end-to-end health telemetry rather than assuming total physical isolation.

### 2.3 High-Level End-to-End Topology

```text
[Local Mixing Console / Audio Source]
       │ (Local LAN / VLAN — Excluded from WAN Tunnel)
       ▼
[Dante Virtual Soundcard] ──► Local audio feed to vMix, OBS, Mixlr, SAM Broadcaster

[Aurora R16 — Windows Agent + Slint UI]
   ├── Dynamic Config & Hot-Reload Engine (no restart required)
   ├── Process Classifier:
   │     Tier 1 (Tunneled / Prioritized): vMix, OBS, Mixlr, SAM Broadcaster (user-selectable in Slint UI)
   │     Tier 2 (Standard / Background):   Non-selected apps / other traffic
   │     Excluded / Bypass:                Dante Virtual Soundcard & local LAN/VLAN ranges
   ├── Dynamic WAN Pool Manager:
   │     WAN-A (e.g., Lifi) ──────────┐
   │     WAN-B (e.g., Platinum Index) ┼──► Framed UDP / Tunnel Streams
   │     WAN-N (Hot-added NIC/ISP) ───┘
   └── Slint Desktop UI:
         - Toggle per-app tunneling on/off live
         - Add/remove/enable/disable WAN connections live
         - Select Primary ISP for streams & Secondary ISP for other/background traffic
         - View live per-link RTT, jitter, loss, bitrate & active path state

                   │  (Dual-path UDP packets with sequence IDs, timestamps & flags)
                   ▼
[Cloud Relay — Amazon Linux (EC2 / OCI)]
   ├── Terminal-only daemon (configured via single setup script + TOML/CLI)
   ├── Multi-path receiver & jitter/dedup engine (`proto::reorder`)
   ├── Continuous health/probe responder
   └── Single outbound stream forwarder ──► [Castr Ingest (SRT / RTMP)]
                                       ──► [Mixlr / SAM / Other Targets]
```

---

## 3. Rust Cargo Workspace Layout

```text
stream-bond/
├── Cargo.toml                      # Workspace root & shared dependencies
├── deploy/
│   └── amazon-linux/
│       └── setup-relay.sh          # Single automated setup script for Amazon Linux
├── config/
│   ├── win-agent.toml              # Hot-reloadable Windows agent configuration
│   └── linux-relay.toml            # Amazon Linux relay configuration
└── crates/
    ├── proto/                      # Wire framing, headers, sequence/dedup & jitter buffer
    │   ├── Cargo.toml
    │   └── src/
    │       ├── lib.rs
    │       ├── header.rs           # Magic, version, flags, stream_id, tier, seq_no, ts_us
    │       ├── codec.rs            # Bounds-checked encode/decode & integrity checks
    │       └── reorder.rs          # Out-of-order buffer, duplicate drop & gap metrics
    │
    ├── steering/                   # OS-agnostic telemetry, link scoring, priority queue & policy
    │   ├── Cargo.toml
    │   └── src/
    │       ├── lib.rs
    │       ├── probe.rs            # Per-WAN RTT, jitter, loss & liveness tracking
    │       ├── policy.rs           # Primary/Secondary steering, failover & hysteresis
    │       └── queue.rs            # Tier 1 priority queue vs. Tier 2 traffic shaping/steering
    │
    ├── win-agent/                  # Windows binary + Slint UI + hot-reload controller
    │   ├── Cargo.toml
    │   ├── build.rs                # Slint UI compilation (`slint_build::compile`)
    │   ├── ui/
    │   │   └── main.slint          # Slint UI: app toggles, WAN manager, ISP selector & telemetry
    │   └── src/
    │       ├── main.rs             # Runtime init, control bus & graceful shutdown
    │       ├── state.rs            # Atomic/watch-driven live runtime state (zero-restart updates)
    │       ├── config_watcher.rs   # File watch + UI command channel for live config apply
    │       ├── process.rs          # Active PID/process discovery & executable rule matching
    │       ├── iface.rs            # Dynamic NIC/WAN enumeration, binding & Dante/LAN exclusion
    │       └── dataplane.rs        # Packet/socket steering, priority queue & dual-WAN sender
    │
    └── linux-relay/                # Terminal-only Linux relay binary (Amazon Linux)
        ├── Cargo.toml
        └── src/
            ├── main.rs             # Async CLI/daemon entry point, signals & health logging
            ├── receiver.rs         # Multi-path UDP ingress from Windows WAN links
            ├── aggregator.rs       # Sequence reorder, duplicate suppression & path health stats
            └── forwarder.rs        # Continuous outbound forwarding (SRT/RTMP/UDP) to Castr
```

---

## 4. Core Capabilities & Behavioral Design

### 4.1 Zero-Restart Hot Reload (Dynamic Connections & App Selection)
All runtime state in `win-agent` is stored behind thread-safe synchronization primitives (`arc-swap` or `tokio::sync::RwLock` + `watch` channels) so configuration changes apply **in place** without dropping active streams or restarting the application:

1. **Dynamic Connection Addition / Removal:**
   * Users can add a newly connected network interface/ISP (e.g., plugging in a new Ethernet/USB/tethered adapter) or remove/disable an existing ISP from the **Slint UI** (or by editing `win-agent.toml`).
   * `iface.rs` reconciles active network interfaces dynamically:
     * **On Add:** Binds a dedicated socket to the new interface/gateway, starts health probing to the Linux relay, and registers the link in the `steering` pool without interrupting existing links.
     * **On Remove / Disable:** Immediately shifts any active traffic assigned to that link to a healthy surviving link, closes the removed socket cleanly, and prunes it from the active pool.
2. **Dynamic Per-App Tunnel Selection:**
   * The Slint UI lists active and configured processes (defaulting to presets for **vMix**, **OBS**, **Mixlr**, and **SAM Broadcaster**, plus any detected/custom `.exe` targets).
   * Toggling an app's **Tunneled (Tier 1)** state updates the live rule map immediately:
     * New connections from that process immediately follow the new rule.
     * Existing flows update their classification without restarting the app or streaming software.
3. **Dynamic Primary / Secondary ISP Selection:**
   * Changing the **Primary ISP** (for tunneled streams) or **Secondary ISP** (for non-tunneled/other traffic) in the Slint UI updates the active routing policy immediately.
   * **Anti-flapping hysteresis:** Automatic failover triggers quickly when the Primary ISP misses probes, exceeds packet-loss thresholds, or spikes in RTT; returning to the Primary ISP after recovery waits for a configurable stability window (e.g., 5–10 seconds of healthy probes) so unstable links do not cause repeated cutovers.

### 4.2 Steering Modes & Bandwidth Efficiency
Rather than blindly duplicating 100% of packets across every ISP at all times (which doubles bandwidth/egress and can waste capacity on long near-4K streams), the system supports:
* **Primary + Secondary Split (Default for Normal Operation):**
  * **Tier 1 (Selected Streaming Apps):** Routed through the tunnel over the selected **Primary ISP** to the Linux relay → **Castr**.
  * **Tier 2 / Non-Tunneled Traffic:** Routed via the **Secondary ISP** (or direct/non-tunneled path) so other applications and devices do not contend with broadcast bandwidth.
* **Automatic Failover:** If the Primary ISP degrades or drops, Tier 1 traffic immediately switches to the Secondary ISP (or next-best healthy link) while the Linux relay keeps the upstream connection to Castr alive.
* **Selective / Burst Redundancy (Optional):** Optionally duplicate packets only during detected link degradation or for high-priority control/stream frames, keeping normal steady-state bandwidth lean.

### 4.3 Dante Virtual Soundcard (DVS) & Local Isolation Rules
* **Explicit Exclusion List:** `win-agent` maintains a mandatory exclusion list for:
  * Dante Virtual Soundcard processes/services and Dante audio/clock ports/interfaces.
  * Private/local LAN and VLAN subnets (`192.168.0.0/16`, `10.0.0.0/8`, `172.16.0.0/12`, link-local `169.254.0.0/16` as configured) unless explicitly whitelisted.
* **Interface Pinning:** DVS remains bound to its dedicated local LAN/VLAN interface so audio clock sync and low-latency audio transport to vMix, OBS, Mixlr, and SAM Broadcaster are never delayed by WAN tunnels.

---

## 5. Slint Desktop UI Specification (`crates/win-agent/ui/main.slint`)

The Slint UI provides a lightweight, native desktop control surface on Windows with direct bindings to the Rust agent backend:
* **Streaming Apps Panel:**
  * Quick toggles for **vMix**, **OBS**, **Mixlr**, and **SAM Broadcaster**, plus a process picker / custom `.exe` entry to tunnel or bypass any application live.
* **WAN Connections & ISP Role Panel:**
  * Live list of detected network interfaces / ISPs (e.g., **Lifi**, **Platinum Index**, plus any newly added adapters).
  * **Add / Refresh / Remove / Enable / Disable** controls that take effect immediately without restarting.
  * Selector for **Primary ISP (Streams)** and **Secondary ISP (Other / Background Traffic)**.
* **Live Telemetry & Failover Status:**
  * Per-ISP status badge (`Primary Active`, `Standby / Other Traffic`, `Degraded`, `Down`), live RTT (`ms`), estimated packet loss (`%`), outbound bitrate, and last failover event log.
**UI Style:**
*Ensure the UI isn't some generic slop and all elements must be purposefully added with fully responsive layouts and not just spamming horizontal panels and generic sidebars.

---

## 6. Amazon Linux Relay & Single Setup Script

### 6.1 Relay Responsibilities (`crates/linux-relay`)
* Runs as a **terminal-only** background service (`systemd`) on **Amazon Linux** (EC2 or Oracle Cloud Free Tier).
* Listens on configured UDP port(s) for framed packets arriving from one or more Windows WAN links.
* Uses `proto::reorder` to sequence, deduplicate, and smooth minor arrival jitter across paths.
* Maintains a single clean outbound stream toward **Castr** (via **SRT** or **RTMP**, plus configured audio/stream forwarding targets) so link switches on the client side do not force Castr ingest resets.

### 6.2 Single Setup Script (`deploy/amazon-linux/setup-relay.sh`)
A single idempotent shell script designed to bootstrap an Amazon Linux host in one command:
1. Detects package manager (`dnf` / `yum`) and installs base build/system dependencies (`gcc`, `make`, `pkg-config`, `openssl-devel`, `curl`, `git`).
2. Installs the Rust toolchain (`rustup` + `cargo`) if not already present.
3. Builds the `linux-relay` binary in `--release` mode.
4. Creates a dedicated service user, `/etc/stream-bond/relay.toml` config (if not already present), and a `systemd` unit (`stream-bond-relay.service`).
5. Enables and starts the service and prints firewall/security-group port reminders.

---
## 7. Operational & Failure-Mode Safeguards

| Failure Mode / Risk | Architectural Mitigation |
| :--- | :--- |
| **ISP drops mid-stream** | Continuous end-to-end probe/ACK monitoring switches Tier 1 packets to the surviving ISP; Linux relay keeps the upstream Castr session continuous. |
| **Flapping ISP bounces stream** | Hysteresis delay requires sustained healthy probes before switching back to a recovered Primary ISP. |
| **Near-4K bitrate exceeds single backup link** | Verify per-ISP upload headroom during baseline testing; lower target bitrate or pause non-essential secondary load if a single ISP must carry full load alone. |
| **Dante audio stutters or drifts** | Hard-exclude Dante interfaces/subnets from packet interception and keep DVS on its local LAN/VLAN adapter. |
| **Cloud egress / quota overrun** | Prefer low-cost/generous egress regions (such as OCI Free Tier where available or carefully budgeted EC2) and avoid 2x packet duplication during steady-state multi-hour runs. |
| **Shared regional infrastructure bleed** | Monitor end-to-end RTT/loss to the relay rather than relying solely on local NIC link-up state. |
