#!/usr/bin/env bash
# «Связь» node installer for a fresh Ubuntu/Debian VPS.
#
# One-shot, non-interactive friendly:
#
#   curl -fsSL https://raw.githubusercontent.com/Thes0ff/svyaz-node/main/install.sh \
#     | sudo bash -s -- --domain chat.example.com
#   curl -fsSL https://raw.githubusercontent.com/Thes0ff/svyaz-node/main/install.sh \
#     | sudo bash -s -- --ip 203.0.113.7
#
# Options:
#   --domain <fqdn>   node domain; enables automatic HTTPS and SVYAZ_PUBLIC_URL
#   --ip <ipv4>       external IPv4 (auto-detected through public services if omitted)
#   --auto-update / --no-auto-update  enable / disable nightly patch updates
#   --bridge          enable bridge mode (allowlist) in server.env
#   --version <tag>   release tag (default: latest from GitHub Releases)
#
# What it does:
#   1. detects x86_64/aarch64 and downloads svyaz-server + svyaz-web-dist.tar.gz
#      from GitHub Releases (verifying SHA256SUMS.txt when published),
#   2. creates the svyaznode user, /opt/svyaz-node, /var/lib/svyaz-node,
#      /etc/svyaz-node/server.env (0640 root:svyaznode),
#   3. configures the embedded SFU and TURN (keeping an existing TURN_SECRET on
#      re-runs) and writes the svyaz-node.service systemd unit,
#   4. opens ufw ports when ufw is active,
#   5. for --domain configures Caddy (or a separate Nginx site when Nginx is
#      already active) with automatic HTTPS and WebSocket/Range streaming,
#   6. starts the node, waits for /api/node/info and prints the svyaz-node://setup
#      link with a QR code.
#
# The node keeps everything in /var/lib/svyaz-node (SQLite, node key, relay
# buffer). Re-running the script updates the binary/web bundle and keeps data
# and the existing TURN_SECRET.

set -euo pipefail

# Single source of truth for the project repository and release assets.
# Forks override SVYAZ_REPO_URL (and optionally SVYAZ_RELEASE_URL).
REPO_URL="${SVYAZ_REPO_URL:-https://github.com/Thes0ff/svyaz-node}"
DEFAULT_BRANCH="${SVYAZ_REPO_BRANCH:-main}"
RELEASE_TAG="latest"
RELEASE_URL=""

NODE_NAME_INPUT="${SVYAZ_NODE_NAME:-}"
REGISTRATION_MODE_INPUT="${SVYAZ_REGISTRATION_MODE:-}"
HTTP_PORT_INPUT="${SVYAZ_PORT:-}"
PUBLIC_URL_INPUT="${SVYAZ_PUBLIC_URL:-}"
NODE_NAME="Узел Связь"
REGISTRATION_MODE="invite_only"
HTTP_PORT="8443"
PUBLIC_URL=""

DOMAIN=""
EXTERNAL_IP_ARG=""
BRIDGE=0
AUTO_UPDATE=keep

DATA_DIR="/var/lib/svyaz-node"
OPT_DIR="/opt/svyaz-node"
ENV_DIR="/etc/svyaz-node"
ENV_FILE="${ENV_DIR}/server.env"
SERVICE_NAME="svyaz-node"
UNIT_FILE="/etc/systemd/system/${SERVICE_NAME}.service"
UPDATER_BIN="/usr/local/bin/svyaz-update"
BINARY="${OPT_DIR}/svyaz-server"
WEB_DIR="${OPT_DIR}/web"
WEB_ASSET="svyaz-web-dist.tar.gz"
SYSTEM_USER="svyaznode"
SYSTEM_GROUP="svyaznode"
WEB_INSTALLED=0
TMP_DIR=""

say() { printf '%s\n' "$*"; }
warn() { printf 'Предупреждение: %s\n' "$*" >&2; }
die() { printf 'Ошибка: %s\n' "$*" >&2; exit 1; }

usage() {
  cat <<'EOF'
Использование: install.sh [--domain <fqdn>] [--ip <ipv4>] [--bridge] [--version <tag>]

  --domain <fqdn>   домен узла (авто-HTTPS, SVYAZ_PUBLIC_URL=https://<fqdn>)
  --ip <ipv4>       внешний IPv4 для SFU/TURN (иначе определяется автоматически)
  --auto-update     включить ночные обновления в пределах major.minor
  --no-auto-update  отключить ночные обновления
  --bridge          включить режим узла-моста (allowlist)
  --version <tag>   тег релиза GitHub (по умолчанию latest)
EOF
}

OPT_STAGE="" ENV_STAGE="" UNIT_STAGE=""
SWITCHING=0 WAS_ACTIVE=0
cleanup() {
  local stage i target staged failed=0
  if [ "${SWITCHING}" = 1 ]; then
    systemctl stop "${SERVICE_NAME}.service" >/dev/null 2>&1 || true
    for i in "${!TARGETS[@]}"; do
      target="${TARGETS[i]}" staged="${STAGED[i]}"
      # Each rename stays on the destination filesystem. A missing staged
      # path means the new version has already taken its place.
      if [ ! -e "${staged}" ]; then
        mv -T "${target}" "${staged}" || failed=1
      fi
      if [ -e "${staged}.old" ] || [ -L "${staged}.old" ]; then
        mv -T "${staged}.old" "${target}" || failed=1
      fi
    done
    systemctl daemon-reload || failed=1
    if [ "${WAS_ACTIVE}" = 1 ]; then
      systemctl start "${SERVICE_NAME}.service" || failed=1
    fi
  fi
  if [ "${failed}" = 1 ]; then
    warn "Откат не завершён, оставлены каталоги ${OPT_STAGE} ${ENV_STAGE} ${UNIT_STAGE}"
    return 1
  fi
  for stage in "${TMP_DIR}" "${OPT_STAGE}" "${ENV_STAGE}" "${UNIT_STAGE}"; do
    if [ -n "${stage}" ]; then rm -rf -- "${stage}"; fi
  done
}
trap 'cleanup 9>&-' EXIT

[ "$(id -u)" -eq 0 ] || die "запустите через sudo"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --domain)
      [ "$#" -ge 2 ] || die "--domain требует значение: --domain chat.example.com"
      DOMAIN="$2"
      shift 2
      ;;
    --domain=*)
      DOMAIN="${1#*=}"
      shift
      ;;
    --ip)
      [ "$#" -ge 2 ] || die "--ip требует значение: --ip 203.0.113.7"
      EXTERNAL_IP_ARG="$2"
      shift 2
      ;;
    --ip=*)
      EXTERNAL_IP_ARG="${1#*=}"
      shift
      ;;
    --auto-update) AUTO_UPDATE=yes; shift ;;
    --no-auto-update) AUTO_UPDATE=no; shift ;;
    --bridge)
      BRIDGE=1
      shift
      ;;
    --version)
      [ "$#" -ge 2 ] || die "--version требует значение: --version v0.6.2"
      RELEASE_TAG="$2"
      shift 2
      ;;
    --version=*)
      RELEASE_TAG="${1#*=}"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      die "неизвестный аргумент '$1' (см. --help)"
      ;;
  esac
done

exec 9>/run/svyaz-update.lock
flock -n 9 || die "Уже выполняется установка или обновление"
# Bash retains the lock on a saved close-on-exec descriptor for this block.
{
if [[ $AUTO_UPDATE == keep && -t 0 ]]; then
  read -r -p "Включить ночные обновления узла? [Y/n] " answer || answer=keep
  case "$answer" in
    ""|[yY]|yes|[дД]|да) AUTO_UPDATE=yes ;;
    [nN]|no|[нН]|нет) AUTO_UPDATE=no ;;
  esac
fi
if ! command -v python3 >/dev/null; then
  apt-get update -y
  apt-get install -y python3
fi

normalize_host() {
  local raw="$1"
  raw="$(printf '%s' "$raw" | sed -E 's/^[[:space:]]+//; s/[[:space:]]+$//; s#^[Hh][Tt][Tt][Pp][Ss]?://##; s#/+$##; s#/.*$##')"
  printf '%s' "$raw"
}

is_ipv4() {
  local ip="$1" octet
  [[ "${ip}" =~ ^([0-9]{1,3}\.){3}[0-9]{1,3}$ ]] || return 1
  local IFS='.'
  for octet in ${ip}; do
    [ "${octet}" -ge 0 ] 2>/dev/null && [ "${octet}" -le 255 ] || return 1
  done
  return 0
}

is_domain() {
  local host="$1"
  [ "${#host}" -le 253 ] || return 1
  [[ "${host}" =~ ^[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?(\.[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?)+$ ]]
}

if [ -n "${DOMAIN}" ]; then
  DOMAIN="$(normalize_host "${DOMAIN}")"
  is_domain "${DOMAIN}" || die "некорректный домен '${DOMAIN}'"
  DOMAIN="$(printf '%s' "${DOMAIN}" | tr '[:upper:]' '[:lower:]')"
fi

if [ -n "${EXTERNAL_IP_ARG}" ]; then
  EXTERNAL_IP_ARG="$(normalize_host "${EXTERNAL_IP_ARG}")"
  is_ipv4 "${EXTERNAL_IP_ARG}" || die "некорректный IPv4 '${EXTERNAL_IP_ARG}'"
fi

# --- release URL -------------------------------------------------------------
if [ -n "${SVYAZ_RELEASE_URL:-}" ]; then
  RELEASE_URL="${SVYAZ_RELEASE_URL}"
elif [ "${RELEASE_TAG}" = "latest" ] || [ -z "${RELEASE_TAG}" ]; then
  RELEASE_URL="${REPO_URL}/releases/latest/download"
else
  tag="${RELEASE_TAG#v}"
  RELEASE_TAG="v${tag}"
  RELEASE_URL="${REPO_URL}/releases/download/${RELEASE_TAG}"
fi

say "Репозиторий: ${REPO_URL}"
say "Релиз: ${RELEASE_URL}"

# --- 1. architecture and binary --------------------------------------------
case "$(uname -m)" in
  x86_64 | amd64) ARCH="x86_64" ;;
  aarch64 | arm64) ARCH="aarch64" ;;
  *) die "неизвестная архитектура $(uname -m): нужна x86_64 или aarch64" ;;
esac
ASSET="svyaz-server-linux-${ARCH}"

command -v curl >/dev/null 2>&1 || die "нужен curl (apt-get install -y curl)"
command -v tar >/dev/null 2>&1 || die "нужен tar (apt-get install -y tar)"
command -v sha256sum >/dev/null 2>&1 || die "нужен sha256sum (пакет coreutils)"

TMP_DIR="$(mktemp -d)"
TMP_BIN="${TMP_DIR}/${ASSET}"
TMP_WEB="${TMP_DIR}/${WEB_ASSET}"

say "Скачиваю svyaz-server для ${ARCH}…"
curl -fL --retry 3 --retry-delay 2 -o "${TMP_BIN}" "${RELEASE_URL}/${ASSET}" \
  || die "не удалось скачать ${RELEASE_URL}/${ASSET} (проверьте тег --version)"

WEB_DOWNLOADED=0
if curl -fsSL --retry 2 --retry-delay 2 -o "${TMP_WEB}" \
     "${RELEASE_URL}/${WEB_ASSET}" 2>/dev/null; then
  WEB_DOWNLOADED=1
else
  say "В релизе нет веб-клиента — узел будет отдавать только API."
fi

# Bootstrap old installations over HTTPS. Once a verifier is installed,
# re-running install.sh must not silently bypass its trust anchor.
if [[ -x $BINARY ]] && [[ $("$BINARY" --help) == *release-verify* ]]; then
  for sums in SHA256SUMS.txt SHA256SUMS.txt.sig; do
    curl -fsSL --retry 2 -o "$TMP_DIR/$sums" "$RELEASE_URL/$sums"
  done
  "$BINARY" release-verify --file "$TMP_DIR/SHA256SUMS.txt" --sig "$TMP_DIR/SHA256SUMS.txt.sig"
  (
    cd "$TMP_DIR"
    for file in "$ASSET" "$WEB_ASSET"; do
      if [[ $file == "$WEB_ASSET" && $WEB_DOWNLOADED == 0 ]]; then continue; fi
      awk -v file="$file" '$2 == file {print; n++} END {exit n!=1}' SHA256SUMS.txt | sha256sum -c -
    done
  )
elif curl -fsSL --retry 2 -o "${TMP_DIR}/SHA256SUMS.txt" \
     "${RELEASE_URL}/SHA256SUMS.txt" 2>/dev/null; then
  ( cd "${TMP_DIR}" && sha256sum -c --ignore-missing SHA256SUMS.txt ) \
    || die "контрольная сумма не совпала — скачивание повреждено, повторите"
fi

# --- 2. prepare release before taking the node offline -----------------------
install -d -m 0755 "${OPT_DIR}"
OPT_STAGE="$(mktemp -d "${OPT_DIR}/.update.XXXXXX")"
install -m 0755 "${TMP_BIN}" "${OPT_STAGE}/server"
[ -s "${OPT_STAGE}/server" ] || die "пустой файл сервера"
if [ "${WEB_DOWNLOADED}" = "1" ]; then
  install -d -m 0755 "${OPT_STAGE}/web"
  tar -xzf "${TMP_WEB}" -C "${OPT_STAGE}/web"
  [ -s "${OPT_STAGE}/web/index.html" ] || die "в архиве нет index.html"
  WEB_INSTALLED=1
fi

# --- 3. existing env / public address / external IP --------------------------
read_env_value() {
  local key="$1" line=""
  [ -f "${ENV_FILE}" ] || return 0
  line="$(awk -v key="${key}" '$0 ~ "^[[:space:]]*" key "=" {value=$0} END {print value}' "${ENV_FILE}")"
  line="${line#*=}"
  line="${line#\"}"
  line="${line%\"}"
  line="${line#\'}"
  line="${line%\'}"
  printf '%s' "${line}"
}

set_env_var() {
  local file="$1" key="$2" value="$3" tmp
  tmp="$(mktemp "${ENV_STAGE}/edit.XXXXXX")"
  if [ -f "${file}" ]; then
    grep -v "^${key}=" "${file}" >"${tmp}" || [ "$?" -eq 1 ]
  fi
  if [[ "${value}" =~ [[:space:]] ]]; then
    printf '%s="%s"\n' "${key}" "${value}" >>"${tmp}"
  else
    printf '%s=%s\n' "${key}" "${value}" >>"${tmp}"
  fi
  cat "${tmp}" >"${file}"
  rm -f "${tmp}"
}

detect_external_ip() {
  local candidate
  for url in https://api.ipify.org https://ifconfig.me/ip https://icanhazip.com https://ident.me; do
    candidate="$(curl -fsS --max-time 5 "${url}" 2>/dev/null | tr -d '[:space:]' || true)"
    if is_ipv4 "${candidate}"; then
      printf '%s' "${candidate}"
      return 0
    fi
  done
  return 1
}

EXISTING_PORT="$(read_env_value SVYAZ_PORT)"
EXISTING_NODE_NAME="$(read_env_value SVYAZ_NODE_NAME)"
EXISTING_REGISTRATION="$(read_env_value SVYAZ_REGISTRATION_MODE)"
EXISTING_PUBLIC_URL="$(read_env_value SVYAZ_PUBLIC_URL)"
EXISTING_TURN_REALM="$(read_env_value TURN_REALM)"
EXISTING_TURN_SECRET="$(read_env_value TURN_SECRET)"
EXISTING_TURN_PUBLIC_IP="$(read_env_value TURN_PUBLIC_IP)"
EXISTING_SFU_PUBLIC_IP="$(read_env_value SFU_PUBLIC_IP)"

HTTP_PORT="${HTTP_PORT_INPUT:-${EXISTING_PORT:-8443}}"
NODE_NAME="${NODE_NAME_INPUT:-${EXISTING_NODE_NAME:-Узел Связь}}"
REGISTRATION_MODE="${REGISTRATION_MODE_INPUT:-${EXISTING_REGISTRATION:-invite_only}}"
PUBLIC_URL="${PUBLIC_URL_INPUT:-${EXISTING_PUBLIC_URL:-}}"
if [ "${SVYAZ_SSH_INSTALL:-}" = 1 ] && [ -z "${DOMAIN}" ]; then
  [ -n "${EXTERNAL_IP_ARG}" ] || die "Нужен публичный IPv4"
  DOMAIN="${EXTERNAL_IP_ARG}"
fi
if [ -n "${DOMAIN}" ]; then
  PUBLIC_URL="https://${DOMAIN}"
fi

EXTERNAL_IP="${EXTERNAL_IP_ARG:-${EXISTING_TURN_PUBLIC_IP:-${EXISTING_SFU_PUBLIC_IP:-}}}"
if [ -z "${EXTERNAL_IP}" ]; then
  EXTERNAL_IP="$(detect_external_ip || true)"
fi
[ -n "${EXTERNAL_IP}" ] || die "не удалось определить внешний IPv4 — передайте --ip <ipv4>"
say "Внешний IP для SFU/TURN: ${EXTERNAL_IP}"

TURN_SECRET="${EXISTING_TURN_SECRET}"
if [ -z "${TURN_SECRET}" ]; then
  if command -v openssl >/dev/null 2>&1; then
    TURN_SECRET="$(openssl rand -hex 24)"
  else
    TURN_SECRET="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
  fi
fi

TURN_REALM="${DOMAIN:-${EXISTING_TURN_REALM:-}}"
[ -n "${TURN_REALM}" ] || TURN_REALM="${EXTERNAL_IP}"

EXISTING_DATA_DIR="$(read_env_value SVYAZ_DATA_DIR)"
if [ -n "${EXISTING_DATA_DIR}" ]; then
  DATA_DIR="${EXISTING_DATA_DIR}"
  [[ "${DATA_DIR}" == /* && "${DATA_DIR}" != / && -d "${DATA_DIR}" ]] \
    || die "недоступен прежний каталог SVYAZ_DATA_DIR"
fi

# --- 4. user and directories ------------------------------------------------
if ! id "${SYSTEM_USER}" >/dev/null 2>&1; then
  useradd --system --create-home --home-dir "${DATA_DIR}" --shell /usr/sbin/nologin "${SYSTEM_USER}"
fi
install -d -m 0755 -o "${SYSTEM_USER}" -g "${SYSTEM_GROUP}" "${DATA_DIR}"
install -d -m 0755 "${OPT_DIR}" "${ENV_DIR}"

ENV_STAGE="$(mktemp -d "${ENV_DIR}/.update.XXXXXX")"
UNIT_STAGE="$(mktemp -d "$(dirname "${UNIT_FILE}")/.update.XXXXXX")"
if [ -f "${ENV_FILE}" ]; then
  cp "${ENV_FILE}" "${ENV_STAGE}/server.env"
fi
# --- 5. environment file and systemd unit ------------------------------------
if [ ! -f "${ENV_STAGE}/server.env" ]; then
  cat >"${ENV_STAGE}/server.env" <<EOF
# «Связь» node configuration. Keep this file private (0640 root:${SYSTEM_GROUP}).
EOF
fi

set_env_var "${ENV_STAGE}/server.env" SVYAZ_BIND "127.0.0.1"
set_env_var "${ENV_STAGE}/server.env" SVYAZ_PORT "${HTTP_PORT}"
set_env_var "${ENV_STAGE}/server.env" SVYAZ_DATA_DIR "${DATA_DIR}"
set_env_var "${ENV_STAGE}/server.env" SVYAZ_NODE_NAME "${NODE_NAME}"
set_env_var "${ENV_STAGE}/server.env" SVYAZ_REGISTRATION_MODE "${REGISTRATION_MODE}"
set_env_var "${ENV_STAGE}/server.env" SVYAZ_ANNOUNCEMENTS_ENABLED "1"
set_env_var "${ENV_STAGE}/server.env" SVYAZ_UPNP_ENABLED "0"
if [ -n "${PUBLIC_URL}" ]; then
  set_env_var "${ENV_STAGE}/server.env" SVYAZ_PUBLIC_URL "${PUBLIC_URL}"
fi
if [ "${WEB_INSTALLED}" = "1" ]; then
  set_env_var "${ENV_STAGE}/server.env" SVYAZ_WEB_DIR "${WEB_DIR}"
fi
if [ "${BRIDGE}" = "1" ]; then
  set_env_var "${ENV_STAGE}/server.env" SVYAZ_BRIDGE_ENABLED "1"
  set_env_var "${ENV_STAGE}/server.env" SVYAZ_BRIDGE_MODE "allowlist"
fi

set_env_var "${ENV_STAGE}/server.env" SFU_BIND_ADDR "0.0.0.0:3579"
set_env_var "${ENV_STAGE}/server.env" SFU_PUBLIC_IP "${EXTERNAL_IP}"
set_env_var "${ENV_STAGE}/server.env" TURN_ENABLED "1"
set_env_var "${ENV_STAGE}/server.env" TURN_BIND_ADDR "0.0.0.0:3578"
set_env_var "${ENV_STAGE}/server.env" TURN_PUBLIC_IP "${EXTERNAL_IP}"
set_env_var "${ENV_STAGE}/server.env" TURN_REALM "${TURN_REALM}"
set_env_var "${ENV_STAGE}/server.env" TURN_SECRET "${TURN_SECRET}"
set_env_var "${ENV_STAGE}/server.env" TURN_RELAY_PORT_MIN "49352"
set_env_var "${ENV_STAGE}/server.env" TURN_RELAY_PORT_MAX "49452"
if [ -z "$(read_env_value RUST_LOG)" ]; then
  set_env_var "${ENV_STAGE}/server.env" RUST_LOG "info"
fi

chown "root:${SYSTEM_GROUP}" "${ENV_STAGE}/server.env"
chmod 0640 "${ENV_STAGE}/server.env"

cat >"${UNIT_STAGE}/unit" <<EOF
[Unit]
Description=Svyaz node (messenger relay, built-in SFU/TURN)
Documentation=${REPO_URL}
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=${SYSTEM_USER}
Group=${SYSTEM_GROUP}
WorkingDirectory=${OPT_DIR}
ExecStart=${BINARY}
EnvironmentFile=${ENV_FILE}
Restart=on-failure
RestartSec=2
LimitNOFILE=65535
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths="${DATA_DIR//%/%%}"

[Install]
WantedBy=multi-user.target
EOF

# --- 6. firewall -------------------------------------------------------------
if command -v ufw >/dev/null 2>&1 && ufw status 2>/dev/null | grep -qi "Status: active"; then
  say "Открываю порты в ufw…"
  ufw allow 80/tcp >/dev/null || true
  ufw allow 443/tcp >/dev/null || true
  ufw allow 3578/udp >/dev/null || true
  ufw allow 3579/udp >/dev/null || true
  ufw allow 49352:49452/udp >/dev/null || true
fi

# --- 7. start the node and wait for /api/node/info ---------------------------
TARGETS=("${BINARY}" "${ENV_FILE}" "${UNIT_FILE}")
STAGED=("${OPT_STAGE}/server" "${ENV_STAGE}/server.env" "${UNIT_STAGE}/unit")
if [ "${WEB_INSTALLED}" = 1 ]; then
  TARGETS+=("${WEB_DIR}")
  STAGED+=("${OPT_STAGE}/web")
fi
if systemctl is-active --quiet "${SERVICE_NAME}.service"; then
  WAS_ACTIVE=1
fi
SWITCHING=1
if [ "${WAS_ACTIVE}" = 1 ] || [ -f "${UNIT_FILE}" ]; then
  systemctl stop "${SERVICE_NAME}.service"
fi
for i in "${!TARGETS[@]}"; do
  if [ -e "${TARGETS[i]}" ] || [ -L "${TARGETS[i]}" ]; then
    mv -T "${TARGETS[i]}" "${STAGED[i]}.old"
  fi
  mv -T "${STAGED[i]}" "${TARGETS[i]}"
done
systemctl daemon-reload
systemctl restart "${SERVICE_NAME}.service"

NODE_READY=0
for _ in $(seq 1 30); do
  if curl -fsS --max-time 3 "http://127.0.0.1:${HTTP_PORT}/api/node/info" >/dev/null 2>&1; then
    NODE_READY=1
    break
  fi
  sleep 1
done
if [ "${NODE_READY}" != "1" ]; then
  systemctl --no-pager status "${SERVICE_NAME}.service" >&2 || true
  die "узел не ответил на http://127.0.0.1:${HTTP_PORT}/api/node/info"
fi
SWITCHING=0
systemctl enable "${SERVICE_NAME}.service" >/dev/null 2>&1 || true

# Bundled for curl | bash, including installs pinned to older releases.
# deploy/test-update.sh checks these copies against deploy/svyaz-update*.
[[ -n ${TMP_DIR:-} ]] || TMP_DIR="$(mktemp -d)"
cat >"${TMP_DIR}/svyaz-update.sh" <<'SVYAZ_FILE_0'
#!/usr/bin/env bash
# Manual: sudo svyaz-update. Nightly: svyaz-update --auto.
set -euo pipefail

valid_version() { [[ $1 =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]]; }
newer() { [[ $1 != "$2" && $(printf '%s\n' "$1" "$2" | sort -V | tail -1) == "$1" ]]; }
same_branch() { [[ ${1%.*} == "${2%.*}" ]]; }
auto_update_disabled() { case ${1,,} in 0|false|no) return 0 ;; *) return 1 ;; esac; }
die() { echo "svyaz-update: $*" >&2; exit 1; }

# Never source server.env as root. Read only installer-style path/port values.
setting() {
  [[ -f $env_file ]] || return 0
  awk -v key="$1" 'index($0,key "=")==1 {v=substr($0,length(key)+2)}
    END {gsub(/^["\047]|["\047]$/, "", v); print v}' "$env_file"
}

download() {
  curl -q --proto '=https' --proto-redir '=https' -fsSL --retry 2 --max-time 180 -o "$2" "$1"
}

local_api() {
  local status
  status=$(curl -q --noproxy '*' -sS --max-time 1 -o "$tmp/response" -w '%{http_code}' \
    "http://127.0.0.1:$port/api/node/$1") || return 1
  [[ $status == 200 ]] || return 1
  python3 -I -c 'import json,sys
v=json.load(open(sys.argv[1]))[sys.argv[2]]
if sys.argv[2]=="active_calls" and (type(v)!=int or v<0): sys.exit(1)
print(v)' "$tmp/response" "$2"
}

check_idle() {
  local count
  count=$(local_api active-calls active_calls) || die "Не удалось проверить звонки, обновление отменено"
  if [[ $count != 0 ]]; then
    echo "Активных звонков: $count. Обновление отложено."
    exit 0
  fi
}

checksum() {
  awk -v asset="$1" '$2 == asset && NF == 2 {print $1; n++} END {exit n!=1}' SHA256SUMS.txt
}

verify_asset() {
  local digest
  digest=$(checksum "$1") || die "Нет однозначной контрольной суммы $1"
  [[ $digest =~ ^[0-9a-f]{64}$ ]] || die "Некорректный SHA256: $1"
  printf '%s  %s\n' "$digest" "$1" | sha256sum -c -
}

# Keep the backups if any recovery step fails. Never restart on partial restore.
rollback() {
  local suffix
  systemctl stop "$unit" || return 1
  if [[ -e $stage/old-server ]]; then
    mv -Tf "$stage/old-server" "$binary" || return 1
  fi
  if [[ ! -e $stage/web && -e $web ]]; then
    mv -T "$web" "$stage/web" || return 1
  fi
  if [[ -d $stage/old-web && ! -e $web ]]; then
    mv -T "$stage/old-web" "$web" || return 1
  fi
  if [[ $db_changed == 1 ]]; then
    for suffix in '' -wal -shm; do
      rm -f -- "$db$suffix" || return 1
      if [[ -f $stage/server.db$suffix ]]; then
        cp -a -- "$stage/server.db$suffix" "$db$suffix" || return 1
      fi
    done
  fi
  systemctl reset-failed "$unit" || true
  systemctl start "$unit"
}

cleanup() {
  trap '' INT TERM HUP
  cd /
  rm -rf -- "$tmp" || echo "Не удалось удалить $tmp" >&2
  if [[ $switching == 1 ]]; then
    echo "Откат обновления…" >&2
    rollback || { echo "Ошибка отката, сохранён $stage" >&2; exit 1; }
    if [[ $db_changed == 1 ]]; then printf '%s\n' "$latest" >"$failed_version_file"; fi
  fi
  if [[ -n $stage ]]; then rm -rf -- "$stage"; fi
}

switch_release() {
  local suffix deadline version
  switching=1
  systemctl stop "$unit"
  for suffix in '' -wal -shm; do
    [[ ! -L $db$suffix ]] || die "SQLite: недопустимая символьная ссылка"
    if [[ -e $db$suffix ]]; then cp -a -- "$db$suffix" "$stage/"; fi
  done
  [[ -f $stage/server.db ]] || die "Нет резервной копии server.db"
  mv -T "$binary" "$stage/old-server"
  if [[ -d $web ]]; then mv -T "$web" "$stage/old-web"; fi
  mv -T "$stage/server" "$binary"
  mv -T "$stage/web" "$web"
  db_changed=1
  systemctl start "$unit"
  deadline=$((SECONDS + 45))
  while (( SECONDS < deadline )); do
    if version=$(local_api info version 2>/dev/null) && [[ $version == "$latest" ]]; then
      switching=0
      rm -f -- "$failed_version_file"
      echo "Узел обновлён до v$latest"
      return 0
    fi
    sleep 0.5
  done
  die "Узел не подтвердил версию $latest за 45 секунд"
}

main() {
  [[ $EUID == 0 ]] || die "Запустите sudo svyaz-update"
  auto=0
  if [[ $# == 1 && $1 == --auto ]]; then auto=1
  elif [[ $# != 0 ]]; then die "Использование: svyaz-update [--auto]"; fi
  exec 9>/run/svyaz-update.lock
  flock -n 9 || die "Уже выполняется установка или обновление"
  update_locked 9>&-
}

update_locked() {
  command -v python3 >/dev/null || die "Установите python3"
  layout=svyaz-node unit=svyaz-node.service
  if [[ ! -x /opt/svyaz-node/svyaz-server ]]; then layout=svyaz unit=svyaz-server.service; fi
  opt=/opt/$layout env_file=/etc/$layout/server.env
  binary=$opt/svyaz-server
  port=$(setting SVYAZ_PORT)
  port=${port:-8443}
  data=$(setting SVYAZ_DATA_DIR)
  db=${data:-/var/lib/$layout}/server.db
  web=$(setting SVYAZ_WEB_DIR)
  web=${web:-$opt/web}
  auto_update=$(setting SVYAZ_AUTO_UPDATE)
  failed_version_file=/etc/$layout/failed-update-version
  if (( auto )) && auto_update_disabled "$auto_update"; then
    echo "Автообновление отключено в server.env"
    exit 0
  fi
  [[ $port =~ ^[0-9]+$ && $db == /* && -f $db ]] || die "Проверьте SVYAZ_PORT и SVYAZ_DATA_DIR"
  [[ ( $web == "$opt/web" || $web == "$opt/web-dist" ) && ! -L $web ]] || die "Нестандартный SVYAZ_WEB_DIR: $web"
  current=$("$binary" --version)
  current=${current#svyaz-server }
  valid_version "$current" || die "Неизвестная версия сервера"
  stage='' switching=0 db_changed=0
  tmp=$(mktemp -d)
  trap 'cleanup 9>&-' EXIT
  trap 'exit 1' INT TERM HUP
  cd "$tmp"
  feed=${SVYAZ_RELEASE_URL:-${SVYAZ_REPO_URL:-https://github.com/Thes0ff/svyaz-node}/releases/latest/download}
  if [[ -z ${SVYAZ_RELEASE_URL:-} && -z ${SVYAZ_REPO_URL:-} && -s /etc/$layout/update-url ]]; then
    read -r feed <"/etc/$layout/update-url"
  fi
  download "$feed/latest.json" latest.json
  python3 -I - >metadata <<'PY'
import json, re
s = json.load(open("latest.json"))["server"]
for name, pattern in [("version", r"v?[0-9.]+"), ("url", r"https://[^\s\x00-\x1f]+/svyaz-server-linux-x86_64"), ("sha256", r"[0-9a-f]{64}")]:
    if not re.fullmatch(pattern, s[name]): raise SystemExit("Invalid server." + name)
    print(s[name])
print("yes" if s.get("auto_update") is True else "no")
PY
  mapfile -t meta <metadata
  latest=${meta[0]#v}
  valid_version "$latest" || die "Некорректная версия релиза"
  if ! newer "$latest" "$current"; then echo "Узел актуален: $current"; exit 0; fi
  if (( auto )); then
    if ! same_branch "$latest" "$current"; then echo "Новая ветка $latest: sudo svyaz-update"; exit 0; fi
    if [[ -f $failed_version_file ]] && IFS= read -r failed_version <"$failed_version_file" && [[ $failed_version == "$latest" ]]; then
      echo "Версия $latest ранее откатилась; пропуск автообновления"
      exit 0
    fi
    if [[ ${meta[3]} != yes ]]; then echo "Автообновление отключено для $latest"; exit 0; fi
    check_idle
  fi
  arch=$(uname -m)
  [[ $arch == x86_64 || $arch == aarch64 ]] || die "Неподдерживаемая архитектура"
  asset=svyaz-server-linux-$arch
  archive=svyaz-web-dist.tar.gz
  # Authenticate latest.json before using its URL for any requests.
  download "$feed/SHA256SUMS.txt" SHA256SUMS.txt
  download "$feed/SHA256SUMS.txt.sig" SHA256SUMS.txt.sig
  "$binary" release-verify --file SHA256SUMS.txt --sig SHA256SUMS.txt.sig
  verify_asset latest.json
  base=${meta[1]%/*}
  manifest_sha=$(checksum svyaz-server-linux-x86_64)
  [[ $manifest_sha == "${meta[2]}" ]] || die "SHA256 сервера расходится с latest.json"
  for file in "$asset" "$archive"; do
    download "$base/$file" "$file"
    verify_asset "$file"
  done

  stage=$(mktemp -d "$opt/.rollback.XXXXXX")
  install -m 0755 "$asset" "$stage/server"
  [[ $("$stage/server" --version) == "svyaz-server $latest" ]] || die "Версия бинарника не совпадает"
  install -d -m 0755 "$stage/web"
  tar --no-same-owner -xzf "$archive" -C "$stage/web"
  chmod -R u+rwX,go+rX "$stage/web"
  [[ -s $stage/web/index.html ]] || die "Нет index.html"
  if (( auto )); then check_idle; fi
  switch_release
}

if [[ ${BASH_SOURCE[0]} == "$0" ]]; then main "$@"; fi
SVYAZ_FILE_0
cat >"${TMP_DIR}/svyaz-update.service.example" <<'SVYAZ_FILE_1'
[Unit]
Description=Svyaz server update
After=network-online.target
Wants=network-online.target

[Service]
Type=oneshot
ExecStart=/usr/local/bin/svyaz-update --auto
PrivateTmp=true
SVYAZ_FILE_1
cat >"${TMP_DIR}/svyaz-update.timer.example" <<'SVYAZ_FILE_2'
[Unit]
Description=Nightly Svyaz server update

[Timer]
OnCalendar=*-*-* 03:00:00
RandomizedDelaySec=1h
Persistent=true

[Install]
WantedBy=timers.target
SVYAZ_FILE_2
install -D -m 0755 "${TMP_DIR}/svyaz-update.sh" "$UPDATER_BIN"
for type in service timer; do
  install -m 0644 "${TMP_DIR}/svyaz-update.$type.example" "$(dirname "$UNIT_FILE")/svyaz-update.$type"
done
if [[ -n ${SVYAZ_RELEASE_URL:-} || -n ${SVYAZ_REPO_URL:-} || ! -f $ENV_DIR/update-url ]]; then
  printf '%s\n' "${SVYAZ_RELEASE_URL:-$REPO_URL/releases/latest/download}" >"$ENV_DIR/update-url"
fi
systemctl daemon-reload
case "$AUTO_UPDATE" in
  yes) systemctl enable --now svyaz-update.timer ;;
  no) systemctl disable --now svyaz-update.timer ;;
esac
say "Ручное обновление: sudo svyaz-update"

# --- 8. HTTPS reverse proxy for --domain -------------------------------------
nginx_active() {
  systemctl is-active --quiet nginx 2>/dev/null || pgrep -x nginx >/dev/null 2>&1
}

configure_caddy() {
  say "Настраиваю Caddy (авто-HTTPS) для ${DOMAIN}…"
  export DEBIAN_FRONTEND=noninteractive
  if ! command -v caddy >/dev/null 2>&1; then
    apt-get update -y
    apt-get install -y caddy
  fi
  install -d -m 0755 /var/log/caddy
  cat >/etc/caddy/Caddyfile <<EOF
${DOMAIN} {
    log {
        output file /var/log/caddy/svyaz-node.log
        roll_size 10mb
        roll_keep 3
    }
    @no_log path_regexp no_log ^(/bridge/[^/]+)?/(join|api/guest/calls)/
    log @no_log {
        output off
    }
    reverse_proxy 127.0.0.1:${HTTP_PORT} {
        flush_interval -1
    }
}
EOF
  systemctl enable caddy >/dev/null 2>&1 || true
  systemctl restart caddy
}

configure_nginx() {
  say "Nginx уже активен: создаю отдельный сайт /etc/nginx/sites-available/svyaz-node для ${DOMAIN}…"
  local suffix map_name site enabled webroot cert
  suffix="$(printf '%s' "${DOMAIN}" | tr -cd 'a-zA-Z0-9' | cut -c1-24)"
  [ -n "${suffix}" ] || suffix="node"
  map_name="svyaz_node_skip_log_${suffix}"
  site="/etc/nginx/sites-available/svyaz-node"
  enabled="/etc/nginx/sites-enabled/svyaz-node"
  webroot="/var/www/html"
  cert="/etc/letsencrypt/live/${DOMAIN}/fullchain.pem"
  install -d -m 0755 "${webroot}"

  # Initial HTTP site for ACME webroot validation; existing sites stay untouched.
  cat >"${site}" <<EOF
map \$uri \$${map_name} {
    default 0;
    ~^(/bridge/[^/]+)?/(join|api/guest/calls) 1;
}

server {
    listen 80;
    listen [::]:80;
    server_name ${DOMAIN};
    access_log off;

    location /.well-known/acme-challenge/ {
        root ${webroot};
    }

    location / {
        return 301 https://\$host\$request_uri;
    }
}
EOF
  ln -sf "${site}" "${enabled}"
  nginx -t >/dev/null 2>&1 || die "nginx: ошибка в конфигурации svyaz-node (проверьте nginx -t)"
  systemctl reload nginx

  if [ "${SVYAZ_SSH_INSTALL:-}" = 1 ] && is_ipv4 "${DOMAIN}"; then
    # IP certificates require an ACME short-lived profile and recent Certbot.
    say "Выпускаю сертификат Let's Encrypt для IPv4…"
    python3 -m venv /opt/svyaz-certbot
    /opt/svyaz-certbot/bin/pip install 'certbot>=5.4,<6'
    /opt/svyaz-certbot/bin/certbot certonly --webroot -w "${webroot}" \
      --ip-address "${DOMAIN}" --preferred-profile shortlived --cert-name "${DOMAIN}" \
      --non-interactive --agree-tos --register-unsafely-without-email \
      --deploy-hook 'systemctl reload nginx'
    cat >/etc/systemd/system/svyaz-certbot.service <<'EOF'
[Service]
Type=oneshot
ExecStart=/opt/svyaz-certbot/bin/certbot renew --quiet
EOF
    cat >/etc/systemd/system/svyaz-certbot.timer <<'EOF'
[Timer]
OnCalendar=*-*-* 00,12:00:00
RandomizedDelaySec=1h
Persistent=true
[Install]
WantedBy=timers.target
EOF
    systemctl daemon-reload
    systemctl enable --now svyaz-certbot.timer
  elif command -v certbot >/dev/null 2>&1 && [ ! -s "${cert}" ]; then
    say "Выпускаю сертификат Let's Encrypt через certbot…"
    local -a renewal=()
    if [ "${SVYAZ_SSH_INSTALL:-}" = 1 ]; then
      renewal=(--deploy-hook 'systemctl reload nginx')
    fi
    certbot certonly --webroot -w "${webroot}" -d "${DOMAIN}" "${renewal[@]}" \
      --non-interactive --agree-tos --register-unsafely-without-email \
      --keep-until-expiring \
      || warn "certbot не смог выпустить сертификат — сайт останется на HTTP"
  fi

  if [ "${SVYAZ_SSH_INSTALL:-}" = 1 ] && [ ! -s "${cert}" ]; then
    die "Нет сертификата HTTPS"
  fi
  if [ -s "${cert}" ]; then
    cat >"${site}" <<EOF
map \$uri \$${map_name} {
    default 0;
    ~^(/bridge/[^/]+)?/(join|api/guest/calls) 1;
}

server {
    listen 80;
    listen [::]:80;
    server_name ${DOMAIN};

    location /.well-known/acme-challenge/ {
        root ${webroot};
    }

    location / {
        return 301 https://\$host\$request_uri;
    }
}

server {
    listen 443 ssl http2;
    listen [::]:443 ssl http2;
    server_name ${DOMAIN};

    ssl_certificate /etc/letsencrypt/live/${DOMAIN}/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/${DOMAIN}/privkey.pem;

    # 200 MiB * 4/3 (possible base64) + ~13 MiB for E2EE/multipart.
    # Binary chunks also inherit this via / (including /bridge/).
    client_max_body_size 280M;
    proxy_request_buffering off;

    access_log /var/log/nginx/svyaz-node.access.log combined if=\$${map_name};

    location /join/ {
        access_log off;
        proxy_pass http://127.0.0.1:${HTTP_PORT};
        proxy_http_version 1.1;
        proxy_set_header Upgrade \$http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host \$host;
        proxy_set_header X-Real-IP \$remote_addr;
        proxy_set_header X-Forwarded-For \$proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto \$scheme;
        proxy_buffering off;
        proxy_read_timeout 3600s;
    }

    location /api/guest/calls/ {
        access_log off;
        proxy_pass http://127.0.0.1:${HTTP_PORT};
        proxy_http_version 1.1;
        proxy_set_header Upgrade \$http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host \$host;
        proxy_set_header X-Real-IP \$remote_addr;
        proxy_set_header X-Forwarded-For \$proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto \$scheme;
        proxy_buffering off;
        proxy_read_timeout 3600s;
    }

    location / {
        proxy_pass http://127.0.0.1:${HTTP_PORT};
        proxy_http_version 1.1;
        proxy_set_header Upgrade \$http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host \$host;
        proxy_set_header X-Real-IP \$remote_addr;
        proxy_set_header X-Forwarded-For \$proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto \$scheme;
        proxy_buffering off;
        proxy_read_timeout 3600s;
    }
}
EOF
  else
    cat >"${site}" <<EOF
map \$uri \$${map_name} {
    default 0;
    ~^(/bridge/[^/]+)?/(join|api/guest/calls) 1;
}

server {
    listen 80;
    listen [::]:80;
    server_name ${DOMAIN};

    # 200 MiB * 4/3 (possible base64) + ~13 MiB for E2EE/multipart.
    # Binary chunks also inherit this via / (including /bridge/).
    client_max_body_size 280M;
    proxy_request_buffering off;
    proxy_read_timeout 3600s;

    access_log /var/log/nginx/svyaz-node.access.log combined if=\$${map_name};

    location /join/ {
        access_log off;
        proxy_pass http://127.0.0.1:${HTTP_PORT};
        proxy_http_version 1.1;
        proxy_set_header Upgrade \$http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host \$host;
        proxy_set_header X-Real-IP \$remote_addr;
        proxy_set_header X-Forwarded-For \$proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto \$scheme;
        proxy_buffering off;
    }

    location /api/guest/calls/ {
        access_log off;
        proxy_pass http://127.0.0.1:${HTTP_PORT};
        proxy_http_version 1.1;
        proxy_set_header Upgrade \$http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host \$host;
        proxy_set_header X-Real-IP \$remote_addr;
        proxy_set_header X-Forwarded-For \$proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto \$scheme;
        proxy_buffering off;
    }

    location / {
        proxy_pass http://127.0.0.1:${HTTP_PORT};
        proxy_http_version 1.1;
        proxy_set_header Upgrade \$http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host \$host;
        proxy_set_header X-Real-IP \$remote_addr;
        proxy_set_header X-Forwarded-For \$proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto \$scheme;
        proxy_buffering off;
    }
}
EOF
  fi

  nginx -t >/dev/null 2>&1 || die "nginx: ошибка в конфигурации svyaz-node (проверьте nginx -t)"
  systemctl reload nginx
}

if [ -n "${DOMAIN}" ]; then
  if [ "${SVYAZ_SSH_INSTALL:-}" = 1 ]; then
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -y
    if is_ipv4 "${DOMAIN}"; then
      apt-get install -y nginx python3-venv
    else
      apt-get install -y nginx certbot
    fi
    systemctl enable --now nginx
    configure_nginx
  elif nginx_active; then
    configure_nginx
  else
    configure_caddy
  fi
fi

# --- 9. first-run link and QR ------------------------------------------------
SETUP_ENV=(
  "SVYAZ_BIND=127.0.0.1"
  "SVYAZ_PORT=${HTTP_PORT}"
  "SVYAZ_DATA_DIR=${DATA_DIR}"
  "SVYAZ_NODE_NAME=${NODE_NAME}"
)
[ -n "${PUBLIC_URL}" ] && SETUP_ENV+=("SVYAZ_PUBLIC_URL=${PUBLIC_URL}")

say ""
if command -v runuser >/dev/null 2>&1; then
  runuser -u "${SYSTEM_USER}" -- env "${SETUP_ENV[@]}" "${BINARY}" \
    --data-dir "${DATA_DIR}" --print-setup
else
  su -s /bin/sh -c \
    "env SVYAZ_BIND=127.0.0.1 SVYAZ_PORT='${HTTP_PORT}' SVYAZ_DATA_DIR='${DATA_DIR}' SVYAZ_NODE_NAME='${NODE_NAME}' ${PUBLIC_URL:+SVYAZ_PUBLIC_URL='${PUBLIC_URL}'} '${BINARY}' --data-dir '${DATA_DIR}' --print-setup" \
    "${SYSTEM_USER}"
fi

say ""
say "Узел установлен и запущен."
say "  сервис  : ${SERVICE_NAME}.service"
say "  бинарник: ${BINARY}"
say "  данные  : ${DATA_DIR}"
say "  конфиг  : ${ENV_FILE}"
say "  порты   : ${HTTP_PORT}/tcp (локально), 3578/udp (TURN), 3579/udp (SFU)"
if [ -n "${DOMAIN}" ]; then
  say "  адрес   : https://${DOMAIN}"
fi
say "  SFU/TURN внешний IP: ${EXTERNAL_IP}"
say ""
say "Порты уже открыты в ufw (если он активен). Не забудьте открыть их и в фаерволе провайдера."
say "Автобэкапы, мониторинг VPS и Админ-пак — наш Boosty: https://boosty.to/svyaznode"
} 9>&-
