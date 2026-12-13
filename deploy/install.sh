#!/usr/bin/env bash
# «Связь» node installer for a fresh Ubuntu/Debian VPS.
#
#   curl -fsSL https://<узел>/install.sh | sudo bash
#   # or, from a checkout:
#   sudo SVYAZ_RELEASE_URL=https://example.org/releases ./deploy/install.sh
#
# What it does, in order:
#   1. detects the CPU architecture (x86_64 / aarch64),
#   2. downloads the `svyaz-server` release binary,
#   3. creates the `svyaz` system user and `/var/lib/svyaz`,
#   4. installs and starts the systemd unit,
#   5. prints the first-run `svyaz-node://setup?...` link with a QR code.
#
# The node keeps everything in `/var/lib/svyaz` (SQLite, node key, relay
# buffer). Back that directory up; it is the whole server.

set -euo pipefail

RELEASE_URL="${SVYAZ_RELEASE_URL:-https://github.com/svyaz-node/svyaz-node/releases/latest/download}"
NODE_NAME="${SVYAZ_NODE_NAME:-Узел Связь}"
REGISTRATION_MODE="${SVYAZ_REGISTRATION_MODE:-invite_only}"
HTTP_PORT="${SVYAZ_PORT:-8443}"
DATA_DIR="/var/lib/svyaz"
OPT_DIR="/opt/svyaz"
ENV_FILE="/etc/svyaz/server.env"
UNIT_FILE="/etc/systemd/system/svyaz-server.service"
BINARY="${OPT_DIR}/svyaz-server"

say() { printf '%s\n' "$*"; }
die() { printf 'Ошибка: %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "запустите через sudo"

# --- 1. architecture --------------------------------------------------------
case "$(uname -m)" in
  x86_64 | amd64) ARCH="x86_64" ;;
  aarch64 | arm64) ARCH="aarch64" ;;
  *) die "неизвестная архитектура $(uname -m): нужна x86_64 или aarch64" ;;
esac
ASSET="svyaz-server-linux-${ARCH}"

# --- 2. binary --------------------------------------------------------------
command -v curl >/dev/null 2>&1 || die "нужен curl (apt-get install -y curl)"

say "Скачиваю svyaz-server для ${ARCH}…"
install -d -m 0755 "${OPT_DIR}"
TMP_BIN="$(mktemp)"
trap 'rm -f "${TMP_BIN}"' EXIT
curl -fL --retry 3 --retry-delay 2 -o "${TMP_BIN}" "${RELEASE_URL}/${ASSET}" \
  || die "не удалось скачать ${RELEASE_URL}/${ASSET} (проверьте SVYAZ_RELEASE_URL)"
install -m 0755 "${TMP_BIN}" "${BINARY}"

# --- 3. user and directories ------------------------------------------------
if ! id svyaz >/dev/null 2>&1; then
  useradd --system --create-home --home-dir "${DATA_DIR}" --shell /usr/sbin/nologin svyaz
fi
install -d -m 0755 -o svyaz -g svyaz "${DATA_DIR}"
install -d -m 0755 "${OPT_DIR}" /etc/svyaz

# --- 4. environment and systemd unit ---------------------------------------
if [ ! -f "${ENV_FILE}" ]; then
  cat >"${ENV_FILE}" <<EOF
# «Связь» node configuration. Keep this file private (0640 root:svyaz).
MESSENGER_BIND=0.0.0.0
MESSENGER_PORT=${HTTP_PORT}
MESSENGER_DATA_DIR=${DATA_DIR}
SVYAZ_NODE_NAME="${NODE_NAME}"
SVYAZ_REGISTRATION_MODE=${REGISTRATION_MODE}
SVYAZ_ANNOUNCEMENTS_ENABLED=1
RUST_LOG=info
EOF
  chown root:svyaz "${ENV_FILE}"
  chmod 0640 "${ENV_FILE}"
fi

cat >"${UNIT_FILE}" <<EOF
[Unit]
Description=Svyaz node (messenger relay, built-in SFU/TURN)
Documentation=https://boosty.to/svyaz
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=svyaz
Group=svyaz
WorkingDirectory=${OPT_DIR}
ExecStart=${BINARY}
EnvironmentFile=-${ENV_FILE}
Restart=on-failure
RestartSec=2
MemoryMax=256M
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=${DATA_DIR}

[Install]
WantedBy=multi-user.target
EOF

systemctl daemon-reload
systemctl enable svyaz-server >/dev/null 2>&1 || true
systemctl restart svyaz-server

# Give the first start a moment to open the port before asking for the link.
for _ in $(seq 1 30); do
  if curl -fsS "http://127.0.0.1:${HTTP_PORT}/api/health" >/dev/null 2>&1; then
    break
  fi
  sleep 1
done

# --- 5. first-run link and QR ----------------------------------------------
# `--print-setup` reads the same data directory, rotates the one-time token and
# prints the link plus the QR code. Run it as `svyaz` so SQLite files keep the
# right owner.
say ""
if command -v runuser >/dev/null 2>&1; then
  runuser -u svyaz -- "${BINARY}" --data-dir "${DATA_DIR}" --print-setup
else
  sudo -u svyaz "${BINARY}" --data-dir "${DATA_DIR}" --print-setup
fi

say ""
say "Порты: ${HTTP_PORT}/tcp (HTTP), 3578/udp и 3579/udp (звонки)."
say "Откройте их в фаерволе провайдера и на сервере, например:"
say "  ufw allow ${HTTP_PORT}/tcp && ufw allow 3578/udp && ufw allow 3579/udp"
say ""
say "Автобэкапы, мониторинг VPS и Админ-пак — наш Boosty: https://boosty.to/svyaz"
