#!/usr/bin/env bash
# Fetch the pinned upstream Navidrome release binary for this runner, for the
# artefact journeys (scripts/artefact-journeys under scripts/test-navidrome.sh).
# CI only: on NixOS the test Navidrome comes from nixpkgs via nix-shell.
#
#   packaging/scripts/fetch-navidrome.sh <dest-dir>
#
# Prints the directory holding the `navidrome` binary. The sha256s are the ones
# navidrome/navidrome publishes in navidrome_checksums.txt for this version.
set -euo pipefail
dest=${1:?usage: fetch-navidrome.sh <dest-dir>}
version=0.65.0
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) plat=linux_amd64 sha=27a0509daa301c42a8e2b72acbec5152ac549b53f34f882eb48354c68ee7a3e8 ;;
  Darwin-arm64) plat=darwin_arm64 sha=f3a4adaa00c983876dff05eca9565a2cf603d067a80d8d5f01fe96af269c8243 ;;
  Darwin-x86_64) plat=darwin_amd64 sha=935bd14c4ff3ab55d52c84112d343f9d81bb8b7e8cf8348b68959d0b834f1edc ;;
  *) echo "fetch-navidrome: no pinned build for $(uname -s)-$(uname -m)" >&2; exit 1 ;;
esac
name=navidrome_${version}_${plat}.tar.gz
mkdir -p "$dest"
curl -fsSL --retry 3 -o "$dest/$name" "https://github.com/navidrome/navidrome/releases/download/v$version/$name"
if command -v sha256sum >/dev/null; then
  echo "$sha  $dest/$name" | sha256sum -c - >&2
else
  echo "$sha  $dest/$name" | shasum -a 256 -c - >&2
fi
tar -xzf "$dest/$name" -C "$dest" navidrome
rm -f "$dest/$name"
"$dest/navidrome" --version >&2
cd "$dest" && pwd
