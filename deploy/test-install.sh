#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
if ! python3 --version >/dev/null 2>&1; then python3() { python "$@"; }; fi
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
grep -q '^stage()' install.sh
source <(sed '/^# BEGIN INSTALL$/,$d' install.sh)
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
ss() { [[ $* != *443* ]] || echo 'users:(("caddy",pid=1))'; }
if (check_ports) 2>/dev/null; then exit 1; fi
TLS=proxy-only
check_ports
token=$(head -c32 /dev/urandom | od -An -tx1 | tr -d ' \n')
SETUP_STDIN=1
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
echo '{"node_id":"abc","version":"1.0.2","setup_required":true}' >"$tmp/info"
result "$tmp/info" >"$tmp/out"
grep -q '^SVYAZ_RESULT=' "$tmp/out"
[[ $(<"$tmp/out") != *"$token"* ]]
echo 'install tests OK'
