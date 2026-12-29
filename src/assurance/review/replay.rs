//! A check-only retry is another gate decision about the original answer.
//! Bind the original evaluation to the exact current material before counting
//! it. Neither a role label nor a successful second gate is a new evaluation.
use super::*;

pub(super) fn bound_retry(u: &WorkUnit, source: u32) -> bool {
    u.role == crate::workflow::PhaseRole::Evaluator
        && u.tool_cmd.is_none()
        && u.last_attempt.is_some_and(|latest| source < latest)
        && u.requested_rejudge
            .as_ref()
            .is_some_and(|r| r.consumed && r.attempt == source)
}

/// Obtain the original answer from immutable history. The saved resolution
/// belongs to the current gate. The engine's attempt record belongs to the
/// seat. They must name the same bytes and same seat on the same unit.
pub(super) fn evaluator(
    store: &dyn GraphRead,
    run: &RunAssurance,
    units: &[WorkUnit],
    unit: &WorkUnit,
    receipt: &AssuranceReceipt,
) -> Option<ReviewCheck> {
    let source = unit.requested_rejudge.as_ref()?.attempt;
    if !bound_retry(unit, source) || unit.last_attempt != Some(receipt.attempt) {
        return None;
    }
    let saved =
        super::super::bom::history::latest(store, &unit.session_id, unit, source).ok()??;
    if saved.output_attempt != Some(source)
        || saved.facts.attempt != source
        || saved.facts.tree != receipt.tree
    {
        return None;
    }
    let seat = unit.assigned_cli.as_deref()?;
    if saved.facts.executing_seat.as_deref() != Some(seat) || receipt.executing_seat.is_some() {
        return None;
    }
    let bytes = saved_at(store, unit, receipt.attempt)?;
    if saved.output_digest.as_deref()
        != Some(format!("{:x}", sha2::digest::Output::<Sha256>::from(bytes)).as_str())
        || crate::assurance::bom::attempt_output(store, unit, source)? != bytes
    {
        return None;
    }
    let mut checks = saved
        .facts
        .judgments
        .iter()
        .map(|j| &j.decision)
        .filter(|d| d.role == Role::Evaluator);
    let original = checks.next()?;
    if checks.next().is_some()
        || original.ord != unit.ord
        || original.attempt != source
        || original.seat.as_deref() != Some(seat)
        || original.outcome != ReviewOutcome::Pass
    {
        return None;
    }
    let model = saved.facts.model.as_deref();
    let expected = fingerprint(store, units, unit, source, receipt.tree.as_deref(), model)?;
    if original.subject.as_deref() != Some(expected.as_str()) {
        return None;
    }
    // Check the original binding and today's conflict set, without claiming a
    // model ran on the latest gate-only turn.
    let mut producer = unit.clone();
    producer.last_attempt = Some(source);
    let method = method_for(
        run,
        &producer,
        units,
        Role::Evaluator,
        (source, model),
        Some(seat),
        true,
    );
    (method == original.method).then(|| original.clone())
}
