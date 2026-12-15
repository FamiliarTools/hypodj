#!/usr/bin/env python3
"""Familiar Tools packaging: list the bundled dylibs and their licences.

    macos-third-party-notices.py <stage-dir> <lib-prefix>

Writes <stage-dir>/THIRD-PARTY-NOTICES.txt from what is actually in
<stage-dir>/lib (run it after macos-bundle-dylibs.sh, before the prefix the
libraries came from is removed). Each dylib is traced back to the package that
shipped it and that package's declared licence:

  - a conda prefix (<lib-prefix>/conda-meta exists): the package records in
    conda-meta, which carry the conda-forge licence field;
  - otherwise a Homebrew prefix: the keg under <lib-prefix>/Cellar that holds
    the file, and the formula licence from `brew info --json=v2 --installed`.

If the bundle has an FFmpeg library, its build configuration string (the one
`ffmpeg -buildconf` prints) is read from the bundled file and copied in, so
GPL and codec choices are visible. Exits 1, after writing the file, if any
dylib has no package or no licence; those are listed as "unknown".
Product-agnostic: it knows nothing about HypoDJ. Python 3 standard library.
"""
import glob
import json
import os
import re
import subprocess
import sys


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


def conda_owners(prefix):
    owners = {}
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
            owners.setdefault(os.path.basename(path), pkg)
    return owners


def brew_owners(prefix, names):
    info = json.loads(subprocess.run(
        ["brew", "info", "--json=v2", "--installed"],
        check=True, capture_output=True, text=True).stdout)
    lic = {f["name"]: spdx(f.get("license")) for f in info.get("formulae", [])}
    owners = {}
    for name in names:
        hits = sorted(glob.glob(os.path.join(prefix, "Cellar", "*", "*", "lib", "**", name),
                            recursive=True))
        if not hits:
            continue
        rel = os.path.relpath(hits[0], os.path.join(prefix, "Cellar")).split(os.sep)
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


def ffmpeg_config(libdir, names):
    for name in sorted(names):
        if not re.match(r"libav(util|codec)\.", name):
            continue
        with open(os.path.join(libdir, name), "rb") as f:
            data = f.read()
        m = re.search(rb"--prefix=[^\0]*", data)
        if m:
            return name, m.group(0).decode("utf-8", "replace")
    return None, None


def main():
    if len(sys.argv) != 3:
        sys.exit("usage: macos-third-party-notices.py <stage-dir> <lib-prefix>")
    stage, prefix = sys.argv[1], sys.argv[2].rstrip("/")
    libdir = os.path.join(stage, "lib")
    names = sorted(n for n in os.listdir(libdir) if n.endswith(".dylib")) \
        if os.path.isdir(libdir) else []
    if not names:
        sys.exit(f"no dylibs in {libdir}")

    if os.path.isdir(os.path.join(prefix, "conda-meta")):
        owners, origin = conda_owners(prefix), "conda-forge"
    else:
        owners, origin = brew_owners(prefix, names), "Homebrew"

    rows, unknown = [], []
    for name in names:
        o = owners.get(name)
        if o is None or not o["licence"].strip():
            unknown.append(name)
        pkg = f"{o['package']} {o['version']}" + (f" ({o['build']})" if o and o["build"] else "") \
            if o else "unknown"
        rows.append((name, pkg, (o["licence"].strip() if o else "") or "unknown"))

    w1 = max(len(r[0]) for r in rows)
    w2 = max(len(r[1]) for r in rows)
    out = [
        "Third-party libraries bundled in lib/",
        "",
        f"These {len(names)} dynamic libraries are copied into this package unmodified",
        f"(only their load paths are rewritten). They came from {origin}; each",
        "licence below is the one the shipping package declares:",
        "",
    ]
    out += sorted({f"  {o['source']}" for o in owners.values() if o})
    out += ["", f"{'Library':<{w1}}  {'Package':<{w2}}  Licence (SPDX)",
            f"{'-' * w1}  {'-' * w2}  {'-' * 14}"]
    out += [f"{a:<{w1}}  {b:<{w2}}  {c}" for a, b, c in rows]
    lib, conf = ffmpeg_config(libdir, names)
    if conf:
        out += ["", f"FFmpeg build configuration (read from lib/{lib}):", "", f"  {conf}",
                "", "GPL build (--enable-gpl): " + ("yes" if "--enable-gpl" in conf else "no")]
    out += ["", "This file names each licence; it does not reproduce the licence texts.", ""]

    path = os.path.join(stage, "THIRD-PARTY-NOTICES.txt")
    with open(path, "w") as f:
        f.write("\n".join(out))
    print("\n".join(out))
    if unknown:
        sys.exit("no licence found for: " + ", ".join(unknown))
    print(f"wrote {path}")


if __name__ == "__main__":
    main()
