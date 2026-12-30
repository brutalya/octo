# The relay, on top of install.sh: read after it, with names of its own. As a service it has its
# own program and key in $data; in Docker everything is in $dir and in volumes of the project.
svc=octo-relay
# First line of a compose file that Octo may change; relay.rs writes it.
mark='# Written by Octo. Update and remove the relay in Octo.'
data="$HOME/.local/share/octo-relay"
bin="$data/octo-server"
unit="$units/$svc.service"
run="$HOME/.cache/octo-relay-install"
dir="$HOME/octo-relay"
file="$dir/docker-compose.yml"
box=octo-relay
volume=octo-relay-by-octo_relay-data

unit_port() { sed -n 's/^ExecStart=.* --relay-addr 127\.0\.0\.1:\([0-9]*\) .*/\1/p' "$unit" 2>/dev/null | head -n 1; }

unit_text() {
  cat <<UNIT
[Unit]
Description=Octo relay

[Service]
ExecStart=%h/.local/share/octo-relay/octo-server --relay-only --relay-addr 127.0.0.1:$port --relay-secret-file %h/.local/share/octo-relay/relay-secret --relay-public-url wss://$domain/relay
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
UNIT
}

box_runs() { [ "$(docker inspect -f '{{.State.Running}}' "$box" 2>/dev/null)" = true ]; }
works() {
  if in_docker; then box_runs; else p=$(unit_port) && [ -n "$p" ] && ours "$p"; fi
}
# A node beside it is no reason against a relay.
other_node() { return 1; }

# Runs `docker compose`; when this script is ended Docker is too, before anything is taken back.
compose() {
  echo "$ docker compose $*"
  docker compose -f "$file" "$@" 2>&1 &
  got=$!
  trap 'kill $got 2>/dev/null; wait $got; exit 130' TERM HUP INT
  wait $got
  done=$?
  trap - TERM HUP INT
  return $done
}

# Whether something listens on port $1, on whatever address.
held() {
  h=$(printf ':%04X' "$1")
  cat /proc/net/tcp /proc/net/tcp6 2>/dev/null |
    awk -v h="$h" '$4 == "0A" && substr($2, length($2) - 4) == h { f = 1 } END { exit !f }'
}

in_docker() { [ -f "$file" ] && [ "$(head -n 1 "$file")" = "$mark" ]; }
domain_of() { sed -n 's#.*wss://\([a-z0-9.-]*\)/relay.*#\1#p' "$1" 2>/dev/null | head -n 1; }

# Relays that Octo did not install: a container, or a process of any user.
by_hand() {
  # Also a stopped one: its name is taken.
  c=$(docker ps -a --format '{{.Names}}|{{.Image}}|{{.State}}' 2>/dev/null | grep -E '^[^|]*\|[^|]*octo-relay(:[^|]*|@[^|]*)?\|' | head -n 1)
  if [ -n "$c" ]; then
    case "$c" in
      *"|running") echo "hand=$(docker exec "${c%%|*}" octo-server --version 2>/dev/null | head -n 1)" ;;
      *) echo "hand=" ;;
    esac
    return
  fi
  for q in $(pgrep -x octo-server 2>/dev/null); do
    tr '\0' ' ' <"/proc/$q/cmdline" 2>/dev/null | grep -qF -e --relay-only || continue
    # Not asked for its version: that would run the program of whoever started it.
    echo "hand="
    return
  done
}

look_more() {
  if docker info >/dev/null 2>&1 && docker compose version >/dev/null 2>&1; then
    echo docker=1
    docker ps -a --format 'box={{.Names}}|{{.Image}}|{{.State}}|{{.Ports}}|{{.Networks}}' 2>/dev/null
  fi
  { held 80 || held 443; } && echo web=1
  if in_docker; then
    echo in_docker=1
    echo "domain=$(domain_of "$file")"
    box_runs && echo running=1
    # What runs, not what the file says: an update may have been cut off between the two.
    t=$(docker inspect -f '{{.Config.Image}}' "$box" 2>/dev/null)
    [ -n "$t" ] || t=$(sed -n 's/^    image: \(.*octo-relay:[0-9.]*\)$/\1/p' "$file" | head -n 1)
    echo "tag=${t##*:}"
    echo "network=$(sed -n 's/^    name: "\(.*\)"$/\1/p' "$file" | head -n 1)"
  elif [ -f "$unit" ]; then
    echo "domain=$(domain_of "$unit")"
  else
    [ -e "$dir" ] && echo in_the_way=1
    by_hand
  fi
}

# Until the relay in Docker answers.
wait_box() {
  n=0
  until docker exec "$box" octo-server --healthcheck "127.0.0.1:$port" >/dev/null 2>&1; do
    n=$((n + 1))
    if [ "$n" -gt 60 ]; then
      docker logs -n 20 "$box" 2>&1 | hide
      fail "the relay did not start"
    fi
    sleep 0.5
  done
}

pull() {
  at_work
  mkdir -p "$dir"
  if [ -e "$file" ]; then
    in_docker || fail "$file is not Octo's"
    cp -p "$file" "$run/old-compose.part" && mv "$run/old-compose.part" "$run/old-compose" || fail "the disk of the server is full"
  else
    [ -z "$(ls -A "$dir")" ] || fail "$dir is there already"
    : >"$run/made-compose"
    # The key of an earlier relay may be in it.
    docker volume inspect "$volume" >/dev/null 2>&1 || : >"$run/made-data"
  fi
  printf '%s' "$text" >"$run/compose" && mv -f "$run/compose" "$file" || fail "cannot write $file"
  echo "wrote $file"
  compose pull -q || fail "the image cannot be downloaded"
  rm -f "$run/pid"
}

up() {
  at_work
  : >"$run/upped"
  compose up -d || fail "Docker did not start the relay"
  wait_box
  echo "the relay runs"
  rm -f "$run/pid"
}

take_back() {
  end_work
  if [ -e "$run/made-compose" ]; then
    if [ -e "$run/made-data" ]; then all=-v; else all=; fi
    # With the file still there the relay can be removed later.
    if [ -e "$run/upped" ]; then compose down $all || fail "Docker did not remove the relay"; fi
    rm -f "$file"
    rmdir "$dir" 2>/dev/null
  elif [ -e "$run/old-compose" ]; then
    cp "$run/old-compose" "$file"
    if [ -e "$run/upped" ]; then compose up -d || fail "Docker did not start the relay from before"; fi
  else
    service_back
  fi
  rm -rf "$run"
}

compose_file() {
  in_docker || fail "the relay of Octo is not in Docker here"
  echo octo-file
  cat "$file"
}

restart_relay() {
  if in_docker; then
    compose up -d && compose restart "$box" || fail "Docker did not start the relay"
    wait_box
  else
    restart
  fi
}

# The secret goes to the device that asked, over SSH, and nowhere else.
code() {
  if in_docker; then
    echo "domain=$(domain_of "$file")"
    echo "key=$(docker exec "$box" cat /data/relay-secret 2>/dev/null)"
  else
    mine
    echo "domain=$(domain_of "$unit")"
    echo "key=$(cat "$data/relay-secret" 2>/dev/null)"
  fi
}

log_relay() {
  { if in_docker; then docker logs -n 300 "$box" 2>&1; else log; fi; } | hide
}

# With its key: a relay installed later has another one.
remove() {
  if in_docker; then
    compose down -v || fail "Docker did not remove the relay"
    rm -f "$file"
    rmdir "$dir" 2>/dev/null
  else
    mine
    say $ctl disable --now "$svc.service" || fail "the service did not stop"
    rm -f "$unit"
    $ctl daemon-reload
    rm -rf "$data"
  fi
  rm -rf "$run"
  echo "the relay is removed"
}
