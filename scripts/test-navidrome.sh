#!/usr/bin/env nix-shell
#! nix-shell -i bash -p bash navidrome ffmpeg-headless curl coreutils gnugrep gawk findutils util-linux
# A throwaway, local-only test Navidrome with a small Creative Commons library,
# for screenshots, usability journeys and CI. It never talks to a real music
# server and nothing it serves can scrobble anywhere but itself.
#
#   scripts/test-navidrome.sh start [--library auto|cc|synthetic]
#       Starts in the background and prints the env file path on stdout.
#   scripts/test-navidrome.sh stop   [envfile]
#   scripts/test-navidrome.sh status [envfile]
#   scripts/test-navidrome.sh api <endpoint> [query]   (e.g. api getAlbumList2 type=newest)
#   scripts/test-navidrome.sh run [--library ...] -- <command...>
#       Starts, runs the command with the env exported, always tears down, and
#       exits with the command's status.
#
# Exit codes: 0 success; 1 a refusal or failure (port busy, download or digest
# failure under --library cc, scan timeout, nothing running); 2 usage; under
# `run`, the command's own status (130 on SIGINT, 143 on SIGTERM).
#
# Guarantees: binds 127.0.0.1 only; every byte of state (database, cache, music
# folder, password) lives in one mktemp dir that `stop` deletes; every Navidrome
# integration that phones out is switched off; the admin password is generated
# at run time, written to a 0600 file and never printed.
#
# Environment: TEST_NAVIDROME_PORT (default: a free port), TEST_NAVIDROME_LIBRARY
# (auto|cc|synthetic, default auto: cc, falling back to synthetic when the
# download fails), TEST_NAVIDROME_ENV (the env file stop/status/api act on),
# HYPODJ_TEST_LIBRARY_CACHE (default ~/.cache/hypodj-test-library),
# TEST_NAVIDROME_ASSETS (the manifest + ATTRIBUTION dir; set by the flake app),
# TEST_NAVIDROME_TMPDIR (where the state dir is made, default /tmp: nix-shell's
# own TMPDIR is deleted when the shell exits, which would take a started server
# with it).
set -euo pipefail
# bash 3.2 (macOS /bin/bash) lacks it; every substitution that matters checks itself.
shopt -s inherit_errexit 2>/dev/null || true
# A caller's LD_LIBRARY_PATH (a devshell's alsa-lib, say) breaks nix-built
# ffmpeg and navidrome with glibc symbol errors; nothing here needs one.
unset LD_LIBRARY_PATH

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ASSETS=${TEST_NAVIDROME_ASSETS:-$HERE/test-library}
CACHE=${HYPODJ_TEST_LIBRARY_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/hypodj-test-library}
BASE=${TEST_NAVIDROME_TMPDIR:-/tmp}
# No trailing slash (a macOS-style TMPDIR has one): mktemp would make
# BASE//hypodj-test-navidrome.X, which `stop`'s guard refuses to remove.
while [ "$BASE" != / ] && [ "${BASE%/}" != "$BASE" ]; do BASE=${BASE%/}; done
POINTER=${XDG_RUNTIME_DIR:-$BASE}/hypodj-test-navidrome.current
ADMIN="admin"

say() { printf 'test-navidrome: %s\n' "$*" >&2; }
die() { say "$*"; exit 1; }
# A malformed command line: exit 2, distinct from a refusal.
usage() { say "$*"; exit 2; }

# is_navidrome <pid>: the pid is alive AND still a Navidrome (a stale env file's
# pid may since have been reused by an unrelated process).
is_navidrome() {
  local pid=$1 comm
  case $pid in '' | *[!0-9]* | 0 | 1) return 1 ;; esac
  kill -0 "$pid" 2>/dev/null || return 1
  if [ -r "/proc/$pid/comm" ]; then comm=$(cat "/proc/$pid/comm"); else comm=$(ps -p "$pid" -o comm= 2>/dev/null || true); fi
  case $comm in *navidrome*) return 0 ;; *) return 1 ;; esac
}

# signal_server <signal> <pid>: its process group when it leads one (setsid),
# else the pid alone. A no-op without a real pid: `kill -- -0` would signal the
# CALLER's process group.
signal_server() {
  local sig=$1 pid=${2:-}
  case $pid in '' | *[!0-9]* | 0 | 1) return 0 ;; esac
  kill "-$sig" -- "-$pid" 2>/dev/null || kill "-$sig" "$pid" 2>/dev/null || true
}

# GNU coreutils' digests where they exist, else the macOS tools (a CI runner
# runs this with plain bash, outside nix-shell).
sha256_of() {
  if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1
}
md5_stdin() {
  if command -v md5sum >/dev/null; then md5sum | cut -d' ' -f1; else md5 -q; fi
}

# --- library -----------------------------------------------------------------

# A path component from a tag: no slashes, no leading dot.
safe() { local s=${1//\//-}; printf '%s' "${s#.}"; }

# fetch <url> <sha256> <ext>: the cached, verified file path on stdout.
fetch() {
  local url=$1 sha=$2 ext=$3 dst part
  dst=$CACHE/$sha.$ext
  if [ -f "$dst" ] && [ "$(sha256_of "$dst")" = "$sha" ]; then
    printf '%s' "$dst"
    return 0
  fi
  mkdir -p "$CACHE"
  # Named after this run's pid, so an interrupted start removes its own partial
  # download (see on_start_exit) and never another run's.
  part=$(mktemp "$CACHE/.part.$$.XXXXXX")
  if ! curl -sfL --retry 2 --connect-timeout 15 --max-time 600 -o "$part" "$url"; then
    rm -f "$part"
    say "download failed: $url"
    return 1
  fi
  if [ "$(sha256_of "$part")" != "$sha" ]; then
    rm -f "$part"
    say "sha256 mismatch: $url"
    return 1
  fi
  mv "$part" "$dst"
  printf '%s' "$dst"
}

# build_cc <musicdir>: the pinned Creative Commons library, retagged from the
# manifest (audio streams copied untouched) with each release's cover art.
build_cc() {
  local lib=$1 kind sha url artist album year track title genre licence ext src adir n=0
  [ -f "$ASSETS/manifest.tsv" ] || { say "no manifest at $ASSETS/manifest.tsv"; return 1; }
  while IFS=$'\t' read -r kind sha url artist album year track title genre licence; do
    case $kind in '' | '#'*) continue ;; esac
    ext=${url##*.}
    ext=$(printf '%s' "$ext" | tr '[:upper:]' '[:lower:]')
    src=$(fetch "$url" "$sha" "$ext") || return 1
    adir=$lib/$(safe "$artist")/$(safe "$album")
    mkdir -p "$adir"
    if [ "$kind" = cover ]; then
      cp "$src" "$adir/cover.$ext" || return 1
      continue
    fi
    ffmpeg -nostdin -v error -y -i "$src" -map 0:a -c copy -map_metadata -1 -id3v2_version 3 \
      -metadata artist="$artist" -metadata album_artist="$artist" -metadata album="$album" \
      -metadata date="$year" -metadata track="$track" -metadata title="$title" \
      -metadata genre="$genre" -metadata comment="$licence, $url" \
      "$adir/$(printf '%02d' "$track") $(safe "$title").$ext" || return 1
    n=$((n + 1))
  done <"$ASSETS/manifest.tsv"
  cp "$ASSETS/ATTRIBUTION" "$lib/ATTRIBUTION.txt"
  say "library: cc ($n Creative Commons tracks, see $lib/ATTRIBUTION.txt)"
}

# build_synthetic <musicdir>: generated sine tones and gradient covers, clearly
# named as synthetic. Needs ffmpeg only, no network.
build_synthetic() {
  local lib=$1 a t n=0 artist album adir freq dur
  local artists=("Synthetic Sine Ensemble" "Synthetic Tone Collective" "Synthetic Drone Unit")
  local albums=("Synthetic Test Album One" "Synthetic Test Album Two" "Synthetic Test Album Three")
  local colours=("0x1f6f8b:0xe6b450" "0x6b2d5c:0xf0a868" "0x2d6b3c:0x9ad1d4")
  for a in 0 1 2; do
    artist=${artists[$a]}
    album=${albums[$a]}
    adir=$lib/$artist/$album
    mkdir -p "$adir"
    ffmpeg -nostdin -v error -y -f lavfi \
      -i "gradients=s=600x600:c0=${colours[$a]%%:*}:c1=${colours[$a]##*:}:x0=0:y0=0:x1=600:y1=600:seed=$((a + 1))" \
      -frames:v 1 "$adir/cover.png" || return 1
    for t in 1 2 3 4; do
      freq=$((220 + 55 * (a * 4 + t)))
      dur=$((60 + 20 * t + 15 * a))
      ffmpeg -nostdin -v error -y -f lavfi -i "sine=frequency=$freq:duration=$dur:sample_rate=44100" \
        -af volume=0.2 -c:a flac \
        -metadata artist="$artist" -metadata album_artist="$artist" -metadata album="$album" \
        -metadata date=2026 -metadata track="$t" -metadata title="Synthetic Tone $freq Hz" \
        -metadata genre=Synthetic -metadata comment="Generated by hypodj scripts/test-navidrome.sh" \
        "$adir/0$t Synthetic Tone $freq Hz.flac" || return 1
      n=$((n + 1))
    done
  done
  printf 'Synthetic test library: generated sine tones and gradient images, no recordings.\n' \
    >"$lib/ATTRIBUTION.txt"
  say "library: synthetic ($n generated tones; no recordings)"
}

# --- server ------------------------------------------------------------------

port_free() { ! (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null; }

pick_port() {
  local p i
  for i in $(seq 50); do
    p=$((20000 + (RANDOM * 32768 + RANDOM + i) % 40000))
    if port_free "$p"; then printf '%s' "$p"; return 0; fi
  done
  return 1
}

# env_get <file> <KEY>: a literal value from the env file, never sourced.
env_get() { grep "^$2=" "$1" | head -1 | cut -d= -f2- | tr -d "'"; }

resolve_env() {
  local f=${1:-${TEST_NAVIDROME_ENV:-}}
  if [ -z "$f" ] && [ -f "$POINTER" ]; then f=$(cat "$POINTER"); fi
  [ -n "$f" ] && [ -f "$f" ] || die "no running test Navidrome found (give the env file path)"
  printf '%s' "$f"
}

# state_dir <envfile>: the state dir an env file names, only when it is exactly
# what `start` makes: the env file's own parent, an absolute path with no `.`
# or `..` component, named hypodj-test-navidrome.<suffix>. Anything else (a
# stale or forged env file) is refused, never handed to rm -rf.
state_dir() {
  local envf=$1 dir parent
  dir=$(env_get "$envf" TEST_NAVIDROME_DIR)
  case $envf in /*) ;; *) envf=$PWD/$envf ;; esac
  parent=$(dirname "$envf")
  case $dir/ in *//* | */./* | */../*) die "refusing to remove $dir (not a plain absolute path)" ;; esac
  case $dir in /*) ;; *) die "refusing to remove $dir (not absolute)" ;; esac
  case ${dir##*/} in hypodj-test-navidrome.?*) ;; *) die "refusing to remove $dir (not a test Navidrome dir)" ;; esac
  [ "$dir" = "$parent" ] || die "refusing to remove $dir (the env file $envf is not inside it)"
  printf '%s' "$dir"
}

# api_call <url> <passwordfile> <endpoint> [query]: Subsonic token auth, JSON out.
api_call() {
  local url=$1 pwfile=$2 ep=$3 q=${4:-} salt tok
  salt=$(head -c 12 /dev/urandom | od -An -tx1 | tr -d ' \n')
  tok=$(printf '%s%s' "$(cat "$pwfile")" "$salt" | md5_stdin)
  curl -sf --max-time 30 "$url/rest/$ep.view?u=$ADMIN&t=$tok&s=$salt&v=1.16.1&c=hypodj-test&f=json${q:+&$q}"
}

cmd_start() {
  local library=${TEST_NAVIDROME_LIBRARY:-auto}
  while [ $# -gt 0 ]; do
    case $1 in
      --library)
        [ $# -ge 2 ] || usage "--library needs auto, cc or synthetic"
        library=$2; shift 2 ;;
      --library=*) library=${1#*=}; shift ;;
      *) usage "start: unknown argument $1" ;;
    esac
  done
  case $library in auto | cc | synthetic) ;; *) usage "library must be auto, cc or synthetic" ;; esac
  case $BASE in /*) ;; *) usage "TEST_NAVIDROME_TMPDIR must be an absolute path, not $BASE" ;; esac

  local dir port url pwfile envf pid served i status count expected
  # Its own process group, so stop can signal anything it spawns. macOS has no
  # setsid(1); there stop falls back to signalling the pid alone.
  # (empty arrays expand as ${a[@]+"${a[@]}"}: bash 3.2 calls "${a[@]}" unbound)
  local setsid=()
  if command -v setsid >/dev/null; then setsid=(setsid); fi
  dir=$(mktemp -d "$BASE/hypodj-test-navidrome.XXXXXX")
  chmod 700 "$dir"
  # Until the env file exists, a failure (or an interrupt: the INT and TERM traps
  # make bash run the EXIT trap) must not leave the dir, a server or a partial
  # download behind.
  pid=""
  trap 'signal_server TERM "$pid"; rm -rf "$dir"; rm -f "$CACHE/.part.$$."*' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  mkdir -p "$dir/music" "$dir/data" "$dir/cache" "$dir/home" "$dir/tmp"

  served=$library
  if [ "$library" = synthetic ]; then
    build_synthetic "$dir/music" || die "the synthetic library could not be generated"
  elif build_cc "$dir/music"; then
    served=cc
  elif [ "$library" = auto ]; then
    say "the Creative Commons library is unavailable; serving the synthetic one"
    rm -rf "$dir/music" && mkdir -p "$dir/music"
    build_synthetic "$dir/music" || die "the synthetic library could not be generated"
    served=synthetic
  else
    die "the Creative Commons library could not be built (try --library synthetic)"
  fi
  expected=$(find "$dir/music" -type f \( -name '*.mp3' -o -name '*.flac' \) | wc -l)
  [ "$expected" -gt 0 ] || die "the library is empty"

  if [ -n "${TEST_NAVIDROME_PORT:-}" ]; then
    port=$TEST_NAVIDROME_PORT
    port_free "$port" || die "port $port is in use"
  else
    port=$(pick_port) || die "no free port found"
  fi
  url=http://127.0.0.1:$port

  pwfile=$dir/password
  (umask 077 && head -c 24 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' >"$pwfile")

  # A clean environment: nothing of the caller's (tokens, proxies, API keys)
  # reaches Navidrome. EnableExternalServices=false is the master switch; the
  # individual integrations are also switched off explicitly.
  env -i PATH="$PATH" HOME="$dir/home" TMPDIR="$dir/tmp" LANG=C.UTF-8 \
    ND_ADDRESS=127.0.0.1 ND_PORT="$port" \
    ND_MUSICFOLDER="$dir/music" ND_DATAFOLDER="$dir/data" ND_CACHEFOLDER="$dir/cache" \
    ND_ENABLEEXTERNALSERVICES=false ND_ENABLEINSIGHTSCOLLECTOR=false \
    ND_LASTFM_ENABLED=false ND_LISTENBRAINZ_ENABLED=false ND_DEEZER_ENABLED=false \
    ND_ENABLEGRAVATAR=false ND_ENABLEM3UEXTERNALALBUMART=false ND_ENABLESHARING=false \
    ND_PLUGINS_ENABLED=false ND_JUKEBOX_ENABLED=false ND_PROMETHEUS_ENABLED=false \
    ND_JELLYFIN_ENABLED=false ND_JELLYFIN_AUTODISCOVERY=false \
    ND_ARTISTARTPRIORITY="artist.*, album/artist.*" \
    ND_COVERARTPRIORITY="cover.*, folder.*, front.*, embedded" \
    ND_SCANNER_SCANONSTARTUP=true ND_SCANNER_SCHEDULE=0 ND_LOGLEVEL=info \
    ${setsid[@]+"${setsid[@]}"} navidrome </dev/null >"$dir/navidrome.log" 2>&1 &
  pid=$!

  local answered=0
  for i in $(seq 120); do
    kill -0 "$pid" 2>/dev/null || die "navidrome exited; see its log above: $(tail -5 "$dir/navidrome.log")"
    if curl -s -o /dev/null --max-time 2 "$url/rest/ping.view"; then answered=1; break; fi
    sleep 0.5
  done
  [ "$answered" = 1 ] || die "navidrome did not answer on $url"

  # The first user becomes the admin. The body goes through a 0600 file so the
  # password is on no command line.
  (umask 077 && printf '{"username":"%s","password":"%s"}' "$ADMIN" "$(cat "$pwfile")" >"$dir/admin.json")
  curl -sf --max-time 10 -o /dev/null -H 'Content-Type: application/json' \
    --data-binary @"$dir/admin.json" "$url/auth/createAdmin" || die "admin creation failed"
  rm -f "$dir/admin.json"

  # Wait for the startup scan to see every track; kick one scan if it went idle short.
  local kicked=0
  for i in $(seq 240); do
    status=$(api_call "$url" "$pwfile" getScanStatus || true)
    count=$(printf '%s' "$status" | grep -o '"count":[0-9]*' | cut -d: -f2 || true)
    if printf '%s' "$status" | grep -q '"scanning":false'; then
      [ "${count:-0}" -ge "$expected" ] && break
      if [ "$kicked" = 0 ]; then api_call "$url" "$pwfile" startScan >/dev/null || true; kicked=1; fi
    fi
    sleep 0.5
  done
  [ "${count:-0}" -ge "$expected" ] || die "scan saw ${count:-0} of $expected tracks"

  # The [server] block a hypodj config needs, 0600; append [mpd]/[mpris]/[store].
  (umask 077 && printf '[server]\nurl = "%s"\nusername = "%s"\npassword = "%s"\nclient_name = "hypodj-test"\n' \
    "$url" "$ADMIN" "$(cat "$pwfile")" >"$dir/hypodj-server.toml")

  envf=$dir/env
  {
    printf "TEST_NAVIDROME_URL='%s'\n" "$url"
    printf "TEST_NAVIDROME_USER='%s'\n" "$ADMIN"
    printf "TEST_NAVIDROME_PASSWORD_FILE='%s'\n" "$pwfile"
    printf "TEST_NAVIDROME_HYPODJ_SERVER='%s'\n" "$dir/hypodj-server.toml"
    printf "TEST_NAVIDROME_LIBRARY='%s'\n" "$served"
    printf "TEST_NAVIDROME_TRACKS='%s'\n" "$count"
    printf "TEST_NAVIDROME_DIR='%s'\n" "$dir"
    printf "TEST_NAVIDROME_PID='%s'\n" "$pid"
    printf "TEST_NAVIDROME_ENV='%s'\n" "$envf"
  } >"$envf"
  # Under `run` the pointer stays as it was: that server is torn down when the
  # command ends, and overwriting the pointer would orphan an earlier `start`.
  [ -n "${TEST_NAVIDROME_NO_POINTER:-}" ] || printf '%s\n' "$envf" >"$POINTER"
  trap - EXIT INT TERM
  say "up on $url (pid $pid, $count tracks, library $served)"
  printf '%s\n' "$envf"
}

cmd_stop() {
  local envf dir pid i
  # Explicit `|| exit 1`: under run's EXIT trap this runs in `( ) || ...`,
  # where set -e is off and a refusal would otherwise fall through to rm -rf.
  envf=$(resolve_env "${1:-}") || exit 1
  dir=$(state_dir "$envf") || exit 1
  pid=$(env_get "$envf" TEST_NAVIDROME_PID) || pid=""
  if is_navidrome "$pid"; then
    signal_server TERM "$pid"
    for i in $(seq 50); do kill -0 "$pid" 2>/dev/null || break; sleep 0.2; done
    if is_navidrome "$pid"; then signal_server KILL "$pid"; fi
  elif [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
    say "pid $pid is no longer Navidrome; not signalling it"
  fi
  rm -rf "$dir"
  if [ -f "$POINTER" ] && [ "$(cat "$POINTER")" = "$envf" ]; then rm -f "$POINTER"; fi
  say "stopped and removed $dir"
}

cmd_status() {
  local envf url pid
  envf=$(resolve_env "${1:-}")
  url=$(env_get "$envf" TEST_NAVIDROME_URL)
  pid=$(env_get "$envf" TEST_NAVIDROME_PID)
  is_navidrome "$pid" || die "not running (pid $pid is gone or not Navidrome); env $envf"
  api_call "$url" "$(env_get "$envf" TEST_NAVIDROME_PASSWORD_FILE)" ping | grep -q '"status":"ok"' \
    || die "pid $pid is up but $url does not answer ping"
  say "running: $url pid $pid library $(env_get "$envf" TEST_NAVIDROME_LIBRARY) env $envf"
}

cmd_api() {
  local envf
  [ $# -ge 1 ] && [ -n "$1" ] || usage "api needs an endpoint, e.g. ping"
  [ $# -le 2 ] || usage "api takes an endpoint and at most one query"
  envf=$(resolve_env "")
  # curl's own codes (7, 22, ...) are not this script's; a failed call is a 1.
  api_call "$(env_get "$envf" TEST_NAVIDROME_URL)" "$(env_get "$envf" TEST_NAVIDROME_PASSWORD_FILE)" \
    "$1" "${2:-}" || die "api $1 failed (server down, or no such endpoint)"
  echo 2>/dev/null || true
}

cmd_run() {
  local args=()
  while [ $# -gt 0 ] && [ "$1" != -- ]; do args+=("$1"); shift; done
  [ "${1:-}" = -- ] && shift
  [ $# -gt 0 ] || usage "run needs -- <command>"
  local envf rc=0
  envf=$(TEST_NAVIDROME_NO_POINTER=1 cmd_start ${args[@]+"${args[@]}"})
  # The stop runs in a subshell: if it refuses (the command already stopped the
  # server, say), its exit must not replace the command's status, but the
  # failure is said, never swallowed: a refused stop can leave a server running.
  # shellcheck disable=SC2064
  trap "(TEST_NAVIDROME_ENV='' cmd_stop '$envf') || say 'warning: the teardown of $envf did not complete (see above); check for a leftover server'" EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  set -a
  # The env file is our own output (quoted literals), not a secret.
  # shellcheck disable=SC1090
  . "$envf"
  set +a
  "$@" || rc=$?
  exit "$rc"
}

case ${1:-} in
  start) shift; cmd_start "$@" ;;
  stop) shift; cmd_stop "$@" ;;
  status) shift; cmd_status "$@" ;;
  api) shift; cmd_api "$@" ;;
  run) shift; cmd_run "$@" ;;
  *)
    cat >&2 <<'USAGE'
usage: test-navidrome.sh start [--library auto|cc|synthetic]
       test-navidrome.sh stop [envfile]
       test-navidrome.sh status [envfile]
       test-navidrome.sh api <endpoint> [query]
       test-navidrome.sh run [--library auto|cc|synthetic] -- <command...>
USAGE
    exit 2
    ;;
esac
