//! DES-ASK-TEAM-CHAT-001 §3 (ASK-K2a) through the REAL engine over a REAL bus: the turn gate.
//!
//! An ask is a one-step plan — `understand` with its gate raised to `human_confirm{unconditional:
//! true}` — paused at its terminal gate after the PA answers. The operator's next message is two
//! commands: `Core::propose_plan` adding `answer-2` (held) and `Core::confirm_gate(Approve)`. The
//! Approve arm must apply the held edit BEFORE it chooses the cursor unit: `plan.accepted{rev:2}`,
//! `unitDispatched` for `answer-2`, no `sessionCompleted`. Red before K2a: the approve ran
//! `finalize_run` (no cursor unit) and the run completed with the edit unapplied.
//!
//! Control: with nothing held, approving the terminal gate finalizes exactly as before.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use wicked_council::types::{Category, Confidence, Dispatcher, InputMode, Vote};
use wicked_council::{AgenticCli, CouncilTask};

use wicked_core::{
    BusDb, Core, CoreEvent, EntityMode, HumanConfirm, HumanDecision, LaunchSpec, PlanSteps,
    SessionStatus, StepInput, StepOutput, StepRunner, StepStatus, TeamConfig, TEAM_OUTBOX_FILE,
};

const DEADLINE: Duration = Duration::from_secs(90);
const ACCEPTED: &str = "wicked.team.plan.accepted";
const PROPOSED: &str = "wicked.team.plan.proposed";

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

type Calls = Arc<Mutex<Vec<(String, u32, u32, String)>>>;

/// Answers every unit at once with a short reply (the PA's answer), recording each dispatch.
struct Answers {
    calls: Calls,
}
impl StepRunner for Answers {
    fn run_unit(&self, input: &StepInput) -> StepOutput {
        self.calls.lock().unwrap().push((
            input.run_id.clone(),
            input.unit_ix as u32,
            input.attempt,
            input.unit.id.clone(),
        ));
        StepOutput {
            run_id: input.run_id.clone(),
            unit_ix: input.unit_ix,
            attempt: input.attempt,
            output: format!(
                "The retire flow cancels its fetch. (answer for {})",
                input.unit.id
            ),
            status: StepStatus::Ok,
            usage: None,
            files: Vec::new(),
            tools: Vec::new(),
            governed: false,
        }
    }
}

fn cli(key: &str) -> AgenticCli {
    AgenticCli {
        key: key.into(),
        display_name: key.into(),
        binary: "unused".into(),
        headless_invocation: format!("run-{key} {{PROMPT}}"),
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
    let dir = std::env::temp_dir().join(format!("wicked-core-k2a-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Rig {
    core: Core,
    calls: Calls,
    tap: Tap,
    bus: String,
}

fn spawn(db: &str) -> Rig {
    let calls: Calls = Arc::default();
    let dir = std::path::Path::new(db)
        .parent()
        .expect("db dir")
        .to_path_buf();
    let bus = dir.join("bus.db").to_string_lossy().into_owned();
    BusDb::shared(&bus).expect("bus db");
    let core = Core::spawn_with_engine_team(
        db.to_string(),
        Arc::new(StubDispatcher),
        Arc::new(Answers {
            calls: calls.clone(),
        }),
        // A finished unit folds without a supervisor on the bus after this budget.
        TeamConfig::new(Some(bus.clone()), Some(dir.join(TEAM_OUTBOX_FILE)))
            .with_final_pass_budget(Duration::from_millis(300)),
    );
    let tap = Tap {
        rx: core.subscribe(),
        seen: Vec::new(),
    };
    Rig {
        core,
        calls,
        tap,
        bus,
    }
}

struct Tap {
    rx: std::sync::mpsc::Receiver<CoreEvent>,
    seen: Vec<CoreEvent>,
}
impl Tap {
    fn drain(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            self.seen.push(ev);
        }
    }
    fn until(&mut self, what: &str, mut cond: impl FnMut(&[CoreEvent]) -> bool) {
        let end = Instant::now() + DEADLINE;
        loop {
            self.drain();
            if cond(&self.seen) {
                return;
            }
            if Instant::now() > end {
                panic!(
                    "timed out waiting for {what}; saw {:#?}",
                    self.seen
                        .iter()
                        .map(CoreEvent::to_json)
                        .map(|j| j["type"].clone())
                        .collect::<Vec<_>>()
                );
            }
            if let Ok(ev) = self.rx.recv_timeout(Duration::from_millis(50)) {
                self.seen.push(ev);
            }
        }
    }
    fn settle(&mut self) {
        std::thread::sleep(Duration::from_millis(800));
        self.drain();
    }
}

fn of_type(bus: &str, run: &str, ty: &str) -> Vec<Value> {
    BusDb::shared(bus)
        .expect("bus")
        .poll("*", 0, 100_000)
        .expect("poll")
        .into_iter()
        .filter(|e| e.event_type == ty && e.payload["run_id"] == run)
        .map(|e| e.payload)
        .collect()
}

fn plan(v: Value) -> PlanSteps {
    serde_json::from_value(v).expect("a plan")
}

/// The ask's answer step: `understand` with its gate raised (DES-ASK-TEAM-CHAT-001 §4.4).
fn answer(id: &str) -> Value {
    json!({"catalog": "understand", "id": id,
           "gate": {"human_confirm": {"unconditional": true}}})
}

fn spec(run: &str, steps: Vec<Value>) -> LaunchSpec {
    LaunchSpec {
        scope: None,
        problem: "what does the retire flow do".into(),
        clis: vec![cli("a"), cli("b")],
        entity_mode: EntityMode::Shared,
        session_id: run.into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        base_ref: None,
        workflow: None,
        project_id: None,
        extra_write_roots: Vec::new(),
        extra_read_roots: Vec::new(),
        optional_read_roots: Vec::new(),
        project_graph: None,
        plan: Some(plan(json!({"steps": steps}))),
        deliver_step: None,
        exclude_seats: Vec::new(),
        evidence_root: None,
        // (ASK-K1a) The test reads the PA as `a`, so it chooses it.
        primary: Some("a".into()),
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

fn approve() -> HumanDecision {
    HumanDecision::Approve {
        amend: None,
        amend_scope: Default::default(),
    }
}

fn status(core: &Core, run: &str) -> SessionStatus {
    core.sessions_detail()
        .unwrap()
        .into_iter()
        .find(|v| v.session.id == run)
        .expect("run")
        .session
        .status
}

fn awaiting(seen: &[CoreEvent], run: &str) -> usize {
    seen.iter()
        .filter(|e| matches!(e, CoreEvent::AwaitingHuman { session, .. } if session == run))
        .count()
}

fn completed(seen: &[CoreEvent], run: &str) -> bool {
    seen.iter()
        .any(|e| matches!(e, CoreEvent::SessionCompleted { session } if session == run))
}

fn dispatched_ords(seen: &[CoreEvent], run: &str) -> Vec<(u32, u32)> {
    seen.iter()
        .filter_map(|e| match e {
            CoreEvent::UnitDispatched {
                session,
                ord,
                attempt,
                ..
            } if session == run => Some((*ord, *attempt)),
            _ => None,
        })
        .collect()
}

/// §3: propose `answer-2` at the terminal turn gate, approve → the held edit is applied first:
/// `plan.accepted{rev:2}`, `answer-2` dispatched, the run pauses again at its gate; never
/// `sessionCompleted`.
#[test]
fn approve_at_the_turn_gate_applies_the_held_edit_before_choosing_the_cursor_unit() {
    let dir = tmp_dir("turn");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let mut rig = spawn(&db);
    rig.core
        .launch_run(spec("rt", vec![answer("answer-1")]))
        .unwrap();
    rig.tap
        .until("the first turn gate", |seen| awaiting(seen, "rt") >= 1);
    assert_eq!(status(&rig.core, "rt"), SessionStatus::AwaitingHuman);
    assert_eq!(dispatched_ords(&rig.tap.seen, "rt"), vec![(1, 0)]);
    let bus = rig.bus.clone();
    assert_eq!(
        of_type(&bus, "rt", ACCEPTED).len(),
        1,
        "rev 1 accepted at launch"
    );

    // The operator's next message: a held edit, then the approve.
    let proposal = rig
        .core
        .propose_plan("rt", plan(json!({"steps": [answer("answer-2")]})), "turn-2")
        .unwrap();
    assert!(!proposal.duplicate);
    // (wicked-core#1512) The published approve says what it will do: the held revision applies
    // first and runs the added step, so it is a `continue`, never `complete`.
    let listed = rig
        .core
        .gate_actions("rt")
        .unwrap()
        .expect("the turn gate is open");
    let intent = listed
        .actions
        .iter()
        .find(|a| a.action == "approve")
        .map(|a| a.intent.clone());
    assert_eq!(intent.as_deref(), Some("continue"), "{listed:?}");
    let st = rig.core.confirm_gate("rt", approve()).unwrap();
    assert_ne!(
        st,
        SessionStatus::Completed,
        "the approve must not finalize past the step the operator just added"
    );

    rig.tap.until("answer-2 dispatched", |seen| {
        dispatched_ords(seen, "rt").len() >= 2
    });
    assert_eq!(dispatched_ords(&rig.tap.seen, "rt"), vec![(1, 0), (2, 0)]);
    rig.tap
        .until("the second turn gate", |seen| awaiting(seen, "rt") >= 2);
    rig.tap.settle();
    assert!(
        !completed(&rig.tap.seen, "rt"),
        "the path stays open for the next turn"
    );
    assert_eq!(status(&rig.core, "rt"), SessionStatus::AwaitingHuman);
    // The facts ride the publisher asynchronously: wait for the rows, then read them.
    rig.tap.until("rev 2 accepted on the bus", |_| {
        of_type(&bus, "rt", ACCEPTED).len() >= 2
    });
    rig.tap.until("the edit proposed on the bus", |_| {
        of_type(&bus, "rt", PROPOSED).len() >= 2
    });
    let accepted = of_type(&bus, "rt", ACCEPTED);
    assert_eq!(accepted.len(), 2, "rev 2 accepted on approve: {accepted:?}");
    assert_eq!(accepted[1]["plan_rev"], json!(2));
    assert_eq!(accepted[1]["by"], json!("human"));
    let steps: Vec<&str> = accepted[1]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(steps, ["answer-1", "answer-2"]);
    let proposed = of_type(&bus, "rt", PROPOSED);
    assert_eq!(proposed.len(), 2);
    assert_eq!(proposed[1]["kind"], json!("edit"));
    assert_eq!(proposed[1]["proposal_id"], json!(proposal.proposal_id));
    let calls = rig.calls.lock().unwrap().clone();
    assert_eq!(
        calls.iter().map(|c| c.3.as_str()).collect::<Vec<_>>(),
        ["rt:answer-1", "rt:answer-2"]
    );
}

fn at_turn(run: &str, steps: Vec<Value>) -> Rig {
    let dir = tmp_dir(run);
    let mut rig = spawn(dir.join("estate.db").to_str().unwrap());
    rig.core.launch_run(spec(run, steps)).unwrap();
    rig.tap.until("opening", |seen| awaiting(seen, run) >= 1);
    rig
}

fn message(id: &str) -> PlanSteps {
    let mut step = answer(id);
    step["instructions"] = json!("Explain where that fetch is cancelled.");
    step["budget_secs"] = json!(120);
    plan(json!({"steps": [step]}))
}

#[test]
fn chat_turn_appends_once_and_rejects_late_openings_and_spent_requests() {
    let run = "atomic";
    let mut rig = at_turn(run, vec![answer("answer-1")]);
    let first = rig.core.gate_actions(run).unwrap().unwrap();
    let seq = first.gate_seq.unwrap();
    assert_eq!(first.gate_kind, "terminal");
    let mut turn = message("answer-2");
    turn.steps[0].prompt_only = Some(true);
    rig.core
        .continue_chat_turn(run, turn, "turn-2", first.ord, seq, Some("operator".into()))
        .unwrap();
    rig.tap
        .until("second opening", |seen| awaiting(seen, run) >= 2);
    let second = rig.core.gate_actions(run).unwrap().unwrap();
    let next_seq = second.gate_seq.unwrap();
    assert!(next_seq > seq);
    // An old tab, the old opening with today's ord, and a spent id at today's opening.
    for (ord, opening, request) in [
        (first.ord, seq, "late"),
        (second.ord, seq, "stale"),
        (second.ord, next_seq, "turn-2"),
    ] {
        let error = rig
            .core
            .continue_chat_turn(run, message("answer-3"), request, ord, opening, None)
            .unwrap_err();
        assert!(error.to_string().starts_with("gate_changed:"), "{error}");
    }
    assert_eq!(rig.core.gate_actions(run).unwrap().unwrap(), second);
    let view = rig.core.session_detail(run).unwrap().unwrap();
    assert_eq!(view.units.len(), 2);
    assert!(view.units[1].prompt_only);
    let state = view.session.team_plan.unwrap();
    assert_eq!(state.accepted_rev, 2);
    assert_eq!(state.edit_requests, ["turn-2"]);
    assert!(state.edits.is_empty());
    // A normal human approve still closes the run. No refused next message runs later.
    assert_eq!(
        rig.core.confirm_gate(run, approve()).unwrap(),
        SessionStatus::Completed
    );
    rig.tap.until("completed", |seen| completed(seen, run));
    assert_eq!(dispatched_ords(&rig.tap.seen, run), [(1, 0), (2, 0)]);
    rig.tap.until("accepted edit", |_| {
        of_type(&rig.bus, run, ACCEPTED).len() >= 2
    });
    rig.tap.until("edit proposed", |_| {
        of_type(&rig.bus, run, PROPOSED).len() >= 2
    });
    assert_eq!(of_type(&rig.bus, run, ACCEPTED).len(), 2);
    assert_eq!(of_type(&rig.bus, run, PROPOSED).len(), 2);
}

#[test]
fn chat_turn_refusals_leave_no_held_step_and_do_not_spend_the_request() {
    let run = "refused";
    let mut rig = at_turn(run, vec![answer("answer-1")]);
    let first = rig.core.gate_actions(run).unwrap().unwrap();
    let seq = first.gate_seq.unwrap();
    let mut unsafe_step = message("answer-2");
    unsafe_step.steps[0].executes_code = Some(true);
    for (proposal, ord, opening) in [
        (message("answer-2"), 1, 0),
        (message("answer-2"), 1, seq + 1),
        (message("answer-2"), 2, seq),
        (message("answer-4"), 1, seq),
        (unsafe_step, 1, seq),
        (
            plan(json!({"steps": [answer("answer-2"), answer("answer-3")]})),
            1,
            seq,
        ),
    ] {
        rig.core
            .continue_chat_turn(run, proposal, "retry", ord, opening, None)
            .unwrap_err();
    }
    assert_eq!(rig.core.gate_actions(run).unwrap().unwrap(), first);
    let view = rig.core.session_detail(run).unwrap().unwrap();
    let state = view.session.team_plan.unwrap();
    assert_eq!(view.units.len(), 1);
    assert!(state.edits.is_empty() && state.edit_requests.is_empty());
    assert_eq!(state.accepted_rev, 1);
    rig.core
        .continue_chat_turn(run, message("answer-2"), "retry", 1, seq, None)
        .unwrap();
    rig.tap
        .until("retried opening", |seen| awaiting(seen, run) >= 2);
    assert_eq!(dispatched_ords(&rig.tap.seen, run), [(1, 0), (2, 0)]);
    assert_eq!(
        rig.core.confirm_gate(run, HumanDecision::Reject).unwrap(),
        SessionStatus::Cancelled
    );
    let error = rig
        .core
        .continue_chat_turn(run, message("answer-3"), "after-stop", 2, seq + 1, None)
        .unwrap_err();
    assert!(error.to_string().starts_with("gate_changed:"));
}

#[test]
fn chat_turn_counts_answers_not_intervening_research_and_protects_other_terminal_gates() {
    let run = "mixed";
    let mut rig = at_turn(run, vec![answer("answer-1")]);
    let research = json!({"catalog": "understand", "id": "research"});
    let edit = plan(json!({"steps": [research, answer("answer-2")]}));
    rig.core.propose_plan(run, edit, "operator-edit").unwrap();
    rig.core.confirm_gate(run, approve()).unwrap();
    rig.tap
        .until("answer after research", |seen| awaiting(seen, run) >= 2);
    let gate = rig.core.gate_actions(run).unwrap().unwrap();
    assert_eq!(gate.ord, 3);
    // The latest ordinal is not the turn count. A stale client that sends the
    // same answer label twice must re-read, without spending this request id.
    let duplicate = rig
        .core
        .continue_chat_turn(
            run,
            message("answer-2"),
            "msg",
            gate.ord,
            gate.gate_seq.unwrap(),
            None,
        )
        .unwrap_err();
    assert!(duplicate.to_string().starts_with("gate_changed:"));
    rig.core
        .continue_chat_turn(
            run,
            message("answer-3"),
            "msg",
            gate.ord,
            gate.gate_seq.unwrap(),
            None,
        )
        .unwrap();
    rig.tap
        .until("third answer", |seen| awaiting(seen, run) >= 3);
    let view = rig.core.session_detail(run).unwrap().unwrap();
    let ids: Vec<_> = view.units.iter().map(|u| u.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "mixed:answer-1",
            "mixed:research",
            "mixed:answer-2",
            "mixed:answer-3"
        ]
    );
    assert_eq!(
        dispatched_ords(&rig.tap.seen, run),
        [(1, 0), (2, 0), (3, 0), (4, 0)]
    );

    // A real terminal approval after a different step still needs the person.
    let run = "research";
    let rig = at_turn(run, vec![answer("research")]);
    let gate = rig.core.gate_actions(run).unwrap().unwrap();
    rig.core
        .continue_chat_turn(
            run,
            message("answer-1"),
            "msg",
            gate.ord,
            gate.gate_seq.unwrap(),
            None,
        )
        .unwrap_err();
    assert_eq!(rig.core.gate_actions(run).unwrap().unwrap(), gate);
    assert_eq!(
        rig.core.confirm_gate(run, approve()).unwrap(),
        SessionStatus::Completed
    );
}

#[test]
fn chat_turn_respects_a_fixed_answer_only_plan() {
    let run = "fixed";
    let mut step = answer("answer-1");
    step["answer_only"] = json!(true);
    let rig = at_turn(run, vec![step]);
    let gate = rig.core.gate_actions(run).unwrap().unwrap();
    let error = rig
        .core
        .continue_chat_turn(
            run,
            message("answer-2"),
            "extra",
            gate.ord,
            gate.gate_seq.unwrap(),
            None,
        )
        .unwrap_err();
    assert!(error.to_string().contains("answer_only"), "{error}");
    assert_eq!(rig.core.gate_actions(run).unwrap().unwrap(), gate);
    let state = rig
        .core
        .session_detail(run)
        .unwrap()
        .unwrap()
        .session
        .team_plan
        .unwrap();
    assert!(state.edits.is_empty() && state.edit_requests.is_empty());
    assert_eq!(
        rig.core.confirm_gate(run, approve()).unwrap(),
        SessionStatus::Completed
    );
}

#[test]
fn chat_turn_does_not_approve_a_real_def_gate_or_another_humans_held_edit() {
    let run = "handoff";
    let mut rig = at_turn(run, vec![answer("answer-1"), answer("answer-2")]);
    let other = rig.core.gate_actions(run).unwrap().unwrap();
    assert_eq!(other.gate_kind, "def");
    rig.core
        .continue_chat_turn(
            run,
            message("answer-3"),
            "msg",
            other.ord,
            other.gate_seq.unwrap(),
            None,
        )
        .unwrap_err();
    assert_eq!(rig.core.gate_actions(run).unwrap().unwrap(), other);
    rig.core.confirm_gate(run, approve()).unwrap();
    rig.tap.until("terminal", |seen| awaiting(seen, run) >= 2);
    let terminal = rig.core.gate_actions(run).unwrap().unwrap();
    assert_eq!(terminal.ord, other.ord);
    // Same ord, new opening. A late message must not approve it.
    assert_ne!(terminal.gate_seq, other.gate_seq);
    rig.core
        .continue_chat_turn(
            run,
            message("answer-3"),
            "msg",
            other.ord,
            other.gate_seq.unwrap(),
            None,
        )
        .unwrap_err();
    assert_eq!(rig.core.gate_actions(run).unwrap().unwrap(), terminal);
    let before = rig.core.session_detail(run).unwrap().unwrap();
    assert!(before.session.team_plan.unwrap().edit_requests.is_empty());
    rig.core
        .propose_plan(run, message("answer-3"), "operator-edit")
        .unwrap();
    rig.core
        .continue_chat_turn(
            run,
            message("answer-3"),
            "msg",
            terminal.ord,
            terminal.gate_seq.unwrap(),
            None,
        )
        .unwrap_err();
    let state = rig
        .core
        .session_detail(run)
        .unwrap()
        .unwrap()
        .session
        .team_plan
        .unwrap();
    assert_eq!(state.edit_requests, ["operator-edit"]);
    assert_eq!(state.edits.len(), 1);
    rig.core.confirm_gate(run, approve()).unwrap();
    rig.tap
        .until("human edit ran", |seen| awaiting(seen, run) >= 3);
    assert_eq!(
        dispatched_ords(&rig.tap.seen, run),
        [(1, 0), (2, 0), (3, 0)]
    );
}

/// Control: nothing held — approving the terminal gate finalizes the run exactly as before.
#[test]
fn approve_at_the_turn_gate_with_nothing_held_finalizes_as_before() {
    let dir = tmp_dir("plain");
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let mut rig = spawn(&db);
    rig.core
        .launch_run(spec("rp", vec![answer("answer-1")]))
        .unwrap();
    rig.tap
        .until("the turn gate", |seen| awaiting(seen, "rp") >= 1);
    let listed = rig
        .core
        .gate_actions("rp")
        .unwrap()
        .expect("the turn gate is open");
    let intent = listed
        .actions
        .iter()
        .find(|a| a.action == "approve")
        .map(|a| a.intent.clone());
    assert_eq!(intent.as_deref(), Some("complete"), "{listed:?}");
    let st = rig.core.confirm_gate("rp", approve()).unwrap();
    assert_eq!(st, SessionStatus::Completed);
    rig.tap
        .until("sessionCompleted", |seen| completed(seen, "rp"));
    assert_eq!(dispatched_ords(&rig.tap.seen, "rp"), vec![(1, 0)]);
    assert_eq!(of_type(&rig.bus, "rp", ACCEPTED).len(), 1);
}

/// Arm the hermetic emit spool (core#311) before `main`.
///
/// SAFETY (`ctor(unsafe)`): runs before `main` on one thread and only sets one process env var
/// via the std API — no allocator setup, no threads, no panics across the FFI boundary.
#[ctor::ctor(unsafe)]
fn arm_hermetic_emit_spool() {
    wicked_apps_core::emit::hermetic_test_spool();
}
