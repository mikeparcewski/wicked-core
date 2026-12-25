//! FINDING-014, end to end: a real run through the real actor must leave a durable event trail that
//! survives the run, and `Core::run_events` must read it back.
//!
//! The unit tests in `src/event_log.rs` prove the MECHANISM (a sink records what it is handed). They
//! cannot prove the WIRING — that the actor's 47 emission sites actually reach that sink during a run.
//! That distinction is exactly the failure mode of FINDING-021 and FINDING-024, where a mechanism was
//! correct and simply never invoked, and where every unit test passed while the feature did nothing.
//! So this drives a genuine `launch_run` to completion and then reads the log back through the public
//! API, with NO subscriber attached for the part that matters.
//!
//! Isolation needs no environment variable: the log root is derived from the store path each `Core` is
//! opened with, so pointing a test at a scratch database is all it takes to keep its history out of
//! everyone else's.

use std::sync::Arc;
use std::time::{Duration, Instant};

use wicked_core::{
    Core, CoreEvent, EntityMode, HumanConfirm, HumanDecision, LaunchSpec, SessionStatus, StepInput,
    StepOutput, StepRunner, StepStatus,
};
use wicked_council::types::{Category, Confidence, Dispatcher, InputMode, Vote};
use wicked_council::{AgenticCli, CouncilTask};

/// Point the log root at a scratch dir ONCE for the whole binary, and hand back a per-test subdir for
/// the store.
///
/// A per-test scratch directory to hold that test's store (and therefore its `<store>.events` log).
/// Keyed by pid so concurrent `cargo test` invocations cannot collide, and by name so tests running in
/// parallel threads cannot — no process-global state, nothing to restore.
fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir()
        .join(format!("wicked-core-evlog-e2e-{}", std::process::id()))
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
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

struct FirstOptionDispatcher;
impl Dispatcher for FirstOptionDispatcher {
    fn dispatch(&self, c: &AgenticCli, task: &CouncilTask) -> Option<Vote> {
        Some(Vote {
            cli: c.key.clone(),
            recommendation: task
                .options
                .first()
                .cloned()
                .unwrap_or_else(|| c.key.clone()),
            top_risk: "none".into(),
            change_my_mind: "no".into(),
            disqualifier: None,
            confidence: Confidence::default(),
            provenance: "event-log e2e".into(),
        })
    }
}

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

/// The three-unit plan these tests need. D-11 (core#393): a free-text problem now plans ONE unit,
/// the brief verbatim — the multi-unit shape comes from workflow DATA, so the runs here take a
/// 3-phase def (registered by [`boot`]) instead of the deleted sentence split.
const EVLOG_DEF: &str = r#"{"id":"evlog-3","phases":[
  {"id":"one","kind":"build","gate":"auto"},
  {"id":"two","kind":"build","gate":"auto","depends_on":["one"]},
  {"id":"three","kind":"build","gate":"auto","depends_on":["two"]}]}"#;

/// A `Core` on `db` with the 3-phase def registered (re-registration on a reopened store is
/// judged as authored — idempotent).
fn boot(db: String) -> Core {
    let core = Core::spawn_with_engine(db, Arc::new(FirstOptionDispatcher), Arc::new(OkRunner));
    core.register_workflow(EVLOG_DEF)
        .expect("register the 3-phase def");
    core
}

fn spec(session: &str) -> LaunchSpec {
    LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "Do step one. Do step two. Do step three".into(),
        session_id: session.into(),
        clis: vec![cli("a")],
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        entity_mode: EntityMode::Shared,
        workflow: Some("evlog-3".into()),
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

/// The events that end a run's history: the last thing `finalize_run`, a failure or a cancel emits.
const TERMINAL_EVENTS: [&str; 3] = ["sessionCompleted", "sessionFailed", "runCancelled"];

/// Block until the run is over, polling the store and the log rather than the event stream — the
/// whole point is that this test does not depend on a live subscriber. Returns the run's history.
///
/// A terminal STATUS is not enough (core#1987, core#2035): the read model answers mid-command once
/// the actor stays busy past its quiet budget (core#1390), and `finalize_run` stores `Completed`,
/// then runs the run's terminal cleanup, then emits `sessionCompleted`. On a slow runner a read
/// taken as soon as the status turns is one event short. So this also waits for the terminal
/// event itself to be in the log.
fn wait_terminal(core: &Core, session: &str) -> Vec<serde_json::Value> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut status_terminal = false;
    while Instant::now() < deadline {
        if !status_terminal {
            if let Ok(views) = core.sessions_detail() {
                if let Some(v) = views.iter().find(|v| v.session.id == session) {
                    let s = format!("{:?}", v.session.status);
                    status_terminal =
                        s.contains("Completed") || s.contains("Failed") || s.contains("Cancelled");
                }
            }
        }
        if status_terminal {
            let events = core.run_events(session).unwrap();
            if events
                .iter()
                .any(|e| TERMINAL_EVENTS.contains(&e["type"].as_str().unwrap_or("")))
            {
                return events;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let types: Vec<String> = core
        .run_events(session)
        .unwrap()
        .iter()
        .filter_map(|e| e["type"].as_str().map(str::to_string))
        .collect();
    panic!(
        "run `{session}` did not end in 20s (status terminal: {status_terminal}; logged: {types:?})"
    );
}

/// The `type` of each event, in order.
fn types_of(events: &[serde_json::Value]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| e["type"].as_str().map(str::to_string))
        .collect()
}

/// What a live subscriber received for `session`, as JSON, in order: everything up to and including
/// the run's terminal event, then whatever follows it within 200 ms.
///
/// The terminal event being in the LOG says nothing about the subscriber (core#2040 review):
/// `EventSink::emit` hands the record to the background writer first and only then fans it out, so
/// the actor can be descheduled in between while the writer makes the record readable. So this
/// waits on the subscriber's own copy of the terminal event, with a 20 s bound.
fn live_events(rx: &std::sync::mpsc::Receiver<CoreEvent>, session: &str) -> Vec<serde_json::Value> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut seen: Vec<serde_json::Value> = Vec::new();
    let mut ended = false;
    loop {
        let wait = if ended {
            Duration::from_millis(200)
        } else {
            match deadline.checked_duration_since(Instant::now()) {
                Some(left) => left,
                None => panic!(
                    "the subscriber never received `{session}`'s terminal event in 20s: {:?}",
                    types_of(&seen)
                ),
            }
        };
        let ev = match rx.recv_timeout(wait) {
            Ok(ev) => ev,
            Err(_) if ended => return seen,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => panic!(
                "the subscriber was dropped before `{session}` ended: {:?}",
                types_of(&seen)
            ),
        };
        let json = ev.to_json();
        if json.get("session").and_then(|v| v.as_str()) != Some(session) {
            continue;
        }
        ended |= TERMINAL_EVENTS.contains(&json["type"].as_str().unwrap_or(""));
        seen.push(json);
    }
}

/// Poll until `session` reports `want`, naming the last-seen status on timeout so a stalled run and a
/// merely slow one are distinguishable.
fn wait_status(core: &Core, session: &str, want: SessionStatus) {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut last: Option<SessionStatus> = None;
    while Instant::now() < deadline {
        if let Ok(views) = core.sessions_detail() {
            if let Some(v) = views.iter().find(|v| v.session.id == session) {
                if v.session.status == want {
                    return;
                }
                last = Some(v.session.status);
            }
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    panic!("run `{session}` did not reach {want:?} in 20s (last observed {last:?})");
}

/// The finding, stated as a test: run with NOBODY listening, then read the history back afterwards.
///
/// Under the old fanout-only `emit` this returned an empty vec — events were cloned to zero
/// subscribers and dropped, which is why an evidence bundle assembled after the fact had to re-derive
/// pseudo-events from unit records and shipped 6 invented entries for a 49-event run.
#[test]
fn a_run_with_no_subscriber_still_has_a_readable_event_history_afterwards() {
    let home = scratch("unwatched");
    let db = home.join("estate.db").to_str().unwrap().to_string();
    let core = boot(db);

    // Deliberately NO core.subscribe() before the run.
    core.launch_run(spec("evlog-unwatched")).expect("launch");
    wait_terminal(&core, "evlog-unwatched");

    let events = core.run_events("evlog-unwatched").unwrap();
    assert!(
        events.len() >= 5,
        "an unwatched run must still leave a real trail, got {}: {events:#?}",
        events.len()
    );

    // Every record carries the envelope an evidence reader depends on.
    for e in &events {
        assert!(
            e.get("type").and_then(|v| v.as_str()).is_some(),
            "every record is tagged: {e}"
        );
        assert_eq!(
            e.get("session").and_then(|v| v.as_str()),
            Some("evlog-unwatched"),
            "every record is attributed to this run: {e}"
        );
        assert!(
            e.get("ts").and_then(|v| v.as_u64()).unwrap_or(0) > 1_600_000_000_000,
            "capture-time epoch millis — nothing in the domain model carries a time value to \
             recover this from later: {e}"
        );
        assert!(e.get("seq").and_then(|v| v.as_u64()).is_some(), "{e}");
    }

    // Ordered, and ordered by the envelope rather than by luck of file order.
    let seqs: Vec<u64> = events
        .iter()
        .map(|e| e["seq"].as_u64().unwrap())
        .collect::<Vec<_>>();
    let mut sorted = seqs.clone();
    sorted.sort_unstable();
    assert_eq!(seqs, sorted, "read back in emission order");

    // The lifecycle skeleton a bundle actually reports on must be present by NAME. These are the
    // names core itself emits (`CoreEvent::to_json`) — the same strings `/ws` carries — so a bundle
    // built on this can no longer invent its own vocabulary the way `routingDecided` was invented.
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    for required in ["sessionStarted", "unitPlanned", "unitExecuting", "unitDone"] {
        assert!(
            types.contains(&required),
            "`{required}` missing from the recorded history: {types:?}"
        );
    }
    assert!(
        types.iter().filter(|t| **t == "unitPlanned").count() >= 2,
        "one record per planned unit, not one summary row: {types:?}"
    );
}

/// Two runs on one core must not contaminate each other's history — the isolation property that the
/// corpus campaign's cross-org leakage test rests on, asserted at the evidence layer.
#[test]
fn concurrent_runs_do_not_contaminate_each_others_history() {
    let home = scratch("isolation");
    let db = home.join("estate.db").to_str().unwrap().to_string();
    let core = boot(db);

    core.launch_run(spec("evlog-org-a")).expect("launch a");
    core.launch_run(spec("evlog-org-b")).expect("launch b");
    wait_terminal(&core, "evlog-org-a");
    wait_terminal(&core, "evlog-org-b");

    let a = core.run_events("evlog-org-a").unwrap();
    let b = core.run_events("evlog-org-b").unwrap();
    assert!(!a.is_empty() && !b.is_empty(), "both runs recorded");
    for (id, evs) in [("evlog-org-a", &a), ("evlog-org-b", &b)] {
        for e in evs.iter() {
            assert_eq!(
                e["session"].as_str(),
                Some(id),
                "run `{id}`'s log contains only its own events: {e}"
            );
        }
    }
    assert!(
        core.run_events("evlog-never-launched").unwrap().is_empty(),
        "an unknown run reads as an empty history, not an error and not someone else's"
    );
}

/// The log and the live stream must agree. If they could drift, an operator watching a run and an
/// auditor reading it afterwards would be looking at two different accounts of the same events —
/// which is the divergence that let the daemon coin `routingDecided` for something core never called
/// that. One mapping ([`CoreEvent::to_json`]) now feeds both, and this pins that.
#[test]
fn the_recorded_history_matches_what_the_live_stream_carried() {
    let home = scratch("agreement");
    let db = home.join("estate.db").to_str().unwrap().to_string();
    let core = boot(db);

    let rx = core.subscribe();
    core.launch_run(spec("evlog-agree")).expect("launch");
    wait_terminal(&core, "evlog-agree");

    // Collect what the socket saw, using the same exclusions the log applies.
    let mut live: Vec<String> = Vec::new();
    for json in live_events(&rx, "evlog-agree") {
        let Some(ty) = json.get("type").and_then(|v| v.as_str()) else {
            continue;
        };
        if matches!(
            ty,
            "cliOutputDelta" | "chatDelta" | "terminalOutput" | "heartbeat"
        ) {
            continue;
        }
        live.push(ty.to_string());
    }

    let logged: Vec<String> = core
        .run_events("evlog-agree")
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap().to_string())
        .collect();

    assert!(!live.is_empty(), "the subscriber saw something");
    assert_eq!(
        logged, live,
        "the durable history and the live stream must be the same events in the same order — \
         same names, no re-derivation, no invented types"
    );
}

/// A run's history has to outlive the process that produced it. This is the difference between a log
/// and a buffer, and the reason an in-memory ring was rejected: an evidence packet is normally
/// assembled long after the daemon that ran the work has restarted.
#[test]
fn history_survives_the_core_that_wrote_it() {
    let home = scratch("restart");
    let db = home.join("estate.db").to_str().unwrap().to_string();

    let before = {
        let core = boot(db.clone());
        core.launch_run(spec("evlog-restart")).expect("launch");
        // (core#2035) The history as it stands once the run's terminal event is logged, not when
        // its status first reads terminal: that earlier read could be one event short.
        wait_terminal(&core, "evlog-restart")
        // `core` drops here — actor thread torn down, subscribers gone.
    };
    assert!(!before.is_empty());
    assert_eq!(
        types_of(&before).last().map(String::as_str),
        Some("sessionCompleted"),
        "the run's history ends with its completion: {:?}",
        types_of(&before)
    );

    let core2 = boot(db);
    let after = core2.run_events("evlog-restart").unwrap();
    assert_eq!(
        after.len(),
        before.len(),
        "a fresh Core reads the prior Core's complete history (before: {:?}; after: {:?})",
        types_of(&before),
        types_of(&after)
    );
    assert_eq!(
        after.iter().map(|e| e["seq"].clone()).collect::<Vec<_>>(),
        before.iter().map(|e| e["seq"].clone()).collect::<Vec<_>>(),
        "and in the same order"
    );
}

/// Streaming chunks must not be in the durable history. Not a nicety: a long run emits deltas by the
/// thousand, and letting them in would bury the lifecycle events an evidence packet is made of (and
/// balloon the file) while adding nothing — the content is already persisted as captured work output.
#[test]
fn streamed_output_chunks_are_kept_out_of_the_durable_history() {
    let home = scratch("nodeltas");
    let db = home.join("estate.db").to_str().unwrap().to_string();
    let core = boot(db);

    core.launch_run(spec("evlog-nodeltas")).expect("launch");
    wait_terminal(&core, "evlog-nodeltas");

    let types: Vec<String> = core
        .run_events("evlog-nodeltas")
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap().to_string())
        .collect();
    assert!(
        !types.iter().any(|t| t == "cliOutputDelta"),
        "chunk events excluded: {types:?}"
    );
    assert!(
        types.iter().any(|t| t == "unitDone"),
        "while real lifecycle events are kept: {types:?}"
    );
}

/// Guard against the regression that would make all of the above vacuous: a `CoreEvent` that reaches
/// a subscriber but not the log. Both go through one `EventSink::emit`, so the only way to reintroduce
/// the gap is a second emission path — which this catches by comparing the *set* of run-scoped types
/// seen live against those recorded, over a run that exercises planning, routing, execution and
/// completion.
#[test]
fn no_event_reaches_a_subscriber_without_also_reaching_the_log() {
    let home = scratch("nogap");
    let db = home.join("estate.db").to_str().unwrap().to_string();
    let core = boot(db);

    let rx = core.subscribe();
    core.launch_run(spec("evlog-nogap")).expect("launch");
    wait_terminal(&core, "evlog-nogap");

    let mut live: std::collections::BTreeSet<String> = Default::default();
    for j in live_events(&rx, "evlog-nogap") {
        let Some(ty) = j.get("type").and_then(|v| v.as_str()) else {
            continue;
        };
        if matches!(
            ty,
            "cliOutputDelta" | "chatDelta" | "terminalOutput" | "heartbeat"
        ) {
            continue;
        }
        live.insert(ty.to_string());
    }
    let logged: std::collections::BTreeSet<String> = core
        .run_events("evlog-nogap")
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap().to_string())
        .collect();

    let missing: Vec<&String> = live.difference(&logged).collect();
    assert!(
        missing.is_empty(),
        "these event types were fanned out live but never recorded — a second emission path has \
         been introduced that bypasses the durable log: {missing:?}"
    );
}

/// Sanity: `CoreEvent::to_json` is reachable from outside core. It has to be public for the daemon to
/// name events the same way core does; if it were private the crew side would be pushed straight back
/// into inventing its own vocabulary.
#[test]
fn to_json_is_part_of_the_public_surface() {
    let j = CoreEvent::SessionCompleted {
        session: "s".into(),
    }
    .to_json();
    assert_eq!(j["type"], "sessionCompleted");
    assert_eq!(j["session"], "s");
}

// ── core#408: `seq` across a REAL daemon restart ─────────────────────────────────────────────

/// The run the restart pair below drives — one constant so parent and child cannot drift.
const RESTART_RUN: &str = "evlog-restart-seq";
/// Set by the parent on the re-executed child: the store to open. Absent ⇒ the child test is a
/// no-op (it is also collected as an ordinary test of this binary).
const RESTART_CHILD_DB: &str = "WICKED_CORE_EVLOG_E2E_RESTART_DB";
const RESTART_CHILD_TEST: &str = "seq_restart_child_approves_the_gate_in_a_fresh_process";

/// core#408, end to end and across a REAL process boundary. The finding was found live: a run
/// paused at a gate, the daemon restarted, the operator approved, and the resumed run's events came
/// back with `seq` starting at 0 again — sorted ahead of the pre-restart history, so the tail of
/// `GET /runs/:id/events` stayed the stale `awaitingHuman` while the run had moved on.
///
/// A second `Core` in THIS process cannot reproduce that: the counter is process-wide and never
/// restarts inside one binary. So the second half runs in a second PROCESS — this test binary
/// re-executed with a filter for `seq_restart_child_approves_the_gate_in_a_fresh_process` — whose
/// counter genuinely starts at 0, exactly like the restarted daemon's. The child approves the gate
/// and finishes the run; the parent then reads the whole history back through the public API and
/// checks what consumers rely on: strictly increasing `seq`, the pre-restart prefix untouched, the
/// tail the latest event, and the boundary marked once.
#[test]
fn seq_stays_monotonic_across_a_real_process_restart() {
    let home = scratch("restart-seq");
    let db = home.join("estate.db").to_str().unwrap().to_string();

    // Process one: run up to the gate before unit 2, then go away with the run paused.
    let before = {
        let core = boot(db.clone());
        let mut s = spec(RESTART_RUN);
        s.human_confirm = HumanConfirm::Before(2);
        core.launch_run(s).expect("launch");
        wait_status(&core, RESTART_RUN, SessionStatus::AwaitingHuman);
        core.run_events(RESTART_RUN).unwrap()
    };
    assert!(
        before.iter().any(|e| e["type"] == "awaitingHuman"),
        "the run paused at the gate: {before:#?}"
    );
    let seq = |e: &serde_json::Value| e["seq"].as_u64().expect("every record carries seq");
    let max_before = before.iter().map(seq).max().unwrap();

    // Process two: a fresh binary, counter at 0, over the same store — the restarted daemon.
    let out = std::process::Command::new(std::env::current_exe().expect("test binary path"))
        .arg("--exact")
        .arg(RESTART_CHILD_TEST)
        .env(RESTART_CHILD_DB, &db)
        .output()
        .expect("re-execute this test binary");
    // Exit status only — libtest's human-readable summary is not a stable API (Copilot on #420).
    // Whether the child actually did the work is asserted below on the history it left behind.
    assert!(
        out.status.success(),
        "the restarted process must approve the gate and finish the run\n--- stdout\n{}\n\
         --- stderr\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // Read back through the public API — the path crew's `GET /runs/:id/events` takes.
    let core = boot(db);
    let after = core.run_events(RESTART_RUN).unwrap();
    assert!(
        after.len() > before.len(),
        "the resumed run recorded more history — if it did not, the child ran no test (did the \
         `--exact` filter still name `{RESTART_CHILD_TEST}`?): {after:#?}"
    );

    // The pre-restart history is untouched and still comes first.
    assert_eq!(
        after[..before.len()].iter().map(seq).collect::<Vec<_>>(),
        before.iter().map(seq).collect::<Vec<_>>(),
        "the prefix is the pre-restart history, in place"
    );
    // One strictly increasing order across the boundary — nothing process two wrote sorts into the
    // history process one wrote.
    let seqs: Vec<u64> = after.iter().map(seq).collect();
    assert!(
        seqs.windows(2).all(|w| w[0] < w[1]),
        "seq is strictly increasing across the restart: {seqs:?}"
    );
    assert!(
        seqs[before.len()] > max_before,
        "process two continued from the persisted max ({max_before}), not from 0: {seqs:?}"
    );

    // Pause → approval → completion, in that order, and the tail is no longer the stale prompt.
    let types: Vec<&str> = after.iter().map(|e| e["type"].as_str().unwrap()).collect();
    let paused = types.iter().position(|t| *t == "awaitingHuman").unwrap();
    let resumed = types
        .iter()
        .position(|t| *t == "resumed")
        .expect("the approval was recorded");
    let completed = types
        .iter()
        .position(|t| *t == "sessionCompleted")
        .unwrap_or_else(|| panic!("the run finished: {types:?}"));
    assert!(
        paused < resumed && resumed < completed,
        "pause, then approval, then completion: {types:?}"
    );
    assert!(
        resumed >= before.len(),
        "the approval happened in process two"
    );
    assert_ne!(
        types.last().copied(),
        Some("awaitingHuman"),
        "the tail is the latest event, not the pre-restart gate prompt: {types:?}"
    );

    // The boundary is marked exactly once, on the first record process two wrote.
    let marked: Vec<usize> = after
        .iter()
        .enumerate()
        .filter(|(_, e)| e.get("daemonRestarted").is_some())
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        marked,
        vec![before.len()],
        "`daemonRestarted: true` on the first post-restart record only: {after:#?}"
    );
    assert_eq!(
        after[before.len()]["daemonRestarted"],
        serde_json::json!(true)
    );
}

/// The second process of `seq_stays_monotonic_across_a_real_process_restart`. As an ordinary test
/// of this binary it does nothing; re-executed by the parent with the store path in
/// `WICKED_CORE_EVLOG_E2E_RESTART_DB`, it plays the restarted daemon: open the same store with a
/// counter at 0, approve the gate the run is paused at, and finish the run.
#[test]
fn seq_restart_child_approves_the_gate_in_a_fresh_process() {
    let Ok(db) = std::env::var(RESTART_CHILD_DB) else {
        return;
    };
    let core = boot(db);
    let status = core
        .confirm_gate(
            RESTART_RUN,
            HumanDecision::Approve {
                amend: None,
                amend_scope: Default::default(),
            },
        )
        .expect("approve the gate after the restart");
    assert_eq!(status, SessionStatus::Executing);
    // `wait_terminal` waits for the run's terminal event in the log, not only its status, so this
    // process cannot exit before `sessionCompleted` is written (core#1987).
    let types = types_of(&wait_terminal(&core, RESTART_RUN));
    assert!(
        types.iter().any(|t| t == "sessionCompleted"),
        "the run completed: {types:?}"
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
