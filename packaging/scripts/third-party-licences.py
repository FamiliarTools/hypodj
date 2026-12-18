#!/usr/bin/env python3
"""Familiar Tools packaging: Rust crate licences, and the paid-bundle check.

    third-party-licences.py generate --bin <name> [--bin <name> ...]
        [--target <triple>] [--manifest-path Cargo.toml]
        [--exceptions <file>] [--cargo-arg <arg> ...] <out-file>

    third-party-licences.py check [--exceptions <file>] [--deps <file> ...]
        [--closure <file>] [--non-paid <reason>] <dir | .tar.gz | .tar>

`generate` writes the licence notice for every third-party crate compiled into
the named binaries: name, version, licence (SPDX, as the crate declares it),
source, and the text of every licence file the published crate carries. The
crate set is `cargo tree -e normal` for the packages that own those binaries,
on that target, so build and dev dependencies are out and every crate a
shipped binary links is in. The product's own workspace crates are left out
(its own LICENSE covers them). Licence details and files come from
`cargo metadata`, which points into the registry or vendor directory, so it
runs offline (the Nix sandbox, a `cargo fetch`ed AUR build) once the sources
are there. The output is sorted and carries no timestamp or local path, so two
runs on the same lock give the same file. It exits 1, after writing the file,
if any crate's licence is missing or not allowed by the crate rule below.

`check` is the paid-bundle check. It inspects what an artefact ships AND what
it reaches at run time, and exits 1 on any of these.

What ships:
  - model weights by file type (.pb .onnx .h5 .tflite .gguf .safetensors
    and the like), or any file named after the MTG Essentia models
    (CC BY-NC-SA 4.0);
  - model weights by CONTENT, whatever the name (see sniff_model):
    safetensors (8-byte little-endian header length, then a JSON header
    with "dtype" or "__metadata__"), GGUF (magic "GGUF"), PyTorch (a zip
    holding data.pkl, or the legacy pickle with torch's magic number), ONNX
    (a ModelProto: ir_version as field 1 varint, then producer_name as
    field 2 string, or the "ai.onnx" domain marker near the start) and
    TensorFlow GraphDef .pb graphs (a NodeDef whose op is Const,
    Placeholder or VarHandleOp in the first bytes), and, by magic number
    at any size, NumPy .npy (\\x93NUMPY), HDF5 or Keras weights
    (\\x89HDF\\r\\n\\x1a\\n) and TensorFlow Lite (TFL3 at offset 4);
  - any file of SUSPICIOUS_BYTES (16 MiB) or more that is neither a known
    executable or library format nor mostly text: an unrecognised blob
    that big has no business in a CLI bundle;
  - Qt frameworks without QT-NOTICE.txt (the Qt modules, the LGPL-3.0 terms
    and text, and where the Qt source is), or a notice that misses a
    framework the bundle carries, an exact `Qt version: x.y.z` line, or the
    `Qt source archive:` URL of exactly that version (QT_ARCHIVE_URL);
  - AGPL or Creative Commons NonCommercial licence text in ANY shipped
    text file (LICENCE_TEXT_MARKERS: the AGPL title in capitals, the
    "Attribution-NonCommercial" legal-code title), and in licence-named
    files (LICENSE*, COPYING*, NOTICE*) also the short forms such as
    "CC BY-NC";
  - no THIRD-PARTY-CRATES.txt, or one listing a crate outside the crate rule;
  - a bundled library in THIRD-PARTY-NOTICES.txt (the macOS dylib notice)
    that is AGPL, non-commercial, nonfree or of unknown licence, or whose
    declared licence cannot be met without GPL and that is not named by a
    PENDING exception (below).

What it reaches at run time (the runtime findings):
  - Essentia, its extractor, the AGPL local GPU inference daemon (ADR 0003)
    or hypodj-mir (which runs the Essentia extractor) by file name;
  - a script, wrapper, service, plist, desktop or package-metadata file that
    names one of them (a PATH entry, an Exec line, a dependency);
  - a binary that carries one of their executable names;
  - a runtime dependency that is one of them, or is AGPL, non-commercial or
    nonfree, or whose licence is unknown: the package's own dependency
    records (.PKGINFO of an Arch package, INSTALL_RECEIPT.json of a
    Homebrew keg, with licences read from pacman or brew when present),
    `--deps` files (name<TAB>licence<TAB>via) and a `--closure` file (one
    store path per line, optionally <TAB>licence, e.g. a Nix closure).

ONE RULE FOR RUNTIME LICENCES (runtime_licence_problem): forbidden ones
(AGPL, non-commercial, nonfree, proprietary, SSPL, BUSL, Commons Clause,
Elastic) always fail; empty, placeholder (unknown, custom, free, LicenseRef)
and unparsable ones fail unless an allow entry records a licence that passes.
Recorded licences in dep and allow entries get the same rule on read.

SHARED LIBRARIES: every shipped .so, .dylib, framework binary or Mach-O
library or bundle must be named by a dylib notice row, a QT-NOTICE.txt line
or a may-ship allow entry.

DENY BY DEFAULT. Every name an artefact reaches at run time must have
licence data that passes the rule (pacman, brew, a --deps list, or nixpkgs
metadata through a --licence-map from nix/licence-map.nix) or an `allow`
entry with a recorded licence; anything else is a runtime finding. Reached
names are: helper programs the shipped binaries name (ffmpeg, ffprobe,
songrec, ssh, claude) unless they ship, wrapper PATH and LD_LIBRARY_PATH
entries, programs a systemd or D-Bus service, desktop entry or launchd plist
starts unless they ship, package dependencies and optional dependencies,
and Nix closure members.

A runtime finding fails a paid artefact, always. `--non-paid <reason>` marks
an artefact that is never sold (the Nix flake): its runtime findings are then
printed as ACCEPTED with the reason, never silently. It relaxes nothing else:
weights, licence texts, crates and dylibs stay strict. Whether a paid product
may ever exec an AGPL tool is a licence question for a person, so this tool
never answers it: paid means strict.

The crate rule (generate and check): a crate passes if its SPDX expression
can be satisfied with permissive licences (MIT, Apache-2.0, BSD, ISC, Zlib and
the others in ALLOWED) or MPL-2.0, whose copyleft is per file and is met by
naming the unmodified crate source, which the notice does. OR takes any
allowed branch, AND needs every branch, and `/` is read as OR (old Cargo
syntax). Everything else fails: GPL, LGPL, AGPL, SSPL, BUSL, any
non-commercial licence, an empty or unparsable licence.

The exceptions file is reviewed like code. Tab-separated, # comments:
  crate<TAB>name<TAB>exact licence<TAB>reason
      the crate ships although outside the crate rule.
  pending<TAB>id<TAB>glob glob ...<TAB>text
      GPL bundled libraries matching a glob ship while a person's decision
      is open. Every run prints each one with the id and the text. It is not
      an allow entry: a GPL library no glob names still fails, and without
      the entry they all fail.
  pending-runtime<TAB>id<TAB>globs<TAB>text
      an open decision about a program the user installs whose licence the
      rule cannot pass; printed as OPEN DECISION on every run, never-shipped,
      never an approval.
  accepted-runtime<TAB>id<TAB>globs<TAB>text
      a reviewed acceptance of a program the user installs and runs under its
      own vendor's terms, whose licence the rule cannot pass (proprietary).
      Only the ids and names in KNOWN_ACCEPTED_RUNTIME, a reviewed code
      change. Printed on every run, never-shipped: a paid artefact that
      ships a file of that name fails.
  dep<TAB>name<TAB>recorded SPDX licence<TAB>reason
      a REQUIRED runtime dependency whose licence this tool cannot read (not
      in the distribution's repositories) was reviewed by a person, who
      records the licence found. The recorded licence is judged by the same
      rule as a readable one: the file is rejected on read if it is AGPL,
      non-commercial, nonfree or not an SPDX expression, if the reason names
      such a licence, or if the name is a forbidden component. The entry
      never applies to an optional dependency, nor to one the artefact ships
      or runs itself (a shipped file, a helper its binaries name, a wrapper
      path entry), and a readable AGPL or non-commercial licence always
      fails.
  allow<TAB>name or glob<TAB>recorded SPDX licence<TAB>scope<TAB>reason
      a reached name with no licence data (deny by default). The recorded
      licence is judged like dep's; a glob that would cover Essentia, its
      extractor, hypodj-mir or the GPU daemon is rejected when read. The
      scope is structural: `never-shipped` (the user installs it; a file or
      directory of that name anywhere in the artefact is a runtime finding)
      or `may-ship`. Every executable the artefact ships that is not one of
      PRODUCT_BINARIES (ELF with the exec bit, Mach-O MH_EXECUTE, executable
      script), and every shipped library outside the crate rule, passes only
      through a may-ship entry whose name equals that file name exactly (a
      glob never counts for a shipped file) and, for a library with a notice
      row, records exactly the row's licence. Shipped GPL-only files pass
      only through pending macos-gpl-dylibs.

Product-agnostic apart from FORBIDDEN_NAMES, RUNTIME_RE, BINARY_RE, HELPER_NAMES
and PRODUCT_BINARIES. Python 3.8+,
standard library.
"""
import argparse
import fnmatch
import hashlib
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile

NOTICE_NAME = "THIRD-PARTY-CRATES.txt"
QT_NOTICE_NAME = "QT-NOTICE.txt"
# Must equal the section header written by packaging/macos/qt-notice.py.
QT_FILES_HEADER = "Qt library files in this bundle (paths under Contents/):"
# Must equal ARCHIVE_URL in packaging/macos/qt-notice.py (a test checks it).
QT_ARCHIVE_URL = "https://download.qt.io/archive/qt/{series}/{version}/single/qt-everywhere-src-{version}.tar.xz"
DYLIB_NOTICE_NAME = "THIRD-PARTY-NOTICES.txt"
# Licences no paid artefact may ship or reach: AGPL, non-commercial, nonfree or
# proprietary, and the source-available licences that restrict commercial use
# (SSPL, BUSL, Commons Clause, Elastic).
LICENCE_FORBIDDEN = re.compile(r"AGPL|CC[- ]BY-NC|NonCommercial|nonfree|non-free|\bunfree|"
                               r"proprietary|SSPL|BUSL|Commons-Clause|Commons Clause|Elastic-",
                               re.I)
# Values that look like a licence but say nothing a person can judge.
LICENCE_PLACEHOLDERS = {"unknown", "custom", "free", "other", "none", "noassertion",
                        "nonestandard", "see-license", "cannot", "represent", "unspecified"}
# Names an allow glob must not be able to match: a glob that covers any of
# these is rejected when the exceptions file is read.
FORBIDDEN_SAMPLES = ("essentia", "essentia-extractor-2.1", "essentia_streaming_extractor_music",
                     "streaming_extractor", "hypodj-mir", "mir_tf", "mir_tf.py", "gpud", "gpud-1.0", "spirivia-gpud",
                     "spirivia-gpud-1.0")
DYLIB_FORBIDDEN = re.compile(LICENCE_FORBIDDEN.pattern + r"|\bunknown\b", re.I)

ALLOWED = {
    "0BSD", "Apache-2.0", "BSD-1-Clause", "BSD-2-Clause", "BSD-3-Clause",
    "BSL-1.0", "CC0-1.0", "CDLA-Permissive-2.0", "ISC", "MIT", "MIT-0",
    "MPL-2.0", "NCSA", "Unicode-3.0", "Unicode-DFS-2016", "Unlicense",
    "Zlib", "bzip2-1.0.6", "X11",
    # A public-domain dedication (nixpkgs' publicDomain; Homebrew's "Public
    # Domain" and LicenseRef-Homebrew-public-domain are read as this).
    "publicDomain",
}
ALLOWED_EXCEPTIONS = {"LLVM-exception", "GCC-exception-3.1"}
# The positive list for NOT-SHIPPED runtime licence data (lead decision,
# 05:43): what a paid artefact may reach but does not carry, as a separate
# program, a system library or a Nix closure member outside the download.
# Anything SHIPPED (a bundled .so, .dylib, framework or helper) is judged by
# the crate rule, allowed(), plus the named exceptions, never by this list. It is ALLOWED plus the copyleft licences
# that are fine at that distance (GPL, LGPL, MPL-1.x, CECILL-C, Sleepycat,
# GFDL for documentation) and the permissive and data licences found in the
# real closures and notices. Reviewed like code: an id not listed here fails
# unless an allow entry covers the name.
RUNTIME_ACCEPTED = ALLOWED | {
    "GPL-2.0", "GPL-2.0-only", "GPL-2.0-or-later", "GPL-3.0", "GPL-3.0-only", "GPL-3.0-or-later",
    "LGPL-2.0", "LGPL-2.0-only", "LGPL-2.0-or-later", "LGPL-2.1", "LGPL-2.1-only",
    "LGPL-2.1-or-later", "LGPL-3.0", "LGPL-3.0-only", "LGPL-3.0-or-later",
    "MPL-1.0", "MPL-1.1", "CECILL-C", "Sleepycat", "GFDL-1.2-or-later", "GFDL-1.3-or-later",
    "GFDL-1.3-only", "OFL-1.1", "CC-BY-4.0", "AFL-2.1",
    "BSD-2-Clause-Patent", "BSD-4-Clause", "BSD-4-Clause-UC", "Cronyx", "FTL", "HPND",
    "HPND-doc", "HPND-doc-sell", "HPND-sell-variant", "ICU", "IJG", "MIT-Modern-Variant",
    "MIT-open-group", "Python-2.0", "SGI-B-2.0", "TekHVC", "Unicode-TOU", "WTFPL",
    "X11-no-permit-persons", "aom", "blessing", "curl", "hyphen-bulgarian", "libpng-2.0",
    "libtiff", "zlib-acknowledgement", "Bitstream-Vera", "SSH-OpenSSH",
    # nixpkgs short names for licences without an SPDX id
    "publicDomain", "hpndDifferentDisclaimer",
}

MODEL_EXTENSIONS = {
    ".pb", ".pbtxt", ".onnx", ".h5", ".hdf5", ".keras", ".tflite", ".gguf",
    ".ggml", ".safetensors", ".pt", ".pth", ".ckpt", ".mlmodel", ".mlmodelc",
    ".mlpackage", ".npz", ".npy",
}
# Lower-case substrings of a file name that must never ship: the MTG Essentia
# models (CC BY-NC-SA 4.0) and their families.
FORBIDDEN_NAMES = ("discogs-effnet", "msd-musicnn", "musicnn", "mir-models")
# Lower-case substrings naming what a paid artefact must not ship, exec or
# depend on: Essentia and its extractor (AGPL-3.0), the local GPU inference
# daemon (AGPL-3.0, ADR 0003), hypodj-mir, which runs the extractor, and
# mir_tf (tools/mir/mir_tf.py, AGPL-3.0-or-later: it imports the essentia
# module in-process).
# "essentia" only as a whole word, never inside "essential".
RUNTIME_RE = re.compile(r"essentia(?![a-z])|streaming_extractor|spirivia-gpud|hypodj-mir|mir_tf|"
                        r"(?:^|[-_/])gpud(?:$|[-_.0-9])", re.I)
RUNTIME_EXACT = {"gpud"}
# Executable names searched for inside binaries, stricter still: binaries are
# full of English (Brotli's built-in dictionary has "essential"). Not
# "hypodj-mir": the product's binaries carry it as the feature-file schema
# tag, not an exec.
BINARY_RE = re.compile(rb"essentia[-_]|streaming_extractor|spirivia-gpud")
# The product's own executables: not helpers. Nix wraps them as .<name>-wrapped.
# hypodj-mir is not here: in a paid artefact it is a runtime finding, in the
# non-paid Nix package it is ACCEPTED with the reason.
PRODUCT_BINARIES = {"hypodj", "djc", "dj", "dj-gui", "dj-mcp", "dj-search-provider",
                    "djg", "djq", "hypodj-install-launchd"}
# never-shipped: the user installs it; os-provided: part of the operating
# system (also never shipped); may-ship: may be inside the artefact.
ALLOW_SCOPES = ("never-shipped", "os-provided", "may-ship")
NEVER_SHIPPED_SCOPES = ("never-shipped", "os-provided")
GLOB_CHARS = re.compile(r"[*?\[]")
# A name or glob in the exceptions file may carry a wildcard (*) only in the
# version part, after the exact package or library name and a separator:
# coreutils-*, alsa-topology-conf-*, lua-5.2.*, xgcc-*-libgcc,
# libfreetype.*.dylib. lib*.dylib, *.dylib, libglib*, lib[a-z]*.dylib, ? and
# [...] are rejected when the file is read. A glob never covers a shipped
# file: that takes a may-ship entry naming the file exactly.
VERSION_GLOB_PREFIX = re.compile(r"(?P<name>[A-Za-z0-9_+@][A-Za-z0-9_+.@-]*?)[-.]")


def name_glob_refusal(g):
    """Why the name or glob `g` is broader than a version-part wildcard, or None."""
    if not GLOB_CHARS.search(g):
        return None
    if re.search(r"[?\[\]]", g):
        return f"{g} uses ? or [...]; only * in the version part is allowed"
    prefix = g[:g.index("*")]
    m = VERSION_GLOB_PREFIX.fullmatch(prefix)
    if not m or m.group("name").lower() in ("lib",):
        return (f"{g} has a wildcard outside the version part; write the exact package or "
                "library name, then - or ., then * (for example coreutils-* or "
                "libfreetype.*.dylib)")
    return None


# The only pending-runtime open decisions, each with the names it was written
# for. Adding an id or a name is a reviewed code change, never a line in the
# exceptions file: a pending-runtime entry is not an approval, and must not
# become a way to let any unlicensed name through.
KNOWN_PENDING_RUNTIME = {}
# The only accepted-runtime decisions: a proprietary program the user installs
# and runs under its vendor's terms, never shipped, never downloaded by an
# artefact. Same rule as KNOWN_PENDING_RUNTIME: adding an id or a name is a
# reviewed code change. claude-code-user-installed: Claude Code, the optional
# client-side planning backend; the user's own unmodified install and account
# (https://code.claude.com/docs/en/legal-and-compliance), decided 17 Dec 2026.
KNOWN_ACCEPTED_RUNTIME = {
    "claude-code-user-installed": {"claude", "claude-code"},
}
# Shipped libraries whose package declares GPL in an AND only for the
# package's programs, while the library file itself is under the second
# licence: (file, the package licence as the notice row states it) -> the
# library's own licence, which a may-ship entry for that exact file must
# record. Homebrew's formula metadata (formulae.brew.sh, 17 Dec 2026): fribidi
# 1.0.18 and gettext 1.0 ship their command-line tools under GPL and the
# library under LGPL-2.1-or-later; xz 5.8.5 ships its tools under GPL and
# liblzma under 0BSD. Adding a row is a reviewed code change, never a line in
# the exceptions file, and a changed package licence fails again.
KNOWN_LIBRARY_LICENCE = {
    ("libfribidi.0.dylib", "GPL-2.0-or-later AND LGPL-2.1-or-later"): "LGPL-2.1-or-later",
    ("libintl.8.dylib", "GPL-3.0-or-later AND LGPL-2.1-or-later"): "LGPL-2.1-or-later",
    ("liblzma.5.dylib", "0BSD AND GPL-2.0-or-later"): "0BSD",
}
# The recorded-licence marker an os-provided entry may use for a program that
# is part of the operating system and never redistributed (plutil, launchctl).
OS_PROVIDED_MARKER = "OS-provided"
SCOPE_LABEL = {"never-shipped": "never-shipped", "os-provided": "os-provided, never-shipped",
               "may-ship": "may-ship"}
# Programs a shipped binary may run from the user's PATH.
# Every program the product's code runs by name: the Command::new literals in
# crates/ plus the names it builds from strings (systemctl and launchctl in
# djc service, ssh as the NAS door's default). test_third_party_licences.py
# fails when a literal in a crate is missing here, so a new helper cannot
# arrive unseen. Matched as plain bytes in shipped executables: over-inclusive
# on purpose (sh is always "found"), never blind.
HELPER_NAMES = ("ffmpeg", "ffprobe", "songrec", "ssh", "claude", "xdg-open", "systemctl",
                "launchctl", "sh", "xdg-terminal-exec", "kgx", "gnome-terminal", "pw-record")
SUSPICIOUS_BYTES = 16 << 20
# How much of a file or zip entry content detection reads (the safetensors
# header can be up to 1 MiB), and the largest nested zip opened in memory.
SNIFF_BYTES = (1 << 20) + 8
NESTED_ZIP_BYTES = 64 << 20
KNOWN_BINARY_MAGIC = (b"\x7fELF", b"\xcf\xfa\xed\xfe", b"\xce\xfa\xed\xfe", b"\xca\xfe\xba\xbe",
                      b"\xfe\xed\xfa\xcf", b"\xfe\xed\xfa\xce")
TORCH_LEGACY_MAGIC = b"\x8a\x0a\x6c\xfc\x9c\x46\xf9\x20\x6a\xa8\x50\x19"
TF_OPS = (b"Const", b"Placeholder", b"VarHandleOp")
TEXT_SUFFIXES = (".sh", ".service", ".plist", ".plist.in", ".desktop", ".rb",
                 ".py", ".fish", ".json")
META_NAMES = {".PKGINFO", ".INSTALL", "INSTALL_RECEIPT.json"}
LICENCE_FILE = re.compile(r"^(LICEN[CS]E|COPYING|NOTICE|UNLICENSE|COPYRIGHT)([-_. ].*)?$", re.I)
# Licence-text markers looked for in EVERY shipped text file (notices
# included): the AGPL's own title, matched in capitals (the GPL-3.0 text we
# ship names the Affero licence only in title case, in its section 13), and
# the title of the Creative Commons NonCommercial legal code. A short mention
# such as "CC BY-NC" in a comment is not licence text; licence-named files
# are also checked against FORBIDDEN_TEXT, which includes the short forms.
LICENCE_TEXT_MARKERS = (
    (re.compile(r"GNU AFFERO GENERAL PUBLIC LICENSE"), "AGPL licence text"),
    (re.compile(r"Attribution-NonCommercial", re.I), "non-commercial (CC BY-NC) licence text"),
)
FORBIDDEN_TEXT = (
    ("GNU AFFERO GENERAL PUBLIC LICENSE", "AGPL licence text"),
    ("Attribution-NonCommercial", "non-commercial (CC BY-NC) licence text"),
    ("CC BY-NC", "non-commercial (CC BY-NC) licence text"),
    ("CC-BY-NC", "non-commercial (CC BY-NC) licence text"),
)


# ---------------------------------------------------------------- licence rule

def tokens(expr):
    return re.findall(r"\(|\)|[^\s()]+", expr.replace("/", " OR "))


def satisfiable(expr, ok_id):
    """Can the SPDX expression be met using only ids ok_id accepts? True,
    False, or None when the expression is empty or unparsable."""
    toks = tokens(expr or "")
    if not toks:
        return None
    pos = 0

    def peek():
        return toks[pos] if pos < len(toks) else None

    def take():
        nonlocal pos
        pos += 1
        return toks[pos - 1]

    def primary():
        t = take() if peek() is not None else None
        if t is None or t in ("AND", "OR", "WITH", ")"):
            raise ValueError
        if t == "(":
            v = disj()
            if take() != ")":
                raise ValueError
            return v
        ok = ok_id(t.rstrip("+"))
        if peek() == "WITH":
            take()
            exc = take() if peek() is not None else None
            if exc is None or exc in ("AND", "OR", "(", ")"):
                raise ValueError
            ok = ok and exc in ALLOWED_EXCEPTIONS
        return ok

    def conj():
        v = primary()
        while peek() == "AND":
            take()
            v = primary() and v
        return v

    def disj():
        v = conj()
        while peek() == "OR":
            take()
            v = conj() or v
        return v

    try:
        v = disj()
        return v if pos == len(toks) else None
    except (ValueError, IndexError):
        return None


def allowed(expr):
    """The crate rule."""
    return satisfiable(expr, lambda i: i in ALLOWED)


def gpl_forced(expr):
    """True if the expression cannot be met without a GPL licence (LGPL and
    AGPL are not GPL here). FFmpeg rows carry two licences separated by `;`
    (declared, and the one its build flags select); either forcing GPL counts."""
    for part in expr.split(";"):
        part = re.sub(r"\((declared|from its build flags)\)", "", part).strip()
        if part and satisfiable(part, lambda i: not i.upper().startswith("GPL")) is False:
            return True
    return False


def dep_entry_refusal(name, licence, reason):
    """Why a dep entry can never be accepted, or None. The recorded licence is
    judged by the same rule as a readable one, and the reason text too, so a
    reviewer cannot record AGPL or non-commercial anywhere in the entry."""
    if runtime_hit(name):
        return f"{name} is a forbidden component (Essentia, its extractor, " \
               "hypodj-mir or the GPU daemon); no entry can excuse it"
    # The recorded licence passes the positive rule of the scope it covers:
    # RUNTIME_ACCEPTED (dep, never-shipped, os-provided, may-ship). A may-ship
    # entry that names a shipped file is the named exception to the crate
    # rule, so its gate is RUNTIME_ACCEPTED too, plus the shipped_allow
    # conditions (exact name, not GPL-only, the row's own licence).
    problem = runtime_licence_problem(licence)
    if problem and problem[0] == "forbidden":
        return f"recorded licence {licence} is AGPL, non-commercial or nonfree ({problem[1]})"
    if problem and problem[0] == "unjudgeable":
        return f"recorded licence {licence!r} is not an SPDX expression a person can judge " \
               f"({problem[1]})"
    if problem:
        return f"recorded licence {licence} is not on the accepted list (RUNTIME_ACCEPTED), " \
               "so no entry may record it"
    if LICENCE_FORBIDDEN.search(reason):
        return "the reason names an AGPL, non-commercial, nonfree or proprietary licence"
    return None


# The only crate exceptions whose licence the crate rule does not accept:
# the Rust bindings to libmpv (LGPL-2.1; libmpv itself is linked
# dynamically). Adding one is a reviewed code change. Crates are compiled
# into the paid binaries, so a crate entry is never judged by
# RUNTIME_ACCEPTED, and no GPL variant can be recorded on one.
KNOWN_CRATE_EXCEPTIONS = {("libmpv2", "LGPL-2.1"), ("libmpv2-sys", "LGPL-2.1")}


def crate_entry_refusal(name, licence, reason):
    """Why a crate entry can never be accepted, or None. A crate entry must
    record an SPDX expression that passes the crate rule, allowed(), or be
    one of KNOWN_CRATE_EXCEPTIONS by exact name and licence. AGPL,
    non-commercial, nonfree, SSPL, BUSL, GPL, placeholders, LicenseRefs and
    forbidden components are refused; the reason follows the same
    forbidden-wording rule as other entries."""
    if GLOB_CHARS.search(name):
        return f"{name}: a crate entry names one crate exactly"
    if runtime_hit(name):
        return f"{name} is a forbidden component; no entry can excuse it"
    problem = runtime_licence_problem(licence)
    if problem and problem[0] == "forbidden":
        return f"recorded licence {licence} is AGPL, non-commercial, nonfree or proprietary " \
               f"({problem[1]}); no entry can excuse it"
    if problem and problem[0] == "unjudgeable":
        return f"recorded licence {licence!r} is not an SPDX expression a person can judge " \
               f"({problem[1]})"
    if (name, licence) not in KNOWN_CRATE_EXCEPTIONS and not allowed(licence):
        return (f"recorded licence {licence} does not pass the crate rule, and {name} is not one "
                "of the known crate exceptions (libmpv2, libmpv2-sys LGPL-2.1); crates are "
                "linked into the paid binaries, so no GPL or other licence outside the crate "
                "rule can be recorded")
    if LICENCE_FORBIDDEN.search(reason):
        return "the reason names an AGPL, non-commercial, nonfree or proprietary licence"
    return None


def allow_entry_refusal(glob, licence, reason):
    """Why an allow entry can never be accepted, or None. Same rule as dep,
    and the glob may not cover any forbidden component."""
    hit = [x for x in FORBIDDEN_SAMPLES if fnmatch.fnmatchcase(x, glob)]
    if hit or runtime_hit(glob):
        return f"{glob} would cover a forbidden component ({', '.join(hit) or glob}); " \
               "Essentia, its extractor, hypodj-mir and the GPU daemon can never be allowed"
    return dep_entry_refusal("allow-entry", licence, reason)


def runtime_licence_problem(lic, shipped=False):
    """Why a readable runtime licence (pacman, brew, nixpkgs, a --deps or
    --closure list, a dylib notice row, or a recorded one in an entry) does
    not pass, as (kind, text), or None. For something SHIPPED in the
    artefact the rule is the crate rule, allowed(); for something only
    REACHED (not shipped) it is RUNTIME_ACCEPTED. kind "forbidden"
    (AGPL, non-commercial, nonfree, proprietary, SSPL, BUSL, Commons
    Clause, Elastic) can never be excused. kind "unjudgeable" (empty, a
    placeholder, a LicenseRef, not SPDX) and kind "needs-allow" (judgeable
    but not crate-accepted: GPL, LGPL, EPL, CC-BY, EUPL, Artistic,
    publicDomain, ...) pass only through an allow entry with a recorded
    licence. Homebrew's LicenseRef-Homebrew-public-domain, and only that
    LicenseRef, is read as publicDomain."""
    lic = re.sub(r"\bLicenseRef-Homebrew-public-domain\b", "publicDomain", (lic or "").strip())
    if not lic:
        return ("unjudgeable", "no licence data")
    if LICENCE_FORBIDDEN.search(lic):
        return ("forbidden", f"{lic} is AGPL, non-commercial, nonfree, proprietary, SSPL, "
                             "BUSL, Commons Clause or Elastic")
    ids = [t for t in tokens(lic) if t not in ("(", ")", "AND", "OR", "WITH")]
    for i in ids:
        low = i.lower().rstrip("+")
        if low in LICENCE_PLACEHOLDERS or low.startswith("custom") or i.startswith("LicenseRef-"):
            return ("unjudgeable", f"{lic} is a placeholder or private reference, not a licence "
                                   "this check can judge")
    if satisfiable(lic, lambda i: True) is None:
        return ("unjudgeable", f"{lic!r} is not an SPDX expression")
    if shipped:
        # Shipped inside the artefact: the crate rule, allowed() (ALLOWED).
        if not allowed(lic):
            return ("needs-allow", f"{lic} is not accepted by the crate rule (it ships in the "
                                   "artefact)")
        return None
    # Reached but not shipped: the wider runtime list.
    if not satisfiable(lic, lambda i: i.rstrip("+") in RUNTIME_ACCEPTED):
        return ("needs-allow", f"{lic} cannot be met with the accepted runtime licences "
                               "(RUNTIME_ACCEPTED)")
    return None


class Exceptions:
    def __init__(self):
        self.crates, self.pending, self.deps, self.allow = {}, [], {}, []
        self.pending_runtime_entries = []
        self.accepted_runtime_entries = []


    def pending_runtime(self, name):
        """An open decision covering a reached program the user installs."""
        return next(((pid, text) for pid, globs, text in self.pending_runtime_entries
                     if any(fnmatch.fnmatchcase(name, g) for g in globs)), None)

    def accepted_runtime(self, name):
        """A reviewed never-shipped acceptance covering a reached program."""
        return next(((aid, text) for aid, globs, text in self.accepted_runtime_entries
                     if any(fnmatch.fnmatchcase(name, g) for g in globs)), None)

    def allowed_runtime(self, name, shipped=False):
        """The allow entry covering `name`, as (glob, licence, "scope; reason");
        for a file the artefact ships, only a may-ship entry counts."""
        if shipped:
            return self.shipped_allow(name)
        return next(((g, lic, f"{SCOPE_LABEL[scope]}; {why}") for g, lic, scope, why in self.allow
                     if fnmatch.fnmatchcase(name, g)), None)

    def shipped_allow(self, name, licence=None):
        """The named exception for ONE file the artefact SHIPS: a may-ship
        entry whose name equals that file name exactly (a glob never counts
        for a shipped file), whose recorded licence is not GPL-only (shipped
        GPL passes only through pending macos-gpl-dylibs) and, when the file
        has a notice row, equals the row's licence."""
        norm = " ".join((licence or "").split())
        return next(((g, lic, f"{SCOPE_LABEL[scope]}; {why}") for g, lic, scope, why in self.allow
                     if scope == "may-ship" and g == name
                     and not gpl_forced(lic)
                     and (licence is None or " ".join(lic.split()) == norm)), None)

    def never_shipped(self, name):
        hit = next(((g, lic, why) for g, lic, scope, why in self.allow
                    if scope in NEVER_SHIPPED_SCOPES and fnmatch.fnmatchcase(name, g)), None)
        if hit:
            return hit
        # A pending-runtime or accepted-runtime entry is a program the user
        # installs: never shipped.
        return next(((g, "", text) for pid, globs, text in
                     self.pending_runtime_entries + self.accepted_runtime_entries
                     for g in globs if fnmatch.fnmatchcase(name, g)), None)


def read_exceptions(path):
    exc = Exceptions()
    if not path:
        return exc
    with open(path, encoding="utf-8") as f:
        for n, line in enumerate(f, 1):
            line = line.rstrip("\n")
            if not line.strip() or line.lstrip().startswith("#"):
                continue
            parts = [x.strip() for x in line.split("\t")]
            kind = parts[0]
            if kind == "crate" and len(parts) == 4 and all(parts):
                why = crate_entry_refusal(parts[1], parts[2], parts[3])
                if why:
                    sys.exit(f"{path}:{n}: crate entry rejected: {why}")
                exc.crates[(parts[1], parts[2])] = parts[3]
            elif kind == "pending" and len(parts) == 4 and all(parts):
                bad = [g for g in parts[2].split() if name_glob_refusal(g)]
                if bad:
                    sys.exit(f"{path}:{n}: pending entry rejected: {name_glob_refusal(bad[0])}")
                forbidden = [g for g in parts[2].split() if runtime_hit(g)
                             or any(fnmatch.fnmatchcase(x, g) for x in FORBIDDEN_SAMPLES)]
                if forbidden:
                    sys.exit(f"{path}:{n}: pending entry rejected: {forbidden[0]} would cover a "
                             "forbidden component")
                exc.pending.append((parts[1], parts[2].split(), parts[3]))
            elif kind in ("pending-runtime", "accepted-runtime") and len(parts) == 4 and all(parts):
                table, what = (KNOWN_PENDING_RUNTIME, "open decision") \
                    if kind == "pending-runtime" else (KNOWN_ACCEPTED_RUNTIME, "reviewed acceptance")
                tname = "KNOWN_PENDING_RUNTIME" if kind == "pending-runtime" else "KNOWN_ACCEPTED_RUNTIME"
                globs = parts[2].split()
                known = table.get(parts[1])
                if known is None:
                    sys.exit(f"{path}:{n}: {kind} entry rejected: {parts[1]!r} is not a "
                             f"known {what} ({', '.join(sorted(table)) or 'none'}); a new "
                             f"one is a reviewed change to {tname} in the check")
                extra = [g for g in globs if g not in known]
                if extra:
                    sys.exit(f"{path}:{n}: {kind} entry rejected: {parts[1]} covers only "
                             f"{', '.join(sorted(known))}, not {', '.join(extra)}")
                broad = [g for g in globs if name_glob_refusal(g)]
                if broad:
                    sys.exit(f"{path}:{n}: {kind} entry rejected: {name_glob_refusal(broad[0])}")
                bad = [g for g in globs if runtime_hit(g)
                       or any(fnmatch.fnmatchcase(x, g) for x in FORBIDDEN_SAMPLES)]
                if bad:
                    sys.exit(f"{path}:{n}: {kind} entry rejected: {', '.join(bad)} "
                             "would cover a forbidden component")
                (exc.pending_runtime_entries if kind == "pending-runtime"
                 else exc.accepted_runtime_entries).append((parts[1], globs, parts[3]))
            elif kind == "allow" and len(parts) == 5 and all(parts) and parts[2] == OS_PROVIDED_MARKER:
                # Part of the operating system, never redistributed: only for
                # scope os-provided, and only ever counts for a program the
                # artefact runs, never for a shipped file (see judge_reached).
                why = None if parts[3] == "os-provided" else \
                    f"the {OS_PROVIDED_MARKER} marker is only for scope os-provided"
                why = why or name_glob_refusal(parts[1]) or (
                    f"{parts[1]} is a forbidden component" if runtime_hit(parts[1]) else None) or (
                    "the reason names an AGPL, non-commercial, nonfree or proprietary licence"
                    if LICENCE_FORBIDDEN.search(parts[4]) else None)
                if why:
                    sys.exit(f"{path}:{n}: allow entry rejected: {why}")
                exc.allow.append((parts[1], parts[2], parts[3], parts[4]))
            elif kind == "allow" and len(parts) == 5 and all(parts):
                why = allow_entry_refusal(parts[1], parts[2], parts[4])
                why = why or name_glob_refusal(parts[1])
                if not why and parts[3] not in ALLOW_SCOPES:
                    why = f"scope {parts[3]!r} is not one of {', '.join(ALLOW_SCOPES)}"
                if why:
                    sys.exit(f"{path}:{n}: allow entry rejected: {why}")
                exc.allow.append((parts[1], parts[2], parts[3], parts[4]))
            elif kind == "dep" and len(parts) == 4 and all(parts):
                why = name_glob_refusal(parts[1]) or dep_entry_refusal(parts[1], parts[2], parts[3])
                if why:
                    sys.exit(f"{path}:{n}: dep entry rejected: {why}")
                exc.deps[parts[1]] = (parts[2], parts[3])
            else:
                sys.exit(f"{path}:{n}: want crate<TAB>name<TAB>licence<TAB>reason, "
                         "pending<TAB>id<TAB>globs<TAB>text, "
                         "pending-runtime<TAB>id<TAB>globs<TAB>text, "
                         "dep<TAB>name<TAB>recorded licence<TAB>reason or "
                         "allow<TAB>name or glob<TAB>recorded licence<TAB>"
                         "never-shipped|may-ship<TAB>reason")
    return exc


def verdict(name, licence, exceptions):
    """(ok, why) for one crate under the crate rule and the exception list."""
    if not (licence or "").strip():
        return False, "no licence declared"
    if LICENCE_FORBIDDEN.search(licence) or runtime_hit(name):
        # Never excused, entry or not (read_exceptions refuses such entries too).
        return False, f"licence not allowed in a paid bundle, and no entry can excuse it: {licence}"
    if (name, licence) in exceptions.crates:
        return True, "exception: " + exceptions.crates[(name, licence)]
    v = allowed(licence)
    if v is None:
        return False, f"licence not understood: {licence}"
    if not v:
        return False, f"licence not allowed in a paid bundle: {licence}"
    return True, ""


# ---------------------------------------------------------------- generate

def cargo(args, manifest):
    return subprocess.run(["cargo"] + args + ["--manifest-path", manifest],
                          check=True, capture_output=True, text=True).stdout


def host_target():
    out = subprocess.run(["rustc", "-vV"], check=True, capture_output=True, text=True).stdout
    return re.search(r"^host: (\S+)", out, re.M).group(1)


def licence_files(pkg):
    root = os.path.dirname(pkg["manifest_path"])
    names = set()
    for n in os.listdir(root):
        p = os.path.join(root, n)
        if LICENCE_FILE.match(n) and os.path.isfile(p):
            names.add(n)
        elif re.match(r"^LICEN[CS]ES?$", n, re.I) and os.path.isdir(p):
            for m in os.listdir(p):
                if os.path.isfile(os.path.join(p, m)):
                    names.add(os.path.join(n, m))
    lf = pkg.get("license_file")
    if lf:
        p = os.path.normpath(os.path.join(root, lf))
        if os.path.isfile(p):
            names.add(os.path.relpath(p, root) if p.startswith(root + os.sep) else lf)
    out = []
    for n in sorted(names):
        p = os.path.normpath(os.path.join(root, n))
        with open(p, "rb") as f:
            out.append((os.path.basename(n) if n.startswith("..") else n,
                        f.read().decode("utf-8", "replace").replace("\r\n", "\n")))
    return out


STANDARD_TEXTS_DIR = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "licences")


def standard_texts(lic, directory=STANDARD_TEXTS_DIR):
    """The standard texts (from the SPDX licence list, kept in
    packaging/licences/<id>.txt) for the licences an expression names, as
    (id, text) pairs, for a crate that publishes no licence file."""
    out = []
    for t in tokens(lic or ""):
        if t in ("(", ")", "AND", "OR", "WITH"):
            continue
        p = os.path.join(directory, f"{t.rstrip('+')}.txt")
        if os.path.isfile(p) and t not in [i for i, _ in out]:
            with open(p, encoding="utf-8") as f:
                out.append((t, f.read().strip()))
    return out


def source_of(pkg):
    src = pkg.get("source") or ""
    if src.startswith("registry+") or src.startswith("sparse+"):
        if "crates.io" in src:
            return f"https://crates.io/crates/{pkg['name']}/{pkg['version']}"
        return f"{src.split('+', 1)[1]} ({pkg['name']} {pkg['version']})"
    if src.startswith("git+"):
        return src[4:]
    return pkg.get("repository") or "local path dependency"


def generate(a):
    # First, so an exceptions file with a refused entry stops generation
    # before anything runs or is written.
    exceptions = read_exceptions(a.exceptions)
    manifest = os.path.abspath(a.manifest_path)
    target = a.target or host_target()
    meta = json.loads(cargo(["metadata", "--locked", "--format-version", "1",
                             "--filter-platform", target], manifest))
    members = set(meta["workspace_members"])
    bin_owner = {}
    for pkg in meta["packages"]:
        if pkg["id"] not in members:
            continue
        for t in pkg["targets"]:
            if "bin" in t["kind"]:
                bin_owner[t["name"]] = pkg["name"]
    missing = [b for b in a.bin if b not in bin_owner]
    if missing:
        sys.exit("no workspace package has these binaries: " + ", ".join(missing))
    owners = sorted({bin_owner[b] for b in a.bin})
    args = ["tree", "--locked", "-e", "normal", "--target", target,
            "--prefix", "none", "-f", "{p}"]
    for o in owners:
        args += ["-p", o]
    args += a.cargo_arg or []
    linked = set()
    for line in cargo(args, manifest).splitlines():
        m = re.match(r"^(\S+) v(\S+)", line.strip())
        if m:
            linked.add((m.group(1), m.group(2)))
    member_names = {p["name"] for p in meta["packages"] if p["id"] in members}
    by_key = {}
    for pkg in meta["packages"]:
        if pkg["id"] not in members:
            by_key.setdefault((pkg["name"], pkg["version"]), pkg)
    crates = []
    for key in sorted(linked):
        if key[0] in member_names:
            continue
        pkg = by_key.get(key)
        if pkg is None:
            sys.exit(f"cargo tree lists {key[0]} {key[1]} but cargo metadata has no such package")
        crates.append(pkg)

    texts, text_ids, rows, bad = [], {}, [], []
    entries = []
    for pkg in crates:
        lic = (pkg.get("license") or "").strip()
        if not lic and pkg.get("license_file"):
            lic = ""
        ok, why = verdict(pkg["name"], lic, exceptions)
        if not ok:
            bad.append(f"{pkg['name']} {pkg['version']}: {why}")
        files = licence_files(pkg)
        refs, standard = [], []
        if not files:
            # No licence file in the published crate: the standard text of
            # each licence it declares, from packaging/licences/; none, fail.
            standard = standard_texts(lic)
            if not standard:
                bad.append(f"{pkg['name']} {pkg['version']}: publishes no licence file, and "
                           f"packaging/licences/ has no standard text for {lic or 'its licence'}")
            files = [(f"standard {i} text", t) for i, t in standard]
        for fname, text in files:
            h = hashlib.sha256(text.strip().encode()).hexdigest()
            if h not in text_ids:
                text_ids[h] = len(texts) + 1
                texts.append(text.strip())
            refs.append((fname, text_ids[h]))
        rows.append((pkg["name"], pkg["version"], lic or "unknown"))
        entries.append((pkg, lic, why, refs, bool(standard)))

    w1 = max([len(r[0]) for r in rows] + [5])
    w2 = max([len(r[1]) for r in rows] + [7])
    out = [
        "Third-party Rust crates compiled into this package",
        "",
        "Binaries: " + ", ".join(sorted(a.bin)),
        f"Target: {target}",
        "",
        f"These {len(crates)} crates are compiled into the binaries above. Each is",
        "listed with the licence its Cargo.toml declares and the source it was",
        "built from (unmodified), followed by the text of every licence file the",
        "published crate carries. Identical texts are printed once, at the end,",
        "and referred to by number. Where a crate offers a choice of licences",
        "(OR), it is redistributed under any one of them that the rule in",
        "packaging/README.md allows.",
        "",
        f"{'Crate':<{w1}}  {'Version':<{w2}}  Licence",
        f"{'-' * w1}  {'-' * w2}  {'-' * 7}",
    ]
    out += [f"{n:<{w1}}  {v:<{w2}}  {l}" for n, v, l in rows]
    out += ["", ""]
    for pkg, lic, why, refs, from_standard in entries:
        out += [
            "=" * 72,
            f"Crate: {pkg['name']} {pkg['version']}",
            f"Licence: {lic or 'unknown'}",
            f"Source: {source_of(pkg)}",
        ]
        if pkg.get("repository"):
            out.append(f"Repository: {pkg['repository']}")
        if why.startswith("exception: "):
            out.append("Note: " + why[len("exception: "):])
        if from_standard:
            out.append("Licence file: none in the published crate. The licence above is the "
                       "one its Cargo.toml declares; the standard text of each is reproduced "
                       "from the SPDX licence list. MIT and BSD texts carry each crate's own "
                       "copyright line; this crate publishes none, so the copyright line in "
                       "the standard text is the SPDX placeholder, not this crate's.")
            out += [f"Licence {f}: text {i}" for f, i in refs]
        elif refs:
            out += [f"Licence file {f}: text {i}" for f, i in refs]
        out.append("")
    out += ["=" * 72, "Licence texts", ""]
    for i, t in enumerate(texts, 1):
        out += ["-" * 72, f"Text {i}", "-" * 72, "", t, ""]
    os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
    with open(a.out, "w", encoding="utf-8") as f:
        f.write("\n".join(out))
    print(f"wrote {a.out}: {len(crates)} crates, {len(texts)} distinct licence texts")
    if bad:
        sys.exit("crates outside the licence rule:\n  " + "\n  ".join(bad))


# ---------------------------------------------------------------- check

def parse_notice(text):
    crates, cur = [], None
    for line in text.splitlines():
        if line.startswith("Crate: "):
            parts = line[len("Crate: "):].split(" ")
            cur = [parts[0], parts[1] if len(parts) > 1 else "?", None]
            crates.append(cur)
        elif line.startswith("Licence: ") and cur is not None and cur[2] is None:
            cur[2] = line[len("Licence: "):].strip()
    return [(n, v, "" if l in (None, "unknown") else l) for n, v, l in crates]


def varint(buf, i):
    v = shift = 0
    while i < len(buf) and shift < 64:
        b = buf[i]
        v |= (b & 0x7F) << shift
        i += 1
        if not b & 0x80:
            return v, i
        shift += 7
    return None, i


def sniff_bytes(data, size):
    """The model format the first bytes of a file or zip entry show (data
    holds up to SNIFF_BYTES of it; size is its full length), or None. Zips
    are handled by sniff_zip."""
    if len(data) < 4 or data.startswith(KNOWN_BINARY_MAGIC):
        return None
    head = data[:1 << 16]
    if head[:4] == b"GGUF":
        return "GGUF"
    # Formats with a reliable magic number, caught at any size.
    if head[:6] == b"\x93NUMPY":
        return "NumPy array (.npy)"
    if head[:8] == b"\x89HDF\r\n\x1a\n":
        return "HDF5 (Keras weights)"
    if head[4:8] == b"TFL3":
        return "TensorFlow Lite (TFL3)"
    if size >= 10:
        n = int.from_bytes(head[:8], "little")
        if 2 <= n <= size - 8 and head[8:9] == b"{":
            hdr = data[8:8 + min(n, 1 << 20)]
            if b'"dtype"' in hdr or b'"__metadata__"' in hdr:
                return "safetensors"
    if head[:1] == b"\x80" and TORCH_LEGACY_MAGIC in head[:32]:
        return "PyTorch (legacy pickle)"
    # ONNX ModelProto: field 1 (ir_version, varint, tag 0x08), then field 2
    # (producer_name, length-delimited, tag 0x12) holding printable text; or
    # the default operator-set domain marker near the start.
    if head[:1] == b"\x08":
        v, i = varint(head, 1)
        if v is not None and 1 <= v <= 64 and head[i:i + 1] == b"\x12":
            ln, j = varint(head, i + 1)
            text = head[j:j + ln] if ln else b""
            if ln and 0 < ln <= 256 and len(text) == ln and all(32 <= c < 127 for c in text):
                return "ONNX (ModelProto)"
    if b"ai.onnx" in head[:4096] and b"\x00" in head[:4096]:
        return "ONNX (operator-set marker)"
    # TensorFlow GraphDef: field 1 (node, tag 0x0a); a NodeDef carries its op
    # as field 2 (tag 0x12, length, name).
    if head[:1] == b"\x0a":
        for op in TF_OPS:
            if b"\x12" + bytes([len(op)]) + op in head:
                return "TensorFlow graph (GraphDef)"
    return None


def mostly_text(sample):
    sample = sample[:8192]
    if not sample:
        return True
    printable = sum(1 for c in sample if c in b"\t\n\r" or 32 <= c < 127)
    return printable >= len(sample) * 0.9


def model_name(name):
    """The model-name rules the tree walk applies to a file name."""
    low = os.path.basename(name).lower()
    if os.path.splitext(low)[1] in MODEL_EXTENSIONS:
        return "model weights by name"
    if any(x in low for x in FORBIDDEN_NAMES):
        return "model files by name"
    return None


def sniff_zip(z, depth=0):
    """Model weights inside a zip, or None. Every entry's name goes through
    the model-name rules; the first SNIFF_BYTES of every entry go through
    sniff_bytes; a zip entry inside the zip is opened one level deep (up to
    NESTED_ZIP_BYTES). A zip whose entries total SUSPICIOUS_BYTES or more
    uncompressed is suspicious unless every entry's first 8 KiB is mostly
    text or an ELF or Mach-O header: the blob rule, applied to the contents."""
    import io
    import zipfile
    infos = [i for i in z.infolist() if not i.is_dir()]
    names = [i.filename for i in infos]
    if any(n == "data.pkl" or n.endswith("/data.pkl") for n in names):
        return "PyTorch (zip with data.pkl)"
    if any(n.endswith(".npy") for n in names):
        return "NumPy array archive (.npz)"
    all_benign = True
    for info in infos:
        why = model_name(info.filename)
        if why:
            return f"{why}: zip entry {info.filename}"
        try:
            with z.open(info) as f:
                data = f.read(SNIFF_BYTES)
        except Exception:
            return f"unreadable zip entry {info.filename} (suspicious)"
        kind = sniff_bytes(data, info.file_size)
        if kind:
            return f"{kind} in zip entry {info.filename}"
        if data[:4] == b"PK\x03\x04":
            if depth >= 1:
                return f"zip nested more than one level deep: {info.filename} (suspicious)"
            if info.file_size > NESTED_ZIP_BYTES:
                return f"nested zip {info.filename} of {info.file_size >> 20} MiB (suspicious)"
            try:
                with z.open(info) as f:
                    inner = zipfile.ZipFile(io.BytesIO(f.read()))
            except (zipfile.BadZipFile, OSError):
                return f"unreadable nested zip {info.filename} (suspicious)"
            kind = sniff_zip(inner, depth + 1)
            if kind:
                return f"{kind}, inside zip entry {info.filename}"
            continue
        if not (mostly_text(data) or data.startswith(KNOWN_BINARY_MAGIC)):
            all_benign = False
    total = sum(i.file_size for i in infos)
    if total >= SUSPICIOUS_BYTES and not all_benign:
        return (f"zip of {total >> 20} MiB uncompressed with unrecognised binary entries "
                f"(suspicious; threshold {SUSPICIOUS_BYTES >> 20} MiB)")
    return None


def sniff_model(path, size):
    """The model format a file's content shows, or None."""
    with open(path, "rb") as f:
        data = f.read(SNIFF_BYTES)
    if len(data) < 4 or data.startswith(KNOWN_BINARY_MAGIC):
        return None
    if data[:4] == b"PK\x03\x04":
        import zipfile
        try:
            with zipfile.ZipFile(path) as z:
                return sniff_zip(z)
        except (zipfile.BadZipFile, OSError):
            pass  # not a readable zip: judged as a plain file below
    kind = sniff_bytes(data, size)
    if kind:
        return kind
    if size >= SUSPICIOUS_BYTES and not mostly_text(data):
        return f"unrecognised binary blob of {size >> 20} MiB (suspicious; threshold " \
               f"{SUSPICIOUS_BYTES >> 20} MiB)"
    return None

SHELLS = {"sh", "bash", "dash", "zsh", "ksh"}
# Keywords: the command follows them. Builtins: no separate program runs.
SHELL_KEYWORDS = {"if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done",
                  "case", "esac", "in", "function", "select", "time", "!", "{", "}"}
SHELL_BUILTINS = {
    "[[", "]]", "[", "test", "echo", "printf", "cd", "pwd", "true", "false", "exit",
    "return", "set", "shift", "export", "local", "unset", "read", "trap", "eval", "wait",
    "break", "continue", ".", "source", ":", "umask", "alias", "type", "hash", "getopts",
    "let", "declare", "readonly", "builtin",
}


def is_shell_script(head):
    if not head.startswith(b"#!"):
        return False
    words = head[2:head.find(b"\n") if b"\n" in head else len(head)].decode("utf-8", "replace").split()
    if not words:
        return False
    prog = os.path.basename(words[0])
    if prog == "env" and len(words) > 1:
        prog = os.path.basename(words[1])
    return prog in SHELLS


def script_commands(text):
    """The programs a shell script runs by name: the first word of every
    simple command, after assignments, keywords, builtins, the script's own
    functions and `exec`/`command` options. Heredoc bodies and comments are
    skipped; single-quoted text is never split. Words built from variables
    are dynamic and not reported. Approximate on purpose: over-reporting a
    name only means it must be accepted by an entry."""
    lines, skip_to = [], None
    for line in text.splitlines():
        if skip_to is not None:
            if line.strip() == skip_to:
                skip_to = None
            continue
        m = re.search(r"<<-?\s*['\"]?([A-Za-z_][A-Za-z0-9_]*)['\"]?", line)
        if m:
            skip_to = m.group(1)
        lines.append(line)
    funcs = set(re.findall(r"(?m)^\s*(?:function\s+)?([A-Za-z_][A-Za-z0-9_-]*)\s*\(\)", "\n".join(lines)))
    segments, cur, quote, i = [], [], None, 0
    src = "\n".join(lines)
    # Arithmetic and parameter expansions never run a program.
    src = re.sub(r"\$\(\((?:[^()]|\([^()]*\))*\)\)", "0", src)
    src = re.sub(r"\$\{[^{}]*\}", "$X", src)
    while i < len(src):
        c = src[i]
        if quote == "'":
            cur.append(c)
            if c == "'":
                quote = None
        elif c == "#" and quote is None and (not cur or cur[-1] in " \t\n;&|(){}"):
            while i < len(src) and src[i] != "\n":
                i += 1
            continue
        elif c == "\\" and i + 1 < len(src):
            cur.append(src[i:i + 2])
            i += 1
        elif c == "'" and quote is None:
            quote = "'"
            cur.append(c)
        elif c == '"':
            quote = None if quote == '"' else ('"' if quote is None else quote)
            cur.append(c)
        elif c == "$" and src[i + 1:i + 2] == "(":
            segments.append("".join(cur)); cur = []
            i += 1
        elif c == "`" or (quote is None and c in ";&|\n(){}"):
            segments.append("".join(cur)); cur = []
        else:
            cur.append(c)
        i += 1
    segments.append("".join(cur))
    found = []
    for seg in segments:
        words = seg.split()
        k = 0
        while k < len(words):
            w = words[k].strip("'\"")
            if re.match(r"^[A-Za-z_][A-Za-z0-9_]*=", words[k]) or w in SHELL_KEYWORDS:
                k += 1
                continue
            if w in ("exec", "command"):
                k += 1
                while k < len(words) and words[k].startswith("-"):
                    k += 2 if words[k] == "-a" else 1
                continue
            break
        if k >= len(words):
            continue
        if words[k].strip("'\"") in SHELL_BUILTINS or words[k].strip("'\"") in funcs:
            continue
        w = words[k].strip("'\"")
        if not w or "$" in w or w.startswith(("-", ">", "<", "(")) or re.match(r"^[0-9&>]", w) \
                or not re.match(r"^[A-Za-z0-9_./+@-]+$", w):
            continue
        found.append(os.path.basename(w))
    return sorted(set(found))


def wrapper_paths(text):
    """Nix store entries a makeWrapper script puts on PATH or LD_LIBRARY_PATH."""
    out = []
    for m in re.finditer(r"^\s*(?:export\s+)?(PATH|LD_LIBRARY_PATH|DYLD_LIBRARY_PATH)=(.*)$",
                         text, re.M):
        for e in re.findall(r"/nix/store/[0-9a-z]{32}-([^/'\":\s]+)", m.group(2)):
            out.append((m.group(1), e))
    return out


def runtime_hit(name):
    return bool(RUNTIME_RE.search(name)) or name.lower() in RUNTIME_EXACT


class Report:
    def __init__(self):
        self.problems, self.runtime, self.pending, self.notes = [], [], [], []
        self.helpers, self.optional, self.wrappers = {}, [], []
        self.shipped_names = set()
        self.deps = []
        self.reached = []          # (name, licence or "", how)
        self.allowed_seen = []     # printed allowlist hits
        self.licence_map = {}
        self.services = []         # (file, program)
        self.reached_ok = 0
        self.shipped_exes = []     # (product-normalised name, rel)
        self.script_cmds = []      # (command, script rel)
        self.shared_libs = []      # rel paths
        self.noticed_libs = set()  # basenames and Contents-relative paths named by a notice
        self.pending_runtime_ids = set()


def normalised(name):
    """`.hypodj-wrapped` (a Nix wrapper's target) is `hypodj`."""
    if name.startswith(".") and name.endswith("-wrapped"):
        return name[1:-len("-wrapped")]
    return name


def is_executable_program(path, head):
    """A program the artefact can run: an ELF file, with or without its exec
    bit (Rust builds are PIE, so the ELF type cannot tell), a Mach-O of type
    MH_EXECUTE (dylibs and bundles are judged by the dylib notice), or an
    executable script. Shared libraries by name are not programs."""
    name = os.path.basename(path)
    if re.search(r"\.(so(\.\d+)*|dylib)$", name):
        return False
    x = os.access(path, os.X_OK)
    # ELF and Mach-O executables are judged whatever their mode bits: a file
    # without its exec bit is one chmod away from running.
    if head[:4] == b"\x7fELF":
        return True
    if head[:4] in (b"\xcf\xfa\xed\xfe", b"\xce\xfa\xed\xfe") and len(head) >= 16:
        return int.from_bytes(head[12:16], "little") == 2
    if head[:4] == b"\xca\xfe\xba\xbe":
        return True
    return x and head[:2] == b"#!"


def is_shared_library(path, head):
    """A shared library or loadable bundle: an ELF or Mach-O .so/.dylib, a
    framework's binary (Foo.framework/.../Foo), or a Mach-O of type MH_DYLIB
    or MH_BUNDLE."""
    name = os.path.basename(path)
    if re.search(r"\.(so(\.\d+)*|dylib)$", name) and head[:4] in KNOWN_BINARY_MAGIC:
        return True
    parts = path.replace(os.sep, "/").split("/")
    if any(x == name + ".framework" for x in parts) and head[:4] in KNOWN_BINARY_MAGIC:
        return True
    if head[:4] in (b"\xcf\xfa\xed\xfe", b"\xce\xfa\xed\xfe") and len(head) >= 16:
        return int.from_bytes(head[12:16], "little") in (6, 8)
    return False


def is_binary_exe(head):
    return head[:4] in (b"\x7fELF", b"\xcf\xfa\xed\xfe", b"\xce\xfa\xed\xfe", b"\xca\xfe\xba\xbe")


def reason_version_mismatch(reason, package):
    """The "<package> <version>" an entry's reason states for the notice
    row's package (row column "<package> <version>[ (build)]") when none of
    the versions it states for that package is the row's, else None. A reason
    that names no version of the package states nothing to compare."""
    parts = package.split()
    if len(parts) < 2:
        return None
    name, version = parts[0], parts[1]
    stated = re.findall(rf"(?<![\w@.-]){re.escape(name)} (\d[\w.+-]*\w)", reason, re.I)
    if stated and version not in stated:
        return f"{name} {stated[0]}"
    return None


def scan_dylib_notice(path, rel, exceptions, rep):
    with open(path, encoding="utf-8", errors="replace") as f:
        for line in f:
            if not re.match(r"^\S+\.(dylib|so(\.\d+)*)\s", line):
                continue
            row = line.rstrip()
            cols = re.split(r"\s{2,}", row.strip())
            lib, licence = cols[0], cols[-1] if len(cols) >= 3 else ""
            rep.noticed_libs.add(lib)
            parts = [re.sub(r"\((declared|from its build flags)\)", "", x).strip()
                     for x in licence.split(";")]
            # Shipped: the crate rule, then the named exceptions, nothing wider.
            unaccepted = [runtime_licence_problem(x, shipped=True) for x in parts if x]
            unaccepted = [x for x in unaccepted if x]
            if DYLIB_FORBIDDEN.search(row) or not licence:
                rep.problems.append(f"{rel}: bundled library not allowed: {row}")
                continue
            if not unaccepted:
                continue
            own = KNOWN_LIBRARY_LICENCE.get((lib, " ".join(licence.split())))
            if own:
                named = exceptions.shipped_allow(lib, own)
            else:
                named = None if gpl_forced(licence) else exceptions.shipped_allow(lib, licence)
            if named:
                stale = reason_version_mismatch(named[2], cols[1] if len(cols) >= 3 else "")
                if stale:
                    rep.problems.append(f"{rel}: may-ship entry {named[0]} states {stale}, but the "
                                        f"notice row ships {cols[1]}: correct the entry's reason")
                    continue
                rep.notes.append(f"{rel}: {lib} ({licence}): named exception, may-ship entry "
                                 f"{named[0]} ({named[2]})")
                continue
            # A pending exception is for GPL-only rows; any other non-crate
            # licence needs the library's own exact-name entry, or fails.
            hit = next(((pid, text) for pid, globs, text in exceptions.pending
                        if any(fnmatch.fnmatchcase(lib, g) for g in globs)), None) \
                if gpl_forced(licence) else None
            if hit:
                rep.pending.append((hit[0], hit[1], f"{lib} ({licence})"))
            elif gpl_forced(licence):
                rep.problems.append(f"{rel}: GPL bundled library with no pending "
                                    f"exception naming it: {row}")
            else:
                rep.problems.append(f"{rel}: bundled library {lib}: {licence} is not accepted "
                                    "by the crate rule, and no may-ship entry names this file "
                                    "with this licence (exact file name only; a glob never counts for a shipped file)")


def pacman_licences(field):
    """pacman's Licenses field: entries separated by two spaces, each one an
    SPDX expression of its own; all of them apply."""
    entries = [e.strip() for e in re.split(r"\s{2,}", field.strip()) if e.strip()]
    if entries == ["None"]:
        return ""
    if len(entries) == 1:
        return entries[0]
    return " AND ".join(f"({e})" if " " in e else e for e in entries)


def pkginfo_deps(path):
    deps = []
    with open(path, encoding="utf-8", errors="replace") as f:
        for line in f:
            m = re.match(r"^(depend|optdepend) = ([^:<>=\s]+)", line)
            if m:
                deps.append((m.group(2), m.group(1)))
    out = []
    for name, via in deps:
        lic = ""
        if shutil.which("pacman"):
            for flag in ("-Si", "-Qi"):
                r = subprocess.run(["pacman", flag, name], capture_output=True, text=True)
                m = re.search(r"^Licenses\s*:\s*(.+)$", r.stdout, re.M)
                if r.returncode == 0 and m:
                    lic = pacman_licences(m.group(1))
                    break
        out.append((name, lic, f".PKGINFO {via}"))
    return out


def brew_spdx(lic):
    if lic is None:
        return ""
    if isinstance(lic, str):
        # Homebrew writes :public_domain as "Public Domain" on its own and as
        # LicenseRef-Homebrew-public-domain inside a list; nixpkgs spells it
        # publicDomain. Any other LicenseRef (cannot-represent) stays unjudgeable.
        if lic.strip().lower() == "public domain":
            return "publicDomain"
        return re.sub(r"\bLicenseRef-Homebrew-public-domain\b", "publicDomain", lic)
    if isinstance(lic, list):
        return " AND ".join(brew_spdx(x) for x in lic)
    if isinstance(lic, dict):
        for key, op in (("any_of", " OR "), ("all_of", " AND ")):
            if key in lic:
                return "(" + op.join(p for p in (brew_spdx(x) for x in lic[key]) if p) + ")"
        return " AND ".join(k if not isinstance(v, dict) or "with" not in v
                            else f"{k} WITH {v['with']}" for k, v in lic.items())
    return str(lic)


def receipt_deps(path):
    with open(path, encoding="utf-8") as f:
        rec = json.load(f)
    names = sorted({d.get("full_name") or d.get("name") for d in rec.get("runtime_dependencies") or []
                    if d.get("full_name") or d.get("name")})
    lic = {}
    if names and shutil.which("brew"):
        r = subprocess.run(["brew", "info", "--json=v2"] + names, capture_output=True, text=True)
        if r.returncode == 0:
            for fm in json.loads(r.stdout).get("formulae", []):
                lic[fm["full_name"]] = brew_spdx(fm.get("license"))
                lic[fm["name"]] = lic[fm["full_name"]]
    return [(n, lic.get(n, ""), "INSTALL_RECEIPT.json runtime dependency") for n in names]


def check_deps(deps, exceptions, rep):
    """Collected during the walk; judged by judge_deps once the whole artefact
    (what ships, what its binaries and wrappers run) is known."""
    rep.deps.extend(deps)


def reached_by_artefact(name, rep):
    """How the artefact itself ships or runs `name`, or None."""
    if name in rep.shipped_names:
        return "it ships in this artefact"
    if name in rep.helpers:
        return "a shipped binary runs it (" + ", ".join(sorted(set(rep.helpers[name]))) + ")"
    for w in rep.wrappers:
        entry = w.rsplit(" += ", 1)[1]
        if entry.startswith(name + "-"):
            return f"a shipped wrapper puts it on a path ({w})"
    return None


def collect_reached(rep):
    """What the artefact's own files make it run or load: helpers its binaries
    name, wrapper PATH and library entries, programs its services start."""
    wrapped = set()
    for w in dict.fromkeys(rep.wrappers):
        rel_var, entry = w.rsplit(" += ", 1)
        wrapped.add(entry)
        rep.reached.append((entry, rep.licence_map.get(entry, ""), f"wrapper {rel_var}"))
    for h, where in sorted(rep.helpers.items()):
        if any(e.startswith(h + "-") or e.startswith("open" + h + "-") for e in wrapped):
            continue  # judged through its wrapper entry, with that entry's licence
        rep.reached.append((h, "", "helper named by " + ", ".join(sorted(set(where)))))
    for name, rel in rep.shipped_exes:
        rep.reached.append((name, "", f"shipped executable {rel}"))
    for cmd, rel in rep.script_cmds:
        if cmd in rep.shipped_names or normalised(cmd) in PRODUCT_BINARIES or \
                normalised(cmd) in {normalised(n) for n in rep.shipped_names}:
            continue
        rep.reached.append((cmd, "", f"run by script {rel}"))
    for rel, prog in rep.services:
        if prog not in rep.shipped_names:
            rep.reached.append((prog, "", f"started by {rel}"))


def judge_reached(exceptions, rep):
    """Deny by default: every name the artefact reaches needs licence data that
    passes, or an allow entry with a recorded licence."""
    seen = set()
    for name, lic, how in rep.reached:
        if (name, how) in seen:
            continue
        seen.add((name, how))
        problem = runtime_licence_problem(lic)
        if runtime_hit(name):
            rep.runtime.append(f"reaches {name} ({how})" + (f", {lic}" if lic else ""))
        elif problem is None:
            rep.reached_ok += 1
        elif problem[0] == "forbidden":
            rep.runtime.append(f"reaches {name} ({how}), which is {lic}")
        else:
            shipped = how.startswith("shipped")
            hit = exceptions.allowed_runtime(name, shipped=shipped)
            pend = exceptions.pending_runtime(name)
            acc = exceptions.accepted_runtime(name)
            if pend and not shipped:
                # An open decision takes precedence: no allow entry may answer it.
                rep.pending_runtime_ids.add(pend[0])
                rep.pending.append((pend[0], pend[1], f"{name} ({how}; {problem[1]})"))
            elif acc and not shipped and how.startswith(("helper named by", "run by script")):
                # A reviewed acceptance covers a program the artefact RUNS from
                # the user's PATH, never a closure member or a shipped file.
                rep.allowed_seen.append(f"{name} ({how}): {problem[1]}; reviewed never-shipped "
                                        f"acceptance [{acc[0]}] ({acc[1]})")
            elif problem[0] != "unjudgeable":
                # Readable, judgeable and not accepted: no entry overrides it.
                rep.runtime.append(f"reaches {name} ({how}): {problem[1]}; an allow entry "
                                   "excuses only missing or unreadable licence data")
            elif hit and hit[1] == OS_PROVIDED_MARKER and not how.startswith(("run by script",
                                                                                "helper named by")):
                rep.runtime.append(f"reaches {name} ({how}): {problem[1]}; the {OS_PROVIDED_MARKER} "
                                   "marker covers only a program the artefact runs, never a "
                                   "shipped file, dependency or closure member")
            elif hit:
                rep.allowed_seen.append(f"{name} ({how}): {problem[1]}; allowlisted as {hit[0]}, "
                                        f"recorded licence {hit[1]} ({hit[2]})")
            else:
                rep.runtime.append(f"reaches {name} ({how}): {problem[1]} and not on the "
                                   "allowlist" + (" as may-ship" if shipped else "")
                                   + " (deny by default)")


def judge_deps(exceptions, rep):
    for name, lic, via in rep.deps:
        if runtime_hit(name):
            rep.runtime.append(f"runtime dependency {name} ({lic or 'licence unknown'}) via {via}")
        elif (runtime_licence_problem(lic) or ("",))[0] == "forbidden":
            rep.runtime.append(f"runtime dependency {name} is {lic} via {via}")
        elif "optdepend" in via:
            problem = runtime_licence_problem(lic)
            if problem is None:
                rep.optional.append(f"{name} ({lic}): optional, installed by the user, "
                                    f"not shipped ({via})")
            else:
                hit = exceptions.allowed_runtime(name)
                pend = exceptions.pending_runtime(name)
                acc = exceptions.accepted_runtime(name)
                if pend:
                    rep.pending_runtime_ids.add(pend[0])
                    rep.pending.append((pend[0], pend[1], f"{name} (optional dependency, {via}; "
                                                          f"{problem[1]})"))
                elif problem[0] != "unjudgeable":
                    # Readable and judgeable: neither an acceptance nor an allow entry
                    # overrides it; both excuse only missing or unreadable data.
                    rep.runtime.append(f"optional dependency {name} via {via}: {problem[1]}; an "
                                       "allow or acceptance entry excuses only missing or "
                                       "unreadable licence data")
                elif acc:
                    rep.optional.append(f"{name}: optional, installed by the user, not shipped "
                                        f"({via}); {problem[1]}; reviewed never-shipped "
                                        f"acceptance [{acc[0]}] ({acc[1]})")
                elif hit and hit[1] != OS_PROVIDED_MARKER:
                    rep.optional.append(f"{name}: optional, installed by the user, not shipped "
                                        f"({via}); {problem[1]}; allowlisted as "
                                        f"{hit[0]}: recorded licence {hit[1]} ({hit[2]})")
                else:
                    rep.runtime.append(f"optional dependency {name} via {via}: {problem[1]} "
                                       "and not on the allowlist (deny by default)")
        elif runtime_licence_problem(lic) is None:
            rep.notes.append(f"dependency {name} ({lic}) via {via}")
        else:
            problem = runtime_licence_problem(lic)
            if problem[0] != "unjudgeable":
                # Readable, judgeable and not accepted: no allow or dep entry overrides it.
                rep.problems.append(f"runtime dependency {name} via {via}: {problem[1]}; an "
                                    "allow or dep entry excuses only missing or unreadable "
                                    "licence data")
                continue
            hit = exceptions.allowed_runtime(name)
            if hit and hit[1] == OS_PROVIDED_MARKER:
                hit = None
            if name not in exceptions.deps and hit:
                rep.notes.append(f"dependency {name} via {via}: {problem[1]}; allowlisted as "
                                 f"{hit[0]}, recorded licence {hit[1]} ({hit[2]})")
                continue
            if name in exceptions.deps:
                recorded, reason = exceptions.deps[name]
                reached = reached_by_artefact(name, rep)
                if reached:
                    rep.problems.append(f"runtime dependency {name} via {via}: {problem[1]}, "
                                        f"and its dep entry does not apply because {reached}")
                else:
                    rep.notes.append(f"runtime dependency {name}: licence not readable here; "
                                     f"recorded licence {recorded} (reviewed: {reason})")
            else:
                rep.problems.append(f"runtime dependency {name} via {via}: {problem[1]}, and "
                                    "no allow entry records it")


def read_tsv_deps(path):
    out = []
    with open(path, encoding="utf-8") as f:
        for line in f:
            if not line.strip() or line.startswith("#"):
                continue
            parts = line.rstrip("\n").split("\t")
            out.append((parts[0].strip(), parts[1].strip() if len(parts) > 1 else "",
                        parts[2].strip() if len(parts) > 2 else os.path.basename(path)))
    return out


def read_closure(path):
    out = []
    with open(path, encoding="utf-8") as f:
        for line in f:
            if not line.strip():
                continue
            parts = line.rstrip("\n").split("\t")
            base = os.path.basename(parts[0].strip())
            name = re.sub(r"^[0-9a-z]{32}-", "", base)
            lic = parts[1].strip() if len(parts) > 1 else None
            out.append((name, lic))
    return out


def bundle_qt_version(notice_path):
    """The Qt version in the Info.plist of the QtCore.framework of the bundle
    whose Contents/Resources holds this notice, or None."""
    import plistlib
    contents = os.path.dirname(os.path.dirname(notice_path))
    fw = os.path.join(contents, "Frameworks", "QtCore.framework")
    for rel in ("Resources/Info.plist", "Versions/A/Resources/Info.plist",
                "Versions/Current/Resources/Info.plist"):
        p = os.path.join(fw, rel)
        if os.path.isfile(p):
            try:
                with open(p, "rb") as f:
                    info = plistlib.load(f)
            except Exception:
                return None
            for key in ("CFBundleShortVersionString", "CFBundleVersion"):
                if info.get(key):
                    return str(info[key]).strip()
    return None


def check_tree(root, exceptions, rep):
    notices, qt_notices, qt_frameworks = [], [], []
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        rel_dir = os.path.relpath(dirpath, root)
        for d in list(dirnames):
            low, rel = d.lower(), os.path.normpath(os.path.join(rel_dir, d))
            if d.startswith("Qt") and d.endswith(".framework"):
                qt_frameworks.append((d[:-len(".framework")], rel))
            if os.path.splitext(low)[1] in MODEL_EXTENSIONS:
                rep.problems.append(f"model bundle: {rel}")
            if any(x in low for x in FORBIDDEN_NAMES):
                rep.problems.append(f"model files: {rel}")
            if runtime_hit(d):
                rep.runtime.append(f"ships {rel}")
            hit = exceptions.never_shipped(d)
            if hit:
                rep.runtime.append(f"ships {rel}, which allow entry {hit[0]} marks never-shipped")
        for n in sorted(filenames):
            p = os.path.join(dirpath, n)
            rel = os.path.normpath(os.path.join(rel_dir, n))
            low = n.lower()
            if os.path.splitext(low)[1] in MODEL_EXTENSIONS:
                rep.problems.append(f"model weights: {rel}")
            if any(x in low for x in FORBIDDEN_NAMES):
                rep.problems.append(f"model files: {rel}")
            if runtime_hit(n):
                rep.runtime.append(f"ships {rel}")
            rep.shipped_names.add(n)
            for cand in dict.fromkeys((n, normalised(n), os.path.splitext(n)[0])):
                hit = exceptions.never_shipped(cand)
                if hit:
                    rep.runtime.append(f"ships {rel}, which allow entry {hit[0]} marks never-shipped")
                    break
            if os.path.islink(p) or not os.path.isfile(p):
                continue
            size = os.path.getsize(p)
            kind = sniff_model(p, size)
            if kind:
                rep.problems.append(f"model weights by content ({kind}): {rel}")
            # Licence text in any shipped text file, notices included.
            with open(p, "rb") as f:
                sample = f.read(4 << 20)
            if not sample.startswith(KNOWN_BINARY_MAGIC) and b"\0" not in sample[:8192]:
                text = sample.decode("utf-8", "replace")
                for marker, what in LICENCE_TEXT_MARKERS:
                    if marker.search(text):
                        rep.problems.append(f"{what}: {rel}")
                        break
            if n == QT_NOTICE_NAME:
                qt_notices.append(p)
                continue
            if n == NOTICE_NAME:
                notices.append(p)
                continue
            if n == DYLIB_NOTICE_NAME:
                scan_dylib_notice(p, rel, exceptions, rep)
                continue
            if n == ".PKGINFO":
                check_deps(pkginfo_deps(p), exceptions, rep)
            if n == "INSTALL_RECEIPT.json":
                check_deps(receipt_deps(p), exceptions, rep)
            with open(p, "rb") as f:
                head = f.read(8192)
            if is_shared_library(p, head):
                rep.shared_libs.append(rel)
            elif (is_executable_program(p, head) and normalised(n) not in PRODUCT_BINARIES
                    and not runtime_hit(n)):
                rep.shipped_exes.append((normalised(n), rel))
            if LICENCE_FILE.match(n):
                with open(p, "rb") as f:
                    text = f.read(4 << 20).decode("utf-8", "replace").lower()
                for needle, what in FORBIDDEN_TEXT:
                    if needle.lower() in text:
                        rep.problems.append(f"{what}: {rel}")
                        break
                continue
            executable = os.access(p, os.X_OK)
            if is_binary_exe(head):
                with open(p, "rb") as f:
                    data = f.read()
                m = BINARY_RE.search(data)
                if m:
                    rep.runtime.append(f"binary {rel} carries the executable name "
                                       f"{m.group(0).decode()}")
                if is_executable_program(p, head):
                    for h in HELPER_NAMES:
                        if h.encode() in data:
                            rep.helpers.setdefault(h, []).append(rel)
                del data
            elif (b"\0" not in head and (head.startswith(b"#!") or executable
                                         or n in META_NAMES or low.endswith(TEXT_SUFFIXES))):
                with open(p, "rb") as f:
                    text = f.read(4 << 20).decode("utf-8", "replace")
                m = RUNTIME_RE.search(text)
                if is_shell_script(head):
                    for cmd in script_commands(text):
                        rep.script_cmds.append((cmd, rel))
                if low.endswith((".service", ".desktop")):
                    for cmd in re.findall(r"^\s*Exec(?:Start(?:Pre|Post)?)?=[-@:+!]*(.+)$", text, re.M):
                        try:
                            argv = shlex.split(cmd)
                        except ValueError:
                            argv = cmd.split()
                        if argv:
                            rep.services.append((rel, os.path.basename(argv[0])))
                if ".plist" in low:
                    for prog in re.findall(r"<key>(?:Program|ProgramArguments)</key>\s*(?:<array>\s*)?"
                                           r"<string>([^<]+)</string>", text):
                        rep.services.append((rel, os.path.basename(prog.strip())))
                for var, entry in wrapper_paths(text):
                    rep.wrappers.append(f"{rel}: {var} += {entry}")
                if m:
                    rep.runtime.append(f"{rel} names {m.group(0)} (a helper it runs, a PATH "
                                       "entry or a dependency)")
    if not notices:
        rep.problems.append(f"no {NOTICE_NAME} in the bundle")
    if qt_frameworks:
        names = sorted({n for n, _ in qt_frameworks})
        if not qt_notices:
            rep.problems.append(f"Qt frameworks ship ({', '.join(names)}) but no "
                                f"{QT_NOTICE_NAME} does")
        for p in qt_notices:
            with open(p, encoding="utf-8", errors="replace") as f:
                text = f.read()
            rel = os.path.relpath(p, root)
            if "GNU LESSER GENERAL PUBLIC LICENSE" not in text:
                rep.problems.append(f"{rel}: no LGPL-3.0 text")
            if "Corresponding source" not in text:
                rep.problems.append(f"{rel}: no statement of where the Qt source is")
            ver = re.search(r"^Qt version: (\d+\.\d+\.\d+)\b", text, re.M)
            url = re.search(r"^Qt source archive: (\S+)$", text, re.M)
            if not ver:
                rep.problems.append(f"{rel}: no exact Qt version (Qt version: x.y.z)")
            if not url:
                rep.problems.append(f"{rel}: no Qt source archive URL")
            bundled = bundle_qt_version(p)
            if ver and bundled:
                v = ver.group(1)
                exact = re.fullmatch(r"\d+\.\d+\.\d+", bundled)
                if (exact and v != bundled) or (not exact and not v.startswith(bundled + ".")):
                    rep.problems.append(f"{rel}: names Qt {v}, but the bundle's QtCore.framework "
                                        f"Info.plist says {bundled} (a stale notice)")
            if ver and url:
                v = ver.group(1)
                want = QT_ARCHIVE_URL.format(series=".".join(v.split(".")[:2]), version=v)
                if url.group(1) != want:
                    rep.problems.append(f"{rel}: the source archive URL {url.group(1)} is not "
                                        f"the archive of Qt {v} ({want})")
                else:
                    rep.notes.append(f"Qt {v}, source archive {want}")
            # Only the "Qt library files" section names libraries; any other
            # indented line (licence text, links, module names) covers nothing.
            in_files = False
            for line in text.splitlines():
                if line.startswith(QT_FILES_HEADER):
                    in_files = True
                    continue
                if in_files:
                    if not line.startswith("  ") or line.strip() == "(none)":
                        if not line.strip():
                            break
                        continue
                    rep.noticed_libs.add(line.strip())
            missing = [n for n in names if f"  {n}\n" not in text]
            if missing:
                rep.problems.append(f"{rel}: does not list {', '.join(missing)}")
        rep.notes.append(f"Qt frameworks ({len(names)}) carry {QT_NOTICE_NAME}")
    for rel in rep.shared_libs:
        norm = rel.replace(os.sep, "/")
        rooted = "/" + norm
        under_contents = rooted.split("/Contents/", 1)[1] if "/Contents/" in rooted else None
        base = os.path.basename(norm)
        if base in rep.noticed_libs or (under_contents and under_contents in rep.noticed_libs):
            continue
        hit = exceptions.allowed_runtime(base, shipped=True)
        if hit:
            rep.allowed_seen.append(f"{base} (shipped library {rel}): allowlisted as {hit[0]}, "
                                    f"recorded licence {hit[1]} ({hit[2]})")
            continue
        rep.problems.append(f"shared library {rel} ships without a row in a dylib notice, a "
                            f"line in {QT_NOTICE_NAME} or a may-ship allow entry")
    for p in notices:
        rel = os.path.relpath(p, root)
        with open(p, encoding="utf-8", errors="replace") as f:
            crates = parse_notice(f.read())
        if not crates:
            rep.problems.append(f"{rel}: lists no crates")
        for name, version, lic in crates:
            ok, why = verdict(name, lic, exceptions)
            if not ok:
                rep.problems.append(f"{rel}: {name} {version}: {why}")
    return notices


def report(a, rep, notices, root):
    gh = os.environ.get("GITHUB_ACTIONS") == "true"
    paid = a.non_paid is None
    print(f"artefact: {a.artefact}")
    if paid:
        print("artefact class: PAID (strict: every runtime finding fails)")
    else:
        print("artefact class: NON-PAID (never sold). Reason: " + a.non_paid)
    for p in notices:
        print(f"crate notice: {os.path.relpath(p, root)}")
    for n in rep.notes:
        print(f"note: {n}")
    for w in dict.fromkeys(rep.wrappers):
        print(f"wrapper: {w}")
    for h, where in sorted(rep.helpers.items()):
        state = "ships in this artefact" if h in rep.shipped_names else "not shipped"
        print(f"helper program: {h} named by {', '.join(sorted(set(where)))}; {state}")
    if rep.reached_ok:
        print(f"runtime names with licence data that passes: {rep.reached_ok}")
    for x in rep.allowed_seen:
        print(f"allowlisted runtime name: {x}")
    for o in rep.optional:
        print(f"optional dependency: {o}")
    for f in rep.runtime:
        if paid:
            rep.problems.append(f"runtime: {f}")
        else:
            print(f"ACCEPTED for this NON-PAID artefact only (runtime): {f}")
            if gh:
                print(f"::warning title=Non-paid artefact reaches a forbidden component::{f}. "
                      f"Accepted only because: {a.non_paid}")
    if rep.pending:
        by_id = {}
        for pid, text, lib in rep.pending:
            by_id.setdefault((pid, text), []).append(lib)
        for (pid, text), libs in sorted(by_id.items()):
            print("")
            if pid in rep.pending_runtime_ids:
                print(f"OPEN DECISION [{pid}]: {len(libs)} programs this artefact reaches, "
                      f"{text}. The decision is open; this is not an approval:")
                for lib in libs:
                    print(f"  reaches: {lib}")
                if gh:
                    print(f"::warning title=Program reached, decision open [{pid}]::"
                          f"{', '.join(l.split(' ')[0] for l in libs)}: {text}")
                continue
            gpl = [lib for lib in libs if gpl_forced(lib[lib.find("(") + 1:lib.rfind(")")])]
            what = f"{len(libs)} GPL libraries" if len(gpl) == len(libs) else \
                f"{len(libs)} libraries outside the crate rule ({len(gpl)} GPL)"
            print(f"OPEN DECISION [{pid}]: {what} ship in this artefact, "
                  f"{text}. The decision is open; this is not an approval:")
            for lib in libs:
                print(f"  {'GPL' if lib in gpl else 'non-crate'}: {lib}")
            if gh:
                print(f"::warning title=GPL libraries ship, decision open [{pid}]::"
                      f"{len(libs)} GPL libraries ship ({', '.join(l.split(' ')[0] for l in libs)}): {text}")
        print("")
    if rep.problems:
        print(f"paid-bundle check FAILED for {a.artefact}:")
        for p in rep.problems:
            print(f"  {p}")
        sys.exit(1)
    print(f"paid-bundle check passed for {a.artefact}"
          + ("" if paid else " (as a NON-PAID artefact)"))


def check(a):
    if a.non_paid is not None and not a.non_paid.strip():
        sys.exit("--non-paid needs the reason, in words")
    exceptions = read_exceptions(a.exceptions)
    target = a.artefact
    rep = Report()
    with tempfile.TemporaryDirectory() as tmp:
        if os.path.isdir(target):
            root = target
        elif tarfile.is_tarfile(target):
            with tarfile.open(target) as t:
                for m in t.getmembers():
                    if m.isdev() or os.path.isabs(m.name) or ".." in m.name.split("/"):
                        sys.exit(f"refusing unsafe member {m.name!r} in {target}")
                    if (m.issym() or m.islnk()) and (os.path.isabs(m.linkname)
                                                     or ".." in m.linkname.split("/")):
                        # A link out of the tree is listed by name but not followed.
                        m.linkname = ""
                        m.type = tarfile.REGTYPE
                        m.size = 0
                    if hasattr(tarfile, "tar_filter"):
                        t.extract(m, tmp, filter="tar")
                    else:
                        t.extract(m, tmp)
            root = tmp
        else:
            sys.exit(f"not a directory or tar archive: {target}")
        notices = check_tree(root, exceptions, rep)
        for d in a.deps or []:
            check_deps(read_tsv_deps(d), exceptions, rep)
        judge_deps(exceptions, rep)
        for m in a.licence_map or []:
            with open(m, encoding="utf-8") as f:
                for line in f:
                    parts = line.rstrip("\n").split("\t")
                    if parts[0]:
                        rep.licence_map[parts[0]] = parts[1].strip() if len(parts) > 1 else ""
        if a.closure:
            own = re.sub(r"^[0-9a-z]{32}-", "", os.path.basename(os.path.normpath(target)))
            for name, lic in read_closure(a.closure):
                if name == own:
                    continue  # the artefact itself: its own licence, LICENSE.md
                rep.reached.append((name, lic or rep.licence_map.get(name, ""),
                                    "runtime closure"))
        collect_reached(rep)
        judge_reached(exceptions, rep)
        report(a, rep, notices, root)


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    g = sub.add_parser("generate")
    g.add_argument("--bin", action="append", required=True)
    g.add_argument("--target")
    g.add_argument("--manifest-path", default="Cargo.toml")
    g.add_argument("--exceptions")
    g.add_argument("--cargo-arg", action="append")
    g.add_argument("out")
    c = sub.add_parser("check")
    c.add_argument("--exceptions")
    c.add_argument("--deps", action="append", help="name<TAB>licence<TAB>via per line")
    c.add_argument("--closure", help="one store path per line, optionally <TAB>licence")
    c.add_argument("--licence-map", action="append",
                   help="store name<TAB>licence per line (nix/licence-map.nix)")
    c.add_argument("--non-paid", metavar="REASON",
                   help="mark an artefact that is never sold; runtime findings are then "
                        "reported as accepted with this reason")
    c.add_argument("artefact")
    a = ap.parse_args()
    generate(a) if a.cmd == "generate" else check(a)


if __name__ == "__main__":
    main()
