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
#
# BUNDLE_SEARCH_DIRS (optional, colon separated) adds directories dylibbundler
# searches BEFORE Homebrew's lib dir, so a same-named library in Homebrew can
# never stand in for one from them: dylibbundler finds an @rpath library through
# a relative LC_RPATH (@loader_path) or a search dir, never an absolute LC_RPATH.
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
search=()
IFS=: read -r -a extra <<< "${BUNDLE_SEARCH_DIRS:-}"
for d in ${extra[@]+"${extra[@]}"}; do
  [ -n "$d" ] && search+=(-s "$d")
done
search+=(-s "$brew_prefix/lib")
dylibbundler -of -cd -b "${args[@]}" -d "$stage/lib" -p @executable_path/../lib/ \
  "${search[@]}"

shopt -s nullglob
# dylibbundler can add the same LC_RPATH more than once (one per bundled
# dependency), and dyld on recent macOS refuses to load a binary with a
# duplicate LC_RPATH. Keep one of each.
for f in "$stage"/lib/*.dylib "$stage"/bin/*; do
  file -b "$f" | grep -q 'Mach-O' || continue
  otool -l "$f" | awk '/cmd LC_RPATH/{r=1} r&&/ path /{print $2; r=0}' | sort | uniq -c |
    while read -r n rp; do
      while [ "$n" -gt 1 ]; do
        install_name_tool -delete_rpath "$rp" "$f"
        n=$((n - 1))
      done
    done
done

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
for f in "$stage"/lib/*.dylib "$stage"/bin/*; do
  file -b "$f" | grep -q 'Mach-O' || continue
  dup=$(otool -l "$f" | awk '/cmd LC_RPATH/{r=1} r&&/ path /{print $2; r=0}' | sort | uniq -d)
  [ -z "$dup" ] || { echo "duplicate LC_RPATH in $f: $dup" >&2; bad=1; }
done
[ "$bad" = 0 ] || exit 1
echo "bundled $(ls "$stage"/lib | wc -l | tr -d ' ') dylibs into $stage/lib"
