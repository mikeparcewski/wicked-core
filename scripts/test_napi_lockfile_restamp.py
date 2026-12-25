"""When napi-release.yml's lockfile job re-stamps main's lock (core#2026).

Runs the workflow's own "Released version vs main's manifest" script (read from the YAML, not copied)
under bash with stub `npm`, `node` and `timeout`, for the tag's run and for a push to main.
"""

import json
import os
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORKFLOW = ROOT / ".github" / "workflows" / "napi-release.yml"
STEP = "Released version vs main's manifest"
PLATFORM = "wicked-core-ts-linux-x64-gnu"


def step_script():
    """Return the `run: |` body of the named step, dedented."""
    lines = WORKFLOW.read_text(encoding="utf-8").splitlines()
    start = next(i for i, line in enumerate(lines) if line.strip() == f"- name: {STEP}")
    run = next(i for i in range(start + 1, len(lines)) if lines[i].strip() == "run: |")
    indent = len(lines[run + 1]) - len(lines[run + 1].lstrip(" "))
    body = []
    for line in lines[run + 1:]:
        if line.strip() and len(line) - len(line.lstrip(" ")) < indent:
            break
        body.append(line[indent:])
    return "\n".join(body)


def restamp(ref, manifest, served, pinned):
    """Run the step on `ref` with main at `manifest`, npm serving `served` ({package: version}) and the
    lock's platform entry pinned or not; return its outputs."""
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        crate = tmp / "crates" / "wicked-core-ts"
        crate.mkdir(parents=True)
        (tmp / "scripts").mkdir()
        name = "core-ts-platform-lock.py"
        (tmp / "scripts" / name).write_text((ROOT / "scripts" / name).read_text(encoding="utf-8"), encoding="utf-8")
        entry = {"version": manifest}
        if pinned:
            entry["resolved"] = f"https://registry.npmjs.org/{PLATFORM}/-/{PLATFORM}-{manifest}.tgz"
            entry["integrity"] = "sha512-x"
        lock = {"packages": {"": {"optionalDependencies": {PLATFORM: manifest}}, f"node_modules/{PLATFORM}": entry}}
        (crate / "package-lock.json").write_text(json.dumps(lock), encoding="utf-8")
        bin_dir = tmp / "bin"
        bin_dir.mkdir()
        views = "".join(f"  {pkg}@{ver}) echo {ver} ;;\n" for pkg, ver in served.items())
        stubs = {
            "npm": f'for a in "$@"; do case "$a" in\n{views}  esac; done\n',
            "node": f'case "$2" in *optionalDependencies*) echo {PLATFORM} ;; *) echo {manifest} ;; esac\n',
            "timeout": 'shift\nexec "$@"\n',
        }
        for stub, body in stubs.items():
            path = bin_dir / stub
            path.write_text(f"#!/bin/sh\n{body}", encoding="utf-8")
            path.chmod(path.stat().st_mode | stat.S_IEXEC)
        out = tmp / "out"
        out.write_text("", encoding="utf-8")
        env = dict(
            os.environ,
            PATH=f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
            GITHUB_REF=ref,
            GITHUB_REF_NAME=ref.split("/", 2)[2],
            GITHUB_OUTPUT=str(out),
        )
        subprocess.run(["bash", "-c", step_script()], cwd=crate, env=env, check=True, capture_output=True, text=True)
        return dict(line.split("=", 1) for line in out.read_text(encoding="utf-8").splitlines())


BOTH = {"wicked-core-ts": "0.19.2", PLATFORM: "0.19.2"}
MAIN = "refs/heads/main"
TAG = "refs/tags/core-ts-v0.19.2"


class LockfileRestampTest(unittest.TestCase):
    def test_a_version_that_reaches_main_after_its_release_is_restamped(self):
        self.assertEqual(restamp(MAIN, "0.19.2", BOTH, False), {"version": "0.19.2", "restamp": "true"})

    def test_a_version_npm_does_not_serve_whole_is_left_to_the_tags_run(self):
        for served in ({}, {"wicked-core-ts": "0.19.2"}):
            with self.subTest(served=served):
                self.assertEqual(restamp(MAIN, "0.19.2", served, False), {"restamp": "false"})

    def test_a_pinned_lock_is_left_alone(self):
        self.assertEqual(restamp(MAIN, "0.19.2", BOTH, True), {"restamp": "false"})

    def test_the_tags_run_still_skips_while_main_is_a_version_behind(self):
        self.assertEqual(restamp(TAG, "0.19.1", BOTH, False)["restamp"], "false")
        self.assertEqual(restamp(TAG, "0.19.2", BOTH, False), {"version": "0.19.2", "restamp": "true"})


if __name__ == "__main__":
    unittest.main()
