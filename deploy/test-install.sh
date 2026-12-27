#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
if ! python3 --version >/dev/null 2>&1; then python3() { python "$@"; }; fi
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
grep -q '^stage()' install.sh
source <(sed '/^# BEGIN INSTALL$/,$d' install.sh)
[[ -z ${SVYAZ_LANG:-} || $SVYAZ_LANGUAGE == "$SVYAZ_LANG" ]]
(
  unset SVYAZ_LANG
  LC_ALL=C LANG=en_US.UTF-8
  select_language
  [[ $SVYAZ_LANGUAGE == en ]]
  SVYAZ_LANG=ru
  select_language
  [[ $SVYAZ_LANGUAGE == ru ]]
)
select_language ru
[[ $(usage) == 'Использование: install.sh'* ]]
parse_options --lang en
[[ $(usage) == 'Usage: install.sh'* ]]
[[ $SVYAZ_LANGUAGE == en && $(tr_msg 'Проверка VPS') == 'Checking VPS' ]]
[[ $(stage check 'Проверка VPS') == 'SVYAZ_STAGE=check:running:Checking VPS' ]]
# Exercise display strings with inert placeholders; never evaluate installer code.
while IFS= read -r message; do
  translated=$(tr_msg "$message")
  if [[ $translated == Untranslated* ]] || LC_ALL=C grep -q $'[\xd0\xd1]' <<<"$translated"; then
    echo "Missing installer translation: $message" >&2
    exit 1
  fi
done < <(python3 - <<'PY'
import re
source = open('install.sh', encoding='utf8').read().split('SVYAZ_FILE_0')
for _, text in re.findall(r'''\b(?:die|warn|say|tr_msg|stage \w+) (["'])(.*?)\1''', source[0] + source[-1]):
    if re.search('[А-Яа-яЁё]', text): print(text)
PY
)
[[ $(tr_msg 'TCP 443 занят (caddy), конфигурация сохранена без изменений') == 'TCP port 443 is occupied by caddy; configuration was left unchanged' ]]
[[ $(tr_msg 'Незнакомое сообщение') == 'Untranslated installer message (check input and logs)' ]]
[[ $(stage check 'Незнакомое сообщение') == 'SVYAZ_STAGE=check:running:Untranslated installer message (check input and logs)' ]]
(
  SVYAZ_LANGUAGE=en TLS=domain TURN_HOST=''
  ss() { [[ $* != *443* ]] || echo 'users:(("caddy",pid=4))'; }
  if output=$(check_ports 2>&1); then exit 1; fi
  [[ $output == *'TCP port 443 is occupied by caddy; configuration was left unchanged'* ]]
  ! contains_non_ascii "$output"
)
parse_options --lang=ru
[[ $SVYAZ_LANGUAGE == ru && $(tr_msg 'Проверка VPS') == 'Проверка VPS' ]]
[[ $(stage check 'Проверка VPS') == 'SVYAZ_STAGE=check:running:Проверка VPS' ]]
(
  export SVYAZ_TLS=domain SVYAZ_DOMAIN=chat.example.org SVYAZ_AUTO_UPDATE=0 SVYAZ_MEDIA_MAX_DISK_GB=8
  source <(sed '/^# BEGIN INSTALL$/,$d' install.sh)
  parse_options --email ops@example.org
  [[ $TLS == domain && $DOMAIN == chat.example.org && $MAX_DISK == 8 && $AUTO_UPDATE == no ]]
)
if (parse_options --max-disk-gb '7;false') 2>/dev/null; then exit 1; fi
if (parse_options --external-turn 'turns:user:pass@relay.example.org:443') 2>/dev/null; then exit 1; fi
parse_options --tls sslip --ip 192.0.2.1 --max-disk-gb 4 --no-auto-update
[[ $TLS == sslip && $MAX_DISK == 4 && $AUTO_UPDATE == no ]]
for name in nginx caddy traefik docker-proxy; do
  [[ $(proxy_kind "users:((\"$name\",pid=4))") == "$name" ]]
done
[[ $(proxy_kind '') == free ]]
stage check ok | grep -q '^SVYAZ_STAGE=check:running:ok'
DOMAIN=chat.example.org TURN_HOST=turn.example.org
render_stream >"$tmp/stream"
grep -q 'ssl_preread on' "$tmp/stream"
render_site yes >"$tmp/site"
grep -q 'server_name chat.example.org;' "$tmp/site"
grep -q 'proxy_protocol' "$tmp/site"
(
  TURN_HOST=''
  render_site yes >"$tmp/plain"
  grep -q 'listen 443 ssl;' "$tmp/plain"
  ss() { echo 'users:(("nginx",pid=1))'; }
  if (check_ports) >/dev/null 2>&1; then exit 1; fi # also occupies UDP
  ss() { if [[ $* == *443* ]]; then echo 'users:(("nginx",pid=1))'; fi; }
  check_ports >/dev/null
  ss() { :; }
  check_ports
  ss() { if [[ $* == *8443* ]]; then echo 'users:(("other",pid=4))'; fi; }
  if (check_backend_ports) >/dev/null 2>&1; then exit 1; fi
  nginx() { return 1; }
  systemctl() { echo "$*" >>"$tmp/reloads"; }
  if (reload_nginx) 2>/dev/null; then exit 1; fi
  [[ ! -e $tmp/reloads ]]
  nginx() { :; }
  nginx_backup=$tmp/backup
  nginx_paths=("$tmp/site" "$tmp/stream")
  mkdir -p "$nginx_backup$tmp"
  echo previous >"$nginx_backup$tmp/site"
  cleanup
  [[ $(<"$tmp/site") == previous && ! -e $tmp/stream && $(<"$tmp/reloads") == 'reload nginx' ]]
)
ss() { [[ $* != *443* ]] || echo 'users:(("caddy",pid=1))'; }
if (check_ports) 2>/dev/null; then exit 1; fi
TLS=proxy-only
check_ports
token=$(head -c32 /dev/urandom | od -An -tx1 | tr -d ' \n')
SETUP_STDIN=1
if (read_secret <<<short) 2>/dev/null; then exit 1; fi
(
  SETUP_STDIN=0 TOKEN_FILE=$tmp/once
  printf '%s\n' "$token" >"$TOKEN_FILE"
  stat() { echo 600:0:1; } # Git Bash has no POSIX mode semantics
  read_secret
  [[ $setup_secret == "$token" && ! -e $TOKEN_FILE ]]
)
read_secret <<<"$token"
[[ $setup_secret == "$token" ]]
runuser() {
  [[ $* != *"$token"* ]] || exit 1
  IFS= read -r received
  [[ $received == "$token" ]]
}
setup_cmd=(runuser -u test -- svyaz-server --print-setup)
send_setup
PUBLIC_URL=https://chat.example.org
TMP_DIR=$tmp
echo '{"node_id":"abc","version":"1.0.2","setup_required":true}' >"$tmp/info"
(
  PRIVATE_SETUP=1
  mktemp() { command mktemp "$tmp/link.XXXXXXXX"; }
  mv() { [[ $3 == /run/svyaz-setup.link ]] && command mv "$2" "$tmp/link"; }
  read_secret <<<"$token"
  send_setup >"$tmp/private-out"
  [[ ! -s $tmp/private-out && $(<"$tmp/link") == *"node_id=abc&token=$token"* ]]
)
SVYAZ_LANGUAGE=en
result "$tmp/info" >"$tmp/out"
grep -q '^SVYAZ_RESULT=' "$tmp/out"
[[ $(<"$tmp/out") == *'"url":"https://chat.example.org"'* && $(<"$tmp/out") == *'"version":"1.0.2"'* ]]
[[ $(<"$tmp/out") != *"$token"* ]]
SVYAZ_LANGUAGE=ru
result "$tmp/info" >"$tmp/out-ru"
cmp "$tmp/out" "$tmp/out-ru"
grep -q '^SVYAZ_RESULT=' "$tmp/out-ru"
[[ $(<"$tmp/out-ru") == *'"url":"https://chat.example.org"'* && $(<"$tmp/out-ru") == *'"version":"1.0.2"'* ]]
echo '{"node_id":"abc","version":"1.0.2","setup_required":false}' >"$tmp/info"
result "$tmp/info" | grep -q '"setup":null'
echo 'install tests OK'
