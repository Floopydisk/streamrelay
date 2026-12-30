# stream-bond (`stream-relay`)

Self-hosted, zero-restart Dual-ISP broadcast stream steering and bonding relay written in **Rust**.

Designed for routing live broadcast streams from a **Windows** workstation (e.g. Alienware Aurora R16 running **vMix**, **OBS Studio**, **Mixlr**, and **SAM Broadcaster**) across independent ISPs (**Lifi** and **Platinum Index**, plus any hot-added adapters) to a terminal-only **Amazon Linux** cloud relay (AWS EC2 / Oracle Cloud Free Tier), which reorders/deduplicates frames and forwards a single continuous stream to **Castr** and dedicated radio/audio endpoints — while strictly isolating **Dante Virtual Soundcard (DVS)** on its local LAN/VLAN path.

## Workspace Layout

- `crates/proto` — Wire header framing (`SBND` magic, version, flags, traffic tier, stream ID, WAN ID, sequence number, timestamp, CRC32 integrity), probe payloads, and bounded out-of-order reassembly & duplicate suppression (`ReorderBuffer`).
- `crates/steering` — OS-agnostic end-to-end probe tracker (EWMA RTT, RFC 3550 jitter, sliding-window loss, bitrate), failover & anti-flapping hysteresis policy (`SteeringPolicy`), and strict Tier 1 / Tier 2 priority steering queue (`PrioritySteeringQueue`).
- `crates/win-agent` — Windows agent binary (`stream-bond-agent`) with native **Slint** studio control console, zero-restart `ArcSwap` + `notify` hot-reload config watcher, live Windows PID discovery, dynamic per-WAN UDP socket binding, and mandatory Dante/LAN exclusion guards.
- `crates/linux-relay` — Terminal-only Amazon Linux relay daemon (`stream-bond-relay`) with multi-path UDP ingress, probe ACK responder, per-stream reorder aggregator, and persistent UDP/SRT + TCP/RTMP outbound forwarders.
- `deploy/amazon-linux/setup-relay.sh` — Single idempotent bootstrap script for Amazon Linux 2 / 2023 (`dnf`/`yum`, `rustup`, release build, `streambond` service user, `/etc/stream-bond/relay.toml`, sysctl UDP buffer tuning, and `systemd` unit).

## Quick Start

### 1. Deploy the Amazon Linux Cloud Relay (EC2 / OCI)
```bash
sudo bash deploy/amazon-linux/setup-relay.sh
```
Edit `/etc/stream-bond/relay.toml` with your Castr SRT/RTMP ingest targets, open inbound UDP `41000` in your Security Group / Security List, and restart the service:
```bash
sudo systemctl restart stream-bond-relay.service
journalctl -u stream-bond-relay.service -f
```

### 2. Build & Install the Windows Agent (Single-EXE Standalone Installer)
Build a self-contained, zero-dependency Windows x64 installer (`dist\StreamBond-Setup-0.1.0-x64.exe`) linked with static CRT (`+crt-static`, no VC++ Redistributable required):
```powershell
powershell -ExecutionPolicy Bypass -File deploy\windows\build-installer.ps1
```
Copy `dist\StreamBond-Setup-0.1.0-x64.exe` to your target Windows workstation (e.g., Alienware Aurora R16) and double-click to run the Stream.Bond Setup wizard — or install silently:
```powershell
.\StreamBond-Setup-0.1.0-x64.exe --silent
```
The installer installs `stream-bond-agent.exe` to `%LOCALAPPDATA%\Programs\StreamBond`, seeds a writable config at `%APPDATA%\StreamBond\win-agent.toml` (preserving existing config on upgrades), creates Desktop & Start Menu shortcuts, and registers an uninstaller in Windows Installed Apps.

To run directly from source during development:
```powershell
cargo run --release -p win-agent -- --config config/win-agent.toml
```
All changes made in the Slint UI or saved directly to `win-agent.toml` (adding/removing/enabling WAN links, changing Primary/Secondary ISP assignments, toggling per-app tunneling, or switching between Split / Failover / Burst steering modes) apply **live without restarting** the agent or interrupting active streams.

### 3. Preview the Slint UI Standalone
```powershell
slint-viewer --auto-reload crates/win-agent/ui/main.slint
```
