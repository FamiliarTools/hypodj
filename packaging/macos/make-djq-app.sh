#!/usr/bin/env bash
# Wrap the djq binary (Qt 6 / QML) into HypoDJ.app, bundle Qt with
# macdeployqt, sign ad hoc, and check nothing points outside the bundle.
#
#   packaging/macos/make-djq-app.sh <djq-binary> <out-dir>
#
# djq is a thin client: it talks MPD to a hypodj daemon (from the tarball or
# Homebrew) and carries no libmpv.
set -euo pipefail
djq=${1:?usage: make-djq-app.sh <djq-binary> <out-dir>}
out=${2:?usage: make-djq-app.sh <djq-binary> <out-dir>}
root=$(cd "$(dirname "$0")/../.." && pwd)
version=$("$root/packaging/scripts/workspace-version.sh" "$root/Cargo.toml")
app="$out/HypoDJ.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
install -m755 "$djq" "$app/Contents/MacOS/djq"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>HypoDJ</string>
  <key>CFBundleDisplayName</key><string>HypoDJ</string>
  <key>CFBundleIdentifier</key><string>tech.familiartools.HypoDJ</string>
  <key>CFBundleExecutable</key><string>djq</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>15.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.music</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST

# Homebrew splits Qt into one keg per module, linked together under
# $(brew --prefix)/lib; -libpath lets macdeployqt resolve @rpath across them.
libpath=()
command -v brew >/dev/null && libpath=(-libpath="$(brew --prefix)/lib")
macdeployqt "$app" -qmldir="$root/crates/hypodj-qt/qml" -always-overwrite ${libpath[@]+"${libpath[@]}"}
# Drop any search path that leads outside the bundle (the build's Homebrew
# lib dir, for example); the bundle's own @executable_path ones stay.
while IFS= read -r f; do
  file -b "$f" | grep -q 'Mach-O' || continue
  otool -l "$f" | awk '/cmd LC_RPATH/{r=1} r&&/ path /{print $2; r=0}' | while read -r rp; do
    case "$rp" in @executable_path/*|@loader_path/*) ;; *) install_name_tool -delete_rpath "$rp" "$f" ;; esac
  done
done < <(find "$app" -type f)
# The Qt licence notice (modules macdeployqt copied, LGPL-3.0 terms and text,
# where the Qt source is) and the Rust crates compiled into djq, before
# signing seals Resources.
qtver=""
command -v "${QMAKE:-qmake}" >/dev/null && qtver=$("${QMAKE:-qmake}" -query QT_VERSION 2>/dev/null || true)
qtfrom=()
if command -v brew >/dev/null && brew list --versions qtbase >/dev/null 2>&1; then
  qtfrom=(--homebrew)
  # A plugin or QML library counts as Qt only if one of Homebrew's Qt kegs
  # (every installed qt* formula: qtbase, qtdeclarative, qtsvg, ...) holds it.
  for keg in $(brew list --formula | grep -E '^qt'); do
    p=$(brew --prefix "$keg" 2>/dev/null) && [ -d "$p" ] && qtfrom+=(--qt-prefix "$(cd "$p" && pwd -P)")
  done
fi
non_qt=$(mktemp)
python3 "$root/packaging/macos/qt-notice.py" "$app" "$qtver" ${qtfrom[@]+"${qtfrom[@]}"} \
  --non-qt-out "$non_qt" --note "$root/packaging/macos/relinking-note.txt" --app-version "$version" >&2
# The non-Qt dylibs macdeployqt copied (ICU, PCRE2, GLib and the like), traced
# to the Homebrew packages that shipped them, the same way as the tarball's
# lib/: the paid-bundle check fails on any shipped library no notice names.
# The non-Qt libraries under PlugIns and Resources/qml go into the same notice.
if ls "$app/Contents/Frameworks/"*.dylib >/dev/null 2>&1 || [ -s "$non_qt" ]; then
  command -v brew >/dev/null || { echo "non-Qt dylibs in the bundle but no Homebrew to trace them" >&2; exit 1; }
  notice_stage=$(mktemp -d)
  mkdir "$notice_stage/lib"
  for f in "$app/Contents/Frameworks/"*.dylib; do
    [ -e "$f" ] && ln -s "$(cd "$(dirname "$f")" && pwd)/$(basename "$f")" "$notice_stage/lib/"
  done
  while IFS= read -r rel; do
    ln -s "$(cd "$app/Contents" && pwd)/$rel" "$notice_stage/lib/$(basename "$rel")"
  done < "$non_qt"
  python3 "$root/packaging/scripts/macos-third-party-notices.py" "$notice_stage" "$(brew --prefix)" \
    --note "$root/packaging/macos/relinking-note.txt" --version "$version" --libdir Contents/Frameworks/ >&2
  python3 - "$notice_stage/THIRD-PARTY-NOTICES.txt" "$app/Contents/Resources/THIRD-PARTY-NOTICES.txt" <<'PY'
import sys
src, dst = sys.argv[1], sys.argv[2]
text = open(src).read().replace("Third-party libraries bundled in lib/",
                                "Third-party libraries bundled in Contents/Frameworks/ (besides Qt)", 1)
open(dst, "w").write(text)
PY
  rm -rf "$notice_stage"
fi
rm -f "$non_qt"
python3 "$root/packaging/scripts/third-party-licences.py" generate \
  --manifest-path "$root/Cargo.toml" \
  --exceptions "$root/packaging/licence-exceptions.txt" \
  --bin djq "$app/Contents/Resources/THIRD-PARTY-CRATES.txt" >&2
codesign --force --deep --sign - "$app"

bad=0
while IFS= read -r f; do
  file -b "$f" | grep -q 'Mach-O' || continue
  id=$(otool -D "$f" | tail -n +2)
  while read -r dep; do
    [ "$dep" = "$id" ] && continue
    case "$dep" in
      /usr/lib/*|/System/*|@executable_path/*|@loader_path/*|@rpath/*) ;;
      *) echo "unbundled dependency in $f: $dep" >&2; bad=1 ;;
    esac
  done < <(otool -L "$f" | tail -n +2 | awk '{print $1}')
  while read -r rp; do
    case "$rp" in @executable_path/*|@loader_path/*) ;; *) echo "search path outside the bundle in $f: $rp" >&2; bad=1 ;; esac
  done < <(otool -l "$f" | awk '/cmd LC_RPATH/{r=1} r&&/ path /{print $2; r=0}')
done < <(find "$app" -type f)
[ "$bad" = 0 ] || exit 1
echo "$app"
