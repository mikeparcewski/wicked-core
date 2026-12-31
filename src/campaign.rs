//! CAMPAIGN — a dependency-aware parallel scheduler over core Runs (DES-CAMPAIGN-001).
//!
//! A **Campaign** is a DAG of workflow **Runs**: nodes are Runs (each dispatched via the existing
//! [`crate::LaunchSpec`] / `launch_run` machinery), edges are dependencies. Independent nodes start
//! immediately; a dependent node dispatches the instant its deps reach their completion condition.
//! This is a LAYER over the existing Run + [`CoreEvent`] + single-writer actor primitives — NOT a
//! second runtime (REQ NFR1).
//!
//! This module is split cleanly (DES §4):
//!  * **Pure, deterministic scheduling** ([`ready_set`], [`blocked_by_failure`], [`satisfied`],
//!    [`validate`]) — no I/O, no clock, `BTreeSet`/`BTreeMap` working sets so the dispatch decision
//!    is 100-run identical (SC-C9) and unit-testable in isolation.
//!  * **A side-effecting driver** (in the `driver` section below) that runs INSIDE the actor's
//!    single-writer command handler, so "persist then launch" is one atomic write boundary.
//!
//! Campaign state persists like an [`crate::AgentSession`] — one estate node round-trip — so it is
//! durable and crash-resumable (DES §6): a fresh actor re-derives the ready set from the persisted
//! terminal statuses and never re-runs a completed node.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use wicked_apps_core::{
    synthetic_symbol, FromNode, GraphRead, Language, Location, Node, NodeKind, Span, ToNode,
    SYMBOL_SCHEME,
};
use wicked_estate_core::SymbolQuery;

use crate::domain::HumanConfirm;
use crate::scope::EntityMode;
use crate::workflow::HumanDecision;
use crate::LaunchSpec;
use wicked_council::AgenticCli;

/// The estate node-kind token a persisted [`Campaign`] round-trips through (sibling of
/// `AGENT_SESSION` / `WORK_UNIT`). Local to this crate — a Campaign is a wicked-core concept.
pub(crate) const CAMPAIGN: &str = "campaign";

// ── data model (DES §2) ────────────────────────────────────────────────────────

/// The review defaults saved for one job. A campaign definition cannot grant
/// stand-ins on a person's behalf. An aware job without routing asks at a hold.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CampaignReview {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stand_in_aware: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "routing_token"
    )]
    pub review_routing: Option<crate::ReviewRouting>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stand_in_models: BTreeMap<String, crate::StandInReviewModels>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parties: Vec<String>,
}

// A unit enum would also accept {"automatic":null}. Only a string can select a policy.
fn routing_token<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<crate::ReviewRouting>, D::Error> {
    Option::<String>::deserialize(d)?
        .map(|s| {
            serde_json::from_value(serde_json::Value::String(s)).map_err(serde::de::Error::custom)
        })
        .transpose()
}

// Inspect reserved keys and fields before the typed roster drops unknown metadata.
fn campaign_roster<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<AgenticCli>, D::Error> {
    let raw = Vec::<serde_json::Value>::deserialize(d)?;
    crate::refuse_forged_stand_ins(&raw).map_err(serde::de::Error::custom)?;
    serde_json::from_value(serde_json::Value::Array(raw)).map_err(serde::de::Error::custom)
}

/// What one campaign node runs — the reusable Run specification (mirrors [`LaunchSpec`] minus the
/// `session_id`, which `dispatch()` derives from `(campaign, node, attempt)`, §2.1). A node inherits
/// governance, worktree isolation, HITL gates, live output, and per-Run resume for free.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSpec {
    /// The free-text problem this node's Run decomposes into ordered units.
    pub problem: String,
    /// The council roster (`AgenticCli` seats) convened for this node's Run.
    #[serde(deserialize_with = "campaign_roster")]
    pub clis: Vec<AgenticCli>,
    /// Per-job review settings, omitted on legacy campaign definitions.
    #[serde(flatten)]
    pub review: CampaignReview,
    /// Shared vs isolated collection scope for the node's Run.
    pub entity_mode: EntityMode,
    /// The node's internal human-confirm gate policy. `#[serde(default)]` (→ `None`) for back-compat.
    #[serde(default)]
    pub human_confirm: HumanConfirm,
    /// The registered repo the node's Run targets, if any (creates an isolated worktree).
    #[serde(default)]
    pub repo_ref: Option<String>,
    /// The registered `WorkflowDef` id this node's Run follows (e.g. `"feature"` / `"bug"`). When
    /// set, planning is DATA-DRIVEN (phases from the def); `None` falls back to the free-text planner.
    /// `#[serde(default)]` so existing serialised `CampaignDef`s without the field deserialise as `None`.
    #[serde(default)]
    pub workflow_id: Option<String>,
    /// (QE acceptance) SKIP a required QE acceptance on this node's Run, for this reason (non-empty)
    /// — the campaign twin of `LaunchOptions.skipQeAcceptanceReason`: persisted on the Run's
    /// contract (`assurance.qe`, `basis: "operator"`) and labelled on every gate and the delivery.
    /// Refused beside `force_qe_acceptance` (at define time), and on a node whose workflow does not
    /// require QE acceptance (when the node launches, like any launch refusal). `#[serde(default)]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_qe_acceptance_reason: Option<String>,
    /// (QE acceptance) REQUIRE QE acceptance on this node's Run whatever its impact score says.
    /// Same refusals as the skip. Absent (`false`) and neither field set: the node launches with no
    /// word of its own, so the host's standing "QE acceptance off" ([`crate::Core::set_qe_acceptance_off`])
    /// applies when it is set.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub force_qe_acceptance: bool,
    /// The registered project this node's Run is filed in, as `LaunchOptions.projectId` is for any
    /// other launch: its rules are in force for the Run from the first plan on. The caller names it;
    /// it is never inferred from the repository. Unknown or archived: the node's launch fails with
    /// that reason, never an unfiled Run. Absent: an unfiled Run, as before this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

impl RunSpec {
    fn launch_review(&self) -> Result<crate::LaunchStandIn, String> {
        let plan = crate::LaunchStandIn {
            aware: self.review.stand_in_aware,
            pause_on_reviewer_quota: false,
            review_routing: self.review.review_routing,
            review_models: self.review.stand_in_models.clone(),
            parties: self.review.parties.clone(),
            consent: None,
        };
        plan.validate(false)?;
        // Native Rust callers can construct a roster without deserializing it.
        if plan.aware {
            let keys: Vec<_> = self
                .clis
                .iter()
                .map(|c| serde_json::json!({"key": c.key}))
                .collect();
            crate::refuse_forged_stand_ins(&keys)?;
        }
        Ok(plan)
    }

    /// This node's own QE word (refused when it gives both a skip and a force).
    pub(crate) fn qe_word(&self) -> Result<crate::assurance::QeOverride, String> {
        crate::assurance::QeOverride::from_wire(
            self.skip_qe_acceptance_reason.clone(),
            self.force_qe_acceptance,
        )
    }

    /// Build the [`LaunchSpec`] for this node's Run under the dispatch-derived `run_id` (§2.1).
    /// `host` is read NOW, at the node's launch: a node with no QE word of its own runs under the
    /// host's standing skip when QE acceptance is off at the moment it dispatches.
    pub(crate) fn to_launch_spec(
        &self,
        run_id: String,
        host: &crate::assurance::HostQeAcceptance,
    ) -> anyhow::Result<LaunchSpec> {
        let qe_acceptance = host.word_for(
            self.qe_word()
                .map_err(|e| anyhow::Error::new(crate::assurance::QeOverrideRefused(e)))?,
        );
        Ok(LaunchSpec {
            scope: None,
            base_ref: None,
            problem: self.problem.clone(),
            clis: self.clis.clone(),
            entity_mode: self.entity_mode,
            session_id: run_id,
            human_confirm: self.human_confirm,
            auto_deliver: false,
            repo_ref: self.repo_ref.clone(),
            workflow: self.workflow_id.clone(),
            // The project the caller filed this node in; `launch_run_inner` checks and files it.
            project_id: self.project_id.clone(),
            // Campaign runs deliver inside their worktrees; no widening (core#259) —
            // and no read widening either (core#294).
            extra_write_roots: Vec::new(),
            extra_read_roots: Vec::new(),
            optional_read_roots: Vec::new(),
            // No project graph, filed or not. A campaign node's workers see their own repo,
            // which is what a campaign fans out over anyway.
            project_graph: None,
            plan: None,
            deliver_step: None,
            exclude_seats: Vec::new(),
            evidence_root: None,
            primary: None,
            reduced_assurance: false,
            helper_gate_seats: Vec::new(),
            rigor_profile: None,
            stand_in: self.launch_review().map_err(anyhow::Error::msg)?,
            power: false,
            voice: None,
            deliverables: Vec::new(),
            qe_acceptance,
        })
    }
}

/// A schedulable unit of the DAG — one node = one core Run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CampaignNode {
    /// Stable node id, unique within the campaign (must not contain `:` — it keys the run id).
    pub node_id: String,
    /// The Run this node dispatches.
    pub run_spec: RunSpec,
}

/// When a dependency edge is *satisfied* (DES §5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EdgeCondition {
    /// The dep must reach `Completed` (success only) — the default dependency.
    #[default]
    OnSuccess,
    /// The dep must reach any terminal outcome `{Completed, Failed, Cancelled}` (cleanup/report path).
    OnTerminal,
}

/// A dependency edge `from -> to`: `to` becomes eligible once `from` satisfies `condition`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CampaignEdge {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub condition: EdgeCondition,
}

/// How a node failure propagates through the campaign (DES §5.2, REQ FR5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FailurePolicy {
    /// Any node failure → cancel every non-terminal node (incl. `ReadyToResume`), campaign `Failed`.
    FailFast,
    /// (default) A failed node blocks only its transitive `OnSuccess`-dependents; independent
    /// branches run on. Ends `PartiallyCompleted` if any node Blocked/Failed, else `Completed`.
    #[default]
    ContinueIndependent,
    /// A node failure pauses the campaign at a per-node decision (`Retry | Skip | Abort`).
    HumanGateOnFailure,
}

/// The static definition of a campaign — validated + persisted verbatim inside the live [`Campaign`]
/// so a resume can reconstruct nodes/edges/policy/cap without a second store.
/// (DES-L1 PR-1D, core#484) What an UNATTENDED campaign does when a node's run parks at the
/// engine's ESCALATION gate (`gateEscalated`, `awaitingHuman{gateKind: "escalation"}` — EVERY
/// `escalate_denied_unit` class: a verdict / floor / boundary denial AND the dead-seat gate, so
/// under `auto_reject` a quota-exhausted seat cancels the node instead of waiting for a reassign):
/// `hold` = today, the node waits for a human (`campaignNodeAwaitingHuman`);
/// `auto_reject` = the campaign answers the gate itself with Reject — the run cancels, the node
/// reconciles to `Cancelled` and its dependents follow the `OnSuccess` edge rule. Def- and
/// run-level human gates (`gateKind: "def" | "run_level" | "deliver" | …`) HOLD under both — a
/// gate the def or the launch asked for is never answered for the operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DenialGatePolicy {
    #[default]
    Hold,
    AutoReject,
}

impl DenialGatePolicy {
    pub fn as_wire(self) -> &'static str {
        match self {
            DenialGatePolicy::Hold => "hold",
            DenialGatePolicy::AutoReject => "auto_reject",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CampaignDef {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub nodes: Vec<CampaignNode>,
    #[serde(default)]
    pub edges: Vec<CampaignEdge>,
    #[serde(default)]
    pub policy: FailurePolicy,
    /// The global concurrency cap (>= 1) — a resource guard on parallel worktrees + CLI subprocesses.
    pub max_concurrency: usize,
    /// (core#484) The escalation-gate policy — see [`DenialGatePolicy`]. Absent ⇒ `hold`.
    #[serde(default)]
    pub denial_gate: DenialGatePolicy,
}

/// Per-node lifecycle status (DES §2). `TERMINAL = {Completed, Failed, Blocked, Cancelled}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    /// Not yet eligible (a dep is unsatisfied).
    Pending,
    /// Every in-edge satisfied, never launched — `dispatch()` will `LaunchRun` a fresh attempt.
    Ready,
    /// Actively executing in core (consumes a concurrency slot).
    Running,
    /// A HITL gate is open inside the node's Run, waiting on the human — frees the slot (no slot).
    AwaitingHuman,
    /// Human approved; a live (paused) Run exists, queued for a slot before it resumes (no slot).
    ReadyToResume,
    // ── terminal ──
    Completed,
    Failed,
    Blocked,
    Cancelled,
}

impl NodeStatus {
    /// Whether this is an absorbing terminal state (the §4 terminal-skip guard tests this).
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            NodeStatus::Completed
                | NodeStatus::Failed
                | NodeStatus::Blocked
                | NodeStatus::Cancelled
        )
    }
}

/// Campaign lifecycle status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CampaignStatus {
    Running,
    Paused,
    Completed,
    PartiallyCompleted,
    Failed,
    Cancelled,
}

/// A per-Run terminal outcome — the reconciler maps core's `SessionCompleted` / `SessionFailed` /
/// `RunCancelled` events onto these node outcomes (the terminal signal the driver consumes, DES §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NodeOutcome {
    Completed,
    Failed,
    Cancelled,
}

impl NodeOutcome {
    pub(crate) fn as_node_status(self) -> NodeStatus {
        match self {
            NodeOutcome::Completed => NodeStatus::Completed,
            NodeOutcome::Failed => NodeStatus::Failed,
            NodeOutcome::Cancelled => NodeStatus::Cancelled,
        }
    }
}

/// The operator's resolution of a campaign gate (DES §4 step 4, §5.2). One command surface resolves
/// BOTH the per-node HITL gate (`Approve`/`Reject`, node `AwaitingHuman`) and the
/// `HumanGateOnFailure` policy gate (`Retry`/`Skip`/`Abort`, node `Failed` + queued).
#[derive(Debug, Clone)]
pub enum CampaignGateDecision {
    /// Per-node HITL gate: approve (optionally amending the unit instruction) → slot-gated resume.
    Approve { amend: Option<String> },
    /// Per-node HITL gate: reject → terminate the node's Run immediately.
    Reject,
    /// `HumanGateOnFailure`: re-run the failed node (bumps `node_attempt`).
    Retry,
    /// `HumanGateOnFailure`: treat the node as terminally failed (apply continue-independent blocking).
    Skip,
    /// `HumanGateOnFailure`: escalate to fail-fast (cancel everything).
    Abort,
}

/// The live campaign instance — persisted like an [`crate::AgentSession`] (one node round-trip), so
/// it is durable + crash-resumable. `node_run_id` is written ONLY by `dispatch()` (§2.1).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Campaign {
    pub id: String,
    pub def_id: String,
    pub status: CampaignStatus,
    /// The full definition (nodes/edges/policy/cap) — embedded so resume needs no second store.
    pub def: CampaignDef,
    pub node_status: BTreeMap<String, NodeStatus>,
    /// node_id -> live Run id. Written ONLY by `dispatch()`, always from the §2.1 attempt-keyed rule.
    #[serde(default)]
    pub node_run_id: BTreeMap<String, String>,
    /// node_id -> attempt counter (0-based); part of the run id. Retry bumps this.
    #[serde(default)]
    pub node_attempt: BTreeMap<String, u32>,
    /// An approved-gate decision awaiting a slot (per-node HITL gate, §6.5). Not serde — carries a
    /// runtime [`HumanDecision`]; persisted separately as `pending_decision_amend` below.
    #[serde(skip)]
    pub pending_decision: BTreeMap<String, HumanDecision>,
    /// Persisted shape of `pending_decision` (a `ReadyToResume` node approved mid-crash): the amend
    /// text (or empty). Rehydrated into `pending_decision` on load so resume re-issues the confirm.
    #[serde(default)]
    pub pending_decision_amend: BTreeMap<String, Option<String>>,
    /// The `HumanGateOnFailure` queue — failed nodes awaiting a decision, surfaced independently and
    /// ordered by node_id. A later failure on an already-paused campaign appends (never overwrites).
    #[serde(default)]
    pub pending_failure_gates: Vec<String>,
    /// Whether a fail-fast (or `Abort`) tripped — makes `finalize()` land on `Failed`.
    #[serde(default)]
    pub fail_fast_tripped: bool,
}

impl Campaign {
    /// A fresh campaign from a validated def — every node `Pending`, campaign `Running`.
    pub(crate) fn new(def: CampaignDef) -> Self {
        let node_status = def
            .nodes
            .iter()
            .map(|n| (n.node_id.clone(), NodeStatus::Pending))
            .collect();
        Campaign {
            id: def.id.clone(),
            def_id: def.id.clone(),
            status: CampaignStatus::Running,
            node_status,
            node_run_id: BTreeMap::new(),
            node_attempt: BTreeMap::new(),
            pending_decision: BTreeMap::new(),
            pending_decision_amend: BTreeMap::new(),
            pending_failure_gates: Vec::new(),
            fail_fast_tripped: false,
            def,
        }
    }

    /// The status of a node (defaults to `Pending` for an unknown id — defensive).
    pub fn status_of(&self, node_id: &str) -> NodeStatus {
        self.node_status
            .get(node_id)
            .copied()
            .unwrap_or(NodeStatus::Pending)
    }

    /// Count of nodes actively executing — ONLY `Running` (DES §2). `AwaitingHuman` and
    /// `ReadyToResume` are excluded: neither holds a slot, which is what makes FR6 true at
    /// `max_concurrency=1` while keeping the cap a true bound on concurrent execution.
    pub fn running_count(&self) -> usize {
        self.node_status
            .values()
            .filter(|s| **s == NodeStatus::Running)
            .count()
    }

    /// The attempt counter for a node (0-based).
    pub fn attempt_of(&self, node_id: &str) -> u32 {
        self.node_attempt.get(node_id).copied().unwrap_or(0)
    }

    /// The dispatch-derived run id for a node at its current attempt (§2.1): `"{c}:{n}:a{attempt}"`.
    pub fn derive_run_id(&self, node_id: &str) -> String {
        format!("{}:{}:a{}", self.id, node_id, self.attempt_of(node_id))
    }

    /// The dispatchable set (DES §4): fresh-start `ready_set` ∪ approved-waiting-for-slot
    /// (`ReadyToResume`), ordered by node_id (`BTreeSet`) so `try_fill` is deterministic.
    pub fn dispatchable(&self) -> BTreeSet<String> {
        let mut out = ready_set(&self.def.nodes, &self.def.edges, &self.node_status);
        for (id, st) in &self.node_status {
            if *st == NodeStatus::ReadyToResume {
                out.insert(id.clone());
            }
        }
        out
    }

    /// Rehydrate the runtime-only `pending_decision` map from its persisted amend shape (on load).
    pub(crate) fn rehydrate(&mut self) {
        self.pending_decision = self
            .pending_decision_amend
            .iter()
            .map(|(k, amend)| {
                (
                    k.clone(),
                    // Rehydrated with the default scope: the durable half persists the text only
                    // (DES-L1 PR-1B keeps `pending_decision_amend`'s shape).
                    HumanDecision::Approve {
                        amend: amend.clone(),
                        amend_scope: Default::default(),
                    },
                )
            })
            .collect();
    }

    /// Mirror `pending_decision` into its persisted shape (before a store write).
    pub(crate) fn sync_pending(&mut self) {
        self.pending_decision_amend = self
            .pending_decision
            .iter()
            .map(|(k, d)| {
                let amend = match d {
                    HumanDecision::Approve { amend, .. } => amend.clone(),
                    HumanDecision::RequestChanges { .. }
                    | HumanDecision::Reject
                    | HumanDecision::EditPlan { .. }
                    | HumanDecision::FloorRerun(_)
                    | HumanDecision::AcceptSuggestion
                    | HumanDecision::ConsentChoice { .. }
                    | HumanDecision::Rejudge
                    | HumanDecision::RetryQe
                    | HumanDecision::ReleaseReview
                    | HumanDecision::UseStandIns { .. } => None,
                    // (DES-RULE-CHECK-001 S2) The skips' reasons are the record.
                    HumanDecision::RecheckRules { skips } => (!skips.is_empty()).then(|| {
                        skips
                            .iter()
                            .map(|(id, why)| format!("{id}: {why}"))
                            .collect::<Vec<_>>()
                            .join("; ")
                    }),
                    // (operator ruling 2026-10-21) The rationale is the record, not a unit
                    // instruction — mirrored like an intent amendment's text.
                    HumanDecision::OperatorJudgment { rationale } => Some(rationale.clone()),
                    // (j4-gates) So is a QE skip's reason.
                    HumanDecision::SkipQe { reason } => Some(reason.clone()),
                    // (core#555) A campaign step's amendment is the run's acceptance list, not
                    // a unit instruction — the persisted mirror carries the text either way.
                    HumanDecision::AmendIntent { text } => Some(text.clone()),
                };
                (k.clone(), amend)
            })
            .collect();
    }
}

// ── PURE scheduling (DES §4 — deterministic, no I/O, no clock; SC-C9) ────────────

/// Whether an edge is *satisfied* by its `from` node's current status (DES §5.1):
/// `OnSuccess` ⇔ dep `Completed`; `OnTerminal` ⇔ dep in `{Completed, Failed, Cancelled}`.
pub fn satisfied(status: &BTreeMap<String, NodeStatus>, edge: &CampaignEdge) -> bool {
    match status.get(&edge.from).copied() {
        Some(NodeStatus::Completed) => true,
        Some(NodeStatus::Failed) | Some(NodeStatus::Cancelled) => {
            matches!(edge.condition, EdgeCondition::OnTerminal)
        }
        // Pending / Ready / Running / AwaitingHuman / ReadyToResume / Blocked / missing → not yet.
        _ => false,
    }
}

/// The set of nodes eligible to LAUNCH from scratch: already `Ready`, or `Pending` with EVERY in-edge
/// satisfied. Pure + deterministic (`BTreeSet`, no `HashSet`; SC-C9). A node with no in-edges is
/// ready (in-degree 0 dispatches immediately). A diamond `A→{B,C}→D` marks `D` ready only once BOTH
/// `B` and `C` satisfy — handled by "all in-edges satisfied", no special-casing (SC-C1).
pub fn ready_set(
    nodes: &[CampaignNode],
    edges: &[CampaignEdge],
    status: &BTreeMap<String, NodeStatus>,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for n in nodes {
        match status
            .get(&n.node_id)
            .copied()
            .unwrap_or(NodeStatus::Pending)
        {
            NodeStatus::Ready => {
                out.insert(n.node_id.clone());
            }
            NodeStatus::Pending => {
                let all_satisfied = edges
                    .iter()
                    .filter(|e| e.to == n.node_id)
                    .all(|e| satisfied(status, e));
                if all_satisfied {
                    out.insert(n.node_id.clone());
                }
            }
            _ => {}
        }
    }
    out
}

/// The set of nodes transitively blocked by a failure (DES §5.1): a node is `Blocked` iff ANY of its
/// `OnSuccess` in-edges' dep is `Failed` / `Cancelled` / `Blocked`. A fixpoint over the (insertion-
/// ordered) edge list with a `BTreeSet` working set — deterministic (SC-C9). Only ever blocks a node
/// that hasn't started (`Pending`/`Ready`): a `Running`/`Completed` node's `OnSuccess` deps were all
/// `Completed`, so they can't later fail. `OnTerminal` dependents are NOT blocked (cleanup runs).
pub fn blocked_by_failure(
    nodes: &[CampaignNode],
    edges: &[CampaignEdge],
    status: &BTreeMap<String, NodeStatus>,
) -> BTreeSet<String> {
    // Seed with nodes already recorded `Blocked`, so their dependents propagate.
    let mut blocked: BTreeSet<String> = nodes
        .iter()
        .filter(|n| status.get(&n.node_id).copied() == Some(NodeStatus::Blocked))
        .map(|n| n.node_id.clone())
        .collect();

    loop {
        let mut added = false;
        for e in edges {
            if e.condition != EdgeCondition::OnSuccess {
                continue;
            }
            let dep_status = status.get(&e.from).copied().unwrap_or(NodeStatus::Pending);
            let dep_bad = matches!(dep_status, NodeStatus::Failed | NodeStatus::Cancelled)
                || blocked.contains(&e.from);
            if !dep_bad {
                continue;
            }
            let to_status = status.get(&e.to).copied().unwrap_or(NodeStatus::Pending);
            let blockable = matches!(to_status, NodeStatus::Pending | NodeStatus::Ready)
                && !blocked.contains(&e.to);
            if blockable {
                blocked.insert(e.to.clone());
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    blocked
}

/// Validate a campaign def at define time (DES §2.2). Rejects: an EMPTY campaign (0 nodes), a
/// `max_concurrency < 1`, a duplicate node id, a node/campaign id containing `:` (would collide the
/// derived run id), an edge to/from a nonexistent node, a self-edge, a DUPLICATE `(from,to)` pair
/// (ambiguous condition — reject, don't silently merge), and a CYCLE (topo-sort). A single-node,
/// no-edge campaign is valid (dispatches immediately).
pub fn validate(def: &CampaignDef) -> Result<(), String> {
    if def.nodes.is_empty() {
        return Err(
            "campaign has no nodes (an empty campaign is rejected, not vacuously completed)".into(),
        );
    }
    if def.max_concurrency < 1 {
        return Err("max_concurrency must be >= 1".into());
    }
    if def.id.contains(':') {
        return Err(format!("campaign id must not contain ':': {}", def.id));
    }

    let mut ids: BTreeSet<&str> = BTreeSet::new();
    for n in &def.nodes {
        if n.node_id.contains(':') {
            return Err(format!("node id must not contain ':': {}", n.node_id));
        }
        if !ids.insert(n.node_id.as_str()) {
            return Err(format!("duplicate node id: {}", n.node_id));
        }
        // (QE acceptance) The word's own shape is checked here, before anything persists; whether
        // the node's workflow requires QE acceptance is the launch's to judge (a preset may change
        // between define time and dispatch).
        n.run_spec
            .launch_review()
            .map_err(|e| format!("node {}: {e}", n.node_id))?;
        match n.run_spec.qe_word() {
            Err(e) => return Err(format!("node {}: {e}", n.node_id)),
            Ok(crate::assurance::QeOverride::Skip(r)) if r.trim().is_empty() => {
                return Err(format!(
                    "node {}: skipping QE acceptance needs a reason \
                     (skip_qe_acceptance_reason is empty)",
                    n.node_id
                ))
            }
            Ok(_) => {}
        }
    }

    let mut pairs: BTreeSet<(&str, &str)> = BTreeSet::new();
    for e in &def.edges {
        if !ids.contains(e.from.as_str()) {
            return Err(format!("edge from nonexistent node: {}", e.from));
        }
        if !ids.contains(e.to.as_str()) {
            return Err(format!("edge to nonexistent node: {}", e.to));
        }
        if e.from == e.to {
            return Err(format!("self-edge on node: {}", e.from));
        }
        if !pairs.insert((e.from.as_str(), e.to.as_str())) {
            return Err(format!("duplicate edge: {} -> {}", e.from, e.to));
        }
    }

    detect_cycle(def)?;
    Ok(())
}

/// Kahn's topo-sort cycle detection. `BTreeMap` in-degree table + a sorted seed queue keep it
/// deterministic. If fewer than `|nodes|` are visited, a cycle exists.
fn detect_cycle(def: &CampaignDef) -> Result<(), String> {
    let mut indeg: BTreeMap<&str, usize> = def
        .nodes
        .iter()
        .map(|n| (n.node_id.as_str(), 0usize))
        .collect();
    for e in &def.edges {
        if let Some(d) = indeg.get_mut(e.to.as_str()) {
            *d += 1;
        }
    }
    // Sorted seed (BTreeMap iteration) → deterministic visitation.
    let mut queue: Vec<&str> = indeg
        .iter()
        .filter(|(_, &d)| d == 0)
        .map(|(&k, _)| k)
        .collect();
    let mut visited = 0usize;
    while let Some(n) = queue.pop() {
        visited += 1;
        for e in def.edges.iter().filter(|e| e.from == n) {
            if let Some(d) = indeg.get_mut(e.to.as_str()) {
                *d -= 1;
                if *d == 0 {
                    queue.push(e.to.as_str());
                }
            }
        }
    }
    if visited != def.nodes.len() {
        return Err("campaign graph has a cycle".into());
    }
    Ok(())
}

// ── persistence (mirror AgentSession — one estate node round-trip) ───────────────

impl ToNode for Campaign {
    fn node_kind() -> &'static str {
        CAMPAIGN
    }

    fn to_node(&self) -> Node {
        let mut node = Node::new(
            synthetic_symbol(CAMPAIGN, &self.id),
            NodeKind::Other(CAMPAIGN.to_string()),
            self.id.clone(),
            Language::new(SYMBOL_SCHEME),
            Location::new(format!("{CAMPAIGN}/{}", self.id), Span::ZERO),
        );
        if let serde_json::Value::Object(map) =
            serde_json::to_value(self).expect("Campaign serializes to JSON")
        {
            node.metadata = map;
        }
        node
    }
}

impl FromNode for Campaign {
    fn from_node(node: &Node) -> anyhow::Result<Self> {
        match &node.kind {
            NodeKind::Other(k) if k == CAMPAIGN => {}
            other => anyhow::bail!("expected NodeKind::Other({CAMPAIGN:?}), got {other:?}"),
        }
        let mut c: Campaign =
            serde_json::from_value(serde_json::Value::Object(node.metadata.clone()))
                .map_err(|e| anyhow::anyhow!("node {} is not a valid Campaign: {e}", node.name))?;
        c.rehydrate();
        Ok(c)
    }
}

/// Read a [`Campaign`] back by id.
pub fn get_campaign(store: &dyn GraphRead, id: &str) -> anyhow::Result<Option<Campaign>> {
    match store.get_node(&synthetic_symbol(CAMPAIGN, id))? {
        Some(node) => Ok(Some(Campaign::from_node(&node)?)),
        None => Ok(None),
    }
}

/// A numbered per-run retry/grant goes through the ordinary actor, not the
/// campaign approval queue. Reserve its freed slot in the same answer batch.
/// A scheduler-driven approval already acquired its slot in dispatch().
pub(crate) fn stand_in_slot(
    store: &dyn GraphRead,
    run_id: &str,
) -> anyhow::Result<Option<(Node, String)>> {
    let Some((id, tail)) = run_id.split_once(':') else {
        return Ok(None);
    };
    let Some((node, attempt)) = tail.split_once(':') else {
        return Ok(None);
    };
    if attempt
        .strip_prefix('a')
        .and_then(|n| n.parse::<u32>().ok())
        .is_none()
    {
        return Ok(None);
    }
    let Some(mut campaign) = get_campaign(store, id)? else {
        return Ok(None);
    };
    if !campaign
        .def
        .nodes
        .iter()
        .any(|n| n.node_id == node && n.run_spec.review.stand_in_aware)
    {
        return Ok(None);
    }
    anyhow::ensure!(
        campaign.id == id
            && campaign.derive_run_id(node) == run_id
            && campaign
                .node_run_id
                .get(node)
                .is_some_and(|active| active == run_id),
        "campaign node has moved to another attempt"
    );
    anyhow::ensure!(
        campaign.status == CampaignStatus::Running
            && campaign.def.denial_gate == DenialGatePolicy::Hold,
        "this campaign is paused, finished or rejects escalations"
    );
    if campaign.status_of(node) == NodeStatus::Running {
        return Ok(None);
    }
    anyhow::ensure!(
        campaign.status_of(node) == NodeStatus::AwaitingHuman,
        "this campaign node has no pending stand-in decision"
    );
    anyhow::ensure!(
        campaign.running_count() < campaign.def.max_concurrency,
        "all campaign slots are occupied; retry when a slot is free"
    );
    campaign
        .node_status
        .insert(node.to_owned(), NodeStatus::Running);
    Ok(Some((campaign.to_node(), node.to_owned())))
}

/// Every campaign on the store (unordered).
pub fn all_campaigns(store: &dyn GraphRead) -> anyhow::Result<Vec<Campaign>> {
    let query = SymbolQuery {
        kinds: vec![NodeKind::Other(CAMPAIGN.to_string())],
        ..Default::default()
    };
    Ok(store
        .find_symbols(&query)?
        .iter()
        .filter_map(|n| Campaign::from_node(n).ok())
        .collect())
}

// ── DRIVER (side-effecting; runs INSIDE the actor's single-writer command handler) ──────────────
//
// Every step below executes on the actor thread, so a "persist then launch" pair is one atomic write
// boundary (no other writer interleaves). Combined with §2.1's idempotent, attempt-keyed run id and
// `dispatch()` as the SOLE writer of `node_run_id`, this is crash-safe on either side of the boundary.

use std::collections::HashSet;
use std::sync::mpsc::Sender;
use std::sync::Arc;

use wicked_apps_core::GraphStore;

use crate::command::Command;
use crate::domain::{get_session, put_node, SessionStatus};
use crate::event::CoreEvent;
use crate::workflow::StepRunner;

/// The injectable engine seams the driver threads into core's launch / resume / gate machinery
/// (bundled to keep the driver signatures readable). All shared references — no aliasing with the
/// `&mut store` / `&mut subscribers` / `&mut in_flight` the driver also carries.
pub(crate) struct Seams<'a> {
    pub runner: &'a Arc<dyn StepRunner>,
    pub self_tx: &'a Sender<Command>,
    /// The actor-owned workflow registry (built-ins + file overlay + runtime-registered defs).
    /// Passed to `launch_run_inner` so campaign nodes can use defs registered at runtime.
    pub registry: &'a crate::workflow::WorkflowRegistry,
    /// Actor's `process_gen` UUID — passed to `launch_run_inner`/`confirm_gate` so
    /// exec-bus consumers (DES-002) can match campaign-owned tasks to this actor instance.
    pub process_gen: uuid::Uuid,
    /// Shared lifecycle maps — passed to `cancel_run` so tool child groups are killed
    /// synchronously BEFORE `RunCancelled` is emitted (core#500 / AC2).
    pub lifecycle_maps: &'a Option<Arc<std::sync::Mutex<crate::acp_runner::ElicitationMaps>>>,
    /// The host's standing QE word (`Core::set_qe_acceptance_off`), read as each node launches.
    pub qe_host: &'a crate::assurance::HostQeAcceptance,
}

/// Record + fan out one event (mirrors the actor's single-emit-point helper). Both helpers now bottom
/// out in [`crate::event_log::EventSink::emit`], so campaign events land in the durable per-run log on
/// the same terms as the actor's — a second emit path that only fanned out would be a hole in the
/// audit trail exactly where a campaign's node history lives (FINDING-014).
fn emit(subscribers: &mut crate::event_log::EventSink, ev: CoreEvent) {
    subscribers.emit(ev);
}

/// Persist the campaign (one node round-trip). Mirrors `pending_decision` into its serde shape first.
fn persist(store: &mut dyn GraphStore, campaign: &mut Campaign) -> anyhow::Result<()> {
    campaign.sync_pending();
    put_node(store, campaign.to_node())
}

/// `LaunchCampaign` (DES §4 step 1): validate, persist all-`Pending`, mark the in-degree-0 set
/// `Ready`, `try_fill()`. Returns the campaign id.
pub(crate) fn launch(
    store: &mut dyn GraphStore,
    subscribers: &mut crate::event_log::EventSink,
    in_flight: &mut HashSet<String>,
    seams: &Seams,
    def: CampaignDef,
) -> anyhow::Result<String> {
    validate(&def).map_err(|e| anyhow::anyhow!("invalid campaign: {e}"))?;
    let id = def.id.clone();
    // Clobber guard: refuse to re-launch over an existing non-terminal campaign (resume it instead).
    if let Ok(Some(existing)) = get_campaign(store, &id) {
        if !matches!(
            existing.status,
            CampaignStatus::Completed
                | CampaignStatus::PartiallyCompleted
                | CampaignStatus::Failed
                | CampaignStatus::Cancelled
        ) {
            anyhow::bail!(
                "campaign {id} already exists (status {:?}); resume or cancel it, or use a new id",
                existing.status
            );
        }
    }
    let mut campaign = Campaign::new(def);
    persist(store, &mut campaign)?;
    emit(
        subscribers,
        CoreEvent::CampaignLaunched {
            campaign: id.clone(),
        },
    );
    promote_ready(&mut campaign, subscribers);
    persist(store, &mut campaign)?;
    try_fill(&mut campaign, store, subscribers, in_flight, seams)?;
    finalize_if_done(&mut campaign, subscribers);
    persist(store, &mut campaign)?;
    Ok(id)
}

/// Promote every newly-satisfied `Pending` node to `Ready` (emit `CampaignNodeReady`). Pure ready-set
/// computation drives it; this is the side-effecting half.
fn promote_ready(campaign: &mut Campaign, subscribers: &mut crate::event_log::EventSink) {
    let rs = ready_set(
        &campaign.def.nodes,
        &campaign.def.edges,
        &campaign.node_status,
    );
    for node in rs {
        if campaign.status_of(&node) == NodeStatus::Pending {
            campaign.node_status.insert(node.clone(), NodeStatus::Ready);
            emit(
                subscribers,
                CoreEvent::CampaignNodeReady {
                    campaign: campaign.id.clone(),
                    node,
                },
            );
        }
    }
}

/// The ONLY dispatch path (DES §4). Returns early unless the campaign is `Running` (guards Paused AND
/// Cancelled). Dispatches the lowest-id dispatchable node until the concurrency cap is hit or nothing
/// is dispatchable. `running_count()` counts only `Running` nodes, so a gating (`AwaitingHuman`) node
/// frees its slot for independent work.
fn try_fill(
    campaign: &mut Campaign,
    store: &mut dyn GraphStore,
    subscribers: &mut crate::event_log::EventSink,
    in_flight: &mut HashSet<String>,
    seams: &Seams,
) -> anyhow::Result<()> {
    if campaign.status != CampaignStatus::Running {
        return Ok(());
    }
    // (core#1435) A node whose tree an earlier life is still reaping waits, `Ready`, for the tree:
    // its launch would mint on the actor and wait there for the reap. It is dispatched by
    // `CampaignTick` once the tree is idle; the nodes after it are not held up.
    let mut deferred: BTreeSet<String> = BTreeSet::new();
    while campaign.running_count() < campaign.def.max_concurrency {
        let Some(node) = campaign
            .dispatchable()
            .into_iter()
            .find(|n| !deferred.contains(n))
        else {
            break;
        };
        if let Some((root, run_id)) = busy_tree_of(campaign, &node, &*store) {
            defer_until_tree_idle(seams.self_tx, &campaign.id, root, run_id);
            deferred.insert(node);
            continue;
        }
        dispatch(campaign, &node, store, subscribers, in_flight, seams)?;
    }
    Ok(())
}

/// (core#1435) The repository root and run id of node `node_id`'s tree when a FRESH launch of it
/// would wait on that tree: a reap or removal of an earlier life of the same run id (a relaunch
/// right after a cancel reuses the node's run ids) still holds it. A resume (`ReadyToResume`)
/// mints nothing, and a node with no repository has no tree.
fn busy_tree_of(
    campaign: &Campaign,
    node_id: &str,
    store: &dyn GraphRead,
) -> Option<(String, String)> {
    if campaign.status_of(node_id) != NodeStatus::Ready {
        return None;
    }
    let repo_id = campaign
        .def
        .nodes
        .iter()
        .find(|n| n.node_id == node_id)?
        .run_spec
        .repo_ref
        .clone()?;
    let root = crate::repo::get_repo(store, &repo_id)
        .ok()
        .flatten()?
        .root_path;
    let run_id = campaign.derive_run_id(node_id);
    crate::repo::tree_busy(&root, &run_id).then_some((root, run_id))
}

/// (core#1435) Wait, on a thread of its own, for `run_id`'s tree to be idle, then post
/// `CampaignTick` so the actor dispatches the node that waited for it. One waiter per tree.
fn defer_until_tree_idle(
    self_tx: &Sender<Command>,
    campaign_id: &str,
    root: String,
    run_id: String,
) {
    static WAITING: std::sync::Mutex<BTreeSet<String>> = std::sync::Mutex::new(BTreeSet::new());
    let key = format!("{root}\0{run_id}");
    if !WAITING
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(key.clone())
    {
        return;
    }
    eprintln!(
        "wicked-core: campaign {campaign_id}: run {run_id} waits for its tree's earlier reap to \
         end before it launches (core#1435)"
    );
    let (tx, campaign) = (self_tx.clone(), campaign_id.to_string());
    std::thread::spawn(move || {
        crate::repo::wait_tree_idle(&root, &run_id);
        WAITING
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&key);
        let _ = tx.send(Command::CampaignTick { campaign });
    });
}

/// (core#1435) `CampaignTick`: dispatch what a running campaign can dispatch now (a node that
/// waited for its tree). A campaign that is gone or not running is left alone.
pub(crate) fn tick(
    store: &mut dyn GraphStore,
    subscribers: &mut crate::event_log::EventSink,
    in_flight: &mut HashSet<String>,
    seams: &Seams,
    campaign_id: &str,
) -> anyhow::Result<()> {
    let Some(mut campaign) = get_campaign(&*store, campaign_id)? else {
        return Ok(());
    };
    if campaign.status != CampaignStatus::Running {
        return Ok(());
    }
    try_fill(&mut campaign, store, subscribers, in_flight, seams)?;
    finalize_if_done(&mut campaign, subscribers);
    persist(store, &mut campaign)?;
    Ok(())
}

/// The SOLE launcher and SOLE writer of `node_run_id` (DES §2.1, §4). Handles a fresh start (`Ready`
/// → `LaunchRun`) and a slot-gated resume of an approved HITL gate (`ReadyToResume` → `confirm_gate`).
/// Precondition: node status ∈ {`Ready`, `ReadyToResume`}.
fn dispatch(
    campaign: &mut Campaign,
    node_id: &str,
    store: &mut dyn GraphStore,
    subscribers: &mut crate::event_log::EventSink,
    in_flight: &mut HashSet<String>,
    seams: &Seams,
) -> anyhow::Result<()> {
    let was_ready = campaign.status_of(node_id) == NodeStatus::Ready;
    let run_id = campaign.derive_run_id(node_id); // §2.1 — the only id rule
    let spec = campaign
        .def
        .nodes
        .iter()
        .find(|n| n.node_id == node_id)
        .map(|n| n.run_spec.clone());
    let Some(spec) = spec else {
        anyhow::bail!("dispatch: unknown node {node_id}");
    };

    // A slot is not consent. A saved key with a null amendment means plain
    // approval. An absent key leaves the run and its gate exactly as found.
    if !was_ready {
        anyhow::ensure!(
            campaign.status_of(node_id) == NodeStatus::ReadyToResume
                && campaign.node_run_id.get(node_id) == Some(&run_id)
                && matches!(
                    campaign.pending_decision.get(node_id),
                    Some(HumanDecision::Approve { amend, .. })
                        if campaign.pending_decision_amend.get(node_id) == Some(amend)
                ),
            "campaign node {node_id} held: no saved approval for this run"
        );
    }

    // Write node_run_id + set Running + PERSIST as one atomic actor step BEFORE launching (§4).
    campaign
        .node_run_id
        .insert(node_id.to_string(), run_id.clone());
    campaign
        .node_status
        .insert(node_id.to_string(), NodeStatus::Running);
    persist(store, campaign)?;

    let launched = if was_ready {
        spec.to_launch_spec(run_id.clone(), seams.qe_host)
            .and_then(|ls| {
                crate::actor::launch_run_inner(
                    store,
                    subscribers,
                    seams.runner,
                    seams.self_tx,
                    in_flight,
                    ls,
                    seams.registry,
                    seams.lifecycle_maps,
                    &None,
                    seams.process_gen,
                    false,
                )
            })
            .map(|_| ())
    } else {
        // ReadyToResume: re-acquire the slot, then resume the paused Run via confirm_gate (§6.5).
        let decision = campaign
            .pending_decision
            .remove(node_id)
            .ok_or_else(|| anyhow::anyhow!("campaign node {node_id} held: approval disappeared"))?;
        persist(store, campaign)?;
        crate::actor::confirm_gate(
            store,
            subscribers,
            seams.runner,
            seams.self_tx,
            in_flight,
            &run_id,
            decision,
            seams.lifecycle_maps,
            &None,
            seams.process_gen,
            false,
        )
        .map(|_| ())
    };

    match launched {
        Ok(()) => {
            emit(
                subscribers,
                CoreEvent::CampaignNodeStarted {
                    campaign: campaign.id.clone(),
                    node: node_id.to_string(),
                    run_id,
                },
            );
            Ok(())
        }
        Err(e) => {
            // Launch/resume failed → the node is terminally Failed; reconcile like a run failure so
            // dependents are handled and the campaign can still finalize (never a stuck Running node).
            campaign
                .node_status
                .insert(node_id.to_string(), NodeStatus::Failed);
            persist(store, campaign)?;
            emit(
                subscribers,
                CoreEvent::CampaignNodeFailed {
                    campaign: campaign.id.clone(),
                    node: node_id.to_string(),
                },
            );
            emit(
                subscribers,
                CoreEvent::Error {
                    session: Some(run_id),
                    message: format!("campaign node {node_id} failed to launch: {e}"),
                },
            );
            apply_failure_policy(campaign, node_id, store, subscribers, in_flight, seams)?;
            Ok(())
        }
    }
}

/// Reconcile a per-Run terminal signal (DES §4 step 2): core's `SessionCompleted`/`SessionFailed`/
/// `RunCancelled` map onto a node outcome. Inverse-lookup the owning campaign+node by run id; a
/// bounded linear scan (an abandoned prior-attempt id maps to no node and is safely dropped).
pub(crate) fn on_run_finished(
    store: &mut dyn GraphStore,
    subscribers: &mut crate::event_log::EventSink,
    in_flight: &mut HashSet<String>,
    seams: &Seams,
    run_id: &str,
    outcome: NodeOutcome,
) -> anyhow::Result<()> {
    let Some((mut campaign, node_id)) = find_by_run(store, run_id)? else {
        return Ok(()); // not a campaign-owned run (or a stale prior-attempt id) → no-op
    };
    // Terminal-skip guard (§4 CRIT 3b): a late event after cancel/replacement is ignored (monotonic).
    if campaign.status_of(&node_id).is_terminal() {
        return Ok(());
    }
    reconcile_terminal(
        &mut campaign,
        &node_id,
        outcome,
        store,
        subscribers,
        in_flight,
        seams,
    )?;
    promote_ready(&mut campaign, subscribers);
    persist(store, &mut campaign)?;
    try_fill(&mut campaign, store, subscribers, in_flight, seams)?;
    finalize_if_done(&mut campaign, subscribers);
    persist(store, &mut campaign)?;
    Ok(())
}

/// Reconcile a node whose Reject could not terminate its run, on the in-memory campaign the caller
/// already holds (core#574).
///
/// Same body as [`on_run_finished`]'s tail, minus the store re-read: the caller is mid-`confirm_gate`
/// and owns the `Campaign`, so re-reading it would discard its own pending edits. It exists because
/// on both failing Reject arms the deferred `CampaignRunFinished` reconcile will NEVER arrive —
/// `cancel_run` does not re-notify an already-terminal run, and an unreachable run posts no outcome
/// at all. Without this the node sits `AwaitingHuman` forever: `on_node_awaiting` drops the run's
/// later gates (it only gates a `Running` node), so the run never finishes and `finalize_if_done`
/// early-returns on `any_waiting` for good.
fn reconcile_after_failed_reject(
    campaign: &mut Campaign,
    node_id: &str,
    outcome: NodeOutcome,
    store: &mut dyn GraphStore,
    subscribers: &mut crate::event_log::EventSink,
    in_flight: &mut HashSet<String>,
    seams: &Seams,
) -> anyhow::Result<()> {
    reconcile_terminal(
        campaign,
        node_id,
        outcome,
        store,
        subscribers,
        in_flight,
        seams,
    )?;
    promote_ready(campaign, subscribers);
    persist(store, campaign)?;
    try_fill(campaign, store, subscribers, in_flight, seams)?;
    finalize_if_done(campaign, subscribers);
    persist(store, campaign)?;
    Ok(())
}

/// Transition a node to its terminal status from a per-Run outcome, emit its event, and apply the
/// failure policy on a non-`Completed` outcome. Operates on the in-memory campaign (the caller drives
/// the follow-on `promote_ready`/`try_fill`/`finalize`) so BOTH the live reconcile ([`on_run_finished`])
/// and the crash-resume reconcile ([`resume`], for a node whose session was already terminal at crash)
/// share ONE code path — no fire-and-forget, no divergence. The terminal-skip guard makes it a no-op
/// on an already-terminal node (monotonic).
fn reconcile_terminal(
    campaign: &mut Campaign,
    node_id: &str,
    outcome: NodeOutcome,
    store: &mut dyn GraphStore,
    subscribers: &mut crate::event_log::EventSink,
    in_flight: &mut HashSet<String>,
    seams: &Seams,
) -> anyhow::Result<()> {
    if campaign.status_of(node_id).is_terminal() {
        return Ok(());
    }
    campaign
        .node_status
        .insert(node_id.to_string(), outcome.as_node_status());
    persist(store, campaign)?;
    match outcome {
        NodeOutcome::Completed => emit(
            subscribers,
            CoreEvent::CampaignNodeCompleted {
                campaign: campaign.id.clone(),
                node: node_id.to_string(),
            },
        ),
        NodeOutcome::Failed => emit(
            subscribers,
            CoreEvent::CampaignNodeFailed {
                campaign: campaign.id.clone(),
                node: node_id.to_string(),
            },
        ),
        // No per-node Cancelled event in the catalog — a cancellation is driven by the operator.
        NodeOutcome::Cancelled => {}
    }
    if outcome != NodeOutcome::Completed {
        apply_failure_policy(campaign, node_id, store, subscribers, in_flight, seams)?;
    }
    Ok(())
}

/// Handle core's normal-operation `AwaitingHuman` on a campaign node (DES §4 step 3, §6.5): a HITL
/// gate opened inside the node's Run. Set the node `AwaitingHuman` (FREES its slot), surface the
/// prompt, and `try_fill()` so independent work uses the freed slot.
pub(crate) fn on_node_awaiting(
    store: &mut dyn GraphStore,
    subscribers: &mut crate::event_log::EventSink,
    in_flight: &mut HashSet<String>,
    seams: &Seams,
    run_id: &str,
    prompt: String,
) -> anyhow::Result<()> {
    let Some((mut campaign, node_id)) = find_by_run(store, run_id)? else {
        return Ok(());
    };
    // Only a Running node gates (ignore a stale/duplicate signal on an already-terminal/awaiting node).
    if campaign.status_of(&node_id) != NodeStatus::Running {
        return Ok(());
    }
    campaign
        .node_status
        .insert(node_id.clone(), NodeStatus::AwaitingHuman);
    persist(store, &mut campaign)?;
    emit(
        subscribers,
        CoreEvent::CampaignNodeAwaitingHuman {
            campaign: campaign.id.clone(),
            node: node_id.clone(),
            run_id: run_id.to_string(),
            prompt,
        },
    );
    // (DES-L1 PR-1D, core#484) `denial_gate: auto_reject` — an UNATTENDED campaign answers the
    // engine's ESCALATION gate itself, so a denied node never parks the campaign forever. Keyed on
    // the DURABLE gate row (the run's open `interaction_requests` row — `gate_kind`), never on the
    // prompt's wording: only `escalation` (a denied unit) is auto-rejected; a def / run-level /
    // deliver gate the def or the launch asked for HOLDS for a human. The Reject rides the SAME
    // `actor::confirm_gate` arm the operator's Reject does (D-2: cancel); the node reconciles to
    // `Cancelled` through the deferred `RunCancelled` → `on_run_finished` exactly as a human reject
    // would, and dependents follow the `OnSuccess` edge rule (`dep_bad`).
    if campaign.def.denial_gate == DenialGatePolicy::AutoReject {
        let escalation = crate::interaction::list_interactions(
            store,
            Some(run_id),
            Some(crate::interaction::InteractionStatus::Open),
        )?
        .iter()
        .any(|r| r.gate_kind.as_deref() == Some("escalation"));
        if escalation {
            eprintln!(
                "wicked-core: campaign {} node {node_id}: denial_gate=auto_reject answers the \
                 escalation gate of run {run_id} with Reject (core#484)",
                campaign.id
            );
            if let Err(e) = crate::actor::confirm_gate(
                store,
                subscribers,
                seams.runner,
                seams.self_tx,
                in_flight,
                run_id,
                HumanDecision::Reject,
                seams.lifecycle_maps,
                &None,
                seams.process_gen,
                false,
            ) {
                eprintln!(
                    "wicked-core: campaign {} node {node_id}: auto_reject could not answer the \
                     gate of run {run_id}: {e} — the node HOLDS for a human",
                    campaign.id
                );
            }
        }
    }
    try_fill(&mut campaign, store, subscribers, in_flight, seams)?;
    finalize_if_done(&mut campaign, subscribers);
    persist(store, &mut campaign)?;
    Ok(())
}

/// Resolve a campaign gate (DES §4 step 4, §5.2). One surface for BOTH the per-node HITL gate
/// (`Approve`/`Reject` on an `AwaitingHuman` node) and the `HumanGateOnFailure` policy gate
/// (`Retry`/`Skip`/`Abort` on a queued `Failed` node).
pub(crate) fn confirm_gate(
    store: &mut dyn GraphStore,
    subscribers: &mut crate::event_log::EventSink,
    in_flight: &mut HashSet<String>,
    seams: &Seams,
    id: &str,
    node_id: &str,
    decision: CampaignGateDecision,
) -> anyhow::Result<CampaignStatus> {
    let mut campaign =
        get_campaign(store, id)?.ok_or_else(|| anyhow::anyhow!("campaign not found: {id}"))?;
    let status = campaign.status_of(node_id);

    match decision {
        // ── per-node HITL gate ──────────────────────────────────────────────────
        CampaignGateDecision::Approve { amend } => {
            if status != NodeStatus::AwaitingHuman {
                anyhow::bail!("node {node_id} is not awaiting a human gate (status {status:?})");
            }
            // Do NOT resume core yet: store the decision, go ReadyToResume, and re-enter the dispatch
            // queue — the node re-acquires a slot before resuming (keeps the cap a true bound, §6.5).
            campaign.pending_decision.insert(
                node_id.to_string(),
                HumanDecision::Approve {
                    amend,
                    amend_scope: Default::default(),
                },
            );
            campaign
                .node_status
                .insert(node_id.to_string(), NodeStatus::ReadyToResume);
            persist(store, &mut campaign)?;
            try_fill(&mut campaign, store, subscribers, in_flight, seams)?;
            finalize_if_done(&mut campaign, subscribers);
            persist(store, &mut campaign)?;
        }
        CampaignGateDecision::Reject => {
            if status != NodeStatus::AwaitingHuman {
                anyhow::bail!("node {node_id} is not awaiting a human gate (status {status:?})");
            }
            let run_id = campaign
                .node_run_id
                .get(node_id)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("node {node_id} has no live run"))?;
            // Reject terminates the Run immediately (no slot needed); the ensuing RunCancelled
            // reconciles the node via `on_run_finished` (deferred).
            //
            // core#574 — THE DENIAL TAKES EFFECT, OR IT SAYS WHY AND LEAVES NO STUCK NODE.
            //
            // `actor::confirm_gate` refuses unless `session.status == AwaitingHuman`, and the
            // campaign's `node_status` can disagree with the session's status: nothing reconciles
            // the node when the run leaves `AwaitingHuman` by a non-campaign route (the run-level
            // `Core::confirm_gate` answering the gate directly resumes the session to `Executing`
            // and leaves the node `AwaitingHuman`). The outer guard above then passes while the
            // inner one bails. Neither of the two obvious responses is acceptable:
            //
            //   * discarding the `Result` (`let _ =`) reports `Ok(<campaign status>)` while the run
            //     keeps executing and its child stays alive — the defect #574 was filed for;
            //   * propagating it with `?` reports the failure but performs NO reconciliation, so
            //     the node stays `AwaitingHuman` with nothing able to move it. The run's LATER
            //     gates are then dropped by `on_node_awaiting` (it only gates a `Running` node), so
            //     the run can park forever, never reach `on_run_finished`, and the campaign never
            //     finalizes. That is a wedge, not a fix.
            //
            // So: try the gate path FIRST — it records the human's answer on the durable prompt row
            // (`resolve_open_for_session(.., Answered, {"action":"reject"})`), which a bare cancel
            // would overwrite with `Cancelled` and lose. Its status guard bails BEFORE any mutation,
            // so a refusal leaves nothing half-applied and the fallback is safe. On refusal, do what
            // the operator actually asked for and what that arm does anyway: `cancel_run` the run
            // directly. It carries no gate precondition, kills the tool child group (core#500), and
            // its `notify_campaign` drives the same deferred `on_run_finished` reconcile.
            //
            // WHICH PATH IS DECIDED ON THE SESSION'S PRIOR STATUS, NOT ON `cancel_run`'s RETURN
            // (core#574 round 3). `cancel_run` answers `Ok(SessionStatus::Cancelled)` for BOTH
            // "I just cancelled a live run" AND "it was already `Cancelled`" — the terminal
            // early-return at `src/actor.rs:8297-8303` reports the status and, by design, does
            // "NOT re-emit a terminal event (or re-notify a campaign)". Those two cases need
            // OPPOSITE handling and the return value cannot tell them apart, so an
            // already-`Cancelled` run took the live-cancel arm: no reconcile, and an `Ok` that
            // claimed a denial which never happened. Reading the status first removes the
            // ambiguity at its source instead of trying to undo it afterwards.
            //
            // Every terminal prior status — and a missing session row — reconciles the node HERE
            // and then errors, because none of them will produce a fresh terminal event for this
            // reject to ride on. That is the same "never a stuck node" rule the resume/launch
            // failure arm applies in `dispatch`.
            if let Err(gate_err) = crate::actor::confirm_gate(
                store,
                subscribers,
                seams.runner,
                seams.self_tx,
                in_flight,
                &run_id,
                HumanDecision::Reject,
                seams.lifecycle_maps,
                &None,
                seams.process_gen,
                false,
            ) {
                // Drop the run from `in_flight` on EVERY path below, as `campaign::cancel` does:
                // whatever happened, this run is not advancing under campaign control any more.
                in_flight.remove(&run_id);
                // Exhaustive over `SessionStatus` ON PURPOSE (no `_` arm): a new variant must come
                // here and be classified as terminal or not, rather than defaulting into a branch.
                // `None` = no session row at all: the run can never post an outcome.
                let prior = get_session(store, &run_id)
                    .map_err(|e| {
                        anyhow::anyhow!(
                            "campaign {} node {node_id}: reject could not read run {run_id}: {e}",
                            campaign.id
                        )
                    })?
                    .map(|s| s.status);
                let terminal_outcome = match prior {
                    None => Some(NodeOutcome::Failed),
                    Some(SessionStatus::Completed) => Some(NodeOutcome::Completed),
                    Some(SessionStatus::Failed) => Some(NodeOutcome::Failed),
                    Some(SessionStatus::Cancelled) => Some(NodeOutcome::Cancelled),
                    Some(
                        SessionStatus::Planning
                        | SessionStatus::Distributing
                        | SessionStatus::Executing
                        | SessionStatus::AwaitingHuman,
                    ) => None,
                };
                if let Some(outcome) = terminal_outcome {
                    // Nothing further will move this node: reconcile it to the run's own outcome
                    // (or fail it, when there is no run to have an outcome) and say plainly that
                    // the denial could not take effect.
                    reconcile_after_failed_reject(
                        &mut campaign,
                        node_id,
                        outcome,
                        store,
                        subscribers,
                        in_flight,
                        seams,
                    )?;
                    match prior {
                        Some(st) => anyhow::bail!(
                            "campaign {} node {node_id}: run {run_id} was already {st:?} — the \
                             reject could not take effect; the node is reconciled to {:?} \
                             ({gate_err})",
                            campaign.id,
                            outcome.as_node_status()
                        ),
                        None => anyhow::bail!(
                            "campaign {} node {node_id}: run {run_id} has no session row — it can \
                             never post an outcome; the node is reconciled Failed ({gate_err})",
                            campaign.id
                        ),
                    }
                }
                // The run is LIVE, so the denial can land. `cancel_run` carries no gate
                // precondition, kills the tool child group (core#500), and its `notify_campaign`
                // queues the same deferred `on_run_finished` node reconcile the gate path relies
                // on. Its return status is not re-examined: the actor is the single writer, so
                // nothing could have moved this run between the read above and this call.
                crate::actor::cancel_run(
                    store,
                    subscribers,
                    seams.runner,
                    seams.self_tx,
                    &run_id,
                    seams.lifecycle_maps,
                )
                .map_err(|cancel_err| {
                    anyhow::anyhow!(
                        "campaign {} node {node_id}: reject could not cancel run {run_id}: \
                         {cancel_err} (gate path: {gate_err})",
                        campaign.id
                    )
                })
                .or_else(|e| {
                    // The cancel itself failed on a live run (a store write). Reconcile the node
                    // rather than leaving it awaiting a human, then surface the cause.
                    reconcile_after_failed_reject(
                        &mut campaign,
                        node_id,
                        NodeOutcome::Failed,
                        store,
                        subscribers,
                        in_flight,
                        seams,
                    )?;
                    Err(e.context("the node is reconciled Failed"))
                })?;
                eprintln!(
                    "wicked-core: campaign {} node {node_id}: run {run_id} was not parked at a \
                     gate ({gate_err}) — cancelled it directly so the reject takes effect \
                     (core#574)",
                    campaign.id
                );
            }
        }
        // ── HumanGateOnFailure policy gate ──────────────────────────────────────
        CampaignGateDecision::Retry => {
            require_failure_gate(&campaign, node_id)?;
            // Bump the attempt + set Ready; `dispatch()` derives the fresh run id from the bumped
            // attempt (§2.1). Retry never touches node_run_id or calls LaunchRun itself.
            *campaign
                .node_attempt
                .entry(node_id.to_string())
                .or_insert(0) += 1;
            campaign
                .node_status
                .insert(node_id.to_string(), NodeStatus::Ready);
            campaign.pending_failure_gates.retain(|n| n != node_id);
            if campaign.pending_failure_gates.is_empty() {
                campaign.status = CampaignStatus::Running;
            }
            persist(store, &mut campaign)?;
            try_fill(&mut campaign, store, subscribers, in_flight, seams)?;
            finalize_if_done(&mut campaign, subscribers);
            persist(store, &mut campaign)?;
        }
        CampaignGateDecision::Skip => {
            require_failure_gate(&campaign, node_id)?;
            // Treat the node as terminally failed → apply continue-independent blocking.
            campaign
                .node_status
                .insert(node_id.to_string(), NodeStatus::Failed);
            campaign.pending_failure_gates.retain(|n| n != node_id);
            apply_blocking(&mut campaign, subscribers);
            if campaign.pending_failure_gates.is_empty() {
                campaign.status = CampaignStatus::Running;
            }
            persist(store, &mut campaign)?;
            promote_ready(&mut campaign, subscribers);
            try_fill(&mut campaign, store, subscribers, in_flight, seams)?;
            finalize_if_done(&mut campaign, subscribers);
            persist(store, &mut campaign)?;
        }
        CampaignGateDecision::Abort => {
            require_failure_gate(&campaign, node_id)?;
            campaign.pending_failure_gates.retain(|n| n != node_id);
            campaign.status = CampaignStatus::Running; // so fail-fast can cancel + finalize
            fail_fast(&mut campaign, node_id, store, subscribers, in_flight, seams)?;
            finalize_if_done(&mut campaign, subscribers);
            persist(store, &mut campaign)?;
        }
    }
    Ok(campaign.status)
}

/// `PauseCampaign` (DES §4 step 6): stop dispatching new nodes; in-flight continue cooperatively.
pub(crate) fn pause(
    store: &mut dyn GraphStore,
    subscribers: &mut crate::event_log::EventSink,
    id: &str,
) -> anyhow::Result<CampaignStatus> {
    let mut campaign =
        get_campaign(store, id)?.ok_or_else(|| anyhow::anyhow!("campaign not found: {id}"))?;
    if campaign.status == CampaignStatus::Running {
        campaign.status = CampaignStatus::Paused;
        persist(store, &mut campaign)?;
        emit(
            subscribers,
            CoreEvent::CampaignPaused {
                campaign: id.to_string(),
            },
        );
    }
    Ok(campaign.status)
}

/// `CancelCampaign` (DES §4 step 5): set `Cancelled` FIRST (so any in-flight `RunFinished` hits the
/// terminal-skip guard and `try_fill`'s status guard), `CancelRun` every live node, mark the rest
/// `Cancelled`.
pub(crate) fn cancel(
    store: &mut dyn GraphStore,
    subscribers: &mut crate::event_log::EventSink,
    in_flight: &mut HashSet<String>,
    seams: &Seams,
    id: &str,
) -> anyhow::Result<CampaignStatus> {
    let mut campaign =
        get_campaign(store, id)?.ok_or_else(|| anyhow::anyhow!("campaign not found: {id}"))?;
    if matches!(
        campaign.status,
        CampaignStatus::Completed | CampaignStatus::Failed | CampaignStatus::Cancelled
    ) {
        return Ok(campaign.status);
    }
    campaign.status = CampaignStatus::Cancelled;
    persist(store, &mut campaign)?;

    let live: Vec<String> = campaign
        .node_status
        .iter()
        .filter(|(_, s)| {
            matches!(
                s,
                NodeStatus::Running | NodeStatus::AwaitingHuman | NodeStatus::ReadyToResume
            )
        })
        .filter_map(|(n, _)| campaign.node_run_id.get(n).cloned())
        .collect();
    let non_terminal: Vec<String> = campaign
        .node_status
        .iter()
        .filter(|(_, s)| !s.is_terminal())
        .map(|(n, _)| n.clone())
        .collect();
    for n in &non_terminal {
        campaign
            .node_status
            .insert(n.clone(), NodeStatus::Cancelled);
    }
    persist(store, &mut campaign)?;
    for rid in &live {
        let _ = crate::actor::cancel_run(
            store,
            subscribers,
            seams.runner,
            seams.self_tx,
            rid,
            seams.lifecycle_maps,
        );
        in_flight.remove(rid);
    }
    emit(
        subscribers,
        CoreEvent::CampaignCancelled {
            campaign: id.to_string(),
        },
    );
    Ok(CampaignStatus::Cancelled)
}

/// `ResumeCampaign` / crash-resume (DES §6): reload from the store (authoritative statuses), re-derive
/// the ready set, re-attach any mid-run node, and fill. Never re-runs a terminal node; never
/// duplicates (the run id is derived, and `dispatch()` is the sole writer of `node_run_id`).
pub(crate) fn resume(
    store: &mut dyn GraphStore,
    subscribers: &mut crate::event_log::EventSink,
    in_flight: &mut HashSet<String>,
    seams: &Seams,
    id: &str,
) -> anyhow::Result<CampaignStatus> {
    let mut campaign =
        get_campaign(store, id)?.ok_or_else(|| anyhow::anyhow!("campaign not found: {id}"))?;
    if matches!(
        campaign.status,
        CampaignStatus::Completed | CampaignStatus::Failed | CampaignStatus::Cancelled
    ) {
        return Ok(campaign.status);
    }
    // A Paused campaign (operator pause, or human-gate-on-failure with no outstanding gate) resumes to
    // Running; a crashed Running campaign stays Running.
    if campaign.status == CampaignStatus::Paused && campaign.pending_failure_gates.is_empty() {
        campaign.status = CampaignStatus::Running;
    }

    // Re-derive each node that was `Running` at crash from its ACTUAL persisted session status —
    // never fire-and-forget (that stranded a node whose session finished, or was never written,
    // during a crash window `on_run_finished`'s deferred reconcile never got to). DES §6 / §2.1
    // "launch-or-resume by id": branch on the truth in the store.
    let running: Vec<(String, String)> = campaign
        .node_status
        .iter()
        .filter(|(_, s)| **s == NodeStatus::Running)
        .filter_map(|(n, _)| campaign.node_run_id.get(n).map(|r| (n.clone(), r.clone())))
        .collect();
    persist(store, &mut campaign)?;
    for (node, run_id) in &running {
        match get_session(store, run_id)? {
            // The Run already reached a terminal state, but the campaign never got the deferred
            // reconcile (crash between the terminal session write and the CampaignRunFinished command,
            // or between the two on the same store). Reconcile it now so the node transitions terminal,
            // dependents promote, and any failure policy applies — instead of a permanently-Running node
            // that blocks finalize and never clears its OnSuccess dependents.
            Some(session)
                if matches!(
                    session.status,
                    SessionStatus::Completed | SessionStatus::Failed | SessionStatus::Cancelled
                ) =>
            {
                let outcome = match session.status {
                    SessionStatus::Completed => NodeOutcome::Completed,
                    SessionStatus::Failed => NodeOutcome::Failed,
                    _ => NodeOutcome::Cancelled,
                };
                reconcile_terminal(
                    &mut campaign,
                    node,
                    outcome,
                    store,
                    subscribers,
                    in_flight,
                    seams,
                )?;
            }
            // No session exists in core: the crash hit BEFORE `plan_and_distribute` wrote it (e.g. the
            // multi-second worktree-create window for a repo-backed node). RunNotFound → launch FRESH
            // under the SAME derived run id (DES §2.1/§6). `launch_run_inner`'s clobber guard is safe
            // here precisely because no session exists.
            None => {
                let spec = campaign
                    .def
                    .nodes
                    .iter()
                    .find(|n| &n.node_id == node)
                    .map(|n| n.run_spec.clone());
                let launched = match spec {
                    Some(spec) => spec
                        .to_launch_spec(run_id.clone(), seams.qe_host)
                        .and_then(|ls| {
                            crate::actor::launch_run_inner(
                                store,
                                subscribers,
                                seams.runner,
                                seams.self_tx,
                                in_flight,
                                ls,
                                seams.registry,
                                seams.lifecycle_maps,
                                &None,
                                seams.process_gen,
                                false,
                            )
                        })
                        .map(|_| ()),
                    None => Err(anyhow::anyhow!("resume: unknown node {node}")),
                };
                if let Err(e) = launched {
                    // A fresh launch that fails reconciles the node as Failed (never left Running).
                    emit(
                        subscribers,
                        CoreEvent::Error {
                            session: Some(run_id.clone()),
                            message: format!(
                                "campaign node {node} failed to relaunch on resume: {e}"
                            ),
                        },
                    );
                    reconcile_terminal(
                        &mut campaign,
                        node,
                        NodeOutcome::Failed,
                        store,
                        subscribers,
                        in_flight,
                        seams,
                    )?;
                }
            }
            // Mid-flight: the session exists and is non-terminal. Re-attach — core's completion
            // sentinel decides re-run vs apply-result. Surface (do NOT swallow) a genuine failure so a
            // broken run reconciles as Failed rather than stranding the node `Running`.
            Some(_) => {
                if let Err(e) = crate::actor::resume_run_inner(
                    store,
                    subscribers,
                    seams.runner,
                    seams.self_tx,
                    in_flight,
                    run_id,
                    seams.lifecycle_maps,
                    &None,
                    seams.process_gen,
                    false,
                ) {
                    emit(
                        subscribers,
                        CoreEvent::Error {
                            session: Some(run_id.clone()),
                            message: format!("campaign node {node} failed to resume: {e}"),
                        },
                    );
                    reconcile_terminal(
                        &mut campaign,
                        node,
                        NodeOutcome::Failed,
                        store,
                        subscribers,
                        in_flight,
                        seams,
                    )?;
                }
            }
        }
    }

    // R2 — symmetric to the `Running` re-derivation above, for a node persisted `AwaitingHuman` or
    // `ReadyToResume` whose Run's session is ALREADY terminal. The per-node HITL gate `Reject` branch
    // (and any fail/cancel that races a gate) writes the session terminal — `cancel_run` persists
    // `Cancelled` — and defers the node reconcile to `CampaignRunFinished`. A crash in between leaves
    // `session=terminal, node=AwaitingHuman/ReadyToResume`, which the `Running`-only re-derivation
    // never revisits: the node stays wedged and `finalize_if_done`'s `any_waiting` check blocks the
    // campaign forever. Reconcile it from session truth (one `reconcile_terminal` code path). A node
    // whose session is still NON-terminal is legitimately paused for a human — leave it untouched (do
    // NOT reconcile, do NOT resume its Run): the normal AwaitingHuman wait path must survive a crash.
    let gated: Vec<(String, String)> = campaign
        .node_status
        .iter()
        .filter(|(_, s)| matches!(s, NodeStatus::AwaitingHuman | NodeStatus::ReadyToResume))
        .filter_map(|(n, _)| campaign.node_run_id.get(n).map(|r| (n.clone(), r.clone())))
        .collect();
    for (node, run_id) in &gated {
        if let Some(session) = get_session(store, run_id)? {
            let outcome = match session.status {
                SessionStatus::Completed => Some(NodeOutcome::Completed),
                SessionStatus::Failed => Some(NodeOutcome::Failed),
                SessionStatus::Cancelled => Some(NodeOutcome::Cancelled),
                // Still paused in core (AwaitingHuman) or otherwise non-terminal — a genuine human
                // wait. Leave the node exactly as persisted; try_fill will resume an approved
                // ReadyToResume node below just as it would on a clean resume.
                _ => None,
            };
            if let Some(outcome) = outcome {
                reconcile_terminal(
                    &mut campaign,
                    node,
                    outcome,
                    store,
                    subscribers,
                    in_flight,
                    seams,
                )?;
            }
        }
    }

    promote_ready(&mut campaign, subscribers);
    persist(store, &mut campaign)?;
    try_fill(&mut campaign, store, subscribers, in_flight, seams)?;
    finalize_if_done(&mut campaign, subscribers);
    persist(store, &mut campaign)?;
    Ok(campaign.status)
}

/// Apply the campaign's `FailurePolicy` to a node that ended `Failed`/`Cancelled` (DES §5.2).
fn apply_failure_policy(
    campaign: &mut Campaign,
    failed_node: &str,
    store: &mut dyn GraphStore,
    subscribers: &mut crate::event_log::EventSink,
    in_flight: &mut HashSet<String>,
    seams: &Seams,
) -> anyhow::Result<()> {
    match campaign.def.policy {
        FailurePolicy::FailFast => {
            fail_fast(campaign, failed_node, store, subscribers, in_flight, seams)?;
        }
        FailurePolicy::ContinueIndependent => {
            apply_blocking(campaign, subscribers);
        }
        FailurePolicy::HumanGateOnFailure => {
            // Enqueue this failure (ordered by node_id); a later failure on an already-Paused campaign
            // appends rather than being lost or overwriting (§5.2 SIG-4b).
            if !campaign
                .pending_failure_gates
                .iter()
                .any(|n| n == failed_node)
            {
                campaign.pending_failure_gates.push(failed_node.to_string());
                campaign.pending_failure_gates.sort();
            }
            if campaign.status == CampaignStatus::Running {
                campaign.status = CampaignStatus::Paused;
                emit(
                    subscribers,
                    CoreEvent::CampaignPaused {
                        campaign: campaign.id.clone(),
                    },
                );
            }
        }
    }
    Ok(())
}

/// Fail-fast (DES §5.2): cancel every live node's Run (`Running`/`AwaitingHuman`/`ReadyToResume` — a
/// `ReadyToResume` node's Run is paused at an open gate and must be cancelled too, matching
/// `CancelCampaign`, else it lingers as a zombie), mark all non-terminal `Cancelled`, trip the
/// fail-fast flag so `finalize()` lands on `Failed`.
fn fail_fast(
    campaign: &mut Campaign,
    _failed_node: &str,
    store: &mut dyn GraphStore,
    subscribers: &mut crate::event_log::EventSink,
    in_flight: &mut HashSet<String>,
    seams: &Seams,
) -> anyhow::Result<()> {
    campaign.fail_fast_tripped = true;
    let live: Vec<String> = campaign
        .node_status
        .iter()
        .filter(|(_, s)| {
            matches!(
                s,
                NodeStatus::Running | NodeStatus::AwaitingHuman | NodeStatus::ReadyToResume
            )
        })
        .filter_map(|(n, _)| campaign.node_run_id.get(n).cloned())
        .collect();
    let non_terminal: Vec<String> = campaign
        .node_status
        .iter()
        .filter(|(_, s)| !s.is_terminal())
        .map(|(n, _)| n.clone())
        .collect();
    for n in &non_terminal {
        campaign
            .node_status
            .insert(n.clone(), NodeStatus::Cancelled);
    }
    persist(store, campaign)?;
    for rid in &live {
        let _ = crate::actor::cancel_run(
            store,
            subscribers,
            seams.runner,
            seams.self_tx,
            rid,
            seams.lifecycle_maps,
        );
        in_flight.remove(rid);
    }
    Ok(())
}

/// Recompute `blocked_by_failure` and mark newly-blocked nodes `Blocked` (emit `CampaignNodeBlocked`).
fn apply_blocking(campaign: &mut Campaign, subscribers: &mut crate::event_log::EventSink) {
    let blocked = blocked_by_failure(
        &campaign.def.nodes,
        &campaign.def.edges,
        &campaign.node_status,
    );
    for node in blocked {
        if campaign.status_of(&node) != NodeStatus::Blocked {
            campaign
                .node_status
                .insert(node.clone(), NodeStatus::Blocked);
            emit(
                subscribers,
                CoreEvent::CampaignNodeBlocked {
                    campaign: campaign.id.clone(),
                    node,
                },
            );
        }
    }
}

/// Finalize the campaign when no further progress is possible (DES §4 step 2): no `Running`, no
/// `AwaitingHuman`/`ReadyToResume`, and nothing dispatchable. `Completed` if all nodes `Completed`;
/// `Failed` if fail-fast tripped; else `PartiallyCompleted` (some blocked/failed under
/// continue-independent). No-op while Paused/terminal (guarded on `Running`).
fn finalize_if_done(campaign: &mut Campaign, subscribers: &mut crate::event_log::EventSink) {
    if campaign.status != CampaignStatus::Running {
        return;
    }
    let any_running = campaign
        .node_status
        .values()
        .any(|s| *s == NodeStatus::Running);
    let any_waiting = campaign
        .node_status
        .values()
        .any(|s| matches!(s, NodeStatus::AwaitingHuman | NodeStatus::ReadyToResume));
    if any_running || any_waiting || !campaign.dispatchable().is_empty() {
        return;
    }
    let all_completed = campaign
        .node_status
        .values()
        .all(|s| *s == NodeStatus::Completed);
    if all_completed {
        campaign.status = CampaignStatus::Completed;
        emit(
            subscribers,
            CoreEvent::CampaignCompleted {
                campaign: campaign.id.clone(),
            },
        );
    } else if campaign.fail_fast_tripped {
        campaign.status = CampaignStatus::Failed;
        emit(
            subscribers,
            CoreEvent::CampaignFailed {
                campaign: campaign.id.clone(),
            },
        );
    } else {
        campaign.status = CampaignStatus::PartiallyCompleted;
        emit(
            subscribers,
            CoreEvent::CampaignCompleted {
                campaign: campaign.id.clone(),
            },
        );
    }
}

/// Inverse-lookup the non-terminal campaign + node that owns `run_id` (bounded linear scan, §4 step 2).
fn find_by_run(store: &dyn GraphStore, run_id: &str) -> anyhow::Result<Option<(Campaign, String)>> {
    for campaign in all_campaigns(store)? {
        if matches!(
            campaign.status,
            CampaignStatus::Completed | CampaignStatus::Failed | CampaignStatus::Cancelled
        ) {
            continue;
        }
        if let Some((node, _)) = campaign
            .node_run_id
            .iter()
            .find(|(_, rid)| rid.as_str() == run_id)
        {
            let node = node.clone();
            return Ok(Some((campaign, node)));
        }
    }
    Ok(None)
}

/// Guard: the node must have an outstanding `HumanGateOnFailure` decision.
fn require_failure_gate(campaign: &Campaign, node_id: &str) -> anyhow::Result<()> {
    if !campaign.pending_failure_gates.iter().any(|n| n == node_id) {
        anyhow::bail!("node {node_id} has no pending failure gate");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// core#1435: relaunching a campaign while an earlier life's reap still holds a node's tree
    /// does not wait on the actor. The node stays `Ready` (nothing launched, nothing minted) and the
    /// campaign is not finalized; once the tree is idle a waiter posts `CampaignTick`, and the tick
    /// dispatches the node. On main the launch minted on the actor and waited for the hold (here
    /// released after 10 s), so the node was no longer `Ready` when the launch returned.
    #[test]
    fn a_campaign_relaunch_does_not_wait_on_a_node_trees_reap() {
        use std::sync::mpsc::channel;
        use std::time::Duration;
        use wicked_apps_core::{open_store, HardenedCommand};

        let root = std::env::temp_dir().join(format!(
            "wicked-campaign-busy-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .hardened()
                .args(args)
                .current_dir(&root)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?} failed");
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@example.invalid"]);
        git(&["config", "user.name", "wicked-test"]);
        git(&["config", "commit.gpgsign", "false"]);
        std::fs::write(root.join("README.md"), "base\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "base"]);

        let mut store = open_store(Some(":memory:")).unwrap();
        let entry = crate::repo::register_repo(
            &mut store,
            crate::repo::RepoSpec {
                name: "campaign-busy".into(),
                root_path: root.to_string_lossy().into_owned(),
                registered_at: 0,
                git_url: None,
                repo_key: None,
            },
        )
        .unwrap();
        let mut n1 = node("n1");
        n1.run_spec.repo_ref = Some(entry.id.clone());
        let def = CampaignDef {
            id: "busy".into(),
            name: "busy tree".into(),
            nodes: vec![n1],
            edges: vec![],
            policy: FailurePolicy::FailFast,
            max_concurrency: 1,
            denial_gate: Default::default(),
        };
        let run_id = "busy:n1:a0".to_string();

        // An earlier life's reap holds the node's tree, on a thread of its own (as the reap does).
        let (held_tx, held_rx) = channel::<()>();
        let (release_tx, release_rx) = channel::<()>();
        let holder = {
            let (r, id) = (entry.root_path.clone(), run_id.clone());
            std::thread::spawn(move || {
                let _held = crate::repo::hold_tree_for_test(&r, &id);
                held_tx.send(()).unwrap();
                let _ = release_rx.recv_timeout(Duration::from_secs(10));
            })
        };
        held_rx.recv().unwrap();

        let (tx, rx) = channel::<Command>();
        let runner: Arc<dyn StepRunner> = Arc::new(crate::workflow::StubStepRunner);
        let registry = crate::workflow::WorkflowRegistry::default();
        let lifecycle_maps = None;
        let seams = Seams {
            runner: &runner,
            self_tx: &tx,
            registry: &registry,
            process_gen: uuid::Uuid::new_v4(),
            lifecycle_maps: &lifecycle_maps,
            qe_host: &Default::default(),
        };
        let mut subs = crate::event_log::EventSink::default();
        let mut in_flight: HashSet<String> = HashSet::new();
        launch(&mut store, &mut subs, &mut in_flight, &seams, def).unwrap();
        let c = get_campaign(&store, "busy").unwrap().unwrap();
        assert_eq!(
            c.status_of("n1"),
            NodeStatus::Ready,
            "the node waits for its tree instead of launching into it"
        );
        assert_eq!(c.status, CampaignStatus::Running, "not finalized meanwhile");
        assert!(
            crate::domain::get_session(&store, &run_id)
                .unwrap()
                .is_none(),
            "nothing was launched"
        );

        release_tx.send(()).unwrap();
        holder.join().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match rx.recv_timeout(left) {
                Ok(Command::CampaignTick { campaign }) => {
                    assert_eq!(campaign, "busy");
                    break;
                }
                Ok(_) => continue,
                Err(e) => panic!("the idle tree posts CampaignTick: {e}"),
            }
        }
        tick(&mut store, &mut subs, &mut in_flight, &seams, "busy").unwrap();
        let c = get_campaign(&store, "busy").unwrap().unwrap();
        assert_ne!(
            c.status_of("n1"),
            NodeStatus::Ready,
            "the tick dispatched the node once its tree was idle"
        );
        assert_eq!(c.node_run_id.get("n1"), Some(&run_id));
        let _ = crate::repo::reap_worktree_if_clean(&entry.root_path, &run_id);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn node(id: &str) -> CampaignNode {
        CampaignNode {
            node_id: id.to_string(),
            run_spec: RunSpec {
                review: Default::default(),
                problem: format!("do {id}"),
                clis: vec![],
                entity_mode: EntityMode::Shared,
                human_confirm: HumanConfirm::None,
                repo_ref: None,
                workflow_id: None,
                skip_qe_acceptance_reason: None,
                force_qe_acceptance: false,
                project_id: None,
            },
        }
    }

    /// A node filed in a project launches filed; one without a project stays unfiled, and a def
    /// saved before the field loads as one without.
    #[test]
    fn a_nodes_project_reaches_its_launch_and_old_defs_load_without_one() {
        let mut filed = node("n1").run_spec;
        filed.project_id = Some("proj-a".into());
        let host = crate::assurance::HostQeAcceptance::default();
        let spec = filed.to_launch_spec("c:n1:a0".into(), &host).unwrap();
        assert_eq!(spec.project_id.as_deref(), Some("proj-a"));
        assert_eq!(
            serde_json::to_value(&filed).unwrap()["project_id"],
            "proj-a"
        );

        let old = serde_json::to_value(node("n1").run_spec).unwrap();
        assert!(
            old.get("project_id").is_none(),
            "absent stays absent on the wire"
        );
        let loaded: RunSpec = serde_json::from_value(old).unwrap();
        let spec = loaded.to_launch_spec("c:n1:a0".into(), &host).unwrap();
        assert_eq!(spec.project_id, None);
    }

    fn edge(from: &str, to: &str, condition: EdgeCondition) -> CampaignEdge {
        CampaignEdge {
            from: from.to_string(),
            to: to.to_string(),
            condition,
        }
    }

    fn status_map(pairs: &[(&str, NodeStatus)]) -> BTreeMap<String, NodeStatus> {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    fn diamond() -> (Vec<CampaignNode>, Vec<CampaignEdge>) {
        let nodes = vec![node("A"), node("B"), node("C"), node("D")];
        let edges = vec![
            edge("A", "B", EdgeCondition::OnSuccess),
            edge("A", "C", EdgeCondition::OnSuccess),
            edge("B", "D", EdgeCondition::OnSuccess),
            edge("C", "D", EdgeCondition::OnSuccess),
        ];
        (nodes, edges)
    }

    // ── SC-C1 — diamond ready-set semantics: D waits for BOTH B and C ──
    #[test]
    fn ready_set_diamond_gates_join_on_all_in_edges() {
        let (nodes, edges) = diamond();

        // Only A (in-degree 0) is ready at the start.
        let s = status_map(&[
            ("A", NodeStatus::Pending),
            ("B", NodeStatus::Pending),
            ("C", NodeStatus::Pending),
            ("D", NodeStatus::Pending),
        ]);
        assert_eq!(
            ready_set(&nodes, &edges, &s),
            BTreeSet::from(["A".to_string()])
        );

        // A completed → B and C become ready; D still waits (neither dep done).
        let s = status_map(&[
            ("A", NodeStatus::Completed),
            ("B", NodeStatus::Pending),
            ("C", NodeStatus::Pending),
            ("D", NodeStatus::Pending),
        ]);
        assert_eq!(
            ready_set(&nodes, &edges, &s),
            BTreeSet::from(["B".to_string(), "C".to_string()])
        );

        // Only B completed → D still NOT ready (C outstanding).
        let s = status_map(&[
            ("A", NodeStatus::Completed),
            ("B", NodeStatus::Completed),
            ("C", NodeStatus::Running),
            ("D", NodeStatus::Pending),
        ]);
        assert_eq!(ready_set(&nodes, &edges, &s), BTreeSet::new());

        // Both B and C completed → D ready.
        let s = status_map(&[
            ("A", NodeStatus::Completed),
            ("B", NodeStatus::Completed),
            ("C", NodeStatus::Completed),
            ("D", NodeStatus::Pending),
        ]);
        assert_eq!(
            ready_set(&nodes, &edges, &s),
            BTreeSet::from(["D".to_string()])
        );
    }

    // ── SC-C9 — the ready-set decision is deterministic over 100 runs ──
    #[test]
    fn ready_set_is_deterministic_over_100_runs() {
        let (nodes, edges) = diamond();
        let s = status_map(&[
            ("A", NodeStatus::Completed),
            ("B", NodeStatus::Pending),
            ("C", NodeStatus::Pending),
            ("D", NodeStatus::Pending),
        ]);
        let first = ready_set(&nodes, &edges, &s);
        for _ in 0..100 {
            assert_eq!(ready_set(&nodes, &edges, &s), first);
        }
        // Ordered by node_id (BTreeSet) — the dispatch order is stable.
        let ordered: Vec<String> = first.into_iter().collect();
        assert_eq!(ordered, vec!["B".to_string(), "C".to_string()]);
    }

    // ── SC-C5 (logic) — blocked_by_failure transitively blocks OnSuccess dependents only ──
    #[test]
    fn blocked_by_failure_is_transitive_over_on_success_edges() {
        // X -> Y -> Z (OnSuccess), plus an independent W. X fails.
        let nodes = vec![node("X"), node("Y"), node("Z"), node("W")];
        let edges = vec![
            edge("X", "Y", EdgeCondition::OnSuccess),
            edge("Y", "Z", EdgeCondition::OnSuccess),
        ];
        let s = status_map(&[
            ("X", NodeStatus::Failed),
            ("Y", NodeStatus::Pending),
            ("Z", NodeStatus::Pending),
            ("W", NodeStatus::Pending),
        ]);
        assert_eq!(
            blocked_by_failure(&nodes, &edges, &s),
            BTreeSet::from(["Y".to_string(), "Z".to_string()]),
            "the failure of X transitively blocks Y then Z; independent W is untouched"
        );
    }

    #[test]
    fn on_terminal_dependents_are_not_blocked_by_a_failure() {
        // cleanup C runs on X's terminal outcome even when X fails.
        let nodes = vec![node("X"), node("C")];
        let edges = vec![edge("X", "C", EdgeCondition::OnTerminal)];
        let s = status_map(&[("X", NodeStatus::Failed), ("C", NodeStatus::Pending)]);
        assert!(
            blocked_by_failure(&nodes, &edges, &s).is_empty(),
            "an OnTerminal dependent is a cleanup path — never blocked"
        );
        // ...and it becomes ready (X's terminal outcome satisfies the OnTerminal edge).
        assert_eq!(
            ready_set(&nodes, &edges, &s),
            BTreeSet::from(["C".to_string()])
        );
    }

    // ── mixed-edge truth table (DES §5.1) ──
    #[test]
    fn mixed_edge_truth_table() {
        // N has OnSuccess(X) + OnTerminal(Y).
        let nodes = vec![node("X"), node("Y"), node("N")];
        let edges = vec![
            edge("X", "N", EdgeCondition::OnSuccess),
            edge("Y", "N", EdgeCondition::OnTerminal),
        ];

        // Row 1: X Completed, Y Failed → Ready (both satisfied).
        let s = status_map(&[
            ("X", NodeStatus::Completed),
            ("Y", NodeStatus::Failed),
            ("N", NodeStatus::Pending),
        ]);
        assert_eq!(
            ready_set(&nodes, &edges, &s),
            BTreeSet::from(["N".to_string()])
        );
        assert!(blocked_by_failure(&nodes, &edges, &s).is_empty());

        // Row 2: X Failed, Y Completed → Blocked (an OnSuccess dep failed), NOT ready.
        let s = status_map(&[
            ("X", NodeStatus::Failed),
            ("Y", NodeStatus::Completed),
            ("N", NodeStatus::Pending),
        ]);
        assert_eq!(ready_set(&nodes, &edges, &s), BTreeSet::new());
        assert_eq!(
            blocked_by_failure(&nodes, &edges, &s),
            BTreeSet::from(["N".to_string()])
        );

        // Row 3: all OnTerminal, dep Failed → Ready (cleanup/report path).
        let edges2 = vec![edge("X", "N", EdgeCondition::OnTerminal)];
        let nodes2 = vec![node("X"), node("N")];
        let s = status_map(&[("X", NodeStatus::Failed), ("N", NodeStatus::Pending)]);
        assert_eq!(
            ready_set(&nodes2, &edges2, &s),
            BTreeSet::from(["N".to_string()])
        );
    }

    // ── SC-C7 — cycle rejected; + empty / duplicate-edge / dangling-edge validation ──
    #[test]
    fn validate_rejects_cycle_empty_and_duplicate_edges() {
        // Valid: single node, no edges.
        let ok = CampaignDef {
            id: "c".into(),
            name: "".into(),
            nodes: vec![node("A")],
            edges: vec![],
            policy: FailurePolicy::ContinueIndependent,
            max_concurrency: 1,
            denial_gate: Default::default(),
        };
        assert!(validate(&ok).is_ok());

        // Cycle A -> B -> A.
        let cyclic = CampaignDef {
            edges: vec![
                edge("A", "B", EdgeCondition::OnSuccess),
                edge("B", "A", EdgeCondition::OnSuccess),
            ],
            nodes: vec![node("A"), node("B")],
            ..ok.clone()
        };
        assert!(validate(&cyclic).unwrap_err().contains("cycle"));

        // Empty campaign.
        let empty = CampaignDef {
            nodes: vec![],
            edges: vec![],
            ..ok.clone()
        };
        assert!(validate(&empty).is_err());

        // Duplicate (from,to) edge.
        let dup = CampaignDef {
            nodes: vec![node("A"), node("B")],
            edges: vec![
                edge("A", "B", EdgeCondition::OnSuccess),
                edge("A", "B", EdgeCondition::OnTerminal),
            ],
            ..ok.clone()
        };
        assert!(validate(&dup).unwrap_err().contains("duplicate edge"));

        // Edge to a nonexistent node.
        let dangling = CampaignDef {
            nodes: vec![node("A")],
            edges: vec![edge("A", "ghost", EdgeCondition::OnSuccess)],
            ..ok.clone()
        };
        assert!(validate(&dangling).unwrap_err().contains("nonexistent"));

        // Duplicate node id.
        let dupnode = CampaignDef {
            nodes: vec![node("A"), node("A")],
            edges: vec![],
            ..ok.clone()
        };
        assert!(validate(&dupnode).unwrap_err().contains("duplicate node"));
    }

    #[test]
    fn campaign_round_trips_through_a_node() {
        let def = CampaignDef {
            id: "camp1".into(),
            name: "demo".into(),
            nodes: vec![node("A"), node("B")],
            edges: vec![edge("A", "B", EdgeCondition::OnSuccess)],
            policy: FailurePolicy::ContinueIndependent,
            max_concurrency: 2,
            denial_gate: Default::default(),
        };
        let mut c = Campaign::new(def);
        c.node_status.insert("A".into(), NodeStatus::Completed);
        c.node_run_id.insert("A".into(), "camp1:A:a0".into());
        c.pending_decision.insert(
            "B".into(),
            HumanDecision::Approve {
                amend: Some("go".into()),
                amend_scope: Default::default(),
            },
        );
        c.sync_pending();

        let back = Campaign::from_node(&c.to_node()).expect("from_node");
        assert_eq!(back.id, "camp1");
        // (DES-L1 PR-1D) The escalation-gate policy round-trips and defaults to `hold`.
        assert_eq!(back.def.denial_gate, DenialGatePolicy::Hold);
        assert_eq!(back.status_of("A"), NodeStatus::Completed);
        assert_eq!(back.node_run_id.get("A").unwrap(), "camp1:A:a0");
        // pending_decision rehydrated from its persisted amend shape.
        assert!(matches!(
            back.pending_decision.get("B"),
            Some(HumanDecision::Approve { amend, .. }) if amend.as_deref() == Some("go")
        ));
        assert_eq!(back.def.nodes.len(), 2);
        assert_eq!(back.def.max_concurrency, 2);
    }

    // ── SC-C10 — workflow_id passthrough: RunSpec with workflow_id → LaunchSpec.workflow set ──
    #[test]
    fn run_spec_to_launch_spec_passes_workflow_id_through() {
        let spec_with = RunSpec {
            review: Default::default(),
            problem: "implement feature X".into(),
            clis: vec![],
            entity_mode: EntityMode::Shared,
            human_confirm: HumanConfirm::None,
            repo_ref: None,
            workflow_id: Some("feature".into()),
            skip_qe_acceptance_reason: None,
            force_qe_acceptance: false,
            project_id: None,
        };
        let ls = spec_with
            .to_launch_spec("run-abc".into(), &Default::default())
            .unwrap();
        assert_eq!(
            ls.workflow,
            Some("feature".into()),
            "workflow_id should be propagated to LaunchSpec.workflow"
        );
        assert_eq!(ls.session_id, "run-abc");

        let spec_without = RunSpec {
            review: Default::default(),
            problem: "do something".into(),
            clis: vec![],
            entity_mode: EntityMode::Shared,
            human_confirm: HumanConfirm::None,
            repo_ref: None,
            workflow_id: None,
            skip_qe_acceptance_reason: None,
            force_qe_acceptance: false,
            project_id: None,
        };
        let ls_none = spec_without
            .to_launch_spec("run-xyz".into(), &Default::default())
            .unwrap();
        assert_eq!(
            ls_none.workflow, None,
            "absent workflow_id should yield LaunchSpec.workflow = None"
        );
    }

    #[test]
    fn running_count_counts_only_running_nodes() {
        let def = CampaignDef {
            id: "c".into(),
            name: "".into(),
            nodes: vec![node("A"), node("B"), node("C"), node("D")],
            edges: vec![],
            policy: FailurePolicy::default(),
            max_concurrency: 4,
            denial_gate: Default::default(),
        };
        let mut c = Campaign::new(def);
        c.node_status.insert("A".into(), NodeStatus::Running);
        c.node_status.insert("B".into(), NodeStatus::AwaitingHuman);
        c.node_status.insert("C".into(), NodeStatus::ReadyToResume);
        c.node_status.insert("D".into(), NodeStatus::Running);
        assert_eq!(
            c.running_count(),
            2,
            "only Running consumes a slot; AwaitingHuman + ReadyToResume do not"
        );
    }

    /// DES-L1 PR-1D (core#484): `denial_gate` is additive — absent ⇒ `hold` (today), `auto_reject`
    /// parses, the tokens are snake_case on the wire like `policy`, anything else is refused.
    #[test]
    fn denial_gate_defaults_to_hold_and_parses_auto_reject() {
        let base = serde_json::json!({ "id": "c", "nodes": [], "max_concurrency": 1 });
        let def: CampaignDef = serde_json::from_value(base.clone()).unwrap();
        assert_eq!(def.denial_gate, DenialGatePolicy::Hold);
        let mut auto = base;
        auto["denial_gate"] = serde_json::json!("auto_reject");
        let def: CampaignDef = serde_json::from_value(auto).unwrap();
        assert_eq!(def.denial_gate, DenialGatePolicy::AutoReject);
        assert_eq!(
            serde_json::to_value(&def).unwrap()["denial_gate"],
            "auto_reject"
        );
        assert_eq!(DenialGatePolicy::Hold.as_wire(), "hold");
        assert!(serde_json::from_value::<CampaignDef>(serde_json::json!({
            "id": "c", "nodes": [], "max_concurrency": 1, "denial_gate": "cancel_everything"
        }))
        .is_err());
    }

    // ── core#500: the REJECT path must hand `cancel_run` the lifecycle maps ────────────────────

    /// WIRING-CONTRACT test (core#500), deliberately white-box — read the scope note before
    /// treating this as kill coverage.
    ///
    /// WHAT THIS PINS: that `campaign::confirm_gate`'s `CampaignGateDecision::Reject` arm passes
    /// `seams.lifecycle_maps` — not `&None` — into `actor::confirm_gate` → `cancel_run`. With
    /// `&None`, `cancel_run` takes the `None` branch: no `tombstone_run`, no `advance_launch_seq`,
    /// an empty `pgroups_to_kill`, and `kill_pgroup_graceful` is never called. This test fails
    /// (count 0, process group still alive) against that shape and passes against the wired one.
    ///
    /// WHAT THIS IS NOT: end-to-end kill coverage for the reject path. There is no integration
    /// test of that, and this is not a substitute for one — do not delete it as "redundant".
    ///
    /// WHY THE REGISTRY IS SEEDED DIRECTLY: the engine can never hold a live tool child at a
    /// human gate, so a run cannot be driven into this state from the public API.
    /// `actor::confirm_gate` refuses unless `session.status == AwaitingHuman`, and `run_tool_cmd`
    /// calls `on_done(pid)` UNCONDITIONALLY after the wait — on success, failure and kill alike —
    /// so a tool unit that has ended has already deregistered its pgid. Gates fire either before a
    /// unit dispatches or after one ends, which makes "at a gate" and "a tool child is registered"
    /// mutually exclusive states. Seeding `register_tool_child` is therefore the only way to
    /// observe what the reject path does with a registered group; it stands in for the child, and
    /// the process group killed here is real.
    #[cfg(unix)]
    #[test]
    fn campaign_reject_hands_cancel_run_the_lifecycle_maps_so_a_registered_group_is_killed() {
        use crate::domain::{put_node, AgentSession, SessionStatus, WorkUnit};
        use crate::workflow::{StepInput, StepOutput, StepRunner, StepStatus};
        use std::os::unix::process::CommandExt;
        use std::sync::mpsc::channel;
        use std::sync::{Arc, Mutex};
        use wicked_apps_core::HardenedCommand;
        use wicked_apps_core::{open_store, ToNode};

        struct NoopRunner;
        impl StepRunner for NoopRunner {
            fn run_unit(&self, i: &StepInput) -> StepOutput {
                StepOutput {
                    run_id: i.run_id.clone(),
                    unit_ix: i.unit_ix,
                    attempt: i.attempt,
                    output: "unused".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }

        fn alive(pid: i32) -> bool {
            unsafe { libc::kill(pid, 0) == 0 }
        }

        let cid = "reject-wiring";
        let node_id = "n1";
        let run_id = format!("{cid}:{node_id}:a0");
        let mut store = open_store(Some(":memory:")).unwrap();

        // A REAL process group that outlives the test unless something kills it: `process_group(0)`
        // makes the child its own group leader, so its pid IS its pgid — the same shape
        // `register_tool_child` receives from a live tool unit.
        // spawn-audit: hardened — a stand-in for a tool child; it must inherit no engine state.
        let mut cmd = std::process::Command::new("sh");
        cmd.hardened();
        let mut child = cmd
            .arg("-c")
            .arg("sleep 300")
            .process_group(0)
            .spawn()
            .expect("spawn the stand-in tool child");
        let pgid = child.id();
        let pid = pgid as i32;
        assert!(alive(pid), "the stand-in group must be alive before reject");

        // REAP CONCURRENTLY — this mirrors production and the test is wrong without it. In the
        // engine the background tool thread owns the `Child` and `wait()`s it, so a killed group
        // disappears promptly. With no reaper the killed child lingers as a ZOMBIE, `killpg(pgid,
        // 0)` keeps SUCCEEDING (a zombie is still a process group member), and
        // `kill_pgroup_graceful` — which returns true only on CONFIRMED death — reports false, so
        // `toolChildrenKilled` is 0 even though the wiring is correct. That is a property of the
        // harness, not of the code under test; it showed up as a Linux CI failure while macOS
        // happened to pass.
        let (dead_tx, dead_rx) = channel::<()>();
        let reaper = std::thread::spawn(move || {
            let _ = child.wait();
            let _ = dead_tx.send(());
        });
        assert!(
            dead_rx
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "the stand-in group must still be RUNNING before reject"
        );

        // The run is parked at a human gate — the ONLY state the Reject arm accepts.
        let session = AgentSession {
            tests_only_run: false,
            intent_amendments: Vec::new(),
            id: run_id.clone(),
            workflow_id: "wf-reject".into(),
            problem: "p".into(),
            entity_mode: EntityMode::Shared,
            collection_scope: None,
            clis: vec![],
            status: SessionStatus::AwaitingHuman,
            human_confirm: HumanConfirm::All,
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
        };
        put_node(&mut store, session.to_node()).unwrap();
        put_node(
            &mut store,
            WorkUnit::pending(format!("{run_id}:u1"), &run_id, 1, "the gated unit").to_node(),
        )
        .unwrap();

        let def = CampaignDef {
            id: cid.into(),
            name: "reject wiring".into(),
            nodes: vec![node(node_id)],
            edges: vec![],
            policy: FailurePolicy::FailFast,
            max_concurrency: 1,
            denial_gate: Default::default(),
        };
        let mut campaign = Campaign {
            id: cid.into(),
            def_id: cid.into(),
            status: CampaignStatus::Running,
            def,
            node_status: status_map(&[(node_id, NodeStatus::AwaitingHuman)]),
            node_run_id: [(node_id.to_string(), run_id.clone())]
                .into_iter()
                .collect(),
            node_attempt: [(node_id.to_string(), 0u32)].into_iter().collect(),
            pending_decision: BTreeMap::new(),
            pending_decision_amend: BTreeMap::new(),
            pending_failure_gates: Vec::new(),
            fail_fast_tripped: false,
        };
        persist(&mut store, &mut campaign).unwrap();

        // The registered tool-child group — what `cancel_run` reads through `lifecycle_maps`.
        let maps = Arc::new(Mutex::new(crate::acp_runner::ElicitationMaps::new()));
        assert!(
            maps.lock()
                .unwrap()
                .register_tool_child(&run_id, pgid)
                .is_empty(),
            "the first registration for a run has no co-resident attempt (core#577)"
        );
        let lifecycle_maps = Some(maps.clone());

        let (tx, _rx) = channel::<Command>();
        let runner: Arc<dyn StepRunner> = Arc::new(NoopRunner);
        let registry = crate::workflow::WorkflowRegistry::default();
        let seams = Seams {
            runner: &runner,
            self_tx: &tx,
            registry: &registry,
            process_gen: uuid::Uuid::new_v4(),
            lifecycle_maps: &lifecycle_maps,
            qe_host: &Default::default(),
        };

        let (ev_tx, ev_rx) = channel::<CoreEvent>();
        let mut subscribers = crate::event_log::EventSink::default();
        subscribers.push(ev_tx);
        let mut in_flight: HashSet<String> = HashSet::new();

        confirm_gate(
            &mut store,
            &mut subscribers,
            &mut in_flight,
            &seams,
            cid,
            node_id,
            CampaignGateDecision::Reject,
        )
        .expect("the reject is accepted on an AwaitingHuman node");

        let events: Vec<CoreEvent> = ev_rx.try_iter().collect();
        let killed = events
            .iter()
            .find_map(|e| match e {
                CoreEvent::RunCancelled {
                    session,
                    tool_children_killed,
                    ..
                } if session.as_str() == run_id => Some(*tool_children_killed),
                _ => None,
            })
            .unwrap_or_else(|| {
                panic!("reject must emit RunCancelled for {run_id}; got {events:?}")
            });
        assert!(
            killed >= 1,
            "toolChildrenKilled must be >= 1: the reject path must pass seams.lifecycle_maps into \
             cancel_run so the registered group is killed. 0 means the call site passes &None and \
             cancel_run took the None branch (core#500 on the reject path); got {events:?}"
        );

        // The kill is REAL, not just a counter: the reaper only reports once `wait()` returns, and
        // `kill(pid, 0)` cannot distinguish a zombie from a live process, so the reaper is the
        // honest witness that the group actually died.
        assert!(
            dead_rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .is_ok(),
            "the registered process group {pid} is still RUNNING after the reject — cancel_run \
             never reached it"
        );
        reaper.join().expect("reaper thread");
        // The same call must invalidate the launch identity, the other half the `None` branch skips.
        assert!(
            maps.lock().unwrap().is_run_cancelled(&run_id),
            "reject must tombstone the run so the tool thread's stop() observes `cancelled`"
        );
    }

    // ── core#574: a Reject either TAKES EFFECT, or it says why and leaves no stuck node ─────────

    struct RejectHarness {
        store: wicked_apps_core::SqliteStore,
        ev_rx: std::sync::mpsc::Receiver<CoreEvent>,
        cmd_rx: std::sync::mpsc::Receiver<Command>,
        run_id: String,
    }

    /// Seed a campaign whose single node is `AwaitingHuman` while its SESSION is in `session`
    /// (`None` = no session row at all). That pair is the whole subject of core#574: the campaign's
    /// `node_status` and the session's status are two records, and nothing reconciles the node when
    /// the run leaves `AwaitingHuman` by a non-campaign route — answering the run-level gate
    /// directly (`Core::confirm_gate(run_id, Approve)`) resumes the session to `Executing` and
    /// leaves the node `AwaitingHuman`, which is exactly what the issue observed against a live
    /// engine. The terminal variants are the same drift one actor turn later: the run finished and
    /// its `CampaignRunFinished` is still queued behind the operator's `ConfirmCampaignGate` on the
    /// single-writer actor thread.
    fn seed_reject_case(cid: &str, session: Option<SessionStatus>) -> RejectHarness {
        use crate::domain::{put_node, AgentSession, WorkUnit};
        use wicked_apps_core::{open_store, ToNode};

        let node_id = "n1";
        let run_id = format!("{cid}:{node_id}:a0");
        let mut store = open_store(Some(":memory:")).unwrap();
        if let Some(status) = session {
            let session = AgentSession {
                tests_only_run: false,
                intent_amendments: Vec::new(),
                id: run_id.clone(),
                workflow_id: format!("wf-{cid}"),
                problem: "p".into(),
                entity_mode: EntityMode::Shared,
                collection_scope: None,
                clis: vec![],
                status,
                human_confirm: HumanConfirm::All,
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
            };
            put_node(&mut store, session.to_node()).unwrap();
            put_node(
                &mut store,
                WorkUnit::pending(format!("{run_id}:u1"), &run_id, 1, "the unit").to_node(),
            )
            .unwrap();
        }
        let def = CampaignDef {
            id: cid.into(),
            name: cid.into(),
            nodes: vec![node(node_id)],
            edges: vec![],
            policy: FailurePolicy::FailFast,
            max_concurrency: 1,
            denial_gate: Default::default(),
        };
        let mut campaign = Campaign {
            id: cid.into(),
            def_id: cid.into(),
            status: CampaignStatus::Running,
            def,
            node_status: status_map(&[(node_id, NodeStatus::AwaitingHuman)]),
            node_run_id: [(node_id.to_string(), run_id.clone())]
                .into_iter()
                .collect(),
            node_attempt: [(node_id.to_string(), 0u32)].into_iter().collect(),
            pending_decision: BTreeMap::new(),
            pending_decision_amend: BTreeMap::new(),
            pending_failure_gates: Vec::new(),
            fail_fast_tripped: false,
        };
        persist(&mut store, &mut campaign).unwrap();
        let (_ev_tx, ev_rx) = std::sync::mpsc::channel::<CoreEvent>();
        let (_cmd_tx, cmd_rx) = std::sync::mpsc::channel::<Command>();
        RejectHarness {
            store,
            ev_rx,
            cmd_rx,
            run_id,
        }
    }

    #[test]
    fn missing_campaign_approval_holds_before_claiming_a_slot() {
        use std::sync::mpsc::channel;
        let cid = "queued-resume";
        let mut h = seed_reject_case(cid, Some(SessionStatus::AwaitingHuman));
        let mut c = get_campaign(&h.store, cid).unwrap().unwrap();
        c.node_status.insert("n1".into(), NodeStatus::ReadyToResume);
        persist(&mut h.store, &mut c).unwrap();
        let (tx, commands) = channel();
        let runner: Arc<dyn StepRunner> = Arc::new(crate::workflow::StubStepRunner);
        let seams = Seams {
            runner: &runner,
            self_tx: &tx,
            registry: &Default::default(),
            process_gen: uuid::Uuid::nil(),
            lifecycle_maps: &None,
            qe_host: &Default::default(),
        };
        let mut subs = crate::event_log::EventSink::default();
        let (out, events) = channel();
        subs.push(out);
        let mut live = HashSet::new();
        for wrong_run in [false, true] {
            if wrong_run {
                c.pending_decision.insert(
                    "n1".into(),
                    HumanDecision::Approve {
                        amend: None,
                        amend_scope: Default::default(),
                    },
                );
                c.node_attempt.insert("n1".into(), 1);
                persist(&mut h.store, &mut c).unwrap();
            }
            let before = c.to_node().metadata;
            let err = tick(&mut h.store, &mut subs, &mut live, &seams, cid).unwrap_err();
            assert!(err.to_string().contains("no saved approval"));
            let after = get_campaign(&h.store, cid).unwrap().unwrap();
            assert_eq!(after.to_node().metadata, before);
            assert_eq!(after.running_count(), 0);
            let run = get_session(&h.store, &h.run_id).unwrap().unwrap();
            assert_eq!(run.status, SessionStatus::AwaitingHuman);
            assert!(live.is_empty());
            assert!(events.try_recv().is_err() && commands.try_recv().is_err());
        }
    }

    #[test]
    fn saved_plain_approval_is_distinct_from_no_campaign_answer() {
        let h = seed_reject_case("plain-resume", Some(SessionStatus::AwaitingHuman));
        let mut c = get_campaign(&h.store, "plain-resume").unwrap().unwrap();
        c.node_status.insert("n1".into(), NodeStatus::ReadyToResume);
        c.pending_decision_amend.insert("n1".into(), None);
        let restored = Campaign::from_node(&c.to_node()).unwrap();
        assert!(matches!(
            restored.pending_decision.get("n1"),
            Some(HumanDecision::Approve { amend: None, .. })
        ));
    }

    /// Drive `confirm_gate(Reject)` against a seeded case, returning the result plus what reached
    /// the wire and the actor's own command channel.
    fn reject(
        h: &mut RejectHarness,
        cid: &str,
    ) -> (
        anyhow::Result<CampaignStatus>,
        Vec<CoreEvent>,
        Vec<String>,
        NodeStatus,
        Option<SessionStatus>,
    ) {
        use crate::workflow::{StepInput, StepOutput, StepRunner, StepStatus};
        use std::sync::mpsc::channel;
        use std::sync::Arc;

        struct NoopRunner;
        impl StepRunner for NoopRunner {
            fn run_unit(&self, i: &StepInput) -> StepOutput {
                StepOutput {
                    run_id: i.run_id.clone(),
                    unit_ix: i.unit_ix,
                    attempt: i.attempt,
                    output: "unused".into(),
                    status: StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }

        let (tx, cmd_rx) = channel::<Command>();
        let (ev_tx, ev_rx) = channel::<CoreEvent>();
        h.cmd_rx = cmd_rx;
        h.ev_rx = ev_rx;
        let runner: Arc<dyn StepRunner> = Arc::new(NoopRunner);
        let registry = crate::workflow::WorkflowRegistry::default();
        let lifecycle_maps = None;
        let seams = Seams {
            runner: &runner,
            self_tx: &tx,
            registry: &registry,
            process_gen: uuid::Uuid::new_v4(),
            lifecycle_maps: &lifecycle_maps,
            qe_host: &Default::default(),
        };
        let mut subscribers = crate::event_log::EventSink::default();
        subscribers.push(ev_tx);
        let mut in_flight: HashSet<String> = HashSet::new();
        in_flight.insert(h.run_id.clone());

        let res = confirm_gate(
            &mut h.store,
            &mut subscribers,
            &mut in_flight,
            &seams,
            cid,
            "n1",
            CampaignGateDecision::Reject,
        );
        let events: Vec<CoreEvent> = h.ev_rx.try_iter().collect();
        let cmds: Vec<String> = h
            .cmd_rx
            .try_iter()
            .filter_map(|c| match c {
                Command::CampaignRunFinished { run_id, outcome } => {
                    Some(format!("{run_id}:{outcome:?}"))
                }
                _ => None,
            })
            .collect();
        let node_status = get_campaign(&h.store, cid)
            .unwrap()
            .unwrap()
            .status_of("n1");
        let sess = get_session(&h.store, &h.run_id).unwrap().map(|s| s.status);
        (res, events, cmds, node_status, sess)
    }

    /// core#574 (the defect, and the review of the first fix): when the session has drifted out of
    /// `AwaitingHuman`, the operator's Reject must actually TERMINATE THE RUN.
    ///
    /// The first fix propagated `actor::confirm_gate`'s refusal with `?`. That reported the failure
    /// honestly but reconciled nothing, so the node sat `AwaitingHuman` while the run kept
    /// executing — and `on_node_awaiting` drops that run's later gates (it only gates a `Running`
    /// node), so the run could park forever and the campaign never finalize. Swallowing and wedging
    /// are both wrong; the denial has to land. `cancel_run` carries no gate precondition, so the
    /// fallback cancels the run directly.
    #[test]
    fn campaign_reject_cancels_a_run_that_drifted_out_of_awaiting_human() {
        let cid = "reject-drift";
        let mut h = seed_reject_case(cid, Some(SessionStatus::Executing));
        let (res, events, cmds, node_status, sess) = reject(&mut h, cid);

        res.expect("the reject must succeed — the run is live and cancellable");
        assert_eq!(
            sess,
            Some(SessionStatus::Cancelled),
            "THE DENIAL MUST TAKE EFFECT: the run is still {sess:?}. Reporting the gate path's \
             refusal (with `?`) or swallowing it (with `let _ =`) both leave the run executing."
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                CoreEvent::RunCancelled { session, .. } if session.as_str() == h.run_id
            )),
            "runCancelled must reach the wire: {events:?}"
        );
        // The node reconcile is DEFERRED by design (`cancel_run` → `notify_campaign`), exactly as
        // on the ordinary gate path. What must be true here is that the reconcile is GUARANTEED —
        // i.e. the command is queued — not that it has already been applied.
        assert!(
            cmds.contains(&format!("{}:Cancelled", h.run_id)),
            "CampaignRunFinished must be queued so the node cannot stay AwaitingHuman; got {cmds:?}"
        );
        assert_eq!(
            node_status,
            NodeStatus::AwaitingHuman,
            "reconcile is deferred"
        );
    }

    /// core#574 — the run was ALREADY terminal, so the denial cannot take effect. It must then say
    /// so AND leave the node reconciled: `cancel_run` returns early on a terminal run
    /// (`src/actor.rs:8297-8303` — "do NOT re-emit a terminal event (or re-notify a campaign)"), so
    /// the reject path cannot assume anything else will move this node.
    ///
    /// PARAMETERISED OVER ALL THREE TERMINAL STATUSES. `Completed` and `Failed` are not
    /// representative: `cancel_run` reports an already-`Cancelled` run with the SAME
    /// `Ok(SessionStatus::Cancelled)` it returns after actually cancelling a live one, so a single
    /// `Completed` case passes while `Cancelled` takes the live-cancel arm, reconciles nothing, and
    /// reports success the reject never achieved.
    ///
    /// Reachable on the single-writer actor thread: the run reached its terminal status and queued
    /// `CampaignRunFinished`, and the operator's `ConfirmCampaignGate` is processed first.
    #[test]
    fn campaign_reject_on_an_already_terminal_run_reconciles_the_node_and_says_so() {
        for (session_status, expected_node) in [
            (SessionStatus::Completed, NodeStatus::Completed),
            (SessionStatus::Failed, NodeStatus::Failed),
            (SessionStatus::Cancelled, NodeStatus::Cancelled),
        ] {
            let cid = &format!("reject-terminal-{session_status:?}");
            let mut h = seed_reject_case(cid, Some(session_status));
            let (res, _events, _cmds, node_status, sess) = reject(&mut h, cid);

            let err = format!(
                "{:#}",
                res.expect_err(&format!(
                    "a denial that cannot land must not report Ok (run was already \
                     {session_status:?}); node is {node_status:?}"
                ))
            );
            // The wedge first: this is the load-bearing assertion.
            assert_eq!(
                node_status, expected_node,
                "THE NODE MUST NOT BE LEFT AWAITING A HUMAN when the run was already \
                 {session_status:?}: `cancel_run` returns early on a terminal run and does not \
                 re-notify the campaign, so this path cannot rely on a deferred reconcile that \
                 may never come. Reported error was: {err}"
            );
            assert!(
                err.contains(&h.run_id) && err.contains("already"),
                "the error must name the run and that it was already terminal; got: {err}"
            );
            assert_eq!(
                sess,
                Some(session_status),
                "a terminal run is not rewritten by a late denial"
            );
        }
    }

    /// core#574 — the run is unreachable (no session row), so it can never post a terminal outcome.
    /// Fail the node like a launch failure rather than leaving it awaiting a human forever.
    ///
    /// SCOPE: this pair is constructed directly in the store. I did not establish that the engine
    /// produces it; it is the defensive arm of the `match`, and it is here so the arm has a witness
    /// rather than being asserted by comment alone.
    #[test]
    fn campaign_reject_with_an_unreachable_run_fails_the_node_instead_of_wedging() {
        let cid = "reject-missing";
        let mut h = seed_reject_case(cid, None);
        let (res, _events, _cmds, node_status, _sess) = reject(&mut h, cid);

        let err = format!(
            "{:#}",
            res.expect_err("an unreachable run must not report Ok")
        );
        assert!(
            err.contains(&h.run_id),
            "the error must name the run it could not cancel; got: {err}"
        );
        assert_eq!(
            node_status,
            NodeStatus::Failed,
            "an unreachable run can never post an outcome, so the node must be failed here or it \
             sits AwaitingHuman forever"
        );
    }
}
