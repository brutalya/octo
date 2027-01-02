#!/bin/sh
# Local multi-node sandbox: one private relay plus N Octo nodes on loopback, each with its own
# data dir and HOME and the fake agent CLI, so pairing and remote use can be tested on one machine
# without touching a real node or relay.
#
#   scripts/sandbox.sh up <dir> [nodes=3] [base_port=7900]   start relay + nodes
#   scripts/sandbox.sh down <dir>                            stop everything started in <dir>
#   scripts/sandbox.sh restart <dir> <i>                     restart node i (1..N), data kept
#   scripts/sandbox.sh stop <dir> <i>                        stop node i (0 = relay)
#   scripts/sandbox.sh start <dir> <i>                       start node i (0 = relay)
#
# Node i listens on base_port+i (relay on base_port). <dir>/env has RELAY, URL_i and TOKEN_i.
# OCTO_LAN=1: the nodes also connect to each other directly (on loopback).
# Uses target/release/octo-server and web/dist unless OCTO_BIN / OCTO_WEB are set.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
bin=${OCTO_BIN:-$root/target/release/octo-server}
web=${OCTO_WEB:-$root/web/dist}
fake=$root/tests/fixtures/fake_cli.sh
cmd=${1:-}
dir=${2:-}
[ -n "$cmd" ] && [ -n "$dir" ] || { sed -n 2,12p "$0"; exit 2; }
mkdir -p "$dir"
dir=$(cd "$dir" && pwd)

alive() { [ -f "$1" ] && kill -0 "$(cat "$1")" 2>/dev/null; }

wait_http() {
  t=0
  until curl -sf "http://$1/healthz" >/dev/null 2>&1; do
    t=$((t + 1))
    [ "$t" -gt 100 ] && { echo "sandbox: $1 did not come up" >&2; return 1; }
    sleep 0.1
  done
}

start_one() {
  . "$dir/env"
  if [ "$1" = 0 ]; then
    alive "$dir/relay.pid" && return 0
    setsid nohup "$bin" --relay-only --relay-addr "127.0.0.1:$BASE" \
      --relay-secret-file "$dir/relay-secret" >>"$dir/relay.log" 2>&1 &
    echo $! >"$dir/relay.pid"
    wait_http "127.0.0.1:$BASE"
    return 0
  fi
  n=$dir/n$1
  mkdir -p "$n/home/.gemini/antigravity-cli" "$n/data"  # agy confirm mode needs its settings dir
  alive "$n/pid" && return 0
  HOME=$n/home setsid nohup "$bin" --addr "127.0.0.1:$((BASE + $1))" --data-dir "$n/data" \
    --token-file "$n/token" --web-dir "$web" --claude-bin "$fake" --agy-bin "$fake" \
    ${OCTO_LAN:+--lan-addr 127.0.0.1:0} \
    >>"$n/log" 2>&1 &
  echo $! >"$n/pid"
  wait_http "127.0.0.1:$((BASE + $1))"
}

stop_one() {
  if [ "$1" = 0 ]; then p=$dir/relay.pid; else p=$dir/n$1/pid; fi
  if alive "$p"; then
    kill "$(cat "$p")"
    while alive "$p"; do sleep 0.05; done
  fi
  rm -f "$p"
}

case "$cmd" in
  up)
    nodes=${3:-3}
    base=${4:-7900}
    printf 'BASE=%s\nNODES=%s\n' "$base" "$nodes" >"$dir/env"
    start_one 0
    secret=$(cat "$dir/relay-secret")
    echo "RELAY=ws://127.0.0.1:$base/relay?key=$secret" >>"$dir/env"
    i=1
    while [ "$i" -le "$nodes" ]; do
      start_one "$i"
      printf 'URL_%s=http://127.0.0.1:%s\nTOKEN_%s=%s\n' "$i" "$((base + i))" "$i" \
        "$(cat "$dir/n$i/token")" >>"$dir/env"
      i=$((i + 1))
    done
    cat "$dir/env"
    ;;
  down)
    . "$dir/env"
    i=1
    while [ "$i" -le "$NODES" ]; do stop_one "$i"; i=$((i + 1)); done
    stop_one 0
    ;;
  stop) stop_one "$3" ;;
  start) start_one "$3" ;;
  restart) stop_one "$3"; start_one "$3" ;;
  *) sed -n 2,12p "$0"; exit 2 ;;
esac
