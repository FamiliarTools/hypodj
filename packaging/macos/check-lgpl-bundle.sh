#!/usr/bin/env bash
# The licence and feature gate for a staged macOS tree's bundled libmpv and
# FFmpeg: compiles lgpl-gate.c against the libraries in <stage-dir>/lib (the
# ones that ship) and runs it from a directory beside them, so the
# @executable_path/../lib load paths resolve to exactly those files.
#
#   check-lgpl-bundle.sh <stage-dir> <include-dir>
#
# <include-dir> holds the FFmpeg and mpv headers (the build prefix's
# include/). FORBID_LIB_PREFIX=<dir>/ (optional): fail if the gate loads any
# library from there (DYLD_PRINT_LIBRARIES), as test-hypodj-headless.sh does.
#
# For the gate's https check it makes a throwaway test CA and a certificate
# for 127.0.0.1 signed by it (openssl), and serves the gate's work directory
# over TLS on loopback (tls-serve.py, python3); nothing leaves the machine.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
stage=$(cd "${1:?usage: check-lgpl-bundle.sh <stage-dir> <include-dir>}" && pwd)
inc=${2:?usage: check-lgpl-bundle.sh <stage-dir> <include-dir>}
work=$(mktemp -d)
server=""
trap '[ -n "$server" ] && kill "$server" 2>/dev/null; rm -rf "$work"' EXIT
mkdir "$work/bin" "$work/run" "$work/tls"
ln -s "$stage/lib" "$work/lib"

libs=()
for l in mpv avcodec avformat avfilter avutil swresample swscale; do
  f=$(ls "$stage/lib/lib$l".*dylib 2>/dev/null | head -n 1 || true)
  [ -n "$f" ] || { echo "lib$l is not bundled in $stage/lib" >&2; exit 1; }
  libs+=("$f")
done
cc -O1 -Wall -o "$work/bin/lgpl-gate" "$here/lgpl-gate.c" -I"$inc" "${libs[@]}"
echo "lgpl-gate links:"
if command -v otool > /dev/null; then otool -L "$work/bin/lgpl-gate" | tail -n +2; else ldd "$work/bin/lgpl-gate"; fi

# The test CA and the server certificate: 2048-bit RSA, SHA-256, a
# subjectAltName and serverAuth, as Apple's trust policy requires.
t="$work/tls"
cat > "$t/ca.ext" <<'EXT'
basicConstraints = critical, CA:TRUE
keyUsage = critical, keyCertSign, cRLSign
subjectKeyIdentifier = hash
EXT
cat > "$t/server.ext" <<'EXT'
basicConstraints = critical, CA:FALSE
keyUsage = critical, digitalSignature, keyEncipherment
extendedKeyUsage = serverAuth
subjectAltName = IP:127.0.0.1
authorityKeyIdentifier = keyid
EXT
tls_fail() { echo "making the test certificates failed:" >&2; cat "$t/openssl.log" >&2; exit 1; }
{
  openssl req -new -newkey rsa:2048 -nodes -sha256 -subj "/CN=lgpl-gate test CA" \
    -keyout "$t/ca.key" -out "$t/ca.csr" &&
  openssl x509 -req -sha256 -days 7 -in "$t/ca.csr" -signkey "$t/ca.key" \
    -extfile "$t/ca.ext" -out "$t/ca.pem" &&
  openssl req -new -newkey rsa:2048 -nodes -sha256 -subj "/CN=127.0.0.1" \
    -keyout "$t/server.key" -out "$t/server.csr" &&
  openssl x509 -req -sha256 -days 7 -in "$t/server.csr" -CA "$t/ca.pem" -CAkey "$t/ca.key" \
    -set_serial "0x$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')" \
    -extfile "$t/server.ext" -out "$t/server.pem"
} > "$t/openssl.log" 2>&1 || tls_fail
python3 -I "$here/tls-serve.py" "$work/run" "$t/server.pem" "$t/server.key" "$t/port" 2> "$work/tls-serve.log" &
server=$!
for _ in $(seq 1 50); do [ -s "$t/port" ] && break; sleep 0.1; done
[ -s "$t/port" ] || { echo "the TLS test server did not start:" >&2; cat "$work/tls-serve.log" >&2; exit 1; }
echo "TLS test server: https://127.0.0.1:$(cat "$t/port")/ (certificate from a throwaway CA)"

[ -n "${FORBID_LIB_PREFIX:-}" ] && export DYLD_PRINT_LIBRARIES=1
rc=0
"$work/bin/lgpl-gate" "$work/run" "https://127.0.0.1:$(cat "$t/port")" "$t/ca.pem" \
  > "$work/gate.log" 2> "$work/dyld.log" || rc=$?
unset DYLD_PRINT_LIBRARIES
cat "$work/gate.log"
echo "TLS test server log:"
cat "$work/tls-serve.log"
if [ -n "${FORBID_LIB_PREFIX:-}" ]; then
  grep -q dyld "$work/dyld.log" || { echo "no dyld output; cannot prove the bundle" >&2; exit 1; }
  if grep -F "$FORBID_LIB_PREFIX" "$work/dyld.log" >&2; then
    echo "the gate loaded libraries from $FORBID_LIB_PREFIX (above)" >&2; exit 1
  fi
  echo "no library loaded from $FORBID_LIB_PREFIX"
else
  cat "$work/dyld.log" >&2
fi
exit "$rc"
