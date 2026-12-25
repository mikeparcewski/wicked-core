//! P2 run-level CONTRACT tests — the behaviors the P2 review flagged as undecided/untested.
//!
//! THE CONTRACT: a run is `Completed` only if every unit was governance-approved and ran without
//! worker failure. A governance `Deny` or a `StepStatus::Failed` worker halts the run as `Failed`
//! (never silently completing past a rejection). A `StepStatus::Cancelled` worker, or `cancel_run`
//! while a worker is in flight, terminates the run as `Cancelled` and never wedges it (`RunBusy`
//! forever).

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wicked_apps_core::open_store;
use wicked_council::types::{Category, Confidence, Dispatcher, InputMode, Vote};
use wicked_council::{AgenticCli, CouncilTask};
use wicked_governance::{register_policy, Effect, Policy, Severity, Trigger};

use wicked_core::{
    Core, HumanConfirm, LaunchSpec, SessionStatus, StepInput, StepOutput, StepRunner, StepStatus,
    UnitStatus,
};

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

type Ran = Arc<Mutex<Vec<usize>>>;

/// Emits a fixed output (used to trip a governance deny policy via the output `work` context).
struct OutRunner {
    out: String,
    ran: Ran,
}
impl StepRunner for OutRunner {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        self.ran.lock().unwrap().push(i.unit_ix);
        StepOutput {
            run_id: i.run_id.clone(),
            unit_ix: i.unit_ix,
            attempt: i.attempt,
            output: self.out.clone(),
            status: StepStatus::Ok,
            usage: None,
            files: Vec::new(),
            tools: Vec::new(),
            governed: false,
        }
    }
}

/// Reports a fixed terminal `StepStatus` (Failed or Cancelled) for every unit.
struct StatusRunner {
    status: StepStatus,
    ran: Ran,
}
impl StepRunner for StatusRunner {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        self.ran.lock().unwrap().push(i.unit_ix);
        StepOutput {
            run_id: i.run_id.clone(),
            unit_ix: i.unit_ix,
            attempt: i.attempt,
            output: "x".into(),
            status: self.status,
            usage: None,
            files: Vec::new(),
            tools: Vec::new(),
            governed: false,
        }
    }
}

/// Emits the deny `trigger` ONLY on `deny_ix` (the unit_ix), benign output elsewhere — used to trip
/// a deny on a unit BEYOND the first, to prove deny coverage past unit-64.
struct IxRunner {
    deny_ix: usize,
    trigger: String,
    ran: Ran,
}
impl StepRunner for IxRunner {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        self.ran.lock().unwrap().push(i.unit_ix);
        let output = if i.unit_ix == self.deny_ix {
            format!("this step would {}", self.trigger)
        } else {
            "benign step output".into()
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

/// Blocks the worker until released — to hold a unit in flight while the test cancels it.
struct BlockRunner {
    started: Mutex<Sender<()>>,
    release: Mutex<Receiver<()>>,
}
impl StepRunner for BlockRunner {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        let _ = self.started.lock().unwrap().send(());
        let _ = self.release.lock().unwrap().recv();
        StepOutput {
            run_id: i.run_id.clone(),
            unit_ix: i.unit_ix,
            attempt: i.attempt,
            output: "x".into(),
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

/// D-11 (core#393): a free-text problem plans ONE unit, so a plan of N units is workflow DATA — an
/// N-phase chain def whose phases are named `unit-1..unit-N` (the deny policies here target the
/// orchestration phase name `unit-<ord>`, which the def's phase ids now match verbatim). Registered
/// on `core`; returns the def id for [`spec_with`].
fn chain_def(core: &Core, n: usize) -> String {
    let id = format!("chain-{n}");
    let phases: Vec<String> = (1..=n)
        .map(|i| format!(r#"{{"id":"unit-{i}","kind":"build","gate":"auto"}}"#))
        .collect();
    core.register_workflow(format!(
        r#"{{"id":"{id}","phases":[{}]}}"#,
        phases.join(",")
    ))
    .expect("register the chain def");
    id
}

fn spec(session_id: &str, problem: &str) -> LaunchSpec {
    spec_with(session_id, problem, None)
}

fn spec_with(session_id: &str, problem: &str, workflow: Option<String>) -> LaunchSpec {
    LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: problem.into(),
        clis: vec![cli("a")],
        entity_mode: wicked_core::EntityMode::Shared,
        session_id: session_id.into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        workflow,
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

fn db_path(name: &str) -> String {
    let dir = std::env::temp_dir().join(format!("wicked-core-p2c-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("estate.db").to_str().unwrap().to_string()
}

fn deny_policy(phase: &str, pattern: &str) -> Policy {
    Policy {
        id: format!("deny-{phase}"),
        kind: "guard".into(),
        applies_to: vec![phase.into()],
        effect: Effect::Deny,
        trigger: Trigger {
            contains: Some(pattern.into()),
        },
        obligations: vec![],
        criteria: String::new(),
        severity: Severity::High,
        rule: "deny".into(),
        retired: false,
    }
}

/// Terminal states — a run that reaches one of these will never change status again.
fn is_terminal(s: SessionStatus) -> bool {
    matches!(
        s,
        SessionStatus::Completed | SessionStatus::Cancelled | SessionStatus::Failed
    )
}

/// Block until `run_id` reaches `want`, panicking with a diagnosis if it does not.
///
/// This used to return `bool` on a fixed 20s budget, and callers wrapped it in `assert!`. That
/// conflated the only two ways it can fail, which is exactly the information you need:
///
/// * the run settled on a DIFFERENT terminal status (a real contract violation — e.g. a deny that
///   never fired, so the run `Completed` instead of `Failed`), or
/// * the run never settled at all inside the budget (a slow or wedged runner).
///
/// Both surfaced identically, as `false` at the deadline. `deny_policy_fires_on_a_unit_beyond_the_64th`
/// then failed on windows-latest with "the deny policy fires on the 65th unit" — a message asserting
/// the very thing that could not be determined from the run. So: return early the moment a terminal
/// status is seen, and report what it actually was.
///
/// The budget is wall-clock and scales with the runner. windows-latest takes ~2× the ubuntu/macos
/// time for the same job (7m30s vs 3m38s), and the heaviest case here drives a 65-unit run; 20s was
/// not enough headroom there. A longer budget cannot mask a correctness bug now that a wrong
/// terminal status short-circuits instead of spinning to the deadline.
fn wait_status(core: &Core, run_id: &str, want: SessionStatus, context: &str) {
    let budget = Duration::from_secs(60);
    let started = Instant::now();
    let deadline = started + budget;
    let mut last_seen: Option<SessionStatus> = None;
    while Instant::now() < deadline {
        if let Ok(views) = core.sessions_detail() {
            if let Some(v) = views.iter().find(|v| v.session.id == run_id) {
                let got = v.session.status;
                last_seen = Some(got);
                if got == want {
                    return;
                }
                assert!(
                    !is_terminal(got),
                    "{context}\n  run `{run_id}` settled on {got:?}, wanted {want:?} \
                     (terminal — it will not change) after {:?}",
                    started.elapsed()
                );
            }
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    panic!(
        "{context}\n  run `{run_id}` never reached {want:?} within {budget:?}; \
         last status seen: {last_seen:?} (non-terminal — the run was still in flight, \
         so this is a slow/wedged runner, not a wrong verdict)"
    );
}

#[test]
fn governance_deny_through_the_engine_halts_run_at_the_escalation_gate() {
    let db = db_path("deny");
    // Seed a deny policy on the first unit's phase BEFORE the actor opens the store.
    {
        let mut store = open_store(Some(&db)).unwrap();
        // execute uses phase name "unit-<ord>"; the gate's `work` context = the worker output.
        register_policy(&mut store, &deny_policy("unit-1", "DENYME")).unwrap();
    }
    let ran: Ran = Arc::new(Mutex::new(Vec::new()));
    let core = Core::spawn_with_engine(
        db,
        Arc::new(StubDispatcher),
        Arc::new(OutRunner {
            out: "result contains DENYME token".into(),
            ran: ran.clone(),
        }),
    );

    // Two units; unit 1's output trips the deny → the run must halt BEFORE unit 2 — at the
    // escalation gate (core#464: a denial pauses with a route back, it no longer fails the run).
    core.launch_run(spec_with(
        "r",
        "task one. task two",
        Some(chain_def(&core, 2)),
    ))
    .unwrap();
    wait_status(
        &core,
        "r",
        SessionStatus::AwaitingHuman,
        "a governance-denied unit halts the run at the escalation gate (never Completed, never an \
         ungated Failed)",
    );

    let views = core.sessions_detail().unwrap();
    let v = views.iter().find(|v| v.session.id == "r").unwrap();
    assert_eq!(v.units[0].status, UnitStatus::Rejected, "unit 1 was denied");
    assert_ne!(
        v.units[1].status,
        UnitStatus::Done,
        "unit 2 never ran — the run stopped at the rejection"
    );
    assert_eq!(
        *ran.lock().unwrap(),
        vec![0],
        "only unit 1 executed before the deny"
    );

    // PROVENANCE (#4): the denied unit carries a human-readable reason naming the deny.
    let reason = v.units[0]
        .denial_reason
        .as_deref()
        .expect("denied unit records WHY it was rejected");
    assert!(
        reason.contains("DENIED") && reason.contains("deny-unit-1"),
        "denial_reason names the decision + firing policy, got: {reason}"
    );
    // PROVENANCE (#3): every distributed unit carries its routing decision (here: stub council).
    assert!(
        v.units[0].routing.is_some(),
        "the distributed unit records WHY its CLI was assigned (routing)"
    );
}

#[test]
fn a_deny_policy_registered_through_the_engine_api_actually_halts_a_run() {
    // Regression: the governance tab registers via `Core::register_deny_policy`. Governance matches
    // `applies_to` EXACTLY against the per-unit phase (`unit-N`), so the policy must target one —
    // otherwise the tab would silently never deny. This proves it denies for real.
    //
    // FINDING-028: `phase` now SCOPES the deny (and is validated), so this registers against the
    // exact execution phase of the unit whose output carries the trigger — the old abstract label
    // (`"exec"`) named no real phase and is now rejected at the write boundary instead of being
    // silently fanned out across every unit.
    let ran: Ran = Arc::new(Mutex::new(Vec::new()));
    let core = Core::spawn_with_engine(
        db_path("ui-deny"),
        Arc::new(StubDispatcher),
        Arc::new(OutRunner {
            out: "this step would DEPLOY to prod".into(),
            ran: ran.clone(),
        }),
    );
    core.register_deny_policy("unit-1", "DEPLOY").unwrap();
    core.launch_run(spec_with(
        "r",
        "task one. task two",
        Some(chain_def(&core, 2)),
    ))
    .unwrap();
    wait_status(&core, "r", SessionStatus::AwaitingHuman, "a deny policy registered via the engine API halts the run at the escalation gate (it targets the real unit phases)");
    let views = core.sessions_detail().unwrap();
    let v = views.iter().find(|v| v.session.id == "r").unwrap();
    assert_eq!(v.units[0].status, UnitStatus::Rejected);
    assert!(
        v.units[0]
            .denial_reason
            .as_deref()
            .is_some_and(|r| r.contains("DENIED")),
        "the halted unit explains WHY, got: {:?}",
        v.units[0].denial_reason
    );
}

#[test]
fn a_retired_policy_stops_denying_and_the_same_run_then_completes() {
    // FINDING-038: governance state was append-only. A policy authored with a too-broad trigger
    // denied every matching unit forever — no layer had a way to withdraw it, so a mis-authored
    // rule kept failing live runs until the store was wiped. This drives the exact scenario end to
    // end through the actor: deny, retire, re-run.
    let db = db_path("retire-deny");
    {
        let mut store = open_store(Some(&db)).unwrap();
        register_policy(&mut store, &deny_policy("unit-1", "DENYME")).unwrap();
    }
    let ran: Ran = Arc::new(Mutex::new(Vec::new()));
    let core = Core::spawn_with_engine(
        db,
        Arc::new(StubDispatcher),
        Arc::new(OutRunner {
            out: "result contains DENYME token".into(),
            ran: ran.clone(),
        }),
    );

    core.launch_run(spec("before", "task one")).unwrap();
    wait_status(
        &core,
        "before",
        SessionStatus::AwaitingHuman,
        "precondition: the policy denies (and the denial parks the run at its gate, core#464)",
    );

    assert!(
        core.retire_policy("deny-unit-1").unwrap(),
        "retiring a registered policy reports that it existed"
    );
    assert!(
        !core.retire_policy("deny-never-registered").unwrap(),
        "an unknown id reports absence, so a caller can answer 404 rather than a false success"
    );

    // Same problem, same output, same trigger text — only the policy changed.
    core.launch_run(spec("after", "task one")).unwrap();
    wait_status(
        &core,
        "after",
        SessionStatus::Completed,
        "once retired, the policy can no longer decide a gate — the identical run completes",
    );
    let views = core.sessions_detail().unwrap();
    let v = views.iter().find(|v| v.session.id == "after").unwrap();
    assert_eq!(v.units[0].status, UnitStatus::Done);

    // Retire, not delete: the FIRST run's denial must still name a policy that resolves.
    let before = views.iter().find(|v| v.session.id == "before").unwrap();
    assert!(
        before.units[0]
            .denial_reason
            .as_deref()
            .is_some_and(|r| r.contains("DENIED")),
        "the past denial is still on the record, got: {:?}",
        before.units[0].denial_reason
    );
}

#[test]
fn deny_policy_fires_on_a_unit_beyond_the_64th() {
    // Regression for the deny-phase span: a UI deny policy must be able to reach units PAST
    // unit-64 (the old hard cap silently let them run ungoverned). 65 units; only the 65th (ix 64)
    // trips the deny.
    //
    // FINDING-028: the policy is now SCOPED, so it registers on `unit-65` itself rather than
    // relying on a fan-out spanning it — the assertion is unchanged: governance reaches that unit.
    let ran: Ran = Arc::new(Mutex::new(Vec::new()));
    let core = Core::spawn_with_engine(
        db_path("deny-65"),
        Arc::new(StubDispatcher),
        Arc::new(IxRunner {
            deny_ix: 64,
            trigger: "BLOCKED".into(),
            ran: ran.clone(),
        }),
    );
    core.register_deny_policy("unit-65", "BLOCKED").unwrap();
    let problem = (1..=65)
        .map(|i| format!("step {i}"))
        .collect::<Vec<_>>()
        .join(". ");
    core.launch_run(spec_with("r", &problem, Some(chain_def(&core, 65))))
        .unwrap();
    wait_status(
        &core,
        "r",
        SessionStatus::AwaitingHuman,
        "the deny policy fires on the 65th unit — governance covers beyond unit-64",
    );
    let views = core.sessions_detail().unwrap();
    let v = views.iter().find(|v| v.session.id == "r").unwrap();
    assert_eq!(v.units.len(), 65, "the run planned 65 units");
    assert_eq!(
        v.units[63].status,
        UnitStatus::Done,
        "unit 64 was approved (its output was benign)"
    );
    assert_eq!(
        v.units[64].status,
        UnitStatus::Rejected,
        "unit 65 was DENIED — proves deny coverage extends past unit-64"
    );
    assert!(v.units[64]
        .denial_reason
        .as_deref()
        .is_some_and(|r| r.contains("DENIED")));
}

#[test]
fn a_run_exceeding_the_governed_unit_limit_is_rejected_fail_closed() {
    // The deny-phase span is finite; a run with more units than it would run its tail UNGOVERNED, so
    // launch must reject it rather than silently fail open.
    let ran: Ran = Arc::new(Mutex::new(Vec::new()));
    let core = Core::spawn_with_engine(
        db_path("too-many"),
        Arc::new(StubDispatcher),
        Arc::new(OutRunner {
            out: "x".into(),
            ran,
        }),
    );
    let problem = (1..=300)
        .map(|i| format!("step {i}"))
        .collect::<Vec<_>>()
        .join(". ");
    let err = core
        .launch_run(spec_with("r", &problem, Some(chain_def(&core, 300))))
        .expect_err("an over-limit run is rejected at launch");
    assert!(
        err.to_string().contains("governed"),
        "rejection explains the governed-unit limit, got: {err}"
    );
}

#[test]
fn worker_failure_halts_run_as_failed() {
    let ran: Ran = Arc::new(Mutex::new(Vec::new()));
    let core = Core::spawn_with_engine(
        db_path("fail"),
        Arc::new(StubDispatcher),
        Arc::new(StatusRunner {
            status: StepStatus::Failed,
            ran: ran.clone(),
        }),
    );
    core.launch_run(spec_with(
        "r",
        "task one. task two",
        Some(chain_def(&core, 2)),
    ))
    .unwrap();
    wait_status(
        &core,
        "r",
        SessionStatus::Failed,
        "a worker failure halts the run as Failed",
    );
    let views = core.sessions_detail().unwrap();
    let v = views.iter().find(|v| v.session.id == "r").unwrap();
    assert_eq!(v.units[0].status, UnitStatus::Rejected);
    assert_eq!(*ran.lock().unwrap(), vec![0]);
    // PROVENANCE (#4): a worker failure also records WHY for the UI.
    assert!(
        v.units[0]
            .denial_reason
            .as_deref()
            .is_some_and(|r| r.contains("Worker FAILED")),
        "a worker-failed unit records a denial_reason, got: {:?}",
        v.units[0].denial_reason
    );
}

#[test]
fn worker_cancelled_output_terminates_without_wedging() {
    let ran: Ran = Arc::new(Mutex::new(Vec::new()));
    let core = Core::spawn_with_engine(
        db_path("wcancel"),
        Arc::new(StubDispatcher),
        Arc::new(StatusRunner {
            status: StepStatus::Cancelled,
            ran: ran.clone(),
        }),
    );
    core.launch_run(spec("r", "task one")).unwrap();
    wait_status(
        &core,
        "r",
        SessionStatus::Cancelled,
        "a Cancelled worker output terminates the run as Cancelled",
    );
    // CRITICAL: the run must NOT be wedged in_flight — a subsequent command must not be RunBusy.
    let status = core
        .resume_run("r")
        .expect("resume must not be RunBusy on a terminated run");
    assert_eq!(
        status,
        SessionStatus::Cancelled,
        "the run is cleanly terminal, not stuck"
    );
}

#[test]
fn cancel_while_a_worker_is_in_flight_terminates_and_is_not_wedged() {
    let (started_tx, started_rx) = channel::<()>();
    let (release_tx, release_rx) = channel::<()>();
    let core = Core::spawn_with_engine(
        db_path("inflight-cancel"),
        Arc::new(StubDispatcher),
        Arc::new(BlockRunner {
            started: Mutex::new(started_tx),
            release: Mutex::new(release_rx),
        }),
    );
    core.launch_run(spec_with(
        "r",
        "task one. task two",
        Some(chain_def(&core, 2)),
    ))
    .unwrap();
    started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("unit 0's worker is in flight (blocked)");

    // Cancel while the worker is still running.
    assert_eq!(core.cancel_run("r").unwrap(), SessionStatus::Cancelled);
    // The run is terminal and NOT wedged: another command succeeds (not RunBusy).
    assert_eq!(core.resume_run("r").unwrap(), SessionStatus::Cancelled);

    // Release the blocked worker; its late result hits the terminal guard and is discarded (no
    // double-apply, no resurrection of the cancelled run).
    let _ = release_tx.send(());
    std::thread::sleep(Duration::from_millis(60));
    let views = core.sessions_detail().unwrap();
    let v = views.iter().find(|v| v.session.id == "r").unwrap();
    assert_eq!(
        v.session.status,
        SessionStatus::Cancelled,
        "a late worker result must not resurrect a cancelled run"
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
