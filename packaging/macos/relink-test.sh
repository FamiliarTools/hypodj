#!/usr/bin/env bash
# The relinking test: a user replaces an LGPL library in the bundle with their
# own build, signed ad hoc, and the program still starts. On a copy:
#   1. the executable is signed with the hardened runtime and
#      packaging/macos/entitlements.plist (com.apple.security.cs.disable-library-validation),
#      ad hoc, as the Developer ID signing step signs it with a real identity;
#   2. the library is replaced by a changed copy (an extra LC_RPATH, so its
#      bytes and code directory hash differ) signed with `codesign --force -s -`,
#      exactly the step the notices tell users to take;
#   3. the program must start: the daemon answers MPD ping
#      (test-hypodj-headless.sh), or djq stays up for 8 seconds.
# A control run signs the executable with the hardened runtime but without
# the entitlements and reports whether the replaced library still loads; it
# is printed, not judged (ad hoc, it loads either way: an ad hoc process has
# no team identifier for library validation to compare).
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

# <copy-root> <executable> <library> <with-entitlements: 1|0>
prepare() {
  local exe=$2 lib=$3 with=$4 old new
  if [ "$with" = 1 ]; then
    codesign --force --options runtime --entitlements "$ent" -s - "$exe"
  else
    codesign --force --options runtime -s - "$exe"
  fi
  codesign -dv "$exe" 2>&1 | grep -E '^(Identifier|CodeDirectory|Signature)' || true
  codesign -d --entitlements - "$exe" 2>/dev/null | grep -o 'com\.apple\.security\.cs\.[a-z-]*' || true
  old=$(cdhash "$lib")
  cp "$lib" "$work/replacement"
  install_name_tool -add_rpath @loader_path/user-build "$work/replacement" 2>/dev/null
  codesign --force -s - "$work/replacement"
  new=$(cdhash "$work/replacement")
  [ -n "$new" ] && [ "$new" != "$old" ] || { echo "replacement is not a different signed file" >&2; exit 1; }
  mv "$work/replacement" "$lib"
  echo "replaced $(basename "$lib"): CDHash $old -> $new (ad hoc)"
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
    for v in yes no; do
      d="$work/$v"
      cp -R "$src" "$d"
      echo "== $( [ "$v" = yes ] && echo 'with' || echo 'control, without') the entitlements"
      prepare "$d" "$d/bin/hypodj" "$d/lib/libmpv.2.dylib" "$( [ "$v" = yes ] && echo 1 || echo 0)"
      if [ "$v" = yes ]; then
        PORT=${PORT:-16602} "$root/packaging/test-hypodj-headless.sh" "$d/bin"
        echo "PASS: hypodj (hardened runtime, disable-library-validation) runs with a replaced, ad hoc signed libmpv"
      elif "$d/bin/hypodj" --version > "$work/control.log" 2>&1; then
        echo "control: hypodj without the entitlements also loaded the replaced libmpv"
      else
        echo "control: hypodj without the entitlements refused the replaced libmpv:"
        sed -n 1,6p "$work/control.log"
      fi
    done
    ;;
  app)
    for v in yes no; do
      d="$work/$v/HypoDJ.app"
      mkdir -p "$work/$v"
      cp -R "$src" "$d"
      echo "== $( [ "$v" = yes ] && echo 'with' || echo 'control, without') the entitlements"
      qtcore=$(find "$d/Contents/Frameworks/QtCore.framework" -type f -name QtCore -path '*/Versions/*' | head -n 1)
      [ -n "$qtcore" ] || { echo "no QtCore in $d" >&2; exit 1; }
      prepare "$d" "$d/Contents/MacOS/djq" "$qtcore" "$( [ "$v" = yes ] && echo 1 || echo 0)"
      if [ "$v" = yes ]; then
        if run_djq "$d/Contents/MacOS/djq" "$work/djq.log"; then
          echo "PASS: djq (hardened runtime, disable-library-validation) runs with a replaced, ad hoc signed QtCore"
        else
          echo "djq exited early with the replaced QtCore:" >&2; cat "$work/djq.log" >&2; exit 1
        fi
      elif run_djq "$d/Contents/MacOS/djq" "$work/control.log"; then
        echo "control: djq without the entitlements also loaded the replaced QtCore"
      else
        echo "control: djq without the entitlements refused the replaced QtCore:"
        sed -n 1,6p "$work/control.log"
      fi
    done
    ;;
  *) echo "usage: relink-test.sh tarball <stage-dir> | app <HypoDJ.app>" >&2; exit 2 ;;
esac
