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
#            entitlements. It MUST NOT start, and dyld must say why: a library
#            is "not valid for use in process". This proves only that library
#            validation, where it runs, refuses an ad hoc signed library, which
#            is why a Developer ID build (where the hardened runtime runs it)
#            carries the entitlement. It is NOT a discriminating control for
#            the entitlement: it refuses every non-platform library, swapped or
#            not, and the refusal names whichever one dyld maps first.
#   enforced+entitlements  the same with the entitlements. It MUST NOT
#            start either: the entitlement does not lift the explicit
#            `library` flag (pinned here, so a change in macOS fails loudly).
#   runtime  the hardened runtime without the entitlements and without the
#            flag. Printed, not judged: it loads, see below.
#
# Why no run tells the entitlement's effect apart (probed on macOS 15.8,
# arm64 and x86_64, packaging/README.md "Limits"): the hardened runtime turns
# library validation on only for a process with a team identifier, which
# needs an Apple-issued certificate. Ad hoc and self-signed executables have
# none, so the `runtime` run loads the replaced library with or without the
# entitlement, and with the `library` flag both refuse. That the entitlement
# lifts the Developer ID check is first exercised by a signed run of master.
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

# <executable> <library> <run: shipped|enforced|enforced+entitlements|runtime>
prepare() {
  local exe=$1 lib=$2 run=$3 old new
  case "$run" in
    shipped) codesign --force --options runtime --entitlements "$ent" -s - "$exe" ;;
    enforced) codesign --force --options runtime,library -s - "$exe" ;;
    enforced+entitlements)
      codesign --force --options runtime,library --entitlements "$ent" -s - "$exe" ;;
    runtime) codesign --force --options runtime -s - "$exe" ;;
  esac
  codesign -dv "$exe" 2>&1 | grep -E '^(Identifier|CodeDirectory|Signature)' || true
  codesign -d --entitlements - "$exe" 2>/dev/null | grep -o 'com\.apple\.security\.cs\.[a-z-]*' || true
  if [ "$run" != shipped ] && [ "$run" != runtime ]; then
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

# <run> <program> <log>: an enforced run must have failed by library validation.
refused() {
  if grep -q 'not valid for use in process' "$3"; then
    echo "PASS ($1): $2 under forced library validation refused an ad hoc signed library:"
    grep -m 1 -o 'Library not loaded: [^ ]*' "$3" || true
    grep -m 1 -o 'not valid for use in process: [^)]*' "$3" || true
  else
    echo "FAIL ($1): $2 did not start, but not because library validation refused a library:" >&2
    sed -n 1,12p "$3" >&2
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
    for run in shipped enforced enforced+entitlements runtime; do
      d="$work/$run"
      cp -R "$src" "$d"
      echo "== $run"
      prepare "$d/bin/hypodj" "$d/lib/libmpv.2.dylib" "$run"
      case "$run" in
        shipped)
          PORT=${PORT:-16602} "$root/packaging/test-hypodj-headless.sh" "$d/bin"
          echo "PASS (shipped): hypodj (hardened runtime, disable-library-validation) runs with a replaced, ad hoc signed libmpv"
          ;;
        enforced*)
          if "$d/bin/hypodj" --version > "$work/$run.log" 2>&1; then
            echo "FAIL ($run): hypodj under forced library validation loaded the ad hoc signed libraries:" >&2
            cat "$work/$run.log" >&2
            exit 1
          fi
          refused "$run" hypodj "$work/$run.log"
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
    for run in shipped enforced enforced+entitlements runtime; do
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
        enforced*)
          if run_djq "$d/Contents/MacOS/djq" "$work/$run.log"; then
            echo "FAIL ($run): djq under forced library validation stayed up with the ad hoc signed libraries" >&2
            exit 1
          fi
          refused "$run" djq "$work/$run.log"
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
