# Installing HypoDJ from a tarball

The tarball holds the daemon `hypodj` and its clients: `dj` (listening shell),
`djc` (the command line for scripts and AI agents), `dj-gui` (terminal UI) and
`dj-mcp` (MCP server). You need an OpenSubsonic music server (Navidrome, Gonic,
Airsonic and similar).

## macOS (Apple silicon or Intel)

The macOS tarball carries its own copy of libmpv, so playback needs nothing
else. Tape recording and now-playing recognition also need ffmpeg
(`brew install ffmpeg`). It needs macOS 15 or newer.

```sh
tar -xzf hypodj-<version>-aarch64-apple-darwin.tar.gz   # or x86_64-apple-darwin
cd hypodj-<version>-aarch64-apple-darwin
# Only for builds that are not notarised (the release notes say which):
# macOS quarantines them, so clear the flag once.
xattr -dr com.apple.quarantine .
./bin/hypodj-install-launchd     # first run writes ~/.config/hypodj/config.toml
$EDITOR ~/.config/hypodj/config.toml
./bin/hypodj-install-launchd     # second run starts the daemon at login
./bin/dj
```

Keep the unpacked directory where it is (for example move it to
`~/Applications/hypodj` before installing the agent): the launchd agent points
at it. `./bin/hypodj-install-launchd --remove` stops and removes the agent.

## Linux (x86_64)

Built on Ubuntu 24.04, so it needs glibc 2.39 or newer (Ubuntu 24.04, Debian
13, Fedora 40, Arch and later) and `libmpv.so.2` from your distribution
(`mpv` on Arch, `libmpv2` on Debian and Ubuntu, `mpv-libs` on Fedora).

```sh
tar -xzf hypodj-<version>-x86_64-unknown-linux-gnu.tar.gz
cd hypodj-<version>-x86_64-unknown-linux-gnu
mkdir -p ~/.local ~/.config/hypodj
cp -r bin share ~/.local/
cp share/doc/hypodj/config.toml.example ~/.config/hypodj/config.toml
chmod 600 ~/.config/hypodj/config.toml
$EDITOR ~/.config/hypodj/config.toml
systemctl --user daemon-reload
systemctl --user enable --now hypodj
dj
```

On Arch and Omarchy prefer the AUR package, which does the same through pacman.
