#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
source ./svyaz-update.sh
cmp ../install.sh install.sh
files=(svyaz-update.sh svyaz-update.service.example svyaz-update.timer.example)
for i in "${!files[@]}"; do
  awk -v end="SVYAZ_FILE_$i" '$0 == end {exit} copy {print} index($0, end) {copy=1}' install.sh |
    cmp - "${files[i]}"
done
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
  (set -e; trap cleanup EXIT; switch_release)
  rc=$?
  set -e
  if [[ $health != "$latest" ]]; then
    [[ $rc != 0 && $(<"$binary") == old && $(<"$web/index.html") == old ]]
    [[ $(<"$db") == old && $(<"$db-wal") == wal && ! -e $db-shm ]]
    [[ $(tail -1 "$sandbox/events") == start ]]
  else
    [[ $rc == 0 && $(<"$binary") == new && $(<"$web/index.html") == new ]]
    [[ $(<"$db") == migrated ]]
  fi
done
