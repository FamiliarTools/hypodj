# Packaging

How HypoDJ is built for people who do not run Nix, and the conventions another
Familiar Tools product can copy. Nothing here publishes anything: CI builds and
tests artefacts, people decide what ships. How to install each artefact:
[INSTALL.md](INSTALL.md).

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
- `scripts/`: product-agnostic and the part to copy: `workspace-version.sh`,
  `third-party-licences.py` (crate licences and the paid-bundle check),
  `make-tarball.sh`, `macos-bundle-dylibs.sh`, `macos-sign-notarize.sh`.
- `linux/hypodj.service`, `macos/*`: the daemon as a user service. Both set
  `HYPODJ_AUDIO=device`, because an installed player is meant to be heard; the
  daemon's own default stays silent.
- `homebrew/hypodj.rb`: formula for a future `FamiliarTools/homebrew-tap`.
- `aur/`: the PKGBUILD and the Omarchy menu patch (see `aur/README.md`).
- `.github/workflows/package.yml`: builds and tests all of the above.

## Licences in each artefact

Every artefact carries HypoDJ's own licence (`LICENSE.md`, FSL-1.1-MIT) and
`THIRD-PARTY-CRATES.txt`: each Rust crate compiled into its binaries, with
version, SPDX licence, source and the text of every licence file the crate
publishes (identical texts printed once).

| Artefact | Where |
| --- | --- |
| macOS tarball | `THIRD-PARTY-CRATES.txt` and `THIRD-PARTY-NOTICES.txt` (the bundled dylibs) at the top |
| macOS dmg | `HypoDJ.app/Contents/Resources/THIRD-PARTY-CRATES.txt` (the crates in `djq`) |
| Linux tarball | `THIRD-PARTY-CRATES.txt` at the top |
| AUR | `/usr/share/licenses/hypodj-git/`, beside `LICENSE.md` |
| Homebrew | the keg root, beside `LICENSE.md` |
| Nix | `share/doc/hypodj/` and `share/doc/hypodj-clients/` |

The crate list is a separate file from the dylib notice on purpose: the two
come from different sources (the Cargo lock against the libraries actually
bundled), the macOS dylib notice stays exactly as it was, and the Linux
tarball, the AUR, Homebrew and Nix, which bundle no dylibs, carry the same
file under the same name.

`scripts/third-party-licences.py generate` writes it from `cargo tree -e
normal` (what the named binaries link on that target; build and dev
dependencies are out) and `cargo metadata` (licences and licence files from
the registry or vendor directory). It runs offline, and the output is sorted
with no timestamps or local paths, so the same lock gives the same file.

`scripts/third-party-licences.py check <artefact>` is the paid-bundle check.
It reads what ships (a staged directory, a tarball, an unpacked package, the
mounted dmg) and fails if it finds model weights (`.pb`, `.onnx`, `.h5`,
`.tflite`, `.gguf`, `.safetensors` and similar, or the MTG model names, which
are CC BY-NC-SA 4.0), Essentia or the local GPU inference daemon (both
AGPL-3.0, ADR 0003) by name, a licence file holding a non-commercial or AGPL
text, no `THIRD-PARTY-CRATES.txt`, a crate outside the licence rule, or (in
the macOS tarball's dylib notice) a bundled library that is AGPL,
non-commercial, nonfree or of unknown licence. A GPL library there is printed
as a warning, not a failure. The crate rule: a crate passes if its licence expression can be met with permissive
licences (MIT, Apache-2.0, BSD, ISC, Zlib, Unicode and similar) or MPL-2.0.
Everything else fails, including GPL, LGPL, AGPL, non-commercial and unknown
or missing licences, unless it is listed with its exact licence and a reason
in `licence-exceptions.txt`. Today that file names `libmpv2` and
`libmpv2-sys` (LGPL-2.1, compiled in): HypoDJ's whole source is public, so a
user can change those crates and relink.

CI runs `check` in every job of `package.yml` on the artefact it built, and
the Nix packages run it on `$out` at the end of `postInstall`. The tests
(`scripts/test_third_party_licences.py`, run in the Linux job) plant each kind
of forbidden file or crate in a throwaway directory and expect the check to
fail. The `mir-models` output, `hypodj-mir`'s Essentia extractor and the TF
helper's models are Nix only and never in a paid artefact.

## Conventions for Familiar Tools products

Locked for HypoDJ; another product copying this follows the same rules.

1. **Names.** The user-facing name is the product name (HypoDJ). "FT" appears
   only in reverse-DNS ids and org names. Slugs are lowercase (`hypodj`) in
   tarball and package names; the reverse-DNS id (`tech.familiartools.HypoDJ`)
   is used for the launchd label, the macOS bundle id, the Flatpak id and the
   D-Bus names (`tech.familiartools.HypoDJ.SearchProvider`). The daemon's and
   search provider's desktop file keeps the short name (`hypodj.desktop`);
   the GUI apps use their app id (`tech.familiartools.HypoDJ` and
   `tech.familiartools.HypoDJ.Qt`). The QML module URI stays lowercase
   (`tech.familiartools.hypodj`): it is already compiled into djq.
2. **Artefacts.** `<product>-<version>-<rust-target-triple>.tar.gz`, each with
   its own `.sha256` beside it (the dmg too, computed after any signing). The
   tarball unpacks into one directory of the same name.
3. **Version.** Read from `[workspace.package]` in `Cargo.toml` only, with
   `scripts/workspace-version.sh`; never from CI variables. The one exception
   is a `-git` AUR package, whose `pkgver()` comes from `git describe`.
4. **Layout inside.** `bin/`, `lib/` (macOS bundled dylibs only), `share/`
   (completions, icons, service files, `doc/<product>/`), `LICENSE*`,
   `README.md`. On Linux `cp -r bin share ~/.local/` installs it; on macOS the
   directory stays whole, because the binaries load `../lib`.
5. **Daemon as a user service.** systemd `--user` unit on Linux; on macOS a
   launchd agent labelled with the reverse-DNS id, or `brew services` from the
   formula's `service do` block, never both. Config in `~/.config/<product>/`.
6. **Package channels.** One Homebrew tap (`FamiliarTools/homebrew-tap`) with
   the formula named `<product>`, and a cask named `<product>-app` once there
   is a signed `.app`. AUR order: `<product>-git` first, then `<product>`
   (tagged source), then `<product>-bin` (from the tarball).
7. **Tests in CI are headless and silent.** No display, no speakers, no
   network beyond package mirrors; `HYPODJ_AUDIO=null`-style defaults.
8. **Secrets.** Used only on a `workflow_dispatch` run of `master`, in the
   signing steps and nowhere else.
9. **CI-agnostic scripts.** Everything under `scripts/` is plain bash
   (3.2-safe, for macOS) taking paths and environment variables, with no
   GitHub-only variables, so Gitea Actions can call it unchanged. Only the
   macOS jobs need GitHub's hosted runners.
10. **macOS without a Mac.** GitHub's `macos-15` (arm64) and `macos-15-intel`
    runners are free on public repos. Intel runners end in August 2027, after
    which x86_64 builds would need cross-compiling from arm64.

### Reusing this in another product

There is no shared repo and no shared workflow: copy `packaging/scripts/` into
the product's own repo, copy the job shapes from `.github/workflows/package.yml`,
and write that product's own stage and test scripts, service files, formula and
PKGBUILD. A product keeps its packaging in its own tree, so it never depends
on this repository. If three products end up copying the same files, move them
to a shared repo then, not before.

### Flatpak

A likely shared Linux channel for desktop front ends. For HypoDJ it suits the
GUI (`flatpak/` already packages `djg` as a thin client over the network) but
not the daemon or the CLI: a long-running audio service and an agent-facing
command line are awkward behind `flatpak run` and the sandbox. So HypoDJ uses
Flatpak for the app and the AUR, tarballs and Homebrew for the daemon and CLI.

## macOS: unsigned now, signed later

Today the binaries are ad hoc signed (required on Apple silicon) but not
notarised. Gatekeeper quarantines anything downloaded by a browser, so users
run `xattr -dr com.apple.quarantine <path>` once (in `INSTALL.md`). Homebrew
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
pull requests, so a branch cannot reach the secrets. The workflow file itself
can still be edited by anyone with write access, so the recommended setup is a
protected GitHub environment (for example `apple-signing`, limited to
`master`, with a required reviewer) holding the six secrets, with the signing
steps moved into a job that names that environment. Do that when the account
exists. Only `hypodj` and `djq` get `macos/entitlements.plist` (JIT for LuaJIT and
QML; `ENTITLED_BINS` changes the list). Run it only on single-user macOS machines.

The script imports the certificate into a throwaway keychain, signs every
dylib then every executable with the hardened runtime and a timestamp,
notarises with `notarytool --wait`, and staples the `.app` and `.dmg`.
Tarballs cannot be stapled; Gatekeeper checks them online on first run. The
secrets reach only the signing steps, never the build. The `xattr` step in
`INSTALL.md` goes once signed builds ship.

## Selling

HypoDJ is sold pay what you want (from EUR 29, plus EUR 4 a month) through
Polar. Packages carry no licence-key check: playback never depends on one.
