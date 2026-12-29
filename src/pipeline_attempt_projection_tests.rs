use super::{judge_lacked_verdict, project_review_answers};
use crate::assurance::{review, AssuranceReceipt, RoleRecord, RunAssurance};
use crate::domain::{QeReview, WorkUnit};
use crate::standin::{Role, STATE_ANSWERED, STATE_FAILED};
use crate::validator::{AgentVerdict, JudgeDecision};
use crate::workflow::{PhaseRole, StepStatus};

fn unit() -> WorkUnit {
    let mut u = WorkUnit::pending("job:review", "job", 2, "review");
    u.role = PhaseRole::Evaluator;
    u.assigned_cli = Some("reviewer".into());
    u.last_attempt = Some(1);
    u
}

fn turn<'a>() -> review::Decisions<'a> {
    review::Decisions {
        status: StepStatus::Ok,
        seat_ran: true,
        approved: false,
        evaluator: None,
        judge: None,
        judge_decision: None,
        qe: None,
    }
}

// Project a real typed decision with the gate vetoed, so accepted is always false.
fn project(role: Role, facts: review::Decisions<'_>) -> AssuranceReceipt {
    let store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
    let u = unit();
    let run = RunAssurance::default();
    let mut r = AssuranceReceipt::for_run(&run, 1);
    r.tree = Some("tree".into());
    r.roles = Some(vec![RoleRecord::real(role, "reviewer", u.ord, 1)]);
    review::record(&store, &run, &u, &mut r, facts);
    assert!(r.reviews.iter().all(|v| !v.accepted));
    project_review_answers(&u, &mut r);
    r
}

fn state(r: &AssuranceReceipt) -> &str {
    &r.roles.as_ref().unwrap()[0].state
}

#[test]
fn an_evaluator_must_give_a_fresh_verdict_but_can_reject_the_work() {
    for (text, ran, expected) in [
        ("VERDICT: PASS", true, STATE_ANSWERED),
        ("VERDICT: FAIL", true, STATE_ANSWERED),
        ("VERDICT: CONDITIONAL", true, STATE_FAILED),
        ("", true, STATE_FAILED),
        ("VERDICT: PASS", false, STATE_FAILED),
    ] {
        let parsed = crate::validator::parse_evaluator_verdict(text);
        let facts = review::Decisions {
            evaluator: Some(&parsed),
            seat_ran: ran,
            ..turn()
        };
        assert_eq!(state(&project(Role::Evaluator, facts)), expected);
    }
}

#[test]
fn the_early_semantic_binding_and_the_final_gate_agree_even_on_a_reject() {
    use JudgeDecision::{Pass, Reject, Unavailable};
    use StepStatus::{Failed, Ok};
    for (status, decision, pass, lost, expected) in [
        (Ok, Some(Pass), true, false, STATE_ANSWERED),
        (Ok, Some(Reject), false, false, STATE_ANSWERED),
        (Ok, Some(Unavailable), false, false, STATE_FAILED),
        (Ok, None, false, false, STATE_FAILED),
        (Ok, Some(Pass), false, false, STATE_FAILED),
        (Ok, Some(Reject), true, false, STATE_FAILED),
        (Ok, Some(Reject), false, true, STATE_FAILED),
        (Failed, Some(Pass), true, false, STATE_FAILED),
    ] {
        let judge = AgentVerdict {
            pass,
            reasoning: "ignored".into(),
            judge_cli: Some("reviewer".into()),
            judge_distinct: Some(true),
            seat_failure: lost.then(|| "unavailable".into()),
            judge_fallback: None,
        };
        assert!(!judge_lacked_verdict(&judge, None));
        assert_eq!(
            judge_lacked_verdict(&judge, Some((status, decision))),
            expected == STATE_FAILED
        );
        let facts = review::Decisions {
            status,
            judge: Some(&judge),
            judge_decision: decision,
            ..turn()
        };
        assert_eq!(state(&project(Role::Judge, facts)), expected);
    }
}

#[test]
fn qe_needs_the_exact_turn_and_a_bound_decision_not_just_a_verdict_marker() {
    for (attempt, outcome, verdict, expected) in [
        (1, "pass", "PASS", STATE_ANSWERED),
        (1, "fail", "FAIL", STATE_ANSWERED),
        (1, "inconclusive", "INCONCLUSIVE", STATE_FAILED),
        (1, "invalid", "PASS", STATE_FAILED),
        (0, "pass", "PASS", STATE_FAILED),
    ] {
        let q: QeReview = serde_json::from_value(serde_json::json!({
            "outcome": outcome, "verdict": verdict, "reason": "", "tree": "tree",
            "attempts": [{
                "seat": "reviewer", "basis": "distinct", "session": "turn",
                "attempt": attempt, "status": "verdict"
            }]
        }))
        .unwrap();
        let facts = review::Decisions {
            qe: Some(&q),
            ..turn()
        };
        assert_eq!(state(&project(Role::QeReviewer, facts)), expected);
    }
}

#[test]
fn another_seat_role_ordinal_or_attempt_cannot_supply_the_answer() {
    let e = crate::validator::parse_evaluator_verdict("VERDICT: PASS");
    let mut r = project(
        Role::Evaluator,
        review::Decisions {
            evaluator: Some(&e),
            ..turn()
        },
    );
    r.ran(crate::assurance::DISTINCT_EVALUATOR);
    for i in 0..4 {
        let mut copy = r.clone();
        let answer = &mut copy.reviews[0];
        match i {
            0 => answer.seat = Some("other".into()),
            1 => answer.role = Role::Judge,
            2 => answer.ord += 1,
            _ => answer.attempt += 1,
        }
        project_review_answers(&unit(), &mut copy);
        assert_eq!(state(&copy), STATE_FAILED);
        assert_eq!(copy.ran, r.ran);
    }
}

#[test]
fn a_carried_qe_turn_keeps_its_previous_state_and_other_roles_stay_intact() {
    let mut u = unit();
    for saved in [STATE_FAILED, STATE_ANSWERED] {
        let mut qe = RoleRecord::real(Role::QeReviewer, "reviewer", u.ord, 0);
        qe.state = saved.into();
        let old = AssuranceReceipt {
            roles: Some(vec![qe.clone()]),
            ..Default::default()
        };
        u.assurance = Some(old.clone());
        let mut retry = AssuranceReceipt::for_run(&RunAssurance::default(), 1);
        qe.state = STATE_ANSWERED.into();
        retry.roles = Some(vec![
            qe,
            RoleRecord::real(Role::RuleJudge, "reviewer", u.ord, 1),
            RoleRecord::real(Role::Council, "reviewer", u.ord, 1),
            RoleRecord::real(Role::Monitor, "reviewer", u.ord, 1),
            RoleRecord::real(Role::Evaluator, "reviewer", u.ord, 0),
            RoleRecord::none(Role::Judge, u.ord, 1),
        ]);
        let mut expected = retry.clone();
        expected.roles.as_mut().unwrap()[0].state = saved.into();
        project_review_answers(&u, &mut retry);
        assert_eq!(retry, expected);
        assert_eq!(u.assurance, Some(old));
    }
}

#[test]
fn a_stand_in_that_ran_but_gave_no_verdict_keeps_its_disclosure() {
    let u = unit();
    let run = crate::standin::LaunchStandIn {
        aware: true,
        review_routing: Some(crate::standin::ReviewRouting::Automatic),
        ..Default::default()
    }
    .apply(RunAssurance::default());
    let b = crate::standin::judge_answered(&run, &u, 1, &[], &[], &[], "reviewer~1").unwrap();
    let mut r = AssuranceReceipt::for_run(&run, 1);
    r.roles = Some(vec![RoleRecord::stand_in(&b, b.display())]);
    r.independence = crate::assurance::receipt_independence(r.roles.as_ref().unwrap());
    let mut expected = r.clone();
    expected.roles.as_mut().unwrap()[0].state = STATE_FAILED.into();
    project_review_answers(&u, &mut r);
    assert_eq!(r, expected);
    let mut legacy = AssuranceReceipt::default();
    project_review_answers(&u, &mut legacy);
    assert_eq!(legacy, AssuranceReceipt::default());
}
