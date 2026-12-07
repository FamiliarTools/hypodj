#!/usr/bin/env bash
# Familiar Tools packaging: Developer ID signing and notarisation, switched on
# only when the credentials exist. Without them it does nothing and the
# artefacts stay ad hoc signed (see packaging/README.md for the Gatekeeper
# step users take). CI-agnostic: credentials come from the environment, so
# GitHub Actions secrets and Gitea Actions secrets both work.
#
#   macos-sign-notarize.sh <path>...
#
# Each <path> is a staged directory (every Mach-O inside is signed, then the
# directory is zipped and notarised; tarballs cannot be stapled), a .app
# (signed deep, notarised, stapled) or a .dmg (signed, notarised, stapled).
# Sign a .app before building the .dmg from it, then pass the .dmg.
#
# Environment (all six, or the script skips):
#   MACOS_CERT_P12_BASE64   Developer ID Application certificate + key, .p12, base64
#   MACOS_CERT_PASSWORD     password of that .p12
#   MACOS_SIGN_IDENTITY     e.g. "Developer ID Application: Name (TEAMID)"
#   NOTARY_KEY_P8_BASE64    App Store Connect API key (.p8), base64
#   NOTARY_KEY_ID           its key id
#   NOTARY_ISSUER_ID        its issuer id
set -euo pipefail
[ $# -gt 0 ] || { echo "usage: macos-sign-notarize.sh <path>..." >&2; exit 2; }

missing=""
for v in MACOS_CERT_P12_BASE64 MACOS_CERT_PASSWORD MACOS_SIGN_IDENTITY \
         NOTARY_KEY_P8_BASE64 NOTARY_KEY_ID NOTARY_ISSUER_ID; do
  [ -n "${!v:-}" ] || missing="$missing $v"
done
if [ -n "$missing" ]; then
  echo "signing skipped (not set:$missing); artefacts stay ad hoc signed"
  exit 0
fi

tmp=$(mktemp -d)
keychain="$tmp/sign.keychain-db"
kc_pass=$(openssl rand -hex 24)
cleanup() {
  security delete-keychain "$keychain" >/dev/null 2>&1 || true
  rm -rf "$tmp"
}
trap cleanup EXIT

# Credentials go to files with private permissions, never to the log.
umask 077
printf '%s' "$MACOS_CERT_P12_BASE64" | base64 --decode > "$tmp/cert.p12"
printf '%s' "$NOTARY_KEY_P8_BASE64" | base64 --decode > "$tmp/notary.p8"

security create-keychain -p "$kc_pass" "$keychain"
security set-keychain-settings -lut 3600 "$keychain"
security unlock-keychain -p "$kc_pass" "$keychain"
security import "$tmp/cert.p12" -k "$keychain" -P "$MACOS_CERT_PASSWORD" -T /usr/bin/codesign >/dev/null
security set-key-partition-list -S apple-tool:,apple: -s -k "$kc_pass" "$keychain" >/dev/null
# Search this keychain first, keeping the existing ones.
existing=$(security list-keychains -d user | tr -d '"' | xargs)
security list-keychains -d user -s "$keychain" $existing

sign() {
  codesign --force --options runtime --timestamp --keychain "$keychain" \
    --sign "$MACOS_SIGN_IDENTITY" "$@"
}
notarise() {
  xcrun notarytool submit "$1" --key "$tmp/notary.p8" --key-id "$NOTARY_KEY_ID" \
    --issuer "$NOTARY_ISSUER_ID" --wait --timeout 30m
}

for p in "$@"; do
  case "$p" in
    *.app)
      sign --deep "$p"
      codesign --verify --deep --strict "$p"
      ditto -c -k --keepParent "$p" "$tmp/app.zip"
      notarise "$tmp/app.zip"
      xcrun stapler staple "$p"
      ;;
    *.dmg)
      sign "$p"
      notarise "$p"
      xcrun stapler staple "$p"
      ;;
    *)
      [ -d "$p" ] || { echo "not a directory, .app or .dmg: $p" >&2; exit 2; }
      # Libraries first, then executables.
      while IFS= read -r f; do
        file -b "$f" | grep -q 'Mach-O.*dynamically linked shared library' && sign "$f"
      done < <(find "$p" -type f)
      while IFS= read -r f; do
        file -b "$f" | grep -q 'Mach-O.*executable' && sign "$f"
      done < <(find "$p" -type f)
      ditto -c -k --keepParent "$p" "$tmp/dir.zip"
      notarise "$tmp/dir.zip"
      ;;
  esac
  echo "signed and notarised: $p"
done
