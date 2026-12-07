#!/usr/bin/env nix-shell
#! nix-shell -i bash -p bash util-linux coreutils python3
# Regression test for scripts/test-navidrome.sh: a `start` that fails BEFORE
# Navidrome launches must exit 1 and must not signal the caller's process group
# (an unset pid once turned the clean-up into `kill -- -0`).
#
# Each case runs inside a throwaway session (setsid -w), with no job control,
# exactly like a CI step or an agent's shell, so a regression kills only that
# session and never this script or its caller.
#
# Usage: scripts/test-navidrome-selftest.sh   (SCRIPT=<path> tests another copy)
set -euo pipefail
unset LD_LIBRARY_PATH
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
SCRIPT=${SCRIPT:-$HERE/test-navidrome.sh}
export TEST_NAVIDROME_ASSETS=${TEST_NAVIDROME_ASSETS:-$HERE/test-library}
T=$(mktemp -d /tmp/test-navidrome-selftest.XXXXXX)
LPID=""
cleanup() { [ -z "$LPID" ] || kill "$LPID" 2>/dev/null || true; rm -rf "$T"; }
trap cleanup EXIT
fail=0

# case <name> <env assignments...> -- <start args...>
case_() {
  local name=$1; shift
  local envs=()
  while [ "$1" != -- ]; do envs+=("$1"); shift; done
  shift
  local out=$T/$name.out
  # shellcheck disable=SC2016 # expanded by the inner bash, on purpose
  setsid -w env "${envs[@]}" SCRIPT="$SCRIPT" bash -c '
    trap "echo WRAPPER GOT SIGTERM; exit 99" TERM
    rc=0; "$SCRIPT" start "$@" >/dev/null 2>&1 || rc=$?
    echo "child rc=$rc"' wrapper "$@" >"$out" 2>&1 || true
  if grep -q 'WRAPPER GOT SIGTERM' "$out" || ! grep -qx 'child rc=1' "$out"; then
    echo "FAIL $name: $(tr '\n' ' ' <"$out")"; fail=1
  else
    echo "ok   $name: $(tr '\n' ' ' <"$out")"
  fi
}

# 1. --library cc with the download unreachable: fails while fetching.
case_ cc-download-fails "HYPODJ_TEST_LIBRARY_CACHE=$T/emptycache" https_proxy=http://127.0.0.1:9 \
  HTTPS_PROXY=http://127.0.0.1:9 -- --library cc

# 2. TEST_NAVIDROME_PORT already taken: fails after the library, before launch.
PORT=$(python3 -I -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')
python3 -I -c 'import socket,sys,time; s=socket.socket(); s.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1); s.bind(("127.0.0.1",int(sys.argv[1]))); s.listen(); time.sleep(600)' "$PORT" &
LPID=$!
for _ in $(seq 50); do (exec 3<>"/dev/tcp/127.0.0.1/$PORT") 2>/dev/null && break; sleep 0.1; done
case_ port-busy "TEST_NAVIDROME_PORT=$PORT" -- --library synthetic

# Nothing left behind by the failed starts.
if compgen -G '/tmp/hypodj-test-navidrome.*' >/dev/null; then
  echo "note: /tmp/hypodj-test-navidrome.* dirs exist (another run may own them)"
fi
if [ "$fail" = 0 ]; then echo PASS; else echo FAILED; exit 1; fi
