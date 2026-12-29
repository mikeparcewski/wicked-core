//! DES-RULE-CHECK-001 S2: the review gate folds the rule check deny-dominant, persists it, and
//! puts every rule's verdict on the receipt.

use super::*;
use crate::rule_check::{RuleCheckReport, RuleHow, RuleStatus, RuleVerdict};
use wicked_council::types::{Category, Confidence, InputMode};

fn cli(key: &str) -> AgenticCli {
    AgenticCli {
        key: key.into(),
        display_name: key.into(),
        binary: key.into(),
        alt_binaries: Vec::new(),
        headless_invocation: format!("{key} -p {{PROMPT}}"),
        category: Category::AgenticCoder,
        input_mode: InputMode::PromptArg,
        version_probe: Vec::new(),
        trust_flags: Vec::new(),
        confidence: Confidence::default(),
        enabled_for_council: true,
        seat_eligible_for_work: true,
        acp: None,
        capabilities: None,
        login_invocation: None,
        logout_invocation: None,
        governance_class: None,
        credential: None,
        free_tier: None,
        review_models: vec![],
        health: None,
    }
}

fn row(id: &str, status: RuleStatus, how: RuleHow, reason: &str) -> RuleVerdict {
    RuleVerdict {
        rule_id: id.into(),
        status,
        how,
        reason: reason.into(),
        cite: (how == RuleHow::Judge).then(|| reason.to_string()),
        judge: (how == RuleHow::Judge).then(|| "codex".to_string()),
        rule_key: "k".into(),
        evidence_key: Some("e".into()),
        origin: (how == RuleHow::Judge).then_some(crate::rule_check::RuleOrigin::Judge),
        ..Default::default()
    }
}

/// The fold of one unit whose evidence carries `report`: approval, winning source, persisted unit.
fn fold(
    sid: &str,
    report: Option<RuleCheckReport>,
) -> (
    bool,
    Option<crate::domain::UnitDenial>,
    crate::domain::WorkUnit,
) {
    let (a, d, u, _) = fold_with_session(sid, report, None);
    (a, d, u)
}

fn fold_with_session(
    sid: &str,
    report: Option<RuleCheckReport>,
    verdict: Option<&crate::validator::AgentVerdict>,
) -> (
    bool,
    Option<crate::domain::UnitDenial>,
    crate::domain::WorkUnit,
    crate::domain::AgentSession,
) {
    fold_on(sid, report, verdict, false)
}

/// [`fold_with_session`], on a run that is stand-in-aware with consent (`stand_ins`), as the
/// launch persists it (`standin::LaunchStandIn::apply`).
fn fold_on(
    sid: &str,
    report: Option<RuleCheckReport>,
    verdict: Option<&crate::validator::AgentVerdict>,
    stand_ins: bool,
) -> (
    bool,
    Option<crate::domain::UnitDenial>,
    crate::domain::WorkUnit,
    crate::domain::AgentSession,
) {
    let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
    let mut sink = |_e: CoreEvent| {};
    let Planned {
        mut units,
        workflow_id,
        cli_keys,
        ..
    } = plan_and_distribute(
        &mut store,
        &[cli("a")],
        "Do step one.",
        EntityMode::Shared,
        sid,
        crate::domain::HumanConfirm::None,
        false,
        None,
        None,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        None,
        None,
        None,
        &mut sink,
        None,
        false,
        false,
        Vec::new(),
        None,
        // A stand-in-aware launch is never reduced (`LaunchStandIn::validate`).
        !stand_ins,
        &crate::assurance::QeOverride::Auto,
    )
    .expect("plan");
    if stand_ins {
        use wicked_apps_core::ToNode;
        let mut s = crate::domain::get_session(&store, sid)
            .unwrap()
            .expect("session");
        s.assurance = crate::standin::LaunchStandIn {
            review_models: Default::default(),
            aware: true,
            consent: Some(crate::standin::StandInConsent {
                scope: crate::standin::SCOPE_JOB.into(),
                by: "local (human)".into(),
                at: 1,
                via: "launch".into(),
            }),
            ..Default::default()
        }
        .apply(s.assurance);
        crate::domain::put_node(&mut store, s.to_node()).unwrap();
    }
    let evidence = crate::workflow::UnitEvidence {
        rule_check: report,
        ..Default::default()
    };
    let output = crate::workflow::stub_output(&units[0]);
    let outcome = apply_and_finish_unit(
        None,
        &mut store,
        &mut units[0],
        &output,
        &workflow_id,
        EntityMode::Shared,
        sid,
        0,
        false,
        false,
        &cli_keys,
        verdict,
        &evidence,
        &mut |_e| {},
        None,
    )
    .expect("apply");
    let persisted = crate::domain::session_units(&store, sid).unwrap()[0].clone();
    let session = crate::domain::get_session(&store, sid)
        .unwrap()
        .expect("session");
    (outcome.approved, outcome.denial, persisted, session)
}

fn report(rows: Vec<RuleVerdict>) -> RuleCheckReport {
    RuleCheckReport {
        rows,
        ..Default::default()
    }
}

#[test]
fn a_broken_rule_denies_the_gate_names_it_and_lands_on_the_receipt() {
    let (approved, denial, unit) = fold(
        "rc-broken",
        Some(report(vec![
            row(
                "DEV-TINYMATH-2",
                RuleStatus::Broken,
                RuleHow::Judge,
                "src/add.rs:3 takes floats",
            ),
            row("K", RuleStatus::Kept, RuleHow::Judge, "src/add.rs:1"),
            row(
                "MCPS-1001",
                RuleStatus::NotApplicable,
                RuleHow::Fact,
                "selected for install",
            ),
        ])),
    );
    assert!(!approved, "a broken rule denies");
    let d = denial.expect("denied");
    assert_eq!(d.source, crate::rule_check::DENIAL_SOURCE_BROKEN);
    assert_eq!(d.rule_ids, ["DEV-TINYMATH-2"]);
    assert!(
        d.reason.contains("src/add.rs:3 takes floats"),
        "{}",
        d.reason
    );
    let receipt = unit.assurance.as_ref().expect("a receipt");
    assert_eq!(receipt.rules.len(), 3, "every rule, n/a included");
    assert!(receipt
        .ran
        .iter()
        .any(|r| r == crate::rule_check::INSTRUMENT));
    assert_eq!(
        unit.rule_check.as_ref().map(|r| r.rows.len()),
        Some(3),
        "kept as the cache"
    );
}

#[test]
fn an_unchecked_rule_holds_the_gate_and_a_broken_one_still_wins() {
    let (approved, denial, _) = fold(
        "rc-unchecked",
        Some(report(vec![
            row("K", RuleStatus::Kept, RuleHow::Judge, "x"),
            row(
                "SILENT",
                RuleStatus::Unchecked,
                RuleHow::None,
                "the judge did not answer",
            ),
        ])),
    );
    assert!(!approved, "unchecked holds (operator decision 1)");
    let d = denial.expect("held");
    assert_eq!(d.source, crate::rule_check::DENIAL_SOURCE_UNCHECKED);
    assert_eq!(d.rule_ids, ["SILENT"]);
    assert_eq!(
        crate::actor::denial_class_for_test(Some(&d)),
        crate::rule_check::DENIAL_SOURCE_UNCHECKED,
        "the escalation condition"
    );
    let (_, denial, unit) = fold(
        "rc-both",
        Some(report(vec![
            row("B", RuleStatus::Broken, RuleHow::Judge, "y"),
            row("SILENT", RuleStatus::Unchecked, RuleHow::None, "no answer"),
        ])),
    );
    assert_eq!(
        denial.map(|d| d.source).as_deref(),
        Some(crate::rule_check::DENIAL_SOURCE_BROKEN)
    );
    assert!(
        unit.denials_behind.as_ref().is_some_and(|b| b
            .iter()
            .any(|d| d.source == crate::rule_check::DENIAL_SOURCE_UNCHECKED)),
        "the hold is kept behind the deny: {:?}",
        unit.denials_behind
    );
}

#[test]
fn a_check_that_could_not_run_holds_and_says_why() {
    let (approved, denial, unit) = fold(
        "rc-norun",
        Some(RuleCheckReport {
            note: Some("the steering rules could not be read from the store: locked".into()),
            ..Default::default()
        }),
    );
    assert!(!approved);
    let d = denial.expect("held");
    assert_eq!(d.source, crate::rule_check::DENIAL_SOURCE_UNCHECKED);
    assert!(d.reason.contains("could not be read"), "{}", d.reason);
    let receipt = unit.assurance.as_ref().unwrap();
    assert!(receipt
        .skipped
        .iter()
        .any(|s| s.instrument == crate::rule_check::INSTRUMENT));
}

#[test]
fn a_skip_is_labelled_on_the_receipt_and_the_delivery_and_does_not_hold() {
    let (approved, denial, unit, session) = fold_with_session(
        "rc-skip",
        Some(report(vec![
            row("K", RuleStatus::Kept, RuleHow::Judge, "x"),
            row(
                "SILENT",
                RuleStatus::Skipped,
                RuleHow::Operator,
                "skipped by operator: the judge cannot read the fixture",
            ),
        ])),
        None,
    );
    assert!(approved, "{denial:?}");
    let receipt = unit.assurance.as_ref().unwrap();
    let skipped = receipt
        .rules
        .iter()
        .find(|r| r.rule_id == "SILENT")
        .unwrap();
    assert_eq!(skipped.status, RuleStatus::Skipped);
    assert!(skipped.reason.contains("cannot read the fixture"));
    let delivery = crate::deliver_lift::delivery_receipt(&session, std::slice::from_ref(&unit));
    assert!(delivery.rules.iter().any(|r| r.rule_id == "SILENT"
        && r.status == RuleStatus::Skipped
        && r.reason.contains("fixture")));
}

#[test]
fn no_rule_check_leaves_the_gate_as_it_was() {
    let (approved, denial, unit) = fold("rc-none", None);
    assert!(approved, "{denial:?}");
    assert!(unit.assurance.as_ref().unwrap().rules.is_empty());
    assert!(unit.rule_check.is_none());
}

/// codex r1: an unchecked rule outranks the judge's own no-verdict hold, so the operator judgment
/// that answers a missing judge can never also count an unchecked rule; a broken rule's gate is its
/// own class, never the review loop's adjudication (whose approve lands the unit).
#[test]
fn an_unchecked_rule_outranks_a_missing_judge_and_a_broken_rule_has_its_own_gate() {
    let no_judge = crate::validator::AgentVerdict {
        pass: false,
        reasoning: "every judge seat failed".into(),
        judge_cli: None,
        judge_distinct: None,
        seat_failure: Some("pi (not_logged_in)".into()),
        judge_fallback: None,
    };
    let (approved, denial, unit, _) = fold_with_session(
        "rc-over-judge",
        Some(report(vec![row(
            "SILENT",
            RuleStatus::Unchecked,
            RuleHow::None,
            "no answer",
        )])),
        Some(&no_judge),
    );
    assert!(!approved);
    assert_eq!(
        denial.map(|d| d.source).as_deref(),
        Some(crate::rule_check::DENIAL_SOURCE_UNCHECKED)
    );
    assert!(unit.denials_behind.as_ref().is_some_and(|b| b
        .iter()
        .any(|d| d.source == crate::domain::DENIAL_SOURCE_JUDGE_UNAVAILABLE)));
    let (_, denial, _) = fold(
        "rc-own-class",
        Some(report(vec![row(
            "B",
            RuleStatus::Broken,
            RuleHow::Judge,
            "src/a.rs",
        )])),
    );
    assert_eq!(
        crate::actor::denial_class_for_test(denial.as_ref()),
        "rule_broken"
    );
}

/// (DES-RULE-CHECK-001 rev 2, A.7.2) A DISPUTED rule — the council reached no ruling — holds the
/// gate on its own: everything else passes, and the fold is not approved, under `rules_unchecked`.
/// Without `hold()` learning `Disputed`, the judge's BROKEN would be gone and the gate would pass.
#[test]
fn a_disputed_rule_alone_holds_the_gate() {
    let mut disputed = row(
        "R1",
        RuleStatus::Disputed,
        RuleHow::Council,
        "the council reached no ruling (1 of 3 answered): no_quorum",
    );
    disputed.origin = Some(crate::rule_check::RuleOrigin::Judge);
    let r = report(vec![
        disputed,
        row("R2", RuleStatus::Kept, RuleHow::Judge, "src/a.rs:1 typed"),
    ]);
    let (approved, denial, _) = fold("rules-disputed", Some(r));
    assert!(!approved, "a disputed rule is never approved");
    let d = denial.expect("held");
    assert_eq!(d.source, crate::rule_check::DENIAL_SOURCE_UNCHECKED);
    assert_eq!(d.rule_ids, vec!["R1".to_string()]);
    assert!(d.reason.contains("R1 DISPUTED"), "{}", d.reason);
}

/// core#1719 (coord r1 W4): the fold of a review on `seat`, after a build authored by two other
/// seats whose launch called `provider`; the review's own launch was observed calling `observed`.
/// Returns the persisted review unit and the gate's denial.
fn fold_review_after_build(
    sid: &str,
    seat: &str,
    provider: &str,
    observed: Option<Vec<String>>,
) -> (crate::domain::WorkUnit, Option<crate::domain::UnitDenial>) {
    use wicked_apps_core::ToNode;
    let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
    let Planned {
        mut units,
        workflow_id,
        cli_keys,
        ..
    } = plan_and_distribute(
        &mut store,
        &[cli("a")],
        "Do step one.",
        EntityMode::Shared,
        sid,
        crate::domain::HumanConfirm::None,
        false,
        None,
        None,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        None,
        None,
        None,
        &mut |_e| {},
        None,
        false,
        false,
        Vec::new(),
        None,
        // Not reduced: the run requires a distinct evaluator, as J6's did.
        false,
        &crate::assurance::QeOverride::Auto,
    )
    .expect("plan");
    let at = units[0].ord;
    let mut build = crate::domain::WorkUnit::pending(format!("{sid}:build"), sid, at, "build");
    build.stage = crate::domain::StageKind::Build;
    build.role = PhaseRole::Creator;
    build.assigned_cli = Some(format!("{seat}-codex"));
    build.authored_by = vec![format!("{seat}-claude"), format!("{seat}-codex")];
    build.observed_providers = vec![provider.to_string()];
    let review = &mut units[0];
    review.ord = at + 1;
    review.stage = crate::domain::StageKind::Review;
    review.role = PhaseRole::Evaluator;
    review.assigned_cli = Some(seat.to_string());
    crate::domain::put_node(&mut store, build.to_node()).unwrap();
    crate::domain::put_node(&mut store, review.to_node()).unwrap();
    let evidence = crate::workflow::UnitEvidence {
        observed_providers: observed,
        ..Default::default()
    };
    let output = crate::workflow::stub_output(review);
    let outcome = apply_and_finish_unit(
        None,
        &mut store,
        review,
        &output,
        &workflow_id,
        EntityMode::Shared,
        sid,
        0,
        false,
        false,
        &cli_keys,
        None,
        &evidence,
        &mut |_e| {},
        None,
    )
    .expect("apply");
    let persisted = crate::domain::session_units(&store, sid)
        .unwrap()
        .into_iter()
        .find(|u| u.id == review.id)
        .expect("the review persisted");
    (persisted, outcome.denial)
}

/// core#1719 (coord r1 W4): a review whose OWN launch this attempt was observed calling an author's
/// provider is denied `same_seat_evaluator`, and the fold records its seat on the unit; a seat
/// known to share only from the process's last-seen map (not this attempt) is never recorded.
#[test]
fn core_1719_the_fold_records_a_seat_only_from_this_attempts_observed_provider() {
    let provider = format!("t1719f-{}:443", uuid::Uuid::new_v4());
    let (unit, denial) = fold_review_after_build(
        "t1719f-run",
        "t1719f-pi",
        &provider,
        Some(vec![provider.clone()]),
    );
    assert_eq!(unit.provider_shared_seats, vec!["t1719f-pi".to_string()]);
    let all = [denial.as_ref()]
        .into_iter()
        .flatten()
        .chain(unit.denials_behind.iter().flatten())
        .chain(unit.denial.as_ref())
        .any(|d| d.source == DENIAL_SOURCE_SAME_SEAT_EVALUATOR);
    assert!(
        all,
        "the gate denies the seat: {denial:?} / {:?}",
        unit.denials_behind
    );

    // Last-seen only: the process saw this seat call the provider, this attempt was not observed
    // calling it. Nothing is recorded.
    let provider2 = format!("t1719g-{}:443", uuid::Uuid::new_v4());
    crate::observed_provider::record_receipt("t1719g-pi", Some(vec![provider2.clone()]));
    let (unit2, _) = fold_review_after_build(
        "t1719g-run",
        "t1719g-pi",
        &provider2,
        Some(vec!["t1719g-elsewhere:443".to_string()]),
    );
    assert!(
        unit2.provider_shared_seats.is_empty(),
        "{:?}",
        unit2.provider_shared_seats
    );
    let (unit3, _) = fold_review_after_build("t1719h-run", "t1719g-pi", &provider2, None);
    assert!(
        unit3.provider_shared_seats.is_empty(),
        "{:?}",
        unit3.provider_shared_seats
    );
    crate::observed_provider::take_receipts();
}

/// (core#1944) A rule check on the judge stand-in the actor offered the unit (`a~1`: the unit's
/// seat `a`, slot 1): the fold records the binding on the run, its verdicts stand, and the receipt
/// names it as the `rule_judge`, filled by a stand-in. Through the production fold, on the
/// session the launch persisted.
#[test]
fn a_rule_check_on_the_run_judge_stand_in_is_recorded_and_its_verdicts_stand() {
    let mut kept = row("K", RuleStatus::Kept, RuleHow::Judge, "src/a.rs:1");
    kept.judge = Some("a~1".into());
    let rc = RuleCheckReport {
        rows: vec![kept],
        seats: vec!["a~1".into()],
        calls: 1,
        ..Default::default()
    };
    let (approved, denial, unit, session) = fold_on("rc-standin", Some(rc), None, true);
    assert!(approved, "{denial:?}");
    let b = session
        .assurance
        .stand_ins
        .iter()
        .find(|b| b.key == "a~1")
        .expect("the binding is on the run's record");
    assert_eq!(b.state, crate::standin::STATE_ANSWERED);
    let receipt = unit.assurance.as_ref().expect("a receipt");
    let rj = receipt
        .roles
        .as_ref()
        .expect("canonical")
        .iter()
        .find(|r| r.role == "rule_judge")
        .expect("the rule judge's role")
        .clone();
    assert_eq!(rj.filled, crate::assurance::FILLED_STAND_IN);
    assert_eq!(rj.seat.as_deref(), Some("a~1"));
    assert_eq!(rj.state, crate::standin::STATE_ANSWERED);
    assert!(
        rj.stand_in
            .as_ref()
            .is_some_and(|s| s.label.contains("stood in for the rule check")),
        "{rj:?}"
    );
    assert_ne!(
        receipt.independence.as_deref(),
        Some(crate::assurance::INDEPENDENT),
        "a stand-in took part: never independent"
    );
    assert_eq!(receipt.rules[0].status, RuleStatus::Kept);
}

/// core#2044: after a send-back the reworked unit runs `Pending` (`rewind_writes` writes every unit
/// after its target so, `actor.rs:24047`; dispatch writes no status). A monitor reserved for it
/// while it runs never takes its judge's offer, so the rule check on that offer keeps its verdict
/// through the production fold: no "not on the run's record" row.
#[test]
fn a_rule_check_stand_in_after_a_send_back_keeps_its_verdict_2044() {
    use wicked_apps_core::ToNode;
    let sid = "rc-standin-2044";
    let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
    let mut sink = |_e: CoreEvent| {};
    let Planned {
        mut units,
        workflow_id,
        cli_keys,
        ..
    } = plan_and_distribute(
        &mut store,
        &[cli("claude")],
        "Do step one.",
        EntityMode::Shared,
        sid,
        crate::domain::HumanConfirm::None,
        false,
        None,
        None,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        None,
        None,
        None,
        &mut sink,
        None,
        false,
        false,
        Vec::new(),
        None,
        false,
        &crate::assurance::QeOverride::Auto,
    )
    .expect("plan");
    let mut s = crate::domain::get_session(&store, sid)
        .unwrap()
        .expect("session");
    s.assurance = crate::standin::LaunchStandIn {
        review_models: Default::default(),
        aware: true,
        consent: Some(crate::standin::StandInConsent {
            scope: crate::standin::SCOPE_JOB.into(),
            by: "local (human)".into(),
            at: 1,
            via: "launch".into(),
        }),
        ..Default::default()
    }
    .apply(s.assurance);
    crate::domain::put_node(&mut store, s.to_node()).unwrap();
    // As the send-back left it: Pending while it runs again.
    units[0].status = crate::domain::UnitStatus::Pending;
    crate::domain::put_node(&mut store, units[0].to_node()).unwrap();
    let offer = crate::standin::judge_offer(
        &s.assurance,
        &units[0],
        1,
        &crate::registry_roster(),
        &s.clis,
        &s.benched_seats,
    )
    .expect("the unit's judge is offered a stand-in");
    // The unit's team monitor, reserved while it runs.
    let mut events = crate::event_log::EventSink::default();
    let seated = crate::actor::stand_in_gate::reserve_team(
        &mut store,
        &mut events,
        sid,
        crate::standin::Role::Monitor,
        1,
        crate::standin::BindingScope {
            ord: Some(units[0].ord),
            attempt: Some(1),
            ..Default::default()
        },
        &["claude".to_string()],
        None,
    )
    .unwrap();
    assert_eq!(seated.len(), 1, "a monitor stands in");
    let mut kept = row("K", RuleStatus::Kept, RuleHow::Judge, "src/a.rs:1");
    kept.judge = Some(offer.key.clone());
    let evidence = crate::workflow::UnitEvidence {
        rule_check: Some(RuleCheckReport {
            rows: vec![kept],
            seats: vec![offer.key.clone()],
            calls: 1,
            ..Default::default()
        }),
        ..Default::default()
    };
    let output = crate::workflow::stub_output(&units[0]);
    apply_and_finish_unit(
        None,
        &mut store,
        &mut units[0],
        &output,
        &workflow_id,
        EntityMode::Shared,
        sid,
        1,
        false,
        false,
        &cli_keys,
        None,
        &evidence,
        &mut |_e| {},
        None,
    )
    .expect("apply");
    let unit = crate::domain::session_units(&store, sid).unwrap()[0].clone();
    let receipt = unit.assurance.as_ref().expect("a receipt");
    assert_eq!(
        receipt.rules[0].status,
        RuleStatus::Kept,
        "{:?}",
        receipt.rules[0].reason
    );
    assert!(
        !receipt.rules[0].reason.contains("run's record"),
        "{}",
        receipt.rules[0].reason
    );
    let session = crate::domain::get_session(&store, sid).unwrap().unwrap();
    let b = session
        .assurance
        .stand_ins
        .iter()
        .find(|b| b.key == offer.key)
        .expect("the judge's binding is on the run's record");
    assert_eq!(b.role, crate::standin::Role::RuleJudge);
    assert_eq!(b.state, crate::standin::STATE_ANSWERED);
}

/// core#1985: the stand-in a rule check ran on (no semantic judge answered as it) is recorded on the
/// run as the rule check's, never as a second judge: crew's delivery line lists the run's bindings
/// by role ("Stood in: reviewer, judge, judge" before the fix).
#[test]
fn a_rule_check_stand_in_is_recorded_as_the_rule_check_not_a_judge_1985() {
    let mut kept = row("K", RuleStatus::Kept, RuleHow::Judge, "src/a.rs:1");
    kept.judge = Some("a~1".into());
    let rc = RuleCheckReport {
        rows: vec![kept],
        seats: vec!["a~1".into()],
        calls: 1,
        ..Default::default()
    };
    let (_, _, _, session) = fold_on("rc-standin-role", Some(rc), None, true);
    let b = session
        .assurance
        .stand_ins
        .iter()
        .find(|b| b.key == "a~1")
        .expect("the binding is on the run's record");
    assert_eq!(b.role, crate::standin::Role::RuleJudge);
    assert!(
        crate::standin::label(b, b.display()).contains("stood in for the rule check"),
        "{b:?}"
    );
}

/// (core#1944) Fail closed: a rule check that ran on a stand-in the run never offered this unit
/// (`a~7`) keeps none of its verdicts. The KEPT it reported is unchecked and the gate holds; no
/// binding and no role are recorded for it.
#[test]
fn a_rule_check_on_a_stand_in_the_run_did_not_offer_keeps_no_verdict() {
    let mut kept = row("K", RuleStatus::Kept, RuleHow::Judge, "src/a.rs:1");
    kept.judge = Some("a~7".into());
    let rc = RuleCheckReport {
        rows: vec![kept],
        seats: vec!["a~7".into()],
        calls: 1,
        ..Default::default()
    };
    let (approved, denial, unit, session) = fold_on("rc-standin-forged", Some(rc), None, true);
    assert!(!approved, "an unrecorded stand-in's KEPT never approves");
    let d = denial.expect("held");
    assert_eq!(d.source, crate::rule_check::DENIAL_SOURCE_UNCHECKED);
    assert_eq!(d.rule_ids, ["K"]);
    assert!(session.assurance.stand_ins.iter().all(|b| b.key != "a~7"));
    let receipt = unit.assurance.as_ref().expect("a receipt");
    assert_eq!(receipt.rules[0].status, RuleStatus::Unchecked);
    assert_eq!(receipt.rules[0].judge, None);
    assert!(!receipt
        .roles
        .as_ref()
        .expect("canonical")
        .iter()
        .any(|r| r.role == "rule_judge"));
}

/// (core#1944) The judge stand-in seated for the rules that ruled none (every rule unchecked)
/// still took part: its binding is recorded `failed` (its slot is spent) and the rules hold.
#[test]
fn a_rule_check_stand_in_that_ruled_nothing_is_recorded_failed() {
    let rc = RuleCheckReport {
        rows: vec![row(
            "K",
            RuleStatus::Unchecked,
            RuleHow::None,
            "the judge did not answer",
        )],
        seats: vec!["a~1".into()],
        calls: 1,
        ..Default::default()
    };
    let (approved, _, unit, session) = fold_on("rc-standin-failed", Some(rc), None, true);
    assert!(!approved);
    let b = session
        .assurance
        .stand_ins
        .iter()
        .find(|b| b.key == "a~1")
        .expect("recorded");
    assert_eq!(b.state, crate::standin::STATE_FAILED);
    let rj = unit
        .assurance
        .as_ref()
        .and_then(|r| r.roles.as_ref())
        .and_then(|roles| roles.iter().find(|r| r.role == "rule_judge"))
        .expect("the role took part")
        .clone();
    assert_eq!(rj.state, crate::standin::STATE_FAILED);
}

/// (core#1944) A verdict carried from an earlier check (a cached row) that names a stand-in the
/// run's record does not hold counts for nothing either, whatever seats this check drew.
#[test]
fn a_carried_verdict_naming_an_unrecorded_stand_in_keeps_nothing() {
    let mut cached = row("K", RuleStatus::Kept, RuleHow::Cache, "src/a.rs:1");
    cached.judge = Some("a~5".into());
    let rc = RuleCheckReport {
        rows: vec![
            cached,
            row("R", RuleStatus::Kept, RuleHow::Judge, "src/a.rs:2"),
        ],
        seats: vec!["codex".into()],
        calls: 1,
        ..Default::default()
    };
    let (approved, denial, unit, _) = fold_on("rc-standin-carried", Some(rc), None, true);
    assert!(!approved);
    assert_eq!(denial.expect("held").rule_ids, ["K"]);
    let rules = &unit.assurance.as_ref().expect("a receipt").rules;
    assert_eq!(rules[0].status, RuleStatus::Unchecked);
    assert_eq!(
        rules[1].status,
        RuleStatus::Kept,
        "a real seat's verdict stands"
    );
}

/// (core#1944) Offered and never asked: every rule settled without a judge call, so the stand-in
/// took no part. Nothing is recorded or announced, and its slot stays free.
#[test]
fn an_offered_stand_in_the_rule_check_never_asked_is_not_recorded() {
    let rc = RuleCheckReport {
        rows: vec![row(
            "N",
            RuleStatus::NotApplicable,
            RuleHow::Fact,
            "selected for install",
        )],
        seats: vec!["a~1".into()],
        ..Default::default()
    };
    let (approved, denial, unit, session) = fold_on("rc-standin-unasked", Some(rc), None, true);
    assert!(approved, "{denial:?}");
    assert!(session.assurance.stand_ins.is_empty());
    assert!(!unit
        .assurance
        .as_ref()
        .and_then(|r| r.roles.as_ref())
        .is_some_and(|roles| roles.iter().any(|r| r.role == "rule_judge")));
}

/// core#1965: the fold on a deliver step whose rule check KEPT its rule on `key`, on a consented
/// run whose work `a` wrote. Whether it was approved, and the run's stand-ins.
fn fold_delivery_on(sid: &str, key: &str) -> (bool, Vec<crate::standin::StandInBinding>) {
    use wicked_apps_core::ToNode;
    let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
    let mut sink = |_e: CoreEvent| {};
    let Planned {
        units,
        workflow_id,
        cli_keys,
        ..
    } = plan_and_distribute(
        &mut store,
        &[cli("a"), cli("b")],
        "Do step one.",
        EntityMode::Shared,
        sid,
        crate::domain::HumanConfirm::None,
        false,
        None,
        None,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        None,
        None,
        None,
        &mut sink,
        None,
        false,
        false,
        Vec::new(),
        None,
        false,
        &crate::assurance::QeOverride::Auto,
    )
    .expect("plan");
    let mut s = crate::domain::get_session(&store, sid).unwrap().unwrap();
    s.assurance = crate::standin::LaunchStandIn {
        review_models: Default::default(),
        aware: true,
        consent: Some(crate::standin::StandInConsent {
            scope: crate::standin::SCOPE_JOB.into(),
            by: "local (human)".into(),
            at: 1,
            via: "launch".into(),
        }),
        ..Default::default()
    }
    .apply(s.assurance);
    crate::domain::put_node(&mut store, s.to_node()).unwrap();
    let mut wrote = units[0].clone();
    wrote.stage = crate::domain::StageKind::Build;
    wrote.assigned_cli = Some("a".into());
    crate::domain::put_node(&mut store, wrote.to_node()).unwrap();
    let mut deliver = crate::domain::WorkUnit::pending(
        format!("{sid}:deliver"),
        sid,
        units.len() as u32 + 1,
        "deliver",
    );
    deliver.tool_cmd = Some(vec!["true".into()]);
    crate::domain::put_node(&mut store, deliver.to_node()).unwrap();
    let mut kept = row("K", RuleStatus::Kept, RuleHow::Judge, "Fixes 17");
    kept.judge = Some(key.into());
    let evidence = crate::workflow::UnitEvidence {
        rule_check: Some(RuleCheckReport {
            rows: vec![kept],
            seats: vec![key.into()],
            calls: 1,
            ..Default::default()
        }),
        ..Default::default()
    };
    let output = crate::workflow::stub_output(&deliver);
    let outcome = apply_and_finish_unit(
        None,
        &mut store,
        &mut deliver,
        &output,
        &workflow_id,
        EntityMode::Shared,
        sid,
        0,
        false,
        false,
        &cli_keys,
        None,
        &evidence,
        &mut |_e| {},
        None,
    )
    .expect("apply");
    let session = crate::domain::get_session(&store, sid).unwrap().unwrap();
    (outcome.approved, session.assurance.stand_ins)
}

/// core#1965: the fold counts a delivery's stand-in only as the run's own offer on a seat that
/// wrote the work, and records it. Another slot, or a helper that wrote nothing, keeps no verdict.
#[test]
fn a_delivery_stand_in_counts_only_as_the_runs_offer_on_an_author_1965() {
    let (approved, stand_ins) = fold_delivery_on("rc-delivery", "a~1");
    assert!(approved);
    assert_eq!(stand_ins.len(), 1);
    assert_eq!(stand_ins[0].key, "a~1");
    assert_eq!(stand_ins[0].role, crate::standin::Role::RuleJudge);
    assert_eq!(stand_ins[0].state, crate::standin::STATE_ANSWERED);
    for (sid, key) in [("rc-delivery-slot", "a~7"), ("rc-delivery-other", "b~1")] {
        let (approved, stand_ins) = fold_delivery_on(sid, key);
        assert!(!approved, "{key}");
        assert!(stand_ins.is_empty(), "{key}: {stand_ins:?}");
    }
}
