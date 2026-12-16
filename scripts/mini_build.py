#!/usr/bin/env python3
"""Build the two macOS release legs on the private Mac mini runner, then verify what comes back.

Runs on a GitHub-HOSTED ubuntu job of `napi-release.yml` (never on the mini, never on a PR).
The only credential it touches is `GH_TOKEN`: a fine-grained token scoped to the PRIVATE runner
repo (Actions read+write). The mini guest never sees it; the public source it builds is cloned
unauthenticated.

  mini_build.py run   --target T ... --out DIR     dispatch, wait, download, verify
  mini_build.py inspect FILE...                    print arch / minos / dylibs / sha256 / size as JSON

`run` exit codes (the workflow keys on them):
  0   verified artifacts are in --out
  10  the mini was UNAVAILABLE (dispatch failed, never started, build failed, timed out):
      the workflow falls back to the GitHub-hosted legs
  20  INTEGRITY failure (wrong workflow sha, digest or hash mismatch, wrong arch, forbidden
      dylib, wrong source): the workflow fails the release and does NOT fall back silently
  30  misconfigured (missing token / repo / pinned workflow sha, or GitHub answered 401/403 to the
      token: expired or revoked): fails the release so a rotation is noticed

Stdlib only. `gh` is the transport so tests can shim it on PATH.
"""

import argparse
import hashlib
import json
import os
import posixpath
import re
import secrets
import shutil
import struct
import subprocess
import sys
import time
import zipfile
from pathlib import Path

EXIT_OK, EXIT_UNAVAILABLE, EXIT_INTEGRITY, EXIT_CONFIG = 0, 10, 20, 30

TARGETS = {
    "aarch64-apple-darwin": {"cpu": "arm64", "node": "wicked-core-ts.darwin-arm64.node"},
    "x86_64-apple-darwin": {"cpu": "x86_64", "node": "wicked-core-ts.darwin-x64.node"},
}
HOOK = "wicked-core-{target}"  # the name publish expects: artifacts/wicked-core-<target>
WORKFLOW_FILE = "core-ts-build.yml"
WORKFLOW_PATH = ".github/workflows/" + WORKFLOW_FILE
ART_PREFIX = "mini-"
MANIFEST_ART = "mini-manifest"

CPU_TYPES = {0x0100000C: "arm64", 0x01000007: "x86_64"}
LC_LOAD_DYLIB, LC_LOAD_WEAK_DYLIB, LC_REEXPORT_DYLIB = 0xC, 0x80000018, 0x8000001F
LC_BUILD_VERSION, LC_VERSION_MIN_MACOSX = 0x32, 0x24
# A shipped addon may link only the OS: system libraries and frameworks. Anything else (a path
# into the build dir, /opt/homebrew, @rpath to a bundled lib) is not what hosted builds produce.
DYLIB_PREFIXES = ("/usr/lib/", "/System/Library/")


class Integrity(Exception):
    pass


class Unavailable(Exception):
    pass


class AuthFailure(Exception):
    """GitHub rejected the token (401/403): not an outage, a credential to rotate."""


def _ver(v):
    return f"{v >> 16}.{(v >> 8) & 0xFF}.{v & 0xFF}"


def _tup(v):
    return tuple((list(map(int, v.split("."))) + [0, 0, 0])[:3])


def macho_info(path):
    """Parse a THIN 64-bit little-endian Mach-O: cpu, minos, sdk, dylibs. Fat/other = Integrity."""
    data = Path(path).read_bytes()
    if len(data) < 32:
        raise Integrity(f"{path}: too small to be a Mach-O")
    magic, cputype, _sub, _ftype, ncmds, _sz, _flags, _res = struct.unpack_from("<IiiIIIII", data, 0)
    if magic != 0xFEEDFACF:
        raise Integrity(f"{path}: not a thin 64-bit Mach-O (magic {magic:#x}); universal/fat is not expected")
    cpu = CPU_TYPES.get(cputype & 0xFFFFFFFF)
    if cpu is None:
        raise Integrity(f"{path}: unexpected cputype {cputype:#x}")
    off, dylibs, minos, sdk = 32, [], None, None
    for _ in range(ncmds):
        if off + 8 > len(data):
            raise Integrity(f"{path}: truncated before its last load command")
        cmd, size = struct.unpack_from("<II", data, off)
        if size < 8 or off + size > len(data):
            raise Integrity(f"{path}: corrupt load command")
        if cmd in (LC_LOAD_DYLIB, LC_LOAD_WEAK_DYLIB, LC_REEXPORT_DYLIB):
            (name_off,) = struct.unpack_from("<I", data, off + 8)
            raw = data[off + name_off : off + size]
            dylibs.append(raw.split(b"\0", 1)[0].decode("utf-8", "replace"))
        elif cmd == LC_BUILD_VERSION:
            _plat, mo, sd, _nt = struct.unpack_from("<IIII", data, off + 8)
            minos, sdk = _ver(mo), _ver(sd)
        elif cmd == LC_VERSION_MIN_MACOSX and minos is None:
            mo, sd = struct.unpack_from("<II", data, off + 8)
            minos, sdk = _ver(mo), _ver(sd)
        off += size
    return {
        "cpu": cpu,
        "minos": minos,
        "sdk": sdk,
        "dylibs": sorted(set(dylibs)),
        "size": len(data),
        "sha256": hashlib.sha256(data).hexdigest(),
    }


def check_macho(path, want_cpu, max_minos=None, min_size=1_000_000):
    info = macho_info(path)
    if info["cpu"] != want_cpu:
        raise Integrity(f"{path}: arch {info['cpu']}, wanted {want_cpu}")
    bad = [d for d in info["dylibs"]
           if not d.startswith(DYLIB_PREFIXES) or ".." in d.split("/") or posixpath.normpath(d) != d]
    if bad:
        raise Integrity(f"{path}: links non-system libraries: {bad}")
    if info["size"] < min_size:
        raise Integrity(f"{path}: {info['size']} bytes is implausibly small")
    if info["minos"] is None:
        raise Integrity(f"{path}: no deployment target recorded")
    if max_minos and _tup(info["minos"]) > _tup(max_minos):
        raise Integrity(f"{path}: minos {info['minos']} is above the allowed {max_minos}")
    return info


def gh(*args, token_env="GH_TOKEN", binary=False):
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


def gh_json(*args):
    out = gh("api", *args)
    try:
        return json.loads(out)
    except ValueError as e:
        raise Unavailable(f"gh api {args[0]}: not JSON ({e})")


def dispatch(repo, inputs, ref="main"):
    cmd = ["api", "-X", "POST", f"repos/{repo}/actions/workflows/{WORKFLOW_FILE}/dispatches", "-f", f"ref={ref}"]
    for k, v in inputs.items():
        cmd += ["-f", f"inputs[{k}]={v}"]
    gh(*cmd)


def find_run(repo, title, wait_s, sleep, now):
    deadline = now() + wait_s
    while now() < deadline:
        runs = gh_json(f"repos/{repo}/actions/workflows/{WORKFLOW_FILE}/runs?event=workflow_dispatch&per_page=30")
        hit = [r for r in runs.get("workflow_runs", []) if r.get("display_title") == title]
        if hit:
            return hit[0]
        sleep(10)
    raise Unavailable("the dispatched run never appeared")


def cancel(repo, run_id):
    try:
        gh("api", "-X", "POST", f"repos/{repo}/actions/runs/{run_id}/cancel")
    except Unavailable:
        pass


def wait_run(repo, run, start_s, total_s, sleep, now):
    t0, run_id = now(), run["id"]
    while True:
        cur = gh_json(f"repos/{repo}/actions/runs/{run_id}")
        if cur["status"] == "completed":
            return cur
        if cur["status"] != "in_progress" and now() - t0 >= start_s:
            cancel(repo, run_id)
            raise Unavailable(f"run {run_id} still {cur['status']} after {start_s}s: no runner picked it up")
        if now() - t0 >= total_s:
            cancel(repo, run_id)
            raise Unavailable(f"run {run_id} exceeded {total_s}s")
        sleep(20)


def safe_extract(zip_path, dest):
    dest.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(zip_path) as z:
        for n in z.namelist():
            if n.endswith("/") or "/" in n or n.startswith(".") or "\\" in n:
                raise Integrity(f"artifact member {n!r} is not a flat file name")
        z.extractall(dest)
    return sorted(p.name for p in dest.iterdir())


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def verify_run_metadata(run, repo, workflow_sha):
    want = {
        "path": WORKFLOW_PATH,
        "event": "workflow_dispatch",
        "head_branch": "main",
        "head_sha": workflow_sha,
        "conclusion": "success",
        "run_attempt": 1,  # a re-run reuses the title and nonce; only the first attempt is trusted
    }
    for k, v in want.items():
        if run.get(k, 1 if k == "run_attempt" else None) != v:
            raise Integrity(f"private run {k} is {run.get(k)!r}, expected {v!r}")
    if (run.get("repository") or {}).get("full_name") != repo:
        raise Integrity("private run belongs to a different repository")


def fetch_artifacts(repo, run_id, work):
    arts = gh_json(f"repos/{repo}/actions/runs/{run_id}/artifacts?per_page=100").get("artifacts", [])
    want = {ART_PREFIX + t for t in TARGETS} | {MANIFEST_ART}
    got = {a["name"] for a in arts}
    if got != want:
        raise Integrity(f"private run artifacts are {sorted(got)}, expected exactly {sorted(want)}")
    dirs = {}
    for a in arts:
        if a.get("expired"):
            raise Integrity(f"artifact {a['name']} expired")
        digest = (a.get("digest") or "")
        if not digest.startswith("sha256:"):
            raise Integrity(f"artifact {a['name']} carries no GitHub-computed sha256 digest")
        zpath = work / (a["name"] + ".zip")
        zpath.write_bytes(gh("api", f"repos/{repo}/actions/artifacts/{a['id']}/zip", binary=True))
        if "sha256:" + sha256_file(zpath) != digest:
            raise Integrity(f"artifact {a['name']} zip does not match GitHub's recorded digest")
        safe_extract(zpath, work / a["name"])
        dirs[a["name"]] = work / a["name"]
    return dirs


def verify_and_collect(dirs, nonce, source_sha, source_ref, targets, out, max_minos):
    manifest = json.loads((dirs[MANIFEST_ART] / "manifest.json").read_text())
    for k, v in (("nonce", nonce), ("source_sha", source_sha), ("source_ref", source_ref)):
        if manifest.get(k) != v:
            raise Integrity(f"manifest {k} is {manifest.get(k)!r}, expected {v!r}")
    report = {}
    for t in targets:
        spec, d = TARGETS[t], dirs[ART_PREFIX + t]
        hook = HOOK.format(target=t)
        if sorted(p.name for p in d.iterdir()) != sorted([spec["node"], hook]):
            raise Integrity(f"{t}: unexpected file set {sorted(p.name for p in d.iterdir())}")
        claimed = (manifest.get("targets") or {}).get(t, {})
        report[t] = {}
        (out / t).mkdir(parents=True, exist_ok=True)
        for name in (spec["node"], hook):
            # Copy once, then verify the very file that will be uploaded (no read-check-read-copy).
            shutil.copyfile(d / name, out / t / name)
            info = check_macho(out / t / name, spec["cpu"], max_minos)
            c = claimed.get(name) or {}
            if c.get("sha256") != info["sha256"] or c.get("size") != info["size"]:
                raise Integrity(f"{t}/{name}: bytes differ from the manifest the private job wrote")
            report[t][name] = info
            if name == hook:
                (out / t / name).chmod(0o755)
    return report


def summary(line):
    """Append a line to the job summary (best effort) so a fallback is never silent."""
    path = os.environ.get("GITHUB_STEP_SUMMARY")
    if path:
        with open(path, "a") as f:
            f.write(line + "\n")


def cmd_run(a, sleep=None, now=None):
    sleep, now = sleep or time.sleep, now or time.time
    # No default repo: the private runner repo's name is configuration (vars.MINI_REPO), not source.
    repo = os.environ.get("MINI_REPO", "")
    wf_sha = os.environ.get("MINI_WORKFLOW_SHA", "")
    if not os.environ.get("GH_TOKEN") or not repo or not re.fullmatch(r"[0-9a-f]{40}", wf_sha):
        print("mini: GH_TOKEN, MINI_REPO or MINI_WORKFLOW_SHA (40-hex) is not set: misconfigured", file=sys.stderr)
        summary("**Mac mini build: misconfigured** (token, repo or pinned workflow sha missing). Release stopped.")
        return EXIT_CONFIG
    if not re.fullmatch(r"[0-9a-f]{40}", a.sha):
        print("mini: --sha must be a full 40-hex commit", file=sys.stderr)
        return EXIT_CONFIG
    nonce = secrets.token_hex(8)
    title = f"core-ts-build {nonce}"
    out, work = Path(a.out), Path(a.work)
    work.mkdir(parents=True, exist_ok=True)
    try:
        dispatch(repo, {"nonce": nonce, "source_sha": a.sha, "source_ref": a.ref, "targets": ",".join(a.target)})
        run = find_run(repo, title, 120, sleep, now)
        print(f"mini: dispatched {run['html_url']}")
        run = wait_run(repo, run, a.start_timeout, a.total_timeout, sleep, now)
        if run["conclusion"] != "success":
            raise Unavailable(f"private run concluded {run['conclusion']}")
        verify_run_metadata(run, repo, wf_sha)
        dirs = fetch_artifacts(repo, run["id"], work)
        report = verify_and_collect(dirs, nonce, a.sha, a.ref, a.target, out, a.max_minos)
    except AuthFailure as e:
        print(f"mini: the token was rejected (expired or revoked?): {e}", file=sys.stderr)
        summary("**Mac mini build: GitHub rejected the dispatch token (401/403).** Rotate `MINI_DISPATCH_TOKEN`. Release stopped.")
        return EXIT_CONFIG
    except Unavailable as e:
        print(f"mini: UNAVAILABLE, falling back to hosted legs: {e}", file=sys.stderr)
        summary(f"**Mac mini build unavailable, macOS legs fell back to GitHub-hosted runners.** Reason: {e}")
        return EXIT_UNAVAILABLE
    except (Integrity, KeyError, ValueError, struct.error, zipfile.BadZipFile, OSError) as e:
        print(f"mini: INTEGRITY failure, not falling back: {type(e).__name__}: {e}", file=sys.stderr)
        summary(f"**Mac mini build FAILED verification, release stopped, no fallback.** {type(e).__name__}: {e}")
        return EXIT_INTEGRITY
    out.mkdir(parents=True, exist_ok=True)
    (out / "mini-provenance.json").write_text(
        json.dumps({"private_run": run["html_url"], "private_run_id": run["id"], "workflow_sha": wf_sha,
                    "source_sha": a.sha, "nonce": nonce, "verified": report}, indent=1)
    )
    # One line per darwin file, flat names as publish sees them. The workflow publishes this as a
    # JOB OUTPUT (immutable from other jobs); `publish` re-hashes the downloaded files against it.
    sums = sorted((i["sha256"], n) for t in report.values() for n, i in t.items())
    (out / "SHA256SUMS").write_text("".join(f"{h}  artifacts/{n}\n" for h, n in sums))
    summary(f"Mac mini build verified: {run['html_url']} (workflow {wf_sha[:12]}), {len(sums)} files.")
    print(f"mini: verified {len(report)} target(s) from {run['html_url']}")
    return EXIT_OK


def cmd_inspect(a):
    print(json.dumps({f: macho_info(f) for f in a.files}, indent=1))
    return 0


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run")
    r.add_argument("--target", action="append", required=True, choices=sorted(TARGETS))
    r.add_argument("--sha", required=True)
    r.add_argument("--ref", required=True)
    r.add_argument("--out", required=True)
    r.add_argument("--work", default="mini-work")
    r.add_argument("--start-timeout", type=int, default=600)
    r.add_argument("--total-timeout", type=int, default=2700)
    r.add_argument("--max-minos", default=None, help="highest allowed LC_BUILD_VERSION minos, e.g. 15.0")
    r.set_defaults(fn=cmd_run)
    i = sub.add_parser("inspect")
    i.add_argument("files", nargs="+")
    i.set_defaults(fn=cmd_inspect)
    a = ap.parse_args(argv)
    return a.fn(a)


if __name__ == "__main__":
    sys.exit(main())
