//! EXECUTE — per unit: open an orchestration phase, walk it to the gate, evaluate governance, gate
//! it. Ported into COE from the retired wicked-agent (the deterministic stub path; the wrapped-CLI
//! path is a later phase). THE INVARIANT: the gate fires on EVERY unit; a `Deny` drives the phase to
//! `Rejected` through orchestration — never approved by any route (ADR-0003).

use serde::Serialize;
use wicked_apps_core::{
    synthetic_symbol, ConformanceClaim, Decision, GraphStore, Language, Location, Node, NodeKind,
    Span, ToNode, SYMBOL_SCHEME,
};
use wicked_governance::{conform, decide, decide_as, select_any};
use wicked_orchestration::{apply_event, apply_gate, get_phase, Event, Phase, PhaseStatus};

use crate::domain::{put_node, UnitDenial, WorkUnit};
use crate::scope::{resolve_scope, EntityMode};

/// Node-kind for a unit's recorded work output. Written for EVERY gated unit (usability review #1):
/// an approved unit's record carries the gated work product (`resolution: "resolved"`), a
/// rejected/failed unit's record carries whatever PARTIAL output existed at rejection plus the
/// structured denial (`resolution: "rejected"`) — so "view transcript" never dead-ends exactly when
/// the operator needs it. [`crate::domain::get_work_output`] still returns approved output ONLY;
/// the rejected record is read through [`crate::domain::get_unit_transcript`].
pub const WORK_OUTPUT: &str = "work_output";

/// Metadata key marking a work-output record's resolution: [`RESOLUTION_RESOLVED`] |
/// [`RESOLUTION_REJECTED`]. Absent on records written before the key existed — those were only
/// ever written on approval, so absence reads as resolved.
pub const RESOLUTION_KEY: &str = "resolution";
/// The unit's phase resolved approved — `output` is the gated work product.
pub const RESOLUTION_RESOLVED: &str = "resolved";
/// The unit was denied/failed — `output` (when present) is PARTIAL, never an approved artifact.
pub const RESOLUTION_REJECTED: &str = "rejected";
/// (core#791) An EARLIER attempt's output, read by attempt: a later attempt's record replaced it as
/// the unit's resolution record. Never approved work.
pub const RESOLUTION_SUPERSEDED: &str = "superseded";
/// (core#791) An attempt that ended without a resolution record of its own — cancelled, failed and
/// sent to triage/retry, or the latest attempt while its decision is still open. Never approved work.
pub const RESOLUTION_UNRESOLVED: &str = "unresolved";
/// (core#791) Node kind of a PER-ATTEMPT output record: every attempt that returns a step result
/// leaves one (keyed `(unit, attempt)`, written before the status branches), so a rework never
/// hides an earlier attempt and a `timed_out` / `cancelled` / `failed` attempt keeps its bytes.
/// The [`WORK_OUTPUT`] record stays the unit's ONE resolution record — what every engine read uses.
pub const WORK_OUTPUT_ATTEMPT: &str = "work_output_attempt";

/// The outcome of executing one unit — recorded back onto the unit node.
#[derive(Debug, Clone, Serialize)]
pub struct UnitOutcome {
    pub unit_id: String,
    pub ord: u32,
    pub assigned_cli: String,
    pub phase_id: String,
    pub phase_status: String,
    pub decision: Option<String>,
    pub claim_id: Option<String>,
    pub collection_scope: String,
    pub approved: bool,
    /// evaluator≠creator: the claim_id of the second governance pass (set only when approved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluator_claim_id: Option<String>,
    /// WHY the gate denied — the firing policies + decision — set only when NOT approved. The UI
    /// surfaces this as the run's "why it failed" explanation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denial_reason: Option<String>,
    /// The STRUCTURED twin of `denial_reason` (usability review #1): source layer, firing rule
    /// ids, recording claim id, denied tool. Set only when NOT approved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denial: Option<UnitDenial>,
    /// True when the denial originated from the input-governance hook (as opposed to a semantic
    /// verdict or evaluator deny). Hook vetoes MUST NOT be routed to HumanConfirmIf — an adversarial
    /// hook suppression can never escalate to human review; it hard-fails the run immediately.
    #[serde(default)]
    pub hook_denied: bool,
}

/// The outcome of the evaluator≠creator second-pass governance evaluation (ADR-0003 extension).
#[derive(Debug, Clone, Serialize)]
pub struct EvaluationOutcome {
    pub evaluator_identity: String,
    pub claim_id: String,
    pub decision: String,
    pub approved: bool,
    /// Ids of the policies APPLICABLE to this unit's eval phase. Empty ⇒ nothing applied and
    /// `approved` is a vacuous default-allow, not an enforced pass (FINDING-025).
    pub policies: Vec<String>,
}

/// Apply one unit's governance gate + writes given an **already-produced** `output`. The worker
/// produces `output` off-thread (no store handle); the actor calls this on the single-writer thread
/// to record it. THE INVARIANT: the gate fires on every unit; a `Deny` drives the phase to
/// `Rejected` through orchestration — never approved by any route (ADR-0003).
///
/// DENY-DOMINATES, side-effect-ordered (seam finding #2): `validator_denial` carries an
/// ALREADY-COMPUTED deny from the dual-validator layers (deterministic re-verify / agent judge) OR the
/// evaluator≠creator second pass. It is folded into the gate resolution BEFORE the phase resolves and
/// BEFORE any `work_output` is written, so a validator/evaluator deny drives the phase to `Rejected`
/// (persisting the hard `gate_decision` veto) and leaves NO APPROVED phase and NO approved
/// `work_output` to leak (the ADR-0003 violation this parameter closes) — the denied unit's record
/// is written flagged `resolution: "rejected"` instead, invisible to [`crate::domain::get_work_output`]
/// and readable only through [`crate::domain::get_unit_transcript`] (usability review #1).
/// `None` ⇒ governance decides alone (unchanged).
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_unit(
    store: &mut dyn GraphStore,
    unit: &WorkUnit,
    output: &str,
    workflow_id: &str,
    entity_mode: EntityMode,
    session_id: &str,
    validator_denial: Option<UnitDenial>,
    attempt: u32,
) -> anyhow::Result<UnitOutcome> {
    let assigned_cli = unit
        .assigned_cli
        .clone()
        .unwrap_or_else(|| "claude".to_string());
    let phase_name = crate::scope::unit_phase(unit.ord);
    // Each retry attempt uses a distinct phase_id so its state-machine events never collide with a
    // prior attempt's events (idempotency-key dedup would return "duplicate" → false apply).
    let phase_id = if attempt == 0 {
        format!("{workflow_id}:{phase_name}")
    } else {
        format!("{workflow_id}:{phase_name}:a{attempt}")
    };
    let collection_scope = resolve_scope(entity_mode, session_id, &unit.id);

    // 1. open the phase + walk it to GateRunning through the reducer.
    let phase = Phase::open(&phase_id, workflow_id, &phase_name);
    put_node(store, phase.to_node())?;
    advance_to_gate_running(store, &phase_id, attempt)?;

    // 2. the unit's governance context (the gate INPUT).
    let context = serde_json::json!({
        "phase": phase_name,
        "scope": collection_scope,
        "unit_id": unit.id,
        "description": unit.description,
        "assigned_cli": assigned_cli,
        "work": output,
    });

    // 3. governance SELECT + DECIDE → a ConformanceClaim. Select on the synthetic execution phase
    // AND the workflow phase id (FINDING-021); the claim keeps the canonical `unit-<ord>`.
    let phases = crate::scope::phase_aliases(&phase_name, unit.phase_id(), unit.catalog.as_deref());
    let selected = select_any(store, &collection_scope, &phases, &context)?;
    // Real wall-clock, not a base + unit index (FINDING-017): an audit record that cannot say
    // WHEN a decision was taken is not an audit record.
    let evaluated_at = crate::clock::eval_now();
    let mut claim: ConformanceClaim = decide(
        &selected,
        &collection_scope,
        &phase_name,
        &context,
        evaluated_at,
    );
    // M6/M7 recall→gate wiring (DES-OUTGOV-007): surface the applicable conformance ruleset as
    // obligations on the output claim — the same recall the standalone `output-gate-hook` does, but
    // fired IN-PROCESS on every governed unit so a run's claims carry (and persist) the ruleset the
    // output must conform to. In-process at the unit's real phase, so there is no separate-process
    // decisions-file phase-match (the `fold_input_denial` fail-open trap cannot apply here); and it
    // only APPENDS obligations — `decide`'s decision is unchanged, so deny/approve is untouched.
    // A WILDCARD query (recall EVERY applicable rule) — NOT the env-faceted `output_rule_query()`: the
    // in-process actor has no per-unit facet source, and reading process-global `WICKED_OUTPUT_*` here
    // would let a stray global export silently NARROW (fail-open) a unit's surfaced ruleset. The
    // over-broad wildcard is the fail-CLOSED direction (surface more, never fewer); facet narrowing
    // stays in the subprocess hook where the launcher scopes it per-run. Fail-CLOSED: a recall error
    // is a governance failure, never a silent skip.
    //
    // (DC-S1, DES-decision-capture §4.2.3) Still a wildcard on every facet but ONE: the projects
    // this run is filed in, read from the STORE's `crew.run` membership (the session id IS the
    // run id) — never from process env, so the leak above cannot happen. A project-scoped rule is
    // recalled only for a run in its project; an unfiled run gets the global rules alone. A store
    // error propagates (fail closed, never a silent narrowing).
    let rule_query = wicked_governance::RuleQuery {
        projects: crate::project::member_projects(
            &*store,
            crate::project::MEMBER_KIND_RUN,
            session_id,
        )?,
        ..Default::default()
    };
    crate::gate_hook::attach_recalled_rules(store, &rule_query, &mut claim)?;
    let governance_denied = matches!(claim.decision, Decision::Deny);
    let decision_tok = decision_token(&claim.decision);

    // 4. the gate fires THROUGH orchestration (the invariant). DENY-DOMINATES: the gate denies if
    //    governance denied OR a dual-validator / evaluator layer denied (`validator_denial`). When ONLY
    //    a validator denied, synthesize a `Deny` for the gate so the phase resolves `Rejected` and
    //    PERSISTS the hard `gate_decision` veto — BEFORE `work_output` is written — so no approved phase
    //    or stored output can leak past a validator deny (seam finding #2 / ADR-0003).
    let validator_denied = validator_denial.is_some();
    // Include attempt so the gate event key is distinct from any prior attempt's key.
    let gate_event_id = format!("gate-{}:a{}", unit.id, attempt);
    let gate_claim = if validator_denied && !governance_denied {
        ConformanceClaim {
            decision: Decision::Deny,
            ..claim.clone()
        }
    } else {
        claim.clone()
    };
    let gate = apply_gate(store, &phase_id, Some(&gate_claim), &gate_event_id)?;
    let resolved_phase = get_phase(store, &phase_id)?;
    let phase_status = resolved_phase
        .as_ref()
        .map(|p| p.status.as_token().to_string())
        .unwrap_or_else(|| gate.resolved.as_token().to_string());
    let approved = matches!(
        resolved_phase.as_ref().map(|p| p.status),
        Some(PhaseStatus::Approved) | Some(PhaseStatus::ApprovedWithConditions)
    );

    // 5. on a deny, capture WHY — prose AND structure. A governance deny cites the decision + firing
    // policies (governance exposes no policy-read API, so we cite ids + criteria — honest provenance
    // the UI can show); a validator/evaluator-layer deny carries its own reason through unchanged.
    let denial: Option<UnitDenial> = if approved {
        None
    } else if governance_denied {
        let policies = if claim.policy_ids.is_empty() {
            "no matching policy (default-deny)".to_string()
        } else {
            claim.policy_ids.join(", ")
        };
        let criteria = if claim.criteria.is_empty() {
            String::new()
        } else {
            format!(", criteria: {}", claim.criteria)
        };
        Some(UnitDenial {
            source: "governance".to_string(),
            reason: format!(
                "Governance DENIED unit {} ({assigned_cli}) — decision={decision_tok}, policies: [{policies}]{criteria}",
                unit.ord
            ),
            claim_id: Some(claim.claim_id.clone()),
            rule_ids: claim.policy_ids.clone(),
            denied_tool: None,
            phase: Some(phase_name.clone()),
            findings_trimmed: false,
            refused: None,
            refused_before_run: Vec::new(),
        })
    } else {
        // A dual-validator / evaluator / input-hook deny (deny-dominates over a governance ALLOW).
        validator_denial.map(|mut d| {
            d.phase.get_or_insert_with(|| phase_name.clone());
            d
        })
    };
    let denial_reason = denial.as_ref().map(|d| d.reason.clone());

    // 6. record the work-output node for EVERY gated unit (usability review #1). On approval the
    //    record IS the gated work product (`resolution: "resolved"`); on a deny it is the honest
    //    failure record — whatever PARTIAL output existed at rejection (none, for a pre-output
    //    deny) plus the structured denial, flagged `resolution: "rejected"` so no reader can
    //    mistake it for approved work ([`crate::domain::get_work_output`] filters it; ADR-0003 holds).
    let output_node = work_output_node(
        unit,
        &assigned_cli,
        &collection_scope,
        approved.then_some(output).or_else(|| {
            // A rejected unit keeps its partial output; a pre-output deny stores NO output —
            // the record then exists purely to carry the denial (the explicit failure record).
            (!output.trim().is_empty()).then_some(output)
        }),
        &phase_status,
        if approved {
            RESOLUTION_RESOLVED
        } else {
            RESOLUTION_REJECTED
        },
        denial.as_ref(),
        attempt,
    );
    put_node(store, output_node)?;
    // Record the REAL governance claim (its actual decision) for provenance — the synthesized gate
    // deny above is the gate's resolution, not a rewrite of what governance decided.
    conform(store, &claim)?;

    Ok(UnitOutcome {
        unit_id: unit.id.clone(),
        ord: unit.ord,
        assigned_cli,
        phase_id,
        phase_status,
        decision: Some(decision_tok.to_string()),
        claim_id: Some(claim.claim_id),
        collection_scope,
        approved,
        evaluator_claim_id: None,
        denial_reason,
        denial,
        hook_denied: false, // overwritten by pipeline::apply_and_finish_unit when the hook denied
    })
}

/// Run a SECOND governance pass on an approved unit using a DISTINCT evaluator identity
/// (evaluator≠creator). Call only after the creator pass approved.
pub fn evaluate_unit(
    store: &mut dyn GraphStore,
    unit: &WorkUnit,
    output: &str,
    evaluator_cli: &str,
    collection_scope: &str,
    phase_name: &str,
    evaluated_at: i64,
) -> anyhow::Result<EvaluationOutcome> {
    let evaluator_identity = format!("wicked-evaluator:{evaluator_cli}");
    let eval_phase = format!("eval-{phase_name}");
    let eval_context = serde_json::json!({
        "phase": eval_phase,
        "scope": collection_scope,
        "unit_id": unit.id,
        "description": unit.description,
        "evaluator_cli": evaluator_cli,
        "output": output,
    });

    // The evaluator pass runs at `eval-<phase>`, so its aliases are the eval-prefixed pair
    // (`eval-unit-3` / `eval-review`) — see [`crate::scope::phase_aliases`].
    let eval_alias = unit.phase_id().map(|p| format!("eval-{p}"));
    let eval_catalog = unit.catalog.as_deref().map(|c| format!("eval-{c}"));
    let phases =
        crate::scope::phase_aliases(&eval_phase, eval_alias.as_deref(), eval_catalog.as_deref());
    let selected = select_any(store, collection_scope, &phases, &eval_context)?;
    let claim = decide_as(
        &selected,
        collection_scope,
        &eval_phase,
        &eval_context,
        evaluated_at,
        &evaluator_identity,
    );
    let decision = decision_token(&claim.decision).to_string();
    let approved = matches!(
        claim.decision,
        Decision::Allow | Decision::AllowWithConditions
    );
    let claim_id = claim.claim_id.clone();
    conform(store, &claim)?;

    // The APPLICABLE policy ids, not merely the ones whose trigger matched. A selected policy did
    // examine this unit; returning Allow because its trigger found nothing is genuine enforcement.
    // An EMPTY list is the honest signal that nothing applied and `approved` is a default-allow
    // (FINDING-025) — the distinction `approved` alone cannot express.
    let policies = selected.iter().map(|p| p.id.clone()).collect();

    Ok(EvaluationOutcome {
        evaluator_identity,
        claim_id,
        decision,
        approved,
        policies,
    })
}

/// Walk a freshly-opened phase `Pending → InProgress → ReadyForGate → GateRunning`. Shared with the
/// gate-hook drain ([`crate::gate_hook`]) so both paths walk phases identically.
/// `attempt` is included in event IDs so each retry mints distinct idempotency keys.
pub(crate) fn advance_to_gate_running(
    store: &mut dyn GraphStore,
    phase_id: &str,
    attempt: u32,
) -> anyhow::Result<()> {
    for (step, to) in [
        PhaseStatus::InProgress,
        PhaseStatus::ReadyForGate,
        PhaseStatus::GateRunning,
    ]
    .into_iter()
    .enumerate()
    {
        let event_id = format!("{phase_id}:advance-{step}:a{attempt}");
        let outcome = apply_event(store, &Event::transition(event_id, phase_id, to))?;
        if !outcome.applied {
            anyhow::bail!(
                "advancing phase {phase_id} to {to:?} did not apply: {:?}",
                outcome.reason
            );
        }
    }
    Ok(())
}

fn decision_token(decision: &Decision) -> &'static str {
    match decision {
        Decision::Allow => "allow",
        Decision::Deny => "deny",
        Decision::AllowWithConditions => "allow_with_conditions",
    }
}

#[allow(clippy::too_many_arguments)]
fn work_output_node(
    unit: &WorkUnit,
    assigned_cli: &str,
    collection_scope: &str,
    output: Option<&str>,
    phase_status: &str,
    resolution: &str,
    denial: Option<&UnitDenial>,
    attempt: u32,
) -> Node {
    let mut node = Node::new(
        synthetic_symbol(WORK_OUTPUT, &unit.id),
        NodeKind::Other(WORK_OUTPUT.to_string()),
        unit.id.clone(),
        Language::new(SYMBOL_SCHEME),
        Location::new(format!("{WORK_OUTPUT}/{}", unit.id), Span::ZERO),
    );
    let m = &mut node.metadata;
    let s = |v: &str| serde_json::Value::String(v.to_string());
    m.insert("unit_id".into(), s(&unit.id));
    m.insert("session_id".into(), s(&unit.session_id));
    m.insert("assigned_cli".into(), s(assigned_cli));
    m.insert("collection_scope".into(), s(collection_scope));
    m.insert("phase_status".into(), s(phase_status));
    m.insert(RESOLUTION_KEY.into(), s(resolution));
    // (core#791) Which attempt this resolution record belongs to.
    m.insert("attempt".into(), serde_json::Value::from(attempt));
    if let Some(output) = output {
        m.insert("output".into(), s(output));
    }
    if let Some(d) = denial {
        m.insert("denial_reason".into(), s(&d.reason));
        if let Ok(v) = serde_json::to_value(d) {
            m.insert("denial".into(), v);
        }
    }
    scrub_transcript_output(m);
    scrub_notes_fields(m, &["denial_reason", "denial"]);
    crate::tool_activity::redact_fields(m, &["denial_reason", "denial"]);
    scrub_notes_fields(m, &["denial_reason", "denial"]);
    node
}

fn scrub_transcript_output(map: &mut serde_json::Map<String, serde_json::Value>) {
    if let Some(serde_json::Value::String(output)) = map.get_mut("output") {
        let scrubbed = crate::worktree_guard::scrub_notes_paths(output);
        let evidence = crate::tool_activity::redact_evidence(&scrubbed);
        // A continued notes path must still be scrubbed even when the secret matcher
        // preserves the original line break.
        let joined = crate::tool_activity::redact(&scrubbed);
        *output = match crate::worktree_guard::scrub_notes_paths(&joined) {
            std::borrow::Cow::Owned(scrubbed_path) => scrubbed_path,
            std::borrow::Cow::Borrowed(_) => evidence,
        };
    }
}

/// (core#1380) No host temp path in a persisted unit record: a read-only unit's notes root is an
/// absolute path under the host temp dir, and a seat that links a note it wrote there would carry
/// that path into the run record. Every string under the named fields goes through
/// [`crate::worktree_guard::scrub_notes_paths`]. Run on both sides of the secret redaction: before
/// it, so a cut can never split a path the scrub must match; after it, because the redaction joins
/// a shell line continuation (`/tm\<newline>p/...`) into a path the scrub had not seen.
pub(crate) fn scrub_notes_fields(
    map: &mut serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) {
    fn scrub(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::String(s) => {
                if let std::borrow::Cow::Owned(t) = crate::worktree_guard::scrub_notes_paths(s) {
                    *s = t;
                }
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(scrub),
            serde_json::Value::Object(fields) => fields.values_mut().for_each(scrub),
            _ => {}
        }
    }
    for key in keys {
        if let Some(value) = map.get_mut(*key) {
            scrub(value);
        }
    }
}

/// Persist the REJECTED transcript record for a unit that never reached the governance gate — the
/// actor's worker-failure / substance / deliverable / elicitation rejection paths (usability
/// review #1). `output` is whatever partial output existed (an empty/whitespace output stores
/// none — the record then carries only the denial, the explicit failure record). The record is
/// flagged `resolution: "rejected"`, so [`crate::domain::get_work_output`] never surfaces it as
/// approved work; [`crate::domain::get_unit_transcript`] reads it back.
pub(crate) fn record_rejected_output(
    store: &mut dyn GraphStore,
    unit: &WorkUnit,
    collection_scope: &str,
    output: &str,
    denial: &UnitDenial,
    attempt: u32,
) -> anyhow::Result<()> {
    let assigned_cli = unit
        .assigned_cli
        .clone()
        .unwrap_or_else(|| "claude".to_string());
    let node = work_output_node(
        unit,
        &assigned_cli,
        collection_scope,
        (!output.trim().is_empty()).then_some(output),
        "rejected",
        RESOLUTION_REJECTED,
        Some(denial),
        attempt,
    );
    put_node(store, node)
}

/// The symbol id of a unit's per-attempt output record ([`WORK_OUTPUT_ATTEMPT`], core#791).
pub(crate) fn attempt_output_symbol(unit_id: &str, attempt: u32) -> wicked_apps_core::SymbolId {
    synthetic_symbol(WORK_OUTPUT_ATTEMPT, &format!("{unit_id}#a{attempt}"))
}

/// (core#791) Persist ONE attempt's captured output, whatever the attempt's outcome — written by
/// the actor where `unitOutputCaptured` fires, before the status branches, so an attempt that ends
/// `timed_out` / `cancelled` / `failed` (and never folds) still leaves its bytes, and a later
/// attempt never overwrites an earlier one. Named by the unit id (`exact_name`) so
/// [`crate::domain::get_unit_transcript_at`] lists a unit's attempts with one indexed query. An
/// empty output stores no `output` key. Not a resolution: [`crate::domain::get_work_output`] never
/// reads it, so no attempt record can be handed on as approved work.
pub(crate) fn record_attempt_output(
    store: &mut dyn GraphStore,
    unit: &WorkUnit,
    attempt: u32,
    step_status: &str,
    output: &str,
) -> anyhow::Result<()> {
    let mut node = Node::new(
        attempt_output_symbol(&unit.id, attempt),
        NodeKind::Other(WORK_OUTPUT_ATTEMPT.to_string()),
        unit.id.clone(),
        Language::new(SYMBOL_SCHEME),
        Location::new(
            format!("{WORK_OUTPUT_ATTEMPT}/{}#a{attempt}", unit.id),
            Span::ZERO,
        ),
    );
    let m = &mut node.metadata;
    let s = |v: &str| serde_json::Value::String(v.to_string());
    m.insert("unit_id".into(), s(&unit.id));
    m.insert("session_id".into(), s(&unit.session_id));
    m.insert("attempt".into(), serde_json::Value::from(attempt));
    m.insert("step_status".into(), s(step_status));
    m.insert(
        "assigned_cli".into(),
        s(unit.assigned_cli.as_deref().unwrap_or("claude")),
    );
    if !output.trim().is_empty() {
        m.insert("output".into(), s(output));
    }
    scrub_transcript_output(m);
    put_node(store, node)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{get_unit_transcript, get_work_output, WorkUnit};
    use wicked_apps_core::{open_store, GraphRead};

    #[test]
    fn attempt_output_redacts_tokens_and_preserves_plain_prose() {
        let mut store = open_store(Some(":memory:")).unwrap();
        let unit = WorkUnit::pending("s:u1", "s", 1, "build it");
        let token = format!(concat!("gh", "p_", "{}"), "Fake7".repeat(4));
        let sensitive = format!("I used {token} to push");
        let plain =
            "  Reviewed café.\r\n\tKeep  both spaces.\n#define EXAMPLE(x) \\\n    ((x) + 1)\n";
        for (attempt, output, expected) in [
            (0, sensitive.as_str(), "I used *** to push"),
            (1, plain, plain),
        ] {
            record_attempt_output(&mut store, &unit, attempt, "failed", output).unwrap();
            let node = store
                .get_node(&attempt_output_symbol(&unit.id, attempt))
                .unwrap()
                .unwrap();
            let stored = node.metadata["output"].as_str().unwrap();
            assert_eq!(stored.as_bytes(), expected.as_bytes());
            assert!(!stored.contains(&token));
            let denial = UnitDenial::new("worker_failure", "fixture outcome");
            record_rejected_output(&mut store, &unit, "s", output, &denial, attempt).unwrap();
            let stored = get_unit_transcript(&store, &unit.id).unwrap().output;
            assert_eq!(stored.as_deref(), Some(expected));
        }
    }

    /// (core#1380) A read-only unit's output links a note it wrote under its notes root, an
    /// absolute path under the host temp dir, as the engine names it and as it resolves. Neither
    /// the attempt record nor the resolution record (output, denial reason, denial) keeps the host
    /// temp dir, the reference keeps its tail, and a secret beside it is still cut. A path split by
    /// a shell line continuation, which the redaction joins, is scrubbed too.
    #[test]
    fn persisted_output_names_no_host_temp_dir_for_a_notes_link_1380() {
        let mut store = open_store(Some(":memory:")).unwrap();
        let unit = WorkUnit::pending("s:u9", "s", 9, "verify it");
        let tmp = std::env::temp_dir();
        let run_dir = crate::gate_hook::run_dir_name("run-1380");
        let mut temps = vec![tmp.clone()];
        if let Ok(resolved) = std::fs::canonicalize(&tmp) {
            temps.push(resolved);
        }
        let token = format!(concat!("gh", "p_", "{}"), "Fake7".repeat(4));
        let tail = format!("wicked-core-notes/{run_dir}/unit-9/command-record.md");
        let mut cases = Vec::new();
        for t in &temps {
            let link = t
                .join("wicked-core-notes")
                .join(&run_dir)
                .join("unit-9")
                .join("command-record.md")
                .display()
                .to_string();
            cases.push((
                format!("Checks pass with {token}.\n\n[Command record]({link})\n"),
                format!("Checks pass with ***.\n\n[Command record]({tail})\n"),
            ));
            // The shell continuation the redaction joins, inside the temp dir's spelling.
            // Inside a name of the temp dir's spelling (`/tm` + `p`, `Use` + `rs`).
            let lb = link.as_bytes();
            let cut = (1..lb.len())
                .find(|&i| lb[i - 1].is_ascii_alphanumeric() && lb[i].is_ascii_alphanumeric())
                .unwrap();
            cases.push((
                format!("cat {}\\\n{}", &link[..cut], &link[cut..]),
                format!("cat {tail}"),
            ));
        }
        let host: Vec<String> = temps
            .iter()
            .map(|t| {
                t.to_string_lossy()
                    .trim_end_matches(['/', '\\'])
                    .to_string()
            })
            .collect();
        for (attempt, (output, expected)) in cases.iter().enumerate() {
            let attempt = attempt as u32;
            record_attempt_output(&mut store, &unit, attempt, "ok", output).unwrap();
            let node = store
                .get_node(&attempt_output_symbol(&unit.id, attempt))
                .unwrap()
                .unwrap();
            let mut stored = vec![node.metadata["output"].as_str().unwrap().to_string()];
            let denial = UnitDenial::new("worker_failure", output.as_str());
            record_rejected_output(&mut store, &unit, "s", output, &denial, 0).unwrap();
            let node = store
                .get_node(&synthetic_symbol(WORK_OUTPUT, &unit.id))
                .unwrap()
                .unwrap();
            for value in [
                &node.metadata["output"],
                &node.metadata["denial_reason"],
                &node.metadata["denial"]["reason"],
            ] {
                stored.push(value.as_str().unwrap().to_string());
            }
            for got in &stored {
                assert_eq!(got, expected, "from {output:?}");
                for h in &host {
                    assert!(!got.contains(h.as_str()), "{got:?} keeps {h:?}");
                }
            }
        }
        // Text naming no notes path is stored byte for byte.
        let plain = "  Ran /tmp/build.sh and read wicked-core-notes.md.\n";
        record_attempt_output(&mut store, &unit, 99, "ok", plain).unwrap();
        let node = store
            .get_node(&attempt_output_symbol(&unit.id, 99))
            .unwrap()
            .unwrap();
        assert_eq!(node.metadata["output"].as_str().unwrap(), plain);
    }

    /// core#1380 (coord review F1): a failed unit's own row keeps its output's tail in the
    /// denial and the review rounds; a notes link there persists in the scrubbed form.
    #[test]
    fn a_failed_units_row_names_no_host_temp_dir_for_a_notes_link_1380() {
        let tmp = std::env::temp_dir();
        let run_dir = crate::gate_hook::run_dir_name("run-1380-row");
        let link = tmp
            .join("wicked-core-notes")
            .join(&run_dir)
            .join("unit-9")
            .join("command-record.md")
            .display()
            .to_string();
        let tail = format!("wicked-core-notes/{run_dir}/unit-9/command-record.md");
        let failed = format!("worker failed; last output:\n[Command record]({link})\n");
        let mut unit = WorkUnit::pending("s:u9", "s", 9, "verify it");
        unit.denial_reason = Some(failed.clone());
        unit.denial = Some(UnitDenial::new("worker_failure", failed.as_str()));
        unit.denials_behind = Some(vec![UnitDenial::new("worker_failure", failed.as_str())]);
        unit.review_rounds = vec![crate::domain::ReviewRound {
            attempt: 1,
            findings: failed.clone(),
            outcome: None,
        }];
        let node = unit.to_node();
        let want = format!("worker failed; last output:\n[Command record]({tail})\n");
        for got in [
            &node.metadata["denial_reason"],
            &node.metadata["denial"]["reason"],
            &node.metadata["denials_behind"][0]["reason"],
            &node.metadata["review_rounds"][0]["findings"],
        ] {
            assert_eq!(got.as_str(), Some(want.as_str()));
        }
        let host = tmp
            .to_string_lossy()
            .trim_end_matches(['/', '\\'])
            .to_string();
        assert!(!serde_json::to_string(&node.metadata)
            .unwrap()
            .contains(&host));
    }

    #[test]
    fn rejected_output_and_denials_redact_tokens_and_preserve_plain_prose() {
        let mut store = open_store(Some(":memory:")).unwrap();
        let unit = WorkUnit::pending("s:u1", "s", 1, "build it");
        let token = format!(concat!("gh", "p_", "{}"), "Fake7".repeat(4));
        let sensitive = format!("I used {token} to push");
        let plain = "  Reviewed café.\r\n\tKeep  both spaces.\n";
        for (output, expected) in [(sensitive.as_str(), "I used *** to push"), (plain, plain)] {
            let denial = UnitDenial::new("worker_failure", output);
            record_rejected_output(&mut store, &unit, "s", output, &denial, 0).unwrap();
            let node = store
                .get_node(&synthetic_symbol(WORK_OUTPUT, &unit.id))
                .unwrap()
                .unwrap();
            for value in [
                &node.metadata["output"],
                &node.metadata["denial_reason"],
                &node.metadata["denial"]["reason"],
            ] {
                assert_eq!(value.as_str().unwrap().as_bytes(), expected.as_bytes());
                assert!(!value.as_str().unwrap().contains(&token));
            }
            assert!(get_work_output(&store, &unit.id).is_none());
        }
    }

    /// Seam finding #2: a dual-validator / evaluator deny (governance itself ALLOWS) must drive the
    /// phase to `Rejected` and write NO approved `work_output` — no Approved phase and no stale
    /// "approved" artifact can leak past a validator deny (ADR-0003). Usability review #1 refines
    /// the storage HALF of that rule: the denied unit's PARTIAL output is still persisted, flagged
    /// `rejected`, readable through `get_unit_transcript` — while `get_work_output` (what evaluator
    /// artifact-passing and context injection read) stays `None`.
    /// DC-S1 (DES-decision-capture §4.2.3, review B3): a governed unit's claim carries the rules of
    /// the projects ITS RUN is filed in — read from the store's `crew.run` membership, never env.
    /// A run filed in P carries P's rule as a `conform:` obligation; a run filed in Q does not;
    /// both carry the global rule.
    #[test]
    fn a_unit_claim_carries_its_runs_project_rules_and_no_other_projects() {
        let _ = wicked_apps_core::emit::hermetic_test_spool();
        let mut store = open_store(Some(":memory:")).unwrap();
        let p = crate::project::create_project(&mut store, "Alpha", None, 1).unwrap();
        let q = crate::project::create_project(&mut store, "Beta", None, 2).unwrap();
        for (project, run) in [(&p.id, "run-p"), (&q.id, "run-q")] {
            crate::project::attach_member(
                &mut store,
                crate::project::MemberSpec {
                    project_id: project.clone(),
                    member_kind: crate::project::MEMBER_KIND_RUN.to_string(),
                    member_ref: run.to_string(),
                    meta: None,
                    attached_by: "test".into(),
                },
                3,
            )
            .unwrap();
        }
        let rule = |id: &str, project: Option<&str>| wicked_governance::ConformanceRule {
            id: id.to_string(),
            rule_type: wicked_governance::RuleType::Pattern,
            statement: format!("statement {id}"),
            severity: wicked_governance::ConfSeverity::Warn,
            targets: wicked_governance::Targets {
                project: project.map(str::to_string),
                ..Default::default()
            },
            ..Default::default()
        };
        wicked_governance::register_rule(&mut store, &rule("PAT-777", None)).unwrap();
        wicked_governance::register_rule(&mut store, &rule("proposal:p-1", Some(&p.id))).unwrap();
        let obligations = |store: &mut dyn GraphStore, run: &str| -> Vec<String> {
            let mut unit = WorkUnit::pending(format!("{run}:u1"), run, 1, "build it");
            unit.assigned_cli = Some("claude".into());
            let out = apply_unit(
                store,
                &unit,
                "out",
                &format!("wf-{run}"),
                EntityMode::Shared,
                run,
                None,
                0,
            )
            .unwrap();
            let id = out.claim_id.expect("a claim is recorded");
            let node = store
                .find_symbols(&wicked_estate_core::SymbolQuery {
                    kinds: vec![wicked_estate_core::NodeKind::Other(
                        wicked_apps_core::CONFORMANCE_CLAIM.to_string(),
                    )],
                    ..Default::default()
                })
                .unwrap()
                .into_iter()
                .find(|n| n.metadata.get("claim_id").and_then(|v| v.as_str()) == Some(id.as_str()))
                .expect("the claim node");
            wicked_governance::claim_from_node(&node)
                .unwrap()
                .obligations
        };
        let in_p = obligations(&mut store, "run-p");
        assert!(
            in_p.iter()
                .any(|o| o.starts_with("conform:Warn:proposal:p-1:")),
            "{in_p:?}"
        );
        assert!(
            in_p.iter().any(|o| o.starts_with("conform:Warn:PAT-777:")),
            "{in_p:?}"
        );
        let in_q = obligations(&mut store, "run-q");
        assert!(!in_q.iter().any(|o| o.contains("proposal:p-1")), "{in_q:?}");
        assert!(
            in_q.iter().any(|o| o.starts_with("conform:Warn:PAT-777:")),
            "{in_q:?}"
        );
        let unfiled = obligations(&mut store, "run-none");
        assert!(
            !unfiled.iter().any(|o| o.contains("proposal:p-1")),
            "{unfiled:?}"
        );
    }

    /// core#791: a rework whose attempt 1 hit the turn ceiling kept only attempt 0's record, and
    /// attempt 1's bytes (5897 B on run ada5b0aa) were unreachable. Every attempt now leaves its own
    /// record; the resolution record — the one every engine read uses — is unchanged, and an
    /// attempt record is never approved work.
    #[test]
    fn every_attempt_keeps_its_own_output_beside_the_one_resolution_record() {
        use crate::domain::get_unit_transcript_at;
        let mut store = open_store(Some(":memory:")).unwrap();
        let mut unit = WorkUnit::pending("s:rw", "s", 1, "build it");
        unit.assigned_cli = Some("claude".into());
        let approve = |store: &mut dyn GraphStore, out: &str, attempt: u32| {
            let o = apply_unit(
                store,
                &unit,
                out,
                "wf-s",
                EntityMode::Shared,
                "s",
                None,
                attempt,
            )
            .unwrap();
            assert!(o.approved, "no policy on the store: the fold approves");
        };

        // Attempt 0 folds; the rework (attempt 1) times out and never folds.
        record_attempt_output(&mut store, &unit, 0, "ok", "attempt zero").unwrap();
        approve(&mut store, "attempt zero", 0);
        record_attempt_output(&mut store, &unit, 1, "timed_out", "attempt one, cut off").unwrap();

        assert_eq!(
            get_work_output(&store, "s:rw").as_deref(),
            Some("attempt zero"),
            "the engine's approved read is untouched by an attempt record"
        );
        let head = get_unit_transcript_at(&store, "s:rw", None).unwrap();
        assert_eq!(head.resolution, RESOLUTION_RESOLVED);
        assert_eq!(head.attempt, Some(0));
        assert_eq!(
            head.attempts,
            vec![0, 1],
            "the attempts on record are listed"
        );
        let one = get_unit_transcript_at(&store, "s:rw", Some(1)).unwrap();
        assert_eq!(one.output.as_deref(), Some("attempt one, cut off"));
        assert_eq!(one.resolution, RESOLUTION_UNRESOLVED);
        assert!(one.partial, "an attempt record is never approved work");
        assert_eq!(one.phase_status.as_deref(), Some("timed_out"));
        assert_eq!(
            get_unit_transcript_at(&store, "s:rw", Some(0)),
            Some(head.clone()),
            "the attempt the resolution record was written for reads that record"
        );

        // Attempt 2 folds: attempt 0's bytes are still reachable, marked superseded.
        record_attempt_output(&mut store, &unit, 2, "ok", "attempt two").unwrap();
        approve(&mut store, "attempt two", 2);
        let zero = get_unit_transcript_at(&store, "s:rw", Some(0)).unwrap();
        assert_eq!(zero.output.as_deref(), Some("attempt zero"));
        assert_eq!(zero.resolution, RESOLUTION_SUPERSEDED);
        let head = get_unit_transcript_at(&store, "s:rw", None).unwrap();
        assert_eq!(
            (head.attempt, head.output.as_deref()),
            (Some(2), Some("attempt two"))
        );
        assert_eq!(head.attempts, vec![0, 1, 2]);
        assert_eq!(get_unit_transcript_at(&store, "s:rw", Some(7)), None);

        // A unit whose only attempt was cancelled has no resolution record: the default read
        // answers with that attempt rather than nothing.
        let mut lone = WorkUnit::pending("s:lone", "s", 2, "build it");
        lone.assigned_cli = Some("codex".into());
        record_attempt_output(&mut store, &lone, 0, "cancelled", "half a thought").unwrap();
        assert_eq!(get_unit_transcript(&store, "s:lone"), None);
        let t = get_unit_transcript_at(&store, "s:lone", None).unwrap();
        assert_eq!(
            (t.attempt, t.phase_status.as_deref(), t.output.as_deref()),
            (Some(0), Some("cancelled"), Some("half a thought"))
        );
        assert_eq!(t.resolution, RESOLUTION_UNRESOLVED);
    }

    #[test]
    fn a_validator_deny_drives_the_phase_rejected_and_writes_no_work_output() {
        let mut store = open_store(Some(":memory:")).unwrap();

        // Governance would ALLOW (no policy on the store), but a validator layer denied.
        let mut denied = WorkUnit::pending("s:u1", "s", 1, "build it");
        denied.assigned_cli = Some("claude".into());
        let outcome = apply_unit(
            &mut store,
            &denied,
            "the creator output",
            "wf-s",
            EntityMode::Shared,
            "s",
            Some(UnitDenial::new(
                "agent_validator",
                "agent validator rejected: diverged from criterion",
            )),
            0,
        )
        .unwrap();
        assert!(!outcome.approved, "a validator deny must NOT approve");
        assert_eq!(
            outcome.phase_status, "rejected",
            "phase_status must be `rejected`, never `approved`, on a validator-denied unit"
        );
        assert!(
            outcome
                .denial_reason
                .as_deref()
                .unwrap()
                .contains("diverged from criterion"),
            "the validator deny reason is carried through: {:?}",
            outcome.denial_reason
        );
        assert!(
            get_work_output(&store, "s:u1").is_none(),
            "a validator-denied unit must leak NO approved work_output"
        );
        // Usability review #1: the REJECTED unit keeps its partial transcript, flagged.
        let t = get_unit_transcript(&store, "s:u1")
            .expect("a rejected unit persists its transcript record");
        assert_eq!(t.resolution, RESOLUTION_REJECTED);
        assert!(t.partial, "the record is flagged partial-from-failure");
        assert_eq!(
            t.output.as_deref(),
            Some("the creator output"),
            "whatever output existed at rejection survives"
        );
        let d = t.denial.expect("the structured denial rides the record");
        assert_eq!(d.source, "agent_validator");
        assert_eq!(
            d.phase.as_deref(),
            Some("unit-1"),
            "the denied unit-phase token is filled in for the banner"
        );

        // Control: the SAME governance-allow with NO validator deny approves and DOES store output —
        // proving the suppression is the validator deny, not a broken gate. (Distinct unit/phase id.)
        let mut ok = WorkUnit::pending("s:u2", "s", 2, "build it");
        ok.assigned_cli = Some("claude".into());
        let ok_outcome = apply_unit(
            &mut store,
            &ok,
            "the approved output",
            "wf-s",
            EntityMode::Shared,
            "s",
            None,
            0,
        )
        .unwrap();
        assert!(
            ok_outcome.approved,
            "governance-allow + no validator deny approves"
        );
        assert_eq!(ok_outcome.phase_status, "approved");
        assert_eq!(
            get_work_output(&store, "s:u2").as_deref(),
            Some("the approved output"),
            "an approved unit stores its work_output"
        );
        // Regression (usability review #1): the RESOLVED read is unchanged in every honest field —
        // full output, resolution `resolved`, not partial, no denial.
        let t = get_unit_transcript(&store, "s:u2").expect("approved unit has a transcript record");
        assert_eq!(t.resolution, RESOLUTION_RESOLVED);
        assert!(!t.partial);
        assert_eq!(t.output.as_deref(), Some("the approved output"));
        assert!(t.denial.is_none() && t.denial_reason.is_none());
    }

    /// Usability review #1: a unit denied BEFORE any output existed (e.g. an input-governance
    /// boundary deny that killed the attempt) persists an EXPLICIT FAILURE RECORD — no output, but
    /// the deny's claim id, the rule that fired, and the denied tool — so the transcript read
    /// returns honest structure instead of nothing.
    #[test]
    fn a_pre_output_deny_persists_an_explicit_failure_record() {
        let mut store = open_store(Some(":memory:")).unwrap();
        let mut unit = WorkUnit::pending("s:u3", "s", 3, "build it");
        unit.assigned_cli = Some("claude".into());
        let hook_denial = UnitDenial {
            source: "input_governance".to_string(),
            reason: "input governance denied a tool-call in unit-3 (claim boundary-deny:unit-3)"
                .to_string(),
            claim_id: Some("boundary-deny:unit-3".to_string()),
            rule_ids: vec!["engine:pre-build-scope".to_string()],
            denied_tool: Some("Edit".to_string()),
            phase: Some("unit-3".to_string()),
            findings_trimmed: false,
            refused: None,
            refused_before_run: Vec::new(),
        };
        let outcome = apply_unit(
            &mut store,
            &unit,
            "", // NOTHING was produced before the deny
            "wf-s",
            EntityMode::Shared,
            "s",
            Some(hook_denial),
            0,
        )
        .unwrap();
        assert!(!outcome.approved);
        assert!(
            get_work_output(&store, "s:u3").is_none(),
            "no approved output can exist for a denied unit"
        );
        let t = get_unit_transcript(&store, "s:u3")
            .expect("a pre-output deny still leaves a failure record");
        assert_eq!(t.resolution, RESOLUTION_REJECTED);
        assert!(t.partial);
        assert_eq!(t.output, None, "no output existed, so none is invented");
        assert!(t
            .denial_reason
            .as_deref()
            .unwrap()
            .contains("boundary-deny:unit-3"));
        let d = t.denial.expect("structured denial");
        assert_eq!(d.source, "input_governance");
        assert_eq!(d.claim_id.as_deref(), Some("boundary-deny:unit-3"));
        assert_eq!(d.rule_ids, vec!["engine:pre-build-scope".to_string()]);
        assert_eq!(d.denied_tool.as_deref(), Some("Edit"));
        // And the same structure rode the outcome (the wire's `GateEvaluated.denial` / unit record).
        let od = outcome
            .denial
            .expect("outcome carries the structured denial");
        assert_eq!(od.claim_id.as_deref(), Some("boundary-deny:unit-3"));
    }

    /// Back-compat (usability review #1, verifier lane): a work-output record persisted BEFORE the
    /// `resolution` marker existed — such records were only ever written on approval — must keep
    /// reading as approved output through BOTH reads: `get_work_output` returns it, and
    /// `get_unit_transcript` reports it `resolved`/not-partial with no denial. An absent marker can
    /// never be mistaken for a rejection.
    #[test]
    fn a_legacy_record_without_a_resolution_marker_reads_as_resolved() {
        let mut store = open_store(Some(":memory:")).unwrap();
        // The exact pre-fix shape: output + phase_status, NO resolution key, NO denial.
        let mut node = Node::new(
            synthetic_symbol(WORK_OUTPUT, "s:legacy"),
            NodeKind::Other(WORK_OUTPUT.to_string()),
            "s:legacy".to_string(),
            Language::new(SYMBOL_SCHEME),
            Location::new(format!("{WORK_OUTPUT}/s:legacy"), Span::ZERO),
        );
        node.metadata.insert(
            "output".into(),
            serde_json::Value::String("the pre-0.7.6 approved output".into()),
        );
        node.metadata.insert(
            "phase_status".into(),
            serde_json::Value::String("approved".into()),
        );
        put_node(&mut store, node).unwrap();

        assert_eq!(
            get_work_output(&store, "s:legacy").as_deref(),
            Some("the pre-0.7.6 approved output"),
            "the approved-only read still serves a legacy record"
        );
        let t = get_unit_transcript(&store, "s:legacy").expect("legacy record is readable");
        assert_eq!(t.resolution, RESOLUTION_RESOLVED);
        assert!(
            !t.partial,
            "an absent marker must never read as a rejection"
        );
        assert_eq!(t.output.as_deref(), Some("the pre-0.7.6 approved output"));
        assert!(t.denial.is_none() && t.denial_reason.is_none());
    }

    /// FINDING-025: `evaluate_unit` must report WHICH policies it applied, because `approved`
    /// alone cannot distinguish an enforced pass from a default-allow. The policy engine runs on
    /// every unit and returns Allow on an empty selection, so a consumer that reads only
    /// `approved` credits governance to units nothing ever gated — which is exactly what the
    /// studio ledger did.
    #[test]
    fn evaluate_unit_reports_an_empty_policy_list_when_nothing_applied() {
        use wicked_governance::{register_policy, Effect, Policy, Severity, Trigger};

        let mut store = open_store(Some(":memory:")).unwrap();
        let mut unit = WorkUnit::pending("s:review", "s", 1, "review it");
        unit.assigned_cli = Some("claude".into());

        // No policy registered at all: approved, but VACUOUSLY so.
        let bare =
            evaluate_unit(&mut store, &unit, "output", "codex", "scope-a", "unit-1", 1).unwrap();
        assert!(bare.approved, "an empty policy set default-allows");
        assert!(
            bare.policies.is_empty(),
            "nothing applied ⇒ the list must be EMPTY so the caller can see the pass is vacuous"
        );

        // A policy applicable to this eval phase, whose trigger does NOT match. It still EXAMINED
        // the unit, so it is reported: an allow from a policy that looked is genuine enforcement,
        // unlike an allow from no policy at all.
        register_policy(
            &mut store,
            &Policy {
                id: "pol-review-secrets".into(),
                kind: "guard".into(),
                // `evaluate_unit` runs at `eval-<phase>`; the alias pair covers `eval-review`.
                applies_to: vec!["eval-review".into()],
                effect: Effect::Deny,
                trigger: Trigger {
                    contains: Some("AKIA".into()),
                },
                obligations: vec![],
                criteria: "review: no credentials in output".into(),
                rule: "deny review output containing an AWS key id".into(),
                severity: Severity::High,
                retired: false,
            },
        )
        .unwrap();

        // Pass the SYNTHETIC `unit-1` that production actually passes (`apply_and_finish_unit` uses
        // `scope::unit_phase`), NOT `review`. That makes `eval_phase` = `eval-unit-1`, so selecting
        // `eval-review` is only possible through the alias derived from the unit id — the real path.
        // Passing `review` here would match on the primary token and leave the alias untested, so a
        // regression that stopped aliasing would still pass this test (FINDING-021's failure mode).
        let gated = evaluate_unit(
            &mut store,
            &unit,
            "clean output",
            "codex",
            "scope-a",
            "unit-1",
            2,
        )
        .unwrap();
        assert!(gated.approved, "the trigger did not match, so it allows");
        assert_eq!(
            gated.policies,
            vec!["pol-review-secrets".to_string()],
            "a policy that examined the unit must be named, so the allow reads as ENFORCED"
        );
    }

    /// FINDING-021 (end-to-end): a policy authored against the WORKFLOW phase id — the token an
    /// operator sees in the def and in `POST /governance/policies` — must actually deny the unit.
    ///
    /// Before the fix the gate selected only on the synthetic `unit-{ord}`, so this policy
    /// registered successfully, matched nothing, and `decide` returned Allow on an empty policy
    /// set: the run completed with the deny silently inert. That is a fail-open on the primary
    /// safety control, and it is what made every shipped workflow's governance vacuous.
    #[test]
    fn a_policy_on_the_workflow_phase_id_denies_the_unit() {
        use wicked_governance::{register_policy, Effect, Policy, Severity, Trigger};

        let mut store = open_store(Some(":memory:")).unwrap();
        register_policy(
            &mut store,
            &Policy {
                id: "pol-deny-review-secrets".into(),
                kind: "guard".into(),
                // The operator-natural token: the workflow phase id, NOT `unit-1`.
                applies_to: vec!["review".into()],
                effect: Effect::Deny,
                trigger: Trigger {
                    contains: Some("AKIA".into()),
                },
                obligations: vec![],
                criteria: "review: no credentials in output".into(),
                rule: "deny review output containing an AWS key id".into(),
                severity: Severity::High,
                retired: false,
            },
        )
        .unwrap();

        // Unit id `<session>:<phase_id>` — exactly what `plan_from_def` mints for a `review` phase.
        let mut unit = WorkUnit::pending("s:review", "s", 1, "review it");
        unit.assigned_cli = Some("claude".into());
        let outcome = apply_unit(
            &mut store,
            &unit,
            "found AKIAIOSFODNN7EXAMPLE in the config",
            "wf-s",
            EntityMode::Shared,
            "s",
            None,
            0,
        )
        .unwrap();

        assert!(
            !outcome.approved,
            "a policy on the workflow phase id must deny — an inert policy is a fail-open"
        );
        assert_eq!(outcome.phase_status, "rejected");
        assert_eq!(outcome.decision.as_deref(), Some("deny"));
        assert!(
            get_work_output(&store, "s:review").is_none(),
            "a denied unit must leak no work_output"
        );
        // The governance deny is machine-readable (usability review #1): the firing policy id and
        // the recording claim id ride the structured denial, not just the prose.
        let d = outcome.denial.as_ref().expect("structured denial");
        assert_eq!(d.source, "governance");
        assert_eq!(d.rule_ids, vec!["pol-deny-review-secrets".to_string()]);
        assert_eq!(d.claim_id.as_deref(), outcome.claim_id.as_deref());
        // And the rejected transcript record keeps the partial output, flagged.
        let t = get_unit_transcript(&store, "s:review").expect("rejected transcript record");
        assert!(t.partial);
        // (core#1643) The governed run saw the live output; the stored record cuts the token.
        assert_eq!(t.output.as_deref(), Some("found *** in the config"));

        // CONTROL: the same triggering output under a DIFFERENT phase is untouched. This is what
        // separates the fix from "widen until everything matches" — scoping must still hold.
        let mut other = WorkUnit::pending("s:build", "s", 2, "build it");
        other.assigned_cli = Some("claude".into());
        let allowed = apply_unit(
            &mut store,
            &other,
            "found AKIAIOSFODNN7EXAMPLE in the config",
            "wf-s",
            EntityMode::Shared,
            "s",
            None,
            0,
        )
        .unwrap();
        assert!(
            allowed.approved,
            "a `review`-scoped policy must NOT fire on the `build` phase"
        );
    }
}
