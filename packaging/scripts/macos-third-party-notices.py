#!/usr/bin/env python3
"""Familiar Tools packaging: list the bundled dylibs and their licences.

    macos-third-party-notices.py <stage-dir> <lib-prefix> [--note <file> --version <ver>]
        [--libdir <shown path>]

Writes <stage-dir>/THIRD-PARTY-NOTICES.txt from what is actually in
<stage-dir>/lib (run it after macos-bundle-dylibs.sh, before the prefix the
libraries came from is removed). Each dylib is traced back to the package that
shipped it and that package's declared licence:

  - a conda prefix (<lib-prefix>/conda-meta exists): the package records in
    conda-meta, which carry the conda-forge licence field;
  - a prefix built from source by a script that records what it built
    (<lib-prefix>/share/hypodj-lgpl/manifest.tsv, written by
    build-lgpl-mpv.sh): the package, version, licence and source archive of
    each library it installed;
  - otherwise a Homebrew prefix: the keg under <lib-prefix>/Cellar that holds
    the file, and the formula licence from `brew info --json=v2 --installed`.

A source file counts only if its Mach-O LC_UUID equals the bundled copy's
(install_name_tool and codesign leave the UUID alone), so the package and
version named are those of the very file that was bundled, not a namesake.
Homebrew candidates are tried in the order dyld would see them: the realpath
of <lib-prefix>/lib/<name>, then <lib-prefix>/opt/<formula>, then the Cellar.

If the bundle has an FFmpeg library, its build configuration string (the one
`ffmpeg -buildconf` prints) is read from the bundled file and copied in, so
GPL and codec choices are visible, and the licence those flags select (the
rule in FFmpeg's LICENSE.md) is printed next to the declared one wherever the
two differ: a package's metadata can understate it. --note appends a text
file (how to replace a library, where the source is), with @VERSION@ set to
--version and @LIBDIR@ to --libdir (default "lib/"). Exits 1, after writing the file, if any
dylib has no package or no licence; those are listed as "unknown".
Product-agnostic: it knows nothing about HypoDJ. Python 3 standard library.
"""
import glob
import json
import os
import re
import struct
import subprocess
import sys

LC_UUID = 0x1B


def macho_uuid(path):
    """LC_UUID of a thin 64-bit Mach-O file, or None."""
    try:
        with open(path, "rb") as f:
            data = f.read()
    except OSError:
        return None
    if len(data) < 32 or struct.unpack_from("<I", data, 0)[0] != 0xFEEDFACF:
        return None
    ncmds = struct.unpack_from("<I", data, 16)[0]
    off = 32
    for _ in range(ncmds):
        if off + 8 > len(data):
            return None
        cmd, size = struct.unpack_from("<II", data, off)
        if cmd == LC_UUID:
            return data[off + 8:off + 24]
        if size == 0:
            return None
        off += size
    return None


def spdx(lic):
    """Render a Homebrew licence value (string, list or any_of/all_of dict)."""
    if lic is None:
        return ""
    if isinstance(lic, str):
        return lic
    if isinstance(lic, list):
        return " AND ".join(spdx(x) for x in lic)
    if isinstance(lic, dict):
        for key, op in (("any_of", " OR "), ("all_of", " AND ")):
            if key in lic:
                parts = [spdx(x) for x in lic[key]]
                return "(" + op.join(p for p in parts if p) + ")"
        return " AND ".join(
            f"{k} WITH {v['with']}" if isinstance(v, dict) and "with" in v else f"{k} {spdx(v)}"
            for k, v in lic.items())
    return str(lic)


def conda_owners(prefix, libdir, names):
    by_name = {}
    for meta in glob.glob(os.path.join(prefix, "conda-meta", "*.json")):
        with open(meta) as f:
            rec = json.load(f)
        pkg = {
            "package": rec.get("name", "?"),
            "version": rec.get("version", "?"),
            "build": rec.get("build", ""),
            "channel": rec.get("channel", ""),
            "licence": rec.get("license") or "",
            "source": "conda-forge package record (conda-meta)",
        }
        for path in rec.get("files", []):
            by_name.setdefault(os.path.basename(path), []).append((path, pkg))
    owners = {}
    for name in names:
        want = macho_uuid(os.path.join(libdir, name))
        for path, pkg in by_name.get(name, []):
            if want is not None and macho_uuid(os.path.join(prefix, path)) == want:
                owners[name] = pkg
                break
    return owners


def brew_owners(prefix, libdir, names):
    info = json.loads(subprocess.run(
        ["brew", "info", "--json=v2", "--installed"],
        check=True, capture_output=True, text=True).stdout)
    lic = {f["name"]: spdx(f.get("license")) for f in info.get("formulae", [])}
    cellar = os.path.realpath(os.path.join(prefix, "Cellar"))
    owners = {}
    for name in names:
        want = macho_uuid(os.path.join(libdir, name))
        hits = sorted(glob.glob(os.path.join(cellar, "*", "*", "lib", "**", name),
                                recursive=True))
        opt = [os.path.realpath(os.path.join(prefix, "opt", h.split(os.sep)[-1]))
               for h in sorted({os.path.relpath(h, cellar).split(os.sep)[0] for h in hits})]
        linked = os.path.realpath(os.path.join(prefix, "lib", name))
        candidates = [linked] + [h for o in opt for h in hits if h.startswith(o + os.sep)] + hits
        found = next((os.path.realpath(c) for c in candidates
                      if want is not None and os.path.realpath(c).startswith(cellar + os.sep)
                      and macho_uuid(c) == want), None)
        if found is None:
            continue
        rel = os.path.relpath(found, cellar).split(os.sep)
        formula, version = rel[0], rel[1]
        owners[name] = {
            "package": formula,
            "version": version,
            "build": "",
            "channel": "homebrew/core",
            "licence": lic.get(formula, ""),
            "source": "Homebrew formula licence (brew info --json=v2)",
        }
    return owners


OWN_MANIFEST = os.path.join("share", "hypodj-lgpl", "manifest.tsv")


def own_owners(prefix, libdir, names):
    """Libraries a source build recorded in its manifest, matched by name and
    by the LC_UUID of the installed file."""
    by_name = {}
    with open(os.path.join(prefix, OWN_MANIFEST), encoding="utf-8") as f:
        for line in f:
            if line.startswith("#") or not line.strip():
                continue
            lib, package, version, licence, url, _sha = line.rstrip("\n").split("\t")
            by_name[lib] = {
                "package": package,
                "version": version,
                "build": "",
                "channel": "",
                "licence": licence,
                "source": f"{package} {version}: {url}",
            }
    owners = {}
    for name in names:
        want = macho_uuid(os.path.join(libdir, name))
        o = by_name.get(name)
        if o and want is not None and macho_uuid(os.path.realpath(os.path.join(prefix, "lib", name))) == want:
            owners[name] = o
    return owners


def ffmpeg_config(libdir, names):
    for name in sorted(names):
        if not re.match(r"libav(util|codec)\.", name):
            continue
        with open(os.path.join(libdir, name), "rb") as f:
            data = f.read()
        # The whole NUL-terminated string that holds --prefix=, so a flag
        # before --prefix (--enable-gpl, say) is read too.
        i = data.find(b"--prefix=")
        if i >= 0:
            start = data.rfind(b"\0", 0, i) + 1
            end = data.find(b"\0", i)
            return name, data[start:end if end >= 0 else len(data)].decode("utf-8", "replace").strip()
    return None, None


FFMPEG_LIB = re.compile(r"lib(avcodec|avdevice|avfilter|avformat|avutil|swresample|swscale|postproc)\.")


def ffmpeg_effective(conf):
    """The licence FFmpeg's configure flags select, per FFmpeg's LICENSE.md."""
    flags = set(conf.split())
    if "--enable-nonfree" in flags:
        return "nonfree (not redistributable)"
    if "--enable-gpl" in flags:
        return "GPL-3.0-or-later" if "--enable-version3" in flags else "GPL-2.0-or-later"
    return "LGPL-3.0-or-later" if "--enable-version3" in flags else "LGPL-2.1-or-later"


def main():
    argv, args, note, version, shown_libdir = sys.argv[1:], [], None, None, "lib/"
    while argv:
        a = argv.pop(0)
        if a == "--note" and argv:
            note = argv.pop(0)
        elif a == "--version" and argv:
            version = argv.pop(0)
        elif a == "--libdir" and argv:
            shown_libdir = argv.pop(0)
        else:
            args.append(a)
    if len(args) != 2 or (note is None) != (version is None):
        sys.exit("usage: macos-third-party-notices.py <stage-dir> <lib-prefix> "
                 "[--note <file> --version <ver>] [--libdir <shown path>]")
    stage, prefix = args[0], args[1].rstrip("/")
    libdir = os.path.join(stage, "lib")
    names = sorted(n for n in os.listdir(libdir) if n.endswith(".dylib")) \
        if os.path.isdir(libdir) else []
    if not names:
        sys.exit(f"no dylibs in {libdir}")

    own = os.path.isfile(os.path.join(prefix, OWN_MANIFEST))
    if own:
        owners, origin = own_owners(prefix, libdir, names), "own"
    elif os.path.isdir(os.path.join(prefix, "conda-meta")):
        owners, origin = conda_owners(prefix, libdir, names), "conda-forge"
    else:
        owners, origin = brew_owners(prefix, libdir, names), "Homebrew"

    lib, conf = ffmpeg_config(libdir, names)
    effective = ffmpeg_effective(conf) if conf else None

    rows, unknown = [], []
    for name in names:
        o = owners.get(name)
        if o is None or not o["licence"].strip():
            unknown.append(name)
        pkg = f"{o['package']} {o['version']}" + (f" ({o['build']})" if o and o["build"] else "") \
            if o else "unknown"
        declared = (o["licence"].strip() if o else "") or "unknown"
        shown = declared
        if effective and FFMPEG_LIB.match(name) and effective != declared:
            shown = f"{declared} (declared); {effective} (from its build flags)"
        rows.append((name, pkg, shown))

    w1 = max(len(r[0]) for r in rows)
    w2 = max(len(r[1]) for r in rows)
    if own:
        intro = [
            f"These {len(names)} dynamic libraries were built for this package from the",
            "unmodified upstream source releases below, by the build script and flags in",
            "the third-party source archive; the bundling step changes only their load",
            "paths and code signatures. Each licence below is the one this package uses",
            "the library under (for FFmpeg, also the one its build flags select, where",
            "that differs):",
        ]
    else:
        intro = [
            f"These {len(names)} dynamic libraries are copied into this package unmodified",
            "(only their load paths and code signatures are changed). They came from",
            f"{origin}; each licence below is the one the shipping package declares",
            "(for FFmpeg, also the one its build flags select, where that differs):",
        ]
    out = ["Third-party libraries bundled in lib/", ""] + intro + [""]
    out += sorted({f"  {o['source']}" for o in owners.values() if o})
    out += ["", f"{'Library':<{w1}}  {'Package':<{w2}}  Licence (as declared)",
            f"{'-' * w1}  {'-' * w2}  {'-' * 21}"]
    out += [f"{a:<{w1}}  {b:<{w2}}  {c}" for a, b, c in rows]
    if conf:
        out += ["", f"FFmpeg build configuration (read from lib/{lib}):", "", f"  {conf}",
                "", "GPL build (--enable-gpl): " + ("yes" if "--enable-gpl" in conf.split() else "no"),
                f"Effective FFmpeg licence (from these flags): {effective}"]
    out += ["", "This file names each licence; it does not reproduce the licence texts.", ""]
    if note:
        with open(note, encoding="utf-8") as f:
            text = f.read().replace("@VERSION@", version).replace("@LIBDIR@", shown_libdir)
        out += [text.rstrip("\n"), ""]

    path = os.path.join(stage, "THIRD-PARTY-NOTICES.txt")
    with open(path, "w") as f:
        f.write("\n".join(out))
    print("\n".join(out))
    if unknown:
        sys.exit("no licence found for: " + ", ".join(unknown))
    print(f"wrote {path}")


if __name__ == "__main__":
    main()
