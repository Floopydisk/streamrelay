#!/usr/bin/env bash
# Single idempotent setup script for deploying stream-bond cloud relay on Amazon Linux (EC2 / OCI)
set -euo pipefail

SERVICE_USER="streambond"
INSTALL_BIN="/usr/local/bin/stream-bond-relay"
CONFIG_DIR="/etc/stream-bond"
CONFIG_FILE="${CONFIG_DIR}/relay.toml"
UNIT_FILE="/etc/systemd/system/stream-bond-relay.service"
UDP_INGRESS_PORT="${STREAM_BOND_PORT:-41000}"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"

echo "==> [stream-bond] Bootstrapping Amazon Linux Cloud Relay..."

if [[ "${EUID}" -ne 0 ]]; then
  echo "Please run this script as root (e.g. sudo bash deploy/amazon-linux/setup-relay.sh)." >&2
  exit 1
fi

# 1. Detect package manager (dnf on Amazon Linux 2023 / yum on Amazon Linux 2) and install build deps
if command -v dnf >/dev/null 2>&1; then
  PKG_MGR="dnf"
elif command -v yum >/dev/null 2>&1; then
  PKG_MGR="yum"
else
  echo "Unsupported host: neither dnf nor yum found." >&2
  exit 1
fi

echo "==> Installing base system dependencies via ${PKG_MGR}..."
"${PKG_MGR}" install -y gcc make pkgconfig openssl-devel curl git

# 2. Install Rust toolchain via rustup if cargo is missing
if ! command -v cargo >/dev/null 2>&1; then
  if [[ -f "${HOME}/.cargo/env" ]]; then
    # shellcheck disable=SC1091
    source "${HOME}/.cargo/env"
  fi
fi

if ! command -v cargo >/dev/null 2>&1; then
  echo "==> Installing Rust toolchain (rustup)..."
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
  # shellcheck disable=SC1091
  source "${HOME}/.cargo/env"
fi

echo "==> Using Rust toolchain: $(rustc --version)"

# 3. Build linux-relay in --release mode
echo "==> Building linux-relay (--release)..."
pushd "${REPO_ROOT}" >/dev/null
cargo build --release -p linux-relay
install -m 0755 "target/release/stream-bond-relay" "${INSTALL_BIN}"
popd >/dev/null

# 4. Create dedicated service user & configuration (preserving existing config if present)
if ! id -u "${SERVICE_USER}" >/dev/null 2>&1; then
  echo "==> Creating system user '${SERVICE_USER}'..."
  useradd --system --no-create-home --shell /sbin/nologin "${SERVICE_USER}"
fi

mkdir -p "${CONFIG_DIR}"
if [[ ! -f "${CONFIG_FILE}" ]]; then
  echo "==> Installing default relay config at ${CONFIG_FILE}..."
  install -m 0640 "${REPO_ROOT}/config/linux-relay.toml" "${CONFIG_FILE}"
  chown root:"${SERVICE_USER}" "${CONFIG_FILE}"
else
  echo "==> Keeping existing configuration at ${CONFIG_FILE}."
fi

# Validate config before activating service
"${INSTALL_BIN}" --config "${CONFIG_FILE}" --validate-config

# 5. Raise kernel UDP socket buffer limits for near-4K video bursts
cat >/etc/sysctl.d/99-stream-bond.conf <<'EOF'
net.core.rmem_max = 16777216
net.core.wmem_max = 16777216
net.core.rmem_default = 4194304
net.core.wmem_default = 4194304
EOF
sysctl --system >/dev/null || true

# 6. Install systemd unit
echo "==> Writing systemd service unit ${UNIT_FILE}..."
cat >"${UNIT_FILE}" <<EOF
[Unit]
Description=stream-bond Dual-ISP Multi-Path Cloud Relay
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=${SERVICE_USER}
Group=${SERVICE_USER}
ExecStart=${INSTALL_BIN} --config ${CONFIG_FILE}
Restart=always
RestartSec=2
LimitNOFILE=65535
Environment=RUST_LOG=info

# Service hardening
NoNewPrivileges=true
ProtectSystem=strict
ProtectHome=true
PrivateTmp=true
ReadOnlyPaths=${CONFIG_DIR}

[Install]
WantedBy=multi-user.target
EOF

# 7. Enable & start service
echo "==> Enabling and starting stream-bond-relay.service..."
systemctl daemon-reload
systemctl enable stream-bond-relay.service
systemctl restart stream-bond-relay.service
systemctl --no-pager --full status stream-bond-relay.service || true

echo ""
echo "========================================================================"
echo " stream-bond Cloud Relay is installed and running!"
echo "========================================================================"
echo " Config file : ${CONFIG_FILE}"
echo " Service logs: journalctl -u stream-bond-relay.service -f"
echo ""
echo " IMPORTANT — Firewall / Cloud Security Group Checklist:"
echo "  1. AWS EC2 Security Group / OCI Security List:"
echo "     Allow Inbound UDP port ${UDP_INGRESS_PORT} from your Aurora R16 IPs"
echo "     (both Lifi and Platinum Index public egress IPs)."
echo "  2. If firewalld is active on this host, run:"
echo "     sudo firewall-cmd --permanent --add-port=${UDP_INGRESS_PORT}/udp && sudo firewall-cmd --reload"
echo "  3. Edit ${CONFIG_FILE} to set your Castr SRT/RTMP target addresses,"
echo "     then run: sudo systemctl restart stream-bond-relay.service"
echo "========================================================================"
