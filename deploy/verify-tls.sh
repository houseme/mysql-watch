#!/usr/bin/env bash
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
cargo build --offline --locked
bin="$PWD/target/debug/mysql-watch"
lab=$(mktemp -d "$PWD/target/tls-test.XXXXXX")
cleanup(){
 if [[ -n ${web_pid:-} ]];then kill "$web_pid" 2>/dev/null || true;wait "$web_pid" || true;fi
 for id in "${mysql_id:-}" "${pg_id:-}"; do
   if [[ -n $id ]]; then docker stop -t 5 "$id" >/dev/null;fi
 done
 rm -f "$lab"/*.key "$lab"/db/*.key "$lab"/db/password
}
trap cleanup EXIT
trap 'exit 130' INT TERM
(
 cd "$lab"
 openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj /CN=test-ca -addext basicConstraints=critical,CA:TRUE -keyout ca.key -out ca.pem 2>/dev/null
 for name in client server;do
   cn=observer
   echo extendedKeyUsage=clientAuth >ext
   if [[ $name = server ]];then cn=localhost;printf 'extendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n' >ext;fi
   openssl req -newkey rsa:2048 -nodes -subj "/CN=$cn" -keyout "$name.key" -out "$name.csr" 2>/dev/null
   openssl x509 -req -in "$name.csr" -CA ca.pem -CAkey ca.key -CAcreateserial -days 1 -extfile ext -out "$name.pem"
 done
 openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=alien -keyout alien.key -out alien.pem 2>/dev/null
)
MW_TEST_TLS="$lab" cargo test --locked --offline --bin mysql-watch local_tls_clients -- --ignored
cp config/file.example.toml "$lab/file.toml"
cp config/direct.example.toml "$lab/direct.template"
cp examples/slow.log "$lab/slow.log"
cd "$lab"
sed -i.bak 's|\.\./|./|g;s|examples/slow.log|slow.log|' file.toml
port=$((20000+RANDOM%20000))
cp file.toml web.toml
cat >> web.toml <<CFG
[web]
enabled=true
listen="127.0.0.1:$port"
tls_cert="server.pem"
tls_key="server.key"
tls_client_ca="ca.pem"
CFG
watch_db(){ "$bin" --config "$config" "$@"; }
reject(){ if "$@" >/dev/null 2>&1;then echo "unexpected success: $*" >&2;exit 1;fi; }
config=web.toml
watch_db check-config
sed 's/server.key/client.key/' web.toml >bad.toml
reject "$bin" --config bad.toml check-config
sed '/tls_cert=/d;/tls_key=/d' web.toml >bad.toml
reject "$bin" --config bad.toml check-config
MYSQL_WATCH_ADMIN_PASSWORD="$(openssl rand -hex 24)" "$bin" --config web.toml web-admin admin
"$bin" --config web.toml web >web.log 2>&1 &
web_pid=$!
sleep 1
kill -0 "$web_pid"
request(){
 printf 'GET /api/nodes HTTP/1.1\r\nHost: 127.0.0.1:%s\r\nX-MySQL-Watch: local\r\nConnection: close\r\n\r\n' "$port" | openssl s_client -quiet -verify_return_error -verify_ip 127.0.0.1 -CAfile ca.pem -connect "127.0.0.1:$port" "$@" >response 2>handshake || true
 grep -q '^HTTP/1.1 401' response
}
request -cert client.pem -key client.key
reject request
reject request -cert alien.pem -key alien.key
kill "$web_pid";wait "$web_pid";unset web_pid
echo 'Web mTLS and account gate passed'
case ${1:-} in
  --docker) backends=(mysql postgresql);;
  --mysql-only) backends=(mysql);;
  '') exit 0;;
  *) echo "Usage: $0 [--docker|--mysql-only]" >&2; exit 2;;
esac
mkdir db
cp ca.pem server.pem server.key db/
openssl rand -hex 24 >db/password
export MW_A_HOST=127.0.0.1 MW_A_USER=observer MW_A_PASS="$(cat db/password)"
mysql_id=$(docker run --pull never --rm -d -p 127.0.0.1::3306 -v "$lab/db:/lab:ro" -e MYSQL_ROOT_PASSWORD_FILE=/lab/password -e MYSQL_USER=observer -e MYSQL_PASSWORD_FILE=/lab/password -e MYSQL_DATABASE=observations mysql:8.4.13 --ssl-ca=/lab/ca.pem --ssl-cert=/lab/server.pem --ssl-key=/lab/server.key)
if [[ $1 = --docker ]];then
pg_id=$(docker run --pull never --rm -d -p 127.0.0.1::5432 -v "$lab/db:/lab:ro" -e POSTGRES_PASSWORD_FILE=/lab/password -e POSTGRES_USER=observer -e POSTGRES_DB=observations --entrypoint sh postgres:17-alpine -ec 'cp /lab/server.key /tmp/server.key;chown postgres /tmp/server.key;chmod 600 /tmp/server.key;exec docker-entrypoint.sh postgres -c ssl=on -c ssl_cert_file=/lab/server.pem -c ssl_key_file=/tmp/server.key -c ssl_ca_file=/lab/ca.pem')
fi
for n in {1..50};do
 if docker exec "$mysql_id" sh -ec 'MYSQL_PWD="$(cat /lab/password)" mysql -h127.0.0.1 -uroot -e "SELECT 1"' >/dev/null 2>&1 && { [[ $1 = --mysql-only ]] || docker exec "$pg_id" pg_isready -h 127.0.0.1 -U observer -d observations >/dev/null; };then break;fi
 sleep 1
done
docker exec -i "$mysql_id" sh -ec 'MYSQL_PWD="$(cat /lab/password)" mysql -uroot' <<'SQL'
ALTER USER 'observer'@'%' REQUIRE X509;
GRANT SELECT ON performance_schema.* TO 'observer'@'%';
SQL
if [[ $1 = --docker ]];then
docker exec "$pg_id" sh -ec 'printf "hostssl observations observer all scram-sha-256 clientcert=verify-full\nhost observations observer all reject\n" > "$PGDATA/pg_hba.conf";psql -U observer -d observations -c "SELECT pg_reload_conf()"'
fi
for db in "${backends[@]}";do
 id=$mysql_id
 if [[ $db = postgresql ]];then id=$pg_id;fi
 dbport=$(docker port "$id"|awk -F: '/127.0.0.1/{print $NF;exit}')
 if [[ $db = mysql ]];then
   awk '/^\[\[instances\]\]/{if(++i==2)exit}{print}' direct.template | sed "s/3306/$dbport/;s|[.][.]/|./|g;s/topology = true/topology = false/" >direct.toml
   echo 'ca="ca.pem"' >>direct.toml
   echo 'mtls={cert="client.pem",key="client.key"}' >>direct.toml
   config=direct.toml
   watch_db check-config
   watch_db doctor
   sed '/^mtls=/d' direct.toml >bad.toml
   reject "$bin" --config bad.toml doctor
 fi
 config=$db.toml
 sed "s|./data|./$db-data|;s|./logs|./$db-logs|" file.toml >"$config"
 cat >> "$config" <<CFG
[storage]
backend="$db"
[storage.remote]
namespace="lab"
database="observations"
host="127.0.0.1"
port=$dbport
username_env="MW_A_USER"
password_env="MW_A_PASS"
ca="ca.pem"
mtls={cert="client.pem",key="client.key"}
CFG
 watch_db check-config
 watch_db once --no-notify
 watch_db storage-verify
 sed '/^mtls=/d' "$config" >bad.toml
 reject "$bin" --config bad.toml doctor
 sed 's/ca="ca.pem"/ca="alien.pem"/' "$config" >bad.toml
 reject "$bin" --config bad.toml doctor
 echo "$db mTLS passed"
done
