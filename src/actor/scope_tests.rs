//! Seam X1 (DES-TEAMING-002 §8.2, §8.4, rev 13) through the REAL engine: a preset launch declares
//! no `touch`, so its first unit is the PA's read-only `pa-scope` step; the plan is scored from the
//! PA's answer (`SCOPE` on a repo, `RISK` with none) and decided as the run's initial plan at that
//! step's boundary, before any creator step dispatches. Every team fact is read off a real bus db
//! and waited for (`settled`): the plan facts are fire-and-forget, so they may land after the
//! pause or dispatch that follows them.
//!
//! Expected values are fixed literals from §8.5's table, never re-derived from the code under
//! test. The worker answers by unit (`<run>:scope`, …) and holds anything it is not scripted for.

use super::*;

/// A preset's steps, written through the engine's own preset API.
fn put(e: &Engine, name: &str, steps: Value) {
    e.core
        .put_preset(crate::preset::PresetSpec {
            name: name.into(),
            project_id: None,
            steps: serde_json::from_value(steps).expect("preset steps"),
            created_by: "api".into(),
        })
        .expect("put_preset");
}

/// Launch the preset `workflow` (no plan, so no `touch`) on `repo_ref`, on seats `a` (the PA), `b`.
fn launch_preset(e: &Engine, run: &str, workflow: &str, repo_ref: Option<&str>, hc: HumanConfirm) {
    launch_preset_with_qe(e, run, workflow, repo_ref, hc, Default::default());
}

fn launch_preset_with_qe(
    e: &Engine,
    run: &str,
    workflow: &str,
    repo_ref: Option<&str>,
    hc: HumanConfirm,
    qe_acceptance: crate::assurance::QeOverride,
) {
    e.core
        .launch_run(LaunchSpec {
            scope: None,
            base_ref: None,
            project_id: None,
            problem: "x1 preset launch".into(),
            clis: vec![cli("a"), cli("b")],
            entity_mode: crate::EntityMode::Shared,
            session_id: run.into(),
            human_confirm: hc,
            auto_deliver: false,
            repo_ref: repo_ref.map(str::to_string),
            workflow: Some(workflow.into()),
            extra_write_roots: Vec::new(),
            extra_read_roots: Vec::new(),
            optional_read_roots: Vec::new(),
            project_graph: None,
            plan: None,
            deliver_step: None,
            exclude_seats: Vec::new(),
            evidence_root: None,
            primary: Some("a".into()), // (ASK-K1a) the tests read the PA as `a`,
            reduced_assurance: false,
            helper_gate_seats: Vec::new(),
            rigor_profile: None,
            stand_in: Default::default(),
            power: false,
            voice: None,
            deliverables: Vec::new(),
            qe_acceptance,
        })
        .expect("launch");
}

/// A worker that answers per unit (by the phase id after `<run>:`) and holds the rest.
fn by_unit(script: impl Fn(&str) -> Option<Turn> + Send + Sync + 'static) -> Arc<Worker> {
    Worker::scripted(move |i, _| {
        let phase = i.unit.id.rsplit(':').next().unwrap_or("").to_string();
        script(&phase).unwrap_or_else(hold)
    })
}

/// Register the fixture repo (`git_repo`), returning its id and HEAD (the run's base commit).
fn repo(e: &Engine, name: &str) -> (String, String) {
    let (path, head) = git_repo(&e.rig.dir);
    let entry = e
        .core
        .register_repo(crate::RepoSpec {
            name: name.into(),
            root_path: path.to_string_lossy().into_owned(),
            registered_at: 0,
            git_url: None,
            repo_key: None,
        })
        .unwrap();
    (entry.id, head)
}

/// Index a graph for the registered repo at `head` where `src/auth/login.rs` is imported by forty
/// files and reached by no test (§8.2's blast radius: reach 60 for 21-100 dependents, test gap
/// +20 → 80, the 70-100 band).
fn index_auth_graph(e: &Engine, repo_id: &str, head: &str) {
    use wicked_apps_core::{
        Descriptor, Edge, EdgeKind, GraphWrite, Language, Location, Node, NodeKind, ResolutionTier,
        Span, Symbol,
    };
    let sym = |n: &str| Symbol::global("test", None, vec![Descriptor::method(n, None)]).id();
    let node = |n: &str, file: &str| {
        Node::new(
            sym(n),
            NodeKind::File,
            n,
            Language::new("rust"),
            Location::new(
                file,
                Span {
                    start_byte: 0,
                    end_byte: 0,
                    start_line: 1,
                    start_col: 0,
                    end_line: 200,
                    end_col: 0,
                },
            ),
        )
    };
    let graph_key = e
        .core
        .list_repos()
        .unwrap()
        .into_iter()
        .find(|r| r.id == repo_id)
        .expect("the repo")
        .graph_key;
    let db = e.rig.dir.join("core.db");
    let root = crate::code_graph::repo_graph_root_for_store(db.to_str().unwrap()).unwrap();
    let graph_db = crate::code_graph::repo_graph_db_at(&root, &graph_key);
    std::fs::create_dir_all(graph_db.parent().unwrap()).unwrap();
    let mut nodes = vec![node("login_file", "src/auth/login.rs")];
    let mut edges = Vec::new();
    for i in 0..40u32 {
        let importer = format!("importer{i}");
        nodes.push(node(&importer, &format!("src/user{i}.rs")));
        edges.push(Edge::new(
            sym(&importer),
            sym("login_file"),
            EdgeKind::Imports,
            ResolutionTier::Parsed,
            "fixture",
        ));
    }
    let mut g = wicked_apps_core::open_store(Some(graph_db.to_str().unwrap())).unwrap();
    g.begin_batch().unwrap();
    g.upsert_nodes(&nodes).unwrap();
    g.upsert_edges(&edges).unwrap();
    g.commit_batch().unwrap();
    g.set_repo_info(&wicked_estate_core::RepoInfo {
        commit: Some(head.to_string()),
        ..Default::default()
    })
    .unwrap();
}

fn catalogs(steps: &Value) -> Vec<String> {
    steps
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["catalog"].as_str().unwrap().to_string())
        .collect()
}

/// The run's `gate.opened{kind:"plan_approval"}`, once it is on the bus (it is fire-and-forget, and
/// the scope step's own `unit_review` gate facts ride the same type).
fn plan_gate_opened(e: &Engine, run: &str) -> Value {
    wait_for(&format!("{run}'s plan_approval gate.opened"), || {
        payloads(e, run, tev::GATE_OPENED)
            .iter()
            .any(|p| p["kind"] == "plan_approval")
    });
    payloads(e, run, tev::GATE_OPENED)
        .into_iter()
        .find(|p| p["kind"] == "plan_approval")
        .unwrap()
}

/// The run's plan_approval pauses.
fn plan_pauses(e: &mut Engine, run: &str) -> Vec<u32> {
    e.awaiting(run)
        .into_iter()
        .filter(|(_, k)| k == crate::plan_gate::GATE_KIND)
        .map(|(o, _)| o)
        .collect()
}

/// A low-risk plan is accepted while it still needs a reviewer. The choice of helper
/// must leave both the team acknowledgement and the writer's own consent intact.
#[test]
fn a_post_scope_stand_in_grant_waits_for_plan_accepted_and_separate_step_consent() {
    let run = "scope-choice";
    let w = by_unit(|phase| {
        (phase == "pa-scope").then(|| {
            turn(
                &pa_output(r#"RISK {"score":0,"reasons":["internal draft"]}"#),
                None,
            )
        })
    });
    let mut e = engine("scope-choice", w.clone());
    // Release a held worker even on the regression path where it dispatched too soon.
    struct Release(Arc<Worker>);
    impl Drop for Release {
        fn drop(&mut self) {
            release_all(&self.0);
        }
    }
    let _release = Release(w.clone());
    put(
        &e,
        "choice-doc",
        json!([{"catalog":"produce","id":"draft","gate":"consent_before"}]),
    );
    e.core
        .launch_run(LaunchSpec {
            scope: None,
            base_ref: None,
            project_id: None,
            problem: "x1 preset launch".into(),
            clis: vec![cli("a")],
            entity_mode: crate::EntityMode::Shared,
            session_id: run.into(),
            human_confirm: HumanConfirm::None,
            auto_deliver: false,
            repo_ref: None,
            workflow: Some("choice-doc".into()),
            extra_write_roots: Vec::new(),
            extra_read_roots: Vec::new(),
            optional_read_roots: Vec::new(),
            project_graph: None,
            plan: None,
            deliver_step: None,
            exclude_seats: Vec::new(),
            evidence_root: None,
            primary: Some("a".into()),
            reduced_assurance: false,
            helper_gate_seats: Vec::new(),
            rigor_profile: None,
            stand_in: crate::standin::LaunchStandIn {
                aware: true,
                ..Default::default()
            },
            power: false,
            voice: None,
            deliverables: Vec::new(),
            qe_acceptance: Default::default(),
        })
        .expect("launch");
    e.wait_awaiting(run, "escalation", 1);
    let before = view(&e, run);
    let plan = before.session.team_plan.as_ref().unwrap();
    assert_eq!(plan.accepted_rev, 2);
    assert!(plan.pending.is_none());
    assert_eq!(before.units[0].status, crate::domain::UnitStatus::Done);
    assert_eq!(
        before.units[1].gate,
        crate::workflow::GateSpec::ConsentBefore
    );
    assert!(before.units[1].last_attempt.is_none());
    assert_eq!(
        before.units[1].denial.as_ref().unwrap().source,
        "stand_in_needed"
    );
    assert_eq!(w.calls(), [(1, 0, format!("{run}:pa-scope"))]);
    let first = e.core.gate_actions(run).unwrap().unwrap();
    let first_seq = first.gate_seq.unwrap();
    assert_eq!(first.ord, 2);
    assert!(first.actions.iter().any(|a| a.action == "use_stand_ins"));
    e.core
        .grant_stand_ins(run, "job", Some("operator".into()), first_seq, Some(2))
        .unwrap();

    // An early dispatch fails immediately rather than waiting for a consent gate it skipped.
    wait_for("the writer's own consent", || {
        w.calls().len() > 1 || e.awaiting(run).len() > 1
    });
    assert_eq!(
        w.calls().len(),
        1,
        "reviewer consent did not release the writer"
    );
    let held = view(&e, run);
    assert_eq!(held.session.team.as_ref().unwrap().plan_rev, Some(2));
    let accepted = payloads(&e, run, tev::PLAN_ACCEPTED);
    assert_eq!(accepted.len(), 2);
    assert_eq!(accepted[1]["plan_rev"], 2);
    assert_eq!(accepted[1]["by"], "engine");
    assert!(held.session.assurance.pending_stand_in.is_none());
    assert_eq!(
        held.session.assurance.stand_in.as_ref().unwrap().by,
        "operator"
    );
    assert!(held.units[1].last_attempt.is_none());
    let consent = e.core.gate_actions(run).unwrap().unwrap();
    assert_eq!(consent.ord, 2);
    assert_eq!(consent.gate_kind, "consent");
    let current = consent.gate_seq.unwrap();
    assert_ne!(first_seq, current);
    assert!(!consent.actions.iter().any(|a| a.action == "use_stand_ins"));
    e.core
        .grant_stand_ins(run, "job", Some("operator".into()), current, Some(2))
        .expect_err("a choice about the reviewer cannot answer the writer's gate");
    e.core
        .confirm_gate_expecting(
            run,
            approve(),
            Some("operator".into()),
            Some(crate::workflow::GateExpect {
                ord: Some(2),
                plan_rev: None,
                gate_seq: Some(current),
            }),
        )
        .expect("the separate approval releases the writer");
    wait_for("the first writer dispatch", || w.calls().len() >= 2);
    assert_eq!(
        w.calls(),
        [
            (1, 0, format!("{run}:pa-scope")),
            (2, 0, format!("{run}:draft"))
        ]
    );
    assert_eq!(payloads(&e, run, tev::PLAN_ACCEPTED), accepted);
}

/// (X1 a) The default `feature` preset in AUTO mode on a repo: the PA's scope step runs first
/// (read-only `understand`, on the PA seat, with the `SCOPE` grammar in its instructions); it
/// declares a small docs-only scope, which scores 0 (docs have no symbols) — the light 0-19
/// floor, not high risk — so the plan is accepted by the engine with NO plan_approval pause and
/// the next unit dispatches. Rev 1 was the scope step alone.
#[test]
fn x1_a_a_small_docs_only_scope_in_auto_mode_proceeds_on_the_light_floor() {
    let w = by_unit(|phase| {
        (phase == "pa-scope").then(|| {
            turn(
                &pa_output("SCOPE {\"touch\":[\"docs/guide.md\",\"README.md\"]}"),
                None,
            )
        })
    });
    let mut e = engine("x1a", w.clone());
    let (repo_id, _) = repo(&e, "x1a");
    launch_preset(&e, "xa", "feature", Some(&repo_id), HumanConfirm::None);
    wait_for("the unit after the scope step to dispatch", || {
        e.worker.calls().len() >= 2
    });
    let calls = e.worker.calls();
    assert_eq!(calls[0].2, "xa:pa-scope", "the PA's scope step runs first");
    assert_eq!(calls[1].2, "xa:clarify", "then the preset's first step");
    let v = view(&e, "xa");
    let scope = &v.units[0];
    assert_eq!(scope.assigned_cli.as_deref(), Some("a"), "on the PA seat");
    assert_eq!(scope.stage, crate::domain::StageKind::Recon, "read-only");
    // Rev 1 (the scope step alone, by the engine), then rev 2 (the scoped plan, by the engine).
    let accepted = settled(&e, "xa", tev::PLAN_ACCEPTED, 2);
    assert_eq!(catalogs(&accepted[0]["steps"]), ["understand"]);
    assert_eq!(
        (accepted[0]["plan_rev"].clone(), accepted[0]["by"].clone()),
        (json!(1), json!("engine"))
    );
    let a = &accepted[1];
    assert_eq!(
        (a["plan_rev"].clone(), a["by"].clone(), a["band"].clone()),
        (json!(2), json!("engine"), json!("0-19"))
    );
    assert_eq!(a["high_risk"], false);
    assert_eq!(a["mode"], "auto");
    assert_eq!(
        step_ids(&a["steps"]),
        [
            "pa-scope",
            "clarify",
            "design",
            "build",
            "adversarial-review",
            "test",
            "review"
        ],
        "the 0-19 floor adds nothing to a plan that builds"
    );
    // The PA proposed it (from its understand turn), with the touch set it declared; scored 0.
    let proposed = settled(&e, "xa", tev::PLAN_PROPOSED, 1);
    assert_eq!(proposed[0]["by"], "a");
    assert_eq!(proposed[0]["kind"], "initial");
    assert_eq!(proposed[0]["preset"], "feature");
    assert_eq!(proposed[0]["touch"], json!(["docs/guide.md", "README.md"]));
    let scored = settled(&e, "xa", tev::PATH_SCORED, 1);
    assert_eq!(scored[0]["basis"], "intent");
    assert_eq!(scored[0]["score"], 0);
    assert_eq!(
        scored[0]["score_source"],
        tev::score_source_intent(proposed[0]["proposal_id"].as_str().unwrap())
    );
    assert!(
        plan_pauses(&mut e, "xa").is_empty(),
        "no plan_approval pause"
    );
    let tp = view(&e, "xa").session.team_plan.expect("plan state");
    assert!(tp.scope.is_none(), "the hold is taken");
    assert_eq!((tp.accepted_rev, tp.max_score), (2, 0));
    release_all(&w);
}

/// (core#649 option A) A repo-bound preset whose creator step writes nothing (capture-learnings'
/// shape: proposals to the estate store, no file) in AUTO mode: the PA answers
/// `SCOPE {"touch":[]}`, which scores 0 as touching nothing, so the plan is accepted with NO
/// plan_approval pause and the next unit dispatches. The same empty answer on a preset whose
/// creator may write files is no answer: it fails closed at 100 and pauses.
#[test]
fn core649_an_empty_scope_on_a_writes_nothing_preset_proceeds_in_auto_mode() {
    let w = by_unit(|phase| {
        (phase == "pa-scope").then(|| turn(&pa_output("SCOPE {\"touch\":[]}"), None))
    });
    let mut e = engine("c649a", w.clone());
    let (repo_id, _) = repo(&e, "c649a");
    put(
        &e,
        "c649-nothing",
        json!([
            {"catalog": "understand", "id": "churn"},
            {"catalog": "produce", "id": "capture", "writes_nothing": true}
        ]),
    );
    put(
        &e,
        "c649-writes",
        json!([
            {"catalog": "understand", "id": "churn"},
            {"catalog": "produce", "id": "capture"}
        ]),
    );
    launch_preset(&e, "wn", "c649-nothing", Some(&repo_id), HumanConfirm::None);
    wait_for("the unit after the scope step to dispatch", || {
        e.worker.calls().len() >= 2
    });
    let calls = e.worker.calls();
    assert_eq!(calls[0].2, "wn:pa-scope");
    assert_eq!(calls[1].2, "wn:churn", "the preset's first step, unpaused");
    let scored = settled(&e, "wn", tev::PATH_SCORED, 1);
    assert_eq!(scored[0]["score"], 0);
    assert_eq!(scored[0]["reasons"][0], crate::plan_gate::SCOPED_NOTHING);
    let accepted = settled(&e, "wn", tev::PLAN_ACCEPTED, 2);
    assert_eq!(accepted[1]["band"], "0-19");
    assert_eq!(accepted[1]["high_risk"], false);
    assert!(
        plan_pauses(&mut e, "wn").is_empty(),
        "no plan_approval pause"
    );

    launch_preset(&e, "ww", "c649-writes", Some(&repo_id), HumanConfirm::None);
    e.wait_awaiting("ww", crate::plan_gate::GATE_KIND, 1);
    let scored = settled(&e, "ww", tev::PATH_SCORED, 1);
    assert_eq!(scored[0]["score"], 100);
    assert_eq!(
        scored[0]["reasons"][0],
        crate::plan_gate::PA_DECLARED_NO_SCOPE
    );
    release_all(&w);
}

/// core#635: the scope step's id is RESERVED. A plan the PA scopes whose author named a step
/// `pa-scope` is refused AT LAUNCH — as the preview already refuses it — never dispatched as the
/// PA's scope step and failed afterwards, when the boundary appends the authored steps beside it.
/// Both launch spellings through `Core::launch_run`: a user plan and a saved preset. (This path
/// already refused it through its authored-def check; the campaign path below did not.)
#[test]
fn a_scoped_launch_refuses_an_authored_step_named_pa_scope() {
    let w = by_unit(|_| None);
    let e = engine("x635", w.clone());
    let spec = |run: &str, workflow: Option<&str>, plan: Option<PlanSteps>| LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "core#635".into(),
        clis: vec![cli("a"), cli("b")],
        entity_mode: crate::EntityMode::Shared,
        session_id: run.into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        workflow: workflow.map(str::to_string),
        extra_write_roots: Vec::new(),
        extra_read_roots: Vec::new(),
        optional_read_roots: Vec::new(),
        project_graph: None,
        plan,
        deliver_step: None,
        exclude_seats: Vec::new(),
        evidence_root: None,
        primary: Some("a".into()), // (ASK-K1a) the tests read the PA as `a`,
        reduced_assurance: false,
        helper_gate_seats: Vec::new(),
        rigor_profile: None,
        stand_in: Default::default(),
        power: false,
        voice: None,
        deliverables: Vec::new(),
        qe_acceptance: Default::default(),
    };
    let authored = json!([{"catalog": "produce", "id": "pa-scope"}]);
    let err = e
        .core
        .launch_run(spec(
            "x635p",
            None,
            Some(plan(json!({ "steps": authored.clone() }))),
        ))
        .expect_err("a user plan with an authored `pa-scope` step is refused at launch");
    assert!(err.to_string().contains("pa-scope"), "{err}");
    put(&e, "x635-preset", authored);
    let err = e
        .core
        .launch_run(spec("x635s", Some("x635-preset"), None))
        .expect_err("a preset with an authored `pa-scope` step is refused at launch");
    assert!(err.to_string().contains("pa-scope"), "{err}");
    std::thread::sleep(Duration::from_millis(300));
    assert!(e.worker.calls().is_empty(), "{:?}", e.worker.calls());
    release_all(&w);
}

/// core#635, the path that reproduced it: a campaign node launches through `launch_run_inner`,
/// which runs `team_plan_at_launch` with no authored-def check, so the scope rev registered and
/// the authored `pa-scope` step collided only at the scope step's boundary. The reserved id is now
/// refused where the scope rev is built, before anything registers or persists.
#[test]
fn the_campaign_launch_path_refuses_an_authored_pa_scope_step() {
    let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
    let registry = crate::workflow::WorkflowRegistry::legacy_fixtures();
    let spec = LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "core#635".into(),
        clis: vec![cli("a"), cli("b")],
        entity_mode: crate::EntityMode::Shared,
        session_id: "x635c".into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        workflow: None,
        extra_write_roots: Vec::new(),
        extra_read_roots: Vec::new(),
        optional_read_roots: Vec::new(),
        project_graph: None,
        plan: Some(plan(json!({"steps": [
            {"catalog": "understand", "id": "pa-scope"},
            {"catalog": "produce", "id": "draft"}
        ]}))),
        deliver_step: None,
        exclude_seats: Vec::new(),
        evidence_root: None,
        primary: Some("a".into()), // (ASK-K1a) the tests read the PA as `a`,
        reduced_assurance: false,
        helper_gate_seats: Vec::new(),
        rigor_profile: None,
        stand_in: Default::default(),
        power: false,
        voice: None,
        deliverables: Vec::new(),
        qe_acceptance: Default::default(),
    };
    let Err(err) =
        crate::actor::team_plan_at_launch(&mut store, &registry, &spec, None, None, false)
    else {
        panic!("an authored `pa-scope` step is refused when the scope rev is built");
    };
    assert!(err.to_string().contains("pa-scope"), "{err}");
    assert!(err.to_string().contains("reserved"), "{err}");
}

/// (X1 b) The PA declares a scope touching an auth module with a high blast radius (forty
/// importers, no test): the same scorer as a declared touch reads the repo's graph — 80, the
/// 70-100 band, high risk — so an AUTO-mode run pauses plan_approval before the first unit after
/// the scope step, reviewing the scope step, with nothing else dispatched.
#[test]
fn x1_b_a_scope_on_a_high_blast_radius_auth_module_pauses_as_high_risk() {
    let _env = crate::code_graph::REPO_GRAPH_ROOT_ENV_LOCK
        .read()
        .unwrap_or_else(|p| p.into_inner());
    let w = by_unit(|phase| {
        (phase == "pa-scope").then(|| {
            turn(
                &pa_output("SCOPE {\"touch\":[\"src/auth/login.rs\"]}"),
                None,
            )
        })
    });
    let mut e = engine("x1b", w.clone());
    let (repo_id, head) = repo(&e, "x1b");
    index_auth_graph(&e, &repo_id, &head);
    launch_preset(&e, "xb", "feature", Some(&repo_id), HumanConfirm::None);
    e.wait_awaiting("xb", crate::plan_gate::GATE_KIND, 1);
    let scored = settled(&e, "xb", tev::PATH_SCORED, 1);
    assert_eq!(scored[0]["score"], 80, "{:?}", scored[0]["reasons"]);
    assert!(
        !scored[0]["signals"].is_null(),
        "the graph was read: {:?}",
        scored[0]["reasons"]
    );
    let gate = plan_gate_opened(&e, "xb");
    assert_eq!(gate["reason"], "high_risk");
    assert_eq!(gate["band"], "70-100");
    assert_eq!(gate["high_risk"], true);
    assert_eq!(gate["ord"], 2);
    assert_eq!(gate["reviewing_ord"], 1);
    assert_eq!(plan_pauses(&mut e, "xb"), [2]);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        e.worker.calls().len(),
        1,
        "only the scope step ran: {:?}",
        e.worker.calls()
    );
    // Only rev 1 (the scope step) is accepted; rev 2 is held.
    assert_eq!(payloads(&e, "xb", tev::PLAN_ACCEPTED).len(), 1);
    let tp = view(&e, "xb").session.team_plan.unwrap();
    assert_eq!(tp.pending.as_ref().map(|p| p.rev), Some(2));
    release_all(&w);
}

/// (X1 c) The PA's answer is missing (no `SCOPE` line): the scope fails CLOSED — 100, the first
/// reason "the PA declared no scope" — and the run pauses plan_approval (high risk) before any
/// creator step, even in auto mode.
#[test]
fn x1_c_a_missing_answer_fails_closed_at_100_and_pauses() {
    let w = by_unit(|phase| {
        (phase == "pa-scope").then(|| turn(&pa_output("I looked around; it is all fine."), None))
    });
    let mut e = engine("x1c", w.clone());
    let (repo_id, _) = repo(&e, "x1c");
    launch_preset(&e, "xc", "feature", Some(&repo_id), HumanConfirm::None);
    e.wait_awaiting("xc", crate::plan_gate::GATE_KIND, 1);
    let scored = settled(&e, "xc", tev::PATH_SCORED, 1);
    assert_eq!(scored[0]["score"], 100);
    assert_eq!(scored[0]["deterministic"], 100);
    assert_eq!(scored[0]["reasons"][0], "the PA declared no scope");
    assert!(scored[0]["signals"].is_null());
    let gate = plan_gate_opened(&e, "xc");
    assert_eq!(
        (gate["reason"].clone(), gate["band"].clone()),
        (json!("high_risk"), json!("70-100"))
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(e.worker.calls().len(), 1, "{:?}", e.worker.calls());
    // Approve: the first unit after the scope step dispatches, once.
    e.core.confirm_gate("xc", approve()).unwrap();
    wait_for("the released unit", || e.worker.calls().len() >= 2);
    assert_eq!(
        e.worker.calls()[1].2,
        "xc:clarify",
        "the unit after the scope step"
    );
    release_all(&w);
}

/// (X4, DES-TEAMING-002 §8.3 / §11.2 capture-learnings, seam M7) A preset step carries its own
/// `skill_ref` (a plan-step field, `SetIfUnset` on an entry with none), and the engine hands it to
/// the worker of THAT step: no def and no launch field is needed to migrate a consumer whose
/// phases name a skill. Launched as capture-learnings is — a creator preset on a repo, so the PA's
/// `pa-scope` step runs first (and carries no skill: it is the engine's step, not the preset's) —
/// and read off what each dispatched unit actually carried to the runner.
#[test]
fn x4_a_preset_steps_skill_ref_reaches_its_dispatched_unit() {
    type Seen = Arc<Mutex<Vec<(String, Option<String>)>>>;
    let seen: Seen = Arc::default();
    let rec = seen.clone();
    let w = Worker::scripted(move |i, _| {
        let phase = i.unit.id.rsplit(':').next().unwrap_or("").to_string();
        rec.lock()
            .unwrap()
            .push((phase.clone(), i.unit.skill_ref.clone()));
        match phase.as_str() {
            "pa-scope" => turn(&pa_output("SCOPE {\"touch\":[\"README.md\"]}"), None),
            _ => turn(&pa_output("learned"), None),
        }
    });
    let e = engine("x4", w.clone());
    let (repo_id, _) = repo(&e, "x4");
    let skill = "wicked-garden-repo-learn";
    put(
        &e,
        "x4-capture-learnings",
        json!([
            {"catalog": "understand", "id": "churn", "skill_ref": skill},
            {"catalog": "understand", "id": "hotspots", "skill_ref": skill,
             "depends_on": ["churn"]},
            {"catalog": "produce", "id": "capture", "skill_ref": skill,
             "depends_on": ["hotspots"]}
        ]),
    );
    launch_preset(
        &e,
        "x4r",
        "x4-capture-learnings",
        Some(&repo_id),
        HumanConfirm::None,
    );
    wait_for("the preset's three steps to dispatch", || {
        seen.lock().unwrap().len() >= 4
    });
    let got = seen.lock().unwrap().clone();
    let want = |p: &str, s: Option<&str>| (p.to_string(), s.map(str::to_string));
    assert_eq!(
        got[..4],
        [
            want("pa-scope", None),
            want("churn", Some(skill)),
            want("hotspots", Some(skill)),
            want("capture", Some(skill)),
        ]
    );
    // The persisted units carry it too (studio and a restart read the node, not the runner).
    let v = view(&e, "x4r");
    for id in ["churn", "hotspots", "capture"] {
        let u = v
            .units
            .iter()
            .find(|u| u.id == format!("x4r:{id}"))
            .unwrap();
        assert_eq!(u.skill_ref.as_deref(), Some(skill), "{id}");
    }
    release_all(&w);
}

/// (X1 d) A preset with NO repo: the PA rates the content and audience; a client-facing RFP answer
/// rated 45 lands in 40-69 (raised from the lowest-band baseline 0 through the model part — no
/// graph) and proceeds in auto mode (not high risk). A later, LOWER rating from the PA changes
/// nothing: only the scope step's answer is read, and the floor only ratchets up.
#[test]
fn x1_d_a_repo_less_client_facing_rating_raises_the_band_and_cannot_be_lowered() {
    let w = by_unit(|phase| {
        match phase {
        "pa-scope" => Some(turn(
            &pa_output(
                "RISK {\"score\":45,\"reasons\":[\"client-facing: an RFP answer sent to the customer\"]}",
            ),
            None,
        )),
        "test_plan" => Some(turn(
            &pa_output("RISK {\"score\":0,\"reasons\":[\"on reflection it is trivial\"]}"),
            None,
        )),
        _ => None,
    }
    });
    let mut e = engine("x1d", w.clone());
    put(
        &e,
        "rfp-answer",
        json!([{"catalog": "produce", "id": "draft"}, {"catalog": "critique", "id": "check"}]),
    );
    launch_preset(&e, "xd", "rfp-answer", None, HumanConfirm::None);
    wait_for("the unit after test_plan to dispatch", || {
        e.worker.calls().len() >= 3
    });
    let calls: Vec<String> = e.worker.calls().into_iter().map(|c| c.2).collect();
    assert_eq!(calls, ["xd:pa-scope", "xd:test_plan", "xd:design"]);
    let scored = settled(&e, "xd", tev::PATH_SCORED, 1);
    assert_eq!(scored[0]["deterministic"], 0, "the lowest-band baseline");
    assert_eq!(scored[0]["model"]["add"], 45, "the PA's rating only adds");
    assert_eq!(scored[0]["score"], 45);
    assert!(scored[0]["signals"].is_null(), "no graph is involved");
    let accepted = settled(&e, "xd", tev::PLAN_ACCEPTED, 2);
    let a = &accepted[1];
    assert_eq!(
        (a["band"].clone(), a["high_risk"].clone(), a["by"].clone()),
        (json!("40-69"), json!(false), json!("engine"))
    );
    assert_eq!(
        catalogs(&a["steps"]),
        ["understand", "test_plan", "design", "produce", "critique"],
        "the 40-69 floor on a non-code run"
    );
    assert!(plan_pauses(&mut e, "xd").is_empty());
    // The later, lower RISK line lowered nothing and published nothing.
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(payloads(&e, "xd", tev::PATH_SCORED).len(), 1);
    assert!(payloads(&e, "xd", tev::PLAN_REVISED).is_empty());
    let tp = view(&e, "xd").session.team_plan.unwrap();
    assert_eq!(tp.max_score, 45);
    assert_eq!(tp.accepted.as_ref().unwrap().band, "40-69");
    release_all(&w);
}

#[test]
fn a_short_governed_risk_answer_still_opens_the_high_risk_plan_gate() {
    let w = Worker::scripted(|input, _| {
        if !input.unit.id.ends_with(":pa-scope") {
            return turn("The test must pause before this step.", None);
        }
        use std::io::Write;
        let log = crate::gate_hook::decisions_path_for_input(input);
        let phase = crate::scope::unit_phase(input.unit.ord);
        crate::gate_hook::write_armed_marker_for(
            &log,
            &phase,
            Some(crate::gate_hook::CARRIER_WRAPPED_CLI),
        )
        .unwrap();
        let mut hook = std::fs::OpenOptions::new().append(true).open(log).unwrap();
        writeln!(hook, "{}", json!({"_wicked_hook_fired": phase})).unwrap();
        Turn {
            governed: true,
            ..turn(
                r#"RISK {"score":80,"reasons":["Requires a human decision"]}"#,
                None,
            )
        }
    });
    let mut e = engine("short-governed-scope", w);
    let run = format!("short-risk-{}", std::process::id());
    put(
        &e,
        "short-governed-draft",
        json!([{"catalog": "produce", "id": "draft"}]),
    );
    launch_preset(&e, &run, "short-governed-draft", None, HumanConfirm::None);
    e.wait_awaiting(&run, crate::plan_gate::GATE_KIND, 1);
    let gate = plan_gate_opened(&e, &run);
    assert_eq!(gate["reason"], "high_risk");
    assert_eq!(gate["ord"], 2);
    let scored = settled(&e, &run, tev::PATH_SCORED, 1);
    assert_eq!(scored[0]["score"], 80);
    assert_eq!(e.worker.calls().len(), 1, "only the scope step ran");
}

/// (X1 e) T4's diff re-score still ratchets after a small declared scope: the PA declares a
/// docs-only scope (0-19, accepted with no pause), then the creator's settled diff touches `src/`
/// (a behavioural diff with no graph fails closed at 100) — `path.scored{basis:"diff"}`, then
/// `plan.revised{floor_raised}` 0-19 → 70-100, and a plan_approval pause (into high risk) before
/// the next unit.
#[test]
fn x1_e_the_diff_rescore_still_ratchets_after_a_small_declared_scope() {
    let w = by_unit(|phase| match phase {
        "pa-scope" => Some(turn(&pa_output("SCOPE {\"touch\":[\"README.md\"]}"), None)),
        "draft" => Some(turn(&pa_output("drafted"), Some(&["src/lib.rs"]))),
        _ => None,
    });
    let mut e = engine("x1e", w.clone());
    let (repo_id, _) = repo(&e, "x1e");
    put(
        &e,
        "docs-refresh",
        json!([{"catalog": "produce", "id": "draft"}, {"catalog": "critique", "id": "check"}]),
    );
    launch_preset(&e, "xe", "docs-refresh", Some(&repo_id), HumanConfirm::None);
    e.wait_awaiting("xe", crate::plan_gate::GATE_KIND, 1);
    let accepted = settled(&e, "xe", tev::PLAN_ACCEPTED, 2);
    assert_eq!(
        accepted[1]["band"], "0-19",
        "the small scope was accepted light"
    );
    let revised = settled(&e, "xe", tev::PLAN_REVISED, 1);
    assert_eq!(revised[0]["reason"], "floor_raised");
    assert_eq!(revised[0]["from_band"], "0-19");
    assert_eq!(revised[0]["to_band"], "70-100");
    assert_eq!(revised[0]["plan_rev"], 3);
    let diff = settled(&e, "xe", tev::PATH_SCORED, 2)
        .into_iter()
        .find(|p| p["basis"] == "diff")
        .expect("path.scored{basis:diff}");
    assert_eq!(diff["score"], 100);
    let gate = plan_gate_opened(&e, "xe");
    assert_eq!(gate["reason"], "into_high_risk");
    let calls: Vec<String> = e.worker.calls().into_iter().map(|c| c.2).collect();
    assert_eq!(calls, ["xe:pa-scope", "xe:draft"]);
    let tp = view(&e, "xe").session.team_plan.unwrap();
    assert_eq!(tp.max_score, 100, "the ratchet");
    release_all(&w);
}

/// (X1) A mid-run edit while the PA is still scoping is refused (propose it once the plan is
/// decided, or at its gate), and a manual-mode run pauses ONCE — at the plan gate after the scope
/// step, never before the read-only scope step itself.
#[test]
fn x1_manual_mode_pauses_once_after_the_scope_step_and_edits_wait_for_the_plan() {
    let (w, go) = gated_worker_with(
        pa_output("RISK {\"score\":10,\"reasons\":[\"internal\"]}"),
        None,
    );
    let mut e = engine("x1m", w.clone());
    put(&e, "notes", json!([{"catalog": "produce", "id": "draft"}]));
    launch_preset(&e, "xm", "notes", None, HumanConfirm::Before(1));
    wait_for("the scope step to dispatch", || e.worker.calls().len() == 1);
    assert!(
        e.awaiting("xm").is_empty(),
        "no pause before the scope step"
    );
    let refused = e
        .core
        .propose_plan(
            "xm",
            plan(json!({"steps": [{"catalog": "critique"}]})),
            "req-scoping",
        )
        .unwrap_err();
    assert!(format!("{refused:#}").contains("scoping"), "{refused:#}");
    go.store(true, AtomicOrdering::SeqCst);
    e.wait_awaiting("xm", crate::plan_gate::GATE_KIND, 1);
    let gate = plan_gate_opened(&e, "xm");
    assert_eq!(gate["reason"], "manual_mode");
    assert_eq!(gate["band"], "0-19");
    assert_eq!(e.awaiting("xm").len(), 1, "{:?}", e.awaiting("xm"));
    release_all(&w);
}

// ── core#633 round 2 ─────────────────────────────────────────────────────────────────────────────

/// (round 2, M1) An UN-TEAMED run (no bus: `transport: none`) on a repo gets no diff re-score
/// (the supervisor never measures its diffs), so a declared scope would never be corrected: even a
/// docs-only `SCOPE` fails closed at 100 and pauses plan_approval as high risk.
#[test]
fn x1_r2_m1_an_unteamed_repo_run_fails_its_scope_closed() {
    let w = by_unit(|phase| {
        (phase == "pa-scope")
            .then(|| turn(&pa_output("SCOPE {\"touch\":[\"docs/guide.md\"]}"), None))
    });
    let rig = rig("x1m1");
    let db = rig.dir.join("core.db").to_string_lossy().into_owned();
    let cfg = TeamConfig::new(None, Some(rig.outbox.clone()))
        .with_final_pass_budget(Duration::from_millis(300));
    let core = Core::spawn_with_engine_team(db, Arc::new(StubDispatcher), w.clone(), cfg);
    let mut e = wire(core, w.clone(), rig);
    let (repo_id, _) = repo(&e, "x1m1");
    launch_preset(&e, "xm1", "feature", Some(&repo_id), HumanConfirm::None);
    e.wait_awaiting("xm1", crate::plan_gate::GATE_KIND, 1);
    let s = view(&e, "xm1").session;
    assert!(
        s.team.as_ref().is_some_and(|t| t.is_unteamed()),
        "the run is un-teamed: {:?}",
        s.team
    );
    let tp = s.team_plan.expect("plan state");
    assert_eq!(tp.max_score, 100, "failed closed, not the docs-only 0");
    let held = tp.pending.expect("held for approval");
    assert_eq!((held.reason.as_str(), held.high_risk), ("high_risk", true));
    assert_eq!(e.worker.calls().len(), 1, "only the scope step ran");
    release_all(&w);
}

/// (round 2, L2) Only the PA seat's answer is the scope: the same `SCOPE` output from any other
/// seat holding the scope unit is not recorded (so the boundary fails it closed).
#[test]
fn x1_r2_l2_only_the_pa_seat_answers_the_scope() {
    let w = by_unit(|_| None);
    let e = engine("x1l2", w.clone());
    put(&e, "notes", json!([{"catalog": "produce", "id": "draft"}]));
    launch_preset(&e, "xl2", "notes", None, HumanConfirm::None);
    wait_for("the scope step to dispatch", || e.worker.calls().len() == 1);
    let v = view(&e, "xl2");
    let unit = v.units[0].clone();
    assert_eq!(unit.assigned_cli.as_deref(), Some("a"));
    let output = |attempt| StepOutput {
        run_id: "xl2".into(),
        unit_ix: 0,
        attempt,
        output: pa_output("RISK {\"score\":5,\"reasons\":[\"x\"]}"),
        status: StepStatus::Ok,
        usage: None,
        files: Vec::new(),
        tools: Vec::new(),
        governed: false,
    };
    let mut other = unit.clone();
    other.assigned_cli = Some("b".into());
    let mut s = v.session.clone();
    super::super::record_scope_answer(&mut s, &other, &output(0));
    assert!(
        s.team_plan
            .as_ref()
            .unwrap()
            .scope
            .as_ref()
            .unwrap()
            .answer
            .is_none(),
        "a non-PA seat's answer is not the scope"
    );
    super::super::record_scope_answer(&mut s, &unit, &output(0));
    let a = s
        .team_plan
        .unwrap()
        .scope
        .unwrap()
        .answer
        .expect("the PA's answer");
    assert_eq!(a.by, "a");
    release_all(&w);
}

/// (round 2, M2) A restart between the scope step's fold and its boundary's write (the run
/// persisted with the scope step Done, the cursor past it, and the plan still held) must not
/// finalize the run with only `pa-scope` run: the exec-mode restart re-drive takes it through the
/// boundary (`advance_or_pause`), which decides the plan and puts its units in. (The restarted
/// engine has no team publisher, so the run then waits on its transport — never "completed".)
#[test]
fn x1_r2_m2_a_restart_after_the_scope_fold_decides_the_plan_not_completes_the_run() {
    let w = by_unit(|_| None);
    let e = engine("x1m2", w.clone());
    put(&e, "notes", json!([{"catalog": "produce", "id": "draft"}]));
    launch_preset(&e, "xm2", "notes", None, HumanConfirm::None);
    wait_for("the scope step to dispatch", || e.worker.calls().len() == 1);
    settled(&e, "xm2", tev::PLAN_ACCEPTED, 1);
    let Engine {
        core, worker, rig, ..
    } = e;
    let db = rig.dir.join("core.db").to_string_lossy().into_owned();
    drop(core);
    std::thread::sleep(Duration::from_millis(500));
    // The state a crash after the fold leaves: the scope unit Done with its answer recorded, the
    // cursor past it, the plan still held (apply_scope's write never landed).
    {
        use wicked_apps_core::ToNode;
        let mut store = wicked_apps_core::open_store_any(Some(&db)).expect("store");
        let mut s = crate::domain::get_session(&store, "xm2").unwrap().unwrap();
        let mut units = crate::domain::session_units(&store, "xm2").unwrap();
        assert_eq!(units.len(), 1, "rev 1 is the scope step alone");
        units[0].status = crate::domain::UnitStatus::Done;
        units[0].last_attempt = Some(0);
        crate::domain::put_node(&mut store, units[0].to_node()).unwrap();
        s.unit_ix = 1;
        s.status = SessionStatus::Executing;
        s.team_plan.as_mut().unwrap().scope.as_mut().unwrap().answer =
            Some(crate::plan_gate::ScopeAnswer {
                ord: 1,
                attempt: 0,
                by: "a".into(),
                lines: "RISK {\"score\":10,\"reasons\":[\"internal notes\"]}".into(),
            });
        crate::domain::put_node(&mut store, s.to_node()).unwrap();
    }
    release_all(&worker);
    drop(worker);
    // The restart, in exec-mediation mode (the one mode that re-drives `Executing` runs at boot),
    // with the team publisher on the same bus as before.
    let w2 = by_unit(|_| None);
    let exec_bus = rig.dir.join("exec-bus.db").to_string_lossy().into_owned();
    let cfg = team_cfg(&rig, Duration::from_millis(300));
    let core = Core::spawn_inner(
        db,
        Arc::new(StubDispatcher),
        w2.clone(),
        Some(exec_bus),
        Some(cfg),
    );
    let e = wire(core, w2.clone(), rig);
    wait_for(
        "the re-drive to decide the plan (or finalize the run)",
        || {
            let v = view(&e, "xm2");
            v.session.status == SessionStatus::Completed
                || v.session
                    .team_plan
                    .as_ref()
                    .is_some_and(|t| t.scope.is_none())
        },
    );
    let v = view(&e, "xm2");
    assert_ne!(
        v.session.status,
        SessionStatus::Completed,
        "never completed with only pa-scope run"
    );
    let tp = v.session.team_plan.unwrap();
    assert_eq!((tp.rev, tp.max_score), (2, 10), "the scoped plan is rev 2");
    let ids: Vec<String> = v.units.iter().map(|u| u.id.clone()).collect();
    // (core#934) The run's default contract requires a distinct evaluator: the scoped draft plan
    // gains its critique whatever its band.
    assert_eq!(ids, ["xm2:pa-scope", "xm2:draft", "xm2:critique"]);
    release_all(&w2);
}

fn qe_contract_engine(name: &str) -> Engine {
    let rig = rig(name);
    let db = rig.dir.join("core.db").to_string_lossy().into_owned();
    {
        // Seed before spawning the sole store writer.
        let mut store = wicked_apps_core::open_store(Some(&db)).unwrap();
        crate::preset::put_preset_requiring(
            &mut store,
            crate::preset::PresetSpec {
                name: "qe-contract".into(),
                project_id: None,
                steps: serde_json::from_value(json!([
                    {"catalog": "build", "id": "build"},
                    {"catalog": "review", "id": "review"}
                ]))
                .unwrap(),
                created_by: "api".into(),
            },
            Some(vec![
                crate::assurance::DISTINCT_EVALUATOR.into(),
                crate::assurance::JUDGE.into(),
                crate::assurance::QE_ACCEPTANCE.into(),
            ]),
            0,
        )
        .unwrap();
    }
    let worker = by_unit(|phase| {
        (phase == "pa-scope").then(|| {
            turn(
                &pa_output("RISK {\"score\":0,\"reasons\":[\"small fix\"]}"),
                None,
            )
        })
    });
    let cfg = team_cfg(&rig, Duration::from_millis(300));
    let core = Core::spawn_with_engine_team(db, Arc::new(StubDispatcher), worker.clone(), cfg);
    wire(core, worker, rig)
}

/// core#960: a QE-required preset that authors build -> review reaches the lowest band after
/// PA scope. Its persisted contract adds a QE unit; an operator skip on that same launch does not.
#[test]
fn core_960_a_launch_adds_required_qe_unless_the_operator_skips_it() {
    let e = qe_contract_engine("core-960");
    let worker = e.worker.clone();
    for (run, word, requires_qe) in [
        ("qe-required", crate::assurance::QeOverride::Auto, true),
        (
            "qe-skipped",
            crate::assurance::QeOverride::Skip("tests run elsewhere".into()),
            false,
        ),
    ] {
        launch_preset_with_qe(&e, run, "qe-contract", None, HumanConfirm::None, word);
        wait_for("the PA-scoped plan to be accepted", || {
            view(&e, run)
                .session
                .team_plan
                .as_ref()
                .is_some_and(|p| p.accepted_rev == 2)
        });
        let v = view(&e, run);
        let state = v.session.team_plan.as_ref().unwrap();
        assert_eq!(state.max_score, 0);
        assert_eq!(state.requires_qe, requires_qe);
        assert_eq!(
            v.session
                .assurance
                .enforces(crate::assurance::QE_ACCEPTANCE),
            requires_qe
        );
        assert_eq!(
            v.units
                .iter()
                .filter(|u| crate::qe_acceptance::is_qe_unit(u))
                .count(),
            usize::from(requires_qe)
        );
        let accepted = settled(&e, run, tev::PLAN_ACCEPTED, 2);
        let tests: Vec<_> = accepted[1]["steps"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["catalog"] == "test")
            .collect();
        assert_eq!(tests.len(), usize::from(requires_qe));
        if let Some(test) = tests.first() {
            assert_eq!(test["floor_reason"], crate::plan::CONTRACT_QE_REASON);
        }
    }
    release_all(&worker);
}

/// core#960: campaign launches have no Planning stub. Both the node's own skip and the
/// host's standing skip must reach the plan contract before the PA adds any mandatory test.
#[test]
fn core_960_a_campaign_adds_required_qe_unless_the_node_or_host_skips_it() {
    use crate::campaign::{CampaignDef, CampaignNode, DenialGatePolicy, FailurePolicy, RunSpec};

    let e = qe_contract_engine("core-960-campaign");
    for (campaign, skip, host_skip, requires_qe) in [
        ("qe-required-campaign", None, None, true),
        (
            "qe-skipped-campaign",
            Some("tests run elsewhere"),
            None,
            false,
        ),
        (
            "qe-standing-campaign",
            None,
            Some("host runs tests elsewhere"),
            false,
        ),
    ] {
        e.core
            .set_qe_acceptance_off(host_skip.map(str::to_string))
            .unwrap();
        e.core
            .launch_campaign(CampaignDef {
                id: campaign.into(),
                name: campaign.into(),
                nodes: vec![CampaignNode {
                    node_id: "node".into(),
                    run_spec: RunSpec {
                        review: Default::default(),
                        problem: "core#960 campaign QE floor".into(),
                        clis: vec![cli("a"), cli("b")],
                        entity_mode: crate::EntityMode::Shared,
                        human_confirm: HumanConfirm::None,
                        repo_ref: None,
                        workflow_id: Some("qe-contract".into()),
                        skip_qe_acceptance_reason: skip.map(str::to_string),
                        force_qe_acceptance: false,
                        project_id: None,
                    },
                }],
                edges: vec![],
                policy: FailurePolicy::ContinueIndependent,
                max_concurrency: 1,
                denial_gate: DenialGatePolicy::default(),
            })
            .expect("launch campaign");
        let run = format!("{campaign}:node:a0");
        wait_for("the campaign's PA-scoped plan to be accepted", || {
            e.core.sessions_detail().unwrap().iter().any(|v| {
                v.session.id == run
                    && v.session
                        .team_plan
                        .as_ref()
                        .is_some_and(|p| p.accepted_rev == 2)
            })
        });
        let v = view(&e, &run);
        let state = v.session.team_plan.as_ref().unwrap();
        assert_eq!(state.max_score, 0);
        assert_eq!(state.requires_qe, requires_qe);
        assert_eq!(
            v.session
                .assurance
                .enforces(crate::assurance::QE_ACCEPTANCE),
            requires_qe
        );
        assert_eq!(
            v.units
                .iter()
                .filter(|u| crate::qe_acceptance::is_qe_unit(u))
                .count(),
            usize::from(requires_qe)
        );
        let accepted = settled(&e, &run, tev::PLAN_ACCEPTED, 2);
        assert_eq!(
            accepted[1]["steps"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|s| s["catalog"] == "test")
                .count(),
            usize::from(requires_qe)
        );
    }
    release_all(&e.worker);
}

// ── X3: a plan or preset step's declared deliverables are the ENGINE's floor ─────────────────────

/// The per-run inbox an X3 run declares as its write root (crew's interactive shape: an UNBOUND
/// run whose deliverable is a file in a launch-declared root, `extra_write_roots`).
#[cfg(unix)]
fn x3_inbox(run: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("wicked-x3-inbox-{}-{run}", std::process::id()))
}

/// Launch the preset `workflow` repo-less with `inbox` declared as the run's write root.
#[cfg(unix)]
fn launch_preset_into(e: &Engine, run: &str, workflow: &str, inbox: &std::path::Path) {
    e.core
        .launch_run(LaunchSpec {
            scope: None,
            base_ref: None,
            project_id: None,
            problem: "x3 preset launch".into(),
            clis: vec![cli("a"), cli("b")],
            entity_mode: crate::EntityMode::Shared,
            session_id: run.into(),
            human_confirm: HumanConfirm::None,
            auto_deliver: false,
            repo_ref: None,
            workflow: Some(workflow.into()),
            extra_write_roots: vec![inbox.to_string_lossy().into_owned()],
            extra_read_roots: Vec::new(),
            optional_read_roots: Vec::new(),
            project_graph: None,
            plan: None,
            deliver_step: None,
            exclude_seats: Vec::new(),
            evidence_root: None,
            primary: Some("a".into()), // (ASK-K1a) the tests read the PA as `a`,
            reduced_assurance: false,
            helper_gate_seats: Vec::new(),
            rigor_profile: None,
            stand_in: Default::default(),
            power: false,
            voice: None,
            deliverables: Vec::new(),
            qe_acceptance: Default::default(),
        })
        .expect("launch");
}

/// (X3) An interactive-shaped preset (repo-less; `understand` → `produce`) whose `produce` step
/// declares `required_deliverables: ["draft.html"]`, resolved against the launch's declared write
/// root. The engine — not a crew-appended tool phase — decides whether the step passes:
///
/// - `x3m` writes nothing: the step is Rejected (`deliverables`) naming the file, and the run
///   pauses at the escalation gate instead of completing;
/// - `x3e` writes a ZERO-BYTE file: the same (an empty file is not a produced deliverable — crew's
///   floor, `packages/crew/src/core/deliverable-floor.ts`, already refuses it, so the engine must
///   too before M9 deletes crew's);
/// - `x3p` writes the document: the step is Done and the run completes.
///
/// Unix only: a launch that declares a write root validates it against `$HOME`'s engine config
/// tree and refuses without `$HOME` (`path_policy::validate_extra_roots`), which windows-latest
/// does not set. The floor itself is platform-neutral and its unit tests run everywhere.
#[cfg(unix)]
#[test]
fn x3_a_preset_steps_declared_deliverable_is_the_engines_floor() {
    let w = Worker::scripted(|i, _| {
        let phase = i.unit.id.rsplit(':').next().unwrap_or("");
        match phase {
            "pa-scope" => turn(
                &pa_output("RISK {\"score\":0,\"reasons\":[\"an internal draft\"]}"),
                None,
            ),
            "outline" => turn(&pa_output("outlined"), None),
            "draft" => {
                let out = x3_inbox(&i.run_id).join("draft.html");
                match i.run_id.as_str() {
                    "x3e" => std::fs::write(&out, "").unwrap(),
                    "x3p" => std::fs::write(&out, "<html><body>the draft</body></html>").unwrap(),
                    _ => {}
                }
                turn(&pa_output("drafted"), None)
            }
            // (core#934) The contract's critique, added to the draft plan by the floor.
            "critique" => turn(&pa_output("the draft reads well\nVERDICT: PASS"), None),
            _ => hold(),
        }
    });
    let e = engine("x3", w.clone());
    put(
        &e,
        "x3-draft",
        json!([
            {"catalog": "understand", "id": "outline"},
            {"catalog": "produce", "id": "draft", "depends_on": ["outline"],
             "required_deliverables": ["draft.html"]}
        ]),
    );
    for run in ["x3m", "x3e", "x3p"] {
        let inbox = x3_inbox(run);
        let _ = std::fs::remove_dir_all(&inbox);
        std::fs::create_dir_all(&inbox).unwrap();
        launch_preset_into(&e, run, "x3-draft", &inbox);
    }
    for run in ["x3m", "x3e"] {
        wait_for(&format!("{run}'s draft step to be judged"), || {
            view(&e, run)
                .units
                .iter()
                .any(|u| u.id == format!("{run}:draft") && u.denial.is_some())
        });
        let v = view(&e, run);
        let draft = v
            .units
            .iter()
            .find(|u| u.id == format!("{run}:draft"))
            .unwrap();
        assert_eq!(draft.status, crate::domain::UnitStatus::Rejected, "{run}");
        let denial = draft.denial.as_ref().unwrap();
        assert_eq!(denial.source, "deliverables", "{run}: {denial:?}");
        assert!(denial.reason.contains("draft.html"), "{run}: {denial:?}");
        assert_ne!(v.session.status, SessionStatus::Completed, "{run}");
    }
    wait_status_done(&e, "x3p");
    let v = view(&e, "x3p");
    let draft = v.units.iter().find(|u| u.id == "x3p:draft").unwrap();
    assert_eq!(
        draft.status,
        crate::domain::UnitStatus::Done,
        "{:?}",
        draft.denial
    );
    release_all(&w);
    for run in ["x3m", "x3e", "x3p"] {
        let _ = std::fs::remove_dir_all(x3_inbox(run));
    }
}

#[cfg(unix)]
fn wait_status_done(e: &Engine, run: &str) {
    wait_for(&format!("{run} to complete"), || {
        view(e, run).session.status == SessionStatus::Completed
    });
}

/// (core#1043 part 2) The layers a person turned off for a repo ride each of its units'
/// governance from dispatch, where the arm drops them from the seat image.
#[test]
fn a_repos_layers_turned_off_ride_its_units_governance() {
    let seen: Arc<std::sync::Mutex<Vec<Vec<String>>>> = Default::default();
    let record = seen.clone();
    let w = Worker::scripted(move |i, _| {
        record.lock().unwrap().push(
            i.governance
                .as_ref()
                .map(|g| g.seat_layers_off.clone())
                .unwrap_or_default(),
        );
        hold()
    });
    let e = engine("layersoff", w.clone());
    let (repo_id, _) = repo(&e, "layers-off");
    let entry = e
        .core
        .set_repo_seat_layers_off(&repo_id, vec!["go".into()])
        .unwrap();
    assert_eq!(entry.seat_layers_off, ["go"]);
    put(&e, "lo", json!([{"catalog": "understand", "id": "answer"}]));
    launch_preset(&e, "lo", "lo", Some(&repo_id), HumanConfirm::None);
    wait_for("a unit dispatched", || !seen.lock().unwrap().is_empty());
    assert_eq!(seen.lock().unwrap()[0], ["go"]);
    release_all(&w);
}

/// (core#1043 part 3) A repo's own seat base image rides each of its units' governance from
/// dispatch, read when the unit is dispatched, so a change applies from the next unit; a run of
/// another repo, or of none, carries none.
#[test]
fn a_repos_own_seat_base_rides_its_units_governance() {
    let seen: Arc<std::sync::Mutex<Vec<Option<String>>>> = Default::default();
    let record = seen.clone();
    let w = Worker::scripted(move |i, _| {
        record.lock().unwrap().push(
            i.governance
                .as_ref()
                .and_then(|g| g.seat_base_image.clone()),
        );
        hold()
    });
    let e = engine("repobase", w.clone());
    let (repo_id, _) = repo(&e, "repo-base");
    let entry = e
        .core
        .set_repo_seat_base_image(&repo_id, Some("acme/seat-base:go".into()))
        .unwrap();
    assert_eq!(entry.seat_base_image.as_deref(), Some("acme/seat-base:go"));
    let err = e
        .core
        .set_repo_seat_base_image(&repo_id, Some("--privileged".into()))
        .unwrap_err()
        .to_string();
    assert!(err.contains("not a seat base image reference"), "{err}");
    put(&e, "rb", json!([{"catalog": "understand", "id": "answer"}]));
    launch_preset(&e, "rb", "rb", Some(&repo_id), HumanConfirm::None);
    wait_for("a unit dispatched", || !seen.lock().unwrap().is_empty());
    assert_eq!(
        seen.lock().unwrap()[0].as_deref(),
        Some("acme/seat-base:go")
    );
    // The first run finishes; a repo-less run's unit carries no base.
    release_all(&w);
    launch_preset(&e, "rb2", "rb", None, HumanConfirm::None);
    wait_for("the repo-less unit dispatched", || {
        seen.lock().unwrap().len() >= 2
    });
    assert_eq!(seen.lock().unwrap()[1], None);
    release_all(&w);
}

/// (core#2024) A repo's own seat memory limit rides each of its units' governance, read when the
/// unit is dispatched (STALE READS: a change applies from the next unit); a bad size is refused
/// through the core API and nothing is written; a repo-less run's unit carries none.
#[test]
fn a_repos_own_seat_memory_rides_its_units_governance_2024() {
    let seen: Arc<std::sync::Mutex<Vec<Option<String>>>> = Default::default();
    let record = seen.clone();
    let w = Worker::scripted(move |i, _| {
        record
            .lock()
            .unwrap()
            .push(i.governance.as_ref().and_then(|g| g.seat_memory.clone()));
        hold()
    });
    let e = engine("repomem", w.clone());
    let (repo_id, _) = repo(&e, "repo-mem");
    let entry = e
        .core
        .set_repo_seat_memory(&repo_id, Some("6g".into()))
        .unwrap();
    assert_eq!(entry.seat_memory.as_deref(), Some("6g"));
    let err = e
        .core
        .set_repo_seat_memory(&repo_id, Some("6g --privileged".into()))
        .unwrap_err()
        .to_string();
    assert!(err.contains("not a seat memory size"), "{err}");
    put(&e, "rm", json!([{"catalog": "understand", "id": "answer"}]));
    launch_preset(&e, "rm", "rm", Some(&repo_id), HumanConfirm::None);
    wait_for("a unit dispatched", || !seen.lock().unwrap().is_empty());
    assert_eq!(seen.lock().unwrap()[0].as_deref(), Some("6g"));
    release_all(&w);
    launch_preset(&e, "rm2", "rm", None, HumanConfirm::None);
    wait_for("the repo-less unit dispatched", || {
        seen.lock().unwrap().len() >= 2
    });
    assert_eq!(seen.lock().unwrap()[1], None);
    release_all(&w);
}

/// (core#1933, round 1 codex P2) The repo list a person gets (`Core::list_repos`, the binding's
/// `listRepos`) carries the seat-layer rows, with the switch applied; the engine's own reads do not.
#[test]
fn the_repo_list_a_person_sees_shows_the_seat_layers_1933() {
    let e = engine("layerslist", Worker::scripted(|_, _| hold()));
    let (path, _) = git_repo(&e.rig.dir);
    std::fs::write(path.join("go.mod"), "module x\n").unwrap();
    let entry = e
        .core
        .register_repo(crate::RepoSpec {
            name: "layers-list".into(),
            root_path: path.to_string_lossy().into_owned(),
            registered_at: 0,
            git_url: None,
            repo_key: None,
        })
        .unwrap();
    e.core
        .set_repo_seat_layers_off(&entry.id, vec!["go".into()])
        .unwrap();
    let listed = e.core.list_repos().unwrap();
    let shown = &listed
        .iter()
        .find(|r| r.id == entry.id)
        .unwrap()
        .seat_layers;
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0].id, "go");
    assert!(!shown[0].enabled);
    assert_eq!(shown[0].off_by.as_deref(), Some("repo"));
}

/// core#2047 (DES-2047b): what a person sees is derived from the checkout off the actor. The
/// actor's own `ListRepos` reply is the engine's list (no layer rows, no partial-clone check: those
/// read the disk and run git); `Core::list_repos`, which the binding runs on its pool thread, adds
/// them.
#[test]
fn the_actor_replies_with_the_engine_repo_list_and_the_core_shows_it_2047() {
    let e = engine("enginelist", Worker::scripted(|_, _| hold()));
    let (path, _) = git_repo(&e.rig.dir);
    std::fs::write(path.join("go.mod"), "module x\n").unwrap();
    let entry = e
        .core
        .register_repo(crate::RepoSpec {
            name: "engine-list".into(),
            root_path: path.to_string_lossy().into_owned(),
            registered_at: 0,
            git_url: None,
            repo_key: None,
        })
        .unwrap();
    let (reply, rx) = std::sync::mpsc::channel();
    e.core.tx.send(Command::ListRepos { reply }).unwrap();
    let on_actor = rx
        .recv()
        .unwrap()
        .unwrap()
        .into_iter()
        .find(|r| r.id == entry.id)
        .expect("the actor lists the repo");
    assert!(
        on_actor.seat_layers.is_empty(),
        "the actor derives nothing a person sees: {:?}",
        on_actor.seat_layers
    );
    let shown = e
        .core
        .list_repos()
        .unwrap()
        .into_iter()
        .find(|r| r.id == entry.id)
        .expect("the repo list");
    assert_eq!(
        shown
            .seat_layers
            .iter()
            .map(|l| l.id.as_str())
            .collect::<Vec<_>>(),
        ["go"],
        "Core::list_repos shows the checkout's layers"
    );
}

// (59 part B)
#[cfg(unix)]
#[path = "document_run_tests.rs"]
mod document_run_tests;
