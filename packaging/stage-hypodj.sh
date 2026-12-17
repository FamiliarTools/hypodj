#!/usr/bin/env bash
# Stage the HypoDJ CLI and daemon into <out>/hypodj-<version>-<target>/.
#
#   packaging/stage-hypodj.sh <target-triple> <cargo-release-dir> <out>
#
# Prints the stage directory. Layout (same on every platform):
#   bin/       hypodj djc dj dj-gui dj-mcp
#   lib/       bundled dylibs (macOS only, added by macos-bundle-dylibs.sh)
#   share/     completions, unit/agent files, icon, example config
#   LICENSE.md README.md
#   THIRD-PARTY-CRATES.txt   the Rust crates compiled into bin/, their licences
#              and licence texts (third-party-licences.py, from Cargo.lock)
#   THIRD-PARTY-NOTICES.txt  bundled dylibs and their licences (macOS only,
#              added by macos-third-party-notices.py)
set -euo pipefail
target=${1:?target}; rel=${2:?cargo release dir}; out=${3:?out dir}
root=$(cd "$(dirname "$0")/.." && pwd)
version=$("$root/packaging/scripts/workspace-version.sh" "$root/Cargo.toml")
stage="$out/hypodj-$version-$target"
rm -rf "$stage"
mkdir -p "$stage/bin" "$stage/share/doc/hypodj" \
  "$stage/share/fish/vendor_completions.d"

for b in hypodj djc dj dj-gui dj-mcp; do
  install -m755 "$rel/$b" "$stage/bin/$b"
done
"$rel/djc" --completions fish > "$stage/share/fish/vendor_completions.d/djc.fish"
"$rel/dj" --completions fish > "$stage/share/fish/vendor_completions.d/dj.fish"

install -m644 "$root/LICENSE.md" "$root/README.md" "$stage/"
python3 "$root/packaging/scripts/third-party-licences.py" generate \
  --manifest-path "$root/Cargo.toml" --target "$target" \
  --exceptions "$root/packaging/licence-exceptions.txt" \
  --bin hypodj --bin djc --bin dj --bin dj-gui --bin dj-mcp \
  "$stage/THIRD-PARTY-CRATES.txt" >&2
install -m644 "$root/packaging/config.toml.example" "$stage/share/doc/hypodj/"
install -m644 "$root/packaging/INSTALL.md" "$stage/share/doc/hypodj/"
mkdir -p "$stage/share/icons/hicolor/scalable/apps"
install -m644 "$root/crates/hypodj-search/data/icons/hicolor/scalable/apps/hypodj.svg" \
  "$stage/share/icons/hicolor/scalable/apps/"

case "$target" in
  *-apple-darwin)
    mkdir -p "$stage/share/hypodj"
    install -m644 "$root/packaging/macos/tech.familiartools.HypoDJ.plist.in" "$stage/share/hypodj/"
    install -m755 "$root/packaging/macos/install-launchd.sh" "$stage/bin/hypodj-install-launchd"
    ;;
  *-linux-*)
    mkdir -p "$stage/share/systemd/user"
    # The tarball installs under ~/.local (INSTALL.md), not /usr.
    sed 's|^ExecStart=/usr/bin/|ExecStart=%h/.local/bin/|' "$root/packaging/linux/hypodj.service" \
      > "$stage/share/systemd/user/hypodj.service"
    ;;
esac
echo "$stage"
