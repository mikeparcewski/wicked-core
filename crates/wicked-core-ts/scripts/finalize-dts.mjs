// Post-build finalizer for the napi-generated `index.d.ts`.
//
// napi-rs generates the class/interface surface from the Rust `#[napi]` items, but it cannot emit
// `CoreEventJson` — a documentation-only helper interface with a `[k: string]: unknown` index
// signature (events carry arbitrary per-variant fields). No `#[napi]` annotation can produce an
// index signature, and there is no Rust type backing it (the subscribe callback delivers a raw JSON
// *string*, which consumers `JSON.parse` and cast to `CoreEventJson`). So we append it here.
//
// Deterministic + idempotent: the block is delimited by sentinels; a rerun strips the old block and
// re-appends the current one, so the committed `index.d.ts` is reproducible from a clean `napi build`.
// Cross-platform: pure Node, no shell builtins (per the repo's cross-platform hook/script rule).

import { readFileSync, writeFileSync, existsSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, join } from 'node:path'

const __dirname = dirname(fileURLToPath(import.meta.url))
const dtsPath = join(__dirname, '..', 'index.d.ts')

const BEGIN = '// ─── hand-authored (not napi-generated): see scripts/finalize-dts.mjs ───'
const END = '// ─── end hand-authored ───'

// The public contract's `CoreEventJson` — reproduced verbatim from the pre-migration hand-kept
// index.d.ts. This is the source of record for this type; keep it in lockstep with wicked-core's
// `CoreEvent` variants (event_to_json in src/lib.rs).
const HAND_AUTHORED = `${BEGIN}
/**
 * A CoreEvent, delivered as a JSON string to the {@link Core.subscribe} callback. Discriminated on
 * \`type\`. Fields vary by variant (see wicked-core \`CoreEvent\`): e.g.
 * \`sessionStarted\` \`{session, problem}\`, \`unitPlanned\` \`{session, ord, description}\`,
 * \`unitDistributed\` \`{session, ord, cli, routingMethod, seatConstraint}\` (\`seatConstraint\` is
 * \`null\` unless the unit's skill narrowed the candidate seats before the council voted),
 * \`awaitingHuman\` \`{session, ord, prompt}\`,
 * \`gateDecided\` \`{session, ord, allow}\`, \`unitDone\`/\`unitExecuting\`/\`resumed\` \`{session, ord}\`,
 * \`sessionCompleted\` \`{session}\`, \`sessionFailed\` \`{session, ord}\`, \`error\` \`{session, message}\`.
 * PTY terminal sessions emit \`terminalOpened\` \`{id, cwd}\`, \`terminalOutput\` \`{id, seq, bytesB64}\`
 * (raw output base64-encoded in \`bytesB64\`), and \`terminalExited\` \`{id, status}\`.
 * Gate evidence (wicked-core F-036/F-039): evaluatorMutatedWorktree {session, ord, attempt, cli,
 * phase, beforeTree, afterTree, headMoved, changed, restored, restoreError} and
 * repoChecksEvaluated {session, ord, attempt, passed, criterion, checks, skipped}.
 * core#431 additions: gateEvaluated carries \`judgeCli: string | null\` + \`judgeDistinct: boolean |
 * null\` (who rendered agentVerdict); worktreeRestored {session, ord, attempt, cli, phase, tree,
 * head, discarded, suggestionRef} (the creator's tree was put back after an evaluator mutation;
 * the discarded edit is pinned under suggestionRef);
 * deliverLiftEvaluated {session, ord, attempt, outcome: 'unchanged'|'lifted'|'conflict'|'skipped'|'failed',
 * baseRef, baseBefore, baseAfter, treeBefore, treeAfter, conflicts, note} (the deliver phase's
 * lift onto the remote tip, re-verified when it changed the tree); evaluatorToolCallDenied
 * {session, ord, attempt, cli, carrier, tool, kind, path, role, posture, reason} (a write-class
 * tool call a FENCED unit made was refused at the ACP permission boundary — \`role\` names the
 * unit's actual role, \`posture\` is 'read-only' for an executes_code:false evaluator/recon rung or
 * 'deliverable-roots' for a bound creator writing outside its granted write roots; the type
 * name is historical, read \`role\`); runBaseResolved
 * {session, baseRef, baseCommit, localHead, behind, fetched, lifted, note, runBranch} (which base a
 * fresh run worktree was minted from; runBranch is the \`wicked/<run>\` branch — wave 6).
 * Wave 6 additions (all additive): gateEvaluated carries \`ungated: boolean\` + \`ungatedReason:
 * string | null\` (true when NO machine layer gated the unit — render UNGATED, never "pass"),
 * \`floorNote: string | null\` (why the deterministic layer is absent, whenever it is) and
 * \`judgeSkippedReason: string | null\` (why no judge was convened for a unit that wanted one);
 * repoChecksEvaluated carries \`sandboxLevel: string\`, \`sandboxError: string | null\`,
 * \`detectError: string | null\` (an empty \`checks\` says WHY on the wire);
 * unitDistributed.degradedReason is set on EVERY routing method whenever eligible seats <
 * configured ("N of M seats benched: …"); workerToolCallDenied {session, ord, attempt, cli,
 * carrier, role, tool, command, reason, remedy} (a worker seat's \`git push\` / \`gh pr create\` /
 * \`gh api\` mutation refused — delivery is the deliver phase's job); acpFallback.fallbackKind gains
 * 'auth_failed' | 'unauthenticated' (no single-shot fallback follows an auth kind).
 * F-E2E-030/029/028 additions (all additive): awaitingHuman carries \`gateKind: 'run_level' | 'def' |
 * 'deliver' | 'terminal' | 'escalation' | 'failure' | 'triage'\` (WHY the run paused — key on it,
 * never on the prompt's wording; the engine's deliver gate is 'deliver'); workerToolCallDenied.reason
 * may start with 'install fence:' (a package-manager install outside the unit's worktree, judged
 * from the seat's shell cwd tracked across its tool calls — best-effort, never hermetic);
 * sandboxPosture {session, ord, cli, posture: 'os' | 'advisory', reason} (the write containment
 * the assigned seat runs under — 'os' = the unit runs in its own seat container on the container
 * seat floor, or the seat is on the OS-sandbox floor, the run is bound to a
 * worktree and the host launcher arms; 'advisory' = one of the three failed, reason names which —
 * command-text fences + worktree guard only); worktreeRetained {session, path, reason} (a terminal run's worktree
 * kept because it holds uncommitted work — cancel included).
 * core#468 (additive): unitDispatched carries \`baseSkill: {name, role, handed} | null\` — the run's
 * role-keyed BASE skill directive (\`role\` is 'creator' | 'evaluator' | 'neutral'), null when the
 * run declares none; the generation it is handed from is the same unit's skillsSnapshotHanded.gen.
 * core#479 (additive, DES-L4 PR-⑥): \`baseSkill.handed: boolean\` — true when the seat's CLI has a
 * per-launch skills lever and the admitted generation holds the skill (the directive names a skill
 * the seat can invoke); false for a lever-less seat, which is told the discipline is NOT loaded.
 * DES-L1 PR-1A (additive): gateEvaluated carries \`evaluatorVerdict: string | null\` — the Evaluator
 * unit's OWN verdict token read from its output (\`'PASS'\` | \`'FAIL'\` | any other token it wrote; PASS
 * is the only pass, every other token denies into the escalation gate); null when the layer did not
 * read the unit (creator/neutral/tool) or the evaluator wrote no \`VERDICT:\` line (then
 * \`denial.source === 'evaluator_verdict'\` and \`denial.reason\` is the contract text).
 * DES-L1 PR-1B (additive): unitReworkAmended carries \`scope: 'cursor' | 'creator' | 'request_changes'\`
 * — which gate arm landed the amendment; for \`request_changes\` the \`ord\` is the rewound creator and
 * \`amendment\` is the rejected review's findings followed by the operator's note.
 * core#467/#469/F-RC2-009 additions (all additive): repoChecksEvaluated carries \`outcome: 'passed' |
 * 'failed' | 'timed_out' | 'not_run'\` (a timed-out floor denies under source 'repo_checks_timeout',
 * never 'repo_checks'), \`floor: 'creator' | 'verify'\`, \`claim: {phrase, check, verdict} | null\` and
 * \`env: {home, tmpdir, locale, network, sandboxLevel, path, passthrough} | null\`; every \`checks[]\`
 * entry carries \`outcome\`, \`boundS\`, \`boundNote\`, \`failureIds\`, \`classification: 'regression' |
 * 'pre_existing_in_sandbox' | 'floor_env_mismatch' | null\` (only a regression denies), \`preExisting\`,
 * \`regressions\` and \`base: {head, cached, run, error} | null\` (the same check run on the run base).
 * core#481/#546/#553 (additive): \`classification\` gains \`'env_cannot_run'\` (every failure carries the
 * nested-sandbox launcher signature on both trees) and \`'flaky_under_load'\` (a head-only set of ≤ 2
 * that passed an isolated re-run) — neither denies; equal failure sets are now
 * \`'pre_existing_in_sandbox'\` (\`'floor_env_mismatch'\` is no longer produced); libtest ids are
 * qualified by binary (\`test t::name [-p crate --lib]\`); every \`checks[]\` entry carries
 * \`envCannotRun: string[]\` and \`reruns: CheckRun[]\` (each re-run's \`boundNote\` carries the host load).
 * core#810 (additive): unitDistributed.pool (UnitPoolSeatingJson | null — a phase's worker pool,
 * one creator plus monitors, with any shortfall disclosed as requested/seated/missing).
 * core#461/#591 (additive): unitDistributed.distinctnessFallback ('creator_seat' |
 * 'same_cli_instance' | null — the evaluator ≠ creator fallback as a field, see
 * UnitDistributedEventJson); gateEscalated.condition
 * gains the class 'dead_seat' (denialSource 'dead_seat'): a worker exited on a dead-seat refusal
 * (signed out / quota / not installed) and no eligible seat remains — the attended run pauses at
 * the escalation gate instead of failing.
 * core#549 (additive): gateEscalated gains \`verdictSummaryTrimmed\` (boolean) — true when the
 * evaluator's output exceeded EVALUATOR_FINDINGS_CAP chars and \`verdictSummary\` is a tail-trim
 * (the full text was too long; the trimmed portion is marked with a leading '…'). WorkUnit
 * gains \`rework_amendment\` (string | absent) — the full findings+note text stored at request_changes
 * so the creator's re-dispatch receives the amendment whole, never capped; unitContextInjected's
 * \`outputBytes\` per item reflects the full amendment byte length.
 * DES-TEAMING-002 T6 (removal): the DES-001 team events unitCheckpoint, monitorAttached,
 * monitorFinding, adviceDelivered and workerAdviceResponse are no longer emitted. Team
 * communication is the \`wicked.team.*\` bus stream (crew relays it as \`teamEvent\` frames).
 * core#416 (no shape change, a new VALUE): repoChecksEvaluated.sandboxLevel — and the same field
 * on \`env\` — can now read \`'none'\`, beside 'sandboxed' | 'network-only' | 'best-effort'. It means
 * the repository's own check scripts RAN with no OS write boundary, on the operator's explicit
 * \`WICKED_REPO_CHECKS_UNSANDBOXED=1\` opt-in (the hosts where none can be armed: Windows, a Linux
 * box without \`bwrap\`). The check results are real; a consumer folding enforcement must read
 * 'none' as UNENFORCED containment, never as a contained pass. 'best-effort' still means the
 * checks did NOT run.
 * seatBenched {session, ord, cli, reason, source} (additive — a new \`type\` value, no existing shape
 * changes): a seat was benched for the run by what its worker or judge said (\`source: 'worker' |
 * 'judge'\`; \`reason\` the persisted bench reason, e.g. 'quota_exhausted (no success in the run)').
 * Emitted once per seat, when the bench is added; a later unit planned on that seat is re-seated
 * before it runs (\`unitReassigned\`). A launcher can keep the seat out of its next launches.
 * \`source: 'silence'\` (additive): the launcher found it silent (\`reassignSilentUnit\`). Such a bench never
 * lifts by itself; \`returnSeat\`, a person's, lifts it: seatBenchLifted then carries \`by\`.
 * TR-W1b (additive): a CREATOR floor's repoChecksEvaluated carries \`changed: {status, path}[]\` —
 * every path the unit changed (its dispatch baseline tree against the tree the checks ran on,
 * repo-relative, \`git diff-tree --name-status\` statuses, any way of editing) — capped at 200, and
 * \`changedTruncated: boolean\`. Both are ABSENT when the tree did not change and on a verify floor.
 * core#1152 / crew#1180 (additive): a VERIFY floor's repoChecksEvaluated carries \`reusedFrom:
 * {phase?, ord, attempt, reused: string[], fresh?: string[], voided?: string}\` when it took checks
 * from the creator floor of the same tree and base: the checks reused, the ones it ran itself, and
 * why the reuse was set aside when it was. ABSENT when nothing was reused.
 * TR-W2 (additive): governanceHookFired carries \`firedPolicies: string[]\` — EVERY rule the hook
 * decision fired (the claim's \`policy_ids\`), whatever the decision, so a fired \`effect: warn\` rule
 * rides an \`allow\` / \`allow_with_conditions\` frame. Always present (\`[]\` when none): its absence
 * means an engine that predates the field.
 * C3 (additive): elicitationCreated carries \`recommended?: number\` — the index into \`options\` of
 * the option the producer of the options recommends (the field's own JSON Schema \`default\`, when
 * it names a delivered option). ABSENT ⇒ nothing is preselected; \`options\`/\`propType\` stay
 * explicit nulls.
 * core#412 (additive — a new \`type\` value): cliUsageUnreported {session, ord, attempt, cli} — an
 * agent unit whose seat reported NO usage for that attempt; emitted where cliUsage would be, so a
 * burn view shows the unit as UNREPORTED, never as $0.
 * core#554 (additive): every unitContextInjected.priorUnits[] item carries \`deliveredBytes\`
 * (the size the worker received, after the carriers' shared prior-context clip) and \`clipped\`
 * (boolean). \`outputBytes\` stays the pre-clip size; a clipped operator note now says so.
 * core#651 (a new VALUE): unitReworkAmended.scope can read \`'floor_auto_retry'\` — the one automatic
 * round a creator gets when its own repo-checks floor ran and failed (the failing tails are the
 * amendment); WorkUnit gains \`floor_auto_retries\` (number, absent while 0).
 * core#686 (additive): WorkUnit gains \`instructions\` (the phase's authored card, absent when
 * none), \`amendments\` (approved intent-amendment texts, absent when empty) and
 * \`structured_description\` (true on units planned with those fields; absent on older records,
 * which a reader re-parses from \`description\` as legacy).
 * core#591 (additive): unitReassigned carries \`distinctnessFallback\` ('creator_seat' |
 * 'same_cli_instance' | null), as unitDistributed does — the new seat is another INSTANCE of (or
 * the very seat of) the CLI that created the work the unit depends on.
 * core#759 (additive): an awaitingHuman with \`gateKind: 'team_dispute'\` carries
 * \`choices: ['approve', 'request_changes', 'reject']\` and \`recommended: 1\` (send the finding
 * back). Every other gate kind carries NEITHER key (absent, never null), except a
 * \`consent\` gate with a dry-run plan (core#820, below).
 * core#759 follow-up (additive): that team_dispute awaitingHuman also carries \`findingIds\`
 * (the unresolved HIGH finding ids the dispute is about, as \`gate.opened\` names them); absent
 * for every other gate kind.
 * core#820 (additive): an awaitingHuman with \`gateKind: 'consent'\` whose gated unit depends on a
 * dry-run plan carries \`choices\` (\`'consent:<id>'\` per plan choice, then \`'reject'\`), \`recommended\`
 * (the default, program-owned choice), \`choiceLabels\` and \`writeTargets\` (both keyed by choice
 * token; each target \`{path, what, cli?, operatorOwned}\`, \`reject\` → \`[]\`), \`writePlanOrd\` and,
 * when the plan names any, \`writeTargetsSkipped\` (\`{cli, why}[]\`) and \`consentAsks\`
 * (\`{editor, permission, why}[]\`). Each is present only when the plan names any; \`consentAsks\`
 * describes what each editor in the pack asks to do, for the person's information. The grants
 * are given later in Plugins. With no plan it carries only
 * \`writeTargetsMissing\` (why nothing is listed). Answer with \`action: 'consent:<id>'\`, approve
 * (= the default) or reject.
 * core#1808 (additive): every awaitingHuman carries \`gateSeq\` (a number): which opening of a gate
 * this is, one more than any gate of the run opened before. Send it back as \`confirmGate\`'s
 * \`expectGateSeq\`: an answer for an earlier opening is refused \`gate_changed:\`, even at the same ord.
 * core#762 / core#418 (additive, new events): \`acpTurnSettled\` {session, ord, attempt, cliKey,
 * quietSecs, outputBytes} — the bridge sent no stopReason for quietSecs after the worker's final
 * message with no tool call open, so the ENGINE ended the turn and kept its output as the
 * attempt's result (a watchdog seeing it does not reassign; WICKED_ACP_SETTLE_SECS, default 600,
 * 0 = off). \`acpProcessRestarted\` {session, ord, attempt, cliKey, reason, ms} — the session that
 * opened replaces one the engine closed itself (reason \`posture_switch\` |
 * \`fenced_unit_quiesced\` | \`turn_settled\`); ms is the cold-start cost.
 * core#850 (additive; EX-01..EX-05): sessionStarted carries \`assurance: {mode: 'full' | 'reduced',
 * required: string[]}\` — the run's contract (\`required\` ⊆ \`distinct_evaluator\`, \`judge\`,
 * \`qe_acceptance\`; a workflow's \`required_instruments\`, else the first two; \`reduced\` only when
 * the launch set \`reducedAssurance\`, and it waives only the first two). gateEvaluated and
 * deliverLiftEvaluated carry \`assurance: {mode, required, ran: string[], skipped: {instrument,
 * reason, detail: string | null}[], creator, evaluator, judge, tree: string | null, attempt}\` —
 * instruments \`pinned_validator\` | \`repo_checks\` | \`judge\` | \`evaluator_pass\` |
 * \`distinct_evaluator\`, reasons \`reduced_assurance\` | \`no_distinct_seat\` | \`no_boundary\` |
 * \`error\` | \`not_applicable\`; the delivery receipt aggregates every gate of the run. A gate whose required judge was
 * skipped now denies under \`judge_unavailable\`; an evaluator pass that errored denies under
 * \`denial.source === 'evaluator_error'\`.
 * QE acceptance (additive, operator ruling 2026-10-10): a run whose contract requires
 * \`qe_acceptance\` carries its decision as \`assurance.qe: {status: 'required' | 'waived' |
 * 'skipped', basis: 'plan' | 'operator' | 'diff' | 'preset', score: number | null, threshold, reason,
 * reasons: string[], ord: number | null, tree: string | null}\` on sessionStarted and on every
 * gateEvaluated / deliverLiftEvaluated receipt; a waived or skipped one is also a \`skipped[]\`
 * entry (reason \`qe_waived_by_score\` | \`qe_skipped_by_operator\`, detail = the words). New event
 * \`qeAcceptanceDecided\` {session, ord, qe}: the run's QE unit scored its diff (waived only when
 * every dimension is in its lowest band, score <= threshold), or a creator after a waiver revoked it.
 * Apps (additive, DES-APPS-001 K0): an Apps run's contract carries \`assurance.apps: {preset:
 * 'apps-turn' | 'apps-publish'}\` (absent on every other run); an apps-publish's QE decision has
 * \`basis: 'preset'\` (forced by the preset: never re-scored, never skipped).
 * Operator recheck (additive, new event): \`floorRecheck\` {session, ord, attempt, reason, tree,
 * previousOutcome, outcome, passed} — an operator retry (a plain approve at an escalated unit's
 * gate) re-ran the unit's failed floor once on the SAME tree its last floor judged; it follows the
 * fresh repoChecksEvaluated, \`reason\` is \`'operator retry'\`.
 * DES-FLOOR-V2 (additive; see {@link RepoChecksEvaluatedEventJson}): every repoChecksEvaluated
 * \`checks[]\` entry carries \`decision\` — the floor's machine-readable outcome (\`pass\` |
 * \`pass_excluded\` | \`new_failure\` | \`base_red_unseparated\` | \`flaky_twice\` | \`timed_out\` |
 * \`could_not_run\`), decided by exit codes and the base's own inventory, never by head text;
 * \`classification\` gains \`'base_red_unseparated'\` (denies) and no longer produces
 * \`'env_cannot_run'\` / \`'unclassified_red_base'\`; \`envCannotRun\` is always \`[]\`; libtest ids
 * lose their \`[<target>]\` qualifier and \`preExisting\` holds the runner-native names excluded.
 * (core#1038) Stale gate answers emit \`gateAnswerRefused\` once: {session, ord,
 * expectedOrd, expectedPlanRev, reason, by}. The error reason starts \`gate_changed:\`;
 * ord is the currently open row's ord (null if no row is open), and omitted expectations
 * serialize as null. The refusal changes no gate, unit or power-run accounting.
 * Judge re-run (additive, new event): \`judgeRerunRequested\` {session, ord, attempt, fromAttempt,
 * seats, previousReason, by, skips} — the operator requested \`rejudge\` or a rule re-check:
 * attempt \`attempt\` re-reads attempt \`fromAttempt\`'s captured output with a judge drawn
 * from \`seats\`; the seat does not run again. \`skips\` is [] when none were given; each skip
 * carries ruleId, reason, by, evidenceKey and instruction (null for a plain skip).
 * core#2053 (additive; see {@link UnitReassignedEventJson}, {@link SupersededWorkerExitedEventJson}):
 * unitReassigned carries \`supersededAttempt\` (number | null) — the attempt of the running worker
 * the reassign cancelled without waiting for it, \`null\` when none was out (a re-seat at a gate
 * or before the unit ran, or a reassign before the unit was running). New event
 * \`supersededWorkerExited\` {session, ord, attempt}: that worker is gone (its result reached the
 * engine, its seat process group reaped), except what the reap does not reach (see
 * {@link SupersededWorkerExitedEventJson}). Once per reassign, possibly after the run's terminal
 * frame; never for a worker that does not return or one superseded before a daemon restart.
 * \`unitReviewStarted\` {session, ord, attempt, reviewer}: the executor returned and the
 * engine is starting isolated QE. The attempt stays active until the review and gate fold settle.
 */
export interface CoreEventJson {
  type: string
  session?: string
  ord?: number
  [k: string]: unknown
}

/**
 * The \`unitDistributed\` event — a CLI was assigned to a unit — as delivered to the
 * {@link Core.subscribe} callback: the shape to read a parsed {@link CoreEventJson} as once
 * \`type === 'unitDistributed'\`. Every field is emitted unconditionally; the engine's \`Option\`
 * fields arrive as \`null\`, never absent. Pinned against wicked-core's \`event_to_json\` by the
 * binding's own tests (\`cargo test\` in this crate) and asserted at compile time by
 * \`types-test/\` (\`npm run typecheck\`).
 */
export interface UnitDistributedEventJson extends CoreEventJson {
  type: 'unitDistributed'
  session: string
  ord: number
  /** The roster key of the assigned seat. */
  cli: string
  /** How the seat was chosen: \`'teamed'\` — the deterministic pick, no council (core#590 S5,
   * what every seated unit gets now) — an evaluator ≠ creator reassignment, or a deterministic
   * tool execution. \`'council'\` and \`'degraded'\` are no longer emitted by a new run; they stay
   * in the set because a recorded run's replayed frames carry them. */
  routingMethod: 'council' | 'degraded' | 'evaluator_distinct' | 'tool' | 'teamed'
  agreementPct: number | null
  returned: number | null
  /** Seats convened for the council that produced this assignment (\`null\` = unknown). */
  seated: number | null
  dissent: number | null
  degradedReason: string | null
  /**
   * WHY the candidate seats were narrowed BEFORE the council voted (core#401): the unit's skill
   * (or a transitive mandate) is \`portable: false\` in the handed skills snapshot — or the root is
   * the Claude-only live-cache fallback — so only a claude seat could be handed it, and the
   * council chose among those. \`null\` when every roster seat was a candidate. Additive:
   * \`routingMethod\` and its fields read exactly as before.
   */
  seatConstraint: string | null
  /**
   * (core#461, core#591) The evaluator ≠ creator DISCLOSURE as a field. \`null\` when there is
   * nothing to disclose. Two values:
   *
   * - \`'creator_seat'\` — a review/test unit STAYS on a seat that built what it checks because no
   *   eligible seat distinct from the builders admits it.
   * - \`'same_cli_instance'\` — the unit IS on a seat distinct from every builder seat, but that
   *   seat runs the SAME cli as a builder (\`claude#2\` grading \`claude#1\`: two seat INSTANCES of
   *   one cli). Instance distinctness removes the creator's CONTEXT, not the model's blind spots
   *   — same weights, same failure modes. Read it as a model-distinct evaluator and you are
   *   accepting a degraded gate, so it is on the wire. \`'creator_seat'\` dominates when both
   *   would apply.
   *
   * The paragraph below is about \`'creator_seat'\` only. The roster is always BENCH-FREE when it
   * is set (core#560/#567): a bench that leaves a review/test unit no distinct seat REFUSES the
   * plan instead, so that case never reaches the wire. Three shapes set it — a one-seat roster; a
   * roster whose every seat was assigned a Build/Recon unit; and one whose only non-builder seats
   * the unit's skills refuse. \`degradedReason\` does NOT name either value: the field is the
   * disclosure. The seat the unit stays on is therefore always a still-eligible one. Additive.
   */
  distinctnessFallback: 'creator_seat' | 'same_cli_instance' | null
  /**
   * (core#810) How the unit's worker POOL was filled — one creator plus \`requested − 1\` monitors
   * from DISTINCT signed-in seat instances (never the creator's own, never the run's PA).
   * \`null\` for a pool of 1 (the default) and a tool unit. A pool larger than what is signed in
   * is seated SHORT and disclosed — never refused: \`seated < requested\`, \`missing\` names the
   * configured instances that are not signed in, \`shortfall\` says why. Monitors watch an
   * attempt only on a team run; any other unit reports \`seated: 1\` with the reason. Additive.
   */
  pool: UnitPoolSeatingJson | null
}

/** (core#810) {@link UnitDistributedEventJson.pool}: a unit's worker-pool fill. */
export interface UnitPoolSeatingJson {
  /** The phase's \`pool\` (after any plan step lowered it). */
  requested: number
  /** Seats filled: the creator plus \`monitors.length\`. */
  seated: number
  /** The monitor seat instances, in the order the team supervisor summons them. */
  monitors: string[]
  /** Configured instances that could have filled the shortfall but are not signed in. */
  missing: string[]
  /** Why \`seated < requested\`; \`null\` when the pool was filled. */
  shortfall: string | null
}

/**
 * One entry of the JSON array {@link Core.runEvents} resolves: the \`/ws\` frame ({@link CoreEventJson})
 * plus the durable log's envelope. Ordering contract (wicked-core#408): \`seq\` is strictly increasing
 * within a run for the run's WHOLE life — across daemon restarts, not just within one process — so
 * the array is in emission order and its last entry is the run's latest event. \`ts\` is capture time
 * (epoch millis) and may repeat within a burst; never order by it. The first entry a restarted
 * engine records for a run carries \`daemonRestarted: true\` (absent everywhere else), marking the
 * boundary for consumers that keep per-run state across the gap. All three are envelope-only: the
 * live \`/ws\` frame carries none of them. An entry may instead be an {@link EventLogGapJson}: records
 * the log lost (wicked-core#2051).
 */
export interface RecordedEventJson extends CoreEventJson {
  /** Capture-time epoch millis. May repeat within a burst — not an order. */
  ts: number
  /**
   * Strictly increasing within the run, across daemon restarts. NOT the per-terminal \`seq\` of
   * \`terminalOutput\` frames — those are streaming chunks and are never recorded.
   */
  seq: number
  /** Present, and \`true\`, only on the first entry a restarted engine recorded for this run. */
  daemonRestarted?: true
}

/**
 * (wicked-core#2051) An entry of {@link Core.runEvents} that stands for records the log LOST (the file
 * could not be opened or written) — the history around it is not complete.
 * It keeps the {@link RecordedEventJson} envelope contract: \`seq\` and \`ts\` are the last lost
 * record's (allocated, never written), and a gap is returned only once the log holds it, so its \`seq\`
 * is durable and never reused. \`seq\` stays strictly increasing, with one disclosed edge: a write
 * that fails after all but its final newline landed keeps that record AND counts it in the next gap,
 * so the two share a \`seq\` (an over-report). Not a \`/ws\` frame. A read the engine cannot vouch for
 * (the writer did not drain in time, the log exists but cannot be read, or lost records the log does
 * not mark yet) rejects instead.
 */
export interface EventLogGapJson {
  type: 'eventLogGap'
  /** The run. */
  session: string
  reason: 'writeFailed'
  /** How many records this gap stands for. */
  dropped: number
  ts: number
  seq: number
}

/**
 * (wicked-core#2051) One entry of the array {@link Core.runEvents} resolves: a recorded event, or a gap
 * standing for records the log lost. Both carry \`seq\` and \`ts\`, so a \`seq\` cursor and "the tail is
 * the latest" hold over the whole array. \`RecordedEventJson\`'s \`type\` is a plain string, so a check on
 * \`type === 'eventLogGap'\` does not narrow: read the entry as \`EventLogGapJson\` after it.
 */
export type RecordedHistoryEntryJson = RecordedEventJson | EventLogGapJson

/**
 * The \`unitReassigned\` event — a unit was stopped and re-dispatched (or, at a gate, re-seated) —
 * as delivered to the {@link Core.subscribe} callback once \`type === 'unitReassigned'\`. Every field
 * is emitted unconditionally; the engine's \`Option\` fields arrive as \`null\`. Pinned against
 * wicked-core's \`event_to_json\` by the binding's own tests and asserted at compile time by
 * \`types-test/\`.
 */
export interface UnitReassignedEventJson extends CoreEventJson {
  type: 'unitReassigned'
  session: string
  ord: number
  /** The attempt the unit runs next (unchanged by a re-seat at a gate). */
  attempt: number
  previousCli: string
  /** \`null\` ⇒ re-routed: the engine picks the seat. */
  newCli: string | null
  previousAttemptReaped: boolean
  distinctnessFallback: 'creator_seat' | 'same_cli_instance' | null
  /**
   * (wicked-core#2053) The attempt of the worker this reassign superseded: cancelled, never waited
   * for, so it may still write to the run's worktree until a {@link SupersededWorkerExitedEventJson}
   * with this \`ord\` and \`attempt\` arrives. \`null\` when no worker was out on the unit.
   */
  supersededAttempt: number | null
}

/**
 * (wicked-core#2053) A worker superseded by a reassign is gone: its result reached the engine (a
 * worker posts it only after its run returned, its seat process group reaped and a pod's write-back
 * done). After this frame nothing that worker ran writes to the worktree, except what its reap does
 * not reach: a descendant that left the seat's process group (\`setsid\`), a grandchild on a
 * Windows host, a process the kernel could not end within the reap's bound (an uninterruptible call
 * it finishes), and the PTY session carrier's terminal. Once per reassign, when the last worker out
 * on that unit and attempt has returned; it can come after the run's terminal frame. Never emitted
 * for a worker that does not return, nor for one superseded before a daemon restart: a reader that
 * needs the worker gone treats a missing frame as "not known gone".
 */
export interface SupersededWorkerExitedEventJson extends CoreEventJson {
  type: 'supersededWorkerExited'
  session: string
  ord: number
  /** The superseded attempt: \`unitReassigned.supersededAttempt\`. */
  attempt: number
}

/**
 * The \`repoChecksEvaluated\` event — the engine ran the repository's own checks for a unit — as
 * delivered to the {@link Core.subscribe} callback once \`type === 'repoChecksEvaluated'\`. Only the
 * fields a consumer keys on are typed here; the rest of the frame is documented on
 * {@link CoreEventJson}. Pinned against wicked-core's \`event_to_json\` by the binding's own tests.
 */
export interface RepoChecksEvaluatedEventJson extends CoreEventJson {
  type: 'repoChecksEvaluated'
  session: string
  ord: number
  attempt: number
  /** \`false\` ⇒ the unit is denied. */
  passed: boolean
  outcome: 'passed' | 'failed' | 'timed_out' | 'not_run'
  floor: 'creator' | 'verify'
  checks: RepoCheckRunJson[]
  skipped: string[]
}

/** (core#1198) What a run limited to a failing set ran. */
export interface RepoCheckScopeJson {
  by: 'file' | 'name'
  ids: string[]
}

/** One check the floor ran ({@link RepoChecksEvaluatedEventJson.checks}). */
export interface RepoCheckRunJson {
  name: string
  argv: string[]
  source: string
  exitCode: number | null
  timedOut: boolean
  spawnError: string | null
  durationMs: number
  /** The effective bound in seconds (base × host-load factor) and how it was derived. */
  boundS: number
  boundNote: string | null
  /** The same check on the run base, when the floor ran (or cached) it. */
  base: { head: string; cached: boolean; run: RepoCheckRunJson | null; error: string | null } | null
  /** How this run itself ended — NOT the floor's decision (see \`decision\`). */
  outcome: 'passed' | 'failed' | 'timed_out' | 'could_not_run'
  /** The compatible token of \`decision\` for older readers (\`'pre_existing_in_sandbox'\` and
   * \`'flaky_under_load'\` do not deny). */
  classification: string | null
  /** The 4 KB display tails; the whole streams are behind \`decision.logRefs\`. */
  stdoutTail: string
  stderrTail: string
  /** The runner-native names the head's excluded run deselected. */
  preExisting: string[]
  /** Head failure ids — an annotation; never what decided. With a retry block (\`WICKED-RETRY\`) the
   *  final pass's only (core#1172). */
  failureIds: string[]
  /** Failure ids the check's own retry cleared — flaky (passed on retry), not the change's (core#1172). */
  flakyIds: string[]
  /** (core#1198) Set on a run of a failing set only (a scoped retry or base run): \`by\` is \`'file'\` or
   *  \`'name'\`, \`ids\` the files or test names it ran. \`null\`: the check as declared. */
  scope: RepoCheckScopeJson | null
  /** (core#1198) The engine's retry of this failed check, with its own duration, so a timeline can place
   *  it; \`null\` when the engine did not retry it. */
  retry: {
    durationMs: number
    exitCode: number | null
    timedOut: boolean
    failureIds: string[]
    scope: RepoCheckScopeJson | null
    /** Why it ran the whole check although the repo declares a \`rerun\`. */
    wholeBecause: string | null
  } | null
  /** (core#1198) The repo declares that the check retries its own failures: the engine did not retry it. */
  selfRetry: boolean
  /** (core#1186, additive) The check's directory when its failure ids were shown to be the whole,
   *  file-qualified account of its failures (a \`rerun … by: "file"\` check whose runner's count matches
   *  its ids, no error outside a test, under the id cap); \`null\` otherwise. */
  failuresCompleteIn: string | null
  regressions: string[]
  /** DEPRECATED: always \`[]\`. */
  envCannotRun: string[]
  /** The further runs: the excluded run, then the identical retry. */
  reruns: RepoCheckRunJson[]
  /** The floor's decision; \`null\` on a nested run (a re-run, a base run). */
  decision: FloorCheckDecisionJson | null
  /** (core#1187) What the engine selected for a cargo workspace test at the creator floor, and
   * why; null for every other check. */
  selection: FloorTestSelectionJson | null
  /** (power-speed-2) Present only on a check this floor did NOT run: a verify floor reused the creator
   * floor's result of the same tree and base, so \`durationMs\`, the exit and the retries are that floor's.
   * \`phase\` is null when the creator unit's phase is unknown. */
  reusedFrom?: { phase: string | null; ord: number; attempt: number }
  /** (core#1208) Present only on a hand-off round's creator check that ran just the tests the
   * round's change reaches: the earlier round's floor of the same unit whose pass stands for the
   * rest of the check (\`fromTree\`, \`ord\`, \`attempt\`; \`phase\` null when unknown), and the files
   * changed since it (the first 20 in \`changed\`; \`changedCount\` is whole). */
  delta?: {
    fromTree: string
    phase: string | null
    ord: number
    attempt: number
    changed: string[]
    changedCount: number
  }
}

/** (core#1187) The engine's affected-set selection for one cargo workspace test check. */
export interface FloorTestSelectionJson {
  /** 'affected': the subset ran first and its pass decides; 'full': the check ran as declared. */
  mode: 'affected' | 'full'
  /** How the subset was reached, or what made the full suite run. */
  reason: string
  packages: string[]
  /** One line per invocation, e.g. 'wicked-core --lib (12 tests)'. */
  targets: string[]
  /** The first 100 lib tests selected by name; testCount is whole. */
  tests: string[]
  testCount: number
  changedSymbols: number
  reachedSymbols: number
}

/**
 * (DES-FLOOR-V2) The floor's machine-readable decision on one check. Trusted inputs only: the base
 * tree, the base's own inventory (its TOC) and the exit codes of the processes the floor launched.
 * Only \`pass\` and \`pass_excluded\` pass.
 */
export interface FloorCheckDecisionJson {
  outcome:
    | 'pass'
    | 'pass_excluded'
    | 'new_failure'
    | 'base_red_unseparated'
    | 'flaky_twice'
    | 'timed_out'
    | 'could_not_run'
  /** The base commit compared against, when the base ran or was read from the run's cache. */
  baseSha: string | null
  /** The base's failing tests its own inventory lists verbatim. */
  baseFailing: string[]
  /** The names actually deselected on the head's excluded run. */
  excluded: string[]
  /** Every stream of every process the decision ran, by hash. */
  logRefs: FloorLogRefJson[]
  /** The deciding run failed on an oversubscribed host and passed its identical retry. */
  flaky: boolean
  /** In words: what was excluded, why a base red could not be separated. */
  reason: string | null
  /** (DES-BUILD-GUIDE) The base's build guide for this check; \`null\` on a record from before it. */
  guide: FloorGuideStatusJson | null
}

/** (DES-BUILD-GUIDE) The base tree's \`.wicked/build-guide.json\` for one check: whether it has a check
 * with this argv and cwd, whether its pieces may be relied on for this head, and why not. */
export interface FloorGuideStatusJson {
  present: boolean
  usable: boolean
  reason: string | null
}

/** One stored stream ({@link FloorCheckDecisionJson.logRefs}): its blob is named by its sha256 in the
 * run's log store, so any range of it verifies against this hash. */
export interface FloorLogRefJson {
  attempt:
    | 'head'
    | 'base'
    | 'toc-base'
    | 'toc-head'
    | 'toc-excluded'
    | 'results-head'
    | 'alone-base'
    | 'excluded'
    | 'retry'
    | 'results'
  stream: 'stdout' | 'stderr' | 'file'
  sha256: string
  bytes: number
  /** The process wrote past the per-stream cap, or held its pipe open: the blob is a prefix. */
  truncated: boolean
}
${END}
`

if (!existsSync(dtsPath)) {
  console.error(`[finalize-dts] ${dtsPath} not found — did \`napi build\` run and emit the type defs?`)
  process.exit(1)
}

// LF throughout: a checkout with `core.autocrlf` (the Windows CI runner) hands us CRLF, and the
// block we append is LF — normalizing first keeps the committed file single-EOL and byte-identical
// across OSes (the binding's lockstep test compares this file's block to the script's on every OS).
let dts = readFileSync(dtsPath, 'utf8').replace(/\r\n/g, '\n')

// Strip any previously-appended block so reruns are idempotent.
const beginIdx = dts.indexOf(BEGIN)
if (beginIdx !== -1) {
  const endIdx = dts.indexOf(END, beginIdx)
  if (endIdx !== -1) {
    dts = dts.slice(0, beginIdx) + dts.slice(endIdx + END.length)
  } else {
    dts = dts.slice(0, beginIdx)
  }
}

dts = dts.replace(/\s*$/, '\n') + '\n' + HAND_AUTHORED
writeFileSync(dtsPath, dts, 'utf8')
console.log('[finalize-dts] appended CoreEventJson to index.d.ts')
