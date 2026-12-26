//! core#850 (codex audit EX-01) — through the REAL engine (`Core::launch_run` → plan →
//! distribute): a run whose assurance contract requires a distinct evaluator refuses to grade on
//! its creator's seat; the explicit `reducedAssurance` opt-in keeps the disclosed fallback and
//! says so on `sessionStarted` and every gate; a workflow's `required_instruments` is the
//! contract, and an unknown instrument refuses the def.

use std::sync::Arc;
use std::time::{Duration, Instant};

use wicked_core::{
    Core, CoreEvent, EntityMode, HumanConfirm, HumanDecision, LaunchSpec, StepInput, StepOutput,
    StepRunner, StepStatus,
};
use wicked_council::types::{Category, Confidence, Dispatcher, InputMode, Vote};
use wicked_council::{AgenticCli, CouncilTask};

/// Pre-main: arm the hermetic emit spool (core#311). SAFETY (`ctor(unsafe)`): runs before `main`
/// on one thread and only sets process env vars via the std API.
#[ctor::ctor(unsafe)]
fn arm_hermetic_emit_spool() {
    wicked_apps_core::emit::hermetic_test_spool();
}

fn db_path(name: &str) -> String {
    let dir = std::env::temp_dir().join(format!(
        "wicked-core-assurance-{name}-{}",
        std::process::id()
    ));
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

/// No ballot is dispatched to route a unit (core#590 S5); counts any that is, so a test can prove
/// the dead-seat path convened nothing.
struct NoBallots;
static BALLOTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
impl Dispatcher for NoBallots {
    fn dispatch(&self, _c: &AgenticCli, _: &CouncilTask) -> Option<Vote> {
        BALLOTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        None
    }
}

/// Completes every agent unit immediately; a reviewer says `VERDICT: PASS`.
struct OkRunner;
impl StepRunner for OkRunner {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        StepOutput {
            run_id: i.run_id.clone(),
            unit_ix: i.unit_ix,
            attempt: i.attempt,
            output: "done.\nVERDICT: PASS".into(),
            status: StepStatus::Ok,
            usage: None,
            files: vec![],
            tools: Vec::new(),
            governed: false,
        }
    }
}

fn collect_until(
    events: &std::sync::mpsc::Receiver<CoreEvent>,
    within: Duration,
    until: impl Fn(&CoreEvent) -> bool,
) -> Vec<CoreEvent> {
    let mut out = Vec::new();
    let deadline = Instant::now() + within;
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .unwrap_or(Duration::ZERO);
        if remaining.is_zero() {
            break;
        }
        match events.recv_timeout(remaining.min(Duration::from_millis(200))) {
            Ok(ev) => {
                let done = until(&ev);
                out.push(ev);
                if done {
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
        }
    }
    out
}

/// The 2-phase build→review def: the review must run on a seat that did not build.
const BUILD_REVIEW: &str = r#"{"id":"assurance-build-review","phases":[
  {"id":"build","kind":"build","gate":"auto"},
  {"id":"review","kind":"review","gate":"auto","depends_on":["build"]}]}"#;

/// The same def declaring a contract that does not require a distinct evaluator.
const JUDGE_ONLY: &str = r#"{"id":"assurance-judge-only","required_instruments":["judge"],"phases":[
  {"id":"build","kind":"build","gate":"auto"},
  {"id":"review","kind":"review","gate":"auto","depends_on":["build"]}]}"#;

fn spec(sid: &str, workflow: &str, reduced: bool) -> LaunchSpec {
    LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "Build the thing.".into(),
        clis: vec![cli("codex")],
        entity_mode: EntityMode::Shared,
        session_id: sid.into(),
        human_confirm: HumanConfirm::None,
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
        reduced_assurance: reduced,
        helper_gate_seats: Vec::new(),
        rigor_profile: None,
        stand_in: Default::default(),
        power: false,
        voice: None,
        deliverables: Vec::new(),
        qe_acceptance: Default::default(),
    }
}

fn engine(name: &str) -> Core {
    let core = Core::spawn_with_engine(db_path(name), Arc::new(NoBallots), Arc::new(OkRunner));
    core.register_workflow(BUILD_REVIEW)
        .expect("register build→review");
    core.register_workflow(JUDGE_ONLY)
        .expect("register judge-only");
    core
}

fn json_of(evs: &[CoreEvent], ty: &str) -> Vec<serde_json::Value> {
    evs.iter()
        .map(|e| e.to_json())
        .filter(|j| j["type"] == ty)
        .collect()
}

fn ends(sid: &str) -> impl Fn(&CoreEvent) -> bool + '_ {
    move |e| {
        matches!(e,
            CoreEvent::AwaitingHuman { session, .. }
            | CoreEvent::SessionCompleted { session }
            | CoreEvent::SessionFailed { session, .. } if session == sid)
    }
}

/// EX-01 reproduced and fixed at the entry point: a one-seat build→review run, launched without
/// the opt-in, never reviews on the builder's seat — distribution refuses (`NoEligibleSeat`, the
/// dead-seat gate: sign a seat in or relaunch reduced), naming the requirement. Before core#850
/// this run completed with the review on `codex`, disclosed only as `creator_seat`.
#[test]
fn ex01_a_full_assurance_one_seat_run_never_reviews_on_its_creators_seat() {
    let sid = "assure-full";
    let core = engine("full");
    let ev = core.subscribe();
    core.launch_run(spec(sid, "assurance-build-review", false))
        .expect("launch");
    let evs = collect_until(&ev, Duration::from_secs(30), ends(sid));
    let started = json_of(&evs, "sessionStarted");
    assert_eq!(started[0]["assurance"]["mode"], "full", "{started:?}");
    assert_eq!(
        started[0]["assurance"]["required"],
        serde_json::json!(["distinct_evaluator", "judge"])
    );
    let escalated = json_of(&evs, "gateEscalated");
    let summary = escalated
        .first()
        .and_then(|g| g["verdictSummary"].as_str())
        .unwrap_or_else(|| panic!("the refusal parks at a gate: {evs:?}"));
    assert!(
        summary.contains("distinct_evaluator") && summary.contains("reduced assurance"),
        "{summary}"
    );
    assert!(
        json_of(&evs, "gateEvaluated").is_empty(),
        "nothing was graded on the creator's seat: {evs:?}"
    );
    // (codex r1 P1) Approving the dead-seat gate releases the PROVISIONAL seating (both units on
    // `codex`) without re-distributing — the fold still refuses the review that ran on its
    // builder's seat, and the run parks again instead of completing.
    core.confirm_gate(
        sid,
        HumanDecision::Approve {
            amend: None,
            amend_scope: Default::default(),
        },
    )
    .expect("approve");
    let post = collect_until(&ev, Duration::from_secs(30), ends(sid));
    assert!(
        !post
            .iter()
            .any(|e| matches!(e, CoreEvent::SessionCompleted { session } if session == sid)),
        "a full-assurance run never completes on a creator-seat review: {post:?}"
    );
    let review = json_of(&post, "gateEvaluated")
        .into_iter()
        .find(|g| g["ord"] == 2)
        .unwrap_or_else(|| panic!("the review ran and was judged: {post:?}"));
    assert_eq!(review["combined"], false);
    assert_eq!(
        review["denial"]["source"], "same_seat_evaluator",
        "{review}"
    );
    assert_eq!(
        review["assurance"]["skipped"][0]["instrument"],
        "distinct_evaluator"
    );
}

/// The explicit opt-in: the same run, `reducedAssurance: true`, reviews on the creator's seat —
/// disclosed on `sessionStarted`, `unitDistributed.distinctnessFallback` and the review gate's
/// receipt (`distinct_evaluator` skipped, `reduced_assurance`).
#[test]
fn ex01_a_reduced_run_keeps_the_fallback_and_discloses_it_on_every_receipt() {
    let sid = "assure-reduced";
    let core = engine("reduced");
    let ev = core.subscribe();
    core.launch_run(spec(sid, "assurance-build-review", true))
        .expect("launch");
    let evs = collect_until(&ev, Duration::from_secs(60), ends(sid));
    assert!(
        evs.iter()
            .any(|e| matches!(e, CoreEvent::SessionCompleted { session } if session == sid)),
        "the reduced run completes: {evs:?}"
    );
    assert_eq!(
        json_of(&evs, "sessionStarted")[0]["assurance"]["mode"],
        "reduced"
    );
    let review = json_of(&evs, "unitDistributed")
        .into_iter()
        .find(|d| d["ord"] == 2)
        .expect("the review was seated");
    assert_eq!(review["distinctnessFallback"], "creator_seat");
    let gates = json_of(&evs, "gateEvaluated");
    let review_gate = gates.iter().find(|g| g["ord"] == 2).expect("review gate");
    let r = &review_gate["assurance"];
    assert_eq!(r["mode"], "reduced", "{r}");
    assert_eq!(r["creator"], "codex");
    assert_eq!(r["evaluator"], "codex");
    let skip = r["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["instrument"] == "distinct_evaluator")
        .unwrap_or_else(|| panic!("distinct_evaluator skipped: {r}"));
    assert_eq!(skip["reason"], "reduced_assurance");
    assert!(gates.iter().all(|g| g["assurance"]["attempt"] == 0));
}

/// A workflow's `required_instruments` IS the contract: one that does not require a distinct
/// evaluator runs a one-seat review without the opt-in (still `full`, still disclosed); an
/// unknown instrument refuses the def at registration.
#[test]
fn the_workflow_declares_its_required_instruments() {
    let sid = "assure-declared";
    let core = engine("declared");
    let ev = core.subscribe();
    core.launch_run(spec(sid, "assurance-judge-only", false))
        .expect("launch");
    let evs = collect_until(&ev, Duration::from_secs(60), ends(sid));
    let started = json_of(&evs, "sessionStarted");
    assert_eq!(
        started[0]["assurance"]["required"],
        serde_json::json!(["judge"])
    );
    assert_eq!(started[0]["assurance"]["mode"], "full");
    assert!(
        evs.iter()
            .any(|e| matches!(e, CoreEvent::SessionCompleted { session } if session == sid)),
        "{evs:?}"
    );
    let err = core
        .register_workflow(
            r#"{"id":"assurance-bad","required_instruments":["vibes"],"phases":[
              {"id":"build","kind":"build","gate":"auto"}]}"#,
        )
        .expect_err("an unknown instrument refuses the def");
    assert!(
        format!("{err:#}").contains("unknown instrument `vibes`"),
        "{err:#}"
    );
}

/// core#1799 (demo critique, train-12 capture-learnings): a full run requires `judge`, and its
/// review gate (a read-only evaluator, no judge due) recorded `ran: [distinct_evaluator]` with
/// nothing in `skipped`, so the required judge was silently absent. Through the real engine on a
/// two-seat build→review run: every gate the judge was not due at says so on its receipt
/// (`judge` skipped, `not_applicable`, with the reason), and nothing holds (no judge was wanted).
/// Red on main: the review gate's `skipped` was empty.
#[test]
fn a_required_judge_that_was_not_due_is_on_the_receipt_with_its_reason() {
    let sid = "assure-judge-not-due";
    let core = engine("judge-not-due");
    let ev = core.subscribe();
    let mut launch = spec(sid, "assurance-build-review", false);
    launch.clis = vec![cli("codex"), cli("claude")];
    core.launch_run(launch).expect("launch");
    let evs = collect_until(&ev, Duration::from_secs(60), ends(sid));
    assert!(
        evs.iter()
            .any(|e| matches!(e, CoreEvent::SessionCompleted { session } if session == sid)),
        "a judge that was not due holds nothing: {evs:?}"
    );
    let gates = json_of(&evs, "gateEvaluated");
    let review = gates
        .iter()
        .find(|g| g["ord"] == 2)
        .unwrap_or_else(|| panic!("review gate: {gates:?}"));
    let r = &review["assurance"];
    assert_eq!(
        r["required"],
        serde_json::json!(["distinct_evaluator", "judge"])
    );
    assert!(
        r["ran"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i == "distinct_evaluator"),
        "{r}"
    );
    let skip = r["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["instrument"] == "judge")
        .unwrap_or_else(|| panic!("the required judge is never silently absent: {r}"));
    assert_eq!(skip["reason"], "not_applicable", "{skip}");
    let detail = skip["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("unit 2 is a") && detail.contains("declares read-only"),
        "{detail}"
    );
    // Every gate of the run, the build's too, accounts for the required judge.
    for g in &gates {
        let a = &g["assurance"];
        let judged = a["ran"].as_array().unwrap().iter().any(|i| i == "judge");
        let skipped = a["skipped"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["instrument"] == "judge");
        assert!(judged || skipped, "gate {}: {a}", g["ord"]);
    }
}

/// Two helpers: the first fails the build, or (`hold`) works on it until the test releases it. The
/// second answers everything, a review included.
struct FirstHelperFails {
    hold: Option<(
        std::sync::mpsc::Sender<()>,
        std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    )>,
}
impl StepRunner for FirstHelperFails {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        let mut out = OkRunner.run_unit(i);
        if i.unit.ord == 1 && i.unit.assigned_cli.as_deref() == Some("helper-a") {
            if let Some((started, release)) = &self.hold {
                let _ = started.send(());
                let _ = release.lock().unwrap().recv();
            }
            out.output = "(cli `helper-a` exited 1) boom".into();
            out.status = StepStatus::Failed;
        }
        out
    }
}

fn two_helpers(sid: &str) -> LaunchSpec {
    let mut s = spec(sid, "assurance-build-review", false);
    s.clis = vec![cli("helper-a"), cli("helper-b")];
    s
}

/// The build ran on `helper-b` after `helper-a`, so both are authors: with confirmations off the
/// run pauses at the review, no author's verdict passes it, no author can be given it, and an
/// approve pauses again instead of completing.
fn assert_build_taken_over_and_review_waits(
    core: &Core,
    ev: &std::sync::mpsc::Receiver<CoreEvent>,
    sid: &str,
) {
    let mut evs = collect_until(ev, Duration::from_secs(30), ends(sid));
    let built = json_of(&evs, "gateEvaluated")
        .into_iter()
        .find(|g| g["ord"] == 1)
        .unwrap_or_else(|| panic!("the build finished on the second helper: {evs:?}"));
    assert_eq!(built["combined"], true, "{built}");
    for round in 0..2 {
        assert!(
            matches!(evs.last(), Some(CoreEvent::AwaitingHuman { ord: 2, gate_kind, .. })
                if gate_kind == "escalation"),
            "round {round}: the run waits at the review: {evs:?}"
        );
        let review = json_of(&evs, "gateEvaluated")
            .into_iter()
            .find(|g| g["ord"] == 2)
            .unwrap_or_else(|| panic!("the review was judged: {evs:?}"));
        assert_eq!(review["combined"], false, "{review}");
        assert_eq!(
            review["denial"]["source"], "same_seat_evaluator",
            "{review}"
        );
        for author in ["helper-a", "helper-b"] {
            assert!(
                core.reassign_unit(sid, 2, Some(author.into())).is_err(),
                "{author} wrote the work"
            );
        }
        if round == 0 {
            core.confirm_gate(
                sid,
                HumanDecision::Approve {
                    amend: None,
                    amend_scope: Default::default(),
                },
            )
            .expect("approve");
            evs = collect_until(ev, Duration::from_secs(30), ends(sid));
        }
    }
}

/// Automatic takeover, two helpers, confirmations off.
#[test]
fn a_failed_build_is_taken_over_and_the_later_review_waits_for_a_decision() {
    let sid = "assure-takeover-auto";
    let core = Core::spawn_with_engine(
        db_path("takeover-auto"),
        Arc::new(NoBallots),
        Arc::new(FirstHelperFails { hold: None }),
    );
    core.register_workflow(BUILD_REVIEW).expect("register");
    let ev = core.subscribe();
    core.launch_run(two_helpers(sid)).expect("launch");
    assert_build_taken_over_and_review_waits(&core, &ev, sid);
}

/// The same run, the build moved by hand while the first helper is still working on it.
#[test]
fn a_build_reassigned_by_hand_leaves_the_later_review_waiting_for_a_decision() {
    let sid = "assure-takeover-hand";
    let (started_tx, started) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let core = Core::spawn_with_engine(
        db_path("takeover-hand"),
        Arc::new(NoBallots),
        Arc::new(FirstHelperFails {
            hold: Some((started_tx, std::sync::Mutex::new(release_rx))),
        }),
    );
    core.register_workflow(BUILD_REVIEW).expect("register");
    let ev = core.subscribe();
    core.launch_run(two_helpers(sid)).expect("launch");
    started
        .recv_timeout(Duration::from_secs(30))
        .expect("the first helper starts the build");
    core.reassign_unit(sid, 1, Some("helper-b".into()))
        .expect("a person may move the build to the only other helper");
    release.send(()).unwrap();
    assert_build_taken_over_and_review_waits(&core, &ev, sid);
}
