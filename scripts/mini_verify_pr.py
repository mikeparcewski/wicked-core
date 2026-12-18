#!/usr/bin/env python3
"""Checks and result posting for the main-resident `mini-verify-pr` workflow. Byte-identical in wicked-crew and wicked-core.

  mini_verify_pr.py check --pr N --sha S    exit 0 only for an open, same-repo PR into main whose head is exactly S
  mini_verify_pr.py post  --pr N --sha S --state pass|fail --run-url U   re-check, then create the check run on S

Runs on a hosted job with the workflow's GITHUB_TOKEN (read PRs, write checks); never holds the mini dispatch token and never
runs PR code. `gh` is the transport so tests can shim it. The check run is created by github-actions (integration 15368).
"""
import argparse
import json
import os
import re
import subprocess
import sys

CHECK_NAME = "mini-verified (macOS, mini)"

def gh(*args):
    p = subprocess.run(["gh", *args], capture_output=True, env=os.environ)
    if p.returncode != 0:
        raise RuntimeError(f"gh {' '.join(args[:2])} failed: {p.stderr.decode('utf-8', 'replace')[:200]}")
    return p.stdout.decode()

def refusal(repo, pr, sha):
    """Return a reason the PR may not run on the mini, or None."""
    if not re.fullmatch(r"[0-9]+", pr) or not re.fullmatch(r"[0-9a-f]{40}", sha):
        return "pr number or head sha is malformed"
    d = json.loads(gh("api", f"repos/{repo}/pulls/{pr}"))
    if d.get("state") != "open":
        return "the PR is not open"
    if ((d.get("head") or {}).get("repo") or {}).get("full_name") != repo or (d.get("base") or {}).get("repo", {}).get("full_name") != repo:
        return "the PR head is not in this repository (a fork never reaches the mini)"
    if d["base"].get("ref") != "main":
        return "the PR does not target main"
    if d["head"].get("sha") != sha:
        return f"the PR head moved: it is {d['head'].get('sha')!r}, the dispatch named {sha!r}"
    # The mini tests the head commit, not the merge result the hosted job tests: a head behind main is refused.
    behind = json.loads(gh("api", f"repos/{repo}/compare/main...{sha}")).get("behind_by")
    if behind != 0:
        return f"the head is behind main by {behind!r} commit(s): update the branch so the mini tests what would merge"
    return None

def main(argv=None):
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    for n in ("check", "post"):
        s = sub.add_parser(n)
        s.add_argument("--pr", required=True)
        s.add_argument("--sha", required=True)
    sub.choices["post"].add_argument("--state", choices=["pass", "fail"], required=True)
    sub.choices["post"].add_argument("--run-url", required=True)
    a = ap.parse_args(argv)
    repo = os.environ.get("GITHUB_REPOSITORY", "")
    why = refusal(repo, a.pr, a.sha)
    if why:
        print(f"mini-verify-pr: refused: {why}", file=sys.stderr)
        return 2
    if a.cmd == "check":
        return 0
    ok = a.state == "pass"
    summary = (f"The macOS test steps for this exact head ran on the project's Mac mini (pinned private workflow, nonce, artifact digest verified): "
               f"{'all passed' if ok else 'a step FAILED'}. Dispatched by the repository owner identity (shared-owner identity: not a second person). "
               f"The check covers the head commit only (the head is not behind main). Anyone with write access can post a check with this name from a branch workflow: it is advisory evidence, not an independent gate. "
               f"Details: {a.run_url}")
    gh("api", "-X", "POST", f"repos/{repo}/check-runs", "-f", f"name={CHECK_NAME}", "-f", f"head_sha={a.sha}", "-f", "status=completed",
       "-f", f"conclusion={'success' if ok else 'failure'}", "-f", f"details_url={a.run_url}",
       "-f", f"output[title]={CHECK_NAME}: {'passed' if ok else 'failed'}", "-f", f"output[summary]={summary}")
    print(f"mini-verify-pr: posted {CHECK_NAME!r} ({'success' if ok else 'failure'}) on {a.sha[:12]}")
    return 0

if __name__ == "__main__":
    sys.exit(main())
