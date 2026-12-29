//! DES-TEAMING-002 P1 through the REAL engine: `Core` → plan → the required-transition gates →
//! dispatch, with a real bus db, a temp team outbox and a scaled retry bound (the bound is
//! injectable: `TeamConfig::with_schedule`), so no test sleeps the production 31 s.
//!
//! Each §4.8 row the actor owns has a named fixture here asserting its four columns: (a) what the
//! core store holds, (b) what the bus holds, (c) what references point at, (d) what a later
//! replay/drain does.

use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

use wicked_council::types::{Category, Confidence, Dispatcher, InputMode, Vote};
use wicked_council::{AgenticCli, CouncilTask};

use super::{CONTINUE_WITHOUT_TEAM, TEAM_TRANSPORT_GATE};
use crate::team::events as tev;
use crate::team::publish::tests::{rig, Rig};
use crate::team::publish::{TeamConfig, TEAM_OUTBOX_FILE};
use crate::workflow::{HumanDecision, StepInput, StepOutput, StepRunner, StepStatus};
use crate::{Core, CoreEvent, HumanConfirm, LaunchSpec, SessionStatus};
use wicked_apps_core::ToNode;

struct StubDispatcher;
impl Dispatcher for StubDispatcher {
    fn dispatch(&self, cli: &AgenticCli, _t: &CouncilTask) -> Option<Vote> {
        Some(Vote {
            cli: cli.key.clone(),
            recommendation: "1".into(),
            top_risk: "none".into(),
            change_my_mind: "no".into(),
            disqualifier: None,
            confidence: Confidence::default(),
            provenance: "stub".into(),
        })
    }
}

/// Counts every worker turn: "no dispatch" is asserted as zero turns.
#[derive(Default)]
struct CountingRunner(AtomicUsize);
impl StepRunner for CountingRunner {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        self.0.fetch_add(1, AtomicOrdering::SeqCst);
        StepOutput {
            run_id: i.run_id.clone(),
            unit_ix: i.unit_ix,
            attempt: i.attempt,
            output: "done".into(),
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
        // Per seat, so a test can tell which seat's template a unit carries.
        headless_invocation: format!("unused-{key} {{PROMPT}}"),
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

/// A fast bound: 3 retries 40 ms apart, 30 ms per bus write, a 300 ms final-pass budget.
fn fast(rig: &Rig) -> TeamConfig {
    TeamConfig::new(Some(rig.bus.clone()), Some(rig.outbox.clone()))
        .with_schedule(vec![Duration::from_millis(40); 3])
        .with_attempt_wait(Duration::from_millis(30))
        // T5: a teamed unit's worker waits for S's `ledger.folded`; with no supervisor on the
        // bus in these fixtures it synthesizes after this budget (an empty ledger: no pause).
        .with_final_pass_budget(Duration::from_millis(300))
        .with_gate_poll(Duration::from_millis(20))
}

struct Engine {
    core: Core,
    runner: Arc<CountingRunner>,
    events: Receiver<CoreEvent>,
    db: String,
}

/// (core#1305) Drop the engine and wait until its actor thread has returned, so its store
/// connection is closed before the test reopens the file. A fixed sleep raced the actor's teardown
/// on Windows (`database is locked` at the boot reopen). Every Core clone must be gone by then.
fn stop(e: Engine) {
    let exited = e.core.actor_exit_for_test();
    drop(e);
    assert_eq!(
        exited.wait_until(std::time::Instant::now() + crate::test_env::PATIENT),
        Some(true),
        "the dropped engine's actor never returned"
    );
}

fn engine(rig: &Rig, cfg: TeamConfig) -> Engine {
    let db = rig.dir.join("core.db").to_string_lossy().into_owned();
    engine_on(&db, cfg)
}

fn engine_on(db: &str, cfg: TeamConfig) -> Engine {
    let runner = Arc::new(CountingRunner::default());
    let core = Core::spawn_with_engine_team(
        db.to_string(),
        Arc::new(StubDispatcher),
        runner.clone(),
        cfg,
    );
    let events = core.subscribe();
    core.ping();
    Engine {
        core,
        runner,
        events,
        db: db.to_string(),
    }
}

/// (core#1916) A launch reads the seat floor from the process environment
/// (`container_floor::host_floor_chosen`, via `distribute::launch_benched`), once in `launch_run`
/// and again when the actor plans the run after `launch_run` has returned. Tests that set
/// `WICKED_SEAT_FLOOR` hold `ENV_LOCK` for writing, so a launch here holds it for reading until a
/// `ping` (queued behind the planning) comes back: it never sees another test's floor.
fn floor_read_lock() -> std::sync::RwLockReadGuard<'static, ()> {
    crate::test_env::ENV_LOCK
        .read()
        .unwrap_or_else(|p| p.into_inner())
}

/// Launch a two-unit TEAM run: its def is the engine's composed per-run def (D1's marker).
fn launch_team(e: &Engine, run: &str) {
    launch_team_with(e, run, HumanConfirm::None);
}

fn launch_team_with(e: &Engine, run: &str, human_confirm: HumanConfirm) {
    let def: crate::workflow::WorkflowDef = serde_json::from_value(serde_json::json!({
        "id": format!("{run}:plan-1"),
        "phases": [
            {"id": "understand", "kind": "build", "gate": "auto"},
            {"id": "build", "kind": "build", "gate": "auto"}
        ]
    }))
    .unwrap();
    e.core
        .register_composed(def)
        .expect("composed def registers");
    let _floor = floor_read_lock();
    e.core
        .launch_run(LaunchSpec {
            scope: None,
            base_ref: None,
            project_id: None,
            problem: "p1 team run".into(),
            clis: vec![cli("a"), cli("b")],
            entity_mode: crate::EntityMode::Shared,
            session_id: run.into(),
            human_confirm,
            auto_deliver: false,
            repo_ref: None,
            workflow: Some(format!("{run}:plan-1")),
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
            qe_acceptance: Default::default(),
        })
        .expect("launch");
    // (core#1916) Planning (and its seat-floor read) runs after launch_run returns.
    e.core.ping();
}

/// Poll until `cond` holds, generously (slow Windows runners), returning early.
fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

fn status(e: &Engine, run: &str) -> Option<SessionStatus> {
    e.core
        .sessions_detail()
        .ok()?
        .into_iter()
        .find(|v| v.session.id == run)
        .map(|v| v.session.status)
}

fn wait_status(e: &Engine, run: &str, want: SessionStatus) {
    wait_for(&format!("{run} to reach {want:?}"), || {
        status(e, run) == Some(want)
    });
}

fn drain_events(e: &Engine) -> Vec<CoreEvent> {
    e.events.try_iter().collect()
}

fn awaiting_kinds(evs: &[CoreEvent], run: &str) -> Vec<String> {
    evs.iter()
        .filter_map(|ev| match ev {
            CoreEvent::AwaitingHuman {
                session, gate_kind, ..
            } if session == run => Some(gate_kind.clone()),
            _ => None,
        })
        .collect()
}

fn resumed(evs: &[CoreEvent], run: &str) -> usize {
    evs.iter()
        .filter(|ev| matches!(ev, CoreEvent::Resumed { session, .. } if session == run))
        .count()
}

fn approve(amend: Option<&str>) -> HumanDecision {
    HumanDecision::Approve {
        amend: amend.map(str::to_string),
        amend_scope: crate::workflow::AmendScope::Cursor,
    }
}

fn outbox_has_run_tombstone(rig: &Rig, run: &str) -> bool {
    rig.outbox_lines()
        .iter()
        .any(|l| l["superseded_run"] == run)
}

fn unit_transports(e: &Engine, run: &str) -> Vec<Option<String>> {
    e.core
        .run_team(run)
        .unwrap()
        .expect("a team run")
        .units
        .into_iter()
        .map(|u| u.transport)
        .collect()
}

// ── §4.8 row 1 / P1 (b), (e) ─────────────────────────────────────────────────────────────────────

/// §4.8 row 1 — `path.started` fails past the bound: (a) `transport: none` + reason persisted on
/// the run and in EVERY unit's snapshot, stamped before the unit's turn (the stamp reads the run's
/// state at dispatch); (b) nothing for the run on the bus, ever; (c) no team row to reference;
/// (d) the `superseded_run` tombstone precedes the store write, and a replay after the bus returns
/// publishes nothing. The run is never armed for the supervisor (`live_team_runs`).
#[test]
fn row1_path_started_fails_past_the_bound_the_run_proceeds_unteamed() {
    let rig = rig("row1");
    rig.refuse(&[]);
    let e = engine(&rig, fast(&rig));
    launch_team(&e, "r1");
    wait_status(&e, "r1", SessionStatus::Completed);
    assert_eq!(e.runner.0.load(AtomicOrdering::SeqCst), 2);
    let view = e.core.run_team("r1").unwrap().expect("a team run");
    assert_eq!(view.transport, "none");
    assert!(
        view.reason
            .as_deref()
            .unwrap_or("")
            .contains(tev::PATH_STARTED),
        "{view:?}"
    );
    assert_eq!(unit_transports(&e, "r1"), vec![Some("none".into()); 2]);
    assert!(outbox_has_run_tombstone(&rig, "r1"));
    assert!(rig.types("r1").is_empty());
    rig.allow();
    let r = e.core.replay_team_outbox().unwrap();
    assert!(r.published.is_empty(), "{r:?}");
    assert!(
        rig.types("r1").is_empty(),
        "replay publishes nothing for the run"
    );
    assert!(e.core.live_team_runs().unwrap().is_empty());
}

/// P1 (b) — no CoreEvent discloses the fallback: the persisted state and the read route do.
#[test]
fn p1_b_no_core_event_is_named_team_transport_disabled() {
    let needle = ["team", "Transport", "Disabled"].concat();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut hits = Vec::new();
    let mut stack = vec![root.join("src"), root.join("crates")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                if p.file_name()
                    .is_some_and(|n| n == "target" || n == "node_modules")
                {
                    continue;
                }
                stack.push(p);
            } else if p
                .extension()
                .is_some_and(|x| x == "rs" || x == "ts" || x == "js")
            {
                let src = std::fs::read_to_string(&p).unwrap_or_default();
                if src.to_lowercase().contains(&needle.to_lowercase()) {
                    hits.push(p.display().to_string());
                }
            }
        }
    }
    assert!(hits.is_empty(), "no `{needle}` event may exist: {hits:?}");
}

// ── §4.8 row 2 / P1 (b), (e) ─────────────────────────────────────────────────────────────────────

/// Launch with `plan.accepted` refused and wait for the `team_transport` pause.
fn paused_on_plan(name: &str) -> (Rig, Engine) {
    let rig = rig(name);
    rig.refuse(&[tev::PLAN_ACCEPTED]);
    let e = engine(&rig, fast(&rig));
    launch_team(&e, name);
    wait_status(&e, name, SessionStatus::AwaitingHuman);
    (rig, e)
}

/// §4.8 row 2 — `plan.accepted` fails past the bound: (a) the pause is durable (session +
/// open gate row, `gate_kind: team_transport`, the reason in the prompt), no unit dispatched;
/// (b) the run's earlier facts (`path.started`) but neither `plan.accepted` nor anything E queued
/// after it; (c) nothing on the bus references the missing plan; (d) approve publishes the queued
/// lines in order and the run proceeds teamed.
#[test]
fn row2_plan_accepted_fails_past_the_bound_the_run_pauses_team_transport() {
    let (rig, e) = paused_on_plan("row2");
    let evs = drain_events(&e);
    assert_eq!(awaiting_kinds(&evs, "row2"), vec!["team_transport"]);
    let prompt = evs
        .iter()
        .find_map(|ev| match ev {
            CoreEvent::AwaitingHuman { prompt, .. } => Some(prompt.clone()),
            _ => None,
        })
        .unwrap();
    assert!(prompt.contains(tev::PLAN_ACCEPTED), "{prompt}");
    assert_eq!(
        e.runner.0.load(AtomicOrdering::SeqCst),
        0,
        "no unit dispatched"
    );
    assert_eq!(rig.types("row2"), vec![tev::PATH_STARTED]);
    let view = e.core.run_team("row2").unwrap().unwrap();
    assert_eq!(view.transport, "bus");
    assert_eq!(view.pending.as_deref(), Some(tev::PLAN_ACCEPTED));

    rig.allow();
    let s = e.core.confirm_gate("row2", approve(None)).unwrap();
    assert_eq!(
        s,
        SessionStatus::Executing,
        "the reply waits for the acknowledgement"
    );
    wait_status(&e, "row2", SessionStatus::Completed);
    // `path.ended` is published after the run completes (not required): wait for it.
    wait_for("path.ended", || {
        rig.types("row2").last().map(String::as_str) == Some(tev::PATH_ENDED)
    });
    // The engine's facts in FIFO order (the team_transport gate, then T5's unit-review gate of
    // each unit); each unit's own R facts (T5) ride the attempt's lane beside them.
    let types = rig.types("row2");
    let engine_facts: Vec<&str> = types
        .iter()
        .map(String::as_str)
        .filter(|t| *t != tev::STEP_CLAIMED && *t != tev::STEP_COMPLETED)
        .collect();
    assert_eq!(
        engine_facts,
        vec![
            tev::PATH_STARTED,
            tev::PLAN_ACCEPTED,
            tev::GATE_OPENED,
            tev::GATE_DECIDED,
            tev::GATE_OPENED,
            tev::GATE_DECIDED,
            tev::GATE_OPENED,
            tev::GATE_DECIDED,
            tev::PATH_ENDED
        ]
    );
    assert_eq!(
        types.iter().filter(|t| *t == tev::STEP_CLAIMED).count(),
        2,
        "one step.claimed per unit: {types:?}"
    );
    assert_eq!(e.runner.0.load(AtomicOrdering::SeqCst), 2);
    assert_eq!(e.core.run_team("row2").unwrap().unwrap().transport, "bus");
}

/// §4.8 row 2, answered "continue without team" / P1 (e): the tombstone is written before
/// `transport: none` is persisted; the run proceeds un-teamed (every unit `transport: none`);
/// once the bus returns, the live drain and `replay_team_outbox` publish ZERO rows for the run.
#[test]
fn row2_continue_without_team_publishes_nothing_more_for_the_run() {
    let (rig, e) = paused_on_plan("row2c");
    let s = e
        .core
        .confirm_gate("row2c", approve(Some(super::CONTINUE_WITHOUT_TEAM)))
        .unwrap();
    assert_eq!(s, SessionStatus::Executing);
    wait_status(&e, "row2c", SessionStatus::Completed);
    assert!(outbox_has_run_tombstone(&rig, "row2c"));
    let view = e.core.run_team("row2c").unwrap().unwrap();
    assert_eq!(view.transport, "none");
    assert_eq!(unit_transports(&e, "row2c"), vec![Some("none".into()); 2]);
    let before = rig.types("row2c");
    assert_eq!(before, vec![tev::PATH_STARTED]);
    rig.allow();
    let r = e.core.replay_team_outbox().unwrap();
    assert!(r.published.is_empty(), "{r:?}");
    assert_eq!(rig.types("row2c"), before, "zero rows after the fallback");
}

/// §4.8 row 2, answered reject / P1 (e): tombstone, then cancel; only `path.ended` is published
/// for the rejected run once the bus returns.
#[test]
fn row2_reject_publishes_only_path_ended() {
    let (rig, e) = paused_on_plan("row2r");
    let s = e.core.confirm_gate("row2r", HumanDecision::Reject).unwrap();
    assert_eq!(s, SessionStatus::Cancelled);
    assert!(outbox_has_run_tombstone(&rig, "row2r"));
    rig.allow();
    e.core.replay_team_outbox().unwrap();
    wait_for("path.ended on the bus", || {
        rig.types("row2r") == vec![tev::PATH_STARTED, tev::PATH_ENDED]
    });
    e.core.replay_team_outbox().unwrap();
    assert_eq!(rig.types("row2r"), vec![tev::PATH_STARTED, tev::PATH_ENDED]);
    assert_eq!(e.runner.0.load(AtomicOrdering::SeqCst), 0);
}

// ── §4.8 rows 3 and 4 / P1 (b), (g) ──────────────────────────────────────────────────────────────

/// §4.8 row 3 / P1 (g) — `gate.opened` fails past the bound: (a) the pause is durable as every
/// pause; (b) not `gate.opened`, nor E's later facts; (c) `gate.decided` cannot land first, so it
/// never dangles — checked while the answer retries, and after replay; (d) it lands in order when
/// the bus returns.
#[test]
fn row3_gate_opened_fails_gate_decided_never_lands_before_it() {
    let (rig, e) = paused_on_plan("row3");
    // The plan fact may now land, but the gate's own gate.opened is refused.
    rig.refuse(&[tev::GATE_OPENED]);
    let s = e.core.confirm_gate("row3", approve(None)).unwrap();
    assert_eq!(
        s,
        SessionStatus::AwaitingHuman,
        "still paused: the decision cannot land"
    );
    let t = rig.types("row3");
    assert!(!t.contains(&tev::GATE_DECIDED.to_string()), "{t:?}");
    assert!(!t.contains(&tev::GATE_OPENED.to_string()), "{t:?}");
    e.core.replay_team_outbox().unwrap();
    let t = rig.types("row3");
    assert!(
        !t.contains(&tev::GATE_DECIDED.to_string()),
        "after replay: {t:?}"
    );
    rig.allow();
    e.core.replay_team_outbox().unwrap();
    let t = rig.types("row3");
    let opened = t
        .iter()
        .position(|x| x == tev::GATE_OPENED)
        .expect("opened");
    let decided = t
        .iter()
        .position(|x| x == tev::GATE_DECIDED)
        .expect("decided");
    assert!(opened < decided, "{t:?}");
    assert_eq!(e.runner.0.load(AtomicOrdering::SeqCst), 0);
}

/// §4.8 row 4 / P1 (b) — `gate.decided` fails past the bound: (a) the decision is in the resolved
/// interaction row and the run STAYS paused `team_transport` (a fresh gate); no `Resumed`, no
/// dispatch; (b) `gate.opened` but not its decision; (c) nothing references the missing decision;
/// (d) as row 2 — a later approve lands it and the run proceeds.
#[test]
fn row4_gate_decided_fails_past_the_bound_the_run_stays_paused() {
    let (rig, e) = paused_on_plan("row4");
    rig.refuse(&[tev::GATE_DECIDED]);
    drain_events(&e);
    let s = e.core.confirm_gate("row4", approve(None)).unwrap();
    assert_eq!(s, SessionStatus::AwaitingHuman);
    assert_eq!(status(&e, "row4"), Some(SessionStatus::AwaitingHuman));
    let evs = drain_events(&e);
    assert_eq!(resumed(&evs, "row4"), 0, "no Resumed");
    assert_eq!(awaiting_kinds(&evs, "row4"), vec!["team_transport"]);
    assert_eq!(e.runner.0.load(AtomicOrdering::SeqCst), 0, "no dispatch");
    let t = rig.types("row4");
    assert!(t.contains(&tev::GATE_OPENED.to_string()), "{t:?}");
    assert!(!t.contains(&tev::GATE_DECIDED.to_string()), "{t:?}");
    rig.allow();
    assert_eq!(
        e.core.confirm_gate("row4", approve(None)).unwrap(),
        SessionStatus::Executing
    );
    wait_status(&e, "row4", SessionStatus::Completed);
    assert!(resumed(&drain_events(&e), "row4") >= 1);
}

// ── §4.8 row 6 ───────────────────────────────────────────────────────────────────────────────────

/// §4.8 row 6 — bus absent at boot: (a) `transport: none` on the run, snapshots built locally
/// with `ledger_source: no_bus`; (b) nothing; (c) no `gate.opened` is published; (d) nothing —
/// no line is generated or spooled without a bus (the outbox is never created).
#[test]
fn row6_bus_absent_at_boot_the_run_is_unteamed_and_nothing_spools() {
    let rig = rig("row6");
    let cfg = TeamConfig::new(None, Some(rig.outbox.clone()));
    let e = engine(&rig, cfg);
    launch_team(&e, "row6");
    wait_status(&e, "row6", SessionStatus::Completed);
    let view = e.core.run_team("row6").unwrap().unwrap();
    assert_eq!(view.transport, "none");
    assert!(view.reason.unwrap().contains("no bus"));
    assert!(view
        .units
        .iter()
        .all(|u| u.transport.as_deref() == Some("none")
            && u.ledger_source.as_deref() == Some("no_bus")));
    assert!(!rig.outbox.exists(), "nothing spooled without a bus");
    assert!(rig.types("row6").is_empty());
    assert!(
        e.core.replay_team_outbox().is_err(),
        "no bus to replay onto"
    );
}

// ── §4.8 row 12 / P1 (f) ─────────────────────────────────────────────────────────────────────────

/// Leave a store whose team run waits on `path.started` (spooled, bus refusing, a long bound),
/// then drop the engine — the daemon died before the fallback was persisted.
fn crashed_mid_path_started(rig: &Rig, run: &str) -> String {
    rig.refuse(&[]);
    let slow = TeamConfig::new(Some(rig.bus.clone()), Some(rig.outbox.clone()))
        .with_final_pass_budget(Duration::from_millis(300))
        .with_schedule(vec![Duration::from_secs(600)])
        .with_attempt_wait(Duration::from_millis(30));
    let e = engine(rig, slow);
    launch_team(&e, run);
    wait_for("path.started spooled", || {
        rig.outbox_lines()
            .iter()
            .any(|l| l["type"] == tev::PATH_STARTED)
    });
    let db = e.db.clone();
    let view = e.core.run_team(run).unwrap().unwrap();
    assert_eq!(view.transport, "pending");
    stop(e);
    db
}

/// §4.8 row 12 / P1 (f) — crash between the tombstone and the store write: (a) on boot the run is
/// `transport: none`; (b) nothing for the superseded facts; (c) none; (d) the tombstone is already
/// written ⇒ the boot drain and `replay_team_outbox` publish nothing for the run.
#[test]
fn row12_crash_between_tombstone_and_store_write_boots_unteamed() {
    let rig = rig("row12");
    let db = crashed_mid_path_started(&rig, "row12");
    // The tombstone reached the outbox; the store write did not.
    crate::team::publish::supersede_run_at(&rig.outbox, "row12", tev::PATH_STARTED, "bound")
        .unwrap();
    let e = engine_on(&db, fast(&rig));
    rig.allow();
    let view = e.core.run_team("row12").unwrap().unwrap();
    assert_eq!(view.transport, "none");
    e.core.replay_team_outbox().unwrap();
    assert!(rig.types("row12").is_empty(), "{:?}", rig.types("row12"));
}

/// P1 (f), the earlier crash: no tombstone yet either. Boot writes it BEFORE persisting
/// `transport: none`, so the boot drain and a replay publish nothing for the run.
#[test]
fn p1_f_crash_before_the_tombstone_boot_writes_it_first() {
    let rig = rig("f");
    let db = crashed_mid_path_started(&rig, "rf");
    assert!(!outbox_has_run_tombstone(&rig, "rf"));
    let e = engine_on(&db, fast(&rig));
    assert!(outbox_has_run_tombstone(&rig, "rf"));
    rig.allow();
    assert_eq!(e.core.run_team("rf").unwrap().unwrap().transport, "none");
    e.core.replay_team_outbox().unwrap();
    assert!(rig.types("rf").is_empty());
}

// ── P1 (c) ───────────────────────────────────────────────────────────────────────────────────────

/// P1 (c) — the actor thread never blocks on a publish: another connection holds the bus
/// EXCLUSIVE for longer than the whole retry bound (the acceptance's 60 s, scaled with the
/// bound) while a team run waits on its `path.started`; every `ping` and `subscribe` round-trip
/// through the actor is answered promptly the whole time.
#[test]
fn p1_c_the_actor_answers_while_the_bus_is_locked() {
    let rig = rig("c");
    let cfg = TeamConfig::new(Some(rig.bus.clone()), Some(rig.outbox.clone()))
        .with_final_pass_budget(Duration::from_millis(300))
        .with_schedule(vec![Duration::from_millis(300); 4])
        .with_attempt_wait(Duration::from_millis(250));
    // Held for at least twice the bound AND until the run has fallen back (so the lock outlives
    // every retry however slow the runner), capped generously.
    let min_hold = cfg.bound() * 2;
    let e = engine(&rig, cfg);
    let holder = rusqlite::Connection::open(&rig.bus).unwrap();
    holder.execute_batch("BEGIN EXCLUSIVE;").unwrap();
    launch_team(&e, "rc");
    let start = Instant::now();
    let mut worst = Duration::ZERO;
    let mut rounds = 0u32;
    loop {
        let t = Instant::now();
        e.core.ping();
        let _sub = e.core.subscribe();
        e.core.sessions().unwrap();
        let fell_back = e
            .core
            .run_team("rc")
            .ok()
            .flatten()
            .is_some_and(|v| v.transport == "none");
        worst = worst.max(t.elapsed());
        rounds += 1;
        if (start.elapsed() >= min_hold && fell_back) || start.elapsed() > Duration::from_secs(60) {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    holder.execute_batch("COMMIT;").unwrap();
    assert!(
        rounds > 10,
        "the actor was probed throughout ({rounds} rounds)"
    );
    assert!(
        worst < Duration::from_secs(2),
        "an actor round-trip took {worst:?} while the bus was locked"
    );
    wait_status(&e, "rc", SessionStatus::Completed);
    assert_eq!(e.core.run_team("rc").unwrap().unwrap().transport, "none");
}

/// The outbox a test engine writes is the one it was handed — never a real home's.
#[test]
fn test_engines_write_only_their_temp_outbox() {
    let (rig, e) = paused_on_plan("hyg");
    drop(e);
    assert_eq!(rig.outbox.file_name().unwrap(), TEAM_OUTBOX_FILE);
    assert!(rig.outbox.starts_with(std::env::temp_dir()));
    assert!(!rig.outbox_lines().is_empty());
}

/// A run cancelled while its `path.started` is in flight: the cancel tombstones the run, so the
/// fact never lands (no path that will not end), and a late acknowledgement dispatches nothing.
#[test]
fn a_run_cancelled_while_its_fact_is_in_flight_dispatches_nothing() {
    let rig = rig("cancelled");
    rig.refuse(&[]);
    let cfg = TeamConfig::new(Some(rig.bus.clone()), Some(rig.outbox.clone()))
        .with_final_pass_budget(Duration::from_millis(300))
        .with_schedule(vec![Duration::from_millis(200); 3])
        .with_attempt_wait(Duration::from_millis(30));
    let e = engine(&rig, cfg);
    launch_team(&e, "rx");
    wait_for("the run to wait on path.started", || {
        e.core
            .run_team("rx")
            .ok()
            .flatten()
            .and_then(|v| v.pending)
            .as_deref()
            == Some(tev::PATH_STARTED)
    });
    assert_eq!(e.core.cancel_run("rx").unwrap(), SessionStatus::Cancelled);
    wait_for("the cancel's run tombstone", || {
        outbox_has_run_tombstone(&rig, "rx")
    });
    rig.allow();
    // Past every retry of the in-flight fact (3 × 200 ms), and a replay on top.
    std::thread::sleep(Duration::from_millis(900));
    e.core.replay_team_outbox().unwrap();
    e.core.ping();
    assert!(rig.types("rx").is_empty(), "{:?}", rig.types("rx"));
    assert_eq!(status(&e, "rx"), Some(SessionStatus::Cancelled));
    assert_eq!(e.runner.0.load(AtomicOrdering::SeqCst), 0);
}

// ── Boot reconcile: an answer recorded before a crash is FINISHED, never asked again ─────────────

/// Leave the store as a crash leaves it right after `answer_transport_gate` persisted
/// `Superseding` (the gate row answered) and before the publisher's `TeamSuperseded` came back:
/// no tombstone in the outbox yet. `reject` picks the recorded answer.
fn crashed_mid_answer(name: &str, reject: bool) -> (Rig, String) {
    let (rig, e) = paused_on_plan(name);
    let db = e.db.clone();
    stop(e);
    let mut store = wicked_apps_core::open_store_any(Some(&db)).expect("store opens");
    let mut session = crate::domain::get_session(&store, name).unwrap().unwrap();
    let team = session.team.as_mut().expect("team state");
    let pending = team.pending.as_mut().expect("paused on plan.accepted");
    assert_eq!(pending.stage, crate::domain::PendingStage::Paused);
    pending.stage = crate::domain::PendingStage::Superseding;
    if reject {
        pending.then = crate::domain::TeamBlocked::Cancel;
    }
    crate::domain::put_node(&mut store, session.to_node()).unwrap();
    let answer = if reject {
        r#"{"approve":false,"action":"reject","amend":null}"#.to_string()
    } else {
        format!(r#"{{"approve":true,"action":"approve","amend":"{CONTINUE_WITHOUT_TEAM}"}}"#)
    };
    crate::interaction::resolve_open_for_session(
        &mut store,
        name,
        crate::interaction::InteractionStatus::Answered,
        Some(answer),
        crate::interaction::now_millis(),
    )
    .unwrap();
    drop(store);
    assert!(!outbox_has_run_tombstone(&rig, name));
    (rig, db)
}

fn open_team_gates(db: &str, run: &str) -> usize {
    let store = wicked_apps_core::open_store_any(Some(db)).expect("store opens");
    crate::interaction::list_interactions(
        &store,
        Some(run),
        Some(crate::interaction::InteractionStatus::Open),
    )
    .unwrap()
    .len()
}

fn amended_units(e: &Engine, run: &str) -> usize {
    e.core
        .sessions_detail()
        .unwrap()
        .into_iter()
        .filter(|v| v.session.id == run)
        .flat_map(|v| v.units)
        .filter(|u| u.description.contains("operator amendment"))
        .count()
}

/// Boot after a crash mid "continue without team": the recorded answer is finished — tombstone
/// re-issued FIRST, `transport: none` persisted, no gate opened (so the generic confirm path can
/// never take the transport answer as a unit amendment); the run resumes un-teamed like any run
/// the restart orphaned, and the row-12 rule holds: a replay publishes nothing more for it.
#[test]
fn boot_finishes_a_continue_without_team_answer_recorded_before_the_crash() {
    let (rig, db) = crashed_mid_answer("bootc", false);
    let e = engine_on(&db, fast(&rig));
    assert!(outbox_has_run_tombstone(&rig, "bootc"));
    let view = e.core.run_team("bootc").unwrap().unwrap();
    assert_eq!(view.transport, "none", "{view:?}");
    assert_eq!(view.pending, None);
    assert_eq!(open_team_gates(&db, "bootc"), 0, "no gate is asked again");
    assert_ne!(status(&e, "bootc"), Some(SessionStatus::AwaitingHuman));
    assert!(
        e.core
            .confirm_gate("bootc", approve(Some(CONTINUE_WITHOUT_TEAM)))
            .is_err(),
        "no gate to answer"
    );
    // The daemon restarted, so the run resumes the way every orphaned run does.
    e.core.resume_run("bootc").unwrap();
    wait_status(&e, "bootc", SessionStatus::Completed);
    assert_eq!(
        amended_units(&e, "bootc"),
        0,
        "no generic amendment on any unit"
    );
    assert_eq!(unit_transports(&e, "bootc"), vec![Some("none".into()); 2]);
    rig.allow();
    e.core.replay_team_outbox().unwrap();
    assert_eq!(rig.types("bootc"), vec![tev::PATH_STARTED]);
}

/// Boot after a crash mid reject: the recorded answer is finished — tombstone first, then the
/// run is cancelled at boot with no new gate; only `path.ended` joins `path.started` on the bus.
#[test]
fn boot_finishes_a_reject_answer_recorded_before_the_crash() {
    let (rig, db) = crashed_mid_answer("bootr", true);
    let e = engine_on(&db, fast(&rig));
    assert!(outbox_has_run_tombstone(&rig, "bootr"));
    assert_eq!(status(&e, "bootr"), Some(SessionStatus::Cancelled));
    assert_eq!(open_team_gates(&db, "bootr"), 0);
    assert_eq!(e.runner.0.load(AtomicOrdering::SeqCst), 0);
    rig.allow();
    e.core.replay_team_outbox().unwrap();
    wait_for("path.ended", || {
        rig.types("bootr") == vec![tev::PATH_STARTED, tev::PATH_ENDED]
    });
}

/// Boot after a crash while a REQUIRED fact was still publishing (no answer recorded): the pause
/// re-opens WITH its pending fact kept paused, so `answer_transport_gate` — never the generic
/// confirm path — takes the reply.
#[test]
fn boot_reopens_a_publishing_fact_as_a_transport_gate_the_team_handler_answers() {
    let rig = rig("bootp");
    rig.refuse(&[tev::PLAN_ACCEPTED]);
    let slow = TeamConfig::new(Some(rig.bus.clone()), Some(rig.outbox.clone()))
        .with_final_pass_budget(Duration::from_millis(300))
        .with_schedule(vec![Duration::from_secs(600)])
        .with_attempt_wait(Duration::from_millis(30));
    let e = engine(&rig, slow);
    launch_team(&e, "bootp");
    wait_for("plan.accepted in flight", || {
        e.core
            .run_team("bootp")
            .ok()
            .flatten()
            .and_then(|v| v.pending)
            .as_deref()
            == Some(tev::PLAN_ACCEPTED)
    });
    let db = e.db.clone();
    stop(e);
    let e = engine_on(&db, fast(&rig));
    assert_eq!(status(&e, "bootp"), Some(SessionStatus::AwaitingHuman));
    let view = e.core.run_team("bootp").unwrap().unwrap();
    assert_eq!(view.pending.as_deref(), Some(tev::PLAN_ACCEPTED));
    assert!(
        e.core
            .confirm_gate("bootp", HumanDecision::RequestChanges { note: None })
            .is_err(),
        "the team handler refuses request-changes on a transport gate"
    );
    let s = e
        .core
        .confirm_gate("bootp", approve(Some(CONTINUE_WITHOUT_TEAM)))
        .unwrap();
    assert_eq!(s, SessionStatus::Executing);
    wait_status(&e, "bootp", SessionStatus::Completed);
    assert_eq!(amended_units(&e, "bootp"), 0);
    assert_eq!(e.core.run_team("bootp").unwrap().unwrap().transport, "none");
}

// ── Boot reconcile covers TERMINAL team runs too (#623 review round 3) ───────────────────────────

/// Set `run`'s persisted status, as a terminal transition's `put_node` leaves it.
fn set_status(db: &str, run: &str, to: SessionStatus) {
    let mut store = wicked_apps_core::open_store_any(Some(db)).expect("store opens");
    let mut s = crate::domain::get_session(&store, run).unwrap().unwrap();
    s.status = to;
    crate::domain::put_node(&mut store, s.to_node()).unwrap();
}

fn path_ended_statuses(rig: &Rig, run: &str) -> Vec<String> {
    let c = rig.conn();
    let mut st = c
        .prepare("SELECT payload FROM events WHERE event_type = ?1 ORDER BY event_id")
        .unwrap();
    st.query_map([tev::PATH_ENDED], |r| r.get::<_, String>(0))
        .unwrap()
        .filter_map(|r| r.ok())
        .map(|p| serde_json::from_str::<serde_json::Value>(&p).unwrap())
        .filter(|p| p["run_id"] == run)
        .map(|p| p["status"].as_str().unwrap_or("").to_string())
        .collect()
}

/// Crash between a terminal `put_node(Cancelled)` and the publisher writing the run tombstone,
/// while the run's `path.started` is still spooled: boot tombstones the terminal run BEFORE the
/// boot drain, so neither the drain nor a replay opens a path that never ends.
#[test]
fn boot_tombstones_a_run_cancelled_before_its_tombstone_was_written() {
    let rig = rig("bootx");
    let db = crashed_mid_path_started(&rig, "bootx");
    set_status(&db, "bootx", SessionStatus::Cancelled);
    assert!(!outbox_has_run_tombstone(&rig, "bootx"));
    rig.allow();
    let e = engine_on(&db, fast(&rig));
    assert!(outbox_has_run_tombstone(&rig, "bootx"));
    e.core.ping();
    e.core.replay_team_outbox().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(rig.types("bootx").is_empty(), "{:?}", rig.types("bootx"));
    assert!(e.core.run_team("bootx").unwrap().unwrap().ended);
}

/// A teamed run reached `status` and the crash came before its `path.started` was followed by
/// `path.ended` (nothing spooled): boot publishes exactly ONE `path.ended` with that status, and
/// marks the run ended so a later boot publishes nothing more.
fn boot_ends_a_teamed_terminal_run(name: &str, status: SessionStatus, want: &str) {
    let rig = rig(name);
    rig.refuse(&[tev::PATH_ENDED]);
    // A retry schedule this engine never reaches: its publisher cannot land path.ended later.
    let slow = TeamConfig::new(Some(rig.bus.clone()), Some(rig.outbox.clone()))
        .with_final_pass_budget(Duration::from_millis(300))
        .with_schedule(vec![Duration::from_secs(600)])
        .with_attempt_wait(Duration::from_millis(30));
    let e = engine(&rig, slow);
    launch_team(&e, name);
    wait_status(&e, name, SessionStatus::Completed);
    wait_for("path.ended spooled", || {
        rig.outbox_lines()
            .iter()
            .any(|l| l["type"] == tev::PATH_ENDED)
    });
    let db = e.db.clone();
    stop(e);
    if status != SessionStatus::Completed {
        set_status(&db, name, status);
    }
    // The crash came before path.ended was even spooled.
    let _ = std::fs::remove_file(&rig.outbox);
    rig.allow();
    assert!(path_ended_statuses(&rig, name).is_empty());
    let e = engine_on(&db, fast(&rig));
    wait_for("path.ended", || !path_ended_statuses(&rig, name).is_empty());
    wait_for("the run marked ended", || {
        e.core.run_team(name).unwrap().unwrap().ended
    });
    stop(e);
    let e = engine_on(&db, fast(&rig));
    e.core.ping();
    e.core.replay_team_outbox().unwrap();
    assert_eq!(path_ended_statuses(&rig, name), vec![want.to_string()]);
    assert!(
        rig.outbox_lines().is_empty(),
        "a later boot spools nothing more"
    );
}

#[test]
fn boot_publishes_one_path_ended_for_a_completed_teamed_run() {
    boot_ends_a_teamed_terminal_run("bootok", SessionStatus::Completed, "completed");
}

#[test]
fn boot_publishes_one_path_ended_for_a_failed_teamed_run() {
    boot_ends_a_teamed_terminal_run("bootfail", SessionStatus::Failed, "failed");
}

// ── A held confirm_gate reply never outlives its run (#623 review round 4) ───────────────────────

/// Answer approve on `run`'s `team_transport` pause from another thread while the test holds
/// the publisher off the outbox (its lock): the reply is HELD waiting on the ack.
fn hold_reply(e: &Engine, run: &str) -> std::sync::mpsc::Receiver<anyhow::Result<SessionStatus>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let core = e.core.clone();
    let run = run.to_string();
    std::thread::spawn(move || {
        let _ = tx.send(core.confirm_gate(&run, approve(None)));
    });
    wait_for("the reply to be held", || e.core.held_team_replies() == 1);
    rx
}

/// Cancelled while a team_transport approve waits on the publisher: the held reply is settled
/// from the run's durable status at once (Ok(Cancelled)), never left to hang, and the actor holds
/// no reply afterwards.
#[test]
fn a_held_reply_is_settled_when_the_run_is_cancelled_before_the_ack() {
    let (rig, e) = paused_on_plan("held-c");
    let m = crate::team::publish::outbox_mutex(&rig.outbox);
    let lock = m.lock().unwrap();
    let rx = hold_reply(&e, "held-c");
    assert_eq!(
        e.core.cancel_run("held-c").unwrap(),
        SessionStatus::Cancelled
    );
    let got = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the held reply is answered promptly");
    assert_eq!(got.unwrap(), SessionStatus::Cancelled);
    assert_eq!(e.core.held_team_replies(), 0);
    drop(lock);
}

/// The same when the run reaches Failed by any other path: the durable status settles the reply
/// on the actor's next command.
#[test]
fn a_held_reply_is_settled_when_the_run_fails_before_the_ack() {
    let (rig, e) = paused_on_plan("held-f");
    let m = crate::team::publish::outbox_mutex(&rig.outbox);
    let lock = m.lock().unwrap();
    let rx = hold_reply(&e, "held-f");
    set_status(&e.db, "held-f", SessionStatus::Failed);
    e.core.ping();
    let got = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the held reply is answered promptly");
    assert_eq!(got.unwrap(), SessionStatus::Failed);
    assert_eq!(e.core.held_team_replies(), 0);
    drop(lock);
}

// ── Absence never skips a tombstone (#623 review round 5): the outbox belongs to the state home ──

/// A config with NO bus (WICKED_BUS_DB unset) but the same state-home outbox.
fn no_bus(rig: &Rig) -> TeamConfig {
    TeamConfig::new(None, Some(rig.outbox.clone()))
}

/// Replace the outbox file with a directory (every write to it fails), keeping the file aside.
fn break_outbox(rig: &Rig) -> std::path::PathBuf {
    let aside = rig.outbox.with_extension("aside");
    // Windows refuses to rename a file another handle still has open (a publisher may be mid-append);
    // retry briefly instead of ignoring the error and then failing to create the directory over it.
    let mut moved = !rig.outbox.exists();
    for _ in 0..50 {
        if moved {
            break;
        }
        moved = std::fs::rename(&rig.outbox, &aside).is_ok();
        if !moved {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    assert!(
        moved,
        "could not move the outbox aside: {}",
        rig.outbox.display()
    );
    // core#706: a publisher appending in the window recreates the FILE before the directory can
    // take its place (Windows: AlreadyExists). Fold what it wrote into the aside copy, remove it,
    // and try again, until the directory stands.
    for _ in 0..50 {
        match std::fs::create_dir(&rig.outbox) {
            Ok(()) => break,
            Err(_) if rig.outbox.is_dir() => break,
            Err(_) => {
                if let Ok(late) = std::fs::read(&rig.outbox) {
                    use std::io::Write;
                    if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(&aside) {
                        let _ = f.write_all(&late);
                    }
                }
                let _ = std::fs::remove_file(&rig.outbox);
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    assert!(
        rig.outbox.is_dir(),
        "could not put a directory in place of the outbox: {}",
        rig.outbox.display()
    );
    aside
}

fn mend_outbox(rig: &Rig, aside: &std::path::Path) {
    std::fs::remove_dir_all(&rig.outbox).unwrap();
    let _ = std::fs::rename(aside, &rig.outbox);
}

/// Recorded continue-without-team, restart with NO bus: the tombstone is still written (the
/// outbox is the state home's), so when the bus returns a drain publishes nothing more.
#[test]
fn nobus_boot_writes_the_tombstone_for_a_recorded_continue() {
    let (rig, db) = crashed_mid_answer("nbc", false);
    let e = engine_on(&db, no_bus(&rig));
    assert!(outbox_has_run_tombstone(&rig, "nbc"));
    assert_eq!(e.core.run_team("nbc").unwrap().unwrap().transport, "none");
    rig.allow();
    rig.team_bus().drain_all();
    assert_eq!(rig.types("nbc"), vec![tev::PATH_STARTED]);
}

/// Recorded reject, restart with NO bus: tombstone, cancel, and the run's `path.ended` spooled,
/// so when the bus returns only `path.ended` joins `path.started`.
#[test]
fn nobus_boot_writes_the_tombstone_for_a_recorded_reject() {
    let (rig, db) = crashed_mid_answer("nbr", true);
    let e = engine_on(&db, no_bus(&rig));
    assert!(outbox_has_run_tombstone(&rig, "nbr"));
    assert_eq!(status(&e, "nbr"), Some(SessionStatus::Cancelled));
    rig.allow();
    rig.team_bus().drain_all();
    assert_eq!(rig.types("nbr"), vec![tev::PATH_STARTED, tev::PATH_ENDED]);
}

/// The tombstone cannot be written at boot (the outbox path is unwritable): the recorded answer
/// is NOT finished; the pause stays open and the team handler answers it.
#[test]
fn boot_keeps_the_pause_when_the_tombstone_cannot_be_written() {
    let (rig, db) = crashed_mid_answer("nbx", false);
    let aside = break_outbox(&rig);
    let e = engine_on(&db, no_bus(&rig));
    assert_eq!(status(&e, "nbx"), Some(SessionStatus::AwaitingHuman));
    let view = e.core.run_team("nbx").unwrap().unwrap();
    assert_eq!(
        view.pending.as_deref(),
        Some(tev::PLAN_ACCEPTED),
        "{view:?}"
    );
    assert_ne!(view.transport, "none");
    assert!(
        e.core
            .confirm_gate("nbx", HumanDecision::RequestChanges { note: None })
            .is_err(),
        "the team handler owns the reopened pause"
    );
    drop(e);
    mend_outbox(&rig, &aside);
}

/// Paused, restart with NO bus, answered continue-without-team: the actor writes the tombstone
/// itself (there is no publisher), then runs un-teamed; the bus's return publishes nothing more.
#[test]
fn nobus_answer_writes_the_tombstone_before_continuing() {
    let (rig, e) = paused_on_plan("nba");
    let db = e.db.clone();
    stop(e);
    let e = engine_on(&db, no_bus(&rig));
    let s = e
        .core
        .confirm_gate("nba", approve(Some(CONTINUE_WITHOUT_TEAM)))
        .unwrap();
    assert_eq!(s, SessionStatus::Executing);
    assert!(outbox_has_run_tombstone(&rig, "nba"));
    wait_status(&e, "nba", SessionStatus::Completed);
    rig.allow();
    rig.team_bus().drain_all();
    assert_eq!(rig.types("nba"), vec![tev::PATH_STARTED]);
}

/// The same answer when the tombstone cannot be written: the run stays paused `team_transport`
/// (the team handler's pause), never continues without its tombstone.
#[test]
fn nobus_answer_keeps_the_pause_when_the_tombstone_cannot_be_written() {
    let (rig, e) = paused_on_plan("nbw");
    let db = e.db.clone();
    stop(e);
    let aside = break_outbox(&rig);
    let e = engine_on(&db, no_bus(&rig));
    let s = e
        .core
        .confirm_gate("nbw", approve(Some(CONTINUE_WITHOUT_TEAM)))
        .unwrap();
    assert_eq!(s, SessionStatus::AwaitingHuman);
    assert_eq!(status(&e, "nbw"), Some(SessionStatus::AwaitingHuman));
    let view = e.core.run_team("nbw").unwrap().unwrap();
    assert_ne!(view.transport, "none", "{view:?}");
    assert!(view.pending.is_some());
    assert_eq!(e.runner.0.load(AtomicOrdering::SeqCst), 0);
    drop(e);
    mend_outbox(&rig, &aside);
}

/// The boot drain publishes only lines of runs the boot reconcile READ: a line of a run the store
/// does not know (or could not read) stays for an explicit replay, never goes out unreconciled.
#[test]
fn the_boot_drain_skips_lines_of_runs_it_did_not_reconcile() {
    let rig = rig("ghost");
    rig.refuse(&[]);
    rig.team_bus()
        .publish(&crate::team::publish::tests::fixture(
            tev::PATH_STARTED,
            0,
            "ghost-run",
        ))
        .unwrap();
    rig.allow();
    let e = engine(&rig, fast(&rig));
    e.core.ping();
    std::thread::sleep(Duration::from_millis(500));
    e.core.ping();
    assert!(
        rig.types("ghost-run").is_empty(),
        "{:?}",
        rig.types("ghost-run")
    );
    // The operator's explicit replay still publishes it.
    e.core.replay_team_outbox().unwrap();
    assert_eq!(rig.types("ghost-run"), vec![tev::PATH_STARTED]);
}

// ── Bus present at launch, absent now (#623 review round 6) ──────────────────────────────────────

/// A TEAMED run left live with no pending fact: path.started and plan.accepted acknowledged,
/// then paused at an ordinary run-level gate before unit 0. Returns the rig and its db.
fn live_teamed(name: &str) -> (Rig, String) {
    let rig = rig(name);
    let e = engine(&rig, fast(&rig));
    launch_team_with(&e, name, HumanConfirm::All);
    wait_status(&e, name, SessionStatus::AwaitingHuman);
    let view = e.core.run_team(name).unwrap().unwrap();
    assert_eq!(view.transport, "bus");
    assert_eq!(view.pending, None);
    assert_eq!(e.core.live_team_runs().unwrap().len(), 1);
    assert_eq!(rig.types(name), vec![tev::PATH_STARTED, tev::PLAN_ACCEPTED]);
    let db = e.db.clone();
    stop(e);
    (rig, db)
}

/// Restart with NO bus while a teamed run is live: this process cannot publish its required
/// facts, so boot pauses it `team_transport` (the team handler's gate) — never left listed as
/// live-teamed; continue-without-team then writes the tombstone before `transport: none`, and
/// the bus's return publishes nothing more for the run.
#[test]
fn nobus_restart_pauses_a_live_teamed_run_and_continue_unteams_it() {
    let (rig, db) = live_teamed("lt-c");
    let e = engine_on(&db, no_bus(&rig));
    assert_eq!(status(&e, "lt-c"), Some(SessionStatus::AwaitingHuman));
    assert!(
        e.core.live_team_runs().unwrap().is_empty(),
        "never armed without a publisher"
    );
    let view = e.core.run_team("lt-c").unwrap().unwrap();
    assert_ne!(view.transport, "bus", "not reported live-teamed: {view:?}");
    assert!(view.pending.is_some(), "{view:?}");
    assert!(
        e.core
            .confirm_gate("lt-c", HumanDecision::RequestChanges { note: None })
            .is_err(),
        "the team handler owns the pause"
    );
    e.core
        .confirm_gate("lt-c", approve(Some(CONTINUE_WITHOUT_TEAM)))
        .unwrap();
    assert!(outbox_has_run_tombstone(&rig, "lt-c"));
    assert_eq!(e.core.run_team("lt-c").unwrap().unwrap().transport, "none");
    rig.team_bus().drain_all();
    assert_eq!(
        rig.types("lt-c"),
        vec![tev::PATH_STARTED, tev::PLAN_ACCEPTED]
    );
}

/// The same pause answered reject: cancelled, and only `path.ended` joins once the bus returns.
#[test]
fn nobus_restart_pauses_a_live_teamed_run_and_reject_cancels_it() {
    let (rig, db) = live_teamed("lt-r");
    let e = engine_on(&db, no_bus(&rig));
    assert_eq!(status(&e, "lt-r"), Some(SessionStatus::AwaitingHuman));
    assert_eq!(
        e.core.confirm_gate("lt-r", HumanDecision::Reject).unwrap(),
        SessionStatus::Cancelled
    );
    assert!(outbox_has_run_tombstone(&rig, "lt-r"));
    rig.team_bus().drain_all();
    assert_eq!(
        rig.types("lt-r"),
        vec![tev::PATH_STARTED, tev::PLAN_ACCEPTED, tev::PATH_ENDED]
    );
}

/// No regression: restart WITH a bus leaves the teamed run live, listed and at its own gate.
#[test]
fn bus_restart_leaves_a_live_teamed_run_live() {
    let (rig, db) = live_teamed("lt-b");
    let e = engine_on(&db, fast(&rig));
    assert_eq!(status(&e, "lt-b"), Some(SessionStatus::AwaitingHuman));
    let view = e.core.run_team("lt-b").unwrap().unwrap();
    assert_eq!(view.transport, "bus");
    assert_eq!(view.pending, None);
    assert_eq!(e.core.live_team_runs().unwrap().len(), 1);
    assert!(!outbox_has_run_tombstone(&rig, "lt-b"));
}

// ── DES-TEAMING-002 T5 through the real engine ───────────────────────────────────────────────────

/// A worker seat that, on the run's FIRST unit, plays the supervisor raising one HIGH on the
/// attempt during its turn (a `finding.raised` row, S) — and nothing answers it.
struct RaisingRunner {
    bus: crate::team::publish::TeamBus,
    /// The unit whose turn raises the finding.
    on_ix: usize,
}
impl StepRunner for RaisingRunner {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        if i.unit_ix == self.on_ix {
            let f =
                crate::team::publish::tests::fixture_with(tev::FINDING_RAISED, 0, &i.run_id, |p| {
                    p["ord"] = serde_json::json!(i.unit.ord);
                    p["attempt"] = serde_json::json!(i.attempt);
                    p["raise_seq"] = serde_json::json!(1);
                });
            self.bus.publish(&f).expect("the finding is on the bus");
        }
        StepOutput {
            run_id: i.run_id.clone(),
            unit_ix: i.unit_ix,
            attempt: i.attempt,
            output: "done".into(),
            status: StepStatus::Ok,
            usage: None,
            files: Vec::new(),
            tools: Vec::new(),
            governed: false,
        }
    }
}

fn engine_running(rig: &Rig, cfg: TeamConfig, worker: Arc<dyn StepRunner>) -> Engine {
    let db = rig.dir.join("core.db").to_string_lossy().into_owned();
    let core = Core::spawn_with_engine_team(db.clone(), Arc::new(StubDispatcher), worker, cfg);
    let events = core.subscribe();
    core.ping();
    Engine {
        core,
        runner: Arc::new(CountingRunner::default()),
        events,
        db,
    }
}

/// The payloads of every `event_type` row of `run`.
fn payloads(rig: &Rig, run: &str, event_type: &str) -> Vec<serde_json::Value> {
    let db = crate::bus::BusDb::shared(&rig.bus).unwrap();
    db.poll(event_type, 0, 10_000)
        .unwrap()
        .into_iter()
        .filter(|e| e.payload["run_id"] == run)
        .map(|e| e.payload)
        .collect()
}

/// T5 (c), engine half: no `ledger.folded` arrives within the (shortened) budget. The worker's
/// synthesized `timed_out` snapshot rides `ApplyStepResult`; the engine publishes
/// `gate.opened{kind:"unit_review", ledger_ref:null, ledger_source:"synthesized"}`, and — the
/// gate having approved the work with an unresolved HIGH in the ledger — the run pauses
/// `team_dispute` (no unattended continue). Nothing publishes `ledger.folded` but S: a LATE
/// fold from S lands on the bus and changes nothing already decided. Approve then continues.
#[test]
fn t5_c_final_pass_timeout_pauses_team_dispute_and_a_late_fold_changes_nothing() {
    let rig = rig("t5c-engine");
    let e = engine_running(
        &rig,
        fast(&rig),
        Arc::new(RaisingRunner {
            bus: rig.team_bus(),
            on_ix: 0,
        }),
    );
    launch_team(&e, "t5c");
    wait_status(&e, "t5c", SessionStatus::AwaitingHuman);
    let evs = drain_events(&e);
    assert_eq!(
        awaiting_kinds(&evs, "t5c"),
        vec!["team_dispute".to_string()]
    );
    assert!(
        payloads(&rig, "t5c", tev::LEDGER_FOLDED).is_empty(),
        "the worker never publishes ledger.folded"
    );
    // The engine's gate facts are fire-and-forget through the publisher thread: the durable
    // pause can be on record before its rows are on the bus, so wait (bounded) for them.
    wait_for(
        "the unit-review decision and the team_dispute gate on the bus",
        || {
            payloads(&rig, "t5c", tev::GATE_OPENED)
                .iter()
                .any(|p| p["kind"] == "team_dispute")
                && payloads(&rig, "t5c", tev::GATE_DECIDED)
                    .iter()
                    .any(|p| p["kind"] == "unit_review")
        },
    );
    let opened = payloads(&rig, "t5c", tev::GATE_OPENED);
    let review: Vec<_> = opened
        .iter()
        .filter(|p| p["kind"] == "unit_review")
        .collect();
    assert_eq!(review.len(), 1, "{opened:?}");
    assert_eq!(review[0]["ledger_ref"], serde_json::Value::Null);
    assert_eq!(review[0]["ledger_source"], "synthesized");
    let dispute: Vec<_> = opened
        .iter()
        .filter(|p| p["kind"] == "team_dispute")
        .collect();
    assert_eq!(dispute.len(), 1, "{opened:?}");
    assert_eq!(dispute[0]["finding_ids"].as_array().unwrap().len(), 1);
    // (core#759 follow-up) The awaitingHuman frame names the same findings as `gate.opened`.
    let frame_ids: Vec<serde_json::Value> = evs
        .iter()
        .find_map(|ev| match ev {
            CoreEvent::AwaitingHuman {
                session, gate_kind, ..
            } if session == "t5c" && gate_kind == "team_dispute" => {
                ev.to_json()["findingIds"].as_array().cloned()
            }
            _ => None,
        })
        .expect("the dispute frame carries findingIds");
    assert_eq!(&frame_ids, dispute[0]["finding_ids"].as_array().unwrap());
    let decided = payloads(&rig, "t5c", tev::GATE_DECIDED);
    assert!(
        decided
            .iter()
            .any(|p| p["kind"] == "unit_review" && p["decision"] == "paused"),
        "{decided:?}"
    );
    let unit0 = || e.core.run_team("t5c").unwrap().unwrap().units[0].clone();
    let before = unit0();
    assert_eq!(before.transport.as_deref(), Some("bus"));
    assert_eq!(before.ledger_source.as_deref(), Some("synthesized"));
    assert_eq!(before.final_pass.as_deref(), Some("timed_out"));
    assert_eq!(before.team_pause, Some(true));
    assert_eq!(before.findings, Some(1));

    // S's late fold for the same attempt: published by S alone, read by no one.
    let first = payloads(&rig, "t5c", tev::STEP_COMPLETED)[0].clone();
    let late = crate::team::publish::tests::fixture_with(tev::LEDGER_FOLDED, 0, "t5c", |p| {
        p["ord"] = first["ord"].clone();
        p["attempt"] = first["attempt"].clone();
    });
    rig.team_bus().publish(&late).unwrap();
    e.core.ping();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(status(&e, "t5c"), Some(SessionStatus::AwaitingHuman));
    assert_eq!(
        unit0(),
        before,
        "a late fold changes nothing already decided"
    );
    assert_eq!(
        payloads(&rig, "t5c", tev::GATE_OPENED)
            .iter()
            .filter(|p| p["kind"] == "unit_review")
            .count(),
        1
    );

    // The human decides: approve continues at the cursor.
    e.core.confirm_gate("t5c", approve(None)).unwrap();
    wait_status(&e, "t5c", SessionStatus::Completed);
}

/// T5 (c) on the run's LAST unit: the `team_dispute` pause holds the run before it can finalize
/// (`Completed` is never reached unattended); reject cancels, and the unit's work stays on record.
#[test]
fn t5_c_a_dispute_on_the_last_unit_holds_the_run_before_it_completes() {
    let rig = rig("t5c-last");
    let e = engine_running(
        &rig,
        fast(&rig),
        Arc::new(RaisingRunner {
            bus: rig.team_bus(),
            on_ix: 1,
        }),
    );
    launch_team(&e, "t5cl");
    wait_status(&e, "t5cl", SessionStatus::AwaitingHuman);
    assert_eq!(
        awaiting_kinds(&drain_events(&e), "t5cl"),
        vec!["team_dispute".to_string()]
    );
    let view = e.core.run_team("t5cl").unwrap().unwrap();
    assert_eq!(view.units[0].team_pause, Some(false), "{view:?}");
    assert_eq!(view.units[1].team_pause, Some(true), "{view:?}");
    assert_eq!(
        e.core.confirm_gate("t5cl", HumanDecision::Reject).unwrap(),
        SessionStatus::Cancelled
    );
}

/// T5 (e): under `spawn_with_engine` with NO bus, the team unit produces no team rows and its
/// `UnitEvidence.team` — persisted on the unit — is the local snapshot: `transport: none`,
/// `no_bus`, an empty ledger.
#[test]
fn t5_e_no_bus_every_unit_holds_the_local_snapshot_and_nothing_is_published() {
    let rig = rig("t5e-engine");
    let cfg = TeamConfig::new(None, Some(rig.outbox.clone()))
        .with_final_pass_budget(Duration::from_millis(300));
    let e = engine_running(&rig, cfg, Arc::new(CountingRunner::default()));
    launch_team(&e, "t5e");
    wait_status(&e, "t5e", SessionStatus::Completed);
    let view = e.core.run_team("t5e").unwrap().unwrap();
    assert_eq!(view.transport, "none");
    assert_eq!(view.units.len(), 2);
    for u in &view.units {
        assert_eq!(u.transport.as_deref(), Some("none"), "{u:?}");
        assert_eq!(u.ledger_source.as_deref(), Some("no_bus"), "{u:?}");
        assert_eq!(u.findings, Some(0), "an empty ledger: {u:?}");
        assert_eq!(u.team_pause, Some(false), "{u:?}");
    }
    assert!(rig.types("t5e").is_empty(), "no team rows");
    assert!(
        rig.outbox_lines().is_empty(),
        "nothing spooled without a bus"
    );
}

/// §4.8 row 5 through the engine: every `step.claimed` fails past the bound → each attempt is
/// tombstoned, runs un-teamed with the reason in its snapshot, and publishes nothing — no
/// `step.claimed`, no `step.completed`, no unit-review gate — ever, even after a replay.
#[test]
fn t5_row5_a_failed_step_claimed_unteams_the_attempt_through_the_engine() {
    let rig = rig("t5r5-engine");
    rig.refuse(&[tev::STEP_CLAIMED]);
    let e = engine(&rig, fast(&rig));
    launch_team(&e, "t5r5");
    wait_status(&e, "t5r5", SessionStatus::Completed);
    let view = e.core.run_team("t5r5").unwrap().unwrap();
    assert_eq!(
        view.transport, "bus",
        "the RUN stays teamed; the attempts are not"
    );
    for u in &view.units {
        assert_eq!(u.transport.as_deref(), Some("none"), "{u:?}");
        assert!(
            u.reason
                .as_deref()
                .unwrap_or("")
                .starts_with("un-teamed attempt"),
            "{u:?}"
        );
    }
    rig.allow();
    e.core.replay_team_outbox().unwrap();
    let types = rig.types("t5r5");
    for t in [tev::STEP_CLAIMED, tev::STEP_COMPLETED, tev::GATE_OPENED] {
        assert!(!types.iter().any(|x| x == t), "{t} published: {types:?}");
    }
}

// ── DES-TEAMING-002 T6 through the real engine ───────────────────────────────────────────────────

use crate::team::supervisor::tests::{FakeCouncil, FakeHost};
use crate::team::supervisor::{Council, CouncilOutcome};

/// A T6 bound: the supervisor folds long before it; the worker returns as soon as the fold lands
/// (generous for slow CI hosts: only a stuck fold waits it out).
fn t6_cfg(rig: &Rig) -> TeamConfig {
    fast(rig).with_final_pass_budget(Duration::from_secs(90))
}

/// An engine with the team supervisor on the bus (injected host and council).
fn supervised(
    rig: &Rig,
    db: &str,
    worker: Arc<dyn StepRunner>,
    host: Arc<FakeHost>,
    council: Arc<dyn Council>,
    exec: bool,
) -> Engine {
    let core = Core::spawn_with_engine_team_supervised(
        db.to_string(),
        Arc::new(StubDispatcher),
        worker,
        t6_cfg(rig),
        exec.then(|| rig.bus.clone()),
        host,
        council,
        |c| c.poll = Duration::from_millis(20),
    );
    let events = core.subscribe();
    core.ping();
    Engine {
        core,
        runner: Arc::new(CountingRunner::default()),
        events,
        db: db.to_string(),
    }
}

/// Every CoreEvent the engine emitted, gathered as the test goes.
fn collect(e: &Engine, into: &mut Vec<CoreEvent>) {
    into.extend(e.events.try_iter());
}

fn ord_events(evs: &[CoreEvent], run: &str, ord: u32) -> Vec<String> {
    evs.iter()
        .filter_map(|ev| {
            let j = ev.to_json();
            (j["session"] == run && j["ord"] == ord).then(|| {
                let t = j["type"].as_str().unwrap_or("?").to_string();
                match ev {
                    CoreEvent::GateDecided { allow, .. } => format!("{t}:{allow}"),
                    CoreEvent::AwaitingHuman { gate_kind, .. } => format!("{t}:{gate_kind}"),
                    CoreEvent::UnitDispatched { attempt, .. } => format!("{t}:{attempt}"),
                    _ => t,
                }
            })
        })
        .collect()
}

/// DES-001 #13 + #16 (g) on the T6 engine: on a `team_dispute` pause the unit's events are exactly
/// `gateEvaluated` → `awaitingHuman{team_dispute}` — no `gateDecided`, no `unitDone` — and the
/// cursor stays on the unit. Approve publishes the human's `gate.decided{kind:"team_dispute"}` and
/// only then emits `resumed` → `gateDecided{allow:true}` → `unitDone`; the unit is never
/// re-dispatched and its attempt never bumped.
#[test]
fn t6_13_a_dispute_withholds_the_decision_until_approved_and_never_redispatches() {
    let rig = rig("t6-13");
    let e = engine_running(
        &rig,
        fast(&rig),
        Arc::new(RaisingRunner {
            bus: rig.team_bus(),
            on_ix: 0,
        }),
    );
    let mut evs = Vec::new();
    launch_team(&e, "t613");
    wait_status(&e, "t613", SessionStatus::AwaitingHuman);
    collect(&e, &mut evs);
    let before = ord_events(&evs, "t613", 1);
    let tail: Vec<&str> = before
        .iter()
        .map(String::as_str)
        .filter(|t| {
            t.starts_with("gateEvaluated")
                || t.starts_with("gateDecided")
                || t.starts_with("unitDone")
                || t.starts_with("awaitingHuman")
        })
        .collect();
    assert_eq!(
        tail,
        ["gateEvaluated", "awaitingHuman:team_dispute"],
        "{before:?}"
    );
    let session = e
        .core
        .sessions_detail()
        .unwrap()
        .into_iter()
        .find(|v| v.session.id == "t613")
        .unwrap()
        .session;
    assert_eq!(session.unit_ix, 0, "the cursor stays on the disputed unit");
    let dispute = session
        .team
        .clone()
        .unwrap()
        .dispute
        .expect("the gate is recorded");
    assert_eq!(dispute.kind, crate::domain::DisputeKind::Finding);

    e.core.confirm_gate("t613", approve(None)).unwrap();
    wait_status(&e, "t613", SessionStatus::Completed);
    collect(&e, &mut evs);
    let after = ord_events(&evs, "t613", 1);
    let from = after
        .iter()
        .position(|t| t == "resumed")
        .expect("resumed after the approve");
    assert_eq!(
        &after[from..from + 3],
        ["resumed", "gateDecided:true", "unitDone"],
        "{after:?}"
    );
    assert_eq!(
        after
            .iter()
            .filter(|t| t.starts_with("unitDispatched"))
            .count(),
        1,
        "never re-dispatched: {after:?}"
    );
    let decided = payloads(&rig, "t613", tev::GATE_DECIDED);
    let human: Vec<_> = decided
        .iter()
        .filter(|p| p["kind"] == "team_dispute")
        .collect();
    assert_eq!(human.len(), 1, "{decided:?}");
    assert_eq!(human[0]["decision"], "human_approved");
    assert_eq!(human[0]["by"], "human");
    assert_eq!(human[0]["gate_id"], dispute.gate_id);
}

/// DES-001 #16 (k): approving a `team_dispute` with an amendment reruns the creator with it —
/// `unitReworkAmended`, then `unitDispatched` at the next attempt — after the human's
/// `gate.decided{human_amended}` lands.
#[test]
fn t6_16k_a_dispute_approved_with_an_amendment_reruns_the_creator() {
    let rig = rig("t6-16k");
    let e = engine_running(
        &rig,
        fast(&rig),
        Arc::new(RaisingRunner {
            bus: rig.team_bus(),
            on_ix: 1,
        }),
    );
    let mut evs = Vec::new();
    let def: crate::workflow::WorkflowDef = serde_json::from_value(serde_json::json!({
        "id": "t616k:plan-1",
        "phases": [
            {"id": "understand", "kind": "build", "gate": "auto"},
            {"id": "build", "kind": "build", "gate": "auto", "role": "creator"}
        ]
    }))
    .unwrap();
    e.core.register_composed(def).unwrap();
    let _floor = floor_read_lock();
    e.core
        .launch_run(LaunchSpec {
            scope: None,
            base_ref: None,
            project_id: None,
            problem: "t6 amend".into(),
            clis: vec![cli("a"), cli("b")],
            entity_mode: crate::EntityMode::Shared,
            session_id: "t616k".into(),
            human_confirm: HumanConfirm::None,
            auto_deliver: false,
            repo_ref: None,
            workflow: Some("t616k:plan-1".into()),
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
            qe_acceptance: Default::default(),
        })
        .unwrap();
    // (core#1916) Planning (and its seat-floor read) runs after launch_run returns.
    e.core.ping();
    drop(_floor);
    wait_status(&e, "t616k", SessionStatus::AwaitingHuman);
    collect(&e, &mut evs);
    e.core
        .confirm_gate("t616k", approve(Some("cancel the stale fetch")))
        .unwrap();
    wait_for("the creator's rework dispatch", || {
        collect(&e, &mut evs);
        ord_events(&evs, "t616k", 2)
            .iter()
            .any(|t| t == "unitDispatched:1")
    });
    let seq = ord_events(&evs, "t616k", 2);
    let amended = seq.iter().position(|t| t == "unitReworkAmended").unwrap();
    let redispatch = seq.iter().position(|t| t == "unitDispatched:1").unwrap();
    assert!(amended < redispatch, "{seq:?}");
    // Fire-and-forget facts can land just after the status the test waited on.
    wait_for("tev::GATE_DECIDED on t616k", || {
        payloads(&rig, "t616k", tev::GATE_DECIDED)
            .iter()
            .any(|p| p["kind"] == "team_dispute" && p["decision"] == "human_amended")
    });
}

/// DES-002 §4.1: the human's `team_dispute` answer is a REQUIRED fact. With the bus refusing
/// `gate.decided`, approve leaves the run paused — now `team_transport` — with no `resumed` and no
/// dispatch; once the bus takes it again, the transport gate's approve lands both decisions in
/// order and the run resumes.
#[test]
fn t6_the_dispute_answer_is_a_required_fact() {
    let rig = rig("t6-req");
    let e = engine_running(
        &rig,
        fast(&rig),
        Arc::new(RaisingRunner {
            bus: rig.team_bus(),
            on_ix: 0,
        }),
    );
    launch_team(&e, "t6req");
    wait_status(&e, "t6req", SessionStatus::AwaitingHuman);
    rig.refuse(&[tev::GATE_DECIDED]);
    let _ = drain_events(&e);
    let _ = e.core.confirm_gate("t6req", approve(None));
    wait_for("the transport pause", || {
        awaiting_kinds(&drain_events(&e), "t6req")
            .iter()
            .any(|k| k == super::TEAM_TRANSPORT_GATE)
            || e.core
                .run_team("t6req")
                .ok()
                .flatten()
                .and_then(|v| v.pending)
                .is_some_and(|p| p == tev::GATE_DECIDED)
    });
    assert_eq!(status(&e, "t6req"), Some(SessionStatus::AwaitingHuman));
    assert_eq!(
        resumed(&drain_events(&e), "t6req"),
        0,
        "nothing resumes unacknowledged"
    );
    assert!(payloads(&rig, "t6req", tev::GATE_DECIDED)
        .iter()
        .all(|p| p["kind"] != "team_dispute"));
    rig.allow();
    e.core.confirm_gate("t6req", approve(None)).unwrap();
    wait_status(&e, "t6req", SessionStatus::Completed);
    let decided = payloads(&rig, "t6req", tev::GATE_DECIDED);
    let dispute_at = decided.iter().position(|p| p["kind"] == "team_dispute");
    let transport_at = decided.iter().position(|p| p["kind"] == "team_transport");
    assert!(
        dispute_at.is_some() && dispute_at < transport_at,
        "{decided:#?}"
    );
}

// ── Member steps (§8.8): (f) (g) (h) through the engine and the supervisor ──────────────────────

/// A worker that does a member's step as the member and reviews it as the PA, from a script.
struct MemberRunner {
    /// `(review number) → the PA's review output`.
    review: Box<dyn Fn(usize) -> String + Send + Sync>,
    seen: std::sync::Mutex<Vec<StepInput>>,
    reviews: AtomicUsize,
}

impl MemberRunner {
    fn new(review: impl Fn(usize) -> String + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            review: Box::new(review),
            seen: Default::default(),
            reviews: AtomicUsize::new(0),
        })
    }
    fn inputs(&self, ord: u32) -> Vec<StepInput> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|i| i.unit.ord == ord)
            .cloned()
            .collect()
    }
}

impl StepRunner for MemberRunner {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        self.seen.lock().unwrap().push(i.clone());
        let output = if i
            .unit
            .member_step
            .as_ref()
            .is_some_and(|m| m.reviewing.is_some())
        {
            let n = self.reviews.fetch_add(1, AtomicOrdering::SeqCst);
            (self.review)(n)
        } else {
            "done".to_string()
        };
        StepOutput {
            run_id: i.run_id.clone(),
            unit_ix: i.unit_ix,
            attempt: i.attempt,
            output,
            status: StepStatus::Ok,
            usage: None,
            files: Vec::new(),
            tools: Vec::new(),
            governed: false,
        }
    }
}

/// The ord of the `write` step (ords are 1-based: `understand` is 1).
const WRITE: u32 = 2;

/// Launch a three-step team run whose middle step (`write`) is the team's: PA `a`, member `b`.
fn launch_member_run(e: &Engine, run: &str) {
    launch_member_run_confirm(e, run, HumanConfirm::None);
}

/// [`launch_member_run`] with an operator in the loop (`human_confirm`).
fn launch_member_run_confirm(e: &Engine, run: &str, human_confirm: HumanConfirm) {
    let def: crate::workflow::WorkflowDef = serde_json::from_value(serde_json::json!({
        "id": format!("{run}:plan-1"),
        "phases": [
            {"id": "understand", "kind": "build", "gate": "auto"},
            {"id": "write", "kind": "build", "gate": "auto", "owner": "team"},
            {"id": "finish", "kind": "build", "gate": "auto"}
        ]
    }))
    .unwrap();
    e.core
        .register_composed(def)
        .expect("composed def registers");
    let _floor = floor_read_lock();
    e.core
        .launch_run(LaunchSpec {
            scope: None,
            base_ref: None,
            project_id: None,
            problem: "t6 member step".into(),
            clis: vec![cli("a"), cli("b")],
            entity_mode: crate::EntityMode::Shared,
            session_id: run.into(),
            human_confirm,
            auto_deliver: false,
            repo_ref: None,
            workflow: Some(format!("{run}:plan-1")),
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
            qe_acceptance: Default::default(),
        })
        .expect("launch");
    // (core#1916) Planning (and its seat-floor read) runs after launch_run returns.
    e.core.ping();
}

fn member_engine(
    name: &str,
    review: impl Fn(usize) -> String + Send + Sync + 'static,
    member: impl Fn(&str, &str) -> Result<String, String> + Send + Sync + 'static,
    council: FakeCouncil,
) -> (Rig, Engine, Arc<MemberRunner>, Arc<FakeCouncil>) {
    let rig = rig(name);
    let worker = MemberRunner::new(review);
    let host = Arc::new(FakeHost::new(member));
    let council = Arc::new(council);
    let db = rig.dir.join("core.db").to_string_lossy().into_owned();
    let e = supervised(&rig, &db, worker.clone(), host, council.clone(), false);
    (rig, e, worker, council)
}

fn unit_view(e: &Engine, run: &str, ord: u32) -> crate::domain::WorkUnit {
    e.core
        .sessions_detail()
        .unwrap()
        .into_iter()
        .find(|v| v.session.id == run)
        .unwrap()
        .units
        .into_iter()
        .find(|u| u.ord == ord)
        .unwrap()
}

/// T6 (f): an `owner:"team"` step runs on a MEMBER seat (`assigned_cli` = the member, its
/// `step.claimed{by}`), does not count until the PA's `step.reviewed{verdict:"accepted"}`, and
/// then advances: its `gateDecided{allow:true}` + `unitDone` follow the review, and the unit's
/// evidence is the member attempt's snapshot.
#[test]
fn t6_f_a_member_step_runs_on_the_member_and_counts_once_the_pa_accepts() {
    let (rig, e, worker, _) = member_engine(
        "t6-f",
        |_| "reviewed\nSTEP write: ACCEPT — it covers the migration".into(),
        |_, _| Ok("DONE".into()),
        FakeCouncil::yes(),
    );
    let mut evs = Vec::new();
    launch_member_run(&e, "t6f");
    wait_status(&e, "t6f", SessionStatus::Completed);
    collect(&e, &mut evs);
    let ord = unit_view(&e, "t6f", WRITE).ord;
    let runs = worker.inputs(ord);
    assert_eq!(runs.len(), 2, "the member's work, then the PA's review");
    assert_eq!(
        runs[0].unit.assigned_cli.as_deref(),
        Some("b"),
        "the member's seat"
    );
    assert_eq!(
        runs[1].unit.assigned_cli.as_deref(),
        Some("a"),
        "the PA reviews"
    );
    // (codex review on #1022) …with the PA's own CLI: the wrapped carrier runs a unit's template
    // before its seat key's, so the member's template must not ride the review.
    assert_eq!(
        runs[0].unit.assigned_invocation.as_deref(),
        Some("unused-b {PROMPT}")
    );
    assert_eq!(
        runs[1].unit.assigned_invocation.as_deref(),
        Some("unused-a {PROMPT}"),
        "the review runs the PA's template"
    );
    assert!(runs[1]
        .prior_outputs
        .iter()
        .any(|p| p.label == "[team step — write by b]"));
    let claimed = payloads(&rig, "t6f", tev::STEP_CLAIMED);
    assert!(claimed
        .iter()
        .any(|p| p["step_id"] == "write" && p["by"] == "b" && p["attempt"] == 0));
    let reviewed = payloads(&rig, "t6f", tev::STEP_REVIEWED);
    assert_eq!(reviewed.len(), 1);
    assert_eq!(reviewed[0]["verdict"], "accepted");
    assert_eq!(reviewed[0]["by"], "a");
    let seq = ord_events(&evs, "t6f", ord);
    let review_dispatch = seq.iter().position(|t| t == "unitDispatched:1").unwrap();
    let counted = seq.iter().position(|t| t == "gateDecided:true").unwrap();
    assert!(
        review_dispatch < counted,
        "counted only after the review: {seq:?}"
    );
    assert_eq!(seq.iter().filter(|t| *t == "unitDone").count(), 1);
    let u = unit_view(&e, "t6f", ord);
    assert_eq!(u.status, crate::domain::UnitStatus::Done);
    assert_eq!(u.assigned_cli.as_deref(), Some("b"));
    assert_eq!(
        u.team.as_ref().and_then(|t| t.claimed_event_id),
        claimed
            .iter()
            .zip(0..)
            .find(|(p, _)| p["step_id"] == "write" && p["attempt"] == 0)
            .map(|_| {
                let db = crate::bus::BusDb::shared(&rig.bus).unwrap();
                db.poll(tev::STEP_CLAIMED, 0, 100)
                    .unwrap()
                    .into_iter()
                    .find(|r| r.payload["step_id"] == "write" && r.payload["attempt"] == 0)
                    .unwrap()
                    .event_id
            }),
        "the unit's evidence is the member attempt's snapshot"
    );
}

/// T6 (g): `REJECT to:member` reworks the step on the member with the reason as its amendment
/// (the member took the rejection: `ACCEPT write`); the second review accepts it.
#[test]
fn t6_g_reject_to_member_reworks_it_on_the_member_with_the_reason() {
    let (_rig, e, worker, _) = member_engine(
        "t6-g1",
        |n| {
            if n == 0 {
                "STEP write: REJECT to:member — the rollback path is missing".into()
            } else {
                "STEP write: ACCEPT — fixed".into()
            }
        },
        |_, p| {
            if p.contains("your step was rejected") {
                Ok("ACCEPT write\nDONE".into())
            } else {
                Ok("DONE".into())
            }
        },
        FakeCouncil::yes(),
    );
    launch_member_run(&e, "t6g1");
    wait_status(&e, "t6g1", SessionStatus::Completed);
    let runs = worker.inputs(WRITE);
    let seats: Vec<&str> = runs
        .iter()
        .map(|i| i.unit.assigned_cli.as_deref().unwrap())
        .collect();
    assert_eq!(seats, ["b", "a", "b", "a"], "work, review, rework, review");
    // (codex review on #1022) Each turn runs its own seat's launch template: the rework restores
    // the member's, which no other unit of the run carries.
    let templates: Vec<&str> = runs
        .iter()
        .map(|i| i.unit.assigned_invocation.as_deref().unwrap_or("(none)"))
        .collect();
    assert_eq!(
        templates,
        [
            "unused-b {PROMPT}",
            "unused-a {PROMPT}",
            "unused-b {PROMPT}",
            "unused-a {PROMPT}"
        ]
    );
    let rework = &runs[2];
    assert!(rework
        .unit
        .rework_amendment
        .as_deref()
        .unwrap()
        .contains("the rollback path is missing"));
    let u = unit_view(&e, "t6g1", WRITE);
    assert_eq!(
        u.assigned_invocation.as_deref(),
        Some("unused-b {PROMPT}"),
        "the counted step is the member's, on its template"
    );
    let ms = u.member_step.unwrap();
    assert_eq!(ms.rejections, 1);
    assert_eq!(ms.reviews.len(), 2);
    assert_eq!(
        ms.reviews[0].held,
        Some(false),
        "the member took the rejection"
    );
}

/// T6 (g): `REJECT to:pa` re-plans the step onto the PA seat: it runs there as the PA's own step,
/// gated as any other, with no review.
#[test]
fn t6_g_reject_to_pa_replans_the_step_onto_the_pa() {
    let (_rig, e, worker, _) = member_engine(
        "t6-g2",
        |_| "STEP write: REJECT to:pa — I will take this one".into(),
        |_, p| {
            if p.contains("your step was rejected") {
                Ok("ACCEPT write\nDONE".into())
            } else {
                Ok("DONE".into())
            }
        },
        FakeCouncil::yes(),
    );
    launch_member_run(&e, "t6g2");
    wait_status(&e, "t6g2", SessionStatus::Completed);

    let seats: Vec<String> = worker
        .inputs(WRITE)
        .iter()
        .map(|i| i.unit.assigned_cli.clone().unwrap())
        .collect();
    assert_eq!(seats, ["b", "a", "a"], "work, review, the PA's own step");
    let u = unit_view(&e, "t6g2", WRITE);
    assert_eq!(u.owner, crate::workflow::StepOwner::Pa);
    assert!(u.member_step.unwrap().replanned);
}

/// T6 (g): the THIRD rejection goes to the PA (`MAX_STEP_REWORK` = 2 back to the member).
#[test]
fn t6_g_the_third_rejection_goes_to_the_pa() {
    let (_rig, e, worker, _) = member_engine(
        "t6-g3",
        |_| "STEP write: REJECT to:member — still wrong".into(),
        |_, p| {
            if p.contains("your step was rejected") {
                Ok("ACCEPT write\nDONE".into())
            } else {
                Ok("DONE".into())
            }
        },
        FakeCouncil::yes(),
    );
    launch_member_run(&e, "t6g3");
    wait_status(&e, "t6g3", SessionStatus::Completed);
    let seats: Vec<String> = worker
        .inputs(WRITE)
        .iter()
        .map(|i| i.unit.assigned_cli.clone().unwrap())
        .collect();
    assert_eq!(
        seats,
        ["b", "a", "b", "a", "b", "a", "a"],
        "three member attempts, three reviews, then the PA's own"
    );
}

/// T6 (h): a member `HOLD` on a rejection convenes ONE council (`trigger:"member_step"`) that
/// excludes the member and the PA: YES counts the step (no rework).
#[test]
fn t6_h_a_member_hold_convenes_one_council_and_yes_counts_the_step() {
    let (rig, e, worker, council) = member_engine(
        "t6-h1",
        |_| "STEP write: REJECT to:member — wrong API".into(),
        |_, p| {
            if p.contains("your step was rejected") {
                Ok("HOLD write — the API is the documented one\nDONE".into())
            } else {
                Ok("DONE".into())
            }
        },
        FakeCouncil::yes(),
    );
    launch_member_run(&e, "t6h1");
    wait_status(&e, "t6h1", SessionStatus::Completed);
    let called = payloads(&rig, "t6h1", tev::COUNCIL_CALLED);
    assert_eq!(called.len(), 1, "{called:#?}");
    assert_eq!(called[0]["trigger"], "member_step");
    assert_eq!(called[0]["subject"], "step:write:0");
    let calls = council.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].1.contains(&"b".to_string()) && calls[0].1.contains(&"a".to_string()));
    assert_eq!(
        worker.inputs(WRITE).len(),
        2,
        "counted: work + review, no rework"
    );
}

/// T6 (h): council NO keeps the rejection (the member reworks it).
#[test]
fn t6_h_council_no_keeps_the_rejection() {
    let (_rig, e, worker, _) = member_engine(
        "t6-h2",
        |n| {
            if n == 0 {
                "STEP write: REJECT to:member — wrong API".into()
            } else {
                "STEP write: ACCEPT — fine now".into()
            }
        },
        |_, p| {
            if p.contains("your step was rejected") {
                Ok("HOLD write — it is right\nDONE".into())
            } else {
                Ok("DONE".into())
            }
        },
        FakeCouncil::new(|_| FakeCouncil::ruling(Some(1))),
    );
    launch_member_run(&e, "t6h2");
    wait_status(&e, "t6h2", SessionStatus::Completed);
    assert_eq!(
        worker.inputs(WRITE).len(),
        4,
        "work, review, rework, review"
    );
}

/// T6 (h): a council with no verdict pauses `team_dispute` (a human decides); approve counts the
/// member's output.
#[test]
fn t6_h_no_council_verdict_pauses_team_dispute() {
    let (rig, e, worker, _) = member_engine(
        "t6-h3",
        |_| "STEP write: REJECT to:member — wrong API".into(),
        |_, p| {
            if p.contains("your step was rejected") {
                Ok("HOLD write — it is right\nDONE".into())
            } else {
                Ok("DONE".into())
            }
        },
        FakeCouncil::new(|_| CouncilOutcome::Failed("boom".into())),
    );
    launch_member_run(&e, "t6h3");
    wait_status(&e, "t6h3", SessionStatus::AwaitingHuman);
    // Fire-and-forget facts can land just after the status the test waited on.
    wait_for("tev::GATE_OPENED on t6h3", || {
        payloads(&rig, "t6h3", tev::GATE_OPENED)
            .iter()
            .any(|p| p["kind"] == "team_dispute")
    });
    e.core.confirm_gate("t6h3", approve(None)).unwrap();
    wait_status(&e, "t6h3", SessionStatus::Completed);
    assert_eq!(
        worker.inputs(WRITE).len(),
        2,
        "no rework: the human counted it"
    );
}

/// §8.8, fail closed: a review with no `STEP` line never counts the step — it pauses.
#[test]
fn t6_a_review_without_a_step_line_pauses_and_never_counts() {
    let (_rig, e, _worker, _) = member_engine(
        "t6-nostep",
        |_| "I looked at it.".into(),
        |_, _| Ok("DONE".into()),
        FakeCouncil::yes(),
    );
    launch_member_run(&e, "t6ns");
    wait_status(&e, "t6ns", SessionStatus::AwaitingHuman);
    let u = unit_view(&e, "t6ns", WRITE);
    assert_ne!(u.status, crate::domain::UnitStatus::Done);
}

/// The member runner, except that the engine LOSES the result of the PA's first review turn: its
/// pod's write-back was refused, framed exactly as the wrapped runner frames it
/// (`execute_wrapped::settle_failure_output`, with the engine's own record of the reason).
struct LostFirstReview {
    inner: Arc<MemberRunner>,
    reviews: std::sync::Mutex<Vec<StepInput>>,
}

impl StepRunner for LostFirstReview {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        let review = i
            .unit
            .member_step
            .as_ref()
            .is_some_and(|m| m.reviewing.is_some());
        if review {
            let mut seen = self.reviews.lock().unwrap();
            seen.push(i.clone());
            if seen.len() == 1 {
                let output = crate::execute_wrapped::settle_failure_output(
                    "a",
                    (&i.run_id, i.unit_ix, i.attempt),
                    &format!(
                        "{}the write-back of the review's worktree was refused: `notes/x` is a \
                         symlink that leaves its root",
                        crate::execute_wrapped::SETTLE_FAILED
                    ),
                    "the PA's review transcript",
                );
                return StepOutput {
                    run_id: i.run_id.clone(),
                    unit_ix: i.unit_ix,
                    attempt: i.attempt,
                    output,
                    status: StepStatus::Failed,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                };
            }
        }
        self.inner.run_unit(i)
    }
}

/// core#1748: a PA review turn whose result the engine lost took the `is_review` branch before the
/// core#1743 lost-result arm, so it opened a `team_dispute` that said only "gave no verdict
/// (status Failed)" and whose Approve counted the member's output unreviewed. Now it takes the
/// lost-result route: the `failure` gate with the engine's whole reason, the member-step state
/// kept, and Approve re-runs the PA's review at a fresh attempt. Red on main: the gate was
/// `team_dispute` and the review ran once.
#[test]
fn t6_a_review_whose_result_the_engine_lost_pauses_at_the_failure_gate_and_reruns_the_review() {
    let rig = rig("t6-lost-review");
    let inner = MemberRunner::new(|_| "reviewed\nSTEP write: ACCEPT — it covers it".into());
    let worker = Arc::new(LostFirstReview {
        inner,
        reviews: Default::default(),
    });
    let db = rig.dir.join("core.db").to_string_lossy().into_owned();
    let e = supervised(
        &rig,
        &db,
        worker.clone(),
        Arc::new(FakeHost::new(|_, _| Ok("DONE".into()))),
        Arc::new(FakeCouncil::yes()),
        false,
    );
    let mut evs = Vec::new();
    launch_member_run(&e, "t6lr");
    wait_status(&e, "t6lr", SessionStatus::AwaitingHuman);
    collect(&e, &mut evs);
    let seq = ord_events(&evs, "t6lr", WRITE);
    assert!(
        seq.iter().any(|t| t == "awaitingHuman:failure"),
        "the lost review pauses at the failure gate: {seq:?}"
    );
    assert!(
        !seq.iter().any(|t| t == "awaitingHuman:team_dispute"),
        "never a team dispute: {seq:?}"
    );
    let failed = evs
        .iter()
        .find_map(|ev| match ev {
            CoreEvent::StepFailed {
                session,
                ord,
                detail,
                ..
            } if session == "t6lr" && *ord == WRITE => Some(detail.clone()),
            _ => None,
        })
        .expect("stepFailed");
    assert!(
        failed.contains("is a symlink that leaves its root"),
        "the engine's whole reason rides the event: {failed}"
    );
    let u = unit_view(&e, "t6lr", WRITE);
    assert!(
        u.denial_reason
            .as_deref()
            .is_some_and(|d| d.contains("is a symlink that leaves its root")),
        "{:?}",
        u.denial_reason
    );
    assert!(
        u.member_step
            .as_ref()
            .is_some_and(|m| m.reviewing.is_some() && !m.counted),
        "the member-review state is kept: {:?}",
        u.member_step
    );
    // (codex xreview) The gate re-runs the PA's review on the PA's seat; it is never re-seated
    // (onto the member under review least of all).
    let err = e
        .core
        .reassign_unit("t6lr", WRITE, Some("b".into()))
        .expect_err("a PA review is not re-seated");
    assert!(err.to_string().contains("PA's review"), "{err}");
    // …and a send-back is refused before the gate resolves: it would re-run the PA's review over
    // the unchanged member output, never send the step back to the member.
    let err = e
        .core
        .confirm_gate(
            "t6lr",
            HumanDecision::RequestChanges {
                note: Some("rework it".into()),
            },
        )
        .expect_err("a send-back at the lost review's gate is refused");
    assert!(err.to_string().contains("PA's review"), "{err}");
    assert_eq!(status(&e, "t6lr"), Some(SessionStatus::AwaitingHuman));
    e.core.confirm_gate("t6lr", approve(None)).unwrap();
    wait_status(&e, "t6lr", SessionStatus::Completed);
    let reviews = worker.reviews.lock().unwrap().clone();
    assert_eq!(reviews.len(), 2, "approve re-ran the PA's review");
    assert!(
        reviews[1].attempt > reviews[0].attempt,
        "at a fresh attempt"
    );
    assert_eq!(
        reviews[1].unit.assigned_cli.as_deref(),
        Some("a"),
        "on the PA"
    );
    let reviewed = payloads(&rig, "t6lr", tev::STEP_REVIEWED);
    assert_eq!(reviewed.len(), 1, "one verdict, from the re-run review");
    assert_eq!(reviewed[0]["verdict"], "accepted");
    // (codex xreview) Both review turns read the member's own output (the lost review's
    // transcript never replaced it), and the counted unit carries no standing denial.
    for (n, r) in reviews.iter().enumerate() {
        assert!(
            r.prior_outputs
                .iter()
                .any(|p| p.label == "[team step — write by b]"
                    && p.output.starts_with("done")
                    && !p.output.contains("the PA's review transcript")),
            "review {n} reads the member's output: {:?}",
            r.prior_outputs
                .iter()
                .map(|p| (&p.label, &p.output))
                .collect::<Vec<_>>()
        );
    }
    let u = unit_view(&e, "t6lr", WRITE);
    assert_eq!(u.status, crate::domain::UnitStatus::Done);
    assert!(u.denial.is_none() && u.denial_reason.is_none(), "{u:?}");
}

/// The member runner, except that the PA's first review turn runs out of time (the engine's turn
/// ceiling): `TimedOut`, its partial transcript as the output.
struct TimedOutFirstReview {
    inner: Arc<MemberRunner>,
    reviews: std::sync::Mutex<Vec<StepInput>>,
}

impl StepRunner for TimedOutFirstReview {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        let review = i
            .unit
            .member_step
            .as_ref()
            .is_some_and(|m| m.reviewing.is_some());
        if review {
            let mut seen = self.reviews.lock().unwrap();
            seen.push(i.clone());
            if seen.len() == 1 {
                return StepOutput {
                    run_id: i.run_id.clone(),
                    unit_ix: i.unit_ix,
                    attempt: i.attempt,
                    output: "the PA's partial review transcript".into(),
                    status: StepStatus::TimedOut,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                };
            }
        }
        self.inner.run_unit(i)
    }
}

/// core#1801: a PA review turn that ran out of time took the generic turn-timeout arm. Its partial
/// transcript replaced the unit's output record (the MEMBER's output, which the re-run review reads
/// and which counts when accepted), and the prompt offered a reassign the gate refuses. Now it is
/// the timeout twin of the lost review (core#1748): the member's output is kept, the prompt offers
/// approve (re-run the review on the PA) or reject, and a send-back's refusal names both causes.
/// Red on main: the re-run review read the review's partial text, and the prompt said "reassign".
#[test]
fn t6_a_review_that_timed_out_keeps_the_member_output_and_offers_only_what_its_gate_takes() {
    let rig = rig("t6-timeout-review");
    let inner = MemberRunner::new(|_| "reviewed\nSTEP write: ACCEPT — it covers it".into());
    let worker = Arc::new(TimedOutFirstReview {
        inner,
        reviews: Default::default(),
    });
    let db = rig.dir.join("core.db").to_string_lossy().into_owned();
    let e = supervised(
        &rig,
        &db,
        worker.clone(),
        Arc::new(FakeHost::new(|_, _| Ok("DONE".into()))),
        Arc::new(FakeCouncil::yes()),
        false,
    );
    let mut evs = Vec::new();
    // An operator in the loop (no run-level pause: no unit has this ord).
    launch_member_run_confirm(&e, "t6to", HumanConfirm::Before(99));
    wait_status(&e, "t6to", SessionStatus::AwaitingHuman);
    collect(&e, &mut evs);
    let prompt = evs
        .iter()
        .find_map(|ev| match ev {
            CoreEvent::AwaitingHuman {
                session,
                ord,
                prompt,
                gate_kind,
                ..
            } if session == "t6to" && *ord == WRITE && gate_kind == "failure" => {
                Some(prompt.clone())
            }
            _ => None,
        })
        .expect("the timed-out review pauses at the failure gate");
    assert!(prompt.contains("ran out of time"), "{prompt}");
    assert!(
        !prompt.contains("reassign"),
        "the gate refuses a reassign, so the prompt never offers one: {prompt}"
    );
    assert!(prompt.contains("PA's review"), "{prompt}");
    let u = unit_view(&e, "t6to", WRITE);
    assert!(
        u.member_step
            .as_ref()
            .is_some_and(|m| m.reviewing.is_some() && !m.counted),
        "the member-review state is kept: {:?}",
        u.member_step
    );
    let err = e
        .core
        .confirm_gate(
            "t6to",
            HumanDecision::RequestChanges {
                note: Some("rework it".into()),
            },
        )
        .expect_err("a send-back at the timed-out review's gate is refused");
    assert!(
        err.to_string().contains("ran out of time"),
        "the refusal covers a timeout too: {err}"
    );
    e.core.confirm_gate("t6to", approve(None)).unwrap();
    wait_status(&e, "t6to", SessionStatus::Completed);
    let reviews = worker.reviews.lock().unwrap().clone();
    assert_eq!(reviews.len(), 2, "approve re-ran the PA's review");
    assert_eq!(
        reviews[1].unit.assigned_cli.as_deref(),
        Some("a"),
        "on the PA"
    );
    for (n, r) in reviews.iter().enumerate() {
        assert!(
            r.prior_outputs
                .iter()
                .any(|p| p.label == "[team step — write by b]"
                    && p.output.starts_with("done")
                    && !p.output.contains("partial review transcript")),
            "review {n} reads the member's output: {:?}",
            r.prior_outputs
                .iter()
                .map(|p| (&p.label, &p.output))
                .collect::<Vec<_>>()
        );
    }
    let u = unit_view(&e, "t6to", WRITE);
    assert_eq!(u.status, crate::domain::UnitStatus::Done);
}

/// The member runner, except that the member's own step runs out of time on its first two turns.
struct MemberTimesOutTwice {
    inner: Arc<MemberRunner>,
    turns: AtomicUsize,
}

impl StepRunner for MemberTimesOutTwice {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        let member_turn = i
            .unit
            .member_step
            .as_ref()
            .is_some_and(|m| m.reviewing.is_none());
        if member_turn && self.turns.fetch_add(1, AtomicOrdering::SeqCst) < 2 {
            return StepOutput {
                run_id: i.run_id.clone(),
                unit_ix: i.unit_ix,
                attempt: i.attempt,
                output: "partial".into(),
                status: StepStatus::TimedOut,
                usage: None,
                files: Vec::new(),
                tools: Vec::new(),
                governed: false,
            };
        }
        self.inner.run_unit(i)
    }
}

/// How many `awaitingHuman` events `run` emitted at `ord`.
fn awaiting_at(evs: &[CoreEvent], run: &str, ord: u32) -> usize {
    evs.iter()
        .filter(|ev| {
            matches!(ev, CoreEvent::AwaitingHuman { session, ord: o, .. }
                if session == run && *o == ord)
        })
        .count()
}

/// The `gateSeq` of the newest `awaitingHuman` for `run` at `ord`.
fn last_gate_seq(evs: &[CoreEvent], run: &str, ord: u32) -> u32 {
    evs.iter()
        .rev()
        .find_map(|ev| match ev {
            CoreEvent::AwaitingHuman {
                session,
                ord: o,
                gate_seq,
                ..
            } if session == run && *o == ord => Some(*gate_seq),
            _ => None,
        })
        .expect("an awaitingHuman at the unit")
}

/// core#1808: a gate answer named its gate by ord (and plan rev) only, so a gate that closed and
/// re-opened at the same ord took an answer sent from the earlier card. Each opening now carries
/// its own `gateSeq` (on `awaitingHuman` and the durable row), and an answer naming an earlier
/// opening is refused `gate_changed`, leaving the gate open. Red on main: the stale answer passed
/// the ord check and re-dispatched the unit.
#[test]
fn an_answer_for_an_earlier_opening_at_the_same_ord_is_refused_gate_changed() {
    let rig = rig("t6-gate-seq");
    let worker = Arc::new(MemberTimesOutTwice {
        inner: MemberRunner::new(|_| "reviewed\nSTEP write: ACCEPT — it covers it".into()),
        turns: AtomicUsize::new(0),
    });
    let db = rig.dir.join("core.db").to_string_lossy().into_owned();
    let e = supervised(
        &rig,
        &db,
        worker,
        Arc::new(FakeHost::new(|_, _| Ok("DONE".into()))),
        Arc::new(FakeCouncil::yes()),
        false,
    );
    let mut evs = Vec::new();
    launch_member_run_confirm(&e, "t6gs", HumanConfirm::Before(99));
    wait_status(&e, "t6gs", SessionStatus::AwaitingHuman);
    collect(&e, &mut evs);
    let first = last_gate_seq(&evs, "t6gs", WRITE);
    let expect = |seq: u32| crate::workflow::GateExpect {
        ord: Some(WRITE),
        plan_rev: None,
        gate_seq: Some(seq),
    };
    // The card of the first opening is answered: the step runs again and times out again, so a
    // NEW gate opens at the same ord, of the same kind.
    e.core
        .confirm_gate_expecting("t6gs", approve(None), None, Some(expect(first)))
        .expect("the answer for the open gate is taken");
    // Wait for the second opening's own awaitingHuman, not only for the status: right after the
    // answer the status can still read the first opening's AwaitingHuman (Windows CI, core#1918).
    wait_for("the write gate to open a second time", || {
        collect(&e, &mut evs);
        awaiting_at(&evs, "t6gs", WRITE) >= 2
    });
    wait_status(&e, "t6gs", SessionStatus::AwaitingHuman);
    let second = last_gate_seq(&evs, "t6gs", WRITE);
    assert!(
        second > first,
        "a re-opened gate is a new opening: {first} then {second}"
    );
    let store = wicked_apps_core::open_store_ro(Some(&e.db)).unwrap();
    let rows = crate::interaction::list_interactions(
        &store,
        Some("t6gs"),
        Some(crate::interaction::InteractionStatus::Open),
    )
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].ord, rows[0].gate_seq), (Some(WRITE), second));
    drop(store);
    // The card's read (`GET /gate`) names the same opening.
    let card = e
        .core
        .gate_actions("t6gs")
        .unwrap()
        .expect("a gate is open");
    assert_eq!(card.gate_seq, Some(second));
    // The earlier card's answer (same ord, same kind) is refused, and the gate stays open.
    let err = e
        .core
        .confirm_gate_expecting("t6gs", approve(None), None, Some(expect(first)))
        .expect_err("an answer for an earlier opening");
    assert!(err.to_string().starts_with("gate_changed:"), "{err}");
    assert_eq!(status(&e, "t6gs"), Some(SessionStatus::AwaitingHuman));
    // The current opening's answer is taken.
    e.core
        .confirm_gate_expecting("t6gs", approve(None), None, Some(expect(second)))
        .expect("the answer for the open gate is taken");
    wait_status(&e, "t6gs", SessionStatus::Completed);
}

// ── (k) restart mid-step ─────────────────────────────────────────────────────────────────────────

/// Attempt 0 of unit 0 plays the supervisor raising one HIGH on it, then hangs (the daemon dies
/// mid-turn); every later attempt records its input and returns.
struct DyingRunner {
    bus: crate::team::publish::TeamBus,
    release: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    seen: std::sync::Mutex<Vec<StepInput>>,
}

impl StepRunner for DyingRunner {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        self.seen.lock().unwrap().push(i.clone());
        if i.unit_ix == 0 && i.attempt == 0 {
            let f =
                crate::team::publish::tests::fixture_with(tev::FINDING_RAISED, 0, &i.run_id, |p| {
                    p["ord"] = serde_json::json!(i.unit.ord);
                    p["attempt"] = serde_json::json!(0);
                    p["raise_seq"] = serde_json::json!(1);
                    p["by"] = serde_json::json!("claude#9");
                });
            self.bus.publish(&f).expect("the finding is on the bus");
            if let Some(rx) = self.release.lock().unwrap().take() {
                let _ = rx.recv();
            }
        }
        StepOutput {
            run_id: i.run_id.clone(),
            unit_ix: i.unit_ix,
            attempt: i.attempt,
            output: "done".into(),
            status: StepStatus::Ok,
            usage: None,
            files: Vec::new(),
            tools: Vec::new(),
            governed: false,
        }
    }
}

/// The restart fixture: engine 1 runs attempt 0 of unit 0 until it has claimed and raised one
/// HIGH, then dies. Returns the rig, the db, the team state persisted before the kill, the
/// release for the hung worker, and engine 2's worker.
fn killed_mid_step(
    name: &str,
    exec: bool,
) -> (
    Rig,
    String,
    crate::domain::RunTeamState,
    std::sync::mpsc::Sender<()>,
) {
    let rig = rig(name);
    let db = rig.dir.join("core.db").to_string_lossy().into_owned();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let w1 = Arc::new(DyingRunner {
        bus: rig.team_bus(),
        release: std::sync::Mutex::new(Some(release_rx)),
        seen: Default::default(),
    });
    let e1 = supervised(
        &rig,
        &db,
        w1,
        Arc::new(FakeHost::new(|_, _| Ok("DONE".into()))),
        Arc::new(FakeCouncil::yes()),
        exec,
    );
    launch_team(&e1, name);
    wait_for("attempt 0's claim and its HIGH", || {
        payloads(&rig, name, tev::FINDING_RAISED).len() == 1
            && payloads(&rig, name, tev::STEP_CLAIMED).len() == 1
    });
    assert!(payloads(&rig, name, tev::STEP_COMPLETED).is_empty());
    let team = e1
        .core
        .sessions_detail()
        .unwrap()
        .into_iter()
        .find(|v| v.session.id == name)
        .unwrap()
        .session
        .team
        .unwrap();
    stop(e1);
    (rig, db, team, release_tx)
}

fn restart(rig: &Rig, db: &str, exec: bool) -> (Engine, Arc<DyingRunner>) {
    let w2 = Arc::new(DyingRunner {
        bus: rig.team_bus(),
        release: std::sync::Mutex::new(None),
        seen: Default::default(),
    });
    let e2 = supervised(
        rig,
        db,
        w2.clone(),
        Arc::new(FakeHost::new(|_, _| Ok("DONE".into()))),
        Arc::new(FakeCouncil::yes()),
        exec,
    );
    (e2, w2)
}

fn assert_recovered(
    rig: &Rig,
    e2: &Engine,
    w2: &DyingRunner,
    run: &str,
    before: &crate::domain::RunTeamState,
) {
    wait_status(e2, run, SessionStatus::Completed);
    // The redriven attempt's claim attached LIVE: its gate read S's fold, never a timeout.
    let view = e2.core.run_team(run).unwrap().unwrap();
    assert_eq!(
        view.units[0].ledger_source.as_deref(),
        Some("folded"),
        "{view:?}"
    );
    assert_eq!(
        view.units[0].final_pass.as_deref(),
        Some("completed"),
        "{view:?}"
    );
    // The carried HIGH reached the redriven attempt's boundary, labelled.
    let redriven = w2
        .seen
        .lock()
        .unwrap()
        .iter()
        .rfind(|i| i.unit_ix == 0 && i.attempt >= 1)
        .cloned()
        .expect("unit 0 was redriven");
    assert!(redriven.attempt >= 1);
    let advice = redriven
        .prior_outputs
        .iter()
        .find(|p| p.label == crate::team::runner::ADVICE_LABEL)
        .expect("the advice block");
    assert!(
        advice.output.contains("carried_from_attempt:0"),
        "{}",
        advice.output
    );
    // The fold of the redriven attempt holds the carried finding.
    let folded = payloads(rig, run, tev::LEDGER_FOLDED);
    let ord = redriven.unit.ord;
    let f = folded
        .iter()
        .find(|p| p["ord"] == ord && p["attempt"] == redriven.attempt)
        .expect("the redriven attempt folded");
    assert!(f["ledger"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x["carriedFromAttempt"] == 0));
    assert!(
        !folded.iter().any(|p| p["ord"] == ord && p["attempt"] == 0),
        "the dead attempt is never folded"
    );
    // The team state persisted before the kill is the one the run resumed on.
    let after = e2
        .core
        .sessions_detail()
        .unwrap()
        .into_iter()
        .find(|v| v.session.id == run)
        .unwrap()
        .session
        .team
        .unwrap();
    assert_eq!(after.plan_rev, before.plan_rev);
    assert_eq!(after.stream_floor, before.stream_floor);
    assert!(after.gate_seq >= before.gate_seq);
}

/// T6 (k), orphan + `POST /runs/:id/resume`: the daemon dies after attempt 0's `step.claimed` and
/// before its `step.completed`, with one unanswered HIGH on the stream. The new daemon's
/// supervisor replays the run from its `stream_floor`; the resumed attempt 1's claim attaches
/// live (no gate timeout), its boundary carries the HIGH `carried_from_attempt:0`, the plan and
/// gate sequence are those persisted before the kill, and the run completes.
#[test]
fn t6_k_restart_mid_step_resume_carries_the_high_and_attaches_live() {
    let (rig, db, before, release) = killed_mid_step("t6k-res", false);
    let (e2, w2) = restart(&rig, &db, false);
    assert_eq!(
        status(&e2, "t6k-res"),
        Some(SessionStatus::Executing),
        "an orphan"
    );
    e2.core.resume_run("t6k-res").unwrap();
    assert_recovered(&rig, &e2, &w2, "t6k-res", &before);
    drop(release);
}

/// T6 (k), armed exec redrive: the same kill, on an exec-mediated daemon; the new daemon
/// redrives the cursor unit itself (attempt bumped) and the same holds.
#[test]
fn t6_k_restart_mid_step_exec_redrive_carries_the_high_and_attaches_live() {
    let (rig, db, before, release) = killed_mid_step("t6k-exec", true);
    let (e2, w2) = restart(&rig, &db, true);
    assert_recovered(&rig, &e2, &w2, "t6k-exec", &before);
    drop(release);
}

/// T6 (k), the stream gap: the same kill, then the bus loses the run's `path.started` and attempt
/// 0's rows. The redriven attempt's fold is `stream_gap`, and the gate pauses for a human instead
/// of passing.
#[test]
fn t6_k_with_the_stream_gone_the_gate_records_stream_gap_and_pauses() {
    let (rig, db, _before, release) = killed_mid_step("t6k-gap", false);
    let conn = rig.conn();
    conn.execute(
        "DELETE FROM events WHERE subdomain = 'core.team' AND (event_type = ?1 OR \
         json_extract(payload, '$.attempt') = 0)",
        [tev::PATH_STARTED],
    )
    .unwrap();
    drop(conn);
    let (e2, _w2) = restart(&rig, &db, false);
    e2.core.resume_run("t6k-gap").unwrap();
    wait_status(&e2, "t6k-gap", SessionStatus::AwaitingHuman);
    let view = e2.core.run_team("t6k-gap").unwrap().unwrap();
    assert_eq!(
        view.units[0].final_pass.as_deref(),
        Some("stream_gap"),
        "{view:?}"
    );
    assert_eq!(view.units[0].team_pause, Some(true));
    assert_eq!(
        awaiting_kinds(&drain_events(&e2), "t6k-gap"),
        vec!["team_dispute".to_string()]
    );
    drop(release);
}

/// T6: an amend on a dispute over a unit with no creator to rerun is refused BEFORE the gate row
/// resolves or its `gate.decided` is published — the run stays paused on the same dispute.
#[test]
fn t6_an_amend_with_no_creator_to_rerun_is_refused_and_the_dispute_stays_open() {
    let rig = rig("t6-amend-no");
    let e = engine_running(
        &rig,
        fast(&rig),
        Arc::new(RaisingRunner {
            bus: rig.team_bus(),
            on_ix: 1,
        }),
    );
    launch_team(&e, "t6anc");
    wait_status(&e, "t6anc", SessionStatus::AwaitingHuman);
    let err = e
        .core
        .confirm_gate("t6anc", approve(Some("rework it")))
        .unwrap_err();
    assert!(format!("{err:#}").contains("no creator phase"), "{err:#}");
    assert!(payloads(&rig, "t6anc", tev::GATE_DECIDED)
        .iter()
        .all(|p| p["kind"] != "team_dispute"));
    assert_eq!(status(&e, "t6anc"), Some(SessionStatus::AwaitingHuman));
    e.core.confirm_gate("t6anc", approve(None)).unwrap();
    wait_status(&e, "t6anc", SessionStatus::Completed);
}

/// Edit a stopped engine's store: `f` over the run's session and its units.
fn edit_store(
    db: &str,
    run: &str,
    f: impl FnOnce(&mut crate::domain::AgentSession, &mut Vec<crate::domain::WorkUnit>),
) {
    let mut store = wicked_apps_core::open_store_any(Some(db)).expect("store opens");
    let mut s = crate::domain::get_session(&store, run).unwrap().unwrap();
    let mut units = crate::domain::session_units(&store, run).unwrap();
    f(&mut s, &mut units);
    crate::domain::put_node(&mut store, s.to_node()).unwrap();
    for u in &units {
        crate::domain::put_node(&mut store, u.to_node()).unwrap();
    }
}

/// Restart between the fold and the `team_dispute` pause (the unit is done, its ledger pauses, and
/// no gate was opened): the resumed run opens the dispute instead of passing the unit.
#[test]
fn t6_restart_between_the_fold_and_the_dispute_pause_reopens_the_dispute() {
    let rig = rig("t6-owed-d");
    let db = rig.dir.join("core.db").to_string_lossy().into_owned();
    {
        let core = Core::spawn_with_engine_team(
            db.clone(),
            Arc::new(StubDispatcher),
            Arc::new(RaisingRunner {
                bus: rig.team_bus(),
                on_ix: 0,
            }),
            fast(&rig),
        );
        let e = Engine {
            events: core.subscribe(),
            core,
            runner: Arc::new(CountingRunner::default()),
            db: db.clone(),
        };
        launch_team(&e, "t6od");
        wait_status(&e, "t6od", SessionStatus::AwaitingHuman);
        stop(e);
    }
    // The state a crash between the fold's unit write and the pause leaves behind.
    edit_store(&db, "t6od", |s, _| {
        s.status = SessionStatus::Executing;
        if let Some(t) = s.team.as_mut() {
            t.dispute = None;
        }
    });
    let e = engine_on(&db, fast(&rig));
    e.core.resume_run("t6od").unwrap();
    wait_status(&e, "t6od", SessionStatus::AwaitingHuman);
    assert!(awaiting_kinds(&drain_events(&e), "t6od")
        .iter()
        .any(|k| k == "team_dispute"));
    assert_eq!(
        e.runner.0.load(AtomicOrdering::SeqCst),
        0,
        "the unit is not re-run"
    );
    e.core.confirm_gate("t6od", approve(None)).unwrap();
    wait_status(&e, "t6od", SessionStatus::Completed);
}

/// Restart between a member's fold and the PA's review (the unit is done, not counted, and no
/// review is under way): the resumed run dispatches the PA's review — the member's work is not
/// re-run and the step does not count on its own.
#[test]
fn t6_restart_between_a_members_fold_and_the_review_dispatches_the_review() {
    let (rig, e, _worker, _) = member_engine(
        "t6-owed-r",
        |_| "STEP write: ACCEPT — ok".into(),
        |_, _| Ok("DONE".into()),
        FakeCouncil::yes(),
    );
    launch_member_run(&e, "t6or");
    wait_status(&e, "t6or", SessionStatus::Completed);
    let db = e.db.clone();
    stop(e);
    // The run never ended in the state being reconstructed: no `path.ended` on the bus or record.
    rig.conn()
        .execute(
            "DELETE FROM events WHERE event_type = ?1",
            [tev::PATH_ENDED],
        )
        .unwrap();
    edit_store(&db, "t6or", |s, units| {
        s.status = SessionStatus::Executing;
        s.finished_at = None;
        if let Some(t) = s.team.as_mut() {
            t.ended = false;
        }
        let ix = units.iter().position(|u| u.ord == WRITE).unwrap();
        s.unit_ix = ix;
        let ms = units[ix].member_step.as_mut().unwrap();
        ms.counted = false;
        ms.reviewing = None;
        ms.reviews.clear();
        for u in units.iter_mut().skip(ix + 1) {
            u.status = crate::domain::UnitStatus::Pending;
        }
    });
    let worker = MemberRunner::new(|_| "STEP write: ACCEPT — ok".into());
    let e2 = supervised(
        &rig,
        &db,
        worker.clone(),
        Arc::new(FakeHost::new(|_, _| Ok("DONE".into()))),
        Arc::new(FakeCouncil::yes()),
        false,
    );
    e2.core.resume_run("t6or").unwrap();
    wait_status(&e2, "t6or", SessionStatus::Completed);
    let runs = worker.inputs(WRITE);
    assert_eq!(runs.len(), 1, "only the PA's review ran");
    assert!(runs[0]
        .unit
        .member_step
        .as_ref()
        .is_some_and(|m| m.reviewing.is_some()));
    assert!(unit_view(&e2, "t6or", WRITE).member_step.unwrap().counted);
}

/// T3 (codex round 7): a team run launched on a bare composed def (no plan, no preset) says so:
/// `path.started{workflow: null, plan: false}`.
#[test]
fn path_started_of_a_bare_def_names_neither_a_preset_nor_a_plan() {
    let rig = rig("psbare");
    let e = engine(&rig, fast(&rig));
    launch_team(&e, "psbare");
    wait_for("path.started", || {
        rig.types("psbare").contains(&tev::PATH_STARTED.to_string())
    });
    let c = rig.conn();
    let payload: String = c
        .query_row(
            "SELECT payload FROM events WHERE event_type = ?1",
            [tev::PATH_STARTED],
            |r| r.get(0),
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(v["workflow"], serde_json::Value::Null);
    assert_eq!(v["plan"], false);
}

// ── T3 round 9 (codex on #622): a plan-gate answer applies only after its gate.decided lands ────

/// A bound long enough to hold a fact back for the test (retries every 100 ms for ~90 s), so the
/// test releases the bus well inside it and the retry lands the fact.
fn holding(rig: &Rig) -> TeamConfig {
    TeamConfig::new(Some(rig.bus.clone()), Some(rig.outbox.clone()))
        .with_schedule(vec![Duration::from_millis(100); 900])
        .with_attempt_wait(Duration::from_millis(30))
}

fn steps(v: serde_json::Value) -> crate::PlanSteps {
    serde_json::from_value(v).expect("a plan")
}

/// An auto-mode `build` plan whose declared touch set cannot be scored (no repo, so no graph):
/// scores 100, is high risk, and pauses `plan_approval` before its first unit (T2 (g)). It
/// declares `touch`, so the launch decides it (X1: a plan with none is scoped by its PA first).
fn launch_plan_run(e: &Engine, run: &str) {
    let _floor = floor_read_lock();
    e.core
        .launch_run(LaunchSpec {
            scope: None,
            base_ref: None,
            project_id: None,
            problem: "add SSO login".into(),
            clis: vec![cli("a"), cli("b")],
            entity_mode: crate::EntityMode::Shared,
            session_id: run.into(),
            human_confirm: HumanConfirm::None,
            auto_deliver: false,
            repo_ref: None,
            workflow: None,
            extra_write_roots: Vec::new(),
            extra_read_roots: Vec::new(),
            optional_read_roots: Vec::new(),
            project_graph: None,
            plan: Some(steps(serde_json::json!({
                "steps": [{"catalog": "build", "id": "build"}],
                "touch": ["src/sso.rs"]
            }))),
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
    // (core#1916) Planning (and its seat-floor read) runs after launch_run returns.
    e.core.ping();
}

fn open_gate_kinds(db: &str, run: &str) -> Vec<String> {
    let store = wicked_apps_core::open_store_any(Some(db)).expect("store opens");
    crate::interaction::list_interactions(
        &store,
        Some(run),
        Some(crate::interaction::InteractionStatus::Open),
    )
    .unwrap()
    .into_iter()
    .filter_map(|r| r.gate_kind)
    .collect()
}

/// Launch the plan run and wait until its `plan_approval` gate is open AND its `gate.opened` is
/// on the bus (so everything the launch published has landed).
fn at_the_plan_gate(rig: &Rig, e: &Engine, run: &str) {
    launch_plan_run(e, run);
    wait_for("the plan_approval gate", || {
        open_gate_kinds(&e.db, run) == vec![crate::plan_gate::GATE_KIND.to_string()]
            && rig.types(run).contains(&tev::GATE_OPENED.to_string())
    });
}

fn unit_ids(e: &Engine, run: &str) -> Vec<String> {
    e.core
        .sessions_detail()
        .unwrap()
        .into_iter()
        .filter(|v| v.session.id == run)
        .flat_map(|v| v.units)
        .map(|u| {
            u.id.strip_prefix(&format!("{run}:"))
                .unwrap_or(&u.id)
                .to_string()
        })
        .collect()
}

/// `(rev, accepted_rev)` of the run's plan state.
fn plan_revs(e: &Engine, run: &str) -> (u32, u32) {
    let s = e
        .core
        .sessions_detail()
        .unwrap()
        .into_iter()
        .find(|v| v.session.id == run)
        .expect("run")
        .session;
    let tp = s.team_plan.expect("plan state");
    (tp.rev, tp.accepted_rev)
}

fn count(types: &[String], ty: &str) -> usize {
    types.iter().filter(|t| *t == ty).count()
}

/// The edit every test answers with: accepted as rev 2, floor-filled around `make` + `prove`.
fn the_edit() -> HumanDecision {
    HumanDecision::EditPlan {
        plan: steps(serde_json::json!({"steps": [
            {"catalog": "build", "id": "make"},
            {"catalog": "test", "id": "prove"}
        ]})),
        note: None,
    }
}

/// (crew#1139) [`the_edit`] with the operator's note.
fn the_edit_noted(note: &str) -> HumanDecision {
    match the_edit() {
        HumanDecision::EditPlan { plan, .. } => HumanDecision::EditPlan {
            plan,
            note: Some(note.to_string()),
        },
        _ => unreachable!(),
    }
}

/// (crew#1139) The run's units whose instruction carries `note` as an operator amendment, with how
/// many times each carries it.
fn noted_units(e: &Engine, run: &str, note: &str) -> Vec<(String, usize)> {
    let segment = format!(" (operator amendment: {note})");
    e.core
        .sessions_detail()
        .unwrap()
        .into_iter()
        .filter(|v| v.session.id == run)
        .flat_map(|v| v.units)
        .filter(|u| u.description.contains(&segment))
        .map(|u| {
            let n = u.description.matches(&segment).count();
            (
                u.id.strip_prefix(&format!("{run}:"))
                    .unwrap_or(&u.id)
                    .to_string(),
                n,
            )
        })
        .collect()
}

/// The launch's plan (rev 1, held): its unit ids.
const HELD_UNITS: [&str; 6] = [
    "test_plan",
    "design",
    "architecture",
    "build",
    "review",
    "security_review",
];

/// The accepted edit's units (DES §8.5's 70-100 floor around `make` + `prove`).
const EDITED_UNITS: [&str; 7] = [
    "test_plan",
    "design",
    "architecture",
    "make",
    "prove",
    "review",
    "security_review",
];

/// What the launch put on the bus before the gate was answered.
fn launch_facts() -> Vec<String> {
    [
        tev::PATH_STARTED,
        tev::PLAN_PROPOSED,
        tev::PATH_SCORED,
        tev::GATE_OPENED,
    ]
    .map(str::to_string)
    .to_vec()
}

/// Answer `decision` from another thread; the reply is held while the gate's `gate.decided`
/// is in flight.
fn answer_async(
    e: &Engine,
    run: &str,
    decision: HumanDecision,
) -> std::sync::mpsc::Receiver<anyhow::Result<SessionStatus>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let core = e.core.clone();
    let owned = run.to_string();
    std::thread::spawn(move || {
        let _ = tx.send(core.confirm_gate(&owned, decision));
    });
    wait_for("the gate.decided to be in flight", || {
        e.core
            .run_team(run)
            .ok()
            .flatten()
            .and_then(|v| v.pending)
            .is_some()
    });
    rx
}

/// Round 9 (1): an ACCEPTED edit whose `gate.decided` is held back changes nothing — no
/// `plan.proposed` for it on the bus, the rev and the units untouched, nothing dispatched. Once
/// the bus takes it: `gate.decided`, then the edit's `plan.proposed` / `path.scored`, then
/// `plan.accepted`, in that order, and the units swapped exactly once.
#[test]
fn an_accepted_edit_applies_only_after_its_gate_decided_lands() {
    let rig = rig("r9held");
    let e = engine(&rig, holding(&rig));
    at_the_plan_gate(&rig, &e, "r9h");
    assert_eq!(unit_ids(&e, "r9h"), HELD_UNITS);
    assert_eq!(plan_revs(&e, "r9h"), (1, 0));
    rig.refuse(&[tev::GATE_DECIDED]);
    let reply = answer_async(&e, "r9h", the_edit());
    // Several retries of the held fact: nothing may move meanwhile.
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        rig.types("r9h"),
        launch_facts(),
        "no edit fact ahead of gate.decided"
    );
    assert_eq!(plan_revs(&e, "r9h"), (1, 0), "the rev is unchanged");
    assert_eq!(unit_ids(&e, "r9h"), HELD_UNITS, "the units are unchanged");
    assert_eq!(e.runner.0.load(AtomicOrdering::SeqCst), 0);
    rig.allow();
    let status = reply
        .recv_timeout(Duration::from_secs(90))
        .expect("the reply settles")
        .expect("the edit is accepted");
    assert_ne!(status, SessionStatus::AwaitingHuman);
    wait_for("plan.accepted", || {
        rig.types("r9h").contains(&tev::PLAN_ACCEPTED.to_string())
    });
    // (round 10, LOW 8) The released run says it resumed — once.
    assert_eq!(resumed(&drain_events(&e), "r9h"), 1);
    let mut want = launch_facts();
    want.extend(
        [
            tev::GATE_DECIDED,
            tev::PLAN_PROPOSED,
            tev::PATH_SCORED,
            tev::PLAN_ACCEPTED,
        ]
        .map(str::to_string),
    );
    let types = rig.types("r9h");
    assert_eq!(types[..want.len()], want[..], "{types:?}");
    assert_eq!(count(&types, tev::PLAN_PROPOSED), 2);
    assert_eq!(count(&types, tev::PLAN_ACCEPTED), 1);
    assert_eq!(plan_revs(&e, "r9h"), (2, 2));
    assert_eq!(unit_ids(&e, "r9h"), EDITED_UNITS);
}

/// (core#1925) Each unit records the plan revision it was dispatched under: after an edit
/// accepted at the plan gate (rev 2), the units the run released ran from rev 2, and the run view
/// says so; a unit not yet dispatched has none.
#[test]
fn units_record_the_plan_rev_they_ran_under() {
    let rig = rig("prrev");
    let e = engine(&rig, fast(&rig));
    at_the_plan_gate(&rig, &e, "prr");
    let s = e.core.confirm_gate("prr", the_edit()).unwrap();
    assert_ne!(s, SessionStatus::AwaitingHuman);
    let revs = || -> Vec<(String, Option<u32>)> {
        e.core
            .sessions_detail()
            .unwrap()
            .into_iter()
            .filter(|v| v.session.id == "prr")
            .flat_map(|v| v.units)
            .map(|u| (u.id.clone(), u.plan_rev))
            .collect()
    };
    wait_for("a unit dispatched under the edit's rev", || {
        revs().iter().any(|(_, r)| r.is_some())
    });
    assert_eq!(plan_revs(&e, "prr"), (2, 2));
    let revs = revs();
    assert_eq!(revs.len(), EDITED_UNITS.len(), "{revs:?}");
    assert!(
        revs.iter().all(|(_, r)| r.is_none() || *r == Some(2)),
        "{revs:?}"
    );
}

/// Round 9 (2): the edit's `gate.decided` fails past the bound → the run pauses
/// `team_transport` with the edit still staged: the old plan and units untouched. "Continue
/// without team" then applies the edit, un-teamed.
#[test]
fn an_edit_whose_gate_decided_fails_pauses_and_continue_without_team_applies_it() {
    let rig = rig("r9fail");
    let e = engine(&rig, fast(&rig));
    at_the_plan_gate(&rig, &e, "r9f");
    rig.refuse(&[tev::GATE_DECIDED]);
    let status = e.core.confirm_gate("r9f", the_edit()).unwrap();
    assert_eq!(status, SessionStatus::AwaitingHuman);
    wait_for("the team_transport pause", || {
        open_gate_kinds(&e.db, "r9f") == vec![TEAM_TRANSPORT_GATE.to_string()]
    });
    let view = e.core.run_team("r9f").unwrap().unwrap();
    assert_eq!(view.pending.as_deref(), Some(tev::GATE_DECIDED), "{view:?}");
    assert_eq!(plan_revs(&e, "r9f"), (1, 0), "the old plan stands");
    assert_eq!(unit_ids(&e, "r9f"), HELD_UNITS, "the old units stand");
    assert_eq!(e.runner.0.load(AtomicOrdering::SeqCst), 0);
    assert_eq!(count(&rig.types("r9f"), tev::PLAN_PROPOSED), 1);
    e.core
        .confirm_gate("r9f", approve(Some(CONTINUE_WITHOUT_TEAM)))
        .unwrap();
    wait_for("the first dispatch", || {
        e.runner.0.load(AtomicOrdering::SeqCst) >= 1
    });
    assert_eq!(plan_revs(&e, "r9f"), (2, 2), "the staged edit applied");
    assert_eq!(unit_ids(&e, "r9f"), EDITED_UNITS);
    assert_eq!(e.core.run_team("r9f").unwrap().unwrap().transport, "none");
}

/// Round 9 (3): a restart after the `gate.decided` acknowledgement was recorded and before the
/// staged edit was applied applies it at boot — once: the rev is 2 (not 3), the units are the
/// edit's, the edit's `plan.proposed` is on the bus once, and a second restart changes nothing.
#[test]
fn a_restart_between_the_ack_and_the_apply_applies_the_edit_exactly_once() {
    let rig = rig("r9boot");
    let e = engine(&rig, fast(&rig));
    at_the_plan_gate(&rig, &e, "r9b");
    rig.refuse(&[tev::GATE_DECIDED]);
    e.core.confirm_gate("r9b", the_edit()).unwrap();
    wait_for("the team_transport pause", || {
        open_gate_kinds(&e.db, "r9b") == vec![TEAM_TRANSPORT_GATE.to_string()]
    });
    assert_eq!(
        plan_revs(&e, "r9b"),
        (1, 0),
        "nothing applied before the ack"
    );
    let db = e.db.clone();
    stop(e);
    // The crash window: the retried gate.decided landed and its acknowledgement was persisted
    // (`Acknowledged`, the gate closed) — the apply never ran.
    rig.allow();
    let mut store = wicked_apps_core::open_store_any(Some(&db)).expect("store opens");
    let mut session = crate::domain::get_session(&store, "r9b").unwrap().unwrap();
    let team = session.team.as_mut().expect("team state");
    team.open_gate = None;
    let pending = team.pending.as_mut().expect("the pending gate.decided");
    assert!(
        pending.staged.is_some(),
        "the edit is staged on the pending fact"
    );
    pending.stage = crate::domain::PendingStage::Acknowledged;
    crate::domain::put_node(&mut store, session.to_node()).unwrap();
    crate::interaction::resolve_open_for_session(
        &mut store,
        "r9b",
        crate::interaction::InteractionStatus::Answered,
        Some(r#"{"approve":true,"action":"approve","amend":null}"#.to_string()),
        crate::interaction::now_millis(),
    )
    .unwrap();
    // The test's own connection closes synchronously on drop; the engine's was waited for above.
    drop(store);
    let e = engine_on(&db, fast(&rig));
    assert_eq!(plan_revs(&e, "r9b"), (2, 2), "applied at boot");
    assert_eq!(unit_ids(&e, "r9b"), EDITED_UNITS);
    assert_eq!(e.core.run_team("r9b").unwrap().unwrap().pending, None);
    assert!(
        open_gate_kinds(&db, "r9b").is_empty(),
        "nothing is asked again"
    );
    e.core.resume_run("r9b").unwrap();
    wait_for("plan.accepted", || {
        rig.types("r9b").contains(&tev::PLAN_ACCEPTED.to_string())
    });
    let types = rig.types("r9b");
    assert_eq!(count(&types, tev::GATE_DECIDED), 1, "{types:?}");
    assert_eq!(count(&types, tev::PLAN_PROPOSED), 2, "{types:?}");
    let decided = types.iter().position(|t| t == tev::GATE_DECIDED).unwrap();
    let proposed = types.iter().rposition(|t| t == tev::PLAN_PROPOSED).unwrap();
    assert!(decided < proposed, "{types:?}");
    stop(e);
    let e = engine_on(&db, fast(&rig));
    assert_eq!(
        plan_revs(&e, "r9b"),
        (2, 2),
        "a second boot re-applies nothing"
    );
    assert_eq!(unit_ids(&e, "r9b"), EDITED_UNITS);
    assert_eq!(count(&rig.types("r9b"), tev::PLAN_PROPOSED), 2);
}

/// (crew#1139) An EDITED plan approval carries the operator's note: it lands after the re-plan on
/// the edited plan's FIRST creator step (`make`, not the held plan's `build`), once, and the run
/// dispatches as planned. Before the fix `EditPlan` had no note and the binding refused `amend`
/// beside `planJson`.
#[test]
fn an_edited_approval_lands_its_note_on_the_edited_plans_first_creator_step_1139() {
    let rig = rig("n1139e");
    let e = engine(&rig, fast(&rig));
    at_the_plan_gate(&rig, &e, "ne");
    let note = "keep the OS-metadata list in the mirrored fixture";
    e.core.confirm_gate("ne", the_edit_noted(note)).unwrap();
    wait_for("the first dispatch", || {
        e.runner.0.load(AtomicOrdering::SeqCst) >= 1
    });
    assert_eq!(unit_ids(&e, "ne"), EDITED_UNITS);
    assert_eq!(noted_units(&e, "ne", note), [("make".to_string(), 1)]);
    let units = e
        .core
        .sessions_detail()
        .unwrap()
        .into_iter()
        .find(|v| v.session.id == "ne")
        .unwrap()
        .units;
    let first_creator = units
        .iter()
        .find(|u| u.role == crate::workflow::PhaseRole::Creator)
        .map(|u| u.id.as_str());
    assert_eq!(
        first_creator,
        Some("ne:make"),
        "make is the first creator step"
    );
}

/// (crew#1139) A refused edit re-opens the gate and lands nothing: the note goes with a release.
#[test]
fn a_refused_edit_lands_no_note_1139() {
    let rig = rig("n1139r");
    let e = engine(&rig, fast(&rig));
    at_the_plan_gate(&rig, &e, "nr");
    let refused = HumanDecision::EditPlan {
        plan: steps(serde_json::json!({
            "steps": [{"catalog": "build", "id": "build"}],
            "override": {"remove": ["review"], "reason": "trust me"}
        })),
        note: Some("never lands".into()),
    };
    let status = e.core.confirm_gate("nr", refused).unwrap();
    assert_eq!(status, SessionStatus::AwaitingHuman);
    wait_for("the second gate.opened", || {
        count(&rig.types("nr"), tev::GATE_OPENED) == 2
    });
    assert!(noted_units(&e, "nr", "never lands").is_empty());
    assert_eq!(unit_ids(&e, "nr"), HELD_UNITS);
    assert_eq!(e.runner.0.load(AtomicOrdering::SeqCst), 0);
}

/// (crew#1139, xreview) "Continue without team" applies the staged answer with its note.
#[test]
fn continue_without_team_applies_a_noted_edit_with_its_note_1139() {
    let rig = rig("n1139c");
    let e = engine(&rig, fast(&rig));
    at_the_plan_gate(&rig, &e, "nc");
    rig.refuse(&[tev::GATE_DECIDED]);
    let note = "stay inside src/";
    let status = e.core.confirm_gate("nc", the_edit_noted(note)).unwrap();
    assert_eq!(status, SessionStatus::AwaitingHuman);
    wait_for("the team_transport pause", || {
        open_gate_kinds(&e.db, "nc") == vec![TEAM_TRANSPORT_GATE.to_string()]
    });
    assert!(
        noted_units(&e, "nc", note).is_empty(),
        "nothing lands while it is staged"
    );
    e.core
        .confirm_gate("nc", approve(Some(CONTINUE_WITHOUT_TEAM)))
        .unwrap();
    wait_for("the first dispatch", || {
        e.runner.0.load(AtomicOrdering::SeqCst) >= 1
    });
    assert_eq!(unit_ids(&e, "nc"), EDITED_UNITS);
    assert_eq!(noted_units(&e, "nc", note), [("make".to_string(), 1)]);
}

/// (crew#1139, xreview) A staged answer recorded before the note existed reads back with none, and
/// one without a note writes no `note` key.
#[test]
fn a_staged_release_without_a_note_round_trips_1139() {
    let old = crate::plan_gate::StagedRelease {
        state: crate::plan_gate::TeamPlanState::default(),
        facts: Vec::new(),
        def: None,
        reopen: false,
        note: None,
    };
    let v = serde_json::to_value(&old).unwrap();
    assert!(v.get("note").is_none(), "{v}");
    let back: crate::plan_gate::StagedRelease = serde_json::from_value(v).unwrap();
    assert_eq!(back.note, None);
    let noted = crate::plan_gate::StagedRelease {
        note: Some("n".into()),
        ..old
    };
    let back: crate::plan_gate::StagedRelease =
        serde_json::from_value(serde_json::to_value(&noted).unwrap()).unwrap();
    assert_eq!(back.note.as_deref(), Some("n"));
}

/// (crew#1139) The note rides the STAGED answer: a restart between the `gate.decided` ack and the
/// apply lands it at boot, once, and a second boot does not land it again.
#[test]
fn a_noted_edit_applied_at_boot_lands_its_note_once_1139() {
    let rig = rig("n1139b");
    let e = engine(&rig, fast(&rig));
    at_the_plan_gate(&rig, &e, "nb");
    rig.refuse(&[tev::GATE_DECIDED]);
    let note = "answer in a table";
    e.core.confirm_gate("nb", the_edit_noted(note)).unwrap();
    wait_for("the team_transport pause", || {
        open_gate_kinds(&e.db, "nb") == vec![TEAM_TRANSPORT_GATE.to_string()]
    });
    assert!(
        noted_units(&e, "nb", note).is_empty(),
        "nothing lands before the ack"
    );
    let db = e.db.clone();
    stop(e);
    rig.allow();
    let mut store = wicked_apps_core::open_store_any(Some(&db)).expect("store opens");
    let mut session = crate::domain::get_session(&store, "nb").unwrap().unwrap();
    let team = session.team.as_mut().expect("team state");
    team.open_gate = None;
    let pending = team.pending.as_mut().expect("the pending gate.decided");
    assert_eq!(
        pending.staged.as_ref().and_then(|r| r.note.as_deref()),
        Some(note),
        "the note is staged with the answer"
    );
    pending.stage = crate::domain::PendingStage::Acknowledged;
    crate::domain::put_node(&mut store, session.to_node()).unwrap();
    crate::interaction::resolve_open_for_session(
        &mut store,
        "nb",
        crate::interaction::InteractionStatus::Answered,
        Some(r#"{"approve":true,"action":"approve","amend":null}"#.to_string()),
        crate::interaction::now_millis(),
    )
    .unwrap();
    // The test's own connection closes synchronously on drop; the engine's was waited for above.
    drop(store);
    let e = engine_on(&db, fast(&rig));
    assert_eq!(unit_ids(&e, "nb"), EDITED_UNITS, "applied at boot");
    assert_eq!(noted_units(&e, "nb", note), [("make".to_string(), 1)]);
    stop(e);
    let e = engine_on(&db, fast(&rig));
    assert_eq!(
        noted_units(&e, "nb", note),
        [("make".to_string(), 1)],
        "once, after a second boot"
    );
}

/// Round 9 sweep: approving the held plan as-is records the accepted rev only once its
/// `gate.decided` lands — while it is held back the rev is not accepted and nothing dispatches.
#[test]
fn an_approve_accepts_the_rev_only_after_its_gate_decided_lands() {
    let rig = rig("r9appr");
    let e = engine(&rig, holding(&rig));
    at_the_plan_gate(&rig, &e, "r9a");
    rig.refuse(&[tev::GATE_DECIDED]);
    let reply = answer_async(&e, "r9a", approve(None));
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(plan_revs(&e, "r9a"), (1, 0), "not accepted before the ack");
    assert_eq!(e.runner.0.load(AtomicOrdering::SeqCst), 0);
    rig.allow();
    reply
        .recv_timeout(Duration::from_secs(90))
        .expect("the reply settles")
        .expect("approved");
    wait_for("plan.accepted", || {
        rig.types("r9a").contains(&tev::PLAN_ACCEPTED.to_string())
    });
    assert_eq!(plan_revs(&e, "r9a"), (1, 1));
    assert_eq!(unit_ids(&e, "r9a"), HELD_UNITS);
}

/// Round 9 sweep: a REFUSED edit re-opens its gate only once the first gate's `gate.decided`
/// lands — while it is held back no refusal fact and no second gate exist; then `gate.decided`,
/// `plan.proposed`, `path.scored`, `plan.refused`, `gate.opened`, in that order.
#[test]
fn a_refused_edit_reopens_only_after_its_gate_decided_lands() {
    let rig = rig("r9refd");
    let e = engine(&rig, holding(&rig));
    at_the_plan_gate(&rig, &e, "r9r");
    rig.refuse(&[tev::GATE_DECIDED]);
    let refused = HumanDecision::EditPlan {
        plan: steps(serde_json::json!({
            "steps": [{"catalog": "build", "id": "build"}],
            "override": {"remove": ["review"], "reason": "trust me"}
        })),
        note: None,
    };
    let reply = answer_async(&e, "r9r", refused);
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        rig.types("r9r"),
        launch_facts(),
        "nothing ahead of gate.decided"
    );
    assert!(
        open_gate_kinds(&e.db, "r9r").is_empty(),
        "no second gate before the ack"
    );
    rig.allow();
    let status = reply
        .recv_timeout(Duration::from_secs(90))
        .expect("the reply settles")
        .expect("refused, re-opened");
    assert_eq!(status, SessionStatus::AwaitingHuman);
    wait_for("the second gate.opened", || {
        count(&rig.types("r9r"), tev::GATE_OPENED) == 2
    });
    let mut want = launch_facts();
    want.extend(
        [
            tev::GATE_DECIDED,
            tev::PLAN_PROPOSED,
            tev::PATH_SCORED,
            tev::PLAN_REFUSED,
            tev::GATE_OPENED,
        ]
        .map(str::to_string),
    );
    assert_eq!(rig.types("r9r"), want);
    assert_eq!(
        open_gate_kinds(&e.db, "r9r"),
        vec![crate::plan_gate::GATE_KIND.to_string()]
    );
    assert_eq!(plan_revs(&e, "r9r"), (1, 0));
    assert_eq!(unit_ids(&e, "r9r"), HELD_UNITS);
}

// ── T3 round 10 (independent review of #622 @ 55b18f8) ───────────────────────────────────────────

fn try_launch_plan(
    e: &Engine,
    run: &str,
    clis: Vec<AgenticCli>,
    body: serde_json::Value,
    human_confirm: HumanConfirm,
    deliver_step: Option<crate::PlanStep>,
) -> anyhow::Result<String> {
    let _floor = floor_read_lock();
    let launched = e.core.launch_run(LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "add SSO login".into(),
        clis,
        entity_mode: crate::EntityMode::Shared,
        session_id: run.into(),
        human_confirm,
        auto_deliver: false,
        repo_ref: None,
        workflow: None,
        extra_write_roots: Vec::new(),
        extra_read_roots: Vec::new(),
        optional_read_roots: Vec::new(),
        project_graph: None,
        plan: Some(steps(body)),
        deliver_step,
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
    });
    // (core#1916) Planning runs after launch_run returns; the ping waits for it under the lock.
    if launched.is_ok() {
        e.core.ping();
    }
    launched
}

fn runs(e: &Engine) -> usize {
    e.runner.0.load(AtomicOrdering::SeqCst)
}

fn plan_gate_kind() -> Vec<String> {
    vec![crate::plan_gate::GATE_KIND.to_string()]
}

/// HIGH 1: an auto-mode plan whose only step is a `review` authored `executes_code: true` is a
/// creator plan — so (X1) its PA scopes it first: the read-only `pa-scope` step is the only unit
/// that runs; its answer declares nothing, so the plan fails closed at 100, is high risk and
/// pauses `plan_approval` before `check` runs (the unit is unguarded, so it would write the tree
/// unapproved).
#[test]
fn an_auto_plan_whose_review_step_executes_code_pauses_for_approval() {
    let rig = rig("r10cr");
    let e = engine(&rig, fast(&rig));
    try_launch_plan(
        &e,
        "r10c",
        // The high-risk floor adds a build before this code-writing review. Its later
        // security review needs a seat distinct from both authors.
        vec![cli("a"), cli("b"), cli("c")],
        serde_json::json!({"steps": [{"catalog": "review", "id": "check", "executes_code": true}]}),
        HumanConfirm::None,
        None,
    )
    .expect("launch");
    wait_for("the plan_approval gate", || {
        open_gate_kinds(&e.db, "r10c") == plan_gate_kind()
    });
    assert_eq!(runs(&e), 1, "only the PA's scope step ran");
    assert_eq!(unit_ids(&e, "r10c")[0], crate::plan_gate::SCOPE_STEP_ID);
}

/// Below the independent-review floor the same plan cannot start either writing step.
/// This launch has no stand-in consent or reduced assurance.
#[test]
fn a_writing_review_with_no_independent_seat_stops_after_scope() {
    let rig = rig("r10ns");
    let e = engine(&rig, fast(&rig));
    let run = "r10n";
    try_launch_plan(
        &e,
        run,
        vec![cli("a"), cli("b")],
        serde_json::json!({"steps": [{"catalog": "review", "id": "check", "executes_code": true}]}),
        HumanConfirm::None,
        None,
    )
    .expect("launch");
    wait_status(&e, run, SessionStatus::Failed);
    assert_eq!(runs(&e), 1, "only the PA's scope step ran");
    assert_eq!(unit_ids(&e, run)[0], crate::plan_gate::SCOPE_STEP_ID);
    assert!(open_gate_kinds(&e.db, run).is_empty());
    let events = drain_events(&e);
    assert!(events.iter().any(|event| matches!(
        event,
        CoreEvent::Error { session: Some(id), message }
            if id == run && message.contains("no eligible seat")
    )));
}

/// Routing: a run holding a plan whose gate row is already answered (the row answered, nothing
/// else) → the next answer is still the PLAN gate's: the gate is re-opened and answered through
/// the plan arm — `gate.decided`, the accepted rev, then
/// `plan.accepted` before the cursor unit dispatches. Never the generic arm running unit 1 with
/// no accepted rev.
#[test]
fn a_held_plan_whose_row_is_already_answered_is_answered_through_the_plan_arm() {
    let rig = rig("r10ans");
    let e = engine(&rig, fast(&rig));
    at_the_plan_gate(&rig, &e, "r10a");
    let db = e.db.clone();
    stop(e);
    let mut store = wicked_apps_core::open_store_any(Some(&db)).expect("store opens");
    crate::interaction::resolve_open_for_session(
        &mut store,
        "r10a",
        crate::interaction::InteractionStatus::Answered,
        Some(r#"{"approve":true,"action":"approve","amend":null}"#.to_string()),
        crate::interaction::now_millis(),
    )
    .unwrap();
    // The test's own connection closes synchronously on drop; the engine's was waited for above.
    drop(store);
    let e = engine_on(&db, fast(&rig));
    let _ = e.core.confirm_gate("r10a", approve(None));
    wait_for("plan.accepted", || {
        rig.types("r10a").contains(&tev::PLAN_ACCEPTED.to_string())
    });
    wait_for("the first dispatch", || runs(&e) >= 1);
    assert_eq!(plan_revs(&e, "r10a"), (1, 1));
    let types = rig.types("r10a");
    let decided = types
        .iter()
        .position(|t| t == tev::GATE_DECIDED)
        .expect("gate.decided");
    let accepted = types.iter().position(|t| t == tev::PLAN_ACCEPTED).unwrap();
    assert!(decided < accepted, "{types:?}");
}

/// The dispatch guard: a reassign while the run is Executing with its plan still held (its
/// `path.started` in flight) dispatches nothing — refused, and the run is not failed.
#[test]
fn a_reassign_while_the_plan_is_held_dispatches_nothing() {
    let rig = rig("r10rs");
    rig.refuse(&[tev::PATH_STARTED]);
    let e = engine(&rig, holding(&rig));
    try_launch_plan(
        &e,
        "r10r",
        vec![cli("a"), cli("b")],
        serde_json::json!({"steps": [{"catalog": "build", "id": "build"}], "touch": ["src/sso.rs"]}),
        HumanConfirm::None,
        None,
    )
    .expect("launch");
    wait_for("path.started in flight", || {
        e.core
            .run_team("r10r")
            .ok()
            .flatten()
            .and_then(|v| v.pending)
            .as_deref()
            == Some(tev::PATH_STARTED)
    });
    assert_eq!(status(&e, "r10r"), Some(SessionStatus::Executing));
    assert!(e.core.reassign_unit("r10r", 1, Some("b".into())).is_err());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(runs(&e), 0);
    assert_eq!(status(&e, "r10r"), Some(SessionStatus::Executing));
}

/// MEDIUM 5: a manual plan whose released unit IS the deliver unit still stops at the deliver
/// gate (`auto_deliver: false`) — the plan approval never answers the push. The plan authors the
/// step: a launch's own deliver step rides only a plan that may change the tree (crew#1059).
#[test]
fn a_released_deliver_unit_still_stops_at_its_deliver_gate() {
    let rig = rig("r10dl");
    let e = engine(&rig, fast(&rig));
    try_launch_plan(
        &e,
        "r10d",
        vec![cli("a"), cli("b")],
        serde_json::json!({"steps": [{
            "catalog": "deliver", "id": "deliver", "instructions": "push and open the PR",
            "executor": {"type": "tool", "cmd": ["true"]}
        }]}),
        HumanConfirm::All,
        None,
    )
    .expect("launch");
    wait_for("the plan_approval gate", || {
        open_gate_kinds(&e.db, "r10d") == plan_gate_kind()
    });
    assert_eq!(unit_ids(&e, "r10d"), ["deliver"]);
    e.core.confirm_gate("r10d", approve(None)).unwrap();
    wait_for("the deliver gate", || {
        open_gate_kinds(&e.db, "r10d") == vec!["deliver".to_string()]
    });
    assert_eq!(status(&e, "r10d"), Some(SessionStatus::AwaitingHuman));
}

// ── DES-ASK-TEAM-CHAT-001 §4.1 (ASK-K1a): the PA pick, pure ──────────────────────────────────────

fn pick_spec(clis: Vec<AgenticCli>, primary: Option<&str>) -> LaunchSpec {
    LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "pick".into(),
        clis,
        entity_mode: crate::EntityMode::Shared,
        session_id: "rpick".into(),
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
        primary: primary.map(str::to_string),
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

fn keys(spec: &LaunchSpec) -> Vec<&str> {
    spec.clis.iter().map(|c| c.key.as_str()).collect()
}

/// A chosen seat goes first; the others keep their order; the pick says `chosen`.
#[test]
fn a_chosen_primary_is_rotated_first_and_recorded_chosen() {
    let mut spec = pick_spec(vec![cli("a"), cli("b"), cli("c")], Some("c"));
    let pick = super::pick_primary(&mut spec, true, &[])
        .unwrap()
        .expect("a pick");
    assert_eq!(
        (pick.cli.as_str(), pick.selection.as_str(), pick.pick_seq),
        ("c", "chosen", 0)
    );
    assert_eq!(keys(&spec), ["c", "a", "b"]);
    // A legacy run honours a choice too (the roster order is what it runs on).
    let mut legacy = pick_spec(vec![cli("a"), cli("b")], Some("b"));
    let pick = super::pick_primary(&mut legacy, false, &[])
        .unwrap()
        .expect("a pick");
    assert_eq!(pick.selection, "chosen");
    assert_eq!(keys(&legacy), ["b", "a"]);
}

/// A key that is not on the roster refuses the launch — never a silent first-seat fall-back.
#[test]
fn a_primary_not_on_the_roster_refuses_the_launch() {
    let mut spec = pick_spec(vec![cli("a"), cli("b")], Some("zed"));
    let err = super::pick_primary(&mut spec, true, &[]).unwrap_err();
    assert_eq!(
        err.to_string(),
        "primary seat `zed` is not on the roster [a, b]"
    );
    assert_eq!(keys(&spec), ["a", "b"], "nothing moved");
}

/// core#572: the PA does work — a ballot-only seat is refused as a chosen primary and never drawn.
#[test]
fn a_ballot_only_seat_is_never_the_primary() {
    let mut voter = cli("v");
    voter.seat_eligible_for_work = false;
    let mut spec = pick_spec(vec![cli("a"), voter.clone()], Some("v"));
    let err = super::pick_primary(&mut spec, true, &[]).unwrap_err();
    assert!(err.to_string().contains("ballot-only"), "{err}");
    for _ in 0..8 {
        let mut spec = pick_spec(vec![voter.clone(), cli("a")], None);
        let pick = super::pick_primary(&mut spec, true, &[])
            .unwrap()
            .expect("a pick");
        assert_eq!(pick.cli, "a", "only the work-eligible seat is drawn");
    }
}

/// A legacy run with no choice is untouched: no pick, the roster as the launcher gave it.
#[test]
fn a_legacy_run_without_a_choice_keeps_its_roster_and_records_no_pick() {
    let mut spec = pick_spec(vec![cli("b"), cli("a")], None);
    assert!(super::pick_primary(&mut spec, false, &[])
        .unwrap()
        .is_none());
    assert_eq!(keys(&spec), ["b", "a"]);
}

/// A team run with no choice draws at random over the roster: over many runs every seat is drawn,
/// the draw is first on the roster, the pick says `random`, and an unusable seat is never drawn
/// while a usable one exists.
#[test]
fn a_team_run_without_a_choice_draws_every_seat_at_random_and_rotates_it_first() {
    let mut seen = std::collections::BTreeSet::new();
    for i in 0..300 {
        let mut spec = pick_spec(vec![cli("a"), cli("b"), cli("c")], None);
        spec.session_id = format!("r{i}");
        let pick = super::pick_primary(&mut spec, true, &[])
            .unwrap()
            .expect("a pick");
        assert_eq!(pick.selection, "random");
        assert_eq!(pick.pick_seq, 0);
        assert_eq!(keys(&spec)[0], pick.cli, "the pick is first");
        let rest: Vec<&str> = keys(&spec)[1..].to_vec();
        let want: Vec<&str> = ["a", "b", "c"]
            .into_iter()
            .filter(|k| *k != pick.cli)
            .collect();
        assert_eq!(rest, want, "the others keep their order");
        seen.insert(pick.cli.clone());
    }
    assert_eq!(
        seen.len(),
        3,
        "300 draws over three seats draw each at least once: {seen:?}"
    );
    let mut unusable = cli("a");
    unusable.health = Some(wicked_council::types::SeatHealth::unusable("signed out"));
    for i in 0..50 {
        let mut spec = pick_spec(vec![unusable.clone(), cli("b")], None);
        spec.session_id = format!("u{i}");
        let pick = super::pick_primary(&mut spec, true, &[])
            .unwrap()
            .expect("a pick");
        assert_eq!(
            pick.cli, "b",
            "an unusable seat is never the draw while a usable one exists"
        );
    }
}

/// `WICKED_TEAM_PICK_SEED` makes the draw a pure function of the seed and the run id (tests
/// only); the function is exercised directly so no test here touches the process environment.
#[test]
fn the_seeded_draw_is_a_pure_function_of_seed_and_run() {
    let a = super::seeded_index(3, "r1", "s1");
    assert_eq!(a, super::seeded_index(3, "r1", "s1"));
    assert!(a < 3);
    let differs = (0..50).any(|i| super::seeded_index(3, &format!("r{i}"), "s1") != a);
    assert!(differs, "the run id moves the draw");
}

#[test]
fn lead_selection_obeys_the_governed_bench_even_when_the_seat_can_vote() {
    let roster = vec![cli("opencode"), cli("claude"), cli("agy")];
    let bench = crate::distribute::host_floor_benched_with(&roster, true, |c| {
        (c.key == "opencode").then(|| crate::distribute::HOST_FLOOR_BENCH.to_string())
    });
    assert!(bench[0].governed_only);
    let mut spec = pick_spec(roster.clone(), None);
    let pick = super::pick_primary(&mut spec, true, &bench)
        .unwrap()
        .unwrap();
    assert_eq!(pick.cli, "claude");
    assert_eq!(pick.selection, "random");
    assert_eq!(keys(&spec), ["claude", "opencode", "agy"]);
    let mut chosen = pick_spec(roster, Some("opencode"));
    let err = super::pick_primary(&mut chosen, true, &bench).unwrap_err();
    assert!(err.to_string().contains("unavailable"));
    assert_eq!(keys(&chosen), ["opencode", "claude", "agy"]);
    let mut blocked = pick_spec(vec![cli("opencode")], None);
    assert!(super::pick_primary(&mut blocked, true, &bench)
        .unwrap()
        .is_none());
}

#[test]
fn a_helper_cannot_lead_when_the_first_other_worker_is_benched() {
    let mut spec = pick_spec(vec![cli("a"), cli("b"), cli("c")], None);
    spec.helper_gate_seats = vec!["b".into()];
    let bench = crate::distribute::host_floor_benched_with(&spec.clis, true, |c| {
        (c.key == "a").then(|| "blocked".to_string())
    });
    let pick = super::pick_primary(&mut spec, true, &bench)
        .unwrap()
        .unwrap();
    assert_eq!(pick.cli, "c");
    assert_eq!(keys(&spec), ["c", "a", "b"]);
    spec.clis.remove(0);
    assert!(super::pick_primary(&mut spec, true, &bench).is_err());
}
