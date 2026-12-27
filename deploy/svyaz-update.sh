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
