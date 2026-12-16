#!/bin/sh
# Install the HypoDJ daemon as a launchd user agent, from an unpacked tarball.
#   ./install-launchd.sh            install and start
#   ./install-launchd.sh --remove   stop and remove
set -eu
here=$(cd "$(dirname "$0")" && pwd)
prefix=$(cd "$here/.." && pwd)
label=tech.familiartools.HypoDJ
plist="$HOME/Library/LaunchAgents/$label.plist"
# Early packaging builds, and early test builds of `djc service` (PR 27, merged),
# used this lowercase label. Both channels should be the same
# agent; drop the old one so it cannot fight over port 6600 at the next login.
old_label=tech.familiartools.hypodj
old_plist="$HOME/Library/LaunchAgents/$old_label.plist"
domain="gui/$(id -u)"

drop_agent() {
  launchctl bootout "$domain/$1" 2>/dev/null || true
}

# bootout returns before the process is gone; bootstrap too early fails, and
# the new daemon can miss port 6600 if the old one is still bound.
wait_gone() {
  i=0
  while { launchctl print "$domain/$label" >/dev/null 2>&1 \
       || launchctl print "$domain/$old_label" >/dev/null 2>&1; } \
       && [ "$i" -lt 50 ]; do
    sleep 0.2
    i=$((i + 1))
  done
}

# On a case-insensitive volume the two paths are the same file; do not delete
# the plist we just wrote (or the one --remove is about to name).
remove_stale_plist() {
  if [ -e "$old_plist" ] && ! [ "$old_plist" -ef "$plist" ]; then
    rm -f "$old_plist"
  fi
}

if [ "${1:-}" = "--remove" ]; then
  drop_agent "$label"
  drop_agent "$old_label"
  wait_gone
  rm -f "$plist"
  remove_stale_plist
  echo "Removed $label."
  exit 0
fi

if [ ! -f "$HOME/.config/hypodj/config.toml" ]; then
  mkdir -p "$HOME/.config/hypodj"
  cp "$prefix/share/doc/hypodj/config.toml.example" "$HOME/.config/hypodj/config.toml"
  chmod 600 "$HOME/.config/hypodj/config.toml"
  echo "Wrote $HOME/.config/hypodj/config.toml. Fill in your server, then run this again."
  exit 0
fi

mkdir -p "$HOME/Library/LaunchAgents" "$HOME/Library/Logs" \
  "$HOME/Library/Application Support/hypodj"
# Escape what sed and XML would read specially in the two paths.
esc() { printf '%s' "$1" | sed -e 's/&/\&amp;/g; s/</\&lt;/g; s/>/\&gt;/g' -e 's/[&|\\]/\\&/g'; }
sed -e "s|@PREFIX@|$(esc "$prefix")|g" -e "s|@HOME@|$(esc "$HOME")|g" \
  "$prefix/share/hypodj/$label.plist.in" > "$plist"
# Well-formed XML or stop (xmllint ships with macOS; libxml2, MIT).
xmllint --noout "$plist"
drop_agent "$label"
drop_agent "$old_label"
wait_gone
remove_stale_plist
launchctl bootstrap "$domain" "$plist"
echo "Started $label. Logs: ~/Library/Logs/hypodj.log"
