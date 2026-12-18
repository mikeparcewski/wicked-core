"""Tests for mini_verify_pr.py against a fake `gh` serving the real GET /pulls/N shape and recording POST /check-runs.
Byte-identical in wicked-crew and wicked-core."""
import json
import os
import stat
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import mini_verify_pr as mv  # noqa: E402

REPO, SHA, PR = "o/r", "a" * 40, "12"
FAKE = r'''#!/usr/bin/env python3
import json, os, sys
st = json.load(open(os.environ["FAKE_STATE"])); a = sys.argv[1:]
route = [x for x in a if x.startswith("repos/")][0]
if "-X" in a:
    open(os.environ["FAKE_STATE"] + ".posts", "a").write(json.dumps(a) + "\n"); sys.exit(0)
print(json.dumps(st["pull"]))
'''

def pull(**kw):
    d = {"state": "open", "head": {"sha": SHA, "repo": {"full_name": REPO}}, "base": {"ref": "main", "repo": {"full_name": REPO}}}
    for k, v in kw.items():
        d.setdefault(k, {})
        d[k] = {**d[k], **v} if isinstance(v, dict) else v
    return d

class T(unittest.TestCase):
    def run_cli(self, pr, args):
        with tempfile.TemporaryDirectory() as t:
            t = Path(t)
            (t / "gh").write_text(FAKE); (t / "gh").chmod(stat.S_IRWXU)
            (t / "st.json").write_text(json.dumps({"pull": pr}))
            old = dict(os.environ)
            os.environ.update(PATH=f"{t}:{os.environ['PATH']}", FAKE_STATE=str(t / "st.json"), GITHUB_REPOSITORY=REPO)
            try:
                rc = mv.main(args)
            finally:
                os.environ.clear(); os.environ.update(old)
            posts = (t / "st.json.posts").read_text().splitlines() if (t / "st.json.posts").exists() else []
            return rc, posts

    def test_check_ok(self):
        self.assertEqual(self.run_cli(pull(), ["check", "--pr", PR, "--sha", SHA])[0], 0)

    def test_refusals(self):
        cases = {"closed": pull(state="closed"), "moved": pull(head={"sha": "b" * 40}),
                 "fork": pull(head={"repo": {"full_name": "x/r"}}), "other base": pull(base={"ref": "dev"})}
        for name, pr in cases.items():
            with self.subTest(name):
                rc, posts = self.run_cli(pr, ["post", "--pr", PR, "--sha", SHA, "--state", "pass", "--run-url", "u"])
                self.assertEqual((rc, posts), (2, []))

    def test_malformed(self):
        self.assertEqual(self.run_cli(pull(), ["check", "--pr", "1;x", "--sha", SHA])[0], 2)
        self.assertEqual(self.run_cli(pull(), ["check", "--pr", PR, "--sha", "abc"])[0], 2)

    def test_post_pass_and_fail(self):
        for state, concl in (("pass", "success"), ("fail", "failure")):
            rc, posts = self.run_cli(pull(), ["post", "--pr", PR, "--sha", SHA, "--state", state, "--run-url", "https://x/y"])
            self.assertEqual((rc, len(posts)), (0, 1))
            args = json.loads(posts[0])
            self.assertIn(f"conclusion={concl}", args)
            self.assertIn(f"head_sha={SHA}", args)
            self.assertIn(f"name={mv.CHECK_NAME}", args)

if __name__ == "__main__":
    unittest.main()
