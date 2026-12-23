# Packaging

How HypoDJ is built for people who do not run Nix, and the conventions another
Familiar Tools product can copy. Nothing here publishes anything: CI builds and
tests artefacts, people decide what ships. How to install each artefact:
[INSTALL.md](INSTALL.md).

## What ships where

| Platform | Artefact | Contents |
| --- | --- | --- |
| macOS arm64, x86_64 | `hypodj-<ver>-<target>.tar.gz`, Homebrew formula | `hypodj`, `djc`, `dj`, `dj-gui`, `dj-mcp`; an LGPL libmpv and FFmpeg, built from source, bundled in the tarball; launchd agent |
| macOS (both) | `HypoDJ-<ver>-third-party-source.tar` | the source of the bundled LGPL libraries (see "macOS: the LGPL build, relinking and source") |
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
- `macos/build-lgpl-mpv.sh`, `macos/lgpl-mpv-sources.tsv`: the LGPL libmpv
  and FFmpeg the macOS tarballs bundle, from pinned upstream sources;
  `macos/check-lgpl-bundle.sh`, `macos/lgpl-gate.c` and
  `macos/tls-serve.py`: their CI gate;
  `macos/relink-test.sh`: the relinking test; `macos/third-party-source.py`:
  the source archive; `macos/relinking-note.txt`: the notices' text on
  replacing a library and on where the source is.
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
| macOS tarball | `THIRD-PARTY-CRATES.txt` and `THIRD-PARTY-NOTICES.txt` (the bundled dylibs, how to replace one, where the source is) at the top |
| macOS dmg | `HypoDJ.app/Contents/Resources/THIRD-PARTY-CRATES.txt` (the crates in `djq`), `THIRD-PARTY-NOTICES.txt` (the non-Qt dylibs) and `QT-NOTICE.txt` (Qt); both notices say how to replace a library and where the source is |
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
mounted dmg, a Homebrew keg, a Nix output) and what that artefact reaches at
run time, and fails on any of these:

- **Shipped files:** model weights (`.pb`, `.onnx`, `.h5`, `.tflite`,
  `.gguf`, `.safetensors` and similar, or the MTG model names, which are
  CC BY-NC-SA 4.0); a licence file holding a non-commercial or AGPL text;
  no `THIRD-PARTY-CRATES.txt`; a crate outside the crate rule.
- **Model weights by content**, whatever the file is called:
  - safetensors: an 8-byte little-endian header length, then a JSON header
    with `"dtype"` or `"__metadata__"`;
  - GGUF: the magic `GGUF`;
  - PyTorch: a zip holding `data.pkl` or `*/data.pkl`, or the legacy pickle
    with torch's magic number;
  - NumPy: a `.npy` array by its magic number (`\x93NUMPY`), and a `.npz`
    archive (a zip of `.npy` files); `.npy` is also a model extension;
  - HDF5 and Keras weights by their magic number (`\x89HDF\r\n\x1a\n`);
  - TensorFlow Lite by its magic number (`TFL3` at offset 4);
  - ONNX: a ModelProto opening with `ir_version` (field 1, varint) followed
    by `producer_name` (field 2, a short printable string), or the
    `ai.onnx` operator-set marker near the start;
  - TensorFlow GraphDef `.pb` graphs, as Essentia's models are: field 1
    (node) whose NodeDef op is `Const`, `Placeholder` or `VarHandleOp`.

  The content rules above catch small models of those formats at any size.
  The **16 MiB** threshold is a separate backstop: any file of 16 MiB or more
  that is neither an executable or library (ELF, Mach-O) nor mostly text, and
  that no content rule recognised, is reported as a suspicious blob and
  fails. It only catches big unrecognised blobs. Nothing in a HypoDJ bundle
  besides the binaries comes near that size.

  **Zips are inspected whatever their file name:**
  - every entry's name goes through the same model-name rules as a file
    (model extensions, MTG model names);
  - the first 1 MiB of every entry goes through the content rules;
  - a zip entry inside the zip is opened one level deep (up to 64 MiB); a
    zip nested deeper is reported as suspicious;
  - a zip whose entries total 16 MiB or more uncompressed is suspicious
    unless every entry starts as mostly text or as an ELF or Mach-O header:
    the blob rule, applied to the zip's contents.
- **Qt in the dmg:** Qt frameworks in the bundle need
  `Contents/Resources/QT-NOTICE.txt`, which must list every Qt framework the
  bundle carries, carry the LGPL-3.0 text and say where the Qt source is. A
  missing notice fails, and so does one without the exact `Qt version:
  x.y.z` line or without the `Qt source archive:` URL of exactly that
  version. The URL pattern is
  `https://download.qt.io/archive/qt/<x.y>/<x.y.z>/single/qt-everywhere-src-<x.y.z>.tar.xz`,
  the Qt Project's single source archive for that release. The version is
  read from QtCore.framework's Info.plist in the bundle; if that holds only
  `x.y`, the build's `qmake` value is used when it agrees with it.
  `macos/qt-notice.py` writes the notice after `macdeployqt` and before
  signing. The notice:
  - lists the frameworks, plugins, QML modules and library files. A plugin
    or QML library counts as Qt only when one of Homebrew's Qt kegs
    (`--qt-prefix`, every installed `qt*` formula) holds a file with the same
    path or name. Any other library under `PlugIns` or `Resources/qml` goes
    into the app's dylib notice and is judged like any bundled library. The
    check reads covered libraries only from the notice's "Qt library files"
    section, never from other indented lines;
  - states that Qt is used under the LGPL-3.0 (Qt is also offered under the
    GPL and commercially), dynamically linked and replaceable inside the
    bundle;
  - says the libraries were built by Homebrew from Qt at the exact version,
    with links to Homebrew's `qtbase` and `qtdeclarative` formulae, where
    the upstream archive and any patches Homebrew applies are visible.
    `make-djq-app.sh` passes `--homebrew` only when Homebrew's `qtbase` is
    installed; otherwise the notice says the build did not record which
    package supplied Qt;
  - says that `macdeployqt` rewrote only the libraries' install names and
    search paths (`install_name_tool`) before the bundle was signed;
  - points to the exact version's upstream source at download.qt.io and
    code.qt.io;
  - appends the LGPL-3.0 text, which includes the GPL-3.0 text it
    supplements (`licences/LGPL-3.0-only.txt`, from the SPDX licence list).

  It makes no claim that the Qt source is unmodified.
- **Bundled dylibs** (the macOS tarball's `THIRD-PARTY-NOTICES.txt`): a
  library that is AGPL, non-commercial, nonfree or of unknown licence, or
  whose declared licence cannot be met without GPL and that no pending
  exception names.
- **Runtime reach:** Essentia, its extractor, the local GPU inference daemon
  (both AGPL-3.0, ADR 0003) or `hypodj-mir` (which runs the extractor), found
  as a shipped file, named in a script, wrapper, service, plist, desktop
  entry or package metadata (a `PATH` entry, an `Exec` line, a dependency),
  carried as an executable name inside a binary, or present among the runtime
  dependencies: the Arch package's `depends`/`optdepends` (`.PKGINFO`, with
  licences from pacman), the Homebrew keg's runtime dependencies
  (`INSTALL_RECEIPT.json`, with licences from `brew info`), a `--deps` list
  or a `--closure` list (a Nix closure). A dependency that is AGPL,
  non-commercial or nonfree fails too, and so does a required dependency
  whose licence cannot be read.

**One rule for runtime licences.** Every licence the check reads for a
runtime name gets the same rule: pacman, `brew info`, nixpkgs metadata, a
`--deps` or `--closure` list, and the licence recorded in an entry.

**Which rule applies where** (lead decision, 16 Dec 2026):

| What | Rule |
| --- | --- |
| Crates compiled into the binaries | the crate rule, `allowed()`: `ALLOWED` (permissive licences, MPL-2.0, `publicDomain`), plus the `crate` exceptions |
| Anything SHIPPED inside a paid tarball, dmg or Homebrew/AUR payload: every bundled `.so`, `.dylib`, framework or helper executable | the crate rule, plus named exceptions only: a `may-ship` entry whose name equals that ONE file name exactly (a glob never covers a shipped file) and, for a library with a notice row, records exactly the row's licence; a `pending` entry for GPL-only files (the only way they could pass, printed as an open decision every run; none exists); the Qt notice. Never `RUNTIME_ACCEPTED`. A shipped non-crate licence with none of these fails |
| Reached but NOT shipped: system libraries, user-installed programs, package dependencies, Nix closure members outside the download | `RUNTIME_ACCEPTED`: the crate list plus the copyleft licences fine at that distance (GPL, LGPL, MPL-1.x, CECILL-C, Sleepycat, GFDL for documentation) and the permissive and data licences found in the real closures, reviewed id by id; anything else needs an `allow` entry recording its licence |

In every case these always fail: AGPL, non-commercial, nonfree or unfree,
proprietary, SSPL, BUSL, Commons Clause and Elastic. So do empty data,
placeholders (`unknown`, `custom`, `free`, `Cannot Represent`), any other
`LicenseRef-` and anything that is not SPDX, unless an entry covers the
name. Homebrew's `Public Domain`, and exactly
`LicenseRef-Homebrew-public-domain`, are read as `publicDomain`. `fdk-aac`
is never on an accepted list, and no entry answers it: the Nix packages are
built so that it is in no closure (see "Licence decisions" below).

The shipped libraries in the macOS tarballs and the dmg today:

- 83 rows pass the crate rule on their own.
- The GPL-only rows (11 arm64, 11 x86_64, 1 in the dmg) are under
  `pending macos-gpl-dylibs`, the only way a shipped GPL-only file passes.
- The arm64 fribidi, libintl and liblzma rows state the Homebrew formula's
  package licence, GPL for the package's tools AND the library's own
  (`KNOWN_LIBRARY_LICENCE` in the check, a reviewed code change); they pass
  through the `may-ship` entry for the library's own licence.
- The other non-crate rows (LGPL ones such as GLib, Pango, Cairo,
  libplacebo, mpg123, LAME, libbluray, libudfread, uchardet, librsvg,
  gdk-pixbuf, libiconv, graphite2, fribidi and libintl, plus the permissive
  Fontconfig, FreeType, libjpeg-turbo, libpng, libvmaf, zimg, liblzma and
  D-Bus) each have one `may-ship` entry naming the exact shipped file and
  the licence its row states (or, for the three above, the library's own):
  34 entries, because a file name shipped
  under two licences, for example Homebrew's and conda-forge's FreeType,
  gets two. A renamed or relicensed library fails again.

**Deny by default.** Every name an artefact reaches at run time needs either
licence data that passes the rule or an `allow` entry with a recorded
licence. Anything else fails a paid artefact. Reached names are:

- the helper programs the product's code runs, found by name in every
  shipped executable: `ffmpeg`, `ffprobe`, `songrec`, `ssh`, `claude`,
  `xdg-open`, `systemctl`, `launchctl`, `sh`, `xdg-terminal-exec`, `kgx`,
  `gnome-terminal` and `pw-record`. This is `HELPER_NAMES`.
  `test_third_party_licences.py` fails when a `Command::new("...")` literal
  in any crate is missing from it, unless the program runs only in tests or
  at build time. The same test fails when a helper has no allow or
  pending-runtime entry, so a new helper cannot arrive unseen;
- every program a shipped shell script runs: the first word of each
  command, after assignments, keywords, builtins and the script's own
  functions; heredocs, comments and quoted text are skipped. For example,
  `bin/hypodj-install-launchd` runs `chmod`, `cp`, `dirname`, `id`,
  `launchctl`, `mkdir`, `plutil`, `rm`, `sed` and `sleep`, each an
  `os-provided` entry;
- every `PATH` and `LD_LIBRARY_PATH` entry of a wrapper script;
- the program a systemd or D-Bus service, a desktop entry or a launchd plist
  starts, unless it ships;
- the package's dependencies and optional dependencies;
- every member of a Nix closure.

Licence data comes from pacman (AUR), `brew info` (Homebrew), the Nix
packages' runtime inputs, and `nix/licence-map.nix`. That file walks a Nix
package's host inputs and writes each derivation's nixpkgs `meta.license`
per store name, and the check reads it with `--licence-map`. For
`hypodj-clients` it explains 249 of the 260 closure members; the rest, and
the members whose nixpkgs licence is empty, have `allow` entries. Optional
dependencies are reported as "optional, installed by the user, not shipped",
and are judged the same way. In the non-paid Nix `hypodj`, unknown names are
listed as ACCEPTED with the reason.

The crate rule: a crate passes if its licence expression can be met with
permissive licences (MIT, Apache-2.0, BSD, ISC, Zlib, Unicode and similar),
MPL-2.0 or a public-domain dedication. Everything else fails, including GPL,
LGPL, unknown or missing licences. Crates are linked into the paid
binaries, so a `crate` entry in `licence-exceptions.txt` is held to the crate
rule too:
- it must record an SPDX expression that passes `allowed()`, or be one of the
  known crate exceptions, by exact name and licence: `libmpv2` and
  `libmpv2-sys` under LGPL-2.1 (`KNOWN_CRATE_EXCEPTIONS` in the check; adding
  one is a reviewed code change);
- no GPL variant, AGPL, non-commercial, nonfree, SSPL, BUSL, placeholder or
  `LicenseRef-` can be recorded, and no forbidden component can be named.

Any other entry is refused when the file is read, by `check` and `generate`
alike. `RUNTIME_ACCEPTED` applies only to things the artefact does not ship.

**Paid and non-paid.** Every artefact is PAID by default, and in a paid
artefact every runtime finding fails. Whether a paid product may ever run an
AGPL tool as a separate program is a licence question for a person, and the
tool does not answer it. The only relaxation is `--non-paid <reason>`, for an
artefact that is never sold. Its runtime findings are printed as `ACCEPTED`
with the reason, and nothing else is relaxed. Only the Nix `hypodj` package
uses it, with the reason kept in `nix/package.nix` (`nonPaidReason`):

> The Nix flake is not sold: it is the source build for people who run Nix,
> and no paid channel distributes it. Its hypodj package installs
> hypodj-mir, which reaches the AGPL-3.0 Essentia extractor
> (essentia-extractor) as a child process through its wrapper's PATH (never
> linked). That is accepted only because this artefact is never sold; it has
> to change (hypodj-mir out, or Essentia replaced) before any paid Nix
> distribution.

`hypodj-clients` has no `hypodj-mir` and is checked as PAID. No paid
artefact (the tarballs, the dmg, Homebrew, the AUR) builds `hypodj-mir`.

**`licence-exceptions.txt`** is reviewed like code. Every name or glob in it,
of any kind, is exact or carries `*` only in the version part, after the
exact package or library name and a `-` or `.` (for example `coreutils-*`,
`alsa-topology-conf-*`, `lua-5.2.*` or `libmpv.*.dylib`). Broader patterns
such as `lib*.dylib`, `*.dylib`, `libglib*` or `lib[a-z]*.dylib`, a
wildcard inside a name, and `?` or `[...]`, are rejected when the file is
read. It has five kinds of entry:

- `crate`: a crate that ships although it is outside the rule, named with
  its exact licence string, so a relicensed release fails again. Today that
  is `libmpv2` and `libmpv2-sys` (LGPL-2.1), the Rust bindings to libmpv.
  libmpv itself is linked dynamically in every artefact (`NEEDED
  libmpv.so.2`; `@executable_path/../lib/libmpv.2.dylib` on macOS), and the
  bindings are compiled in like every crate. HypoDJ's whole source is public,
  so a user can change those crates and relink.
- `pending`: an open decision, not an approval. None is open: the
  `macos-gpl-dylibs` entry was deleted when the macOS tarballs moved to the
  LGPL build (part B, 17 Dec 2026), so a GPL-only library in any paid
  artefact now fails. While it existed it named the
  GPL libraries the macOS tarballs bundled: mpv and FFmpeg (GPL builds),
  x264, x265, rubberband and lzo. The kind stays in the check: an entry
  would print an `OPEN DECISION [id]` block listing each GPL library that
  ships, plus a GitHub warning annotation, on every run, and a GPL library
  its globs do not name would still fail.
- `dep`: `dep<TAB>name<TAB>recorded SPDX licence<TAB>reason`, for a
  required runtime dependency whose licence the check cannot read because it
  is not in the distribution's repositories. The licence a reviewer found is
  recorded as SPDX and judged by the same rule as a readable one. When the
  file is read, it is rejected for:
  - a recorded licence that is AGPL, non-commercial, nonfree or not SPDX;
  - a reason naming such a licence;
  - an entry for Essentia, its extractor, `hypodj-mir` or the GPU daemon.

  An entry never applies to an optional dependency, or to one the artefact
  ships or runs itself (a shipped file, a helper its binaries name, a wrapper
  path entry). A readable AGPL or non-commercial licence always fails. The
  report prints the recorded licence. There are none today.
- `allow`: `allow<TAB>name or glob<TAB>recorded SPDX licence<TAB>scope<TAB>reason`,
  the allowlist for deny by default. A reached name with no licence data
  passes only through one of these.

  The scope is structural:
  - `os-provided`: part of the operating system; treated exactly like
    `never-shipped`.
  - `never-shipped`: the user installs the program. A paid artefact that
    ships a file or directory of that name, anywhere in its tree (`bin/`,
    `libexec/`, `share/` and so on), fails.
  - `may-ship`: for something the artefact may carry. For a SHIPPED file
    (an executable that is not one of the product's own, or a library
    outside the crate rule) it counts only under three conditions: its
    name equals that file name exactly, its recorded licence is not
    GPL-only, and, for a library with a notice row, the recorded licence
    equals the row's. A glob never covers a shipped file; wildcard
    `may-ship` entries serve Nix closure members, which are not shipped.

  The product's own executables are `hypodj`, `djc`, `dj`, `dj-gui`,
  `dj-mcp`, `dj-search-provider`, `djg`, `djq` and `hypodj-install-launchd`,
  plus their Nix `.<name>-wrapped` targets. Executables are ELF files with
  the exec bit, Mach-O files of type `MH_EXECUTE`, or executable scripts.
  Every other shipped executable is judged on its own and denied unless a
  `may-ship` entry covers it. Bundled dylibs and frameworks are judged by
  their notices. The recorded licence is judged like a
  `dep` one, and a glob that would cover Essentia, its extractor,
  `hypodj-mir` or the GPU daemon (even `*`) is rejected when read. Today:
  - `never-shipped`: the helpers `ffmpeg` and `ffprobe` (LGPL-2.1-or-later
    AND GPL-2.0-or-later, as distribution builds are) and `songrec`
    (GPL-3.0-or-later), which the user installs;
  - `os-provided` (part of the operating system, so never shipped either):
    `ssh` (SSH-OpenSSH: macOS ships it, and mainstream Linux installs carry
    the distribution's OpenSSH client), `xdg-open` (MIT), `systemctl` (systemd's licence), `sh` (bash or dash),
    `xdg-terminal-exec`, `kgx` and `gnome-terminal` (GPL-3.0-or-later), and
    `pw-record` (MIT), and the BSD-3-Clause macOS userland the install
    script runs (`chmod`, `cp`, `dirname`, `id`, `mkdir`, `rm`, `sed`,
    `sleep`);
  - `os-provided` with the recorded licence `OS-provided`: `launchctl` and
    `plutil`, Apple's own tools, part of macOS and not redistributed, whose
    source Apple does not publish. The rules for this marker:
    - it is accepted only in an entry with scope `os-provided`; with any
      other scope the entry is refused when the file is read;
    - it covers only a program the artefact runs, namely a program a shipped
      script runs (`plutil` and `launchctl` in `bin/hypodj-install-launchd`)
      or a helper the shipped binaries name (`launchctl`, which `djc
      service` runs);
    - it never covers a shipped file, a dependency or a closure member, and
      a shipped file named `plutil` or `launchctl` fails as never-shipped.
  - `may-ship`: 14 Nix closure members, with nixpkgs' recorded licence or,
    where that is empty or not SPDX, the licence the project publishes.

**Shared libraries.** Every shipped `.so`, `.dylib`, framework binary, or
Mach-O library or bundle must be accounted for:

- a row in a dylib notice (`THIRD-PARTY-NOTICES.txt`; the dmg now carries
  one for the non-Qt dylibs `macdeployqt` copies, written by
  `macos-third-party-notices.py` in `make-djq-app.sh`);
- a line in `QT-NOTICE.txt`, which now lists every Qt library file;
- or a `may-ship` allow entry with a recorded licence.

Anything else fails, and a row is judged by the dylib rule.

- `pending-runtime`: `pending-runtime<TAB>id<TAB>globs<TAB>text`, an open
  decision about a program the user installs whose licence the rule cannot
  pass. It is not an approval. Only the ids and names listed in
  `KNOWN_PENDING_RUNTIME` in the check are accepted, so a new open decision
  is a reviewed code change, never a line in this file. Every run prints an
  `OPEN DECISION [id]` block, and the program is never-shipped. None is open
  today: Claude Code and fdk-aac were decided on 17 Dec 2026.
- `accepted-runtime`: `accepted-runtime<TAB>id<TAB>globs<TAB>text`, a
  reviewed acceptance of a program the user installs and runs under its
  vendor's own terms, never shipped and never downloaded by an artefact.
  Only the ids and names in `KNOWN_ACCEPTED_RUNTIME` in the check are
  accepted. It answers only missing licence data for a program an artefact
  runs from the user's `PATH` or names as an optional dependency: a shipped
  file of that name fails, a closure member of that name is not covered, and
  a readable proprietary licence still fails. Today:
  `claude-code-user-installed` for `claude` and `claude-code` (see "Claude
  Code" below).

ELF and Mach-O executables are judged whatever their mode bits. Content
detection (model weights, suspicious blobs) runs on every file, the
licence notices included. The licence an `allow` or `dep` entry records
must itself pass `RUNTIME_ACCEPTED`. A licence that is judgeable but not
on the list (Prosperity, PolyForm, EPL, FDK-AAC and so on) is rejected
when the file is read, so no entry can excuse it.

**Where it runs.** CI runs `check` in every job of `package.yml` on the
artefact that job built. The Nix packages run it on `$out` with their direct
runtime inputs and nixpkgs licences (`postInstall`), and
`checks.licence-closure-hypodj{,-clients}` in `flake.nix` run it over each
package's whole closure. The tests (`scripts/test_third_party_licences.py`,
run in the Linux job) plant each forbidden file, exec, wrapper, dependency,
closure entry, crate and dylib in a throwaway directory and expect the check
to fail. They also cover the non-paid marking, the pending exception, the
Qt notice, and renamed weights detected by content (a safetensors file named
`cover.jpg`, a GGUF named `notes.bin`, a torch zip named `cache.dat`), while
icons, text and the app's own binaries pass.

**Known limit: no CI job builds the Nix packages.** The Nix in-build check
(`postInstall` of `nix/package.nix` and `nix/clients.nix`) and the two
`checks.licence-closure-*` derivations in `flake.nix` run only locally, with
`nix build .#hypodj .#hypodj-clients .#checks.<system>.licence-closure-hypodj
.#checks.<system>.licence-closure-hypodj-clients`. `package.yml` is not
changed for this; whoever merges runs them on the final head.

**Known limit: what content detection cannot see.**
- It skips any file that starts with ELF or Mach-O magic, so weights
  embedded in a binary are not detected.
- It inspects zips (entry names, the first 1 MiB of each entry, one nested
  level), but no other archive or compression format. Weights inside a tar,
  gzip, xz or similar file under 16 MiB are not seen; at 16 MiB and above,
  such a file is caught as an unrecognised blob.
- Inside a zip it reads only the first 1 MiB of each entry, so weights in an
  entry whose first 1 MiB looks like text are caught only by the entry's
  name or by the 16 MiB rule.
- Formats with no reliable magic number (raw tensors, custom layouts)
  under 16 MiB are seen only by their file name; the magic-number formats
  above (GGUF, safetensors, NumPy, HDF5, TFLite, PyTorch, ONNX, TensorFlow
  graphs) are caught at any size.

## Licence decisions (17 Dec 2026)

Decided by adversarial review on the D5 open questions (PR #44). The macOS
LGPL mpv and FFmpeg build, the relinking entitlement and the source archive
landed in part B (below, "macOS: the LGPL build, relinking and source"),
which deleted `pending macos-gpl-dylibs`.

**The MIR tools and the Essentia models.** `tools/mir/mir_tf.py` and its
test are `AGPL-3.0-or-later` (SPDX header in each file), because the helper
imports the AGPL-3.0 `essentia` module in-process. `mir_tf` is on the
check's forbidden names next to `hypodj-mir`, so a paid artefact that ships
or names it fails. The Essentia models (discogs-effnet, MusiCNN and the
heads) are Creative Commons non-commercial (CC BY-NC-SA 4.0 for the ones
HypoDJ uses; others in MTG's set are CC BY-NC-ND 4.0): they are
never shipped in, and never downloaded by, any paid artefact. The user
fetches them for the non-paid `hypodj-mir` (docs/mir.md).

**libmpv.** HypoDJ uses only libmpv's client API, which mpv licenses
LGPL-2.1-or-later, and needs no GPL-only feature of mpv or FFmpeg. On Linux,
Arch and Homebrew the binaries link the user's system libmpv dynamically; if
that build is GPL, the combination is the user's own, made on their machine.
We would carry GPL obligations only where we ship a GPL build ourselves: a
binary cache (no PAID Nix closure is ever published to one) and, before part
B, the macOS tarballs, which bundled Homebrew's and conda-forge's GPL mpv and
FFmpeg. They now bundle our own LGPL build. The arm64 fribidi,
gettext (libintl) and xz (liblzma) libraries no longer ride the pending GPL
exception: Homebrew's formula metadata (formulae.brew.sh, read 17 Dec 2026)
declares fribidi 1.0.18 `GPL-2.0-or-later AND LGPL-2.1-or-later`, gettext
1.0 `GPL-3.0-or-later AND LGPL-2.1-or-later` and xz 5.8.5 `0BSD AND
GPL-2.0-or-later`, where the GPL part covers the command-line tools and the
libraries are LGPL-2.1-or-later and 0BSD. Each has an exact `may-ship`
entry under the library's own licence.

**Claude Code.** `claude` and `claude-code` are a reviewed never-shipped
acceptance (`accepted-runtime claude-code-user-installed`), not an open
decision. Claude Code is Anthropic's proprietary program; HypoDJ never
ships, downloads or modifies it, and runs the user's own install as a
separate program only when the `claude` egress path is on. Anthropic's terms
for it: https://code.claude.com/docs/en/legal-and-compliance. Wherever the
`claude` path is offered (the consent echo in djc and the dj-gui DJ View,
`egress --json`, docs/design/egress.md) the person reads: optional; it uses
their own unmodified Claude Code install and their own account, billed by
Anthropic under its terms; an API key is the recommended route; HypoDJ is
not affiliated with Anthropic.

**fdk-aac.** The Nix packages (`hypodj`, `hypodj-clients`) link an mpv built
against a pipewire with `bluezSupport = false` (`mpvNoFdk` in `flake.nix`;
the same pipewire goes to mpv's openal-soft). The `songrec` on the
`hypodj` wrapper `PATH` reached fdk-aac too, through its GTK interface
(gtk4, then gst-plugins-bad, which links fdk-aac with no switch) and its
full FFmpeg (SDL, then pipewire); the daemon runs only `songrec recognize`,
so the package builds songrec's command line alone (no `gui` feature,
`ffmpeg-headless`, the same pipewire).
nixpkgs' pipewire exposes no AAC codec switch: `fdk_aac` is pulled only by
its Bluetooth support, so that is the narrowest override. Bluetooth codecs
are loaded by the user's pipewire server, not by the client library mpv's
`ao=pipewire` uses, so output to a Bluetooth device is unaffected. Neither
closure contains fdk-aac, and the check has no entry for it: a closure that
reached it again would fail.

## macOS: the LGPL build, relinking and source

**The build.** `macos/build-lgpl-mpv.sh` builds libmpv, FFmpeg and the
libraries libmpv needs (fribidi, FreeType, HarfBuzz, libass, libplacebo) from
the upstream releases pinned with their sha256 in `macos/lgpl-mpv-sources.tsv`,
as shared libraries, into a prefix the macOS jobs cache (the key hashes the
script and the pin file, so a change rebuilds and nothing else does). Both
tarballs use it; the x86_64 one no longer takes conda-forge's libmpv, and
neither ships anything from Homebrew or conda-forge, which supply only build
tools and the test-only ffmpeg and tmux:

- FFmpeg: no `--enable-gpl`, `--enable-version3` or `--enable-nonfree`, and
  `--disable-autodetect`, so no external codec library (x264, x265 and the
  like) can join; postproc is GPL-only and stays off. It keeps FFmpeg's own
  decoders, demuxers, parsers, encoders, muxers, filters and protocols, all
  LGPL, including what HypoDJ reaches: the audio decoders and demuxers,
  `pcm_s16le` and `pcm_f32le` with the `wav` muxer (file output),
  `volume`, `astats`, `asetnsamples` and `aresample`, and `http`/`https`
  (TLS through macOS's own Secure Transport, part of the OS, not shipped).
  Hardware video and device input are off. The build refuses a `config.h`
  with `CONFIG_GPL`, `CONFIG_VERSION3` or `CONFIG_NONFREE` set.
- mpv: `-Dgpl=false` (mpv's own switch: its GPL-only sources are left out
  and a GPL-only option is refused), libmpv only, every optional feature off
  except the CoreAudio output and zlib: no Lua, rubberband, lzo, libarchive,
  Blu-ray, DVD or cplayer. The build refuses `HAVE_GPL 1`.

**The gate.** After bundling, `macos/check-lgpl-bundle.sh` compiles
`macos/lgpl-gate.c` against the libraries in the bundle's `lib/` and runs it
beside them with dyld logging (a load from the build prefix fails it). It
fails unless every FFmpeg library reports "LGPL version 2.1 or later" and a
configuration without `--enable-gpl`, `--enable-version3` or
`--enable-nonfree`; the encoders, muxer, filters, decoders, demuxers and
protocols above exist; libmpv's own build record ("List of enabled features")
holds no `gpl` and holds `coreaudio`, and its configuration holds
`-Dgpl=false`; an encode of a generated tone with `o=`, `of=wav`,
`oac=pcm_s16le` (HypoDJ's file output) writes the PCM; and the labelled
`@viz:astats` node HypoDJ's level meter reads reports
`lavfi.astats.Overall.RMS_level`. Then the formats a music server streams
besides mp3 and flac (which the journeys play): the gate encodes the tone with
the bundled FFmpeg's own encoders to Ogg Vorbis, Opus and AAC in M4A, and each
file must play to its end through libmpv with `ao=null`, decoded by `vorbis`,
`opus` and `aac`, with a finite level. Then https through Secure Transport:
libavformat must be configured with `--enable-securetransport`, and the script
makes a throwaway CA and a certificate for `127.0.0.1` (openssl) and serves
the gate's files over TLS on loopback (`macos/tls-serve.py`). HypoDJ sets
no TLS option, so it opens https with mpv's defaults, and mpv 0.42 on
libavformat 63 verifies the peer by default: `tls-verify` must read `yes`, and
that default load, whose CA the system does not trust, must end in an error.
The Ogg file must play over https with the test CA as `tls-ca-file`, by default
and with `tls-verify=yes`; with `tls-verify=yes` and no CA the load must end in
an error and then play again with the CA, so
the server was alive and the refusal was the chain's: Secure Transport
evaluates the chain rather than accepting anything. `tls-ca-file` needs the
one patch the build makes to FFmpeg (in `build-lgpl-mpv.sh`): Secure Transport
read the CA file through the stream's protocol whitelist, which mpv limits to
network protocols, so `file` was refused and no CA file could load; the patch
reads the CA, certificate and key through `file` alone, as the OpenSSL and
GnuTLS backends read them from the file system. Nothing leaves the
machine. Then the dylib notice is written from the manifest the build records
(package, version, licence and source archive of every library), the
paid-bundle check judges each row with no pending exception, and the headless
test and the journeys run as before.

**Relinking.** The LGPL (2.1 for libmpv and FFmpeg, 3 for Qt) lets a user
replace these libraries with their own build. Each one is a separate dylib
(`lib/` in the tarball, `Contents/Frameworks/` in the app). The executables
that load them, `hypodj` and `djq`, are signed for Developer ID with the
hardened runtime and `macos/entitlements.plist`, which carries
`com.apple.security.cs.disable-library-validation`, so they load a library
the user signed ad hoc. The notices (`THIRD-PARTY-NOTICES.txt` in the tarball
and the app, `QT-NOTICE.txt`, both from `macos/relinking-note.txt`) say how:
put the file in place, `codesign --force -s - <library>`, and that HypoDJ's
FSL-1.1-MIT permits it (modifying the software is a Permitted Purpose for
anything but a Competing Use). `macos/relink-test.sh` proves it in CI on
both: it signs `hypodj` (and `djq`) ad hoc with the hardened runtime and
those entitlements, replaces `libmpv.2.dylib` (and `QtCore`) with a changed
copy signed `codesign --force -s -`, and starts the daemon (MPD ping) and
the app. Two more copies are signed ad hoc with the hardened runtime and
library validation forced on (`--options runtime,library`), one without the
entitlements and one with them, and neither may start: dyld must refuse with
"not valid for use in process". These prove only that library validation,
where it runs, refuses an ad hoc signed library, which is why a Developer ID
build (whose hardened runtime runs it) carries the entitlement, and pin that
the entitlement does not lift the explicit flag. They are not a control that
tells the entitlement's effect apart: they refuse every non-platform library,
swapped or not. A fourth run, the hardened runtime alone without the
entitlements, is printed, not judged (see "Limits").

**Source.** The macOS app job writes `HypoDJ-<ver>-third-party-source.tar`
(`macos/third-party-source.py`), uploaded as the `HypoDJ-third-party-source`
artefact and attached to every release (docs/releasing.md;
`scripts/release-cut` lists the step). It holds the upstream archives of the
LGPL build exactly as published (checked against the pins), the build
script, pin file and bundling script, the `libmpv2` and `libmpv2-sys` crates
(checked against Cargo.lock), and, for every Qt keg and every Homebrew
library in the app's dylib notice, Homebrew's formula file at the revision
that built the installed version with each archive and patch it names
(checked against the formula's sha256). The notices point at the archive on
the release page. Because the complete corresponding source accompanies the
release, from the same place as the binaries, no written offer for the
source is needed (LGPL-2.1 section 6(a) and 6(c), LGPL-3.0 section 4 by way
of GPL-3.0 section 6(a)).

**Limits.** The swap test re-signs ad hoc, because a pull request run has no
Developer ID. It proves the steps the notices give, that the shipped
entitlements allow the swap, and that library validation refuses the user's
library when it runs without them. It cannot show, ad hoc, that the
entitlement is what lifts the Developer ID check: the hardened runtime turns
library validation on only for a process with a team identifier, and only an
Apple-issued certificate gives one. Probed on GitHub's macOS 15.8 runners,
arm64 and x86_64 (runs 51151724176 and 51154684836, a two-line dylib and
executable): with `--options runtime` and no entitlements, an ad hoc
executable, and one signed by a self-signed identity in a throwaway keychain
(trusted for code signing or not; `TeamIdentifier=not set` either way), both
load an ad hoc library and one signed by another self-signed identity; amfid
logs "The file is adhoc signed or signed by an unknown certificate chain".
With `--options library` or `runtime,library` every such load is refused
("mapping process and mapped file (non-platform) have different Team IDs"),
and the entitlement does not lift that flag: with it the load is still
refused. So ad hoc, the flag can show the refusal but not its lifting, and the
relinking test's two forced runs are not a discriminating control. Under a
Developer ID signature the hardened runtime refuses a library from another
team unless the entitlement is present (Apple's documented behaviour), which
is why it is set; that case is first exercised by a signed run of `master`.
The Homebrew part of the archive depends on Homebrew's repository keeping the
formula revision and the upstream URLs online when the release is cut; a fetch
that fails fails the job instead of producing a partial archive.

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
exists. Only `hypodj` and `djq` get `macos/entitlements.plist` (JIT for QML, and
`disable-library-validation` so a user can replace an LGPL library, see
above; `ENTITLED_BINS` changes the list). Run it only on single-user macOS machines.

The script imports the certificate into a throwaway keychain, signs every
dylib then every executable with the hardened runtime and a timestamp,
notarises with `notarytool --wait`, and staples the `.app` and `.dmg`.
Tarballs cannot be stapled; Gatekeeper checks them online on first run. The
secrets reach only the signing steps, never the build. The `xattr` step in
`INSTALL.md` goes once signed builds ship.

## Selling

HypoDJ is sold pay what you want (from EUR 29, plus EUR 4 a month) through
Polar. Packages carry no licence-key check: playback never depends on one.
