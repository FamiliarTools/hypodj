# AUR packaging and Omarchy menu entries

Nothing here is published. `hypodj-git` is built with `makepkg`, checked with `namcap`, installed and tested headless in an Arch container by `.github/workflows/package.yml` on every packaging change. The listing will be in Guilherme's name. `spirivia-git` is untested.

## Files

- `hypodj/PKGBUILD`, `hypodj/.SRCINFO` - `hypodj-git`. Daemon `hypodj`, clients `djc`, `dj`, `dj-gui`, `dj-mcp`, `dj-search-provider`, fish completions, GNOME search provider files, icon, desktop entry, and a `hypodj.service` systemd user unit (the repo only ships it inside the Nix module, so the PKGBUILD writes one). License `LicenseRef-FSL-1.1-MIT`, `LICENSE.md` installed. Depends on `mpv` (libmpv).
- `spirivia/PKGBUILD`, `spirivia/.SRCINFO` - `spirivia-git`. `spirivia-daemon`, `spirivia` CLI, `spirivia-gtk`, `spirivia.service` user unit, desktop entry, icons, metainfo. License `AGPL-3.0-or-later`.
- `omarchy/omarchy-menu.patch` - adds `install.service.hypodj` and `install.service.spirivia` to `default/omarchy/omarchy-menu.jsonc` (branch `quattro`), after `install.service.once`. Each runs `omarchy-pkg-aur-add <pkg>` in the floating terminal, then `gtk-launch`. Checked with `git apply --check` against the live `quattro` file.
- `.SRCINFO` files were generated with `makepkg --printsrcinfo` (pacman from nixpkgs, using its bundled `makepkg.conf`). `pkgver()` does not run in that mode, so regenerate `.SRCINFO` after the first real `makepkg` run.

## Recommendation: lean first package

Ship `hypodj-git` as one lean package (daemon plus the terminal clients). Add `hypodj-gtk-git` (`djg`, needs `gtk4`, `libadwaita`) and `hypodj-qt-git` (`djq`) later as separate packages that depend on `hypodj-git`. This keeps the first AUR build free of GTK and Qt toolchains. `hypodj-mir` is excluded: it needs the Essentia extractor, which has no Arch package. Why `-git`: the newest tag `v0.2.0` is 350 commits behind master, so a tagged package would ship something very old. Switch to a tagged `hypodj` package once releases are cut regularly.

## Open questions

1. Maintainer name and email in both PKGBUILD headers (placeholder `FILL-IN-EMAIL`).
2. Spirivia has no public repo. Its origin is the private `git@gitea.gui.wf:familiartools/spirivia.git`, and the `url` and `source` in the PKGBUILD point at a guessed `github.com/FamiliarTools/spirivia`. AUR cannot build from a private source.
3. Spirivia license: resolved. Spirivia origin/master (9e017a0) has the AGPL-3.0 `LICENSE` and `Cargo.toml` says `AGPL-3.0-or-later`; the PKGBUILD builds from origin/master and installs the LICENSE.
4. Spirivia has no git tag, so `pkgver()` falls back to commit count and hash. The placeholder `0.1.0.r0.g0000000` is replaced on first build.
5. Model weights: nothing is bundled. Whisper models download at first run into `~/.local/share/spirivia/models/`, and the optional embedding and GPU models are fetched by Nix derivations or packed on first use. That is fine for the AUR (no weights in the package), but the README of the package should say so. The GPU worker (`spirivia-gpud`) and job service (`spirivia-jobs`) are left out because they need the separate lab checkout; say if you want them added.
6. Does `spirivia-gtk` run without the `spirivia-jobs` D-Bus service? Not checked. Also, whisper.cpp and ort build details (`ORT_DYLIB_PATH=/usr/lib/libonnxruntime.so`, `LIBCLANG_PATH=/usr/lib`) are copied from the Nix env, not tried on Arch.
7. hypodj: aws-lc (rustls) may need `cmake` and `clang` at build time, which are in `makedepends` as a precaution. No `target-cpu` flags are set in the repo, so none are used. The shipped example config (`subsonity.toml.example`) is dev-oriented and carries the old name; consider a proper `config.toml.example`. `dj-gui`'s desktop entry uses `Terminal=true`.
8. The `songrec` optdepend is AUR-only, and `claude-code` is an optional dependency name that may differ on Arch.
9. Menu patch icons are Nerd Font glyphs I picked, and the entries sit under Install > Service (there is no Music category). Omarchy may prefer a different place or its own install script; its AGENTS.md asks for command metadata only for new `bin/` commands, which this patch does not add.
10. CI builds `hypodj-git` in a clean `archlinux:base-devel` container with `makepkg` and `namcap`. Before the first publish, also run `extra-x86_64-build` (devtools clean chroot), which is what AUR users' helpers approximate.
11. Omarchy: `dj-gui`'s desktop entry uses `Terminal=true`, which Omarchy's launcher opens in its terminal. For Omarchy's own TUI window class, `omarchy-tui-install HypoDJ dj-gui tile /usr/share/icons/hicolor/scalable/apps/hypodj.svg` makes a launcher that opens through `xdg-terminal-exec --app-id=TUI.tile`.

## Publish steps (Guilherme)

AUR:

1. Create an AUR account and add your SSH public key under My Account.
2. For each package (`hypodj-git`, `spirivia-git`):
   ```
   git clone ssh://aur@aur.archlinux.org/hypodj-git.git
   cp packaging/aur/hypodj/PKGBUILD packaging/aur/hypodj/.SRCINFO hypodj-git/
   cd hypodj-git
   makepkg --printsrcinfo > .SRCINFO     # regenerate after a real build
   git add PKGBUILD .SRCINFO
   git commit -m "Initial import"
   git push
   ```
   Cloning a name that does not exist yet creates it on first push. The branch must be `master`.

Omarchy menu entries:

1. Fork `github.com/omacom/omarchy`, branch from `quattro`.
2. `git apply packaging/aur/omarchy/omarchy-menu.patch`, commit, push the fork.
3. Open a PR against `quattro`. Only after the AUR packages exist, and after checking for an existing PR doing the same. Read back the PR (`gh pr view <n> --json reviewRequests,baseRefName`) to see who got pinged.

Alternative: ask DHH to carry both packages in `omacom/omarchy-pkgs` instead of the AUR, which would make them first-class Omarchy packages and avoid the AUR helper path.

## spirivia-gpud (shared local inference engine), not packaged yet

- Build needs: `glslangValidator` (override path with the `GLSLANG` env var), `spirv-val` (SPIRV-Tools), git, Rust. Rust deps: ash, blake3, tokenizers (fancy-regex), safetensors, memmap2, flate2, half, libm. No ORT, no libclang.
- Run needs: Vulkan 1.3 loader (`vulkan-icd-loader`) plus a mesa or vendor ICD with a compute queue. Never ROCm.
- Weights come from packed blobs and the HF checkpoints named in its config. `models.vad_checkpoint` defaults to a lab-dir whisperx file, a lab dependency today.
- Units: socket-activated user units `spirivia-gpud.service` and `spirivia-gpud.socket` (`Nice=19`, `CPUWeight=idle`), as in `nix/module.nix`.
- Kernels are tuned for the Radeon 860M on RADV until branch `agents/kernels-xp` (portable kernels, lavapipe reference) merges. Other GPUs are unverified, which matters for an Omarchy listing.
