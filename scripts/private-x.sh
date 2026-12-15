# Sourced by every script that starts an X server (Xvfb). One rule: the X server
# gets its OWN /tmp and picks its own display, and it can never be :0.
#
# Why its own /tmp: an X server keeps its sockets in /tmp/.X11-unix and its locks
# in /tmp. Over the SHARED /tmp, an Xvfb that cannot see the host's abstract
# sockets (one in a private network namespace) takes :0 and, on exit, unlinks the
# host session's /tmp/.X11-unix/X0. A fixed display number (:93) can collide the
# same way. So:
#
#   private_x_enter [--net] "$SELF" "$@"   first thing in the script: re-runs it in
#       a user + mount namespace with a tmpfs on /tmp (and, with --net, a private
#       network namespace with loopback up). A no-op once inside. Refuses when an
#       argument is a path under /tmp, which the new /tmp would hide.
#   private_x_start <WxHxD> [logfile]      starts Xvfb with -displayfd; sets DISP
#       and XVFB_PID. Refuses unless /tmp is this run's private tmpfs, and refuses
#       :0 (made unusable inside the private /tmp before Xvfb looks).
#
# Everything the script started stays its own to tear down (its trap), and the
# private /tmp vanishes with the namespace.

private_x_enter() {
  local net=
  if [ "${1:-}" = --net ]; then net=1; shift; fi
  local self=$1
  shift
  if [ "${HYPODJ_PRIVATE_X_TMP:-}" = 1 ]; then
    return 0
  fi
  local a
  for a in "$self" "$@"; do
    if [ -e "$a" ]; then
      case "$(realpath -m "$a")/" in /tmp/*) echo "private-x: $a is under /tmp, which this run replaces with its own" >&2; exit 2 ;; esac
    fi
  done
  # Mount as the namespace's root, then drop into a nested user namespace mapped
  # back to this user, so the script and what it starts run as an ordinary user
  # (xterm, for one, refuses to run as a root that cannot chown its pty).
  exec unshare -rm ${net:+-n} env HYPODJ_PRIVATE_X_TMP=1 HYPODJ_PRIVATE_X_NET="${net:-0}" \
    HYPODJ_PRIVATE_X_UID="$(id -u)" HYPODJ_PRIVATE_X_GID="$(id -g)" bash -c '
    set -e
    if [ "$HYPODJ_PRIVATE_X_NET" = 1 ]; then ip link set lo up; fi
    mount -t tmpfs -o mode=1777 hypodj-private-x /tmp
    touch /tmp/.hypodj-private-x
    # nix-shell points TMPDIR (and friends) into the old /tmp: recreate them here.
    for d in "${TMPDIR:-}" "${TMP:-}" "${TEMP:-}" "${TEMPDIR:-}"; do [ -z "$d" ] || mkdir -p "$d"; done
    exec unshare -U --map-user="$HYPODJ_PRIVATE_X_UID" --map-group="$HYPODJ_PRIVATE_X_GID" "$0" "$@"' "$self" "$@"
}

private_x_start() {
  local geometry=${1:?geometry}
  local log=${2:-/dev/null}
  if [ "${HYPODJ_PRIVATE_X_TMP:-}" != 1 ] || [ ! -e /tmp/.hypodj-private-x ] \
    || [ "$(findmnt -n -o SOURCE /tmp)" != hypodj-private-x ]; then
    echo "private-x: refusing to start Xvfb: /tmp is not this run's private tmpfs" >&2
    exit 1
  fi
  # :0 is never ours: a directory where its socket would go makes the server
  # skip it (it cannot bind there), so -displayfd moves on to :1 or higher.
  mkdir -p /tmp/.X11-unix
  chmod 1777 /tmp/.X11-unix
  mkdir -p /tmp/.X11-unix/X0
  local f
  f=$(mktemp /tmp/private-x-display.XXXXXX)
  Xvfb -displayfd 9 -screen 0 "$geometry" -nolisten tcp -noreset 9>"$f" >"$log" 2>&1 &
  XVFB_PID=$!
  local _
  for _ in $(seq 1 150); do [ -s "$f" ] && break; sleep 0.1; done
  DISP=":$(tr -dc 0-9 <"$f")"
  case "$DISP" in
    : | :0)
      echo "private-x: refusing display '$DISP'" >&2
      kill "$XVFB_PID" 2>/dev/null || true
      exit 1
      ;;
  esac
  export DISP XVFB_PID
}
