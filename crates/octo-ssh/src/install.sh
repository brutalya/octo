# Functions for the Octo node of the user who is signed in. install.rs sends this file, a few
# variables and one call to `sh` over SSH; everything is read before anything runs.
# What a run changes is noted in $run first, so that `undo` can take back just that.
set -u
umask 077
# Not set over some connections, and of another user after `su`.
if [ ! -O "${XDG_RUNTIME_DIR:-/}" ] || [ "$(id -u)" = 0 ]; then
  export XDG_RUNTIME_DIR="/run/user/$(id -u)"
  export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
fi
svc=octo-node
bin="$HOME/.local/bin/octo-server"
data="$HOME/.local/share/octo-node"
token="$data/token"
units="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
unit="$units/$svc.service"
run="$HOME/.cache/octo-install"
ctl="systemctl --user"

fail() { echo "octo-fail: $*"; exit 1; }
say() { echo "$ $*"; "$@"; }

# The key of a relay is in its log.
hide() { sed 's/key=[^ ]*/key=.../g'; }

unit_port() { sed -n 's/^ExecStart=.* --addr 127\.0\.0\.1:\([0-9]*\) .*/\1/p' "$unit" 2>/dev/null | head -n 1; }
main_pid() { $ctl show -p MainPID --value "$svc.service" 2>/dev/null; }

# The number of the socket that listens on 127.0.0.1:$1, or on all addresses.
listener() {
  h=$(printf '%04X' "$1")
  awk -v h="$h" '$4 == "0A" && ($2 == "0100007F:" h || $2 == "00000000:" h) { print $10; exit }' /proc/net/tcp
}

# Whether it is our service that listens on port $1. Anyone on the server can take a free port:
# the token and pairing codes are given to nothing else.
ours() {
  pid=$(main_pid)
  [ "${pid:-0}" -gt 0 ] 2>/dev/null || return 1
  i=$(listener "$1")
  [ -n "$i" ] && ls -l "/proc/$pid/fd" 2>/dev/null | grep -qF "socket:[$i]"
}

wait_ours() {
  n=0
  gone=0
  until ours "$1"; do
    n=$((n + 1))
    # Longer than systemd waits before it starts a service again.
    if [ "$(main_pid)" = 0 ]; then gone=$((gone + 1)); else gone=0; fi
    if [ "$n" -gt 100 ] || [ "$gone" -gt 20 ]; then
      journalctl --user -u "$svc" -n 20 --no-pager -o cat 2>/dev/null | hide
      fail "the service did not start"
    fi
    sleep 0.3
  done
}

lingers() { [ "$(loginctl show-user "$(id -un)" -p Linger --value 2>/dev/null)" = yes ]; }

# Whether a node runs here that is not ours, in a container say. A relay is no node.
other_node() {
  for q in $(pgrep -x 'octo-server|octo-desktop' 2>/dev/null); do
    tr '\0' ' ' <"/proc/$q/cmdline" 2>/dev/null | grep -qF -e --relay-only || return 0
  done
  return 1
}

# relay.sh has more to say.
look_more() { :; }

look() {
  echo octo-look
  echo "os=$(uname -s)"
  echo "arch=$(uname -m)"
  echo "system=$( (. /etc/os-release && echo "$PRETTY_NAME") 2>/dev/null)"
  $ctl show-environment >/dev/null 2>&1 && echo services=1
  { command -v curl || command -v wget; } >/dev/null 2>&1 && echo fetch=1
  command -v sha256sum >/dev/null 2>&1 && echo sum=1
  lingers && echo linger=1
  [ -x "$bin" ] && echo "version=$("$bin" --version 2>/dev/null | head -n 1)"
  p=$port
  if [ -f "$unit" ]; then
    p=$(unit_port)
    p=${p:-$port}
    echo unit=1
  elif other_node; then
    echo other=1
  fi
  echo "port=$p"
  [ -d "$data" ] && echo data=1
  [ -n "$(listener "$p")" ] && echo busy=1
  if ours "$p"; then
    echo running=1
    [ "$svc" = octo-node ] && echo "status=$("$bin" status --addr "127.0.0.1:$p" --token-file "$token" 2>/dev/null | head -n 1)"
  fi
  look_more
  echo octo-end
}

# What an earlier run left is in use.
works() { p=$(unit_port) && [ -n "$p" ] && ours "$p"; }

# When process $1 started: a number that is used again is told apart by it.
born() { cut -d ' ' -f 22 "/proc/$1/stat" 2>/dev/null; }
at_work() { echo "$$ $(born $$)" >"$run/pid"; }

# Takes the place of a run: one at a time for this user. $by is `device:program:number`, $prev
# the one before from the same place, which has ended.
begin() {
  mkdir -p "$HOME/.cache"
  if [ -d "$run" ]; then
    held=$(cat "$run/by" 2>/dev/null)
    if [ "${held%%:*}" = "${by%%:*}" ] && [ "${held%:*}" != "${by%:*}" ]; then
      : # the same device before it was started again
    elif [ -n "$prev" ] && [ "$held" = "$prev" ]; then
      :
    elif [ -z "$(find "$run" -maxdepth 0 -mmin +20)" ]; then
      fail "another device is installing Octo here now"
    fi
    end_work
    # The node may have been in use since: data is never taken back this late.
    rm -f "$run/made-data" "$run/made-linger"
    if works; then rm -rf "$run"; else take_back; fi
  fi
  mkdir "$run" || fail "cannot write to $HOME/.cache"
  echo "$by" >"$run/by" || { rm -rf "$run"; fail "cannot write to $HOME/.cache"; }
}

download() {
  at_work
  echo "$ download $url"
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL -o "$run/new" "$url" &
  else
    wget -q -O "$run/new" "$url" &
  fi
  got=$!
  trap 'kill $got 2>/dev/null; exit 130' TERM HUP INT
  wait $got || fail "the download did not work"
  trap - TERM HUP INT
  if [ "$(sha256sum "$run/new" | cut -d ' ' -f 1)" != "$sum" ]; then
    rm -f "$run/new"
    fail "the file is not the released one: its checksum is different"
  fi
  echo "SHA-256 $sum"
  chmod 755 "$run/new"
  "$run/new" --version || fail "the program does not run here"
  rm -f "$run/pid"
}

unit_text() {
  cat <<UNIT
[Unit]
Description=Octo node

[Service]
ExecStart=%h/.local/bin/octo-server --addr 127.0.0.1:$port --data-dir %h/.local/share/octo-node --token-file %h/.local/share/octo-node/token --framed
Environment=PATH=%h/.local/bin:/usr/local/bin:/usr/bin:/bin
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
UNIT
}

service() {
  at_work
  [ -d "$data" ] || : >"$run/made-data"
  $ctl is-active -q "$svc.service" 2>/dev/null && : >"$run/was-active"
  if [ ! -f "$unit" ] && [ -n "$(listener "$port")" ]; then
    fail "port $port is in use on this server"
  fi
  mkdir -p "${bin%/*}" "$units" "$data"
  if [ -e "$bin" ]; then cp -p "$bin" "$run/old-bin.part" && mv "$run/old-bin.part" "$run/old-bin" || fail "the disk of the server is full"; else : >"$run/made-bin"; fi
  if [ -e "$unit" ]; then cp -p "$unit" "$run/old-unit.part" && mv "$run/old-unit.part" "$run/old-unit" || fail "the disk of the server is full"; else : >"$run/made-unit"; fi
  mv -f "$run/new" "$bin" || fail "cannot write $bin"
  unit_text >"$run/unit" || fail "the disk of the server is full"
  mv -f "$run/unit" "$unit" || fail "cannot write $unit"
  if [ "$linger" = 1 ] && ! lingers; then
    : >"$run/made-linger"
    say loginctl --no-ask-password enable-linger ||
      fail "this user may not keep services running: run 'sudo loginctl enable-linger $(id -un)' there, then try again"
  fi
  say $ctl daemon-reload || fail "systemd did not take the service"
  say $ctl enable "$svc.service" || fail "systemd did not take the service"
  say $ctl restart "$svc.service" || fail "the service did not start"
  wait_ours "$port"
  echo "octo-server listens on 127.0.0.1:$port"
  rm -f "$run/pid"
}

# Ends the process of the run that $run is of.
end_work() {
  p= t=
  [ -f "$run/pid" ] && read -r p t <"$run/pid"
  if [ -n "$t" ] && [ "$(born "$p")" = "$t" ] && kill "$p" 2>/dev/null; then
    n=0
    while kill -0 "$p" 2>/dev/null && [ "$n" -lt 25 ]; do n=$((n + 1)); sleep 0.2; done
    kill -9 "$p" 2>/dev/null
  fi
}

# Only what the run $by did.
undo() {
  if [ "$(cat "$run/by" 2>/dev/null)" = "$by" ]; then take_back; fi
}

take_back() {
  end_work
  service_back
  rm -rf "$run"
}

service_back() {
  if [ -e "$run/made-unit" ]; then
    $ctl disable --now "$svc.service" >/dev/null 2>&1
    rm -f "$unit"
    $ctl daemon-reload
  elif [ -e "$run/old-unit" ]; then
    $ctl stop "$svc.service"
    mv -f "$run/old-unit" "$unit"
    $ctl daemon-reload
  fi
  if [ -e "$run/made-bin" ]; then
    rm -f "$bin"
  elif [ -e "$run/old-bin" ]; then
    mv -f "$run/old-bin" "$bin"
  fi
  if [ -e "$run/was-active" ]; then $ctl restart "$svc.service"; fi
  if [ -e "$run/made-linger" ]; then loginctl --no-ask-password disable-linger; fi
  if [ -e "$run/made-data" ]; then rm -rf "$data"; fi
}

finish() {
  if [ "$(cat "$run/by" 2>/dev/null)" = "$by" ]; then rm -rf "$run"; fi
}

mine() {
  port=$(unit_port)
  [ -n "$port" ] || fail "the service of Octo is not there any more"
}

restart() {
  mine
  say $ctl restart "$svc.service" || fail "the service did not start"
  wait_ours "$port"
}

join() {
  mine
  ours "$port" || fail "the Octo service does not run"
  # Only now: what comes earlier could be read together with this script.
  echo octo-ready
  exec "$bin" join --addr "127.0.0.1:$port" --token-file "$token" --name "$name" --allow-agents 2>&1 <&3
}

leave() {
  mine
  ours "$port" || fail "the Octo service does not run"
  "$bin" leave --addr "127.0.0.1:$port" --token-file "$token" 2>&1 || fail "the node did not leave its network"
}

log() {
  journalctl --user -u "$svc" -n 300 --no-pager -o short-iso 2>&1
}

page() {
  mine
  ours "$port" || fail "the Octo service does not run"
  echo "port=$port"
  echo "token=$(cat "$token")"
}

# The data stays: it may hold chats and files that are nowhere else.
uninstall() {
  mine
  if ours "$port"; then "$bin" leave --addr "127.0.0.1:$port" --token-file "$token" 2>&1; fi
  say $ctl disable --now "$svc.service" || fail "the service did not stop"
  rm -f "$unit" "$bin"
  rm -rf "$run"
  $ctl daemon-reload
  echo "kept $data"
}
