//! WORKFLOW — the typed, ordered, resumable, multi-stage run primitive (the orchestrator spine).
//!
//! Stub in P0; built out in P1+ (see `ORCHESTRATOR.md`). This module will own `WorkflowDef`,
//! `StageSpec`, `StageKind` (Recon | AdversarialReview | FunctionalTest | Build | Custom),
//! `GateSpec` (the typed, *clearable* human-confirm gate), `Run`, and `Cursor` — the methodology
//! types live in CORE, keeping wicked-orchestration lane-disjoint (it learns only a generic
//! `AwaitingConfirmation` status, not `StageKind` or governance).
//!
//! ## Locked decision — phase ownership (recorded P0, enforced P1)
//!
//! There is exactly ONE opener of orchestration phases: the run engine's `advance()` step. The
//! execute backend is **phase-pure** — it receives an already-open phase, runs the unit's work, and
//! reports status back via a `StepResult`; it must never call `Phase::open` itself. This removes the
//! double-open collision between `advance()` and the execute path, and it is why the gate-hook drain
//! ([`crate::gate_hook::apply_hook_decisions`]) only *resolves* a gate rather than owning phases (its
//! P0 open-if-absent shim exists solely so a standalone veto is observable before the engine lands).
//!
//! And exactly ONE "which stage" cursor: `Workflow.current_index` in wicked-orchestration. The run's
//! own cursor stores only sub-stage detail (`unit_ix`, `exec_phase`, `attempt`); `stage_ix` is always
//! read from the workflow node — no second cursor, no drift.

use crate::domain::WorkUnit;
use crate::scope::EntityMode;

/// Output from a prior completed unit, injected into the current unit's ACP context so a phase sees
/// the work it builds on. Actor-populated (store read on the actor thread); the worker never queries
/// the store (single-writer invariant).
///
/// Selection is `actor::prior_context_label`: a prior qualifies either because this unit's
/// [`WorkUnit::depends_on`] names its phase (the def's DECLARED handoff — FINDING-024) or because it
/// ran on a DIFFERENT CLI (no conversational state can be shared, so it must be passed explicitly).
/// The two are unioned; the declared path is why this is **no longer cross-CLI-only**.
#[derive(Debug, Clone)]
pub struct PriorUnitOutput {
    /// Human-readable label for the context block. `[codex — unit 2]` for a cross-CLI carry-over;
    /// ``[claude — unit 2 — depends_on `build`]`` when the def declared the dependency, so an
    /// operator can tell the two apart in the transcript without diffing the def.
    pub label: String,
    /// The unit's produced work output.
    pub output: String,
}

/// Everything a worker needs to do one unit's *slow* work, pre-loaded by the actor so the worker
/// holds **no store handle** (the single-writer invariant). In P1 the slow work is the stub; P4a's
/// real backend runs the wrapped-CLI subprocess against `workdir`.
/// (DES-ASK-TEAM-CHAT-001 §4.4, ASK-K1b) The wall budget one unit turn runs under: the carrier's
/// ceiling (`WICKED_UNIT_TIMEOUT_SECS`, read when the turn starts) lowered to the unit's own
/// `budget_secs` when its phase set one. A step may only LOWER the ceiling — `budget_secs` is
/// TightenOnly on the plan — so this is `min`, never a raise. Shared by every carrier.
pub fn effective_timeout(
    ceiling: std::time::Duration,
    budget_secs: Option<u64>,
) -> std::time::Duration {
    match budget_secs {
        Some(b) => ceiling.min(std::time::Duration::from_secs(b)),
        None => ceiling,
    }
}

/// The environment variable naming the engine's per-turn wall ceiling, in seconds.
pub const UNIT_TIMEOUT_ENV: &str = "WICKED_UNIT_TIMEOUT_SECS";

/// The default per-turn ceiling when [`UNIT_TIMEOUT_ENV`] is unset or unparsable: two hours.
/// Real governed turns (a repo's full test suite under load) commonly exceed 15 minutes.
pub const UNIT_TIMEOUT_DEFAULT_SECS: u64 = 7200;

/// The engine's per-turn wall ceiling as the daemon's environment sets it — the ONE reading every
/// carrier (wrapped CLI, persistent PTY, ACP) constructs with, and the one the actor names when a
/// turn hits it (core#744: the ceiling that fired must be spelled out to the operator, so it is
/// read in one place and spelled one way).
pub fn unit_timeout_ceiling() -> std::time::Duration {
    let secs = std::env::var(UNIT_TIMEOUT_ENV)
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(UNIT_TIMEOUT_DEFAULT_SECS);
    std::time::Duration::from_secs(secs)
}

/// (core#744) Which bound a unit's turn actually ran under, in the operator's words: the plan
/// step's `budget_secs` when it was the tighter of the two, else the daemon's ceiling — with the
/// seconds it amounted to. `(seconds, budget_bound)`.
pub fn binding_timeout(ceiling: std::time::Duration, budget_secs: Option<u64>) -> (u64, bool) {
    let effective = effective_timeout(ceiling, budget_secs);
    let budget_bound = budget_secs.is_some_and(|b| std::time::Duration::from_secs(b) < ceiling);
    (effective.as_secs(), budget_bound)
}

/// Spell a wall ceiling for a human: `2 h`, `1 h 30 min`, `45 min`, `90 s`.
pub fn spell_secs(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    match (h, m, s) {
        (0, 0, s) => format!("{s} s"),
        (0, m, 0) => format!("{m} min"),
        (0, m, s) => format!("{m} min {s} s"),
        (h, 0, 0) => format!("{h} h"),
        (h, m, _) => format!("{h} h {m} min"),
    }
}

#[derive(Debug, Clone)]
pub struct StepInput {
    pub run_id: String,
    /// Which unit (index into the session's ordered units) this step runs.
    pub unit_ix: usize,
    /// Retry attempt — folded into event ids so a retried step is not deduped as a no-op (P2).
    pub attempt: u32,
    pub unit: WorkUnit,
    pub workflow_id: String,
    pub entity_mode: EntityMode,
    /// The git worktree to run in (set when the run targets a registered repo, P3). `None` ⇒ the
    /// runner uses its own default cwd. The real wrapped-CLI backend (P4a) runs the subprocess here.
    pub workdir: Option<std::path::PathBuf>,
    /// The run's recorded base, used by the worker's write-set check.
    pub base_commit: Option<String>,
    /// GOVERNANCE OPT-IN (DES-OUTGOV-003 §4). `Some` ⇒ a GOVERNED campaign unit: the wrapped-CLI
    /// launcher injects the `PreToolUse` gate-hook (input governance) + sets the decisions/store env, so
    /// the CLI's tool-calls are governed and a deny folds into the unit gate. `None` ⇒ an UNGOVERNED
    /// invocation — the engine's OWN internal agent-judge / validator-authoring `claude` calls, which
    /// must never self-govern against an empty scope. `None` is the unambiguous ungoverned signal
    /// (distinct from a governed unit that merely has an empty scope).
    pub governance: Option<GovernanceContext>,
    /// Completed outputs from earlier units in the same run, injected as additional prompt blocks by
    /// the ACP runner. Populated when this unit's [`WorkUnit::depends_on`] names the prior's phase
    /// (the DECLARED handoff) **or** the prior ran on a different CLI — see [`PriorUnitOutput`].
    /// Empty for prose-planned runs with a single CLI (nothing declares a dependency and no CLI
    /// boundary is crossed) and for non-ACP fallback paths. Actor-populated so the worker holds no
    /// store handle (single-writer invariant).
    pub prior_outputs: Vec<PriorUnitOutput>,
    // ── ACP elicitation (DES-002) ────────────────────────────────────────────────────────────────
    /// Epoch the actor allocated for ACP elicitation on this unit (`0` = no elicitation, local
    /// path, or non-ACP runner). The `EpochCleanup` RAII guard uses this to call `cleanup_run`
    /// at the right epoch even after a panic.
    pub elicitation_epoch: u64,
    /// Process-generation token minted at `actor::run` entry for this Core instance. Threaded
    /// through to `DispatchedTask` on the bus so the bus consumer can discard completions that
    /// belong to a different Core restart (stale-result guard).
    pub process_gen: Option<uuid::Uuid>,
    /// Per-run monotonic launch sequence number. Incremented at every `begin_launch` call.
    /// Used together with `process_gen` as the bus dedup key and stale-completion guard.
    /// An internal one-shot judge inherits the asking run's sequence so reassignment can cancel it.
    pub launch_seq: u64,
    /// Every `skill_ref` the RUN's plan names (deduplicated), computed by the actor from the
    /// session's units before dispatch (core#396). The runner refuses the launch when any is
    /// missing from the skills snapshot — before the FIRST unit runs, not at the unit that needed
    /// it — so a run never does three phases of work to fail at the fourth's missing method
    /// (`skills_snapshot::admit_unit`). Empty for a directly-constructed input (engine-internal
    /// judge/validator sessions, tests): the runner then admits the unit on its own `skill_ref`.
    pub required_skills: Vec<String>,
}

/// The governance context threaded to a GOVERNED wrapped-CLI unit (DES-OUTGOV-003 §4). Carries the
/// store paths the worker cannot derive from a [`StepInput`] (the worker holds no store handle); the
/// hook's `scope` (`resolve_scope`), `phase` (`unit-{ord}`), and the decisions-log path are all derived
/// from the `StepInput`'s own fields. `Serialize`/`Deserialize` so it survives the exec-mediation bus
/// round-trip on `DispatchedTask`.
///
/// The two paths are DIFFERENT STORES ON PURPOSE and must never be collapsed back into one
/// (FINDING-067). `db_path` is the platform's operational store — every run, unit, phase, policy and
/// repo registration in it — and only the gate-hook reads it, through `open_store_ro`. The worker's own
/// tools get `code_graph_db`, a per-repo graph they may freely write. Handing a worker a writable handle
/// to `db_path` cost the platform its entire operational state once already: a governed worker asked to
/// recon its repo pointed the estate indexer at the store it had been given, and the indexer's
/// delete-sweep — "remove nodes whose file is no longer on disk" — deleted all 833 operational nodes,
/// since `agent_session/<id>` and friends are synthetic locations that never existed on disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GovernanceContext {
    /// ABSOLUTE filesystem path of the estate SQLite store the gate-hook subprocess opens to read
    /// policies (never `:memory:` — an in-memory store cannot cross processes — nor `postgres://`,
    /// which the SQLite-only hook cannot open; the launcher only sets this for a file-backed store).
    ///
    /// GATE-HOOK ONLY. Never hand this path to anything the worker controls.
    pub db_path: String,
    /// ABSOLUTE path of the code graph the worker's own estate MCP server opens — the one store it is
    /// allowed to write. `None` ⇒ the run targets no registered repo, or that repo has never been
    /// indexed, and the launcher then injects NO estate MCP at all rather than substituting
    /// [`Self::db_path`] or pointing at a database nothing has written (FINDING-069).
    ///
    /// TWO STORES CAN APPEAR HERE, and `actor::run_code_graph_db` chooses between them:
    /// - the REPO-LOCAL graph — the default, and the only one before crew#326. Engine-resolved by
    ///   `code_graph::resolved_code_graph_db` (the ONE resolver): `<repo-graph root>/<key>/estate.db`
    ///   under the daemon state home — never a path inside the checkout (core#406; see the ADR in
    ///   `code_graph.rs`);
    /// - the run's PROJECT graph — one co-located database holding every member repo — when the
    ///   launcher bound one and the engine could vouch for it (`actor::project_code_graph_db`).
    ///
    /// The project graph is SHARED: every concurrent run in the project opens the same file, and
    /// this handle is writable. That is a wider blast radius than the repo-local case, where the
    /// worst a worker could do to a graph was to its own repo's — see the write-scope note on
    /// `execute_wrapped::arm_worker_estate_channel` — the `WICKED_ESTATE_DB` the worker child is
    /// handed (D-7, DES-L4 PR-⑦: the one graph hand-off; no CLI-registered estate MCP any more).
    ///
    /// `#[serde(default)]` so a `DispatchedTask` serialized by an older peer still deserializes — as
    /// `None`, i.e. no estate tools, which is the safe reading of "this peer never told me a repo".
    #[serde(default)]
    pub code_graph_db: Option<String>,
    /// ADDITIONAL absolute write roots the LAUNCHER declared for this run's deliverables (core#259)
    /// — e.g. wicked-crew's interactive-draft inbox, where the workflow's contract says the output
    /// file must land. Joined AFTER the unit cwd into `WICKED_WRITE_ROOTS` by the wrapped-CLI
    /// launcher, so `boundary_denial` admits the declared inbox and nothing else. Validated at
    /// launch by [`crate::path_policy::validate_extra_write_roots`]: every root must be absolute
    /// and outside the engine's own config/pin tree — a launcher-declared root must never reopen
    /// the FINDING-098 pin-rewrite escape. Empty (the default, and the deserialization fallback
    /// for tasks from older peers) means the boundary stays exactly the unit cwd.
    #[serde(default)]
    pub extra_write_roots: Vec<String>,
    /// ADDITIONAL absolute READ-ONLY roots the LAUNCHER declared for this run (core#294) — the
    /// read mirror of [`Self::extra_write_roots`], for grounding a run in content it must never
    /// edit (a repo the workflow reads without binding its worktree). Joined into
    /// `WICKED_READ_ROOTS` by the wrapped launcher and into the ACP carrier's
    /// [`crate::gate_hook::BoundaryCtx`] read list — never into any write list, so write
    /// containment is unchanged. Validated at launch by
    /// [`crate::path_policy::validate_extra_read_roots`] (absolute, outside the engine's
    /// config/pin tree). Empty (the default, and the deserialization fallback for tasks from
    /// older peers) means the read boundary stays exactly the evidence-derived assembly.
    #[serde(default)]
    pub extra_read_roots: Vec<String>,
    /// (core#1463) The entries of [`Self::extra_read_roots`] the launcher declared optional: the
    /// container floor may leave one out of a unit's copy-in when it does not fit the caps.
    /// `#[serde(default)]`: a task from an older peer has none (every read root required); empty
    /// is not written, so a task with none serializes exactly as before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional_read_roots: Vec<String>,
    /// Canonical draft root assigned by the actor to a dependent evaluator. The runner must
    /// independently match a read-only mount before it can name the root to OpenCode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_read_root: Option<String>,
    /// The studio PROJECT id this governed run is filed into (`AgentSession::project_id`, BC-79),
    /// when the launch named one. Carried here — beside [`Self::code_graph_db`], which is the
    /// run's project *code graph* — so the per-unit worker-env build can stamp it as
    /// `WICKED_RUN_PROJECT` ([`crate::execute_wrapped::estate_provenance_env`]) for garden's estate
    /// shim to read into `facets.project`, scoping the worker's estate proposals to the run's
    /// project rather than the state-home default. `None` ⇒ a repo-only run (no project): nothing
    /// is stamped and the pre-BC-79 self-derive behaviour is preserved. `#[serde(default)]` so a
    /// `DispatchedTask` from an older peer still deserializes (as `None`).
    #[serde(default)]
    pub project_id: Option<String>,
    /// The registered repo this governed run targets (`AgentSession::repo_ref`), when it has one
    /// (core#1018). Stamped on the worker as `WICKED_RUN_REPO`
    /// ([`crate::execute_wrapped::estate_provenance_env`]) and carried on the unit's MCP binding so
    /// crew's estate relay scopes a container seat's estate calls to the run's repo
    /// ([`crate::mcp_gate::resolve_estate_scope_json`]). `None` ⇒ a repo-less run. `#[serde(default)]`
    /// so a `DispatchedTask` from an older peer still deserializes (as `None`).
    #[serde(default)]
    pub repo_id: Option<String>,
    /// The run-level autonomy (`AgentSession::human_confirm`), from which the unit's MCP posture
    /// mode is read (`mcp_gate::McpMode::of`, DES-MCP-TOOLS-001 operator decision 1). Filled per
    /// unit from the session like the fields above; `#[serde(default)]` (none ⇒ autonomous) so an
    /// older peer's `DispatchedTask` still deserializes.
    #[serde(default)]
    pub human_confirm: crate::domain::HumanConfirm,
    /// (DES-APPS-001 §5.2, K0) The Apps preset the run is (`apps-turn` | `apps-publish`), from the
    /// session's contract (`RunAssurance::apps`), filled per unit like the fields above. `Some` ⇒
    /// every brokered write or destructive MCP call and listing of the unit is denied
    /// (`mcp_gate::RULE_APPS_NO_SOURCE_TOOL`): no agent unit of an Apps run gets a write tool.
    /// `#[serde(default)]` so an older peer's `DispatchedTask` still deserializes (as `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apps: Option<String>,
    /// (core#1043 part 2) The seat layer ids the run's repo turned off
    /// (`RepoEntry::seat_layers_off`), filled per unit at dispatch like `repo_id`: the container
    /// arm leaves them out of the seat image it composes. `#[serde(default)]` (none) so an older
    /// peer's `DispatchedTask` still deserializes; absent on the wire when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seat_layers_off: Vec<String>,
    /// (core#1043 part 3) The run's repo's own seat base image (`RepoEntry::seat_base_image`), filled
    /// per unit at dispatch like `seat_layers_off`: the container arm builds the seat image on it
    /// instead of the daemon's base. `#[serde(default)]` (none) so an older peer's `DispatchedTask`
    /// still deserializes; absent on the wire when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seat_base_image: Option<String>,
    /// (core#2024) The run's repo's own seat memory limit (`RepoEntry::seat_memory`), read at
    /// dispatch; the arm gives the seat pod this limit instead of the daemon's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seat_memory: Option<String>,
}

/// How a worker step finished. P2 wires `Ok`/`Failed`; `Cancelled` lands with real subprocess kill
/// (P4a). A `Failed` step does NOT silently complete the run — the actor surfaces it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StepStatus {
    #[default]
    Ok,
    Failed,
    /// An EXTERNAL stop: the operator's Ctrl-C / `CancelRun`, or the run-terminal cancel token
    /// killing an orphaned worker (crew#277). Somebody asked for this — it must stay final.
    Cancelled,
    /// ACP elicitation reached a terminal state without a human response — deadline expiry,
    /// adapter disconnect, or `Err(Disconnected)` on the resolution channel (DES-002).
    /// Distinct from `Failed` (which enters the `FailureTriageReady` path and can produce
    /// `Retry`). `ElicitationFailed` routes directly to the run-terminal path, bypassing triage.
    ElicitationFailed,
    /// The ENGINE's own turn ceiling elapsed (`WICKED_UNIT_TIMEOUT_SECS`, default 7200s) and the
    /// runner killed the worker — no operator asked for this. Kept apart from `Cancelled` so a
    /// consumer arming automatic stall recovery can key on the platform's own timeout WITHOUT
    /// ever treating an operator's cancel as failover-eligible (run 616c8661: making the ceiling
    /// actionable under the shared `Cancelled` status would let auto-recovery un-cancel a Ctrl-C).
    /// (core#744) The fold does NOT treat it like `Cancelled`: a timed-out unit is Rejected under a
    /// `turn_timeout` denial that names the bound which fired, `stepFailed{failureKind:
    /// "timedOut"}` is emitted, and the run PAUSES at a `failure` gate (approve = re-dispatch as
    /// the next attempt on the same tree, reassign, or reject with the worktree kept) — or, with
    /// no operator in the loop (`HumanConfirm::None`), FAILS (`sessionFailed`). Only `Cancelled`
    /// takes the cancel terminal (`runCancelled`); a team PA step's timeout with another eligible
    /// seat takes the seat failover instead. The silence watchdog remains the earlier lever. The
    /// distinction also rides the wire as `UnitOutputCaptured.step_status == "timed_out"`.
    TimedOut,
}

/// End-of-unit resource usage a runner's `OutputAdapter` parsed from a CLI's
/// structured output (DES-STUDIO-COCKPIT-001 §3 B3). `cost_usd` is `Some` when the CLI reports cost
/// directly (claude's `total_cost_usd`) or a price table resolves it, else `None`. Mid-stream totals are
/// out of scope — this is the end-of-run total. `Serialize`/`Deserialize` so it survives the exec-mediation
/// bus round-trip (`CompletedTask`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Usage {
    /// TOTAL input tokens presented to the model — fresh + cache-read + cache-creation. This is the
    /// number `cost_usd` is billed against (FINDING-058); the cache split below is a breakdown OF it,
    /// not additional tokens.
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Of `input_tokens`, how many were served from the prompt cache (a cache READ — the cheap part).
    /// `0` when the adapter reports no split (e.g. a usage_update notification carries only totals);
    /// the authoritative split arrives on the prompt result. Broken out so per-unit cost is
    /// attributable to cache reuse vs fresh work (FINDING-012).
    #[serde(default)]
    pub cache_read_tokens: u64,
    /// Of `input_tokens`, how many were spent WRITING the cache this turn (cache creation — billed at
    /// a premium). `0` when unreported. See [`Usage::cache_read_tokens`].
    #[serde(default)]
    pub cache_creation_tokens: u64,
    pub cost_usd: Option<f64>,
}

/// The result of a worker step — the unit's produced output. Posted back to the actor, which is the
/// only thing that writes it to the store.
#[derive(Debug, Clone)]
pub struct StepOutput {
    pub run_id: String,
    pub unit_ix: usize,
    pub attempt: u32,
    pub output: String,
    /// Whether the step succeeded. A worker signals failure here instead of encoding it in `output`.
    pub status: StepStatus,
    /// End-of-unit token/cost usage when the runner's adapter parsed it (claude stream-json); `None` for
    /// passthrough seats (DES-STUDIO-COCKPIT-001 §3 B3). Additive — the actor emits `CliUsage` when present.
    pub usage: Option<Usage>,
    /// Data files the unit's CLI touched, from `tool_use` file paths (B4). Empty for passthrough seats.
    pub files: Vec<String>,
    /// Tool NAMES the unit's CLI invoked (`tool_use.name` — Read/Bash/Edit/…), for per-tool
    /// observability (FINDING-046): the actor emits `ToolInvoked` from these for governed AND
    /// ungoverned units, closing the "N tool calls, zero events / operator blind" gap. Empty for
    /// passthrough seats and non-tool runners.
    pub tools: Vec<String>,
    /// Whether the RUNNER armed input governance for this unit (wrote the decisions-log armed marker). Set
    /// only by the wrapped-CLI runner when it injects the PreToolUse gate-hook; `false` for stub/test
    /// runners and ungoverned units. The actor-side fold uses THIS (not unit properties) to decide whether
    /// a missing/erased decisions log is a tamper DENY — so a claude-assigned STUB unit is never
    /// false-denied for a log the wrapped runner never wrote (DES-OUTGOV-003 evidence integrity).
    pub governed: bool,
}

/// Engine-derived EVIDENCE about a finished unit, gathered on the WORKER thread after the seat's
/// work and carried to the gate fold beside the [`StepOutput`] (`Command::ApplyStepResult`, the
/// bus `task.completed` payload). Two instruments today:
///
/// * [`worktree_guard`](Self::worktree_guard) — F-036: for an `executes_code: false` unit of a
///   bound run, whether the tree it worked in is byte-identical to the one it was handed. `None`
///   for an unguarded unit; for a GUARDED one the fold treats `None` as fail-closed (the guard
///   never ran), never as clean.
/// * [`repo_checks`](Self::repo_checks) — F-039: for the def's code-verifying unit, the
///   repository's own checks the engine ran in the worktree, with exit codes and output tails.
///
/// `Default` = nothing gathered — the shape a Tool unit, a failed unit, or a pre-evidence bus
/// payload arrives with. Serde-`default` on every field so older payloads parse.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitEvidence {
    /// (core#1543) The providers this attempt's own launch was observed calling at the seat
    /// gateway, every turn of it; `None`: not fully observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_providers: Option<Vec<String>>,
    /// Full response model of this attempt's own launch, when unambiguous.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_guard: Option<crate::worktree_guard::WorktreeGuardOutcome>,
    /// Run-base paths outside the unit's write set, or why the comparison could not run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_set: Option<crate::worktree_guard::WriteSetReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_checks: Option<crate::repo_checks::RepoChecksReport>,
    /// (core#431, F-433-001) The tree id the repository's own checks CERTIFIED for this unit —
    /// the guard's after-snapshot when the checks passed on a clean evaluator, or the deliver
    /// re-verify's post-check tree. The fold persists it as `AgentSession::verified_tree` when
    /// the unit is approved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_tree: Option<String>,
    /// (core#2124) The commit the deliver phase moved the run's branch onto
    /// ([`crate::deliver_lift::delivered_base`]), read on the deliver unit's thread after its
    /// command ran. The fold records it as `AgentSession::base_commit`, so `WICKED_RUN_BASE` and
    /// the run's diff count only the run's own change. `None` = the branch did not move.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_base: Option<String>,
    /// (core#2131) The run branch's tree after the deliver command ran, when the branch forks
    /// from main at the base the run has after this deliver ([`crate::deliver_lift::delivered_base`]).
    /// The fold appends it to `AgentSession::delivered_trees`. `None` = record nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_tree: Option<String>,
    /// (F-7R2-005, wave 6) Whether this AGENT unit changed the worktree tree it was handed —
    /// judged on the worker thread against the baseline snapshot taken at dispatch (every bound
    /// agent unit now carries one). `Some(true)` arms the DEFAULT repo-checks floor and the judge;
    /// `Some(false)` means nothing to certify; `None` = not judged (an unbound run, a
    /// guarded unit — whose guard owns the comparison — or a pre-wave-6 payload). A `Some(true)`
    /// with no `repo_checks` report denies the agent unit fail-closed at the fold.
    /// For a strict generic Tool-only plan this records retained changes from
    /// the managed run base. Missing evidence cannot establish an unchanged tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_changed: Option<bool>,
    /// (F-7R2-005) WHY no agent judge was convened for a unit that WANTED one (its tree changed
    /// and no pinned validator gated it): "no eligible judge seat distinct from creator `x`
    /// (roster: …; benched: …)". `None` when a judge ran or none was wanted. Rides to
    /// `gateEvaluated.ungatedReason`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge_skipped: Option<String>,
    /// (wave 6, review RT-1) Judge seats that REFUSED with an authentication failure while the
    /// agent judge rotated — the fold benches them for the run (`source: "judge"`) so the next
    /// tree-changing unit does not re-try every dead seat.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub judge_auth_refusals: Vec<String>,
    /// (F-7R3-001) EVERY judge seat that refused while the agent judge rotated, with the
    /// classified cause (`not_logged_in`, `quota_exhausted`, `not_installed`) — the superset of
    /// `judge_auth_refusals`, which keeps its pre-F-7R3-001 meaning (authentication only) so a
    /// reader without this field still benches those. The fold benches each seat here for the
    /// run (`source: "judge"`) under its own reason. Additive: absent on the wire when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub judge_refusals: Vec<JudgeRefusal>,
    /// (DES-TEAMING-002 T5, §8.11) A team unit's attempt snapshot as the worker thread built it:
    /// S's folded ledger, the worker's fail-closed synthesis on the final-pass timeout, or the
    /// local un-teamed snapshot. The actor merges it with its dispatch stamp
    /// ([`crate::team::runner::merge_snapshot`]) — a teamed stamp with no snapshot here folds as
    /// `stream_gap` (pauses). `None` for a non-team unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<crate::domain::UnitTeamSnapshot>,
    /// (DES-QE-EVERY-SEAT §3.5) The isolated QE reviewer's record for this attempt — `None` for a
    /// unit that ran no reviewer turn. The fold persists it on the unit and folds its outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qe_review: Option<crate::domain::QeReview>,
    /// (PRODUCT-WORKS J4) The re-probes this attempt's worker thread ran, before the judge read the
    /// bench, of seats whose QUOTA bench had fallen due ([`crate::seat_bench`]). The actor folds them
    /// first: an answer drops the bench, a refusal re-benches the seat for longer. Absent on the
    /// wire when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bench_reprobes: Vec<crate::seat_bench::BenchReprobe>,
    /// (DES-RULE-CHECK-001 S2) The review unit's rule check this attempt: every steering rule in
    /// force with its verdict. `None` when no check ran (not a review unit, no rule store, no
    /// change against the base).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_check: Option<crate::rule_check::RuleCheckReport>,
    /// (DES-DEMO-RECORD-001 §3.5) A demo Tool's take as the worker thread read it right after the
    /// Tool exited: its verdict file and a sha256 of every file it wrote. The fold passes the unit
    /// only on this receipt (`demo_record::judge`). `None` for every other unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub demo_take: Option<crate::demo_record::DemoTake>,
    /// (DES-EDITOR-CONFORMANCE-HOST) An `editor_conformance` Tool's record as the worker thread read
    /// it right after the Tool exited (bound to the tree before and after). `None` for every other unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor_conformance: Option<crate::editor_conformance::ConformanceRecord>,
    /// (PLAN G12) A `draft_render` Tool's record as the worker thread made it (the bytes it read, hashed,
    /// and what the counter printed). `None` for every other unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_render: Option<crate::draft_render::DraftRenderRecord>,
    /// (core#1390) Whether the unit's worktree is clean (no uncommitted change, no run-branch
    /// commit) right after the step, read on the worker thread so the fold runs no git on the
    /// actor. `None` = not read here; the fold then reads it itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_clean: Option<bool>,
    /// (core#1390) After a FAILED attempt of a unit that carries an author probe: the tree it left,
    /// read on the worker thread through the probe's pinned git dir, for the fold's
    /// unproductive-author retraction. `None` means it was not read here.
    /// For an armed review handoff this also carries the strictly read tree after
    /// a successful edit. Missing evidence leaves adoption undecided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_after_failure: Option<PostStepTree>,
    /// (core#1390) A pre-build unit's phase-scope observation (core#283), read on the worker thread
    /// after the step. `None` = not read here; the fold then reads it itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase_scope: Option<PhaseScopeRead>,
    /// (core#1418) The unit's pinned validator, run off the actor before the fold on the inputs the
    /// fold would hand it. The fold applies its denial only on equal inputs; otherwise it runs the
    /// validator itself. `None` = not read off the actor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_validator: Option<PinnedValidatorRead>,
    /// (core#1418) A creator floor's changed paths, diffed off the actor before the fold. `None` =
    /// not read off the actor; the fold then diffs itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator_paths: Option<CreatorPathsRead>,
    /// What this deliver attempt published, for the engine's own record. Never on the wire: it holds
    /// the pull request's text ([`crate::published_delivery`]).
    #[serde(skip)]
    pub(crate) published: Option<Box<crate::published_delivery::PublishedDelivery>>,
    /// Local worker evidence only. The actor still verifies the script's
    /// successful, nonce-bound outcome before recording a bypass.
    #[serde(skip)]
    pub(crate) delivery_bypass: Option<Box<crate::assurance::DeliveryBypass>>,
    /// Only a local pre-send lift can request a fresh gate for this opening.
    /// This never authorizes a send.
    #[serde(skip)]
    pub(crate) stale_delivery_opening: Option<u32>,
    /// (core#1418) Which hand-off of the actor (`actor::fold_reads`) made the two reads above. Never on the wire: a read the actor did not hand off itself is not applied,
    /// and a hand-off the run outlived (cancelled or relaunched since) is dropped.
    #[serde(skip)]
    pub fold_handoff: Option<u64>,
}

/// (core#1418) A pinned validator's re-verify, run off the actor ([`UnitEvidence::pinned_validator`])
/// with the inputs it ran on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedValidatorRead {
    pub validator: crate::validator::DeterministicValidator,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_path: Option<String>,
    #[serde(default)]
    pub env: Vec<(String, String)>,
    /// The denial it reached (`None` = passed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denial: Option<String>,
}

/// (core#1418) A creator floor's changed paths, diffed off the actor between two trees
/// ([`UnitEvidence::creator_paths`]). Trees are content ids, so equal ids mean an equal diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatorPathsRead {
    pub baseline_tree: String,
    pub after_tree: String,
    /// The paths and whether they were cut at the cap; `None` when the diff failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<(Vec<crate::worktree_guard::ChangedPath>, bool)>,
}

/// (core#1390) What the worker read for the fold's phase-scope warning ([`UnitEvidence::phase_scope`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhaseScopeRead {
    /// The warning, when the unit's worktree contribution touched non-documentation files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// (core#1390) A tree read on the worker thread after a step ([`UnitEvidence::tree_after_failure`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostStepTree {
    /// Host observation bound to this attempt and the returned review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) returned: Option<(String, crate::domain::ReviewOverlap)>,
    /// The pinned git dir it was read through (the fold uses it only when it is the probe's).
    pub git_dir: String,
    /// The tree id; `None` when the snapshot failed (the fold then keeps the author stamp).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
}

/// (F-7R3-001) One judge seat's refusal during the agent judge's rotation
/// ([`UnitEvidence::judge_refusals`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JudgeRefusal {
    /// The roster key.
    pub seat: String,
    /// The classified cause — `wicked_council::types::SeatFailureReason::as_str`.
    pub reason: String,
    /// (PRODUCT-WORKS J4) The provider's reset time the refusal stated (unix millis), for a quota
    /// refusal that stated one ([`crate::seat_bench::provider_reset_at`]): the bench lifts then
    /// instead of after the backoff. Absent on the wire when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<i64>,
}

/// (DES-L1 PR-1B, core#465) WHERE an approve's amendment lands: on the unit at the cursor (today's
/// behaviour, the default) or on the first CREATOR phase at/after the cursor — so an intake steer
/// ("Implement X") reaches the phase that implements, not the triage that only reads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AmendScope {
    /// The unit at the cursor (the phase the gate paused before / re-runs).
    #[default]
    Cursor,
    /// The first `PhaseRole::Creator` unit at or after the cursor; the cursor dispatches unamended.
    Creator,
}

impl AmendScope {
    /// The wire token (`amendScope` on the gate body / `unitReworkAmended.scope`).
    pub fn as_wire(self) -> &'static str {
        match self {
            AmendScope::Cursor => "cursor",
            AmendScope::Creator => "creator",
        }
    }
}

/// A human's decision at a confirm gate. The gate is *steering*, not just bless-or-bounce: `Approve`
/// can carry an `amend` that is appended to a unit's instruction (redirect the work), and
/// `RequestChanges` (DES-L1 PR-1B, core#459) sends a NOT-PASS review back to the creator phase with
/// the reviewer's findings in context instead of retrying the same review or cancelling the run.
#[derive(Debug, Clone)]
pub enum HumanDecision {
    /// Proceed; optionally inject an amendment into a unit's instruction (`amend_scope` says which).
    Approve {
        amend: Option<String>,
        amend_scope: AmendScope,
    },
    /// Rewind the run to the most recent creator phase before the gated unit (or the cursor when it
    /// IS a creator): that unit re-runs at a fresh attempt with the rejected review as prior
    /// context and a bounded marker on its description; every unit from it on is re-armed.
    /// `note` is the operator's own steer, appended to the findings. Errors when no creator
    /// precedes the gated unit (approve = retry, or reject).
    RequestChanges { note: Option<String> },
    /// Stop the run here (treated as a cancellation). Unchanged (D-2).
    Reject,
    /// (DES-TEAMING-002 §8.6, T3) Approve a `plan_approval` gate WITH AN EDIT: the edited plan is
    /// proposed (`plan.proposed{by:"human", kind:"edit"}`), floor-filled and composed, and
    /// accepted directly as the next rev — the human who edited it approved it. A refused edit
    /// re-opens the gate with a new `gate_id`. Refused at any other gate. `note` (crew#1139) is the
    /// operator's note to the steps the accepted plan releases, landed as a plan-gate approve's
    /// `amend` is (see `confirm_plan_gate`); a refused edit lands nothing.
    EditPlan {
        plan: crate::plan::PlanSteps,
        note: Option<String>,
    },
    /// (core#469) Answer the escalation gate of a repo-checks floor that did not FINISH (denial
    /// source `repo_checks_timeout`): re-run the floor on the tree as it stands — `extend` (every
    /// check under 2× its bound), `targeted` (the declared targeted test set in place of the full
    /// one) or `accept_partial` (the checks that did not finish are waived for this unit, the rest
    /// run again). The seat does not run again; the result goes through the ordinary gate fold, so
    /// a failing re-run denies again. Refused at any other gate.
    FloorRerun(crate::repo_checks::FloorRerunMode),
    /// (core#467 item 4) Adopt the evaluator's DISCARDED edit — the worktree guard restored the
    /// creator's tree and pinned the edit under `suggestion_ref` — as the creator's amendment: the
    /// engine applies the pinned tree to the worktree and sends the run back to the creator (the
    /// `request_changes` rewind), which then owns the change and whose floor judges it. Refused at
    /// any gate that carries no restored, pinned suggestion.
    AcceptSuggestion,
    /// (core#555) Approve this gate AND AMEND THE RUN'S INTENT: `text` is appended to the
    /// description of EVERY unit at or after the cursor — so it reaches every LATER EVALUATOR, not
    /// just the creator — prefixed with [`INTENT_AMENDMENT_PREFIX`], and recorded on the session
    /// ([`crate::domain::IntentAmendment`]) plus an `IntentAmended` event, which is the audit
    /// record. This is the only arm that can descope a run mid-flight: `request_changes` reaches
    /// the creator and `approve { amend }` reaches one unit, so before it the evaluator kept
    /// judging the un-amended launch intent and a withdrawn item could only be met or relaunched.
    /// Refused with an empty text (there is nothing to amend) and at a plan/team gate (a plan's
    /// own edit arm is [`Self::EditPlan`]).
    AmendIntent { text: String },
    /// (core#820) Approve a `consent` gate WITH ONE OF ITS DRY-RUN PLAN'S CHOICES — the wire token
    /// `consent:<id>` itself (e.g. `consent:worker`, `consent:operator`). The id is recorded on the
    /// gated unit and handed to its Tool command as `WICKED_CONSENT_CHOICE`; a plain approve takes
    /// the plan's default. Refused at any other gate and for a choice the plan does not offer.
    ConsentChoice { choice: String },
    /// Re-run the JUDGE of a unit denied `judge_unavailable` (no judge seat could rule), wire
    /// token `rejudge`. The judge is drawn again by the engine's own selection from the run's
    /// roster as it stands now (never the work's authors, the pinned validator's author, the reviewed
    /// attempt's team monitors or a benched seat), on the same tree. The seat does not run again: the reviewed output is
    /// judged as it was captured, the default floor's last result on that tree stands (core#544; a
    /// declared verify floor re-runs its checks, as on every attempt), and the result goes through
    /// the ordinary gate fold, so a REJECT, a failed floor or another seatless judge denies again
    /// (deny-dominates). Refused at any other gate, and when no judge seat is
    /// eligible now ([`crate::RejudgeReadiness`]). Recorded as `judgeRerunRequested`.
    Rejudge,
    /// (operator ruling 2026-10-21) "Approve as your own judgment" at the escalation gate of a
    /// FAILED REPO-CHECKS FLOOR (denial source `repo_checks` | `repo_checks_timeout`), wire token
    /// [`OPERATOR_JUDGMENT_ACTION`]: the operator judges, from the evidence, that the failures are
    /// not the work's (load flakes, pre-existing reds the floor misclassified) and the unit counts
    /// as it stands. It is the judge-unavailable gate's operator judgment (the same record,
    /// `operatorJudges`, `operator_judge`), on a gate whose plain approve is a retry — so it needs
    /// its own token. `rationale` is the operator's written why: required, never empty. Recorded
    /// on the gate receipt with the floor result it overrode, labelled "floor overridden by
    /// operator" on the run, the gate and the delivery. It answers the floor ONLY: refused when
    /// any other layer of the same gate also denied (deny-dominates), at a team pause, on a team
    /// member's step, on a tool or deliver step, and at every other gate. (operator ruling
    /// 2026-10-20) The one exception is the judge's `judge_unavailable` no-verdict hold — no judge
    /// seat produced a verdict, which a person already answers at that gate of its own: the same
    /// judgment then also stands in for the judge, recorded as the judge layer's own
    /// `operatorJudges[]` entry (`judgeStandIn`, "judge: operator (no judge seat available)").
    /// A judge that RULED still refuses it. QE acceptance is never waived by it, and no later
    /// gate is pre-approved.
    OperatorJudgment { rationale: String },
    /// (j4-gates) SKIP QE ACCEPTANCE at a gate, wire token [`SKIP_QE_ACTION`], the reason in the
    /// gate body's `amend` (required, never empty) — the launch's skip, given later: the run's QE
    /// decision becomes `skipped` by the operator ("QE acceptance skipped by operator: <reason>"),
    /// labelled on the run, every later gate and the delivery, exactly as a launch skip is. It
    /// answers three gates and refuses every other:
    /// - the escalation gate of a unit that ONLY the isolated QE reviewer denied (a FAIL, an
    ///   invalid record, an inconclusive one, or no reviewer): the unit counts, labelled;
    /// - the escalation gate of a failed repo-checks floor with a QE layer behind it, and nothing
    ///   else the floor's own override would refuse: the QE layers are dropped and the gate
    ///   re-opens on the floor alone (approve as your own judgment, retry, or reject);
    /// - the gate before the deliver step: the run then delivers without a QE PASS, labelled.
    ///
    /// Refused on a run that does not require QE acceptance (or already skipped or waived it), at a
    /// plan, team or adjudication pause, and on a team member's step.
    SkipQe { reason: String },
    /// (DES-RULE-CHECK-001 S2) RE-CHECK THE STEERING RULES of a unit held `rules_unchecked` (no
    /// judge ruled on some rule): wire token [`crate::rule_check::RETRY_ACTION`] (no skips) or
    /// [`crate::rule_check::SKIP_ACTION`] (the skips ride the gate body's `amend` as JSON
    /// `[{"id", "reason"}]`, every reason required). The seat does not run again: the reviewed
    /// output is folded again and the rule check re-runs, reusing every verdict whose rule and
    /// evidence are unchanged. A skipped rule's row is `skipped` with its reason, labelled on the
    /// run, the gate and the delivery; only an UNCHECKED rule can be skipped (a broken rule
    /// denies, deny-dominates). Refused at every other gate.
    RecheckRules { skips: Vec<(String, String)> },
    /// (F23) REDO THE QE CHECK of the run's QE unit whose isolated reviewer gave NO VERDICT on the
    /// work (an INCONCLUSIVE record, no reviewer seat could run, or no verdict could be bound),
    /// wire token [`RETRY_QE_ACTION`]: the QE unit runs again from FRESH evidence (the last QE run
    /// is not resumed) and a new isolated reviewer session judges it, on a seat that gave no
    /// verdict last only when no other reviewer seat of its basis can run. It is never a verdict:
    /// the run's QE decision stays required, and only the new reviewer's bound PASS counts the unit
    /// (deny-dominates). At most [`crate::qe_acceptance::review::QE_REDO_MAX`] per unit and tree.
    /// Refused at every other gate, for a recorded FAIL (a verdict), and when no reviewer seat can
    /// run now.
    RetryQe,
    /// Release only an obsolete other-agent requirement on the named opening.
    /// The host verifies a human approver. Never an authorization to deliver.
    ReleaseReview,
    /// (DES-STANDIN-001 §3.8, §3.10) USE STAND-INS at a `stand_in_needed` gate, wire token
    /// [`USE_STAND_INS_ACTION`]: the person's consent (`scope` `job` | `always`) goes on the run's
    /// contract and exactly the held check continues on a stand-in. Reached through
    /// [`crate::Core::grant_stand_ins`] (studio's `{approve: true, action: "use_stand_ins",
    /// scope}`). Refused at every other gate, on a run that is not stand-in-aware, and on a
    /// reduced one.
    UseStandIns { scope: String },
}

/// The wire token of [`HumanDecision::UseStandIns`].
pub const USE_STAND_INS_ACTION: &str = "use_stand_ins";

/// (DES-CATALOG-002 §4.6, §11 Lane A) What the answer to a gate EXPECTS the open gate to be: the
/// unit ordinal it showed and, for a `plan_approval` gate, the plan revision it showed. Checked
/// inside the engine's serialized decision path, so a re-plan that lands after the caller read the
/// gate still refuses the answer ([`GATE_CHANGED`]). `None` fields expect nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GateExpect {
    pub ord: Option<u32>,
    pub plan_rev: Option<u32>,
    /// (core#1808) The opening of the gate the answer was sent for (the open row's and the
    /// `awaitingHuman` frame's `gate_seq`): a gate that closed and re-opened at the same ord, the
    /// same kind or the same plan revision is another opening, and its answer is refused.
    pub gate_seq: Option<u32>,
}

/// The refusal token that opens the error of an answer whose [`GateExpect`] no longer holds (the
/// gate moved on, or its plan is being re-planned): `gate_changed: …`. A caller re-reads the gate.
pub const GATE_CHANGED: &str = "gate_changed";

/// The wire token of [`HumanDecision::SkipQe`]. Its reason rides the gate body's `amend`.
pub const SKIP_QE_ACTION: &str = "skip_qe";

/// The wire token of [`HumanDecision::Rejudge`].
pub const REJUDGE_ACTION: &str = "rejudge";

/// (F23) The wire token of [`HumanDecision::RetryQe`].
pub const RETRY_QE_ACTION: &str = "retry_qe";

/// The wire token of [`HumanDecision::OperatorJudgment`]. Its rationale rides the gate body's
/// `amend`, like `amend_intent`'s text. (core#1318) Overrides `repo_checks`,
/// `repo_checks_timeout`, or a failed check's `tool_check` layer at its triage gate.
pub const OPERATOR_JUDGMENT_ACTION: &str = "operator_judgment";

/// (core#555) The sentence an approved intent amendment rides into every later unit's prompt. It
/// names the amendment as APPROVED and states that it OVERRIDES the corresponding launch-intent
/// item, which is what lets an evaluator stop judging a withdrawn one: an evaluator's contract is
/// to judge the acceptance list it was handed, and this IS that list changing.
///
/// One line, like every other prompt fold (the PTY carrier submits a newline as a turn end), and
/// short: the whole worker prompt rides a 1022-byte line.
pub const INTENT_AMENDMENT_PREFIX: &str = " ||| APPROVED INTENT AMENDMENT (overrides the \
                                           corresponding launch-intent item; judge the amended \
                                           acceptance, never the withdrawn one): ";

impl HumanDecision {
    /// (core#469 / core#467) The escalation arm a gate decision's wire `action` names — `extend` |
    /// `targeted` | `accept_partial` | `accept_suggestion` | `rejudge` | `retry_qe` — or `None` for any other
    /// token. The ONE parser every door (napi, bus) routes these tokens through.
    pub fn escalation_action(token: &str) -> Option<Self> {
        use crate::repo_checks::FloorRerunMode as Mode;
        Some(match token {
            "extend" => Self::FloorRerun(Mode::Extend),
            "targeted" => Self::FloorRerun(Mode::Targeted),
            "accept_partial" => Self::FloorRerun(Mode::AcceptPartial),
            "accept_suggestion" => Self::AcceptSuggestion,
            REJUDGE_ACTION => Self::Rejudge,
            RETRY_QE_ACTION => Self::RetryQe,
            crate::rule_check::RETRY_ACTION => Self::RecheckRules { skips: Vec::new() },
            t if t.starts_with(crate::consent_plan::CHOICE_PREFIX)
                && t.len() > crate::consent_plan::CHOICE_PREFIX.len() =>
            {
                Self::ConsentChoice {
                    choice: t.to_string(),
                }
            }
            _ => return None,
        })
    }
}

/// Produces a unit's work output **off the actor thread**. The stub returns deterministic text;
/// P4a's impl runs the real wrapped-CLI subprocess. Injectable (like the council `Dispatcher`) so
/// the actor protocol — off-thread dispatch, the in-flight guard, resume-from-cursor — is testable
/// without real subprocesses.
/// A sink the runner calls with incremental output chunks (lines) AS the unit runs — the live-output
/// transport. Thread-safe so the runner's concurrent stdout/stderr drains can both push through it.
pub type DeltaSink = dyn Fn(&str) + Send + Sync;

pub trait StepRunner: Send + Sync {
    fn run_unit(&self, input: &StepInput) -> StepOutput;

    /// Run a unit while STREAMING incremental output through `emit` (live output). The default ignores
    /// `emit` and delegates to [`run_unit`](StepRunner::run_unit), so non-streaming runners (the stub +
    /// every test runner) need no change; the real wrapped-CLI runner overrides this to push stdout as
    /// the subprocess produces it.
    fn run_unit_streaming(&self, input: &StepInput, _emit: &DeltaSink) -> StepOutput {
        self.run_unit(input)
    }

    /// Called by the actor when a run reaches a terminal state (Completed / Failed / Cancelled).
    /// Runners that keep persistent sessions (ACP, PTY) close/kill them here so the CLI process
    /// exits cleanly and does not leak. The default is a no-op — stateless runners need no change.
    /// Fire-and-forget: implementations must not block the actor thread. Swallow channel-closed
    /// errors silently — the run is already gone; a send failure is expected and harmless.
    fn on_run_complete(&self, _run_id: &str) {}

    /// Called by the actor when a FAILED run is reactivated (`ResumeRun`, crew#277): a runner that
    /// fenced the run's sessions at its terminal transition reopens them for the new lifecycle.
    /// `min_launch_seq` is the highest launch sequence the failed lifecycle minted: a launch at
    /// or below it is obsolete (codex hl-r5). The default is a no-op. Must not block the actor.
    fn on_run_resumed(&self, _run_id: &str, _min_launch_seq: u64) {}

    /// Called once by the actor on `Shutdown`, after every run's `on_run_complete`: a runner
    /// cancels whatever it still runs that no run lifecycle names (internal judge calls) and
    /// refuses later launches. The default is a no-op. Must not block the actor.
    fn on_shutdown(&self) {}

    /// Stop the wrapped workers under the launch superseded by `ReassignUnit`. `launch_seq` is
    /// authoritative, even when the actor no longer has an active elicitation `epoch`.
    /// Implementations must preserve any newer launch for the same run.
    /// Must be fire-and-forget — never block the actor thread.
    fn cancel_reassigned_worker(&self, _run_id: &str, _epoch: u64, _launch_seq: u64) {}

    /// Queue an operator message for delivery on the run's NEXT matching unit prompt (the
    /// inject path for runs with no live PTY to write into — i.e. every ACP-backed run).
    /// Returns `true` when the runner accepted the message; the default declines, so
    /// stateless/stub runners keep the historical skip-with-warning behaviour.
    fn queue_operator_message(
        &self,
        _run_id: &str,
        _target: &crate::command::InjectTarget,
        _message: &str,
    ) -> bool {
        false
    }

    /// Close the session for a specific CLI within a run (called by `ReassignUnit` before
    /// re-dispatching to a different CLI). Callers:
    /// - `AcpStepRunner`: drops the `(run_id, cli_key)` ACP child process (spawns a background
    ///   thread because kill+wait may block).
    /// - `PersistentStepRunner`: removes the stale `run_id → terminal_id` cache entry so the
    ///   next dispatch opens a fresh PTY rather than reusing the now-closed terminal id. The
    ///   terminal itself is already killed by the actor via `finish_terminal` before this is called.
    ///
    /// The default no-op is correct for stateless runners (e.g. `WrappedCliStepRunner`).
    /// Must be fire-and-forget — never block the actor thread.
    fn close_cli_session(&self, _run_id: &str, _cli_key: &str) {}
}

/// The deterministic stub's output for `unit` — `stub-output for <description>`, and for an
/// Evaluator AGENT unit the `VERDICT: PASS` line the fold parses (DES-L1 PR-1A). The stub is a
/// TEST SEAM (crew's stub-engine e2e, the legacy sync `run_session` path); a stub evaluator that
/// never answered the contract would park every such run at the escalation gate under D-9. ONE
/// emitter for both stub paths so they cannot diverge; the predicate is the fold's
/// (`PhaseRole::Evaluator` + no `tool_cmd`).
pub fn stub_output(unit: &WorkUnit) -> String {
    // (DES-RULE-CHECK-001) A rule-check judge call: the stub answers every rule N/A in the call's
    // frame, so a stub run's review is never held on rules nobody could judge.
    if let Some(v) = crate::rule_check::stub_rule_verdicts(&unit.description) {
        return v;
    }
    let base = format!("stub-output for {}", unit.description);
    if unit.role == PhaseRole::Evaluator && unit.tool_cmd.is_none() {
        format!("{base}\nVERDICT: PASS")
    } else {
        base
    }
}

/// The deterministic stub step — today's composition behavior (output = [`stub_output`]),
/// moved behind the [`StepRunner`] seam unchanged.
pub struct StubStepRunner;

impl StepRunner for StubStepRunner {
    fn run_unit(&self, input: &StepInput) -> StepOutput {
        StepOutput {
            run_id: input.run_id.clone(),
            unit_ix: input.unit_ix,
            attempt: input.attempt,
            output: stub_output(&input.unit),
            status: StepStatus::Ok,
            usage: None,
            files: Vec::new(),
            tools: Vec::new(),
            governed: false,
        }
    }
}

#[cfg(test)]
mod stub_output_tests {
    use super::*;

    /// DES-L1 §7 (14): the stub closes an Evaluator AGENT unit with the `VERDICT: PASS` line the
    /// fold parses, and nothing else — a Creator, a Neutral and an Evaluator TOOL unit keep the
    /// bare `stub-output for …` line.
    #[test]
    fn the_stub_answers_the_verdict_contract_for_evaluator_agent_units_only() {
        let mut u = crate::domain::WorkUnit::pending("s:verify", "s", 4, "verify the fix");
        u.role = PhaseRole::Evaluator;
        assert_eq!(
            stub_output(&u),
            "stub-output for verify the fix\nVERDICT: PASS"
        );
        assert!(crate::validator::parse_evaluator_verdict(&stub_output(&u)).pass);
        u.tool_cmd = Some(vec!["true".into()]);
        assert_eq!(stub_output(&u), "stub-output for verify the fix");
        for role in [PhaseRole::Creator, PhaseRole::Neutral] {
            let mut u = crate::domain::WorkUnit::pending("s:fix", "s", 3, "fix it");
            u.role = role;
            assert_eq!(stub_output(&u), "stub-output for fix it");
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────────────────────
// WorkflowDef — workflows as DATA (DES-EXEC-001 §4, Law 2: capability lands as data + registration,
// never a core edit). A `WorkflowDef` is an ordered list of `PhaseDef`s; every field the reducer
// needs to drive a phase (its gate policy, whether it runs code, whether it needs verified evidence,
// its role for the evaluator≠creator split, its dependencies) is DATA on the phase. The reducer
// branches on these fields — never on the workflow `id` and never on a closed `match` over a phase
// name. Adding a built-in (feature/bug/migration, below) or a new workflow is a
// data value, not a core change.
// ─────────────────────────────────────────────────────────────────────────────────────────────

use crate::domain::StageKind;
use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Where a phase's gate sits in the value→strategy→execution ladder (DES-EXEC-001 §3; gcp-sdlc's
/// three gate positions). `None` = an ungated (e.g. setup/advisory) phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateType {
    /// Post-clarify: is the problem clear, scoped, testable?
    Value,
    /// Post-design: is the approach sound + testable?
    Strategy,
    /// Post-build: does the work meet the bar (quality, coverage, risk)?
    Execution,
}

/// A condition on a conditional human gate — evaluated from the phase's computed verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateCond {
    /// Only stop for a human when the phase verdict is not PASS (auto-advance on PASS).
    VerdictNotPass,
}

/// The confirm policy for a phase — demotes the run-level `HumanConfirm` enum into per-phase DATA so
/// a workflow declares its own gates. The engagement dial (just-finish|balanced|ask-first) may
/// select WHO confirms but NEVER the verdict — and it can never downgrade an `unconditional` gate
/// (e.g. migration cutover). (DES-EXEC-001 §3, the cardinal invariant of all three priors.)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GateSpec {
    /// No human — the computed verdict advances or rejects.
    #[default]
    Auto,
    /// Always require a human to confirm.
    ///
    /// `unconditional`: RESERVED / not yet read by the engine (seam finding #10). It is the marker for
    /// a gate the engagement dial (just-finish|balanced|ask-first) must never downgrade — e.g. the
    /// migration `cutover`. Until the engagement dial lands, EVERY `HumanConfirm` pauses regardless of
    /// this flag (`should_pause` / the terminal-gate check match `HumanConfirm { .. }`), so the flag is
    /// authored-but-inert: it does NOT currently strengthen or weaken any gate. Do not mistake it for an
    /// active control — it records intent for the dial, nothing more, today.
    HumanConfirm { unconditional: bool },
    /// Require a human only when the condition holds (else auto-advance).
    HumanConfirmIf(GateCond),
    /// (core#801) Require a human BEFORE this phase runs: the run pauses ahead of the unit's
    /// dispatch (`awaitingHuman{gateKind: "consent"}`), and the unit runs only on an explicit
    /// approve. Every other gate here fires AFTER its phase's work, so a phase with side effects
    /// outside the run (the `mcp-server` install writes the operator's CLI configurations) could
    /// only be asked about once it had already acted. Never suppressed: not by the run-level
    /// policy, not by `auto_deliver`, not by a released plan, not by a standing order (the
    /// `consent` gate kind is not an auto-approvable kind). No gate fires after the phase.
    ConsentBefore,
}

/// Which side of the evaluator≠creator split a phase plays. The Evaluator phase runs under a seat
/// distinct from the Creator's and reads the creator's `work_output` as cold evidence
/// (DES-EXEC-001 §3/§4.1). `Neutral` = neither (setup/plan/advisory).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PhaseRole {
    #[default]
    Neutral,
    /// Does the work whose output is later reviewed.
    Creator,
    /// Reviews the creator's output cold (a real, seat-distinct second run).
    Evaluator,
}

impl PhaseRole {
    /// The wire / prompt token — the same spelling serde uses (`snake_case`), so the base skill
    /// directive's `§<role>` (core#468) and the `unitPlanned`/`unitDispatched` events agree.
    pub fn token(self) -> &'static str {
        match self {
            PhaseRole::Neutral => "neutral",
            PhaseRole::Creator => "creator",
            PhaseRole::Evaluator => "evaluator",
        }
    }
}

/// Who owns a plan step (DES-TEAMING-002 §8.8): the path's PA (the default) or the team. Carried
/// from [`PhaseDef::owner`] onto [`crate::domain::WorkUnit::owner`] at plan time, like `role`.
/// Skipped on the wire when it is the default, so every def and unit authored before the field
/// serializes byte-identically (the shipped workflow files do not gain an `"owner"` key).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StepOwner {
    /// The path's PA owns the step (a member may advise or support; the PA answers for it).
    #[default]
    Pa,
    /// The team owns the step.
    Team,
}

impl StepOwner {
    /// `true` for the default owner — the `skip_serializing_if` predicate that keeps an
    /// owner-omitted def byte-identical.
    pub fn is_pa(&self) -> bool {
        matches!(self, StepOwner::Pa)
    }
}

/// How a phase executes: via a council-routed CLI agent, or a direct tool command.
/// `Agent` is the default (preserves all existing behaviour); `Tool` bypasses the council
/// and runs `cmd` as a subprocess with the session's `workdir` as the working directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PhaseExecutor {
    #[default]
    Agent,
    Tool {
        cmd: Vec<String>,
    },
}

/// LAUNCH PREFLIGHT for Tool-executor phases (core#120). A `PhaseExecutor::Tool` phase is a
/// deterministic dependency: if its binary cannot be resolved, the run must REFUSE TO START —
/// loudly, at launch — rather than let the unit fall through to agent dispatch where a CLI
/// improvises plausible prose and the expected artifact silently never materialises.
pub fn preflight_tool_phases(def: &WorkflowDef) -> anyhow::Result<()> {
    let mut missing: Vec<String> = Vec::new();
    for phase in &def.phases {
        if let PhaseExecutor::Tool { cmd } = &phase.executor {
            // (PLAN G12) The draft render step is a fact, never a gate: a host with no garden still
            // launches the draft, and the step records `no_garden` instead of refusing the launch.
            // Exempt on its exact fixed command only (no other garden Tool).
            if cmd
                .iter()
                .map(String::as_str)
                .eq(crate::draft_render::RENDER_CMD)
            {
                continue;
            }
            match cmd.first() {
                None => missing.push(format!("phase '{}' has an empty tool cmd", phase.id)),
                Some(bin) if !tool_binary_resolves(bin) => missing.push(format!(
                    "phase '{}' requires tool '{bin}' (not found on PATH or at that path)",
                    phase.id
                )),
                Some(_) => {}
            }
        }
    }
    if missing.is_empty() {
        Ok(())
    } else {
        anyhow::bail!(
            "workflow '{}' cannot start — unresolved tool dependencies: {}. Install the missing tool(s) or fix PATH, then relaunch.",
            def.id,
            missing.join("; ")
        )
    }
}

/// Resolve a tool binary the way `Command::new` will: an explicit path must exist as a file; a
/// bare name must resolve on `PATH` via the shared PATHEXT-aware [`crate::validator::find_on_path`].
fn tool_binary_resolves(bin: &str) -> bool {
    // The engine's OWN binary: `run_tool_cmd` resolves `wicked-core` via `resolve_wicked_core_exe`
    // ($WICKED_CORE_EXE → current_exe → PATH → bare) at exec time, not as a literal `wicked-core` on
    // PATH. Report it resolvable IFF the engine can actually LOCATE itself — the `_opt` form, which
    // EXCLUDES the bare-name last resort. This keeps the core#120 fail-loud-at-launch guard honest: a
    // napi addon under `node` with no $WICKED_CORE_EXE and no `wicked-core` on PATH refuses to START
    // rather than reaching the domain-graph phase and failing at dispatch (Copilot review, #237/#238).
    // Under `cargo test`, current_exe is a real (non-`node`) binary, so this still resolves.
    if bin == "wicked-core" {
        return crate::execute_wrapped::resolve_wicked_core_exe_opt().is_some();
    }
    // (DES-APPS-001 K0) crew's CLI resolves where the Tool spawn finds it (`WICKED_CREW_BIN`, else
    // PATH): one resolver for the preflight and the spawn.
    let crew;
    let bin = if bin == crate::apps::CREW_BIN {
        crew = crate::apps::crew_bin();
        crew.as_str()
    } else {
        bin
    };
    let p = std::path::Path::new(bin);
    if p.components().count() > 1 || p.is_absolute() {
        return p.is_file();
    }
    // (DES-DEMO-RECORD-001) garden's launcher resolves where the Tool spawn finds it: the admitted skills
    // generation's `scripts/` (prepended to the Tool's PATH), else PATH.
    if bin == "wicked-garden" {
        if let Ok(crate::skills_snapshot::Ladder::Root(g)) =
            crate::skills_snapshot::resolve_ladder()
        {
            if g.root
                .join(crate::skills_snapshot::SCRIPTS_DIR)
                .join(bin)
                .is_file()
            {
                return true;
            }
        }
    }
    crate::validator::find_on_path(bin).is_some()
}

/// One ordered phase of a workflow — pure DATA the reducer dispatches on.
/// `deny_unknown_fields`: a misspelled key in a drop-in JSON is a loud parse error (naming the
/// file), never a silently-dropped default — matching the workflows/README.md contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhaseDef {
    /// The composed mapping plan's allowed agent paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub write_set: Vec<String>,
    /// Phase id, unique within the workflow (referenced by `depends_on`). The ONLY required field
    /// in a drop-in JSON file — everything below defaults, so the minimal phase is `{"id":"x"}`.
    pub id: String,
    /// (DES-TEAMING-002 T3) The phase-catalog entry a COMPOSED phase instantiates — set only by
    /// `plan::compose`, carried onto the unit (`WorkUnit::catalog`) as a governance alias.
    /// `#[serde(skip)]`: never read from or written to a def file, so the JSON contract (and every
    /// drop-in) is unchanged and no author can claim a catalog id for a hand-written phase.
    #[serde(skip)]
    pub catalog: Option<String>,
    /// The methodology badge (demoted from the classifier — declared, not guessed). Default: `build`.
    #[serde(default)]
    pub kind: StageKind,
    /// Per-phase INSTRUCTIONS the planner folds into this phase's unit description — i.e. into the
    /// worker's prompt (FINDING-011). Without this a multi-phase workflow's prompts differ only by
    /// the phase-id token (`plan_from_def` builds `<phase> — <intent>`), so N recon phases run N
    /// near-identical surveys with nothing telling each one what ITS slice of the work is.
    /// `None` (the default) keeps the historical prompt shape. Authored as data, like every other
    /// field here — the reducer never branches on the phase id to special-case a prompt.
    /// `skip_serializing_if`: an absent option stays absent on the wire, so defs authored before
    /// this field serialize back byte-identical (the shipped mirrors don't gain `null`s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Where this phase's gate sits in the ladder (`None` = ungated).
    #[serde(default)]
    pub gate_type: Option<GateType>,
    /// The confirm policy for this phase's gate. Default: `auto` (no human pause).
    #[serde(default)]
    pub gate: GateSpec,
    /// Whether this phase runs code (drives worktree provisioning + code-tool mode).
    #[serde(default)]
    pub executes_code: bool,
    /// (DES-ASK-TEAM-CHAT-001 §4.4, ASK-K1b) The phase's wall budget in seconds: the carrier's
    /// ceiling (`WICKED_UNIT_TIMEOUT_SECS`) is lowered to it for every attempt of the unit. `None`
    /// (the default; no shipped entry sets one) keeps the ceiling. A plan step may only LOWER it
    /// (`plan::STEP_FIELD_RULES`, TightenOnly). `skip_serializing_if`: an absent budget stays
    /// absent on the wire, so defs authored before the field serialize back byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_secs: Option<u64>,
    /// (core#810) The phase's worker POOL: how many distinct signed-in seat instances work one of
    /// its units — ONE creator plus `pool − 1` monitors watching that creator's attempt (never
    /// parallel creators: the engine has no merge story for them). `None` (the default; no shipped
    /// entry sets one) is a pool of 1, today's single seat. Bounded `1..=`[`MAX_POOL`] at
    /// [`WorkflowDef::validate`]; a plan step may only LOWER it (`plan::STEP_FIELD_RULES`,
    /// TightenOnly). Distribution fills the monitors from distinct signed-in instances only and
    /// DISCLOSES a shortfall (requested / seated / missing, `unitDistributed.pool`) rather than
    /// refusing the run. `skip_serializing_if`: defs authored before the field serialize back
    /// byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<u8>,
    /// (BC-80, core#535) Whether this phase must REPORT what it captured: its output carries a
    /// machine-readable `wicked-capture-report {derived, submitted, failed}` marker
    /// ([`crate::validator::parse_capture_report`]), and the gate fold DENIES the unit when the
    /// marker is missing, when a submission failed, or when proposals were derived and not
    /// submitted. A capture phase that loads its skill and never runs it reports `completed` with
    /// 0 proposals and nothing says so — the hole in "nothing lost silently" this closes.
    ///
    /// A transcript MARKER layer, deliberately not a file [`validator_pin`](Self::validator_pin):
    /// a file validator forces `executes_code`, which would run the SURVEYED repo's
    /// typecheck/lint/test during an onboarding survey. Honest 0 is legal — `derived: 0,
    /// submitted: 0, failed: 0` passes; the contract is that the phase SAYS so.
    /// `skip_serializing_if`: a phase that declares no capture report serializes byte-identically
    /// to before the field existed (the shipped workflow files do not gain the key).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub requires_capture_report: bool,
    /// (crew#1311) The phase's output is an ANSWER its caller reads (a parse, a drafted query), not
    /// work a later phase or an evaluator builds on. The phase-substance floor
    /// (`actor::apply_step_result`) then asks only that an answer exists, as it does for a
    /// read-only phase whose every output a human confirms (core#970): a short correct answer is
    /// an answer, and an empty or whitespace-only output is still "no reviewable substance".
    ///
    /// The floor exists so a near-empty phase cannot starve the units behind it or hand an
    /// evaluator nothing to review. [`WorkflowDef::validate`] therefore accepts the declaration
    /// only where nothing in the run builds on the output or reviews it: the def's LAST phase, an
    /// agent (not Tool), non-evaluator phase of pool 1 that executes no code, carries no validator
    /// pin and is owned by the PA (a `team` member's step is reviewed by the PA). The fold checks again
    /// that no unit follows it in the run. It also takes every tool away: the unit answers from
    /// its prompt alone under the tool-less posture (core#1257). The gate remains its entry's.
    /// `skip_serializing_if`: a phase that
    /// declares nothing serializes byte-identically to before the field existed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub answer_only: bool,
    /// Forbid tools on a read-only chat turn without declaring the answer final.
    /// Every later turn still needs its own instructions, posture and confirmation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prompt_only: bool,
    /// (core#2145) The review after this phase grades this phase's OWN output (analyze-codebase's
    /// map, map-requirements' trace): that review's explicit FAIL, with nothing else denying, goes
    /// back to this phase with the findings, on a power run on its own (the hand-off's rounds) and
    /// by the operator's request changes on any run. Validated: a neutral agent phase a review
    /// follows. Skip-if-false: a phase that declares nothing serializes as before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rework_on_review_fail: bool,
    /// Let this evaluator return an explicit FAIL to its producer before asking the operator.
    /// The review's regular rework cap and every other gate instrument still apply.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_rework_on_fail: bool,
    /// An explicit reviewer CLI for this review. Routing holds the review if this seat cannot take it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_seat: Option<String>,
    /// Whether the phase verdict requires re-verified evidence (re-run the pinned verifier).
    ///
    /// ENFORCED AT REGISTRATION (FINDING-055). The only mechanism that re-verifies anything is a
    /// [`validator_pin`](PhaseDef::validator_pin) — `attach_pinned_validators` loads it and the
    /// gate re-runs it (layers 1+2). This field has no other reader, so a phase declaring the flag
    /// with no pin was a control that looked armed and gated nothing (`feature`'s `test` phase
    /// shipped exactly that way). [`WorkflowRegistry::register`] therefore REFUSES a
    /// `verified_evidence` phase that names no validator (the def is judged as authored — codex
    /// review on #414); the author pins the built-in evidence floor or a validator of their own.
    #[serde(default)]
    pub verified_evidence: bool,
    /// Deliverables that MUST be present for the structural gate check (fail-closed if missing).
    /// A path in the unit's worktree — or, for an unbound run, in one of the launch-declared
    /// `extra_write_roots` (core#297 §3). See [`crate::domain::WorkUnit::required_deliverables`],
    /// which this is copied onto at plan time, for where the check runs and why.
    #[serde(default)]
    pub required_deliverables: Vec<String>,
    /// Phase ids in the same workflow that must complete before this one (intra-workflow DAG).
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// The evaluator≠creator role this phase plays. Default: `neutral`.
    #[serde(default)]
    pub role: PhaseRole,
    /// Optional skill to drive the phase (DES-EXEC-001 §4.1 — the headless `/wicked-testing-<skill>`
    /// invocation). `None` = the authored-prompt path.
    #[serde(default)]
    pub skill_ref: Option<String>,
    /// The runtime skill ALLOWLIST for this phase's agent (DES-EXEC-001 §4.2) — the set of skills the
    /// invocation may load, passed as its tool/skill scope (the `--allowedTools` analog). Empty ⇒ no
    /// extra scoping beyond `skill_ref`. Least-privilege per phase, and pure DATA.
    #[serde(default)]
    pub allowed_skills: Vec<String>,
    /// The content-hash [`pin`](crate::validator_vault::pin) of an ALREADY-APPROVED deterministic
    /// validator sitting in the [validator vault](crate::validator_vault) (authored + approved OUT OF
    /// BAND via `provision_validator` → `approve_and_store` — an LLM authoring step that never runs on
    /// the actor thread). When present, the planner LOADS that validator (a pure store read, no LLM) and
    /// attaches it to the phase's unit, so the rev0.4 dual-validator gate ENGAGES: the deterministic
    /// re-verify + agent judge fire against this criterion. Loading is fail-closed — a pin that does not
    /// resolve in the vault is a misconfiguration and the run bails rather than silently running ungated.
    /// `None` (the default) ⇒ the phase runs ungated by a pinned validator (the pre-gate behavior).
    #[serde(default)]
    pub validator_pin: Option<String>,
    /// How this phase executes. `Agent` (default) = council routes to a CLI; `Tool` = run `cmd`
    /// directly in the session workdir, no council. `#[serde(default)]` for back-compat with
    /// existing workflow JSON files that omit this field.
    #[serde(default)]
    pub executor: PhaseExecutor,
    /// Who owns this phase's step (DES-TEAMING-002 §8.8): `pa` (the default) or `team`.
    /// `plan_from_def` copies it onto the unit exactly as it copies `role`. Skipped when it is the
    /// default, so an owner-omitted def serializes byte-identically to before the field existed.
    #[serde(default, skip_serializing_if = "StepOwner::is_pa")]
    pub owner: StepOwner,
    /// (domain-graph-3) A BOUNDED LOOP: on a Tool phase only, the id of an EARLIER phase the run
    /// goes back to when this phase's command asks for another pass. After the unit PASSES its
    /// gate, the engine reads the last `wicked-repeat {…}` line of its output
    /// ([`crate::repeat::parse_signal`]): `continue` re-arms every unit from that phase through this
    /// one at fresh attempts and runs them again; `ask` keeps the run here and asks the operator
    /// (the command's own choices, or stop); `done` or no line moves on. The engine stops the loop
    /// at [`crate::repeat::MAX_PASSES`] whatever the command says. The range may hold no `deliver`
    /// phase, no `consent_before` gate and no other loop ([`WorkflowDef::validate`]). `None` (the
    /// default; skipped on the wire, so defs authored before the field serialize byte-identically).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_from: Option<String>,
    /// (DES-CATALOG-002 §5.2) The gate rubric the phase is judged by (`parity`, `cited-findings`,
    /// `fidelity-to-source`, [`crate::rubric`]): set by `plan::compose` from the step's `rubric`,
    /// whose instructions it appended, so crew and studio can say "Checked by: cited findings".
    /// `validate` refuses an unknown id and a phase whose instructions do not carry the rubric's
    /// text, so no def can claim a check it does not ask for. Skipped on the wire when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rubric: Option<String>,
}

impl PhaseDef {
    /// (core#810) The phase's effective pool: its declared [`Self::pool`], else 1.
    pub fn pool_size(&self) -> u8 {
        self.pool.unwrap_or(1)
    }
    /// A minimal phase: id + kind, no gate, no code, neutral role. `pub(crate)` so sibling modules'
    /// tests (e.g. the planner's) can author fixture phases without a JSON detour.
    pub(crate) fn new(id: &str, kind: StageKind) -> Self {
        PhaseDef {
            write_set: Vec::new(),
            id: id.to_string(),
            kind,
            instructions: None,
            gate_type: None,
            gate: GateSpec::Auto,
            executes_code: false,
            budget_secs: None,
            pool: None,
            requires_capture_report: false,
            answer_only: false,
            prompt_only: false,
            rework_on_review_fail: false,
            auto_rework_on_fail: false,
            reviewer_seat: None,
            verified_evidence: false,
            required_deliverables: Vec::new(),
            depends_on: Vec::new(),
            role: PhaseRole::Neutral,
            skill_ref: None,
            allowed_skills: Vec::new(),
            validator_pin: None,
            executor: PhaseExecutor::default(),
            owner: StepOwner::default(),
            catalog: None,
            rubric: None,
            repeat_from: None,
        }
    }
    fn gate(mut self, gt: GateType, spec: GateSpec) -> Self {
        self.gate_type = Some(gt);
        self.gate = spec;
        self
    }
    fn codes(mut self) -> Self {
        self.executes_code = true;
        self
    }
    fn verified(mut self) -> Self {
        self.verified_evidence = true;
        self
    }
    fn role(mut self, r: PhaseRole) -> Self {
        self.role = r;
        self
    }
    /// Pin the shipped deterministic evidence floor onto this phase (FINDING-025 item 1). Engages
    /// gate layers 1 AND 2 — layer 2 (the agent judge) is keyed off the same `Option` layer 1 is,
    /// so a phase with no pin has neither.
    ///
    /// `builtin_floors::tests::the_floor_is_pinned_exactly_where_a_diff_is_the_evidence` asserts
    /// the placement in BOTH directions — which phases carry the floor and which must not — so
    /// neither a new Evaluator shipping ungated nor the floor spreading to a phase that writes no
    /// code can land silently.
    ///
    /// Safe to embed as data because `pipeline::pre_distribute` seeds the pin into the vault
    /// immediately before `attach_pinned_validators` reads it (`builtin_floors::seed_builtin_floors`,
    /// idempotent and content-addressed). `pre_distribute` — not the `plan_and_distribute` wrapper —
    /// because that is what the actor calls directly, so it is the one function BOTH entries reach.
    /// The seed is on the PLAN path, not just at actor boot, because `attach_pinned_validators` is
    /// fail-closed on an unresolvable pin and `run_session` is a public entry point that never
    /// constructs an actor.
    fn evidence_floor(mut self) -> Self {
        self.validator_pin = Some(crate::builtin_floors::EVIDENCE_FLOOR_PIN.to_string());
        self
    }
    fn after(mut self, dep: &str) -> Self {
        self.depends_on.push(dep.to_string());
        self
    }
    /// Author this phase's own INSTRUCTIONS (FINDING-011's fold — `plan_from_def` appends them to
    /// the unit description after a single-line separator). One line: the PTY runner submits a
    /// newline as an early turn end, and the planner's fold test pins that no `\n` reaches the
    /// prompt.
    fn instructions(mut self, text: &str) -> Self {
        self.instructions = Some(text.to_string());
        self
    }
    #[cfg_attr(not(test), allow(dead_code))]
    fn skill(mut self, skill_ref: &str, allowed: &[&str]) -> Self {
        self.skill_ref = Some(skill_ref.to_string());
        self.allowed_skills = allowed.iter().map(|s| s.to_string()).collect();
        self
    }
    /// Test fixtures only: no compiled built-in has a Tool phase since `onboarding` became a
    /// preset (DES-TEAMING-002 M4).
    #[cfg(test)]
    pub(crate) fn executor(mut self, executor: PhaseExecutor) -> Self {
        self.executor = executor;
        self
    }
}

/// A workflow — an id + an ordered list of phases. Pure data; registered in the [`WorkflowRegistry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowDef {
    pub id: String,
    pub phases: Vec<PhaseDef>,
    /// The BASE skill every agent unit of this workflow follows (core#468) — a role-keyed
    /// discipline directive the engine prepends to EVERY unit prompt, independent of the phase's
    /// own [`PhaseDef::skill_ref`]: `Invoke your skill "<base>" … and follow its §<role> section`
    /// (`creator` | `evaluator` | `neutral`, from [`PhaseDef::role`]), spelled per CLI exactly as
    /// the phase directive is (`execute_wrapped::skill_prompt`). The skill text lives in the
    /// skills snapshot; the directive stays short (the PTY line budget).
    ///
    /// Resolution ([`base_skill_ref_for`]): `Some(name)` here wins; `Some("")` is an EXPLICIT
    /// opt-out for this workflow; `None` (the default) defers to the engine-config default
    /// [`BASE_SKILL_REF_ENV`], unset ⇒ no base skill. GATED AT INTAKE: a run whose skills
    /// snapshot lacks the base skill is refused before any unit is planned
    /// (`skills_snapshot::admit_base_skill`) — never at its first worker. The base skill is judged
    /// for EXISTENCE only: it never narrows seat selection (a `portable: false` base skill does
    /// not collapse the roster onto claude — `distribute::seat_candidates` reads `skill_ref`
    /// alone), so its portability is the publisher's contract, not a routing input.
    /// `skip_serializing_if`: an absent option stays absent on the wire, so defs authored before
    /// this field serialize back byte-identical (the shipped mirrors don't gain `null`s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_skill_ref: Option<String>,
    /// (core#850) The instruments a run of this workflow REQUIRES — tokens of
    /// [`crate::assurance::INSTRUMENTS`] (`distinct_evaluator`, `judge`, `qe_acceptance`). Absent ⇒
    /// [`crate::assurance::DEFAULT_REQUIRED`]; declared ⇒ exactly the list. An unknown or repeated
    /// token refuses the def at load. Absent stays absent on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_instruments: Option<Vec<String>>,
}

/// The engine-config default for [`WorkflowDef::base_skill_ref`] (core#468): the frontmatter
/// name of the skill every agent unit follows when its workflow declares none. Read at INTAKE
/// (plan time) only — the launcher (wicked-crew) sets it from its system settings; an empty or
/// whitespace value is "no base skill". A workflow's own `base_skill_ref` (including the
/// explicit `""` opt-out) always wins over this.
pub const BASE_SKILL_REF_ENV: &str = "WICKED_BASE_SKILL_REF";

/// The base skill in force for a run of `def` (or a prose-planned run, `None`): the def's own
/// declaration, else the engine-config default — see [`WorkflowDef::base_skill_ref`] for the
/// precedence. `None` ⇒ no base directive on any unit.
pub fn base_skill_ref_for(def: Option<&WorkflowDef>) -> Option<String> {
    let env = std::env::var(BASE_SKILL_REF_ENV).ok();
    resolve_base_skill_ref(
        def.and_then(|d| d.base_skill_ref.as_deref()),
        env.as_deref(),
    )
}

/// [`base_skill_ref_for`] with its two inputs explicit — pure, so the precedence is testable
/// without touching the process environment. `declared` is the def's field (`Some("")` = the
/// explicit opt-out), `default` the engine-config value.
pub(crate) fn resolve_base_skill_ref(
    declared: Option<&str>,
    default: Option<&str>,
) -> Option<String> {
    let non_blank = |s: &str| {
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_string())
    };
    match declared {
        // Declared — a name, or the explicit `""` opt-out; the default is never consulted.
        Some(s) => non_blank(s),
        None => default.and_then(non_blank),
    }
}

/// Why a `WorkflowDef` failed validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowDefError {
    Empty,
    DuplicatePhaseId(String),
    UnknownDependency {
        phase: String,
        dep: String,
    },
    /// A phase depends on itself or a later-declared phase. Declaration order IS the execution order
    /// (the planner assigns `ord` from the phase index), so every dependency must point *backward*.
    /// This makes the Vec order a valid topological order — and any genuine cycle necessarily shows
    /// up here as a forward edge, so it subsumes cycle detection.
    ForwardDependency {
        phase: String,
        dep: String,
    },
    /// An `executes_code` agent phase whose gate would evaluate NOTHING (F-039): no
    /// `validator_pin` (so neither the deterministic floor nor the agent judge can run) and no
    /// human gate. Its gate would fold `combined: true` over an empty evaluation — the exact
    /// record a governed `bug/fix` produced (`agentVerdict: None, hasDeterministicFloor: false,
    /// evaluatorPolicies: []`). Refused at registration; the message names the phase and every
    /// remedy. `workflow::ungated_code_phases` is the pure lint a consumer can run first.
    GateEvaluatesNothing {
        phase: String,
    },
    /// A phase declares `verified_evidence` but pins no validator — the declaration has no other
    /// reader, so as authored it would gate nothing (FINDING-055). Refused at registration.
    UnverifiedEvidence {
        phase: String,
    },
    /// The id has the RESERVED per-run plan shape `"<run>:plan-<rev>"`
    /// ([`crate::plan::per_run_def_run_id`]), which names an engine-composed per-run def
    /// (DES-TEAMING-002 §8.3) — the team-run marker the planner reads (seam D1). A user
    /// workflow (registered, or a drop-in file) may not claim it, or a same-named session would
    /// be stamped a team run. Only [`WorkflowRegistry::register_composed`] registers such ids.
    ReservedId {
        id: String,
    },
    /// (core#810) A phase's `pool` is outside `1..=`[`MAX_POOL`] (one creator plus at most
    /// [`crate::team::supervisor::MAX_MONITORS`] monitors), or above 1 on a Tool phase — the
    /// engine's own command has no seat, so nothing could watch it.
    PoolOutOfRange {
        phase: String,
        pool: u8,
    },
    /// (core#810) A USER workflow (registered, or a drop-in file) declares a pool above 1. A pool's
    /// monitors watch an attempt only on a TEAM run — a catalog-composed plan — and a user
    /// workflow never is one (its id cannot take the per-run shape), so the field would gate
    /// nothing. Refused loud at registration rather than shipped as a control that does nothing.
    PoolOutsideTeamRun {
        phase: String,
    },
    /// (core#850) `required_instruments` names an unknown instrument or repeats one.
    RequiredInstruments(String),
    /// (domain-graph-3) A phase's `repeat_from` is not a loop the engine can run: the phase is
    /// not a Tool, the target is not an earlier phase, or the range holds a `deliver` phase, a
    /// `consent_before` gate or another loop. `why` says which.
    RepeatRange {
        phase: String,
        why: String,
    },
    /// (crew#1311) A phase declares [`PhaseDef::answer_only`] where the substance floor's purpose
    /// still applies: it executes code, or a phase runs behind it. `why` says which.
    AnswerOnlyMisplaced {
        phase: String,
        why: String,
    },
    /// A prompt-only turn must remain a human-confirmed, read-only answer.
    PromptOnlyMisplaced(String),
    /// (core#2145) A phase declares [`PhaseDef::rework_on_review_fail`] where no review's FAIL can
    /// be repaired by running it again: it is not a neutral agent phase, or no review follows it.
    ReworkMarkerMisplaced {
        phase: String,
        why: String,
    },
    AutoReworkMisplaced(String),
    ReviewerSeatMisplaced(String),
    /// (DES-CATALOG-002 §5.2) A phase names a rubric no data file defines, or one whose
    /// instructions its own instructions do not carry (a claimed check that asks for nothing).
    RubricNotExpanded {
        phase: String,
        rubric: String,
    },
}

/// (core#810) The largest [`PhaseDef::pool`]: one creator plus the team's monitor ceiling.
pub const MAX_POOL: u8 = 1 + crate::team::supervisor::MAX_MONITORS;

impl std::fmt::Display for WorkflowDefError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WorkflowDefError::Empty => write!(f, "workflow has no phases"),
            WorkflowDefError::DuplicatePhaseId(p) => write!(f, "duplicate phase id: {p}"),
            WorkflowDefError::UnknownDependency { phase, dep } => {
                write!(f, "phase {phase} depends on unknown phase {dep}")
            }
            WorkflowDefError::ForwardDependency { phase, dep } => write!(
                f,
                "phase {phase} depends on {dep}, which is not declared before it \
                 (declaration order must be execution order — dependencies point backward)"
            ),
            WorkflowDefError::GateEvaluatesNothing { phase } => write!(
                f,
                "gate evaluates nothing: {phase} — the phase declares executes_code but pins no \
                 validator and has no human gate, so its gate would approve with nothing \
                 checked. Pin the built-in evidence floor (validator_pin \"{}\" — the run left \
                 a change in its worktree, judged by a seat distinct from the creator), pin a \
                 phase-specific validator, or gate the phase with human_confirm",
                crate::builtin_floors::EVIDENCE_FLOOR_PIN
            ),
            WorkflowDefError::UnverifiedEvidence { phase } => write!(
                f,
                "verified_evidence declared but nothing pinned: {phase} — the flag's only reader \
                 is validator_pin, so as authored the phase would be re-verified by nothing. Pin the \
                 built-in evidence floor (validator_pin \"{}\"), pin a phase-specific validator, or \
                 drop the flag",
                crate::builtin_floors::EVIDENCE_FLOOR_PIN
            ),
            WorkflowDefError::ReservedId { id } => write!(
                f,
                "reserved workflow id: {id} \u{2014} the shape \"<run>:plan-<rev>\" names an \
                 engine-composed per-run plan and cannot be supplied by a user workflow; rename it"
            ),
            WorkflowDefError::PoolOutsideTeamRun { phase } => write!(
                f,
                "pool outside a team run: {phase} declares a pool above 1, but a pool's monitors \
                 watch only a team run's (catalog-composed plan's) attempts and a user workflow \
                 is never one \u{2014} set the pool on the catalog entry, or drop it"
            ),
            WorkflowDefError::PoolOutOfRange { phase, pool } => write!(
                f,
                "pool out of range: {phase} declares pool {pool} \u{2014} a pool is one creator \
                 plus up to {} monitors (1..={MAX_POOL}), and a Tool phase's pool is 1",
                crate::team::supervisor::MAX_MONITORS
            ),
            WorkflowDefError::RequiredInstruments(why) => write!(f, "{why}"),
            WorkflowDefError::RepeatRange { phase, why } => {
                write!(f, "repeat_from on {phase} is not a loop the engine can run: {why}")
            }
            WorkflowDefError::AnswerOnlyMisplaced { phase, why } => write!(
                f,
                "answer_only on {phase} would drop the substance floor where it still applies: \
                 {why} \u{2014} declare it only on the last phase: an agent step the PA owns that \
                 executes no code and carries no validator pin"
            ),
            WorkflowDefError::PromptOnlyMisplaced(phase) => write!(
                f,
                "prompt_only on {phase} requires a read-only understand step with an unconditional human turn gate and no skill or validator"
            ),
            WorkflowDefError::ReworkMarkerMisplaced { phase, why } => write!(
                f,
                "rework_on_review_fail on {phase} would send a review's findings where they repair \
                 nothing: {why} \u{2014} declare it only on a neutral agent step a review follows"
            ),
            WorkflowDefError::AutoReworkMisplaced(phase) => write!(
                f,
                "auto_rework_on_fail on {phase} requires an agent evaluator that follows work it can send back"
            ),
            WorkflowDefError::ReviewerSeatMisplaced(phase) => write!(
                f,
                "reviewer_seat on {phase} requires a non-empty real CLI key on an agent review or test phase"
            ),
            WorkflowDefError::RubricNotExpanded { phase, rubric } => write!(
                f,
                "rubric {rubric} on {phase} is unknown or not in its instructions \u{2014} name a \
                 rubric on a plan step, where compose appends its contract"
            ),
        }
    }
}
impl std::error::Error for WorkflowDefError {}

impl WorkflowDef {
    /// Validate: non-empty, unique phase ids, every `depends_on` resolves, and the depends-on graph
    /// is acyclic (Kahn) — the same discipline the Campaign DAG enforces on nodes.
    pub fn validate(&self) -> Result<(), WorkflowDefError> {
        if self.phases.is_empty() {
            return Err(WorkflowDefError::Empty);
        }
        if let Some(r) = self.required_instruments.as_deref() {
            crate::assurance::validate_required(r)
                .map_err(WorkflowDefError::RequiredInstruments)?;
        }
        let mut ids: HashSet<&str> = HashSet::new();
        let last = self.phases.len() - 1;
        for (i, p) in self.phases.iter().enumerate() {
            if !ids.insert(p.id.as_str()) {
                return Err(WorkflowDefError::DuplicatePhaseId(p.id.clone()));
            }
            if let Some(id) = p.rubric.as_deref() {
                let carried = crate::rubric::rubric(id).is_some_and(|r| {
                    p.instructions
                        .as_deref()
                        .is_some_and(|i| i.contains(r.instructions.as_str()))
                });
                if !carried {
                    return Err(WorkflowDefError::RubricNotExpanded {
                        phase: p.id.clone(),
                        rubric: id.to_string(),
                    });
                }
            }
            // Workflow drafting runs without tools inside an ongoing chat. Restrict
            // this posture to the same human checkpoint as an ordinary answer.
            if p.prompt_only
                && (p.catalog.as_deref() != Some("understand")
                    || p.executes_code
                    || p.role != PhaseRole::Neutral
                    || p.owner != StepOwner::Pa
                    || p.pool_size() > 1
                    || p.validator_pin.is_some()
                    || p.skill_ref.is_some()
                    || !p.allowed_skills.is_empty()
                    || !matches!(p.executor, PhaseExecutor::Agent)
                    || !matches!(
                        p.gate,
                        GateSpec::HumanConfirm {
                            unconditional: true
                        }
                    ))
            {
                return Err(WorkflowDefError::PromptOnlyMisplaced(p.id.clone()));
            }
            // (crew#1311) An answer-only phase is read by its CALLER, so nothing in the run may build
            // on it or review it: no code (the code-evidence floor's ground), nothing behind it, no
            // judge (a validator pin), no PA review of a member's work (a `team` owner), no monitors
            // (a pool above 1), and only an agent's non-evaluator output (the one the floor reads).
            if p.answer_only {
                let why = if p.executes_code {
                    Some("it executes code, and a diff is the evidence a code phase owes")
                } else if i != last {
                    Some("a phase runs behind it and would build on its output")
                } else if p.validator_pin.is_some() {
                    Some("its validator pin judges its output")
                } else if p.owner != StepOwner::Pa {
                    Some("a team member's step is reviewed by the PA")
                } else if p.pool_size() > 1 {
                    Some("its pool's monitors review its output")
                } else if !matches!(p.executor, PhaseExecutor::Agent) {
                    Some("a Tool phase's output is not an agent's answer")
                } else if p.role == PhaseRole::Evaluator {
                    Some("an evaluator's output is a verdict, judged by its own contract")
                } else {
                    None
                };
                if let Some(why) = why {
                    return Err(WorkflowDefError::AnswerOnlyMisplaced {
                        phase: p.id.clone(),
                        why: why.to_string(),
                    });
                }
            }
            // (core#2145) The rework marker names the producer a later review grades: a neutral agent
            // phase (a creator is already sent back to; a review's own output is its verdict, and a
            // Tool re-runs its command, not the findings) whose own output the next agent review
            // grades (`pipeline::send_back_target`): no other neutral agent phase between them, and
            // no creator before that review (a creator takes every send-back).
            if p.rework_on_review_fail {
                let agent = |q: &PhaseDef| matches!(q.executor, PhaseExecutor::Agent);
                let review = self.phases[i + 1..]
                    .iter()
                    .take_while(|q| !(q.role == PhaseRole::Neutral && agent(q)))
                    .position(|q| q.role == PhaseRole::Evaluator && agent(q))
                    .map(|k| i + 1 + k);
                let why = if p.role != PhaseRole::Neutral {
                    Some("only a neutral step is reworked through it")
                } else if !agent(p) {
                    Some("a Tool phase re-runs its own command, never with a review's findings")
                } else if review.is_none() {
                    Some("no agent review of its own output follows it")
                } else if review.is_some_and(|j| {
                    self.phases[..j]
                        .iter()
                        .any(|q| q.role == PhaseRole::Creator)
                }) {
                    Some("a creator before its review takes that review's send-back")
                } else {
                    None
                };
                if let Some(why) = why {
                    return Err(WorkflowDefError::ReworkMarkerMisplaced {
                        phase: p.id.clone(),
                        why: why.to_string(),
                    });
                }
            }
            if p.auto_rework_on_fail {
                let before = &self.phases[..i];
                let producer = before.iter().any(|q| q.role == PhaseRole::Creator)
                    || before
                        .iter()
                        .rev()
                        .find(|q| {
                            q.role == PhaseRole::Neutral
                                && matches!(q.executor, PhaseExecutor::Agent)
                        })
                        .is_some_and(|q| q.rework_on_review_fail);
                if p.role != PhaseRole::Evaluator
                    || !matches!(p.executor, PhaseExecutor::Agent)
                    || !producer
                {
                    return Err(WorkflowDefError::AutoReworkMisplaced(p.id.clone()));
                }
            }
            if p.reviewer_seat.as_ref().is_some_and(|seat| {
                seat.is_empty()
                    || seat.trim() != seat
                    || wicked_apps_core::spawn::seat_id::is_stand_in(seat)
                    || p.role != PhaseRole::Evaluator
                    || p.owner == StepOwner::Team
                    || !matches!(p.kind, StageKind::Review | StageKind::Test)
                    || !matches!(p.executor, PhaseExecutor::Agent)
            }) {
                return Err(WorkflowDefError::ReviewerSeatMisplaced(p.id.clone()));
            }
            // (core#810) One creator plus at most MAX_MONITORS monitors; a Tool phase has no seat.
            if let Some(pool) = p.pool {
                let tool = matches!(p.executor, PhaseExecutor::Tool { .. });
                if pool == 0 || pool > MAX_POOL || (tool && pool > 1) {
                    return Err(WorkflowDefError::PoolOutOfRange {
                        phase: p.id.clone(),
                        pool,
                    });
                }
            }
        }
        // Declaration order IS execution order: the planner assigns `ord` from the phase index, so
        // every dependency must reference an EARLIER phase. This one position check does three jobs —
        // resolves deps (unknown → error), forbids self/forward edges, and thereby guarantees the Vec
        // order is a valid topological order, so a genuine cycle can't even be expressed (it would
        // need a forward edge). Listing the same backward dep twice is harmless and accepted.
        let pos: HashMap<&str, usize> = self
            .phases
            .iter()
            .enumerate()
            .map(|(i, p)| (p.id.as_str(), i))
            .collect();
        for (i, p) in self.phases.iter().enumerate() {
            for d in &p.depends_on {
                match pos.get(d.as_str()) {
                    None => {
                        return Err(WorkflowDefError::UnknownDependency {
                            phase: p.id.clone(),
                            dep: d.clone(),
                        })
                    }
                    Some(&dp) if dp >= i => {
                        return Err(WorkflowDefError::ForwardDependency {
                            phase: p.id.clone(),
                            dep: d.clone(),
                        })
                    }
                    Some(_) => {}
                }
            }
        }
        // (domain-graph-3) A loop runs a Tool's own decision, backward, over phases the engine
        // can run again unattended: nothing that ships (deliver), nothing that must ask before
        // it acts (consent_before), and no loop inside another.
        for (i, p) in self.phases.iter().enumerate() {
            let Some(from) = p.repeat_from.as_deref() else {
                continue;
            };
            let bad = |why: String| {
                Err(WorkflowDefError::RepeatRange {
                    phase: p.id.clone(),
                    why,
                })
            };
            if !matches!(p.executor, PhaseExecutor::Tool { .. }) {
                return bad(
                    "only a Tool phase decides a loop (an agent's output never does)".into(),
                );
            }
            // Its own gate would fire after it, which a `continue` skips (codex/agy r1 on #1226):
            // the deciding step asks through its decision, never through a human gate.
            if p.gate != GateSpec::Auto {
                return bad(
                    "the deciding step asks through its own decision; it takes no human gate"
                        .into(),
                );
            }
            let start = match pos.get(from) {
                Some(&s) if s < i => s,
                Some(_) => return bad(format!("{from} is not declared before it")),
                None => return bad(format!("{from} is not a phase of this workflow")),
            };
            for q in &self.phases[start..=i] {
                if q.id == "deliver" || q.catalog.as_deref() == Some("deliver") {
                    return bad(format!("the range holds the deliver phase {}", q.id));
                }
                if matches!(q.gate, GateSpec::ConsentBefore) {
                    return bad(format!(
                        "the range holds {}, which asks consent first",
                        q.id
                    ));
                }
                if q.id != p.id && q.repeat_from.is_some() {
                    return bad(format!("the range holds another loop ({})", q.id));
                }
                // A team member's step owes the PA's acceptance of THAT work, once (codex r1).
                if q.owner == StepOwner::Team {
                    return bad(format!("the range holds {}, a team member's step", q.id));
                }
            }
        }
        Ok(())
    }
}

/// The registry of runtime-registered and per-run workflow defs — id → def (X-MIG M11: it seeds
/// no built-in; every built-in is a PRESET, `crate::catalog::builtin_presets`, resolved first).
/// Registering a new workflow is a data insert (Law 2); the reducer only ever `get`s a def.
#[derive(Debug, Clone, Default)]
pub struct WorkflowRegistry {
    defs: HashMap<String, WorkflowDef>,
}

impl WorkflowRegistry {
    /// TEST FIXTURES ONLY (X-MIG M11): the three retired built-in defs (`feature`, `bug`,
    /// `migration`) as a registry, for tests that want a def of that shape. The engine never
    /// registers them — every built-in is a preset (`crate::catalog::builtin_presets`), and the
    /// actor's registry holds only runtime-registered and per-run defs.
    #[doc(hidden)]
    pub fn legacy_fixtures() -> Self {
        let mut r = WorkflowRegistry::default();
        for def in [feature_def(), bug_def(), migration_def()] {
            r.register(def).expect("built-in workflow defs are valid");
        }
        r
    }
    /// Register (or replace) a workflow. Validates before inserting — and judges the def exactly
    /// as authored: an `executes_code` phase whose gate evaluates nothing, or a `verified_evidence`
    /// phase with no pin, is refused (see [`refuse_ungated_code_phases`] and
    /// [`refuse_unpinned_verified_evidence`]); nothing is injected or restored on the way in.
    pub fn register(&mut self, def: WorkflowDef) -> Result<(), WorkflowDefError> {
        refuse_reserved_id(&def)?;
        // (core#810) A user workflow never runs teamed, so a pool above 1 would seat no monitor.
        if let Some(p) = def.phases.iter().find(|p| p.pool_size() > 1) {
            return Err(WorkflowDefError::PoolOutsideTeamRun {
                phase: p.id.clone(),
            });
        }
        self.register_judged(def)
    }

    /// Every registration rule but the user-workflow-only ones (the reserved namespace, a pool above
    /// 1): shared by [`register`](Self::register)
    /// and [`register_composed`](Self::register_composed).
    fn register_judged(&mut self, def: WorkflowDef) -> Result<(), WorkflowDefError> {
        def.validate()?;
        // A def is judged AS AUTHORED (codex review on #414): nothing is injected or restored
        // at load. A same-id replacement that drops a shipped pin, or a `verified_evidence` phase
        // with no pin, is REFUSED with the phase named — never silently repaired into a gate
        // nobody chose. The shipped defs pin their gates explicitly.
        refuse_ungated_code_phases(&def)?;
        refuse_unpinned_verified_evidence(&def)?;
        self.defs.insert(def.id.clone(), def);
        Ok(())
    }

    /// Register the engine's OWN composed per-run def (`"<run>:plan-<rev>"`, DES-TEAMING-002
    /// §8.3) — the one path allowed into the reserved namespace [`register`](Self::register)
    /// refuses. Judged by every other registration rule. Crate-private: no launcher can call it.
    /// Its production caller is `plan::compose`, which judges every composed def through it; a
    /// composed def may also carry a phase `pool` above 1 (core#810), which [`register`](Self::register)
    /// refuses for a user workflow.
    pub(crate) fn register_composed(&mut self, def: WorkflowDef) -> Result<(), WorkflowDefError> {
        self.register_judged(def)
    }

    pub fn get(&self, id: &str) -> Option<&WorkflowDef> {
        self.defs.get(id)
    }
    pub fn ids(&self) -> Vec<String> {
        let mut v: Vec<String> = self.defs.keys().cloned().collect();
        v.sort();
        v
    }

    /// Parse + validate one [`WorkflowDef`] from a JSON file (no registration). Public so a caller
    /// (a CLI `workflow lint`, the studio) can check a drop-in file before committing it.
    pub fn def_from_file(path: impl AsRef<Path>) -> anyhow::Result<WorkflowDef> {
        let path = path.as_ref();
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("reading workflow file {}", path.display()))?;
        let def: WorkflowDef = serde_json::from_str(&raw)
            .with_context(|| format!("parsing workflow file {}", path.display()))?;
        refuse_reserved_id(&def)
            .and_then(|()| def.validate())
            .map_err(|e| anyhow::anyhow!("invalid workflow in {}: {e}", path.display()))?;
        Ok(def)
    }
}

/// (X-MIG M11) The `*.json` files left in a retired workflow overlay dir (`$WICKED_WORKFLOWS_DIR`,
/// else `~/.config/wicked-core/workflows`), sorted. The engine no longer loads them — a launch
/// resolves presets, then runtime-registered defs — so the actor names each ONCE at boot: an
/// operator who relied on a drop-in saves a preset instead. A missing or unreadable dir has none.
pub fn leftover_drop_ins(dir: &Path) -> Vec<std::path::PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<_> = rd
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    out.sort();
    out
}

/// A user-supplied workflow id may not take the reserved per-run plan shape — decided by the SAME
/// predicate the team-run detector uses ([`crate::plan::per_run_def_run_id`], DES-TEAMING-002 D1).
fn refuse_reserved_id(def: &WorkflowDef) -> Result<(), WorkflowDefError> {
    if crate::plan::per_run_def_run_id(&def.id).is_some() {
        return Err(WorkflowDefError::ReservedId { id: def.id.clone() });
    }
    Ok(())
}

/// An `executes_code` AGENT phase must have a gate that evaluates SOMETHING (F-039).
///
/// The gate layers keyed off `validator_pin` (the deterministic floor and the agent judge) are
/// both inert without one, and the evaluator≠creator policy pass default-allows on an empty
/// selection — so an auto-gated code phase with no pin folds `combined: true` over nothing
/// evaluated. That is what a governed `bug/fix` recorded: `agentVerdict: None,
/// hasDeterministicFloor: false, evaluatorPolicies: [], combined: true`. The phase whose entire
/// job is to change the code was the one phase nothing judged.
///
/// Satisfied by: a `validator_pin` (the shipped defs pin the built-in evidence floor onto
/// `feature/build`, `bug/fix`, `migration/execute` — layer 1 re-derives the diff, layer 2 has a
/// seat DISTINCT from the creator judge it), or a `human_confirm` gate (a human evaluates —
/// `migration/cutover`). Tool phases are exempt: their exit code is their gate. Pure query — the
/// ids of the phases that fail the rule, in declaration order — so a consumer can lint a def
/// before registering it.
pub fn ungated_code_phases(def: &WorkflowDef) -> Vec<String> {
    def.phases
        .iter()
        .filter(|phase| {
            let is_tool = matches!(phase.executor, PhaseExecutor::Tool { .. });
            let human_gate = matches!(phase.gate, GateSpec::HumanConfirm { .. });
            phase.executes_code && !is_tool && phase.validator_pin.is_none() && !human_gate
        })
        .map(|phase| phase.id.clone())
        .collect()
}

/// Registration REFUSES a def with any phase [`ungated_code_phases`] names — the contract is
/// that a workflow whose code phase would fold `combined: true` over nothing evaluated does not
/// load. The shipped defs pin their code phases explicitly (`bug/fix`, `feature/build`,
/// `migration/execute`); an author's def is told exactly which phase and the three remedies.
/// Refusal rather than repair (codex review on #414): a gate silently injected at load is a gate
/// nobody chose, and the cost of a refused def is a legible error at load — the same failure
/// shape every other `WorkflowDefError` has. The def is judged AS AUTHORED: a same-id overlay
/// copy that dropped a shipped pin is refused exactly like a def that never had one — nothing is
/// carried forward or injected on the way in.
fn refuse_ungated_code_phases(def: &WorkflowDef) -> Result<(), WorkflowDefError> {
    match ungated_code_phases(def).into_iter().next() {
        Some(phase) => Err(WorkflowDefError::GateEvaluatesNothing { phase }),
        None => Ok(()),
    }
}

/// A `verified_evidence` phase must be able to DELIVER the re-verification it declares
/// (FINDING-055): the flag's only reader is [`validator_pin`](PhaseDef::validator_pin), which
/// `attach_pinned_validators` loads and the gate re-runs. A flagged phase with no pin used to be
/// ARMED here with the built-in floor; a def is now judged as authored (codex review on #414) and
/// such a phase is REFUSED by name — the author pins the floor (`validator_pin:
/// "e2e7af1db9e48454"`) or a validator of their own, or drops the flag.
fn refuse_unpinned_verified_evidence(def: &WorkflowDef) -> Result<(), WorkflowDefError> {
    match def
        .phases
        .iter()
        .find(|p| p.verified_evidence && p.validator_pin.is_none())
    {
        Some(p) => Err(WorkflowDefError::UnverifiedEvidence {
            phase: p.id.clone(),
        }),
        None => Ok(()),
    }
}

/// `feature` — clarify(value) → design(strategy) → build(execution) → adversarial-review → test → review.
/// Gates: HumanConfirm after clarify + after adversarial-review; HumanConfirmIf(¬PASS) on test.
/// (QE acceptance, operator ruling 2026-10-10) What a workflow that makes application changes
/// requires: the defaults plus `qe_acceptance` — the launcher's QE acceptance PASS before
/// delivery, waived only by the run's own score (every dimension in its lowest band) or skipped
/// only by the operator's explicit word. `feature`, `bug`, `migration` and the `mcp-server`
/// drop-in declare it; `domain-extraction` makes no application change and does not.
fn app_change_instruments() -> Option<Vec<String>> {
    Some(
        [
            crate::assurance::DISTINCT_EVALUATOR,
            crate::assurance::JUDGE,
            crate::assurance::QE_ACCEPTANCE,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
    )
}

pub fn feature_def() -> WorkflowDef {
    WorkflowDef {
        base_skill_ref: None,
        id: "feature".to_string(),
        phases: vec![
            PhaseDef::new("clarify", StageKind::Recon).gate(
                GateType::Value,
                GateSpec::HumanConfirm {
                    unconditional: false,
                },
            ),
            PhaseDef::new("design", StageKind::Recon)
                .gate(GateType::Strategy, GateSpec::Auto)
                .after("clarify"),
            PhaseDef::new("build", StageKind::Build)
                .gate(GateType::Execution, GateSpec::Auto)
                .codes()
                .role(PhaseRole::Creator)
                .evidence_floor()
                .after("design"),
            PhaseDef::new("adversarial-review", StageKind::Review)
                .gate(
                    GateType::Execution,
                    GateSpec::HumanConfirm {
                        unconditional: false,
                    },
                )
                .role(PhaseRole::Evaluator)
                .evidence_floor()
                .after("build"),
            PhaseDef::new("test", StageKind::Test)
                .gate(
                    GateType::Execution,
                    GateSpec::HumanConfirmIf(GateCond::VerdictNotPass),
                )
                .verified()
                .evidence_floor()
                .after("build"),
            PhaseDef::new("review", StageKind::Review)
                .gate(GateType::Execution, GateSpec::Auto)
                .after("test"),
        ],
        required_instruments: app_change_instruments(),
    }
}

/// `bug` — triage(value) → reproduce(value) → fix(execution) → verify. Reproduce-first: `fix`
/// depends on `reproduce`; a bug is not fixed until the repro goes red→green.
/// The `bug` def's `fix` phase instructions (DES-L9, BC-60) — ONE line, folded onto the creator's
/// prompt after ` ||| `. The `bug` preset (X-MIG M1) carries this one constant. SHORT (≤ 90 ASCII bytes) on
/// purpose: the PTY carrier's canonical line is 1000 B for the WHOLE prompt (`PTY_PROMPT_LIMIT`),
/// and `execute_wrapped`'s budget test keeps ≥ 300 B of intent headroom fresh and ≥ 150 B after two
/// rework markers — the DES's 227 B wording left 19 B.
pub const BUG_FIX_SWEEP_INSTRUCTIONS: &str =
    "Update every consumer of behaviour this fix retires or changes: tests, docs, comments.";

pub fn bug_def() -> WorkflowDef {
    WorkflowDef {
        base_skill_ref: None,
        id: "bug".to_string(),
        phases: vec![
            PhaseDef::new("triage", StageKind::Recon).gate(GateType::Value, GateSpec::Auto),
            PhaseDef::new("reproduce", StageKind::Test)
                .gate(GateType::Value, GateSpec::Auto)
                .after("triage"),
            PhaseDef::new("fix", StageKind::Build)
                .gate(GateType::Execution, GateSpec::Auto)
                .codes()
                .role(PhaseRole::Creator)
                .evidence_floor()
                // (DES-L9, BC-60; core#432 items 1-2, F-3R2-022) A fix that retires or changes a
                // behaviour must sweep its consumers — the run that retired a redirect left the
                // tests, e2e gate, docs and comments assuming it. Prompt text, carried as DATA on
                // the phase (both carriers: this def and crew's mirror — pinned to one literal).
                .instructions(BUG_FIX_SWEEP_INSTRUCTIONS)
                .after("reproduce"),
            PhaseDef::new("verify", StageKind::Test)
                .gate(
                    GateType::Execution,
                    GateSpec::HumanConfirmIf(GateCond::VerdictNotPass),
                )
                .verified()
                .role(PhaseRole::Evaluator)
                .evidence_floor()
                .after("fix"),
        ],
        required_instruments: app_change_instruments(),
    }
}

/// `migration` — plan(strategy) → execute(execution) → cutover(UNCONDITIONAL human) → verify → cleanup(advisory).
/// `cutover` is the one gate the engagement dial can never downgrade.
///
/// A TEST FIXTURE since X-MIG M11 (`WorkflowRegistry::legacy_fixtures`): a launch naming
/// `migration` runs the built-in preset (M2); the engine never registers this def.
pub fn migration_def() -> WorkflowDef {
    WorkflowDef {
        base_skill_ref: None,
        id: "migration".to_string(),
        phases: vec![
            PhaseDef::new("plan", StageKind::Recon).gate(
                GateType::Strategy,
                GateSpec::HumanConfirm {
                    unconditional: false,
                },
            ),
            PhaseDef::new("execute", StageKind::Build)
                .gate(GateType::Execution, GateSpec::Auto)
                .codes()
                .role(PhaseRole::Creator)
                .evidence_floor()
                .after("plan"),
            PhaseDef::new("cutover", StageKind::Build)
                .gate(
                    GateType::Execution,
                    GateSpec::HumanConfirm {
                        unconditional: true,
                    },
                )
                .codes()
                .after("execute"),
            PhaseDef::new("verify", StageKind::Test)
                .gate(
                    GateType::Execution,
                    GateSpec::HumanConfirmIf(GateCond::VerdictNotPass),
                )
                .verified()
                .role(PhaseRole::Evaluator)
                .evidence_floor()
                .after("cutover"),
            PhaseDef::new("cleanup", StageKind::Build).after("verify"),
        ],
        required_instruments: app_change_instruments(),
    }
}

/// Placeholder for the run's repo root, substituted per run by [`crate::plan::bind_repo_paths`].
pub const REPO_ROOT_TOKEN: &str = "{repo_root}";
/// Placeholder for the run's engine-resolved code graph, substituted per run.
pub const CODE_GRAPH_DB_TOKEN: &str = "{code_graph_db}";

#[cfg(test)]
mod workflow_def_tests {
    use super::*;

    #[test]
    fn registry_seeds_the_builtin_workflows() {
        let r = WorkflowRegistry::legacy_fixtures();
        assert_eq!(r.ids(), vec!["bug", "feature", "migration"]);
    }

    #[test]
    fn preflight_refuses_a_missing_tool_binary_loudly() {
        let def = WorkflowDef {
            base_skill_ref: None,
            id: "tooly".to_string(),
            phases: vec![
                PhaseDef::new("index", StageKind::Recon).executor(PhaseExecutor::Tool {
                    cmd: vec!["definitely-not-a-real-binary-xyzzy".to_string()],
                }),
            ],
            required_instruments: None,
        };
        let err = preflight_tool_phases(&def).unwrap_err().to_string();
        assert!(err.contains("cannot start"), "loud refusal, got: {err}");
        assert!(
            err.contains("definitely-not-a-real-binary-xyzzy"),
            "names the missing tool, got: {err}"
        );
    }

    /// (PLAN G12) The draft render step never refuses a launch (it records `no_garden` itself); every
    /// other Tool is still preflighted.
    #[test]
    fn preflight_exempts_only_the_draft_render_command() {
        let render: Vec<String> = crate::draft_render::RENDER_CMD
            .iter()
            .map(|a| a.to_string())
            .collect();
        let def = WorkflowDef {
            base_skill_ref: None,
            id: "drafty".to_string(),
            phases: vec![
                PhaseDef::new("measure-pages", StageKind::Test)
                    .executor(PhaseExecutor::Tool { cmd: render }),
                PhaseDef::new("other", StageKind::Recon).executor(PhaseExecutor::Tool {
                    cmd: vec!["definitely-not-a-real-binary-xyzzy".to_string()],
                }),
            ],
            required_instruments: None,
        };
        let err = preflight_tool_phases(&def).unwrap_err().to_string();
        assert!(err.contains("'other'"), "{err}");
        assert!(!err.contains("measure-pages"), "{err}");
    }

    #[test]
    fn preflight_passes_agent_phases_and_resolvable_absolute_paths() {
        // Agent phases have no tool dependency — always pass.
        let agent_only = WorkflowDef {
            base_skill_ref: None,
            id: "agenty".to_string(),
            phases: vec![PhaseDef::new("explore", StageKind::Recon)],
            required_instruments: None,
        };
        assert!(preflight_tool_phases(&agent_only).is_ok());

        // An absolute path that exists resolves (existence check — cross-platform).
        let dir = std::env::temp_dir().join(format!("wicked-preflight-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("toolbin");
        std::fs::write(&file, b"#!/bin/sh\n").unwrap();
        let def = WorkflowDef {
            base_skill_ref: None,
            id: "tooly".to_string(),
            phases: vec![
                PhaseDef::new("index", StageKind::Recon).executor(PhaseExecutor::Tool {
                    cmd: vec![file.to_string_lossy().into_owned()],
                }),
            ],
            required_instruments: None,
        };
        assert!(preflight_tool_phases(&def).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn feature_has_the_designed_phase_shape() {
        let def = feature_def();
        let ids: Vec<&str> = def.phases.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "clarify",
                "design",
                "build",
                "adversarial-review",
                "test",
                "review"
            ]
        );
    }

    #[test]
    fn all_builtins_validate() {
        for def in [feature_def(), bug_def(), migration_def()] {
            def.validate()
                .unwrap_or_else(|e| panic!("{} invalid: {e}", def.id));
        }
    }

    #[test]
    fn reducer_can_branch_on_data_not_id() {
        // Law 2 proof: everything the reducer needs is a data field, reachable without matching on
        // the workflow id or a phase name. Here we derive "which phases pause a human" purely from
        // `gate` data — no `if id == "feature"`, no `match phase.id`.
        let def = feature_def();
        let human_phases: Vec<&str> = def
            .phases
            .iter()
            .filter(|p| matches!(p.gate, GateSpec::HumanConfirm { .. }))
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(human_phases, vec!["clarify", "adversarial-review"]);
    }

    #[test]
    fn evaluator_and_creator_are_distinct_phases() {
        // The evaluator≠creator split is data: build is the Creator, adversarial-review is the
        // Evaluator — a real seat-distinct second phase over the creator's output.
        let def = feature_def();
        let creator = def
            .phases
            .iter()
            .find(|p| p.role == PhaseRole::Creator)
            .unwrap();
        let evaluator = def
            .phases
            .iter()
            .find(|p| p.role == PhaseRole::Evaluator)
            .unwrap();
        assert_eq!(creator.id, "build");
        assert_eq!(evaluator.id, "adversarial-review");
        assert!(evaluator.depends_on.contains(&"build".to_string()));
    }

    #[test]
    fn migration_cutover_is_an_unconditional_gate() {
        let cutover = migration_def()
            .phases
            .into_iter()
            .find(|p| p.id == "cutover")
            .unwrap();
        assert_eq!(
            cutover.gate,
            GateSpec::HumanConfirm {
                unconditional: true
            }
        );
    }

    #[test]
    fn a_cyclic_def_is_rejected() {
        // A 2-cycle (a↔b) can't be laid out backward-only: whichever phase is declared first
        // depends on a later one, surfacing as a forward edge.
        let bad = WorkflowDef {
            base_skill_ref: None,
            id: "cyclic".to_string(),
            phases: vec![
                PhaseDef::new("a", StageKind::Build).after("b"),
                PhaseDef::new("b", StageKind::Build).after("a"),
            ],
            required_instruments: None,
        };
        assert!(matches!(
            bad.validate(),
            Err(WorkflowDefError::ForwardDependency { .. })
        ));
    }

    #[test]
    fn a_forward_or_self_dependency_is_rejected() {
        // Forward: "a" (declared first) depends on the later "b".
        let forward = WorkflowDef {
            base_skill_ref: None,
            id: "fwd".to_string(),
            phases: vec![
                PhaseDef::new("a", StageKind::Build).after("b"),
                PhaseDef::new("b", StageKind::Build),
            ],
            required_instruments: None,
        };
        assert!(matches!(
            forward.validate(),
            Err(WorkflowDefError::ForwardDependency { .. })
        ));
        // Self-dependency is also a forward edge (dp == i).
        let selfdep = WorkflowDef {
            base_skill_ref: None,
            id: "self".to_string(),
            phases: vec![PhaseDef::new("a", StageKind::Build).after("a")],
            required_instruments: None,
        };
        assert!(matches!(
            selfdep.validate(),
            Err(WorkflowDefError::ForwardDependency { .. })
        ));
    }

    #[test]
    fn plan_from_def_carries_skill_and_allowlist_onto_units() {
        // §4.1/§4.2: a phase's skill_ref + runtime allowlist ride onto its unit so the runner invokes
        // the right skill under least-privilege. A phase without a skill leaves both empty (authored path).
        let def = WorkflowDef {
            base_skill_ref: None,
            id: "skilled".to_string(),
            phases: vec![
                PhaseDef::new("build", StageKind::Build)
                    .skill("wicked-testing-execution", &["wicked-testing-authoring"]),
                PhaseDef::new("review", StageKind::Review).after("build"),
            ],
            required_instruments: None,
        };
        let units = crate::plan::plan_from_def(&def, "do it", "s");
        assert_eq!(
            units[0].skill_ref.as_deref(),
            Some("wicked-testing-execution")
        );
        assert_eq!(
            units[0].allowed_skills,
            vec!["wicked-testing-authoring".to_string()]
        );
        assert!(
            units[1].skill_ref.is_none(),
            "unskilled phase ⇒ authored path"
        );
        assert!(units[1].allowed_skills.is_empty());
    }

    #[test]
    fn a_backward_dep_listed_twice_is_not_a_false_cycle() {
        // Regression: the old Kahn indeg miscounted duplicate deps and reported a phantom cycle.
        let dup = WorkflowDef {
            base_skill_ref: None,
            id: "dup".to_string(),
            phases: vec![
                PhaseDef::new("a", StageKind::Build),
                PhaseDef {
                    depends_on: vec!["a".to_string(), "a".to_string()],
                    ..PhaseDef::new("b", StageKind::Build)
                },
            ],
            required_instruments: None,
        };
        assert_eq!(dup.validate(), Ok(()));
    }

    #[test]
    fn an_unknown_dependency_is_rejected() {
        let bad = WorkflowDef {
            base_skill_ref: None,
            id: "dangling".to_string(),
            phases: vec![PhaseDef::new("a", StageKind::Build).after("ghost")],
            required_instruments: None,
        };
        assert!(matches!(
            bad.validate(),
            Err(WorkflowDefError::UnknownDependency { .. })
        ));
    }

    // ---- data-driven registration (Law 2): a workflow is a JSON file, not a code edit ----

    /// A private, collision-free scratch dir for a filesystem test (no tempfile dep; process id +
    /// a per-test tag keep parallel tests disjoint). Best-effort cleanup on drop.
    struct ScratchDir(std::path::PathBuf);
    impl ScratchDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("wicked-wf-{}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            ScratchDir(dir)
        }
        fn write(&self, name: &str, body: &str) {
            std::fs::write(self.0.join(name), body).unwrap();
        }
    }
    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// DES-L9 (BC-60, core#432 items 1-2): the `bug` def's `fix` phase carries the retired-behaviour
    /// sweep as ONE line of `instructions` — the planner folds it onto the creator's prompt after the
    /// single-line separator, no other phase gains text, and the literal is the one crew's mirror pins.
    #[test]
    fn bug_fix_carries_the_retired_behaviour_sweep_as_one_line_of_instructions() {
        let def = bug_def();
        let fix = def
            .phases
            .iter()
            .find(|p| p.id == "fix")
            .expect("bug has a fix phase");
        assert_eq!(
            fix.instructions.as_deref(),
            Some(BUG_FIX_SWEEP_INSTRUCTIONS)
        );
        assert!(
            !BUG_FIX_SWEEP_INSTRUCTIONS.contains('\n'),
            "one line — the PTY runner submits a newline as an early turn end"
        );
        assert!(BUG_FIX_SWEEP_INSTRUCTIONS
            .starts_with("Update every consumer of behaviour this fix retires or changes"));
        assert!(
            BUG_FIX_SWEEP_INSTRUCTIONS.is_ascii() && BUG_FIX_SWEEP_INSTRUCTIONS.len() <= 90,
            "the line rides the PTY carrier's 1000 B prompt budget (execute_wrapped's headroom test)"
        );
        for p in def.phases.iter().filter(|p| p.id != "fix") {
            assert!(
                p.instructions.is_none(),
                "{} keeps the historical prompt shape",
                p.id
            );
        }
        let units = crate::plan_from_def(&def, "500 on empty cart", "s");
        let fix_unit = units
            .iter()
            .find(|u| u.description.starts_with("fix"))
            .unwrap();
        assert!(
            fix_unit
                .description
                .contains(" ||| Update every consumer of behaviour this fix retires"),
            "{}",
            fix_unit.description
        );
        assert!(!fix_unit.description.contains('\n'));
    }

    /// core#468: the base skill's precedence — the def's own field wins (a name, or the explicit
    /// `""` opt-out), else the engine-config default; blank anywhere means "no base skill" — and
    /// the field round-trips through the drop-in JSON while a def that declares none serializes
    /// WITHOUT the key (the shipped mirrors stay byte-identical; `deny_unknown_fields` still
    /// refuses a misspelling).
    #[test]
    fn the_base_skill_ref_resolves_def_first_then_default_and_round_trips() {
        let name = "wicked-garden-governed-worker";
        assert_eq!(
            resolve_base_skill_ref(Some(name), Some("other")).as_deref(),
            Some(name),
            "the def's declaration wins"
        );
        assert_eq!(
            resolve_base_skill_ref(Some(""), Some(name)),
            None,
            "the explicit empty opt-out wins over the default"
        );
        assert_eq!(
            resolve_base_skill_ref(Some("  "), Some(name)),
            None,
            "…and so does a blank one"
        );
        assert_eq!(
            resolve_base_skill_ref(None, Some(&format!(" {name} "))).as_deref(),
            Some(name),
            "no declaration ⇒ the (trimmed) default"
        );
        assert_eq!(resolve_base_skill_ref(None, Some("")), None);
        assert_eq!(resolve_base_skill_ref(None, None), None);

        let mut def = bug_def();
        assert!(
            !serde_json::to_string(&def)
                .unwrap()
                .contains("base_skill_ref"),
            "a def without a base skill serializes without the key"
        );
        def.base_skill_ref = Some(name.to_string());
        let json = serde_json::to_string_pretty(&def).unwrap();
        assert!(json.contains(&format!("\"base_skill_ref\": \"{name}\"")));
        let back: WorkflowDef = serde_json::from_str(&json).unwrap();
        assert_eq!(back, def);
        assert_eq!(base_skill_ref_for(Some(&back)).as_deref(), Some(name));
        let err = serde_json::from_str::<WorkflowDef>(
            r#"{"id":"x","base_skill":"typo","phases":[{"id":"a"}]}"#,
        )
        .expect_err("a misspelled def field is a loud parse error");
        assert!(err.to_string().contains("base_skill"), "{err}");
    }

    #[test]
    fn a_builtin_def_round_trips_through_json() {
        // The wire shape a non-maintainer authors IS the in-memory def: serialize → parse → equal.
        // If this fails, the drop-in JSON contract drifted from the type.
        let def = feature_def();
        let json = serde_json::to_string_pretty(&def).unwrap();
        let back: WorkflowDef = serde_json::from_str(&json).unwrap();
        assert_eq!(def, back);
    }

    /// The `mcp-server` preset is governed exactly as designed (DES-mcp-server-workflow): ten
    /// phases in order, two creators with evidence-floor pins, one verify-floor phase (`test`),
    /// two cold evaluators after `test`, the `install-plan` dry run (core#820) and an
    /// operator-gated Tool phase `install` that carries no pin (it leaves the tree unchanged, so the
    /// evidence floor would deny it) and runs the choice its gate recorded. No `deliver` phase —
    /// a delivering launch hands the engine its deliver step (M12 places it before the consent chain).
    #[test]
    fn mcp_server_drop_in_is_governed_as_designed() {
        // (X-MIG M12/M11) The shipped def is the built-in preset as the engine composes it.
        let def = crate::preset::builtin_preset_def("mcp-server");
        assert_eq!(def.id, "mcp-server");
        assert!(def.base_skill_ref.is_none(), "no base_skill_ref");
        let ids: Vec<&str> = def.phases.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "scope",
                "source-discovery",
                "design",
                "scaffold",
                "build",
                "test",
                "security-review",
                "observability-review",
                "install-plan",
                "install"
            ]
        );
        let phase = |id: &str| def.phases.iter().find(|p| p.id == id).unwrap();
        const FLOOR: &str = "e2e7af1db9e48454";

        let coders: Vec<&str> = def
            .phases
            .iter()
            .filter(|p| p.executes_code)
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(coders, ["scaffold", "build"]);
        for (id, inputs) in [
            ("scaffold", ["scope", "design"]),
            ("build", ["design", "scaffold"]),
        ] {
            let creator = phase(id);
            assert_eq!(creator.validator_pin.as_deref(), Some(FLOOR));
            assert_eq!(creator.gate, GateSpec::Auto);
            assert_eq!(creator.depends_on, inputs);
        }
        assert_eq!(phase("test").depends_on, vec!["build".to_string()]);
        let creators: Vec<&str> = def
            .phases
            .iter()
            .filter(|p| p.role == PhaseRole::Creator)
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(creators, ["scaffold", "build"]);

        let verified: Vec<&str> = def
            .phases
            .iter()
            .filter(|p| p.verified_evidence)
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(
            verified,
            ["test"],
            "test is the only verified_evidence phase"
        );
        assert_eq!(phase("test").validator_pin.as_deref(), Some(FLOOR));

        for review in ["security-review", "observability-review"] {
            let p = phase(review);
            assert_eq!(p.role, PhaseRole::Evaluator, "{review} plays evaluator");
            assert_eq!(
                p.depends_on,
                vec!["test".to_string()],
                "{review} runs after test"
            );
        }

        // (core#820) The dry run the consent gate lists: an auto-gated Tool phase after both
        // reviews, running the same launcher with `--dry-run --json`, writing nothing.
        let plan = phase("install-plan");
        match &plan.executor {
            PhaseExecutor::Tool { cmd } => assert!(
                cmd[2].contains("scripts/mcp/install.py --from-run --dry-run --json"),
                "{cmd:?}"
            ),
            other => panic!("install-plan must be a Tool executor, got {other:?}"),
        }
        assert_eq!(plan.gate, GateSpec::Auto);
        assert!(!plan.executes_code && plan.validator_pin.is_none());
        assert_eq!(
            plan.depends_on,
            vec![
                "security-review".to_string(),
                "observability-review".to_string()
            ]
        );

        let install = phase("install");
        match &install.executor {
            PhaseExecutor::Tool { cmd } => {
                assert!(
                    cmd.iter().any(|a| a.contains("scripts/mcp/install.py")),
                    "install's cmd names scripts/mcp/install.py: {cmd:?}"
                );
                // (core#802) No login shell: `-l` re-sources the operator's profile, whose PATH
                // resolved a different wicked-garden than the published snapshot. The script is
                // run from the garden root the engine hands the Tool phase, never from PATH.
                assert_eq!(cmd[..2], ["bash".to_string(), "-c".to_string()], "{cmd:?}");
                assert!(
                    cmd[2].contains("${WICKED_GARDEN_ROOT:?")
                        && cmd[2].contains("/scripts/wicked-garden\" run scripts/mcp/install.py"),
                    "install runs the handed garden root's launcher: {cmd:?}"
                );
                assert!(!cmd[2].contains("npx"), "no PATH/npx fallback: {cmd:?}");
                // (core#820) It installs exactly the choice the operator approved.
                assert!(
                    cmd[2].contains("--target \"${WICKED_CONSENT_CHOICE:?"),
                    "install runs the recorded consent choice: {cmd:?}"
                );
            }
            other => panic!("install must be a Tool executor, got {other:?}"),
        }
        // (core#801) The operator consents BEFORE the install writes anything.
        assert_eq!(
            install.gate,
            GateSpec::ConsentBefore,
            "install asks for consent before it runs"
        );
        assert!(install.validator_pin.is_none(), "install carries no pin");
        assert!(install.skill_ref.is_none(), "install carries no skill_ref");
        assert!(!install.executes_code && !install.verified_evidence);
        assert_eq!(install.depends_on, vec!["install-plan".to_string()]);

        for p in &def.phases {
            assert!(
                p.instructions
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()),
                "{} carries non-empty instructions (install's are its gate card)",
                p.id
            );
            assert!(
                p.required_deliverables.is_empty(),
                "{} declares no deliverables",
                p.id
            );
        }
        let mut skills: Vec<&str> = def
            .phases
            .iter()
            .filter_map(|p| p.skill_ref.as_deref())
            .collect();
        skills.sort_unstable();
        skills.dedup();
        assert_eq!(
            skills,
            [
                "wicked-garden-mcp-scaffold",
                "wicked-garden-platform-security-engineer",
                "wicked-garden-qe-contract-testing-engineer",
                "wicked-garden-qe-observability-test-engineer"
            ]
        );
        assert!(
            def.phases.iter().all(|p| p.id != "deliver"),
            "deliver is composed by wicked-crew, never authored here"
        );
        // Registration accepts it: the F-039 / FINDING-055 rules hold as authored.
        let mut reg = WorkflowRegistry::default();
        reg.register(def).expect("mcp-server registers");
    }

    /// F-039: an `executes_code` agent phase with an `auto` gate and no pin would fold `combined:
    /// true` over nothing evaluated — registration REFUSES it by name ("gate evaluates nothing:
    /// <phase>"), the pure lint names it, and a pin / a human gate / a Tool executor each satisfy
    /// the rule so the shipped built-ins load untouched.
    #[test]
    fn a_code_phase_whose_gate_evaluates_nothing_is_refused_at_registration() {
        let ungated = WorkflowDef {
            base_skill_ref: None,
            id: "ungated".to_string(),
            phases: vec![
                PhaseDef::new("triage", StageKind::Recon),
                PhaseDef::new("fix", StageKind::Build)
                    .gate(GateType::Execution, GateSpec::Auto)
                    .codes()
                    .role(PhaseRole::Creator)
                    .after("triage"),
            ],
            required_instruments: None,
        };
        assert_eq!(
            ungated_code_phases(&ungated),
            vec!["fix".to_string()],
            "the lint names exactly the code phase whose gate evaluates nothing"
        );
        let mut reg = WorkflowRegistry::default();
        let err = reg
            .register(ungated)
            .expect_err("a code phase with no pin and no human gate must be refused");
        assert_eq!(
            err,
            WorkflowDefError::GateEvaluatesNothing {
                phase: "fix".to_string()
            }
        );
        let msg = err.to_string();
        assert!(
            msg.starts_with("gate evaluates nothing: fix")
                && msg.contains(crate::builtin_floors::EVIDENCE_FLOOR_PIN)
                && msg.contains("human_confirm"),
            "the error names the phase and every remedy: {msg}"
        );
        assert!(
            reg.get("ungated").is_none(),
            "a refused def is not registered"
        );

        // The three ways an author satisfies the rule — each registers and is left as authored.
        let with = |id: &str, fix: PhaseDef| WorkflowDef {
            base_skill_ref: None,
            id: id.to_string(),
            phases: vec![fix],
            required_instruments: None,
        };
        let own_pin = PhaseDef {
            validator_pin: Some("authors-own-pin".to_string()),
            ..PhaseDef::new("fix", StageKind::Build).codes()
        };
        let human = PhaseDef::new("cutover", StageKind::Build)
            .gate(
                GateType::Execution,
                GateSpec::HumanConfirm {
                    unconditional: true,
                },
            )
            .codes();
        let tool = PhaseDef {
            executes_code: true,
            ..PhaseDef::new("apply", StageKind::Build).executor(PhaseExecutor::Tool {
                cmd: vec!["true".to_string()],
            })
        };
        for (id, phase) in [("pinned", own_pin), ("human", human), ("tool", tool)] {
            assert!(
                ungated_code_phases(&with(id, phase.clone())).is_empty(),
                "{id}"
            );
            reg.register(with(id, phase.clone())).unwrap();
            assert_eq!(
                reg.get(id).unwrap().phases[0].validator_pin,
                phase.validator_pin,
                "`{id}` satisfies the rule on its own terms and is left exactly as authored"
            );
        }
        // `verified_evidence` on its own arms nothing (codex review on #414: no injection at
        // load) — a flagged, unpinned CODE phase is still a code phase whose gate evaluates
        // nothing, and is refused by this rule (the evidence rule would refuse it next).
        assert_eq!(
            reg.register(with(
                "verified",
                PhaseDef::new("fix", StageKind::Build).codes().verified(),
            ))
            .expect_err("a flag is not a gate"),
            WorkflowDefError::GateEvaluatesNothing {
                phase: "fix".to_string()
            }
        );
        // A same-id re-registration that DROPPED a shipped pin is refused AS AUTHORED — nothing
        // is restored behind the author's back, and the registered def stands untouched.
        reg.register(bug_def()).unwrap();
        let mut stripped = bug_def();
        for p in stripped.phases.iter_mut() {
            p.validator_pin = None;
        }
        assert_eq!(
            reg.register(stripped).expect_err("refused as authored"),
            WorkflowDefError::GateEvaluatesNothing {
                phase: "fix".to_string()
            }
        );
        assert_eq!(
            reg.get("bug")
                .unwrap()
                .phases
                .iter()
                .find(|p| p.id == "fix")
                .unwrap()
                .validator_pin,
            bug_def()
                .phases
                .iter()
                .find(|p| p.id == "fix")
                .unwrap()
                .validator_pin,
            "the shipped def stands"
        );
        // Every shipped built-in already carries its pins: the lint is silent on them.
        for id in WorkflowRegistry::legacy_fixtures().ids() {
            let def = WorkflowRegistry::legacy_fixtures();
            assert!(
                ungated_code_phases(def.get(&id).unwrap()).is_empty(),
                "built-in `{id}` ships a code phase with no gate"
            );
        }
    }

    /// FINDING-055 → codex review on #414: a phase declaring `verified_evidence` with no pin of its
    /// own is REFUSED at registration, naming the phase; a phase-specific pin is taken as authored;
    /// an unflagged phase is not touched. Enforcement of a declaration by refusal, not by injection.
    #[test]
    fn verified_evidence_without_a_pin_is_refused_at_registration() {
        let mut reg = WorkflowRegistry::default();
        let err = reg
            .register(WorkflowDef {
                base_skill_ref: None,
                id: "declares".to_string(),
                phases: vec![
                    PhaseDef::new("work", StageKind::Build)
                        .codes()
                        .evidence_floor(),
                    PhaseDef::new("check", StageKind::Test)
                        .verified()
                        .after("work"),
                ],
                required_instruments: None,
            })
            .expect_err("a flagged, unpinned phase is refused");
        assert_eq!(
            err,
            WorkflowDefError::UnverifiedEvidence {
                phase: "check".to_string()
            }
        );
        let msg = err.to_string();
        assert!(
            msg.starts_with("verified_evidence declared but nothing pinned: check")
                && msg.contains(crate::builtin_floors::EVIDENCE_FLOOR_PIN),
            "{msg}"
        );
        assert!(reg.get("declares").is_none());
        // As authored with its own pin (or the floor) it registers, and nothing else is touched.
        reg.register(WorkflowDef {
            base_skill_ref: None,
            id: "declares".to_string(),
            phases: vec![
                PhaseDef::new("work", StageKind::Build)
                    .codes()
                    .evidence_floor(),
                PhaseDef::new("check", StageKind::Test)
                    .verified()
                    .evidence_floor()
                    .after("work"),
                PhaseDef::new("unflagged", StageKind::Test).after("work"),
                PhaseDef {
                    validator_pin: Some("authors-own-pin".to_string()),
                    ..PhaseDef::new("custom", StageKind::Test)
                        .verified()
                        .after("work")
                },
            ],
            required_instruments: None,
        })
        .unwrap();
        let def = reg.get("declares").unwrap();
        let pin = |id: &str| {
            def.phases
                .iter()
                .find(|p| p.id == id)
                .unwrap()
                .validator_pin
                .clone()
        };
        assert_eq!(
            pin("check").as_deref(),
            Some(crate::builtin_floors::EVIDENCE_FLOOR_PIN)
        );
        assert_eq!(pin("custom").as_deref(), Some("authors-own-pin"));
        assert_eq!(pin("unflagged"), None, "an unflagged phase gains nothing");
    }

    /// FINDING-055, the shipped subject and the closed class.
    ///
    /// `feature`'s `test` phase declared `verified_evidence` and gated nothing: the flag has no
    /// reader; the one re-verify mechanism is the validator pin, and the phase pinned none.
    /// Asserted on the legacy defs and every built-in preset's composed def (X-MIG M11: the shipped
    /// set), the defs `attach_pinned_validators` reads —
    /// not on the builder, whose JSON mirror deliberately stays untouched (registration is where
    /// the declaration is made true).
    ///
    /// Then the class, not just the instance: after registration NO phase anywhere may declare the
    /// flag without a pin, so a new workflow shipping the same inert declaration fails here.
    #[test]
    fn no_registered_phase_declares_verified_evidence_it_cannot_deliver() {
        let mut reg = WorkflowRegistry::legacy_fixtures();
        // (X-MIG M11) The built-in presets' composed defs are the registered set that ships now.
        for (name, _) in crate::catalog::builtin_presets() {
            let def = crate::preset::builtin_preset_def(name);
            reg.register_composed(def)
                .expect("a composed built-in registers");
        }

        // The instance the finding named.
        let test_phase = reg
            .get("feature")
            .unwrap()
            .phases
            .iter()
            .find(|p| p.id == "test")
            .expect("feature has a test phase");
        assert!(
            test_phase.verified_evidence,
            "the declaration is authored explicitly"
        );
        assert_eq!(
            test_phase.validator_pin.as_deref(),
            Some(crate::builtin_floors::EVIDENCE_FLOOR_PIN),
            "feature/test declares verified_evidence AND pins the floor as authored — registration \
             refuses the flag without a pin"
        );

        // The class.
        let mut declared = 0;
        for id in reg.ids() {
            for p in &reg.get(&id).unwrap().phases {
                if p.verified_evidence {
                    declared += 1;
                    assert!(
                        p.validator_pin.is_some(),
                        "workflow `{id}` phase `{}` declares verified_evidence with no validator \
                         pin — the flag gates nothing without one (FINDING-055)",
                        p.id
                    );
                }
            }
        }
        // Vacuity guard: feature/test, bug/verify, migration/verify, and the walkthrough review.
        assert!(
            declared >= 4,
            "expected the shipped defs to declare verified_evidence somewhere; found {declared}"
        );
    }

    /// Codex review on #414: a def is taken AS AUTHORED on every registration — a same-id
    /// re-registration that drops a pin is refused exactly like a fresh one, and a fresh id with a
    /// non-code, unflagged phase registers exactly as written (nothing invented, nothing restored).
    #[test]
    fn reregistration_is_judged_as_authored_too() {
        let pin_of = |reg: &WorkflowRegistry, id: &str, phase: &str| {
            reg.get(id)
                .unwrap()
                .phases
                .iter()
                .find(|p| p.id == phase)
                .unwrap()
                .validator_pin
                .clone()
        };
        let pinned = |id: &str| WorkflowDef {
            base_skill_ref: None,
            id: id.to_string(),
            phases: vec![
                PhaseDef::new("work", StageKind::Build)
                    .codes()
                    .evidence_floor(),
                PhaseDef::new("check", StageKind::Test)
                    .verified()
                    .evidence_floor()
                    .after("work"),
            ],
            required_instruments: None,
        };
        let mut reg = WorkflowRegistry::default();
        reg.register(pinned("wf")).unwrap();
        assert_eq!(
            pin_of(&reg, "wf", "check").as_deref(),
            Some(crate::builtin_floors::EVIDENCE_FLOOR_PIN)
        );
        // Same id, the check's pin dropped (flag kept): refused — nothing is restored.
        let mut dropped = pinned("wf");
        dropped.phases[1].validator_pin = None;
        assert_eq!(
            reg.register(dropped).expect_err("refused as authored"),
            WorkflowDefError::UnverifiedEvidence {
                phase: "check".to_string()
            }
        );
        // Same id, the CODE phase's pin dropped: refused — nothing is carried forward.
        let mut ungated = pinned("wf");
        ungated.phases[0].validator_pin = None;
        assert_eq!(
            reg.register(ungated).expect_err("refused as authored"),
            WorkflowDefError::GateEvaluatesNothing {
                phase: "work".to_string()
            }
        );
        assert_eq!(
            pin_of(&reg, "wf", "check").as_deref(),
            Some(crate::builtin_floors::EVIDENCE_FLOOR_PIN),
            "the registered def is untouched by a refused replacement"
        );
        // A fresh id whose check is neither flagged nor pinned registers exactly as written.
        reg.register(WorkflowDef {
            base_skill_ref: None,
            id: "wf-unverified".to_string(),
            phases: vec![
                PhaseDef::new("work", StageKind::Build)
                    .codes()
                    .evidence_floor(),
                PhaseDef::new("check", StageKind::Test).after("work"),
            ],
            required_instruments: None,
        })
        .unwrap();
        assert_eq!(pin_of(&reg, "wf-unverified", "check"), None);
    }

    /// core#810: `pool` parses (absent = 1, skipped on the wire), and validation bounds it to
    /// `1..=MAX_POOL` — refusing 0, MAX_POOL + 1 and a pool above 1 on a Tool phase by name.
    #[test]
    fn phase_pool_parses_defaults_to_one_and_is_bounded_810() {
        let p: PhaseDef = serde_json::from_value(serde_json::json!({"id": "x"})).unwrap();
        assert_eq!((p.pool, p.pool_size()), (None, 1));
        assert!(serde_json::to_value(&p).unwrap().get("pool").is_none());
        let p: PhaseDef =
            serde_json::from_value(serde_json::json!({"id": "x", "pool": 3})).unwrap();
        assert_eq!(p.pool_size(), 3);
        let def = |pool: u8, tool: bool| {
            let mut ph = PhaseDef::new("x", StageKind::Build);
            ph.pool = Some(pool);
            if tool {
                ph.executor = PhaseExecutor::Tool {
                    cmd: vec!["true".into()],
                };
            }
            WorkflowDef {
                id: "wf-pool".into(),
                phases: vec![ph],
                ..feature_def()
            }
        };
        assert!(def(1, false).validate().is_ok());
        assert!(def(MAX_POOL, false).validate().is_ok());
        assert!(def(1, true).validate().is_ok());
        for (pool, tool) in [(0, false), (MAX_POOL + 1, false), (2, true)] {
            assert_eq!(
                def(pool, tool).validate(),
                Err(WorkflowDefError::PoolOutOfRange {
                    phase: "x".into(),
                    pool
                }),
                "pool {pool} tool {tool}"
            );
        }
        assert_eq!(MAX_POOL, 4);
        // A USER workflow never runs teamed: a pool above 1 is refused at registration (loud),
        // a pool of 1 registers, and the engine's own composed def keeps its pool.
        let mut reg = WorkflowRegistry::default();
        assert_eq!(
            reg.register(def(2, false)),
            Err(WorkflowDefError::PoolOutsideTeamRun { phase: "x".into() })
        );
        assert!(reg.register(def(1, false)).is_ok());
        assert!(reg.register_composed(def(3, false)).is_ok());
    }

    // ---- DES-TEAMING-002 D1: the per-run plan namespace is reserved ----

    fn def_with_id(id: &str) -> WorkflowDef {
        WorkflowDef {
            id: id.to_string(),
            ..feature_def()
        }
    }

    /// A user workflow may not claim a `"<run>:plan-<rev>"` id (nor anything containing
    /// `":plan-"`): refused with the named reason. Look-alikes without the marker register.
    #[test]
    fn a_user_workflow_cannot_claim_the_per_run_plan_namespace() {
        let mut reg = WorkflowRegistry::default();
        // Exactly the ids the team-run detector could match (`plan::per_run_def_run_id`).
        for id in ["r1:plan-1", "abc:plan-12"] {
            assert_eq!(
                reg.register(def_with_id(id)),
                Err(WorkflowDefError::ReservedId { id: id.to_string() }),
                "{id}"
            );
            assert!(reg.get(id).is_none(), "{id} must not be registered");
        }
        assert_eq!(
            WorkflowDefError::ReservedId {
                id: "r1:plan-1".into()
            }
            .to_string(),
            "reserved workflow id: r1:plan-1 \u{2014} the shape \"<run>:plan-<rev>\" names an \
             engine-composed per-run plan and cannot be supplied by a user workflow; rename it"
        );
        // Everything the detector can never match registers — including `:plan-1`, whose empty
        // run prefix the predicate rejects.
        assert_eq!(crate::plan::per_run_def_run_id(":plan-1"), None);
        for id in [
            "x:plan-a",
            "team:plan-review",
            "r1:plan-0",
            "r1:plan-01",
            ":plan-1",
            "plan-1",
            "plan",
            "r1-plan-1",
            "r1:planx-1",
        ] {
            reg.register(def_with_id(id))
                .unwrap_or_else(|e| panic!("{id} is no reserved id: {e}"));
        }
    }

    /// A def file is refused it too (the parse-and-validate helper a lint uses).
    #[test]
    fn a_drop_in_file_cannot_claim_the_per_run_plan_namespace() {
        let dir = ScratchDir::new("d1-reserved");
        dir.write(
            "sneaky.json",
            &serde_json::to_string(&def_with_id("r1:plan-1")).unwrap(),
        );
        let err = WorkflowRegistry::def_from_file(dir.0.join("sneaky.json"))
            .expect_err("reserved id in a drop-in is refused");
        assert!(
            err.to_string().contains("reserved workflow id: r1:plan-1"),
            "{err}"
        );
    }

    /// Only the engine's composed-def path registers it — and that def plans as a TEAM run, while
    /// look-alike ids planned under a matching session stay non-team.
    #[test]
    fn only_the_engine_registers_a_per_run_plan_and_look_alikes_stay_non_team() {
        let mut reg = WorkflowRegistry::default();
        reg.register_composed(def_with_id("r1:plan-1"))
            .expect("the engine's own composed def registers");
        let def = reg.get("r1:plan-1").expect("registered").clone();
        assert!(crate::plan::plan_from_def(&def, "x", "r1")
            .iter()
            .all(|u| u.team_run));
        for (id, sid) in [("plan-1", "plan"), ("x:plan-a", "x"), ("plan-1", "x")] {
            assert!(
                crate::plan::plan_from_def(&def_with_id(id), "i", sid)
                    .iter()
                    .all(|u| !u.team_run),
                "{id} under {sid}"
            );
        }
    }
}

#[cfg(test)]
mod escalation_action_tests {
    use super::HumanDecision;
    use crate::repo_checks::FloorRerunMode;

    /// (core#469 / core#467) The one parser for the escalation arms' wire tokens.
    #[test]
    fn the_escalation_tokens_parse_and_nothing_else_does() {
        assert!(matches!(
            HumanDecision::escalation_action("extend"),
            Some(HumanDecision::FloorRerun(FloorRerunMode::Extend))
        ));
        assert!(matches!(
            HumanDecision::escalation_action("targeted"),
            Some(HumanDecision::FloorRerun(FloorRerunMode::Targeted))
        ));
        assert!(matches!(
            HumanDecision::escalation_action("accept_partial"),
            Some(HumanDecision::FloorRerun(FloorRerunMode::AcceptPartial))
        ));
        assert!(matches!(
            HumanDecision::escalation_action("accept_suggestion"),
            Some(HumanDecision::AcceptSuggestion)
        ));
        assert!(matches!(
            HumanDecision::escalation_action("rejudge"),
            Some(HumanDecision::Rejudge)
        ));
        assert!(matches!(
            HumanDecision::escalation_action("retry_qe"),
            Some(HumanDecision::RetryQe)
        ));
        for other in [
            "approve",
            "reject",
            "request_changes",
            "edit_plan",
            "Extend",
            "Rejudge",
            "",
        ] {
            assert!(HumanDecision::escalation_action(other).is_none(), "{other}");
        }
        // The wire token round-trips through the mode.
        for m in [
            FloorRerunMode::Extend,
            FloorRerunMode::Targeted,
            FloorRerunMode::AcceptPartial,
        ] {
            assert!(matches!(
                HumanDecision::escalation_action(m.as_wire()),
                Some(HumanDecision::FloorRerun(x)) if x == m
            ));
        }
    }
}
