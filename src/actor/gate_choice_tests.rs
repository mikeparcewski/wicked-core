//! The offered review-sensitive choices must agree with the answer path.
//! Exercise saved rows and actual tree reads without dispatching any tool.
use super::*;
use crate::actor::{review_gate, sessions_detail_fold_tests::session, stand_in_gate};
use crate::assurance::{self as a, review_policy, ReviewMinimum};
use crate::domain::{get_session, put_nodes, session_units, StageKind, UnitDenial, UnitStatus};
use crate::interaction::{list_interactions, open_gate, InteractionStatus};
use crate::standin::{Role, SCOPE_ALWAYS, SCOPE_JOB};
use crate::workflow::PhaseRole;
use wicked_apps_core::{open_store, ToNode};

const JOB: &str = "choices";

fn writer() -> WorkUnit {
    let mut unit = WorkUnit::pending("choices:work", JOB, 1, "work");
    unit.status = UnitStatus::Done;
    unit.last_attempt = Some(1);
    unit.stage = StageKind::Build;
    unit.role = PhaseRole::Creator;
    unit.assigned_cli = Some("claude".into());
    unit
}

fn deliver() -> WorkUnit {
    let mut unit = WorkUnit::pending("choices:deliver", JOB, 2, "deliver");
    unit.tool_cmd = Some(vec!["fixture".into()]);
    unit
}

#[test]
fn delivery_keeps_a_review_only_judge_ahead_of_the_writers_stand_in() {
    // No launch. Use actual identity and bench selection for a two-seat job
    // with another configured host seat outside this run.
    let mut job = session(JOB);
    job.clis = vec!["claude".into(), "pi".into()];
    let registry: Vec<_> = wicked_council::registry::builtin()
        .into_iter()
        .filter(|c| matches!(c.key.as_str(), "claude" | "pi" | "codex"))
        .collect();
    job.benched_seats = crate::distribute::host_floor_benched_with(&registry, true, |c| {
        (c.key == "pi").then(|| crate::distribute::HOST_FLOOR_BENCH.to_owned())
    });
    assert!(job.benched_seats[0].governed_only);
    let mut author = writer();
    author.authored_by = vec!["claude".into()];
    author.authored_binaries = vec!["claude".into()];
    let mut check = WorkUnit::pending("choices:review", JOB, 2, "check");
    check.stage = StageKind::Review;
    check.role = PhaseRole::Evaluator;
    check.assigned_cli = Some("pi".into());
    check.status = UnitStatus::Done;
    let mut send = deliver();
    send.ord = 3;
    let mut units = [author, check, send];
    let judges = |job: &AgentSession, registry: &[crate::AgenticCli], units: &[WorkUnit]| {
        let pool = crate::actor::delivery_rule_pool(job, registry);
        crate::cli_runner::rule_judge_seats(
            &crate::pipeline::fallback_work_authors(units, 3),
            crate::pipeline::work_author_binaries(units, 3).as_deref(),
            &[],
            &units[2].exclude_seats,
            &[],
            &[],
            &pool,
            registry,
            false,
        )
        .0
    };
    assert_eq!(judges(&job, &registry, &units), ["pi"]);
    units[2].exclude_seats.push("pi".into());
    assert!(judges(&job, &registry, &units).is_empty());
    units[2].exclude_seats.clear();
    let mut denied = registry.clone();
    denied.iter_mut().find(|c| c.key == "pi").unwrap().health =
        Some(wicked_council::types::SeatHealth::unusable("signed out"));
    assert!(judges(&job, &denied, &units).is_empty());
    let mut alias = registry.clone();
    alias.iter_mut().find(|c| c.key == "pi").unwrap().binary = "claude".into();
    assert!(judges(&job, &alias, &units).is_empty());
    let mut one = job.clone();
    one.clis.truncate(1);
    assert!(judges(&one, &registry, &units).is_empty());
    let mut host = job.clone();
    host.clis = vec!["claude".into(), "codex".into()];
    host.benched_seats = crate::distribute::worktree_benched_with(&registry, true, false);
    assert!(judges(&host, &registry, &units).is_empty());
    let mut limited = job.clone();
    let mut hard = limited.benched_seats[0].clone();
    hard.governed_only = false;
    hard.reason = "quota".into();
    crate::domain::bench_seat(&mut limited.benched_seats, hard);
    assert!(judges(&limited, &registry, &units).is_empty());
    // A reviewer who also made an edit is a contributor, even if benched
    // only for governed work.
    units[1].authored_by.push("pi".into());
    units[1].authored_binaries.push("pi".into());
    assert!(judges(&job, &registry, &units).is_empty());
}

fn seed(db: &mut dyn GraphStore, job: &AgentSession, units: &[WorkUnit], kind: &str) {
    let ord = units.get(job.unit_ix).or_else(|| units.last()).unwrap().ord;
    let mut gate = open_gate(
        JOB,
        ord,
        (job.unit_ix > 0).then_some(1),
        "synthetic",
        kind,
        1,
    );
    gate.gate_seq = 7;
    let mut nodes = vec![job.to_node(), gate.to_node()];
    nodes.extend(units.iter().map(|u| u.to_node()));
    put_nodes(db, &nodes).unwrap();
}

fn action<'a>(card: &'a GateActions, token: &str) -> Option<&'a GateAction> {
    card.actions.iter().find(|a| a.action == token)
}

fn choices(db: &dyn GraphStore) -> GateActions {
    let saved = || get_session(db, JOB).unwrap().unwrap();
    let open = || list_interactions(db, Some(JOB), Some(InteractionStatus::Open)).unwrap();
    let before = saved();
    let rows = open();
    let units = session_units(db, JOB).unwrap();
    let card = gate_actions(db, JOB).unwrap().unwrap();
    assert_eq!(card.gate_seq, Some(7));
    assert_eq!(before.to_node().metadata, saved().to_node().metadata);
    assert_eq!(open()[0].to_node().metadata, rows[0].to_node().metadata);

    // Confirm each possible approval on a separate in-memory copy. A list
    // must not consume a permitted approval or reopen an old one.
    for (amend, note) in [(None, false), (Some("edit".into()), true)] {
        let mut trial = saved();
        review_policy::refresh(db, &mut trial).unwrap();
        let approve = HumanDecision::Approve {
            amend,
            amend_scope: AmendScope::Cursor,
        };
        let accepted = review_gate::confirm(db, &mut trial, &units, &rows, &approve, true).is_ok()
            && crate::actor::refuse_before_resolving(
                db,
                &trial,
                &units,
                JOB,
                &approve,
                Some("operator"),
                false,
                false,
            )
            .is_ok();
        let offered = action(&card, "approve").is_some_and(|a| match a.note {
            NoteRule::Optional => true,
            NoteRule::Required => note,
            NoteRule::None => !note,
        });
        assert_eq!(accepted, offered, "{approve:?} {card:?}");
        if accepted && before.assurance.delivery_decision.is_some() {
            assert!(trial.assurance.delivery_decision.as_ref().unwrap().approved);
        } else {
            assert_eq!(
                before.assurance.delivery_decision,
                trial.assurance.delivery_decision
            );
        }
    }
    assert!(action(&card, "reject").is_some());
    card
}

#[test]
fn gate_choice_terminal_and_repositoryless_delivery_follow_the_effective_minimum() {
    for kind in ["terminal", "deliver"] {
        let mut db = open_store(Some(":memory:")).unwrap();
        let mut job = session(JOB);
        job.unit_ix = 1;
        review_policy::refresh(&db, &mut job).unwrap();
        let mut units = vec![writer()];
        if kind == "deliver" {
            units.push(deliver());
        }
        seed(&mut db, &job, &units, kind);
        let initial = choices(&db);
        assert_eq!(
            action(&initial, "approve").unwrap().note,
            NoteRule::Optional
        );
        assert!(action(&initial, "amend_intent").is_some());
        review_policy::set(&mut db, None, true, 0, "admin").unwrap();
        review_policy::set(&mut db, None, false, 1, "admin").unwrap();
        let raised = choices(&db);
        assert!(action(&raised, "approve").is_none());
        assert!(action(&raised, "amend_intent").is_none());
        assert!(action(&raised, "request_changes").is_some());
        assert!(get_session(&db, JOB)
            .unwrap()
            .unwrap()
            .assurance
            .review_minimum
            .is_default());
    }
}

// Preserve both the result and its attempt. A mutable assignment alone
// cannot establish that this was an ordinary read-only answer.
fn save_read(db: &mut dyn GraphStore, job: &AgentSession, u: &mut WorkUnit) {
    use wicked_apps_core::{
        synthetic_symbol, Language, Location, Node, NodeKind, Span, SYMBOL_SCHEME,
    };
    let attempt = u.last_attempt.unwrap();
    u.stage = StageKind::Recon;
    u.worktree_guarded = true;
    let mut receipt = a::AssuranceReceipt::for_run(&job.assurance, attempt);
    receipt.executing_seat = u.assigned_cli.clone();
    u.assurance = Some(receipt);
    let kind = crate::execute::WORK_OUTPUT;
    let mut answer = Node::new(
        synthetic_symbol(kind, &u.id),
        NodeKind::Other(kind.into()),
        u.id.clone(),
        Language::new(SYMBOL_SCHEME),
        Location::new(format!("{kind}/{}", u.id), Span::ZERO),
    );
    answer.metadata = serde_json::json!({
        "unit_id":u.id,"session_id":u.session_id,"attempt":attempt,
        "assigned_cli":u.assigned_cli,"resolution":"resolved","output":"answer"
    })
    .as_object()
    .unwrap()
    .clone();
    crate::domain::put_node(db, answer).unwrap();
    crate::execute::record_attempt_output(db, u, attempt, "ok", "answer").unwrap();
    a::bom::history::commit(db, u, Some(job), None, None, None).unwrap();
}

// Mirrors Crew's repo-bound launch envelope. Paths are synthetic, never opened.
fn reserve_walkthrough_root(job: &mut AgentSession) {
    let base = if cfg!(windows) {
        "C:\\synthetic\\walkthroughs"
    } else {
        "/synthetic/walkthroughs"
    };
    let root = std::path::Path::new(base).join(&job.id);
    job.evidence_root = Some(root.to_string_lossy().into_owned());
    job.extra_write_roots = vec![root.join("author").to_string_lossy().into_owned()];
}

#[test]
fn strict_graph_tools_need_no_agent_and_cannot_authorize_delivery() {
    use a::bom::{self, ReviewEligibility::*};
    let _state = crate::code_graph::StateHomeScope::for_store("/synthetic/graph/core.db");
    let mut db = open_store(Some(":memory:")).unwrap();
    let repo: crate::repo::RepoEntry = serde_json::from_value(serde_json::json!({
        "id":"synthetic","name":"synthetic","root_path":"/synthetic/checkout","default_branch":"main",
        "graph_key":crate::code_graph::mint_repo_graph_key("synthetic")
    })).unwrap();
    crate::domain::put_node(&mut db, repo.to_node()).unwrap();
    let repo = crate::repo::get_repo(&db, &repo.id).unwrap().unwrap();
    let mut job = session(JOB);
    job.repo_ref = Some(repo.id.clone());
    job.problem = "Onboard repository: synthetic".into();
    job.human_confirm = crate::domain::HumanConfirm::parse(None).unwrap();
    job.auto_deliver = false;
    job.status = crate::domain::SessionStatus::Executing;
    assert!(job.clis.is_empty());
    reserve_walkthrough_root(&mut job);
    job.assurance.review_minimum = ReviewMinimum::OtherAgent;
    let def = crate::plan::compose(
        crate::catalog::catalog(),
        &crate::plan::PlanSteps {
            steps: crate::catalog::builtin_preset("onboarding").unwrap(),
            ..Default::default()
        },
    )
    .unwrap();
    let mut def = def;
    def.id = crate::plan_gate::per_run_def_id(JOB, 1);
    let mut units = crate::plan::plan_from_def(&def, &job.problem, JOB);
    assert!(units.iter().all(|u| u.team_run));
    assert_eq!(units.len(), 2);
    assert_eq!(bom::planned_eligibility(&units), ToolsOnly);
    let mut other = units.clone();
    // An arbitrary tool can be a candidate. It has no clearance for a checkout.
    other[0].tool_cmd = Some(vec!["unknown".into()]);
    assert_eq!(bom::planned_eligibility(&other), ToolsOnly);
    assert_eq!(bom::eligibility(&db, &job, &other).unwrap(), Required);
    other[0].tool_cmd = Some(vec![]);
    assert_eq!(bom::planned_eligibility(&other), Required);
    crate::plan::bind_repo_paths(&mut units, &repo);
    assert_eq!(units[0].phase_id(), Some("index"));
    assert_eq!(units[1].phase_id(), Some("annotate"));
    assert_eq!(
        units[0].tool_cmd.as_ref().unwrap(),
        &[
            "wicked-estate",
            "index",
            repo.root_path.as_str(),
            "--db",
            repo.code_graph_db.as_str()
        ]
    );
    assert_eq!(
        units[1].tool_cmd.as_ref().unwrap(),
        &[
            "wicked-estate",
            "clusters",
            "--annotate",
            "--db",
            repo.code_graph_db.as_str()
        ]
    );
    job.unit_ix = units.len();
    for u in &mut units {
        u.plan_rev = Some(1);
        u.assigned_cli = Some(u.tool_cmd.as_ref().unwrap()[0].clone());
        u.routing = Some(crate::domain::RoutingInfo::Tool);
        u.status = UnitStatus::Done;
        u.last_attempt = Some(0);
        u.assurance = Some(a::AssuranceReceipt::for_run(&job.assurance, 0));
    }
    assert_eq!(bom::eligibility(&db, &job, &units).unwrap(), Required);
    for u in &units {
        a::bom::history::commit(&mut db, u, Some(&job), None, None, None).unwrap();
    }
    let mut nodes = vec![job.to_node()];
    nodes.extend(units.iter().map(|u| u.to_node()));
    put_nodes(&mut db, &nodes).unwrap();
    assert_eq!(bom::eligibility(&db, &job, &units).unwrap(), ToolsOnly);
    let mut other = job.clone();
    other.extra_write_roots.push("other".into());
    assert_eq!(bom::eligibility(&db, &other, &units).unwrap(), Required);
    other = job.clone();
    other.evidence_root = None;
    assert_eq!(bom::eligibility(&db, &other, &units).unwrap(), Required);
    other = job.clone();
    other.id.push_str("-other");
    reserve_walkthrough_root(&mut other);
    other.id = job.id.clone();
    assert_eq!(bom::eligibility(&db, &other, &units).unwrap(), Required);
    other = job.clone();
    other.extra_write_roots[0].push_str("-other");
    assert_eq!(bom::eligibility(&db, &other, &units).unwrap(), Required);
    assert!(review_gate::completion_hold(&db, &job, &units)
        .unwrap()
        .is_none());
    let report = bom::read(&db, JOB).unwrap().unwrap();
    assert!(!report.review_applies);
    let c = report.review_coverage.unwrap();
    assert_eq!((c.writers, c.missing), (0, None));
    let delivery = a::validation::delivery_evidence(&db, &job, "observed-tree").unwrap();
    assert!(delivery.blocked && !delivery.independently_reviewed);
    units[1].changed_code = Some(true);
    assert_eq!(bom::eligibility(&db, &job, &units).unwrap(), Required);
    units[1].changed_code = None;
    units[1].tool_cmd.as_mut().unwrap()[4].push_str("-other");
    assert_eq!(bom::eligibility(&db, &job, &units).unwrap(), Required);
    units[1].tool_cmd = Some(vec!["unexpected".into()]);
    assert_eq!(bom::eligibility(&db, &job, &units).unwrap(), Required);
}

#[test]
fn strict_unbound_tools_use_the_plan_and_actual_receipts() {
    use a::bom::{self, ReviewEligibility::*};
    for (name, argv) in [
        ("run-evals", vec!["node", "report", "--runs-dir", "fixture"]),
        ("unrelated", vec!["synthetic-check", "--summary"]),
    ] {
        let mut db = open_store(Some(":memory:")).unwrap();
        let mut job = session(JOB);
        job.workflow_id = name.into();
        job.unit_ix = 1;
        job.assurance = a::RunAssurance::new(Some(&[]), false);
        job.assurance.review_minimum = ReviewMinimum::OtherAgent;
        let def: crate::workflow::WorkflowDef = serde_json::from_value(serde_json::json!({
            "id": name, "required_instruments": [],
            "phases":[{"id":"evaluate", "kind":"recon", "role":"neutral",
                "executor":{"type":"tool","cmd":argv}, "executes_code":false}]
        }))
        .unwrap();
        let mut u = crate::plan::plan_from_def(&def, "summary", JOB).remove(0);
        let one = |u: &WorkUnit| bom::planned_eligibility(std::slice::from_ref(u));
        assert_eq!(one(&u), ToolsOnly);
        let mut mixed = u.clone();
        mixed.id = format!("{JOB}:writer");
        mixed.ord = 2;
        mixed.tool_cmd = None;
        assert_eq!(bom::planned_eligibility(&[u.clone(), mixed]), Required);
        u.assigned_cli = Some(argv[0].into());
        u.routing = Some(crate::domain::RoutingInfo::Tool);
        u.status = UnitStatus::Done;
        u.last_attempt = Some(0);
        u.assurance = Some(a::AssuranceReceipt::for_run(&job.assurance, 0));
        let check = |db: &dyn GraphStore, job: &crate::domain::AgentSession, u: &WorkUnit| {
            bom::eligibility(db, job, std::slice::from_ref(u)).unwrap()
        };
        assert_eq!(check(&db, &job, &u), Required);
        crate::domain::put_node(&mut db, job.to_node()).unwrap();
        bom::history::commit(&mut db, &u, Some(&job), None, None, None).unwrap();
        assert_eq!(check(&db, &job, &u), ToolsOnly);
        assert!(
            review_gate::completion_hold(&db, &job, std::slice::from_ref(&u))
                .unwrap()
                .is_none()
        );
        let report = bom::read(&db, JOB).unwrap().unwrap();
        assert!(!report.review_applies);
        assert_eq!(report.review_coverage.unwrap().writers, 0);
        let delivery = a::validation::delivery_evidence(&db, &job, "observed-tree").unwrap();
        assert!(delivery.blocked && !delivery.independently_reviewed);
        let mut different = job.clone();
        different.problem.push_str(" changed");
        assert_eq!(check(&db, &different, &u), Required);
        let mut scoped = job.clone();
        scoped.extra_write_roots.push("results".into());
        assert_eq!(check(&db, &scoped, &u), Required);
        let mut stale = u.clone();
        stale.assurance = None;
        assert_eq!(check(&db, &job, &stale), Required);
        stale = u.clone();
        stale.required_deliverables.push("keep".into());
        assert_eq!(one(&stale), Required);
        stale = u.clone();
        stale.tool_cmd.as_mut().unwrap().push("--different".into());
        assert_eq!(check(&db, &job, &stale), Required);
        stale = u.clone();
        stale.assurance.as_mut().unwrap().tree_changed = Some(true);
        bom::history::commit(&mut db, &stale, Some(&job), None, None, None).unwrap();
        bom::history::commit(&mut db, &u, Some(&job), None, None, None).unwrap();
        assert_eq!(check(&db, &job, &u), Required);
    }
}

#[test]
fn strict_bound_tools_require_the_matching_worker_observation() {
    use a::bom::{self, ReviewEligibility::*};
    let _state = crate::code_graph::StateHomeScope::for_store("/synthetic/tools/core.db");
    let mut db = open_store(Some(":memory:")).unwrap();
    let repo: crate::repo::RepoEntry = serde_json::from_value(serde_json::json!({
        "id":"synthetic","name":"synthetic","root_path":"/synthetic/checkout","default_branch":"main",
        "graph_key":crate::code_graph::mint_repo_graph_key("synthetic")
    })).unwrap();
    crate::domain::put_node(&mut db, repo.to_node()).unwrap();
    let mut job = session(JOB);
    job.repo_ref = Some(repo.id.clone());
    job.workdir = Some("/synthetic/worktree".into());
    job.base_commit = Some("a".repeat(40));
    job.unit_ix = 1;
    let mut unit = WorkUnit::pending("choices:custom", JOB, 1, "check");
    unit.structured_description = true;
    unit.stage = StageKind::Recon;
    unit.role = PhaseRole::Neutral;
    unit.tool_cmd = Some(vec!["inspect".into()]);
    unit.assigned_cli = Some("inspect".into());
    unit.routing = Some(crate::domain::RoutingInfo::Tool);
    let probe = |s: &crate::domain::AgentSession| {
        bom::tool_probe(&db, s, std::slice::from_ref(&unit), &unit)
    };
    assert!(probe(&job).is_none());
    job.assurance.review_minimum = ReviewMinimum::OtherAgent;
    assert_eq!(
        probe(&job),
        Some((repo.root_path.clone(), job.base_commit.clone().unwrap()))
    );
    unit.status = UnitStatus::Done;
    unit.last_attempt = Some(0);
    unit.run_base_commit = job.base_commit.clone();
    unit.assurance = Some(a::AssuranceReceipt::for_run(&job.assurance, 0));
    let eligibility = |db: &dyn GraphStore, s: &crate::domain::AgentSession, u: &WorkUnit| {
        bom::eligibility(db, s, std::slice::from_ref(u)).unwrap()
    };
    assert_eq!(eligibility(&db, &job, &unit), Required);
    unit.assurance.as_mut().unwrap().tree_changed = Some(false);
    assert_eq!(eligibility(&db, &job, &unit), Required);
    bom::history::commit(&mut db, &unit, Some(&job), None, None, None).unwrap();
    assert_eq!(eligibility(&db, &job, &unit), ToolsOnly);
    let mut changed = job.clone();
    changed.base_commit = Some("b".repeat(40));
    assert_eq!(eligibility(&db, &changed, &unit), Required);
    unit.assurance.as_mut().unwrap().tree_changed = None;
    assert_eq!(eligibility(&db, &job, &unit), Required);
    unit.assurance.as_mut().unwrap().tree_changed = Some(true);
    bom::history::commit(&mut db, &unit, Some(&job), None, None, None).unwrap();
    assert_eq!(eligibility(&db, &job, &unit), Required);
    unit.assurance.as_mut().unwrap().tree_changed = Some(false);
    bom::history::commit(&mut db, &unit, Some(&job), None, None, None).unwrap();
    assert_eq!(eligibility(&db, &job, &unit), Required);
}

#[test]
fn strict_registered_read_needs_clean_history_and_no_durable_result() {
    use a::bom::{self, ReviewEligibility::*};
    let mut db = open_store(Some(":memory:")).unwrap();
    let mut job = session(JOB);
    job.unit_ix = 1;
    job.assurance.review_minimum = ReviewMinimum::OtherAgent;
    let def: crate::workflow::WorkflowDef = serde_json::from_value(serde_json::json!({
        "id":"inspect-fixture","required_instruments":[],
        "phases":[{"id":"inspect","kind":"recon","role":"neutral","executes_code":false}]
    }))
    .unwrap();
    let mut u = crate::plan::plan_from_def(&def, "inspect", JOB).remove(0);
    assert_eq!(bom::planned_eligibility(std::slice::from_ref(&u)), ReadOnly);
    u.assigned_cli = Some("claude".into());
    u.last_attempt = Some(0);
    u.status = UnitStatus::Done;
    let eligible = |db: &dyn GraphStore, u: &WorkUnit| {
        bom::eligibility(db, &job, std::slice::from_ref(u)).unwrap()
    };
    assert_eq!(eligible(&db, &u), Required);
    save_read(&mut db, &job, &mut u);
    assert_eq!(eligible(&db, &u), ReadOnly);
    let mut scoped = job.clone();
    scoped.repo_ref = Some("synthetic".into());
    reserve_walkthrough_root(&mut scoped);
    assert_eq!(
        bom::eligibility(&db, &scoped, std::slice::from_ref(&u)).unwrap(),
        ReadOnly
    );
    // Matching directories never excuse a write.
    let mut changed = u.clone();
    changed.assurance.as_mut().unwrap().tree_changed = Some(true);
    assert_eq!(
        bom::eligibility(&db, &scoped, std::slice::from_ref(&changed)).unwrap(),
        Required
    );
    seed(&mut db, &job, std::slice::from_ref(&u), "terminal");
    assert!(
        review_gate::completion_hold(&db, &job, std::slice::from_ref(&u))
            .unwrap()
            .is_none()
    );
    assert!(action(&choices(&db), "approve").is_some());
    crate::execute::record_attempt_output(&mut db, &u, 0, "ok", "different answer").unwrap();
    assert_eq!(eligible(&db, &u), Required);
    crate::execute::record_attempt_output(&mut db, &u, 0, "ok", "answer").unwrap();
    let mut changed = u.clone();
    changed.role = PhaseRole::Creator;
    assert_eq!(eligible(&db, &changed), Required);
    changed = u.clone();
    changed.write_set.push("artifact".into());
    assert_eq!(eligible(&db, &changed), Required);
    changed = u.clone();
    changed.assigned_cli = Some("other".into());
    assert_eq!(eligible(&db, &changed), Required);
    changed = u.clone();
    changed.required_deliverables.push("research.md".into());
    assert_eq!(eligible(&db, &changed), Required);
    // An earlier measured write cannot disappear on a clean retry.
    u.assurance.as_mut().unwrap().tree_changed = Some(true);
    bom::history::commit(&mut db, &u, Some(&job), None, None, None).unwrap();
    u.last_attempt = Some(1);
    save_read(&mut db, &job, &mut u);
    assert_eq!(eligible(&db, &u), Required);
    crate::domain::put_node(&mut db, u.to_node()).unwrap();
    assert!(
        review_gate::completion_hold(&db, &job, std::slice::from_ref(&u))
            .unwrap()
            .is_some()
    );
}

#[test]
fn gate_choice_hold_is_not_an_approval_and_ordinary_chat_is_unchanged() {
    let mut db = open_store(Some(":memory:")).unwrap();
    let mut job = session(JOB);
    job.unit_ix = 1;
    seed(&mut db, &job, &[writer(), deliver()], a::bom::HOLD);
    let held = choices(&db);
    let actions: Vec<_> = held.actions.iter().map(|a| a.action.as_str()).collect();
    assert_eq!(actions, ["request_changes", "reject"]);

    let mut db = open_store(Some(":memory:")).unwrap();
    job.assurance.review_minimum = ReviewMinimum::OtherAgent;
    let mut chat = writer();
    chat.catalog = Some("understand".into());
    chat.role = PhaseRole::Neutral;
    chat.executes_code = false;
    chat.gate = crate::workflow::GateSpec::HumanConfirm {
        unconditional: true,
    };
    assert!(a::bom::transient(std::slice::from_ref(&chat)));
    save_read(&mut db, &job, &mut chat);
    seed(&mut db, &job, &[chat], "terminal");
    let card = choices(&db);
    assert_eq!(action(&card, "approve").unwrap().note, NoteRule::Optional);
    assert!(action(&card, "amend_intent").is_some());
}

#[test]
fn strict_read_turn_accepts_a_guarded_read_but_holds_a_write() {
    let mut db = open_store(Some(":memory:")).unwrap();
    let mut job = session(JOB);
    job.unit_ix = 1;
    job.assurance.review_minimum = ReviewMinimum::OtherAgent;
    let mut turn = writer();
    turn.catalog = Some("understand".into());
    turn.role = PhaseRole::Neutral;
    turn.executes_code = false;
    turn.worktree_guarded = true;
    turn.gate = crate::workflow::GateSpec::Auto;
    let baseline = crate::worktree_guard::WorktreeSnapshot {
        head: "original".into(),
        head_ref: None,
        tree: "clean".into(),
        taken_at_ms: 1,
        git_dir: None,
    };
    turn.worktree_baseline = Some(baseline.clone());
    save_read(&mut db, &job, &mut turn);
    let hold = |db: &mut dyn GraphStore, unit: &WorkUnit| {
        let units = std::slice::from_ref(unit);
        seed(db, &job, units, "terminal");
        review_gate::completion_hold(db, &job, units).unwrap()
    };
    assert!(hold(&mut db, &turn).is_none());
    turn.answer_only = true;
    assert!(hold(&mut db, &turn).is_none());
    turn.assurance.as_mut().unwrap().tree_changed = Some(true);
    assert!(!a::bom::transient(std::slice::from_ref(&turn)));
    turn.authored_by.push("claude".into());
    assert!(hold(&mut db, &turn).is_some());
    turn.assurance.as_mut().unwrap().tree_changed = None;
    assert!(hold(&mut db, &turn).is_some());
    turn.authored_by.clear();
    turn.worktree_mutation = Some(crate::worktree_guard::WorktreeMutation {
        before: baseline.clone(),
        after: crate::worktree_guard::WorktreeSnapshot {
            head: "changed".into(),
            ..baseline
        },
        changed: Vec::new(),
        head_moved: true,
        restored: false,
        restore_error: None,
        suggestion_ref: None,
    });
    assert!(hold(&mut db, &turn).is_some());
    turn.worktree_mutation = None;
    turn.required_deliverables.push("report.md".into());
    assert!(!a::bom::transient(std::slice::from_ref(&turn)));
    turn.required_deliverables.clear();
    turn.requires_capture_report = true;
    assert!(!a::bom::transient(std::slice::from_ref(&turn)));
    turn.requires_capture_report = false;
    turn.executes_code = true;
    assert!(!a::bom::transient(std::slice::from_ref(&turn)));
}

#[test]
fn strict_read_turn_distinguishes_continued_chat_from_a_report() {
    let mut first = writer();
    first.id = format!("{JOB}:answer-1");
    first.catalog = Some("understand".into());
    first.role = PhaseRole::Neutral;
    first.executes_code = false;
    first.gate = crate::workflow::GateSpec::HumanConfirm {
        unconditional: true,
    };
    let mut second = first.clone();
    second.id = format!("{JOB}:answer-2");
    second.ord = 2;
    let mut units = [first, second];
    assert!(a::bom::transient(&units));
    units[1].id = format!("{JOB}:report");
    assert!(!a::bom::transient(&units));
    units[1].id = format!("{JOB}:answer-2");
    units[0].gate = crate::workflow::GateSpec::Auto;
    assert!(!a::bom::transient(&units));
}

#[test]
fn gate_choice_delivery_needs_its_unspent_opening_and_same_tree() {
    let wt = crate::worktree_guard::tests::creator_worktree("gate-choice-tree");
    let repo = wt.parent().unwrap().join("repo");
    let mut db = open_store(Some(":memory:")).unwrap();
    let registered = crate::repo::register_repo(
        &mut db,
        crate::repo::RepoSpec {
            name: "gate-choice".into(),
            root_path: repo.to_string_lossy().into_owned(),
            registered_at: 0,
            git_url: None,
            repo_key: None,
        },
    )
    .unwrap();
    let mut job = session(JOB);
    job.unit_ix = 1;
    job.workdir = Some(wt.to_string_lossy().into_owned());
    job.repo_ref = Some(registered.id);
    let seen = crate::worktree_guard::delivery_snapshot_readonly(&wt, &repo).unwrap();
    let decision = a::DeliveryDecision {
        ord: 2,
        opening: 7,
        tree: seen.tree,
        head: Some(seen.head),
        approved: false,
    };
    let mut spent = decision.clone();
    spent.approved = true;
    let mut other = decision.clone();
    other.opening = 6;
    let mut legacy = decision.clone();
    legacy.head = None;
    for previous in [
        None,
        Some(spent),
        Some(other),
        Some(legacy),
        Some(decision.clone()),
    ] {
        let expected = previous.as_ref() == Some(&decision);
        job.assurance.delivery_decision = previous;
        seed(&mut db, &job, &[writer(), deliver()], "deliver");
        let card = choices(&db);
        assert_eq!(
            action(&card, "approve").map(|a| a.note),
            expected.then_some(NoteRule::None)
        );
        assert!(action(&card, "amend_intent").is_none());
    }
    assert!(action(&choices(&db), "approve").is_some());
    let original = std::fs::read(wt.join("src/a.ts")).unwrap();
    std::fs::write(wt.join("src/a.ts"), "changed after the gate opened\n").unwrap();
    assert!(action(&choices(&db), "approve").is_none());
    std::fs::write(wt.join("src/a.ts"), original).unwrap();
    assert!(action(&choices(&db), "approve").is_some());

    // A local empty commit changes the history under the pending work
    // while leaving the worktree's proposed contents byte-identical.
    crate::worktree_guard::git(
        &wt,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--allow-empty",
            "-qm",
            "advance",
        ],
        &[],
    )
    .unwrap();
    let moved = crate::worktree_guard::delivery_snapshot_readonly(&wt, &repo).unwrap();
    assert_eq!(decision.tree, moved.tree);
    assert_ne!(decision.head.as_deref(), Some(moved.head.as_str()));
    assert!(action(&choices(&db), "approve").is_none());
    std::fs::remove_dir_all(wt.parent().unwrap()).unwrap();
}

// Persist the launch records. A synthetic retry must not depend on a machine's registry.
fn launch_seats(job: &mut AgentSession, names: &[&str]) {
    job.clis = names.iter().map(|k| k.to_string()).collect();
    let seats = wicked_council::registry::builtin();
    let roster = names
        .iter()
        .map(|key| {
            let seat = seats.iter().find(|s| s.key == *key).unwrap();
            serde_json::to_value(seat).unwrap()
        })
        .collect();
    job.team_plan.get_or_insert_with(Default::default).roster = roster;
}

#[test]
fn gate_choice_only_required_reviewers_lose_the_grant() {
    let mut db = open_store(Some(":memory:")).unwrap();
    let project = crate::project::create_project(&mut db, "also holds the repo", None, 1).unwrap();
    crate::project::attach_member(
        &mut db,
        crate::project::MemberSpec {
            project_id: project.id.clone(),
            member_kind: "crew.repo".into(),
            member_ref: "repo".into(),
            meta: None,
            attached_by: "test".into(),
        },
        2,
    )
    .unwrap();
    review_policy::set(&mut db, Some(&project.id), true, 0, "admin").unwrap();
    let mut job = session(JOB);
    job.repo_ref = Some("repo".into());
    launch_seats(&mut job, &["claude", "codex"]);
    job.assurance.stand_in_aware = true;
    let mut unit = writer();
    unit.status = UnitStatus::Rejected;
    unit.last_attempt = None;
    unit.denial = Some(UnitDenial::new(
        stand_in_gate::DENIAL_SOURCE_STAND_IN_NEEDED,
        "a seat",
    ));
    let mut next = WorkUnit::pending("choices:review", JOB, 2, "review");
    next.role = PhaseRole::Evaluator;
    next.stage = StageKind::Review;
    for (role, allowed) in [
        (Role::Evaluator, false),
        (Role::PartyExcluded, false),
        (Role::QeReviewer, false),
        (Role::Judge, true),
    ] {
        job.assurance.pending_stand_in = Some(a::PendingStandIn {
            role,
            ord: 2,
            attempt: 0,
            subject: None,
            evidence: None,
            reason: crate::standin::Reason::OnlyOneHelper {
                cli: "claude".into(),
            },
        });
        seed(&mut db, &job, &[unit.clone(), next.clone()], "escalation");
        let card = choices(&db);
        assert_eq!(
            action(&card, crate::workflow::USE_STAND_INS_ACTION).is_some(),
            allowed
        );
        assert_eq!(action(&card, "approve").unwrap().intent, "retry");
        let mut effective = job.clone();
        review_policy::refresh(&db, &mut effective).unwrap();
        assert_eq!(
            effective.assurance.review_minimum,
            ReviewMinimum::OtherAgent
        );
        for scope in [SCOPE_JOB, SCOPE_ALWAYS] {
            assert_eq!(
                stand_in_gate::refuse_use_stand_ins(
                    &effective,
                    Some(&unit),
                    scope,
                    Some("operator")
                )
                .is_ok(),
                allowed
            );
        }
    }
}

#[test]
fn gate_choice_unavailable_qe_differs_from_a_missing_judge_after_work() {
    let mut db = open_store(Some(":memory:")).unwrap();
    let mut job = session(JOB);
    job.assurance = a::RunAssurance::new(Some(&[a::QE_ACCEPTANCE.into()]), false);
    job.assurance.stand_in_aware = true;
    job.assurance.review_minimum = ReviewMinimum::OtherAgent;
    let mut unit = writer();
    unit.status = UnitStatus::Rejected;
    unit.denial = Some(UnitDenial::new(
        stand_in_gate::DENIAL_SOURCE_STAND_IN_NEEDED,
        "a seat",
    ));
    seed(&mut db, &job, std::slice::from_ref(&unit), "escalation");
    let judge = choices(&db);
    assert!(action(&judge, crate::workflow::USE_STAND_INS_ACTION).is_some());
    assert!(action(&judge, "approve").is_some());

    unit.repo_checks_floor = true;
    unit.qe_ledger_root = Some("synthetic".into());
    unit.qe_acceptance = job.assurance.qe.clone();
    unit.qe_review = Some(
        serde_json::from_value(serde_json::json!({
            "outcome": "unavailable", "reason": "no reviewer"
        }))
        .unwrap(),
    );
    assert!(stand_in_gate::qe_reviewer_held(&unit));
    seed(&mut db, &job, std::slice::from_ref(&unit), "escalation");
    let qe = choices(&db);
    assert!(action(&qe, crate::workflow::USE_STAND_INS_ACTION).is_none());
    assert!(action(&qe, "approve").is_some());
}
