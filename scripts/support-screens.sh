#!/usr/bin/env nix-shell
#! nix-shell -i bash -p bash util-linux xorg-server xwininfo dbus gawk coreutils gnugrep
# Headless, SILENT proof screenshots of Support HypoDJ, Send Feedback and the one
# mention in djg and djq (docs/design/support-and-feedback.md).
#
# Everything this starts is private and torn down on exit:
# - a probe daemon with audio = null, MPRIS off, the offline store OFF and a
#   private state dir, on port 6700 (never 6600), configured from a COPY of the
#   runtime config's [server] block (the copy is deleted; nothing is printed);
# - an Xvfb over the run's OWN /tmp, display picked by -displayfd, never :0
#   (scripts/private-x.sh); GTK forced to x11 and Qt to xcb;
# - each app under `env -i` with a private HOME, XDG_RUNTIME_DIR, XDG_STATE_HOME
#   and its own D-Bus, and `xdg-open` stubbed on PATH so no real browser or mail
#   app can ever open (the stub logs the URL it was handed).
#
# Usage: scripts/support-screens.sh <djg> <djq> <hypodj-daemon> <out-dir>
# SHOTS="<app>-<name> ..." takes only those shots.
set -euo pipefail
# Its own /tmp before anything else (scripts/private-x.sh): the Xvfb below can
# never touch the host's /tmp/.X11-unix or take :0.
. "$(dirname "$0")/private-x.sh"
private_x_enter "$(realpath "$0")" "$@"

DJG=${1:?djg binary}
DJQ=${2:?djq binary}
DAEMON=${3:?hypodj daemon binary}
OUT=${4:?output dir}
PORT=6700
mkdir -p "$OUT"
TMP=$(mktemp -d /tmp/support-proof.XXXXXX)
chmod 700 "$TMP"
PIDS=()
cleanup() {
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done
  wait 2>/dev/null || true
  cp "$TMP"/*.log "$OUT"/ 2>/dev/null || true
  rm -rf "$TMP"
}
trap cleanup EXIT
trap "exit 1" INT TERM

SRC=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/hypodj/config.toml
awk '/^\[/{keep = ($0 == "[server]")} keep' "$SRC" >"$TMP/config.toml"
cat >>"$TMP/config.toml" <<EOC

[mpd]
bind = "127.0.0.1:$PORT"

[mpris]
enable = false

[store]
enable = false
EOC
mkdir -p "$TMP/state" "$TMP/bin"
env -i PATH="$PATH" HOME="$TMP" HYPODJ_AUDIO=null STATE_DIRECTORY="$TMP/state" \
  RUST_LOG=warn "$DAEMON" "$TMP/config.toml" >"$TMP/daemon.log" 2>&1 &
PIDS+=($!)
for _ in $(seq 50); do
  (exec 3<>/dev/tcp/127.0.0.1/$PORT) 2>/dev/null && break
  sleep 0.2
done
# Stopped with an empty queue: the resting moment the mention waits for.
exec 3<>/dev/tcp/127.0.0.1/$PORT && { read -r -t 5 _ <&3; printf 'clear\nclose\n' >&3; exec 3<&-; } || true

# The stub: records the URL, opens nothing, reports success.
cat >"$TMP/bin/xdg-open" <<'EOS'
#!/bin/sh
printf '%s\n' "$1" >>"$XDGOPEN_LOG"
exit 0
EOS
chmod 755 "$TMP/bin/xdg-open"

private_x_start 1280x900x24 "$TMP/xvfb.log"
PIDS+=("$XVFB_PID")
sleep 1

# A person who has listened 14 days over 3 weeks: the mention is due.
due_state() { # dir
  mkdir -p "$1/hypodj"
  printf 'first_seen = "2026-01-01"\nlistened_days = 20\nlast_listened = "2026-02-01"\nmention = "due"\n' >"$1/hypodj/support.toml"
}

shot() { # app name settle [env...]
  local app=$1 name=$2 settle=$3
  shift 3
  # SHOTS="djq-cut djg-mention" re-takes only those.
  case " ${SHOTS:-$app-$name} " in *" $app-$name "*) ;; *) return 0 ;; esac
  local home="$TMP/home-$app-$name"
  mkdir -p "$home/run" "$home/state"
  chmod 700 "$home/run"
  [ "$name" = mention ] && due_state "$home/state"
  local common=(PATH="$TMP/bin:$PATH" HOME="$home" XDG_RUNTIME_DIR="$home/run" XDG_STATE_HOME="$home/state"
    DISPLAY="$DISP" XDG_DATA_DIRS="${XDG_DATA_DIRS:-}" HYPODJ_PORT=$PORT XDGOPEN_LOG="$TMP/xdg-open.log")
  if [ "$app" = djg ]; then
    env -i "${common[@]}" GDK_BACKEND=x11 GSK_RENDERER=cairo NO_AT_BRIDGE=1 GTK_A11Y=none \
      DJG_SCREENSHOT="$OUT/djg-$name.png" DJG_SETTLE="$settle" "$@" \
      dbus-run-session -- "$DJG" >"$TMP/djg-$name.log" 2>&1 &
  else
    env -i "${common[@]}" QT_QPA_PLATFORM=xcb QT_QUICK_BACKEND=software \
      ${QML_IMPORT_PATH:+QML_IMPORT_PATH="$QML_IMPORT_PATH"} ${QT_PLUGIN_PATH:+QT_PLUGIN_PATH="$QT_PLUGIN_PATH"} \
      DJQ_SCREENSHOT="$OUT/djq-$name.png" DJQ_SETTLE="$settle" "$@" \
      dbus-run-session -- "$DJQ" >"$TMP/djq-$name.log" 2>&1 &
  fi
  local pid=$!
  sleep 3
  echo "$app-$name windows on $DISP: $(DISPLAY=$DISP xwininfo -root -tree | grep -ci hypodj || true)"
  wait "$pid" || true
  echo "$OUT/$app-$name.png"
  [ -f "$home/state/hypodj/support.toml" ] && sed "s/^/  $app-$name support.toml: /" "$home/state/hypodj/support.toml"
}

BODY="The fade into the next album was abrupt."
shot djg support 5 DJG_ACTION=app.support
shot djg feedback 6 DJG_ACTION=app.feedback "DJG_FEEDBACK_BODY=$BODY" DJG_FEEDBACK_JOURNAL=1
shot djg mention 72
shot djq support 5 DJQ_OPEN=support
shot djq feedback 6 DJQ_OPEN=feedback "DJQ_FEEDBACK_BODY=$BODY" DJQ_FEEDBACK_JOURNAL=1
shot djq mention 72
# A draft over the link cap: the confirm offers Copy Full Text (nothing is copied
# or handed over until a click).
LONGBODY=$(printf 'every word of it %.0s' $(seq 400))
shot djg cut 7 DJG_ACTION=app.feedback "DJG_FEEDBACK_BODY=$LONGBODY" DJG_FEEDBACK_SEND=issue
shot djq cut 7 DJQ_OPEN=feedback "DJQ_FEEDBACK_BODY=$LONGBODY" DJQ_FEEDBACK_SEND=issue
