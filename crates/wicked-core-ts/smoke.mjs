// Node smoke test for the wicked-core-ts napi binding.
//
// Proves the binding drives a real wicked-core run end-to-end IN-PROCESS with NO real LLM CLI:
//   1. spawn the STUB engine over a temp DB (deterministic dispatcher + StubStepRunner)
//   2. subscribe to the live CoreEvent stream (ThreadsafeFunction → JS callback)
//   3. launchRun a 2-unit problem gated BEFORE unit 1
//   4. confirm the stream carries SessionStarted / UnitPlanned / UnitDistributed and pauses (AwaitingHuman)
//   5. confirmGate(Approve) and confirm the run advances (Resumed → GateDecided → UnitDone → SessionCompleted)
//   6. read back a unit's captured stub output
//   7. check revisioned installation and project review requirements on the temporary store
//   8. check the installation-wide delivery approval switch on a separate temporary store
//
// Deterministic + fast + offline (forces the lexical memory embedder so nothing is downloaded).

import { deepStrictEqual, rejects } from 'node:assert/strict'
import { createRequire } from 'node:module'
import { fileURLToPath } from 'node:url'
import { dirname, join } from 'node:path'
import { tmpdir } from 'node:os'
import fs from 'node:fs'

// Offline: force the dependency-free lexical memory embedder (no Model2Vec download on spawn).
process.env.WICKED_MEMORY_EMBEDDER = 'hash'

const __dirname = dirname(fileURLToPath(import.meta.url))
const require = createRequire(import.meta.url)

// ── load the addon via the napi platform loader (index.js resolves the local *.node) ──
function loadAddon() {
  const entry = join(__dirname, 'index.js')
  if (!fs.existsSync(entry)) {
    throw new Error('index.js not found — run `npm run build` (napi build --platform --release) first')
  }
  return entry
}

const addonPath = loadAddon()
const { Core } = require(addonPath)

// ── a tiny event bus over the subscribe callback ──────────────────────────────
const events = []
const waiters = []

function onEvent(_err, json) {
  const ev = JSON.parse(json)
  events.push(ev)
  for (let i = waiters.length - 1; i >= 0; i--) {
    if (waiters[i].pred(ev)) {
      clearTimeout(waiters[i].timer)
      waiters[i].resolve(ev)
      waiters.splice(i, 1)
    }
  }
}

function waitFor(pred, label, ms = 10000) {
  const found = events.find(pred)
  if (found) return Promise.resolve(found)
  return new Promise((resolve, reject) => {
    const timer = setTimeout(
      () => reject(new Error(`timed out after ${ms}ms waiting for: ${label}`)),
      ms,
    )
    waiters.push({ pred, resolve, timer })
  })
}

const has = (type) => events.some((e) => e.type === type)
const assert = (cond, msg) => {
  if (!cond) throw new Error(`assertion failed: ${msg}`)
}

async function checkDeliveryApproval() {
  const dir = fs.mkdtempSync(join(tmpdir(), 'wicked-delivery-approval-'))
  const core = Core.spawnStub(join(dir, 'core.db'))
  const actor = 'delivery-smoke-admin'
  const read = async () => JSON.parse(await core.deliveryApproval())
  const off = { required: false, sequence: 1 }
  const on = { required: true, sequence: 2 }
  try {
    deepStrictEqual(await read(), { required: true, sequence: 0 })
    deepStrictEqual(JSON.parse(await core.setDeliveryApproval(false, 0, actor)), off)
    deepStrictEqual(await read(), off)
    deepStrictEqual(JSON.parse(await core.setDeliveryApproval(false, 1, actor)), off)
    await rejects(core.setDeliveryApproval(true, 0, actor), { message: /^REVIEW_POLICY_STALE/ })
    await rejects(core.setDeliveryApproval(true, 1, ''), /administrator identity/)
    // Truncating or wrapping these numbers could give a stale writer the current sequence.
    for (const seq of [-1, 1.5, 2 ** 32 + 1, NaN, Infinity]) {
      await rejects(core.setDeliveryApproval(true, seq, actor), /expectedSequence/)
    }
    deepStrictEqual(await read(), off)
    deepStrictEqual(JSON.parse(await core.setDeliveryApproval(true, 1, actor)), on)
    deepStrictEqual(await read(), on)
    deepStrictEqual(JSON.parse(await core.reviewMinimum()), { required: false, sequence: 0, effectiveRequired: false })
  } finally {
    assert(await core.shutdown(), 'delivery approval smoke did not shut down cleanly')
    fs.rmSync(dir, { recursive: true, force: true })
  }
}

async function main() {
  const dbPath = join(fs.mkdtempSync(join(tmpdir(), 'wicked-core-ts-')), 'core.db')
  console.log(`[smoke] db: ${dbPath}`)
  console.log(`[smoke] addon: ${addonPath}`)

  const core = Core.spawnStub(dbPath)
  const sub = core.subscribe(onEvent)

  // Liveness: the actor is up and the event stream works.
  const pong = await core.ping()
  assert(pong === 'ok', `ping should return "ok", got ${pong}`)
  await waitFor((e) => e.type === 'heartbeat', 'heartbeat')
  console.log('[smoke] ✓ ping → heartbeat received over the live stream')

  // Two council seats (stub dispatcher makes them converge; StubStepRunner produces the output).
  const clisJson = JSON.stringify([
    { key: 'alpha', display_name: 'Alpha', binary: 'alpha', headless_invocation: 'alpha {PROMPT}' },
    { key: 'beta', display_name: 'Beta', binary: 'beta', headless_invocation: 'beta {PROMPT}' },
  ])

  const sessionId = 'smoke-1'
  const runId = await core.launchRun({
    problem: 'Do step one. Do step two',
    sessionId,
    clisJson,
    entityMode: 'shared',
    humanConfirm: 'before:1', // pause BEFORE unit 1 → a human gate
  })
  assert(runId === sessionId, `launchRun should return the run id, got ${runId}`)
  console.log(`[smoke] ✓ launchRun → run id "${runId}"`)

  // The run pauses at the gate. Prove the plan/distribute events streamed AND it is awaiting a human.
  const gate = await waitFor((e) => e.type === 'awaitingHuman', 'awaitingHuman')
  assert(has('sessionStarted'), 'should have seen sessionStarted')
  // D-11 (core#393): a free-text problem plans ONE unit, the brief verbatim (was one per sentence).
  assert(events.filter((e) => e.type === 'unitPlanned').length === 1, 'should have planned 1 unit (D-11)')
  assert(has('unitDistributed'), 'should have seen unitDistributed (council assignment)')
  assert(gate.ord === 1, `gate should pause before unit ord 1, got ${gate.ord}`)
  console.log(`[smoke] ✓ streamed plan/distribute; paused at human gate: "${gate.prompt}"`)

  // Approve the gate → the run resumes and drives to completion (stub steps, governance approves).
  const status = await core.confirmGate(runId, true)
  console.log(`[smoke] ✓ confirmGate(Approve) → status "${status}"`)
  await waitFor((e) => e.type === 'sessionCompleted', 'sessionCompleted')

  assert(has('resumed'), 'should have seen resumed after approval')
  assert(has('unitExecuting'), 'should have seen unitExecuting')
  const gates = events.filter((e) => e.type === 'gateDecided')
  assert(gates.length >= 1 && gates.every((g) => g.allow === true), 'gates should decide allow=true')
  assert(events.filter((e) => e.type === 'unitDone').length === 1, 'the one unit should be done')
  console.log('[smoke] ✓ run advanced past the gate to SessionCompleted (1 unit done)')

  // Read back the captured stub transcript for unit 1.
  const out = JSON.parse(await core.workOutput(`${sessionId}:u1`))
  assert(typeof out === 'string' && out.includes('stub-output'), `unit 1 output should contain stub-output, got ${out}`)
  console.log(`[smoke] ✓ workOutput(${sessionId}:u1) = ${JSON.stringify(out)}`)

  // Read API: the session is on the store and terminal.
  const detail = JSON.parse(await core.sessionsDetail())
  assert(Array.isArray(detail) && detail.length === 1, 'sessionsDetail should list 1 session')
  assert(detail[0].session.status === 'completed', `session status should be completed, got ${detail[0].session.status}`)
  console.log('[smoke] ✓ sessionsDetail reflects a completed run')
  // (core#1346) The per-run read: the same view for one run, and null for an unknown one.
  const one = JSON.parse(await core.sessionDetail(sessionId))
  assert(one && one.session.id === sessionId && one.session.status === 'completed', `sessionDetail should read the run, got ${JSON.stringify(one)}`)
  assert(Array.isArray(one.units) && one.units.length === 1, 'sessionDetail should carry the run\'s one unit')
  assert(JSON.parse(await core.sessionDetail('no-such-run')) === null, 'sessionDetail of an unknown run should be null')
  console.log('[smoke] ✓ sessionDetail reads one run (null for an unknown one)')

  // No repository or push needed. A missing run or tree cannot yield a delivery decision.
  deepStrictEqual(Core.supportsJobDecision(), true)
  const decision = async about => JSON.parse(await core.jobDecision(sessionId, JSON.stringify(about)))
  const before = await core.workflowBom(sessionId)
  const query = await decision({ kind: 'job' })
  deepStrictEqual([query.runId, query.kind, query.version], [sessionId, 'job', 1])
  assert(query.obligations.some(r => r.check === 'output' && r.ord === 1), 'the job identifies the completed step')
  assert(!JSON.stringify(query).includes('stub-output'), 'the read model must not include transcript text')
  deepStrictEqual((await decision({ kind: 'step', ord: 999 })).state, 'unknown')
  deepStrictEqual((await decision({ kind: 'delivery', tree: 'a'.repeat(40), outside: { reviewRunId: 'other', digest: 'test' } })).state, 'unknown')
  deepStrictEqual(await core.jobDecision('no-such-run', '{"kind":"job"}'), 'null')
  const at = {kind:'document', files:[{path:'/unused/report.json',digest:'a'.repeat(64)}]}
  const requested = await decision(at)
  deepStrictEqual(requested.about, at)
  deepStrictEqual(requested.state,'unknown')
  deepStrictEqual(requested.obligations[0].code,'document_declaration_missing')
  await rejects(decision({kind:'document',files:null}))
  await rejects(decision({kind:'document',files:[{path:'x',sha256:'x'}]}))
  console.log('[smoke] ✓ document files are supported, missing declarations remain unknown')
  await rejects(decision({ kind: 'step' }))
  await rejects(decision({ kind: 'delivery', tree: 'HEAD' }))
  await rejects(decision({ kind: 'job', approved: true }))
  deepStrictEqual(await core.workflowBom(sessionId), before)
  console.log('[smoke] ✓ jobDecision matches the saved job, refuses forged input and leaves the record alone')
  await rejects(core.deliveryReview('no-such-run', 'a'.repeat(40)), { message: /^REVIEW_RUN_UNKNOWN/ })
  for (const tree of ['', 'HEAD', '0'.repeat(40)]) {
    await rejects(core.deliveryReview(sessionId, tree), { message: /^REVIEW_TREE_REQUIRED/ })
  }
  await rejects(async () => core.deliveryReview(sessionId))

  // Exercise both scopes only after the original run has finished.
  const { id: project } = JSON.parse(await core.projectCreate('Review scope'))
  const actor = 'smoke-admin'
  const empty = { required: false, sequence: 0, effectiveRequired: false }
  const required = { required: true, sequence: 1, effectiveRequired: true }
  deepStrictEqual(JSON.parse(await core.reviewMinimum()), empty)
  deepStrictEqual(JSON.parse(await core.setReviewMinimum(true, 0, actor, project)), required)
  deepStrictEqual(JSON.parse(await core.reviewMinimum()), empty)
  deepStrictEqual(JSON.parse(await core.setReviewMinimum(true, 0, actor)), required)
  const inherited = { required: false, sequence: 2, effectiveRequired: true }
  deepStrictEqual(JSON.parse(await core.setReviewMinimum(false, 1, actor, project)), inherited)
  deepStrictEqual(JSON.parse(await core.reviewMinimum(project)), inherited)
  await rejects(core.setReviewMinimum(false, 0, actor), { message: /^REVIEW_POLICY_STALE/ })
  for (const seq of [-1, 1.5, 2 ** 32 + 1, NaN, Infinity]) {
    await rejects(core.setReviewMinimum(false, seq, actor), /expectedSequence/)
  }
  await rejects(async () => core.setReviewMinimum(false, 1, actor, null), /projectId/)
  deepStrictEqual(JSON.parse(await core.reviewMinimum()), required)
  await checkDeliveryApproval()

  console.log(`\n[smoke] event stream (${events.length} events): ${events.map((e) => e.type).join(' → ')}`)
  sub.close() // tidy teardown (also exercises the Subscription handle)
  console.log('\n[smoke] PASS ✅')
  process.exit(0)
}

const guard = setTimeout(() => {
  console.error('\n[smoke] FAIL ❌ — overall timeout (30s)')
  console.error(`[smoke] events so far: ${events.map((e) => e.type).join(' → ')}`)
  process.exit(1)
}, 30000)
guard.unref?.()

main().catch((e) => {
  console.error(`\n[smoke] FAIL ❌ — ${e.stack || e}`)
  console.error(`[smoke] events so far: ${events.map((e) => e.type).join(' → ')}`)
  process.exit(1)
})
