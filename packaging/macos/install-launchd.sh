#!/bin/sh
# Install the HypoDJ daemon as a launchd user agent, from an unpacked tarball.
#   ./install-launchd.sh            install and start
#   ./install-launchd.sh --remove   stop and remove
set -eu
here=$(cd "$(dirname "$0")" && pwd)
prefix=$(cd "$here/.." && pwd)
label=tech.familiartools.hypodj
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

mkdir -p "$HOME/Library/LaunchAgents" "$HOME/Library/Logs"
sed -e "s|@PREFIX@|$prefix|g" -e "s|@HOME@|$HOME|g" \
  "$prefix/share/hypodj/$label.plist.in" > "$plist"
launchctl bootout "$domain/$label" 2>/dev/null || true
launchctl bootstrap "$domain" "$plist"
echo "Started $label. Logs: ~/Library/Logs/hypodj.log"
