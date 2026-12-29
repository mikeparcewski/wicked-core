use super::*;
use crate::actor::sessions_detail_fold_tests::session;
use crate::assurance::ReviewMinimum;
use crate::domain::{put_node, put_nodes, MemberStepState, StageKind, UnitStatus};
use crate::team::{events::StepVerdict, StepReviewRecord};
use crate::workflow::{PhaseRole, StepOwner};
use wicked_apps_core::{
    open_store, synthetic_symbol, Language, Location, Node, NodeKind, Span, ToNode, SYMBOL_SCHEME,
};

fn step(name: &str, ord: u32, seat: &str, role: PhaseRole) -> WorkUnit {
    let mut u = WorkUnit::pending(format!("job:{name}"), "job", ord, name);
    u.status = UnitStatus::Done;
    u.role = role;
    u.team_run = true;
    u.assigned_cli = Some(seat.into());
    u.last_attempt = Some(0);
    u.stage = match role {
        PhaseRole::Creator => StageKind::Build,
        PhaseRole::Evaluator => StageKind::Review,
        PhaseRole::Neutral => StageKind::Recon,
    };
    let catalog = match role {
        PhaseRole::Creator => "build",
        PhaseRole::Evaluator => "critique",
        PhaseRole::Neutral => "understand",
    };
    u.catalog = Some(catalog.into());
    u.worktree_guarded = role != PhaseRole::Creator;
    u
}

fn output(u: &WorkUnit, attempt: u32, text: &str) -> Node {
    let kind = crate::execute::WORK_OUTPUT;
    let mut row = Node::new(
        synthetic_symbol(kind, &u.id),
        NodeKind::Other(kind.into()),
        u.id.clone(),
        Language::new(SYMBOL_SCHEME),
        Location::new("fixture", Span::ZERO),
    );
    row.metadata = serde_json::json!({
        "unit_id": u.id, "session_id": u.session_id, "assigned_cli": u.assigned_cli,
        "resolution": "resolved", "attempt": attempt, "output": text,
    })
    .as_object()
    .unwrap()
    .clone();
    row
}

#[test]
fn a_counted_member_keeps_the_work_attempt_separate_from_the_lead_turn() {
    let mut db = open_store(Some(":memory:")).unwrap();
    let mut u = step("change", 1, "claude", PhaseRole::Creator);
    u.owner = StepOwner::Team;
    u.last_attempt = Some(1);
    u.assurance = Some(AssuranceReceipt::for_run(&session("job").assurance, 0));
    u.member_step = Some(MemberStepState {
        member: "claude".into(),
        counted: true,
        reviews: vec![StepReviewRecord {
            step_id: "change".into(),
            reviewed_attempt: 0,
            verdict: StepVerdict::Accepted,
            reason: "checked".into(),
            held: None,
            to: None,
            member_reason: None,
            dispute: None,
        }],
        ..Default::default()
    });
    let check = step("verify", 2, "codex", PhaseRole::Evaluator);
    let fingerprint = |db: &dyn GraphRead, u: &WorkUnit| {
        subject(db, &[check.clone(), u.clone()], &check, 0, None)
    };
    put_nodes(
        &mut db,
        &[output(&u, 0, "member"), output(&check, 0, "PASS")],
    )
    .unwrap();
    assert_eq!(inputs::producer_attempt(&u), Some(0));
    assert!(saved_work(&db, &u).is_some());
    assert!(fingerprint(&db, &u).is_some());
    let mut missing = u.clone();
    missing.assurance = None;
    assert!(saved_work(&db, &missing).is_none());
    missing.member_step = None;
    assert!(saved_work(&db, &missing).is_none());
    let mut wrong = u.clone();
    wrong.member_step.as_mut().unwrap().reviews[0].reviewed_attempt = 1;
    assert!(fingerprint(&db, &wrong).is_none());
    let mut uncounted = u.clone();
    uncounted.member_step.as_mut().unwrap().counted = false;
    assert!(fingerprint(&db, &uncounted).is_none());
    let mut replan = u.clone();
    replan.member_step.as_mut().unwrap().replanned = true;
    assert!(fingerprint(&db, &replan).is_none());
    replan.member_step.as_mut().unwrap().counted = false;
    assert!(fingerprint(&db, &replan).is_none());
    put_node(&mut db, output(&u, 1, "lead review")).unwrap();
    assert!(fingerprint(&db, &u).is_none());
    assert!(saved_work(&db, &u).is_none());
    replan.assigned_cli = Some("pi".into());
    put_node(&mut db, output(&replan, 1, "replacement")).unwrap();
    assert!(fingerprint(&db, &replan).is_some());
    u.assigned_cli = Some("codex".into());
    assert_eq!(inputs::producer_attempt(&u), None);
}

#[test]
fn an_explicit_guarded_input_needs_a_resolution_for_this_job_and_producer() {
    let mut db = open_store(Some(":memory:")).unwrap();
    let mut facts = step("facts", 1, "pi", PhaseRole::Neutral);
    facts.catalog = Some("inspect".into());
    let mut check = step("verify", 2, "codex", PhaseRole::Evaluator);
    check.depends_on = vec!["facts".into()];
    let units = [facts.clone(), check.clone()];
    let rows = inputs::select(&units, &check).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].required_input && rows[0].target);
    for (key, stale) in [
        ("resolution", "rejected"),
        ("session_id", "another-job"),
        ("unit_id", "job:another-step"),
        ("assigned_cli", "another-seat"),
    ] {
        let mut wrong = output(&facts, 0, "result");
        wrong.metadata.insert(key.into(), stale.into());
        put_node(&mut db, wrong).unwrap();
        assert!(rows[0].saved(&db).is_none());
    }
    let mut denied = output(&facts, 0, "partial");
    denied
        .metadata
        .insert("resolution".into(), "rejected".into());
    put_node(&mut db, denied).unwrap();
    facts.status = UnitStatus::Rejected;
    assert!(saved_work(&db, &facts).is_some());
    let units = [facts, check.clone()];
    assert!(inputs::select(&units, &check).unwrap()[0]
        .saved(&db)
        .is_none());
}

#[test]
fn a_dependency_chain_binds_the_input_and_excludes_its_author_but_skips_incidental_reads() {
    let mut db = open_store(Some(":memory:")).unwrap();
    let reading = step("facts", 1, "codex", PhaseRole::Neutral);
    let other = step("other", 2, "pi", PhaseRole::Neutral);
    let mut write = step("write-tests", 3, "claude", PhaseRole::Creator);
    write.stage = StageKind::Test;
    write.depends_on = vec!["facts".into()];
    let mut check = step("verify", 4, "codex", PhaseRole::Evaluator);
    check.depends_on = vec!["write-tests".into()];
    let mut all = vec![check.clone(), other, write.clone(), reading.clone()];
    let rows = inputs::select(&all, &check).unwrap();
    assert_eq!(rows.iter().map(|i| i.unit.ord).collect::<Vec<_>>(), [1, 3]);
    let run = session("job");
    let method = |seat| {
        observed_method(
            &run.assurance,
            &check,
            &all,
            Role::Evaluator,
            0,
            Some(seat),
            true,
        )
    };
    assert_eq!(method("codex#2"), ReviewMethod::Unverified);
    assert_eq!(method("pi"), ReviewMethod::OtherAgent);
    let mut shared = check.clone();
    shared.observed_providers.push("same".into());
    let mut prior = all.clone();
    prior[3].observed_providers.push("same".into());
    assert_eq!(
        observed_method(
            &run.assurance,
            &shared,
            &prior,
            Role::Evaluator,
            0,
            Some("pi"),
            true
        ),
        ReviewMethod::Unverified
    );
    put_nodes(
        &mut db,
        &[output(&write, 0, "test"), output(&check, 0, "PASS")],
    )
    .unwrap();
    assert!(subject(&db, &all, &check, 0, None).is_none());
    put_node(&mut db, output(&reading, 0, "first")).unwrap();
    let original = subject(&db, &all, &check, 0, None).unwrap();
    all.reverse();
    assert_eq!(subject(&db, &all, &check, 0, None).unwrap(), original);
    put_node(&mut db, output(&reading, 0, "other")).unwrap();
    let changed = subject(&db, &all, &check, 0, None).unwrap();
    assert_ne!(changed, original);
    // The incidental read does not contribute, even with a missing input.
    all.iter_mut()
        .find(|u| u.phase_id() == Some("other"))
        .unwrap()
        .depends_on = vec!["absent".into()];
    assert_eq!(subject(&db, &all, &check, 0, None).unwrap(), changed);
    all.iter_mut()
        .find(|u| u.phase_id() == Some("write-tests"))
        .unwrap()
        .depends_on = vec!["absent".into()];
    assert!(subject(&db, &all, &check, 0, None).is_none());
}

#[test]
fn an_earlier_check_is_bound_without_making_its_reviewer_the_writer() {
    for role in [PhaseRole::Neutral, PhaseRole::Evaluator] {
        let mut advice = step("prior", 1, "codex", role);
        if role == PhaseRole::Neutral {
            advice.stage = StageKind::Test;
            advice.catalog = Some("test".into());
        }
        let mut work = step("work", 2, "claude", PhaseRole::Creator);
        work.depends_on = vec!["prior".into()];
        let mut check = step("verify", 3, "codex", PhaseRole::Evaluator);
        check.depends_on = vec!["work".into()];
        let run = session("job");
        let mut all = vec![advice, work, check.clone()];
        let materials = inputs::select(&all, &check).unwrap();
        assert!(materials[0].required_input && !materials[0].contributes_to_work());
        assert!(materials[1].required_input && materials[1].contributes_to_work());
        let method = |us: &[WorkUnit]| {
            observed_method(
                &run.assurance,
                &check,
                us,
                Role::Evaluator,
                0,
                Some("codex"),
                true,
            )
        };
        assert_eq!(method(&all), ReviewMethod::OtherAgent);
        all[0].authored_by.push("codex".into());
        assert_eq!(method(&all), ReviewMethod::Unverified);
    }
}

#[test]
fn distinct_recorded_scripts_can_share_a_launcher_but_aliases_still_conflict() {
    let mut writer = step("work", 1, "first", PhaseRole::Creator);
    for (before, after) in [
        ("node /opt/write.js", "node /opt/check.js"),
        ("python3 -m first", "python3 -m second"),
        ("npx -y @team/a@1", "npx -y @team/b@2"),
        ("bash '/team/first seat.sh'", "bash '/team/second seat.sh'"),
        ("env ENV=a node a.js", "env ENV=b node b.js"),
        ("uv run a.py", "uv run b.py"),
        ("bun a.js", "bun b.js"),
        ("deno run a.ts", "deno run b.ts"),
    ] {
        writer.assigned_invocation = Some(before.into());
        writer.authored_binaries = vec![crate::cli_runner::invocation_identity(before)];
        assert!(!same_program(after, &writer), "{before}");
        assert!(same_program(before, &writer));
    }
    writer.assigned_invocation = Some("node /tmp/check.js".into());
    writer.authored_binaries = vec!["node".into()];
    assert!(same_program("node ./check.js --review", &writer));
    assert!(same_program("node -e expression", &writer));
    writer.last_attempt = Some(1);
    assert!(same_program("node other.js", &writer));
}

#[test]
fn one_recorded_program_under_two_names_cannot_review_itself() {
    let run = session("job");
    let mut check = step("verify", 2, "alias", PhaseRole::Evaluator);
    check.assigned_invocation = Some("/path/primary --review".into());
    check.depends_on = vec!["work".into()];
    let mut work = step("work", 1, "primary", PhaseRole::Creator);
    work.assigned_invocation = Some("/path/primary --build".into());
    let method = |w: &WorkUnit| {
        observed_method(
            &run.assurance,
            &check,
            &[w.clone(), check.clone()],
            Role::Evaluator,
            0,
            Some("alias"),
            true,
        )
    };
    assert_eq!(method(&work), ReviewMethod::Unverified);
    work.assigned_invocation = Some("/path/different --build".into());
    assert_eq!(method(&work), ReviewMethod::OtherAgent);
    work.authored_binaries.push("primary".into());
    assert_eq!(method(&work), ReviewMethod::Unverified);
}

#[test]
fn an_understand_answer_needs_its_own_current_review() {
    let mut db = open_store(Some(":memory:")).unwrap();
    let mut run = session("job");
    run.assurance.review_minimum = ReviewMinimum::OtherAgent;
    let answer = step("answer", 1, "claude", PhaseRole::Neutral);
    let mut check = step("check", 2, "codex", PhaseRole::Evaluator);
    put_nodes(
        &mut db,
        &[
            answer.to_node(),
            check.to_node(),
            output(&answer, 0, "42"),
            output(&check, 0, "VERDICT: PASS"),
        ],
    )
    .unwrap();
    assert_eq!(missing(&db, &run, None).unwrap(), Some(1));
    let mut receipt = AssuranceReceipt::for_run(&run.assurance, 0);
    receipt.ran(DISTINCT_EVALUATOR);
    receipt.tree = Some("tree-one".into());
    let verdict = crate::validator::parse_evaluator_verdict("VERDICT: PASS");
    record(
        &db,
        &run.assurance,
        &check,
        &mut receipt,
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
    check.assurance = Some(receipt);
    put_node(&mut db, check.to_node()).unwrap();
    // The cursor alone cannot substitute for the actual gate decision.
    assert_eq!(missing(&db, &run, None).unwrap(), Some(1));
    crate::assurance::bom::history::commit(&mut db, &check, Some(&run), None, None, None).unwrap();
    assert_eq!(missing(&db, &run, None).unwrap(), None);
    let tree = coverage(&db, &run, Some("tree-one"), ReviewMinimum::OtherAgent).unwrap();
    assert!(tree.missing.is_none());
    assert!(!tree.complete());
    for invalid in [
        output(&answer, 0, ""),
        output(&answer, 1, "42"),
        output(&answer, 0, "43"),
    ] {
        put_node(&mut db, invalid).unwrap();
        assert_eq!(missing(&db, &run, None).unwrap(), Some(1));
    }
    put_node(&mut db, output(&answer, 0, "42")).unwrap();
    let later = step("new-answer", 3, "claude", PhaseRole::Neutral);
    put_node(&mut db, later.to_node()).unwrap();
    assert_eq!(missing(&db, &run, None).unwrap(), Some(3));
}

#[test]
fn a_report_rechecks_findings_and_prior_reports_without_turning_scope_into_work() {
    let scope = step("pa-scope", 1, "pi", PhaseRole::Neutral);
    let facts = step("facts", 2, "claude", PhaseRole::Neutral);
    let mut report = step("report", 3, "codex", PhaseRole::Evaluator);
    report.rubric = Some("cited-findings".into());
    let mut check = step("fidelity", 4, "pi", PhaseRole::Evaluator);
    check.rubric = Some("fidelity-to-source".into());
    let units = [scope, facts, report, check.clone()];
    let inputs = inputs::select(&units, &check).unwrap();
    let edges = inputs
        .iter()
        .map(|i| (i.unit.ord, i.target))
        .collect::<Vec<_>>();
    assert_eq!(edges, [(2, false), (3, true)]);
    check.rubric = Some("parity".into());
    assert!(inputs::select(&units, &check).unwrap().is_empty());
}

#[test]
fn no_result_cannot_clear_an_active_minimum() {
    let mut db = open_store(Some(":memory:")).unwrap();
    let mut run = session("job");
    run.assurance.review_minimum = ReviewMinimum::OtherAgent;
    assert!(missing(&db, &run, None).is_err());
    let scope = step("pa-scope", 1, "claude", PhaseRole::Neutral);
    put_node(&mut db, scope.to_node()).unwrap();
    assert_eq!(missing(&db, &run, None).unwrap(), Some(1));
    run.assurance.review_minimum = ReviewMinimum::default();
    assert_eq!(missing(&db, &run, None).unwrap(), None);
}

/// A built-in workflow exactly as shipped, floor-filled at a low score (which adds the review),
/// planned and seated by the engine's own rules, then finished in the shape a real run leaves:
/// an accepted member read has a second attempt, the lead's, and both seats gathered.
fn shipped(name: &str, seats: &[&str]) -> Vec<WorkUnit> {
    finished(crate::catalog::builtin_preset(name).unwrap(), seats)
}

fn finished(steps: Vec<crate::plan::PlanStep>, seats: &[&str]) -> Vec<WorkUnit> {
    let none = crate::domain::HumanConfirm::None;
    let plan = crate::plan::PlanSteps {
        steps,
        ..Default::default()
    };
    let filled = crate::plan::floor_fill(
        crate::catalog::catalog(),
        &plan,
        crate::plan::FloorInput {
            score: 30,
            destructive: false,
            human_confirm: &none,
            deliver: None,
            obligations: &[],
            ran: &[],
            requires_evaluator: true,
            requires_qe: false,
            power_absorbs: &[],
            qe_phases: &[],
        },
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let mut units = crate::plan::plan_from_def(&filled.def, "do it", "job");
    for u in &mut units {
        u.team_run = true;
    }
    let clis: Vec<crate::AgenticCli> = seats
        .iter()
        .map(|s| {
            serde_json::from_value(serde_json::json!({
                "key": s, "display_name": s, "binary": s,
                "headless_invocation": format!("{s} run {{PROMPT}}"),
            }))
            .unwrap()
        })
        .collect();
    let contract = session("job").assurance;
    let dists = crate::distribute::distribute_seated_bound(
        &units,
        &clis,
        "job",
        None,
        &[],
        &contract,
        true,
    )
    .unwrap();
    for (u, d) in units.iter_mut().zip(dists) {
        u.assigned_cli = Some(d.assigned_cli.clone());
        u.assigned_invocation = d.assigned_invocation;
        u.status = UnitStatus::Done;
        u.last_attempt = Some(0);
        if u.tool_cmd.is_some() {
            continue;
        }
        let seat = d.assigned_cli;
        u.observed_providers = vec![format!("{seat}.example:443")];
        if pipeline::is_report_gatherer(u) {
            u.gathered_by.push(seat.clone());
        }
        if pipeline::authors_by_dispatch(u) {
            u.authored_by.push(seat.clone());
        }
        if u.owner == StepOwner::Team && seat != seats[0] {
            u.last_attempt = Some(1);
            u.gathered_by.push(seats[0].into());
            u.observed_providers
                .push(format!("{}.example:443", seats[0]));
            let mut receipt = AssuranceReceipt::for_run(&contract, 0);
            receipt.executing_seat = Some(seat.clone());
            u.assurance = Some(receipt);
            u.member_step = Some(MemberStepState {
                member: seat,
                counted: true,
                reviews: vec![lead_says(u, 0, StepVerdict::Accepted)],
                ..Default::default()
            });
        }
    }
    units
}

fn lead_says(u: &WorkUnit, attempt: u32, verdict: StepVerdict) -> StepReviewRecord {
    StepReviewRecord {
        step_id: u.phase_id().unwrap().into(),
        reviewed_attempt: attempt,
        verdict,
        reason: "read".into(),
        held: None,
        to: None,
        member_reason: None,
        dispute: None,
    }
}

fn snapshot(tree: &str) -> crate::worktree_guard::WorktreeSnapshot {
    let row = serde_json::json!({"tree": tree, "head": "h", "taken_at_ms": 0});
    serde_json::from_value(row).unwrap()
}

fn named<'a>(units: &'a mut [WorkUnit], id: &str) -> &'a mut WorkUnit {
    units.iter_mut().find(|u| u.phase_id() == Some(id)).unwrap()
}

fn method_at(units: &[WorkUnit], id: &str, role: Role, seat: &str) -> ReviewMethod {
    let at = units.iter().find(|u| u.phase_id() == Some(id)).unwrap();
    let run = session("job").assurance;
    observed_method(&run, at, units, role, 0, Some(seat), true)
}

/// Store one checker's PASS the way its gate does.
fn pass(
    db: &mut dyn wicked_apps_core::GraphStore,
    run: &domain::AgentSession,
    u: &mut WorkUnit,
    tree: Option<&str>,
) {
    let mut receipt = AssuranceReceipt::for_run(&run.assurance, 0);
    receipt.ran(DISTINCT_EVALUATOR);
    receipt.tree = tree.map(str::to_owned);
    let verdict = crate::validator::parse_evaluator_verdict("VERDICT: PASS");
    record(
        db,
        &run.assurance,
        u,
        &mut receipt,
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
    u.assurance = Some(receipt);
    crate::assurance::bom::history::commit(db, u, Some(run), None, None, None).unwrap();
}

#[test]
fn the_shipped_bug_workflow_has_an_independent_review_with_two_agents() {
    let strict = ReviewMinimum::OtherAgent;
    for (minimum, tree) in [
        (strict, Some("tree-one")),
        (strict, None),
        (ReviewMinimum::default(), Some("tree-one")),
        (ReviewMinimum::default(), None),
    ] {
        let mut units = shipped("bug", &["claude", "codex"]);
        let mut seat = |id: &str| named(&mut units, id).assigned_cli.clone().unwrap();
        assert_eq!(
            ["triage", "reproduce", "fix", "verify", "review"].map(&mut seat),
            ["codex", "codex", "claude", "codex", "codex"]
        );
        if tree.is_some() {
            // In a worktree each step has the tree it began on. The fix makes a new one.
            for u in &mut units {
                let began = if u.ord > 3 { "tree-one" } else { "base" };
                u.worktree_baseline = Some(snapshot(began));
            }
            named(&mut units, "triage").assurance.as_mut().unwrap().tree = Some("base".into());
        }
        let mut run = session("job");
        run.assurance.review_minimum = minimum;
        let mut db = open_store(Some(":memory:")).unwrap();
        let mut rows = vec![run.to_node()];
        for u in &units {
            rows.push(u.to_node());
            rows.push(output(u, 0, u.phase_id().unwrap()));
        }
        put_nodes(&mut db, &rows).unwrap();
        for id in ["verify", "review"] {
            pass(&mut db, &run, named(&mut units, id), tree);
            let got = named(&mut units, id).assurance.clone().unwrap();
            assert_eq!(got.reviews[0].method, ReviewMethod::OtherAgent, "{id}");
            assert!(got.reviews[0].accepted, "{id}");
        }
        assert_eq!(missing(&db, &run, tree).unwrap(), None);
        assert!(coverage(&db, &run, tree, strict).unwrap().complete());
        // The job's own validation has nothing open about these reviews.
        for id in ["verify", "review"] {
            let about = serde_json::json!({"kind": "step", "ord": named(&mut units, id).ord});
            let about = serde_json::from_value(about).unwrap();
            let step = crate::assurance::validation::job_decision(&db, "job", &about).unwrap();
            let step = serde_json::to_string(&step.unwrap()).unwrap();
            assert!(
                step.contains("\"review\"") && !step.contains("review_not_current"),
                "{step}"
            );
        }
        if let Some(tree) = tree {
            let sent = for_delivery(&db, &run, tree).unwrap();
            assert!(sent.independently_reviewed && !sent.blocked);
        }
    }
}

#[test]
fn a_judge_of_the_fix_may_have_made_the_members_read() {
    let units = shipped("bug", &["claude", "codex"]);
    for (at, role) in [
        ("fix", Role::Judge),
        ("fix", Role::QeReviewer),
        ("verify", Role::Evaluator),
    ] {
        assert_eq!(
            method_at(&units, at, role, "codex"),
            ReviewMethod::OtherAgent
        );
        // The writer, and another login of the reader.
        assert_eq!(
            method_at(&units, at, role, "claude"),
            ReviewMethod::Unverified
        );
        assert_eq!(
            method_at(&units, at, role, "codex#2"),
            ReviewMethod::Unverified
        );
    }
    // A judge or QE reviewer of a step is never the agent that ran that step.
    for role in [Role::Judge, Role::QeReviewer] {
        assert_eq!(
            method_at(&units, "verify", role, "codex"),
            ReviewMethod::Unverified
        );
    }
}

#[test]
fn a_members_read_stays_in_the_record_and_in_the_subject() {
    let mut units = shipped("bug", &["claude", "codex"]);
    let check = named(&mut units, "verify").clone();
    let read = named(&mut units, "triage").clone();
    let inputs = inputs::select(&units, &check).unwrap();
    let row = inputs.iter().find(|i| i.unit.ord == read.ord).unwrap();
    assert!(row.required_input && !row.target && row.contributes_to_work());
    let mut db = open_store(Some(":memory:")).unwrap();
    let rows = units
        .iter()
        .map(|u| output(u, 0, "one"))
        .collect::<Vec<_>>();
    put_nodes(&mut db, &rows).unwrap();
    let before = subject(&db, &units, &check, 0, None).unwrap();
    put_node(&mut db, output(&read, 0, "two")).unwrap();
    assert_ne!(subject(&db, &units, &check, 0, None).unwrap(), before);
}

#[test]
fn a_members_read_is_no_way_around_any_other_exclusion() {
    type Change = fn(&mut Vec<WorkUnit>);
    let changes: &[(&str, Change)] = &[
        ("an author on the read", |u| {
            named(u, "triage").authored_by.push("codex".into());
        }),
        ("a recorded binary", |u| {
            named(u, "triage").authored_binaries.push("other".into());
        }),
        ("an edit, also when it was put back", |u| {
            let s = serde_json::json!({"tree": "t", "head": "h", "taken_at_ms": 0});
            named(u, "triage").worktree_mutation = Some(
                serde_json::from_value(serde_json::json!({
                    "before": s, "after": s, "changed": [], "head_moved": false, "restored": true,
                }))
                .unwrap(),
            );
        }),
        ("a review edit", |u| {
            named(u, "triage").review_edits.push(
                serde_json::from_value(serde_json::json!({
                    "ord": 1, "attempt": 0, "seat": "codex", "before": "a", "after": "b",
                    "accepted": true,
                }))
                .unwrap(),
            );
        }),
        ("the receipt says the tree changed", |u| {
            named(u, "triage").assurance.as_mut().unwrap().tree_changed = Some(true);
        }),
        ("another tree than the read began on", |u| {
            let t = named(u, "triage");
            t.assurance.as_mut().unwrap().tree = Some("after".into());
            t.worktree_baseline = Some(snapshot("before"));
        }),
        ("not accepted", |u| {
            named(u, "triage").member_step.as_mut().unwrap().counted = false;
        }),
        ("the lead refused, a person or a council counted it", |u| {
            let t = named(u, "triage");
            let refused = lead_says(t, 0, StepVerdict::Rejected);
            t.member_step.as_mut().unwrap().reviews = vec![refused];
        }),
        ("the lead said nothing, a person counted it", |u| {
            named(u, "triage")
                .member_step
                .as_mut()
                .unwrap()
                .reviews
                .clear();
        }),
        ("the lead accepted another attempt", |u| {
            let t = named(u, "triage");
            let other = lead_says(t, 1, StepVerdict::Accepted);
            t.member_step.as_mut().unwrap().reviews = vec![other];
        }),
        ("the member did not accept the lead's word", |u| {
            let t = named(u, "triage");
            t.member_step.as_mut().unwrap().reviews[0].held = Some(true);
        }),
        ("nobody saw which address the fix used", |u| {
            named(u, "fix").observed_providers.clear();
        }),
        ("still under the lead's review", |u| {
            named(u, "triage").member_step.as_mut().unwrap().reviewing = Some(0);
        }),
        ("taken over by the lead", |u| {
            named(u, "triage").member_step.as_mut().unwrap().replanned = true;
        }),
        ("another member's step", |u| {
            named(u, "triage").member_step.as_mut().unwrap().member = "pi".into();
        }),
        ("no member record", |u| {
            named(u, "triage").member_step = None
        }),
        ("no receipt", |u| named(u, "triage").assurance = None),
        ("not finished", |u| {
            named(u, "triage").status = UnitStatus::Rejected;
        }),
        ("not guarded", |u| {
            named(u, "triage").worktree_guarded = false;
        }),
        ("the read ran code", |u| {
            named(u, "triage").executes_code = true;
        }),
        ("not a team step", |u| {
            named(u, "triage").owner = StepOwner::Pa;
        }),
        ("a report", |u| {
            named(u, "triage").rubric = Some("cited-findings".into());
        }),
        ("another login of the reader gathered too", |u| {
            named(u, "triage").gathered_by.push("codex#2".into());
        }),
        ("a report check", |u| {
            named(u, "verify").rubric = Some("cited-findings".into());
        }),
        ("the checker names the read itself", |u| {
            named(u, "verify").depends_on.push("triage".into());
        }),
        ("the checker runs the read's own skill", |u| {
            named(u, "triage").skill_ref = Some("same".into());
            named(u, "verify").skill_ref = Some("same".into());
        }),
        ("the reviewer wrote the fix", |u| {
            let fix = named(u, "fix");
            fix.assigned_cli = Some("codex".into());
            fix.authored_by = vec!["codex".into()];
        }),
        ("the reviewer helped with the fix", |u| {
            named(u, "fix").authored_by.push("codex".into());
        }),
        ("the fix is no creator's step", |u| {
            named(u, "fix").role = PhaseRole::Neutral;
        }),
        ("the fix is a report itself", |u| {
            named(u, "fix").rubric = Some("cited-findings".into());
        }),
        ("the work is a capture report", |u| {
            named(u, "fix").requires_capture_report = true;
        }),
        ("the fix is another member's step", |u| {
            named(u, "fix").owner = StepOwner::Team;
        }),
    ];
    let clean = shipped("bug", &["claude", "codex"]);
    let review = |u: &[WorkUnit]| method_at(u, "verify", Role::Evaluator, "codex");
    assert_eq!(review(&clean), ReviewMethod::OtherAgent);
    for (why, change) in changes {
        let mut units = clean.clone();
        change(&mut units);
        assert_eq!(review(&units), ReviewMethod::Unverified, "{why}");
    }
}

#[test]
fn a_read_the_lead_sent_back_once_and_then_accepted_is_clean() {
    let mut units = shipped("bug", &["claude", "codex"]);
    let t = named(&mut units, "triage");
    // Attempts: the read, the lead's no, the read again, the lead's yes.
    t.last_attempt = Some(3);
    t.assurance.as_mut().unwrap().attempt = 2;
    let said = vec![
        lead_says(t, 0, StepVerdict::Rejected),
        lead_says(t, 2, StepVerdict::Accepted),
    ];
    t.member_step.as_mut().unwrap().reviews = said;
    assert_eq!(
        method_at(&units, "verify", Role::Evaluator, "codex"),
        ReviewMethod::OtherAgent
    );
}

#[test]
fn a_reviewer_seen_at_the_leads_address_is_not_independent() {
    let mut units = shipped("bug", &["claude", "codex"]);
    let verify = named(&mut units, "verify");
    verify.observed_providers = vec!["claude.example:443".into()];
    let review = |u: &[WorkUnit]| method_at(u, "verify", Role::Evaluator, "codex");
    assert_eq!(review(&units), ReviewMethod::Unverified);
    // Also when only the read, not the fix, shows that address.
    named(&mut units, "fix").observed_providers.clear();
    assert_eq!(review(&units), ReviewMethod::Unverified);
}

#[test]
fn six_jobs_without_a_repository_differ_only_by_the_members_triage() {
    // `produce` and `critique`, as in the scripted runs. The strict rule changes no method.
    let step = |catalog: &str, id: &str, after: Option<&str>| crate::plan::PlanStep {
        catalog: catalog.into(),
        id: id.into(),
        depends_on: after.map(|a| vec![a.into()]),
        ..Default::default()
    };
    for (triage, reproduce) in [(true, true), (true, false), (false, true), (false, false)] {
        let (mut steps, mut last) = (Vec::new(), None);
        if triage {
            let mut read = step("understand", "triage", None);
            read.owner = Some(StepOwner::Team);
            steps.push(read);
            last = Some("triage");
        }
        if reproduce {
            steps.push(step("test_plan", "reproduce", last));
            last = Some("reproduce");
        }
        steps.push(step("produce", "fix", last));
        steps.push(step("critique", "verify", Some("fix")));
        let units = finished(steps, &["claude", "codex"]);
        assert_eq!(
            method_at(&units, "verify", Role::Evaluator, "codex"),
            ReviewMethod::OtherAgent,
            "triage {triage}, reproduce {reproduce}"
        );
    }
}

#[test]
fn a_reviewer_of_the_read_itself_or_under_another_name_is_not_independent() {
    let units = shipped("bug", &["claude", "codex"]);
    // Nothing was written after the read: the read is what the check is about.
    let mut read = units[0].clone();
    assert_eq!(read.phase_id(), Some("triage"));
    read.ord = 1;
    let mut check = step("check", 2, "codex", PhaseRole::Evaluator);
    check.depends_on = vec!["triage".into()];
    assert_eq!(
        method_at(&[read, check], "check", Role::Evaluator, "codex"),
        ReviewMethod::Unverified
    );
    // The same program under a second name gets no exemption.
    let mut alias = units.clone();
    let program = named(&mut alias, "triage").assigned_invocation.clone();
    let verify = named(&mut alias, "verify");
    verify.assigned_cli = Some("second".into());
    verify.assigned_invocation = program;
    assert_eq!(
        method_at(&alias, "verify", Role::Evaluator, "second"),
        ReviewMethod::Unverified
    );
}

#[test]
fn other_shipped_workflows_with_a_members_read() {
    // The server is code another agent wrote after the member's survey.
    let mcp = shipped("mcp-server", &["claude", "codex"]);
    assert_eq!(
        method_at(&mcp, "test", Role::Evaluator, "codex"),
        ReviewMethod::OtherAgent
    );
    assert_eq!(
        method_at(&mcp, "build", Role::Judge, "codex"),
        ReviewMethod::OtherAgent
    );
    // This review fetches the member's own sources again. It stays as it was.
    let learn = shipped("learn", &["claude", "codex"]);
    assert_eq!(
        method_at(&learn, "review", Role::Evaluator, "codex"),
        ReviewMethod::Unverified
    );
    // A judge of the text itself does not go over the sources again: another agent.
    assert_eq!(
        method_at(&learn, "author", Role::Judge, "codex"),
        ReviewMethod::OtherAgent
    );
    assert_eq!(
        method_at(&learn, "author", Role::Judge, "claude"),
        ReviewMethod::Unverified
    );
    // A capture report is made of the member's findings. It stays as it was.
    let mut capture = shipped("capture-learnings", &["claude", "codex"]);
    assert!(named(&mut capture, "capture").requires_capture_report);
    assert_eq!(
        method_at(&capture, "capture", Role::Judge, "codex"),
        ReviewMethod::Unverified
    );
}

#[test]
fn the_shipped_triage_before_a_produced_deliverable() {
    // The shipped steps, with `produce` in place of `build` for the lead's work.
    let mut steps = crate::catalog::builtin_preset("bug").unwrap();
    steps.iter_mut().find(|s| s.id == "fix").unwrap().catalog = "produce".into();
    let mut units = finished(steps, &["claude", "codex"]);
    let fix = named(&mut units, "fix");
    assert_eq!((fix.role, fix.executes_code), (PhaseRole::Creator, false));
    assert_eq!(
        method_at(&units, "verify", Role::Evaluator, "codex"),
        ReviewMethod::OtherAgent
    );
    assert_eq!(
        method_at(&units, "verify", Role::Evaluator, "claude"),
        ReviewMethod::Unverified
    );
}
