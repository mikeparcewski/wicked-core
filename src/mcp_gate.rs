//! MCP CALL GOVERNANCE — one evaluation per brokered MCP call, on the same steering engine the
//! tool gate uses (DES-MCP-TOOLS-001 §3-§4, slice S1).
//!
//! # Where this sits
//!
//! A worker reaches an MCP tool through crew's broker (the garden shim, `wicked-garden run mcp call`,
//! on all six seats). The broker holds the upstream connection and its secret; before it invokes
//! anything it asks core, through the `evaluateMcpCall` binding, whether THIS unit may make THIS
//! call. [`evaluate_mcp_call`] answers, records the answer as a claim in the unit's decisions log,
//! and refuses when it cannot record (D-3, fail closed).
//!
//! # The decision
//!
//! 1. **D-5 `engine:mcp-unregistered`**: a server or tool the broker's registry does not hold,
//!    or holds disabled or removed, is denied.
//! 2. **D-1 `engine:mcp-phase-role`**: a unit whose write posture is read-only, or whose phase plays
//!    evaluator, never calls a `write` or `destructive` tool — on every seat, in every mode. The
//!    posture is [`WritePosture::of`], the same derivation every carrier reads.
//! 3. **Policy**: `select_any` over the unit's phase tokens plus the MCP subject tokens
//!    ([`subject_tokens`]: `mcp`, `mcp:<server>`, `mcp:<server>/<tool>`, and the run's mode
//!    `mcp-mode:<ask|balanced|autonomous>`), then `decide` — deny dominates. An
//!    `allow_with_conditions` carrying [`APPROVAL_OBLIGATION`] is an **ask**: the call waits for the
//!    operator. The shipped posture rules live in the `mcp-defaults` policy pack
//!    (`governance/packs/mcp-defaults/`), seeded into the store at boot by [`seed_mcp_defaults`]:
//!    ask mode asks for every write; balanced runs reads and asks for a write until the tool is
//!    approved; autonomous runs both.
//! 4. **D-6 `engine:mcp-first-use`**: unless a policy denied, the first use of a server (or of a
//!    tool whose schema changed) asks in every mode. The approvals ledger is the `MCP-FIRST-USE`
//!    rule's `excludes`, read whether that rule is active or retired.
//!
//! D-4 (a tool with no annotations is `write`) is [`classify`]. D-2 (secrets stay in the broker)
//! and the call record are crew's; this module never sees a secret.
//!
//! # Denied means blocked and disclosed, not failed
//!
//! Every deny is recorded under the ADVISORY claim class [`crate::gate_hook::MCP_DENY_PREFIX`] with
//! [`MCP_EVALUATOR`]: the call never ran, the seat is handed the reason and the remedy, and the
//! unit continues (operator decision 2, 2026-09-28). The fold discloses it as
//! `workerToolCallDenied`. What stays fatal is an unrecordable call: [`evaluate_mcp_call`] returns
//! [`McpCallError::GuardError`] and the broker refuses it.
//!
//! # The capability token
//!
//! A worker holds `WICKED_MCP_TOKEN`, never a secret. The token is minted by the carrier that spawns
//! the worker process ([`McpToken::mint`]) and is BOUND to the unit currently running on that
//! process for exactly the unit's lifetime ([`McpToken::bind`] returns a guard). The wrapped carrier
//! spawns one process per unit; the ACP carrier reuses a process across the units of one run on one
//! seat, so its token outlives a unit but resolves to nothing between turns. The registry is
//! process-global: crew hosts core in-process, so the carriers and the binding share it. The token
//! holds no grant list; policy decides.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use wicked_apps_core::{open_store_ro, synthetic_symbol, ConformanceClaim, Decision, GraphRead};

use crate::domain::HumanConfirm;
use crate::workflow::PhaseRole;
use crate::write_posture::WritePosture;

mod output;
pub use output::evaluate_mcp_output_json;

/// The evaluator identity every MCP claim carries. The fold keys the advisory class on it together
/// with the claim-id prefix, so no other recorder's deny can pass as an MCP one.
pub(crate) const MCP_EVALUATOR: &str = "wicked-governance-mcp";

/// D-1: a read-only or evaluator unit called a write-class tool.
pub(crate) const RULE_PHASE_ROLE: &str = "engine:mcp-phase-role";

/// D-5: the server or tool is not registered, or is disabled or removed.
pub(crate) const RULE_UNREGISTERED: &str = "engine:mcp-unregistered";

/// First use of a server (or of a tool whose schema changed) waits for the operator, in every mode.
pub(crate) const RULE_FIRST_USE: &str = "engine:mcp-first-use";

/// (core#2189) An engine judge's recall channel ([`arm_judge_recall_channel`]) called a tool through
/// the broker. Its token reaches crew's estate relay and nothing else.
pub(crate) const RULE_RECALL_ONLY: &str = "engine:mcp-recall-only";

/// D-7 (DES-APPS-001 §5.2, K0; narrowed by DES-KNOWLEDGE-DATA-001 §9.3): a unit of an Apps run
/// (`apps-turn`, `apps-publish`) — builder, reviewer, QE executor, QE reviewer, or the check Tool's
/// token — calls and lists NO `write` or `destructive` tool (an action), registered or not, in any
/// mode, judged from the tool's class ([`classify`]). A `read` tool goes on to the gates every unit
/// passes. Whether a read may return rows, and which sources a unit may see, is crew's data gate
/// (its per-source switches, which the engine cannot read): crew hands every live-source tool to
/// the engine as `read`, and decides rows and visibility itself.
///
/// The class is only as good as its inputs, which is the D-4 contract every unit already relies
/// on: a tool with no hints is `write`, `readOnlyHint` comes from the operator's preview of the
/// server, and `class_override` is set only by the operator (crew's registry, fenced from workers).
/// Nothing a worker sends moves it.
pub(crate) const RULE_APPS_NO_SOURCE_TOOL: &str = crate::apps::RULE_NO_SOURCE_TOOL;

/// The pack rule that is the first-use APPROVALS LEDGER: its `excludes` lists the approved
/// `mcp:<server>` (or `mcp:<server>/<tool>`) tokens, edited through crew's audited rule upsert. The
/// engine reads the list whether the rule is active or retired, so retiring it never lifts the ask,
/// and a store without it approves nothing (fail closed).
pub(crate) const FIRST_USE_LEDGER: &str = "MCP-FIRST-USE";

/// The obligation that turns an `allow_with_conditions` into an ASK: the call waits for the
/// operator. No new effect: "ask" lives inside the existing decision vocabulary.
pub const APPROVAL_OBLIGATION: &str = "mcp:approval";

/// The worker env var carrying the unit's capability token.
pub const TOKEN_ENV: &str = "WICKED_MCP_TOKEN";

/// The worker env var carrying the broker's base URL. Read from the daemon's own environment, which
/// crew sets when it listens; a daemon with none hands its workers no MCP channel at all.
pub const CREW_URL_ENV: &str = "WICKED_CREW_URL";

/// The `carrier` a brokered call is disclosed under (`workerToolCallDenied.carrier`).
pub(crate) const CARRIER_SHIM: &str = "shim";

/// Claim-id prefixes of the non-deny MCP decisions (the deny prefix is the gate hook's, shared with
/// the carrier-side fence).
const MCP_ALLOW_PREFIX: &str = "mcp-allow:";
const MCP_ASK_PREFIX: &str = "mcp-ask:";

/// The policy pack the defaults ship in, embedded so the seed and `rules ingest` read one source.
const MCP_DEFAULTS_RULES: &str =
    include_str!("../governance/packs/mcp-defaults/rules/mcp-defaults.json");

// ─────────────────────────────────────────────────────────────────────────────
// Classification (D-4)
// ─────────────────────────────────────────────────────────────────────────────

/// A tool's class, decided by the broker's registry from `tools/list`, never by the carrier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpClass {
    Read,
    Write,
    Destructive,
}

impl McpClass {
    fn wire(self) -> &'static str {
        match self {
            McpClass::Read => "read",
            McpClass::Write => "write",
            McpClass::Destructive => "destructive",
        }
    }
}

/// The MCP tool annotations (spec names). Every hint is optional: absent is not `false`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAnnotations {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destructive_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotent_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_world_hint: Option<bool>,
}

/// The ONE class derivation (§4.2). An operator override wins; `readOnlyHint: true` is `read`; a
/// tool with no hints at all is `write` (D-4); otherwise `destructiveHint` absent or `true` is
/// `destructive` (the MCP spec default) and `false` is `write`.
pub fn classify(
    annotations: Option<&McpAnnotations>,
    class_override: Option<McpClass>,
) -> McpClass {
    if let Some(c) = class_override {
        return c;
    }
    let Some(a) = annotations else {
        return McpClass::Write;
    };
    if a.read_only_hint == Some(true) {
        return McpClass::Read;
    }
    if a.read_only_hint.is_none() && a.destructive_hint.is_none() {
        return McpClass::Write;
    }
    if a.destructive_hint == Some(false) {
        McpClass::Write
    } else {
        McpClass::Destructive
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// The run mode
// ─────────────────────────────────────────────────────────────────────────────

/// The run's MCP posture mode, read off the run-level autonomy the operator launched with (studio's
/// Ask / Balanced / Autonomous map onto `human_confirm` `all` / `before:<n>` / none). No second
/// knob.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpMode {
    /// Gate every step: every write call asks.
    Ask,
    /// Gate by risk: read-only tools run; write tools ask until approved.
    Balanced,
    /// Reads and writes run, and are recorded.
    Autonomous,
}

impl McpMode {
    pub fn of(hc: &HumanConfirm) -> Self {
        match hc {
            HumanConfirm::All => McpMode::Ask,
            HumanConfirm::Before(_) => McpMode::Balanced,
            HumanConfirm::None => McpMode::Autonomous,
        }
    }

    fn wire(self) -> &'static str {
        match self {
            McpMode::Ask => "ask",
            McpMode::Balanced => "balanced",
            McpMode::Autonomous => "autonomous",
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// The call and the unit
// ─────────────────────────────────────────────────────────────────────────────

/// One MCP call as the broker resolved it against its registry. The broker, not the worker, fills
/// `annotations`, `classOverride` and `registered`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpCall {
    pub server: String,
    pub tool: String,
    #[serde(default)]
    pub args: Value,
    #[serde(default)]
    pub annotations: Option<McpAnnotations>,
    #[serde(default)]
    pub class_override: Option<McpClass>,
    /// Whether the registry holds this server AND tool, enabled and not removed. `false` is D-5. A
    /// changed schema is not a deny: the registry withdraws the tool's first-use approval, so the
    /// next call asks again (D-6).
    pub registered: bool,
    /// `mcp-stdio` | `mcp-http` | `rest`.
    #[serde(default = "default_kind")]
    pub kind: String,
    /// `shim` for a brokered call.
    #[serde(default = "default_carrier")]
    pub carrier: String,
}

fn default_kind() -> String {
    "mcp-stdio".to_string()
}

fn default_carrier() -> String {
    CARRIER_SHIM.to_string()
}

/// What a token resolves to: the unit the call is judged for. Built by the carrier from the unit it
/// is running, never from anything the worker sends.
#[derive(Debug, Clone)]
pub(crate) struct McpUnit {
    pub run_id: String,
    pub attempt: u32,
    pub ord: u32,
    pub scope: String,
    /// `unit-<ord>`, the phase every claim of the unit is recorded under.
    pub phase: String,
    /// The workflow phase id and the catalog id (the tool gate's aliases); empty ⇒ absent.
    pub phase_id: String,
    pub catalog: String,
    pub role: PhaseRole,
    pub posture: WritePosture,
    pub seat: String,
    pub mode: McpMode,
    pub decisions_path: PathBuf,
    /// The operational store the policies are read from (read-only).
    pub db_path: String,
    /// What crew's estate relay scopes this unit's estate calls to (core#1018).
    pub estate: EstateScope,
    /// (DES-APPS-001 K0) The Apps preset the unit's run is, from its governance context: `Some`
    /// ⇒ D-7, every write or destructive call and listing is denied ([`RULE_APPS_NO_SOURCE_TOOL`]).
    pub apps: Option<String>,
    /// (core#2189) An engine judge's recall channel ([`arm_judge_recall_channel`]): the token reaches
    /// crew's estate relay ([`resolve_estate_scope`]) and nothing else. [`resolve`] never returns
    /// such a unit, so every other token consumer (asks, the output gate, a boundary escape) refuses
    /// it as an unknown token, and a brokered call or tool list is refused before any store is
    /// opened or anything recorded ([`recall_only_deny`]).
    pub recall_only: bool,
}

/// The run facts crew's estate relay scopes a unit's estate calls by (core#1018), copied from the
/// unit's governance context when the carrier binds the token — never from anything the worker
/// sends. Read through [`resolve_estate_scope_json`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EstateScope {
    /// The studio project the run is filed into, or `None` for a repo-only run.
    pub project_id: Option<String>,
    /// The registered repo the run targets, or `None` for a repo-less run.
    pub repo_id: Option<String>,
    /// The code graph the engine vouched for this run (the project's graph, else the repo's own;
    /// the same store a host seat is handed as `WICKED_ESTATE_DB`), or `None` when it has none.
    pub code_graph_db: Option<String>,
}

impl McpUnit {
    /// The unit a carrier is about to run, from the same facts its tool gate reads.
    pub(crate) fn of(input: &crate::workflow::StepInput, db_path: &str, mode: McpMode) -> Self {
        McpUnit {
            run_id: input.run_id.clone(),
            attempt: input.attempt,
            ord: input.unit.ord,
            scope: crate::scope::resolve_scope(input.entity_mode, &input.run_id, &input.unit.id),
            phase: crate::scope::unit_phase(input.unit.ord),
            phase_id: input.unit.phase_id().unwrap_or_default().to_string(),
            catalog: input.unit.catalog.clone().unwrap_or_default(),
            role: input.unit.role,
            posture: crate::execute_wrapped::launch_write_posture(input),
            seat: input
                .unit
                .assigned_cli
                .clone()
                .unwrap_or_else(|| "claude".to_string()),
            mode,
            decisions_path: crate::gate_hook::decisions_path_for_input(input),
            db_path: db_path.to_string(),
            estate: input
                .governance
                .as_ref()
                .map(|g| EstateScope {
                    project_id: nonblank(g.project_id.as_deref()),
                    repo_id: nonblank(g.repo_id.as_deref()),
                    code_graph_db: nonblank(g.code_graph_db.as_deref()),
                })
                .unwrap_or_default(),
            apps: input.governance.as_ref().and_then(|g| g.apps.clone()),
            recall_only: false,
        }
    }

    /// (core#2189) The unit an engine judge's recall channel is bound to: the ASKING run
    /// (`parent_run_id`, so crew's call log, run fence and visible set apply to that run), ord 0 (no
    /// real unit's, so no unit's MCP budget is shared), the judge's seat, and the asking run's
    /// project and repo with no code graph (recall, never graph reads). No policy store and no
    /// decisions log: a recall-only unit is refused before either would be read or written.
    pub(crate) fn judge(
        input: &crate::workflow::StepInput,
        parent_run_id: &str,
        scope: &EstateScope,
    ) -> Self {
        McpUnit {
            run_id: parent_run_id.to_string(),
            attempt: 0,
            ord: 0,
            scope: crate::scope::resolve_scope(input.entity_mode, parent_run_id, &input.unit.id),
            phase: crate::scope::unit_phase(0),
            phase_id: String::new(),
            catalog: String::new(),
            role: input.unit.role,
            posture: WritePosture::ReadOnly,
            seat: input
                .unit
                .assigned_cli
                .clone()
                .unwrap_or_else(|| "claude".to_string()),
            mode: McpMode::Ask,
            decisions_path: PathBuf::new(),
            db_path: String::new(),
            estate: EstateScope {
                project_id: nonblank(scope.project_id.as_deref()),
                repo_id: nonblank(scope.repo_id.as_deref()),
                code_graph_db: None,
            },
            apps: None,
            recall_only: true,
        }
    }
}

/// `Some(trimmed)` for a non-blank value, else `None`.
fn nonblank(v: Option<&str>) -> Option<String> {
    v.map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

/// The verdict the broker acts on. `decision` is `allow` | `ask` | `deny`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpVerdict {
    pub decision: &'static str,
    pub subject: String,
    pub class: McpClass,
    pub rule_ids: Vec<String>,
    pub obligations: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remedy: Option<String>,
    pub claim_id: String,
    /// Who made the call, for the broker's call record (run = trace, unit = parent span).
    pub unit: McpUnitRef,
    /// An `ask` whose ONLY reason is the server's first use: every other rule that fired would let
    /// the call run (no deny, no `mcp:approval` obligation). The rules that fired stay in
    /// `rule_ids` for the receipt; this says which of them asked, so a caller whose own consent
    /// stands in for first use (crew's per-source switches) admits exactly this ask and no other.
    /// On the wire only when true.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub first_use_only: bool,
}

/// The unit a verdict was judged for, as the call record names it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpUnitRef {
    pub run_id: String,
    pub ord: u32,
    pub attempt: u32,
    pub phase: String,
    pub seat: String,
}

impl McpUnit {
    fn unit_ref(&self) -> McpUnitRef {
        McpUnitRef {
            run_id: self.run_id.clone(),
            ord: self.ord,
            attempt: self.attempt,
            phase: self.phase.clone(),
            seat: self.seat.clone(),
        }
    }
}

/// Why a call could not be judged. Every arm is a refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpCallError {
    /// The token is unknown, revoked, or not bound to a running unit.
    InvalidToken,
    /// The request is malformed (bad server/tool name, unparseable body).
    BadRequest(String),
    /// The decision could not be evaluated or recorded — D-3, fail closed.
    GuardError(String),
}

impl McpCallError {
    fn code(&self) -> &'static str {
        match self {
            McpCallError::InvalidToken => "invalid_token",
            McpCallError::BadRequest(_) => "bad_request",
            McpCallError::GuardError(_) => "guard_error",
        }
    }
}

impl std::fmt::Display for McpCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            McpCallError::InvalidToken => write!(
                f,
                "invalid_token: the MCP token is not bound to a running unit"
            ),
            McpCallError::BadRequest(m) | McpCallError::GuardError(m) => {
                write!(f, "{}: {m}", self.code())
            }
        }
    }
}

/// A server or tool name is one segment of a subject token: it may not carry `/`, `:` or whitespace,
/// or `mcp:<server>/<tool>` would stop naming exactly one tool.
fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// The subject a policy names: `mcp:<server>/<tool>`.
pub fn subject_of(server: &str, tool: &str) -> String {
    format!("mcp:{server}/{tool}")
}

/// The MCP phase tokens `select_any` matches `applies_to` against, beside the unit's own.
fn subject_tokens(server: &str, tool: &str, mode: McpMode) -> [String; 4] {
    [
        "mcp".to_string(),
        format!("mcp:{server}"),
        subject_of(server, tool),
        format!("mcp-mode:{}", mode.wire()),
    ]
}

/// The evaluation context (§4.2), compatible with the tool gate's: `tool`/`work` name the subject,
/// and the canonical JSON (sorted keys) is what a rule's `trigger.contains` matches.
fn context(unit: &McpUnit, call: &McpCall, class: McpClass) -> Value {
    let subject = subject_of(&call.server, &call.tool);
    serde_json::json!({
        "phase": unit.phase,
        "scope": unit.scope,
        "tool": subject,
        "work": subject,
        "args": call.args,
        "mcp": {
            "server": call.server,
            "tool": call.tool,
            "subject": subject,
            "class": class.wire(),
            "kind": call.kind,
            "annotations": call.annotations.clone().unwrap_or_default(),
            "registered": call.registered,
        },
        "mode": unit.mode.wire(),
        "phase_role": crate::write_posture::role_wire(unit.role),
        "write_posture": match unit.posture {
            WritePosture::Full => "full",
            WritePosture::DeliverableRoots => "deliverable_roots",
            WritePosture::ReadOnly => "read_only",
            WritePosture::ToolLess => "tool_less",
        },
        "seat": unit.seat,
        "carrier": call.carrier,
    })
}

/// Judge `call` for `unit` against the policies in `store`, and return the verdict with the claim
/// to record. Pure: no record is written.
pub(crate) fn evaluate(
    store: &dyn GraphRead,
    unit: &McpUnit,
    call: &McpCall,
    evaluated_at: i64,
) -> Result<(McpVerdict, ConformanceClaim), McpCallError> {
    if !valid_name(&call.server) || !valid_name(&call.tool) {
        return Err(McpCallError::BadRequest(format!(
            "server and tool must be non-empty names of [A-Za-z0-9_.-] (got {:?} / {:?})",
            call.server, call.tool
        )));
    }
    let class = classify(call.annotations.as_ref(), call.class_override);
    let subject = subject_of(&call.server, &call.tool);
    let ctx = context(unit, call, class);

    // The engine gates hold in every mode and no rule can lift them. Tool-less refuses even
    // reads (core#1257). D-7: an Apps unit is
    // refused every write and destructive tool, whatever the registry says; its reads go on to
    // the gates below, and crew's data gate decides rows and visibility (DES-KNOWLEDGE-DATA-001 §9.3).
    let engine_deny = if unit.posture == WritePosture::ToolLess {
        Some((
            crate::gate_hook::TOOL_LESS_RULE_ID,
            crate::gate_hook::TOOL_LESS_REASON.to_string(),
            crate::gate_hook::TOOL_LESS_REASON,
        ))
    } else if let (Some(preset), true) = (unit.apps.as_deref(), class != McpClass::Read) {
        Some((
            RULE_APPS_NO_SOURCE_TOOL,
            format!(
                "mcp: `{subject}` is a {} tool and this unit belongs to an `{preset}` run: no unit \
                 of an Apps run gets a write or destructive tool (D-7)",
                class.wire(),
            ),
            "report the requested action in your output; this Apps unit cannot invoke write or \
             destructive tools, so continue within its read and file permissions",
        ))
    } else if !call.registered {
        Some((
            RULE_UNREGISTERED,
            format!("mcp: `{subject}` is not a registered, enabled tool (D-5)"),
            "register the server and enable the tool in studio → MCP tools",
        ))
    } else if class != McpClass::Read
        && (unit.posture == WritePosture::ReadOnly || unit.role == PhaseRole::Evaluator)
    {
        Some((
            RULE_PHASE_ROLE,
            format!(
                "mcp: `{subject}` is a {} tool and this {} unit is read-only (D-1: evaluator ≠ creator)",
                class.wire(),
                crate::write_posture::role_wire(unit.role),
            ),
            "report what the write would be in your output; a creator phase makes it",
        ))
    } else {
        None
    };
    if let Some((rule, reason, remedy)) = engine_deny {
        return Ok(deny(
            unit,
            &subject,
            class,
            vec![rule.to_string()],
            reason,
            remedy,
            evaluated_at,
        ));
    }

    require_defaults(store)?;
    let mcp_tokens = subject_tokens(&call.server, &call.tool, unit.mode);
    let mut phases: Vec<&str> =
        crate::scope::phase_aliases(&unit.phase, Some(&unit.phase_id), Some(&unit.catalog));
    phases.extend(mcp_tokens.iter().map(String::as_str));
    let selected = wicked_governance::select_any(store, &unit.scope, &phases, &ctx)
        .map_err(|e| McpCallError::GuardError(format!("policy select failed: {e}")))?;
    let claim = wicked_governance::decide_as(
        &selected,
        &unit.scope,
        &unit.phase,
        &ctx,
        evaluated_at,
        MCP_EVALUATOR,
    );
    // First use asks in every mode, but never over a deny: deny dominates.
    if claim.decision != Decision::Deny && !first_use_approved(store, &call.server, &call.tool)? {
        // Read BEFORE the override: would the policies alone have let the call run?
        let first_use_only = !asks_for_approval(&claim);
        let mut claim = claim;
        claim.decision = Decision::AllowWithConditions;
        claim.policy_ids.retain(|id| id != RULE_FIRST_USE);
        claim.policy_ids.insert(0, RULE_FIRST_USE.to_string());
        if !claim.obligations.iter().any(|o| o == APPROVAL_OBLIGATION) {
            claim.obligations.insert(0, APPROVAL_OBLIGATION.to_string());
        }
        return Ok(ask(
            unit,
            &subject,
            class,
            claim,
            "the first use of this server",
            first_use_only,
        ));
    }
    match claim.decision {
        Decision::Deny => {
            // Name the rules that DENIED, in precedence order — not every rule that fired.
            let denying: Vec<String> = claim
                .policy_ids
                .iter()
                .filter(|id| {
                    selected
                        .iter()
                        .any(|p| &p.id == *id && p.effect == wicked_governance::Effect::Deny)
                })
                .cloned()
                .collect();
            // Never a deny that names nothing: fall back to every rule the claim carries.
            let denying = if denying.is_empty() {
                claim.policy_ids.clone()
            } else {
                denying
            };
            let reason = format!(
                "mcp: `{subject}` is denied by policy {}",
                denying.join(", ")
            );
            Ok(deny(
                unit,
                &subject,
                class,
                denying,
                reason,
                "the policy names what is allowed instead; recall it with its rule id",
                evaluated_at,
            ))
        }
        Decision::AllowWithConditions if asks_for_approval(&claim) => {
            Ok(ask(unit, &subject, class, claim, "the run's mode", false))
        }
        _ => {
            let mut claim = claim;
            claim.claim_id = format!("{MCP_ALLOW_PREFIX}{}", unit.phase);
            let verdict = McpVerdict {
                decision: "allow",
                subject,
                class,
                rule_ids: claim.policy_ids.clone(),
                obligations: claim.obligations.clone(),
                reason: None,
                remedy: None,
                claim_id: claim.claim_id.clone(),
                unit: unit.unit_ref(),
                first_use_only: false,
            };
            Ok((verdict, claim))
        }
    }
}

/// Whether a policy claim asks for the operator's approval: an `allow_with_conditions` carrying
/// [`APPROVAL_OBLIGATION`] (a posture rule of the run's mode, or an operator's own asking rule).
fn asks_for_approval(claim: &ConformanceClaim) -> bool {
    claim.decision == Decision::AllowWithConditions
        && claim.obligations.iter().any(|o| o == APPROVAL_OBLIGATION)
}

/// An ask verdict: the call did not run and waits for the operator. Recorded as the
/// `allow_with_conditions` claim it is (never as a deny, I5). `first_use_only`: the server's first
/// use is the only thing asking ([`McpVerdict::first_use_only`]).
fn ask(
    unit: &McpUnit,
    subject: &str,
    class: McpClass,
    mut claim: ConformanceClaim,
    why: &str,
    first_use_only: bool,
) -> (McpVerdict, ConformanceClaim) {
    claim.claim_id = format!("{MCP_ASK_PREFIX}{}", unit.phase);
    let verdict = McpVerdict {
        decision: "ask",
        subject: subject.to_string(),
        class,
        rule_ids: claim.policy_ids.clone(),
        obligations: claim.obligations.clone(),
        reason: Some(format!(
            "mcp: `{subject}` waits for the operator's approval ({why}; rules {})",
            claim.policy_ids.join(", ")
        )),
        remedy: Some(
            "the operator approves it in studio → MCP tools; continue with other work".to_string(),
        ),
        claim_id: claim.claim_id.clone(),
        unit: unit.unit_ref(),
        first_use_only,
    };
    (verdict, claim)
}

/// Whether the operator approved `server` (or this one tool) for first use: its token is on the
/// [`FIRST_USE_LEDGER`] rule's `excludes`. Read whatever the rule's `retired` flag says; no row
/// approves nothing.
fn first_use_approved(
    store: &dyn GraphRead,
    server: &str,
    tool: &str,
) -> Result<bool, McpCallError> {
    let Some(rule) = rule_row(store, FIRST_USE_LEDGER)? else {
        return Ok(false);
    };
    let server_token = format!("mcp:{server}");
    let tool_token = subject_of(server, tool);
    Ok(rule
        .excludes
        .iter()
        .any(|x| *x == server_token || *x == tool_token))
}

/// The store's row for rule `id`, active or retired, or `None`.
fn rule_row(
    store: &dyn GraphRead,
    id: &str,
) -> Result<Option<wicked_governance::ConformanceRule>, McpCallError> {
    use wicked_apps_core::FromNode;
    let symbol = synthetic_symbol(wicked_governance::CONFORMANCE_RULE, id);
    store
        .get_node(&symbol)
        .map_err(|e| McpCallError::GuardError(format!("rule read failed: {e}")))?
        .map(|n| {
            wicked_governance::ConformanceRule::from_node(&n)
                .map_err(|e| McpCallError::GuardError(format!("rule {id} unreadable: {e}")))
        })
        .transpose()
}

/// Refuse to judge a call on a store the `mcp-defaults` pack was never seeded into: without the
/// posture rules a balanced or ask-mode write would run unasked, so an unseeded store is a guard
/// error (fail closed), never a quieter posture. A rule the operator retired still counts as
/// present — retiring is their decision.
fn require_defaults(store: &dyn GraphRead) -> Result<(), McpCallError> {
    static IDS: OnceLock<Vec<String>> = OnceLock::new();
    let ids = IDS.get_or_init(|| {
        mcp_default_rules()
            .map(|rules| rules.into_iter().map(|r| r.id).collect())
            .unwrap_or_default()
    });
    if ids.is_empty() {
        return Err(McpCallError::GuardError(
            "the embedded mcp-defaults pack does not parse".to_string(),
        ));
    }
    for id in ids {
        if rule_row(store, id)?.is_none() {
            return Err(McpCallError::GuardError(format!(
                "the mcp-defaults posture rule {id} is not in the store (seed failed at boot)"
            )));
        }
    }
    Ok(())
}

/// A deny verdict and its advisory claim. `obligations` carries `[reason, subject, remedy]`, the
/// shape the fold reads to disclose `workerToolCallDenied` without parsing prose.
fn deny(
    unit: &McpUnit,
    subject: &str,
    class: McpClass,
    rule_ids: Vec<String>,
    reason: String,
    remedy: &str,
    evaluated_at: i64,
) -> (McpVerdict, ConformanceClaim) {
    let claim = ConformanceClaim {
        claim_id: format!("{}{}", crate::gate_hook::MCP_DENY_PREFIX, unit.phase),
        scope: unit.scope.clone(),
        phase: unit.phase.clone(),
        policy_ids: rule_ids.clone(),
        decision: Decision::Deny,
        obligations: vec![reason.clone(), subject.to_string(), remedy.to_string()],
        evaluated_context_ref: "sha256:mcp".to_string(),
        criteria: format!("mcp call (advisory: blocked, worker continues): {reason}"),
        evaluator_identity: MCP_EVALUATOR.to_string(),
        evaluated_at,
    };
    let verdict = McpVerdict {
        decision: "deny",
        subject: subject.to_string(),
        class,
        rule_ids,
        obligations: Vec::new(),
        reason: Some(reason),
        remedy: Some(remedy.to_string()),
        claim_id: claim.claim_id.clone(),
        unit: unit.unit_ref(),
        first_use_only: false,
    };
    (verdict, claim)
}

// ─────────────────────────────────────────────────────────────────────────────
// The capability token
// ─────────────────────────────────────────────────────────────────────────────

/// A token's slot: the unit it is bound to, tagged with the binding that bound it, or nothing.
type Slot = Option<(u64, McpUnit)>;

fn registry() -> &'static Mutex<HashMap<String, Slot>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, Slot>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_registry() -> std::sync::MutexGuard<'static, HashMap<String, Slot>> {
    registry().lock().unwrap_or_else(|p| p.into_inner())
}

/// A worker process's MCP capability. Dropping it revokes the token.
#[derive(Debug)]
pub(crate) struct McpToken {
    value: String,
}

/// The unit a token is bound to, for as long as this guard lives.
#[derive(Debug)]
pub(crate) struct McpBinding {
    token: String,
    generation: u64,
}

impl McpToken {
    /// Mint a fresh token, bound to nothing yet.
    pub(crate) fn mint() -> Self {
        let value = format!("wmt_{}", uuid::Uuid::new_v4().simple());
        lock_registry().insert(value.clone(), None);
        McpToken { value }
    }

    /// (core#2189) Cut this token's value from `text` (a seat's output), so a seat that printed it,
    /// a prompt-injected judge above all, never carries it into a verdict, an event or a log.
    pub(crate) fn redact_in(&self, text: &mut String) {
        if text.contains(&self.value) {
            *text = without_token(text, &self.value);
        }
    }

    /// The token's value, as the worker's env carries it.
    #[cfg(test)]
    pub(crate) fn value(&self) -> &str {
        &self.value
    }

    /// Bind the token to `unit` until the returned guard drops (the unit's end).
    pub(crate) fn bind(&self, unit: McpUnit) -> McpBinding {
        static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let generation = GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        lock_registry().insert(self.value.clone(), Some((generation, unit)));
        McpBinding {
            token: self.value.clone(),
            generation,
        }
    }

    /// The env a worker is handed: the token and the broker URL, or nothing when the daemon has no
    /// broker to point at (`crew_url` is the daemon's [`CREW_URL_ENV`]).
    pub(crate) fn worker_env(&self, crew_url: Option<&str>) -> Vec<(&'static str, String)> {
        match crew_url.map(str::trim).filter(|u| !u.is_empty()) {
            Some(url) => vec![
                (TOKEN_ENV, self.value.clone()),
                (CREW_URL_ENV, url.to_string()),
            ],
            None => Vec::new(),
        }
    }
}

impl Drop for McpToken {
    fn drop(&mut self) {
        lock_registry().remove(&self.value);
    }
}

impl Drop for McpBinding {
    fn drop(&mut self) {
        // Only an entry that still exists is unbound (a revoked token stays revoked), and only when
        // THIS binding still holds it: a guard outliving a newer binding never unbinds that unit.
        if let Some(slot) = lock_registry().get_mut(&self.token) {
            if slot.as_ref().is_some_and(|(g, _)| *g == self.generation) {
                *slot = None;
            }
        }
    }
}

/// The daemon's broker URL, read once per spawn.
pub(crate) fn daemon_crew_url() -> Option<String> {
    std::env::var(CREW_URL_ENV).ok()
}

/// Arm `cmd` with the MCP channel for a governed unit: mint a token, bind it to the unit, and hand
/// the worker the token and the broker URL. `None` (nothing armed) for an ungoverned unit or a
/// daemon with no broker URL. The returned guards must live until the worker process ends.
pub(crate) fn arm_worker_mcp_channel(
    cmd: &mut std::process::Command,
    input: &crate::workflow::StepInput,
) -> Option<(McpToken, McpBinding)> {
    arm_worker_mcp_channel_at(cmd, input, daemon_crew_url())
}

/// [`arm_worker_mcp_channel`] with the broker URL injected, so a test never writes the env.
fn arm_worker_mcp_channel_at(
    cmd: &mut std::process::Command,
    input: &crate::workflow::StepInput,
    crew_url: Option<String>,
) -> Option<(McpToken, McpBinding)> {
    let gov = input.governance.as_ref()?;
    let url = crew_url?;
    let token = McpToken::mint();
    let env = token.worker_env(Some(&url));
    if env.is_empty() {
        return None;
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    let binding = token.bind(McpUnit::of(
        input,
        &gov.db_path,
        McpMode::of(&gov.human_confirm),
    ));
    Some((token, binding))
}

/// (core#2189) Whether `input` is one of the engine's host judges that may get a recall channel:
/// the agent gate judge (`validator`), the triage judge and the plan-gate send-back turn, each
/// ungoverned and carrying its asking run. A validator-authoring call shares the `validator`
/// session but is handed no asking run's scope ([`crate::domain::WorkUnit::parent_scope`]).
fn is_recall_judge(input: &crate::workflow::StepInput) -> bool {
    input.governance.is_none()
        && matches!(
            input.unit.session_id.as_str(),
            "validator" | "triage" | crate::execute_wrapped::SEND_BACK_SESSION
        )
}

/// (core#2189) Arm an engine judge's recall channel: on a daemon whose memory, knowledge or xedge
/// store is on Postgres (`wicked_apps_core::spawn::domain_pins_on_postgres`), a host judge
/// ([`is_recall_judge`]) holds no password for it (`hardened()` hands those pins without one), so
/// its route to team memory is crew's estate relay, the one a governed host seat uses. Mint a token,
/// bind it to [`McpUnit::judge`] (recall only) and hand the judge the token and the broker URL; the
/// launcher then sets the relay marker (`execute_wrapped::arm_worker_estate_relay`). The guards must
/// live until the judge process ends, and dropping them revokes the token.
///
/// `None` (nothing armed, nothing minted) in local mode, on a container seat (its gateway route
/// decides), for any other unit, and when the judge has no asking run's scope or the daemon no
/// broker URL; those last two say so on stderr, since the judge's memory calls then fail visibly
/// (`domains_unavailable`), never through a password.
pub(crate) fn arm_judge_recall_channel(
    cmd: &mut std::process::Command,
    input: &crate::workflow::StepInput,
    container_seat: bool,
) -> Option<(McpToken, McpBinding)> {
    arm_judge_recall_channel_at(
        cmd,
        input,
        daemon_crew_url(),
        wicked_apps_core::spawn::domain_pins_on_postgres(),
        container_seat,
    )
}

/// [`arm_judge_recall_channel`] with the broker URL and the store mode injected.
pub(crate) fn arm_judge_recall_channel_at(
    cmd: &mut std::process::Command,
    input: &crate::workflow::StepInput,
    crew_url: Option<String>,
    team_domain_stores: bool,
    container_seat: bool,
) -> Option<(McpToken, McpBinding)> {
    if !team_domain_stores || container_seat || !is_recall_judge(input) {
        return None;
    }
    let parent = input
        .unit
        .parent_run_id
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty());
    let url = crew_url
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty());
    let (parent, scope, url) = match (parent, input.unit.parent_scope.as_ref(), url) {
        (Some(p), Some(s), Some(u)) => (p, s, u),
        (p, s, u) => {
            let why = if u.is_none() {
                "this daemon has no broker URL"
            } else if p.is_none() || s.is_none() {
                "the judge was started with no asking run's scope"
            } else {
                "unknown"
            };
            eprintln!(
                "wicked-core: the {} judge has no recall channel to crew's estate relay ({why}); its \
                 memory and knowledge calls fail visibly, and it holds no password for the team store",
                input.unit.id
            );
            return None;
        }
    };
    let token = McpToken::mint();
    for (k, v) in token.worker_env(Some(&url)) {
        cmd.env(k, v);
    }
    let binding = token.bind(McpUnit::judge(input, parent, scope));
    Some((token, binding))
}

/// A Tool unit's armed channel: the token, its binding (both live until the command exits) and
/// the env to hand the command.
pub(crate) type ToolChannel = (McpToken, McpBinding, Vec<(String, String)>);

/// (DES-APPS-001 §9.2, K0) The capability token a TOOL unit of an Apps run carries to crew: crew's
/// fixed `wicked-crew apps-check` (and `apps-produce`) calls its route with the unit's token, as a
/// seat calls `/mcp/call`, so crew knows which run, unit and attempt is asking. Bound to the unit for
/// as long as the guards live (the caller keeps them until the command exits); the unit's Apps
/// marker rides the binding, so the token itself reaches no write tool (D-7). `None` for an
/// ungoverned unit or a daemon with no broker URL. Returns the env to hand the command.
pub(crate) fn arm_tool_unit_channel(input: &crate::workflow::StepInput) -> Option<ToolChannel> {
    arm_tool_unit_channel_at(input, daemon_crew_url())
}

pub(crate) fn arm_tool_unit_channel_at(
    input: &crate::workflow::StepInput,
    crew_url: Option<String>,
) -> Option<ToolChannel> {
    let gov = input.governance.as_ref()?;
    let token = McpToken::mint();
    let env: Vec<(String, String)> = token
        .worker_env(crew_url.as_deref())
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    if env.is_empty() {
        return None;
    }
    let binding = token.bind(McpUnit::of(
        input,
        &gov.db_path,
        McpMode::of(&gov.human_confirm),
    ));
    Some((token, binding, env))
}

/// The unit `token` is bound to, for every consumer but the estate relay and the brokered-call
/// entries: a recall-only unit (core#2189) is not returned, so an ask, the output gate or a boundary
/// escape refuses a judge's token as unknown, and opens and records nothing.
pub(crate) fn resolve(token: &str) -> Option<McpUnit> {
    resolve_bound(token).filter(|unit| !unit.recall_only)
}

/// The unit `token` is bound to, recall-only units included: only for [`resolve_estate_scope`] and
/// the brokered-call entries, which refuse a recall-only unit themselves ([`recall_only_deny`]).
fn resolve_bound(token: &str) -> Option<McpUnit> {
    lock_registry()
        .get(token)
        .and_then(|slot| slot.as_ref().map(|(_, unit)| unit.clone()))
}

/// (core#2189) `text` with every copy of the token `value` cut to `wmt_***`.
fn without_token(text: &str, value: &str) -> String {
    text.replace(value, "wmt_***")
}

/// (core#2189) The verdict for a brokered call from a recall-only unit: a deny under
/// [`RULE_RECALL_ONLY`], built before any store is opened, with nothing recorded (no claim id).
/// The text names the subject and the unit, never the token: a judge that sends its own token as
/// a name gets it back cut to `wmt_***`, and a malformed name is refused without echoing it.
fn recall_only_deny(
    token: &str,
    unit: &McpUnit,
    call: &McpCall,
) -> Result<McpVerdict, McpCallError> {
    if !valid_name(&call.server) || !valid_name(&call.tool) {
        return Err(McpCallError::BadRequest(
            "server and tool must be non-empty names of [A-Za-z0-9_.-]".to_string(),
        ));
    }
    let subject = without_token(&subject_of(&call.server, &call.tool), token);
    Ok(McpVerdict {
        decision: "deny",
        class: classify(call.annotations.as_ref(), call.class_override),
        rule_ids: vec![RULE_RECALL_ONLY.to_string()],
        obligations: Vec::new(),
        reason: Some(format!(
            "mcp: `{subject}` is refused: this is an engine judge's recall channel, which reaches \
             crew's estate relay (memory, knowledge and rules reads) and no other tool"
        )),
        remedy: Some(
            "judge from the criterion and the work in your prompt; recall memory and knowledge \
             through the estate relay"
                .to_string(),
        ),
        claim_id: String::new(),
        unit: unit.unit_ref(),
        subject,
        first_use_only: false,
    })
}

/// Judge and RECORD one brokered call. The claim is appended to the unit's decisions log with the
/// subject as its tool annotation; a failed append refuses the call (D-3).
pub fn evaluate_mcp_call(token: &str, call: &McpCall) -> Result<McpVerdict, McpCallError> {
    let unit = resolve_bound(token).ok_or(McpCallError::InvalidToken)?;
    if unit.recall_only {
        return recall_only_deny(token, &unit, call);
    }
    let store = open_store_ro(Some(&unit.db_path))
        .map_err(|e| McpCallError::GuardError(format!("policy store open failed: {e}")))?;
    let (verdict, claim) = evaluate(&store, &unit, call, crate::clock::eval_now())?;
    crate::gate_hook::append_annotated_claim_checked(
        &unit.decisions_path.to_string_lossy(),
        &unit.phase,
        &verdict.subject,
        &claim,
    )
    .map_err(|e| McpCallError::GuardError(format!("could not record the decision: {e}")))?;
    Ok(verdict)
}

/// The JSON face of [`evaluate_mcp_call`] for the core-ts binding: `{token, call}` in, the verdict
/// out; an error string is `<code>: <message>`.
pub fn evaluate_mcp_call_json(request_json: &str) -> Result<String, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        token: String,
        call: McpCall,
    }
    let req: Request = serde_json::from_str(request_json)
        .map_err(|e| McpCallError::BadRequest(format!("request: {e}")).to_string())?;
    let verdict = evaluate_mcp_call(&req.token, &req.call).map_err(|e| e.to_string())?;
    serde_json::to_string(&verdict).map_err(|e| format!("guard_error: {e}"))
}

/// (core#669, DES-MCP-TOOLS-001 operator decision 2) The rule id of a wrapped REST call that tried
/// to leave its pinned host — one of the two MCP outcomes that FAIL the unit.
pub const MCP_REST_BOUNDARY_RULE: &str = "engine:mcp-rest-boundary";

/// Record that a brokered REST call for `token`'s unit tried to leave its pinned scheme, host, port
/// or base path (crew's broker detects it AFTER the engine allowed the call, on `RestBoundaryError`).
/// Appends a deny claim under [`MCP_REST_BOUNDARY_RULE`] — NOT the advisory `mcp-deny:` class — so
/// the fold fails the unit. The broker refuses the call with `guard_error` when this fails (D-3).
pub fn record_mcp_boundary_escape(
    token: &str,
    subject: &str,
    reason: &str,
) -> Result<String, McpCallError> {
    let unit = resolve(token).ok_or(McpCallError::InvalidToken)?;
    // (core#1569) Caller-supplied text is stored redacted, once, here.
    let (subject, reason) = (
        &crate::gate_hook::seat_text(subject.trim()),
        &crate::gate_hook::seat_text(reason.trim()),
    );
    if subject.is_empty() || reason.is_empty() {
        return Err(McpCallError::BadRequest(
            "a boundary escape names its subject and its reason".to_string(),
        ));
    }
    let claim = ConformanceClaim {
        claim_id: format!("{MCP_REST_BOUNDARY_RULE}:{}", unit.phase),
        scope: unit.scope.clone(),
        phase: unit.phase.clone(),
        policy_ids: vec![MCP_REST_BOUNDARY_RULE.to_string()],
        decision: Decision::Deny,
        obligations: vec![reason.to_string(), subject.to_string()],
        evaluated_context_ref: "sha256:mcp".to_string(),
        criteria: format!(
            "mcp REST call left its pinned host (unit-fatal, DES-MCP-TOOLS-001 decision 2): {reason}"
        ),
        evaluator_identity: MCP_EVALUATOR.to_string(),
        evaluated_at: crate::clock::eval_now(),
    };
    crate::gate_hook::append_annotated_claim_checked(
        &unit.decisions_path.to_string_lossy(),
        &unit.phase,
        subject,
        &claim,
    )
    .map_err(|e| McpCallError::GuardError(format!("could not record the escape: {e}")))?;
    Ok(claim.claim_id)
}

/// The JSON face of [`record_mcp_boundary_escape`]: `{token, subject, reason}` in, `{claimId}` out.
pub fn record_mcp_boundary_escape_json(request_json: &str) -> Result<String, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        token: String,
        subject: String,
        reason: String,
    }
    let req: Request = serde_json::from_str(request_json)
        .map_err(|e| McpCallError::BadRequest(format!("request: {e}")).to_string())?;
    let id = record_mcp_boundary_escape(&req.token, &req.subject, &req.reason)
        .map_err(|e| e.to_string())?;
    Ok(serde_json::json!({ "claimId": id }).to_string())
}

// ─────────────────────────────────────────────────────────────────────────────
// The unit's tool list (S4): what the garden shim's `list` shows, judged and never recorded
// ─────────────────────────────────────────────────────────────────────────────

/// One tool a unit's worker may try: its subject, its class and what a call with no arguments would
/// get right now (`allow` runs, `ask` waits for the operator's approval).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpVisibleTool {
    pub subject: String,
    pub class: McpClass,
    /// `allow` | `ask`.
    pub decision: &'static str,
    pub rule_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// [`McpVerdict::first_use_only`]: on the wire only when true.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub first_use_only: bool,
}

/// The tools a token's unit may try, and the unit they were judged for.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolList {
    pub unit: McpUnitRef,
    pub tools: Vec<McpVisibleTool>,
}

/// The unit's visible tool list (DES-MCP-TOOLS-001 §8 `GET /mcp/tools?token=`): each of the
/// registry's `calls` is judged for the unit `token` is bound to with [`evaluate`], the same
/// function [`evaluate_mcp_call`] runs, with no arguments; a certain deny (D-1, D-5, a policy deny
/// that fires without arguments) is left out. PURE: no claim is appended, nothing is recorded, so a
/// list is never mistaken for a call.
pub fn list_mcp_tools(token: &str, calls: &[McpCall]) -> Result<McpToolList, McpCallError> {
    let unit = resolve_bound(token).ok_or(McpCallError::InvalidToken)?;
    if calls.len() > PREVIEW_MAX_CALLS {
        return Err(McpCallError::BadRequest(format!(
            "a tool list judges at most {PREVIEW_MAX_CALLS} tools (got {})",
            calls.len()
        )));
    }
    // (core#2189) A judge's recall channel can call no listed tool, so it lists none; no store opens.
    if unit.recall_only {
        return Ok(McpToolList {
            unit: unit.unit_ref(),
            tools: Vec::new(),
        });
    }
    let store = open_store_ro(Some(&unit.db_path))
        .map_err(|e| McpCallError::GuardError(format!("policy store open failed: {e}")))?;
    let now = crate::clock::eval_now();
    let mut tools = Vec::new();
    for call in calls {
        // Judged with no arguments (`{}`, what the broker passes for a call without any), whatever
        // the caller sent: an argument-triggered rule must not hide or reveal a tool here.
        let bare = McpCall {
            args: Value::Object(serde_json::Map::new()),
            ..call.clone()
        };
        let (v, _claim) = evaluate(&store, &unit, &bare, now)?;
        if v.decision == "deny" {
            continue;
        }
        tools.push(McpVisibleTool {
            subject: v.subject,
            class: v.class,
            decision: v.decision,
            rule_ids: v.rule_ids,
            reason: v.reason,
            first_use_only: v.first_use_only,
        });
    }
    Ok(McpToolList {
        unit: unit.unit_ref(),
        tools,
    })
}

/// The JSON face of [`list_mcp_tools`] for the core-ts binding: `{token, calls}` in, `{unit,
/// tools}` out; an error string is `<code>: <message>`.
pub fn list_mcp_tools_json(request_json: &str) -> Result<String, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        token: String,
        calls: Vec<McpCall>,
    }
    let req: Request = serde_json::from_str(request_json)
        .map_err(|e| McpCallError::BadRequest(format!("request: {e}")).to_string())?;
    let list = list_mcp_tools(&req.token, &req.calls).map_err(|e| e.to_string())?;
    serde_json::to_string(&list).map_err(|e| format!("guard_error: {e}"))
}

/// (crew#1337) ONE call judged for the unit `token` is bound to with [`evaluate`], the same
/// function [`evaluate_mcp_call`] runs, WITH the call's own arguments, so a rule whose
/// `trigger.contains` matches them fires (a deny dominates a first-use ask, as on a call). PURE:
/// no claim is appended, nothing is recorded; `claimId` names the claim a recorded call would
/// carry. crew's data gate judges a live source's call with it: the gate records that call itself
/// (its read record and `calls.ndjson`), and a first-use ask it admits on the person's per-source
/// switches must not leave a waiting-for-approval claim on the unit. The tool list
/// ([`list_mcp_tools`]) still judges with no arguments.
pub fn judge_mcp_call(token: &str, call: &McpCall) -> Result<McpVerdict, McpCallError> {
    let unit = resolve_bound(token).ok_or(McpCallError::InvalidToken)?;
    if unit.recall_only {
        return recall_only_deny(token, &unit, call);
    }
    let store = open_store_ro(Some(&unit.db_path))
        .map_err(|e| McpCallError::GuardError(format!("policy store open failed: {e}")))?;
    let (verdict, _claim) = evaluate(&store, &unit, call, crate::clock::eval_now())?;
    Ok(verdict)
}

/// The JSON face of [`judge_mcp_call`] for the core-ts binding: `{token, call}` in, the verdict
/// out (the shape [`evaluate_mcp_call_json`] answers); an error string is `<code>: <message>`.
pub fn judge_mcp_call_json(request_json: &str) -> Result<String, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        token: String,
        call: McpCall,
    }
    let req: Request = serde_json::from_str(request_json)
        .map_err(|e| McpCallError::BadRequest(format!("request: {e}")).to_string())?;
    let verdict = judge_mcp_call(&req.token, &req.call).map_err(|e| e.to_string())?;
    serde_json::to_string(&verdict).map_err(|e| format!("guard_error: {e}"))
}

// ─────────────────────────────────────────────────────────────────────────────
// The estate relay's scope (core#1018): which unit a token is, and what its estate calls reach
// ─────────────────────────────────────────────────────────────────────────────

/// What a token resolves to for crew's estate relay: the unit (the same reference a call record
/// names) and the run facts its estate calls are scoped by.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EstateUnitScope {
    pub unit: McpUnitRef,
    #[serde(flatten)]
    pub scope: EstateScope,
}

/// The unit `token` is bound to and its estate scope (core#1018). A container seat has no estate
/// store of its own, so its estate calls ride the broker as `mcp:estate/<tool>`; crew relays them
/// to the host's estate, and THIS is what the relay scopes by: the run's project, repo and code
/// graph, as the carrier bound them — nothing the worker sends. PURE: nothing is judged or
/// recorded (crew records the relayed call in its call log, as it does every brokered call).
pub fn resolve_estate_scope(token: &str) -> Result<EstateUnitScope, McpCallError> {
    // (core#2189) A judge's recall channel resolves here, and only here.
    let unit = resolve_bound(token).ok_or(McpCallError::InvalidToken)?;
    Ok(EstateUnitScope {
        unit: unit.unit_ref(),
        scope: unit.estate.clone(),
    })
}

/// The JSON face of [`resolve_estate_scope`] for the core-ts binding: `{token}` in, `{unit,
/// projectId, repoId, codeGraphDb}` out (each scope field `null` when the run has none); an error
/// string is `<code>: <message>`.
pub fn resolve_estate_scope_json(request_json: &str) -> Result<String, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        token: String,
    }
    let req: Request = serde_json::from_str(request_json)
        .map_err(|e| McpCallError::BadRequest(format!("request: {e}")).to_string())?;
    let scope = resolve_estate_scope(&req.token).map_err(|e| e.to_string())?;
    serde_json::to_string(&scope).map_err(|e| format!("guard_error: {e}"))
}

// ─────────────────────────────────────────────────────────────────────────────
// The policy preview (S6): the same evaluation over synthetic units, never recorded
// ─────────────────────────────────────────────────────────────────────────────

/// The phase role a preview cell stands for. Each maps to the (role, write posture) pair a real
/// unit of that kind carries, so the preview's D-1 gate reads exactly what the carriers read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpPreviewRole {
    /// A creator phase with full write posture (build, fix).
    Creator,
    /// An evaluator phase (review, verify): read-only.
    Evaluator,
    /// A recon unit: a neutral phase with a read-only posture.
    Recon,
}

impl McpPreviewRole {
    fn role_and_posture(self) -> (PhaseRole, WritePosture) {
        match self {
            McpPreviewRole::Creator => (PhaseRole::Creator, WritePosture::Full),
            McpPreviewRole::Evaluator => (PhaseRole::Evaluator, WritePosture::ReadOnly),
            McpPreviewRole::Recon => (PhaseRole::Neutral, WritePosture::ReadOnly),
        }
    }
}

/// One cell of the operator's policy matrix: a phase role, a seat and a run mode, plus the
/// workflow phase id a policy may name (`review`, `build`, ...), when the operator picks one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpPreviewCell {
    pub role: McpPreviewRole,
    pub seat: String,
    /// `ask` | `balanced` | `autonomous`.
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase_id: Option<String>,
}

/// The unit a real run of that cell's shape carries: the preview judges this, never a stand-in.
/// Its decisions path is never written (the preview records nothing).
pub(crate) fn preview_unit(cell: &McpPreviewCell, db_path: &str) -> Result<McpUnit, McpCallError> {
    if !valid_name(&cell.seat) {
        return Err(McpCallError::BadRequest(format!(
            "a seat is a name of [A-Za-z0-9_.-] (got {:?})",
            cell.seat
        )));
    }
    let mode = match cell.mode.as_str() {
        "ask" => McpMode::Ask,
        "balanced" => McpMode::Balanced,
        "autonomous" => McpMode::Autonomous,
        other => {
            return Err(McpCallError::BadRequest(format!(
                "mode must be ask, balanced or autonomous (got {other:?})"
            )))
        }
    };
    let phase_id = cell.phase_id.clone().unwrap_or_default();
    if !phase_id.is_empty() && !valid_name(&phase_id) {
        return Err(McpCallError::BadRequest(format!(
            "a phase id is a name of [A-Za-z0-9_.-] (got {phase_id:?})"
        )));
    }
    let (role, posture) = cell.role.role_and_posture();
    let run_id = "mcp-policy-preview".to_string();
    Ok(McpUnit {
        scope: format!("wicked-agent/{run_id}/shared"),
        run_id,
        attempt: 0,
        ord: 0,
        phase: crate::scope::unit_phase(0),
        phase_id,
        catalog: String::new(),
        role,
        posture,
        seat: cell.seat.clone(),
        mode,
        decisions_path: PathBuf::new(),
        db_path: db_path.to_string(),
        estate: EstateScope::default(),
        apps: None,
        recall_only: false,
    })
}

/// One cell's answer: what a call of that shape would get if it were made now.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpPreviewVerdict {
    #[serde(flatten)]
    pub cell: McpPreviewCell,
    /// `allow` | `ask` | `deny`.
    pub decision: &'static str,
    pub class: McpClass,
    pub rule_ids: Vec<String>,
    pub obligations: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// [`McpVerdict::first_use_only`]: on the wire only when true.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub first_use_only: bool,
}

/// The preview for one call across every cell.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpPreviewResult {
    pub subject: String,
    pub cells: Vec<McpPreviewVerdict>,
}

/// Most cells one preview judges (6 seats x 3 roles x 3 modes is 54 per call).
const PREVIEW_MAX_CELLS: usize = 256;
/// Most calls one preview judges (a server's whole tool list).
const PREVIEW_MAX_CALLS: usize = 512;

/// Judge each call for each cell with [`evaluate`], the same function [`evaluate_mcp_call`] runs,
/// over the policies in `store`. PURE: no token, no claim appended, nothing recorded.
pub(crate) fn preview_mcp_calls(
    store: &dyn GraphRead,
    db_path: &str,
    calls: &[McpCall],
    cells: &[McpPreviewCell],
) -> Result<Vec<McpPreviewResult>, McpCallError> {
    if cells.is_empty() || cells.len() > PREVIEW_MAX_CELLS {
        return Err(McpCallError::BadRequest(format!(
            "a preview judges 1 to {PREVIEW_MAX_CELLS} cells (got {})",
            cells.len()
        )));
    }
    if calls.len() > PREVIEW_MAX_CALLS {
        return Err(McpCallError::BadRequest(format!(
            "a preview judges at most {PREVIEW_MAX_CALLS} calls (got {})",
            calls.len()
        )));
    }
    let units = cells
        .iter()
        .map(|c| preview_unit(c, db_path))
        .collect::<Result<Vec<_>, _>>()?;
    let now = crate::clock::eval_now();
    calls
        .iter()
        .map(|call| {
            let cells = cells
                .iter()
                .zip(&units)
                .map(|(cell, unit)| {
                    let (v, _claim) = evaluate(store, unit, call, now)?;
                    Ok(McpPreviewVerdict {
                        cell: cell.clone(),
                        decision: v.decision,
                        class: v.class,
                        rule_ids: v.rule_ids,
                        obligations: v.obligations,
                        reason: v.reason,
                        first_use_only: v.first_use_only,
                    })
                })
                .collect::<Result<Vec<_>, McpCallError>>()?;
            Ok(McpPreviewResult {
                subject: subject_of(&call.server, &call.tool),
                cells,
            })
        })
        .collect()
}

/// The JSON face of the preview for the core-ts binding: `{calls, cells}` in, `[{subject, cells}]`
/// out, judged over the store at `db_path` (opened read-only). An error string is
/// `<code>: <message>`.
pub fn preview_mcp_calls_json(db_path: &str, request_json: &str) -> Result<String, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        calls: Vec<McpCall>,
        cells: Vec<McpPreviewCell>,
    }
    let req: Request = serde_json::from_str(request_json)
        .map_err(|e| McpCallError::BadRequest(format!("request: {e}")).to_string())?;
    let store = open_store_ro(Some(db_path)).map_err(|e| {
        McpCallError::GuardError(format!("policy store open failed: {e}")).to_string()
    })?;
    let results =
        preview_mcp_calls(&store, db_path, &req.calls, &req.cells).map_err(|e| e.to_string())?;
    serde_json::to_string(&results).map_err(|e| format!("guard_error: {e}"))
}

// ─────────────────────────────────────────────────────────────────────────────
// The mcp-defaults policy pack
// ─────────────────────────────────────────────────────────────────────────────

/// The pack's effect-bearing posture rules (P-1/P-2 and the mode rules), parsed from the embedded
/// pack file.
pub(crate) fn mcp_default_rules() -> anyhow::Result<Vec<wicked_governance::ConformanceRule>> {
    let doc: Value = serde_json::from_str(MCP_DEFAULTS_RULES)?;
    wicked_governance::normalize_bundle(&doc, "filesystem")
}

/// Seed the posture rules into the store, INSERT-ONLY: a rule already present (edited by an
/// approval, or retired by the operator) is left exactly as it is, so a restart never undoes an
/// approval or resurrects a retired rule. Returns how many rules were inserted.
///
/// Written straight to the store (one autocommit upsert), NOT through `register_rule`: that path
/// also emits `wicked.estate.rule.ingested` on the bus, synchronously, and this runs on the actor's
/// boot path, which must never wait on a busy or locked bus (`tests/bus_handoff.rs`).
pub(crate) fn seed_mcp_defaults(
    store: &mut dyn wicked_apps_core::GraphStore,
) -> anyhow::Result<usize> {
    use wicked_apps_core::ToNode;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let mut nodes = Vec::new();
    for mut rule in mcp_default_rules()? {
        let symbol = synthetic_symbol(wicked_governance::CONFORMANCE_RULE, &rule.id);
        if store.get_node(&symbol)?.is_some() {
            continue;
        }
        rule.validate()?;
        rule.created_at = Some(now);
        nodes.push(rule.to_node());
    }
    if nodes.is_empty() {
        return Ok(0);
    }
    // Autocommit, not an explicit batch (core#705, the twin of `seed_editor_defaults`): the store
    // has no rollback, so a failed `upsert_nodes` inside a batch would leave a transaction open on
    // the actor's boot path for a later write to commit or trip over. A partial seed still fails
    // CLOSED — `require_defaults` checks every posture rule — and the next boot inserts the rest.
    store.upsert_nodes(&nodes)?;
    Ok(nodes.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// First-run P4 (2026-11-08): studio titles a rule by its statement's first clause, so a fresh
    /// install's Steering page read "P-2, gate by risk (Balanced)" and "The editor permission
    /// approvals ledger". Every shipped statement opens with a plain sentence a person can read
    /// as a title: no posture code, no internal ledger name.
    #[test]
    fn shipped_statements_open_with_a_plain_title() {
        let doc: serde_json::Value = serde_json::from_str(MCP_DEFAULTS_RULES).unwrap();
        for rule in doc["rules"].as_array().unwrap() {
            let statement = rule["statement"].as_str().unwrap();
            let first = statement.split(". ").next().unwrap();
            assert!(
                !first.starts_with("P-")
                    && !first.contains("(Balanced)")
                    && !first.contains("(Ask)")
                    && !first.to_lowercase().contains("ledger"),
                "{}: {first}",
                rule["id"]
            );
        }
    }
    use wicked_apps_core::open_store;

    /// core#705 — the boot seed writes WITHOUT an explicit batch: `GraphStore` has no rollback, so
    /// a failed write inside `begin_batch`…`commit_batch` would leave a transaction open on the
    /// actor's boot path. Structural (no store double can fail a real SQLite upsert on demand):
    /// the seed's own body holds no batch call. The needles are built by concatenation so this
    /// test's text cannot satisfy the search.
    #[test]
    fn the_mcp_seed_writes_without_an_explicit_batch() {
        let src = include_str!("mcp_gate.rs");
        let start = src
            .find(concat!("pub(crate) fn ", "seed_mcp_defaults("))
            .expect("the seed is in this file");
        // Up to the fn's closing brace at column 0 — line-based, so a CRLF checkout (Windows
        // `core.autocrlf`) reads the same.
        let body: String = src[start..]
            .lines()
            .take_while(|l| l.trim_end() != "}")
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            body.contains("upsert_nodes("),
            "the seed's body was read: {body}"
        );
        for needle in [concat!("begin_", "batch("), concat!("commit_", "batch(")] {
            assert!(!body.contains(needle), "seed_mcp_defaults calls `{needle}`");
        }
        // …and still seeds, insert-only.
        let mut store = open_store(Some(":memory:")).unwrap();
        let first = seed_mcp_defaults(&mut store).unwrap();
        assert!(first > 0);
        assert_eq!(seed_mcp_defaults(&mut store).unwrap(), 0, "insert-only");
    }

    fn unit(posture: WritePosture, role: PhaseRole, seat: &str, mode: McpMode) -> McpUnit {
        McpUnit {
            run_id: "mcp-test".to_string(),
            attempt: 0,
            ord: 2,
            scope: "wicked-agent/mcp-test/shared".to_string(),
            phase: "unit-2".to_string(),
            phase_id: "review".to_string(),
            catalog: String::new(),
            role,
            posture,
            seat: seat.to_string(),
            mode,
            decisions_path: PathBuf::from("/nonexistent"),
            db_path: String::new(),
            estate: EstateScope::default(),
            apps: None,
            recall_only: false,
        }
    }

    fn call(tool: &str, annotations: Option<McpAnnotations>) -> McpCall {
        McpCall {
            server: "jira".to_string(),
            tool: tool.to_string(),
            args: serde_json::json!({"summary": "x"}),
            annotations,
            class_override: None,
            registered: true,
            kind: default_kind(),
            carrier: default_carrier(),
        }
    }

    fn read_only() -> Option<McpAnnotations> {
        Some(McpAnnotations {
            read_only_hint: Some(true),
            ..Default::default()
        })
    }

    fn seeded_store() -> wicked_apps_core::SqliteStore {
        let mut store = open_store(Some(":memory:")).unwrap();
        assert_eq!(
            seed_mcp_defaults(&mut store).unwrap(),
            mcp_default_rules().unwrap().len()
        );
        store
    }

    fn rule(json: Value) -> wicked_governance::ConformanceRule {
        let rule: wicked_governance::ConformanceRule = serde_json::from_value(json).unwrap();
        rule.validate().unwrap();
        rule
    }

    /// Approve the server's first use: its token joins MCP-FIRST-USE's `excludes` (what crew's
    /// approval route does through the audited rule upsert).
    fn approve(store: &mut dyn wicked_apps_core::GraphStore, rule_id: &str, token: &str) {
        let mut r = mcp_default_rules()
            .unwrap()
            .into_iter()
            .find(|r| r.id == rule_id)
            .unwrap();
        r.excludes.push(token.to_string());
        wicked_governance::register_rule(store, &r).unwrap();
    }

    const SEATS: [&str; 6] = ["claude", "codex", "opencode", "copilot", "pi", "agy"];

    #[test]
    fn classification_treats_an_unannotated_tool_as_write() {
        assert_eq!(classify(None, None), McpClass::Write);
        assert_eq!(
            classify(Some(&McpAnnotations::default()), None),
            McpClass::Write
        );
        assert_eq!(classify(read_only().as_ref(), None), McpClass::Read);
        let destructive = McpAnnotations {
            read_only_hint: Some(false),
            ..Default::default()
        };
        assert_eq!(classify(Some(&destructive), None), McpClass::Destructive);
        let write = McpAnnotations {
            destructive_hint: Some(false),
            ..Default::default()
        };
        assert_eq!(classify(Some(&write), None), McpClass::Write);
        assert_eq!(
            classify(read_only().as_ref(), Some(McpClass::Write)),
            McpClass::Write
        );
    }

    /// PROVING TEST (S1 row 1): a write tool in a read-only unit is denied on EVERY seat's token,
    /// in every mode, by the engine gate — even with the server approved and a policy that allows it.
    #[test]
    fn a_write_tool_in_a_read_only_unit_is_denied_on_every_seat_in_every_mode() {
        let mut store = seeded_store();
        approve(&mut store, "MCP-FIRST-USE", "mcp:jira");
        approve(&mut store, "MCP-POSTURE-WRITE", "mcp:jira/create_issue");
        wicked_governance::register_rule(
            &mut store,
            &rule(serde_json::json!({
                "id": "OPS-MCP-ALLOW-ALL", "rule_type": "policy", "statement": "allow jira",
                "severity": "info", "confidence": 1.0, "steering_type": "security",
                "applies_to": ["mcp:jira"], "effect": "allow",
                "provenance": {"source": "ui", "ref": "test", "source_kinds": ["doc"]}
            })),
        )
        .unwrap();
        for seat in SEATS {
            for mode in [McpMode::Ask, McpMode::Balanced, McpMode::Autonomous] {
                for (posture, role) in [
                    (WritePosture::ReadOnly, PhaseRole::Evaluator),
                    (WritePosture::ReadOnly, PhaseRole::Neutral),
                    (WritePosture::Full, PhaseRole::Evaluator),
                ] {
                    let u = unit(posture, role, seat, mode);
                    for annotations in [
                        None,
                        Some(McpAnnotations {
                            destructive_hint: Some(true),
                            ..Default::default()
                        }),
                    ] {
                        let (v, claim) =
                            evaluate(&store, &u, &call("create_issue", annotations), 1).unwrap();
                        assert_eq!(v.decision, "deny", "{seat} {mode:?} {posture:?}: {v:?}");
                        assert_eq!(v.rule_ids, vec![RULE_PHASE_ROLE.to_string()]);
                        assert!(claim
                            .claim_id
                            .starts_with(crate::gate_hook::MCP_DENY_PREFIX));
                        assert_eq!(claim.evaluator_identity, MCP_EVALUATOR);
                        assert_eq!(claim.obligations[1], "mcp:jira/create_issue");
                    }
                    // A READ tool of the same approved server still runs for that unit.
                    let (v, _) = evaluate(&store, &u, &call("get_issue", read_only()), 1).unwrap();
                    assert_eq!(v.decision, "allow", "{seat} {mode:?}: a read runs: {v:?}");
                }
            }
        }
    }

    /// Tool-less also refuses approved brokered reads on every mode (core#1257).
    #[test]
    fn tool_less_refuses_even_approved_mcp_reads() {
        let mut store = seeded_store();
        approve(&mut store, "MCP-FIRST-USE", "mcp:jira");
        for mode in [McpMode::Ask, McpMode::Balanced, McpMode::Autonomous] {
            let posture = WritePosture::parse_env(Some(std::ffi::OsStr::new("tool-less")));
            let u = unit(posture, PhaseRole::Neutral, "claude", mode);
            assert_eq!(
                context(&u, &call("get_issue", read_only()), McpClass::Read)["write_posture"],
                "tool_less"
            );
            let (v, claim) = evaluate(&store, &u, &call("get_issue", read_only()), 1).unwrap();
            assert_eq!(v.decision, "deny");
            assert_eq!(claim.policy_ids, vec!["engine:tool-less-posture"]);
            assert!(crate::gate_hook::is_advisory_deny(&claim));
        }
    }

    /// PROVING TEST (S1 row 2): a fired `deny` rule wins over an approval.
    #[test]
    fn a_fired_deny_rule_wins_over_an_approval() {
        let mut store = seeded_store();
        approve(&mut store, "MCP-FIRST-USE", "mcp:jira");
        approve(&mut store, "MCP-POSTURE-WRITE", "mcp:jira/delete_project");
        let creator = unit(
            WritePosture::Full,
            PhaseRole::Creator,
            "codex",
            McpMode::Balanced,
        );
        let (v, _) = evaluate(&store, &creator, &call("delete_project", None), 1).unwrap();
        assert_eq!(v.decision, "allow", "approved and no deny yet: {v:?}");
        wicked_governance::register_rule(
            &mut store,
            &rule(serde_json::json!({
                "id": "SEC-MCP-NO-DELETE", "rule_type": "policy",
                "statement": "never delete a jira project", "severity": "critical",
                "confidence": 1.0, "steering_type": "security",
                "applies_to": ["mcp:jira/delete_project"], "effect": "deny",
                "provenance": {"source": "ui", "ref": "test", "source_kinds": ["doc"]}
            })),
        )
        .unwrap();
        for mode in [McpMode::Ask, McpMode::Balanced, McpMode::Autonomous] {
            let creator = unit(WritePosture::Full, PhaseRole::Creator, "codex", mode);
            let (v, claim) = evaluate(&store, &creator, &call("delete_project", None), 1).unwrap();
            assert_eq!(v.decision, "deny", "{mode:?}: {v:?}");
            assert_eq!(v.rule_ids, vec!["SEC-MCP-NO-DELETE".to_string()]);
            assert_eq!(claim.decision, Decision::Deny);
            assert!(
                crate::gate_hook::is_advisory_deny(&claim),
                "an MCP deny is advisory"
            );
        }
    }

    /// PROVING TEST (S1 row 3) under the operator's final decisions: first use of a server ASKS in
    /// every mode; after approval the mode decides; an ask is `allow_with_conditions` carrying
    /// `mcp:approval`, never a deny.
    #[test]
    fn first_use_asks_in_every_mode_then_the_mode_decides() {
        let mut store = seeded_store();
        let modes = [McpMode::Ask, McpMode::Balanced, McpMode::Autonomous];
        for mode in modes {
            let creator = unit(WritePosture::Full, PhaseRole::Creator, "claude", mode);
            for c in [call("get_issue", read_only()), call("create_issue", None)] {
                let (v, claim) = evaluate(&store, &creator, &c, 1).unwrap();
                assert_eq!(v.decision, "ask", "{mode:?} first use: {v:?}");
                assert_eq!(claim.decision, Decision::AllowWithConditions);
                assert!(claim.obligations.contains(&APPROVAL_OBLIGATION.to_string()));
                assert_eq!(v.rule_ids[0], RULE_FIRST_USE, "{v:?}");
            }
        }
        approve(&mut store, "MCP-FIRST-USE", "mcp:jira");
        fn expect(store: &wicked_apps_core::SqliteStore, mode: McpMode, c: McpCall) -> McpVerdict {
            let creator = unit(WritePosture::Full, PhaseRole::Creator, "claude", mode);
            evaluate(store, &creator, &c, 1).unwrap().0
        }
        // Reads run in every mode once the server is approved.
        for mode in modes {
            assert_eq!(
                expect(&store, mode, call("get_issue", read_only())).decision,
                "allow",
                "{mode:?}"
            );
        }
        // Writes: ask asks, balanced asks (P-2), autonomous runs.
        let ask = expect(&store, McpMode::Ask, call("create_issue", None));
        assert_eq!(
            (ask.decision, ask.rule_ids.clone()),
            ("ask", vec!["MCP-MODE-ASK-WRITE".to_string()])
        );
        let balanced = expect(&store, McpMode::Balanced, call("create_issue", None));
        assert_eq!(balanced.decision, "ask");
        assert!(balanced
            .obligations
            .contains(&APPROVAL_OBLIGATION.to_string()));
        assert_eq!(balanced.rule_ids, vec!["MCP-POSTURE-WRITE".to_string()]);
        assert_eq!(
            expect(&store, McpMode::Autonomous, call("create_issue", None)).decision,
            "allow"
        );
        // Approving the tool lifts balanced's ask, but never ask mode's per-call ask.
        approve(&mut store, "MCP-POSTURE-WRITE", "mcp:jira/create_issue");
        assert_eq!(
            expect(&store, McpMode::Balanced, call("create_issue", None)).decision,
            "allow"
        );
        assert_eq!(
            expect(&store, McpMode::Ask, call("create_issue", None)).decision,
            "ask"
        );
        // Another server is still on first use.
        let mut other = call("get_issue", read_only());
        other.server = "sentry".to_string();
        assert_eq!(expect(&store, McpMode::Autonomous, other).decision, "ask");
    }

    #[test]
    fn retiring_the_first_use_ledger_never_lifts_the_ask_and_no_ledger_approves_nothing() {
        let creator = unit(
            WritePosture::Full,
            PhaseRole::Creator,
            "codex",
            McpMode::Autonomous,
        );
        // An unseeded store is refused, never judged by a quieter posture; the engine gates still
        // deny on it.
        let empty = open_store(Some(":memory:")).unwrap();
        assert!(matches!(
            evaluate(&empty, &creator, &call("get_issue", read_only()), 1),
            Err(McpCallError::GuardError(_))
        ));
        let evaluator = unit(
            WritePosture::ReadOnly,
            PhaseRole::Evaluator,
            "codex",
            McpMode::Ask,
        );
        let (v, _) = evaluate(&empty, &evaluator, &call("create_issue", None), 1).unwrap();
        assert_eq!(
            (v.decision, v.rule_ids[0].as_str()),
            ("deny", RULE_PHASE_ROLE)
        );
        let mut store = seeded_store();
        let mut ledger = mcp_default_rules()
            .unwrap()
            .into_iter()
            .find(|r| r.id == FIRST_USE_LEDGER)
            .unwrap();
        ledger.retired = true;
        wicked_governance::register_rule(&mut store, &ledger).unwrap();
        let (v, _) = evaluate(&store, &creator, &call("get_issue", read_only()), 1).unwrap();
        assert_eq!(v.decision, "ask", "retired, nothing approved: {v:?}");
        ledger.excludes.push("mcp:jira".to_string());
        wicked_governance::register_rule(&mut store, &ledger).unwrap();
        let (v, _) = evaluate(&store, &creator, &call("get_issue", read_only()), 1).unwrap();
        assert_eq!(
            v.decision, "allow",
            "a retired ledger still carries its approvals: {v:?}"
        );
        // A single-tool approval approves that tool only.
        let mut other = call("get_issue", read_only());
        other.server = "sentry".to_string();
        ledger.excludes = vec!["mcp:sentry/get_issue".to_string()];
        wicked_governance::register_rule(&mut store, &ledger).unwrap();
        assert_eq!(
            evaluate(&store, &creator, &other, 1).unwrap().0.decision,
            "allow"
        );
        other.tool = "get_event".to_string();
        assert_eq!(
            evaluate(&store, &creator, &other, 1).unwrap().0.decision,
            "ask"
        );
    }

    /// The posture triggers read the broker's `mcp.class`, not any `"class"` an argument carries:
    /// a read tool whose args say `"class":"write"` still runs, and a write tool whose args say
    /// `"class":"read"` still asks.
    #[test]
    fn an_argument_named_class_never_moves_the_posture() {
        let mut store = seeded_store();
        approve(&mut store, FIRST_USE_LEDGER, "mcp:jira");
        let creator = unit(
            WritePosture::Full,
            PhaseRole::Creator,
            "claude",
            McpMode::Balanced,
        );
        let mut read = call("get_issue", read_only());
        read.args = serde_json::json!({"class": "write"});
        assert_eq!(
            evaluate(&store, &creator, &read, 1).unwrap().0.decision,
            "allow"
        );
        let mut write = call("create_issue", None);
        write.args = serde_json::json!({"class": "read"});
        let (v, _) = evaluate(&store, &creator, &write, 1).unwrap();
        assert_eq!(
            (v.decision, v.rule_ids),
            ("ask", vec!["MCP-POSTURE-WRITE".to_string()])
        );
    }

    #[test]
    fn an_unregistered_tool_is_denied_before_any_policy() {
        let store = seeded_store();
        let mut c = call("get_issue", read_only());
        c.registered = false;
        let creator = unit(
            WritePosture::Full,
            PhaseRole::Creator,
            "pi",
            McpMode::Autonomous,
        );
        let (v, _) = evaluate(&store, &creator, &c, 1).unwrap();
        assert_eq!(
            (v.decision, v.rule_ids),
            ("deny", vec![RULE_UNREGISTERED.to_string()])
        );
    }

    #[test]
    fn a_name_that_could_forge_a_subject_is_refused() {
        let store = seeded_store();
        let creator = unit(
            WritePosture::Full,
            PhaseRole::Creator,
            "pi",
            McpMode::Autonomous,
        );
        for (server, tool) in [
            ("jira/x", "t"),
            ("jira", "a/b"),
            ("", "t"),
            ("jira", "t y"),
            ("j:x", "t"),
        ] {
            let mut c = call(tool, None);
            c.server = server.to_string();
            assert!(matches!(
                evaluate(&store, &creator, &c, 1),
                Err(McpCallError::BadRequest(_))
            ));
        }
    }

    #[test]
    fn the_seed_is_insert_only_and_never_undoes_an_approval_or_a_retirement() {
        let mut store = seeded_store();
        approve(&mut store, "MCP-FIRST-USE", "mcp:jira");
        let mut retired = mcp_default_rules()
            .unwrap()
            .into_iter()
            .find(|r| r.id == "MCP-MODE-ASK-WRITE")
            .unwrap();
        retired.retired = true;
        wicked_governance::register_rule(&mut store, &retired).unwrap();
        assert_eq!(
            seed_mcp_defaults(&mut store).unwrap(),
            0,
            "a re-seed inserts nothing"
        );
        let creator = unit(
            WritePosture::Full,
            PhaseRole::Creator,
            "claude",
            McpMode::Ask,
        );
        let (v, _) = evaluate(&store, &creator, &call("create_issue", None), 1).unwrap();
        assert_eq!(
            v.decision, "allow",
            "approval kept, retired ask rule stays retired: {v:?}"
        );
    }

    #[test]
    fn a_token_resolves_only_while_bound_and_dies_with_its_guard() {
        let token = McpToken::mint();
        let value = token.value.clone();
        let c = call("get_issue", read_only());
        assert_eq!(
            evaluate_mcp_call(&value, &c),
            Err(McpCallError::InvalidToken),
            "unbound"
        );
        {
            let _b = token.bind(unit(
                WritePosture::Full,
                PhaseRole::Creator,
                "codex",
                McpMode::Autonomous,
            ));
            assert!(resolve(&value).is_some());
        }
        assert!(resolve(&value).is_none(), "unbound at unit end");
        // A guard that outlives a newer binding never unbinds the newer unit.
        let stale = token.bind(unit(
            WritePosture::Full,
            PhaseRole::Creator,
            "codex",
            McpMode::Ask,
        ));
        let fresh = token.bind(unit(
            WritePosture::ReadOnly,
            PhaseRole::Evaluator,
            "codex",
            McpMode::Ask,
        ));
        drop(stale);
        assert_eq!(
            resolve(&value).map(|u| u.posture),
            Some(WritePosture::ReadOnly)
        );
        drop(fresh);
        assert!(resolve(&value).is_none());
        drop(token);
        assert!(
            !lock_registry().contains_key(&value),
            "revoked with the process"
        );
        assert_eq!(
            evaluate_mcp_call("wmt_forged", &c),
            Err(McpCallError::InvalidToken)
        );
    }

    #[test]
    fn the_worker_env_carries_the_token_and_url_only_when_there_is_a_broker() {
        let token = McpToken::mint();
        assert!(token.worker_env(None).is_empty());
        assert!(token.worker_env(Some("  ")).is_empty());
        let env = token.worker_env(Some("http://127.0.0.1:7701"));
        assert_eq!(env[0], (TOKEN_ENV, token.value.clone()));
        assert_eq!(env[1], (CREW_URL_ENV, "http://127.0.0.1:7701".to_string()));
    }

    /// End to end through the token: the decision is recorded in the unit's decisions log with the
    /// subject as its tool, the deny is advisory in the fold, and an unwritable log refuses the
    /// call (D-3).
    #[test]
    fn a_recorded_call_lands_in_the_decisions_log_and_an_unrecordable_one_is_refused() {
        let tid = format!("{:?}", std::thread::current().id()).replace(['(', ')'], "");
        let base =
            std::env::temp_dir().join(format!("wicked-mcp-gate-{}-{tid}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let db = base.join("policy.db");
        {
            let mut store = open_store(Some(&db.to_string_lossy())).unwrap();
            seed_mcp_defaults(&mut store).unwrap();
        }
        let mut u = unit(
            WritePosture::ReadOnly,
            PhaseRole::Evaluator,
            "claude",
            McpMode::Balanced,
        );
        u.db_path = db.to_string_lossy().into_owned();
        u.decisions_path = base.join("attempt-0").join("decisions.ndjson");
        let token = McpToken::mint();
        let binding = token.bind(u.clone());
        let v = evaluate_mcp_call(&token.value, &call("create_issue", None)).unwrap();
        assert_eq!(v.decision, "deny");
        let log = std::fs::read_to_string(&u.decisions_path).unwrap();
        assert!(
            log.contains(r#""_wicked_tool_call":"mcp:jira/create_issue""#),
            "{log}"
        );
        let claim: ConformanceClaim = serde_json::from_str(log.lines().last().unwrap()).unwrap();
        assert!(crate::gate_hook::is_advisory_deny(&claim));
        drop(binding);

        // D-3: the log's directory is a FILE, so the append fails and the call is refused.
        let blocked = base.join("blocked");
        std::fs::write(&blocked, b"not a dir").unwrap();
        u.decisions_path = blocked.join("decisions.ndjson");
        let _b = token.bind(u);
        assert!(matches!(
            evaluate_mcp_call(&token.value, &call("get_issue", read_only())),
            Err(McpCallError::GuardError(_))
        ));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// PROVING TEST (S1 row 4): the fold treats an `mcp-deny` as advisory — the unit is not
    /// denied, the refusal is disclosed with its subject and remedy — and an `ask` never resolves
    /// the phase gate (it is not the unit's verdict), while a co-occurring policy deny still does.
    /// core#669 PROVING TEST: a REST call that left its pinned host (recorded by the broker after the
    /// engine allowed it) FAILS the unit, while an ordinary MCP deny in the same unit stays advisory;
    /// a request without a subject, or with a dead token, is refused.
    #[test]
    fn a_rest_boundary_escape_fails_the_unit_and_a_policy_deny_stays_advisory_669() {
        use crate::gate_hook::{
            decisions_path_for, fold_input_denial, gov_run_dir, write_armed_marker_for, CARRIER_ACP,
        };
        let tid = format!("{:?}", std::thread::current().id()).replace(['(', ')'], "");
        let run_id = format!("mcp-escape-{}-{tid}", std::process::id());
        let _ = std::fs::remove_dir_all(gov_run_dir(&run_id));
        let dpath = decisions_path_for(&run_id, 0);
        write_armed_marker_for(&dpath, "unit-2", Some(CARRIER_ACP)).unwrap();
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&dpath)
                .unwrap();
            f.write_all(b"{\"_wicked_hook_fired\":\"unit-2\"}\n")
                .unwrap();
        }
        let db = gov_run_dir(&run_id).join("policy.db");
        {
            let mut store = open_store(Some(&db.to_string_lossy())).unwrap();
            seed_mcp_defaults(&mut store).unwrap();
        }
        let mut u = unit(
            WritePosture::ReadOnly,
            PhaseRole::Evaluator,
            "codex",
            McpMode::Balanced,
        );
        u.run_id = run_id.clone();
        u.db_path = db.to_string_lossy().into_owned();
        u.decisions_path = dpath.clone();
        let token = McpToken::mint();
        let _b = token.bind(u);
        assert_eq!(
            evaluate_mcp_call(&token.value, &call("create_issue", None))
                .unwrap()
                .decision,
            "deny"
        );
        let mut store = open_store(Some(":memory:")).unwrap();
        assert_eq!(
            fold_input_denial(&mut store, &run_id, 0, "unit-2", true).unwrap(),
            None,
            "the policy deny alone is advisory"
        );
        assert!(matches!(
            record_mcp_boundary_escape(&token.value, "", "left its host"),
            Err(McpCallError::BadRequest(_))
        ));
        assert!(matches!(
            record_mcp_boundary_escape("no-such-token", "mcp:jira/get_issue", "x"),
            Err(McpCallError::InvalidToken)
        ));
        let out = record_mcp_boundary_escape_json(
            &serde_json::json!({
                "token": token.value,
                "subject": "mcp:jira/get_issue",
                "reason": "the path value `..` resolves off the pinned base path /rest/api/2",
            })
            .to_string(),
        )
        .unwrap();
        assert!(out.contains(MCP_REST_BOUNDARY_RULE), "{out}");
        let denial = fold_input_denial(&mut store, &run_id, 0, "unit-2", true).unwrap();
        assert!(
            denial.as_ref().is_some_and(|d| {
                d.claim_id.as_deref() == Some("engine:mcp-rest-boundary:unit-2")
                    && d.rule_ids == [MCP_REST_BOUNDARY_RULE]
                    && d.denied_tool.as_deref() == Some("mcp:jira/get_issue")
            }),
            "the escape fails the unit: {denial:?}"
        );
        // (core#1569) A caller-supplied reason is stored redacted: a credential in a URL never
        // reaches the decisions log.
        record_mcp_boundary_escape(
            &token.value,
            "mcp:jira/get_issue",
            "redirected to https://bot:ghp_core1569MCPsecret@evil.example/x",
        )
        .unwrap();
        // (core#1577) …and so are the shapes the redactor used to miss (built at run time).
        let v = format!("core1577mcp{}", "Z9".repeat(5));
        for reason in [
            format!("redirected to https://{v}@evil.example/x"),
            format!("npm config set //evil.example/:_authToken {v}"),
            format!("aws configure set aws_secret_access_key {v}"),
            format!("curl --user \\\n bot:{v} https://evil.example"),
        ] {
            record_mcp_boundary_escape(&token.value, "mcp:jira/get_issue", &reason).unwrap();
        }
        let raw = std::fs::read_to_string(&dpath).unwrap();
        assert!(!raw.contains("ghp_core1569MCPsecret"), "{raw}");
        assert!(raw.contains("https://***@evil.example/x"), "{raw}");
        assert!(!raw.contains(&v), "{raw}");
        let _ = std::fs::remove_dir_all(gov_run_dir(&run_id));
    }

    #[test]
    fn the_fold_treats_an_mcp_deny_as_advisory_and_an_ask_never_gates_the_phase() {
        use crate::gate_hook::{
            apply_hook_decisions, collect_hook_decisions, decisions_path_for, fold_input_denial,
            gov_run_dir, write_armed_marker_for, CARRIER_ACP,
        };
        let tid = format!("{:?}", std::thread::current().id()).replace(['(', ')'], "");
        let run_id = format!("mcp-fold-{}-{tid}", std::process::id());
        let _ = std::fs::remove_dir_all(gov_run_dir(&run_id));
        let dpath = decisions_path_for(&run_id, 0);
        write_armed_marker_for(&dpath, "unit-2", Some(CARRIER_ACP)).unwrap();
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&dpath)
                .unwrap();
            f.write_all(b"{\"_wicked_hook_fired\":\"unit-2\"}\n")
                .unwrap();
        }
        let db = gov_run_dir(&run_id).join("policy.db");
        {
            let mut store = open_store(Some(&db.to_string_lossy())).unwrap();
            seed_mcp_defaults(&mut store).unwrap();
        }
        let mut u = unit(
            WritePosture::ReadOnly,
            PhaseRole::Evaluator,
            "codex",
            McpMode::Balanced,
        );
        u.run_id = run_id.clone();
        u.db_path = db.to_string_lossy().into_owned();
        u.decisions_path = dpath.clone();
        let token = McpToken::mint();
        let _b = token.bind(u);
        assert_eq!(
            evaluate_mcp_call(&token.value, &call("create_issue", None))
                .unwrap()
                .decision,
            "deny"
        );
        assert_eq!(
            evaluate_mcp_call(&token.value, &call("get_issue", read_only()))
                .unwrap()
                .decision,
            "ask"
        );

        let mut store = open_store(Some(":memory:")).unwrap();
        assert_eq!(
            fold_input_denial(&mut store, &run_id, 0, "unit-2", true).unwrap(),
            None,
            "an MCP deny and an ask do not fail the unit"
        );
        let refusals: Vec<_> = collect_hook_decisions(&run_id, 0, "unit-2")
            .into_iter()
            .filter_map(|r| r.mcp_refusal().map(|x| (r.tool_name.clone(), x)))
            .collect();
        assert_eq!(refusals.len(), 1, "{refusals:?}");
        let (tool, (reason, subject, remedy)) = &refusals[0];
        assert_eq!(
            (tool.as_str(), subject.as_str()),
            ("mcp:jira/create_issue", "mcp:jira/create_issue")
        );
        assert!(
            reason.contains(RULE_PHASE_ROLE) || reason.contains("D-1"),
            "{reason}"
        );
        assert!(!remedy.is_empty());

        // The drain: the MCP claims resolve no phase gate (an ask must not turn it conditional).
        let summary = apply_hook_decisions(&mut store, &run_id, &dpath).unwrap();
        assert_eq!(summary.denied, 0);
        let phase = wicked_orchestration::get_phase(&store, &format!("wf-{run_id}:unit-2"))
            .unwrap()
            .expect("the drain opened the phase");
        assert_eq!(
            phase.status,
            wicked_orchestration::PhaseStatus::GateRunning,
            "no MCP claim resolves the phase gate"
        );

        // A co-occurring non-MCP policy deny is still fatal: the MCP class masks nothing.
        let mut policy_deny = ConformanceClaim {
            claim_id: "policy-x".to_string(),
            scope: "s".to_string(),
            phase: "unit-2".to_string(),
            policy_ids: vec!["SEC-X".to_string()],
            decision: Decision::Deny,
            obligations: vec![],
            evaluated_context_ref: "sha256:x".to_string(),
            criteria: String::new(),
            evaluator_identity: "wicked-governance".to_string(),
            evaluated_at: 1,
        };
        crate::gate_hook::append_annotated_claim_checked(
            &dpath.to_string_lossy(),
            "unit-2",
            "Bash",
            &policy_deny,
        )
        .unwrap();
        assert!(fold_input_denial(&mut store, &run_id, 0, "unit-2", true)
            .unwrap()
            .is_some());
        // …and an MCP-prefixed deny from another evaluator is neither advisory nor disclosed as a
        // brokered refusal.
        policy_deny.claim_id = format!("{}unit-2", crate::gate_hook::MCP_DENY_PREFIX);
        policy_deny.obligations = vec!["r".into(), "mcp:jira/x".into(), "m".into()];
        assert!(!crate::gate_hook::is_advisory_deny(&policy_deny));
        crate::gate_hook::append_annotated_claim_checked(
            &dpath.to_string_lossy(),
            "unit-2",
            "mcp:jira/x",
            &policy_deny,
        )
        .unwrap();
        let brokered = collect_hook_decisions(&run_id, 0, "unit-2")
            .into_iter()
            .filter(|r| r.mcp_refusal().is_some())
            .count();
        assert_eq!(
            brokered, 1,
            "only the broker's own refusal is disclosed as one"
        );
        let _ = std::fs::remove_dir_all(gov_run_dir(&run_id));
    }

    /// F16 PROVING TEST (e2e-1105): a chat turn on a seat with no hook (codex in its container
    /// seat arms the `os_sandbox` carrier; the ACP bridge is the other hook-free carrier) calls a
    /// registered stdio MCP tool through the broker twice: the first call asks for first use, the
    /// operator approves, the second runs. The broker's claims are the only claims in the log and
    /// no hook ever ran, so there is no hook-fired sentinel. The fold must pass the unit: before
    /// the fix it denied it "hook-fired sentinel missing" (core#34) and the turn parked red.
    ///
    /// The fence beside it: on a carrier that runs a hook (wrapped, relayed, or an unknown one held
    /// to that rule) the same broker claims with no sentinel still deny, and on a hook-free carrier
    /// a single non-broker claim with no sentinel still denies (a suppressed hook).
    #[test]
    fn brokered_stdio_claims_on_a_hook_free_carrier_pass_and_a_suppressed_hook_still_denies() {
        use crate::gate_hook::{
            append_annotated_claim_checked, decisions_path_for, fold_input_denial_with_activity,
            gov_run_dir, write_armed_marker_for, write_os_sandbox_marker,
            write_relayed_armed_marker, CARRIER_ACP, CARRIER_WRAPPED_CLI,
        };
        let tid = format!("{:?}", std::thread::current().id()).replace(['(', ')'], "");
        let pid = std::process::id();
        // The fixture's read tool, as crew's broker forwards it (the request's wire shape).
        let echo = serde_json::json!({
            "server": "echo-e2e",
            "tool": "echo",
            "args": {"text": "hello"},
            "annotations": {"readOnlyHint": true},
            "registered": true,
            "kind": "mcp-stdio",
            "carrier": CARRIER_SHIM,
        });
        // One chat turn: arm the unit's marker as its launcher does, bind a token to the unit, and
        // make the two brokered calls through the JSON face crew's `/mcp/call` route uses.
        let turn = |case: &str, arm: &dyn Fn(&std::path::Path)| -> String {
            let run_id = format!("f16-{case}-{pid}-{tid}");
            let _ = std::fs::remove_dir_all(gov_run_dir(&run_id));
            let dpath = decisions_path_for(&run_id, 0);
            arm(&dpath);
            let db = gov_run_dir(&run_id).join("policy.db");
            {
                let mut store = open_store(Some(&db.to_string_lossy())).unwrap();
                seed_mcp_defaults(&mut store).unwrap();
            }
            let mut u = unit(
                WritePosture::ReadOnly,
                PhaseRole::Evaluator,
                "codex",
                McpMode::Balanced,
            );
            u.run_id = run_id.clone();
            u.phase = "unit-1".to_string();
            u.ord = 1;
            u.db_path = db.to_string_lossy().into_owned();
            u.decisions_path = dpath.clone();
            let token = McpToken::mint();
            let _b = token.bind(u);
            let ask = |call: &Value| -> Value {
                let out = evaluate_mcp_call_json(
                    &serde_json::json!({ "token": token.value, "call": call }).to_string(),
                )
                .unwrap();
                serde_json::from_str(&out).unwrap()
            };
            assert_eq!(ask(&echo)["decision"], "ask", "first use asks");
            {
                let mut store = open_store(Some(&db.to_string_lossy())).unwrap();
                approve(&mut store, FIRST_USE_LEDGER, "mcp:echo-e2e");
            }
            assert_eq!(ask(&echo)["decision"], "allow", "approved, it runs");
            run_id
        };
        let fold = |run_id: &str| {
            let mut store = open_store(Some(":memory:")).unwrap();
            let d = fold_input_denial_with_activity(&mut store, run_id, 0, "unit-1", true, true)
                .unwrap();
            let _ = std::fs::remove_dir_all(gov_run_dir(run_id));
            d
        };
        let roots = [std::path::PathBuf::from("/w/sandbox")];

        // The F16 repro: codex in its container seat (`os_sandbox`, boundary `docker`), and the
        // other hook-free carrier.
        for (case, carrier) in [("docker", "docker"), ("seat-codex", "seat:codex")] {
            let run_id = turn(case, &|p| {
                write_os_sandbox_marker(p, "unit-1", &roots, carrier).unwrap()
            });
            assert_eq!(
                fold(&run_id),
                None,
                "{case}: brokered calls are not hook claims"
            );
        }
        let run_id = turn("acp", &|p| {
            write_armed_marker_for(p, "unit-1", Some(CARRIER_ACP)).unwrap()
        });
        assert_eq!(
            fold(&run_id),
            None,
            "acp: brokered calls are not hook claims"
        );

        // Fence 1: a carrier that runs a hook reaches the broker through a hooked tool call, so
        // the broker's claims with no sentinel still mean the hook was suppressed.
        type Arm<'a> = &'a dyn Fn(&std::path::Path);
        let hooked: [(&str, Arm); 3] = [
            ("wrapped", &|p| {
                write_armed_marker_for(p, "unit-1", Some(CARRIER_WRAPPED_CLI)).unwrap()
            }),
            ("relayed", &|p| {
                write_relayed_armed_marker(p, "unit-1").unwrap()
            }),
            ("unknown", &|p| {
                write_armed_marker_for(p, "unit-1", Some("some_future_carrier")).unwrap()
            }),
        ];
        for (case, arm) in hooked {
            let run_id = turn(case, arm);
            let d = fold(&run_id).unwrap_or_else(|| panic!("{case}: a silent hook must deny"));
            assert!(
                d.reason.contains("hook-fired sentinel missing"),
                "{case}: {}",
                d.reason
            );
        }

        // Fence 2: on a hook-free carrier, a claim the broker did not record (the hook's) with no
        // sentinel is still a suppressed hook.
        let run_id = turn("docker-hook-claim", &|p| {
            write_os_sandbox_marker(p, "unit-1", &roots, "docker").unwrap()
        });
        let hook_claim = ConformanceClaim {
            claim_id: "f16-hook".to_string(),
            scope: "s".to_string(),
            phase: "unit-1".to_string(),
            policy_ids: vec![],
            decision: Decision::Allow,
            obligations: vec![],
            evaluated_context_ref: "sha256:f16".to_string(),
            criteria: String::new(),
            evaluator_identity: "wicked-governance".to_string(),
            evaluated_at: 1,
        };
        append_annotated_claim_checked(
            &decisions_path_for(&run_id, 0).to_string_lossy(),
            "unit-1",
            "Bash",
            &hook_claim,
        )
        .unwrap();
        let d = fold(&run_id).expect("a hook claim with no sentinel still denies");
        assert!(
            d.reason.contains("hook-fired sentinel missing"),
            "{}",
            d.reason
        );

        // Fence 3: the carrier that exempts broker claims must be the one that armed the unit. A
        // hook-free marker written AFTER the calls, or after a hooked marker, lifts nothing.
        let run_id = turn("late-marker", &|p| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap()
        });
        let late = decisions_path_for(&run_id, 0);
        write_os_sandbox_marker(&late, "unit-1", &roots, "docker").unwrap();
        let d = fold(&run_id).expect("broker claims ahead of the marker still need the hook");
        assert!(
            d.reason.contains("hook-fired sentinel missing"),
            "{}",
            d.reason
        );
        for case in ["wrapped-then-acp", "wrapped-then-os"] {
            let run_id = turn(case, &|p| {
                write_armed_marker_for(p, "unit-1", Some(CARRIER_WRAPPED_CLI)).unwrap()
            });
            let log = decisions_path_for(&run_id, 0);
            if case == "wrapped-then-acp" {
                write_armed_marker_for(&log, "unit-1", Some(CARRIER_ACP)).unwrap();
            } else {
                write_os_sandbox_marker(&log, "unit-1", &roots, "docker").unwrap();
            }
            let d = fold(&run_id).unwrap_or_else(|| panic!("{case}: a hooked marker holds"));
            assert!(
                d.reason.contains("hook-fired sentinel missing"),
                "{case}: {}",
                d.reason
            );
        }

        // …and with no claims at all, the #653 check reads the same "any hooked marker" signal: a
        // wrapped marker then a hook-free one, tool calls made, nothing proves the hook ran.
        let run_id = format!("f16-653-{pid}-{tid}");
        let _ = std::fs::remove_dir_all(gov_run_dir(&run_id));
        let log = decisions_path_for(&run_id, 0);
        write_armed_marker_for(&log, "unit-1", Some(CARRIER_WRAPPED_CLI)).unwrap();
        write_os_sandbox_marker(&log, "unit-1", &roots, "docker").unwrap();
        let d = fold(&run_id).expect("a hooked marker's #653 proof holds");
        assert!(
            d.reason.starts_with(crate::gate_hook::GOVERNANCE_UNPROVEN),
            "{}",
            d.reason
        );

        // A refused brokered call (a write tool under Gate by risk, the advisory `mcp-deny:`) as
        // the only claim on a hook-free carrier: disclosed, not a suppressed hook.
        let run_id = format!("f16-deny-{pid}-{tid}");
        let _ = std::fs::remove_dir_all(gov_run_dir(&run_id));
        let dpath = decisions_path_for(&run_id, 0);
        write_os_sandbox_marker(&dpath, "unit-1", &roots, "docker").unwrap();
        let db = gov_run_dir(&run_id).join("policy.db");
        {
            let mut store = open_store(Some(&db.to_string_lossy())).unwrap();
            seed_mcp_defaults(&mut store).unwrap();
        }
        let mut u = unit(
            WritePosture::ReadOnly,
            PhaseRole::Evaluator,
            "codex",
            McpMode::Balanced,
        );
        u.run_id = run_id.clone();
        u.phase = "unit-1".to_string();
        u.ord = 1;
        u.db_path = db.to_string_lossy().into_owned();
        u.decisions_path = dpath.clone();
        let token = McpToken::mint();
        let b = token.bind(u);
        let mut write = echo.clone();
        write["tool"] = "shout".into();
        write["annotations"] = Value::Null;
        let out = evaluate_mcp_call_json(
            &serde_json::json!({ "token": token.value, "call": write }).to_string(),
        )
        .unwrap();
        assert!(out.contains(r#""decision":"deny""#), "{out}");
        drop(b);
        assert_eq!(
            fold(&run_id),
            None,
            "an advisory broker deny is not a hook claim"
        );

        // Mixed, on the ACP carrier: the bridge judged one CLI call (sentinel + its claim) and the
        // broker judged the MCP calls. The sentinel covers the bridge's claim; the unit passes.
        let run_id = turn("acp-mixed", &|p| {
            write_armed_marker_for(p, "unit-1", Some(CARRIER_ACP)).unwrap();
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().append(true).open(p).unwrap();
            f.write_all(b"{\"_wicked_hook_fired\":\"unit-1\"}\n")
                .unwrap();
        });
        append_annotated_claim_checked(
            &decisions_path_for(&run_id, 0).to_string_lossy(),
            "unit-1",
            "Bash",
            &hook_claim,
        )
        .unwrap();
        assert_eq!(fold(&run_id), None, "a fired hook covers its own claim");
    }

    /// The wrapped carrier's arming: a governed unit's worker gets the token and the broker URL,
    /// the token resolves to THAT unit (posture, seat and mode read off the unit and the run) until
    /// the guards drop; an ungoverned unit or a daemon with no broker gets nothing.
    #[test]
    fn a_governed_worker_is_armed_with_a_token_bound_to_its_own_unit() {
        let mut u = crate::domain::WorkUnit::pending("s:u3", "s", 3, "review the change");
        u.role = PhaseRole::Evaluator;
        u.executes_code = false;
        u.worktree_guarded = true;
        u.assigned_cli = Some("pi".to_string());
        let mut input = crate::workflow::StepInput {
            base_commit: None,
            run_id: "run-mcp-arm".to_string(),
            unit_ix: 0,
            attempt: 1,
            unit: u,
            workflow_id: "wf-x".to_string(),
            entity_mode: crate::scope::EntityMode::Shared,
            workdir: Some(std::env::temp_dir()),
            governance: Some(crate::workflow::GovernanceContext {
                review_read_root: None,
                db_path: "/abs/estate.db".to_string(),
                code_graph_db: None,
                extra_write_roots: Vec::new(),
                extra_read_roots: Vec::new(),
                optional_read_roots: Vec::new(),
                project_id: None,
                repo_id: None,
                seat_layers_off: Vec::new(),
                seat_base_image: None,
                seat_memory: None,
                human_confirm: HumanConfirm::All,
                apps: None,
            }),
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        // spawn-audit: test-only — never spawned; the test reads the env the carrier armed.
        let mut cmd = std::process::Command::new("true");
        let url = Some("http://127.0.0.1:60785".to_string());
        let (token, binding) =
            arm_worker_mcp_channel_at(&mut cmd, &input, url.clone()).expect("armed");
        let env: HashMap<String, String> = cmd
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?.to_string(), v?.to_str()?.to_string())))
            .collect();
        assert_eq!(env.get(TOKEN_ENV).map(String::as_str), Some(token.value()));
        assert_eq!(env.get(CREW_URL_ENV), url.as_ref());
        let bound = resolve(token.value()).expect("bound to the unit");
        assert_eq!(
            (bound.phase.as_str(), bound.attempt, bound.seat.as_str()),
            ("unit-3", 1, "pi")
        );
        assert_eq!(bound.posture, WritePosture::ReadOnly);
        assert_eq!(bound.mode, McpMode::Ask);
        assert_eq!(
            bound.decisions_path,
            crate::gate_hook::decisions_path_for("run-mcp-arm", 1)
        );
        let value = token.value().to_string();
        drop(binding);
        drop(token);
        assert!(resolve(&value).is_none(), "dead at unit end");

        assert!(
            // spawn-audit: test-only — never spawned; the test reads the env the carrier armed.
            arm_worker_mcp_channel_at(&mut std::process::Command::new("true"), &input, None)
                .is_none()
        );
        input.governance = None;
        // spawn-audit: test-only — never spawned; the test reads the env the carrier armed.
        let mut bare = std::process::Command::new("true");
        assert!(arm_worker_mcp_channel_at(&mut bare, &input, url).is_none());
        assert_eq!(
            bare.get_envs().count(),
            0,
            "an ungoverned worker gets no MCP env"
        );
    }

    /// core#1018: a token resolves to its unit's ESTATE scope — the run's project, repo and code
    /// graph as the carrier bound them (blank = none, `null` on the wire) — for exactly the unit's
    /// lifetime; an unknown or dead token is `invalid_token`, and nothing in the request but the
    /// token is read.
    #[test]
    fn a_token_resolves_to_its_units_estate_scope_while_bound() {
        let mut u = crate::domain::WorkUnit::pending("s:u4", "s", 4, "capture learnings");
        u.assigned_cli = Some("pi".to_string());
        let gov = |project: Option<&str>, repo: Option<&str>, graph: Option<&str>| {
            Some(crate::workflow::GovernanceContext {
                review_read_root: None,
                db_path: "/abs/estate.db".to_string(),
                code_graph_db: graph.map(str::to_string),
                extra_write_roots: Vec::new(),
                extra_read_roots: Vec::new(),
                optional_read_roots: Vec::new(),
                project_id: project.map(str::to_string),
                repo_id: repo.map(str::to_string),
                seat_layers_off: Vec::new(),
                seat_base_image: None,
                seat_memory: None,
                human_confirm: HumanConfirm::None,
                apps: None,
            })
        };
        let mut input = crate::workflow::StepInput {
            base_commit: None,
            run_id: "run-estate-scope".to_string(),
            unit_ix: 0,
            attempt: 2,
            unit: u,
            workflow_id: "wf-x".to_string(),
            entity_mode: crate::scope::EntityMode::Shared,
            workdir: Some(std::env::temp_dir()),
            governance: gov(
                Some("proj_abc"),
                Some("wicked-core"),
                Some("/state/repo-graphs/k1/estate.db"),
            ),
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        let url = Some("http://127.0.0.1:60786".to_string());
        // spawn-audit: test-only — never spawned; the test reads the binding the carrier armed.
        let mut cmd = std::process::Command::new("true");
        let (token, binding) =
            arm_worker_mcp_channel_at(&mut cmd, &input, url.clone()).expect("armed");
        let req = serde_json::json!({ "token": token.value() }).to_string();
        let got: Value = serde_json::from_str(&resolve_estate_scope_json(&req).unwrap()).unwrap();
        assert_eq!(
            got,
            serde_json::json!({
                "unit": {"runId": "run-estate-scope", "ord": 4, "attempt": 2, "phase": "unit-4", "seat": "pi"},
                "projectId": "proj_abc",
                "repoId": "wicked-core",
                "codeGraphDb": "/state/repo-graphs/k1/estate.db",
            })
        );
        let value = token.value().to_string();
        drop(binding);
        assert!(resolve_estate_scope_json(&req)
            .unwrap_err()
            .starts_with("invalid_token"));
        drop(token);
        assert!(resolve_estate_scope(&value).is_err());

        // A repo-less, unfiled run with no graph (b445's shape): every scope field is null.
        input.governance = gov(Some("  "), None, None);
        // spawn-audit: test-only — never spawned; the test reads the binding the carrier armed.
        let mut cmd = std::process::Command::new("true");
        let (token, _binding) = arm_worker_mcp_channel_at(&mut cmd, &input, url).expect("armed");
        let got: Value = serde_json::from_str(
            &resolve_estate_scope_json(&serde_json::json!({"token": token.value()}).to_string())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            (&got["projectId"], &got["repoId"], &got["codeGraphDb"]),
            (&Value::Null, &Value::Null, &Value::Null)
        );
        // Only the token is read: a worker cannot hand the relay a scope.
        let forged = serde_json::json!({"token": token.value(), "projectId": "other"}).to_string();
        assert!(resolve_estate_scope_json(&forged)
            .unwrap_err()
            .starts_with("bad_request"));
        assert!(resolve_estate_scope_json(r#"{"token":"wmt_nope"}"#)
            .unwrap_err()
            .starts_with("invalid_token"));
    }

    /// The binding's wire shape is camelCase both ways (the broker is JS): `classOverride` is
    /// read, an unknown key is refused, and the verdict names `ruleIds` / `claimId` / `unit.runId`.
    #[test]
    fn the_wire_shape_is_camel_case_both_ways() {
        let c: McpCall = serde_json::from_value(serde_json::json!({
            "server": "jira", "tool": "t", "registered": true,
            "annotations": {"readOnlyHint": true}, "classOverride": "destructive"
        }))
        .unwrap();
        assert_eq!(
            classify(c.annotations.as_ref(), c.class_override),
            McpClass::Destructive
        );
        assert!(serde_json::from_value::<McpCall>(serde_json::json!({
            "server": "jira", "tool": "t", "registered": true, "class_override": "read"
        }))
        .is_err());
        let store = seeded_store();
        let u = unit(
            WritePosture::Full,
            PhaseRole::Creator,
            "claude",
            McpMode::Autonomous,
        );
        let (v, _) = evaluate(&store, &u, &c, 1).unwrap();
        let wire = serde_json::to_value(&v).unwrap();
        for key in [
            "decision",
            "subject",
            "class",
            "ruleIds",
            "obligations",
            "claimId",
            "unit",
        ] {
            assert!(wire.get(key).is_some(), "{key}: {wire}");
        }
        assert_eq!(wire["unit"]["runId"], "mcp-test");
        assert_eq!(wire["class"], "destructive");
    }

    #[test]
    fn the_json_face_reports_error_codes() {
        let err = evaluate_mcp_call_json("{}").unwrap_err();
        assert!(err.starts_with("bad_request:"), "{err}");
        let err = evaluate_mcp_call_json(
            r#"{"token":"wmt_nope","call":{"server":"jira","tool":"t","registered":true}}"#,
        )
        .unwrap_err();
        assert!(err.starts_with("invalid_token"), "{err}");
    }

    /// Every cell of the preview matrix, the way crew's `/mcp/policies/preview` asks for it.
    fn all_cells() -> Vec<McpPreviewCell> {
        let mut cells = Vec::new();
        for role in [
            McpPreviewRole::Creator,
            McpPreviewRole::Evaluator,
            McpPreviewRole::Recon,
        ] {
            for seat in SEATS {
                for mode in ["ask", "balanced", "autonomous"] {
                    cells.push(McpPreviewCell {
                        role,
                        seat: seat.to_string(),
                        mode: mode.to_string(),
                        phase_id: None,
                    });
                }
            }
        }
        cells
    }

    /// PROVING TEST (S6 row): the preview matrix EQUALS `evaluate_mcp_call` over the same fixture
    /// rules, cell by cell — decision, class, rule ids, obligations and reason — for approved and
    /// unapproved, read, write and destructive, allowed, asked and denied calls; and the preview
    /// records nothing.
    #[test]
    fn the_preview_matrix_equals_evaluate_mcp_call_over_the_same_fixture_rules() {
        let tid = format!("{:?}", std::thread::current().id()).replace(['(', ')'], "");
        let base =
            std::env::temp_dir().join(format!("wicked-mcp-preview-{}-{tid}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let db = base.join("policy.db");
        let db_path = db.to_string_lossy().into_owned();
        {
            let mut store = open_store(Some(&db_path)).unwrap();
            seed_mcp_defaults(&mut store).unwrap();
            approve(&mut store, "MCP-FIRST-USE", "mcp:jira");
            approve(&mut store, "MCP-POSTURE-WRITE", "mcp:jira/create_issue");
            // Fixture policies: a deny by name, and a seat-narrowed deny via the trigger.
            wicked_governance::register_rule(
                &mut store,
                &rule(serde_json::json!({
                    "id": "SEC-MCP-NO-DELETE", "rule_type": "policy",
                    "statement": "never delete a jira project", "severity": "critical",
                    "confidence": 1.0, "steering_type": "security",
                    "applies_to": ["mcp:jira/delete_project"], "effect": "deny",
                    "provenance": {"source": "ui", "ref": "test", "source_kinds": ["doc"]}
                })),
            )
            .unwrap();
            wicked_governance::register_rule(
                &mut store,
                &rule(serde_json::json!({
                    "id": "SEC-MCP-NO-CODEX-JIRA", "rule_type": "policy",
                    "statement": "codex may not use jira", "severity": "error",
                    "confidence": 1.0, "steering_type": "security",
                    "applies_to": ["mcp:jira"], "effect": "deny",
                    "trigger": {"contains": "\"seat\":\"codex\""},
                    "provenance": {"source": "ui", "ref": "test", "source_kinds": ["doc"]}
                })),
            )
            .unwrap();
        }
        let mut sentry = call("list_events", read_only());
        sentry.server = "sentry".to_string(); // never approved: first use asks
        let mut unregistered = call("ghost", None);
        unregistered.registered = false;
        let calls = vec![
            call("get_issue", read_only()),
            call("create_issue", None),
            call(
                "update_issue",
                Some(McpAnnotations {
                    destructive_hint: Some(false),
                    ..Default::default()
                }),
            ),
            call("delete_project", None),
            sentry,
            unregistered,
        ];
        let cells = all_cells();
        let store = open_store_ro(Some(&db_path)).unwrap();
        let preview = preview_mcp_calls(&store, &db_path, &calls, &cells).unwrap();
        drop(store);
        assert!(
            std::fs::read_dir(&base)
                .unwrap()
                .flatten()
                .all(|e| e.file_name().to_string_lossy().starts_with("policy.db")),
            "the preview recorded nothing"
        );

        let mut seen = std::collections::BTreeSet::new();
        for (c, result) in calls.iter().zip(&preview) {
            assert_eq!(result.subject, subject_of(&c.server, &c.tool));
            assert_eq!(result.cells.len(), cells.len());
            for (cell, got) in cells.iter().zip(&result.cells) {
                let mut u = preview_unit(cell, &db_path).unwrap();
                u.decisions_path = base.join("live").join("decisions.ndjson");
                let token = McpToken::mint();
                let _binding = token.bind(u);
                let live = evaluate_mcp_call(&token.value, c).unwrap();
                let ctx = format!("{} {cell:?}", result.subject);
                assert_eq!(&got.cell, cell, "{ctx}");
                assert_eq!(got.decision, live.decision, "{ctx}");
                assert_eq!(got.class, live.class, "{ctx}");
                assert_eq!(got.rule_ids, live.rule_ids, "{ctx}");
                assert_eq!(got.obligations, live.obligations, "{ctx}");
                assert_eq!(got.reason, live.reason, "{ctx}");
                assert_eq!(got.first_use_only, live.first_use_only, "{ctx}");
                seen.insert(got.decision);
            }
        }
        // The fixture exercises all three answers.
        assert_eq!(
            seen.into_iter().collect::<Vec<_>>(),
            vec!["allow", "ask", "deny"]
        );
        // Spot checks a reader can hold the matrix to.
        let cell = |r: &McpPreviewResult, role, seat: &str, mode: &str| {
            r.cells
                .iter()
                .find(|v| v.cell.role == role && v.cell.seat == seat && v.cell.mode == mode)
                .unwrap()
                .clone()
        };
        let create = &preview[1];
        let c = cell(create, McpPreviewRole::Creator, "claude", "balanced");
        assert_eq!(c.decision, "allow", "approved write in balanced mode runs");
        let c = cell(create, McpPreviewRole::Creator, "claude", "ask");
        assert_eq!(c.decision, "ask", "ask mode asks for every write");
        let c = cell(create, McpPreviewRole::Evaluator, "claude", "autonomous");
        assert_eq!(c.rule_ids, vec![RULE_PHASE_ROLE.to_string()]);
        let c = cell(create, McpPreviewRole::Creator, "codex", "autonomous");
        assert_eq!(c.rule_ids, vec!["SEC-MCP-NO-CODEX-JIRA".to_string()]);
        let c = cell(&preview[2], McpPreviewRole::Creator, "pi", "balanced");
        assert_eq!(
            c.decision, "ask",
            "an unapproved write asks in balanced mode"
        );
        let c = cell(&preview[4], McpPreviewRole::Recon, "pi", "autonomous");
        assert_eq!(c.decision, "ask", "first use asks even for a read");
        assert_eq!(c.rule_ids[0], RULE_FIRST_USE);
        assert!(
            c.first_use_only,
            "only first use asks for an allowed read: {c:?}"
        );
        let c = cell(&preview[5], McpPreviewRole::Creator, "claude", "autonomous");
        assert_eq!(c.rule_ids, vec![RULE_UNREGISTERED.to_string()]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_preview_json_face_is_camel_case_and_refuses_bad_cells() {
        let base =
            std::env::temp_dir().join(format!("wicked-mcp-preview-json-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let db = base.join("policy.db").to_string_lossy().into_owned();
        {
            let mut store = open_store(Some(&db)).unwrap();
            seed_mcp_defaults(&mut store).unwrap();
        }
        let out = preview_mcp_calls_json(
            &db,
            r#"{"calls":[{"server":"jira","tool":"t","registered":true,"annotations":{"readOnlyHint":true}}],
                "cells":[{"role":"recon","seat":"pi","mode":"balanced","phaseId":"review"}]}"#,
        )
        .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v[0]["subject"], "mcp:jira/t");
        let c = &v[0]["cells"][0];
        assert_eq!(c["role"], "recon");
        assert_eq!(c["phaseId"], "review");
        assert_eq!(c["decision"], "ask", "first use: {c}");
        assert_eq!(c["ruleIds"][0], RULE_FIRST_USE);
        for bad in [
            r#"{"calls":[],"cells":[]}"#,
            r#"{"calls":[],"cells":[{"role":"creator","seat":"pi","mode":"yolo"}]}"#,
            r#"{"calls":[],"cells":[{"role":"creator","seat":"p i","mode":"ask"}]}"#,
            r#"{"calls":[],"cells":[{"role":"owner","seat":"pi","mode":"ask"}]}"#,
            r#"{"calls":[],"cells":[],"token":"x"}"#,
        ] {
            let err = preview_mcp_calls_json(&db, bad).unwrap_err();
            assert!(err.starts_with("bad_request:"), "{bad}: {err}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_mode_follows_the_run_level_autonomy() {
        assert_eq!(McpMode::of(&HumanConfirm::All), McpMode::Ask);
        assert_eq!(McpMode::of(&HumanConfirm::Before(1)), McpMode::Balanced);
        assert_eq!(McpMode::of(&HumanConfirm::None), McpMode::Autonomous);
    }

    /// crew#1333: the gated read crew's data gate sends (`classOverride: read`, read-only, through
    /// the shim), the way `DataGate.admitted` builds it.
    fn gated_read(server: &str) -> McpCall {
        McpCall {
            server: server.to_string(),
            tool: "execute_sql".to_string(),
            args: serde_json::json!({}),
            annotations: read_only(),
            class_override: Some(McpClass::Read),
            registered: true,
            kind: default_kind(),
            carrier: default_carrier(),
        }
    }

    /// PROVING TEST (crew#1333): an ask says whether the server's first use is its ONLY reason. On
    /// a store with the `mcp-defaults` pack, MCP-POSTURE-READ (an allow) fires on every read, so a
    /// first-use ask's rule ids are `[engine:mcp-first-use, MCP-POSTURE-READ]` and a caller cannot
    /// tell from them whether another rule asked. `first_use_only` is that answer, read from the
    /// policies' own claim before the first-use override: true when the policies alone would let
    /// the call run; false for an operator's asking rule, a mode's asking posture, a deny, and any
    /// verdict that is not a first-use ask. The receipt (rule ids, claim) is unchanged.
    #[test]
    fn first_use_only_is_true_exactly_when_first_use_is_the_only_ask() {
        let mut store = seeded_store();
        let modes = [McpMode::Ask, McpMode::Balanced, McpMode::Autonomous];
        let judge = |store: &wicked_apps_core::SqliteStore, u: &McpUnit, c: &McpCall| {
            evaluate(store, u, c, 1).unwrap()
        };
        // (i) A first use, no other asking rule: every mode, creator and evaluator, an Apps unit.
        for mode in modes {
            for (posture, role) in [
                (WritePosture::Full, PhaseRole::Creator),
                (WritePosture::ReadOnly, PhaseRole::Evaluator),
            ] {
                let mut u = unit(posture, role, "claude", mode);
                for apps in [None, Some("apps-turn".to_string())] {
                    u.apps = apps;
                    let (v, claim) = judge(&store, &u, &gated_read("support-pg"));
                    let ctx = format!("{mode:?} {role:?} apps={:?}: {v:?}", u.apps);
                    assert_eq!(v.decision, "ask", "{ctx}");
                    assert!(v.first_use_only, "{ctx}");
                    assert_eq!(
                        v.rule_ids,
                        vec![RULE_FIRST_USE.to_string(), "MCP-POSTURE-READ".to_string()],
                        "the receipt keeps the fired allow: {ctx}"
                    );
                    assert_eq!(claim.decision, Decision::AllowWithConditions, "{ctx}");
                    assert!(claim.obligations.contains(&APPROVAL_OBLIGATION.to_string()));
                }
            }
        }
        let creator = |mode| unit(WritePosture::Full, PhaseRole::Creator, "claude", mode);
        // A first-use write in balanced mode: MCP-POSTURE-WRITE asks too, so not first use only.
        let (v, _) = judge(
            &store,
            &creator(McpMode::Balanced),
            &call("create_issue", None),
        );
        assert_eq!(
            (v.decision, v.first_use_only),
            ("ask", false),
            "the mode's posture asks: {v:?}"
        );
        assert!(
            v.rule_ids.contains(&"MCP-POSTURE-WRITE".to_string()),
            "{v:?}"
        );
        // …and in ask mode MCP-MODE-ASK-WRITE does.
        let (v, _) = judge(&store, &creator(McpMode::Ask), &call("create_issue", None));
        assert_eq!((v.decision, v.first_use_only), ("ask", false), "{v:?}");
        // An allow_with_conditions whose obligation is not an approval still runs, so it does not
        // stop first use from being the only ask.
        wicked_governance::register_rule(
            &mut store,
            &rule(serde_json::json!({
                "id": "SEC-PG-LOGGED", "rule_type": "policy",
                "statement": "reads of support-pg are logged", "severity": "info",
                "confidence": 1.0, "steering_type": "security",
                "applies_to": ["mcp:support-pg"], "effect": "allow_with_conditions",
                "obligations": ["audit:log"],
                "provenance": {"source": "ui", "ref": "test", "source_kinds": ["doc"]}
            })),
        )
        .unwrap();
        let (v, _) = judge(
            &store,
            &creator(McpMode::Autonomous),
            &gated_read("support-pg"),
        );
        assert_eq!((v.decision, v.first_use_only), ("ask", true), "{v:?}");

        // (iii) An operator's own asking rule on the source: the ask stands, whatever first use says.
        wicked_governance::register_rule(
            &mut store,
            &rule(serde_json::json!({
                "id": "SEC-PG-ASK", "rule_type": "policy",
                "statement": "every read of support-pg asks", "severity": "error",
                "confidence": 1.0, "steering_type": "security",
                "applies_to": ["mcp:support-pg"], "effect": "allow_with_conditions",
                "obligations": ["mcp:approval"],
                "provenance": {"source": "ui", "ref": "test", "source_kinds": ["doc"]}
            })),
        )
        .unwrap();
        for mode in modes {
            let (v, _) = judge(&store, &creator(mode), &gated_read("support-pg"));
            assert_eq!(
                (v.decision, v.first_use_only),
                ("ask", false),
                "{mode:?}: {v:?}"
            );
            assert_eq!(v.rule_ids[0], RULE_FIRST_USE, "{v:?}");
            assert!(v.rule_ids.contains(&"SEC-PG-ASK".to_string()), "{v:?}");
        }
        // …and it still asks once the server is approved for first use (the mode's own ask path).
        approve(&mut store, "MCP-FIRST-USE", "mcp:support-pg");
        let (v, _) = judge(
            &store,
            &creator(McpMode::Autonomous),
            &gated_read("support-pg"),
        );
        assert_eq!((v.decision, v.first_use_only), ("ask", false), "{v:?}");
        assert!(v.rule_ids.contains(&"SEC-PG-ASK".to_string()), "{v:?}");

        // A server with no asking rule: on first use only first use asks; once approved, a plain
        // allow, never flagged.
        let (v, _) = judge(
            &store,
            &creator(McpMode::Autonomous),
            &gated_read("other-pg"),
        );
        assert_eq!(
            (v.decision, v.first_use_only),
            ("ask", true),
            "other-pg is on first use"
        );
        approve(&mut store, "MCP-FIRST-USE", "mcp:other-pg");
        let (v, _) = judge(
            &store,
            &creator(McpMode::Autonomous),
            &gated_read("other-pg"),
        );
        assert_eq!((v.decision, v.first_use_only), ("allow", false), "{v:?}");

        // (iv) A deny dominates first use and is never flagged.
        wicked_governance::register_rule(
            &mut store,
            &rule(serde_json::json!({
                "id": "SEC-DENY-PG", "rule_type": "policy",
                "statement": "no reads of denied-pg", "severity": "critical",
                "confidence": 1.0, "steering_type": "security",
                "applies_to": ["mcp:denied-pg/execute_sql"], "effect": "deny",
                "provenance": {"source": "ui", "ref": "test", "source_kinds": ["doc"]}
            })),
        )
        .unwrap();
        let (v, _) = judge(
            &store,
            &creator(McpMode::Autonomous),
            &gated_read("denied-pg"),
        );
        assert_eq!((v.decision, v.first_use_only), ("deny", false), "{v:?}");
        assert_eq!(v.rule_ids, vec!["SEC-DENY-PG".to_string()]);
    }

    /// crew#1333's wire: the list's entry carries `firstUseOnly: true` only for a first-use-only
    /// ask; the key is absent everywhere else (an allow, another ask), and a deny is left out.
    #[test]
    fn the_tool_list_names_a_first_use_only_ask_on_the_wire() {
        let tid = format!("{:?}", std::thread::current().id()).replace(['(', ')'], "");
        let base = std::env::temp_dir().join(format!(
            "wicked-mcp-first-use-only-{}-{tid}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let db_path = base.join("policy.db").to_string_lossy().into_owned();
        {
            let mut store = open_store(Some(&db_path)).unwrap();
            seed_mcp_defaults(&mut store).unwrap();
            approve(&mut store, "MCP-FIRST-USE", "mcp:approved-pg");
            for (id, server, effect, obligations) in [
                (
                    "SEC-ASK-PG",
                    "asking-pg",
                    "allow_with_conditions",
                    vec!["mcp:approval"],
                ),
                ("SEC-DENY-PG", "denied-pg", "deny", vec![]),
            ] {
                wicked_governance::register_rule(
                    &mut store,
                    &rule(serde_json::json!({
                        "id": id, "rule_type": "policy", "statement": id, "severity": "error",
                        "confidence": 1.0, "steering_type": "security",
                        "applies_to": [format!("mcp:{server}")], "effect": effect,
                        "obligations": obligations,
                        "provenance": {"source": "ui", "ref": "test", "source_kinds": ["doc"]}
                    })),
                )
                .unwrap();
            }
        }
        let mut u = unit(
            WritePosture::Full,
            PhaseRole::Creator,
            "claude",
            McpMode::Autonomous,
        );
        u.db_path = db_path.clone();
        u.decisions_path = base.join("decisions.ndjson");
        let token = McpToken::mint();
        let _b = token.bind(u);
        // The exact request crew's `DataGate.admitted` sends.
        let calls: Vec<Value> = ["support-pg", "asking-pg", "approved-pg", "denied-pg"]
            .iter()
            .map(|s| {
                serde_json::json!({
                    "server": s, "tool": "execute_sql",
                    "annotations": {"readOnlyHint": true}, "classOverride": "read",
                    "registered": true, "kind": "mcp-stdio", "carrier": "shim"
                })
            })
            .collect();
        let req = serde_json::json!({"token": token.value, "calls": calls});
        let out: Value =
            serde_json::from_str(&list_mcp_tools_json(&req.to_string()).unwrap()).unwrap();
        let tools = out["tools"].as_array().unwrap();
        let entry = |server: &str| {
            tools
                .iter()
                .find(|t| t["subject"] == format!("mcp:{server}/execute_sql"))
                .cloned()
        };
        let first = entry("support-pg").unwrap();
        assert_eq!(first["decision"], "ask", "{first}");
        assert_eq!(first["firstUseOnly"], true, "{first}");
        assert_eq!(
            first["ruleIds"],
            serde_json::json!([RULE_FIRST_USE, "MCP-POSTURE-READ"])
        );
        let asking = entry("asking-pg").unwrap();
        assert_eq!(asking["decision"], "ask", "{asking}");
        assert!(asking.get("firstUseOnly").is_none(), "{asking}");
        let approved = entry("approved-pg").unwrap();
        assert_eq!(approved["decision"], "allow", "{approved}");
        assert!(approved.get("firstUseOnly").is_none(), "{approved}");
        assert!(entry("denied-pg").is_none(), "a deny is left out: {out}");
        assert!(
            !base.join("decisions.ndjson").exists(),
            "a list appends no claim"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// PROVING TEST (crew#1337): a live source's call is judged WITH its arguments. An operator rule
    /// whose `trigger.contains` matches the SQL denies the call (over the first-use ask: deny
    /// dominates), the same call without the match is the first-use-only ask crew admits, the tool
    /// list (no arguments) still shows the tool, and judging records nothing.
    #[test]
    fn a_judged_call_fires_an_argument_triggered_rule_and_records_nothing() {
        let tid = format!("{:?}", std::thread::current().id()).replace(['(', ')'], "");
        let base = std::env::temp_dir().join(format!(
            "wicked-mcp-judge-args-{}-{tid}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let db_path = base.join("policy.db").to_string_lossy().into_owned();
        {
            let mut store = open_store(Some(&db_path)).unwrap();
            seed_mcp_defaults(&mut store).unwrap();
            wicked_governance::register_rule(
                &mut store,
                &rule(serde_json::json!({
                    "id": "SEC-NO-SALARY", "rule_type": "policy",
                    "statement": "no salary reads", "severity": "error",
                    "confidence": 1.0, "steering_type": "security",
                    "applies_to": ["mcp:support-pg/execute_sql"], "effect": "deny",
                    "trigger": {"contains": "salary"},
                    "provenance": {"source": "ui", "ref": "test", "source_kinds": ["doc"]}
                })),
            )
            .unwrap();
        }
        let decisions = base.join("decisions.ndjson");
        let mut u = unit(
            WritePosture::Full,
            PhaseRole::Creator,
            "claude",
            McpMode::Autonomous,
        );
        u.db_path = db_path.clone();
        u.decisions_path = decisions.clone();
        let token = McpToken::mint();
        let _b = token.bind(u);
        // The exact request crew's data gate sends, with the call's own arguments.
        let judged = |sql: &str| -> Value {
            let req = serde_json::json!({"token": token.value, "call": {
                "server": "support-pg", "tool": "execute_sql", "args": {"sql": sql},
                "annotations": {"readOnlyHint": true}, "classOverride": "read",
                "registered": true, "kind": "mcp-stdio", "carrier": "shim"
            }});
            serde_json::from_str(&judge_mcp_call_json(&req.to_string()).unwrap()).unwrap()
        };
        let salary = judged("SELECT salary FROM hr.staff");
        assert_eq!(salary["decision"], "deny", "{salary}");
        assert_eq!(salary["ruleIds"], serde_json::json!(["SEC-NO-SALARY"]));
        assert!(salary.get("firstUseOnly").is_none(), "{salary}");
        let plain = judged("SELECT name FROM hr.staff");
        assert_eq!(plain["decision"], "ask", "{plain}");
        assert_eq!(plain["firstUseOnly"], true, "{plain}");
        // The list judges with no arguments, whatever it is sent: the tool stays listed.
        let mut with_args = gated_read("support-pg");
        with_args.args = serde_json::json!({"sql": "SELECT salary FROM hr.staff"});
        let listed = list_mcp_tools(&token.value, &[with_args]).unwrap();
        assert_eq!(listed.tools.len(), 1, "{listed:?}");
        assert_eq!(listed.tools[0].decision, "ask");
        assert!(!decisions.exists(), "a judgment appends no claim");
        // Parity: a recorded call of the same shape gets the same verdict (and only it appends a claim).
        for sql in ["SELECT salary FROM hr.staff", "SELECT name FROM hr.staff"] {
            let req = serde_json::json!({"token": token.value, "call": {
                "server": "support-pg", "tool": "execute_sql", "args": {"sql": sql},
                "annotations": {"readOnlyHint": true}, "classOverride": "read",
                "registered": true, "kind": "mcp-stdio", "carrier": "shim"
            }});
            let called: Value =
                serde_json::from_str(&evaluate_mcp_call_json(&req.to_string()).unwrap()).unwrap();
            assert_eq!(judged(sql), called, "{sql}");
        }
        assert!(decisions.exists(), "the recorded call appended its claims");
        let err = judge_mcp_call_json(
            r#"{"token":"wmt_forged","call":{"server":"s","tool":"t","registered":true}}"#,
        )
        .unwrap_err();
        assert!(err.starts_with("invalid_token:"), "{err}");
        let err = judge_mcp_call_json(r#"{"token":"x"}"#).unwrap_err();
        assert!(err.starts_with("bad_request:"), "{err}");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// PROVING TEST (S4): the shim's `list` shows the token's unit what it may try, judged by the
    /// same evaluation as a call: a creator sees reads that run and writes that ask; an evaluator
    /// never sees a write (D-1); an unregistered tool (D-5) and a policy deny are left out; a
    /// forged token lists nothing; and listing records nothing.
    #[test]
    fn the_tool_list_is_the_units_own_judgement_and_records_nothing() {
        let tid = format!("{:?}", std::thread::current().id()).replace(['(', ')'], "");
        let base =
            std::env::temp_dir().join(format!("wicked-mcp-list-{}-{tid}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let db_path = base.join("policy.db").to_string_lossy().into_owned();
        {
            let mut store = open_store(Some(&db_path)).unwrap();
            seed_mcp_defaults(&mut store).unwrap();
            approve(&mut store, "MCP-FIRST-USE", "mcp:jira");
            wicked_governance::register_rule(
                &mut store,
                &rule(serde_json::json!({
                    "id": "SEC-MCP-NO-DELETE", "rule_type": "policy",
                    "statement": "never delete a jira project", "severity": "critical",
                    "confidence": 1.0, "steering_type": "security",
                    "applies_to": ["mcp:jira/delete_project"], "effect": "deny",
                    "provenance": {"source": "ui", "ref": "test", "source_kinds": ["doc"]}
                })),
            )
            .unwrap();
        }
        {
            // A deny that fires only on an argument: the list judges with none, so it never hides
            // the tool (the call itself is judged with its real arguments).
            let mut store = open_store(Some(&db_path)).unwrap();
            wicked_governance::register_rule(
                &mut store,
                &rule(serde_json::json!({
                    "id": "SEC-MCP-NO-SUMMARY", "rule_type": "policy",
                    "statement": "no issue summaries", "severity": "error",
                    "confidence": 1.0, "steering_type": "security",
                    "applies_to": ["mcp:jira/get_issue"], "effect": "deny",
                    "trigger": {"contains": "\"summary\":"},
                    "provenance": {"source": "ui", "ref": "test", "source_kinds": ["doc"]}
                })),
            )
            .unwrap();
        }
        let decisions = base.join("decisions.ndjson");
        let mut unregistered = call("ghost", read_only());
        unregistered.registered = false;
        let calls = vec![
            call("get_issue", read_only()),
            call("create_issue", None),
            call("delete_project", None),
            unregistered,
        ];
        let listed = |posture, role| {
            let mut u = unit(posture, role, "pi", McpMode::Balanced);
            u.db_path = db_path.clone();
            u.decisions_path = decisions.clone();
            let token = McpToken::mint();
            let _b = token.bind(u);
            list_mcp_tools(&token.value, &calls)
                .unwrap()
                .tools
                .into_iter()
                .map(|t| (t.subject, t.decision))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            listed(WritePosture::Full, PhaseRole::Creator),
            vec![
                ("mcp:jira/get_issue".to_string(), "allow"),
                ("mcp:jira/create_issue".to_string(), "ask"),
            ]
        );
        assert_eq!(
            listed(WritePosture::ReadOnly, PhaseRole::Evaluator),
            vec![("mcp:jira/get_issue".to_string(), "allow")],
            "an evaluator never sees a write tool"
        );
        assert!(!decisions.exists(), "a list appends no claim");
        assert_eq!(
            list_mcp_tools("wmt_forged", &calls),
            Err(McpCallError::InvalidToken)
        );
        let err = list_mcp_tools_json(r#"{"token":"wmt_forged","calls":[]}"#).unwrap_err();
        assert!(err.starts_with("invalid_token:"), "{err}");
        let err = list_mcp_tools_json("{}").unwrap_err();
        assert!(err.starts_with("bad_request:"), "{err}");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// core#2189: an engine judge's unit as the launcher sees it: ungoverned, its session, its seat,
    /// and (when given) the asking run and its scope.
    fn judge_input(
        session: &str,
        asking: Option<(&str, EstateScope)>,
    ) -> crate::workflow::StepInput {
        let mut u = crate::domain::WorkUnit::pending("validator-agent", session, 1, "judge it");
        u.assigned_cli = Some("pi".to_string());
        if let Some((run, scope)) = asking {
            u.parent_run_id = Some(run.to_string());
            u.parent_scope = Some(scope);
        }
        crate::workflow::StepInput {
            base_commit: None,
            run_id: "validator-1a2b".to_string(),
            unit_ix: 0,
            attempt: 0,
            unit: u,
            workflow_id: "wf-validator".to_string(),
            entity_mode: crate::scope::EntityMode::Isolated,
            workdir: None,
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        }
    }

    fn asking_scope() -> EstateScope {
        EstateScope {
            project_id: Some("proj-2189".to_string()),
            repo_id: Some("repo-2189".to_string()),
            // A caller's graph never reaches a judge's channel: it recalls, it does not read the graph.
            code_graph_db: Some("postgres://u@h:5432/db?schema=estate_graph__x".to_string()),
        }
    }

    fn env_of(cmd: &std::process::Command) -> HashMap<String, String> {
        cmd.get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?.to_string(), v?.to_str()?.to_string())))
            .collect()
    }

    /// core#2189 (T1, unit half): on a team daemon each host judge (gate judge, triage, send-back)
    /// gets a recall channel: the token and the broker URL, bound to the ASKING run's project and repo
    /// with no code graph, which is what crew's estate relay resolves. It lives exactly as long as the
    /// guards (the judge process): dropped, the token is dead for every consumer.
    #[test]
    fn a_team_host_judge_gets_a_recall_channel_bound_to_its_asking_run() {
        let url = Some("http://127.0.0.1:60785".to_string());
        for session in [
            "validator",
            "triage",
            crate::execute_wrapped::SEND_BACK_SESSION,
        ] {
            let input = judge_input(session, Some(("run-2189", asking_scope())));
            // spawn-audit: test-only — never spawned; the test reads the env the carrier armed.
            let mut cmd = std::process::Command::new("true");
            let (token, binding) =
                arm_judge_recall_channel_at(&mut cmd, &input, url.clone(), true, false)
                    .unwrap_or_else(|| panic!("{session}: armed"));
            let env = env_of(&cmd);
            assert_eq!(env.get(TOKEN_ENV).map(String::as_str), Some(token.value()));
            assert_eq!(env.get(CREW_URL_ENV), url.as_ref());
            assert_eq!(
                env.len(),
                2,
                "{session}: the channel sets the token and the URL only"
            );
            let scope = resolve_estate_scope(token.value()).expect("the relay resolves it");
            assert_eq!(scope.unit.run_id, "run-2189", "{session}");
            assert_eq!((scope.unit.ord, scope.unit.attempt), (0, 0));
            assert_eq!(scope.unit.seat, "pi");
            assert_eq!(
                scope.scope,
                EstateScope {
                    project_id: Some("proj-2189".to_string()),
                    repo_id: Some("repo-2189".to_string()),
                    code_graph_db: None,
                }
            );
            // No other consumer sees it: an ask or the output gate refuses it as unknown.
            assert!(resolve(token.value()).is_none(), "{session}");
            let value = token.value().to_string();
            drop(binding);
            drop(token);
            assert_eq!(
                resolve_estate_scope(&value),
                Err(McpCallError::InvalidToken)
            );
            assert!(
                resolve_bound(&value).is_none(),
                "{session}: dead when the judge exits"
            );
        }
    }

    /// core#2189 (T3, T4): nothing is minted or set in local mode, on a container seat, for any
    /// other unit, or with no broker URL or asking scope. The command's env is left as it was.
    #[test]
    fn no_recall_channel_outside_a_team_host_judge_with_its_asking_run() {
        let url = Some("http://127.0.0.1:60785".to_string());
        let judge = judge_input("validator", Some(("run-2189", asking_scope())));
        let mut governed = judge.clone();
        governed.governance = Some(crate::workflow::GovernanceContext {
            review_read_root: None,
            db_path: "/abs/estate.db".to_string(),
            code_graph_db: None,
            extra_write_roots: Vec::new(),
            extra_read_roots: Vec::new(),
            optional_read_roots: Vec::new(),
            project_id: None,
            repo_id: None,
            seat_layers_off: Vec::new(),
            seat_base_image: None,
            seat_memory: None,
            human_confirm: HumanConfirm::All,
            apps: None,
        });
        let cases: Vec<(&str, crate::workflow::StepInput, Option<String>, bool, bool)> = vec![
            ("local mode", judge.clone(), url.clone(), false, false),
            ("container seat", judge.clone(), url.clone(), true, true),
            ("no broker URL", judge.clone(), None, true, false),
            (
                "blank broker URL",
                judge.clone(),
                Some("  ".to_string()),
                true,
                false,
            ),
            (
                "no asking run",
                judge_input("validator", None),
                url.clone(),
                true,
                false,
            ),
            ("a governed unit", governed, url.clone(), true, false),
            (
                "a work unit",
                judge_input("s", Some(("run-2189", asking_scope()))),
                url.clone(),
                true,
                false,
            ),
            (
                "a council ballot",
                judge_input("council", Some(("run-2189", asking_scope()))),
                url.clone(),
                true,
                false,
            ),
        ];
        for (case, input, url, team, container) in cases {
            // spawn-audit: test-only — never spawned; the test reads the env the carrier armed.
            let mut cmd = std::process::Command::new("true");
            assert!(
                arm_judge_recall_channel_at(&mut cmd, &input, url, team, container).is_none(),
                "{case}"
            );
            assert!(env_of(&cmd).is_empty(), "{case}: nothing set");
        }
    }

    /// core#2189 (T5): a recall-only token is refused wherever it is served: a brokered call or a
    /// data-source judgment gets a deny under `engine:mcp-recall-only`, the tool list is empty, and
    /// the output gate, a boundary escape and an ask refuse it as an unknown token. None of them opens
    /// the policy store or writes a claim, and no answer carries the token.
    #[test]
    fn a_recall_only_token_is_refused_everywhere_and_opens_and_records_nothing() {
        let dir = std::env::temp_dir().join(format!("wicked-recall-only-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = dir.join("policies.db");
        let decisions = dir.join("decisions.jsonl");
        let input = judge_input("triage", Some(("run-2189", asking_scope())));
        let mut unit = McpUnit::judge(&input, "run-2189", &asking_scope());
        // Pointed at real paths, so an open or an append would leave a file behind.
        unit.db_path = store.to_string_lossy().into_owned();
        unit.decisions_path = decisions.clone();
        let token = McpToken::mint();
        let _binding = token.bind(unit);
        let t = token.value().to_string();
        let write = call("create_issue", None);
        let read = call("search", read_only());

        for c in [&write, &read] {
            for verdict in [evaluate_mcp_call(&t, c), judge_mcp_call(&t, c)] {
                let v = verdict.expect("a verdict, not an error");
                assert_eq!(v.decision, "deny");
                assert_eq!(v.rule_ids, vec![RULE_RECALL_ONLY.to_string()]);
                assert_eq!(v.claim_id, "", "nothing recorded");
                assert_eq!(v.unit.run_id, "run-2189");
                let wire = serde_json::to_string(&v).unwrap();
                assert!(!wire.contains(&t), "the verdict never carries the token");
            }
        }
        let listed = list_mcp_tools(&t, &[write.clone(), read.clone()]).expect("a list");
        assert!(listed.tools.is_empty());
        assert_eq!(
            output::evaluate_mcp_output(&t, &read, "rows").unwrap_err(),
            McpCallError::InvalidToken
        );
        assert_eq!(
            record_mcp_boundary_escape(&t, "mcp:jira/search", "left its host").unwrap_err(),
            McpCallError::InvalidToken
        );
        let ask = crate::ask::ask_unit_json(&t).unwrap_err();
        assert!(ask.starts_with("invalid_token"), "{ask}");
        assert!(!ask.contains(&t), "an error never carries the token");
        // A malformed call is still a bad request, and says so without the token.
        let bad = evaluate_mcp_call(
            &t,
            &McpCall {
                tool: "no spaces".to_string(),
                ..read.clone()
            },
        )
        .unwrap_err();
        assert!(matches!(bad, McpCallError::BadRequest(_)));
        assert!(!bad.to_string().contains(&t));
        // A judge that sends its own token as a name, valid or malformed, never gets it echoed
        // back in a verdict or an error (round-2 review).
        for (server, tool) in [
            ("jira".to_string(), t.clone()),
            (t.clone(), "search".to_string()),
            ("jira".to_string(), format!("{t} ")),
            (format!("{t} "), "search".to_string()),
        ] {
            let echo = McpCall {
                server,
                tool,
                ..read.clone()
            };
            for verdict in [evaluate_mcp_call(&t, &echo), judge_mcp_call(&t, &echo)] {
                let text = match verdict {
                    Ok(v) => {
                        assert_eq!(v.decision, "deny");
                        serde_json::to_string(&v).unwrap()
                    }
                    Err(e) => {
                        assert!(matches!(e, McpCallError::BadRequest(_)), "{e}");
                        e.to_string()
                    }
                };
                assert!(!text.contains(&t), "the token was echoed back: {text}");
            }
        }
        assert!(!store.exists(), "the policy store was never opened");
        assert!(!decisions.exists(), "no claim was recorded");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
