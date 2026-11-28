//! core#2053: a worker superseded by a reassign says when it is gone.
//!
//! A reassign cancels the old worker and dispatches the replacement at once; the old worker can
//! still write to the worktree (and commit) until it notices. Its late result reaches the actor as
//! a stale `ApplyStepResult` and is dropped by one of three guards (the run is terminal, the
//! cursor moved on, or the attempt is older) with no frame. These tests pin the frame that closes
//! that window: `unitReassigned.supersededAttempt` names the superseded worker, and
//! `supersededWorkerExited {ord, attempt}` lands in the run log exactly once, when its result
//! arrives, whatever guard then drops it. A result that was never superseded, and a previous
//! life's worker after a relaunch, add no frame.
//!
//! The runner holds the calls a test names (keyed by unit index and attempt) and ignores cancel
//! tokens, like a worker slow to notice its reassign. Every assertion reads the run log
//! (`Core::run_events`), the record a reader such as crew has.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use wicked_core::{
    Core, EntityMode, HumanConfirm, LaunchSpec, SessionStatus, StepInput, StepOutput, StepRunner,
    StepStatus,
};
use wicked_council::types::{Category, Confidence, Dispatcher, InputMode, Vote};
use wicked_council::{AgenticCli, CouncilTask};

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A per-test store path (and with it a per-test `<store>.events` log).
fn unique_db(tag: &str) -> String {
    let seq = DB_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "wicked-core-superseded-{tag}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("estate.db").to_string_lossy().into_owned()
}

fn cli(key: &str) -> AgenticCli {
    AgenticCli {
        key: key.into(),
        display_name: key.into(),
        binary: "unused".into(),
        alt_binaries: Vec::new(),
        headless_invocation: "unused {PROMPT}".into(),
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
        health: None,
    }
}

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

/// Two build phases, so two units: the second depends on the first.
const TWO_UNITS: &str = r#"{"id":"superseded-2","phases":[
  {"id":"one","kind":"build","gate":"auto"},
  {"id":"two","kind":"build","gate":"auto","depends_on":["one"]}]}"#;

fn spec(session_id: &str, workflow: Option<&str>) -> LaunchSpec {
    LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: if workflow.is_some() {
            "Do step one. Do step two".into()
        } else {
            "Do step one.".into()
        },
        clis: vec![cli("a"), cli("b")],
        entity_mode: EntityMode::Shared,
        session_id: session_id.into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        workflow: workflow.map(str::to_string),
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
        stand_in: Default::default(),
        power: false,
        voice: None,
        deliverables: Vec::new(),
        qe_acceptance: Default::default(),
    }
}

/// A call's identity in the runner: (unit index, attempt).
type Key = (usize, u32);

#[derive(Default)]
struct GateState {
    /// Calls to hold when they start. Consumed by the first matching call, so a relaunched life's
    /// call with the same key runs straight through.
    to_hold: HashSet<Key>,
    held: HashSet<Key>,
    release: HashSet<Key>,
    returned: Vec<Key>,
    calls: Vec<Key>,
}

/// Answers every call `Ok`, holding the ones the test named until it releases them. Cancel tokens
/// are ignored: a held call returns only when released, like a worker slow to notice its reassign.
/// With `fail_first`, the first call fails with a transient seat error (the failover shape of
/// `tests/seat_failover.rs`).
#[derive(Default)]
struct HoldRunner {
    st: Mutex<GateState>,
    cv: Condvar,
    fail_first: bool,
}

impl HoldRunner {
    fn hold(&self, key: Key) {
        self.st.lock().unwrap().to_hold.insert(key);
    }

    fn release(&self, key: Key) {
        self.st.lock().unwrap().release.insert(key);
        self.cv.notify_all();
    }

    fn wait(&self, what: &str, pred: impl Fn(&GateState) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut st = self.st.lock().unwrap();
        while !pred(&st) {
            let left = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or_else(|| panic!("timed out waiting for {what}"));
            st = self.cv.wait_timeout(st, left).unwrap().0;
        }
    }

    fn wait_held(&self, key: Key) {
        self.wait(&format!("call {key:?} to be held"), |s| {
            s.held.contains(&key)
        });
    }

    fn wait_returned(&self, key: Key) {
        self.wait(&format!("call {key:?} to return"), |s| {
            s.returned.contains(&key)
        });
    }
}

impl StepRunner for HoldRunner {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        let key = (i.unit_ix, i.attempt);
        let first = {
            let mut st = self.st.lock().unwrap();
            st.calls.push(key);
            let first = st.calls.len() == 1;
            if st.to_hold.remove(&key) {
                st.held.insert(key);
                self.cv.notify_all();
                let deadline = Instant::now() + Duration::from_secs(30);
                while !st.release.contains(&key) && Instant::now() < deadline {
                    st = self
                        .cv
                        .wait_timeout(st, Duration::from_millis(200))
                        .unwrap()
                        .0;
                }
                st.release.remove(&key);
                st.held.remove(&key);
            }
            first
        };
        let failed = self.fail_first && first;
        let out = StepOutput {
            run_id: i.run_id.clone(),
            unit_ix: i.unit_ix,
            attempt: i.attempt,
            output: if failed {
                "(cli `x` exited 1) timeout waiting for response".into()
            } else {
                format!("ok unit {} attempt {}", i.unit_ix, i.attempt)
            },
            status: if failed {
                StepStatus::Failed
            } else {
                StepStatus::Ok
            },
            usage: None,
            files: vec![],
            tools: Vec::new(),
            governed: failed,
        };
        self.st.lock().unwrap().returned.push(key);
        self.cv.notify_all();
        out
    }
}

fn start(tag: &str, runner: &Arc<HoldRunner>) -> Core {
    let core = Core::spawn_with_engine(
        unique_db(tag),
        Arc::new(NumericDispatcher),
        runner.clone() as Arc<dyn StepRunner>,
    );
    core.register_workflow(TWO_UNITS)
        .expect("register the two-unit workflow");
    core
}

fn status(core: &Core, run: &str) -> Option<SessionStatus> {
    core.session_detail(run)
        .ok()
        .flatten()
        .map(|v| v.session.status)
}

fn wait_terminal(core: &Core, run: &str) -> SessionStatus {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(s) = status(core, run) {
            if matches!(
                s,
                SessionStatus::Completed | SessionStatus::Failed | SessionStatus::Cancelled
            ) {
                return s;
            }
        }
        assert!(
            Instant::now() < deadline,
            "run {run} never reached a terminal status (now {:?})",
            status(core, run)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn log(core: &Core, run: &str) -> Vec<Value> {
    core.run_events(run).expect("the run log reads")
}

fn of_type<'a>(records: &'a [Value], ty: &str) -> Vec<&'a Value> {
    records.iter().filter(|r| r["type"] == ty).collect()
}

fn seq(r: &Value) -> u64 {
    r["seq"]
        .as_u64()
        .expect("every logged record carries a seq")
}

/// Wait (bounded) for the run log to hold a record of `ty` matching `pred`; the log as read last.
fn wait_for_record(core: &Core, run: &str, ty: &str, pred: impl Fn(&Value) -> bool) -> Vec<Value> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let records = log(core, run);
        if records.iter().any(|r| r["type"] == ty && pred(r)) || Instant::now() >= deadline {
            return records;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The `ord` of the unit at the head of the run (its first dispatch).
fn first_ord(core: &Core, run: &str) -> u64 {
    let records = wait_for_record(core, run, "unitDispatched", |_| true);
    of_type(&records, "unitDispatched")
        .first()
        .and_then(|r| r["ord"].as_u64())
        .expect("the run dispatched its first unit")
}

/// After a held call returned, round-trip the actor so its result (posted when `run_unit`
/// returned) has been handled: the actor takes commands in order, so a reply to a command sent
/// after the result was posted means the result was folded or dropped.
fn settle_actor(core: &Core, run: &str, ord: u32) {
    std::thread::sleep(Duration::from_millis(300));
    let _ = core.reassign_unit(run, ord, Some("b".into()));
}

/// The `supersededWorkerExited` records for (ord, attempt).
fn exits(records: &[Value], ord: u64, attempt: u64) -> Vec<&Value> {
    of_type(records, "supersededWorkerExited")
        .into_iter()
        .filter(|r| r["ord"].as_u64() == Some(ord) && r["attempt"].as_u64() == Some(attempt))
        .collect()
}

/// Hold attempt 0 of the unit at `unit_ix`, reassign it to seat `b`, and return its `ord`.
fn reassign_held_unit(core: &Core, runner: &HoldRunner, run: &str, unit_ix: usize) -> u64 {
    runner.wait_held((unit_ix, 0));
    let records = wait_for_record(core, run, "unitDispatched", |r| {
        r["attempt"].as_u64() == Some(0)
    });
    let ord = of_type(&records, "unitDispatched")
        .into_iter()
        .rev()
        .find(|r| r["attempt"].as_u64() == Some(0))
        .and_then(|r| r["ord"].as_u64())
        .expect("the held unit was dispatched");
    core.reassign_unit(run, ord as u32, Some("b".into()))
        .expect("reassign the held unit");
    ord
}

fn assert_reassign_names_the_superseded_attempt(records: &[Value], ord: u64) {
    let reassigned = of_type(records, "unitReassigned");
    assert_eq!(reassigned.len(), 1, "one reassign: {reassigned:?}");
    assert_eq!(reassigned[0]["ord"].as_u64(), Some(ord));
    assert_eq!(
        reassigned[0]["supersededAttempt"].as_u64(),
        Some(0),
        "unitReassigned names the attempt it superseded: {}",
        reassigned[0]
    );
}

/// The terminal guard: the superseded worker returns after the run completed on its replacement.
#[test]
fn a_superseded_worker_that_returns_after_the_run_finished_has_an_exit_frame() {
    let run = "superseded-after-finish";
    let runner = Arc::new(HoldRunner::default());
    runner.hold((0, 0));
    let core = start(run, &runner);
    core.launch_run(spec(run, None)).expect("launch");

    let ord = reassign_held_unit(&core, &runner, run, 0);
    assert_eq!(
        wait_terminal(&core, run),
        SessionStatus::Completed,
        "the replacement completes the run while the superseded worker is still out"
    );

    runner.release((0, 0));
    runner.wait_returned((0, 0));
    let records = wait_for_record(&core, run, "supersededWorkerExited", |_| true);

    assert_reassign_names_the_superseded_attempt(&records, ord);
    let exited = exits(&records, ord, 0);
    assert_eq!(
        exited.len(),
        1,
        "the superseded worker's exit is one frame: {:?}",
        of_type(&records, "supersededWorkerExited")
    );
    let completed = of_type(&records, "sessionCompleted");
    let completed = completed.last().expect("the run completed");
    assert!(
        seq(exited[0]) > seq(completed),
        "the exit frame comes after the terminal frame it outlived"
    );
}

/// The `attempt < session.attempt` guard: the superseded worker returns while its replacement runs.
#[test]
fn a_superseded_worker_that_returns_mid_run_has_an_exit_frame_after_the_replacement_dispatch() {
    let run = "superseded-mid-run";
    let runner = Arc::new(HoldRunner::default());
    runner.hold((0, 0));
    runner.hold((0, 1));
    let core = start(run, &runner);
    core.launch_run(spec(run, None)).expect("launch");

    let ord = reassign_held_unit(&core, &runner, run, 0);
    runner.wait_held((0, 1));

    runner.release((0, 0));
    runner.wait_returned((0, 0));
    let mid = wait_for_record(&core, run, "supersededWorkerExited", |_| true);
    assert_eq!(
        exits(&mid, ord, 0).len(),
        1,
        "the exit frame is in the log while the replacement still runs: {:?}",
        of_type(&mid, "supersededWorkerExited")
    );

    runner.release((0, 1));
    assert_eq!(wait_terminal(&core, run), SessionStatus::Completed);
    settle_actor(&core, run, ord as u32);
    let records = log(&core, run);

    assert_reassign_names_the_superseded_attempt(&records, ord);
    let exited = exits(&records, ord, 0);
    assert_eq!(exited.len(), 1, "one exit frame, never a second");
    let replacement = of_type(&records, "unitDispatched")
        .into_iter()
        .find(|r| r["ord"].as_u64() == Some(ord) && r["attempt"].as_u64() == Some(1))
        .expect("the replacement was dispatched");
    assert!(
        seq(exited[0]) > seq(replacement),
        "the exit frame comes after the replacement's dispatch"
    );
}

/// The `unit_ix != cursor` guard: the superseded worker returns after the run moved to its next unit.
#[test]
fn a_superseded_worker_that_returns_after_the_cursor_moved_on_has_an_exit_frame() {
    let run = "superseded-cursor-moved";
    let runner = Arc::new(HoldRunner::default());
    runner.hold((0, 0));
    runner.hold((1, 0));
    let core = start(run, &runner);
    core.launch_run(spec(run, Some("superseded-2")))
        .expect("launch");

    let ord = reassign_held_unit(&core, &runner, run, 0);
    // The replacement completes unit one; the cursor moves to unit two, which is held.
    runner.wait_held((1, 0));

    runner.release((0, 0));
    runner.wait_returned((0, 0));
    let mid = wait_for_record(&core, run, "supersededWorkerExited", |_| true);

    runner.release((1, 0));
    assert_eq!(wait_terminal(&core, run), SessionStatus::Completed);
    let records = log(&core, run);

    assert_reassign_names_the_superseded_attempt(&records, ord);
    assert_eq!(
        exits(&mid, ord, 0).len(),
        1,
        "the exit frame is in the log while the next unit runs: {:?}",
        of_type(&mid, "supersededWorkerExited")
    );
    let exited = exits(&records, ord, 0);
    assert_eq!(exited.len(), 1, "one exit frame, never a second");
    let next_unit = of_type(&records, "unitDispatched")
        .into_iter()
        .find(|r| r["ord"].as_u64() != Some(ord))
        .expect("the next unit was dispatched");
    assert!(
        seq(exited[0]) > seq(next_unit),
        "the exit frame comes after the next unit's dispatch"
    );
}

/// No noise: a run with no reassign carries no exit frame, through a plain two-unit run and a
/// seat failover (a re-dispatch the engine makes on its own).
#[test]
fn a_result_that_was_never_superseded_has_no_exit_frame() {
    let plain = "never-superseded-plain";
    let runner = Arc::new(HoldRunner::default());
    let core = start(plain, &runner);
    core.launch_run(spec(plain, Some("superseded-2")))
        .expect("launch");
    assert_eq!(wait_terminal(&core, plain), SessionStatus::Completed);
    let records = log(&core, plain);
    assert_eq!(of_type(&records, "unitDispatched").len(), 2);
    assert!(
        of_type(&records, "supersededWorkerExited").is_empty(),
        "no reassign, no exit frame: {records:?}"
    );

    let failover = "never-superseded-failover";
    let runner = Arc::new(HoldRunner {
        fail_first: true,
        ..HoldRunner::default()
    });
    let core = start(failover, &runner);
    core.launch_run(spec(failover, None)).expect("launch");
    assert_eq!(wait_terminal(&core, failover), SessionStatus::Completed);
    let records = log(&core, failover);
    assert!(
        of_type(&records, "unitDispatched").len() >= 2,
        "the failover re-dispatched the unit: {records:?}"
    );
    assert!(
        of_type(&records, "supersededWorkerExited").is_empty(),
        "a failover supersedes no running worker, so no exit frame: {records:?}"
    );
}

/// A relaunch of the run id forgets the previous life's superseded worker: its late result adds
/// no frame to the run's log.
#[test]
fn a_relaunch_forgets_the_previous_lifes_superseded_worker() {
    let run = "superseded-relaunched";
    let runner = Arc::new(HoldRunner::default());
    runner.hold((0, 0));
    let core = start(run, &runner);
    core.launch_run(spec(run, None)).expect("launch");

    let ord = reassign_held_unit(&core, &runner, run, 0);
    assert_eq!(wait_terminal(&core, run), SessionStatus::Completed);

    // Relaunch the id while the first life's superseded worker is still out. The new life's own
    // (0, 0) call is not held (the hold was consumed), so it completes.
    core.launch_run(spec(run, None)).expect("relaunch");
    let relaunched = Instant::now() + Duration::from_secs(20);
    while of_type(&log(&core, run), "sessionCompleted").len() < 2 {
        assert!(Instant::now() < relaunched, "the relaunched life completes");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(first_ord(&core, run), ord);

    runner.release((0, 0));
    runner.wait_returned((0, 0));
    settle_actor(&core, run, ord as u32);
    let records = log(&core, run);
    assert!(
        of_type(&records, "supersededWorkerExited").is_empty(),
        "the previous life's worker never pairs with the relaunched life: {:?}",
        of_type(&records, "supersededWorkerExited")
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
