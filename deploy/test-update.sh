#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
source ./svyaz-update.sh
test_language=$SVYAZ_LANGUAGE
[[ $(main --lang en --help) == 'Usage: svyaz-update'* ]]
[[ $(main --lang ru --help) == 'Использование: svyaz-update'* ]]
SVYAZ_LANGUAGE=en
[[ $(tr_msg 'Неизвестная версия сервера') == 'Unknown server version' ]]
[[ $(tr_msg 'Случайная ошибка') == 'Untranslated updater message (check input and logs)' ]]
[[ $(tr_msg 'Узел не подтвердил версию 0.6.5 за 45 секунд') == 'Node did not confirm version 0.6.5 within 45 seconds' ]]
SVYAZ_LANGUAGE=ru
[[ $(tr_msg 'Неизвестная версия сервера') == 'Неизвестная версия сервера' ]]
SVYAZ_LANGUAGE=$test_language
cmp ../install.sh install.sh
files=(svyaz-update.sh svyaz-update.service.example svyaz-update.timer.example)
for i in "${!files[@]}"; do
  awk -v end="SVYAZ_FILE_$i" '$0 == end {exit} copy {print} index($0, end) {copy=1}' install.sh |
    cmp - "${files[i]}"
done
[[ $(<svyaz-update-trigger.path.example) == *PathExists=/var/lib/svyaz-node/update.request* ]]
[[ $(<svyaz-update-trigger.service.example) == *'ExecStartPre=/bin/rm -f -- /var/lib/svyaz-node/update.request'* ]]
for value in 0 false no FALSE No 1 yes; do
  if [[ $value == 0 || ${value,,} == false || ${value,,} == no ]]; then
    auto_update_disabled "$value"
  else
    if auto_update_disabled "$value"; then exit 1; fi
  fi
done
auto_check_line=$(awk '/auto_update_disabled "\$auto_update"/ {print NR; exit}' svyaz-update.sh)
metadata_download_line=$(awk '/download "\$feed\/latest.json"/ {print NR; exit}' svyaz-update.sh)
[[ -n $auto_check_line && -n $metadata_download_line && $auto_check_line -lt $metadata_download_line ]]
env_file=$(mktemp)
printf 'SVYAZ_AUTO_UPDATE=false\nSVYAZ_PORT=8088\n' >"$env_file"
[[ $(setting SVYAZ_AUTO_UPDATE) == false && $(setting SVYAZ_PORT) == 8088 ]]
rm -f -- "$env_file"
newer 0.6.10 0.6.9
if newer 0.6.9 0.6.10 || newer 0.6.9 0.6.9; then exit 1; fi
same_branch 0.6.10 0.6.9
if same_branch 0.7.0 0.6.9 || same_branch 1.6.10 0.6.9; then exit 1; fi
if valid_version '0.6.9-rc1' || valid_version '0.6.x'; then exit 1; fi

# Exercise real renames, SQLite snapshot and cleanup without touching systemd.
sandbox=$(mktemp -d)
trap 'rm -rf -- "$sandbox"' EXIT
unit=mock.service
latest=0.6.5
failed_version_file=$sandbox/failed-update-version
binary=$sandbox/server web=$sandbox/web db=$sandbox/server.db
echo old >"$binary"
mkdir "$web"
echo old >"$web/index.html"
echo old >"$db"
echo wal >"$db-wal"
systemctl() {
  echo "$1" >>"$sandbox/events"
  if [[ $1 == start && $(<"$binary") == new ]]; then
    echo migrated >"$db"
    rm -f "$db-wal"
    echo shm >"$db-shm"
  fi
}
local_api() { echo "$health"; }
sleep() { SECONDS=$((SECONDS + 16)); }
for health in 0.6.4 0.6.5; do
  stage=$(mktemp -d "$sandbox/rollback.XXXXXX")
  tmp=$(mktemp -d "$sandbox/download.XXXXXX")
  mkdir "$stage/web"
  echo new >"$stage/server"
  echo new >"$stage/web/index.html"
  switching=0 db_changed=0
  set +e
  out=$( (set -e; trap cleanup EXIT; switch_release) 2>&1 )
  rc=$?
  set -e
  if [[ $health != "$latest" ]]; then
    if [[ $SVYAZ_LANGUAGE == en ]]; then
      [[ $out == *'Node did not confirm version 0.6.5 within 45 seconds'* ]]
      ! contains_non_ascii "$out"
    else
      [[ $out == *'Узел не подтвердил версию 0.6.5 за 45 секунд'* ]]
    fi
    [[ $rc != 0 && $(<"$binary") == old && $(<"$web/index.html") == old ]]
    [[ $(<"$db") == old && $(<"$db-wal") == wal && ! -e $db-shm ]]
    [[ $(tail -1 "$sandbox/events") == start ]]
    [[ $(<"$failed_version_file") == "$latest" ]]
    # A missing replacement must not prevent recovery of the previous web tree.
    stage=$(mktemp -d "$sandbox/missing-web.XXXXXX")
    mv "$web" "$stage/old-web"
    rollback
    [[ $(<"$web/index.html") == old ]]
  else
    [[ $rc == 0 && $(<"$binary") == new && $(<"$web/index.html") == new ]]
    [[ $(<"$db") == migrated ]]
    [[ ! -e $failed_version_file ]]
  fi
done
