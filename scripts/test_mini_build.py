"""Tests for mini_build.py: the Mach-O reader, and the dispatch/verify flow against a fake `gh`.

The fake `gh` serves the exact response shapes of the GitHub REST routes the script uses
(workflow runs list, run, artifacts list with `digest`, artifact zip). The Mach-O fixtures are
built byte-for-byte (header + LC_BUILD_VERSION + LC_LOAD_DYLIB); on macOS one is also compiled by
the real clang for both archs.
"""

import hashlib
import io
import json
import os
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import mini_build as mb  # noqa: E402

WF_SHA = "a" * 40
SRC_SHA = "b" * 40
REF = "refs/tags/core-ts-v9.9.9"


def macho(cpu, dylibs=("/usr/lib/libSystem.B.dylib",), minos=(11, 0, 0), pad=1_100_000):
    cputype = {"arm64": 0x0100000C, "x86_64": 0x01000007}[cpu]
    cmds = struct.pack("<IIIIII", 0x32, 24 + 8, 1, (minos[0] << 16) | (minos[1] << 8), 0x000F0000, 0)[:0]
    cmds = struct.pack("<IIIIII", 0x32, 24, 1, (minos[0] << 16) | (minos[1] << 8) | minos[2], 15 << 16, 0)
    for d in dylibs:
        raw = d.encode() + b"\0"
        raw += b"\0" * (-(24 + len(raw)) % 8)
        cmds += struct.pack("<IIIIII", 0xC, 24 + len(raw), 24, 2, 0x10000, 0x10000) + raw
    hdr = struct.pack("<IiiIIIII", 0xFEEDFACF, cputype, 0, 6, 1 + len(dylibs), len(cmds), 0, 0)
    return hdr + cmds + b"\0" * pad


def zip_bytes(files):
    b = io.BytesIO()
    with zipfile.ZipFile(b, "w") as z:
        for n, d in files.items():
            z.writestr(n, d)
    return b.getvalue()


FAKE_GH = r'''#!/usr/bin/env python3
import json, os, sys
st = json.load(open(os.environ["FAKE_GH_STATE"]))
a = sys.argv[1:]
log = open(os.environ["FAKE_GH_STATE"] + ".log", "a")
log.write(" ".join(a) + "\n")
assert a[0] == "api"
route = [x for x in a[1:] if x.startswith("repos/")][0]
post = "-X" in a
if post and route.endswith("/dispatches"):
    if st.get("fail_dispatch"):
        sys.stderr.write("gh: HTTP %s: Resource not accessible by personal access token\n" % st["fail_dispatch"]); sys.exit(1)
    inputs = {x.split("=", 1)[0][7:-1]: x.split("=", 1)[1] for x in a if x.startswith("inputs[")}
    st["nonce"] = inputs["nonce"]; st["inputs"] = inputs
    json.dump(st, open(os.environ["FAKE_GH_STATE"], "w")); sys.exit(0)
if post and route.endswith("/cancel"):
    sys.exit(0)
def run(): 
    r = dict(st["run"]); r["display_title"] = "core-ts-build " + (st.get("title_nonce") or st["nonce"]); return r
if "/workflows/" in route and "/runs" in route:
    print(json.dumps({"workflow_runs": [run()]}))
elif "/artifacts?" in route:
    print(json.dumps({"artifacts": st["artifacts"]}))
elif route.endswith("/zip"):
    sys.stdout.buffer.write(open(st["zips"][route.split("/")[-2]], "rb").read())
else:
    print(json.dumps(run()))
'''


class Env:
    def __init__(self, tc, tamper=None, run_over=None):
        self.d = Path(tempfile.mkdtemp())
        tc.addCleanup(shutil.rmtree, self.d, True)
        bindir = self.d / "bin"; bindir.mkdir()
        gh = bindir / "gh"; gh.write_text(FAKE_GH); gh.chmod(0o755)
        self.state = self.d / "state.json"
        self.targets = list(mb.TARGETS)
        self.files, self.arts, self.zips = {}, [], {}
        tamper = tamper or {}
        # the nonce is only known after dispatch, so the manifest is rewritten lazily in prepare()
        self.tamper, self.run_over = tamper, run_over or {}
        self.bindir = bindir


    def build(self, nonce):
        man = {"nonce": nonce, "source_sha": SRC_SHA, "source_ref": REF, "targets": {}}
        man.update(self.tamper.get("manifest", {}))
        zips, arts = {}, []
        for i, t in enumerate(self.targets):
            spec = mb.TARGETS[t]
            files = {spec["node"]: macho(spec["cpu"]), mb.HOOK.format(target=t): macho(spec["cpu"])}
            files.update(self.tamper.get("files", {}).get(t, {}))
            man["targets"][t] = {n: {"sha256": hashlib.sha256(d).hexdigest(), "size": len(d)} for n, d in files.items()
                                 if n in (spec["node"], mb.HOOK.format(target=t))}
            if "swap" in self.tamper:  # bytes differ from what the manifest claims
                files[spec["node"]] = macho(spec["cpu"], pad=1_200_000)
            zips[mb.ART_PREFIX + t] = zip_bytes(files)
        zips[mb.MANIFEST_ART] = zip_bytes({"manifest.json": json.dumps(man).encode()})
        for i, (n, z) in enumerate(zips.items()):
            p = self.d / f"{n}.zip"; p.write_bytes(z)
            zips[n] = (i + 100, p)
            dg = "sha256:" + hashlib.sha256(z).hexdigest()
            if self.tamper.get("digest") == n:
                dg = "sha256:" + "0" * 64
            art = {"id": i + 100, "name": n, "expired": self.tamper.get("expired") == n, "digest": dg}
            if self.tamper.get("nodigest") == n:
                del art["digest"]
            arts.append(art)
        for k in self.tamper.get("drop", []):
            arts = [a for a in arts if a["name"] != k]
        return arts, {str(i): str(p) for (i, p) in zips.values()}

    def run(self, **kw):
        # first call of the fake after dispatch needs the nonce: patch state lazily via a wrapper
        run = {"id": 7, "html_url": "https://example.invalid/run/7", "status": "completed", "conclusion": "success",
               "path": mb.WORKFLOW_PATH, "event": "workflow_dispatch", "head_branch": "main", "head_sha": WF_SHA,
               "repository": {"full_name": "owner/private"}}
        run.update(self.run_over)
        self.state.write_text(json.dumps({"nonce": "", "run": run, "artifacts": [], "zips": {},
                                          "title_nonce": self.tamper.get("title_nonce", ""),
                                          "fail_dispatch": self.tamper.get("fail_dispatch", "")}))
        envp = dict(os.environ, PATH=f"{self.bindir}:{os.environ['PATH']}", FAKE_GH_STATE=str(self.state),
                    GH_TOKEN="t", MINI_REPO="owner/private", MINI_WORKFLOW_SHA=WF_SHA,
                    GITHUB_STEP_SUMMARY=str(self.d / "summary.md"))
        envp.update(kw.get("env", {}))
        old = os.environ.copy(); os.environ.clear(); os.environ.update(envp)
        clock = [0.0]
        real_time = mb.time
        mb.time = type("T", (), {"time": staticmethod(lambda: clock[0]),
                                 "sleep": staticmethod(lambda s: clock.__setitem__(0, clock[0] + s))})
        try:
            real_dispatch = mb.dispatch

            def dispatch_and_fill(repo, inputs, ref="main"):
                real_dispatch(repo, inputs, ref)
                arts, zips = self.build(inputs["nonce"])
                st = json.loads(self.state.read_text()); st["artifacts"], st["zips"] = arts, zips
                self.state.write_text(json.dumps(st))

            mb.dispatch = dispatch_and_fill
            out = self.d / "out"
            argv = ["run", "--sha", SRC_SHA, "--ref", REF, "--out", str(out), "--work", str(self.d / "work")]
            for t in self.targets:
                argv += ["--target", t]
            argv += kw.get("extra", [])
            return mb.main(argv), out
        finally:
            mb.time = real_time
            mb.dispatch = real_dispatch
            os.environ.clear(); os.environ.update(old)


class MachO(unittest.TestCase):
    def test_reads_arch_minos_dylibs(self):
        p = Path(tempfile.mkdtemp()) / "x.node"
        self.addCleanup(shutil.rmtree, p.parent, True)
        p.write_bytes(macho("x86_64", dylibs=("/usr/lib/libSystem.B.dylib", "/usr/lib/libiconv.2.dylib"), minos=(11, 3, 0)))
        i = mb.macho_info(p)
        self.assertEqual((i["cpu"], i["minos"]), ("x86_64", "11.3.0"))
        self.assertEqual(i["dylibs"], ["/usr/lib/libSystem.B.dylib", "/usr/lib/libiconv.2.dylib"])

    def test_rejects_wrong_arch_foreign_dylib_fat_and_high_minos(self):
        d = Path(tempfile.mkdtemp()); self.addCleanup(shutil.rmtree, d, True)
        (d / "a").write_bytes(macho("arm64"))
        with self.assertRaises(mb.Integrity): mb.check_macho(d / "a", "x86_64")
        (d / "b").write_bytes(macho("arm64", dylibs=("/opt/homebrew/lib/libz.dylib",)))
        with self.assertRaises(mb.Integrity): mb.check_macho(d / "b", "arm64")
        (d / "c").write_bytes(b"\xca\xfe\xba\xbe" + b"\0" * 2_000_000)
        with self.assertRaises(mb.Integrity): mb.check_macho(d / "c", "arm64")
        (d / "e").write_bytes(macho("arm64", dylibs=("/usr/lib/../../opt/x.dylib",)))
        with self.assertRaises(mb.Integrity): mb.check_macho(d / "e", "arm64")
        (d / "d").write_bytes(macho("arm64", minos=(26, 0, 0)))
        with self.assertRaises(mb.Integrity): mb.check_macho(d / "d", "arm64", max_minos="15.0")
        mb.check_macho(d / "d", "arm64", max_minos="26.0")

    @unittest.skipUnless(sys.platform == "darwin" and shutil.which("clang"), "needs macOS clang")
    def test_real_clang_output(self):
        d = Path(tempfile.mkdtemp()); self.addCleanup(shutil.rmtree, d, True)
        (d / "m.c").write_text("int f(void){return 1;}\n")
        for arch in ("arm64", "x86_64"):
            subprocess.run(["clang", "-arch", arch, "-shared", "-o", str(d / arch), str(d / "m.c")], check=True)
            i = mb.macho_info(d / arch)
            self.assertEqual(i["cpu"], arch)
            self.assertTrue(all(x.startswith(mb.DYLIB_PREFIXES) for x in i["dylibs"]), i)


class Flow(unittest.TestCase):
    def test_happy_path_collects_verified_files(self):
        e = Env(self)
        rc, out = e.run()
        self.assertEqual(rc, mb.EXIT_OK)
        self.assertTrue((out / "aarch64-apple-darwin" / "wicked-core-ts.darwin-arm64.node").is_file())
        hook = out / "x86_64-apple-darwin" / "wicked-core-x86_64-apple-darwin"
        self.assertTrue(os.stat(hook).st_mode & stat.S_IXUSR)
        prov = json.loads((out / "mini-provenance.json").read_text())
        self.assertEqual(prov["workflow_sha"], WF_SHA)
        sums = (out / "SHA256SUMS").read_text().splitlines()
        self.assertEqual(len(sums), 4)
        for line in sums:
            h, name = line.split("  ")
            self.assertTrue(name.startswith("artifacts/"))
            self.assertEqual(h, hashlib.sha256(next(out.rglob(name.split("/")[1])).read_bytes()).hexdigest())
        self.assertIn("verified", (e.d / "summary.md").read_text())

    def test_unavailable_falls_back(self):
        for over in ({"conclusion": "failure"}, {"status": "queued", "conclusion": None}):
            e = Env(self, run_over=over)
            rc, _ = e.run(extra=["--start-timeout", "0", "--total-timeout", "0"])
            self.assertEqual(rc, mb.EXIT_UNAVAILABLE, over)

    def test_dispatch_failure_falls_back(self):
        e = Env(self)
        empty = self.d_empty = Path(tempfile.mkdtemp()); self.addCleanup(shutil.rmtree, empty, True)
        rc, _ = e.run(env={"PATH": str(empty)})  # no gh on PATH
        self.assertEqual(rc, mb.EXIT_UNAVAILABLE)
        self.assertIn("fell back", (e.d / "summary.md").read_text())

    def test_token_rejected_is_misconfiguration_not_fallback(self):
        for code in ("401", "403"):
            e = Env(self, tamper={"fail_dispatch": code})
            rc, _ = e.run()
            self.assertEqual(rc, mb.EXIT_CONFIG, code)
            self.assertIn("Rotate", (e.d / "summary.md").read_text())

    def test_stale_run_with_other_nonce_is_never_picked_up(self):
        e = Env(self, tamper={"title_nonce": "0123456789abcdef"})
        rc, out = e.run()
        self.assertEqual(rc, mb.EXIT_UNAVAILABLE)  # never found: fallback, and never verified
        self.assertFalse((out / "mini-provenance.json").exists())

    def test_integrity_failures_never_fall_back(self):
        cases = {
            "wrong workflow sha": dict(run_over={"head_sha": "c" * 40}),
            "wrong workflow path": dict(run_over={"path": ".github/workflows/evil.yml"}),
            "wrong branch": dict(run_over={"head_branch": "evil"}),
            "digest mismatch": dict(tamper={"digest": "mini-x86_64-apple-darwin"}),
            "extra/missing artifact": dict(tamper={"drop": ["mini-manifest"]}),
            "bytes differ from manifest": dict(tamper={"swap": 1}),
            "wrong source sha": dict(tamper={"manifest": {"source_sha": "d" * 40}}),
            "manifest nonce differs": dict(tamper={"manifest": {"nonce": "e" * 16}}),
            "manifest ref differs": dict(tamper={"manifest": {"source_ref": "refs/heads/other"}}),
            "digest field missing": dict(tamper={"nodigest": "mini-manifest"}),
            "artifact expired": dict(tamper={"expired": "mini-aarch64-apple-darwin"}),
            "extra file in artifact": dict(tamper={"files": {"aarch64-apple-darwin": {"extra.bin": b"x"}}}),
            "re-run attempt": dict(run_over={"run_attempt": 2}),
            "dotdot dylib": dict(tamper={"files": {"aarch64-apple-darwin": {"wicked-core-ts.darwin-arm64.node": macho("arm64", dylibs=("/usr/lib/../../opt/x.dylib",))}}}),
            "truncated mach-o": dict(tamper={"files": {"aarch64-apple-darwin": {"wicked-core-ts.darwin-arm64.node": macho("arm64")[:60]}}}),
            "wrong arch": dict(tamper={"files": {"x86_64-apple-darwin": {"wicked-core-x86_64-apple-darwin": macho("arm64")}}}),
            "foreign dylib": dict(tamper={"files": {"aarch64-apple-darwin": {"wicked-core-ts.darwin-arm64.node": macho("arm64", dylibs=("/tmp/x/libz.dylib",))}}}),
        }
        for name, kw in cases.items():
            rc, out = Env(self, **kw).run()
            self.assertEqual(rc, mb.EXIT_INTEGRITY, name)
            self.assertFalse((out / "mini-provenance.json").exists(), name)

    def test_misconfigured(self):
        e = Env(self)
        rc, _ = e.run(env={"MINI_WORKFLOW_SHA": ""})
        self.assertEqual(rc, mb.EXIT_CONFIG)
        rc, _ = Env(self).run(env={"MINI_REPO": ""})  # no default repo name in the public script
        self.assertEqual(rc, mb.EXIT_CONFIG)

    def test_zip_slip_member_is_rejected(self):
        d = Path(tempfile.mkdtemp()); self.addCleanup(shutil.rmtree, d, True)
        z = d / "z.zip"; z.write_bytes(zip_bytes({"../evil": b"x"}))
        with self.assertRaises(mb.Integrity): mb.safe_extract(z, d / "o")


if __name__ == "__main__":
    unittest.main()
