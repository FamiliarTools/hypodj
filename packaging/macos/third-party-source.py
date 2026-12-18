#!/usr/bin/env python3
"""Assemble the third-party source archive that accompanies a macOS release.

    third-party-source.py <out.tar> <download-dir> [--crate <name> ...]
        [--homebrew <formula> ...] [--homebrew-from-notice <THIRD-PARTY-NOTICES.txt>]

Writes <out.tar> (uncompressed; the archives inside are already compressed),
one top directory named after it, holding:

  upstream/   every source archive in packaging/macos/lgpl-mpv-sources.tsv
              (libmpv, FFmpeg and the libraries they load), exactly as
              published, each checked against its pinned sha256;
  build/      the script and the pin file that built them, and the bundling
              script that rewrote their load paths;
  crates/     the .crate source of each --crate (Cargo.lock's version, checked
              against Cargo.lock's checksum), for crates under the LGPL;
  homebrew/   for each --homebrew formula (the Qt modules and the libraries
              macdeployqt copies into the app): Homebrew's formula file at the
              exact revision that built the installed version, and every
              source, resource and patch it names that has a sha256, each
              checked against it (--homebrew-from-notice adds the package
              of every row in a dylib notice written from a Homebrew prefix);
  README.txt  what is where, and SHA256SUMS for every file.

The formula file comes from Homebrew's repository at the commit `brew info
--json=v2` records for the installed formula (tap_git_head); a formula whose
installed version is not the one that file describes fails the run. Python 3
standard library, plus `brew` for --homebrew.
"""
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.normpath(os.path.join(HERE, "..", ".."))
PINS = os.path.join(HERE, "lgpl-mpv-sources.tsv")
BUILD_FILES = (
    os.path.join(HERE, "build-lgpl-mpv.sh"),
    PINS,
    os.path.join(ROOT, "packaging", "scripts", "macos-bundle-dylibs.sh"),
)
# Build inputs only (libplacebo's git submodules): nothing of them ships
# (fast_float, header-only, is compiled into libplacebo).
BUILD_INPUTS = ("vulkan-headers", "jinja2", "markupsafe")
RAW = "https://raw.githubusercontent.com/Homebrew/homebrew-core/{rev}/{path}"


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def fetch(url, dest, want=None):
    """Download url to dest unless a file with the wanted sha256 is there."""
    if not (want and os.path.isfile(dest) and sha256(dest) == want):
        req = urllib.request.Request(url, headers={"User-Agent": "hypodj-third-party-source"})
        try:
            with urllib.request.urlopen(req, timeout=300) as r, open(dest + ".part", "wb") as f:
                shutil.copyfileobj(r, f)
        except (OSError, ValueError) as e:
            sys.exit(f"cannot fetch {url}: {e}")
        os.replace(dest + ".part", dest)
    got = sha256(dest)
    if want and got != want:
        sys.exit(f"{url}: sha256 {got}, expected {want}")
    return got


def archive_name(name, url):
    """As build-lgpl-mpv.sh names it: the URL's file name, prefixed with the
    package name when it does not start with it."""
    base = url.rstrip("/").split("/")[-1]
    return base if base.lower().startswith(name) else f"{name}-{base}"


def pins():
    with open(PINS, encoding="utf-8") as f:
        for line in f:
            if line.strip() and not line.startswith("#"):
                name, version, url, sha, licence = line.rstrip("\n").split("\t")
                yield name, version, url, sha, licence


def cargo_lock_crate(name):
    with open(os.path.join(ROOT, "Cargo.lock"), encoding="utf-8") as f:
        text = f.read()
    for block in text.split("[[package]]"):
        if re.search(rf'^name = "{re.escape(name)}"$', block, re.M):
            version = re.search(r'^version = "([^"]+)"$', block, re.M).group(1)
            checksum = re.search(r'^checksum = "([0-9a-f]+)"$', block, re.M)
            if not checksum:
                sys.exit(f"{name} has no registry checksum in Cargo.lock")
            return version, checksum.group(1)
    sys.exit(f"{name} is not in Cargo.lock")


def brew_json(formula):
    out = subprocess.run(["brew", "info", "--json=v2", formula], check=True,
                         capture_output=True, text=True).stdout
    return json.loads(out)["formulae"][0]


def formula_sources(rb):
    """What a formula file builds from, as (pairs, files, inline, unpinned):
    every url with its sha256 (the source, resources and remote patches;
    bottles have no url), every in-repo patch file (`file "Patches/..."`,
    a path in homebrew-core), whether it carries an inline patch (`patch
    :DATA` or `patch :p0, :DATA`, whose text follows `__END__` in the formula
    file itself, or a `patch <<~` heredoc), and every url with no sha256.
    livecheck and head blocks are skipped: they name where to look for
    updates or a git head, not a source of the installed version."""
    pairs, files, unpinned = [], [], []
    inline = False
    body = rb.split("\n__END__\n", 1)[0]
    lines = body.splitlines()
    skip = None
    for i, line in enumerate(lines):
        b = re.match(r'^(\s*)(livecheck|head) do\b', line)
        if b and skip is None:
            skip = b.group(1)
            continue
        if skip is not None:
            if re.match(rf'^{skip}end\b', line):
                skip = None
            continue
        if re.match(r'^\s*patch\b.*(:DATA\b|<<[~-]?[A-Z])', line):
            inline = True
            continue
        f = re.match(r'^\s*file "([^"]+)"', line)
        if f:
            files.append(f.group(1))
            continue
        m = re.match(r'^\s*url "([^"]+)"', line)
        if not m:
            continue
        sha = None
        for nxt in lines[i + 1:i + 6]:
            if re.match(r'^\s*url ', nxt):
                break
            sm = re.match(r'^\s*sha256 "([0-9a-f]{64})"', nxt)
            if sm:
                sha = sm.group(1)
                break
        if sha:
            pairs.append((m.group(1), sha))
        else:
            unpinned.append(m.group(1))
    if "\n__END__\n" in rb and not inline:
        inline = True
    return pairs, files, inline, unpinned


def main():
    argv, args, crates, formulae = sys.argv[1:], [], [], []
    while argv:
        a = argv.pop(0)
        if a == "--crate" and argv:
            crates.append(argv.pop(0))
        elif a == "--homebrew" and argv:
            formulae.append(argv.pop(0))
        elif a == "--homebrew-from-notice" and argv:
            with open(argv.pop(0), encoding="utf-8") as f:
                for line in f:
                    if re.match(r"^\S+\.(dylib|so(\.\d+)*)\s", line):
                        cols = re.split(r"\s{2,}", line.strip())
                        if len(cols) < 3 or cols[1] == "unknown":
                            sys.exit(f"notice row with no package: {line.strip()}")
                        formulae.append(cols[1].split()[0])
        else:
            args.append(a)
    if len(args) != 2:
        sys.exit(__doc__.split("\n\n")[1])
    out, dl = os.path.abspath(args[0]), os.path.abspath(args[1])
    formulae = sorted(set(formulae))
    os.makedirs(dl, exist_ok=True)
    top = os.path.basename(out)
    top = top[:-len(".tar")] if top.endswith(".tar") else top
    work = tempfile.mkdtemp()
    try:
        base = os.path.join(work, top)
        readme = [
            f"{top}",
            "",
            "The complete corresponding source of the third-party libraries HypoDJ's",
            "macOS packages ship that are under the GNU LGPL (and of the others built",
            "with them), with the scripts and flags that built them. HypoDJ's own",
            "source is at https://github.com/FamiliarTools/hypodj.",
            "",
            "upstream/ (built by build/build-lgpl-mpv.sh for the macOS tarballs):",
        ]
        os.makedirs(os.path.join(base, "upstream"))
        for name, version, url, sha, licence in pins():
            fname = archive_name(name, url)
            dest = os.path.join(dl, fname)
            fetch(url, dest, sha)
            shutil.copy2(dest, os.path.join(base, "upstream", fname))
            role = " (build input only, not shipped)" if name in BUILD_INPUTS else ""
            readme.append(f"  {fname}  {name} {version}, {licence}{role}, from {url}")
        readme += [
            "",
            "To rebuild them: build/build-lgpl-mpv.sh <prefix> upstream/ (macOS, with",
            "Xcode's command line tools, meson, ninja and pkg-config). The flags for",
            "each library are in that script. The macOS jobs of HypoDJ's",
            ".github/workflows/package.yml then bundle them with",
            "build/macos-bundle-dylibs.sh, which rewrites only their load paths and",
            "signs them ad hoc.",
            "",
            "build/:",
        ]
        os.makedirs(os.path.join(base, "build"))
        for f in BUILD_FILES:
            shutil.copy2(f, os.path.join(base, "build", os.path.basename(f)))
            readme.append(f"  {os.path.basename(f)}")
        if crates:
            readme += ["", "crates/ (Rust crates under the LGPL compiled into HypoDJ's binaries):"]
            os.makedirs(os.path.join(base, "crates"))
            for name in crates:
                version, checksum = cargo_lock_crate(name)
                fname = f"{name}-{version}.crate"
                url = f"https://static.crates.io/crates/{name}/{fname}"
                dest = os.path.join(dl, fname)
                fetch(url, dest, checksum)
                shutil.copy2(dest, os.path.join(base, "crates", fname))
                readme.append(f"  {fname}  from {url}")
        if formulae:
            readme += ["", "homebrew/ (built by Homebrew; each formula file is the one at the",
                       "revision that built the installed version, with every archive and",
                       "patch it names):"]
        for formula in formulae:
            info = brew_json(formula)
            installed = [i["version"] for i in info.get("installed", [])]
            stable = info["versions"]["stable"]
            rev, path = info.get("tap_git_head"), info.get("ruby_source_path")
            if not rev or not path:
                sys.exit(f"{formula}: brew info records no tap_git_head or ruby_source_path")
            # An installed version carries Homebrew's revision suffix (_1).
            if not any(v == stable or v.startswith(stable + "_") for v in installed):
                sys.exit(f"{formula}: installed {installed}, but the formula describes {stable}")
            fdir = os.path.join(base, "homebrew", f"{formula}-{stable}")
            os.makedirs(fdir)
            rb_path = os.path.join(fdir, os.path.basename(path))
            fetch(RAW.format(rev=rev, path=path), rb_path)
            with open(rb_path, encoding="utf-8") as f:
                rb = f.read()
            pairs, files, inline, unpinned = formula_sources(rb)
            if unpinned:
                sys.exit(f"{formula}: source with no sha256 in the formula, cannot be checked: "
                         + ", ".join(unpinned))
            main = (info.get("urls", {}).get("stable") or {})
            if main.get("checksum") and main["checksum"] not in [s for _, s in pairs]:
                sys.exit(f"{formula}: the formula file does not name the source brew info records")
            readme.append(f"  {formula}-{stable}/  {os.path.basename(path)} at homebrew-core {rev}"
                          f", licence {json.dumps(info.get('license'))}")
            for url, sha in pairs:
                name = url.rstrip("/").split("/")[-1].split("?")[0] or "source"
                dest = os.path.join(dl, f"{sha[:12]}-{name}")
                fetch(url, dest, sha)
                shutil.copy2(dest, os.path.join(fdir, name))
                readme.append(f"    {name}  from {url}")
            for rel in files:
                # In-repo patches live in homebrew-core at the same commit
                # as the formula; a fetch that fails ends the run.
                if ".." in rel.split("/") or rel.startswith("/"):
                    sys.exit(f"{formula}: patch path outside the repository: {rel}")
                dest = os.path.join(fdir, "patches", *rel.split("/"))
                os.makedirs(os.path.dirname(dest), exist_ok=True)
                fetch(RAW.format(rev=rev, path=rel), dest)
                readme.append(f"    patches/{rel}  from homebrew-core {rev}")
            if inline:
                readme.append(f"    (inline patch: in {os.path.basename(path)} itself)")
        sums = []
        for dirpath, _, files in os.walk(base):
            for n in sorted(files):
                p = os.path.join(dirpath, n)
                sums.append(f"{sha256(p)}  {os.path.relpath(p, base)}")
        with open(os.path.join(base, "SHA256SUMS"), "w", encoding="utf-8") as f:
            f.write("\n".join(sorted(sums, key=lambda x: x.split("  ", 1)[1])) + "\n")
        readme += ["", "SHA256SUMS lists every file here.", ""]
        with open(os.path.join(base, "README.txt"), "w", encoding="utf-8") as f:
            f.write("\n".join(readme))
        with tarfile.open(out, "w", format=tarfile.PAX_FORMAT) as tar:
            tar.add(base, arcname=top)
        print("\n".join(readme))
        print(f"wrote {out} ({os.path.getsize(out)} bytes)")
    finally:
        shutil.rmtree(work)


if __name__ == "__main__":
    main()
