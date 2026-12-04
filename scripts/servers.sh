#!/usr/bin/env bash
# Start (or stop) the servers the live tests need for one image: a
# standalone primary, a replica of it, and a six-node cluster (three
# primaries, three replicas). Everything runs on the host network so the
# addresses the servers announce are reachable from the test process.
#
# For the SSH tunnel tests there are two more containers: a server on
# Docker's bridge network with no published port, and an sshd bastion
# (scripts/sshd) that knows it by the name `inner`. The test process cannot
# resolve that name, so reaching it proves the tunnel and the name
# resolution on the bastion. The bastion is on the host network, so it also
# reaches the cluster's announced addresses. It runs two more sshd: one
# that only offers keyboard-interactive, and a second hop under the name
# `inner-ssh`, which again only the bastion resolves.
#
# For the TLS tests one more container runs two servers that speak TLS
# only, with a certificate signed by a throwaway CA (target/test-tls): one
# that takes any client and one that wants a client certificate.
#
# The primary also listens on a Unix socket in target/test-sock.
#
# For the sentinel tests one container holds a primary, a replica and three
# sentinels that watch them under the name `keyfold` and want a password.
# The pair is its own, so a failover in a test disturbs nothing else.
#
# Usage: scripts/servers.sh start <image>   prints the env the tests read
#        scripts/servers.sh stop
#        scripts/servers.sh env              prints the env again
set -euo pipefail

PORT="${KEYFOLD_MATRIX_PORT:-16390}"
REPLICA_PORT=$((PORT + 1))
CLUSTER_BASE=$((PORT + 10))
CLUSTER_NODES=6
SSH_PORT=$((PORT + 32))
SSH_DIR="$(cd "$(dirname "$0")/.." && pwd)/target/test-ssh"
SOCK_DIR="$(cd "$(dirname "$0")/.." && pwd)/target/test-sock"
TLS_PORT=$((PORT + 2))
MTLS_PORT=$((PORT + 3))
SENTINEL_PRIMARY=$((PORT + 4))
SENTINEL_REPLICA=$((PORT + 5))
SENTINEL_BASE=$((PORT + 6))
TLS_DIR="$(cd "$(dirname "$0")/.." && pwd)/target/test-tls"

# The primary and its replica load the modules their image ships, so the
# module type viewers have keys to read: JSON, Bloom and time series on
# Redis 8, JSON and Bloom on the Valkey bundle. Neither image loads them
# when the server is started through `sh -c`.
LOAD_MODULES='mods=""
  for m in /usr/local/lib/redis/modules/rejson.so /usr/local/lib/redis/modules/redisbloom.so \
    /usr/local/lib/redis/modules/redistimeseries.so /usr/lib/valkey/libjson.so /usr/lib/valkey/libvalkey_bloom.so; do
    if [ -s "$m" ]; then mods="$mods --loadmodule $m"; fi
  done
  '

# The modules an image must offer; a module test fails when one is missing.
expected_modules() {
  case "$1" in
    redis:8*) echo "json,bloom,timeseries,vectorset" ;;
    valkey/valkey-bundle:*) echo "json,bloom" ;;
    *) echo "" ;;
  esac
}

env_lines() {
  echo "KEYFOLD_TEST_URL=redis://127.0.0.1:${PORT}/15"
  echo "KEYFOLD_TEST_REPLICA=1"
  echo "KEYFOLD_EXPECT_MODULES=$(expected_modules "$(docker inspect --format '{{.Config.Image}}' keyfold-srv-primary 2>/dev/null || true)")"
  echo "KEYFOLD_TEST_CLUSTER_URL=redis://127.0.0.1:${CLUSTER_BASE}/0"
  echo "KEYFOLD_TEST_UNIX_URL=unix://${SOCK_DIR}/primary.sock?db=15"
  echo "KEYFOLD_TEST_SENTINELS=127.0.0.1:1,127.0.0.1:${SENTINEL_BASE},127.0.0.1:$((SENTINEL_BASE + 1)),127.0.0.1:$((SENTINEL_BASE + 2))"
  echo "KEYFOLD_TEST_SENTINEL_MASTER=keyfold"
  echo "KEYFOLD_TEST_SENTINEL_PASSWORD=keyfold-sentinel"
  echo "KEYFOLD_TEST_TLS_URL=rediss://127.0.0.1:${TLS_PORT}/15"
  echo "KEYFOLD_TEST_MTLS_URL=rediss://127.0.0.1:${MTLS_PORT}/15"
  echo "KEYFOLD_TEST_TLS_DIR=${TLS_DIR}"
  if [ -f "$SSH_DIR/id_ed25519" ]; then
    echo "KEYFOLD_TEST_SSH=tunnel@127.0.0.1:${SSH_PORT}"
    echo "KEYFOLD_TEST_SSH_KEY=${SSH_DIR}/id_ed25519"
    echo "KEYFOLD_TEST_SSH_PASSWORD=keyfold-test"
    echo "KEYFOLD_TEST_SSH_URL=redis://inner:6379/0"
    echo "KEYFOLD_TEST_SSH_INTERACTIVE=tunnel@127.0.0.1:$((SSH_PORT + 1))"
    echo "KEYFOLD_TEST_SSH_HOP=tunnel@inner-ssh:$((SSH_PORT + 2))"
  fi
}

stop() {
  rm -rf "$SSH_DIR" "$TLS_DIR" "$SOCK_DIR"
  for n in keyfold-srv-sentinel keyfold-srv-tls keyfold-srv-primary keyfold-srv-replica keyfold-srv-cluster keyfold-srv-inner keyfold-srv-ssh; do
    docker rm -f "$n" >/dev/null 2>&1 || true
  done
}

wait_pong() {
  local name=$1 port=$2
  for _ in $(seq 1 100); do
    if docker exec "$name" sh -c "command -v valkey-cli >/dev/null && valkey-cli -p $port ping || redis-cli -p $port ping" 2>/dev/null | grep -q PONG; then
      return 0
    fi
    sleep 0.2
  done
  echo "server $name:$port did not answer" >&2
  docker logs "$name" 2>&1 | tail -n 20 >&2 || true
  return 1
}

# The server behind the bastion and the bastion itself. Without them the
# tunnel tests skip (no KEYFOLD_TEST_SSH in the env), so a failure here
# only warns.
start_bastion() {
  local image=$1 ip
  if ! docker build -q -t keyfold-test-sshd "$(dirname "$0")/sshd" >/dev/null; then
    echo "the sshd image did not build; the tunnel tests will be skipped" >&2
    return 0
  fi
  docker run -d --rm --name keyfold-srv-inner "$image" \
    sh -c 'exec $(command -v valkey-server || command -v redis-server) --port 6379 --bind 0.0.0.0 --protected-mode no --save "" --appendonly no' >/dev/null
  ip=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' keyfold-srv-inner)
  docker run -d --rm --name keyfold-srv-ssh --network host --add-host "inner:${ip}" --add-host "inner-ssh:127.0.0.1" keyfold-test-sshd "$SSH_PORT" >/dev/null
  mkdir -p "$SSH_DIR"
  for _ in $(seq 1 50); do
    if docker cp keyfold-srv-ssh:/keys/id_ed25519 "$SSH_DIR/id_ed25519" >/dev/null 2>&1 \
      && docker cp keyfold-srv-ssh:/keys/id_ed25519_pass "$SSH_DIR/id_ed25519_pass" >/dev/null 2>&1 \
      && docker cp keyfold-srv-ssh:/keys/id_ed25519_cert "$SSH_DIR/id_ed25519_cert" >/dev/null 2>&1 \
      && docker cp keyfold-srv-ssh:/keys/id_ed25519_cert-cert.pub "$SSH_DIR/id_ed25519_cert-cert.pub" >/dev/null 2>&1; then
      chmod 600 "$SSH_DIR"/id_ed25519*
      wait_pong keyfold-srv-inner 6379
      return 0
    fi
    sleep 0.2
  done
  echo "the bastion did not start; the tunnel tests will be skipped" >&2
  rm -rf "$SSH_DIR"
}

# A CA, a server certificate for 127.0.0.1 and localhost, and a client
# certificate, all valid for a day. The keys are test material and world
# readable so the server in the container can read them.
make_certs() {
  mkdir -p "$TLS_DIR"
  (
    cd "$TLS_DIR"
    openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj "/CN=keyfold test ca" \
      -keyout ca.key -out ca.crt 2>/dev/null
    for who in server client; do
      openssl req -newkey rsa:2048 -nodes -subj "/CN=keyfold test $who" \
        -keyout "$who.key" -out "$who.csr" 2>/dev/null
      printf 'subjectAltName=IP:127.0.0.1,DNS:localhost\n' > "$who.ext"
      openssl x509 -req -in "$who.csr" -CA ca.crt -CAkey ca.key -CAcreateserial -days 1 \
        -extfile "$who.ext" -out "$who.crt" 2>/dev/null
    done
    chmod 644 ./*.key
  )
}

start_tls() {
  local image=$1
  make_certs
  docker run -d --rm --name keyfold-srv-tls --network host -v "$TLS_DIR:/tls:ro" "$image" sh -c '
    srv=$(command -v valkey-server || command -v redis-server)
    common="--port 0 --bind 127.0.0.1 --save \"\" --appendonly no --tls-cert-file /tls/server.crt --tls-key-file /tls/server.key --tls-ca-cert-file /tls/ca.crt"
    eval $srv $common --tls-port '"$TLS_PORT"' --tls-auth-clients no --daemonize yes --logfile /tmp/tls.log
    eval exec $srv $common --tls-port '"$MTLS_PORT"' --tls-auth-clients yes' >/dev/null
}

start_sentinel() {
  local image=$1
  docker run -d --rm --name keyfold-srv-sentinel --network host "$image" sh -c '
    srv=$(command -v valkey-server || command -v redis-server)
    common="--bind 127.0.0.1 --save \"\" --appendonly no --daemonize yes"
    eval $srv --port '"$SENTINEL_PRIMARY"' $common --logfile /tmp/primary.log
    eval $srv --port '"$SENTINEL_REPLICA"' $common --logfile /tmp/replica.log --replicaof 127.0.0.1 '"$SENTINEL_PRIMARY"'
    for i in 0 1 2; do
      p=$(('"$SENTINEL_BASE"' + i))
      printf "port %s\nbind 127.0.0.1\nrequirepass keyfold-sentinel\nsentinel sentinel-pass keyfold-sentinel\nsentinel monitor keyfold 127.0.0.1 %s 2\nsentinel down-after-milliseconds keyfold 2000\nsentinel failover-timeout keyfold 6000\n" \
        "$p" '"$SENTINEL_PRIMARY"' > /tmp/sentinel-$p.conf
      $srv /tmp/sentinel-$p.conf --sentinel --daemonize yes --logfile /tmp/sentinel-$p.log
    done
    sleep infinity' >/dev/null
}

# every sentinel must know the replica and its two peers before a failover can be agreed on
wait_sentinel() {
  local i p
  for i in 0 1 2; do
    p=$((SENTINEL_BASE + i))
    for _ in $(seq 1 150); do
      if docker exec keyfold-srv-sentinel sh -c "\$(command -v valkey-cli || command -v redis-cli) -p $p -a keyfold-sentinel --no-auth-warning info sentinel" 2>/dev/null \
        | grep -Eq 'status=ok.*(slaves|replicas)=1,sentinels=3'; then
        continue 2
      fi
      sleep 0.2
    done
    echo "the sentinel on $p did not settle" >&2
    docker exec keyfold-srv-sentinel sh -c "cat /tmp/sentinel-$p.log" >&2 || true
    return 1
  done
}

wait_tls() {
  local port
  for port in "$TLS_PORT" "$MTLS_PORT"; do
    for _ in $(seq 1 100); do
      if docker exec keyfold-srv-tls sh -c "\$(command -v valkey-cli || command -v redis-cli) --tls --cacert /tls/ca.crt --cert /tls/client.crt --key /tls/client.key -p $port ping" 2>/dev/null | grep -q PONG; then
        continue 2
      fi
      sleep 0.2
    done
    echo "the TLS server on $port did not answer" >&2
    docker logs keyfold-srv-tls >&2 || true
    return 1
  done
}

start() {
  local image=$1
  stop
  start_tls "$image"
  start_sentinel "$image"
  mkdir -p "$SOCK_DIR"
  docker run -d --rm --name keyfold-srv-primary --network host -v "$SOCK_DIR:/sock" "$image" \
    sh -c "$LOAD_MODULES"'exec $(command -v valkey-server || command -v redis-server) --port '"$PORT"' --bind 127.0.0.1 --save "" --appendonly no \
      --unixsocket /sock/primary.sock --unixsocketperm 777 $mods' >/dev/null
  docker run -d --rm --name keyfold-srv-replica --network host "$image" \
    sh -c "$LOAD_MODULES"'exec $(command -v valkey-server || command -v redis-server) --port '"$REPLICA_PORT"' --bind 127.0.0.1 --save "" --appendonly no \
      --replicaof 127.0.0.1 '"$PORT"' --replica-announce-ip 127.0.0.1 --replica-announce-port '"$REPLICA_PORT"' $mods' >/dev/null
  docker run -d --rm --name keyfold-srv-cluster --network host "$image" sh -c '
    srv=$(command -v valkey-server || command -v redis-server)
    cli=$(command -v valkey-cli || command -v redis-cli)
    nodes=""
    for i in $(seq 0 '"$((CLUSTER_NODES - 1))"'); do
      p=$(('"$CLUSTER_BASE"' + i))
      node="--port $p --bind 127.0.0.1 --cluster-enabled yes --cluster-config-file nodes-$p.conf \
        --cluster-announce-ip 127.0.0.1 --cluster-node-timeout 2000 --save \"\" --appendonly no --daemonize yes --logfile node-$p.log"
      eval $srv $node --cluster-bus-port-protected-mode no 2>/dev/null || eval $srv $node
      nodes="$nodes 127.0.0.1:$p"
    done
    sleep 1
    $cli --cluster create $nodes --cluster-replicas 1 --cluster-yes
    sleep infinity' >/dev/null
  start_bastion "$image"
  wait_pong keyfold-srv-primary "$PORT"
  wait_pong keyfold-srv-replica "$REPLICA_PORT"
  wait_pong keyfold-srv-cluster "$CLUSTER_BASE"
  wait_tls
  wait_sentinel
  for _ in $(seq 1 100); do
    if docker exec keyfold-srv-primary sh -c "command -v valkey-cli >/dev/null && valkey-cli -p $PORT info replication || redis-cli -p $PORT info replication" 2>/dev/null | grep -q "state=online"; then
      break
    fi
    sleep 0.2
  done
  for _ in $(seq 1 150); do
    if docker exec keyfold-srv-cluster sh -c "command -v valkey-cli >/dev/null && valkey-cli -p $CLUSTER_BASE cluster info || redis-cli -p $CLUSTER_BASE cluster info" 2>/dev/null | grep -q "cluster_state:ok"; then
      env_lines
      return 0
    fi
    sleep 0.2
  done
  echo "cluster did not converge" >&2
  docker logs keyfold-srv-cluster >&2 || true
  return 1
}

case "${1:-}" in
  start) start "${2:?image}" ;;
  stop) stop ;;
  env) env_lines ;;
  *) echo "usage: $0 start <image> | stop | env" >&2; exit 2 ;;
esac
