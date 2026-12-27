#!/usr/bin/env bash
# Use only trusted, local, previous macOS releases and a fresh temporary data root.
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
new="$PWD/target/debug/mysql-watch"
[[ -x "$new" && $(uname -sm) = 'Darwin arm64' ]] || { echo 'Requires cargo build on Apple Silicon';exit 1; }
root=$PWD
lab=$(mktemp -d "$root/target/upgrade.XXXXXX")
for version in 0.8.0 0.9.0;do
  name=mysql-watch-$version-macos-arm64
  unzip -q "$root/dist/$name.zip" -d "$lab"
  cd "$lab/$name"
  cfg=config/file.example.toml
  old(){ ./mysql-watch --config "$cfg" "$@"; }
  run_new(){ "$new" --config "$cfg" "$@"; }
  state(){ sqlite3 data/state.sqlite3 "$1"; }
  old --version
  old once --no-notify
  MYSQL_WATCH_ADMIN_PASSWORD="$(openssl rand -hex 24)" old web-admin fixture-admin
  state "INSERT INTO alerts(body) VALUES('offline test'); INSERT OR REPLACE INTO state VALUES('destination','fixture-target')"
  before=$(state "SELECT v FROM state WHERE k='cursor'")
  test -n "$before"
  find logs -type f -exec shasum -a 256 {} + >files.sha256
  test -s files.sha256
  run_new doctor
  run_new backup snapshot
  run_new verify-backup snapshot
  mv data old-data;mv logs old-logs
  run_new restore snapshot
  if run_new once --no-notify >/dev/null 2>&1;then echo 'missing restore hold';exit 1;fi
  run_new resume-restored
  test "$(state "SELECT v FROM state WHERE k='cursor'")" = "$before"
  test "$(state "SELECT v FROM state WHERE k='destination'")" = 'fixture-target'
  test "$(state 'SELECT count(*) FROM alerts')" = 1
  test "$(state 'SELECT count(*) FROM history')" = 2
  test "$(sqlite3 data/web-access.sqlite3 "SELECT count(*) FROM users WHERE role='admin'")" = 1
  test "$(sqlite3 data/web-access.sqlite3 'SELECT count(*) FROM sessions')" = 0
  shasum -a 256 -c files.sha256
  run_new once --no-notify | grep 'new slow events: 0'
  test "$(state 'PRAGMA integrity_check')" = ok
  echo "$version upgrade PASS"
done
