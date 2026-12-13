#!/usr/bin/env bash
# «Связь» node installer for a fresh Ubuntu/Debian VPS.
#
#   curl -fsSL https://<узел>/install.sh | sudo bash
#   # or, from a checkout:
#   sudo SVYAZ_RELEASE_URL=https://example.org/releases ./deploy/install.sh
#
# Non-interactive install (CI, Ansible, a plain pipe) never blocks: pass the
# public address in `SVYAZ_PUBLIC_URL` and everything else through the
# `SVYAZ_*` variables below.
#
#   sudo SVYAZ_PUBLIC_URL=https://chat.example.com ./deploy/install.sh
#
# What it does, in order:
#   1. detects the CPU architecture (x86_64 / aarch64) and downloads the release
#      binary (bare files named `svyaz-server-linux-<arch>`, see below),
#   1b. when the release also ships `svyaz-web-dist.tar.gz`, unpacks the browser
#      client into /opt/svyaz/web (a binary-only release still installs),
#   2. creates the `svyaz` system user and `/var/lib/svyaz`,
#   3. resolves the public address (interactive prompt on a TTY),
#   4. writes `/etc/svyaz/server.env`, installs and starts the systemd unit,
#   5. prints the first-run `svyaz-node://setup?...` link with a QR code.
#
# The node keeps everything in `/var/lib/svyaz` (SQLite, node key, relay
# buffer). Back that directory up; it is the whole server.

set -euo pipefail

# Release assets expected at `<SVYAZ_RELEASE_URL>/<asset>` (GitHub Releases
# "latest download" by default). These names are the contract with
# `.github/workflows/release-server.yml`:
#   svyaz-server-linux-x86_64     (x86_64-unknown-linux-musl, bare executable)
#   svyaz-server-linux-aarch64    (aarch64-unknown-linux-musl, bare executable)
#   svyaz-web-dist.tar.gz         optional PWA bundle (`pnpm build:web`)
#   SHA256SUMS.txt                checksums of the three above
RELEASE_URL="${SVYAZ_RELEASE_URL:-https://github.com/svyaz-node/svyaz-node/releases/latest/download}"
NODE_NAME="${SVYAZ_NODE_NAME:-Узел Связь}"
REGISTRATION_MODE="${SVYAZ_REGISTRATION_MODE:-invite_only}"
HTTP_PORT="${SVYAZ_PORT:-8443}"
PUBLIC_URL="${SVYAZ_PUBLIC_URL:-}"
DATA_DIR="/var/lib/svyaz"
OPT_DIR="/opt/svyaz"
ENV_FILE="/etc/svyaz/server.env"
UNIT_FILE="/etc/systemd/system/svyaz-server.service"
BINARY="${OPT_DIR}/svyaz-server"
WEB_DIR="${OPT_DIR}/web"
WEB_ASSET="svyaz-web-dist.tar.gz"
WEB_INSTALLED=0

say() { printf '%s\n' "$*"; }
die() { printf 'Ошибка: %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "запустите через sudo"

# --- 1. architecture and binary --------------------------------------------
case "$(uname -m)" in
  x86_64 | amd64) ARCH="x86_64" ;;
  aarch64 | arm64) ARCH="aarch64" ;;
  *) die "неизвестная архитектура $(uname -m): нужна x86_64 или aarch64" ;;
esac
ASSET="svyaz-server-linux-${ARCH}"

command -v curl >/dev/null 2>&1 || die "нужен curl (apt-get install -y curl)"

say "Скачиваю svyaz-server для ${ARCH}…"
install -d -m 0755 "${OPT_DIR}"
TMP_DIR="$(mktemp -d)"
TMP_BIN="${TMP_DIR}/${ASSET}"
trap 'rm -rf "${TMP_DIR}"' EXIT
curl -fL --retry 3 --retry-delay 2 -o "${TMP_BIN}" "${RELEASE_URL}/${ASSET}" \
  || die "не удалось скачать ${RELEASE_URL}/${ASSET} (проверьте SVYAZ_RELEASE_URL)"
install -m 0755 "${TMP_BIN}" "${BINARY}"

# --- 1b. browser client (PWA, optional) -------------------------------------
# The node is fully usable without the web UI (it keeps serving the API and the
# mobile/desktop clients), so a missing asset is not an error: an older or
# minimal release still installs. When the tarball is there, the service gets
# `SVYAZ_WEB_DIR` and the node serves the messenger in a browser as well.
WEB_ARCHIVE="${TMP_DIR}/${WEB_ASSET}"
if curl -fsSL --retry 2 --retry-delay 2 -o "${WEB_ARCHIVE}" \
     "${RELEASE_URL}/${WEB_ASSET}" 2>/dev/null \
   && tar -tzf "${WEB_ARCHIVE}" >/dev/null 2>&1; then
  rm -rf "${WEB_DIR}"
  install -d -m 0755 "${WEB_DIR}"
  tar -xzf "${WEB_ARCHIVE}" -C "${WEB_DIR}"
  WEB_INSTALLED=1
  say "Веб-клиент (PWA): ${WEB_DIR}"
else
  say "В релизе нет веб-клиента — узел будет отдавать только API."
fi

# --- 1c. checksums (only when the release publishes them) --------------------
# `SHA256SUMS.txt` is written by the release workflow. An older release without
# it still installs; a published checksum that does not match aborts the run.
if curl -fsSL --retry 2 -o "${TMP_DIR}/SHA256SUMS.txt" \
     "${RELEASE_URL}/SHA256SUMS.txt" 2>/dev/null; then
  ( cd "${TMP_DIR}" && sha256sum -c --ignore-missing SHA256SUMS.txt ) \
    || die "контрольная сумма не совпала — скачивание повреждено, повторите"
fi

# --- 2. user and directories ------------------------------------------------
if ! id svyaz >/dev/null 2>&1; then
  useradd --system --create-home --home-dir "${DATA_DIR}" --shell /usr/sbin/nologin svyaz
fi
install -d -m 0755 -o svyaz -g svyaz "${DATA_DIR}"
install -d -m 0755 "${OPT_DIR}" /etc/svyaz

# --- 3. public address ------------------------------------------------------
# A re-run keeps the operator's previous choice; an explicit environment value
# always wins. Only an interactive terminal is asked, so `curl | sudo bash`
# stays unattended and the printed banner explains how to fix a wrong address.
normalize_url() {
  local raw="$1"
  raw="$(printf '%s' "$raw" | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//')"
  [ -z "$raw" ] && return 0
  raw="${raw%/}"
  case "$raw" in
    http://* | https://*) printf '%s' "$raw" ;;
    *) printf 'https://%s' "$raw" ;;
  esac
}

detect_external_ip() {
  curl -fsS --max-time 5 https://api.ipify.org 2>/dev/null \
    || curl -fsS --max-time 5 https://ifconfig.me/ip 2>/dev/null \
    || true
}

if [ -f "${ENV_FILE}" ]; then
  EXISTING_PORT="$(sed -n -e 's/^SVYAZ_PORT=//p' -e 's/^MESSENGER_PORT=//p' "${ENV_FILE}" | tail -n 1 | tr -d '"')"
  [ -n "${EXISTING_PORT}" ] && HTTP_PORT="${EXISTING_PORT}"
  if [ -z "${PUBLIC_URL}" ]; then
    PUBLIC_URL="$(sed -n 's/^SVYAZ_PUBLIC_URL=//p' "${ENV_FILE}" | tail -n 1 | tr -d '"')"
  fi
fi

if [ -z "${PUBLIC_URL}" ] && [ -t 0 ]; then
  EXT_IP="$(detect_external_ip | tr -d '[:space:]')"
  DEFAULT_URL=""
  [ -n "${EXT_IP}" ] && DEFAULT_URL="http://${EXT_IP}:${HTTP_PORT}"
  say ""
  say "Публичный адрес узла (домен или URL), например https://chat.example.com."
  if [ -n "${DEFAULT_URL}" ]; then
    printf 'Адрес [%s]: ' "${DEFAULT_URL}"
  else
    printf 'Адрес (Enter — определить автоматически): '
  fi
  read -r ANSWER || ANSWER=""
  [ -z "${ANSWER}" ] && ANSWER="${DEFAULT_URL}"
  PUBLIC_URL="${ANSWER}"
fi
PUBLIC_URL="$(normalize_url "${PUBLIC_URL}")"

# --- 4. environment and systemd unit ---------------------------------------
# `set_env_var` rewrites one key in place, keeping the file's owner/mode (a
# re-run must add a freshly entered public URL without losing the rest).
set_env_var() {
  local file="$1" key="$2" value="$3" tmp
  tmp="$(mktemp)"
  grep -v "^${key}=" "${file}" >"${tmp}" 2>/dev/null || true
  printf '%s="%s"\n' "${key}" "${value}" >>"${tmp}"
  cat "${tmp}" >"${file}"
  rm -f "${tmp}"
}

if [ ! -f "${ENV_FILE}" ]; then
  {
    cat <<EOF
# «Связь» node configuration. Keep this file private (0640 root:svyaz).
SVYAZ_BIND=0.0.0.0
SVYAZ_PORT=${HTTP_PORT}
SVYAZ_DATA_DIR=${DATA_DIR}
SVYAZ_NODE_NAME="${NODE_NAME}"
SVYAZ_REGISTRATION_MODE=${REGISTRATION_MODE}
SVYAZ_ANNOUNCEMENTS_ENABLED=1
EOF
    if [ -n "${PUBLIC_URL}" ]; then
      printf 'SVYAZ_PUBLIC_URL="%s"\n' "${PUBLIC_URL}"
    fi
    if [ "${WEB_INSTALLED}" = "1" ]; then
      printf 'SVYAZ_WEB_DIR=%s\n' "${WEB_DIR}"
    fi
    printf 'RUST_LOG=info\n'
  } >"${ENV_FILE}"
  chown root:svyaz "${ENV_FILE}"
  chmod 0640 "${ENV_FILE}"
else
  # Existing install: only persist a public URL that is still missing/entered
  # now, and enable the web UI when this run actually installed it. Everything
  # else in the operator's file stays untouched.
  if [ -n "${PUBLIC_URL}" ]; then
    set_env_var "${ENV_FILE}" SVYAZ_PUBLIC_URL "${PUBLIC_URL}"
  fi
  if [ "${WEB_INSTALLED}" = "1" ]; then
    set_env_var "${ENV_FILE}" SVYAZ_WEB_DIR "${WEB_DIR}"
  fi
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
# prints the link plus the QR code. The environment is passed explicitly: the
# subcommand does not read `EnvironmentFile`, and the link must use the same
# port and public address as the service. It runs as `svyaz` so SQLite files
# keep the right owner.
SETUP_ENV=(
  "SVYAZ_BIND=0.0.0.0"
  "SVYAZ_PORT=${HTTP_PORT}"
  "SVYAZ_DATA_DIR=${DATA_DIR}"
  "SVYAZ_NODE_NAME=${NODE_NAME}"
)
[ -n "${PUBLIC_URL}" ] && SETUP_ENV+=("SVYAZ_PUBLIC_URL=${PUBLIC_URL}")

say ""
if command -v runuser >/dev/null 2>&1; then
  runuser -u svyaz -- env "${SETUP_ENV[@]}" "${BINARY}" \
    --data-dir "${DATA_DIR}" --print-setup
else
  sudo -u svyaz env "${SETUP_ENV[@]}" "${BINARY}" \
    --data-dir "${DATA_DIR}" --print-setup
fi

say ""
say "Порты: ${HTTP_PORT}/tcp (HTTP), 3578/udp и 3579/udp (звонки)."
if [ "${WEB_INSTALLED}" = "1" ]; then
  say "Веб-версия: https://<ваш адрес>/ (PWA в ${WEB_DIR})."
else
  say "Веб-версия не установлена: узел отдаёт только API и подключения клиентов."
fi
say "Откройте их в фаерволе провайдера и на сервере, например:"
say "  ufw allow ${HTTP_PORT}/tcp && ufw allow 3578/udp && ufw allow 3579/udp"
say ""
say "Автобэкапы, мониторинг VPS и Админ-пак — наш Boosty: https://boosty.to/svyaz"
