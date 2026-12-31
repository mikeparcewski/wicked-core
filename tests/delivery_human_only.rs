//! Through the REAL engine: while delivery approval is required (the
//! installation default), an approve at the in-run `deliver` gate is accepted only when the caller
//! vouches that a PERSON answered (`Core::confirm_gate_by(.., answered_by_human: true)`, napi
//! `confirmGate(.., answeredByHuman)`). Every other caller (an agent, system or plugin token, the
//! older entry points that say nothing) is refused `DELIVERY_HUMAN_REQUIRED:` before the gate row
//! resolves, and the gate holds. Covered entry points: the approve command, resume, and a restart
//! on the same store. Earlier decisions and their records are not touched. With the approval
//! switched off by an administrator, nothing changes (no broad policy change).
//!
//! Nothing stubbed but the seat (the plan is tool-only) and the remote: the deliver phase is a
//! local bash script that counts its own runs in a file. Nothing leaves the machine.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use wicked_core::{
    AmendScope, Core, CoreEvent, EntityMode, HumanConfirm, HumanDecision, InteractionStatus,
    LaunchSpec, RepoSpec, SessionStatus, StepInput, StepOutput, StepRunner, StepStatus,
};
use wicked_council::types::{Confidence, Dispatcher, Vote};
use wicked_council::{AgenticCli, CouncilTask};

#[ctor::ctor(unsafe)]
fn arm_hermetic_emit_spool() {
    wicked_apps_core::emit::hermetic_test_spool();
}

struct IdleDispatcher;
impl Dispatcher for IdleDispatcher {
    fn dispatch(&self, c: &AgenticCli, _: &CouncilTask) -> Option<Vote> {
        Some(Vote {
            cli: c.key.clone(),
            recommendation: "1".into(),
            top_risk: "none".into(),
            change_my_mind: "no".into(),
            disqualifier: None,
            confidence: Confidence::default(),
            provenance: "test".into(),
        })
    }
}

struct IdleRunner;
impl StepRunner for IdleRunner {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        StepOutput {
            run_id: i.run_id.clone(),
            unit_ix: i.unit_ix,
            attempt: i.attempt,
            output: "no agent unit in this plan".into(),
            status: StepStatus::Ok,
            usage: None,
            files: vec![],
            tools: Vec::new(),
            governed: false,
        }
    }
}

const ADMIN: &str = "fixture-admin";
const WAIT: Duration = Duration::from_secs(120);

fn fixture_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wicked-core-dho-{name}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn git(cwd: &Path, args: &[&str]) {
    // spawn-audit: test-only — a local git fixture; no remote of any kind.
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

fn make_repo(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main", "."]);
    git(dir, &["config", "user.email", "t@example.invalid"]);
    git(dir, &["config", "user.name", "t"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    std::fs::write(dir.join("README.md"), "hello\n").unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", "init"]);
    dir.to_path_buf()
}

fn open_core(root: &Path) -> Core {
    let db = root.join("estate.db").to_str().unwrap().to_string();
    Core::spawn_with_engine(db, Arc::new(IdleDispatcher), Arc::new(IdleRunner))
}

/// A one-phase def: its only phase is a `deliver` Tool unit that appends one line to `count` per
/// run (the stand-in for a push) and prints a PR-shaped URL. Local only.
fn deliver_def(id: &str, count: &Path) -> String {
    let script = format!(
        "echo run >> '{}'; echo 'deliver: pushed (fixture, local only)'; \
         echo https://example.invalid/o/r/pull/7",
        count.display()
    );
    serde_json::json!({
        "id": id,
        "phases": [
            { "id": "deliver", "kind": "build",
              "executor": { "type": "tool", "cmd": ["bash", "-lc", script] } }
        ]
    })
    .to_string()
}

fn spec(session_id: &str, workflow: &str, repo_ref: &str, auto_deliver: bool) -> LaunchSpec {
    LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: format!("deliver human only: {session_id}"),
        clis: Vec::new(),
        entity_mode: EntityMode::Shared,
        session_id: session_id.into(),
        human_confirm: HumanConfirm::None,
        auto_deliver,
        repo_ref: Some(repo_ref.to_string()),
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

fn approve() -> HumanDecision {
    HumanDecision::Approve {
        amend: None,
        amend_scope: AmendScope::default(),
    }
}

fn drain_until(
    events: &std::sync::mpsc::Receiver<CoreEvent>,
    stop: impl Fn(&CoreEvent) -> bool,
) -> Vec<CoreEvent> {
    let mut out = Vec::new();
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        match events.recv_timeout(Duration::from_millis(250)) {
            Ok(ev) => {
                let done = stop(&ev);
                out.push(ev);
                if done {
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    out
}

/// Whatever arrives within `quiet`: used to show that nothing was dispatched after a refusal.
fn drain_for(events: &std::sync::mpsc::Receiver<CoreEvent>, quiet: Duration) -> Vec<CoreEvent> {
    let mut out = Vec::new();
    let deadline = Instant::now() + quiet;
    while Instant::now() < deadline {
        if let Ok(ev) = events.recv_timeout(Duration::from_millis(100)) {
            out.push(ev);
        }
    }
    out
}

/// After an accepted approval: to the end of the run, or the next gate it parks at (under a
/// sandbox that cannot arm the engine's pre-run checks, a deliver unit parks at `escalation`).
fn settle(events: &std::sync::mpsc::Receiver<CoreEvent>, sid: &str) -> Vec<CoreEvent> {
    drain_until(events, |ev| {
        is_terminal(ev, sid)
            || matches!(ev, CoreEvent::AwaitingHuman { session, .. } if session == sid)
    })
}

fn is_terminal(ev: &CoreEvent, sid: &str) -> bool {
    matches!(ev, CoreEvent::SessionCompleted { session } if session == sid)
        || matches!(ev, CoreEvent::SessionFailed { session, .. } if session == sid)
        || matches!(ev, CoreEvent::RunCancelled { session, .. } if session == sid)
}

fn deliver_gate_of(evs: &[CoreEvent], sid: &str) -> Option<u32> {
    evs.iter().find_map(|ev| match ev {
        CoreEvent::AwaitingHuman {
            session,
            gate_kind,
            gate_seq,
            ..
        } if session == sid && gate_kind == "deliver" => Some(*gate_seq),
        _ => None,
    })
}

fn dispatched(evs: &[CoreEvent], sid: &str) -> usize {
    evs.iter()
        .filter(|ev| matches!(ev, CoreEvent::UnitDispatched { session, .. } if session == sid))
        .count()
}

fn runs_of(count: &Path) -> usize {
    std::fs::read_to_string(count)
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

/// The one open gate row of `sid`: (kind, gate_seq, answered?).
fn open_gate(core: &Core, sid: &str) -> Vec<(Option<String>, u32, Option<String>)> {
    core.interaction_requests(Some(sid), Some(InteractionStatus::Open))
        .expect("a read model")
        .into_iter()
        .map(|r| (r.gate_kind, r.gate_seq, r.answer))
        .collect()
}

fn status(core: &Core, sid: &str) -> SessionStatus {
    core.session_detail(sid).unwrap().unwrap().session.status
}

fn approved(core: &Core, sid: &str) -> Option<bool> {
    core.session_detail(sid)
        .unwrap()
        .unwrap()
        .session
        .assurance
        .delivery_decision
        .map(|d| d.approved)
}

/// Every refusal a non-person answer can take at the deliver gate, through each entry point.
fn assert_non_person_refused(core: &Core, sid: &str, gate_seq: u32) {
    let ord = core
        .interaction_requests(Some(sid), Some(InteractionStatus::Open))
        .expect("a read model")
        .into_iter()
        .find_map(|r| r.ord);
    let expect = Some(wicked_core::GateExpect {
        ord,
        plan_rev: None,
        gate_seq: Some(gate_seq),
    });
    let attempts: Vec<(&str, anyhow::Result<SessionStatus>)> = vec![
        // The older entry points say nothing about a person: fail closed.
        ("confirm_gate", core.confirm_gate(sid, approve())),
        (
            "confirm_gate_as agent",
            core.confirm_gate_as(sid, approve(), Some("agent:coordinator".into())),
        ),
        (
            "confirm_gate_expecting system",
            core.confirm_gate_expecting(sid, approve(), Some("system:scheduler".into()), expect),
        ),
        // An operator-trust worker or system credential: the caller does not vouch for a person.
        (
            "confirm_gate_by operator-trust agent",
            core.confirm_gate_by(sid, approve(), Some("operator".into()), expect, false),
        ),
    ];
    for (via, res) in attempts {
        let err = res.expect_err(via).to_string();
        assert!(err.starts_with("DELIVERY_HUMAN_REQUIRED:"), "{via}: {err}");
    }
    assert_eq!(status(core, sid), SessionStatus::AwaitingHuman);
    assert_eq!(
        open_gate(core, sid),
        vec![(Some("deliver".into()), gate_seq, None)],
        "the same opening stays open and unanswered"
    );
    assert_eq!(
        approved(core, sid),
        Some(false),
        "no approval was installed"
    );
}

struct Fx {
    root: PathBuf,
    repo_ref: String,
    count: PathBuf,
    core: Core,
}

fn fixture(name: &str) -> Fx {
    let root = fixture_root(name);
    let repo = make_repo(&root.join("repo"));
    let count = root.join("deliver-runs");
    let core = open_core(&root);
    let entry = core
        .register_repo(RepoSpec {
            name: "dho".into(),
            root_path: repo.to_str().unwrap().into(),
            registered_at: 1,
            git_url: None,
            repo_key: None,
        })
        .expect("register");
    core.register_workflow(deliver_def("dho-deliver", &count))
        .expect("register def");
    Fx {
        root,
        repo_ref: entry.id,
        count,
        core,
    }
}

fn launch_to_gate(
    fx: &Fx,
    events: &std::sync::mpsc::Receiver<CoreEvent>,
    sid: &str,
    auto: bool,
) -> u32 {
    fx.core
        .launch_run(spec(sid, "dho-deliver", &fx.repo_ref, auto))
        .expect("launch");
    let evs = drain_until(events, |ev| {
        matches!(ev, CoreEvent::AwaitingHuman { session, .. } if session == sid)
            || is_terminal(ev, sid)
    });
    let seq = deliver_gate_of(&evs, sid).unwrap_or_else(|| panic!("a deliver gate: {evs:?}"));
    assert_eq!(
        dispatched(&evs, sid),
        0,
        "nothing dispatched before approval"
    );
    seq
}

#[test]
fn capability_is_named_for_the_host_probe() {
    assert!(wicked_core::ENGINE_CAPABILITIES.contains(&wicked_core::HUMAN_ONLY_DELIVERY));
    assert_eq!(wicked_core::HUMAN_ONLY_DELIVERY, "human_only_delivery");
}

#[test]
fn non_person_approvals_are_refused_and_a_person_delivers_exactly_once() {
    let fx = fixture("once");
    assert!(fx.core.delivery_approval().unwrap().required, "the default");
    let events = fx.core.subscribe();
    let sid = "dho-once";
    // `auto_deliver` on, like crew's `deliverGate: 'auto'`: the required approval opens the gate.
    let seq = launch_to_gate(&fx, &events, sid, true);
    assert_non_person_refused(&fx.core, sid, seq);
    assert_eq!(
        dispatched(&drain_for(&events, Duration::from_secs(2)), sid),
        0
    );
    assert_eq!(runs_of(&fx.count), 0, "nothing delivered");

    // A person (authenticated human operator, or the local single-user trusted mode's operator:
    // the host vouches either way) approves: accepted once.
    let expect = Some(wicked_core::GateExpect {
        ord: Some(1),
        plan_rev: None,
        gate_seq: Some(seq),
    });
    fx.core
        .confirm_gate_by(sid, approve(), Some("operator".into()), expect, true)
        .expect("a person's approval");
    let second = fx
        .core
        .confirm_gate_by(sid, approve(), Some("operator".into()), expect, true);
    assert!(second.is_err(), "the opening was spent: {second:?}");
    let evs = settle(&events, sid);
    assert_eq!(
        dispatched(&evs, sid),
        1,
        "the deliver unit ran once: {evs:?}"
    );
    assert!(runs_of(&fx.count) <= 1, "never twice");
    // Nothing more: no second dispatch of the deliver unit afterwards.
    assert_eq!(
        dispatched(&drain_for(&events, Duration::from_secs(2)), sid),
        0
    );
    assert!(
        deliver_gate_of(&evs, sid).is_none(),
        "the spent approval re-opened no deliver gate: {evs:?}"
    );
    eprintln!(
        "delivery_human_only: person approval dispatched once; deliver script runs = {} \
         (0 means the engine's own pre-run checks refused under this host's sandbox)",
        runs_of(&fx.count)
    );
    let _ = fx.core.shutdown(Duration::from_secs(10));
    let _ = std::fs::remove_dir_all(&fx.root);
}

#[test]
fn resume_never_accepts_a_non_person_approval() {
    let fx = fixture("resume");
    let events = fx.core.subscribe();
    let sid = "dho-resume";
    let seq = launch_to_gate(&fx, &events, sid, true);
    assert_non_person_refused(&fx.core, sid, seq);
    // Resume of the held run: it re-reaches the deliver boundary and holds there.
    let resumed = fx.core.resume_run(sid).expect("resume");
    assert_eq!(resumed, SessionStatus::AwaitingHuman);
    let evs = drain_for(&events, Duration::from_secs(2));
    assert_eq!(
        dispatched(&evs, sid),
        0,
        "resume dispatched nothing: {evs:?}"
    );
    let open = open_gate(&fx.core, sid);
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].0.as_deref(), Some("deliver"));
    let seq_after = open[0].1;
    assert_non_person_refused(&fx.core, sid, seq_after);
    assert_eq!(
        fx.core.resume_run(sid).unwrap(),
        SessionStatus::AwaitingHuman
    );
    // Separate the second resume's hold from the result of the following human answer.
    let resumed_events = drain_for(&events, Duration::from_secs(1));
    assert_eq!(dispatched(&resumed_events, sid), 0);
    assert_eq!(runs_of(&fx.count), 0);
    let seq_now = open_gate(&fx.core, sid)[0].1;
    assert_eq!(deliver_gate_of(&resumed_events, sid), Some(seq_now));
    fx.core
        .confirm_gate_by(
            sid,
            approve(),
            Some("operator".into()),
            Some(wicked_core::GateExpect {
                ord: Some(1),
                plan_rev: None,
                gate_seq: Some(seq_now),
            }),
            true,
        )
        .expect("a person approves after the resumes");
    let evs = settle(&events, sid);
    assert_eq!(dispatched(&evs, sid), 1);
    let _ = fx.core.shutdown(Duration::from_secs(10));
    let _ = std::fs::remove_dir_all(&fx.root);
}

#[test]
fn after_restart_the_pending_gate_is_still_person_only_and_records_are_unchanged() {
    let mut fx = fixture("restart");
    let events = fx.core.subscribe();
    // An earlier job a person delivered, and a declined one: decisions that must survive as-is.
    let done = "dho-restart-done";
    let seq = launch_to_gate(&fx, &events, done, true);
    fx.core
        .confirm_gate_by(
            done,
            approve(),
            Some("operator".into()),
            Some(wicked_core::GateExpect {
                ord: Some(1),
                plan_rev: None,
                gate_seq: Some(seq),
            }),
            true,
        )
        .unwrap();
    let _ = settle(&events, done);
    let declined = "dho-restart-declined";
    launch_to_gate(&fx, &events, declined, true);
    fx.core
        .confirm_gate_as(declined, HumanDecision::Reject, Some("operator".into()))
        .unwrap();
    let _ = settle(&events, declined);
    let pending = "dho-restart-pending";
    let seq = launch_to_gate(&fx, &events, pending, true);
    assert_non_person_refused(&fx.core, pending, seq);

    let snapshot = |core: &Core| {
        let rows = core.interaction_requests(None, None).unwrap();
        let runs: Vec<String> = [done, declined]
            .iter()
            .map(|id| format!("{:?}", core.session_detail(id).unwrap().unwrap().session))
            .collect();
        (rows, runs, core.delivery_approval().unwrap())
    };
    let before = snapshot(&fx.core);
    let done_status = status(&fx.core, done);
    let declined_status = status(&fx.core, declined);
    let runs_before = runs_of(&fx.count);
    drop(events);

    assert!(fx.core.shutdown(Duration::from_secs(10)));
    fx.core = open_core(&fx.root);
    let after = snapshot(&fx.core);
    assert_eq!(
        before.0, after.0,
        "every gate row, answered or open, is unchanged"
    );
    assert_eq!(before.1, after.1, "earlier decisions are unchanged");
    assert_eq!(
        before.2, after.2,
        "the setting is unchanged (still required)"
    );
    assert!(after.2.required);
    assert_eq!(status(&fx.core, done), done_status);
    assert_eq!(status(&fx.core, declined), declined_status);

    // The pending gate is still the same opening, and still person-only.
    let events = fx.core.subscribe();
    assert_non_person_refused(&fx.core, pending, seq);
    assert_eq!(
        dispatched(&drain_for(&events, Duration::from_secs(2)), pending),
        0
    );
    assert_eq!(
        runs_of(&fx.count),
        runs_before,
        "nothing delivered across the restart"
    );
    // The refusals wrote nothing: the rows are still the restart snapshot.
    assert_eq!(snapshot(&fx.core).0, after.0);
    // A declined job cannot be approved back to life, by anyone.
    assert!(fx
        .core
        .confirm_gate_by(declined, approve(), Some("operator".into()), None, true)
        .is_err());

    // A second restart, then a person approves the held gate once.
    assert!(fx.core.shutdown(Duration::from_secs(10)));
    fx.core = open_core(&fx.root);
    let events = fx.core.subscribe();
    assert_non_person_refused(&fx.core, pending, seq);
    fx.core
        .confirm_gate_by(
            pending,
            approve(),
            Some("operator".into()),
            Some(wicked_core::GateExpect {
                ord: Some(1),
                plan_rev: None,
                gate_seq: Some(seq),
            }),
            true,
        )
        .expect("a person approves after two restarts");
    let evs = settle(&events, pending);
    assert_eq!(dispatched(&evs, pending), 1);
    let rows = fx.core.interaction_requests(None, None).unwrap();
    for old in &before.0 {
        if old.session_id != pending {
            assert!(rows.contains(old), "an earlier row changed: {old:?}");
        }
    }
    let _ = fx.core.shutdown(Duration::from_secs(10));
    let _ = std::fs::remove_dir_all(&fx.root);
}

#[test]
fn with_the_approval_switched_off_nothing_changes() {
    let fx = fixture("off");
    let off = fx.core.set_delivery_approval(false, 0, ADMIN).unwrap();
    assert!(!off.required);
    let events = fx.core.subscribe();
    let sid = "dho-off";
    // `auto_deliver` off: the job's own deliver gate still opens; no person is required there.
    let seq = launch_to_gate(&fx, &events, sid, false);
    fx.core
        .confirm_gate_by(
            sid,
            approve(),
            Some("agent:coordinator".into()),
            Some(wicked_core::GateExpect {
                ord: Some(1),
                plan_rev: None,
                gate_seq: Some(seq),
            }),
            false,
        )
        .expect("unchanged behaviour while the approval is off");
    let evs = settle(&events, sid);
    assert_eq!(dispatched(&evs, sid), 1);
    let _ = fx.core.shutdown(Duration::from_secs(10));
    let _ = std::fs::remove_dir_all(&fx.root);
}

/// Every other gate is unchanged: an approve that does not vouch for a person (the engine's own
/// hand-offs and the campaign-gate approve both pass `false`) still answers a non-deliver gate, so
/// no legitimate gate is stranded. Only the deliver gate, while approval is required, needs a
/// person; there the local single-user trusted mode's operator is a person (crew passes `true`).
#[test]
fn a_non_person_approve_still_answers_every_other_gate() {
    let fx = fixture("other");
    let script = format!(
        "echo run >> '{}'; echo https://example.invalid/o/r/pull/8",
        fx.count.display()
    );
    let def = serde_json::json!({
        "id": "dho-two-gates",
        "phases": [
            // A gate immediately before delivery merges with the delivery gate.
            // Keep one phase between the two decisions to exercise both approvals.
            { "id": "prep", "kind": "build",
              "gate": { "human_confirm": { "unconditional": false } },
              "executor": { "type": "tool", "cmd": ["bash", "-lc", "echo prepared"] } },
            { "id": "check", "kind": "build",
              "executor": { "type": "tool", "cmd": ["bash", "-lc", "echo checked"] } },
            { "id": "deliver", "kind": "build",
              "executor": { "type": "tool", "cmd": ["bash", "-lc", script] } }
        ]
    })
    .to_string();
    fx.core.register_workflow(def).expect("register def");
    let events = fx.core.subscribe();
    let sid = "dho-other";
    fx.core
        .launch_run(spec(sid, "dho-two-gates", &fx.repo_ref, true))
        .expect("launch");
    let evs = drain_until(&events, |ev| {
        matches!(ev, CoreEvent::AwaitingHuman { session, .. } if session == sid)
            || is_terminal(ev, sid)
    });
    let first = evs
        .iter()
        .find_map(|ev| match ev {
            CoreEvent::AwaitingHuman {
                session, gate_kind, ..
            } if session == sid => Some(gate_kind.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("a gate: {evs:?}"));
    assert_ne!(first, "deliver", "the phase's own gate comes first");
    // The older entry point (no flag: what an engine hand-off or a campaign-gate approve sends).
    fx.core
        .confirm_gate(sid, approve())
        .expect("a non-deliver gate takes a non-person approve");
    let evs = drain_until(&events, |ev| {
        matches!(ev, CoreEvent::AwaitingHuman { session, .. } if session == sid)
            || is_terminal(ev, sid)
    });
    let seq =
        deliver_gate_of(&evs, sid).unwrap_or_else(|| panic!("then the deliver gate: {evs:?}"));
    assert_non_person_refused(&fx.core, sid, seq);
    // Local single-user trusted mode: the host's own operator is the person, so crew passes true.
    fx.core
        .confirm_gate_by(
            sid,
            approve(),
            None,
            Some(wicked_core::GateExpect {
                ord: Some(3),
                plan_rev: None,
                gate_seq: Some(seq),
            }),
            true,
        )
        .expect("the local operator approves");
    let evs = settle(&events, sid);
    assert_eq!(
        dispatched(&evs, sid),
        1,
        "the deliver unit ran once: {evs:?}"
    );
    let _ = fx.core.shutdown(Duration::from_secs(10));
    let _ = std::fs::remove_dir_all(&fx.root);
}
