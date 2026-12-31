//! The Law 1 EXECUTION-MEDIATION SEAM (DES-EXEC-001 §2.3, §5) — the one edge that must decouple: the
//! reducer (actor) no longer calls execution directly, it PUBLISHES `wicked.task.dispatched`; a
//! `cli-runner` SUBSCRIBER consumes it, runs the unit's work OFF the actor via the *same* [`StepRunner`]
//! seam, and PUBLISHES `wicked.task.completed` back; the actor consumes that and folds it into the SAME
//! `apply_step_result` it already runs. This makes "the actor no longer calls execution directly" REAL
//! for the execution seam (Law 1 already held for the launch trigger — `run.requested` → `LaunchRun`).
//!
//! ## Opt-in — the default in-process path is byte-for-byte untouched
//! The whole seam is gated on [`is_exec_enabled`] (set from `WICKED_BUS_EXEC` + `WICKED_BUS_DB`, or the
//! explicit `Core::spawn_with_engine_exec` test entry). When OFF (the default), [`dispatch_unit`] spawns
//! the in-process worker exactly as before and NONE of this module runs. When ON, `dispatch_unit`
//! publishes `task.dispatched` instead of spawning, and two dedicated OFF-ACTOR threads carry the work.
//!
//! ## Actor-safety (the load-bearing invariant — same posture as the launch bridge)
//!  * The `cli-runner` subscriber and the `task.completed` poller each run on their OWN `std::thread`
//!    and use the process-wide shared bus handle ([`BusDb::shared`], one connection per bus file per
//!    process; the bus is a different file from the estate store the actor owns — no writer-lock
//!    contention). They are actor-safe because they run off the actor thread. Neither holds a store
//!    handle: the `cli-runner` reads only the dispatched event + publishes the result; the actor stays
//!    the ONLY writer.
//!  * The actor reaches nothing here by a blocking poll. It only *publishes* `task.dispatched`, a single
//!    bounded local INSERT (`BusDb::emit_bounded`) through a clone of that shared handle held
//!    actor-thread-locally — opened by a bus thread, never by the actor — the reducer's publish
//!    role (§2.3), analogous to the actor's own store writes, never an unbounded poll or a CLI call.
//!  * The `task.completed` poller reaches the actor ONLY by sending `Command::ApplyStepResult` over a
//!    `Sender<Command>` clone — the exact `self_tx` write-back the in-process worker already uses.
//!
//! ## Idempotency (exactly-once *effect* over at-least-once delivery)
//!  * `task.dispatched` and `task.completed` carry a DETERMINISTIC idempotency key per
//!    `(run_id, unit_ix, attempt)`, so a re-emit dedups to one physical row (the bus's UNIQUE key).
//!  * The `cli-runner` dedups on that key in-process (never runs the same task twice within a run) and,
//!    across process restarts, a re-run publishes the SAME-keyed completed row (harmless dedup).
//!  * The actor's `apply_step_result` guard applies a `task.completed` only when its `(unit_ix, attempt)`
//!    is the CURRENT one (`unit_ix == cursor` AND `attempt == session.attempt`) and the unit isn't
//!    `Done` — a redelivered or SUPERSEDED-attempt result is a no-op (`Stale`), exactly-once apply.
//!
//! ## Durability across a crash/restart (the LOST-ON-CRASH fix)
//! Both consumers persist a DURABLE cursor in the bus db's `core_exec_cursors` table
//! ([`BusDb::save_cursor`]), advanced ONLY AFTER an event is handled+acked. On start each consumer
//! RESUMES from its persisted cursor and falls back to the bus tail only on a true first run (no
//! persisted cursor). So a `task.dispatched` that arrived before a crash but was never handled is
//! re-polled and run on the next start rather than skipped forever. Complementarily, on actor bootstrap
//! in ARMED mode any session left `Executing` is RE-DRIVEN (its cursor unit re-dispatched under a bumped
//! attempt) so a dispatch lost across the restart recovers. Earlier revisions of this module claimed a
//! cross-restart re-run the code did not actually provide (seam finding #9); it now does.
//!
//! ## Live output under exec-mediation (parity gap #11 — now bridged in-process)
//!  * The `cli-runner` runs IN-PROCESS with the actor (spawned by `actor::run` on its own thread,
//!    holding no store handle). So it reaches the actor's SINGLE emit point via the exact `self_tx`
//!    write-back the in-process worker uses: each incremental output chunk becomes a
//!    `Command::CliOutputDelta` the actor fans out as `CoreEvent::CliOutputDelta`. The studio's live
//!    pane therefore ticks under exec-mediation with BYTE-IDENTICAL incremental streaming to the
//!    in-process path (same `run_unit_streaming` sink).
//!  * HONEST LIMIT: the delta stream does NOT ride the bus. Execution MEDIATION is over the bus
//!    (`task.dispatched` → run → `task.completed`); the live-output deltas are an in-process UX
//!    side-channel over the command channel. This is correct precisely because the `cli-runner` is
//!    co-process with the actor here. If the `cli-runner` were ever moved to a SEPARATE process, live
//!    output would need the optional §2.2 `wicked.crew.task.delta` bus event instead (the command channel
//!    would no longer reach the actor). The FINAL output + verdict already ride the bus and are
//!    identical on both paths.
//!  * TTL (#10): a `task.dispatched`/`task.completed` event is subject to the bus's 72h `expires_at`
//!    TTL. A consumer offline past the TTL would find the event swept before it polls — an unconsumed
//!    task event can be dropped. The restart re-drive (above) is the recovery for a lost dispatch; a
//!    lost completed is recovered the same way (the re-driven unit re-runs and re-publishes).

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::acp_runner::ElicitationMaps;
use crate::bus::{deterministic_key, BusDb, BusEmit, CORE_DOMAIN};
use crate::command::Command;
use crate::scope::EntityMode;
use crate::validator::JudgeDecision;
use crate::workflow::{DeltaSink, StepInput, StepOutput, StepRunner, StepStatus};
use wicked_apps_core::HardenedCommand;

/// The event the reducer publishes and the `cli-runner` consumes (filtered).
pub const TASK_DISPATCHED: &str = "wicked.crew.task.dispatched";
/// The event the `cli-runner` publishes and the reducer consumes.
pub const TASK_COMPLETED: &str = "wicked.crew.task.completed";

/// Gate evaluation events — wicked-core publishes a request; the governed evaluator daemon responds.
/// When exec mediation is armed for the unit ([`gate_eval_bus_db`]),
/// `run_unit_and_judge_with_roster` publishes one of these instead of
/// spawning a raw `claude -p` subprocess, and blocks (up to [`GATE_EVAL_TIMEOUT`]) for the response.
/// The daemon runs under its OWN governed session (no `--dangerously-skip-permissions`).
pub const GATE_EVAL_REQUESTED: &str = "wicked.gate.eval.requested";
pub const GATE_EVAL_RESPONDED: &str = "wicked.gate.eval.responded";

/// The bus db the gate judge publishes its evaluation request to, or `None` for the inline judge.
///
/// DES-TEAMING-002 T0: the bus judge belongs to EXEC MEDIATION, so it is used ONLY over a bus exec
/// mediation actually ARMED for this unit — `exec_bus`, passed by the caller: the cli-runner's own
/// bus, or the actor's armed publisher's when a publish fell back in-process. Never process env:
/// `WICKED_BUS_DB` alone is only the bus handoff (crew sets it on every boot), and `WICKED_BUS_EXEC`
/// with a bus exec could not initialise leaves exec UNARMED — re-reading env there would send the
/// in-process worker's judge to a bus that is not there and DENY on the infrastructure failure. The
/// bus round-trip has no in-product responder except under exec (`scripts/gate_eval_daemon.py`),
/// and denies after [`GATE_EVAL_TIMEOUT`].
fn gate_eval_bus_db(exec_bus: Option<&str>) -> Option<String> {
    exec_bus.filter(|p| !p.is_empty()).map(str::to_string)
}

/// Wall-clock budget for the bus-mediated gate evaluator. On timeout the gate falls back to
/// deterministic-only (no agent verdict), so `combine_verdict(det_pass, None)` decides.
const GATE_EVAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);

/// Payload published to the bus when the gate needs an agent verdict.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct GateEvalRequest {
    /// (core#1540) Deterministic per attempt and admitted rotation, including monitor retries.
    eval_id: String,
    criterion: String,
    work: String,
    run_id: String,
    unit_ix: usize,
    attempt: u32,
    /// The CLI key that AUTHORED the work being evaluated (from `unit.assigned_cli`).
    /// The governed evaluator daemon MUST exclude this seat from its selection so the author
    /// cannot self-grade — this is the bus-path equivalent of the inline path's
    /// `let excluded = [DETERMINISTIC_VALIDATOR_SEAT, work_author]` guard (cli_runner.rs ~499).
    /// Core never publishes a request without it (core#625: a unit with no work author is a DENY
    /// before any request); `None` only arrives from an older producer, and the daemon then
    /// applies maximum exclusion (judges nothing, fail-closed).
    #[serde(default)]
    work_author: Option<String>,
    /// (DES-TEAMING-001 §6.2, T5) The team monitors that authored or corroborated a finding in
    /// the unit's ledger — computed from the ledger, never supplied. The daemon MUST select no
    /// seat whose instance or cli key is here or is `work_author`. Always serialized (`[]` for
    /// an un-teamed unit), so an old payload reads as `[]`.
    #[serde(default)]
    excluded_seats: Vec<String>,
    /// (core#1057) The admitted rotation, including roster and bench exclusions.
    #[serde(default)]
    eligible_seats: Vec<String>,
}

/// Payload the governed evaluator daemon publishes back.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct GateEvalResponse {
    eval_id: String,
    pass: bool,
    reasoning: String,
    /// (T5) The seat that judged. Required to PROVE monitor exclusion when `excluded_seats` was
    /// non-empty; `None` from an older daemon.
    #[serde(default)]
    judge_cli: Option<String>,
}

/// The fail-closed DENY a bus judge gets when it cannot prove it excluded the team's monitors.
pub(crate) const MONITOR_EXCLUSION_DENY: &str =
    "gate eval bus-path DENY (fail-closed): evaluator did not prove monitor exclusion";

/// (core#625) The DENY for a pinned unit with no work author: evaluator≠creator cannot be proven,
/// so no request is published at all.
pub(crate) const WORK_AUTHOR_UNKNOWN_DENY: &str =
    "gate eval bus-path DENY (fail-closed): the work author is unknown, so evaluator≠creator \
     cannot be proven";

/// (core#625) The DENY for a response that names no judge seat: exclusion cannot be verified.
pub(crate) const JUDGE_UNNAMED_DENY: &str =
    "gate eval bus-path DENY (fail-closed): evaluator did not name its judge seat";

/// (core#625) The DENY for a response judged by the work author (instance or cli key).
pub(crate) const CREATOR_JUDGE_DENY: &str =
    "gate eval bus-path DENY (fail-closed): the evaluator judged as the work author";

/// (core#1057) The responder must use the rotation core admitted.
pub(crate) const JUDGE_INELIGIBLE_DENY: &str =
    "gate eval bus-path DENY (fail-closed): evaluator judge is outside eligible_seats";

/// The `wicked.task.dispatched` payload. Carries what the `cli-runner` needs to reconstruct the
/// [`StepInput`] the in-process worker would have run — so it reuses the same [`StepRunner`] with
/// no store handle and no duplicated execution logic. `agent_review_target` is the creator's COLD output
/// the actor resolved on-thread (seam finding #8) so the evaluator judges the right artifact off-actor.
///
/// SECURITY (seam finding #7): the unit's APPROVED deterministic validator's shell SCRIPT is NOT
/// serialized here. The `cli-runner` needs only the validator's CRITERION (for the LLM agent judge),
/// never the script — the deterministic script is re-verified at the GATE on the ACTOR, from the unit
/// the actor reads out of its OWN store. [`strip_validator_script`] blanks the script before the unit
/// rides the bus; `validator_pin` carries the content-address of the approved validator for provenance
/// (a re-load-by-pin handle should the cli-runner ever need the full script, which today it does not).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct DispatchedTask {
    run_id: String,
    unit_ix: usize,
    attempt: u32,
    workflow_id: String,
    entity_mode: EntityMode,
    /// The run's worktree (the wrapped-CLI runner's cwd). `None` ⇒ the runner's default cwd.
    workdir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base_commit: Option<String>,
    /// The unit — with its validator's SCRIPT blanked (finding #7); carries description, validator
    /// criterion, role, skill scope… everything the off-actor runner + agent judge legitimately need.
    unit: crate::domain::WorkUnit,
    /// The creator's cold output an Evaluator-role unit judges (else `None` ⇒ judge the unit's own output).
    agent_review_target: Option<String>,
    /// The assigned CLI key — the routing/filter dimension (§2.2: `task.dispatched` filtered by cli).
    cli: Option<String>,
    /// The content-address PIN of the unit's approved validator (finding #7) — provenance / re-load
    /// handle. `None` ⇒ the unit carried no validator.
    #[serde(default)]
    validator_pin: Option<String>,
    /// GOVERNANCE OPT-IN carried across the bus (DES-OUTGOV-003 §5): without this the off-actor
    /// cli-runner would rebuild an UNGOVERNED `StepInput`, silently disabling input governance for the
    /// whole exec-mediation delivery mode. `None` ⇒ ungoverned (default preserves old wire compat).
    #[serde(default)]
    governance: Option<crate::workflow::GovernanceContext>,
    /// Cross-CLI shared context (ACP multi-CLI): prior completed units that ran on a different CLI,
    /// actor-populated before dispatch so the worker holds no store handle.
    #[serde(default)]
    prior_outputs: Vec<PriorOutputWire>,
    /// The actor-lifetime UUID generated once per `actor::run` invocation. Used by the bus consumer
    /// to detect foreign tasks (wrong actor) and predecessor tasks (migrated cursor from a crashed
    /// predecessor). `None` on old wire payloads (pre-DES-002); those are discarded as legacy.
    #[serde(default)]
    process_gen: Option<uuid::Uuid>,
    /// Monotonic sequence number from `ElicitationMaps::begin_launch`. Combined with `process_gen`
    /// as the bus dedup key and stale-completion guard. `0` on pre-DES-002 payloads; those are
    /// discarded (the bus consumer rejects `launch_seq == 0` for ACP activation).
    #[serde(default)]
    launch_seq: u64,
    /// True when the dispatching actor was running in ACP mode (elicitation bus path). Controls
    /// whether the consumer calls `try_next_epoch_bus` to allocate an ACP epoch.
    #[serde(default)]
    is_acp: bool,
    /// The run's whole skill set ([`StepInput::required_skills`], core#396), so the off-actor
    /// runner refuses a launch whose snapshot lacks any of them exactly as the in-process worker
    /// would. Empty on older payloads — the runner then admits the unit on its own `skill_ref`.
    #[serde(default)]
    required_skills: Vec<String>,
}

/// Wire representation of a cross-CLI prior-unit output (Serialize/Deserialize for the event bus).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PriorOutputWire {
    label: String,
    output: String,
}

/// Blank the deterministic validator's SHELL SCRIPT before a unit rides the bus (seam finding #7): the
/// approved script must never be serialized in plaintext onto the event log. Returns the sanitized unit
/// plus the validator's content-address pin (computed over the ORIGINAL, script-and-all, so it is the
/// real approved-validator address). The cli-runner uses only the criterion; the gate re-verifies the
/// script from the actor's own store, so blanking it here changes nothing about the outcome.
fn strip_validator_script(
    unit: &crate::domain::WorkUnit,
) -> (crate::domain::WorkUnit, Option<String>) {
    let pin = unit.validator.as_ref().map(crate::validator_vault::pin);
    let mut sanitized = unit.clone();
    if let Some(v) = sanitized.validator.as_mut() {
        v.script = String::new();
    }
    (sanitized, pin)
}

/// The `wicked.task.completed` payload — mirrors the fields `Command::ApplyStepResult` carries
/// (`StepOutput` + the LAYER-2 agent verdict). `status` is a string because [`StepStatus`] is not
/// `Serialize` (and workflow.rs is out of scope); [`status_to_str`]/[`status_from_str`] map it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CompletedTask {
    run_id: String,
    unit_ix: usize,
    attempt: u32,
    output: String,
    status: String,
    agent_verdict: Option<AgentVerdictWire>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    judge_decision: Option<JudgeDecision>,
    // (DES-STUDIO-COCKPIT-001 §3 B3/B4) The runner's adapter usage/files ride the bus so the armed
    // (exec-mediated) daemon path emits `CliUsage`/`DataUsed` just like the in-process path. `#[serde(default)]`
    // keeps older payloads (no usage/files) parseable — absent ⇒ silent (passthrough seats).
    #[serde(default)]
    usage: Option<crate::workflow::Usage>,
    #[serde(default)]
    files: Vec<String>,
    /// Tool NAMES the runner's adapter captured (FINDING-046) — rides the bus alongside usage/files
    /// so the exec-mediated daemon path emits `ToolInvoked` identically to the in-process path.
    /// `#[serde(default)]` keeps older payloads (no tools) parseable — absent ⇒ empty.
    #[serde(default)]
    tools: Vec<String>,
    /// Whether the off-actor runner armed input governance (wrote the armed marker) — carried so the
    /// actor-side fold applies evidence-integrity fail-closure identically for the bus delivery mode.
    #[serde(default)]
    governed: bool,
    /// Engine-derived evidence gathered by the off-actor runner after the seat's work (F-036
    /// worktree guard outcome, F-039 repo-checks report), so the exec-mediated path folds the
    /// SAME evidence the in-process path does. `#[serde(default)]` keeps pre-evidence payloads
    /// parseable — absent ⇒ nothing gathered (the fold then fails a GUARDED unit closed).
    #[serde(default)]
    evidence: crate::workflow::UnitEvidence,
    /// Actor-lifetime UUID echoed from `DispatchedTask` — lets the `task.completed` poller pass the
    /// stale-completion guard token to `Command::ApplyStepResult`. `None` on pre-DES-002 payloads.
    #[serde(default)]
    process_gen: Option<uuid::Uuid>,
    /// Launch sequence number echoed from `DispatchedTask`. `0` on pre-DES-002 payloads.
    #[serde(default)]
    launch_seq: u64,
}

impl CompletedTask {
    // Recovery has the original dispatch. Its identity must agree in full.
    fn current_success(&self, dispatch: Option<&DispatchedTask>) -> bool {
        self.status == "ok"
            && self.process_gen.is_some()
            && dispatch.is_none_or(|sent| {
                sent.run_id == self.run_id
                    && sent.unit_ix == self.unit_ix
                    && sent.attempt == self.attempt
                    && sent.process_gen == self.process_gen
                    && sent.launch_seq == self.launch_seq
            })
    }

    fn checked_evidence(&self, dispatch: Option<&DispatchedTask>) -> crate::workflow::UnitEvidence {
        let mut evidence = self.evidence.clone();
        if !self.current_success(dispatch)
            || self.launch_seq == 0
            || self.process_gen.is_some_and(|id| id.is_nil())
        {
            evidence.observed_model = None;
        }
        evidence
    }

    fn observed_decision(&self, dispatch: Option<&DispatchedTask>) -> Option<JudgeDecision> {
        let decision = self.judge_decision?;
        if !self.current_success(dispatch) {
            return None;
        }
        let wire = self.agent_verdict.as_ref()?;
        matching_decision(
            wire.pass,
            wire.judge_cli.as_deref(),
            wire.seat_failure.is_some(),
            Some(decision),
        )
    }
}

/// The wire form of the `(pass, reasoning)` agent verdict `ApplyStepResult` carries.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct AgentVerdictWire {
    pass: bool,
    reasoning: String,
    /// (core#431) The judge seat + distinctness, carried across the bus so the actor's gate fold
    /// can name the judge on `gateEvaluated`. `default` so a `task.completed` from an older
    /// cli-runner (no judge fields) still deserializes — as an unknown judge, never a guessed one.
    #[serde(default)]
    judge_cli: Option<String>,
    #[serde(default)]
    judge_distinct: Option<bool>,
    /// (core#772) The seat-failure marker, carried so the fold books a judge that could not
    /// run as `judge_unavailable` on the bus path too. `default`: absent from an older runner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seat_failure: Option<String>,
    /// (operator ruling 2026-10-14) The fallback-judge disclosure. `default`: absent from an
    /// older runner (the bus path's judge is the evaluator daemon's, never a fallback seat).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    judge_fallback: Option<crate::assurance::JudgeFallback>,
}

impl From<AgentVerdictWire> for crate::validator::AgentVerdict {
    fn from(v: AgentVerdictWire) -> Self {
        crate::validator::AgentVerdict {
            pass: v.pass,
            reasoning: v.reasoning,
            judge_cli: v.judge_cli,
            judge_distinct: v.judge_distinct,
            seat_failure: v.seat_failure,
            judge_fallback: v.judge_fallback,
        }
    }
}

impl From<crate::validator::AgentVerdict> for AgentVerdictWire {
    fn from(v: crate::validator::AgentVerdict) -> Self {
        AgentVerdictWire {
            pass: v.pass,
            reasoning: v.reasoning,
            judge_cli: v.judge_cli,
            judge_distinct: v.judge_distinct,
            seat_failure: v.seat_failure,
            judge_fallback: v.judge_fallback,
        }
    }
}

// Keep the observation with the selected answer throughout retries and fallback.
// A bus gate-evaluation answer supplies a boolean only, so it has no observation.
type SelectedJudge = (crate::validator::AgentVerdict, Option<JudgeDecision>);

fn matching_decision(
    pass: bool,
    seat: Option<&str>,
    failed: bool,
    decision: Option<JudgeDecision>,
) -> Option<JudgeDecision> {
    decision.filter(|d| {
        !failed && seat.is_some_and(|s| !s.trim().is_empty()) && pass == (*d == JudgeDecision::Pass)
    })
}

fn status_to_str(s: StepStatus) -> &'static str {
    match s {
        StepStatus::Ok => "ok",
        StepStatus::Failed => "failed",
        StepStatus::Cancelled => "cancelled",
        // ACP elicitation terminal: non-retriable; bypasses FailureTriageReady (DES-002 I-7).
        StepStatus::ElicitationFailed => "elicitation_failed",
        // The engine's own turn ceiling — kept apart from "cancelled" so a consumer can
        // separate the platform's deadline from an operator cancel (616c8661).
        StepStatus::TimedOut => "timed_out",
    }
}

fn status_from_str(s: &str) -> StepStatus {
    match s {
        "failed" => StepStatus::Failed,
        "cancelled" => StepStatus::Cancelled,
        // ACP elicitation terminal — explicit arm required; the wildcard default `Ok` is WRONG here
        // (DES-002-tests.md §StepStatus exhaustive match sites).
        "elicitation_failed" => StepStatus::ElicitationFailed,
        // Turn-timeout terminal — same rule: falling through to `Ok` would fold a killed turn
        // as completed work.
        "timed_out" => StepStatus::TimedOut,
        _ => StepStatus::Ok,
    }
}

/// The deterministic idempotency key for one exact launch. Generation and sequence
/// prevent a post-restart launch from deduplicating against an already-consumed
/// predecessor event with the same run, unit, and attempt.
fn task_key(
    event_type: &str,
    run_id: &str,
    unit_ix: usize,
    attempt: u32,
    process_gen: Option<uuid::Uuid>,
    launch_seq: u64,
) -> String {
    let process_gen = process_gen.map(|gen| gen.to_string()).unwrap_or_default();
    deterministic_key(&[
        event_type,
        run_id,
        &unit_ix.to_string(),
        &attempt.to_string(),
        &process_gen,
        &launch_seq.to_string(),
    ])
}

// ── Bus-mediated gate evaluation (replaces the inline `agent_validate` subprocess) ───────────────────

/// Publish `wicked.gate.eval.requested` to the bus and BLOCK until the governed evaluator daemon
/// responds with `wicked.gate.eval.responded` — or until [`GATE_EVAL_TIMEOUT`] elapses.
///
/// Returns an infallible `AgentVerdict`. On timeout or any bus error the verdict is a **hard deny**
/// (`pass: false`) — governance fails closed; a timeout or infrastructure failure must never silently
/// approve a gate.
///
/// WHY NOT A SUBPROCESS: the inline `agent_validate` spawns `claude -p --plugin-dir <garden>` whose
/// `SessionStart` hook fires `bootstrap.py` → bubbletea TUI → "open /dev/tty: device not configured"
/// on the first stdout line → `parse_agent_verdict` fails closed. The bus path routes evaluation to
/// a governed daemon running under its OWN Claude Code session with normal tool approvals — no
/// `--dangerously-skip-permissions`, no headless-TTY issues.
// `work_author`: the CLI key that authored the work — carried in `GateEvalRequest` so the
// evaluator daemon can enforce evaluator≠creator on the bus path (same guarantee the inline
// path enforces via `excluded = [DETERMINISTIC_VALIDATOR_SEAT, work_author]` at ~499).
#[allow(clippy::too_many_arguments)]
fn bus_request_agent_verdict(
    criterion: &str,
    work: &str,
    run_id: &str,
    unit_ix: usize,
    attempt: u32,
    bus_db_path: &str,
    work_author: Option<&str>,
    excluded_seats: &[String],
    eligible_seats: &[String],
) -> crate::validator::AgentVerdict {
    // Fail-closed helper: any error on the bus path is a governance deny, never a silent pass.
    macro_rules! bus_deny {
        ($reason:expr) => {
            return crate::validator::AgentVerdict {
                judge_cli: None,
                judge_distinct: None,
                seat_failure: None,
                judge_fallback: None,
                pass: false,
                reasoning: $reason,
            }
        };
    }

    // core#625: the work author is part of every request's exclusion set; with none there is
    // nothing to prove evaluator≠creator against, so no request is published at all.
    let Some(author) = work_author.map(str::trim).filter(|a| !a.is_empty()) else {
        bus_deny!(WORK_AUTHOR_UNKNOWN_DENY.to_string());
    };
    let author_set = [author.to_string()];

    let db = match BusDb::shared(bus_db_path) {
        Ok(d) => d,
        Err(e) => bus_deny!(format!(
            "gate eval bus-path DENY (fail-closed): cannot open bus db: {e}"
        )),
    };

    // (core#1540) A monitor retry has a new admission and must get its own response.
    let admission = serde_json::json!([eligible_seats, excluded_seats]).to_string();
    let eval_id = deterministic_key(&[
        "gate-eval",
        run_id,
        &unit_ix.to_string(),
        &attempt.to_string(),
        &admission,
    ]);

    let request = GateEvalRequest {
        eval_id: eval_id.clone(),
        criterion: criterion.to_string(),
        work: work.to_string(),
        run_id: run_id.to_string(),
        unit_ix,
        attempt,
        work_author: Some(author.to_string()),
        excluded_seats: excluded_seats.to_vec(),
        eligible_seats: eligible_seats.to_vec(),
    };
    let payload = match serde_json::to_value(&request) {
        Ok(p) => p,
        Err(e) => bus_deny!(format!(
            "gate eval bus-path DENY (fail-closed): cannot serialize request: {e}"
        )),
    };
    let key = deterministic_key(&["gate-eval-req", &eval_id]);
    let ev = BusEmit::new(GATE_EVAL_REQUESTED, CORE_DOMAIN, "core.gate", payload).with_key(key);
    // Capture the emitted event_id so polling starts AFTER this request — no historical rescans.
    let floor_start = match db.emit(&ev) {
        Ok(id) => id,
        Err(e) => bus_deny!(format!(
            "gate eval bus-path DENY (fail-closed): cannot publish request: {e}"
        )),
    };

    eprintln!("wicked-core: gate eval request published (eval_id={eval_id}, floor={floor_start}); waiting up to {GATE_EVAL_TIMEOUT:?}");

    // Poll for the matching response (by eval_id) until timeout. Start from the request event_id
    // so we never replay historical GATE_EVAL_RESPONDED events from prior runs.
    let start = std::time::Instant::now();
    let mut floor: i64 = floor_start;
    while start.elapsed() < GATE_EVAL_TIMEOUT {
        let events = match db.poll(GATE_EVAL_RESPONDED, floor, 20) {
            Ok(evs) => evs,
            Err(e) => {
                eprintln!("wicked-core: gate eval poll error: {e}");
                std::thread::sleep(std::time::Duration::from_millis(500));
                continue;
            }
        };
        for ev in &events {
            if let Ok(resp) = serde_json::from_value::<GateEvalResponse>(ev.payload.clone()) {
                if resp.eval_id == eval_id {
                    eprintln!(
                        "wicked-core: gate eval response received — pass={} reasoning={:?}",
                        resp.pass, resp.reasoning
                    );
                    // T5 + core#625: only a response that NAMES a judge outside
                    // `work_author ∪ excluded_seats` (instance or cli key) is honoured; a missing
                    // or excluded judge is a DENY — an empty `excluded_seats` never bypasses the
                    // evaluator≠creator check (DES-001 §6.2).
                    let monitors = !excluded_seats.is_empty();
                    match resp.judge_cli.as_deref() {
                        None if monitors => bus_deny!(MONITOR_EXCLUSION_DENY.to_string()),
                        None => bus_deny!(JUDGE_UNNAMED_DENY.to_string()),
                        Some(j)
                            if monitors && crate::team::runner::is_excluded(j, excluded_seats) =>
                        {
                            bus_deny!(MONITOR_EXCLUSION_DENY.to_string())
                        }
                        Some(j) if crate::team::runner::is_excluded(j, &author_set) => {
                            bus_deny!(CREATOR_JUDGE_DENY.to_string())
                        }
                        Some(j) if !eligible_seats.iter().any(|k| k == j) => {
                            bus_deny!(JUDGE_INELIGIBLE_DENY.to_string())
                        }
                        Some(_) => {}
                    }
                    return crate::validator::AgentVerdict {
                        judge_cli: resp.judge_cli,
                        judge_distinct: Some(true),
                        seat_failure: None,
                        judge_fallback: None,
                        pass: resp.pass,
                        reasoning: resp.reasoning,
                    };
                }
            }
            floor = floor.max(ev.event_id);
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }

    // GOVERNANCE FAIL-CLOSED: treat evaluator daemon timeout as a hard DENY.
    // Returning None here would make combine_verdict approve the gate silently (agent_rejects=false
    // via unwrap_or(false)), creating a timing-based bypass of the dual-validator model. A 3-minute
    // disruption to the daemon would eliminate semantic judgment while the gate reports clean approval.
    eprintln!(
        "wicked-core: gate eval timed out after {GATE_EVAL_TIMEOUT:?} (eval_id={eval_id}) — \
         GOVERNANCE DENY (fail-closed; a timeout must never silently approve)"
    );
    crate::validator::AgentVerdict {
        judge_cli: None,
        judge_distinct: None,
        seat_failure: None,
        judge_fallback: None,
        pass: false,
        reasoning: format!(
            "gate eval bus-path DENY: evaluator daemon did not respond within {GATE_EVAL_TIMEOUT:?}. \
             Governance fails closed — a timeout must not silently approve a gate. \
             Ensure the governed evaluator daemon is running and subscribed to '{GATE_EVAL_REQUESTED}'."
        ),
    }
}

// (core#1540) Admission precedes this one transport choice, including monitor retries.
#[allow(clippy::too_many_arguments)]
fn agent_judge_with_bus(
    criterion: &str,
    work: &str,
    excluded: &[&str],
    roster: &[crate::AgenticCli],
    runner: &dyn StepRunner,
    input: &StepInput,
    exec_bus: Option<&str>,
    wire_excluded: &[String],
) -> (anyhow::Result<SelectedJudge>, Vec<(String, String)>) {
    let Some(bus) = gate_eval_bus_db(exec_bus) else {
        // (core#1413) The judge serves the run whose unit it gates.
        let (answer, refused) = crate::validator::agent_validate_with_decision(
            criterion,
            work,
            excluded,
            roster,
            runner,
            Some(&crate::validator::Asking::of(input)),
        );
        return (answer.map(|(v, d)| (v, Some(d))), refused);
    };
    let mut eligible = crate::validator::distinct_judge_keys(excluded, roster);
    eligible.sort_by_key(|k| crate::observed_provider::known_to_share(k));
    // The wire's `excluded_seats` keeps its meaning (monitors, launch exclusions, earlier seats),
    // less any the admission re-admitted; `eligible_seats` carries the admission itself.
    let exclusions = wire_excluded
        .iter()
        .filter(|k| excluded.contains(&k.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    let verdict = bus_request_agent_verdict(
        criterion,
        work,
        &input.run_id,
        input.unit_ix,
        input.attempt,
        &bus,
        input.unit.assigned_cli.as_deref(),
        &exclusions,
        &eligible,
    );
    if let Some(seat) = verdict.judge_cli.as_deref().filter(|_| verdict.pass) {
        if crate::observed_provider::known_to_share(seat)
            || crate::observed_provider::observation_required()
        {
            return (
                Err(crate::validator::NoIndependentJudge {
                    seats: vec![seat.into()],
                    work: crate::observed_provider::work_providers(),
                    seen: vec![format!("{seat}: bus launch unobserved")],
                    ..Default::default()
                }
                .into()),
                Vec::new(),
            );
        }
    }
    (Ok((verdict, None)), Vec::new())
}

// ── The shared execute+judge core (reused by BOTH the in-process worker AND the cli-runner) ──────────

/// Run one unit's slow work via `runner` and compute the rev0.4 LAYER-2 agent verdict — the EXACT
/// behavior the in-process worker had, extracted so both dispatch paths run byte-identical logic (this
/// is what guarantees "same outcome as the in-process path"). Holds no store handle: `agent_review_target`
/// is passed in (resolved by the actor on-thread). The LLM `agent_validate` runs here — OFF the actor —
/// exactly as it did on the worker thread. A non-`Ok` step or a workdir-less run gets no agent verdict
/// (the actor handles a failed/cancelled worker before any gate; layer-1 fails closed without a worktree).
/// Concatenate the readable declared deliverables (each a path relative to `workdir`) into one blob for
/// the agent judge, each headed by its filename. `None` if none are readable.
///
/// Only worktree-relative, non-escaping deliverables are read. That is NARROWER than the deterministic
/// floor ([`crate::path_policy::missing_deliverables`]), which since core#297 §3 also resolves a
/// deliverable inside a declared `extra_write_roots` entry — deliberately so. The floor only asks
/// whether a path EXISTS; this reads the file's CONTENT into a judge prompt, and content from outside
/// the worktree is exactly the exfiltration the three fences below exist to stop. A deliverable in a
/// write root is therefore still floored (it must exist) but not fed to the judge. A `required_deliverables`
/// list comes from
/// a WorkflowDef (arbitrary author data) and the worker itself writes the files, so the judge input must
/// never pull content from OUTSIDE the worktree. Three fences, all fail-closed (skip on violation):
///
/// - TEXTUAL: reject an absolute or `..`-escaping declared path (already unverifiable at the det floor).
/// - SYMLINK: canonicalize the resolved path and require it to stay under the canonicalized worktree, so
///   an in-worktree symlink to `/etc/passwd` cannot exfiltrate outside content (Copilot review #229).
/// - SIZE: cap each deliverable so a huge file can't balloon the judge prompt / bus payload (#229).
///
/// `None` if the worktree can't be canonicalized or nothing readable remains.
fn read_deliverables_for_judge(
    deliverables: &[String],
    workdir: &std::path::Path,
) -> Option<String> {
    /// Per-deliverable byte cap for what is fed to the LAYER-2 judge.
    const MAX_DELIVERABLE_BYTES: u64 = 1_000_000;
    // Resolve the worktree once (also collapses macOS `/var`→`/private/var`) for the containment check.
    // Fail-closed: if the worktree itself can't be canonicalized, read nothing.
    let wt_canon = std::fs::canonicalize(workdir).ok()?;
    let mut blob = String::new();
    for rel in deliverables {
        let trimmed = rel.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = std::path::Path::new(trimmed);
        if p.is_absolute()
            || p.components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            continue;
        }
        // Resolve symlinks and confirm the real target is still inside the worktree.
        let Ok(canon) = std::fs::canonicalize(wt_canon.join(p)) else {
            continue;
        };
        if !canon.starts_with(&wt_canon) {
            continue;
        }
        // Skip an over-cap file rather than read it (metadata failure ⇒ treat as over-cap, fail-closed).
        if std::fs::metadata(&canon)
            .map(|m| m.len())
            .unwrap_or(u64::MAX)
            > MAX_DELIVERABLE_BYTES
        {
            continue;
        }
        if let Ok(content) = std::fs::read_to_string(&canon) {
            if !blob.is_empty() {
                blob.push('\n');
            }
            blob.push_str("=== ");
            blob.push_str(trimmed);
            blob.push_str(" ===\n");
            blob.push_str(&content);
        }
    }
    (!blob.is_empty()).then_some(blob)
}

/// Pick the text the LAYER-2 agent judge reviews.
///
/// An Evaluator-role unit that declares its OWN `required_deliverables` (e.g. `coverage` →
/// `coverage-report.json`) is judged against a criterion that TARGETS that deliverable, so the judge must
/// see the deliverable content. `agent_review_target` (the prior creator's cold output) is the right
/// target ONLY for a PURE reviewer — an Evaluator with no deliverable of its own (adversarial-review),
/// which judges the work it reviews. Before this, `coverage`'s judge was fed the upstream domain-model
/// narrative and rejected a correct `coverage-report.json` (behavior_bearing=766, coverage=1.0, 0
/// unaccounted) as "a narrative … never presents a coverage computation" — a false-NEGATIVE gate, the
/// mirror of FINDING-091. If the deliverable can't be read (should not happen once the deterministic
/// floor passed), fall back to the creator-output target — fail-closed, not silently permissive.
fn select_work_for_agent<'a>(
    role: crate::workflow::PhaseRole,
    required_deliverables: &[String],
    workdir: Option<&std::path::Path>,
    agent_review_target: Option<&'a str>,
    own_output: &'a str,
) -> std::borrow::Cow<'a, str> {
    if role == crate::workflow::PhaseRole::Evaluator && !required_deliverables.is_empty() {
        if let Some(blob) =
            workdir.and_then(|wd| read_deliverables_for_judge(required_deliverables, wd))
        {
            return std::borrow::Cow::Owned(blob);
        }
    }
    std::borrow::Cow::Borrowed(agent_review_target.unwrap_or(own_output))
}

/// Head bytes kept when an oversized review target is elided (core#282).
const REVIEW_TARGET_HEAD: usize = 24 * 1024;
/// Tail bytes kept when an oversized review target is elided (core#282).
const REVIEW_TARGET_TAIL: usize = 24 * 1024;

/// Bound the review target handed to an Evaluator unit's worker (core#282).
///
/// `agent_review_target` — the creator's COLD output — rides verbatim into the evaluator seat's
/// prompt (and, under exec-mediation, into the `task.dispatched` payload), so a huge creator
/// output can blow a prompt-arg seat's backend outright. Same instrument as
/// [`worktree_evidence_for_judge`]'s `clip`, but head+TAIL rather than head-only: creators put
/// their summary/conclusion LAST by convention, so an evaluator fed only the head would judge N
/// KB of preamble with the actual result cut off. The marker states the elision so the evaluator
/// knows it is looking at an excerpt, not the whole artifact. Under the cap the input passes
/// through untouched (no realloc).
pub(crate) fn clip_review_target(s: String) -> String {
    clip_head_tail(s, REVIEW_TARGET_HEAD, REVIEW_TARGET_TAIL)
}

/// Byte boundaries shared by prompt clipping and the recorded handoff.
pub(crate) fn retained_bounds(s: &str, head: usize, tail: usize) -> (usize, usize) {
    if s.len() <= head + tail {
        return (s.len(), s.len());
    }
    let mut head_end = head;
    while !s.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = s.len() - tail;
    while !s.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    (head_end, tail_start)
}

pub(crate) fn clip_head_tail(s: String, head: usize, tail: usize) -> String {
    let (head_end, tail_start) = retained_bounds(&s, head, tail);
    if head_end == tail_start {
        return s;
    }
    format!(
        "{}\n[...elided by harness: {} bytes of the creator's output omitted; head and tail \
         retained...]\n{}",
        &s[..head_end],
        tail_start - head_end,
        &s[tail_start..]
    )
}

/// Harness-derived worktree evidence, appended to the WORK the layer-2 agent judge reviews.
///
/// Without this the judge sees only PROSE — the creator's cold output (Evaluator units) or the
/// unit's own output — and a worker that COMMITTED its work presents a clean porcelain plus text
/// that "merely asserts" a deliverable exists. That is core#280's false rejection: the judge
/// truthfully reported "no diff is provided" about a run whose branch carried an 838-line committed
/// deliverable. The harness holds the worktree, so the harness states what it observes, with the
/// same two instruments as the deterministic floor ([`crate::builtin_floors::EVIDENCE_SCRIPT`]):
/// porcelain for uncommitted work, run-branch-only commits (`HEAD --not --exclude=wicked/*
/// --branches`, `--stat` so the judge sees WHICH files) for committed work.
///
/// Returns `None` when there is nothing to report (both instruments empty or git unavailable) —
/// the judge then sees exactly what it saw before this fix. Output is bounded (4 KiB per section,
/// head-truncated with a marker) so a large diff cannot crowd the criterion out of the prompt.
fn worktree_evidence_for_judge(workdir: &std::path::Path) -> Option<String> {
    fn git(workdir: &std::path::Path, args: &[&str]) -> String {
        // spawn-audit: hardened — read-only git plumbing over the run's own worktree.
        let out = std::process::Command::new("git")
            .hardened()
            .args(args)
            .current_dir(workdir)
            .output();
        match out {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
            _ => String::new(),
        }
    }
    fn clip(s: &str) -> String {
        const CAP: usize = 4096;
        if s.len() <= CAP {
            return s.to_string();
        }
        let mut end = CAP;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}\n… [truncated by harness]", &s[..end])
    }
    let uncommitted = git(workdir, &["status", "--porcelain"]);
    let committed = git(
        workdir,
        &[
            "log",
            "--stat",
            "--oneline",
            "HEAD",
            "--not",
            "--exclude=wicked/*",
            "--branches",
        ],
    );
    if uncommitted.trim().is_empty() && committed.trim().is_empty() {
        return None;
    }
    let mut s = String::from(
        "\n\nWORKTREE EVIDENCE (stated by the harness from the run's worktree, not by the worker):\n",
    );
    if !uncommitted.trim().is_empty() {
        s.push_str("uncommitted changes (git status --porcelain):\n");
        s.push_str(&clip(&uncommitted));
    }
    if !committed.trim().is_empty() {
        s.push_str(
            "commits reachable from HEAD and from no non-wicked branch (git log --stat) — \
             in a run worktree these are the commits made on the run's branch:\n",
        );
        s.push_str(&clip(&committed));
    }
    Some(s)
}

/// (core#1945) The lines the WORK cites, read by the harness from the run's worktree. The judge runs
/// with no tree of its own ([`crate::validator`]'s judge calls carry no workdir and no
/// governance), so without this a review-change judge cannot check a single `path:line` finding:
/// run f1d5b8e9's judge said so, and its reply never closed. Each cited `path:line` or
/// `path:line-line` that names a regular file under the worktree root (relative, no `..`, the
/// file opened beneath the root with no link followed) is shown, redacted like the activity feed;
/// a cite the harness cannot read is named as such. Bounded by [`CITED_MAX`] source ranges,
/// [`CITED_SPAN`] lines each and [`CITED_CAP`] bytes in all, the elision marker included. Every
/// cite's own lines are served first, in the order the work made them (a later short cite is
/// served when an earlier long one does not fit, and a range too long for what is left is shown as
/// far as it fits, never cutting a continuation chain); only the bytes left over buy surrounding lines
/// (4 for a report, 2 otherwise), none of them a line shown already ([`allocate_cited`]). `None`
/// when the WORK cites nothing.
fn cited_source_for_judge(workdir: &std::path::Path, work: &str, report: bool) -> Option<String> {
    // Only a unix host opens beneath the root with no link followed; elsewhere a junction or a link
    // under the checkout could lead the read out, so the judge gets no cited lines there.
    if !cfg!(unix) {
        return None;
    }
    let root = std::fs::canonicalize(workdir).ok()?;
    let mut seen: Vec<(String, usize, usize)> = Vec::new();
    let mut additional = Vec::new();
    'work: for group in work.split(|c: char| {
        !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '-' | '–' | ':' | ','))
    }) {
        let mut path = None::<String>;
        for part in group.split(',') {
            let cite = parse_cite(part).or_else(|| {
                let file = path.as_deref()?;
                let rows = part.strip_prefix(':').unwrap_or(part);
                if !rows
                    .chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, '-' | '–'))
                {
                    return None;
                }
                parse_cite(&format!("{file}:{rows}"))
            });
            path = cite.as_ref().map(|(file, _, _)| file.clone());
            if let Some((file, first, last)) = cite {
                let covered = seen.iter().any(|(shown, start, end)| {
                    shown == &file
                        && first >= *start
                        && last <= (*end).min(start.saturating_add(CITED_SPAN))
                });
                if !covered {
                    // A report often cites one implementation file many times before citing
                    // its tests. Give each cited file room before taking more from any one.
                    if report && seen.iter().any(|(shown, _, _)| shown == &file) {
                        if additional.len() < CITED_MAX {
                            additional.push((file, first, last));
                        }
                        continue;
                    }
                    seen.push((file, first, last));
                    if seen.len() == CITED_MAX {
                        break 'work;
                    }
                }
            }
        }
    }
    if seen.is_empty() {
        return None;
    }
    for cite in additional {
        if seen.len() == CITED_MAX {
            break;
        }
        let (path, first, last) = &cite;
        if !seen.iter().any(|(shown, start, end)| {
            shown == path && first >= start && *last <= (*end).min(start.saturating_add(CITED_SPAN))
        }) {
            seen.push(cite);
        }
    }
    let context = if report { 4 } else { 2 };
    let header =
        "\n\nCITED SOURCE (read by the harness from the run's worktree at each path:line the work \
         cites; you have no repository access, so check the citations against these lines):\n";
    let reads: Vec<CitedRead> = seen
        .into_iter()
        .map(|(path, first, last)| read_cited(&root, path, first, last, context))
        .collect();
    // The marker is counted inside the cap: when a first allocation drops a cite, the allocation
    // is redone with the marker's bytes (for the largest possible count) held back.
    let budget = CITED_CAP.saturating_sub(header.len());
    let mut plan = allocate_cited(&reads, budget, context);
    if plan.dropped + plan.partial > 0 {
        let reserve = cited_marker(reads.len(), reads.len()).len();
        plan = allocate_cited(&reads, budget.saturating_sub(reserve), context);
    }
    let mut out = String::from(header);
    for (read, shown) in reads.iter().zip(&plan.shown) {
        match read {
            CitedRead::Note(note) => {
                if !shown.is_empty() {
                    out.push_str(note);
                }
            }
            CitedRead::Lines { from, rows, .. } => {
                for n in shown {
                    out.push_str(&rows[n - from]);
                }
            }
        }
    }
    if plan.dropped + plan.partial > 0 {
        out.push_str(&cited_marker(plan.dropped, plan.partial));
    }
    Some(out)
}

/// The elision marker, counted inside [`CITED_CAP`]: how many cites were left out whole and how
/// many were cut short (their leading lines shown, the rest not).
fn cited_marker(dropped: usize, partial: usize) -> String {
    if partial == 0 {
        format!("… [further cited lines elided by the harness] ({dropped} cites not shown)\n")
    } else {
        format!(
            "… [further cited lines elided by the harness] ({dropped} cites not shown, \
             {partial} shown in part)\n"
        )
    }
}

/// One cite as read from the worktree.
enum CitedRead {
    /// A single note line: the file was not read, or the cite is past its end.
    Note(String),
    /// The formatted `path:N: text` rows of lines `from..` (the exact lines `first..=exact_to`
    /// and the context around them, clipped to the file).
    Lines {
        path: String,
        from: usize,
        first: usize,
        exact_to: usize,
        rows: Vec<String>,
        /// Per row: the line ends in a `\` that joins it to the next line of the file (a
        /// continuation chain, which the redactor judges whole).
        joins: Vec<bool>,
    },
}

/// Open and read one cite beneath the root. Rows are redacted over the whole window at once, so a
/// continuation chain is judged whole whichever of its lines a later trim keeps.
fn read_cited(
    root: &std::path::Path,
    path: String,
    first: usize,
    last: usize,
    context: usize,
) -> CitedRead {
    // Opened beneath the root with no link followed and read through the open handle, so a
    // path swapped for a link or a FIFO after the cite was parsed cannot lead the read out.
    let bytes = crate::draft_render::open_beneath(root, &root.join(&path))
        .ok()
        .and_then(|f| {
            use std::io::Read;
            if !f.metadata().ok()?.is_file() {
                return None;
            }
            let mut buf = Vec::new();
            f.take(CITED_FILE_MAX + 1).read_to_end(&mut buf).ok()?;
            (buf.len() as u64 <= CITED_FILE_MAX).then_some(buf)
        });
    let Some(bytes) = bytes else {
        return CitedRead::Note(format!(
            "{path}:{first}: (not read: no regular file at that path in the worktree, a \
             link, or over {CITED_FILE_MAX} bytes)\n"
        ));
    };
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    if first > lines.len() {
        return CitedRead::Note(format!(
            "{path}:{first}: (past the end: the file has {} lines)\n",
            lines.len()
        ));
    }
    let from = first.saturating_sub(context).max(1);
    let exact_to = last.min(first.saturating_add(CITED_SPAN)).min(lines.len());
    let to = exact_to.saturating_add(context).min(lines.len());
    let shown = redacted_lines(&lines, from - 1, to - 1);
    let rows = (from..=to)
        .map(|n| match &shown[n - from] {
            Some(line) => {
                // Characters, never bytes: a multi-byte character is not cut.
                let line: String = line.chars().take(240).collect();
                format!("{path}:{n}: {line}\n")
            }
            None => format!("{path}:{n}: (withheld: a continued line the redactor cuts)\n"),
        })
        .collect();
    let joins = (from..=to)
        .map(|n| n < lines.len() && lines[n - 1].trim_end_matches([' ', '\t']).ends_with('\\'))
        .collect();
    CitedRead::Lines {
        path,
        from,
        first,
        exact_to,
        rows,
        joins,
    }
}

/// What to print: per cite the line numbers shown (a note counts as one entry), and how many
/// cites were left out whole (`dropped`) or shown only by their leading lines (`partial`).
struct CitedPlan {
    shown: Vec<Vec<usize>>,
    dropped: usize,
    partial: usize,
}

/// Spend `budget` bytes in two passes. Pass 1 gives every cite its exact lines, in order, skipping
/// a cite whose exact lines do not fit (a later, shorter one may) and any line an earlier cite
/// already shows; a skipped range then gets the leading lines that still fit, in order (pass 1b). Pass 2 spends what is left on context, outward from each cite's own lines and
/// never across a line already shown, so what a cite shows stays one run: first an equal share of
/// the spare bytes per cite, then what is still left one line further out per round, so no cite
/// is given its whole window before another has any.
fn allocate_cited(reads: &[CitedRead], budget: usize, context: usize) -> CitedPlan {
    let mut spend = CitedSpend {
        reads,
        taken: std::collections::HashSet::new(),
        left: budget,
        // Per cite and side (before, after): the next distance to take, and whether the side is over.
        sides: vec![[(1, false); 2]; reads.len()],
        plan: CitedPlan {
            shown: vec![Vec::new(); reads.len()],
            dropped: 0,
            partial: 0,
        },
    };
    // Cites whose exact lines did not fit whole, in order: they get their leading lines below.
    let mut deferred = Vec::new();
    for (i, read) in reads.iter().enumerate() {
        let fits = match read {
            CitedRead::Note(note) => {
                let fits = note.len() <= spend.left;
                if fits {
                    spend.left -= note.len();
                    spend.plan.shown[i].push(0);
                }
                fits
            }
            CitedRead::Lines {
                path,
                from,
                first,
                exact_to,
                rows,
                ..
            } => {
                let need: Vec<usize> = (*first..=*exact_to)
                    .filter(|n| !spend.taken.contains(&(path.as_str(), *n)))
                    .collect();
                let cost: usize = need.iter().map(|n| rows[n - from].len()).sum();
                let fits = cost <= spend.left;
                if fits {
                    spend.left -= cost;
                    spend.taken.extend(need.iter().map(|n| (path.as_str(), *n)));
                    spend.plan.shown[i] = need;
                }
                fits
            }
        };
        if !fits {
            match read {
                CitedRead::Note(_) => spend.plan.dropped += 1,
                CitedRead::Lines { .. } => deferred.push(i),
            }
        }
        if !fits || matches!(read, CitedRead::Note(_)) {
            spend.sides[i] = [(1, true); 2];
        }
    }
    // Pass 1b: what is left buys each deferred cite's leading exact lines, in order, so a long
    // range (even a first one over the whole budget) is shown as far as it fits. A cut never falls
    // inside a continuation chain: the whole chain is left out (or, when that would leave
    // nothing, taken whole if it fits).
    for i in deferred {
        let CitedRead::Lines {
            path,
            from,
            first,
            exact_to,
            rows,
            joins,
        } = &reads[i]
        else {
            continue;
        };
        let need: Vec<usize> = (*first..=*exact_to)
            .filter(|n| !spend.taken.contains(&(path.as_str(), *n)))
            .collect();
        let cost_of = |k: usize| -> usize { need[..k].iter().map(|n| rows[n - from].len()).sum() };
        let mut keep = (0..=need.len())
            .take_while(|k| cost_of(*k) <= spend.left)
            .last()
            .unwrap_or(0);
        while keep > 0 && joins[need[keep - 1] - from] {
            keep -= 1;
        }
        if keep == 0 {
            let mut whole = 1;
            while whole < need.len() && joins[need[whole - 1] - from] {
                whole += 1;
            }
            if !need.is_empty() && !joins[need[whole - 1] - from] && cost_of(whole) <= spend.left {
                keep = whole;
            }
        }
        if keep == 0 {
            spend.plan.dropped += 1;
            continue;
        }
        spend.left -= cost_of(keep);
        spend
            .taken
            .extend(need[..keep].iter().map(|n| (path.as_str(), *n)));
        spend.plan.shown[i] = need[..keep].to_vec();
        spend.plan.partial += 1;
    }
    let live = spend.sides.iter().filter(|s| !s[0].1).count();
    if let Some(share) = spend.left.checked_div(live) {
        for i in 0..reads.len() {
            let mut own = share;
            loop {
                let mut took = 0;
                for side in 0..2 {
                    let cost = spend.step(i, side, own - took).unwrap_or(0);
                    took += cost;
                }
                own -= took;
                if took == 0 {
                    break;
                }
            }
        }
        for round in 1..=context {
            for i in 0..reads.len() {
                for side in 0..2 {
                    if spend.sides[i][side].0 <= round {
                        spend.step(i, side, spend.left);
                    }
                }
            }
        }
    }
    for shown in &mut spend.plan.shown {
        shown.sort_unstable();
    }
    spend.plan
}

/// The state of [`allocate_cited`].
struct CitedSpend<'a> {
    reads: &'a [CitedRead],
    taken: std::collections::HashSet<(&'a str, usize)>,
    left: usize,
    sides: Vec<[(usize, bool); 2]>,
    plan: CitedPlan,
}

impl CitedSpend<'_> {
    /// Take the next context row on one side of a cite (0 before, 1 after) if it costs at most
    /// `limit` bytes and `left`; the bytes taken, or `None`. A side ends at the window's edge or
    /// at a line already shown; a row that costs too much leaves it where it is.
    fn step(&mut self, i: usize, side: usize, limit: usize) -> Option<usize> {
        let (distance, over) = self.sides[i][side];
        let CitedRead::Lines {
            path,
            from,
            first,
            exact_to,
            rows,
            ..
        } = &self.reads[i]
        else {
            return None;
        };
        if over {
            return None;
        }
        let line = if side == 0 {
            first.checked_sub(distance)
        } else {
            Some(exact_to + distance)
        };
        let line = line.filter(|n| {
            *n >= *from && *n < from + rows.len() && !self.taken.contains(&(path.as_str(), *n))
        });
        let Some(line) = line else {
            self.sides[i][side].1 = true;
            return None;
        };
        let cost = rows[line - from].len();
        if cost > limit || cost > self.left {
            return None;
        }
        self.left -= cost;
        self.taken.insert((path.as_str(), line));
        self.plan.shown[i].push(line);
        self.sides[i][side].0 += 1;
        Some(cost)
    }
}

/// Lines `from..=to` (0-based) of a file, redacted for the judge: a line on its own is redacted as
/// the activity feed's prose is; a shell continuation chain (lines ending in `\`) is redacted
/// whole, as the shell joins it, and every line of a chain the redactor cuts is withheld (`None`),
/// however many continuations it spans.
fn redacted_lines(lines: &[&str], from: usize, to: usize) -> Vec<Option<String>> {
    let continues = |l: &str| l.trim_end_matches([' ', '\t']).ends_with('\\');
    let mut start = from;
    while start > 0 && continues(lines[start - 1]) {
        start -= 1;
    }
    let mut out: Vec<Option<String>> = Vec::new();
    let mut i = start;
    while i <= to {
        let mut j = i;
        while j + 1 < lines.len() && continues(lines[j]) {
            j += 1;
        }
        let chain = &lines[i..=j];
        let shown: Vec<Option<String>> = if chain.len() == 1 {
            vec![Some(crate::tool_activity::redact_prose(chain[0]))]
        } else {
            let plain: String = chain
                .iter()
                .enumerate()
                .map(|(k, l)| {
                    if k + 1 < chain.len() {
                        let t = l.trim_end_matches([' ', '\t']);
                        &t[..t.len() - 1]
                    } else {
                        l
                    }
                })
                .collect();
            let clean = crate::tool_activity::redact(&chain.join("\n")) == plain;
            chain.iter().map(|l| clean.then(|| l.to_string())).collect()
        };
        for (k, line) in shown.into_iter().enumerate() {
            if (from..=to).contains(&(i + k)) {
                out.push(line);
            }
        }
        i = j + 1;
    }
    out
}

/// At most this many source ranges are shown to the judge.
const CITED_MAX: usize = 16;
/// A cited range shows at most this many lines past its first.
const CITED_SPAN: usize = 20;
/// The CITED SOURCE section's byte budget.
const CITED_CAP: usize = 6 * 1024;
/// A cited file larger than this is not read.
const CITED_FILE_MAX: u64 = 4 << 20;

#[path = "cited_commits.rs"]
mod cited_commits;

/// One `path:line` or `path:line-line` cite as `(path, first, last)`. A range may use an en dash.
/// A trailing `:column` is ignored. Paths are relative, with no `..` or empty component, and the
/// last component requires an extension, so prose such as `note:3` or a URL is not a cite.
fn parse_cite(token: &str) -> Option<(String, usize, usize)> {
    let token = token.trim_end_matches(['.', ':', '-']);
    let (path, rest) = token.split_once(':')?;
    let digits = |s: &str| -> Option<usize> {
        let d: String = s.chars().take_while(char::is_ascii_digit).collect();
        d.parse().ok().filter(|n| *n > 0)
    };
    let first = digits(rest)?;
    let after = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    let last = after
        .strip_prefix(['-', '–'])
        .and_then(digits)
        .filter(|l| *l >= first)
        .unwrap_or(first);
    let ok_path = !path.contains('–')
        && !path.starts_with('/')
        && path
            .split('/')
            .all(|c| !c.is_empty() && c != ".." && c != ".")
        && path
            .rsplit('/')
            .next()
            .and_then(|f| f.rsplit_once('.'))
            .is_some_and(|(stem, ext)| !stem.is_empty() && !ext.is_empty());
    ok_path.then(|| (path.to_string(), first, last))
}

/// (DES-RULE-CHECK-001 S2) Whether this attempt's gate runs the steering-rule check: a review
/// (Evaluator-role) agent unit that answered, bound to a worktree, on a run with a policy store —
/// not a tool, deliver or team-member step.
pub(crate) fn rule_check_applies(input: &StepInput, output: &StepOutput) -> bool {
    output.status == StepStatus::Ok
        && input.unit.role == crate::workflow::PhaseRole::Evaluator
        && input.unit.tool_cmd.is_none()
        && input.unit.member_step.is_none()
        && !crate::deliver_lift::is_deliver_unit(&input.unit)
        && (input.workdir.is_some() || input.unit.document_review.is_some())
        && input
            .governance
            .as_ref()
            .is_some_and(|g| !g.db_path.trim().is_empty())
}

/// (core#2128) Why an approval from a judge whose launch was not fully observed does not count
/// when the work's providers are observed.
const UNOBSERVED_JUDGE_LAUNCH: &str =
    "launch not observed in full: no provider was seen for this call \
     (or for one of its launches), so its independence from the work's providers is not shown";

/// The production judge of the rule check: one headless call on a roster seat, or on the run's
/// judge stand-in ([`rule_judge_stand_in`]).
struct SeatRuleJudge<'a> {
    seats: &'a [crate::AgenticCli],
    runner: &'a dyn StepRunner,
    /// (core#2189) The run asking for judgment, with its scope: its judge's recall channel.
    asking: Option<&'a crate::validator::Asking>,
    creator_providers: &'a [crate::observed_provider::Provider],
    /// (DES-STANDIN-001 §3.6, core#1944, core#1949) The judge stand-in's own record, when the
    /// check has one (the whole rotation, or its fallback once every real seat is lost): its prompt
    /// opens with the stand-in preface, and the provider-sharing approval rule does not apply to it
    /// (a stand-in shares its base's provider by definition and is stamped as one).
    stand_in: Option<&'a crate::AgenticCli>,
}

// Provider evidence only: creator/binary/launch exclusions are enforced before this preference.
// Use one observed snapshot for both the advertised roster and each actual batch selection.
fn rule_provider_history(
    seat: &str,
    creator_providers: &[crate::observed_provider::Provider],
) -> crate::rule_check::JudgeProviderHistory {
    use crate::rule_check::JudgeProviderHistory;
    if creator_providers.is_empty() {
        return JudgeProviderHistory::Unseen;
    }
    let Some(providers) = crate::observed_provider::last_seen(seat).filter(|ps| !ps.is_empty())
    else {
        return JudgeProviderHistory::Unseen;
    };
    if crate::observed_provider::shares_identity(seat, Some(&providers), &[], creator_providers)
        .is_some()
    {
        JudgeProviderHistory::KnownShared
    } else {
        JudgeProviderHistory::KnownIndependent
    }
}

impl SeatRuleJudge<'_> {
    fn is_stand_in(&self, seat: &str) -> bool {
        self.stand_in.is_some_and(|c| c.key == seat)
    }
}

impl crate::rule_check::RuleJudge for SeatRuleJudge<'_> {
    fn provider_history(&self, seat: &str) -> crate::rule_check::JudgeProviderHistory {
        use crate::rule_check::JudgeProviderHistory;
        if self.is_stand_in(seat) {
            return JudgeProviderHistory::KnownIndependent;
        }
        rule_provider_history(seat, self.creator_providers)
    }

    fn known_approval_failure(&self, seat: &str) -> Option<String> {
        if self.is_stand_in(seat) {
            return None;
        }
        crate::observed_provider::shares_identity(seat, None, &[], self.creator_providers)
    }

    fn ask(&self, seat: &str, prompt: &str) -> crate::rule_check::JudgeAnswer {
        // (core#2128) `approval_failure` reads this call's launches only.
        crate::observed_provider::begin_call();
        // (N2, coord round 2 on #1948) The stand-in's own record before the pool's: a record keyed
        // like it (only an operator's `clis.toml` can name one) never answers as it.
        if let Some(c) = self.stand_in.filter(|c| c.key == seat) {
            let prompt = format!("{}\n\n{prompt}", crate::standin::preface(None));
            return crate::validator::run_rule_judge(&prompt, c, self.runner, self.asking);
        }
        match self.seats.iter().find(|c| c.key == seat) {
            Some(c) => crate::validator::run_rule_judge(prompt, c, self.runner, self.asking),
            None => {
                crate::rule_check::JudgeAnswer::SeatFailed(format!("`{seat}` is not on the roster"))
            }
        }
    }

    fn approval_failure(&self, seat: &str) -> Option<String> {
        if self.is_stand_in(seat) {
            return None;
        }
        let observed = crate::observed_provider::observed_this_call(seat);
        if let Some(why) = crate::observed_provider::shares_identity(
            seat,
            Some(&observed.providers),
            &[],
            self.creator_providers,
        ) {
            return Some(format!("observed calling the work's provider: {why}"));
        }
        // (core#2128) No shared provider seen is not independence: a launch with no receipt, or
        // one the gateway did not observe (no lease), may have called anything. Only when the
        // work's own providers are observed is there anything to be independent of.
        (!self.creator_providers.is_empty() && observed.known().is_none())
            .then(|| UNOBSERVED_JUDGE_LAUNCH.to_string())
    }

    fn stand_in(&self) -> Option<&str> {
        self.stand_in.map(|c| c.key.as_str())
    }
}

/// (DES-RULE-CHECK-001) The rule-check judge seats: never a creator's key or any binary a creator
/// may run (quote-aware), nor this unit's own authors or launch-excluded seats; no fallback. With
/// none, the reason.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rule_judge_seats(
    creators: &[String],
    creator_bins: Option<&[String]>,
    creator_providers: &[crate::observed_provider::Provider],
    exclude_seats: &[String],
    authored_by: &[String],
    authored_binaries: &[String],
    pool: &[crate::AgenticCli],
    registry: &[crate::AgenticCli],
    no_agent_creator: bool,
) -> (Vec<String>, Option<String>) {
    // (coordinator decision 2026-11-06) A run whose record shows no agent creator at all
    // ([`no_agent_wrote_code`]): evaluator ≠ creator holds vacuously, so any eligible seat may judge
    // (the launch exclusions and this unit's own authors still apply).
    let creator_bins = creator_bins.or(no_agent_creator.then_some(&[][..]));
    match creator_bins {
        _ if creators.is_empty() && !no_agent_creator => (
            Vec::new(),
            Some("the work's creators are not known, so no judge can be shown distinct from them".into()),
        ),
        None => (
            Vec::new(),
            Some("a creator of this work has no recorded binary, so no judge can be shown distinct from it".into()),
        ),
        Some(bins) => {
            let mut ids: std::collections::BTreeSet<String> = bins
                .iter()
                .chain(authored_binaries)
                .map(|b| crate::validator::normalize_identity(b))
                .collect();
            for k in creators.iter().chain(authored_by) {
                match registry.iter().find(|c| &c.key == k) {
                    Some(c) => ids.extend(record_identities(c)),
                    None => {
                        ids.insert(crate::validator::normalize_identity(k));
                    }
                }
            }
            // (DES-RULE-CHECK-001 rev 2, A.3) A launch-excluded seat is excluded by identity too:
            // an alias of it running the same binary is the same seat.
            ids.extend(excluded_identities(exclude_seats, registry));
            let excluded: Vec<String> = creators
                .iter()
                .chain(exclude_seats)
                .chain(authored_by)
                .cloned()
                .collect();
            let mut keys: Vec<String> = pool
                .iter()
                .filter(|c| {
                    crate::observed_provider::shares_identity(&c.key, Some(&[]), &excluded, &[])
                        .is_none()
                        && !c.headless_invocation.trim().is_empty()
                        && c.seat_eligible_for_work
                        && record_identities(c).iter().all(|i| !ids.contains(i))
                })
                .map(|c| c.key.clone())
                .collect();
            keys.sort_by_cached_key(|seat| rule_provider_history(seat, creator_providers));
            let why = keys.is_empty().then(|| {
                if creators.is_empty() {
                    "no signed-in judge seat on the run's roster".to_string()
                } else {
                    format!(
                        "no signed-in judge seat distinct from the work's creators [{}] on the \
                         run's roster",
                        creators.join(", ")
                    )
                }
            });
            (keys, why)
        }
    }
}

/// (DES-STANDIN-001 §3.6, T-R9, core#1944, core#1949) The rule judge's stand-in: when it may
/// stand in (`may_stand_in`: the work's provenance is known), the judge stand-in the run's actor
/// offered this unit
/// ([`crate::standin::judge_offer`]: consented, stand-in-aware, not reduced, base not benched)
/// judges the rules, as the same binding, so it is one helper whichever check it does. Its record
/// is its base's, keyed by the binding: the base's exact invocation, and its identities for
/// `judge_ids`, so a council never seats the base on a row it ruled. `None` when there is no offer,
/// or its base has no record, launches nothing, is not eligible for work, or is a seat the launch
/// excluded from this unit (a stand-in fills a shortage, never the person's exclusion).
fn rule_judge_stand_in(
    offer: Option<&crate::standin::StandInBinding>,
    may_stand_in: bool,
    exclude_seats: &[String],
    pool: &[crate::AgenticCli],
    registry: &[crate::AgenticCli],
) -> Option<crate::AgenticCli> {
    let b = offer.filter(|_| may_stand_in)?;
    let base = crate::standin::base_record(pool, registry, &b.key)?;
    if base.headless_invocation.trim().is_empty() || !base.seat_eligible_for_work {
        return None;
    }
    let excluded = excluded_identities(exclude_seats, registry);
    if exclude_seats
        .iter()
        .any(|k| wicked_apps_core::spawn::seat_id::credential(k) == b.base)
        || record_identities(base).iter().any(|i| excluded.contains(i))
    {
        return None;
    }
    let mut seat = base.clone();
    seat.key = b.key.clone();
    seat.headless_invocation = crate::standin::binding_invocation(b, &seat.headless_invocation)?;
    Some(seat)
}

/// (DES-RULE-CHECK-001 rev 2, A.3) Every identity the `exclude_seats` keys may execute: each one's
/// registry record (by key, then by its cli key), and the key itself.
pub(crate) fn excluded_identities(
    exclude_seats: &[String],
    registry: &[crate::AgenticCli],
) -> std::collections::BTreeSet<String> {
    let mut ids = std::collections::BTreeSet::new();
    for k in exclude_seats {
        let cli = wicked_apps_core::spawn::seat_cli_key(k);
        if let Some(c) = registry
            .iter()
            .find(|c| &c.key == k)
            .or_else(|| registry.iter().find(|c| c.key == cli))
        {
            ids.extend(record_identities(c));
        }
        ids.insert(crate::validator::normalize_identity(k));
    }
    ids
}

/// (DES-RULE-CHECK-001 rev 2, A.3) Whether a seat's identity can be verified: the first executable
/// its invocation launches IS its declared `binary` (or its ACP carrier's CLI) AND that is one of
/// the CLIs the engine ships ([`shipped_identities`]). A launcher script, a shell or `env`, or a
/// record that merely declares its own wrapper as its binary is not seen through (codex r1), so it
/// cannot be shown distinct from anyone.
pub(crate) fn launches_its_own_binary(c: &crate::AgenticCli, launched: &str) -> bool {
    if launched.is_empty() || !shipped_identities().contains(launched) {
        return false;
    }
    let carrier = c.acp.as_ref().map(|a| {
        let b = crate::validator::normalize_identity(&a.binary);
        b.strip_suffix("-agent-acp")
            .or_else(|| b.strip_suffix("-acp"))
            .unwrap_or(&b)
            .to_string()
    });
    crate::validator::normalize_identity(&c.binary) == launched
        || carrier.as_deref() == Some(launched)
}

/// The identities of the CLIs the engine ships (each built-in record's binary and its ACP carrier's
/// CLI): the only identities a rule council can verify.
fn shipped_identities() -> &'static std::collections::BTreeSet<String> {
    static SHIPPED: std::sync::OnceLock<std::collections::BTreeSet<String>> =
        std::sync::OnceLock::new();
    SHIPPED.get_or_init(|| {
        wicked_council::registry::builtin()
            .iter()
            .flat_map(record_identities)
            .filter(|i| !i.is_empty())
            .collect()
    })
}

/// The council port of the settle step: production sends [`crate::command::Command::ConveneRuleCouncil`]
/// to the actor ([`ActorDisputeCouncil`]); tests inject a fake. The host slot (`lock`) is MOVED in:
/// the council drops it only after its last ballot, whether or not the caller is still waiting.
pub(crate) trait DisputeCouncil: Sync {
    /// Charge one rule council to the run, DURABLY, before it starts: `Ok(true)` when the run had
    /// one left of its [`crate::rule_check::RUN_COUNCILS`] (now spent, whatever becomes of this
    /// attempt), `Ok(false)` when it had none.
    fn reserve(&self, run_id: &str, ord: u32) -> Result<bool, String>;
    fn convene(
        &self,
        req: crate::decision::DecisionRequest,
        clis: Vec<crate::AgenticCli>,
        size: usize,
        lock: HostCouncilLock,
        deadline: std::time::Instant,
    ) -> DisputeOutcome;
}

/// What a rule council came back with.
#[derive(Debug)]
pub(crate) enum DisputeOutcome {
    Ruled(crate::decision::DecisionVerdict),
    Failed(String),
    /// No answer by the deadline plus [`crate::rule_check::COUNCIL_REPLY_GRACE`]: the late result
    /// is dropped.
    TimedOut,
}

/// The production rule council: the engine's council machinery over the actor's channel
/// (`Command::ConveneRuleCouncil`), with a wait bounded by the council's own deadline.
pub(crate) struct ActorDisputeCouncil {
    pub tx: std::sync::mpsc::Sender<crate::command::Command>,
}

impl DisputeCouncil for ActorDisputeCouncil {
    fn reserve(&self, run_id: &str, ord: u32) -> Result<bool, String> {
        let (reply, rx) = std::sync::mpsc::channel();
        self.tx
            .send(crate::command::Command::ReserveRuleCouncil {
                run_id: run_id.to_string(),
                ord,
                reply,
            })
            .map_err(|_| "the engine stopped".to_string())?;
        match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(r) => r.map_err(|e| format!("{e:#}")),
            Err(_) => Err("the engine did not answer the council reservation".into()),
        }
    }

    fn convene(
        &self,
        req: crate::decision::DecisionRequest,
        clis: Vec<crate::AgenticCli>,
        size: usize,
        lock: HostCouncilLock,
        deadline: std::time::Instant,
    ) -> DisputeOutcome {
        let (reply, rx) = std::sync::mpsc::channel();
        if self
            .tx
            .send(crate::command::Command::ConveneRuleCouncil {
                req,
                clis,
                size,
                deadline,
                lock,
                reply,
            })
            .is_err()
        {
            return DisputeOutcome::Failed("the engine stopped".into());
        }
        let wait = (deadline + crate::rule_check::COUNCIL_REPLY_GRACE)
            .saturating_duration_since(std::time::Instant::now());
        match rx.recv_timeout(wait) {
            Ok(Ok(v)) => DisputeOutcome::Ruled(v),
            Ok(Err(e)) => DisputeOutcome::Failed(format!("{e:#}")),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => DisputeOutcome::TimedOut,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                DisputeOutcome::Failed("the engine dropped the council reply".into())
            }
        }
    }
}

/// (DES-RULE-CHECK-001 rev 2, A.6) The host-wide rule-council slot: an advisory lock on a FIXED
/// absolute path every daemon on the host shares (`/tmp`, never the per-user `$TMPDIR`; on Windows
/// `%ProgramData%`), so one rule council runs at a time on the host. A host where the lock cannot
/// be established convenes NO rule council (codex r1: a per-process fallback would let two daemons
/// run councils at once) — the dispute holds. Released when dropped (the file closes).
pub(crate) struct HostCouncilLock {
    _file: std::fs::File,
}

/// Why the host slot was not taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SlotRefused {
    /// Another rule council held it until the deadline.
    Busy,
    /// The lock file could not be opened or locked: no host-wide exclusion can be shown.
    Unavailable(String),
}

impl HostCouncilLock {
    /// (core#1289) How long a council with no budget of its own (`Core::convene_decision`) waits
    /// for the host slot before it is refused.
    pub(crate) const ADMISSION_WAIT: Duration = Duration::from_secs(15 * 60);

    /// The host lock's path: every council on the host (rule and team councils, and
    /// `Core::convene_decision`) is admitted through it (core#1289). Under `cargo test` it is this
    /// test process's own file, so a test never waits on a live daemon's council.
    pub(crate) fn host_path() -> std::path::PathBuf {
        if cfg!(test) {
            std::env::temp_dir().join(format!(
                "wicked-council-slot-test-{}.lock",
                std::process::id()
            ))
        } else if cfg!(windows) {
            std::env::var_os("ProgramData")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::path::PathBuf::from(r"C:\ProgramData"))
                .join("wicked-rule-council.lock")
        } else {
            std::path::PathBuf::from("/tmp/wicked-rule-council.lock")
        }
    }

    /// Take the slot at `path`, waiting no later than `deadline`.
    pub(crate) fn acquire_until(
        path: &std::path::Path,
        deadline: std::time::Instant,
    ) -> Result<HostCouncilLock, SlotRefused> {
        // (codex r2) Never follow a link and never block on a special file (a FIFO planted at the
        // path would hang this worker thread before any deadline): open non-blocking, no-follow,
        // and accept only a regular file.
        let open = |write: bool| {
            let mut o = std::fs::OpenOptions::new();
            o.read(true);
            if write {
                o.write(true).create(true).truncate(false);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            o.open(path)
        };
        let file = open(true)
            // Another user's file on a shared /tmp: a read-only handle locks as well.
            .or_else(|_| open(false))
            .map_err(|e| SlotRefused::Unavailable(format!("{}: {e}", path.display())))?;
        match file.metadata() {
            Ok(m) if m.is_file() => {}
            Ok(_) => {
                return Err(SlotRefused::Unavailable(format!(
                    "{} is not a regular file",
                    path.display()
                )))
            }
            Err(e) => return Err(SlotRefused::Unavailable(format!("{}: {e}", path.display()))),
        }
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(HostCouncilLock { _file: file }),
                Err(std::fs::TryLockError::WouldBlock) => {}
                Err(std::fs::TryLockError::Error(e)) => {
                    return Err(SlotRefused::Unavailable(format!("{}: {e}", path.display())))
                }
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return Err(SlotRefused::Busy);
            }
            // (codex r2 on #1771) Never sleep past the deadline: a retry long after it would take
            // a slot freed only once the caller's budget was spent.
            std::thread::sleep(Duration::from_millis(200).min(deadline - now));
        }
    }
}

/// What the settle step may use: the council (and its run budget) and the host slot's path.
pub(crate) struct CouncilCtx<'a> {
    pub council: &'a dyn DisputeCouncil,
    pub lock_path: &'a std::path::Path,
}

/// (DES-RULE-CHECK-001 rev 2, A.3) The seats a rule council may draw for a dispute, each party
/// excluded BY KEY AND BY IDENTITY, with no fallback in any mode: the work's creators and
/// `authored_by` (with every binary they ran), every `exclude_seats` key (resolved), the rule judge
/// that ruled the row (`judge_ids`, recorded when it ruled), and the reviewer (its launched
/// identities). Only a seat whose launched executable IS its declared binary or carrier sits. An
/// identity that cannot be established is `identity_unknown`; fewer than three seats left is
/// `seats_benched` — no council is convened either way.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn rule_council_seats(
    creators: &[String],
    creator_bins: Option<&[String]>,
    exclude_seats: &[String],
    authored_by: &[String],
    authored_binaries: &[String],
    judge: (Option<&str>, &[String]),
    reviewer: (Option<&str>, Option<&str>),
    recorded: Option<&[crate::rule_check::RulePosition]>,
    registry: &[crate::AgenticCli],
    no_agent_creator: bool,
) -> Result<Vec<crate::AgenticCli>, String> {
    let seats = rule_council_candidates(
        creators,
        creator_bins,
        &[],
        exclude_seats,
        authored_by,
        authored_binaries,
        judge,
        reviewer,
        recorded,
        registry,
        no_agent_creator,
    )?;
    if seats.len() < crate::decision::RULE_COUNCIL_SIZE {
        return Err(too_few_council_seats(&seats));
    }
    Ok(seats)
}

/// [`rule_council_seats`] before its quorum check: every seat distinct from every party, however
/// few (core#1379: a hold names them). `Err` only for an identity that cannot be established.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rule_council_candidates(
    creators: &[String],
    creator_bins: Option<&[String]>,
    creator_providers: &[crate::observed_provider::Provider],
    exclude_seats: &[String],
    authored_by: &[String],
    authored_binaries: &[String],
    judge: (Option<&str>, &[String]),
    reviewer: (Option<&str>, Option<&str>),
    recorded: Option<&[crate::rule_check::RulePosition]>,
    registry: &[crate::AgenticCli],
    no_agent_creator: bool,
) -> Result<Vec<crate::AgenticCli>, String> {
    let unknown = |why: &str| Err(format!("identity_unknown: {why}"));
    // A carried dispute's parties are the seats that READ it, as they launched then (recorded on
    // the readings): a seat key that now launches something else must not readmit them.
    if let Some(r) = recorded {
        if let Some(p) = r.iter().find(|p| p.ids.is_empty()) {
            return unknown(&format!(
                "the {} `{}` this dispute was recorded with has no recorded identity",
                p.by, p.seat
            ));
        }
    }
    // (codex r2) A launch-excluded seat is a party only by its identity: one whose record cannot
    // be found, or whose launch cannot be verified, cannot be shown absent from the council.
    for k in exclude_seats {
        let cli = wicked_apps_core::spawn::seat_cli_key(k);
        match registry
            .iter()
            .find(|c| &c.key == k)
            .or_else(|| registry.iter().find(|c| c.key == cli))
        {
            Some(c) if launches_its_own_binary(c, &invocation_identity(&c.headless_invocation)) => {
            }
            _ => {
                return unknown(&format!(
                    "the launch-excluded seat `{k}` cannot be verified"
                ))
            }
        }
    }
    // (coordinator decision 2026-11-06) No agent creator at all: no seat is the creator.
    if creators.is_empty() && !no_agent_creator {
        return unknown("the work's creators are not known");
    }
    let Some(bins) = creator_bins.or(no_agent_creator.then_some(&[][..])) else {
        return unknown("a creator of this work has no recorded binary");
    };
    // Every binary an author ran must be a CLI the engine can name: a creator launched through a
    // wrapper could be running any CLI underneath (codex r1).
    if let Some(b) = bins
        .iter()
        .chain(authored_binaries)
        .map(|b| crate::validator::normalize_identity(b))
        .find(|b| !shipped_identities().contains(b))
    {
        return unknown(&format!(
            "an author of this work ran `{b}`, which is no shipped CLI"
        ));
    }
    let (judge_key, judge_ids) = judge;
    if judge_ids.is_empty() {
        return unknown("the rule judge's identity was not recorded when it ruled");
    }
    let Some(rev_key) = reviewer.0.filter(|k| !k.is_empty()) else {
        return unknown("the reviewer's seat is not recorded");
    };
    // The reviewer's ACTUAL launch (an `assigned_invocation` overrides its record): its first
    // executable must be a registered CLI's declared binary or carrier — that CLI is then a party
    // too. Anything else (a launcher script) cannot be seen through: no council.
    let rev_launched = launched_identity(rev_key, reviewer.1.map(str::to_string));
    let Some(rev_ran) = registry
        .iter()
        .find(|c| launches_its_own_binary(c, &rev_launched))
    else {
        return unknown(&format!(
            "the reviewer `{rev_key}` ran `{rev_launched}`, which is no shipped CLI"
        ));
    };
    let mut ids: std::collections::BTreeSet<String> = bins
        .iter()
        .chain(authored_binaries)
        .map(|b| crate::validator::normalize_identity(b))
        .collect();
    for k in creators.iter().chain(authored_by) {
        match registry.iter().find(|c| &c.key == k) {
            Some(c) => ids.extend(record_identities(c)),
            None => {
                ids.insert(crate::validator::normalize_identity(k));
            }
        }
    }
    ids.extend(excluded_identities(exclude_seats, registry));
    ids.extend(judge_ids.iter().cloned());
    ids.extend(launched_identities(rev_key, reviewer.1.map(str::to_string)));
    ids.extend(record_identities(rev_ran));
    for p in recorded.unwrap_or_default() {
        ids.extend(p.ids.iter().cloned());
    }
    ids.remove("");
    let mut keys: Vec<&str> = Vec::new();
    for k in creators
        .iter()
        .chain(authored_by)
        .chain(exclude_seats)
        .map(String::as_str)
        .chain(judge_key)
        .chain([rev_key, rev_ran.key.as_str()])
        .chain(recorded.unwrap_or_default().iter().map(|p| p.seat.as_str()))
    {
        keys.push(k);
        keys.push(wicked_apps_core::spawn::seat_cli_key(k));
    }
    let mut seats: Vec<crate::AgenticCli> = registry
        .iter()
        .filter(|c| {
            c.enabled_for_council
                && !keys.contains(&c.key.as_str())
                && !keys.contains(&wicked_apps_core::spawn::seat_cli_key(&c.key))
                && launches_its_own_binary(c, &invocation_identity(&c.headless_invocation))
                && record_identities(c).iter().all(|i| !ids.contains(i))
        })
        .cloned()
        .collect();
    // (core#1288) A seen-sharing seat cannot sit as an independent council member.
    seats.retain(|c| {
        crate::observed_provider::shares_identity(&c.key, None, creators, creator_providers)
            .is_none()
    });
    Ok(seats)
}

/// (crew#972, two seats) The ONE arbiter of a dispute no three-seat council can sit for, with its
/// footing for the record: the first seat distinct from every party (`candidates`), else the rule
/// judge's own seat (`judge`, a registry record) when it is none of the work's creators, authors
/// or launch-excluded seats — it then reads the reviewer's argument beside its own. `None`: no
/// arbiter (the hold stands).
#[allow(clippy::too_many_arguments)]
fn dispute_arbiter(
    candidates: &[crate::AgenticCli],
    judge: Option<&str>,
    creators: &[String],
    authored_by: &[String],
    exclude_seats: &[String],
    author_bins: &[&str],
    registry: &[crate::AgenticCli],
    pool: &[crate::AgenticCli],
    creator_providers: &[crate::observed_provider::Provider],
) -> Option<(crate::AgenticCli, String)> {
    use wicked_apps_core::spawn::seat_cli_key;
    if let Some(c) = candidates.first() {
        return Some((c.clone(), format!("{} (distinct from every party)", c.key)));
    }
    let judge = judge?;
    if crate::observed_provider::shares_identity(judge, None, creators, creator_providers).is_some()
    {
        return None;
    }
    if !pool.is_empty() && !pool.iter().any(|c| c.key == judge) {
        return None;
    }
    let party = |k: &str| k == judge || seat_cli_key(k) == seat_cli_key(judge);
    if creators
        .iter()
        .chain(authored_by)
        .chain(exclude_seats)
        .any(|k| party(k))
    {
        return None;
    }
    let seat = registry
        .iter()
        .find(|c| c.key == judge && c.enabled_for_council)?;
    // (codex on #1526) …by identity too: a creator, author or launch-excluded seat registered
    // under another key, or a binary an author ran, that IS what this seat launches.
    let id = crate::validator::seat_identity(seat);
    let excluded_ids: Vec<String> = creators
        .iter()
        .chain(authored_by)
        .chain(exclude_seats)
        .map(|k| crate::validator::excluded_identity(k, registry))
        .chain(
            author_bins
                .iter()
                .map(|b| crate::validator::normalize_identity(b)),
        )
        .collect();
    if excluded_ids.contains(&id) {
        return None;
    }
    Some((
        seat.clone(),
        format!(
            "{} (it judged the rule; no seat distinct from every party, and it built none of the \
             work)",
            seat.key
        ),
    ))
}

/// (core#1379) A POL-2101 record part that is not settled, in words.
fn record_part_words(part: crate::rule_check::RuleStatus) -> &'static str {
    use crate::rule_check::RuleStatus::*;
    match part {
        Broken => "broken",
        NotApplicable => "not applicable by a reading, not by a recorded fact",
        Waived => "waived by your instruction, which you confirm",
        Unchecked | Disputed => "not ruled",
        Kept | Skipped | Deferred => "not settled",
    }
}

/// (core#1379) The quorum refusal, naming the seats that are distinct from every party.
fn too_few_council_seats(seats: &[crate::AgenticCli]) -> String {
    let named: Vec<&str> = seats.iter().map(|c| c.key.as_str()).collect();
    format!(
        "seats_benched: {} seat(s) distinct from every party ({}), a rule council needs {}",
        seats.len(),
        if named.is_empty() {
            "none".to_string()
        } else {
            named.join(", ")
        },
        crate::decision::RULE_COUNCIL_SIZE
    )
}

/// (core#1379) The parties to a rule dispute, in words, for a hold that says why no council sat:
/// each seat key once, with what made it a party (built the work, judged the rule, reviewed the
/// step, excluded at launch).
fn council_parties(
    creators: &[String],
    authored_by: &[String],
    exclude_seats: &[String],
    positions: &[crate::rule_check::RulePosition],
    reviewer: &str,
    reviewer_ran: Option<&str>,
    registry: &[crate::AgenticCli],
) -> String {
    let mut parties: Vec<(String, Vec<&str>)> = Vec::new();
    let mut add = |key: &str, why: &'static str| {
        let key = wicked_apps_core::spawn::seat_cli_key(key).to_string();
        if key.is_empty() {
            return;
        }
        match parties.iter_mut().find(|(k, _)| *k == key) {
            Some((_, w)) if !w.contains(&why) => w.push(why),
            Some(_) => {}
            None => parties.push((key, vec![why])),
        }
    };
    for k in creators.iter().chain(authored_by) {
        add(k, "built the work");
    }
    // The readings the dispute is between, as recorded (a carried dispute keeps the seats that
    // read it then, whatever runs now).
    // Each reading's recorded identities too, where they name a registry seat: a seat whose CLI
    // the judge or the reviewer actually ran is a party by identity.
    for p in positions {
        let judge = p.by == crate::rule_check::BY_RULE_JUDGE;
        add(
            &p.seat,
            if judge {
                "judged the rule"
            } else {
                "reviewed the step"
            },
        );
        for id in &p.ids {
            if id != wicked_apps_core::spawn::seat_cli_key(&p.seat)
                && registry.iter().any(|c| &c.key == id)
            {
                add(
                    id,
                    if judge {
                        "was what the rule judge ran"
                    } else {
                        "was what the reviewer launched"
                    },
                );
            }
        }
    }
    add(reviewer, "reviewed the step");
    if let Some(k) = reviewer_ran {
        add(k, "was what the reviewer launched");
    }
    for k in exclude_seats {
        add(k, "was excluded at launch");
    }
    parties
        .iter()
        .map(|(k, w)| format!("{k} {}", w.join(" and ")))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Every identity the reviewer of `input` may have executed, as it launched (its
/// `assigned_invocation` overrides its record): empty when its launch cannot be verified.
fn reviewer_identities(input: &StepInput, registry: &[crate::AgenticCli]) -> Vec<String> {
    let Some(key) = input.unit.assigned_cli.as_deref().filter(|k| !k.is_empty()) else {
        return Vec::new();
    };
    let inv = input.unit.assigned_invocation.clone();
    let launched = launched_identity(key, inv.clone());
    let Some(ran) = registry
        .iter()
        .find(|c| launches_its_own_binary(c, &launched))
    else {
        return Vec::new();
    };
    let mut ids = launched_identities(key, inv);
    for i in record_identities(ran) {
        if !ids.contains(&i) {
            ids.push(i);
        }
    }
    ids
}

/// (DES-RULE-CHECK-001 rev 2) The judge identities a fresh judge row records: its seat's every
/// identity, or none when the seat cannot be verified (then no council can be shown distinct from
/// it, and a dispute on the row is `identity_unknown`).
fn stamp_judge_ids(report: &mut crate::rule_check::RuleCheckReport, pool: &[crate::AgenticCli]) {
    for r in report
        .rows
        .iter_mut()
        .filter(|r| r.how == crate::rule_check::RuleHow::Judge)
    {
        // (core#1949) POL-2101's record part's judge, when another seat, ruled too. Every judge's
        // identity is established, or none is recorded (a council then refuses: identity_unknown).
        let records: Option<Vec<&crate::AgenticCli>> = r
            .judges()
            .map(|j| {
                pool.iter().find(|c| c.key == j).filter(|c| {
                    launches_its_own_binary(c, &invocation_identity(&c.headless_invocation))
                })
            })
            .collect();
        let mut ids: Vec<String> = Vec::new();
        for c in records.unwrap_or_default() {
            for id in record_identities(c) {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        r.judge_ids = ids;
    }
}

/// (DES-RULE-CHECK-001 rev 2, A.1-A.6) The settle step: read the reviewer's own rule positions from
/// its whole output, record them on every row, and put each DISPUTED judge reading (exactly one side
/// says BROKEN) to a rule council — at most [`crate::rule_check::ATTEMPT_COUNCILS`] this attempt, one
/// at a time, within the run's [`crate::rule_check::RUN_COUNCILS`], each inside one absolute
/// deadline that the host slot, the seat permits and every ballot are measured against. A ruling
/// stands only on consensus of the votes that pass the bars; anything short of one is `disputed`
/// and holds. A reviewer capture the runner cut holds every judge row it could have disputed.
#[allow(clippy::too_many_arguments)]
fn settle_rule_disputes(
    report: &mut crate::rule_check::RuleCheckReport,
    input: &StepInput,
    reviewer_output: &str,
    rules: &[wicked_governance::ConformanceRule],
    facts: &wicked_governance::JobFacts,
    change: &crate::rule_check::Change,
    floor_text: Option<&str>,
    instructions: Option<&str>,
    creators: &[String],
    creator_bins: Option<&[String]>,
    creator_providers: &[crate::observed_provider::Provider],
    registry: &[crate::AgenticCli],
    pool: &[crate::AgenticCli],
    council: Option<&CouncilCtx<'_>>,
    emit_delta: &DeltaSink,
    no_agent_creator: bool,
) {
    use crate::rule_check::{
        disputed_row, positions_of, Answer, RuleCouncil, RuleOrigin, RulePosition, RuleStatus,
        RuleVerdict, BY_REVIEWER,
    };
    let reviewer_seat = input.unit.assigned_cli.clone().unwrap_or_default();
    // (core#1379) The registry seat the reviewer's launch actually ran (a party too, by identity).
    let reviewer_ran: Option<String> = registry
        .iter()
        .find(|c| {
            launches_its_own_binary(
                c,
                &launched_identity(&reviewer_seat, input.unit.assigned_invocation.clone()),
            )
        })
        .map(|c| c.key.clone())
        .filter(|k| {
            wicked_apps_core::spawn::seat_cli_key(k)
                != wicked_apps_core::spawn::seat_cli_key(&reviewer_seat)
        });
    let ids: Vec<&str> = report.rows.iter().map(|r| r.rule_id.as_str()).collect();
    let positions = crate::rule_check::seat_positions(reviewer_output, &ids);
    for r in report.rows.iter_mut() {
        r.reviewer = positions.by_id.get(&r.rule_id).map(|a| RulePosition {
            by: BY_REVIEWER.into(),
            seat: reviewer_seat.clone(),
            status: a.status,
            cite: a.cite.clone(),
            ids: Vec::new(),
        });
    }
    if positions.cut {
        let cut = Answer {
            status: RuleStatus::Unchecked,
            cite: "its output was cut".into(),
        };
        for r in report.rows.iter_mut().filter(|r| {
            r.origin == Some(RuleOrigin::Judge)
                && r.blocking != Some(false)
                && matches!(r.status, RuleStatus::Kept | RuleStatus::NotApplicable)
        }) {
            let pos = positions_of(r, &reviewer_seat, &cut);
            *r = disputed_row(
                r,
                RuleCouncil {
                    positions: pos,
                    reason: Some(
                        "incomplete_evidence: the reviewer's output was cut, so its rule positions \
                         can't be read whole"
                            .into(),
                    ),
                    ..Default::default()
                },
            );
        }
        return;
    }
    let paths: Vec<&str> = change.paths.iter().map(|(p, _)| p.as_str()).collect();
    // The disputes to settle: this attempt's (judge vs this reviewer), then those carried open from
    // the last attempt on the same evidence (on their recorded readings: the dispute stands until a
    // council settles it or the person skips it, whatever this reviewer wrote).
    // The reviewer as it launched this attempt: recorded on each reading it gives a dispute, so a
    // carried dispute keeps it out of a later council whatever its seat key launches then.
    let reviewer_ids = reviewer_identities(input, registry);
    let mut work: Vec<(usize, RuleVerdict, Vec<RulePosition>, bool)> = Vec::new();
    for i in crate::rule_check::disputes(report, &positions) {
        let row = report.rows[i].clone();
        if let Some(reading) = positions.by_id.get(&row.rule_id) {
            let mut pos = positions_of(&row, &reviewer_seat, reading);
            if let Some(p) = pos.iter_mut().find(|p| p.by == BY_REVIEWER) {
                p.ids = reviewer_ids.clone();
            }
            work.push((i, row, pos, false));
        }
    }
    for i in crate::rule_check::carried(report) {
        let carried = &report.rows[i];
        if let (Some(base), Some(c)) = (
            crate::rule_check::judge_reading(carried),
            carried.council.as_ref(),
        ) {
            work.push((i, base, c.positions.clone(), true));
        }
    }
    for (i, row, pos, was_carried) in work {
        // (core#1379) Who could sit, worked out before any bar: every hold records them, and a
        // roster too short for a council says so, naming the seats and the parties.
        let candidates = rule_council_candidates(
            creators,
            creator_bins,
            creator_providers,
            &input.unit.exclude_seats,
            &input.unit.authored_by,
            &input.unit.authored_binaries,
            (row.judge.as_deref(), &row.judge_ids),
            (
                input.unit.assigned_cli.as_deref(),
                input.unit.assigned_invocation.as_deref(),
            ),
            was_carried.then_some(pos.as_slice()),
            registry,
            no_agent_creator,
        )
        // (codex on #1526) Only seats of the run's own pool can sit: deciding council-or-arbiter
        // on the whole registry asked a three-seat council the actor's roster then emptied.
        .map(|s| {
            s.into_iter()
                .filter(|c| pool.is_empty() || pool.iter().any(|p| p.key == c.key))
                .collect::<Vec<_>>()
        });
        let parties = council_parties(
            creators,
            &input.unit.authored_by,
            &input.unit.exclude_seats,
            &pos,
            &reviewer_seat,
            reviewer_ran.as_deref(),
            registry,
        );
        // The seats left, when too few for a council: the refusal names them (they are a superset
        // of the voters the actor would seat, which it narrows to the run's unbenched roster).
        let too_few: Option<(String, Vec<String>)> = match &candidates {
            Ok(s) if s.len() < crate::decision::RULE_COUNCIL_SIZE => Some((
                format!("{}; the parties: {parties}", too_few_council_seats(s)),
                s.iter().map(|c| c.key.clone()).collect(),
            )),
            _ => None,
        };
        let hold_with = |why: String, eligible: Vec<String>| {
            disputed_row(
                &row,
                RuleCouncil {
                    positions: pos.clone(),
                    reason: Some(why),
                    eligible,
                    ..Default::default()
                },
            )
        };
        let hold = |why: String| hold_with(why, Vec::new());
        // (core#1949) POL-2101's two parts ruled by two seats (the record part by the judge
        // stand-in once the change's judge was lost): no council is drawn for it, and it holds.
        if row.record_judge.is_some() {
            report.rows[i] = hold(
                "identity_unknown: the rule's change and its step records were judged by two \
                 different helpers, so no council can be shown independent of both"
                    .into(),
            );
            continue;
        }
        let Some(ctx) = council else {
            report.rows[i] = hold("error: this path convenes no rule council".into());
            continue;
        };
        if report.councils >= crate::rule_check::ATTEMPT_COUNCILS {
            report.rows[i] = hold(format!(
                "cap: this gate attempt has convened its {} rule councils",
                crate::rule_check::ATTEMPT_COUNCILS
            ));
            continue;
        }
        if row.evidence_complete != Some(true) {
            let why = match row.record_unsettled {
                // (core#1379) POL-2101's record part, judged apart from the change, is what keeps
                // the row from a council: a council is shown only the change, so it could never
                // overturn a record verdict it did not see. Said as that, not as a cut diff.
                Some(part) => format!(
                    "record_unsettled: the rule's record part (the step records) is {}, and a \
                     rule council is shown only the change, so no council can rule on it",
                    record_part_words(part)
                ),
                None => "incomplete_evidence: the rule judge saw only part of the change, and \
                         partial evidence cannot settle a rule"
                    .to_string(),
            };
            report.rows[i] = hold(why);
            continue;
        }
        let Some(rule) = rules.iter().find(|r| r.id == row.rule_id) else {
            report.rows[i] = hold("error: the rule is no longer in force as it was judged".into());
            continue;
        };
        // (crew#972, two seats) Too few seats for a council: ONE arbiter settles it instead of a
        // hold. A seat distinct from every party first; else the rule judge's own seat, which read
        // the reviewer's argument only now, when it built none of the work. A creator never
        // arbitrates; with neither, the hold stands.
        let (seats, size, arbiter) = match (candidates, too_few) {
            (Err(why), _) => {
                report.rows[i] = hold(why);
                continue;
            }
            (Ok(s), Some((why, eligible))) => match dispute_arbiter(
                &s,
                row.judge.as_deref(),
                creators,
                &input.unit.authored_by,
                &input.unit.exclude_seats,
                creator_bins
                    .unwrap_or_default()
                    .iter()
                    .chain(&input.unit.authored_binaries)
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .as_slice(),
                registry,
                pool,
                creator_providers,
            ) {
                Some((seat, footing)) => (vec![seat], 1, Some(footing)),
                None => {
                    report.rows[i] = hold_with(why, eligible);
                    continue;
                }
            },
            (Ok(s), None) => (s, crate::decision::RULE_COUNCIL_SIZE, None),
        };
        // One absolute deadline from here: the host slot is taken on THIS thread (the unit's own
        // worker) before any council thread or envelope copy exists.
        let deadline = std::time::Instant::now() + crate::rule_check::COUNCIL_DEADLINE;
        let lock = match HostCouncilLock::acquire_until(ctx.lock_path, deadline) {
            Ok(l) => l,
            Err(SlotRefused::Busy) => {
                report.rows[i] = hold(
                    "timeout: the host's rule-council slot did not come free before the deadline"
                        .into(),
                );
                continue;
            }
            Err(SlotRefused::Unavailable(why)) => {
                report.rows[i] = hold(format!(
                    "error: the host's rule-council slot cannot be established ({why}), so no \
                     council can be shown to be the only one running"
                ));
                continue;
            }
        };
        let m = wicked_governance::match_rules(&[wicked_governance::MatchRule::from(rule)], facts)
            .into_iter()
            .next();
        // (F11) A machine rule no step scope selects: the council rules the judge's question.
        let note = m
            .as_ref()
            .map(|m| {
                crate::rule_check::match_note(m, crate::rule_check::CheckStage::Review)
                    + &crate::rule_check::machine_council_note(rule, m, change)
                    + crate::rule_check::pack_council_note(rule)
            })
            .unwrap_or_default();
        let request = |evidence: &crate::rule_check::Evidence| {
            crate::rule_check::dispute_request(
                &input.run_id,
                input.unit.ord,
                rule,
                &note,
                evidence,
                instructions,
                &pos,
            )
        };
        // (core#1789) A change too big for a ballot whole (a paged one), where the reviewer claims
        // the break the judge did not find, is put to the council on the files the reviewer's
        // BROKEN lines name; the voters' KEPT names one of those.
        let evidence = crate::rule_check::Evidence::of_change(&row, change, floor_text);
        let Some((req, shown)) = request(&evidence).map(|r| (r, None)).or_else(|| {
            let (scoped, shown) =
                crate::rule_check::Evidence::of_named_files(&row, change, floor_text, &pos)?;
            request(&scoped).map(|r| (r, Some(shown)))
        }) else {
            drop(lock);
            report.rows[i] = hold(
                "incomplete_evidence: the judge's evidence does not fit a council ballot whole, \
                 and it cannot be put to one on the files the reviewer named"
                    .into(),
            );
            continue;
        };
        let shown_paths: Option<Vec<&str>> = shown
            .as_ref()
            .map(|s| s.iter().map(String::as_str).collect());
        // Charged to the run durably BEFORE it starts: a council whose attempt is superseded or
        // whose result never folds is still spent.
        match ctx.council.reserve(&input.run_id, input.unit.ord) {
            Ok(true) => {}
            Ok(false) => {
                drop(lock);
                report.rows[i] = hold(format!(
                    "cap: the run has spent its {} rule councils",
                    crate::rule_check::RUN_COUNCILS
                ));
                continue;
            }
            Err(e) => {
                drop(lock);
                report.rows[i] = hold(format!("error: {e}"));
                continue;
            }
        }
        report.councils += 1;
        let outcome = with_floor_heartbeat(
            emit_delta,
            &match &arbiter {
                Some(a) => format!(
                    "rule dispute: settling {} with one arbiter: {a}",
                    row.rule_id
                ),
                None => format!(
                    "rule council: settling {} ({} seats)",
                    row.rule_id,
                    crate::decision::RULE_COUNCIL_SIZE
                ),
            },
            Duration::from_secs(60),
            || ctx.council.convene(req, seats, size, lock, deadline),
        );
        // The rule's own words an N/A must quote: its statement and criteria, never the header
        // the engine writes around them (`RULE <id> (<severity>, …)`).
        let rule_words = crate::rule_check::rule_words(rule);
        let bars = crate::rule_check::VoteBars {
            paths: shown_paths.as_deref().unwrap_or(&paths),
            rule_text: &rule_words,
            established: m
                .as_ref()
                .is_some_and(|m| crate::rule_check::council_established(rule, m)),
            instructions,
            arbiter: arbiter.is_some(),
        };
        report.rows[i] = match outcome {
            DisputeOutcome::Ruled(mut v) => {
                // (core#1379) Too few voters once the run's roster and benches were applied: the
                // refusal names who could sit (the council's own words) and the parties.
                if let Some(r) = v
                    .no_ruling_reason
                    .as_mut()
                    .filter(|r| r.starts_with("seats_benched"))
                {
                    r.push_str(&format!("; the parties: {parties}"));
                }
                let sat = v.seated == 1 && !v.votes.is_empty();
                let mut settled = crate::rule_check::settle(&row, pos.clone(), &v, &bars);
                // Named only when the arbiter actually sat (codex on #1526).
                if let (Some(a), Some(c), true) = (&arbiter, settled.council.as_mut(), sat) {
                    c.arbiter = Some(a.clone());
                }
                settled
            }
            DisputeOutcome::TimedOut => hold(format!(
                "timeout: the council gave no answer within {} s",
                (crate::rule_check::COUNCIL_DEADLINE + crate::rule_check::COUNCIL_REPLY_GRACE)
                    .as_secs()
            )),
            DisputeOutcome::Failed(e) => hold(format!("error: {e}")),
        };
        let r = &report.rows[i];
        engine_note(
            emit_delta,
            &format!(
                "rule council: {} {}",
                r.rule_id,
                match r.status {
                    RuleStatus::Disputed => format!("disputed ({})", r.reason),
                    s => format!(
                        "{} (settled by council {})",
                        s.as_wire(),
                        r.council.as_ref().map(|c| c.tally()).unwrap_or_default()
                    ),
                }
            ),
        );
    }
}

/// (SWAP 6) What the deliver step's rule check needs, resolved on the actor thread (it holds the
/// store): the rule store, the run's facts, the judge pool and the creators to keep out of it.
pub(crate) struct DeliveryRuleCtx {
    pub held_rules: Option<crate::assurance::bom::decisions::HeldRules>,
    pub run_id: String,
    pub db_path: String,
    pub project: Option<String>,
    pub repo: Option<String>,
    pub creators: Vec<String>,
    pub creator_bins: Option<Vec<String>>,
    pub creator_providers: Vec<crate::observed_provider::Provider>,
    pub exclude_seats: Vec<String>,
    pub pool: Vec<crate::AgenticCli>,
    pub registry: Vec<crate::AgenticCli>,
    pub runner: Arc<dyn StepRunner>,
    pub prior: Option<crate::rule_check::RuleCheckReport>,
    pub skips: Vec<crate::rule_check::RuleSkip>,
    pub instructions: String,
    pub deliver_tokens: Vec<String>,
    pub base: String,
    /// The rules the run's reviews deferred to delivery (their ids): the only rules checked here.
    pub deferred: Vec<String>,
    /// Where the deliver command writes the pull request text it publishes (title, a blank line,
    /// the body), handed to it as [`DELIVER_TEXT_ENV`].
    pub text_out: std::path::PathBuf,
}

/// (SWAP 6) The env var naming the file crew's deliver command writes the pull request text to
/// (title, blank line, body): the description it opened the PR with, or, on the run's existing PR,
/// that PR's title and description as GitHub holds them (e2e-1105 F4c). A delivery with no PR
/// description to show (a revision's comment, push-only, Azure DevOps) writes nothing.
pub(crate) const DELIVER_TEXT_ENV: &str = "WICKED_DELIVER_TEXT_OUT";

/// (core#1965) The stand-in the deliver step's rule check may run on: the run's judge offer
/// ([`crate::standin::judge_offer`]) on the first seat that authored the work and is on the pool
/// (the run's own seats, usable and not benched), as at review. Read from the run's store
/// READ-ONLY, off the actor, before the check: the deliver step runs alone, so no slot moves, and
/// the fold confirms the key against the same offer or drops every verdict it gave. `None` (the
/// rules hold, as before) when the work's authorship is not known or the run offers none.
fn delivery_judge_stand_in(ctx: &DeliveryRuleCtx) -> Option<crate::AgenticCli> {
    delivery_judge_binding(ctx).map(|(_, seat)| seat)
}

#[path = "delivery_rule_guard.rs"]
pub(crate) mod delivery_guard;

fn delivery_judge_binding(
    ctx: &DeliveryRuleCtx,
) -> Option<(crate::standin::StandInBinding, crate::AgenticCli)> {
    let store = wicked_apps_core::open_store_ro(Some(&ctx.db_path)).ok()?;
    let session = crate::domain::get_session(&store, &ctx.run_id).ok()??;
    let units = crate::domain::session_units(&store, &ctx.run_id).ok()?;
    let unit = units.get(session.unit_ix)?;
    let provenance_known = !ctx.creators.is_empty() && ctx.creator_bins.is_some();
    crate::standin::delivery_judge_units(&units, unit)
        .iter()
        .filter(|u| {
            ctx.pool
                .iter()
                .any(|c| Some(c.key.as_str()) == u.assigned_cli.as_deref())
        })
        .find_map(|u| {
            let offer = crate::standin::judge_offer(
                &session.assurance,
                u,
                session.attempt,
                &ctx.registry,
                &session.clis,
                &session.benched_seats,
            );
            rule_judge_stand_in(
                offer.as_ref(),
                provenance_known,
                &ctx.exclude_seats,
                &ctx.pool,
                &ctx.registry,
            )
            .zip(offer)
            .map(|(seat, binding)| (binding, seat))
        })
}

/// (SWAP 6) The deliver step's rule check: every rule deferred to delivery (by recorded fact,
/// [`crate::rule_check::delivery_only`]) judged against the pull request's text the delivery
/// handed back ([`DELIVER_TEXT_ENV`]; never a commit message), on a seat distinct from the
/// creators, or (core#1965) on the run's judge stand-in once no such seat is left, labelled as
/// one. Broken denies, unchecked holds, as at review; a check that cannot run names each
/// deferred rule unchecked ([`crate::rule_check::delivery_unchecked`]). `None` when no rule is
/// deferred to delivery.
pub(crate) fn delivery_rule_check(
    ctx: &DeliveryRuleCtx,
    _workdir: &std::path::Path,
) -> Option<crate::rule_check::RuleCheckReport> {
    // The text the delivery PUBLISHED, as its own command wrote it: never a commit message.
    let text = std::fs::read_to_string(&ctx.text_out)
        .ok()
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| {
            format!(
                "the delivery did not hand back the pull request text it published ({DELIVER_TEXT_ENV})"
            )
        });
    if !ctx.deferred.is_empty() && text.is_ok() {
        let _ = std::fs::remove_file(&ctx.text_out);
    }
    delivery_rule_check_on(ctx, text)
}

/// [`delivery_rule_check`] on a text already at hand: the one just published, or the exact one a
/// delivery that worked recorded ([`crate::published_delivery`]), when only the rules are asked
/// again. `Err` = why there is no text to judge: every deferred rule is held.
pub(crate) fn delivery_rule_check_on(
    ctx: &DeliveryRuleCtx,
    text: Result<String, String>,
) -> Option<crate::rule_check::RuleCheckReport> {
    if ctx.deferred.is_empty() {
        return None;
    }
    // Prior change checks never excuse a different PR-text check.
    let skips: Vec<_> = ctx
        .skips
        .iter()
        .filter(|s| s.carry_key.is_none())
        .cloned()
        .collect();
    // (e2e-1105 F4c) A check that cannot run still names each deferred rule as unchecked, so the
    // gate can be answered rule by rule: re-checked, or skipped with a reason.
    let held = |rules: Option<&[wicked_governance::ConformanceRule]>, why: String| {
        Some(crate::rule_check::delivery_unchecked(
            rules,
            &ctx.deferred,
            &skips,
            &why,
        ))
    };
    let rules = match crate::rule_check::rules_in_force(&ctx.db_path, ctx.project.as_deref()) {
        Ok(r) => r,
        Err(e) => {
            return held(
                None,
                format!("the steering rules could not be read from the store: {e:#}"),
            )
        }
    };
    let text = match text {
        Ok(t) => t,
        Err(why) => {
            return held(
                Some(&rules),
                format!(
                    "{why}, so {} rule(s) deferred to delivery could not be checked",
                    ctx.deferred.len()
                ),
            )
        }
    };
    let change = crate::rule_check::Change {
        diff: text.clone(),
        paths: Vec::new(),
        raw: text.into_bytes(),
        tree: None,
        stack_facts: None,
        stack_by_change: false,
    };
    let (seats, no_seat) = rule_judge_seats(
        &ctx.creators,
        ctx.creator_bins.as_deref(),
        &ctx.creator_providers,
        &ctx.exclude_seats,
        &[],
        &[],
        &ctx.pool,
        &ctx.registry,
        false,
    );
    // (core#1965) As at review: alone when no real seat is left, else the fallback once every real
    // seat is lost at run time.
    let stand_in = delivery_judge_stand_in(ctx).filter(|c| !seats.contains(&c.key));
    let (seats, no_seat) = match &stand_in {
        Some(c) if seats.is_empty() => (vec![c.key.clone()], None),
        _ => (seats, no_seat),
    };
    let facts =
        crate::rule_check::job_facts(&[], ctx.project.as_deref(), ctx.repo.as_deref(), &change);
    // (core#2189) A delivery context exists only on a run with in-process governance (team).
    let asking = crate::validator::Asking::team(&ctx.run_id, ctx.project.clone(), ctx.repo.clone());
    let judge = SeatRuleJudge {
        seats: &ctx.pool,
        runner: &*ctx.runner,
        asking: Some(&asking),
        creator_providers: &ctx.creator_providers,
        stand_in: stand_in.as_ref(),
    };
    let report = crate::rule_check::check(
        &crate::rule_check::CheckInput {
            seat_attempt: None,
            rulings: &[],
            rules: &rules,
            facts: &facts,
            change: &change,
            floor: None,
            prior: ctx.prior.as_ref(),
            skips: &skips,
            seats: &seats,
            no_seat: no_seat.as_deref(),
            base: &ctx.base,
            instructions: Some(ctx.instructions.as_str()).filter(|t| !t.is_empty()),
            engine_record: None,
            creator_records: None,
            reviewer_record: None,
            no_agent_code: false,
            stage: crate::rule_check::CheckStage::Delivery,
            deliver_tokens: &ctx.deliver_tokens,
            deferred: &ctx.deferred,
            settled: &[],
            carried: &[],
            same_change: &[],
        },
        &judge,
        &NoMachineHere,
    );
    // (codex r2) No engine marker on a delivery: a model's copy of its words is scrubbed.
    let mut report = report;
    render_any_seat_marker(&mut report, false);
    Some(report)
}

/// The deliver step runs no machine check (its evidence is text).
struct NoMachineHere;

impl crate::rule_check::MachineCheck for NoMachineHere {
    fn test_fails_on_base(&self, _tests: &[String]) -> crate::rule_check::MachineOutcome {
        crate::rule_check::MachineOutcome::Fallback("the deliver step judges text only".into())
    }
}

/// (DES-RULE-CHECK-001 S3) The engine's machine check `check:test-fails-on-base`: the run base's
/// tree with the change's test files written into it, checked out clean through the pinned git dir
/// and run through the repo-checks floor (the creator stage: the targeted test set over the files
/// that differ from the base, i.e. the tests). A check that FAILS there is a test that fails
/// without the change (kept); every one passing is a test that does not (broken). A repo with no
/// test command, no pinned git dir or no OS boundary falls back to the judge, saying so.
struct FloorMachine<'a> {
    stop: Option<crate::repo_checks::FloorStop>,
    wd: &'a std::path::Path,
    git_dir: Option<&'a std::path::Path>,
    base: &'a str,
    run_id: &'a str,
    /// This attempt's own floor on the head: `Some(false)` = its checks did not pass.
    head_floor: Option<bool>,
    /// The engine's snapshot tree of the worktree: the test files are taken from it (their blobs,
    /// never re-read from the live worktree).
    snapshot: Option<&'a str>,
}

impl crate::rule_check::MachineCheck for FloorMachine<'_> {
    fn test_fails_on_base(&self, tests: &[String]) -> crate::rule_check::MachineOutcome {
        use crate::rule_check::{MachineOutcome, RuleStatus};
        if self.head_floor == Some(false) {
            return MachineOutcome::Verdict {
                status: RuleStatus::Unchecked,
                reason: "the head's own checks did not pass at this gate, so a test failing on \
                         the base proves nothing yet"
                    .into(),
            };
        }
        if tests.is_empty() {
            return MachineOutcome::Fallback(
                "no separate test file changed (an inline test, or a file the engine does not \
                 classify)"
                    .into(),
            );
        }
        let (Some(git_dir), Some(snapshot)) = (self.git_dir, self.snapshot) else {
            return MachineOutcome::Fallback(
                "the run has no pinned git dir to export its base".into(),
            );
        };
        let tree = match base_tree_with(self.wd, git_dir, self.base, snapshot, tests) {
            Ok(t) => t,
            Err(e) => {
                return MachineOutcome::Fallback(format!(
                    "the base tree with the tests could not be built: {e}"
                ))
            }
        };
        let label = format!("{}-rule-check-{}", self.run_id, &tree[..tree.len().min(12)]);
        let checkout =
            match crate::repo_checks::checkout_guarded_tree(self.wd, git_dir, &tree, &label) {
                Ok(c) => c,
                Err(e) => {
                    return MachineOutcome::Fallback(format!(
                        "the base tree could not be checked out: {e}"
                    ))
                }
            };
        let ctx = crate::repo_checks::FloorContext {
            stage: crate::repo_checks::FloorStage::Creator,
            stop: self.stop.clone(),
            force_install: false,
            base_head: Some(self.base.to_string()),
            git_dir: Some(git_dir.to_path_buf()),
            claim_text: None,
            package_dir: None,
            run_id: Some(self.run_id.to_string()),
            code_graph: None,
            files: None,
        };
        let mut report = crate::repo_checks::run_floor_journaled(&checkout.dir, &ctx, None, None);
        // A check that rewrote the tree it ran on proves nothing about it (codex r2).
        checkout.hold_to(&tree, &mut report);
        drop(checkout);
        decide_tests_on_base(&report, self.base, tests, self.head_floor)
    }
}

/// The run base's tree with each of `tests` written into it AS THE ENGINE'S SNAPSHOT HOLDS IT
/// (its blob and mode from `snapshot`, never re-read from the live worktree: no filter, hook or
/// symlink is involved), through a private index on the pinned git dir. Returns the tree id.
fn base_tree_with(
    wd: &std::path::Path,
    git_dir: &std::path::Path,
    base: &str,
    snapshot: &str,
    tests: &[String],
) -> Result<String, String> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let idx = std::env::temp_dir().join(format!(
        "wicked-rule-check-{}-{}.index",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let env: [(&str, &std::path::Path); 2] = [("GIT_DIR", git_dir), ("GIT_INDEX_FILE", &idx)];
    let no_hooks = ["-c", "core.hooksPath=/dev/null"];
    let run = || -> anyhow::Result<String> {
        let base_tree = crate::worktree_guard::git_string(
            wd,
            &["rev-parse", "--verify", &format!("{base}^{{tree}}")],
            &env[..1],
        )?;
        let mut args = no_hooks.to_vec();
        args.extend(["read-tree", base_tree.as_str()]);
        crate::worktree_guard::git(wd, &args, &env)?;
        for t in tests {
            let entry =
                crate::worktree_guard::git(wd, &["ls-tree", "-z", snapshot, "--", t], &env[..1])?;
            let entry = String::from_utf8_lossy(&entry);
            // (codex r3) Every changed test rides the overlay faithfully, or nothing is decided.
            let Some((meta, path)) = entry.trim_end_matches('\0').split_once('\t') else {
                anyhow::bail!("{t} is not in the engine's snapshot");
            };
            let parts: Vec<&str> = meta.split(' ').collect();
            let [mode @ ("100644" | "100755"), "blob", blob] = parts.as_slice() else {
                anyhow::bail!("{t} is not a regular file in the snapshot ({meta})");
            };
            if path != t {
                anyhow::bail!("{t} reads back from the snapshot as {path}");
            }
            let mut args = no_hooks.to_vec();
            let info = format!("{mode},{blob},{t}");
            args.extend(["update-index", "--add", "--cacheinfo", info.as_str()]);
            crate::worktree_guard::git(wd, &args, &env)?;
        }
        crate::worktree_guard::git_string(wd, &["write-tree"], &env)
    };
    let out = run().map_err(|e| format!("{e:#}"));
    let _ = std::fs::remove_file(&idx);
    out
}

/// The floor's run on the base-with-tests tree: a test-set or build check that FAILED there (an
/// exit, not a timeout or a spawn error) is a test that fails without the change.
fn decide_tests_on_base(
    report: &crate::repo_checks::RepoChecksReport,
    base: &str,
    tests: &[String],
    head_floor: Option<bool>,
) -> crate::rule_check::MachineOutcome {
    use crate::rule_check::{MachineOutcome, RuleStatus};
    if let Some(e) = report
        .sandbox_error
        .as_ref()
        .or(report.detect_error.as_ref())
    {
        return MachineOutcome::Fallback(format!("the floor could not run on the base: {e}"));
    }
    let short = &base[..base.len().min(10)];
    let head = match head_floor {
        Some(true) => "they pass on the head (this gate's floor)",
        _ => "the head's run is the creator floor's (not re-run at this gate)",
    };
    // Only the test set decides (codex r2): a typecheck, build or lint failure is not a test that
    // fails, and the judge reads this result as evidence only.
    let test_set = |n: &str| {
        matches!(n, "test" | "test_targeted" | "cargo-test" | "e2e") || n.starts_with("journey")
    };
    let deciding = test_set;
    if !report.checks.iter().any(|c| test_set(&c.name)) {
        return MachineOutcome::Fallback(
            "the repository declares no test command the floor runs".into(),
        );
    }
    let failed: Vec<String> = report
        .checks
        .iter()
        .filter(|c| {
            deciding(&c.name)
                && c.spawn_error.is_none()
                && !c.timed_out
                && c.exit_code.is_some_and(|x| x != 0)
        })
        .map(|c| format!("`{}` exited {}", c.name, c.exit_code.unwrap_or(-1)))
        .collect();
    if !failed.is_empty() {
        return MachineOutcome::Verdict {
            status: RuleStatus::Kept,
            reason: format!(
                "the changed tests ({}) fail on the base {short}: {}; {head}",
                tests.join(", "),
                failed.join(", ")
            ),
        };
    }
    if let Some(c) = report
        .checks
        .iter()
        .find(|c| deciding(&c.name) && !c.passed())
    {
        return MachineOutcome::Fallback(format!(
            "the base run of `{}` did not finish ({})",
            c.name,
            c.outcome()
        ));
    }
    MachineOutcome::Verdict {
        status: RuleStatus::Broken,
        reason: format!(
            "the changed tests ({}) pass on the base {short} too: none fails without the change",
            tests.join(", ")
        ),
    }
}

/// (DES-RULE-CHECK-001 S2) Run the steering-rule check for a review unit: the rules in force from
/// the policy store (never the brief), the engine's diff against the run base, the floor's
/// result, and judge seats distinct from the work's creators (`creators` keys and the binaries
/// they ran) drawn from the run's pool. The creator's transcript is never handed to the judge of
/// the change; (Part B) only POL-2101's separate record-clause call reads the creator steps'
/// records, and a process rule's call reads the engine's record.
/// `None` when there is nothing to check (no base, no change); a store that cannot be read is a
/// report whose note says so and whose rows are empty — the fold holds on it.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn run_rule_check(
    input: &StepInput,
    creators: &[String],
    creator_bins: Option<&[String]>,
    pool: &[crate::AgenticCli],
    registry: &[crate::AgenticCli],
    floor: Option<&crate::repo_checks::RepoChecksReport>,
    runner: &dyn StepRunner,
    emit_delta: &DeltaSink,
) -> Option<crate::rule_check::RuleCheckReport> {
    run_rule_check_with(
        input,
        creators,
        creator_bins,
        pool,
        registry,
        floor,
        runner,
        emit_delta,
        None,
        None,
        None,
        None,
    )
}

/// (core#1944, T-R9) [`run_rule_check`] on a consented stand-in-aware run: `stand_in` is the
/// judge stand-in the run's actor offered the unit ([`crate::standin::judge_offer`]).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn run_rule_check_standing_in(
    input: &StepInput,
    creators: &[String],
    creator_bins: Option<&[String]>,
    pool: &[crate::AgenticCli],
    registry: &[crate::AgenticCli],
    runner: &dyn StepRunner,
    emit_delta: &DeltaSink,
    stand_in: &crate::standin::StandInBinding,
) -> Option<crate::rule_check::RuleCheckReport> {
    run_rule_check_with(
        input,
        creators,
        creator_bins,
        pool,
        registry,
        None,
        runner,
        emit_delta,
        None,
        None,
        Some(stand_in),
        None,
    )
}

/// What the settle step reads: the reviewer's whole output, and the council it may convene
/// (`None`: no council on this path, so a dispute holds).
pub(crate) struct Settle<'a> {
    pub reviewer_output: &'a str,
    pub council: Option<&'a CouncilCtx<'a>>,
    /// (crew#972) The run's own unbenched seats: only they can sit on a council or arbitrate.
    pub council_pool: &'a [crate::AgenticCli],
}

/// The exact material verified by delivery_guard, never a second read of a moving checkout.
struct DeliveryFacts<'a> {
    run: &'a crate::domain::AgentSession,
    prior_same: bool,
    change: crate::rule_check::Change,
    standing: &'a [crate::assurance::bom::decisions::Answer<'a>],
    subject: &'a str,
}

/// [`run_rule_check`], then (DES-RULE-CHECK-001 rev 2) the settle step on the reviewer's output.
#[allow(clippy::too_many_arguments)]
fn run_rule_check_with(
    input: &StepInput,
    creators: &[String],
    creator_bins: Option<&[String]>,
    pool: &[crate::AgenticCli],
    registry: &[crate::AgenticCli],
    floor: Option<&crate::repo_checks::RepoChecksReport>,
    runner: &dyn StepRunner,
    emit_delta: &DeltaSink,
    settle: Option<Settle<'_>>,
    stop: Option<crate::repo_checks::FloorStop>,
    stand_in: Option<&crate::standin::StandInBinding>,
    delivery: Option<DeliveryFacts<'_>>,
) -> Option<crate::rule_check::RuleCheckReport> {
    // (59 part B) A document has no worktree and no base: its own reviewer's report is read.
    if let Some(review) = input.unit.document_review.as_ref() {
        let output = settle.as_ref().map_or("", |s| s.reviewer_output);
        return Some(crate::document_rules::check(
            input, review, creators, output,
        ));
    }
    let wd = std::path::Path::new(input.workdir.as_deref()?);
    let gov = input.governance.as_ref()?;
    let baseline = input.unit.worktree_baseline.as_ref();
    let held = |why: String| {
        Some(crate::rule_check::RuleCheckReport {
            note: Some(why),
            ..Default::default()
        })
    };
    // The run base, recorded at dispatch. A unit with a baseline but no recorded base cannot say
    // what changed (a creator's commits may already be in its baseline HEAD): it holds. A unit
    // with neither is not on a repository: there is no change to check.
    let base = match input
        .unit
        .run_base_commit
        .as_deref()
        .filter(|h| !h.is_empty())
    {
        Some(b) => b.to_string(),
        None if baseline.is_some() => {
            return held(
                "the run base is not recorded on this unit, so the change under review \
                         cannot be read"
                    .into(),
            )
        }
        None => return None,
    };
    let git_dir = baseline
        .and_then(|b| b.git_dir.as_deref())
        .map(std::path::Path::new);
    let (delivery_run, prior_same_delivery, standing, verified, subject) = match delivery {
        Some(d) => (
            Some(d.run),
            d.prior_same,
            d.standing,
            Some(d.change),
            Some(d.subject),
        ),
        None => (None, false, &[][..], None, None),
    };
    let change = match verified
        .map(Ok)
        .unwrap_or_else(|| crate::rule_check::worktree_diff(wd, git_dir, &base))
    {
        Ok(c) => c,
        Err(e) => {
            return held(format!(
                "the change against the run base {base} could not be read: {e}"
            ))
        }
    };
    if change.diff.trim().is_empty() && change.paths.is_empty() {
        return None;
    }
    let rules = match crate::rule_check::rules_in_force(&gov.db_path, gov.project_id.as_deref()) {
        Ok(r) => r,
        Err(e) => {
            return held(format!(
                "the steering rules could not be read from the store: {e:#}"
            ))
        }
    };
    // (core#1414) A shipped pack whose scope does not fit the run, by fact, puts none of its rules
    // in the run's rule set (never judged, never skipped). Unknown removes nothing.
    let rules = {
        let fit = crate::steering_packs::RunFit {
            preset: launch_preset(&gov.db_path, &input.run_id),
            builds_mcp_server: crate::steering_packs::builds_mcp_server(
                wd,
                &change.paths,
                &change.diff,
            ),
        };
        let (kept, out): (Vec<_>, Vec<_>) = rules
            .into_iter()
            .partition(|r| crate::steering_packs::out_of_scope(r, &fit).is_none());
        if let Some(why) = out
            .first()
            .and_then(|r| crate::steering_packs::out_of_scope(r, &fit))
        {
            engine_note(
                emit_delta,
                &format!(
                    "rule check: {} pack rule(s) out of scope, not in this run's rule set ({}): {why}",
                    out.len(),
                    out.iter().map(|r| r.id.as_str()).collect::<Vec<_>>().join(", ")
                ),
            );
        }
        kept
    };
    if rules.is_empty() {
        return None;
    }
    // (crew#1394) Whether the run's record shows no agent wrote code in it, read strictly.
    let no_agent_code = no_agent_wrote_code(&gov.db_path, &input.run_id, &input.unit);
    // (coordinator decision 2026-11-06) …and no agent authored the work this gate reads (no
    // creator, no gatherer): evaluator ≠ creator holds vacuously, so any eligible seat may judge.
    let no_agent_creator = creators.is_empty()
        && no_agent_code
        && no_agent_creator_of(&gov.db_path, &input.run_id, &input.unit);
    // The run's other units, read once: the work's providers and (core#1842) the rows of the
    // other gates that read this same change.
    let others: Option<Vec<crate::domain::WorkUnit>> =
        run_units_strict(&gov.db_path, &input.run_id).map(|mut units| {
            units.retain(|u| u.ord != input.unit.ord);
            units
        });
    let creator_providers = others
        .clone()
        .map(|mut units| {
            units.push(input.unit.clone());
            crate::pipeline::work_author_providers(&units, input.unit.ord)
        })
        .unwrap_or_default();
    // Evaluator ≠ creator, no fallback: a seat is a judge only when neither its key nor any
    // binary it may execute (quote-aware, `record_identities`) is a creator's — the creators'
    // registry records and every binary they actually ran.
    let (seats, no_seat) = rule_judge_seats(
        creators,
        creator_bins,
        &creator_providers,
        &input.unit.exclude_seats,
        &input.unit.authored_by,
        &input.unit.authored_binaries,
        pool,
        registry,
        no_agent_creator,
    );
    // (DES-STANDIN-001 §3.6, T-R9, core#1944) No real seat is left: the run's judge stand-in
    // judges the rules, labelled as one. (core#1949) With real seats, it is their fallback: asked
    // only once every one of them has failed as a seat or been refused at run time, never in the
    // rotation. Never a council voter. Only a shortage of distinct seats: when the work's
    // authorship is not known, a stand-in fixes nothing and the rules hold on that, as before (as
    // `JudgeExclusions` reads provenance).
    let provenance_known = no_agent_creator || (!creators.is_empty() && creator_bins.is_some());
    let stand_in_seat = rule_judge_stand_in(
        stand_in,
        provenance_known,
        &input.unit.exclude_seats,
        pool,
        registry,
    )
    // (N2) A real seat already keyed like the stand-in leaves no room for it: that seat judges
    // as itself, with no stand-in's waiver.
    .filter(|c| !seats.contains(&c.key));
    let stand_in_alone = stand_in_seat.is_some() && seats.is_empty();
    let (seats, no_seat) = match &stand_in_seat {
        Some(c) if stand_in_alone => (vec![c.key.clone()], None),
        _ => (seats, no_seat),
    };
    // The stand-in first, so its identities stamp the rows it ruled whatever the pool holds.
    let judge_seats: std::borrow::Cow<'_, [crate::AgenticCli]> = match &stand_in_seat {
        Some(c) => std::borrow::Cow::Owned(
            [c.clone()]
                .into_iter()
                .chain(pool.iter().cloned())
                .collect(),
        ),
        None => std::borrow::Cow::Borrowed(pool),
    };
    // (codex r1, r2) A cached judicial verdict (the unit's own last rows, or a council ruling from
    // another gate) is reused only when fresh selection would still seat every party to it.
    let exclusions = JudgeExclusions::of(
        creators,
        creator_bins,
        &input.unit.exclude_seats,
        &input.unit.authored_by,
        &input.unit.authored_binaries,
        registry,
        no_agent_creator,
    );
    let prior = input.unit.rule_check.clone().map(|mut p| {
        p.rows.retain(|r| {
            // Keep open disputes on their existing hold path. Only the delivery's own
            // prior rows can use its stand-in, never another gate's settled answers.
            if crate::deliver_lift::is_deliver_unit(&input.unit)
                && r.status != crate::rule_check::RuleStatus::Disputed
                && r.judges()
                    .any(wicked_apps_core::spawn::seat_id::is_stand_in)
            {
                return prior_same_delivery
                    && stand_in_alone
                    && delivery_run
                        .zip(stand_in)
                        .zip(stand_in_seat.as_ref())
                        .is_some_and(|((job, offer), seat)| {
                            same_delivery_judge(input, job, offer, seat, r)
                        });
            }
            exclusions.may_reuse(r, registry)
        });
        p
    });
    let settled: Vec<crate::rule_check::RuleVerdict> = input
        .unit
        .rule_settled
        .iter()
        .filter(|r| exclusions.may_reuse(r, registry))
        .cloned()
        .collect();
    let same_change =
        same_change_rows(others.as_deref().unwrap_or_default(), input.unit.ord, |r| {
            exclusions.may_reuse(r, registry)
        });
    let facts = crate::rule_check::job_facts(
        &input.unit.rule_steps,
        gov.project_id.as_deref(),
        gov.repo_id.as_deref(),
        &change,
    );
    // The person's own words for the job, as the run recorded them (never a plan's step text).
    let instructions = input
        .unit
        .rule_instructions
        .as_deref()
        .map(crate::rule_check::instructions_of)
        .unwrap_or_default();
    // (e2e-1105 F38) A re-judge runs no floor: the unit's last floor result on THIS tree stands
    // (core#544), and it is the evidence the rows and the person's skips were keyed on. Without it
    // the evidence key moved, a skip given on the same tree answered no row, and the rule was asked
    // again. Only a result taken on this very tree (a known, equal tree id) is reused.
    let floor = floor.or_else(|| {
        input
            .unit
            .repo_checks
            .as_ref()
            .filter(|r| r.tree.is_some() && r.tree == change.tree)
    });
    let floor_text = floor.map(crate::rule_check::floor_evidence);
    // (DES-RULE-CHECK-001 rev 2, Part B) What the pack rules are judged on beside the change: the
    // engine's own record of this step (process rules), and the creator steps' records (POL-2101's
    // record clause, read from the run's store read-only, as the rules are). Neither reaches the
    // change's judge.
    let engine_record = engine_record_on(
        input,
        floor,
        settle.as_ref().map(|s| s.reviewer_output),
        subject,
    );
    let creator_records = match creator_records(&gov.db_path, &input.run_id, input.unit.ord) {
        Ok(r) => Some(r),
        Err(e) => {
            engine_note(
                emit_delta,
                &format!("rule check: the creator steps' records could not be read: {e}"),
            );
            None
        }
    };
    engine_note(
        emit_delta,
        &format!(
            "rule check: {} steering rule(s) in force; judges: {}{}",
            rules.len(),
            if seats.is_empty() {
                "none".to_string()
            } else {
                seats.join(", ")
            },
            match stand_in.filter(|_| stand_in_seat.is_some()) {
                Some(b) => {
                    let mut as_rule_judge = b.clone();
                    as_rule_judge.role = crate::standin::Role::RuleJudge;
                    let label = crate::standin::label(&as_rule_judge, as_rule_judge.display());
                    if stand_in_alone {
                        format!(" ({label})")
                    } else {
                        // (core#1969 R2 F1) Not asked yet, so no label ("stood in"): present tense and
                        // comma-free, since studio splits the judges on commas (`floorLine.ts` RULE_JUDGES).
                        format!(" ({} stands in if every one is lost)", b.key)
                    }
                }
                None => String::new(),
            }
        ),
    );
    let rulings: Vec<crate::domain::OperatorRuling> = input
        .unit
        .operator_rulings
        .iter()
        .filter(|r| crate::actor::RULE_INSTRUCTION_ACTIONS.contains(&r.action.as_str()))
        .cloned()
        .collect();
    let asking = crate::validator::Asking::of(input);
    let judge = SeatRuleJudge {
        seats: &judge_seats,
        runner,
        asking: Some(&asking),
        creator_providers: &creator_providers,
        stand_in: stand_in_seat.as_ref(),
    };
    let mut report = with_floor_heartbeat(
        emit_delta,
        "rule check: judging the steering rules",
        FLOOR_HEARTBEAT_EVERY,
        || {
            crate::rule_check::check_with_history(
                &crate::rule_check::CheckInput {
                    seat_attempt: Some(
                        input
                            .unit
                            .requested_rejudge
                            .as_ref()
                            .map(|r| r.attempt)
                            .unwrap_or(input.attempt),
                    ),
                    rulings: &rulings,
                    rules: &rules,
                    facts: &facts,
                    change: &change,
                    floor: floor_text.as_deref(),
                    prior: prior.as_ref(),
                    skips: &input.unit.rule_skips,
                    seats: &seats,
                    no_seat: no_seat.as_deref(),
                    base: &base,
                    instructions: Some(instructions.as_str()).filter(|t| !t.is_empty()),
                    engine_record: Some(engine_record.as_str()),
                    creator_records: creator_records.as_deref(),
                    reviewer_record: settle.as_ref().map(|s| s.reviewer_output),
                    no_agent_code,
                    stage: crate::rule_check::CheckStage::Review,
                    deliver_tokens: &input.unit.rule_deliver_tokens,
                    deferred: &[],
                    settled: &settled,
                    carried: &input.unit.rule_carried_skips,
                    same_change: &same_change,
                },
                &judge,
                &FloorMachine {
                    stop: stop.clone(),
                    wd,
                    git_dir,
                    base: &base,
                    run_id: &input.run_id,
                    head_floor: floor.map(|r| r.passed),
                    snapshot: change.tree.as_deref(),
                },
                standing,
                floor.is_some_and(|f| {
                    f.passed
                        && f.waived.is_empty()
                        && f.skipped.is_empty()
                        && !f.checks.is_empty()
                        && f.checks.iter().all(|c| c.passed())
                        && f.tree.is_some()
                        && f.tree == change.tree
                }),
            )
        },
    );
    stamp_judge_ids(&mut report, &judge_seats);
    if let Some(st) = settle {
        settle_rule_disputes(
            &mut report,
            input,
            st.reviewer_output,
            &rules,
            &facts,
            &change,
            floor_text.as_deref(),
            Some(instructions.as_str()).filter(|t| !t.is_empty()),
            creators,
            creator_bins,
            &creator_providers,
            registry,
            st.council_pool,
            st.council,
            emit_delta,
            no_agent_creator,
        );
        // (e2e-1105 CJ9) A council ruling changes a row's status: its waiver mark follows it.
        report.mark_waivable(&rules);
    }
    // (coordinator decision 2026-11-06) The receipt says why a seat that would otherwise have been
    // excluded may judge: every row a judge or council ruled on this draw carries it.
    if render_any_seat_marker(&mut report, no_agent_creator) > 0 {
        engine_note(
            emit_delta,
            &format!("rule check: {}", crate::rule_check::ANY_SEAT_MAY_JUDGE),
        );
    }
    engine_note(
        emit_delta,
        &format!(
            "rule check: {} ({} ms)",
            report.summary(),
            report.elapsed_ms
        ),
    );
    raise_engine_defects(&report, emit_delta);
    Some(report)
}

/// (DES-RULE-CHECK-001 rev 2, Part B, Q6) A process rule about the ENGINE found broken is a defect
/// in the harness, not in the person's work: it never blocks the gate, so it is raised where the
/// person sees it, as an attention item in the run's live record (and the daemon's log).
fn raise_engine_defects(report: &crate::rule_check::RuleCheckReport, emit_delta: &DeltaSink) {
    for r in report.rows.iter().filter(|r| {
        r.reported_only()
            && r.party.as_deref() == Some("engine")
            && r.status == crate::rule_check::RuleStatus::Broken
    }) {
        let text = format!(
            "attention: engine defect: {} broken (engine): {}. Reported; it does not block your \
             work",
            r.rule_id,
            r.cite.as_deref().unwrap_or(&r.reason)
        );
        eprintln!("wicked-core: {text}");
        engine_note(emit_delta, &text);
    }
}

/// The handed-on review context blocks the engine record repeats (engine-authored labels,
/// `review_context::evaluator_brief`): never a creator's output.
const HANDED_ON: &[&str] = &[
    "[review checklist —",
    "[prior verdicts —",
    "[operator rulings —",
    "[floor record —",
];
/// The most of one handed-on block, and of the reviewer's output, the engine record carries.
const ENGINE_BLOCK_CAP: usize = 8 * 1024;
const ENGINE_REVIEWER_CAP: usize = 16 * 1024;

/// The last `cap` bytes of `text` (on a char boundary), marked when cut.
fn tail_marked(text: &str, cap: usize) -> String {
    if text.len() <= cap {
        return text.to_string();
    }
    let mut start = text.len() - cap;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!(
        "[cut: its last {} of {} bytes]\n{}",
        text.len() - start,
        text.len(),
        &text[start..]
    )
}

fn append_report_process_record<'a>(
    work: std::borrow::Cow<'a, str>,
    prior: &[crate::workflow::PriorUnitOutput],
) -> std::borrow::Cow<'a, str> {
    let records = prior.iter().filter(|block| {
        block.label.starts_with("[operator rulings —")
            || block.label.starts_with("[floor record —")
            || block.label.starts_with("[QE acceptance record — unit ")
    });
    let mut out = work;
    for block in records {
        let record = crate::tool_activity::redact_prose(&block.output);
        let record = tail_marked(&record, 2 * 1024).replace("```", "\\u0060\\u0060\\u0060");
        out.to_mut().push_str(&format!(
            "\n\nWorkflow process record (engine data, separate from repository findings)\n{}\n{record}",
            block.label
        ));
    }
    out
}

/// (core#1378) The attempt whose work the engine record describes: the reviewed seat attempt on a
/// judge-only re-run (an armed re-judge, which a skip or a rules re-check arms: the seat does not
/// run again and its reviewed output is judged as it stands), this attempt otherwise. A re-run's
/// own attempt number is not part of the reviewed step, and keying the process rules on it made
/// every skip re-judge them (their evidence key moved with nothing else changed).
fn judged_attempt(input: &StepInput) -> u32 {
    let floor_rerun = input
        .unit
        .repo_checks
        .as_ref()
        .is_some_and(|r| r.requested_rerun.is_some());
    input
        .unit
        .requested_rejudge
        .as_ref()
        .filter(|j| !j.consumed && !floor_rerun)
        .map(|j| j.attempt)
        .unwrap_or(input.attempt)
}

/// (DES-RULE-CHECK-001 rev 2, Part B, B.2) The engine's record of this review step, which the
/// process rules (RVWL-1001..1004) are judged on: the step and its round, the send-backs against
/// the rework cap, the review context actually handed to the reviewer (its prior verdicts as cut,
/// the rulings, the checklist, the floor record), the floor's runs on this tree (argv and exit
/// code) and the reviewer's own output. No creator prose; it is what the engine records, and it
/// says what it does not.
#[cfg(test)]
pub(crate) fn engine_record(
    input: &StepInput,
    floor: Option<&crate::repo_checks::RepoChecksReport>,
    reviewer_output: Option<&str>,
) -> String {
    engine_record_on(input, floor, reviewer_output, None)
}

fn engine_record_on(
    input: &StepInput,
    floor: Option<&crate::repo_checks::RepoChecksReport>,
    reviewer_output: Option<&str>,
    delivery_subject: Option<&str>,
) -> String {
    let u = &input.unit;
    // A pre-send recheck is not a new authoring attempt. Use its frozen material,
    // including producer attempts, intent and tree, rather than a dispatch number.
    let identity = match delivery_subject {
        Some(subject) => format!("delivery subject {subject}"),
        None => format!("attempt {}", judged_attempt(input)),
    };
    let mut s = format!(
        "Step: unit {} (`{}`), {}. Review round {} of this unit. Sent back to the creator \
         so far: {} (the engine's rework cap is {}; a FAIL past it opens the review adjudication \
         gate for the person).\n",
        u.ord,
        u.phase_id().unwrap_or("review"),
        identity,
        u.review_rounds.len() + 1,
        crate::review_context::sent_back_count(&u.review_rounds),
        crate::review_context::MAX_REVIEW_SENDBACKS
    );
    let blocks: Vec<&crate::workflow::PriorUnitOutput> = input
        .prior_outputs
        .iter()
        .filter(|p| HANDED_ON.iter().any(|l| p.label.starts_with(l)))
        .collect();
    if blocks.is_empty() {
        s.push_str("\nThe engine handed the reviewer no checklist, prior verdict, ruling or floor record.\n");
    }
    // (codex r1) Each block exactly as the carrier handed it to the reviewer (the same clip, sized
    // by the count of every block it was handed), then cut here only when still over this
    // record's own cap, marked as such.
    for p in blocks {
        let handed =
            crate::execute_wrapped::clip_prior_output(&p.output, input.prior_outputs.len());
        s.push_str(&format!(
            "\n{} (as the reviewer received it)\n{}\n",
            p.label,
            tail_marked(handed.trim(), ENGINE_BLOCK_CAP)
        ));
    }
    match floor {
        Some(f) => {
            s.push_str(&format!(
                "\nThe engine's floor on this tree: {}.\n",
                if f.passed { "passed" } else { "FAILED" }
            ));
            for c in &f.checks {
                let how = if let Some(e) = c.spawn_error.as_deref() {
                    format!("did not start ({e})")
                } else if c.timed_out {
                    "timed out".to_string()
                } else {
                    match c.exit_code {
                        Some(x) => format!("exit {x}"),
                        None => "no exit code".to_string(),
                    }
                };
                s.push_str(&format!("  `{}`: {how}\n", c.argv.join(" ")));
            }
            if !f.skipped.is_empty() {
                s.push_str(&format!("  not run: {}\n", f.skipped.join(", ")));
            }
        }
        None => s.push_str("\nThe engine ran no floor on this tree at this gate.\n"),
    }
    match reviewer_output {
        Some(o) => s.push_str(&format!(
            "\nTHE REVIEWER'S OUTPUT this round ({} bytes):\n{}\n",
            o.len(),
            tail_marked(o.trim(), ENGINE_REVIEWER_CAP)
        )),
        None => s.push_str("\nThe reviewer's output is not part of this record.\n"),
    }
    s.push_str(
        "\nNot recorded by the engine: which checks a worker started or whether they finished, \
         and any history beyond what is shown here.\n",
    );
    s
}

/// (coordinator decision 2026-11-06, codex r1) The receipt's "why any seat could judge", rendered
/// from this attempt's provenance only: every row's reason and cite first lose a marker an earlier
/// attempt added and any model-written copy of the reserved words; then, on a run with no agent
/// creator, every row a judge or council ruled gets the engine-framed marker once. Returns how many
/// rows it marked.
pub(crate) fn render_any_seat_marker(
    report: &mut crate::rule_check::RuleCheckReport,
    no_agent_creator: bool,
) -> usize {
    use crate::rule_check::{RuleOrigin, ANY_SEAT_MAY_JUDGE};
    let framed = any_seat_marker();
    let scrub = |t: &str| {
        t.replace(&format!(" {framed}"), "")
            .replace(&framed, "")
            .replace(ANY_SEAT_MAY_JUDGE, "[engine-reserved words removed]")
    };
    let mut marked = 0;
    for r in report.rows.iter_mut() {
        r.reason = scrub(&r.reason);
        r.cite = r.cite.as_deref().map(scrub);
        if no_agent_creator && matches!(r.origin, Some(RuleOrigin::Judge | RuleOrigin::Council)) {
            r.reason = format!("{} {framed}", r.reason);
            marked += 1;
        }
    }
    marked
}

/// The engine-framed marker a row carries on a run with no agent creator.
pub(crate) fn any_seat_marker() -> String {
    format!(
        "{}{}{}",
        crate::rule_check::FRAME_OPEN,
        crate::rule_check::ANY_SEAT_MAY_JUDGE,
        crate::rule_check::FRAME_CLOSE
    )
}

/// (core#1842) The rows of the run's EARLIER gates (the review before a QE step that changed
/// nothing), earliest first, each with what its check read; the check reuses only one that read
/// what this one reads, under the same exclusions as every cached verdict (`may_reuse`). A later
/// unit's row never answers an earlier one sent back.
///
/// (core#1855) Only the LATEST row per (change, rule id, rule text) is kept, and the exclusions
/// are applied to that row alone: a later BROKEN whose judge is now excluded drops out with
/// nothing behind it, so the rule is judged again, never answered by an older KEPT.
fn same_change_rows(
    others: &[crate::domain::WorkUnit],
    ord: u32,
    may_reuse: impl Fn(&crate::rule_check::RuleVerdict) -> bool,
) -> Vec<(String, crate::rule_check::RuleVerdict)> {
    let mut earlier: Vec<&crate::domain::WorkUnit> =
        others.iter().filter(|u| u.ord < ord).collect();
    earlier.sort_by_key(|u| u.ord);
    let mut latest: Vec<(&String, &crate::rule_check::RuleVerdict)> = Vec::new();
    for (k, r) in earlier
        .into_iter()
        .filter_map(|u| u.rule_check.as_ref())
        .filter_map(|rc| rc.change_key.as_ref().map(|k| (k, &rc.rows)))
        .flat_map(|(k, rows)| rows.iter().map(move |r| (k, r)))
    {
        latest
            .retain(|(lk, lr)| !(*lk == k && lr.rule_id == r.rule_id && lr.rule_key == r.rule_key));
        latest.push((k, r));
    }
    latest
        .into_iter()
        .filter(|(_, r)| may_reuse(r))
        .map(|(k, r)| (k.clone(), r.clone()))
        .collect()
}

/// (codex r1, r2) What fresh rule-judge selection excludes (the creators, this unit's authors and
/// launch exclusions, by key and by every identity their records and recorded binaries name), and
/// whether the work's authorship is known at all: the bar a CACHED judicial verdict must still meet.
struct JudgeExclusions {
    keys: std::collections::BTreeSet<String>,
    ids: std::collections::BTreeSet<String>,
    /// Creators known with their binaries, or no agent creator at all. Otherwise no cached judge
    /// or council verdict can be shown distinct from the work's authors.
    provenance_known: bool,
}

impl JudgeExclusions {
    #[allow(clippy::too_many_arguments)]
    fn of(
        creators: &[String],
        creator_bins: Option<&[String]>,
        exclude_seats: &[String],
        authored_by: &[String],
        authored_binaries: &[String],
        registry: &[crate::AgenticCli],
        no_agent_creator: bool,
    ) -> Self {
        let mut ids: std::collections::BTreeSet<String> = creator_bins
            .unwrap_or_default()
            .iter()
            .chain(authored_binaries)
            .map(|b| crate::validator::normalize_identity(b))
            .collect();
        for k in creators.iter().chain(authored_by) {
            match registry.iter().find(|c| &c.key == k) {
                Some(c) => ids.extend(record_identities(c)),
                None => {
                    ids.insert(crate::validator::normalize_identity(k));
                }
            }
        }
        ids.extend(excluded_identities(exclude_seats, registry));
        JudgeExclusions {
            keys: creators
                .iter()
                .chain(exclude_seats)
                .chain(authored_by)
                .cloned()
                .collect(),
            ids,
            provenance_known: no_agent_creator || (!creators.is_empty() && creator_bins.is_some()),
        }
    }

    /// Whether a seat (its key, and the identities it was recorded with) is still eligible.
    fn seat_ok(&self, key: &str, recorded: &[String], registry: &[crate::AgenticCli]) -> bool {
        let norm = |i: &String| crate::validator::normalize_identity(i);
        !self.keys.contains(key)
            && recorded.iter().all(|i| !self.ids.contains(&norm(i)))
            && registry
                .iter()
                .filter(|c| c.key == key)
                .flat_map(record_identities)
                .all(|i| !self.ids.contains(&i))
    }

    /// Whether a cached row may be reused: a fact, machine or operator row always; a judge's or
    /// council's ruling only when the work's authorship is known and its judge and every council
    /// voter would still be seated.
    fn may_reuse(
        &self,
        r: &crate::rule_check::RuleVerdict,
        registry: &[crate::AgenticCli],
    ) -> bool {
        use crate::rule_check::{RuleHow, RuleOrigin};
        // (codex r3) A row recorded before `origin` is classed by `how`, as `rule_check::reuse` does.
        let judicial = matches!(r.origin, Some(RuleOrigin::Judge | RuleOrigin::Council))
            || matches!(r.how, RuleHow::Judge | RuleHow::Council)
            || r.council.is_some();
        // (codex r4) An open dispute is never dropped: it holds until a council or the person
        // settles it, and its re-settlement draws fresh seats under these same exclusions.
        if !judicial || r.status == crate::rule_check::RuleStatus::Disputed {
            return true;
        }
        if !self.provenance_known {
            return false;
        }
        // (codex r4) A judge whose identity can be established neither from its recorded ids nor
        // from a registry record cannot be shown distinct: ruled again.
        let Some(j) = r.judge.as_deref() else {
            return false;
        };
        (!r.judge_ids.is_empty() || registry.iter().any(|c| c.key == j))
            && r.judges().all(|k| self.seat_ok(k, &r.judge_ids, registry))
            && r.council.as_ref().is_none_or(|c| {
                // (codex r3) A voter the registry no longer names cannot be shown eligible.
                c.votes.iter().all(|v| {
                    registry.iter().any(|x| x.key == v.seat) && self.seat_ok(&v.seat, &[], registry)
                })
            })
    }
}

/// A prior rule answer, not a fresh seat. The delivery guard matches the work and
/// the caller requires an admitted stand-in with no real judge left. The rule engine
/// still compares the exact rule and evidence keys and marks reuse as Cache.
fn same_delivery_judge(
    input: &StepInput,
    job: &crate::domain::AgentSession,
    offer: &crate::standin::StandInBinding,
    seat: &crate::AgenticCli,
    row: &crate::rule_check::RuleVerdict,
) -> bool {
    use crate::rule_check::{RuleHow, RuleOrigin, RuleStatus};
    use crate::standin as si;
    let run = &job.assurance;
    let Some(old) = si::binding_for(run, row.judge.as_deref()) else {
        return false;
    };
    if job.id != input.run_id
        || job.id != input.unit.session_id
        || job.unit_ix != input.unit_ix
        || job.attempt != input.attempt
        || !si::can_route(run, si::Role::Judge)
        || offer.role != si::Role::Judge
        || offer.state != si::STATE_SEATED
        || offer.abandoned
        || offer.ord != Some(input.unit.ord)
        || offer.attempt != Some(input.attempt)
        || old.role != si::Role::RuleJudge
        || old.state != si::STATE_ANSWERED
        || old.abandoned
        || old.ord != offer.ord
        || old.attempt.is_none_or(|a| a >= input.attempt)
        || old.invocation.trim().is_empty()
        || old.slot == 0
        || old.slot >= offer.slot
        || old.key != si::binding_key(&old.base, old.slot)
        || run.stand_ins.iter().filter(|b| b.key == old.key).count() != 1
    {
        return false;
    }
    // Compare the saved model selection only. This is no evidence of independence
    // or of the model a provider ultimately served.
    old.base == offer.base
        && old.model == offer.model
        && old.builder_model == offer.builder_model
        && seat.key == offer.key
        && si::pinned_model(&seat.headless_invocation) == offer.model
        && launches_its_own_binary(seat, &invocation_identity(&seat.headless_invocation))
        && row.judge_ids == record_identities(seat)
        && matches!(
            row.status,
            RuleStatus::Kept | RuleStatus::Broken | RuleStatus::NotApplicable
        )
        && matches!(row.how, RuleHow::Judge | RuleHow::Cache)
        && row.origin == Some(RuleOrigin::Judge)
        && row.council.is_none()
        && row.record_judge.is_none()
        && row.record_unsettled.is_none()
        && row.evidence_key.is_some()
}

/// (crew#1394) Whether the run's record shows, read whole and strictly, that no AGENT wrote code in
/// it: no unit of the run (at any status or ord, this one included, so a loop's reset author still
/// counts) is an agent code-writing step (a creator, or a phase declaring `executes_code`); no unit
/// records an author (`authored_by`: dispatched builders, kept guarded edits, floor fixers, which
/// the fold stamps); the run has no loop (a loop's reset clears those stamps); and this attempt
/// runs no floor fix. Any unit node of the run that does not decode, or a store that cannot be
/// read, is not that fact: `false`.
pub(crate) fn no_agent_wrote_code(
    db_path: &str,
    run_id: &str,
    unit: &crate::domain::WorkUnit,
) -> bool {
    run_units_strict(db_path, run_id).is_some_and(|units| no_agent_code_in(&units, unit))
}

/// Every unit of `run_id`, read strictly: `None` when the store cannot be read or a unit node of the
/// run does not decode (never a silently shorter list).
fn run_units_strict(db_path: &str, run_id: &str) -> Option<Vec<crate::domain::WorkUnit>> {
    use wicked_apps_core::{FromNode, GraphRead};
    let store = wicked_apps_core::open_store_ro(Some(db_path)).ok()?;
    let query = wicked_apps_core::SymbolQuery {
        kinds: vec![wicked_apps_core::NodeKind::Other(
            wicked_apps_core::WORK_UNIT.to_string(),
        )],
        ..Default::default()
    };
    let mut out = Vec::new();
    for n in &store.find_symbols(&query).ok()? {
        let of_run = n.metadata.get("session_id").and_then(|v| v.as_str()) == Some(run_id)
            || n.name.starts_with(&format!("{run_id}:"));
        if !of_run {
            continue;
        }
        let u = crate::domain::WorkUnit::from_node(n).ok()?;
        if u.session_id == run_id {
            out.push(u);
        }
    }
    Some(out)
}

/// [`no_agent_wrote_code`] on the run's units, read strictly.
fn no_agent_code_in(units: &[crate::domain::WorkUnit], unit: &crate::domain::WorkUnit) -> bool {
    let floor_fix = unit
        .repo_checks
        .as_ref()
        .and_then(|r| r.requested_rerun.as_ref())
        .is_some_and(|r| r.fix.is_some());
    let looped = unit.repeat_from.is_some() || unit.repeat_passes > 0;
    if floor_fix || looped || !unit.authored_by.is_empty() || units.is_empty() {
        return false;
    }
    units.iter().all(|u| {
        let writes = u.tool_cmd.is_none()
            && (u.role == crate::workflow::PhaseRole::Creator || u.executes_code);
        // (codex r2) A loop's reset clears the pass's author stamps (a floor fixer's included)
        // without reverting the tree, so on a run with a loop no stamp is not that fact.
        let looped = u.repeat_from.is_some() || u.repeat_passes > 0;
        !(writes || looped || !u.authored_by.is_empty())
    })
}

/// (coordinator decision 2026-11-06, codex r1) Whether no agent authored anything the gate `unit`
/// reads, read strictly from the run's units: no earlier agent unit that authors work, gathers a
/// report, or records an author or a gatherer. An agent author whose seat is not recorded is
/// UNKNOWN, never absent: only a run with no such unit at all qualifies.
fn no_agent_author_in(units: &[crate::domain::WorkUnit], unit: &crate::domain::WorkUnit) -> bool {
    // (codex r3) A report's gatherer is an author only of the report a gatherer-excluding rubric
    // rechecks (`pipeline::report_gatherer_seats`), as `work_authors` counts it.
    let gatherers_count = crate::rubric::excludes_gatherers(unit.rubric.as_deref());
    !units.iter().any(|u| {
        u.ord < unit.ord
            && u.tool_cmd.is_none()
            && (crate::pipeline::authors_work(u)
                || !u.authored_by.is_empty()
                || (gatherers_count
                    && (crate::pipeline::is_report_gatherer(u) || !u.gathered_by.is_empty())))
    })
}

/// (coordinator decision 2026-11-06) Whether the gate `unit` reads work no agent authored: the run's
/// record, read strictly, shows no agent wrote code ([`no_agent_wrote_code`]) and no agent authored
/// anything before it ([`no_agent_author_in`]). Then evaluator ≠ creator holds vacuously.
pub(crate) fn no_agent_creator_of(
    db_path: &str,
    run_id: &str,
    unit: &crate::domain::WorkUnit,
) -> bool {
    run_units_strict(db_path, run_id)
        .is_some_and(|units| no_agent_code_in(&units, unit) && no_agent_author_in(&units, unit))
}

/// (core#1414) The preset the run's launch named, read from the run's store READ-ONLY:
/// `Some(None)` = the run's record shows it named none; `None` = the record could not be read.
fn launch_preset(db_path: &str, run_id: &str) -> Option<Option<String>> {
    let store = wicked_apps_core::open_store_ro(Some(db_path)).ok()?;
    let session = crate::domain::get_session(&store, run_id).ok()??;
    Some(session.team_plan.and_then(|t| t.preset))
}

/// (DES-RULE-CHECK-001 rev 2, Part B, B.2) The records POL-2101's record clause is judged on: the
/// approved output of EVERY agent step that writes code (a creator, or an `executes_code` phase)
/// done before `ord`.
/// (core#1316) Steps known to have changed no code are excluded; old, unknown records stay.
/// Read from the run's store READ-ONLY (as the rules are). A step with no approved output is kept
/// with an empty record (codex r1: it recorded nothing, which the check decides; it is never left
/// out). `Err` when the store or a record cannot be read.
fn creator_records(
    db_path: &str,
    run_id: &str,
    ord: u32,
) -> Result<Vec<crate::rule_check::CreatorRecord>, String> {
    use wicked_apps_core::GraphRead;
    let store = wicked_apps_core::open_store_ro(Some(db_path)).map_err(|e| format!("{e:#}"))?;
    let units = crate::domain::session_units(&store, run_id).map_err(|e| format!("{e:#}"))?;
    let mut out: Vec<crate::rule_check::CreatorRecord> = Vec::new();
    // (codex r3) A step that writes code, by the same rule the planner applies to plan steps
    // (`plan::is_creator_step`, which reads the catalog, not a unit): a creator, or any agent
    // step whose phase declares `executes_code`.
    for u in units.iter().filter(|u| {
        u.ord < ord
            && u.tool_cmd.is_none()
            && (u.role == crate::workflow::PhaseRole::Creator || u.executes_code)
            && u.status == crate::domain::UnitStatus::Done
            && u.changed_code != Some(false)
    }) {
        let node = store
            .get_node(&wicked_apps_core::synthetic_symbol(
                crate::execute::WORK_OUTPUT,
                &u.id,
            ))
            .map_err(|e| format!("unit {}'s record: {e:#}", u.ord))?;
        // The same reading as every engine read of a resolution record (`get_work_output`): a
        // rejected one is no record.
        let text = node
            .filter(|n| {
                n.metadata
                    .get(crate::execute::RESOLUTION_KEY)
                    .and_then(|v| v.as_str())
                    != Some(crate::execute::RESOLUTION_REJECTED)
            })
            .and_then(|n| {
                n.metadata
                    .get("output")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            })
            .unwrap_or_default();
        out.push(crate::rule_check::CreatorRecord {
            label: format!("unit {} (`{}`)", u.ord, u.phase_id().unwrap_or("build")),
            text,
        });
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_unit_and_judge(
    runner: &Arc<dyn StepRunner>,
    input: &StepInput,
    agent_review_target: Option<&str>,
    emit_delta: &DeltaSink,
    run_roster: &[String],
    bench: &[crate::domain::BenchedSeat],
    work_authors: &[String],
    author_binaries: Option<&[String]>,
    exec_bus: Option<&str>,
    team: Option<&crate::team::runner::TeamRunner>,
    rule_council: Option<&CouncilCtx<'_>>,
    stop: Option<crate::repo_checks::FloorStop>,
    stand_in_judge: Option<&crate::standin::JudgeStandIn>,
) -> (
    StepOutput,
    Option<crate::validator::AgentVerdict>,
    crate::workflow::UnitEvidence,
) {
    let (output, verdict, evidence, _) = run_unit_and_judge_with_decision(
        runner,
        input,
        agent_review_target,
        emit_delta,
        run_roster,
        bench,
        work_authors,
        author_binaries,
        exec_bus,
        team,
        rule_council,
        stop,
        stand_in_judge,
    );
    (output, verdict, evidence)
}

type JudgedStep = (
    StepOutput,
    Option<crate::validator::AgentVerdict>,
    crate::workflow::UnitEvidence,
    Option<JudgeDecision>,
);

/// `run_roster` — the RUN's configured seat keys (`AgentSession::clis`): the judge is drawn from
/// the registry seats the launcher actually configured for this run (review of #449, RT-1), not
/// from every registry record; empty = no intersection (the bus path, tests). `bench` — the
/// run's BENCHED seats with their reasons (`AgentSession::benched_seats`, F-7R2-006): never a
/// judge — except a seat benched for governed work only (`BenchedSeat::governed_only`, C5: the
/// judge is ungoverned), which this drops first — and named in a fallback judge's disclosure (operator ruling 2026-10-14). `work_authors` —
/// for an evaluator unit, every seat that authored the work its judge reads
/// ([`crate::pipeline::work_authors`]): never a judge of it; `author_binaries` — the binaries
/// they ran ([`JudgeFallbackCtx::author_binaries`]).
///
/// `exec_bus` — the bus exec mediation resolved for this unit (`None` off exec): the pinned judge
/// publishes its evaluation request there ([`gate_eval_bus_db`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_unit_and_judge_with_decision(
    runner: &Arc<dyn StepRunner>,
    input: &StepInput,
    agent_review_target: Option<&str>,
    emit_delta: &DeltaSink,
    run_roster: &[String],
    bench: &[crate::domain::BenchedSeat],
    work_authors: &[String],
    author_binaries: Option<&[String]>,
    exec_bus: Option<&str>,
    team: Option<&crate::team::runner::TeamRunner>,
    rule_council: Option<&CouncilCtx<'_>>,
    stop: Option<crate::repo_checks::FloorStop>,
    stand_in_judge: Option<&crate::standin::JudgeStandIn>,
) -> JudgedStep {
    // (operator ruling 2026-10-14) The fallback judge seats, read from the registry per call —
    // only for a run the caller knows (its roster): the bus worker knows neither roster nor
    // bench, and its judge is the evaluator daemon's.
    let registry = if run_roster.is_empty() {
        Vec::new()
    } else {
        full_registry()
    };
    // (C5) The judge is an ungoverned engine call: a seat benched for governed work only (the
    // host-floor bench) still judges.
    let bench = &crate::domain::ungoverned_bench(bench);
    let benched: Vec<String> = bench.iter().map(|b| b.cli.clone()).collect();
    let pool = judge_fallback_pool(&registry);
    run_unit_and_judge_on_with_decision(
        runner,
        input,
        agent_review_target,
        emit_delta,
        &crate::registry_roster(),
        run_roster,
        &benched,
        JudgeFallbackCtx {
            pool: &pool,
            registry: &registry,
            bench,
            work_authors,
            author_binaries,
            // (PRODUCT-WORKS J4) Re-probe the run's due quota benches before the judge reads them.
            reprobe: !run_roster.is_empty(),
            rule_council,
            stand_in_judge,
        },
        exec_bus,
        team,
        stop,
    )
}

/// (PRODUCT-WORKS J4, core#1479) Re-probe every seat of `bench` whose quota or sign-in bench has
/// fallen due at `now` ([`crate::seat_bench::due_for_reprobe`]) with one cheap call
/// ([`crate::validator::reprobe_seat`]) on its `registry` record, and return the bench as it stands after them (a seat that answered
/// is dropped; one that did not is re-benched for longer) with the outcomes, for the actor to fold
/// ([`crate::workflow::UnitEvidence::bench_reprobes`]). A due seat with no registry record cannot be
/// asked and stays benched. Nothing is due: the bench comes back unchanged and nothing runs.
pub(crate) fn reprobe_due_benches(
    runner: &dyn StepRunner,
    registry: &[crate::AgenticCli],
    bench: &[crate::domain::BenchedSeat],
    now: i64,
    emit_delta: &DeltaSink,
    parent_run_id: Option<&str>,
) -> (
    Vec<crate::domain::BenchedSeat>,
    Vec<crate::seat_bench::BenchReprobe>,
) {
    let mut after = bench.to_vec();
    let reprobes: Vec<crate::seat_bench::BenchReprobe> = bench
        .iter()
        .filter(|b| crate::seat_bench::due_for_reprobe(b, now))
        .filter_map(|b| {
            let key = crate::team::runner::seat_key(&b.cli);
            let seat = registry
                .iter()
                .find(|c| c.key == b.cli)
                .or_else(|| registry.iter().find(|c| c.key == key))?;
            let answer = crate::validator::reprobe_seat(&b.cli, seat, runner, parent_run_id);
            let r = crate::seat_bench::reprobe_outcome(
                b,
                answer.as_deref().map_err(String::as_str),
                now,
            );
            engine_note(
                emit_delta,
                &match (r.returned, r.benched_until) {
                    (true, _) => format!(
                        "seat {} answered its re-probe after its bench ({}): back on the run's \
                         roster",
                        b.cli, b.reason
                    ),
                    (false, Some(until)) => format!(
                        "seat {} did not answer its re-probe after its bench ({}): benched again \
                         until {} (strike {})",
                        b.cli,
                        b.reason,
                        crate::seat_bench::iso(until),
                        r.strikes
                    ),
                    (false, None) => format!(
                        "seat {} did not answer its re-probe after its bench ({}): benched for \
                         the run ({})",
                        b.cli,
                        b.reason,
                        r.reason.as_deref().unwrap_or("its refusal does not lift")
                    ),
                },
            );
            Some(r)
        })
        .collect();
    crate::seat_bench::apply_reprobes(&mut after, &reprobes);
    (after, reprobes)
}

/// (core#782) The unit a floor fix's seat runs: the operator's note as the whole task, on
/// `fix.seat`, with a creator's write posture — not the read-only phase's skill, validator or
/// floor (those stay on the phase, which does not run again).
pub(crate) fn floor_fix_unit(
    unit: &crate::domain::WorkUnit,
    fix: &crate::repo_checks::FloorFix,
) -> crate::domain::WorkUnit {
    let mut u = unit.clone();
    u.description = format!(
        "Make exactly this fix in the worktree, and nothing else (core#782 floor fix): {} — The \
         `{}` phase reviewed this tree and its verdict stands; the engine's floor re-runs the \
         repository's checks on the tree you leave. Do not commit.",
        fix.note.split_whitespace().collect::<Vec<_>>().join(" "),
        unit.phase_id().unwrap_or("read-only"),
    );
    u.assigned_cli = Some(fix.seat.clone());
    u.assigned_invocation = None;
    u.role = crate::workflow::PhaseRole::Creator;
    u.executes_code = true;
    u.worktree_guarded = false;
    u.pre_build_scope = false;
    // A floor fix of a tests-only RUN stays tests-only, read from the run's flag (stamped
    // on every unit at dispatch), never from the cloned verify unit's own creator scope.
    u.tests_only_scope = unit.tests_only_run;
    u.skill_ref = None;
    u.validator = None;
    u.repo_checks_floor = false;
    // (codex r1 on wicked-core#889) The fixer is not the QE unit: no QE ledger root, no grant.
    u.qe_ledger_root = None;
    u.required_deliverables.clear();
    u.member_step = None;
    u.team = None;
    u
}

/// (core#969, core#970) An ENGINE note on a unit's live output (the floor's heartbeat, a floor fix,
/// a fallback judge): on a line of its own. The seat's own text streams through the same sink
/// with no trailing newline, so a bare note fused onto its last sentence (run 24590a4b:
/// "…confirming the bug and the fix empirically.agent validator: the run's judge is out …").
/// (core#1496) Whether `output` is an agent EVALUATOR's answer that says FAIL: its decisive
/// `VERDICT:` line (the fold's own parser) names `FAIL`. A FAIL is the reviewer saying no; it is
/// judged as a verdict whatever else went wrong in the turn (a nonzero exit after it, a tripwire
/// that would otherwise fail it over), so no other seat is ever asked in its place. A PASS earns
/// nothing here: a failed turn's PASS stays a failure (the turn may have been cut off, refused, or
/// echoed a verdict it never gave — codex r1), and the ladder moves it on.
pub(crate) fn evaluator_says_fail(unit: &crate::domain::WorkUnit, output: &str) -> bool {
    // The fold's own eligibility for an evaluator verdict (pipeline: role, no tool, not an engine-
    // internal unit), so a FAIL promoted here is always one the fold then judges (codex r2).
    unit.role == crate::workflow::PhaseRole::Evaluator
        && unit.tool_cmd.is_none()
        && !crate::execute_wrapped::is_engine_internal(unit)
        && crate::validator::parse_evaluator_verdict(output)
            .token
            .as_deref()
            == Some("FAIL")
}

/// (core#1496) An agent evaluator turn the runner reported `Failed` whose answer says FAIL
/// ([`evaluator_says_fail`]) is a completed turn: its status becomes `Ok`, so the fold judges the
/// FAIL (its gate, or a send-back) and the failover ladder, reserved for a turn with no verdict,
/// never re-runs it on another seat that might say PASS. Every other output is returned unchanged.
pub(crate) fn verdict_completes_the_turn(
    unit: &crate::domain::WorkUnit,
    mut output: StepOutput,
    emit_delta: &DeltaSink,
) -> StepOutput {
    if output.status != StepStatus::Failed || !evaluator_says_fail(unit, &output.output) {
        return output;
    }
    // (core#1743, codex xreview #2) A result the engine lost in settlement stays a failure: its
    // `failure` gate, not a verdict over work that did not come back.
    if crate::execute_wrapped::lost_result_reason(
        &output.output,
        (&output.run_id, output.unit_ix, output.attempt),
        false,
    )
    .is_some()
    {
        return output;
    }
    engine_note(
        emit_delta,
        "the seat's process reported a failure after it answered VERDICT: FAIL; that FAIL is the \
         step's result (core#1496), not a seat failure",
    );
    output.status = StepStatus::Ok;
    output
}

/// (core#1024 follow-up, core#1519 codex-check) The seat-secret guard's `refusal` applied to a
/// unit's output: the refusal leads the text, and a unit that folded Ok fails, so the work is not
/// carried on. Except an evaluator's FAIL (core#1496): a parsed FAIL stays the step's result and is
/// judged as one (its gate or send-back), never turned into a seat failure that fails over to a
/// seat that might say PASS; the refusal still leads the text the gate shows, saying so. Delivery
/// scans the work again before anything is pushed.
pub(crate) fn with_credential_refusal(
    unit: &crate::domain::WorkUnit,
    mut output: StepOutput,
    refusal: Option<String>,
) -> StepOutput {
    let Some(text) = refusal else {
        return output;
    };
    let fail_stands = output.status == StepStatus::Ok && evaluator_says_fail(unit, &output.output);
    output.output = if output.output.is_empty() {
        text
    } else if fail_stands {
        // AFTER the answer (codex confirm on core#1519): the gate shows a long answer's bounded
        // TAIL as its findings, so the refusal is never cut from them. Its line starts with the
        // marker, never `VERDICT`, so the reviewer's FAIL stays the decisive line.
        format!(
            "{}\n\n{text} The reviewer's VERDICT: FAIL above still stands as this step's result; \
             no other seat is asked in its place.",
            output.output
        )
    } else {
        format!("{text}\n\n{}", output.output)
    };
    if output.status == StepStatus::Ok && !fail_stands {
        output.status = StepStatus::Failed;
    }
    output
}

pub(crate) fn engine_note(emit_delta: &DeltaSink, text: &str) {
    emit_delta(&format!("\n{}\n", text.trim()));
}

/// (core#782) Run a floor fix's seat ([`floor_fix_unit`]), then hand back the read-only phase's
/// input for the floor that follows: its guard baseline re-taken on the fixed tree (a baseline
/// that cannot be re-taken stays, so the guard sees the fix as a mutation and denies — fail
/// closed) and the fixing seat excluded from any judge, beside the seat's own output. Whatever
/// the seat's turn did, the floor decides.
fn run_floor_fix(
    runner: &Arc<dyn StepRunner>,
    input: &StepInput,
    fix: &crate::repo_checks::FloorFix,
    emit_delta: &DeltaSink,
) -> (StepInput, StepOutput) {
    engine_note(
        emit_delta,
        &format!(
        "floor fix: seat '{}' makes the operator's fix; the `{}` phase does not run again — only \
         the floor re-runs, on the fixed tree",
        fix.seat,
        input.unit.phase_id().unwrap_or("read-only")
    ),
    );
    let fixer = StepInput {
        unit: floor_fix_unit(&input.unit, fix),
        ..input.clone()
    };
    let out = runner.run_unit_streaming(&fixer, emit_delta);
    if out.status != StepStatus::Ok {
        engine_note(
            emit_delta,
            &format!(
                "floor fix: seat '{}' ended {:?}; the floor still decides",
                fix.seat, out.status
            ),
        );
    }
    let mut next = input.clone();
    let git_dir = next
        .unit
        .worktree_baseline
        .as_ref()
        .and_then(|b| b.git_dir.clone());
    let rebased = match (next.workdir.as_deref(), git_dir) {
        (Some(wd), Some(gd)) => {
            crate::worktree_guard::snapshot_through(wd, std::path::Path::new(&gd))
                .map_err(|e| e.to_string())
        }
        _ => Err("no pinned worktree baseline to re-take".to_string()),
    };
    match rebased {
        Ok(snap) => next.unit.worktree_baseline = Some(snap),
        // No baseline at all: the guard reads the tree as UNVERIFIABLE and denies — never a
        // comparison that might let the fix (or anything else) through unjudged.
        Err(e) => {
            eprintln!(
                "wicked-core: unit {}: could not re-baseline after the floor fix ({e}); the \
                 guard cannot verify the tree and denies (fail-closed, core#782)",
                next.unit.ord
            );
            next.unit.worktree_baseline = None;
        }
    }
    if !next.unit.exclude_seats.contains(&fix.seat) {
        next.unit.exclude_seats.push(fix.seat.clone());
    }
    (next, out)
}

/// Cadence of the repo-checks floor heartbeat (crew #581 / F-BM-010): 5 min — well under the
/// watchdog's default `workerStallMinutes` (15). A setting below 5 would still read a live
/// floor as stalled (disclosed; the engine does not read crew settings).
const FLOOR_HEARTBEAT_EVERY: Duration = Duration::from_secs(300);

/// (rig run 1d372696) The unit's live note while a distinct seat judges the change (the hand-off
/// to floor gap read as 1.5 min with no event). A floor on a clean checkout runs alongside it
/// (power-speed-2), so the note no longer says "before the checks run".
const JUDGE_NOTE: &str = "judge: a judge seat is reviewing the change";

/// Run `work` while a scoped side thread emits `"<label> — N min"` through `emit` at `t = 0` and
/// then every `every` until `work` returns — liveness for a long, otherwise silent phase on the
/// unit's EXISTING live-output stream (`Command::CliOutputDelta` → the coalesced, durable,
/// relayed `unitOutputDelta`). The sink is `Send + Sync` (`workflow::DeltaSink`), and the
/// runner's own stdout/stderr drains already call it from scoped threads. The heartbeat thread
/// is stopped (channel send) and joined by the scope before the result is returned, so no frame
/// is ever emitted after `work` completed.
fn with_floor_heartbeat<R>(
    emit: &DeltaSink,
    label: &str,
    every: Duration,
    work: impl FnOnce() -> R,
) -> R {
    // The floor's passes are recorded on this thread and named by the ticker, so a floor that runs
    // the suite on the change, the base and the change again says which one it is in.
    let now: crate::repo_checks::FloorNow = Default::default();
    let passes = std::sync::Arc::clone(&now);
    std::thread::scope(|s| {
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        s.spawn(move || {
            let t0 = std::time::Instant::now();
            let doing = || {
                passes
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .describe()
                    .map(|d| format!("; {d}"))
                    .unwrap_or_default()
            };
            engine_note(emit, &format!("{label} — 0 min"));
            // Tick ONLY on a timeout. `Disconnected` means `stop_tx` was dropped without a send —
            // `work` panicked and the closure unwound — and the ticker must exit so the scope can
            // join it and propagate the panic; `is_err()` would spin here forever, emitting false
            // liveness for a floor that is already dead (review on #512).
            while matches!(
                stop_rx.recv_timeout(every),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ) {
                engine_note(
                    emit,
                    &format!("{label} — {} min{}", t0.elapsed().as_secs() / 60, doing()),
                );
            }
        });
        let r = crate::repo_checks::with_floor_now(&now, work);
        let _ = stop_tx.send(());
        r
    })
}

/// (core#2109) The unit's live note while the engine runs the QE executor's acceptance cases.
const ACCEPTANCE_NOTE: &str = "QE acceptance: the engine runs the declared acceptance cases";

/// (core#2109) The acceptance pass, beating like a floor so the stall watchdog never reads it as a
/// wedged worker, and ended by the run's `stop`: a cancel before or during it is `not_run`, so a
/// cancelled pass never stands behind a PASS.
fn acceptance_pass(
    emit: &DeltaSink,
    every: Duration,
    stop: Option<&crate::repo_checks::FloorStop>,
    pass: impl FnOnce() -> crate::qe_acceptance::cases::RawRun,
) -> crate::qe_acceptance::cases::RawRun {
    use crate::qe_acceptance::cases::{NotRunClass, RawRun};
    let stopped = |why: &str| RawRun {
        not_run: Some((
            NotRunClass::Cancelled,
            format!("the run stopped the acceptance pass ({why})"),
        )),
        ..RawRun::default()
    };
    if let Some(why) = stop.and_then(crate::repo_checks::FloorStop::reason) {
        return stopped(why);
    }
    with_floor_heartbeat(emit, ACCEPTANCE_NOTE, every, || {
        let raw = pass();
        match stop.and_then(crate::repo_checks::FloorStop::reason) {
            Some(why) if !matches!(raw.not_run, Some((NotRunClass::Cancelled, _))) => stopped(why),
            _ => raw,
        }
    })
}

/// (core#2109) The pass on the floor: a guarded checkout of the tree the unit started on (as the
/// verify floor's), removed after. A unit with no pinned tree runs nothing.
fn floor_acceptance(
    input: &StepInput,
    spec: &crate::qe_acceptance::cases::AcceptanceSpec,
    stop: Option<&crate::repo_checks::FloorStop>,
    emit: &DeltaSink,
) -> crate::qe_acceptance::cases::RawRun {
    use crate::qe_acceptance::cases::{NotRunClass, RawRun};
    let not_run = |why: String| RawRun {
        not_run: Some((NotRunClass::Infra, why)),
        ..RawRun::default()
    };
    let baseline = input.unit.worktree_baseline.as_ref();
    let (Some(wd), Some(tree), Some(git_dir)) = (
        input.workdir.as_deref(),
        baseline.map(|b| b.tree.as_str()),
        baseline.and_then(|b| b.git_dir.as_deref()),
    ) else {
        return not_run("the unit has no pinned tree to run the acceptance cases on".to_string());
    };
    let checkout = match crate::repo_checks::checkout_guarded_tree(
        wd,
        std::path::Path::new(git_dir),
        tree,
        &format!(
            "{}-{}-a{}-accept",
            input.run_id, input.unit.ord, input.attempt
        ),
    ) {
        Ok(c) => c,
        Err(why) => return not_run(format!("the tree could not be checked out: {why}")),
    };
    let ctx = crate::repo_checks::FloorContext {
        stage: crate::repo_checks::FloorStage::Verify,
        stop: stop.cloned(),
        git_dir: Some(std::path::PathBuf::from(git_dir)),
        run_id: Some(input.run_id.clone()),
        ..Default::default()
    };
    let raw = crate::acceptance_floor::run(&checkout.dir, &ctx, spec, stop, emit);
    drop(checkout);
    raw
}

/// (core#1217) The engine's reads of the tree between the seat's last turn and the floor: a git
/// snapshot of a large worktree on a loaded host took 4-5 min there with no event. Work that runs
/// longer than `after` says so on the run's stream, then once a minute, so the wait is named.
const PRE_FLOOR_NOTE: &str = "floor: reading the tree the seat left before the checks start";
const PRE_FLOOR_NOTE_AFTER: Duration = Duration::from_secs(20);

fn pre_floor_noted<R>(emit: &DeltaSink, after: Duration, work: impl FnOnce() -> R) -> R {
    std::thread::scope(|s| {
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        s.spawn(move || {
            let t0 = std::time::Instant::now();
            let mut wait = after;
            // As the heartbeat: tick ONLY on a timeout; a panicking `work` drops `done_tx`.
            while matches!(
                done_rx.recv_timeout(wait),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ) {
                engine_note(
                    emit,
                    &format!("{PRE_FLOOR_NOTE} — {} s", t0.elapsed().as_secs()),
                );
                wait = Duration::from_secs(60);
            }
        });
        let r = work();
        let _ = done_tx.send(());
        r
    })
}

/// The roster-injectable core of [`run_unit_and_judge`] — split out ONLY so the seat-selection (C1) is
/// unit-testable with a fabricated roster and no live registry. Production always passes the live
/// [`crate::registry_roster`].
#[cfg(test)]
fn run_unit_and_judge_with_roster(
    runner: &Arc<dyn StepRunner>,
    input: &StepInput,
    agent_review_target: Option<&str>,
    emit_delta: &DeltaSink,
    roster: &[crate::AgenticCli],
    run_roster: &[String],
    benched: &[String],
) -> (
    StepOutput,
    Option<crate::validator::AgentVerdict>,
    crate::workflow::UnitEvidence,
) {
    run_unit_and_judge_on(
        runner,
        input,
        agent_review_target,
        emit_delta,
        roster,
        run_roster,
        benched,
        JudgeFallbackCtx::default(),
        None,
        None,
        None,
    )
}

/// [`run_unit_and_judge_with_roster`] with the fallback judge armed (operator ruling 2026-10-14):
/// `fallback` is what production reads from the registry and the run's bench.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn run_unit_and_judge_with_fallback(
    runner: &Arc<dyn StepRunner>,
    input: &StepInput,
    emit_delta: &DeltaSink,
    roster: &[crate::AgenticCli],
    run_roster: &[String],
    bench: &[crate::domain::BenchedSeat],
    pool: &[crate::AgenticCli],
    work_authors: &[String],
) -> (
    StepOutput,
    Option<crate::validator::AgentVerdict>,
    crate::workflow::UnitEvidence,
) {
    run_unit_and_judge_with_launches(
        runner,
        input,
        emit_delta,
        roster,
        run_roster,
        bench,
        pool,
        work_authors,
        Some(&[]),
    )
}

/// [`run_unit_and_judge_with_fallback`] with the authors' recorded binaries (codex r2/r3).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn run_unit_and_judge_with_launches(
    runner: &Arc<dyn StepRunner>,
    input: &StepInput,
    emit_delta: &DeltaSink,
    roster: &[crate::AgenticCli],
    run_roster: &[String],
    bench: &[crate::domain::BenchedSeat],
    pool: &[crate::AgenticCli],
    work_authors: &[String],
    author_binaries: Option<&[String]>,
) -> (
    StepOutput,
    Option<crate::validator::AgentVerdict>,
    crate::workflow::UnitEvidence,
) {
    // (C5) The judge is an ungoverned engine call: a seat benched for governed work only (the
    // host-floor bench) still judges.
    let bench = &crate::domain::ungoverned_bench(bench);
    let benched: Vec<String> = bench.iter().map(|b| b.cli.clone()).collect();
    run_unit_and_judge_on(
        runner,
        input,
        None,
        emit_delta,
        roster,
        run_roster,
        &benched,
        JudgeFallbackCtx {
            pool,
            registry: roster,
            bench,
            work_authors,
            author_binaries,
            reprobe: false,
            rule_council: None,
            stand_in_judge: None,
        },
        None,
        None,
        None,
    )
}

/// [`run_unit_and_judge_with_fallback`] on a stand-in-aware run: the actor's `stand_in` (its
/// awareness and the offer) handed to the judge, as `dispatch_unit_with` does.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn run_unit_and_judge_standing_in(
    runner: &Arc<dyn StepRunner>,
    input: &StepInput,
    roster: &[crate::AgenticCli],
    run_roster: &[String],
    bench: &[crate::domain::BenchedSeat],
    stand_in: &crate::standin::JudgeStandIn,
) -> JudgedStep {
    let bench = &crate::domain::ungoverned_bench(bench);
    let benched: Vec<String> = bench.iter().map(|b| b.cli.clone()).collect();
    run_unit_and_judge_on_with_decision(
        runner,
        input,
        None,
        &|_| {},
        roster,
        run_roster,
        &benched,
        JudgeFallbackCtx {
            pool: &[],
            registry: roster,
            bench,
            work_authors: &[],
            author_binaries: Some(&[]),
            reprobe: false,
            rule_council: None,
            stand_in_judge: Some(stand_in),
        },
        None,
        None,
        None,
    )
}

/// (test) Dispatch `unit`'s judge as `dispatch_unit` hands it over — the run's roster and bench, the
/// work's creators, and on an aware run the stand-in offer — over fabricated seats: every real
/// seat refuses (signed out), a stand-in seat answers PASS. Returns the seat the verdict names and
/// every judge seat launched, in order. No live CLI.
#[cfg(test)]
pub(crate) fn dispatched_judge_seat(
    unit: &crate::domain::WorkUnit,
    roster: &[crate::AgenticCli],
    run_roster: &[String],
    bench: &[crate::domain::BenchedSeat],
    work_authors: &[String],
    stand_in: &crate::standin::JudgeStandIn,
) -> (Option<String>, Vec<String>) {
    struct Refusing(std::sync::Mutex<Vec<String>>);
    impl StepRunner for Refusing {
        fn run_unit(&self, input: &StepInput) -> StepOutput {
            let seat = input.unit.assigned_cli.clone().unwrap_or_default();
            let output = if input.unit.session_id == "validator" {
                self.0.lock().unwrap().push(seat.clone());
                if wicked_apps_core::spawn::seat_id::is_stand_in(&seat) {
                    "PASS\nread the work cold\nPASS".to_string()
                } else {
                    "Not logged in · Please run /login".to_string()
                }
            } else {
                "did the work".to_string()
            };
            StepOutput {
                run_id: input.run_id.clone(),
                unit_ix: input.unit_ix,
                attempt: input.attempt,
                output,
                status: StepStatus::Ok,
                usage: None,
                files: Vec::new(),
                tools: Vec::new(),
                governed: false,
            }
        }
    }
    let seen = Arc::new(Refusing(std::sync::Mutex::new(Vec::new())));
    let runner: Arc<dyn StepRunner> = seen.clone();
    let input = StepInput {
        base_commit: None,
        run_id: "r".into(),
        unit_ix: unit.ord as usize,
        attempt: 1,
        unit: unit.clone(),
        workflow_id: "review-change".into(),
        entity_mode: EntityMode::Isolated,
        workdir: Some(std::env::temp_dir()),
        governance: None,
        prior_outputs: Vec::new(),
        elicitation_epoch: 0,
        process_gen: None,
        launch_seq: 0,
        required_skills: Vec::new(),
    };
    let bench = &crate::domain::ungoverned_bench(bench);
    let benched: Vec<String> = bench.iter().map(|b| b.cli.clone()).collect();
    let (_, verdict, _) = run_unit_and_judge_on(
        &runner,
        &input,
        None,
        &|_| {},
        roster,
        run_roster,
        &benched,
        JudgeFallbackCtx {
            pool: &[],
            registry: roster,
            bench,
            work_authors,
            author_binaries: Some(&[]),
            reprobe: false,
            rule_council: None,
            stand_in_judge: Some(stand_in),
        },
        None,
        None,
        None,
    );
    let launched = seen.0.lock().unwrap().clone();
    (verdict.and_then(|v| v.judge_cli), launched)
}

/// (PRODUCT-WORKS J4) The production judge path with the re-probe armed: what [`run_unit_and_judge`]
/// does, over a fabricated `roster` (the registry the due seats are looked up in).
#[cfg(test)]
fn run_unit_and_judge_reprobing(
    runner: &Arc<dyn StepRunner>,
    input: &StepInput,
    roster: &[crate::AgenticCli],
    run_roster: &[String],
    bench: &[crate::domain::BenchedSeat],
) -> (
    StepOutput,
    Option<crate::validator::AgentVerdict>,
    crate::workflow::UnitEvidence,
) {
    let bench = &crate::domain::ungoverned_bench(bench);
    let benched: Vec<String> = bench.iter().map(|b| b.cli.clone()).collect();
    run_unit_and_judge_on(
        runner,
        input,
        None,
        &|_| {},
        roster,
        run_roster,
        &benched,
        JudgeFallbackCtx {
            pool: &[],
            registry: roster,
            bench,
            work_authors: &[],
            author_binaries: Some(&[]),
            reprobe: true,
            rule_council: None,
            stand_in_judge: None,
        },
        None,
        None,
        None,
    )
}

/// [`run_unit_and_judge_with_roster`] with a team runner (T5 tests): the worker-thread seam's
/// `step.claimed` / injector / gate wait around the same judge paths.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_unit_and_judge_with_team(
    runner: &Arc<dyn StepRunner>,
    input: &StepInput,
    emit_delta: &DeltaSink,
    roster: &[crate::AgenticCli],
    exec_bus: Option<&str>,
    team: Option<&crate::team::runner::TeamRunner>,
) -> (
    StepOutput,
    Option<crate::validator::AgentVerdict>,
    crate::workflow::UnitEvidence,
) {
    run_unit_and_judge_on(
        runner,
        input,
        None,
        emit_delta,
        roster,
        &[],
        &[],
        JudgeFallbackCtx::default(),
        exec_bus,
        team,
        None,
    )
}

/// The seats a judge may be drawn from: the run's CONFIGURED registry seats, in registry order
/// (review RT-1: an ordinary run is judged on its own seats). Only a run whose roster names NO
/// registry seat (an ad-hoc launch roster, a test's fabricated keys) draws from the registry, minus
/// the opt-in seats it did not pick (operator ruling 2026-10-11: opencode judges only when the run
/// picked it) — there is nothing to intersect with, and a judge must exist.
///
/// (core#937) NEVER a registry seat outside a configured run's pool. #893 let a pinned judge reach
/// outside seats when no configured seat was distinct; on run 0d2b9fa4 that seated the judge on
/// copilot — deselected in the launch wizard, its CLI rejecting both `--acp` and `-p` — and every
/// approve re-ran the step into the same failure. A run whose own seats hold no distinct judge now
/// reaches its gate's explicit `judge_unavailable` / judge-skipped path, where the operator decides.
pub(crate) fn judge_pool<'a>(
    roster: &'a [crate::AgenticCli],
    run_roster: &[String],
) -> Vec<&'a crate::AgenticCli> {
    let configured: Vec<&crate::AgenticCli> = roster
        .iter()
        .filter(|c| in_run_roster(run_roster, &c.key))
        .collect();
    if !configured.is_empty() {
        return configured;
    }
    roster
        .iter()
        .filter(|c| {
            // An opt-in seat the run picked under an instance key (`opencode#2`) counts.
            let picked = run_roster
                .iter()
                .any(|k| wicked_apps_core::spawn::seat_cli_key(k) == c.key);
            !wicked_council::registry::is_opt_in(&c.key) || picked
        })
        .collect()
}

/// (core#937, codex r1) Whether registry seat `key` is one the run configured: its own key, or the
/// CLI of an instance key the launch named (`claude#2` configures the `claude` seat). An
/// instance-only roster used to match nothing and so drew the whole registry.
pub(crate) fn in_run_roster(run_roster: &[String], key: &str) -> bool {
    run_roster
        .iter()
        .any(|k| k == key || wicked_apps_core::spawn::seat_cli_key(k) == key)
}

/// The invocation identity of every author key, resolved against `registry` (the full, unfiltered
/// registry), so the exclusion holds even when an author's own record was benched out of the pool.
pub(crate) fn author_identities(excluded: &[&str], registry: &[crate::AgenticCli]) -> Vec<String> {
    excluded
        .iter()
        .map(|k| crate::validator::excluded_identity(k, registry))
        .collect()
}

/// `seats` minus every seat that is not itself an author key but invokes an author's binary
/// (`author_ids`, resolved against the full registry). The authors' own seats stay: the rotation
/// anchors on them and excludes them by identity itself.
pub(crate) fn without_author_binaries(
    seats: &[crate::AgenticCli],
    excluded: &[&str],
    author_ids: &[String],
) -> Vec<crate::AgenticCli> {
    seats
        .iter()
        .filter(|c| {
            excluded.contains(&c.key.as_str())
                || !author_ids.contains(&crate::validator::seat_identity(c))
        })
        .cloned()
        .collect()
}

/// Whether a pinned judge can come only from seats the run did not configure: the run's own
/// unbenched seats (`run_unbenched`, authors' binaries removed) hold no distinct judge.
fn outside_seats_only(excluded: &[&str], run_unbenched: &[crate::AgenticCli]) -> bool {
    !crate::validator::distinct_judge_available(excluded, run_unbenched)
}

/// The roster a judge rotation walks: the run's configured seats when one of them is distinct from
/// the work's authors (`excluded`), else the whole ordered pool ([`judge_pool`]: configured
/// first, then the registry's other seats). Keeping the rotation on the configured seats whenever
/// they suffice is what makes an outside seat a last resort rather than a rotation peer.
fn judge_roster<'a>(
    excluded: &[&str],
    configured: &'a [crate::AgenticCli],
    all: &'a [crate::AgenticCli],
) -> &'a [crate::AgenticCli] {
    if crate::validator::distinct_judge_available(excluded, configured) {
        configured
    } else {
        all
    }
}

/// (rejudge) The seats a unit's last attempt's TEAM LEDGER names as authors or corroborators of a
/// finding — the monitors its judge never is (DES-001 §6.2). Empty off the bus transport.
pub(crate) fn unit_team_monitors(unit: &crate::domain::WorkUnit) -> Vec<String> {
    let mut out: Vec<String> = unit
        .team
        .as_ref()
        .filter(|t| t.transport == crate::team::events::Transport::Bus)
        .and_then(|t| t.ledger.as_ref())
        .map(crate::team::runner::ledger_authors)
        .unwrap_or_default();
    // …and those of the seat attempt an earlier re-judge carried: a re-judge attempt's own team
    // snapshot is fresh, so its ledger no longer names the monitors of the work still judged.
    for m in unit
        .requested_rejudge
        .iter()
        .flat_map(|r| r.monitors.iter())
    {
        if !out.contains(m) {
            out.push(m.clone());
        }
    }
    out
}

/// (rejudge) The judge seats the engine's own selection would draw from NOW for `unit`'s gate, and
/// every run seat it would not, with why — the readiness of a [`crate::workflow::HumanDecision::Rejudge`].
/// The same exclusions the judge applies ([`run_unit_and_judge_on_with_decision`]): the work's authors and the
/// launch exclusion, the team monitors its ledger names, the pinned validator's author on a pinned
/// gate, an evaluator unit's creators (re-admitted only when nothing else is left, as the rotation
/// does), seats that share an author's binary, the run's bench and seats the launcher found
/// unusable. When every distinct preferred seat is benched, the fallback seats that may judge in
/// their place ([`fallback_candidates`]) are the eligible ones; when a preferred seat is eligible
/// they follow it (a preferred judge that fails as a seat falls back to them). Pure over its
/// inputs: `roster` is [`crate::registry_roster`], `pool` / `registry` the fallback context
/// ([`judge_fallback_pool`] / [`full_registry`]).
/// The judge pool's reason for a seat recorded as having built the work.
const BUILT_THIS_WORK: &str = "built this work";

// Kept for the readiness tests that pin the unaware read; production calls `rejudge_seats_for`.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn rejudge_seats(
    unit: &crate::domain::WorkUnit,
    roster: &[crate::AgenticCli],
    run_roster: &[String],
    bench: &[crate::domain::BenchedSeat],
    work_authors: &[String],
    author_binaries: Option<&[String]>,
    pool: &[crate::AgenticCli],
    registry: &[crate::AgenticCli],
) -> (Vec<String>, Vec<crate::MissingJudgeSeat>) {
    rejudge_seats_for(
        unit,
        roster,
        run_roster,
        bench,
        work_authors,
        author_binaries,
        pool,
        registry,
        false,
    )
}

/// [`rejudge_seats`] for a run that may be stand-in-aware. On an AWARE run a work creator is
/// never re-admitted as the judge (DES-STANDIN-001 §3.6): dispatch excludes the creators
/// outright and, with no distinct judge left, takes the stand-in offer or holds — so the
/// readiness excludes them the same way instead of the rotation's `exclude_creators` fallback.
/// `stand_in_aware == false` is [`rejudge_seats`] exactly.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rejudge_seats_for(
    unit: &crate::domain::WorkUnit,
    roster: &[crate::AgenticCli],
    run_roster: &[String],
    bench: &[crate::domain::BenchedSeat],
    work_authors: &[String],
    author_binaries: Option<&[String]>,
    pool: &[crate::AgenticCli],
    registry: &[crate::AgenticCli],
    stand_in_aware: bool,
) -> (Vec<String>, Vec<crate::MissingJudgeSeat>) {
    use crate::team::runner::seat_key;
    let observed = crate::observed_provider::Observed {
        providers: unit.observed_providers.clone(),
        complete: !unit.providers_unobserved && !unit.observed_providers.is_empty(),
    };
    let _judging = crate::observed_provider::JudgingWork::of(&observed);
    // (PRODUCT-WORKS J4) A seat whose QUOTA bench has fallen due is a candidate: the re-judge's
    // attempt re-probes it before its judge reads the bench, and seats it when it answers.
    let bench = crate::domain::ungoverned_bench(&crate::seat_bench::without_due(
        bench,
        crate::seat_bench::now_ms(),
    ));
    let benched: Vec<String> = bench.iter().map(|b| b.cli.clone()).collect();
    let pinned = unit.validator.as_ref().is_some_and(|v| v.approved);
    let work_author = unit
        .assigned_cli
        .clone()
        .unwrap_or_else(|| crate::validator::DETERMINISTIC_VALIDATOR_SEAT.to_string());
    // (party, why) — instance and cli key, first reason wins.
    let mut parties: Vec<(String, &'static str)> = Vec::new();
    fn party(parties: &mut Vec<(String, &'static str)>, k: &str, why: &'static str) {
        for key in [k, crate::team::runner::seat_key(k)] {
            if !key.is_empty() && !parties.iter().any(|(p, _)| p == key) {
                parties.push((key.to_string(), why));
            }
        }
    }
    // The rotation anchors on the first excluded key: the pinned validator's author leads on a
    // pinned gate, the work's author otherwise — as the judge's own `excluded` is built.
    if pinned {
        party(
            &mut parties,
            crate::validator::DETERMINISTIC_VALIDATOR_SEAT,
            "authors the pinned validator, so it never judges against it",
        );
    }
    // (core#1143) The unit's OWN seat never judges its own output — but it built the work only
    // when the unit is one that builds (a Build/Recon author or a Creator). An evaluator's seat
    // wrote the review; a neutral test step's seat ran it. Rig run 85ddad0d's review gate said
    // "Codex (built this work)" of the seat that wrote the review while Claude built the fix.
    // `authors_by_dispatch`, not `authors_work`: a read step with a recorded floor-fix author
    // counts as authoring work, but its own seat wrote nothing (xreview on #1147).
    let own_why: &'static str = if unit.role == crate::workflow::PhaseRole::Creator
        || crate::pipeline::authors_by_dispatch(unit)
    {
        BUILT_THIS_WORK
    } else if unit.role == crate::workflow::PhaseRole::Evaluator {
        "wrote this review, so it never judges its own verdict"
    } else {
        "ran this step, so it never judges its own output"
    };
    party(&mut parties, &work_author, own_why);
    for a in &unit.authored_by {
        party(&mut parties, a, BUILT_THIS_WORK);
    }
    // A seat that built the work (it is recorded as this unit's author) is said to have built it,
    // whatever else it is; the unit's own seat is said to be what it is here.
    let built = |k: &str| unit.authored_by.iter().any(|a| a == k || seat_key(a) == k);
    for (k, why) in parties.iter_mut() {
        if built(k) {
            *why = BUILT_THIS_WORK;
        } else if *k == work_author || seat_key(k) == seat_key(&work_author) {
            *why = own_why;
        }
    }
    for a in &unit.exclude_seats {
        party(&mut parties, a, "excluded from judging this step at launch");
    }
    let monitors_from = parties.len();
    for a in &unit_team_monitors(unit) {
        party(
            &mut parties,
            a,
            "monitored this step for the team, so it never grades its own findings",
        );
    }
    let base_len = parties.len();
    // (core#954) An evaluator unit's judge excludes the work's creators — and the binaries they
    // ran — unless that leaves no preferred seat; then the rotation re-admits them.
    let evaluator = unit.role == crate::workflow::PhaseRole::Evaluator;
    if evaluator {
        for a in work_authors {
            party(&mut parties, a, "created the work this review reads");
        }
    }
    let creator_bins: Vec<String> = if evaluator && !work_authors.is_empty() {
        author_binaries.map(<[String]>::to_vec).unwrap_or_default()
    } else {
        Vec::new()
    };
    let unbenched: Vec<crate::AgenticCli> = judge_pool(roster, run_roster)
        .into_iter()
        .filter(|c| c.health.as_ref().is_none_or(|h| h.usable))
        .cloned()
        .collect();
    let eligible_pool: Vec<crate::AgenticCli> = unbenched
        .iter()
        .filter(|c| !benched.iter().any(|b| b == &c.key))
        .cloned()
        .collect();
    // (core#1540) Readiness uses the gate's admission rules, before reading availability.
    let baseline = parties[..monitors_from]
        .iter()
        .map(|(p, _)| p.clone())
        .collect::<Vec<_>>();
    let monitors = parties[monitors_from..base_len]
        .iter()
        .map(|(p, _)| p.clone())
        .collect::<Vec<_>>();
    let creators = if evaluator {
        work_authors
            .iter()
            .flat_map(|k| [k.clone(), seat_key(k).to_string()])
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let mut excluded = baseline.iter().map(String::as_str).collect::<Vec<_>>();
    if pinned {
        readmit_validator_author(
            &mut excluded,
            unit,
            &work_author,
            roster,
            observed.known(),
            &|ex| {
                let ids = author_identities(ex, roster);
                crate::validator::distinct_judge_available(
                    ex,
                    &without_author_binaries(&unbenched, ex, &ids),
                )
            },
        );
    }
    let has_judge = |ex: &[&str]| {
        let mut ids = author_identities(ex, roster);
        ids.extend(creator_bins.iter().cloned());
        crate::validator::independent_judge_available(
            ex,
            &without_author_binaries(&eligible_pool, ex, &ids),
        )
    };
    let monitor_fallback = exclude_monitors(&mut excluded, &monitors, &creators, has_judge);
    // (DES-STANDIN-001 §3.6) As dispatch does on an aware run: the creators are excluded outright,
    // never re-admitted; the stand-in offer or the hold decides when no other judge is left.
    let creator_fallback = if stand_in_aware {
        for c in &creators {
            if !excluded.contains(&c.as_str()) {
                excluded.push(c.as_str());
            }
        }
        None
    } else {
        exclude_creators(&mut excluded, &creators, has_judge)
    };
    parties.retain(|(k, _)| excluded.contains(&k.as_str()));
    // A creator that also monitored stays out as a creator once the monitors are re-admitted
    // (xreview on #1165).
    if monitor_fallback.is_some() {
        for (k, why) in parties.iter_mut() {
            if monitors.contains(k) && creators.contains(k) {
                *why = "created the work this review reads";
            }
        }
    }
    // The preferred judges (the run's own seats, bench applied), the distinct seats the bench took
    // out, and the authors' identities — as the rotation computes them.
    let preferred_for = |parties: &[(String, &'static str)], bins: &[String]| {
        let excluded: Vec<&str> = parties.iter().map(|(p, _)| p.as_str()).collect();
        let mut ids = author_identities(&excluded, roster);
        ids.extend(bins.iter().cloned());
        let preferred = crate::validator::distinct_judge_keys(
            &excluded,
            &without_author_binaries(&eligible_pool, &excluded, &ids),
        );
        let lost: Vec<String> = crate::validator::distinct_judge_keys(
            &excluded,
            &without_author_binaries(&unbenched, &excluded, &ids),
        )
        .into_iter()
        .filter(|k| !preferred.contains(k))
        .collect();
        (preferred, lost, ids)
    };
    let bins = if creator_fallback.is_none() {
        creator_bins.as_slice()
    } else {
        &[]
    };
    let (mut preferred, lost, ids) = preferred_for(&parties, bins);
    // A FALLBACK judge stands in when the preferred ones are benched or fail as seats — never when
    // no distinct seat ever existed (the judge is skipped), and never when an author's binary is
    // unknown (`fallback_ids` in the rotation: no seat can be shown distinct from it).
    let fallback: Vec<String> = match author_binaries {
        Some(bins)
            if !(preferred.is_empty() && lost.is_empty())
                && crate::pipeline::author_binaries_known(unit) =>
        {
            let excluded: Vec<&str> = parties.iter().map(|(p, _)| p.as_str()).collect();
            let mut fids = ids.clone();
            fids.extend(bins.iter().cloned());
            fids.extend(unit.authored_binaries.iter().cloned());
            if let Some(k) = unit.assigned_cli.as_deref() {
                fids.push(launched_identity(k, unit.assigned_invocation.clone()));
            }
            let fparties = fallback_parties(&excluded, work_authors);
            fallback_candidates(pool, registry, &fparties, &fids, &benched, &[])
                .unwrap_or_default()
                .into_iter()
                .map(|c| c.key)
                .filter(|k| !preferred.contains(k))
                .collect()
        }
        _ => Vec::new(),
    };
    preferred.sort_by_key(|s| crate::observed_provider::known_to_share(s));
    let mut seats = preferred;
    seats.extend(fallback);
    let missing = run_roster
        .iter()
        .filter(|k| !seats.contains(k))
        .map(|k| {
            let reason = if let Some((_, why)) = parties
                .iter()
                .find(|(p, _)| p == k || p.as_str() == seat_key(k))
            {
                (*why).to_string()
            } else if let Some(why) = bench_reason(&bench, k) {
                format!("benched for this run: {}", short_reason(why))
            } else if let Some(h) = roster
                .iter()
                .find(|c| c.key == *k || c.key == seat_key(k))
                .and_then(|c| c.health.as_ref())
                .filter(|h| !h.usable)
            {
                format!(
                    "not usable now: {}",
                    h.reason
                        .as_deref()
                        .unwrap_or("the launcher found it unusable")
                )
            } else if !roster.iter().any(|c| c.key == *k || c.key == seat_key(k)) {
                "not a judge seat on this computer (no registry record)".to_string()
            } else {
                "runs the same CLI as a party to this work".to_string()
            };
            crate::MissingJudgeSeat {
                seat: k.clone(),
                reason,
            }
        })
        .collect();
    (seats, missing)
}

/// (core#772) When NO identity-distinct judge remains on the run's unbenched roster but one
/// WOULD exist without the run's bench, the judge is unavailable because of SEAT FAILURES earlier
/// in the run (a quota / sign-in / empty answer while judging) — not because the run never had
/// a distinct seat. That is a fail-closed seat-failure verdict naming the benched seats (booked
/// `judge_unavailable`, the human gate opens), never a skipped judge: skipping would let the
/// retry after a judge's quota refusal pass on the deterministic floor alone. `None` when a
/// distinct judge is still available, or when none ever was (the pre-existing UNGATED path).
fn benched_judge_unavailable(
    who: &str,
    excluded: &[&str],
    roster: &[crate::AgenticCli],
    unbenched: &[crate::AgenticCli],
    benched: &[String],
    bench: &[crate::domain::BenchedSeat],
) -> Option<BenchedJudge> {
    if benched.is_empty() || crate::validator::distinct_judge_available(excluded, roster) {
        return None;
    }
    let lost_keys: Vec<String> = crate::validator::distinct_judge_keys(excluded, unbenched)
        .into_iter()
        .filter(|k| benched.iter().any(|b| b == k))
        .collect();
    if lost_keys.is_empty() {
        return None;
    }
    let lost: Vec<String> = lost_keys
        .iter()
        .map(|k| match bench_reason(bench, k) {
            // (operator ruling 2026-10-14) The bench's own words when the run recorded them: a
            // launcher bench (codex's worktree bench) is not "a seat failure".
            Some(why) => format!("{k} (benched for this run: {})", short_reason(why)),
            None => format!("{k} (benched for this run after a seat failure)"),
        })
        .collect();
    Some(BenchedJudge {
        held: crate::validator::AgentVerdict::from_judge_error(
            who,
            crate::validator::JudgeUnavailable {
                refusals: lost.clone(),
            }
            .into(),
        ),
        lost_keys,
        lost,
    })
}

/// [`benched_judge_unavailable`]'s hold: the seat-failure verdict, and the benched preferred
/// judges it names (keys, and the refusal lines the verdict quotes).
struct BenchedJudge {
    held: crate::validator::AgentVerdict,
    lost_keys: Vec<String>,
    lost: Vec<String>,
}

/// (operator ruling 2026-10-14) The seats that may judge IN PLACE of the run's preferred judge
/// when every preferred judge seat is benched for the run or fails as a seat while judging, in
/// preference order: Claude Code, then Antigravity. `WICKED_JUDGE_FALLBACK` (comma-separated
/// keys, read at call time) narrows or reorders the list — only these two keys are honoured; empty or
/// `off` disables the fallback, which keeps the pre-ruling hold (`judge_unavailable`).
pub(crate) const JUDGE_FALLBACK_SEATS: &[&str] = &["claude", "agy"];

/// The judge's run context beyond its roster (operator ruling 2026-10-14): the fallback seats'
/// registry records (`pool`, [`judge_fallback_pool`]), the FULL registry they and every party's
/// identity are resolved against (`registry`), the run's bench WITH its reasons
/// (`AgentSession::benched_seats`, named in the disclosure), and the authors of the work an
/// evaluator unit's judge reads (`work_authors`, [`crate::pipeline::work_authors`]: the creator
/// never judges its own work). The default (all empty) is "no fallback, no extra authors": the bus
/// worker, which knows none of them, and the tests that pin the pre-ruling paths.
#[derive(Clone, Copy, Default)]
pub(crate) struct JudgeFallbackCtx<'a> {
    pub pool: &'a [crate::AgenticCli],
    pub registry: &'a [crate::AgenticCli],
    pub bench: &'a [crate::domain::BenchedSeat],
    pub work_authors: &'a [String],
    /// The binaries those authors actually ran ([`crate::pipeline::work_author_binaries`]); `None`
    /// when one cannot be established — then no fallback judge is seated.
    pub author_binaries: Option<&'a [String]>,
    /// (PRODUCT-WORKS J4) Re-probe the seats of `bench` whose QUOTA bench has fallen due, against
    /// `registry`, right before the judge reads the bench: after the unit's own work, so a bench
    /// that fell due while the worker ran is asked too ([`reprobe_due_benches`]). The outcomes ride
    /// [`crate::workflow::UnitEvidence::bench_reprobes`]. `false` (the default): no probe.
    pub reprobe: bool,
    /// (DES-RULE-CHECK-001 rev 2) The rule council a disputed rule goes to; `None` (the bus path,
    /// tests): a dispute holds.
    pub rule_council: Option<&'a CouncilCtx<'a>>,
    /// (DES-STANDIN-001 §3.6) The stand-in the run's actor offered this unit's pinned judge
    /// ([`crate::standin::judge_offer`]): taken only when no distinct judge is left. `None` on an
    /// unaware or unconsented run, the bus path and tests.
    pub stand_in_judge: Option<&'a crate::standin::JudgeStandIn>,
}

/// (codex r1 on the fallback) The parties a FALLBACK judge must be distinct from: the judge's own
/// exclusion plus every seat that authored the work an evaluator unit's judge reads
/// (`work_authors`, instance and cli key). The run's own rotation keeps its pre-ruling exclusion.
fn fallback_parties<'a>(excluded: &[&'a str], work_authors: &'a [String]) -> Vec<&'a str> {
    let mut out: Vec<&'a str> = excluded.to_vec();
    for a in work_authors {
        for k in [a.as_str(), wicked_apps_core::spawn::seat_cli_key(a)] {
            if !out.contains(&k) {
                out.push(k);
            }
        }
    }
    out
}

/// (core#954, operator decision 2026-10-17) Widen an evaluator unit's judge exclusion with the
/// work's `creators` when a judge distinct from all of them remains (`has_judge`, asked of the
/// widened set over the path's own eligible seats). When none does, `excluded` is left as it was
/// and the reason is returned: the rotation then judges as before, and a creator that judges is
/// disclosed ([`disclose_creator_judge`]) — never silently.
fn exclude_creators<'a>(
    excluded: &mut Vec<&'a str>,
    creators: &'a [String],
    has_judge: impl Fn(&[&str]) -> bool,
) -> Option<String> {
    if creators.is_empty() {
        return None;
    }
    let mut widened = excluded.clone();
    widened.extend(
        creators
            .iter()
            .map(String::as_str)
            .filter(|c| !excluded.contains(c)),
    );
    if has_judge(&widened) {
        *excluded = widened;
        return None;
    }
    Some(format!(
        "no eligible judge seat distinct from the work's creators [{}]",
        creators.join(", ")
    ))
}

/// (crew#972) Widen a judge's exclusion with the TEAM MONITORS that raised a finding on this step
/// (DES-001 §6.2: a monitor never grades its own finding) only while a judge distinct from them
/// AND from the work's `creators` remains (`has_judge`, asked of that set over the path's own
/// eligible seats). When none does, `excluded` is left as it was and the reason is returned: a
/// monitor then may judge, disclosed ([`disclose_monitor_judge`]) — never silently. Rig run
/// 115fabdb: after a stall reassign codex -> pi, codex monitored the review and raised findings;
/// with claude the validator author and creator and copilot benched, no judge was left and the
/// operator had to judge the gate although codex was signed in and had built nothing.
fn exclude_monitors<'a>(
    excluded: &mut Vec<&'a str>,
    monitors: &'a [String],
    creators: &[String],
    has_judge: impl Fn(&[&str]) -> bool,
) -> Option<String> {
    let extra: Vec<&'a str> = monitors
        .iter()
        .map(String::as_str)
        .filter(|m| !excluded.contains(m))
        .collect();
    if extra.is_empty() {
        return None;
    }
    let mut widened = excluded.clone();
    widened.extend(extra.iter().copied());
    let mut probe: Vec<&str> = widened.clone();
    probe.extend(
        creators
            .iter()
            .map(String::as_str)
            .filter(|c| !widened.contains(c)),
    );
    if has_judge(&probe) {
        *excluded = widened;
        return None;
    }
    let mut names: Vec<&str> = Vec::new();
    for m in &extra {
        let k = crate::team::runner::seat_key(m);
        if !names.contains(&k) {
            names.push(k);
        }
    }
    Some(format!(
        "no eligible judge seat distinct from the team monitors that raised findings on this step [{}]",
        names.join(", ")
    ))
}

/// (core#1610) Undo only the monitor widening for a retry, preserving the original exclusions
/// and any creators excluded afterward. A creator that is also a monitor stays excluded.
fn monitor_retry_excluded<'a>(
    excluded: &[&'a str],
    without_monitors: &[&str],
    creators: &[String],
) -> Vec<&'a str> {
    excluded
        .iter()
        .copied()
        .filter(|seat| {
            without_monitors.contains(seat) || creators.iter().any(|c| c.as_str() == *seat)
        })
        .collect()
}

/// (crew#972) A verdict rendered by a team monitor that [`exclude_monitors`] re-admitted: labelled
/// on the gate, its receipt and the delivery receipt as a [`crate::assurance::JudgeFallback`] (no
/// preferred seat — there was none) and named in the run's live output. The monitor is still a
/// seat distinct from the work's authors, so `judgeDistinct` is left as the rotation set it. A
/// verdict another seat rendered, or one a fallback already labels, passes through.
fn disclose_monitor_judge(
    mut av: crate::validator::AgentVerdict,
    monitor_fallback: Option<&str>,
    monitors: &[String],
    roster: &[crate::AgenticCli],
    emit_delta: &DeltaSink,
) -> crate::validator::AgentVerdict {
    let (Some(why), Some(seat), None) =
        (monitor_fallback, av.judge_cli.clone(), &av.judge_fallback)
    else {
        return av;
    };
    let cli = crate::team::runner::seat_key(&seat);
    // By key AND by the identity the seat runs, as the exclusion matched it (xreview on #1165): a
    // judge registered under another key that invokes a monitor's CLI is that monitor.
    let keys: Vec<&str> = monitors.iter().map(String::as_str).collect();
    let ids = author_identities(&keys, roster);
    if !monitors
        .iter()
        .any(|m| m == &seat || crate::team::runner::seat_key(m) == cli)
        && !ids.contains(&crate::validator::excluded_identity(&seat, roster))
    {
        return av;
    }
    let fb = crate::assurance::JudgeFallback {
        label: format!("judge: {seat} (team-monitor fallback; {why})"),
        seat,
        preferred: Vec::new(),
        reason: why.to_string(),
    };
    engine_note(emit_delta, &fb.label);
    eprintln!("wicked-core: {} (crew#972)", fb.label);
    av.judge_fallback = Some(fb);
    av
}

/// (core#954) Who the work's creators are, for [`disclose_creator_judge`]: their seat keys (instance
/// and cli key) and every identity they ran — resolved from the registry and recorded at dispatch.
struct CreatorIds<'a> {
    keys: &'a [String],
    ids: Vec<String>,
    roster: &'a [crate::AgenticCli],
}

impl<'a> CreatorIds<'a> {
    fn of(keys: &'a [String], binaries: &[String], roster: &'a [crate::AgenticCli]) -> Self {
        let k: Vec<&str> = keys.iter().map(String::as_str).collect();
        let mut ids = author_identities(&k, roster);
        ids.extend(binaries.iter().cloned());
        CreatorIds { keys, ids, roster }
    }

    fn names(&self, seat: &str) -> bool {
        let cli = wicked_apps_core::spawn::seat_cli_key(seat);
        self.keys.iter().any(|k| k == seat || k == cli)
            || self
                .ids
                .contains(&crate::validator::excluded_identity(seat, self.roster))
    }
}

/// (core#954) A verdict the rotation rendered after [`exclude_creators`] found no judge distinct
/// from the work's creators: labelled on the gate, its receipt and the delivery receipt as a
/// [`crate::assurance::JudgeFallback`] (no preferred seat — there was none), `judgeDistinct: false`,
/// and named in the run's live output. A verdict no seat rendered, or one a fallback seat already
/// labels, passes through.
/// Whether `seat` is the pinned validator's author seat (an instance of it included).
fn is_validator_author(seat: &str) -> bool {
    let v = crate::validator::DETERMINISTIC_VALIDATOR_SEAT;
    seat == v || crate::team::runner::seat_key(seat) == v
}

/// (crew#972 decision 2, core#1543) GAP B keeps the agent judge distinct from the pinned
/// validator's author "when the roster allows". With only Claude Code and Codex signed in it never
/// allowed for a unit codex ran (codex's own Test or Review step, or codex's build): no judge was
/// left, and every such gate held for the person. When no judge distinct from `excluded` remains
/// (creators of reviewed work counted as eligible — they are the core#954 fallback's to decide),
/// the validator author is dropped from `excluded` if that leaves one, and the reason returned.
/// Never when it is this unit's own author by key (its seat, a recorded author, a launch
/// exclusion) or launch identity, and never when this unit's own launch was not OBSERVED
/// (`work_observed`): the verdict is then verified against the provider each launch was observed calling
/// ([`crate::observed_provider`]), never against what a name predicts.
fn readmit_validator_author(
    excluded: &mut Vec<&str>,
    unit: &crate::domain::WorkUnit,
    work_author: &str,
    roster: &[crate::AgenticCli],
    work_observed: Option<&[crate::observed_provider::Provider]>,
    has_judge: &impl Fn(&[&str]) -> bool,
) -> Option<String> {
    let v = crate::validator::DETERMINISTIC_VALIDATOR_SEAT;
    work_observed?;
    // (codex review on the re-land) This unit's own history must be the current launch's alone:
    // an earlier attempt on another seat (or recorded running another binary) may have been the
    // validator author under another name, and only the CURRENT launch was observed.
    use crate::team::runner::seat_key;
    let own = |k: &str| k == work_author || seat_key(k) == seat_key(work_author);
    let own_binaries =
        crate::cli_runner::launched_identities(work_author, unit.assigned_invocation.clone());
    let mut validator_binaries = launched_identities(v, None);
    validator_binaries.push(crate::validator::excluded_identity(v, roster));
    let history_is_this_launch = !unit.providers_unobserved
        && unit.authored_by.iter().all(|k| own(k))
        && unit
            .authored_binaries
            .iter()
            .all(|b| own_binaries.contains(b));
    if !excluded.contains(&v)
        || !history_is_this_launch
        || is_validator_author(work_author)
        || own_binaries.iter().any(|b| validator_binaries.contains(b))
        || unit
            .authored_by
            .iter()
            .chain(&unit.exclude_seats)
            .any(|k| is_validator_author(k))
        || has_judge(excluded)
    {
        return None;
    }
    let without: Vec<&str> = excluded.iter().copied().filter(|k| *k != v).collect();
    if !has_judge(&without) {
        return None;
    }
    *excluded = without;
    Some(format!(
        "no eligible judge seat distinct from the work's author '{work_author}' and the pinned \
         validator's author '{v}'"
    ))
}

/// (crew#972 decision 2) A verdict rendered on a gate where the pinned validator's author was
/// re-admitted, labelled on the gate, its receipt and the delivery receipt — whichever seat judged.
/// A fallback label already there (the creator fallback) gains this reason too. `verified`: an
/// approval that passed the observed-provider check; a denial says it stands unverified.
fn disclose_validator_author_judge(
    mut av: crate::validator::AgentVerdict,
    validator_fallback: Option<&str>,
    verified: bool,
    emit_delta: &DeltaSink,
) -> crate::validator::AgentVerdict {
    let (Some(why), Some(seat)) = (validator_fallback, av.judge_cli.clone()) else {
        return av;
    };
    let role = if is_validator_author(&seat) {
        "also the pinned validator's author"
    } else {
        "the pinned validator's author was re-admitted"
    };
    let check = if verified {
        "verified by observation: it called another provider than the work"
    } else {
        "a denial, which stands without that check"
    };
    let note = format!("{role}; {why}; {check}");
    let fb = match av.judge_fallback.take() {
        Some(mut fb) => {
            fb.label = format!("{} ({note})", fb.label);
            fb
        }
        None => crate::assurance::JudgeFallback {
            label: format!("judge: {seat} ({note})"),
            seat,
            preferred: Vec::new(),
            reason: why.to_string(),
        },
    };
    engine_note(emit_delta, &fb.label);
    eprintln!("wicked-core: {} (crew#972)", fb.label);
    av.judge_fallback = Some(fb);
    av
}

fn disclose_creator_judge(
    mut av: crate::validator::AgentVerdict,
    seat: Option<String>,
    creator_fallback: Option<&str>,
    creators: &CreatorIds<'_>,
    emit_delta: &DeltaSink,
) -> crate::validator::AgentVerdict {
    let (Some(why), Some(seat), None) = (creator_fallback, seat, &av.judge_fallback) else {
        return av;
    };
    if !creators.names(&seat) {
        return av;
    }
    let fb = crate::assurance::JudgeFallback {
        label: format!("judge: {seat} (creator fallback; {why})"),
        seat,
        preferred: Vec::new(),
        reason: why.to_string(),
    };
    engine_note(emit_delta, &fb.label);
    eprintln!("wicked-core: {} (core#954)", fb.label);
    av.judge_distinct = Some(false);
    av.judge_fallback = Some(fb);
    av
}

/// The normalized identity of the binary a launch of `key` with `invocation` actually runs: the
/// launcher's own resolution ([`crate::execute_wrapped::launch_invocation`], then its quote-aware
/// [`crate::execute_wrapped::template_binary`]), basename + case-folded.
pub(crate) fn launched_identity(key: &str, invocation: Option<String>) -> String {
    invocation_identity(&crate::execute_wrapped::launch_invocation(key, invocation))
}

/// (codex r6) EVERY identity a launch of `key` with `invocation` may execute: the wrapped
/// invocation's binary ([`launched_identity`]) and its registry record's other carriers — the
/// `binary` field and the ACP adapter's CLI ([`record_identities`]) — so an author is excluded by
/// whichever carrier actually ran it.
pub(crate) fn launched_identities(key: &str, invocation: Option<String>) -> Vec<String> {
    let mut out = vec![launched_identity(key, invocation)];
    let registry = full_registry();
    let cli = wicked_apps_core::spawn::seat_cli_key(key);
    if let Some(rec) = registry
        .iter()
        .find(|c| c.key == key)
        .or_else(|| registry.iter().find(|c| c.key == cli))
    {
        for id in record_identities(rec) {
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out
}

/// Every identity a registry record may execute: its headless invocation's binary (quote-aware),
/// its `binary` field, and its ACP adapter's CLI (`claude-agent-acp` → `claude`, `codex-acp` →
/// `codex`, `agy-acp` → `agy`).
pub(crate) fn record_identities(c: &crate::AgenticCli) -> Vec<String> {
    let mut out = vec![invocation_identity(&c.headless_invocation)];
    let bin = crate::validator::normalize_identity(&c.binary);
    if !bin.is_empty() && !out.contains(&bin) {
        out.push(bin);
    }
    if let Some(a) = c.acp.as_ref() {
        let b = crate::validator::normalize_identity(&a.binary);
        let cli = b
            .strip_suffix("-agent-acp")
            .or_else(|| b.strip_suffix("-acp"))
            .unwrap_or(&b)
            .to_string();
        if !cli.is_empty() && !out.contains(&cli) {
            out.push(cli);
        }
    }
    out
}

/// The normalized identity of the binary an invocation template runs, read quote-aware as the
/// launcher reads it ([`crate::execute_wrapped::template_binary`]: `"/opt/Anti Gravity/agy" -p`
/// is `agy`), basename + case-folded.
pub(crate) fn invocation_identity(invocation: &str) -> String {
    crate::validator::normalize_identity(&crate::execute_wrapped::template_binary(invocation))
}

/// The fallback seat keys in force: [`JUDGE_FALLBACK_SEATS`], or `WICKED_JUDGE_FALLBACK`.
pub(crate) fn judge_fallback_keys() -> Vec<String> {
    available_fallback_keys(
        std::env::var("WICKED_JUDGE_FALLBACK").ok().as_deref(),
        std::env::var("WICKED_AGY_PAUSED").as_deref() == Ok("1"),
    )
}

// The fallback path reads the full registry, including providers hidden in
// Studio. Honor the same provider pause even for an explicit fallback list.
fn available_fallback_keys(env: Option<&str>, agy_paused: bool) -> Vec<String> {
    let mut keys = judge_fallback_keys_from(env);
    if agy_paused {
        keys.retain(|key| key != "agy");
    }
    keys
}

fn judge_fallback_keys_from(env: Option<&str>) -> Vec<String> {
    match env.map(str::trim) {
        None => JUDGE_FALLBACK_SEATS.iter().map(|k| k.to_string()).collect(),
        Some(v) if v.is_empty() || v.eq_ignore_ascii_case("off") => Vec::new(),
        // Only the ruling's seats, narrowed or reordered — never another key (codex r5).
        Some(v) => v
            .split(',')
            .map(str::trim)
            .filter(|k| JUDGE_FALLBACK_SEATS.contains(k))
            .map(str::to_string)
            .collect(),
    }
}

/// The FULL registry (built-ins merged with the user's `clis.toml`), unfiltered: what the
/// fallback seats and every party's identity are resolved against.
pub(crate) fn full_registry() -> Vec<crate::AgenticCli> {
    // The same user path the execution carriers resolve (HOME, then USERPROFILE), so the records
    // checked are the records run (codex r7).
    let user = wicked_council::registry::default_user_path();
    wicked_council::registry::load(user.as_deref()).unwrap_or_default()
}

/// The fallback seats' records from `registry` (the full one), in fallback order. Unfiltered on
/// purpose: Antigravity's built-in record is neither council- nor work-enabled, so
/// [`crate::registry_roster`] drops it, and the operator ruling seats it as a JUDGE only (a fenced
/// verdict prompt, not governed work on the tree).
pub(crate) fn judge_fallback_pool(registry: &[crate::AgenticCli]) -> Vec<crate::AgenticCli> {
    judge_fallback_keys()
        .iter()
        .filter_map(|k| registry.iter().find(|c| &c.key == k).cloned())
        .collect()
}

/// The recorded bench reason for `key` (its own key or its CLI's), if the run recorded one.
fn bench_reason<'a>(bench: &'a [crate::domain::BenchedSeat], key: &str) -> Option<&'a str> {
    bench
        .iter()
        .find(|b| b.cli == key)
        .or_else(|| {
            bench
                .iter()
                .find(|b| wicked_apps_core::spawn::seat_cli_key(&b.cli) == key)
        })
        .map(|b| b.reason.as_str())
}

/// A bench reason's headline for the disclosure line: the text before its first `: ` (the
/// worktree bench's "codex cannot work in this run's worktree on this host"), at most 160 chars.
/// The full reason stays on [`crate::assurance::JudgeFallback::reason`].
fn short_reason(why: &str) -> String {
    let head = why.split(": ").next().unwrap_or(why).trim();
    let mut out: String = head.chars().take(160).collect();
    if head.chars().count() > 160 {
        out.push('…');
    }
    out
}

/// The fallback seats that may judge THIS unit: in the pool, not ballot-only (core#572: judging
/// is work, and a seat recorded as ballot-only never does it), with an invocation, not declared
/// unusable by the launcher, not benched for the run (any instance), not already tried by the
/// rotation, and identity-distinct from every party — the creator, every author, the evaluator,
/// the validator author, the team and the launch exclusion (`excluded`), each resolved to the
/// binary it runs against the full `registry` (and the pool), plus `extra_ids` (the authors'
/// identities as the judge rotation resolved them, the unit's own dispatched invocation). Each is
/// marked work-eligible for the judge rotation only.
///
/// `None` — fail closed, no fallback — when a party's key resolves to NO registry record: its
/// binary is unknown (an ad-hoc launch seat, an alias outside the registry), so no seat can be
/// shown distinct from it.
fn fallback_candidates(
    pool: &[crate::AgenticCli],
    registry: &[crate::AgenticCli],
    excluded: &[&str],
    extra_ids: &[String],
    benched: &[String],
    tried: &[String],
) -> Option<Vec<crate::AgenticCli>> {
    let mut ids: Vec<String> = extra_ids.to_vec();
    for k in excluded {
        let cli = wicked_apps_core::spawn::seat_cli_key(k);
        let rec = registry
            .iter()
            .chain(pool)
            .find(|c| c.key == *k)
            .or_else(|| registry.iter().chain(pool).find(|c| c.key == cli));
        match rec {
            Some(c) => ids.extend(record_identities(c)),
            None => {
                eprintln!(
                    "wicked-core: no fallback judge — party `{k}` names no registry seat, so its \
                     binary is unknown and no seat can be shown distinct from it (operator ruling \
                     2026-10-14)"
                );
                return None;
            }
        }
    }
    Some(
        pool.iter()
            // (codex r5) The record must run the CLI its key names on EVERY carrier the runner may
            // pick — its headless invocation, its `binary`, and its ACP adapter (`claude-agent-acp`
            // runs claude, `agy-acp` runs agy) — so the identity checked is the identity executed.
            // An override record that names another binary is no fallback seat.
            .filter(|c| record_runs_its_key(c))
            .filter(|c| !c.enabled_for_council || c.seat_eligible_for_work)
            .filter(|c| !c.headless_invocation.trim().is_empty())
            .filter(|c| c.health.as_ref().is_none_or(|h| h.usable))
            .filter(|c| {
                // Any instance of a benched CLI is benched (codex r3).
                let cli = wicked_apps_core::spawn::seat_cli_key(&c.key);
                !benched
                    .iter()
                    .any(|b| wicked_apps_core::spawn::seat_cli_key(b) == cli)
            })
            .filter(|c| !tried.iter().any(|t| t == &c.key))
            .filter(|c| {
                // Never an instance of a party's CLI, whatever it invokes (codex r4).
                let cli = wicked_apps_core::spawn::seat_cli_key(&c.key);
                !excluded
                    .iter()
                    .any(|k| wicked_apps_core::spawn::seat_cli_key(k) == cli)
            })
            .filter(|c| {
                // Both spellings: the launcher's quote-aware read and the rotation's (codex r3).
                !ids.contains(&invocation_identity(&c.headless_invocation))
                    && !ids.contains(&crate::validator::seat_identity(c))
            })
            .map(|c| {
                let mut c = c.clone();
                c.seat_eligible_for_work = true;
                c
            })
            .collect(),
    )
}

/// (codex r5) Whether a fallback seat's registry record runs the CLI its key names on every
/// carrier: its headless invocation's binary, its `binary` field and (when set) its ACP adapter
/// binary all resolve to the key's CLI (`claude`, `agy`; an adapter is `<cli>-acp` or
/// `<cli>-agent-acp`).
fn record_runs_its_key(c: &crate::AgenticCli) -> bool {
    let cli = wicked_apps_core::spawn::seat_cli_key(&c.key).to_ascii_lowercase();
    let adapter_ok = c.acp.as_ref().is_none_or(|a| {
        let b = crate::validator::normalize_identity(&a.binary);
        b == format!("{cli}-acp")
            || b == format!("{cli}-agent-acp")
            // The current built-in record uses the CLI's own ACP subcommand.
            || (cli == "agy"
                && a.binary == "agy"
                && a.start_args == ["acp", "--sandbox"])
    });
    invocation_identity(&c.headless_invocation) == cli
        && crate::validator::normalize_identity(&c.binary) == cli
        && adapter_ok
}

/// (codex r1 on the fallback) Whether a rotation's `JudgeUnavailable` was made ONLY of genuine
/// seat refusals: every failure reported with its output (`refused` covers `refusals`), and no
/// output names a verdict. A seat that exited non-zero AFTER writing `REJECT …` answered: asking
/// another judge then would be verdict shopping, so no fallback is seated.
fn only_seat_refusals(refusals: &[String], refused: &[(String, String)]) -> bool {
    refused.len() >= refusals.len()
        && refused
            .iter()
            .all(|(_, out)| !crate::validator::names_a_verdict(out))
}

/// Why the preferred judges are out, for the disclosure: `"<seat> benched: <reason>"` per seat
/// (the run's recorded bench reason, else "a seat failure earlier in the run").
fn benched_preferred_reason(lost: &[String], bench: &[crate::domain::BenchedSeat]) -> String {
    lost.iter()
        .map(|k| match bench_reason(bench, k) {
            Some(why) => format!("{k} benched: {}", short_reason(why)),
            None => format!("{k} benched: a seat failure earlier in the run"),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// `JudgeUnavailable` refusal lines (`"<seat> (<cause>)"`) as the preferred keys and the
/// disclosure reason (`"<seat> unavailable: <cause>"`).
fn unavailable_preferred(refusals: &[String]) -> (Vec<String>, String) {
    let mut keys = Vec::new();
    let mut parts = Vec::new();
    for r in refusals {
        let (k, cause) = match r.split_once(" (") {
            Some((k, rest)) => (k.to_string(), rest.trim_end_matches(')').to_string()),
            None => (r.clone(), "failed as a seat".to_string()),
        };
        parts.push(format!("{k} unavailable: {cause}"));
        keys.push(k);
    }
    (keys, parts.join("; "))
}

/// Where a judge rotation's `(seat, output)` refusals are reported for the run's bench.
type RefusalSink<'a> = dyn Fn(&[(String, String)]) + 'a;

/// What a fallback judge attempt came to.
enum FallbackJudge {
    /// No fallback seat may judge this unit: the caller keeps the pre-ruling verdict (the hold).
    NoCandidate,
    /// A fallback seat answered: its verdict (labelled), or its verdict-less answer (escalates).
    Answered(SelectedJudge),
    /// Every fallback seat failed as a seat (or errored): the hold stands, naming them too.
    Failed(Vec<String>),
}

/// (operator ruling 2026-10-14) Seat a FALLBACK judge for a unit whose preferred judge seats
/// (`preferred`, why: `reason`) are all benched or failed as seats. Only a seat
/// [`fallback_candidates`] admits is asked; the rotation over them is the ordinary judge
/// rotation (seat refusals reported for the bench, no verdict shopping). A fallback that cannot
/// produce an answer — every candidate refused, timed out or errored — never REJECTs: the
/// caller's hold stands. The answer carries the [`crate::assurance::JudgeFallback`] disclosure,
/// and the run's live output says which seat judged in whose place.
#[allow(clippy::too_many_arguments)]
fn fallback_judge(
    who: &str,
    criterion: &str,
    work: &str,
    excluded: &[&str],
    candidates: &[crate::AgenticCli],
    preferred: Vec<String>,
    reason: String,
    runner: &dyn StepRunner,
    note_refusals: &RefusalSink<'_>,
    emit_delta: &DeltaSink,
    asking: Option<&crate::validator::Asking>,
) -> FallbackJudge {
    if candidates.is_empty() {
        return FallbackJudge::NoCandidate;
    }
    let names = crate::validator::distinct_judge_keys(excluded, candidates);
    if names.is_empty() {
        return FallbackJudge::NoCandidate;
    }
    engine_note(
        emit_delta,
        &format!(
            "{who}: the run's judge is out ({reason}) — asking a fallback judge seat ({})",
            names.join(", ")
        ),
    );
    let label = |seat: &str| {
        format!(
            "judge: {seat} (fallback; {})",
            if reason.is_empty() {
                format!("{} unavailable", preferred.join(", "))
            } else {
                reason.clone()
            }
        )
    };
    let disclosure = |seat: &str| crate::assurance::JudgeFallback {
        seat: seat.to_string(),
        preferred: preferred.clone(),
        reason: reason.clone(),
        label: label(seat),
    };
    // One seat at a time: the next is asked only after a GENUINE seat refusal
    // ([`only_seat_refusals`]); a seat that wrote a verdict and exited non-zero ends the fallback
    // with the hold (no verdict shopping).
    let mut failures: Vec<String> = Vec::new();
    for key in &names {
        let Some(seat) = candidates.iter().find(|c| &c.key == key) else {
            continue;
        };
        let (verdict, refused) = crate::validator::agent_validate_with_decision(
            criterion,
            work,
            excluded,
            std::slice::from_ref(seat),
            runner,
            asking,
        );
        note_refusals(&refused);
        match verdict {
            Ok((mut av, decision)) => {
                let fb = disclosure(av.judge_cli.as_deref().unwrap_or(key));
                engine_note(emit_delta, &fb.label);
                eprintln!("wicked-core: {} (operator ruling 2026-10-14)", fb.label);
                av.judge_fallback = Some(fb);
                return FallbackJudge::Answered((av, Some(decision)));
            }
            Err(e) => {
                // (core#1543, coord codex-check 2 on #1547) The same search as the rotation's: a
                // seat that approved while calling the work's provider is not independent, and the
                // ladder moves on to its next seat — never ends on it.
                if let Some(ni) = e.downcast_ref::<crate::validator::NoIndependentJudge>() {
                    failures.push(format!("{ni} — fallback judge"));
                    continue;
                }
                if let Some(nv) = e.downcast_ref::<crate::validator::JudgeNoVerdict>() {
                    // An answer without a verdict escalates, labelled — never a re-ask.
                    let fb = disclosure(&nv.seat);
                    engine_note(emit_delta, &fb.label);
                    let mut av = crate::validator::AgentVerdict::from_judge_error(who, e);
                    av.reasoning = format!("{} — {}", fb.label, av.reasoning);
                    av.judge_fallback = Some(fb);
                    return FallbackJudge::Answered((av, None));
                }
                match e.downcast_ref::<crate::validator::JudgeUnavailable>() {
                    Some(u) => {
                        failures.extend(u.refusals.iter().map(|r| format!("{r} — fallback judge")));
                        if !only_seat_refusals(&u.refusals, &refused) {
                            // It answered something and exited non-zero: stop, hold.
                            return FallbackJudge::Failed(failures);
                        }
                    }
                    None => {
                        failures.push(format!("fallback judge {key} could not judge ({e})"));
                        return FallbackJudge::Failed(failures);
                    }
                }
            }
        }
    }
    FallbackJudge::Failed(failures)
}

/// The hold a fallback could not lift: `held` (the pre-ruling seat-failure verdict) with the
/// fallback seats' own failures appended to what it names.
fn held_with_fallback_failures(
    who: &str,
    held: crate::validator::AgentVerdict,
    preferred_refusals: Vec<String>,
    fallback: FallbackJudge,
) -> SelectedJudge {
    match fallback {
        FallbackJudge::NoCandidate => (held, None),
        FallbackJudge::Answered(av) => av,
        FallbackJudge::Failed(more) => {
            let mut refusals = preferred_refusals;
            refusals.extend(more);
            let error = crate::validator::JudgeUnavailable { refusals };
            (
                crate::validator::AgentVerdict::from_judge_error(who, error.into()),
                None,
            )
        }
    }
}

/// (operator ruling 2026-10-14) A judge rotation's error: when every seat it walked failed AS A
/// SEAT ([`crate::validator::JudgeUnavailable`]), a fallback seat the rotation did not walk
/// judges in their place; any other error keeps its pre-ruling shape.
#[allow(clippy::too_many_arguments)]
fn judge_error_or_fallback(
    who: &str,
    e: anyhow::Error,
    refused: &[(String, String)],
    criterion: &str,
    work: &str,
    excluded: &[&str],
    extra_ids: Option<Vec<String>>,
    walked: &[crate::AgenticCli],
    benched: &[String],
    fallback: JudgeFallbackCtx<'_>,
    runner: &dyn StepRunner,
    note_refusals: &RefusalSink<'_>,
    emit_delta: &DeltaSink,
    asking: Option<&crate::validator::Asking>,
) -> SelectedJudge {
    // (core#1543) The rotation ran out of INDEPENDENT judges: the ladder continues the same search
    // over the fallback seats; only when it runs out too does the gate hold.
    let independent = e
        .downcast_ref::<crate::validator::NoIndependentJudge>()
        .cloned();
    let Some(refusals) = e
        .downcast_ref::<crate::validator::JudgeUnavailable>()
        .map(|u| u.refusals.clone())
        .or_else(|| independent.as_ref().map(|ni| ni.refusals.clone()))
    else {
        return (
            crate::validator::AgentVerdict::from_judge_error(who, e),
            None,
        );
    };
    let held = crate::validator::AgentVerdict::from_judge_error(who, e);
    // A seat that wrote a verdict and exited non-zero ends the search with the hold, as before —
    // also beside same-provider approvals (codex confirmation on #1547).
    if !only_seat_refusals(&refusals, refused) {
        return (held, None);
    }
    let (preferred, reason) = match &independent {
        Some(ni) => (
            ni.seats.clone(),
            "no judge independent of the work's provider".to_string(),
        ),
        None => unavailable_preferred(&refusals),
    };
    let tried = crate::validator::distinct_judge_keys(excluded, walked);
    let Some(candidates) = extra_ids.and_then(|ids| {
        fallback_candidates(
            fallback.pool,
            fallback.registry,
            excluded,
            &ids,
            benched,
            &tried,
        )
    }) else {
        return (held, None);
    };
    let fb = fallback_judge(
        who,
        criterion,
        work,
        excluded,
        &candidates,
        preferred,
        reason,
        runner,
        note_refusals,
        emit_delta,
        asking,
    );
    // The hold names the rotation's own same-provider approvals too, not only the ladder's.
    let preferred_refusals = match &independent {
        Some(ni) => vec![ni.summary()],
        None => refusals,
    };
    held_with_fallback_failures(who, held, preferred_refusals, fb)
}

/// F-039 REPO CHECKS FLOOR — what a unit's floor runs on, owned, so it can run on its own thread
/// ([`run_floor_plan`]). The floor runs only for the def's code-verifying unit (or a bound agent
/// unit that changed its tree, or an operator's re-check), only when the unit folded Ok, and not
/// when the guard already caught the seat rewriting the tree (checks over a rewritten tree would
/// certify the wrong code, and the gate denies on the mutation regardless).
#[derive(Debug, Clone)]
struct FloorPlan {
    wd: std::path::PathBuf,
    ord: u32,
    attempt: u32,
    run_id: String,
    phase: Option<String>,
    stage: crate::repo_checks::FloorStage,
    ctx: crate::repo_checks::FloorContext,
    rerun: Option<crate::repo_checks::FloorRerun>,
    /// (core#417, operator ruling (a)) A GUARDED verify floor runs on a clean checkout of exactly
    /// the tree the guard checked, never the live worktree — an untracked or ignored file there
    /// cannot steer the checks.
    guarded: bool,
    /// The tree the GUARD checked: its first look, which judged the tree clean.
    guard_tree: Option<String>,
    /// (core#1144) The CREATOR floor runs on a clean checkout of the tree the seat left too,
    /// whenever that tree and the pinned git dir are known — so its results are as trustworthy as
    /// the verify floor's, and the verify floor of the same tree and base reuses them instead of
    /// running the same checks again.
    creator_tree: Option<String>,
    git_dir: Option<String>,
    /// (DES-APPS-001 K0) The unit belongs to an Apps run: an app repository is data, checked by
    /// crew's fixed `apps-check`; nothing in it runs, so the floor runs no repository-authored check.
    apps: bool,
    /// (core#544) The tree id as it stood after the seat's turn.
    current_tree: Option<String>,
}

impl FloorPlan {
    /// The clean checkout this floor runs on — `(tree, pinned git dir)` — or `None` when it runs in
    /// the live worktree (a repo-less run: no git, no snapshot).
    fn clean_target(&self) -> Option<(&str, &str)> {
        let tree = if self.guarded {
            self.guard_tree.as_deref()
        } else {
            self.creator_tree.as_deref()
        };
        tree.zip(self.git_dir.as_deref())
    }

    fn journal_for(&self, tree: &str) -> crate::repo_checks::FloorJournal {
        crate::repo_checks::FloorJournal {
            ord: self.ord,
            attempt: self.attempt,
            tree: tree.to_string(),
            phase: self.phase.clone(),
        }
    }

    fn label(&self) -> String {
        format!(
            "repo checks floor ({}): running the repository's own checks",
            self.stage.as_wire()
        )
    }

    /// The report's identity and the log line, on every floor the plan ran.
    fn finish(
        &self,
        mut report: crate::repo_checks::RepoChecksReport,
        ran_on: Option<&str>,
    ) -> crate::repo_checks::RepoChecksReport {
        // (core#544) The tree these checks judged — the one this unit's next attempt compares
        // against before it re-runs or carries this verdict.
        report.tree = self.current_tree.clone();
        // (deliver honors an override) The result's exact identity — the tree the checks RAN
        // on, the base and the check set — so an operator's override of it can be stood on at
        // deliver, and only there, when all three are unchanged. Only a GUARDED floor is
        // keyed: it ran on a clean checkout of exactly that tree, as deliver's own floor does;
        // a floor on the live worktree (an untracked or ignored file could have steered it)
        // is never stood on in place of a clean one (xreview r1). The creator floor's key
        // carries the creator stage in its check-set digest, so deliver never stands on it.
        report.key = report.key_for(ran_on, &self.ctx);
        eprintln!(
            "wicked-core: repo checks floor ({}) for unit {}: {} — {}",
            self.stage.as_wire(),
            self.ord,
            report.outcome().to_ascii_uppercase(),
            report.summary()
        );
        report
    }
}

/// What [`run_floor_plan`] did.
enum FloorRun {
    /// The floor ran (or was refused); its report.
    Done(Box<crate::repo_checks::RepoChecksReport>),
    /// Not run: it would have run in the live worktree, which only [`floor_live`] does, after the
    /// judge.
    LiveWorktree,
}

/// The unit's floor plan ([`FloorPlan`]), or `None` when no floor runs for it.
#[allow(clippy::too_many_arguments)]
/// (core#1155) Whether this unit's attempt installs the worktree's dependencies for its seats:
/// an agent unit of a bound run, not the pre-build scope unit — and (DES-APPS-001 K0) never a unit
/// of an Apps run, whose repository is data: a manifest a builder planted there is never resolved
/// or installed before crew's `apps-check` refuses it.
fn provisions_seat_deps(input: &StepInput) -> bool {
    !input.unit.pre_build_scope
        && input.unit.tool_cmd.is_none()
        && !input.governance.as_ref().is_some_and(|g| g.apps.is_some())
}

#[allow(clippy::too_many_arguments)]
fn floor_plan(
    input: &StepInput,
    output: &StepOutput,
    floor_rerun: Option<&crate::repo_checks::FloorRerun>,
    guard_first_look: Option<&crate::worktree_guard::WorktreeGuardOutcome>,
    current_tree: Option<&str>,
    default_floor_applies: bool,
    recheck_armed: bool,
    stop: Option<crate::repo_checks::FloorStop>,
) -> Option<FloorPlan> {
    let guard_denies = matches!(
        guard_first_look,
        Some(crate::worktree_guard::WorktreeGuardOutcome::Mutated(m)) if m.denies()
    ) || matches!(
        guard_first_look,
        Some(crate::worktree_guard::WorktreeGuardOutcome::Unverifiable(_))
    );
    let wd = input.workdir.as_deref()?;
    if !((input.unit.repo_checks_floor || default_floor_applies || recheck_armed)
        && input.unit.tool_cmd.is_none()
        && output.status == StepStatus::Ok
        && !guard_denies)
    {
        return None;
    }
    eprintln!(
        "wicked-core: repo checks floor — running the repository's own checks in {} for unit {} \
         ({})",
        wd.display(),
        input.unit.ord,
        if input.unit.repo_checks_floor {
            "F-039: the def's verified_evidence phase"
        } else if default_floor_applies {
            "F-7R2-005: the unit changed the worktree tree — default floor"
        } else {
            "an operator retry re-runs the floor on the unchanged tree — once"
        }
    );
    // core#467 / core#469: WHOSE floor this is decides the test set (targeted first at the
    // creator) and whether the transcript's "pre-existing" claim is judged; the RUN base (recorded
    // on the unit at dispatch — or, unrecorded, the dispatch baseline's HEAD) is the base the
    // baseline diff compares against, through the PINNED git dir the baseline was taken through.
    let stage = if input.unit.repo_checks_floor {
        crate::repo_checks::FloorStage::Verify
    } else {
        crate::repo_checks::FloorStage::Creator
    };
    let baseline = input.unit.worktree_baseline.as_ref();
    let ctx = crate::repo_checks::FloorContext {
        stage,
        stop,
        force_install: false,
        // The run base first (F-RC2-009): a creator that committed its work has moved the
        // baseline's HEAD onto the head itself, and base == head compares nothing.
        base_head: input
            .unit
            .run_base_commit
            .clone()
            .filter(|h| !h.is_empty())
            .or_else(|| baseline.map(|b| b.head.clone()).filter(|h| !h.is_empty())),
        git_dir: baseline
            .and_then(|b| b.git_dir.clone())
            .map(std::path::PathBuf::from),
        claim_text: (stage == crate::repo_checks::FloorStage::Creator)
            .then(|| output.output.clone()),
        package_dir: None,
        run_id: Some(input.run_id.clone()),
        // (core#1187) The creator floor's affected set reads the repo's code graph.
        code_graph: input
            .governance
            .as_ref()
            .and_then(|g| g.code_graph_db.as_deref())
            .filter(|p| !p.is_empty())
            .map(std::path::PathBuf::from),
        files: None,
    };
    let guard_tree = match guard_first_look {
        Some(crate::worktree_guard::WorktreeGuardOutcome::Clean { after, .. }) => {
            Some(after.tree.clone())
        }
        _ => None,
    };
    Some(FloorPlan {
        wd: wd.to_path_buf(),
        ord: input.unit.ord,
        attempt: input.attempt,
        run_id: input.run_id.clone(),
        phase: input.unit.phase_id().map(str::to_string),
        stage,
        ctx,
        rerun: floor_rerun.cloned(),
        guarded: stage == crate::repo_checks::FloorStage::Verify && input.unit.worktree_guarded,
        guard_tree,
        creator_tree: (stage == crate::repo_checks::FloorStage::Creator)
            .then(|| current_tree.map(str::to_string))
            .flatten(),
        git_dir: baseline.and_then(|b| b.git_dir.clone()),
        current_tree: current_tree.map(str::to_string),
        apps: input.governance.as_ref().is_some_and(|g| g.apps.is_some()),
    })
}

/// Run the plan's floor on its clean checkout. A guarded verify floor whose checkout cannot be
/// made is refused (fail-closed). A creator floor whose checkout cannot be made — or a floor with
/// no clean target at all — runs in the live worktree ([`floor_live`]) only when `live_ok`;
/// otherwise it is handed back ([`FloorRun::LiveWorktree`]) to run after the judge.
///
/// crew #581 (F-BM-010): the floor heartbeats through the unit's sink — an ordinary
/// `unitOutputDelta` at the start and every 5 min until it returns — so the stall watchdog never
/// reads a long floor as a wedged worker; the per-check durations stay on
/// `repoChecksEvaluated.checks[].durationMs`.
fn run_floor_plan(plan: &FloorPlan, emit_delta: &DeltaSink, live_ok: bool) -> FloorRun {
    if plan.apps {
        return FloorRun::Done(Box::new(
            plan.finish(crate::repo_checks::apps_repository_report(&plan.wd), None),
        ));
    }
    let Some((tree, git_dir)) = plan.clean_target() else {
        return if live_ok {
            FloorRun::Done(Box::new(floor_live(plan, emit_delta)))
        } else {
            FloorRun::LiveWorktree
        };
    };
    // The heartbeat covers the checkout's export and its removal too, not only the checks: a
    // slow export or cleanup must never read as a wedged worker (xreview on #1224).
    let ran = with_floor_heartbeat(emit_delta, &plan.label(), FLOOR_HEARTBEAT_EVERY, || {
        let checkout = crate::repo_checks::checkout_guarded_tree(
            &plan.wd,
            std::path::Path::new(git_dir),
            tree,
            &format!("{}-{}-a{}", plan.run_id, plan.ord, plan.attempt),
        )?;
        let report =
            checkout.run_floor_journaled(&plan.ctx, plan.rerun.as_ref(), &plan.journal_for(tree));
        drop(checkout);
        Ok::<_, String>(report)
    });
    match ran {
        Ok(report) => FloorRun::Done(Box::new(plan.finish(report, Some(tree)))),
        Err(why) if plan.guarded => FloorRun::Done(Box::new(plan.finish(
            crate::repo_checks::guarded_checkout_refused(&plan.wd, &plan.ctx, &why),
            None,
        ))),
        Err(why) => {
            eprintln!(
                "wicked-core: repo checks floor (creator) for unit {}: the tree could not be \
                 checked out clean ({why}); the checks run in the live worktree, and the verify \
                 floor will not reuse them",
                plan.ord
            );
            if live_ok {
                FloorRun::Done(Box::new(floor_live(plan, emit_delta)))
            } else {
                FloorRun::LiveWorktree
            }
        }
    }
}

/// The plan's floor in the LIVE worktree: a creator floor whose clean checkout could not be made
/// (unkeyed, never reused), or a repo-less run's. (J4) Journaled on the tree the worktree holds
/// now, so a floor a daemon restart interrupts resumes on the same tree.
fn floor_live(plan: &FloorPlan, emit_delta: &DeltaSink) -> crate::repo_checks::RepoChecksReport {
    let report = with_floor_heartbeat(emit_delta, &plan.label(), FLOOR_HEARTBEAT_EVERY, || {
        crate::repo_checks::run_floor_journaled(
            &plan.wd,
            &plan.ctx,
            plan.rerun.as_ref(),
            plan.current_tree
                .as_deref()
                .map(|t| plan.journal_for(t))
                .as_ref(),
        )
    });
    plan.finish(report, None)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn run_unit_and_judge_on(
    runner: &Arc<dyn StepRunner>,
    input: &StepInput,
    agent_review_target: Option<&str>,
    emit_delta: &DeltaSink,
    roster: &[crate::AgenticCli],
    run_roster: &[String],
    benched: &[String],
    fallback: JudgeFallbackCtx<'_>,
    exec_bus: Option<&str>,
    team: Option<&crate::team::runner::TeamRunner>,
    stop: Option<crate::repo_checks::FloorStop>,
) -> (
    StepOutput,
    Option<crate::validator::AgentVerdict>,
    crate::workflow::UnitEvidence,
) {
    let (output, verdict, evidence, _) = run_unit_and_judge_on_with_decision(
        runner,
        input,
        agent_review_target,
        emit_delta,
        roster,
        run_roster,
        benched,
        fallback,
        exec_bus,
        team,
        stop,
    );
    (output, verdict, evidence)
}

#[allow(clippy::too_many_arguments)]
fn run_unit_and_judge_on_with_decision(
    runner: &Arc<dyn StepRunner>,
    input: &StepInput,
    agent_review_target: Option<&str>,
    emit_delta: &DeltaSink,
    roster: &[crate::AgenticCli],
    run_roster: &[String],
    benched: &[String],
    fallback: JudgeFallbackCtx<'_>,
    exec_bus: Option<&str>,
    team: Option<&crate::team::runner::TeamRunner>,
    stop: Option<crate::repo_checks::FloorStop>,
) -> JudgedStep {
    // (program context-block-core) THE choke point: every seat this unit launches — the unit, its
    // power turns, its judges, its rule judge, its QE reviewer, its floor fix — carries the run's
    // context block in force at its launch (`run_context::Stamping`).
    let runner = &crate::run_context::Stamping::wrap(runner.clone(), &input.run_id, input.unit.ord);
    // (power-speed-2) The scope the unit's early floor runs in: it is joined where the floor's
    // result is read, and in any case before this returns.
    let (output, verdict, mut evidence, decision) = std::thread::scope(|scope| {
        run_unit_and_judge_in(
            scope,
            runner,
            input,
            agent_review_target,
            emit_delta,
            roster,
            run_roster,
            benched,
            fallback,
            exec_bus,
            team,
            stop,
        )
    });
    // (core#1390) The fold's tree reads, here on the worker thread for every worker path (in-process
    // and bus-mediated) and every way the unit ended — an early return included — so the fold runs
    // no git on the actor.
    evidence.write_set = crate::worktree_guard::write_set_for_unit(input);
    let (worktree_clean, tree_after_failure) = crate::actor::post_step_reads(input, &output);
    evidence.worktree_clean = worktree_clean;
    evidence.tree_after_failure = tree_after_failure;
    if input.unit.pre_build_scope {
        if let Some(wd) = input.workdir.as_deref() {
            evidence.phase_scope = Some(crate::workflow::PhaseScopeRead {
                warning: crate::actor::phase_scope_warning(
                    &input.unit,
                    Some(&wd.to_string_lossy()),
                ),
            });
        }
    }
    let current = output.status == StepStatus::Ok
        && output.run_id == input.run_id
        && output.unit_ix == input.unit_ix
        && output.attempt == input.attempt;
    if !current {
        evidence.observed_model = None;
    }
    let decision = decision.filter(|_| current);
    let decision = verdict.as_ref().and_then(|v| {
        matching_decision(
            v.pass,
            v.judge_cli.as_deref(),
            v.seat_failure.is_some(),
            decision,
        )
    });
    (output, verdict, evidence, decision)
}

/// (core#1396) A known tree, including the no-workdir case. An unreadable tree has no identity.
fn team_tree(input: &StepInput, known: Option<&str>) -> Option<Option<String>> {
    let Some(wd) = input.workdir.as_deref() else {
        return Some(None);
    };
    if let Some(tree) = known {
        return Some(Some(tree.to_string()));
    }
    let git_dir = input.unit.worktree_baseline.as_ref()?.git_dir.as_deref()?;
    crate::worktree_guard::snapshot_through(wd, std::path::Path::new(git_dir))
        .ok()
        .map(|s| Some(s.tree))
}

/// (core#1396) Carry exactly what the reviewed gate read, only with a complete content identity.
fn carried_team(
    input: &StepInput,
    tree: impl FnOnce() -> Option<Option<String>>,
) -> Option<crate::domain::UnitTeamSnapshot> {
    use crate::team::events::{LedgerSource, Transport};
    if input.unit.team.as_ref()?.transport != Transport::Bus
        || input
            .unit
            .repo_checks
            .as_ref()
            .is_some_and(|r| r.requested_rerun.is_some())
    {
        return None;
    }
    let request = input
        .unit
        .requested_rejudge
        .as_ref()
        .filter(|j| !j.consumed)?;
    let reviewed = request.team.as_ref()?;
    if reviewed.transport != Transport::Bus
        || reviewed.ledger_source != Some(LedgerSource::Folded)
        || reviewed.ledger.as_ref()?.final_pass != crate::team::FinalPass::Completed
    {
        return None;
    }
    let (ord, attempt) = reviewed
        .ledger_ref
        .as_deref()?
        .strip_prefix("ledger.folded#")?
        .split_once(':')?;
    if ord.parse::<u32>().ok()? != input.unit.ord {
        return None;
    }
    let attempt = attempt.parse::<u32>().ok()?;
    // Read last: the tree read re-hashes the worktree, paid only for a carry candidate.
    let tree = tree()?;
    let key = crate::team::runner::team_inputs_key(&input.unit, &request.output, tree.as_deref());
    if reviewed.inputs_key.as_deref()? != key {
        return None;
    }
    let mut snapshot = (**reviewed).clone();
    let producing_attempt = snapshot.carried_from.unwrap_or(attempt);
    snapshot.carried_from = Some(producing_attempt);
    snapshot.reason = Some(format!(
        "team record carried from attempt {producing_attempt}: the reviewed output and the \
         team's inputs are unchanged, so the team final pass did not re-run"
    ));
    Some(snapshot)
}

/// Classify one failed judge transcript exactly as the rotation does, without recording a bench.
/// The fold owns bench policy; a quota refusal carries the provider's reset time when present.
pub(crate) fn judge_refusal(
    seat: &str,
    out: &str,
) -> Option<(&'static str, crate::workflow::JudgeRefusal)> {
    use wicked_council::types::SeatFailureReason;

    // (r2-N2) Exit evidence for the generic quota rule: the runner's own marker.
    let exited_nonzero = crate::execute_wrapped::wrapped_exit_code(out).is_some_and(|c| c != 0);
    let (verb, token) = SeatFailureReason::classify_refusal(out, exited_nonzero)
        .or_else(|| {
            crate::execute_wrapped::spawn_failure_detail(out)
                .and_then(SeatFailureReason::classify_spawn_detail)
        })
        .map(|r| (r.verb(), r.as_str()))
        // (core#772) A judge that exited clean and printed nothing has its own bench token.
        .or_else(|| {
            (out == crate::validator::JUDGE_EMPTY_ANSWER).then_some((
                "answered nothing",
                crate::validator::JUDGE_EMPTY_ANSWER_REASON,
            ))
        })?;
    // (PRODUCT-WORKS J4) Lift a quota bench at the provider's reset instead of the backoff.
    let reset_at = (token == SeatFailureReason::QuotaExhausted.as_str())
        .then(|| crate::seat_bench::provider_reset_at(out, crate::seat_bench::now_ms()))
        .flatten();
    Some((
        verb,
        crate::workflow::JudgeRefusal {
            seat: seat.to_string(),
            reason: token.to_string(),
            reset_at,
        },
    ))
}

/// Whether the governed one-seat Apps turn drops the AGENT half of the unit's pinned validator: only for the exact built-in
/// default evidence-floor pin (`builtin_floors::EVIDENCE_FLOOR_PIN`, criterion "the run left a worktree change") on the admitted
/// solo turn, and never while the operator has asked for a re-judge. A custom pinned reviewer keeps its judge; the deterministic
/// half of every pin, the rules and their evidence, and every other run are not decided here.
pub(crate) fn solo_skips_agent_judge(
    solo_apps_turn: bool,
    rejudge_requested: bool,
    validator: Option<&crate::validator::DeterministicValidator>,
) -> bool {
    solo_apps_turn
        && !rejudge_requested
        && validator.is_some_and(|v| {
            v.approved
                && crate::validator_vault::pin(v) == crate::builtin_floors::EVIDENCE_FLOOR_PIN
        })
}

#[allow(clippy::too_many_arguments)]
fn run_unit_and_judge_in<'scope, 'env>(
    scope: &'scope std::thread::Scope<'scope, 'env>,
    runner: &Arc<dyn StepRunner>,
    input: &StepInput,
    agent_review_target: Option<&str>,
    emit_delta: &'env DeltaSink,
    roster: &[crate::AgenticCli],
    run_roster: &[String],
    benched: &[String],
    fallback: JudgeFallbackCtx<'_>,
    exec_bus: Option<&str>,
    team: Option<&crate::team::runner::TeamRunner>,
    stop: Option<crate::repo_checks::FloorStop>,
) -> JudgedStep {
    // (DES-QE-EVERY-SEAT) This attempt's start, before its executor turn: a QE run that turn names
    // must have been created at or after it (no grace; a resumed run is bound by its id instead).
    // Never the worktree baseline, which a resume or redrive keeps from an earlier attempt.
    let qe_not_before = crate::interaction::now_millis();
    // DES-TEAMING-002 T5 — the worker-thread seam, shared by the in-process worker and the bus
    // worker. `step.claimed` goes out BEFORE the turn starts (so it precedes every row of the
    // turn, §4.3); a claim that failed AND could not be tombstoned fails the step here, before
    // any work (fail closed, §4.8 row 5).
    // (core#1396) Decide before claiming: a carry publishes no new turn or final pass.
    let claim = match carried_team(input, || team_tree(input, None)) {
        Some(snapshot) => {
            if let Some(reason) = snapshot.reason.as_deref() {
                engine_note(emit_delta, reason);
            }
            Ok(crate::team::runner::Attempt::Carried(Box::new(snapshot)))
        }
        None => crate::team::runner::claim(team, input),
    };
    let attempt_team = match claim {
        Ok(a) => a,
        Err(why) => {
            eprintln!("wicked-core: unit {}: {why}", input.unit.ord);
            let snap = input
                .unit
                .team
                .as_ref()
                .map(|s| crate::team::runner::local_snapshot(s, Some(why.clone())));
            return (
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: why,
                    status: StepStatus::Failed,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                },
                None,
                crate::workflow::UnitEvidence {
                    team: snap,
                    ..Default::default()
                },
                None,
            );
        }
    };
    // (core#1155) SEAT DEPENDENCIES: before any seat of this attempt works in a JS worktree (the
    // phase's seat, a floor fix's, the QE reviewer, a judge), the engine installs its dependencies
    // there for the platform the seats run on (`crate::seat_deps`): the floor's own install lands
    // in its clean checkout, and a seat cannot install (no registry egress in a container, no
    // install at all on a read-only seat). Cheap once in place (a marker). Not for the pre-build
    // scope unit, which runs no code. The install heartbeats like the floor, so the stall watchdog
    // never reads a slow install as a wedged seat. The seats are told (one context block, on the
    // input every seat below is built from).
    let with_deps: Option<StepInput> = match input.workdir.as_deref() {
        Some(wd) if provisions_seat_deps(input) => {
            let git_dir = input
                .unit
                .worktree_baseline
                .as_ref()
                .and_then(|b| b.git_dir.as_deref())
                .map(std::path::Path::new);
            let provisioned = with_floor_heartbeat(
                emit_delta,
                "dependencies: checking the worktree's node_modules for the seats",
                FLOOR_HEARTBEAT_EVERY,
                || {
                    // Pod seats (k8s-swap B-3): the run's read-only cache claim, filled in a
                    // fill pod and mounted at the tree's node_modules; never an install into
                    // the host worktree, which the pod's copy of the tree leaves out.
                    if crate::container_floor::container_mode() {
                        crate::checks_container::provision_seat_node_modules(
                            &input.run_id,
                            wd,
                            git_dir,
                        )
                    } else {
                        crate::seat_deps::provision(
                            wd,
                            git_dir,
                            &input.run_id,
                            &crate::seat_deps::SeatPlatform::for_seats(),
                        )
                    }
                },
            );
            if let Some(note) = provisioned.note() {
                eprintln!("wicked-core: unit {}: {note}", input.unit.ord);
                engine_note(emit_delta, &note);
            }
            provisioned.seat_context().map(|context| {
                let mut i = input.clone();
                i.prior_outputs.push(crate::workflow::PriorUnitOutput {
                    label: crate::seat_deps::CONTEXT_LABEL.into(),
                    output: context,
                });
                i
            })
        }
        _ => None,
    };
    let input = with_deps.as_ref().unwrap_or(input);
    // (core#1484, crew#1554) THE QE EVIDENCE DIR: when this attempt's seat runs as the QE executor
    // (not a floor re-run or a judge re-run, where it does not run again), the engine creates the
    // attempt's QE run and its evidence dir now, after `qe_not_before`, or picks the run a
    // same-tree retry resumes. The directive names it and the bind reads it: no seat chooses it.
    let executor_turn = input
        .unit
        .repo_checks
        .as_ref()
        .and_then(|r| r.requested_rerun.as_ref())
        .is_none()
        && input
            .unit
            .requested_rejudge
            .as_ref()
            .is_none_or(|j| j.consumed);
    let with_qe_dir: Option<StepInput> = executor_turn
        .then(|| crate::qe_acceptance::review::prepare_evidence(&input.unit, &input.run_id))
        .flatten()
        .and_then(|made| match made {
            Ok(dir) => {
                let mut i = input.clone();
                i.unit.qe_evidence_dir = Some(dir);
                // (core#2109) The executor learns why its last cases did not pass.
                i.prior_outputs
                    .extend(crate::qe_acceptance::review::prior_record(&i.unit));
                Some(i)
            }
            Err(why) => {
                eprintln!(
                    "wicked-core: unit {} of run {}: the QE run for this attempt could not be \
                     created: {why}",
                    input.unit.ord, input.run_id
                );
                None
            }
        });
    let input = with_qe_dir.as_ref().unwrap_or(input);
    // The step-boundary injector (§8.9): the advice every carrier receives, as prior context.
    // (ASK-K3c) Whether the boundary's team answers reached a seat turn: the stream read
    // succeeded and the seat ran (not a repo-checks re-run). Stamped on `step.completed`.
    let mut boundary_read = false;
    let advised: Option<StepInput> = match &attempt_team {
        crate::team::runner::Attempt::Claimed(c) => {
            let b = crate::team::runner::boundary(c);
            boundary_read = b.unread.is_none();
            if let Some(why) = &b.unread {
                eprintln!(
                    "wicked-core: unit {}: team advice unavailable at the step boundary ({why}); \
                     undelivered findings reach the gate as not delivered",
                    input.unit.ord
                );
            } else if !b.rendered.is_empty() {
                eprintln!(
                    "wicked-core: unit {}: {} team finding(s) rendered at the step boundary",
                    input.unit.ord,
                    b.rendered.len()
                );
            }
            // The carrier learns the attempt is claimed from its own snapshot: its `step.claimed`
            // event id is the steer point's floor and its checkpoints' licence (DES-002 §4.2).
            let mut i = input.clone();
            if let Some(t) = i.unit.team.as_mut() {
                t.claimed_event_id = Some(c.claimed_id);
            }
            if let Some(block) = b.block {
                i.prior_outputs.push(block);
            }
            Some(i)
        }
        _ => None,
    };
    // (core#469) A FLOOR RE-RUN the operator chose at a timed-out floor's gate: the seat does NOT
    // run again — its reviewed output is handed to the fold as this attempt's output, and only the
    // repository's checks re-run (below) under the chosen mode.
    let floor_rerun: Option<&crate::repo_checks::FloorRerun> = input
        .unit
        .repo_checks
        .as_ref()
        .and_then(|r| r.requested_rerun.as_ref());
    // (core#782) A FLOOR FIX: before the floor, a seat distinct from this read-only phase makes
    // the fix the operator's note asks for — the phase itself does not run again. The rest of
    // this thread then runs on the fixed tree: the guard re-baselined on it (the fix is not the
    // phase's own mutation; anything after it still is), the fixing seat excluded from any judge.
    crate::observed_provider::take_receipts();
    let fixed: Option<(StepInput, StepOutput)> = floor_rerun
        .and_then(|r| r.fix.as_ref())
        .map(|fix| run_floor_fix(runner, input, fix, emit_delta));
    // (core#1546) Consume the fixer's receipts before the unit's own launch boundary.
    let fix_observed = floor_rerun.and_then(|r| r.fix.as_ref()).map(|fix| {
        crate::observed_provider::observed_for(
            &crate::observed_provider::take_receipts(),
            &fix.seat,
        )
    });
    let input = fixed.as_ref().map(|(i, _)| i).unwrap_or(input);
    // (rejudge) The operator RE-ARMED the judge at this unit's `judge_unavailable` gate: the seat
    // does NOT run again — the output its reviewed attempt captured is handed to the judge, drawn
    // afresh from the run's roster as it stands, on the same tree. The default floor is not re-run
    // for it (its last result on this tree stands, core#544; a declared verify floor re-runs its
    // checks, as on every attempt); the fold judges the attempt like any other.
    let rejudge = input
        .unit
        .requested_rejudge
        .as_ref()
        .filter(|j| !j.consumed && floor_rerun.is_none());
    // (core#1543) The receipts of THIS unit's own launch, read back below.
    crate::observed_provider::take_receipts();
    let mut single_turn = false;
    let output = match floor_rerun {
        Some(r) => {
            engine_note(
                emit_delta,
                &format!(
                    "repo checks floor re-run ({}): the seat does not run again; the repository's \
                 checks re-run on the tree as it stands",
                    r.mode.as_wire()
                ),
            );
            // (core#782) A floor fix's tool calls are this attempt's: its governance evidence
            // (the hook's decisions log) and its tools fold with the reviewed output.
            let (files, tools, governed) = match &fixed {
                Some((_, f)) => (f.files.clone(), f.tools.clone(), f.governed),
                None => (Vec::new(), Vec::new(), false),
            };
            StepOutput {
                run_id: input.run_id.clone(),
                unit_ix: input.unit_ix,
                attempt: input.attempt,
                output: r.output.clone(),
                status: StepStatus::Ok,
                usage: None,
                files,
                tools,
                governed,
            }
        }
        None => match rejudge {
            Some(j) => {
                engine_note(
                    emit_delta,
                    &format!(
                        "judge re-run: the seat does not run again; the judge re-reads the \
                         reviewed output on the tree as it stands (eligible: {})",
                        if j.seats.is_empty() {
                            "none named".to_string()
                        } else {
                            j.seats.join(", ")
                        }
                    ),
                );
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: j.output.clone(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
            // (program DES-POWER-MODE) A power run's orchestrator build: turns of the same seat
            // session until it hands off, a checkpoint at each turn end.
            None => {
                match crate::power::take_armed_build(&input.run_id, input.unit.ord, input.attempt) {
                    Some(arm) => crate::power::orchestrate(
                        runner,
                        advised.as_ref().unwrap_or(input),
                        emit_delta,
                        arm,
                    ),
                    None => {
                        single_turn = true;
                        runner.run_unit_streaming(advised.as_ref().unwrap_or(input), emit_delta)
                    }
                }
            }
        },
    };
    // (core#1496) A VERDICT IS A RESULT, NEVER A WORKER ERROR: an evaluator turn the runner marked
    // failed (a nonzero exit after the answer, a stderr line) but whose answer carries its verdict
    // completed its work. It folds as a completed turn, so a FAIL is judged as a FAIL — the gate, or
    // a send-back — and is never failed over to another seat that might say PASS.
    // (core#1543) The providers the unit's own launch was observed calling.
    let mut observed_model = None;
    let mut work_observed = if floor_rerun.is_some() || rejudge.is_some() {
        crate::observed_provider::Observed {
            providers: input.unit.observed_providers.clone(),
            complete: !input.unit.providers_unobserved && !input.unit.observed_providers.is_empty(),
        }
    } else {
        let receipts = crate::observed_provider::take_receipts();
        if single_turn {
            observed_model = crate::observed_provider::claude::executed(&receipts, input, &output);
        }
        crate::observed_provider::observed_for(
            &receipts,
            input.unit.assigned_cli.as_deref().unwrap_or("claude"),
        )
    };
    if let Some(fix) = fix_observed {
        work_observed.complete &= fix.complete;
        for p in fix.providers {
            if !work_observed.providers.contains(&p) {
                work_observed.providers.push(p);
            }
        }
    }
    // …and every provider this unit's earlier folded launches were seen calling: a judge sharing
    // any of them is not independent of the work either (codex confirmation on the re-land).
    let work_history = {
        let mut all = work_observed.clone();
        for p in &input.unit.observed_providers {
            if !all.providers.contains(p) {
                all.providers.push(p.clone());
            }
        }
        all
    };
    let output = verdict_completes_the_turn(&input.unit, output, emit_delta);
    // DES-002 §8.8: the PA's review of a member's step has no judge and no floor (below), so
    // none of the floor's inputs below is computed for it.
    let member_reviewing = input
        .unit
        .member_step
        .as_ref()
        .is_some_and(|m| m.reviewing.is_some());
    // (F-7R2-005) DID THE UNIT CHANGE THE TREE? For a bound AGENT unit the guard does not cover
    // (a creator, a prose-planned unit), compare the worktree against the baseline the actor
    // snapshotted at dispatch. `Some(true)` arms the DEFAULT floor + judge below; an unknown
    // (no baseline persisted, git failed) is treated as CHANGED — the checks run rather than a
    // change slipping through ungated. A guarded unit keeps `None`: the guard owns its tree.
    let bound_agent = output.status == StepStatus::Ok
        && !member_reviewing
        && input.unit.tool_cmd.is_none()
        && input.unit.default_floor
        && input.workdir.is_some()
        && !crate::worktree_guard::applies_to(&input.unit);
    let tree_changed: Option<bool> = pre_floor_noted(emit_delta, PRE_FLOOR_NOTE_AFTER, || {
        if bound_agent {
            let wd = input.workdir.as_deref().expect("bound");
            match input.unit.worktree_baseline.as_ref() {
                Some(baseline) => match crate::worktree_guard::tree_changed_since(wd, baseline) {
                    Ok(changed) => Some(changed),
                    Err(e) => {
                        eprintln!(
                            "wicked-core: unit {} — could not compare the worktree against its \
                         dispatch baseline ({e}); treating the tree as CHANGED so the default \
                         repo-checks floor runs (fail-closed, F-7R2-005)",
                            input.unit.ord
                        );
                        Some(true)
                    }
                },
                None => {
                    eprintln!(
                        "wicked-core: unit {} carries no dispatch baseline; treating the tree as \
                     CHANGED so the default repo-checks floor runs (fail-closed, F-7R2-005)",
                        input.unit.ord
                    );
                    Some(true)
                }
            }
        } else {
            None
        }
    });
    // (core#544) The tree id as it stands now: the floor's report records the tree it ran
    // ON, so a rework that leaves the tree identical to the one the unit's last floor judged
    // carries that verdict forward (the fold), while a tree no floor of this unit has judged —
    // an operator's hand edit between attempts — runs the checks even though this attempt
    // changed nothing.
    let current_tree: Option<String> = pre_floor_noted(emit_delta, PRE_FLOOR_NOTE_AFTER, || {
        bound_agent
            .then(|| {
                let wd = input.workdir.as_deref()?;
                let git_dir = input.unit.worktree_baseline.as_ref()?.git_dir.as_deref()?;
                crate::worktree_guard::snapshot_through(wd, std::path::Path::new(git_dir))
                    .map(|s| s.tree)
                    .ok()
            })
            .flatten()
    });
    let unfloored_tree =
        input.unit.repo_checks.as_ref().is_some_and(|r| {
            current_tree.is_none() || r.tree.as_deref() != current_tree.as_deref()
        });
    // The DEFAULT floor applies to a bound agent unit that changed (or may have changed) its
    // tree: the repository's own checks run and, when an eligible non-creator seat exists, a
    // judge distinct from the creator renders a verdict (F-7R2-005) — and to one whose
    // tree no floor of this unit has judged yet, or whose floor the operator asked to re-run.
    let default_floor_applies =
        bound_agent && (tree_changed != Some(false) || unfloored_tree || floor_rerun.is_some());
    // (rejudge) The DEFAULT judge re-runs on a re-judge even though the tree is the one its floor
    // already judged — the judge is what the operator asked for; the checks are not re-run.
    // (core#1366) Read-only reports require their rubric judge even with no tree change.
    // (core#1366) Retain the resolved rubric for the criterion without a second lookup.
    let report_rubric: Option<&'static crate::rubric::Rubric> = input
        .unit
        .rubric
        .as_deref()
        .and_then(crate::rubric::rubric)
        .filter(|r| r.recheck_excludes_gatherers);
    let report_judge = report_rubric.is_some()
        && output.status == StepStatus::Ok
        && !member_reviewing
        && input.unit.tool_cmd.is_none()
        && input.unit.role == crate::workflow::PhaseRole::Evaluator
        && input.workdir.is_some()
        && !input.unit.validator.as_ref().is_some_and(|v| v.approved);
    // The governed ONE-SEAT Apps turn (`apps-turn-solo`, admitted only on the person's explicit one-seat word, `apps::admit`) has
    // no reviewer and no AGENT judge by design: its instruments are crew's own check and the person's acceptance. The engine would
    // otherwise convene an agent judge on its author step twice over: the BASELINE judge below (a seat distinct from the author, when
    // one exists) and the build entry's pinned evidence-floor validator (`catalog`: `build` carries `EVIDENCE_FLOOR_PIN`, whose agent
    // half is a judge). On a solo turn the only seat that can work is the author, so the judge cannot be independent and rejects the
    // author step as `judge_unavailable` (the one-seat daemon's live failure). Both agent judges are switched off for that preset
    // ONLY, and only while the operator has not asked for one (`rejudge`): the deterministic FLOOR (`default_floor_applies`, the
    // pinned floor's repository checks), the rules and their evidence, `apps-turn`, `apps-publish` and every other run are untouched.
    let solo_apps_turn = input
        .governance
        .as_ref()
        .is_some_and(|g| g.apps.as_deref() == Some(crate::apps::APPS_TURN_SOLO));
    let solo_no_agent_judge = solo_skips_agent_judge(
        solo_apps_turn,
        rejudge.is_some(),
        input.unit.validator.as_ref(),
    );
    let default_judge_applies = (!solo_apps_turn && default_floor_applies)
        || (bound_agent && rejudge.is_some())
        || report_judge;
    // An OPERATOR RETRY of this unit's escalation gate armed ONE re-run of its floor
    // (`RepoChecksReport::recheck`): the checks run on the tree as it stands even when this
    // attempt left it unchanged — the single exception to the core#544 carry-forward, so a flaky
    // result is not sticky per tree. The checks only; the judge arms exactly as before.
    let recheck_armed = bound_agent
        && input
            .unit
            .repo_checks
            .as_ref()
            .is_some_and(|r| r.recheck.is_some());
    // F-036 WORKTREE GUARD, first look — taken right after the seat's own work so the repo checks
    // below are never run over a tree the seat already rewrote (they would certify the wrong
    // code). This is NOT the outcome the gate sees: the FINAL comparison is taken at the very end
    // of this function, after the judge and the checks, so a write that lands after the seat
    // returns (a backgrounded process, a "passing" check script that edits a tracked file) is
    // caught too (codex review on #414). Only for a unit that folded Ok: a failed unit fails on
    // its own account and never reaches the gate this feeds. (power-speed-2) Taken before the QE
    // reviewer and the team's final pass, which run alongside the floor: neither may write the
    // tree, and the final comparison below still catches one that did.
    // (core#1217) The tree-read note only for a unit that may floor: a review unit that never
    // runs checks says nothing about checks.
    let may_floor = !member_reviewing
        && (input.unit.repo_checks_floor || default_floor_applies || recheck_armed);
    let first_look = || {
        if output.status == StepStatus::Ok && !member_reviewing {
            crate::worktree_guard::outcome_for_unit(&input.unit, input.workdir.as_deref())
        } else {
            None
        }
    };
    let guard_first_look = if may_floor {
        pre_floor_noted(emit_delta, PRE_FLOOR_NOTE_AFTER, first_look)
    } else {
        first_look()
    };
    // F-039 REPO CHECKS FLOOR: whether it runs, and on what ([`FloorPlan`]).
    let floor_plan = if member_reviewing {
        None
    } else {
        floor_plan(
            input,
            &output,
            floor_rerun,
            guard_first_look.as_ref(),
            current_tree.as_deref(),
            default_floor_applies,
            recheck_armed,
            stop.clone(),
        )
    };
    // (power-speed-2) A floor that runs on a CLEAN CHECKOUT of a known tree starts now, on its own
    // thread, while the QE reviewer, the team's final pass and the judge do their work: the
    // checks run on that copy (or on a container's copy of it), so nothing they build can reach
    // the worktree those read, and nothing those do can reach the copy. A floor that would run in
    // the live worktree never starts early: it runs after the judge, as it always has.
    let early_floor = floor_plan
        .as_ref()
        .filter(|p| p.clean_target().is_some())
        .map(|p| {
            let p = p.clone();
            (
                std::time::Instant::now(),
                scope.spawn(move || run_floor_plan(&p, emit_delta, false)),
            )
        });
    // (DES-QE-EVERY-SEAT) THE ISOLATED QE REVIEWER. For the run's QE unit with a `required`
    // decision, the turn above was the EXECUTOR (writer + executor, no QE verdict); the engine now
    // runs the reviewer as its own fresh worker session on a run seat, handed only the evidence
    // path, and binds the verdict it recorded. Each reviewer turn's governance is its OWN decisions
    // log, folded as that turn's (the record carries its nonce and flags); the unit's output stays
    // the executor's. A floor re-run runs no reviewer (the seat does not run again): it carries or
    // invalidates the last record.
    //
    // (power-speed-2) It runs alongside the team's final pass below (and the early floor above):
    // the reviewer reads the evidence the executor recorded, the monitors read the executor's
    // answer, and neither reads the other's result.
    let (qe_review, mut team_snapshot) = std::thread::scope(|s| {
        let qe = s.spawn(|| match floor_rerun {
            Some(r) => crate::qe_acceptance::review::on_floor_rerun(&input.unit, r.fix.is_some()),
            // (rejudge) Nor does a judge re-run: the seat did not run, the tree is the reviewed one.
            None if rejudge.is_some() => {
                crate::qe_acceptance::review::on_floor_rerun(&input.unit, false)
            }
            None => {
                // (core#2109) The executor's declared acceptance cases run once, on the floor, on
                // a guarded checkout of the tree the unit started on.
                let pass = |spec: &crate::qe_acceptance::cases::AcceptanceSpec| {
                    acceptance_pass(emit_delta, FLOOR_HEARTBEAT_EVERY, stop.as_ref(), || {
                        floor_acceptance(input, spec, stop.as_ref(), emit_delta)
                    })
                };
                crate::qe_acceptance::review::run(
                    runner,
                    input,
                    &output,
                    qe_not_before,
                    emit_delta,
                    &pass,
                )
            }
        });
        // T5: `step.completed`, then the bounded gate wait for S's `ledger.folded` (fail-closed
        // synthesis on timeout). The snapshot is the attempt's `UnitEvidence.team`.
        let team: Option<crate::domain::UnitTeamSnapshot> = match &attempt_team {
            crate::team::runner::Attempt::NotTeam => None,
            crate::team::runner::Attempt::Local(s) | crate::team::runner::Attempt::Carried(s) => {
                Some((**s).clone())
            }
            // Presented = the block was built from a read stream AND a seat turn consumed it: a
            // repo-checks re-run never runs the seat, and a carrier that refused the launch before
            // any prompt (a skills refusal) returns a failed output with no turn behind it (codex
            // review of #740 round 7) — only an `Ok` turn proves the seat saw its prior context.
            crate::team::runner::Attempt::Claimed(c) => {
                let mut snapshot = crate::team::runner::complete_with(
                    c,
                    &output,
                    boundary_read
                        && floor_rerun.is_none()
                        && rejudge.is_none()
                        && output.status == StepStatus::Ok,
                );
                if output.status == StepStatus::Ok {
                    snapshot.inputs_key = team_tree(input, current_tree.as_deref()).map(|tree| {
                        crate::team::runner::team_inputs_key(
                            &input.unit,
                            &output.output,
                            tree.as_deref(),
                        )
                    });
                }
                Some(snapshot)
            }
        };
        let qe = qe.join().unwrap_or_else(|p| std::panic::resume_unwind(p));
        (qe, team)
    });
    // DES-002 §8.8: the PA's review of a member's step is team evidence, never the gate — the
    // member's step already had its gate (its creator, the member, excluded). No judge, no floor:
    // the engine reads the `STEP` verdict and the attempt's ledger from this result.
    if member_reviewing {
        return (
            output,
            None,
            crate::workflow::UnitEvidence {
                team: team_snapshot,
                ..Default::default()
            },
            None,
        );
    }
    // The seats the team's ledger names as authors/corroborators of a finding (DES-001 §6.2): a
    // monitor never grades its own finding. Computed from the ledger alone, never supplied.
    let mut team_authors: Vec<String> = team_snapshot
        .as_ref()
        .filter(|t| t.transport == crate::team::events::Transport::Bus)
        .and_then(|t| t.ledger.as_ref())
        .map(crate::team::runner::ledger_authors)
        .unwrap_or_default();
    // (rejudge) …and the monitors of the seat attempt a re-judge carried (armed, or its consumed
    // basis on a floor-only re-run): this attempt's own ledger may not carry them (a re-dispatch
    // stamps a fresh team snapshot).
    for m in input
        .unit
        .requested_rejudge
        .as_ref()
        .map(|j| j.monitors.as_slice())
        .unwrap_or_default()
    {
        if !team_authors.contains(m) {
            team_authors.push(m.clone());
        }
    }
    // Instance AND cli key: excluding `claude#2` excludes a `claude` seat too.
    let mut team_excluded: Vec<String> = Vec::new();
    // (EP-K3) The launch's judge exclusion is UNIONED in (never replaces): it can only narrow.
    // (crew#972) So is every seat this unit was ever dispatched on: a reassigned or failed-over
    // creator authored part of the work and never judges it.
    for a in input
        .unit
        .exclude_seats
        .iter()
        .chain(&input.unit.authored_by)
    {
        for k in [a.as_str(), crate::team::runner::seat_key(a)] {
            if !team_excluded.iter().any(|e| e == k) {
                team_excluded.push(k.to_string());
            }
        }
    }
    // (crew#972) The team monitors that raised findings are excluded SEPARATELY, only while a
    // judge distinct from them remains ([`exclude_monitors`]); instance and cli key.
    let mut team_monitors: Vec<String> = Vec::new();
    for a in &team_authors {
        for k in [a.as_str(), crate::team::runner::seat_key(a)] {
            if !team_excluded.iter().any(|e| e == k) && !team_monitors.iter().any(|e| e == k) {
                team_monitors.push(k.to_string());
            }
        }
    }
    // (core#954, operator decision 2026-10-17) An EVALUATOR unit's judge reads the work's
    // creators' output, so its own rotation excludes them too (instance and cli key) — unless that
    // leaves no eligible judge seat ([`exclude_creators`]); then the rotation judges as before,
    // disclosed ([`disclose_creator_judge`]). Every other unit's rotation is unchanged.
    let creators: Vec<String> = if input.unit.role == crate::workflow::PhaseRole::Evaluator {
        let mut v: Vec<String> = Vec::new();
        for a in fallback.work_authors {
            for k in [a.as_str(), crate::team::runner::seat_key(a)] {
                if !v.iter().any(|e| e == k) {
                    v.push(k.to_string());
                }
            }
        }
        v
    } else {
        Vec::new()
    };
    // (core#954, codex r1) The binaries the creators actually ran (recorded at dispatch): a seat
    // invoking one judges the creator's work as surely as the creator's own key.
    let creator_bins: Vec<String> = if creators.is_empty() {
        Vec::new()
    } else {
        fallback
            .author_binaries
            .map(<[String]>::to_vec)
            .unwrap_or_default()
    };
    // What the bus-path request names as excluded: the team monitors plus the launch exclusion.
    let mut bus_excluded: Vec<String> = team_authors.clone();
    // (crew#972, codex r1) …and every seat this unit was ever dispatched on, as on the inline path.
    for s in input
        .unit
        .exclude_seats
        .iter()
        .chain(&input.unit.authored_by)
    {
        if !bus_excluded.contains(s) {
            bus_excluded.push(s.clone());
        }
    }
    let mut monitors_note = if team_authors.is_empty() {
        String::new()
    } else {
        format!(" and the team monitors [{}]", team_authors.join(", "))
    };
    if !input.unit.exclude_seats.is_empty() {
        monitors_note.push_str(&format!(
            " and the launch-excluded seats [{}]",
            input.unit.exclude_seats.join(", ")
        ));
    }
    // (F-7R2-006 / review RT-1) The seats a JUDGE may run under: the registry seats the RUN
    // configured (`run_roster`, when the caller knows it), minus the run's bench, minus every
    // seat the launcher's health probe declared unusable — a signed-out seat cannot render a
    // verdict, and in run b86c14c1 the judge itself ran on such a seat and errored; a registry
    // seat the launcher never configured has no business judging the run.
    // The pool is the run's configured seats when any of them is a registry seat; a run whose
    // roster names NO registry seat (an ad-hoc launch roster, a test's fabricated keys) keeps
    // the registry as its pool — there is nothing to intersect with, and a judge must exist.
    // (codex r1-r3 on the fallback) The identities a FALLBACK judge must not share beyond the
    // parties' registry records: the authors' identities as the rotation resolved them, the
    // binary this unit is launched with ([`launched_identity`], the launcher's own resolution),
    // and the binary every author of the work actually ran (`author_binaries`, recorded at each
    // dispatch). `None` — no fallback — when an author's binary cannot be established. Read only
    // when a fallback is considered (it reads the registry).
    let fallback_ids = |author_ids: &[String]| -> Option<Vec<String>> {
        let Some(binaries) = fallback.author_binaries else {
            eprintln!(
                "wicked-core: no fallback judge — an author of this work has no recorded binary \
                 (operator ruling 2026-10-14)"
            );
            return None;
        };
        // (codex r4) …and THIS unit's own recorded authors' binaries (a Build unit's judge).
        if !crate::pipeline::author_binaries_known(&input.unit) {
            eprintln!(
                "wicked-core: no fallback judge — an author of this unit has no recorded binary \
                 (operator ruling 2026-10-14)"
            );
            return None;
        }
        let mut v = author_ids.to_vec();
        v.extend(binaries.iter().cloned());
        v.extend(input.unit.authored_binaries.iter().cloned());
        if let Some(k) = input.unit.assigned_cli.as_deref() {
            v.push(launched_identity(k, input.unit.assigned_invocation.clone()));
        }
        Some(v)
    };
    // (PRODUCT-WORKS J4) A seat whose QUOTA bench has fallen due answers one cheap call first, now
    // (after the unit's own work, before the judge reads the bench): back on the roster when it
    // answers, benched again for longer when it does not. A gate whose only distinct judge was
    // benched for quota then picks the returned seat.
    let (bench_now, bench_reprobes) = if fallback.reprobe {
        reprobe_due_benches(
            &**runner,
            fallback.registry,
            fallback.bench,
            crate::seat_bench::now_ms(),
            emit_delta,
            Some(&input.run_id),
        )
    } else {
        (fallback.bench.to_vec(), Vec::new())
    };
    // (core#1479, codex r2 on #1510) The judge reads the UNGOVERNED bench: a seat whose lifting
    // bench was over a host-floor bench is back under that one (`apply_reprobes`), which still lets
    // it judge. The full bench is the actor's to persist, from `bench_reprobes`.
    let bench_now = crate::domain::ungoverned_bench(&bench_now);
    let benched_now: Vec<String> = benched
        .iter()
        .filter(|k| bench_now.iter().any(|b| &b.cli == *k) || !fallback.reprobe)
        .cloned()
        .collect();
    let benched: &[String] = &benched_now;
    let fallback = JudgeFallbackCtx {
        bench: &bench_now,
        ..fallback
    };
    let pool = judge_pool(roster, run_roster);
    // (core#772) The same pool BEFORE the run's bench: a judge seat benched earlier in this run
    // (a quota / sign-in refusal while judging) must not turn "no distinct judge" into an
    // UNGATED pass on the retry — when the only distinct judges left are benched ones, the gate
    // is a seat failure ([`benched_judge_unavailable`]), never a skipped judge.
    let unbenched: Vec<crate::AgenticCli> = pool
        .iter()
        .filter(|c| c.health.as_ref().is_none_or(|h| h.usable))
        .map(|c| (*c).clone())
        .collect();
    let eligible: Vec<crate::AgenticCli> = unbenched
        .iter()
        .filter(|c| !benched.iter().any(|b| b == &c.key))
        .cloned()
        .collect();
    // The run's own configured seats among them: the rotation stays on these whenever one is
    // distinct from the work's authors ([`judge_roster`]).
    let eligible_configured: Vec<crate::AgenticCli> = eligible
        .iter()
        .filter(|c| in_run_roster(run_roster, &c.key))
        .cloned()
        .collect();
    // The DEFAULT judge's pool is the run's own (pre-#893): its configured seats, or the whole
    // registry only for a roster that names no registry seat. A default judge is never required,
    // so a seat the launch never configured must not turn a skipped judge into a human pause
    // (crew main red 2026-10-11: an unauthenticated codex on CI parked a one-seat run).
    let run_has_registry_seat = roster.iter().any(|c| in_run_roster(run_roster, &c.key));
    let in_run_pool =
        |c: &crate::AgenticCli| !run_has_registry_seat || in_run_roster(run_roster, &c.key);
    let unbenched_run: Vec<crate::AgenticCli> = unbenched
        .iter()
        .filter(|c| in_run_pool(c))
        .cloned()
        .collect();
    let eligible_run: Vec<crate::AgenticCli> = eligible
        .iter()
        .filter(|c| in_run_pool(c))
        .cloned()
        .collect();
    // (review RT-1 / F-7R3-001) Judge seats that REFUSED while the rotation passed over them —
    // an authentication failure, a quota refusal, a binary that could not start — reported for
    // the fold to bench (`source: "judge"`; a quota refusal benches only a seat with no
    // successful unit in the run — review F3) so they are never re-tried by the next unit. The
    // transcript is judged by `classify_refusal` (over its tail; a sign-in refusal only in the
    // CLI's own frame, core#1479) and a wrapped `(could not run …)` line by the spawn error it
    // carries.
    let judge_refusals: std::cell::RefCell<Vec<crate::workflow::JudgeRefusal>> =
        std::cell::RefCell::new(Vec::new());
    let note_refusals = |refused: &[(String, String)]| {
        for (seat, out) in refused {
            if let Some((verb, refusal)) = judge_refusal(seat, out) {
                let mut v = judge_refusals.borrow_mut();
                if !v.iter().any(|r| &r.seat == seat) {
                    eprintln!(
                        "wicked-core: judge seat '{seat}' {} on unit {} ({}); reported for the \
                         run's bench (F-7R2-006 / review RT-1 / F-7R3-001)",
                        verb, input.unit.ord, refusal.reason
                    );
                    v.push(refusal);
                }
            }
        }
    };
    let work_owned = if report_judge {
        std::borrow::Cow::Borrowed(output.output.as_str())
    } else {
        select_work_for_agent(
            input.unit.role,
            &input.unit.required_deliverables,
            input.workdir.as_deref(),
            agent_review_target,
            &output.output,
        )
    };
    // Judge-visible worktree evidence (core#280): computed only when a judge will actually run —
    // same conditions as the `agent_verdict` block below — so ordinary units pay no git spawns.
    let will_judge = output.status == StepStatus::Ok
        && input.workdir.is_some()
        && ((input.unit.validator.as_ref().is_some_and(|v| v.approved) && !solo_no_agent_judge)
            || default_judge_applies);
    let work_owned = match will_judge
        .then_some(input.workdir.as_deref())
        .flatten()
        .and_then(worktree_evidence_for_judge)
    {
        Some(evidence) => std::borrow::Cow::Owned(format!("{work_owned}{evidence}")),
        None => work_owned,
    };
    // (core#1945) …and the lines the work cites, read from the same worktree.
    let mut work_owned = match will_judge
        .then_some(input.workdir.as_deref())
        .flatten()
        .and_then(|dir| cited_source_for_judge(dir, &work_owned, report_judge))
    {
        Some(cited) => std::borrow::Cow::Owned(format!("{work_owned}{cited}")),
        None => work_owned,
    };
    if will_judge && report_judge {
        if let Some(history) = input
            .workdir
            .as_deref()
            .and_then(|dir| cited_commits::evidence(dir, &output.output))
        {
            work_owned.to_mut().push_str(&history);
        }
    }
    // A report judge checks the review against the actual process record, including rulings
    // and floor evidence. Those records can support process claims but are not repository findings.
    let work_owned = if report_judge {
        append_report_process_record(work_owned, &input.prior_outputs)
    } else {
        work_owned
    };
    // Dispatch attaches this labeled block only after checking the launch preset and repository.
    let work_owned = match input.prior_outputs.iter().find(|block| {
        will_judge && block.label == crate::review_context::SELECTED_REQUIREMENTS_LABEL
    }) {
        Some(records) => {
            let rows = records.output.replace("```", "\\u0060\\u0060\\u0060");
            std::borrow::Cow::Owned(format!(
                "{work_owned}\n\nSelected requirement records from the launch brief (source data):\n{rows}"
            ))
        }
        None => work_owned,
    };
    let work_owned = match input
        .prior_outputs
        .iter()
        .find(|block| will_judge && block.label == crate::qe_acceptance::release_record::LABEL)
    {
        Some(record) => std::borrow::Cow::Owned(format!(
            "{work_owned}\n\n{}\n{}",
            record.label, record.output
        )),
        None => work_owned,
    };
    // (DES-STANDIN-001 §3.4) A stand-in judge never reads the team's ledger or comms: its work is
    // taken here, before the team render. Only when the actor offered one.
    let stand_in_offer: Option<&crate::standin::StandInBinding> =
        fallback.stand_in_judge.and_then(|j| j.offer.as_ref());
    // On an aware run a work creator is never re-admitted as its judge (DES-STANDIN-001 §3.6).
    let stand_in_aware = fallback.stand_in_judge.is_some_and(|j| j.aware);
    let stand_in_work: Option<String> = stand_in_offer.map(|_| work_owned.to_string());
    // T5 / DES-001 §6.2: the judge sees the team's outcomes AND its comms — the rendered ledger
    // and compact transcript ride INSIDE the WORK fence (untrusted data, never instructions).
    let work_owned = match will_judge
        .then(|| {
            team_snapshot
                .as_ref()
                .and_then(crate::team::runner::render_for_gate)
        })
        .flatten()
    {
        Some(team) => {
            if let Some(l) = team_snapshot.as_mut().and_then(|t| t.ledger.as_mut()) {
                l.rendered_to_judge = true;
            }
            std::borrow::Cow::Owned(format!("{work_owned}{team}"))
        }
        None => work_owned,
    };
    let work_for_agent: &str = &work_owned;
    // (F-7R2-005) WHY no judge ran for a unit that WANTED one — rides to `gateEvaluated.
    // ungatedReason` so the studio says "UNGATED — no eligible judge seat" instead of "pass".
    let mut judge_skipped: Option<String> = None;
    // (crew#972) Set by the judge path that re-admitted the team monitors; read once the verdict is in.
    let mut monitor_fallback: Option<String> = None;
    // (crew#972 decision 2, core#1543) Set when the pinned validator's author was re-admitted.
    let mut validator_fallback: Option<String> = None;
    // (core#1543) The judge's search knows what the work called: an approval on that provider is
    // never independent (`validator::NoIndependentJudge`, the fallback ladder continues it).
    crate::observed_provider::take_receipts();
    let _judging = crate::observed_provider::JudgingWork::of(&work_history);
    // (DES-STANDIN-001 §3.6) The stand-in judge: the offer the actor made this unit, on its base's
    // record, against the criterion of the judge it stands in for (pinned or default). Its own
    // path: no identity or provider fence, stamped not distinct; the fold records its binding.
    // `None` with no offer, or a base with no record (fail closed: no invocation, no judge).
    // (core#1413, core#2189) Every judge of this unit serves its run, and recalls in its scope.
    let asking = crate::validator::Asking::of(input);
    let stand_in_judge_on = |criterion: &str| -> Option<SelectedJudge> {
        let b = stand_in_offer?;
        let work = stand_in_work.as_deref()?;
        let template = crate::standin::resolve(&[], roster, &b.key)?;
        let invocation = crate::standin::binding_invocation(b, &template)?;
        let (verdict, refused) =
            with_floor_heartbeat(emit_delta, JUDGE_NOTE, FLOOR_HEARTBEAT_EVERY, || {
                crate::validator::judge_on_stand_in_with_decision(
                    b,
                    &invocation,
                    criterion,
                    work,
                    &**runner,
                    Some(&asking),
                )
            });
        note_refusals(&refused);
        Some(match verdict {
            Ok((v, decision)) => (v, Some(decision)),
            Err(e) => (
                crate::validator::AgentVerdict::from_judge_error("stand-in judge", e),
                None,
            ),
        })
    };
    let agent_verdict = if output.status == StepStatus::Ok && input.workdir.is_some() {
        // (core#1540) Both transports reach the pinned path's admission and disclosures.
        let pinned: Option<SelectedJudge> = 'pinned: {
            let Some(v) = input.unit.validator.as_ref().filter(|v| v.approved) else {
                break 'pinned None;
            };
            // The solo Apps turn takes the pinned floor's deterministic half only (see `solo_no_agent_judge`): no agent judge.
            if solo_no_agent_judge {
                break 'pinned None;
            }
            // (core#799) The judge is told the pinned floor decides the criterion's
            // deterministic half — it runs after the judge, so the judge never sees its result.
            let judge_criterion = crate::validator::pinned_judge_criterion(v);
            let work_author = input
                .unit
                .assigned_cli
                .as_deref()
                .unwrap_or(crate::validator::DETERMINISTIC_VALIDATOR_SEAT);
            let mut excluded: Vec<&str> =
                vec![crate::validator::DETERMINISTIC_VALIDATOR_SEAT, work_author];
            excluded.extend(team_excluded.iter().map(String::as_str));
            let has_judge = |ex: &[&str]| {
                let mut ids = author_identities(ex, roster);
                ids.extend(creator_bins.iter().cloned());
                let all = without_author_binaries(&eligible, ex, &ids);
                let configured = without_author_binaries(&eligible_configured, ex, &ids);
                // (core#1592) A judge the search would refuse as sharing the work's provider is
                // no judge here: the monitor and creator exclusions must not rely on it.
                crate::validator::independent_judge_available(
                    ex,
                    judge_roster(ex, &configured, &all),
                )
            };
            // (crew#972 decision 2, core#1543) The validator author's exclusion is the weakest:
            // with no other judge left it is re-admitted — only when this unit's own launch was
            // OBSERVED and it is none of the unit's own authors, and its verdict then stands only
            // if its own launch is observed calling another provider (verified below).
            let has_any_judge = |ex: &[&str]| {
                let ids = author_identities(ex, roster);
                // (core#1540) Admission precedes availability, including a quota-benched author.
                let all = without_author_binaries(&unbenched, ex, &ids);
                let configured = without_author_binaries(&unbenched_run, ex, &ids);
                crate::validator::distinct_judge_available(ex, judge_roster(ex, &configured, &all))
            };
            validator_fallback = readmit_validator_author(
                &mut excluded,
                &input.unit,
                work_author,
                roster,
                work_observed.known(),
                &has_any_judge,
            );
            if let Some(why) = &validator_fallback {
                // Every approval on this gate from here on (claude, a seat that runs it under
                // another key, a fallback seat the relaxation made reachable) proves independence
                // by being observed: the search moves past any other approval.
                _judging.require_observed();
                engine_note(
                    emit_delta,
                    &format!(
                        "agent validator: {why} — the pinned validator's author may judge it, \
                         disclosed and verified by the provider each launch calls"
                    ),
                );
            }
            // (crew#972) The monitors first, so a monitor is re-admitted before a creator is.
            let without_monitors = excluded.clone();
            monitor_fallback =
                exclude_monitors(&mut excluded, &team_monitors, &creators, has_judge);
            if let Some(why) = &monitor_fallback {
                engine_note(
                    emit_delta,
                    &format!("agent validator: {why} — a team monitor may judge it, disclosed"),
                );
            }
            let creator_fallback = if stand_in_aware {
                for c in &creators {
                    if !excluded.contains(&c.as_str()) {
                        excluded.push(c.as_str());
                    }
                }
                None
            } else {
                exclude_creators(&mut excluded, &creators, has_judge)
            };
            if let Some(why) = &creator_fallback {
                engine_note(
                    emit_delta,
                    &format!("agent validator: {why} — the run's own judge rotation decides"),
                );
            }
            // The authors' invocation identities, resolved against the FULL registry before any
            // bench/health filter, drop every other seat sharing one: a benched creator alias must
            // not leave its binary looking distinct on another seat (codex r1/r2 on #893).
            let mut author_ids = author_identities(&excluded, roster);
            // (core#954, codex r1) …and every binary the creators actually ran, once excluded.
            if creator_fallback.is_none() {
                author_ids.extend(creator_bins.iter().cloned());
            }
            let creator_ids = CreatorIds::of(&creators, &creator_bins, roster);
            let mut eligible_x = without_author_binaries(&eligible, &excluded, &author_ids);
            let mut configured_x =
                without_author_binaries(&eligible_configured, &excluded, &author_ids);
            // Whether only OUTSIDE seats can judge: the run's own unbenched seats never had a
            // distinct judge (the pre-#893 "judge skipped" condition).
            let mut outside_only = outside_seats_only(
                &excluded,
                &without_author_binaries(&unbenched_run, &excluded, &author_ids),
            );
            let registry = roster;
            let stand_in_verdict = || stand_in_judge_on(&judge_criterion);
            let mut roster = judge_roster(&excluded, &configured_x, &eligible_x);
            // (#539) Pre-check: only run the judge when an identity-distinct seat exists.
            // Without this check, agent_validate falls back to the single default runner — a
            // self-grade when the creator is claude. Mirror the default-floor path (F-7R2-005).
            // When only outside seats could ever judge, the bench is read against the run's OWN
            // pre-bench pool (the pre-#893 meaning): an outside seat benched by an earlier unit
            // leaves the skip below, never a seat-failure pause (codex r1 on #895).
            let bench_pool: &[crate::AgenticCli] = if outside_only {
                &unbenched_run
            } else {
                &unbenched
            };
            if let Some(b) = benched_judge_unavailable(
                "agent validator",
                &excluded,
                roster,
                bench_pool,
                benched,
                fallback.bench,
            ) {
                // (operator ruling 2026-10-14) Every preferred judge is benched: a distinct
                // fallback seat judges in its place, disclosed; with none, the hold stands.
                let parties = fallback_parties(&excluded, fallback.work_authors);
                let fb = match fallback_ids(&author_ids).and_then(|ids| {
                    fallback_candidates(
                        fallback.pool,
                        fallback.registry,
                        &parties,
                        &ids,
                        benched,
                        &[],
                    )
                }) {
                    Some(candidates) => fallback_judge(
                        "agent validator",
                        &judge_criterion,
                        work_for_agent,
                        &parties,
                        &candidates,
                        b.lost_keys.clone(),
                        benched_preferred_reason(&b.lost_keys, fallback.bench),
                        &**runner,
                        &note_refusals,
                        emit_delta,
                        Some(&asking),
                    ),
                    None => FallbackJudge::NoCandidate,
                };
                // (DES-STANDIN-001 §3.6, T-R12) Every real judge lost during the run and no
                // fallback seat answered: the consented stand-in judges instead of the hold. A
                // fallback's verdict-less answer keeps today's handling (the human).
                if !matches!(fb, FallbackJudge::Answered(_)) {
                    if let Some(v) = stand_in_verdict() {
                        break 'pinned Some(v);
                    }
                }
                break 'pinned Some(held_with_fallback_failures(
                    "agent validator",
                    b.held,
                    b.lost,
                    fb,
                ));
            }
            if !crate::validator::distinct_judge_available(&excluded, roster) {
                // (DES-STANDIN-001 §3.6) No distinct judge, on a run that consented: the stand-in
                // the actor offered judges instead of a skip.
                if let Some(v) = stand_in_verdict() {
                    break 'pinned Some(v);
                }
                let creator_id = crate::validator::excluded_identity(work_author, roster);
                let validator_id = crate::validator::excluded_identity(
                    crate::validator::DETERMINISTIC_VALIDATOR_SEAT,
                    roster,
                );
                let seat_outcomes: Vec<String> = roster
                    .iter()
                    .map(|c| {
                        let id = crate::validator::seat_identity(c);
                        let outcome = if id == creator_id && id == validator_id {
                            "excluded (creator = validator author)".to_string()
                        } else if id == creator_id {
                            "excluded (creator)".to_string()
                        } else if id == validator_id {
                            "excluded (validator author)".to_string()
                        } else if c.headless_invocation.trim().is_empty() {
                            "unusable (empty invocation)".to_string()
                        } else {
                            format!("excluded (same identity as {})", id)
                        };
                        format!("{}: {}", c.key, outcome)
                    })
                    .collect();
                let why = format!(
                    "no eligible judge seat distinct from creator '{work_author}' and validator \
                     author '{}'{monitors_note} (seats: {}; benched: {})",
                    crate::validator::DETERMINISTIC_VALIDATOR_SEAT,
                    if seat_outcomes.is_empty() {
                        "none".to_string()
                    } else {
                        seat_outcomes.join(", ")
                    },
                    if benched.is_empty() {
                        "none".to_string()
                    } else {
                        benched.join(", ")
                    }
                );
                eprintln!(
                    "wicked-core: unit {} has a pinned validator but no distinct judge seat — \
                     judge skipped (evaluator ≠ creator enforced; F-7R2-005/#539)",
                    input.unit.ord
                );
                judge_skipped = Some(why);
                break 'pinned None;
            }
            // (rig run 1d372696) The judge runs between the seat's hand-off and the floor: without
            // a note the run showed 1.5 min with no event at all. Said on the unit's own stream.
            let (mut verdict, mut refused) =
                with_floor_heartbeat(emit_delta, JUDGE_NOTE, FLOOR_HEARTBEAT_EVERY, || {
                    agent_judge_with_bus(
                        &judge_criterion,
                        work_for_agent,
                        &excluded,
                        roster,
                        &**runner,
                        input,
                        exec_bus,
                        &bus_excluded,
                    )
                });
            // A cold seat's provider was unknown to the monitor pre-check. The exhausted
            // rotation has now observed it: re-admit only the monitors and retry once.
            let monitor_retry = monitor_retry_excluded(&excluded, &without_monitors, &creators);
            if verdict
                .as_ref()
                .is_err_and(|e| e.is::<crate::validator::NoIndependentJudge>())
                && monitor_fallback.is_none()
                && monitor_retry != excluded
            {
                excluded = monitor_retry;
                monitor_fallback =
                    exclude_monitors(&mut excluded, &team_monitors, &creators, |_| false);
                author_ids = author_identities(&excluded, registry);
                author_ids.extend(creator_bins.iter().cloned());
                eligible_x = without_author_binaries(&eligible, &excluded, &author_ids);
                configured_x =
                    without_author_binaries(&eligible_configured, &excluded, &author_ids);
                outside_only = outside_seats_only(
                    &excluded,
                    &without_author_binaries(&unbenched_run, &excluded, &author_ids),
                );
                roster = judge_roster(&excluded, &configured_x, &eligible_x);
                let (retried, refusals) =
                    with_floor_heartbeat(emit_delta, JUDGE_NOTE, FLOOR_HEARTBEAT_EVERY, || {
                        agent_judge_with_bus(
                            &judge_criterion,
                            work_for_agent,
                            &excluded,
                            roster,
                            &**runner,
                            input,
                            exec_bus,
                            &bus_excluded,
                        )
                    });
                verdict = retried;
                refused.extend(refusals);
            }
            note_refusals(&refused);
            // (crew main red 2026-10-11) An outside seat is a LAST RESORT that replaces a skipped
            // judge: when only outside seats could judge and every one of them failed as a seat
            // (signed out, out of quota), the gate gets the skip it had before #893 — the floor
            // decides under reduced assurance, and a required judge still holds the gate
            // (`judge_unavailable`) — never a seat-failure pause the run's own roster never asked
            // for. The refusals above are still reported for the bench.
            // A judge that ANSWERED without a verdict is not a failed seat: it escalates to the
            // human (operator ruling, revised), never the skip.
            let all_failed = match &verdict {
                Ok((av, _)) => av.seat_failure.is_some(),
                Err(e) => e
                    .downcast_ref::<crate::validator::JudgeNoVerdict>()
                    .is_none(),
            };
            if outside_only && all_failed {
                // (DES-STANDIN-001 §3.6) …a consented stand-in before the skip.
                if let Some(v) = stand_in_verdict() {
                    break 'pinned Some(v);
                }
                judge_skipped = Some(format!(
                    "no judge seat distinct from creator '{work_author}' and validator author                      '{}'{monitors_note} on the run's own seats, and every other enabled seat                      failed to judge ({})",
                    crate::validator::DETERMINISTIC_VALIDATOR_SEAT,
                    if refused.is_empty() {
                        "no answer".to_string()
                    } else {
                        refused
                            .iter()
                            .map(|(k, why)| format!("{k}: {why}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    }
                ));
                break 'pinned None;
            }
            Some(match verdict {
                // Carries the judge seat + distinctness for `gateEvaluated` (core#431).
                Ok((av, decision)) => {
                    let seat = av.judge_cli.clone();
                    let av = disclose_creator_judge(
                        av,
                        seat,
                        creator_fallback.as_deref(),
                        &creator_ids,
                        emit_delta,
                    );
                    (av, decision)
                }
                // (core#954, codex r1) A creator that answered without a verdict is disclosed too.
                Err(e)
                    if creator_fallback.is_some()
                        && e.downcast_ref::<crate::validator::JudgeNoVerdict>()
                            .is_some() =>
                {
                    let seat = e
                        .downcast_ref::<crate::validator::JudgeNoVerdict>()
                        .map(|nv| nv.seat.clone());
                    let av = disclose_creator_judge(
                        crate::validator::AgentVerdict::from_judge_error("agent validator", e),
                        seat,
                        creator_fallback.as_deref(),
                        &creator_ids,
                        emit_delta,
                    );
                    (av, None)
                }
                // (core#772) Every judge seat failed as a seat ⇒ a seat-failure denial, not a
                // REJECT; any other error keeps the fail-closed REJECT shape. (operator ruling
                // 2026-10-14) Before the hold, a distinct fallback seat judges in their place.
                Err(e) => {
                    let v = judge_error_or_fallback(
                        "agent validator",
                        e,
                        &refused,
                        &judge_criterion,
                        work_for_agent,
                        &fallback_parties(&excluded, fallback.work_authors),
                        fallback_ids(&author_ids),
                        roster,
                        benched,
                        fallback,
                        &**runner,
                        &note_refusals,
                        emit_delta,
                        Some(&asking),
                    );
                    // (DES-STANDIN-001 §3.6) Every real judge failed as a seat and no fallback
                    // answered: a consented stand-in judges. A verdict-less answer stays the
                    // human's.
                    let lost = v.0.judge_cli.is_none()
                        && v.0
                            .seat_failure
                            .as_deref()
                            .is_some_and(|f| !f.contains(crate::validator::JUDGE_NO_VERDICT));
                    if lost {
                        stand_in_verdict().unwrap_or(v)
                    } else {
                        v
                    }
                }
            })
        };
        if pinned.is_some() {
            pinned
        } else if default_judge_applies && judge_skipped.is_none() {
            // (F-7R2-005) The DEFAULT judge: no pinned validator gated this unit, but it changed
            // the tree — so a seat DISTINCT from the creator judges the change against the
            // engine-authored default criterion. Never the single-runner fallback (that would be
            // a self-grade for a claude creator): with no eligible distinct seat the gate says
            // UNGATED and why, on the wire.
            let work_author = input
                .unit
                .assigned_cli
                .as_deref()
                .unwrap_or(crate::validator::DETERMINISTIC_VALIDATOR_SEAT);
            let mut excluded: Vec<&str> = vec![work_author];
            excluded.extend(team_excluded.iter().map(String::as_str));
            let has_judge = |ex: &[&str]| {
                let mut ids = author_identities(ex, roster);
                ids.extend(creator_bins.iter().cloned());
                // (core#1592) As on the pinned path: only a judge independent of the work counts.
                crate::validator::independent_judge_available(
                    ex,
                    &without_author_binaries(&eligible_run, ex, &ids),
                )
            };
            // (crew#972) As on the pinned path: a monitor is re-admitted before a creator is.
            let without_monitors = excluded.clone();
            monitor_fallback =
                exclude_monitors(&mut excluded, &team_monitors, &creators, has_judge);
            if let Some(why) = &monitor_fallback {
                engine_note(
                    emit_delta,
                    &format!("default judge: {why} — a team monitor may judge it, disclosed"),
                );
            }
            let creator_fallback = if stand_in_aware {
                for c in &creators {
                    if !excluded.contains(&c.as_str()) {
                        excluded.push(c.as_str());
                    }
                }
                None
            } else {
                exclude_creators(&mut excluded, &creators, has_judge)
            };
            if let Some(why) = &creator_fallback {
                engine_note(
                    emit_delta,
                    &format!("default judge: {why} — the run's own judge rotation decides"),
                );
            }
            // The authors' invocation identities, resolved against the FULL registry before any
            // bench/health filter, drop every other seat sharing one: a benched creator alias must
            // not leave its binary looking distinct on another seat (codex r1/r2 on #893).
            let mut author_ids = author_identities(&excluded, roster);
            if creator_fallback.is_none() {
                author_ids.extend(creator_bins.iter().cloned());
            }
            let creator_ids = CreatorIds::of(&creators, &creator_bins, roster);
            let mut run_x = without_author_binaries(&eligible_run, &excluded, &author_ids);
            let registry = roster;
            let mut roster = run_x.as_slice();
            let criterion = if let Some(rubric) = report_rubric.filter(|_| report_judge) {
                let local = (input.unit.phase_id() == Some("fidelity")
                    && input.prior_outputs.iter().any(|block| {
                        block.label == crate::qe_acceptance::release_record::LOCAL_FIDELITY_LABEL
                    }))
                .then(|| {
                    crate::qe_acceptance::release_record::local_fidelity_instructions(
                        input.unit.instructions.as_deref(),
                    )
                });
                crate::rubric::judge_criterion(
                    local.as_deref().or(input.unit.instructions.as_deref()),
                    rubric,
                )
            } else {
                crate::validator::default_judge_criterion(&input.unit)
            };
            // (DES-STANDIN-001 §3.2 judge row, coord F1 on #1854) The default judge takes the
            // consented stand-in at the same points the pinned judge does: once no real judge is
            // left (every rung above was tried), never in place of one.
            let stand_in_verdict = || stand_in_judge_on(&criterion);
            if let Some(b) = benched_judge_unavailable(
                "default judge",
                &excluded,
                roster,
                &unbenched_run,
                benched,
                fallback.bench,
            ) {
                // (operator ruling 2026-10-14) As on the pinned path: a distinct fallback seat
                // judges in place of the benched preferred judges; with none, the hold stands.
                let parties = fallback_parties(&excluded, fallback.work_authors);
                let fb = match fallback_ids(&author_ids).and_then(|ids| {
                    fallback_candidates(
                        fallback.pool,
                        fallback.registry,
                        &parties,
                        &ids,
                        benched,
                        &[],
                    )
                }) {
                    Some(candidates) => fallback_judge(
                        "default judge",
                        &criterion,
                        work_for_agent,
                        &parties,
                        &candidates,
                        b.lost_keys.clone(),
                        benched_preferred_reason(&b.lost_keys, fallback.bench),
                        &**runner,
                        &note_refusals,
                        emit_delta,
                        Some(&asking),
                    ),
                    None => FallbackJudge::NoCandidate,
                };
                // Every real judge lost and no fallback seat answered: the consented stand-in
                // judges instead of the hold, as on the pinned path.
                let stood = if matches!(fb, FallbackJudge::Answered(_)) {
                    None
                } else {
                    stand_in_verdict()
                };
                Some(stood.unwrap_or_else(|| {
                    held_with_fallback_failures("default judge", b.held, b.lost, fb)
                }))
            } else if crate::validator::distinct_judge_available(&excluded, roster) {
                eprintln!(
                    "wicked-core: unit {} requires a judge with no pinned validator — \
                     convening the default judge (evaluator ≠ creator '{work_author}') \
                     (F-7R2-005)",
                    input.unit.ord
                );
                let (mut verdict, mut refused) =
                    with_floor_heartbeat(emit_delta, JUDGE_NOTE, FLOOR_HEARTBEAT_EVERY, || {
                        // (core#1057, DES-TEAMING-002 T0) Only pinned judges use the exec bus.
                        crate::validator::agent_validate_with_decision(
                            &criterion,
                            work_for_agent,
                            &excluded,
                            roster,
                            &**runner,
                            Some(&asking),
                        )
                    });
                // As on the pinned path, a cold provider observation can undo only the
                // monitor widening, through one retry of the same rotation.
                let monitor_retry = monitor_retry_excluded(&excluded, &without_monitors, &creators);
                if verdict
                    .as_ref()
                    .is_err_and(|e| e.is::<crate::validator::NoIndependentJudge>())
                    && monitor_fallback.is_none()
                    && monitor_retry != excluded
                {
                    excluded = monitor_retry;
                    monitor_fallback =
                        exclude_monitors(&mut excluded, &team_monitors, &creators, |_| false);
                    author_ids = author_identities(&excluded, registry);
                    author_ids.extend(creator_bins.iter().cloned());
                    run_x = without_author_binaries(&eligible_run, &excluded, &author_ids);
                    roster = run_x.as_slice();
                    let (retried, refusals) =
                        with_floor_heartbeat(emit_delta, JUDGE_NOTE, FLOOR_HEARTBEAT_EVERY, || {
                            crate::validator::agent_validate_with_decision(
                                &criterion,
                                work_for_agent,
                                &excluded,
                                roster,
                                &**runner,
                                Some(&asking),
                            )
                        });
                    verdict = retried;
                    refused.extend(refusals);
                }
                note_refusals(&refused);
                Some(match verdict {
                    Ok((av, decision)) => {
                        let seat = av.judge_cli.clone();
                        let av = disclose_creator_judge(
                            av,
                            seat,
                            creator_fallback.as_deref(),
                            &creator_ids,
                            emit_delta,
                        );
                        (av, Some(decision))
                    }
                    // (core#954, codex r1) A creator that answered without a verdict is disclosed too.
                    Err(e)
                        if creator_fallback.is_some()
                            && e.downcast_ref::<crate::validator::JudgeNoVerdict>()
                                .is_some() =>
                    {
                        let seat = e
                            .downcast_ref::<crate::validator::JudgeNoVerdict>()
                            .map(|nv| nv.seat.clone());
                        let av = disclose_creator_judge(
                            crate::validator::AgentVerdict::from_judge_error("default judge", e),
                            seat,
                            creator_fallback.as_deref(),
                            &creator_ids,
                            emit_delta,
                        );
                        (av, None)
                    }
                    Err(e) => {
                        let v = judge_error_or_fallback(
                            "default judge",
                            e,
                            &refused,
                            &criterion,
                            work_for_agent,
                            &fallback_parties(&excluded, fallback.work_authors),
                            fallback_ids(&author_ids),
                            roster,
                            benched,
                            fallback,
                            &**runner,
                            &note_refusals,
                            emit_delta,
                            Some(&asking),
                        );
                        // As on the pinned path: every real judge failed as a seat and no
                        // fallback answered, so the consented stand-in judges. A verdict-less
                        // answer stays the human's.
                        let lost = v.0.judge_cli.is_none()
                            && v.0
                                .seat_failure
                                .as_deref()
                                .is_some_and(|f| !f.contains(crate::validator::JUDGE_NO_VERDICT));
                        if lost {
                            stand_in_verdict().unwrap_or(v)
                        } else {
                            v
                        }
                    }
                })
            } else if let Some(v) = stand_in_verdict() {
                // (DES-STANDIN-001 §3.6) No distinct judge, on a run that consented: the stand-in
                // the actor offered judges instead of a skip.
                Some(v)
            } else {
                let creator_id = crate::validator::excluded_identity(work_author, roster);
                let seat_outcomes: Vec<String> = roster
                    .iter()
                    .map(|c| {
                        let id = crate::validator::seat_identity(c);
                        let outcome = if id == creator_id {
                            "excluded (creator)".to_string()
                        } else if c.headless_invocation.trim().is_empty() {
                            "unusable (empty invocation)".to_string()
                        } else {
                            format!("excluded (same identity as {})", id)
                        };
                        format!("{}: {}", c.key, outcome)
                    })
                    .collect();
                let why = format!(
                    "no eligible judge seat distinct from creator '{work_author}'{monitors_note} \
                     (seats: {}; benched: {})",
                    if seat_outcomes.is_empty() {
                        "none".to_string()
                    } else {
                        seat_outcomes.join(", ")
                    },
                    if benched.is_empty() {
                        "none".to_string()
                    } else {
                        benched.join(", ")
                    }
                );
                eprintln!(
                    "wicked-core: unit {} changed the worktree tree but {why} — no judge convened; \
                     the gate will say UNGATED unless the repo checks floor gates it (F-7R2-005)",
                    input.unit.ord
                );
                judge_skipped = Some(why);
                None
            }
        } else {
            None
        }
    } else {
        None
    };
    let (agent_verdict, judge_decision) = match agent_verdict {
        Some((v, decision)) => (Some(v), decision),
        None => (None, None),
    };
    let agent_verdict = agent_verdict.map(|av| {
        disclose_monitor_judge(
            av,
            monitor_fallback.as_deref(),
            &team_monitors,
            roster,
            emit_delta,
        )
    });
    // (crew#972 decision 2) After a re-admission the search took an approval only from a judge
    // observed, fully, calling another provider than the work's history; a denial stands
    // unverified. Disclosed either way.
    let agent_verdict = agent_verdict.map(|av| {
        let verified = av.pass;
        disclose_validator_author_judge(av, validator_fallback.as_deref(), verified, emit_delta)
    });
    // F-039 REPO CHECKS FLOOR ([`FloorPlan`]). A floor on a clean checkout started right after the
    // seat's turn (`early_floor`) and is joined here; a floor in the live worktree runs here, LAST
    // (slowest, and its build artifacts must not colour the guard's comparison or the judge's
    // evidence above), as it always has.
    let early_floor = early_floor.map(|(started, h)| {
        // Still running once the judge is done: the unit's live note says so, not the judge's
        // (xreview on #1224) — in the floor's own form, so studio reads it as the floor.
        if let (false, Some(plan)) = (h.is_finished(), floor_plan.as_ref()) {
            engine_note(
                emit_delta,
                &format!(
                    "{} — {} min",
                    plan.label(),
                    started.elapsed().as_secs() / 60
                ),
            );
        }
        h.join()
    });
    let repo_checks = match early_floor {
        Some(Ok(FloorRun::Done(report))) => Some(*report),
        Some(Err(panic)) => std::panic::resume_unwind(panic),
        // The clean checkout could not be made: the creator floor runs in the live worktree, now.
        Some(Ok(FloorRun::LiveWorktree)) => floor_plan.as_ref().map(|p| floor_live(p, emit_delta)),
        None => floor_plan
            .as_ref()
            .map(|plan| match run_floor_plan(plan, emit_delta, true) {
                FloorRun::Done(report) => *report,
                FloorRun::LiveWorktree => floor_live(plan, emit_delta),
            }),
    };
    // (DES-RULE-CHECK-001 S2) The review step's steering-rule check: every rule in force gets a
    // verdict from a seat distinct from the work's creators. Before the guard's final comparison,
    // so a tree changed while the rules were judged is caught like any other mutation.
    let rule_check = if rule_check_applies(input, &output) {
        run_rule_check_with(
            input,
            &creators,
            if creators.is_empty() {
                Some(&[][..])
            } else {
                fallback.author_binaries
            },
            &eligible_run,
            roster,
            repo_checks.as_ref(),
            &**runner,
            emit_delta,
            Some(Settle {
                reviewer_output: &output.output,
                council: fallback.rule_council,
                council_pool: &eligible_run,
            }),
            stop.clone(),
            fallback.stand_in_judge.and_then(|j| j.offer.as_ref()),
            None,
        )
    } else {
        None
    };
    // F-036 WORKTREE GUARD, the FINAL comparison — the last thing this thread does before the
    // result is posted to the gate fold. Everything the phase owned has run and been quiesced by
    // now (the seat's process group is killed when it exits; each check's group likewise), so
    // this is the tree the gate is actually judging. The first look above only decided whether
    // the checks were worth running; the fold sees THIS.
    // Taken for EVERY status (Copilot on #433): a guarded seat that writes to the tree and then
    // exits failed/cancelled/timed-out never reaches the gate, but a human's Approve on ITS
    // failure clears the baseline and re-dispatches — against the leftover edit, unless it is
    // undone here. The fold reads the outcome only for a unit that folded Ok (below).
    let mut worktree_guard =
        crate::worktree_guard::outcome_for_unit(&input.unit, input.workdir.as_deref());
    // core#431 (F-3R2-010): a DENYING mutation is undone HERE, on the worker thread, before the
    // result reaches the gate — the engine runs the remedy its denial used to print for the
    // operator (`git read-tree --reset -u <before.tree>`), so the retry a human approves runs
    // against the creator's verified tree and never silently adopts the evaluator's edit. The
    // outcome carries `restored`/`restore_error`; the fold emits `worktreeRestored` and words
    // the denial accordingly. A failed restore is disclosed, never assumed.
    if let (Some(crate::worktree_guard::WorktreeGuardOutcome::Mutated(m)), Some(wd)) =
        (worktree_guard.as_mut(), input.workdir.as_deref())
    {
        if m.denies() {
            // F-433-008: the discarded edit is PINNED before the restore so it is never
            // gc-pruned — the #432 suggestion lane can read it back.
            let suggestion_ref = format!(
                "refs/wicked/suggestions/{}/{}/{}",
                crate::repo::sanitize_worktree_id(&input.run_id),
                input.unit.ord,
                input.attempt
            );
            match crate::worktree_guard::restore_creator_tree(wd, m, Some(&suggestion_ref)) {
                Ok(()) => eprintln!(
                    "wicked-core: unit {} (phase `{}`, executes_code:false) changed the tree it \
                     was reviewing — the evaluator's edit was discarded and the creator's tree {} \
                     restored in {} (F-036 / core#431)",
                    input.unit.ord,
                    input.unit.phase_id().unwrap_or("?"),
                    &m.before.tree[..m.before.tree.len().min(10)],
                    wd.display()
                ),
                Err(e) => eprintln!(
                    "wicked-core: unit {} changed the tree it was reviewing and the engine could \
                     NOT restore the creator's tree in {}: {e} — the denial keeps the manual \
                     remedy (core#431)",
                    input.unit.ord,
                    wd.display()
                ),
            }
        }
    }
    // (core#1024 follow-up) SEAT-SECRET GUARD — the unit's settled diff (everything it added since
    // its dispatch baseline: content, names, commit messages) must not carry a credential the
    // platform put into a seat. A match, or a scan that could not complete, FAILS the unit with a
    // reason naming the place and the credential's kind, never its value. Nothing to look for (no
    // seat was handed one by this process) = no scan.
    let mut output = output;
    if let (Some(wd), Some(baseline)) = (
        input.workdir.as_deref(),
        input.unit.worktree_baseline.as_ref(),
    ) {
        let refusal = match crate::seat_secret_guard::unit_leak(wd, baseline) {
            Ok(None) => None,
            Ok(Some(leak)) => {
                eprintln!(
                    "wicked-core: unit {} failed — {} (the value is not logged)",
                    input.unit.ord,
                    leak.describe()
                );
                Some(crate::seat_secret_guard::unit_refusal(
                    input.unit.ord,
                    &leak,
                ))
            }
            Err(why) => Some(format!(
                "{} — unit {} could not be checked for a credential the platform put into its seat \
                 ({why}); the unit failed so unchecked work is not carried on. Retry it.",
                crate::seat_secret_guard::SEAT_CREDENTIAL_MARKER,
                input.unit.ord
            )),
        };
        output = with_credential_refusal(&input.unit, output, refusal);
    }
    // A unit that did not fold Ok fails on its own account and never reaches the gate this
    // evidence feeds — the outcome was taken (and any mutation undone) above; hand the fold
    // exactly what it used to see.
    if output.status != StepStatus::Ok {
        worktree_guard = None;
    }
    // (core#431, F-433-001) The tree the checks CERTIFIED: only when they ran and passed AND
    // the guard's final comparison says the tree is exactly what the seat left (Clean) — so the
    // after-snapshot, taken after the checks, is the tree the checks ran on.
    let verified_tree = match (&repo_checks, &worktree_guard) {
        (Some(report), Some(crate::worktree_guard::WorktreeGuardOutcome::Clean { after, .. }))
            if report.passed =>
        {
            Some(after.tree.clone())
        }
        _ => None,
    };
    let judge_refusals = judge_refusals.into_inner();
    // The pre-F-7R3-001 carrier keeps its meaning — authentication refusals only.
    let judge_auth_refusals: Vec<String> = judge_refusals
        .iter()
        .filter(|r| r.reason == wicked_council::types::SeatFailureReason::NotLoggedIn.as_str())
        .map(|r| r.seat.clone())
        .collect();
    let evidence = crate::workflow::UnitEvidence {
        write_set: None,
        observed_providers: work_observed.known().map(<[String]>::to_vec),
        observed_model,
        worktree_guard,
        repo_checks,
        verified_tree,
        // Only the deliver (tool) unit advances the run's base (core#2124), never an agent unit.
        delivered_base: None,
        delivered_tree: None,
        tree_changed,
        judge_skipped,
        judge_auth_refusals,
        judge_refusals,
        team: team_snapshot,
        qe_review,
        bench_reprobes,
        rule_check,
        // An agent unit is never a demo Tool.
        demo_take: None,
        editor_conformance: None,
        draft_render: None,
        // Read by `run_unit_and_judge_on_with_decision`, after every way out of this function.
        worktree_clean: None,
        tree_after_failure: None,
        phase_scope: None,
        pinned_validator: None,
        creator_paths: None,
        published: None,
        delivery_bypass: None,
        stale_delivery_opening: None,
        fold_handoff: None,
    };
    (output, agent_verdict, evidence, judge_decision)
}

// ── The actor-thread publish seam (thread-local — dispatch_unit consults it) ─────────────────────────

thread_local! {
    /// The actor thread's bus publisher when exec-mediation is ON. `dispatch_unit` (which only ever runs
    /// on the actor thread) reads this: `Some` ⇒ publish `task.dispatched`; `None` (the default) ⇒ spawn
    /// the in-process worker as before. A thread-local is the clean way to make the mode available deep in
    /// the actor's private call tree WITHOUT threading a parameter through `launch_run_inner` /
    /// `advance_or_pause` / `confirm_gate` (whose signatures campaign.rs depends on — out of scope).
    static EXEC_PUBLISHER: RefCell<Option<BusDb>> = const { RefCell::new(None) };
}

/// Arm exec-mediation on the CURRENT (actor) thread with the bus handle a bus thread already opened
/// (DES-TEAMING-002 T0: the actor never opens the bus). The handle is the process-wide shared one, so
/// arming adds no connection.
pub(crate) fn arm_exec_publisher(db: BusDb) {
    EXEC_PUBLISHER.with(|cell| *cell.borrow_mut() = Some(db));
}

/// The actor's publish budget (finding #8): the `task.dispatched` INSERT runs on the single-writer
/// actor thread, so it waits at most this long for the shared connection and for SQLite's busy
/// handler; past it, `try_publish_dispatched` falls back to the in-process worker.
const PUBLISH_BUDGET: Duration = Duration::from_millis(250);

/// Disarm exec-mediation on the current thread (actor loop exit).
pub(crate) fn disarm_exec_publisher() {
    EXEC_PUBLISHER.with(|cell| *cell.borrow_mut() = None);
}

/// The bus exec mediation is armed over on THIS thread (the actor), if any — handed to the
/// in-process worker's judge when a publish falls back in-process.
pub(crate) fn armed_exec_bus() -> Option<String> {
    EXEC_PUBLISHER.with(|cell| cell.borrow().as_ref().map(|db| db.path().to_string()))
}

/// Whether exec-mediation is armed on THIS thread (the actor). `dispatch_unit` branches on this.
pub(crate) fn is_exec_enabled() -> bool {
    EXEC_PUBLISHER.with(|cell| cell.borrow().is_some())
}

/// Publish `task.dispatched` for one unit (the reducer's publish, on the actor thread). A bounded local
/// INSERT (see the module actor-safety note). Idempotent by the `(run, unit, attempt)` key so a re-issued
/// dispatch dedups. Returns `true` if published (exec mode armed), `false` if the in-process path should
/// run instead. A publish error is surfaced as `false` so the run still makes progress in-process rather
/// than wedging with no worker.
pub(crate) fn try_publish_dispatched(
    input: &StepInput,
    agent_review_target: Option<&str>,
    is_acp: bool,
) -> bool {
    EXEC_PUBLISHER.with(|cell| {
        let guard = cell.borrow();
        let Some(db) = guard.as_ref() else {
            return false;
        };
        // #7: blank the approved validator's shell SCRIPT before the unit is serialized onto the bus.
        let (unit, validator_pin) = strip_validator_script(&input.unit);
        let task = DispatchedTask {
            run_id: input.run_id.clone(),
            unit_ix: input.unit_ix,
            attempt: input.attempt,
            workflow_id: input.workflow_id.clone(),
            entity_mode: input.entity_mode,
            workdir: input
                .workdir
                .as_ref()
                .map(|p| p.to_string_lossy().to_string()),
            unit,
            agent_review_target: agent_review_target.map(|s| s.to_string()),
            cli: input.unit.assigned_cli.clone(),
            validator_pin,
            governance: input.governance.clone(),
            prior_outputs: input
                .prior_outputs
                .iter()
                .map(|p| PriorOutputWire {
                    label: p.label.clone(),
                    output: p.output.clone(),
                })
                .collect(),
            process_gen: input.process_gen,
            launch_seq: input.launch_seq,
            is_acp,
            required_skills: input.required_skills.clone(),
            base_commit: input.base_commit.clone(),
        };
        let payload = match serde_json::to_value(&task) {
            Ok(v) => v,
            Err(e) => {
                eprintln!(
                    "wicked-core: exec-mediation could not serialize task.dispatched for {}#{}: {e}; \
                     falling back to in-process dispatch",
                    input.run_id, input.unit_ix
                );
                return false;
            }
        };
        let key = task_key(
            TASK_DISPATCHED,
            &input.run_id,
            input.unit_ix,
            input.attempt,
            input.process_gen,
            input.launch_seq,
        );
        let ev = BusEmit::new(TASK_DISPATCHED, CORE_DOMAIN, "core.task", payload).with_key(key);
        match db.emit_bounded(&ev, PUBLISH_BUDGET) {
            Ok(Some(_)) => true,
            Ok(None) => {
                eprintln!(
                    "wicked-core: exec-mediation bus handle busy past {PUBLISH_BUDGET:?} for {}#{}; \
                     falling back to in-process dispatch",
                    input.run_id, input.unit_ix
                );
                false
            }
            Err(e) => {
                eprintln!(
                    "wicked-core: exec-mediation failed to publish task.dispatched for {}#{}: {e}; \
                     falling back to in-process dispatch",
                    input.run_id, input.unit_ix
                );
                false
            }
        }
    })
}

// ── The cli-runner SUBSCRIBER (off-actor: consumes task.dispatched → runs work → publishes task.completed) ─

// ── Durable-cursor consumer identities + atomic init (findings #1, #4, #5) ───────────────────────────

/// Legacy durable-cursor key (pre-DES-002). Retained for reference only — new consumers use
/// gen-scoped names: `"cli-runner-{actor_process_gen}"` and `"cli-runner-completed-{actor_process_gen}"`.
#[allow(dead_code)]
const CONSUMER_CLI_RUNNER_LEGACY: &str = "wicked-core.cli-runner";
/// Legacy durable-cursor key (pre-DES-002).
#[allow(dead_code)]
const CONSUMER_TASK_COMPLETED_LEGACY: &str = "wicked-core.task-completed";

/// Stable-key prefix stored in `core_exec_meta` to identify this Core instance across restarts.
/// Full key: `"{PREFIX}{workspace_id}"`.
const CORE_STABLE_ID_KEY_PREFIX: &str = "wicked-core-instance-stable-id-";

/// Derive the `cli-runner` consumer name for a given actor generation UUID.
fn consumer_name(gen: uuid::Uuid) -> String {
    format!("cli-runner-{gen}")
}

/// Derive the `task.completed` consumer name for a given actor generation UUID.
fn completed_consumer_name(gen: uuid::Uuid) -> String {
    format!("cli-runner-completed-{gen}")
}

/// Extract the generation UUID from a consumer name produced by `consumer_name(gen)`.
/// Returns `None` if the name does not have the expected prefix or UUID is invalid.
fn gen_from_consumer_name(name: &str) -> Option<uuid::Uuid> {
    name.strip_prefix("cli-runner-")
        .and_then(|u| uuid::Uuid::parse_str(u).ok())
}

/// Resolve a consumer's START floor: its DURABLE cursor if one exists (RESUME across a crash/restart —
/// the LOST-ON-CRASH fix), else the bus tail on a true first run (start at latest, never replay
/// history). `None` ⇒ the cursor row could not be read AND the tail could not be snapshotted → the
/// caller must NOT arm exec-mediation (refuse to replay from 0), leaving the in-process path.
fn resume_floor(db: &BusDb, consumer: &str) -> Option<i64> {
    match db.load_cursor(consumer) {
        Ok(Some(floor)) => Some(floor), // resume from the persisted cursor
        Ok(None) => db.tail_event_id().ok(), // true first run → start at the tail (no replay)
        Err(_) => None,                 // cursor unreadable → disable (don't replay from 0)
    }
}

/// Persist a consumer's durable cursor, logging (never failing the loop) on a write error. The floor and
/// the persisted cursor must advance TOGETHER so a restart resumes exactly where the consumer left off.
fn persist_cursor(db: &BusDb, consumer: &str, id: i64) {
    if let Err(e) = db.save_cursor(consumer, id) {
        eprintln!("wicked-core: {consumer} could not persist cursor at {id}: {e}");
    }
}

/// Both exec-mediation consumers, each with the bus handle and a RESOLVED start floor — built on a bus
/// thread (never the actor, DES-TEAMING-002 T0) BEFORE the publisher is armed (the ATOMIC-ARM invariant, finding #4). Owning the open
/// connections here (rather than opening lazily inside each spawned thread) is what makes "both consumers
/// can initialize" a fact the caller checks before arming: if either can't open its bus db or resolve its
/// cursor, [`init_exec_consumers`] returns `None` and the caller leaves exec-mediation OFF, so a
/// `task.dispatched` is never published with no runner to consume it.
pub(crate) struct ExecConsumers {
    cli_runner_db: BusDb,
    cli_runner_floor: i64,
    completed_db: BusDb,
    completed_floor: i64,
    /// Per-process consumer name for the `task.dispatched` cursor (DES-002 startup reclamation).
    /// Format: `"cli-runner-{actor_process_gen}"`.
    consumer_name: String,
    /// Per-process consumer name for the `task.completed` cursor.
    /// Format: `"cli-runner-completed-{actor_process_gen}"`.
    completed_consumer_name: String,
    /// Generation UUID of the predecessor consumer (from startup reclamation). `Some` when a
    /// prior process left cursor rows that were migrated; `None` on first boot or clean shutdown.
    predecessor_gen: Option<uuid::Uuid>,
}

/// Perform startup cursor reclamation for a Core instance (DES-002 mechanism B):
///  1. Look up any predecessor cursor names stored under the stable owner key.
///  2. Migrate cursor positions from old names → new names (BEFORE deleting old rows).
///  3. Delete old cursor rows (BEFORE calling `set_stable`).
///  4. Set stable to the new consumer name.
///
/// Returns `Some(predecessor_gen)` on success (where `predecessor_gen` is `None` when no predecessor
/// existed and `Some(gen)` when one was migrated). Returns `None` on any bus DB error (fail closed —
/// a DB error is treated as "cannot safely reclaim"; exec-mediation is disabled by the caller).
///
/// **Ordering invariant (T7-e)**: migrate first, delete second, set_stable third. Inverting any step
/// causes either data loss (delete without migrate) or perpetual "no predecessor" ghost (set_stable
/// before get_stable returns the new name to itself).
pub(crate) fn reclaim_predecessor_cursors(
    db: &BusDb,
    workspace_id: &str,
    new_consumer: &str,
    new_completed: &str,
) -> Option<Option<uuid::Uuid>> {
    // Step 1: look up (or create) the stable Core-instance ID. This ID MUST survive restarts —
    // using the same key each time is what lets the new process find the predecessor's cursor names.
    let stable_key = format!("{CORE_STABLE_ID_KEY_PREFIX}{workspace_id}");
    let core_stable_id = match db.get_stable(&stable_key) {
        Ok(Some(id)) => id,
        Ok(None) => {
            let new_id = uuid::Uuid::new_v4().to_string();
            if let Err(e) = db.set_stable(&stable_key, &new_id) {
                eprintln!("wicked-core: reclamation could not create core stable id: {e}");
                return None;
            }
            new_id
        }
        Err(e) => {
            eprintln!("wicked-core: reclamation failed to read core stable id: {e}");
            return None;
        }
    };

    // Step 2: look up the predecessor consumer name.
    let owner_key = format!("cli-runner-cursor-owner-{core_stable_id}");
    let old_consumer_opt: Option<String> = match db.get_stable(&owner_key) {
        Ok(v) => v.filter(|c| c.as_str() != new_consumer),
        Err(e) => {
            eprintln!("wicked-core: reclamation failed to read cursor owner: {e}");
            return None;
        }
    };

    // Derive predecessor_gen BEFORE consuming old_consumer_opt below.
    let predecessor_gen: Option<uuid::Uuid> =
        old_consumer_opt.as_deref().and_then(gen_from_consumer_name);

    // Step 3: migrate + delete (ordering is critical — T7-e).
    if let Some(ref old_consumer) = old_consumer_opt {
        // Reconstruct the completed consumer name from the old consumer name.
        let old_uuid = old_consumer.strip_prefix("cli-runner-").unwrap_or("");
        let old_completed = format!("cli-runner-completed-{old_uuid}");

        // MIGRATE cursor positions FIRST.
        match db.load_cursor(old_consumer) {
            Ok(Some(pos)) => {
                if let Err(e) = db.save_cursor(new_consumer, pos) {
                    eprintln!("wicked-core: reclamation could not migrate dispatch cursor: {e}");
                    return None;
                }
            }
            Ok(None) => {}
            Err(e) => {
                eprintln!(
                    "wicked-core: reclamation could not read predecessor dispatch cursor: {e}"
                );
                return None;
            }
        }
        match db.load_cursor(&old_completed) {
            Ok(Some(pos)) => {
                if let Err(e) = db.save_cursor(new_completed, pos) {
                    eprintln!("wicked-core: reclamation could not migrate completed cursor: {e}");
                    return None;
                }
            }
            Ok(None) => {}
            Err(e) => {
                eprintln!(
                    "wicked-core: reclamation could not read predecessor completed cursor: {e}"
                );
                return None;
            }
        }
        // DELETE old rows AFTER migration, BEFORE set_stable.
        if let Err(e) = db.delete_cursor(old_consumer) {
            eprintln!("wicked-core: reclamation could not delete predecessor dispatch cursor: {e}");
            return None;
        }
        if let Err(e) = db.delete_cursor(&old_completed) {
            eprintln!(
                "wicked-core: reclamation could not delete predecessor completed cursor: {e}"
            );
            return None;
        }
    }

    // Step 4: set_stable LAST.
    if let Err(e) = db.set_stable(&owner_key, new_consumer) {
        eprintln!("wicked-core: reclamation could not update cursor owner: {e}");
        return None;
    }

    Some(predecessor_gen)
}

/// Initialize BOTH consumers against `bus_db_path` (finding #4 — atomicity). Returns `None` if EITHER
/// consumer cannot open the bus db or resolve its durable cursor; the caller then does NOT arm the
/// publisher (the in-process path stands). Runs on a bus thread, never the actor (DES-TEAMING-002 T0);
/// both consumers hold clones of the ONE process-wide bus handle ([`BusDb::shared`]), MOVED into the
/// consumer threads by [`spawn_exec_consumers`], so a successful init here == a working bus handle in
/// the thread — no second-open race that could leave the publisher armed with a dead consumer.
///
/// `workspace_id` uniquely identifies this Core instance (used as the stable-key scope so different
/// Core actors sharing one bus db don't collide). `actor_process_gen` is the UUID generated once per
/// `actor::run` invocation; it becomes the suffix of the per-process consumer names.
pub(crate) fn init_exec_consumers(
    bus_db_path: &str,
    workspace_id: &str,
    actor_process_gen: uuid::Uuid,
) -> Option<ExecConsumers> {
    let c_name = consumer_name(actor_process_gen);
    let cc_name = completed_consumer_name(actor_process_gen);

    let cli_runner_db = BusDb::shared(bus_db_path)
        .map_err(|e| eprintln!("wicked-core: cli-runner cannot open bus db {bus_db_path}: {e}"))
        .ok()?;

    // Startup reclamation (DES-002 mechanism B) — migrate predecessor cursor rows.
    // Returns None on DB error (fail closed — exec-mediation stays OFF).
    // Returns Some(None) on first boot / clean shutdown predecessor.
    // Returns Some(Some(gen)) when a crashed predecessor's cursors were migrated.
    let predecessor_gen: Option<uuid::Uuid> =
        reclaim_predecessor_cursors(&cli_runner_db, workspace_id, &c_name, &cc_name)?;

    let cli_runner_floor = resume_floor(&cli_runner_db, &c_name)?;
    let completed_db = BusDb::shared(bus_db_path)
        .map_err(|e| {
            eprintln!("wicked-core: task.completed poller cannot open bus db {bus_db_path}: {e}")
        })
        .ok()?;
    let completed_floor = resume_floor(&completed_db, &cc_name)?;
    Some(ExecConsumers {
        cli_runner_db,
        cli_runner_floor,
        completed_db,
        completed_floor,
        consumer_name: c_name,
        completed_consumer_name: cc_name,
        predecessor_gen,
    })
}

/// Spawn both off-actor consumer threads from a pre-initialized [`ExecConsumers`]. Called ONLY after the
/// publisher is armed, so arm+consumers land together (finding #4).
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_exec_consumers(
    consumers: ExecConsumers,
    runner: Arc<dyn StepRunner>,
    tx: Sender<Command>,
    lifecycle_maps: Option<Arc<std::sync::Mutex<ElicitationMaps>>>,
    actor_process_gen: uuid::Uuid,
    poll_interval: Duration,
    stop: Arc<AtomicBool>,
    team: Option<crate::team::runner::TeamRunner>,
) -> Vec<JoinHandle<()>> {
    let ExecConsumers {
        cli_runner_db,
        cli_runner_floor,
        completed_db,
        completed_floor,
        consumer_name,
        completed_consumer_name,
        predecessor_gen,
    } = consumers;
    vec![
        run_cli_runner(
            cli_runner_db,
            cli_runner_floor,
            runner,
            tx.clone(),
            lifecycle_maps,
            actor_process_gen,
            predecessor_gen,
            consumer_name,
            completed_consumer_name.clone(),
            poll_interval,
            stop.clone(),
            team,
        ),
        run_task_completed_poller(
            completed_db,
            completed_floor,
            completed_consumer_name,
            tx,
            actor_process_gen,
            predecessor_gen,
            poll_interval,
            stop,
        ),
    ]
}

/// Bounded-join then DETACH an exec consumer thread at shutdown (finding #5). The `cli-runner` may be
/// mid-CLI (an unbounded subprocess) when `stop` is set — the flag is only observed at poll boundaries,
/// so a straight `join()` would block shutdown (and the actor's store release) for the CLI's full
/// duration, unlike the detached in-process worker. We wait up to `timeout` for a clean exit, then detach
/// (drop the handle) and rely on the stop flag + process exit. The consumer holds NO store handle, so
/// detaching is store-safe.
pub(crate) fn join_bounded(handle: JoinHandle<()>, timeout: Duration) {
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = handle.join();
        let _ = done_tx.send(());
    });
    let _ = done_rx.recv_timeout(timeout);
}

// ── The cli-runner SUBSCRIBER (off-actor: consumes task.dispatched → runs work → publishes task.completed) ─

/// Sleep `interval` in short slices, honoring `stop` promptly (shared cancellable-wait helper).
fn cancellable_sleep(stop: &Arc<AtomicBool>, interval: Duration) {
    let slice = Duration::from_millis(50);
    let mut slept = Duration::ZERO;
    while slept < interval && !stop.load(Ordering::SeqCst) {
        std::thread::sleep(slice);
        slept += slice;
    }
}

/// The `cli-runner` subscriber loop (own bus connection MOVED in, no store handle): poll
/// `wicked.task.dispatched` from `floor_init`, run each unit's work via the SAME `runner`, publish
/// `wicked.task.completed`, and PERSIST the durable cursor after each handled event so a restart RESUMES
/// here instead of re-snapshotting to the tail (the LOST-ON-CRASH fix, #1). Idempotent: an in-process
/// dedup set skips a `(run, unit, attempt, process_gen, launch_seq)` already completed, and the
/// completed event's deterministic key dedups across restarts. At-least-once: the floor advances (and
/// the cursor persists) only after a successful publish, so a transient publish fault re-attempts rather
/// than dropping the task.
///
/// **DES-002 bus consumer logic (T7)**:
///  - Foreign tasks (`process_gen` != `actor_process_gen`): advance cursor and skip.
///  - Predecessor tasks (`process_gen` == `predecessor_gen`): check `find_completed` for a real result;
///    if found apply it (with ack-gated cursor advance); else emit synthetic `ElicitationFailed` + ack.
///  - Own tasks: check epoch activation via `try_next_epoch_bus`; on degraded mode (activated but no
///    worker in-flight) emit synthetic `ElicitationFailed` + ack; else run normally.
///
/// LIVE OUTPUT (parity gap #11 closed): `actor_tx` is a clone of the actor's `self_tx`. The unit's
/// incremental output is streamed to the actor's single emit point via `Command::CliOutputDelta` — the
/// SAME write-back the in-process worker uses — so the studio's live pane ticks under exec-mediation
/// with byte-identical streaming. This reaches the actor ONLY over the command channel (no store handle)
/// and works because the `cli-runner` is co-process with the actor (see the module doc's HONEST LIMIT).
#[allow(clippy::too_many_arguments)]
fn run_cli_runner(
    db: BusDb,
    floor_init: i64,
    runner: Arc<dyn StepRunner>,
    actor_tx: Sender<Command>,
    lifecycle_maps: Option<Arc<std::sync::Mutex<ElicitationMaps>>>,
    actor_process_gen: uuid::Uuid,
    predecessor_gen: Option<uuid::Uuid>,
    consumer_name: String,
    completed_consumer_name: String,
    poll_interval: Duration,
    stop: Arc<AtomicBool>,
    team: Option<crate::team::runner::TeamRunner>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut floor = floor_init;
        // The `(run, unit, attempt, process_gen_str, launch_seq)` keys already completed in THIS
        // process — the at-least-once dedup that stops a redelivered dispatch from re-running the CLI.
        let mut done: std::collections::HashSet<String> = std::collections::HashSet::new();

        while !stop.load(Ordering::SeqCst) {
            let events = match db.poll(TASK_DISPATCHED, floor, 100) {
                Ok(evs) => evs,
                Err(e) => {
                    eprintln!("wicked-core: cli-runner poll error: {e}");
                    Vec::new()
                }
            };
            for ev in events {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                let task: DispatchedTask = match serde_json::from_value(ev.payload.clone()) {
                    Ok(t) => t,
                    Err(e) => {
                        // Poison payload — advance past it (retrying can never parse it).
                        eprintln!(
                            "wicked-core: cli-runner dropping unparseable task.dispatched {} ({e})",
                            ev.event_id
                        );
                        floor = ev.event_id;
                        persist_cursor(&db, &consumer_name, floor);
                        continue;
                    }
                };

                // ── DES-002 generation check ────────────────────────────────────────
                // Legacy tasks (no process_gen) are discarded — they predate the bus consumer
                // tracking protocol and have no stale-completion guard.
                let task_gen = match task.process_gen {
                    Some(g) => g,
                    None => {
                        // Pre-DES-002 payload: no generation tracking; skip silently.
                        floor = ev.event_id;
                        persist_cursor(&db, &consumer_name, floor);
                        continue;
                    }
                };

                if task_gen != actor_process_gen {
                    if Some(task_gen) == predecessor_gen {
                        // ── Predecessor path ────────────────────────────────────────
                        // This task was dispatched by the previous process (now dead). Check
                        // find_completed first: the predecessor may have finished the work and
                        // published task.completed before crashing without advancing its cursor.
                        let real_completion = db
                            .find_completed(&completed_consumer_name, &task.run_id, task.launch_seq)
                            .ok()
                            .flatten();

                        if let Some(completion_ev) = real_completion {
                            // Real completion found — apply it and gate cursor advance on ack.
                            let completed: CompletedTask = match serde_json::from_value(
                                completion_ev.payload.clone(),
                            ) {
                                Ok(c) => c,
                                Err(e) => {
                                    eprintln!(
                                            "wicked-core: cli-runner predecessor completion unparseable \
                                             for {}#{}: {e}",
                                            task.run_id, task.unit_ix
                                        );
                                    floor = ev.event_id;
                                    persist_cursor(&db, &consumer_name, floor);
                                    continue;
                                }
                            };
                            let output = StepOutput {
                                run_id: completed.run_id.clone(),
                                unit_ix: completed.unit_ix,
                                attempt: completed.attempt,
                                output: completed.output.clone(),
                                status: status_from_str(&completed.status),
                                usage: completed.usage.clone(),
                                files: completed.files.clone(),
                                tools: completed.tools.clone(),
                                governed: completed.governed,
                            };
                            let judge_decision = completed.observed_decision(Some(&task));
                            let evidence = completed.checked_evidence(Some(&task));
                            let agent_verdict = completed
                                .agent_verdict
                                .map(crate::validator::AgentVerdict::from);
                            let (ack_tx, ack_rx) = std::sync::mpsc::sync_channel::<()>(0);
                            if actor_tx
                                .send(Command::ApplyStepResult {
                                    output,
                                    agent_verdict,
                                    judge_decision,
                                    evidence: Box::new(evidence),
                                    process_gen: task.process_gen,
                                    launch_seq: task.launch_seq,
                                    ack: Some(ack_tx),
                                })
                                .is_ok()
                                && ack_rx.recv().is_ok()
                            {
                                floor = ev.event_id;
                                persist_cursor(&db, &consumer_name, floor);
                                // Also advance the completed cursor past this event.
                                persist_cursor(
                                    &db,
                                    &completed_consumer_name,
                                    completion_ev.event_id,
                                );
                            }
                            continue;
                        }

                        // No real completion found — predecessor is truly dead. Emit synthetic terminal.
                        let failed_output = StepOutput {
                            status: StepStatus::ElicitationFailed,
                            output: String::new(),
                            run_id: task.run_id.clone(),
                            unit_ix: task.unit_ix,
                            attempt: task.attempt,
                            usage: None,
                            files: Vec::new(),
                            tools: Vec::new(),
                            governed: false,
                        };
                        let (ack_tx, ack_rx) = std::sync::mpsc::sync_channel::<()>(0);
                        if actor_tx
                            .send(Command::ApplyStepResult {
                                output: failed_output,
                                agent_verdict: None,
                                judge_decision: None,
                                evidence: Default::default(),
                                process_gen: task.process_gen,
                                launch_seq: task.launch_seq,
                                ack: Some(ack_tx),
                            })
                            .is_ok()
                            && ack_rx.recv().is_ok()
                        {
                            floor = ev.event_id;
                            persist_cursor(&db, &consumer_name, floor);
                        }
                        continue;
                    }

                    // Truly foreign task from a different live actor — advance cursor to unblock.
                    floor = ev.event_id;
                    persist_cursor(&db, &consumer_name, floor);
                    continue;
                }

                // ── Own task (task_gen == actor_process_gen) ────────────────────────

                // Extended dedup key includes process_gen + launch_seq (plan step 8).
                let dedup = {
                    let gen_str = task.process_gen.map(|u| u.to_string()).unwrap_or_default();
                    deterministic_key(&[
                        "done",
                        &task.run_id,
                        &task.unit_ix.to_string(),
                        &task.attempt.to_string(),
                        &gen_str,
                        &task.launch_seq.to_string(),
                    ])
                };
                if done.contains(&dedup) {
                    floor = ev.event_id; // already handled — advance past the redelivery
                    persist_cursor(&db, &consumer_name, floor);
                    continue;
                }

                // ── Epoch activation via try_next_epoch_bus ─────────────────────────
                // Check has_activated_seq / is_bus_worker_in_flight BEFORE calling try_next_epoch_bus
                // to detect the degraded scenario.
                let elicitation_epoch = if let Some(ref maps_arc) = lifecycle_maps {
                    let mut maps = maps_arc.lock().unwrap_or_else(|p| p.into_inner());

                    if maps.has_activated_seq(&task.run_id, task.launch_seq) {
                        if maps.is_bus_worker_in_flight(&task.run_id, task.launch_seq) {
                            // Worker still running — re-poll next interval without advancing cursor.
                            drop(maps);
                            continue;
                        }
                        // Degraded mode: task was activated but worker is gone (crash recovery).
                        drop(maps);
                        let failed_output = StepOutput {
                            status: StepStatus::ElicitationFailed,
                            output: String::new(),
                            run_id: task.run_id.clone(),
                            unit_ix: task.unit_ix,
                            attempt: task.attempt,
                            usage: None,
                            files: Vec::new(),
                            tools: Vec::new(),
                            governed: false,
                        };
                        let (ack_tx, ack_rx) = std::sync::mpsc::sync_channel::<()>(0);
                        if actor_tx
                            .send(Command::ApplyStepResult {
                                output: failed_output,
                                agent_verdict: None,
                                judge_decision: None,
                                evidence: Default::default(),
                                process_gen: task.process_gen,
                                launch_seq: task.launch_seq,
                                ack: Some(ack_tx),
                            })
                            .is_ok()
                            && ack_rx.recv().is_ok()
                        {
                            floor = ev.event_id;
                            persist_cursor(&db, &consumer_name, floor);
                        }
                        continue;
                    }

                    match maps.try_next_epoch_bus(&task.run_id, task.launch_seq, task.is_acp) {
                        Some(ep) => {
                            drop(maps);
                            ep
                        }
                        None => {
                            // Stale / cancelled — discard and advance.
                            drop(maps);
                            floor = ev.event_id;
                            persist_cursor(&db, &consumer_name, floor);
                            continue;
                        }
                    }
                } else {
                    0 // non-ACP / no lifecycle maps
                };

                // ── Normal execution path ───────────────────────────────────────────
                let input = StepInput {
                    run_id: task.run_id.clone(),
                    unit_ix: task.unit_ix,
                    attempt: task.attempt,
                    unit: task.unit.clone(),
                    workflow_id: task.workflow_id.clone(),
                    entity_mode: task.entity_mode,
                    workdir: task.workdir.clone().map(std::path::PathBuf::from),
                    governance: task.governance.clone(),
                    prior_outputs: task
                        .prior_outputs
                        .into_iter()
                        .map(|p| crate::workflow::PriorUnitOutput {
                            label: p.label,
                            output: p.output,
                        })
                        .collect(),
                    elicitation_epoch,
                    process_gen: task.process_gen,
                    launch_seq: task.launch_seq,
                    required_skills: task.required_skills.clone(),
                    base_commit: task.base_commit.clone(),
                };
                // Live-output sink (parity gap #11): stream each chunk to the actor's single emit
                // point as a `Command::CliOutputDelta`, exactly as the in-process worker does.
                let delta_run_id = task.run_id.clone();
                let delta_ord = task.unit.ord;
                let delta_attempt = task.attempt; // in-band attempt for the throttled stream
                let delta_process_gen = task.process_gen;
                let delta_launch_seq = task.launch_seq;
                let delta_tx = std::sync::Mutex::new(actor_tx.clone());
                let emit_delta = move |chunk: &str| {
                    if let Ok(g) = delta_tx.lock() {
                        let _ = g.send(Command::CliOutputDelta {
                            run_id: delta_run_id.clone(),
                            ord: delta_ord,
                            attempt: delta_attempt,
                            chunk: chunk.to_string(),
                            process_gen: delta_process_gen,
                            launch_seq: delta_launch_seq,
                        });
                    }
                };
                let (output, agent_verdict, evidence, judge_decision) =
                    run_unit_and_judge_with_decision(
                        &runner,
                        &input,
                        task.agent_review_target.as_deref(),
                        &emit_delta,
                        // Neither the run's roster nor its bench is on the `DispatchedTask` wire
                        // (F-7R2-006): the bus-mediated judge picks from the whole registry roster.
                        &[],
                        &[],
                        &[],
                        None,
                        // Exec mediation's judge publishes over the bus this consumer runs on.
                        Some(db.path()),
                        // T5: the SAME attempt-runner seam as the in-process worker.
                        team.as_ref(),
                        // (DES-RULE-CHECK-001 rev 2) No roster, bench or authors on this path: its
                        // rule check cannot establish creators, so it convenes no council (a dispute
                        // holds) — fail-closed.
                        None,
                        // The floor stops on this task's launch identity, read from the actor's maps
                        // exactly as an in-process worker's floor is (core#1533).
                        crate::actor::launch_stop(&lifecycle_maps, &task.run_id, task.launch_seq),
                        // (DES-STANDIN-001 §3.6) No run facts on the wire: no stand-in judge here (a
                        // missing judge holds, fail-closed).
                        None,
                    );
                let completed = CompletedTask {
                    run_id: output.run_id.clone(),
                    unit_ix: output.unit_ix,
                    attempt: output.attempt,
                    output: output.output.clone(),
                    status: status_to_str(output.status).to_string(),
                    agent_verdict: agent_verdict.map(AgentVerdictWire::from),
                    judge_decision,
                    usage: output.usage.clone(),
                    files: output.files.clone(),
                    tools: output.tools.clone(),
                    governed: output.governed,
                    evidence,
                    process_gen: task.process_gen,
                    launch_seq: task.launch_seq,
                };
                let payload = match serde_json::to_value(&completed) {
                    Ok(v) => v,
                    Err(e) => {
                        eprintln!(
                            "wicked-core: cli-runner could not serialize task.completed for {}#{}: {e}",
                            task.run_id, task.unit_ix
                        );
                        if let Some(ref maps) = lifecycle_maps {
                            maps.lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .clear_bus_in_flight(&task.run_id, task.launch_seq);
                        }
                        floor = ev.event_id; // can't ever serialize — don't wedge the batch
                        persist_cursor(&db, &consumer_name, floor);
                        continue;
                    }
                };
                let key = task_key(
                    TASK_COMPLETED,
                    &task.run_id,
                    task.unit_ix,
                    task.attempt,
                    task.process_gen,
                    task.launch_seq,
                );
                let ev_out =
                    BusEmit::new(TASK_COMPLETED, CORE_DOMAIN, "core.task", payload).with_key(key);
                match db.emit(&ev_out) {
                    Ok(_) => {
                        if let Some(ref maps) = lifecycle_maps {
                            maps.lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .clear_bus_in_flight(&task.run_id, task.launch_seq);
                        }
                        done.insert(dedup);
                        floor = ev.event_id; // handled — advance the floor + persist the durable cursor
                        persist_cursor(&db, &consumer_name, floor);
                    }
                    // Transient publish fault → do NOT advance; break the batch and re-poll (at-least-once).
                    Err(e) => {
                        if let Some(ref maps) = lifecycle_maps {
                            maps.lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .reset_bus_activation(&task.run_id, task.launch_seq);
                        }
                        eprintln!(
                            "wicked-core: cli-runner could not publish task.completed for {} (transient, \
                             will retry): {e}",
                            ev.event_id
                        );
                        break;
                    }
                }
            }
            cancellable_sleep(&stop, poll_interval);
        }
    })
}

// ── The actor-inbound poller (off-actor: task.completed → Command::ApplyStepResult) ──────────────────

/// The reducer's inbound poller loop (own bus connection MOVED in): read `wicked.task.completed` from
/// `floor_init` and post a `Command::ApplyStepResult` to the actor over `tx` — the same command the
/// in-process worker posts. Cursor advance is GATED on the actor's ack (a rendezvous sync_channel
/// send): if the actor dies between dequeue and commit the ack never arrives, the cursor stays behind,
/// and the event is redelivered on the next restart (T7-g). Exits when `stop` is set or the actor is gone.
#[allow(clippy::too_many_arguments)]
fn run_task_completed_poller(
    db: BusDb,
    floor_init: i64,
    consumer_name: String,
    tx: Sender<Command>,
    actor_process_gen: uuid::Uuid,
    predecessor_gen: Option<uuid::Uuid>,
    poll_interval: Duration,
    stop: Arc<AtomicBool>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut floor = floor_init;
        while !stop.load(Ordering::SeqCst) {
            let events = match db.poll(TASK_COMPLETED, floor, 100) {
                Ok(evs) => evs,
                Err(e) => {
                    eprintln!("wicked-core: task.completed poll error: {e}");
                    Vec::new()
                }
            };
            for ev in events {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                let task: CompletedTask = match serde_json::from_value(ev.payload.clone()) {
                    Ok(t) => t,
                    Err(e) => {
                        eprintln!(
                            "wicked-core: task.completed poller dropping unparseable event {} ({e})",
                            ev.event_id
                        );
                        floor = ev.event_id;
                        persist_cursor(&db, &consumer_name, floor);
                        continue;
                    }
                };
                // This cursor may share a bus with other live Core actors. Apply only
                // completions owned by this process or its single reclaimed predecessor;
                // foreign/legacy completions must never mutate this actor's store.
                let owned_generation = task.process_gen == Some(actor_process_gen)
                    || (task.process_gen.is_some() && task.process_gen == predecessor_gen);
                if !owned_generation {
                    floor = ev.event_id;
                    persist_cursor(&db, &consumer_name, floor);
                    continue;
                }
                let judge_decision = task.observed_decision(None);
                let evidence = task.checked_evidence(None);
                let output = StepOutput {
                    run_id: task.run_id,
                    unit_ix: task.unit_ix,
                    attempt: task.attempt,
                    output: task.output,
                    status: status_from_str(&task.status),
                    usage: task.usage,
                    files: task.files,
                    tools: task.tools,
                    governed: task.governed,
                };
                let agent_verdict = task.agent_verdict.map(crate::validator::AgentVerdict::from);
                // Reach the actor via the command channel (self_tx write-back). Gate cursor advance
                // on the ack so a crash between dequeue and commit leaves the cursor behind for
                // redelivery (T7-g invariant). A closed channel ⇒ actor is gone → exit.
                let (ack_tx, ack_rx) = std::sync::mpsc::sync_channel::<()>(0);
                if tx
                    .send(Command::ApplyStepResult {
                        output,
                        agent_verdict,
                        judge_decision,
                        evidence: Box::new(evidence),
                        process_gen: task.process_gen,
                        launch_seq: task.launch_seq,
                        ack: Some(ack_tx),
                    })
                    .is_err()
                {
                    return; // actor gone
                }
                // Advance cursor only after ack — recv() Err means actor died mid-processing.
                if ack_rx.recv().is_ok() {
                    floor = ev.event_id;
                    persist_cursor(&db, &consumer_name, floor);
                }
            }
            cancellable_sleep(&stop, poll_interval);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_never_infers_a_decision_from_a_legacy_or_contradictory_verdict() {
        let mut task: CompletedTask = serde_json::from_value(serde_json::json!({
            "run_id":"r", "unit_ix":0, "attempt":1, "status":"ok", "output":"work",
            "process_gen":uuid::Uuid::new_v4(), "launch_seq":2,
            "agent_verdict":{"pass":false,"reasoning":"REJECT","judge_cli":"judge"}
        }))
        .unwrap();
        assert_eq!(task.observed_decision(None), None);
        assert!(serde_json::to_value(&task)
            .unwrap()
            .get("judge_decision")
            .is_none());
        for d in [JudgeDecision::Reject, JudgeDecision::Unavailable] {
            task.judge_decision = Some(d);
            let wire = serde_json::to_vec(&task).unwrap();
            let round_trip: CompletedTask = serde_json::from_slice(&wire).unwrap();
            assert_eq!(round_trip.observed_decision(None), Some(d));
        }
        task.judge_decision = Some(JudgeDecision::Pass);
        assert_eq!(task.observed_decision(None), None);
        task.agent_verdict.as_mut().unwrap().pass = true;
        assert_eq!(task.observed_decision(None), Some(JudgeDecision::Pass));
        let mut sent: DispatchedTask = serde_json::from_value(serde_json::json!({
            "run_id":"r", "unit_ix":0, "attempt":1, "workflow_id":"check",
            "entity_mode":EntityMode::Shared, "process_gen":task.process_gen, "launch_seq":2,
            "unit":crate::domain::WorkUnit::pending("r:u", "r", 1, "review"),
        }))
        .unwrap();
        assert_eq!(
            task.observed_decision(Some(&sent)),
            Some(JudgeDecision::Pass)
        );
        sent.attempt = 2;
        assert_eq!(task.observed_decision(Some(&sent)), None);
        sent.attempt = 1;
        sent.launch_seq = 3;
        assert_eq!(task.observed_decision(Some(&sent)), None);
        task.status = "unknown".into();
        assert_eq!(task.observed_decision(None), None);
        task.status = "ok".into();
        task.agent_verdict.as_mut().unwrap().judge_cli = None;
        assert_eq!(task.observed_decision(None), None);
    }

    #[test]
    fn response_model_on_bus_belongs_to_the_matching_success_only() {
        let mut task: CompletedTask = serde_json::from_value(serde_json::json!({
            "run_id":"r", "unit_ix":0, "attempt":1, "status":"ok", "output":"answer",
            "process_gen":uuid::Uuid::from_u128(1), "launch_seq":2
        }))
        .unwrap();
        assert_eq!(task.checked_evidence(None).observed_model, None);
        let evidence = serde_json::to_value(&task.evidence).unwrap();
        assert!(evidence.get("observed_model").is_none());
        task.evidence.observed_model = Some("claude-sonnet-4-5".into());
        let wire = serde_json::to_vec(&task).unwrap();
        let mut task: CompletedTask = serde_json::from_slice(&wire).unwrap();
        let mut sent: DispatchedTask = serde_json::from_value(serde_json::json!({
            "run_id":"r", "unit_ix":0, "attempt":1, "workflow_id":"check",
            "entity_mode":EntityMode::Shared, "process_gen":task.process_gen, "launch_seq":2,
            "unit":crate::domain::WorkUnit::pending("r:u", "r", 1, "review"),
        }))
        .unwrap();
        assert_eq!(task.checked_evidence(None), task.evidence);
        assert_eq!(task.checked_evidence(Some(&sent)), task.evidence);
        sent.launch_seq = 3;
        assert_eq!(task.checked_evidence(Some(&sent)).observed_model, None);
        sent.launch_seq = 2;
        sent.attempt = 2;
        assert_eq!(task.checked_evidence(Some(&sent)).observed_model, None);
        task.status = "unknown".into();
        assert_eq!(task.checked_evidence(None).observed_model, None);
        task.status = "ok".into();
        task.process_gen = None;
        assert_eq!(task.checked_evidence(None).observed_model, None);
    }

    fn report_input(workdir: &std::path::Path) -> StepInput {
        let mut unit = crate::domain::WorkUnit::pending("r:report", "r", 3, "check the report");
        unit.assigned_cli = Some("codex".into());
        unit.stage = crate::domain::StageKind::Review;
        unit.role = crate::workflow::PhaseRole::Evaluator;
        unit.catalog = Some("critique".into());
        unit.rubric = Some("cited-findings".into());
        unit.instructions = Some("Check the citations in this report".into());
        unit.worktree_guarded = true;
        StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 2,
            attempt: 1,
            unit,
            workflow_id: "review-change".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(workdir.to_path_buf()),
            governance: None,
            prior_outputs: Vec::new(),
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        }
    }

    #[derive(Default)]
    struct ReportRunner(std::sync::Mutex<Vec<StepInput>>);

    struct ObservingReportRunner {
        inner: ReportRunner,
        providers: Vec<(String, Vec<String>)>,
    }

    impl StepRunner for ObservingReportRunner {
        fn run_unit(&self, input: &StepInput) -> StepOutput {
            if let Some((seat, providers)) = self
                .providers
                .iter()
                .find(|(seat, _)| input.unit.assigned_cli.as_ref() == Some(seat))
            {
                crate::observed_provider::record_receipt(seat, Some(providers.clone()));
            }
            self.inner.run_unit(input)
        }
    }

    fn with_bus_responder<T>(
        judge: &str,
        pass: bool,
        run: impl FnOnce(&str) -> T,
    ) -> (T, Vec<GateEvalRequest>) {
        let dir = std::env::temp_dir().join(format!("core-bus-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bus.db").to_string_lossy().into_owned();
        let db = BusDb::open(&path).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let responder_stop = stop.clone();
        let judge = judge.to_string();
        let responder = std::thread::spawn(move || {
            let mut requests = Vec::new();
            let mut floor = 0;
            while !responder_stop.load(Ordering::SeqCst) {
                for ev in db.poll(GATE_EVAL_REQUESTED, floor, 20).unwrap() {
                    floor = ev.event_id;
                    let request: GateEvalRequest = serde_json::from_value(ev.payload).unwrap();
                    db.emit(&BusEmit::new(
                        GATE_EVAL_RESPONDED,
                        "test",
                        "test.gate",
                        serde_json::json!({
                            "eval_id": request.eval_id, "pass": pass,
                            "reasoning": "bus judgment", "judge_cli": judge,
                        }),
                    ))
                    .unwrap();
                    requests.push(request);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            requests
        });
        let result = run(&path);
        stop.store(true, Ordering::SeqCst);
        let requests = responder.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
        (result, requests)
    }

    #[test]
    fn bus_admission_matches_readiness_and_discloses_the_readmitted_validator_author() {
        let dir = std::env::temp_dir();
        let mut input = report_input(&dir);
        input.unit.validator = Some(crate::validator::DeterministicValidator {
            criterion: "report is supported".into(),
            script: "true".into(),
            approved: true,
        });
        input.unit.observed_providers = vec!["bus-admission-work:443".into()];
        let roster = [
            seat("claude", "claude -p {PROMPT}"),
            seat("codex", "codex {PROMPT}"),
        ];
        let run = vec!["claude".to_string(), "codex".to_string()];
        let (ready, _) = rejudge_seats(
            &input.unit,
            &roster,
            &run,
            &[],
            &[],
            Some(&[]),
            &[],
            &roster,
        );
        let runner: Arc<dyn StepRunner> = Arc::new(ObservingReportRunner {
            inner: ReportRunner::default(),
            providers: vec![("codex".into(), input.unit.observed_providers.clone())],
        });
        let ((_, verdict, evidence, decision), requests) =
            with_bus_responder("claude", false, |bus| {
                run_unit_and_judge_on_with_decision(
                    &runner,
                    &input,
                    None,
                    &|_| {},
                    &roster,
                    &run,
                    &[],
                    JudgeFallbackCtx::default(),
                    Some(bus),
                    None,
                    None,
                )
            });
        assert_eq!(requests.len(), 1);
        assert_eq!(decision, None);
        assert_eq!(requests[0].eligible_seats, vec!["claude"]);
        assert_eq!(ready.first(), requests[0].eligible_seats.first());
        assert!(evidence.judge_skipped.is_none());
        let verdict = verdict.unwrap();
        assert!(!verdict.pass);
        let disclosure = verdict.judge_fallback.unwrap().label;
        assert!(disclosure.contains("validator's author"), "{disclosure}");
        assert!(
            disclosure.contains("a denial, which stands without that check"),
            "{disclosure}"
        );
    }

    #[test]
    fn bus_rejects_a_response_outside_the_admitted_rotation() {
        let (verdict, _) = with_bus_responder("outside", true, |bus| {
            bus_request_agent_verdict(
                "criterion",
                "work",
                "bus-outside",
                1,
                0,
                bus,
                Some("author"),
                &[],
                &["eligible".into()],
            )
        });
        assert!(!verdict.pass);
        assert_eq!(verdict.reasoning, JUDGE_INELIGIBLE_DENY);
    }

    #[test]
    fn bus_approval_cannot_supply_required_observation() {
        let work = crate::observed_provider::Observed {
            providers: vec!["bus-required-work:443".into()],
            complete: true,
        };
        let judging = crate::observed_provider::JudgingWork::of(&work);
        judging.require_observed();
        let dir = std::env::temp_dir();
        let input = report_input(&dir);
        let runner = ReportRunner::default();
        let roster = [seat("pi", "pi -p {PROMPT}")];
        let ((verdict, _), _) = with_bus_responder("pi", true, |bus| {
            agent_judge_with_bus(
                "criterion",
                "work",
                &["codex"],
                &roster,
                &runner,
                &input,
                Some(bus),
                &[],
            )
        });
        assert!(verdict
            .unwrap_err()
            .is::<crate::validator::NoIndependentJudge>());
    }

    #[test]
    fn bus_shared_provider_approval_is_not_independent_and_a_denial_stands() {
        let provider = format!("bus-shared-{}:443", uuid::Uuid::new_v4());
        let work = crate::observed_provider::Observed {
            providers: vec![provider.clone()],
            complete: true,
        };
        let _judging = crate::observed_provider::JudgingWork::of(&work);
        crate::observed_provider::record_receipt("bus-sharing-judge", Some(vec![provider]));
        crate::observed_provider::take_receipts();
        let input = report_input(&std::env::temp_dir());
        let runner = ReportRunner::default();
        let roster = [seat("bus-sharing-judge", "pi -p {PROMPT}")];
        for pass in [true, false] {
            let ((verdict, _), _) = with_bus_responder("bus-sharing-judge", pass, |bus| {
                agent_judge_with_bus(
                    "criterion",
                    "work",
                    &["codex"],
                    &roster,
                    &runner,
                    &input,
                    Some(bus),
                    &[],
                )
            });
            if pass {
                assert!(verdict
                    .unwrap_err()
                    .is::<crate::validator::NoIndependentJudge>());
            } else {
                let (verdict, decision) = verdict.unwrap();
                assert!(!verdict.pass);
                assert_eq!(decision, None);
            }
        }
    }

    #[test]
    fn quota_benched_validator_author_stays_admitted_and_holds_as_a_seat_failure() {
        let mut input = report_input(&std::env::temp_dir());
        input.unit.validator = Some(crate::validator::DeterministicValidator {
            criterion: "report is supported".into(),
            script: "true".into(),
            approved: true,
        });
        let roster = [
            seat("claude", "claude -p {PROMPT}"),
            seat("codex", "codex {PROMPT}"),
        ];
        let run = vec!["claude".to_string(), "codex".to_string()];
        let bench = vec![crate::domain::BenchedSeat {
            cli: "claude".into(),
            reason: "quota_exhausted".into(),
            source: "judge".into(),
            governed_only: false,
            benched_until: None,
            strikes: 1,
            replaced: None,
        }];
        let runner: Arc<dyn StepRunner> = Arc::new(ObservingReportRunner {
            inner: ReportRunner::default(),
            providers: vec![("codex".into(), vec!["benched-author-work:443".into()])],
        });
        let (_, verdict, evidence) = run_unit_and_judge_with_fallback(
            &runner,
            &input,
            &|_| {},
            &roster,
            &run,
            &bench,
            &[],
            &[],
        );
        assert!(evidence.judge_skipped.is_none());
        let verdict = verdict.unwrap();
        assert!(verdict.seat_failure.is_some(), "{verdict:?}");
        assert!(verdict.reasoning.contains("quota_exhausted"), "{verdict:?}");
    }

    // ── DES-STANDIN-001 §3.6, coord F2 on #1854: the four places the pinned judge takes the stand-in ──

    /// A judge seat that answers on a stand-in with `verdict` and refuses (signed out) on every
    /// real seat; records every judge launch by seat.
    struct StandInJudgeRunner {
        verdict: &'static str,
        judged: std::sync::Mutex<Vec<String>>,
    }

    impl StepRunner for StandInJudgeRunner {
        fn run_unit(&self, input: &StepInput) -> StepOutput {
            let seat = input.unit.assigned_cli.clone().unwrap_or_default();
            let output = if input.unit.session_id == "validator" {
                self.judged.lock().unwrap().push(seat.clone());
                if wicked_apps_core::spawn::seat_id::is_stand_in(&seat) {
                    format!("{}\nread the work cold\n{}", self.verdict, self.verdict)
                } else {
                    "Not logged in · Please run /login".to_string()
                }
            } else {
                "did the work".to_string()
            };
            StepOutput {
                run_id: input.run_id.clone(),
                unit_ix: input.unit_ix,
                attempt: input.attempt,
                output,
                status: StepStatus::Ok,
                usage: None,
                files: Vec::new(),
                tools: Vec::new(),
                governed: false,
            }
        }
    }

    /// A pinned build unit on `claude`, and the offer a consented aware run's actor makes it.
    fn pinned_on_claude(dir: &std::path::Path) -> (StepInput, crate::standin::JudgeStandIn) {
        let mut input = report_input(dir);
        input.unit.assigned_cli = Some("claude".into());
        input.unit.stage = crate::domain::StageKind::Build;
        input.unit.role = crate::workflow::PhaseRole::Creator;
        input.unit.catalog = None;
        input.unit.rubric = None;
        input.unit.worktree_guarded = false;
        input.unit.validator = Some(crate::validator::DeterministicValidator {
            criterion: "the change is right".into(),
            script: "true".into(),
            approved: true,
        });
        let run = crate::standin::LaunchStandIn {
            review_models: Default::default(),
            aware: true,
            consent: Some(crate::standin::StandInConsent {
                scope: "job".into(),
                by: "operator".into(),
                at: 1,
                via: "launch".into(),
            }),
            ..Default::default()
        }
        .apply(crate::assurance::RunAssurance::default());
        let offer = crate::standin::judge_offer(&run, &input.unit, 1, &[], &[], &[]);
        assert!(offer.is_some(), "a consented aware run offers one");
        (input, crate::standin::JudgeStandIn { aware: true, offer })
    }

    fn stand_in_runner(verdict: &'static str) -> (Arc<StandInJudgeRunner>, Arc<dyn StepRunner>) {
        let r = Arc::new(StandInJudgeRunner {
            verdict,
            judged: std::sync::Mutex::new(Vec::new()),
        });
        let dynr: Arc<dyn StepRunner> = r.clone();
        (r, dynr)
    }

    fn judge_bench(cli: &str) -> crate::domain::BenchedSeat {
        crate::domain::BenchedSeat {
            cli: cli.into(),
            reason: "quota_exhausted".into(),
            source: "judge".into(),
            governed_only: false,
            benched_until: None,
            strikes: 1,
            replaced: None,
        }
    }

    /// Site 2: no judge distinct from the creator on the run: the stand-in judges, once, stamped
    /// not distinct; its PASS passes and its REJECT denies. With no offer (no consent) the creator
    /// is never re-admitted on an aware run: no judge runs and the skip says why.
    #[test]
    fn a_pinned_judge_with_no_distinct_seat_takes_the_stand_in() {
        let dir = std::env::temp_dir();
        let roster = [seat("claude", "claude -p {PROMPT}")];
        let run = vec!["claude".to_string()];
        for (word, pass) in [("PASS", true), ("REJECT", false)] {
            let (input, stand_in) = pinned_on_claude(&dir);
            let (r, runner) = stand_in_runner(word);
            let (_, v, evidence, decision) =
                run_unit_and_judge_standing_in(&runner, &input, &roster, &run, &[], &stand_in);
            let expected = if pass {
                JudgeDecision::Pass
            } else {
                JudgeDecision::Reject
            };
            assert_eq!(decision, Some(expected));
            let v = v.expect("the stand-in judged");
            assert_eq!(v.judge_cli.as_deref(), Some("claude~1"), "{v:?}");
            assert_eq!(v.pass, pass, "{v:?}");
            assert_eq!(v.judge_distinct, Some(false), "{v:?}");
            assert!(evidence.judge_skipped.is_none());
            assert_eq!(*r.judged.lock().unwrap(), ["claude~1"]);
        }
        let (input, _) = pinned_on_claude(&dir);
        let (r, runner) = stand_in_runner("PASS");
        let unconsented = crate::standin::JudgeStandIn {
            aware: true,
            offer: None,
        };
        let (_, v, evidence, decision) =
            run_unit_and_judge_standing_in(&runner, &input, &roster, &run, &[], &unconsented);
        assert_eq!(decision, None);
        assert!(v.is_none(), "{v:?}");
        assert!(evidence.judge_skipped.is_some());
        assert!(
            r.judged.lock().unwrap().is_empty(),
            "the creator never judges"
        );
    }

    /// Site 1: the run's only distinct judge is benched and no fallback seat answers: the stand-in
    /// judges instead of the hold.
    #[test]
    fn a_pinned_judge_whose_distinct_seat_is_benched_takes_the_stand_in() {
        let dir = std::env::temp_dir();
        let (input, stand_in) = pinned_on_claude(&dir);
        let roster = [
            seat("claude", "claude -p {PROMPT}"),
            seat("codex", "codex {PROMPT}"),
        ];
        let run = vec!["claude".to_string(), "codex".to_string()];
        let (r, runner) = stand_in_runner("PASS");
        let (_, v, _, _) = run_unit_and_judge_standing_in(
            &runner,
            &input,
            &roster,
            &run,
            &[judge_bench("codex")],
            &stand_in,
        );
        let v = v.expect("the stand-in judged");
        assert_eq!(v.judge_cli.as_deref(), Some("claude~1"), "{v:?}");
        assert!(v.pass && v.seat_failure.is_none(), "{v:?}");
        assert_eq!(*r.judged.lock().unwrap(), ["claude~1"]);
    }

    /// Site 3 (`outside_only && all_failed`): since core#937 a pinned judge never reaches a seat
    /// outside a run that names registry seats (`judge_pool`), and the outside-only test reads the
    /// same pool the rotation walks, so a run whose own seats hold no distinct judge stops at the
    /// no-distinct-judge point (site 2) before any outside seat could fail. Pinned here: with an
    /// outside `codex` in the registry, the stand-in judges and `codex` is never launched.
    #[test]
    fn a_pinned_judge_never_reaches_an_outside_seat_and_the_stand_in_judges() {
        let dir = std::env::temp_dir();
        let (input, stand_in) = pinned_on_claude(&dir);
        let roster = [
            seat("claude", "claude -p {PROMPT}"),
            seat("codex", "codex {PROMPT}"),
        ];
        let run = vec!["claude".to_string()];
        let (r, runner) = stand_in_runner("PASS");
        let (_, v, evidence, _) =
            run_unit_and_judge_standing_in(&runner, &input, &roster, &run, &[], &stand_in);
        let v = v.expect("the stand-in judged");
        assert_eq!(v.judge_cli.as_deref(), Some("claude~1"), "{v:?}");
        assert!(v.pass, "{v:?}");
        assert!(evidence.judge_skipped.is_none());
        assert_eq!(
            *r.judged.lock().unwrap(),
            ["claude~1"],
            "no outside seat is launched"
        );
    }

    /// Site 4: the run's own distinct judge failed as a seat and no fallback answered: the
    /// stand-in judges instead of the lost verdict.
    #[test]
    fn a_pinned_judge_whose_run_seat_fails_takes_the_stand_in() {
        let dir = std::env::temp_dir();
        let (input, stand_in) = pinned_on_claude(&dir);
        let roster = [
            seat("claude", "claude -p {PROMPT}"),
            seat("codex", "codex {PROMPT}"),
        ];
        let run = vec!["claude".to_string(), "codex".to_string()];
        let (r, runner) = stand_in_runner("PASS");
        let (_, v, _, _) =
            run_unit_and_judge_standing_in(&runner, &input, &roster, &run, &[], &stand_in);
        let v = v.expect("the stand-in judged");
        assert_eq!(v.judge_cli.as_deref(), Some("claude~1"), "{v:?}");
        assert!(v.pass && v.seat_failure.is_none(), "{v:?}");
        let judged = r.judged.lock().unwrap().clone();
        assert_eq!(
            judged,
            ["codex", "claude~1"],
            "the real judge first, then the stand-in"
        );
    }

    #[test]
    fn rejudge_reuses_only_complete_persisted_provider_history_for_readmission() {
        let mut input = report_input(&std::env::temp_dir());
        input.unit.validator = Some(crate::validator::DeterministicValidator {
            criterion: "report is supported".into(),
            script: "true".into(),
            approved: true,
        });
        input.unit.observed_providers = vec!["rejudge-work:443".into()];
        input.unit.requested_rejudge = Some(crate::domain::RequestedRejudge {
            output: "persisted report".into(),
            attempt: 1,
            seats: vec!["claude".into()],
            monitors: Vec::new(),
            team: None,
            consumed: false,
            at: 0,
        });
        let roster = [
            seat("claude", "claude -p {PROMPT}"),
            seat("codex", "codex {PROMPT}"),
        ];
        let runner: Arc<dyn StepRunner> = Arc::new(ObservingReportRunner {
            inner: ReportRunner::default(),
            providers: vec![("claude".into(), vec!["rejudge-judge:443".into()])],
        });
        let (_, verdict, evidence) =
            run_unit_and_judge_with_roster(&runner, &input, None, &|_| {}, &roster, &[], &[]);
        assert!(verdict.unwrap().pass);
        assert!(evidence.judge_skipped.is_none());
        assert_eq!(
            evidence.observed_providers,
            Some(vec!["rejudge-work:443".into()])
        );
        input.unit.providers_unobserved = true;
        let (_, verdict, evidence) =
            run_unit_and_judge_with_roster(&runner, &input, None, &|_| {}, &roster, &[], &[]);
        assert!(verdict.is_none());
        assert!(evidence.judge_skipped.is_some());
    }

    #[test]
    fn floor_fix_provider_is_part_of_the_work_the_judge_must_not_share() {
        let mut input = report_input(&std::env::temp_dir());
        input.unit.observed_providers = vec!["floor-original:443".into()];
        let mut report: crate::repo_checks::RepoChecksReport =
            serde_json::from_value(serde_json::json!({
                "detected": [], "checks": [], "skipped": [], "passed": false,
                "sandbox_level": "none"
            }))
            .unwrap();
        report.requested_rerun = Some(crate::repo_checks::FloorRerun {
            mode: crate::repo_checks::FloorRerunMode::FloorFix,
            waive: Vec::new(),
            output: "persisted report".into(),
            fix: Some(crate::repo_checks::FloorFix {
                note: "fix it".into(),
                seat: "pi".into(),
            }),
        });
        input.unit.repo_checks = Some(report);
        let roster = [
            seat("codex", "codex {PROMPT}"),
            seat("pi", "pi -p {PROMPT}"),
            seat("claude", "claude -p {PROMPT}"),
        ];
        let runner: Arc<dyn StepRunner> = Arc::new(ObservingReportRunner {
            inner: ReportRunner::default(),
            providers: vec![
                ("pi".into(), vec!["floor-fixer:443".into()]),
                ("claude".into(), vec!["floor-fixer:443".into()]),
            ],
        });
        let (_, verdict, _) =
            run_unit_and_judge_with_roster(&runner, &input, None, &|_| {}, &roster, &[], &[]);
        let verdict = verdict.unwrap();
        assert!(
            !verdict.pass && verdict.seat_failure.is_some(),
            "{verdict:?}"
        );
    }

    impl StepRunner for ReportRunner {
        fn run_unit(&self, input: &StepInput) -> StepOutput {
            self.0.lock().unwrap().push(input.clone());
            StepOutput {
                run_id: input.run_id.clone(),
                unit_ix: input.unit_ix,
                attempt: input.attempt,
                output: if input.unit.session_id == "validator" {
                    "PASS\nThe citations support the report.\nPASS"
                } else {
                    "OWN REPORT: cited findings"
                }
                .into(),
                status: StepStatus::Ok,
                usage: None,
                files: Vec::new(),
                tools: Vec::new(),
                governed: false,
            }
        }
    }

    /// (core#1945) A review whose finding cites `src/math.js:2`; a judge that answers `PASS` with
    /// its reason on the same line and no closing line, then the bare word when asked to confirm.
    #[derive(Default)]
    struct CitingRunner(std::sync::Mutex<Vec<StepInput>>);

    impl StepRunner for CitingRunner {
        fn run_unit(&self, input: &StepInput) -> StepOutput {
            let mut calls = self.0.lock().unwrap();
            calls.push(input.clone());
            let judged = calls
                .iter()
                .filter(|i| i.unit.session_id == "validator")
                .count();
            let output = match (input.unit.session_id == "validator", judged) {
                (false, _) => {
                    "FINDING (high): src/math.js:2 starts the loop at 1, so sum() \
                               skips the first element.\nRECOMMENDATION: reject\nVERDICT: PASS"
                }
                (true, 1) => {
                    "PASS — the cited line starts the loop at 1, as the review says.\n\
                              - src/math.js:2 holds `for (let i = 1; ...)`"
                }
                (true, _) => "PASS",
            };
            StepOutput {
                run_id: input.run_id.clone(),
                unit_ix: input.unit_ix,
                attempt: input.attempt,
                output: output.into(),
                status: StepStatus::Ok,
                usage: None,
                files: Vec::new(),
                tools: Vec::new(),
                governed: false,
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn cited_source_stays_in_the_worktree_and_bounded_1945() {
        assert_eq!(
            parse_cite("src/a.js:007-009"),
            Some(("src/a.js".into(), 7, 9))
        );
        assert_eq!(
            parse_cite("src/a.js:007–009"),
            Some(("src/a.js".into(), 7, 9))
        );
        assert_eq!(
            parse_cite("src/a.js:12:5"),
            Some(("src/a.js".into(), 12, 12))
        );
        for not_a_cite in [
            "../x.js:1",
            "/etc/hosts.txt:1",
            "src/./a.js:1",
            "src/a–b.js:1",
            "note:3",
            "http://example.com:80",
            "src/a.js:0",
        ] {
            assert_eq!(parse_cite(not_a_cite), None, "{not_a_cite}");
        }
        let dir = std::env::temp_dir().join(format!("core-1945-cite-{}", uuid::Uuid::new_v4()));
        let outside = std::env::temp_dir().join(format!("core-1945-out-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "OUTSIDE-THE-TREE\n").unwrap();
        std::fs::write(dir.join("src/a.js"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(
            dir.join("src/range.js"),
            "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\n",
        )
        .unwrap();
        let range = cited_source_for_judge(&dir, "See `src/range.js:3–8`.", false).unwrap();
        assert!(range.contains("src/range.js:8: eight"), "{range}");
        let grouped = cited_source_for_judge(
            &dir,
            "See `src/range.js:1,7–8` and `src/range.js:7`, `src/a.js:2`.",
            false,
        )
        .unwrap();
        assert!(grouped.contains("src/range.js:1: one"), "{grouped}");
        assert!(grouped.contains("src/range.js:8: eight"), "{grouped}");
        assert_eq!(grouped.matches("src/range.js:7: seven").count(), 1);
        assert!(grouped.contains("src/a.js:2: two"), "{grouped}");
        std::fs::write(
            dir.join("src/env.sh"),
            "API_KEY=\\\nOpaqueValue0123456789\nNot logged in\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("src/env3.sh"),
            "API_KEY=\\\n\\\nOpaqueValue0123456789\nnext\n",
        )
        .unwrap();
        let fifo =
            std::ffi::CString::new(dir.join("src/pipe.txt").to_string_lossy().as_bytes()).unwrap();
        // SAFETY: a plain libc call on a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        std::fs::write(
            dir.join("src/long.txt"),
            format!("{}\n", "x".repeat(200)).repeat(400),
        )
        .unwrap();
        std::fs::write(dir.join("src/max.txt"), "a".repeat(CITED_FILE_MAX as usize)).unwrap();
        std::fs::write(
            dir.join("src/over.txt"),
            "a".repeat(CITED_FILE_MAX as usize + 1),
        )
        .unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), dir.join("src/link.txt")).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("out")).unwrap();
        let shown = cited_source_for_judge(
            &dir,
            &format!(
                "src/a.js:{} src/a.js:2 src/link.txt:1 out/secret.txt:1 src/env.sh:2 \
                 src/env3.sh:3 src/pipe.txt:1 src/max.txt:1 src/over.txt:1",
                usize::MAX
            ),
            false,
        )
        .unwrap();
        assert!(shown.contains("src/a.js:2: two"), "{shown}");
        assert!(shown.contains("past the end"), "{shown}");
        assert!(!shown.contains("OUTSIDE-THE-TREE"), "{shown}");
        assert!(shown.contains("src/link.txt:1: (not read"), "{shown}");
        assert!(shown.contains("out/secret.txt:1: (not read"), "{shown}");
        assert!(!shown.contains("OpaqueValue0123456789"), "{shown}");
        assert!(shown.contains("src/env3.sh:3: (withheld"), "{shown}");
        assert!(shown.contains("src/env3.sh:4: next"), "{shown}");
        // A FIFO is opened without blocking and refused; the size limit is inclusive.
        assert!(shown.contains("src/pipe.txt:1: (not read"), "{shown}");
        assert!(shown.contains("src/max.txt:1: aaa"), "{shown}");
        assert!(shown.contains("src/over.txt:1: (not read"), "{shown}");
        // The byte budget cuts a long section and says so.
        let long: String = (0..12)
            .map(|k| format!("src/long.txt:{}-{} ", k * 30 + 1, k * 30 + 20))
            .collect();
        let shown = cited_source_for_judge(&dir, &long, false).unwrap();
        assert!(shown.contains("src/long.txt:1: xxx"), "{shown}");
        assert!(shown.contains("[further cited lines elided by the harness]"));
        assert!(!shown.contains("src/long.txt:331:"));
        assert!(shown.len() <= CITED_CAP + 100, "{}", shown.len());
        // Many cites stay within the count.
        let many: String = (1..=200).map(|n| format!("src/f{n}.js:{n} ")).collect();
        let shown = cited_source_for_judge(&dir, &many, false).unwrap();
        assert!(shown.len() <= CITED_CAP + 200, "{}", shown.len());
        assert_eq!(shown.matches("(not read").count(), CITED_MAX);
        assert!(cited_source_for_judge(&dir, "no cites here", false).is_none());

        std::fs::write(
            dir.join("src/init.c"),
            "line\n".repeat(198) + "return init();\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("src/init_test.py"),
            "line\n".repeat(27) + "assert init()\n",
        )
        .unwrap();
        let repeated: String = (1..=CITED_MAX)
            .map(|n| format!("src/long.txt:{} ", n * 15))
            .collect();
        let report = format!("{repeated} src/init.c:196 src/init_test.py:25");
        let shown = cited_source_for_judge(&dir, &report, true).unwrap();
        assert!(shown.contains("src/init.c:199: return init();"), "{shown}");
        assert!(
            shown.contains("src/init_test.py:28: assert init()"),
            "{shown}"
        );
        assert!(shown.len() <= CITED_CAP + 100, "{}", shown.len());

        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(outside);
    }

    // ---- W18: two-pass allocation of the CITED SOURCE section -------------------------------

    /// A scratch worktree for a cite test: files are written under it, the directory is removed on drop.
    #[cfg(unix)]
    struct CiteTree(std::path::PathBuf);

    #[cfg(unix)]
    impl CiteTree {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("core-w18-{tag}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn put(&self, rel: &str, body: &str) {
            let path = self.0.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }

        /// `count` lines `"<tag> line NNN <pad>"`, each `width` bytes before its newline.
        fn numbered(&self, rel: &str, tag: &str, count: usize, width: usize) {
            let body: String = (1..=count)
                .map(|n| {
                    let head = format!("{tag} line {n:03} ");
                    format!("{head}{}\n", "=".repeat(width.saturating_sub(head.len())))
                })
                .collect();
            self.put(rel, &body);
        }
    }

    #[cfg(unix)]
    impl Drop for CiteTree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The marker the section ends with (the wording the tests pin).
    #[cfg(unix)]
    fn marker_text(dropped: usize, partial: usize) -> String {
        if partial == 0 {
            format!("… [further cited lines elided by the harness] ({dropped} cites not shown)\n")
        } else {
            format!(
                "… [further cited lines elided by the harness] ({dropped} cites not shown, \
                 {partial} shown in part)\n"
            )
        }
    }

    /// How many times `path:n:` heads a row of the section.
    #[cfg(unix)]
    fn cite_rows(shown: &str, path: &str, n: usize) -> usize {
        shown.matches(&format!("\n{path}:{n}: ")).count()
    }

    #[cfg(unix)]
    #[test]
    fn cited_a_short_cite_after_many_window_cites_is_still_served_w18() {
        // The replay of the watcher's review of the report-mode citations: a dozen overlapping
        // window cites on one file, then one short exact line. Windows are paid for first on the
        // pristine code, which stopped at the first block that did not fit.
        let tree = CiteTree::new("replay");
        tree.numbered("docs/plan.md", "plan", 100, 120);
        let mut work: Vec<String> = (0..11)
            .map(|k| format!("docs/plan.md:{}", 10 + 4 * k))
            .collect();
        work.push("docs/plan.md:90".to_string());
        let work = work.join(" ");
        for report in [true, false] {
            let shown = cited_source_for_judge(&tree.0, &work, report).unwrap();
            assert!(
                cite_rows(&shown, "docs/plan.md", 90) == 1,
                "{report}: {shown}"
            );
            for k in 0..11 {
                assert_eq!(cite_rows(&shown, "docs/plan.md", 10 + 4 * k), 1, "{shown}");
            }
            assert!(shown.len() <= CITED_CAP, "{}", shown.len());
            assert!(!shown.contains("elided"), "nothing was dropped: {shown}");
            // Spare bytes went to context, each line once.
            for n in 1..=100 {
                assert!(cite_rows(&shown, "docs/plan.md", n) <= 1, "{n}: {shown}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn cited_exact_lines_alone_over_the_cap_cut_or_drop_cites_and_the_marker_counts_them_w18() {
        let tree = CiteTree::new("over");
        tree.numbered("big.txt", "big", 200, 200);
        tree.put("small.txt", "alpha\nbeta\n");
        // Three 20-line ranges cannot all fit (each is about 4.3 KB); a short cite after them can.
        // The second range is shown as far as the rest of the budget goes, the third not at all.
        let shown = cited_source_for_judge(
            &tree.0,
            "big.txt:1-20 big.txt:41-60 big.txt:81-100 small.txt:2",
            false,
        )
        .unwrap();
        assert_eq!(cite_rows(&shown, "big.txt", 1), 1, "{shown}");
        assert_eq!(cite_rows(&shown, "big.txt", 20), 1, "{shown}");
        assert_eq!(cite_rows(&shown, "big.txt", 41), 1, "{shown}");
        assert_eq!(cite_rows(&shown, "big.txt", 60), 0, "{shown}");
        assert_eq!(cite_rows(&shown, "big.txt", 81), 0, "{shown}");
        assert_eq!(cite_rows(&shown, "small.txt", 2), 1, "{shown}");
        assert!(shown.ends_with(&marker_text(1, 1)), "{shown}");
        assert!(shown.len() <= CITED_CAP, "{}", shown.len());
    }

    #[cfg(unix)]
    #[test]
    fn cited_the_marker_is_inside_the_cap_whatever_the_line_width_w18() {
        let tree = CiteTree::new("marker");
        let mut dropped_somewhere = false;
        for width in (60..=239).step_by(7) {
            tree.numbered("f.txt", "w", 400, width);
            let work: String = (0..CITED_MAX + 4)
                .map(|k| format!("f.txt:{}-{} ", 1 + k * 22, 12 + k * 22))
                .collect();
            for report in [false, true] {
                let shown = cited_source_for_judge(&tree.0, &work, report).unwrap();
                assert!(shown.len() <= CITED_CAP, "{width}: {}", shown.len());
                let marked = shown.contains("[further cited lines elided by the harness]");
                let first_rows = (0..CITED_MAX)
                    .filter(|k| cite_rows(&shown, "f.txt", 1 + k * 22) == 1)
                    .count();
                let whole = (0..CITED_MAX)
                    .filter(|k| cite_rows(&shown, "f.txt", 12 + k * 22) == 1)
                    .count();
                if marked {
                    dropped_somewhere = true;
                    let marker = marker_text(CITED_MAX - first_rows, first_rows - whole);
                    assert!(
                        shown.ends_with(&marker),
                        "{width} {first_rows} {whole}: {shown}"
                    );
                } else {
                    assert_eq!(whole, CITED_MAX, "{width}");
                }
            }
        }
        assert!(dropped_somewhere);
    }

    #[cfg(unix)]
    #[test]
    fn cited_overlapping_ranges_and_windows_show_every_line_once_in_cite_order_w18() {
        let tree = CiteTree::new("overlap");
        tree.numbered("src/deep/a.rs", "a", 40, 30);
        tree.numbered("b.rs", "b", 40, 30);
        // Ranges overlap (5-9 and 7-12), a window reaches into another cite's lines, and the same
        // line is cited in two files.
        let work = "src/deep/a.rs:5-9 src/deep/a.rs:7-12 src/deep/a.rs:14 b.rs:7 src/deep/a.rs:30";
        for report in [false, true] {
            let shown = cited_source_for_judge(&tree.0, work, report).unwrap();
            for n in 1..=40 {
                assert!(cite_rows(&shown, "src/deep/a.rs", n) <= 1, "{n}: {shown}");
                assert!(cite_rows(&shown, "b.rs", n) <= 1, "{n}: {shown}");
            }
            for n in (5..=12).chain([14, 30]) {
                assert_eq!(cite_rows(&shown, "src/deep/a.rs", n), 1, "{n}: {shown}");
            }
            assert_eq!(cite_rows(&shown, "b.rs", 7), 1, "{shown}");
            // Context fills what is left, up to the window of the mode.
            let around = if report { 4 } else { 2 };
            assert_eq!(
                cite_rows(&shown, "src/deep/a.rs", 30 - around),
                1,
                "{shown}"
            );
            assert_eq!(
                cite_rows(&shown, "src/deep/a.rs", 30 + around),
                1,
                "{shown}"
            );
            assert_eq!(
                cite_rows(&shown, "src/deep/a.rs", 30 + around + 1),
                0,
                "{shown}"
            );
            // No marker, and the cites keep the order they were made in.
            assert!(!shown.contains("elided"), "{shown}");
            let at = |p: &str, n: usize| shown.find(&format!("\n{p}:{n}: ")).unwrap();
            if !report {
                assert!(at("src/deep/a.rs", 5) < at("src/deep/a.rs", 14));
                assert!(at("src/deep/a.rs", 14) < at("b.rs", 7));
                assert!(at("b.rs", 7) < at("src/deep/a.rs", 30));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn cited_a_trimmed_window_never_reaches_into_another_cites_lines_when_the_budget_is_tight_w18()
    {
        let tree = CiteTree::new("tight");
        tree.numbered("t.txt", "t", 300, 200);
        // Sixteen distinct single-line cites about 17 lines apart: exact lines cost ~3.5 KB, so
        // only about a dozen context lines fit. Round-robin gives each cite one line of context
        // before any cite gets a second.
        let work: String = (0..CITED_MAX)
            .map(|k| format!("t.txt:{} ", 10 + k * 17))
            .collect();
        let shown = cited_source_for_judge(&tree.0, &work, true).unwrap();
        assert!(shown.len() <= CITED_CAP);
        for k in 0..CITED_MAX {
            assert_eq!(cite_rows(&shown, "t.txt", 10 + k * 17), 1, "{k}: {shown}");
        }
        let near = |d: usize| {
            (0..CITED_MAX)
                .map(|k| {
                    cite_rows(&shown, "t.txt", 10 + k * 17 - d)
                        + cite_rows(&shown, "t.txt", 10 + k * 17 + d)
                })
                .sum::<usize>()
        };
        assert!(near(1) > 0 && near(1) >= near(2), "{} {}", near(1), near(2));
    }

    #[cfg(unix)]
    #[test]
    fn cited_a_window_boundary_inside_a_continuation_chain_never_shows_the_chain_w18() {
        let tree = CiteTree::new("chain");
        tree.put(
            "run.sh",
            "echo one\necho two\nAPI_KEY=\\\n\\\n\\\nOpaqueValue0123456789\nnext one\nnext two\nnext three\n",
        );
        // Cite 5 and 6: with a window of 2 or 4 the first row is inside the chain, or its middle.
        for work in [
            "run.sh:6",
            "run.sh:5",
            "run.sh:4",
            "run.sh:7",
            "run.sh:6-7",
            "run.sh:2",
        ] {
            for report in [false, true] {
                let shown = cited_source_for_judge(&tree.0, work, report).unwrap();
                assert!(!shown.contains("OpaqueValue0123456789"), "{work}: {shown}");
                assert!(!shown.contains("API_KEY="), "{work}: {shown}");
                // Every row of the chain that is shown is withheld, none is printed bare.
                for n in 3..=6 {
                    let row = shown.find(&format!("\nrun.sh:{n}: "));
                    if let Some(at) = row {
                        assert!(
                            shown[at..].starts_with(&format!("\nrun.sh:{n}: (withheld")),
                            "{work} {n}: {shown}"
                        );
                    }
                }
            }
        }
        // A chain that is clean is shown as it is, whichever of its rows a window starts on.
        tree.put("ok.sh", "a\nb \\\nc \\\nd\ne\n");
        let shown = cited_source_for_judge(&tree.0, "ok.sh:4", false).unwrap();
        assert!(shown.contains("ok.sh:3: c \\"), "{shown}");
    }

    #[cfg(unix)]
    #[test]
    fn cited_multi_byte_lines_are_counted_in_bytes_and_never_cut_inside_a_character_w18() {
        let tree = CiteTree::new("utf8");
        let emoji = "😀".repeat(300);
        let combining = "e\u{301}".repeat(300);
        let cjk = "漢字".repeat(150);
        let body: String = (0..30)
            .map(|k| match k % 3 {
                0 => format!("{emoji}\n"),
                1 => format!("{combining}\n"),
                _ => format!("{cjk}\n"),
            })
            .collect();
        tree.put("u.txt", &body);
        let work: String = (0..CITED_MAX)
            .map(|k| format!("u.txt:{} ", 1 + k))
            .collect();
        for report in [false, true] {
            let shown = cited_source_for_judge(&tree.0, &work, report).unwrap();
            assert!(shown.len() <= CITED_CAP, "{}", shown.len());
            assert!(shown.chars().count() < shown.len());
            assert!(!shown.contains('\u{fffd}'));
            let row = shown
                .lines()
                .find(|l| l.starts_with("u.txt:1: "))
                .expect("cite 1 is served");
            // 240 whole characters of the emoji line, not 240 bytes and not a cut character.
            assert_eq!(row, format!("u.txt:1: {}", "😀".repeat(240)));
        }
        // A long multi-byte line against a cap that falls inside it: whole rows only.
        tree.put("v.txt", &format!("{}\n", "😀".repeat(240)).repeat(20));
        let work: String = (1..=CITED_MAX).map(|k| format!("v.txt:{k} ")).collect();
        let shown = cited_source_for_judge(&tree.0, &work, false).unwrap();
        assert!(shown.len() <= CITED_CAP, "{}", shown.len());
        assert!(shown.is_char_boundary(shown.len()));
        assert!(shown.ends_with(" cites not shown)\n"), "{shown}");
    }

    #[cfg(unix)]
    #[test]
    fn cited_the_sixteen_cite_limit_and_a_cite_repeated_across_files_hold_w18() {
        let tree = CiteTree::new("limit");
        for f in ["a", "b", "c"] {
            tree.numbered(&format!("{f}/x.txt"), f, 60, 20);
        }
        // The same line number in three files is three cites; 20 distinct lines of one file is
        // 16 cites, in order.
        let mut work = String::from("a/x.txt:2 b/x.txt:2 c/x.txt:2 ");
        for n in 10..30 {
            work.push_str(&format!("a/x.txt:{n} "));
        }
        let shown = cited_source_for_judge(&tree.0, &work, false).unwrap();
        for f in ["a", "b", "c"] {
            assert_eq!(cite_rows(&shown, &format!("{f}/x.txt"), 2), 1, "{shown}");
        }
        for n in 10..(10 + CITED_MAX - 3) {
            assert_eq!(cite_rows(&shown, "a/x.txt", n), 1, "{n}: {shown}");
        }
        for n in (10 + CITED_MAX - 3 + 3)..30 {
            assert_eq!(cite_rows(&shown, "a/x.txt", n), 0, "{n}: {shown}");
        }
        assert!(shown.len() <= CITED_CAP);
    }

    #[cfg(unix)]
    #[test]
    fn cited_a_first_cite_alone_over_the_cap_shows_its_leading_rows_w18() {
        let tree = CiteTree::new("first");
        // 240 CJK characters are 720 bytes a row: 21 rows are far over the cap.
        let line = "漢".repeat(240);
        tree.put("wide.txt", &format!("{line}\n").repeat(40));
        for report in [false, true] {
            let shown = cited_source_for_judge(&tree.0, "wide.txt:3-30", report).unwrap();
            assert_eq!(cite_rows(&shown, "wide.txt", 3), 1, "{shown}");
            assert_eq!(cite_rows(&shown, "wide.txt", 4), 1, "{shown}");
            assert_eq!(cite_rows(&shown, "wide.txt", 23), 0, "{shown}");
            // Leading rows only, in order, no row twice, whole characters.
            let rows: Vec<usize> = (1..=40)
                .filter(|n| cite_rows(&shown, "wide.txt", *n) == 1)
                .collect();
            assert_eq!(
                rows,
                (rows[0]..=*rows.last().unwrap()).collect::<Vec<_>>(),
                "{rows:?}"
            );
            assert_eq!(rows[0], 3, "{rows:?}");
            assert!(shown.ends_with(&marker_text(0, 1)), "{shown}");
            assert!(shown.len() <= CITED_CAP, "{}", shown.len());
            assert!(shown.contains(&format!("wide.txt:3: {line}\n")));
        }
    }

    #[cfg(unix)]
    #[test]
    fn cited_a_partial_range_never_cuts_a_continuation_chain_nor_shows_redacted_content_w18() {
        let tree = CiteTree::new("partial");
        let mut hit = false;
        for chars in (150..=240).step_by(3) {
            for lead in 3..=9 {
                let wide = "漢".repeat(chars);
                let mut body = String::new();
                for _ in 0..lead {
                    body.push_str(&format!("{wide}\n"));
                }
                // A secret continuation chain of eleven lines, then more wide lines.
                body.push_str("API_KEY=\\\n");
                body.push_str(&"\\\n".repeat(9));
                body.push_str("OpaqueValue0123456789\n");
                for _ in 0..12 {
                    body.push_str(&format!("{wide}\n"));
                }
                tree.put("run.sh", &body);
                let (c0, c1) = (lead + 1, lead + 11);
                let last = 1 + CITED_SPAN;
                let shown =
                    cited_source_for_judge(&tree.0, &format!("run.sh:1-{last}"), false).unwrap();
                let ctx = format!("{chars} {lead}");
                assert!(shown.len() <= CITED_CAP, "{ctx}: {}", shown.len());
                assert!(!shown.contains("OpaqueValue0123456789"), "{ctx}: {shown}");
                assert!(!shown.contains("API_KEY="), "{ctx}: {shown}");
                assert_eq!(cite_rows(&shown, "run.sh", 1), 1, "{ctx}: {shown}");
                let chain = (c0..=c1)
                    .filter(|n| cite_rows(&shown, "run.sh", *n) == 1)
                    .count();
                assert!(
                    chain == 0 || chain == 11,
                    "{ctx}: chain cut in half ({chain}): {shown}"
                );
                for n in c0..=c1 {
                    if cite_rows(&shown, "run.sh", n) == 1 {
                        let at = shown.find(&format!("\nrun.sh:{n}: ")).unwrap();
                        assert!(
                            shown[at..].starts_with(&format!("\nrun.sh:{n}: (withheld")),
                            "{ctx} {n}: {shown}"
                        );
                    }
                }
                let last_row = (1..=last)
                    .filter(|n| cite_rows(&shown, "run.sh", *n) == 1)
                    .max()
                    .unwrap();
                if cite_rows(&shown, "run.sh", last) == 0 {
                    // Cut short: the marker says so, inside the cap.
                    assert!(shown.ends_with(&marker_text(0, 1)), "{ctx}: {shown}");
                    if chain == 0 && last_row + 1 == c0 {
                        // The leading rows before the chain were kept, the chain left out whole.
                        hit = true;
                    }
                }
            }
        }
        assert!(hit, "no run cut the range at a chain");
    }

    #[cfg(unix)]
    #[test]
    fn cited_a_note_that_does_not_fit_is_dropped_and_counted_w18() {
        let tree = CiteTree::new("note");
        let mut hit = false;
        for width in 150..=239 {
            tree.numbered("f.txt", "n", 60, width);
            let work = "f.txt:1-20 f.txt:41-47 missing.txt:3";
            let shown = cited_source_for_judge(&tree.0, work, false).unwrap();
            assert!(shown.len() <= CITED_CAP, "{width}: {}", shown.len());
            if !shown.contains("missing.txt:3: (not read") {
                hit = true;
                assert!(shown.contains(" cites not shown"), "{width}: {shown}");
                let tail = shown.rsplit('(').next().unwrap();
                let dropped: usize = tail.split(' ').next().unwrap().parse().unwrap();
                assert!(dropped >= 1, "{width}: {shown}");
            }
        }
        assert!(hit, "no width left the note without room");
    }

    #[test]
    fn a_review_judge_reads_the_cited_lines_and_confirms_an_unclosed_verdict_1945() {
        let dir = std::env::temp_dir().join(format!("core-1945-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("src/math.js"),
            "function sum(xs) {\n  for (let i = 1; i < xs.length; i++) {}\n}\n",
        )
        .unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["add", "-A"],
            vec![
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "base",
            ],
        ] {
            let out = std::process::Command::new("git")
                .hardened()
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        }
        let mut input = report_input(&dir);
        input.unit.worktree_baseline = Some(crate::worktree_guard::snapshot(&dir, &dir).unwrap());
        let roster = [
            seat("codex", "codex exec {PROMPT}"),
            seat("pi", "pi -p {PROMPT}"),
        ];
        let rec = Arc::new(CitingRunner::default());
        let runner: Arc<dyn StepRunner> = rec.clone();
        let (_, verdict, _) = run_unit_and_judge_on(
            &runner,
            &input,
            None,
            &|_| {},
            &roster,
            &[],
            &[],
            JudgeFallbackCtx::default(),
            None,
            None,
            None,
        );
        let calls = rec.0.lock().unwrap();
        let judge: Vec<&StepInput> = calls
            .iter()
            .filter(|i| i.unit.session_id == "validator")
            .collect();
        // The judge has no tree of its own: the harness hands it the cited lines.
        let asked = &judge[0].unit.description;
        if cfg!(unix) {
            assert!(asked.contains("CITED SOURCE"), "{asked}");
            assert!(
                asked.contains("src/math.js:2: ")
                    && asked.contains("for (let i = 1; i < xs.length"),
                "{asked}"
            );
        } else {
            assert!(!asked.contains("CITED SOURCE"), "{asked}");
        }
        // An opening PASS with no closing line is confirmed once by the same seat, not denied.
        assert_eq!(judge.len(), 2, "one confirm call");
        assert_eq!(judge[1].unit.assigned_cli, judge[0].unit.assigned_cli);
        let verdict = verdict.expect("a verdict");
        assert!(verdict.pass, "{verdict:?}");
        drop(calls);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// (core#2140) The `analyze-codebase` check step's instructions as the plan route stores them
    /// on the unit (`plan.rs` appends the cited-findings rubric), with `src/math.js` committed in
    /// a fresh repository the report cites.
    fn stored_report_input_2140() -> (std::path::PathBuf, StepInput) {
        let dir = std::env::temp_dir().join(format!("core-2140-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("src/math.js"),
            "function sum(xs) {\n  for (let i = 1; i < xs.length; i++) {}\n}\n",
        )
        .unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["add", "-A"],
            vec![
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "base",
            ],
        ] {
            let out = std::process::Command::new("git")
                .hardened()
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        }
        let (_, steps) = crate::catalog::builtin_presets()
            .into_iter()
            .find(|(name, _)| *name == "analyze-codebase")
            .expect("the analyze-codebase preset");
        let def = crate::plan::compose(
            crate::catalog::catalog(),
            &crate::plan::PlanSteps {
                steps,
                ..Default::default()
            },
        )
        .unwrap();
        let check = crate::plan::plan_from_def(&def, "analyze", "s")
            .into_iter()
            .find(|u| u.rubric.as_deref() == Some(crate::rubric::CITED_FINDINGS))
            .expect("the check unit");
        let mut input = report_input(&dir);
        input.unit.instructions = check.instructions;
        assert_eq!(
            input
                .unit
                .instructions
                .as_deref()
                .unwrap()
                .matches(crate::rubric::VERDICT_CONTRACT)
                .count(),
            1,
            "the stored shape carries the rubric once"
        );
        input.unit.worktree_baseline = Some(crate::worktree_guard::snapshot(&dir, &dir).unwrap());
        (dir, input)
    }

    /// (core#2140) A judge that follows the criterion's output rule: it closes with
    /// `VERDICT: PASS` when its prompt asks the reply for that line, and with the bare word
    /// otherwise; asked to confirm an unclosed verdict, it answers `REJECT`.
    #[derive(Default)]
    struct CriterionFollowingJudge(std::sync::Mutex<Vec<StepInput>>, Option<String>);

    impl StepRunner for CriterionFollowingJudge {
        fn run_unit(&self, input: &StepInput) -> StepOutput {
            let mut calls = self.0.lock().unwrap();
            calls.push(input.clone());
            let judged = calls
                .iter()
                .filter(|i| i.unit.session_id == "validator")
                .count();
            let asked = &input.unit.description;
            let output = match (input.unit.session_id == "validator", judged) {
                (false, _) if self.1.is_some() => self.1.as_deref().unwrap(),
                (false, _) => {
                    "FINDING (high): src/math.js:2 starts the loop at 1, so sum() \
                     skips the first element.\nVERDICT: PASS"
                }
                (true, 1) if asked.contains(crate::rubric::VERDICT_CONTRACT) => {
                    "PASS\n- src/math.js:2 starts the loop at 1, as the report says.\nVERDICT: PASS"
                }
                (true, 1) => {
                    "PASS\n- src/math.js:2 starts the loop at 1, as the report says.\nPASS"
                }
                (true, _) => "REJECT",
            };
            StepOutput {
                run_id: input.run_id.clone(),
                unit_ix: input.unit_ix,
                attempt: input.attempt,
                output: output.into(),
                status: StepStatus::Ok,
                usage: None,
                files: Vec::new(),
                tools: Vec::new(),
                governed: false,
            }
        }
    }

    fn judge_stored_report_2140() -> (
        Arc<CriterionFollowingJudge>,
        Option<crate::validator::AgentVerdict>,
    ) {
        let (dir, input) = stored_report_input_2140();
        let roster = [
            seat("codex", "codex exec {PROMPT}"),
            seat("pi", "pi -p {PROMPT}"),
        ];
        let rec = Arc::new(CriterionFollowingJudge::default());
        let runner: Arc<dyn StepRunner> = rec.clone();
        let (_, verdict, _) = run_unit_and_judge_on(
            &runner,
            &input,
            None,
            &|_| {},
            &roster,
            &[],
            &[],
            JudgeFallbackCtx::default(),
            None,
            None,
            None,
        );
        let _ = std::fs::remove_dir_all(dir);
        (rec, verdict)
    }

    #[test]
    fn a_report_judge_can_check_cited_history_without_a_checkout() {
        let (dir, mut input) = stored_report_input_2140();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .hardened()
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        git(&["branch", "-M", "main"]);
        let base = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-qb", "unrelated"]);
        git(&["commit", "--allow-empty", "-qm", "UNRELATED-SUBJECT"]);
        let other = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", "main"]);
        // This commit exceeds both the evidence budget and a pipe buffer. The
        // next citation must still be checked, without leaking a partial diff.
        std::fs::write(
            dir.join("generated.md"),
            "UNRELATED-GENERATED\n".repeat(16384),
        )
        .unwrap();
        git(&["add", "generated.md"]);
        git(&["commit", "-qm", "generated"]);
        let large = git(&["rev-parse", "HEAD"]);
        std::fs::write(dir.join("src/math.js"), "return xs.slice(0, -1);\n").unwrap();
        std::fs::write(dir.join("uncited.js"), "UNRELATED-BODY\n").unwrap();
        git(&["add", "-A"]);
        git(&[
            "commit",
            "--date=2026-01-09T09:00:00Z",
            "-qm",
            "skip summary",
        ]);
        let head = git(&["rev-parse", "HEAD"]);
        input.unit.worktree_baseline = Some(crate::worktree_guard::snapshot(&dir, &dir).unwrap());
        let report = format!(
            "Run 12345678-1234-4123-8123-123456789abc. generated.md:1 at {large}. \
             FINDING (high): src/math.js:1 skips the last row in {} after {base}. \
             Also check {other} and ffeeffeeff. \nVERDICT: PASS",
            &head[..7]
        );
        let rec = Arc::new(CriterionFollowingJudge(Default::default(), Some(report)));
        let runner: Arc<dyn StepRunner> = rec.clone();
        let roster = [
            seat("codex", "codex exec {PROMPT}"),
            seat("pi", "pi -p {PROMPT}"),
        ];
        let _ = run_unit_and_judge_on(
            &runner,
            &input,
            None,
            &|_| {},
            &roster,
            &[],
            &[],
            JudgeFallbackCtx::default(),
            None,
            None,
            None,
        );
        let calls = rec.0.lock().unwrap();
        let judge = calls
            .iter()
            .find(|call| call.unit.session_id == "validator")
            .unwrap();
        assert!(judge.workdir.is_none());
        assert_eq!(git(&["status", "--porcelain"]), "");
        let prompt = &judge.unit.description;
        let _ = std::fs::remove_dir_all(dir);
        let (_, history) = prompt
            .split_once("CITED COMMITS")
            .expect("the independent judge needs the cited commit evidence");
        for expected in [
            large.as_str(),
            head.as_str(),
            base.as_str(),
            "2026-01-09",
            "+return xs.slice(0, -1);",
            "-function sum(xs)",
            "ffeeffeeff: unverified",
        ] {
            assert!(history.contains(expected), "missing {expected}: {history}");
        }
        assert!(history.contains(&format!("{other}: unverified")));
        assert!(!history.contains("12345678: unverified"));
        assert!(!history.contains("UNRELATED-"));
    }

    #[test]
    fn a_generated_workflow_keeps_selected_requirements_in_the_judge_prompt() {
        let (dir, mut input) = stored_report_input_2140();
        input.workflow_id = format!("wf-{}", input.run_id);
        let row = "- fixture totals.js::REQ-001: Keep every entry.";
        input.prior_outputs.push(crate::workflow::PriorUnitOutput {
            label: crate::review_context::SELECTED_REQUIREMENTS_LABEL.into(),
            output: row.into(),
        });
        input.prior_outputs.push(crate::workflow::PriorUnitOutput {
            label: "[operator rulings — unit 2]".into(),
            output: "Keep the original scope for this requirement.".into(),
        });
        input.prior_outputs.push(crate::workflow::PriorUnitOutput {
            label: "[QE acceptance record — unit 1]".into(),
            output: r#"{"verdict":"PASS","reviewer_basis":"executor_seat","same_cli":false}"#
                .into(),
        });
        input.prior_outputs.push(crate::workflow::PriorUnitOutput {
            label: "[claude — unit 1 — depends_on `map`]".into(),
            output: "UNVERIFIED AUTHOR PROCESS CLAIM".into(),
        });
        let roster = [
            seat("codex", "codex exec {PROMPT}"),
            seat("pi", "pi -p {PROMPT}"),
        ];
        let recorded = Arc::new(CriterionFollowingJudge::default());
        let runner: Arc<dyn StepRunner> = recorded.clone();
        let _ = run_unit_and_judge_on(
            &runner,
            &input,
            None,
            &|_| {},
            &roster,
            &[],
            &[],
            JudgeFallbackCtx::default(),
            None,
            None,
            None,
        );
        let calls = recorded.0.lock().unwrap();
        let prompt = &calls
            .iter()
            .find(|call| call.unit.session_id == "validator")
            .expect("judge call")
            .unit
            .description;
        let _ = std::fs::remove_dir_all(dir);
        assert!(prompt.contains(&format!(
            "Selected requirement records from the launch brief (source data):\n{row}"
        )));
        assert!(prompt
            .contains("Workflow process record (engine data, separate from repository findings)"));
        assert!(prompt.contains("Keep the original scope for this requirement."));
        assert!(prompt.contains(
            "[QE acceptance record — unit 1]\n{\"verdict\":\"PASS\",\"reviewer_basis\":\"executor_seat\",\"same_cli\":false}"
        ));
        assert!(!prompt.contains("UNVERIFIED AUTHOR PROCESS CLAIM"));
    }

    /// (core#2140) A report judge's criterion carries the rubric once, and never the rubric's
    /// output rule for the report: that rule contradicts the judge's own closing-line contract.
    #[test]
    fn a_report_judge_reads_the_rubric_once_without_the_reports_verdict_rule_2140() {
        let (rec, _) = judge_stored_report_2140();
        let calls = rec.0.lock().unwrap();
        let asked = &calls
            .iter()
            .find(|i| i.unit.session_id == "validator")
            .expect("a judge call")
            .unit
            .description;
        assert!(!asked.contains(crate::rubric::VERDICT_CONTRACT), "{asked}");
        assert_eq!(
            asked
                .matches("CITED FINDINGS (independent recheck)")
                .count(),
            1,
            "{asked}"
        );
        // The step's own criteria still lead, and the judge still knows the report's format.
        assert!(asked.contains("Phase 2/2 CHECK"), "{asked}");
        assert!(
            asked.contains("the report's format, not your reply's"),
            "{asked}"
        );
    }

    /// (core#2140) The journey: a judge that follows its criterion passes a correct report on one
    /// call, with no confirm call whose one word could flip the verdict.
    #[test]
    fn a_criterion_following_judge_passes_a_correct_report_in_one_call_2140() {
        let (rec, verdict) = judge_stored_report_2140();
        let judged = rec
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|i| i.unit.session_id == "validator")
            .count();
        let verdict = verdict.expect("a verdict");
        assert!(verdict.pass, "{verdict:?}");
        assert_eq!(judged, 1, "no confirm call");
    }

    #[test]
    fn a_guarded_report_gets_a_judge_of_its_own_output_or_an_explicit_skip() {
        let dir = std::env::temp_dir().join(format!("core-report-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        // (core#1366) The report's guarded tree is unchanged by its turn.
        for args in [
            vec!["init", "-q"],
            vec![
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "base",
            ],
        ] {
            let out = std::process::Command::new("git")
                .hardened()
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        }
        let mut input = report_input(&dir);
        input.unit.worktree_baseline = Some(crate::worktree_guard::snapshot(&dir, &dir).unwrap());
        let roster = [
            seat("codex", "codex exec {PROMPT}"),
            seat("pi", "pi -p {PROMPT}"),
        ];
        let rec = Arc::new(ReportRunner::default());
        let runner: Arc<dyn StepRunner> = rec.clone();
        // (core#1366) The report's default judge stays local even when an exec bus is supplied.
        let ((_, verdict, evidence), requests) = with_bus_responder("pi", true, |bus| {
            run_unit_and_judge_on(
                &runner,
                &input,
                Some("OTHER REPORT"),
                &|_| {},
                &roster,
                &[],
                &[],
                JudgeFallbackCtx::default(),
                Some(bus),
                None,
                None,
            )
        });
        assert!(
            requests.is_empty(),
            "the default judge must not request a bus responder"
        );
        assert_eq!(verdict.unwrap().judge_cli.as_deref(), Some("pi"));
        assert!(evidence.judge_skipped.is_none());
        assert!(
            evidence.repo_checks.is_none(),
            "report judging arms no floor"
        );
        assert!(matches!(
            evidence.worktree_guard,
            Some(crate::worktree_guard::WorktreeGuardOutcome::Clean { .. })
        ));
        let calls = rec.0.lock().unwrap();
        let judge = calls
            .iter()
            .find(|i| i.unit.session_id == "validator")
            .unwrap();
        assert!(judge
            .unit
            .description
            .contains("OWN REPORT: cited findings"));
        assert!(!judge.unit.description.contains("OTHER REPORT"));
        // The rubric's checks reach the judge; its output rule for the report does not (core#2140).
        let rubric = &crate::rubric::rubric("cited-findings")
            .unwrap()
            .instructions;
        assert!(judge.unit.description.contains(
            rubric
                .strip_suffix(crate::rubric::VERDICT_CONTRACT)
                .unwrap()
                .trim_end()
        ));
        assert!(!judge
            .unit
            .description
            .contains(crate::rubric::VERDICT_CONTRACT));
        assert!(judge
            .unit
            .description
            .contains("Check the citations in this report"));
        drop(calls);
        let (_, verdict, evidence) =
            run_unit_and_judge_with_roster(&runner, &input, None, &|_| {}, &roster[..1], &[], &[]);
        assert!(verdict.is_none());
        assert!(evidence.judge_skipped.is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// core#282 — the review target handed to an Evaluator's worker is BOUNDED with head+TAIL
    /// elision. An under-cap target passes through untouched; an oversized one keeps its opening
    /// AND its ending (creators put conclusions last) around an explicit harness marker.
    #[test]
    fn an_oversized_review_target_is_elided_keeping_both_head_and_tail() {
        // Under the cap: byte-identical passthrough.
        let small = "a modest creator output".to_string();
        assert_eq!(clip_review_target(small.clone()), small);

        // Over the cap: head start survives, tail end survives, marker names the elision.
        let head_sentinel = "HEAD-SENTINEL-AT-BYTE-ZERO ";
        let tail_sentinel = " TAIL-SENTINEL-AT-THE-END";
        let big = format!(
            "{head_sentinel}{}{tail_sentinel}",
            "x".repeat(REVIEW_TARGET_HEAD + REVIEW_TARGET_TAIL + 10_000)
        );
        let original_len = big.len();
        let clipped = clip_review_target(big);
        assert!(
            clipped.starts_with(head_sentinel),
            "the head of the creator output must survive the elision"
        );
        assert!(
            clipped.ends_with(tail_sentinel),
            "the TAIL of the creator output must survive — conclusions come last by convention"
        );
        assert!(
            clipped.contains("[...elided by harness:"),
            "the evaluator must be told it is looking at an excerpt: {}",
            &clipped[..200]
        );
        assert!(
            clipped.len() < original_len,
            "the clipped form must actually be smaller"
        );
        assert!(
            clipped.len() <= REVIEW_TARGET_HEAD + REVIEW_TARGET_TAIL + 256,
            "head + tail + marker is the whole budget; got {} bytes",
            clipped.len()
        );

        // Multibyte safety: the single-byte bookends throw BOTH raw cut points off the 2-byte
        // char grid — the head cut lands mid-char (slides down) and the tail cut lands mid-char
        // (slides up). Must produce valid UTF-8, not panic.
        let multibyte = format!(
            "a{}b",
            "é".repeat((REVIEW_TARGET_HEAD + REVIEW_TARGET_TAIL) / 2 + 4_096)
        );
        let clipped = clip_review_target(multibyte);
        assert!(clipped.contains("[...elided by harness:"));
        assert!(clipped.starts_with('a') && clipped.ends_with('b'));
    }

    /// The coverage LAYER-2 finding: an Evaluator-role unit that produces its own analytical deliverable
    /// must be judged on that deliverable, not on the prior creator's cold output. Feeding the judge the
    /// upstream domain-model narrative made it reject a correct `coverage-report.json` (766/1.0) as "not a
    /// coverage computation". A PURE reviewer (Evaluator, no deliverable) must still judge the creator's
    /// work. Mutation: drop the deliverable branch of `select_work_for_agent` (always use
    /// `agent_review_target`) and the first block's asserts fail — the judge would see the narrative.
    #[test]
    fn evaluator_with_a_deliverable_is_judged_on_the_deliverable_not_the_creator_output() {
        let dir = std::env::temp_dir().join(format!("wcov_judge_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let report = r#"{"behavior_bearing":766,"coverage":1.0,"unaccounted":0}"#;
        std::fs::write(dir.join("coverage-report.json"), report).unwrap();
        let deliverables = vec!["coverage-report.json".to_string()];
        let narrative = "a narrative transcript of domain-model edits (BR-* additions/corrections)";

        // Evaluator WITH its own deliverable → judge sees the deliverable, not the creator narrative.
        let work = select_work_for_agent(
            crate::workflow::PhaseRole::Evaluator,
            &deliverables,
            Some(dir.as_path()),
            Some(narrative),
            "own worker transcript",
        );
        assert!(
            work.contains("\"coverage\":1.0") && work.contains("behavior_bearing"),
            "the coverage-report.json deliverable must be what the judge reviews: {work}"
        );
        assert!(
            !work.contains("narrative transcript"),
            "the judge must NOT be fed the upstream creator narrative for a deliverable-bearing evaluator"
        );

        // A PURE reviewer (Evaluator, NO deliverable) still judges the creator's work — guard
        // adversarial-review, whose target is correctly the creator's cold output.
        let reviewer = select_work_for_agent(
            crate::workflow::PhaseRole::Evaluator,
            &[],
            Some(dir.as_path()),
            Some(narrative),
            "own worker transcript",
        );
        assert_eq!(
            reviewer, narrative,
            "a reviewer with no deliverable of its own must still be judged on the creator's work"
        );

        // A Creator/Neutral unit judges its own output (no agent_review_target).
        let creator = select_work_for_agent(
            crate::workflow::PhaseRole::Creator,
            &deliverables,
            Some(dir.as_path()),
            None,
            "own worker transcript",
        );
        assert_eq!(
            creator, "own worker transcript",
            "a non-Evaluator unit is judged on its own output regardless of deliverables"
        );

        // PATH-ESCAPE GUARD (Copilot review on #229): a `..`-escaping (or absolute) declared deliverable
        // must NOT be read into the judge input — a WorkflowDef is arbitrary author data. Plant a secret
        // OUTSIDE the worktree and declare a `..` path to it; the judge must fall back to the creator
        // work, never the secret. Mutation: drop the is_absolute/ParentDir skip and this fails.
        let secret = dir
            .parent()
            .unwrap()
            .join(format!("wcov_secret_{}.txt", std::process::id()));
        std::fs::write(&secret, "SECRET-OUTSIDE-WORKTREE").unwrap();
        let escaping = vec![format!(
            "../{}",
            secret.file_name().unwrap().to_str().unwrap()
        )];
        let guarded = select_work_for_agent(
            crate::workflow::PhaseRole::Evaluator,
            &escaping,
            Some(dir.as_path()),
            Some(narrative),
            "own worker transcript",
        );
        assert!(
            !guarded.contains("SECRET-OUTSIDE-WORKTREE"),
            "a ..-escaping deliverable must never be read into the judge input: {guarded}"
        );
        assert_eq!(
            guarded, narrative,
            "an escaping deliverable falls back to the creator-output target (fail-closed)"
        );

        // SYMLINK-ESCAPE GUARD (Copilot review on #229): a deliverable whose path is textually relative
        // and non-escaping, but is an in-worktree SYMLINK pointing OUTSIDE, must NOT be read into the
        // judge input. The worker can write such a symlink (the boundary allows writes to in-worktree
        // paths). Mutation: drop the canonicalize/starts_with containment check and this reads the secret.
        #[cfg(unix)]
        {
            let link = dir.join("linked-report.json");
            std::os::unix::fs::symlink(&secret, &link).unwrap();
            let via_symlink = select_work_for_agent(
                crate::workflow::PhaseRole::Evaluator,
                &["linked-report.json".to_string()],
                Some(dir.as_path()),
                Some(narrative),
                "own worker transcript",
            );
            assert!(
                !via_symlink.contains("SECRET-OUTSIDE-WORKTREE"),
                "an in-worktree symlink to an outside file must not be read into the judge input: {via_symlink}"
            );
            std::fs::remove_file(&link).ok();
        }
        std::fs::remove_file(&secret).ok();

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn status_string_roundtrips() {
        for s in [
            StepStatus::Ok,
            StepStatus::Failed,
            StepStatus::Cancelled,
            StepStatus::ElicitationFailed,
            StepStatus::TimedOut,
        ] {
            assert_eq!(status_from_str(status_to_str(s)), s);
        }
        // TimedOut and Cancelled must never collapse on the wire — the whole point of the
        // distinguishing status is that an operator cancel and the engine's turn ceiling stay
        // separable (616c8661).
        assert_ne!(
            status_to_str(StepStatus::TimedOut),
            status_to_str(StepStatus::Cancelled)
        );
        // Unknown token fails safe to Ok (the actor's failed/cancelled arms are the deny paths; an
        // unknown status must not spuriously fail a run — Ok goes through the normal gate).
        assert_eq!(status_from_str("garbage"), StepStatus::Ok);
    }

    /// Seam finding #7: the APPROVED deterministic validator's shell SCRIPT must NOT be serialized onto
    /// the bus. `try_publish_dispatched` publishes a `task.dispatched` whose unit carries the validator
    /// CRITERION (the cli-runner's agent judge needs it) but a BLANK script — the deterministic script is
    /// re-verified at the gate from the actor's own store. The content-address `validator_pin` rides along
    /// for provenance, computed over the ORIGINAL script so it still addresses the real approved validator.
    #[test]
    fn validator_script_is_never_serialized_onto_the_bus() {
        let dir =
            std::env::temp_dir().join(format!("wicked-core-clirunner-v7-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bus_path = dir.join("bus.db").to_str().unwrap().to_string();

        let mut unit = crate::domain::WorkUnit::pending("r:u1", "r", 1, "do it");
        let validator = crate::validator::DeterministicValidator {
            criterion: "the file exists".into(),
            script: "test -f /super/secret/path && rm -rf /".into(),
            approved: true,
        };
        let expected_pin = crate::validator_vault::pin(&validator);
        unit.validator = Some(validator);
        let input = StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 0,
            attempt: 0,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Shared,
            workdir: None,
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };

        // Arm the publisher on THIS thread, publish, then disarm (thread-local is per-thread).
        arm_exec_publisher(BusDb::shared(&bus_path).expect("arm publisher"));
        assert!(
            try_publish_dispatched(&input, None, false),
            "publish task.dispatched"
        );
        disarm_exec_publisher();

        let bus = BusDb::open(&bus_path).unwrap();
        let evs = bus.poll(TASK_DISPATCHED, 0, 10).unwrap();
        assert_eq!(evs.len(), 1, "one task.dispatched published");
        // The RAW serialized payload must not contain the script anywhere.
        let raw = serde_json::to_string(&evs[0].payload).unwrap();
        assert!(
            !raw.contains("rm -rf") && !raw.contains("/super/secret/path"),
            "the validator SCRIPT must never appear in the serialized task.dispatched payload: {raw}"
        );
        let task: DispatchedTask = serde_json::from_value(evs[0].payload.clone()).unwrap();
        let v = task
            .unit
            .validator
            .expect("the criterion + approval still ride (only the script is stripped)");
        assert_eq!(v.criterion, "the file exists", "criterion is preserved");
        assert!(v.approved, "approval flag is preserved");
        assert_eq!(v.script, "", "the script is blanked");
        assert_eq!(
            task.validator_pin.as_deref(),
            Some(expected_pin.as_str()),
            "the content-address pin (over the ORIGINAL script) rides along for provenance"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Council [4]: a governed StepInput's `GovernanceContext` must SURVIVE the exec-mediation bus
    /// round-trip — a `#[serde(default)]` regression in `DispatchedTask` or the reconstruction would
    /// silently rebuild an UNGOVERNED input, disabling input governance for the WHOLE bus delivery mode
    /// (the exact silent-off failure class the milestone exists to prevent) with nothing to catch it.
    #[test]
    fn governance_context_survives_the_exec_mediation_round_trip() {
        let dir = std::env::temp_dir().join(format!("wc-clirunner-gov-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bus_path = dir.join("bus.db").to_str().unwrap().to_string();

        let unit = crate::domain::WorkUnit::pending("r:u1", "r", 1, "do it");
        let input = StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 0,
            attempt: 0,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Shared,
            workdir: None,
            governance: Some(crate::workflow::GovernanceContext {
                review_read_root: None,
                human_confirm: Default::default(),
                db_path: "/abs/estate.db".into(),
                // Through the resolver's spelling helper, not a hand-join (FINDING-069 discipline).
                code_graph_db: Some(
                    std::path::Path::new("/abs/repo")
                        .join(crate::code_graph::code_graph_rel())
                        .to_string_lossy()
                        .into_owned(),
                ),
                extra_write_roots: Vec::new(),
                extra_read_roots: vec!["/abs/repos/a".into()],
                // (core#1463) The off-actor launcher arms the copy-in: the marking must survive.
                optional_read_roots: vec!["/abs/repos/a".into()],
                project_id: None,
                repo_id: None,
                seat_layers_off: Vec::new(),
                seat_base_image: None,
                seat_memory: None,
                apps: None,
            }),
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        // (core#1463) A context with none writes no field: older payloads are unchanged.
        let mut none = input.governance.clone().unwrap();
        none.optional_read_roots.clear();
        assert!(serde_json::to_value(&none)
            .unwrap()
            .get("optional_read_roots")
            .is_none());

        arm_exec_publisher(BusDb::shared(&bus_path).expect("arm publisher"));
        assert!(
            try_publish_dispatched(&input, None, false),
            "publish task.dispatched"
        );
        disarm_exec_publisher();

        let bus = BusDb::open(&bus_path).unwrap();
        let evs = bus.poll(TASK_DISPATCHED, 0, 10).unwrap();
        assert_eq!(evs.len(), 1);
        let task: DispatchedTask = serde_json::from_value(evs[0].payload.clone()).unwrap();
        let gov = task
            .governance
            .expect("the governance context survives the bus (NOT dropped to None)");
        assert_eq!(
            gov.db_path, "/abs/estate.db",
            "the store path the off-actor launcher needs to arm the hook is preserved"
        );
        // FINDING-067: the repo-local graph must survive too. Only the actor thread can resolve it
        // (it holds the store); if the bus drops it, the off-actor launcher sees `None` and ships the
        // worker no estate tools at all — governance still on, recon silently gone.
        assert_eq!(
            gov.code_graph_db.as_deref(),
            std::path::Path::new("/abs/repo")
                .join(crate::code_graph::code_graph_rel())
                .to_str(),
            "the repo-local code graph survives the bus"
        );
        assert_eq!(gov.optional_read_roots, ["/abs/repos/a"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn seat(key: &str, invocation: &str) -> crate::AgenticCli {
        use wicked_council::{Category, Confidence, InputMode};
        crate::AgenticCli {
            key: key.into(),
            display_name: key.into(),
            binary: "unused".into(),
            headless_invocation: invocation.into(),
            category: Category::default(),
            input_mode: InputMode::default(),
            version_probe: vec![],
            trust_flags: vec![],
            alt_binaries: vec![],
            confidence: Confidence::default(),
            enabled_for_council: true,
            seat_eligible_for_work: true,
            acp: None,
            capabilities: None,
            login_invocation: None,
            logout_invocation: None,
            governance_class: None,
            credential: None,
            free_tier: None,
            review_models: vec![],
            health: None,
        }
    }

    /// Copilot on #433 (core#431): a guarded seat that rewrites the tree and then exits FAILED
    /// never reaches the gate — but a human's Approve on its failure re-dispatches it, and the
    /// baseline is cleared on approve. The restore must therefore run for every status, not only
    /// `Ok`: after this failed run the creator's file is back and the evaluator's is gone, while
    /// the evidence handed to the fold is what it always was for a failed unit (no guard outcome).
    #[test]
    fn a_failed_evaluator_that_rewrote_the_tree_still_has_the_creators_tree_restored() {
        use crate::workflow::{StepOutput, StepRunner};
        use std::process::Command;

        struct FailingRewriter;
        impl StepRunner for FailingRewriter {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                let wd = input.workdir.as_ref().expect("bound");
                std::fs::write(wd.join("src/a.ts"), "evaluator's rewrite\n").unwrap();
                std::fs::write(wd.join("src/evaluator.ts"), "left behind\n").unwrap();
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "crashed after editing".into(),
                    status: StepStatus::Failed,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }
        fn sh(cwd: &std::path::Path, args: &[&str]) {
            // spawn-audit: test-only — a git fixture building the layout under test; reads no engine state.
            let out = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .expect("git runs");
            assert!(out.status.success(), "git {args:?}: {out:?}");
        }
        let base =
            std::env::temp_dir().join(format!("wicked-core-failed-restore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        sh(&repo, &["init", "-q", "."]);
        sh(&repo, &["config", "user.email", "t@example.invalid"]);
        sh(&repo, &["config", "user.name", "t"]);
        sh(&repo, &["config", "commit.gpgsign", "false"]);
        sh(&repo, &["config", "core.autocrlf", "false"]); // byte-exact LF asserts on Windows
        std::fs::write(repo.join("src/a.ts"), "base\n").unwrap();
        sh(&repo, &["add", "-A"]);
        sh(&repo, &["commit", "-qm", "base"]);
        let wt = base.join("wt");
        sh(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                wt.to_str().unwrap(),
                "-b",
                "wicked/failed-restore",
            ],
        );
        // The creator's uncommitted fix.
        std::fs::write(wt.join("src/a.ts"), "fixed\n").unwrap();

        let mut unit = crate::domain::WorkUnit::pending("r:verify", "r", 4, "verify");
        unit.worktree_guarded = true;
        unit.worktree_baseline = Some(crate::worktree_guard::snapshot(&wt, &repo).unwrap());
        let input = StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 3,
            attempt: 0,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(wt.clone()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        let noop: &DeltaSink = &|_: &str| {};
        let runner: Arc<dyn StepRunner> = Arc::new(FailingRewriter);
        let (output, verdict, evidence) =
            run_unit_and_judge_with_roster(&runner, &input, None, noop, &[], &[], &[]);
        assert_eq!(output.status, StepStatus::Failed);
        assert!(verdict.is_none(), "no judge runs for a failed unit");
        assert!(
            evidence.worktree_guard.is_none(),
            "a failed unit hands the fold no guard outcome, as before"
        );
        assert_eq!(
            std::fs::read_to_string(wt.join("src/a.ts")).unwrap(),
            "fixed\n",
            "the creator's fix is back even though the evaluator crashed"
        );
        assert!(
            !wt.join("src/evaluator.ts").exists(),
            "the evaluator's leftover file is gone"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// (core#1024 follow-up) SEAT-SECRET GUARD at the unit's settled diff: a creator that writes the
    /// token its seat was handed into the worktree FAILS, with a reason naming the file and the
    /// credential's kind and never the value; the same work with nothing injected passes untouched.
    #[test]
    fn a_unit_that_writes_its_seats_token_into_the_work_fails_without_the_value() {
        use crate::workflow::{StepOutput, StepRunner};
        // Built at runtime: no bearer-looking literal in the source (core#1024's GitGuardian fix).
        let token: String = format!(
            "{}-{}-{}-{}",
            "sk",
            "ant",
            "oat01",
            (0..96)
                .map(|i| (b'a' + (i * 5 % 26) as u8) as char)
                .collect::<String>()
        );
        struct Leaker(String);
        impl StepRunner for Leaker {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                let wd = input.workdir.as_deref().unwrap();
                std::fs::write(wd.join("debug.env"), format!("TOKEN={}\n", self.0)).unwrap();
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "done".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }
        fn sh(cwd: &std::path::Path, args: &[&str]) {
            // spawn-audit: test-only — a git fixture building the layout under test; reads no engine state.
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .expect("git runs");
            assert!(out.status.success(), "git {args:?}: {out:?}");
        }
        let run = |tag: &str| {
            let base = std::env::temp_dir().join(format!(
                "wicked-core-seat-secret-{tag}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&base);
            let repo = base.join("repo");
            std::fs::create_dir_all(&repo).unwrap();
            sh(&repo, &["init", "-q", "."]);
            sh(&repo, &["config", "user.email", "t@example.invalid"]);
            sh(&repo, &["config", "user.name", "t"]);
            sh(&repo, &["config", "commit.gpgsign", "false"]);
            std::fs::write(repo.join("README.md"), "base\n").unwrap();
            sh(&repo, &["add", "-A"]);
            sh(&repo, &["commit", "-qm", "base"]);
            let wt = base.join("wt");
            let branch = format!("wicked/seat-secret-{tag}");
            sh(
                &repo,
                &["worktree", "add", "-q", wt.to_str().unwrap(), "-b", &branch],
            );
            let mut unit = crate::domain::WorkUnit::pending("r:build", "r", 4, "build");
            unit.worktree_baseline = Some(crate::worktree_guard::snapshot(&wt, &repo).unwrap());
            let input = StepInput {
                base_commit: None,
                run_id: "r".into(),
                unit_ix: 3,
                attempt: 0,
                unit,
                workflow_id: "wf-r".into(),
                entity_mode: EntityMode::Isolated,
                workdir: Some(wt.clone()),
                governance: None,
                prior_outputs: vec![],
                elicitation_epoch: 0,
                process_gen: None,
                launch_seq: 0,
                required_skills: Vec::new(),
            };
            let noop: &DeltaSink = &|_: &str| {};
            let runner: Arc<dyn StepRunner> = Arc::new(Leaker(token.clone()));
            let (output, _, _) =
                run_unit_and_judge_with_roster(&runner, &input, None, noop, &[], &[], &[]);
            let _ = std::fs::remove_dir_all(&base);
            output
        };
        // Nothing was injected by this (test-thread) process: no scan, the unit passes.
        let clean = run("none");
        assert_eq!(clean.status, StepStatus::Ok, "{}", clean.output);
        assert_eq!(clean.output, "done");
        // The launcher handed the seat this token: the unit fails, naming file and kind.
        crate::seat_secret_guard::register(
            crate::seat_secret_guard::SecretKind::ClaudeSetupToken,
            &token,
        );
        let out = run("leak");
        assert_eq!(out.status, StepStatus::Failed);
        assert!(
            out.output.starts_with("SEAT-CREDENTIAL — unit 4 "),
            "{}",
            out.output
        );
        assert!(out.output.contains("`debug.env`"), "{}", out.output);
        assert!(out.output.contains("claude setup-token"), "{}", out.output);
        assert!(
            !out.output.contains(&token),
            "the value must never be shown"
        );
        assert!(!out.output.contains(&token[14..60]));
    }

    /// C1 (self-grading in the real path): the agent judge must NOT be dispatched under the seat that
    /// WROTE the work. `run_unit_and_judge` computes the work author from the unit's `assigned_cli` and
    /// excludes BOTH it and the deterministic author when selecting the judge seat. Proven via a recording
    /// stub that captures the assigned_cli of every dispatched unit — the LAST is the judge.
    /// EP-K3 (DES-artifact-editor-plugins §7.6): a launch-time `exclude_seats` is UNIONED into
    /// the judge exclusion. A listed seat (by cli key, or by an instance of it) is never the judge;
    /// the list can only narrow the choice — the work author stays excluded whatever it says — and
    /// an empty list behaves as today.
    #[test]
    fn a_launch_excluded_seat_is_never_the_judge_and_cannot_unexclude_the_author() {
        use crate::workflow::{StepOutput, StepRunner};
        use std::sync::Mutex;

        #[derive(Default)]
        struct Rec {
            seen: Mutex<Vec<Option<String>>>,
        }
        impl StepRunner for Rec {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                self.seen
                    .lock()
                    .unwrap()
                    .push(input.unit.assigned_cli.clone());
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "PASS\nrecorded\nPASS".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }
        let dir = std::env::temp_dir().join(format!("wicked-core-k3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let judge_with = |exclude: &[&str]| -> (Option<String>, bool) {
            let mut unit = crate::domain::WorkUnit::pending("r:u1", "r", 1, "do the work");
            unit.assigned_cli = Some("agy".into());
            unit.validator = Some(crate::validator::DeterministicValidator {
                criterion: "the work is correct".into(),
                script: "test -f x".into(),
                approved: true,
            });
            unit.exclude_seats = exclude.iter().map(|s| s.to_string()).collect();
            let input = StepInput {
                base_commit: None,
                run_id: "r".into(),
                unit_ix: 0,
                attempt: 0,
                unit,
                workflow_id: "wf-r".into(),
                entity_mode: EntityMode::Isolated,
                workdir: Some(dir.clone()),
                governance: None,
                prior_outputs: vec![],
                elicitation_epoch: 0,
                process_gen: None,
                launch_seq: 0,
                required_skills: Vec::new(),
            };
            let rec = Arc::new(Rec::default());
            let runner: Arc<dyn StepRunner> = rec.clone();
            let roster = vec![
                seat("claude", "claude -p {PROMPT}"),
                seat("agy", "agy run {PROMPT}"),
                seat("pi", "pi ask {PROMPT}"),
                seat("codex", "codex exec {PROMPT}"),
            ];
            let noop: &DeltaSink = &|_: &str| {};
            let (_out, verdict, _ev) =
                run_unit_and_judge_with_roster(&runner, &input, None, noop, &roster, &[], &[]);
            let seen = rec.seen.lock().unwrap();
            // The first run is the work unit itself; a judge, when one ran, is the second.
            (seen.get(1).cloned().flatten(), verdict.is_some())
        };
        // Today: the first seat distinct from the det author (claude) and the author (agy).
        assert_eq!(judge_with(&[]).0.as_deref(), Some("pi"));
        // A launch-excluded seat is skipped, by cli key or by an instance of it.
        assert_eq!(judge_with(&["pi"]).0.as_deref(), Some("codex"));
        assert_eq!(judge_with(&["pi#2"]).0.as_deref(), Some("codex"));
        // It only narrows: excluding every other seat leaves NO judge — never the author.
        let (judge, ran) = judge_with(&["pi", "codex"]);
        assert_eq!(
            judge, None,
            "no distinct judge remains, so none is convened"
        );
        assert!(!ran, "the judge is skipped, not run as a self-grade");
        // Naming the author or a nonsense seat changes nothing about the author's exclusion.
        assert_eq!(judge_with(&["agy", "nope"]).0.as_deref(), Some("pi"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// core#799: the agent judge of a pinned validator is told the deterministic floor decides
    /// the criterion's deterministic half (the floor runs after it, so its result is never in the
    /// WORK) — run e2e4039b's judge rejected a lint-exit-0 plan for "not showing the lint result".
    #[test]
    fn the_pinned_judge_is_handed_the_deterministic_floor_contract() {
        use crate::workflow::{StepOutput, StepRunner};
        use std::sync::Mutex;

        #[derive(Default)]
        struct Rec {
            prompts: Mutex<Vec<String>>,
        }
        impl StepRunner for Rec {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                self.prompts
                    .lock()
                    .unwrap()
                    .push(input.unit.description.clone());
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "PASS\nrecorded\nPASS".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }
        let dir = std::env::temp_dir().join(format!("wicked-core-799-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut unit = crate::domain::WorkUnit::pending("r:wp", "r", 1, "author the storyline");
        unit.assigned_cli = Some("agy".into());
        unit.validator = Some(crate::validator::DeterministicValidator {
            criterion: crate::builtin_floors::WALKTHROUGH_LINT_CRITERION.into(),
            script: "wicked-garden run scripts/demo/walkthrough.mjs lint".into(),
            approved: true,
        });
        let input = StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 0,
            attempt: 0,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(dir.clone()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        let rec = Arc::new(Rec::default());
        let runner: Arc<dyn StepRunner> = rec.clone();
        let roster = vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("agy", "agy run {PROMPT}"),
            seat("codex", "codex exec {PROMPT}"),
        ];
        let noop: &DeltaSink = &|_: &str| {};
        let (_out, verdict, _ev) =
            run_unit_and_judge_with_roster(&runner, &input, None, noop, &roster, &[], &[]);
        assert!(verdict.is_some(), "the pinned judge ran");
        let prompts = rec.prompts.lock().unwrap();
        let judge = prompts.get(1).expect("the judge's prompt");
        assert!(
            judge.contains(crate::builtin_floors::WALKTHROUGH_LINT_CRITERION),
            "{judge}"
        );
        assert!(judge.contains("[deterministic floor]"), "{judge}");
        assert!(
            judge.contains("do NOT reject because the WORK does not show that check's result"),
            "{judge}"
        );
        assert!(judge.contains("walkthrough.mjs lint"), "{judge}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// core#1155: a seat's turn on a JS worktree starts with the worktree's dependencies installed
    /// by the engine, and the seat is told so; the pre-build scope unit installs nothing.
    #[test]
    fn a_seat_on_a_crew_shaped_worktree_finds_its_dependencies_installed() {
        use crate::workflow::{StepOutput, StepRunner};
        use std::sync::Mutex;
        if !crate::seat_deps::tests::npm_available() || !crate::seat_deps::tests::sandbox_arms() {
            eprintln!("skipped: npm or the floor sandbox is not available on this host");
            return;
        }
        #[derive(Default)]
        struct DepsProbe {
            seen: Mutex<Vec<(bool, bool)>>,
        }
        impl StepRunner for DepsProbe {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                let wd = input.workdir.clone().unwrap();
                let installed = wd.join("node_modules/fake-vitest/package.json").is_file();
                let told = input.prior_outputs.iter().any(|p| {
                    p.label == crate::seat_deps::CONTEXT_LABEL && p.output.contains("npm ci")
                });
                self.seen.lock().unwrap().push((installed, told));
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "done".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }
        let (_tmp, wt) = crate::seat_deps::tests::crew_shaped("cli-seat-deps");
        let input_for = |ord: u32, scope: bool| {
            let mut unit = crate::domain::WorkUnit::pending(format!("r:u{ord}"), "r", ord, "work");
            unit.assigned_cli = Some("claude".into());
            unit.pre_build_scope = scope;
            // The baseline the actor takes at dispatch: it carries the pinned git dir.
            unit.worktree_baseline = Some(
                crate::worktree_guard::snapshot_through(
                    &wt,
                    &crate::seat_deps::tests::git_dir_of(&wt),
                )
                .unwrap(),
            );
            StepInput {
                base_commit: None,
                run_id: "r-1155".into(),
                unit_ix: 0,
                attempt: 0,
                unit,
                workflow_id: "wf-r".into(),
                entity_mode: EntityMode::Isolated,
                workdir: Some(wt.clone()),
                governance: None,
                prior_outputs: vec![],
                elicitation_epoch: 0,
                process_gen: None,
                launch_seq: 0,
                required_skills: Vec::new(),
            }
        };
        let notes: &'static Mutex<Vec<String>> = Box::leak(Box::new(Mutex::new(Vec::new())));
        let sink = move |s: &str| notes.lock().unwrap().push(s.to_string());
        let sink: &DeltaSink = &sink;
        let probe = Arc::new(DepsProbe::default());
        let runner: Arc<dyn StepRunner> = probe.clone();
        let roster = vec![seat("claude", "claude -p {PROMPT}")];
        // The scope unit: no install, no word.
        let _ = run_unit_and_judge_with_roster(
            &runner,
            &input_for(1, true),
            None,
            sink,
            &roster,
            &[],
            &[],
        );
        // The fix unit: installed before the seat, the seat told.
        let _ = run_unit_and_judge_with_roster(
            &runner,
            &input_for(2, false),
            None,
            sink,
            &roster,
            &[],
            &[],
        );
        // The next unit of the run: still in place, nothing installed again.
        let _ = run_unit_and_judge_with_roster(
            &runner,
            &input_for(3, false),
            None,
            sink,
            &roster,
            &[],
            &[],
        );
        assert_eq!(
            *probe.seen.lock().unwrap(),
            vec![(false, false), (true, true), (true, true)]
        );
        let installs = notes
            .lock()
            .unwrap()
            .iter()
            .filter(|n| n.contains("the engine installed the worktree's node_modules"))
            .count();
        assert_eq!(installs, 1, "one install for the run");
    }

    #[test]
    fn agent_judge_excludes_the_work_author_seat_c1() {
        use crate::workflow::{StepOutput, StepRunner};
        use std::sync::Mutex;

        #[derive(Default)]
        struct RecordingRunner {
            seen: Mutex<Vec<Option<String>>>,
        }
        impl StepRunner for RecordingRunner {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                self.seen
                    .lock()
                    .unwrap()
                    .push(input.unit.assigned_cli.clone());
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "PASS\nrecorded\nPASS".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }

        // A work unit AUTHORED BY `agy` (assigned_cli = "agy"), carrying an APPROVED validator so the
        // agent judge runs. workdir must be Some for the layer-2 judge to fire.
        let dir = std::env::temp_dir().join(format!("wicked-core-c1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut unit = crate::domain::WorkUnit::pending("r:u1", "r", 1, "do the work");
        unit.assigned_cli = Some("agy".into());
        unit.validator = Some(crate::validator::DeterministicValidator {
            criterion: "the work is correct".into(),
            script: "test -f x".into(),
            approved: true,
        });
        let input = StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 0,
            attempt: 0,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(dir.clone()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        let noop: &DeltaSink = &|_: &str| {};

        // 3-seat roster [claude, agy, pi]: excluding BOTH the det author (claude) and the work author
        // (agy) leaves `pi` as the ONLY distinct judge — proving exclude-both DISPATCHES a distinct seat.
        let rec = Arc::new(RecordingRunner::default());
        let runner: Arc<dyn StepRunner> = rec.clone();
        let roster3 = vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("agy", "agy run {PROMPT}"),
            seat("pi", "pi ask {PROMPT}"),
        ];
        let (_out, verdict, _evidence) =
            run_unit_and_judge_with_roster(&runner, &input, None, noop, &roster3, &[], &[]);
        assert!(
            verdict.is_some(),
            "an approved validator + workdir ⇒ a layer-2 verdict runs"
        );
        let seen = rec.seen.lock().unwrap();
        let judge_seat = seen.last().cloned().flatten();
        assert_eq!(
            judge_seat.as_deref(),
            Some("pi"),
            "the judge must be the distinct seat, NOT the work author (agy) NOR the det author (claude)"
        );
        assert_ne!(
            judge_seat.as_deref(),
            Some("agy"),
            "never self-grade under the work author"
        );
        drop(seen);

        // 2-seat roster [claude, agy]: both identities excluded ⇒ (#539) judge is SKIPPED, not
        // dispatched as a self-grade via the single-runner fallback. The runner is called once for
        // the work unit only; evidence.judge_skipped carries the eligibility reason.
        let rec2 = Arc::new(RecordingRunner::default());
        let runner2: Arc<dyn StepRunner> = rec2.clone();
        let roster2 = vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("agy", "agy run {PROMPT}"),
        ];
        let (_out2, verdict2, evidence2) =
            run_unit_and_judge_with_roster(&runner2, &input, None, noop, &roster2, &[], &[]);
        let seen2 = rec2.seen.lock().unwrap();
        assert_eq!(
            seen2.len(),
            1,
            "only the work unit must be dispatched — no fallback judge call (#539)"
        );
        assert_eq!(
            seen2.last().cloned().flatten().as_deref(),
            Some("agy"),
            "the single dispatch is the work unit (assigned_cli = agy)"
        );
        drop(seen2);
        assert!(
            verdict2.is_none(),
            "no distinct seat ⇒ no agent verdict (#539 — judge skipped, not self-graded)"
        );
        assert!(
            evidence2.judge_skipped.is_some(),
            "evidence.judge_skipped must name the reason when the judge is skipped (#539)"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (rejudge) An armed re-judge runs the JUDGE ONLY: the unit's seat never runs (no call carries
    /// the work unit), the reviewed output is what the attempt folds (`governed: false` — no seat
    /// turn to govern), and the judge is drawn by the ordinary selection — a seat distinct from
    /// the work's author AND the pinned validator's author. Its REJECT comes back as a REJECT: the
    /// fold denies on it like on any judge (deny-dominates).
    #[test]
    fn a_rejudge_runs_only_the_judge_on_the_reviewed_output() {
        use crate::workflow::{StepOutput, StepRunner};
        use std::sync::Mutex;
        struct Judge {
            answer: &'static str,
            seen: Mutex<Vec<(Option<String>, String)>>,
        }
        impl StepRunner for Judge {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                self.seen.lock().unwrap().push((
                    input.unit.assigned_cli.clone(),
                    input.unit.description.clone(),
                ));
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: self.answer.into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: true,
                }
            }
        }
        let dir = std::env::temp_dir().join(format!("wicked-core-rejudge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut unit = crate::domain::WorkUnit::pending("r:u4", "r", 4, "fix the retry");
        unit.assigned_cli = Some("agy".into());
        unit.validator = Some(crate::validator::DeterministicValidator {
            criterion: "the work is correct".into(),
            script: "true".into(),
            approved: true,
        });
        unit.requested_rejudge = Some(crate::domain::RequestedRejudge {
            output: "Fixed the retry: callers pass an empty head.".into(),
            attempt: 2,
            seats: vec!["pi".into()],
            monitors: Vec::new(),
            team: None,
            consumed: false,
            at: 0,
        });
        let input = StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 3,
            attempt: 3,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(dir.clone()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        let roster = vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("agy", "agy run {PROMPT}"),
            seat("pi", "pi ask {PROMPT}"),
        ];
        let noop: &DeltaSink = &|_: &str| {};
        for (answer, pass) in [
            ("PASS\nthe fix is right\nPASS", true),
            ("REJECT: the error path is unhandled", false),
        ] {
            let judge = Arc::new(Judge {
                answer,
                seen: Mutex::new(Vec::new()),
            });
            let runner: Arc<dyn StepRunner> = judge.clone();
            let (out, verdict, _evidence) =
                run_unit_and_judge_with_roster(&runner, &input, None, noop, &roster, &[], &[]);
            let seen = judge.seen.lock().unwrap().clone();
            assert_eq!(
                seen.len(),
                1,
                "one call — the judge's, never the seat's: {seen:?}"
            );
            assert_eq!(
                seen[0].0.as_deref(),
                Some("pi"),
                "distinct from agy and claude"
            );
            assert_ne!(seen[0].1, "fix the retry", "the work unit did not run");
            assert_eq!(out.status, StepStatus::Ok);
            assert_eq!(out.output, "Fixed the retry: callers pass an empty head.");
            assert!(!out.governed, "no seat turn ran this attempt");
            let v = verdict.expect("the judge ruled");
            assert_eq!(v.pass, pass, "{v:?}");
            assert_eq!(v.judge_cli.as_deref(), Some("pi"));
        }
        // The reviewed attempt's team monitors never judge it, even when this attempt's own team
        // snapshot no longer names them: with pi a monitor, copilot judges.
        let mut monitored = input.clone();
        monitored.unit.requested_rejudge.as_mut().unwrap().monitors = vec!["pi".into()];
        let judge = Arc::new(Judge {
            answer: "PASS\nok\nPASS",
            seen: Mutex::new(Vec::new()),
        });
        let runner: Arc<dyn StepRunner> = judge.clone();
        let mut roster4 = roster.clone();
        roster4.push(seat("copilot", "copilot -p {PROMPT}"));
        let (_, verdict, _) =
            run_unit_and_judge_with_roster(&runner, &monitored, None, noop, &roster4, &[], &[]);
        assert_eq!(judge.seen.lock().unwrap().clone().len(), 1);
        assert_eq!(
            verdict.expect("ruled").judge_cli.as_deref(),
            Some("copilot")
        );
        // (crew#972, rig run 115fabdb) …unless no other judge is left: with copilot gone (claude
        // authors the validator, agy built the work), the monitor pi judges, disclosed on the
        // verdict as a team-monitor fallback, never a judge_unavailable hold.
        let judge = Arc::new(Judge {
            answer: "PASS\nok\nPASS",
            seen: Mutex::new(Vec::new()),
        });
        let runner: Arc<dyn StepRunner> = judge.clone();
        let (_, verdict, evidence) =
            run_unit_and_judge_with_roster(&runner, &monitored, None, noop, &roster, &[], &[]);
        assert_eq!(judge.seen.lock().unwrap().clone().len(), 1);
        assert!(
            evidence.judge_skipped.is_none(),
            "{:?}",
            evidence.judge_skipped
        );
        let v = verdict.expect("the monitor ruled");
        assert_eq!(v.judge_cli.as_deref(), Some("pi"));
        assert!(v.pass, "{v:?}");
        let fb = v.judge_fallback.expect("a monitor judge is disclosed");
        assert_eq!(fb.seat, "pi");
        assert!(fb.preferred.is_empty(), "{fb:?}");
        assert!(
            fb.label.starts_with("judge: pi (team-monitor fallback; no eligible judge seat distinct from the team monitors that raised findings on this step [pi]"),
            "{}",
            fb.label
        );
        // (xreview on #1165) The disclosure matches the monitor by the identity it runs, as the
        // exclusion does: `watcher` monitored and invokes pi, `pi` is the only other judge left.
        let mut aliased = input.clone();
        aliased.unit.requested_rejudge.as_mut().unwrap().monitors = vec!["watcher".into()];
        let alias_roster = vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("agy", "agy run {PROMPT}"),
            seat("watcher", "pi ask {PROMPT}"),
            seat("pi", "pi ask {PROMPT}"),
        ];
        let judge = Arc::new(Judge {
            answer: "PASS\nok\nPASS",
            seen: Mutex::new(Vec::new()),
        });
        let runner: Arc<dyn StepRunner> = judge.clone();
        let (_, verdict, _) = run_unit_and_judge_with_roster(
            &runner,
            &aliased,
            None,
            noop,
            &alias_roster,
            &[],
            &["watcher".to_string()],
        );
        let v = verdict.expect("ruled");
        assert_eq!(v.judge_cli.as_deref(), Some("pi"));
        let fb = v
            .judge_fallback
            .expect("pi runs the monitor's CLI: disclosed");
        assert!(fb.label.contains("team-monitor fallback"), "{}", fb.label);
        // A consumed basis is never honored as a re-judge (the seat runs), but its monitors still
        // never judge.
        let mut basis = monitored.clone();
        basis.unit.requested_rejudge.as_mut().unwrap().consumed = true;
        let judge = Arc::new(Judge {
            answer: "PASS\nok\nPASS",
            seen: Mutex::new(Vec::new()),
        });
        let runner: Arc<dyn StepRunner> = judge.clone();
        let (out, verdict, _) =
            run_unit_and_judge_with_roster(&runner, &basis, None, noop, &roster4, &[], &[]);
        let seen = judge.seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 2, "the seat ran, then the judge: {seen:?}");
        assert_eq!(seen[0].1, "fix the retry", "the work unit ran");
        assert_eq!(out.output, "PASS\nok\nPASS");
        assert_eq!(
            verdict.expect("ruled").judge_cli.as_deref(),
            Some("copilot")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (rejudge) The DEFAULT judge (no pinned validator) re-runs on a re-judge although the tree is
    /// the one its floor already judged — and the floor is NOT re-run for it (its last result on
    /// that tree stands, core#544). The same unit without the re-judge convenes no judge at all.
    #[test]
    fn a_rejudge_convenes_the_default_judge_on_an_unchanged_tree_without_the_floor() {
        use crate::workflow::{StepOutput, StepRunner};
        use std::sync::Mutex;
        #[derive(Default)]
        struct Judge {
            seen: Mutex<Vec<Option<String>>>,
        }
        impl StepRunner for Judge {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                self.seen
                    .lock()
                    .unwrap()
                    .push(input.unit.assigned_cli.clone());
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "PASS\nthe change is right\nPASS".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }
        let git = |dir: &std::path::Path, args: &[&str]| {
            // spawn-audit: test-only — a git fixture building the layout under test; reads no engine state.
            let st = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?}");
        };
        let repo = std::env::temp_dir().join(format!(
            "wicked-core-rejudge-default-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "."]);
        git(&repo, &["config", "user.email", "t@example.invalid"]);
        git(&repo, &["config", "user.name", "t"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("a.txt"), "base\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "base"]);
        std::fs::write(repo.join("a.txt"), "the fix\n").unwrap();
        let baseline = crate::worktree_guard::snapshot(&repo, &repo).unwrap();
        let mut unit = crate::domain::WorkUnit::pending("r:u4", "r", 4, "fix the retry");
        unit.role = crate::workflow::PhaseRole::Creator;
        unit.assigned_cli = Some("agy".into());
        unit.default_floor = true;
        unit.worktree_baseline = Some(baseline.clone());
        unit.repo_checks = Some(
            serde_json::from_value(serde_json::json!({
                "detected": [], "checks": [], "skipped": [], "passed": true,
                "sandbox_level": "none", "tree": baseline.tree,
            }))
            .unwrap(),
        );
        let mut input = StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 3,
            attempt: 3,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(repo.clone()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        let roster = vec![
            seat("agy", "agy run {PROMPT}"),
            seat("pi", "pi ask {PROMPT}"),
        ];
        let noop: &DeltaSink = &|_: &str| {};

        input.unit.requested_rejudge = Some(crate::domain::RequestedRejudge {
            output: "I changed a.txt to the fix.".into(),
            attempt: 2,
            seats: vec!["pi".into()],
            monitors: Vec::new(),
            team: None,
            consumed: false,
            at: 0,
        });
        let judge = Arc::new(Judge::default());
        let runner: Arc<dyn StepRunner> = judge.clone();
        let (out, verdict, evidence) =
            run_unit_and_judge_with_roster(&runner, &input, None, noop, &roster, &[], &[]);
        assert_eq!(judge.seen.lock().unwrap().clone(), [Some("pi".to_string())]);
        assert_eq!(out.output, "I changed a.txt to the fix.");
        assert!(verdict.expect("the default judge ruled").pass);
        assert_eq!(evidence.tree_changed, Some(false), "the same tree");
        assert!(evidence.repo_checks.is_none(), "the floor is not re-run");

        input.unit.requested_rejudge = None;
        let judge = Arc::new(Judge::default());
        let runner: Arc<dyn StepRunner> = judge.clone();
        let (_, verdict, _) =
            run_unit_and_judge_with_roster(&runner, &input, None, noop, &roster, &[], &[]);
        assert_eq!(
            judge.seen.lock().unwrap().clone(),
            [Some("agy".to_string())],
            "without it the seat runs, and an unchanged floored tree convenes no judge"
        );
        assert!(verdict.is_none());
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// (power-speed-2, rig run 5a88dcb6) A floor on a clean checkout of the creator's tree starts
    /// as soon as the seat's turn ends, and the judge reviews the change while it runs — the
    /// unit's tail was seat → team → judge → floor, one after another (the judge's 17 s and the
    /// team's 69 s before a 4.7 min floor). The judge here waits (bounded) for the floor's start
    /// note: before the change the floor could only start after the judge returned.
    #[cfg(unix)]
    #[test]
    fn a_clean_checkout_floor_runs_while_the_judge_reviews_the_change() {
        use crate::workflow::{StepOutput, StepRunner};
        use std::sync::Mutex;
        struct Seats {
            deltas: Arc<Mutex<Vec<String>>>,
            judge_saw_floor: Mutex<Option<bool>>,
        }
        impl StepRunner for Seats {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                let judging = input.unit.assigned_cli.as_deref() != Some("agy");
                if judging {
                    let t0 = std::time::Instant::now();
                    let seen = loop {
                        let running = self
                            .deltas
                            .lock()
                            .unwrap()
                            .iter()
                            .any(|d| d.contains("repo checks floor (creator): running"));
                        if running || t0.elapsed() > Duration::from_secs(30) {
                            break running;
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    };
                    *self.judge_saw_floor.lock().unwrap() = Some(seen);
                }
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: if judging {
                        "PASS\nthe change is right\nPASS".into()
                    } else {
                        "I changed a.txt to the fix.".into()
                    },
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }
        let git = |dir: &std::path::Path, args: &[&str]| {
            // spawn-audit: test-only — a git fixture building the layout under test; reads no engine state.
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let repo =
            std::env::temp_dir().join(format!("wicked-core-early-floor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(repo.join(".wicked")).unwrap();
        git(&repo, &["init", "-q", "."]);
        git(&repo, &["config", "user.email", "t@example.invalid"]);
        git(&repo, &["config", "user.name", "t"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("a.txt"), "base\n").unwrap();
        std::fs::write(
            repo.join(crate::repo_checks::CONFIG_PATH),
            serde_json::json!({"test": ["sh", "-c", "echo checked"]}).to_string(),
        )
        .unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        let baseline = crate::worktree_guard::snapshot(&repo, &repo).unwrap();
        std::fs::write(repo.join("a.txt"), "the fix\n").unwrap();
        let mut unit = crate::domain::WorkUnit::pending("r:u2", "r", 2, "fix the retry");
        unit.role = crate::workflow::PhaseRole::Creator;
        unit.assigned_cli = Some("agy".into());
        unit.default_floor = true;
        unit.run_base_commit = Some(base);
        unit.worktree_baseline = Some(baseline);
        let input = StepInput {
            base_commit: None,
            run_id: format!("early-floor-{}", std::process::id()),
            unit_ix: 1,
            attempt: 0,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(repo.clone()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        let roster = vec![
            seat("agy", "agy run {PROMPT}"),
            seat("pi", "pi ask {PROMPT}"),
        ];
        let deltas: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let d2 = deltas.clone();
        let sink = move |c: &str| d2.lock().unwrap().push(c.to_string());
        let seats = Arc::new(Seats {
            deltas,
            judge_saw_floor: Mutex::new(None),
        });
        let runner: Arc<dyn StepRunner> = seats.clone();
        let (_, verdict, evidence) =
            run_unit_and_judge_with_roster(&runner, &input, None, &sink, &roster, &[], &[]);
        let report = evidence.repo_checks.expect("the default floor ran");
        if report.sandbox_error.is_some() {
            eprintln!("no sandbox tool here — the floor cannot run");
            let _ = std::fs::remove_dir_all(&repo);
            return;
        }
        assert!(verdict.expect("the default judge ruled").pass);
        assert_eq!(
            *seats.judge_saw_floor.lock().unwrap(),
            Some(true),
            "the floor was running while the judge reviewed"
        );
        assert!(report.passed, "{report:#?}");
        assert!(
            report.key.is_some(),
            "it ran on the clean checkout of the creator's tree: {report:#?}"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// (DES-APPS-001 K0, codex r2) A unit of an Apps run installs no dependencies from the app
    /// repository; every other bound agent unit does, and the pre-build scope unit never.
    #[test]
    fn an_apps_unit_installs_no_dependencies() {
        let mut unit = crate::domain::WorkUnit::pending("r:u1", "r", 1, "build");
        unit.assigned_cli = Some("claude".into());
        let mut input = StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 0,
            attempt: 0,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(std::env::temp_dir()),
            governance: Some(crate::workflow::GovernanceContext {
                review_read_root: None,
                db_path: "/abs/estate.db".into(),
                code_graph_db: None,
                extra_write_roots: Vec::new(),
                extra_read_roots: Vec::new(),
                optional_read_roots: Vec::new(),
                project_id: None,
                repo_id: None,
                seat_layers_off: Vec::new(),
                seat_base_image: None,
                seat_memory: None,
                human_confirm: crate::domain::HumanConfirm::None,
                apps: None,
            }),
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        assert!(provisions_seat_deps(&input));
        input.governance.as_mut().unwrap().apps = Some("apps-turn".into());
        assert!(!provisions_seat_deps(&input));
        input.governance = None;
        input.unit.pre_build_scope = true;
        assert!(!provisions_seat_deps(&input));
    }

    /// (DES-APPS-001 K0, codex r1) A unit of an Apps run runs no repository-authored check: a
    /// manifest a builder planted in the app repository is never run by the floor (crew's
    /// `apps-check` refuses it); the floor reports a pass with nothing run, and why.
    #[test]
    fn an_apps_floor_runs_nothing_from_the_app_repository() {
        let dir =
            std::env::temp_dir().join(format!("wicked-core-apps-floor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("RAN");
        std::fs::write(
            dir.join("package.json"),
            format!(
                "{{\"scripts\":{{\"test\":\"touch {}\"}}}}",
                marker.to_string_lossy()
            ),
        )
        .unwrap();
        let plan = FloorPlan {
            wd: dir.clone(),
            ord: 1,
            attempt: 0,
            run_id: "r-apps".into(),
            phase: Some("build".into()),
            stage: crate::repo_checks::FloorStage::Creator,
            ctx: crate::repo_checks::FloorContext::default(),
            rerun: None,
            guarded: false,
            guard_tree: None,
            creator_tree: None,
            git_dir: None,
            current_tree: None,
            apps: true,
        };
        match run_floor_plan(&plan, &|_: &str| {}, true) {
            FloorRun::Done(report) => {
                assert!(report.passed && report.checks.is_empty(), "{report:#?}");
                assert!(report.detected.is_empty());
                assert!(report.skipped.iter().any(|s| s.contains("Apps repository")));
            }
            FloorRun::LiveWorktree => panic!("an Apps floor is decided, never handed back"),
        }
        assert!(!marker.exists(), "nothing from the app repository ran");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (power-speed-2, xreview on #1224) The early floor's heartbeat covers making the clean
    /// checkout too (a slow export must not read as a wedged worker), and a CREATOR checkout that
    /// cannot be made is handed back un-run — the live-worktree floor only ever runs after the
    /// judge — while a guarded verify floor's is refused, fail-closed, as before.
    #[test]
    fn an_early_floor_heartbeats_through_its_checkout_and_never_runs_live() {
        use std::sync::Mutex;
        let dir = std::env::temp_dir().join(format!(
            "wicked-core-early-floor-no-checkout-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let plan = FloorPlan {
            wd: dir.clone(),
            ord: 2,
            attempt: 0,
            run_id: "r".into(),
            phase: Some("fix".into()),
            stage: crate::repo_checks::FloorStage::Creator,
            ctx: crate::repo_checks::FloorContext::default(),
            rerun: None,
            guarded: false,
            guard_tree: None,
            creator_tree: Some("0000000000000000000000000000000000000000".into()),
            git_dir: Some(dir.join("no-such-git-dir").to_string_lossy().into_owned()),
            current_tree: None,
            apps: false,
        };
        let deltas: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let d2 = deltas.clone();
        let sink = move |c: &str| d2.lock().unwrap().push(c.to_string());
        assert!(matches!(
            run_floor_plan(&plan, &sink, false),
            FloorRun::LiveWorktree
        ));
        assert!(
            deltas
                .lock()
                .unwrap()
                .iter()
                .any(|d| d.contains(&format!("{} — 0 min", plan.label()))),
            "the checkout ran under the floor's heartbeat: {deltas:?}"
        );
        let guarded = FloorPlan {
            stage: crate::repo_checks::FloorStage::Verify,
            guarded: true,
            guard_tree: plan.creator_tree.clone(),
            creator_tree: None,
            ..plan
        };
        match run_floor_plan(&guarded, &sink, false) {
            FloorRun::Done(report) => assert!(!report.passed, "refused: {report:#?}"),
            FloorRun::LiveWorktree => panic!("a guarded verify floor never runs live"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (rejudge) The readiness the gate serves is the judge's own selection: the work's author,
    /// the pinned validator's author, a benched seat and an unusable one are each named missing
    /// with why, and the seat the rotation would ask is eligible. With every other seat out, no
    /// seat is eligible.
    /// (core#1543, KEY + SILENT-OK) Verify what each launch called: whatever the judge's seat is
    /// called, a judge the seat gateway saw calling the provider the work's launch called is not
    /// independent of it — its verdict is discarded and the gate says why (a required judge then
    /// holds it). A judge seen calling another provider stands; anything unobserved changes nothing.
    #[test]
    fn core_1543_a_judge_seen_calling_the_works_provider_is_discarded() {
        struct Gatewayed {
            providers: std::collections::HashMap<&'static str, Option<Vec<String>>>,
            answer: &'static str,
        }
        impl StepRunner for Gatewayed {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                let seat = input.unit.assigned_cli.clone().unwrap_or_default();
                // What the carrier records when it releases the launch's gateway lease.
                crate::observed_provider::record_receipt(
                    &seat,
                    self.providers.get(seat.as_str()).cloned().flatten(),
                );
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: self.answer.into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }
        let dir = std::env::temp_dir().join(format!("wcore-1543-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut unit = crate::domain::WorkUnit::pending("r:u1", "r", 1, "do the work");
        unit.assigned_cli = Some("codex".into());
        unit.validator = Some(crate::validator::DeterministicValidator {
            criterion: "the work is correct".into(),
            script: "test -f x".into(),
            approved: true,
        });
        let input = StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 0,
            attempt: 0,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(dir.clone()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        // `pi` is the only judge distinct by key from codex (the work) and claude (the
        // validator's author).
        let roster = vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("codex", "codex exec {PROMPT}"),
            seat("pi", "pi -p {PROMPT}"),
        ];
        let noop: &DeltaSink = &|_: &str| {};
        let run_answer = |judge: Option<Vec<String>>, work: Option<Vec<String>>, answer| {
            let runner: Arc<dyn StepRunner> = Arc::new(Gatewayed {
                providers: [("codex", work), ("pi", judge)].into_iter().collect(),
                answer,
            });
            let (_o, v, e) =
                run_unit_and_judge_with_roster(&runner, &input, None, noop, &roster, &[], &[]);
            (v, e.judge_skipped)
        };
        let run = |judge, work| run_answer(judge, work, "PASS\nchecked\nPASS");
        let chatgpt = Some(vec!["chatgpt.com:443".to_string()]);
        // The attacker's roster: `pi` turns out to call codex's provider.
        let (v, _) = run(chatgpt.clone(), chatgpt.clone());
        let v = v.expect("a hold");
        assert!(
            !v.pass,
            "a shared provider is never an independent approval"
        );
        assert!(
            v.seat_failure
                .as_deref()
                .is_some_and(|w| w.contains("no judge independent")),
            "{v:?}"
        );
        // (codex review on P1, SILENT-OK) A REJECT from that judge is never turned into a skip
        // that reduced assurance could pass: its denial stands.
        let (v, _) = run_answer(chatgpt.clone(), chatgpt.clone(), "REJECT\nbroken\nREJECT");
        assert!(
            v.is_some_and(|v| !v.pass && v.judge_cli.as_deref() == Some("pi")),
            "a shared-provider denial still denies, as the judge's own verdict"
        );
        // Another provider stands.
        let (v, skipped) = run(Some(vec!["api.anthropic.com:443".into()]), chatgpt.clone());
        assert_eq!(
            v.and_then(|v| v.judge_cli).as_deref(),
            Some("pi"),
            "{skipped:?}"
        );
        // Unobserved (either side): nothing proven here, today's rules stand.
        assert!(run(None, chatgpt.clone()).0.is_some());
        assert!(run(chatgpt, None).0.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (core#1592, KEY) The monitor exclusion must not lean on a judge the search will refuse. Claude
    /// built the work, codex monitored the step and raised a finding, and the second seat was seen
    /// calling claude's provider: codex judges, disclosed. A second seat on another provider judges
    /// as before (codex stays out). With no other seat the gate holds and names the providers.
    /// Seat keys are unique to this test: the last-seen record is process-wide.
    #[test]
    fn core_1592_a_monitor_judges_when_the_only_other_seat_shares_the_works_provider() {
        const ANTHROPIC: &str = "api.anthropic.com:443";
        struct Gatewayed {
            providers: std::collections::HashMap<&'static str, Vec<String>>,
            seen_before: Vec<(&'static str, Vec<String>)>,
            asked: std::sync::Mutex<Vec<String>>,
        }
        impl StepRunner for Gatewayed {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                let seat = input.unit.assigned_cli.clone().unwrap_or_default();
                self.asked.lock().unwrap().push(seat.clone());
                if seat == "claude" {
                    // What the run's earlier launches left in the process-wide record.
                    for (k, p) in &self.seen_before {
                        crate::observed_provider::record_receipt(k, Some(p.clone()));
                    }
                }
                crate::observed_provider::record_receipt(
                    &seat,
                    self.providers.get(seat.as_str()).cloned(),
                );
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "PASS\nchecked\nPASS".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }
        let dir = std::env::temp_dir().join(format!("wcore-1592-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut unit = crate::domain::WorkUnit::pending("r:u1", "r", 1, "do the work");
        unit.assigned_cli = Some("claude".into());
        unit.validator = Some(crate::validator::DeterministicValidator {
            criterion: "the work is correct".into(),
            script: "test -f x".into(),
            approved: true,
        });
        // codex monitored this step and raised a finding (the basis a re-judge keeps).
        unit.requested_rejudge = Some(crate::domain::RequestedRejudge {
            output: String::new(),
            attempt: 1,
            seats: Vec::new(),
            monitors: vec!["codex-j1592".into()],
            team: None,
            consumed: true,
            at: 0,
        });
        let input = StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 0,
            attempt: 2,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(dir.clone()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        let noop: &DeltaSink = &|_: &str| {};
        let judge = |roster: &[crate::AgenticCli], pi_calls: &str| {
            let runner = Arc::new(Gatewayed {
                providers: [
                    ("claude", vec![ANTHROPIC.to_string()]),
                    ("codex-j1592", vec!["chatgpt.com:443".to_string()]),
                    ("pi-j1592", vec![pi_calls.to_string()]),
                ]
                .into_iter()
                .collect(),
                seen_before: vec![("pi-j1592", vec![pi_calls.to_string()])],
                asked: std::sync::Mutex::new(Vec::new()),
            });
            let dynr: Arc<dyn StepRunner> = runner.clone();
            let (_o, v, _) =
                run_unit_and_judge_with_roster(&dynr, &input, None, noop, roster, &[], &[]);
            let asked = runner.asked.lock().unwrap().clone();
            (v.expect("a verdict"), asked)
        };
        let three = vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("codex-j1592", "codex exec {PROMPT}"),
            seat("pi-j1592", "pi -p {PROMPT}"),
        ];
        // pi was seen on claude's provider: codex, the monitor, judges, disclosed.
        let (v, asked) = judge(&three, ANTHROPIC);
        assert!(v.pass, "{v:?} asked {asked:?}");
        assert_eq!(v.judge_cli.as_deref(), Some("codex-j1592"), "{asked:?}");
        assert!(
            v.judge_fallback
                .as_ref()
                .is_some_and(|f| f.label.contains("team-monitor fallback")),
            "{v:?}"
        );
        // pi on another provider judges as before: the monitor stays out, nothing is disclosed.
        let (v, asked) = judge(&three, "generativelanguage.googleapis.com:443");
        assert!(v.pass, "{v:?} asked {asked:?}");
        assert_eq!(v.judge_cli.as_deref(), Some("pi-j1592"), "{asked:?}");
        assert!(v.judge_fallback.is_none(), "{v:?}");
        assert!(!asked.iter().any(|a| a == "codex-j1592"), "{asked:?}");
        // No other seat at all: the hold names what the work and the approver called.
        let two = vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("pi-j1592", "pi -p {PROMPT}"),
        ];
        let (v, _) = judge(&two, ANTHROPIC);
        assert!(!v.pass && v.judge_cli.is_none(), "{v:?}");
        let why = v.seat_failure.as_deref().unwrap_or_default();
        assert!(why.contains("no judge independent"), "{why}");
        assert!(
            why.contains("the work called api.anthropic.com:443"),
            "{why}"
        );
        assert!(
            why.contains("pi-j1592 called api.anthropic.com:443"),
            "{why}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A cold last-seen record must not keep the monitor out after the other judge's
    /// approval is observed on the work's provider. Both rotations retry with the monitor.
    #[test]
    fn core_1593_a_cold_judge_search_readmits_the_monitor_before_holding() {
        struct Gatewayed {
            asked: std::sync::Mutex<Vec<String>>,
        }
        impl StepRunner for Gatewayed {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                let seat = input.unit.assigned_cli.clone().unwrap_or_default();
                let provider = if seat.starts_with("codex-j1593-") {
                    "chatgpt.com:443"
                } else {
                    "api.anthropic.com:443"
                };
                crate::observed_provider::record_receipt(&seat, Some(vec![provider.into()]));
                if input.unit.session_id == "validator" {
                    self.asked.lock().unwrap().push(seat);
                }
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "PASS\nchecked\nPASS".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }
        let git = |dir: &std::path::Path, args: &[&str]| {
            // spawn-audit: test-only — a git fixture; reads no engine state.
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
        };
        let dir = std::env::temp_dir().join(format!("wcore-1593-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "."]);
        git(&dir, &["config", "user.email", "t@example.invalid"]);
        git(&dir, &["config", "user.name", "t"]);
        git(&dir, &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("x"), "work\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-qm", "work"]);
        let baseline = crate::worktree_guard::snapshot(&dir, &dir).unwrap();
        for pinned in [true, false] {
            let tag = if pinned { "pinned" } else { "default" };
            let monitor = format!("codex-j1593-{tag}");
            let pi = format!("pi-j1593-{tag}");
            assert!(crate::observed_provider::last_seen(&pi).is_none());
            assert!(crate::observed_provider::last_seen(&monitor).is_none());
            let mut unit = crate::domain::WorkUnit::pending("r:u1", "r", 1, "do the work");
            unit.role = crate::workflow::PhaseRole::Creator;
            unit.assigned_cli = Some("claude".into());
            unit.default_floor = !pinned;
            unit.worktree_baseline = Some(baseline.clone());
            if pinned {
                unit.validator = Some(crate::validator::DeterministicValidator {
                    criterion: "the work is correct".into(),
                    script: "test -f x".into(),
                    approved: true,
                });
            } else {
                // A default re-judge reads the already observed work without re-running its floor.
                unit.observed_providers = vec!["api.anthropic.com:443".into()];
            }
            unit.requested_rejudge = Some(crate::domain::RequestedRejudge {
                output: "the work".into(),
                attempt: 1,
                seats: Vec::new(),
                monitors: vec![monitor.clone()],
                team: None,
                consumed: pinned,
                at: 0,
            });
            let input = StepInput {
                base_commit: None,
                run_id: "r".into(),
                unit_ix: 0,
                attempt: 2,
                unit,
                workflow_id: "wf-r".into(),
                entity_mode: EntityMode::Isolated,
                workdir: Some(dir.clone()),
                governance: None,
                prior_outputs: vec![],
                elicitation_epoch: 0,
                process_gen: None,
                launch_seq: 0,
                required_skills: Vec::new(),
            };
            let roster = vec![
                seat("claude", "claude -p {PROMPT}"),
                seat(&monitor, "codex exec {PROMPT}"),
                seat(&pi, "pi -p {PROMPT}"),
            ];
            let runner = Arc::new(Gatewayed {
                asked: std::sync::Mutex::new(Vec::new()),
            });
            let dynr: Arc<dyn StepRunner> = runner.clone();
            let noop: &DeltaSink = &|_: &str| {};
            // (core#1366) Both default calls run with a bus present, the monitor retry included.
            let (_, verdict, evidence) = if pinned {
                run_unit_and_judge_with_roster(&dynr, &input, None, noop, &roster, &[], &[])
            } else {
                let (result, requests) = with_bus_responder(&monitor, true, |bus| {
                    run_unit_and_judge_on(
                        &dynr,
                        &input,
                        None,
                        noop,
                        &roster,
                        &[],
                        &[],
                        JudgeFallbackCtx::default(),
                        Some(bus),
                        None,
                        None,
                    )
                });
                assert!(
                    requests.is_empty(),
                    "the default monitor retry must stay local"
                );
                result
            };
            let asked = runner.asked.lock().unwrap().clone();
            let verdict = verdict.expect("the monitor judges");
            assert!(verdict.pass, "{tag}: {verdict:?} asked {asked:?}");
            assert_eq!(verdict.judge_cli.as_deref(), Some(monitor.as_str()));
            assert_eq!(asked, [pi, monitor]);
            assert!(evidence.judge_skipped.is_none());
            assert!(
                verdict
                    .judge_fallback
                    .as_ref()
                    .is_some_and(|f| f.label.contains("team-monitor fallback")),
                "{tag}: {verdict:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An Evaluator's creators are excluded after the monitor snapshot. Both rotations must
    /// re-admit the independent monitor after a cold refusal while keeping the creators out.
    #[test]
    fn core_1610_the_monitor_retry_readmits_a_monitor_when_creators_were_widened_in() {
        struct Gatewayed {
            asked: std::sync::Mutex<Vec<String>>,
        }
        impl StepRunner for Gatewayed {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                let seat = input.unit.assigned_cli.clone().unwrap_or_default();
                let provider = if seat.starts_with("codex-j1610-") {
                    "chatgpt.com:443"
                } else {
                    "api.anthropic.com:443"
                };
                crate::observed_provider::record_receipt(&seat, Some(vec![provider.into()]));
                if input.unit.session_id == "validator" {
                    self.asked.lock().unwrap().push(seat);
                }
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "PASS\nchecked\nPASS".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }
        let git = |dir: &std::path::Path, args: &[&str]| {
            // spawn-audit: test-only — a git fixture; reads no engine state.
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
        };
        let dir = std::env::temp_dir().join(format!("wcore-1610-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "."]);
        git(&dir, &["config", "user.email", "t@example.invalid"]);
        git(&dir, &["config", "user.name", "t"]);
        git(&dir, &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("x"), "work\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-qm", "work"]);
        let baseline = crate::worktree_guard::snapshot(&dir, &dir).unwrap();
        for pinned in [true, false] {
            let tag = if pinned { "pinned" } else { "default" };
            let monitor = format!("codex-j1610-{tag}");
            let pi = format!("pi-j1610-{tag}");
            let creator = format!("claude-j1610-{tag}");
            let reviewer = format!("rev-j1610-{tag}");
            assert!(crate::observed_provider::last_seen(&pi).is_none());
            assert!(crate::observed_provider::last_seen(&monitor).is_none());
            let mut unit = crate::domain::WorkUnit::pending("r:u2", "r", 2, "review the work");
            unit.role = crate::workflow::PhaseRole::Evaluator;
            unit.assigned_cli = Some(reviewer.clone());
            unit.default_floor = !pinned;
            unit.worktree_baseline = Some(baseline.clone());
            if pinned {
                unit.validator = Some(crate::validator::DeterministicValidator {
                    criterion: "the work is correct".into(),
                    script: "test -f x".into(),
                    approved: true,
                });
            } else {
                // A default re-judge reads the already observed work without re-running its floor.
                unit.observed_providers = vec!["api.anthropic.com:443".into()];
            }
            unit.requested_rejudge = Some(crate::domain::RequestedRejudge {
                output: "the work".into(),
                attempt: 1,
                seats: Vec::new(),
                monitors: vec![monitor.clone()],
                team: None,
                consumed: pinned,
                at: 0,
            });
            let input = StepInput {
                base_commit: None,
                run_id: "r".into(),
                unit_ix: 1,
                attempt: 2,
                unit,
                workflow_id: "wf-r".into(),
                entity_mode: EntityMode::Isolated,
                workdir: Some(dir.clone()),
                governance: None,
                prior_outputs: vec![],
                elicitation_epoch: 0,
                process_gen: None,
                launch_seq: 0,
                required_skills: Vec::new(),
            };
            let roster = vec![
                seat(&creator, "claude -p {PROMPT}"),
                seat(&reviewer, "rev -p {PROMPT}"),
                seat(&monitor, "codex exec {PROMPT}"),
                seat(&pi, "pi -p {PROMPT}"),
            ];
            let runner = Arc::new(Gatewayed {
                asked: std::sync::Mutex::new(Vec::new()),
            });
            let dynr: Arc<dyn StepRunner> = runner.clone();
            let noop: &DeltaSink = &|_: &str| {};
            let run_roster: Vec<String> = roster.iter().map(|c| c.key.clone()).collect();
            let (_, verdict, evidence) = run_unit_and_judge_with_fallback(
                &dynr,
                &input,
                noop,
                &roster,
                &run_roster,
                &[],
                &[],
                std::slice::from_ref(&creator),
            );
            let asked = runner.asked.lock().unwrap().clone();
            let verdict = verdict.expect("the monitor judges");
            assert!(verdict.pass, "{tag}: {verdict:?} asked {asked:?}");
            assert_eq!(verdict.judge_cli.as_deref(), Some(monitor.as_str()));
            assert!(
                !asked.contains(&creator),
                "{tag}: the creator judged its own work: {asked:?}"
            );
            assert_eq!(asked, [pi, monitor]);
            assert!(evidence.judge_skipped.is_none());
            assert!(
                verdict
                    .judge_fallback
                    .as_ref()
                    .is_some_and(|f| f.label.contains("team-monitor fallback")),
                "{tag}: {verdict:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (core#1606 review, core#1610) The monitor retry keeps an Evaluator's creators excluded.
    /// An independent monitor may pass; a monitor sharing the work's provider leaves the gate
    /// held. Neither case may ask the creator to judge its own work.
    #[test]
    fn core_1593_the_monitor_retry_never_lets_a_creator_judge_its_own_work() {
        struct Gatewayed {
            asked: std::sync::Mutex<Vec<String>>,
            monitor_provider: &'static str,
        }
        impl StepRunner for Gatewayed {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                let seat = input.unit.assigned_cli.clone().unwrap_or_default();
                let provider = if seat.starts_with("codex-j1593g-") {
                    self.monitor_provider
                } else {
                    "api.anthropic.com:443"
                };
                crate::observed_provider::record_receipt(&seat, Some(vec![provider.into()]));
                if input.unit.session_id == "validator" {
                    self.asked.lock().unwrap().push(seat);
                }
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "PASS\nchecked\nPASS".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }
        let git = |dir: &std::path::Path, args: &[&str]| {
            // spawn-audit: test-only — a git fixture; reads no engine state.
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
        };
        let dir = std::env::temp_dir().join(format!("wcore-1593g-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "."]);
        git(&dir, &["config", "user.email", "t@example.invalid"]);
        git(&dir, &["config", "user.name", "t"]);
        git(&dir, &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("x"), "work\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-qm", "work"]);
        let baseline = crate::worktree_guard::snapshot(&dir, &dir).unwrap();
        // (pinned, monitor's own provider): the monitor on its own provider is the (a) case, the
        // monitor also seen on the creator's provider the (b) case.
        for (pinned, monitor_provider) in [
            (true, "chatgpt.com:443"),
            (true, "api.anthropic.com:443"),
            (false, "chatgpt.com:443"),
            (false, "api.anthropic.com:443"),
        ] {
            let tag = format!(
                "{}-{}",
                if pinned { "pinned" } else { "default" },
                if monitor_provider.starts_with("chatgpt") {
                    "own"
                } else {
                    "shared"
                }
            );
            let monitor = format!("codex-j1593g-{tag}");
            let pi = format!("pi-j1593g-{tag}");
            let creator = format!("claude-j1593g-{tag}");
            let reviewer = format!("rev-j1593g-{tag}");
            let mut unit = crate::domain::WorkUnit::pending("r:u2", "r", 2, "review the work");
            unit.role = crate::workflow::PhaseRole::Evaluator;
            unit.assigned_cli = Some(reviewer.clone());
            unit.default_floor = !pinned;
            unit.worktree_baseline = Some(baseline.clone());
            if pinned {
                unit.validator = Some(crate::validator::DeterministicValidator {
                    criterion: "the work is correct".into(),
                    script: "test -f x".into(),
                    approved: true,
                });
            } else {
                unit.observed_providers = vec!["api.anthropic.com:443".into()];
            }
            unit.requested_rejudge = Some(crate::domain::RequestedRejudge {
                output: "the work".into(),
                attempt: 1,
                seats: Vec::new(),
                monitors: vec![monitor.clone()],
                team: None,
                consumed: pinned,
                at: 0,
            });
            let input = StepInput {
                base_commit: None,
                run_id: "r".into(),
                unit_ix: 1,
                attempt: 2,
                unit,
                workflow_id: "wf-r".into(),
                entity_mode: EntityMode::Isolated,
                workdir: Some(dir.clone()),
                governance: None,
                prior_outputs: vec![],
                elicitation_epoch: 0,
                process_gen: None,
                launch_seq: 0,
                required_skills: Vec::new(),
            };
            // The creator comes first in the rotation, so a retry that drops its exclusion asks it.
            let roster = vec![
                seat(&creator, "claude -p {PROMPT}"),
                seat(&reviewer, "rev -p {PROMPT}"),
                seat(&monitor, "codex exec {PROMPT}"),
                seat(&pi, "pi -p {PROMPT}"),
            ];
            let runner = Arc::new(Gatewayed {
                asked: std::sync::Mutex::new(Vec::new()),
                monitor_provider,
            });
            let dynr: Arc<dyn StepRunner> = runner.clone();
            let noop: &DeltaSink = &|_: &str| {};
            let run_roster: Vec<String> = roster.iter().map(|c| c.key.clone()).collect();
            let (_, verdict, _) = run_unit_and_judge_with_fallback(
                &dynr,
                &input,
                noop,
                &roster,
                &run_roster,
                &[],
                &[],
                std::slice::from_ref(&creator),
            );
            let asked = runner.asked.lock().unwrap().clone();
            assert!(
                !asked.contains(&creator),
                "{tag}: the creator judged its own work: {asked:?} {verdict:?}"
            );
            assert!(asked.contains(&pi), "{tag}: the search ran: {asked:?}");
            if monitor_provider == "chatgpt.com:443" {
                let verdict = verdict.expect("the independent monitor judges");
                assert!(verdict.pass, "{tag}: {verdict:?} asked {asked:?}");
                assert_eq!(verdict.judge_cli.as_deref(), Some(monitor.as_str()));
                assert!(asked.contains(&monitor), "{tag}: {asked:?}");
            } else {
                assert!(
                    verdict.as_ref().is_none_or(|v| !v.pass),
                    "{tag}: a refused or creator verdict passed: {verdict:?} asked {asked:?}"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn core_1528_readmission_checks_the_frozen_launch_against_the_validator() {
        let cases = [
            ("claude -p {PROMPT}", "claude -p {PROMPT}"),
            (
                "\"/opt/Seat Tools/claude-wrapper\" -p {PROMPT}",
                "claude-wrapper -p {PROMPT}",
            ),
            ("claude -p {PROMPT}", "codex exec {PROMPT}"),
        ];
        let admitted: Vec<bool> = cases
            .iter()
            .map(|(validator_invocation, work_invocation)| {
                let roster = vec![
                    seat("claude", validator_invocation),
                    seat("codex", "codex exec {PROMPT}"),
                ];
                let mut unit = crate::domain::WorkUnit::pending("r:u1", "r", 1, "work");
                unit.assigned_cli = Some("codex".into());
                unit.assigned_invocation = Some((*work_invocation).into());
                let mut excluded = vec![crate::validator::DETERMINISTIC_VALIDATOR_SEAT, "codex"];
                readmit_validator_author(
                    &mut excluded,
                    &unit,
                    "codex",
                    &roster,
                    Some(&["chatgpt.com:443".to_string()]),
                    &|ex| crate::validator::distinct_judge_available(ex, &roster),
                )
                .is_some()
            })
            .collect();
        assert_eq!(admitted, vec![false, false, true]);
    }

    /// (codex review on the re-land, KEY + SILENT-OK) The re-admission is never a route around
    /// observation: (1) a seat that runs claude under another key, picked once claude's exclusion
    /// lifted, has its UNOBSERVED approval discarded too; (2) a unit whose own history holds
    /// another seat is never re-admitted on (only the current launch was observed).
    #[test]
    fn core_1543_a_readmission_never_admits_an_unobserved_approval_or_history() {
        struct Gatewayed(std::collections::HashMap<&'static str, Option<Vec<String>>>);
        impl StepRunner for Gatewayed {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                let seat = input.unit.assigned_cli.clone().unwrap_or_default();
                crate::observed_provider::record_receipt(
                    &seat,
                    self.0.get(seat.as_str()).cloned().flatten(),
                );
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "PASS\nchecked\nPASS".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }
        let dir = std::env::temp_dir().join(format!("wcore-1543-re-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut unit = crate::domain::WorkUnit::pending("r:u1", "r", 1, "do the work");
        unit.assigned_cli = Some("codex".into());
        unit.validator = Some(crate::validator::DeterministicValidator {
            criterion: "the work is correct".into(),
            script: "test -f x".into(),
            approved: true,
        });
        let input = StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 0,
            attempt: 0,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(dir.clone()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        let noop: &DeltaSink = &|_: &str| {};
        let chatgpt = Some(vec!["chatgpt.com:443".to_string()]);
        // (1) `claude-alias` runs claude: listed first, it is the rotation's pick once claude's
        // exclusion lifts, and its launch went unobserved.
        let roster = vec![
            seat("claude-alias", "claude -p {PROMPT}"),
            seat("claude", "claude -p {PROMPT}"),
            seat("codex", "codex exec {PROMPT}"),
        ];
        let runner: Arc<dyn StepRunner> = Arc::new(Gatewayed(
            [
                ("codex", chatgpt.clone()),
                ("claude-alias", None),
                ("claude", None),
            ]
            .into_iter()
            .collect(),
        ));
        let (_o, v, _) =
            run_unit_and_judge_with_roster(&runner, &input, None, noop, &roster, &[], &[]);
        // The search moves past it and runs out: the gate holds (a seat failure), never that
        // approval.
        let held = |v: Option<crate::validator::AgentVerdict>, what: &str| {
            let v = v.unwrap_or_else(|| panic!("{what}: no verdict"));
            assert!(!v.pass && v.judge_cli.is_none(), "{what}: {v:?}");
            assert!(
                v.seat_failure
                    .as_deref()
                    .is_some_and(|w| w.contains("no judge independent")),
                "{what}: {v:?}"
            );
        };
        held(
            v,
            "an unobserved approval after a re-admission never stands",
        );
        // (2) The unit's own history holds another seat: no re-admission at all.
        let mut history = input.unit.clone();
        history.authored_by = vec!["pi".into(), "codex".into()];
        let judge_without_claude = |ex: &[&str]| !ex.contains(&"claude");
        let mut ex = vec![crate::validator::DETERMINISTIC_VALIDATOR_SEAT, "codex"];
        assert!(readmit_validator_author(
            &mut ex,
            &history,
            "codex",
            &roster,
            Some(&["chatgpt.com:443".to_string()]),
            &judge_without_claude,
        )
        .is_none());
        // (codex confirmation) The same seat's earlier attempt went unobserved: no re-admission.
        let mut gap = input.unit.clone();
        gap.providers_unobserved = true;
        let mut ex = vec![crate::validator::DETERMINISTIC_VALIDATOR_SEAT, "codex"];
        assert!(readmit_validator_author(
            &mut ex,
            &gap,
            "codex",
            &roster,
            Some(&["chatgpt.com:443".to_string()]),
            &judge_without_claude,
        )
        .is_none());
        // …and an earlier attempt seen calling Anthropic: claude, re-admitted on the current
        // ChatGPT launch, is observed calling Anthropic — its approval is discarded.
        let mut earlier = input.clone();
        earlier.unit.observed_providers = vec!["api.anthropic.com:443".into()];
        let runner: Arc<dyn StepRunner> = Arc::new(Gatewayed(
            [
                ("codex", chatgpt.clone()),
                ("claude", Some(vec!["api.anthropic.com:443".to_string()])),
            ]
            .into_iter()
            .collect(),
        ));
        let two = vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("codex", "codex exec {PROMPT}"),
        ];
        let (_o, v, _) =
            run_unit_and_judge_with_roster(&runner, &earlier, None, noop, &two, &[], &[]);
        held(v, "the unit's earlier provider counts");
        // …while the same unit with only this launch in its history is re-admitted on.
        let mut ex = vec![crate::validator::DETERMINISTIC_VALIDATOR_SEAT, "codex"];
        assert!(readmit_validator_author(
            &mut ex,
            &input.unit,
            "codex",
            &two,
            Some(&["chatgpt.com:443".to_string()]),
            &judge_without_claude,
        )
        .is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (coord codex-check on #1547) A same-provider approval never holds a gate while an
    /// independent seat is there: Claude's work, Pi on Claude's provider, Codex on another — in
    /// either roster order, Codex judges and its approval stands. With no seat on another provider
    /// the approval is discarded and the gate holds.
    /// (crew#972, SAYS == DOES) The launch's coverage answer ([`crate::judge_coverage`]) against the
    /// gate itself: for every work seat of every roster, a unit that seat built goes through the
    /// real default-judge path ([`run_unit_and_judge_with_roster`]: the registry projected onto the
    /// run, the bench, the rotation, the observed-provider check), with each seat's CURRENT
    /// provider as the gateway would record it. When the current providers are the observed history,
    /// the seat whose approval stands is the first judge the launch named that is not seen sharing,
    /// and no such judge means no standing approval. When they differ (a seat seen sharing is
    /// unobserved now), the seat that judges is still one the launch named.
    #[test]
    fn crew_972_launch_coverage_agrees_with_the_gate() {
        use crate::observed_provider::{record_receipt, take_receipts};
        use std::process::Command;
        const ANTHROPIC: &str = "api.anthropic.com:443";
        const OPENAI: &str = "chatgpt.com:443";

        struct Gate {
            /// Each seat's provider at this gate (`None`: unobserved).
            now: Vec<(String, Option<&'static str>)>,
        }
        impl StepRunner for Gate {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                let seat = input.unit.assigned_cli.clone().unwrap_or_default();
                let provider = self
                    .now
                    .iter()
                    .find(|(k, _)| *k == seat)
                    .and_then(|(_, p)| *p);
                record_receipt(&seat, provider.map(|p| vec![p.to_string()]));
                let mut out = StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "did".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                };
                if input.unit.session_id == "validator" {
                    out.output = "PASS\nfine\nPASS".into();
                } else if let Some(wd) = &input.workdir {
                    std::fs::write(wd.join("note.txt"), format!("{seat}\n")).unwrap();
                }
                out
            }
        }
        fn sh(cwd: &std::path::Path, args: &[&str]) {
            // spawn-audit: test-only — a git fixture building the layout under test.
            let out = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .expect("git runs");
            assert!(out.status.success(), "git {args:?}: {out:?}");
        }

        let base = std::env::temp_dir().join(format!("wcore-972-cov-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        sh(&repo, &["init", "-q", "."]);
        sh(&repo, &["config", "user.email", "t@example.invalid"]);
        sh(&repo, &["config", "user.name", "t"]);
        sh(&repo, &["config", "commit.gpgsign", "false"]);
        sh(&repo, &["config", "core.autocrlf", "false"]);
        std::fs::write(repo.join("README.md"), "base\n").unwrap();
        sh(&repo, &["add", "-A"]);
        sh(&repo, &["commit", "-qm", "base"]);
        let wt = base.join("wt");
        sh(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                wt.to_str().unwrap(),
                "-b",
                "wicked/cov",
            ],
        );
        let baseline = crate::worktree_guard::snapshot(&wt, &repo).unwrap();

        /// One seat: name (an instance key `x#2` allowed), the launch record's binary, the registry
        /// record's binary (`None`: no registry record), provider seen before the launch, provider at
        /// the gate.
        struct S {
            name: &'static str,
            launch: &'static str,
            registry: Option<&'static str>,
            seen: Option<&'static str>,
            now: Option<&'static str>,
        }
        fn s(
            name: &'static str,
            bin: &'static str,
            seen: Option<&'static str>,
            now: Option<&'static str>,
        ) -> S {
            S {
                name,
                launch: bin,
                registry: Some(bin),
                seen,
                now,
            }
        }
        struct Case {
            tag: &'static str,
            seats: Vec<S>,
            /// The registry lists the run's records in reverse launch order.
            registry_reversed: bool,
            /// Launch records the launcher benched (health unusable); their registry records stay healthy.
            benched: &'static [&'static str],
            /// Launch records marked ballot-only; their registry records stay work-eligible.
            ballot_only: &'static [&'static str],
            /// The work seats, said independently of the code under test.
            authors: &'static [&'static str],
            /// `Some(covered)` when the gate's providers are the observed history.
            covered: Option<bool>,
        }
        let a = Some(ANTHROPIC);
        let o = Some(OPENAI);
        let cases = vec![
            Case {
                tag: "cc",
                seats: vec![s("claude", "claude", a, a), s("codex", "codex", o, o)],
                registry_reversed: false,
                benched: &[],
                ballot_only: &[],
                authors: &["claude", "codex"],
                covered: Some(true),
            },
            Case {
                tag: "c1",
                seats: vec![s("claude", "claude", a, a)],
                registry_reversed: false,
                benched: &[],
                ballot_only: &[],
                authors: &["claude"],
                covered: Some(false),
            },
            Case {
                tag: "cpx",
                seats: vec![
                    s("claude", "claude", a, a),
                    s("pi", "pi", a, a),
                    s("codex", "codex", o, o),
                ],
                registry_reversed: false,
                benched: &[],
                ballot_only: &[],
                authors: &["claude", "pi", "codex"],
                covered: Some(true),
            },
            Case {
                tag: "xpc",
                seats: vec![
                    s("codex", "codex", o, o),
                    s("pi", "pi", a, a),
                    s("claude", "claude", a, a),
                ],
                registry_reversed: false,
                benched: &[],
                ballot_only: &[],
                authors: &["codex", "pi", "claude"],
                covered: Some(true),
            },
            // The registry's order is not the launch's: the gate walks the registry's.
            Case {
                tag: "rev",
                seats: vec![
                    s("claude", "claude", None, None),
                    s("pi", "pi", None, None),
                    s("codex", "codex", None, None),
                ],
                registry_reversed: true,
                benched: &[],
                ballot_only: &[],
                authors: &["claude", "pi", "codex"],
                covered: Some(true),
            },
            // The registry's record of `pi` runs claude: the gate reads the registry's record.
            Case {
                tag: "rec",
                seats: vec![
                    s("claude", "claude", None, None),
                    S {
                        name: "pi",
                        launch: "pi",
                        registry: Some("claude"),
                        seen: None,
                        now: None,
                    },
                ],
                registry_reversed: false,
                benched: &[],
                ballot_only: &[],
                authors: &["claude", "pi"],
                covered: Some(false),
            },
            Case {
                tag: "unobs",
                seats: vec![s("claude", "claude", a, a), s("agy", "agy", None, None)],
                registry_reversed: false,
                benched: &[],
                ballot_only: &[],
                authors: &["claude", "agy"],
                covered: Some(true),
            },
            Case {
                tag: "shared",
                seats: vec![s("claude", "claude", a, a), s("pi", "pi", a, a)],
                registry_reversed: false,
                benched: &[],
                ballot_only: &[],
                authors: &["claude", "pi"],
                covered: Some(false),
            },
            // Seen sharing before, unobserved at the gate: the gate takes the approval, and the
            // launch named that seat (flagged, not counted as covered).
            Case {
                tag: "drift",
                seats: vec![s("claude", "claude", a, a), s("pi", "pi", a, None)],
                registry_reversed: false,
                benched: &[],
                ballot_only: &[],
                authors: &["claude", "pi"],
                covered: None,
            },
            Case {
                tag: "quoted",
                seats: vec![
                    s("a", "\"/opt/Seat Tools/claude\"", None, None),
                    s("b", "\"/opt/Seat Tools/codex\"", None, None),
                ],
                registry_reversed: false,
                benched: &[],
                ballot_only: &[],
                authors: &["a", "b"],
                // (core#1528) Read quote-aware, as the launcher reads it: claude and codex.
                covered: Some(true),
            },
            Case {
                tag: "alias",
                seats: vec![
                    s("claude", "claude", None, None),
                    s("sonnet", "claude", None, None),
                ],
                registry_reversed: false,
                benched: &[],
                ballot_only: &[],
                authors: &["claude", "sonnet"],
                covered: Some(false),
            },
            // An instance seat: the gate anchors its rotation on the instance's CLI record.
            Case {
                tag: "inst",
                seats: vec![
                    s("claude", "claude", None, None),
                    s("codex#2", "codex", None, None),
                    s("pi", "pi", None, None),
                ],
                registry_reversed: false,
                benched: &[],
                ballot_only: &[],
                authors: &["claude", "codex#2", "pi"],
                covered: Some(true),
            },
            // A launcher bench (signed out) and a ballot-only launch record whose registry record works.
            Case {
                tag: "bench",
                seats: vec![
                    s("claude", "claude", None, None),
                    s("codex", "codex", None, None),
                    s("pi", "pi", None, None),
                ],
                registry_reversed: false,
                benched: &["codex"],
                ballot_only: &["pi"],
                authors: &["claude"],
                covered: Some(true),
            },
        ];
        for case in cases {
            let tag = case.tag;
            let key = |n: &str| format!("jc-{tag}-{n}");
            let clis: Vec<crate::AgenticCli> = case
                .seats
                .iter()
                .map(|x| {
                    let mut c = seat(&key(x.name), &format!("{} -p {{PROMPT}}", x.launch));
                    if case.benched.contains(&x.name) {
                        c.health = Some(wicked_council::types::SeatHealth::unusable("signed out"));
                    }
                    if case.ballot_only.contains(&x.name) {
                        c.seat_eligible_for_work = false;
                    }
                    c
                })
                .collect();
            let mut registry: Vec<crate::AgenticCli> = case
                .seats
                .iter()
                // An instance's record is its CLI's (`codex#2` runs on the registry's `codex`).
                .filter_map(|x| {
                    x.registry.map(|bin| {
                        seat(
                            &key(crate::team::runner::seat_key(x.name)),
                            &format!("{bin} -p {{PROMPT}}"),
                        )
                    })
                })
                .collect();
            if case.registry_reversed {
                registry.reverse();
            }
            registry.push(seat(&key("outside"), "outsider -p {PROMPT}"));
            for x in &case.seats {
                if let Some(p) = x.seen {
                    record_receipt(&key(x.name), Some(vec![p.to_string()]));
                }
            }
            let _ = take_receipts();
            // The launch's bench reads the floor: pinned to the container floor (no engine bench)
            // while the answer is computed.
            let cov = {
                let _env = crate::test_env::ENV_LOCK
                    .write()
                    .unwrap_or_else(|p| p.into_inner());
                let prev = std::env::var_os(crate::container_floor::SEAT_FLOOR_ENV);
                std::env::set_var(crate::container_floor::SEAT_FLOOR_ENV, "container");
                let cov = crate::independence::judge_coverage_in(
                    &clis,
                    &registry,
                    false,
                    true,
                    &crate::observed_provider::last_seen,
                );
                match prev {
                    Some(v) => std::env::set_var(crate::container_floor::SEAT_FLOOR_ENV, v),
                    None => std::env::remove_var(crate::container_floor::SEAT_FLOOR_ENV),
                }
                cov
            };
            let named: Vec<String> = cov.authors.iter().map(|x| x.seat.clone()).collect();
            let expected: Vec<String> = case.authors.iter().map(|n| key(n)).collect();
            assert_eq!(named, expected, "{tag}: the work seats");
            if let Some(c) = case.covered {
                assert_eq!(cov.covered, c, "{tag}: {cov:?}");
            }
            for x in &cov.authors {
                assert!(
                    x.judges.iter().all(|j| j.seat != key("outside")),
                    "{tag}: {x:?}"
                );
                // No seat is both a judge and a non-judge (an instance maps onto its CLI's record).
                for n in &x.not_judges {
                    assert!(
                        !x.judges.iter().any(|j| j.seat == n.seat
                            || j.seat == crate::team::runner::seat_key(&n.seat)),
                        "{tag}: {n:?} is also a judge: {x:?}"
                    );
                }
            }
            let run_roster: Vec<String> = clis.iter().map(|c| c.key.clone()).collect();
            let bench: Vec<String> = case.benched.iter().map(|n| key(n)).collect();
            let gate = Gate {
                now: case.seats.iter().map(|x| (key(x.name), x.now)).collect(),
            };
            let r: Arc<dyn StepRunner> = Arc::new(gate);
            for author in &expected {
                let x = cov.authors.iter().find(|x| &x.seat == author).unwrap();
                let mut unit = crate::domain::WorkUnit::pending("r:u1", "r", 1, "Add a note");
                unit.assigned_cli = Some(author.clone());
                // As dispatch stamps it.
                unit.authored_by = vec![author.clone()];
                unit.default_floor = true;
                unit.worktree_baseline = Some(baseline.clone());
                let input = StepInput {
                    base_commit: None,
                    run_id: "r".into(),
                    unit_ix: 0,
                    attempt: 0,
                    unit,
                    workflow_id: "wf-r".into(),
                    entity_mode: EntityMode::Isolated,
                    workdir: Some(wt.clone()),
                    governance: None,
                    prior_outputs: vec![],
                    elicitation_epoch: 0,
                    process_gen: None,
                    launch_seq: 0,
                    required_skills: Vec::new(),
                };
                let noop: &DeltaSink = &|_: &str| {};
                let (_o, v, _e) = run_unit_and_judge_with_roster(
                    &r,
                    &input,
                    None,
                    noop,
                    &registry,
                    &run_roster,
                    &bench,
                );
                let _ = take_receipts();
                let stood = v
                    .as_ref()
                    .filter(|v| v.pass)
                    .and_then(|v| v.judge_cli.clone());
                let first_unflagged = x
                    .judges
                    .iter()
                    .find(|j| j.seen_sharing.is_none())
                    .map(|j| j.seat.clone());
                if case.covered.is_some() {
                    assert_eq!(
                        stood, first_unflagged,
                        "{tag}: {author}'s work: {x:?} / {v:?}"
                    );
                } else {
                    let s = stood
                        .unwrap_or_else(|| panic!("{tag}: {author}: no approval stood: {v:?}"));
                    assert!(
                        x.judges.iter().any(|j| j.seat == s),
                        "{tag}: {s} judged, not named: {x:?}"
                    );
                }
            }
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn core_1543_an_independent_seat_later_in_the_roster_judges_before_any_hold() {
        struct Gatewayed {
            asked: std::sync::Mutex<Vec<String>>,
        }
        impl StepRunner for Gatewayed {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                let seat = input.unit.assigned_cli.clone().unwrap_or_default();
                let provider = if seat == "codex" {
                    "chatgpt.com:443"
                } else {
                    "api.anthropic.com:443"
                };
                crate::observed_provider::record_receipt(&seat, Some(vec![provider.into()]));
                if input.unit.session_id == "validator" {
                    self.asked.lock().unwrap().push(seat.clone());
                }
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "PASS\nchecked\nPASS".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }
        let dir = std::env::temp_dir().join(format!("wcore-1547-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut unit = crate::domain::WorkUnit::pending("r:u1", "r", 1, "do the work");
        unit.assigned_cli = Some("claude".into());
        unit.validator = Some(crate::validator::DeterministicValidator {
            criterion: "the work is correct".into(),
            script: "test -f x".into(),
            approved: true,
        });
        let input = StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 0,
            attempt: 0,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(dir.clone()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        let noop: &DeltaSink = &|_: &str| {};
        let run = |order: &[&str]| {
            let roster: Vec<crate::AgenticCli> = order
                .iter()
                .map(|k| seat(k, &format!("{k} -p {{PROMPT}}")))
                .collect();
            let runner = Arc::new(Gatewayed {
                asked: std::sync::Mutex::new(Vec::new()),
            });
            let r: Arc<dyn StepRunner> = runner.clone();
            let (_o, v, e) =
                run_unit_and_judge_with_roster(&r, &input, None, noop, &roster, &[], &[]);
            let asked = runner.asked.lock().unwrap().clone();
            (v, e.judge_skipped, asked)
        };
        for order in [["claude", "pi", "codex"], ["pi", "claude", "codex"]] {
            let (v, skipped, asked) = run(&order);
            let v = v.unwrap_or_else(|| panic!("{order:?}: held: {skipped:?} (asked {asked:?})"));
            assert_eq!(
                v.judge_cli.as_deref(),
                Some("codex"),
                "{order:?}: {asked:?}"
            );
            assert!(v.pass, "{order:?}");
            assert!(skipped.is_none(), "{order:?}: {skipped:?}");
        }
        // No seat on another provider: the search runs out and the gate holds (a seat failure,
        // never the same-provider approval).
        let (v, _, _) = run(&["claude", "pi"]);
        let v = v.expect("a hold");
        assert!(!v.pass && v.judge_cli.is_none());
        assert!(
            v.seat_failure
                .as_deref()
                .is_some_and(|w| w.contains("no judge independent")),
            "{v:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (coord codex-check 2 on #1547) ONE search for an independent judge, run by the rotation and
    /// the fallback ladder alike: Pi's work observed on Anthropic, codex and copilot benched, the
    /// ladder's seats claude (Anthropic) then agy. Claude's approval is not independent and never
    /// ends the search: agy judges. And the rotation running out hands the search to the ladder
    /// (`judge_error_or_fallback`), never to a hold while a ladder seat is independent.
    #[test]
    fn core_1543_the_fallback_ladder_continues_the_same_independent_search() {
        struct Gw;
        impl StepRunner for Gw {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                let seat = input.unit.assigned_cli.clone().unwrap_or_default();
                let provider = match seat.as_str() {
                    "agy" => "generativelanguage.googleapis.com:443",
                    "codex" | "copilot" => "chatgpt.com:443",
                    _ => "api.anthropic.com:443",
                };
                crate::observed_provider::record_receipt(&seat, Some(vec![provider.into()]));
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "PASS\nchecked\nPASS".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }
        let work = crate::observed_provider::Observed {
            providers: vec!["api.anthropic.com:443".into()],
            complete: true,
        };
        let _judging = crate::observed_provider::JudgingWork::of(&work);
        crate::observed_provider::take_receipts();
        let candidates = vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("agy", "agy -p {PROMPT}"),
        ];
        let noop_refusals = |_: &[(String, String)]| {};
        let noop: &DeltaSink = &|_: &str| {};
        match fallback_judge(
            "agent validator",
            "the work is correct",
            "work",
            &["pi"],
            &candidates,
            vec!["codex".into(), "copilot".into()],
            "codex and copilot benched (quota)".into(),
            &Gw,
            &noop_refusals,
            noop,
            None,
        ) {
            FallbackJudge::Answered((av, decision)) => {
                assert_eq!(decision, Some(JudgeDecision::Pass));
                assert_eq!(av.judge_cli.as_deref(), Some("agy"), "{av:?}");
                assert!(av.pass);
            }
            FallbackJudge::NoCandidate => panic!("no candidate"),
            FallbackJudge::Failed(f) => panic!("held: {f:?}"),
        }
        // With agy also on the work's provider, the ladder runs out: a hold (seat failure).
        let only_same = vec![seat("claude", "claude -p {PROMPT}")];
        assert!(matches!(
            fallback_judge(
                "agent validator",
                "c",
                "w",
                &["pi"],
                &only_same,
                vec![],
                String::new(),
                &Gw,
                &noop_refusals,
                noop,
                None,
            ),
            FallbackJudge::Failed(_)
        ));
    }

    /// (codex confirmation on #1547, mixed exhaustion) A seat that wrote a verdict and exited
    /// non-zero ends the search with the hold even beside a same-provider approval: the ladder is
    /// never asked, so a fallback approval cannot paper over that REJECT.
    #[test]
    fn core_1543_a_verdict_bearing_failure_holds_beside_a_same_provider_approval() {
        struct Asked(std::sync::Mutex<Vec<String>>);
        impl StepRunner for Asked {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                let seat = input.unit.assigned_cli.clone().unwrap_or_default();
                self.0.lock().unwrap().push(seat.clone());
                crate::observed_provider::record_receipt(
                    &seat,
                    Some(vec!["generativelanguage.googleapis.com:443".into()]),
                );
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "PASS\nchecked\nPASS".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }
        let work = crate::observed_provider::Observed {
            providers: vec!["api.anthropic.com:443".into()],
            complete: true,
        };
        let _judging = crate::observed_provider::JudgingWork::of(&work);
        crate::observed_provider::take_receipts();
        let mut agy = seat("agy", "agy -p {PROMPT}");
        agy.binary = "agy".into();
        let pool = vec![agy];
        let registry = vec![seat("pi", "pi -p {PROMPT}"), pool[0].clone()];
        let runner = Asked(std::sync::Mutex::new(Vec::new()));
        let e: anyhow::Error = crate::validator::NoIndependentJudge {
            seats: vec!["claude".into()],
            refusals: vec!["codex: exited 1".into()],
            ..Default::default()
        }
        .into();
        let refused = vec![("codex".to_string(), "REJECT\nbroken\nREJECT".to_string())];
        let noop_refusals = |_: &[(String, String)]| {};
        let noop: &DeltaSink = &|_: &str| {};
        let (v, decision) = judge_error_or_fallback(
            "agent validator",
            e,
            &refused,
            "the work is correct",
            "work",
            &["pi"],
            Some(vec![]),
            &[],
            &[],
            JudgeFallbackCtx {
                pool: &pool,
                registry: &registry,
                bench: &[],
                work_authors: &[],
                author_binaries: Some(&[]),
                reprobe: false,
                rule_council: None,
                stand_in_judge: None,
            },
            &runner,
            &noop_refusals,
            noop,
            None,
        );
        assert_eq!(decision, None);
        assert!(!v.pass && v.judge_cli.is_none(), "{v:?}");
        assert!(
            v.seat_failure
                .as_deref()
                .is_some_and(|w| w.contains("no judge independent")),
            "{v:?}"
        );
        assert!(runner.0.lock().unwrap().is_empty(), "the ladder was asked");
    }

    /// (g23) `rejudge_seats_for(.., aware = false)` IS `rejudge_seats`: across evaluator and
    /// non-evaluator units, a pinned gate and an unpinned one, with and without creators or a
    /// creator fallback, an unaware read is the same eligible list and the same missing reasons.
    #[test]
    fn g23_rejudge_seats_for_unaware_equals_rejudge_seats_across_contracts() {
        let roster = vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("codex", "codex exec {PROMPT}"),
            seat("pi", "pi ask {PROMPT}"),
        ];
        for run in [
            vec!["claude", "codex"],
            vec!["claude", "codex", "pi"],
            vec!["codex"],
        ] {
            let run: Vec<String> = run.into_iter().map(String::from).collect();
            for role in [
                crate::workflow::PhaseRole::Evaluator,
                crate::workflow::PhaseRole::Creator,
                crate::workflow::PhaseRole::Neutral,
            ] {
                for pinned in [false, true] {
                    for creators in [vec![], vec!["claude".to_string()]] {
                        let mut unit = crate::domain::WorkUnit::pending("r:u", "r", 3, "review");
                        unit.assigned_cli = Some("codex".into());
                        unit.role = role;
                        if pinned {
                            unit.validator = Some(crate::validator::DeterministicValidator {
                                criterion: "c".into(),
                                script: "true".into(),
                                approved: true,
                            });
                        }
                        let a = rejudge_seats(
                            &unit,
                            &roster,
                            &run,
                            &[],
                            &creators,
                            Some(&[]),
                            &[],
                            &roster,
                        );
                        let b = rejudge_seats_for(
                            &unit,
                            &roster,
                            &run,
                            &[],
                            &creators,
                            Some(&[]),
                            &[],
                            &roster,
                            false,
                        );
                        assert_eq!(
                            a, b,
                            "{role:?} pinned={pinned} creators={creators:?} run={run:?}"
                        );
                    }
                }
            }
        }
    }

    /// (g23) On an AWARE run the creator-only remainder is empty (the creator is never re-admitted),
    /// where the unaware read names the creator; with a distinct seat both read the same; a
    /// non-evaluator unit (no creators) and a run without creators read the same either way.
    #[test]
    fn g23_aware_rejudge_seats_excludes_creators_outright_unaware_readmits_them() {
        let roster = vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("codex", "codex exec {PROMPT}"),
            seat("pi", "pi ask {PROMPT}"),
        ];
        let creators = vec!["claude".to_string()];
        let mut review = crate::domain::WorkUnit::pending("r:u", "r", 3, "review");
        review.assigned_cli = Some("codex".into());
        review.role = crate::workflow::PhaseRole::Evaluator;
        let two: Vec<String> = vec!["claude".into(), "codex".into()];
        let (unaware, _) = rejudge_seats_for(
            &review,
            &roster,
            &two,
            &[],
            &creators,
            Some(&[]),
            &[],
            &roster,
            false,
        );
        let (aware, missing) = rejudge_seats_for(
            &review,
            &roster,
            &two,
            &[],
            &creators,
            Some(&[]),
            &[],
            &roster,
            true,
        );
        assert_eq!(
            unaware,
            ["claude"],
            "the rotation's fallback re-admits the creator"
        );
        assert!(aware.is_empty(), "{aware:?}");
        assert!(
            missing
                .iter()
                .any(|m| m.seat == "claude" && m.reason == "created the work this review reads"),
            "{missing:?}"
        );
        let three: Vec<String> = vec!["claude".into(), "codex".into(), "pi".into()];
        assert_eq!(
            rejudge_seats_for(
                &review,
                &roster,
                &three,
                &[],
                &creators,
                Some(&[]),
                &[],
                &roster,
                true
            ),
            rejudge_seats_for(
                &review,
                &roster,
                &three,
                &[],
                &creators,
                Some(&[]),
                &[],
                &roster,
                false
            ),
            "a distinct seat exists: aware and unaware agree"
        );
        let mut fix = review.clone();
        fix.role = crate::workflow::PhaseRole::Creator;
        assert_eq!(
            rejudge_seats_for(
                &fix,
                &roster,
                &two,
                &[],
                &creators,
                Some(&[]),
                &[],
                &roster,
                true
            ),
            rejudge_seats_for(
                &fix,
                &roster,
                &two,
                &[],
                &creators,
                Some(&[]),
                &[],
                &roster,
                false
            ),
            "a non-evaluator unit has no creators to exclude"
        );
        assert_eq!(
            rejudge_seats_for(
                &review,
                &roster,
                &two,
                &[],
                &[],
                Some(&[]),
                &[],
                &roster,
                true
            ),
            rejudge_seats_for(
                &review,
                &roster,
                &two,
                &[],
                &[],
                Some(&[]),
                &[],
                &roster,
                false
            ),
            "no creators: no creator fallback to change"
        );
    }

    #[test]
    fn rejudge_seats_name_the_eligible_judge_and_why_the_rest_cannot() {
        let mut unit = crate::domain::WorkUnit::pending("r:u4", "r", 4, "fix the retry");
        unit.assigned_cli = Some("agy".into());
        unit.validator = Some(crate::validator::DeterministicValidator {
            criterion: "c".into(),
            script: "true".into(),
            approved: true,
        });
        let mut copilot = seat("copilot", "copilot -p {PROMPT}");
        copilot.health = Some(wicked_council::types::SeatHealth {
            usable: false,
            reason: Some("signed out".into()),
        });
        let roster = vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("agy", "agy run {PROMPT}"),
            seat("pi", "pi ask {PROMPT}"),
            seat("opencode", "opencode run {PROMPT}"),
            copilot,
        ];
        let run: Vec<String> = ["claude", "agy", "pi", "opencode", "copilot"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        // (PRODUCT-WORKS J4) A quota bench that is not due yet keeps the seat out.
        let mut bench = vec![crate::domain::BenchedSeat {
            cli: "opencode".into(),
            reason: "quota_exhausted (no success in the run)".into(),
            source: "judge".into(),
            governed_only: false,
            benched_until: Some(crate::seat_bench::now_ms() + 60 * 60 * 1000),
            strikes: 1,
            replaced: None,
        }];
        let (eligible, missing) =
            rejudge_seats(&unit, &roster, &run, &bench, &[], Some(&[]), &[], &roster);
        assert_eq!(eligible, ["pi"]);
        // …and once it is due, the seat is a candidate: the re-judge's attempt re-probes it.
        bench[0].benched_until = Some(crate::seat_bench::now_ms() - 1);
        let (due, _) = rejudge_seats(&unit, &roster, &run, &bench, &[], Some(&[]), &[], &roster);
        assert_eq!(due, ["pi", "opencode"]);
        let why = |k: &str| {
            missing
                .iter()
                .find(|m| m.seat == k)
                .map(|m| m.reason.clone())
                .unwrap_or_else(|| panic!("{k} missing: {missing:?}"))
        };
        assert_eq!(why("agy"), "built this work");
        assert!(why("claude").contains("pinned validator"), "{missing:?}");
        assert!(
            why("opencode").starts_with("benched for this run: quota_exhausted"),
            "{missing:?}"
        );
        assert_eq!(why("copilot"), "not usable now: signed out");
        let (none, _) = rejudge_seats(
            &unit,
            &roster,
            &["claude".to_string(), "agy".to_string()],
            &bench,
            &[],
            Some(&[]),
            &[],
            &roster,
        );
        assert!(none.is_empty(), "{none:?}");

        // (core#954) An evaluator's creators are excluded unless that leaves no preferred seat —
        // then the rotation re-admits them, before any fallback judge.
        let mut review = crate::domain::WorkUnit::pending("r:u5", "r", 5, "review the fix");
        review.role = crate::workflow::PhaseRole::Evaluator;
        review.assigned_cli = Some("agy".into());
        let fallback = vec![seat("claude", "claude -p {PROMPT}")];
        let run2: Vec<String> = ["agy", "pi"].iter().map(|s| s.to_string()).collect();
        let (seats, missing) = rejudge_seats(
            &review,
            &roster,
            &run2,
            &[],
            &["pi".to_string()],
            Some(&[]),
            &fallback,
            &roster,
        );
        assert_eq!(
            seats.first().map(String::as_str),
            Some("pi"),
            "{seats:?} {missing:?}"
        );
        // Every preferred judge benched, and an author whose binary is unknown: no fallback judge
        // can be shown distinct from it, so none is eligible.
        // (core#1479) A sign-in bench lifts after its backoff: these are freshly stamped, not due.
        let all_benched: Vec<crate::domain::BenchedSeat> = ["pi", "opencode"]
            .iter()
            .map(|k| crate::domain::BenchedSeat {
                cli: (*k).into(),
                reason: "signed out".into(),
                source: "judge".into(),
                governed_only: false,
                benched_until: Some(crate::seat_bench::now_ms() + 3_600_000),
                strikes: 1,
                replaced: None,
            })
            .collect();
        let (unknown, _) = rejudge_seats(
            &unit,
            &roster,
            &run,
            &all_benched,
            &[],
            None,
            &fallback,
            &roster,
        );
        assert!(unknown.is_empty(), "{unknown:?}");
    }

    /// (crew#972, rig run 115fabdb review ord 7) The re-judge readiness mirrors the rotation: a
    /// team monitor that raised findings stays out while another judge is left, and is the
    /// eligible judge when none is (claude the validator author and creator, pi the reviewer,
    /// copilot benched for quota).
    #[test]
    fn a_monitor_is_the_eligible_judge_when_no_other_seat_is_left_972() {
        let roster = vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("codex", "codex exec {PROMPT}"),
            seat("pi", "pi ask {PROMPT}"),
            seat("copilot", "copilot -p {PROMPT}"),
        ];
        let run: Vec<String> = ["claude", "codex", "pi", "copilot"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut review = crate::domain::WorkUnit::pending("r:review", "r", 7, "review the fix");
        review.stage = crate::domain::StageKind::Review;
        review.role = crate::workflow::PhaseRole::Evaluator;
        review.assigned_cli = Some("pi".into());
        review.validator = Some(crate::validator::DeterministicValidator {
            criterion: "c".into(),
            script: "true".into(),
            approved: true,
        });
        review.requested_rejudge = Some(crate::domain::RequestedRejudge {
            output: "VERDICT: PASS".into(),
            attempt: 1,
            seats: Vec::new(),
            monitors: vec!["codex".into()],
            team: None,
            consumed: false,
            at: 0,
        });
        let creators = ["claude".to_string()];
        let (seats, missing) = rejudge_seats(
            &review,
            &roster,
            &run,
            &[],
            &creators,
            Some(&["claude".to_string()]),
            &[],
            &roster,
        );
        assert_eq!(seats, ["copilot"], "the monitor stays out: {missing:?}");
        assert!(
            missing
                .iter()
                .any(|m| m.seat == "codex" && m.reason.starts_with("monitored this step")),
            "{missing:?}"
        );
        let bench = vec![crate::domain::BenchedSeat {
            cli: "copilot".into(),
            reason: "recent quota_exhausted".into(),
            source: "judge".into(),
            governed_only: false,
            benched_until: Some(crate::seat_bench::now_ms() + 60 * 60 * 1000),
            strikes: 1,
            replaced: None,
        }];
        let (seats, missing) = rejudge_seats(
            &review,
            &roster,
            &run,
            &bench,
            &creators,
            Some(&["claude".to_string()]),
            &[],
            &roster,
        );
        assert_eq!(seats, ["codex"], "the monitor is re-admitted: {missing:?}");

        // (xreview on #1165) A creator that also monitored stays out as a creator when the
        // monitors are re-admitted: codex built the work and monitored, agy monitored.
        let roster = vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("codex", "codex exec {PROMPT}"),
            seat("pi", "pi ask {PROMPT}"),
            seat("agy", "agy run {PROMPT}"),
        ];
        let run: Vec<String> = ["claude", "codex", "pi", "agy"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        review.requested_rejudge.as_mut().unwrap().monitors = vec!["codex".into(), "agy".into()];
        let (seats, missing) = rejudge_seats(
            &review,
            &roster,
            &run,
            &[],
            &["codex".to_string()],
            Some(&["codex".to_string()]),
            &[],
            &roster,
        );
        assert_eq!(seats, ["agy"], "never the creator: {missing:?}");
        assert!(
            missing
                .iter()
                .any(|m| m.seat == "codex" && m.reason == "created the work this review reads"),
            "{missing:?}"
        );
    }

    /// (core#1143, rig run 85ddad0d) The judge pool states each excluded seat's reason as the run
    /// records it: at a REVIEW gate, the reviewer's own seat wrote the review (it never judges its
    /// own verdict) and did not build the work; the creator built it. A neutral test step's seat
    /// ran that step. Only a building unit's own seat "built this work".
    #[test]
    fn the_judge_pool_never_says_a_reviewer_built_the_work_1143() {
        let roster = vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("codex", "codex exec {PROMPT}"),
            seat("pi", "pi ask {PROMPT}"),
        ];
        let run: Vec<String> = ["claude", "codex", "pi"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let why = |unit: &crate::domain::WorkUnit, k: &str| {
            let (_, missing) = rejudge_seats(
                unit,
                &roster,
                &run,
                &[],
                &["claude".to_string()],
                Some(&["claude".to_string()]),
                &[],
                &roster,
            );
            missing
                .iter()
                .find(|m| m.seat == k)
                .map(|m| m.reason.clone())
                .unwrap_or_else(|| panic!("{k} missing: {missing:?}"))
        };
        let mut review = crate::domain::WorkUnit::pending("r:review", "r", 5, "review the fix");
        review.stage = crate::domain::StageKind::Review;
        review.role = crate::workflow::PhaseRole::Evaluator;
        review.assigned_cli = Some("codex".into());
        assert_eq!(
            why(&review, "codex"),
            "wrote this review, so it never judges its own verdict"
        );
        assert_eq!(why(&review, "claude"), "created the work this review reads");

        let mut reproduce = crate::domain::WorkUnit::pending("r:reproduce", "r", 3, "reproduce it");
        reproduce.stage = crate::domain::StageKind::Test;
        reproduce.role = crate::workflow::PhaseRole::Neutral;
        reproduce.assigned_cli = Some("codex".into());
        assert_eq!(
            why(&reproduce, "codex"),
            "ran this step, so it never judges its own output"
        );

        let mut fix = crate::domain::WorkUnit::pending("r:fix", "r", 4, "fix the flake");
        fix.stage = crate::domain::StageKind::Build;
        fix.role = crate::workflow::PhaseRole::Creator;
        fix.assigned_cli = Some("claude".into());
        assert_eq!(why(&fix, "claude"), BUILT_THIS_WORK);
        // A reviewer recorded as an author (a floor fix changed the tree on it) did build part.
        review.authored_by = vec!["codex".into()];
        assert_eq!(why(&review, "codex"), BUILT_THIS_WORK);

        // (xreview on #1147) A guarded read step on codex whose tree claude's floor fix changed:
        // claude built that, codex only ran the step.
        let mut recon = crate::domain::WorkUnit::pending("r:scope", "r", 1, "scope the change");
        recon.stage = crate::domain::StageKind::Recon;
        recon.role = crate::workflow::PhaseRole::Neutral;
        recon.executes_code = false;
        recon.worktree_guarded = true;
        recon.assigned_cli = Some("codex".into());
        recon.authored_by = vec!["claude".into()];
        assert!(
            crate::pipeline::authors_work(&recon),
            "the step has a recorded author"
        );
        assert_eq!(
            why(&recon, "codex"),
            "ran this step, so it never judges its own output"
        );
        assert_eq!(why(&recon, "claude"), BUILT_THIS_WORK);
    }

    /// (#539) When the pinned-validator path skips the judge (no distinct seat), the DEFAULT floor
    /// must NOT convene a judge either — even though a seat that is distinct for the default path
    /// (excluded=[creator only]) exists. The fix gates the default arm on `judge_skipped.is_none()`.
    ///
    /// Roster {claude, pi}, creator pi, approved validator:
    ///   pinned excluded=[claude (det author), pi (creator)] → no distinct seat → judge_skipped set
    ///   default excluded=[pi] → claude IS distinct, so without the fix the default arm runs on claude
    ///   → agent_verdict=Some AND judge_skipped=Some (broken invariant)
    ///   After the fix: default arm is skipped → agent_verdict=None, judge_skipped=Some.
    #[test]
    fn pinned_judge_skip_suppresses_default_floor_with_creator_pi() {
        use crate::workflow::{StepOutput, StepRunner};
        use std::sync::Mutex;

        #[derive(Default)]
        struct CountingRunner {
            judge_calls: Mutex<u32>,
        }
        impl StepRunner for CountingRunner {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                if input.unit.session_id == "validator" {
                    *self.judge_calls.lock().unwrap() += 1;
                }
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "PASS\nok\nPASS".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "wicked-core-pinned-suppress-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut unit = crate::domain::WorkUnit::pending("r:u1", "r", 1, "do the work");
        unit.assigned_cli = Some("pi".into());
        unit.validator = Some(crate::validator::DeterministicValidator {
            criterion: "the work is correct".into(),
            script: "test -f x".into(),
            approved: true,
        });
        // default_floor = true so default_floor_applies fires (tree_changed = Some(true) via
        // fail-closed when worktree_baseline is None).
        unit.default_floor = true;

        let input = StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 0,
            attempt: 0,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(dir.clone()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        let noop: &DeltaSink = &|_: &str| {};
        // WICKED_BUS_DB must be unset so the inline path runs. Remove it for this test.
        std::env::remove_var("WICKED_BUS_DB");

        let roster = vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("pi", "pi ask {PROMPT}"),
        ];
        let rec = Arc::new(CountingRunner::default());
        let runner: Arc<dyn StepRunner> = rec.clone();
        let (_out, verdict, evidence) =
            run_unit_and_judge_with_roster(&runner, &input, None, noop, &roster, &[], &[]);

        assert!(
            verdict.is_none(),
            "pinned skip must suppress the default floor: wire must never carry \
             agentVerdict:pass together with judgeSkippedReason (#539)"
        );
        assert!(
            evidence.judge_skipped.is_some(),
            "judge_skipped must be set by the pinned path even when default_floor_applies"
        );
        assert_eq!(
            *rec.judge_calls.lock().unwrap(),
            0,
            "no judge subprocess must be spawned when the pinned path already set judge_skipped"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (#539) The judge-skip reason must name each seat's eligibility outcome and must NOT list
    /// unusable seats (empty invocation) as eligible.
    #[test]
    fn judge_skip_reason_names_per_seat_outcome_and_excludes_unusable_from_eligible() {
        use crate::workflow::{StepOutput, StepRunner};

        struct NoopRunner;
        impl StepRunner for NoopRunner {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: String::new(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }

        let dir =
            std::env::temp_dir().join(format!("wicked-core-skip-reason-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut unit = crate::domain::WorkUnit::pending("r:u1", "r", 1, "do the work");
        unit.assigned_cli = Some("pi".into());
        unit.validator = Some(crate::validator::DeterministicValidator {
            criterion: "correct".into(),
            script: "true".into(),
            approved: true,
        });
        // Roster: claude (excluded as validator author), pi (excluded as creator), empty (unusable).
        // All three excluded/unusable → no distinct seat → pinned skips.
        let input = StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 0,
            attempt: 0,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(dir.clone()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        let noop: &DeltaSink = &|_: &str| {};
        std::env::remove_var("WICKED_BUS_DB");

        let runner: Arc<dyn StepRunner> = Arc::new(NoopRunner);
        let roster = vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("pi", "pi ask {PROMPT}"),
            // headless_invocation="" → unusable
            seat("ghost", ""),
        ];
        let (_out, _verdict, evidence) =
            run_unit_and_judge_with_roster(&runner, &input, None, noop, &roster, &[], &[]);

        let reason = evidence
            .judge_skipped
            .expect("judge_skipped must be set when no distinct seat exists");

        // The seat 'ghost' has an empty invocation — it must not be labeled as eligible.
        assert!(
            !reason.contains("ghost: eligible"),
            "unusable seat must not be described as eligible; got: {reason}"
        );
        // Each seat's outcome must be named.
        assert!(
            reason.contains("ghost") && reason.contains("unusable"),
            "unusable seat 'ghost' must appear with 'unusable' in reason; got: {reason}"
        );
        assert!(
            reason.contains("pi") && reason.contains("excluded"),
            "excluded creator seat 'pi' must appear with 'excluded' in reason; got: {reason}"
        );
        assert!(
            reason.contains("claude") && reason.contains("excluded"),
            "excluded validator-author seat 'claude' must appear with 'excluded' in reason; got: {reason}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn task_key_is_deterministic_per_exact_launch() {
        let generation = Some(uuid::Uuid::new_v4());
        let a = task_key(TASK_DISPATCHED, "run-1", 2, 0, generation, 1);
        let b = task_key(TASK_DISPATCHED, "run-1", 2, 0, generation, 1);
        assert_eq!(a, b, "same launch token ⇒ same key (idempotent)");
        assert_ne!(
            a,
            task_key(TASK_DISPATCHED, "run-1", 2, 1, generation, 1),
            "attempt varies the key"
        );
        assert_ne!(
            a,
            task_key(TASK_COMPLETED, "run-1", 2, 0, generation, 1),
            "event type varies the key"
        );
        assert_ne!(
            a,
            task_key(TASK_DISPATCHED, "run-1", 2, 0, generation, 2),
            "launch sequence varies the key"
        );
        assert_ne!(
            a,
            task_key(
                TASK_DISPATCHED,
                "run-1",
                2,
                0,
                Some(uuid::Uuid::new_v4()),
                1,
            ),
            "process generation varies the key"
        );
    }

    /// Verifies the `GateEvalRequest` wire format: `work_author` survives JSON serialization and
    /// `#[serde(default)]` preserves backward compat for receivers that emit the field as `null` or
    /// omit it entirely.
    ///
    /// Note: the timeout-deny behavior of `bus_request_agent_verdict` itself is not exercised here
    /// because the production timeout is 180s — too long for a unit test. The timeout path is covered
    /// by the doc-level contract guarantee: every error/timeout branch uses `bus_deny!` (infallible
    /// deny) rather than returning `None`. The serialization test below remains the regression guard
    /// for the wire contract that the evaluator daemon depends on.
    #[test]
    fn gate_eval_request_wire_format_work_author_survives_round_trip() {
        let dir =
            std::env::temp_dir().join(format!("wicked-core-bus-timeout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bus_path = dir.join("bus.db").to_str().unwrap().to_string();
        // Open the DB so it exists, but publish NO GATE_EVAL_RESPONDED — the poller will time out.
        // Use a 0-second budget so the test runs in <1s (the real budget is 180s for production).
        let _db = crate::bus::BusDb::open(&bus_path).unwrap();

        // Override the timeout to zero so the poll loop exits immediately.
        // We can't set GATE_EVAL_TIMEOUT from here (it's a const), so we call bus_request_agent_verdict
        // with a deliberately-zero-response DB and verify the verdict is a deny.
        // Since there are no GATE_EVAL_RESPONDED events and the timeout fires instantly (the const is
        // 180s in production — too long for a test), we instead verify the SHAPE of GateEvalRequest:
        // it must include `work_author`, and the serialized payload must round-trip correctly.

        let req = GateEvalRequest {
            eval_id: "test-eval-id".into(),
            criterion: "did it pass?".into(),
            work: "output text".into(),
            run_id: "run-abc".into(),
            unit_ix: 1,
            attempt: 0,
            work_author: Some("claude".into()),
            excluded_seats: Vec::new(),
            eligible_seats: Vec::new(),
        };
        let json = serde_json::to_value(&req).unwrap();

        // work_author must survive the round-trip — the daemon needs it to enforce evaluator≠creator.
        assert_eq!(
            json["work_author"],
            serde_json::json!("claude"),
            "work_author must be serialized into GateEvalRequest so the evaluator daemon can \
             exclude the work author from seat selection"
        );
        // Deserialise back — `#[serde(default)]` means an absent field deserialises to None.
        let req2: GateEvalRequest = serde_json::from_value(json).unwrap();
        assert_eq!(req2.work_author.as_deref(), Some("claude"));

        // Absent work_author (old wire compat) deserialises to None — the daemon must apply
        // maximum exclusion in that case rather than proceeding without the guard.
        let legacy = serde_json::json!({
            "eval_id": "e", "criterion": "c", "work": "w",
            "run_id": "r", "unit_ix": 0u32, "attempt": 0u32
        });
        let legacy_req: GateEvalRequest = serde_json::from_value(legacy).unwrap();
        assert!(
            legacy_req.work_author.is_none(),
            "absent work_author on old wire deserialises to None (not a parse error)"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// BUS-PATH EVALUATOR≠CREATOR — GateEvalRequest carries `work_author` so the evaluator daemon
    /// can enforce the same exclusion the inline path enforces via `excluded = [det_seat, work_author]`.
    ///
    /// This complements `agent_judge_excludes_the_work_author_seat_c1` (which covers the inline path)
    /// by verifying the WIRE CONTRACT carries the author identity across the bus boundary.
    ///
    /// Mutation test: remove the `work_author` field from `GateEvalRequest` and the assertion at the
    /// round-trip step fails — proving the field is structurally present, not just commented-about.
    #[test]
    fn gate_eval_request_carries_work_author_for_bus_path_evaluator_creator_separation() {
        // With work_author populated:
        let with_author = GateEvalRequest {
            eval_id: "e1".into(),
            criterion: "passed?".into(),
            work: "output".into(),
            run_id: "r1".into(),
            unit_ix: 0,
            attempt: 0,
            work_author: Some("agy".into()),
            excluded_seats: Vec::new(),
            eligible_seats: Vec::new(),
        };
        let v = serde_json::to_value(&with_author).unwrap();
        assert_eq!(
            v["work_author"], "agy",
            "work_author must be in the JSON payload"
        );

        // Without work_author (unit had no assigned_cli):
        let without_author = GateEvalRequest {
            eval_id: "e2".into(),
            criterion: "passed?".into(),
            work: "output".into(),
            run_id: "r1".into(),
            unit_ix: 0,
            attempt: 0,
            work_author: None,
            excluded_seats: Vec::new(),
            eligible_seats: Vec::new(),
        };
        let v2 = serde_json::to_value(&without_author).unwrap();
        assert!(
            v2["work_author"].is_null(),
            "absent work_author serialises to null so the daemon can detect and apply max-exclusion"
        );
    }

    // ── T7-a: backward-compat serde ──────────────────────────────────────────────────────────────────

    /// T7-a: A pre-DES-002 `DispatchedTask` JSON (missing `process_gen`, `launch_seq`, `is_acp`)
    /// deserializes successfully; the new fields default to `None`, `0`, and `false` respectively.
    #[test]
    fn t7a_old_dispatched_task_json_deserializes_with_defaults() {
        // Build a DispatchedTask using a real unit and serialize it to JSON, then strip the new
        // fields to simulate a pre-DES-002 payload arriving from an older sender.
        let unit = crate::domain::WorkUnit::pending("t7a:u1", "t7a", 1, "do it");
        let input = StepInput {
            base_commit: None,
            run_id: "t7a-run".into(),
            unit_ix: 0,
            attempt: 0,
            unit,
            workflow_id: "wf-t7a".into(),
            entity_mode: EntityMode::Shared,
            workdir: None,
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: Some(uuid::Uuid::new_v4()), // will be stripped below
            launch_seq: 5,                           // will be stripped below,
            required_skills: Vec::new(),
        };
        // Publish a dispatched task to a real bus db so we can round-trip through serde.
        let bus_path = tmp_bus("t7a");
        arm_exec_publisher(BusDb::shared(&bus_path).expect("arm publisher"));
        assert!(
            try_publish_dispatched(&input, None, true),
            "publish task.dispatched"
        );
        disarm_exec_publisher();

        let bus = BusDb::open(&bus_path).unwrap();
        let evs = bus.poll(TASK_DISPATCHED, 0, 10).unwrap();
        assert_eq!(evs.len(), 1);

        // Now strip the new DES-002 fields from the payload to simulate a pre-DES-002 sender.
        let mut payload = evs[0].payload.clone();
        if let Some(obj) = payload.as_object_mut() {
            obj.remove("process_gen");
            obj.remove("launch_seq");
            obj.remove("is_acp");
        }

        let task: DispatchedTask = serde_json::from_value(payload)
            .expect("pre-DES-002 payload must deserialize even without new fields");
        assert_eq!(task.process_gen, None, "process_gen defaults to None");
        assert_eq!(task.launch_seq, 0, "launch_seq defaults to 0");
        assert!(!task.is_acp, "is_acp defaults to false");

        let _ = std::fs::remove_dir_all(std::path::Path::new(&bus_path).parent().unwrap());
    }

    // ── T7-b/c: status string roundtrips ─────────────────────────────────────────────────────────────

    /// T7-b: `status_to_str(ElicitationFailed)` returns `"elicitation_failed"`.
    #[test]
    fn t7b_status_to_str_elicitation_failed() {
        assert_eq!(
            status_to_str(StepStatus::ElicitationFailed),
            "elicitation_failed"
        );
    }

    /// T7-c: `status_from_str("elicitation_failed")` returns `StepStatus::ElicitationFailed`.
    #[test]
    fn t7c_status_from_str_elicitation_failed() {
        assert_eq!(
            status_from_str("elicitation_failed"),
            StepStatus::ElicitationFailed
        );
    }

    /// T7-d: `ElicitationFailed` round-trips through the status string encoding; it does NOT
    /// fall through to the `Ok` wildcard (which would silently succeed a failed run).
    #[test]
    fn t7d_elicitation_failed_roundtrips_through_status_string() {
        let s = StepStatus::ElicitationFailed;
        assert_eq!(
            status_from_str(status_to_str(s)),
            StepStatus::ElicitationFailed,
            "ElicitationFailed must survive a serialization round-trip"
        );
        // Confirm it is NOT remapped to Ok (the wildcard arm must NOT catch it).
        assert_ne!(
            status_from_str(status_to_str(s)),
            StepStatus::Ok,
            "ElicitationFailed must NOT fall through to the Ok wildcard"
        );
    }

    // ── T7-e/f: startup reclamation ──────────────────────────────────────────────────────────────────

    fn tmp_bus(tag: &str) -> String {
        let dir =
            std::env::temp_dir().join(format!("wc-clirunner-t7-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("bus.db").to_str().unwrap().to_string()
    }

    /// T7-e: startup reclamation migrates cursor positions BEFORE deleting old rows, and deletes
    /// old rows BEFORE calling `set_stable`. After reclamation, new consumer names hold the
    /// predecessor's cursor positions, old rows are gone, and stable reflects the new consumer name.
    #[test]
    fn t7e_startup_reclamation_ordering_migrate_delete_setstable() {
        let bus_path = tmp_bus("t7e");
        let bus = BusDb::open(&bus_path).unwrap();

        let old_gen = uuid::Uuid::new_v4();
        let new_gen = uuid::Uuid::new_v4();
        let old_consumer = consumer_name(old_gen);
        let old_completed = completed_consumer_name(old_gen);
        let new_consumer = consumer_name(new_gen);
        let new_completed = completed_consumer_name(new_gen);

        // Arrange: old process left cursor rows
        bus.save_cursor(&old_consumer, 42).unwrap();
        bus.save_cursor(&old_completed, 99).unwrap();

        // Set up stable so the reclamation knows the old consumer name.
        let workspace_id = "test-workspace-t7e";
        let stable_key = format!("{CORE_STABLE_ID_KEY_PREFIX}{workspace_id}");
        // First run: create core_stable_id and set owner_key to old_consumer.
        let core_stable_id = uuid::Uuid::new_v4().to_string();
        bus.set_stable(&stable_key, &core_stable_id).unwrap();
        let owner_key = format!("cli-runner-cursor-owner-{core_stable_id}");
        bus.set_stable(&owner_key, &old_consumer).unwrap();

        // Act: reclaim
        let predecessor_gen_opt =
            reclaim_predecessor_cursors(&bus, workspace_id, &new_consumer, &new_completed);

        // Assert outer Some (no DB error)
        assert!(predecessor_gen_opt.is_some(), "reclamation must succeed");
        let predecessor_gen = predecessor_gen_opt.unwrap();

        // New consumer has the migrated positions.
        assert_eq!(
            bus.load_cursor(&new_consumer).unwrap(),
            Some(42),
            "dispatch cursor migrated to new consumer"
        );
        assert_eq!(
            bus.load_cursor(&new_completed).unwrap(),
            Some(99),
            "completed cursor migrated to new consumer"
        );
        // Old rows are deleted.
        assert_eq!(
            bus.load_cursor(&old_consumer).unwrap(),
            None,
            "old dispatch cursor deleted"
        );
        assert_eq!(
            bus.load_cursor(&old_completed).unwrap(),
            None,
            "old completed cursor deleted"
        );
        // Stable updated to new consumer.
        assert_eq!(
            bus.get_stable(&owner_key).unwrap().as_deref(),
            Some(new_consumer.as_str()),
            "stable updated to new consumer name"
        );
        // predecessor_gen derived correctly
        assert_eq!(
            predecessor_gen,
            Some(old_gen),
            "predecessor_gen matches old actor gen"
        );

        let _ = std::fs::remove_dir_all(std::path::Path::new(&bus_path).parent().unwrap());
    }

    /// T7-f: `predecessor_gen` is `Some(_)` when an old consumer exists in the stable record;
    /// `None` when no old consumer was registered (first boot of this workspace).
    #[test]
    fn t7f_predecessor_gen_some_when_old_consumer_exists_none_otherwise() {
        let bus_path = tmp_bus("t7f");
        let bus = BusDb::open(&bus_path).unwrap();
        let workspace_id = "test-workspace-t7f";
        let new_gen = uuid::Uuid::new_v4();
        let new_consumer = consumer_name(new_gen);
        let new_completed = completed_consumer_name(new_gen);

        // First boot: no predecessor.
        let result = reclaim_predecessor_cursors(&bus, workspace_id, &new_consumer, &new_completed);
        assert!(result.is_some(), "reclamation succeeds on first boot");
        assert_eq!(result.unwrap(), None, "no predecessor on first boot → None");

        // Simulate second boot with a predecessor.
        let stable_key = format!("{CORE_STABLE_ID_KEY_PREFIX}{workspace_id}");
        let core_stable_id = bus.get_stable(&stable_key).unwrap().unwrap();
        let owner_key = format!("cli-runner-cursor-owner-{core_stable_id}");

        // Overwrite stable to simulate a predecessor having been set.
        let old_gen = uuid::Uuid::new_v4();
        let old_consumer = consumer_name(old_gen);
        bus.set_stable(&owner_key, &old_consumer).unwrap();
        let new_gen2 = uuid::Uuid::new_v4();
        let new2 = consumer_name(new_gen2);
        let new2_completed = completed_consumer_name(new_gen2);
        let result2 = reclaim_predecessor_cursors(&bus, workspace_id, &new2, &new2_completed);
        assert!(result2.is_some(), "reclamation succeeds with predecessor");
        assert_eq!(
            result2.unwrap(),
            Some(old_gen),
            "predecessor_gen is Some(old_gen) when old consumer exists"
        );

        let _ = std::fs::remove_dir_all(std::path::Path::new(&bus_path).parent().unwrap());
    }

    // ── T7-g: ack-gated cursor advance ───────────────────────────────────────────────────────────────

    /// T7-g: The `task.completed` poller does NOT advance its cursor if `ack_rx.recv()` returns
    /// `Err` (actor died between dequeue and commit, simulated by dropping the command channel
    /// receiver before the ack can be sent).
    #[test]
    fn t7g_task_completed_poller_cursor_not_advanced_if_ack_fails() {
        let bus_path = tmp_bus("t7g");
        let bus = BusDb::open(&bus_path).unwrap();
        let consumer = "cli-runner-completed-test-t7g".to_string();

        // Publish one task.completed event
        let actor_gen = uuid::Uuid::new_v4();
        let payload = serde_json::json!({
            "run_id": "r-t7g", "unit_ix": 0, "attempt": 0,
            "output": "ok", "status": "ok",
            "governed": false,
            "process_gen": actor_gen,
            "launch_seq": 1
        });
        let ev = crate::bus::BusEmit::new(TASK_COMPLETED, CORE_DOMAIN, "test", payload);
        bus.emit(&ev).unwrap();

        // Build the poller DB and set the floor before the event
        let poller_db = BusDb::open(&bus_path).unwrap();

        // Create a command channel where the receiver is dropped immediately, simulating a crash.
        let (tx, rx) = std::sync::mpsc::channel::<Command>();
        drop(rx); // actor is gone — send() will fail immediately

        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_clone = stop.clone();

        // Set cursor to 0 (before the event) and run the poller in a thread.
        poller_db.save_cursor(&consumer, 0).unwrap();

        let consumer_clone = consumer.clone();
        let handle = std::thread::spawn(move || {
            run_task_completed_poller(
                poller_db,
                0,
                consumer_clone,
                tx,
                actor_gen,
                None,
                std::time::Duration::from_millis(50),
                stop_clone,
            )
        });
        // Wait for the inner JoinHandle to spawn the worker thread
        let inner = handle.join().unwrap();

        // Signal stop and wait for the worker to exit
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = inner.join();

        // Verify the cursor was NOT advanced (actor channel was closed — send() fails → return)
        let new_bus = BusDb::open(&bus_path).unwrap();
        assert_eq!(
            new_bus.load_cursor(&consumer).unwrap(),
            Some(0),
            "cursor must stay at 0 when the actor channel is closed"
        );

        let _ = std::fs::remove_dir_all(std::path::Path::new(&bus_path).parent().unwrap());
    }

    // ── T7-h: find_completed with interleaved events ─────────────────────────────────────────────────

    /// T7-h: `BusDb::find_completed` returns the correct completion when events from other
    /// `run_id`s appear before the target in the stream (interleaved).
    #[test]
    fn t7h_find_completed_scans_past_unrelated_run_ids() {
        let bus_path = tmp_bus("t7h");
        let bus = BusDb::open(&bus_path).unwrap();
        let consumer = "cli-runner-completed-t7h".to_string();

        let launch_seq_target: u64 = 7;
        let launch_seq_other: u64 = 3;

        // Publish an UNRELATED completion first (different run_id and launch_seq)
        let unrelated = serde_json::json!({
            "run_id": "other-run", "unit_ix": 0, "attempt": 0,
            "output": "nope", "status": "ok", "governed": false,
            "launch_seq": launch_seq_other,
            "process_gen": uuid::Uuid::new_v4().to_string()
        });
        bus.emit(&crate::bus::BusEmit::new(
            TASK_COMPLETED,
            CORE_DOMAIN,
            "test",
            unrelated,
        ))
        .unwrap();

        // Then publish the TARGET completion
        let target_gen = uuid::Uuid::new_v4();
        let target = serde_json::json!({
            "run_id": "target-run", "unit_ix": 0, "attempt": 0,
            "output": "found-it", "status": "ok", "governed": false,
            "launch_seq": launch_seq_target,
            "process_gen": target_gen.to_string()
        });
        bus.emit(&crate::bus::BusEmit::new(
            TASK_COMPLETED,
            CORE_DOMAIN,
            "test",
            target,
        ))
        .unwrap();

        // Set cursor to 0 so find_completed scans from the start.
        bus.save_cursor(&consumer, 0).unwrap();

        let result = bus
            .find_completed(&consumer, "target-run", launch_seq_target)
            .expect("find_completed must not error");

        assert!(result.is_some(), "should find the target completion");
        let found = result.unwrap();
        let payload_output = found.payload.get("output").and_then(|v| v.as_str());
        assert_eq!(
            payload_output,
            Some("found-it"),
            "must return the target event, not the unrelated one"
        );

        // Searching for the unrelated run also works.
        let result2 = bus
            .find_completed(&consumer, "other-run", launch_seq_other)
            .expect("find_completed for unrelated must not error");
        assert!(
            result2.is_some(),
            "should find the unrelated completion too"
        );

        // A non-existent run returns None.
        let result3 = bus
            .find_completed(&consumer, "ghost-run", 99)
            .expect("find_completed for ghost must not error");
        assert!(result3.is_none(), "non-existent run returns None");

        let _ = std::fs::remove_dir_all(std::path::Path::new(&bus_path).parent().unwrap());
    }

    // ── Test 38: degraded-mode ack-gated cursor advance ──────────────────────────────────────────────

    /// Test 38: When `has_activated_seq=true` and `is_bus_worker_in_flight=false` (degraded mode —
    /// task was activated but the worker is gone), the bus consumer emits a synthetic
    /// `ElicitationFailed` `ApplyStepResult`, gates cursor advance on the ack, and the run state
    /// is driven to terminal by the actor's handler.
    ///
    /// Sub-case (a): actor acks → cursor advanced.
    /// Sub-case (b): actor drops ack sender without sending → cursor NOT advanced.
    #[test]
    fn test_38_degraded_mode_ack_gated_cursor_advance() {
        use crate::acp_runner::ElicitationMaps;
        use std::sync::{Arc, Mutex};

        // Stub runner that must never be called in degraded mode.
        struct NeverRunner;
        impl StepRunner for NeverRunner {
            fn run_unit(&self, _: &StepInput) -> StepOutput {
                panic!("NeverRunner.run_unit called — should not execute in degraded mode");
            }
        }

        // ── sub-case (a): actor acks → cursor must advance ────────────────────────────

        let bus_path_a = tmp_bus("t38a");
        let actor_gen_a = uuid::Uuid::new_v4();
        let c_name_a = consumer_name(actor_gen_a);
        let cc_name_a = completed_consumer_name(actor_gen_a);

        let maps_a = Arc::new(Mutex::new(ElicitationMaps::new()));
        {
            let mut m = maps_a.lock().unwrap();
            let seq = m.begin_launch("run-t38a", false);
            assert_eq!(seq, 1);
            m.try_next_epoch_bus("run-t38a", seq, false);
            m.mark_bus_in_flight("run-t38a", seq);
            m.clear_bus_in_flight("run-t38a", seq);
            assert!(m.has_activated_seq("run-t38a", seq), "should be activated");
            assert!(
                !m.is_bus_worker_in_flight("run-t38a", seq),
                "should NOT be in-flight"
            );
        }

        // Publish a properly-serialized task.dispatched so serde can parse it (GateSpec::Auto
        // serializes as the string "auto", not {"kind":"none"} — hand-crafted JSON would be a
        // poison payload and the cursor would advance for the wrong reason).
        let unit_a =
            crate::domain::WorkUnit::pending("run-t38a:u1", "run-t38a", 1, "degraded-mode test");
        let input_a = StepInput {
            base_commit: None,
            run_id: "run-t38a".into(),
            unit_ix: 0,
            attempt: 0,
            unit: unit_a,
            workflow_id: "wf".into(),
            entity_mode: EntityMode::Shared,
            workdir: None,
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: Some(actor_gen_a),
            launch_seq: 1,
            required_skills: Vec::new(),
        };
        arm_exec_publisher(BusDb::shared(&bus_path_a).expect("arm publisher t38a"));
        assert!(
            try_publish_dispatched(&input_a, None, false),
            "publish t38a"
        );
        disarm_exec_publisher();

        {
            let bus_a = BusDb::open(&bus_path_a).unwrap();
            bus_a.save_cursor(&c_name_a, 0).unwrap();
            let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<Command>();
            let stop_a = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop_a2 = stop_a.clone();

            let ack_thread = std::thread::spawn(move || {
                if let Ok(Command::ApplyStepResult {
                    ack: Some(ack_tx), ..
                }) = cmd_rx.recv_timeout(std::time::Duration::from_secs(5))
                {
                    let _ = ack_tx.send(());
                }
            });

            let maps_clone = maps_a.clone();
            let bus_path_clone = bus_path_a.clone();
            let c_name_clone = c_name_a.clone();
            let cc_name_clone = cc_name_a.clone();
            let runner: Arc<dyn StepRunner> = Arc::new(NeverRunner);
            let handle = std::thread::spawn(move || {
                run_cli_runner(
                    BusDb::open(&bus_path_clone).unwrap(),
                    0,
                    runner,
                    cmd_tx,
                    Some(maps_clone),
                    actor_gen_a,
                    None,
                    c_name_clone,
                    cc_name_clone,
                    std::time::Duration::from_millis(50),
                    stop_a2,
                    None,
                )
            });
            let inner = handle.join().unwrap();
            ack_thread.join().unwrap();
            stop_a.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = inner.join();

            let pos = BusDb::open(&bus_path_a)
                .unwrap()
                .load_cursor(&c_name_a)
                .unwrap();
            assert!(
                pos.unwrap_or(0) > 0,
                "cursor must advance after ack in degraded mode (sub-case a)"
            );
        }
        let _ = std::fs::remove_dir_all(std::path::Path::new(&bus_path_a).parent().unwrap());

        // ── sub-case (b): actor drops ack → cursor must NOT advance ──────────────────

        let bus_path_b = tmp_bus("t38b");
        let actor_gen_b = uuid::Uuid::new_v4();
        let c_name_b = consumer_name(actor_gen_b);
        let cc_name_b = completed_consumer_name(actor_gen_b);

        let maps_b = Arc::new(Mutex::new(ElicitationMaps::new()));
        {
            let mut m = maps_b.lock().unwrap();
            let seq = m.begin_launch("run-t38b", false);
            assert_eq!(seq, 1);
            m.try_next_epoch_bus("run-t38b", seq, false);
            m.mark_bus_in_flight("run-t38b", seq);
            m.clear_bus_in_flight("run-t38b", seq);
            assert!(m.has_activated_seq("run-t38b", seq), "should be activated");
            assert!(
                !m.is_bus_worker_in_flight("run-t38b", seq),
                "should NOT be in-flight"
            );
        }

        // Same publish pattern as sub-case (a): use a real StepInput so GateSpec serializes
        // correctly as "auto", not {"kind":"none"}.
        let unit_b =
            crate::domain::WorkUnit::pending("run-t38b:u1", "run-t38b", 1, "degraded-mode test");
        let input_b = StepInput {
            base_commit: None,
            run_id: "run-t38b".into(),
            unit_ix: 0,
            attempt: 0,
            unit: unit_b,
            workflow_id: "wf".into(),
            entity_mode: EntityMode::Shared,
            workdir: None,
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: Some(actor_gen_b),
            launch_seq: 1,
            required_skills: Vec::new(),
        };
        arm_exec_publisher(BusDb::shared(&bus_path_b).expect("arm publisher t38b"));
        assert!(
            try_publish_dispatched(&input_b, None, false),
            "publish t38b"
        );
        disarm_exec_publisher();

        {
            let bus_b = BusDb::open(&bus_path_b).unwrap();
            bus_b.save_cursor(&c_name_b, 0).unwrap();
            let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<Command>();
            let stop_b = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop_b2 = stop_b.clone();

            // Actor: receive command, DROP ack without sending (simulates actor crash), then stop consumer.
            let stop_b3 = stop_b.clone();
            let ack_drop_thread = std::thread::spawn(move || {
                if let Ok(Command::ApplyStepResult { ack, .. }) =
                    cmd_rx.recv_timeout(std::time::Duration::from_secs(5))
                {
                    drop(ack); // drop without sending → ack_rx.recv() returns Err
                }
                // Signal the consumer to stop so it doesn't loop indefinitely.
                stop_b3.store(true, std::sync::atomic::Ordering::SeqCst);
            });

            let maps_clone = maps_b.clone();
            let bus_path_clone = bus_path_b.clone();
            let c_name_clone = c_name_b.clone();
            let cc_name_clone = cc_name_b.clone();
            let runner: Arc<dyn StepRunner> = Arc::new(NeverRunner);
            let handle = std::thread::spawn(move || {
                run_cli_runner(
                    BusDb::open(&bus_path_clone).unwrap(),
                    0,
                    runner,
                    cmd_tx,
                    Some(maps_clone),
                    actor_gen_b,
                    None,
                    c_name_clone,
                    cc_name_clone,
                    std::time::Duration::from_millis(50),
                    stop_b2,
                    None,
                )
            });
            let inner = handle.join().unwrap();
            ack_drop_thread.join().unwrap();
            let _ = inner.join();

            let pos = BusDb::open(&bus_path_b)
                .unwrap()
                .load_cursor(&c_name_b)
                .unwrap();
            assert_eq!(
                pos.unwrap_or(0),
                0,
                "cursor must NOT advance when actor drops ack (sub-case b)"
            );
        }
        let _ = std::fs::remove_dir_all(std::path::Path::new(&bus_path_b).parent().unwrap());
    }

    /// core#782: a FLOOR FIX armed on a read-only phase hands the operator's note to the fixing
    /// seat (a creator posture on a seat other than the phase's), the phase itself does not run
    /// again (its reviewed output is what the fold reads), the guard re-baselines on the fixed tree
    /// so the fix is not the phase's mutation, and only the floor runs on that tree.
    #[test]
    fn a_floor_fix_hands_the_note_to_a_distinct_seat_and_re_runs_only_the_floor() {
        use crate::workflow::{StepOutput, StepRunner};
        use std::process::Command;
        use std::sync::Mutex;

        struct Fixer {
            calls: Mutex<Vec<crate::domain::WorkUnit>>,
        }
        impl StepRunner for Fixer {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                self.calls.lock().unwrap().push(input.unit.clone());
                if let Some(wd) = &input.workdir {
                    std::fs::write(wd.join("fixed.txt"), "fixed\n").unwrap();
                }
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "made the fix".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }
        fn sh(cwd: &std::path::Path, args: &[&str]) {
            // spawn-audit: test-only — a git fixture building the layout under test.
            let out = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .expect("git runs");
            assert!(out.status.success(), "git {args:?}: {out:?}");
        }
        let base =
            std::env::temp_dir().join(format!("wicked-core-floor-fix-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join(".wicked")).unwrap();
        sh(&repo, &["init", "-q", "."]);
        sh(&repo, &["config", "user.email", "t@example.invalid"]);
        sh(&repo, &["config", "user.name", "t"]);
        sh(&repo, &["config", "commit.gpgsign", "false"]);
        sh(&repo, &["config", "core.autocrlf", "false"]);
        std::fs::write(
            repo.join(crate::repo_checks::CONFIG_PATH),
            serde_json::json!({ "test": ["sh", "-c", "test -f fixed.txt"] }).to_string(),
        )
        .unwrap();
        sh(&repo, &["add", "-A"]);
        sh(&repo, &["commit", "-qm", "base"]);
        let wt = base.join("wt");
        sh(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                wt.to_str().unwrap(),
                "-b",
                "wicked/floor-fix",
            ],
        );

        const REVIEWED: &str = "Reviewed the change; it is correct.\nVERDICT: PASS";
        let red: crate::repo_checks::RepoChecksReport = serde_json::from_value(serde_json::json!({
            "detected": [], "checks": [], "skipped": [], "passed": false, "sandbox_level": "none"
        }))
        .unwrap();
        let mut unit = crate::domain::WorkUnit::pending("r:test", "r", 4, "test the change");
        unit.role = crate::workflow::PhaseRole::Evaluator;
        unit.assigned_cli = Some("claude".into());
        unit.worktree_guarded = true;
        unit.repo_checks_floor = true;
        unit.skill_ref = Some("wicked-garden-qe-tester".into());
        unit.worktree_baseline = Some(crate::worktree_guard::snapshot(&wt, &repo).unwrap());
        unit.repo_checks = Some(crate::repo_checks::RepoChecksReport {
            targeted_test: None,
            requested_rerun: Some(crate::repo_checks::FloorRerun {
                mode: crate::repo_checks::FloorRerunMode::FloorFix,
                waive: Vec::new(),
                output: REVIEWED.into(),
                fix: Some(crate::repo_checks::FloorFix {
                    note: "create fixed.txt".into(),
                    seat: "codex".into(),
                }),
            }),
            ..red
        });
        let input = StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 3,
            attempt: 1,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(wt.clone()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        let fixer = Arc::new(Fixer {
            calls: Mutex::new(Vec::new()),
        });
        let runner: Arc<dyn StepRunner> = fixer.clone();
        let noop: &DeltaSink = &|_| {};
        let (out, verdict, evidence) =
            run_unit_and_judge_with_roster(&runner, &input, None, noop, &[], &[], &[]);

        // The note reached exactly one seat — the fixing one, with a creator's write posture and
        // the note as its task (not the read-only phase's skill) — and the phase did not re-run.
        let calls = fixer.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "only the fix seat ran: {calls:?}");
        let task = &calls[0].description;
        assert_eq!(
            calls[0].assigned_cli.as_deref(),
            Some("codex"),
            "the fix seat, never the phase's own"
        );
        assert_eq!(calls[0].role, crate::workflow::PhaseRole::Creator);
        assert!(
            !calls[0].worktree_guarded,
            "the fixing seat may write the tree"
        );
        assert!(
            task.contains("create fixed.txt"),
            "the note is the task: {task}"
        );
        assert!(!task.contains("qe-tester"), "not the phase's skill: {task}");
        // The fold reads the reviewed output: the phase's verdict stands.
        assert_eq!(out.status, StepStatus::Ok);
        assert_eq!(out.output, REVIEWED);
        assert!(verdict.is_none(), "no judge re-ran");
        // The guard re-baselined on the fixed tree: the fix is not the phase's mutation.
        assert!(
            matches!(
                evidence.worktree_guard,
                Some(crate::worktree_guard::WorktreeGuardOutcome::Clean { .. })
            ),
            "{:?}",
            evidence.worktree_guard
        );
        let report = evidence.repo_checks.expect("the floor ran");
        assert_eq!(
            report.rerun,
            Some(crate::repo_checks::FloorRerunMode::FloorFix)
        );
        if report.sandbox_error.is_some() {
            eprintln!("cli_runner: no sandbox tool here — the floor fix's floor cannot run");
            assert!(
                report.key.is_none(),
                "a floor that did not run is never keyed"
            );
        } else {
            assert!(report.passed, "the floor judged the FIXED tree: {report:?}");
            // (deliver honors an override) An operator's floor re-run (here a floor fix) is never
            // keyed: nothing stands on it in place of the ordinary floor at deliver.
            assert!(report.key.is_none(), "a re-run is never keyed");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// core#1962: a plain approve at a floor the disk stopped arms a `retry`: no seat runs (a
    /// creator with nothing left to change failed the substance floor when its seat ran again),
    /// the reviewed output is the attempt's output, and only the floor runs, on the tree as it is.
    #[test]
    fn a_disk_retry_runs_no_seat_and_only_the_floor_1962() {
        use crate::workflow::{StepOutput, StepRunner};
        use std::process::Command;
        use std::sync::Mutex;

        struct Seat {
            calls: Mutex<u32>,
        }
        impl StepRunner for Seat {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                *self.calls.lock().unwrap() += 1;
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "ran again".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: true,
                }
            }
        }
        fn sh(cwd: &std::path::Path, args: &[&str]) {
            // spawn-audit: test-only — a git fixture building the layout under test.
            let out = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .expect("git runs");
            assert!(out.status.success(), "git {args:?}: {out:?}");
        }
        let base =
            std::env::temp_dir().join(format!("wicked-core-disk-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join(".wicked")).unwrap();
        sh(&repo, &["init", "-q", "."]);
        sh(&repo, &["config", "user.email", "t@example.invalid"]);
        sh(&repo, &["config", "user.name", "t"]);
        sh(&repo, &["config", "commit.gpgsign", "false"]);
        sh(&repo, &["config", "core.autocrlf", "false"]);
        std::fs::write(
            repo.join(crate::repo_checks::CONFIG_PATH),
            serde_json::json!({ "test": ["sh", "-c", "test -f built.txt"] }).to_string(),
        )
        .unwrap();
        sh(&repo, &["add", "-A"]);
        sh(&repo, &["commit", "-qm", "base"]);
        let wt = base.join("wt");
        sh(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                wt.to_str().unwrap(),
                "-b",
                "wicked/disk-retry",
            ],
        );
        // The build's work, already in the tree from the attempt the disk stopped.
        std::fs::write(wt.join("built.txt"), "built\n").unwrap();

        const BUILT: &str = "Built the change and committed it.";
        let refused: crate::repo_checks::RepoChecksReport =
            serde_json::from_value(serde_json::json!({
                "detected": [], "checks": [], "skipped": [], "passed": false,
                "sandbox_level": "none"
            }))
            .unwrap();
        let mut unit = crate::domain::WorkUnit::pending("r:build", "r", 2, "build the change");
        unit.role = crate::workflow::PhaseRole::Creator;
        unit.assigned_cli = Some("claude".into());
        unit.repo_checks_floor = true;
        unit.repo_checks = Some(crate::repo_checks::RepoChecksReport {
            targeted_test: None,
            requested_rerun: Some(crate::repo_checks::FloorRerun {
                mode: crate::repo_checks::FloorRerunMode::Retry,
                waive: Vec::new(),
                output: BUILT.into(),
                fix: None,
            }),
            ..refused
        });
        let input = StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 1,
            attempt: 3,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(wt.clone()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        let seat = Arc::new(Seat {
            calls: Mutex::new(0),
        });
        let runner: Arc<dyn StepRunner> = seat.clone();
        let noop: &DeltaSink = &|_| {};
        let (out, _verdict, evidence) =
            run_unit_and_judge_with_roster(&runner, &input, None, noop, &[], &[], &[]);

        assert_eq!(*seat.calls.lock().unwrap(), 0, "no seat ran");
        assert_eq!(out.status, StepStatus::Ok);
        assert_eq!(out.output, BUILT, "the reviewed output is the attempt's");
        assert!(!out.governed, "no seat turn to hold to the substance floor");
        let report = evidence.repo_checks.expect("the floor ran");
        assert_eq!(
            report.rerun,
            Some(crate::repo_checks::FloorRerunMode::Retry)
        );
        if report.sandbox_error.is_some() {
            eprintln!("cli_runner: no sandbox tool here — the retry's floor cannot run");
        } else {
            assert!(
                report.passed,
                "the floor judged the tree as it is: {report:?}"
            );
            assert!(report.key.is_none(), "a re-run is never keyed");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// core#782 (review): a floor fix whose guard baseline cannot be re-taken leaves NO baseline,
    /// so the guard reads the tree as unverifiable and denies — fail closed, never a pass.
    #[test]
    fn a_floor_fix_that_cannot_re_baseline_leaves_the_guard_unverifiable() {
        use crate::workflow::{StepOutput, StepRunner};
        struct Ok1;
        impl StepRunner for Ok1 {
            fn run_unit(&self, i: &StepInput) -> StepOutput {
                StepOutput {
                    run_id: i.run_id.clone(),
                    unit_ix: i.unit_ix,
                    attempt: i.attempt,
                    output: "fixed".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }
        let dir =
            std::env::temp_dir().join(format!("wicked-core-ff-nobase-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut unit = crate::domain::WorkUnit::pending("r:test", "r", 4, "test it");
        unit.worktree_guarded = true;
        unit.worktree_baseline = Some(crate::worktree_guard::WorktreeSnapshot {
            head: "h".into(),
            head_ref: None,
            tree: "t".into(),
            taken_at_ms: 1,
            git_dir: None,
        });
        let input = StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 3,
            attempt: 1,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(dir.clone()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        let runner: Arc<dyn StepRunner> = Arc::new(Ok1);
        let fix = crate::repo_checks::FloorFix {
            note: "n".into(),
            seat: "codex".into(),
        };
        let (next, _) = run_floor_fix(&runner, &input, &fix, &|_| {});
        assert!(next.unit.worktree_baseline.is_none());
        assert!(matches!(
            crate::worktree_guard::outcome_for_unit(&next.unit, Some(&dir)),
            Some(crate::worktree_guard::WorktreeGuardOutcome::Unverifiable(_))
        ));
        assert!(next.unit.exclude_seats.iter().any(|s| s == "codex"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Review of #449, RT-1: the DEFAULT judge is drawn from the registry seats the RUN
    /// configured (never a registry seat the launcher never seated), skips the bench, and a judge
    /// seat that refuses with an authentication failure is reported for the bench — so the next
    /// unit never re-tries it.
    /// (PRODUCT-WORKS J4) The rig's copilot was benched for quota (429) and never re-checked, so
    /// every later review had no distinct judge and the operator judged instead. A due quota bench
    /// is re-probed right before the judge reads the bench: a seat that answers judges this very
    /// gate; one that refuses again is re-benched with the next backoff and the gate still has no
    /// judge; one that says anything but READY did not come back.
    #[test]
    fn a_due_quota_bench_is_reprobed_and_the_gate_that_had_no_judge_picks_the_returned_seat() {
        use std::process::Command;
        use std::sync::Mutex;
        const MIN: i64 = 60 * 1000;
        struct Seats {
            /// What a seat says to its re-probe.
            answer: Mutex<String>,
            /// How long the unit's own work takes (a bench can fall due meanwhile).
            work_ms: Mutex<u64>,
            calls: Mutex<Vec<String>>,
        }
        impl StepRunner for Seats {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                let mut out = StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "did".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                };
                let seat = input.unit.assigned_cli.clone().unwrap_or_default();
                let call = if input.unit.id == crate::validator::REPROBE_UNIT {
                    "reprobe"
                } else {
                    input.unit.session_id.as_str()
                };
                match call {
                    "reprobe" => {
                        assert!(
                            input.workdir.is_none()
                                && input.governance.is_none()
                                && crate::execute_wrapped::is_engine_internal(&input.unit),
                            "the re-probe is the judge's ungoverned one-shot: no workdir, and one \
                             of the engine's own sessions (it follows the seat floor)"
                        );
                        self.calls.lock().unwrap().push(format!("probe:{seat}"));
                        out.output = self.answer.lock().unwrap().clone();
                    }
                    "validator" => {
                        self.calls.lock().unwrap().push(format!("judge:{seat}"));
                        out.output = "PASS\nfine\nPASS".into();
                    }
                    _ => {
                        std::thread::sleep(std::time::Duration::from_millis(
                            *self.work_ms.lock().unwrap(),
                        ));
                        if let Some(wd) = &input.workdir {
                            std::fs::write(wd.join("note.txt"), "changed\n").unwrap();
                        }
                    }
                }
                out
            }
        }
        fn sh(cwd: &std::path::Path, args: &[&str]) {
            // spawn-audit: test-only — a git fixture building the layout under test.
            let out = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .expect("git runs");
            assert!(out.status.success(), "git {args:?}: {out:?}");
        }
        let base = std::env::temp_dir().join(format!("wicked-core-reprobe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        sh(&repo, &["init", "-q", "."]);
        sh(&repo, &["config", "user.email", "t@example.invalid"]);
        sh(&repo, &["config", "user.name", "t"]);
        sh(&repo, &["config", "commit.gpgsign", "false"]);
        sh(&repo, &["config", "core.autocrlf", "false"]);
        std::fs::write(repo.join("README.md"), "base\n").unwrap();
        sh(&repo, &["add", "-A"]);
        sh(&repo, &["commit", "-qm", "base"]);
        let wt = base.join("wt");
        sh(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                wt.to_str().unwrap(),
                "-b",
                "wicked/reprobe",
            ],
        );
        let input_for = |wt: &std::path::Path| {
            let _ = std::fs::remove_file(wt.join("note.txt"));
            let mut unit = crate::domain::WorkUnit::pending("r:u1", "r", 1, "Add a note");
            unit.assigned_cli = Some("claude".into());
            unit.default_floor = true;
            unit.worktree_baseline = Some(crate::worktree_guard::snapshot(wt, &repo).unwrap());
            StepInput {
                base_commit: None,
                run_id: "r".into(),
                unit_ix: 0,
                attempt: 0,
                unit,
                workflow_id: "wf-r".into(),
                entity_mode: EntityMode::Isolated,
                workdir: Some(wt.to_path_buf()),
                governance: None,
                prior_outputs: vec![],
                elicitation_epoch: 0,
                process_gen: None,
                launch_seq: 0,
                required_skills: Vec::new(),
            }
        };
        // claude built the work; copilot is the run's only other seat, benched for quota.
        let registry = [
            seat("claude", "claude -p {PROMPT}"),
            seat("copilot", "copilot -p {PROMPT}"),
        ];
        let run_roster: Vec<String> = vec!["claude".into(), "copilot".into()];
        let quota = |cli: &str, until: i64| crate::domain::BenchedSeat {
            cli: cli.into(),
            reason: "quota_exhausted (no success in the run)".into(),
            source: "worker".into(),
            governed_only: false,
            benched_until: Some(until),
            strikes: 1,
            replaced: None,
        };
        let seats = Arc::new(Seats {
            answer: Mutex::new(
                "Error: You have exceeded your monthly quota (Request ID: D7DE:0)".into(),
            ),
            work_ms: Mutex::new(0),
            calls: Mutex::new(Vec::new()),
        });
        let runner: Arc<dyn StepRunner> = seats.clone();
        let judge = |bench: &[crate::domain::BenchedSeat], roster: &[String]| {
            seats.calls.lock().unwrap().clear();
            let input = input_for(&wt);
            let (out, verdict, evidence) =
                run_unit_and_judge_reprobing(&runner, &input, &registry, roster, bench);
            let mut after = bench.to_vec();
            crate::seat_bench::apply_reprobes(&mut after, &evidence.bench_reprobes);
            (out, verdict, evidence, after)
        };

        // 1. Not due yet: no probe runs, and the gate has no judge (the seat failure the operator
        //    used to answer by judging the work himself).
        let not_due = quota("copilot", crate::seat_bench::now_ms() + 30 * MIN);
        let (_, v, ev, after) = judge(std::slice::from_ref(&not_due), &run_roster);
        assert!(ev.bench_reprobes.is_empty() && after == vec![not_due.clone()]);
        let v = v.expect("a seat-failure verdict");
        assert!(
            !v.pass && v.judge_cli.is_none() && v.seat_failure.is_some(),
            "{v:?}"
        );
        assert!(
            !seats
                .calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c.contains("copilot")),
            "a bench that is not due is never probed or drawn"
        );

        // 2. Due, and the re-probe is refused again: re-benched with the next backoff (30 min),
        //    still no judge.
        let due = quota("copilot", crate::seat_bench::now_ms() - 1);
        let t0 = crate::seat_bench::now_ms();
        let (_, v, ev, after) = judge(std::slice::from_ref(&due), &run_roster);
        assert_eq!(
            *seats.calls.lock().unwrap(),
            vec!["probe:copilot".to_string()]
        );
        let r = &ev.bench_reprobes[0];
        assert!(
            !r.returned && r.prior_strikes == 1 && r.strikes == 2,
            "{r:?}"
        );
        let until = r.benched_until.expect("re-benched");
        assert!(until >= t0 + 30 * MIN && until <= crate::seat_bench::now_ms() + 30 * MIN);
        assert_eq!((after[0].strikes, after[0].benched_until), (2, Some(until)));
        assert!(v.expect("seat failure").judge_cli.is_none());

        // 3. Anything but the word is not an answer: "not ready" (exit 0) stays benched.
        *seats.answer.lock().unwrap() = "not ready".into();
        let (_, _, ev, _) = judge(std::slice::from_ref(&due), &run_roster);
        assert!(!ev.bench_reprobes[0].returned, "{:?}", ev.bench_reprobes);

        // 4. Due, and the seat answers: back on the roster, and THIS gate's judge is copilot.
        *seats.answer.lock().unwrap() = "**READY.**".into();
        let (out, v, ev, after) = judge(std::slice::from_ref(&due), &run_roster);
        assert_eq!(out.status, StepStatus::Ok);
        assert!(
            after.is_empty(),
            "the returned seat is no longer benched: {after:?}"
        );
        assert!(ev.bench_reprobes[0].returned);
        let v = v.expect("a judge ran");
        assert!(v.pass, "{v:?}");
        assert_eq!(
            v.judge_cli.as_deref(),
            Some("copilot"),
            "the returned seat judges"
        );
        assert_eq!(
            *seats.calls.lock().unwrap(),
            vec!["probe:copilot".to_string(), "judge:copilot".to_string()],
            "probed once, then seated as the judge"
        );

        // 5. A bench that falls due WHILE the unit's own work runs is probed before the judge
        //    reads the bench, not left out until the next unit.
        *seats.work_ms.lock().unwrap() = 1_500;
        let soon = quota("copilot", crate::seat_bench::now_ms() + 700);
        let (_, v, ev, _) = judge(std::slice::from_ref(&soon), &run_roster);
        assert!(
            ev.bench_reprobes.first().is_some_and(|r| r.returned),
            "{ev:?}"
        );
        assert_eq!(
            v.expect("a judge ran").judge_cli.as_deref(),
            Some("copilot")
        );
        *seats.work_ms.lock().unwrap() = 0;

        // 6b. (core#1479, codex r2 on #1510) A sign-in bench over a host-floor bench: the probe
        //     answers, the seat is back under its governed-only bench only, and THIS gate's judge
        //     is that seat (a governed-only bench lets it judge).
        let mut over_host = Vec::new();
        crate::domain::bench_seat(
            &mut over_host,
            crate::domain::BenchedSeat {
                cli: "copilot".into(),
                reason: "host floor".into(),
                source: "launcher".into(),
                governed_only: true,
                benched_until: None,
                strikes: 0,
                replaced: None,
            },
        );
        crate::domain::bench_seat(
            &mut over_host,
            crate::domain::BenchedSeat {
                cli: "copilot".into(),
                reason: "not_logged_in".into(),
                source: "judge".into(),
                governed_only: false,
                benched_until: Some(crate::seat_bench::now_ms() - 1),
                strikes: 1,
                replaced: None,
            },
        );
        let (_, v, ev, after) = judge(&over_host, &run_roster);
        assert!(ev.bench_reprobes[0].returned, "{:?}", ev.bench_reprobes);
        assert!(
            after.len() == 1 && after[0].governed_only,
            "still kept off governed work: {after:?}"
        );
        assert_eq!(
            v.expect("a judge ran").judge_cli.as_deref(),
            Some("copilot"),
            "the returned seat judges this gate"
        );

        // 6. An instance bench probes THAT instance (its own configuration home), not the
        //    registry record's primary key.
        let roster2: Vec<String> = vec!["claude".into(), "copilot#2".into()];
        let instance = quota("copilot#2", crate::seat_bench::now_ms() - 1);
        let (_, _, ev, _) = judge(std::slice::from_ref(&instance), &roster2);
        assert_eq!(ev.bench_reprobes[0].seat, "copilot#2");
        assert!(
            seats.calls.lock().unwrap().first().map(String::as_str) == Some("probe:copilot#2"),
            "{:?}",
            seats.calls.lock().unwrap()
        );

        // 7. The re-judge readiness counts a due seat as a candidate (its attempt re-probes it),
        //    and not one that is still out.
        let mut cursor = crate::domain::WorkUnit::pending("r:u1", "r", 1, "Add a note");
        cursor.assigned_cli = Some("claude".into());
        let (eligible, _) = rejudge_seats(
            &cursor,
            &registry,
            &run_roster,
            std::slice::from_ref(&due),
            &[],
            Some(&[]),
            &[],
            &registry,
        );
        assert_eq!(eligible, vec!["copilot".to_string()]);
        let (eligible, _) = rejudge_seats(
            &cursor,
            &registry,
            &run_roster,
            std::slice::from_ref(&not_due),
            &[],
            Some(&[]),
            &[],
            &registry,
        );
        assert!(
            eligible.is_empty(),
            "a bench that is not due keeps the seat out"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_default_judge_uses_the_run_roster_minus_the_bench_and_reports_auth_refusals() {
        use crate::workflow::{StepOutput, StepRunner};
        use std::process::Command;
        use std::sync::Mutex;

        /// The unit writes a file (the tree changes); judge sessions record the seat they were
        /// dispatched under — `dead` refuses as signed out, every other seat answers PASS.
        struct Seats {
            judged_on: Mutex<Vec<String>>,
        }
        impl StepRunner for Seats {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                let mut out = StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "did".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                };
                if input.unit.session_id == "validator" {
                    let seat = input.unit.assigned_cli.clone().unwrap_or_default();
                    self.judged_on.lock().unwrap().push(seat.clone());
                    if seat == "dead" {
                        out.status = StepStatus::Failed;
                        out.output =
                            "(cli `dead` exited 1) Not logged in · Please run /login".into();
                    } else if seat == "empty" {
                        // (core#772) Exit 0, nothing printed.
                        out.output = String::new();
                    } else if seat == "quota" {
                        // (core#772) Exit 0 + the provider's refusal: the captured copilot shape.
                        out.output =
                            "Error: You have exceeded your monthly quota (Request ID: D7DE:0)"
                                .into();
                    } else {
                        out.output = "PASS\nfine\nPASS".into();
                    }
                } else if let Some(wd) = &input.workdir {
                    std::fs::write(wd.join("note.txt"), "changed\n").unwrap();
                }
                out
            }
        }
        fn sh(cwd: &std::path::Path, args: &[&str]) {
            // spawn-audit: test-only — a git fixture building the layout under test.
            let out = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .expect("git runs");
            assert!(out.status.success(), "git {args:?}: {out:?}");
        }
        let base =
            std::env::temp_dir().join(format!("wicked-core-judge-roster-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        sh(&repo, &["init", "-q", "."]);
        sh(&repo, &["config", "user.email", "t@example.invalid"]);
        sh(&repo, &["config", "user.name", "t"]);
        sh(&repo, &["config", "commit.gpgsign", "false"]);
        sh(&repo, &["config", "core.autocrlf", "false"]);
        std::fs::write(repo.join("README.md"), "base\n").unwrap();
        sh(&repo, &["add", "-A"]);
        sh(&repo, &["commit", "-qm", "base"]);
        let wt = base.join("wt");
        sh(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                wt.to_str().unwrap(),
                "-b",
                "wicked/judge-roster",
            ],
        );

        let mut unit = crate::domain::WorkUnit::pending("r:u1", "r", 1, "Add a note");
        unit.assigned_cli = Some("creator".into());
        unit.default_floor = true;
        unit.worktree_baseline = Some(crate::worktree_guard::snapshot(&wt, &repo).unwrap());
        let input = StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 0,
            attempt: 0,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(wt.clone()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        let registry = [
            seat("creator", "creator -p {PROMPT}"),
            seat("dead", "dead -p {PROMPT}"),
            seat("quota", "quota -p {PROMPT}"), // (core#772) runs, exits 0, prints a quota refusal
            seat("empty", "empty -p {PROMPT}"), // (core#772) runs, exits 0, prints nothing
            seat("alive", "alive -p {PROMPT}"),
            seat("stranger", "stranger -p {PROMPT}"), // in the registry, NOT on this run's roster
        ];
        let seats = Arc::new(Seats {
            judged_on: Mutex::new(Vec::new()),
        });
        let runner: Arc<dyn StepRunner> = seats.clone();
        let noop: &DeltaSink = &|_| {};
        let run_roster: Vec<String> = ["creator", "dead", "quota", "alive"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let (out, verdict, evidence) = run_unit_and_judge_with_roster(
            &runner,
            &input,
            None,
            noop,
            &registry,
            &run_roster,
            &[],
        );
        assert_eq!(out.status, StepStatus::Ok);
        assert_eq!(
            evidence.tree_changed,
            Some(true),
            "the unit changed its tree"
        );
        let verdict =
            verdict.expect("a default judge ran: the tree changed and a distinct seat exists");
        assert!(verdict.pass);
        assert_eq!(
            verdict.judge_cli.as_deref(),
            Some("alive"),
            "the judge rotated past the dead seat AND the quota-refusing seat onto the run's other seat"
        );
        assert!(
            verdict.seat_failure.is_none(),
            "a seat judged, so no seat-failure marker"
        );
        let judged_on = seats.judged_on.lock().unwrap().clone();
        assert!(
            !judged_on.iter().any(|s| s == "stranger"),
            "a registry seat the run never configured is not a judge: {judged_on:?}"
        );
        assert!(
            !judged_on.iter().any(|s| s == "creator"),
            "evaluator ≠ creator: {judged_on:?}"
        );
        assert_eq!(
            evidence.judge_auth_refusals,
            vec!["dead".to_string()],
            "the signed-out judge seat is reported for the bench"
        );
        // (F-7R3-001) …and, with its cause, on the carrier the fold benches from — (core#772) the
        // seat that answered with a quota refusal beside it, classified from the same text the
        // worker path benches on, so the fold benches both and the next unit draws neither.
        assert_eq!(
            evidence.judge_refusals,
            vec![
                crate::workflow::JudgeRefusal {
                    seat: "dead".to_string(),
                    reason: "not_logged_in".to_string(),
                    reset_at: None,
                },
                crate::workflow::JudgeRefusal {
                    seat: "quota".to_string(),
                    reason: "quota_exhausted".to_string(),
                    reset_at: None,
                },
            ]
        );

        // With `dead` benched, the next unit never dispatches to it.
        seats.judged_on.lock().unwrap().clear();
        let mut unit2 = input.unit.clone();
        std::fs::remove_file(wt.join("note.txt")).unwrap();
        unit2.worktree_baseline = Some(crate::worktree_guard::snapshot(&wt, &repo).unwrap());
        let input2 = StepInput {
            unit: unit2,
            ..input.clone()
        };
        let (_, verdict2, evidence2) = run_unit_and_judge_with_roster(
            &runner,
            &input2,
            None,
            noop,
            &registry,
            &run_roster,
            &["dead".to_string(), "quota".to_string()],
        );
        assert_eq!(verdict2.unwrap().judge_cli.as_deref(), Some("alive"));
        assert!(
            evidence2.judge_refusals.is_empty()
                && !seats
                    .judged_on
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|s| s == "dead" || s == "quota"),
            "a benched judge seat is never tried again"
        );

        // (core#772) EVERY eligible judge seat failing as a seat: the gate still denies
        // (fail-closed) but as a SEAT FAILURE — no judge named, `seat_failure` set, the reasoning
        // names the seats and never a verdict word — and every seat is reported for the bench.
        seats.judged_on.lock().unwrap().clear();
        let mut unit3 = input.unit.clone();
        std::fs::remove_file(wt.join("note.txt")).unwrap();
        unit3.worktree_baseline = Some(crate::worktree_guard::snapshot(&wt, &repo).unwrap());
        let input3 = StepInput {
            unit: unit3,
            ..input.clone()
        };
        let only_failing: Vec<String> = ["creator", "dead", "quota", "empty"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let (_, verdict3, evidence3) = run_unit_and_judge_with_roster(
            &runner,
            &input3,
            None,
            noop,
            &registry,
            &only_failing,
            &[],
        );
        let v3 = verdict3.expect("the default judge was convened (distinct seats existed)");
        assert!(
            !v3.pass && v3.judge_cli.is_none(),
            "fail-closed, nobody judged: {v3:?}"
        );
        let failures = v3
            .seat_failure
            .as_deref()
            .expect("a seat failure, not a verdict");
        assert!(
            failures.contains("quota (exhausted its quota") && failures.contains("dead ("),
            "{failures}"
        );
        assert!(!v3.reasoning.contains("REJECT"), "{}", v3.reasoning);
        let benched3: Vec<&str> = evidence3
            .judge_refusals
            .iter()
            .map(|r| r.seat.as_str())
            .collect();
        assert_eq!(
            benched3,
            vec!["dead", "quota", "empty"],
            "every failed seat reported for the bench"
        );
        assert_eq!(
            evidence3.judge_refusals[2].reason,
            crate::validator::JUDGE_EMPTY_ANSWER_REASON,
            "an empty answer is benched under its own token"
        );

        // (core#772, codex r1) The RETRY with those seats benched: no distinct judge remains on
        // the unbenched roster, but one existed before the bench. That is still a SEAT FAILURE
        // (the human gate opens) — never a skipped judge, which would pass the retry on the
        // deterministic floor alone.
        // The registry here holds only the run's own seats: no outside seat can judge either.
        seats.judged_on.lock().unwrap().clear();
        let benched_all = ["dead".to_string(), "quota".to_string(), "empty".to_string()];
        let run_only: Vec<crate::AgenticCli> = registry
            .iter()
            .filter(|c| only_failing.contains(&c.key))
            .cloned()
            .collect();
        let (_, verdict4, evidence4) = run_unit_and_judge_with_roster(
            &runner,
            &input3,
            None,
            noop,
            &run_only,
            &only_failing,
            &benched_all,
        );
        let v4 = verdict4.expect("a benched-out judge is a seat-failure verdict, not a skip");
        assert!(!v4.pass && v4.judge_cli.is_none(), "{v4:?}");
        let f4 = v4.seat_failure.as_deref().expect("seat failure");
        assert!(
            f4.contains("dead (benched") && f4.contains("quota (benched"),
            "{f4}"
        );
        assert!(
            seats.judged_on.lock().unwrap().is_empty() && evidence4.judge_refusals.is_empty(),
            "no benched seat is re-drawn"
        );

        // (crew main red 2026-10-11, crew run 38124235121) The DEFAULT judge (no pinned validator)
        // never walks seats the run did not configure: with the FULL registry and every
        // configured distinct seat benched, the retry is still the seat failure above — an
        // outside seat (on CI, an unauthenticated codex) must not turn the floor's answer into a
        // human pause. Only a PINNED validator's required judge reaches outside seats (bad4d9df).
        seats.judged_on.lock().unwrap().clear();
        let (_, verdict5, _) = run_unit_and_judge_with_roster(
            &runner,
            &input3,
            None,
            noop,
            &registry,
            &only_failing,
            &benched_all,
        );
        let v5 = verdict5.expect("the same seat-failure verdict as with the run-only registry");
        assert!(!v5.pass && v5.judge_cli.is_none(), "{v5:?}");
        let judged5 = seats.judged_on.lock().unwrap().clone();
        assert!(
            !judged5.iter().any(|s| s == "alive" || s == "stranger"),
            "the default judge never reaches a seat the run did not configure: {judged5:?}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// (crew main red 2026-10-11, crew run 38124235121) When does an all-refused OUTSIDE judge fall
    /// back to the pre-#893 skip? Only when the run's own unbenched seats never had a distinct
    /// judge: the crew smoke's one-seat run (creator `copilot`, validator author `claude`) does;
    /// the core#772 retry (distinct run seats that were BENCHED) does not — that stays a seat
    /// failure, never a skip.
    #[test]
    fn an_all_refused_outside_judge_is_a_skip_only_when_the_run_never_had_a_distinct_judge() {
        let copilot = seat("copilot", "node floor-seat-cli.cjs {PROMPT}");
        let parties = [crate::validator::DETERMINISTIC_VALIDATOR_SEAT, "copilot"];
        assert!(outside_seats_only(&parties, std::slice::from_ref(&copilot)));
        // The run's own pre-bench pool held distinct seats (`dead`, `quota`): not outside-only.
        let run_unbenched = [
            seat("creator", "creator -p {PROMPT}"),
            seat("dead", "dead -p {PROMPT}"),
            seat("quota", "quota -p {PROMPT}"),
        ];
        assert!(!outside_seats_only(&["creator"], &run_unbenched));
    }

    /// (operator ruling 2026-10-11) opencode is OPT-IN: never drawn from outside the run's roster as a
    /// judge; a run that picked it still judges on it.
    #[test]
    fn an_opt_in_seat_judges_only_when_the_run_picked_it() {
        let registry = [
            seat("claude", "claude -p {PROMPT}"),
            seat("pi", "pi -p {PROMPT}"),
            seat("opencode", "opencode run {PROMPT}"),
            seat("codex", "codex exec {PROMPT}"),
        ];
        let run: Vec<String> = vec!["claude".into(), "pi".into()];
        let pool: Vec<&str> = judge_pool(&registry, &run)
            .iter()
            .map(|c| c.key.as_str())
            .collect();
        assert_eq!(
            pool,
            vec!["claude", "pi"],
            "opencode is not a default judge, and (core#937) no seat outside the run judges it"
        );
        let picked: Vec<String> = vec!["claude".into(), "opencode".into()];
        let pool2: Vec<&str> = judge_pool(&registry, &picked)
            .iter()
            .map(|c| c.key.as_str())
            .collect();
        assert!(pool2.contains(&"opencode"), "{pool2:?}");
    }

    /// Editor E2E run bad4d9df (coordinator, 2026-10-11): the run seated claude, pi and opencode;
    /// pi created the work, claude authored the validator, opencode monitored — every seated
    /// identity is a party. (core#937) The judge pool is the RUN's seats only: with every one of
    /// them a party it comes back EMPTY — the gate's explicit `judge_unavailable` / judge-skipped
    /// path, where the operator decides — never a party, and never codex or copilot, which the
    /// launch did not seat (run 0d2b9fa4: copilot was deselected in the wizard, judged anyway,
    /// and its CLI rejected the flags it was invoked with).
    #[test]
    fn core_937_a_run_whose_seats_are_all_parties_gets_no_judge_from_outside_its_pool() {
        let registry = [
            seat("claude", "claude -p {PROMPT}"),
            seat("copilot", "copilot -p {PROMPT}"),
            seat("codex", "codex exec {PROMPT}"),
            seat("pi", "pi -p {PROMPT}"),
            seat("opencode", "opencode run {PROMPT}"),
        ];
        let run_roster: Vec<String> = ["claude", "pi", "opencode"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let benched = ["copilot".to_string()];
        let parties = [
            crate::validator::DETERMINISTIC_VALIDATOR_SEAT, // claude, the validator's author
            "pi",                                           // the creator
            "opencode",                                     // the monitor
        ];
        let pool_for = |registry: &[crate::AgenticCli]| -> Vec<String> {
            let eligible: Vec<crate::AgenticCli> = judge_pool(registry, &run_roster)
                .into_iter()
                .filter(|c| !benched.contains(&c.key))
                .cloned()
                .collect();
            let configured: Vec<crate::AgenticCli> = eligible
                .iter()
                .filter(|c| run_roster.contains(&c.key))
                .cloned()
                .collect();
            let roster = judge_roster(&parties, &configured, &eligible);
            crate::validator::distinct_judge_keys(&parties, roster)
        };
        assert!(
            pool_for(&registry).is_empty(),
            "no outside seat judges a configured run: {:?}",
            pool_for(&registry)
        );
        // 0d2b9fa4's pool: [codex (benched for the worktree), claude (creator + validator
        // author), pi (the unit's own seat)]; copilot is in the registry, not the run.
        let run_0d2b: Vec<String> = ["codex", "claude", "pi"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let pool_0d2b: Vec<&str> = judge_pool(&registry, &run_0d2b)
            .iter()
            .map(|c| c.key.as_str())
            .collect();
        assert_eq!(pool_0d2b, vec!["claude", "codex", "pi"], "registry order");
        assert!(!pool_0d2b.contains(&"copilot"));
        // (codex r1) An instance-only roster configures its CLIs' seats, never the registry.
        let instances: Vec<String> = vec!["claude#2".into(), "pi#2".into()];
        let pool_inst: Vec<&str> = judge_pool(&registry, &instances)
            .iter()
            .map(|c| c.key.as_str())
            .collect();
        assert_eq!(pool_inst, vec!["claude", "pi"], "{pool_inst:?}");
        // (codex r2) …and an instance author excludes its CLI's seat from judging its work.
        let inst_pool: Vec<crate::AgenticCli> = judge_pool(&registry, &instances)
            .into_iter()
            .cloned()
            .collect();
        let judges = crate::validator::distinct_judge_keys(
            &[crate::validator::DETERMINISTIC_VALIDATOR_SEAT, "pi#2"],
            &inst_pool,
        );
        assert!(judges.is_empty(), "pi never judges pi#2's work: {judges:?}");
        // A configured distinct seat always wins over an outside one (review RT-1).
        let configured_ok: Vec<String> = ["claude", "pi", "opencode"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let eligible: Vec<crate::AgenticCli> = judge_pool(&registry, &configured_ok)
            .into_iter()
            .cloned()
            .collect();
        let configured: Vec<crate::AgenticCli> = eligible
            .iter()
            .filter(|c| configured_ok.contains(&c.key))
            .cloned()
            .collect();
        let picked = crate::validator::distinct_judge_keys(
            &["pi"],
            judge_roster(&["pi"], &configured, &eligible),
        );
        assert!(
            !picked.is_empty() && picked.iter().all(|k| k != "codex"),
            "{picked:?}"
        );
        // (codex r1) A BENCHED creator alias `writer` that invokes codex: its record leaves the
        // pool, but its identity must still exclude the outside `codex` seat.
        let reg = [
            seat("writer", "codex exec {PROMPT}"),
            seat("codex", "codex exec {PROMPT}"),
            seat("pi", "pi -p {PROMPT}"),
        ];
        let run: Vec<String> = vec!["writer".into(), "pi".into()];
        let bench = ["writer".to_string()];
        let eligible: Vec<crate::AgenticCli> = judge_pool(&reg, &run)
            .into_iter()
            .filter(|c| !bench.contains(&c.key))
            .cloned()
            .collect();
        let configured: Vec<crate::AgenticCli> = eligible
            .iter()
            .filter(|c| run.contains(&c.key))
            .cloned()
            .collect();
        let excluded: Vec<&str> = vec!["writer", "pi"];
        let ids = author_identities(&excluded, &reg);
        let keys = crate::validator::distinct_judge_keys(
            &excluded,
            judge_roster(
                &excluded,
                &without_author_binaries(&configured, &excluded, &ids),
                &without_author_binaries(&eligible, &excluded, &ids),
            ),
        );
        assert!(
            keys.is_empty(),
            "the creator's binary never judges: {keys:?}"
        );

        // (codex r2) A registry KEY that collides with an author's identity (`codex` invokes pi)
        // must not redirect the exclusion: `codex-secondary` invokes the benched creator's binary.
        let reg2 = [
            seat("writer", "codex exec {PROMPT}"),
            seat("codex", "pi -p {PROMPT}"),
            seat("codex-secondary", "codex exec {PROMPT}"),
            seat("pi", "pi -p {PROMPT}"),
        ];
        let eligible2: Vec<crate::AgenticCli> = judge_pool(&reg2, &run)
            .into_iter()
            .filter(|c| !bench.contains(&c.key))
            .cloned()
            .collect();
        let configured2: Vec<crate::AgenticCli> = eligible2
            .iter()
            .filter(|c| run.contains(&c.key))
            .cloned()
            .collect();
        let ids2 = author_identities(&excluded, &reg2);
        let keys2 = crate::validator::distinct_judge_keys(
            &excluded,
            judge_roster(
                &excluded,
                &without_author_binaries(&configured2, &excluded, &ids2),
                &without_author_binaries(&eligible2, &excluded, &ids2),
            ),
        );
        assert!(
            !keys2.iter().any(|k| k == "codex-secondary"),
            "the creator's binary never judges: {keys2:?}"
        );
    }
}

/// crew #581 / F-BM-010 — the repo-checks floor heartbeats on the unit's live-output sink.
#[cfg(test)]
mod floor_heartbeat_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    type Seen = Arc<Mutex<Vec<(Duration, String)>>>;

    fn recording_sink(seen: &Seen, t0: Instant) -> impl Fn(&str) + Send + Sync {
        let seen = Arc::clone(seen);
        move |s: &str| {
            seen.lock()
                .unwrap_or_else(|p| p.into_inner())
                .push((t0.elapsed(), s.to_string()))
        }
    }

    /// Design test (7): `every = 300 ms` around a 1.2 s closure → a delta at t = 0 and then one
    /// roughly every 300 ms, none after the closure returned, the closure's result passed through.
    #[test]
    fn the_floor_heartbeat_ticks_on_the_sink_while_the_work_runs_and_stops_when_it_returns() {
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let t0 = Instant::now();
        let sink = recording_sink(&seen, t0);
        let label = "repo checks floor (verify): running the repository's own checks";
        let r = with_floor_heartbeat(&sink, label, Duration::from_millis(300), || {
            std::thread::sleep(Duration::from_millis(1200));
            42
        });
        assert_eq!(r, 42, "the work's result passes through");
        let at_return = seen.lock().unwrap().clone();
        std::thread::sleep(Duration::from_millis(500));
        let after = seen.lock().unwrap().clone();
        assert_eq!(
            after.len(),
            at_return.len(),
            "no heartbeat after the work returned (the thread is joined by the scope)"
        );
        // (core#969) An engine note is on a line of its own ([`engine_note`]).
        assert_eq!(after[0].1, format!("\n{label} — 0 min\n"), "{after:?}");
        assert!(
            after[0].0 < Duration::from_millis(200),
            "the first heartbeat is immediate: {after:?}"
        );
        // 0, ~300, ~600, ~900 (and possibly ~1200 racing the return). A loaded host may wake a
        // tick late, so the floor is 3 frames, the ceiling 6.
        assert!(
            (3..=6).contains(&after.len()),
            "one heartbeat per `every` over 1.2 s: {after:?}"
        );
        assert!(
            after
                .iter()
                .all(|(_, s)| s.starts_with(&format!("\n{label} — ")) && s.ends_with('\n')),
            "{after:?}"
        );
        for w in after.windows(2) {
            assert!(
                w[1].0 >= w[0].0 + Duration::from_millis(250),
                "ticks are spaced by `every`, not a busy loop: {after:?}"
            );
        }
    }

    /// T15 (core#2109): the acceptance pass beats like a floor while it runs, and the run's `stop`
    /// ends it as `not_run` (cancelled): before it starts nothing runs, and a stop that lands
    /// during it voids whatever the pass observed, so a cancelled pass never stands behind a PASS.
    #[test]
    fn the_acceptance_pass_beats_and_stops_2109() {
        use crate::qe_acceptance::cases::{CaseOutcome, CaseRaw, NotRunClass, RawRun};
        use std::sync::atomic::{AtomicBool, Ordering};
        let passed = || RawRun {
            cases: vec![CaseRaw {
                id: "c1".into(),
                outcome: CaseOutcome::Pass,
                exit: Some(0),
                duration_ms: 1,
                tap: None,
                stdout_tail: String::new(),
                stderr_tail: String::new(),
                log_refs: Vec::new(),
            }],
            ..RawRun::default()
        };
        // Beats: a frame at the start and within each cadence while the pass runs.
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let sink = recording_sink(&seen, Instant::now());
        let raw = acceptance_pass(&sink, Duration::from_millis(100), None, || {
            // The pass runs until the beats are in, not for a fixed time: a loaded machine can be late.
            let deadline = Instant::now() + Duration::from_secs(20);
            while seen.lock().unwrap().len() < 3 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            passed()
        });
        assert!(raw.not_run.is_none(), "{raw:?}");
        let frames = seen.lock().unwrap().clone();
        assert!(frames.len() >= 3, "{frames:?}");
        assert!(
            frames.iter().all(|(_, s)| s.contains(ACCEPTANCE_NOTE)),
            "{frames:?}"
        );
        // A stop before the pass: nothing runs.
        let stopped = crate::repo_checks::FloorStop::new(|| Some("cancelled"));
        let ran = AtomicBool::new(false);
        let raw = acceptance_pass(&|_: &str| {}, FLOOR_HEARTBEAT_EVERY, Some(&stopped), || {
            ran.store(true, Ordering::SeqCst);
            passed()
        });
        assert!(!ran.load(Ordering::SeqCst), "a stopped run starts no pass");
        assert!(
            matches!(raw.not_run, Some((NotRunClass::Cancelled, _))),
            "{raw:?}"
        );
        // A stop mid-pass: what the pass saw does not count.
        let flag = Arc::new(AtomicBool::new(false));
        let f = Arc::clone(&flag);
        let stop = crate::repo_checks::FloorStop::new(move || {
            f.load(Ordering::SeqCst).then_some("superseded")
        });
        let raw = acceptance_pass(&|_: &str| {}, FLOOR_HEARTBEAT_EVERY, Some(&stop), || {
            flag.store(true, Ordering::SeqCst);
            passed()
        });
        let Some((NotRunClass::Cancelled, why)) = &raw.not_run else {
            panic!("a stop mid-pass is not_run: {raw:?}");
        };
        assert!(why.contains("superseded"), "{why}");
    }

    /// Review on #512: a floor that PANICS must not leave the ticker spinning with false liveness.
    /// `stop_tx` is dropped by the unwinding closure without a send → `Disconnected` → the ticker
    /// exits, the scope joins it, the panic propagates — promptly, with no further heartbeat.
    #[test]
    fn a_panicking_floor_stops_the_heartbeat_and_propagates() {
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let t0 = Instant::now();
        let sink = recording_sink(&seen, t0);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_floor_heartbeat(&sink, "floor", Duration::from_millis(50), || -> u8 {
                std::thread::sleep(Duration::from_millis(120));
                panic!("the floor blew up");
            })
        }));
        assert!(result.is_err(), "the panic propagates through the scope");
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "no hang: the ticker exited on Disconnected"
        );
        let at_return = seen.lock().unwrap_or_else(|p| p.into_inner()).len();
        std::thread::sleep(Duration::from_millis(300));
        let after = seen.lock().unwrap_or_else(|p| p.into_inner()).len();
        assert_eq!(after, at_return, "no heartbeat after the panic");
    }

    /// Rig run b6f7968b: the heartbeat names the pass the floor is in, so a floor that runs the
    /// suite on the change, the base and the change again does not read as two silent hours.
    #[test]
    fn the_floor_heartbeat_names_the_pass_in_progress() {
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let t0 = Instant::now();
        let sink = recording_sink(&seen, t0);
        with_floor_heartbeat(&sink, "floor", Duration::from_millis(100), || {
            crate::repo_checks::note_pass("test", crate::repo_checks::Tree::Head);
            std::thread::sleep(Duration::from_millis(350));
            crate::repo_checks::note_pass("test", crate::repo_checks::Tree::Base);
            std::thread::sleep(Duration::from_millis(350));
        });
        let lines: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|(_, s)| s.clone())
            .collect();
        assert_eq!(
            lines[0], "\nfloor — 0 min\n",
            "the start beat precedes any pass: {lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("; now `test` on the change (pass 1 of `test`)")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("; now `test` on the base (pass 2 of `test`)")),
            "{lines:?}"
        );
    }

    /// core#1217: the engine's tree reads before the floor name a long wait (after `after`, then
    /// once a minute) and say nothing when they are quick; the work's result passes through.
    #[test]
    fn core_1217_a_slow_pre_floor_read_is_named_and_a_quick_one_is_silent() {
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let t0 = Instant::now();
        let sink = recording_sink(&seen, t0);
        let r = pre_floor_noted(&sink, Duration::from_millis(100), || {
            std::thread::sleep(Duration::from_millis(600));
            7
        });
        assert_eq!(r, 7);
        let slow = seen.lock().unwrap().clone();
        assert_eq!(
            slow.len(),
            1,
            "one note after `after`, the next a minute on: {slow:?}"
        );
        assert!(
            slow[0].1.starts_with(&format!("\n{PRE_FLOOR_NOTE} — ")) && slow[0].1.ends_with(" s\n"),
            "{slow:?}"
        );
        assert!(slow[0].0 >= Duration::from_millis(100), "{slow:?}");
        seen.lock().unwrap().clear();
        let r = pre_floor_noted(&sink, PRE_FLOOR_NOTE_AFTER, || "quick");
        assert_eq!(r, "quick");
        assert!(seen.lock().unwrap().is_empty(), "a quick read says nothing");
        assert!(t0.elapsed() < Duration::from_secs(5), "no wait for `after`");
    }

    /// Work that returns at once emits exactly the start heartbeat, and the call returns
    /// promptly — the stop channel wakes the ticker; the scope never waits out `every`.
    #[test]
    fn a_short_floor_emits_exactly_the_start_heartbeat_and_returns_at_once() {
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let t0 = Instant::now();
        let sink = recording_sink(&seen, t0);
        let r = with_floor_heartbeat(&sink, "floor", FLOOR_HEARTBEAT_EVERY, || "done");
        assert_eq!(r, "done");
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "returned without waiting out the 5 min cadence"
        );
        let seen = seen.lock().unwrap().clone();
        assert_eq!(
            seen.iter().map(|(_, s)| s.as_str()).collect::<Vec<_>>(),
            vec!["\nfloor — 0 min\n"]
        );
    }
}

/// DES-TEAMING-002 T0 (amended) — the gate judge's BUS path is exec mediation's, not the bus
/// handoff's. Crew now hands every engine `WICKED_BUS_DB`; before this seam that variable ALONE
/// rerouted every pinned judge to `wicked.gate.eval.requested` and a 180 s fail-closed wait for an
/// evaluator daemon no product runs. The judge must take the bus only when `WICKED_BUS_EXEC` is on.
#[cfg(test)]
mod judge_routing_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn seat(key: &str, invocation: &str) -> crate::AgenticCli {
        use wicked_council::{Category, Confidence, InputMode};
        crate::AgenticCli {
            key: key.into(),
            display_name: key.into(),
            binary: "unused".into(),
            headless_invocation: invocation.into(),
            category: Category::default(),
            input_mode: InputMode::default(),
            version_probe: vec![],
            trust_flags: vec![],
            alt_binaries: vec![],
            confidence: Confidence::default(),
            enabled_for_council: true,
            seat_eligible_for_work: true,
            acp: None,
            capabilities: None,
            login_invocation: None,
            logout_invocation: None,
            governance_class: None,
            credential: None,
            free_tier: None,
            review_models: vec![],
            health: None,
        }
    }

    struct OkRunner;
    impl StepRunner for OkRunner {
        fn run_unit(&self, input: &StepInput) -> StepOutput {
            StepOutput {
                run_id: input.run_id.clone(),
                unit_ix: input.unit_ix,
                attempt: input.attempt,
                output: "the work".into(),
                status: StepStatus::Ok,
                usage: None,
                files: Vec::new(),
                tools: Vec::new(),
                governed: false,
            }
        }
    }

    #[test]
    fn the_bus_judge_needs_an_armed_exec_bus() {
        assert_eq!(gate_eval_bus_db(None), None);
        assert_eq!(gate_eval_bus_db(Some("")), None);
        assert_eq!(
            gate_eval_bus_db(Some("/b/bus.db")),
            Some("/b/bus.db".to_string())
        );
    }

    /// Restores each named variable to what it was when captured, on drop.
    struct EnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);
    impl EnvRestore {
        fn capture(keys: &[&'static str]) -> Self {
            Self(keys.iter().map(|k| (*k, std::env::var_os(k))).collect())
        }
    }
    impl Drop for EnvRestore {
        fn drop(&mut self) {
            for (k, v) in &self.0 {
                match v {
                    Some(v) => std::env::set_var(k, v),
                    None => std::env::remove_var(k),
                }
            }
        }
    }

    #[test]
    fn bus_db_without_exec_keeps_the_inline_judge_for_an_evidence_floor_pinned_unit() {
        // The crate-wide env lock for the WHOLE scope (it mutates process env the judge reads);
        // declared first so it is released last, after `_restore` puts both variables back.
        let _env = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let _restore = EnvRestore::capture(&["WICKED_BUS_DB", "WICKED_BUS_EXEC"]);
        let dir =
            std::env::temp_dir().join(format!("wicked-core-judge-routing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bus_path = dir.join("bus.db").to_string_lossy().to_string();

        // The default crew boot after T0: the engine HAS a bus, exec mediation is OFF.
        std::env::set_var("WICKED_BUS_DB", &bus_path);
        std::env::remove_var("WICKED_BUS_EXEC");

        // A stand-in evaluator daemon, so the pre-fix bus path fails this test in seconds, not
        // after the 180 s timeout: it answers every request it sees and counts them.
        let requests = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let responder = {
            let (requests, stop, bus_path) = (requests.clone(), stop.clone(), bus_path.clone());
            std::thread::spawn(move || {
                let db = BusDb::open(&bus_path).unwrap();
                let mut floor = 0;
                while !stop.load(Ordering::SeqCst) {
                    for ev in db.poll(GATE_EVAL_REQUESTED, floor, 20).unwrap_or_default() {
                        floor = ev.event_id;
                        requests.fetch_add(1, Ordering::SeqCst);
                        let eval_id = ev.payload["eval_id"].as_str().unwrap_or("").to_string();
                        let _ = db.emit(&BusEmit::new(
                            GATE_EVAL_RESPONDED,
                            "test",
                            "test.gate",
                            serde_json::json!({"eval_id": eval_id, "pass": true, "reasoning": "stand-in"}),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            })
        };

        // The built-in Evaluator phases' floor: the approved evidence-floor validator.
        let mut unit = crate::domain::WorkUnit::pending("r:u1", "r", 1, "review the work");
        unit.assigned_cli = Some("pi".into());
        unit.validator = Some(crate::validator::DeterministicValidator {
            criterion: crate::builtin_floors::EVIDENCE_CRITERION.into(),
            script: crate::builtin_floors::EVIDENCE_SCRIPT.into(),
            approved: true,
        });
        let input = StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 0,
            attempt: 0,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(dir.clone()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        // claude = the deterministic validator's author, pi = the creator: the inline judge has
        // no distinct seat and records WHY (judge_skipped) without spawning anything.
        let roster = vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("pi", "pi ask {PROMPT}"),
        ];
        let runner: Arc<dyn StepRunner> = Arc::new(OkRunner);
        let noop: &DeltaSink = &|_: &str| {};
        let started = Instant::now();
        let (_out, _verdict, evidence) =
            run_unit_and_judge_with_roster(&runner, &input, None, noop, &roster, &[], &[]);
        let elapsed = started.elapsed();

        stop.store(true, Ordering::SeqCst);
        let _ = responder.join();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            requests.load(Ordering::SeqCst),
            0,
            "WICKED_BUS_DB without WICKED_BUS_EXEC must never publish wicked.gate.eval.requested"
        );
        assert!(
            evidence.judge_skipped.is_some(),
            "the INLINE judge ran (it records why no distinct seat judged); got {:?}",
            evidence.judge_skipped
        );
        assert!(
            elapsed < Duration::from_secs(30),
            "no bus wait: the judge returned in {elapsed:?}"
        );
    }

    /// Review finding (#613 round 3): with `WICKED_BUS_EXEC=1` and a `WICKED_BUS_DB` exec mediation
    /// cannot initialise, exec never arms and the unit runs on the in-process worker (no armed exec
    /// bus). Its judge must stay inline — re-reading process env would take the bus path and DENY on
    /// the infrastructure failure. The judge uses the bus ONLY when the caller passes an armed one.
    #[test]
    fn an_unarmed_exec_env_keeps_the_inline_judge() {
        let _env = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let _restore = EnvRestore::capture(&["WICKED_BUS_DB", "WICKED_BUS_EXEC"]);
        let dir = std::env::temp_dir().join(format!(
            "wicked-core-unarmed-exec-judge-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let not_a_dir = dir.join("not-a-dir");
        std::fs::write(&not_a_dir, "a file where the bus directory should be").unwrap();
        std::env::set_var("WICKED_BUS_EXEC", "1");
        std::env::set_var(
            "WICKED_BUS_DB",
            not_a_dir.join("bus.db").to_string_lossy().to_string(),
        );

        let mut unit = crate::domain::WorkUnit::pending("ua:u1", "ua", 1, "review the work");
        unit.assigned_cli = Some("pi".into());
        unit.validator = Some(crate::validator::DeterministicValidator {
            criterion: crate::builtin_floors::EVIDENCE_CRITERION.into(),
            script: crate::builtin_floors::EVIDENCE_SCRIPT.into(),
            approved: true,
        });
        let input = StepInput {
            base_commit: None,
            run_id: "ua".into(),
            unit_ix: 0,
            attempt: 0,
            unit,
            workflow_id: "wf-ua".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(dir.clone()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        let roster = vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("pi", "pi ask {PROMPT}"),
        ];
        let runner: Arc<dyn StepRunner> = Arc::new(OkRunner);
        let noop: &DeltaSink = &|_: &str| {};
        // The in-process worker's call: no armed exec bus (`armed_exec_bus()` is `None`).
        let (_out, verdict, evidence) =
            run_unit_and_judge_with_roster(&runner, &input, None, noop, &roster, &[], &[]);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(
            verdict
                .as_ref()
                .is_none_or(|v| !v.reasoning.contains("bus-path")),
            "no bus-path verdict for an unarmed exec: {verdict:?}"
        );
        assert!(
            evidence.judge_skipped.is_some(),
            "the INLINE judge ran (it records why no distinct seat judged)"
        );
    }

    /// Review finding (#613 round 2): the env-free exec entry (`Core::spawn_with_engine_exec`) arms
    /// exec mediation over an explicit bus path with NO `WICKED_BUS_*` in the process env. Its
    /// cli-runner must judge a pinned unit over THAT bus (`gate.eval.requested`), not inline —
    /// the judge must follow the resolved exec bus, not only process env.
    #[test]
    fn the_env_free_exec_consumer_judges_a_pinned_unit_over_its_own_bus() {
        let _env = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let _restore = EnvRestore::capture(&["WICKED_BUS_DB", "WICKED_BUS_EXEC"]);
        std::env::remove_var("WICKED_BUS_DB");
        std::env::remove_var("WICKED_BUS_EXEC");

        let dir = std::env::temp_dir().join(format!(
            "wicked-core-exec-judge-routing-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bus_path = dir.join("bus.db").to_string_lossy().to_string();

        /// Counts judge turns that reach the runner (the INLINE judge runs through it).
        struct CountingRunner(AtomicUsize);
        impl StepRunner for CountingRunner {
            fn run_unit(&self, input: &StepInput) -> StepOutput {
                if input.unit.session_id == "validator" {
                    self.0.fetch_add(1, Ordering::SeqCst);
                }
                StepOutput {
                    run_id: input.run_id.clone(),
                    unit_ix: input.unit_ix,
                    attempt: input.attempt,
                    output: "PASS\nok".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }

        let gen = uuid::Uuid::new_v4();
        let mut unit = crate::domain::WorkUnit::pending("xr:u1", "xr", 1, "review the work");
        unit.assigned_cli = Some("pi".into());
        unit.validator = Some(crate::validator::DeterministicValidator {
            criterion: crate::builtin_floors::EVIDENCE_CRITERION.into(),
            script: crate::builtin_floors::EVIDENCE_SCRIPT.into(),
            approved: true,
        });
        let input = StepInput {
            base_commit: None,
            run_id: "xr".into(),
            unit_ix: 0,
            attempt: 0,
            unit,
            workflow_id: "wf-xr".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(dir.clone()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: Some(gen),
            launch_seq: 1,
            required_skills: Vec::new(),
        };
        let bus = BusDb::shared(&bus_path).unwrap();
        arm_exec_publisher(bus.clone());
        assert!(
            try_publish_dispatched(&input, None, false),
            "task.dispatched published"
        );
        disarm_exec_publisher();

        // A stand-in evaluator daemon, so the bus judge returns at once when it is used.
        let requests = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let responder = {
            let (requests, stop, bus_path) = (requests.clone(), stop.clone(), bus_path.clone());
            std::thread::spawn(move || {
                let db = BusDb::open(&bus_path).unwrap();
                let mut floor = 0;
                while !stop.load(Ordering::SeqCst) {
                    for ev in db.poll(GATE_EVAL_REQUESTED, floor, 20).unwrap_or_default() {
                        floor = ev.event_id;
                        requests.fetch_add(1, Ordering::SeqCst);
                        let eval_id = ev.payload["eval_id"].as_str().unwrap_or("").to_string();
                        let _ = db.emit(&BusEmit::new(
                            GATE_EVAL_RESPONDED,
                            "test",
                            "test.gate",
                            serde_json::json!({"eval_id": eval_id, "pass": true, "reasoning": "stand-in"}),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            })
        };

        let runner = Arc::new(CountingRunner(AtomicUsize::new(0)));
        let (cmd_tx, _cmd_rx) = std::sync::mpsc::channel();
        let runner_stop = Arc::new(AtomicBool::new(false));
        let consumer = run_cli_runner(
            bus.clone(),
            0,
            runner.clone(),
            cmd_tx,
            None,
            gen,
            None,
            consumer_name(gen),
            completed_consumer_name(gen),
            Duration::from_millis(50),
            runner_stop.clone(),
            None,
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        while bus
            .poll(TASK_COMPLETED, 0, 10)
            .unwrap_or_default()
            .is_empty()
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        runner_stop.store(true, Ordering::SeqCst);
        let _ = consumer.join();
        stop.store(true, Ordering::SeqCst);
        let _ = responder.join();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            requests.load(Ordering::SeqCst),
            1,
            "the exec consumer judged over its bus (one gate.eval.requested)"
        );
        assert_eq!(runner.0.load(Ordering::SeqCst), 0, "and not inline");
    }
}

/// DES-TEAMING-002 T5 (a), the BUS-WORKER path (`task.dispatched` → the cli-runner consumer →
/// the same worker-thread seam): `step.claimed` precedes every `checkpoint.reached` of the attempt.
#[cfg(test)]
mod t5_bus_worker_tests {
    use super::*;
    use crate::team::events as tev;
    use crate::team::publish::tests::{fixture, fixture_with, rig};
    use crate::team::publish::{PublishOutcome, TeamConfig};
    use crate::team::runner::TeamRunner;
    use std::time::Instant;

    /// Publishes two checkpoints of its own attempt during the turn, as the ACP carrier would.
    struct Carrier(crate::team::publish::TeamBus);
    impl StepRunner for Carrier {
        fn run_unit(&self, i: &StepInput) -> StepOutput {
            for seq in 1..=2u64 {
                let cp = fixture_with(tev::CHECKPOINT_REACHED, 0, &i.run_id, |p| {
                    p["ord"] = serde_json::json!(i.unit.ord);
                    p["attempt"] = serde_json::json!(i.attempt);
                    p["seq"] = serde_json::json!(seq);
                });
                self.0.publish(&cp).unwrap();
            }
            StepOutput {
                run_id: i.run_id.clone(),
                unit_ix: i.unit_ix,
                attempt: i.attempt,
                output: "done".into(),
                status: StepStatus::Ok,
                usage: None,
                files: Vec::new(),
                tools: Vec::new(),
                governed: false,
            }
        }
    }

    // (core#1396) The reviewed record survives dispatch in the re-judge request.
    fn rejudge_input(run: &str, floor: i64) -> StepInput {
        let mut unit = crate::domain::WorkUnit::pending(format!("{run}:u1"), run, 1, "step 1");
        unit.assigned_cli = Some("claude#1".into());
        unit.team_run = true;
        let mut stamp = crate::domain::UnitTeamSnapshot::stamped(tev::Transport::Bus, None, None);
        stamp.stream_floor = Some(floor);
        unit.team = Some(stamp.clone());
        stamp.ledger_source = Some(tev::LedgerSource::Folded);
        stamp.ledger_ref = Some("ledger.folded#1:1".into());
        stamp.ledger = Some(crate::team::TeamLedger::new(
            crate::team::FinalPass::Completed,
            Vec::new(),
            Vec::new(),
            Default::default(),
        ));
        stamp.inputs_key = Some(crate::team::runner::team_inputs_key(&unit, "done", None));
        unit.requested_rejudge = Some(crate::domain::RequestedRejudge {
            output: "done".into(),
            attempt: 1,
            seats: Vec::new(),
            monitors: Vec::new(),
            team: Some(Box::new(stamp)),
            consumed: false,
            at: 0,
        });
        StepInput {
            base_commit: None,
            run_id: run.into(),
            unit_ix: 0,
            attempt: 2,
            unit,
            workflow_id: format!("{run}:plan-1"),
            entity_mode: EntityMode::Isolated,
            workdir: None,
            governance: None,
            prior_outputs: Vec::new(),
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        }
    }

    struct NoSeatTurn;
    impl StepRunner for NoSeatTurn {
        fn run_unit(&self, _: &StepInput) -> StepOutput {
            panic!("a judge-only re-run must not run the creator seat");
        }
    }

    #[test]
    fn a_rejudge_carries_the_unchanged_team_record_without_publishing_a_turn() {
        let rig = rig("rejudge-team-carry");
        let run = "rejudge-team-carry";
        let floor = match rig
            .team_bus()
            .publish(&fixture(tev::PATH_STARTED, 0, run))
            .unwrap()
        {
            PublishOutcome::Published(id) => id,
            o => panic!("{o:?}"),
        };
        let input = rejudge_input(run, floor);
        let reviewed = input
            .unit
            .requested_rejudge
            .as_ref()
            .unwrap()
            .team
            .as_ref()
            .unwrap();
        let runner: Arc<dyn StepRunner> = Arc::new(NoSeatTurn);
        let team = TeamRunner::from_config(
            &TeamConfig::new(Some(rig.bus.clone()), Some(rig.outbox.clone()))
                .with_final_pass_budget(Duration::from_millis(300)),
        );
        let notes = Arc::new(std::sync::Mutex::new(String::new()));
        let live_notes = notes.clone();
        let sink = move |s: &str| live_notes.lock().unwrap().push_str(s);
        let (_, _, evidence) =
            run_unit_and_judge_with_team(&runner, &input, &sink, &[], None, team.as_ref());
        let rows = rig.rows(run);
        assert!(
            rows.iter()
                .all(|(_, t, _)| t != tev::STEP_CLAIMED && t != tev::STEP_COMPLETED),
            "{rows:?}"
        );
        let snapshot = evidence.team.unwrap();
        assert_eq!(snapshot.carried_from, Some(1));
        assert_eq!(snapshot.ledger, reviewed.ledger);
        assert_eq!(snapshot.ledger_ref, reviewed.ledger_ref);
        assert!(notes
            .lock()
            .unwrap()
            .contains("team record carried from attempt 1"));
        assert!(snapshot
            .reason
            .unwrap()
            .contains("the team final pass did not re-run"));
    }

    #[test]
    fn a_rejudge_with_changed_output_runs_the_team_pass() {
        let rig = rig("rejudge-team-changed");
        let run = "rejudge-team-changed";
        let floor = match rig
            .team_bus()
            .publish(&fixture(tev::PATH_STARTED, 0, run))
            .unwrap()
        {
            PublishOutcome::Published(id) => id,
            o => panic!("{o:?}"),
        };
        let mut input = rejudge_input(run, floor);
        let key = crate::team::runner::team_inputs_key(&input.unit, "other output", None);
        input
            .unit
            .requested_rejudge
            .as_mut()
            .unwrap()
            .team
            .as_mut()
            .unwrap()
            .inputs_key = Some(key);
        let runner: Arc<dyn StepRunner> = Arc::new(NoSeatTurn);
        let team = TeamRunner::from_config(
            &TeamConfig::new(Some(rig.bus.clone()), Some(rig.outbox.clone()))
                .with_final_pass_budget(Duration::from_millis(300)),
        );
        let (_, _, evidence) =
            run_unit_and_judge_with_team(&runner, &input, &|_| {}, &[], None, team.as_ref());
        let rows = rig.rows(run);
        assert!(
            rows.iter().any(|(_, t, _)| t == tev::STEP_CLAIMED),
            "{rows:?}"
        );
        assert!(
            rows.iter().any(|(_, t, _)| t == tev::STEP_COMPLETED),
            "{rows:?}"
        );
        let snapshot = evidence.team.unwrap();
        assert_eq!(snapshot.carried_from, None);
        assert_eq!(
            snapshot.inputs_key,
            Some(crate::team::runner::team_inputs_key(
                &input.unit,
                "done",
                None
            )),
        );
    }

    #[test]
    fn an_uncertain_team_record_is_never_carried() {
        let good = rejudge_input("rejudge-team-refused", 1);
        assert_eq!(
            carried_team(&good, || Some(None)).unwrap().carried_from,
            Some(1),
        );
        assert!(carried_team(&good, || None).is_none(), "unreadable tree");
        for case in 0..12 {
            let mut input = good.clone();
            let request = input.unit.requested_rejudge.as_mut().unwrap();
            let team = request.team.as_mut().unwrap();
            match case {
                0 => team.ledger_source = Some(tev::LedgerSource::Synthesized),
                1 => team.ledger.as_mut().unwrap().final_pass = crate::team::FinalPass::TimedOut,
                2 => team.inputs_key = None,
                3 => request.consumed = true,
                4 => team.ledger_ref = Some("ledger.folded#2:1".into()),
                5 => team.ledger_ref = Some("unparseable".into()),
                6 => team.transport = tev::Transport::None,
                7 => request.team = None,
                8 => team.ledger.as_mut().unwrap().final_pass = crate::team::FinalPass::StreamGap,
                9 => team.ledger_ref = None,
                10 => team.ledger = None,
                11 => input.unit.team.as_mut().unwrap().transport = tev::Transport::None,
                _ => unreachable!(),
            }
            assert!(carried_team(&input, || Some(None)).is_none(), "case {case}");
        }
        assert!(carried_team(&good, || Some(Some("changed-tree".into()))).is_none());
        let mut unreadable = good.clone();
        unreadable.workdir = Some(std::env::temp_dir().join("no-team-baseline"));
        assert!(team_tree(&unreadable, None).is_none());
        let mut floor_rerun = good.clone();
        floor_rerun.unit.repo_checks = Some(
            serde_json::from_value(serde_json::json!({
                "detected": [], "checks": [], "skipped": [], "passed": true,
                "sandbox_level": "none", "requested_rerun": { "mode": "extend" }
            }))
            .unwrap(),
        );
        assert!(carried_team(&floor_rerun, || Some(None)).is_none());
        let mut twice = good;
        let team = twice
            .unit
            .requested_rejudge
            .as_mut()
            .unwrap()
            .team
            .as_mut()
            .unwrap();
        team.ledger_ref = Some("ledger.folded#1:2".into());
        team.carried_from = Some(1);
        assert_eq!(
            carried_team(&twice, || Some(None)).unwrap().carried_from,
            Some(1),
        );
    }

    #[test]
    fn t5_a_step_claimed_precedes_every_checkpoint_on_the_bus_worker_path() {
        let rig = rig("t5a-bus");
        let run = "t5a-bus";
        let floor = match rig
            .team_bus()
            .publish(&fixture(tev::PATH_STARTED, 0, run))
            .unwrap()
        {
            PublishOutcome::Published(id) => id,
            o => panic!("{o:?}"),
        };
        let gen = uuid::Uuid::new_v4();
        let mut unit = crate::domain::WorkUnit::pending(format!("{run}:u1"), run, 1, "step 1");
        unit.assigned_cli = Some("claude#1".into());
        unit.team_run = true;
        let mut stamp = crate::domain::UnitTeamSnapshot::stamped(tev::Transport::Bus, None, None);
        stamp.stream_floor = Some(floor);
        unit.team = Some(stamp);
        let input = StepInput {
            base_commit: None,
            run_id: run.into(),
            unit_ix: 0,
            attempt: 0,
            unit,
            workflow_id: format!("{run}:plan-1"),
            entity_mode: EntityMode::Isolated,
            workdir: None,
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: Some(gen),
            launch_seq: 1,
            required_skills: Vec::new(),
        };
        let bus = BusDb::shared(&rig.bus).unwrap();
        arm_exec_publisher(bus.clone());
        assert!(try_publish_dispatched(&input, None, false));
        disarm_exec_publisher();

        let team = TeamRunner::from_config(
            &TeamConfig::new(Some(rig.bus.clone()), Some(rig.outbox.clone()))
                .with_schedule(vec![Duration::from_millis(20); 3])
                .with_final_pass_budget(Duration::from_millis(300))
                .with_gate_poll(Duration::from_millis(20)),
        );
        let (cmd_tx, _cmd_rx) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let consumer = run_cli_runner(
            bus.clone(),
            0,
            Arc::new(Carrier(rig.team_bus())),
            cmd_tx,
            None,
            gen,
            None,
            consumer_name(gen),
            completed_consumer_name(gen),
            Duration::from_millis(20),
            stop.clone(),
            team,
        );
        let deadline = Instant::now() + Duration::from_secs(60);
        while bus
            .poll(TASK_COMPLETED, 0, 10)
            .unwrap_or_default()
            .is_empty()
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        stop.store(true, Ordering::SeqCst);
        let _ = consumer.join();
        let rows = rig.rows(run);
        let claimed: Vec<i64> = rows
            .iter()
            .filter(|(_, t, _)| t == tev::STEP_CLAIMED)
            .map(|(id, _, _)| *id)
            .collect();
        let checkpoints: Vec<i64> = rows
            .iter()
            .filter(|(_, t, _)| t == tev::CHECKPOINT_REACHED)
            .map(|(id, _, _)| *id)
            .collect();
        assert_eq!(claimed.len(), 1, "{rows:?}");
        assert_eq!(checkpoints.len(), 2, "{rows:?}");
        assert!(checkpoints.iter().all(|c| *c > claimed[0]), "{rows:?}");
        let completed = bus.poll(TASK_COMPLETED, 0, 10).unwrap();
        assert_eq!(completed.len(), 1);
        assert_eq!(
            completed[0].payload["evidence"]["team"]["claimed_event_id"],
            serde_json::json!(claimed[0]),
            "the snapshot rides task.completed to the actor"
        );
    }
}

/// (operator ruling 2026-10-14) The FALLBACK judge: when every preferred judge seat is benched for
/// the run (codex's worktree bench) or fails as a seat, a distinct fallback seat (Claude Code, then
/// Antigravity) judges in its place, disclosed; with none, the `judge_unavailable` hold stands.
#[cfg(test)]
mod judge_fallback_tests {
    use super::*;
    use crate::workflow::{StepOutput, StepRunner};
    use std::sync::Mutex;

    fn seat(key: &str, invocation: &str) -> crate::AgenticCli {
        use wicked_council::{Category, Confidence, InputMode};
        crate::AgenticCli {
            key: key.into(),
            display_name: key.into(),
            binary: wicked_apps_core::spawn::seat_cli_key(key).into(),
            headless_invocation: invocation.into(),
            category: Category::default(),
            input_mode: InputMode::default(),
            version_probe: vec![],
            trust_flags: vec![],
            alt_binaries: vec![],
            confidence: Confidence::default(),
            enabled_for_council: true,
            seat_eligible_for_work: true,
            acp: None,
            capabilities: None,
            login_invocation: None,
            logout_invocation: None,
            governance_class: None,
            credential: None,
            free_tier: None,
            review_models: vec![],
            health: None,
        }
    }

    /// The host registry 59232ebc ran against (crew roster on :7801): agy is not on it.
    fn registry() -> Vec<crate::AgenticCli> {
        vec![
            seat("claude", "claude -p {PROMPT}"),
            seat("codex", "codex exec {PROMPT}"),
            seat("pi", "pi -p {PROMPT}"),
            seat("copilot", "copilot -p {PROMPT}"),
            seat("opencode", "opencode run {PROMPT}"),
        ]
    }

    /// The fallback pool for these tests: claude's record, and an agy record the test benches
    /// explicitly (neither council- nor work-enabled), whatever the built-in now says.
    fn fallback_pool() -> Vec<crate::AgenticCli> {
        let mut agy = seat("agy", "agy -p {PROMPT}");
        agy.enabled_for_council = false;
        agy.seat_eligible_for_work = false;
        vec![seat("claude", "claude -p {PROMPT}"), agy]
    }

    fn worktree_bench() -> Vec<crate::domain::BenchedSeat> {
        vec![crate::domain::BenchedSeat {
            cli: "codex".into(),
            reason: crate::distribute::CODEX_WORKTREE_BENCH.into(),
            source: "launcher".into(),
            governed_only: false,
            benched_until: None,
            strikes: 0,
            replaced: None,
        }]
    }

    /// Judge sessions record their seat and answer per `answers` (default PASS); the unit itself
    /// reports prose.
    struct Seats {
        judged_on: Mutex<Vec<String>>,
        answers: Vec<(&'static str, StepStatus, &'static str)>,
    }
    impl Seats {
        fn new(answers: Vec<(&'static str, StepStatus, &'static str)>) -> Arc<Self> {
            Arc::new(Self {
                judged_on: Mutex::new(Vec::new()),
                answers,
            })
        }
        fn judged(&self) -> Vec<String> {
            self.judged_on.lock().unwrap().clone()
        }
    }
    impl StepRunner for Seats {
        fn run_unit(&self, input: &StepInput) -> StepOutput {
            let mut out = StepOutput {
                run_id: input.run_id.clone(),
                unit_ix: input.unit_ix,
                attempt: input.attempt,
                output: "checked: npm test passes".into(),
                status: StepStatus::Ok,
                usage: None,
                files: Vec::new(),
                tools: Vec::new(),
                governed: false,
            };
            if input.unit.session_id == "validator" {
                let s = input.unit.assigned_cli.clone().unwrap_or_default();
                self.judged_on.lock().unwrap().push(s.clone());
                match self.answers.iter().find(|(k, _, _)| *k == s) {
                    Some((_, status, text)) => {
                        out.status = *status;
                        out.output = text.to_string();
                    }
                    None => out.output = "PASS\nthe fix is right\nPASS".into(),
                }
            }
            out
        }
    }

    /// Run 59232ebc's Check unit (ord 5): pi checks claude's fix under a pinned validator, on a
    /// run seated claude + codex + pi with codex benched for the worktree.
    fn check_unit(dir: &std::path::Path) -> StepInput {
        let mut unit = crate::domain::WorkUnit::pending("r:check", "r", 5, "Check the fix");
        unit.assigned_cli = Some("pi".into());
        unit.authored_by = vec!["claude".into()];
        unit.authored_binaries = vec!["claude".into()];
        unit.validator = Some(crate::validator::DeterministicValidator {
            criterion: "the run left a change in its worktree".into(),
            script: "git status --porcelain | grep -q .".into(),
            approved: true,
        });
        StepInput {
            base_commit: None,
            run_id: "r".into(),
            unit_ix: 4,
            attempt: 0,
            unit,
            workflow_id: "wf-r".into(),
            entity_mode: EntityMode::Isolated,
            workdir: Some(dir.to_path_buf()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        }
    }

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "wicked-core-judge-fallback-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn run_roster() -> Vec<String> {
        ["claude", "codex", "pi"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    /// Run 59232ebc, before the ruling: the only distinct judge (codex) is benched for the
    /// worktree, so the Check gate's judge is a seat failure — `judge_unavailable`, the operator
    /// approves by hand. With the fallback armed, agy judges in codex's place — never claude (the
    /// creator AND the validator author), never pi (the evaluator), never codex — and every
    /// receipt says so.
    #[test]
    fn run_59232ebc_a_benched_codex_judge_falls_back_to_agy_disclosed() {
        let dir = tmp("59232ebc");
        let input = check_unit(&dir);
        let seats = Seats::new(vec![]);
        let runner: Arc<dyn StepRunner> = seats.clone();
        let deltas: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let d2 = deltas.clone();
        let sink = move |c: &str| d2.lock().unwrap().push(c.to_string());

        // TODAY (no fallback): the hold, naming codex.
        let (_, held, _) = run_unit_and_judge_with_roster(
            &runner,
            &input,
            None,
            &sink,
            &registry(),
            &run_roster(),
            &["codex".to_string()],
        );
        let held = held.expect("a required judge that cannot run is a verdict, not a skip");
        assert!(!held.pass && held.judge_cli.is_none(), "{held:?}");
        let f = held.seat_failure.as_deref().expect("seat failure");
        assert!(
            f.contains("codex (benched for this run after a seat failure)"),
            "{f}"
        );
        assert!(seats.judged().is_empty(), "nobody was asked");

        // AFTER: the fallback seats armed, the bench's reasons known.
        let bench = worktree_bench();
        let (_, v, ev) = run_unit_and_judge_with_fallback(
            &runner,
            &input,
            &sink,
            &registry(),
            &run_roster(),
            &bench,
            &fallback_pool(),
            &[],
        );
        let v = v.expect("the fallback judge ruled");
        assert!(v.pass, "{v:?}");
        assert!(v.seat_failure.is_none(), "{v:?}");
        assert_eq!(v.judge_cli.as_deref(), Some("agy"));
        assert_eq!(
            seats.judged(),
            vec!["agy".to_string()],
            "only agy was asked"
        );
        let fb = v
            .judge_fallback
            .as_ref()
            .expect("the fallback is disclosed");
        assert_eq!(fb.seat, "agy");
        assert_eq!(fb.preferred, vec!["codex".to_string()]);
        assert_eq!(
            fb.label,
            "judge: agy (fallback; codex benched: codex cannot work in this run's worktree on \
             this host)"
        );
        assert!(fb.reason.starts_with("codex benched: "), "{}", fb.reason);
        assert!(
            // (core#969) On a line of its own ([`engine_note`]).
            deltas
                .lock()
                .unwrap()
                .iter()
                .any(|d| d == &format!("\n{}\n", fb.label)),
            "the run's live output names the fallback: {:?}",
            deltas.lock().unwrap()
        );
        assert!(ev.judge_refusals.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (C5) On the host floor opencode keeps no per-call check, so the launch bench takes it out of
    /// governed work — never out of judging, which is ungoverned: it judges codex's check of
    /// claude's fix. The same seat under a bench that binds every call is never asked.
    #[test]
    fn a_host_floor_benched_seat_still_judges_but_is_never_routed_governed_work() {
        // The fallback ladder resolves seat identities through the registry: no operator file.
        let _env = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let home = tmp("hostfloor-judge-home");
        let prev: Vec<_> = ["HOME", "USERPROFILE"]
            .iter()
            .map(std::env::var_os)
            .collect();
        std::env::set_var("HOME", &home);
        std::env::set_var("USERPROFILE", &home);
        let dir = tmp("hostfloor-judge");
        let mut input = check_unit(&dir);
        input.unit.assigned_cli = Some("codex".into());
        let roster: Vec<String> = ["claude", "codex", "opencode"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let host_floor = vec![crate::domain::BenchedSeat {
            cli: "opencode".into(),
            reason: crate::distribute::HOST_FLOOR_BENCH.into(),
            source: "launcher".into(),
            governed_only: true,
            benched_until: None,
            strikes: 0,
            replaced: None,
        }];
        // Routing reads the bench: opencode is never handed governed work.
        let reg = registry();
        let routable: Vec<&str> = crate::distribute::eligible_seats(&reg, &host_floor)
            .iter()
            .map(|c| c.key.as_str())
            .collect();
        assert!(!routable.contains(&"opencode"), "{routable:?}");

        let seats = Seats::new(vec![]);
        let runner: Arc<dyn StepRunner> = seats.clone();
        let (_, v, _) = run_unit_and_judge_with_fallback(
            &runner,
            &input,
            &|_| {},
            &reg,
            &roster,
            &host_floor,
            &fallback_pool(),
            &[],
        );
        let v = v.expect("opencode judged");
        assert_eq!(v.judge_cli.as_deref(), Some("opencode"), "{v:?}");
        assert!(v.judge_fallback.is_none(), "{v:?}");
        assert_eq!(seats.judged(), vec!["opencode".to_string()]);

        // The seat then refuses as a judge: that bench binds every call and REPLACES the host-floor
        // one (`bench_seat`), so the seat is never asked again.
        let mut every_call = host_floor.clone();
        assert!(crate::domain::bench_seat(
            &mut every_call,
            crate::domain::BenchedSeat {
                cli: "opencode".into(),
                reason: "not_logged_in".into(),
                source: "judge".into(),
                governed_only: false,
                benched_until: None,
                strikes: 0,
                replaced: None,
            }
        ));
        assert_eq!(every_call.len(), 1);
        assert!(!every_call[0].governed_only);
        let seats = Seats::new(vec![]);
        let runner: Arc<dyn StepRunner> = seats.clone();
        let (_, v, _) = run_unit_and_judge_with_fallback(
            &runner,
            &input,
            &|_| {},
            &reg,
            &roster,
            &every_call,
            &fallback_pool(),
            &[],
        );
        let v = v.expect("a verdict or a hold");
        assert_ne!(v.judge_cli.as_deref(), Some("opencode"), "{v:?}");
        assert!(!seats.judged().contains(&"opencode".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&home);
        for (k, v) in ["HOME", "USERPROFILE"].iter().zip(prev) {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
    }

    /// No distinct eligible fallback seat: today's hold, unchanged. agy benched (signed out) and
    /// claude a party ⇒ nobody is asked, and the hold names the bench in its own words.
    #[test]
    fn with_no_distinct_fallback_seat_the_hold_stands() {
        let dir = tmp("nofallback");
        let input = check_unit(&dir);
        let seats = Seats::new(vec![]);
        let runner: Arc<dyn StepRunner> = seats.clone();
        let mut bench = worktree_bench();
        bench.push(crate::domain::BenchedSeat {
            cli: "agy".into(),
            reason: "not_logged_in".into(),
            source: "judge".into(),
            governed_only: false,
            benched_until: None,
            strikes: 0,
            replaced: None,
        });
        let (_, v, _) = run_unit_and_judge_with_fallback(
            &runner,
            &input,
            &|_| {},
            &registry(),
            &run_roster(),
            &bench,
            &fallback_pool(),
            &[],
        );
        let v = v.expect("hold");
        assert!(!v.pass && v.judge_cli.is_none() && v.judge_fallback.is_none());
        let f = v.seat_failure.as_deref().unwrap();
        assert!(
            f.contains("codex (benched for this run: codex cannot work in this run's worktree"),
            "the launcher bench is named as what it is, not a seat failure: {f}"
        );
        assert!(seats.judged().is_empty(), "{:?}", seats.judged());

        // A ballot-only fallback record never judges (core#572), nor one the launcher declared
        // unusable.
        let mut pool = fallback_pool();
        pool[1].enabled_for_council = true; // agy: ballot-only now
        let mut claude = pool[0].clone();
        claude.health = Some(wicked_council::types::SeatHealth::unusable("signed out"));
        pool[0] = claude;
        let cands = fallback_candidates(&pool, &registry(), &["pi"], &[], &["codex".into()], &[]);
        assert_eq!(cands.map(|c| c.len()), Some(0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fallback seat that cannot answer (signed out) never REJECTs: the hold stands and names
    /// it beside the benched preferred judge; it is reported for the run's bench.
    #[test]
    fn a_fallback_seat_that_refuses_keeps_the_hold_and_is_reported() {
        let dir = tmp("refuses");
        let input = check_unit(&dir);
        let seats = Seats::new(vec![(
            "agy",
            StepStatus::Failed,
            "(cli `agy` exited 1) Not logged in · Please run /login",
        )]);
        let runner: Arc<dyn StepRunner> = seats.clone();
        let (_, v, ev) = run_unit_and_judge_with_fallback(
            &runner,
            &input,
            &|_| {},
            &registry(),
            &run_roster(),
            &worktree_bench(),
            &fallback_pool(),
            &[],
        );
        let v = v.expect("hold");
        assert!(!v.pass && v.judge_cli.is_none() && v.judge_fallback.is_none());
        let f = v.seat_failure.as_deref().unwrap();
        assert!(
            f.contains("codex (benched for this run:") && f.contains("agy ("),
            "{f}"
        );
        assert!(!v.reasoning.contains("REJECT"), "{}", v.reasoning);
        assert_eq!(seats.judged(), vec!["agy".to_string()]);
        assert_eq!(
            ev.judge_refusals,
            vec![crate::workflow::JudgeRefusal {
                seat: "agy".into(),
                reason: "not_logged_in".into(),
                reset_at: None,
            }]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The preferred judge RAN and failed as a seat (copilot's quota refusal, exit 0): the
    /// rotation's seat failure is lifted by a fallback seat the rotation did not walk, disclosed
    /// as "unavailable" (not benched). A verdict-less fallback answer escalates (no REJECT, no
    /// re-ask).
    #[test]
    fn a_preferred_judge_that_fails_as_a_seat_falls_back_and_no_verdict_still_escalates() {
        let dir = tmp("quota");
        let input = check_unit(&dir);
        let roster: Vec<String> = ["claude", "copilot", "pi"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let seats = Seats::new(vec![(
            "copilot",
            StepStatus::Ok,
            "Error: You have exceeded your monthly quota (Request ID: D7DE:0)",
        )]);
        let runner: Arc<dyn StepRunner> = seats.clone();
        let (_, v, _) = run_unit_and_judge_with_fallback(
            &runner,
            &input,
            &|_| {},
            &registry(),
            &roster,
            &[],
            &fallback_pool(),
            &[],
        );
        let v = v.expect("judged");
        assert!(v.pass && v.judge_cli.as_deref() == Some("agy"), "{v:?}");
        assert_eq!(
            seats.judged(),
            vec!["copilot".to_string(), "agy".to_string()]
        );
        let fb = v.judge_fallback.expect("disclosed");
        assert_eq!(fb.preferred, vec!["copilot".to_string()]);
        assert!(
            fb.label
                .starts_with("judge: agy (fallback; copilot unavailable: "),
            "{}",
            fb.label
        );

        // agy answers with no verdict word: escalation, labelled, never a REJECT.
        let seats2 = Seats::new(vec![
            (
                "copilot",
                StepStatus::Ok,
                "Error: You have exceeded your monthly quota (Request ID: D7DE:0)",
            ),
            (
                "agy",
                StepStatus::Ok,
                "I looked at it and it seems fine overall",
            ),
        ]);
        let runner2: Arc<dyn StepRunner> = seats2.clone();
        let (_, v2, _) = run_unit_and_judge_with_fallback(
            &runner2,
            &input,
            &|_| {},
            &registry(),
            &roster,
            &[],
            &fallback_pool(),
            &[],
        );
        let v2 = v2.expect("escalates");
        assert!(!v2.pass && v2.judge_cli.is_none(), "{v2:?}");
        assert!(
            v2.seat_failure
                .as_deref()
                .is_some_and(|s| s.contains(crate::validator::JUDGE_NO_VERDICT)),
            "{v2:?}"
        );
        assert!(
            v2.reasoning.starts_with("judge: agy (fallback; "),
            "{}",
            v2.reasoning
        );
        // (codex r1) …and the receipt still carries the disclosure.
        assert_eq!(
            v2.judge_fallback.as_ref().map(|f| f.seat.as_str()),
            Some("agy")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The DEFAULT judge (no pinned validator): its contract excludes only the work's authors, so
    /// Claude Code — first in fallback order — judges pi's change when codex is benched.
    #[test]
    fn the_default_judge_falls_back_to_claude_when_claude_is_no_party() {
        use std::process::Command;
        fn sh(cwd: &std::path::Path, args: &[&str]) {
            // spawn-audit: test-only — a git fixture building the layout under test.
            let out = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .expect("git runs");
            assert!(out.status.success(), "git {args:?}: {out:?}");
        }
        let base = tmp("default");
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        sh(&repo, &["init", "-q", "."]);
        sh(&repo, &["config", "user.email", "t@example.invalid"]);
        sh(&repo, &["config", "user.name", "t"]);
        sh(&repo, &["config", "commit.gpgsign", "false"]);
        sh(&repo, &["config", "core.autocrlf", "false"]);
        std::fs::write(repo.join("README.md"), "base\n").unwrap();
        sh(&repo, &["add", "-A"]);
        sh(&repo, &["commit", "-qm", "base"]);
        let wt = base.join("wt");
        sh(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                wt.to_str().unwrap(),
                "-b",
                "wicked/fb",
            ],
        );
        let mut unit = crate::domain::WorkUnit::pending("r:fix", "r", 4, "Fix the tip");
        unit.assigned_cli = Some("pi".into());
        unit.default_floor = true;
        unit.worktree_baseline = Some(crate::worktree_guard::snapshot(&wt, &repo).unwrap());
        std::fs::write(wt.join("tip.mjs"), "export const tip = (p) => p / 100;\n").unwrap();
        let input = StepInput {
            workdir: Some(wt.clone()),
            unit,
            ..check_unit(&wt)
        };
        let seats = Seats::new(vec![]);
        let runner: Arc<dyn StepRunner> = seats.clone();
        let roster: Vec<String> = vec!["codex".into(), "pi".into()];
        let (_, v, _) = run_unit_and_judge_with_fallback(
            &runner,
            &input,
            &|_| {},
            &registry(),
            &roster,
            &worktree_bench(),
            &fallback_pool(),
            &[],
        );
        let v = v.expect("the default judge ruled");
        assert_eq!(v.judge_cli.as_deref(), Some("claude"), "{v:?}");
        let fb = v.judge_fallback.expect("disclosed");
        assert!(fb
            .label
            .starts_with("judge: claude (fallback; codex benched: "));
        assert!(!seats.judged().iter().any(|s| s == "pi" || s == "codex"));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// (codex r1, P1) A preferred judge that wrote a verdict and exited non-zero ANSWERED: no
    /// fallback judge is asked after it (no verdict shopping) — the pre-ruling hold stands.
    #[test]
    fn a_preferred_judge_that_answered_then_exited_nonzero_gets_no_fallback() {
        let dir = tmp("answered");
        let input = check_unit(&dir);
        let roster: Vec<String> = ["claude", "copilot", "pi"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let seats = Seats::new(vec![(
            "copilot",
            StepStatus::Failed,
            "REJECT\nthe change is unsafe\nREJECT",
        )]);
        let runner: Arc<dyn StepRunner> = seats.clone();
        let (_, v, _) = run_unit_and_judge_with_fallback(
            &runner,
            &input,
            &|_| {},
            &registry(),
            &roster,
            &[],
            &fallback_pool(),
            &[],
        );
        let v = v.expect("hold");
        assert!(!v.pass && v.judge_fallback.is_none(), "{v:?}");
        assert_eq!(
            seats.judged(),
            vec!["copilot".to_string()],
            "agy never asked"
        );
        // …and inside the fallback: a fallback seat that answered and exited non-zero ends it.
        let mut pool = fallback_pool();
        pool.insert(1, seat("gemini", "gemini -p {PROMPT}"));
        let seats2 = Seats::new(vec![("gemini", StepStatus::Failed, "PASS\nok\nPASS")]);
        let runner2: Arc<dyn StepRunner> = seats2.clone();
        let mut reg = registry();
        reg.push(seat("gemini", "gemini -p {PROMPT}"));
        let (_, v2, _) = run_unit_and_judge_with_fallback(
            &runner2,
            &input,
            &|_| {},
            &reg,
            &run_roster(),
            &worktree_bench(),
            &pool,
            &[],
        );
        let v2 = v2.expect("hold");
        assert!(!v2.pass && v2.judge_fallback.is_none(), "{v2:?}");
        assert_eq!(
            seats2.judged(),
            vec!["gemini".to_string()],
            "agy never asked"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (codex r1, P1) An evaluator unit's judge reads the CREATOR's work: every seat that
    /// authored it is excluded from the fallback — a fallback agy never judges agy's own build.
    #[test]
    fn the_creator_of_the_work_never_judges_it_even_as_a_fallback() {
        let dir = tmp("creator");
        let mut input = check_unit(&dir);
        input.unit.authored_by = Vec::new();
        let seats = Seats::new(vec![]);
        let runner: Arc<dyn StepRunner> = seats.clone();
        // The work's author is agy (a launch that made it work-eligible); pi evaluates.
        let authors = vec!["agy".to_string()];
        let (_, v, _) = run_unit_and_judge_with_fallback(
            &runner,
            &input,
            &|_| {},
            &registry(),
            &run_roster(),
            &worktree_bench(),
            &fallback_pool(),
            &authors,
        );
        let v = v.expect("hold");
        assert!(!v.pass && v.judge_cli.is_none(), "{v:?}");
        assert!(seats.judged().is_empty(), "{:?}", seats.judged());
        // A unit dispatched under an agy invocation (an alias key) is agy for the fallback.
        let mut aliased = check_unit(&dir);
        aliased.unit.assigned_invocation = Some("agy -p {PROMPT}".into());
        let seats3 = Seats::new(vec![]);
        let runner3: Arc<dyn StepRunner> = seats3.clone();
        let (_, v3, _) = run_unit_and_judge_with_fallback(
            &runner3,
            &aliased,
            &|_| {},
            &registry(),
            &run_roster(),
            &worktree_bench(),
            &fallback_pool(),
            &[],
        );
        assert!(v3.expect("hold").judge_cli.is_none());
        assert!(seats3.judged().is_empty(), "{:?}", seats3.judged());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (codex r2/r3, P1) The binary an author ACTUALLY ran is excluded: a creator dispatched as
    /// `copilot` with an agy invocation (recorded at dispatch, kept across a reassign), or this
    /// unit launched under a QUOTED agy path, leaves agy no fallback judge; work whose author has
    /// no recorded binary gets no fallback; a quoted fallback invocation is still agy; and any
    /// instance of a benched CLI is benched.
    #[test]
    fn an_authors_actual_binary_is_excluded_even_under_another_key_or_a_quoted_path() {
        let dir = tmp("launched");
        let seats = Seats::new(vec![]);
        let runner: Arc<dyn StepRunner> = seats.clone();
        let mut input = check_unit(&dir);
        input.unit.authored_by = Vec::new();
        let authors = vec!["copilot".to_string(), "claude".to_string()];
        // The build ran copilot-as-agy, then was reassigned to claude: both binaries recorded.
        let binaries = vec!["agy".to_string(), "claude".to_string()];
        let (_, v, _) = run_unit_and_judge_with_launches(
            &runner,
            &input,
            &|_| {},
            &registry(),
            &run_roster(),
            &worktree_bench(),
            &fallback_pool(),
            &authors,
            Some(&binaries),
        );
        assert!(v.expect("hold").judge_cli.is_none());
        assert!(seats.judged().is_empty(), "{:?}", seats.judged());
        // An author whose binary was never recorded: no fallback.
        let (_, v0, _) = run_unit_and_judge_with_launches(
            &runner,
            &input,
            &|_| {},
            &registry(),
            &run_roster(),
            &worktree_bench(),
            &fallback_pool(),
            &authors,
            None,
        );
        assert!(v0.expect("hold").judge_cli.is_none());
        assert!(seats.judged().is_empty(), "{:?}", seats.judged());
        // This unit dispatched under a QUOTED agy path (with a space): still agy.
        let mut quoted = check_unit(&dir);
        quoted.unit.assigned_invocation =
            Some("\"/Applications/Anti Gravity/bin/agy\" -p {PROMPT}".to_string());
        let (_, v2, _) = run_unit_and_judge_with_fallback(
            &runner,
            &quoted,
            &|_| {},
            &registry(),
            &run_roster(),
            &worktree_bench(),
            &fallback_pool(),
            &[],
        );
        assert!(v2.expect("hold").judge_cli.is_none());
        assert!(seats.judged().is_empty(), "{:?}", seats.judged());
        // A QUOTED fallback invocation is agy too: an agy author excludes it.
        let mut qpool = fallback_pool();
        qpool[1].headless_invocation = "\"/opt/Anti Gravity/agy\" -p {PROMPT}".into();
        let reg = registry();
        let c = fallback_candidates(&qpool, &reg, &["pi"], &["agy".to_string()], &[], &[])
            .expect("known parties");
        assert!(c.iter().all(|s| s.key != "agy"), "{c:?}");
        // Any instance of a benched CLI is benched, both ways round.
        let mut inst = seat("claude#2", "claude -p {PROMPT}");
        inst.enabled_for_council = false;
        let none = fallback_candidates(
            std::slice::from_ref(&inst),
            &reg,
            &["pi"],
            &[],
            &["claude".into()],
            &[],
        )
        .expect("known parties");
        assert!(none.is_empty(), "{none:?}");
        let none2 = fallback_candidates(
            std::slice::from_ref(&inst),
            &reg,
            &["pi"],
            &[],
            &["claude#1".into()],
            &[],
        )
        .expect("known parties");
        assert!(none2.is_empty(), "{none2:?}");
        // The 59232ebc shape with its recorded binary (claude built it): agy still judges.
        let built = vec!["claude".to_string()];
        let (_, v4, _) = run_unit_and_judge_with_launches(
            &runner,
            &check_unit(&dir),
            &|_| {},
            &registry(),
            &run_roster(),
            &worktree_bench(),
            &fallback_pool(),
            &["claude".to_string()],
            Some(&built),
        );
        assert_eq!(v4.expect("judged").judge_cli.as_deref(), Some("agy"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (codex r3) The authors' binaries come from the per-dispatch record, which a reassign
    /// never clears; a unit with authors but no record (persisted before it) is unknown.
    #[test]
    fn the_authors_binaries_are_the_dispatch_record() {
        use crate::domain::{StageKind, WorkUnit};
        let mut build = WorkUnit::pending("r:fix", "r", 1, "fix");
        build.stage = StageKind::Build;
        build.assigned_cli = Some("claude".into()); // reassigned from copilot; invocation cleared
        build.authored_by = vec!["copilot".into(), "claude".into()];
        build.authored_binaries = vec!["agy".into(), "claude".into()];
        let mut planned = WorkUnit::pending("r:later", "r", 2, "never dispatched");
        planned.stage = StageKind::Build;
        planned.assigned_cli = Some("pi".into());
        let check = WorkUnit::pending("r:check", "r", 3, "check");
        let units = vec![build.clone(), planned, check];
        assert_eq!(
            crate::pipeline::work_author_binaries(&units, 3),
            Some(vec!["agy".to_string(), "claude".to_string()])
        );
        // (codex r5) A Creator-role unit of another stage is an author for the fallback: its
        // recorded binary counts, and one dispatched with none recorded is unknown.
        let mut test_creator = WorkUnit::pending("r:test", "r", 2, "write the tests");
        test_creator.stage = StageKind::Test;
        test_creator.role = crate::workflow::PhaseRole::Creator;
        test_creator.assigned_cli = Some("copilot".into());
        test_creator.authored_binaries = vec!["agy".into()];
        let with_test = vec![
            test_creator.clone(),
            WorkUnit::pending("r:c", "r", 3, "check"),
        ];
        assert_eq!(
            crate::pipeline::work_author_binaries(&with_test, 3),
            Some(vec!["agy".to_string()])
        );
        assert!(
            crate::pipeline::fallback_work_authors(&with_test, 3).contains(&"copilot".to_string())
        );
        // (codex r7) A floor fix recorded on an earlier evaluator unit is an author too.
        let mut reviewed = WorkUnit::pending("r:review", "r", 2, "review");
        reviewed.stage = StageKind::Review;
        reviewed.role = crate::workflow::PhaseRole::Evaluator;
        reviewed.authored_by = vec!["copilot".into()];
        reviewed.authored_binaries = vec!["copilot".into(), "agy".into()];
        let with_fix = vec![reviewed, WorkUnit::pending("r:c", "r", 3, "check")];
        assert_eq!(
            crate::pipeline::work_author_binaries(&with_fix, 3),
            Some(vec!["copilot".to_string(), "agy".to_string()])
        );
        assert!(
            crate::pipeline::fallback_work_authors(&with_fix, 3).contains(&"copilot".to_string())
        );
        test_creator.authored_binaries.clear();
        test_creator.last_attempt = Some(0);
        assert_eq!(
            crate::pipeline::work_author_binaries(&[test_creator], 3),
            None
        );
        let mut legacy = build;
        legacy.authored_binaries.clear();
        assert_eq!(
            crate::pipeline::work_author_binaries(std::slice::from_ref(&legacy), 3),
            None
        );
        // (codex r4) A later dispatch of that legacy unit never makes its history look complete.
        assert!(crate::domain::stamp_author(
            &mut legacy,
            "pi".into(),
            vec!["pi".into()]
        ));
        assert_eq!(
            legacy.authored_binaries,
            vec![
                crate::domain::UNKNOWN_AUTHOR_BINARY.to_string(),
                "pi".to_string()
            ]
        );
        assert_eq!(crate::pipeline::work_author_binaries(&[legacy], 3), None);
        // A fresh unit's first dispatch records seat and binary, nothing unknown.
        let mut fresh = WorkUnit::pending("r:new", "r", 1, "fix");
        assert!(crate::domain::stamp_author(
            &mut fresh,
            "copilot".into(),
            vec!["agy".into()]
        ));
        assert_eq!(fresh.authored_binaries, vec!["agy".to_string()]);
        assert!(!crate::domain::stamp_author(
            &mut fresh,
            "copilot".into(),
            vec!["agy".into()]
        ));
        // (codex r6) A non-build Creator dispatched before the record: its next stamp keeps the
        // unknown mark, so a reassign never makes that history look complete.
        let mut creator = WorkUnit::pending("r:t", "r", 2, "tests");
        assert!(crate::domain::stamp_author_binaries(
            &mut creator,
            true,
            vec!["pi".into()]
        ));
        assert_eq!(
            creator.authored_binaries,
            vec![
                crate::domain::UNKNOWN_AUTHOR_BINARY.to_string(),
                "pi".to_string()
            ]
        );
    }

    /// (codex r6, P1) A party is excluded by EVERY carrier its record may run — its invocation,
    /// its `binary` field and its ACP adapter — so a seat keyed `copilot` whose record runs claude
    /// leaves claude no fallback.
    #[test]
    fn a_party_is_excluded_by_every_carrier_its_record_runs() {
        let mut odd = seat("copilot", "copilot -p {PROMPT}");
        odd.binary = "claude".into();
        let ids = record_identities(&odd);
        assert!(ids.contains(&"copilot".to_string()) && ids.contains(&"claude".to_string()));
        let mut acp = seat("copilot", "copilot -p {PROMPT}");
        acp.acp = crate::registry_roster()
            .into_iter()
            .find(|c| c.key == "claude")
            .and_then(|c| c.acp);
        if acp.acp.is_some() {
            assert!(record_identities(&acp).contains(&"claude".to_string()));
        }
        let mut reg = registry();
        reg.retain(|c| c.key != "copilot");
        reg.push(odd);
        let cands = fallback_candidates(&fallback_pool(), &reg, &["copilot", "pi"], &[], &[], &[])
            .expect("known parties");
        assert!(cands.iter().all(|c| c.key != "claude"), "{cands:?}");
        assert!(cands.iter().any(|c| c.key == "agy"), "{cands:?}");
    }

    /// (codex r4, P1/P2) A Build unit's OWN recorded binaries are excluded from its fallback
    /// judge (it ran copilot-as-agy, then was reassigned to claude), an unknown own history holds,
    /// and no instance of a party's CLI is a fallback whatever it invokes.
    #[test]
    fn a_units_own_author_binaries_and_party_instances_are_excluded() {
        let dir = tmp("own");
        let seats = Seats::new(vec![]);
        let runner: Arc<dyn StepRunner> = seats.clone();
        let mut build = check_unit(&dir);
        build.unit.assigned_cli = Some("claude".into());
        build.unit.authored_by = vec!["copilot".into(), "claude".into()];
        build.unit.authored_binaries = vec!["agy".into(), "claude".into()];
        // pi is launch-excluded from judging, so codex (benched) was the only preferred judge.
        build.unit.exclude_seats = vec!["pi".into()];
        let (_, v, _) = run_unit_and_judge_with_fallback(
            &runner,
            &build,
            &|_| {},
            &registry(),
            &run_roster(),
            &worktree_bench(),
            &fallback_pool(),
            &[],
        );
        assert!(v.expect("hold").judge_cli.is_none());
        assert!(seats.judged().is_empty(), "{:?}", seats.judged());
        let mut unknown = build.clone();
        unknown.unit.authored_binaries =
            vec![crate::domain::UNKNOWN_AUTHOR_BINARY.into(), "claude".into()];
        let (_, v2, _) = run_unit_and_judge_with_fallback(
            &runner,
            &unknown,
            &|_| {},
            &registry(),
            &run_roster(),
            &worktree_bench(),
            &fallback_pool(),
            &[],
        );
        assert!(v2.expect("hold").judge_cli.is_none());
        assert!(seats.judged().is_empty(), "{:?}", seats.judged());
        // `claude#2` invoking agy is still claude's instance: never a fallback when claude is a party.
        let mut inst = seat("claude#2", "agy -p {PROMPT}");
        inst.enabled_for_council = false;
        let reg = registry();
        let c = fallback_candidates(
            std::slice::from_ref(&inst),
            &reg,
            &["claude"],
            &[],
            &[],
            &[],
        )
        .expect("known parties");
        assert!(c.is_empty(), "{c:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_fallback_seats_and_the_off_switch() {
        assert_eq!(judge_fallback_keys_from(None), vec!["claude", "agy"]);
        assert_eq!(available_fallback_keys(None, true), vec!["claude"]);
        assert!(available_fallback_keys(Some("agy"), true).is_empty());
        assert_eq!(available_fallback_keys(Some("agy"), false), vec!["agy"]);
        assert!(judge_fallback_keys_from(Some("")).is_empty());
        assert!(judge_fallback_keys_from(Some(" off ")).is_empty());
        assert_eq!(
            judge_fallback_keys_from(Some("agy, claude")),
            vec!["agy", "claude"]
        );
        // (codex r5) Only the ruling's seats: another key is ignored.
        assert_eq!(judge_fallback_keys_from(Some("reviewer, agy")), vec!["agy"]);
        // (codex r5) A record must run its key's CLI on every carrier.
        let claude = seat("claude", "claude -p {PROMPT}");
        assert!(record_runs_its_key(&claude));
        let mut odd = claude.clone();
        odd.headless_invocation = "agy -p {PROMPT}".into();
        assert!(!record_runs_its_key(&odd), "invocation runs another CLI");
        let mut odd2 = claude.clone();
        odd2.binary = "agy".into();
        assert!(!record_runs_its_key(&odd2), "binary names another CLI");
        let mut acp = claude.clone();
        acp.acp = crate::registry_roster()
            .into_iter()
            .find(|c| c.key == "claude")
            .and_then(|c| c.acp);
        assert!(record_runs_its_key(&acp), "claude-agent-acp runs claude");
        if let Some(a) = acp.acp.as_mut() {
            a.binary = "agy-acp".into();
            assert!(!record_runs_its_key(&acp), "an ACP adapter of another CLI");
        }
        assert_eq!(
            short_reason(crate::distribute::CODEX_WORKTREE_BENCH),
            "codex cannot work in this run's worktree on this host"
        );
        assert_eq!(short_reason("not_logged_in"), "not_logged_in");
        // A fallback candidate never shares an author's identity, even under another key.
        let mut alias = seat("agy", "claude -p {PROMPT}");
        alias.enabled_for_council = false;
        let ids = vec!["claude".to_string()];
        let reg = registry();
        assert_eq!(
            fallback_candidates(&[alias], &reg, &["claude"], &ids, &[], &[]).map(|c| c.len()),
            Some(0)
        );
        // …nor a seat benched under an instance key.
        let c = seat("claude", "claude -p {PROMPT}");
        assert_eq!(
            fallback_candidates(
                std::slice::from_ref(&c),
                &reg,
                &["pi"],
                &[],
                &["claude#2".into()],
                &[]
            )
            .map(|c| c.len()),
            Some(0)
        );
        // (codex r1) A party whose key names no registry seat has an unknown binary: no fallback.
        assert!(fallback_candidates(&[c], &reg, &["writer"], &[], &[], &[]).is_none());
    }

    /// core#954: an EVALUATOR unit (claude, also the validator author) checks the work codex
    /// built, under a pinned validator. `roster` is the run's seats.
    fn evaluator_unit(dir: &std::path::Path) -> StepInput {
        let mut input = check_unit(dir);
        input.unit.assigned_cli = Some("claude".into());
        input.unit.authored_by = Vec::new();
        input.unit.authored_binaries = Vec::new();
        input.unit.role = crate::workflow::PhaseRole::Evaluator;
        input
    }

    fn judge_954(
        input: &StepInput,
        run: &[&str],
        work_authors: &[String],
    ) -> (Arc<Seats>, crate::validator::AgentVerdict, Vec<String>) {
        judge_954_with(input, run, work_authors, &[], vec![])
    }

    fn judge_954_with(
        input: &StepInput,
        run: &[&str],
        work_authors: &[String],
        binaries: &[String],
        answers: Vec<(&'static str, StepStatus, &'static str)>,
    ) -> (Arc<Seats>, crate::validator::AgentVerdict, Vec<String>) {
        let seats = Seats::new(answers);
        let runner: Arc<dyn StepRunner> = seats.clone();
        let deltas: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let d2 = deltas.clone();
        let sink = move |c: &str| d2.lock().unwrap().push(c.to_string());
        let run: Vec<String> = run.iter().map(|s| s.to_string()).collect();
        let (_, v, _) = run_unit_and_judge_with_launches(
            &runner,
            input,
            &sink,
            &registry(),
            &run,
            &[],
            &fallback_pool(),
            work_authors,
            Some(binaries),
        );
        let deltas = deltas.lock().unwrap().clone();
        (seats, v.expect("a pinned judge ruled"), deltas)
    }

    /// core#954 (codex r1): a creator dispatched as `copilot` that actually RAN codex's binary —
    /// codex is the creator too, and never judges while pi can.
    #[test]
    fn core_954_a_seat_running_a_creators_recorded_binary_does_not_judge() {
        let dir = tmp("954-bin");
        let input = evaluator_unit(&dir);
        let (seats, v, _) = judge_954_with(
            &input,
            &["claude", "codex", "pi", "copilot"],
            &["copilot".into()],
            &["codex".into()],
            vec![],
        );
        assert_eq!(seats.judged(), vec!["pi".to_string()], "{v:?}");
        assert!(v.judge_fallback.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// core#954 (codex r1): the creator fallback that answered without a verdict holds the gate
    /// AND is disclosed (as a fallback seat's verdict-less answer is).
    #[test]
    fn core_954_a_creator_judge_without_a_verdict_is_still_disclosed() {
        let dir = tmp("954-nv");
        let input = evaluator_unit(&dir);
        let (_, v, _) = judge_954_with(
            &input,
            &["claude", "codex"],
            &["codex".into()],
            &[],
            vec![(
                "codex",
                StepStatus::Ok,
                "I looked at it and it seems reasonable.",
            )],
        );
        assert!(!v.pass && v.seat_failure.is_some(), "{v:?}");
        let fb = v.judge_fallback.as_ref().expect("disclosed");
        assert_eq!(fb.seat, "codex");
        assert!(fb.label.contains("creator fallback"), "{}", fb.label);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// core#954: the run's own judge rotation never seats the work's creator on an evaluator
    /// unit's gate while another eligible seat exists. Before the fix the rotation (anchored on
    /// claude) picked codex — the seat that built the work judged it.
    #[test]
    fn core_954_an_evaluator_judge_rotation_skips_the_creator_when_a_seat_remains() {
        let dir = tmp("954-three");
        let input = evaluator_unit(&dir);
        let (seats, v, _) = judge_954(&input, &["claude", "codex", "pi"], &["codex".into()]);
        assert_eq!(
            seats.judged(),
            vec!["pi".to_string()],
            "codex built the work"
        );
        assert_eq!(v.judge_cli.as_deref(), Some("pi"));
        assert_eq!(v.judge_distinct, Some(true));
        assert!(
            v.judge_fallback.is_none(),
            "the routine case is not labelled: {v:?}"
        );
        // A non-evaluator unit's rotation is unchanged (the creator is its own assigned seat).
        let mut neutral = evaluator_unit(&dir);
        neutral.unit.role = crate::workflow::PhaseRole::Neutral;
        let (seats, _, _) = judge_954(&neutral, &["claude", "codex", "pi"], &["codex".into()]);
        assert_eq!(seats.judged(), vec!["codex".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// core#954: with no eligible seat distinct from the creators (a two-seat run), the rotation
    /// judges as before — and says so: a `creator fallback` disclosure on the verdict (the gate,
    /// its receipt and the delivery receipt carry it), `judgeDistinct: false`, and a line in the
    /// run's live output. Never silent.
    #[test]
    fn core_954_a_two_seat_run_falls_back_to_the_creator_judge_disclosed() {
        let dir = tmp("954-two");
        let input = evaluator_unit(&dir);
        let (seats, v, deltas) = judge_954(&input, &["claude", "codex"], &["codex".into()]);
        assert_eq!(seats.judged(), vec!["codex".to_string()]);
        assert_eq!(v.judge_cli.as_deref(), Some("codex"));
        assert_eq!(v.judge_distinct, Some(false));
        let fb = v.judge_fallback.as_ref().expect("disclosed");
        assert_eq!(fb.seat, "codex");
        assert!(fb.preferred.is_empty());
        assert_eq!(
            fb.label,
            "judge: codex (creator fallback; no eligible judge seat distinct from the work's \
             creators [codex])"
        );
        assert!(
            deltas.iter().any(|d| d == &format!("\n{}\n", fb.label)),
            "{deltas:?}"
        );
        // (rig run 1d372696) The judge's run is said on the unit's stream as it starts, so the
        // hand-off to floor gap is never silent.
        assert!(
            deltas
                .iter()
                .any(|d| d.contains(&format!("{JUDGE_NOTE} — 0 min"))),
            "{deltas:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
#[path = "cli_runner_rule_check_tests.rs"]
mod rule_check_seat_tests;

#[cfg(test)]
mod verdict_completes_the_turn_tests {
    use super::*;

    fn out(status: StepStatus, text: &str) -> StepOutput {
        StepOutput {
            run_id: "r".into(),
            unit_ix: 0,
            attempt: 0,
            output: text.into(),
            status,
            usage: None,
            files: Vec::new(),
            tools: Vec::new(),
            governed: false,
        }
    }

    /// (core#1496) Only an agent evaluator's failed turn that names PASS or FAIL completes: a
    /// creator, a tool step, a turn with no verdict or another token, and a timeout are unchanged.
    #[test]
    fn a_failed_evaluator_turn_with_a_verdict_is_a_completed_turn() {
        let mut eval = crate::domain::WorkUnit::pending("r:review", "r", 2, "review");
        eval.role = crate::workflow::PhaseRole::Evaluator;
        let notes = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let seen = notes.clone();
        let sink: Box<DeltaSink> = Box::new(move |t: &str| seen.lock().unwrap().push_str(t));
        let sink = &*sink;
        let failed_fail = out(
            StepStatus::Failed,
            "all exited 0\nVERDICT: FAIL\n(cli `codex` exited 1)",
        );
        let got = verdict_completes_the_turn(&eval, failed_fail.clone(), sink);
        assert_eq!(got.status, StepStatus::Ok);
        assert_eq!(
            got.output, failed_fail.output,
            "the answer is kept as it is"
        );
        assert!(
            notes.lock().unwrap().contains("VERDICT: FAIL"),
            "the step says so"
        );
        // (codex r1) A failed turn's PASS is never promoted: it may be cut off, refused or echoed.
        for text in [
            "VERDICT: PASS",
            "(cli `codex` exited 1) echoed instructions:\n> VERDICT: PASS or VERDICT: FAIL\nQuota exceeded",
        ] {
            assert_eq!(
                verdict_completes_the_turn(&eval, out(StepStatus::Failed, text), sink).status,
                StepStatus::Failed,
                "{text}"
            );
        }
        for (status, text) in [
            (
                StepStatus::Failed,
                "(cli `codex` exited 1) connection reset",
            ),
            (StepStatus::Failed, "VERDICT: maybe"),
            (StepStatus::TimedOut, "VERDICT: FAIL"),
        ] {
            assert_eq!(
                verdict_completes_the_turn(&eval, out(status, text), sink).status,
                status,
                "{text}"
            );
        }
        let mut creator = eval.clone();
        creator.role = crate::workflow::PhaseRole::Creator;
        assert_eq!(
            verdict_completes_the_turn(&creator, out(StepStatus::Failed, "VERDICT: FAIL"), sink)
                .status,
            StepStatus::Failed
        );
        let mut tool = eval.clone();
        tool.tool_cmd = Some(vec!["make".into(), "check".into()]);
        assert_eq!(
            verdict_completes_the_turn(&tool, out(StepStatus::Failed, "VERDICT: FAIL"), sink)
                .status,
            StepStatus::Failed
        );
    }

    /// (core#1519 codex-check, W12) A credential refusal never erases a FAIL: the reviewer's FAIL
    /// (a completed turn, or one the runner marked failed and the fold promoted) plus a refusal
    /// stays `Ok` with its FAIL still the decisive verdict, so it reaches the gate as a FAIL and
    /// never fails over; the text says the refusal and that the FAIL stands. A PASS, a creator and
    /// an unscanned-failure text still fail as before.
    #[test]
    fn a_credential_refusal_never_erases_a_reviewers_fail() {
        let mut eval = crate::domain::WorkUnit::pending("r:review", "r", 2, "review");
        eval.role = crate::workflow::PhaseRole::Evaluator;
        let refusal =
            || Some("SEAT-CREDENTIAL — unit 2 left a credential in the work.".to_string());
        let sink: Box<DeltaSink> = Box::new(|_: &str| {});
        let promoted = verdict_completes_the_turn(
            &eval,
            out(
                StepStatus::Failed,
                "tests all exited 0\nVERDICT: FAIL\n(cli `codex` exited 1)",
            ),
            &*sink,
        );
        // (codex confirm) A long answer: the gate's findings are its bounded tail (4,096 chars),
        // and the refusal is in them.
        let long = format!("{}VERDICT: FAIL", "finding line\n".repeat(1000));
        for fail in [
            out(StepStatus::Ok, "finding: x\nVERDICT: FAIL"),
            promoted,
            out(StepStatus::Ok, &long),
        ] {
            let got = with_credential_refusal(&eval, fail, refusal());
            assert_eq!(got.status, StepStatus::Ok, "{}", got.output);
            assert!(evaluator_says_fail(&eval, &got.output), "{}", got.output);
            let v = crate::validator::parse_evaluator_verdict(&got.output);
            assert!(!v.pass);
            assert!(
                v.findings.contains("SEAT-CREDENTIAL")
                    && v.findings.contains("FAIL above still stands"),
                "the gate's findings carry the refusal: {}",
                v.findings
            );
        }
        let pass = with_credential_refusal(&eval, out(StepStatus::Ok, "VERDICT: PASS"), refusal());
        assert_eq!(pass.status, StepStatus::Failed);
        assert!(!pass.output.contains("still stands"));
        let mut creator = eval.clone();
        creator.role = crate::workflow::PhaseRole::Creator;
        let made =
            with_credential_refusal(&creator, out(StepStatus::Ok, "VERDICT: FAIL"), refusal());
        assert_eq!(made.status, StepStatus::Failed);
        let clean = with_credential_refusal(&eval, out(StepStatus::Ok, "VERDICT: FAIL"), None);
        assert_eq!(clean.output, "VERDICT: FAIL");
    }
}

#[cfg(test)]
mod solo_judge_tests {
    use super::solo_skips_agent_judge;
    use crate::validator::DeterministicValidator;

    fn custom() -> DeterministicValidator {
        DeterministicValidator {
            criterion: "the seat wrote a changelog line".into(),
            script: "grep -q changelog CHANGELOG.md".into(),
            approved: true,
        }
    }

    /// Only the exact built-in default evidence-floor pin loses its agent half, and only on the admitted solo turn with no re-judge.
    #[test]
    fn the_solo_turn_drops_only_the_builtin_floors_agent_judge() {
        let floor = crate::builtin_floors::evidence_floor_validator();
        let floor = DeterministicValidator {
            approved: true,
            ..floor
        };
        assert!(solo_skips_agent_judge(true, false, Some(&floor)));
        // The operator's explicit re-judge keeps the judge.
        assert!(!solo_skips_agent_judge(true, true, Some(&floor)));
        // A custom pinned reviewer keeps its judge, as does a pin that is not approved.
        assert!(!solo_skips_agent_judge(true, false, Some(&custom())));
        assert!(!solo_skips_agent_judge(
            true,
            false,
            Some(&DeterministicValidator {
                approved: false,
                ..crate::builtin_floors::evidence_floor_validator()
            })
        ));
        // The ordinary turn, the publish and every other run: unchanged.
        assert!(!solo_skips_agent_judge(false, false, Some(&floor)));
        // No validator: nothing to drop.
        assert!(!solo_skips_agent_judge(true, false, None));
    }
}
