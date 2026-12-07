# Packaging

How HypoDJ is built for people who do not run Nix, and the conventions any
Familiar Tools product (Spirivia next) can follow. Nothing here publishes
anything: CI builds and tests artefacts, people decide what ships.

## What ships where

| Platform | Artefact | Contents |
| --- | --- | --- |
| macOS arm64, x86_64 | `hypodj-<ver>-<target>.tar.gz`, Homebrew formula | `hypodj`, `djc`, `dj`, `dj-gui`, `dj-mcp`; libmpv bundled in the tarball; launchd agent |
| macOS arm64 | `HypoDJ-<ver>-aarch64-apple-darwin.dmg` | `HypoDJ.app` (`djq`, Qt bundled); talks to a daemon from the tarball or Homebrew |
| Arch / Omarchy | AUR `hypodj-git` | the same five plus `dj-search-provider`; systemd user unit; desktop entry |
| Linux x86_64 | `hypodj-<ver>-x86_64-unknown-linux-gnu.tar.gz` | the same five; systemd user unit; needs system libmpv |
| NixOS | the flake | everything, including `hypodj-mir`, `djg`, `djq` |

Left out on purpose:

- `hypodj-mir` (offline analysis): needs the Essentia extractor and the
  TensorFlow models. No Arch or Homebrew package exists, and the memory guard
  reads `/proc`. Nix only.
- `djg` (GTK4 + libadwaita) and `djq` (Qt 6): later, as separate packages.
  On macOS `djq` is the desktop app: CI builds `HypoDJ.app` with
  `macdeployqt` and launches it with Homebrew's Qt removed. GTK on macOS costs
  a lot for an app that would not feel native.
- `probe`, `play-probe`, `graph-eval`, `fuzzy-bench`: developer tools.

## Files

- `stage-hypodj.sh`: puts the binaries and data into the shared layout below.
- `test-hypodj-headless.sh`: the package test. The binaries load, the daemon
  answers an MPD `ping`, `HYPODJ_AUDIO=null` throughout. No server, no network,
  no sound.
- `scripts/macos-bundle-dylibs.sh`, `scripts/make-tarball.sh`: product-agnostic.
- `linux/hypodj.service`, `macos/*`: the daemon as a user service. Both set
  `HYPODJ_AUDIO=device`, because an installed player is meant to be heard; the
  daemon's own default stays silent.
- `homebrew/hypodj.rb`: formula for a future `FamiliarTools/homebrew-tap`.
- `aur/`: PKGBUILDs and the Omarchy menu patch (see `aur/README.md`).
- `.github/workflows/package.yml`: builds and tests all of the above.

## Conventions for Familiar Tools products

1. **Artefact name**: `<product>-<version>-<rust-target-triple>.tar.gz` plus a
   `.sha256` beside it. The tarball unpacks into one directory of the same name.
2. **Layout inside**: `bin/`, `lib/` (macOS bundled dylibs only), `share/`
   (completions, icons, service files, `doc/<product>/`), `LICENSE*`,
   `README.md`. On Linux `cp -r bin share ~/.local/` installs it; on macOS
   the directory stays whole, because the binaries load `../lib`.
3. **Daemon as a user service**: systemd `--user` unit on Linux, launchd agent
   labelled `tech.familiartools.<product>` on macOS, `brew services` via the
   formula's `service do` block. Config in `~/.config/<product>/`.
4. **Package names**: AUR listings are in Guilherme's name. `<product>-git`
   until tags are regular, then
   `<product>` (source) and optionally `<product>-bin` (from the tarball).
   Homebrew: one tap, `FamiliarTools/homebrew-tap`, formula `<product>`, and a
   cask `<product>-app` once there is a signed `.app`.
5. **Tests in CI are headless and silent**: no display, no speakers, no
   network beyond package mirrors.
6. **macOS without a Mac**: GitHub's `macos-15` (arm64) and `macos-15-intel`
   runners are free on public repos. Intel runners end in August 2027, after
   which x86_64 builds would need cross-compiling from arm64.

7. **Version stamping**: the version comes from the workspace `Cargo.toml`
   (one place); stage scripts read it from there, never from CI variables.
8. **CI-agnostic scripts**: everything under `scripts/` and the stage and test
   scripts are plain bash (3.2-safe, for macOS) taking paths as arguments, with
   no GitHub-only variables, so Gitea Actions can call them unchanged. Only
   the macOS jobs need GitHub's hosted runners; a Gitea-hosted product mirrors
   there for those jobs.

Reuse is by copying `scripts/` and the job shapes in `package.yml`, then
swapping the stage and test scripts. If a second product adopts them, move the
scripts into a shared Familiar Tools repo. Not before: one user is not a
pattern.

### Flatpak

A likely shared Linux channel for desktop front ends. For HypoDJ it suits the
GUI (`flatpak/` already packages `djg` as a thin client over the network) but
not the daemon or the CLI: a long-running audio service and an agent-facing
command line are awkward behind `flatpak run` and the sandbox. So HypoDJ uses
Flatpak for the app and the AUR, tarballs and Homebrew for the daemon and CLI.

## macOS: unsigned now, signed later

Today the binaries are ad hoc signed (required on Apple silicon) but not
notarised. Gatekeeper quarantines anything downloaded by a browser, so users
run `xattr -dr com.apple.quarantine <dir>` once (in `INSTALL.md`). Homebrew
builds from source, so the formula is not affected.

Signing switches on by itself once the Apple Developer Program membership
exists and these six repository secrets are set; until then
`scripts/macos-sign-notarize.sh` prints that it skipped and changes nothing:

| Secret | What |
| --- | --- |
| `MACOS_CERT_P12_BASE64` | Developer ID Application certificate and key, exported as .p12, base64 |
| `MACOS_CERT_PASSWORD` | the .p12 password |
| `MACOS_SIGN_IDENTITY` | `Developer ID Application: <Name> (<TEAMID>)` |
| `NOTARY_KEY_P8_BASE64` | App Store Connect API key (.p8), base64 |
| `NOTARY_KEY_ID` | its key id |
| `NOTARY_ISSUER_ID` | its issuer id |

Signing runs only on a manual run (`workflow_dispatch`) of `master`, never on
pull requests, so a branch cannot reach the secrets. Putting the six secrets
in a protected GitHub environment with a required reviewer is the stronger
next step. Executables get `macos/entitlements.plist` (JIT for LuaJIT and
QML). Run it only on single-user macOS machines.

The script imports the certificate into a throwaway keychain, signs every
dylib then every executable with the hardened runtime and a timestamp,
notarises with `notarytool --wait`, and staples the `.app` and `.dmg`.
Tarballs cannot be stapled; Gatekeeper checks them online on first run. The
secrets reach only the signing steps, never the build. The `xattr` step in
`INSTALL.md` goes once signed builds ship.

## Selling

HypoDJ is sold pay what you want (from EUR 29, plus EUR 4 a month) through
Polar. Packages carry no licence-key check: playback never depends on one.
