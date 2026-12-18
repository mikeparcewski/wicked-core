#!/usr/bin/env python3
"""Run a macOS TEST workflow on the private Mac mini and verify what comes back.

Runs on a hosted ubuntu job, never on the mini or for a PR. Its only credential is `GH_TOKEN` (private runner
repo, Actions read+write); the guest never sees it. Byte-identical in wicked-crew and wicked-core.

  mini_test.py run --workflow F --step NAME ... --sha S --ref R

Exit codes: 0 verified, every step passed; 40 verified, a step FAILED; 10 mini UNAVAILABLE (check skipped);
20 INTEGRITY failure (workflow sha/path, digest, nonce/sha/ref, result shape); 30 misconfigured or token 401/403.
Stdlib only; `gh` is the transport so tests can shim it.
"""

import argparse
import hashlib
import json
import os
import re
import secrets
import subprocess
import sys
import time
import zipfile
from pathlib import Path

EXIT_OK, EXIT_UNAVAILABLE, EXIT_INTEGRITY, EXIT_CONFIG, EXIT_TESTS = 0, 10, 20, 30, 40
RESULT_ART = "mini-test-result"
MAX_BYTES = 1 << 20  # a result is a few KB; refuse anything larger before downloading or reading it

class Integrity(Exception): pass  # noqa: E701

class Unavailable(Exception): pass

class AuthFailure(Exception):
    """401/403: a credential to rotate, not an outage."""

def gh(*args, binary=False):
    try:
        p = subprocess.run(["gh", *args], capture_output=True, env=os.environ)
    except OSError as e:
        raise Unavailable(f"gh could not run: {e}")
    if p.returncode != 0:
        err = p.stderr.decode("utf-8", "replace")[:300]
        if re.search(r"HTTP 40[13]\b", err):
            raise AuthFailure(f"gh {' '.join(args[:2])}: {err.strip()}")
        raise Unavailable(f"gh {' '.join(args[:2])} failed ({p.returncode}): {err}")
    return p.stdout if binary else p.stdout.decode()

def gh_json(route):
    try: return json.loads(gh("api", route))
    except ValueError as e: raise Unavailable(f"gh api {route}: not JSON ({e})")

def cancel(repo, run_id):
    try: gh("api", "-X", "POST", f"repos/{repo}/actions/runs/{run_id}/cancel")
    except Unavailable: pass

def find_run(repo, wf, title, wait_s, sleep, now):
    deadline = now() + wait_s
    while now() < deadline:
        runs = gh_json(f"repos/{repo}/actions/workflows/{wf}/runs?event=workflow_dispatch&per_page=30")
        hit = [r for r in runs.get("workflow_runs", []) if r.get("display_title") == title]
        if hit:
            return hit[0]
        sleep(10)
    raise Unavailable("the dispatched run never appeared")

def wait_run(repo, run, start_s, total_s, sleep, now):
    t0 = now()
    while True:
        cur = gh_json(f"repos/{repo}/actions/runs/{run['id']}")
        if cur["status"] == "completed":
            return cur
        if cur["status"] != "in_progress" and now() - t0 >= start_s:
            cancel(repo, run["id"])
            raise Unavailable(f"run {run['id']} still {cur['status']} after {start_s}s: no runner picked it up")
        if now() - t0 >= total_s:
            cancel(repo, run["id"])
            raise Unavailable(f"run {run['id']} exceeded {total_s}s")
        sleep(20)

def verify_run_metadata(run, repo, wf, wf_sha):
    want = {"path": ".github/workflows/" + wf, "event": "workflow_dispatch", "head_branch": "main",
            "head_sha": wf_sha, "conclusion": "success", "run_attempt": 1}  # a re-run reuses the nonce
    for k, v in want.items():
        if run.get(k, 1 if k == "run_attempt" else None) != v:
            raise Integrity(f"private run {k} is {run.get(k)!r}, expected {v!r}")
    if (run.get("repository") or {}).get("full_name") != repo:
        raise Integrity("private run belongs to a different repository")

def fetch_result(repo, run_id, work):
    arts = gh_json(f"repos/{repo}/actions/runs/{run_id}/artifacts?per_page=100").get("artifacts", [])
    if [a["name"] for a in arts] != [RESULT_ART]:
        raise Integrity(f"private run artifacts are {sorted(a['name'] for a in arts)}, expected [{RESULT_ART!r}]")
    a = arts[0]
    if type(a.get("size_in_bytes")) is not int or a["size_in_bytes"] > MAX_BYTES:
        raise Integrity(f"the result artifact size {a.get('size_in_bytes')!r} is not an integer up to {MAX_BYTES}")
    if a.get("expired"):
        raise Integrity("the result artifact expired")
    digest = a.get("digest") or ""
    if not digest.startswith("sha256:"):
        raise Integrity("the result artifact carries no GitHub-computed sha256 digest")
    zpath = work / (RESULT_ART + ".zip")
    body = gh("api", f"repos/{repo}/actions/artifacts/{a['id']}/zip", binary=True)
    if len(body) > MAX_BYTES:
        raise Integrity("the downloaded result is larger than the cap")
    zpath.write_bytes(body)
    if "sha256:" + hashlib.sha256(zpath.read_bytes()).hexdigest() != digest:
        raise Integrity("the result zip does not match GitHub's recorded digest")
    with zipfile.ZipFile(zpath) as z:
        if any(i.file_size > MAX_BYTES for i in z.infolist()):
            raise Integrity("the result member expands beyond the cap")
        if z.namelist() != ["result.json"]:
            raise Integrity(f"result artifact members are {z.namelist()}, expected ['result.json']")
        return json.loads(z.read("result.json"))

def verify_result(res, wf, nonce, sha, ref, steps):
    for k, v in (("workflow", wf.removesuffix(".yml")), ("nonce", nonce), ("source_sha", sha), ("source_ref", ref)):
        if res.get(k) != v:
            raise Integrity(f"result {k} is {res.get(k)!r}, expected {v!r}")
    got = res.get("steps")
    if not isinstance(got, list) or [s.get("name") for s in got] != steps:
        raise Integrity(f"result steps are {[s.get('name') for s in got] if isinstance(got, list) else got!r}, expected {steps}")
    for s in got:
        if type(s.get("rc")) is not int or type(s.get("seconds")) not in (int, float):
            raise Integrity(f"step {s.get('name')!r} has no integer rc and seconds")
    return got

def summary(text):
    path = os.environ.get("GITHUB_STEP_SUMMARY")
    if path:
        with open(path, "a") as f:
            f.write(text + "\n")

def render(run_id, wf_sha, steps):
    rows = ["| step | rc | seconds |", "|---|---|---|"] + [f"| {s['name']} | {s['rc']} | {s['seconds']:.0f} |" for s in steps]
    # No log text and no private URL go into this public summary: the owner finds the private run by its id.
    return "\n".join([f"Mac mini result (NOT a required check; hosted macOS is the gate): private run {run_id} (workflow {wf_sha[:12]}); the owner reads its logs", "", *rows])

def cmd_run(a, sleep=None, now=None):
    sleep, now = sleep or time.sleep, now or time.time
    repo, wf_sha = os.environ.get("MINI_REPO", ""), os.environ.get("MINI_WORKFLOW_SHA", "")
    if not os.environ.get("GH_TOKEN") or not repo or not re.fullmatch(r"[0-9a-f]{40}", wf_sha) \
            or not re.fullmatch(r"[0-9a-f]{40}", a.sha) or not re.fullmatch(r"[a-z0-9-]+\.yml", a.workflow):
        print("mini: GH_TOKEN, MINI_REPO, MINI_WORKFLOW_SHA, --sha or --workflow is missing or malformed", file=sys.stderr)
        summary("**Mac mini test: misconfigured** (token, repo or pinned workflow sha). Fix the variables.")
        return EXIT_CONFIG
    nonce, stem = secrets.token_hex(8), a.workflow.removesuffix(".yml")
    work = Path(a.work)
    work.mkdir(parents=True, exist_ok=True)
    try:
        gh("api", "-X", "POST", f"repos/{repo}/actions/workflows/{a.workflow}/dispatches", "-f", f"ref=main",
           "-f", f"inputs[nonce]={nonce}", "-f", f"inputs[source_sha]={a.sha}", "-f", f"inputs[source_ref]={a.ref}")
        run = find_run(repo, a.workflow, f"{stem} {nonce}", 120, sleep, now)
        print(f"mini: dispatched private run {run['id']}")
        run = wait_run(repo, run, a.start_timeout, a.total_timeout, sleep, now)
        if run["conclusion"] != "success":
            raise Unavailable(f"private run concluded {run['conclusion']}")
        verify_run_metadata(run, repo, a.workflow, wf_sha)
        steps = verify_result(fetch_result(repo, run["id"], work), a.workflow, nonce, a.sha, a.ref, a.step)
    except AuthFailure as e:
        print(f"mini: the token was rejected (expired or revoked?): {e}", file=sys.stderr)
        summary("**Mac mini test: GitHub rejected the dispatch token (401/403).** Rotate `MINI_DISPATCH_TOKEN`.")
        return EXIT_CONFIG
    except Unavailable as e:
        print(f"mini: UNAVAILABLE: {e}", file=sys.stderr)
        summary(f"**Mac mini test not run: the mini was unavailable.** Reason: {e}. Hosted macOS is unaffected.")
        return EXIT_UNAVAILABLE
    except (Integrity, KeyError, ValueError, AttributeError, zipfile.BadZipFile, OSError) as e:
        print(f"mini: INTEGRITY failure: {type(e).__name__}: {e}", file=sys.stderr)
        summary(f"**Mac mini test FAILED verification, result not trusted.** {type(e).__name__}: {e}")
        return EXIT_INTEGRITY
    # Pass is recomputed from the verified step codes, never read from a label the guest wrote.
    ok = all(s["rc"] == 0 for s in steps)
    summary(render(run["id"], wf_sha, steps))
    print(f"mini: verified {len(steps)} step(s), {'all passed' if ok else 'a step FAILED'} (private run {run['id']})")
    return EXIT_OK if ok else EXIT_TESTS

def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run")
    r.add_argument("--workflow", required=True, help="private workflow file name, e.g. crew-macos-test.yml")
    r.add_argument("--step", action="append", required=True, help="a step name the result must carry, in order")
    r.add_argument("--sha", required=True)
    r.add_argument("--ref", required=True)
    r.add_argument("--work", default="mini-work")
    r.add_argument("--start-timeout", type=int, default=900)
    r.add_argument("--total-timeout", type=int, default=6000)
    r.set_defaults(fn=cmd_run)
    a = ap.parse_args(argv)
    return a.fn(a)

if __name__ == "__main__":
    sys.exit(main())
