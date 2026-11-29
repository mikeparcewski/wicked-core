//! REPRO ONLY, not for merge (core#2053 follow-up): does a relaunched run whose cursor unit is
//! reassigned reach `sessionCompleted` on main? Seen on the #2054 branch: life 2 never completed
//! within 20 s after its reassign. Each test prints the run's log, units and runner calls when the
//! life does not complete.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use wicked_core::{
    Core, EntityMode, HumanConfirm, LaunchSpec, StepInput, StepOutput, StepRunner, StepStatus,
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

fn log(core: &Core, run: &str) -> Vec<Value> {
    core.run_events(run).expect("the run log reads")
}

fn count(core: &Core, run: &str, ty: &str) -> usize {
    log(core, run).iter().filter(|r| r["type"] == ty).count()
}

/// The run's log (type, ord, attempt, cli fields), its session and units, and the runner's calls.
fn dump(core: &Core, run: &str, runner: &HoldRunner) -> String {
    let mut out = String::new();
    for r in log(core, run) {
        let ty = r["type"].as_str().unwrap_or("?");
        if ty.ends_with("Delta") {
            continue;
        }
        if ty == "error" || ty == "sessionFailed" {
            out.push_str(&format!("  {} FULL {}\n", r["seq"], r));
            continue;
        }
        out.push_str(&format!(
            "  {} {} ord={} attempt={} newCli={} status={} reason={} error={}\n",
            r["seq"], ty, r["ord"], r["attempt"], r["newCli"], r["status"], r["reason"], r["error"]
        ));
    }
    if let Ok(Some(v)) = core.session_detail(run) {
        out.push_str(&format!(
            "  session status={:?} unit_ix={} attempt={}\n",
            v.session.status, v.session.unit_ix, v.session.attempt
        ));
        for u in &v.units {
            out.push_str(&format!(
                "  unit ord={} status={} cli={:?} last_attempt={:?} denial={:?}\n",
                u.ord,
                serde_json::to_value(u.status).unwrap_or_default(),
                u.assigned_cli,
                u.last_attempt,
                u.denial_reason
            ));
        }
    }
    let st = runner.st.lock().unwrap();
    for (id, key) in st.calls.iter().enumerate() {
        out.push_str(&format!(
            "  call #{id} key={key:?} held={} returned={}\n",
            st.held.contains(&id),
            st.returned.contains(&id)
        ));
    }
    out
}

/// Wait up to 20 s for `n` `sessionCompleted` records; the dump if they never came.
fn lives_completed(core: &Core, run: &str, n: usize, runner: &HoldRunner) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if count(core, run, "sessionCompleted") >= n {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "life {n} of {run} did not complete in 20 s:\n{}",
                dump(core, run, runner)
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Wait for the held (unit 0, attempt 0) call with id >= `from`, then reassign the cursor unit to
/// `to` (`None` = re-route). The held call's id.
fn reassign_held(
    core: &Core,
    runner: &HoldRunner,
    run: &str,
    from: usize,
    to: Option<&str>,
) -> usize {
    let id = runner.wait_held((0, 0), from);
    let ord = core.session_detail(run).unwrap().unwrap().units[0].ord;
    core.reassign_unit(run, ord, to.map(str::to_string))
        .expect("reassign the held unit");
    id
}

fn release_all(runner: &HoldRunner) {
    let ids: Vec<usize> = runner.st.lock().unwrap().held.iter().copied().collect();
    for id in ids {
        runner.release(id);
    }
}

fn finish(core: &Core, run: &str, runner: &HoldRunner, res: Result<(), String>) {
    eprintln!(
        "{run}: {}",
        if res.is_ok() { "COMPLETED" } else { "STALLED" }
    );
    eprintln!("{}", dump(core, run, runner));
    release_all(runner);
    if let Err(e) = res {
        panic!("{e}");
    }
}

/// Control: one life, its held attempt 0 reassigned to b. Known to complete.
#[test]
fn control_one_life_reassigned_completes() {
    let run = "repro-control";
    let runner = Arc::new(HoldRunner::default());
    runner.hold((0, 0));
    let core = start(run, &runner);
    core.launch_run(spec(run, None)).expect("launch");
    reassign_held(&core, &runner, run, 0, Some("b"));
    let res = lives_completed(&core, run, 1, &runner);
    finish(&core, run, &runner, res);
}

/// The #2054 shape: life 1 reassigned, its worker still out; relaunch; life 2 reassigned to b.
#[test]
fn relaunch_reassign_old_worker_out() {
    let run = "repro-old-out";
    let runner = Arc::new(HoldRunner::default());
    runner.hold((0, 0));
    runner.hold((0, 0));
    let core = start(run, &runner);
    core.launch_run(spec(run, None)).expect("launch");
    let life1 = reassign_held(&core, &runner, run, 0, Some("b"));
    if let Err(e) = lives_completed(&core, run, 1, &runner) {
        finish(&core, run, &runner, Err(e));
    }
    core.launch_run(spec(run, None)).expect("relaunch");
    reassign_held(&core, &runner, run, life1 + 1, Some("b"));
    let res = lives_completed(&core, run, 2, &runner);
    finish(&core, run, &runner, res);
}

/// Same, but life 1's superseded worker returned before the relaunch.
#[test]
fn relaunch_reassign_old_worker_returned() {
    let run = "repro-old-back";
    let runner = Arc::new(HoldRunner::default());
    runner.hold((0, 0));
    runner.hold((0, 0));
    let core = start(run, &runner);
    core.launch_run(spec(run, None)).expect("launch");
    let life1 = reassign_held(&core, &runner, run, 0, Some("b"));
    if let Err(e) = lives_completed(&core, run, 1, &runner) {
        finish(&core, run, &runner, Err(e));
    }
    runner.release(life1);
    runner.wait_returned(life1);
    std::thread::sleep(Duration::from_millis(750));
    core.launch_run(spec(run, None)).expect("relaunch");
    reassign_held(&core, &runner, run, life1 + 1, Some("b"));
    let res = lives_completed(&core, run, 2, &runner);
    finish(&core, run, &runner, res);
}

/// Life 1 runs plain (no reassign); relaunch; life 2's held attempt 0 is reassigned to b.
#[test]
fn relaunch_reassign_after_a_plain_life() {
    let run = "repro-plain-first";
    let runner = Arc::new(HoldRunner::default());
    let core = start(run, &runner);
    core.launch_run(spec(run, None)).expect("launch");
    if let Err(e) = lives_completed(&core, run, 1, &runner) {
        finish(&core, run, &runner, Err(e));
    }
    let from = runner.st.lock().unwrap().calls.len();
    runner.hold((0, 0));
    core.launch_run(spec(run, None)).expect("relaunch");
    reassign_held(&core, &runner, run, from, Some("b"));
    let res = lives_completed(&core, run, 2, &runner);
    finish(&core, run, &runner, res);
}

/// No reassign at all: life 1 completes on attempt 0; relaunch; life 2 runs attempt 0 again.
#[test]
fn plain_relaunch_of_a_completed_run() {
    let run = "repro-plain-twice";
    let runner = Arc::new(HoldRunner::default());
    let core = start(run, &runner);
    core.launch_run(spec(run, None)).expect("launch");
    if let Err(e) = lives_completed(&core, run, 1, &runner) {
        finish(&core, run, &runner, Err(e));
    }
    core.launch_run(spec(run, None)).expect("relaunch");
    let res = lives_completed(&core, run, 2, &runner);
    finish(&core, run, &runner, res);
}

/// Life 1 reassigned to b; relaunch; life 2 re-routed (`None`) instead.
#[test]
fn relaunch_reroute_old_worker_out() {
    let run = "repro-reroute";
    let runner = Arc::new(HoldRunner::default());
    runner.hold((0, 0));
    runner.hold((0, 0));
    let core = start(run, &runner);
    core.launch_run(spec(run, None)).expect("launch");
    let life1 = reassign_held(&core, &runner, run, 0, Some("b"));
    if let Err(e) = lives_completed(&core, run, 1, &runner) {
        finish(&core, run, &runner, Err(e));
    }
    core.launch_run(spec(run, None)).expect("relaunch");
    reassign_held(&core, &runner, run, life1 + 1, None);
    let res = lives_completed(&core, run, 2, &runner);
    finish(&core, run, &runner, res);
}

// ── Test-harness hygiene (core#311) — not a test ─────────────────────────────────────────────
/// Arm the hermetic emit spool BEFORE main (see `tests/superseded_worker_exit.rs` on #2054).
///
/// SAFETY (`ctor(unsafe)`): runs before `main` on one thread and only sets one process env var.
#[ctor::ctor(unsafe)]
fn arm_hermetic_emit_spool() {
    wicked_apps_core::emit::hermetic_test_spool();
}
