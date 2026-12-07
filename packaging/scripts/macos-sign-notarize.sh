#!/usr/bin/env bash
# Familiar Tools packaging: Developer ID signing and notarisation, switched on
# only when the credentials exist. Without them it does nothing and the
# artefacts stay ad hoc signed (see packaging/README.md for the Gatekeeper
# step users take). CI-agnostic: credentials come from the environment, so
# GitHub Actions secrets and Gitea Actions secrets both work.
#
#   macos-sign-notarize.sh <path>...
#
# ENTITLEMENTS=<plist> (optional) is applied only to the executables named in
# ENTITLED_BINS (default "hypodj djq": the ones that run a JIT), never to
# libraries or the other clients.
#
# Run it on single-user machines only (hosted runners are): the keychain and
# .p12 passwords are passed to `security` as arguments.
#
# Each <path> is a staged directory (every Mach-O inside is signed, then the
# directory is zipped and notarised; tarballs cannot be stapled), a .app
# (signed inside-out, notarised, stapled) or a .dmg (signed, notarised, stapled).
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
  if [ -z "${!v:-}" ]; then missing="$missing $v"; fi
done
if [ -n "$missing" ]; then
  echo "signing skipped (not set:$missing); artefacts stay ad hoc signed"
  exit 0
fi

tmp=$(mktemp -d)
keychain="$tmp/sign.keychain-db"
kc_pass=$(openssl rand -hex 24)
existing=()
cleanup() {
  # Put the user's keychain search list back as it was.
  if [ ${#existing[@]} -gt 0 ]; then
    security list-keychains -d user -s "${existing[@]}" >/dev/null 2>&1 || true
  fi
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
while IFS= read -r k; do
  k=$(printf '%s' "$k" | sed -e 's/^[[:space:]]*"//' -e 's/"[[:space:]]*$//')
  if [ -n "$k" ]; then existing+=("$k"); fi
done < <(security list-keychains -d user)
security list-keychains -d user -s "$keychain" ${existing[@]+"${existing[@]}"}

entitled=" ${ENTITLED_BINS:-hypodj djq} "

sign() {
  codesign --force --options runtime --timestamp --keychain "$keychain" \
    --sign "$MACOS_SIGN_IDENTITY" "$@"
}
sign_exe() {
  local target=$1 name
  name=$(basename "$target"); name=${name%.app}
  if [ "$name" = HypoDJ ]; then name=djq; fi
  case "$entitled" in
    *" $name "*) if [ -n "${ENTITLEMENTS:-}" ]; then sign --entitlements "$ENTITLEMENTS" "$target"; return; fi ;;
  esac
  sign "$target"
}
# notarytool exits 0 when the wait ends, even for an Invalid submission, so
# the status is read and anything but Accepted fails, with Apple's log.
notarise() {
  local out status id
  out=$(xcrun notarytool submit "$1" --key "$tmp/notary.p8" --key-id "$NOTARY_KEY_ID" \
    --issuer "$NOTARY_ISSUER_ID" --wait --timeout 30m --output-format json)
  status=$(printf '%s' "$out" | plutil -extract status raw -o - - 2>/dev/null || echo unknown)
  id=$(printf '%s' "$out" | plutil -extract id raw -o - - 2>/dev/null || echo "")
  if [ "$status" != "Accepted" ]; then
    echo "notarisation of $1 ended as: $status" >&2
    [ -n "$id" ] && xcrun notarytool log "$id" --key "$tmp/notary.p8" \
      --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER_ID" >&2 || true
    exit 1
  fi
}
# Inside-out: every library, then every executable, then (for an app) the
# bundle itself. No --deep: Apple advises against it for Developer ID.
sign_tree() {
  while IFS= read -r f; do
    if file -b "$f" | grep -Eq 'Mach-O.*(dynamically linked shared library|bundle)'; then sign "$f"; fi
  done < <(find "$1" -type f)
  while IFS= read -r f; do
    if file -b "$f" | grep -q 'Mach-O.*executable'; then sign_exe "$f"; fi
  done < <(find "$1" -type f)
}

for p in "$@"; do
  case "$p" in
    *.app)
      # Frameworks are bundles of their own: sign them as such after their
      # contents, then the app.
      sign_tree "$p"
      while IFS= read -r fw; do sign "$fw"; done < <(find "$p/Contents" -type d -name '*.framework' -prune)
      sign_exe "$p"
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
      sign_tree "$p"
      while IFS= read -r f; do
        if file -b "$f" | grep -q 'Mach-O'; then codesign --verify --strict "$f"; fi
      done < <(find "$p" -type f)
      ditto -c -k --keepParent "$p" "$tmp/dir.zip"
      notarise "$tmp/dir.zip"
      ;;
  esac
  echo "signed and notarised: $p"
done
