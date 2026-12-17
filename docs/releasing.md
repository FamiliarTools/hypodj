# Releasing HypoDJ

A release is a commit `Release vX.Y.Z` on `master` plus an annotated tag `vX.Y.Z`
whose message is the release notes. Packaging builds from the tag, so nobody who
buys HypoDJ gets a `-git` build. `scripts/release-cut` makes both, and never
pushes either.

## Cut a release

1. Get onto an up-to-date, clean `master`:

   ```
   git switch master && git pull --ff-only
   ```

2. Optional: write anything the generated notes cannot know (a headline, an
   upgrade note) under `## [Unreleased]` in `CHANGELOG.md`, and commit it. Text
   above any `###` section opens the release entry; lines under `### Added` (or
   any other section) lead that section, ahead of the generated entries. Blank
   lines inside your text are kept; leading and trailing ones are trimmed.

3. Look first. A dry run is the default and changes nothing:

   ```
   scripts/release-cut 0.4.0          # or: scripts/release-cut --bump minor
   ```

   It cuts the whole release in a throwaway clone, prints the files it changed,
   the diff stat, the `CHANGELOG.md` entry and the tag message, then deletes the
   clone.

4. Arm it with the same arguments plus `--yes`:

   ```
   scripts/release-cut 0.4.0 --yes
   ```

   Your `master` now has the release commit on top and the tag `v0.4.0` exists
   locally. The run prints the notes file path and the exact push commands.

5. Review (`git show v0.4.0`), then publish, branch first and tag second:

   ```
   git push origin master
   git push origin v0.4.0
   ```

   If something is wrong before pushing, undo locally with
   `git tag -d v0.4.0 && git reset --hard HEAD^` and cut again.

The script declares its own tools in a `nix-shell` shebang. Without Nix, run it
as `bash scripts/release-cut ...` with `git`, `jq`, GNU `awk`/`sed`/`grep` and,
optionally, `gh` on `PATH`.

## What it does

- Refuses unless the working tree is clean (untracked files included), you are on
  `master`, and `master` equals `origin/master` after a fetch (the fetch updates
  only `origin/master`, never tags). `--from <ref>`
  replaces the branch checks for testing; an armed run then needs `HEAD` at that
  ref.
- Refuses a version that is not greater than the workspace version and the
  latest `vX.Y.Z` tag (local or, when online, on the remote), a tag that already
  exists locally or on the remote, and a cut with no commits since the previous
  release tag. Pre-release tags such as `v0.4.0-rc1` never count as the previous
  release.
- Bumps the version everywhere the repository carries it outside `packaging/`:
  - `Cargo.toml` `[workspace.package] version`, the one place every crate
    inherits from; `flake.nix` and `nix/*.nix` read it from there, and
    `hypodj-build-info` derives the display version from it plus `git describe`,
    so none of those need editing;
  - `Cargo.lock`, workspace members only (path packages at the old version):
    the offline equivalent of `cargo update -w`, with no registry access;
  - `flatpak/*.metainfo.xml`, a new `<release version date>` on top.
- Writes the notes. The sources are the pull requests merged into `master`
  since the previous tag (`gh pr list`, when online and the remote is on
  GitHub; a PR counts only if its merge commit is in the release range) plus
  the merges on `master`'s first-parent line that were not pull requests
  (`git log --merges --first-parent`). A labelled merge (`Merge w59: text`)
  gives its text; a bare branch merge gives the oldest commit it brought in.
  Entries are grouped into Added, Changed and Fixed by a simple title rule.
  The result goes into `CHANGELOG.md` ([Keep a Changelog](https://keepachangelog.com/en/1.1.0/);
  the file is created if absent, anything under `[Unreleased]` moves into the
  new entry, the new entry always lands above older releases, and compare links
  are kept at the bottom) and into the tag message.
- Commits `Release vX.Y.Z` and creates the annotated tag, always in a throwaway
  clone. A dry run deletes the clone; an armed run fast-forwards your branch onto
  the release commit, copies the tag back, writes the notes to
  `.git/hypodj-release/vX.Y.Z.md`, then deletes the clone. Both modes run the
  same code up to that last step, so the dry run shows exactly what `--yes` does.

## What it does not do

- It never pushes, never creates a GitHub release, and never touches
  `packaging/` or `.github/`.
- It does not build or test. Run the gates in `CLAUDE.md` on the commit you
  release before cutting.
- Pre-release versions (`1.0.0-rc.1`) are refused; versions are plain `X.Y.Z`.
- Tags are not signed unless your git config signs them (`tag.gpgSign`).
- The release commit is made in the clone, so hooks installed only in this
  checkout's `.git/hooks` do not run on it (hooks from `core.hooksPath` do).

## Options and exit codes

`scripts/release-cut --help` prints the full reference. In short:

| Option | Meaning |
| --- | --- |
| `X.Y.Z` / `--bump patch\|minor\|major` | the new version |
| `--dry-run` | the default: change nothing |
| `--yes` | arm it: leave the commit and tag in this repository |
| `--from <ref>` | cut from a ref instead of an up-to-date `master` |
| `--remote <name>`, `--branch <name>` | defaults `origin`, `master` |
| `--offline` | no fetch, no `ls-remote`, no GitHub; notes from git only |
| `--date YYYY-MM-DD` | changelog date (default today, UTC) |
| `--json` | one JSON object on stdout, progress on stderr |

| Exit | Meaning |
| --- | --- |
| 0 | success |
| 2 | usage error |
| 3 | working tree not clean |
| 4 | not on an up-to-date release branch, or `HEAD` not at `--from` |
| 5 | version not greater than the current version or the latest tag |
| 6 | tag already exists, locally or on the remote |
| 7 | nothing to release since the previous tag |
| 8 | environment or git failure, and any other unexpected failure (always with one JSON error object under `--json`) |

`--json` (schema `hypodj.release-cut/1`) prints, on success,
`{schema, ok: true, mode, version: {from, to}, tag, previous_tag, base: {ref,
commit}, commit, files_changed, changelog_path, notes_path, notes_source,
entries, diff_stat, changelog_entry, tag_message, pushed: false, push_commands,
next_steps}` and, on failure, `{schema, ok: false, error: {code, reason}}`.
`notes_path` is null in a dry run; `commit` there names a commit that existed
only in the deleted clone.

## How packaging picks up the tag

Packaging (`packaging/`, `.github/workflows/`) consumes the pushed tag; the
script prints these steps after every run, as text only:

- AUR `hypodj-git`: nothing to edit. Its `pkgver()` reads
  `git describe --tags --match 'v*'`, so the next build reports
  `X.Y.Z.r0.g<hash>`.
- A stable AUR package: `pkgver=X.Y.Z`, `pkgrel=1`, source
  `https://github.com/FamiliarTools/hypodj/archive/refs/tags/vX.Y.Z.tar.gz`,
  then `updpkgsums` and `makepkg --printsrcinfo > .SRCINFO`.
- Homebrew (`packaging/homebrew/hypodj.rb`): add `url` for the same tarball and
  its `sha256`, keeping `head`.
- Release artefacts from the packaging workflow are built from the tag and named
  `hypodj-X.Y.Z-<target-triple>`.
- The third-party source archive, `HypoDJ-X.Y.Z-third-party-source.tar` (the
  workflow's `HypoDJ-third-party-source` artefact from the same run), is
  attached to the release next to the macOS tarballs and the dmg, every time.
  Their notices (`THIRD-PARTY-NOTICES.txt`, `QT-NOTICE.txt`) name it as the
  place of the LGPL source (libmpv, FFmpeg, Qt and the rest), so a release
  without it breaks the promise those files make. See packaging/README.md,
  "macOS: the LGPL build, relinking and source".

## Testing the script

`scripts/release-cut-test` builds a throwaway repository with a fake workspace
and a bare temp remote, then checks every refusal, a dry run, two armed
releases, the bumped files, the changelog, the annotated tag, and that the remote
gained no refs. It is offline and takes a few seconds.
