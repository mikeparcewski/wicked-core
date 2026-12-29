//! The only release candidate, used for both the card and the numbered answer.
//! It changes a private copy of the job. It never answers a delivery gate.
use crate::assurance::{bom, review_policy, RuleOff};
use crate::domain::{AgentSession, SessionStatus, UnitStatus, WorkUnit};
use crate::interaction::{InteractionKind, InteractionRequest, InteractionStatus};
use crate::workflow::{GateSpec, HumanDecision};
use wicked_apps_core::{Decision, GraphStore};

pub(super) fn prepare(
    store: &dyn GraphStore,
    run: &AgentSession,
    units: &[WorkUnit],
    open: &[InteractionRequest],
    off: RuleOff,
    by: &str,
) -> anyhow::Result<Option<AgentSession>> {
    let [row] = open else { return Ok(None) };
    let Some(ord) = row.ord.filter(|o| *o > 0) else {
        return Ok(None);
    };
    let kind = row.gate_kind.as_deref();
    let ix = run.unit_ix;
    let initial = ix == 0
        && kind == Some("escalation")
        && super::stand_in_gate::gate_open(units.first())
        && units.first().is_some_and(|u| u.ord == ord)
        && run.assurance.pending_stand_in.as_ref().is_some_and(|p| {
            p.attempt == run.attempt
                && p.role == crate::standin::Role::Evaluator
                && units
                    .iter()
                    .any(|u| u.ord == p.ord && u.role == crate::workflow::PhaseRole::Evaluator)
        })
        && crate::standin::active(&run.assurance)
        && !run.assurance.reduced()
        && run.assurance.apps.is_none()
        && run.assurance.delivery_decision.is_none();
    if run.status != SessionStatus::AwaitingHuman
        || row.kind != InteractionKind::Gate
        || row.status != InteractionStatus::Open
        || row.session_id != run.id
        || !(1..u32::MAX).contains(&row.gate_seq)
        || (!initial && (ix == 0 || !matches!(kind, Some(bom::HOLD | "terminal" | "deliver"))))
        || ix > units.len()
        || super::team_gate::transport_gate_open(run)
        || super::team_gate::dispute_gate_open(run)
        || super::power_gate::held_pause(run).is_some()
        || run.team_plan.as_ref().is_some_and(|p| {
            p.pending.is_some()
                || p.send_back.is_some()
                || p.rescored.is_some()
                || !p.plan_lines.is_empty()
                || !p.edits.is_empty()
        })
        || (!initial && super::stand_in_gate::gate_open(units.get(ix)))
    {
        return Ok(None);
    }
    let tree = if initial {
        None
    } else if let Some(next) = units.get(ix) {
        if kind == Some("terminal")
            || next.ord != ord
            || ix + 1 != units.len()
            || !crate::deliver_lift::is_deliver_unit(next)
            || !matches!(next.status, UnitStatus::Pending | UnitStatus::Distributed)
            || next.last_attempt.is_some()
            || next.denial.is_some()
        {
            return Ok(None);
        }
        if super::review_gate::tree_bound(run, next) {
            let Ok((proof, head)) = super::review_gate::delivery(store, run) else {
                return Ok(None);
            };
            if !proof.blocked || !proof.required {
                return Ok(None);
            }
            if kind == Some("deliver")
                && !run.assurance.delivery_decision.as_ref().is_some_and(|d| {
                    !d.approved && d.opening == row.gate_seq && d.covers(ord, &proof.tree, &head)
                })
            {
                return Ok(None);
            }
            Some(proof.tree)
        } else {
            None
        }
    } else {
        let last = &units[ix - 1];
        if kind == Some("deliver")
            || last.ord != ord
            || (kind == Some("terminal") && !matches!(last.gate, GateSpec::HumanConfirm { .. }))
        {
            return Ok(None);
        }
        let tree = super::current_worktree_tree_readonly(store, run);
        if (run.workdir.is_some() || run.repo_ref.is_some()) && tree.is_none() {
            return Ok(None);
        }
        tree
    };
    if matches!(
        super::phase_boundary_claim(store, run, &run.id)?.decision,
        Decision::Deny
    ) || super::team_gate::refuse_answer(run, &HumanDecision::ReleaseReview).is_err()
    {
        return Ok(None);
    }
    let mut next = run.clone();
    if !review_policy::prepare_release(
        store,
        &mut next,
        units,
        tree.as_deref(),
        off,
        by,
        crate::interaction::now_millis(),
    )? {
        return Ok(None);
    }
    if super::refuse_before_resolving(
        store,
        &next,
        units,
        &run.id,
        &HumanDecision::ReleaseReview,
        Some(by),
        false,
        false,
    )
    .is_err()
    {
        return Ok(None);
    }
    Ok(Some(next))
}
