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

    def test_exception_needs_exact_licence(self):
        exc = {("libmpv2", "LGPL-2.1"): "relinkable"}
        self.assertTrue(tpl.verdict("libmpv2", "LGPL-2.1", exc)[0])
        self.assertFalse(tpl.verdict("libmpv2", "LGPL-3.0", exc)[0])
        self.assertFalse(tpl.verdict("other", "LGPL-2.1", exc)[0])
        self.assertFalse(tpl.verdict("x", "", exc)[0])


class Check(unittest.TestCase):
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

    def assertFails(self, needle, *extra):
        r = self.check(*extra)
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn(needle, r.stdout)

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
        self.assertFails("forbidden component")

    def test_planted_gpu_daemon_fails(self):
        self.write("libexec/gpud", "binary")
        self.assertFails("forbidden component")

    def test_planted_nc_licence_text_fails(self):
        self.write("share/doc/models/LICENSE",
                   "Attribution-NonCommercial-ShareAlike 4.0 International\n")
        self.assertFails("non-commercial")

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

    def test_lgpl_crate_needs_exception(self):
        self.write(tpl.NOTICE_NAME, GOOD_NOTICE +
                   "\nCrate: libmpv2 4.1.0\nLicence: LGPL-2.1\nSource: x\n")
        self.assertFails("libmpv2 4.1.0: licence not allowed")
        exc = os.path.join(self.tmp, "exc.txt")
        with open(exc, "w") as f:
            f.write("# reviewed\nlibmpv2\tLGPL-2.1\tsource is public, relinkable\n")
        r = self.check("--exceptions", exc)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_planted_agpl_dylib_fails_and_gpl_warns(self):
        table = ("Library             Package       Licence (as declared)\n"
                 "------------------  ------------  ---------------------\n"
                 "libmpv.2.dylib      mpv 0.42.0    GPL-2.0-or-later\n"
                 "libplacebo.dylib    libplacebo 7  LGPL-2.1-or-later\n")
        self.write("THIRD-PARTY-NOTICES.txt", table)
        r = self.check()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("warning: THIRD-PARTY-NOTICES.txt: GPL library ships: libmpv.2.dylib", r.stdout)
        self.assertNotIn("libplacebo", r.stdout)
        self.write("THIRD-PARTY-NOTICES.txt", table + "libplanted.dylib    planted 1     AGPL-3.0-only\n")
        self.assertFails("bundled library not allowed: libplanted.dylib")
        self.write("THIRD-PARTY-NOTICES.txt", table + "libmystery.dylib    unknown       unknown\n")
        self.assertFails("bundled library not allowed: libmystery.dylib")

    def test_missing_notice_fails(self):
        os.remove(os.path.join(self.stage, tpl.NOTICE_NAME))
        self.assertFails("no " + tpl.NOTICE_NAME)

    def test_repo_exceptions_file_parses(self):
        exc = tpl.read_exceptions(os.path.join(HERE, "..", "licence-exceptions.txt"))
        self.assertIn(("libmpv2", "LGPL-2.1"), exc)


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
              '[build-dependencies]\nbuildonly = { path = "../buildonly" }\n',
              {"src/main.rs": "fn main() {}\n"})
        crate("goodlib", '[package]\nname = "goodlib"\nversion = "1.2.3"\nedition = "2021"\n'
              'license = "MIT"\n', {"src/lib.rs": "", "LICENSE-MIT": "MIT planted text\n"})
        crate("planted", '[package]\nname = "planted"\nversion = "0.0.1"\nedition = "2021"\n'
              'license = "AGPL-3.0-only"\n', {"src/lib.rs": ""})
        crate("buildonly", '[package]\nname = "buildonly"\nversion = "0.0.1"\nedition = "2021"\n'
              'license = "GPL-3.0-only"\n', {"src/lib.rs": ""})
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
        # And the paid-bundle check catches the same crate in what ships.
        stage = os.path.join(self.tmp, "stage")
        os.makedirs(stage)
        shutil.copy(a, os.path.join(stage, tpl.NOTICE_NAME))
        r = run("check", stage)
        self.assertEqual(r.returncode, 1)
        self.assertIn("planted 0.0.1", r.stdout)


if __name__ == "__main__":
    unittest.main(verbosity=2)
