//! Seam C2 (DES-TEAMING-002 §8.4, §14): presets — rows in the core store, the built-in seeding,
//! `Core::{put,delete,list}_preset(s)`, and `launch_run` resolving `workflow` as a preset name.
//!
//! Every acceptance item is driven through the real engine (`Core` actor → resolve → compose →
//! plan → persist), with a stub council and a runner that holds every unit, so the persisted unit
//! list is what the launch planned and nothing ran. Expected values are fixed literals, not
//! re-derived from the code under test.
//!
//! - (a) built-in `feature` launches the unit list C1(a) fixed (the §11.2 composition, bold cells
//!   included: `test` and `review` on the evaluator role);
//! - (b) `put_preset("my-flow")` then a launch naming it launches that selection;
//! - (c) a project-scoped preset shadows a built-in only for that project;
//! - (d) a built-in cannot be deleted (nor overwritten globally);
//! - (e) a bus `wicked.crew.run.requested {workflow:"my-flow"}` and a campaign node naming it both
//!   launch it — resolution is the engine's, no crew involved;
//! - (f) presets survive a restart (a fresh `Core` over the same store).

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use wicked_council::types::{Category, Confidence, Dispatcher, InputMode, Vote};
use wicked_council::{AgenticCli, CouncilTask};

use wicked_core::{
    BusDb, BusEmit, CampaignDef, CampaignNode, Core, CoreEvent, DenialGatePolicy, EntityMode,
    FailurePolicy, HumanConfirm, LaunchSpec, PlanStep, PresetSpec, RunSpec, StepInput, StepOutput,
    StepRunner, StepStatus, WorkUnit,
};

const EVIDENCE_FLOOR_PIN: &str = "e2e7af1db9e48454";

struct StubDispatcher;
impl Dispatcher for StubDispatcher {
    fn dispatch(&self, cli: &AgenticCli, _t: &CouncilTask) -> Option<Vote> {
        Some(Vote {
            cli: cli.key.clone(),
            recommendation: "x".into(),
            top_risk: "none".into(),
            change_my_mind: "no".into(),
            disqualifier: None,
            confidence: Confidence::default(),
            provenance: "stub".into(),
        })
    }
}

/// Holds every unit until the test ends: the plan is persisted, nothing completes, so the unit
/// list read back is exactly what the launch planned. The one exception is the PA's read-only
/// `pa-scope` step (DES-TEAMING-002 X1: a preset declares no touch set, so its PA scopes it
/// first): it answers at once with no `SCOPE` line, so the plan fails closed at 100 — the top
/// band these tests pin — and is decided at that step's boundary.
struct Hold(Arc<(Mutex<bool>, Condvar)>);
impl StepRunner for Hold {
    fn run_unit(&self, input: &StepInput) -> StepOutput {
        if input.unit.id.ends_with(":pa-scope") {
            return StepOutput {
                run_id: input.run_id.clone(),
                unit_ix: input.unit_ix,
                attempt: input.attempt,
                output: "looked around; nothing to declare".into(),
                status: StepStatus::Ok,
                usage: None,
                files: Vec::new(),
                tools: Vec::new(),
                governed: false,
            };
        }
        let (lock, cv) = &*self.0;
        let mut done = lock.lock().unwrap();
        while !*done {
            let (g, _) = cv.wait_timeout(done, Duration::from_millis(50)).unwrap();
            done = g;
        }
        StepOutput {
            run_id: input.run_id.clone(),
            unit_ix: input.unit_ix,
            attempt: input.attempt,
            output: "held".into(),
            status: StepStatus::Ok,
            usage: None,
            files: Vec::new(),
            tools: Vec::new(),
            governed: false,
        }
    }
}

/// [`Hold`], with a PA that rates a repo-less run in the lowest band: only the assurance contract,
/// never the risk band, can then add a step.
struct HoldLowRisk(Hold);
impl StepRunner for HoldLowRisk {
    fn run_unit(&self, input: &StepInput) -> StepOutput {
        let mut out = self.0.run_unit(input);
        if input.unit.id.ends_with(":pa-scope") {
            out.output = r#"RISK {"score":5,"reasons":["internal"]}"#.into();
        }
        out
    }
}

fn spawn_low_risk(db: &str) -> Rig {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let core = Core::spawn_with_engine(
        db.to_string(),
        Arc::new(StubDispatcher),
        Arc::new(HoldLowRisk(Hold(gate.clone()))),
    );
    Rig { core, gate }
}

fn cli(key: &str) -> AgenticCli {
    AgenticCli {
        key: key.into(),
        display_name: key.into(),
        binary: "unused".into(),
        headless_invocation: "unused {PROMPT}".into(),
        category: Category::default(),
        input_mode: InputMode::default(),
        version_probe: vec![],
        trust_flags: vec![],
        alt_binaries: vec![],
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

fn tmp_dir(name: &str) -> std::path::PathBuf {
    let dir =
        std::env::temp_dir().join(format!("wicked-core-presets-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Rig {
    core: Core,
    gate: Arc<(Mutex<bool>, Condvar)>,
}
impl Drop for Rig {
    fn drop(&mut self) {
        let (lock, cv) = &*self.gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
}

fn spawn(db: &str) -> Rig {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let core = Core::spawn_with_engine(
        db.to_string(),
        Arc::new(StubDispatcher),
        Arc::new(Hold(gate.clone())),
    );
    Rig { core, gate }
}

fn spec(run: &str, workflow: &str, project_id: Option<&str>) -> LaunchSpec {
    LaunchSpec {
        scope: None,
        problem: "add SSO login".into(),
        clis: vec![cli("a"), cli("b")],
        entity_mode: EntityMode::Shared,
        session_id: run.into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        base_ref: None,
        workflow: Some(workflow.into()),
        project_id: project_id.map(str::to_string),
        extra_write_roots: Vec::new(),
        extra_read_roots: Vec::new(),
        optional_read_roots: Vec::new(),
        project_graph: None,
        plan: None,
        deliver_step: None,
        exclude_seats: Vec::new(),
        evidence_root: None,
        primary: None,
        reduced_assurance: false,
        helper_gate_seats: Vec::new(),
        rigor_profile: None,
        stand_in: Default::default(),
        power: false,
        voice: None,
        deliverables: Vec::new(),
        qe_acceptance: Default::default(),
    }
}

/// The run's persisted units, once planning has written them (the launch returns before the
/// deferred plan lands) — for a plan its PA scopes (X1), once the scoped plan is in, not just the
/// `pa-scope` step of rev 1.
fn units_of(core: &Core, run: &str) -> Vec<WorkUnit> {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if let Ok(views) = core.sessions_detail() {
            if let Some(v) = views.iter().find(|v| v.session.id == run) {
                let scoping = v
                    .session
                    .team_plan
                    .as_ref()
                    .is_some_and(|t| t.scope.is_some());
                if !v.units.is_empty() && !scoping {
                    return v.units.clone();
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("run {run} planned no units within 10 s");
}

/// One unit as the acceptance compares it: `(phase id, stage, role, gate, validator pin)`.
fn row(run: &str, u: &WorkUnit) -> (String, String, String, String, Option<String>) {
    let j = |v: serde_json::Value| match v {
        serde_json::Value::String(s) => s,
        other => other.to_string(),
    };
    (
        u.id.strip_prefix(&format!("{run}:"))
            .unwrap_or(&u.id)
            .to_string(),
        j(serde_json::to_value(u.stage).unwrap()),
        j(serde_json::to_value(u.role).unwrap()),
        j(serde_json::to_value(u.gate).unwrap()),
        u.validator.as_ref().map(wicked_core::pin),
    )
}

fn rows(run: &str, units: &[WorkUnit]) -> Vec<(String, String, String, String, Option<String>)> {
    units.iter().map(|u| row(run, u)).collect()
}

fn r(
    id: &str,
    stage: &str,
    role: &str,
    gate: &str,
    pin: Option<&str>,
) -> (String, String, String, String, Option<String>) {
    (
        id.into(),
        stage.into(),
        role.into(),
        gate.into(),
        pin.map(str::to_string),
    )
}

/// C1(a)'s `feature` composition as a unit list (fixed values: §11.2's row, with its two bold
/// cells — `test` and `review` on the evaluator role), launched as a TEAM plan (DES-TEAMING-002
/// T3): a preset declares no `touch`, so (X1) its PA scopes it first — the read-only `pa-scope`
/// step, ord 1 — and this rig's PA declares nothing, so the plan fails closed at 100 and floor
/// fill inserts the 70-100 floor phases it lacks (`test_plan`, `architecture`,
/// `security_review`; `deliver` only for a delivering run) at their catalog-order positions.
fn feature_units() -> Vec<(String, String, String, String, Option<String>)> {
    let hc = r#"{"human_confirm":{"unconditional":false}}"#;
    let hci = r#"{"human_confirm_if":"verdict_not_pass"}"#;
    let f = Some(EVIDENCE_FLOOR_PIN);
    vec![
        r("pa-scope", "recon", "neutral", "auto", None),
        r("clarify", "recon", "neutral", hc, None),
        r("test_plan", "test", "neutral", "auto", None),
        r("design", "recon", "neutral", "auto", None),
        r("architecture", "recon", "neutral", "auto", None),
        r("build", "build", "creator", "auto", f),
        r("adversarial-review", "review", "evaluator", hc, f),
        r("test", "test", "evaluator", hci, f),
        r("review", "review", "evaluator", "auto", None),
        r("security_review", "review", "evaluator", "auto", f),
    ]
}

fn step(catalog: &str, id: &str, depends_on: &[&str]) -> PlanStep {
    PlanStep {
        catalog: catalog.into(),
        id: id.into(),
        depends_on: if depends_on.is_empty() {
            None
        } else {
            Some(depends_on.iter().map(|s| s.to_string()).collect())
        },
        ..Default::default()
    }
}

/// `my-flow`: understand → build → review.
fn my_flow_steps() -> Vec<PlanStep> {
    vec![
        step("understand", "scope", &[]),
        step("build", "make", &["scope"]),
        step("review", "check", &["make"]),
    ]
}

/// `my-flow`'s units as a team plan (T3): the 70-100 floor fills `test_plan`, `design`,
/// `architecture` and `security_review` around its three steps.
fn my_flow_units() -> Vec<(String, String, String, String, Option<String>)> {
    let f = Some(EVIDENCE_FLOOR_PIN);
    vec![
        r("pa-scope", "recon", "neutral", "auto", None),
        r("scope", "recon", "neutral", "auto", None),
        r("test_plan", "test", "neutral", "auto", None),
        r("design", "recon", "neutral", "auto", None),
        r("architecture", "recon", "neutral", "auto", None),
        r("make", "build", "creator", "auto", f),
        r("check", "review", "evaluator", "auto", f),
        r("security_review", "review", "evaluator", "auto", f),
    ]
}

fn put(core: &Core, name: &str, project: Option<&str>, steps: Vec<PlanStep>) {
    core.put_preset(PresetSpec {
        name: name.into(),
        project_id: project.map(str::to_string),
        steps,
        created_by: "api".into(),
    })
    .unwrap_or_else(|e| panic!("put_preset {name}: {e}"));
}

/// (a) — and "every existing workflow id still launches": the built-in `feature` preset is what a
/// launch naming `feature` runs.
#[test]
fn a_builtin_feature_launches_the_c1_unit_list() {
    let dir = tmp_dir("a");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    let listed = rig.core.list_presets(None).unwrap();
    let feature = listed
        .iter()
        .find(|p| p.name == "feature")
        .expect("the built-in feature preset is listed");
    assert_eq!(feature.scope, "global");
    assert_eq!(feature.created_by, "builtin");

    rig.core.launch_run(spec("ra", "feature", None)).unwrap();
    assert_eq!(rows("ra", &units_of(&rig.core, "ra")), feature_units());
}

/// A workflow id with no preset of that name still launches its registered def (every existing
/// id keeps launching until its M-seam turns it into a preset).
#[test]
fn a_workflow_without_a_preset_still_launches_its_def() {
    let dir = tmp_dir("wf");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    // (M1) `bug` is a preset now, so a registered def stands in for "an id with no preset".
    rig.core
        .register_workflow(
            r#"{"id":"no-preset-flow","phases":[
              {"id":"look","kind":"recon","gate":"auto"},
              {"id":"note","kind":"recon","gate":"auto","depends_on":["look"]}]}"#,
        )
        .unwrap();
    rig.core
        .launch_run(spec("rw", "no-preset-flow", None))
        .unwrap();
    let ids: Vec<String> = rows("rw", &units_of(&rig.core, "rw"))
        .into_iter()
        .map(|r| r.0)
        .collect();
    assert_eq!(ids, ["look", "note"]);
    let err = rig
        .core
        .launch_run(spec("rx", "no-such-flow", None))
        .expect_err("an unknown name is refused");
    assert!(
        err.to_string().contains("unknown workflow `no-such-flow`"),
        "{err}"
    );
}

/// (b) preset launch.
#[test]
fn b_put_then_launch_runs_the_selection() {
    let dir = tmp_dir("b");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    put(&rig.core, "my-flow", None, my_flow_steps());
    let events = rig.core.subscribe();
    rig.core.launch_run(spec("rb", "my-flow", None)).unwrap();
    assert_eq!(rows("rb", &units_of(&rig.core, "rb")), my_flow_units());
    // The run announces the preset name it launched (studio's workflow label).
    let started = events
        .try_iter()
        .find_map(|e| match e {
            CoreEvent::SessionStarted {
                session,
                workflow_id,
                ..
            } if session == "rb" => Some(workflow_id),
            _ => None,
        })
        .expect("SessionStarted for rb");
    assert_eq!(started.as_deref(), Some("my-flow"));
}

/// (b), refusals: a put whose steps do not compose is refused with the catalog's named reason,
/// and a bad name is refused.
#[test]
fn b_put_refuses_steps_that_do_not_compose_and_bad_names() {
    let dir = tmp_dir("b2");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    let weak = PlanStep {
        validator_pin: Some(None),
        ..step("build", "b", &[])
    };
    let err = rig
        .core
        .put_preset(PresetSpec {
            name: "weak".into(),
            project_id: None,
            steps: vec![weak],
            created_by: "api".into(),
        })
        .expect_err("a pin removal is refused");
    assert!(
        err.to_string()
            .starts_with("preset_invalid_steps: pin_removed"),
        "{err}"
    );
    let err = rig
        .core
        .put_preset(PresetSpec {
            name: "has space".into(),
            project_id: None,
            steps: my_flow_steps(),
            created_by: "api".into(),
        })
        .expect_err("a bad name is refused");
    assert!(err.to_string().starts_with("preset_invalid_name"), "{err}");
    assert!(rig
        .core
        .list_presets(None)
        .unwrap()
        .iter()
        .all(|p| p.name != "weak" && p.name != "has space"));
}

/// (c) a project-scoped preset shadows a built-in only for that project.
#[test]
fn c_a_project_preset_shadows_a_builtin_only_there() {
    let dir = tmp_dir("c");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    let project = rig.core.project_create("shadow", None).unwrap();
    put(
        &rig.core,
        "feature",
        Some(&project.id),
        vec![step("understand", "only", &[])],
    );

    rig.core
        .launch_run(spec("rc1", "feature", Some(&project.id)))
        .unwrap();
    assert_eq!(
        rows("rc1", &units_of(&rig.core, "rc1")),
        vec![r("only", "recon", "neutral", "auto", None)]
    );
    rig.core.launch_run(spec("rc2", "feature", None)).unwrap();
    assert_eq!(rows("rc2", &units_of(&rig.core, "rc2")), feature_units());

    let in_project = rig.core.list_presets(Some(&project.id)).unwrap();
    let f = in_project.iter().find(|p| p.name == "feature").unwrap();
    assert_eq!(f.scope, format!("project:{}", project.id));
    let global = rig.core.list_presets(None).unwrap();
    let f = global.iter().find(|p| p.name == "feature").unwrap();
    assert_eq!(f.scope, "global");

    // Deleting the shadow restores the built-in for that project.
    assert!(rig
        .core
        .delete_preset("feature", Some(&project.id))
        .unwrap());
    rig.core
        .launch_run(spec("rc3", "feature", Some(&project.id)))
        .unwrap();
    assert_eq!(rows("rc3", &units_of(&rig.core, "rc3")), feature_units());

    // A project scope must name a project.
    let err = rig
        .core
        .put_preset(PresetSpec {
            name: "x".into(),
            project_id: Some("proj_nope".into()),
            steps: my_flow_steps(),
            created_by: "api".into(),
        })
        .expect_err("unknown project");
    assert!(
        err.to_string().starts_with("preset_unknown_project"),
        "{err}"
    );
}

/// (d) a built-in cannot be deleted, nor overwritten globally; a user preset can be deleted.
#[test]
fn d_a_builtin_cannot_be_deleted() {
    let dir = tmp_dir("d");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    let err = rig
        .core
        .delete_preset("feature", None)
        .expect_err("a built-in is refused");
    assert!(
        err.to_string().starts_with("preset_builtin_readonly"),
        "{err}"
    );
    let err = rig
        .core
        .put_preset(PresetSpec {
            name: "feature".into(),
            project_id: None,
            steps: my_flow_steps(),
            created_by: "api".into(),
        })
        .expect_err("a global overwrite of a built-in is refused");
    assert!(
        err.to_string().starts_with("preset_builtin_readonly"),
        "{err}"
    );
    rig.core.launch_run(spec("rd", "feature", None)).unwrap();
    assert_eq!(rows("rd", &units_of(&rig.core, "rd")), feature_units());

    put(&rig.core, "mine", None, my_flow_steps());
    assert!(rig.core.delete_preset("mine", None).unwrap());
    assert!(
        !rig.core.delete_preset("mine", None).unwrap(),
        "already gone"
    );
    assert!(rig
        .core
        .list_presets(None)
        .unwrap()
        .iter()
        .all(|p| p.name != "mine"));
    let err = rig
        .core
        .launch_run(spec("rd2", "mine", None))
        .expect_err("a deleted preset no longer launches");
    assert!(err.to_string().contains("unknown workflow `mine`"), "{err}");
}

/// (e) the bus launch bridge resolves a preset name with no crew involvement.
#[test]
fn e_a_bus_run_requested_naming_a_preset_launches_it() {
    let dir = tmp_dir("e-bus");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let bus_db = dir.join("bus.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    put(&rig.core, "my-flow", None, my_flow_steps());
    let bridge = rig
        .core
        .connect_bus(bus_db.clone(), vec![cli("a"), cli("b")]);
    let bus = BusDb::open(&bus_db).unwrap();
    bus.emit(&BusEmit::new(
        wicked_core::RUN_REQUESTED,
        "wicked-cli",
        "cli.run",
        serde_json::json!({
            "workflow": "my-flow",
            "problem": "add SSO login",
            "args": { "session_id": "re-bus" }
        }),
    ))
    .unwrap();
    assert_eq!(
        rows("re-bus", &units_of(&rig.core, "re-bus")),
        my_flow_units()
    );
    bridge.stop();
}

/// (e) a campaign node naming a preset launches it (the campaign driver resolves through the
/// same engine path).
#[test]
fn e_a_campaign_node_naming_a_preset_launches_it() {
    let dir = tmp_dir("e-camp");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    put(&rig.core, "my-flow", None, my_flow_steps());
    let def = CampaignDef {
        id: "camp".into(),
        nodes: vec![CampaignNode {
            node_id: "n1".into(),
            run_spec: RunSpec {
                review: Default::default(),
                problem: "add SSO login".into(),
                clis: vec![cli("a"), cli("b")],
                entity_mode: EntityMode::Shared,
                human_confirm: HumanConfirm::None,
                repo_ref: None,
                workflow_id: Some("my-flow".into()),
                skip_qe_acceptance_reason: None,
                force_qe_acceptance: false,
                project_id: None,
            },
        }],
        name: "camp".into(),
        edges: vec![],
        policy: FailurePolicy::FailFast,
        max_concurrency: 1,
        denial_gate: DenialGatePolicy::default(),
    };
    rig.core.launch_campaign(def).unwrap();
    let run = "camp:n1:a0";
    assert_eq!(rows(run, &units_of(&rig.core, run)), my_flow_units());
}

/// (f) presets survive a restart: a fresh Core over the same store lists and launches them.
#[test]
fn f_presets_survive_a_restart() {
    let dir = tmp_dir("f");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    {
        let rig = spawn(&db);
        put(&rig.core, "my-flow", None, my_flow_steps());
    }
    // The actor exits once its last handle drops; give it a moment to release the store.
    std::thread::sleep(Duration::from_millis(300));
    let rig = spawn(&db);
    let listed = rig.core.list_presets(None).unwrap();
    let mine = listed
        .iter()
        .find(|p| p.name == "my-flow")
        .expect("my-flow survives the restart");
    assert_eq!(mine.steps, my_flow_steps());
    assert_eq!(mine.created_by, "api");
    // Seeding at the second boot is idempotent: still exactly one feature, still the built-in.
    assert_eq!(listed.iter().filter(|p| p.name == "feature").count(), 1);
    rig.core.launch_run(spec("rf", "my-flow", None)).unwrap();
    assert_eq!(rows("rf", &units_of(&rig.core, "rf")), my_flow_units());
}

/// The built-ins that are new workflows, not migrated consumers: no §11.2 row pins them.
/// `domain-extraction` left the suite when J6 v3 replaced its migrated steps (C1b); its two host
/// steps are pinned by `domain_extraction::tests`.
const NO_MAPPING_ROW: [&str; 34] = [
    "analyze",
    "analyze-codebase",
    "apps-publish",
    "apps-turn",
    "apps-turn-solo",
    "compliance-review",
    "decide",
    "demo",
    "demo-human-review",
    "docs",
    "domain-extraction",
    "editor-plugin",
    "infrastructure",
    "interactive-draft-sourced",
    "investigate-incident",
    "learn",
    "map-requirements",
    "modernize",
    "plan",
    "privacy-review",
    "reconstruct",
    "refactor",
    "release",
    "review-change",
    "risk-analysis",
    "run-cost",
    "scaffold",
    "security-review",
    "sourced-report",
    "suite-health",
    "test-analysis",
    "test-plan",
    "validate-docs",
    "workflow-author",
];

/// Infrastructure is a new conversation step. It has no migrated definition.
#[test]
fn infrastructure_is_one_tool_free_answer_with_an_unconditional_gate() {
    let all = wicked_core::builtin_presets();
    let (_, steps) = all.iter().find(|(n, _)| *n == "infrastructure").unwrap();
    assert_eq!(steps.len(), 1);
    let step = serde_json::to_value(&steps[0]).unwrap();
    assert_eq!(step["catalog"], "understand");
    assert_eq!(step["id"], "answer");
    assert_eq!(step["answer_only"], true);
    assert_eq!(step["prompt_only"], true);
    assert_eq!(step["gate"]["human_confirm"]["unconditional"], true);
    assert_ne!(step["executes_code"], true);
    assert!(step["executor"].is_null());
    assert!(step["skill_ref"].is_null());
    assert!(step["allowed_skills"].as_array().is_none_or(Vec::is_empty));
    assert!(step["instructions"]
        .as_str()
        .unwrap()
        .contains("cannot authorize"));
}

#[test]
fn workflow_author_only_proposes_a_draft_with_the_normal_turn_gate() {
    let all = wicked_core::builtin_presets();
    let (_, steps) = all.iter().find(|(n, _)| *n == "workflow-author").unwrap();
    assert_eq!(steps.len(), 1);
    let step = serde_json::to_value(&steps[0]).unwrap();
    assert_eq!(step["catalog"], "understand");
    assert_eq!(step["id"], "answer");
    assert_eq!(step["answer_only"], true);
    assert_eq!(step["gate"]["human_confirm"]["unconditional"], true);
    assert_ne!(step["executes_code"], true);
    assert!(step["executor"].is_null());
    assert!(step["instructions"]
        .as_str()
        .unwrap()
        .contains("wicked-workflow"));
    let instructions = step["instructions"].as_str().unwrap();
    assert!(instructions.contains("Include exactly one fenced code block labelled wicked-workflow"));
    // The chat scope statement already asks every reply to END with a wicked-decisions block
    // (crew chat-scope.ts CHAT_DECISIONS_LINES). Two "end with" rules cannot both hold.
    assert!(!instructions.contains("End with exactly one fenced code block"));
    // The draft schema stays strict: only id, catalog and instructions, and no gates.
    assert!(instructions.contains("Each step has only id, catalog, instructions."));
}

/// The built-in `feature` preset's steps ARE C1's §11.2 mapping fixture — the preset cannot drift
/// from the composition C1(a) pinned against today's def.
#[test]
fn the_builtin_feature_steps_are_the_c1_mapping() {
    let raw = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/catalog/mappings.json"),
    )
    .unwrap();
    let maps: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let builtins = wicked_core::builtin_presets();
    let names: Vec<&str> = builtins.iter().map(|(n, _)| *n).collect();
    assert_eq!(
        names,
        [
            "analyze",
            "analyze-codebase",
            "apps-publish",
            "apps-turn",
            "apps-turn-solo",
            "bug",
            "capture-learnings",
            "chat",
            "compliance-review",
            "decide",
            "demo",
            "demo-human-review",
            "docs",
            "domain-extraction",
            "editor-plugin",
            "feature",
            "infrastructure",
            "interactive-chat",
            "interactive-draft",
            "interactive-draft-sourced",
            "interactive-edit",
            "investigate-incident",
            "learn",
            "map-requirements",
            "mcp-server",
            "migration",
            "modernize",
            "onboarding",
            "plan",
            "privacy-review",
            "qe-author-tests",
            "reconstruct",
            "refactor",
            "release",
            "review-change",
            "risk-analysis",
            "run-cost",
            "scaffold",
            "security-review",
            "sourced-report",
            "steering-author",
            "suite-health",
            "test-analysis",
            "test-plan",
            "validate-docs",
            "workflow-author"
        ]
    );
    // `demo` (M9b) replaces interactive-demo with the garden demo skill's flow instead of mapping
    // its phases, so it has no §11.2 row; `m9b_demo_*` pins its steps.
    // `editor-plugin` (X3) is a new workflow, not a migrated consumer: it has no §11.2 row either;
    // `x3_editor_plugin_*` pins its steps. `learn` (DES-learn-workflow) is new too; `learn_*` pins it.
    // `analyze` (crew#1157) is new as well; `analyze_*` pins it.
    // The workflow-catalog gap fills (`docs`, `validate-docs`, `test-plan`, `test-analysis`) are new too;
    // `catalog_gap_*` pins them.
    // The Apps presets (DES-APPS-001 K0) are new too; `apps::tests` and `tests/apps_presets.rs`
    // pin them.
    for (name, steps) in builtins
        .into_iter()
        .filter(|(n, _)| !NO_MAPPING_ROW.contains(n))
    {
        let mut want: Vec<PlanStep> = serde_json::from_value(maps[name]["steps"].clone())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        // Keep the migration fixture historical. Only the capture scope instruction changed.
        if name == "capture-learnings" {
            let step = want.iter_mut().find(|s| s.id == "capture").unwrap();
            step.instructions = Some(step.instructions.as_deref().unwrap().replace(
                "from the prior churn + hotspot understanding, submit durable learnings as estate proposals through the shim's `propose` per the skill's capture contract — BOTH memories (facts / how-it-works) and policies (enforced conventions), one proposal per item, tagged repo/project.",
                "Follow the requested proposal types, evidence and quantity limits. For a memory-only request submit only witnessed or explicitly reported experience. If none qualifies, submit zero. Never substitute knowledge or policy. During general onboarding consider knowledge from code, memories from experience and policies for supported conventions. Check for prior submissions before calling the shim's `propose` once per qualifying item, tagged repo/project.",
            ));
        }
        // wicked-core#1682: the preset's specialist now supplies the security_review slot.
        if name == "mcp-server" {
            let security = want.iter_mut().find(|s| s.id == "security-review").unwrap();
            security.catalog = "security_review".to_string();
            // The historical mapping had one creator. Keep both on its skill and catalog.
            let at = want.iter().position(|s| s.id == "build").unwrap();
            let mut scaffold = want[at].clone();
            scaffold.id = "scaffold".to_string();
            scaffold.instructions = Some("The skill's combined build is split across two steps in this run. Generate the stock TypeScript project only. Use the run's Garden launcher and scripts/mcp/scaffold.py with the approved --name, --out and --lang typescript. Add --rest only for the approved REST design. Stop on any collision. Verify the generated package name, scripts, configuration and tests in place. Keep the generated files intact. The engine runs repository checks on the scaffold and provisions the next step from its manifest. Leave implementation and the probe to build. Ignore any printed install instructions. Do not fetch packages, register the server or claim checks you did not run. Report commands, results, relative target, server name and all approved amendments for the builder.".to_string());
            scaffold.depends_on = Some(vec!["scope".to_string(), "design".to_string()]);
            want[at].depends_on = Some(vec!["design".to_string(), "scaffold".to_string()]);
            want[at].instructions = Some("Continue the approved design and amendments in the generated target. The scaffold step already handled generation and any --rest option. Do not repeat that part of the skill. Use mounted dependencies when provided. If an offline seat lacks them, report the blocker without fetching packages. For a converted API, adapt the generated tools, descriptions, names, annotations and classes to the design. Otherwise implement each tool with a zod schema on the same skeleton. Use the one approved secret variable and committed mcp-server.config.json. Include an SPDX header on each source file and enable telemetry exporters only through OTEL_EXPORTER_OTLP_ENDPOINT. Keep the conformance smoke and a contract test for every tool under npm test. Run npm run typecheck, npm run lint, npm test and npm run build. Run the skill's probe against dist/server.js with authorized test inputs. Report commands, exit codes and probe JSON. Leave installation and registration to the separate consent gate.".to_string());
            want.insert(at, scaffold);
        }
        // (DES-CATALOG-002 §5.1) `migration` gains ONLY its parity steps over its mapping: verify
        // checks parity, and a final `parity` test checks it again after cleanup.
        // (PLAN G12) `interactive-draft` gains ONLY its page-count step over its mapping: the engine
        // prints the draft after it is written, before the review. (core#1334) `interactive-chat`
        // gains the same step after its revision.
        let creator = match name {
            "interactive-draft" => Some("draft"),
            "interactive-chat" => Some("revise"),
            _ => None,
        };
        if let Some(creator) = creator {
            want.push(PlanStep {
                catalog: "draft_render".to_string(),
                id: "measure-pages".to_string(),
                depends_on: Some(vec![creator.to_string()]),
                ..PlanStep::default()
            });
        }
        // Independent acceptance follows both the test report and its review.
        if name == "qe-author-tests" {
            want.push(PlanStep {
                catalog: "test".to_string(),
                id: "acceptance".to_string(),
                depends_on: Some(vec!["verify".to_string(), "review".to_string()]),
                instructions: Some(concat!(
                    "QE ACCEPTANCE: use the deterministic verify report and the review of the produced tests. ",
                    "Build acceptance evidence for the operator's requested coverage using the repository's existing test harness. ",
                    "Include actual command results and verify the test files and plan match the run scope. ",
                    "Do not edit repository files or deliver."
                ).to_string()),
                ..PlanStep::default()
            });
        }
        if name == "migration" {
            let verify = want.iter_mut().find(|s| s.id == "verify").unwrap();
            verify.rubric = Some("parity".to_string());
            want.push(PlanStep {
                catalog: "test".to_string(),
                id: "parity".to_string(),
                depends_on: Some(vec!["cleanup".to_string()]),
                rubric: Some("parity".to_string()),
                ..PlanStep::default()
            });
        }
        assert_eq!(steps, want, "the built-in `{name}` is its C1 mapping");
    }
}

/// M3 (DES-TEAMING-002 §14 (ii)): a launch naming `chat` runs the built-in preset and plans the
/// C1(a) unit list for chat — explore → `understand`, identical to the deleted def (§11.2 has no
/// bold cell for chat). Chat is NOT a creator plan (one read-only step), so X1 adds no `pa-scope`
/// step: the plan is decided at launch as rev 1 (`preset: "chat"`, nothing held for the PA), the
/// floor is empty (no phase added) and nothing pauses in auto mode.
///
/// Evaluator ≠ creator (§11.3 "Evaluator seat"): chat has no evaluator unit, so there is nothing
/// to move off the creator seat — a ONE-seat roster launches and plans, it is not refused
/// `NoEligibleSeat`.
#[test]
fn m3_chat_launches_its_c1_unit_list_with_no_scope_step() {
    let dir = tmp_dir("chat");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    let chat = rig
        .core
        .list_presets(None)
        .unwrap()
        .into_iter()
        .find(|p| p.name == "chat")
        .expect("the built-in chat preset is listed");
    assert_eq!(
        (chat.scope.as_str(), chat.created_by.as_str()),
        ("global", "builtin")
    );

    let mut one_seat = spec("rchat", "chat", None);
    one_seat.clis = vec![cli("a")];
    rig.core.launch_run(one_seat).unwrap();
    let units = units_of(&rig.core, "rchat");
    assert_eq!(
        rows("rchat", &units),
        vec![r("explore", "recon", "neutral", "auto", None)]
    );
    assert!(units.iter().all(|u| !u.executes_code), "chat is read-only");
    let view = rig
        .core
        .sessions_detail()
        .unwrap()
        .into_iter()
        .find(|v| v.session.id == "rchat")
        .unwrap();
    let plan = view
        .session
        .team_plan
        .expect("a preset launch is a team plan");
    assert_eq!(plan.preset.as_deref(), Some("chat"));
    assert!(
        plan.scope.is_none(),
        "no PA scope step for a read-only plan"
    );
    assert!(plan.pending.is_none(), "nothing held for approval");
    assert_eq!((plan.rev, plan.accepted_rev), (1, 1));
    assert!(!plan.accepted_high_risk);
    assert_eq!(
        plan.max_score, 0,
        "a plan with no creator step scores 0 at launch"
    );
}

/// M2 (DES-TEAMING-002 §14): a launch naming `migration` runs the built-in preset, not the
/// shadowed def. §11.2's bold cells reach the units: cutover and cleanup are creators carrying the
/// evidence floor, and cleanup now executes code. cutover keeps its UNCONDITIONAL human gate. As a
/// creator plan with no declared `touch`, the PA scopes it first (`pa-scope`, ord 1, X1), and this
/// rig's PA declares nothing, so the plan fails closed at 100 and floor fill adds the 70-100 phases
/// migration lacks (`test_plan`, `architecture`, `review`, `security_review`) at their catalog-order
/// positions. (core#960) migration requires QE acceptance, and `cleanup` changes code after `verify`;
/// (DES-CATALOG-002 §5.1) the preset's final `parity` test runs after `cleanup`, so QE judges the
/// tree that ships and the contract adds no second test.
#[test]
fn m2_migration_launches_the_preset_with_its_bold_cells() {
    let dir = tmp_dir("migration");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    let preset = rig
        .core
        .list_presets(None)
        .unwrap()
        .into_iter()
        .find(|p| p.name == "migration")
        .expect("the built-in migration preset is listed");
    assert_eq!(
        (preset.scope.as_str(), preset.created_by.as_str()),
        ("global", "builtin")
    );

    rig.core
        .launch_run(spec("rmig", "migration", None))
        .unwrap();
    let units = units_of(&rig.core, "rmig");
    let hc = r#"{"human_confirm":{"unconditional":false}}"#;
    let hcu = r#"{"human_confirm":{"unconditional":true}}"#;
    let hci = r#"{"human_confirm_if":"verdict_not_pass"}"#;
    let f = Some(EVIDENCE_FLOOR_PIN);
    assert_eq!(
        rows("rmig", &units),
        vec![
            r("pa-scope", "recon", "neutral", "auto", None),
            r("test_plan", "test", "neutral", "auto", None),
            r("plan", "recon", "neutral", hc, None),
            r("architecture", "recon", "neutral", "auto", None),
            r("execute", "build", "creator", "auto", f),
            r("cutover", "build", "creator", hcu, f),
            r("verify", "test", "evaluator", hci, f),
            r("cleanup", "build", "creator", "auto", f),
            r("review", "review", "evaluator", "auto", f),
            r("security_review", "review", "evaluator", "auto", f),
            // (DES-CATALOG-002 §5.1) The preset's own final parity test is the test after the last
            // tree change (cleanup), so the QE contract adds none.
            r("parity", "test", "evaluator", hci, f),
        ]
    );
    let cleanup = units
        .iter()
        .find(|u| u.id == "rmig:cleanup")
        .expect("cleanup is planned");
    assert!(
        cleanup.executes_code,
        "cleanup removes the old path: code work"
    );
    let view = rig
        .core
        .sessions_detail()
        .unwrap()
        .into_iter()
        .find(|v| v.session.id == "rmig")
        .unwrap();
    let plan = view
        .session
        .team_plan
        .expect("a preset launch is a team plan");
    assert_eq!(plan.preset.as_deref(), Some("migration"));
}

/// M10 (DES-TEAMING-002 §14): a launch naming `qe-author-tests` runs the built-in preset: the
/// author is the code-writing creator, verify the evidence-pinned Tool step, review the evaluator
/// gate, and acceptance gates the checked tests after review. As a creator plan the PA scopes it
/// first and floor fill applies (§11.3).
#[test]
fn m10_qe_author_tests_launches_the_preset() {
    let dir = tmp_dir("qe");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    rig.core
        .launch_run(spec("rqe", "qe-author-tests", None))
        .unwrap();
    let units = units_of(&rig.core, "rqe");
    let hci = r#"{"human_confirm_if":"verdict_not_pass"}"#;
    let f = Some(EVIDENCE_FLOOR_PIN);
    // With no declared scope the rig's PA fails closed at 100: floor fill adds `test_plan`,
    // `design`, `architecture` and `security_review` (the plan already has build and review).
    assert_eq!(
        rows("rqe", &units),
        vec![
            r("pa-scope", "recon", "neutral", "auto", None),
            r("recon", "recon", "neutral", "auto", None),
            r("test_plan", "test", "neutral", "auto", None),
            r("design", "recon", "neutral", "auto", None),
            r("architecture", "recon", "neutral", "auto", None),
            r("author", "build", "creator", "auto", f),
            r("verify", "test", "neutral", "auto", f),
            r("review", "review", "evaluator", hci, f),
            r("security_review", "review", "evaluator", "auto", f),
            r("acceptance", "test", "evaluator", hci, f),
        ]
    );
    let by = |id: &str| {
        units
            .iter()
            .find(|u| u.id == format!("rqe:{id}"))
            .unwrap_or_else(|| panic!("no `{id}` in {:?}", rows("rqe", &units)))
    };
    assert_eq!(units[0].id, "rqe:pa-scope");
    assert_eq!(
        row("rqe", by("author")),
        r(
            "author",
            "build",
            "creator",
            "auto",
            Some(EVIDENCE_FLOOR_PIN)
        )
    );
    let verify = by("verify");
    assert!(verify.tool_cmd.is_some(), "verify is a Tool step");
    assert_eq!(
        verify.validator.as_ref().map(wicked_core::pin).as_deref(),
        Some(EVIDENCE_FLOOR_PIN)
    );
    assert_eq!(row("rqe", by("review")).2, "evaluator");
}

/// M7 (DES-TEAMING-002 §14): a launch naming `capture-learnings` runs the built-in preset. It is
/// a creator plan on a repo (capture → `produce`), so the PA scopes it first (`pa-scope`, ord 1, X1),
/// and this rig's PA declares nothing, so floor fill adds the 70-100 phases it lacks. Every step
/// keeps the repo-learn skill, and capture keeps the capture-report floor (BC-80): a run that
/// submits nothing cannot report `completed`.
#[test]
fn m7_capture_learnings_launches_the_preset_with_its_capture_report_floor() {
    let dir = tmp_dir("capture");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    rig.core
        .launch_run(spec("rcap", "capture-learnings", None))
        .unwrap();
    let units = units_of(&rig.core, "rcap");
    // capture → `produce` is the one creator, and it writes nothing (core#649 option A): its PA may
    // answer `SCOPE {"touch":[]}`, which scores 0. This rig's PA answers nothing, so the plan fails
    // closed at 100 and floor fill adds the 70-100 phases a non-code run owes (no diff-floored
    // `security_review`, core#649 / #847).
    assert_eq!(
        rows("rcap", &units),
        vec![
            r("pa-scope", "recon", "neutral", "auto", None),
            r("churn", "recon", "neutral", "auto", None),
            r("hotspots", "recon", "neutral", "auto", None),
            r("test_plan", "test", "neutral", "auto", None),
            r("design", "recon", "neutral", "auto", None),
            r("architecture", "recon", "neutral", "auto", None),
            r("capture", "build", "creator", "auto", None),
            r("critique", "review", "evaluator", "auto", None),
        ]
    );
    let by = |id: &str| {
        units
            .iter()
            .find(|u| u.id == format!("rcap:{id}"))
            .unwrap_or_else(|| panic!("{id} is planned"))
    };
    for id in ["churn", "hotspots", "capture"] {
        assert_eq!(
            by(id).skill_ref.as_deref(),
            Some("wicked-garden-repo-learn"),
            "{id}"
        );
    }
    assert!(by("capture").requires_capture_report);
    // A user can request only one memory. A missing observation must never
    // create an unrelated policy or source fact just to fill that request.
    let directive = by("capture").instructions.as_deref().unwrap();
    assert!(directive.contains("quantity limits"));
    assert!(directive.contains("only witnessed or explicitly reported experience"));
    assert!(directive.contains("If none qualifies, submit zero"));
    assert!(directive.contains("Never substitute knowledge or policy"));
    assert!(directive.contains("During general onboarding consider knowledge"));
    assert!(!directive.contains("BOTH memories"));
    let capture = wicked_core::builtin_presets()
        .into_iter()
        .find(|(n, _)| *n == "capture-learnings")
        .unwrap()
        .1;
    let plan = wicked_core::PlanSteps {
        steps: capture,
        ..Default::default()
    };
    assert!(plan.writes_nothing(), "every creator step writes nothing");
    assert!(!by("churn").requires_capture_report);
    assert!(
        by("capture")
            .instructions
            .as_deref()
            .is_some_and(|t| t.contains("wicked-capture-report")),
        "capture's instruction mandates the report marker the floor reads"
    );
}

/// M8 (DES-TEAMING-002 §14): a launch naming `steering-author` runs the built-in preset. propose
/// is now a `produce` creator (the bold cell: kind recon → build) and keeps its UNCONDITIONAL human
/// gate, the TH-12 propose-as-gate crew lands the approved rules on (crew#388), from the `propose`
/// unit's reply (#789). As a creator plan with no declared scope, the PA scopes it first and floor
/// fill applies (§11.3).
#[test]
fn m8_steering_author_launches_the_preset_with_its_propose_gate() {
    let dir = tmp_dir("steering");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    rig.core
        .launch_run(spec("rsa", "steering-author", None))
        .unwrap();
    let units = units_of(&rig.core, "rsa");
    let hcu = r#"{"human_confirm":{"unconditional":true}}"#;
    assert_eq!(
        rows("rsa", &units),
        vec![
            r("pa-scope", "recon", "neutral", "auto", None),
            r("analyze", "recon", "neutral", "auto", None),
            r("test_plan", "test", "neutral", "auto", None),
            r("design", "recon", "neutral", "auto", None),
            r("architecture", "recon", "neutral", "auto", None),
            r("propose", "build", "creator", hcu, None),
            r("critique", "review", "evaluator", "auto", None),
        ]
    );
    let propose = units
        .iter()
        .find(|u| u.id == "rsa:propose")
        .expect("propose is planned under its own id: crew's landing finds it by id");
    assert_eq!(
        row("rsa", propose),
        r("propose", "build", "creator", hcu, None)
    );
    assert!(!propose.executes_code, "the run writes nothing to the tree");
    // (core#649 option A) Its one creator writes nothing, so its PA may scope it
    // `SCOPE {"touch":[]}` (0); this rig's PA answers nothing, so it floors at 100 as a non-code
    // run (no diff-floored `security_review`, #847).
    let steps = wicked_core::builtin_presets()
        .into_iter()
        .find(|(n, _)| *n == "steering-author")
        .unwrap()
        .1;
    assert!(wicked_core::PlanSteps {
        steps,
        ..Default::default()
    }
    .writes_nothing());
    assert!(
        propose
            .instructions
            .as_deref()
            .is_some_and(|t| t.contains("```json") && t.contains("Do not write it to any file")),
        "the reply is the proposal (#789)"
    );
}

/// (X-MIG M9) A preset launch's declared deliverables reach the engine's deliverable floor: they
/// join the last creator step's `required_deliverables` on its unit. A launch that declares them
/// with neither a plan nor a preset is refused at launch, never dropped.
#[test]
fn a_preset_launchs_declared_deliverables_ride_its_last_creator_unit() {
    let dir = tmp_dir("deliverables");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    let mut s = spec("rdl", "feature", None);
    s.deliverables = vec!["docs/out.md".into()];
    rig.core.launch_run(s).unwrap();
    let units = units_of(&rig.core, "rdl");
    let build = units
        .iter()
        .find(|u| u.id == "rdl:build")
        .expect("feature's creator is planned");
    assert!(
        build
            .required_deliverables
            .iter()
            .any(|d| d == "docs/out.md"),
        "{:?}",
        build.required_deliverables
    );
    let mut legacy = spec("rdl2", "feature", None);
    legacy.workflow = None;
    legacy.deliverables = vec!["docs/out.md".into()];
    let e = rig.core.launch_run(legacy).unwrap_err().to_string();
    assert!(e.contains("names neither"), "{e}");
}

/// M9 (DES-TEAMING-002 §14, §11.3): a launch naming `interactive-chat`, `interactive-draft` or
/// `interactive-edit` runs the built-in preset. Each is a repo-less creator plan (`produce`), so the
/// PA rates its RISK first (`pa-scope`, ord 1); this rig's PA answers nothing, so it floors at 100
/// as a non-code run (no `build`, no diff-floored `security_review`). Every preset step keeps the
/// draft skill, and the steps are crew's, in the form crew registered them with the skill held.
#[test]
fn m9_interactive_presets_launch_repo_less_with_the_draft_skill() {
    let dir = tmp_dir("interactive");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    for (name, run, own) in [
        ("interactive-chat", "richat", &["understand", "revise"][..]),
        ("interactive-draft", "ridraft", &["draft"][..]),
        ("interactive-edit", "riedit", &["edit"][..]),
    ] {
        rig.core.launch_run(spec(run, name, None)).unwrap();
        let units = units_of(&rig.core, run);
        assert_eq!(units[0].id, format!("{run}:pa-scope"), "{name}");
        assert!(
            units[0]
                .instructions
                .as_deref()
                .is_some_and(|t| t.contains("RISK {")),
            "{name}: a repo-less run is rated, not scoped"
        );
        let ids: Vec<&str> = units
            .iter()
            .map(|u| u.id.strip_prefix(&format!("{run}:")).unwrap())
            .collect();
        for id in own {
            let u = units
                .iter()
                .find(|u| u.id == format!("{run}:{id}"))
                .unwrap_or_else(|| panic!("{name}: {id} is planned in {ids:?}"));
            assert_eq!(
                u.skill_ref.as_deref(),
                Some("wicked-garden-draft"),
                "{name}/{id}"
            );
            assert!(!u.executes_code, "{name}/{id}");
            // F8 (e2e-1105): a draft that hard-codes its colours can never be restyled, so the draft
            // styles itself through the theme tokens the service supplies.
            if name == "interactive-draft" {
                let t = u.instructions.as_deref().unwrap_or_default();
                assert!(
                    t.contains("var(--wi-bg, #…)") && t.contains("never declare --wi-* yourself"),
                    "{name}/{id}: the draft is told to style through the theme tokens"
                );
            }
        }
        assert!(
            !ids.iter().any(|i| *i == "build" || *i == "security_review"),
            "{name}: a non-code run owes no build and no security_review: {ids:?}"
        );
        // (PLAN G12) The draft's page count: the engine's Tool right after the draft, and the
        // floor's review after it (so the review is handed the count). (core#1334) A chat revision
        // is measured the same way, right after `revise`; an edit writes fragments, not a document,
        // so there is nothing to print.
        let creator = match name {
            "interactive-draft" => Some("draft"),
            "interactive-chat" => Some("revise"),
            _ => None,
        };
        if let Some(creator) = creator {
            let at = |id: &str| ids.iter().position(|i| *i == id);
            let (made, measure) = (at(creator).unwrap(), at("measure-pages"));
            assert_eq!(measure, Some(made + 1), "{name}: {ids:?}");
            let m = &units[made + 1];
            assert_eq!(
                m.catalog.as_deref(),
                Some("draft_render"),
                "{name}: {ids:?}"
            );
            assert!(
                m.tool_cmd.is_some() && m.skill_ref.is_none(),
                "{name}: {ids:?}"
            );
            let review = units
                .iter()
                .position(|u| u.catalog.as_deref() == Some("critique"))
                .unwrap_or_else(|| panic!("{name}: a reviewed document: {ids:?}"));
            assert!(
                review > made + 1,
                "{name}: the review follows the count: {ids:?}"
            );
        } else {
            assert!(!ids.contains(&"measure-pages"), "{name}: {ids:?}");
        }
    }
}

/// M1 (DES-TEAMING-002 §14, §11.3): a launch naming `bug` runs the built-in preset. The PA's
/// `pa-scope` comes first; triage → reproduce → fix → verify keep their order; fix keeps the
/// retired-behaviour sweep instructions, the evidence-floor pin and the creator role; verify keeps
/// its `human_confirm_if` gate, pin and evaluator role. Floor fill may add steps by band (this rig's
/// PA answers nothing, so it floors at 100) but never reorders the preset's own.
#[test]
fn m1_bug_launches_the_preset_in_its_order_with_its_gates_and_pins() {
    let dir = tmp_dir("bug");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    rig.core.launch_run(spec("rbug", "bug", None)).unwrap();
    let units = units_of(&rig.core, "rbug");
    let all = rows("rbug", &units);
    assert_eq!(all[0].0, "pa-scope", "{all:?}");
    let own: Vec<_> = all
        .iter()
        .filter(|r| ["triage", "reproduce", "fix", "verify"].contains(&r.0.as_str()))
        .cloned()
        .collect();
    let floor = Some(EVIDENCE_FLOOR_PIN);
    let hci = r#"{"human_confirm_if":"verdict_not_pass"}"#;
    assert_eq!(
        own,
        vec![
            r("triage", "recon", "neutral", "auto", None),
            r("reproduce", "test", "neutral", "auto", None),
            r("fix", "build", "creator", "auto", floor),
            r("verify", "test", "evaluator", hci, floor),
        ],
        "{all:?}"
    );
    let fix = units.iter().find(|u| u.id == "rbug:fix").unwrap();
    assert!(fix.executes_code);
    assert!(fix
        .description
        .contains("Update every consumer of behaviour this fix retires or changes"));
}

/// M12 (DES-W7-M12, core#649): a launch naming `mcp-server` runs the built-in preset — the def's
/// ten phases in order under their own ids, each review keeping its specialist skill and raised
/// gate (security-review supplies the catalog's `security_review` slot), test on the evaluator
/// role (the bold cell), install-plan and install as Tool `run` steps with install gated
/// `consent_before`. The PA's `pa-scope` comes first; floor fill may add steps by band.
#[test]
fn m12_mcp_server_launches_the_preset_with_its_skills_gates_and_consent() {
    let dir = tmp_dir("mcp");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    rig.core
        .launch_run(spec("rmcp", "mcp-server", None))
        .unwrap();
    let units = units_of(&rig.core, "rmcp");
    let all = rows("rmcp", &units);
    assert_eq!(all[0].0, "pa-scope", "{all:?}");
    let own_ids = [
        "scope",
        "source-discovery",
        "design",
        "scaffold",
        "build",
        "test",
        "security-review",
        "observability-review",
        "install-plan",
        "install",
    ];
    let own: Vec<_> = all
        .iter()
        .filter(|r| own_ids.contains(&r.0.as_str()))
        .cloned()
        .collect();
    let f = Some(EVIDENCE_FLOOR_PIN);
    let h = r#"{"human_confirm":{"unconditional":false}}"#;
    let v = r#"{"human_confirm_if":"verdict_not_pass"}"#;
    assert_eq!(
        own,
        vec![
            r("scope", "recon", "neutral", h, None),
            r("source-discovery", "recon", "neutral", "auto", None),
            r("design", "recon", "neutral", h, None),
            r("scaffold", "build", "creator", "auto", f),
            r("build", "build", "creator", "auto", f),
            r("test", "test", "evaluator", v, f),
            r("security-review", "review", "evaluator", h, f),
            r("observability-review", "review", "evaluator", v, f),
            r("install-plan", "build", "neutral", "auto", None),
            r("install", "build", "neutral", "consent_before", None),
        ],
        "{all:?}"
    );
    let skill = |id: &str| {
        units
            .iter()
            .find(|u| u.id == format!("rmcp:{id}"))
            .and_then(|u| u.skill_ref.clone())
    };
    assert_eq!(
        skill("security-review").as_deref(),
        Some("wicked-garden-platform-security-engineer")
    );
    let security: Vec<_> = units
        .iter()
        .filter(|u| u.catalog.as_deref() == Some("security_review"))
        .map(|u| u.id.as_str())
        .collect();
    assert_eq!(security, ["rmcp:security-review"]);
    assert_eq!(
        skill("observability-review").as_deref(),
        Some("wicked-garden-qe-observability-test-engineer")
    );
    for id in ["scaffold", "build"] {
        let unit = units.iter().find(|u| u.id == format!("rmcp:{id}")).unwrap();
        assert_eq!(skill(id).as_deref(), Some("wicked-garden-mcp-scaffold"));
        assert_eq!(unit.catalog.as_deref(), Some("build"));
        assert!(unit.default_floor && !unit.worktree_guarded && !unit.pre_build_scope);
    }
    let test = units.iter().find(|u| u.id == "rmcp:test").unwrap();
    assert!(test.repo_checks_floor);
    let install = units.iter().find(|u| u.id == "rmcp:install").unwrap();
    assert_eq!(install.depends_on, vec!["install-plan".to_string()]);
}

/// X3 (operator ruling 2026-10-10): a launch naming `editor-plugin` runs the built-in preset — scope
/// and design gated, build on the creator with the editor-scaffold skill, test on the evaluator role
/// (the catalog's test entry) citing the engine's conformance record (the `conformance` Tool before it), security-review keeping the platform
/// specialist and its raised gate, install-plan and install as Tool `run` steps with install gated
/// `consent_before` on its dry run. The PA's `pa-scope` comes first.
#[test]
fn x3_editor_plugin_launches_the_preset_with_its_skills_gates_and_consent() {
    let dir = tmp_dir("editor");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    rig.core
        .launch_run(spec("redit", "editor-plugin", None))
        .unwrap();
    let units = units_of(&rig.core, "redit");
    let all = rows("redit", &units);
    assert_eq!(all[0].0, "pa-scope", "{all:?}");
    let own_ids = [
        "scope",
        "design",
        "build",
        "conformance",
        "test",
        "security-review",
        "install-plan",
        "install",
    ];
    let own: Vec<_> = all
        .iter()
        .filter(|r| own_ids.contains(&r.0.as_str()))
        .cloned()
        .collect();
    let f = Some(EVIDENCE_FLOOR_PIN);
    let h = r#"{"human_confirm":{"unconditional":false}}"#;
    let v = r#"{"human_confirm_if":"verdict_not_pass"}"#;
    assert_eq!(
        own,
        vec![
            r("scope", "recon", "neutral", h, None),
            r("design", "recon", "neutral", h, None),
            r("build", "build", "creator", "auto", f),
            r("conformance", "test", "neutral", "auto", None),
            r("test", "test", "evaluator", v, f),
            r("security-review", "review", "evaluator", h, f),
            r("install-plan", "build", "neutral", "auto", None),
            r("install", "build", "neutral", "consent_before", None),
        ],
        "{all:?}"
    );
    let skill = |id: &str| {
        units
            .iter()
            .find(|u| u.id == format!("redit:{id}"))
            .and_then(|u| u.skill_ref.clone())
    };
    for id in ["scope", "design", "build", "test"] {
        assert_eq!(
            skill(id).as_deref(),
            Some("wicked-garden-editor-scaffold"),
            "{id}"
        );
    }
    assert_eq!(
        skill("security-review").as_deref(),
        Some("wicked-garden-platform-security-engineer")
    );
    let security: Vec<_> = units
        .iter()
        .filter(|u| u.catalog.as_deref() == Some("security_review"))
        .map(|u| u.id.as_str())
        .collect();
    assert_eq!(security, ["redit:security-review"]);
    let install = units.iter().find(|u| u.id == "redit:install").unwrap();
    assert_eq!(install.depends_on, vec!["install-plan".to_string()]);
    // (DES-EDITOR-CONFORMANCE-HOST, e2e F18) The engine's own conformance Tool sits between build and
    // test, with the catalog's fixed command; test reviews after it.
    let conformance = units.iter().find(|u| u.id == "redit:conformance").unwrap();
    assert_eq!(conformance.catalog.as_deref(), Some("editor_conformance"));
    assert_eq!(
        conformance.tool_cmd.as_deref(),
        Some(
            &wicked_core::editor_conformance::CONFORMANCE_CMD
                .iter()
                .map(|a| a.to_string())
                .collect::<Vec<_>>()[..]
        )
    );
    assert_eq!(conformance.depends_on, vec!["build".to_string()]);
    let test = units.iter().find(|u| u.id == "redit:test").unwrap();
    assert_eq!(test.depends_on, vec!["conformance".to_string()]);
}

/// (DES-EDITOR-CONFORMANCE-HOST, e2e F18) No seat of the editor-plugin workflow is told to run the
/// conformance harness itself (no seat has a headless browser, so a review that demanded it could
/// never pass): build hands off to the engine's run, test cites the engine's record.
#[test]
fn editor_plugin_seats_never_run_the_conformance_harness() {
    let preset: serde_json::Value =
        serde_json::from_str(include_str!("../src/presets/editor-plugin.json")).unwrap();
    let steps = preset["steps"].as_array().unwrap();
    let ids: Vec<&str> = steps.iter().map(|s| s["id"].as_str().unwrap()).collect();
    let at = |id: &str| ids.iter().position(|i| *i == id).unwrap();
    assert!(
        at("build") < at("conformance") && at("conformance") < at("test"),
        "{ids:?}"
    );
    let conformance = &steps[at("conformance")];
    assert_eq!(conformance["catalog"], "editor_conformance");
    assert!(
        conformance.get("instructions").is_none(),
        "a Tool step needs no seat text"
    );
    for s in steps {
        let text = s["instructions"].as_str().unwrap_or("");
        assert!(
            !text.contains("conformance.py --pack")
                && !text.contains("harness against the delivered tree yourself"),
            "{} still tells its seat to run the harness: {text}",
            s["id"]
        );
    }
    let test = steps[at("test")]["instructions"].as_str().unwrap();
    assert!(
        test.contains("[editor conformance record]") && test.contains("Do not run"),
        "{test}"
    );
    let build = steps[at("build")]["instructions"].as_str().unwrap();
    assert!(
        build.contains("The engine runs the editor conformance cases"),
        "{build}"
    );
}

#[test]
fn editor_plugin_preset_branches_for_phase_plugins() {
    let preset: serde_json::Value =
        serde_json::from_str(include_str!("../src/presets/editor-plugin.json")).unwrap();
    for id in [
        "scope",
        "design",
        "build",
        "test",
        "security-review",
        "install-plan",
        "install",
    ] {
        let step = preset["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap();
        let text = step["instructions"].as_str().unwrap();
        let branch = text
            .split_once("If the brief says `Kind: phase plugin.`:")
            .unwrap_or_else(|| panic!("{id} has no phase plugin branch"))
            .1;
        for required in [
            "protocol 3",
            "plugins[]",
            "observe[]",
            "why",
            "install consent grants exactly those topics",
            "panels[]",
            "run.details",
            "r0-r5",
            "skills/editor-scaffold/refs/run-plugin.md",
            "scripts/editor/scaffold.py --kind run-plugin",
        ] {
            assert!(branch.contains(required), "{id} lacks {required}");
        }
    }
}

/// DES-EDITOR-PLUGIN-CONTRACT-001: the editor-plugin builder builds protocol 2 — the design names `protocol [1, 2]`
/// and the surfaces declaration, the build scaffolds on the template's protocol-2 plumbing, and the test judges the
/// protocol-2 conformance cases (13-16) too. Nothing in it still asks for a protocol-1-only editor.
#[test]
fn editor_plugin_preset_builds_protocol_2() {
    let preset: serde_json::Value =
        serde_json::from_str(include_str!("../src/presets/editor-plugin.json")).unwrap();
    let step = |id: &str| {
        preset["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .and_then(|s| s["instructions"].as_str())
            .unwrap_or_else(|| panic!("no `{id}` step"))
            .to_string()
    };
    let (design, build, test) = (step("design"), step("build"), step("test"));
    assert!(
        design.contains("protocol [1, 2]") && design.contains("surfaces declaration"),
        "{design}"
    );
    assert!(!design.contains("protocol [1],"), "{design}");
    assert!(
        build.contains("protocol-2 plumbing")
            && !build.contains("wicked.editor/1")
            && build.contains("data-wicked-save"),
        "{build}"
    );
    assert!(
        test.contains("0-16 and 18") && !test.contains("8-16") && !test.contains("case 7 and"),
        "{test}"
    );
}

/// (DES-DEMO-RECORD-001, core#1249) `demo` launches probe → plan → record → review: the probe and
/// the recorder are the engine's own Tools (no seat records), `plan` is the creator behind the plan
/// gate, `review` an evaluator behind the review gate; the plan writes `storyline.json` into the
/// run's only write root, `<demo root>/plan`. A demo launch without its demo root, or with a write
/// root over the Tools' directories, is refused.
#[test]
fn m9b_demo_launches_probe_plan_record_review() {
    if std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .is_none()
    {
        return; // a declared root needs a home to validate (core#640)
    }
    let dir = tmp_dir("demo");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    let demo = rig
        .core
        .list_presets(None)
        .unwrap()
        .into_iter()
        .find(|p| p.name == "demo")
        .expect("the built-in demo preset is listed");
    assert_eq!(
        (demo.scope.as_str(), demo.created_by.as_str()),
        ("global", "builtin")
    );
    let root = dir.join("demo-root");
    std::fs::create_dir_all(root.join("plan")).unwrap();
    std::fs::write(
        root.join("launch.json"),
        r#"{"app_origin":"http://127.0.0.1:5173","launch_path":"/","target":{"kind":"loopback_app"},"live_data_to_models":true}"#,
    )
    .unwrap();
    let root_s = root.to_string_lossy().into_owned();

    // Refused: no demo root; a write root over the whole root.
    let mut bare = spec("rdemo0", "demo", None);
    bare.problem = "Make a demo".into();
    assert!(rig.core.launch_run(bare).is_err(), "no demo root");
    let mut wide = spec("rdemo1", "demo", None);
    wide.problem = "Make a demo".into();
    wide.evidence_root = Some(root_s.clone());
    wide.extra_write_roots = vec![root_s.clone()];
    let e = rig.core.launch_run(wide).unwrap_err().to_string();
    assert!(e.contains("holds the demo root"), "{e}");

    let mut launch = spec("rdemo", "demo", None);
    launch.problem = "Make a demo of http://127.0.0.1:5173 for new users".into();
    launch.evidence_root = Some(root_s.clone());
    launch.extra_write_roots = vec![root.join("plan").to_string_lossy().into_owned()];
    rig.core.launch_run(launch).unwrap();
    let units = units_of(&rig.core, "rdemo");
    let hc = r#"{"human_confirm":{"unconditional":false}}"#;
    let got = |id: &str| {
        units
            .iter()
            .find(|u| u.id == format!("rdemo:{id}"))
            .unwrap_or_else(|| panic!("no `{id}` unit in {:?}", rows("rdemo", &units)))
    };
    let (probe, plan, record, review) = (got("probe"), got("plan"), got("record"), got("review"));
    assert_eq!(row("rdemo", plan), r("plan", "build", "creator", hc, None));
    assert_eq!(
        row("rdemo", review),
        r("review", "review", "evaluator", hc, None)
    );
    for (u, cmd) in [(probe, "probe"), (record, "record")] {
        assert_eq!(
            u.tool_cmd.as_deref(),
            Some(
                &[
                    "wicked-garden".to_string(),
                    "run".to_string(),
                    "scripts/demo/demo-record.mjs".to_string(),
                    cmd.to_string()
                ][..]
            ),
            "{} is the engine's own fixed command",
            u.id
        );
    }
    assert!(probe.ord < plan.ord && plan.ord < record.ord && record.ord < review.ord);
    assert_eq!(
        plan.required_deliverables,
        ["script.md", "chapters.json", "storyline.json"]
    );
    assert!(
        record.required_deliverables.is_empty(),
        "the receipt is the record step's floor"
    );
    assert!(plan.description.contains("`plan`") && review.description.contains("`review`"));
    let view = rig
        .core
        .sessions_detail()
        .unwrap()
        .into_iter()
        .find(|v| v.session.id == "rdemo")
        .unwrap();
    assert_eq!(
        view.session
            .team_plan
            .expect("a preset launch is a team plan")
            .preset
            .as_deref(),
        Some("demo")
    );
}

/// Arm the hermetic emit spool (core#311) before `main`.
///
/// Also puts a stub `wicked-garden` first on `PATH`: the demo presets' Tool steps name it, and the
/// launch's tool preflight must find it (a CI runner has no garden installed). Nothing here runs it.
///
/// SAFETY (`ctor(unsafe)`): runs before `main` on one thread and only touches the filesystem and
/// process env vars via the std API — no allocator setup, no threads, no panics across the FFI
/// boundary.
#[ctor::ctor(unsafe)]
fn arm_hermetic_emit_spool() {
    wicked_apps_core::emit::hermetic_test_spool();
    let bin = std::env::temp_dir().join(format!("wicked-core-presets-bin-{}", std::process::id()));
    if std::fs::create_dir_all(&bin).is_ok() {
        let stub = bin.join(if cfg!(windows) {
            "wicked-garden.cmd"
        } else {
            "wicked-garden"
        });
        if std::fs::write(
            &stub,
            if cfg!(windows) {
                "@exit /b 0\r\n"
            } else {
                "#!/bin/sh\nexit 0\n"
            },
        )
        .is_ok()
        {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755));
            }
            let mut paths = vec![bin];
            paths.extend(std::env::split_paths(
                &std::env::var_os("PATH").unwrap_or_default(),
            ));
            if let Ok(joined) = std::env::join_paths(paths) {
                std::env::set_var("PATH", joined);
            }
        }
    }
}

/// DES-learn-workflow: a launch naming `learn` runs the built-in preset — scope gated, research and
/// synthesize ungated neutral `understand` steps, the walkthrough behind an UNCONDITIONAL human gate
/// (the chat walkthrough the engagement dial can never skip), author on the creator `build` entry
/// (evidence floor), review on the evaluator `review` entry. Every step runs `wicked-garden-learn`.
#[test]
fn learn_launches_the_preset_with_its_skill_and_the_unconditional_walkthrough() {
    let dir = tmp_dir("learn");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    rig.core.launch_run(spec("rlearn", "learn", None)).unwrap();
    let units = units_of(&rig.core, "rlearn");
    let all = rows("rlearn", &units);
    assert_eq!(all[0].0, "pa-scope", "{all:?}");
    let own_ids = [
        "scope",
        "research",
        "synthesize",
        "walkthrough",
        "author",
        "review",
    ];
    let own: Vec<_> = all
        .iter()
        .filter(|r| own_ids.contains(&r.0.as_str()))
        .cloned()
        .collect();
    let f = Some(EVIDENCE_FLOOR_PIN);
    let h = r#"{"human_confirm":{"unconditional":false}}"#;
    let hu = r#"{"human_confirm":{"unconditional":true}}"#;
    assert_eq!(
        own,
        vec![
            r("scope", "recon", "neutral", h, None),
            r("research", "recon", "neutral", "auto", None),
            r("synthesize", "recon", "neutral", "auto", None),
            r("walkthrough", "recon", "neutral", hu, None),
            r("author", "build", "creator", "auto", f),
            r("review", "review", "evaluator", h, f),
        ],
        "{all:?}"
    );
    for id in own_ids {
        let u = units
            .iter()
            .find(|u| u.id == format!("rlearn:{id}"))
            .unwrap_or_else(|| panic!("{id} in {all:?}"));
        assert_eq!(u.skill_ref.as_deref(), Some("wicked-garden-learn"), "{id}");
    }
    let author = units.iter().find(|u| u.id == "rlearn:author").unwrap();
    assert_eq!(author.depends_on, vec!["walkthrough".to_string()]);
}

/// crew#1157: a launch naming `analyze` runs the built-in preset as ONE read-only unit — the
/// `answer` step on the neutral `understand` entry behind the unconditional turn gate, the
/// `wicked-garden-search` skill, no pin — with no PA scope step (no creator), so a one-seat roster
/// launches it and nothing else is planned.
#[test]
fn analyze_launches_one_read_only_answer_unit_on_one_seat() {
    let dir = tmp_dir("analyze");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn(&db);
    let mut one_seat = spec("ranalyze", "analyze", None);
    one_seat.clis = vec![cli("a")];
    rig.core.launch_run(one_seat).unwrap();
    let units = units_of(&rig.core, "ranalyze");
    let hu = r#"{"human_confirm":{"unconditional":true}}"#;
    assert_eq!(
        rows("ranalyze", &units),
        vec![r("answer", "recon", "neutral", hu, None)]
    );
    let u = &units[0];
    assert!(!u.executes_code, "analyze is read-only");
    assert!(u.worktree_guarded);
    assert_eq!(u.skill_ref.as_deref(), Some("wicked-garden-search"));
}

/// One gap preset's expectation: name, is a creator plan, its authored rows, each step's skill.
type GapCase = (
    &'static str,
    bool,
    Vec<(String, String, String, String, Option<String>)>,
    &'static [(&'static str, Option<&'static str>)],
);

/// Workflow-catalog gap fills: each new built-in launches and plans its own steps, in order, on
/// existing catalog entries and garden skills. `docs` and `test-plan` write with a `build` step (it
/// executes code, so the evidence floor applies and crew's launch defaults to delivering the PR), so
/// the PA rates them first (`pa-scope`), the floor adds its planning rungs, review and security
/// review, and their check is an independent evaluator held for a person when it does not pass.
/// `validate-docs` and `test-analysis` have no creator: read-only, no PA scope, nothing executes code.
#[test]
fn catalog_gap_presets_launch_and_plan_their_steps() {
    let hif = r#"{"human_confirm_if":"verdict_not_pass"}"#;
    let cases: [GapCase; 4] = [
        (
            "docs",
            true,
            vec![
                r("scope", "recon", "neutral", "auto", None),
                r(
                    "write",
                    "build",
                    "creator",
                    "auto",
                    Some(EVIDENCE_FLOOR_PIN),
                ),
                r("check", "review", "evaluator", hif, None),
            ],
            &[
                ("scope", Some("wicked-garden-engineering")),
                ("write", Some("wicked-garden-engineering")),
                ("check", None),
            ],
        ),
        (
            "test-plan",
            true,
            vec![
                // (DES-CATALOG-002 §3.2) test-analysis's analyze is Plan tests' first stage.
                r("analyze", "recon", "neutral", "auto", None),
                r("recon", "recon", "neutral", "auto", None),
                r("plan", "build", "creator", "auto", Some(EVIDENCE_FLOOR_PIN)),
                r("check", "review", "evaluator", hif, None),
            ],
            &[
                ("analyze", Some("wicked-garden-qe")),
                ("recon", Some("wicked-garden-qe-test-strategist")),
                ("plan", Some("wicked-garden-qe-test-strategist")),
                ("check", Some("wicked-garden-qe-risk-assessor")),
            ],
        ),
        (
            "validate-docs",
            false,
            vec![
                r("claims", "recon", "neutral", "auto", None),
                r("verify", "review", "evaluator", "auto", None),
            ],
            &[("claims", Some("wicked-garden-search")), ("verify", None)],
        ),
        (
            "test-analysis",
            false,
            vec![
                r("analyze", "recon", "neutral", "auto", None),
                r("verify", "review", "evaluator", "auto", None),
            ],
            &[("analyze", Some("wicked-garden-qe")), ("verify", None)],
        ),
    ];
    for (name, creator, want, skills) in cases {
        let dir = tmp_dir(name);
        let db = dir.join("estate.db").to_str().unwrap().to_string();
        let rig = spawn(&db);
        let run = format!("r{}", name.replace('-', ""));
        rig.core.launch_run(spec(&run, name, None)).unwrap();
        // The whole plan, not its first committed units: a read the actor is too busy to answer
        // between commands reads the last committed state (`read_model::QUIET_BUDGET`), which on
        // a slow runner can be a plan still landing. A creator plan adds six engine rows (below).
        let planned = want.len() + if creator { 6 } else { 0 };
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut units = units_of(&rig.core, &run);
        while units.len() < planned && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
            units = units_of(&rig.core, &run);
        }
        let all = rows(&run, &units);
        assert_eq!(
            all.first().map(|r| r.0 == "pa-scope"),
            Some(creator),
            "{name}: {all:?}"
        );
        // The WHOLE plan, literally (codex r1/r2): the engine's own rows of a creator plan (the PA
        // scope first, the floor's planning rungs this rig's silent PA floors at 100) are pinned
        // with their kind, role, gate and pin, never filtered.
        let mut whole = Vec::new();
        if creator {
            let n = want.len();
            whole.push(r("pa-scope", "recon", "neutral", "auto", None));
            whole.extend(want[..n - 2].iter().cloned());
            whole.push(r("test_plan", "test", "neutral", "auto", None));
            whole.push(r("design", "recon", "neutral", "auto", None));
            whole.push(r("architecture", "recon", "neutral", "auto", None));
            whole.push(want[n - 2].clone());
            // The writer is a code-work `build` step, so the floor adds its diff-floored review and
            // security review at this band.
            let f = Some(EVIDENCE_FLOOR_PIN);
            whole.push(r("review", "review", "evaluator", "auto", f));
            whole.push(want[n - 1].clone());
            whole.push(r("security_review", "review", "evaluator", "auto", f));
        } else {
            whole.extend(want.iter().cloned());
        }
        assert_eq!(all, whole, "{name}");
        // Only the creator (`build`, so the run delivers its PR by default) executes code.
        for u in &units {
            assert!(u.tool_cmd.is_none(), "{name}: {} is an agent step", u.id);
            let writer = u.id.ends_with(":write") || u.id.ends_with(":plan");
            assert_eq!(u.executes_code, writer, "{name}: {}", u.id);
        }
        // The check depends on what it judges, exactly; the docs check also reads the scope's FILES:
        // list and the test-plan check the recon's risk ranking, so each depends on that step too
        // (only direct dependencies are injected).
        let check = want.last().unwrap();
        let u = units
            .iter()
            .find(|u| u.id == format!("{run}:{}", check.0))
            .unwrap();
        let prev = want[want.len() - 2].0.clone();
        let deps = match name {
            "docs" => vec!["scope".to_string(), prev],
            "test-plan" => vec!["recon".to_string(), prev],
            _ => vec![prev],
        };
        assert_eq!(u.depends_on, deps, "{name}:{}", check.0);
        for (id, skill) in skills {
            let u = units
                .iter()
                .find(|u| u.id == format!("{run}:{id}"))
                .unwrap_or_else(|| panic!("{name}:{id} in {all:?}"));
            assert_eq!(u.skill_ref.as_deref(), *skill, "{name}:{id}");
        }
        let steps = wicked_core::builtin_presets()
            .into_iter()
            .find(|(n, _)| *n == name)
            .unwrap()
            .1;
        let plan = wicked_core::PlanSteps {
            steps,
            ..Default::default()
        };
        assert_eq!(plan.has_creator(), creator, "{name}");
        assert_eq!(
            wicked_core::builtin_preset_descriptor(name).map(|d| d.use_when.len() >= 2),
            Some(true),
            "{name} is described for the picker"
        );
    }
}

/// (CJ13, fold 26) A review-change review's recommendation is its deliverable, not a failed step: a
/// reviewer that correctly recommends `reject` wrote `VERDICT: FAIL`, and the run held at an
/// escalation offering retry before the semantic check and the judge ran. The preset says the
/// recommendation is a separate `RECOMMENDATION:` line and that the verdict judges the review itself,
/// so approve, conditions and reject all complete the review.
#[test]
fn review_change_verdict_judges_the_review_not_the_change() {
    let builtins = wicked_core::builtin_presets();
    let steps = &builtins
        .iter()
        .find(|(n, _)| *n == "review-change")
        .expect("review-change is built in")
        .1;
    let text = |id: &str| {
        steps
            .iter()
            .find(|s| s.id == id)
            .and_then(|s| s.instructions.clone())
            .unwrap_or_else(|| panic!("review-change/{id} has instructions"))
    };
    let review = text("review");
    for needle in [
        "`RECOMMENDATION: approve`",
        "`RECOMMENDATION: reject`",
        "never its verdict: a reject is a review done properly",
        "PASS when you read the whole change and every finding holds at file:line, whatever you recommend",
    ] {
        assert!(review.contains(needle), "review step lacks {needle:?}: {review}");
    }
    let semantic = text("semantic");
    assert!(
        semantic
            .contains("a well-founded reject is a PASS, and the verdict never judges the change"),
        "semantic step: {semantic}"
    );
    for (id, s) in [("review", &review), ("semantic", &semantic)] {
        assert!(!s.contains('\n'), "{id}: single-line by pty contract");
    }
}

/// The built-in workflows that keep a result and author no reviewer, as a lowest-risk launch plans
/// them: the floor's `critique` is the only step added after the PA's `pa-scope`.
const KEPT_RESULTS: [(&str, &[&str]); 6] = [
    (
        "capture-learnings",
        &["pa-scope", "churn", "hotspots", "capture", "critique"],
    ),
    (
        "demo-human-review",
        &["pa-scope", "probe", "plan", "critique", "record"],
    ),
    (
        "interactive-chat",
        &[
            "pa-scope",
            "understand",
            "revise",
            "measure-pages",
            "critique",
        ],
    ),
    (
        "interactive-draft",
        &["pa-scope", "draft", "measure-pages", "critique"],
    ),
    ("interactive-edit", &["pa-scope", "edit", "critique"]),
    (
        "steering-author",
        &["pa-scope", "analyze", "propose", "critique"],
    ),
];

fn ids_of(run: &str, units: &[WorkUnit]) -> Vec<String> {
    rows(run, units).into_iter().map(|r| r.0).collect()
}

/// A result that is kept is reviewed at any risk: each of the six, a saved copy of it, and its
/// preview plan the same steps, reviewer included. Reduced assurance, the person's own opt-in,
/// still plans the workflow without the review.
#[test]
fn a_kept_result_is_reviewed_at_the_lowest_risk() {
    let dir = tmp_dir("kept");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn_low_risk(&db);
    let launch = |run: &str, workflow: &str, reduced: bool| {
        let mut s = spec(run, workflow, None);
        s.reduced_assurance = reduced;
        rig.core.launch_run(s).unwrap();
        ids_of(run, &units_of(&rig.core, run))
    };
    for (ix, (name, want)) in KEPT_RESULTS.iter().enumerate() {
        let steps = wicked_core::builtin_presets()
            .into_iter()
            .find(|(n, _)| n == name)
            .unwrap()
            .1;
        let preview = rig
            .core
            .preview_plan(
                wicked_core::PlanSteps {
                    steps: steps.clone(),
                    ..Default::default()
                },
                None,
                None,
                None,
                HumanConfirm::None,
            )
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let shown: Vec<&str> = preview.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(shown, *want, "{name}: the preview shows the review");

        // A demo launch needs a recording folder prepared by its launcher; its preview is above.
        if *name == "demo-human-review" {
            continue;
        }
        let run = format!("rk{ix}");
        assert_eq!(launch(&run, name, false), *want, "{name}");
        let units = units_of(&rig.core, &run);
        let review = units
            .iter()
            .find(|u| u.catalog.as_deref() == Some("critique"))
            .unwrap();
        assert_eq!(row(&run, review).2, "evaluator", "{name}");

        let copy = format!("my-{name}");
        put(&rig.core, &copy, None, steps);
        assert_eq!(
            launch(&format!("rc{ix}"), &copy, false),
            *want,
            "{name}: a saved copy"
        );

        let without: Vec<&str> = want.iter().copied().filter(|s| *s != "critique").collect();
        assert_eq!(
            launch(&format!("rr{ix}"), name, true),
            without,
            "{name}: reduced assurance"
        );
    }
}

/// A person's own workflow that keeps a result is reviewed too; a read-only chat gets no reviewer.
#[test]
fn an_own_workflow_is_reviewed_and_a_read_only_chat_is_not() {
    let dir = tmp_dir("own");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn_low_risk(&db);
    put(
        &rig.core,
        "my-letter",
        None,
        vec![
            step("understand", "read", &[]),
            step("produce", "letter", &["read"]),
        ],
    );
    rig.core
        .launch_run(spec("rown", "my-letter", None))
        .unwrap();
    assert_eq!(
        ids_of("rown", &units_of(&rig.core, "rown")),
        ["pa-scope", "read", "letter", "critique"]
    );
    rig.core.launch_run(spec("rchat", "chat", None)).unwrap();
    let chat = units_of(&rig.core, "rchat");
    assert!(
        rows("rchat", &chat).iter().all(|r| r.2 != "evaluator"),
        "{:?}",
        rows("rchat", &chat)
    );
}

/// "build, review, build again": the second change is reviewed too, in a person's own workflow and in
/// its preview. Reduced assurance plans it as written.
#[test]
fn a_change_after_the_review_is_reviewed_again() {
    let dir = tmp_dir("late");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn_low_risk(&db);
    let steps = vec![
        step("produce", "draft", &[]),
        step("critique", "check", &["draft"]),
        step("produce", "redraft", &["check"]),
    ];
    let want = ["pa-scope", "draft", "check", "redraft", "critique"];
    let preview = rig
        .core
        .preview_plan(
            wicked_core::PlanSteps {
                steps: steps.clone(),
                ..Default::default()
            },
            None,
            None,
            None,
            HumanConfirm::None,
        )
        .unwrap();
    let shown: Vec<&str> = preview.steps.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(shown, want);
    put(&rig.core, "my-redraft", None, steps);
    rig.core
        .launch_run(spec("rlate", "my-redraft", None))
        .unwrap();
    assert_eq!(ids_of("rlate", &units_of(&rig.core, "rlate")), want);
    let mut reduced = spec("rlatered", "my-redraft", None);
    reduced.reduced_assurance = true;
    rig.core.launch_run(reduced).unwrap();
    assert_eq!(
        ids_of("rlatered", &units_of(&rig.core, "rlatered")),
        want[..4]
    );
}

#[test]
fn a_reduced_redraft_observes_the_minimum_without_adding_review_to_chat() {
    let dir = tmp_dir("required-redraft");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let rig = spawn_low_risk(&db);
    put(
        &rig.core,
        "required-redraft",
        None,
        vec![
            step("produce", "draft", &[]),
            step("critique", "check", &["draft"]),
            step("produce", "redraft", &["check"]),
        ],
    );
    rig.core.set_review_minimum(true, 0, "admin", None).unwrap();
    let mut reduced = spec("rrequired", "required-redraft", None);
    reduced.reduced_assurance = true;
    rig.core.launch_run(reduced).unwrap();
    assert_eq!(
        ids_of("rrequired", &units_of(&rig.core, "rrequired")),
        ["pa-scope", "draft", "check", "redraft", "critique"]
    );
    let mut read = spec("rread", "chat", None);
    read.reduced_assurance = true;
    rig.core.launch_run(read).unwrap();
    let chat = units_of(&rig.core, "rread");
    assert!(rows("rread", &chat).iter().all(|r| r.2 != "evaluator"));
}

/// A run saved before the rule keeps its plan: its state says nothing about the last writer.
#[test]
fn a_run_started_before_the_rule_is_not_held_to_it() {
    let mut now = serde_json::to_value(wicked_core::TeamPlanState {
        requires_evaluator: true,
        reviews_last_write: true,
        ..Default::default()
    })
    .unwrap();
    assert!(now
        .as_object_mut()
        .unwrap()
        .remove("reviews_last_write")
        .is_some());
    let old: wicked_core::TeamPlanState = serde_json::from_value(now).unwrap();
    assert_eq!(
        (old.requires_evaluator, old.reviews_last_write),
        (true, false)
    );
}

/// The answer is stored with the run at launch, so a run keeps the plan it started with across a
/// restart: the review of a full launch, and its absence on a reduced one.
#[test]
fn a_running_job_keeps_its_plan_across_a_restart() {
    let dir = tmp_dir("kept-restart");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let read = |rig: &Rig, run: &str| {
        let ids = ids_of(run, &units_of(&rig.core, run));
        let owed = rig
            .core
            .sessions_detail()
            .unwrap()
            .into_iter()
            .find(|v| v.session.id == run)
            .and_then(|v| v.session.team_plan)
            .expect("a plan launch keeps its plan state")
            .requires_evaluator;
        (ids, owed)
    };
    let before = {
        let rig = spawn_low_risk(&db);
        rig.core
            .launch_run(spec("rfull", "interactive-edit", None))
            .unwrap();
        let mut reduced = spec("rred", "interactive-edit", None);
        reduced.reduced_assurance = true;
        rig.core.launch_run(reduced).unwrap();
        [read(&rig, "rfull"), read(&rig, "rred")]
    };
    assert_eq!(before[0].0, ["pa-scope", "edit", "critique"]);
    assert_eq!(before[1].0, ["pa-scope", "edit"]);
    assert_eq!((before[0].1, before[1].1), (true, false));
    std::thread::sleep(Duration::from_millis(300));
    let rig = spawn_low_risk(&db);
    assert_eq!([read(&rig, "rfull"), read(&rig, "rred")], before);
}
