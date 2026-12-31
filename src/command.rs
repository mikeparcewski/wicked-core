//! The command channel into the store actor. Every command carries its own reply sender (a
//! oneshot, modeled with a `std::sync::mpsc` channel) so callers get a typed result back while all
//! store access stays serialized on the single actor thread.

use crate::campaign::{Campaign, CampaignDef, CampaignGateDecision, CampaignStatus, NodeOutcome};
use crate::domain::SessionStatus;
use crate::event::CoreEvent;
use crate::gate_hook::HookDrainSummary;
use crate::repo::{RepoEntry, RepoSpec};
use crate::workflow::{HumanDecision, StepOutput};
use std::path::PathBuf;
use std::sync::mpsc::Sender;

/// (core#1822) What a decision council reports to whoever convened it: `Convened(seats)` once its
/// ballots START (the council worker polled its drawn voters), then `Ruled` with the verdict. A
/// council that never reports `Convened` never voted.
#[derive(Debug)]
pub(crate) enum CouncilReply {
    Convened(Vec<String>),
    Ruled(anyhow::Result<crate::decision::DecisionVerdict>),
}

/// A request processed by the [`crate::actor`] store-owning thread. Internal — callers use the
/// typed methods on [`crate::Core`].
pub(crate) enum Command {
    /// Liveness probe: emit a `Heartbeat` to subscribers and ack.
    Ping(Sender<()>),
    /// Enumerate the agent session ids currently on the store (the read the UI needs first).
    Sessions(Sender<anyhow::Result<Vec<String>>>),
    /// Every session + its ordered units — what the UI builds its project list from.
    Projects(Sender<anyhow::Result<Vec<crate::SessionView>>>),
    /// (core#1346) One run's session + its ordered units; `None` for a run the store does not hold.
    Project {
        run_id: String,
        reply: Sender<anyhow::Result<Option<crate::SessionView>>>,
    },
    /// A unit's captured work output (transcript), if any — a REJECTED unit answers with its
    /// partial output (usability review #1); `None` only when no output was ever stored.
    WorkOutput(String, Sender<Option<String>>),
    /// A unit's full transcript RECORD — resolved or rejected, output + resolution flag +
    /// structured denial (usability review #1) — or, with an attempt, that attempt's record
    /// (core#791, [`crate::domain::get_unit_transcript_at`]).
    UnitTranscript(
        String,
        Option<u32>,
        Sender<Option<crate::domain::UnitTranscript>>,
    ),
    /// Register a live event subscriber.
    Subscribe(Sender<CoreEvent>),
    /// Run a full governed session (fire-and-forget — progress + outcome arrive as `CoreEvent`s,
    /// including `CoreEvent::Error` on failure). Runs on the actor thread (the single writer).
    Launch(crate::LaunchSpec),
    /// Drain a run's out-of-process gate-hook decisions (`decisions.ndjson`) into the store. The
    /// actor is the ONLY writer of those claims (the hook itself never writes the store) — this is
    /// the single-writer reconciliation of the wrapped-CLI governance path.
    ApplyHookDecisions {
        run_id: String,
        ndjson_path: PathBuf,
        reply: Sender<anyhow::Result<HookDrainSummary>>,
    },
    /// Launch an INTERACTIVE, resumable run. The actor immediately validates the run id, creates a
    /// Planning stub on the store, emits `SessionStarted`, and replies with the run id so the caller
    /// is unblocked in < 1 ms. The slow planning + council distribution work is deferred to a
    /// self-sent `ContinueLaunch` that the actor processes in the next loop iteration.
    LaunchRun {
        spec: crate::LaunchSpec,
        reply: Sender<anyhow::Result<String>>,
    },
    /// Internal: the deferred second half of `LaunchRun`. On the normal `LaunchRun` path, `workdir`
    /// is `None` because the worktree is created off-thread and arrives via `WorktreeReady` instead.
    /// External callers (e.g. tests) that bypass `LaunchRun` may pass `workdir: Some(_)` directly.
    /// Errors here surface as `CoreEvent::Error` — no reply channel. The actor marks the run Failed
    /// on error so it never wedges in Planning.
    /// NOTE: superseded by `WorktreeReady` for the normal `LaunchRun` path; the handler is retained
    /// for external callers (e.g. tests) that bypass `LaunchRun`.
    #[allow(dead_code)]
    ContinueLaunch {
        spec: crate::LaunchSpec,
        repo_ref: Option<String>,
        workdir: Option<String>,
    },
    /// Internal: worktree created off-thread; actor thread now writes units + distributes.
    /// Posted by the worktree-creation worker spawned by `LaunchRun` on success.
    WorktreeReady {
        spec: crate::LaunchSpec,
        repo_ref: Option<String>,
        workdir: Option<String>,
        /// (F-7R2-013) The commit the worktree was minted FROM (`RunBase::commit`), recorded on
        /// the session as `base_commit`; `None` for a repo-less run or a reused worktree.
        base_commit: Option<String>,
        /// (wicked-core#1566) The git identity roles (`author`, `committer`) the operator's git does
        /// NOT resolve in the minted worktree, read off-thread beside it: a seat's commits there are
        /// refused (wicked-core#1485). Empty for a repo-less run, or when both resolve.
        identity_missing: Vec<String>,
    },
    /// Internal: worktree creation failed off-thread; actor marks the run Failed.
    /// Posted by the worktree-creation worker spawned by `LaunchRun` on error.
    /// `cleaned`: the worker already removed what it minted (a refused domain launch), so the
    /// actor schedules no second, asynchronous removal that could race a same-id relaunch. Also set
    /// when it minted nothing and the tree in place is an earlier run's (`PinnedReuseRefused`).
    WorktreeFailed {
        run_id: String,
        error: String,
        cleaned: bool,
    },
    /// Resume an interactive run from its persisted cursor (after a pause, crash, or fresh process).
    /// Re-dispatches the next not-yet-done unit. Busy error if the run is already in flight.
    ResumeRun {
        run_id: String,
        reply: Sender<anyhow::Result<SessionStatus>>,
    },
    /// Internal: a parked dead-seat run's due bench was probed off the actor thread.
    DeadSeatReprobed {
        run_id: String,
        reprobes: Vec<crate::seat_bench::BenchReprobe>,
    },
    /// Resolve a human-confirm gate on a paused run: `Approve` (optionally amending the next unit's
    /// instruction) resumes execution; `Reject` cancels the run. Errors if the run isn't paused.
    ConfirmGate {
        run_id: String,
        decision: HumanDecision,
        /// (operator ruling 2026-10-11) WHO answered, as the gate API recorded it — the operator or
        /// the coordinating agent acting for them. Recorded when the answer is an operator judgment
        /// (`judged by operator`); `None` from callers that do not say.
        actor: Option<String>,
        /// (DES-CATALOG-002 §4.6) The gate the answer expects ([`crate::workflow::GateExpect`]);
        /// `None` from callers that expect nothing (today's rule).
        expect: Option<crate::workflow::GateExpect>,
        /// A chat reply travels with its versioned approve. Never queue it as a held edit.
        next_turn: Option<crate::plan_gate::HeldEdit>,
        /// The caller vouches that a PERSON answered (crew: a `human` actor,
        /// the same rule that applies to a decision). While delivery approval is required,
        /// only such an answer may approve a `deliver` gate; `false` (an agent, a system or plugin
        /// token, the engine's own hand-offs, or a caller that does not say) is refused there and
        /// the gate stays open. Every other gate and answer is unchanged.
        answered_by_human: bool,
        reply: Sender<anyhow::Result<SessionStatus>>,
    },
    /// (DES-CATALOG-002 §2.4) Internal: the lead's off-actor re-plan of a plan-gate send-back
    /// finished — its output, or why it produced none. Applied only while `token` is the run's
    /// current send-back.
    PlanSendBackReady {
        run_id: String,
        token: String,
        result: Result<String, String>,
    },
    /// (rejudge) Whether the run's open gate can re-run its judge now, and from which seats —
    /// read-only ([`crate::domain::RejudgeReadiness`]).
    RejudgeReadiness {
        run_id: String,
        reply: Sender<anyhow::Result<crate::domain::RejudgeReadiness>>,
    },
    /// (studio#1170, crew#1512) Every answer the run's open gate takes now — read-only
    /// ([`crate::GateActions`]); `None` when the run is not awaiting a human.
    GateActions {
        run_id: String,
        reply: Sender<anyhow::Result<Option<crate::GateActions>>>,
    },
    /// Cancel a run — mark it terminally `Cancelled` and stop dispatching. (Real subprocess kill of an
    /// in-flight worker lands with the wrapped-CLI backend in P4a; for now the cursor stops advancing
    /// and any late worker result is ignored by the idempotency guard.)
    CancelRun {
        run_id: String,
        reply: Sender<anyhow::Result<SessionStatus>>,
    },
    /// Register a git repository the orchestrator can run within (validates it's a git repo with
    /// ≥1 commit). The single writer persists the `RepoEntry`.
    RegisterRepo {
        spec: RepoSpec,
        reply: Sender<anyhow::Result<RepoEntry>>,
    },
    /// Remove a repo registration after checking runs, graph leases, and project memberships.
    UnregisterRepo {
        repo_id: String,
        reply: Sender<anyhow::Result<bool>>,
    },
    /// (core#1043 part 2) Turn seat layers off for a repo (`[]` turns them all back on); the
    /// single writer persists `RepoEntry::seat_layers_off` and replies with the updated entry.
    SetRepoSeatLayersOff {
        repo_id: String,
        off: Vec<String>,
        reply: Sender<anyhow::Result<RepoEntry>>,
    },
    /// (core#1043 part 3) Set (`Some`) or clear (`None`) a repo's own seat base image; the single
    /// writer validates and persists `RepoEntry::seat_base_image` and replies with the entry.
    SetRepoSeatBaseImage {
        repo_id: String,
        image: Option<String>,
        reply: Sender<anyhow::Result<RepoEntry>>,
    },
    /// (core#2024) Set (`Some`) or clear (`None`) a repo's own seat memory limit; the single writer
    /// validates and persists `RepoEntry::seat_memory` and replies with the entry.
    SetRepoSeatMemory {
        repo_id: String,
        memory: Option<String>,
        reply: Sender<anyhow::Result<RepoEntry>>,
    },
    /// List every registered repository.
    ListRepos {
        reply: Sender<anyhow::Result<Vec<RepoEntry>>>,
    },
    // ── Projects (DES-PROJECT-001) — single-writer control facts, like repos ────────
    JobDecision {
        run_id: String,
        about: crate::assurance::validation::About,
        reply: Sender<anyhow::Result<Option<crate::assurance::validation::JobDecision>>>,
    },
    WorkflowBom {
        run_id: String,
        reply: Sender<anyhow::Result<Option<crate::assurance::bom::WorkflowBom>>>,
    },
    DeliveryReview {
        run_id: String,
        tree: String,
        reply: Sender<anyhow::Result<crate::assurance::DeliveryReview>>,
    },
    DeliveryApproval {
        change: Option<(bool, u32, String)>,
        reply: Sender<anyhow::Result<crate::assurance::DeliveryApprovalView>>,
    },
    ReviewMinimum {
        project_id: Option<String>,
        change: Option<(bool, u32, String)>,
        reply: Sender<anyhow::Result<crate::assurance::ReviewMinimumView>>,
    },
    /// Create a project (validates the name, mints the id + scope, persists).
    ProjectCreate {
        name: String,
        description: Option<String>,
        reply: Sender<anyhow::Result<crate::project::Project>>,
    },
    /// Rename / describe / archive / restore a project.
    ProjectUpdate {
        id: String,
        patch: crate::project::ProjectPatch,
        reply: Sender<anyhow::Result<crate::project::Project>>,
    },
    /// Attach a member (idempotent on `(project, kind, ref)`; bool = newly created).
    ProjectMemberAttach {
        spec: crate::project::MemberSpec,
        reply: Sender<anyhow::Result<(crate::project::ProjectMember, bool)>>,
    },
    /// Detach a member (tombstone). `false` = no such live member on that project.
    ProjectMemberDetach {
        project_id: String,
        member_id: String,
        reply: Sender<anyhow::Result<bool>>,
    },
    /// Save a preset (DES-TEAMING-002 §8.4, seam C2). Refused for a built-in's global name.
    PutPreset {
        spec: crate::preset::PresetSpec,
        reply: Sender<anyhow::Result<crate::preset::Preset>>,
    },
    /// Delete a preset in its scope. `false` = no such live preset. Refused for a built-in.
    DeletePreset {
        name: String,
        project_id: Option<String>,
        reply: Sender<anyhow::Result<bool>>,
    },
    /// The presets a launch in `project_id` sees (project rows shadow global ones by name).
    ListPresets {
        project_id: Option<String>,
        reply: Sender<anyhow::Result<Vec<crate::preset::Preset>>>,
    },
    /// Register a deny policy (real governance) on the shared store — single-writer, through the
    /// actor (not a shelled binary). Blocks any tool-call in `phase` whose context contains `trigger`.
    RegisterDenyPolicy {
        phase: String,
        trigger: String,
        reply: Sender<anyhow::Result<()>>,
    },
    /// Upsert a governance policy (JSON-serialized `wicked_governance::Policy`). Validates, then
    /// registers via `register_policy` — idempotent on stable id. Fails closed on validation.
    UpsertPolicy {
        policy_json: String,
        reply: Sender<anyhow::Result<()>>,
    },
    /// Upsert a conformance rule (JSON-serialized `wicked_governance::ConformanceRule`). Validates,
    /// then registers via `register_rule` — idempotent on stable id. Fails closed on validation.
    UpsertConformanceRule {
        rule_json: String,
        reply: Sender<anyhow::Result<()>>,
    },
    /// Withdraw a governance policy from enforcement. Retire, not delete: the node survives so
    /// past decisions citing the id stay resolvable, but SELECT stops returning it. Replies `false`
    /// if no policy with that id exists, so a caller can answer 404 rather than a silent success.
    RetirePolicy {
        id: String,
        reply: Sender<anyhow::Result<bool>>,
    },
    /// Archive (or unarchive) a TERMINAL run (crew#265) — a write-off, not a delete: the session
    /// node gains/loses `archived_at` (+ optional note); every artifact stays readable. Replies
    /// `false` when no session with that id exists (→ 404); an Err names a NON-TERMINAL status
    /// (→ 409 — write-off is for finished history only, never a way to hide live work).
    ArchiveRun {
        run_id: String,
        archived: bool,
        note: Option<String>,
        reply: Sender<anyhow::Result<bool>>,
    },
    /// Withdraw a conformance rule from recall. Same retire-not-delete contract as [`Self::RetirePolicy`].
    RetireConformanceRule {
        id: String,
        reply: Sender<anyhow::Result<bool>>,
    },
    /// Capture an episodic memory (a learned fact/decision) at `scope` (e.g. `app:<id>`; "" = root).
    CaptureMemory {
        content: String,
        scope: String,
        reply: Sender<anyhow::Result<()>>,
    },
    /// Recall up to `k` memories relevant to `query` (hybrid recall, salience-reranked).
    RecallMemory {
        query: String,
        k: usize,
        reply: Sender<anyhow::Result<Vec<crate::memory::RecalledMemory>>>,
    },
    /// LIST memories within `scope`'s subtree (e.g. `app:<id>`; "" = all), newest first, up to `limit`.
    ListMemories {
        scope: String,
        limit: usize,
        reply: Sender<anyhow::Result<Vec<crate::memory::RecalledMemory>>>,
    },
    /// Dispatch an MCP JSON-RPC request to the in-process memory tool server (6 memory tools).
    McpCall {
        request: serde_json::Value,
        reply: Sender<anyhow::Result<Option<serde_json::Value>>>,
    },
    /// Ingest a document (title + chunks) into the knowledge base.
    IngestKnowledge {
        title: String,
        chunks: Vec<String>,
        reply: Sender<anyhow::Result<usize>>,
    },
    /// Recall up to `k` knowledge chunks relevant to `query`.
    RecallKnowledge {
        query: String,
        k: usize,
        reply: Sender<anyhow::Result<Vec<crate::knowledge::RecalledKnowledge>>>,
    },
    /// Internal: a worker posts the output of one unit step back to the actor (the single writer),
    /// which applies the governance gate + advances the cursor. Not called by external consumers.
    /// `agent_verdict` is the rev0.4 dual-validator LAYER-2 (semantic judge) result the worker
    /// computed OFF-THREAD (via `agent_validate`, which runs `claude -p`) — carried on this transport
    /// message rather than on `StepOutput` so the `StepRunner` trait + its impls stay untouched; the
    /// actor folds it into the gate via `combine_verdict`. `None` ⇒ the unit carried no pinned
    /// validator (no agent judgment for this phase). `(pass, reasoning)`.
    ///
    /// `process_gen` and `launch_seq` are the ACP bus stale-completion guard tokens (DES-002).
    /// `ack` is `Some` on the degraded / predecessor bus-consumer paths — the consumer sends `()`
    /// after the actor commits the result to the store, then advances the durable cursor. `None` for
    /// all normal worker-initiated paths (no blocking needed).
    ApplyStepResult {
        output: StepOutput,
        /// The layer-2 judge's verdict, attributed to the seat that rendered it (core#431).
        agent_verdict: Option<crate::validator::AgentVerdict>,
        /// Final selected judge only. Older workers and boolean-only transports supply none.
        judge_decision: Option<crate::validator::JudgeDecision>,
        /// Engine-derived evidence gathered on the worker thread after the seat's work (F-036
        /// worktree guard outcome, F-039 repo-checks report) — folded into the gate beside the
        /// output. `Default` (nothing gathered) for Tool units and pre-evidence payloads.
        evidence: Box<crate::workflow::UnitEvidence>,
        /// Process-generation token from the dispatching Core instance (DES-002 stale-result guard).
        #[allow(dead_code)] // used by bus consumer path added in T6/T7
        process_gen: Option<uuid::Uuid>,
        /// Per-run launch sequence number at dispatch time (DES-002 stale-result guard).
        #[allow(dead_code)]
        launch_seq: u64,
        /// Rendezvous ack: bus consumer blocks until actor sends `()` after DB commit (DES-002).
        #[allow(dead_code)]
        ack: Option<std::sync::mpsc::SyncSender<()>>,
    },
    /// Internal: the off-actor triage thread posts the agent judge's decision for an
    /// unrecognized worker failure; the actor applies it (retry / escalate / fail).
    FailureTriageReady {
        run_id: String,
        unit_ix: usize,
        attempt: u32,
        decision: crate::validator::TriageDecision,
        /// The judge's bounded reasoning (propagated for every decision variant).
        analysis: String,
        /// Bounded excerpt of the original failure output (for prompts + denial reasons).
        failure_excerpt: String,
        /// The FULL failure output the worker posted (usability review #1): on a `Fail` decision
        /// it is persisted as the rejected unit's flagged transcript record — the excerpt above
        /// stays bounded for prompts and denial reasons; the transcript record is never truncated.
        full_output: String,
        /// Process-generation token (DES-002): disambiguates triage for a relaunched run.
        #[allow(dead_code)]
        process_gen: Option<uuid::Uuid>,
        /// Per-run launch sequence number at dispatch time (DES-002).
        #[allow(dead_code)]
        launch_seq: u64,
    },
    /// Internal: a worker streams a live output chunk; the actor (the single emit point) fans it out
    /// as a [`CoreEvent::CliOutputDelta`]. Keeps the single-emit-point invariant while streaming.
    CliOutputDelta {
        run_id: String,
        ord: u32,
        /// The dispatch attempt this chunk belongs to, carried IN-BAND from the dispatch site
        /// (the worker knows its own attempt). This — not a session read at flush time — is what
        /// keys and labels the throttled [`CoreEvent::UnitOutputDelta`] stream, so a late chunk
        /// from a superseded attempt can never be mislabeled as the re-dispatched one.
        attempt: u32,
        chunk: String,
        /// Process-generation token at dispatch time (DES-002 stale-delta guard).
        #[allow(dead_code)]
        process_gen: Option<uuid::Uuid>,
        /// Per-run launch sequence number at dispatch time (DES-002 stale-delta guard).
        #[allow(dead_code)]
        launch_seq: u64,
    },
    /// Open on the actor so token liveness, run status and creation precede any later teardown.
    OpenAsk {
        /// The unit capability token, re-resolved when the actor handles this command.
        unit: String,
        request: crate::AskRequest,
        reply: Sender<Result<crate::AskTicket, crate::AskError>>,
    },
    CloseAsk {
        id: String,
        reason: String,
        reply: Sender<bool>,
    },
    // ── ACP elicitation (DES-002) ────────────────────────────────────────────────────────────────
    /// Deliver a human's elicitation response to the suspended `exec_turn_acp` worker thread.
    /// The `reply` sender is signalled after the worker acknowledges receipt (success) or if the
    /// `run_id`/`elicitation_id` pair is not found in `ElicitationMaps` (error). Uses
    /// `std::sync::mpsc::sync_channel(1)` — root crate has no Tokio dep.
    ResolveElicitation {
        run_id: String,
        elicitation_id: String,
        /// JSON-RPC `action` field: `"accept"`, `"decline"`, or `"cancel"`.
        action: String,
        /// The human's typed or selected response value (required for `"accept"`; `None` otherwise).
        response: Option<serde_json::Value>,
        /// The caller vouches that a PERSON answered (crew: a `human` actor on the
        /// operator route). Only then may an `accept` become an operator pick; `false` (an agent
        /// token, or a caller that does not say) still resolves the question but records no pick,
        /// matching the decision ledger, which records only human answers.
        answered_by_human: bool,
        /// Reply channel: `Ok(())` = delivered; `Err(...)` = elicitation not found or already resolved.
        reply: std::sync::mpsc::SyncSender<anyhow::Result<()>>,
    },
    /// Internal: relay an arbitrary event from an off-actor thread through the single emit point.
    /// Workers send this when they need to emit a structured event without holding a subscriber list
    /// reference. The actor fans the event out to all subscribers on receipt.
    EmitEvent(CoreEvent),
    /// Internal (core#1409, core#1434): a cancel's worktree reap ended off the actor. A kept tree
    /// (`reaped: false`) is said as `worktreeRetained`, and the cleanup record of that cancel
    /// (`cancel_id`) is resolved.
    WorktreeCleanupDone {
        run_id: String,
        cancel_id: u64,
        reaped: bool,
    },
    /// (core#1434) Whether a cancel's worktree cleanup for this run is still going (its outcome not
    /// said yet). Read on the actor, so a `false` comes after the outcome's event.
    WorktreeCleanupPending {
        run_id: String,
        reply: Sender<anyhow::Result<bool>>,
    },
    // ── PTY terminal sessions (DES-TERMINAL-001) ────────────────────────────────────────────────
    /// Open a PTY session running `cmd` (or the login shell if `None`) in `cwd`, sized `cols`x`rows`.
    /// The actor registers the session (id → status + `seq`) — single writer — and spawns the
    /// off-actor PTY + reader thread. `governed=false` is a loud, opt-in ungoverned operator shell
    /// (DES §7). Reply carries the new [`crate::terminal`] id (or a spawn error).
    OpenTerminal {
        cwd: PathBuf,
        cmd: Option<Vec<String>>,
        cols: u16,
        rows: u16,
        governed: bool,
        reply: Sender<anyhow::Result<String>>,
    },
    /// Close a PTY session: kill the child, join its reader thread, drop the registry + I/O entries,
    /// emit `TerminalExited` (DES §5, R1 — no orphaned process/thread). The ack fires after teardown.
    CloseTerminal { id: String, reply: Sender<()> },
    /// Internal: the off-actor reader thread posts a raw output chunk here; the actor (the single
    /// emit point) assigns the per-terminal `seq` and fans it out as `CoreEvent::TerminalOutput`.
    /// Mirrors `CliOutputDelta` — bytes ride the emit point, never a store write.
    TerminalChunk { id: String, bytes: Vec<u8> },
    /// Internal: the reader thread hit EOF (the PTY closed). The actor reaps the child, joins the
    /// thread, and emits `TerminalExited` exactly once (guarded by registry presence).
    TerminalReaderDone { id: String },
    // ── Campaign DAG scheduler (DES-CAMPAIGN-001) ────────────────────────────────────────────────
    /// Validate + launch a campaign: persist all-`Pending`, mark the in-degree-0 set `Ready`, and
    /// dispatch up to `max_concurrency`. Reply carries the campaign id (or a validation error).
    LaunchCampaign {
        def: CampaignDef,
        reply: Sender<anyhow::Result<String>>,
    },
    /// Resume a campaign from its persisted state (after a pause, crash, or fresh process): re-derive
    /// the ready set and re-attach any mid-run node — never re-running a completed node.
    ResumeCampaign {
        id: String,
        reply: Sender<anyhow::Result<CampaignStatus>>,
    },
    /// Cancel a campaign: cancel every live node's Run, mark the rest `Cancelled`.
    CancelCampaign {
        id: String,
        reply: Sender<anyhow::Result<CampaignStatus>>,
    },
    /// Pause a campaign: dispatch nothing new; in-flight nodes continue cooperatively.
    PauseCampaign {
        id: String,
        reply: Sender<anyhow::Result<CampaignStatus>>,
    },
    /// Resolve a campaign gate: a per-node HITL gate (`Approve`/`Reject`) or the `HumanGateOnFailure`
    /// policy gate (`Retry`/`Skip`/`Abort`).
    ConfirmCampaignGate {
        id: String,
        node_id: String,
        decision: CampaignGateDecision,
        reply: Sender<anyhow::Result<CampaignStatus>>,
    },
    /// Read a campaign's lifecycle status (`None` if the id is unknown).
    CampaignStatusQuery {
        id: String,
        reply: Sender<anyhow::Result<Option<CampaignStatus>>>,
    },
    /// Read a campaign's full state (DAG + per-node statuses) for a DAG view.
    CampaignDetailQuery {
        id: String,
        reply: Sender<anyhow::Result<Option<Campaign>>>,
    },
    /// Internal: a node's Run reached a terminal state — reconcile the owning campaign (set the node
    /// terminal, apply the failure policy, dispatch newly-ready nodes). No-op if not campaign-owned.
    CampaignRunFinished {
        run_id: String,
        outcome: NodeOutcome,
    },
    /// Internal: a HITL gate opened inside a campaign node's Run — free its slot, surface the prompt,
    /// and dispatch independent work into the freed slot.
    CampaignNodeAwaiting { run_id: String, prompt: String },
    /// Internal (core#1435): a node's tree that an earlier reap held is idle now; dispatch what
    /// the campaign can dispatch.
    CampaignTick { campaign: String },
    /// Register (or replace) a workflow def in the actor's registry. Validates before inserting.
    /// `json` is a serialized `WorkflowDef`. Replies `Err` if validation fails.
    /// (core#590 S5) Convene a council on one disputed decision (`Core::convene_decision`). The
    /// actor hands the ballots to a worker thread and replies from there. (core#1289) `lock` is the
    /// host's council slot, taken by the sender before this was sent (never on the actor): the
    /// council thread drops it after its last ballot, as a rule council's.
    ///
    /// (core#1822) `reply` carries [`CouncilReply::Convened`] when the council's ballots start
    /// (before any returns), then exactly one [`CouncilReply::Ruled`].
    ConveneDecision {
        req: crate::decision::DecisionRequest,
        clis: Vec<wicked_council::AgenticCli>,
        lock: crate::cli_runner::HostCouncilLock,
        reply: std::sync::mpsc::Sender<CouncilReply>,
    },
    /// (DES-STANDIN-001 §3.2, core#1972, core#1973) Reserve `need` stand-ins for `role` on run
    /// `run_id`, in `scope`, on the single writer: the bindings are numbered, persisted on the
    /// run's contract and announced before the reply, so two reservations never mint one key.
    /// Empty when the run cannot take stand-ins (not stand-in-aware, no consent, reduced, or no
    /// base). A team council and the team monitors ask through it when no real seat is left.
    ReserveStandIns {
        run_id: String,
        role: crate::standin::Role,
        need: usize,
        scope: crate::standin::BindingScope,
        /// (codex r1 on #1990) A council's non-party candidates as its caller resolved them: the
        /// actor reserves only when none of them sits on this run (`council_roster`, the same
        /// narrowing the council itself applies). Empty for a monitor, or when none was left.
        voters: Vec<wicked_council::AgenticCli>,
        /// (codex r1 on #1990) The bases the caller's host admits for the role (a monitor's): the
        /// reservation takes only these. Empty: any usable base.
        bases: Vec<String>,
        /// (core#1999) When the asker stops waiting for the reply: past it, nothing is reserved.
        give_up: std::time::Instant,
        reply: std::sync::mpsc::Sender<Vec<crate::standin::SeatedStandIn>>,
    },
    /// (core#2015) Let team stand-in reservations go that nothing will run on: each binding in
    /// `seated` (a reservation its asker received and dropped), and the reservation `pending`
    /// holds (the reply of an ask its asker stopped waiting for), is left `failed` and
    /// `abandoned` on the run's record. Commands run in order, so `pending` already holds the
    /// reply of the `ReserveStandIns` sent before this, if that ask reserved any.
    AbandonStandIns {
        run_id: String,
        seated: Vec<crate::standin::SeatedStandIn>,
        pending: Option<std::sync::mpsc::Receiver<Vec<crate::standin::SeatedStandIn>>>,
    },
    /// (DES-RULE-CHECK-001 rev 2) Charge one rule council to the run's unit `ord`, durably, before
    /// it starts; replies `false` once the run has spent its budget.
    ReserveRuleCouncil {
        run_id: String,
        ord: u32,
        reply: std::sync::mpsc::Sender<anyhow::Result<bool>>,
    },
    /// (DES-RULE-CHECK-001 rev 2) Convene a RULE council on one disputed steering-rule verdict:
    /// `size` seats (three, or one arbiter) or none, the dispute ballot frame, one absolute
    /// `deadline`. `lock` is the host's rule-council slot, taken by the unit's worker thread
    /// before this was sent: the council thread drops it after its last ballot, never earlier (a
    /// caller that stops waiting does not release it). (core#1289) A team council's
    /// `ConveneDecision` carries the same slot.
    ConveneRuleCouncil {
        req: crate::decision::DecisionRequest,
        clis: Vec<wicked_council::AgenticCli>,
        /// (crew#972) Seats to sit: a council's three, or one arbiter.
        size: usize,
        deadline: std::time::Instant,
        lock: crate::cli_runner::HostCouncilLock,
        reply: std::sync::mpsc::Sender<anyhow::Result<crate::decision::DecisionVerdict>>,
    },
    RegisterWorkflow {
        json: String,
        reply: std::sync::mpsc::Sender<anyhow::Result<String>>, // returns the workflow id
    },
    /// (core#677) Vault a HOST-authored deterministic validator UNAPPROVED (the content address is
    /// the engine's own); replies its pin. Authoring never authorizes running.
    VaultValidator {
        criterion: String,
        script: String,
        reply: std::sync::mpsc::Sender<anyhow::Result<String>>,
    },
    /// (core#677) Approve a vaulted validator — the distinct, audited step; replies the APPROVED pin
    /// a def's `validator_pin` names. Errors when no validator is vaulted under `pin`.
    ApproveValidator {
        pin: String,
        reply: std::sync::mpsc::Sender<anyhow::Result<String>>,
    },
    /// Distribution complete — the distribute worker thread finished `distribute_units_on_benched`
    /// successfully. The actor arm calls `pipeline::apply_distributions` to write assignments to the
    /// store and dispatch unit 0. Sent by the off-actor distribute thread; processed on actor thread.
    PlanReady {
        run_id: String,
        /// Boxed: `PreDistributed` carries the whole session record and the plan, and the
        /// variant would otherwise dwarf every other command (clippy `large_enum_variant`).
        pre: Box<crate::pipeline::PreDistributed>,
        distributions: Vec<crate::distribute::Distribution>,
    },
    /// Distribution failed (council error or pre-distribute error). Sent by the off-actor
    /// distribute thread. The actor arm marks the session `Failed` and emits `SessionFailed` —
    /// EXCEPT for the typed [`crate::NoEligibleSeat`] (every seat benched; D-10 / core#473-M1),
    /// which it downcasts and parks at the cursor's `dead_seat` escalation gate instead, so the
    /// error rides as `anyhow::Error` (`Command` derives nothing, so the field compiles as is).
    PlanFailed {
        run_id: String,
        error: anyhow::Error,
    },
    /// (program context-block-core) Replace a run's context block whole (`Core::set_run_context`).
    SetRunContext {
        run_id: String,
        ctx: crate::run_context::RunContext,
        reply: Sender<anyhow::Result<crate::run_context::RunContextAck>>,
    },
    /// Inject an operator message into one or all active PTY workers for a run.
    /// ACP-backed sessions (no PTY) are skipped with a warning logged to stderr.
    InjectWorkerMessage {
        run_id: String,
        message: String,
        target: InjectTarget,
        reply: Sender<anyhow::Result<()>>,
    },
    /// Stop the current worker for an executing unit and re-dispatch it to a different CLI
    /// (or re-run the council when `new_cli` is `None`). Returns an error if the run is not
    /// currently `Executing`, or if the `ord` does not match the cursor unit.
    ReassignUnit {
        run_id: String,
        ord: u32,
        new_cli: Option<String>,
        /// The launcher's watchdog found this worker silent: its seat is out for the run and the
        /// engine picks the next one (`new_cli` is `None`). `None` = a person's reassign.
        silent: Option<crate::SilentWorker>,
        reply: Sender<anyhow::Result<()>>,
    },
    /// A person brings a seat back that this run took out for silence. The reply carries why it is
    /// still out, when it is out for another reason too.
    ReturnSeat {
        run_id: String,
        cli: String,
        by: String,
        reply: Sender<anyhow::Result<Option<String>>>,
    },
    /// Internal — posted back from the async re-council thread when `ReassignUnit { new_cli: None }`
    /// finishes. The actor applies the new assignment and re-dispatches.
    ReassignReady {
        run_id: String,
        ord: u32,
        new_cli: String,
        reply: Sender<anyhow::Result<()>>,
    },
    /// Stop the actor loop and release the store. Sent automatically when the LAST external `Core`
    /// handle drops (the actor holds its own `self_tx` for worker write-back, so channel-close alone
    /// can never terminate it — this is the real exit). In-flight workers' results are abandoned but
    /// the cursor is persisted, so a later `ResumeRun` continues the run.
    Shutdown,
    // ── DES-TEAMING-002 P1: the TeamPublisher's acknowledgements (§4.1) and the team reads ──
    /// The engine fact `token` names is on the bus at `event_id`.
    TeamPublished {
        token: crate::team::publish::TeamToken,
        event_id: i64,
    },
    /// The engine fact `token` names could not be published within the bound (or was superseded).
    /// For `path.started` the publisher has already written the run tombstone.
    TeamTransportFailed {
        token: crate::team::publish::TeamToken,
        reason: String,
    },
    /// The run tombstone `token` asked for is written.
    TeamSuperseded {
        token: crate::team::publish::TeamToken,
    },
    /// A run's team state and its units' snapshots (the read behind crew's
    /// `GET /api/v1/runs/:id/team`).
    RunTeam {
        run_id: String,
        reply: Sender<anyhow::Result<Option<crate::RunTeamView>>>,
    },
    /// (DES-TEAMING-002 T8 (e)) Preview a launch plan: the launch's plan resolution, precheck,
    /// score (using `graph_key` at `base_commit`, resolved by the caller off the actor), floor
    /// fill, approval matrix and def checks — nothing persisted or published.
    PreviewPlan {
        plan: crate::plan::PlanSteps,
        project_id: Option<String>,
        repo_ref: Option<String>,
        graph_key: Option<crate::code_graph::GraphId>,
        base_commit: Option<String>,
        deliver_step: Option<crate::plan::PlanStep>,
        human_confirm: crate::domain::HumanConfirm,
        reply: Sender<anyhow::Result<crate::plan_gate::PlanPreview>>,
    },
    /// (DES-STANDIN-001 §3.9) The contract a launch shape would run under, resolved through the
    /// launch's own code over the store; the caller computes the preflight off the actor.
    IndependencePreflight {
        shape: crate::independence::PreflightShape,
        reply: Sender<anyhow::Result<crate::independence::PreflightContract>>,
    },
    /// (DES-TEAMING-002 T8 (c)) A mid-run human plan edit: held for the run's next step boundary
    /// and applied there through the revision path (§8.7); idempotent by `request_id`.
    ProposePlan {
        run_id: String,
        plan: crate::plan::PlanSteps,
        request_id: String,
        reply: Sender<anyhow::Result<crate::plan_gate::PlanProposal>>,
    },
    /// The live TEAMED runs (status `Executing` / `AwaitingHuman`, transport `bus`, `path.started`
    /// acknowledged) with their team state — the supervisor's replay set (§4.7 step 2). An
    /// un-teamed run is never listed, so the supervisor never arms it.
    LiveTeamRuns {
        reply: Sender<anyhow::Result<Vec<crate::LiveTeamRun>>>,
    },
    /// TEST-ONLY: how many `confirm_gate` replies the actor holds for the team publisher.
    #[cfg(test)]
    HeldTeamReplies { reply: Sender<usize> },
    /// (core#1390) A dispatch's worktree probe came back from its thread
    /// ([`crate::actor`]'s `dispatch_probe`): the actor runs the dispatch again with it, if the
    /// probe is still the run's live one and the run has not moved on.
    DispatchProbed {
        run_id: String,
        unit_ix: usize,
        probe: Box<crate::actor::DispatchProbe>,
    },
    /// TEST-ONLY (core#1390): the actor parks on this command until `release` fires or drops.
    #[cfg(test)]
    HoldActor {
        entered: Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    },
    /// (DES-TEAMING-002 T4, §8.7) The supervisor's own measurement of an attempt's settled diff:
    /// the tree it snapshotted and the paths that differ from the attempt's baseline. The actor
    /// scores it against the run's graph (the intent score's graph and fail-closed rule) and,
    /// when the band rises above the run's ratcheted floor, holds it for the next step boundary.
    /// Fire-and-forget: a lower score changes nothing.
    TeamRescored {
        run_id: String,
        ord: u32,
        attempt: u32,
        rescore_seq: u32,
        tree: String,
        paths: Vec<String>,
    },
    /// (program DES-POWER-MODE) An orchestrator checkpoint, measured by the build's worker: the
    /// actor scores it, records the rigor-history row and answers (raise note, pause, stop).
    PowerCheckpoint {
        run_id: String,
        ord: u32,
        attempt: u32,
        report: crate::power::CheckpointReport,
        /// `None` for a mid-turn (timer / commit) checkpoint nobody waits on.
        reply: Option<Sender<crate::power::CheckpointAnswer>>,
    },
    /// (program DES-POWER-MODE) A power-orchestrator turn started or ended, for the record and
    /// the frames (`PowerTurnStarted` / `PowerTurnCompleted`).
    PowerTurn {
        event: Box<crate::event::CoreEvent>,
        in_turn: bool,
    },
    /// (program DES-POWER-MODE) Flip the run's power switch (`POST /runs/:id/power`).
    SetPowerMode {
        run_id: String,
        on: bool,
        actor: String,
        reason: Option<String>,
        reply: Sender<anyhow::Result<crate::power::PowerState>>,
    },
    /// (program DES-POWER-MODE) Raise a power run's rigor (`POST /runs/:id/rigor`); never lower.
    RaiseRigor {
        run_id: String,
        at_least: crate::power::Rigor,
        actor: String,
        reason: String,
        reply: Sender<anyhow::Result<crate::power::PowerState>>,
    },
    /// (program DES-POWER-MODE) Answer a checkpoint pause (`POST /runs/:id/power/pause`).
    AnswerPowerPause {
        run_id: String,
        decision: crate::power::PauseDecision,
        note: Option<String>,
        actor: String,
        reply: Sender<anyhow::Result<crate::power::PowerState>>,
    },
    /// Register the engine's own composed per-run def (`"<run>:plan-<rev>"`).
    RegisterComposed {
        def: Box<crate::workflow::WorkflowDef>,
        reply: Sender<anyhow::Result<()>>,
    },
}

/// Where to direct an injected worker message.
#[derive(Debug, Clone)]
pub enum InjectTarget {
    /// Write to every active PTY session for the run.
    All,
    /// Write only to the session whose CLI key matches.
    Cli(String),
}

impl Command {
    /// The variant's name: the key the actor's per-command timing and slow-command log use
    /// (core#1390). A plain match, so a new variant cannot compile without a name.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Command::Ping { .. } => "Ping",
            Command::Sessions { .. } => "Sessions",
            Command::Projects { .. } => "Projects",
            Command::Project { .. } => "Project",
            Command::WorkOutput { .. } => "WorkOutput",
            Command::UnitTranscript { .. } => "UnitTranscript",
            Command::Subscribe { .. } => "Subscribe",
            Command::Launch { .. } => "Launch",
            Command::ApplyHookDecisions { .. } => "ApplyHookDecisions",
            Command::LaunchRun { .. } => "LaunchRun",
            Command::ContinueLaunch { .. } => "ContinueLaunch",
            Command::WorktreeReady { .. } => "WorktreeReady",
            Command::WorktreeFailed { .. } => "WorktreeFailed",
            Command::ResumeRun { .. } => "ResumeRun",
            Command::DeadSeatReprobed { .. } => "DeadSeatReprobed",
            Command::ConfirmGate { .. } => "ConfirmGate",
            Command::PlanSendBackReady { .. } => "PlanSendBackReady",
            Command::RejudgeReadiness { .. } => "RejudgeReadiness",
            Command::GateActions { .. } => "GateActions",
            Command::CancelRun { .. } => "CancelRun",
            Command::RegisterRepo { .. } => "RegisterRepo",
            Command::UnregisterRepo { .. } => "UnregisterRepo",
            Command::SetRepoSeatLayersOff { .. } => "SetRepoSeatLayersOff",
            Command::SetRepoSeatBaseImage { .. } => "SetRepoSeatBaseImage",
            Command::SetRepoSeatMemory { .. } => "SetRepoSeatMemory",
            Command::ListRepos { .. } => "ListRepos",
            Command::JobDecision { .. } => "JobDecision",
            Command::WorkflowBom { .. } => "WorkflowBom",
            Command::DeliveryReview { .. } => "DeliveryReview",
            Command::DeliveryApproval { .. } => "DeliveryApproval",
            Command::ReviewMinimum { .. } => "ReviewMinimum",
            Command::ProjectCreate { .. } => "ProjectCreate",
            Command::ProjectUpdate { .. } => "ProjectUpdate",
            Command::ProjectMemberAttach { .. } => "ProjectMemberAttach",
            Command::ProjectMemberDetach { .. } => "ProjectMemberDetach",
            Command::PutPreset { .. } => "PutPreset",
            Command::DeletePreset { .. } => "DeletePreset",
            Command::ListPresets { .. } => "ListPresets",
            Command::RegisterDenyPolicy { .. } => "RegisterDenyPolicy",
            Command::UpsertPolicy { .. } => "UpsertPolicy",
            Command::UpsertConformanceRule { .. } => "UpsertConformanceRule",
            Command::RetirePolicy { .. } => "RetirePolicy",
            Command::ArchiveRun { .. } => "ArchiveRun",
            Command::RetireConformanceRule { .. } => "RetireConformanceRule",
            Command::CaptureMemory { .. } => "CaptureMemory",
            Command::RecallMemory { .. } => "RecallMemory",
            Command::ListMemories { .. } => "ListMemories",
            Command::McpCall { .. } => "McpCall",
            Command::IngestKnowledge { .. } => "IngestKnowledge",
            Command::RecallKnowledge { .. } => "RecallKnowledge",
            Command::ApplyStepResult { .. } => "ApplyStepResult",
            Command::FailureTriageReady { .. } => "FailureTriageReady",
            Command::CliOutputDelta { .. } => "CliOutputDelta",
            Command::OpenAsk { .. } => "OpenAsk",
            Command::CloseAsk { .. } => "CloseAsk",
            Command::ResolveElicitation { .. } => "ResolveElicitation",
            Command::EmitEvent { .. } => "EmitEvent",
            Command::WorktreeCleanupDone { .. } => "WorktreeCleanupDone",
            Command::WorktreeCleanupPending { .. } => "WorktreeCleanupPending",
            Command::OpenTerminal { .. } => "OpenTerminal",
            Command::CloseTerminal { .. } => "CloseTerminal",
            Command::TerminalChunk { .. } => "TerminalChunk",
            Command::TerminalReaderDone { .. } => "TerminalReaderDone",
            Command::LaunchCampaign { .. } => "LaunchCampaign",
            Command::ResumeCampaign { .. } => "ResumeCampaign",
            Command::CancelCampaign { .. } => "CancelCampaign",
            Command::PauseCampaign { .. } => "PauseCampaign",
            Command::ConfirmCampaignGate { .. } => "ConfirmCampaignGate",
            Command::CampaignStatusQuery { .. } => "CampaignStatusQuery",
            Command::CampaignDetailQuery { .. } => "CampaignDetailQuery",
            Command::CampaignRunFinished { .. } => "CampaignRunFinished",
            Command::CampaignNodeAwaiting { .. } => "CampaignNodeAwaiting",
            Command::CampaignTick { .. } => "CampaignTick",
            Command::ConveneDecision { .. } => "ConveneDecision",
            Command::ReserveStandIns { .. } => "ReserveStandIns",
            Command::AbandonStandIns { .. } => "AbandonStandIns",
            Command::ReserveRuleCouncil { .. } => "ReserveRuleCouncil",
            Command::ConveneRuleCouncil { .. } => "ConveneRuleCouncil",
            Command::RegisterWorkflow { .. } => "RegisterWorkflow",
            Command::VaultValidator { .. } => "VaultValidator",
            Command::ApproveValidator { .. } => "ApproveValidator",
            Command::PlanReady { .. } => "PlanReady",
            Command::PlanFailed { .. } => "PlanFailed",
            Command::SetRunContext { .. } => "SetRunContext",
            Command::InjectWorkerMessage { .. } => "InjectWorkerMessage",
            Command::ReassignUnit { .. } => "ReassignUnit",
            Command::ReturnSeat { .. } => "ReturnSeat",
            Command::ReassignReady { .. } => "ReassignReady",
            Command::Shutdown => "Shutdown",
            Command::TeamPublished { .. } => "TeamPublished",
            Command::TeamTransportFailed { .. } => "TeamTransportFailed",
            Command::TeamSuperseded { .. } => "TeamSuperseded",
            Command::RunTeam { .. } => "RunTeam",
            Command::PreviewPlan { .. } => "PreviewPlan",
            Command::IndependencePreflight { .. } => "IndependencePreflight",
            Command::ProposePlan { .. } => "ProposePlan",
            Command::LiveTeamRuns { .. } => "LiveTeamRuns",
            #[cfg(test)]
            Command::HeldTeamReplies { .. } => "HeldTeamReplies",
            Command::DispatchProbed { .. } => "DispatchProbed",
            #[cfg(test)]
            Command::HoldActor { .. } => "HoldActor",
            Command::TeamRescored { .. } => "TeamRescored",
            Command::PowerCheckpoint { .. } => "PowerCheckpoint",
            Command::PowerTurn { .. } => "PowerTurn",
            Command::SetPowerMode { .. } => "SetPowerMode",
            Command::RaiseRigor { .. } => "RaiseRigor",
            Command::AnswerPowerPause { .. } => "AnswerPowerPause",
            Command::RegisterComposed { .. } => "RegisterComposed",
        }
    }
}
