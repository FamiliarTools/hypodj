#!/usr/bin/env python3
"""Write the Qt licence notice into a macdeployqt'd app bundle.

    qt-notice.py <App.app> [<qt-version>]

Lists the Qt frameworks, plugins and QML modules macdeployqt copied into the
bundle, states the terms they are used under (LGPL-3.0, unmodified, linked
dynamically, replaceable inside the bundle), says where the corresponding Qt
source is, and appends the LGPL-3.0 text (which includes the GPL-3.0 text it
supplements) from packaging/licences/. Writes
<App.app>/Contents/Resources/QT-NOTICE.txt. The exact Qt version (x.y.z) is
read from QtCore.framework's Info.plist in the bundle; if that holds only
x.y, the version the build's qmake reports (the argument) is used when it
agrees with it. The source archive URL is built from that version with the
pattern ARCHIVE_URL. Exits 1 if the bundle holds no Qt or no exact version
can be established.
Python 3 standard library.
"""
import os
import plistlib
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
# The Qt Project's single source archive for one exact release.
ARCHIVE_URL = "https://download.qt.io/archive/qt/{series}/{version}/single/qt-everywhere-src-{version}.tar.xz"
EXACT = re.compile(r"^\d+\.\d+\.\d+$")


def archive_url(version):
    return ARCHIVE_URL.format(series=".".join(version.split(".")[:2]), version=version)
LGPL = os.path.join(HERE, "..", "licences", "LGPL-3.0-only.txt")


def qt_library_files(contents):
    """Every Qt shared library file in the bundle, relative to Contents/: the
    binary of each Qt*.framework, and the .dylib files under PlugIns and
    Resources/qml (plugins and QML module plugins)."""
    out = []
    for dirpath, _, files in os.walk(contents):
        rel_dir = os.path.relpath(dirpath, contents).replace(os.sep, "/")
        for n in files:
            p = os.path.join(dirpath, n)
            if os.path.islink(p):
                continue
            rel = f"{rel_dir}/{n}" if rel_dir != "." else n
            parts = rel.split("/")
            in_qt_fw = any(x == n + ".framework" and x.startswith("Qt") for x in parts)
            plugin = (rel.startswith("PlugIns/") or rel.startswith("Resources/qml/")) \
                and n.endswith(".dylib")
            if in_qt_fw or plugin:
                out.append(rel)
    return sorted(out)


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
    if len(sys.argv) not in (2, 3):
        sys.exit("usage: qt-notice.py <App.app> [<qt-version>]")
    app = sys.argv[1]
    contents = os.path.join(app, "Contents")
    frameworks_dir = os.path.join(contents, "Frameworks")
    frameworks = sorted(n[:-len(".framework")] for n in os.listdir(frameworks_dir)
                        if n.startswith("Qt") and n.endswith(".framework")) \
        if os.path.isdir(frameworks_dir) else []
    if not frameworks:
        sys.exit(f"no Qt frameworks in {frameworks_dir}")
    bundled = qt_version(frameworks_dir)
    built = sys.argv[2].strip() if len(sys.argv) == 3 else ""
    if EXACT.match(bundled):
        version, source = bundled, "QtCore.framework Info.plist in this bundle"
    elif EXACT.match(built) and (not bundled or built.startswith(bundled + ".")):
        version, source = built, "qmake of the build" + (f", matching the bundle's {bundled}"
                                                         if bundled else "")
    else:
        sys.exit(f"no exact Qt version: bundle says {bundled!r}, qmake says {built!r}")
    plugins = []
    pdir = os.path.join(contents, "PlugIns")
    for dirpath, _, files in os.walk(pdir):
        for n in files:
            if n.endswith(".dylib"):
                plugins.append(os.path.relpath(os.path.join(dirpath, n), pdir))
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
        "The Qt source is unmodified: these are the Qt Project's libraries as",
        "built by the package that supplied them. macdeployqt copied them into",
        "this bundle and rewrote only their install names and library search paths",
        "(install_name_tool); the bundle is then signed, which replaces their code",
        "signatures. They are dynamically linked shared libraries (frameworks and",
        "plugins) under Contents/Frameworks, Contents/PlugIns and Contents/Resources/qml,",
        "so you may replace them with your own build of the same Qt version or a",
        "compatible one.",
        "",
        "Corresponding source: the complete Qt source code for exactly this version",
        "is the Qt Project's source archive",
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
    out += [f"  {n}" for n in qt_library_files(contents)] or ["  (none)"]
    out += ["", "=" * 72, "", lgpl, ""]
    path = os.path.join(contents, "Resources", "QT-NOTICE.txt")
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write("\n".join(out))
    print(f"wrote {path}: Qt {version}, {len(frameworks)} frameworks, "
          f"{len(plugins)} plugins, {len(set(qml))} QML modules")


if __name__ == "__main__":
    main()
