#!/usr/bin/env bash
# Familiar Tools packaging: tar a staged tree and write its sha256.
#
#   make-tarball.sh <stage-dir> <out-dir>
#
# The stage directory's own name is the artefact name, by convention
# <product>-<version>-<rust-target-triple> (see packaging/README.md), so the
# tarball unpacks into one directory of that name.
set -euo pipefail
stage=${1:?usage: make-tarball.sh <stage-dir> <out-dir>}
out=${2:?usage: make-tarball.sh <stage-dir> <out-dir>}
name=$(basename "$stage")
mkdir -p "$out"
out=$(cd "$out" && pwd)
# No AppleDouble (._*) files or extended attributes from macOS tar.
export COPYFILE_DISABLE=1
xattrs=()
tar --version 2>/dev/null | grep -q bsdtar && xattrs=(--no-xattrs)
tar -C "$(dirname "$stage")" ${xattrs[@]+"${xattrs[@]}"} -czf "$out/$name.tar.gz" "$name"
( cd "$out" && { command -v sha256sum >/dev/null && sha256sum "$name.tar.gz" || shasum -a 256 "$name.tar.gz"; } > "$name.tar.gz.sha256" )
echo "$out/$name.tar.gz"
