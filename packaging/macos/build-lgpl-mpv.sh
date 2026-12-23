#!/usr/bin/env bash
# Build the LGPL-only libmpv and FFmpeg the macOS tarballs bundle, with the
# libraries libmpv needs, from the pinned upstream source releases in
# lgpl-mpv-sources.tsv (each archive checked against its sha256).
#
#   build-lgpl-mpv.sh <prefix> <download-dir>
#
# Needs a C/C++ compiler, make, meson, ninja and pkg-config on PATH. Every
# library is a shared library, so each one stays replaceable in the bundle.
#
# What makes it LGPL:
#   - FFmpeg without --enable-gpl, --enable-version3 or --enable-nonfree, and
#     with --disable-autodetect, so no external library joins unasked (no
#     x264, x265 or anything else; postproc is GPL-only and stays off). The
#     native decoders, demuxers, parsers, encoders (pcm_s16le, pcm_f32le),
#     muxers (wav), filters (volume, astats, asetnsamples, aresample) and
#     protocols (http, https through macOS Secure Transport) are all LGPL.
#   - mpv with -Dgpl=false (mpv's own switch: every GPL-only source is left
#     out and the build refuses a GPL-only option), libmpv only, and every
#     optional feature off (-Dauto_features=disabled) except the CoreAudio
#     output and zlib. No Lua, no rubberband, no lzo, no cplayer.
#   - fribidi, FreeType, HarfBuzz and libass with their optional features off.
#
# Writes <prefix>/share/hypodj-lgpl/manifest.tsv: every dylib in
# <prefix>/lib (symlinks included) with the package that installed it, its
# version, licence and source archive, which macos-third-party-notices.py
# reads. Product-agnostic apart from that file's directory name.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
prefix=${1:?usage: build-lgpl-mpv.sh <prefix> <download-dir>}
dl=${2:?usage: build-lgpl-mpv.sh <prefix> <download-dir>}
pins=${PINS:-$here/lgpl-mpv-sources.tsv}
jobs=${JOBS:-4}
for t in meson ninja pkg-config make cc; do
  command -v "$t" >/dev/null || { echo "$t missing" >&2; exit 1; }
done
mkdir -p "$prefix/lib" "$dl"
prefix=$(cd "$prefix" && pwd)
dl=$(cd "$dl" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Only this prefix's .pc files: a library installed on the build machine
# (Homebrew's, say) can never stand in for one built here.
export PKG_CONFIG_LIBDIR="$prefix/lib/pkgconfig"
unset PKG_CONFIG_PATH
darwin=0
[ "$(uname -s)" = Darwin ] && darwin=1

manifest="$prefix/share/hypodj-lgpl/manifest.tsv"
mkdir -p "$(dirname "$manifest")"
printf '# dylib\tpackage\tversion\tlicence\tsource archive\tsha256\n' > "$manifest"

# The archive's file name: the URL's, prefixed with the package name when it
# does not start with it (a tag or commit archive).
archive_name() {
  local base
  base=$(basename "$2")
  case "$(echo "$base" | tr 'A-Z' 'a-z')" in "$1"*) echo "$base" ;; *) echo "$1-$base" ;; esac
}

meson_build() { # <source-dir> <meson options>...
  local src=$1; shift
  meson setup "$work/build-$(basename "$src")" "$src" --prefix="$prefix" --libdir=lib \
    --buildtype=release --default-library=shared --wrap-mode=nofallback \
    -Dauto_features=disabled "$@"
  meson compile -C "$work/build-$(basename "$src")" -j "$jobs"
  meson install -C "$work/build-$(basename "$src")"
}

build_fribidi() {
  meson_build "$1" -Ddocs=false -Dbin=false -Dtests=false
}
build_freetype() {
  meson_build "$1" -Dharfbuzz=disabled -Dpng=disabled -Dbrotli=disabled -Dbzip2=disabled \
    -Dzlib=internal -Dtests=disabled
}
build_harfbuzz() {
  meson_build "$1" -Dfreetype=enabled -Draster=disabled -Dvector=disabled -Dgpu=disabled \
    -Dsubset=disabled -Dtests=disabled -Ddocs=disabled -Dutilities=disabled \
    -Dbenchmark=disabled -Dintrospection=disabled
}
build_libass() {
  local font=()
  [ "$darwin" = 1 ] && font=(-Dcoretext=enabled)
  meson_build "$1" -Dfontconfig=disabled -Ddirectwrite=disabled -Dasm=disabled \
    -Dlibunibreak=disabled -Drequire-system-font-provider=false ${font[@]+"${font[@]}"}
}
build_ffmpeg() {
  local extra=()
  # Secure Transport is macOS's own TLS (part of the OS, not shipped): https
  # streams from the music server without bundling a TLS library.
  [ "$darwin" = 1 ] && extra=(--enable-securetransport)
  # x86 assembly would need nasm; the audio paths gain nothing worth that.
  case "$(uname -m)" in x86_64|i?86) extra+=(--disable-x86asm) ;; esac
  (
    cd "$1"
    # The one change to FFmpeg's source (LGPL-2.1 section 2: this script ships
    # in the third-party source tar, and the patched file says so). Secure
    # Transport read tls_ca_file through the stream's protocol whitelist,
    # which mpv sets to network protocols only ("file" is never in it), so a
    # CA file was always refused and tls-ca-file could not work. The CA,
    # certificate and key are local files the caller names, as the OpenSSL
    # and GnuTLS backends read them; the patch reads them through "file"
    # alone. Nothing else gains access to anything.
    patch -p1 --forward <<'PATCH'
--- a/libavformat/tls_securetransport.c
+++ b/libavformat/tls_securetransport.c
@@ -85,9 +85,14 @@
         goto end;
     }
 
+    /* Modified by HypoDJ, 2026-12-23, the only change to this file: the
+     * CA, certificate and key are local files the caller names (OpenSSL
+     * and GnuTLS read them from the file system), so they are read through
+     * the file protocol alone, not the stream's network whitelist, which
+     * never holds "file" and so refused every tls_ca_file. */
     if ((ret = ffio_open_whitelist(&s, path, AVIO_FLAG_READ,
                                    &h->interrupt_callback, NULL,
-                                   h->protocol_whitelist, h->protocol_blacklist)) < 0)
+                                   "file", NULL)) < 0)
         goto end;
 
     if ((ret = avio_size(s)) < 0)
PATCH
    ./configure --prefix="$prefix" --enable-shared --disable-static \
      --disable-autodetect --disable-programs --disable-doc --disable-avdevice \
      --enable-zlib ${extra[@]+"${extra[@]}"}
    make -j "$jobs"
    make install
  )
  # The licence configure settled on, as FFmpeg itself reports it.
  grep -E '^#define (CONFIG_GPL|CONFIG_VERSION3|CONFIG_NONFREE) ' "$1/config.h"
  if grep -Eq '^#define (CONFIG_GPL|CONFIG_VERSION3|CONFIG_NONFREE) 1' "$1/config.h"; then
    echo "FFmpeg configured as GPL, version 3 or nonfree; refusing" >&2; exit 1
  fi
}
# Build tools only: unpacked, then used by libplacebo's build.
BUILD_TOOLS=" vulkan-headers jinja2 markupsafe fast_float "
build_libplacebo() {
  # Its git submodules, which the release archive does not carry: Vulkan's
  # headers (for its API stubs) and jinja2 with markupsafe (for its shader
  # generator).
  mkdir -p "$1/3rdparty/jinja" "$1/3rdparty/markupsafe"
  rmdir "$1/3rdparty/Vulkan-Headers" 2>/dev/null || true
  cp -R "$(find "$work/src-vulkan-headers" -mindepth 1 -maxdepth 1 -type d)" "$1/3rdparty/Vulkan-Headers"
  # fast_float: header-only number parsing, required with libc++ (macOS).
  rmdir "$1/3rdparty/fast_float" 2>/dev/null || true
  cp -R "$(find "$work/src-fast_float" -mindepth 1 -maxdepth 1 -type d)" "$1/3rdparty/fast_float"
  cp -R "$(find "$work/src-jinja2" -mindepth 1 -maxdepth 1 -type d)/src" "$1/3rdparty/jinja/"
  cp -R "$(find "$work/src-markupsafe" -mindepth 1 -maxdepth 1 -type d)/src" "$1/3rdparty/markupsafe/"
  meson_build "$1" -Dvulkan=disabled -Dopengl=disabled -Dd3d11=disabled -Ddemos=false \
    -Dtests=false -Dbench=false -Dfuzz=false
}
build_mpv() {
  local ao=()
  [ "$darwin" = 1 ] && ao=(-Dcoreaudio=enabled)
  meson_build "$1" -Dgpl=false -Dlibmpv=true -Dcplayer=false -Dtests=false -Dfuzzers=false \
    -Dbuild-date=false -Dlua=disabled -Dgl=disabled -Dzlib=enabled \
    -Dmanpage-build=disabled -Dhtml-build=disabled -Dpdf-build=disabled ${ao[@]+"${ao[@]}"}
  # mpv's own record of the build: the feature list must not hold gpl.
  if grep -E '^#define HAVE_GPL 1' "$work/build-$(basename "$1")/config.h"; then
    echo "mpv configured as GPL; refusing" >&2; exit 1
  fi
}

while IFS=$'\t' read -r name version url sha licence; do
  case "$name" in ''|'#'*) continue ;; esac
  archive="$dl/$(archive_name "$name" "$url")"
  if [ ! -f "$archive" ] || ! echo "$sha  $archive" | shasum -a 256 -c - >/dev/null 2>&1; then
    curl -fsSL --retry 3 -o "$archive.part" "$url"
    mv "$archive.part" "$archive"
  fi
  echo "$sha  $archive" | shasum -a 256 -c -
  mkdir "$work/src-$name"
  tar -xf "$archive" -C "$work/src-$name"
  case "$BUILD_TOOLS" in *" $name "*) echo "=== $name $version (build tool, not shipped)"; continue ;; esac
  src=$(find "$work/src-$name" -mindepth 1 -maxdepth 1 -type d | head -n 1)
  before=$(cd "$prefix/lib" && ls -1 *.dylib *.so* 2>/dev/null | sort || true)
  echo "=== $name $version ($licence)"
  "build_$name" "$src"
  after=$(cd "$prefix/lib" && ls -1 *.dylib *.so* 2>/dev/null | sort || true)
  new=$(comm -13 <(printf '%s\n' "$before") <(printf '%s\n' "$after") | sed '/^$/d')
  [ -n "$new" ] || { echo "$name installed no shared library" >&2; exit 1; }
  while IFS= read -r lib; do
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$lib" "$name" "$version" "$licence" "$url" "$sha" >> "$manifest"
  done <<< "$new"
done < "$pins"
cat "$manifest"
