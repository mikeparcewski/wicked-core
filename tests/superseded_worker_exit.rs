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
//! The runner holds the calls a test names (by unit index and attempt; each call has its own id)
//! and ignores cancel tokens, like a worker slow to notice its reassign. Every assertion reads the run log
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
        review_models: vec![],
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
        helper_gate_seats: Vec::new(),
        rigor_profile: None,
        stand_in: Default::default(),
        power: false,
        voice: None,
        deliverables: Vec::new(),
        qe_acceptance: Default::default(),
    }
}

/// The key a test holds calls by: (unit index, attempt). Each call also gets its own id (its
/// index in `calls`), so two calls with one key (two lives of a run) are told apart.
type Key = (usize, u32);

#[derive(Default)]
struct GateState {
    /// How many of the next calls with each key to hold.
    to_hold: std::collections::HashMap<Key, u32>,
    /// Every call, by id.
    calls: Vec<Key>,
    held: HashSet<usize>,
    release: HashSet<usize>,
    returned: HashSet<usize>,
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
    /// Hold the next call with `key` (once more per call to this).
    fn hold(&self, key: Key) {
        *self.st.lock().unwrap().to_hold.entry(key).or_default() += 1;
    }

    fn release(&self, id: usize) {
        self.st.lock().unwrap().release.insert(id);
        self.cv.notify_all();
    }

    fn wait<T>(&self, what: &str, probe: impl Fn(&GateState) -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut st = self.st.lock().unwrap();
        loop {
            if let Some(v) = probe(&st) {
                return v;
            }
            let left = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or_else(|| panic!("timed out waiting for {what}"));
            st = self.cv.wait_timeout(st, left).unwrap().0;
        }
    }

    /// The id of a held call with `key` whose id is at least `from`.
    fn wait_held(&self, key: Key, from: usize) -> usize {
        self.wait(&format!("a call {key:?} (id >= {from}) to be held"), |s| {
            s.held
                .iter()
                .copied()
                .filter(|&id| id >= from && s.calls[id] == key)
                .min()
        })
    }

    fn wait_returned(&self, id: usize) {
        self.wait(&format!("call #{id} to return"), |s| {
            s.returned.contains(&id).then_some(())
        });
    }
}

impl StepRunner for HoldRunner {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        let key = (i.unit_ix, i.attempt);
        let id = {
            let mut st = self.st.lock().unwrap();
            let id = st.calls.len();
            st.calls.push(key);
            let hold = match st.to_hold.get_mut(&key) {
                Some(n) if *n > 0 => {
                    *n -= 1;
                    true
                }
                _ => false,
            };
            if hold {
                st.held.insert(id);
                self.cv.notify_all();
                let deadline = Instant::now() + Duration::from_secs(30);
                while !st.release.contains(&id) && Instant::now() < deadline {
                    st = self
                        .cv
                        .wait_timeout(st, Duration::from_millis(200))
                        .unwrap()
                        .0;
                }
                st.held.remove(&id);
            }
            id
        };
        let failed = self.fail_first && id == 0;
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
        self.st.lock().unwrap().returned.insert(id);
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

/// After a held call returned, give its worker thread time to post the result (the in-process
/// worker posts it right after `run_unit` returns), then round-trip the actor: it takes commands
/// in order, so its reply means a result posted before it was folded or dropped. A bound, not a
/// handshake: the positive checks in each test do not depend on it. The round trip is a reassign
/// of a unit no run has (`u32::MAX`), refused without touching the run.
fn settle_actor(core: &Core, run: &str) {
    std::thread::sleep(Duration::from_millis(750));
    assert!(core.reassign_unit(run, u32::MAX, Some("b".into())).is_err());
}

/// The `supersededWorkerExited` records for (ord, attempt).
fn exits(records: &[Value], ord: u64, attempt: u64) -> Vec<&Value> {
    of_type(records, "supersededWorkerExited")
        .into_iter()
        .filter(|r| r["ord"].as_u64() == Some(ord) && r["attempt"].as_u64() == Some(attempt))
        .collect()
}

/// Wait for the held attempt-0 call of the unit at `unit_ix` (id at least `from`), reassign the
/// unit (to seat `to`, or re-route with `None`), and return the unit's `ord` and the held call's id.
fn reassign_held_unit(
    core: &Core,
    runner: &HoldRunner,
    run: &str,
    unit_ix: usize,
    from: usize,
    to: Option<&str>,
) -> (u64, usize) {
    let id = runner.wait_held((unit_ix, 0), from);
    let records = wait_for_record(core, run, "unitDispatched", |r| {
        r["attempt"].as_u64() == Some(0)
    });
    let ord = of_type(&records, "unitDispatched")
        .into_iter()
        .rev()
        .find(|r| r["attempt"].as_u64() == Some(0))
        .and_then(|r| r["ord"].as_u64())
        .expect("the held unit was dispatched");
    core.reassign_unit(run, ord as u32, to.map(str::to_string))
        .expect("reassign the held unit");
    (ord, id)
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

    let (ord, old) = reassign_held_unit(&core, &runner, run, 0, 0, Some("b"));
    assert_eq!(
        wait_terminal(&core, run),
        SessionStatus::Completed,
        "the replacement completes the run while the superseded worker is still out"
    );

    runner.release(old);
    runner.wait_returned(old);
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

    let (ord, old) = reassign_held_unit(&core, &runner, run, 0, 0, Some("b"));
    let replacement = runner.wait_held((0, 1), 0);

    runner.release(old);
    runner.wait_returned(old);
    let mid = wait_for_record(&core, run, "supersededWorkerExited", |_| true);
    assert_eq!(
        exits(&mid, ord, 0).len(),
        1,
        "the exit frame is in the log while the replacement still runs: {:?}",
        of_type(&mid, "supersededWorkerExited")
    );

    runner.release(replacement);
    assert_eq!(wait_terminal(&core, run), SessionStatus::Completed);
    settle_actor(&core, run);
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

    let (ord, old) = reassign_held_unit(&core, &runner, run, 0, 0, Some("b"));
    // The replacement completes unit one; the cursor moves to unit two, which is held.
    let next = runner.wait_held((1, 0), 0);

    runner.release(old);
    runner.wait_returned(old);
    let mid = wait_for_record(&core, run, "supersededWorkerExited", |_| true);

    runner.release(next);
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

    let (ord, old) = reassign_held_unit(&core, &runner, run, 0, 0, Some("b"));
    assert_eq!(wait_terminal(&core, run), SessionStatus::Completed);

    // Relaunch the id while the first life's superseded worker is still out. The new life's own
    // (0, 0) call is not held (the one hold was taken), so it completes.
    core.launch_run(spec(run, None)).expect("relaunch");
    wait_lives_completed(&core, run, 2);
    assert_eq!(first_ord(&core, run), ord);

    runner.release(old);
    runner.wait_returned(old);
    settle_actor(&core, run);
    let records = log(&core, run);
    assert!(
        of_type(&records, "supersededWorkerExited").is_empty(),
        "the previous life's worker never pairs with the relaunched life: {:?}",
        of_type(&records, "supersededWorkerExited")
    );
}

/// Review of #2054 (identity across lives): the previous life's superseded worker and the new
/// life's superseded worker carry the same `(unit, attempt)`. The old one returning first must not
/// say the new one is gone; the frame comes once both have returned.
#[test]
fn a_previous_lifes_worker_never_reports_the_new_lifes_worker_gone() {
    let run = "superseded-two-lives";
    let runner = Arc::new(HoldRunner::default());
    runner.hold((0, 0));
    runner.hold((0, 0));
    let core = start(run, &runner);
    core.launch_run(spec(run, None)).expect("launch");

    // Life 1: attempt 0 is held and superseded; the replacement completes the run.
    let (ord, life1) = reassign_held_unit(&core, &runner, run, 0, 0, Some("b"));
    assert_eq!(wait_terminal(&core, run), SessionStatus::Completed);

    // Life 2: its attempt 0 is held too and superseded. (Life 2's replacement and its end are not
    // under test here: only the two superseded workers that share one key are.)
    core.launch_run(spec(run, None)).expect("relaunch");
    let (_, life2) = reassign_held_unit(&core, &runner, run, 0, life1 + 1, Some("b"));

    // Life 1's worker returns: life 2's worker is still out, so nothing is said.
    runner.release(life1);
    runner.wait_returned(life1);
    settle_actor(&core, run);
    assert!(
        of_type(&log(&core, run), "supersededWorkerExited").is_empty(),
        "a previous life's worker said the new life's worker was gone"
    );

    // Life 2's worker returns: now both are gone, and the frame is said once.
    runner.release(life2);
    runner.wait_returned(life2);
    let records = wait_for_record(&core, run, "supersededWorkerExited", |_| true);
    let exited = exits(&records, ord, 0);
    assert_eq!(
        exited.len(),
        1,
        "life 2's superseded worker is reported gone once: {:?}",
        of_type(&records, "supersededWorkerExited")
    );
    let life2_start = of_type(&records, "sessionStarted");
    let life2_start = life2_start.last().expect("two lives");
    assert!(seq(exited[0]) > seq(life2_start), "said in life 2");
}

/// The re-route branch (`reassign_unit(.., None)`): the worker it supersedes is reported too.
#[test]
fn a_rerouted_unit_reports_its_superseded_worker() {
    let run = "superseded-rerouted";
    let runner = Arc::new(HoldRunner::default());
    runner.hold((0, 0));
    let core = start(run, &runner);
    core.launch_run(spec(run, None)).expect("launch");

    let (ord, old) = reassign_held_unit(&core, &runner, run, 0, 0, None);
    let records = wait_for_record(&core, run, "unitReassigned", |_| true);
    let reassigned = of_type(&records, "unitReassigned");
    assert_eq!(reassigned.len(), 1, "one reassign: {reassigned:?}");
    assert!(reassigned[0]["newCli"].is_null(), "a re-route");
    assert_eq!(reassigned[0]["supersededAttempt"].as_u64(), Some(0));

    // However the re-route ends, the superseded worker's return is reported.
    runner.release(old);
    runner.wait_returned(old);
    let records = wait_for_record(&core, run, "supersededWorkerExited", |_| true);
    assert_eq!(
        exits(&records, ord, 0).len(),
        1,
        "{:?}",
        of_type(&records, "supersededWorkerExited")
    );
}

/// The run's status and its log as `type(ord, attempt)` entries, for a failure message.
fn trail(core: &Core, run: &str) -> String {
    let entries: Vec<String> = log(core, run)
        .iter()
        .map(|r| {
            format!(
                "{}({}, {}){}",
                r["type"].as_str().unwrap_or("?"),
                r["ord"],
                r["attempt"],
                r.get("reason")
                    .or_else(|| r.get("detail"))
                    .map(|v| format!(" {v}"))
                    .unwrap_or_default()
            )
        })
        .collect();
    format!("status {:?}, log {entries:?}", status(core, run))
}

/// Wait until the run's log holds `n` `sessionCompleted` records (one per completed life).
fn wait_lives_completed(core: &Core, run: &str, n: usize) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while of_type(&log(core, run), "sessionCompleted").len() < n {
        assert!(
            Instant::now() < deadline,
            "life {n} of {run} never completed; {}",
            trail(core, run)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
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
