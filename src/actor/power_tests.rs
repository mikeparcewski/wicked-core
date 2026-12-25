//! Power mode through the REAL engine (program DES-POWER-MODE): a preset launch on a repo in power
//! mode drops the pre-build phases, its PA scope step is the intake QE plan (the `RIGOR` line rides
//! the answer to the boundary), and its `build` step runs as ONE multi-turn orchestrator: the
//! worker sees turn 1, a checkpoint, then turn 2 of the same unit and attempt, whose prompt carries
//! the operator's message queued in between. Every checkpoint is a rigor-history row.

use super::*;

fn launch_power(e: &Engine, run: &str, repo_ref: &str) {
    launch_power_voiced(e, run, repo_ref, None);
}

fn launch_power_voiced(e: &Engine, run: &str, repo_ref: &str, voice: Option<String>) {
    launch_power_workflow(e, run, repo_ref, "bug", voice);
}

fn launch_power_workflow(
    e: &Engine,
    run: &str,
    repo_ref: &str,
    workflow: &str,
    voice: Option<String>,
) {
    e.core
        .launch_run(LaunchSpec {
            scope: None,
            base_ref: None,
            project_id: None,
            problem: "power mode launch".into(),
            clis: vec![cli("a"), cli("b")],
            entity_mode: crate::EntityMode::Shared,
            session_id: run.into(),
            human_confirm: HumanConfirm::None,
            auto_deliver: false,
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
            primary: Some("a".into()),
            reduced_assurance: false,
            helper_gate_seats: Vec::new(),
            rigor_profile: None,
            stand_in: Default::default(),
            power: true,
            voice,
            deliverables: Vec::new(),
            qe_acceptance: Default::default(),
        })
        .expect("launch");
}

#[test]
fn a_power_build_runs_many_turns_of_one_unit_with_checkpoints_and_the_operator_message() {
    let core_slot: Arc<OnceLock<Core>> = Arc::new(OnceLock::new());
    let prompts: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let fix_turns = Arc::new(AtomicUsize::new(0));
    let (slot, seen, turns) = (core_slot.clone(), prompts.clone(), fix_turns.clone());
    let w = Worker::scripted(move |i, _| {
        let phase = i.unit.id.rsplit(':').next().unwrap_or("").to_string();
        seen.lock()
            .unwrap()
            .push((phase.clone(), i.unit.description.clone()));
        match phase.as_str() {
            "pa-scope" => turn(
                &pa_output(
                    "SCOPE {\"touch\":[\"README.md\"]}\nRIGOR {\"atLeast\":null,\"why\":\"docs\",\
                     \"scenarios\":[\"readme renders\"],\"estimateMinutes\":20,\"mandatoryPhases\":[],\
                     \"phased\":null}",
                ),
                None,
            ),
            "fix" => match turns.fetch_add(1, AtomicOrdering::SeqCst) {
                0 => {
                    // The operator speaks while the orchestrator works: the next turn hears it.
                    slot.get()
                        .expect("core")
                        .inject_worker_message(
                            &i.run_id,
                            "keep the old README heading",
                            crate::InjectTarget::All,
                        )
                        .expect("inject");
                    turn("edited the README\nCHECKPOINT: commit 1; next the heading", None)
                }
                1 => turn("kept the heading\nHANDOFF: README fixed", None),
                _ => hold(),
            },
            _ => hold(),
        }
    });
    let e = engine("pw1", w.clone());
    let _ = core_slot.set(e.core.clone());
    let (path, _head) = git_repo(&e.rig.dir);
    let repo = e
        .core
        .register_repo(crate::RepoSpec {
            name: "pw1".into(),
            root_path: path.to_string_lossy().into_owned(),
            registered_at: 0,
            git_url: None,
            repo_key: None,
        })
        .unwrap();
    launch_power(&e, "pw", &repo.id);
    wait_for(
        "both orchestrator turns and the pre-hand-off checkpoint",
        || {
            view(&e, "pw")
                .session
                .power
                .as_ref()
                .is_some_and(|p| p.history.len() >= 3)
        },
    );
    let calls = e.worker.calls();
    assert_eq!(
        calls[0].2, "pw:pa-scope",
        "the intake (scope) step runs first"
    );
    assert_eq!(calls[1].2, "pw:fix");
    assert_eq!(calls[2].2, "pw:fix", "turn 2 is the same unit");
    assert_eq!(calls[1].1, calls[2].1, "…at the same attempt");
    let prompts = prompts.lock().unwrap().clone();
    assert!(
        prompts[0].1.contains("RIGOR {"),
        "the scope step asks for the QE plan"
    );
    assert!(prompts[1]
        .1
        .contains("[power mode] You are the ORCHESTRATOR"));
    assert!(
        prompts[2].1.starts_with("[power mode] Turn 2"),
        "{}",
        prompts[2].1
    );
    assert!(
        prompts[2].1.contains("keep the old README heading"),
        "the queued operator message rides the next turn: {}",
        prompts[2].1
    );
    let v = view(&e, "pw");
    let ids: Vec<String> = v
        .units
        .iter()
        .filter_map(|u| u.id.rsplit(':').next().map(str::to_string))
        .collect();
    assert!(
        !ids.iter().any(|i| i == "triage" || i == "reproduce"),
        "power drops the pre-build phases: {ids:?}"
    );
    let p = v.session.power.unwrap();
    let plan = p.plan.expect("the intake rigor record");
    assert_eq!(plan.rigor, crate::power::Rigor::Light, "docs only");
    assert_eq!(plan.estimate_minutes, Some(20));
    assert_eq!(plan.scenarios, ["readme renders".to_string()]);
    let triggers: Vec<&str> = p.history.iter().map(|r| r.trigger.as_str()).collect();
    assert_eq!(&triggers[..3], ["intake", "turn", "pre_handoff"]);
    assert_eq!(p.history[1].checkpoint, Some(1));
    assert_eq!(p.history[1].turn, Some(1));
    assert!(p.orchestrator.turns >= 2);
    assert_eq!(
        p.orchestrator.cli.as_deref(),
        Some("a"),
        "the PA is the orchestrator"
    );
    release_all(&w);
}

#[test]
fn a_phased_launch_carries_no_power_record_and_keeps_its_preset_steps() {
    let w = Worker::scripted(|i, _| {
        if i.unit.id.ends_with(":pa-scope") {
            turn(&pa_output("SCOPE {\"touch\":[\"README.md\"]}"), None)
        } else {
            hold()
        }
    });
    let e = engine("pw2", w.clone());
    let (path, _head) = git_repo(&e.rig.dir);
    let repo = e
        .core
        .register_repo(crate::RepoSpec {
            name: "pw2".into(),
            root_path: path.to_string_lossy().into_owned(),
            registered_at: 0,
            git_url: None,
            repo_key: None,
        })
        .unwrap();
    e.core
        .launch_run(LaunchSpec {
            scope: None,
            base_ref: None,
            project_id: None,
            problem: "phased".into(),
            clis: vec![cli("a"), cli("b")],
            entity_mode: crate::EntityMode::Shared,
            session_id: "ph".into(),
            human_confirm: HumanConfirm::None,
            auto_deliver: false,
            repo_ref: Some(repo.id.clone()),
            workflow: Some("bug".into()),
            extra_write_roots: Vec::new(),
            extra_read_roots: Vec::new(),
            optional_read_roots: Vec::new(),
            project_graph: None,
            plan: None,
            deliver_step: None,
            exclude_seats: Vec::new(),
            evidence_root: None,
            primary: Some("a".into()),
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
    wait_for("the unit after the scope step", || {
        e.worker.calls().len() >= 2
    });
    let calls = e.worker.calls();
    assert_eq!(
        calls[1].2, "ph:triage",
        "a phased bug run keeps its triage step"
    );
    let v = view(&e, "ph");
    assert!(v.session.power.is_none());
    release_all(&w);
}

/// (core#2045) The user's path: a power learn launch (studio's default) plans the workflow's
/// unconditional walkthrough stop and the steps it reads, and runs learn's own scope step right
/// after the PA's, before any build. Runs 04be8ab2 and eae863c7 went from pa-scope straight to
/// author.
#[test]
fn a_power_learn_launch_keeps_its_walkthrough_stop_and_runs_its_scope_step_first() {
    let w = Worker::scripted(|i, _| {
        if i.unit.id.ends_with(":pa-scope") {
            turn(&pa_output("SCOPE {\"touch\":[\"README.md\"]}"), None)
        } else {
            hold()
        }
    });
    let e = engine("pwl", w.clone());
    let (path, _head) = git_repo(&e.rig.dir);
    let repo = e
        .core
        .register_repo(crate::RepoSpec {
            name: "pwl".into(),
            root_path: path.to_string_lossy().into_owned(),
            registered_at: 0,
            git_url: None,
            repo_key: None,
        })
        .unwrap();
    launch_power_workflow(&e, "pl", &repo.id, "learn", None);
    wait_for("the unit after the PA scope step", || {
        e.worker.calls().len() >= 2
    });
    let calls = e.worker.calls();
    assert_eq!(
        calls[0].2, "pl:pa-scope",
        "the intake (scope) step runs first"
    );
    assert_eq!(
        calls[1].2, "pl:scope",
        "learn's own scope step runs before the build"
    );
    let v = view(&e, "pl");
    let ids: Vec<String> = v
        .units
        .iter()
        .filter_map(|u| u.id.rsplit(':').next().map(str::to_string))
        .collect();
    for kept in [
        "scope",
        "research",
        "synthesize",
        "walkthrough",
        "author",
        "review",
    ] {
        assert!(ids.iter().any(|i| i == kept), "{kept} is planned: {ids:?}");
    }
    assert!(v.session.power.is_some(), "it is still a power run");
    release_all(&w);
}

// The hand-off's floor runs the repo's checks in an OS write boundary; Windows has none the
// engine can arm, so there a code-verifying phase fails closed before any verdict (see the floor's
// own NOT_RUN). The send-back path is exercised where the floor can run.
#[cfg(not(windows))]
#[test]
fn a_hand_off_not_pass_goes_back_to_the_orchestrator_on_its_own() {
    if crate::validator::skip_in_container_floor(
        "a_hand_off_not_pass_goes_back_to_the_orchestrator_on_its_own",
    ) {
        return;
    }
    if crate::validator::skip_when_nested(
        "a_hand_off_not_pass_goes_back_to_the_orchestrator_on_its_own",
    ) {
        return;
    }
    let fix_turns = Arc::new(AtomicUsize::new(0));
    let reviews = Arc::new(AtomicUsize::new(0));
    let (turns, revs) = (fix_turns.clone(), reviews.clone());
    let w = Worker::scripted(move |i, _| {
        let phase = i.unit.id.rsplit(':').next().unwrap_or("").to_string();
        match phase.as_str() {
            "pa-scope" => turn(&pa_output("SCOPE {\"touch\":[\"README.md\"]}"), None),
            "fix" => match turns.fetch_add(1, AtomicOrdering::SeqCst) {
                0 => {
                    // A real change in the worktree, so the build's own floor has a tree to judge.
                    let wd = i.workdir.as_ref().expect("a worktree");
                    std::fs::write(wd.join("README.md"), "hello, power\n").unwrap();
                    turn("changed README.md\nHANDOFF: first try", None)
                }
                _ => hold(),
            },
            // The judges of the hand-off's pinned gates pass.
            "validator-agent" => turn("PASS", None),
            p if p.starts_with("review") || p == "verify" => {
                match revs.fetch_add(1, AtomicOrdering::SeqCst) {
                    0 => turn(
                        "ITEM 1: FAIL — the heading is gone (README.md:1)\nVERDICT: FAIL",
                        None,
                    ),
                    _ => hold(),
                }
            }
            _ => hold(),
        }
    });
    let e = engine("pw3", w.clone());
    let (path, _head) = git_repo(&e.rig.dir);
    let repo = e
        .core
        .register_repo(crate::RepoSpec {
            name: "pw3".into(),
            root_path: path.to_string_lossy().into_owned(),
            registered_at: 0,
            git_url: None,
            repo_key: None,
        })
        .unwrap();
    launch_power(&e, "ps", &repo.id);
    wait_for(
        "the build to be sent back after the review's NOT-PASS",
        || e.worker.calls().iter().filter(|c| c.2 == "ps:fix").count() >= 2,
    );
    let fixes: Vec<(u32, u32, String)> = e
        .worker
        .calls()
        .into_iter()
        .filter(|c| c.2 == "ps:fix")
        .collect();
    assert!(
        fixes[1].1 > fixes[0].1,
        "the rework is a new attempt: {fixes:?}"
    );
    let v = view(&e, "ps");
    let p = v.session.power.expect("power");
    assert_eq!(
        p.handoff.as_ref().map(|h| h.round),
        Some(2),
        "round 2 of the hand-off"
    );
    assert_eq!(p.operator_gates, 0, "no person answered anything");
    assert!(
        p.handoff
            .as_ref()
            .unwrap()
            .steps
            .iter()
            .any(|s| (s.step == "review" || s.step == "qe") && s.status == "failed"),
        "{:?}",
        p.handoff
    );
    release_all(&w);
}

/// (core#1216) The person's voice reaches the ORCHESTRATOR and nobody else: its first brief and
/// its rework round carry it; the PA's scope step, the hand-off's reviewers and the gate judges
/// are briefed without it (evaluator independence never depends on the person's tone settings).
/// Requires the hand-off floor's OS write boundary to arm: Windows and the container floor
/// cannot arm it, so the hand-off fails closed before a reviewer runs and no rework round follows.
#[cfg(not(windows))]
#[test]
fn only_the_orchestrator_hears_the_voice_never_the_pa_reviewers_or_judges() {
    if crate::validator::skip_in_container_floor(
        "only_the_orchestrator_hears_the_voice_never_the_pa_reviewers_or_judges",
    ) {
        return;
    }
    if crate::validator::skip_when_nested(
        "only_the_orchestrator_hears_the_voice_never_the_pa_reviewers_or_judges",
    ) {
        return;
    }
    const MARK: &str = "Your name with the person is \"Rook\"";
    let prompts: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let fix_turns = Arc::new(AtomicUsize::new(0));
    let reviews = Arc::new(AtomicUsize::new(0));
    let (seen, turns, revs) = (prompts.clone(), fix_turns.clone(), reviews.clone());
    let w = Worker::scripted(move |i, _| {
        let phase = i.unit.id.rsplit(':').next().unwrap_or("").to_string();
        seen.lock()
            .unwrap()
            .push((phase.clone(), i.unit.description.clone()));
        match phase.as_str() {
            "pa-scope" => turn(&pa_output("SCOPE {\"touch\":[\"README.md\"]}"), None),
            "fix" => match turns.fetch_add(1, AtomicOrdering::SeqCst) {
                0 => {
                    let wd = i.workdir.as_ref().expect("a worktree");
                    std::fs::write(wd.join("README.md"), "hello, voice\n").unwrap();
                    turn("changed README.md\nHANDOFF: first try", None)
                }
                _ => hold(),
            },
            "validator-agent" => turn("PASS", None),
            p if p.starts_with("review") || p == "verify" => {
                match revs.fetch_add(1, AtomicOrdering::SeqCst) {
                    0 => turn(
                        "ITEM 1: FAIL — the heading is gone (README.md:1)\nVERDICT: FAIL",
                        None,
                    ),
                    _ => hold(),
                }
            }
            _ => hold(),
        }
    });
    let e = engine("pwv", w.clone());
    let (path, _head) = git_repo(&e.rig.dir);
    let repo = e
        .core
        .register_repo(crate::RepoSpec {
            name: "pwv".into(),
            root_path: path.to_string_lossy().into_owned(),
            registered_at: 0,
            git_url: None,
            repo_key: None,
        })
        .unwrap();
    let voice = format!("## Voice\n\n- {MARK}.\n- Keep it short.\n");
    launch_power_voiced(&e, "pv", &repo.id, Some(voice));
    // (core#1794) Wait on the briefs themselves: the worker records a dispatch before its script
    // runs, so a dispatch count can reach 2 while the second brief is not yet recorded.
    wait_for(
        "the rework round's brief after the review's NOT-PASS",
        || {
            prompts
                .lock()
                .unwrap()
                .iter()
                .filter(|(p, _)| p == "fix")
                .count()
                >= 2
        },
    );
    let prompts = prompts.lock().unwrap().clone();
    let fixes: Vec<&String> = prompts
        .iter()
        .filter(|(p, _)| p == "fix")
        .map(|(_, d)| d)
        .collect();
    assert_eq!(fixes.len(), 2, "{prompts:?}");
    for f in &fixes {
        assert!(f.contains(MARK), "the orchestrator hears the voice: {f}");
        assert!(
            f.contains(crate::power::VOICE_GOVERNANCE),
            "behind its governance line: {f}"
        );
    }
    let others: Vec<&(String, String)> = prompts.iter().filter(|(p, _)| p != "fix").collect();
    assert!(
        others.iter().any(|(p, _)| p == "pa-scope"),
        "the PA's scope step ran: {prompts:?}"
    );
    assert!(
        others
            .iter()
            .any(|(p, _)| p.starts_with("review") || p == "verify" || p == "validator-agent"),
        "a hand-off reviewer or judge ran: {prompts:?}"
    );
    for (p, d) in others {
        assert!(!d.contains(MARK), "{p} must not hear the voice: {d}");
        assert!(!d.contains("## Voice"), "{p} must not hear the voice: {d}");
    }
    assert_eq!(
        view(&e, "pv").session.power.unwrap().voice.as_deref(),
        Some(format!("## Voice\n\n- {MARK}.\n- Keep it short.").as_str()),
        "kept on the run (trimmed) for a rework round or a restart"
    );
    release_all(&w);
}

/// (core#1216) A voice over the bound refuses the launch with nothing persisted.
#[test]
fn an_oversized_voice_refuses_the_launch() {
    let w = Worker::scripted(|_, _| hold());
    let e = engine("pwvx", w.clone());
    let (path, _head) = git_repo(&e.rig.dir);
    let repo = e
        .core
        .register_repo(crate::RepoSpec {
            name: "pwvx".into(),
            root_path: path.to_string_lossy().into_owned(),
            registered_at: 0,
            git_url: None,
            repo_key: None,
        })
        .unwrap();
    let err = e
        .core
        .launch_run(LaunchSpec {
            scope: None,
            base_ref: None,
            project_id: None,
            problem: "too much voice".into(),
            clis: vec![cli("a"), cli("b")],
            entity_mode: crate::EntityMode::Shared,
            session_id: "pvx".into(),
            human_confirm: HumanConfirm::None,
            auto_deliver: false,
            repo_ref: Some(repo.id.clone()),
            workflow: Some("bug".into()),
            extra_write_roots: Vec::new(),
            extra_read_roots: Vec::new(),
            optional_read_roots: Vec::new(),
            project_graph: None,
            plan: None,
            deliver_step: None,
            exclude_seats: Vec::new(),
            evidence_root: None,
            primary: Some("a".into()),
            reduced_assurance: false,
            helper_gate_seats: Vec::new(),
            rigor_profile: None,
            stand_in: Default::default(),
            power: true,
            voice: Some("x".repeat(crate::power::VOICE_MAX_BYTES + 1)),
            deliverables: Vec::new(),
            qe_acceptance: Default::default(),
        })
        .expect_err("refused");
    assert!(err.to_string().contains("voice"), "{err}");
    assert!(
        !e.core
            .sessions_detail()
            .unwrap()
            .iter()
            .any(|v| v.session.id == "pvx"),
        "nothing persisted"
    );
    assert!(e.worker.calls().is_empty(), "nothing ran");
    release_all(&w);
}

fn power_engine(name: &str, w: Arc<Worker>, run: &str) -> Engine {
    let e = engine(name, w);
    let (path, _head) = git_repo(&e.rig.dir);
    let repo = e
        .core
        .register_repo(crate::RepoSpec {
            name: name.into(),
            root_path: path.to_string_lossy().into_owned(),
            registered_at: 0,
            git_url: None,
            repo_key: None,
        })
        .unwrap();
    launch_power(&e, run, &repo.id);
    e
}

// The hand-off's floor runs the repo's checks in an OS write boundary; Windows has none the
// engine can arm, so there a code-verifying phase fails closed before any verdict (see the floor's
// own NOT_RUN). The send-back path is exercised where the floor can run.
#[cfg(not(windows))]
#[test]
fn a_hand_off_that_keeps_failing_goes_back_three_rounds_then_waits_for_the_operator() {
    if crate::validator::skip_in_container_floor(
        "a_hand_off_that_keeps_failing_goes_back_three_rounds_then_waits_for_the_operator",
    ) {
        return;
    }
    if crate::validator::skip_when_nested(
        "a_hand_off_that_keeps_failing_goes_back_three_rounds_then_waits_for_the_operator",
    ) {
        return;
    }
    let w = Worker::scripted(move |i, _| {
        let phase = i.unit.id.rsplit(':').next().unwrap_or("").to_string();
        match phase.as_str() {
            "pa-scope" => turn(&pa_output("SCOPE {\"touch\":[\"README.md\"]}"), None),
            "fix" => {
                let wd = i.workdir.as_ref().expect("a worktree");
                std::fs::write(wd.join("README.md"), format!("try {}\n", i.attempt)).unwrap();
                turn("changed README.md\nHANDOFF: try again", None)
            }
            "validator-agent" => turn("PASS", None),
            "verify" => turn(
                "ITEM 1: FAIL — still wrong (README.md:1)\nVERDICT: FAIL",
                None,
            ),
            _ => hold(),
        }
    });
    let e = power_engine("pw4", w.clone(), "pc");
    wait_for(
        "the third round to fail and the run to wait for a person",
        || {
            let v = view(&e, "pc");
            v.session.status == SessionStatus::AwaitingHuman
                && v.session
                    .power
                    .as_ref()
                    .and_then(|p| p.handoff.as_ref())
                    .is_some_and(|h| h.steps.iter().filter(|s| s.status == "failed").count() >= 3)
        },
    );
    let fixes = e.worker.calls().iter().filter(|c| c.2 == "pc:fix").count();
    assert_eq!(fixes, 3, "three hand-off rounds, then no fourth on its own");
    let p = view(&e, "pc").session.power.unwrap();
    assert_eq!(p.handoff.as_ref().unwrap().round, 3);
    assert_eq!(p.operator_gates, 0);
    release_all(&w);
}

#[test]
fn an_operator_raise_is_a_floor_held_for_the_plan_and_rigor_is_never_lowered_on_request() {
    let w = Worker::scripted(move |i, _| {
        if i.unit.id.ends_with(":pa-scope") {
            turn(&pa_output("SCOPE {\"touch\":[\"README.md\"]}"), None)
        } else {
            hold()
        }
    });
    let e = power_engine("pw5", w.clone(), "pr");
    wait_for("the orchestrator's first turn", || {
        e.worker.calls().iter().any(|c| c.2 == "pr:fix")
    });
    let st = e
        .core
        .raise_rigor(
            "pr",
            crate::power::Rigor::Highest,
            "local (human)",
            "touches sign-in",
        )
        .expect("a raise");
    assert_eq!(st.rigor, Some(crate::power::Rigor::Highest));
    assert!(st
        .floors
        .iter()
        .any(|f| f.by == "operator" && f.rigor == crate::power::Rigor::Highest));
    assert_eq!(st.history.last().unwrap().trigger, "operator");
    let tp = view(&e, "pr").session.team_plan.unwrap();
    assert_eq!(
        tp.rescored.as_ref().map(|r| r.score),
        Some(70),
        "the raise is held for the plan's next boundary"
    );
    let err = e
        .core
        .raise_rigor("pr", crate::power::Rigor::High, "local (human)", "lower it")
        .unwrap_err();
    assert!(format!("{err:#}").contains("conflict"), "{err:#}");
    // The switch: off is always allowed and recorded with its actor; on again while available.
    let off = e
        .core
        .set_power_mode("pr", false, "local (human)", Some("needs design".into()))
        .unwrap();
    assert!(!off.on);
    let t = off.toggles.last().unwrap();
    assert_eq!((t.on, t.by.as_str()), (false, "local (human)"));
    assert_eq!(off.history.last().unwrap().trigger, "toggle");
    assert!(
        e.core
            .set_power_mode("pr", true, "local (human)", None)
            .unwrap()
            .on
    );
    release_all(&w);
}

/// (wicked-core#1209, rig run 1d372696) A hand-off step whose unit COUNTED reads "passed" at once,
/// not when the next unit dispatches: the QE step read "running" for the whole deliver-gate wait.
#[cfg(not(windows))]
#[test]
fn a_counted_hand_off_step_reads_passed_before_the_next_unit_dispatches() {
    if crate::validator::skip_in_container_floor(
        "a_counted_hand_off_step_reads_passed_before_the_next_unit_dispatches",
    ) {
        return;
    }
    if crate::validator::skip_when_nested(
        "a_counted_hand_off_step_reads_passed_before_the_next_unit_dispatches",
    ) {
        return;
    }
    let w = Worker::scripted(move |i, _| {
        let phase = i.unit.id.rsplit(':').next().unwrap_or("").to_string();
        match phase.as_str() {
            "pa-scope" => turn(&pa_output("SCOPE {\"touch\":[\"README.md\"]}"), None),
            "fix" => {
                let wd = i.workdir.as_ref().expect("a worktree");
                std::fs::write(wd.join("README.md"), "hello, power\n").unwrap();
                turn("changed README.md\nHANDOFF: done", None)
            }
            // (DES-RULE-CHECK-001) The review's rule check asks the same judge identity.
            "validator-agent" => match crate::rule_check::stub_rule_verdicts(&i.unit.description) {
                Some(v) => turn(&v, None),
                None => turn("PASS", None),
            },
            p if p.starts_with("review") || p == "verify" => turn(
                "ITEM 1: PASS — the heading is right (README.md:1)\nVERDICT: PASS",
                None,
            ),
            _ => hold(),
        }
    });
    let e = power_engine("pw9", w.clone(), "pk");
    wait_for("a hand-off step to count", || {
        let v = view(&e, "pk");
        v.units
            .iter()
            .any(|u| handoff_unit(u) && u.status == crate::domain::UnitStatus::Done)
    });
    let v = view(&e, "pk");
    let p = v.session.power.clone().expect("power");
    let steps = &p.handoff.as_ref().expect("a hand-off").steps;
    for u in v
        .units
        .iter()
        .filter(|u| handoff_unit(u) && u.status == crate::domain::UnitStatus::Done)
    {
        let last = steps
            .iter()
            .rev()
            .find(|s| s.ord == Some(u.ord))
            .unwrap_or_else(|| panic!("unit {} has a step: {steps:?}", u.ord));
        assert_eq!(
            last.status, "passed",
            "unit {} counted, so its step passed: {steps:?}",
            u.ord
        );
    }
    release_all(&w);
}

#[cfg(not(windows))]
fn handoff_unit(u: &crate::domain::WorkUnit) -> bool {
    matches!(
        u.catalog.as_deref(),
        Some("review" | "critique" | "security_review" | "test")
    )
}

/// (core#1520) turn 1 hears only this attempt's notes; persisted amendment history stays intact.
#[test]
fn a_redispatched_build_briefs_only_the_current_attempts_notes() {
    use wicked_apps_core::ToNode;

    let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
    let session: crate::domain::AgentSession = serde_json::from_value(json!({
        "id": "notes", "workflow_id": "wf", "problem": "fix it",
        "entity_mode": crate::EntityMode::Shared, "clis": ["a"],
        "status": SessionStatus::Executing, "attempt": 3,
        "power": crate::power::PowerState::launched(true, 0)
    }))
    .unwrap();
    let mut unit = crate::domain::WorkUnit::pending("notes:fix", "notes", 0, "authored task");
    unit.catalog = Some("build".into());
    unit.role = crate::workflow::PhaseRole::Creator;
    unit.last_attempt = Some(3);
    unit.assigned_cli = Some("a".into());
    unit.description
        .push_str(" (operator amendment: round one)");
    unit.description
        .push_str(" (operator amendment: round two)");
    for (attempt, text) in [(1, "round one"), (2, "round two")] {
        unit.operator_rulings.push(crate::domain::OperatorRuling {
            action: "amend".into(),
            text: text.into(),
            attempt,
            at: 1,
        });
    }
    crate::domain::put_node(&mut store, unit.to_node()).unwrap();
    let mut sink = crate::event_log::EventSink::default();
    let sent =
        crate::actor::power_dispatch(&mut store, &mut sink, &session, unit.clone(), false).unwrap();
    assert!(
        sent.description.starts_with("authored task\n"),
        "{}",
        sent.description
    );
    assert!(
        !sent.description.contains("round one"),
        "{}",
        sent.description
    );
    assert_eq!(sent.description.matches("round two").count(), 1);
    assert_eq!(
        crate::domain::session_units(&store, "notes").unwrap()[0].description,
        unit.description
    );
    crate::power::forget_run("notes");
}

/// (core#1520) a repeated note at a later attempt emits history; replay at that attempt is silent.
#[test]
fn a_repeated_note_emits_an_amendment_for_each_attempt() {
    let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
    let mut sink = crate::event_log::EventSink::default();
    let (tx, rx) = std::sync::mpsc::channel();
    sink.push(tx);
    let mut unit = crate::domain::WorkUnit::pending("repeat:fix", "repeat", 0, "fix it");
    for attempt in [1, 2, 2] {
        unit.last_attempt = Some(attempt);
        crate::actor::amend_unit(
            &mut store,
            &mut sink,
            "repeat",
            &mut unit,
            "keep heading",
            "creator",
        )
        .unwrap();
    }
    let events: Vec<_> = rx
        .try_iter()
        .filter_map(|ev| match ev {
            CoreEvent::UnitReworkAmended {
                amendment,
                updated_description,
                scope,
                ..
            } => Some((amendment, updated_description, scope)),
            _ => None,
        })
        .collect();
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0], events[1]);
    assert_eq!(events[1].2, "creator");
    assert_eq!(
        unit.description
            .matches(" (operator amendment: keep heading)")
            .count(),
        1
    );
    assert_eq!(unit.operator_rulings[0].attempt, 2);
}

/// (core#1178) an unmarked first turn hands off once and its checkpoint counts failed tests.
#[test]
fn an_unmarked_turn_hands_off_once_with_its_failed_test_count() {
    let w = Worker::scripted(|i, _| match i.unit.id.rsplit(':').next().unwrap_or("") {
        "pa-scope" => turn(&pa_output("SCOPE {\"touch\":[\"README.md\"]}"), None),
        "fix" => {
            let mut sink = crate::tool_activity::ToolActivitySink::new(
                &i.run_id,
                i.unit.ord,
                i.attempt,
                i.workdir.as_deref().unwrap(),
                Box::new(|_| {}),
            );
            sink.started("test", "Bash", &json!({"command": "npm test"}));
            sink.finished("test", false);
            turn("The work is done.", None)
        }
        _ => hold(),
    });
    let e = engine("unmarked-turn", w.clone());
    let (path, _) = git_repo(&e.rig.dir);
    let repo = e
        .core
        .register_repo(crate::RepoSpec {
            name: "unmarked".into(),
            root_path: path.to_string_lossy().into_owned(),
            registered_at: 0,
            git_url: None,
            repo_key: None,
        })
        .unwrap();
    launch_power(&e, "unmarked", &repo.id);
    wait_for("the first turn to finish", || {
        view(&e, "unmarked")
            .session
            .power
            .as_ref()
            .is_some_and(|p| p.turn_log.first().is_some_and(|t| t.ended_at.is_some()))
    });
    let p = view(&e, "unmarked").session.power.unwrap();
    assert_eq!(p.turn_log[0].outcome.as_deref(), Some("handoff"));
    assert_eq!(
        p.turn_log[0].summary.as_deref(),
        Some(
            "the turn ended with no CHECKPOINT or HANDOFF line; \
             the engine read it as the hand-off"
        )
    );
    assert_eq!(
        e.worker
            .calls()
            .iter()
            .filter(|c| c.2 == "unmarked:fix")
            .count(),
        1
    );
    let checkpoint = p
        .history
        .iter()
        .find(|r| r.trigger == "pre_handoff")
        .unwrap();
    assert_eq!(checkpoint.signals.as_ref().unwrap().struggle.failed_runs, 1);
    release_all(&w);
}

/// (core#1178) scope's RIGOR phases become durable floor steps even below their band.
#[test]
fn the_intake_qe_plan_adds_architecture_to_a_light_plan() {
    let w = Worker::scripted(|i, _| match i.unit.id.rsplit(':').next().unwrap_or("") {
        "pa-scope" => turn(
            &pa_output(
                "SCOPE {\"touch\":[\"README.md\"]}\n\
                 RIGOR {\"mandatoryPhases\":[{\"phase\":\"architecture\",\"why\":\"boundary\"}]}",
            ),
            None,
        ),
        _ => hold(),
    });
    let e = engine("intake-architecture", w.clone());
    let (path, _) = git_repo(&e.rig.dir);
    let repo = e
        .core
        .register_repo(crate::RepoSpec {
            name: "intake-architecture".into(),
            root_path: path.to_string_lossy().into_owned(),
            registered_at: 0,
            git_url: None,
            repo_key: None,
        })
        .unwrap();
    launch_power(&e, "architecture", &repo.id);
    wait_for("the scoped plan", || {
        view(&e, "architecture")
            .session
            .power
            .as_ref()
            .is_some_and(|p| p.plan.is_some())
    });
    let v = view(&e, "architecture");
    let state = v.session.team_plan.unwrap();
    let restored: crate::plan_gate::TeamPlanState =
        serde_json::from_value(serde_json::to_value(&state).unwrap()).unwrap();
    assert_eq!(restored.qe_phases, ["architecture".to_string()]);
    assert_eq!(
        state.max_score, 0,
        "the docs band has no architecture phase"
    );
    let accepted = state.accepted.unwrap();
    let step = accepted
        .steps
        .steps
        .iter()
        .find(|s| s.catalog == "architecture")
        .expect("the QE phase joins the plan");
    assert_eq!(
        step.floor_reason.as_deref(),
        Some("the intake QE plan requires it")
    );
    assert!(step.floor_rule.is_none());
    assert!(accepted.rules.is_empty());
    assert_eq!(state.qe_phases, ["architecture".to_string()]);
    release_all(&w);
}

/// (core#1475) a real ledger-backed QE denial survives the power escalation and build rewind.
#[test]
fn a_qe_failure_sends_its_ledger_findings_back_to_the_build() {
    use wicked_apps_core::ToNode;

    let review = crate::qe_acceptance::review::tests::review_with_ledger_reason(
        "FAIL",
        Some("IMPLEMENTATION_BUG — X"),
    );
    let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
    let mut power = crate::power::PowerState::launched(true, 0);
    power.orchestrator.ord = Some(1);
    let mut session: crate::domain::AgentSession = serde_json::from_value(json!({
        "id": "qe-reason", "workflow_id": "wf", "problem": "fix it",
        "entity_mode": crate::EntityMode::Shared, "clis": ["a", "b"],
        "status": SessionStatus::Executing, "unit_ix": 1, "power": power
    }))
    .unwrap();
    crate::domain::put_node(&mut store, session.to_node()).unwrap();
    let mut build = crate::domain::WorkUnit::pending("qe-reason:fix", "qe-reason", 1, "fix it");
    build.role = crate::workflow::PhaseRole::Creator;
    build.assigned_cli = Some("a".into());
    build.status = crate::domain::UnitStatus::Done;
    build.last_attempt = Some(0);
    crate::domain::put_node(&mut store, build.to_node()).unwrap();
    let mut qe = crate::domain::WorkUnit::pending("qe-reason:qe", "qe-reason", 2, "check it");
    qe.role = crate::workflow::PhaseRole::Evaluator;
    qe.catalog = Some("test".into());
    qe.assigned_cli = Some("b".into());
    qe.status = crate::domain::UnitStatus::Rejected;
    qe.last_attempt = Some(0);
    qe.denial = crate::qe_acceptance::review::denial(&review);
    qe.denial_reason = qe.denial.as_ref().map(|d| d.reason.clone());
    qe.qe_review = Some(review);
    crate::domain::put_node(&mut store, qe.to_node()).unwrap();
    let mut sink = crate::event_log::EventSink::default();
    let (events, seen) = std::sync::mpsc::channel();
    sink.push(events);
    let (tx, rx) = std::sync::mpsc::channel();
    crate::actor::escalate_denied_unit(
        &mut store,
        &mut sink,
        &tx,
        &mut session,
        &qe,
        0,
        false,
        true,
        false,
        "",
    )
    .unwrap();
    let (decision, actor) = rx
        .try_iter()
        .find_map(|cmd| match cmd {
            Command::ConfirmGate {
                decision, actor, ..
            } => Some((decision, actor)),
            _ => None,
        })
        .expect("power answers the escalation");
    assert_eq!(actor.as_deref(), Some(crate::power::HANDOFF_ACTOR));
    assert!(matches!(decision, HumanDecision::RequestChanges { .. }));
    let runner: Arc<dyn StepRunner> = Worker::scripted(|_, _| turn("HANDOFF: done", None));
    crate::actor::confirm_gate_as(
        &mut store,
        &mut sink,
        &runner,
        &tx,
        &mut std::collections::HashSet::new(),
        "qe-reason",
        decision,
        actor,
        &None,
        &None,
        uuid::Uuid::nil(),
        false,
    )
    .unwrap();
    let units = crate::domain::session_units(&store, "qe-reason").unwrap();
    assert!(units[0]
        .rework_amendment
        .as_deref()
        .unwrap()
        .contains("IMPLEMENTATION_BUG — X"));
    assert!(seen.try_iter().any(|ev| matches!(
        ev,
        CoreEvent::UnitReworkAmended { amendment, .. }
            if amendment.contains("IMPLEMENTATION_BUG — X")
    )));
}

/// (core#1585) boot supersedes the parked run's dead attempt without dispatching past its gate.
#[test]
fn boot_supersedes_dispatched_attempts_of_live_parked_runs() {
    use crate::domain::UnitStatus::{Distributed, Done, Pending};
    use wicked_apps_core::ToNode;

    for (status, in_flight, unit_status, last_attempt, bumped) in [
        (
            SessionStatus::AwaitingHuman,
            false,
            Distributed,
            Some(4),
            true,
        ),
        (SessionStatus::Planning, false, Distributed, Some(4), true),
        (
            SessionStatus::Distributing,
            false,
            Distributed,
            Some(4),
            true,
        ),
        (
            SessionStatus::AwaitingHuman,
            true,
            Distributed,
            Some(4),
            false,
        ),
        (SessionStatus::AwaitingHuman, false, Pending, Some(4), false),
        (SessionStatus::AwaitingHuman, false, Done, Some(4), false),
        (
            SessionStatus::AwaitingHuman,
            false,
            Distributed,
            None,
            false,
        ),
        (SessionStatus::Failed, false, Distributed, Some(4), false),
        (SessionStatus::Completed, false, Distributed, Some(4), false),
        (SessionStatus::Cancelled, false, Distributed, Some(4), false),
    ] {
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let session: crate::domain::AgentSession = serde_json::from_value(json!({
            "id": "parked", "workflow_id": "wf", "problem": "fix it",
            "entity_mode": crate::EntityMode::Shared, "clis": ["a"],
            "status": status, "attempt": 4
        }))
        .unwrap();
        crate::domain::put_node(&mut store, session.to_node()).unwrap();
        let mut unit = crate::domain::WorkUnit::pending("parked:fix", "parked", 1, "fix it");
        unit.status = unit_status;
        unit.last_attempt = last_attempt;
        crate::domain::put_node(&mut store, unit.to_node()).unwrap();
        let w = Worker::scripted(|_, _| turn("unexpected dispatch", None));
        let runner: Arc<dyn StepRunner> = w.clone();
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut sink = crate::event_log::EventSink::default();
        let mut flying = std::collections::HashSet::new();
        if in_flight {
            flying.insert("parked".to_string());
        }
        crate::actor::redrive_executing_sessions(
            &mut store,
            &mut sink,
            &runner,
            &tx,
            &mut flying,
            &None,
            &None,
            uuid::Uuid::nil(),
            false,
        );
        let after = crate::domain::get_session(&store, "parked")
            .unwrap()
            .unwrap();
        assert_eq!(after.status, status);
        assert_eq!(
            after.attempt,
            if bumped { 5 } else { 4 },
            "{status:?}, {in_flight}, {unit_status:?}, {last_attempt:?}"
        );
        assert!(w.calls().is_empty(), "boot must leave the gate held");
        assert_eq!(
            crate::domain::session_units(&store, "parked").unwrap()[0],
            unit
        );
    }
}

/// (core#2145) J1 run 773886a0's review output: a TRUE finding about the map, then the verdict.
const MAP_FINDING: &str = "The map says mean is wrong for every non-empty input. It is not: \
    mean([0,4]) = sum([0,4]) / 2 = 2, the true mean (src/math.js:11-13); the i = 1 bug in sum \
    only shows when xs[0] != 0.";

/// (core#2145) A creator-free preset's run parked on its review's denial: the REAL preset's units
/// (`plan_from_def` over the composed built-in), every earlier step Done, the last step Rejected
/// with the evaluator's verdict exactly as the fold writes it (pipeline.rs:1805-1808:
/// `UnitDenial::new("evaluator_verdict", parse_evaluator_verdict(output).denial_reason())`) and
/// its `denials_behind` record built by the fold's own writer (`pipeline::fold_record`: the winner,
/// phase cleared, then `behind`, the layers the fold ranked after it). Power on with no build
/// step: J1's `orchestrator.ord` is null.
fn parked_on_review(
    store: &mut dyn wicked_apps_core::GraphStore,
    run: &str,
    preset: &str,
    review_output: &str,
    behind: Vec<crate::domain::UnitDenial>,
    power_on: bool,
) -> (crate::domain::AgentSession, Vec<crate::domain::WorkUnit>) {
    use wicked_apps_core::ToNode;
    let steps = crate::catalog::builtin_preset(preset).unwrap();
    let def = crate::plan::compose(
        crate::catalog::catalog(),
        &PlanSteps {
            steps,
            ..Default::default()
        },
    )
    .unwrap();
    let mut units = crate::plan::plan_from_def(&def, "explain how mean works", run);
    let last = units.len() - 1;
    for u in &mut units[..last] {
        u.status = crate::domain::UnitStatus::Done;
        u.last_attempt = Some(0);
        u.assigned_cli = Some("a".into());
    }
    let verdict = crate::validator::parse_evaluator_verdict(review_output);
    let review = &mut units[last];
    review.assigned_cli = Some("b".into());
    review.status = crate::domain::UnitStatus::Rejected;
    review.last_attempt = Some(0);
    let mut denial = crate::domain::UnitDenial::new("evaluator_verdict", verdict.denial_reason());
    // `apply_unit` names the phase on the outcome's denial (J1: `"phase": "unit-2"`).
    denial.phase = Some(format!("unit-{}", review.ord));
    review.denial_reason = Some(denial.reason.clone());
    // The record as the fold writes it: the winner too, then the layers ranked behind it.
    review.denials_behind = Some(crate::pipeline::fold_record(
        Some(denial.clone()),
        Some(denial.clone()),
        behind,
    ));
    review.denial = Some(denial);
    let session: crate::domain::AgentSession = serde_json::from_value(json!({
        "id": run, "workflow_id": preset, "problem": "explain how mean works",
        "entity_mode": crate::EntityMode::Shared, "clis": ["a", "b"],
        "status": SessionStatus::Executing, "unit_ix": last,
        "power": crate::power::PowerState::launched(power_on, 0)
    }))
    .unwrap();
    crate::domain::put_node(store, session.to_node()).unwrap();
    for u in &units {
        crate::domain::put_node(store, u.to_node()).unwrap();
    }
    (session, units)
}

/// (core#2145) Escalate the parked review as the fold does; the engine's own answer, if any.
fn escalate_review(
    store: &mut dyn wicked_apps_core::GraphStore,
    session: &mut crate::domain::AgentSession,
    review: &crate::domain::WorkUnit,
    hook_denied: bool,
) -> (
    Option<(HumanDecision, Option<String>)>,
    std::sync::mpsc::Receiver<CoreEvent>,
) {
    let mut sink = crate::event_log::EventSink::default();
    let (events, seen) = std::sync::mpsc::channel();
    sink.push(events);
    let (tx, rx) = std::sync::mpsc::channel();
    crate::actor::escalate_denied_unit(
        store,
        &mut sink,
        &tx,
        session,
        review,
        0,
        hook_denied,
        true,
        true,
        "",
    )
    .unwrap();
    let answer = rx.try_iter().find_map(|cmd| match cmd {
        Command::ConfirmGate {
            decision, actor, ..
        } => Some((decision, actor)),
        _ => None,
    });
    (answer, seen)
}

#[test]
fn a_manual_report_review_returns_the_finding_to_its_author_only_on_request() {
    let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
    let run = "manual-report";
    let output = "ITEM 1: FAIL — The last section continues across the blank lines.\nVERDICT: FAIL";
    let (mut session, units) =
        parked_on_review(&mut store, run, "sourced-report", output, vec![], false);
    let (answer, _) = escalate_review(&mut store, &mut session, &units[2], false);
    assert!(answer.is_none());
    let gate = crate::actor::gate_actions::gate_actions(&store, run)
        .unwrap()
        .unwrap();
    assert_eq!(gate.ord, 3);
    assert!(gate
        .actions
        .iter()
        .any(|a| a.action == "request_changes" && a.intent == "send_back"));
    let (tx, _rx) = std::sync::mpsc::channel();
    let mut sink = crate::event_log::EventSink::default();
    let runner: Arc<dyn StepRunner> = Worker::scripted(|_, _| turn("revised report", None));
    crate::actor::confirm_gate_as(
        &mut store,
        &mut sink,
        &runner,
        &tx,
        &mut std::collections::HashSet::new(),
        run,
        HumanDecision::RequestChanges {
            note: Some("Check the cited range.".into()),
        },
        None,
        &None,
        &None,
        uuid::Uuid::nil(),
        false,
    )
    .unwrap();
    let saved = crate::domain::session_units(&store, run).unwrap();
    assert_eq!(saved[0].status, crate::domain::UnitStatus::Done);
    assert_eq!(saved[1].rework_of, Some(3));
    let note = saved[1].rework_amendment.as_deref().unwrap();
    assert!(note.contains("the blank lines"), "{note}");
    assert!(note.contains("Check the cited range."), "{note}");
    assert_eq!(saved[2].status, crate::domain::UnitStatus::Pending);
    assert_eq!(saved[1].assigned_cli.as_deref(), Some("a"));
    assert_eq!(saved[2].assigned_cli.as_deref(), Some("b"));
    assert_eq!(saved[2].rubric.as_deref(), Some("fidelity-to-source"));
}

/// (core#2145) The run 773886a0 shape: analyze-codebase's neutral `map`, then its `check` whose
/// evaluator says an explicit `VERDICT: FAIL` with a true finding, nothing else denying, power on
/// with no build step. The hand-off sends the findings back to the map on its own, through the
/// ordinary audited `request_changes` arm, and the map re-runs with them.
#[test]
fn an_explicit_review_fail_on_analyze_codebase_reworks_the_map_on_its_own() {
    let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
    let run = "rework-map";
    let output = format!("{MAP_FINDING}\nVERDICT: FAIL");
    let (mut session, units) =
        parked_on_review(&mut store, run, "analyze-codebase", &output, vec![], true);
    let (answer, seen) = escalate_review(&mut store, &mut session, &units[1], false);
    let (decision, actor) = answer.expect("the hand-off answers the review's FAIL");
    assert_eq!(actor.as_deref(), Some(crate::power::HANDOFF_ACTOR));
    let HumanDecision::RequestChanges { note: Some(note) } = &decision else {
        panic!("a send-back with its note: {decision:?}");
    };
    assert!(note.contains("unit 1"), "{note}");
    assert!(
        !note.contains("orchestrator"),
        "no orchestrator here: {note}"
    );
    assert!(seen.try_iter().any(|ev| matches!(
        ev,
        CoreEvent::PowerHandoffStepped {
            round: 1,
            max_rounds: 3,
            ..
        }
    )));
    let (tx, _rx) = std::sync::mpsc::channel();
    let mut sink = crate::event_log::EventSink::default();
    let runner: Arc<dyn StepRunner> = Worker::scripted(|_, _| turn("the map, again", None));
    crate::actor::confirm_gate_as(
        &mut store,
        &mut sink,
        &runner,
        &tx,
        &mut std::collections::HashSet::new(),
        run,
        decision,
        actor,
        &None,
        &None,
        uuid::Uuid::nil(),
        false,
    )
    .unwrap();
    let units = crate::domain::session_units(&store, run).unwrap();
    assert_eq!(units[0].rework_of, Some(2));
    assert!(units[0]
        .rework_amendment
        .as_deref()
        .unwrap()
        .contains("mean([0,4]) = sum([0,4]) / 2 = 2"));
    let session = crate::domain::get_session(&store, run).unwrap().unwrap();
    assert_eq!(session.power.unwrap().handoff.unwrap().round, 2);
    // The check's next run is its hand-off round: `running` at dispatch, `passed` once it counts,
    // so a run whose re-map passes does not keep a failed review as its latest row.
    let mut sink = crate::event_log::EventSink::default();
    crate::actor::power_gate::on_dispatch(&mut store, &mut sink, run, &units[1]);
    let status = |store: &dyn wicked_apps_core::GraphStore| {
        let s = crate::domain::get_session(store, run).unwrap().unwrap();
        let h = s.power.unwrap().handoff.unwrap();
        let row = h.steps.iter().rev().find(|r| r.ord == Some(2)).unwrap();
        (row.step.clone(), row.status.clone())
    };
    assert_eq!(
        status(&store),
        ("review".to_string(), "running".to_string())
    );
    crate::actor::power_gate::on_counted(&mut store, &mut sink, run, 2);
    assert_eq!(status(&store), ("review".to_string(), "passed".to_string()));
}

/// (core#2145) The hand-off's budget is the build's: the third NOT-PASS asks the operator.
#[test]
fn the_maps_rework_stops_at_the_hand_off_cap() {
    let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
    let run = "rework-map-cap";
    let output = format!("{MAP_FINDING}\nVERDICT: FAIL");
    let (mut session, units) =
        parked_on_review(&mut store, run, "analyze-codebase", &output, vec![], true);
    session.power.as_mut().unwrap().handoff = Some(crate::power::Handoff {
        round: crate::power::MAX_HANDOFF_ROUNDS,
        max_rounds: crate::power::MAX_HANDOFF_ROUNDS,
        steps: Vec::new(),
    });
    let (answer, _) = escalate_review(&mut store, &mut session, &units[1], false);
    assert!(answer.is_none(), "{answer:?}");
}

/// (core#2145, coord ruling 12:26Z) Only an explicit parsed `VERDICT: FAIL` with nothing else
/// denying, on a producer that opted in, takes the automatic round. Every other shape opens the
/// operator's gate as before.
#[test]
fn a_review_denial_that_is_not_an_explicit_lone_fail_on_a_marked_producer_keeps_the_gate() {
    let fail = format!("{MAP_FINDING}\nVERDICT: FAIL");
    let judge = crate::domain::UnitDenial::new("agent_validator", "REJECT: the report is unsound");
    let cases: Vec<(&str, &str, String, Vec<crate::domain::UnitDenial>)> = vec![
        // No verdict line: the same `evaluator_verdict` source, a MISSING head.
        (
            "missing-verdict",
            "analyze-codebase",
            MAP_FINDING.to_string(),
            vec![],
        ),
        // An empty token and a non-FAIL token: not an explicit FAIL either.
        (
            "empty-verdict",
            "analyze-codebase",
            format!("{MAP_FINDING}\nVERDICT:"),
            vec![],
        ),
        (
            "conditional",
            "analyze-codebase",
            format!("{MAP_FINDING}\nVERDICT: CONDITIONAL"),
            vec![],
        ),
        // The evaluator's FAIL outranks the judge's REJECT (pipeline.rs:2149); the judge is behind.
        (
            "judge-behind",
            "analyze-codebase",
            fail.clone(),
            vec![judge],
        ),
        // A broken steering rule and a judge that could not rule, each in the record beside it.
        (
            "rule-behind",
            "analyze-codebase",
            fail.clone(),
            vec![crate::domain::UnitDenial::new(
                crate::rule_check::DENIAL_SOURCE_BROKEN,
                "rule R1 is broken (src/math.js:4)",
            )],
        ),
        (
            "judge-unavailable-behind",
            "analyze-codebase",
            fail.clone(),
            vec![crate::domain::UnitDenial::new(
                crate::domain::DENIAL_SOURCE_JUDGE_UNAVAILABLE,
                "no judge seat could rule",
            )],
        ),
        // validate-docs' `claims` does not opt in: a FAIL there is the job's answer.
        ("validate-docs", "validate-docs", fail.clone(), vec![]),
    ];
    for (run, preset, output, behind) in cases {
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let (mut session, units) = parked_on_review(&mut store, run, preset, &output, behind, true);
        let (answer, _) = escalate_review(&mut store, &mut session, units.last().unwrap(), false);
        assert!(answer.is_none(), "{run}: {answer:?}");
        let session = crate::domain::get_session(&store, run).unwrap().unwrap();
        assert_eq!(session.status, SessionStatus::AwaitingHuman, "{run}");
    }
    // The marker unset on analyze-codebase's own map: the same FAIL keeps the gate.
    let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
    let (mut session, mut units) = parked_on_review(
        &mut store,
        "unmarked",
        "analyze-codebase",
        &fail,
        vec![],
        true,
    );
    let mut map = serde_json::to_value(&units[0]).unwrap();
    map.as_object_mut().unwrap().remove("rework_on_review_fail");
    units[0] = serde_json::from_value(map).unwrap();
    {
        use wicked_apps_core::ToNode;
        crate::domain::put_node(&mut store, units[0].to_node()).unwrap();
    }
    let (answer, _) = escalate_review(&mut store, &mut session, &units[1], false);
    assert!(answer.is_none(), "unmarked: {answer:?}");
    // A hook also denied the attempt: not a lone FAIL.
    let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
    let (mut session, units) = parked_on_review(
        &mut store,
        "hooked",
        "analyze-codebase",
        &fail,
        vec![],
        true,
    );
    let (answer, _) = escalate_review(&mut store, &mut session, &units[1], true);
    assert!(answer.is_none(), "hook-denied: {answer:?}");
    // The layers behind it are unknown (a unit from before the field): read as not empty.
    let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
    let (mut session, mut units) = parked_on_review(
        &mut store,
        "unknown-behind",
        "analyze-codebase",
        &fail,
        vec![],
        true,
    );
    units[1].denials_behind = None;
    {
        use wicked_apps_core::ToNode;
        crate::domain::put_node(&mut store, units[1].to_node()).unwrap();
    }
    let (answer, _) = escalate_review(&mut store, &mut session, &units[1], false);
    assert!(answer.is_none(), "unknown behind: {answer:?}");
}

/// (core#2145) The escalation prompt offers a send-back exactly when the gate takes one, on every
/// arm that offers it: (A) a marked producer before the review, (B) nothing before it, (C) an
/// unmarked producer before it. Power off, so the operator answers.
#[test]
fn the_escalation_prompt_offers_request_changes_only_where_the_gate_takes_it() {
    let fail = format!("{MAP_FINDING}\nVERDICT: FAIL");
    let arms: [(&str, &str); 6] = [
        ("generic", "evaluator_verdict"),
        ("judge", crate::domain::DENIAL_SOURCE_JUDGE_UNAVAILABLE),
        ("broken", crate::rule_check::DENIAL_SOURCE_BROKEN),
        ("unchecked", crate::rule_check::DENIAL_SOURCE_UNCHECKED),
        (
            "qe-inconclusive",
            crate::qe_acceptance::review::DENIAL_SOURCE_QE_INCONCLUSIVE,
        ),
        (
            "qe-unavailable",
            crate::qe_acceptance::review::DENIAL_SOURCE_QE_REVIEWER_UNAVAILABLE,
        ),
    ];
    // (shape, preset, how many units to drop from the front, expect a send-back, and what the
    // generic arm says of it)
    let shapes: [(&str, &str, usize, bool, &str); 4] = [
        (
            "marked",
            "analyze-codebase",
            0,
            true,
            "back to the step that produced the work (unit 1), which runs again with these findings",
        ),
        ("creator", "docs", 0, true, "back to the creator phase"),
        ("lone", "analyze-codebase", 1, false, ""),
        ("unmarked", "risk-analysis", 0, false, ""),
    ];
    for (shape, preset, drop, want, says) in shapes {
        for (arm, source) in arms {
            let run = format!("prompt-{shape}-{arm}");
            let mut seeded = wicked_apps_core::open_store(Some(":memory:")).unwrap();
            let (mut session, mut units) =
                parked_on_review(&mut seeded, &run, preset, &fail, vec![], false);
            if source != "evaluator_verdict" {
                let review = units.last_mut().unwrap();
                let d = crate::domain::UnitDenial::new(source, "the layer's reason");
                review.denial_reason = Some(d.reason.clone());
                review.denials_behind = Some(crate::pipeline::fold_record(
                    Some(d.clone()),
                    Some(d.clone()),
                    vec![],
                ));
                review.denial = Some(d);
            }
            // A lone review: the earlier steps are not part of the run.
            units.drain(..drop);
            for (i, u) in units.iter_mut().enumerate() {
                u.ord = i as u32 + 1;
            }
            session.unit_ix = units.len() - 1;
            // The gate reads what the store holds: persist the shape exactly as escalated.
            let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
            {
                use wicked_apps_core::ToNode;
                crate::domain::put_node(&mut store, session.to_node()).unwrap();
                for u in &units {
                    crate::domain::put_node(&mut store, u.to_node()).unwrap();
                }
            }
            let review = units.last().unwrap().clone();
            let (answer, _) = escalate_review(&mut store, &mut session, &review, false);
            assert!(answer.is_none(), "{run}: power is off");
            let prompt = crate::interaction::list_interactions(
                &store,
                Some(&run),
                Some(crate::interaction::InteractionStatus::Open),
            )
            .unwrap()
            .into_iter()
            .map(|r| r.prompt)
            .next()
            .expect("the gate is open");
            let offered = prompt.to_lowercase().contains("request changes");
            let taken = crate::actor::gate_actions::gate_actions(&store, &run)
                .unwrap()
                .expect("the run awaits a person")
                .actions
                .iter()
                .any(|a| a.action == "request_changes");
            assert_eq!(
                (offered, taken),
                (want, want),
                "{run}: prompt offers {offered}, gate takes {taken}: {prompt}"
            );
            if arm == "generic" && want {
                assert!(prompt.contains(says), "{run}: {prompt}");
            }
        }
    }
}

/// (core#2145, R-B r1 on #2146) J1 run 773886a0 through the REAL engine: a power launch of
/// analyze-codebase (no build step), its map runs, its check says an explicit `VERDICT: FAIL` with
/// a true finding, and the judge answers `judge`. The fold writes the unit's record itself
/// (`pipeline::fold_record` keeps the winning FAIL in `denials_behind`, as J1's saved record
/// shows). Returns how many times the map ran, whether its re-run carried the finding, and the
/// run once it settled: the map dispatched again, or the run waits for a person with no hand-off
/// round recorded (the automatic round records its row in the same write as the pause).
fn real_fold_of_the_reviews_fail(
    name: &str,
    judge: &'static str,
) -> (usize, bool, crate::domain::SessionView) {
    let maps = Arc::new(AtomicUsize::new(0));
    let checks = Arc::new(AtomicUsize::new(0));
    let carried = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (m, c, f) = (maps.clone(), checks.clone(), carried.clone());
    let w = Worker::scripted(move |i, _| {
        let phase = i.unit.id.rsplit(':').next().unwrap_or("").to_string();
        match phase.as_str() {
            "pa-scope" => turn(&pa_output("SCOPE {\"touch\":[]}"), None),
            "map" => {
                if m.fetch_add(1, AtomicOrdering::SeqCst) > 0
                    && i.unit
                        .rework_amendment
                        .as_deref()
                        .is_some_and(|a| a.contains("mean([0,4]) = sum([0,4]) / 2 = 2"))
                {
                    f.store(true, AtomicOrdering::SeqCst);
                }
                turn(
                    "mean is wrong for every non-empty input (src/math.js:11)",
                    None,
                )
            }
            "check" => match c.fetch_add(1, AtomicOrdering::SeqCst) {
                0 => turn(&format!("{MAP_FINDING}\nVERDICT: FAIL"), None),
                _ => hold(),
            },
            "validator-agent" => match crate::rule_check::stub_rule_verdicts(&i.unit.description) {
                Some(v) => turn(&v, None),
                None => turn(judge, None),
            },
            _ => hold(),
        }
    });
    let e = engine(name, w.clone());
    let (path, _head) = git_repo(&e.rig.dir);
    let repo = e
        .core
        .register_repo(crate::RepoSpec {
            name: name.into(),
            root_path: path.to_string_lossy().into_owned(),
            registered_at: 0,
            git_url: None,
            repo_key: None,
        })
        .unwrap();
    launch_power_workflow(&e, "pj1", &repo.id, "analyze-codebase", None);
    let settled = || {
        let v = view(&e, "pj1");
        maps.load(AtomicOrdering::SeqCst) >= 2
            || (v.session.status == SessionStatus::AwaitingHuman
                && v.session
                    .power
                    .as_ref()
                    .is_some_and(|p| p.handoff.is_none()))
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    while !settled() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let v = view(&e, "pj1");
    if !settled() {
        let events: Vec<String> = e
            .events
            .try_iter()
            .map(|ev| format!("{ev:?}").chars().take(600).collect())
            .collect();
        panic!(
            "unsettled: status {:?}, calls {:?}, events {events:#?}",
            v.session.status,
            e.worker.calls()
        );
    }
    release_all(&w);
    (
        maps.load(AtomicOrdering::SeqCst),
        carried.load(AtomicOrdering::SeqCst),
        v,
    )
}

/// (core#2145) The judge passes: the review's FAIL is the only denial, so the map re-runs once
/// with the findings on hand-off round 2, and no person answered anything.
#[test]
fn a_real_fold_of_the_reviews_fail_sends_the_map_back_on_its_own() {
    let (maps, carried, v) = real_fold_of_the_reviews_fail("pw2145", "PASS");
    let check = v
        .units
        .iter()
        .find(|u| u.id.ends_with(":check"))
        .expect("the check unit");
    assert_eq!(
        maps, 2,
        "the map re-runs with the findings; run {:?}, check denial {:?}, behind {:?}",
        v.session.status, check.denial, check.denials_behind
    );
    assert!(carried, "the re-run map is handed the review's finding");
    let p = v.session.power.expect("power");
    assert_eq!(p.handoff.as_ref().map(|h| h.round), Some(2));
    assert_eq!(p.operator_gates, 0, "no person answered anything");
}

/// (core#2145, coord ruling 12:26Z) The judge REJECTs the same review: its denial ranks behind the
/// evaluator's FAIL in the fold's record, so this is not a lone FAIL and the gate waits for a
/// person, with no hand-off round.
#[test]
fn a_real_fold_of_the_reviews_fail_with_the_judges_reject_keeps_the_gate() {
    let (maps, _, v) =
        real_fold_of_the_reviews_fail("pw2145j", "REJECT: the report's claims do not hold");
    let check = v
        .units
        .iter()
        .find(|u| u.id.ends_with(":check"))
        .expect("the check unit");
    assert_eq!(maps, 1, "no automatic re-run: {:?}", check.denials_behind);
    assert_eq!(v.session.status, SessionStatus::AwaitingHuman);
    assert!(
        check
            .denials_behind
            .as_ref()
            .is_some_and(|b| b.iter().any(|d| d.source == "agent_validator")),
        "the judge's REJECT is in the record: {:?}",
        check.denials_behind
    );
    assert!(v.session.power.unwrap().handoff.is_none());
}
