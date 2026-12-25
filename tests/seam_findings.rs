//! Integration proofs for the cross-cutting execution-engine seam findings:
//!   #1 — the SYNC driver (`Core::launch` → `run_session`) halts as `Failed` on a deny, never
//!        completing past a rejection (the run-level deny contract the interactive lane enforces).
//!   #3 — a `HumanConfirmIf(VerdictNotPass)` phase ESCALATES a not-pass verdict to a human
//!        (`AwaitingHuman`) instead of the gate being dead.
//!   #9 — the evaluator≠creator second-pass verdict GATES: an evaluator Deny halts the run (and
//!        leaks no approved work_output — finding #2 in the interactive lane).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wicked_apps_core::open_store;
use wicked_council::types::{Category, Confidence, Dispatcher, InputMode, Vote};
use wicked_council::{AgenticCli, CouncilTask};
use wicked_governance::{register_policy, Effect, Policy, Severity, Trigger};

use wicked_core::{
    Core, CoreEvent, EntityMode, HumanConfirm, HumanDecision, LaunchSpec, SessionStatus, StepInput,
    StepOutput, StepRunner, StepStatus, UnitStatus,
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

/// Emits a fixed output for every unit (to trip a deny policy via the `work`/`output` context).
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

/// Emits benign output (never trips a content deny) — the interactive-lane control runner.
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

/// D-11 (core#393): a free-text problem plans ONE unit, so the two-unit runs below take this def —
/// two agent phases named `unit-1` / `unit-2`, the orchestration phase names the deny policies here
/// target, so `deny_policy("unit-1", ..)` still lands on the first unit.
const TWO_UNIT_WORKFLOW: &str = r#"{"id":"two-unit","phases":[
  {"id":"unit-1","kind":"build","gate":"auto"},
  {"id":"unit-2","kind":"build","gate":"auto","depends_on":["unit-1"]}]}"#;

/// A `bug`-SHAPED def for the conditional-gate tests: the same four phase ids in the same order, the
/// same `HumanConfirmIf(VerdictNotPass)` + `verified_evidence` gate on `verify` (registration arms it
/// with the shipped evidence floor, exactly as `bug/verify` carries), but a `fix` phase that is a
/// NON-code Creator. Since wicked-core F-039 the shipped `bug/fix` is a PINNED code phase — its
/// `auto` gate re-derives the worktree diff and a distinct seat judges it — so on an UNBOUND run
/// with a stub seat it fails closed at unit 3 before `verify` ever runs. That is the pinned-phase
/// doctrine ("a repo-less run cannot satisfy a pinned phase"), not the conditional-gate mechanics
/// these tests pin; this def keeps the `unit-4` deny policy and the `units.len() == 4` reads exact.
const CONDGATE_WORKFLOW: &str = r#"{
    "id": "condgate",
    "phases": [
        { "id": "triage", "kind": "recon", "gate": "auto" },
        { "id": "reproduce", "kind": "test", "gate": "auto", "depends_on": ["triage"] },
        { "id": "fix", "kind": "build", "gate": "auto", "role": "creator", "depends_on": ["reproduce"] },
        {
            "id": "verify",
            "kind": "test",
            "gate": {"human_confirm_if": "verdict_not_pass"},
            "verified_evidence": true,
            "validator_pin": "e2e7af1db9e48454",
            "role": "evaluator",
            "depends_on": ["fix"]
        }
    ]
}"#;

fn db_path(name: &str) -> String {
    let dir = std::env::temp_dir().join(format!("wicked-core-seam-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("estate.db").to_str().unwrap().to_string()
}

/// A deny policy scoped EXACTLY to one phase (`applies_to == [phase]`) — governance matches the phase
/// name exactly, so this fires only on that phase's gate context.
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

/// How long a status wait may take before it is called a failure.
///
/// Far above the ~2s an unloaded run needs, because the only thing a longer budget can change is
/// whether a slow-but-correct run under concurrent test load is misreported as a broken one.
const WAIT_BUDGET: Duration = Duration::from_secs(20);

/// Poll until `run_id` reaches `want`.
///
/// Two things about this helper are deliberate.
///
/// The budget is generous. A satisfied wait returns the moment the status matches, so raising it
/// costs nothing on the happy path — it only changes the outcome in the case that would otherwise
/// be a false failure. `cargo test --all` runs dozens of test binaries concurrently, and the old
/// 5s budget sat close enough to the ~2s an unloaded run takes that these files failed
/// intermittently under that load.
///
/// On timeout it reports the status it actually observed. Every caller wraps this in
/// `assert!(wait_status(..))`, and a bare `false` makes libtest print only "assertion failed" —
/// which cannot distinguish a run that stalled (a real defect) from one that was merely slow (a
/// harness problem). Naming the last-seen status is what makes the next occurrence diagnosable.
fn wait_status(core: &Core, run_id: &str, want: SessionStatus) -> bool {
    let start = Instant::now();
    let mut last: Option<SessionStatus> = None;
    while start.elapsed() < WAIT_BUDGET {
        if let Ok(views) = core.sessions_detail() {
            if let Some(v) = views.iter().find(|v| v.session.id == run_id) {
                if v.session.status == want {
                    return true;
                }
                last = Some(v.session.status);
            }
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    eprintln!(
        "wait_status({run_id}): timed out after {:?} waiting for {want:?}; last observed {last:?} \
         (None means the run never appeared in sessions_detail at all)",
        start.elapsed()
    );
    false
}

/// Finding #1: the SYNC driver (`Core::launch` → `run_session`) must NOT mark a session `Completed`
/// when a unit was DENIED — it halts as `Failed` at the denied unit, mirroring the interactive lane.
#[test]
fn sync_launch_halts_as_failed_on_a_governance_deny() {
    let db = db_path("sync-deny");
    // Seed a deny on the first unit's phase BEFORE the actor opens the store. The SYNC path's stub
    // output feeds the unit's DESCRIPTION into the gate context, so a deny keyed on a description token
    // fires. (`unit-1` is the first per-unit execution phase.)
    {
        let mut store = open_store(Some(&db)).unwrap();
        register_policy(&mut store, &deny_policy("unit-1", "DENYME")).unwrap();
    }
    let core = Core::spawn_with_engine(db, Arc::new(StubDispatcher), Arc::new(OkRunner));

    // ONE prose unit (D-11, core#393 — free text plans one unit; the legacy SYNC driver takes no
    // store-registered def) whose description trips the deny → the SYNC run must halt as Failed,
    // never Completed. "Nothing runs after a denial" is proven on two units by the async twin,
    // `p2_contract::governance_deny_through_the_engine_halts_run_at_the_escalation_gate`.
    let _ = core.launch(LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "please DENYME this task. then a second task".into(),
        clis: vec![cli("a"), cli("b")],
        entity_mode: EntityMode::Shared,
        session_id: "r".into(),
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
    });

    assert!(
        wait_status(&core, "r", SessionStatus::Failed),
        "a DENIED unit halts the SYNC driver as Failed, never Completed (finding #1)"
    );
    let views = core.sessions_detail().unwrap();
    let v = views.iter().find(|v| v.session.id == "r").unwrap();
    assert_eq!(v.units[0].status, UnitStatus::Rejected, "unit 1 was denied");
    assert_eq!(v.units.len(), 1, "the prose plan is one unit (D-11)");
    assert!(
        v.units.iter().all(|u| u.status != UnitStatus::Done),
        "nothing completed — the SYNC run stopped at the rejection"
    );
}

/// Finding #3: a `HumanConfirmIf(VerdictNotPass)` phase whose OWN verdict is not-pass ESCALATES to a
/// human (`AwaitingHuman`) instead of the gate being dead. The `bug`-shaped [`CONDGATE_WORKFLOW`]'s
/// terminal `verify` phase (unit-4) carries exactly the shipped `bug/verify` gate; a deny on it
/// drives a not-pass verdict.
#[test]
fn a_conditional_gate_pauses_on_a_not_pass_verdict() {
    let db = db_path("cond-gate");
    {
        let mut store = open_store(Some(&db)).unwrap();
        // Deny ONLY the verify phase (unit-4); its description "verify — ..." carries the token.
        register_policy(&mut store, &deny_policy("unit-4", "verify")).unwrap();
    }
    let core = Core::spawn_with_engine(db, Arc::new(StubDispatcher), Arc::new(OkRunner));
    core.register_workflow(CONDGATE_WORKFLOW)
        .expect("register the bug-shaped conditional-gate def");
    core.launch_run(LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "fix the bug".into(),
        clis: vec![cli("a"), cli("b")],
        entity_mode: EntityMode::Shared,
        session_id: "r".into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        workflow: Some("condgate".into()),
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
    .expect("launch the bug-shaped workflow");

    assert!(
        wait_status(&core, "r", SessionStatus::AwaitingHuman),
        "a not-pass verdict on the HumanConfirmIf `verify` phase PAUSES for a human (finding #3)"
    );
    let views = core.sessions_detail().unwrap();
    let v = views.iter().find(|v| v.session.id == "r").unwrap();
    assert_eq!(v.units.len(), 4, "the bug-shaped def plans 4 phases");
    assert_eq!(
        v.units[3].status,
        UnitStatus::Rejected,
        "the verify unit's verdict genuinely did not pass"
    );
    assert_ne!(
        v.session.status,
        SessionStatus::Failed,
        "a conditional gate ESCALATES rather than hard-failing"
    );

    // The human declines → the run cancels (Reject path).
    assert_eq!(
        core.confirm_gate("r", HumanDecision::Reject).unwrap(),
        SessionStatus::Cancelled,
        "rejecting the conditional gate cancels the run"
    );
}

/// T-D4b (cockpit adversarial review) — a GENUINE re-dispatch DOES bump the attempt, and only that case.
/// The `HumanConfirmIf(VerdictNotPass)` retry re-runs an ALREADY-RUN (`Rejected`) unit, so
/// `confirm_gate(Approve)` must dispatch it at `attempt=1`: this both mints a fresh `(run,unit,attempt)`
/// idempotency key (wedge-avoidance, seam finding #2/#3) AND is the TRUE rework signal the cockpit Burn
/// panel counts. Contrast `p2_gates::t_d4_pre_unit_gate_approval_is_a_first_dispatch_not_rework`, where a
/// pre-unit gate approval is a FIRST dispatch (attempt 0, never rework). Together they pin the corrected
/// contract: `attempt>0` iff the unit was actually re-run.
#[test]
fn t_d4b_conditional_gate_retry_bumps_attempt() {
    let db = db_path("cond-retry");
    {
        let mut store = open_store(Some(&db)).unwrap();
        // Deny ONLY the verify phase (unit-4) so its own verdict is not-pass → escalates every run.
        register_policy(&mut store, &deny_policy("unit-4", "verify")).unwrap();
    }
    let core = Core::spawn_with_engine(db, Arc::new(StubDispatcher), Arc::new(OkRunner));
    core.register_workflow(CONDGATE_WORKFLOW)
        .expect("register the bug-shaped conditional-gate def");
    let events = core.subscribe();
    core.launch_run(LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "fix the bug".into(),
        clis: vec![cli("a"), cli("b")],
        entity_mode: EntityMode::Shared,
        session_id: "r".into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        workflow: Some("condgate".into()),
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
    .expect("launch the bug-shaped workflow");
    assert!(
        wait_status(&core, "r", SessionStatus::AwaitingHuman),
        "the verify phase's not-pass verdict escalates to a human (first run, attempt 0)"
    );

    // Approve → the ALREADY-RUN (Rejected) verify unit re-dispatches at a BUMPED attempt (the retry then
    // runs in-flight; we assert on the DISPATCH, not on where the re-run lands).
    core.confirm_gate(
        "r",
        HumanDecision::Approve {
            amend: None,
            amend_scope: Default::default(),
        },
    )
    .expect("approve the retry");

    // Collect UnitDispatched for the verify unit (ord 4): its first run (attempt 0) THEN the retry
    // (attempt 1). Drain until the retry dispatch is observed (or a generous ceiling), tolerating latency.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut verify_attempts: Vec<u32> = Vec::new();
    while Instant::now() < deadline && verify_attempts != vec![0, 1] {
        if let Ok(CoreEvent::UnitDispatched { ord, attempt, .. }) =
            events.recv_timeout(Duration::from_millis(200))
        {
            if ord == 4 {
                verify_attempts.push(attempt);
            }
        }
    }
    assert_eq!(
        verify_attempts,
        vec![0, 1],
        "the verify unit ran first at attempt 0, then the confirm_gate retry re-dispatched it at \
         attempt 1 — a genuine re-dispatch of an already-run unit DOES bump (wedge-key freshness + real rework)"
    );

    let _ = core.cancel_run("r"); // clean up the in-flight run
}

/// Finding #9 (+ #2 in the interactive lane): the evaluator≠creator second-pass verdict GATES — an
/// evaluator Deny halts the run as Failed, and the denied unit leaks NO approved work_output.
#[test]
fn an_evaluator_second_pass_deny_halts_the_run_and_leaks_no_output() {
    let db = db_path("eval-deny");
    {
        let mut store = open_store(Some(&db)).unwrap();
        // Deny the EVALUATOR pass on unit 1 (phase `eval-unit-1`) — the primary `unit-1` gate ALLOWS.
        register_policy(&mut store, &deny_policy("eval-unit-1", "EVALDENY")).unwrap();
    }
    let ran: Ran = Arc::new(Mutex::new(Vec::new()));
    let core = Core::spawn_with_engine(
        db,
        Arc::new(StubDispatcher),
        Arc::new(OutRunner {
            out: "EVALDENY appears in the output".into(),
            ran: ran.clone(),
        }),
    );
    core.register_workflow(TWO_UNIT_WORKFLOW)
        .expect("register the two-unit def");
    core.launch_run(LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "task one. task two".into(),
        clis: vec![cli("a"), cli("b")],
        entity_mode: EntityMode::Shared,
        session_id: "r".into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        workflow: Some("two-unit".into()),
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

    assert!(
        wait_status(&core, "r", SessionStatus::AwaitingHuman),
        "an evaluator second-pass Deny halts the run at the escalation gate (finding #9; core#464 \
         turned the terminal Failed into a decided gate)"
    );
    let views = core.sessions_detail().unwrap();
    let v = views.iter().find(|v| v.session.id == "r").unwrap();
    assert_eq!(v.units[0].status, UnitStatus::Rejected);
    assert!(
        v.units[0]
            .denial_reason
            .as_deref()
            .is_some_and(|r| r.contains("evaluator")),
        "the denial names the evaluator pass, got: {:?}",
        v.units[0].denial_reason
    );
    // Finding #2 in the interactive lane, refined by usability review #1: an evaluator-denied unit
    // leaks NO APPROVED output — the stored record is flagged `rejected`/partial (which is what the
    // engine's approved-output read, `get_work_output`, filters on; see `execute::tests`) — while
    // the OPERATOR transcript read no longer dead-ends: it returns the partial output beside the
    // structured denial instead of nothing.
    let t = core
        .unit_transcript("r:unit-1")
        .expect("a rejected unit keeps its transcript record");
    assert_eq!(
        t.resolution, "rejected",
        "the record is flagged — never mistakable for approved work"
    );
    assert!(t.partial);
    assert_eq!(
        t.output.as_deref(),
        Some("EVALDENY appears in the output"),
        "the partial output that existed at rejection survives"
    );
    assert_eq!(
        t.denial.as_ref().map(|d| d.source.as_str()),
        Some("evaluator"),
        "the structured denial names the denying layer: {:?}",
        t.denial
    );
    assert_eq!(
        core.work_output("r:unit-1").as_deref(),
        Some("EVALDENY appears in the output"),
        "the operator transcript read answers with the partial output, not a dead end"
    );
}

/// Usability review #1, verifier lane: the TRIAGE-FAIL rejection path. An UNRECOGNIZED worker
/// failure with a human present (any `HumanConfirm` but `None`) routes to the async triage judge
/// instead of the terminal worker-failure arm — so it must persist the SAME flagged transcript
/// record as every other rejection path when the judge rules `DECISION: FAIL`: the FULL failure
/// output (the denial_reason keeps only a bounded excerpt), `resolution: "rejected"`, and the
/// structured `worker_failure` denial — readable through `unit_transcript` and the operator
/// `work_output` read, never a "no transcript stored" dead end.
struct TriageFailRunner {
    failure: String,
}
impl StepRunner for TriageFailRunner {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        let (output, status) = if i.run_id.starts_with("triage-") {
            // The judge seat: rule the failure terminal.
            (
                "DECISION: FAIL\nthe work itself failed (fixture verdict)".to_string(),
                StepStatus::Ok,
            )
        } else {
            (self.failure.clone(), StepStatus::Failed)
        };
        StepOutput {
            run_id: i.run_id.clone(),
            unit_ix: i.unit_ix,
            attempt: i.attempt,
            output,
            status,
            usage: None,
            files: Vec::new(),
            tools: Vec::new(),
            governed: false,
        }
    }
}

#[test]
fn a_triage_fail_rejection_persists_the_full_failure_transcript() {
    let db = db_path("triage-fail-transcript");
    // Long enough that every bounded excerpt (triage judge + denial detail) MUST truncate: only
    // the persisted transcript record can carry both markers.
    let failure = format!(
        "HEADMARK worker output begins\n{}\nTAILMARK the operative last line",
        "x".repeat(6000)
    );
    let core = Core::spawn_with_engine(
        db,
        Arc::new(StubDispatcher),
        Arc::new(TriageFailRunner {
            failure: failure.clone(),
        }),
    );
    core.launch_run(LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "one thing".into(),
        clis: vec![cli("a"), cli("b")],
        entity_mode: EntityMode::Shared,
        session_id: "rt".into(),
        // A human is present (so the failure triages) but no gate ord matches (so nothing pauses).
        human_confirm: HumanConfirm::Before(99),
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

    assert!(
        wait_status(&core, "rt", SessionStatus::Failed),
        "a triage FAIL verdict fails the run"
    );
    let views = core.sessions_detail().unwrap();
    let v = views.iter().find(|v| v.session.id == "rt").unwrap();
    let unit = &v.units[0];
    assert_eq!(unit.status, UnitStatus::Rejected);
    assert!(
        unit.denial_reason
            .as_deref()
            .is_some_and(|r| r.contains("(triage:")),
        "the denial names the triage verdict, got: {:?}",
        unit.denial_reason
    );
    assert_eq!(
        unit.denial.as_ref().map(|d| d.source.as_str()),
        Some("worker_failure"),
        "the structured denial rides the unit record: {:?}",
        unit.denial
    );
    // The transcript record: FULL output (both markers — no excerpt bound applies), flagged.
    let t = core
        .unit_transcript(&unit.id)
        .expect("a triage-failed unit persists its transcript record");
    assert_eq!(t.resolution, "rejected");
    assert!(t.partial);
    assert_eq!(
        t.output.as_deref(),
        Some(failure.as_str()),
        "the FULL failure output survives untruncated"
    );
    assert_eq!(
        t.denial.as_ref().map(|d| d.source.as_str()),
        Some("worker_failure")
    );
    // And the operator read answers with it too — no dead end.
    assert_eq!(core.work_output(&unit.id), Some(failure));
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
