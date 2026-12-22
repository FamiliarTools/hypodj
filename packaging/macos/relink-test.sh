#!/usr/bin/env bash
# The relinking test: a user replaces an LGPL library in the bundle with their
# own build, signed ad hoc, and the program still starts. Three runs, each on
# its own copy, each with the library replaced by a changed copy (an extra
# LC_RPATH, so its bytes and code directory hash differ) signed with
# `codesign --force -s -`, exactly the step the notices tell users to take:
#
#   shipped  the executable signed ad hoc with the hardened runtime and
#            packaging/macos/entitlements.plist
#            (com.apple.security.cs.disable-library-validation), as the
#            Developer ID step signs it. It MUST start: the daemon answers
#            MPD ping (test-hypodj-headless.sh), or djq stays up for 8 s.
#   enforced the executable signed ad hoc with the hardened runtime and
#            library validation forced on (`--options runtime,library`), no
#            entitlements. It MUST NOT start, and dyld must say why: the
#            library is "not valid for use in process". This is the check a
#            Developer ID hardened runtime applies, and it shows a user's ad
#            hoc library is refused wherever library validation runs.
#   runtime  the hardened runtime without the entitlements and without the
#            flag. Printed, not judged: it loads, see below.
#
# What an ad hoc run cannot show (probed on macOS 15.8, arm64 and x86_64,
# packaging/README.md "Limits"): the hardened runtime turns library
# validation on only for a process with a team identifier, which needs an
# Apple-issued certificate. Ad hoc and self-signed executables have none, so
# the `runtime` run loads the replaced library, and the entitlement does not
# lift the explicit `library` flag either (both refuse with it). That the
# entitlement lifts the Developer ID check is first exercised by a signed run
# of master. In a pull request run every bundled library is ad hoc, so the
# `enforced` refusal names whichever library dyld maps first.
#
#   relink-test.sh tarball <stage-dir>     replaces lib/libmpv.2.dylib, runs hypodj
#   relink-test.sh app <HypoDJ.app>        replaces QtCore, runs djq
#
# Silent: HYPODJ_AUDIO=null, and djq points at a port nothing listens on.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
mode=${1:?usage: relink-test.sh tarball <stage-dir> | app <HypoDJ.app>}
src=${2:?usage: relink-test.sh tarball <stage-dir> | app <HypoDJ.app>}
ent="$here/entitlements.plist"
work=$(mktemp -d)
pid=""
trap '[ -n "$pid" ] && kill "$pid" 2>/dev/null; rm -rf "$work"' EXIT
export HYPODJ_AUDIO=null

cdhash() { codesign -dvvv "$1" 2>&1 | sed -n 's/^CDHash=//p'; }

# <executable> <library> <run: shipped|enforced|runtime>
prepare() {
  local exe=$1 lib=$2 run=$3 old new
  case "$run" in
    shipped) codesign --force --options runtime --entitlements "$ent" -s - "$exe" ;;
    enforced) codesign --force --options runtime,library -s - "$exe" ;;
    runtime) codesign --force --options runtime -s - "$exe" ;;
  esac
  codesign -dv "$exe" 2>&1 | grep -E '^(Identifier|CodeDirectory|Signature)' || true
  codesign -d --entitlements - "$exe" 2>/dev/null | grep -o 'com\.apple\.security\.cs\.[a-z-]*' || true
  if [ "$run" = enforced ]; then
    codesign -dv "$exe" 2>&1 | grep -q 'library-validation' \
      || { echo "$exe is not signed with library validation" >&2; exit 1; }
  fi
  old=$(cdhash "$lib")
  cp "$lib" "$work/replacement"
  install_name_tool -add_rpath @loader_path/user-build "$work/replacement" 2>/dev/null
  codesign --force -s - "$work/replacement"
  new=$(cdhash "$work/replacement")
  [ -n "$new" ] && [ "$new" != "$old" ] || { echo "replacement is not a different signed file" >&2; exit 1; }
  mv "$work/replacement" "$lib"
  echo "replaced $(basename "$lib"): CDHash $old -> $new (ad hoc)"
}

# <program> <log>: the enforced run must have failed by library validation.
refused() {
  if grep -q 'not valid for use in process' "$2"; then
    echo "PASS (enforced): $1 with library validation and no entitlements refused the ad hoc signed library:"
    grep -m 1 -o 'Library not loaded: [^ ]*' "$2" || true
    grep -m 1 -o 'not valid for use in process: [^)]*' "$2" || true
  else
    echo "FAIL (enforced): $1 did not start, but not because library validation refused a library:" >&2
    sed -n 1,12p "$2" >&2
    exit 1
  fi
}

# Runs djq for 8 s; returns 0 if it was still up.
run_djq() {
  local exe=$1 log=$2
  MPD_HOST=127.0.0.1 MPD_PORT=1 "$exe" > "$log" 2>&1 &
  pid=$!
  sleep 8
  if kill -0 "$pid" 2>/dev/null; then
    kill "$pid"; wait "$pid" 2>/dev/null || true; pid=""
    return 0
  fi
  wait "$pid" 2>/dev/null || true; pid=""
  return 1
}

case "$mode" in
  tarball)
    for run in shipped enforced runtime; do
      d="$work/$run"
      cp -R "$src" "$d"
      echo "== $run"
      prepare "$d/bin/hypodj" "$d/lib/libmpv.2.dylib" "$run"
      case "$run" in
        shipped)
          PORT=${PORT:-16602} "$root/packaging/test-hypodj-headless.sh" "$d/bin"
          echo "PASS (shipped): hypodj (hardened runtime, disable-library-validation) runs with a replaced, ad hoc signed libmpv"
          ;;
        enforced)
          if "$d/bin/hypodj" --version > "$work/enforced.log" 2>&1; then
            echo "FAIL (enforced): hypodj with library validation loaded the ad hoc signed libmpv:" >&2
            cat "$work/enforced.log" >&2
            exit 1
          fi
          refused hypodj "$work/enforced.log"
          ;;
        runtime)
          if "$d/bin/hypodj" --version > "$work/runtime.log" 2>&1; then
            echo "runtime (not judged): hypodj with the hardened runtime alone loaded the ad hoc signed libmpv (no team identifier, so no library validation)"
          else
            echo "runtime (not judged): hypodj with the hardened runtime alone refused the ad hoc signed libmpv:"
            sed -n 1,6p "$work/runtime.log"
          fi
          ;;
      esac
    done
    ;;
  app)
    for run in shipped enforced runtime; do
      d="$work/$run/HypoDJ.app"
      mkdir -p "$work/$run"
      cp -R "$src" "$d"
      echo "== $run"
      qtcore=$(find "$d/Contents/Frameworks/QtCore.framework" -type f -name QtCore -path '*/Versions/*' | head -n 1)
      [ -n "$qtcore" ] || { echo "no QtCore in $d" >&2; exit 1; }
      prepare "$d/Contents/MacOS/djq" "$qtcore" "$run"
      case "$run" in
        shipped)
          if run_djq "$d/Contents/MacOS/djq" "$work/djq.log"; then
            echo "PASS (shipped): djq (hardened runtime, disable-library-validation) runs with a replaced, ad hoc signed QtCore"
          else
            echo "djq exited early with the replaced QtCore:" >&2; cat "$work/djq.log" >&2; exit 1
          fi
          ;;
        enforced)
          if run_djq "$d/Contents/MacOS/djq" "$work/enforced.log"; then
            echo "FAIL (enforced): djq with library validation stayed up with the ad hoc signed QtCore" >&2
            exit 1
          fi
          refused djq "$work/enforced.log"
          ;;
        runtime)
          if run_djq "$d/Contents/MacOS/djq" "$work/runtime.log"; then
            echo "runtime (not judged): djq with the hardened runtime alone loaded the ad hoc signed QtCore (no team identifier, so no library validation)"
          else
            echo "runtime (not judged): djq with the hardened runtime alone exited early:"
            sed -n 1,6p "$work/runtime.log"
          fi
          ;;
      esac
    done
    ;;
  *) echo "usage: relink-test.sh tarball <stage-dir> | app <HypoDJ.app>" >&2; exit 2 ;;
esac
