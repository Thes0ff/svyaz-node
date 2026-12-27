#!/usr/bin/env bash
# Svyaz node installer for a fresh Ubuntu/Debian VPS.
#
# One-shot, non-interactive friendly:
#
#   curl -fsSL https://raw.githubusercontent.com/Thes0ff/svyaz-node/main/install.sh \
#     | sudo bash -s -- --domain chat.example.com
#   curl -fsSL https://raw.githubusercontent.com/Thes0ff/svyaz-node/main/install.sh \
#     | sudo bash -s -- --ip 203.0.113.7
#
# Options:
#   --lang en|ru     installer language (default: SVYAZ_LANG, then system locale)
#   --domain <fqdn>   node domain; enables automatic HTTPS and SVYAZ_PUBLIC_URL
#   --ip <ipv4>       external IPv4 (auto-detected through public services if omitted)
#   --auto-update / --no-auto-update  enable / disable nightly patch updates
#   --bridge          enable bridge mode (allowlist) in server.env
#   --version <tag>   release tag (default: latest from GitHub Releases)
#
# What it does:
#   1. detects x86_64/aarch64 and downloads svyaz-server + svyaz-web-dist.tar.gz
#      from GitHub Releases (signed SHA256SUMS.txt),
#   2. creates the svyaznode user, /opt/svyaz-node, /var/lib/svyaz-node,
#      /etc/svyaz-node/server.env (0640 root:svyaznode),
#   3. configures the embedded SFU and TURN (keeping an existing TURN_SECRET on
#      re-runs) and writes the svyaz-node.service systemd unit,
#   4. opens ufw ports when ufw is active,
#   5. configures a dedicated Nginx site or leaves HTTPS to an existing proxy,
#   6. starts the node, waits for /api/node/info and prints the svyaz-node://setup
#      link with a QR code.
#
# The node keeps everything in /var/lib/svyaz-node (SQLite, node key, relay
# buffer). Re-running the script updates the binary/web bundle and keeps data
# and the existing TURN_SECRET.

set +x
set -euo pipefail

# Single source of truth for the project repository and release assets.
# Forks override SVYAZ_REPO_URL (and optionally SVYAZ_RELEASE_URL).
REPO_URL="${SVYAZ_REPO_URL:-https://github.com/Thes0ff/svyaz-node}"
DEFAULT_BRANCH="${SVYAZ_REPO_BRANCH:-main}"
RELEASE_TAG="latest"
RELEASE_URL=""
SVYAZ_LANGUAGE="ru"
select_language() {
  local requested="${1:-${SVYAZ_LANG:-}}"
  if [[ -z $requested ]]; then
    case ${LC_ALL:-${LC_MESSAGES:-${LANG:-C}}} in [Rr][Uu]*) requested=ru;; *) requested=en;; esac
  fi
  case $requested in
    en|ru) SVYAZ_LANGUAGE=$requested ;;
    *) if [[ ${LC_ALL:-} == en* || ${LANG:-} == en* ]]; then printf 'SVYAZ_LANG must be en or ru\n' >&2; else printf 'SVYAZ_LANG должен быть en или ru\n' >&2; fi; exit 2 ;;
  esac
}
select_language
contains_non_ascii() { printf '%s' "$1" | LC_ALL=C grep -q '[^ -~]'; }
tr_msg() {
  local text="$*" port owner
  [[ $SVYAZ_LANGUAGE == en ]] || { printf '%s' "$text"; return; }
  case $text in
    'Ошибка: '*) text=${text#Ошибка: } ;;
    'Предупреждение: '*) text=${text#Предупреждение: } ;;
  esac
  case $text in
    'Использование: install.sh '*) printf '%s' 'Usage: install.sh [--lang en|ru] [--domain <fqdn>] [--ip <ipv4>] [--bridge] [--version <tag>]';;
    '  --lang en|ru'*) printf '%s' '  --lang en|ru     installer language (default: SVYAZ_LANG, then system locale)';;
    '  --domain <fqdn>'*) printf '%s' '  --domain <fqdn>   node domain (automatic HTTPS, SVYAZ_PUBLIC_URL=https://<fqdn>)';;
    '  --tls domain'*) printf '%s' '  --tls domain|ip|sslip|proxy-only   --email ADDRESS   --max-disk-gb GB';;
    '  --turn-tls HOST'*) printf '%s' '  --turn-tls HOST   separate DNS host for turns:443 (requires free port 443)';;
    '  --external-turn URL'*) printf '%s' '  --external-turn URL   fallback TURN, secret in /etc/svyaz-node/external-turn.key';;
    '  --setup-stdin'*) printf '%s' '  --setup-stdin | --setup-file PATH (one-time 0600 file) | --private-setup';;
    '  --ip <ipv4>'*) printf '%s' '  --ip <ipv4>       external IPv4 for SFU/TURN (detected automatically if omitted)';;
    '  --auto-update '*) printf '%s' '  --auto-update     enable nightly updates within major.minor';;
    '  --no-auto-update'*) printf '%s' '  --no-auto-update  disable nightly updates';;
    '  --bridge '*) printf '%s' '  --bridge          enable bridge mode (allowlist)';;
    '  --version <tag>'*) printf '%s' '  --version <tag>   GitHub release tag (default: latest)';;
    'нужно значение '*) printf 'value required for %s' "${text#нужно значение }";;
    *' требует значение: '* ) printf '%s' "${text%% требует значение:*} requires a value: ${text#*требует значение: }";;
    'неизвестный аргумент (см. --help)' ) printf '%s' 'unknown argument (see --help)';;
    'нужно значение --lang') printf '%s' 'value required for --lang';;
    'HTTPS (domain/ip/sslip/proxy-only) [ip]:') printf '%s' 'HTTPS (domain/ip/sslip/proxy-only) [ip]:';;
    'Домен:') printf '%s' 'Domain:';;
    'Ночные обновления [Y/n]?') printf '%s' 'Nightly updates [Y/n]?';;
    'Общие лимиты Let’s Encrypt для sslip.io могут быть исчерпаны') printf '%s' 'Shared Let’s Encrypt limits for sslip.io may be exhausted';;
    'нужно значение --domain') printf '%s' 'value required for --domain (for example: --domain chat.example.com)';;
    'нужно значение --ip') printf '%s' 'value required for --ip (for example: --ip 203.0.113.7)';;
    'нужно значение --version') printf '%s' 'value required for --version';;
    'Нужен root или sudo') printf '%s' 'Root or sudo is required';;
    'Нужен отдельный файл root 0600') printf '%s' 'A separate root-owned 0600 file is required';;
    'Нужен ключ') printf '%s' 'A key is required';;
    'Откат не завершён, оставлены каталоги '*) printf 'Rollback incomplete; directories were retained: %s' "${text#Откат не завершён, оставлены каталоги }";;
    'Нет сертификата') printf '%s' 'Certificate is missing';;
    'Certbot IP не поддержан: '*'; используйте sslip') text=${text%; используйте sslip}; printf 'Certbot IP certificates are unsupported (%s); use sslip' "${text#Certbot IP не поддержан: }";;
    'Не удалось создать ссылку настройки') printf '%s' 'Could not create the setup link';;
    'SSL указывает') printf '%s' 'TLS endpoint mismatch';;
    'SVYAZ_AUTO_UPDATE: yes/no/keep') printf '%s' 'SVYAZ_AUTO_UPDATE must be yes, no, or keep';;
    'max_disk_gb: нужно положительное целое') printf '%s' 'max_disk_gb must be a positive integer';;
    'Проверьте email') printf '%s' 'Check the email address';;
    'Проверьте SVYAZ_PORT') printf '%s' 'Check SVYAZ_PORT';;
    'Ожидается TURN URL без пароля') printf '%s' 'Expected a TURN URL without credentials';;
    'Укажите --domain') printf '%s' 'Specify --domain';;
    'Не указывайте домен с ip/sslip') printf '%s' 'Do not specify a domain with ip/sslip';;
    'TLS: domain, ip, sslip, proxy-only') printf '%s' 'TLS must be domain, ip, sslip, or proxy-only';;
    'Нужны root или sudo') printf '%s' 'Root or sudo is required';;
    'Запустите через sudo') printf '%s' 'Run with sudo';;
    'Уже выполняется установка или обновление') printf '%s' 'An install or update is already running';;
    'Не удалось проверить TCP') printf '%s' 'Could not inspect TCP ports';;
    'Не удалось проверить UDP') printf '%s' 'Could not inspect UDP ports';;
    'Не удалось проверить внутренний порт') printf '%s' 'Could not inspect the internal port';;
    'TCP '*)
      if [[ $text == *' занят ('* ]]; then
        port=${text#TCP }; port=${port%% *}
        owner=${text#* занят (}; owner=${owner%%)*}
        printf 'TCP port %s is occupied by %s; configuration was left unchanged' "$port" "$owner"
      elif [[ $text == *' занят другим процессом' ]]; then
        port=${text#TCP }; port=${port%% *}
        printf 'TCP port %s is occupied by another process' "$port"
      else
        printf 'TCP %s' "${text#TCP }"
      fi ;;
    'UDP '*)
      if [[ $text == *' занят' ]]; then port=${text#UDP }; port=${port%% *}; printf 'UDP port %s is occupied' "$port"
      else printf 'UDP %s' "${text#UDP }"; fi ;;
    'Проверьте восстановление nginx из '*) printf 'Check the nginx restore from %s' "${text#Проверьте восстановление nginx из }";;
    'некорректный домен '* ) printf 'Invalid domain %s' "${text#некорректный домен }";;
    'некорректный IPv4 '* ) printf 'Invalid IPv4 %s' "${text#некорректный IPv4 }";;
    'Нужен доверенный DNS hook root без записи для группы и остальных') printf '%s' 'A trusted root-owned DNS hook with no group/other write permission is required';;
    'Для DNS hook нужен --ip IPv4') printf '%s' 'DNS hook requires --ip IPv4';;
    'Недоступен подписанный релиз GitHub') printf '%s' 'The signed GitHub release is unavailable';;
    'Ошибка подписи релиза (нужен OpenSSL 3)') printf '%s' 'Release signature verification failed (OpenSSL 3 is required)';;
    'пустой файл сервера') printf '%s' 'The server binary is empty';;
    'в архиве нет index.html') printf '%s' 'The archive does not contain index.html';;
    'не удалось определить внешний IPv4 — передайте --ip <ipv4>') printf '%s' 'Could not detect the external IPv4; pass --ip <ipv4>';;
    'Проверьте порт HTTP') printf '%s' 'Check the HTTP port';;
    'Нужен новый релиз с поддержкой --setup-stdin') printf '%s' 'A newer release with --setup-stdin support is required';;
    'DNS hook вернул некорректное имя') printf '%s' 'The DNS hook returned an invalid name';;
    'недоступен прежний каталог SVYAZ_DATA_DIR') printf '%s' 'The previous SVYAZ_DATA_DIR is unavailable';;
    'HTTPS указывает на другой узел') printf '%s' 'HTTPS points to a different node';;
    'Нет ngx_stream_ssl_preread_module') printf '%s' 'ngx_stream_ssl_preread_module is unavailable';;
    'Повторите с прежним --turn-tls HOST') printf '%s' 'Re-run with the previous --turn-tls HOST';;
    'Нестандартные ссылки nginx: используйте proxy-only') printf '%s' 'Non-standard nginx symlinks found; use proxy-only';;
    'Чужой stream: используйте proxy-only') printf '%s' 'An unmanaged stream configuration exists; use proxy-only';;
    'Занят sites-enabled/svyaz-node') printf '%s' 'sites-enabled/svyaz-node is already in use';;
    'Чужой vhost svyaz-node') printf '%s' 'An unmanaged svyaz-node vhost exists';;
    'Этот server_name уже занят') printf '%s' 'This server_name is already in use';;
    'Нужен отдельный TURN домен и --tls domain') printf '%s' 'A separate TURN domain and --tls domain are required';;
    'Создайте /etc/svyaz-node/external-turn.key (0600)') printf '%s' 'Create /etc/svyaz-node/external-turn.key (0600)';;
    'нужен curl '* ) printf '%s' 'curl is required (apt-get install -y curl)';;
    'нужен tar '* ) printf '%s' 'tar is required (apt-get install -y tar)';;
    'нужен sha256sum '* ) printf '%s' 'sha256sum is required (coreutils package)';;
    'Мало места на диске: нужно 512 MiB') printf '%s' 'Not enough disk space: 512 MiB required';;
    'Мало RAM: нужно 384 MiB') printf '%s' 'Not enough RAM: 384 MiB required';;
    'В релизе нет веб-клиента — узел будет отдавать только API.') printf '%s' 'The release has no web client; the node will serve the API only.';;
    'Проверьте внешний фаервол провайдера: доступность из Интернета не проверялась.') printf '%s' 'Check your provider firewall: Internet reachability was not tested.';;
    'Узел установлен и запущен.') printf '%s' 'The node is installed and running.';;
    'Страница поддержки проекта на Boosty: '*) printf 'Project support page on Boosty: %s' "${text#Страница поддержки проекта на Boosty: }";;
    'Ссылка для root: '* ) text=${text% — удалите после чтения}; printf 'Setup link for root: %s — remove it after reading' "${text#Ссылка для root: }";;
    'Внешний IP для SFU/TURN: '* ) printf 'External IP for SFU/TURN: %s' "${text#Внешний IP для SFU/TURN: }";;
    'Скачиваю svyaz-server для '* ) printf 'Downloading svyaz-server for %s' "${text#Скачиваю svyaz-server для }";;
    'Ручное обновление: sudo svyaz-update') printf '%s' 'Manual update: sudo svyaz-update';;
    'Проверка VPS') printf '%s' 'Checking VPS';;
    'Загрузка релиза') printf '%s' 'Downloading release';;
    'HTTPS и порты') printf '%s' 'HTTPS and ports';;
    'Запуск службы') printf '%s' 'Starting service';;
    'Подключение') printf '%s' 'Connecting';;
    'Предупреждение: Общие лимиты Let’s Encrypt для sslip.io могут быть исчерпаны') printf '%s' 'Warning: shared Let’s Encrypt limits for sslip.io may be exhausted';;
    'не удалось скачать '* ) text=${text% (проверьте тег --version)}; printf 'Could not download %s (check the --version tag)' "${text#не удалось скачать }";;
    'неизвестная архитектура '*) text=${text#неизвестная архитектура }; printf 'Unsupported architecture %s: expected x86_64 or aarch64' "${text%%:*}";;
    'нужен '*' (ss входит в iproute2)') text=${text#нужен }; printf '%s is required (ss is part of iproute2)' "${text%% *}";;
    'узел не ответил на '* ) printf 'The node did not respond at %s' "${text#узел не ответил на }";;
    'Нужен отдельный файл root 0600') printf '%s' 'A separate root-owned 0600 file is required';;
    'Пустой файл') printf '%s' 'The file is empty';;
    'Нет токена в stdin') printf '%s' 'No token was provided on stdin';;
    'Требуется 32 случайных байта в hex') printf '%s' 'A 32-byte random value in hex is required';;
    'Повторите с --tls proxy-only. Caddy: HOST { reverse_proxy 127.0.0.1:8443 }') printf '%s' 'Re-run with --tls proxy-only. Caddy: HOST { reverse_proxy 127.0.0.1:8443 }';;
    'NPM/Coolify/Traefik: HTTPS + WebSockets → http://host.docker.internal:8443 (требуется доступная контейнеру сеть; см. docs/deploy-zero-touch.md)') printf '%s' 'NPM/Coolify/Traefik: HTTPS + WebSockets -> http://host.docker.internal:8443 (container network access required; see docs/deploy-zero-touch.md)';;
    *' занят ('*'), конфигурация сохранена без изменений') printf 'Port conflict: %s; configuration was left unchanged' "$text";;
    *' занят другим процессом') printf 'Port is occupied by another process: %s' "$text";;
    'nginx -t: '*) printf 'nginx -t failed: %s' "${text#nginx -t: }";;
    'Бэкап Nginx: '*) printf 'Nginx backup: %s' "${text#Бэкап Nginx: }";;
    'Certbot IP не поддержан: '*) printf 'Certbot IP certificates are unsupported: %s' "${text#Certbot IP не поддержан: }";;
    'Внешний IP для SFU/TURN: '*) printf 'External IP for SFU/TURN: %s' "${text#Внешний IP для SFU/TURN: }";;
    'Репозиторий: '*) printf 'Repository: %s' "${text#Репозиторий: }";;
    'Релиз: '*) printf 'Release: %s' "${text#Релиз: }";;
    'Скачиваю svyaz-server для '*) printf 'Downloading svyaz-server for %s' "${text#Скачиваю svyaz-server для }";;
    '  сервис  : '*) printf '  service : %s' "${text#  сервис  : }";;
    '  бинарник: '*) printf '  binary  : %s' "${text#  бинарник: }";;
    '  данные  : '*) printf '  data    : %s' "${text#  данные  : }";;
    '  конфиг  : '*) printf '  config  : %s' "${text#  конфиг  : }";;
    '  порты   : '*) text=${text#  порты   : }; printf '  ports   : %s' "${text/локально/local}";;
    '  адрес   : '*) printf '  address : %s' "${text#  адрес   : }";;
    '  SFU/TURN внешний IP: '*) printf '  external SFU/TURN IP: %s' "${text#  SFU/TURN внешний IP: }";;
    *) if contains_non_ascii "$text"; then printf '%s' 'Untranslated installer message (check input and logs)'; else printf '%s' "$text"; fi;;
  esac
}

NODE_NAME_INPUT="${SVYAZ_NODE_NAME:-}"
REGISTRATION_MODE_INPUT="${SVYAZ_REGISTRATION_MODE:-}"
HTTP_PORT_INPUT="${SVYAZ_PORT:-}"
PUBLIC_URL_INPUT="${SVYAZ_PUBLIC_URL:-}"
NODE_NAME=""
REGISTRATION_MODE="invite_only"
HTTP_PORT="8443"
PUBLIC_URL=""

DOMAIN=${SVYAZ_DOMAIN:-}
EXTERNAL_IP_ARG=${SVYAZ_IP:-}
TLS=${SVYAZ_TLS:-}
EMAIL=${SVYAZ_EMAIL:-}
MAX_DISK=${SVYAZ_MEDIA_MAX_DISK_GB:-}
TURN_HOST=${SVYAZ_TURN_TLS_HOST:-}
EXTERNAL_TURN=${SVYAZ_EXTERNAL_TURN:-}
TOKEN_FILE=${SVYAZ_SETUP_TOKEN_FILE:-}
unset SVYAZ_SETUP_TOKEN_FILE
nginx_backup=''
SETUP_STDIN=0 PRIVATE_SETUP=0
unset setup_secret
setup_secret=''
BRIDGE=0
AUTO_UPDATE=${SVYAZ_AUTO_UPDATE:-keep}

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

say() { printf '%s\n' "$(tr_msg "$*")"; }
warn() { if [[ $SVYAZ_LANGUAGE == en ]]; then printf 'Warning: %s\n' "$(tr_msg "$*")" >&2; else printf 'Предупреждение: %s\n' "$*" >&2; fi; }
die() { if [[ $SVYAZ_LANGUAGE == en ]]; then printf 'Error: %s\n' "$(tr_msg "$*")" >&2; else printf 'Ошибка: %s\n' "$*" >&2; fi; exit 1; }

usage() {
  while IFS= read -r line; do say "$line"; done <<'EOF'
Использование: install.sh [--lang en|ru] [--domain <fqdn>] [--ip <ipv4>] [--bridge] [--version <tag>]

  --lang en|ru     язык установщика (по умолчанию SVYAZ_LANG, затем язык системы)
  --domain <fqdn>   домен узла (авто-HTTPS, SVYAZ_PUBLIC_URL=https://<fqdn>)
  --tls domain|ip|sslip|proxy-only   --email ADDRESS   --max-disk-gb GB
  --turn-tls HOST   отдельный DNS хост для turns:443 (только свободный 443)
  --external-turn URL   резервный TURN, ключ в /etc/svyaz-node/external-turn.key
  --setup-stdin | --setup-file PATH (одноразовый файл 0600) | --private-setup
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
  if [[ ${linkfile:-} == /run/svyaz-link.* ]]; then rm -f -- "$linkfile"; fi
  if [[ -n ${nginx_backup:-} ]]; then
    for target in "${nginx_paths[@]}"; do
      rm -f -- "$target"
      if [[ -e $nginx_backup$target || -L $nginx_backup$target ]]; then cp -a "$nginx_backup$target" "$target" || failed=1; fi
    done
    nginx -t && systemctl reload nginx || warn "Проверьте восстановление nginx из $nginx_backup"
  fi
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
parse_options() {
while [ "$#" -gt 0 ]; do
  case "$1" in
    --lang)
      [[ $# -ge 2 && -n $2 ]] || die 'нужно значение --lang'
      select_language "$2"
      shift 2 ;;
    --lang=*) select_language "${1#*=}"; shift ;;
    --tls|--email|--max-disk-gb|--turn-tls|--external-turn|--setup-file)
      [[ $# -ge 2 && -n $2 ]] || die "нужно значение $1"
      case $1 in
        --tls) TLS=$2 ;;
        --email) EMAIL=$2 ;;
        --max-disk-gb) MAX_DISK=$2 ;;
        --turn-tls) TURN_HOST=$2 ;;
        --external-turn) EXTERNAL_TURN=$2 ;;
        --setup-file) TOKEN_FILE=$2 ;;
      esac
      shift 2 ;;
    --setup-stdin) SETUP_STDIN=1; shift ;;
    --private-setup) PRIVATE_SETUP=1; shift ;;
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
      die "неизвестный аргумент (см. --help)"
      ;;
  esac
done

case $AUTO_UPDATE in 1|true) AUTO_UPDATE=yes;; 0|false) AUTO_UPDATE=no;; keep|yes|no) ;; *) die 'SVYAZ_AUTO_UPDATE: yes/no/keep';; esac
[[ -z $MAX_DISK || $MAX_DISK =~ ^[1-9][0-9]{0,7}$ ]] || die 'max_disk_gb: нужно положительное целое'
[[ -z $EMAIL || $EMAIL =~ ^[[:alnum:]_+.%-]+@[[:alnum:].-]+$ ]] || die 'Проверьте email'
[[ -z $HTTP_PORT_INPUT || $HTTP_PORT_INPUT =~ ^[1-9][0-9]{0,4}$ && $HTTP_PORT_INPUT -le 65535 ]] || die 'Проверьте SVYAZ_PORT'
[[ -z $EXTERNAL_TURN || $EXTERNAL_TURN =~ ^turns?:[a-zA-Z0-9.-]+:[0-9]{1,5}(\?transport=(tcp|udp))?$ ]] || die 'Ожидается TURN URL без пароля'
}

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

stage() { printf 'SVYAZ_STAGE=%s:running:%s\n' "$1" "$(tr_msg "$2")"; }

send_setup() {
  printf '%s\n' "$setup_secret" | "${setup_cmd[@]}" --setup-stdin >/dev/null
  if ((PRIVATE_SETUP)); then
    linkfile=$(mktemp /run/svyaz-link.XXXXXXXX)
    printf '%s\n' "$setup_secret" | python3 -c '
import json,sys,urllib.parse
info=json.load(open(sys.argv[1]))
params=dict(url=sys.argv[2] or "http://127.0.0.1:"+sys.argv[3],node_id=info["node_id"],token=sys.stdin.readline().strip())
print("svyaz-node://setup?"+urllib.parse.urlencode(params))' "$TMP_DIR/info" "$PUBLIC_URL" "$HTTP_PORT" >"$linkfile"
    mv -Tf "$linkfile" /run/svyaz-setup.link
  fi
  unset setup_secret
}

read_secret() {
  if [[ -n $TOKEN_FILE ]]; then
    [[ $SETUP_STDIN == 0 && -f $TOKEN_FILE && ! -L $TOKEN_FILE && $(stat -c '%a:%u:%h' -- "$TOKEN_FILE") == 600:0:1 ]] || die 'Нужен отдельный файл root 0600'
    exec 8<"$TOKEN_FILE"
    rm -- "$TOKEN_FILE"
    IFS= read -r -n 65 setup_secret <&8 || [[ -n $setup_secret ]] || die 'Пустой файл'
    exec 8<&-
  elif ((SETUP_STDIN)); then
    IFS= read -r -n 65 setup_secret || [[ -n $setup_secret ]] || die 'Нет токена в stdin'
  else
    return 0
  fi
  [[ $setup_secret =~ ^[0-9a-fA-F]{64}$ ]] || die 'Требуется 32 случайных байта в hex'
}

proxy_kind() {
  case ${1,,} in
    '') echo free;; *caddy*) echo caddy;; *traefik*) echo traefik;; *docker-proxy*) echo docker-proxy;; *nginx*) echo nginx;; *) echo unknown;;
  esac
}

check_ports() {
  local p line owner
  if [[ $TLS != proxy-only ]]; then
    for p in 443 80; do
      line=$(ss -H -ltnp "sport = :$p") || die 'Не удалось проверить TCP'
      [[ -z $line ]] && continue
      say "TCP $p: $line"
      while IFS= read -r socket; do
        owner=$(proxy_kind "$socket")
        if [[ $owner != nginx || ( $p == 443 && -n $TURN_HOST && ! -f /etc/nginx/svyaz-stream.conf ) ]]; then
          warn 'Повторите с --tls proxy-only. Caddy: HOST { reverse_proxy 127.0.0.1:8443 }'
          warn 'NPM/Coolify/Traefik: HTTPS + WebSockets → http://host.docker.internal:8443 (требуется доступная контейнеру сеть; см. docs/deploy-zero-touch.md)'
          die "TCP $p занят ($owner), конфигурация сохранена без изменений"
        fi
      done <<<"$line"
    done
  fi
  for p in 3578 3579; do
    line=$(ss -H -lunp "sport = :$p") || die 'Не удалось проверить UDP'
    [[ -z $line ]] && continue
    say "UDP $p: $line"
    [[ $line == *svyaz-server* ]] && systemctl is-active --quiet svyaz-node || die "UDP $p занят"
  done
}

check_backend_ports() {
  local p line
  local -a ports=("$HTTP_PORT")
  if [[ -n $TURN_HOST ]]; then ports+=(5349 9443 9534); fi
  for p in "${ports[@]}"; do
    line=$(ss -H -ltnp "sport = :$p") || die 'Не удалось проверить внутренний порт'
    [[ -z $line ]] && continue
    if [[ $p == "$HTTP_PORT" || $p == 5349 ]]; then
      [[ $line == *svyaz-server* ]] && systemctl is-active --quiet "$SERVICE_NAME" || die "TCP $p занят другим процессом"
    else
      [[ -f /etc/nginx/svyaz-stream.conf && $(proxy_kind "$line") == nginx ]] || die "TCP $p занят другим процессом"
    fi
  done
}

firewall() {
  local port ports=(3578/udp 3579/udp 49352-49452/udp)
  [[ $TLS == proxy-only ]] || ports+=(80/tcp 443/tcp)
  if command -v ufw >/dev/null && LC_ALL=C ufw status | grep -q '^Status: active'; then
    for port in "${ports[@]}"; do ufw allow "${port/-/:}"; done
  elif command -v firewall-cmd >/dev/null && firewall-cmd --state >/dev/null 2>&1; then
    for port in "${ports[@]}"; do
      firewall-cmd --add-port="$port"
      firewall-cmd --permanent --add-port="$port"
    done
  fi
}

result() {
  python3 - "$1" "$PUBLIC_URL" "$TLS" "$HTTP_PORT" "${TMP_DIR:-}/diagnostics.json" <<'PY'
import json,sys,urllib.parse
path,url,tls,port,diag=sys.argv[1:]
try:
    with open(diag) as f: ports=json.load(f)['ports']
except FileNotFoundError:
    ports=[dict(transport=t,port=p,local='unknown',external='unknown') for t,p in [('tcp',80),('tcp',443),('udp',3578),('udp',3579)]]
with open(path) as f: info=json.load(f)
url=url or 'http://127.0.0.1:'+port
node=info['node_id']
link='svyaz://setup?'+urllib.parse.urlencode(dict(url=url,node_id=node)) if info['setup_required'] else None
print('SVYAZ_RESULT='+json.dumps(dict(url=url,tls=tls,version=info['version'],node_id=node,
    ports=ports,
    setup_required=info['setup_required'],setup=link),separators=(',',':')))
PY
}

render_stream() {
  cat <<EOF
stream {
    map \$ssl_preread_server_name \$svyaz_backend {
        $TURN_HOST 127.0.0.1:9534;
        default 127.0.0.1:9443;
    }
    server {
        listen 443;
        listen [::]:443;
        ssl_preread on;
        proxy_protocol on;
        proxy_pass \$svyaz_backend;
    }
    server {
        listen 127.0.0.1:9534 ssl proxy_protocol;
        ssl_certificate /etc/letsencrypt/live/$DOMAIN/fullchain.pem;
        ssl_certificate_key /etc/letsencrypt/live/$DOMAIN/privkey.pem;
        ssl_protocols TLSv1.2 TLSv1.3;
        proxy_pass 127.0.0.1:5349;
    }
}
EOF
}

render_site() {
  cat <<EOF
# managed by svyaz-node
server {
    listen 80;
    listen [::]:80;
    server_name $DOMAIN $TURN_HOST;
    access_log off;
    location /.well-known/acme-challenge/ { root /var/www/svyaz-acme; }
    location / { return 301 https://$DOMAIN\$request_uri; }
}
EOF
  [[ $1 == yes ]] || return 0
  echo 'server {'
  if [[ -n $TURN_HOST ]]; then
    echo '    listen 127.0.0.1:9443 ssl proxy_protocol;
    set_real_ip_from 127.0.0.1;
    real_ip_header proxy_protocol;'
  else
    echo '    listen 443 ssl;
    listen [::]:443 ssl;'
  fi
  cat <<EOF
    server_name $DOMAIN;
    ssl_certificate /etc/letsencrypt/live/$DOMAIN/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/$DOMAIN/privkey.pem;
    access_log off;
    client_max_body_size 280M;
    location / {
        proxy_pass http://127.0.0.1:$HTTP_PORT;
        proxy_http_version 1.1;
        proxy_set_header Upgrade \$http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host \$host;
        proxy_set_header X-Real-IP \$remote_addr;
        proxy_set_header X-Forwarded-For \$remote_addr;
        proxy_set_header X-Forwarded-Proto https;
        proxy_buffering off;
        proxy_request_buffering off;
        proxy_read_timeout 3600s;
    }
}
EOF
}

reload_nginx() {
  local report
  report=$(nginx -t 2>&1) || die "nginx -t: $report"
  [[ $report != *'conflicting server name'* ]] || die 'Этот server_name уже занят'
  systemctl reload nginx
}

configure_https() {
  [[ $TLS != proxy-only ]] || return 0
  local site=/etc/nginx/sites-available/svyaz-node enabled=/etc/nginx/sites-enabled/svyaz-node
  local main=/etc/nginx/nginx.conf stream=/etc/nginx/svyaz-stream.conf file backup version help
  local -a acme=(--non-interactive --agree-tos --webroot -w /var/www/svyaz-acme --cert-name "$DOMAIN" --keep-until-expiring --deploy-hook 'systemctl reload nginx')
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -y
  if ! command -v nginx >/dev/null; then apt-get install -y nginx; fi
  systemctl enable --now nginx
  if [[ -n $TURN_HOST ]]; then
    if ! nginx -V 2>&1 | grep -q -- '--with-stream '; then apt-get install -y libnginx-mod-stream; fi
    nginx -V 2>&1 | grep -q -- '--with-stream_ssl_preread_module' || die 'Нет ngx_stream_ssl_preread_module'
  elif [[ -e $stream ]]; then
    die 'Повторите с прежним --turn-tls HOST'
  fi
  nginx -t
  [[ ! -L $site && ! -L $stream && ! -L $main ]] || die 'Нестандартные ссылки nginx: используйте proxy-only'
  if [[ -e $stream ]]; then grep -Fq 'map $ssl_preread_server_name $svyaz_backend {' "$stream" || die 'Чужой stream: используйте proxy-only'; fi
  [[ ! -e $enabled || $(readlink "$enabled") == "$site" ]] || die 'Занят sites-enabled/svyaz-node'
  if [[ -e $site ]]; then grep -Eq '^# managed by svyaz-node|^map \$uri \$svyaz_node_skip_log_' "$site" || die 'Чужой vhost svyaz-node'; fi
  nginx_paths=("$site" "$enabled")
  if [[ -n $TURN_HOST ]]; then nginx_paths+=("$main" "$stream"); fi
  backup=$(mktemp -d /etc/nginx/svyaz-backup.XXXXXXXX)
  for file in "${nginx_paths[@]}"; do
    if [[ -e $file || -L $file ]]; then cp -a --parents "$file" "$backup"; fi
  done
  nginx_backup=$backup
  say "Бэкап Nginx: $backup"
  install -d /var/www/svyaz-acme
  if [[ ! -s /etc/letsencrypt/live/$DOMAIN/fullchain.pem || ! -f $site ]] || ! grep -Fq "server_name $DOMAIN $TURN_HOST;" "$site"; then
    render_site no >"$site"
    ln -sfnT "$site" "$enabled"
    reload_nginx
  fi
  if [[ -n $EMAIL ]]; then acme+=(--email "$EMAIL"); else acme+=(--register-unsafely-without-email); fi
  if [[ $TLS == ip ]]; then
    apt-get install -y python3-venv
    python3 -m venv /opt/svyaz-certbot
    /opt/svyaz-certbot/bin/pip install 'certbot>=5.4,<6'
    local cb=/opt/svyaz-certbot/bin/certbot
    version=$("$cb" --version)
    help=$("$cb" --help all)
    [[ $version =~ ^certbot\ 5\.([0-9]+)\. && ${BASH_REMATCH[1]} -ge 4 && $help == *--ip-address* && $help == *--preferred-profile* ]] || die "Certbot IP не поддержан: $version; используйте sslip"
    "$cb" certonly "${acme[@]}" --ip-address "$DOMAIN" --preferred-profile shortlived
    cat >/etc/systemd/system/svyaz-certbot.service <<EOF
[Service]
Type=oneshot
ExecStart=$cb renew --cert-name $DOMAIN --quiet --deploy-hook "systemctl reload nginx"
EOF
    cat >/etc/systemd/system/svyaz-certbot.timer <<'EOF'
[Timer]
OnCalendar=*-*-* 00,06,12,18:00:00
RandomizedDelaySec=15m
Persistent=true
[Install]
WantedBy=timers.target
EOF
    systemctl daemon-reload
    systemctl enable --now svyaz-certbot.timer
  else
    if ! command -v certbot >/dev/null; then apt-get install -y certbot; fi
    if [[ -n $TURN_HOST ]]; then acme+=(-d "$TURN_HOST" --expand); fi
    certbot certonly "${acme[@]}" -d "$DOMAIN"
    systemctl enable --now certbot.timer
  fi
  if [[ -n $TURN_HOST ]]; then
    render_stream >"$stream"
    grep -Fxq "include $stream;" "$main" || printf '\ninclude %s;\n' "$stream" >>"$main"
  fi
  render_site yes >"$site"
  ln -sfnT "$site" "$enabled"
  reload_nginx
}

# BEGIN INSTALL
trap 'cleanup 9>&-' EXIT
parse_options "$@"
if ((EUID)); then
  command -v sudo >/dev/null || die 'Нужны root или sudo'
  die 'Запустите через sudo'
fi
stage check 'Проверка VPS'
linkfile=''
exec 9>/run/svyaz-update.lock
flock -n 9 || die 'Уже выполняется установка или обновление'
{
read_secret
if [[ -t 0 && $SETUP_STDIN == 0 ]]; then
  if [[ -z $TLS$DOMAIN$PUBLIC_URL_INPUT && ! -f $ENV_FILE ]]; then
    read -rp "$(tr_msg 'HTTPS (domain/ip/sslip/proxy-only) [ip]:') " TLS
    TLS=${TLS:-ip}
    if [[ $TLS == domain ]]; then read -rp "$(tr_msg 'Домен:') " DOMAIN; fi
  fi
  if [[ $AUTO_UPDATE == keep ]]; then
    read -rp "$(tr_msg 'Ночные обновления [Y/n]?') " answer || answer=keep
    case $answer in ''|[yY]|yes|[дД]|да) AUTO_UPDATE=yes;; [nN]|no|[нН]|нет) AUTO_UPDATE=no;; esac
  fi
fi
if [[ -n ${SVYAZ_DNS_HOOK:-} ]]; then
  [[ $SVYAZ_DNS_HOOK == /* && -f $SVYAZ_DNS_HOOK && -x $SVYAZ_DNS_HOOK && ! -L $SVYAZ_DNS_HOOK && $(stat -c '%u:%a' "$SVYAZ_DNS_HOOK") =~ ^0:[57][0154][0154]$ ]] || die 'Нужен доверенный DNS hook root без записи для группы и остальных'
  is_ipv4 "$EXTERNAL_IP_ARG" || die 'Для DNS hook нужен --ip IPv4'
  TLS=domain
fi
if [[ -z $TLS ]]; then
  TLS=proxy-only
  if [[ -n $DOMAIN ]]; then TLS=domain; elif [[ ${SVYAZ_SSH_INSTALL:-} == 1 ]]; then TLS=ip; fi
fi
case $TLS in
  domain) [[ -n $DOMAIN || -n ${SVYAZ_DNS_HOOK:-} ]] || die 'Укажите --domain';;
  ip|sslip) [[ -z $DOMAIN ]] || die 'Не указывайте домен с ip/sslip';;
  proxy-only) ;;
  *) die 'TLS: domain, ip, sslip, proxy-only';;
esac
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
if [[ -n $TURN_HOST ]]; then
  [[ $TLS == domain && ${TURN_HOST,,} != "$DOMAIN" ]] && is_domain "$TURN_HOST" || die 'Нужен отдельный TURN домен и --tls domain'
fi
if [[ -n $EXTERNAL_TURN ]]; then
  [[ -f $ENV_DIR/external-turn.key && ! -L $ENV_DIR/external-turn.key && $(stat -c %a "$ENV_DIR/external-turn.key") == 600 ]] || die 'Создайте /etc/svyaz-node/external-turn.key (0600)'
fi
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

for tool in ss systemctl python3 openssl; do command -v "$tool" >/dev/null || die "нужен $tool (ss входит в iproute2)"; done
[[ $(df -Pk /var | awk 'END{print $4}') -ge 524288 ]] || die 'Мало места на диске: нужно 512 MiB'
[[ $(awk '/^MemTotal:/{print $2}' /proc/meminfo) -ge 393216 ]] || die 'Мало RAM: нужно 384 MiB'
check_ports
curl -fsSIL --max-time 25 "$RELEASE_URL/SHA256SUMS.txt.sig" >/dev/null || die 'Недоступен подписанный релиз GitHub'
stage download 'Загрузка релиза'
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

# Verify before executing any downloaded code. Preserve the installed trust anchor.
for sums in SHA256SUMS.txt SHA256SUMS.txt.sig; do
  curl -fsSL --retry 2 -o "$TMP_DIR/$sums" "$RELEASE_URL/$sums"
done
if [[ -x $BINARY ]] && [[ $("$BINARY" --help) == *release-verify* ]]; then
  "$BINARY" release-verify --file "$TMP_DIR/SHA256SUMS.txt" --sig "$TMP_DIR/SHA256SUMS.txt.sig"
else
  # RFC 8410 SubjectPublicKeyInfo + messeger_shared::SERVER_RELEASE_PUBKEY_B64
  { printf '\x30\x2a\x30\x05\x06\x03\x2b\x65\x70\x03\x21\x00';
    echo 'TSOiigh/NsJuUPAyQDGDFmUscCxJUFvG9cLwwFT2Df4=' | base64 -d; } >"$TMP_DIR/public.der"
  tr -d '\r\n' <"$TMP_DIR/SHA256SUMS.txt.sig" | base64 -d >"$TMP_DIR/signature"
  openssl pkeyutl -verify -rawin -pubin -keyform DER -inkey "$TMP_DIR/public.der" \
    -in "$TMP_DIR/SHA256SUMS.txt" -sigfile "$TMP_DIR/signature" || die 'Ошибка подписи релиза (нужен OpenSSL 3)'
fi
(
  cd "$TMP_DIR"
  for file in "$ASSET" "$WEB_ASSET"; do
    if [[ $file == "$WEB_ASSET" && $WEB_DOWNLOADED == 0 ]]; then continue; fi
    awk -v file="$file" '$2 == file && NF==2 {print; n++} END {exit n!=1}' SHA256SUMS.txt | sha256sum -c -
  done
)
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

EXISTING_TURN_PUBLIC_IP="$(read_env_value TURN_PUBLIC_IP)"
EXISTING_SFU_PUBLIC_IP="$(read_env_value SFU_PUBLIC_IP)"

HTTP_PORT="${HTTP_PORT_INPUT:-${EXISTING_PORT:-8443}}"
NODE_NAME="${NODE_NAME_INPUT:-${EXISTING_NODE_NAME:-}}"
if [[ -z $NODE_NAME ]]; then
  if [[ $SVYAZ_LANGUAGE == ru ]]; then NODE_NAME='Узел Связь'; else NODE_NAME='Svyaz node'; fi
fi
REGISTRATION_MODE="${REGISTRATION_MODE_INPUT:-${EXISTING_REGISTRATION:-invite_only}}"
PUBLIC_URL="${PUBLIC_URL_INPUT:-${EXISTING_PUBLIC_URL:-}}"

EXTERNAL_IP="${EXTERNAL_IP_ARG:-${EXISTING_TURN_PUBLIC_IP:-${EXISTING_SFU_PUBLIC_IP:-}}}"
if [ -z "${EXTERNAL_IP}" ]; then
  EXTERNAL_IP="$(detect_external_ip || true)"
fi
[ -n "${EXTERNAL_IP}" ] || die "не удалось определить внешний IPv4 — передайте --ip <ipv4>"
say "Внешний IP для SFU/TURN: ${EXTERNAL_IP}"

case $TLS in
  ip) DOMAIN=$EXTERNAL_IP;;
  sslip) DOMAIN=$EXTERNAL_IP.sslip.io; warn 'Общие лимиты Let’s Encrypt для sslip.io могут быть исчерпаны';;
esac
if [[ -n $DOMAIN ]]; then PUBLIC_URL=https://$DOMAIN; fi
[[ $HTTP_PORT =~ ^[1-9][0-9]{0,4}$ && $HTTP_PORT -le 65535 ]] || die 'Проверьте порт HTTP'
check_backend_ports
if [[ -n $setup_secret || $PRIVATE_SETUP == 1 || -n $TURN_HOST || ! -f $ENV_FILE ]]; then
  [[ $("$OPT_STAGE/server" --help) == *--setup-stdin* ]] || die 'Нужен новый релиз с поддержкой --setup-stdin'
fi
stage https 'HTTPS и порты'
if [[ -n ${SVYAZ_DNS_HOOK:-} ]]; then
  DOMAIN=$("$SVYAZ_DNS_HOOK" "$EXTERNAL_IP")
  DOMAIN=${DOMAIN,,}
  is_domain "$DOMAIN" && [[ $DOMAIN != "${TURN_HOST,,}" ]] || die 'DNS hook вернул некорректное имя'
  PUBLIC_URL=https://$DOMAIN
fi
firewall
configure_https
stage service 'Запуск службы'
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
# Svyaz node configuration. Keep this file private (0640 root:${SYSTEM_GROUP}).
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
# Existing secrets remain valid. Fresh nodes generate their private relay key.
if [[ -n $MAX_DISK ]]; then
  set_env_var "$ENV_STAGE/server.env" SVYAZ_MEDIA_RETENTION_MODE max_disk_gb
  set_env_var "$ENV_STAGE/server.env" SVYAZ_MEDIA_MAX_DISK_GB "$MAX_DISK"
fi
if [[ -n $TURN_HOST ]]; then
  set_env_var "$ENV_STAGE/server.env" TURN_TCP_BIND 127.0.0.1:5349
  set_env_var "$ENV_STAGE/server.env" TURN_TLS_HOST "$TURN_HOST"
fi
if [[ -n $EXTERNAL_TURN ]]; then
  chown "$SYSTEM_USER" "$ENV_DIR/external-turn.key"
  set_env_var "$ENV_STAGE/server.env" MESSEGER_TURN_URLS "$EXTERNAL_TURN"
  set_env_var "$ENV_STAGE/server.env" SVYAZ_EXTERNAL_TURN_SECRET_FILE "$ENV_DIR/external-turn.key"
fi
if [[ $AUTO_UPDATE != keep ]]; then set_env_var "$ENV_STAGE/server.env" SVYAZ_AUTO_UPDATE "$AUTO_UPDATE"; fi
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
  if curl -fsS --max-time 3 "http://127.0.0.1:${HTTP_PORT}/api/node/info" >"$TMP_DIR/info" 2>&1; then
    NODE_READY=1
    break
  fi
  sleep 1
done
if [ "${NODE_READY}" != "1" ]; then
  systemctl --no-pager status "${SERVICE_NAME}.service" >&2 || true
  die "узел не ответил на http://127.0.0.1:${HTTP_PORT}/api/node/info"
fi
if [[ $TLS != proxy-only ]]; then
  curl --noproxy '*' -fsS --retry 3 --max-time 10 --resolve "$DOMAIN:443:127.0.0.1" "https://$DOMAIN/api/node/info" -o "$TMP_DIR/https"
  python3 -c 'import json,sys; a,b=[json.load(open(f))["node_id"] for f in sys.argv[1:]]; sys.exit(a!=b)' "$TMP_DIR/info" "$TMP_DIR/https" || die 'HTTPS указывает на другой узел'
fi
nginx_backup=''
SWITCHING=0
systemctl enable "${SERVICE_NAME}.service" >/dev/null 2>&1 || true

# Bundled for curl | bash, including installs pinned to older releases.
# deploy/test-update.sh checks these copies against deploy/svyaz-update*.
[[ -n ${TMP_DIR:-} ]] || TMP_DIR="$(mktemp -d)"
cat >"${TMP_DIR}/svyaz-update.sh" <<'SVYAZ_FILE_0'
#!/usr/bin/env bash
# Manual: sudo svyaz-update. Nightly: svyaz-update --auto.
set -euo pipefail

SVYAZ_LANGUAGE=${SVYAZ_LANG:-${LC_ALL:-${LC_MESSAGES:-${LANG:-C}}}}
[[ ${SVYAZ_LANGUAGE,,} == ru* ]] && SVYAZ_LANGUAGE=ru || SVYAZ_LANGUAGE=en
contains_non_ascii() { printf '%s' "$1" | LC_ALL=C grep -q '[^ -~]'; }
tr_msg() {
  [[ $SVYAZ_LANGUAGE == en ]] || { printf '%s' "$*"; return; }
  case $* in
    'Не удалось проверить звонки, обновление отменено') printf '%s' 'Could not check active calls; update cancelled';;
    'Активных звонков: '*) local count=${*#Активных звонков: }; printf 'Active calls: %s. Update postponed.' "${count%%.*}";;
    'Нет однозначной контрольной суммы '*) printf 'Missing unique checksum for %s' "${*#Нет однозначной контрольной суммы }";;
    'Некорректный SHA256: '*) printf 'Invalid SHA256: %s' "${*#Некорректный SHA256: }";;
    'Не удалось удалить '*) printf 'Could not remove %s' "${*#Не удалось удалить }";;
    'Откат обновления…') printf '%s' 'Rolling back update...';;
    'Ошибка отката, сохранён '*) printf 'Rollback failed; retained %s' "${*#Ошибка отката, сохранён }";;
    'Узел обновлён до '* ) printf 'Node updated to %s' "${*#Узел обновлён до }";;
    'Узел не подтвердил версию '*)
      local detail=${*#Узел не подтвердил версию } version seconds
      version=${detail%% за *}
      seconds=${detail#* за }; seconds=${seconds% секунд}
      printf 'Node did not confirm version %s within %s seconds' "$version" "$seconds";;
    'Запустите sudo svyaz-update') printf '%s' 'Run sudo svyaz-update';;
    'Использование: svyaz-update [--auto] [--lang en|ru]') printf '%s' 'Usage: svyaz-update [--auto] [--lang en|ru]';;
    'Уже выполняется установка или обновление') printf '%s' 'An install or update is already running';;
    'Установите python3') printf '%s' 'Install python3';;
    'Автообновление отключено в server.env') printf '%s' 'Automatic updates are disabled in server.env';;
    'Проверьте SVYAZ_PORT и SVYAZ_DATA_DIR') printf '%s' 'Check SVYAZ_PORT and SVYAZ_DATA_DIR';;
    'Нестандартный SVYAZ_WEB_DIR: '*) printf 'Non-standard SVYAZ_WEB_DIR: %s' "${*#Нестандартный SVYAZ_WEB_DIR: }";;
    'Неизвестная версия сервера') printf '%s' 'Unknown server version';;
    'Некорректная версия релиза') printf '%s' 'Invalid release version';;
    'Узел актуален: '*) printf 'Node is up to date: %s' "${*#Узел актуален: }";;
    'Новая ветка '*) printf 'New release branch %s' "${*#Новая ветка }";;
    'Версия '*)
      local detail=${*#Версия }
      if [[ $detail == *' ранее откатилась; пропуск автообновления' ]]; then
        printf 'Version %s previously rolled back; skipping automatic update' "${detail%% ранее откатилась; пропуск автообновления}"
      else
        printf 'Version %s' "$detail"
      fi;;
    'Автообновление отключено для '*) printf 'Automatic updates are disabled for %s' "${*#Автообновление отключено для }";;
    'Неподдерживаемая архитектура') printf '%s' 'Unsupported architecture';;
    'SHA256 сервера расходится с latest.json') printf '%s' 'Server SHA256 does not match latest.json';;
    'Версия бинарника не совпадает') printf '%s' 'Binary version does not match the release';;
    'Нет index.html') printf '%s' 'index.html is missing';;
    'SQLite: недопустимая символьная ссылка') printf '%s' 'SQLite: symbolic links are not allowed';;
    'Нет резервной копии server.db') printf '%s' 'Missing server.db backup';;
    *) if contains_non_ascii "$*"; then printf '%s' 'Untranslated updater message (check input and logs)'; else printf '%s' "$*"; fi;;
  esac
}
say() { printf '%s\n' "$(tr_msg "$*")"; }

valid_version() { [[ $1 =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]]; }
newer() { [[ $1 != "$2" && $(printf '%s\n' "$1" "$2" | sort -V | tail -1) == "$1" ]]; }
same_branch() { [[ ${1%.*} == "${2%.*}" ]]; }
auto_update_disabled() { case ${1,,} in 0|false|no) return 0 ;; *) return 1 ;; esac; }
die() { if [[ $SVYAZ_LANGUAGE == en ]]; then echo "svyaz-update: $(tr_msg "$*")" >&2; else echo "svyaz-update: $*" >&2; fi; exit 1; }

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
    say "Активных звонков: $count. Обновление отложено."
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
  rm -rf -- "$tmp" || { if [[ $SVYAZ_LANGUAGE == en ]]; then echo "Could not remove $tmp" >&2; else echo "Не удалось удалить $tmp" >&2; fi; }
  if [[ $switching == 1 ]]; then
    say "Откат обновления…" >&2
    rollback || { if [[ $SVYAZ_LANGUAGE == en ]]; then echo "Rollback failed; retained $stage" >&2; else echo "Ошибка отката, сохранён $stage" >&2; fi; exit 1; }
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
      say "Узел обновлён до v$latest"
      return 0
    fi
    sleep 0.5
  done
  die "Узел не подтвердил версию $latest за 45 секунд"
}

main() {
  local usage='Использование: svyaz-update [--auto] [--lang en|ru]' help=0
  auto=0
  while (($#)); do
    case $1 in
      --auto) auto=1 ;;
      --lang) [[ ${2:-} == en || ${2:-} == ru ]] || die "$usage"; SVYAZ_LANGUAGE=$2; shift ;;
      --lang=en|--lang=ru) SVYAZ_LANGUAGE=${1#*=} ;;
      --help|-h) help=1 ;;
      *) die "$usage" ;;
    esac
    shift
  done
  if ((help)); then say "$usage"; return; fi
  [[ $EUID == 0 ]] || die "Запустите sudo svyaz-update"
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
    say "Автообновление отключено в server.env"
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
  if ! newer "$latest" "$current"; then say "Узел актуален: $current"; exit 0; fi
  if (( auto )); then
    if ! same_branch "$latest" "$current"; then say "Новая ветка $latest: sudo svyaz-update"; exit 0; fi
    if [[ -f $failed_version_file ]] && IFS= read -r failed_version <"$failed_version_file" && [[ $failed_version == "$latest" ]]; then
      say "Версия $latest ранее откатилась; пропуск автообновления"
      exit 0
    fi
    if [[ ${meta[3]} != yes ]]; then say "Автообновление отключено для $latest"; exit 0; fi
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

stage connect 'Подключение'
if [[ $("$BINARY" --help) == *diagnose-ports* ]]; then
  "$BINARY" diagnose-ports >"$TMP_DIR/diagnostics.json"
fi
SETUP_ENV=(
  "SVYAZ_LANG=$SVYAZ_LANGUAGE"
  "SVYAZ_BIND=127.0.0.1"
  "SVYAZ_PORT=${HTTP_PORT}"
  "SVYAZ_DATA_DIR=${DATA_DIR}"
  "SVYAZ_NODE_NAME=${NODE_NAME}"
)
[ -n "${PUBLIC_URL}" ] && SETUP_ENV+=("SVYAZ_PUBLIC_URL=${PUBLIC_URL}")

if python3 -c 'import json,sys; sys.exit(not json.load(open(sys.argv[1]))["setup_required"])' "$TMP_DIR/info"; then
  setup_cmd=(runuser -u "$SYSTEM_USER" -- env "${SETUP_ENV[@]}" "$BINARY" --data-dir "$DATA_DIR" --print-setup)
  if [[ -n $setup_secret ]]; then
    send_setup
  elif [[ -t 1 && $PRIVATE_SETUP == 0 ]]; then
    "${setup_cmd[@]}"
  else
    linkfile=$(mktemp /run/svyaz-link.XXXXXXXX)
    "${setup_cmd[@]}" | awk '/svyaz(-node)?:\/\/setup\?/{print $NF}' >"$linkfile"
    [[ -s $linkfile ]] || die 'Не удалось создать ссылку настройки'
    mv -Tf "$linkfile" /run/svyaz-setup.link
    say 'Ссылка для root: /run/svyaz-setup.link — удалите после чтения'
  fi
fi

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
say "Проверьте внешний фаервол провайдера: доступность из Интернета не проверялась."
say "Страница поддержки проекта на Boosty: https://boosty.to/svyaznode"
result "$TMP_DIR/info"
} 9>&-
