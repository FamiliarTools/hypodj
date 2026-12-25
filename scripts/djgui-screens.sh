#!/usr/bin/env nix-shell
#! nix-shell -i bash -p bash util-linux xorg-server xterm xwininfo xdotool xwd imagemagick pngquant oxipng nix gawk coreutils gnugrep
# Headless, SILENT README screenshots for dj-gui (sixel cover art in an xterm),
# written under the names README.md uses and optimized in place.
#
# Everything this starts is private and torn down on exit:
# - a probe daemon with audio = null, MPRIS off, the offline store in a throwaway
#   dir capped at ~120 MB, on port 6730 (never 6600), configured from a COPY of the
#   runtime config's [server] block (the copy is deleted; nothing is printed from it);
# - an Xvfb over the run's OWN /tmp, display picked by -displayfd, never :0
#   (scripts/private-x.sh);
# - xterm + dj-gui under `env -i` with a private HOME / XDG_RUNTIME_DIR, no D-Bus.
#
# Usage: scripts/djgui-screens.sh <dj-gui-binary> <hypodj-daemon-binary> [outdir]
# (outdir defaults to the repo's Screenshots/).
# DJGUI_TEST_LIBRARY=synthetic|cc takes the server from scripts/test-navidrome.sh
# instead, started INSIDE the run's own /tmp (a TEST_NAVIDROME_ENV from outside is
# refused: its files live in the host /tmp, which this run does not see).
# ONLY="a b" re-takes just those shots. ALBUM="album/<id>" picks the starting album.
set -euo pipefail
. "$(dirname "$0")/private-x.sh"
if [ "${HYPODJ_PRIVATE_X_TMP:-}" != 1 ] && [ -n "${TEST_NAVIDROME_ENV:-}" ]; then
  echo "djgui-screens: run with DJGUI_TEST_LIBRARY=synthetic|cc instead of under test-navidrome.sh run" >&2
  exit 2
fi
private_x_enter "$(realpath "$0")" "$@"
if [ -n "${DJGUI_TEST_LIBRARY:-}" ] && [ -z "${TEST_NAVIDROME_ENV:-}" ]; then
  exec "$(dirname "$0")/test-navidrome.sh" run --library "$DJGUI_TEST_LIBRARY" -- "$(realpath "$0")" "$@"
fi

DJGUI=${1:?dj-gui binary}
DAEMON=${2:?hypodj daemon binary}
OUT=${3:-$(cd "$(dirname "$0")/.." && pwd)/Screenshots}
PORT=6730
mkdir -p "$OUT"
TMP=$(mktemp -d /tmp/djgui-shots.XXXXXX)
chmod 700 "$TMP"
PIDS=()
cleanup() {
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done
  wait 2>/dev/null || true
  if [ -n "${DJGUI_LOGDIR:-}" ]; then mkdir -p "$DJGUI_LOGDIR"; cp "$TMP"/*.log "$DJGUI_LOGDIR"/ 2>/dev/null || true; fi
  rm -rf "$TMP"
}
trap cleanup EXIT
trap "exit 1" INT TERM

. "$(dirname "$0")/screens-fonts.sh"

SRC=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/hypodj/config.toml
# TEST_NAVIDROME_ENV (scripts/test-navidrome.sh) serves the shots from the local
# test library instead of the runtime config's server.
if [ -n "${TEST_NAVIDROME_ENV:-}" ]; then
  SRC=$(grep '^TEST_NAVIDROME_HYPODJ_SERVER=' "$TEST_NAVIDROME_ENV" | cut -d= -f2- | tr -d "'")
fi
awk '/^\[/{keep = ($0 == "[server]")} keep' "$SRC" >"$TMP/config.toml"
cat >>"$TMP/config.toml" <<EOF

[mpd]
bind = "127.0.0.1:$PORT"

[mpris]
enable = false

[store]
enable = true
dir = "$TMP/store"
max_bytes = 120000000
EOF
mkdir -p "$TMP/store" "$TMP/state" "$TMP/home" "$TMP/run"
chmod 700 "$TMP/run"
env -i PATH="$PATH" HOME="$TMP/home" HYPODJ_AUDIO=null STATE_DIRECTORY="$TMP/state" \
  RUST_LOG=warn "$DAEMON" "$TMP/config.toml" >"$TMP/daemon.log" 2>&1 &
PIDS+=($!)
for _ in $(seq 50); do
  (exec 3<>/dev/tcp/127.0.0.1/$PORT) 2>/dev/null && break
  sleep 0.2
done

private_x_start 1600x1000x24 "$TMP/xvfb.log"
PIDS+=("$XVFB_PID")

mpd() {
  exec 3<>/dev/tcp/127.0.0.1/$PORT || return 0
  local line
  read -r -t 5 line <&3 || true
  printf '%s\n' "$1" >&3
  while read -r -t 60 line <&3; do
    [ "$line" = OK ] && break
    case "$line" in ACK*) break ;; esac
    printf '%s\n' "$line"
  done
  exec 3<&-
}
mpc() { mpd "$1" >/dev/null || true; }
mpc 'clear'
FIRST=${ALBUM:-$(mpd 'lsinfo albums/all' | awk -F': ' '/^directory: album\//&&!f{print $2; f=1}')} || true
[ -n "$FIRST" ] && mpc "add \"$FIRST\""
# Two more albums, so the queue reads like an evening and fills its pane.
if [ -z "${ALBUM:-}" ]; then
  for n in 4 5; do
    MORE=$(mpd 'lsinfo albums/all' | awk -F': ' -v n=$n '/^directory: album\//{i++} i==n{print $2}') || true
    [ -n "$MORE" ] && mpc "add \"$MORE\""
  done
fi
mpc 'play 2'
mpc 'setvol 60'
sleep 3

# shot <name> <keys...>: a fresh xterm + dj-gui, the key steps (xdotool args,
# ';'-separated) typed into it, then the window captured.
shot() {
  local name=$1 keys=$2 settle=${3:-14}
  if [ -n "${ONLY:-}" ] && [[ " $ONLY " != *" $name "* ]]; then return 0; fi
  env -i PATH="$PATH" HOME="$TMP/home" XDG_RUNTIME_DIR="$TMP/run" DISPLAY="$DISP" LANG=C.UTF-8 FONTCONFIG_FILE="$TMP/fonts.conf" \
    MPD_HOST=127.0.0.1 MPD_PORT=$PORT HYPODJ_NL_TRANSLATOR=rules \
    xterm -ti vt340 -xrm 'XTerm*decTerminalID: vt340' -xrm 'XTerm*numColorRegisters: 256' \
    -xrm 'XTerm*sixelScrolling: true' -xrm 'XTerm*allowWindowOps: true' -u8 \
    -fa 'DejaVu Sans Mono' -fs 10 -geometry 140x28+0+0 -bw 0 -b 6 \
    -bg '#1c1b1f' -fg '#dcd7ce' -cr '#dcd7ce' -title hypodj-shot \
    -e "$DJGUI" >"$TMP/xterm-$name.log" 2>&1 &
  local pid=$!
  sleep "$settle"
  local wid
  wid=$(DISPLAY=$DISP xdotool search --name 'hypodj-shot|HypoDJ|dj-gui' | head -1)
  DISPLAY=$DISP xwininfo -root -tree | grep -c xterm >/dev/null || echo "no xterm on $DISP" >&2
  # No window manager: focus follows the pointer, so park it inside the xterm.
  DISPLAY=$DISP xdotool mousemove 20 20
  if [ -n "$keys" ]; then
    local step
    IFS=';' read -ra steps <<<"$keys"
    for step in "${steps[@]}"; do
      case "$step" in
        "type "*) DISPLAY=$DISP xdotool type --delay 40 -- "${step#type }" ;;
        # shellcheck disable=SC2086
        *) DISPLAY=$DISP xdotool $step ;;
      esac
      sleep 0.6
    done
  fi
  sleep "${AFTER:-5}"
  DISPLAY=$DISP xwd -id "$wid" -silent | magick xwd:- "$TMP/$name.png"
  pngquant --quality 75-95 --strip --force --output "$OUT/$name.png" "$TMP/$name.png" || cp "$TMP/$name.png" "$OUT/$name.png"
  oxipng -q -o 4 --strip safe "$OUT/$name.png"
  kill "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  echo "$OUT/$name.png"
}

# P puts the cursor on the playing row, so the highlight and the marker agree.
shot dj-gui-queue "key P"
shot dj-gui-albums "key 2"
# The artist index, then the first artist opened to its albums.
shot dj-gui-artists "key 3"
shot dj-gui-artist "key 3;sleep 2;key l"
# The ask is announced: capture mid-countdown, so the strip shows the sentence and
# "in N s, at HH:MM:SS" (the countdown is 5 s; nothing answers it here).
AFTER=1 shot dj-gui-dj "key 5;type play something calmer;key Return"
shot dj-gui-find "key 6;type espranza;key Return"
