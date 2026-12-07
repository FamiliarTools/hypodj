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
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)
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
done < <(find "$app" -type f)
[ "$bad" = 0 ] || exit 1
echo "$app"
