use super::*;
use crate::actor::sessions_detail_fold_tests::session;
use crate::assurance::{review_policy, ReviewMinimum};
use crate::domain::{put_node, put_nodes, StageKind, UnitStatus};
use crate::workflow::PhaseRole;
use wicked_apps_core::{
    open_store, synthetic_symbol, Language, Location, Node, NodeKind, Span, SqliteStore, ToNode,
    SYMBOL_SCHEME,
};

fn done(id: &str, ord: u32, seat: &str, role: PhaseRole) -> WorkUnit {
    let mut u = WorkUnit::pending(format!("job:{id}"), "job", ord, id);
    u.stage = if role == PhaseRole::Evaluator {
        StageKind::Review
    } else {
        StageKind::Build
    };
    u.role = role;
    u.status = UnitStatus::Done;
    u.assigned_cli = Some(seat.to_string());
    u.last_attempt = Some(1);
    u
}

fn result(unit: &WorkUnit, text: &str) -> Node {
    let kind = crate::execute::WORK_OUTPUT;
    let mut node = Node::new(
        synthetic_symbol(kind, &unit.id),
        NodeKind::Other(kind.into()),
        unit.id.clone(),
        Language::new(SYMBOL_SCHEME),
        Location::new("test", Span::ZERO),
    );
    node.metadata = serde_json::json!({
        "unit_id": unit.id, "session_id": unit.session_id, "assigned_cli": unit.assigned_cli,
        "attempt": unit.last_attempt, "resolution": "resolved", "output": text
    })
    .as_object()
    .unwrap()
    .clone();
    node
}

#[test]
fn first_qe_turn_is_real_and_missing_legacy_attempt_is_not() {
    use crate::qe_acceptance::review::BASIS_DISTINCT;
    let mut turn = serde_json::json!({"seat":"codex","basis":BASIS_DISTINCT,
        "session":"turn-a", "status":"verdict"});
    let mut q = domain::QeReview {
        outcome: "pass".into(),
        reason: "ok".into(),
        evidence_dir: None,
        qe_run_id: None,
        tree: Some("tree".into()),
        verdict: Some("PASS".into()),
        attempts: vec![serde_json::from_value(turn.clone()).unwrap()],
        cases: None,
    };
    assert!(qe_turn(&q, 0, Some("tree")).is_none());
    assert!(serde_json::to_value(&q.attempts[0])
        .unwrap()
        .get("attempt")
        .is_none());
    turn["attempt"] = 0.into();
    q.attempts[0] = serde_json::from_value(turn).unwrap();
    assert!(qe_turn(&q, 0, Some("tree")).is_some());
    assert!(qe_turn(&q, 1, Some("tree")).is_none());
    assert!(qe_turn(&q, 0, Some("elsewhere")).is_none());
}

#[test]
fn model_change_needs_bound_turns_for_the_writer_and_checker() {
    let mut store = open_store(Some(":memory:")).unwrap();
    let mut job = session("job");
    let run = &mut job.assurance;
    run.review_minimum = ReviewMinimum::DifferentModel;
    run.stand_in_aware = true;
    run.review_routing = Some(standin::ReviewRouting::Automatic);
    let key = standin::binding_key("claude", 1);
    run.stand_ins.push(standin::StandInBinding {
        key: key.clone(),
        base: "claude".into(),
        role: Role::Evaluator,
        slot: 1,
        model: Some("claude-opus-4-5".into()),
        builder_model: Some("claude-sonnet-4-5".into()),
        lens: None,
        ord: Some(2),
        attempt: Some(0),
        subject: None,
        evidence: None,
        invocation: "turn-one".into(),
        reason: standin::Reason::OnlyOneHelper {
            cli: "claude".into(),
        },
        state: standin::STATE_SEATED.into(),
        display: None,
        abandoned: false,
    });
    let mut writer = done("write", 1, "claude", PhaseRole::Creator);
    writer.last_attempt = Some(0);
    writer.authored_by = vec!["claude".into()];
    let mut maker = AssuranceReceipt::for_run(run, 0);
    maker.observed_model = Some("claude-sonnet-4-5-20250929".into());
    writer.assurance = Some(maker);
    let mut checker = done("check", 2, &key, PhaseRole::Evaluator);
    checker.last_attempt = Some(0);
    put_nodes(
        &mut store,
        &[
            writer.to_node(),
            checker.to_node(),
            result(&writer, "draft"),
            result(&checker, "VERDICT: PASS"),
        ],
    )
    .unwrap();
    let outcome = crate::validator::parse_evaluator_verdict("VERDICT: PASS");
    let proof = |model: Option<&str>| {
        let mut receipt = AssuranceReceipt::for_run(run, 0);
        receipt.observed_model = model.map(str::to_owned);
        record(
            &store,
            run,
            &checker,
            &mut receipt,
            Decisions {
                status: StepStatus::Ok,
                seat_ran: true,
                approved: true,
                evaluator: Some(&outcome),
                judge: None,
                judge_decision: None,
                qe: None,
            },
        );
        receipt
    };
    assert_eq!(proof(None).reviews[0].method, ReviewMethod::FreshSession);
    assert_eq!(
        proof(Some("claude-sonnet-4-5")).reviews[0].method,
        ReviewMethod::FreshSession
    );
    let reviewed = proof(Some("claude-opus-4-5"));
    let decision = reviewed.reviews[0].clone();
    assert_eq!(decision.method, ReviewMethod::DifferentModel);
    checker.assurance = Some(reviewed);
    assert!(!current(
        &store,
        run,
        &[writer.clone(), checker.clone()],
        &checker,
        &decision,
        None
    ));
    crate::assurance::bom::history::commit(&mut store, &checker, None, None, None, None).unwrap();
    let valid = |w: &WorkUnit, c: &WorkUnit, policy: &RunAssurance| {
        current(&store, policy, &[w.clone(), c.clone()], c, &decision, None)
    };
    assert!(valid(&writer, &checker, run));
    // Both saved reports can identify their executor without changing the review method.
    let def = crate::preset::builtin_preset_def("plan");
    let mut steps = crate::plan::plan_from_def(&def, "", "job");
    let mut plan_run = run.clone();
    plan_run.stand_ins[0].ord = Some(steps[2].ord);
    for report in &mut steps[..2] {
        report.status = UnitStatus::Done;
        report.last_attempt = Some(0);
        report.assigned_cli = Some("claude".into());
        report.gathered_by.push("claude".into());
        report.assurance.clone_from(&writer.assurance);
    }
    steps[2].assigned_cli = Some(key.clone());
    steps[2].last_attempt = Some(0);
    steps[2].status = UnitStatus::Done;
    let check = &steps[2];
    let inputs = inputs::select(&steps, check).unwrap();
    assert_eq!(inputs.len(), 2);
    assert!(inputs
        .iter()
        .all(|i| i.required_input && i.contributes_to_work()));
    let method = method_for(
        &plan_run,
        check,
        &steps,
        Role::Evaluator,
        (0, Some("claude-opus-4-5")),
        Some(&key),
        true,
    );
    assert_eq!(method, ReviewMethod::FreshSession);
    assert!(!ReviewMinimum::DifferentModel.allows(method));
    assert!(!ReviewMinimum::OtherAgent.allows(method));

    // An approval of a report remains a fresh session after loading it again.
    let mut allowed = plan_run.clone();
    allowed.review_minimum = ReviewMinimum::FreshSession;
    let mut db = open_store(Some(":memory:")).unwrap();
    for u in &steps {
        let body = if u.ord == check.ord {
            "VERDICT: PASS"
        } else {
            &u.id
        };
        put_nodes(&mut db, &[u.to_node(), result(u, body)]).unwrap();
    }
    let mut gate = AssuranceReceipt::for_run(&allowed, 0);
    gate.observed_model = Some("claude-opus-4-5".into());
    record(
        &db,
        &allowed,
        check,
        &mut gate,
        Decisions {
            status: StepStatus::Ok,
            seat_ran: true,
            approved: true,
            evaluator: Some(&outcome),
            judge: None,
            judge_decision: None,
            qe: None,
        },
    );
    let fresh_review = gate.reviews[0].clone();
    assert!(fresh_review.accepted);
    assert_eq!(fresh_review.method, ReviewMethod::FreshSession);
    let mut sealed = check.clone();
    sealed.assurance = Some(gate);
    put_nodes(&mut db, &[sealed.to_node()]).unwrap();
    crate::assurance::bom::history::commit(&mut db, &sealed, None, None, None, None).unwrap();
    let stored = domain::review_units(&db, "job").unwrap();
    assert!(current(
        &db,
        &allowed,
        &stored,
        &stored[2],
        &fresh_review,
        None
    ));
    assert!(!current(
        &db,
        &plan_run,
        &stored,
        &stored[2],
        &fresh_review,
        None
    ));

    // A person retaining both edits cannot turn the prior gathering seats into model proof.
    let mut kept = steps.clone();
    let snapshot = |tree: &str| crate::worktree_guard::WorktreeSnapshot {
        head: "head".into(),
        head_ref: None,
        tree: tree.into(),
        taken_at_ms: 0,
        git_dir: None,
    };
    for report in &mut kept[..2] {
        report.worktree_mutation = Some(crate::worktree_guard::WorktreeMutation {
            before: snapshot("before"),
            after: snapshot("after"),
            changed: Vec::new(),
            head_moved: false,
            restored: false,
            restore_error: None,
            suggestion_ref: None,
        });
        assert!(crate::pipeline::authors_by_dispatch(report));
        assert!(!report.gathered_by.is_empty());
    }
    assert_eq!(
        method_for(
            &allowed,
            &kept[2],
            &kept,
            Role::Evaluator,
            (0, Some("claude-opus-4-5")),
            Some(&key),
            true,
        ),
        ReviewMethod::FreshSession
    );

    // Each input changes the subject. Old absent fields and new values both round-trip.
    let reread = |us: &[WorkUnit]| {
        let mut db = open_store(Some(":memory:")).unwrap();
        for u in us {
            put_nodes(&mut db, &[u.to_node(), result(u, &u.id)]).unwrap();
        }
        let sign =
            |v: &[WorkUnit]| fingerprint(&db, v, &v[2], 0, None, Some("claude-opus-4-5")).unwrap();
        let expected = sign(us);
        assert_eq!(sign(&domain::review_units(&db, "job").unwrap()), expected);
        expected
    };
    let mut previous = reread(&steps);
    for ix in 0..2 {
        steps[ix].assurance.as_mut().unwrap().observed_model = None;
        let next = reread(&steps);
        assert_ne!(previous, next);
        previous = next;
    }

    // The writer's observed model says nothing about a fix performed on
    // another step, even when that step is now assigned to the writer.
    let mut preflight = done("inspect", 0, "claude", PhaseRole::Neutral);
    preflight.stage = StageKind::Test;
    preflight.authored_by.push("pi".into());
    let with_fix = [preflight, writer.clone(), checker.clone()];
    assert_eq!(
        method_for(
            run,
            &checker,
            &with_fix,
            Role::Evaluator,
            (0, Some("claude-opus-4-5")),
            Some(&key),
            true
        ),
        ReviewMethod::FreshSession
    );
    assert!(!current(&store, run, &with_fix, &checker, &decision, None));
    let mut stronger = run.clone();
    stronger.review_minimum = ReviewMinimum::OtherAgent;
    assert!(!valid(&writer, &checker, &stronger));
    let mut changed = checker.clone();
    changed.assurance.as_mut().unwrap().observed_model = Some("claude-haiku-4-5".into());
    assert!(!valid(&writer, &changed, run));
    let mut missing = writer.clone();
    missing.assurance.as_mut().unwrap().observed_model = None;
    assert!(!valid(&missing, &checker, run));
    writer.authored_by.push("other".into());
    assert!(!valid(&writer, &checker, run));
}

fn run_with_review() -> (SqliteStore, domain::AgentSession, WorkUnit, WorkUnit) {
    let mut store = open_store(Some(":memory:")).unwrap();
    let mut run = session("job");
    run.assurance.review_minimum = ReviewMinimum::OtherAgent;
    review_policy::refresh(&store, &mut run).unwrap();
    let writer = done("write", 1, "claude", PhaseRole::Creator);
    let mut checker = done("check", 2, "codex", PhaseRole::Evaluator);
    put_nodes(
        &mut store,
        &[
            run.to_node(),
            writer.to_node(),
            checker.to_node(),
            result(&writer, "draft"),
            result(&checker, "VERDICT: PASS"),
        ],
    )
    .unwrap();
    let mut receipt = AssuranceReceipt::for_run(&run.assurance, 1);
    receipt.ran(DISTINCT_EVALUATOR);
    receipt.tree = Some("tree-one".into());
    let answer = crate::validator::parse_evaluator_verdict("VERDICT: PASS");
    record(
        &store,
        &run.assurance,
        &checker,
        &mut receipt,
        Decisions {
            status: StepStatus::Ok,
            seat_ran: true,
            approved: true,
            evaluator: Some(&answer),
            judge: None,
            judge_decision: None,
            qe: None,
        },
    );
    assert!(receipt.reviews[0].accepted, "{receipt:?}");
    checker.assurance = Some(receipt);
    crate::assurance::bom::history::commit(&mut store, &checker, Some(&run), None, None, None)
        .unwrap();
    (store, run, writer, checker)
}

fn checked_handoff(
    trees: &[&str],
    intermediate_writer: bool,
) -> (SqliteStore, domain::AgentSession, Vec<WorkUnit>) {
    use crate::assurance::bom;
    let mut db = open_store(Some(":memory:")).unwrap();
    let mut job = session("job");
    job.assurance.review_minimum = ReviewMinimum::OtherAgent;
    review_policy::refresh(&db, &mut job).unwrap();
    put_node(&mut db, job.to_node()).unwrap();
    let mut units = Vec::new();
    for (i, tree) in trees.iter().enumerate() {
        let writer = i == 0 || (i == 1 && intermediate_writer);
        let (seat, role, output) = if writer {
            ("claude", PhaseRole::Creator, "draft")
        } else {
            ("codex", PhaseRole::Evaluator, "VERDICT: PASS")
        };
        let mut u = done(&format!("step-{i}"), i as u32 + 1, seat, role);
        u.worktree_guarded = !writer;
        u.worktree_baseline = Some(crate::worktree_guard::WorktreeSnapshot {
            head: "1".repeat(40),
            head_ref: None,
            git_dir: Some("private-checkout".into()),
            tree: if writer {
                "0".repeat(40)
            } else {
                tree.to_string()
            },
            taken_at_ms: i as u64,
        });
        put_nodes(&mut db, &[u.to_node(), result(&u, output)]).unwrap();
        crate::execute::record_attempt_output(&mut db, &u, 1, "ok", output).unwrap();
        let mut r = AssuranceReceipt::for_run(&job.assurance, 1);
        r.executing_seat = Some(seat.into());
        if writer {
            let report: crate::repo_checks::RepoChecksReport = serde_json::from_value(serde_json::json!({
                "detected":[], "checks":[{"name":"test","argv":["true"],"source":"synthetic",
                    "duration_ms":1,"timed_out":false,"exit_code":0,"stdout_tail":"","stderr_tail":""}],
                "skipped":[], "passed":true, "tree":tree
            })).unwrap();
            r.tree_changed = Some(true);
            r.repo_checks_attempt = Some(1);
            r.repo_checks_digest = Some(bom::repository_digest(&report).unwrap());
            u.repo_checks = Some(report);
        } else {
            r.ran(DISTINCT_EVALUATOR);
            let verdict = crate::validator::parse_evaluator_verdict(output);
            record(
                &db,
                &job.assurance,
                &u,
                &mut r,
                Decisions {
                    status: StepStatus::Ok,
                    seat_ran: true,
                    approved: true,
                    evaluator: Some(&verdict),
                    judge: None,
                    judge_decision: None,
                    qe: None,
                },
            );
            assert!(r.reviews[0].accepted);
        }
        u.assurance = Some(r);
        bom::history::commit(
            &mut db,
            &u,
            Some(&job),
            u.repo_checks.as_ref(),
            Some(true),
            None,
        )
        .unwrap();
        units.push(u);
    }
    (db, job, units)
}

#[test]
fn outside_step_preserves_makers_and_verdict_but_not_independent_credit() {
    use crate::assurance::{bom, validation};
    let a = "a".repeat(40);
    let b = "b".repeat(40);
    for input in [&a, &b] {
        let gap = input != &a;
        let (db, job, _) = checked_handoff(&[&a, input], false);
        let view = bom::read(&db, "job").unwrap().unwrap();
        assert_eq!(view.steps[0].authors, ["claude"]);
        assert!(view.steps[1].authors.is_empty());
        assert!(view.gate_history[1].facts.judgments[0].decision.accepted);
        let verdict = &view.steps[1].facts.as_ref().unwrap().judgments[0];
        assert_eq!(verdict.decision.outcome, ReviewOutcome::Pass);
        assert_eq!(verdict.current_for_saved_materials, !gap);
        assert_eq!(view.steps[1].outside_step.is_some(), gap);
        if let Some(g) = &view.steps[1].outside_step {
            assert_eq!(g.checked_tree, a);
            assert_eq!(g.input_tree, b);
            assert_eq!(g.attribution, "unknown");
        }
        assert!(!serde_json::to_string(&view)
            .unwrap()
            .contains("private-checkout"));
        let delivery = for_delivery(&db, &job, input).unwrap();
        assert_eq!(delivery.independently_reviewed, !gap);
        assert_eq!(delivery.blocked, gap);
        let mut ordinary = job.clone();
        ordinary.assurance.review_minimum = ReviewMinimum::NoExtraRequirement;
        let optional = for_delivery(&db, &ordinary, input).unwrap();
        assert!(!optional.blocked);
        assert_eq!(optional.independently_reviewed, !gap);
        let about = serde_json::from_value(serde_json::json!({"kind":"job"})).unwrap();
        let answer = validation::job_decision(&db, "job", &about)
            .unwrap()
            .unwrap();
        let row = answer
            .obligations
            .iter()
            .find(|o| o.id == "review:2")
            .unwrap();
        assert_eq!(
            row.code,
            if gap {
                "changed_outside_step"
            } else {
                "current_review"
            }
        );
        assert_eq!(row.by.as_deref(), Some("codex"));
        assert_eq!(
            row.state,
            if gap {
                validation::State::Unknown
            } else {
                validation::State::Satisfied
            }
        );
        assert_eq!(
            answer
                .obligations
                .iter()
                .any(|o| o.code == "review_required"),
            gap
        );
    }
}

#[test]
fn outside_step_requires_a_current_checkout_and_the_same_writer_attempt() {
    use crate::assurance::bom;
    let (a, b) = ("a".repeat(40), "b".repeat(40));
    let (db, _, units) = checked_handoff(&[&a, &b], false);
    let flagged = |v: &[WorkUnit]| bom::outside_step(&db, v, &v[1]).is_some();
    assert!(flagged(&units));
    let mut v = units.clone();
    v[0].last_attempt = Some(2);
    assert!(!flagged(&v));
    let mut v = units.clone();
    v[1].worktree_baseline.as_mut().unwrap().git_dir = Some("different".into());
    assert!(!flagged(&v));
    let mut v = units.clone();
    v[1].worktree_baseline.as_mut().unwrap().tree = "c".repeat(40);
    assert!(!flagged(&v));
    let mut v = units.clone();
    v[1].worktree_guarded = false;
    assert!(!flagged(&v));
    let mut v = units.clone();
    v[1].authored_by.push("fixer".into());
    assert!(!flagged(&v));
    let (db, _, _) = checked_handoff(&[&a, &b, &b], true);
    let view = bom::read(&db, "job").unwrap().unwrap();
    assert!(view.steps[2].outside_step.is_none());
    assert!(view.steps[2].facts.as_ref().unwrap().judgments[0].current_for_saved_materials);
}

#[test]
fn outside_step_cannot_borrow_a_review_of_the_earlier_tree() {
    use crate::assurance::bom;
    let (a, b) = ("a".repeat(40), "b".repeat(40));
    let (db, job, _) = checked_handoff(&[&a, &a, &b], false);
    let view = bom::read(&db, "job").unwrap().unwrap();
    assert!(view.steps[1].facts.as_ref().unwrap().judgments[0].current_for_saved_materials);
    assert!(view.steps[2].outside_step.is_some());
    assert_eq!(view.review_coverage.unwrap().missing, Some(1));
    assert!(for_delivery(&db, &job, &a).unwrap().independently_reviewed);
    assert!(!for_delivery(&db, &job, &b).unwrap().independently_reviewed);
}

#[test]
fn review_coverage_follows_only_bound_writer_outputs_on_the_accepted_attempt() {
    use crate::assurance::bom;
    for linked in [false, true] {
        let mut store = open_store(Some(":memory:")).unwrap();
        let mut run = session("job");
        run.assurance.review_minimum = ReviewMinimum::OtherAgent;
        review_policy::refresh(&store, &mut run).unwrap();
        let first = done("first", 1, "claude", PhaseRole::Creator);
        let mut last = done("last", 2, "claude", PhaseRole::Creator);
        let mut check = done("check", 3, "codex", PhaseRole::Evaluator);
        if linked {
            last.depends_on = vec!["first".into()];
        }
        check.depends_on = vec!["last".into()];
        put_nodes(
            &mut store,
            &[
                run.to_node(),
                first.to_node(),
                last.to_node(),
                check.to_node(),
                result(&first, "initial change"),
                result(&last, "finish"),
                result(&check, "VERDICT: PASS"),
            ],
        )
        .unwrap();
        let mut receipt = AssuranceReceipt::for_run(&run.assurance, 1);
        receipt.ran(DISTINCT_EVALUATOR);
        let answer = crate::validator::parse_evaluator_verdict("VERDICT: PASS");
        record(
            &store,
            &run.assurance,
            &check,
            &mut receipt,
            Decisions {
                status: StepStatus::Ok,
                seat_ran: true,
                approved: true,
                evaluator: Some(&answer),
                judge: None,
                judge_decision: None,
                qe: None,
            },
        );
        check.assurance = Some(receipt);
        bom::history::commit(&mut store, &check, Some(&run), None, None, None).unwrap();
        let read = |db: &SqliteStore| {
            bom::read(db, "job")
                .unwrap()
                .unwrap()
                .review_coverage
                .unwrap()
        };
        let coverage = read(&store);
        assert_eq!(coverage.targets, [1, 2]);
        assert_eq!(coverage.covered, if linked { vec![1, 2] } else { vec![2] });
        assert_eq!(coverage.missing, (!linked).then_some(1));
        put_node(&mut store, result(&first, "different change")).unwrap();
        assert!(read(&store).covered.is_empty());
    }
}

#[test]
fn document_manifest_changes_invalidate_the_saved_subject() {
    let (store, _, writer, mut check) = run_with_review();
    let files = vec![crate::document_rules::DocumentFile {
        path: "/synthetic/draft.html".into(),
        sha256: "a".repeat(64),
    }];
    check.document_review = Some(crate::document_rules::DocumentReview {
        run_id: "job".into(),
        ord: check.ord,
        attempt: 1,
        seat: check.assigned_cli.clone().unwrap(),
        files,
        asked: crate::rule_check::reviewer_rules::Asked::new(&[], "manifest".into()),
    });
    let fingerprint = |u: &WorkUnit| {
        subject(&store, &[writer.clone(), u.clone()], u, 1, Some("tree-one")).unwrap()
    };
    let saved = fingerprint(&check);
    check.document_review.as_mut().unwrap().files[0].sha256 = "b".repeat(64);
    assert_ne!(fingerprint(&check), saved);
    check.document_review = None;
    assert_ne!(fingerprint(&check), saved);
}

#[test]
fn an_operator_can_judge_a_held_app_review_only_on_its_original_evidence() {
    use crate::assurance::bom::history;
    let (mut store, run, writer, mut check) = run_with_review();
    let text = "VERDICT: PASS";
    check.status = UnitStatus::Rejected;
    check.denial = Some(domain::UnitDenial::new(
        domain::DENIAL_SOURCE_JUDGE_UNAVAILABLE,
        "no judge",
    ));
    check.denials_behind = Some(pipeline::fold_record(check.denial.clone(), None, vec![]));
    let r = check.assurance.as_mut().unwrap();
    r.executing_seat = Some("codex".into());
    r.reviews[0].accepted = false;
    let mut held = result(&check, text);
    held.metadata
        .insert("resolution".into(), serde_json::json!("rejected"));
    put_node(&mut store, held).unwrap();
    crate::execute::record_attempt_output(&mut store, &check, 1, "ok", text).unwrap();
    history::commit(&mut store, &check, Some(&run), None, None, None).unwrap();
    let prepare = |store: &SqliteStore, u: &WorkUnit| {
        let mut receipt = u.assurance.clone().unwrap();
        let rows = history::operator_review(
            store,
            &run,
            &[writer.clone(), u.clone()],
            u,
            &mut receipt,
            "person",
            77,
        )
        .unwrap();
        (rows, receipt)
    };
    let mut unsafe_unit = check.clone();
    unsafe_unit.denials_behind = None;
    assert!(prepare(&store, &unsafe_unit).0.is_empty());
    unsafe_unit.denials_behind = check.denials_behind.clone();
    unsafe_unit
        .denials_behind
        .as_mut()
        .unwrap()
        .push(domain::UnitDenial::new("governance", "hold"));
    assert!(prepare(&store, &unsafe_unit).0.is_empty());
    put_node(&mut store, result(&writer, "other draft")).unwrap();
    assert!(prepare(&store, &check).0.is_empty());
    put_node(&mut store, result(&writer, "draft")).unwrap();
    let (mut nodes, receipt) = prepare(&store, &check);
    assert!(receipt.reviews[0].accepted && !nodes.is_empty());
    check.status = UnitStatus::Done;
    check.assurance = Some(receipt);
    check.denial = None;
    check.denials_behind = Some(vec![]);
    nodes.extend([check.to_node(), result(&check, text)]);
    put_nodes(&mut store, &nodes).unwrap();
    let saved = history::read(&store, "job").unwrap();
    assert_eq!(saved.len(), 3);
    assert_eq!(saved[1].status, UnitStatus::Rejected);
    assert!(!saved[1].facts.judgments[0].decision.accepted);
    let human = saved[2].operator_judge.as_ref().unwrap();
    assert_eq!(human.by, "person");
    assert_eq!(human.source_occurrence, saved[1].occurrence);
    let covered = |s: &SqliteStore, tree: &str| {
        coverage(s, &run, Some(tree), ReviewMinimum::OtherAgent)
            .unwrap()
            .complete()
    };
    assert!(covered(&store, "tree-one"));
    assert!(!covered(&store, "tree-two"));
    put_node(&mut store, result(&writer, "changed")).unwrap();
    assert!(!covered(&store, "tree-one"));
}

#[test]
fn operator_judgment_of_the_same_agent_never_satisfies_the_strict_minimum() {
    use crate::assurance::bom::history;
    let (mut db, run, writer, mut u) = run_with_review();
    let text = "VERDICT: PASS";
    u.status = UnitStatus::Rejected;
    u.assigned_cli = writer.assigned_cli.clone();
    u.denial = Some(domain::UnitDenial::new(
        domain::DENIAL_SOURCE_JUDGE_UNAVAILABLE,
        "no judge",
    ));
    u.denials_behind = Some(pipeline::fold_record(u.denial.clone(), None, vec![]));
    let mut output = result(&u, text);
    output
        .metadata
        .insert("resolution".into(), serde_json::json!("rejected"));
    put_nodes(&mut db, &[output, u.to_node()]).unwrap();
    crate::execute::record_attempt_output(&mut db, &u, 1, "ok", text).unwrap();
    let mut receipt = AssuranceReceipt::for_run(&run.assurance, 1);
    receipt.tree = Some("tree-one".into());
    receipt.executing_seat = u.assigned_cli.clone();
    receipt.skip(
        crate::assurance::JUDGE,
        crate::assurance::SKIP_NO_DISTINCT_SEAT,
        None,
    );
    let verdict = crate::validator::parse_evaluator_verdict(text);
    record(
        &db,
        &run.assurance,
        &u,
        &mut receipt,
        Decisions {
            status: StepStatus::Ok,
            seat_ran: true,
            approved: false,
            evaluator: Some(&verdict),
            judge: None,
            judge_decision: None,
            qe: None,
        },
    );
    assert_eq!(receipt.reviews[0].method, ReviewMethod::Unverified);
    u.assurance = Some(receipt.clone());
    history::commit(&mut db, &u, Some(&run), None, None, None).unwrap();
    let units = [writer.clone(), u.clone()];
    assert!(
        history::judge_candidate(&db, &run, &units, &u, &receipt, Some("tree-one"))
            .unwrap()
            .is_some()
    );
    assert!(
        history::judge_candidate(&db, &run, &units, &u, &receipt, Some("other-tree"))
            .unwrap()
            .is_none()
    );
    let mut rows =
        history::operator_review(&db, &run, &units, &u, &mut receipt, "person", 7).unwrap();
    assert!(!rows.is_empty());
    assert!(!receipt.reviews[0].accepted);
    u.status = UnitStatus::Done;
    u.denial = None;
    u.denials_behind = Some(vec![]);
    u.assurance = Some(receipt);
    rows.extend([u.to_node(), result(&u, text)]);
    put_nodes(&mut db, &rows).unwrap();
    let last = history::latest(&db, &run.id, &u, 1).unwrap().unwrap();
    assert_eq!(last.operator_judge.unwrap().by, "person");
    assert!(!last.facts.judgments[0].decision.accepted);
    assert!(
        !coverage(&db, &run, Some("tree-one"), ReviewMinimum::OtherAgent)
            .unwrap()
            .complete()
    );
}

#[test]
fn completed_bom_holds_its_original_minimum_while_new_work_uses_the_current_one() {
    use crate::assurance::bom;
    let mut store = open_store(Some(":memory:")).unwrap();
    let mut run = session("job");
    run.status = domain::SessionStatus::Completed;
    let work = done("write", 1, "claude", PhaseRole::Creator);
    put_nodes(&mut store, &[run.to_node(), work.to_node()]).unwrap();
    review_policy::set(&mut store, None, true, 0, "operator").unwrap();
    let read = |s: &SqliteStore| bom::read(s, "job").unwrap().unwrap();
    assert!(read(&store).review_minimum.is_default());
    run.status = domain::SessionStatus::AwaitingHuman;
    put_node(&mut store, run.to_node()).unwrap();
    assert_eq!(read(&store).review_minimum, ReviewMinimum::OtherAgent);
}

#[test]
fn rule_only_retry_reuses_the_observed_evaluator_and_never_relabels_the_turn() {
    use crate::assurance::bom::{self, history};
    let (mut store, run, writer, mut check) = run_with_review();
    let text = "VERDICT: PASS";
    // The evaluator finished successfully. A separate instrument held the gate.
    check.status = UnitStatus::Rejected;
    let r = check.assurance.as_mut().unwrap();
    r.executing_seat = Some("codex".into());
    r.reviews[0].accepted = false;
    let mut held = result(&check, text);
    held.metadata
        .insert("resolution".into(), serde_json::json!("rejected"));
    put_node(&mut store, held).unwrap();
    crate::execute::record_attempt_output(&mut store, &check, 1, "ok", text).unwrap();
    history::commit(&mut store, &check, Some(&run), None, None, None).unwrap();
    check.status = UnitStatus::Done;
    check.last_attempt = Some(2);
    check.requested_rejudge = Some(crate::domain::RequestedRejudge {
        attempt: 1,
        consumed: true,
        output: String::new(),
        seats: vec![],
        monitors: vec![],
        team: None,
        at: 1,
    });
    put_nodes(&mut store, &[check.to_node(), result(&check, text)]).unwrap();
    let stage = |s: &SqliteStore, u: &WorkUnit, tree: &str| {
        let answer = crate::validator::parse_evaluator_verdict(text);
        let mut r = AssuranceReceipt::for_run(&run.assurance, 2);
        r.tree = Some(tree.to_string());
        record(
            s,
            &run.assurance,
            u,
            &mut r,
            Decisions {
                status: StepStatus::Ok,
                seat_ran: false,
                approved: true,
                evaluator: Some(&answer),
                judge: None,
                judge_decision: None,
                qe: None,
            },
        );
        r
    };
    assert!(stage(&store, &check, "other-tree").reviews.is_empty());
    let mut ordinary = check.clone();
    ordinary.requested_rejudge = None;
    assert!(stage(&store, &ordinary, "tree-one").reviews.is_empty());
    let mut reassigned = check.clone();
    reassigned.assigned_cli = Some("pi".into());
    assert!(stage(&store, &reassigned, "tree-one").reviews.is_empty());
    put_node(&mut store, result(&check, "different answer")).unwrap();
    assert!(stage(&store, &check, "tree-one").reviews.is_empty());
    put_node(&mut store, result(&check, text)).unwrap();
    let r = stage(&store, &check, "tree-one");
    assert_eq!(r.reviews.len(), 1, "{r:?}");
    assert!(r.reviews[0].accepted);
    assert_eq!(r.reviews[0].attempt, 1);
    assert_eq!(r.attempt, 2);
    assert!(r.executing_seat.is_none());
    check.assurance = Some(r);
    history::commit(&mut store, &check, Some(&run), None, None, None).unwrap();
    assert_eq!(
        bom::read(&store, "job")
            .unwrap()
            .unwrap()
            .review_coverage
            .unwrap()
            .covered,
        [1]
    );
    assert!(
        for_delivery(&store, &run, "tree-one")
            .unwrap()
            .independently_reviewed
    );
    assert!(
        !for_delivery(&store, &run, "tree-two")
            .unwrap()
            .independently_reviewed
    );
    put_node(&mut store, result(&writer, "later change")).unwrap();
    assert!(
        !for_delivery(&store, &run, "tree-one")
            .unwrap()
            .independently_reviewed
    );
    assert!(stage(&store, &check, "tree-one").reviews.is_empty());
}

#[test]
fn output_production_assignment_and_observed_changes_are_separate() {
    use crate::assurance::bom;
    let (mut store, run, mut u, _) = run_with_review();
    let mut receipt = AssuranceReceipt::for_run(&run.assurance, 1);
    receipt.executing_seat = Some("claude".into());
    receipt.tree_changed = Some(false);
    u.authored_by = vec!["pi".into(), "claude".into()];
    u.assurance = Some(receipt);
    assert!(bom::output_by(&store, &u).is_none());
    crate::execute::record_attempt_output(&mut store, &u, 1, "ok", "draft").unwrap();
    assert_eq!(bom::output_by(&store, &u).as_deref(), Some("claude"));
    assert!(bom::authors(&store, &u).is_empty());
    assert_eq!(u.work_authors(), ["claude", "pi"]);
    u.assurance.as_mut().unwrap().tree_changed = Some(true);
    assert_eq!(bom::authors(&store, &u), ["claude"]);
    u.assigned_cli = Some("codex".into());
    assert!(bom::authors(&store, &u).is_empty());
    assert!(bom::output_by(&store, &u).is_none());
    u.assigned_cli = Some("claude".into());
    put_node(&mut store, result(&u, "edited")).unwrap();
    assert!(bom::authors(&store, &u).is_empty());
    assert!(bom::output_by(&store, &u).is_none());
}

#[test]
fn workflow_bom_separates_execution_from_a_current_judgment() {
    use crate::assurance::bom;
    let (mut store, _, writer, mut checker) = run_with_review();
    let read = |s: &SqliteStore| bom::read(s, "job").unwrap().unwrap();
    let original = read(&store);
    assert_eq!(original.steps.len(), 2);
    assert_eq!(original.steps[0].assigned_seat.as_deref(), Some("claude"));
    assert_eq!(original.steps[0].excluded_contributors, ["claude"]);
    assert!(original.steps[0].output_by.is_none());
    assert!(original.steps[0].authors.is_empty());
    assert!(original.steps[1].authors.is_empty());
    assert!(original.steps[1]
        .obligations
        .iter()
        .any(|o| o.check == "review"));
    let first = original.steps[1].facts.as_ref().unwrap();
    assert!(first.judgments[0].current_for_saved_materials);
    assert_eq!(first.ran, [DISTINCT_EVALUATOR]);
    assert!(bom::read(&store, "absent").unwrap().is_none());
    // A later edit leaves the run history intact and invalidates its old verdict.
    put_node(
        &mut store,
        result(&writer, "replacement answer that must stay private"),
    )
    .unwrap();
    let edited = read(&store);
    assert_ne!(
        original.steps[0].output_digest,
        edited.steps[0].output_digest
    );
    assert_eq!(
        original.steps[1].definition_digest,
        edited.steps[1].definition_digest
    );
    let receipt = edited.steps[1].facts.as_ref().unwrap();
    assert_eq!(receipt.ran, first.ran);
    assert_eq!(receipt.judgments[0].decision.outcome, ReviewOutcome::Pass);
    assert!(!receipt.judgments[0].current_for_saved_materials);
    let wire = serde_json::to_string(&edited).unwrap();
    assert!(!wire.contains("replacement answer"));
    assert!(!wire.contains("VERDICT: PASS"));
    // A fresh attempt does not borrow the prior attempt's facts.
    checker.last_attempt = Some(2);
    put_node(&mut store, checker.to_node()).unwrap();
    let retry = read(&store);
    assert!(retry.steps[1].facts.is_none());
    assert!(retry.steps[1].output_digest.is_none());
}

#[test]
fn workflow_bom_includes_custom_workflows_unknown_inputs_and_conditional_checks() {
    use crate::assurance::bom;
    let mut store = open_store(Some(":memory:")).unwrap();
    let mut run = session("job");
    run.workflow_id = "custom-unscripted".to_owned();
    run.problem = "private request text".to_owned();
    let mut u = WorkUnit::pending("job:custom", "job", 1, "private action");
    u.role = PhaseRole::Creator;
    u.assigned_cli = Some("codex".into());
    u.required_deliverables.push("private/path.md".into());
    u.repo_checks_floor = true;
    u.requires_capture_report = true;
    let mut later = WorkUnit::pending("job:second", "job", 2, "review");
    later.role = PhaseRole::Evaluator;
    later.depends_on = vec!["custom".into(), "missing".into()];
    later.gate = crate::workflow::GateSpec::HumanConfirm {
        unconditional: true,
    };
    put_nodes(&mut store, &[run.to_node(), later.to_node(), u.to_node()]).unwrap();
    let mut view = bom::read(&store, "job").unwrap().unwrap();
    assert_eq!(view.workflow, "custom-unscripted");
    assert!(view.steps[0].authors.is_empty());
    assert!(view.steps[0].facts.is_none());
    let checks = |o: &bom::Step| o.obligations.iter().map(|p| p.check).collect::<Vec<_>>();
    assert_eq!(
        checks(&view.steps[0]),
        ["repo_checks", "deliverable", "capture_report"]
    );
    assert_eq!(checks(&view.steps[1]), ["review", "decision"]);
    assert_eq!(view.steps[1].declared_inputs, [1]);
    assert_eq!(view.steps[1].unresolved_inputs, 1);
    let wire = serde_json::to_string(&view).unwrap();
    assert!(!wire.contains("private"));
    review_policy::set(&mut store, None, true, 0, "operator").unwrap();
    view = bom::read(&store, "job").unwrap().unwrap();
    assert_eq!(view.review_minimum, ReviewMinimum::OtherAgent);
    // Reading does not mutate the session. The actor captures changes before action.
    assert_eq!(
        domain::get_session(&store, "job")
            .unwrap()
            .unwrap()
            .assurance,
        run.assurance
    );
}

#[test]
fn lift_candidates_require_current_materials_attempt_and_tree() {
    use crate::deliver_lift::lift_candidates;

    let (mut store, mut run, writer, checker) = run_with_review();
    let mut units = [writer, checker];
    run.verified_tree = Some("tree-one".into());
    let current = lift_candidates(&store, &run, &units);
    assert_eq!(current.reviews.len(), 1);
    assert_eq!(current.reviews[0].role, Role::Evaluator);

    run.verified_tree = Some("tree-two".into());
    assert!(lift_candidates(&store, &run, &units).reviews.is_empty());
    run.verified_tree = None;
    assert!(lift_candidates(&store, &run, &units).reviews.is_empty());

    run.verified_tree = Some("tree-one".into());
    units[1].last_attempt = Some(2);
    assert!(lift_candidates(&store, &run, &units).reviews.is_empty());
    units[1].last_attempt = Some(1);
    units[1].assurance.as_mut().unwrap().reviews[0].accepted = false;
    assert!(lift_candidates(&store, &run, &units).reviews.is_empty());
    units[1].assurance.as_mut().unwrap().reviews[0].accepted = true;
    put_node(&mut store, result(&units[0], "different draft")).unwrap();
    let edited = lift_candidates(&store, &run, &units);
    assert!(edited.reviews.is_empty());
    assert_eq!(edited.ran, current.ran);
    assert_eq!(
        units[1].assurance.as_ref().unwrap().reviews,
        current.reviews
    );
}

#[test]
fn the_cursor_cannot_resurrect_a_superseded_review_decision() {
    let (mut store, run, _, checker) = run_with_review();
    let mut withdrawn = checker.clone();
    withdrawn.assurance.as_mut().unwrap().reviews[0].accepted = false;
    crate::assurance::bom::history::commit(&mut store, &withdrawn, Some(&run), None, None, None)
        .unwrap();
    put_node(&mut store, checker.to_node()).unwrap();
    let check = for_delivery(&store, &run, "tree-one").unwrap();
    assert!(check.blocked && !check.independently_reviewed);
}

#[test]
fn independent_review_follows_the_checked_tree_and_cannot_be_bypassed() {
    let (mut store, run, _, mut checker) = run_with_review();
    let check = for_delivery(&store, &run, "tree-one").unwrap();
    assert!(check.required && check.independently_reviewed);
    assert!(!check.bypass_enabled && !check.blocked && !check.approval_required);
    let moved = for_delivery(&store, &run, "tree-two").unwrap();
    assert!(moved.blocked && !moved.independently_reviewed && !moved.approval_required);
    review_policy::set_approval(&mut store, false, 0, "admin").unwrap();
    assert!(for_delivery(&store, &run, "tree-two").unwrap().blocked);
    checker.assurance.as_mut().unwrap().reviews[0].accepted = false;
    put_node(&mut store, checker.to_node()).unwrap();
    let rejected = for_delivery(&store, &run, "tree-one").unwrap();
    assert!(rejected.blocked && rejected.bypass_enabled && !rejected.independently_reviewed);
}

#[test]
fn no_author_no_review_and_admin_bypass_cannot_erase_a_tightened_floor() {
    let mut store = open_store(Some(":memory:")).unwrap();
    let mut run = session("job");
    review_policy::refresh(&store, &mut run).unwrap();
    let mut unit = done("noop", 1, "claude", PhaseRole::Neutral);
    unit.tool_cmd = Some(vec!["true".into()]);
    put_nodes(&mut store, &[run.to_node(), unit.to_node()]).unwrap();
    let tree = "ab".repeat(20);
    for invalid in ["", "HEAD", "abc", &"0".repeat(40), &"A".repeat(64)] {
        assert!(delivery(&mut store, "job", invalid).is_err());
    }
    assert!(delivery(&mut store, "missing", &tree).is_err());
    let check = delivery(&mut store, "job", &tree).unwrap();
    assert_eq!(check.tree, tree);
    assert!(!check.independently_reviewed && !check.required && !check.blocked);
    assert!(check.approval_required && !check.bypass_enabled);
    review_policy::set_approval(&mut store, false, 0, "admin").unwrap();
    let bypass = delivery(&mut store, "job", &tree).unwrap();
    assert!(!bypass.independently_reviewed && !bypass.approval_required && !bypass.blocked);
    review_policy::set(&mut store, None, true, 0, "admin").unwrap();
    assert!(delivery(&mut store, "job", &tree).unwrap().blocked);
    review_policy::set(&mut store, None, false, 1, "admin").unwrap();
    let frozen = delivery(&mut store, "job", &tree).unwrap();
    assert!(frozen.required && frozen.bypass_enabled && frozen.blocked);
}

#[test]
fn saved_review_matches_only_the_same_work_same_attempt_and_same_tree() {
    let (mut store, run, mut writer, mut checker) = run_with_review();
    let reloaded = domain::get_session(&store, "job").unwrap().unwrap();
    assert_eq!(run.assurance, reloaded.assurance);
    assert!(!serde_json::to_string(&reloaded)
        .unwrap()
        .contains("review_snapshot"));
    assert_eq!(missing(&store, &reloaded, Some("tree-one")).unwrap(), None);
    assert_eq!(
        missing(&store, &reloaded, Some("tree-two")).unwrap(),
        Some(1)
    );
    put_node(&mut store, result(&writer, "edited")).unwrap();
    assert_eq!(missing(&store, &run, None).unwrap(), Some(1));
    put_node(&mut store, result(&writer, "draft")).unwrap();
    assert_eq!(missing(&store, &run, None).unwrap(), None);
    checker.last_attempt = Some(2);
    put_node(&mut store, checker.to_node()).unwrap();
    assert_eq!(missing(&store, &run, None).unwrap(), Some(1));
    checker.last_attempt = Some(1);
    put_node(&mut store, checker.to_node()).unwrap();
    writer.last_attempt = Some(2);
    put_nodes(&mut store, &[writer.to_node(), result(&writer, "draft")]).unwrap();
    assert_eq!(missing(&store, &run, None).unwrap(), Some(1));
}

#[test]
fn a_damaged_record_or_missing_resolution_cannot_hide_the_author() {
    let (mut store, run, writer, _) = run_with_review();
    let mut partial = result(&writer, "draft");
    partial.metadata.remove("resolution");
    put_node(&mut store, partial).unwrap();
    assert_eq!(missing(&store, &run, None).unwrap(), Some(1));
    let mut damaged = writer.to_node();
    damaged
        .metadata
        .insert("ord".into(), serde_json::json!("bad"));
    put_node(&mut store, damaged).unwrap();
    assert!(missing(&store, &run, None).is_err());
}

#[test]
fn strict_review_excludes_a_fixer_without_promoting_the_check_to_a_writer() {
    let mut run = session("job");
    run.assurance.review_minimum = ReviewMinimum::OtherAgent;
    let writer = done("build", 1, "claude", PhaseRole::Creator);
    let mut fixed = done("inspect", 2, "codex", PhaseRole::Neutral);
    fixed.stage = StageKind::Test;
    fixed.authored_by.push("pi".into());
    let check = done("check", 3, "codex", PhaseRole::Evaluator);
    let units = [writer, fixed, check.clone()];
    let method = |us: &[WorkUnit], checker: &WorkUnit, role, seat| {
        observed_method(&run.assurance, checker, us, role, 1, Some(seat), true)
    };
    let materials = inputs::select(&units, &check).unwrap();
    assert_eq!(materials.len(), 1);
    assert_eq!(materials[0].unit.ord, 1);
    for role in [Role::Evaluator, Role::QeReviewer, Role::Judge] {
        for key in ["pi", "pi#2"] {
            assert_eq!(method(&units, &check, role, key), ReviewMethod::Unverified);
        }
    }
    assert_eq!(
        method(&units, &check, Role::Evaluator, "codex"),
        ReviewMethod::OtherAgent
    );
    assert_eq!(
        method(&units[1..], &check, Role::Evaluator, "codex"),
        ReviewMethod::Unverified
    );
    // A named dependency still excludes the producer of its answer.
    let mut named = check;
    named.depends_on.push("inspect".into());
    assert_eq!(
        method(&units, &named, Role::Evaluator, "codex"),
        ReviewMethod::Unverified
    );
}

#[test]
fn two_logins_and_a_coauthor_are_never_an_independent_review() {
    let (store, mut run, writer, checker) = run_with_review();
    let units = [writer, checker.clone()];
    assert_eq!(
        observed_method(
            &run.assurance,
            &checker,
            &units,
            Role::Evaluator,
            1,
            Some("claude#2"),
            true
        ),
        ReviewMethod::Unverified
    );
    run.assurance.parties.push("codex".into());
    assert_eq!(missing(&store, &run, None).unwrap(), Some(1));
}

#[test]
fn failed_worker_replayed_work_empty_answer_or_another_veto_earns_no_pass() {
    let (store, run, _, checker) = run_with_review();
    for (status, ran, approved, text) in [
        (StepStatus::Failed, true, true, "VERDICT: PASS"),
        (StepStatus::Ok, false, true, "VERDICT: PASS"),
        (StepStatus::Ok, true, false, "VERDICT: PASS"),
        (StepStatus::Ok, true, true, "VERDICT: PASS or VERDICT: FAIL"),
        (StepStatus::Ok, true, true, ""),
        (StepStatus::Ok, true, true, "VERDICT: CONDITIONAL"),
    ] {
        let mut receipt = AssuranceReceipt::for_run(&run.assurance, 1);
        receipt.ran(DISTINCT_EVALUATOR);
        let e = crate::validator::parse_evaluator_verdict(text);
        record(
            &store,
            &run.assurance,
            &checker,
            &mut receipt,
            Decisions {
                status,
                seat_ran: ran,
                approved,
                evaluator: Some(&e),
                judge: None,
                judge_decision: None,
                qe: None,
            },
        );
        assert!(!receipt.reviews.iter().any(|c| c.accepted));
    }
}

#[test]
fn gate_choice_valid_review_allows_finishing_but_not_editing() {
    let (mut store, mut run, writer, _) = run_with_review();
    run.unit_ix = 2;
    let gate = crate::interaction::open_gate("job", 2, Some(2), "finish", "terminal", 1);
    put_nodes(&mut store, &[run.to_node(), gate.to_node()]).unwrap();
    let offer = |s: &SqliteStore| {
        crate::actor::gate_actions::gate_actions(s, "job")
            .unwrap()
            .unwrap()
            .actions
    };
    let before = offer(&store);
    assert!(before
        .iter()
        .any(|a| a.action == "approve" && a.note == crate::NoteRule::None));
    assert!(!before.iter().any(|a| a.action == "amend_intent"));
    put_node(&mut store, result(&writer, "new answer")).unwrap();
    let after = offer(&store);
    assert!(!after.iter().any(|a| a.action == "approve"));
    assert!(after.iter().any(|a| a.action == "request_changes"));
    assert!(after.iter().any(|a| a.action == "reject"));
}

#[test]
fn transferred_skip_needs_the_original_and_later_gate_in_order() -> anyhow::Result<()> {
    use crate::assurance::{
        bom::{decisions, history},
        validation::{job_decision, State},
        DeliveryDecision,
    };
    use crate::rule_check::{
        tests::{carried_skip, reviewed_skip},
        RuleCheckReport, RuleStatus,
    };
    let mut job = session("job");
    job.unit_ix = 1;
    job.status = domain::SessionStatus::Completed;
    job.problem = "add max(xs)".into();
    job.assurance.delivery_decision = Some(DeliveryDecision {
        ord: 3,
        tree: "tree".into(),
        head: Some("head".into()),
        opening: 1,
        approved: true,
    });
    let mut from = done("review", 2, "codex", PhaseRole::Evaluator);
    from.run_base_commit = Some("b0".into());
    from.worktree_baseline = Some(crate::worktree_guard::WorktreeSnapshot {
        head: "head".into(),
        head_ref: None,
        tree: "tree".into(),
        taken_at_ms: 1,
        git_dir: None,
    });
    from.requested_rejudge = Some(domain::RequestedRejudge {
        attempt: 0,
        consumed: true,
        seats: vec![],
        monitors: vec![],
        output: String::new(),
        team: None,
        at: 1,
    });
    let mut to = done("deliver", 3, "tool", PhaseRole::Neutral);
    to.last_attempt = Some(0);
    to.tool_cmd = Some(vec!["deliver".into()]);
    let challenge = reviewed_skip(&[], None);
    assert_eq!(challenge.rows[0].status, RuleStatus::Unchecked);
    let mut skip = carried_skip(&challenge, "manual loop required");
    skip.ord = Some(from.ord);
    skip.seat_attempt = Some(0);
    skip.rulings_rev = Some(crate::actor::rulings_revision(
        &job.problem,
        &[],
        &[from.clone(), to.clone()],
    ));
    from.rule_skips.push(skip.clone());
    let attach = |u: &mut WorkUnit, report: RuleCheckReport| {
        let mut r = AssuranceReceipt::for_run(&job.assurance, u.last_attempt.unwrap());
        r.rules = report.rows.clone();
        r.tree = Some("tree".into());
        u.rule_check = Some(report);
        u.assurance = Some(r);
    };
    let source = reviewed_skip(&from.rule_skips, None);
    assert_eq!(source.rows[0].status, RuleStatus::Skipped);
    assert!(source.rows[0].skip_source.is_none());
    attach(&mut from, source);
    let seed = || -> anyhow::Result<SqliteStore> {
        let mut db = open_store(Some(":memory:"))?;
        put_nodes(
            &mut db,
            &[job.to_node(), from.to_node(), result(&from, "review")],
        )?;
        Ok(db)
    };
    let commit = |db: &mut SqliteStore, u: &WorkUnit| {
        history::commit(db, u, Some(&job), None, Some(true), None)
    };
    let check = |db: &SqliteStore, ord: u32, yes: bool| -> anyhow::Result<()> {
        let query = serde_json::from_value(serde_json::json!({"kind":"step","ord":ord}))?;
        let r = job_decision(db, "job", &query)?
            .unwrap()
            .obligations
            .into_iter()
            .find(|r| r.check == "rule")
            .unwrap();
        if yes {
            assert_eq!(
                (r.state, r.outcome, r.by_kind),
                (State::Satisfied, Some("skipped"), Some("unknown"))
            );
            assert_eq!(
                (r.by.as_deref(), r.at),
                (Some(skip.by.as_str()), Some(skip.at))
            );
        } else {
            assert_eq!(
                (r.state, r.code, r.by),
                (State::Unknown, "rule_unbound", None)
            );
        }
        Ok(())
    };
    let mut db = seed()?;
    commit(&mut db, &from)?;
    check(&db, 2, true)?;
    let units = [from.clone(), to.clone()];
    let standing = decisions::standing(&db, &job, &units, "tree", "head", "b0")?;
    assert_eq!(standing.len(), 1);
    assert!(decisions::standing(&db, &job, &units, "tree", "other", "b0")?.is_empty());
    let mut refused = job.clone();
    refused.assurance.delivery_decision = None;
    assert!(decisions::standing(&db, &refused, &units, "tree", "head", "b0")?.is_empty());
    let mut issued = reviewed_skip(&[], Some(&standing));
    assert_eq!(issued.rows[0].skip_source, skip.source());
    assert_ne!(
        issued.rows[0].evidence_key.as_ref(),
        Some(&skip.evidence_key)
    );
    decisions::PreSend::for_job(&job, &units, "tree", "head", "b0")?.stamp(&mut issued)?;
    // Refusal has no gate. Only the original worker can attest what it saw.
    {
        use crate::rule_check::{RuleHow, RuleOrigin, RuleVerdict};
        let mut held_db = seed()?;
        commit(&mut held_db, &from)?;
        let mut report = issued.clone();
        let key = standin::binding_key("claude", 1);
        report.rows.push(RuleVerdict {
            rule_id: "judge".into(),
            status: RuleStatus::Kept,
            origin: Some(RuleOrigin::Judge),
            how: RuleHow::Judge,
            judge: Some(key.clone()),
            rule_key: "a".repeat(64),
            evidence_key: Some("b".repeat(64)),
            ..Default::default()
        });
        report.rows.push(RuleVerdict {
            rule_id: "other".into(),
            status: RuleStatus::Unchecked,
            ..Default::default()
        });
        // The PR-text check is deferred and cannot be answered on a refusal.
        report.rows.push(RuleVerdict {
            rule_id: "pr-text".into(),
            status: RuleStatus::Deferred,
            how: RuleHow::Fact,
            origin: Some(RuleOrigin::Fact),
            rule_key: "d".repeat(64),
            ..Default::default()
        });
        decisions::PreSend::for_job(&job, &units, "tree", "head", "b0")?.stamp(&mut report)?;
        assert!(!report.carry_keys.contains_key("pr-text"));
        let capture = |j: &domain::AgentSession| {
            decisions::HeldRules::capture(j, &units, ("tree", "head", "b0"), &report, &standing)
        };
        assert!(capture(&refused).is_none());
        let proof = capture(&job).unwrap();
        let mut waiting = job.clone();
        waiting.status = domain::SessionStatus::AwaitingHuman;
        let run = &mut waiting.assurance;
        run.stand_in_aware = true;
        run.review_routing = Some(standin::ReviewRouting::Automatic);
        run.stand_ins.push(standin::StandInBinding {
            key: key.clone(),
            base: "claude".into(),
            role: standin::Role::RuleJudge,
            slot: 1,
            model: None,
            builder_model: None,
            lens: None,
            ord: Some(3),
            attempt: Some(0),
            subject: None,
            evidence: None,
            invocation: "turn".into(),
            reason: standin::Reason::OnlyOneHelper {
                cli: "claude".into(),
            },
            state: standin::STATE_ANSWERED.into(),
            display: None,
            abandoned: false,
        });
        let mut held = to.clone();
        held.status = UnitStatus::Rejected;
        held.denial = Some(domain::UnitDenial::new(
            crate::deliver_lift::DENIAL_SOURCE_DELIVER_REFUSAL,
            "held",
        ));
        held.rule_check = crate::cli_runner::delivery_guard::combine(Some(report.clone()), None);
        let saved = held.rule_check.as_ref().unwrap();
        assert_eq!(saved.rows, report.rows[..report.rows.len() - 1]);
        assert_eq!(saved.carry_keys, report.carry_keys);
        assert!(proof.verify(&waiting, &units, &held));
        let mut altered = held.clone();
        altered.rule_check.as_mut().unwrap().carry_keys.clear();
        assert!(!proof.verify(&waiting, &units, &altered));
        altered.rule_check = Some(report);
        assert!(!proof.verify(&waiting, &units, &altered));
        put_nodes(&mut held_db, &[waiting.to_node(), held.to_node()])?;
        crate::published_delivery::record(
            &mut held_db,
            &crate::published_delivery::PublishedDelivery {
                session_id: job.id.clone(),
                unit_id: held.id.clone(),
                attempt: job.attempt,
                repository: job.repo_ref.clone(),
                stopped_before_send: true,
                held_rules: Some(proof),
                ..Default::default()
            },
        )?;
        check(&held_db, 3, true)?;
        let query = serde_json::from_value(serde_json::json!({"kind":"step","ord":3}))?;
        let view = job_decision(&held_db, "job", &query)?.unwrap();
        assert!(view
            .obligations
            .iter()
            .any(|r| r.code == "step_held" && r.state == State::Open));
        assert!(view
            .obligations
            .iter()
            .any(|r| r.rule_id.as_deref() == Some("other") && r.state == State::Open));
        assert!(view
            .obligations
            .iter()
            .any(|r| r.rule_id.as_deref() == Some("judge")
                && r.state == State::Satisfied
                && r.by.as_ref() == Some(&key)
                && r.occurrence.is_none()));
        let d = waiting.assurance.delivery_decision.as_mut().unwrap();
        d.opening += 1;
        d.approved = false;
        put_node(&mut held_db, waiting.to_node())?;
        check(&held_db, 3, true)?;
        assert!(decisions::standing(&held_db, &waiting, &units, "tree", "head", "b0")?.is_empty());
        waiting.assurance.stand_ins.clear();
        put_node(&mut held_db, waiting.to_node())?;
        assert!(job_decision(&held_db, "job", &query)?
            .unwrap()
            .obligations
            .iter()
            .any(|r| r.rule_id.as_deref() == Some("judge")
                && r.state == State::Unknown
                && r.by.is_none()));
        for field in 0..3 {
            let mut changed = waiting.clone();
            match field {
                0 => changed
                    .assurance
                    .delivery_decision
                    .as_mut()
                    .unwrap()
                    .tree
                    .push('!'),
                1 => changed.problem.push('!'),
                _ => changed.attempt += 1,
            }
            put_node(&mut held_db, changed.to_node())?;
            check(&held_db, 3, false)?;
        }
        put_node(&mut held_db, waiting.to_node())?;
        let mut changed = from.clone();
        changed.rule_skips[0].reason.push('!');
        put_node(&mut held_db, changed.to_node())?;
        check(&held_db, 3, false)?;
        put_node(&mut held_db, from.to_node())?;
        held.rule_check.as_mut().unwrap().rows[0].reason.push('!');
        put_node(&mut held_db, held.to_node())?;
        check(&held_db, 3, false)?;
    }
    attach(&mut to, issued);
    put_node(&mut db, to.to_node())?;
    check(&db, 3, false)?;
    commit(&mut db, &to)?;
    check(&db, 3, true)?;
    let mut changed = from.clone();
    changed.rule_skips[0].reason.push('!');
    put_node(&mut db, changed.to_node())?;
    check(&db, 2, false)?;
    check(&db, 3, false)?;
    put_node(&mut db, from.to_node())?;
    let mut changed = to.clone();
    changed.rule_check.as_mut().unwrap().rows[0].skip_source = None;
    put_node(&mut db, changed.to_node())?;
    check(&db, 3, false)?;
    changed = to.clone();
    changed.rule_check.as_mut().unwrap().rows[0].origin = None;
    put_node(&mut db, changed.to_node())?;
    check(&db, 3, false)?;
    let mut reversed = seed()?;
    commit(&mut reversed, &to)?;
    check(&reversed, 3, false)?;
    commit(&mut reversed, &from)?;
    check(&reversed, 2, true)?;
    check(&reversed, 3, false)?;

    // A document retry can attest the decision about its own seat output
    // without a carry key. It cannot offer that answer for a later send.
    let mut local = from.clone();
    local.rule_skips[0].carry_key = None;
    local.rule_check.as_mut().unwrap().carry_keys.clear();
    let mut local_db = seed()?;
    commit(&mut local_db, &local)?;
    check(&local_db, 2, true)?;
    assert!(
        decisions::standing(&local_db, &job, &[local.clone(), to], "tree", "head", "b0")?
            .is_empty()
    );
    local.requested_rejudge = None;
    put_node(&mut local_db, local.to_node())?;
    check(&local_db, 2, false)?;
    Ok(())
}
