// Fast-path SessionStarted (actor.rs Command::LaunchRun) is exercised by all tests (core.launch_run).
// Sync-path SessionStarted (pipeline::pre_distribute with !session_already_started) is exercised by
// tests that call the sync operator API directly.

use std::sync::Arc;
use std::time::{Duration, Instant};

use wicked_core::{
    Core, CoreEvent, EntityMode, HumanConfirm, HumanDecision, LaunchSpec, StepInput, StepOutput,
    StepRunner, StepStatus,
};
use wicked_council::types::{Category, Confidence, Dispatcher, InputMode, Vote};
use wicked_council::{AgenticCli, CouncilTask};

// ── Shared helpers ───────────────────────────────────────────────────────────────────────────────

fn db_path(name: &str) -> String {
    let dir =
        std::env::temp_dir().join(format!("wicked-core-evfound-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("estate.db").to_str().unwrap().to_string()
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

/// Votes with recommendation "1". No council routes a unit since core#590 S5; kept as the
/// engine's injected dispatcher seam.
struct NumericDispatcher;
impl Dispatcher for NumericDispatcher {
    fn dispatch(&self, c: &AgenticCli, _: &CouncilTask) -> Option<Vote> {
        Some(Vote {
            cli: c.key.clone(),
            recommendation: "1".into(),
            top_risk: "none".into(),
            change_my_mind: "no".into(),
            disqualifier: None,
            confidence: Confidence::default(),
            provenance: "numeric".into(),
        })
    }
}

/// Abstains (None) — a council handed this dispatcher could never reach a quorum.
struct NullDispatcher;
impl Dispatcher for NullDispatcher {
    fn dispatch(&self, _: &AgenticCli, _: &CouncilTask) -> Option<Vote> {
        None
    }
}

/// Fails every unit immediately (simulates a CLI worker crash/error).
struct FailRunner;
impl StepRunner for FailRunner {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        StepOutput {
            run_id: i.run_id.clone(),
            unit_ix: i.unit_ix,
            attempt: i.attempt,
            output: "subprocess exited with code 1".into(),
            status: StepStatus::Failed,
            usage: None,
            files: vec![],
            tools: Vec::new(),
            governed: false,
        }
    }
}

/// Completes every unit immediately with Ok status.
struct OkRunner;
impl StepRunner for OkRunner {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        StepOutput {
            run_id: i.run_id.clone(),
            unit_ix: i.unit_ix,
            attempt: i.attempt,
            output: "ok".into(),
            status: StepStatus::Ok,
            usage: None,
            files: vec![],
            tools: Vec::new(),
            governed: false,
        }
    }
}

/// Drain events until a terminal event for `session` is observed (Completed/Failed/Cancelled/
/// AwaitingHuman) or the deadline expires. Returns all collected events including the terminal one.
fn drain_until_terminal(
    events: &std::sync::mpsc::Receiver<CoreEvent>,
    session: &str,
) -> Vec<CoreEvent> {
    let mut collected = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .unwrap_or(Duration::ZERO);
        if remaining.is_zero() {
            break;
        }
        match events.recv_timeout(remaining.min(Duration::from_millis(500))) {
            Ok(ev) => {
                let terminal = matches!(&ev,
                    CoreEvent::SessionCompleted { session: s } if s == session)
                    || matches!(&ev,
                    CoreEvent::SessionFailed { session: s, .. } if s == session)
                    || matches!(&ev,
                    CoreEvent::RunCancelled { session: s, .. } if s == session)
                    || matches!(&ev,
                    CoreEvent::AwaitingHuman { session: s, .. } if s == session);
                collected.push(ev);
                if terminal {
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
        }
    }
    collected
}

/// Data extracted from a `SessionStarted` event.
struct SessionStartedData<'a> {
    #[allow(dead_code)]
    session: &'a String,
    #[allow(dead_code)]
    problem: &'a String,
    workflow_id: &'a Option<String>,
    cli_count: u32,
    governed: bool,
    entity_mode: &'a String,
}

/// Extract all `SessionStarted` events for a given session from the collected event list.
fn session_started_for<'a>(events: &'a [CoreEvent], session: &str) -> Vec<SessionStartedData<'a>> {
    events
        .iter()
        .filter_map(|e| {
            if let CoreEvent::SessionStarted {
                session: s,
                problem,
                workflow_id,
                cli_count,
                governed,
                entity_mode,
                ..
            } = e
            {
                if s == session {
                    return Some(SessionStartedData {
                        session: s,
                        problem,
                        workflow_id,
                        cli_count: *cli_count,
                        governed: *governed,
                        entity_mode,
                    });
                }
            }
            None
        })
        .collect()
}

fn spec(session_id: &str, clis: Vec<AgenticCli>) -> LaunchSpec {
    LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "Do step one. Do step two.".into(),
        clis,
        entity_mode: EntityMode::Shared,
        session_id: session_id.into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        workflow: None,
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

// ── SessionStarted tests ─────────────────────────────────────────────────────────────────────────

/// A file-backed store enables in-process governance (governed=true); :memory: does not.
#[test]
fn session_started_carries_governance_flag() {
    // Governed — real file-backed store.
    let core_gov = Core::spawn_with_engine(
        db_path("gov"),
        Arc::new(NumericDispatcher),
        Arc::new(OkRunner),
    );
    let ev_gov = core_gov.subscribe();
    core_gov
        .launch_run(spec("gov-sess", vec![cli("a")]))
        .expect("launch governed");
    let collected_gov = drain_until_terminal(&ev_gov, "gov-sess");
    let gov_events = session_started_for(&collected_gov, "gov-sess");
    assert_eq!(gov_events.len(), 1, "exactly one SessionStarted");
    assert!(
        gov_events[0].governed,
        "governed=true when using a file-backed estate store"
    );

    // Ungoverned — :memory: store.
    let core_mem = Core::spawn_with_engine(
        ":memory:".to_string(),
        Arc::new(NumericDispatcher),
        Arc::new(OkRunner),
    );
    let ev_mem = core_mem.subscribe();
    core_mem
        .launch_run(spec("mem-sess", vec![cli("a")]))
        .expect("launch ungoverned");
    let collected_mem = drain_until_terminal(&ev_mem, "mem-sess");
    let mem_events = session_started_for(&collected_mem, "mem-sess");
    assert_eq!(mem_events.len(), 1, "exactly one SessionStarted");
    assert!(
        !mem_events[0].governed,
        "governed=false when using :memory: store"
    );
}

/// cli_count in the event equals the number of CLIs in the launch spec.
#[test]
fn session_started_cli_count_matches_spec() {
    let core = Core::spawn_with_engine(
        db_path("clicount"),
        Arc::new(NumericDispatcher),
        Arc::new(OkRunner),
    );
    let ev = core.subscribe();
    core.launch_run(LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "Do step one. Do step two.".into(),
        clis: vec![cli("a"), cli("b"), cli("c")],
        entity_mode: EntityMode::Shared,
        session_id: "clicount-sess".into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        workflow: None,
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
    })
    .expect("launch");
    let collected = drain_until_terminal(&ev, "clicount-sess");
    let started = session_started_for(&collected, "clicount-sess");
    assert_eq!(started.len(), 1);
    assert_eq!(
        started[0].cli_count, 3,
        "cli_count == number of CLIs in the spec"
    );
}

/// entity_mode is serialized correctly for both Shared and Isolated.
#[test]
fn session_started_entity_mode_is_serialized() {
    // Shared
    let core = Core::spawn_with_engine(
        db_path("emshared"),
        Arc::new(NumericDispatcher),
        Arc::new(OkRunner),
    );
    let ev = core.subscribe();
    core.launch_run(LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "Do step one.".into(),
        clis: vec![cli("a")],
        entity_mode: EntityMode::Shared,
        session_id: "em-shared".into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        workflow: None,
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
    })
    .expect("launch shared");
    let collected = drain_until_terminal(&ev, "em-shared");
    let started = session_started_for(&collected, "em-shared");
    assert_eq!(started[0].entity_mode, "shared");

    // Isolated
    let core2 = Core::spawn_with_engine(
        db_path("emisolated"),
        Arc::new(NumericDispatcher),
        Arc::new(OkRunner),
    );
    let ev2 = core2.subscribe();
    core2
        .launch_run(LaunchSpec {
            scope: None,
            base_ref: None,
            project_id: None,
            problem: "Do step one.".into(),
            clis: vec![cli("a")],
            entity_mode: EntityMode::Isolated,
            session_id: "em-isolated".into(),
            human_confirm: HumanConfirm::None,
            auto_deliver: false,
            repo_ref: None,
            workflow: None,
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
        })
        .expect("launch isolated");
    let collected2 = drain_until_terminal(&ev2, "em-isolated");
    let started2 = session_started_for(&collected2, "em-isolated");
    assert_eq!(started2[0].entity_mode, "isolated");
}

/// workflow_id is None for a free-text (no workflow) run.
#[test]
fn session_started_workflow_id_is_none_for_free_text() {
    let core = Core::spawn_with_engine(
        db_path("wfnone"),
        Arc::new(NumericDispatcher),
        Arc::new(OkRunner),
    );
    let ev = core.subscribe();
    core.launch_run(LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "Do step one. Do step two.".into(),
        clis: vec![cli("a")],
        entity_mode: EntityMode::Shared,
        session_id: "wf-none-sess".into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        workflow: None, // free-text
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
    })
    .expect("launch");
    let collected = drain_until_terminal(&ev, "wf-none-sess");
    let started = session_started_for(&collected, "wf-none-sess");
    assert_eq!(started.len(), 1);
    assert!(
        started[0].workflow_id.is_none(),
        "workflow_id must be None for a free-text run, got: {:?}",
        started[0].workflow_id
    );
}

// ── UnitPlanned tests ────────────────────────────────────────────────────────────────────────────

/// A custom workflow with Creator+Auto and Evaluator+HumanConfirm phases emits UnitPlanned events
/// carrying the correct role and gate values.
#[test]
fn unit_planned_role_and_gate_from_phase_def() {
    let core = Core::spawn_with_engine(
        db_path("rolegate"),
        Arc::new(NumericDispatcher),
        Arc::new(OkRunner),
    );

    // Register a minimal two-phase workflow: creator (Auto) then evaluator (HumanConfirm).
    // GateSpec serializes with external tagging: "auto" for Auto, {"human_confirm": {...}} for HumanConfirm.
    let def_json = r#"{
        "id": "test-rolegate",
        "phases": [
            {
                "id": "create",
                "kind": "build",
                "gate": "auto",
                "role": "creator"
            },
            {
                "id": "evaluate",
                "kind": "review",
                "gate": {"human_confirm": {"unconditional": false}},
                "role": "evaluator",
                "depends_on": ["create"]
            }
        ]
    }"#;
    core.register_workflow(def_json).expect("register workflow");

    let ev = core.subscribe();
    core.launch_run(LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "Build the feature then review it.".into(),
        clis: vec![cli("a"), cli("b")],
        entity_mode: EntityMode::Shared,
        session_id: "rolegate-sess".into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        workflow: Some("test-rolegate".into()),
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
    })
    .expect("launch");

    // UnitPlanned events are emitted during planning (before execution), so they arrive before any
    // AwaitingHuman. Drain until the HumanConfirm gate fires (AwaitingHuman) or session completes.
    let collected = drain_until_terminal(&ev, "rolegate-sess");

    let planned: Vec<_> = collected
        .iter()
        .filter_map(|e| {
            if let CoreEvent::UnitPlanned {
                session,
                ord,
                role,
                gate,
                ..
            } = e
            {
                if session == "rolegate-sess" {
                    return Some((*ord, role.as_str(), gate.as_str()));
                }
            }
            None
        })
        .collect();

    assert_eq!(
        planned.len(),
        2,
        "two UnitPlanned events for the two phases, got: {planned:?}"
    );

    let (_, role0, gate0) = planned[0];
    assert_eq!(role0, "creator", "first phase is creator");
    assert_eq!(gate0, "auto", "first phase gate is auto");

    let (_, role1, gate1) = planned[1];
    assert_eq!(role1, "evaluator", "second phase is evaluator");
    assert_eq!(gate1, "human_confirm", "second phase gate is human_confirm");
}

/// A phase with skill_ref carries it into UnitPlanned; has_validator_pin reflects the validator state.
#[test]
fn unit_planned_skill_ref_and_has_validator_pin() {
    let core = Core::spawn_with_engine(
        db_path("skillref"),
        Arc::new(NumericDispatcher),
        Arc::new(OkRunner),
    );

    // Phase with skill_ref but no validator_pin → has_validator_pin: false.
    let def_json = r#"{
        "id": "test-skillref",
        "phases": [
            {
                "id": "work",
                "kind": "build",
                "gate": "auto",
                "skill_ref": "wicked-testing-acceptance"
            }
        ]
    }"#;
    core.register_workflow(def_json).expect("register workflow");

    let ev = core.subscribe();
    core.launch_run(LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "Do the work.".into(),
        clis: vec![cli("a")],
        entity_mode: EntityMode::Shared,
        session_id: "skillref-sess".into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        workflow: Some("test-skillref".into()),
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
    })
    .expect("launch");

    let collected = drain_until_terminal(&ev, "skillref-sess");

    let planned: Vec<_> = collected
        .iter()
        .filter_map(|e| {
            if let CoreEvent::UnitPlanned {
                session,
                skill_ref,
                has_validator_pin,
                ..
            } = e
            {
                if session == "skillref-sess" {
                    return Some((skill_ref.clone(), *has_validator_pin));
                }
            }
            None
        })
        .collect();

    assert_eq!(planned.len(), 1, "one UnitPlanned");
    let (skill_ref, has_pin) = &planned[0];
    assert_eq!(
        skill_ref.as_deref(),
        Some("wicked-testing-acceptance"),
        "skill_ref carried from phase def"
    );
    assert!(
        !has_pin,
        "has_validator_pin=false when no validator is pinned"
    );
}

/// A Tool-executor phase produces executor_type="tool" in UnitPlanned.
#[test]
fn unit_planned_executor_type_is_tool_for_tool_phases() {
    let core = Core::spawn_with_engine(
        db_path("toolexec"),
        Arc::new(NumericDispatcher),
        Arc::new(OkRunner),
    );

    // Phase with a Tool executor — bypasses the council. The tool is a no-op: the test reads
    // only the planned executor type, and a real `cargo test` here ran the whole workspace's suite
    // again in the test's working directory (the repository itself), into the same target dir,
    // relinking test binaries while the outer `cargo test` was executing them (a floor saw
    // "could not execute process … Permission denied" on a random test binary).
    let def_json = r#"{
        "id": "test-toolexec",
        "phases": [
            {
                "id": "run-tests",
                "kind": "test",
                "gate": "auto",
                "executor": {"type": "tool", "cmd": ["true"]}
            }
        ]
    }"#;
    core.register_workflow(def_json).expect("register workflow");

    let ev = core.subscribe();
    core.launch_run(LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "Run the test suite.".into(),
        clis: vec![cli("a")],
        entity_mode: EntityMode::Shared,
        session_id: "toolexec-sess".into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        workflow: Some("test-toolexec".into()),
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
    })
    .expect("launch");

    let collected = drain_until_terminal(&ev, "toolexec-sess");

    let exec_types: Vec<_> = collected
        .iter()
        .filter_map(|e| {
            if let CoreEvent::UnitPlanned {
                session,
                executor_type,
                ..
            } = e
            {
                if session == "toolexec-sess" {
                    return Some(executor_type.as_str());
                }
            }
            None
        })
        .collect();

    assert_eq!(exec_types.len(), 1, "one UnitPlanned");
    assert_eq!(
        exec_types[0], "tool",
        "executor_type=tool for a Tool-executor phase"
    );
}

/// Free-text (no workflow) runs default to neutral role, auto gate, and agent executor.
#[test]
fn unit_planned_free_text_defaults() {
    let core = Core::spawn_with_engine(
        db_path("freetext"),
        Arc::new(NumericDispatcher),
        Arc::new(OkRunner),
    );
    let ev = core.subscribe();
    core.launch_run(LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "Do step one.".into(),
        clis: vec![cli("a")],
        entity_mode: EntityMode::Shared,
        session_id: "freetext-sess".into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        workflow: None,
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
    })
    .expect("launch");

    let collected = drain_until_terminal(&ev, "freetext-sess");

    for ev in &collected {
        if let CoreEvent::UnitPlanned {
            session,
            role,
            gate,
            executor_type,
            ..
        } = ev
        {
            if session == "freetext-sess" {
                assert_eq!(role, "neutral", "free-text units default to neutral role");
                assert_eq!(gate, "auto", "free-text units default to auto gate");
                assert_eq!(
                    executor_type, "agent",
                    "free-text units default to agent executor"
                );
            }
        }
    }
}

// ── UnitDistributed tests ────────────────────────────────────────────────────────────────────────

/// core#590 S5 — distribution convenes no council: the unit is routed `teamed` to the first seat,
/// and the council-only fields (`agreementPct`, `returned`, `seated`, `dissent`) are `null`, never
/// a number nobody measured.
#[test]
fn unit_distributed_teamed_routing_carries_no_council_fields() {
    let core = Core::spawn_with_engine(
        db_path("councilroute"),
        Arc::new(NumericDispatcher), // returns "1" → Council routing
        Arc::new(OkRunner),
    );
    let ev = core.subscribe();
    core.launch_run(LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "Do step one.".into(),
        clis: vec![cli("a"), cli("b")],
        entity_mode: EntityMode::Shared,
        session_id: "council-sess".into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        workflow: None,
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
    })
    .expect("launch");

    let collected = drain_until_terminal(&ev, "council-sess");

    let dists: Vec<_> = collected
        .iter()
        .filter_map(|e| match e {
            CoreEvent::UnitDistributed {
                session,
                cli,
                routing_method,
                agreement_pct,
                returned,
                seated,
                dissent,
                degraded_reason,
                ..
            } if session == "council-sess" => Some((
                cli.clone(),
                routing_method.clone(),
                *agreement_pct,
                *returned,
                *seated,
                *dissent,
                degraded_reason.clone(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        dists,
        vec![(
            "a".to_string(),
            "teamed".to_string(),
            None,
            None,
            None,
            None,
            // IG1-core-2: a stub seat (no ACP adapter, floor left on) is of class `os_sandbox`,
            // so its build unit is not degraded; the negative case is pinned on a seat that
            // refuses the floor (`unit_distributed_names_the_bench_on_the_teamed_arm`).
            None
        )]
    );
}

/// The review unit of a build+review run gets EvaluatorDistinct routing when the council picks the
/// same CLI for both (the evaluator≠creator enforcement reassigns it).
#[test]
fn unit_distributed_evaluator_distinct_routing() {
    // NumericDispatcher votes "1" for every unit, so both build and review would land on cli[0]="a"
    // before the evaluator-distinct pass. The pass reassigns the review unit to "b".
    let core = Core::spawn_with_engine(
        db_path("evaldist"),
        Arc::new(NumericDispatcher),
        Arc::new(OkRunner),
    );
    let ev = core.subscribe();

    // A problem whose sentence keywords classify as Build + Review stages.
    core.launch_run(LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "Build the auth feature. Then review it for security issues.".into(),
        clis: vec![cli("a"), cli("b")],
        entity_mode: EntityMode::Shared,
        session_id: "evaldist-sess".into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        workflow: None,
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
    })
    .expect("launch");

    let collected = drain_until_terminal(&ev, "evaldist-sess");

    let dists: Vec<_> = collected
        .iter()
        .filter_map(|e| {
            if let CoreEvent::UnitDistributed {
                session,
                routing_method,
                ..
            } = e
            {
                if session == "evaldist-sess" {
                    return Some(routing_method.as_str());
                }
            }
            None
        })
        .collect();

    assert_eq!(
        dists,
        ["teamed"],
        "the prose unit is routed deterministically (core#590 S5): {dists:?}"
    );

    // D-11 (core#393): the two-sentence prose is ONE unit now, so there is no review unit here for
    // the evaluator≠creator pass to move — that pass is proven on a def-driven build+review plan by
    // `p10_methodology::review_unit_runs_a_distinct_cli_from_the_builder`. This test pins that the
    // single prose unit was distributed with a known routing method (above) and nothing more.
    assert_eq!(
        dists.len(),
        1,
        "one prose unit, one distribution: {dists:?}"
    );
}

/// A launcher-benched seat is never routed to, and the routed unit's `degradedReason` names the
/// bench (F-7R2-006) — on the `teamed` arm now that no council routes (core#590 S5).
#[test]
fn unit_distributed_names_the_bench_on_the_teamed_arm() {
    let core = Core::spawn_with_engine(
        db_path("degraded"),
        Arc::new(NullDispatcher),
        Arc::new(OkRunner),
    );
    let ev = core.subscribe();
    let mut a = floorless("a");
    a.health = Some(wicked_council::types::SeatHealth::unusable("signed out"));
    core.launch_run(LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "Do step one.".into(),
        clis: vec![a, floorless("b")],
        entity_mode: EntityMode::Shared,
        session_id: "degraded-sess".into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        workflow: None,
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
    })
    .expect("launch");

    let collected = drain_until_terminal(&ev, "degraded-sess");
    let dists: Vec<_> = collected
        .iter()
        .filter_map(|e| match e {
            CoreEvent::UnitDistributed {
                session,
                cli,
                routing_method,
                degraded_reason,
                ..
            } if session == "degraded-sess" => {
                Some((cli.clone(), routing_method.clone(), degraded_reason.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        dists,
        vec![(
            "b".to_string(),
            "teamed".to_string(),
            // (crew#477) The seats refuse the OS-sandbox floor (class `none`), so the build
            // unit's degrade names that too, after the bench.
            Some(format!(
                "1 of 2 seats benched: a (signed out — launcher); {}",
                ungoverned_build("b")
            ))
        )]
    );
}

/// (crew#477) The degrade a build unit on a [`floorless`] seat carries: its record refuses the
/// OS-sandbox floor and has no admitted ACP adapter, so it enforces no input governance.
fn ungoverned_build(seat: &str) -> String {
    format!(
        "unit 1 (build) runs on '{seat}', which does not enforce input governance \
         (governance class none: no admitted ACP adapter and the OS-sandbox floor is refused or \
         switched off): no eligible seat that enforces it admits this unit, so its tool calls run \
         unchecked"
    )
}

/// (IG1-core-2) A stub seat whose record REFUSES the OS-sandbox floor (`[cli.acp]
/// governance_floor = false`, no admitted adapter): governance class `none`.
fn floorless(key: &str) -> AgenticCli {
    let mut c = cli(key);
    c.acp = Some(wicked_council::types::AcpConfig {
        binary: format!("{key}-acp"),
        start_args: vec![],
        transport: Default::default(),
        auth_method: None,
        acp_input_governance: false,
        os_sandbox: false,
        acp_governance_env: None,
        verified_version: None,
        governance_floor: Some(false),
    });
    c
}

// ── StepFailed tests ─────────────────────────────────────────────────────────────────────────────

/// When a step runner returns StepStatus::Failed, a `StepFailed` event fires before `SessionFailed`.
/// The event carries the raw bounded excerpt (not the framing text) and WorkerError kind.
#[test]
fn step_failed_event_fires_before_session_failed() {
    let core = Core::spawn_with_engine(
        ":memory:".to_string(),
        Arc::new(NumericDispatcher),
        Arc::new(FailRunner),
    );
    let ev = core.subscribe();
    core.launch_run(spec("fail-sess", vec![cli("a")]))
        .expect("launch");

    let collected = drain_until_terminal(&ev, "fail-sess");

    let step_failed_pos = collected
        .iter()
        .position(|e| matches!(e, CoreEvent::StepFailed { session, .. } if session == "fail-sess"));
    let session_failed_pos = collected.iter().position(
        |e| matches!(e, CoreEvent::SessionFailed { session, .. } if session == "fail-sess"),
    );

    let step_failed_pos =
        step_failed_pos.expect("StepFailed must be emitted when runner returns Failed");
    let session_failed_pos =
        session_failed_pos.expect("SessionFailed must follow a worker failure");
    assert!(
        step_failed_pos < session_failed_pos,
        "StepFailed must precede SessionFailed"
    );

    // Verify the event payload: detail = raw excerpt, failure_kind = WorkerError.
    let Some(CoreEvent::StepFailed {
        detail,
        failure_kind,
        ..
    }) = collected.get(step_failed_pos)
    else {
        panic!("expected StepFailed event at step_failed_pos but got something else");
    };
    assert_eq!(
        detail, "subprocess exited with code 1",
        "detail must be the raw runner output without framing"
    );
    assert_eq!(
        *failure_kind,
        wicked_core::StepFailureKind::WorkerError,
        "failure_kind must be WorkerError for a runner-reported failure"
    );
}

// ── P2 decisions-full wave tests (EVT-001, EVT-013) ─────────────────────────────────────────────

/// WorkflowSelected fires between SessionStarted and the first UnitPlanned for a structured-workflow
/// run, carrying the resolved workflow id and unit count. It must NOT fire for free-text runs.
#[test]
fn workflow_selected_fires_for_structured_run_only() {
    // ── Structured run: WorkflowSelected must fire ──
    let core = Core::spawn_with_engine(
        db_path("wfsel"),
        Arc::new(NumericDispatcher),
        Arc::new(OkRunner),
    );
    let def_json = r#"{
        "id": "test-wfsel",
        "phases": [
            {"id": "build", "kind": "build", "gate": "auto"},
            {"id": "review", "kind": "review", "gate": "auto", "depends_on": ["build"]}
        ]
    }"#;
    core.register_workflow(def_json).expect("register workflow");

    let ev = core.subscribe();
    core.launch_run(LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "Build then review it.".into(),
        clis: vec![cli("a")],
        entity_mode: EntityMode::Shared,
        session_id: "wfsel-sess".into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        workflow: Some("test-wfsel".into()),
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
    })
    .expect("launch structured");
    let collected = drain_until_terminal(&ev, "wfsel-sess");

    let selected: Vec<_> = collected
        .iter()
        .filter_map(|e| {
            if let CoreEvent::WorkflowSelected {
                session,
                workflow_id,
                unit_count,
            } = e
            {
                if session == "wfsel-sess" {
                    return Some((workflow_id.as_str(), *unit_count));
                }
            }
            None
        })
        .collect();

    assert_eq!(
        selected.len(),
        1,
        "exactly one WorkflowSelected for a structured run"
    );
    assert_eq!(
        selected[0].0, "test-wfsel",
        "workflow_id matches the registered def"
    );
    assert_eq!(selected[0].1, 2, "unit_count matches the number of phases");

    // Verify ordering: WorkflowSelected must appear after SessionStarted and before the first UnitPlanned.
    let ss_pos = collected
        .iter()
        .position(
            |e| matches!(e, CoreEvent::SessionStarted { session, .. } if session == "wfsel-sess"),
        )
        .expect("SessionStarted must fire");
    let ws_pos = collected
        .iter()
        .position(
            |e| matches!(e, CoreEvent::WorkflowSelected { session, .. } if session == "wfsel-sess"),
        )
        .expect("WorkflowSelected must fire");
    let up_pos = collected
        .iter()
        .position(
            |e| matches!(e, CoreEvent::UnitPlanned { session, .. } if session == "wfsel-sess"),
        )
        .expect("at least one UnitPlanned must fire");
    assert!(
        ss_pos < ws_pos,
        "WorkflowSelected must come after SessionStarted"
    );
    assert!(
        ws_pos < up_pos,
        "WorkflowSelected must come before the first UnitPlanned"
    );

    // ── Free-text run: WorkflowSelected must NOT fire ──
    let core2 = Core::spawn_with_engine(
        db_path("wfsel-free"),
        Arc::new(NumericDispatcher),
        Arc::new(OkRunner),
    );
    let ev2 = core2.subscribe();
    core2
        .launch_run(spec("wfsel-free-sess", vec![cli("a")]))
        .expect("launch free-text");
    let collected2 = drain_until_terminal(&ev2, "wfsel-free-sess");
    let free_selected: Vec<_> = collected2
        .iter()
        .filter(|e| matches!(e, CoreEvent::WorkflowSelected { .. }))
        .collect();
    assert!(
        free_selected.is_empty(),
        "WorkflowSelected must NOT fire for a free-text run, got: {free_selected:?}"
    );
}

/// UnitOutputCaptured fires before GateDecided for a normal (Ok) unit, carrying output_bytes,
/// step_status="ok", and governed=false (the OkRunner does not arm governance).
#[test]
fn unit_output_captured_fires_before_gate_decided_for_ok_unit() {
    let core = Core::spawn_with_engine(
        db_path("uoc"),
        Arc::new(NumericDispatcher),
        Arc::new(OkRunner),
    );
    let ev = core.subscribe();
    core.launch_run(spec("uoc-sess", vec![cli("a")]))
        .expect("launch");
    let collected = drain_until_terminal(&ev, "uoc-sess");

    // UnitOutputCaptured must fire for every unit (OkRunner, so all are Ok).
    let captured: Vec<_> = collected
        .iter()
        .filter_map(|e| {
            if let CoreEvent::UnitOutputCaptured {
                session,
                ord,
                attempt,
                output_bytes,
                step_status,
                governed,
            } = e
            {
                if session == "uoc-sess" {
                    return Some((
                        *ord,
                        *attempt,
                        *output_bytes,
                        step_status.as_str(),
                        *governed,
                    ));
                }
            }
            None
        })
        .collect();

    assert!(
        !captured.is_empty(),
        "UnitOutputCaptured must fire for at least one unit"
    );
    for &(ord, attempt, _bytes, status, gov) in &captured {
        assert_eq!(
            status, "ok",
            "OkRunner produces step_status=ok for ord={ord}"
        );
        assert_eq!(attempt, 0, "first dispatch is attempt=0 for ord={ord}");
        assert!(!gov, "OkRunner does not arm governance for ord={ord}");
    }

    // Verify ordering: for each ord, UnitOutputCaptured must precede GateDecided.
    for &(ord, ..) in &captured {
        let uoc_pos = collected.iter().position(|e| {
            matches!(e, CoreEvent::UnitOutputCaptured { session, ord: o, .. }
                if session == "uoc-sess" && *o == ord)
        });
        let gd_pos = collected.iter().position(|e| {
            matches!(e, CoreEvent::GateDecided { session, ord: o, .. }
                if session == "uoc-sess" && *o == ord)
        });
        let uoc_pos = uoc_pos.expect("UnitOutputCaptured must fire");
        let gd_pos = gd_pos.expect("GateDecided must fire");
        assert!(
            uoc_pos < gd_pos,
            "UnitOutputCaptured must precede GateDecided for ord={ord}"
        );
    }
}

/// UnitReworkAmended fires only when the amendment text is non-empty, appears between the amendment
/// being persisted and Resumed, and carries the correct amendment text + updated_description.
/// An empty amend string must NOT emit the event. (Copilot coverage request.)
#[test]
fn unit_rework_amended_fires_on_non_empty_amend_and_precedes_resumed() {
    // Single-unit run with human_confirm:All so the gate fires before the first unit.
    let core = Core::spawn_with_engine(
        db_path("ura"),
        Arc::new(NumericDispatcher),
        Arc::new(OkRunner),
    );
    let ev = core.subscribe();
    core.launch_run(LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "Do the work.".into(),
        clis: vec![cli("a")],
        entity_mode: EntityMode::Shared,
        session_id: "ura-sess".into(),
        human_confirm: HumanConfirm::All, // pauses before unit 1
        auto_deliver: false,
        repo_ref: None,
        workflow: None,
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
    })
    .expect("launch");

    // Drain until the gate pause.
    let mut collected = drain_until_terminal(&ev, "ura-sess");
    let pause_pos = collected
        .iter()
        .position(
            |e| matches!(e, CoreEvent::AwaitingHuman { session, .. } if session == "ura-sess"),
        )
        .expect("AwaitingHuman must fire with human_confirm:All");

    // Approve with a non-empty amendment. The run then completes (OkRunner, single unit).
    core.confirm_gate(
        "ura-sess",
        HumanDecision::Approve {
            amend: Some("use structured logging throughout".to_string()),
            amend_scope: Default::default(),
        },
    )
    .expect("confirm with amendment");

    // Drain until terminal (SessionCompleted or SessionFailed).
    let more = drain_until_terminal(&ev, "ura-sess");
    collected.extend(more);

    // UnitReworkAmended must fire.
    let amended: Vec<_> = collected
        .iter()
        .filter_map(|e| {
            if let CoreEvent::UnitReworkAmended {
                session,
                amendment,
                updated_description,
                ..
            } = e
            {
                if session == "ura-sess" {
                    return Some((amendment.as_str(), updated_description.as_str()));
                }
            }
            None
        })
        .collect();

    assert_eq!(
        amended.len(),
        1,
        "exactly one UnitReworkAmended for a non-empty amendment"
    );
    let (amendment, updated) = amended[0];
    assert_eq!(
        amendment, "use structured logging throughout",
        "amendment text must match what was passed to confirm_gate"
    );
    assert!(
        updated.contains("operator amendment: use structured logging throughout"),
        "updated_description must contain the injected amendment text, got: {updated}"
    );

    // Ordering: UnitReworkAmended must appear after AwaitingHuman and before Resumed.
    let ura_pos = collected
        .iter()
        .position(
            |e| matches!(e, CoreEvent::UnitReworkAmended { session, .. } if session == "ura-sess"),
        )
        .expect("UnitReworkAmended must be in collected events");
    let resumed_pos = collected
        .iter()
        .position(|e| matches!(e, CoreEvent::Resumed { session, .. } if session == "ura-sess"))
        .expect("Resumed must fire after confirm_gate(Approve)");
    assert!(
        pause_pos < ura_pos,
        "UnitReworkAmended must appear after AwaitingHuman"
    );
    assert!(
        ura_pos < resumed_pos,
        "UnitReworkAmended must precede Resumed"
    );

    // Empty amendment must NOT emit UnitReworkAmended.
    let core2 = Core::spawn_with_engine(
        db_path("ura-empty"),
        Arc::new(NumericDispatcher),
        Arc::new(OkRunner),
    );
    let ev2 = core2.subscribe();
    core2
        .launch_run(LaunchSpec {
            scope: None,
            base_ref: None,
            project_id: None,
            problem: "Do the work.".into(),
            clis: vec![cli("a")],
            entity_mode: EntityMode::Shared,
            session_id: "ura-empty-sess".into(),
            human_confirm: HumanConfirm::All,
            auto_deliver: false,
            repo_ref: None,
            workflow: None,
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
        })
        .expect("launch empty amend run");
    let mut collected2 = drain_until_terminal(&ev2, "ura-empty-sess");
    // Confirm with an empty string — must not emit UnitReworkAmended.
    core2
        .confirm_gate(
            "ura-empty-sess",
            HumanDecision::Approve {
                amend: Some(String::new()),
                amend_scope: Default::default(),
            },
        )
        .expect("confirm with empty amendment");
    let more2 = drain_until_terminal(&ev2, "ura-empty-sess");
    collected2.extend(more2);
    let empty_amended: Vec<_> = collected2
        .iter()
        .filter(|e| matches!(e, CoreEvent::UnitReworkAmended { .. }))
        .collect();
    assert!(
        empty_amended.is_empty(),
        "UnitReworkAmended must NOT fire for an empty amendment string"
    );
}

// ── core#120: tool-dependency preflight refuses at the SYNC fast path ────────────────────────────

#[test]
fn launch_refuses_synchronously_when_a_tool_phase_binary_is_missing() {
    let core = Core::spawn_with_engine(
        db_path("preflight-refusal"),
        Arc::new(NumericDispatcher),
        Arc::new(OkRunner),
    );
    core.register_workflow(
        r#"{"id":"tooly-preflight","phases":[
            {"id":"index","executor":{"type":"tool","cmd":["definitely-not-a-real-binary-xyzzy"]}}
        ]}"#
        .to_string(),
    )
    .expect("register workflow");

    let mut s = spec("preflight-refusal-run", vec![cli("claude")]);
    s.workflow = Some("tooly-preflight".into());
    let err = core
        .launch_run(s)
        .expect_err("launch must refuse synchronously");
    let msg = err.to_string();
    assert!(
        msg.contains("unresolved tool dependencies")
            && msg.contains("definitely-not-a-real-binary-xyzzy")
            && msg.contains("tooly-preflight")
            && msg.contains("index"),
        "refusal must name the workflow, phase, and tool, got: {msg}"
    );
    // "Never started": the refused run must not be persisted as a session.
    let sessions = core.sessions().expect("list sessions");
    assert!(
        !sessions.iter().any(|id| id == "preflight-refusal-run"),
        "a refused launch must not persist a session, found it in: {sessions:?}"
    );
}

// ── core#126: an "Unknown command:" no-op reply must take the failure path, not fold as Ok ───────

/// Replies Ok whose entire output is a CLI slash-command refusal — the silent-no-op shape that
/// previously counted as a completed skill unit.
struct UnknownCommandRunner;
impl StepRunner for UnknownCommandRunner {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        StepOutput {
            run_id: i.run_id.clone(),
            unit_ix: i.unit_ix,
            attempt: i.attempt,
            output: "Unknown command: /wicked-garden:domain-extractor".into(),
            status: StepStatus::Ok,
            usage: None,
            files: vec![],
            tools: Vec::new(),
            governed: false,
        }
    }
}

#[test]
fn an_unknown_command_noop_reply_fails_the_unit_despite_ok_status() {
    let core = Core::spawn_with_engine(
        ":memory:".to_string(),
        Arc::new(NumericDispatcher),
        Arc::new(UnknownCommandRunner),
    );
    // The tripwire is scoped to SKILL-DRIVEN units — launch through a workflow whose
    // phase carries a skill_ref (free-text units are exempt by design).
    core.register_workflow(
        r#"{"id":"skilled-noop","phases":[{"id":"survey","skill_ref":"wicked-garden-domain"}]}"#
            .to_string(),
    )
    .expect("register workflow");
    let ev = core.subscribe();
    let mut s = spec("noop-sess", vec![cli("a")]);
    s.workflow = Some("skilled-noop".into());
    core.launch_run(s).expect("launch");
    let collected = drain_until_terminal(&ev, "noop-sess");
    assert!(
        collected
            .iter()
            .any(|e| matches!(e, CoreEvent::StepFailed { session, .. } if session == "noop-sess")),
        "an Unknown-command no-op must surface as StepFailed, never fold as completed work"
    );
    assert!(
        collected.iter().any(
            |e| matches!(e, CoreEvent::SessionFailed { session, .. } if session == "noop-sess")
        ),
        "the run must not complete on no-op output"
    );
}

// ── Test-harness hygiene (core#311) — not a test ─────────────────────────────────────────────
/// Arm the hermetic emit spool BEFORE main (pre-main is single-threaded, so no test thread can
/// race it): engine paths under test fire coarse fire-and-forget `wicked.*` emissions, and with
/// no shared store configured those spool — which must land in a per-process temp file, never in
/// the operator's real `~/.something-wicked/wicked-apps/emit-outbox.ndjson` replay queue. Every
/// binary in this suite carries this block; `harness_hygiene.rs` fails the suite if one is missing.
///
/// SAFETY (`ctor(unsafe)`): runs before `main` on one thread and only sets one process env var
/// via the std API — no allocator setup, no threads, no panics across the FFI boundary.
#[ctor::ctor(unsafe)]
fn arm_hermetic_emit_spool() {
    wicked_apps_core::emit::hermetic_test_spool();
}
