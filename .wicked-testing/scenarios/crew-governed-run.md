---
id: crew-governed-run
title: Inspect Core through a Crew stub run and check governance separately
maps_to: [core#L3-5]
trust_level: local-dev
tags: [wicked-core, wicked-crew, governance, engine, acceptance]
status: active
---

**Example · Not tried yet.** The original L3-5 goal calls for an acceptance
verdict against a governed Crew run. This stub exercise checks how Crew
loads the Core binding and reports a job. A live governed run and its
attributed verdict remain separate requirements.

## Prepare a disposable service

Use an isolated test environment with the Crew installation, its startup
prerequisites and the matching native binding already available. Keep the
test home, stores, port and accounts separate from regular work. Use a
fresh local file for `db` and an unused loopback port for `port`. Keep
the service in the foreground in its own terminal.

```sh
wicked-crew version
wicked-crew serve --stub --host 127.0.0.1 --port "${port:?Set the test port}" --db "${db:?Set a fresh test database path}"
```

Wait for `WICKED_CREW_READY`. Verify `mode` is `serve`, `stub` is `true`
and the port and database match the fixture. Stop on a mismatch. Stub
mode uses [Core's stub dispatcher and runner](../../crates/wicked-core-ts/src/lib.rs#L1158).
The daemon can still initialize stores and other services.

## Check the installation

Use an HTTP client pointed at `http://127.0.0.1:PORT/api/v1`, replacing
`PORT` with the reported port. If sign-in is required, use the test human
operator's bearer for all requests. Confirm the identity with `GET /whoami`.
Keep credentials out of the evidence.

| Read | Compare |
|---|---|
| `GET /health` | `status` should be `ok`. Compare `version` with the **wicked-crew** line of `wicked-crew version`. |
| `GET /diagnostics` | Compare `components.crew` with the health version and `components.coreTs` with the **wicked-core-ts** line. |

The CLI reports its local installation. The HTTP reads describe the
listening service. Check each against the expected package versions.
In this example the pair is Crew 0.29.0 and [the 0.20.0 Node binding](../../crates/wicked-core-ts/package.json#L3).
The [Rust crate](../../Cargo.toml#L33) has its own version. Neither HTTP
field identifies the source commit. The old health check for `0.2.0`
cannot establish the engine version.

## Create and follow one run

1. In the confirmed stub fixture, send this JSON to `POST /runs` with
   `Content-Type: application/json`. The synthetic seats use the same
   [worker record format](../../crates/wicked-core-ts/smoke.mjs#L85)
   as the binding example.

   ```json
   {
     "problem": "Summarize this synthetic Core integration check.",
     "power": false,
     "deliver": "none",
     "humanConfirm": "none",
     "clisJson": "[{\"key\":\"alpha\",\"display_name\":\"Alpha\",\"binary\":\"alpha\",\"headless_invocation\":\"alpha {PROMPT}\"},{\"key\":\"beta\",\"display_name\":\"Beta\",\"binary\":\"beta\",\"headless_invocation\":\"beta {PROMPT}\"}]"
   }
   ```

2. Save the `201` response and use its `runId` for `:id` below. If creation
   is refused, record the reason and stop. Never select the first job in a
   list as a substitute.
3. Poll `GET /runs/:id` for up to 30 seconds. Verify `run.session.id`,
   follow `run.session.status` and inspect `run.units`. Stop on completion,
   failure, cancellation or an unexpected pause. Report any timeout.
4. Read `GET /runs/:id/evidence`. Match each assigned unit by `ord` to
   its transcript and the `unitExecuting` and `unitDone` events. Check for
   `eventsUnavailable` or `transcriptError` before drawing conclusions.
5. Read `GET /runs/:id/acceptance`. Record `conformance.claimsAvailable`,
   claims, denials, `conformance.enforcement.status` and
   `conformance.guardrailed`. Read the acceptance gate and verdict
   separately. A successful HTTP read can return no verdict.
6. Stop only the foreground test service and verify it exited. Keep the
   fixture records separate from any real acceptance evidence.

## Assertions and limits

- A1. The intended stub service reports ready and answers health.
- A2. Creation returns a nonempty ID and the same job is readable.
- A3. The stub job reaches `completed` with at least one finished unit.
  For the original governance claim, require evidence of enforcement,
  readable claims, no standing denial and `guardrailed: true` on the
  governed run. The length of `conformance_ref` cannot establish that.
- A4. A worker unit records `assigned_cli`. Inspect `assigned_invocation`
  when present. Match the assignment to the execution history and stub
  output. Leave the invocation unverified if the field is missing.
  A fixture assignment cannot prove that a real provider ran.
- A5. The installed and served Crew and binding versions agree with their
  respective expected versions. Record missing or unknown values as
  unverified.

Retain the build identity, sanitized readiness fields, version comparison,
creation response, final run, evidence and acceptance reads. A free-text
stub job can have no applicable governance or acceptance verdict. Leave
L3-5 open until the governed job and its own acceptance record support it.
