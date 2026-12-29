//! A review records an actual decision about one revision. A seat reservation, a
//! requested model and an affirmative policy fold are not reviewer verdicts.
#[cfg(test)]
use super::bom::coverage;
use super::bom::inputs;
#[cfg(test)]
pub(crate) use super::validation::{
    delivery_evidence as for_delivery, missing_review as missing, refresh_delivery as delivery,
};
#[cfg(test)]
mod inputs_tests;
mod replay;
#[cfg(test)]
#[path = "review_tests.rs"]
mod tests;

use super::{AssuranceReceipt, RunAssurance, DISTINCT_EVALUATOR};
use crate::domain::{self, WorkUnit};
use crate::pipeline;
use crate::standin::{self, Role};
use crate::validator::{AgentVerdict, EvaluatorVerdict};
use crate::workflow::StepStatus;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use wicked_apps_core::{spawn::seat_id, GraphRead};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewMethod {
    Unverified,
    FreshSession,
    DifferentModel,
    OtherAgent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewOutcome {
    Pass,
    ChangesRequested,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewCheck {
    pub role: Role,
    pub ord: u32,
    pub attempt: u32,
    pub seat: Option<String>,
    pub method: ReviewMethod,
    pub outcome: ReviewOutcome,
    /// A positive answer also needs the other layers of this gate to allow the work.
    pub accepted: bool,
    /// None when the reviewed work could not be identified. No transcript is copied.
    pub subject: Option<String>,
}

/// Use the exact saved output. The normal transcript reader also accepts legacy
/// rows without a resolution or attempt number. They cannot prove this review.
pub(super) fn saved_work(store: &dyn GraphRead, unit: &WorkUnit) -> Option<[u8; 32]> {
    let attempt = if unit.status == domain::UnitStatus::Done {
        inputs::producer_attempt(unit)?
    } else {
        unit.last_attempt?
    };
    saved_at(store, unit, attempt)
}

pub(super) fn saved_at(store: &dyn GraphRead, unit: &WorkUnit, attempt: u32) -> Option<[u8; 32]> {
    use crate::execute::{RESOLUTION_KEY, RESOLUTION_REJECTED, RESOLUTION_RESOLVED, WORK_OUTPUT};
    let node = store
        .get_node(&wicked_apps_core::synthetic_symbol(WORK_OUTPUT, &unit.id))
        .ok()??;
    let meta = &node.metadata;
    let expected = match unit.status {
        domain::UnitStatus::Done => RESOLUTION_RESOLVED,
        domain::UnitStatus::Rejected => RESOLUTION_REJECTED,
        _ => return None,
    };
    let seat = unit.assigned_cli.as_deref()?;
    let output = meta.get("output")?.as_str()?;
    if seat.trim().is_empty()
        || output.trim().is_empty()
        || meta.get("unit_id")?.as_str()? != unit.id
        || meta.get("session_id")?.as_str()? != unit.session_id
        || meta.get(RESOLUTION_KEY)?.as_str()? != expected
        || meta.get("attempt")?.as_u64()? != u64::from(attempt)
        || meta.get("assigned_cli")?.as_str()? != seat
    {
        return None;
    }
    Some(Sha256::digest(output.as_bytes()).into())
}

/// The attempt record includes both the approved inputs and the answer being judged.
/// Sort by plan order even if a store returns rows in a different order. The same
/// function must be used when the evidence is checked again.
#[cfg(test)]
fn subject(
    store: &dyn GraphRead,
    units: &[WorkUnit],
    unit: &WorkUnit,
    attempt: u32,
    tree: Option<&str>,
) -> Option<String> {
    fingerprint(store, units, unit, attempt, tree, None)
}

pub(super) fn fingerprint(
    store: &dyn GraphRead,
    units: &[WorkUnit],
    unit: &WorkUnit,
    attempt: u32,
    tree: Option<&str>,
    model: Option<&str>,
) -> Option<String> {
    if (unit.last_attempt != Some(attempt) && !replay::bound_retry(unit, attempt))
        || !units.iter().any(|u| u.id == unit.id && u.ord == unit.ord)
    {
        return None;
    }
    let intent = domain::get_session(store, &unit.session_id)
        .ok()?
        .as_ref()
        .map(super::bom::intent)
        .transpose()
        .ok()?;
    let mut hash = Sha256::new();
    hash.update(
        serde_json::to_vec(&(
            "wicked-review-v3",
            &unit.session_id,
            &unit.id,
            unit.ord,
            attempt,
            unit.plan_rev,
            &unit.run_base_commit,
            &unit.description,
            &unit.instructions,
            &unit.amendments,
            (
                intent,
                &unit.gate,
                &unit.role,
                &unit.stage,
                &unit.required_deliverables,
                &unit.reviewer_seat,
                &unit.validator,
                unit.worktree_baseline.as_ref().map(|b| &b.tree),
                &unit.qe_review,
                &unit.observed_providers,
                &unit.provider_shared_seats,
                &unit.depends_on,
                &unit.catalog,
                &unit.rubric,
                model,
                &unit.review_edits,
            ),
            (&unit.assigned_cli, &unit.assigned_invocation),
            &unit.authored_by,
            tree,
            saved_at(store, unit, unit.last_attempt?)?,
        ))
        .ok()?,
    );
    // The launch's file manifest identifies the document, even when the
    // answer and rule set are unchanged. No paths appear on the public BOM.
    if let Some(document) = &unit.document_review {
        hash.update(serde_json::to_vec(&("document-review-v1", document)).ok()?);
    }
    for input in inputs::select(units, unit)? {
        let u = input.unit;
        let (producer, digest) = input.saved(store)?;
        hash.update(
            serde_json::to_vec(&(
                &u.id,
                u.ord,
                u.last_attempt?,
                (
                    input.required_input,
                    input.target,
                    producer,
                    u.role,
                    u.stage,
                    &u.catalog,
                    &u.rubric,
                    &u.depends_on,
                    &u.gathered_by,
                    &u.review_edits,
                    u.assurance
                        .as_ref()
                        .and_then(|r| r.observed_model.as_deref()),
                    u.member_step
                        .as_ref()
                        .map(|m| (m.counted, m.replanned, &m.reviews)),
                ),
                u.plan_rev,
                (
                    &u.assigned_cli,
                    &u.assigned_invocation,
                    input.contributes_to_work(),
                ),
                &u.authored_by,
                &u.authored_binaries,
                &u.observed_providers,
                &u.description,
                &u.instructions,
                &u.amendments,
                u.assurance.as_ref().and_then(|r| r.tree.as_ref()),
                digest,
            ))
            .ok()?,
        );
    }
    Some(format!("{:x}", hash.finalize()))
}

pub(crate) struct Decisions<'a> {
    pub status: StepStatus,
    pub seat_ran: bool,
    pub approved: bool,
    pub evaluator: Option<&'a EvaluatorVerdict>,
    pub judge: Option<&'a AgentVerdict>,
    pub judge_decision: Option<crate::validator::JudgeDecision>,
    pub qe: Option<&'a domain::QeReview>,
}

/// Model credit is narrower than fresh-session credit. We currently have
/// observed launch metadata for the wrapped Claude path only. A
/// requested model, an alias or a missing participant proves nothing.
fn verified_change(
    run: &RunAssurance,
    units: &[WorkUnit],
    unit: &WorkUnit,
    binding: &standin::StandInBinding,
    observed: Option<&str>,
) -> bool {
    if binding.role != Role::Evaluator
        || seat_id::family(&binding.base) != "claude"
        || binding.key != standin::binding_key(&binding.base, binding.slot)
        || unit.last_attempt != Some(0)
        || !run.parties.is_empty()
        || !unit.authored_by.is_empty()
        || unit.member_step.is_some()
        || unit.review_edits.iter().any(|e| !super::bom::edits::returned::clean(e))
        // A historical fixer outside the bound writers has no model proof
        // for that contribution. A later assignee's model cannot fill it in.
        || units.iter().any(|u| {
            pipeline::fallback_author_unit(u, unit.ord) && !pipeline::authors_by_dispatch(u)
        })
        || super::bom::edits::possible(units, unit.ord).next().is_some()
    {
        return false;
    }
    let Some(materials) = inputs::select(units, unit) else {
        return false;
    };
    let confirmed = materials
        .iter()
        .filter(|i| i.contributes_to_work())
        .map(|input| {
            let author = input.unit;
            let seat = author.assigned_cli.as_deref()?;
            if seat_id::family(seat) != "claude"
                || seat_id::is_stand_in(seat)
                || input.unit.status != domain::UnitStatus::Done
                || inputs::producer_attempt(author)? != 0
                || !pipeline::authors_by_dispatch(author)
                || author.member_step.is_some()
                || !author.gathered_by.is_empty()
                || author
                    .review_edits
                    .iter()
                    .any(|e| !super::bom::edits::returned::clean(e))
                || author.authored_by.iter().any(|a| a != seat)
            {
                return None;
            }
            let proof = author.assurance.as_ref()?;
            if proof.attempt != 0 {
                return None;
            }
            proof.observed_model.as_deref()
        });
    crate::observed_provider::claude::different_confirmed(observed, confirmed)
}

#[cfg(test)]
fn observed_method(
    run: &RunAssurance,
    unit: &WorkUnit,
    units: &[WorkUnit],
    role: Role,
    attempt: u32,
    seat: Option<&str>,
    distinct: bool,
) -> ReviewMethod {
    method_for(run, unit, units, role, (attempt, None), seat, distinct)
}

/// Compare recorded entry points without consulting today's PATH or file
/// system. A runtime shared by two scripts is not itself the agent.
/// Unknown flags or inline programs never prove different entry points.
fn entry_point(command: &str) -> Option<String> {
    let tokens = crate::execute_wrapped::tokenize(command);
    let mut parts = tokens.iter().map(String::as_str).peekable();
    let mut head = crate::validator::normalize_identity(parts.next()?);
    if head == "env" {
        while parts.peek().is_some_and(|a| a.contains('=')) {
            parts.next();
        }
        head = crate::validator::normalize_identity(parts.next()?);
    }
    if matches!(
        head.as_str(),
        "node"
            | "nodejs"
            | "npx"
            | "python"
            | "python3"
            | "uv"
            | "uvx"
            | "deno"
            | "bun"
            | "sh"
            | "bash"
            | "zsh"
    ) || head
        .strip_prefix("python3.")
        .is_some_and(|v| v.parse::<u16>().is_ok())
    {
        match (head.as_str(), parts.peek().copied()) {
            ("uv" | "deno" | "bun", Some("run"))
            | ("bun", Some("x"))
            | ("npx", Some("--yes" | "-y"))
            | ("python" | "python3", Some("-m")) => {
                parts.next();
            }
            _ => {}
        }
        let script = parts.next()?;
        if script.is_empty() || script.starts_with('-') || script.contains(['{', '}', '$']) {
            return None;
        }
        let mut name = crate::validator::normalize_identity(script);
        if matches!(head.as_str(), "npx" | "uvx" | "bun") {
            name.truncate(name.find('@').unwrap_or(name.len()));
        }
        head = name;
    }
    (!head.is_empty() && !head.starts_with('-')).then_some(head)
}

fn same_program(command: &str, producer: &WorkUnit) -> bool {
    let launcher = crate::cli_runner::invocation_identity(command);
    let old_match = producer.authored_binaries.contains(&launcher);
    let Some(other) = producer.assigned_invocation.as_deref() else {
        return old_match;
    };
    let prior = crate::cli_runner::invocation_identity(other);
    // A previous writer or attempted repair could have used the same
    // launcher. Only separate a single identified source turn.
    if old_match
        && (prior != launcher
            || producer.last_attempt != Some(0)
            || producer
                .authored_by
                .iter()
                .any(|k| Some(k) != producer.assigned_cli.as_ref()))
    {
        return true;
    }
    same_entry(command, other, old_match || prior == launcher)
}

fn same_entry(command: &str, other: &str, fallback: bool) -> bool {
    match (entry_point(command), entry_point(other)) {
        (Some(a), Some(b)) => a == b,
        _ => fallback,
    }
}

/// Before a report is written only the configured worker programs are known.
/// The actual receipt still checks the full author history and observed providers.
pub(crate) fn report_reviewer(writer: &crate::AgenticCli, reviewer: &crate::AgenticCli) -> bool {
    let first = writer.headless_invocation.as_str();
    let second = reviewer.headless_invocation.as_str();
    !first.trim().is_empty()
        && !second.trim().is_empty()
        && !seat_id::is_stand_in(&writer.key)
        && !seat_id::is_stand_in(&reviewer.key)
        && seat_id::family(&writer.key) != seat_id::family(&reviewer.key)
        && !same_entry(
            first,
            second,
            crate::cli_runner::invocation_identity(first)
                == crate::cli_runner::invocation_identity(second),
        )
}

fn method_for(
    run: &RunAssurance,
    unit: &WorkUnit,
    units: &[WorkUnit],
    role: Role,
    (attempt, model): (u32, Option<&str>),
    seat: Option<&str>,
    distinct: bool,
) -> ReviewMethod {
    let Some(key) = seat.filter(|s| !s.trim().is_empty()) else {
        return ReviewMethod::Unverified;
    };
    if seat_id::is_stand_in(key) {
        return match standin::binding_for(run, Some(key)) {
            Some(b)
                if b.role == role
                    && !b.abandoned
                    && !b.invocation.is_empty()
                    && b.ord == Some(unit.ord)
                    && (b.attempt == Some(attempt)
                        || (b.attempt.is_none() && role == Role::Evaluator))
                    && b.state != standin::STATE_FAILED =>
            {
                if attempt == 0 && verified_change(run, units, unit, b, model) {
                    ReviewMethod::DifferentModel
                } else {
                    ReviewMethod::FreshSession
                }
            }
            _ => ReviewMethod::Unverified,
        };
    }
    // Distinct logins and alternate models on the writer's program do not
    // constitute another agent. Keep the engine's stricter identity checks too.
    // The evaluator is the unit's worker. For delegated judges and QE the
    // executor's network observations are not the reviewer's. Trust only
    // those turns' actual verdicts and the durable conflict/author records.
    let observed = if role == Role::Evaluator {
        unit.observed_providers.as_slice()
    } else {
        &[]
    };
    if !distinct || pipeline::reviewer_conflict(units, unit, key, Some(observed)).is_some() {
        return ReviewMethod::Unverified;
    }
    let mut authors = pipeline::work_authors(units, unit.ord);
    let Some(inputs) = inputs::select(units, unit) else {
        return ReviewMethod::Unverified;
    };
    // A disqualifying seat history does not by itself establish a subject.
    if role == Role::Evaluator
        && inputs.is_empty()
        && run.parties.is_empty()
        && pipeline::report_gatherer_seats(units, unit).is_empty()
    {
        return ReviewMethod::Unverified;
    }
    // Use the launch saved for this turn. An alias must not make the
    // producer its own reviewer, even if a registry entry changed since.
    if role == Role::Evaluator && unit.assigned_cli.as_deref() == Some(key) {
        if let Some(command) = unit.assigned_invocation.as_deref() {
            if inputs
                .iter()
                .filter(|i| i.contributes_to_work() && !i.own_clean_context(units, unit, key))
                .any(|i| same_program(command, i.unit))
            {
                return ReviewMethod::Unverified;
            }
        }
    }
    let mut providers = Vec::new();
    for input in inputs
        .iter()
        .filter(|i| i.required_input && i.contributes_to_work())
    {
        let producer = input.unit;
        if input.own_clean_context(units, unit, key) {
            // Only this reviewer's own entry is left out. Whoever else gathered here, such as
            // the lead who accepted the read, still counts.
            authors.extend(
                producer
                    .gathered_by
                    .iter()
                    .filter(|s| s.as_str() != key)
                    .cloned(),
            );
            continue;
        }
        authors.extend(producer.assigned_cli.iter().cloned());
        authors.extend(producer.gathered_by.iter().cloned());
        authors.extend(producer.authored_by.iter().cloned());
        providers.extend(producer.observed_providers.iter().cloned());
    }
    if crate::observed_provider::shares_identity(key, Some(observed), &authors, &providers)
        .is_some()
    {
        return ReviewMethod::Unverified;
    }
    authors.extend(run.parties.iter().cloned());
    if role != Role::Evaluator {
        authors.extend(unit.assigned_cli.iter().chain(&unit.authored_by).cloned());
    }
    if authors.is_empty()
        || authors
            .iter()
            .any(|s| seat_id::family(s) == seat_id::family(key))
    {
        return ReviewMethod::Unverified;
    }
    ReviewMethod::OtherAgent
}

/// A QE turn may be carried through a later floor retry. Keep the original
/// verdict on its original attempt instead of crediting the retry as a review.
fn qe_turn<'a>(
    q: &'a domain::QeReview,
    attempt: u32,
    tree: Option<&str>,
) -> Option<&'a domain::QeReviewAttempt> {
    use crate::qe_acceptance::review::{BASIS_DISTINCT, BASIS_STAND_IN};
    let turn = q.attempts.last()?;
    (turn.status == "verdict"
        && turn.attempt == attempt
        && !domain::qe_attempt_unknown(&attempt)
        && !turn.session.trim().is_empty()
        && !turn.seat.trim().is_empty()
        && tree.is_some_and(|t| !t.trim().is_empty() && q.tree.as_deref() == Some(t))
        && if seat_id::is_stand_in(&turn.seat) {
            turn.basis == BASIS_STAND_IN
        } else {
            turn.basis == BASIS_DISTINCT && !turn.same_cli
        })
    .then_some(turn)
}

/// A stored answer counts for its original attempt and current inputs only. The
/// original fold remains authoritative for all of its other checks and vetoes.
pub(crate) fn current(
    store: &dyn GraphRead,
    run: &RunAssurance,
    units: &[WorkUnit],
    unit: &WorkUnit,
    decision: &ReviewCheck,
    at_tree: Option<&str>,
) -> bool {
    unit.status == domain::UnitStatus::Done
        && decision.accepted
        && decision.method != ReviewMethod::Unverified
        && matches_history(store, run, units, unit, decision, at_tree)
        // The historical verdict stands. An unknown contributor prevents
        // proving a different agent or model, not a fresh session.
        && (decision.method == ReviewMethod::FreshSession
            || super::bom::outside_step(store, units, unit).is_none())
}

/// Also used BEFORE an explicit operator judgment. A rejected gate can
/// contain a valid reviewer answer. A separate judge did not answer.
pub(super) fn held_review(
    store: &dyn GraphRead,
    run: &RunAssurance,
    units: &[WorkUnit],
    unit: &WorkUnit,
    decision: &ReviewCheck,
    at_tree: Option<&str>,
) -> bool {
    unit.status == domain::UnitStatus::Rejected
        && !decision.accepted
        && decision.role == Role::Evaluator
        && matches_observation(store, run, units, unit, decision, at_tree)
}

/// Identifies an observation only. Use current() to decide whether a result earns credit.
pub(super) fn matches_history(
    store: &dyn GraphRead,
    run: &RunAssurance,
    units: &[WorkUnit],
    unit: &WorkUnit,
    decision: &ReviewCheck,
    at_tree: Option<&str>,
) -> bool {
    run.effective_review_minimum().allows(decision.method)
        && matches_observation(store, run, units, unit, decision, at_tree)
}

// A person can judge the work of the same agent. That fact never
// qualifies that agent to satisfy an independent-review minimum.
fn matches_observation(
    store: &dyn GraphRead,
    run: &RunAssurance,
    units: &[WorkUnit],
    unit: &WorkUnit,
    decision: &ReviewCheck,
    at_tree: Option<&str>,
) -> bool {
    let Some(receipt) = unit.assurance.as_ref() else {
        return false;
    };
    let Some(saved) = decision.subject.as_deref() else {
        return false;
    };
    if decision.ord != unit.ord
        || unit.last_attempt != Some(receipt.attempt)
        || decision.outcome != ReviewOutcome::Pass
        || !receipt.reviews.contains(decision)
    {
        return false;
    }
    // A movable unit or a presented role is not the decision log. Use the
    // last committed evaluation of this exact occurrence; revalidate that
    // decision against the current materials and policy below.
    let Ok(Some(at_gate)) =
        super::bom::history::latest(store, &unit.session_id, unit, receipt.attempt)
    else {
        return false;
    };
    if at_gate.status != unit.status
        || at_gate.role != unit.role
        || at_gate.gate != unit.gate
        || at_gate.facts.tree != receipt.tree
        || at_gate.facts.model != receipt.observed_model
        || at_gate.assigned_seat != unit.assigned_cli
        || at_gate.facts.executing_seat != receipt.executing_seat
        || !at_gate
            .facts
            .judgments
            .iter()
            .any(|j| &j.decision == decision)
    {
        return false;
    }
    let evidence_tree = receipt.tree.as_deref().or_else(|| {
        unit.worktree_guarded
            .then_some(unit.worktree_baseline.as_ref())
            .flatten()
            .map(|b| b.tree.as_str())
    });
    if at_tree.is_some() && at_tree != evidence_tree {
        return false;
    }
    if decision.attempt != receipt.attempt {
        // Only an immutable prior PASS, still bound to the current answers,
        // may be used on an explicitly armed retry that ran no worker.
        return replay::evaluator(store, run, units, unit, receipt).is_some_and(|mut original| {
            original.accepted = decision.accepted;
            original == *decision
        });
    }
    let seat = decision.seat.as_deref();
    let role_matches = match decision.role {
        Role::Evaluator => {
            unit.role == crate::workflow::PhaseRole::Evaluator
                && seat == unit.assigned_cli.as_deref()
        }
        Role::Judge => {
            seat == receipt.judge.as_deref()
                || standin::binding_for(run, seat)
                    .is_some_and(|b| b.role == Role::Judge && b.attempt == Some(receipt.attempt))
        }
        Role::QeReviewer => unit.qe_review.as_ref().is_some_and(|q| {
            q.outcome == "pass"
                && q.verdict.as_deref() == Some("PASS")
                && qe_turn(q, receipt.attempt, evidence_tree)
                    .is_some_and(|a| Some(a.seat.as_str()) == seat)
        }),
        _ => false,
    };
    role_matches
        && method_for(
            run,
            unit,
            units,
            decision.role,
            (receipt.attempt, receipt.observed_model.as_deref()),
            seat,
            true,
        ) == decision.method
        && fingerprint(
            store,
            units,
            unit,
            receipt.attempt,
            receipt.tree.as_deref(),
            receipt.observed_model.as_deref(),
        )
        .as_deref()
            == Some(saved)
}

/// The host derives the tree from the immutable item it will actually send.
/// This is evidence for one guard. It never grants permission to publish.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryReview {
    pub required: bool,
    pub independently_reviewed: bool,
    pub approval_required: bool,
    pub bypass_enabled: bool,
    pub blocked: bool,
    pub tree: String,
}

pub(crate) fn record(
    store: &dyn GraphRead,
    run: &RunAssurance,
    unit: &WorkUnit,
    receipt: &mut AssuranceReceipt,
    facts: Decisions<'_>,
) {
    use ReviewOutcome::*;
    if facts.evaluator.is_none() && facts.judge.is_none() && facts.qe.is_none() {
        return;
    }
    let units = domain::review_units(store, &unit.session_id).ok();
    let attempt = receipt.attempt;
    // Checking a rule or retrying the judge did not execute this evaluator
    // again. Its original attempt stays visible even when this gate can now
    // accept work which was held by another check.
    if !facts.seat_ran
        && facts.status == StepStatus::Ok
        && facts
            .evaluator
            .is_some_and(|v| v.pass && v.token.as_deref() == Some("PASS"))
    {
        if let Some(mut check) = units
            .as_ref()
            .and_then(|us| replay::evaluator(store, run, us, unit, receipt))
        {
            check.accepted = facts.approved && check.method != ReviewMethod::Unverified;
            receipt.reviews.push(check);
        }
    }
    let model = receipt.observed_model.as_deref();
    let fingerprint = units
        .as_ref()
        .and_then(|us| fingerprint(store, us, unit, attempt, receipt.tree.as_deref(), model));
    let mut add = |role, seat: Option<&str>, distinct, outcome| {
        let outcome = if facts.status == StepStatus::Ok {
            outcome
        } else {
            Unavailable
        };
        let method = units.as_ref().map_or(ReviewMethod::Unverified, |us| {
            method_for(run, unit, us, role, (attempt, model), seat, distinct)
        });
        receipt.reviews.push(ReviewCheck {
            role,
            ord: unit.ord,
            attempt,
            seat: seat.map(str::to_owned),
            method,
            outcome,
            accepted: facts.approved
                && outcome == Pass
                && fingerprint.is_some()
                && method != ReviewMethod::Unverified,
            subject: fingerprint.clone(),
        });
    };
    if let Some(e) = facts.evaluator.filter(|_| facts.seat_ran) {
        add(
            Role::Evaluator,
            unit.assigned_cli.as_deref(),
            receipt.ran.iter().any(|i| i == DISTINCT_EVALUATOR)
                || receipt.roles.as_ref().is_some_and(|roles| {
                    roles.iter().any(|r| {
                        r.filled == super::FILLED_REAL
                            && r.role == Role::Evaluator.as_str()
                            && r.ord == Some(unit.ord)
                            && r.attempt == Some(attempt)
                            && r.state == standin::STATE_ANSWERED
                            && r.seat == unit.assigned_cli
                    })
                }),
            match e.token.as_deref() {
                Some("PASS") if e.pass => Pass,
                Some("FAIL") => ChangesRequested,
                _ => Unavailable,
            },
        );
    }
    if let Some(j) = facts.judge {
        use crate::validator::JudgeDecision;
        add(
            Role::Judge,
            j.judge_cli.as_deref(),
            j.judge_distinct == Some(true),
            if j.seat_failure.is_some() || j.judge_cli.is_none() {
                Unavailable
            } else {
                match (facts.judge_decision, j.pass) {
                    (Some(JudgeDecision::Pass), true) => Pass,
                    (Some(JudgeDecision::Reject), false) => ChangesRequested,
                    _ => Unavailable,
                }
            },
        );
    }
    if let Some(q) = facts.qe.filter(|_| facts.seat_ran) {
        let last = qe_turn(q, attempt, receipt.tree.as_deref());
        add(
            Role::QeReviewer,
            last.map(|a| a.seat.as_str()),
            last.is_some_and(|a| !a.same_cli),
            match (last, q.outcome.as_str(), q.verdict.as_deref()) {
                (Some(_), "pass", Some("PASS")) => Pass,
                (Some(_), "fail", Some("FAIL")) => ChangesRequested,
                _ => Unavailable,
            },
        );
    }
}
