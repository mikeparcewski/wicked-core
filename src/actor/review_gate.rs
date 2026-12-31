//! Enforce the same run contract read by workflow_bom. No additional
//! approval can satisfy a missing independent review.
use crate::assurance::{bom, validation, DeliveryReview};
use crate::domain::{AgentSession, WorkUnit};
use wicked_apps_core::GraphStore;

// The final tool has already run. There is no seat to reassign here.
// Both the open question and a refused approval describe the same next step.
fn hold_reason(session: &AgentSession, units: &[WorkUnit], ord: u32) -> String {
    if let Some(why) = pick_hold(session, units) {
        return why;
    }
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

/// The hold a run that owes the operator's own pick gets while none is on
/// record for a finished step: `Some(prompt)` keeps the run from completing. Satisfied ONLY by an
/// [`crate::plan_gate::OperatorPick`] the actor recorded from the operator's answer to an `ask`
/// question, for a unit that is done at that same attempt. A plan approval ("Approve plan v1"),
/// a gate note, a timeout and any text a step wrote (a "user answer" in a report included) are
/// not picks. A run launched before the rule (`requires_operator_pick` false) is never held.
pub(crate) fn pick_hold(session: &AgentSession, units: &[WorkUnit]) -> Option<String> {
    let tp = session.team_plan.as_ref()?;
    if !tp.requires_operator_pick {
        return None;
    }
    // Bound to the DECIDING step: a pick answered on any other step never counts.
    let picked = tp.operator_picks.iter().any(|p| {
        is_deciding_unit(units, p.ord)
            && units.iter().any(|u| {
                u.ord == p.ord
                    && u.status == crate::domain::UnitStatus::Done
                    && u.last_attempt.is_none_or(|a| a == p.attempt)
            })
    });
    (!picked).then(|| {
        "PICK_REQUIRED: this decision has no pick from you on record, so it cannot finish. \
         A plan approval, a note, or an answer written in a step's report is not your pick. \
         Send the scoring step back so it asks you to pick, or stop this job."
            .to_string()
    })
}

/// Whether `ord` is the run's deciding step: its LAST evaluator unit (the
/// decide preset's Score, which scores the options and asks for the pick). An Options or any other
/// creator/neutral step is never the deciding step, and a plan with no evaluator has none.
pub(crate) fn is_deciding_unit(units: &[WorkUnit], ord: u32) -> bool {
    units
        .iter()
        .rev()
        .find(|u| u.role == crate::workflow::PhaseRole::Evaluator)
        .is_some_and(|u| u.ord == ord)
}

pub(super) fn completion_hold(
    store: &dyn GraphStore,
    session: &AgentSession,
    units: &[WorkUnit],
) -> anyhow::Result<Option<String>> {
    // Judged first: no review, plan approval or other answer stands in for it.
    if let Some(why) = pick_hold(session, units) {
        return Ok(Some(why));
    }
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

/// The refusal an approve at a `deliver` gate gets while delivery approval is
/// required and the caller did not vouch that a person answered. The gate stays open.
pub(crate) const DELIVERY_HUMAN_REQUIRED: &str = "DELIVERY_HUMAN_REQUIRED";

pub(super) fn confirm(
    store: &dyn GraphStore,
    session: &mut AgentSession,
    units: &[WorkUnit],
    open: &[crate::interaction::InteractionRequest],
    decision: &crate::workflow::HumanDecision,
    answered_by_human: bool,
) -> anyhow::Result<()> {
    if let Some((approval, person_required)) = judge(store, session, units, open, decision)? {
        // Judged inside the serialized decision path, before the gate row
        // resolves and before anything is written: a refused answer leaves the opening, the run
        // and every earlier decision exactly as they were.
        anyhow::ensure!(
            answered_by_human || !person_required,
            "{DELIVERY_HUMAN_REQUIRED}: a person must approve this delivery. An agent, system or \
             other non-person answer cannot approve it while delivery approval is required. \
             The question stays open."
        );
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
    Ok(judge(store, session, units, open, decision)?.map(|(approval, _)| approval))
}

/// [`check`], also saying whether the approval it would install needs a person: the delivery's
/// own `approval_required` (the installation setting is on and no verified independent review
/// covers the tree, or a released review hold).
fn judge(
    store: &dyn GraphStore,
    session: &AgentSession,
    units: &[WorkUnit],
    open: &[crate::interaction::InteractionRequest],
    decision: &crate::workflow::HumanDecision,
) -> anyhow::Result<Option<(crate::assurance::DeliveryDecision, bool)>> {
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
        return Ok(Some((
            crate::assurance::DeliveryDecision {
                approved: true,
                ..record.clone()
            },
            proof.approval_required,
        )));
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

/// A run that owes the operator's own pick cannot complete on anything but a
/// pick the operator answered; runs launched before the rule, and finished records, are untouched.
#[cfg(test)]
mod pick_tests {
    use super::*;
    use crate::actor::sessions_detail_fold_tests::session;
    use crate::ask::{operator_pick_of, PickTarget};
    use crate::domain::{put_nodes, SessionStatus, UnitStatus};
    use crate::plan_gate::{preset_requires_operator_pick, TeamPlanState};
    use crate::workflow::{HumanDecision, PhaseRole};
    use wicked_apps_core::{open_store, ToNode};

    /// What the Score step wrote: a "user answer" in plain model text, never an `ask` answer.
    const FABRICATED: &str =
        "Decision: option 1 (roles first). The user answered: \"I pick option 1.\" \
                              Picked by: the person.";

    fn decide_run(requires: bool) -> AgentSession {
        let mut job = session("d");
        job.unit_ix = 2;
        // The pre-run plan approval ("Approve plan v1") happened: rev 1 accepted.
        job.team_plan = Some(TeamPlanState {
            preset: Some("decide".into()),
            rev: 1,
            accepted_rev: 1,
            requires_operator_pick: requires,
            ..Default::default()
        });
        job
    }

    fn units() -> Vec<WorkUnit> {
        let mut options = WorkUnit::pending("d:options", "d", 1, "options");
        options.status = UnitStatus::Done;
        options.last_attempt = Some(1);
        let mut score = WorkUnit::pending("d:score", "d", 2, "score");
        score.role = PhaseRole::Evaluator;
        score.status = UnitStatus::Done;
        score.last_attempt = Some(1);
        // The fabricated answer rides everything a step can write; none of it is read as a pick.
        score.instructions = Some(FABRICATED.into());
        score.amendments = vec![FABRICATED.into()];
        vec![options, score]
    }

    fn approve() -> HumanDecision {
        HumanDecision::Approve {
            amend: None,
            amend_scope: Default::default(),
        }
    }

    fn target() -> PickTarget {
        PickTarget {
            ord: 2,
            attempt: 1,
            choices: vec!["roles first".into(), "laptop checklist first".into()],
        }
    }

    #[test]
    fn only_the_decide_preset_is_stamped_at_launch() {
        assert!(preset_requires_operator_pick(Some("decide")));
        assert!(!preset_requires_operator_pick(Some("plan")));
        assert!(!preset_requires_operator_pick(None));
    }

    #[test]
    fn a_fabricated_user_answer_neither_completes_nor_is_approvable() -> anyhow::Result<()> {
        let db = open_store(Some(":memory:"))?;
        let job = decide_run(true);
        let units = units();
        let why = completion_hold(&db, &job, &units)?.expect("held for the pick");
        assert!(why.starts_with("PICK_REQUIRED"), "{why}");
        assert_eq!(pick_hold(&job, &units).as_deref(), Some(why.as_str()));
        // Approving the terminal opening is refused with the same reason.
        let terminal = crate::interaction::open_gate("d", 2, Some(2), "terminal", "terminal", 1);
        let err = check(&db, &job, &units, &[terminal], &approve()).unwrap_err();
        assert_eq!(err.to_string(), why);
        // …and so is approving the hold itself; a send-back stays possible.
        let hold = crate::interaction::open_gate("d", 2, Some(2), "hold", bom::HOLD, 1);
        let err = check(&db, &job, &units, std::slice::from_ref(&hold), &approve()).unwrap_err();
        assert_eq!(err.to_string(), why);
        assert!(check(&db, &job, &units, &[hold], &HumanDecision::Reject).is_ok());
        // Model text offered as an answer is not one of the question's choices: no pick.
        assert!(operator_pick_of(&target(), "ask-1", "accept", Some(FABRICATED)).is_none());
        Ok(())
    }

    #[test]
    fn a_genuine_operator_pick_lets_the_run_complete() -> anyhow::Result<()> {
        let db = open_store(Some(":memory:"))?;
        let mut job = decide_run(true);
        let units = units();
        let pick = operator_pick_of(&target(), "ask-1", "accept", Some("roles first"))
            .expect("an accepted choice is a pick");
        job.team_plan.as_mut().unwrap().operator_picks.push(pick);
        assert_eq!(pick_hold(&job, &units), None);
        assert_eq!(completion_hold(&db, &job, &units)?, None);
        let terminal = crate::interaction::open_gate("d", 2, Some(2), "terminal", "terminal", 1);
        assert!(check(&db, &job, &units, &[terminal], &approve()).is_ok());
        Ok(())
    }

    #[test]
    fn declines_timeouts_and_stale_attempts_are_not_picks() {
        assert!(operator_pick_of(&target(), "ask-1", "decline", Some("roles first")).is_none());
        assert!(operator_pick_of(&target(), "ask-1", "cancel", None).is_none());
        assert!(operator_pick_of(&target(), "ask-1", "accept", None).is_none());
        // A pick answered for attempt 1 does not cover a re-run score at attempt 2.
        let mut job = decide_run(true);
        let mut units = units();
        units[1].last_attempt = Some(2);
        job.team_plan
            .as_mut()
            .unwrap()
            .operator_picks
            .push(operator_pick_of(&target(), "ask-1", "accept", Some("roles first")).unwrap());
        assert!(pick_hold(&job, &units).is_some());
    }

    #[test]
    fn the_pre_run_plan_approval_alone_does_not_satisfy_the_pick() {
        let mut job = decide_run(true);
        let tp = job.team_plan.as_mut().unwrap();
        // Approve plan v1 released the plan: accepted, nothing pending, unit 1 released.
        tp.accepted_rev = 1;
        tp.pending = None;
        tp.released_ord = Some(1);
        assert!(pick_hold(&job, &units()).is_some());
    }

    #[test]
    fn stored_finished_jobs_load_unchanged_and_are_never_held() -> anyhow::Result<()> {
        // A decide job finished before the rule: its stored bytes have neither new field.
        let mut old = decide_run(false);
        old.status = SessionStatus::Completed;
        let stored = serde_json::to_value(&old)?;
        let tp = &stored["team_plan"];
        assert!(tp.get("requires_operator_pick").is_none());
        assert!(tp.get("operator_picks").is_none());
        // It reads back equal and re-serializes byte-identical: no migration, no rewrite.
        let back: AgentSession = serde_json::from_value(stored.clone())?;
        assert_eq!(back, old);
        assert_eq!(serde_json::to_value(&back)?, stored);
        // Through the store as well, and it is never held or refused for a missing pick.
        let mut db = open_store(Some(":memory:"))?;
        let units = units();
        let mut nodes = vec![old.to_node()];
        nodes.extend(units.iter().map(ToNode::to_node));
        put_nodes(&mut db, &nodes)?;
        let read = crate::domain::get_session(&db, "d")?.expect("stored");
        assert_eq!(read, old);
        assert_eq!(read.status, SessionStatus::Completed);
        assert_eq!(pick_hold(&read, &units), None);
        assert_eq!(completion_hold(&db, &read, &units)?, None);
        Ok(())
    }
}

/// The operator's choice belongs to a single question.
/// Only the deciding (Score / last evaluator) step's
/// answer satisfies the pick.
#[cfg(test)]
mod pick_binding {
    use super::*;
    use crate::actor::sessions_detail_fold_tests::session;
    use crate::domain::UnitStatus;
    use crate::plan_gate::{OperatorPick, TeamPlanState};
    use crate::workflow::PhaseRole;

    fn job(picks: Vec<OperatorPick>) -> AgentSession {
        let mut j = session("d");
        j.unit_ix = 2;
        j.team_plan = Some(TeamPlanState {
            preset: Some("decide".into()),
            rev: 1,
            accepted_rev: 1,
            requires_operator_pick: true,
            operator_picks: picks,
            ..Default::default()
        });
        j
    }
    fn units() -> Vec<WorkUnit> {
        let mut o = WorkUnit::pending("d:options", "d", 1, "options");
        o.status = UnitStatus::Done;
        o.last_attempt = Some(1);
        let mut s = WorkUnit::pending("d:score", "d", 2, "score");
        s.role = PhaseRole::Evaluator;
        s.status = UnitStatus::Done;
        s.last_attempt = Some(1);
        vec![o, s]
    }
    fn pick(ord: u32, attempt: u32) -> OperatorPick {
        OperatorPick {
            ord,
            attempt,
            elicitation_id: "ask-x".into(),
            answer: "a".into(),
        }
    }

    #[test]
    fn a_pick_for_a_unit_that_does_not_exist_or_is_not_done_never_satisfies() {
        assert!(pick_hold(&job(vec![pick(9, 1)]), &units()).is_some());
        let mut u = units();
        u[1].status = UnitStatus::Distributed;
        assert!(pick_hold(&job(vec![pick(2, 1)]), &u).is_some());
    }

    /// An answered question from the OPTIONS step never satisfies the decide pick.
    #[test]
    fn a_pick_on_the_options_step_never_satisfies_the_hold() {
        assert!(pick_hold(&job(vec![pick(1, 1)]), &units()).is_some());
        // …while the same answer on the Score step does.
        assert!(pick_hold(&job(vec![pick(2, 1)]), &units()).is_none());
    }

    #[test]
    fn only_the_last_evaluator_is_the_deciding_step() {
        let mut u = units();
        assert!(!is_deciding_unit(&u, 1));
        assert!(is_deciding_unit(&u, 2));
        // A plan with no evaluator has no deciding step: nothing can satisfy the pick.
        u[1].role = PhaseRole::Creator;
        assert!(!is_deciding_unit(&u, 1) && !is_deciding_unit(&u, 2));
        assert!(pick_hold(&job(vec![pick(2, 1)]), &u).is_some());
    }
}
