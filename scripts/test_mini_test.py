"""Tests for mini_test.py against a fake `gh` serving the real REST shapes (workflow runs list, run,
artifacts list with `digest`, artifact zip, dispatches). The fake builds the result zip and its
digest at serve time because the nonce is chosen by the script. Byte-identical in crew and core."""

import json
import os
import stat
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import mini_test as mt  # noqa: E402

WF, WF_SHA, SRC, REF, REPO = "crew-macos-test.yml", "a" * 40, "b" * 40, "refs/heads/main", "o/private"
STEPS = ["install", "build", "test"]

FAKE_GH = r'''#!/usr/bin/env python3
import hashlib, io, json, os, sys, zipfile
p = os.environ["FAKE_GH_STATE"]; st = json.load(open(p)); a = sys.argv[1:]
route = [x for x in a[1:] if x.startswith("repos/")][0]
if "-X" in a and route.endswith("/dispatches"):
    if st.get("fail_dispatch"):
        sys.stderr.write("gh: HTTP %s: Resource not accessible\n" % st["fail_dispatch"]); sys.exit(1)
    st["nonce"] = [x for x in a if x.startswith("inputs[nonce]")][0].split("=", 1)[1]
    json.dump(st, open(p, "w")); sys.exit(0)
if "-X" in a:
    sys.exit(0)
def zipped():
    res = dict(st["result"]); res.setdefault("nonce", st["nonce"])
    files = st.get("members") or {"result.json": json.dumps(res)}
    b = io.BytesIO(); z = zipfile.ZipFile(b, "w", zipfile.ZIP_DEFLATED)
    # Fixed timestamp: the digest (artifacts list) and the body (zip route) are built by separate gh calls and must match.
    for n, d in files.items(): z.writestr(zipfile.ZipInfo(n, date_time=(2020, 1, 1, 0, 0, 0)), d, zipfile.ZIP_DEFLATED)
    z.close(); return b.getvalue()
def run():
    r = dict(st["run"]); r["display_title"] = "crew-macos-test " + (st.get("title_nonce") or st["nonce"]); return r
if "/workflows/" in route:
    print(json.dumps({"workflow_runs": [run()]}))
elif "/artifacts?" in route:
    d = "sha256:" + hashlib.sha256(zipped()).hexdigest()
    art = {"id": 7, "name": "mini-test-result", "expired": st.get("expired", False),
           "size_in_bytes": st.get("size", 500)}
    if st.get("digest") == "bad": d = "sha256:" + "0" * 64
    if st.get("digest") != "none": art["digest"] = d
    arts = [art] + ([{"id": 8, "name": "extra"}] if st.get("extra") else [])
    print(json.dumps({"artifacts": arts}))
elif route.endswith("/zip"):
    sys.stdout.buffer.write(zipped())
else:
    print(json.dumps(run()))
'''

class T(unittest.TestCase):
    def setUp(self):
        self.d = Path(tempfile.mkdtemp())
        (self.d / "bin").mkdir()
        gh = self.d / "bin" / "gh"
        gh.write_text(FAKE_GH)
        gh.chmod(gh.stat().st_mode | stat.S_IXUSR)
        self.old = dict(os.environ)
        os.environ.update({"PATH": f"{self.d / 'bin'}:{os.environ['PATH']}", "FAKE_GH_STATE": str(self.d / "st.json"),
                           "GH_TOKEN": "t", "MINI_REPO": REPO, "MINI_WORKFLOW_SHA": WF_SHA,
                           "GITHUB_STEP_SUMMARY": str(self.d / "sum.md")})
    def tearDown(self):
        os.environ.clear()
        os.environ.update(self.old)
    def go(self, run=None, result=None, **st):
        res = {"workflow": "crew-macos-test", "source_sha": SRC, "source_ref": REF,
               "steps": [{"name": n, "rc": 0, "seconds": 3.0} for n in STEPS]}
        res.update(result or {})
        r = {"id": 5, "html_url": "https://x/run/5", "status": "completed", "conclusion": "success",
             "path": ".github/workflows/" + WF, "event": "workflow_dispatch", "head_branch": "main",
             "head_sha": WF_SHA, "run_attempt": 1, "repository": {"full_name": REPO}}
        r.update(run or {})
        (self.d / "st.json").write_text(json.dumps({"run": r, "result": res, **st}))
        t = [0]
        def now():
            t[0] += 5
            return t[0]
        a = mt.argparse.Namespace(workflow=WF, step=STEPS, sha=SRC, ref=REF,
                                  work=str(self.d / "w"), start_timeout=30, total_timeout=60)
        return mt.cmd_run(a, sleep=lambda s: None, now=now)
    def summary(self):
        return (self.d / "sum.md").read_text()
    def test_all_steps_pass(self):
        self.assertEqual(self.go(), mt.EXIT_OK)
        self.assertIn("| test | 0 |", self.summary())
        self.assertIn("NOT a required check", self.summary())
    def test_the_private_run_url_is_never_published(self):
        import contextlib, io
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(self.go(), mt.EXIT_OK)
        self.assertNotIn("x/run", out.getvalue() + self.summary())
        self.assertIn("private run 5", self.summary())
    def test_a_failing_step_is_a_verified_failure_and_no_log_text_is_published(self):
        steps = [{"name": "install", "rc": 0, "seconds": 1}, {"name": "build", "rc": 0, "seconds": 1},
                 {"name": "test", "rc": 1, "seconds": 9, "tail": "FAIL x [link](http://e)"}]
        self.assertEqual(self.go(result={"steps": steps}), mt.EXIT_TESTS)
        self.assertNotIn("FAIL x", self.summary())
    def test_label_is_not_trusted(self):
        steps = [{"name": n, "rc": 2 if n == "build" else 0, "seconds": 1} for n in STEPS]
        self.assertEqual(self.go(result={"steps": steps, "overall": "pass"}), mt.EXIT_TESTS)
    def test_unavailable_cases(self):
        for kw in ({"fail_dispatch": 404}, {"run": {"conclusion": "failure"}}, {"title_nonce": "0" * 16},  # stale: never found
                   {"run": {"status": "queued", "conclusion": None}}):
            self.assertEqual(self.go(**kw), mt.EXIT_UNAVAILABLE, kw)
    def test_token_rejected_is_config_not_fallback(self):
        self.assertEqual([self.go(fail_dispatch=c) for c in (401, 403)], [mt.EXIT_CONFIG] * 2)
        self.assertIn("Rotate", self.summary())
    def test_misconfiguration(self):
        for k in ("GH_TOKEN", "MINI_REPO"):
            os.environ[k] = ""
            self.assertEqual(self.go(), mt.EXIT_CONFIG)
            os.environ[k] = "x/y" if k == "MINI_REPO" else "t"
        os.environ["MINI_WORKFLOW_SHA"] = "main"
        self.assertEqual(self.go(), mt.EXIT_CONFIG)
    def test_size_cap(self):
        self.assertEqual(self.go(members={"result.json": " " * (2 << 20)}), mt.EXIT_INTEGRITY)
        self.assertIn("expands beyond the cap", self.summary())
    def test_integrity_cases(self):
        bad_runs = [{"head_sha": "c" * 40}, {"path": ".github/workflows/other.yml"}, {"event": "push"},
                    {"head_branch": "evil"}, {"run_attempt": 2}, {"repository": {"full_name": "o/other"}}]
        for r in bad_runs:
            self.assertEqual(self.go(run=r), mt.EXIT_INTEGRITY, r)
        bad_results = [{"nonce": "f" * 16}, {"source_sha": "c" * 40}, {"source_ref": "refs/heads/x"},
                       {"workflow": "core-macos-test"}, {"steps": []}, {"steps": [{"name": "test", "rc": 0, "seconds": 1}]},
                       {"steps": [{"name": n, "rc": "0", "seconds": 1} for n in STEPS]}]
        for r in bad_results:
            self.assertEqual(self.go(result=r), mt.EXIT_INTEGRITY, r)
        for st in ({"digest": "bad"}, {"digest": "none"}, {"extra": True}, {"expired": True}, {"size": 2 << 20},

                   {"members": {"result.json": "{}", "x": "y"}}, {"members": {"../result.json": "{}"}},
                   {"members": {"result.json": "not json"}}):
            self.assertEqual(self.go(**st), mt.EXIT_INTEGRITY, st)
        self.assertNotIn("| test |", self.summary())

if __name__ == "__main__":
    unittest.main()
