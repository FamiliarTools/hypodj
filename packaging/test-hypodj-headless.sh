#!/usr/bin/env bash
# Headless, silent test of a staged or installed HypoDJ: the binaries load
# (which is what proves the bundled dylibs on macOS), and the daemon answers the
# MPD protocol. HYPODJ_AUDIO=null is forced: nothing ever reaches a speaker.
#
#   packaging/test-hypodj-headless.sh <bin-dir>
#
# FORBID_LIB_PREFIX=/opt/homebrew/ (macOS): run the daemon under
# DYLD_PRINT_LIBRARIES and fail if it loads anything from that prefix.
set -euo pipefail
bin=${1:?usage: test-hypodj-headless.sh <bin-dir>}
export HYPODJ_AUDIO=null
# No desktop, no session bus (so no MPRIS player appears), no state dir (so
# the store and tape stay off).
unset DISPLAY WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS STATE_DIRECTORY

for b in hypodj djc dj dj-gui dj-mcp; do
  [ -x "$bin/$b" ] || { echo "missing $bin/$b" >&2; exit 1; }
done
"$bin/hypodj" --version
"$bin/djc" --completions fish > /dev/null
"$bin/dj" --completions fish > /dev/null

work=$(mktemp -d)
port=${PORT:-16600}
cat > "$work/config.toml" <<CFG
[server]
# Nothing listens here: the test needs no music server and no network.
url = "http://127.0.0.1:9"
username = "test"
password = "test"
client_name = "hypodj-package-test"

[mpd]
bind = "127.0.0.1:$port"

[mpris]
enable = false

[store]
enable = false

[tape]
enable = false
CFG

# dyld turns logging on when the variable merely exists, so set it only here.
[ -n "${FORBID_LIB_PREFIX:-}" ] && export DYLD_PRINT_LIBRARIES=1
HOME="$work" XDG_STATE_HOME="$work/state" XDG_CONFIG_HOME="$work/config" \
  RUST_LOG=info "$bin/hypodj" "$work/config.toml" > "$work/daemon.log" 2>&1 &
unset DYLD_PRINT_LIBRARIES
pid=$!
trap 'kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; rm -rf "$work"' EXIT

greeting=""
for _ in $(seq 1 60); do
  if ! kill -0 "$pid" 2>/dev/null; then
    echo "daemon exited early:" >&2; cat "$work/daemon.log" >&2; exit 1
  fi
  if { exec 3<>"/dev/tcp/127.0.0.1/$port"; } 2>/dev/null; then
    read -r -t 5 greeting <&3 || true
    break
  fi
  sleep 0.5
done
case "$greeting" in
  "OK MPD "*) echo "greeting: $greeting" ;;
  *) echo "no MPD greeting (got: '$greeting')" >&2; cat "$work/daemon.log" >&2; exit 1 ;;
esac
printf 'ping\n' >&3
read -r -t 5 reply <&3 || true
[ "$reply" = "OK" ] || { echo "ping got: '$reply'" >&2; cat "$work/daemon.log" >&2; exit 1; }
printf 'close\n' >&3
exec 3>&-
if [ -n "${FORBID_LIB_PREFIX:-}" ]; then
  if ! grep -q 'dyld' "$work/daemon.log"; then
    echo "DYLD_PRINT_LIBRARIES produced no output; cannot prove the bundle" >&2; exit 1
  fi
  if grep -F "$FORBID_LIB_PREFIX" "$work/daemon.log" >&2; then
    echo "the daemon loaded libraries from $FORBID_LIB_PREFIX (above)" >&2; exit 1
  fi
  echo "no library loaded from $FORBID_LIB_PREFIX"
fi
echo "daemon answered MPD ping on 127.0.0.1:$port, silent (HYPODJ_AUDIO=null)"
