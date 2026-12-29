//! A silent seat is out for the rest of its run, with the reason visible, until a person brings it
//! back. Before this the engine never learned that a seat was silent: the launcher moved the unit
//! with an ordinary reassign, and the next step went to the same silent seat.
//!
//! The real engine runs (`Core::launch_run` → plan → distribute → dispatch) with a scripted runner
//! that holds the calls a test names, like a worker that says nothing.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use wicked_core::{
    Core, EntityMode, HumanConfirm, HumanDecision, LaunchSpec, SessionStatus, SilentWorker,
    StepInput, StepOutput, StepRunner, StepStatus,
};
use wicked_council::types::{Category, Confidence, Dispatcher, InputMode, Vote};
use wicked_council::{AgenticCli, CouncilTask};

#[ctor::ctor(unsafe)]
fn arm_hermetic_emit_spool() {
    wicked_apps_core::emit::hermetic_test_spool();
}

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

struct NoBallots;
impl Dispatcher for NoBallots {
    fn dispatch(&self, _c: &AgenticCli, _: &CouncilTask) -> Option<Vote> {
        None
    }
}

/// Three builds in a row: all planned on the first seat.
const BUILDS: &str = r#"{"id":"silent-builds","phases":[
  {"id":"one","kind":"build","gate":"auto"},
  {"id":"two","kind":"build","gate":"auto","depends_on":["one"]},
  {"id":"three","kind":"build","gate":"auto","depends_on":["two"]}]}"#;
/// Three steps that only explore.
const EXPLORE: &str = r#"{"id":"silent-explore","phases":[
  {"id":"one","kind":"recon","gate":"auto"},
  {"id":"two","kind":"recon","gate":"auto","depends_on":["one"]},
  {"id":"three","kind":"recon","gate":"auto","depends_on":["two"]}]}"#;
/// Three writing steps, marked as such the way the built-in jobs mark them, and their review.
const CHAIN: &str = r#"{"id":"silent-chain","phases":[
  {"id":"one","kind":"build","role":"creator","gate":"auto"},
  {"id":"two","kind":"build","role":"creator","gate":"auto","depends_on":["one"]},
  {"id":"three","kind":"build","role":"creator","gate":"auto","depends_on":["two"]},
  {"id":"review","kind":"review","gate":"auto","depends_on":["three"]}]}"#;
/// A build and its review, which a distinct seat must do.
const REVIEWED: &str = r#"{"id":"silent-reviewed","phases":[
  {"id":"build","kind":"build","gate":"auto"},
  {"id":"review","kind":"review","gate":"auto","depends_on":["build"]}]}"#;

fn spec(run: &str, workflow: &str, seats: &[&str]) -> LaunchSpec {
    LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "Do the steps.".into(),
        clis: seats.iter().map(|s| cli(s)).collect(),
        entity_mode: EntityMode::Shared,
        session_id: run.into(),
        human_confirm: HumanConfirm::Before(99),
        auto_deliver: false,
        repo_ref: None,
        workflow: Some(workflow.into()),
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

/// One call to a seat: (unit index, attempt, seat).
type Call = (usize, u32, String);

#[derive(Default)]
struct Calls {
    to_hold: HashSet<Call>,
    all: Vec<Call>,
    released: HashSet<usize>,
    returned: HashSet<usize>,
}

/// Every seat answers, except the calls a test holds: those say nothing until released.
#[derive(Default)]
struct Seats {
    st: Mutex<Calls>,
    cv: Condvar,
}

impl Seats {
    fn silent(&self, unit_ix: usize, attempt: u32, seat: &str) {
        let call = (unit_ix, attempt, seat.to_string());
        self.st.lock().unwrap().to_hold.insert(call);
    }
    fn wait<T>(&self, what: &str, probe: impl Fn(&Calls) -> Option<T>) -> T {
        let end = Instant::now() + Duration::from_secs(20);
        let mut st = self.st.lock().unwrap();
        loop {
            if let Some(v) = probe(&st) {
                return v;
            }
            let left = end
                .checked_duration_since(Instant::now())
                .unwrap_or_else(|| panic!("never saw {what}; calls: {:?}", st.all));
            st = self.cv.wait_timeout(st, left).unwrap().0;
        }
    }
    fn called(&self, unit_ix: usize, attempt: u32, seat: &str) -> usize {
        let call = (unit_ix, attempt, seat.to_string());
        self.wait(&format!("{call:?}"), |s| {
            s.all.iter().position(|c| *c == call)
        })
    }
    /// The held call answers after all (late), and its worker thread has posted it.
    fn answer(&self, id: usize) {
        self.st.lock().unwrap().released.insert(id);
        self.cv.notify_all();
        self.wait("the late answer", |s| {
            s.returned.contains(&id).then_some(())
        });
        std::thread::sleep(Duration::from_millis(500));
    }
    fn seats_of(&self, unit_ix: usize) -> Vec<String> {
        let st = self.st.lock().unwrap();
        let of = st.all.iter().filter(|c| c.0 == unit_ix);
        of.map(|c| c.2.clone()).collect()
    }
}

impl StepRunner for Seats {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        let seat = i.unit.assigned_cli.clone().unwrap_or_default();
        let call = (i.unit_ix, i.attempt, seat);
        let mut st = self.st.lock().unwrap();
        let id = st.all.len();
        st.all.push(call.clone());
        self.cv.notify_all();
        if st.to_hold.contains(&call) {
            let end = Instant::now() + Duration::from_secs(40);
            while !st.released.contains(&id) && Instant::now() < end {
                st = self
                    .cv
                    .wait_timeout(st, Duration::from_millis(100))
                    .unwrap()
                    .0;
            }
        }
        st.returned.insert(id);
        self.cv.notify_all();
        drop(st);
        StepOutput {
            run_id: i.run_id.clone(),
            unit_ix: i.unit_ix,
            attempt: i.attempt,
            output: format!("Unit {} by {}.\nVERDICT: PASS", i.unit_ix, call.2),
            status: StepStatus::Ok,
            usage: None,
            files: vec![],
            tools: Vec::new(),
            governed: false,
        }
    }
}

static N: AtomicU64 = AtomicU64::new(0);
fn db(tag: &str) -> String {
    let n = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("wc-silent-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("estate.db").to_string_lossy().into_owned()
}
fn engine(db: &str, seats: &Arc<Seats>) -> Core {
    let core = Core::spawn_with_engine(db.to_string(), Arc::new(NoBallots), seats.clone());
    for def in [BUILDS, EXPLORE, CHAIN, REVIEWED] {
        core.register_workflow(def).expect("register");
    }
    core
}

fn session(core: &Core, run: &str) -> wicked_core::AgentSession {
    core.session_detail(run).unwrap().expect("the run").session
}
fn wait_status(core: &Core, run: &str, want: SessionStatus) {
    let end = Instant::now() + Duration::from_secs(20);
    while session(core, run).status != want {
        assert!(
            Instant::now() < end,
            "run {run} is {:?}, wanted {want:?}: {:#?}",
            session(core, run).status,
            core.run_events(run)
                .unwrap()
                .iter()
                .rev()
                .take(4)
                .collect::<Vec<_>>()
        );
        std::thread::sleep(Duration::from_millis(30));
    }
}
fn frames(core: &Core, run: &str, ty: &str) -> Vec<Value> {
    let all = core.run_events(run).unwrap();
    all.into_iter().filter(|r| r["type"] == ty).collect()
}
/// The bench as `(seat, reason, source)`.
fn out(core: &Core, run: &str) -> Vec<(String, String, String)> {
    let s = session(core, run);
    let b = s.benched_seats.into_iter();
    b.map(|b| (b.cli, b.reason, b.source)).collect()
}
fn worker(seat: &str, attempt: u32) -> SilentWorker {
    SilentWorker {
        seat: seat.into(),
        attempt,
        silent_ms: 9 * 60_000 + 5,
    }
}
fn silence(seat: &str) -> (String, String, String) {
    let reason = "silent (no output for 9 min)".to_string();
    (seat.into(), reason, "silence".into())
}

#[test]
fn a_silent_seat_is_out_for_the_run_and_the_next_steps_go_elsewhere() {
    let (seats, run) = (Arc::new(Seats::default()), "silent-out");
    let core = engine(&db("out"), &seats);
    seats.silent(0, 0, "claude");
    core.launch_run(spec(run, "silent-builds", &["claude", "codex", "copilot"]))
        .unwrap();
    let old = seats.called(0, 0, "claude");
    core.reassign_silent_unit(run, 1, worker("claude", 0))
        .unwrap();
    wait_status(&core, run, SessionStatus::Completed);
    assert_eq!(seats.seats_of(0), ["claude", "codex"]);
    for next in [1, 2] {
        let on = seats.seats_of(next);
        assert!(
            on.len() == 1 && on[0] != "claude",
            "step {next} went to {on:?}"
        );
    }
    let lead = session(&core, run).team.and_then(|t| t.primary);
    assert!(
        lead.is_none(),
        "a run without a team gets no lead: {lead:?}"
    );
    assert_eq!(out(&core, run), [silence("claude")]);
    let benched = frames(&core, run, "seatBenched");
    assert_eq!(benched.len(), 1, "said once: {benched:?}");
    assert_eq!(benched[0]["cli"], "claude");
    assert_eq!(benched[0]["reason"], "silent (no output for 9 min)");
    assert_eq!(benched[0]["source"], "silence");
    let moved = &frames(&core, run, "unitReassigned")[0];
    assert_eq!(
        (&moved["previousCli"], &moved["newCli"]),
        (&"claude".into(), &"codex".into())
    );
    assert_eq!(
        moved["supersededAttempt"], 0,
        "the silent worker is named as superseded"
    );
    // Its late answer changes nothing.
    let before = core.session_detail(run).unwrap().unwrap().units;
    seats.answer(old);
    let after = core.session_detail(run).unwrap().unwrap().units;
    assert_eq!(format!("{before:?}"), format!("{after:?}"));
    // Its share stays on record: it had the step, so it is still one of its authors.
    assert_eq!(after[0].authored_by, ["claude", "codex"]);
}

/// The same with steps that only explore: the other agent goes on, and the run ends well.
#[test]
fn with_two_agents_the_other_one_explores_on() {
    let (seats, run) = (Arc::new(Seats::default()), "silent-explore");
    let core = engine(&db("explore"), &seats);
    seats.silent(0, 0, "claude");
    core.launch_run(spec(run, "silent-explore", &["claude", "codex"]))
        .unwrap();
    seats.called(0, 0, "claude");
    core.reassign_silent_unit(run, 1, worker("claude", 0))
        .unwrap();
    wait_status(&core, run, SessionStatus::Completed);
    assert_eq!(seats.seats_of(1), ["codex"]);
    assert_eq!(seats.seats_of(2), ["codex"]);
    assert_eq!(out(&core, run), [silence("claude")]);
}

/// Two agents, one silent: the other one writes on. Only the review of its own work is not its.
#[test]
fn with_two_agents_the_other_one_writes_on_and_both_count_as_authors() {
    let (seats, run) = (Arc::new(Seats::default()), "silent-two");
    let core = engine(&db("two"), &seats);
    seats.silent(0, 0, "claude");
    core.launch_run(spec(run, "silent-chain", &["claude", "codex"]))
        .unwrap();
    seats.called(0, 0, "claude");
    core.reassign_silent_unit(run, 1, worker("claude", 0))
        .unwrap();
    wait_status(&core, run, SessionStatus::AwaitingHuman);
    assert_eq!(seats.seats_of(1), ["codex"], "it goes on writing");
    assert_eq!(seats.seats_of(2), ["codex"]);
    // The review was planned on codex before it wrote. Its PASS on its own work opens nothing.
    let units = core.session_detail(run).unwrap().unwrap().units;
    assert_eq!(units[0].authored_by, ["claude", "codex"]);
    let gate = frames(&core, run, "gateEscalated");
    assert_eq!(gate.len(), 1);
    assert_eq!(gate[0]["ord"], 4);
    assert_eq!(gate[0]["denialSource"], "same_seat_evaluator");
    assert!(frames(&core, run, "sessionCompleted").is_empty());
    // Brought back, the silent writer still may not review: it had a share in the work.
    core.return_seat(run, "claude", "person-1").unwrap();
    let e = core.reassign_unit(run, 4, Some("claude".into()));
    assert!(e.is_err(), "an author of the work stays an author");
}

#[test]
fn a_persons_reassign_takes_no_seat_out() {
    let (seats, run) = (Arc::new(Seats::default()), "silent-person");
    let core = engine(&db("person"), &seats);
    seats.silent(0, 0, "claude");
    core.launch_run(spec(run, "silent-builds", &["claude", "codex"]))
        .unwrap();
    seats.called(0, 0, "claude");
    core.reassign_unit(run, 1, Some("codex".into())).unwrap();
    wait_status(&core, run, SessionStatus::Completed);
    assert!(out(&core, run).is_empty());
    assert_eq!(
        seats.seats_of(1),
        ["claude"],
        "the plan's own seat, as before"
    );
}

/// The watchdog's call is a compare-and-set: it names the seat and the attempt it saw.
#[test]
fn a_late_call_never_takes_out_the_new_worker() {
    let (seats, run) = (Arc::new(Seats::default()), "silent-late");
    let core = engine(&db("late"), &seats);
    seats.silent(0, 0, "claude");
    seats.silent(0, 1, "claude");
    seats.silent(0, 2, "codex");
    core.launch_run(spec(run, "silent-builds", &["claude", "codex"]))
        .unwrap();
    seats.called(0, 0, "claude");
    let refused = |ord: u32, w: SilentWorker, why: &str| {
        let was = format!("{:?}", core.session_detail(run).unwrap());
        let e = core
            .reassign_silent_unit(run, ord, w)
            .unwrap_err()
            .to_string();
        assert!(e.contains(why) && e.contains("nothing was changed"), "{e}");
        assert_eq!(was, format!("{:?}", core.session_detail(run).unwrap()));
    };
    refused(2, worker("claude", 0), "no longer the current one");
    refused(1, worker("codex", 0), "now on 'claude', attempt 0");
    // The same seat again after a retry: another worker.
    core.reassign_unit(run, 1, Some("claude".into())).unwrap();
    seats.called(0, 1, "claude");
    refused(1, worker("claude", 0), "attempt 1");
    // Another seat, moved by a person.
    core.reassign_unit(run, 1, Some("codex".into())).unwrap();
    let last = seats.called(0, 2, "codex");
    refused(1, worker("claude", 0), "now on 'codex'");
    refused(1, worker("claude", 2), "now on 'codex'");
    refused(1, worker("codex", 1), "attempt 2");
    seats.answer(last);
    wait_status(&core, run, SessionStatus::Completed);
    let ended = core.reassign_silent_unit(run, 1, worker("codex", 2));
    assert!(ended.unwrap_err().to_string().contains("not executing"));
    assert!(out(&core, run).is_empty() && frames(&core, run, "seatBenched").is_empty());
}

#[test]
fn with_only_the_writer_left_the_run_pauses_and_does_not_end() {
    let (seats, run) = (Arc::new(Seats::default()), "silent-last");
    let core = engine(&db("last"), &seats);
    seats.silent(1, 0, "codex");
    core.launch_run(spec(run, "silent-reviewed", &["claude", "codex"]))
        .unwrap();
    seats.called(1, 0, "codex");
    core.reassign_silent_unit(run, 2, worker("codex", 0))
        .unwrap();
    wait_status(&core, run, SessionStatus::AwaitingHuman);
    let gate = &frames(&core, run, "gateEscalated")[0];
    assert_eq!(
        gate["condition"], "dead_seat",
        "the one existing pause for that"
    );
    let asked = frames(&core, run, "awaitingHuman");
    let prompt = asked.last().unwrap()["prompt"].as_str().unwrap();
    assert!(prompt.contains("silent (no output for 9 min)"), "{prompt}");
    assert_eq!(
        seats.seats_of(1),
        ["codex"],
        "never handed to the writer, nor again to it"
    );
    assert!(frames(&core, run, "sessionFailed").is_empty());
    // A person brings it back and approves: the review runs there, and the run ends well.
    assert_eq!(core.return_seat(run, "codex", "person-1").unwrap(), None);
    assert_eq!(
        session(&core, run).status,
        SessionStatus::AwaitingHuman,
        "not an answer to the gate"
    );
    let approve = HumanDecision::Approve {
        amend: None,
        amend_scope: Default::default(),
    };
    core.confirm_gate(run, approve).unwrap();
    wait_status(&core, run, SessionStatus::Completed);
    assert_eq!(seats.seats_of(1), ["codex", "codex"]);
    assert!(out(&core, run).is_empty());
}

#[test]
fn a_person_brings_the_seat_back_and_later_steps_may_go_to_it() {
    let (seats, run) = (Arc::new(Seats::default()), "silent-back");
    let core = engine(&db("back"), &seats);
    seats.silent(0, 0, "claude");
    seats.silent(0, 1, "codex");
    core.launch_run(spec(run, "silent-builds", &["claude", "codex"]))
        .unwrap();
    seats.called(0, 0, "claude");
    core.reassign_silent_unit(run, 1, worker("claude", 0))
        .unwrap();
    let new = seats.called(0, 1, "codex");
    for (seat, by) in [
        ("codex", "person-1"),
        ("nobody", "person-1"),
        ("claude", " "),
    ] {
        assert!(core.return_seat(run, seat, by).is_err(), "{seat} by '{by}'");
    }
    assert_eq!(out(&core, run), [silence("claude")]);
    assert_eq!(core.return_seat(run, "claude", "person-1").unwrap(), None);
    let back = frames(&core, run, "seatBenchLifted");
    assert_eq!(back.len(), 1);
    assert_eq!(
        (&back[0]["cli"], &back[0]["by"]),
        (&"claude".into(), &"person-1".into())
    );
    assert!(
        core.return_seat(run, "claude", "person-1").is_err(),
        "only once"
    );
    seats.answer(new);
    wait_status(&core, run, SessionStatus::Completed);
    assert_eq!(
        seats.seats_of(0),
        ["claude", "codex"],
        "the running step stays where it is"
    );
    assert_eq!(
        seats.seats_of(1),
        ["claude"],
        "the later step is back on its planned seat"
    );
    let ended = core.return_seat(run, "claude", "person-1").unwrap_err();
    assert!(ended.to_string().contains("has ended"), "{ended}");
}

#[test]
fn a_silent_seat_stays_out_after_a_restart() {
    let (seats, run, db) = (Arc::new(Seats::default()), "silent-restart", db("restart"));
    let core = engine(&db, &seats);
    seats.silent(0, 0, "claude");
    seats.silent(0, 1, "codex");
    core.launch_run(spec(run, "silent-builds", &["claude", "codex", "copilot"]))
        .unwrap();
    let old = seats.called(0, 0, "claude");
    core.reassign_silent_unit(run, 1, worker("claude", 0))
        .unwrap();
    let new = seats.called(0, 1, "codex");
    drop(core);
    let next = Arc::new(Seats::default());
    let core = engine(&db, &next);
    // The run still reads Executing on the same seat and attempt, but no worker is out on it.
    let e = core
        .reassign_silent_unit(run, 1, worker("codex", 1))
        .unwrap_err();
    assert!(e.to_string().contains("already answered"), "{e}");
    assert_eq!(out(&core, run), [silence("claude")]);
    core.resume_run(run).unwrap();
    wait_status(&core, run, SessionStatus::Completed);
    let st = next.st.lock().unwrap();
    assert!(
        !st.all.is_empty() && st.all.iter().all(|c| c.2 != "claude"),
        "{:?}",
        st.all
    );
    drop(st);
    assert_eq!(out(&core, run), [silence("claude")]);
    seats.answer(old);
    seats.answer(new);
}
