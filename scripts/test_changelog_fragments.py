"""Per-PR changelog fragments (scripts/changelog-fragments.mjs): a PR adds changelog.d/<slug>.md and never
edits CHANGELOG.md. Runs the real script (node) in a throwaway git repo, as CI does. Stdlib only."""

import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "changelog-fragments.mjs"
BASE_LOG = "# Changelog\n\n## [Unreleased]\n\n- old line\n- **core-ts 1.0.0** — 2026-01-01 — a release bullet\n\n## [core-ts 0.9.0] — 2025-12-01\n"


@unittest.skipUnless(shutil.which("node") or os.environ.get("CI"), "node is required")
class ChangelogFragments(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.d = Path(self.tmp.name)
        self.addCleanup(self.tmp.cleanup)
        self.git("init", "-q", "-b", "main")
        self.write("CHANGELOG.md", BASE_LOG)
        self.write("src/a.rs", "a")
        self.commit("base")

    def git(self, *a):
        return subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.com", *a],
                              cwd=self.d, capture_output=True, text=True, check=True).stdout

    def write(self, p, t):
        f = self.d / p
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_text(t, encoding="utf-8", newline="")

    def commit(self, m):
        self.git("add", "-A")
        self.git("commit", "-q", "-m", m)

    def run_cl(self, *args, env=None, script=SCRIPT):
        e = {"PATH": os.environ["PATH"], **(env or {})}
        r = subprocess.run(["node", str(script), *args], cwd=self.d, capture_output=True, text=True, env=e)
        return r.returncode, r.stdout + r.stderr

    def test_validate_names_every_problem(self):
        self.write("changelog.d/Bad Name.md", "category: nope\n")
        self.write("changelog.d/empty.md", "category: fixed\n")
        code, out = self.run_cl("validate")
        self.assertEqual(code, 1)
        for want in ("Bad Name.md: file name must match", 'unknown category "nope"', "empty.md: no text after the category line"):
            self.assertIn(want, out)

    def test_check_pr_fails_without_fragment_passes_with_one(self):
        self.write("src/a.rs", "b")
        self.commit("code")
        self.assertEqual(self.run_cl("check-pr", env={"BASE": "HEAD^1"})[0], 1)
        self.write("changelog.d/pr-1-thing.md", "category: fixed\nThe thing works.\n")
        self.commit("frag")
        code, out = self.run_cl("check-pr", env={"BASE": "HEAD~2"})
        self.assertEqual(code, 0)
        self.assertIn("adds pr-1-thing.md", out)

    def test_check_pr_exemptions(self):
        self.write("docs/x.md", "d")
        self.commit("docs")
        self.assertIn("exempt (docs-only)", self.run_cl("check-pr", env={"BASE": "HEAD^1"})[1])
        self.write("src/a.rs", "c")
        self.commit("code")
        for env in ({"PR_AUTHOR": "dependabot[bot]"}, {"PR_HEAD_REF": "release/1.2.3"}, {"PR_LABELS": "x, changelog-exempt"}):
            self.assertEqual(self.run_cl("check-pr", env={"BASE": "HEAD^1", **env})[0], 0, env)
        self.assertEqual(self.run_cl("check-pr", env={"BASE": "HEAD^1", "PR_HEAD_REF": "release/1.2.3", "PR_FORK": "true"})[0], 1)
        self.assertEqual(self.run_cl("check-pr", env={"BASE": "HEAD^1", "PR_HEAD_REF": "release/1-fix"})[0], 1)
        self.write("changelog.d/pr-2-refactor.md", "category: none\nInternal rename.\n")
        self.commit("none")
        self.assertEqual(self.run_cl("check-pr", env={"BASE": "HEAD~2"})[0], 0)

    def test_flush_goes_above_the_release_bullets_and_deletes_fragments(self):
        self.write("changelog.d/b.md", "category: fixed\n**B (core#2).** Fixed B.\nSecond line.\n")
        self.write("changelog.d/a.md", "category: added\n- **A (core#1).** Added A.\n")
        self.write("changelog.d/n.md", "category: none\nnothing\n")
        self.write("changelog.d/README.md", "how to\n")
        self.assertEqual(self.run_cl("flush")[0], 0)
        self.assertEqual((self.d / "CHANGELOG.md").read_text(encoding="utf-8"),
                         "# Changelog\n\n## [Unreleased]\n\n- **A (core#1).** Added A.\n- **B (core#2).** Fixed B.\n  Second line.\n"
                         "- old line\n- **core-ts 1.0.0** — 2026-01-01 — a release bullet\n\n## [core-ts 0.9.0] — 2025-12-01\n")
        self.assertFalse((self.d / "changelog.d/a.md").exists())
        self.assertTrue((self.d / "changelog.d/README.md").exists())

    def test_a_release_vehicle_must_leave_no_fragment_and_cannot_hide_one(self):
        self.write("changelog.d/pending.md", "category: fixed\nPending.\n")
        self.commit("pending on main")
        self.write("src/a.rs", "v")
        self.commit("bump")
        env = {"BASE": "HEAD^1", "PR_HEAD_REF": "release/1.1.0"}
        out = self.run_cl("check-pr", env=env)[1]
        self.assertIn("unassembled fragment", out)
        self.assertIn("changelog-fragments.mjs flush", out)  # core has no npm script to run
        self.write("changelog.d/own.md", "category: none\nhousekeeping\n")
        self.assertEqual(self.run_cl("check-pr", env=env)[0], 1)
        (self.d / "changelog.d/own.md").unlink()
        self.assertEqual(self.run_cl("flush")[0], 0)
        self.commit("release")
        code, out = self.run_cl("check-pr", env={"BASE": "HEAD^1"})
        self.assertEqual(code, 0)
        self.assertIn("release vehicle", out)

    def test_runs_from_a_symlinked_hash_path(self):
        with tempfile.TemporaryDirectory() as real, tempfile.TemporaryDirectory() as lnk:
            odd = Path(real) / "core#1"
            odd.mkdir()
            shutil.copy(SCRIPT, odd / "c.mjs")
            link = Path(lnk) / "ln"
            link.symlink_to(odd)
            self.write("changelog.d/bad.md", "category: nope\nx\n")
            self.assertEqual(self.run_cl("validate", script=link / "c.mjs")[0], 1)

    def test_release_branch_needs_a_full_version(self):
        self.write("src/a.rs", "h")
        self.commit("code")
        for ref in ("release/1.2.3x", "release/1.2.3-fix", "version/2fa"):
            self.assertEqual(self.run_cl("check-pr", env={"BASE": "HEAD^1", "PR_HEAD_REF": ref})[0], 1, ref)
        self.assertEqual(self.run_cl("check-pr", env={"BASE": "HEAD^1", "PR_HEAD_REF": "release/1.2.3-rc.2"})[0], 0)


if __name__ == "__main__":
    unittest.main()
