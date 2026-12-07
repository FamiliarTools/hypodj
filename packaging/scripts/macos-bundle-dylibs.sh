#!/usr/bin/env bash
# Familiar Tools packaging: make a staged macOS tree self-contained.
#
#   macos-bundle-dylibs.sh <stage-dir>
#
# Copies every non-system dylib the binaries in <stage-dir>/bin need (Homebrew
# libmpv and its tree, for example) into <stage-dir>/lib, rewrites the load
# paths to @executable_path/../lib, re-signs everything ad hoc (rewriting load
# paths breaks the linker's signature, and arm64 refuses to run unsigned code),
# then fails if any binary still points outside the system or the bundle.
# Product-agnostic: it knows nothing about HypoDJ.
set -euo pipefail
stage=${1:?usage: macos-bundle-dylibs.sh <stage-dir>}
command -v dylibbundler >/dev/null || { echo "dylibbundler missing (brew install dylibbundler)" >&2; exit 1; }

args=()
for b in "$stage"/bin/*; do
  [ -f "$b" ] && file -b "$b" | grep -q 'Mach-O' && args+=(-x "$b")
done
[ ${#args[@]} -gt 0 ] || { echo "no Mach-O binaries in $stage/bin" >&2; exit 1; }

mkdir -p "$stage/lib"
brew_prefix=$(brew --prefix 2>/dev/null || echo /opt/homebrew)
dylibbundler -of -cd -b "${args[@]}" -d "$stage/lib" -p @executable_path/../lib/ \
  -s "$brew_prefix/lib"

shopt -s nullglob
for f in "$stage"/lib/*.dylib "$stage"/bin/*; do
  file -b "$f" | grep -q 'Mach-O' || continue
  codesign --force --sign - "$f"
done

bad=0
for f in "$stage"/lib/*.dylib "$stage"/bin/*; do
  file -b "$f" | grep -q 'Mach-O' || continue
  while read -r dep; do
    case "$dep" in
      /usr/lib/*|/System/*|@executable_path/*|@loader_path/*) ;;
      *) echo "unbundled dependency in $f: $dep" >&2; bad=1 ;;
    esac
  done < <(otool -L "$f" | tail -n +2 | awk '{print $1}' | grep -v "^$(basename "$f")\$" || true)
done
[ "$bad" = 0 ] || exit 1
echo "bundled $(ls "$stage"/lib | wc -l | tr -d ' ') dylibs into $stage/lib"
