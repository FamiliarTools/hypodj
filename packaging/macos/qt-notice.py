#!/usr/bin/env python3
"""Write the Qt licence notice into a macdeployqt'd app bundle.

    qt-notice.py <App.app> [<qt-version>] [--homebrew] [--qt-prefix <keg> ...]
        [--non-qt-out <file>] [--note <file> --app-version <ver>]

Lists the Qt frameworks, plugins and QML modules macdeployqt copied into the
bundle, states the terms they are used under (LGPL-3.0, linked dynamically,
replaceable inside the bundle), says which package built them (with
--homebrew: Homebrew, with links to its qtbase and qtdeclarative formulae,
where the upstream archive and any patches Homebrew applies are visible),
says where the upstream Qt source is, and appends the LGPL-3.0 text (which includes the GPL-3.0 text it
supplements) from packaging/licences/. Writes
<App.app>/Contents/Resources/QT-NOTICE.txt. The exact Qt version (x.y.z) is
read from QtCore.framework's Info.plist in the bundle; if that holds only
x.y, the version the build's qmake reports (the argument) is used when it
agrees with it. The source archive URL is built from that version with the
pattern ARCHIVE_URL. --note appends a text file (how to replace a library, where the source is)
before the licence text, with @VERSION@ set to --app-version and @LIBDIR@ to
"Contents/Frameworks/". Exits 1 if the bundle holds no Qt or no exact version
can be established.
Python 3 standard library.
"""
import os
import plistlib
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
# Homebrew's formulae for the Qt modules djq bundles (qtbase: the frameworks
# and plugins; qtdeclarative: QML). Each names the upstream source archive it
# builds and the patches Homebrew applies; its git history has the revision
# for any one version.
HOMEBREW_FORMULAE = (
    "https://github.com/Homebrew/homebrew-core/blob/main/Formula/q/qtbase.rb",
    "https://github.com/Homebrew/homebrew-core/blob/main/Formula/q/qtdeclarative.rb",
)
# The Qt Project's single source archive for one exact release.
ARCHIVE_URL = "https://download.qt.io/archive/qt/{series}/{version}/single/qt-everywhere-src-{version}.tar.xz"
EXACT = re.compile(r"^\d+\.\d+\.\d+$")


def archive_url(version):
    return ARCHIVE_URL.format(series=".".join(version.split(".")[:2]), version=version)
LGPL = os.path.join(HERE, "..", "licences", "LGPL-3.0-only.txt")


def keg_index(prefixes):
    """Relative paths and base names of every file in the Qt kegs."""
    tails, names = set(), set()
    for root in prefixes:
        for dirpath, _, files in os.walk(root):
            for n in files:
                rel = os.path.relpath(os.path.join(dirpath, n), root).replace(os.sep, "/")
                tails.add(rel)
                names.add(n)
    return tails, names


def qt_library_files(contents, prefixes):
    """The Qt shared library files in the bundle, relative to Contents/, and
    the other libraries under PlugIns and Resources/qml. A Qt*.framework
    binary is Qt by name (and, with kegs given, only if a framework of that
    name is in one); a plugin or QML library is Qt only if the Qt kegs
    (--qt-prefix, Homebrew's qtbase and qtdeclarative) hold a file with the
    same path tail or the same name. Anything else is not Qt: it is
    returned in the second list, for the bundle's dylib notice, where it is
    judged like any other bundled library."""
    tails, names = keg_index(prefixes)
    qt, other = [], []
    for dirpath, _, files in os.walk(contents):
        rel_dir = os.path.relpath(dirpath, contents).replace(os.sep, "/")
        for n in files:
            p = os.path.join(dirpath, n)
            if os.path.islink(p):
                continue
            rel = f"{rel_dir}/{n}" if rel_dir != "." else n
            parts = rel.split("/")
            if any(x == n + ".framework" and x.startswith("Qt") for x in parts):
                if not prefixes or any(t.startswith(f"lib/{n}.framework/") for t in tails):
                    qt.append(rel)
                else:
                    other.append(rel)
                continue
            if (rel.startswith("PlugIns/") or rel.startswith("Resources/qml/")) and n.endswith(".dylib"):
                inner = rel.split("/", 2)[2] if rel.startswith("Resources/qml/") else rel.split("/", 1)[1]
                if any(t.endswith("/" + inner) for t in tails) or n in names:
                    qt.append(rel)
                else:
                    other.append(rel)
    return sorted(qt), sorted(other)


def qt_version(frameworks):
    for name in ("QtCore.framework",):
        for rel in ("Resources/Info.plist", "Versions/A/Resources/Info.plist",
                    "Versions/Current/Resources/Info.plist"):
            p = os.path.join(frameworks, name, rel)
            if os.path.isfile(p):
                with open(p, "rb") as f:
                    info = plistlib.load(f)
                for key in ("CFBundleShortVersionString", "CFBundleVersion"):
                    if info.get(key):
                        return str(info[key])
    return ""


def main():
    argv, args, prefixes, non_qt_out, homebrew = sys.argv[1:], [], [], None, False
    note, app_version = None, None
    while argv:
        a = argv.pop(0)
        if a == "--homebrew":
            homebrew = True
        elif a == "--qt-prefix" and argv:
            prefixes.append(argv.pop(0))
        elif a == "--non-qt-out" and argv:
            non_qt_out = argv.pop(0)
        elif a == "--note" and argv:
            note = argv.pop(0)
        elif a == "--app-version" and argv:
            app_version = argv.pop(0)
        else:
            args.append(a)
    if len(args) not in (1, 2) or (note is None) != (app_version is None):
        sys.exit("usage: qt-notice.py <App.app> [<qt-version>] [--homebrew] "
                 "[--qt-prefix <keg> ...] [--non-qt-out <file>] [--note <file> --app-version <ver>]")
    app = args[0]
    contents = os.path.join(app, "Contents")
    frameworks_dir = os.path.join(contents, "Frameworks")
    frameworks = sorted(n[:-len(".framework")] for n in os.listdir(frameworks_dir)
                        if n.startswith("Qt") and n.endswith(".framework")) \
        if os.path.isdir(frameworks_dir) else []
    if not frameworks:
        sys.exit(f"no Qt frameworks in {frameworks_dir}")
    bundled = qt_version(frameworks_dir)
    built = args[1].strip() if len(args) == 2 else ""
    if EXACT.match(bundled):
        version, source = bundled, "QtCore.framework Info.plist in this bundle"
    elif EXACT.match(built) and (not bundled or built.startswith(bundled + ".")):
        version, source = built, "qmake of the build" + (f", matching the bundle's {bundled}"
                                                         if bundled else "")
    else:
        sys.exit(f"no exact Qt version: bundle says {bundled!r}, qmake says {built!r}")
    qt_files, non_qt = qt_library_files(contents, prefixes)
    # Only plugins identified as Qt (qt_library_files) are listed as Qt plugins.
    plugins = [f[len("PlugIns/"):] for f in qt_files if f.startswith("PlugIns/")]
    qml = []
    for base in (os.path.join(contents, "Resources", "qml"), os.path.join(contents, "PlugIns", "quick")):
        for dirpath, _, files in os.walk(base):
            if "qmldir" in files:
                qml.append(os.path.relpath(dirpath, base).replace(os.sep, "."))
    series = ".".join(version.split(".")[:2])
    with open(LGPL, encoding="utf-8") as f:
        lgpl = f.read().strip()
    out = [
        "Qt in this application",
        "",
        f"Qt version: {version} (read from {source})",
        f"Qt source archive: {archive_url(version)}",
        "",
        f"This application uses the Qt framework, version {version}, from The Qt Company",
        "and the Qt Project. Qt is available under the GNU Lesser General Public",
        "License version 3 (LGPL-3.0), the GNU General Public License (GPL) or a",
        "commercial licence. HypoDJ uses Qt under the terms of the LGPL-3.0, whose",
        "full text (with the GPL-3.0 text it supplements) follows below.",
        "",
    ]
    if homebrew:
        out += [
            f"Where these libraries come from: they were built by Homebrew from Qt {version}.",
            "Homebrew's formulae for the modules in this bundle name the upstream source",
            "archive they build and any patches Homebrew applies (their history in that",
            "repository has the revision for each version):",
        ]
        out += [f"  {u}" for u in HOMEBREW_FORMULAE]
    else:
        out += ["Where these libraries come from: the build that made this bundle did not",
                "record which package supplied Qt."]
    out += [
        "",
        "macdeployqt copied them into this bundle and rewrote only their install",
        "names and library search paths (install_name_tool); the bundle is then",
        "signed, which replaces their code signatures. They are dynamically linked",
        "shared libraries (frameworks and",
        "plugins) under Contents/Frameworks, Contents/PlugIns and Contents/Resources/qml,",
        "so you may replace them with your own build of the same Qt version or a",
        "compatible one.",
        "",
        "Corresponding source: the Qt Project's upstream source archive for exactly",
        "this version is",
        f"  {archive_url(version)}",
        f"(the per-module archives are in https://download.qt.io/archive/qt/{series}/{version}/submodules/),",
        f"and the same source is at https://code.qt.io/ under the tag v{version}.",
        "The application's own source is public at https://github.com/FamiliarTools/hypodj.",
        "",
        "Qt frameworks in this bundle:",
    ]
    out += [f"  {n}" for n in frameworks]
    out += ["", "Qt plugins in this bundle:"]
    out += [f"  {n}" for n in sorted(plugins)] or ["  (none)"]
    out += ["", "QML modules in this bundle:"]
    out += [f"  {n}" for n in sorted(set(qml))] or ["  (none)"]
    out += ["", "Qt library files in this bundle (paths under Contents/):"]
    out += [f"  {n}" for n in qt_files] or ["  (none)"]
    if non_qt_out:
        with open(non_qt_out, "w", encoding="utf-8") as f:
            f.write("".join(n + "\n" for n in non_qt))
    if note:
        with open(note, encoding="utf-8") as f:
            text = f.read().replace("@VERSION@", app_version).replace("@LIBDIR@", "Contents/Frameworks/")
        out += ["", text.rstrip("\n")]
    out += ["", "=" * 72, "", lgpl, ""]
    path = os.path.join(contents, "Resources", "QT-NOTICE.txt")
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write("\n".join(out))
    print(f"wrote {path}: Qt {version}, {len(frameworks)} frameworks, "
          f"{len(plugins)} plugins, {len(set(qml))} QML modules")


if __name__ == "__main__":
    main()
