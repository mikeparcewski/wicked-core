"""Tests for mini_verify_pr.py against a fake `gh` that serves REAL route output: scripts/fixtures/pull_open.json is
`GET /repos/<repo>/pulls/N` for an open same-repo PR into main, and compare_main.json is `GET /repos/<repo>/compare/main...<sha>`
(its commits/files lists dropped for size, and the owner login replaced by `owner`; every other key is as the route wrote it). The tests change single fields of those.
Byte-identical in wicked-crew and wicked-core."""
import copy
import json
import os
import stat
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import mini_verify_pr as mv  # noqa: E402

PULL = json.loads((HERE / "fixtures" / "pull_open.json").read_text())
COMPARE = json.loads((HERE / "fixtures" / "compare_main.json").read_text())
REPO, SHA, PR = PULL["base"]["repo"]["full_name"], PULL["head"]["sha"], str(PULL["number"])
FAKE = r'''#!/usr/bin/env python3
import json, os, sys
st = json.load(open(os.environ["FAKE_STATE"])); a = sys.argv[1:]
route = [x for x in a if x.startswith("repos/")][0]
if "-X" in a:
    open(os.environ["FAKE_STATE"] + ".posts", "a").write(json.dumps(a) + "\n"); sys.exit(0)
print(json.dumps(st["compare"] if "/compare/" in route else st["pull"]))
'''

def variant(**path_values):
    """A copy of the real pull with dotted-path fields replaced, e.g. variant(**{"head.sha": "b" * 40})."""
    d = copy.deepcopy(PULL)
    for dotted, v in path_values.items():
        *parents, leaf = dotted.split("__")
        o = d
        for k in parents:
            o = o[k]
        o[leaf] = v
    return d

class T(unittest.TestCase):
    def run_cli(self, pull, args, compare=None):
        with tempfile.TemporaryDirectory() as t:
            t = Path(t)
            (t / "gh").write_text(FAKE); (t / "gh").chmod(stat.S_IRWXU)
            (t / "st.json").write_text(json.dumps({"pull": pull, "compare": compare or COMPARE}))
            old = dict(os.environ)
            os.environ.update(PATH=f"{t}:{os.environ['PATH']}", FAKE_STATE=str(t / "st.json"), GITHUB_REPOSITORY=REPO)
            try:
                rc = mv.main(args)
            finally:
                os.environ.clear(); os.environ.update(old)
            posts = (t / "st.json.posts").read_text().splitlines() if (t / "st.json.posts").exists() else []
            return rc, posts

    def test_fixtures_are_the_shape_the_checks_need(self):
        self.assertEqual((PULL["state"], PULL["base"]["ref"], PULL["head"]["repo"]["full_name"]), ("open", "main", REPO))
        self.assertEqual(COMPARE["behind_by"], 0)

    def test_check_ok(self):
        self.assertEqual(self.run_cli(PULL, ["check", "--pr", PR, "--sha", SHA])[0], 0)

    def test_refusals(self):
        behind = dict(COMPARE, behind_by=3)
        cases = {"closed": (variant(state="closed"), None), "moved": (variant(head__sha="b" * 40), None),
                 "fork": (variant(head__repo__full_name="x/r"), None), "other base": (variant(base__ref="dev"), None),
                 "behind main": (PULL, behind)}
        for name, (pull, compare) in cases.items():
            with self.subTest(name):
                rc, posts = self.run_cli(pull, ["post", "--pr", PR, "--sha", SHA, "--state", "pass", "--run-url", "u"], compare)
                self.assertEqual((rc, posts), (2, []))

    def test_malformed(self):
        self.assertEqual(self.run_cli(PULL, ["check", "--pr", "1;x", "--sha", SHA])[0], 2)
        self.assertEqual(self.run_cli(PULL, ["check", "--pr", PR, "--sha", "abc"])[0], 2)

    def test_post_pass_and_fail(self):
        for state, concl in (("pass", "success"), ("fail", "failure")):
            rc, posts = self.run_cli(PULL, ["post", "--pr", PR, "--sha", SHA, "--state", state, "--run-url", "https://x/y"])
            self.assertEqual((rc, len(posts)), (0, 1))
            args = json.loads(posts[0])
            self.assertIn(f"conclusion={concl}", args)
            self.assertIn(f"head_sha={SHA}", args)
            self.assertIn(f"name={mv.CHECK_NAME}", args)
            self.assertTrue(any("advisory" in x for x in args))

if __name__ == "__main__":
    unittest.main()
