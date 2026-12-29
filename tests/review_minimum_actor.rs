//! Public actor contract for the independent-review minimum. Every run uses
//! in-memory state, a synthetic roster and the ordinary dispatch/fold path.

use serde_json::json;
use std::sync::{
    mpsc::{channel, Receiver, Sender},
    Arc, Mutex,
};
use std::time::{Duration, Instant};
use wicked_core::assurance::{ReviewCheck, ReviewMethod, ReviewMinimum, ReviewOutcome};
use wicked_core::{
    Core, CoreEvent, EntityMode, GateActions, GateExpect, HumanConfirm, HumanDecision, LaunchSpec,
    LaunchStandIn, ReviewRouting, SessionStatus, SessionView, StandInRole, StepInput, StepOutput,
    StepRunner, StepStatus, TeamConfig, UnitStatus,
};
use wicked_council::types::{Category, Confidence, Dispatcher, InputMode, Vote};
use wicked_council::{AgenticCli, CouncilTask};

// SAFETY: pre-main, before test threads or emissions.
#[ctor::ctor(unsafe)]
fn arm_hermetic_emit_spool() {
    wicked_apps_core::emit::hermetic_test_spool();
}

const WAIT: Duration = Duration::from_secs(25);
// No repo is attached. A syntactically valid unrelated tree must never inherit these passes.
const UNRELATED_TREE: &str = "1111111111111111111111111111111111111111";

fn cli(key: &str) -> AgenticCli {
    AgenticCli {
        key: key.into(),
        display_name: "Claude Code".into(),
        binary: "unused".into(),
        headless_invocation: format!("{key}-bin -p {{PROMPT}}"),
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

struct NoBallots;
impl Dispatcher for NoBallots {
    fn dispatch(&self, _c: &AgenticCli, _: &CouncilTask) -> Option<Vote> {
        None
    }
}

fn spec(sid: &str) -> LaunchSpec {
    LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "Build the thing.".into(),
        clis: vec![cli("claude")],
        entity_mode: EntityMode::Shared,
        session_id: sid.into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: None,
        workflow: Some("minimum-check".into()),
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
        stand_in: LaunchStandIn {
            aware: true,
            review_routing: Some(ReviewRouting::Automatic),
            ..Default::default()
        },
        power: false,
        voice: None,
        deliverables: Vec::new(),
        qe_acceptance: Default::default(),
    }
}

// Keep a review in progress while the administrator changes the requirement.
// The bounded rendezvous has no sleeps and the actor itself remains free.
struct InProgress {
    started: Sender<()>,
    release: Mutex<Receiver<()>>,
}

struct Worker(Option<InProgress>);
impl StepRunner for Worker {
    fn run_unit(&self, input: &StepInput) -> StepOutput {
        let review = input.unit.phase_id() == Some("review");
        if let Some(wait) = self.0.as_ref().filter(|_| review && input.attempt == 0) {
            let _ = wait.started.send(());
            let _ = wait.release.lock().unwrap().recv_timeout(WAIT);
        }
        StepOutput {
            run_id: input.run_id.clone(),
            unit_ix: input.unit_ix,
            attempt: input.attempt,
            output: if review {
                "Checked the draft.\nVERDICT: PASS"
            } else {
                "A short, complete draft."
            }
            .into(),
            status: StepStatus::Ok,
            usage: None,
            files: vec![],
            tools: vec![],
            governed: false,
        }
    }
}

struct Rig {
    core: Core,
    rx: Receiver<CoreEvent>,
    dispatched: Vec<(String, u32, u32)>,
}

impl Rig {
    fn new(worker: Option<InProgress>, explicit: bool, deliver: bool) -> Self {
        let core = Core::spawn_with_engine_team(
            ":memory:",
            Arc::new(NoBallots),
            Arc::new(Worker(worker)),
            TeamConfig::new(None, None),
        );
        let gate = if explicit {
            json!({"human_confirm":{"unconditional":true}})
        } else {
            json!("auto")
        };
        let mut phases = vec![
            json!({"id":"build","kind":"build","role":"creator","gate":gate}),
            json!({"id":"review","kind":"review","role":"evaluator","depends_on":["build"],"gate":gate}),
        ];
        if deliver {
            // Only a Tool named deliver exercises the real auto-delivery branch.
            // Even a regression can run only a local no-op, with no delivery target.
            phases.push(
                json!({"id":"deliver","kind":"build","depends_on":["review"],
                "executor":{"type":"tool","cmd":["/usr/bin/true"]}}),
            );
        }
        core.register_workflow(json!({"id":"minimum-check","phases":phases}).to_string())
            .unwrap();
        let rx = core.subscribe();
        Self {
            core,
            rx,
            dispatched: vec![],
        }
    }

    fn view(&self, id: &str) -> SessionView {
        self.core.session_detail(id).unwrap().unwrap()
    }

    fn gate(&self, id: &str) -> GateActions {
        self.core
            .gate_actions(id)
            .unwrap()
            .expect("an answerable gate")
    }

    fn held_gate(&self, id: &str) -> Option<GateActions> {
        // A policy refusal at intake can leave no run to query for actions.
        self.core.session_detail(id).unwrap()?;
        self.core.gate_actions(id).unwrap()
    }

    fn approve(&self, id: &str, gate: &GateActions) -> anyhow::Result<SessionStatus> {
        self.core.confirm_gate_expecting(
            id,
            HumanDecision::Approve {
                amend: None,
                amend_scope: Default::default(),
            },
            Some("operator".into()),
            Some(GateExpect {
                ord: Some(gate.ord),
                plan_rev: gate.plan_rev,
                gate_seq: Some(gate.gate_seq.expect("numbered opening")),
            }),
        )
    }

    fn boundary(&mut self, id: &str) -> (SessionStatus, String) {
        let until = Instant::now() + WAIT;
        let mut detail = String::new();
        loop {
            let event = self
                .rx
                .recv_timeout(until.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|e| panic!("{id}: {e:?} waiting for outcome; {detail}"));
            match event {
                CoreEvent::UnitDispatched {
                    session,
                    ord,
                    attempt,
                    ..
                } if session == id => self.dispatched.push((session, ord, attempt)),
                CoreEvent::Error {
                    session: Some(session),
                    message,
                } if session == id => detail.push_str(&message),
                CoreEvent::GateEscalated {
                    session,
                    verdict_summary,
                    ..
                } if session == id => detail.push_str(&verdict_summary),
                CoreEvent::AwaitingHuman {
                    session, prompt, ..
                } if session == id => {
                    return (SessionStatus::AwaitingHuman, format!("{detail} {prompt}"))
                }
                CoreEvent::SessionFailed { session, .. } if session == id => {
                    return (SessionStatus::Failed, detail)
                }
                CoreEvent::SessionCompleted { session } if session == id => {
                    return (SessionStatus::Completed, detail)
                }
                CoreEvent::RunCancelled { session, .. } if session == id => {
                    return (SessionStatus::Cancelled, detail)
                }
                _ => {}
            }
        }
    }

    fn expect(&mut self, id: &str, status: SessionStatus) {
        let (actual, message) = self.boundary(id);
        assert_eq!(actual, status, "{id}: {message}");
        assert_eq!(self.view(id).session.status, status);
    }

    // A synchronous refusal or an asynchronous hold is fine. An unrelated
    // failure, an invitation to sign off, or silent completion is not.
    fn blocked<T>(&mut self, id: &str, result: anyhow::Result<T>) {
        let why = match result {
            Err(e) => format!("{e:#}"),
            Ok(_) => {
                let (status, message) = self.boundary(id);
                assert!(
                    matches!(status, SessionStatus::AwaitingHuman | SessionStatus::Failed),
                    "{id}: {status:?} {message}"
                );
                message
            }
        };
        let plain = why.to_lowercase();
        assert!(
            [
                "independent",
                "another agent",
                "another helper",
                "different agent",
                "different helper",
                "distinct",
                "second agent",
                "second helper",
                "other_agent",
                "non-author"
            ]
            .iter()
            .any(|word| plain.contains(*word)),
            "{id} needs an actionable review explanation: {why}"
        );
        if let Some(view) = self.core.session_detail(id).unwrap() {
            assert!(
                matches!(
                    view.session.status,
                    SessionStatus::AwaitingHuman | SessionStatus::Failed
                ),
                "{why}"
            );
            assert!(view
                .units
                .iter()
                .all(|unit| unit.assurance.as_ref().is_none_or(|receipt| receipt
                    .reviews
                    .iter()
                    .all(|r| !(r.method == ReviewMethod::OtherAgent && r.accepted)))));
            if view.session.status == SessionStatus::AwaitingHuman {
                assert!(
                    self.gate(id).actions.iter().any(|a| a.action == "reject"),
                    "the person can stop the job"
                );
            }
        }
    }
}

fn check(view: &SessionView) -> &ReviewCheck {
    let unit = &view.units[1];
    let receipt = unit.assurance.as_ref().expect("saved review receipt");
    let review = receipt
        .reviews
        .iter()
        .find(|r| r.role == StandInRole::Evaluator)
        .unwrap();
    assert_eq!(review.ord, unit.ord);
    assert_eq!(Some(review.attempt), unit.last_attempt);
    assert_eq!(review.outcome, ReviewOutcome::Pass);
    assert!(review.accepted && review.subject.is_some());
    review
}

#[test]
fn an_ordinary_single_seat_can_finish_locally_but_never_claim_independence() {
    let mut rig = Rig::new(None, false, false);
    let id = "fresh";
    rig.core.launch_run(spec(id)).unwrap();
    rig.expect(id, SessionStatus::Completed);
    let view = rig.view(id);
    let verdict = check(&view);
    assert_eq!(verdict.method, ReviewMethod::FreshSession);
    assert_eq!(verdict.seat.as_deref(), Some("claude~1"));
    assert_eq!(
        view.session.assurance.review_minimum,
        ReviewMinimum::NoExtraRequirement
    );
    let delivery = rig.core.delivery_review(id, UNRELATED_TREE).unwrap();
    assert!(!delivery.independently_reviewed && !delivery.blocked);
    assert!(delivery.approval_required && !delivery.bypass_enabled);
}

#[test]
fn an_existing_consent_pause_can_be_retried_but_only_its_current_opening_can_release_work() {
    let mut rig = Rig::new(None, false, false);
    let id = "consent";
    let mut job = spec(id);
    job.stand_in.review_routing = None;
    rig.core.launch_run(job).unwrap();
    rig.expect(id, SessionStatus::AwaitingHuman);
    let first = rig.gate(id);
    assert!(first.actions.iter().any(|a| a.action == "use_stand_ins"));
    assert_eq!(
        rig.approve(id, &first).unwrap(),
        SessionStatus::AwaitingHuman
    );
    rig.expect(id, SessionStatus::AwaitingHuman);
    let current = rig.gate(id);
    assert_ne!(first.gate_seq, current.gate_seq);
    let grant = |gate: &GateActions| {
        rig.core.grant_stand_ins(
            id,
            "job",
            Some("operator".into()),
            gate.gate_seq.unwrap(),
            Some(gate.ord),
        )
    };
    assert!(grant(&first)
        .unwrap_err()
        .to_string()
        .starts_with("gate_changed:"));
    assert!(rig.dispatched.is_empty());
    grant(&current).unwrap();
    rig.expect(id, SessionStatus::Completed);
    assert_eq!(
        rig.dispatched,
        [(id.to_string(), 1, 0), (id.to_string(), 2, 0)]
    );
    assert_eq!(check(&rig.view(id)).method, ReviewMethod::FreshSession);
}

#[test]
fn gate_choice_held_retry_rechecks_the_roster_when_the_minimum_changes() {
    let mut rig = Rig::new(None, false, false);
    let id = "held-before-review";
    let mut job = spec(id);
    job.stand_in.review_routing = None;
    rig.core.launch_run(job).unwrap();
    rig.expect(id, SessionStatus::AwaitingHuman);
    let first = rig.gate(id);
    assert_eq!(first.gate_kind, "escalation");
    for token in ["use_stand_ins", "approve"] {
        assert!(first.actions.iter().any(|a| a.action == token));
    }

    rig.core.set_review_minimum(true, 0, "admin", None).unwrap();
    let strict = rig.gate(id);
    assert_eq!(strict.gate_seq, first.gate_seq);
    assert!(strict.actions.iter().any(|a| a.action == "reject"));
    for token in ["approve", "reassign", "use_stand_ins"] {
        assert!(
            !strict.actions.iter().any(|a| a.action == token),
            "{strict:?}"
        );
    }
    // A person who still has the original card gets the same refusal before
    // anything is answered, re-seated or dispatched.
    let error = rig.approve(id, &first).unwrap_err();
    assert!(error.to_string().contains("REVIEW_REQUIRED"), "{error:#}");
    assert_eq!(rig.gate(id), strict);
    let view = rig.view(id);
    assert_eq!(view.session.status, SessionStatus::AwaitingHuman);
    assert!(view.session.assurance.pending_stand_in.is_some());
    assert!(view.session.assurance.stand_in.is_none());
    assert!(view.units.iter().all(|u| u.last_attempt.is_none()));
}

#[test]
fn installation_requirement_survives_project_default_and_accepts_a_real_second_seat() {
    let mut rig = Rig::new(None, false, false);
    let project = rig.core.project_create("Editorial", None).unwrap();
    rig.core.set_review_minimum(true, 0, "admin", None).unwrap();
    let inherited = rig.core.review_minimum(Some(&project.id)).unwrap();
    assert!(!inherited.required && inherited.effective_required);
    let id = "two";
    let mut job = spec(id);
    job.project_id = Some(project.id);
    job.clis.push(cli("codex"));
    rig.core.launch_run(job).unwrap();
    rig.expect(id, SessionStatus::Completed);
    let view = rig.view(id);
    assert_eq!(
        view.session.assurance.review_minimum,
        ReviewMinimum::OtherAgent
    );
    let verdict = check(&view);
    assert_eq!(verdict.method, ReviewMethod::OtherAgent);
    assert!(matches!(
        (
            view.units[0].assigned_cli.as_deref(),
            verdict.seat.as_deref()
        ),
        (Some("claude"), Some("codex")) | (Some("codex"), Some("claude"))
    ));
    assert!(
        rig.core
            .delivery_review(id, UNRELATED_TREE)
            .unwrap()
            .blocked,
        "an independent local review never attests to an unrelated tree"
    );
}

#[test]
fn a_strict_project_cannot_be_waived_by_retry_or_stand_in_consent() {
    let mut rig = Rig::new(None, false, false);
    let project = rig.core.project_create("Protected", None).unwrap();
    rig.core
        .set_review_minimum(true, 0, "admin", Some(&project.id))
        .unwrap();
    assert!(!rig.core.review_minimum(None).unwrap().effective_required);
    let id = "strict";
    let mut job = spec(id);
    job.project_id = Some(project.id);
    let started = rig.core.launch_run(job);
    rig.blocked(id, started);
    if let Some(gate) = rig.held_gate(id) {
        if gate.actions.iter().any(|a| a.action == "approve") {
            let retry = rig.approve(id, &gate);
            rig.blocked(id, retry);
        }
        if let Some(gate) = rig.held_gate(id) {
            if gate.actions.iter().any(|a| a.action == "use_stand_ins") {
                let granted = rig.core.grant_stand_ins(
                    id,
                    "job",
                    Some("operator".into()),
                    gate.gate_seq.unwrap(),
                    Some(gate.ord),
                );
                rig.blocked(id, granted);
            }
        }
    }
    // No requirement leaks to an unrelated launch on this installation.
    rig.core.launch_run(spec("outside")).unwrap();
    rig.expect("outside", SessionStatus::Completed);
    assert_eq!(
        check(&rig.view("outside")).method,
        ReviewMethod::FreshSession
    );
}

#[test]
fn raising_project_policy_does_not_let_a_prior_approval_or_a_terminal_click_replace_review() {
    let mut rig = Rig::new(None, true, false);
    let project = rig.core.project_create("Late change", None).unwrap();
    let id = "approved";
    let mut job = spec(id);
    job.project_id = Some(project.id.clone());
    rig.core.launch_run(job).unwrap();
    rig.expect(id, SessionStatus::AwaitingHuman);
    let first = rig.gate(id);
    assert_eq!((first.gate_kind.as_str(), first.ord), ("def", 2));
    rig.approve(id, &first).unwrap();
    rig.expect(id, SessionStatus::AwaitingHuman);
    let finish = rig.gate(id);
    assert_eq!((finish.gate_kind.as_str(), finish.ord), ("terminal", 2));
    assert_ne!(first.gate_seq, finish.gate_seq);
    assert!(rig
        .approve(id, &first)
        .unwrap_err()
        .to_string()
        .starts_with("gate_changed:"));
    let before = rig.view(id);
    let saved = check(&before);
    assert_eq!(saved.method, ReviewMethod::FreshSession);
    let raised = rig
        .core
        .set_review_minimum(true, 0, "admin", Some(&project.id))
        .unwrap();
    rig.core
        .set_review_minimum(false, raised.sequence, "admin", Some(&project.id))
        .unwrap();
    let result = rig.approve(id, &finish);
    rig.blocked(id, result);
    let after = rig.view(id);
    assert_eq!(
        after.session.assurance.review_minimum,
        ReviewMinimum::OtherAgent
    );
    assert_eq!(after.units[0].status, UnitStatus::Done);
    assert_eq!(after.units[0].last_attempt, before.units[0].last_attempt);
    assert_eq!(
        check(&after),
        saved,
        "the real previous verdict stays on the record"
    );
    assert_eq!(
        rig.dispatched,
        [(id.to_string(), 1, 0), (id.to_string(), 2, 0)]
    );
    // The held job still has no second seat. A retry cannot stand in for its verdict.
    if let Some(gate) = rig.held_gate(id) {
        if gate.actions.iter().any(|a| a.action == "approve") {
            let retry = rig.approve(id, &gate);
            rig.blocked(id, retry);
            assert_eq!(
                rig.view(id).units[0].last_attempt,
                before.units[0].last_attempt
            );
        }
    }
    let delivery = rig.core.delivery_review(id, UNRELATED_TREE).unwrap();
    assert!(delivery.required && delivery.blocked && !delivery.approval_required);
}

#[cfg(unix)]
#[test]
fn auto_delivery_cannot_dispatch_after_policy_changes_during_a_fresh_review() {
    let (started, waiting) = channel();
    let (release, resume) = channel();
    let mut rig = Rig::new(
        Some(InProgress {
            started,
            release: Mutex::new(resume),
        }),
        false,
        true,
    );
    // The administrator waived only delivery sign-off, not the review minimum.
    rig.core.set_delivery_approval(false, 0, "admin").unwrap();
    let id = "auto";
    let mut job = spec(id);
    job.auto_deliver = true;
    rig.core.launch_run(job).unwrap();
    waiting.recv_timeout(WAIT).expect("review actually started");
    rig.core.set_review_minimum(true, 0, "admin", None).unwrap();
    release.send(()).unwrap();
    rig.blocked(id, Ok(()));
    let view = rig.view(id);
    assert_eq!(
        view.session.assurance.review_minimum,
        ReviewMinimum::OtherAgent
    );
    assert!(view.session.auto_deliver);
    assert_eq!(view.units[2].phase_id(), Some("deliver"));
    assert!(view.units[2].last_attempt.is_none());
    assert!(
        rig.dispatched.iter().all(|(_, ord, _)| *ord < 3),
        "the tool was never dispatched"
    );
    let decision = rig.core.delivery_review(id, UNRELATED_TREE).unwrap();
    assert!(decision.required && decision.blocked && decision.bypass_enabled);
    assert!(!decision.independently_reviewed && !decision.approval_required);
}

#[test]
fn strict_installation_keeps_read_only_chat_at_the_usual_turn_gate() {
    let mut rig = Rig::new(None, false, false);
    rig.core.set_review_minimum(true, 0, "admin", None).unwrap();
    let id = "question";
    let mut job = spec(id);
    job.workflow = None;
    job.problem = "Where is the example documented?".into();
    job.primary = Some("claude".into());
    let turn = |name: &str| {
        serde_json::from_value::<wicked_core::PlanSteps>(json!({
            "steps":[{"id": name, "catalog":"understand", "instructions":"Read the example.",
                "gate":{"human_confirm":{"unconditional":true}}, "budget_secs":120}]
        }))
        .unwrap()
    };
    let mut plan = turn("answer-1");
    plan.monitors = Some(serde_json::from_value(json!({"asked":1})).unwrap());
    job.plan = Some(plan);
    rig.core.launch_run(job).unwrap();
    rig.expect(id, SessionStatus::AwaitingHuman);
    let gate = rig.gate(id);
    assert_eq!((gate.gate_kind.as_str(), gate.ord), ("terminal", 1));
    rig.core
        .continue_chat_turn(
            id,
            turn("answer-2"),
            "turn-two",
            gate.ord,
            gate.gate_seq.unwrap(),
            Some("operator".into()),
        )
        .unwrap();
    rig.expect(id, SessionStatus::AwaitingHuman);
    let last = rig.gate(id);
    assert_eq!((last.gate_kind.as_str(), last.ord), ("terminal", 2));
    assert_eq!(rig.approve(id, &last).unwrap(), SessionStatus::Completed);
    rig.expect(id, SessionStatus::Completed);
    assert_eq!(
        rig.dispatched,
        [(id.to_string(), 1, 0), (id.to_string(), 2, 0)]
    );
}

fn campaign_job(id: &str, names: &[&str], routing: Option<&str>) -> serde_json::Value {
    let mut spec = json!({
        "clis": names.iter().map(|key|cli(key)).collect::<Vec<_>>(),
        "entity_mode":"shared","problem":"Build the thing.",
        "workflow_id":"minimum-check","stand_in_aware":true
    });
    if let Some(token) = routing {
        spec["review_routing"] = json!(token);
    }
    json!({"node_id":id,"run_spec":spec})
}

fn campaign_with(nodes: Vec<serde_json::Value>, denial: &str) -> wicked_core::CampaignDef {
    serde_json::from_value(json!({
        "id":"work","max_concurrency":1,"policy":"continue_independent",
        "nodes":nodes,"denial_gate":denial
    }))
    .unwrap()
}

fn registered_checkout(rig: &Rig) -> (std::path::PathBuf, String, String) {
    let root = std::env::temp_dir().join(format!(
        "campaign-base-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir(&root).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&root)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgSign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--quiet", "--initial-branch=main"]);
    git(&["commit", "--quiet", "--allow-empty", "-m", "initial"]);
    let base = git(&["rev-parse", "HEAD"]);
    let repo = rig
        .core
        .register_repo(wicked_core::RepoSpec {
            name: "campaign-base".into(),
            root_path: root.to_str().unwrap().into(),
            registered_at: 1,
            git_url: None,
            repo_key: None,
        })
        .unwrap();
    (root, base, repo.id)
}

#[test]
fn campaign_review_records_the_checkout_base_before_the_first_turn() {
    let mut rig = Rig::new(None, false, false);
    let (root, base, repo) = registered_checkout(&rig);
    let mut node = campaign_job("repository", &["claude", "codex"], Some("automatic"));
    node["run_spec"]["repo_ref"] = json!(repo);
    rig.core
        .launch_campaign(campaign_with(vec![node], "hold"))
        .unwrap();
    let id = "work:repository:a0";
    rig.expect(id, SessionStatus::Completed);
    let view = rig.view(id);
    assert_eq!(view.session.base_commit.as_deref(), Some(base.as_str()));
    assert!(view.session.run_branch.is_some());
    assert_eq!(
        view.units[1].run_base_commit.as_deref(),
        Some(base.as_str())
    );
    drop(rig);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn campaign_review_uses_real_then_fresh_and_never_weakens_a_required_review() {
    for (names, method) in [
        (&["claude"][..], ReviewMethod::FreshSession),
        (&["claude", "codex"][..], ReviewMethod::OtherAgent),
    ] {
        let mut rig = Rig::new(None, false, false);
        let node = campaign_job("check", names, Some("automatic"));
        rig.core
            .launch_campaign(campaign_with(vec![node], "hold"))
            .unwrap();
        let id = "work:check:a0";
        rig.expect(id, SessionStatus::Completed);
        let view = rig.view(id);
        assert_eq!(check(&view).method, method);
        assert_eq!(
            view.session.assurance.stand_ins.is_empty(),
            names.len() == 2
        );
        assert_eq!(
            view.session.assurance.review_routing,
            Some(ReviewRouting::Automatic)
        );
        assert!(view.session.assurance.stand_in.is_none());
    }

    let rig = Rig::new(None, false, false);
    rig.core.set_review_minimum(true, 0, "admin", None).unwrap();
    let node = campaign_job("check", &["claude"], Some("automatic"));
    rig.core
        .launch_campaign(campaign_with(vec![node], "hold"))
        .unwrap();
    let campaign = rig.core.campaign_detail("work").unwrap().unwrap();
    assert_eq!(campaign.status_of("check"), wicked_core::NodeStatus::Failed);
    let view = rig.view("work:check:a0");
    assert_eq!(
        view.session.assurance.review_minimum,
        ReviewMinimum::OtherAgent
    );
    assert!(view.session.assurance.stand_ins.is_empty());
    assert!(view.units.iter().all(|u| u.last_attempt.is_none()));
}

#[test]
fn campaign_review_ask_keeps_its_opening_and_isolation_when_another_job_takes_the_slot() {
    let (ready, started) = channel();
    let (release, wait) = channel();
    let mut rig = Rig::new(
        Some(InProgress {
            started: ready,
            release: Mutex::new(wait),
        }),
        false,
        false,
    );
    let ask = campaign_job("ask", &["claude"], None);
    let automatic = campaign_job("work", &["claude"], Some("automatic"));
    rig.core
        .launch_campaign(campaign_with(vec![ask, automatic], "hold"))
        .unwrap();
    started.recv_timeout(WAIT).unwrap();
    let id = "work:ask:a0";
    let first = rig.gate(id);
    let grant = |rig: &Rig, gate: &GateActions| {
        rig.core.grant_stand_ins(
            id,
            "job",
            Some("operator".into()),
            gate.gate_seq.unwrap(),
            Some(gate.ord),
        )
    };
    let error = grant(&rig, &first).unwrap_err();
    assert!(error.to_string().contains("campaign slots"), "{error:#}");
    assert_eq!(first.gate_seq, rig.gate(id).gate_seq);
    assert!(rig.view(id).session.assurance.stand_in.is_none());
    let campaign = rig.core.campaign_detail("work").unwrap().unwrap();
    assert_eq!(
        campaign.status_of("ask"),
        wicked_core::NodeStatus::AwaitingHuman
    );
    assert_eq!(campaign.running_count(), 1);
    release.send(()).unwrap();
    drop(release);
    rig.expect("work:work:a0", SessionStatus::Completed);
    // Synchronize with the scheduler's deferred terminal reconciliation.
    let end = Instant::now() + WAIT;
    loop {
        if matches!(rig.rx.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap(),
          CoreEvent::CampaignNodeCompleted{node,..} if node=="work")
        {
            break;
        }
    }
    assert!(rig
        .gate(id)
        .actions
        .iter()
        .any(|a| a.action == "use_stand_ins"));
    assert_eq!(
        rig.approve(id, &first).unwrap(),
        SessionStatus::AwaitingHuman
    );
    rig.expect(id, SessionStatus::AwaitingHuman);
    let current = rig.gate(id);
    assert_ne!(first.gate_seq, current.gate_seq);
    assert!(grant(&rig, &first)
        .unwrap_err()
        .to_string()
        .starts_with("gate_changed:"));
    assert!(rig.view(id).session.assurance.stand_in.is_none());
    grant(&rig, &current).unwrap();
    rig.expect(id, SessionStatus::Completed);
    assert!(rig.view(id).session.assurance.stand_in.is_some());
    assert!(rig
        .view("work:work:a0")
        .session
        .assurance
        .stand_in
        .is_none());
}

#[test]
fn campaign_review_auto_reject_cancels_an_ask_without_consent() {
    let mut rig = Rig::new(None, false, false);
    let node = campaign_job("ask", &["claude"], None);
    rig.core
        .launch_campaign(campaign_with(vec![node], "auto_reject"))
        .unwrap();
    let id = "work:ask:a0";
    assert_eq!(rig.boundary(id).0, SessionStatus::AwaitingHuman);
    rig.expect(id, SessionStatus::Cancelled);
    let view = rig.view(id);
    assert!(view.session.assurance.stand_in.is_none());
    assert!(view.session.assurance.stand_ins.is_empty());
    assert!(rig.dispatched.is_empty());
}

#[test]
fn campaign_review_settings_are_per_node_and_ask_never_deserializes_as_a_grant() {
    let mut ask = campaign_job("ask", &["claude"], None);
    ask["run_spec"]["parties"] = json!(["author"]);
    ask["run_spec"]["stand_in_models"] = json!({"claude":{"defaultModel":"m1","models":["m2"]}});
    let mut legacy = campaign_job("legacy", &["claude"], None);
    legacy["run_spec"]
        .as_object_mut()
        .unwrap()
        .remove("stand_in_aware");
    let def = campaign_with(vec![ask, legacy], "hold");
    wicked_core::validate_campaign(&def).unwrap();
    let wire = serde_json::to_value(&def).unwrap();
    assert!(wire["nodes"][1]["run_spec"].get("stand_in_aware").is_none());
    let saved: wicked_core::CampaignDef = serde_json::from_value(wire.clone()).unwrap();
    let plan = &saved.nodes[0].run_spec.review;
    assert!(plan.stand_in_aware && plan.review_routing.is_none());
    assert_eq!(plan.parties, ["author"]);
    assert_eq!(plan.stand_in_models["claude"].default_model, "m1");
    assert!(!saved.nodes[1].run_spec.review.stand_in_aware);
    for invalid in [json!("ask"), json!("always"), json!({"automatic":null})] {
        let mut bad = wire.clone();
        bad["nodes"][0]["run_spec"]["review_routing"] = invalid;
        assert!(serde_json::from_value::<wicked_core::CampaignDef>(bad).is_err());
    }
    let mut bad = wire;
    bad["nodes"][0]["run_spec"]["clis"][0]["standIn"] = json!({});
    assert!(serde_json::from_value::<wicked_core::CampaignDef>(bad).is_err());
}

fn release_review(
    rig: &Rig,
    id: &str,
    g: &GateActions,
    by: Option<&str>,
) -> anyhow::Result<SessionStatus> {
    rig.core.confirm_gate_expecting(
        id,
        HumanDecision::ReleaseReview,
        by.map(str::to_owned),
        Some(GateExpect {
            ord: Some(g.ord),
            plan_rev: None,
            gate_seq: g.gate_seq,
        }),
    )
}

#[test]
fn release_review_when_policy_changed_while_the_first_assignment_waited() {
    let mut rig = Rig::new(None, false, false);
    for project in [false, true] {
        let mut job = spec(if project {
            "first-project"
        } else {
            "first-install"
        });
        job.stand_in.review_routing = None;
        let id = job.session_id.clone();
        let scope = project.then(|| rig.core.project_create("Before work", None).unwrap().id);
        job.project_id = scope.clone();
        rig.core.launch_run(job).unwrap();
        rig.expect(&id, SessionStatus::AwaitingHuman);
        let held = rig.gate(&id);
        assert_eq!(held.gate_kind, "escalation");
        assert!(held.actions.iter().any(|a| a.action == "use_stand_ins"));
        rig.core
            .set_review_minimum(true, 0, "admin", scope.as_deref())
            .unwrap();
        assert!(!rig
            .gate(&id)
            .actions
            .iter()
            .any(|a| a.action == "release_review"));
        rig.core
            .set_review_minimum(false, 1, "owner", scope.as_deref())
            .unwrap();
        let card = rig.gate(&id);
        let off = card
            .actions
            .iter()
            .find(|a| a.action == "release_review")
            .and_then(|a| a.rule_off.as_ref())
            .unwrap_or_else(|| panic!("missing release: {card:?}"));
        assert_eq!(off.project_id, scope);
        assert_eq!(off.sequence, 2);
        rig.core
            .set_review_minimum(true, 2, "admin", scope.as_deref())
            .unwrap();
        assert!(!rig
            .gate(&id)
            .actions
            .iter()
            .any(|a| a.action == "release_review"));
        assert!(release_review(&rig, &id, &card, Some("pat")).is_err());
        rig.core
            .set_review_minimum(false, 3, "latest", scope.as_deref())
            .unwrap();
        let card = rig.gate(&id);
        let off = card
            .actions
            .iter()
            .find_map(|a| a.rule_off.as_ref())
            .unwrap();
        assert_eq!((off.by.as_str(), off.sequence), ("latest", 4));
        assert_eq!(off.project_id, scope);
        assert_eq!(
            release_review(&rig, &id, &card, Some("pat")).unwrap(),
            SessionStatus::AwaitingHuman
        );
        rig.expect(&id, SessionStatus::AwaitingHuman);
        let next = rig.gate(&id);
        assert_ne!(next.gate_seq, card.gate_seq);
        assert!(
            next.actions.iter().any(|a| a.action == "use_stand_ins"),
            "{next:?}"
        );
        assert!(rig.dispatched.iter().all(|(sid, _, _)| sid != &id));
        assert!(release_review(&rig, &id, &card, Some("pat")).is_err());
        assert!(!next.actions.iter().any(|a| a.action == "release_review"));
        rig.core
            .set_review_minimum(true, 4, "admin", scope.as_deref())
            .unwrap();
        assert!(release_review(&rig, &id, &next, Some("alex")).is_err());
        rig.core
            .set_review_minimum(false, 5, "again", scope.as_deref())
            .unwrap();
        let repeat = rig.gate(&id);
        let off = repeat
            .actions
            .iter()
            .find_map(|a| a.rule_off.as_ref())
            .unwrap();
        assert_eq!((off.by.as_str(), off.sequence), ("again", 6));
        assert_eq!(
            release_review(&rig, &id, &repeat, Some("alex")).unwrap(),
            SessionStatus::AwaitingHuman
        );
        let (status, prompt) = rig.boundary(&id);
        assert_eq!(status, SessionStatus::AwaitingHuman);
        assert_eq!(
            prompt
                .matches("The extra review requirement was released for this job.")
                .count(),
            1
        );
        let next = rig.gate(&id);
        assert_ne!(next.gate_seq, repeat.gate_seq);
        assert!(!next.actions.iter().any(|a| a.action == "release_review"));
        assert!(next.actions.iter().any(|a| a.action == "use_stand_ins"));
        assert!(release_review(&rig, &id, &repeat, Some("alex")).is_err());
        rig.core
            .grant_stand_ins(
                &id,
                "job",
                Some("pat".into()),
                next.gate_seq.unwrap(),
                Some(next.ord),
            )
            .unwrap();
        rig.expect(&id, SessionStatus::Completed);
        let view = rig.view(&id);
        assert_eq!(
            view.session.assurance.review_released.as_ref().unwrap().by,
            "alex"
        );
        assert_eq!(
            view.session.assurance.review_minimum,
            ReviewMinimum::OtherAgent
        );
        assert_eq!(
            &view
                .session
                .assurance
                .review_released
                .as_ref()
                .unwrap()
                .rule_off,
            off
        );
        assert_eq!(check(&view).method, ReviewMethod::FreshSession);
        assert!(
            !rig.core
                .delivery_review(&id, UNRELATED_TREE)
                .unwrap()
                .independently_reviewed
        );
    }
}

fn no_implicit_release(rig: &Rig, id: &str, gate: &GateActions) {
    assert!(rig.approve(id, gate).is_err());
    for decision in [
        HumanDecision::OperatorJudgment {
            rationale: "This is not a review release.".into(),
        },
        HumanDecision::ConsentChoice {
            choice: "release_review".into(),
        },
    ] {
        assert!(rig
            .core
            .confirm_gate_expecting(
                id,
                decision,
                Some("operator".into()),
                Some(GateExpect {
                    ord: Some(gate.ord),
                    plan_rev: None,
                    gate_seq: gate.gate_seq
                })
            )
            .is_err());
    }
    assert_eq!(&rig.gate(id), gate);
    assert!(rig.view(id).session.assurance.review_released.is_none());
}

#[test]
fn release_review_is_deliberate_numbered_and_never_signs_a_terminal_gate() {
    let mut rig = Rig::new(None, true, false);
    let id = "release-terminal";
    rig.core.launch_run(spec(id)).unwrap();
    rig.expect(id, SessionStatus::AwaitingHuman);
    let earlier = rig.gate(id);
    rig.approve(id, &earlier).unwrap();
    rig.expect(id, SessionStatus::AwaitingHuman);
    let finish = rig.gate(id);
    let before = rig.view(id);
    assert_eq!(finish.gate_kind, "terminal");
    assert_eq!(check(&before).method, ReviewMethod::FreshSession);
    assert!(release_review(&rig, id, &finish, Some("pat")).is_err());
    rig.core.set_review_minimum(true, 0, "admin", None).unwrap();
    assert!(rig.approve(id, &finish).is_err());
    assert!(release_review(&rig, id, &finish, Some("pat")).is_err());
    rig.core
        .set_review_minimum(false, 1, "second admin", None)
        .unwrap();
    let held = rig.gate(id);
    let action = held
        .actions
        .iter()
        .find(|a| a.action == "release_review")
        .unwrap();
    let off = action.rule_off.as_ref().unwrap();
    assert_eq!(off.by, "second admin");
    assert!(off.at > 0);
    assert_eq!(
        serde_json::to_value(action).unwrap(),
        json!({
            "action":"release_review","intent":"approve","note":"none","ruleOff":{"by":"second admin","at":off.at,"sequence":2}
        })
    );
    assert!(!held.actions.iter().any(|a| a.action == "approve"));
    no_implicit_release(&rig, id, &held);
    for by in [None, Some(" "), Some("\n")] {
        assert!(release_review(&rig, id, &held, by).is_err());
    }
    let mut no_seq = held.clone();
    no_seq.gate_seq = None;
    assert!(release_review(&rig, id, &no_seq, Some("pat")).is_err());
    assert!(release_review(&rig, id, &earlier, Some("pat")).is_err());
    assert_eq!(rig.gate(id), held);
    assert!(rig.view(id).session.assurance.review_released.is_none());
    assert_eq!(
        release_review(&rig, id, &held, Some("pat")).unwrap(),
        SessionStatus::AwaitingHuman
    );
    rig.expect(id, SessionStatus::AwaitingHuman);
    let next = rig.gate(id);
    assert_eq!(next.gate_kind, "terminal");
    assert_ne!(next.gate_seq, held.gate_seq);
    assert!(next.actions.iter().any(|a| a.action == "approve"));
    assert!(!next.actions.iter().any(|a| a.action == "release_review"));
    assert!(rig.approve(id, &held).is_err());
    let after = rig.view(id);
    let record = after.session.assurance.review_released.as_ref().unwrap();
    assert_eq!(record.by, "pat");
    assert_eq!(record.rule_off, *off);
    assert!(record.at >= off.at);
    assert_eq!(
        after.session.assurance.review_minimum,
        ReviewMinimum::OtherAgent
    );
    assert_eq!(check(&after), check(&before));
    assert_eq!(after.units, before.units);
    assert!(
        !rig.core
            .delivery_review(id, UNRELATED_TREE)
            .unwrap()
            .independently_reviewed
    );
    rig.approve(id, &next).unwrap();
    rig.expect(id, SessionStatus::Completed);
    assert!(release_review(&rig, id, &next, Some("pat")).is_err());
}

#[cfg(unix)]
#[test]
fn release_review_reopens_even_automatic_delivery_and_a_new_raise_blocks_it() {
    let (started, waiting) = channel();
    let (release, resume) = channel();
    let mut rig = Rig::new(
        Some(InProgress {
            started,
            release: Mutex::new(resume),
        }),
        false,
        true,
    );
    let id = "release-autodeliver";
    let mut job = spec(id);
    job.auto_deliver = true;
    rig.core.set_delivery_approval(false, 0, "admin").unwrap();
    rig.core.launch_run(job).unwrap();
    waiting.recv_timeout(WAIT).unwrap();
    rig.core.set_review_minimum(true, 0, "admin", None).unwrap();
    release.send(()).unwrap();
    rig.expect(id, SessionStatus::AwaitingHuman);
    let held = rig.gate(id);
    assert_eq!(held.gate_kind, "review_required");
    assert!(!held.actions.iter().any(|a| a.action == "release_review"));
    rig.core
        .set_review_minimum(false, 1, "admin", None)
        .unwrap();
    let gate = rig.gate(id);
    assert!(gate.actions.iter().any(|a| a.action == "release_review"));
    no_implicit_release(&rig, id, &gate);
    assert_eq!(
        release_review(&rig, id, &gate, Some("pat")).unwrap(),
        SessionStatus::AwaitingHuman
    );
    rig.expect(id, SessionStatus::AwaitingHuman);
    let deliver = rig.gate(id);
    assert_eq!(deliver.gate_kind, "deliver");
    assert_ne!(deliver.gate_seq, gate.gate_seq);
    assert!(rig.view(id).units[2].last_attempt.is_none());
    assert!(rig.approve(id, &gate).is_err());
    rig.core.set_review_minimum(true, 2, "admin", None).unwrap();
    assert!(rig.approve(id, &deliver).is_err());
    rig.core
        .set_review_minimum(false, 3, "admin", None)
        .unwrap();
    assert!(rig.approve(id, &deliver).is_err());
    assert!(rig.view(id).units[2].last_attempt.is_none());
    assert_eq!(
        rig.view(id).session.assurance.review_released.unwrap().by,
        "pat"
    );
    let repeat = rig.gate(id);
    assert_eq!(
        repeat
            .actions
            .iter()
            .find_map(|a| a.rule_off.as_ref())
            .unwrap()
            .sequence,
        4
    );
    assert!(release_review(&rig, id, &gate, Some("alex")).is_err());
    assert_eq!(
        release_review(&rig, id, &repeat, Some("alex")).unwrap(),
        SessionStatus::AwaitingHuman
    );
    rig.expect(id, SessionStatus::AwaitingHuman);
    let next = rig.gate(id);
    assert_ne!(next.gate_seq, repeat.gate_seq);
    assert!(!next.actions.iter().any(|a| a.action == "release_review"));
    assert!(rig.approve(id, &deliver).is_err());
    assert!(rig.view(id).units[2].last_attempt.is_none());
    assert_eq!(
        rig.view(id).session.assurance.review_released.unwrap().by,
        "alex"
    );
}

// A real numbered checkout approval was already waiting before the rule rose.
// Do not click while it is on. A refused write could refresh the saved minimum
// and mask the case where only gate listings saw the intervening policy.
#[cfg(unix)]
#[test]
fn release_review_on_an_open_delivery_requires_a_separate_fresh_approval() {
    let mut rig = Rig::new(None, false, true);
    let (root, base, repo) = registered_checkout(&rig);
    let id = "release-existing-delivery";
    let mut job = spec(id);
    job.repo_ref = Some(repo);
    rig.core.launch_run(job).unwrap();
    rig.expect(id, SessionStatus::AwaitingHuman);
    let first = rig.gate(id);
    assert_eq!(first.gate_kind, "deliver");
    let can_send = |gate: &GateActions| {
        gate.actions
            .iter()
            .any(|a| a.action == "approve" && a.intent == "deliver")
    };
    assert!(can_send(&first));
    assert!(!first.actions.iter().any(|a| a.action == "release_review"));
    let before = rig.view(id);
    assert_eq!(check(&before).method, ReviewMethod::FreshSession);
    let original = before.session.assurance.delivery_decision.as_ref().unwrap();
    assert!(!original.approved);
    assert_eq!(original.head.as_deref(), Some(base.as_str()));
    assert_eq!(original.ord, first.ord);
    assert_eq!(Some(original.opening), first.gate_seq);
    assert!(before.units[2].last_attempt.is_none());
    let dispatched = rig.dispatched.clone();

    rig.core.set_review_minimum(true, 0, "admin", None).unwrap();
    let blocked = rig.gate(id);
    assert_eq!(blocked.gate_seq, first.gate_seq);
    assert!(!can_send(&blocked));
    assert!(!blocked.actions.iter().any(|a| a.action == "release_review"));
    rig.core
        .set_review_minimum(false, 1, "admin", None)
        .unwrap();
    let held = rig.gate(id);
    assert_eq!(held.gate_kind, "deliver");
    assert_eq!(held.gate_seq, first.gate_seq);
    assert!(!can_send(&held));
    let offered = held
        .actions
        .iter()
        .find(|a| a.action == "release_review")
        .expect("release available at the existing delivery gate");
    let off = offered.rule_off.as_ref().unwrap();
    assert_eq!(off.by, "admin");
    assert_eq!(serde_json::to_value(off).unwrap()["sequence"], 2);
    rig.core.set_review_minimum(true, 2, "admin", None).unwrap();
    assert!(!rig
        .gate(id)
        .actions
        .iter()
        .any(|a| a.action == "release_review"));
    assert!(release_review(&rig, id, &held, Some("operator")).is_err());
    rig.core
        .set_review_minimum(false, 3, "latest", None)
        .unwrap();
    let held = rig.gate(id);
    let off = held
        .actions
        .iter()
        .find_map(|a| a.rule_off.as_ref())
        .unwrap();
    assert_eq!((off.by.as_str(), off.sequence), ("latest", 4));
    assert!(!can_send(&held));
    assert_eq!(
        release_review(&rig, id, &held, Some("operator")).unwrap(),
        SessionStatus::AwaitingHuman
    );
    rig.expect(id, SessionStatus::AwaitingHuman);
    let fresh = rig.gate(id);
    assert_eq!(fresh.gate_kind, "deliver");
    assert_eq!(fresh.ord, held.ord);
    assert_ne!(fresh.gate_seq, held.gate_seq);
    assert!(can_send(&fresh));
    assert!(!fresh.actions.iter().any(|a| a.action == "release_review"));
    assert!(rig.approve(id, &held).is_err());
    assert_eq!(rig.gate(id), fresh);

    let after = rig.view(id);
    let saved = after.session.assurance.review_released.as_ref().unwrap();
    assert_eq!(saved.by, "operator");
    assert_eq!(&saved.rule_off, off);
    let pending = after.session.assurance.delivery_decision.as_ref().unwrap();
    assert!(!pending.approved);
    assert_eq!(pending.head, original.head);
    assert_eq!(pending.tree, original.tree);
    assert_eq!(pending.ord, original.ord);
    assert_eq!(Some(pending.opening), fresh.gate_seq);
    assert_eq!(rig.dispatched, dispatched);
    assert_eq!(before.units, after.units);
    assert_eq!(check(&before), check(&after));
    let proof = rig.core.delivery_review(id, &pending.tree).unwrap();
    assert!(proof.approval_required && !proof.blocked && !proof.independently_reviewed);
    assert!(rig.view(id).units[2].last_attempt.is_none());
    // Do not approve the new opening. Even a broken guard has only the
    // fixture's local no-op tool and this repository has no remote.
    drop(rig);
    std::fs::remove_dir_all(root).unwrap();
}
