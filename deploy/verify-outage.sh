#!/usr/bin/env bash
# Standalone test. Only containers created by this run are paused or removed.
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
duration=${1:-1800}
[[ $duration =~ ^[0-9]+$ && $duration -ge 60 ]]
lab=$(mktemp -d "$PWD/target/outage.XXXXXX")
echo "$lab"
cp target/release/mysql-watch "$lab/watch"
cp examples/slow.log "$lab/sample"
cp config/file.example.toml "$lab/template"
cd "$lab"
shasum -a 256 watch
containers=()
pids=()
stop_workers(){
 for pid in "${pids[@]}"; do kill -TERM "$pid" 2>/dev/null || true; done
 for pid in "${pids[@]}"; do wait "$pid" || true; done
 pids=()
}
cleanup(){
 set +u
 stop_workers
 for id in "${containers[@]}"; do
   docker unpause "$id" >/dev/null 2>&1 || true
   docker stop -t 5 "$id" >/dev/null || true
 done
 rm -f "$lab/password"
}
trap cleanup EXIT
trap 'exit 130' INT TERM
openssl rand -hex 24 > password
export MW_USER=observer MW_PASSWORD="$(cat password)"
containers+=("$(docker run --pull never --rm -d -p 127.0.0.1::3306 -v "$lab/password:/run/pw:ro" -e MYSQL_ROOT_PASSWORD_FILE=/run/pw -e MYSQL_PASSWORD_FILE=/run/pw -e MYSQL_USER=observer -e MYSQL_DATABASE=observations mysql:8.4.13)")
containers+=("$(docker run --pull never --rm -d -p 127.0.0.1::5432 -v "$lab/password:/run/pw:ro" -e POSTGRES_PASSWORD_FILE=/run/pw -e POSTGRES_USER=observer -e POSTGRES_DB=observations postgres:17-alpine)")
dbs=(mysql postgresql)
watch_db(){ ./watch --config "$db.toml" "$@"; }
query(){ sqlite3 -cmd '.timeout 5000' "$db/data/state.sqlite3" "$1"; }
for i in 0 1; do
 db=${dbs[i]}
 port=$(docker port "${containers[i]}" | awk -F: '/127.0.0.1/{print $NF;exit}')
 sed "s|[.][.]/data|./$db/data|;s|[.][.]/logs|./$db/logs|;s|[.][.]/examples/slow.log|./slow.log|" template > "$db.toml"
 cat >> "$db.toml" <<CFG
[storage]
backend="$db"
[storage.remote]
namespace="outage"
host="127.0.0.1"
port=$port
database="observations"
username_env="MW_USER"
password_env="MW_PASSWORD"
insecure_loopback=true
CFG
done
cp sample slow.log
for db in "${dbs[@]}";do
 for try in {1..40};do
   if watch_db once --no-notify > "$db.init" 2>&1;then break;fi
   sleep 2
 done
 watch_db storage-sync
 watch_db storage-verify
done
start_workers(){
 for db in "${dbs[@]}"; do
   ./watch --config "$db.toml" run >> "$db.log" 2>&1 &
   pids+=("$!")
 done
}
snapshot(){
 for db in "${dbs[@]}";do
   echo "$(date +%s)|$db|$(query 'SELECT items,bytes,coalesce(unixepoch()-(SELECT min(t) FROM queued_at),0),(SELECT count(*) FROM history),(SELECT count(*) FROM storage_outbox) FROM queue_stats')"
 done | tee -a samples.psv
}
docker pause "${containers[@]}" >/dev/null
start=$(date +%s)
echo "paused $start"
start_workers
restarted=0
n=0
while true;do
 elapsed=$(( $(date +%s)-start ))
 if ((elapsed>=duration));then break;fi
 for pid in "${pids[@]}";do kill -0 "$pid";done
 if ((restarted==0 && elapsed>=duration/2));then
   stop_workers
   echo "restart $(date +%s)"
   start_workers
   restarted=1
 fi
 if ((duration-elapsed>31));then cat sample >> slow.log; n=$((n+1));fi
 for db in "${dbs[@]}";do
   query "INSERT OR REPLACE INTO cloud_points VALUES('Qps',unixepoch(),42)"
   watch_db report --date 2026-12-23 >/dev/null
 done
 snapshot
 sleep 30
done
snapshot
echo "resuming $(date +%s) batches=$n"
docker unpause "${containers[@]}" >/dev/null
for try in {1..170};do
 pending=0
 for db in "${dbs[@]}";do pending=$((pending+$(query 'SELECT count(*) FROM storage_outbox'))); done
 if ((pending==0));then break;fi
 sleep 2
done
echo "drain ended $(date +%s)"
((pending==0)) || { echo "automatic recovery timed out";exit 1; }
stop_workers
snapshot
for db in "${dbs[@]}";do
 echo "$db"
 watch_db storage-verify |tee "$db.verify"
 [[ $(query 'SELECT count(*) FROM history') == $((2+2*n)) ]] || { echo "history count mismatch: $db";exit 1; }
 [[ $(query 'SELECT items+bytes+(SELECT count(*) FROM storage_outbox) FROM queue_stats') == 0 ]] || { echo "outbox not drained: $db";exit 1; }
 [[ $(grep -Ec 'checked=[1-9][0-9]* mismatches=0' "$db.verify") == 6 ]] || { echo "missing record type: $db";exit 1; }
done
awk -F'|' '$3!=$7 {exit 1}' samples.psv || { echo "outbox count mismatch";exit 1; }
echo PASS
