"""The npm dist-tag napi-release.yml picks for a core-ts tag.

Runs the workflow's own "Choose the npm dist-tag" script (read from the YAML, not copied) under
bash with a stub `npm` that reports the registry's current `latest`. A prerelease tag must publish
under `next` and never move `latest`; stable tags keep their existing rules.
"""

import os
import re
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

WORKFLOW = Path(__file__).resolve().parent.parent / ".github" / "workflows" / "napi-release.yml"
STEP = "Choose the npm dist-tag"


def step_script():
    """Return the `run: |` body of the named step, dedented."""
    lines = WORKFLOW.read_text(encoding="utf-8").splitlines()
    start = next(i for i, line in enumerate(lines) if line.strip() == f"- name: {STEP}")
    run = next(i for i in range(start + 1, len(lines)) if lines[i].strip() == "run: |")
    indent = None
    body = []
    for line in lines[run + 1:]:
        if line.strip() == "":
            body.append("")
            continue
        width = len(line) - len(line.lstrip(" "))
        if indent is None:
            indent = width
        if width < indent:
            break
        body.append(line[indent:])
    script = "\n".join(body).strip() + "\n"
    if "NPM_DIST_TAG" not in script:
        raise AssertionError(f"step {STEP!r} no longer writes NPM_DIST_TAG")
    return script


def choose(tag, latest):
    """Run the step for `tag` with npm's latest at `latest` (None = unpublished); return the dist-tag."""
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        npm = tmp / "bin" / "npm"
        npm.parent.mkdir()
        if latest is None:
            npm.write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
        else:
            npm.write_text(f"#!/bin/sh\necho '{latest}'\n", encoding="utf-8")
        npm.chmod(npm.stat().st_mode | stat.S_IEXEC)
        env_file = tmp / "github_env"
        env_file.write_text("", encoding="utf-8")
        env = dict(os.environ)
        env.update(
            PATH=f"{npm.parent}{os.pathsep}{env['PATH']}",
            GITHUB_REF_NAME=tag,
            GITHUB_ENV=str(env_file),
        )
        subprocess.run(["bash", "-c", step_script()], env=env, check=True, capture_output=True, text=True)
        found = re.findall(r"^NPM_DIST_TAG=(.*)$", env_file.read_text(encoding="utf-8"), re.M)
        if len(found) != 1:
            raise AssertionError(f"expected one NPM_DIST_TAG line, got {found!r}")
        return found[0]


class DistTagTest(unittest.TestCase):
    def test_a_release_candidate_publishes_under_next(self):
        for tag in ("core-ts-v0.19.0-rc.1", "core-ts-v0.18.12-rc.1", "core-ts-v0.18.11-rc.2"):
            with self.subTest(tag=tag):
                self.assertEqual(choose(tag, "0.18.11"), "next")

    def test_a_release_candidate_publishes_under_next_before_any_latest(self):
        self.assertEqual(choose("core-ts-v0.1.0-rc.1", None), "next")

    def test_a_newer_stable_release_takes_latest(self):
        self.assertEqual(choose("core-ts-v0.19.0", "0.18.11"), "latest")
        self.assertEqual(choose("core-ts-v0.18.12", "0.18.11"), "latest")

    def test_the_first_stable_release_takes_latest(self):
        self.assertEqual(choose("core-ts-v0.1.0", None), "latest")

    def test_a_maintenance_release_keeps_its_line_tag(self):
        self.assertEqual(choose("core-ts-v0.17.9", "0.18.11"), "release-0.17")


if __name__ == "__main__":
    unittest.main()
