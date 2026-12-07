#!/bin/sh
# Install the HypoDJ daemon as a launchd user agent, from an unpacked tarball.
#   ./install-launchd.sh            install and start
#   ./install-launchd.sh --remove   stop and remove
set -eu
here=$(cd "$(dirname "$0")" && pwd)
prefix=$(cd "$here/.." && pwd)
label=tech.familiartools.HypoDJ
plist="$HOME/Library/LaunchAgents/$label.plist"
domain="gui/$(id -u)"

if [ "${1:-}" = "--remove" ]; then
  launchctl bootout "$domain/$label" 2>/dev/null || true
  rm -f "$plist"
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
plutil -lint "$plist" >/dev/null
if launchctl print "$domain/$label" >/dev/null 2>&1; then
  launchctl bootout "$domain/$label" 2>/dev/null || true
  # bootout returns before the agent is gone; bootstrap too early fails.
  i=0
  while launchctl print "$domain/$label" >/dev/null 2>&1 && [ $i -lt 50 ]; do
    sleep 0.2; i=$((i + 1))
  done
fi
# An early test build used the lowercase label; drop its agent if present.
launchctl bootout "$domain/tech.familiartools.hypodj" 2>/dev/null || true
launchctl bootstrap "$domain" "$plist"
echo "Started $label. Logs: ~/Library/Logs/hypodj.log"
