#!/usr/bin/env bash
# Familiar Tools packaging: print the version under [workspace.package] in a
# Cargo.toml (default ./Cargo.toml). The one place a version is read from.
#   workspace-version.sh [path/to/Cargo.toml]
set -euo pipefail
f=${1:-Cargo.toml}
v=$(awk '
  /^\[/ { inpkg = ($0 ~ /^\[workspace\.package\][[:space:]]*$/) ; next }
  inpkg && /^version[[:space:]]*=/ { split($0, a, "\""); print a[2]; exit }
' "$f")
[ -n "$v" ] || { echo "no version under [workspace.package] in $f" >&2; exit 1; }
printf '%s\n' "$v"
