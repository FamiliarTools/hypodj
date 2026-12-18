#!/usr/bin/env python3
"""Tests for third-party-licences.py: the licence rule, and the paid-bundle
check against planted examples in throwaway directories (nothing planted is
ever committed). The generate test needs `cargo` and runs offline against a
tiny throwaway workspace with path dependencies; it is skipped without cargo.

    python3 packaging/scripts/test_third_party_licences.py
"""
import importlib.util
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "third-party-licences.py")
spec = importlib.util.spec_from_file_location("tpl", SCRIPT)
tpl = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tpl)

GOOD_NOTICE = """Third-party Rust crates compiled into this package

========================================================================
Crate: serde 1.0.0
Licence: MIT OR Apache-2.0
Source: https://crates.io/crates/serde/1.0.0
Licence file LICENSE-MIT: text 1

========================================================================
Crate: ring 0.17.0
Licence: Apache-2.0 AND ISC
Source: https://crates.io/crates/ring/0.17.0
"""


def run(*args):
    return subprocess.run([sys.executable, SCRIPT] + list(args),
                          capture_output=True, text=True)


class Rule(unittest.TestCase):
    def test_expressions(self):
        cases = {
            "MIT": True,
            "MIT OR Apache-2.0": True,
            "MIT/Apache-2.0": True,
            "Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT": True,
            "(MIT OR Apache-2.0) AND Unicode-3.0": True,
            "MPL-2.0": True,
            "GPL-3.0-only": False,
            "AGPL-3.0-or-later": False,
            "LGPL-2.1": False,
            "MIT AND GPL-2.0": False,
            "GPL-2.0 OR MIT": True,
            "CC-BY-NC-SA-4.0": False,
            "MIT OR CC-BY-NC-4.0": True,
            "Apache-2.0 WITH Classpath-exception-2.0": False,
            "": None,
            "MIT AND": None,
            "(MIT": None,
        }
        for expr, want in cases.items():
            self.assertEqual(tpl.allowed(expr), want, expr)

    def test_gpl_forced(self):
        cases = {
            "GPL-2.0-or-later": True,
            "GPL-2.0-or-later AND LGPL-2.1-or-later": True,
            "0BSD AND GPL-2.0-or-later": True,
            "MIT OR MPL-2.0 OR LGPL-2.1-or-later OR GPL-2.0-or-later": False,
            "(BSD-3-Clause OR GPL-2.0-only) AND BSD-2-Clause AND MIT": False,
            "GPL-2.0-only OR FTL": False,
            "LGPL-2.1-or-later": False,
            "LGPL-2.1-or-later (declared); GPL-3.0-or-later (from its build flags)": True,
        }
        for expr, want in cases.items():
            self.assertEqual(tpl.gpl_forced(expr), want, expr)

    def test_exception_needs_exact_licence(self):
        exc = tpl.Exceptions()
        exc.crates[("libmpv2", "LGPL-2.1")] = "relinkable"
        self.assertTrue(tpl.verdict("libmpv2", "LGPL-2.1", exc)[0])
        self.assertFalse(tpl.verdict("libmpv2", "LGPL-3.0", exc)[0])
        self.assertFalse(tpl.verdict("other", "LGPL-2.1", exc)[0])
        self.assertFalse(tpl.verdict("x", "", exc)[0])


class Fixture(unittest.TestCase):
    """A clean staged bundle in a throwaway directory, and helpers. No tests."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="tpl-test-")
        self.stage = os.path.join(self.tmp, "hypodj-0.0.0-test")
        os.makedirs(os.path.join(self.stage, "bin"))
        self.write("bin/hypodj", "\x7fELF fake")
        self.write("LICENSE.md", "Functional Source License, Version 1.1, MIT Future License\n")
        self.write(tpl.NOTICE_NAME, GOOD_NOTICE)

    def tearDown(self):
        shutil.rmtree(self.tmp)

    def write(self, rel, text):
        p = os.path.join(self.stage, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w") as f:
            f.write(text)

    def check(self, *extra):
        return run("check", *extra, self.stage)

    def exc(self, text):
        path = os.path.join(self.tmp, "exc.txt")
        with open(path, "w") as f:
            f.write(text)
        return path

    def write_bin(self, rel, text):
        p = os.path.join(self.stage, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "wb") as f:
            f.write(text.encode("latin-1"))

    def plant_exe(self, rel, text):
        self.write(rel, text)
        os.chmod(os.path.join(self.stage, rel), 0o755)

    def assertFails(self, needle, *extra):
        r = self.check(*extra)
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn(needle, r.stdout)



class Check(Fixture):
    def test_clean_bundle_passes(self):
        r = self.check()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("passed", r.stdout)

    def test_clean_tarball_passes(self):
        tgz = os.path.join(self.tmp, "b.tar.gz")
        with tarfile.open(tgz, "w:gz") as t:
            t.add(self.stage, arcname=os.path.basename(self.stage))
        r = run("check", tgz)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_planted_model_in_tarball_fails(self):
        self.write("share/hypodj/models/voice_instrumental-discogs-effnet-1.pb", "weights")
        tgz = os.path.join(self.tmp, "b.tar.gz")
        with tarfile.open(tgz, "w:gz") as t:
            t.add(self.stage, arcname=os.path.basename(self.stage))
        r = run("check", tgz)
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("model weights", r.stdout)

    def test_planted_weights_by_type_fail(self):
        for ext in (".onnx", ".h5", ".gguf", ".safetensors", ".tflite"):
            with self.subTest(ext=ext):
                self.write("share/m" + ext, "weights")
                self.assertFails("model weights")
                os.remove(os.path.join(self.stage, "share/m" + ext))

    def test_planted_essentia_fails(self):
        self.write("bin/essentia_streaming_extractor_music", "binary")
        self.assertFails("runtime: ships bin/essentia_streaming_extractor_music")

    def test_planted_gpu_daemon_fails(self):
        self.write("libexec/gpud", "binary")
        self.assertFails("runtime: ships libexec/gpud")

    def test_planted_nc_licence_text_fails(self):
        self.write("share/doc/models/LICENSE",
                   "Attribution-NonCommercial-ShareAlike 4.0 International\n")
        self.assertFails("non-commercial")

    def test_licence_text_in_any_shipped_text_file_fails(self):
        # Review of 4fa3910: the scan read only licence-named files.
        self.write("share/doc/agpl-3.0.txt", "                    GNU AFFERO GENERAL PUBLIC LICENSE\n"
                   "                       Version 3, 19 November 2007\n")
        self.assertFails("AGPL licence text: share/doc/agpl-3.0.txt")
        os.remove(os.path.join(self.stage, "share/doc/agpl-3.0.txt"))
        self.write("share/doc/models.md", "Attribution-NonCommercial-ShareAlike 4.0 International\n\n"
                   "Creative Commons Corporation is not a law firm.\n")
        self.assertFails("non-commercial (CC BY-NC) licence text: share/doc/models.md")
        os.remove(os.path.join(self.stage, "share/doc/models.md"))
        # In a notice file too.
        self.write("THIRD-PARTY-NOTICES.txt", "GNU AFFERO GENERAL PUBLIC LICENSE\nVersion 3\n")
        self.assertFails("AGPL licence text: THIRD-PARTY-NOTICES.txt")
        os.remove(os.path.join(self.stage, "THIRD-PARTY-NOTICES.txt"))
        # What we legitimately ship does not trip it: the GPL-3.0 text (inside the
        # LGPL-3.0 text, which names the Affero licence in its section 13), and a
        # short mention of the model licence in a comment.
        with open(os.path.join(HERE, "..", "licences", "LGPL-3.0-only.txt")) as f:
            self.write("share/doc/lgpl.txt", f.read())
        self.write("share/hypodj/notes.py", "# The models are CC BY-NC-SA 4.0, fetched by the user, never shipped.\n")
        self.write_bin("bin/blob", "\x7fELF..GNU AFFERO GENERAL PUBLIC LICENSE..")
        r = self.check()
        self.assertNotIn("licence text", r.stdout)

    def test_planted_agpl_licence_text_fails(self):
        self.write("share/doc/x/COPYING", "GNU AFFERO GENERAL PUBLIC LICENSE\nVersion 3\n")
        self.assertFails("AGPL")

    def test_planted_agpl_crate_fails(self):
        self.write(tpl.NOTICE_NAME, GOOD_NOTICE +
                   "\nCrate: planted 0.1.0\nLicence: AGPL-3.0-only\nSource: x\n")
        self.assertFails("planted 0.1.0: licence not allowed")

    def test_planted_unknown_licence_fails(self):
        self.write(tpl.NOTICE_NAME, GOOD_NOTICE +
                   "\nCrate: planted 0.1.0\nLicence: unknown\nSource: x\n")
        self.assertFails("planted 0.1.0: no licence declared")

    def test_a_crate_entry_can_never_excuse_agpl_or_non_commercial(self):
        # Review of b816f0d: crate entries were never validated.
        for lic in ("AGPL-3.0-only", "CC-BY-NC-SA-4.0", "SSPL-1.0", "LicenseRef-Proprietary",
                    "unknown", "EPL-2.0"):
            with self.subTest(lic=lic):
                self.write(tpl.NOTICE_NAME, GOOD_NOTICE + f"\nCrate: evil 1.0.0\nLicence: {lic}\nSource: x\n")
                self.assertFails("evil 1.0.0")
                r = self.check("--exceptions", self.exc(f"crate\tevil\t{lic}\tfine\n"))
                self.assertNotEqual(r.returncode, 0, r.stdout)
                self.assertIn("crate entry rejected", r.stderr)
                self.assertNotIn("passed", r.stdout)
                # generate refuses the same file before running anything.
                out = os.path.join(self.tmp, "out.txt")
                g = run("generate", "--bin", "x", "--exceptions", self.exc(f"crate\tevil\t{lic}\tfine\n"), out)
                self.assertNotEqual(g.returncode, 0)
                self.assertIn("crate entry rejected", g.stderr)
                self.assertFalse(os.path.exists(out))
        for line in ("crate\tessentia\tMIT\tfine\n", "crate\tgpud-1.0\tMIT\tfine\n",
                     "crate\tevil\tLGPL-2.1\tit is AGPL-3.0 really\n", "crate\tev*l\tLGPL-2.1\tx\n"):
            with self.subTest(line=line):
                r = self.check("--exceptions", self.exc(line))
                self.assertNotEqual(r.returncode, 0)
                self.assertIn("crate entry rejected", r.stderr)
        # The real libmpv2 and libmpv2-sys entries still load and pass.
        exc = tpl.read_exceptions(os.path.join(HERE, "..", "licence-exceptions.txt"))
        self.assertEqual(sorted(exc.crates), [("libmpv2", "LGPL-2.1"), ("libmpv2-sys", "LGPL-2.1")])
        self.write(tpl.NOTICE_NAME, GOOD_NOTICE + "\nCrate: libmpv2 4.1.0\nLicence: LGPL-2.1\nSource: x\n"
                   "\nCrate: libmpv2-sys 4.0.1\nLicence: LGPL-2.1\nSource: x\n")
        r = self.check("--exceptions", os.path.join(HERE, "..", "licence-exceptions.txt"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        # Even an entry built in code cannot excuse a forbidden licence.
        e = tpl.Exceptions()
        e.crates[("evil", "AGPL-3.0-only")] = "fine"
        self.assertFalse(tpl.verdict("evil", "AGPL-3.0-only", e)[0])

    def test_a_crate_entry_is_held_to_the_crate_rule(self):
        # Lead decision on 4f9090c: crates are linked into the paid binaries.
        for lic in ("GPL-3.0-only", "GPL-2.0-or-later", "GPL-2.0-only", "LGPL-2.1-or-later",
                    "MPL-1.1", "AGPL-3.0-only", "CC-BY-NC-SA-4.0"):
            with self.subTest(lic=lic):
                r = self.check("--exceptions", self.exc(f"crate\tsomecrate\t{lic}\treviewed\n"))
                self.assertNotEqual(r.returncode, 0, r.stdout)
                self.assertIn("crate entry rejected", r.stderr)
                out = os.path.join(self.tmp, "out.txt")
                g = run("generate", "--bin", "x", "--exceptions",
                        self.exc(f"crate\tsomecrate\t{lic}\treviewed\n"), out)
                self.assertNotEqual(g.returncode, 0)
                self.assertFalse(os.path.exists(out))
        # LGPL-2.1 only for the two known crates, by exact name.
        r = self.check("--exceptions", self.exc("crate\tlibmpv3\tLGPL-2.1\treviewed\n"))
        self.assertIn("is not one of the known crate exceptions", r.stderr)
        r = self.check("--exceptions", self.exc("crate\tlibmpv2\tLGPL-2.1-or-later\treviewed\n"))
        self.assertNotEqual(r.returncode, 0)
        r = self.check("--exceptions", self.exc("crate\tlibmpv2\tLGPL-2.1\treviewed\n"
                                                 "crate\tlibmpv2-sys\tLGPL-2.1\treviewed\n"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_lgpl_crate_needs_exception(self):
        self.write(tpl.NOTICE_NAME, GOOD_NOTICE +
                   "\nCrate: libmpv2 4.1.0\nLicence: LGPL-2.1\nSource: x\n")
        self.assertFails("libmpv2 4.1.0: licence not allowed")
        exc = self.exc("# reviewed\ncrate\tlibmpv2\tLGPL-2.1\tsource is public, relinkable\n")
        r = self.check("--exceptions", exc)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    DYLIBS = ("Library             Package       Licence (as declared)\n"
              "------------------  ------------  ---------------------\n"
              "libmpv.2.dylib      mpv 0.42.0    GPL-2.0-or-later AND LGPL-2.1-or-later\n"
              "libavcodec.63.dylib  ffmpeg 9.1   GPL-3.0-or-later\n"
              "libplacebo.dylib    libplacebo 7  ISC\n")
    PENDING = ("pending\tmacos-gpl-dylibs\tlibmpv.*.dylib libavcodec.*.dylib\t"
               "pending Guilherme's open macOS licence decision\n")

    def test_gpl_dylibs_under_pending_exception_pass_loudly(self):
        self.write("THIRD-PARTY-NOTICES.txt", self.DYLIBS)
        r = self.check("--exceptions", self.exc(self.PENDING))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("OPEN DECISION [macos-gpl-dylibs]: 2 GPL libraries ship", r.stdout)
        self.assertIn("pending Guilherme's open macOS licence decision", r.stdout)
        self.assertIn("GPL: libmpv.2.dylib", r.stdout)
        self.assertIn("GPL: libavcodec.63.dylib", r.stdout)
        self.assertNotIn("libplacebo", r.stdout)

    def test_removing_the_pending_entry_fails(self):
        self.write("THIRD-PARTY-NOTICES.txt", self.DYLIBS)
        r = self.check()
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("GPL bundled library with no pending exception naming it: libmpv.2.dylib", r.stdout)
        self.assertIn("libavcodec.63.dylib", r.stdout)

    def test_planted_gpl_dylib_outside_the_pending_globs_fails(self):
        self.write("THIRD-PARTY-NOTICES.txt", self.DYLIBS +
                   "libplanted.1.dylib  planted 1     GPL-3.0-only\n")
        r = self.check("--exceptions", self.exc(self.PENDING))
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("no pending exception naming it: libplanted.1.dylib", r.stdout)

    def test_crate_exception_does_not_cover_a_dylib(self):
        self.write("THIRD-PARTY-NOTICES.txt", self.DYLIBS)
        r = self.check("--exceptions", self.exc("crate\tlibmpv\tGPL-2.0-or-later\tno\n"))
        self.assertEqual(r.returncode, 1, r.stdout)

    def test_planted_agpl_or_unknown_dylib_fails(self):
        for row in ("libplanted.dylib    planted 1     AGPL-3.0-only\n",
                    "libmystery.dylib    unknown       unknown\n"):
            with self.subTest(row=row):
                self.write("THIRD-PARTY-NOTICES.txt", self.DYLIBS + row)
                r = self.check("--exceptions", self.exc(self.PENDING))
                self.assertEqual(r.returncode, 1, r.stdout)
                self.assertIn("bundled library not allowed: " + row.split()[0], r.stdout)

    # Runtime reach: what the artefact execs or depends on.

    WRAPPER = ("#! /bin/bash -e\n"
               "PATH=/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-essentia-extractor-2.1/bin${PATH:+':'}$PATH\n"
               "exec -a \"$0\" \"/x/bin/.hypodj-wrapped\" \"$@\"\n")
    REASON = "the Nix flake is never sold; test reason"

    def test_planted_path_wrapped_essentia_fails_paid(self):
        self.plant_exe("bin/hypodj", self.WRAPPER)
        r = self.check()
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("artefact class: PAID", r.stdout)
        self.assertIn("runtime: bin/hypodj names essentia", r.stdout)

    def test_planted_exec_of_essentia_in_a_script_fails_paid(self):
        self.plant_exe("bin/analyse", "#!/bin/sh\nexec essentia_streaming_extractor_music \"$1\" out.json\n")
        self.assertFails("runtime: bin/analyse names essentia")

    def test_planted_essentia_name_in_a_binary_fails_paid(self):
        self.write("bin/hypodj", "\x7fELF......\0run essentia_streaming_extractor_music\0")
        self.assertFails("binary bin/hypodj carries the executable name essentia_")

    def test_english_essential_is_not_essentia(self):
        # libbrotlicommon carries Brotli's dictionary, which has "essential".
        self.write("lib/libbrotlicommon.1.dylib", "\xcf\xfa\xed\xfe..essentially essential\0")
        self.plant_exe("bin/dj", "#!/bin/sh\n# essential setup\nexec true\n")
        r = self.check()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_planted_hypodj_mir_fails_paid(self):
        self.plant_exe("bin/hypodj-mir", "\x7fELF fake")
        self.assertFails("runtime: ships bin/hypodj-mir")

    def test_planted_mir_tf_fails_paid(self):
        # mir_tf.py is AGPL-3.0-or-later (it imports the essentia module).
        self.write("share/hypodj/mir_tf.py", "import essentia\n")
        self.assertFails("runtime: ships share/hypodj/mir_tf.py")

    def test_planted_service_exec_of_gpu_daemon_fails_paid(self):
        self.write("share/systemd/user/x.service", "[Service]\nExecStart=/usr/bin/spirivia-gpud\n")
        self.assertFails("runtime: share/systemd/user/x.service names spirivia-gpud")

    def test_planted_essentia_under_non_paid_marking_passes_with_reason(self):
        self.plant_exe("bin/hypodj", self.WRAPPER)
        self.plant_exe("bin/hypodj-mir", "\x7fELF fake")
        r = self.check("--non-paid", self.REASON)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("artefact class: NON-PAID (never sold). Reason: " + self.REASON, r.stdout)
        self.assertIn("ACCEPTED for this NON-PAID artefact only (runtime): bin/hypodj names essentia", r.stdout)
        self.assertIn("ACCEPTED for this NON-PAID artefact only (runtime): ships bin/hypodj-mir", r.stdout)
        self.assertIn("(as a NON-PAID artefact)", r.stdout)

    def test_non_paid_needs_a_reason(self):
        r = self.check("--non-paid", " ")
        self.assertNotEqual(r.returncode, 0)

    def test_non_paid_does_not_relax_weights_or_crates(self):
        self.write("share/m.onnx", "weights")
        r = self.check("--non-paid", self.REASON)
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("model weights", r.stdout)

    def test_planted_agpl_package_in_closure_fails_paid(self):
        closure = os.path.join(self.tmp, "closure")
        with open(closure, "w") as f:
            f.write("/nix/store/00000000000000000000000000000000-glibc-2.42\tLGPL-2.1-or-later\n"
                    "/nix/store/11111111111111111111111111111111-planted-daemon-1.0\tAGPL-3.0-or-later\n")
        r = self.check("--closure", closure)
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("runtime: reaches planted-daemon-1.0 (runtime closure), which is AGPL-3.0-or-later", r.stdout)
        r = self.check("--closure", closure, "--non-paid", self.REASON)
        self.assertEqual(r.returncode, 0, r.stdout)
        self.assertIn("ACCEPTED for this NON-PAID artefact only (runtime): reaches planted-daemon", r.stdout)
        # Licence data from a licence map works the same way.
        with open(closure, "w") as f:
            f.write("/nix/store/11111111111111111111111111111111-planted-daemon-1.0\n")
        lmap = os.path.join(self.tmp, "map.tsv")
        with open(lmap, "w") as f:
            f.write("planted-daemon-1.0\tAGPL-3.0-only\n")
        self.assertFails("reaches planted-daemon-1.0 (runtime closure), which is AGPL-3.0-only",
                         "--closure", closure, "--licence-map", lmap)

    def test_unknown_closure_member_is_denied_paid_and_listed_non_paid(self):
        closure = os.path.join(self.tmp, "closure")
        with open(closure, "w") as f:
            f.write("/nix/store/55555555555555555555555555555555-mystery-1.0\n")
        self.assertFails("reaches mystery-1.0 (runtime closure): no licence data and not on the "
                         "allowlist (deny by default)", "--closure", closure)
        r = self.check("--closure", closure, "--non-paid", self.REASON)
        self.assertEqual(r.returncode, 0, r.stdout)
        self.assertIn("ACCEPTED for this NON-PAID artefact only (runtime): reaches mystery-1.0", r.stdout)
        r = self.check("--closure", closure, "--exceptions",
                       self.exc("allow\tmystery-*\tMIT\tmay-ship\tread its LICENSE\n"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("allowlisted as mystery-*, recorded licence MIT (may-ship; read its LICENSE)", r.stdout)

    def test_unknown_helper_with_no_licence_data_fails_until_allowlisted(self):
        # An unknown helper a shipped service starts, and one a wrapper puts on PATH.
        self.write("share/systemd/user/x.service", "[Service]\nExecStart=/usr/bin/mystery-helper --serve\n")
        self.plant_exe("bin/dj", "#! /bin/bash -e\nPATH='/nix/store/"
                       "66666666666666666666666666666666-oddtool-2.0/bin'\nexec /x/.dj-wrapped\n")
        r = self.check()
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("reaches mystery-helper (started by share/systemd/user/x.service): no licence "
                      "data and not on the allowlist (deny by default)", r.stdout)
        self.assertIn("reaches oddtool-2.0 (wrapper bin/dj: PATH): no licence data", r.stdout)
        exc = self.exc("allow\tmystery-helper\tApache-2.0\tmay-ship\treviewed\nallow\toddtool-*\tGPL-3.0-only\tmay-ship\treviewed\n")
        r = self.check("--exceptions", exc)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("allowlisted runtime name: mystery-helper (started by share/systemd/user/x.service)", r.stdout)
        # A service starting a shipped binary needs no entry.
        self.write("share/systemd/user/x.service", "[Service]\nExecStart=%h/.local/bin/hypodj\n")
        os.remove(os.path.join(self.stage, "bin/dj"))
        r = self.check()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_plist_dbus_and_desktop_programs_are_judged(self):
        self.write("share/hypodj/x.plist.in", "<plist><dict><key>ProgramArguments</key>\n  <array>\n"
                   "    <string>@PREFIX@/bin/hypodj</string>\n  </array></dict></plist>\n")
        self.write("share/dbus-1/services/x.service", "[D-BUS Service]\nExec=@bindir@/hypodj\n")
        self.write("share/applications/x.desktop", "[Desktop Entry]\nExec=hypodj\n")
        # Homebrew's generated unit quotes the program and its arguments.
        self.write("sh.brew.hypodj.service", "[Service]\nExecStart=\"/opt/homebrew/opt/hypodj/bin/hypodj\" "
                   "\"/Users/runner/.config/hypodj/config.toml\"\n")
        r = self.check()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.write("share/hypodj/x.plist.in", "<plist><dict><key>ProgramArguments</key>\n  <array>\n"
                   "    <string>/opt/odd/bin/oddd</string>\n  </array></dict></plist>\n")
        self.write("share/applications/x.desktop", "[Desktop Entry]\nExec=essentia_streaming_extractor_music %f\n")
        r = self.check()
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("reaches oddd (started by share/hypodj/x.plist.in): no licence data", r.stdout)
        self.assertIn("reaches essentia_streaming_extractor_music (started by share/applications/x.desktop)",
                      r.stdout)

    REPO_EXC = os.path.join(HERE, "..", "licence-exceptions.txt")

    def test_lead_probe_shipped_never_shipped_helpers_fail_paid(self):
        # The lead's probe on 2ed1731: a binary naming the helper, and the helper shipped.
        for rel, name in (("bin/songrec", "songrec"), ("bin/claude", "claude"),
                          ("libexec/claude-code", "claude-code"),
                          ("share/hypodj/tools/songrec", "songrec"),
                          ("lib/node_modules/claude-code/cli.js", "claude-code"),
                          ("bin/ffmpeg", "ffmpeg"), ("bin/ssh", "ssh")):
            with self.subTest(rel=rel):
                self.plant_exe("bin/hypodj", "\x7fELF..\0songrec\0claude\0")
                self.plant_exe(rel, "\x7fELF fake helper")
                r = self.check("--exceptions", self.REPO_EXC)
                self.assertEqual(r.returncode, 1, r.stdout)
                self.assertIn(f"allow entry {name} marks never-shipped", r.stdout)
                top = rel.split("/")[0]
                if top == "bin":
                    os.remove(os.path.join(self.stage, rel))
                else:
                    shutil.rmtree(os.path.join(self.stage, top))
        # Without them the same tree passes: the helpers are only named.
        r = self.check("--exceptions", self.REPO_EXC)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("helper program: songrec named by bin/hypodj; not shipped", r.stdout)

    def test_never_shipped_under_non_paid_is_listed_not_hidden(self):
        self.plant_exe("bin/songrec", "\x7fELF fake helper")
        r = self.check("--exceptions", self.REPO_EXC, "--non-paid", self.REASON)
        self.assertEqual(r.returncode, 0, r.stdout)
        self.assertIn("ACCEPTED for this NON-PAID artefact only (runtime): ships bin/songrec, which "
                      "allow entry songrec marks never-shipped", r.stdout)

    def test_shipped_unknown_helper_is_judged_and_denied(self):
        self.plant_exe("libexec/hypodj/mystery-helper", "\x7fELF fake")
        self.plant_exe("share/hypodj/run-me.sh", "#!/bin/sh\nexit 0\n")
        r = self.check()
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("reaches mystery-helper (shipped executable libexec/hypodj/mystery-helper): no "
                      "licence data and not on the allowlist as may-ship (deny by default)", r.stdout)
        self.assertIn("reaches run-me.sh (shipped executable share/hypodj/run-me.sh)", r.stdout)
        # A never-shipped entry can never cover a shipped executable.
        r = self.check("--exceptions", self.exc("allow\tmystery-helper\tMIT\tnever-shipped\tx\n"
                                                 "allow\trun-me.sh\tMIT\tmay-ship\tours\n"))
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("ships libexec/hypodj/mystery-helper, which allow entry mystery-helper marks "
                      "never-shipped", r.stdout)
        r = self.check("--exceptions", self.exc("allow\tmystery-helper\tMIT\tmay-ship\treviewed\n"
                                                 "allow\trun-me.sh\tMIT\tmay-ship\tours\n"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("mystery-helper (shipped executable libexec/hypodj/mystery-helper): no licence "
                      "data; allowlisted as mystery-helper, recorded licence MIT (may-ship; reviewed)", r.stdout)

    def test_product_binaries_libraries_and_data_are_not_helpers(self):
        for b in ("hypodj", "djc", "dj", "dj-gui", "dj-mcp", "dj-search-provider", "djq",
                  "hypodj-install-launchd", ".dj-wrapped", ".hypodj-wrapped"):
            self.plant_exe(f"bin/{b}", "\x7fELF product")
        self.plant_exe("lib/libmpv.so.2", "\x7fELF library")
        dylib = "\xcf\xfa\xed\xfe\x0c\x00\x00\x01\x00\x00\x00\x00\x06\x00\x00\x00"
        self.write_bin("lib/libmpv.2.dylib", dylib)
        self.write_bin("Contents/Frameworks/Sparkle.framework/Versions/A/Sparkle", dylib)
        self.write("share/doc/hypodj/notes.txt", "text, not executable\n")
        # The libraries are judged by their notice rows (finding 3), not as helpers.
        self.write("THIRD-PARTY-NOTICES.txt", "libmpv.so.2         mpv 0.42.0    MIT\n"
                   "libmpv.2.dylib      mpv 0.42.0    MIT\n")
        exc = self.exc("allow\tSparkle\tMIT\tmay-ship\ta bundled framework, reviewed\n")
        r = self.check("--exceptions", exc)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertNotIn("shipped executable", r.stdout)
        # A Mach-O executable that is not the product's is a helper.
        self.write_bin("Contents/MacOS/other",
                       "\xcf\xfa\xed\xfe\x0c\x00\x00\x01\x00\x00\x00\x00\x02\x00\x00\x00")
        self.assertFails("reaches other (shipped executable Contents/MacOS/other)")

    def test_allow_entry_needs_a_valid_scope(self):
        r = self.check("--exceptions", self.exc("allow\tmystery\tMIT\tsometimes\treviewed\n"))
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("scope 'sometimes' is not one of never-shipped, os-provided, may-ship", r.stderr)

    def test_allow_entry_with_a_forbidden_licence_or_name_is_rejected(self):
        for line, why in (
                ("allow\tmystery\tAGPL-3.0-only\tmay-ship\treviewed\n", "is AGPL, non-commercial or nonfree"),
                ("allow\tmystery\tunfree\tmay-ship\treviewed\n", "is AGPL, non-commercial or nonfree"),
                ("allow\tmystery\tsee site\tmay-ship\treviewed\n", "is not an SPDX expression"),
                ("allow\tmystery\tMIT\tmay-ship\tit is AGPL-3.0 really\n", "the reason names"),
                ("allow\tessentia-extractor\tMIT\tmay-ship\treviewed\n", "would cover a forbidden component"),
                ("allow\tessentia-extractor-*\tMIT\tmay-ship\treviewed\n", "would cover a forbidden component"),
                ("allow\t*\tMIT\tmay-ship\treviewed\n", "would cover a forbidden component"),
                ("allow\thypodj-mir\tMIT\tmay-ship\treviewed\n", "would cover a forbidden component"),
                ("allow\tspirivia-*\tMIT\tmay-ship\treviewed\n", "would cover a forbidden component"),
                ("allow\tmystery\tMIT\n", "want crate")):
            with self.subTest(line=line):
                r = self.check("--exceptions", self.exc(line))
                self.assertNotEqual(r.returncode, 0, r.stdout)
                self.assertIn(why, r.stdout + r.stderr)
                self.assertNotIn("passed", r.stdout)

    def test_planted_essentia_in_closure_by_name_fails_paid(self):
        closure = os.path.join(self.tmp, "closure")
        with open(closure, "w") as f:
            f.write("/nix/store/22222222222222222222222222222222-essentia-extractor-2.1_beta2\n")
        r = self.check("--closure", closure)
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("runtime: reaches essentia-extractor-2.1_beta2 (runtime closure)", r.stdout)

    def test_planted_aur_optdepend_on_essentia_fails(self):
        self.write(".PKGINFO", "pkgname = hypodj-git\ndepend = glibc\n"
                   "optdepend = essentia-extractor: feature analysis\n")
        self.write("LICENSE.md", "FSL")
        r = self.check()
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("runtime dependency essentia-extractor", r.stdout)

    def test_planted_agpl_and_unknown_deps_fail(self):
        deps = os.path.join(self.tmp, "deps.tsv")
        with open(deps, "w") as f:
            f.write("mpv\tMIT\twrapper\nplanted\tAGPL-3.0-only\twrapper\n")
        r = self.check("--deps", deps)
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("runtime dependency planted is AGPL-3.0-only", r.stdout)
        self.assertNotIn("runtime dependency mpv", r.stdout)
        self.assertIn("note: dependency mpv (MIT) via wrapper", r.stdout)
        with open(deps, "w") as f:
            f.write("songrec\t\tdepend\n")
        self.assertFails("runtime dependency songrec via depend: no licence data, and no allow entry "
                         "records it", "--deps", deps)
        r = self.check("--deps", deps, "--exceptions",
                       self.exc("dep\tsongrec\tGPL-3.0-only\tupstream LICENSE read by a reviewer\n"))
        self.assertEqual(r.returncode, 0, r.stdout)
        self.assertIn("runtime dependency songrec: licence not readable here; recorded licence "
                      "GPL-3.0-only (reviewed: upstream LICENSE read by a reviewer)", r.stdout)

    def test_optional_dependency_without_licence_data_is_denied_unless_allowlisted(self):
        deps = os.path.join(self.tmp, "deps.tsv")
        with open(deps, "w") as f:
            f.write("claude-code\t\t.PKGINFO optdepend\nffmpeg\tMIT\t.PKGINFO optdepend\n")
        r = self.check("--deps", deps)
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("optional dependency claude-code via .PKGINFO optdepend: no licence data", r.stdout)
        self.assertIn("optional dependency: ffmpeg (MIT): optional, installed by the "
                      "user, not shipped", r.stdout)
        r = self.check("--deps", deps, "--exceptions",
                       self.exc("allow\tclaude-code\tApache-2.0\tnever-shipped\tseparate program\n"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("claude-code: optional, installed by the user, not shipped (.PKGINFO optdepend); "
                      "no licence data; allowlisted as claude-code: recorded licence "
                      "Apache-2.0 (never-shipped; separate program)", r.stdout)

    def test_optional_agpl_or_essentia_dependency_still_fails(self):
        deps = os.path.join(self.tmp, "deps.tsv")
        with open(deps, "w") as f:
            f.write("essentia-extractor\tAGPL-3.0-or-later\t.PKGINFO optdepend\n")
        self.assertFails("runtime: runtime dependency essentia-extractor", "--deps", deps)

    def test_helper_programs_named_by_binaries_are_denied_unless_allowlisted(self):
        self.plant_exe("bin/hypodj", "\x7fELF..\0ffmpeg\0-i\0songrec\0recognize\0ffmpegx\0")
        r = self.check()
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("runtime: reaches ffmpeg (helper named by bin/hypodj): no licence data and "
                      "not on the allowlist (deny by default)", r.stdout)
        self.assertIn("runtime: reaches songrec (helper named by bin/hypodj)", r.stdout)
        exc = self.exc("allow\tffmpeg\tLGPL-2.1-or-later AND GPL-2.0-or-later\tnever-shipped\tuser's ffmpeg\n"
                       "allow\tsongrec\tGPL-3.0-or-later\tnever-shipped\tuser's songrec\n")
        r = self.check("--exceptions", exc)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("allowlisted runtime name: ffmpeg (helper named by bin/hypodj): no licence data; "
                      "allowlisted as ffmpeg, recorded licence LGPL-2.1-or-later AND GPL-2.0-or-later "
                      "(never-shipped; user's ffmpeg)",
                      r.stdout)
        self.write("bin/ffmpeg", "\x7fELF..")
        r = self.check("--exceptions", exc)
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("helper program: ffmpeg named by bin/hypodj; ships in this artefact", r.stdout)
        self.assertIn("runtime: ships bin/ffmpeg, which allow entry ffmpeg marks never-shipped", r.stdout)

    def test_wrapper_path_entries_are_listed_and_judged(self):
        self.plant_exe("bin/dj", "#! /bin/bash -e\nexport LD_LIBRARY_PATH='/nix/store/"
                       "33333333333333333333333333333333-mpv-0.41.0/lib'${LD_LIBRARY_PATH:+':'}"
                       "$LD_LIBRARY_PATH\nexec /x/.dj-wrapped\n")
        r = self.check()
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("wrapper: bin/dj: LD_LIBRARY_PATH += mpv-0.41.0", r.stdout)
        self.assertIn("reaches mpv-0.41.0 (wrapper bin/dj: LD_LIBRARY_PATH): no licence data", r.stdout)
        lmap = os.path.join(self.tmp, "map.tsv")
        with open(lmap, "w") as f:
            f.write("mpv-0.41.0\tMIT\n")
        r = self.check("--licence-map", lmap)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("runtime names with licence data that passes: 1", r.stdout)
        self.plant_exe("bin/hypodj", self.WRAPPER)
        r = self.check("--licence-map", lmap)
        self.assertEqual(r.returncode, 1)
        self.assertIn("wrapper: bin/hypodj: PATH += essentia-extractor-2.1", r.stdout)

    def unreadable_dep(self, name="planted"):
        deps = os.path.join(self.tmp, "deps.tsv")
        with open(deps, "w") as f:
            f.write(f"{name}\t\tdepend\n")
        return deps

    def test_dep_exception_never_excuses_agpl(self):
        deps = os.path.join(self.tmp, "deps.tsv")
        with open(deps, "w") as f:
            f.write("planted\tAGPL-3.0-only\tx\n")
        r = self.check("--deps", deps, "--exceptions",
                       self.exc("dep\tplanted\tMIT\treviewed\n"))
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("runtime dependency planted is AGPL-3.0-only", r.stdout)

    def test_lead_probe_agpl_in_the_reason_or_recorded_licence_is_rejected(self):
        deps = self.unreadable_dep()
        for line, why in (
                ("dep\tplanted\tAGPL-3.0-only (reviewed)\n", "want crate"),
                ("dep\tplanted\tMIT\tAGPL-3.0-only (reviewed)\n", "the reason names an AGPL"),
                ("dep\tplanted\tAGPL-3.0-only\treviewed\n", "recorded licence AGPL-3.0-only is AGPL"),
                ("dep\tplanted\tCC-BY-NC-SA-4.0\treviewed\n", "is AGPL, non-commercial or nonfree"),
                ("dep\tplanted\tsee upstream\treviewed\n", "is not an SPDX expression"),
                ("dep\tplanted\tMIT AND\treviewed\n", "is not an SPDX expression")):
            with self.subTest(line=line):
                r = self.check("--deps", deps, "--exceptions", self.exc(line))
                self.assertNotEqual(r.returncode, 0, r.stdout)
                self.assertIn(why, r.stdout + r.stderr)
                self.assertNotIn("passed", r.stdout)

    def test_dep_entry_for_a_forbidden_name_is_rejected(self):
        for name in ("essentia-extractor", "essentia", "hypodj-mir", "mir_tf", "spirivia-gpud", "gpud",
                     "essentia_streaming_extractor_music"):
            with self.subTest(name=name):
                r = self.check("--deps", self.unreadable_dep(name), "--exceptions",
                               self.exc(f"dep\t{name}\tMIT\treviewed\n"))
                self.assertNotEqual(r.returncode, 0, r.stdout)
                self.assertIn("is a forbidden component", r.stderr)

    def test_dep_entry_does_not_apply_to_a_shipped_or_exec_d_helper(self):
        exc = self.exc("dep\tplanted\tMIT\treviewed\n")
        deps = self.unreadable_dep()
        r = self.check("--deps", deps, "--exceptions", exc)
        self.assertEqual(r.returncode, 0, r.stdout)
        self.write("bin/planted", "\x7fELF")
        self.assertFails("dep entry does not apply because it ships in this artefact",
                         "--deps", deps, "--exceptions", exc)
        os.remove(os.path.join(self.stage, "bin/planted"))
        deps = self.unreadable_dep("songrec")
        exc = self.exc("dep\tsongrec\tGPL-3.0-only\treviewed\n")
        self.plant_exe("bin/hypodj", "\x7fELF..\0songrec\0")
        self.assertFails("dep entry does not apply because a shipped binary runs it (bin/hypodj)",
                         "--deps", deps, "--exceptions", exc)
        self.write("bin/hypodj", "\x7fELF")
        self.plant_exe("bin/dj", "#! /bin/bash -e\nPATH='/nix/store/"
                       "44444444444444444444444444444444-songrec-0.7.4/bin'\nexec x\n")
        self.assertFails("dep entry does not apply because a shipped wrapper puts it on a path",
                         "--deps", deps, "--exceptions", exc)

    def test_dep_entry_never_applies_to_an_optional_dependency(self):
        deps = os.path.join(self.tmp, "deps.tsv")
        with open(deps, "w") as f:
            f.write("planted\t\t.PKGINFO optdepend\n")
        r = self.check("--deps", deps, "--exceptions", self.exc("dep\tplanted\tMIT\treviewed\n"))
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("optional dependency planted via .PKGINFO optdepend: no licence data and "
                      "not on the allowlist (deny by default)", r.stdout)
        self.assertNotIn("recorded licence MIT (reviewed", r.stdout)

    def test_recorded_permissive_or_gpl_licence_passes_and_is_printed(self):
        for lic in ("MIT", "GPL-3.0-only", "Apache-2.0 OR MIT"):
            with self.subTest(lic=lic):
                r = self.check("--deps", self.unreadable_dep(), "--exceptions",
                               self.exc(f"dep\tplanted\t{lic}\tupstream licence read by a person\n"))
                self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
                self.assertIn(f"recorded licence {lic} (reviewed: upstream licence read by a person)",
                              r.stdout)

    def test_repo_exceptions_file_parses(self):
        exc = tpl.read_exceptions(os.path.join(HERE, "..", "licence-exceptions.txt"))
        self.assertIn(("libmpv2", "LGPL-2.1"), exc.crates)
        self.assertEqual(exc.deps, {})
        scopes = {g: scope for g, _, scope, _ in exc.allow}
        for h in tpl.HELPER_NAMES:
            if h == "claude":
                continue
            self.assertIn(scopes.get(h), tpl.NEVER_SHIPPED_SCOPES, h)
        for h in ("ssh", "sh", "xdg-open", "systemctl", "launchctl", "pw-record", "xdg-terminal-exec",
                  "kgx", "gnome-terminal"):
            self.assertEqual(scopes.get(h), "os-provided", h)
        self.assertEqual(exc.pending_runtime_entries, [])
        self.assertEqual([(p, tuple(g)) for p, g, _ in exc.accepted_runtime_entries],
                         [("claude-code-user-installed", ("claude", "claude-code"))])
        self.assertIsNotNone(exc.never_shipped("claude"))
        for g, lic, scope, _ in exc.allow:
            self.assertIn(scope, tpl.ALLOW_SCOPES)
            if lic == tpl.OS_PROVIDED_MARKER:
                self.assertEqual(scope, "os-provided", g)
                continue
            self.assertIsNone(tpl.allow_entry_refusal(g, lic, "x"), g)
        self.assertEqual(sorted(g for g, lic, _, _ in exc.allow if lic == tpl.OS_PROVIDED_MARKER),
                         ["launchctl", "plutil"])
        # Part B: the macOS tarballs bundle an LGPL build, so no pending entry.
        self.assertEqual(exc.pending, [])
        # Shipped non-GPL libraries outside the crate rule: one exact name each.
        shipped = [(g, lic) for g, lic, scope, _ in exc.allow if scope == "may-ship" and ".dylib" in g]
        self.assertTrue(shipped)
        for g, lic in shipped:
            self.assertIsNone(tpl.GLOB_CHARS.search(g), g)
            self.assertFalse(tpl.gpl_forced(lic), g)
        self.assertIn(("libglib-2.0.0.dylib", "LGPL-2.1-or-later"), shipped)
        self.assertIn(("libmpv.2.dylib", "LGPL-2.1-or-later"), shipped)

    def test_repo_fails_every_gpl_dylib_the_tarballs_once_shipped(self):
        # The GPL-only dylibs the macOS jobs bundled before part B (run
        # 49653604642), as GPL rows: with no pending entry each one fails.
        for lib, lic in (("libmpv.2.dylib", "GPL-2.0-or-later AND LGPL-2.1-or-later"),
                         ("libavcodec.63.24.100.dylib", "GPL-3.0-or-later"),
                         ("libx264.165.dylib", "GPL-2.0-or-later"),
                         ("libx265.217.dylib", "GPL-2.0-only"),
                         ("librubberband.3.dylib", "GPL-2.0-or-later"),
                         ("liblzo2.2.0.0.dylib", "GPL-2.0-or-later")):
            with self.subTest(lib=lib):
                self.write_bin(f"lib/{lib}", "\xcf\xfa\xed\xfe\x0c\x00\x00\x01\x00\x00\x00\x00\x06\x00\x00\x00")
                self.write("THIRD-PARTY-NOTICES.txt", f"{lib}  x 1  {lic}\n")
                self.assertFails(f"GPL bundled library with no pending exception naming it: {lib}",
                                 "--exceptions", self.REPO_EXC)
                os.remove(os.path.join(self.stage, f"lib/{lib}"))

    def test_repo_lgpl_build_rows_pass(self):
        # The LGPL build's libmpv passes only through its exact entry, and a
        # GPL libmpv under the same name still fails.
        self.write_bin("lib/libmpv.2.dylib", "\xcf\xfa\xed\xfe\x0c\x00\x00\x01\x00\x00\x00\x00\x06\x00\x00\x00")
        self.write("THIRD-PARTY-NOTICES.txt", "libmpv.2.dylib  mpv 0.42.0  LGPL-2.1-or-later\n")
        r = self.check("--exceptions", self.REPO_EXC)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("libmpv.2.dylib (LGPL-2.1-or-later): named exception, may-ship entry libmpv.2.dylib",
                      r.stdout)
        self.assertNotIn("OPEN DECISION", r.stdout)
        self.write("THIRD-PARTY-NOTICES.txt", "libmpv.2.dylib  mpv 0.42.0  GPL-2.0-or-later\n")
        self.assertFails("GPL bundled library with no pending exception naming it: libmpv.2.dylib",
                         "--exceptions", self.REPO_EXC)

    def test_homebrew_gpl_and_rows_pass_by_the_library_licence(self):
        # The arm64 Homebrew rows declare the package licence (GPL for the
        # tools AND the library's own); the exact may-ship entry for the
        # library's own licence answers them, without the pending exception.
        rows = (("libfribidi.0.dylib", "GPL-2.0-or-later AND LGPL-2.1-or-later"),
                ("libintl.8.dylib", "GPL-3.0-or-later AND LGPL-2.1-or-later"),
                ("liblzma.5.dylib", "0BSD AND GPL-2.0-or-later"))
        for lib, lic in rows:
            self.write_bin(f"lib/{lib}", "\xcf\xfa\xed\xfe\x0c\x00\x00\x01\x00\x00\x00\x00\x06\x00\x00\x00")
        self.write("THIRD-PARTY-NOTICES.txt",
                   "".join(f"{lib}         pkg 1          {lic}\n" for lib, lic in rows))
        r = self.check("--exceptions", self.REPO_EXC)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        for lib, _ in rows:
            self.assertIn(f"{lib} (", r.stdout)
            self.assertIn("named exception, may-ship entry " + lib, r.stdout)
        self.assertNotIn("OPEN DECISION [macos-gpl-dylibs]", r.stdout)
        # Without the may-ship entries they fail; an unknown package licence too.
        with open(self.REPO_EXC) as f:
            text = "".join(l for l in f if not l.startswith(("allow\tlibfribidi", "allow\tlibintl",
                                                             "allow\tliblzma")))
        self.assertFails("GPL bundled library with no pending exception naming it: libfribidi.0.dylib",
                         "--exceptions", self.exc(text))
        self.write("THIRD-PARTY-NOTICES.txt", "libfribidi.0.dylib         pkg 1          GPL-3.0-or-later AND LGPL-2.1-or-later\n")
        self.assertFails("GPL bundled library with no pending exception naming it: libfribidi.0.dylib",
                         "--exceptions", self.REPO_EXC)


class ReviewFindings(Fixture):
    """The review of 85d8572: one rule for readable runtime licences (HIGH),
    every program the code runs is known (MEDIUM), every shipped shared
    library is accounted for (MEDIUM)."""

    REPO_EXC = os.path.join(HERE, "..", "licence-exceptions.txt")

    def deps(self, *rows):
        p = os.path.join(self.tmp, "deps.tsv")
        with open(p, "w") as f:
            f.write("".join(f"{n}\t{l}\t{via}\n" for n, l, via in rows))
        return p

    def closure(self, *rows):
        p = os.path.join(self.tmp, "closure")
        with open(p, "w") as f:
            for i, (name, lic) in enumerate(rows):
                f.write(f"/nix/store/{str(i) * 32}-{name}" + (f"\t{lic}" if lic is not None else "") + "\n")
        return p

    # HIGH: readable runtime licences

    def test_forbidden_readable_licences_fail_and_cannot_be_allowlisted(self):
        for lic in ("SSPL-1.0", "BUSL-1.1", "LicenseRef-Proprietary", "Elastic-2.0",
                    "MIT AND Commons-Clause", "proprietary"):
            with self.subTest(lic=lic):
                self.assertFails(f"runtime dependency planted is {lic}",
                                 "--deps", self.deps(("planted", lic, "depend")))
                self.assertFails(f"reaches planted-1.0 (runtime closure), which is {lic}",
                                 "--closure", self.closure(("planted-1.0", lic)))
                r = self.check("--closure", self.closure(("planted-1.0", lic)), "--exceptions",
                               self.exc("allow\tplanted-*\tMIT\tmay-ship\tclaims MIT\n"))
                self.assertEqual(r.returncode, 1, r.stdout)

    def test_placeholder_readable_licences_fail_unless_allowlisted(self):
        for lic in ("unknown", "custom", "custom:Foo", "free", "LicenseRef-Vendor", "Cannot Represent",
                    "see the website"):
            with self.subTest(lic=lic):
                self.assertFails("runtime dependency planted via depend: ",
                                 "--deps", self.deps(("planted", lic, "depend")))
                self.assertFails("reaches planted-1.0 (runtime closure):",
                                 "--closure", self.closure(("planted-1.0", lic)))
                r = self.check("--closure", self.closure(("planted-1.0", lic)), "--exceptions",
                               self.exc("allow\tplanted-*\tMIT\tmay-ship\tread its LICENSE\n"))
                self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
                self.assertIn("allowlisted as planted-*, recorded licence MIT (may-ship; read its LICENSE)", r.stdout)
        lmap = os.path.join(self.tmp, "map.tsv")
        with open(lmap, "w") as f:
            f.write("planted-1.0\tfree\n")
        self.assertFails("reaches planted-1.0 (runtime closure): free is a placeholder",
                         "--closure", self.closure(("planted-1.0", None)), "--licence-map", lmap)

    def test_crate_accepted_runtime_licences_pass_alone(self):
        r = self.check("--deps", self.deps(("a", "MIT", "depend"), ("b", "MPL-2.0", "depend"),
                                           ("c", "MIT OR Apache-2.0", ".PKGINFO optdepend")),
                       "--closure", self.closure(("d-1.0", "BSD-3-Clause AND Zlib")))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("runtime names with licence data that passes: 1", r.stdout)

    def test_not_shipped_licences_outside_the_runtime_list_fail_and_no_entry_may_record_them(self):
        # The lead's fe40dab probe passed these as a dependency. They are not on
        # RUNTIME_ACCEPTED, so they fail; and (review of 87338dd) no allow or
        # dep entry may record them, so they cannot be excused either.
        for lic in ("EPL-2.0", "CC-BY-SA-4.0", "EUPL-1.2", "Artistic-2.0"):
            with self.subTest(lic=lic):
                self.assertEqual(tpl.runtime_licence_problem(lic)[0], "needs-allow")
                self.assertFails(f"runtime dependency planted via depend: {lic} cannot be met with "
                                 "the accepted runtime licences", "--deps", self.deps(("planted", lic, "depend")))
                for line in (f"allow\tplanted\t{lic}\tnever-shipped\tread its LICENSE\n",
                             f"dep\tplanted\t{lic}\tread its LICENSE\n"):
                    r = self.check("--deps", self.deps(("planted", lic, "depend")), "--exceptions", self.exc(line))
                    self.assertNotEqual(r.returncode, 0, r.stdout)
                    self.assertIn("is not on the accepted list (RUNTIME_ACCEPTED)", r.stderr)

    def test_recorded_licences_pass_the_positive_rule_of_their_scope(self):
        # Review of 87338dd: Prosperity and PolyForm recorded for songrec passed.
        self.plant_exe("bin/djc", "\x7fELF..songrec..")
        for lic in ("Prosperity-3.0.0", "PolyForm-Strict-1.0.0", "PolyForm-Noncommercial-1.0.0",
                    "FDK-AAC", "EPL-2.0"):
            for scope in ("never-shipped", "os-provided", "may-ship"):
                with self.subTest(lic=lic, scope=scope):
                    r = self.check("--exceptions", self.exc(f"allow\tsongrec\t{lic}\t{scope}\treviewed\n"))
                    self.assertNotEqual(r.returncode, 0, r.stdout)
                    self.assertIn("rejected", r.stderr)
                    self.assertNotIn("passed", r.stdout)
        # A never-shipped entry recording GPL-3.0-or-later is accepted (RUNTIME_ACCEPTED).
        r = self.check("--exceptions", self.exc("allow\tsongrec\tGPL-3.0-or-later\tnever-shipped\treviewed\n"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        # Shipped-library may-ship entries: their recorded licence must pass
        # RUNTIME_ACCEPTED, then shipped_allow adds exact name, not GPL-only and
        # the row's own licence. The real per-library entries all pass.
        exc = tpl.read_exceptions(self.REPO_EXC)
        shipped = [(g, lic) for g, lic, scope, _ in exc.allow if scope == "may-ship" and ".dylib" in g]
        self.assertEqual(len(shipped), 20)
        for g, lic in shipped:
            self.assertIsNone(tpl.runtime_licence_problem(lic), (g, lic))
            self.assertFalse(tpl.gpl_forced(lic), g)
        r = self.check("--exceptions", self.exc("allow\tlibplanted.2.dylib\tFDK-AAC\tmay-ship\tx\n"))
        self.assertNotEqual(r.returncode, 0)

    def test_pending_applies_only_to_gpl_rows(self):
        # Review of 7edfb6b: libavcodec under macos-gpl-dylibs with Prosperity passed.
        self.write_bin("lib/libavcodec.61.dylib", "\xcf\xfa\xed\xfe\x0c\x00\x00\x01\x00\x00\x00\x00\x06\x00\x00\x00")
        for lic in ("Prosperity-3.0.0", "LGPL-2.1-or-later", "EPL-2.0"):
            with self.subTest(lic=lic):
                self.write("THIRD-PARTY-NOTICES.txt", f"libavcodec.61.dylib  ffmpeg 9  {lic}\n")
                r = self.check("--exceptions", self.REPO_EXC)
                self.assertEqual(r.returncode, 1, r.stdout)
                self.assertIn(f"bundled library libavcodec.61.dylib: {lic} is not accepted by the crate rule",
                              r.stdout)
                self.assertNotIn("OPEN DECISION [macos-gpl-dylibs]", r.stdout)
        # A pending entry (none is open in the repo since part B) planted
        # beside the real file.
        with open(self.REPO_EXC) as f:
            planted = self.exc(f.read() + "pending\tmacos-gpl-dylibs\tlibavcodec.*.dylib\topen\n")
        for lic in ("GPL-3.0-or-later", "GPL-2.0-or-later AND LGPL-2.1-or-later"):
            with self.subTest(lic=lic):
                self.write("THIRD-PARTY-NOTICES.txt", f"libavcodec.61.dylib  ffmpeg 9  {lic}\n")
                r = self.check("--exceptions", planted)
                self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
                self.assertIn("OPEN DECISION [macos-gpl-dylibs]: 1 GPL libraries ship in this artefact", r.stdout)
                self.assertIn(f"  GPL: libavcodec.61.dylib ({lic})", r.stdout)

    def test_an_acceptance_never_overrides_a_readable_optdepend_licence(self):
        # Review of #52: an optional claude-code with a READABLE licence that
        # would need an allow entry passed on its accepted-runtime entry alone.
        exc = "accepted-runtime\tclaude-code-user-installed\tclaude claude-code\treviewed\n"
        for lic in ("Prosperity-3.0.0", "PolyForm-Small-Business-1.0.0", "EPL-2.0"):
            with self.subTest(lic=lic):
                r = self.check("--deps", self.deps(("claude-code", lic, ".PKGINFO optdepend")),
                               "--exceptions", self.exc(exc))
                self.assertEqual(r.returncode, 1, r.stdout)
                self.assertIn("optional dependency claude-code via .PKGINFO optdepend:", r.stdout)
                self.assertIn("excuses only missing or unreadable licence data", r.stdout)
        # Missing licence data is still what the acceptance excuses.
        r = self.check("--deps", self.deps(("claude-code", "", ".PKGINFO optdepend")),
                       "--exceptions", self.exc(exc))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("reviewed never-shipped acceptance [claude-code-user-installed]", r.stdout)

    def test_an_allow_entry_never_overrides_readable_judgeable_licence_data(self):
        # Review of 7edfb6b: allow entries recording MIT excused readable
        # Prosperity and PolyForm data.
        for lic in ("Prosperity-3.0.0", "PolyForm-Small-Business-1.0.0", "EPL-2.0"):
            with self.subTest(path="closure", lic=lic):
                r = self.check("--closure", self.closure(("foo-1.0", lic)), "--exceptions",
                               self.exc("allow\tfoo-*\tMIT\tmay-ship\treviewed\n"))
                self.assertEqual(r.returncode, 1, r.stdout)
                self.assertIn("reaches foo-1.0 (runtime closure):", r.stdout)
                self.assertIn("an allow entry excuses only missing or unreadable licence data", r.stdout)
            with self.subTest(path="depend", lic=lic):
                for exc in ("allow\tbar\tMIT\tnever-shipped\treviewed\n", "dep\tbar\tMIT\treviewed\n"):
                    r = self.check("--deps", self.deps(("bar", lic, "depend")), "--exceptions", self.exc(exc))
                    self.assertEqual(r.returncode, 1, r.stdout)
                    self.assertIn("runtime dependency bar via depend:", r.stdout)
                    self.assertIn("excuses only missing or unreadable licence data", r.stdout)
            with self.subTest(path="optdepend", lic=lic):
                r = self.check("--deps", self.deps(("baz", lic, ".PKGINFO optdepend")), "--exceptions",
                               self.exc("allow\tbaz\tMIT\tnever-shipped\treviewed\n"))
                self.assertEqual(r.returncode, 1, r.stdout)
                self.assertIn("optional dependency baz via .PKGINFO optdepend:", r.stdout)
        # A name with no licence data, or a placeholder, still passes through its entry.
        for lic in ("", "unknown", "free"):
            with self.subTest(unjudgeable=lic):
                r = self.check("--closure", self.closure(("foo-1.0", lic or None)), "--exceptions",
                               self.exc("allow\tfoo-*\tMIT\tmay-ship\treviewed\n"))
                self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
                r = self.check("--deps", self.deps(("bar", lic, "depend"), ("baz", lic, ".PKGINFO optdepend")),
                               "--exceptions", self.exc("allow\tbar\tMIT\tnever-shipped\treviewed\n"
                                                        "allow\tbaz\tMIT\tnever-shipped\treviewed\n"))
                self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        # A judgeable licence outside the rule fails: fdk-aac has no entry
        # any more (the Nix packages build mpv against a pipewire without it).
        self.assertFails("reaches fdk-aac-2.0.3 (runtime closure): FDK-AAC cannot be met",
                         "--closure", self.closure(("fdk-aac-2.0.3", "FDK-AAC")),
                         "--exceptions", self.REPO_EXC)

    def test_gpud_by_glob_or_version_is_refused(self):
        # Review of 3a54fcf: gpud-1.0 passed through allow gpud-* and allow gpud-1.0.
        closure = self.closure(("gpud-1.0", None))
        self.assertFails("reaches gpud-1.0 (runtime closure)", "--closure", closure)
        for line in ("allow\tgpud-*\tMIT\tmay-ship\treviewed\n",
                     "allow\tgpud-1.0\tMIT\tmay-ship\treviewed\n",
                     "allow\tgpud\tMIT\tnever-shipped\treviewed\n",
                     "dep\tgpud-1.0\tMIT\treviewed\n",
                     "pending\tmacos-gpl-dylibs\tgpud-*\topen\n"):
            with self.subTest(line=line):
                r = self.check("--closure", closure, "--exceptions", self.exc(line))
                self.assertNotEqual(r.returncode, 0, r.stdout)
                self.assertIn("forbidden component", r.stderr)
                self.assertNotIn("passed", r.stdout)
        # Names that merely contain the letters are not gpud.
        for name in ("libgpudevice-1.0", "gpudata-2.0", "mygpud-1.0"):
            with self.subTest(name=name):
                self.assertFalse(tpl.runtime_hit(name))
        r = self.check("--closure", self.closure(("libgpudevice-1.0", "MIT")))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_pending_runtime_takes_only_the_known_ids_and_names(self):
        # Review of a2b2874: any pending-runtime line let an unlicensed name pass.
        closure = self.closure(("foobar-agpl-tool-1.0", None))
        self.assertFails("reaches foobar-agpl-tool-1.0 (runtime closure): no licence data", "--closure", closure)
        for line, why in (
                ("pending-runtime\tplanted-id\tfoobar-agpl-tool-*\tanything at all\n",
                 "'planted-id' is not a known open decision"),
                # The decided ids are gone from the pending table.
                ("pending-runtime\tclaude-proprietary-backend\tclaude\topen\n",
                 "'claude-proprietary-backend' is not a known open decision (none)"),
                ("pending-runtime\tfdk-aac-in-nix-closure\tfdk-aac-*\topen\n",
                 "'fdk-aac-in-nix-closure' is not a known open decision (none)"),
                ("accepted-runtime\tplanted-id\tfoobar-agpl-tool-*\tanything at all\n",
                 "'planted-id' is not a known reviewed acceptance"),
                ("accepted-runtime\tclaude-code-user-installed\tclaude foobar-agpl-tool-*\tok\n",
                 "claude-code-user-installed covers only claude, claude-code, not foobar-agpl-tool-*"),
                ("accepted-runtime\tclaude-code-user-installed\tfdk-aac-*\tok\n",
                 "claude-code-user-installed covers only claude, claude-code, not fdk-aac-*")):
            with self.subTest(line=line):
                r = self.check("--closure", closure, "--exceptions", self.exc(line))
                self.assertNotEqual(r.returncode, 0, r.stdout)
                self.assertIn(why, r.stderr)
                self.assertNotIn("OPEN DECISION", r.stdout)
        # The real entry loads; no open runtime decision is left.
        exc = tpl.read_exceptions(self.REPO_EXC)
        self.assertEqual(exc.pending_runtime_entries, [])
        self.plant_exe("bin/djc", "\x7fELF..claude..")
        r = self.check("--exceptions", self.REPO_EXC)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertNotIn("OPEN DECISION", r.stdout)

    def test_content_detection_runs_on_notice_files_too(self):
        import json
        import struct
        hdr = json.dumps({"w": {"dtype": "F32", "shape": [2], "data_offsets": [0, 8]}}).encode()
        weights = struct.pack("<Q", len(hdr)) + hdr + b"\0" * 8
        for rel in ("HypoDJ.app/Contents/Resources/QT-NOTICE.txt", "share/THIRD-PARTY-NOTICES.txt",
                    "share/doc/THIRD-PARTY-CRATES.txt"):
            with self.subTest(rel=rel):
                p = os.path.join(self.stage, rel)
                os.makedirs(os.path.dirname(p), exist_ok=True)
                with open(p, "wb") as f:
                    f.write(weights)
                self.assertFails(f"model weights by content (safetensors): {rel}")
                os.remove(p)
        # Real notices are text and pass (the generated crate notice is in the fixture).
        r = self.check()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_programs_run_by_shipped_scripts_are_denied_by_default(self):
        self.plant_exe("bin/helper-script", "#!/bin/sh\nset -eu\nx=$(mystery-tool --flag)\n"
                       "cat <<EOF\nnot a command\nEOF\necho \"rm -rf is only text here\"\n")
        r = self.check("--exceptions", self.REPO_EXC)
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("reaches mystery-tool (run by script bin/helper-script): no licence data and not "
                      "on the allowlist", r.stdout)
        self.assertIn("reaches cat (run by script bin/helper-script)", r.stdout)
        self.assertNotIn("reaches rm", r.stdout)
        self.assertNotIn("reaches not", r.stdout)

    def test_the_real_install_launchd_script_passes_with_its_entries(self):
        src = os.path.join(HERE, "..", "macos", "install-launchd.sh")
        with open(src) as f:
            text = f.read()
        self.assertEqual(tpl.script_commands(text),
                         ["chmod", "cp", "dirname", "id", "launchctl", "mkdir", "plutil", "rm", "sed", "sleep"])
        self.plant_exe("bin/hypodj-install-launchd", text)
        r = self.check("--exceptions", self.REPO_EXC)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("allowlisted runtime name: sed (run by script bin/hypodj-install-launchd)", r.stdout)
        self.assertIn("(os-provided, never-shipped;", r.stdout)
        with open(self.REPO_EXC) as f:
            without = "".join(l for l in f if not l.startswith("allow\tsed\t"))
        self.assertFails("reaches sed (run by script bin/hypodj-install-launchd): no licence data",
                         "--exceptions", self.exc(without))

    def test_os_provided_marker_covers_only_programs_the_artefact_runs(self):
        # Lead decision on a2b2874: plutil stays; OS tools Apple does not publish
        # are recorded with the OS-provided marker.
        self.plant_exe("bin/hypodj-install-launchd", "#!/bin/sh\nplutil -lint \"$1\" >/dev/null\n")
        r = self.check("--exceptions", self.REPO_EXC)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("allowlisted runtime name: plutil (run by script bin/hypodj-install-launchd): "
                      "no licence data; allowlisted as plutil, recorded licence OS-provided "
                      "(os-provided, never-shipped;", r.stdout)
        exc = self.exc("allow\tplutil\tOS-provided\tos-provided\tpart of macOS\n"
                       "allow\tmystery-*\tOS-provided\tos-provided\tnot really\n")
        r = self.check("--exceptions", exc)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        # The marker never excuses a shipped file: a shipped plutil fails (never-shipped),
        # and so does a shipped executable or a closure member the marker would match.
        self.plant_exe("bin/plutil", "\x7fELF")
        self.assertFails("ships bin/plutil, which allow entry plutil marks never-shipped", "--exceptions", exc)
        os.remove(os.path.join(self.stage, "bin/plutil"))
        self.assertFails("the OS-provided marker covers only a program the artefact runs",
                         "--closure", self.closure(("mystery-1.0", None)), "--exceptions", exc)
        self.assertFails("runtime dependency mystery-x via depend", "--deps",
                         self.deps(("mystery-x", "", "depend")), "--exceptions", exc)
        # Only with scope os-provided.
        for scope in ("may-ship", "never-shipped"):
            with self.subTest(scope=scope):
                r = self.check("--exceptions", self.exc(f"allow\tplutil\tOS-provided\t{scope}\tx\n"))
                self.assertNotEqual(r.returncode, 0)
                self.assertIn("the OS-provided marker is only for scope os-provided", r.stderr)
        # An os-provided entry cannot excuse a shipped never-shipped helper.
        self.plant_exe("libexec/sed", "\x7fELF")
        self.assertFails("ships libexec/sed, which allow entry sed marks never-shipped", "--exceptions", self.REPO_EXC)

    def test_standard_texts_for_a_crate_without_a_licence_file(self):
        d = os.path.join(self.tmp, "licences")
        os.makedirs(d)
        with open(os.path.join(d, "MIT.txt"), "w") as f:
            f.write("MIT License\n\nCopyright (c) <year> <copyright holders>\n")
        got = tpl.standard_texts("MIT OR Zlib", directory=d)
        self.assertEqual([i for i, _ in got], ["MIT"])
        self.assertEqual(tpl.standard_texts("Zlib", directory=d), [])
        # The repo carries the texts trait-variant needs.
        self.assertEqual([i for i, _ in tpl.standard_texts("MIT OR Apache-2.0")], ["MIT", "Apache-2.0"])

    def test_elf_and_macho_without_exec_bit_are_judged(self):
        self.write_bin("libexec/mystery", "\x7fELF\x02\x01\x01")
        self.assertFalse(os.access(os.path.join(self.stage, "libexec/mystery"), os.X_OK))
        self.assertFails("reaches mystery (shipped executable libexec/mystery)")
        os.remove(os.path.join(self.stage, "libexec/mystery"))
        self.write_bin("libexec/machtool", "\xcf\xfa\xed\xfe\x0c\x00\x00\x01\x00\x00\x00\x00\x02\x00\x00\x00")
        self.assertFails("reaches machtool (shipped executable libexec/machtool)")
    def test_pacman_licences_field_is_read_entry_by_entry(self):
        # Real pacman -Si output from the AUR job on 393ea3b.
        self.assertEqual(tpl.pacman_licences("GPL-2.0-or-later AND LGPL-2.1-or-later"),
                         "GPL-2.0-or-later AND LGPL-2.1-or-later")
        self.assertEqual(tpl.pacman_licences("GPL-3.0-or-later WITH GCC-exception-3.1  GFDL-1.3-or-later"),
                         "(GPL-3.0-or-later WITH GCC-exception-3.1) AND GFDL-1.3-or-later")
        self.assertEqual(tpl.pacman_licences("GPL-3.0-only"), "GPL-3.0-only")
        self.assertEqual(tpl.pacman_licences("None"), "")
        for field in ("GPL-2.0-or-later AND LGPL-2.1-or-later",
                      "GPL-3.0-or-later WITH GCC-exception-3.1  GFDL-1.3-or-later"):
            # A not-shipped Arch dependency: the runtime list accepts it; shipped, the
            # crate rule would not.
            self.assertIsNone(tpl.runtime_licence_problem(tpl.pacman_licences(field)), field)
            self.assertIsNotNone(tpl.runtime_licence_problem(tpl.pacman_licences(field), shipped=True))
        self.assertIsNotNone(tpl.runtime_licence_problem(tpl.pacman_licences("custom")))

    def test_shipped_uses_the_crate_rule_not_shipped_uses_the_runtime_list(self):
        # Lead decision 05:43 and the lead's probe at ec3addb.
        so = "\x7fELF\x02\x01\x01"
        self.write_bin("lib/libplanted.so", so)
        for lic in ("GPL-2.0-only", "LGPL-2.1-or-later", "CC-BY-4.0", "Python-2.0", "OFL-1.1",
                    "GPL-2.0-or-later OR LGPL-2.1-or-later"):
            with self.subTest(lic=lic):
                self.assertIsNotNone(tpl.runtime_licence_problem(lic, shipped=True))
                self.assertIsNone(tpl.runtime_licence_problem(lic), lic)
                # Shipped: fails in a paid tree.
                self.write("THIRD-PARTY-NOTICES.txt", f"libplanted.so       planted 1     {lic}\n")
                r = self.check()
                self.assertEqual(r.returncode, 1, r.stdout)
                self.assertIn("libplanted.so", r.stdout)
                # The same licence as a not-shipped runtime dependency passes.
                os.remove(os.path.join(self.stage, "lib/libplanted.so"))
                os.remove(os.path.join(self.stage, "THIRD-PARTY-NOTICES.txt"))
                r = self.check("--deps", self.deps(("planted", lic, "depend")))
                self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
                self.write_bin("lib/libplanted.so", so)
        # A broad wildcard is rejected; without an entry the file fails.
        self.write("THIRD-PARTY-NOTICES.txt", "libplanted.so       planted 1     LGPL-2.1-or-later\n")
        self.assertFails("libplanted.so: LGPL-2.1-or-later is not accepted by the crate rule, and no "
                         "may-ship entry names this file")
        r = self.check("--exceptions", self.exc("allow\tlib*.so\tLGPL-2.1-or-later\tmay-ship\tno\n"))
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("wildcard outside the version part", r.stderr)
        # A named bundled exception with the exact licence covers it; another licence does not.
        r = self.check("--exceptions", self.exc("allow\tlibplanted.so\tLGPL-2.1-or-later\tmay-ship\treviewed\n"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("named exception, may-ship entry libplanted.so (may-ship; reviewed)", r.stdout)
        self.assertFails("libplanted.so", "--exceptions",
                         self.exc("allow\tlibplanted.so\tLGPL-2.1-only\tmay-ship\treviewed\n"))
        for lic in ("MIT", "MPL-2.0", "MIT OR Apache-2.0", "publicDomain", "MIT AND publicDomain"):
            self.assertIsNone(tpl.runtime_licence_problem(lic, shipped=True), lic)

    def test_shipped_gpl_dylib_under_the_named_pending_exception_is_printed(self):
        self.write_bin("lib/libmpv.2.dylib", "\xcf\xfa\xed\xfe\x0c\x00\x00\x01\x00\x00\x00\x00\x06\x00\x00\x00")
        self.write_bin("lib/libglib-2.0.0.dylib", "\xcf\xfa\xed\xfe\x0c\x00\x00\x01\x00\x00\x00\x00\x06\x00\x00\x00")
        self.write("THIRD-PARTY-NOTICES.txt", "libmpv.2.dylib      mpv 0.42.0    GPL-2.0-or-later AND LGPL-2.1-or-later\n"
                   "libglib-2.0.0.dylib  glib 2.90.2  LGPL-2.1-or-later\n")
        with open(self.REPO_EXC) as f:
            planted = self.exc(f.read() + "pending\tmacos-gpl-dylibs\tlibmpv.*.dylib\topen\n")
        r = self.check("--exceptions", planted)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("OPEN DECISION [macos-gpl-dylibs]: 1 GPL libraries ship in this artefact", r.stdout)
        self.assertIn("  GPL: libmpv.2.dylib (GPL-2.0-or-later AND LGPL-2.1-or-later)", r.stdout)
        self.assertIn("libglib-2.0.0.dylib (LGPL-2.1-or-later): named exception, may-ship entry "
                      "libglib-2.0.0.dylib", r.stdout)
        self.assertFails("GPL bundled library with no pending exception naming it: libmpv.2.dylib")

    def test_an_entry_reason_stating_another_version_than_the_row_fails(self):
        # Interrogation of #54: libdbus-1.3.dylib's reason said dbus 1.16.4
        # while the dmg shipped 1.16.6.
        self.write_bin("lib/libdbus-1.3.dylib", "\xcf\xfa\xed\xfe\x0c\x00\x00\x01\x00\x00\x00\x00\x06\x00\x00\x00")
        lic = "AFL-2.1 OR GPL-2.0-or-later"
        self.write("THIRD-PARTY-NOTICES.txt", f"libdbus-1.3.dylib  dbus 1.16.6  {lic}\n")
        r = self.check("--exceptions", self.REPO_EXC)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        stale = self.exc(f"allow\tlibdbus-1.3.dylib\t{lic}\tmay-ship\tdbus 1.16.4, as Homebrew built it\n")
        self.assertFails("may-ship entry libdbus-1.3.dylib states dbus 1.16.4, but the notice row ships "
                         "dbus 1.16.6", "--exceptions", stale)
        # A reason naming no version of the package states nothing to compare.
        r = self.check("--exceptions", self.exc(f"allow\tlibdbus-1.3.dylib\t{lic}\tmay-ship\tD-Bus\n"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIsNone(tpl.reason_version_mismatch("FFmpeg 9.1, built LGPL-only", "ffmpeg 9.1"))
        self.assertEqual(tpl.reason_version_mismatch("mpv 0.41.0, libmpv", "mpv 0.42.0"), "mpv 0.41.0")
        self.assertIsNone(tpl.reason_version_mismatch("for libmpv 0.41.0", "mpv 0.42.0"))

    def test_real_shipped_rows_pass_only_through_their_own_exact_entries(self):
        for lib, lic in (("libfreetype.6.dylib", "FTL"), ("libpng16.16.dylib", "libpng-2.0"),
                         ("libjpeg.8.dylib", "IJG AND Zlib AND BSD-3-Clause"),
                         ("libdbus-1.3.dylib", "AFL-2.1 OR GPL-2.0-or-later"),
                         ("libglib-2.0.0.dylib", "LGPL-2.1-or-later"),
                         ("libplacebo.387.dylib", "LGPL-2.1-or-later")):
            with self.subTest(lib=lib):
                self.write_bin(f"lib/{lib}", "\xcf\xfa\xed\xfe\x0c\x00\x00\x01\x00\x00\x00\x00\x06\x00\x00\x00")
                self.write("THIRD-PARTY-NOTICES.txt", f"{lib}  x 1  {lic}\n")
                self.assertFails(f"bundled library {lib}: {lic} is not accepted by the crate rule")
                r = self.check("--exceptions", self.REPO_EXC)
                self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
                self.assertIn(f"{lib} ({lic}): named exception, may-ship entry {lib}", r.stdout)
                # Relicensed: the recorded licence no longer matches, so it fails again.
                self.write("THIRD-PARTY-NOTICES.txt", f"{lib}  x 1  {lic} AND MPL-1.1\n")
                self.assertFails(f"bundled library {lib}:", "--exceptions", self.REPO_EXC)
                os.remove(os.path.join(self.stage, f"lib/{lib}"))

    def test_shipped_lgpl_dylib_needs_its_own_named_entry(self):
        # Lead decisions 06:38: a named per-library entry, printed as a named
        # exception, never as an open decision.
        self.write_bin("lib/libplanted.2.dylib", "\xcf\xfa\xed\xfe\x0c\x00\x00\x01\x00\x00\x00\x00\x06\x00\x00\x00")
        self.write("THIRD-PARTY-NOTICES.txt", "libplanted.2.dylib  planted 2     LGPL-2.1-or-later\n")
        self.assertFails("libplanted.2.dylib: LGPL-2.1-or-later is not accepted by the crate rule")
        r = self.check("--exceptions", self.exc("allow\tlibplanted.2.dylib\tLGPL-2.1-or-later\tmay-ship\treviewed\n"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("libplanted.2.dylib (LGPL-2.1-or-later): named exception, may-ship entry "
                      "libplanted.2.dylib (may-ship; reviewed)", r.stdout)
        self.assertNotIn("OPEN DECISION", r.stdout)
        # A version-part glob is valid in the file but never covers a shipped file.
        self.assertFails("libplanted.2.dylib: LGPL-2.1-or-later is not accepted", "--exceptions",
                         self.exc("allow\tlibplanted.*.dylib\tLGPL-2.1-or-later\tmay-ship\treviewed\n"))
        # The same dylib with a different licence in its row fails.
        self.write("THIRD-PARTY-NOTICES.txt", "libplanted.2.dylib  planted 2     LGPL-2.1-only\n")
        self.assertFails("libplanted.2.dylib: LGPL-2.1-only is not accepted", "--exceptions",
                         self.exc("allow\tlibplanted.2.dylib\tLGPL-2.1-or-later\tmay-ship\treviewed\n"))
        self.write("THIRD-PARTY-NOTICES.txt", "libplanted.2.dylib  planted 2     LGPL-2.1-or-later\n")
        self.assertFails("libplanted.2.dylib", "--exceptions",
                         self.exc("allow\tlibplanted.2.dylib\tLGPL-2.1-or-later\tnever-shipped\tx\n"))

    def test_names_broader_than_a_version_part_are_rejected_on_read(self):
        # Lead 07:07: every entry kind that takes a name or glob. The lead's
        # probe at 61bf1cc accepted lib*.dylib, *.dylib and lib[a-z]*.dylib.
        lines = ("allow\t{g}\tLGPL-2.1-or-later\tmay-ship\treviewed\n",
                 "allow\t{g}\tMIT\tnever-shipped\treviewed\n",
                 "allow\t{g}\tMIT\tos-provided\treviewed\n",
                 "pending\tmacos-gpl-dylibs\t{g}\topen\n",
                 "pending-runtime\tsome-id\t{g}\topen\n",
                 "accepted-runtime\tsome-id\t{g}\tok\n",
                 "dep\t{g}\tMIT\treviewed\n")
        for line in lines:
            for g in ("lib*.dylib", "*.dylib", "lib[a-z]*.dylib", "libglib*", "libplanted.[0-9].dylib",
                      "lib*.so.1", "core*utils-*", "?ffmpeg", "*"):
                with self.subTest(line=line, g=g):
                    r = self.check("--exceptions", self.exc(line.replace("{g}", g)))
                    self.assertNotEqual(r.returncode, 0, r.stdout)
                    # A bare * is caught first as covering a forbidden component; an
                    # unknown pending-runtime id is refused before its globs are read.
                    self.assertTrue(any(m in r.stderr for m in ("version part", "forbidden component",
                                                                "not a known open decision",
                                                                "not a known reviewed acceptance")), r.stderr)
                    self.assertNotIn("passed", r.stdout)
        for g in ("coreutils-*", "alsa-topology-conf-*", "lua-5.2.*", "xgcc-*-libgcc",
                  "libfreetype.*.dylib", "libglib-2.0.*.dylib", "libfoo.so.*", "libfreetype.6.dylib"):
            with self.subTest(accepted=g):
                r = self.check("--exceptions", self.exc(f"allow\t{g}\tMIT\tmay-ship\treviewed\n"))
                self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        # The bundled kind is gone (07:07): a bundled line is rejected.
        r = self.check("--exceptions", self.exc("bundled\tlibfreetype.6.dylib\tFTL\treviewed\n"))
        self.assertNotEqual(r.returncode, 0)
        # A shipped dylib is covered only by its exact-name entry.
        self.write_bin("lib/libfreetype.6.dylib", "\xcf\xfa\xed\xfe\x0c\x00\x00\x01\x00\x00\x00\x00\x06\x00\x00\x00")
        self.write("THIRD-PARTY-NOTICES.txt", "libfreetype.6.dylib  freetype 2  FTL\n")
        self.assertFails("libfreetype.6.dylib: FTL is not accepted by the crate rule", "--exceptions",
                         self.exc("allow\tlibfreetype.*.dylib\tFTL\tmay-ship\treviewed\n"))
        r = self.check("--exceptions", self.exc("allow\tlibfreetype.6.dylib\tFTL\tmay-ship\treviewed\n"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("libfreetype.6.dylib (FTL): named exception, may-ship entry libfreetype.6.dylib", r.stdout)
        # Every existing entry in the repo passes the rule.
        exc = tpl.read_exceptions(self.REPO_EXC)
        names = [g for g, _, _, _ in exc.allow] + [g for _, gl, _ in exc.pending for g in gl] + \
            [g for _, gl, _ in exc.pending_runtime_entries + exc.accepted_runtime_entries for g in gl]
        self.assertEqual([g for g in names if tpl.name_glob_refusal(g)], [])
    def test_shipped_gpl_only_passes_only_through_pending(self):
        self.write_bin("lib/libplanted.so", "\x7fELF\x02\x01\x01")
        self.write("THIRD-PARTY-NOTICES.txt", "libplanted.so       planted 1     GPL-2.0-only\n")
        self.assertFails("GPL bundled library with no pending exception naming it: libplanted.so")
        self.assertFails("GPL bundled library with no pending exception naming it", "--exceptions",
                         self.exc("allow\tlibplanted.so\tGPL-2.0-only\tmay-ship\treviewed\n"))
        r = self.check("--exceptions", self.exc("pending\tmacos-gpl-dylibs\tlibplanted.so\tpending Guilherme's open macOS licence decision\n"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("OPEN DECISION [macos-gpl-dylibs]: 1 GPL libraries ship in this artefact", r.stdout)
        self.assertIn("  GPL: libplanted.so (GPL-2.0-only)", r.stdout)
        # The same licence, not shipped, passes on the runtime list.
        os.remove(os.path.join(self.stage, "lib/libplanted.so"))
        os.remove(os.path.join(self.stage, "THIRD-PARTY-NOTICES.txt"))
        r = self.check("--deps", self.deps(("planted", "GPL-2.0-only", "depend")))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
    def test_the_artefact_itself_is_not_judged_in_its_own_closure(self):
        own = os.path.join(self.tmp, "0" * 32 + "-hypodj-clients-0.3.2")
        shutil.copytree(self.stage, own)
        closure = os.path.join(self.tmp, "closure")
        with open(closure, "w") as f:
            f.write(f"/nix/store/{'0' * 32}-hypodj-clients-0.3.2\tFSL-1.1-MIT\n"
                    f"/nix/store/{'1' * 32}-other-1.0\tFSL-1.1-MIT\n")
        r = run("check", "--closure", closure, own)
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("reaches other-1.0 (runtime closure)", r.stdout)
        self.assertNotIn("reaches hypodj-clients-0.3.2", r.stdout)

    def test_fdk_aac_in_a_closure_fails(self):
        # Decided 17 Dec 2026: the Nix packages build mpv against a pipewire
        # without fdk-aac, so no entry answers it any more.
        closure = self.closure(("fdk-aac-2.0.3", "FDK-AAC"))
        self.assertFails("reaches fdk-aac-2.0.3 (runtime closure): FDK-AAC cannot be met with the accepted runtime licences",
                         "--closure", closure, "--exceptions", self.REPO_EXC)

    def test_os_provided_helpers(self):
        self.plant_exe("bin/djc", "\x7fELF..xdg-open..")
        r = self.check("--exceptions", self.REPO_EXC)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("allowlisted runtime name: xdg-open (helper named by bin/djc)", r.stdout)
        self.assertIn("allowlisted as xdg-open, recorded licence MIT (os-provided, never-shipped;", r.stdout)
        self.assertFails("reaches xdg-open (helper named by bin/djc): no licence data and not on the "
                         "allowlist", "--exceptions", self.exc(""))
        for rel in ("bin/xdg-open", "bin/sh", "libexec/systemctl", "bin/ssh"):
            with self.subTest(rel=rel):
                self.plant_exe(rel, "\x7fELF")
                self.assertFails(f"ships {rel}, which allow entry {os.path.basename(rel)} marks "
                                 "never-shipped", "--exceptions", self.REPO_EXC)
                os.remove(os.path.join(self.stage, rel))

    def test_dylib_rows_follow_the_positive_rule(self):
        self.write_bin("lib/libok.dylib", "\xcf\xfa\xed\xfe\x0c\x00\x00\x01\x00\x00\x00\x00\x06\x00\x00\x00")
        for row, ok in (("libok.dylib         ok 1          MIT OR Apache-2.0", True),
                        ("libok.dylib         ok 1          HPND-sell-variant AND MIT AND LicenseRef-Homebrew-public-domain", False),
                        ("libok.dylib         ok 1          LGPL-2.1-or-later", False),
                        ("libok.dylib         ok 1          FDK-AAC", False),
                        ("libok.dylib         ok 1          AGPL-3.0-only", False)):
            with self.subTest(row=row):
                self.write("THIRD-PARTY-NOTICES.txt", row + "\n")
                r = self.check()
                self.assertEqual(r.returncode, 0 if ok else 1, r.stdout)
        # A shipped LGPL row passes through a may-ship entry naming exactly that
        # file with exactly that licence; a wildcard entry never counts.
        self.write("THIRD-PARTY-NOTICES.txt", "libok.dylib         ok 1          LGPL-2.1-or-later\n")
        r = self.check("--exceptions", self.exc("allow\tlibok.dylib\tLGPL-2.1-or-later\tmay-ship\tx\n"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        r = self.check("--exceptions", self.exc("allow\tlib*.dylib\tLGPL-2.1-or-later\tmay-ship\tx\n"))
        self.assertNotEqual(r.returncode, 0, r.stdout)
        self.assertIn("wildcard outside the version part", r.stderr)

    def test_brew_public_domain_is_judgeable(self):
        self.assertEqual(tpl.brew_spdx("Public Domain"), "publicDomain")
        # Exactly LicenseRef-Homebrew-public-domain reads as publicDomain, which
        # the crate list now accepts (lead decision 2, 05:43).
        lic = tpl.brew_spdx(["HPND-sell-variant", "Unicode-3.0", "MIT-Modern-Variant", "MIT",
                             "LicenseRef-Homebrew-public-domain"])
        self.assertEqual(lic, "HPND-sell-variant AND Unicode-3.0 AND MIT-Modern-Variant AND MIT AND publicDomain")
        self.assertIsNone(tpl.runtime_licence_problem(lic))
        self.assertIsNone(tpl.runtime_licence_problem("MIT AND LicenseRef-Homebrew-public-domain", shipped=True))
        r = self.check("--deps", self.deps(("fontconfig", "MIT AND LicenseRef-Homebrew-public-domain",
                                            "INSTALL_RECEIPT.json runtime dependency")))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        for other in ("LicenseRef-Proprietary", "LicenseRef-Homebrew-cannot-represent",
                      "MIT AND LicenseRef-Homebrew-anything-else"):
            with self.subTest(other=other):
                self.assertIsNotNone(tpl.runtime_licence_problem(tpl.brew_spdx(other)))
                self.assertFails("runtime dependency planted",
                                 "--deps", self.deps(("planted", other, "depend")))

    def test_public_domain_crates_pass(self):
        self.assertTrue(tpl.allowed("publicDomain"))
        self.assertTrue(tpl.allowed("MIT AND publicDomain"))
        self.write(tpl.NOTICE_NAME, GOOD_NOTICE +
                   "\nCrate: pdone 1.0.0\nLicence: publicDomain\nSource: x\n"
                   "\nCrate: pdtwo 1.0.0\nLicence: MIT AND publicDomain\nSource: x\n")
        r = self.check()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
    def test_recorded_licences_follow_the_same_rule(self):
        for lic in ("LicenseRef-Anthropic-Commercial-Terms", "SSPL-1.0", "BUSL-1.1", "custom", "free"):
            with self.subTest(lic=lic):
                for line in (f"allow\tplanted\t{lic}\tnever-shipped\treviewed\n",
                             f"dep\tplanted\t{lic}\treviewed\n"):
                    r = self.check("--exceptions", self.exc(line))
                    self.assertNotEqual(r.returncode, 0, r.stdout)
                    self.assertIn("rejected", r.stderr)

    # MEDIUM: every program the code runs is known

    NOT_RUN_BY_SHIPPED_CODE = {
        "false": "tests only (trash.rs and mir/guard.rs test modules)",
        "kill": "tests only (transition_witness, compiled under cfg(test))",
        "git": "build time only (hypodj-build-info, a build-dependency)",
        "cargo": "tests only (hypodj-nl test module)",
        "/nonexistent/hypodj-worker": "tests only (mir/guard.rs)",
    }

    def test_every_command_literal_in_the_crates_is_a_known_helper(self):
        import re as _re
        crates = os.path.join(HERE, "..", "..", "crates")
        if not os.path.isdir(crates):
            self.skipTest("no crates/ beside packaging/")
        found = {}
        for dirpath, _, files in os.walk(crates):
            if "/target" in dirpath:
                continue
            for n in files:
                if n.endswith(".rs"):
                    with open(os.path.join(dirpath, n), encoding="utf-8") as f:
                        for m in _re.finditer(r'Command::new\(\s*r?"([^"]+)"', f.read()):
                            found.setdefault(m.group(1), os.path.relpath(os.path.join(dirpath, n), crates))
        self.assertTrue(found, "no Command::new literal found; the scan is broken")
        missing = {p: where for p, where in found.items()
                   if p not in tpl.HELPER_NAMES and p not in self.NOT_RUN_BY_SHIPPED_CODE}
        self.assertEqual(missing, {}, "programs the code runs that the check does not know: add each "
                         "to HELPER_NAMES and give it an allow or pending-runtime entry")
        # Names built from strings rather than Command::new literals.
        for p in ("systemctl", "launchctl", "ssh"):
            self.assertIn(p, tpl.HELPER_NAMES)

    def test_every_helper_is_covered_by_the_repo_exceptions(self):
        exc = tpl.read_exceptions(self.REPO_EXC)
        for h in tpl.HELPER_NAMES:
            with self.subTest(helper=h):
                self.assertTrue(exc.allowed_runtime(h) or exc.pending_runtime(h)
                                or exc.accepted_runtime(h), h)
                self.assertIsNotNone(exc.never_shipped(h), h)

    def test_planted_djc_running_xdg_open_and_systemctl_is_judged(self):
        self.plant_exe("bin/djc", "\x7fELF..xdg-open..systemctl..agpltool")
        r = self.check("--exceptions", self.REPO_EXC)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("allowlisted runtime name: xdg-open (helper named by bin/djc)", r.stdout)
        self.assertIn("allowlisted runtime name: systemctl (helper named by bin/djc)", r.stdout)
        # Without their entries they fail: nothing the code runs passes unjudged.
        with open(self.REPO_EXC) as f:
            text = "".join(l for l in f if not l.startswith(("allow\txdg-open\t", "allow\tsystemctl\t")))
        self.assertFails("reaches xdg-open (helper named by bin/djc): no licence data and not on the "
                         "allowlist", "--exceptions", self.exc(text))

    def test_claude_is_a_reviewed_never_shipped_acceptance(self):
        # Decided 17 Dec 2026: the user's own Claude Code, run as a separate
        # program, never shipped (https://code.claude.com/docs/en/legal-and-compliance).
        self.plant_exe("bin/djc", "\x7fELF..claude..")
        r = self.check("--exceptions", self.REPO_EXC)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertNotIn("OPEN DECISION", r.stdout)
        self.assertIn("claude (helper named by bin/djc): no licence data; reviewed never-shipped "
                      "acceptance [claude-code-user-installed]", r.stdout)
        # As an optional dependency too.
        r = self.check("--deps", self.deps(("claude-code", "", ".PKGINFO optdepend")),
                       "--exceptions", self.REPO_EXC)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("claude-code: optional, installed by the user, not shipped (.PKGINFO optdepend); "
                      "no licence data; reviewed never-shipped acceptance [claude-code-user-installed]",
                      r.stdout)
        # Shipping it fails, wherever it sits.
        for rel in ("bin/claude", "lib/node_modules/claude-code/cli.js"):
            with self.subTest(rel=rel):
                self.plant_exe(rel, "\x7fELF")
                r = self.check("--exceptions", self.REPO_EXC)
                self.assertEqual(r.returncode, 1, r.stdout)
                self.assertIn("never-shipped", r.stdout)
                os.remove(os.path.join(self.stage, rel))
        shutil.rmtree(os.path.join(self.stage, "lib/node_modules"))
        # It never covers a closure member (a Nix closure that carried it would ship it).
        self.assertFails("reaches claude-code-2.0.0 (runtime closure)", "--closure",
                         self.closure(("claude-code-2.0.0", None)), "--exceptions", self.REPO_EXC)
        # A proprietary licence it carries is still refused: the acceptance answers
        # only missing licence data on a program the artefact runs.
        self.assertFails("reaches claude (runtime closure), which is LicenseRef-Proprietary",
                         "--exceptions", self.REPO_EXC,
                         "--closure", self.closure(("claude", "LicenseRef-Proprietary")))
        with open(self.REPO_EXC) as f:
            text = "".join(l for l in f if not l.startswith("accepted-runtime\t"))
        self.assertFails("reaches claude (helper named by bin/djc): no licence data and not on the "
                         "allowlist", "--exceptions", self.exc(text))

    # MEDIUM: shared libraries

    def test_unlisted_shared_libraries_fail(self):
        self.write_bin("lib/libmystery.dylib", "\xcf\xfa\xed\xfe\x0c\x00\x00\x01\x00\x00\x00\x00\x06\x00\x00\x00")
        self.write_bin("lib/libagplthing.so.1", "\x7fELF\x02\x01\x01")
        r = self.check()
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("shared library lib/libmystery.dylib ships without a row in a dylib notice", r.stdout)
        self.assertIn("shared library lib/libagplthing.so.1 ships without a row", r.stdout)
        # Named in a notice: judged by the notice's rule (AGPL fails, LGPL passes).
        self.write("THIRD-PARTY-NOTICES.txt", "libmystery.dylib    mystery 1     MIT\n"
                   "libagplthing.so.1   agplthing 1   AGPL-3.0-only\n")
        r = self.check()
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("bundled library not allowed: libagplthing.so.1", r.stdout)
        self.assertNotIn("shared library lib/libmystery.dylib", r.stdout)
        # A may-ship entry with a recorded licence also accounts for one.
        self.write("THIRD-PARTY-NOTICES.txt", "libmystery.dylib    mystery 1     MIT\n")
        r = self.check("--exceptions", self.exc("allow\tlib*.so.1\tMIT\tmay-ship\treviewed\n"))
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("wildcard outside the version part", r.stderr)
        self.assertFails("shared library lib/libagplthing.so.1 ships without", "--exceptions",
                         self.exc("allow\tlibagplthing.so.*\tMIT\tmay-ship\treviewed\n"))
        r = self.check("--exceptions", self.exc("allow\tlibagplthing.so.1\tMIT\tmay-ship\treviewed\n"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        r = self.check("--exceptions", self.exc("allow\tlibagplthing.so.1\tMIT\tmay-ship\treviewed\n"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)


QT_NOTICE_SCRIPT = os.path.join(HERE, "..", "macos", "qt-notice.py")


class QtNotice(Fixture):
    """A fake macdeployqt'd app: Qt frameworks need QT-NOTICE.txt."""

    def setUp(self):
        super().setUp()
        self.app = os.path.join(self.stage, "HypoDJ.app")
        for fw in ("QtCore", "QtQml", "QtQuick"):
            self.write_bin(f"HypoDJ.app/Contents/Frameworks/{fw}.framework/Versions/A/{fw}", "\xcf\xfa\xed\xfe")
        import plistlib
        p = os.path.join(self.app, "Contents/Frameworks/QtCore.framework/Resources/Info.plist")
        os.makedirs(os.path.dirname(p))
        with open(p, "wb") as f:
            plistlib.dump({"CFBundleShortVersionString": "6.10.1"}, f)
        self.write_bin("HypoDJ.app/Contents/PlugIns/platforms/libqcocoa.dylib", "\xcf\xfa\xed\xfe")
        self.write("HypoDJ.app/Contents/Resources/qml/QtQuick/Controls/qmldir", "module QtQuick.Controls\n")
        # A fake Homebrew Qt keg holding exactly these frameworks and plugin.
        self.keg = os.path.join(self.tmp, "qtbase-keg")
        for fw in ("QtCore", "QtQml", "QtQuick"):
            os.makedirs(os.path.join(self.keg, f"lib/{fw}.framework/Versions/A"))
            open(os.path.join(self.keg, f"lib/{fw}.framework/Versions/A/{fw}"), "w").close()
        os.makedirs(os.path.join(self.keg, "share/qt/plugins/platforms"))
        open(os.path.join(self.keg, "share/qt/plugins/platforms/libqcocoa.dylib"), "w").close()

    def test_qt_without_notice_fails(self):
        self.assertFails("Qt frameworks ship (QtCore, QtQml, QtQuick) but no QT-NOTICE.txt does")

    def test_generated_notice_passes_and_says_what_it_must(self):
        r = subprocess.run([sys.executable, QT_NOTICE_SCRIPT, self.app, "--qt-prefix", self.keg], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        with open(os.path.join(self.app, "Contents/Resources/QT-NOTICE.txt")) as f:
            text = f.read()
        self.assertIn("Qt version: 6.10.1 (read from QtCore.framework Info.plist in this bundle)", text)
        self.assertIn("Qt source archive: https://download.qt.io/archive/qt/6.10/6.10.1/single/"
                      "qt-everywhere-src-6.10.1.tar.xz", text)
        self.assertIn("under the terms of the LGPL-3.0", text)
        self.assertIn("https://download.qt.io/archive/qt/6.10/6.10.1/submodules/", text)
        self.assertIn("  QtQuick\n", text)
        self.assertIn("platforms/libqcocoa.dylib", text)
        self.assertIn("QtQuick.Controls", text)
        self.assertIn("GNU LESSER GENERAL PUBLIC LICENSE", text)
        self.assertIn("GNU GENERAL PUBLIC LICENSE", text)
        r = self.check()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("note: Qt frameworks (3) carry QT-NOTICE.txt", r.stdout)
        self.assertIn("note: Qt 6.10.1, source archive https://download.qt.io/archive/qt/6.10/6.10.1/"
                      "single/qt-everywhere-src-6.10.1.tar.xz", r.stdout)

    def generated(self):
        subprocess.run([sys.executable, QT_NOTICE_SCRIPT, self.app, "--qt-prefix", self.keg], check=True, capture_output=True)
        p = os.path.join(self.app, "Contents/Resources/QT-NOTICE.txt")
        with open(p) as f:
            return p, f.read()

    def test_notice_without_exact_version_fails(self):
        p, text = self.generated()
        with open(p, "w") as f:
            f.write(text.replace("Qt version: 6.10.1 ", "Qt version: 6.10 "))
        self.assertFails("no exact Qt version")

    def test_notice_without_archive_url_fails(self):
        p, text = self.generated()
        with open(p, "w") as f:
            f.write("\n".join(l for l in text.split("\n") if not l.startswith("Qt source archive:")))
        self.assertFails("no Qt source archive URL")

    def test_notice_with_archive_of_another_version_fails(self):
        p, text = self.generated()
        with open(p, "w") as f:
            f.write(text.replace("Qt source archive: https://download.qt.io/archive/qt/6.10/6.10.1/single/"
                                 "qt-everywhere-src-6.10.1.tar.xz",
                                 "Qt source archive: https://download.qt.io/archive/qt/6.9/6.9.0/single/"
                                 "qt-everywhere-src-6.9.0.tar.xz"))
        self.assertFails("is not the archive of Qt 6.10.1")

    def test_generator_refuses_without_an_exact_version(self):
        import plistlib
        p = os.path.join(self.app, "Contents/Frameworks/QtCore.framework/Resources/Info.plist")
        with open(p, "wb") as f:
            plistlib.dump({"CFBundleShortVersionString": "6.10"}, f)
        r = subprocess.run([sys.executable, QT_NOTICE_SCRIPT, self.app, "--qt-prefix", self.keg], capture_output=True, text=True)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("no exact Qt version", r.stderr)
        # The build's qmake fills in the patch level when it agrees with the bundle.
        r = subprocess.run([sys.executable, QT_NOTICE_SCRIPT, self.app, "--qt-prefix", self.keg, "6.10.1"], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        r = subprocess.run([sys.executable, QT_NOTICE_SCRIPT, self.app, "--qt-prefix", self.keg, "6.9.2"], capture_output=True, text=True)
        self.assertNotEqual(r.returncode, 0)

    def test_archive_url_patterns_agree(self):
        spec = importlib.util.spec_from_file_location("qtn", QT_NOTICE_SCRIPT)
        qtn = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(qtn)
        self.assertEqual(qtn.ARCHIVE_URL, tpl.QT_ARCHIVE_URL)

    def test_notice_lists_qt_library_files_and_an_unlisted_one_fails(self):
        subprocess.run([sys.executable, QT_NOTICE_SCRIPT, self.app, "--qt-prefix", self.keg], check=True, capture_output=True)
        with open(os.path.join(self.app, "Contents/Resources/QT-NOTICE.txt")) as f:
            text = f.read()
        self.assertIn("Qt library files in this bundle (paths under Contents/):", text)
        self.assertIn("  PlugIns/platforms/libqcocoa.dylib\n", text)
        self.assertIn("  Frameworks/QtCore.framework/Versions/A/QtCore\n", text)
        own = text.split("=" * 72)[0]  # our wording, before the appended licence text
        self.assertNotIn("unmodified", own)
        self.assertIn("install_name_tool", own)
        self.assertEqual(self.check().returncode, 0)
        self.write_bin("HypoDJ.app/Contents/PlugIns/imageformats/libqjpeg.dylib", "\xcf\xfa\xed\xfe")
        self.assertFails("shared library HypoDJ.app/Contents/PlugIns/imageformats/libqjpeg.dylib ships "
                         "without a row")

    def test_notice_names_its_source_factually(self):
        # Lead 2026-12-16: no "unmodified" claim; the exact version, Homebrew's
        # formulae (where its patches are visible) and the upstream archive.
        r = subprocess.run([sys.executable, QT_NOTICE_SCRIPT, self.app, "--qt-prefix", self.keg, "--homebrew"],
                           capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        with open(os.path.join(self.app, "Contents/Resources/QT-NOTICE.txt")) as f:
            text = f.read()
        own = text.split("=" * 72)[0]  # our wording; the GPL-3.0 text says "unmodified Program"
        self.assertNotIn("unmodified", own.lower())
        self.assertIn("Qt version: 6.10.1 ", text)
        self.assertIn("they were built by Homebrew from Qt 6.10.1.", text)
        self.assertIn("  https://github.com/Homebrew/homebrew-core/blob/main/Formula/q/qtbase.rb\n", text)
        self.assertIn("  https://github.com/Homebrew/homebrew-core/blob/main/Formula/q/qtdeclarative.rb\n", text)
        self.assertIn("any patches Homebrew applies", text)
        self.assertIn("Qt source archive: https://download.qt.io/archive/qt/6.10/6.10.1/single/"
                      "qt-everywhere-src-6.10.1.tar.xz", text)
        self.assertIn("install_name_tool", text)
        self.assertNotIn("enough", own.lower())
        # The check's own requirements still pass (exact version, archive URL, LGPL text).
        r = self.check()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("note: Qt 6.10.1, source archive https://download.qt.io/archive/qt/6.10/6.10.1/", r.stdout)
        # Without --homebrew the notice claims no supplier.
        subprocess.run([sys.executable, QT_NOTICE_SCRIPT, self.app, "--qt-prefix", self.keg], check=True, capture_output=True)
        with open(os.path.join(self.app, "Contents/Resources/QT-NOTICE.txt")) as f:
            text = f.read()
        self.assertNotIn("Homebrew", text)
        self.assertIn("did not\nrecord which package supplied Qt", text)

    def test_a_non_qt_plugin_is_not_covered_by_the_qt_notice(self):
        # Review of a2b2874: any dylib under PlugIns counted as Qt.
        macho = "\xcf\xfa\xed\xfe\x0c\x00\x00\x01\x00\x00\x00\x00\x06\x00\x00\x00"
        self.write_bin("HypoDJ.app/Contents/PlugIns/extra/libgplthing.dylib", macho)
        out = os.path.join(self.tmp, "non-qt.txt")
        r = subprocess.run([sys.executable, QT_NOTICE_SCRIPT, self.app, "--qt-prefix", self.keg,
                            "--non-qt-out", out], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        with open(out) as f:
            self.assertEqual(f.read(), "PlugIns/extra/libgplthing.dylib\n")
        with open(os.path.join(self.app, "Contents/Resources/QT-NOTICE.txt")) as f:
            text = f.read()
        self.assertNotIn("libgplthing", text)
        self.assertIn("  PlugIns/platforms/libqcocoa.dylib\n", text)
        self.assertFails("shared library HypoDJ.app/Contents/PlugIns/extra/libgplthing.dylib ships without a row")
        # With its own judged row it is judged like any bundled library.
        self.write("HypoDJ.app/Contents/Resources/THIRD-PARTY-NOTICES.txt",
                   "libgplthing.dylib  gplthing 1  GPL-3.0-only\n")
        self.assertFails("GPL bundled library with no pending exception naming it: libgplthing.dylib")
        self.write("HypoDJ.app/Contents/Resources/THIRD-PARTY-NOTICES.txt",
                   "libgplthing.dylib  gplthing 1  MIT\n")
        r = self.check()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_only_the_qt_library_files_section_covers_libraries(self):
        subprocess.run([sys.executable, QT_NOTICE_SCRIPT, self.app, "--qt-prefix", self.keg],
                       check=True, capture_output=True)
        p = os.path.join(self.app, "Contents/Resources/QT-NOTICE.txt")
        with open(p) as f:
            text = f.read()
        macho = "\xcf\xfa\xed\xfe\x0c\x00\x00\x01\x00\x00\x00\x00\x06\x00\x00\x00"
        self.write_bin("HypoDJ.app/Contents/PlugIns/extra/libsneaky.dylib", macho)
        # An indented line elsewhere (here above the section, like the formula
        # links and the licence text) names the library: it covers nothing.
        with open(p, "w") as f:
            f.write(text.replace("Qt frameworks in this bundle:",
                                 "  PlugIns/extra/libsneaky.dylib\n  libsneaky.dylib\n\nQt frameworks in this bundle:"))
        self.assertFails("shared library HypoDJ.app/Contents/PlugIns/extra/libsneaky.dylib ships without a row")
        # Without a keg, a plugin is not identifiable as Qt and is not listed.
        subprocess.run([sys.executable, QT_NOTICE_SCRIPT, self.app], check=True, capture_output=True)
        with open(p) as f:
            self.assertNotIn("PlugIns/platforms/libqcocoa.dylib", f.read())

    def test_a_stale_notice_version_fails(self):
        # Review of 3a54fcf: the version was only compared with the notice's own URL.
        subprocess.run([sys.executable, QT_NOTICE_SCRIPT, self.app, "--qt-prefix", self.keg],
                       check=True, capture_output=True)
        p = os.path.join(self.app, "Contents/Resources/QT-NOTICE.txt")
        with open(p) as f:
            text = f.read()
        with open(p, "w") as f:
            f.write(text.replace("6.10.1", "6.9.0").replace("6.10/", "6.9/"))
        self.assertFails("names Qt 6.9.0, but the bundle's QtCore.framework Info.plist says 6.10.1 "
                         "(a stale notice)")
        # Where the plist holds only x.y, the notice must agree on x.y.
        import plistlib
        plist = os.path.join(self.app, "Contents/Frameworks/QtCore.framework/Resources/Info.plist")
        with open(plist, "wb") as f:
            plistlib.dump({"CFBundleShortVersionString": "6.10"}, f)
        self.assertFails("says 6.10 (a stale notice)")
        with open(p, "w") as f:
            f.write(text)
        r = self.check()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_notice_missing_a_framework_fails(self):
        subprocess.run([sys.executable, QT_NOTICE_SCRIPT, self.app, "--qt-prefix", self.keg], check=True, capture_output=True)
        self.write_bin("HypoDJ.app/Contents/Frameworks/QtNetwork.framework/Versions/A/QtNetwork", "\xcf\xfa\xed\xfe")
        self.assertFails("does not list QtNetwork")

    def test_notice_without_lgpl_text_fails(self):
        self.write("HypoDJ.app/Contents/Resources/QT-NOTICE.txt",
                   "Qt\nCorresponding source: x\n  QtCore\n  QtQml\n  QtQuick\n")
        self.assertFails("no LGPL-3.0 text")


class ContentSniffing(Fixture):
    """Renamed weights are caught by content; ordinary files are not."""

    def safetensors(self):
        import json
        import struct
        hdr = json.dumps({"w": {"dtype": "F32", "shape": [2], "data_offsets": [0, 8]}}).encode()
        return struct.pack("<Q", len(hdr)) + hdr + b"\0" * 8

    def write_bytes(self, rel, data):
        p = os.path.join(self.stage, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "wb") as f:
            f.write(data)
        return p

    def test_renamed_weights_fail(self):
        import zipfile
        cases = {
            "share/cover.jpg": (self.safetensors(), "safetensors"),
            "share/notes.bin": (b"GGUF\x03\0\0\0" + b"\0" * 64, "GGUF"),
            "share/legacy.dat": (b"\x80\x02" + tpl.TORCH_LEGACY_MAGIC + b".", "PyTorch (legacy pickle)"),
            "share/graph.dat": (b"\x0a\x20\x0a\x05input\x12\x0bPlaceholder*\x0b\x0a\x05dtype\x12\x020\x01",
                                "TensorFlow graph"),
            "share/model.cfg": (b"\x08\x07\x12\x07pytorch\x1a\x032.1:\x00", "ONNX (ModelProto)"),
        }
        for rel, (data, kind) in cases.items():
            with self.subTest(rel=rel):
                self.write_bytes(rel, data)
                self.assertFails(f"model weights by content ({kind}")
                os.remove(os.path.join(self.stage, rel))
        p = os.path.join(self.stage, "share/cache.dat")
        with zipfile.ZipFile(p, "w") as z:
            z.writestr("archive/data.pkl", b"\x80\x02}q\x00.")
            z.writestr("archive/data/0", b"\0" * 16)
        self.assertFails("model weights by content (PyTorch (zip with data.pkl)): share/cache.dat")

    def make_zip(self, rel, entries, nested=None):
        import zipfile
        p = os.path.join(self.stage, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with zipfile.ZipFile(p, "w", zipfile.ZIP_STORED) as z:
            for name, data in entries:
                z.writestr(name, data)
        return p

    def test_zips_are_inspected_whatever_their_name(self):
        # Review of 3a54fcf: a 20 MiB zip named assets.dat holding an Essentia
        # model passed, as did assets.zip and a small zip with a .pb.
        big = os.urandom(1 << 20) * 20
        for rel in ("assets/assets.dat", "assets/assets.zip"):
            with self.subTest(rel=rel):
                self.make_zip(rel, [("weights/discogs-effnet-bs64-1.pb", big)])
                self.assertFails(f"zip entry weights/discogs-effnet-bs64-1.pb): {rel}")
                os.remove(os.path.join(self.stage, rel))
        self.make_zip("share/res.dat", [("model.pb", os.urandom(2048))])
        self.assertFails("model weights by name: zip entry model.pb")
        os.remove(os.path.join(self.stage, "share/res.dat"))
        # A zip named after a model fails by its own name.
        self.make_zip("share/msd-musicnn-1.zip", [("README.txt", b"hello\n")])
        self.assertFails("model files: share/msd-musicnn-1.zip")
        os.remove(os.path.join(self.stage, "share/msd-musicnn-1.zip"))
        # Content of an innocently named entry.
        import json
        import struct
        hdr = json.dumps({"w": {"dtype": "F32", "shape": [2], "data_offsets": [0, 8]}}).encode()
        self.make_zip("share/icons.zip", [("cover.jpg", struct.pack("<Q", len(hdr)) + hdr + b"\0" * 8)])
        self.assertFails("safetensors in zip entry cover.jpg")
        os.remove(os.path.join(self.stage, "share/icons.zip"))
        # One level of nesting is opened.
        import io
        import zipfile
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w") as z:
            z.writestr("deep/model.onnx", b"\x08\x07\x12\x07pytorch")
        self.make_zip("share/outer.zip", [("inner.zip", buf.getvalue())])
        self.assertFails("model weights by name: zip entry deep/model.onnx, inside zip entry inner.zip")
        os.remove(os.path.join(self.stage, "share/outer.zip"))
        # A zip of 16 MiB or more of unrecognised binary entries is suspicious.
        self.make_zip("share/pack.bin", [("data.bin", os.urandom(1 << 20) * 17)])
        self.assertFails("zip of 17 MiB uncompressed with unrecognised binary entries (suspicious")
        os.remove(os.path.join(self.stage, "share/pack.bin"))
        # An ordinary zip of text and resources passes, even a big one.
        self.make_zip("share/docs.zip", [("README.txt", b"hello\n"), ("icons/app.svg", b"<svg/>"),
                                         ("strings/big.txt", b"text line\n" * ((17 << 20) // 10))])
        r = self.check()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_small_npy_hdf5_and_tflite_are_caught_by_magic(self):
        # Lead decision on 4f9090c: about 4 KB samples, whatever their name.
        samples = {
            "share/a.dat": (b"\x93NUMPY\x01\x00v\x00{'descr': '<f4', 'fortran_order': False, 'shape': (1000,), }"
                            + b" " * 40 + b"\n" + os.urandom(4000), "NumPy array (.npy)"),
            "share/b.dat": (b"\x89HDF\r\n\x1a\n" + os.urandom(4088), "HDF5 (Keras weights)"),
            "share/c.dat": (os.urandom(4) + b"TFL3" + os.urandom(4088), "TensorFlow Lite (TFL3)"),
        }
        for rel, (data, kind) in samples.items():
            with self.subTest(rel=rel):
                self.write_bytes(rel, data)
                self.assertFails(f"model weights by content ({kind}): {rel}")
                os.remove(os.path.join(self.stage, rel))
                # The same inside a zip, under an innocent name.
                import zipfile
                zp = os.path.join(self.stage, "share/res.zip")
                with zipfile.ZipFile(zp, "w") as z:
                    z.writestr("resource.bin", data)
                self.assertFails(f"{kind} in zip entry resource.bin")
                os.remove(zp)
        # .npy by name, in the tree and in a zip.
        self.write_bytes("share/w.npy", b"plain")
        self.assertFails("model weights: share/w.npy")
        os.remove(os.path.join(self.stage, "share/w.npy"))
        # Ordinary small binaries still pass.
        self.write_bytes("lib/libsmall.so", b"\x7fELF" + os.urandom(4092))
        self.write_bytes("THIRD-PARTY-NOTICES.txt", b"libsmall.so  small 1  MIT\n")
        self.write_bytes("share/random.bin", b"\x00\x01" + os.urandom(4094))
        self.write_bytes("share/icon.icns", b"icns" + os.urandom(4092))
        r = self.check()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_big_unrecognised_blob_is_suspicious(self):
        self.write_bytes("share/blob.dat", os.urandom(1024) * (tpl.SUSPICIOUS_BYTES // 1024))
        self.assertFails("unrecognised binary blob of 16 MiB (suspicious")

    def test_ordinary_files_do_not_trip(self):
        import zipfile
        self.write_bytes("share/icons/hypodj.svg", b"<svg xmlns='http://www.w3.org/2000/svg'/>")
        self.write_bytes("share/icon.png", b"\x89PNG\r\n\x1a\n" + os.urandom(4096))
        # The app's own binaries, however big, are executables, not blobs.
        self.write_bytes("bin/hypodj", b"\x7fELF" + os.urandom(1024) * (tpl.SUSPICIOUS_BYTES // 1024 + 1))
        self.write_bytes("lib/libmpv.2.dylib", b"\xcf\xfa\xed\xfe" + os.urandom(65536))
        self.write_bytes("THIRD-PARTY-NOTICES.txt",
                         b"libmpv.2.dylib      mpv 0.42.0    MIT\n")
        self.write_bytes("share/big.txt", b"hello world\n" * (tpl.SUSPICIOUS_BYTES // 12 + 1))
        with zipfile.ZipFile(os.path.join(self.stage, "share/docs.zip"), "w") as z:
            z.writestr("README.txt", "hi")
        r = self.check()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)


class ThirdPartySource(unittest.TestCase):
    """packaging/macos/third-party-source.py reads every source form a
    Homebrew formula names (interrogation of #54: in-repo patch files were
    neither fetched nor listed)."""
    FORMULA = """class Fixture < Formula
  url "https://example.org/fixture-1.0.tar.xz"
  sha256 "%s"

  livecheck do
    url "https://example.org/releases/"
  end

  head do
    url "https://example.org/fixture.git", branch: "main"
  end

  resource "extra" do
    url "https://example.org/extra-2.0.tar.gz"
    sha256 "%s"
  end

  patch do
    url "https://example.org/fix.diff"
    sha256 "%s"
  end

  patch do
    file "Patches/glib/hardcoded-paths.diff"
  end

  patch :p0, :DATA

  def install
  end
end

__END__
--- a/x
+++ b/x
  url "https://example.org/not-a-source.tar.gz"
""" % ("a" * 64, "b" * 64, "c" * 64)

    def load(self):
        path = os.path.join(HERE, "..", "macos", "third-party-source.py")
        sp = importlib.util.spec_from_file_location("tps", path)
        mod = importlib.util.module_from_spec(sp)
        sp.loader.exec_module(mod)
        return mod

    def test_every_patch_form(self):
        pairs, files, inline, unpinned = self.load().formula_sources(self.FORMULA)
        self.assertEqual(pairs, [("https://example.org/fixture-1.0.tar.xz", "a" * 64),
                                 ("https://example.org/extra-2.0.tar.gz", "b" * 64),
                                 ("https://example.org/fix.diff", "c" * 64)])
        self.assertEqual(files, ["Patches/glib/hardcoded-paths.diff"])
        self.assertTrue(inline)
        self.assertEqual(unpinned, [])

    def test_bare_data_and_heredoc_patches_are_inline(self):
        mod = self.load()
        for form in ("  patch :DATA\n", "  patch <<~EOS\n    diff\n  EOS\n"):
            with self.subTest(form=form):
                rb = 'class F < Formula\n  url "https://e/x.tgz"\n  sha256 "%s"\n%send\n' % ("d" * 64, form)
                self.assertTrue(mod.formula_sources(rb)[2])
        rb = 'class F < Formula\n  url "https://e/x.tgz"\n  sha256 "%s"\nend\n' % ("d" * 64)
        self.assertEqual(mod.formula_sources(rb), ([("https://e/x.tgz", "d" * 64)], [], False, []))

    def test_a_source_with_no_sha256_is_reported(self):
        rb = 'class F < Formula\n  url "https://e/x.git", tag: "v1"\nend\n'
        self.assertEqual(self.load().formula_sources(rb)[3], ["https://e/x.git"])


@unittest.skipUnless(shutil.which("cargo"), "needs cargo")
class Generate(unittest.TestCase):
    """A throwaway workspace whose binary links two path crates: one MIT with a
    licence file, one planted AGPL. generate must list both, carry the MIT
    text, write the same bytes twice, and fail on the AGPL one."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="tpl-gen-")

        def crate(rel, toml, files):
            d = os.path.join(self.tmp, rel)
            os.makedirs(os.path.join(d, "src"))
            with open(os.path.join(d, "Cargo.toml"), "w") as f:
                f.write(toml)
            for n, t in files.items():
                with open(os.path.join(d, n), "w") as f:
                    f.write(t)

        crate("app", '[package]\nname = "app"\nversion = "0.1.0"\nedition = "2021"\n'
              'license = "FSL-1.1-MIT"\n[workspace]\n[dependencies]\n'
              'goodlib = { path = "../goodlib" }\nplanted = { path = "../planted" }\n'
              'nofile = { path = "../nofile" }\n'
              '[build-dependencies]\nbuildonly = { path = "../buildonly" }\n',
              {"src/main.rs": "fn main() {}\n"})
        crate("goodlib", '[package]\nname = "goodlib"\nversion = "1.2.3"\nedition = "2021"\n'
              'license = "MIT"\n', {"src/lib.rs": "", "LICENSE-MIT": "MIT planted text\n"})
        crate("planted", '[package]\nname = "planted"\nversion = "0.0.1"\nedition = "2021"\n'
              'license = "AGPL-3.0-only"\n', {"src/lib.rs": ""})
        crate("buildonly", '[package]\nname = "buildonly"\nversion = "0.0.1"\nedition = "2021"\n'
              'license = "GPL-3.0-only"\n', {"src/lib.rs": ""})
        crate("nofile", '[package]\nname = "nofile"\nversion = "0.3.0"\nedition = "2021"\n'
              'license = "MIT"\n', {"src/lib.rs": ""})
        env = dict(os.environ, CARGO_NET_OFFLINE="true",
                   CARGO_TARGET_DIR=os.path.join(self.tmp, "target"))
        subprocess.run(["cargo", "generate-lockfile", "--offline", "--manifest-path",
                        os.path.join(self.tmp, "app", "Cargo.toml")],
                       check=True, capture_output=True, env=env)
        self.env = env

    def tearDown(self):
        shutil.rmtree(self.tmp)

    def gen(self, out):
        return subprocess.run([sys.executable, SCRIPT, "generate", "--bin", "app",
                               "--manifest-path", os.path.join(self.tmp, "app", "Cargo.toml"),
                               out], capture_output=True, text=True, env=self.env)

    def test_generate(self):
        a, b = os.path.join(self.tmp, "a.txt"), os.path.join(self.tmp, "b.txt")
        ra, rb = self.gen(a), self.gen(b)
        self.assertEqual(ra.returncode, 1, ra.stdout + ra.stderr)
        self.assertIn("planted 0.0.1: licence not allowed", ra.stderr)
        with open(a) as f:
            text = f.read()
        with open(b) as f:
            self.assertEqual(text, f.read())
        self.assertIn("Crate: goodlib 1.2.3", text)
        self.assertIn("MIT planted text", text)
        self.assertIn("Crate: planted 0.0.1", text)
        self.assertNotIn("buildonly", text)
        self.assertNotIn("Crate: app ", text)
        self.assertNotIn(self.tmp, text)
        # A crate with no licence file gets its standard text, said honestly.
        self.assertIn("Crate: nofile 0.3.0", text)
        self.assertIn("Licence file: none in the published crate.", text)
        self.assertIn("the copyright line in the standard text is the SPDX placeholder", text)
        self.assertIn("Licence standard MIT text: text", text)
        self.assertNotIn("reproduced under that name in another crate", text)
        # One with no standard text available fails generation.
        self.assertIn("planted 0.0.1: publishes no licence file, and packaging/licences/ has no "
                      "standard text for AGPL-3.0-only", ra.stderr)
        # And the paid-bundle check catches the same crate in what ships.
        stage = os.path.join(self.tmp, "stage")
        os.makedirs(stage)
        shutil.copy(a, os.path.join(stage, tpl.NOTICE_NAME))
        r = run("check", stage)
        self.assertEqual(r.returncode, 1)
        self.assertIn("planted 0.0.1", r.stdout)


if __name__ == "__main__":
    unittest.main(verbosity=2)
