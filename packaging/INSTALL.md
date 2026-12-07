# Installing HypoDJ without Nix

HypoDJ is a daemon (`hypodj`) with clients: `dj` (listening shell), `djc` (the
command line for scripts and AI agents), `dj-gui` (terminal UI), `dj-mcp` (MCP
server) and, on macOS, the `HypoDJ.app` desktop app. You need an OpenSubsonic
music server (Navidrome, Gonic, Airsonic and similar).

## Pick one channel

| Platform | Install | Status |
| --- | --- | --- |
| macOS, daemon and CLI | the tarball (below) | built by CI; no release published yet |
| macOS, daemon and CLI | `brew install --HEAD familiartools/tap/hypodj` | not yet published; builds from source, so it needs Xcode Command Line Tools |
| macOS, desktop app | `HypoDJ-<version>-aarch64-apple-darwin.dmg` (below) | built by CI (Apple silicon only); no release published yet |
| Arch and Omarchy | `yay -S hypodj-git` | not yet published |
| Other Linux, x86_64 | the tarball (below) | built by CI; no release published yet |

Pick one way to run the daemon per machine. Two daemons both want port 6600.

## These builds are not notarised yet

They are signed ad hoc, which is what Apple silicon needs to run them at all.
That does not name a developer, and Apple has not checked them. macOS will
refuse a browser-downloaded copy at first launch; the steps below clear that
once. Notarised builds come after an Apple Developer account exists
(`packaging/README.md`). The Homebrew formula builds on your machine, so
Gatekeeper does not apply to it.

## Verify the download

Every download has a `.sha256` file beside it. In the download folder:

```sh
shasum -a 256 -c hypodj-<version>-<target>.tar.gz.sha256   # macOS tarball
shasum -a 256 -c HypoDJ-<version>-aarch64-apple-darwin.dmg.sha256   # macOS app
sha256sum -c hypodj-<version>-<target>.tar.gz.sha256       # Linux tarball
```

It must print `OK`. A checksum next to the file catches a damaged download,
not a hostile server.

## macOS tarball (Apple silicon or Intel)

Needs macOS 15 or newer. libmpv is bundled. Tape recording and now-playing
recognition also need ffmpeg (`brew install ffmpeg`).

```sh
tar -xzf hypodj-<version>-aarch64-apple-darwin.tar.gz   # or x86_64-apple-darwin
mkdir -p ~/Applications && mv hypodj-<version>-aarch64-apple-darwin ~/Applications/hypodj
cd ~/Applications/hypodj
xattr -dr com.apple.quarantine .      # not notarised: clear the quarantine once
./bin/hypodj-install-launchd          # first run writes ~/.config/hypodj/config.toml
$EDITOR ~/.config/hypodj/config.toml  # your server, user, password
./bin/hypodj-install-launchd          # second run starts the daemon at login
./bin/dj
```

The launchd agent (`tech.familiartools.HypoDJ`) points at the directory, so
keep it where it is. Logs: `~/Library/Logs/hypodj.log`.

**Update:** from the folder holding the new download (not from inside the old
directory):

```sh
tar -xzf hypodj-<version>-aarch64-apple-darwin.tar.gz   # or x86_64-apple-darwin
rm -rf ~/Applications/hypodj
mv hypodj-<version>-aarch64-apple-darwin ~/Applications/hypodj   # or x86_64-apple-darwin
cd ~/Applications/hypodj
xattr -dr com.apple.quarantine .
./bin/hypodj-install-launchd     # restarts the agent on the new files
```

**Uninstall:** `~/Applications/hypodj/bin/hypodj-install-launchd --remove`,
then delete the directory. Your config (`~/.config/hypodj`), state
(`~/Library/Application Support/hypodj`) and log (`~/Library/Logs/hypodj.log`)
stay until you delete them.

## macOS, Homebrew (not yet published)

```sh
brew install --HEAD familiartools/tap/hypodj
mkdir -p ~/.config/hypodj
cp "$(brew --prefix hypodj)/share/hypodj/config.toml.example" ~/.config/hypodj/config.toml
chmod 600 ~/.config/hypodj/config.toml && $EDITOR ~/.config/hypodj/config.toml
brew services start hypodj
```

`--HEAD` because the formula has no tagged release to point at yet. Do not also
run the tarball's `hypodj-install-launchd`: that is a second agent for the same
daemon. **Update:** `brew upgrade --fetch-HEAD hypodj`, then
`brew services restart hypodj`. **Uninstall:** `brew services stop hypodj &&
brew uninstall hypodj`. Your config (`~/.config/hypodj`), state
(`$(brew --prefix)/var/hypodj`) and log (`$(brew --prefix)/var/log/hypodj.log`)
stay until you delete them.

## macOS, HypoDJ.app (Apple silicon)

**The app needs the daemon.** It is a client: it plays nothing itself. Install
and start the daemon first (tarball or Homebrew above, and check `dj` works),
then the app.

1. Open the dmg and drag HypoDJ to Applications.
2. Not notarised: run `xattr -dr com.apple.quarantine /Applications/HypoDJ.app`
   once. (From macOS 15 the right-click Open shortcut no longer bypasses this;
   the other route is System Settings, Privacy and Security, Open Anyway.)
3. Open HypoDJ. It connects to the daemon on `127.0.0.1:6600`.

**Update:** quit HypoDJ, drag the new one into Applications and choose Replace,
then repeat step 2. **Uninstall:** quit it and move HypoDJ to the Bin.

## Linux tarball (x86_64)

Built on Ubuntu 24.04: needs glibc 2.39 or newer (Ubuntu 24.04, Debian 13,
Fedora 40, Arch and later) and `libmpv.so.2` (`mpv` on Arch, `libmpv2` on
Debian and Ubuntu, `mpv-libs` on Fedora). Tape recording and now-playing
recognition also need `ffmpeg` from your distribution.

```sh
tar -xzf hypodj-<version>-x86_64-unknown-linux-gnu.tar.gz
cd hypodj-<version>-x86_64-unknown-linux-gnu
mkdir -p ~/.local ~/.config/hypodj
cp -r bin share ~/.local/
cp share/doc/hypodj/config.toml.example ~/.config/hypodj/config.toml
chmod 600 ~/.config/hypodj/config.toml && $EDITOR ~/.config/hypodj/config.toml
systemctl --user daemon-reload
systemctl --user enable --now hypodj
dj
```

`~/.local/bin` must be on your `PATH` (most distributions add it at login when
the directory exists; check with `echo $PATH`, and add it in your shell
profile if not).

**Update:** stop the daemon, then copy. Linux will not overwrite a running
program ("Text file busy"); `-f` also replaces any client that is still
open (`dj`, `dj-gui`, `dj-mcp`):

```sh
tar -xzf hypodj-<version>-x86_64-unknown-linux-gnu.tar.gz
cd hypodj-<version>-x86_64-unknown-linux-gnu
systemctl --user stop hypodj
cp -rf bin share ~/.local/
systemctl --user daemon-reload
systemctl --user start hypodj
```

**Uninstall:**

```sh
systemctl --user disable --now hypodj
rm -f ~/.local/bin/{hypodj,djc,dj,dj-gui,dj-mcp} \
  ~/.local/share/systemd/user/hypodj.service \
  ~/.local/share/fish/vendor_completions.d/{djc,dj}.fish \
  ~/.local/share/icons/hicolor/scalable/apps/hypodj.svg
rm -rf ~/.local/share/doc/hypodj
systemctl --user daemon-reload
```

Config (`~/.config/hypodj`) and state (`~/.local/state/hypodj`) stay until you
delete them.

## Arch and Omarchy (not yet published)

```sh
yay -S hypodj-git
mkdir -p ~/.config/hypodj
cp /usr/share/doc/hypodj-git/config.toml.example ~/.config/hypodj/config.toml
chmod 600 ~/.config/hypodj/config.toml && $EDITOR ~/.config/hypodj/config.toml
systemctl --user enable --now hypodj
```

Dependencies (mpv) come from the Arch repositories; `ffmpeg` is optional and
enables tape recording and now-playing recognition. **Update:** `yay -Syu
--devel` (a `-git` package only rebuilds when asked to), then
`systemctl --user daemon-reload && systemctl --user restart hypodj`: pacman
does not restart a user service. **Remove:**
`systemctl --user disable --now hypodj && sudo pacman -Rns hypodj-git`.
