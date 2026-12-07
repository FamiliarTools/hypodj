# AUR packaging and the Omarchy menu entry

Nothing here is published. `hypodj-git` is built with `makepkg`, checked with
`namcap`, installed and tested headless in an Arch container by
`.github/workflows/package.yml` on every packaging change. The listing will be
in Guilherme's name.

## Files

- `hypodj/PKGBUILD`, `hypodj/.SRCINFO`, `hypodj/hypodj.install` - `hypodj-git`.
  Daemon `hypodj`, clients `djc`, `dj`, `dj-gui`, `dj-mcp`,
  `dj-search-provider`, fish completions, GNOME search provider files, icon,
  desktop entry, and the `hypodj.service` systemd user unit (shared with the
  Linux tarball, from `packaging/linux/`). License `LicenseRef-FSL-1.1-MIT`,
  `LICENSE.md` installed. Depends on `mpv` (libmpv).
- `omarchy/omarchy-menu.patch` - adds `install.service.hypodj` to
  `default/omarchy/omarchy-menu.jsonc` (branch `quattro`), after
  `install.service.once`. It runs `omarchy-pkg-aur-add hypodj-git` in the
  floating terminal, then `gtk-launch hypodj`.
- `.SRCINFO` is generated with `makepkg --printsrcinfo`; CI fails if it
  differs from the PKGBUILD. `pkgver()` does not run in that mode, so
  regenerate it after any real `makepkg` run or PKGBUILD change.

## Recommendation: lean first package

Ship `hypodj-git` as one lean package (daemon plus the terminal clients). Add
`hypodj-gtk-git` (`djg`, needs `gtk4`, `libadwaita`) and `hypodj-qt-git`
(`djq`) later as separate packages that depend on `hypodj-git`. `hypodj-mir` is
excluded: it needs the Essentia extractor, which has no Arch package. Why
`-git`: the newest tag (`v0.2.0`) is far behind master, so a tagged package
would ship something very old. Order from here: `hypodj-git`, then a tagged
`hypodj`, then `hypodj-bin` from the tarball.

## Open questions

1. Maintainer name and email in the PKGBUILD header (placeholder
   `FILL-IN-EMAIL`, pending Guilherme).
2. aws-lc (rustls) may need `cmake` and `clang` at build time; both are in
   `makedepends`. No `target-cpu` flags are set in the repo.
3. The `songrec` optdepend is AUR-only, and `claude-code` may be named
   differently on Arch.
4. Menu patch: the icon is a Nerd Font glyph picked here, and the entry sits
   under Install > Service (there is no Music category). Omarchy may prefer
   another place; its AGENTS.md asks for command metadata only for new `bin/`
   commands, which this patch does not add.
5. CI builds in a clean `archlinux:base-devel` container. Before the first
   publish, also run `extra-x86_64-build` (devtools clean chroot), which is
   what AUR helpers approximate.
6. Omarchy: `dj-gui`'s desktop entry uses `Terminal=true`, which Omarchy's
   launcher opens in its terminal. For Omarchy's own TUI window class,
   `omarchy-tui-install HypoDJ dj-gui tile /usr/share/icons/hicolor/scalable/apps/hypodj.svg`
   makes a launcher that opens through `xdg-terminal-exec --app-id=TUI.tile`.

## Publish steps (Guilherme, later)

AUR:

1. Create an AUR account and add your SSH public key under My Account.
2. Then:
   ```
   git clone ssh://aur@aur.archlinux.org/hypodj-git.git
   cp packaging/aur/hypodj/PKGBUILD packaging/aur/hypodj/.SRCINFO packaging/aur/hypodj/hypodj.install hypodj-git/
   cd hypodj-git
   makepkg --printsrcinfo > .SRCINFO     # regenerate after a real build
   git add PKGBUILD .SRCINFO hypodj.install
   git commit -m "Initial import"
   git push
   ```
   Cloning a name that does not exist yet creates it on first push. The
   branch must be `master`.

Omarchy menu entry: inclusion in Omarchy (its menu, or `omarchy-pkgs`) is a
later decision. Nothing is proposed to Omarchy, and no pull request is opened
without a yes. If it goes ahead: fork `omarchy`, branch from `quattro`,
`git apply packaging/aur/omarchy/omarchy-menu.patch`, and only after the AUR
package exists.
