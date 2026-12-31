//! The session/unit domain — ported into COE from the retired wicked-agent. These are the entities
//! the pipeline plans, distributes, executes, and the UI reads. Each round-trips losslessly through
//! one estate `Node.metadata` object (serde), so adding a field needs no per-field plumbing.

use serde::{Deserialize, Serialize};
use wicked_apps_core::{
    synthetic_symbol, FromNode, GraphRead, GraphStore, Language, Location, Node, NodeKind, Span,
    ToNode, AGENT_SESSION, SYMBOL_SCHEME, WORK_UNIT,
};
use wicked_estate_core::SymbolQuery;

use crate::scope::EntityMode;

/// Lifecycle status of an [`AgentSession`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Planning,
    Distributing,
    Executing,
    /// Paused BEFORE a not-yet-done unit, awaiting a human to resume.
    AwaitingHuman,
    /// Terminal: every unit was governance-approved and ran without worker failure.
    Completed,
    /// Terminated by the operator (or a rejected gate) before completing. Terminal.
    Cancelled,
    /// Terminal: stopped because a unit was governance-DENIED or its worker reported failure. The
    /// RUN-LEVEL DENY CONTRACT (decided in P2): a `Completed` run means EVERY unit was approved; a
    /// governance `Deny` (or a `StepStatus::Failed` worker) halts the run here, never silently
    /// completing past a rejection.
    Failed,
}

/// The human-confirm gate policy for a run — whether to pause BEFORE executing a unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HumanConfirm {
    /// Never pause (default).
    #[default]
    None,
    /// Pause before EVERY not-yet-done unit.
    All,
    /// Pause before the unit whose `ord` equals the value.
    Before(u32),
}

impl HumanConfirm {
    /// The ONE parser for a human-confirm wire token (`none` | `all` | `before:<ord>`). Every entry
    /// point — the bus bridge, the CLI, the napi layer, the HTTP API — must route through this so a
    /// token cannot mean three different things depending on which door it came through (FINDING-019).
    ///
    /// FAILS CLOSED. An absent field is the legitimate unattended default (`Ok(HumanConfirm::None)`),
    /// but a PRESENT unrecognised token — a typo like `"al"`, or an unparseable `"before:x"` — is an
    /// `Err`, never a silent downgrade. The old per-door parsers all fell through to `None` on a typo, so
    /// an operator who asked to pause silently got an UNGATED run (the bus path dropped `before:<ord>`
    /// entirely). Returning the option to `None` on a typo is a governance bypass; refusing the launch
    /// is not.
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.map(str::trim) {
            None | Some("") | Some("none") => Ok(Self::None),
            Some("all") => Ok(Self::All),
            Some(s) if s.starts_with("before:") => {
                let ord = &s["before:".len()..];
                ord.trim().parse::<u32>().map(Self::Before).map_err(|_| {
                    format!("humanConfirm 'before:{ord}' needs a unit ordinal (a number), e.g. 'before:2'")
                })
            }
            Some(other) => Err(format!(
                "unrecognised humanConfirm '{other}' (expected 'none', 'all', or 'before:<ord>')"
            )),
        }
    }
}

/// A session — the owned interactive flow, persisted as `Node(Other(AGENT_SESSION))`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSession {
    /// Stable session id (the node identity).
    pub id: String,
    /// The orchestration workflow id backing this session.
    pub workflow_id: String,
    /// The free-text problem this session decomposes.
    pub problem: String,
    /// Shared (one scope for all units) vs isolated (per-unit scope) — §6 toggle.
    pub entity_mode: EntityMode,
    /// The collection scope under shared mode (`None` under isolated).
    pub collection_scope: Option<String>,
    /// The CLI seats convened for this session (council options).
    pub clis: Vec<String>,
    /// Lifecycle status.
    pub status: SessionStatus,
    /// The human-confirm gate policy. `#[serde(default)]` so older sessions still deserialize.
    #[serde(default)]
    pub human_confirm: HumanConfirm,
    /// Whether the run's DELIVER phase (the crew-composed `deliver` Tool unit that pushes the run
    /// branch and opens the pull request) may run WITHOUT a human confirming it first
    /// (F-E2E-030). `false` — the default, and what an absent wire field lands on — means the
    /// engine pauses before the deliver unit whatever the run-level [`Self::human_confirm`] says:
    /// a push to a remote is the one step that leaves the machine, under whatever `gh` account
    /// is active at push time, so it is human-confirmed unless the launch EXPLICITLY opted out.
    /// `true` is that explicit, non-default opt-out (`autoDeliver: true` on the launch). Persisted
    /// so a resume/redrive re-arms the same posture the launch declared. `#[serde(default)]` for
    /// back-compat: older sessions deserialize gated.
    #[serde(default)]
    pub auto_deliver: bool,
    /// Resume cursor: the index of the NEXT unit to execute (0-based into the ordered units). The
    /// interactive engine advances this as each unit's outcome is applied; `ResumeRun` re-enters
    /// here. `#[serde(default)]` so older sessions deserialize at 0.
    #[serde(default)]
    pub unit_ix: usize,
    /// Retry attempt for the unit at `unit_ix` — folded into event ids so a retried step is not
    /// deduped as a no-op (P2). `#[serde(default)]` for back-compat.
    #[serde(default)]
    pub attempt: u32,
    /// The git worktree this run executes in (set when the run targets a registered repo, P3).
    /// `None` for a repo-less run. `#[serde(default)]` for back-compat.
    #[serde(default)]
    pub workdir: Option<String>,
    /// The registered repo this run targets, if any (P3).
    #[serde(default)]
    pub repo_ref: Option<String>,
    /// Launcher-declared extra write roots for the run's deliverables (core#259). Persisted on the
    /// session so a resume/redrive re-arms the SAME boundary the launch declared — the widening
    /// must never depend on the daemon's memory of the launch. `#[serde(default)]` for back-compat:
    /// older sessions deserialize with no extra roots, i.e. the pre-#259 boundary.
    #[serde(default)]
    pub extra_write_roots: Vec<String>,
    /// Launcher-declared extra READ-ONLY roots (core#294) — the read mirror of
    /// [`Self::extra_write_roots`], persisted for the same reason: a resume/redrive must re-arm
    /// the SAME boundary the launch declared and validated. Widens what governed units may READ;
    /// never what they may write. `#[serde(default)]` for back-compat.
    #[serde(default)]
    pub extra_read_roots: Vec<String>,
    /// (core#1463) The launch's optional read roots (a subset of [`Self::extra_read_roots`]),
    /// persisted for the same reason: a resume leaves out the same roots the launch allowed.
    /// `#[serde(default)]`: an older session has none, so every read root stays required; empty
    /// is not written, so a session with none stays byte-identical to an older row.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional_read_roots: Vec<String>,
    /// The project code graph the launcher bound this run to, if any (see
    /// [`crate::project::ProjectGraphBinding`]). Persisted on the session for the same reason
    /// `extra_write_roots` is (core#259): a resume/redrive re-enters through the actor with no
    /// `LaunchSpec` in hand, so a binding held only in the launcher's memory would silently
    /// narrow a half-finished run's tools from the whole project back to one repo between two of
    /// its own units. `#[serde(default)]` for back-compat: older sessions deserialize unbound,
    /// i.e. the pre-change per-repo behaviour.
    #[serde(default)]
    pub project_graph: Option<crate::project::ProjectGraphBinding>,
    /// The studio PROJECT this run is filed into (`LaunchSpec::project_id`, DES-PROJECT-001), when
    /// the launch named one — the SAME id crew holds at `POST /runs` and files membership under
    /// (`actor::attach_member`). Distinct from [`Self::project_graph`], which is a *code-graph*
    /// binding (db path + repo label); this is the project's IDENTITY, the scope a governed
    /// worker's estate proposals belong to (BC-79). Persisted on the session for the same reason
    /// `project_graph` is: a resume/redrive re-enters through the actor with no `LaunchSpec` in
    /// hand, so an id held only in the launcher's memory would silently unscope a half-finished
    /// run's proposals between two of its own units. `#[serde(default)]` for back-compat: older
    /// sessions deserialize `None`, i.e. an unfiled (repo-only) run, preserving today's behaviour.
    #[serde(default)]
    pub project_id: Option<String>,
    /// When the operator ARCHIVED this run (crew#265) — a write-off, not a delete: the run and
    /// every artifact stay fully readable (same retire-not-delete contract as retired policies,
    /// FINDING-038), but default run listings exclude it. Only a TERMINAL run can be archived.
    /// Unix millis; `None` = live. `#[serde(default)]` for back-compat.
    #[serde(default)]
    pub archived_at: Option<i64>,
    /// Optional operator note recorded at archival ("superseded by fix X", "campaign backlog").
    #[serde(default)]
    pub archive_note: Option<String>,
    /// (core#431, F-433-001) The worktree tree id the run last VERIFIED: the verify unit's
    /// guard after-tree once the repository's own checks passed on it, or the tree a deliver
    /// re-verify certified. The deliver phase compares the worktree's current tree against this
    /// and re-runs the checks whenever they differ — whatever moved the tree. `None` until a
    /// checks floor passes. `#[serde(default)]` for back-compat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_tree: Option<String>,
    /// (F-7R2-013, wave 6) The run branch the worktree was minted on (`wicked/<run id>`, the
    /// sanitized spelling). Recorded when the worktree is ready, durable past the worktree's
    /// reap, so the run's diff (`base_commit..run_branch`) is servable from the registered repo
    /// when the checkout is gone. `None` for an unbound run. `#[serde(default)]` back-compat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_branch: Option<String>,
    /// (F-7R2-013) The run's diff base: the commit the worktree was minted FROM
    /// (`runBaseResolved.baseCommit`) until deliver moves the run onto a newer tip of the default
    /// branch, then that tip (core#2124: the deliver unit's `UnitEvidence::delivered_base`; the
    /// mint event keeps the original). Deliver keeps it (core#2131) when that tip's tree is one
    /// the run itself delivered with this base ([`Self::delivered_trees`]): the run's pull
    /// request merged, so moving would drop its merged work from the diff. `None` for an unbound
    /// run, or a worktree reused from an existing branch (a resume, a pre-provisioned tree) whose
    /// base was never observed. `#[serde(default)]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    /// (core#2131) The run branch's tree after each deliver command that ran since
    /// [`Self::base_commit`] was last set, when the branch forked from main at that base (the
    /// deliver unit's `UnitEvidence::delivered_tree`): `diff(base, tree)` is the run's own diff.
    /// A pair with `base_commit`: cleared whenever the base is set, carried wherever it is. The
    /// last [`crate::deliver_lift::DELIVERED_TREES_CAP`], oldest first. Empty for a session from
    /// before the field, which keeps core#2124's behaviour. `#[serde(default)]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delivered_trees: Vec<String>,
    /// (core#2100) The pull request branch a revision run was launched to revise (the launch's
    /// explicit `base_ref`). The deliver gate checks every revision against the default branch's
    /// current tip, whether or not the engine minted a merge for it. `None` for any other run.
    /// `#[serde(default)]` back-compat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision_of: Option<String>,
    /// The run is a TESTS-ONLY run kind: set ONCE, at launch, from the preset the launch
    /// named (`suite-health`, [`crate::actor::is_tests_only_run_kind`]) and written nowhere else —
    /// never from a plan step, a PLAN+ addition or a revision. Every dispatch stamps it onto the
    /// unit ([`crate::actor::stamp_tests_only`]). `#[serde(default)]`: a run launched before
    /// this field existed reads `false` and is unchanged (no migration).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tests_only_run: bool,
    /// (F-7R2-013) When this run reached a TERMINAL status (Completed / Failed / Cancelled), unix
    /// millis. A COMPLETED run's worktree is RETAINED from here until the run is archived or the
    /// retention window elapses (`actor::completed_worktree_retention`) — the bounded reaper.
    /// `None` for a live run, and for runs that finished before this field existed (reaped by the
    /// pre-wave-6 rule on the next boot). `#[serde(default)]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<i64>,
    /// (F-7R2-006, wave 6) Seats BENCHED for this run — never convened, never a failover or judge
    /// target, never a triage judge; a `governed_only` entry (the C5 host-floor bench) only keeps
    /// the seat from governed work and still lets it judge, triage and vote. Two sources: the launcher's health probe on the roster it
    /// handed (`AgenticCli::health.usable == false`) and an authentication failure observed IN
    /// the run (a `not_logged_in` council ballot, a worker exit with an auth refusal, an ACP
    /// `unauthenticated`/`auth_failed` handshake) — and, F-7R3-001, a seat that is DEAD for the
    /// run without being signed out: every ballot refused on quota (`quota_exhausted`), the binary
    /// could not spawn (`not_installed`), or it timed out on a streak of ballots and voted on none
    /// (`timed_out`); a worker or judge refusing on the same causes. Persisted so a resume never re-seats a dead
    /// seat; rendered into `unitDistributed.degradedReason`. `#[serde(default)]` back-compat.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub benched_seats: Vec<BenchedSeat>,
    /// (core#1010) The seats' unclassified worker failures in this run, by failure signature
    /// ([`failure_signature`]: exit status + last meaningful line): a seat whose worker exits
    /// non-zero with the SAME failure
    /// [`REPEATED_FAILURE_BENCH`] times, and has no successful unit in the run, is benched
    /// (`repeated_failure`). A deterministic startup failure is not an auth or quota refusal, so
    /// the transcript classifier never benched it, and the planner kept seating the dead seat.
    /// Persisted so a resume keeps counting. `#[serde(default)]` + skip-if-empty: older
    /// sessions deserialize and a run without such failures serializes as before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seat_failures: Vec<SeatFailureMark>,
    /// (core#555) The run's APPROVED INTENT AMENDMENTS, in the order a human decided them: the
    /// `amend_intent` arm of a human gate ([`crate::workflow::HumanDecision::AmendIntent`]).
    ///
    /// An amendment is the ONE in-run channel that changes the acceptance list a LATER EVALUATOR
    /// is handed. `Approve { amend }` reaches one unit's instruction (the creator's, or the
    /// cursor's); nothing reached the evaluator, so a mid-run descope was structurally impossible
    /// — the evaluator kept judging the un-amended launch intent and the only exit was a relaunch.
    /// The amendment is appended to the description of every unit at or after the amending gate's
    /// cursor, and it is recorded HERE so the run record (and the run page) can show what was
    /// withdrawn, by whom and when, beside the original intent.
    ///
    /// `#[serde(default)]` + skip-if-empty: older sessions deserialize and an unamended run
    /// serializes byte-identical to before the field existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub intent_amendments: Vec<IntentAmendment>,
    /// (DES-TEAMING-002 §4.1/§4.7, seam P1) A TEAM run's durable team state: its transport, the
    /// acknowledged `path.started` (`stream_floor`), the accepted plan rev, the gate sequence and
    /// the one engine fact the run is waiting on. `None` on every non-team run (and on a team run
    /// before its first dispatch). `#[serde(default)]` + skip-if-none: older sessions deserialize
    /// and non-team sessions serialize byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<RunTeamState>,
    /// (DES-TEAMING-002 §8.4-§8.6, T3) The run's plan state when it was launched from a plan or
    /// a preset: the accepted rev, the plan awaiting approval, and the ratcheted score. `None`
    /// for a run planned any other way (a registered def, the prose planner). Durable, so a
    /// restart keeps a `plan_approval` gate open and answerable. The gate counter is
    /// [`RunTeamState::gate_seq`] (one counter for every team gate). `#[serde(default)]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_plan: Option<crate::plan_gate::TeamPlanState>,
    /// (EP-K3, DES-artifact-editor-plugins §7.6) Seats the launcher asked the engine never to
    /// convene as a JUDGE on this run (`LaunchSpec::exclude_seats`): cli keys or seat instances,
    /// trimmed, empties dropped. Unioned into every unit's judge exclusion, so it can only NARROW
    /// the choice — it never removes the work author or a team monitor. Persisted so a
    /// resume/redrive keeps it. `#[serde(default)]` + skip-if-empty: older sessions read `[]` and
    /// a run without it serializes byte-identical.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_seats: Vec<String>,
    /// (WT-C2, DES-walkthrough-proof §4.2) The run's EVIDENCE ROOT, minted by the launcher
    /// (`LaunchSpec::evidence_root`): `<root>/author/<plan step>/` is the walkthrough author's
    /// write dir (the launcher lists `<root>/author` in `extra_write_roots`), and
    /// `<root>/<review step>/` is the proof root only the jailed `walkthrough_review` Tool
    /// writes. Persisted beside `extra_write_roots` for the same reason (core#259): a
    /// resume/redrive re-arms the roots the launch declared. `None` for a repo-less run and for
    /// a launcher that mints none — a walkthrough step on such a run fails closed at its pinned
    /// validator. `#[serde(default)]` + skip-if-none: older sessions deserialize and a run
    /// without it serializes byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_root: Option<String>,
    /// (J6 C1b) The domain-extraction run's scope (`LaunchSpec::scope`), checked at launch and
    /// persisted so every arm of `domain-run` (a restart's included) writes the same scope into
    /// the step's channel directory. `#[serde(default)]` + skip-if-none: older sessions read
    /// `None` and a run without it serializes byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<serde_json::Value>,
    /// (core#850) The run's assurance contract — what it requires and whether the launch opted
    /// into `reduced` assurance ([`crate::assurance::RunAssurance`]). `#[serde(default)]`: a session
    /// persisted before this field reads back `full` with the default requirements (fail-closed).
    #[serde(default)]
    pub assurance: crate::assurance::RunAssurance,
    /// (program DES-POWER-MODE) The run's power-mode state: the switch, the intake rigor plan,
    /// the rigor history, toggles, the orchestrator's turns and the hand-off rounds
    /// ([`crate::power::PowerState`], camelCase inside). `None` on a run launched phased.
    /// `#[serde(default)]` + skip-if-none: older sessions deserialize and a phased run
    /// serializes byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power: Option<crate::power::PowerState>,
    /// (program context-block-core) The person's own Goal / Approach / Constraints for this job
    /// ([`crate::run_context::RunContext`]), set whole by `set_run_context`, attached to every
    /// seat prompt the engine builds for the run, never drained. `None` until crew first sets it;
    /// skip-if-none keeps a session without one byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_context: Option<crate::run_context::RunContext>,
}

/// (EP-K3) A launch's `exclude_seats` as the session keeps it: trimmed, empties dropped, first-seen
/// order, no repeats.
pub fn normalize_exclude_seats(raw: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in raw.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if !out.iter().any(|o| o == s) {
            out.push(s.to_string());
        }
    }
    out
}

/// A team run's durable team state ([`AgentSession::team`], DES-TEAMING-002 §4.7). Written by the
/// actor, never read from a worker or a wire payload.
///
/// **Positive evidence only.** A run is teamed ([`RunTeamState::is_teamed`]) only when its
/// transport is `bus` AND its `path.started` was acknowledged (`stream_floor` set). An unset
/// transport is "not decided yet", never "teamed": the actor dispatches nothing while it is unset.
/// (DES-ASK-TEAM-CHAT-001 §4.1; DES-TEAMING-002 §8.1) The run's PA seat and how it was picked.
/// Persisted on the team state so a resume, a re-plan and `path.started` read the same pick.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrimaryPick {
    /// The PA seat (`claude`, `codex`, `claude#2`): the run's creator seat.
    pub cli: String,
    /// `chosen` (the launch named it) or `random` (the engine drew it, or re-picked it).
    pub selection: String,
    /// How many re-picks the run has had (`0` at launch); `path.repicked.pick_seq` is this value.
    pub pick_seq: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunTeamState {
    /// `bus` once `path.started` is on the bus; `none` for an un-teamed run; unset until decided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<crate::team::events::Transport>,
    /// Why the run is un-teamed (`transport: none`), in words an operator can act on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The bus `event_id` of the run's acknowledged `path.started` (§4.7 replay floor).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_floor: Option<i64>,
    /// The plan rev whose `plan.accepted` the bus acknowledged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_rev: Option<u32>,
    /// The last minted gate sequence (`gate_id(run, gate_seq)`).
    #[serde(default)]
    pub gate_seq: u32,
    /// The gate id of the open team gate whose `gate.opened` was sent, if any — its answer must
    /// publish `gate.decided` before the run resumes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_gate: Option<String>,
    /// The required engine fact the run waits on (§4.1 "required transitions").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<PendingTeamFact>,
    /// The daemon had no bus when the run was decided (§4.8 row 6): its snapshots are built
    /// locally with `ledger_source: no_bus`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_bus: bool,
    /// The run is terminal and its end is ON RECORD: its `path.ended` was acknowledged, or its run
    /// tombstone was written (a run that never published its path). Until then boot reconcile
    /// re-issues the end (DES-TEAMING-002 §4.1, review of #623 round 3).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ended: bool,
    /// (DES-ASK-TEAM-CHAT-001 §4.1) The PA seat and its selection; `None` for a run launched
    /// before the pick existed (its PA is the roster's first seat, as before).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<PrimaryPick>,
    /// (T6) The open `team_dispute` gate, while the run is paused on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispute: Option<DisputeGate>,
}

impl RunTeamState {
    /// Teamed on positive evidence only: transport `bus` with an acknowledged `path.started`.
    pub fn is_teamed(&self) -> bool {
        self.transport == Some(crate::team::events::Transport::Bus) && self.stream_floor.is_some()
    }

    /// Un-teamed: transport `none`.
    pub fn is_unteamed(&self) -> bool {
        self.transport == Some(crate::team::events::Transport::None)
    }
}

/// The required engine fact a team run waits on, and the step it gates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingTeamFact {
    pub event_type: String,
    pub key: String,
    pub stage: PendingStage,
    /// What runs once the fact is acknowledged (or the run falls back to un-teamed).
    pub then: TeamBlocked,
    /// (DES-TEAMING-002 T3, codex round 9 on #622) The plan-gate answer this fact's
    /// acknowledgement COMMITS: decided and proven when the gate was answered, applied only once
    /// the gate's required `gate.decided` is acknowledged (or the run continues un-teamed). Held
    /// here, durably, so a restart finishes it; `None` for every other pending fact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged: Option<Box<crate::plan_gate::StagedRelease>>,
}

/// Where a pending fact stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingStage {
    /// Sent to the publisher; its acknowledgement is awaited.
    Publishing,
    /// Past the bound: the run is paused `team_transport`.
    Paused,
    /// The operator chose continue-without-team or reject: the run tombstone is being written.
    Superseding,
    /// (T3, codex round 9) The fact is acknowledged (or the run continues un-teamed) and the
    /// staged plan-gate answer it gates is being applied. A restart finds this and applies it
    /// once (idempotent: the state is absolute, the units are keyed by phase id).
    Acknowledged,
}

/// The step a pending fact gates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum TeamBlocked {
    /// The run's first dispatch (gated by `path.started`).
    FirstDispatch,
    /// The plan's first dispatch (gated by `plan.accepted`, and — once the run paused
    /// `team_transport` over it — by that gate's `gate.decided`).
    PlanDispatch { plan_rev: u32 },
    /// Resume the run at its cursor: a teamed run paused because THIS process has no publisher
    /// for its required facts (bus present at launch, absent now).
    Continue,
    /// The operator rejected a `team_transport` pause (once the tombstone is written) or a
    /// `team_dispute` pause (once its `gate.decided` landed): cancel.
    Cancel,
    /// (T6) A `team_dispute` gate approved: once its `gate.decided` landed, the step counts
    /// (DES-001 §6.7 resume: `resumed`, then `gateDecided` + `unitDone` for a finding dispute)
    /// and the run advances past it. Never a re-dispatch.
    DisputeApproved,
    /// (T6) A `team_dispute` gate answered with changes: once its `gate.decided` landed, the
    /// creator reruns with the note (`rewind_to_creator`).
    DisputeAmended { note: String },
}

/// (T6) What a `team_dispute` pause is about (DES-001 §6.7, DES-002 §8.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisputeKind {
    /// The gate approved the unit's work with an unresolved HIGH (or an incomplete record) and no
    /// council YES: the fold withheld `gateDecided` + `unitDone`.
    Finding,
    /// A member's step whose count the team could not settle: the PA gave no verdict, the member
    /// gave no answer, or the council gave none.
    MemberStep,
}

/// (T6) The open `team_dispute` gate of a run, persisted with the pause so its answer publishes
/// the gate's `gate.decided` (required) and resumes exactly the paused unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisputeGate {
    pub gate_id: String,
    pub ord: u32,
    pub attempt: u32,
    pub kind: DisputeKind,
    /// The unresolved HIGHs the pause names (empty for an incomplete record or a member step).
    #[serde(default)]
    pub finding_ids: Vec<String>,
}

/// (T6, DES-002 §8.8) A member's step: the member seat it belongs to and where its review stands.
/// A step "counts" only once the PA accepted it (or a council YES / a human approved it); until
/// then the run's cursor stays on it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MemberStepState {
    /// The member seat instance the step runs on (never the PA).
    pub member: String,
    /// The invocation template the member's work runs (the launch roster's, stamped with the
    /// member): restored on the unit when the step goes back to the member after the PA's review
    /// turn carried the PA's template (codex review on core#1022). `None` = resolve by seat key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_invocation: Option<String>,
    /// The member attempt under the PA's review: the unit's NEXT dispatch is the PA's review turn
    /// (on the PA seat, read-only, no gate of its own). `None` = the next dispatch is the work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewing: Option<u32>,
    /// The PA's rejections so far (`MAX_STEP_REWORK` go back to the member; the next to the PA).
    #[serde(default)]
    pub rejections: u32,
    /// The step was re-planned onto the PA seat (`REJECT to:pa`, or the rejection past the rework
    /// limit): from here it is the PA's own step, gated as any other.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replanned: bool,
    /// The member attempt's team snapshot (the gate's evidence), kept while the PA's review runs
    /// (the review attempt's dispatch re-stamps `WorkUnit.team`) and restored when the step counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_team: Option<UnitTeamSnapshot>,
    /// Every review of this step, in order (the durable record beside the bus rows).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviews: Vec<crate::team::StepReviewRecord>,
    /// The step COUNTS (the PA accepted it, a council said YES, or a human approved it) — set in
    /// the same write that marks the unit done, so a restart between that write and the cursor's
    /// advance never sends a counted step back to review.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub counted: bool,
}

/// A unit's team snapshot (DES-TEAMING-002 §4.4, §4.8 rows 1/5/6/7, §8.11): what the unit's team
/// record is. The actor STAMPS it at dispatch from the run's persisted state (transport, and for a
/// teamed attempt the run's `stream_floor`); the worker thread FILLS the attempt's ledger and
/// transcript (T5); the actor MERGES the two when it applies the step result
/// ([`crate::team::runner::merge_snapshot`]): the worker may only ever downgrade the transport
/// (a failed `step.claimed`), never upgrade it, and a teamed attempt whose worker returned no
/// ledger folds as a `stream_gap` ledger, which pauses (fail closed).
///
/// The persisted snapshot IS the durable evidence of what the gate read (`UnitEvidence.team`):
/// the bus rows age out, this does not (§4.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitTeamSnapshot {
    pub transport: crate::team::events::Transport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// `no_bus` when the daemon had no bus; `folded` / `synthesized` once the attempt's ledger is
    /// in (T5); unset before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger_source: Option<crate::team::events::LedgerSource>,
    /// (T5) The run's acknowledged `path.started` event id, stamped at dispatch for a teamed
    /// attempt: the step-boundary injector's floor (§4.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_floor: Option<i64>,
    /// (T5) The attempt's `step.claimed` event id: the attempt's own floor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_event_id: Option<i64>,
    /// (T5) The S row the gate used (`"ledger.folded#<ord>:<attempt>"`); `None` for a synthesized
    /// or local snapshot — consumers then read [`Self::ledger`] (§6 `gate.opened.ledger_ref`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger_ref: Option<String>,
    /// (core#1396) Content identity of the output, tree and team inputs this pass read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs_key: Option<String>,
    /// (core#1396) The attempt that produced a carried record; a carry never claims a fresh pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carried_from: Option<u32>,
    /// (T5) The attempt's ledger: S's fold, the worker's fail-closed synthesis, or the local empty
    /// ledger of an un-teamed unit. `teamPause` is recomputed on every parse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger: Option<crate::team::TeamLedger>,
    /// (T5) The attempt's transcript: every team row of the attempt, capped (§6 `ledger.folded`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<crate::team::events::Transcript>,
}

impl UnitTeamSnapshot {
    /// A snapshot carrying only its transport facts (what the actor stamps at dispatch).
    pub fn stamped(
        transport: crate::team::events::Transport,
        reason: Option<String>,
        ledger_source: Option<crate::team::events::LedgerSource>,
    ) -> Self {
        Self {
            transport,
            reason,
            ledger_source,
            stream_floor: None,
            claimed_event_id: None,
            ledger_ref: None,
            inputs_key: None,
            carried_from: None,
            ledger: None,
            transcript: None,
        }
    }
}

/// One APPROVED INTENT AMENDMENT (core#555) — [`AgentSession::intent_amendments`].
///
/// A human at a gate withdrew or changed a launch-intent item, so the acceptance list every LATER
/// evaluator is handed must change with it. The engine appends [`Self::text`] to the description
/// of every unit at or after [`Self::ord`], prefixed with
/// [`crate::workflow::INTENT_AMENDMENT_PREFIX`] — the prompt sentence that tells an evaluator an
/// approved amendment OVERRIDES the corresponding launch item, so it cannot honestly judge against
/// a withdrawn one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntentAmendment {
    /// The human's own words — what the run's acceptance list now says.
    pub text: String,
    /// The gate's cursor `ord` when it was decided: the first unit the amendment reaches.
    pub ord: u32,
    /// When it was decided (unix millis, [`crate::clock`]).
    pub at: i64,
}

/// (core#810) How distribution filled a unit's worker pool (one creator plus `requested − 1`
/// monitors): the monitors come from DISTINCT signed-in seat instances only — never the creator's
/// own instance — and a pool larger than what is signed in is SEATED SHORT and disclosed here,
/// never refused. Rides `unitDistributed.pool` and the unit's record ([`WorkUnit::pool_seating`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolSeating {
    /// The unit's pool (`PhaseDef::pool`, after any plan step lowered it).
    pub requested: u8,
    /// Seats filled: the creator plus `monitors.len()`.
    pub seated: u8,
    /// The monitor seat instances, in the order the team supervisor summons them.
    pub monitors: Vec<String>,
    /// Configured seat instances that could have filled the shortfall but are not signed in
    /// (benched by the launcher's probe, a worker or a ballot). Empty when the roster is simply
    /// too small — then declaring and signing in another instance (`claude#2`) is the remedy.
    #[serde(default)]
    pub missing: Vec<String>,
    /// Why `seated < requested`, in words; `None` when the pool was filled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortfall: Option<String>,
}

/// [`WorkUnit::author_probe`]: who became an author on which attempt, from which tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorProbe {
    /// The seat the dispatch stamped as a new author.
    pub seat: String,
    /// The attempt that dispatch minted.
    pub attempt: u32,
    /// The worktree's content tree id when that attempt started.
    pub tree: String,
    /// The pinned git dir the tree was taken through (the unit's baseline's).
    pub git_dir: String,
    /// [`WorkUnit::authored_binaries`] before the stamp, restored if the seat is taken back out.
    pub binaries_before: Vec<String>,
}

/// (PRODUCT-WORKS J6) Take back the author stamp of a failed attempt that changed nothing: when
/// `unit`'s probe is for `seat` on `attempt` and `tree_now` is the tree it started on. Returns
/// whether the unit changed. A probe for another attempt or seat is left alone; a matching probe
/// whose tree moved is consumed and the stamp kept.
pub fn retract_unproductive_author(
    unit: &mut WorkUnit,
    seat: &str,
    attempt: u32,
    tree_now: Option<&str>,
) -> bool {
    let Some(probe) = unit.author_probe.as_ref() else {
        return false;
    };
    if probe.seat != seat || probe.attempt != attempt {
        return false;
    }
    let unchanged = tree_now.is_some_and(|t| t == probe.tree);
    let probe = unit.author_probe.take().expect("checked above");
    if unchanged {
        unit.authored_by.retain(|s| s != seat);
        unit.authored_binaries = probe.binaries_before;
        // (core#1543) An attempt that produced nothing called nothing that matters.
        unit.observation_pending = false;
    }
    true
}

/// (operator ruling 2026-10-14, the fallback judge) The [`WorkUnit::authored_binaries`] entry that
/// marks an INCOMPLETE history: the unit had authors before binaries were recorded (persisted before
/// the record existed), so some author's binary can never be established. Kept across later
/// dispatches, so a new recorded launch never makes the history look complete.
pub const UNKNOWN_AUTHOR_BINARY: &str = "(unrecorded)";

/// Record that `seat`, running `binary`, authored `unit` (a dispatch, a floor fix). Returns whether
/// anything changed. A unit that already had authors but no recorded binary gets
/// [`UNKNOWN_AUTHOR_BINARY`] first.
pub fn stamp_author(unit: &mut WorkUnit, seat: String, binaries: Vec<String>) -> bool {
    let mut changed = stamp_author_binaries(unit, !unit.authored_by.is_empty(), binaries);
    if !unit.authored_by.contains(&seat) {
        unit.authored_by.push(seat);
        changed = true;
    }
    changed
}

/// Record `binaries` (every identity one authoring launch may execute) on `unit`. `had_authors`:
/// the unit was authored before this stamp — with no binary recorded yet, that history is from
/// before the record, so [`UNKNOWN_AUTHOR_BINARY`] goes first and stays.
pub fn stamp_author_binaries(
    unit: &mut WorkUnit,
    had_authors: bool,
    binaries: Vec<String>,
) -> bool {
    let mut changed = false;
    if had_authors && unit.authored_binaries.is_empty() {
        unit.authored_binaries
            .push(UNKNOWN_AUTHOR_BINARY.to_string());
        changed = true;
    }
    for b in binaries {
        if !unit.authored_binaries.contains(&b) {
            unit.authored_binaries.push(b);
            changed = true;
        }
    }
    changed
}

/// One seat benched for a run ([`AgentSession::benched_seats`], F-7R2-006).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchedSeat {
    /// The roster key.
    pub cli: String,
    /// Why — the launcher's words (`signed out`) or the engine's classification: the cause token
    /// (`not_logged_in`, `quota_exhausted`, `not_installed`, `timed_out`), for a ballot-ledger
    /// bench with the count that proved it (`quota_exhausted (3/3 ballots)`) (F-7R3-001).
    pub reason: String,
    /// Who benched it: `launcher` (the roster's health probe), `ballot` (a council seat failure),
    /// `worker` (a unit's worker failed with an auth refusal).
    pub source: String,
    /// (C5) Whether the bench binds GOVERNED work only — a unit routed, reassigned or failed over
    /// to the seat — and not the engine's ungoverned calls (the agent judge, triage, a decision
    /// ballot: `governance: None`), which the executor never refuses for it. Set by the host-floor
    /// bench alone ([`crate::distribute::HOST_FLOOR_BENCH`]): the executor refuses a governed unit on
    /// such a seat and nothing else. Absent on the wire when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub governed_only: bool,
    /// (PRODUCT-WORKS J4, core#1479) When a QUOTA or SIGN-IN bench falls due for a re-probe (unix
    /// millis): for quota, the provider's reset time when its refusal stated one, else a bounded
    /// backoff of 15, 30, then 60 minutes; for sign-in, 5, 10, then 15 minutes
    /// ([`crate::seat_bench`]). A due seat is re-probed with one cheap call before it is seated
    /// again, and stays benched until it answers. `None` on a bench of any other cause, which never
    /// lifts by itself, and on a lifting bench persisted before its rule, which is due at once.
    /// Absent on the wire when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub benched_until: Option<i64>,
    /// (PRODUCT-WORKS J4, core#1479) How many quota or sign-in benches in a row the seat has taken
    /// in this run (1 on the first): a failed re-probe adds one and lengthens the backoff. 0 on any
    /// other bench. Absent on the wire when 0.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub strikes: u32,
    /// (PRODUCT-WORKS J4) The bench for governed work only ([`Self::governed_only`], the host-floor
    /// bench) this bench replaced when it took the seat out of every call ([`bench_seat`]). When
    /// this quota bench lifts, the seat goes back under that one rather than off the bench: the host
    /// floor still refuses its governed work. Absent on the wire when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced: Option<Box<BenchedSeat>>,
}

/// The bench an UNGOVERNED engine call reads — the agent judge, triage, a decision ballot: `bench`
/// minus every seat benched for governed work only ([`BenchedSeat::governed_only`]).
pub fn ungoverned_bench(bench: &[BenchedSeat]) -> Vec<BenchedSeat> {
    bench.iter().filter(|b| !b.governed_only).cloned().collect()
}

impl BenchedSeat {
    /// The one-line rendering used in `degradedReason` lists: `codex (signed out — launcher)`.
    pub fn describe(&self) -> String {
        format!("{} ({} — {})", self.cli, self.reason, self.source)
    }
}

/// Add `seat` to `benched` unless a seat with the same key is already there (the first reason
/// wins — it is the one that actually took the seat out). One exception, by scope (C5): a bench
/// that binds EVERY call replaces one that binds governed work only
/// ([`BenchedSeat::governed_only`]) — a host-floor-benched seat that then fails as a judge, or
/// that the codex worktree bench also names, is out of every call from then on. Returns whether
/// `benched` changed.
/// (PRODUCT-WORKS J4, core#1479) A quota or sign-in bench added here without a lift time is
/// stamped with the first backoff of its cause ([`crate::seat_bench::stamp`]); a site that read the
/// provider's reset time sets [`BenchedSeat::benched_until`] itself first.
pub fn bench_seat(benched: &mut Vec<BenchedSeat>, mut seat: BenchedSeat) -> bool {
    // (DES-STANDIN-001 §3.3) A bench follows the CREDENTIAL: a stand-in's failure benches its
    // base (`claude~1` benches `claude`), so no later fill bases a stand-in on it.
    if wicked_apps_core::spawn::seat_id::is_stand_in(&seat.cli) {
        seat.cli = wicked_apps_core::spawn::seat_id::credential(&seat.cli).to_string();
    }
    let mut seat = crate::seat_bench::stamp(seat, crate::seat_bench::now_ms());
    // A silence bench lifts only by a person, any other bench only in its own way: a seat that has
    // both keeps both, the other one on top (`actor::silent_seat`).
    let silent = |b: &BenchedSeat| b.source == crate::actor::SILENCE_BENCH_SOURCE;
    let has_silence =
        |b: &BenchedSeat| std::iter::successors(Some(b), |b| b.replaced.as_deref()).any(silent);
    match benched.iter_mut().find(|b| b.cli == seat.cli) {
        Some(existing) if silent(&seat) || silent(existing) => {
            if has_silence(existing) && has_silence(&seat) {
                // Two copies of one run's list: the one that knows the other bench too is kept.
                let more = silent(existing) && !silent(&seat);
                if more {
                    *existing = seat;
                }
                return more;
            }
            if silent(&seat) && !existing.governed_only {
                seat.replaced = existing.replaced.take();
                existing.replaced = Some(Box::new(seat));
            } else if silent(existing) && seat.governed_only {
                if existing.replaced.is_some() {
                    return false;
                }
                existing.replaced = Some(Box::new(seat));
            } else {
                let under = std::mem::replace(existing, seat);
                let mut slot = &mut existing.replaced;
                while let Some(b) = slot {
                    slot = &mut b.replaced;
                }
                *slot = Some(Box::new(under));
            }
            true
        }
        Some(existing) if existing.governed_only && !seat.governed_only => {
            // (PRODUCT-WORKS J4, core#1479) Under a bench that can lift (quota or sign-in), the
            // replaced one is kept, so the lift puts the seat back under it
            // (`seat_bench::apply_reprobes`) instead of off the bench. A bench that never lifts by
            // itself simply replaces it.
            let lifts = crate::seat_bench::lifts(&seat.reason);
            let under = std::mem::replace(existing, seat);
            if lifts {
                existing.replaced = Some(Box::new(under));
            }
            true
        }
        // (core#1479) …and in the other order: a governed-only bench that arrives under a lifting
        // all-call bench is kept beneath it, for the same reason.
        Some(existing)
            if seat.governed_only
                && !existing.governed_only
                && existing.replaced.is_none()
                && crate::seat_bench::lifts(&existing.reason) =>
        {
            existing.replaced = Some(Box::new(seat));
            true
        }
        Some(_) => false,
        None => {
            benched.push(seat);
            true
        }
    }
}

/// (core#1010) How many times one seat failed with one error signature in a run
/// ([`AgentSession::seat_failures`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatFailureMark {
    /// The roster key.
    pub cli: String,
    /// The failure's signature ([`failure_signature`]).
    pub signature: String,
    pub count: u32,
}

/// (core#1010) The same unclassified worker error this many times benches a seat that has no
/// success in the run: the second identical crash shows the failure does not depend on the unit.
pub const REPEATED_FAILURE_BENCH: u32 = 2;

/// (core#1010, core#1017) The signature of a worker failure: the wrapped runner's exit status
/// plus the transcript's LAST MEANINGFUL line (where a crashing CLI says why it stopped), not a
/// line that happens to name "error": a Node `ECONNRESET: …`, a `TypeError: …`, a bare
/// `Segmentation fault` or a Rust panic message count the same as an `Error: …` line. A line is
/// meaningful when it carries a letter or digit and is not a stack frame (`at f (x.js:1:2)`), a
/// Rust backtrace hint (`note: run with `RUST_BACKTRACE=1``) or a backtrace frame (`#: …`).
/// Digits in the line are folded to `#` (a port, a pid, a line number differ between two runs of
/// the same failure) and whitespace collapsed, at most 160 chars; the result reads
/// `exit N: <line>`. `None` without the runner's `` (cli `x` exited N) `` marker (not a wrapped
/// worker crash) or when no line is meaningful: such a failure is never counted.
pub fn failure_signature(output: &str) -> Option<String> {
    let rest = output.strip_prefix("(cli `")?;
    let (_key, rest) = rest.split_once("` exited ")?;
    let (code, text) = rest.split_once(')')?;
    let code: i32 = code.trim().parse().ok()?;
    let line = text.lines().map(str::trim).rev().find(|l| {
        let lower = l.to_ascii_lowercase();
        l.chars().any(char::is_alphanumeric)
            && !lower.starts_with("at ")
            && !lower.starts_with("note: run with `rust_backtrace")
            && !(lower.split_once(':').is_some_and(|(n, _)| {
                !n.is_empty() && n.trim().chars().all(|c| c.is_ascii_digit())
            }))
    })?;
    let mut folded = String::new();
    let mut last_digit = false;
    for c in line
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
    {
        if c.is_ascii_digit() {
            if !last_digit {
                folded.push('#');
            }
            last_digit = true;
        } else {
            folded.push(c);
            last_digit = false;
        }
    }
    let sig: String = format!("exit {code}: {folded}").chars().take(160).collect();
    Some(sig)
}

/// (core#1010) Count one failure of `cli` with `signature` in `marks`; returns the new count.
pub fn note_seat_failure(marks: &mut Vec<SeatFailureMark>, cli: &str, signature: &str) -> u32 {
    match marks
        .iter_mut()
        .find(|m| m.cli == cli && m.signature == signature)
    {
        Some(m) => {
            m.count = m.count.saturating_add(1);
            m.count
        }
        None => {
            marks.push(SeatFailureMark {
                cli: cli.to_string(),
                signature: signature.to_string(),
                count: 1,
            });
            1
        }
    }
}

/// `"N of M seats benched: a (r — s), b (r — s)"` for `degradedReason`, or `None` when nothing is
/// benched. `configured` is the roster size the launcher handed.
pub fn benched_summary(benched: &[BenchedSeat], configured: usize) -> Option<String> {
    if benched.is_empty() {
        return None;
    }
    let list: Vec<String> = benched.iter().map(BenchedSeat::describe).collect();
    Some(format!(
        "{} of {} seats benched: {}",
        benched.len(),
        configured.max(benched.len()),
        list.join(", ")
    ))
}

/// (F-7R3-001, review F3) Whether `seat` has produced a SUCCESSFUL unit in this run so far — a
/// `Done` unit it was assigned. The transcript benches (a worker's or a judge's refusal) read it
/// the way the ballot ledger reads a vote: one success keeps the seat against a quota-class
/// refusal — a flaky provider, or a misread transcript, is not a dead seat.
pub fn seat_succeeded_in_run(units: &[WorkUnit], seat: &str) -> bool {
    units
        .iter()
        .any(|u| matches!(u.status, UnitStatus::Done) && u.assigned_cli.as_deref() == Some(seat))
}

/// (F-7R3-001, review F3) The bench reason a worker's / judge's classified refusal earns, or
/// `None` when it does not bench: `not_logged_in`, `not_installed` and `approval_unavailable`
/// bench on first occurrence (a sign-in, a binary or a host-forced approval policy does not
/// appear mid-run); `quota_exhausted` only while the seat has NO
/// success in the run — the ballot ledger's deny-dominates rule applied to a transcript — and the
/// reason says so, because a single refusal sufficed.
pub fn transcript_bench_reason(
    reason: wicked_council::types::SeatFailureReason,
    seat_succeeded: bool,
) -> Option<String> {
    use wicked_council::types::SeatFailureReason as R;
    match reason {
        // (core#670) `approval_unavailable` joins them: the host's approval policy is signed,
        // account-wide and unanswerable from a headless launch, so it does not appear or
        // disappear mid-run either — and a seat that already finished a unit is no counter-example
        // (that unit simply never needed to run a command).
        R::NotLoggedIn | R::NotInstalled | R::ApprovalUnavailable => {
            Some(reason.as_str().to_string())
        }
        R::QuotaExhausted if seat_succeeded => None,
        R::QuotaExhausted => Some(format!("{} (no success in the run)", reason.as_str())),
    }
}

impl AgentSession {
    /// The accepted revision a dispatch would stamp now. Pending proposals
    /// and jobs without a team plan do not introduce a revision.
    pub(crate) fn dispatch_revision(&self) -> Option<u32> {
        self.team_plan
            .as_ref()
            .map(|t| t.accepted_rev)
            .filter(|r| *r > 0)
    }
}

impl ToNode for AgentSession {
    fn node_kind() -> &'static str {
        AGENT_SESSION
    }

    fn to_node(&self) -> Node {
        let mut node = Node::new(
            synthetic_symbol(AGENT_SESSION, &self.id),
            NodeKind::Other(AGENT_SESSION.to_string()),
            self.id.clone(),
            Language::new(SYMBOL_SCHEME),
            Location::new(format!("{AGENT_SESSION}/{}", self.id), Span::ZERO),
        );
        if let serde_json::Value::Object(map) =
            serde_json::to_value(self).expect("AgentSession serializes to JSON")
        {
            node.metadata = map;
        }
        if let Some(snapshot) = self.assurance.review_snapshot.as_ref() {
            node.metadata.insert(
                "review_snapshot".into(),
                serde_json::to_value(snapshot).expect("review snapshot serializes"),
            );
        }
        node
    }
}

impl FromNode for AgentSession {
    fn from_node(node: &Node) -> anyhow::Result<Self> {
        match &node.kind {
            NodeKind::Other(k) if k == AGENT_SESSION => {}
            other => anyhow::bail!("expected NodeKind::Other({AGENT_SESSION:?}), got {other:?}"),
        }
        let mut run: Self = serde_json::from_value(serde_json::Value::Object(
            node.metadata.clone(),
        ))
        .map_err(|e| anyhow::anyhow!("node {} is not a valid AgentSession: {e}", node.name))?;
        if let Some(stored) = node.metadata.get("review_snapshot") {
            let snapshot: Box<crate::assurance::ReviewPolicy> =
                serde_json::from_value(stored.clone())?;
            anyhow::ensure!(
                snapshot.minimum == run.assurance.review_minimum,
                "inconsistent review minimum"
            );
            run.assurance.review_snapshot = Some(snapshot);
        }
        Ok(run)
    }
}

/// [`UnitDenial::source`] of a worker exit on a dead-seat class with no eligible seat left
/// (core#461) — the payload the escalation gate's reassign arm keys on.
pub const DENIAL_SOURCE_DEAD_SEAT: &str = "dead_seat";

/// (core#1674) [`UnitDenial::source`] when a step that writes code was refused, by its seat's own
/// layer (its CLI sandbox, a read-only mount, file permissions), writes inside its work tree it
/// never made afterwards: the work is not as built, whatever later checks find. No engine hook saw
/// those refusals, so nothing else in the fold names them.
pub const DENIAL_SOURCE_SEAT_REFUSED: &str = "seat_refused";

/// (core#772) [`UnitDenial::source`] when the agent JUDGE could not run: every eligible
/// identity-distinct judge seat failed as a seat (quota, sign-in, not installed, an empty
/// answer), so no verdict exists. Fail-closed — the unit is still denied into the escalation
/// gate — but a decision about SEATS, not a verdict on the work: never `agent_validator`.
pub const DENIAL_SOURCE_JUDGE_UNAVAILABLE: &str = "judge_unavailable";

/// The MACHINE-READABLE twin of a unit's prose `denial_reason` (usability review #1): which layer
/// denied, which rule/policy fired, which claim recorded it, and — for an input-governance deny —
/// which tool-call was refused. Additive everywhere it appears (unit record, work-output record,
/// `GateEvaluated`), so a consumer that only reads the prose keeps working while a UI can render a
/// plain-language banner from structure instead of parsing a sentence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitDenial {
    /// The layer that denied — a stable token, one of: `governance` (the unit's own gate),
    /// `input_governance` (the tool-call hook / boundary), `pinned_validator` (deterministic
    /// re-verify), `agent_validator` (LLM judge), `evaluator` (evaluator≠creator second pass),
    /// `worker_failure` (the CLI process failed), `substance` (no reviewable substance),
    /// `deliverables` (declared deliverables missing), `elicitation` (ACP elicitation ended),
    /// `worktree_guard` (an `executes_code: false` phase changed the worktree it was reviewing,
    /// F-036), `repo_checks` (the repository's own checks failed in the worktree, F-039),
    /// `dead_seat` (the worker exited on a classified seat refusal — signed out, out of quota, not
    /// installed — and no eligible seat remains; the run is PAUSED at core#464's escalation gate
    /// (`gateEscalated.condition: "dead_seat"`), not failed, core#461 — [`DENIAL_SOURCE_DEAD_SEAT`]),
    /// `judge_unavailable` (the agent judge could not run: every eligible judge seat failed as a
    /// seat — quota / sign-in / not installed / empty answer — so no verdict exists; core#772 —
    /// [`DENIAL_SOURCE_JUDGE_UNAVAILABLE`]).
    pub source: String,
    /// The operator-facing prose — byte-identical to the `denial_reason` the record carries.
    pub reason: String,
    /// The `ConformanceClaim` id that recorded the deny (e.g. `boundary-deny:unit-2`), when one did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_id: Option<String>,
    /// The policy/rule ids that fired (e.g. `engine:pre-build-scope`). Empty when the deny came
    /// from a layer with no named rule (a worker failure, a fail-closed infra deny).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rule_ids: Vec<String>,
    /// The tool whose call was refused (`Bash`, `Edit`, …) — input-governance denies only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denied_tool: Option<String>,
    /// wicked-core#1702: the winning boundary refusal, with its structured path and access.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<RefusedCall>,
    /// The unit-phase token the deny targeted (e.g. `unit-2`), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    /// (core#549) `true` when the evaluator's output exceeded [`EVALUATOR_FINDINGS_CAP`] chars and
    /// was trimmed before being stored as the denial reason — the trimmed text rides `verdictSummary`
    /// and `gateEscalated.verdictSummaryTrimmed` names it on the wire. Absent (false) for every
    /// other denial source and when no trimming occurred.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub findings_trimmed: bool,
    /// (core#1562) Set on an `input_governance` denial whose ONLY standing causes are tool calls the
    /// engine refused BEFORE they ran — filesystem-boundary writes or estate-fence graph writes
    /// (`gate_hook::is_refused_before_run`) — and whose step's governance evidence folds clean with
    /// those refusals discounted (no policy deny, no write-root witness escape, no fail-closed arm):
    /// each refusal, in log order, so the operator sees what the seat tried. Set only by the gate
    /// fold. The denial still denies (retries, floor re-runs and the carry are unchanged); a
    /// non-empty list only stops it withholding the operator's judgment over a failed floor. Empty
    /// on every other denial and on records from before it existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refused_before_run: Vec<RefusedCall>,
}

/// (core#1562) One tool call the engine refused before it ran, as the gate fold read it off the
/// unit's decisions log: who refused it, by which rule, and what the seat tried.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusedCall {
    /// The recording evaluator (`wicked-governance-boundary`).
    pub evaluator: String,
    /// The rule that refused it (`engine:filesystem-boundary-write` | `engine:estate-command-fence`).
    pub rule: String,
    /// The tool the seat called (`Bash`, `Write`, …), when the log annotated it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// The attempted command, when the recorder files it (the estate fence does; the boundary
    /// recorder names the path in `reason`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// wicked-core#1702: the resolved refused path, redacted and capped for the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// wicked-core#1702: the refused access (`write` or `read`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<String>,
    /// The fence's own reason (the path, or the segment and why).
    pub reason: String,
}

impl UnitDenial {
    /// A denial with only a source + prose reason — the shape of every layer that carries no
    /// claim/rule/tool identity (validators, worker failures, substance/deliverable floors).
    pub fn new(source: impl Into<String>, reason: impl Into<String>) -> Self {
        UnitDenial {
            source: source.into(),
            reason: reason.into(),
            claim_id: None,
            rule_ids: Vec::new(),
            denied_tool: None,
            refused: None,
            phase: None,
            findings_trimmed: false,
            refused_before_run: Vec::new(),
        }
    }
}

/// (core#760) One NOT-PASS verdict an Evaluator unit returned, kept on that unit for the rest of
/// the run so every later round of the same review is handed it (`[prior verdicts — unit N]`).
/// Without it the reviewer re-derived the bar from the intent each round: rulings were re-raised
/// and items present since the first attempt surfaced ten rounds late (run ad5a4ca7, 13 FAILs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRound {
    /// The evaluator unit's attempt that returned the verdict.
    pub attempt: u32,
    /// The verdict's own words (the bounded findings the gate carried — `denial_reason`).
    pub findings: String,
    /// What the gate did with it: `sent_back` (request changes — the creator reworked), or `None`
    /// while undecided / when the phase was retried as is. Counted by the rework cap (core#761).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
}

/// [`ReviewRound::outcome`] for a verdict the operator sent back to the creator.
pub const REVIEW_SENT_BACK: &str = "sent_back";

/// (core#760) A human's note at a gate on a unit — a request-changes note or an approve amendment,
/// verbatim. Kept on the unit the gate amended so the evaluator reviewing it reads the operator's
/// rulings (`[operator rulings — unit N]`), not only the creator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperatorRuling {
    /// The gate's arm: `request_changes` | `amend`.
    pub action: String,
    /// The operator's own words.
    pub text: String,
    /// The amended unit's attempt when the ruling was given.
    pub attempt: u32,
    /// When it was given (unix millis).
    pub at: i64,
}

/// A re-judge the operator armed ([`WorkUnit::requested_rejudge`]): the output the judge reads
/// (the reviewed attempt's, as captured), the attempt it came from, and the judge seats the
/// engine's selection named eligible when it was armed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestedRejudge {
    /// The reviewed attempt's captured output, judged again as it stands.
    pub output: String,
    /// The attempt whose output it is.
    pub attempt: u32,
    /// The judge seats eligible when it was armed (rotation order).
    pub seats: Vec<String>,
    /// The team monitors of the reviewed attempt (its ledger's finding authors): never its judge,
    /// even when the re-judge attempt's own team snapshot no longer names them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub monitors: Vec<String>,
    /// (core#1396) The reviewed gate's team record, preserved across dispatch's fresh stamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<Box<crate::domain::UnitTeamSnapshot>>,
    /// The re-judge attempt has folded: the request stays on the unit only as the BASIS of the
    /// next re-judge (`attempt` and `monitors` — the seat attempt whose output is still the one
    /// judged), its output and team record dropped; the worker never honors it. Cleared once a
    /// seat runs again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub consumed: bool,
    /// When it was armed (unix millis).
    pub at: i64,
}

/// One run seat the judge would not be drawn from now, and why ([`RejudgeReadiness::missing`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingJudgeSeat {
    pub seat: String,
    /// In plain words: `built this work`, `benched for this run: …`, `not usable now: …`.
    pub reason: String,
}

/// Whether a run's open gate can RE-RUN ITS JUDGE now ([`crate::workflow::HumanDecision::Rejudge`]):
/// `applies` when the gate is a unit's `judge_unavailable` denial (the gate a re-judge answers);
/// `available` when the engine's judge selection names at least one seat now (`eligible`, rotation
/// order, fallback seats last). `missing` names every other seat of the run with why it cannot
/// judge this work. `reason` is the last judge's failure, or why a re-judge does not apply.
/// camelCase on the wire (napi `rejudgeReadiness`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RejudgeReadiness {
    pub applies: bool,
    pub available: bool,
    /// The gated unit's ord; `None` when the run has no unit at its cursor.
    pub ord: Option<u32>,
    pub eligible: Vec<String>,
    pub missing: Vec<MissingJudgeSeat>,
    pub reason: Option<String>,
}

/// serde `skip_serializing_if` for a counter that is absent while zero.
fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

/// core#1206: authorization to defer advice on one exact dispatched attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdviceScope {
    pub attempt: u32,
    pub kind: String,
}

/// Exact overlap in a later creator result, never an assertion about intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewOverlap {
    NoOverlap,
    /// Shared individual lines, with no consecutive block established.
    IsolatedLines(u32),
    WholeFile,
    Partial,
    Unresolved,
}

/// Internal binding. Ranges index only unchanged runs of actual reviewer bytes
/// in the returned amendment. No source, human note or file content is copied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReturnedText {
    pub(crate) scope: String,
    pub(crate) answer: String,
    pub(crate) forwarded: String,
    pub(crate) end: usize,
    pub(crate) spans: Vec<(usize, usize)>,
    pub(crate) target: Option<String>,
    pub(crate) observed: Option<String>,
}

/// A reviewer's actual proposed change, linked before the review is rewound.
/// This records the source attempt and exact change without copying the patch.
/// A finding with no edit does not add a maker to the work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewEdit {
    pub ord: u32,
    pub attempt: Option<u32>,
    pub seat: String,
    pub before: String,
    pub after: String,
    /// Explicit operator acceptance only. A builder can independently land the same edit.
    pub accepted: bool,
    /// First recipient attempt and the attempt, if any, with a witnessed result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_attempt: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_attempt: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unchanged_attempt: Option<u32>,
    /// When present these are the creator's before/after trees. The transfer
    /// is an exclusion, never an accepted edit or proof the reviewer wrote a file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlap: Option<ReviewOverlap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) returned: Option<ReturnedText>,
    // Internal evidence. The public BOM projects the recipient's facts only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) source: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) probe_attempt: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) binaries: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) providers: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) providers_unobserved: bool,
}

/// A unit of distributed work, persisted as `Node(Other(WORK_UNIT))`. Plan creates it `Pending`;
/// distribute records the assignment; execute records the outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkUnit {
    /// Stable unit id (the node identity), e.g. `<session>:u1`.
    pub id: String,
    /// The owning session id.
    pub session_id: String,
    /// (core#1413) The asking run, only on engine-internal session units.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<String>,
    /// (core#2189) The asking run's estate scope (its project and repo), set only on the engine's
    /// host judges (the agent gate judge, the triage judge and the send-back turn): what a judge's
    /// recall channel is bound to (`mcp_gate::arm_judge_recall_channel`). Never persisted.
    #[serde(skip)]
    pub parent_scope: Option<crate::mcp_gate::EstateScope>,
    /// 1-based order in the plan.
    pub ord: u32,
    /// The unit's description (becomes the gate's governance `work` context).
    pub description: String,
    /// The methodology stage this unit belongs to (recon/build/review/test), classified at plan time.
    /// `#[serde(default)]` (→ `Build`) so older units deserialize.
    #[serde(default)]
    pub stage: StageKind,
    /// The CLI the council assigned (set in distribute).
    #[serde(default)]
    pub assigned_cli: Option<String>,
    /// The assigned CLI's invocation template (from the launch roster) — lets the runner execute an
    /// AD-HOC CLI not in the council registry. `None` ⇒ the runner resolves the key via the registry.
    #[serde(default)]
    pub assigned_invocation: Option<String>,
    /// The council task id whose verdict produced the assignment (provenance).
    #[serde(default)]
    pub council_task_ref: Option<String>,
    /// WHY the assigned CLI won — the council verdict/ranking made visible (set in distribute). `None`
    /// for units distributed before this field existed. `#[serde(default)]` for back-compat.
    #[serde(default)]
    pub routing: Option<RoutingInfo>,
    /// WHY the unit was rejected — a governance deny (which policies) or a worker failure. Set only
    /// when the run halts on this unit. `#[serde(default)]` for back-compat.
    #[serde(default)]
    pub denial_reason: Option<String>,
    /// The STRUCTURED twin of [`Self::denial_reason`] (usability review #1): source layer, firing
    /// rule ids, recording claim id, denied tool. Additive — absent on units persisted before it
    /// existed and on approved units; skip-if-none keeps the wire byte-identical for those.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denial: Option<UnitDenial>,
    /// (operator ruling 2026-10-21) Every layer OTHER THAN the repo-checks floor that denied this
    /// unit's last gate fold — the winner too when it is not the floor — in deny-dominance order,
    /// plus any earlier denial over the same tree whose layer that fold did not ask again
    /// (`pipeline::denials_behind_after_fold`). What keeps deny-dominates whole when an answer
    /// overrides one layer: the operator's judgment over a failed repo-checks floor is refused
    /// while any of these stands — bar the judge's `judge_unavailable` no-verdict hold, which the
    /// same judgment answers as the judge (operator ruling 2026-10-20,
    /// `pipeline::judge_absent_behind_floor`). `Some(empty)`: known — nothing but the floor (or
    /// nothing) denied.
    /// `None`: unknown (a unit persisted before this field, or a same-tree attempt that could not
    /// establish it) — read as unknown (fail-closed), never as none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denials_behind: Option<Vec<UnitDenial>>,
    /// The orchestration phase id backing this unit (set in execute).
    #[serde(default)]
    pub phase_ref: Option<String>,
    /// The ConformanceClaim id the gate consumed (set in execute).
    #[serde(default)]
    pub conformance_ref: Option<String>,
    /// The phase status token the gate resolved to, e.g. `approved` / `rejected`.
    #[serde(default)]
    pub phase_status: Option<String>,
    /// The collection scope this unit's output is written to.
    #[serde(default)]
    pub collection_scope: Option<String>,
    /// The skill that drives this unit's work (DES-EXEC-001 §4.1) — carried from the backing phase's
    /// `skill_ref` at plan time (def-driven runs). `None` ⇒ the authored-prompt path. `#[serde(default)]`
    /// for back-compat with units persisted before the skills seam.
    #[serde(default)]
    pub skill_ref: Option<String>,
    /// The runtime skill ALLOWLIST for this unit's agent (DES-EXEC-001 §4.2) — carried from the phase's
    /// `allowed_skills`. The runner passes it as the invocation's skill/tool scope. Empty ⇒ unscoped.
    #[serde(default)]
    pub allowed_skills: Vec<String>,
    /// The BASE skill this unit follows (core#468) — the run's role-keyed discipline skill,
    /// resolved at plan time from the workflow def's `base_skill_ref` (else the engine-config
    /// default, `workflow::BASE_SKILL_REF_ENV`) and copied onto every AGENT unit of the run
    /// (`plan::apply_base_skill`); never onto a Tool unit, which has no prompt. The prompt
    /// builder LEADS with `Invoke your skill "<base>" … and follow its §<role> section` — `role`
    /// from [`Self::role`] — ahead of the phase directive built from [`Self::skill_ref`]
    /// (`execute_wrapped::base_skill_directive`). Judged for EXISTENCE at intake
    /// (`skills_snapshot::admit_base_skill`) and plan-wide at every launch (it rides
    /// `StepInput::required_skills`), never for seat portability — a base skill must not narrow
    /// routing. `None` ⇒ no base directive. `#[serde(default)]` + skip-if-none: units persisted
    /// before this field deserialize, and runs without a base skill serialize byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_skill_ref: Option<String>,
    /// The backing phase's declared human-confirm gate (DES-EXEC-001 §3) — carried from the phase's
    /// `GateSpec` so the def, not just the run-level `--confirm` flag, drives when a run pauses for a
    /// human. A phase's gate fires AFTER its work (before the next unit). `Auto` (the default) ⇒ defer
    /// to the run-level policy. `#[serde(default)]` for back-compat with pre-gate-wiring units.
    #[serde(default)]
    pub gate: crate::workflow::GateSpec,
    /// The backing phase's evaluator≠creator role (DES-EXEC-001 §4). An `Evaluator`-role unit reviews
    /// the COLD output of the most recent prior `Creator`-role unit (real artifact-passing), not its
    /// own. `Neutral` (default) keeps the generic per-unit second pass. `#[serde(default)]` back-compat.
    #[serde(default)]
    pub role: crate::workflow::PhaseRole,
    /// Who owns this unit's step (DES-TEAMING-002 §8.8) — carried from the backing phase's
    /// [`owner`](crate::workflow::PhaseDef::owner) at plan time, like [`Self::role`]. `Pa` (the
    /// default) is skipped on the wire, so units persisted before the field deserialize and units
    /// of an owner-omitted def serialize byte-identically.
    #[serde(default, skip_serializing_if = "crate::workflow::StepOwner::is_pa")]
    pub owner: crate::workflow::StepOwner,
    /// (DES-ASK-TEAM-CHAT-001 §4.4, ASK-K1b) The unit's wall budget in seconds, carried from the
    /// backing phase's [`budget_secs`](crate::workflow::PhaseDef::budget_secs) at plan time like
    /// [`Self::gate`]; every carrier runs the attempt under `min(ceiling, budget)`
    /// (`workflow::effective_timeout`). `None` (skipped on the wire) keeps the ceiling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_secs: Option<u64>,
    /// (core#810) The unit's worker pool, carried from the backing phase's
    /// [`pool`](crate::workflow::PhaseDef::pool) at plan time: one creator plus `pool − 1`
    /// monitors. `None` (skipped on the wire) is a pool of 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<u8>,
    /// (core#810) How distribution FILLED that pool — requested, seated, the monitor instances and
    /// the shortfall — persisted with the unit's routing so the run record says it, not only the
    /// `unitDistributed` frame. `None` for a pool of 1 and for a tool unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_seating: Option<PoolSeating>,
    /// (core#820) The choice an operator approved at this unit's `consent_before` gate, when the
    /// gate offered a dry-run plan's choices ([`crate::consent_plan`]): the id rides the unit's Tool
    /// command as `WICKED_CONSENT_CHOICE`. `None` for every other unit (skipped on the wire).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent_choice: Option<String>,
    /// (domain-graph-3) The earlier phase this Tool unit's command may send the run back to
    /// ([`crate::workflow::PhaseDef::repeat_from`]), carried at plan time. `None` for every unit
    /// that decides no loop (skipped on the wire).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_from: Option<String>,
    /// (domain-graph-3) How many times this unit's command sent the run back for another pass
    /// ([`crate::repeat`]). 0 (skipped on the wire) until the first.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub repeat_passes: u32,
    /// (domain-graph-3) The choice an operator made at this unit's `repeat` ask, handed to the
    /// re-run command as `WICKED_REPEAT_CHOICE` and cleared when the loop goes on. `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_choice: Option<String>,
    /// (domain-graph-3) The `DEFERRED` items this review accepted on earlier passes of a loop: a new
    /// pass reviews different work, so what an earlier pass deferred to delivery is kept here and
    /// the deliver gate lists it beside the current pass's (codex r2 on #1226). Empty (skipped on
    /// the wire) for every unit outside a loop.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub carried_deferred: Vec<String>,
    /// The APPROVED, pinned deterministic validator for this unit's phase (rev0.4 gate layer-1). When
    /// present, the gate RE-VERIFIES it against the worktree after the governance pass — a fail denies
    /// the unit (deny-dominates). Authored + approved out of band; `None` ⇒ no validator (the pre-gate
    /// behavior). `#[serde(default)]` for back-compat.
    #[serde(default)]
    pub validator: Option<crate::validator::DeterministicValidator>,
    /// Files this unit's phase DECLARED it must produce (FINDING-101). Carried from
    /// `PhaseDef::required_deliverables`, which was parsed and never read — so every workflow could
    /// promise artifacts nothing checked. Verified before the unit may report Ok, which is the same
    /// rule the rest of the engine applies: done is re-derived from evidence, not asserted.
    ///
    /// Resolved against the unit's worktree (or its per-run sandbox when the run is unbound) AND
    /// against the run's declared `extra_write_roots` — see
    /// [`crate::path_policy::missing_deliverables`] for the rules. Enforced at the
    /// runner-independent fold in `actor::apply_step_result`, NOT in any runner: it lived in the
    /// wrapped runner alone until core#297, which made the gate's presence depend on which seat the
    /// run resolved to.
    #[serde(default)]
    pub required_deliverables: Vec<String>,
    /// Whether this unit's backing phase declared [`executes_code`](crate::workflow::PhaseDef::executes_code)
    /// — carried verbatim at plan time, the same way stage/role/gate flow from the def
    /// (crew#311 / core#297 §2).
    ///
    /// One consumer: the CODE-EVIDENCE arm of the phase-substance gate in
    /// `actor::apply_step_result`. A governed Creator unit carrying this flag in a BOUND run may
    /// not fold Ok over an untouched worktree — its entire job was a diff, and prose of any
    /// length is not that evidence. Without this field the fold had no route back to the def's
    /// declaration (the session records only a synthetic `wf-<session>` id), exactly the gap
    /// `depends_on` closed for context.
    ///
    /// `#[serde(default)]` + skip-if-false: units persisted before this field deserialize, and
    /// non-code units serialize byte-identical to before it existed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub executes_code: bool,
    /// (BC-80, core#535) Whether this unit's backing phase declared
    /// [`requires_capture_report`](crate::workflow::PhaseDef::requires_capture_report) — carried
    /// verbatim at plan time, exactly the way `executes_code` is. One consumer: the gate fold's
    /// CAPTURE-REPORT arm ([`crate::validator::parse_capture_report`]), which denies a capture
    /// phase whose output carries no `wicked-capture-report` marker, or whose marker says
    /// proposals were derived and not submitted. Skip-if-false: every other unit serializes
    /// byte-identical to before the field existed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub requires_capture_report: bool,
    /// (crew#1311) Whether this unit's backing phase declared
    /// [`answer_only`](crate::workflow::PhaseDef::answer_only) — carried verbatim at plan time,
    /// exactly the way `executes_code` is. The phase-substance floor in `actor::apply_step_result`
    /// asks only for a non-empty answer. The tool-less posture takes every tool away so the
    /// answer comes from the prompt alone (core#1257).
    /// Skip-if-false: every other unit serializes byte-identical to before the field existed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub answer_only: bool,
    /// Forbid tools on a read-only chat turn without declaring the answer final.
    /// Every later turn still needs its own instructions, posture and confirmation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prompt_only: bool,
    /// (core#2145) Whether this unit's backing phase declared
    /// [`rework_on_review_fail`](crate::workflow::PhaseDef::rework_on_review_fail), carried at plan
    /// time: the review after it sends its explicit FAIL back here
    /// ([`crate::pipeline::send_back_target`]). Skip-if-false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rework_on_review_fail: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_rework_on_fail: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_seat: Option<String>,
    /// (BC-80, core#535) The counts the capture phase REPORTED, read from its output marker by the
    /// gate fold. `None` on every unit that declares no capture report, and on one whose marker
    /// was missing (that case denies — the denial is the record). Evidence on the persisted unit,
    /// so `GET /runs/:id` can show "N derived · M submitted · K failed" without re-reading output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_report: Option<crate::validator::CaptureReport>,
    /// The exact command this unit runs when `PhaseExecutor::Tool` (carried from the phase def).
    /// `None` for Agent-executor units. `#[serde(default)]` for back-compat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_cmd: Option<Vec<String>>,
    /// Seats that WORKER-FAILED this unit — the CLI process itself failed (exited nonzero, could
    /// not spawn, timed out), never a judged rejection of the work. Recorded by the actor's seat
    /// failover ladder (core#282) and read by both the in-run failover and the resume dispatch so
    /// the unit is never handed back to a seat that already worker-failed it until every eligible
    /// seat has been tried. Persisted ON the unit (not actor state) so the guarantee survives a
    /// resume/restart. `#[serde(default)]` for back-compat with units persisted before this field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub worker_failed_clis: Vec<String>,
    /// (core#1492) The subset of [`Self::worker_failed_clis`] that REFUSED this unit's content (a
    /// provider content-policy refusal). Disclosed on the gate so a reader knows another provider
    /// refused the work a compliant seat now rules on. `#[serde(default)]` for back-compat.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content_refused_clis: Vec<String>,
    /// (crew#972) EVERY seat this Build/Recon unit was dispatched on — its first seat and each seat
    /// a reassign, failover or bench reseat moved it to. Stamped at dispatch and kept, except for a
    /// worker failure that changed nothing ([`Self::author_probe`]): a seat that built any attempt
    /// of the work is one of its authors, so no Review/Test unit or judge of
    /// that work may run on it (run 7d8c9c98: after the build was reassigned codex -> claude, the
    /// test and security-review units were dispatched onto claude, then codex).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authored_by: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_edits: Vec<ReviewEdit>,
    /// (operator ruling 2026-10-14, the fallback judge) The BINARY each of those dispatches actually
    /// ran — the launcher's own resolution of the seat and the invocation it was dispatched with
    /// (`cli_runner::launched_identity`), stamped beside [`Self::authored_by`] and never cleared, so
    /// a reassign that clears `assigned_invocation` cannot erase it. A fallback judge never shares
    /// one; a unit with authors but no recorded binaries (persisted before this field) has authors
    /// whose binaries cannot be established, and no fallback judge is seated for its work.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authored_binaries: Vec<String>,
    /// (core#1543) Every provider this unit's folded launches were OBSERVED calling at the seat
    /// gateway (the union over its attempts), what a re-admitted judge must not share.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observed_providers: Vec<String>,
    /// (core#1543) Some launch of this unit was not observed (the host floor, an unread log, a
    /// worker that died before its fold, a floor fix, a history from before the record): its
    /// providers are unknown, so nothing is re-admitted on this unit's work.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub providers_unobserved: bool,
    /// (core#1543) A dispatch whose observation has not been folded yet: still set at the next
    /// dispatch, that launch's providers are unknown.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub observation_pending: bool,
    /// (core#1549) A repeat-page reset left known-empty provider history while retaining
    /// `last_attempt` for unique dispatch keys. Consumed by the next dispatch.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub observation_reset: bool,
    /// (core#1719) Seats this Review/Test unit's gate denied as not distinct because their launch
    /// was OBSERVED calling a provider of the work's authors (`same_seat_evaluator` on a provider,
    /// not on a seat key). A fact on the record, unlike the process's last-seen map: the re-seat
    /// never moves a retry back onto one (`actor::distinct_evaluator_seat`), and a retry left with
    /// only such a seat is refused at the gate. Cleared with the authors on a repeat page.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provider_shared_seats: Vec<String>,
    /// (PRODUCT-WORKS J6) The dispatch that made its seat a NEW author of this unit, with the tree
    /// that attempt started on. An attempt that then fails as a WORKER (the CLI exited, timed out
    /// or refused before doing anything) and left the tree exactly as it found it produced nothing:
    /// the failure path takes that seat back out of [`Self::authored_by`] (and its binaries out of
    /// [`Self::authored_binaries`]) before the failover. Run 9bd0f728: codex's 3-second failed
    /// attempt on the build left codex an "author" of claude's work, and every codex review of it
    /// was denied `same_seat_evaluator`. Any other ending keeps the stamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_probe: Option<AuthorProbe>,
    /// The PHASE IDS this unit's work depends on — carried verbatim from the backing phase's
    /// [`depends_on`](crate::workflow::PhaseDef::depends_on) at plan time (FINDING-024).
    ///
    /// The def already states the handoff graph and the engine already honors it for ORDERING; this
    /// field carries it to the dispatch site so it can also drive CONTEXT. Without it the actor has
    /// no route back to the def — [`AgentSession`] records only a synthetic `wf-<session>` id, not the
    /// workflow that produced the plan — so the declared dependency was structurally unreachable at
    /// the moment it was needed. Empty for prose-planned runs (no def ⇒ no declared graph, and none
    /// is invented). `#[serde(default)]` for back-compat with units planned before this existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    /// TRUE when this unit's backing phase is a PRE-BUILD, NON-CREATOR rung of a def that later
    /// runs an `executes_code` Creator phase (core#283) — set at plan time from def DATA (role +
    /// `executes_code` + declaration order), the same way stage/role/gate flow from the def.
    ///
    /// Three consumers, ONE marker, so they cannot disagree about which phases are pre-build:
    /// * the plan-time PHASE SCOPE preamble on this unit's prompt ([`crate::plan`]);
    /// * **the GATE** (core#296) — the launcher rides this flag to the governance hook
    ///   (`WICKED_PRE_BUILD_SCOPE` on the subprocess carrier, `BoundaryCtx::pre_build_scope`
    ///   in-process) and `evaluate_tool_call` REFUSES a `Write`/`Edit` to a non-documentation path;
    /// * the completion path's after-the-fact WARNING onto [`Self::scope_warnings`], which still
    ///   catches what a tool-call gate structurally cannot see (a `Bash` heredoc, a `git apply`).
    ///
    /// `#[serde(default)]` + skip-if-false: pre-existing units deserialize, and unmarked units
    /// serialize byte-identical to before the field existed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pre_build_scope: bool,
    /// TRUE when this unit may change TEST files only, classified by
    /// [`crate::rule_check::is_test_path`]: a CREATOR unit of a tests-only run
    /// ([`AgentSession::tests_only_run`]), stamped at every dispatch
    /// ([`crate::actor::stamp_tests_only`]), and a floor fix of such a run
    /// (`cli_runner::floor_fix_unit`). Never read from a plan, a preset step or prompt text.
    ///
    /// Two consumers, ONE marker:
    /// * **the edit gate** — the launcher rides it to the governance hook
    ///   (`WICKED_TESTS_ONLY_SCOPE` on the subprocess carrier, `BoundaryCtx::tests_only_scope`
    ///   in-process) and `evaluate_tool_call` REFUSES a write-class call to a non-test path inside
    ///   the unit's tree ([`crate::gate_hook::tests_only_denial`]);
    /// * **step acceptance** — the fold DENIES the unit when its worktree contribution touches any
    ///   non-test file ([`crate::actor::write_scope_denial`], source `tests_only_scope`).
    ///
    /// `#[serde(default)]` + skip-if-false: pre-existing units deserialize, and unmarked units
    /// serialize byte-identical to before the field existed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tests_only_scope: bool,
    /// The run's [`AgentSession::tests_only_run`], stamped at every dispatch so a unit
    /// cloned on the worker (the floor fix) is scoped by the RUN, not by its source unit's role.
    /// Skip-if-false: unmarked units serialize byte-identically.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tests_only_run: bool,
    /// TRUE when this unit was planned from the run's catalog-composed per-run def
    /// (`"<run>:plan-<rev>"`, DES-TEAMING-002 §8.3, [`crate::plan::is_per_run_def_id`]) — a
    /// TEAM RUN. Stamped at plan time by [`crate::plan::plan_from_def`] from the def id alone, so
    /// it is no second launch knob: the composed def IS the team marker. It rides the unit (not
    /// the session, which records only a synthetic `wf-<session>` id) so a re-route of a
    /// persisted plan still knows it is a team run. Read by the evaluator≠creator fence: a team
    /// run prefers a model-distinct evaluator seat and never grades on its creator seat unless
    /// its operator launched it `reduced` (§8.1, seam D1; core#991).
    ///
    /// `#[serde(default)]` + skip-if-false: pre-existing units deserialize, and non-team units
    /// serialize byte-identical to before the field existed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub team_run: bool,
    /// (DES-TEAMING-002 T3) The phase-catalog entry this unit instantiates (`review`, `build`, …)
    /// when it was planned from a catalog-composed def — a plan's step ids are the author's, so
    /// governance selects on the catalog id too (a third `applies_to` alias, `scope::
    /// phase_aliases`). `None` for every other unit, which keeps today's two aliases.
    /// `#[serde(default)]` + skip-if-none: older rows deserialize and serialize byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<String>,
    /// (DES-CATALOG-002 §5.1) The gate rubric of the phase this unit instantiates
    /// (`PhaseDef::rubric`): a rubric that excludes gatherers makes the plan's earlier agent
    /// `understand` units this unit's authors ([`crate::pipeline::work_authors`]). Skip-if-none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rubric: Option<String>,
    /// (DES-CATALOG-002 §5.1) Every seat this unit was dispatched on while it GATHERED for a
    /// report ([`crate::pipeline::is_report_gatherer`]), stamped at dispatch whether or not it is
    /// a read step (whose seat is never an author of the tree, `authored_by`): a later
    /// cited-findings recheck keeps off every one of them, a reassigned gatherer's first seat
    /// included. Skip-if-empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gathered_by: Vec<String>,
    /// (DES-TEAMING-002 P1) The unit's team snapshot, stamped by the actor at dispatch for a team
    /// run ([`UnitTeamSnapshot`]). `None` for a non-team unit. Skip-if-none: non-team units
    /// serialize byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<UnitTeamSnapshot>,
    /// (EP-K3) The run's launch-time judge exclusion ([`AgentSession::exclude_seats`]), stamped by
    /// the actor at dispatch so it rides to the worker (in-process or over the bus) with the
    /// unit. The judge selection unions it into its exclusion set. Skip-if-empty: every other
    /// unit serializes byte-identical.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_seats: Vec<String>,
    /// (T6, DES-002 §8.8) Set for a member's step (`owner: team`) of a team run: the member seat
    /// and the PA's review state. Skip-if-none: every other unit serializes byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_step: Option<MemberStepState>,
    /// Operator-visible WARNINGS the completion path recorded WITHOUT denying (core#283): today,
    /// a pre-build phase whose worktree contribution touches non-documentation files — the
    /// design-before-build ladder collapsing into implementation. Advisory gate evidence on the
    /// persisted unit; it never drives the unit `Rejected` (that is [`Self::denial_reason`]'s job).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope_warnings: Vec<String>,
    /// TRUE when this unit's backing phase declared `executes_code: false` in a def-driven,
    /// AGENT-executed plan (F-036) — the WORKTREE GUARD marker, set at plan time from def data
    /// exactly like [`Self::pre_build_scope`]. Three consumers, one marker: the actor snapshots
    /// the worktree at dispatch ([`Self::worktree_baseline`]); the worker thread re-snapshots and
    /// compares when the seat's work ends ([`crate::worktree_guard`]); the gate fold DENIES ANY
    /// change — there are no exemptions: documentation, declared deliverables and tool state all
    /// deny (source `worktree_guard`, `evaluatorMutatedWorktree`). The carriers also
    /// derive the unit's WRITE POSTURE from it TOGETHER WITH [`Self::role`] and the run's tree
    /// ([`crate::write_posture::WritePosture::of`], F-4R2-004): an evaluator/recon rung is
    /// refused the path-bearing write tools everywhere, a BOUND creator that declared no code is
    /// refused them INTO the tree and keeps them inside the run's declared `extra_write_roots`,
    /// an unbound creator carries no fence at all — this marker alone never decides who may
    /// write. FALSE for every `executes_code` phase, every Tool phase and every prose-planned
    /// unit — a guard that scoped a creator away from creating would be the worse bug.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub worktree_guarded: bool,
    /// The worktree's content snapshot (tree hash + `HEAD`) taken at this unit's FIRST dispatch
    /// when [`Self::worktree_guarded`] — persisted ON the unit so a daemon restart mid-unit keeps
    /// the creator's tree as the baseline. Cleared when a human APPROVES a gate on the already-run
    /// unit (accepting the tree as it stands), so the re-dispatch re-baselines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_baseline: Option<crate::worktree_guard::WorktreeSnapshot>,
    /// What the guard recorded at the gate fold when the tree differed — denying or exempt-only
    /// (see [`crate::worktree_guard::WorktreeMutation::denies`]). Evidence on the unit record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_mutation: Option<crate::worktree_guard::WorktreeMutation>,
    /// (core#464) The NOTES ROOT this read-only unit may write to — an absolute directory OUTSIDE
    /// every worktree ([`crate::worktree_guard::notes_root`]), set at dispatch for a BOUND agent
    /// unit whose write posture is read-only (an evaluator or recon rung of a run with a tree)
    /// and joined into that unit's write boundary. The guard compares the worktree and nothing
    /// else, so a note here never trips it; a guard-only seat is told the path in its prompt.
    /// `None` for every other unit (a creator keeps its declared write roots; an unbound run's
    /// cwd is already a throwaway sandbox). Persisted so a redrive keeps the same path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes_root: Option<String>,
    /// (wicked-crew#951) The run's QE LEDGER ROOT ([`crate::qe_acceptance::ledger_root`]:
    /// `<session.evidence_root>/.wicked-qe`), set at dispatch on the run's QE unit
    /// ([`crate::qe_acceptance::is_qe_unit`]) of a bound run with an evidence root. Joined into
    /// that unit's write boundary (admitted under the read-only posture beside the notes root) and
    /// handed to its worker as `WICKED_QE_LEDGER_DIR`, so the acceptance verdict lands outside the
    /// tree the guard protects and where the launcher's acceptance check reads it. `None` for
    /// every other unit. Persisted so a redrive keeps the same path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qe_ledger_root: Option<String>,
    /// (F-RC2-009) The run base commit (`runBaseResolved.baseCommit`, the session's
    /// `base_commit`) as of this unit's dispatch — the commit the repo-checks floor's BASELINE
    /// DIFF runs a failing check on, so only a regression denies. Recorded beside
    /// [`Self::worktree_baseline`] and preferred over its `head`: a creator that COMMITS its work
    /// would otherwise hand `verify` a base equal to the head, and every failure would read as
    /// `floor_env_mismatch`. `None` for an unbound run. `#[serde(default)]` back-compat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_base_commit: Option<String>,
    /// TRUE when this unit's backing phase is the def's code-VERIFYING step (F-039): it declares
    /// `verified_evidence` and an `executes_code` Creator runs before it. The engine then runs the
    /// repository's own checks in the worktree after the seat's work and folds their exit codes
    /// into the gate as a deterministic floor ([`crate::repo_checks`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub repo_checks_floor: bool,
    /// (F-7R2-005, wave 6) TRUE when this agent unit carries the DEFAULT floor: if it CHANGES the
    /// worktree tree, the repository's own checks run and a judge distinct from the creator is
    /// convened (or the gate says `ungated` and why). Set at plan time for every PROSE-planned
    /// agent unit (the free-text hole run b86c14c1 fell through), and for a def-driven agent unit
    /// only when its def declares NO `verified_evidence` phase — a def that verifies owns its
    /// floor (`repo_checks_floor`), and running the checks at the creator's auto gate as well
    /// would hard-fail a run the def designed to escalate at `verify`. `#[serde(default)]`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub default_floor: bool,
    /// The repo-checks evidence the fold attached: every check the engine ran, its exit code and
    /// output tails. `None` until the unit's gate folds (or when the floor does not apply).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_checks: Option<crate::repo_checks::RepoChecksReport>,
    /// (DES-L1 PR-1B) The attempt at which this unit was LAST DISPATCHED (written by
    /// `dispatch_unit`; the fold re-affirms it), whatever that attempt's outcome — approved,
    /// denied, or a worker exit that never reached the fold; `None` until the unit has been
    /// dispatched once ("never seated"). A dispatch after a rewind mints `last_attempt + 1`
    /// (`actor::next_attempt`) so a re-run never reuses a `(run, unit, attempt)` key — the
    /// phase-id / `task.dispatched` wedge; a never-run unit stays at attempt 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt: Option<u32>,
    /// (core#1925) The accepted plan revision this unit was LAST DISPATCHED under (written by
    /// `dispatch_unit_with` beside `last_attempt`), so the run view says which plan a unit's work came
    /// from after an edit at a gate. `None` until the unit has been dispatched; never cleared by a
    /// rewind (it is also the record that the unit ran, which a gate edit reads).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_rev: Option<u32>,
    /// (DES-L1 PR-1B) The ord of the Evaluator unit whose REJECTED review this creator re-run must
    /// address (`request_changes`): its transcript is handed to the seat as prior context at
    /// dispatch. Cleared when the unit is approved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rework_of: Option<u32>,
    /// (core#549) The full amendment text (evaluator's findings + operator's note) built by
    /// `rewind_to_creator` and stored so `dispatch_unit` can inject it as prior context without
    /// re-reading the evaluator transcript. Absent until the unit is rewound; cleared on approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rework_amendment: Option<String>,
    /// core#1206: only this attempt may defer unrelated advice to the hand-off review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advice_scope: Option<AdviceScope>,
    /// (core#760) Every NOT-PASS verdict this (Evaluator) unit returned, oldest first — handed back
    /// to the unit on its next round. Never cleared by a rewind; skipped on the wire when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_rounds: Vec<ReviewRound>,
    /// (core#760) Every human gate note that amended this unit, oldest first — read by the
    /// evaluator that reviews it. Skipped on the wire when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub operator_rulings: Vec<OperatorRuling>,
    /// The operator's RE-JUDGE of this unit, armed at its `judge_unavailable` gate
    /// ([`crate::workflow::HumanDecision::Rejudge`]) and consumed by the next attempt's fold: that
    /// attempt does not run the seat; it hands the reviewed output to the judge again. `None`
    /// otherwise (skipped on the wire).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_rejudge: Option<RequestedRejudge>,
    /// (core#761) The FAIL items an operator LANDED this (Evaluator) unit over at its
    /// `review_adjudication` gate — the review's open items carried forward with the work, for
    /// the run record and the PR body. Skipped on the wire when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub carried_items: Vec<String>,
    /// (core#2230) The identity of each item the operator landed as carried
    /// ([`crate::review_context::carried_key`]: the item number with the checklist criterion and
    /// intent amendments it was judged under). A later round of this review that re-raises the
    /// same item under the same words inherits the decision: it is not a FAIL again. Skipped on
    /// the wire when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub carried_keys: Vec<String>,
    /// (core#2256) The tree the carried decision was ruled on: it applies only while the unit
    /// reviews that same tree (any rework, rewind or new commit voids it). Skipped when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carried_tree: Option<String>,
    /// (core#686) The phase's AUTHORED instructions — for the deliver phase, the gate card the
    /// workflow wrote — carried as a field instead of only as the tail of [`Self::description`]
    /// after ` ||| `. The description still carries them (it is the worker's prompt).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// (core#686) Every approved INTENT AMENDMENT folded onto this unit, oldest first, as its
    /// operator text (the description carries each after `INTENT_AMENDMENT_PREFIX`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub amendments: Vec<String>,
    /// (core#686) The unit was planned with [`Self::instructions`] / [`Self::amendments`] as
    /// fields: readers take them from there and never split the description. `false` on a record
    /// that predates the fields — the legacy re-parse, flagged as such.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub structured_description: bool,
    /// (core#651) How many AUTOMATIC creator-floor retries this unit has taken: a creator whose own
    /// repo-checks floor ran and FAILED is re-dispatched once with the failing checks' tails before
    /// any gate opens; the second red floor opens the escalation gate. Persisted, so a restart
    /// never grants a second automatic round. Skipped on the wire while zero.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub floor_auto_retries: u32,
    /// (core#850) The receipt of this unit's last gate — what assured (or did not assure) it, as
    /// `gateEvaluated.assurance` carried it. Persisted so a delivery receipt aggregates the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assurance: Option<crate::assurance::AssuranceReceipt>,
    /// (QE acceptance) The run's QE decision as this unit's dispatch made or read it — stamped on
    /// the run's QE unit only, so its prompt says whether to run the acceptance pipeline
    /// (`qe_acceptance::directive`) and its gate card can show why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qe_acceptance: Option<crate::assurance::QeAcceptance>,
    /// (DES-QE-EVERY-SEAT §3.2) The seats the engine may run this QE unit's ISOLATED REVIEWER on, in
    /// order — stamped at dispatch on the run's QE unit when its decision is `required`, from the
    /// run's own seats only. Empty for every other unit (skipped on the wire).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub qe_reviewer_seats: Vec<QeReviewerSeat>,
    /// (rig run 1d372696) What the engine's own floor already proved on the tree this QE unit
    /// starts on — stamped at dispatch from the run's latest creator floor on that exact tree
    /// ([`crate::qe_acceptance::floor_note`]), so the QE executor runs only the checks its
    /// scenario needs beyond them, never the same suite again. `None` when no floor judged it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qe_floor_note: Option<String>,
    /// (DES-QE-EVERY-SEAT §3.1) Set ONLY on the engine's reviewer turn (a fresh worker session):
    /// the nonce its child receives as `WICKED_QE_REVIEW_SESSION` and stamps on the verdict it
    /// records. Never persisted on a stored unit (the reviewer input is built on the worker).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qe_review_session: Option<String>,
    /// (core#1484) Set ONLY on the QE unit's executor input, for one attempt: the evidence dir the
    /// engine created (or resumes) for it before the executor turn
    /// ([`crate::qe_acceptance::review::prepare_evidence`]). The directive names it and the bind
    /// reads it; no seat chooses it. Never persisted on a stored unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qe_evidence_dir: Option<String>,
    /// (DES-QE-EVERY-SEAT §3.5) What the isolated QE reviewer of this unit's last attempt did:
    /// the evidence it was handed, the verdict it recorded, the seats it was tried on. `None` for
    /// every unit that ran no reviewer (skipped on the wire).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qe_review: Option<QeReview>,
    /// (F23) Every "redo the QE check" the operator asked for on this unit (gate action
    /// `retry_qe`), oldest first: each answered a reviewer record that was no verdict on the work.
    /// It caps the redos per tree and tells the next dispatch which reviewer seats to try last.
    /// Never a verdict itself (skipped on the wire when empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub qe_redos: Vec<QeRedo>,
    /// (DES-RULE-CHECK-001 S2) The run's steps as the gate selects them (each unit's `unit-<n>`,
    /// phase id and catalog id, and kind), stamped at dispatch on a review unit so the rule check
    /// on the worker can match `applies_to` against the whole run. Empty on every other unit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rule_steps: Vec<wicked_governance::JobStep>,
    /// (DES-RULE-CHECK-001 S2) The last attempt's rule check: one row per steering rule in force.
    /// Its rows are the next attempt's cache (rule content x evidence).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_check: Option<crate::rule_check::RuleCheckReport>,
    /// (DES-RULE-CHECK-001 S2) The person's skips of unchecked rules, each with its reason (gate
    /// action `skip_rules`); each applies while the rule's evidence is the one it was given on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rule_skips: Vec<crate::rule_check::RuleSkip>,
    /// (core#1316) Code changed against the dispatch baseline; once true, stays true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_code: Option<bool>,
    /// (core#1493) The person's skips at the run's OTHER units, stamped at dispatch on a review
    /// unit: a later step carries one only on the exact evidence it was given on
    /// ([`crate::rule_check::CheckInput::carried`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rule_carried_skips: Vec<crate::rule_check::RuleSkip>,
    /// (59 part B) What this attempt's reviewer was asked about a document's steering rules, and the
    /// digest of each file it was given. Set at dispatch; `None` on every other unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_review: Option<crate::document_rules::DocumentReview>,
    /// (DES-RULE-CHECK-001 rev 2) Rule councils this unit's attempts have convened: each one is
    /// charged here by the actor BEFORE it starts (`Command::ReserveRuleCouncil`), never reset, so
    /// an attempt that is superseded or never folds still spent it. The run's budget is their sum.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub rule_councils: u32,
    /// (DES-EDITOR-CONFORMANCE-HOST) An `editor_conformance` unit's record of its last attempt: what
    /// the engine ran on the host, on which tree, and what it found. The reviewers' briefs cite it.
    /// `None` on every other unit, and cleared when a send-back resets the unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor_conformance: Option<crate::editor_conformance::ConformanceRecord>,
    /// (PLAN G12) A `draft_render` unit's record of its last attempt: the draft it read (declared path,
    /// sha256 of those bytes) and its printed page count, or why it was not measured. The draft's
    /// reviewer cites it and crew's floor reuses it. `None` on every other unit, and cleared when a
    /// send-back resets the unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_render: Option<crate::draft_render::DraftRenderRecord>,
    /// Earliest deliverable timestamp for the current repeat pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass_started_ms: Option<i64>,
    /// Allowed run-relative paths: directory prefixes end in `/`, files match exactly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub write_set: Vec<String>,
    /// (DES-RULE-CHECK-001 rev 2) The council rulings of the run's other units (stamped at
    /// dispatch on a review unit): reused only on an equal rule key and evidence key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rule_settled: Vec<crate::rule_check::RuleVerdict>,
    /// (DES-RULE-CHECK-001, codex r3) The PERSON's words for the job, stamped at dispatch on a
    /// review unit from the run's record (its problem and every approved intent amendment), never
    /// from a plan's step text: the only authority a rule can be waived by.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_instructions: Option<String>,
    /// (SWAP 6) The run's deliver step's selection tokens, stamped at dispatch on a review unit: a
    /// rule scoped only to them is deferred to delivery there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rule_deliver_tokens: Vec<String>,
    /// (DES-TEAMING-002 §8.8) A team member turn's READ-ONLY view of the repository: a directory
    /// holding the checkpoint tree the member reviews, materialized for that one turn
    /// (`acp_runner::RunnerHost`). The wrapped runner mounts it read-only into the member's seat
    /// container and honours it ONLY on a member turn
    /// ([`crate::execute_wrapped::is_team_member_turn`]). Runtime-only: never persisted and never
    /// on the wire, since a member turn's unit is never stored.
    #[serde(skip)]
    pub read_view: Option<std::path::PathBuf>,
    /// The final unit status: `pending` → `distributed` → `done` | `rejected`.
    pub status: UnitStatus,
    /// (program context-block-core) The run's context block as THIS launch carries it: set by
    /// [`crate::run_context::stamp`] right before a seat launches, rendered by the carrier
    /// ([`crate::run_context::prefix`]). Never persisted and never on a wire (`serde(skip)`): the
    /// session is the record, and a stored unit can never carry an older block into a launch.
    #[serde(skip)]
    pub run_context: Option<crate::run_context::SeatContext>,
}

/// (DES-QE-EVERY-SEAT §3.2) One seat the QE reviewer may run on, and why it qualifies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QeReviewerSeat {
    /// The run roster key (a seat instance, e.g. `claude#2`).
    pub seat: String,
    /// `distinct` | `executor_seat` | `reduced_assurance_creator`.
    pub basis: String,
    /// The seat shares its CLI with an author of the work (another instance of it).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub same_cli: bool,
    /// The launch roster's invocation template for this seat, read off a unit of the run that
    /// the roster seated there (`None`: the registry resolves it, as for any reseat).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation: Option<String>,
}

/// (DES-QE-EVERY-SEAT §3.5) The isolated QE reviewer's record for one attempt of the QE unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QeReview {
    /// `pass` | `fail` | `invalid` | `unavailable` | `inconclusive` (j4-gates: a non-PASS the
    /// reviewer said it could not judge — its checks could not run on its seat).
    pub outcome: String,
    /// Why, in words (the gate's denial reason for every outcome but `pass`).
    pub reason: String,
    /// The evidence dir the executor turn named and the engine bound (`<ledger>/evidence/<id>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_dir: Option<String>,
    /// The bound QE (ledger) run id — the evidence dir's basename.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qe_run_id: Option<String>,
    /// The tree the executor turn started on (the dispatch baseline): a later same-tree retry
    /// resumes [`Self::qe_run_id`] (§3.7), a floor re-run carries this record only on this tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
    /// The verdict the reviewer recorded and the engine bound (`PASS` | `FAIL`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    /// Every reviewer turn of the attempt, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<QeReviewAttempt>,
    /// (core#2109) The engine's own run of the acceptance cases the executor declared: what ran,
    /// on which tree, with each outcome and every case file's text. `None` when the executor
    /// declared none (and on every record written before it existed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cases: Option<crate::qe_acceptance::cases::AcceptanceRecord>,
}

/// (F23) One "redo the QE check" ([`crate::workflow::HumanDecision::RetryQe`]): the QE unit ran
/// again from fresh evidence, with a new isolated reviewer session, because its last reviewer record
/// was no verdict on the work (inconclusive, no reviewer, or no bound verdict).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QeRedo {
    /// The tree the redone record was taken on (the cap counts redos per tree).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
    /// The unit attempt whose record was redone.
    pub from_attempt: u32,
    /// The redone record's outcome (`inconclusive` | `unavailable` | `invalid`).
    pub outcome: String,
    /// The QE (ledger) run the redone record bound, if any: retired, so a redo's executor can never
    /// name it again (the redo binds a NEW QE run).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qe_run_id: Option<String>,
    /// The seats that record's reviewer turns ran on: the next dispatch tries them last in their
    /// basis tier, so a seat that gave no verdict is not the first one asked again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seats: Vec<String>,
    /// The record's reason, bounded (what the reviewer said it could not do).
    pub reason: String,
    /// Who asked for the redo (the gate's actor, else `operator`).
    pub by: String,
    /// When (unix millis).
    pub at: i64,
    /// (core#2109) The redone record's engine acceptance record: the redo's executor is handed it,
    /// so it learns why its cases did not pass beyond the bounded reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cases: Option<crate::qe_acceptance::cases::AcceptanceRecord>,
}

/// One reviewer turn: the seat, its basis and how the turn ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QeReviewAttempt {
    pub seat: String,
    pub basis: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub same_cli: bool,
    /// `verdict` | `seat_failure:<reason>` | `invalid`.
    pub status: String,
    /// The turn's nonce: it names the turn's OWN decisions log
    /// (`gate_hook::qe_review_decisions_path`), which the fold judges as this turn's alone.
    #[serde(default)]
    pub session: String,
    /// Whether the turn's carrier armed governance (its `StepOutput::governed`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub governed: bool,
    /// Whether the turn made tool calls (its `StepOutput::tools` was non-empty).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tool_activity: bool,
    /// The unit attempt the turn ran in — its decisions log lives under that attempt's dir, which
    /// a floor re-run's carried record still names. The first attempt is
    /// zero. Never decode a missing historical field as an executed turn.
    #[serde(
        default = "missing_qe_attempt",
        skip_serializing_if = "qe_attempt_unknown"
    )]
    pub attempt: u32,
}

fn missing_qe_attempt() -> u32 {
    u32::MAX
}
pub(crate) fn qe_attempt_unknown(value: &u32) -> bool {
    *value == missing_qe_attempt()
}

/// Lifecycle status of a [`WorkUnit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitStatus {
    Pending,
    Distributed,
    Done,
    Rejected,
}

/// The methodology stage a unit belongs to (the recon → build → adversarial-review → functional-test
/// spine). Classified from the unit's description in [`crate::plan`]; surfaced as a per-unit badge so
/// the methodology is legible (you can tell a Recon unit from a Build unit from a Review unit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StageKind {
    /// Decompose / explore / map the problem before building.
    Recon,
    /// The main implementation work (the default).
    #[default]
    Build,
    /// Adversarial review — a distinct critic checks the build (evaluator ≠ creator).
    Review,
    /// Functional testing — verify the build actually works.
    Test,
}

impl StageKind {
    /// Classify a unit's stage from its description (a v1 keyword heuristic — the spine made visible
    /// without changing how units are planned).
    pub fn classify(description: &str) -> StageKind {
        let d = description.to_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| d.contains(w));
        if has(&["test", "verify", "validate", "functional", "qa "]) {
            StageKind::Test
        } else if has(&[
            "review",
            "audit",
            "adversarial",
            "critique",
            "evaluate",
            "inspect",
        ]) {
            StageKind::Review
        } else if has(&[
            "recon",
            "research",
            "explore",
            "investigate",
            "decompose",
            "map the",
            "scope ",
        ]) {
            StageKind::Recon
        } else {
            StageKind::Build
        }
    }

    /// Short label for the UI badge.
    pub fn label(self) -> &'static str {
        match self {
            StageKind::Recon => "recon",
            StageKind::Build => "build",
            StageKind::Review => "review",
            StageKind::Test => "test",
        }
    }
}

/// WHY a particular CLI was assigned to a unit — the council's decision made visible. The verdict is
/// otherwise computed in [`crate::distribute`] and thrown away; capturing it here is what lets the UI
/// answer "why *this* CLI". Percentages are `0..=100` (not `f32`) so `WorkUnit` stays `Eq`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum RoutingInfo {
    /// The council convened and its verdict named the winning seat. No longer PRODUCED (core#590
    /// S5: distribution convenes no council); kept so a recorded run's routing still loads.
    Council {
        winner: String,
        /// Council agreement ratio, `0..=100`.
        agreement_pct: u8,
        /// How many seats returned a vote.
        returned: u32,
        /// How many seats were CONVENED — the denominator `returned` must be read against.
        ///
        /// `returned: 1` describes a complete one-seat council and a three-seat council that
        /// lost two seats, and only this field separates them. Recorded on the routing artifact
        /// itself so an auditor reading a stored decision never has to reconstruct the quorum
        /// from the session's roster (FINDING-026 D).
        ///
        /// `None` means UNKNOWN, never "equal to `returned`" — a unit distributed by an engine
        /// older than that fix has no seat count on it.
        ///
        /// The `Option` is what carries the back-compat: serde reads a missing `Option` field as
        /// `None`, so the `default` below is belt-and-braces (proven by mutation — the legacy-load
        /// test passes with it removed). It matters because `WorkUnit` round-trips its WHOLE
        /// struct through `metadata` and `session_units` DROPS any unit that fails to deserialize
        /// (`from_node(n).ok()`): a required field here would silently erase every historical
        /// council unit from the run view, no error anywhere.
        ///
        /// Not `u32` defaulting to 0 — that is an impossible denominator, and it would reach the
        /// UI as "3 of 0 seats" instead of falling back to the unquantified wording.
        #[serde(default)]
        seated: Option<u32>,
        /// How many dissenting voices the verdict recorded.
        dissent: u32,
    },
    /// No usable verdict (no quorum, or the winner named no roster seat) — degraded to the first
    /// seat. No longer PRODUCED (core#590 S5); kept so a recorded run's routing still loads.
    Degraded { reason: String },
    /// A review/test unit was REASSIGNED off its routed seat to enforce evaluator ≠ creator (the
    /// critic must differ from the CLI that produced the work it checks). `was` is the routed pick
    /// (the `Teamed` seat; on a run recorded before core#590 S5, the council's pick).
    EvaluatorDistinct { winner: String, was: String },
    /// No council convened — this unit is a deterministic tool execution. The `assigned_cli` is
    /// the literal command name (first element of `tool_cmd`).
    Tool,
    /// (core#590 S5) The seat was picked WITHOUT a council — the routing every seated unit gets
    /// since distribution stopped convening one: the first eligible seat the unit's skills admit,
    /// in roster order. `winner` is that seat. The evaluator≠creator fence runs after it, so a
    /// review/test unit the fence moved off a builder seat reads
    /// [`RoutingInfo::EvaluatorDistinct`] instead (its `was` is this pick). Additive on the wire:
    /// `{"method":"teamed","winner":"<seat>"}`; `Council` and `Degraded` stay for the routing a
    /// recorded run already carries.
    Teamed { winner: String },
    /// (DES-STANDIN-001 §5.1) The unit is checked by a STAND-IN: no seat distinct from its
    /// builders (or from the run's parties) could take it, and a person consented. `winner` is the
    /// binding key (`claude~1`), `base` the credential it runs on, `role` the independent role it
    /// fills (`evaluator` | `party_excluded`). Only on a stand-in-aware run. Additive on the wire:
    /// `{"method":"stand_in","winner":"claude~1","base":"claude","role":"evaluator"}`.
    StandIn {
        winner: String,
        base: String,
        role: String,
    },
}

impl WorkUnit {
    /// (core#1925) The unit was dispatched at least once: a dispatch stamp (`plan_rev`, or
    /// `last_attempt` for a unit dispatched before `plan_rev` existed; neither is cleared by a
    /// rewind) or a finished status. `Distributed` alone is not proof: distribution assigns every
    /// planned unit a seat before any runs (`pipeline::apply_distributions`). Conservative: a
    /// unit planned fresh on an ord that ran inherits that ord's attempt floor and reads as
    /// dispatched.
    pub fn was_dispatched(&self) -> bool {
        self.plan_rev.is_some()
            || self.last_attempt.is_some()
            || matches!(self.status, UnitStatus::Done | UnitStatus::Rejected)
    }

    /// Build a fresh `Pending` unit for the plan.
    pub fn pending(
        id: impl Into<String>,
        session_id: impl Into<String>,
        ord: u32,
        description: impl Into<String>,
    ) -> Self {
        let description = description.into();
        WorkUnit {
            pass_started_ms: None,
            write_set: Vec::new(),
            id: id.into(),
            session_id: session_id.into(),
            parent_run_id: None,
            parent_scope: None,
            ord,
            stage: StageKind::classify(&description),
            description,
            assigned_cli: None,
            assigned_invocation: None,
            council_task_ref: None,
            routing: None,
            denial_reason: None,
            denial: None,
            // A new unit has a known, empty record; `None` is a unit persisted before it existed.
            denials_behind: Some(Vec::new()),
            phase_ref: None,
            conformance_ref: None,
            phase_status: None,
            collection_scope: None,
            skill_ref: None,
            allowed_skills: Vec::new(),
            base_skill_ref: None,
            gate: crate::workflow::GateSpec::default(),
            role: crate::workflow::PhaseRole::default(),
            owner: crate::workflow::StepOwner::default(),
            budget_secs: None,
            pool: None,
            pool_seating: None,
            consent_choice: None,
            repeat_from: None,
            repeat_passes: 0,
            repeat_choice: None,
            carried_deferred: Vec::new(),
            validator: None,
            required_deliverables: Vec::new(),
            executes_code: false,
            requires_capture_report: false,
            answer_only: false,
            prompt_only: false,
            rework_on_review_fail: false,
            auto_rework_on_fail: false,
            reviewer_seat: None,
            capture_report: None,
            tool_cmd: None,
            worker_failed_clis: Vec::new(),
            content_refused_clis: Vec::new(),
            authored_by: Vec::new(),
            review_edits: Vec::new(),
            authored_binaries: Vec::new(),
            observed_providers: Vec::new(),
            providers_unobserved: false,
            observation_pending: false,
            observation_reset: false,
            provider_shared_seats: Vec::new(),
            author_probe: None,
            depends_on: Vec::new(),
            pre_build_scope: false,
            tests_only_scope: false,
            tests_only_run: false,
            team_run: false,
            catalog: None,
            rubric: None,
            gathered_by: Vec::new(),
            team: None,
            member_step: None,
            scope_warnings: Vec::new(),
            worktree_guarded: false,
            worktree_baseline: None,
            worktree_mutation: None,
            notes_root: None,
            qe_ledger_root: None,
            run_base_commit: None,
            repo_checks_floor: false,
            default_floor: false,
            repo_checks: None,
            last_attempt: None,
            plan_rev: None,
            rework_of: None,
            rework_amendment: None,
            advice_scope: None,
            review_rounds: Vec::new(),
            operator_rulings: Vec::new(),
            requested_rejudge: None,
            carried_items: Vec::new(),
            carried_keys: Vec::new(),
            carried_tree: None,
            floor_auto_retries: 0,
            instructions: None,
            amendments: Vec::new(),
            structured_description: false,
            status: UnitStatus::Pending,
            exclude_seats: Vec::new(),
            assurance: None,
            qe_acceptance: None,
            qe_reviewer_seats: Vec::new(),
            qe_floor_note: None,
            qe_review_session: None,
            qe_evidence_dir: None,
            qe_review: None,
            qe_redos: Vec::new(),
            rule_steps: Vec::new(),
            rule_check: None,
            rule_skips: Vec::new(),
            changed_code: None,
            rule_carried_skips: Vec::new(),
            document_review: None,
            rule_councils: 0,
            editor_conformance: None,
            draft_render: None,
            rule_settled: Vec::new(),
            rule_instructions: None,
            rule_deliver_tokens: Vec::new(),
            read_view: None,
            run_context: None,
        }
    }

    /// The workflow PHASE ID backing this unit — the suffix of [`Self::id`] after the session
    /// prefix (`<session>:<phase_id>` for def-driven runs, `<session>:u<ord>` for prose-planned
    /// ones; see [`crate::plan`]). Distinct from [`Self::phase_ref`], which the execute path sets
    /// to the synthetic ORCHESTRATION phase (`unit-<ord>`).
    ///
    /// This is the token an operator actually sees in the API and would naturally author a
    /// governance `applies_to` against, so policy selection matches it alongside `unit-<ord>`.
    /// `None` when the id does not carry the session prefix (hand-built units in tests).
    pub fn phase_id(&self) -> Option<&str> {
        self.id
            .strip_prefix(&self.session_id)?
            .strip_prefix(':')
            .filter(|suffix| !suffix.is_empty())
    }

    /// The generated preflight for a run without a repository scores audience and content
    /// from the brief alone. A repository scope step still needs its code graph, and an
    /// ordinary Understand turn may need to ask the user a question.
    pub(crate) fn rates_unbound_risk(&self, bound: bool) -> bool {
        !bound
            && self.phase_id() == Some(crate::plan_gate::SCOPE_STEP_ID)
            && self.catalog.as_deref() == Some("understand")
            && self.role == crate::workflow::PhaseRole::Neutral
            && self.tool_cmd.is_none()
            && self.structured_description
            && self.instructions.is_some()
    }

    /// Whether this unit's current attempt is the PA's review of a member's step
    /// (DES-TEAMING-002 §8.8): an evaluator turn over the member's tree, read-only by
    /// construction ([`crate::write_posture::WritePosture::of`]) whatever the step's own phase
    /// declared.
    pub fn is_member_step_review(&self) -> bool {
        self.member_step
            .as_ref()
            .is_some_and(|m| m.reviewing.is_some())
    }
}

impl ToNode for WorkUnit {
    fn node_kind() -> &'static str {
        WORK_UNIT
    }

    fn to_node(&self) -> Node {
        let mut node = Node::new(
            synthetic_symbol(WORK_UNIT, &self.id),
            NodeKind::Other(WORK_UNIT.to_string()),
            self.id.clone(),
            Language::new(SYMBOL_SCHEME),
            Location::new(format!("{WORK_UNIT}/{}", self.id), Span::ZERO),
        );
        if let serde_json::Value::Object(map) =
            serde_json::to_value(self).expect("WorkUnit serializes to JSON")
        {
            node.metadata = map;
        }
        // (core#1380) A worker failure keeps its output's tail in the denial and the review rounds:
        // a notes link there names the host temp dir. Scrubbed before and after the redaction,
        // as the output records are (a redaction can join a path split across a continuation).
        const NOTES_FIELDS: &[&str] =
            &["denial_reason", "denial", "denials_behind", "review_rounds"];
        crate::execute::scrub_notes_fields(&mut node.metadata, NOTES_FIELDS);
        crate::tool_activity::redact_fields(
            &mut node.metadata,
            &["denial_reason", "denial", "denials_behind"],
        );
        crate::execute::scrub_notes_fields(&mut node.metadata, NOTES_FIELDS);
        node
    }
}

impl FromNode for WorkUnit {
    fn from_node(node: &Node) -> anyhow::Result<Self> {
        match &node.kind {
            NodeKind::Other(k) if k == WORK_UNIT => {}
            other => anyhow::bail!("expected NodeKind::Other({WORK_UNIT:?}), got {other:?}"),
        }
        serde_json::from_value(serde_json::Value::Object(node.metadata.clone()))
            .map_err(|e| anyhow::anyhow!("node {} is not a valid WorkUnit: {e}", node.name))
    }
}

// ── Store primitives (the single shared-store read/write the pipeline uses) ──────

/// Upsert a node onto the store via the batch write path. Called only from the actor thread (the
/// single writer for `shared_writers=false` backends).
pub fn put_node(store: &mut dyn GraphStore, node: Node) -> anyhow::Result<()> {
    store.begin_batch()?;
    store.upsert_nodes(&[node])?;
    store.commit_batch()?;
    Ok(())
}

/// Upsert SEVERAL nodes in ONE batch — the atomic multi-record write (e.g. a run's launch stub +
/// its project membership, or an `AwaitingHuman` session + its durable interaction request, both
/// DES-PROJECT-001). One `begin_batch`/`commit_batch`, so the records commit together or not at all.
pub fn put_nodes(store: &mut dyn GraphStore, nodes: &[Node]) -> anyhow::Result<()> {
    store.begin_batch()?;
    store.upsert_nodes(nodes)?;
    store.commit_batch()?;
    Ok(())
}

/// Read an [`AgentSession`] back by id.
pub fn get_session(
    store: &dyn GraphRead,
    session_id: &str,
) -> anyhow::Result<Option<AgentSession>> {
    match store.get_node(&synthetic_symbol(AGENT_SESSION, session_id))? {
        Some(node) => Ok(Some(AgentSession::from_node(&node)?)),
        None => Ok(None),
    }
}

/// Read every [`WorkUnit`] belonging to `session_id`, ordered by `ord`.
pub fn session_units(store: &dyn GraphRead, session_id: &str) -> anyhow::Result<Vec<WorkUnit>> {
    read_session_units(store, session_id, false)
}

/// A damaged unit must not silently drop an author from a review.
pub(crate) fn review_units(
    store: &dyn GraphRead,
    session_id: &str,
) -> anyhow::Result<Vec<WorkUnit>> {
    read_session_units(store, session_id, true)
}

fn read_session_units(
    store: &dyn GraphRead,
    session_id: &str,
    strict: bool,
) -> anyhow::Result<Vec<WorkUnit>> {
    // (core#1346) Another run's unit is skipped on its raw `session_id` before it is decoded: a
    // per-run read decodes this run's units only. A node without the field is decoded and judged
    // on the decoded id, as before.
    let mut units = Vec::new();
    for n in run_unit_nodes(store, session_id)? {
        if n.metadata
            .get("session_id")
            .and_then(|v| v.as_str())
            .is_some_and(|id| id != session_id)
        {
            continue;
        }
        match WorkUnit::from_node(&n) {
            Ok(u) if u.session_id == session_id => units.push(u),
            Err(err) if strict => anyhow::bail!("cannot verify the authors of this run: {err}"),
            _ => {}
        }
    }
    units.sort_by_key(|u| u.ord);
    if strict && units.windows(2).any(|w| w[0].ord == w[1].ord) {
        anyhow::bail!("ambiguous step ordering in the review record");
    }
    Ok(units)
}

/// (core#1795) The unit nodes a run's reads start from, found through the store's name index: a
/// unit is named by its id, `{session_id}:{phase}` (minted in [`crate::plan::plan_from_def`] and
/// [`crate::plan::plan_units`]; every other unit construction clones a planned one), so the
/// name prefix `{session_id}:` reaches this run's nodes without reading every unit on the store. A
/// one-run read then costs the same on a store of 4 runs or 4000. The prefix match is ASCII
/// case-insensitive and also takes other kinds named under the run (its results), so callers still
/// keep only `WORK_UNIT` nodes and judge each on its `session_id`.
fn run_unit_nodes(store: &dyn GraphRead, session_id: &str) -> anyhow::Result<Vec<Node>> {
    let kind = NodeKind::Other(WORK_UNIT.to_string());
    Ok(store
        .find_symbols_by_name_prefix(&format!("{session_id}:"), None)?
        .into_iter()
        .filter(|n| n.kind == kind)
        .collect())
}

/// Read the unit at a session's cursor without dropping undecodable nodes from its ordering.
/// Raw session identity and ordinals locate the node; only the selected node is decoded.
/// An unreadable ordinal on any node in this session prevents locating the cursor safely.
pub fn session_unit_at(
    store: &dyn GraphRead,
    session_id: &str,
    unit_ix: usize,
) -> anyhow::Result<Option<WorkUnit>> {
    let prefix = format!("{session_id}:");
    let mut nodes = Vec::new();
    for node in run_unit_nodes(store, session_id)? {
        let belongs = match node.metadata.get("session_id").and_then(|v| v.as_str()) {
            Some(id) => id == session_id,
            None => node.name.starts_with(&prefix),
        };
        if !belongs {
            continue;
        }
        let ord = node
            .metadata
            .get("ord")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "run {session_id}: cannot locate unit position {unit_ix}: \
                     node {} has an unreadable ord",
                    node.name
                )
            })?;
        nodes.push((ord, node));
    }
    nodes.sort_by_key(|(ord, _)| *ord);
    nodes
        .get(unit_ix)
        .map(|(_, node)| {
            WorkUnit::from_node(node).map_err(|e| {
                anyhow::anyhow!(
                    "run {session_id}: unit position {unit_ix} could not be decoded: {e}"
                )
            })
        })
        .transpose()
}

/// Every [`WorkUnit`] on the store grouped by its session, each group ordered by `ord` — ONE scan
/// of the unit nodes. A whole-store read (the sessions-detail fold behind every run read) builds
/// on this, never on [`session_units`] per session: that re-reads and re-parses EVERY unit for
/// EACH session, O(sessions × units), which on a long-lived store (~120 runs) cost ~3 s per read
/// and held the actor the whole time (wicked-crew#944).
pub fn units_by_session(
    store: &dyn GraphRead,
) -> anyhow::Result<std::collections::HashMap<String, Vec<WorkUnit>>> {
    let query = SymbolQuery {
        kinds: vec![NodeKind::Other(WORK_UNIT.to_string())],
        ..Default::default()
    };
    let mut groups: std::collections::HashMap<String, Vec<WorkUnit>> =
        std::collections::HashMap::new();
    for unit in store
        .find_symbols(&query)?
        .iter()
        .filter_map(|n| WorkUnit::from_node(n).ok())
    {
        groups
            .entry(unit.session_id.clone())
            .or_default()
            .push(unit);
    }
    for units in groups.values_mut() {
        units.sort_by_key(|u| u.ord);
    }
    Ok(groups)
}

/// Every session on the store (unordered).
pub fn all_sessions(store: &dyn GraphRead) -> anyhow::Result<Vec<AgentSession>> {
    let query = SymbolQuery {
        kinds: vec![NodeKind::Other(AGENT_SESSION.to_string())],
        ..Default::default()
    };
    Ok(store
        .find_symbols(&query)?
        .iter()
        .filter_map(|n| AgentSession::from_node(n).ok())
        .collect())
}

/// A unit's APPROVED work output, if the unit ran + its phase resolved. This is the read the
/// engine itself builds on — evaluator artifact-passing ([`crate::pipeline`]'s `creator_output_for`)
/// and prior-unit context injection — so it deliberately returns `None` for a REJECTED unit's
/// partial record: no unapproved output may ever be handed to a later unit as reviewed work
/// (ADR-0003). The rejected record is read through [`get_unit_transcript`] instead.
pub fn get_work_output(store: &dyn GraphRead, unit_id: &str) -> Option<String> {
    let node = store
        .get_node(&synthetic_symbol(crate::execute::WORK_OUTPUT, unit_id))
        .ok()??;
    // Records written before `resolution` existed were only ever written on approval, so an
    // ABSENT marker reads as resolved; only an explicit rejected marker filters.
    if node
        .metadata
        .get(crate::execute::RESOLUTION_KEY)
        .and_then(|v| v.as_str())
        == Some(crate::execute::RESOLUTION_REJECTED)
    {
        return None;
    }
    node.metadata
        .get("output")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

/// A unit's transcript RECORD — what [`get_work_output`] cannot say (usability review #1): a
/// REJECTED unit's partial output survives here, flagged, with the structured denial beside it,
/// and a unit denied BEFORE any output existed still answers with an explicit failure record
/// (`output: None` + the deny's claim/rule/tool) instead of nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitTranscript {
    /// The unit this record belongs to.
    pub unit_id: String,
    /// `resolved` — the phase resolved approved and `output` is the gated work product; or
    /// `rejected` — the unit was denied/failed and `output` (when present) is PARTIAL: whatever
    /// existed at rejection, never an approved artifact.
    pub resolution: String,
    /// `true` ⇔ `resolution == "rejected"` — the one-bool flag a reader needs to distinguish
    /// partial-from-failure output from resolved output.
    pub partial: bool,
    /// The phase status token the record was written under (`approved`, `rejected`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase_status: Option<String>,
    /// The transcript text. `None` on a rejected record when NO output existed at rejection
    /// (a pre-output deny) — the record then exists purely to carry the denial.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// The prose WHY, when rejected (same string as the unit's `denial_reason`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denial_reason: Option<String>,
    /// The machine-readable WHY, when rejected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denial: Option<UnitDenial>,
    /// (core#791) The attempt this record belongs to. Absent on a resolution record written before
    /// attempts were stamped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    /// (core#791) Every attempt of the unit that left a per-attempt output record, oldest first.
    /// Filled by [`get_unit_transcript_at`] (the operator read); [`get_unit_transcript`], the
    /// engine's own read of the resolution record, leaves it empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<u32>,
}

/// Read a unit's transcript record — resolved OR rejected — or `None` when the unit never ran far
/// enough to leave one (see [`UnitTranscript`]).
pub fn get_unit_transcript(store: &dyn GraphRead, unit_id: &str) -> Option<UnitTranscript> {
    let node = store
        .get_node(&synthetic_symbol(crate::execute::WORK_OUTPUT, unit_id))
        .ok()??;
    let meta_str = |key: &str| {
        node.metadata
            .get(key)
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    };
    // Pre-`resolution` records were only written on approval — absent marker ⇒ resolved.
    let resolution = meta_str(crate::execute::RESOLUTION_KEY)
        .unwrap_or_else(|| crate::execute::RESOLUTION_RESOLVED.to_string());
    let partial = resolution == crate::execute::RESOLUTION_REJECTED;
    let denial = node
        .metadata
        .get("denial")
        .and_then(|v| serde_json::from_value::<UnitDenial>(v.clone()).ok());
    Some(UnitTranscript {
        unit_id: unit_id.to_string(),
        resolution,
        partial,
        phase_status: meta_str("phase_status"),
        output: meta_str("output"),
        denial_reason: meta_str("denial_reason"),
        denial,
        attempt: meta_attempt(&node),
        attempts: Vec::new(),
    })
}

fn meta_attempt(node: &wicked_apps_core::Node) -> Option<u32> {
    node.metadata
        .get("attempt")
        .and_then(|v| v.as_u64())
        .and_then(|a| u32::try_from(a).ok())
}

/// (core#791) A unit's per-attempt output records, oldest attempt first.
fn attempt_records(store: &dyn GraphRead, unit_id: &str) -> Vec<(u32, wicked_apps_core::Node)> {
    let query = SymbolQuery {
        kinds: vec![NodeKind::Other(
            crate::execute::WORK_OUTPUT_ATTEMPT.to_string(),
        )],
        exact_name: Some(unit_id.to_string()),
        ..Default::default()
    };
    let mut records: Vec<(u32, wicked_apps_core::Node)> = store
        .find_symbols(&query)
        .unwrap_or_default()
        .into_iter()
        .filter(|n| n.metadata.get("unit_id").and_then(|v| v.as_str()) == Some(unit_id))
        .filter_map(|n| meta_attempt(&n).map(|a| (a, n)))
        .collect();
    records.sort_by_key(|(a, _)| *a);
    records.dedup_by_key(|(a, _)| *a);
    records
}

/// (core#791) The operator's transcript read, by attempt. `attempts` lists every attempt that left
/// an output record.
///
/// * `attempt: None` — the unit's RESOLUTION record ([`get_unit_transcript`]) as before; when the
///   unit has none (every attempt was cancelled, or failed into a retry), the NEWEST attempt's
///   record instead.
/// * `attempt: Some(n)` — that attempt's bytes: the resolution record when it was written for `n`,
///   else attempt `n`'s own record, flagged `partial` with resolution `superseded` (a later
///   attempt's record replaced it) or `unresolved` (it ended without one). `phase_status` is then
///   the attempt's step status (`ok`, `timed_out`, `cancelled`, `failed`, `elicitation_failed`).
///   `None` when attempt `n` left no record.
pub fn get_unit_transcript_at(
    store: &dyn GraphRead,
    unit_id: &str,
    attempt: Option<u32>,
) -> Option<UnitTranscript> {
    let records = attempt_records(store, unit_id);
    let attempts: Vec<u32> = records.iter().map(|(a, _)| *a).collect();
    let resolution = get_unit_transcript(store, unit_id);
    let want = match (attempt, &resolution) {
        (None, Some(_)) => None,
        (None, None) => Some(*attempts.last()?),
        (Some(n), Some(r)) if r.attempt == Some(n) => None,
        (Some(n), _) => Some(n),
    };
    let Some(n) = want else {
        return resolution.map(|t| UnitTranscript { attempts, ..t });
    };
    let (_, node) = records.iter().find(|(a, _)| *a == n)?;
    let meta_str = |key: &str| {
        node.metadata
            .get(key)
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    };
    let superseded = resolution
        .as_ref()
        .and_then(|r| r.attempt)
        .is_some_and(|r| r > n);
    Some(UnitTranscript {
        unit_id: unit_id.to_string(),
        resolution: if superseded {
            crate::execute::RESOLUTION_SUPERSEDED
        } else {
            crate::execute::RESOLUTION_UNRESOLVED
        }
        .to_string(),
        partial: true,
        phase_status: meta_str("step_status"),
        output: meta_str("output"),
        denial_reason: None,
        denial: None,
        attempt: Some(n),
        attempts,
    })
}

/// A session plus its ordered units — the read the UI builds its project list from.
#[derive(Debug, Clone)]
pub struct SessionView {
    pub session: AgentSession,
    pub units: Vec<WorkUnit>,
}

#[cfg(test)]
mod tests {
    #[test]
    fn unit_denials_redact_tokens_without_changing_executable_fields() {
        let token = format!(concat!("gh", "p_", "{}"), "Fake7".repeat(4));
        let prose = format!("I used {token} to push");
        let mut unit = WorkUnit::pending("s:u1", "s", 1, "build it");
        unit.denial_reason = Some(prose.clone());
        unit.denial = Some(UnitDenial::new("worker_failure", &prose));
        unit.denials_behind = Some(vec![UnitDenial::new("evaluator", &prose)]);
        unit.tool_cmd = Some(vec!["echo".into(), token.clone()]);
        unit.instructions = Some(prose.clone());
        let node = unit.to_node();
        assert_eq!(node.metadata["denial_reason"], "I used *** to push");
        assert_eq!(node.metadata["denial"]["reason"], "I used *** to push");
        assert_eq!(
            node.metadata["denials_behind"][0]["reason"],
            "I used *** to push"
        );
        assert_eq!(
            node.metadata["tool_cmd"],
            serde_json::json!(["echo", token])
        );
        assert_eq!(node.metadata["instructions"], prose);
        // Recording must not mutate the unit that the engine executes/replays.
        assert_eq!(unit.denial_reason.as_deref(), Some(prose.as_str()));
    }

    /// T17 PIN (core#2109): a review stored before the acceptance record existed reads with no
    /// record, and a record that has none writes no `cases` key (the stored shape is unchanged).
    #[test]
    fn an_old_qe_review_without_cases_deserializes_2109() {
        let old = r#"{"outcome":"pass","reason":"the isolated QE reviewer on `claude` (distinct) recorded PASS on QE run r1","evidence_dir":"/l/.wicked-qe/evidence/r1","qe_run_id":"r1","tree":"t1","verdict":"PASS","attempts":[{"seat":"claude","basis":"distinct","status":"verdict","session":"n1","attempt":1}]}"#;
        let r: QeReview = serde_json::from_str(old).expect("an old record reads");
        assert!(r.cases.is_none());
        assert!(!serde_json::to_string(&r).unwrap().contains("cases"));
        let redo = r#"{"from_attempt":1,"outcome":"inconclusive","reason":"r","by":"op","at":1}"#;
        let r: QeRedo = serde_json::from_str(redo).expect("an old redo reads");
        assert!(r.cases.is_none());
    }

    /// (core#1795) A one-run unit read reaches the run's units through the store's name index: it
    /// never asks the store for every unit node, so it costs the same on a store of 4 runs or 4000.
    /// The run's own units come back in `ord` order; a run whose id the asked one prefixes, and a
    /// result node named under the run, are not units of it.
    #[test]
    fn a_one_run_unit_read_never_scans_every_unit_on_the_store() {
        use std::cell::Cell;
        use wicked_apps_core::SqliteStore;
        use wicked_estate_core::*;

        struct ScanProbe {
            inner: SqliteStore,
            unit_scans: Cell<usize>,
        }
        macro_rules! forward {
            ($($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {
                $(fn $name(&self, $($arg: $ty),*) -> $ret {
                    GraphRead::$name(&self.inner, $($arg),*)
                })*
            };
        }
        impl GraphRead for ScanProbe {
            forward! {
                capabilities() -> StoreCapabilities;
                get_node(id: &SymbolId) -> Result<Option<Node>>;
                find_symbols_by_name_prefix(prefix: &str, limit: Option<usize>) -> Result<Vec<Node>>;
                neighbors(id: &SymbolId, dir: Direction) -> Result<Vec<Edge>>;
                traverse(start: &SymbolId, spec: &TraversalSpec) -> Result<Subgraph>;
                all_nodes() -> Result<Vec<Node>>;
                all_edges() -> Result<Vec<Edge>>;
                unresolved_refs_for_name(name: &str) -> Result<Vec<UnresolvedRef>>;
                file_digest(file: &str) -> Result<Option<String>>;
                indexed_files() -> Result<Vec<String>>;
                file_git_sha(file: &str) -> Result<Option<String>>;
                repo_info() -> Result<Option<RepoInfo>>;
                edge_history(file: &str) -> Result<Vec<HistoricalEdge>>;
                file_content(file: &str) -> Result<Option<String>>;
                symbol_source(node: &Node) -> Result<Option<String>>;
                changes_since(cursor: u64) -> Result<Vec<Change>>;
                node_semantics(symbol: &SymbolId) -> Result<Option<NodeSemantics>>;
                find_by_requirement(requirement: &str) -> Result<Vec<Node>>;
                annotations(symbol: &SymbolId) -> Result<Vec<Annotation>>;
                annotations_by_type(ty: &str) -> Result<Vec<(SymbolId, Annotation)>>;
                annotations_stale_since(cutoff: i64) -> Result<Vec<(SymbolId, Annotation)>>;
                symbol_epoch(id: &SymbolId) -> Result<Option<u64>>;
                edge_supports(source: &SymbolId, target: &SymbolId, kind: &EdgeKind) -> Result<Vec<EdgeSupport>>;
                support_generation(owner: &SupportOwner) -> Result<Option<u64>>;
                support_owners() -> Result<Vec<SupportOwnerState>>;
                stats() -> Result<GraphStats>;
            }
            fn find_symbols(&self, query: &SymbolQuery) -> Result<Vec<Node>> {
                if query
                    .kinds
                    .contains(&NodeKind::Other(WORK_UNIT.to_string()))
                {
                    self.unit_scans.set(self.unit_scans.get() + 1);
                }
                self.inner.find_symbols(query)
            }
        }

        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let mut nodes = Vec::new();
        for run in 0..50 {
            for ord in 1..=3u32 {
                let id = format!("run-{run}");
                nodes.push(WorkUnit::pending(format!("{id}:u{ord}"), id, ord, "d").to_node());
            }
        }
        // The asked run, written out of order, and a run whose id it prefixes.
        for ord in [2u32, 1] {
            nodes.push(WorkUnit::pending(format!("run-x:u{ord}"), "run-x", ord, "x").to_node());
        }
        nodes.push(WorkUnit::pending("run-x:2:u1", "run-x:2", 1, "y").to_node());
        // A node of another kind named under the run (a check result's id): never a unit of it.
        let mut result = Node::new(
            synthetic_symbol("TestResultRecord", "run-x:unit-1:attempt-0:repo_checks"),
            NodeKind::Other("TestResultRecord".to_string()),
            "run-x:unit-1:attempt-0:repo_checks".to_string(),
            Language::new(SYMBOL_SCHEME),
            Location::new("TestResultRecord/run-x:unit-1", Span::ZERO),
        );
        result.metadata.insert("session_id".into(), "run-x".into());
        nodes.push(result);
        put_nodes(&mut store, &nodes).unwrap();
        let probe = ScanProbe {
            inner: store,
            unit_scans: Cell::new(0),
        };

        let units = session_units(&probe, "run-x").unwrap();
        assert_eq!(
            units.iter().map(|u| u.id.as_str()).collect::<Vec<_>>(),
            vec!["run-x:u1", "run-x:u2"],
            "the run's own units, in ord order"
        );
        let at = session_unit_at(&probe, "run-x", 1).unwrap().expect("ix 1");
        assert_eq!(at.id, "run-x:u2");
        assert_eq!(
            session_unit_at(&probe, "run-x", 2).unwrap(),
            None,
            "the result node takes no cursor position"
        );
        assert_eq!(
            session_units(&probe, "run-x:2").unwrap().len(),
            1,
            "the prefixed run reads its own unit"
        );
        assert_eq!(
            probe.unit_scans.get(),
            0,
            "no per-run read asked the store for every unit node"
        );
    }

    /// (core#1795) The name index a one-run unit read uses rests on this: every unit a plan mints
    /// is named `{session_id}:{phase}` (other unit constructions clone a planned unit).
    #[test]
    fn every_planned_unit_is_named_under_its_run() {
        let def: crate::workflow::WorkflowDef = serde_json::from_value(serde_json::json!({
            "id": "d",
            "phases": [{"id": "understand", "kind": "recon"}, {"id": "build", "kind": "build"}]
        }))
        .unwrap();
        let mut units = crate::plan::plan_units("build the thing", "run-q");
        units.extend(crate::plan::plan_from_def(&def, "build the thing", "run-q"));
        assert_eq!(units.len(), 3);
        for u in &units {
            assert!(u.id.starts_with("run-q:"), "{}", u.id);
            assert_eq!(u.session_id, "run-q");
            assert!(u.to_node().name.starts_with("run-q:"), "{}", u.id);
        }
    }

    #[test]
    fn plain_unit_denials_are_byte_identical() {
        let prose = "  Reviewed café.\r\n\tKeep  both spaces.\n";
        let mut unit = WorkUnit::pending("s:u1", "s", 1, "build it");
        unit.denial_reason = Some(prose.into());
        unit.denial = Some(UnitDenial::new("worker_failure", prose));
        unit.denials_behind = Some(vec![UnitDenial::new("evaluator", prose)]);
        let expected = serde_json::to_value(&unit).unwrap();
        assert_eq!(serde_json::Value::Object(unit.to_node().metadata), expected);
    }

    /// (C5) A bench binding every call replaces a governed-only one for the same seat, never the
    /// reverse; a record persisted before the field reads as binding every call.
    /// (core#1010, core#1017) A crash's signature is the exit status plus its last meaningful
    /// line (stack frames and backtrace hints skipped), digits folded — whether or not that line
    /// names "error"; output without the runner's exit marker has none.
    #[test]
    fn a_failure_signature_is_the_exit_status_and_last_meaningful_line() {
        let a = failure_signature(
            "(cli `opencode` exited 1) WARNING: x\nError: Server at http://127.0.0.1:49241 \
             failed\n  at y (z.js:8:1710)\n",
        );
        assert_eq!(
            a.as_deref(),
            Some("exit 1: Error: Server at http://#.#.#.#:# failed")
        );
        assert_eq!(
            a,
            failure_signature(
                "(cli `opencode` exited 1)\nError: Server at http://127.0.0.1:50111 failed"
            )
        );
        // core#1017: the E2E's opencode crash names no "error" and was never counted.
        let reset = "(cli `opencode` exited 1) ECONNRESET: The socket connection was closed \
                     unexpectedly. For more information, pass `verbose: true` in the second \
                     argument to fetch()";
        let sig = failure_signature(reset).unwrap();
        assert!(
            sig.starts_with("exit 1: ECONNRESET: The socket connection"),
            "{sig}"
        );
        assert_eq!(failure_signature(reset), Some(sig.clone()));
        // Other crash shapes the keyword match skipped.
        for (out, want) in [
            (
                "(cli `x` exited 1) TypeError: a is not a function\n    at f (a.js:1:2)",
                "exit 1: TypeError: a is not a function",
            ),
            (
                "(cli `x` exited 139) Segmentation fault",
                "exit 139: Segmentation fault",
            ),
            (
                "(cli `x` exited 101) thread 'main' panicked at src/m.rs:3:5:\nboom\n\
                 note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
                "exit 101: boom",
            ),
            ("(cli `agy` exited 1) boom", "exit 1: boom"),
            (
                "(cli `x` exited 1) fatal: bad\n   0: std::backtrace\n  12: main",
                "exit 1: fatal: bad",
            ),
        ] {
            assert_eq!(failure_signature(out).as_deref(), Some(want), "{out}");
        }
        // The exit status is part of the signature: the same line under another code differs.
        assert_ne!(
            failure_signature("(cli `x` exited 1) boom"),
            failure_signature("(cli `x` exited 2) boom")
        );
        // Not a wrapped worker crash, or nothing meaningful: never counted.
        assert_eq!(failure_signature("boom"), None);
        assert_eq!(
            failure_signature("(cli `x` exceeded the timeout and was killed)"),
            None
        );
        assert_eq!(failure_signature("(cli `x` exited 1)   \n  ---\n"), None);
        let long = format!("(cli `x` exited 1) error: {}", "x".repeat(400));
        assert_eq!(
            failure_signature(&long).map(|s| s.chars().count()),
            Some(160)
        );
        let mut marks = Vec::new();
        assert_eq!(note_seat_failure(&mut marks, "opencode", "e"), 1);
        assert_eq!(note_seat_failure(&mut marks, "codex", "e"), 1);
        assert_eq!(note_seat_failure(&mut marks, "opencode", "e"), 2);
        assert_eq!(note_seat_failure(&mut marks, "opencode", "f"), 1);
        // An empty list is not serialized, and a session without the field deserializes.
        let v = serde_json::to_value(sample_session()).unwrap();
        assert!(v.get("seatFailures").is_none() && v.get("seat_failures").is_none());
        let back: AgentSession = serde_json::from_value(v).unwrap();
        assert!(back.seat_failures.is_empty());
    }

    #[test]
    fn an_all_call_bench_dominates_a_governed_only_one() {
        let b = |reason: &str, governed_only: bool| BenchedSeat {
            cli: "opencode".into(),
            reason: reason.into(),
            source: "launcher".into(),
            governed_only,
            benched_until: None,
            strikes: 0,
            replaced: None,
        };
        let mut bench = vec![b("host floor", true)];
        assert!(!bench_seat(&mut bench, b("host floor again", true)));
        // A cause that does not lift by itself, so `bench_seat` stamps no backoff (core#1479).
        assert!(bench_seat(&mut bench, b("not_installed", false)));
        assert_eq!(bench, vec![b("not_installed", false)]);
        assert!(!bench_seat(&mut bench, b("host floor", true)));
        assert_eq!(bench, vec![b("not_installed", false)]);
        assert!(ungoverned_bench(&[b("host floor", true)]).is_empty());
        let legacy: BenchedSeat =
            serde_json::from_str(r#"{"cli":"pi","reason":"quota_exhausted","source":"ballot"}"#)
                .unwrap();
        assert!(!legacy.governed_only);
    }

    /// (core#810) The pool's fill rides the unit's RECORD: `pool` and `pool_seating` round-trip
    /// through the store node, and a pool-free unit writes neither key (older rows unchanged).
    #[test]
    fn a_units_pool_seating_round_trips_on_its_record_810() {
        use super::*;
        let mut u = WorkUnit::pending("u1", "s", 1, "build it");
        let bare = u.to_node();
        assert!(!bare.metadata.contains_key("pool") && !bare.metadata.contains_key("pool_seating"));
        u.pool = Some(3);
        u.pool_seating = Some(PoolSeating {
            requested: 3,
            seated: 2,
            monitors: vec!["claude#2".into()],
            missing: vec!["codex".into()],
            shortfall: Some("pool 3, seated 2".into()),
        });
        let back = WorkUnit::from_node(&u.to_node()).unwrap();
        assert_eq!(back.pool, Some(3));
        assert_eq!(back.pool_seating, u.pool_seating);
    }

    /// (F-7R3-001, review F3) A transcript's quota refusal benches only a seat with no `Done`
    /// unit in the run; sign-in and missing-binary refusals bench regardless.
    #[test]
    fn a_transcript_refusal_benches_quota_only_while_the_seat_has_no_success() {
        use super::*;
        use wicked_council::types::SeatFailureReason as R;
        let mut done = WorkUnit::pending("u1", "s", 1, "built the thing");
        done.assigned_cli = Some("copilot".into());
        done.status = UnitStatus::Done;
        let mut live = WorkUnit::pending("u2", "s", 2, "failing now");
        live.assigned_cli = Some("copilot".into());
        live.status = UnitStatus::Distributed;
        let mut rejected = WorkUnit::pending("u3", "s", 3, "rejected");
        rejected.assigned_cli = Some("codex".into());
        rejected.status = UnitStatus::Rejected;
        let units = [done, live, rejected];
        assert!(seat_succeeded_in_run(&units, "copilot"));
        assert!(
            !seat_succeeded_in_run(&units, "codex"),
            "a rejected unit is not a success"
        );
        assert!(!seat_succeeded_in_run(&units, "pi"));
        assert_eq!(transcript_bench_reason(R::QuotaExhausted, true), None);
        assert_eq!(
            transcript_bench_reason(R::QuotaExhausted, false).as_deref(),
            Some("quota_exhausted (no success in the run)")
        );
        assert_eq!(
            transcript_bench_reason(R::NotLoggedIn, true).as_deref(),
            Some("not_logged_in")
        );
        assert_eq!(
            transcript_bench_reason(R::NotInstalled, true).as_deref(),
            Some("not_installed")
        );
        // (core#670) A host-forced approval policy is a property of the HOST, not of the work:
        // it benches on first occurrence — even for a seat that already finished a unit in this
        // run (its earlier unit simply never needed to run a command) — so the run's failover
        // routes to a seat that CAN run instead of re-trying the same refusal.
        assert_eq!(
            transcript_bench_reason(R::ApprovalUnavailable, true).as_deref(),
            Some("approval_unavailable")
        );
        assert_eq!(
            transcript_bench_reason(R::ApprovalUnavailable, false).as_deref(),
            Some("approval_unavailable")
        );
    }

    use super::*;

    /// FINDING-019: the ONE human-confirm parser accepts the three real tokens (absent = unattended
    /// default) and FAILS CLOSED on everything else — a typo must not silently downgrade to an
    /// ungated run. Mutation: change the unknown-token arm to `Ok(Self::None)` and the typo/`before:x`
    /// assertions flip to Ok, failing here.
    #[test]
    fn human_confirm_parse_is_canonical_and_fails_closed() {
        // The legitimate tokens.
        assert_eq!(HumanConfirm::parse(None), Ok(HumanConfirm::None));
        assert_eq!(HumanConfirm::parse(Some("")), Ok(HumanConfirm::None));
        assert_eq!(HumanConfirm::parse(Some("none")), Ok(HumanConfirm::None));
        assert_eq!(HumanConfirm::parse(Some("all")), Ok(HumanConfirm::All));
        assert_eq!(
            HumanConfirm::parse(Some("before:2")),
            Ok(HumanConfirm::Before(2))
        );
        assert_eq!(
            HumanConfirm::parse(Some("  before: 3 ")),
            Ok(HumanConfirm::Before(3)),
            "surrounding/inner whitespace is tolerated"
        );

        // FAIL CLOSED — never a silent None. A typo, an unknown word, and a non-numeric ordinal.
        assert!(
            HumanConfirm::parse(Some("al")).is_err(),
            "a typo of 'all' must be rejected, not silently downgraded to None"
        );
        assert!(HumanConfirm::parse(Some("yes")).is_err());
        assert!(
            HumanConfirm::parse(Some("before:x")).is_err(),
            "an unparseable ordinal must be rejected, not silently None"
        );
        assert!(HumanConfirm::parse(Some("before:")).is_err());
    }

    fn sample_session() -> AgentSession {
        AgentSession {
            tests_only_run: false,
            intent_amendments: Vec::new(),
            id: "s-demo".to_string(),
            workflow_id: "wf-s-demo".to_string(),
            problem: "Build a thing".to_string(),
            entity_mode: EntityMode::Shared,
            collection_scope: Some("wicked-agent/s-demo/shared".to_string()),
            clis: vec!["claude".to_string(), "agy".to_string()],
            status: SessionStatus::Planning,
            human_confirm: HumanConfirm::Before(2),
            auto_deliver: false,
            unit_ix: 0,
            attempt: 0,
            workdir: None,
            repo_ref: None,
            extra_write_roots: Vec::new(),
            extra_read_roots: Vec::new(),
            optional_read_roots: Vec::new(),
            project_graph: None,
            project_id: None,
            archived_at: None,
            archive_note: None,
            verified_tree: None,
            run_branch: None,
            base_commit: None,
            finished_at: None,
            seat_failures: Vec::new(),
            benched_seats: Vec::new(),
            team: None,
            team_plan: None,
            exclude_seats: Vec::new(),
            evidence_root: None,
            scope: None,
            assurance: Default::default(),
            power: None,
            run_context: None,
            revision_of: None,
            delivered_trees: Vec::new(),
        }
    }

    /// core#2131: `delivered_trees` is back-compatible both ways. A session main's writer stored
    /// (`to_node` before the field: no key) reads back with none, which keeps core#2124's
    /// behaviour; an empty list writes no key; a recorded list round-trips.
    #[test]
    fn delivered_trees_reads_absent_as_empty_and_writes_empty_as_absent_2131() {
        let mut node = sample_session().to_node();
        assert!(
            !node.metadata.contains_key("delivered_trees"),
            "an empty list writes no key: {:?}",
            node.metadata.keys().collect::<Vec<_>>()
        );
        // The pre-#2131 writer's node, with the rest of the fields this one writes.
        node.metadata.remove("delivered_trees");
        assert_eq!(
            AgentSession::from_node(&node).unwrap().delivered_trees,
            Vec::<String>::new()
        );
        let recorded = AgentSession {
            delivered_trees: vec!["c".repeat(40)],
            ..sample_session()
        };
        let node = recorded.to_node();
        assert_eq!(
            node.metadata.get("delivered_trees"),
            Some(&serde_json::json!(["c".repeat(40)]))
        );
        assert_eq!(AgentSession::from_node(&node).unwrap(), recorded);
    }

    /// wicked-core#1230: the runs a checkout re-index waits for — active on THIS repo only; a run
    /// parked at a gate (`AwaitingHuman`) and terminal runs do not hold the graph.
    #[test]
    fn active_runs_on_a_repo_are_its_planning_distributing_and_executing_runs() {
        let mut store = wicked_apps_core::open_store(Some(":memory:")).expect("store");
        let mk = |id: &str, repo: Option<&str>, status: SessionStatus| AgentSession {
            id: id.to_string(),
            workflow_id: format!("wf-{id}"),
            repo_ref: repo.map(str::to_string),
            status,
            ..sample_session()
        };
        let sessions = [
            mk("a", Some("r1"), SessionStatus::Planning),
            mk("b", Some("r1"), SessionStatus::Executing),
            mk("c", Some("r1"), SessionStatus::AwaitingHuman),
            mk("d", Some("r1"), SessionStatus::Completed),
            mk("e", Some("r2"), SessionStatus::Executing),
            mk("f", None, SessionStatus::Distributing),
            mk("g", Some("r1"), SessionStatus::Distributing),
            // A domain mapping parked at a gate still holds its graph (#1230); it is known by the
            // preset on its plan state, as production records it (pi r3).
            AgentSession {
                team_plan: Some(crate::plan_gate::TeamPlanState {
                    preset: Some("domain-extraction".to_string()),
                    ..Default::default()
                }),
                ..mk("h", Some("r1"), SessionStatus::AwaitingHuman)
            },
            AgentSession {
                team_plan: Some(crate::plan_gate::TeamPlanState {
                    preset: Some("domain-extraction".to_string()),
                    ..Default::default()
                }),
                ..mk("i", Some("r1"), SessionStatus::Completed)
            },
        ];
        let nodes: Vec<Node> = sessions.iter().map(ToNode::to_node).collect();
        put_nodes(&mut store, &nodes).expect("put");
        assert_eq!(
            crate::repo::active_runs_on_repo(&store, "r1").expect("read"),
            vec![
                "a".to_string(),
                "b".to_string(),
                "g".to_string(),
                "h".to_string()
            ]
        );
        assert!(crate::repo::active_runs_on_repo(&store, "r3")
            .expect("read")
            .is_empty());
    }

    /// core#2173 (review r1): in team mode two registrations of one remote (different local
    /// keys) share its schema, so a run under one holds the graph for the other.
    #[test]
    fn a_run_under_another_registration_of_the_same_remote_holds_the_team_graph() {
        let test = "domain::tests::a_run_under_another_registration_of_the_same_remote_holds_the_team_graph";
        if !crate::test_env::in_team_child(test, "postgres://wicked@db.example:5432/estate") {
            return;
        }
        let mut store = wicked_apps_core::open_store(Some(":memory:")).expect("store");
        let repo = |id: &str, key: &str, repo_key: &str| crate::repo::RepoEntry {
            id: id.to_string(),
            name: id.to_string(),
            graph_key: crate::code_graph::mint_repo_graph_key(key),
            root_path: format!("/srv/{id}"),
            default_branch: "main".to_string(),
            registered_at: 1,
            code_graph_db: String::new(),
            findings: Vec::new(),
            seat_layers: Vec::new(),
            seat_layers_off: Vec::new(),
            seat_base_image: None,
            seat_memory: None,
            git_url: Some(format!("https://{repo_key}.git")),
            repo_key: Some(repo_key.to_string()),
        };
        let run = AgentSession {
            id: "under-b".to_string(),
            repo_ref: Some("b".to_string()),
            status: SessionStatus::Executing,
            ..sample_session()
        };
        let under_a = AgentSession {
            id: "under-a".to_string(),
            repo_ref: Some("a".to_string()),
            status: SessionStatus::Executing,
            ..sample_session()
        };
        let nodes = vec![
            repo("a", "a", "github.com/o/r").to_node(),
            repo("b", "b", "github.com/o/r").to_node(),
            repo("c", "c", "github.com/o/other").to_node(),
            // The same local key as `a`, another remote: another graph (review r2).
            repo("d", "a", "github.com/o/third").to_node(),
            run.to_node(),
            under_a.to_node(),
        ];
        put_nodes(&mut store, &nodes).expect("put");
        assert_eq!(
            crate::repo::active_runs_on_repo(&store, "b").expect("read"),
            vec!["under-a".to_string(), "under-b".to_string()]
        );
        for other in ["c", "d"] {
            assert!(
                crate::repo::active_runs_on_repo(&store, other)
                    .expect("read")
                    .is_empty(),
                "{other}"
            );
        }
    }

    /// core#2173 (review r1-r2): a run reads the graph its repo's remote names, so the remote does
    /// not change under it: a first or a new `repo_key` is refused while a run on the repo is not
    /// over (paused at a human gate included), and accepted with the same one or once it ends.
    #[cfg(unix)]
    #[test]
    fn a_repo_remote_does_not_change_under_a_run() {
        use wicked_apps_core::HardenedCommand;
        let dir = std::env::temp_dir().join(format!("wicked-remote-hold-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _pin = crate::code_graph::test_support::GraphRootPin::at(&dir);
        let checkout = dir.join("repo");
        std::fs::create_dir_all(&checkout).unwrap();
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ][..],
        ] {
            let ok = std::process::Command::new("git")
                .hardened()
                .arg("-C")
                .arg(&checkout)
                .args(args)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        }
        let mut store = wicked_apps_core::open_store(Some(":memory:")).expect("store");
        let spec = |key: Option<&str>| crate::repo::RepoSpec {
            name: "r".into(),
            root_path: checkout.to_string_lossy().into_owned(),
            registered_at: 1,
            git_url: key.map(|k| format!("https://{k}.git")),
            repo_key: key.map(str::to_string),
        };
        let entry = crate::repo::register_repo(&mut store, spec(None)).unwrap();
        let paused = AgentSession {
            id: "paused".to_string(),
            repo_ref: Some(entry.id.clone()),
            status: SessionStatus::AwaitingHuman,
            ..sample_session()
        };
        put_nodes(&mut store, &[paused.to_node()]).expect("put");
        let first = crate::repo::register_repo(&mut store, spec(Some("github.com/o/a")))
            .expect_err("a first remote under a paused run")
            .to_string();
        assert!(first.contains("paused"), "{first}");
        let over = AgentSession {
            status: SessionStatus::Cancelled,
            ..paused
        };
        put_nodes(&mut store, &[over.to_node()]).expect("put");
        crate::repo::register_repo(&mut store, spec(Some("github.com/o/a"))).unwrap();
        let run = AgentSession {
            id: "holding".to_string(),
            repo_ref: Some(entry.id.clone()),
            status: SessionStatus::Executing,
            ..sample_session()
        };
        put_nodes(&mut store, &[run.to_node()]).expect("put");
        let err = crate::repo::register_repo(&mut store, spec(Some("github.com/o/b")))
            .expect_err("a new remote under a run")
            .to_string();
        assert!(err.contains("holding"), "{err}");
        let same = crate::repo::register_repo(&mut store, spec(Some("github.com/o/a"))).unwrap();
        assert_eq!(same.repo_key.as_deref(), Some("github.com/o/a"));
        let kept = crate::repo::register_repo(&mut store, spec(None)).unwrap();
        assert_eq!(kept.repo_key.as_deref(), Some("github.com/o/a"));
        let ended = AgentSession {
            status: SessionStatus::Completed,
            ..run
        };
        put_nodes(&mut store, &[ended.to_node()]).expect("put");
        let moved = crate::repo::register_repo(&mut store, spec(Some("github.com/o/b"))).unwrap();
        assert_eq!(moved.repo_key.as_deref(), Some("github.com/o/b"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Legacy aliases hold the same persisted graph even after their roots diverge (core#1419).
    /// A new registration at the same root with a different key does not hold that graph.
    #[test]
    fn a_run_under_an_alias_of_the_same_graph_holds_the_graph() {
        let mut store = wicked_apps_core::open_store(Some(":memory:")).expect("store");
        let dir = std::env::temp_dir().join(format!("wicked-alias-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _pin = crate::code_graph::test_support::GraphRootPin::at(&dir);
        let root = dir.to_string_lossy().into_owned();
        let shared_key = crate::code_graph::legacy_repo_graph_key(&dir);
        let other_key = crate::code_graph::mint_repo_graph_key("c");
        let repo = |id: &str, root: &str, key: &str| crate::repo::RepoEntry {
            id: id.to_string(),
            name: id.to_string(),
            graph_key: key.to_string(),
            root_path: root.to_string(),
            default_branch: "main".to_string(),
            registered_at: 1,
            code_graph_db: String::new(),
            findings: Vec::new(),
            seat_layers: Vec::new(),
            seat_layers_off: Vec::new(),
            seat_base_image: None,
            seat_memory: None,
            git_url: None,
            repo_key: None,
        };
        let run = AgentSession {
            id: "under-b".to_string(),
            repo_ref: Some("b".to_string()),
            status: SessionStatus::Executing,
            ..sample_session()
        };
        let nodes = vec![
            repo("a", &root, &shared_key).to_node(),
            repo("b", &format!("{root}/moved"), &shared_key).to_node(),
            repo("c", &root, &other_key).to_node(),
            run.to_node(),
        ];
        put_nodes(&mut store, &nodes).expect("put");
        assert_eq!(
            crate::repo::active_runs_on_repo(&store, "a").expect("read"),
            vec!["under-b".to_string()]
        );
        assert!(crate::repo::active_runs_on_repo(&store, "c")
            .expect("read")
            .is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// EP-K3: a session with no launch exclusion serializes WITHOUT the key (byte-identical to a
    /// pre-K3 row), an old row reads `[]`, and a set exclusion round-trips. The launch's list is
    /// normalized: trimmed, empties dropped, first-seen order, no repeats.
    #[test]
    fn exclude_seats_is_absent_when_empty_and_round_trips_when_set() {
        let s = sample_session();
        let v = serde_json::to_value(&s).unwrap();
        assert!(v.get("exclude_seats").is_none(), "{v}");
        let back: AgentSession = serde_json::from_value(v).unwrap();
        assert!(back.exclude_seats.is_empty());
        let mut set = sample_session();
        set.exclude_seats = vec!["codex".into(), "claude#2".into()];
        let v = serde_json::to_value(&set).unwrap();
        assert_eq!(v["exclude_seats"], serde_json::json!(["codex", "claude#2"]));
        let back: AgentSession = serde_json::from_value(v).unwrap();
        assert_eq!(back.exclude_seats, ["codex", "claude#2"]);
        assert_eq!(
            normalize_exclude_seats(&[" codex ".into(), "".into(), "pi".into(), "codex".into()]),
            ["codex", "pi"]
        );
    }

    /// (core#1463) The launch's optional read roots persist on the session (a resume leaves out the
    /// same roots), an older row reads none, and none is not written.
    #[test]
    fn optional_read_roots_persist_and_an_older_session_has_none() {
        let s = sample_session();
        let v = serde_json::to_value(&s).unwrap();
        assert!(v.get("optional_read_roots").is_none(), "{v}");
        let mut set = sample_session();
        set.extra_read_roots = vec!["/srv/a".into(), "/srv/b".into()];
        set.optional_read_roots = vec!["/srv/b".into()];
        let back = AgentSession::from_node(&set.to_node()).expect("from_node");
        assert_eq!(back.optional_read_roots, ["/srv/b"]);
        let mut old = serde_json::to_value(&set).unwrap();
        old.as_object_mut().unwrap().remove("optional_read_roots");
        let back: AgentSession = serde_json::from_value(old).unwrap();
        assert!(back.optional_read_roots.is_empty());
    }

    #[test]
    fn session_round_trips_through_node() {
        let s = sample_session();
        let back = AgentSession::from_node(&s.to_node()).expect("from_node");
        assert_eq!(
            s, back,
            "AgentSession must survive a node round-trip losslessly"
        );
    }

    #[test]
    fn unit_round_trips_through_node() {
        let mut u = WorkUnit::pending("s-demo:u1", "s-demo", 1, "Do step one");
        u.assigned_cli = Some("claude".to_string());
        u.status = UnitStatus::Distributed;
        let back = WorkUnit::from_node(&u.to_node()).expect("from_node");
        assert_eq!(
            u, back,
            "WorkUnit must survive a node round-trip losslessly"
        );
    }

    // (core#1413) Ordinary and legacy units keep the same wire shape.
    #[test]
    fn parent_run_id_is_optional_and_only_serializes_when_set() {
        let unit = WorkUnit::pending("r:u1", "r", 1, "work");
        assert_eq!(unit.parent_run_id, None);
        let node = unit.to_node();
        assert!(!node.metadata.contains_key("parent_run_id"));
        assert_eq!(WorkUnit::from_node(&node).unwrap().parent_run_id, None);

        let mut judge = WorkUnit::pending("validator-agent", "validator", 1, "judge");
        judge.parent_run_id = Some("r".to_string());
        let wire = serde_json::to_value(&judge).unwrap();
        assert_eq!(wire["parent_run_id"], "r");
        assert_eq!(serde_json::from_value::<WorkUnit>(wire).unwrap(), judge);
    }

    /// crew#311 / core#297 §2 back-compat: `executes_code` round-trips when set, serializes to
    /// NOTHING when false (non-code units stay byte-identical to before the field existed), and a
    /// unit persisted before the field existed still loads as `false`.
    #[test]
    fn executes_code_is_additive_on_the_persisted_unit() {
        let mut marked = WorkUnit::pending("s-demo:build", "s-demo", 1, "build the feature");
        marked.executes_code = true;
        let back = WorkUnit::from_node(&marked.to_node()).expect("from_node");
        assert!(back.executes_code, "true must survive the round-trip");

        let unmarked = WorkUnit::pending("s-demo:u1", "s-demo", 1, "Do step one");
        assert!(
            !unmarked.to_node().metadata.contains_key("executes_code"),
            "false must not serialize — unmarked units stay byte-identical"
        );

        let mut node = unmarked.to_node();
        node.metadata.remove("executes_code"); // already absent; belt and braces
        let legacy = WorkUnit::from_node(&node).expect("a pre-field unit still loads");
        assert!(!legacy.executes_code, "absent deserializes to false");
    }

    /// A unit distributed before `seated` existed must still load. `WorkUnit::from_node` parses the
    /// whole struct out of `metadata`, and `session_units` drops anything that fails
    /// (`from_node(n).ok()`), so a required `seated` would have made every historical council unit
    /// vanish from the run view with no error anywhere — the run would just show fewer units than
    /// it ran. Caught in review on #151.
    #[test]
    fn a_council_unit_stored_before_seated_existed_still_loads() {
        let mut u = WorkUnit::pending("s-legacy:u1", "s-legacy", 1, "Do step one");
        u.status = UnitStatus::Distributed;
        u.assigned_cli = Some("claude".to_string());
        let mut node = u.to_node();

        // Rewrite the routing artifact into its pre-`seated` shape, exactly as it sits on disk.
        node.metadata.insert(
            "routing".to_string(),
            serde_json::json!({
                "method": "council",
                "winner": "claude",
                "agreement_pct": 100,
                "returned": 1,
                "dissent": 0,
            }),
        );

        let back = WorkUnit::from_node(&node).expect("a pre-`seated` council unit must still load");
        let routing = back.routing.expect("a council unit carries routing");
        let RoutingInfo::Council {
            seated, returned, ..
        } = &routing
        else {
            panic!("expected council routing, got {routing:?}");
        };
        assert_eq!(*returned, 1);
        assert_eq!(
            *seated, None,
            "an absent seat count is UNKNOWN — inferring `seated == returned` would relabel every \
             historical collapsed council as a complete one"
        );

        // …and it goes back out as an explicit `null`, NOT as an absent key. There is no
        // `skip_serializing_if` here on purpose: the event surface already emits `seated: null`
        // when unknown, so a UI reading a routing artifact and a UI reading the event stream get
        // ONE rule for "unknown" instead of two. It is pinned by a test because the run view
        // reserializes every unit it loads, which makes `null` — not absence — the shape a
        // consumer actually sees for a legacy council.
        let wire = serde_json::to_value(&routing).expect("serialize");
        assert_eq!(
            wire["seated"],
            serde_json::Value::Null,
            "unknown must reach consumers as null, got {wire}"
        );
    }

    #[test]
    fn units_are_stage_classified_from_their_description() {
        assert_eq!(StageKind::classify("Add JWT auth"), StageKind::Build);
        assert_eq!(StageKind::classify("Then review it"), StageKind::Review);
        assert_eq!(
            StageKind::classify("Write functional tests"),
            StageKind::Test
        );
        assert_eq!(
            StageKind::classify("Research the codebase"),
            StageKind::Recon
        );
        // The classification rides through `pending` + the node round-trip.
        let u = WorkUnit::pending("s:u1", "s", 1, "Adversarial review of the change");
        assert_eq!(u.stage, StageKind::Review);
        assert_eq!(
            WorkUnit::from_node(&u.to_node()).unwrap().stage,
            StageKind::Review
        );
    }

    /// core#1520 W6: a corrupt unit keeps its cursor position; other runs cannot poison it.
    #[test]
    fn session_unit_at_preserves_raw_positions_and_ignores_other_sessions() {
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let first = WorkUnit::pending("s:u1", "s", 1, "step one");
        let second = WorkUnit::pending("s:u2", "s", 2, "step two");
        let mut other = WorkUnit::pending("s:other", "other", 1, "unrelated").to_node();
        other
            .metadata
            .insert("ord".into(), serde_json::json!("bad"));
        other
            .metadata
            .insert("description".into(), serde_json::json!(false));
        put_nodes(&mut store, &[second.to_node(), other, first.to_node()]).unwrap();

        assert_eq!(
            session_unit_at(&store, "s", 0).unwrap(),
            Some(first.clone())
        );
        assert_eq!(
            session_unit_at(&store, "s", 1).unwrap(),
            Some(second.clone())
        );
        assert_eq!(session_unit_at(&store, "s", 2).unwrap(), None);

        let mut corrupt = first.to_node();
        corrupt
            .metadata
            .insert("description".into(), serde_json::json!(false));
        put_node(&mut store, corrupt.clone()).unwrap();
        let err = session_unit_at(&store, "s", 0).unwrap_err().to_string();
        assert!(
            err.contains("run s") && err.contains("unit position 0"),
            "{err}"
        );
        assert_eq!(session_unit_at(&store, "s", 1).unwrap(), Some(second));

        // Without a string session_id, the raw name still identifies this run's node.
        corrupt
            .metadata
            .insert("session_id".into(), serde_json::json!(false));
        put_node(&mut store, corrupt).unwrap();
        assert!(session_unit_at(&store, "s", 0).is_err());

        // An unreadable ordinal prevents locating the cursor safely, even past the last node.
        let mut bad_ord = first.to_node();
        bad_ord
            .metadata
            .insert("ord".into(), serde_json::json!("bad"));
        put_node(&mut store, bad_ord).unwrap();
        let err = session_unit_at(&store, "s", 2).unwrap_err().to_string();
        assert!(
            err.contains("run s") && err.contains("unit position 2"),
            "{err}"
        );
    }

    #[test]
    fn session_and_units_persist_and_read_back_from_the_store() {
        use wicked_apps_core::open_store;
        let dir = std::env::temp_dir().join("wicked-core-domain-test");
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("domain.db");
        let _ = std::fs::remove_file(&db);
        let mut store = open_store(Some(db.to_str().unwrap())).expect("open_store");

        let s = sample_session();
        put_node(&mut store, s.to_node()).expect("put session");
        put_node(
            &mut store,
            WorkUnit::pending("s-demo:u1", "s-demo", 1, "step one").to_node(),
        )
        .expect("put unit 1");
        put_node(
            &mut store,
            WorkUnit::pending("s-demo:u2", "s-demo", 2, "step two").to_node(),
        )
        .expect("put unit 2");

        let read = get_session(&store, "s-demo")
            .expect("get_session")
            .expect("present");
        assert_eq!(read, s);
        let units = session_units(&store, "s-demo").expect("session_units");
        assert_eq!(units.len(), 2);
        assert_eq!(units[0].ord, 1);
        assert_eq!(units[1].description, "step two");
    }

    /// core#590 S5 — `Teamed` is ADDITIVE on the wire: it round-trips as
    /// `{"method":"teamed","winner":…}`, and every routing a recorded run already carries —
    /// `council` (with and without `seated`), `degraded`, `evaluator_distinct`, `tool` — still
    /// loads, byte-for-byte the shapes the engine wrote before the change.
    #[test]
    fn teamed_routing_is_additive_and_recorded_council_routing_still_loads() {
        let teamed = RoutingInfo::Teamed {
            winner: "codex".into(),
        };
        let wire = serde_json::json!({"method": "teamed", "winner": "codex"});
        assert_eq!(serde_json::to_value(&teamed).unwrap(), wire);
        assert_eq!(serde_json::from_value::<RoutingInfo>(wire).unwrap(), teamed);
        let recorded = [
            (
                serde_json::json!({"method": "council", "winner": "claude", "agreement_pct": 67,
                    "returned": 2, "seated": 3, "dissent": 1}),
                RoutingInfo::Council {
                    winner: "claude".into(),
                    agreement_pct: 67,
                    returned: 2,
                    seated: Some(3),
                    dissent: 1,
                },
            ),
            (
                serde_json::json!({"method": "council", "winner": "claude", "agreement_pct": 100,
                    "returned": 1, "dissent": 0}),
                RoutingInfo::Council {
                    winner: "claude".into(),
                    agreement_pct: 100,
                    returned: 1,
                    seated: None,
                    dissent: 0,
                },
            ),
            (
                serde_json::json!({"method": "degraded", "reason": "no seat returned a vote"}),
                RoutingInfo::Degraded {
                    reason: "no seat returned a vote".into(),
                },
            ),
            (
                serde_json::json!({"method": "evaluator_distinct", "winner": "pi", "was": "claude"}),
                RoutingInfo::EvaluatorDistinct {
                    winner: "pi".into(),
                    was: "claude".into(),
                },
            ),
            (serde_json::json!({"method": "tool"}), RoutingInfo::Tool),
        ];
        for (frame, want) in recorded {
            assert_eq!(
                serde_json::from_value::<RoutingInfo>(frame.clone()).unwrap(),
                want,
                "{frame}"
            );
        }
    }
}
