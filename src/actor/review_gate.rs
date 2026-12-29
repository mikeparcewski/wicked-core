//! Enforce the same run contract read by workflow_bom. No additional
//! approval can satisfy a missing independent review.
use crate::assurance::{bom, validation, DeliveryReview};
use crate::domain::{AgentSession, WorkUnit};
use wicked_apps_core::GraphStore;

// The final tool has already run. There is no seat to reassign here.
// Both the open question and a refused approval describe the same next step.
fn hold_reason(session: &AgentSession, units: &[WorkUnit], ord: u32) -> String {
    if bom::requires_other(&session.assurance)
        && !units.is_empty()
        && units
            .iter()
            .all(|u| u.tool_cmd.is_some() && u.status == crate::domain::UnitStatus::Done)
    {
        return format!(
            "REVIEW_REQUIRED: Step {ord} needs an independent review. This job ran only tools \
             and has no review step. You can stop this job here. To add a reviewer, start a new \
             job with a review step and an eligible agent."
        );
    }
    bom::explanation(&session.assurance, ord)
}

pub(super) fn completion_hold(
    store: &dyn GraphStore,
    session: &AgentSession,
    units: &[WorkUnit],
) -> anyhow::Result<Option<String>> {
    if session.assurance.review_minimum.is_default()
        || !bom::eligibility(store, session, units)?.required()
    {
        return Ok(None);
    }
    if !crate::document_rules::current(session, units) {
        return Ok(Some(
            "REVIEW_REQUIRED: the current document does not match a verified review. \
             Send it back for review before completing the job."
                .to_string(),
        ));
    }
    let tree = super::current_worktree_tree_readonly(store, session);
    if session.repo_ref.is_some() && session.workdir.is_some() && tree.is_none() {
        return Ok(Some("REVIEW_REQUIRED: cannot identify the current tree for independent review. Restore the worktree and retry.".to_owned()));
    }
    Ok(validation::missing_review(store, session, tree.as_deref())?
        .map(|ord| hold_reason(session, units, ord)))
}

/// A custom tool called "deliver" can also finish a workflow without a
/// checkout. Keep its ordinary gate. A missing part of a Git delivery
/// (including a previously recorded decision) must still fail closed.
pub(super) fn tree_bound(session: &AgentSession, unit: &WorkUnit) -> bool {
    crate::deliver_lift::is_deliver_unit(unit)
        && (session.repo_ref.is_some()
            || session.workdir.is_some()
            || session.base_commit.is_some()
            || session.verified_tree.is_some()
            || session.run_branch.is_some()
            || session.revision_of.is_some()
            || !session.delivered_trees.is_empty()
            || session.assurance.delivery_decision.is_some()
            || unit.run_base_commit.is_some()
            || unit.worktree_baseline.is_some()
            || unit
                .tool_cmd
                .as_deref()
                .and_then(crate::deliver_lift::deliver_nonce)
                .is_some())
}

pub(super) fn delivery(
    store: &dyn GraphStore,
    session: &AgentSession,
) -> anyhow::Result<(DeliveryReview, String)> {
    let unavailable =
        || anyhow::anyhow!("REVIEW_REQUIRED: identify the current tree and commit before delivery");
    let worktree = session.workdir.as_deref().ok_or_else(unavailable)?;
    let repo_ref = session.repo_ref.as_deref().ok_or_else(unavailable)?;
    let repo = crate::repo::get_repo(store, repo_ref)
        .map_err(|_| unavailable())?
        .ok_or_else(unavailable)?;
    let now = crate::worktree_guard::delivery_snapshot_readonly(
        std::path::Path::new(worktree),
        std::path::Path::new(&repo.root_path),
    )
    .map_err(|_| unavailable())?;
    Ok((
        validation::delivery_evidence(store, session, &now.tree)?,
        now.head,
    ))
}

pub(super) fn confirm(
    store: &dyn GraphStore,
    session: &mut AgentSession,
    units: &[WorkUnit],
    open: &[crate::interaction::InteractionRequest],
    decision: &crate::workflow::HumanDecision,
) -> anyhow::Result<()> {
    if let Some(approval) = check(store, session, units, open, decision)? {
        session.assurance.delivery_decision = Some(approval);
    }
    Ok(())
}

/// The same decision for a gate card and an actual answer. Only confirm
/// may install the proposed approval, after checking the current opening.
pub(super) fn check(
    store: &dyn GraphStore,
    session: &AgentSession,
    units: &[WorkUnit],
    open: &[crate::interaction::InteractionRequest],
    decision: &crate::workflow::HumanDecision,
) -> anyhow::Result<Option<crate::assurance::DeliveryDecision>> {
    use crate::workflow::HumanDecision;
    // An ordinary rejection or send-back must remain possible even when
    // review is missing. It never authorizes a delivery.
    let gate = open
        .iter()
        .find(|r| r.kind == crate::interaction::InteractionKind::Gate);
    let kind = gate.and_then(|r| r.gate_kind.as_deref());
    if kind == Some(bom::HOLD)
        && !matches!(
            decision,
            HumanDecision::Reject | HumanDecision::RequestChanges { .. }
        )
    {
        anyhow::bail!(
            "{}",
            hold_reason(session, units, gate.and_then(|r| r.ord).unwrap_or(0))
        );
    }
    if !matches!(
        decision,
        HumanDecision::Approve { .. } | HumanDecision::AmendIntent { .. }
    ) {
        return Ok(None);
    }
    let terminal = session.unit_ix >= units.len() || kind == Some("terminal");
    let is_delivery = units
        .get(session.unit_ix)
        .is_some_and(crate::deliver_lift::is_deliver_unit);
    if !terminal && !is_delivery {
        return Ok(None);
    }
    if !session.assurance.review_minimum.is_default()
        && bom::eligibility(store, session, units)?.required()
        && matches!(
            decision,
            HumanDecision::AmendIntent { .. } | HumanDecision::Approve { amend: Some(_), .. }
        )
    {
        anyhow::bail!("REVIEW_REQUIRED: send the changed request back for independent review before approving it");
    }
    if terminal || (is_delivery && !tree_bound(session, &units[session.unit_ix])) {
        if let Some(why) = completion_hold(store, session, units)? {
            anyhow::bail!(why);
        }
    } else if kind == Some("deliver") {
        // Only the plain answer can approve this opening. Refuse edits
        // before an expensive tree snapshot or coverage read on each probe.
        anyhow::ensure!(
            matches!(decision, HumanDecision::Approve { amend: None, .. }),
            "DELIVERY_CHANGED: send edits back before approving delivery"
        );
        let (proof, head) = delivery(store, session)?;
        let unit = &units[session.unit_ix];
        if proof.blocked {
            anyhow::bail!("{}", bom::explanation(&session.assurance, unit.ord));
        }
        let record = session.assurance.delivery_decision.as_ref().filter(|d| {
            d.covers(unit.ord, &proof.tree, &head)
                && !d.approved
                && gate.is_some_and(|r| r.ord == Some(d.ord) && r.gate_seq == d.opening)
        }).ok_or_else(|| anyhow::anyhow!(
            "DELIVERY_CHANGED: this request no longer matches the tree and commit. Request a new review."
        ))?;
        return Ok(Some(crate::assurance::DeliveryDecision {
            approved: true,
            ..record.clone()
        }));
    }
    Ok(None)
}

#[cfg(test)]
#[test]
fn strict_tool_write_without_agents_explains_stop_and_a_new_start() -> anyhow::Result<()> {
    use crate::actor::{gate_actions::gate_actions, sessions_detail_fold_tests::session};
    use crate::assurance::{AssuranceReceipt, ReviewMinimum};
    use crate::domain::{put_nodes, UnitStatus};
    use crate::workflow::{HumanDecision, PhaseRole};
    use wicked_apps_core::{open_store, ToNode};

    let mut db = open_store(Some(":memory:"))?;
    let mut job = session("tool");
    job.assurance.review_minimum = ReviewMinimum::OtherAgent;
    job.unit_ix = 1;
    let mut tool = WorkUnit::pending("tool:write", "tool", 1, "work");
    tool.role = PhaseRole::Neutral;
    tool.structured_description = true;
    tool.tool_cmd = Some(vec!["fixture".into()]);
    tool.assigned_cli = Some("fixture".into());
    tool.last_attempt = Some(0);
    tool.status = UnitStatus::Done;
    assert!(!bom::planned_eligibility(std::slice::from_ref(&tool)).required());
    let mut receipt = AssuranceReceipt::for_run(&job.assurance, 0);
    receipt.tree_changed = Some(true);
    tool.assurance = Some(receipt);
    bom::history::commit(&mut db, &tool, Some(&job), None, None, None)?;
    let units = [tool];
    let mut gate = crate::interaction::open_gate("tool", 1, Some(1), "hold", bom::HOLD, 1);
    gate.gate_seq = 1;
    put_nodes(&mut db, &[job.to_node(), gate.to_node()])?;

    let prompt = completion_hold(&db, &job, &units)?.expect("strict review hold");
    let actions = gate_actions(&db, &job.id)?.unwrap().actions;
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].intent, "stop");
    assert!(prompt.contains("no review step") && prompt.contains("start a new job"));
    job.clis = vec!["claude".into(), "codex".into()];
    put_nodes(&mut db, &[job.to_node()])?;
    assert_eq!(completion_hold(&db, &job, &units)?.as_ref(), Some(&prompt));
    let actions = gate_actions(&db, &job.id)?.unwrap().actions;
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].intent, "stop");
    assert!(!prompt.contains("Choose") && !prompt.contains("revise the plan"));
    let approve = HumanDecision::Approve {
        amend: None,
        amend_scope: Default::default(),
    };
    assert_eq!(
        check(&db, &job, &units, &[gate], &approve)
            .unwrap_err()
            .to_string(),
        prompt
    );
    assert!(job.assurance.delivery_decision.is_none());
    // An ordinary agent step retains its existing advice.
    let mut ordinary = units;
    ordinary[0].tool_cmd = None;
    assert_eq!(
        hold_reason(&job, &ordinary, 1),
        bom::explanation(&job.assurance, 1)
    );
    Ok(())
}
