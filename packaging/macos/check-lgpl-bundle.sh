#!/usr/bin/env bash
# The licence and feature gate for a staged macOS tree's bundled libmpv and
# FFmpeg: compiles lgpl-gate.c against the libraries in <stage-dir>/lib (the
# ones that ship) and runs it from a directory beside them, so the
# @executable_path/../lib load paths resolve to exactly those files.
#
#   check-lgpl-bundle.sh <stage-dir> <include-dir>
#
# <include-dir> holds the FFmpeg and mpv headers (the build prefix's
# include/). FORBID_LIB_PREFIX=<dir>/ (optional): fail if the gate loads any
# library from there (DYLD_PRINT_LIBRARIES), as test-hypodj-headless.sh does.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
stage=$(cd "${1:?usage: check-lgpl-bundle.sh <stage-dir> <include-dir>}" && pwd)
inc=${2:?usage: check-lgpl-bundle.sh <stage-dir> <include-dir>}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/bin" "$work/run"
ln -s "$stage/lib" "$work/lib"

libs=()
for l in mpv avcodec avformat avfilter avutil swresample swscale; do
  f=$(ls "$stage/lib/lib$l".*dylib 2>/dev/null | head -n 1 || true)
  [ -n "$f" ] || { echo "lib$l is not bundled in $stage/lib" >&2; exit 1; }
  libs+=("$f")
done
cc -O1 -Wall -o "$work/bin/lgpl-gate" "$here/lgpl-gate.c" -I"$inc" "${libs[@]}"
echo "lgpl-gate links:"
otool -L "$work/bin/lgpl-gate" | tail -n +2

[ -n "${FORBID_LIB_PREFIX:-}" ] && export DYLD_PRINT_LIBRARIES=1
rc=0
"$work/bin/lgpl-gate" "$work/run" > "$work/gate.log" 2> "$work/dyld.log" || rc=$?
unset DYLD_PRINT_LIBRARIES
cat "$work/gate.log"
if [ -n "${FORBID_LIB_PREFIX:-}" ]; then
  grep -q dyld "$work/dyld.log" || { echo "no dyld output; cannot prove the bundle" >&2; exit 1; }
  if grep -F "$FORBID_LIB_PREFIX" "$work/dyld.log" >&2; then
    echo "the gate loaded libraries from $FORBID_LIB_PREFIX (above)" >&2; exit 1
  fi
  echo "no library loaded from $FORBID_LIB_PREFIX"
else
  cat "$work/dyld.log" >&2
fi
exit "$rc"
