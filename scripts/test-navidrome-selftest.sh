#!/usr/bin/env nix-shell
#! nix-shell -i bash -p bash util-linux coreutils python3 procps
# Regression test for scripts/test-navidrome.sh:
# - a `start` that fails BEFORE Navidrome launches must exit 1 and must not
#   signal the caller's process group (an unset pid once turned the clean-up
#   into `kill -- -0`);
# - a malformed command line exits 2, never 1;
# - a SIGTERM during a download exits 143 and leaves no partial download;
# - `stop` refuses an env file whose state dir is not exactly what `start` made;
# - live, against a synthetic-library server: `run` leaves an earlier `start`'s
#   pointer alone, keeps the command's status when the command stopped the
#   server itself, exits 143 on SIGTERM; `api` failures exit 1.
#
# Each start case runs inside a throwaway session (setsid -w), with no job
# control, exactly like a CI step or an agent's shell, so a regression kills only
# that session and never this script or its caller. The pointer file lives in a
# private XDG_RUNTIME_DIR, so a real test Navidrome's pointer is never touched.
#
# Usage: scripts/test-navidrome-selftest.sh [--no-live]   (SCRIPT=<path> tests another copy)
set -euo pipefail
unset LD_LIBRARY_PATH
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
SCRIPT=${SCRIPT:-$HERE/test-navidrome.sh}
export TEST_NAVIDROME_ASSETS=${TEST_NAVIDROME_ASSETS:-$HERE/test-library}
LIVE=1
[ "${1:-}" = --no-live ] && LIVE=0
T=$(mktemp -d /tmp/test-navidrome-selftest.XXXXXX)
mkdir -p "$T/run" && chmod 700 "$T/run"
export XDG_RUNTIME_DIR=$T/run
LPID=""
SPID=""
cleanup() {
  [ -z "$LPID" ] || kill "$LPID" 2>/dev/null || true
  [ -z "$SPID" ] || kill "$SPID" 2>/dev/null || true
  if [ -f "$T/start1.env" ]; then "$SCRIPT" stop "$(cat "$T/start1.env")" >/dev/null 2>&1 || true; fi
  rm -rf "$T"
}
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

# 3. Usage errors exit 2 (a refusal is 1).
expect_rc() { # expect_rc <name> <rc> <command...>
  local name=$1 want=$2 rc=0; shift 2
  "$@" >"$T/$name.out" 2>&1 || rc=$?
  if [ "$rc" = "$want" ]; then echo "ok   $name: rc=$rc"; else echo "FAIL $name: rc=$rc, want $want: $(tr '\n' ' ' <"$T/$name.out")"; fail=1; fi
}
expect_rc usage-start-bogus 2 "$SCRIPT" start --bogus
expect_rc usage-start-nolib 2 "$SCRIPT" start --library
expect_rc usage-start-badlib 2 "$SCRIPT" start --library x
expect_rc usage-run-no-dashes 2 "$SCRIPT" run true
expect_rc usage-run-badlib 2 "$SCRIPT" run --library x -- true
expect_rc usage-api-noendpoint 2 "$SCRIPT" api
expect_rc usage-no-verb 2 "$SCRIPT"
expect_rc usage-relative-tmpdir 2 env TEST_NAVIDROME_TMPDIR=rel "$SCRIPT" start --library synthetic
expect_rc api-nothing-running 1 env TEST_NAVIDROME_ENV= "$SCRIPT" api ping

ok_if() { # ok_if <name> <test...>
  local name=$1; shift
  if "$@"; then echo "ok   $name"; else echo "FAIL $name"; fail=1; fi
}

# signal_inside <leader pid> <signal>: every process in the leader's group but the
# leader (nix-shell, whose own death by signal would also read as 128+n).
signal_inside() {
  local p
  for p in $(pgrep -g "$1"); do [ "$p" = "$1" ] || kill "-$2" "$p" 2>/dev/null || true; done
}

# 4. SIGTERM while a file downloads: exit 143, no .part.* and no state dir left.
mkdir -p "$T/slowassets" "$T/slowcache"
python3 -I -c '
import http.server, socketserver, sys, time
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200); self.send_header("Content-Length", "100000000"); self.end_headers()
        self.wfile.write(b"x" * 4096); self.wfile.flush(); time.sleep(600)
    def log_message(self, *a): pass
s = socketserver.TCPServer(("127.0.0.1", 0), H)
open(sys.argv[1], "w").write(str(s.server_address[1])); s.serve_forever()' "$T/slowport" &
SPID=$!
for _ in $(seq 50); do [ -s "$T/slowport" ] && break; sleep 0.1; done
printf 'track\t%s\thttp://127.0.0.1:%s/a.mp3\tA\tB\t2026\t1\tT\tG\tCC BY 3.0\n' \
  "$(printf '0%.0s' $(seq 64))" "$(cat "$T/slowport")" >"$T/slowassets/manifest.tsv"
: >"$T/slowassets/ATTRIBUTION"
before=$(compgen -G '/tmp/hypodj-test-navidrome.*' | sort || true)
# shellcheck disable=SC2016 # expanded by the inner bash, on purpose
setsid bash -c 'echo $$ >"$1"; shift; exec "$@"' _ "$T/slow.pid" \
  env TEST_NAVIDROME_ASSETS="$T/slowassets" HYPODJ_TEST_LIBRARY_CACHE="$T/slowcache" \
  "$SCRIPT" start --library cc >"$T/slow.out" 2>&1 &
SLOW=$!
for _ in $(seq 300); do compgen -G "$T/slowcache/.part.*" >/dev/null && break; sleep 0.1; done
if ! compgen -G "$T/slowcache/.part.*" >/dev/null; then
  echo "FAIL sigterm-download: no partial download appeared: $(tr '\n' ' ' <"$T/slow.out")"; fail=1
fi
signal_inside "$(cat "$T/slow.pid")" TERM
rc=0; wait "$SLOW" || rc=$?
after=$(compgen -G '/tmp/hypodj-test-navidrome.*' | sort || true)
if [ "$rc" != 143 ] || compgen -G "$T/slowcache/.part.*" >/dev/null || [ "$before" != "$after" ]; then
  echo "FAIL sigterm-download: rc=$rc parts=$(ls -A "$T/slowcache") new-dirs=$(comm -13 <(echo "$before") <(echo "$after"))"; fail=1
else
  echo "ok   sigterm-download: rc=143, no .part left, no state dir left"
fi
kill "$SPID" 2>/dev/null || true; SPID=""

# 5. stop refuses a state dir that is not the env file's own, plain parent.
mkdir -p "$T/hypodj-test-navidrome.decoy" "$T/forged"
: >"$T/hypodj-test-navidrome.decoy/keep"
printf "TEST_NAVIDROME_DIR='%s'\nTEST_NAVIDROME_PID=''\n" "$T/hypodj-test-navidrome.decoy" >"$T/forged/env"
expect_rc guard-not-parent 1 "$SCRIPT" stop "$T/forged/env"
mkdir -p "$T/hypodj-test-navidrome.x"
printf "TEST_NAVIDROME_DIR='%s'\nTEST_NAVIDROME_PID=''\n" "$T/hypodj-test-navidrome.x/../hypodj-test-navidrome.decoy" \
  >"$T/hypodj-test-navidrome.x/env"
expect_rc guard-dotdot 1 "$SCRIPT" stop "$T/hypodj-test-navidrome.x/env"
if [ -f "$T/hypodj-test-navidrome.decoy/keep" ]; then echo "ok   guard-decoy-intact"; else echo "FAIL guard-decoy-intact: the decoy was removed"; fail=1; fi

# 6. Live, against real synthetic-library servers.
if [ "$LIVE" = 1 ]; then
  "$SCRIPT" start --library synthetic >"$T/start1.env" 2>"$T/start1.err" || { echo "FAIL live start: $(cat "$T/start1.err")"; fail=1; }
  E1=$(cat "$T/start1.env")
  ok_if pointer-after-start [ "$(cat "$T/run/hypodj-test-navidrome.current")" = "$E1" ]
  expect_rc api-ok 0 "$SCRIPT" api ping
  expect_rc api-bad-endpoint 1 "$SCRIPT" api noSuchEndpointHere
  # The command stops its own server and exits 7: run must still exit 7.
  # shellcheck disable=SC2016 # expanded by the inner sh, on purpose
  expect_rc run-keeps-status 7 env SCRIPT="$SCRIPT" "$SCRIPT" run --library synthetic -- \
    sh -c '"$SCRIPT" stop "$TEST_NAVIDROME_ENV" >/dev/null 2>&1; exit 7'
  ok_if run-leaves-pointer [ "$(cat "$T/run/hypodj-test-navidrome.current" 2>/dev/null)" = "$E1" ]
  expect_rc status-first-still-found 0 "$SCRIPT" status
  # SIGTERM while the command runs: 143, and the run's server is gone.
  # shellcheck disable=SC2016 # expanded by the inner shells, on purpose
  setsid bash -c 'echo $$ >"$1"; shift; exec "$@"' _ "$T/run.pid" \
    "$SCRIPT" run --library synthetic -- sh -c 'echo "$TEST_NAVIDROME_DIR" >"$0"; exec sleep 600' "$T/run.dir" \
    >"$T/runterm.out" 2>&1 &
  RUNP=$!
  for _ in $(seq 600); do [ -s "$T/run.dir" ] && break; sleep 0.1; done
  signal_inside "$(cat "$T/run.pid")" TERM
  rc=0; wait "$RUNP" || rc=$?
  if [ "$rc" = 143 ] && [ -s "$T/run.dir" ] && [ ! -e "$(cat "$T/run.dir")" ]; then
    echo "ok   run-sigterm: rc=143, its state dir removed"
  else
    echo "FAIL run-sigterm: rc=$rc dir=$(cat "$T/run.dir" 2>/dev/null): $(tr '\n' ' ' <"$T/runterm.out")"; fail=1
  fi
  # A trailing-slash TEST_NAVIDROME_TMPDIR: the run's dir is still removed.
  mkdir -p "$T/base"
  # shellcheck disable=SC2016 # expanded by the inner sh, on purpose
  expect_rc run-trailing-slash-base 0 env TEST_NAVIDROME_TMPDIR="$T/base/" "$SCRIPT" run --library synthetic -- \
    sh -c 'case $TEST_NAVIDROME_DIR in *//*) exit 9 ;; esac; echo "$TEST_NAVIDROME_DIR" >"$0"' "$T/slash.dir"
  ok_if trailing-slash-dir-removed [ -s "$T/slash.dir" ] && [ ! -e "$(cat "$T/slash.dir")" ]
  ok_if trailing-slash-nothing-left [ -z "$(ls -A "$T/base")" ]
  # A stop that fails under run is said, not swallowed (the status still stands).
  # shellcheck disable=SC2016 # expanded by the inner sh, on purpose
  expect_rc run-stop-failure-warns 7 env SCRIPT="$SCRIPT" "$SCRIPT" run --library synthetic -- \
    sh -c '"$SCRIPT" stop "$TEST_NAVIDROME_ENV" >/dev/null 2>&1; exit 7'
  ok_if run-stop-failure-warning grep -q 'warning: the teardown' "$T/run-stop-failure-warns.out"
  expect_rc stop-first 0 "$SCRIPT" stop
  [ -d "$(dirname "$E1")" ] || rm -f "$T/start1.env"
  ok_if pointer-removed-by-stop [ ! -e "$T/run/hypodj-test-navidrome.current" ]
fi

# Nothing left behind by the failed starts.
if compgen -G '/tmp/hypodj-test-navidrome.*' >/dev/null; then
  echo "note: /tmp/hypodj-test-navidrome.* dirs exist (another run may own them)"
fi
if [ "$fail" = 0 ]; then echo PASS; else echo FAILED; exit 1; fi
