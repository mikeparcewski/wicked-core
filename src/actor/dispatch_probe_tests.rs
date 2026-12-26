//! (core#1390) A dispatch's worktree reads run off the actor: while a unit's probe is out, the
//! actor answers; when it lands, the unit runs on the tree it read; a probe whose run moved on is
//! dropped.

use super::HOLD;
use crate::workflow::{StepInput, StepOutput, StepRunner, StepStatus};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct NoCouncil;
impl wicked_council::types::Dispatcher for NoCouncil {
    fn dispatch(
        &self,
        cli: &crate::AgenticCli,
        _t: &wicked_council::CouncilTask,
    ) -> Option<wicked_council::types::Vote> {
        Some(wicked_council::types::Vote {
            cli: cli.key.clone(),
            recommendation: "x".into(),
            top_risk: "none".into(),
            change_my_mind: "no".into(),
            disqualifier: None,
            confidence: Default::default(),
            provenance: "stub".into(),
        })
    }
}

/// Records the units it ran and the baseline each was handed; answers with prose.
#[derive(Default)]
struct Seat {
    ran: Mutex<Vec<(u32, Option<String>)>>,
}
impl StepRunner for Seat {
    fn run_unit(&self, i: &StepInput) -> StepOutput {
        self.ran.lock().unwrap().push((
            i.unit.ord,
            i.unit.worktree_baseline.as_ref().map(|b| b.tree.clone()),
        ));
        StepOutput {
            run_id: i.run_id.clone(),
            unit_ix: i.unit_ix,
            attempt: i.attempt,
            output: "Did the step as asked; nothing else to report. ".repeat(8),
            status: StepStatus::Ok,
            usage: None,
            files: Vec::new(),
            tools: Vec::new(),
            governed: false,
        }
    }
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    // spawn-audit: test-only — a git fixture building the test's repository; it reads no engine state.
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn cli(key: &str) -> crate::AgenticCli {
    use wicked_council::types::{Category, Confidence, InputMode};
    crate::AgenticCli {
        key: key.into(),
        display_name: key.into(),
        binary: "/bin/true".into(),
        headless_invocation: "/bin/true {PROMPT}".into(),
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

const ONE_STEP: &str = r#"{"id":"probe-one","phases":[
  {"id":"one","kind":"build","gate":"auto","role":"neutral"}]}"#;

struct Fixture {
    dir: std::path::PathBuf,
    core: crate::Core,
    seat: Arc<Seat>,
    repo_ref: String,
}

fn fixture(tag: &str) -> Fixture {
    let dir = std::env::temp_dir().join(format!(
        "wicked-core-probe-{tag}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let repo = dir.join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "t@example.invalid"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("src/a.ts"), "export const a = 1;\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "init"]);
    let seat = Arc::new(Seat::default());
    let core = crate::Core::spawn_with_engine(
        dir.join("estate.db").to_string_lossy().into_owned(),
        Arc::new(NoCouncil),
        seat.clone(),
    );
    core.register_workflow(ONE_STEP).expect("def");
    let entry = core
        .register_repo(crate::RepoSpec {
            name: format!("probe-{tag}"),
            root_path: repo.to_string_lossy().into_owned(),
            registered_at: 1,
            git_url: None,
            repo_key: None,
        })
        .expect("register");
    Fixture {
        dir,
        core,
        seat,
        repo_ref: entry.id,
    }
}

fn launch(f: &Fixture, run: &str) {
    launch_with(f, run, crate::HumanConfirm::None)
}

fn launch_with(f: &Fixture, run: &str, human_confirm: crate::HumanConfirm) {
    f.core
        .launch_run(crate::LaunchSpec {
            scope: None,
            base_ref: None,
            project_id: None,
            problem: "Do the one step".into(),
            clis: vec![cli("a"), cli("b")],
            entity_mode: crate::EntityMode::Shared,
            session_id: run.into(),
            human_confirm,
            auto_deliver: false,
            repo_ref: Some(f.repo_ref.clone()),
            workflow: Some("probe-one".into()),
            extra_write_roots: Vec::new(),
            extra_read_roots: Vec::new(),
            optional_read_roots: Vec::new(),
            project_graph: None,
            plan: None,
            deliver_step: None,
            exclude_seats: Vec::new(),
            evidence_root: None,
            primary: None,
            reduced_assurance: true,
            helper_gate_seats: Vec::new(),
            rigor_profile: None,
            stand_in: Default::default(),
            power: false,
            voice: None,
            deliverables: Vec::new(),
            qe_acceptance: Default::default(),
        })
        .expect("launch");
}

/// Park the next probe of `run`; returns (entered, release).
fn hold(run: &str) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
    let (entered_tx, entered) = channel();
    let (release, release_rx) = channel();
    HOLD.lock()
        .unwrap()
        .get_or_insert_with(Default::default)
        .insert(run.to_string(), (entered_tx, release_rx));
    (entered, release)
}

fn status(f: &Fixture, run: &str) -> Option<crate::SessionStatus> {
    f.core
        .sessions_detail()
        .ok()?
        .into_iter()
        .find(|v| v.session.id == run)
        .map(|v| v.session.status)
}

#[test]
fn the_actor_answers_while_a_dispatch_reads_its_worktree_and_the_unit_runs_on_that_read() {
    let f = fixture("held");
    let run = format!("probe-held-{}", std::process::id());
    let (entered, release) = hold(&run);
    launch(&f, &run);
    entered
        .recv_timeout(Duration::from_secs(60))
        .expect("the dispatch hands its worktree read to the probe thread");
    // While the probe is held, the tree changes: the baseline must be the tree as the probe reads
    // it after release, not a tree read before.
    let view = f
        .core
        .sessions_detail()
        .unwrap()
        .into_iter()
        .find(|v| v.session.id == run)
        .expect("the run");
    let wt = std::path::PathBuf::from(view.session.workdir.clone().expect("a worktree"));
    assert_eq!(
        view.units[0].last_attempt, None,
        "the first pass persists nothing of the dispatch"
    );
    std::fs::write(wt.join("src/while-held.ts"), "export const h = 1;\n").unwrap();

    // The probe is out — on the actor's old path this was a snapshot on the actor thread, and
    // every command waited behind it.
    let t = Instant::now();
    f.core.ping();
    assert!(
        t.elapsed() < Duration::from_secs(2),
        "the actor answers while the probe reads ({:?})",
        t.elapsed()
    );
    assert!(
        f.seat.ran.lock().unwrap().is_empty(),
        "nothing runs before the probe lands"
    );

    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while f.seat.ran.lock().unwrap().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let ran = f.seat.ran.lock().unwrap().clone();
    assert_eq!(ran.len(), 1, "the unit runs once the probe lands: {ran:?}");
    let expected = crate::worktree_guard::snapshot(&wt, &f.dir.join("repo"))
        .expect("snapshot")
        .tree;
    assert_eq!(
        ran[0].1.as_deref(),
        Some(expected.as_str()),
        "it ran on the baseline the probe read after release (with the file written meanwhile)"
    );
    let stats = f.core.actor_stats();
    assert!(
        stats.commands.iter().any(|c| c.command == "DispatchProbed"),
        "the dispatch finished on the probe's answer: {stats:?}"
    );
    drop(f.core);
    let _ = std::fs::remove_dir_all(&f.dir);
}

#[test]
fn a_probe_whose_run_was_cancelled_meanwhile_is_dropped() {
    let f = fixture("cancel");
    let run = format!("probe-cancel-{}", std::process::id());
    let (entered, release) = hold(&run);
    launch(&f, &run);
    entered
        .recv_timeout(Duration::from_secs(60))
        .expect("the probe is out");
    f.core.cancel_run(&run).expect("cancel");
    release.send(()).unwrap();
    // The probe lands on a cancelled run: nothing is dispatched.
    let deadline = Instant::now() + Duration::from_secs(30);
    let answered = || {
        f.core
            .actor_stats()
            .commands
            .iter()
            .any(|c| c.command == "DispatchProbed")
    };
    while Instant::now() < deadline && !answered() {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(answered(), "the probe's answer landed (and was dropped)");
    std::thread::sleep(Duration::from_millis(200));
    assert!(f.seat.ran.lock().unwrap().is_empty(), "no unit ran");
    assert_eq!(status(&f, &run), Some(crate::SessionStatus::Cancelled));
    drop(f.core);
    let _ = std::fs::remove_dir_all(&f.dir);
}

/// (review of #1411, P1) A probe of a cancelled life of a run id never dispatches into a fresh
/// launch of the same id — not even one paused at a human gate on the same attempt and unit.
#[test]
fn a_probe_from_a_cancelled_life_never_dispatches_into_a_relaunch() {
    let f = fixture("relaunch");
    let run = format!("probe-relaunch-{}", std::process::id());
    let (entered, release) = hold(&run);
    launch(&f, &run);
    entered
        .recv_timeout(Duration::from_secs(60))
        .expect("the probe is out");
    f.core.cancel_run(&run).expect("cancel");
    launch_with(&f, &run, crate::HumanConfirm::All);
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline && status(&f, &run) != Some(crate::SessionStatus::AwaitingHuman)
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        status(&f, &run),
        Some(crate::SessionStatus::AwaitingHuman),
        "the relaunch waits at its human gate"
    );
    release.send(()).unwrap();
    let answered = || {
        f.core
            .actor_stats()
            .commands
            .iter()
            .any(|c| c.command == "DispatchProbed")
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline && !answered() {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(answered(), "the old probe's answer landed");
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        f.seat.ran.lock().unwrap().is_empty(),
        "nothing ran past the relaunch's human gate"
    );
    assert_eq!(status(&f, &run), Some(crate::SessionStatus::AwaitingHuman));
    drop(f.core);
    let _ = std::fs::remove_dir_all(&f.dir);
}

/// (review of #1411) The post-step tree reads run on the worker thread for every attempt the fold
/// treats as failed — a failed status or either fold tripwire — and only for those; a clean read
/// always rides along. Read through the probe's pinned git dir.
#[test]
fn post_step_reads_cover_every_attempt_the_fold_treats_as_failed() {
    let f = fixture("post");
    let repo = f.dir.join("repo");
    let git_dir = repo.join(".git").to_string_lossy().into_owned();
    let mut unit = crate::domain::WorkUnit::pending("p:s1", "p", 1, "do it");
    unit.author_probe = Some(crate::domain::AuthorProbe {
        seat: "a".into(),
        attempt: 0,
        tree: String::new(),
        git_dir: git_dir.clone(),
        binaries_before: Vec::new(),
    });
    let input = StepInput {
        base_commit: None,
        run_id: "p".into(),
        unit_ix: 0,
        attempt: 0,
        unit,
        workflow_id: "wf".into(),
        entity_mode: crate::EntityMode::Shared,
        workdir: Some(repo.clone()),
        governance: None,
        prior_outputs: vec![],
        elicitation_epoch: 0,
        process_gen: None,
        launch_seq: 0,
        required_skills: Vec::new(),
    };
    let out = |status: StepStatus, text: &str| StepOutput {
        run_id: "p".into(),
        unit_ix: 0,
        attempt: 0,
        output: text.into(),
        status,
        usage: None,
        files: Vec::new(),
        tools: Vec::new(),
        governed: false,
    };
    let (clean, tree) = super::super::post_step_reads(&input, &out(StepStatus::Ok, "done"));
    assert_eq!(clean, Some(true), "a clean tree reads clean");
    assert_eq!(tree, None, "a passing attempt reads no failure tree");
    let (_, tree) = super::super::post_step_reads(&input, &out(StepStatus::Failed, "boom"));
    let tree = tree.expect("a failed attempt with an author probe reads its tree");
    assert_eq!(tree.git_dir, git_dir);
    assert!(tree.tree.is_some(), "read through the probe's git dir");
    // The fold's no-op tripwire turns an Ok skill step into a failure: read the tree for it too.
    let mut skill = input.clone();
    skill.unit.skill_ref = Some("wicked-garden:x".into());
    let (_, tree) =
        super::super::post_step_reads(&skill, &out(StepStatus::Ok, "Unknown command: /x"));
    assert!(
        tree.is_some(),
        "an attempt the fold will fail reads its tree"
    );
    // Another attempt's probe is not this attempt's.
    let mut other = input.clone();
    other.attempt = 1;
    let mut failed_again = out(StepStatus::Failed, "boom");
    failed_again.attempt = 1;
    let (_, tree) = super::super::post_step_reads(&other, &failed_again);
    assert_eq!(tree, None);
    drop(f.core);
    let _ = std::fs::remove_dir_all(&f.dir);
}

/// (review of #1411) Through the shared worker entry point the fold's reads come back with the
/// result: an Ok step the fold's approval tripwire turns into a failure reads the tree it left.
#[test]
fn the_worker_entry_point_returns_the_folds_tree_reads() {
    struct Refused;
    impl StepRunner for Refused {
        fn run_unit(&self, i: &StepInput) -> StepOutput {
            let line = "ERROR codex_core::tools::router: error=exec_command failed: CreateProcess { message: \"Rejected(\\\"approval request failed\\\")\" }\n";
            StepOutput {
                run_id: i.run_id.clone(),
                unit_ix: i.unit_ix,
                attempt: i.attempt,
                output: line.repeat(5),
                status: StepStatus::Ok,
                usage: None,
                files: Vec::new(),
                tools: Vec::new(),
                governed: false,
            }
        }
    }
    let f = fixture("entry");
    let repo = f.dir.join("repo");
    let git_dir = repo.join(".git").to_string_lossy().into_owned();
    let mut unit = crate::domain::WorkUnit::pending("e:s1", "e", 1, "do it");
    unit.author_probe = Some(crate::domain::AuthorProbe {
        seat: "a".into(),
        attempt: 0,
        tree: String::new(),
        git_dir: git_dir.clone(),
        binaries_before: Vec::new(),
    });
    let input = StepInput {
        base_commit: None,
        run_id: "e".into(),
        unit_ix: 0,
        attempt: 0,
        unit,
        workflow_id: "wf".into(),
        entity_mode: crate::EntityMode::Shared,
        workdir: Some(repo.clone()),
        governance: None,
        prior_outputs: vec![],
        elicitation_epoch: 0,
        process_gen: None,
        launch_seq: 0,
        required_skills: Vec::new(),
    };
    let runner: Arc<dyn StepRunner> = Arc::new(Refused);
    let (output, _, evidence) = crate::cli_runner::run_unit_and_judge(
        &runner,
        &input,
        None,
        &|_: &str| {},
        &[],
        &[],
        &[],
        None,
        None,
        None,
        None,
        None,
        None,
    );
    assert_eq!(output.status, StepStatus::Ok, "the runner's own status");
    assert_eq!(evidence.worktree_clean, Some(true));
    assert_eq!(
        evidence.phase_scope, None,
        "not a pre-build unit: no phase-scope read"
    );
    let tree = evidence
        .tree_after_failure
        .expect("the fold will fail this attempt: its tree is read on the worker");
    assert_eq!(tree.git_dir, git_dir);
    assert!(tree.tree.is_some());
    drop(f.core);
    let _ = std::fs::remove_dir_all(&f.dir);
}

/// (core#1533, core#1542, coord review of #1713) The worker entry point hands the launch's stop to
/// the unit's floor: a floor whose launch a newer one superseded never starts, and says why. A
/// `None` anywhere between `run_unit_and_judge` and `floor_plan` runs the check and fails this.
#[test]
fn the_worker_entry_point_wires_the_launch_stop_into_the_units_floor() {
    struct Done;
    impl StepRunner for Done {
        fn run_unit(&self, i: &StepInput) -> StepOutput {
            StepOutput {
                run_id: i.run_id.clone(),
                unit_ix: i.unit_ix,
                attempt: i.attempt,
                output: "done".into(),
                status: StepStatus::Ok,
                usage: None,
                files: Vec::new(),
                tools: Vec::new(),
                governed: false,
            }
        }
    }
    let f = fixture("floor-stop");
    let repo = f.dir.join("repo");
    std::fs::create_dir_all(repo.join(".wicked")).unwrap();
    std::fs::write(
        repo.join(crate::repo_checks::CONFIG_PATH),
        r#"{"test":["sh","-c","touch floor-ran"]}"#,
    )
    .unwrap();
    let mut unit = crate::domain::WorkUnit::pending("s:s1", "s", 1, "do it");
    unit.repo_checks_floor = true;
    let input = StepInput {
        base_commit: None,
        run_id: "s".into(),
        unit_ix: 0,
        attempt: 0,
        unit,
        workflow_id: "wf".into(),
        entity_mode: crate::EntityMode::Shared,
        workdir: Some(repo.clone()),
        governance: None,
        prior_outputs: vec![],
        elicitation_epoch: 0,
        process_gen: None,
        launch_seq: 0,
        required_skills: Vec::new(),
    };
    let runner: Arc<dyn StepRunner> = Arc::new(Done);
    let (_, _, evidence) = crate::cli_runner::run_unit_and_judge(
        &runner,
        &input,
        None,
        &|_: &str| {},
        &[],
        &[],
        &[],
        None,
        None,
        None,
        None,
        Some(crate::repo_checks::FloorStop::new(|| Some("superseded"))),
        None,
    );
    let report = evidence.repo_checks.expect("the unit's floor was planned");
    assert!(
        report
            .sandbox_error
            .as_deref()
            .is_some_and(|e| e.contains("a newer launch superseded this attempt")),
        "{report:?}"
    );
    assert!(!report.passed);
    assert!(!repo.join("floor-ran").exists(), "the check never started");
    drop(f.core);
    let _ = std::fs::remove_dir_all(&f.dir);
}

/// (review of #1411) A probe read from a repository registration that changed while it ran (the
/// same repository id re-registered at another root) is not taken: the dispatch probes again.
#[test]
fn a_repository_reregistered_while_the_probe_ran_is_probed_again() {
    let f = fixture("rereg");
    let run = format!("probe-rereg-{}", std::process::id());
    let (entered, release) = hold(&run);
    launch(&f, &run);
    entered
        .recv_timeout(Duration::from_secs(60))
        .expect("the probe is out");
    // Re-register the same repository name at another root.
    let other = f.dir.join("other");
    std::fs::create_dir_all(&other).unwrap();
    git(&other, &["init", "-q"]);
    git(&other, &["config", "user.email", "t@example.invalid"]);
    git(&other, &["config", "user.name", "t"]);
    git(&other, &["config", "commit.gpgsign", "false"]);
    std::fs::write(other.join("b.txt"), "b\n").unwrap();
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "-qm", "b"]);
    let again = f
        .core
        .register_repo(crate::RepoSpec {
            name: "probe-rereg".into(),
            root_path: other.to_string_lossy().into_owned(),
            registered_at: 2,
            git_url: None,
            repo_key: None,
        })
        .expect("re-register");
    assert_eq!(
        again.id, f.repo_ref,
        "the same repository id, at another root"
    );
    release.send(()).unwrap();
    let probes = || {
        f.core
            .actor_stats()
            .commands
            .iter()
            .find(|c| c.command == "DispatchProbed")
            .map_or(0, |c| c.count)
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline && probes() < 2 {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        probes() >= 2,
        "the stale read was not taken: the dispatch probed again ({} answers)",
        probes()
    );
    drop(f.core);
    let _ = std::fs::remove_dir_all(&f.dir);
}

/// (review of #1411) A pre-build unit's phase-scope observation is read on the worker and handed
/// to the fold with the result.
#[test]
fn a_pre_build_units_phase_scope_is_read_on_the_worker() {
    let f = fixture("scope");
    let repo = f.dir.join("repo");
    std::fs::write(repo.join("src/jumped.ts"), "export const j = 1;\n").unwrap();
    let mut unit = crate::domain::WorkUnit::pending("s:s1", "s", 1, "design it");
    unit.pre_build_scope = true;
    let input = StepInput {
        base_commit: None,
        run_id: "s".into(),
        unit_ix: 0,
        attempt: 0,
        unit,
        workflow_id: "wf".into(),
        entity_mode: crate::EntityMode::Shared,
        workdir: Some(repo.clone()),
        governance: None,
        prior_outputs: vec![],
        elicitation_epoch: 0,
        process_gen: None,
        launch_seq: 0,
        required_skills: Vec::new(),
    };
    let runner: Arc<dyn StepRunner> = Arc::new(Seat::default());
    let (_, _, evidence) = crate::cli_runner::run_unit_and_judge(
        &runner,
        &input,
        None,
        &|_: &str| {},
        &[],
        &[],
        &[],
        None,
        None,
        None,
        None,
        None,
        None,
    );
    let read = evidence.phase_scope.expect("read on the worker");
    assert!(
        read.warning
            .as_deref()
            .is_some_and(|w| w.contains("jumped.ts")),
        "the non-doc contribution is named: {read:?}"
    );
    drop(f.core);
    let _ = std::fs::remove_dir_all(&f.dir);
}

/// #1369: a Tool with no tree reads still waits for checkout indexing, as does an agent.
#[test]
fn checkout_indexing_defers_agent_and_tool_dispatch_probes() {
    let f = fixture("checkout-index");
    let run = format!("probe-checkout-{}", uuid::Uuid::new_v4().simple());
    launch_with(&f, &run, crate::HumanConfirm::All);
    let deadline = Instant::now() + Duration::from_secs(60);
    while status(&f, &run) != Some(crate::SessionStatus::AwaitingHuman) && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(status(&f, &run), Some(crate::SessionStatus::AwaitingHuman));
    let view = f
        .core
        .sessions_detail()
        .unwrap()
        .into_iter()
        .find(|v| v.session.id == run)
        .unwrap();
    let db_path = f.dir.join("estate.db");
    let _home = crate::code_graph::StateHomeScope::for_store(&db_path.to_string_lossy());
    let store = wicked_apps_core::open_store_ro(Some(&db_path.to_string_lossy())).unwrap();
    let repo = crate::repo::get_repo(&store, &f.repo_ref).unwrap().unwrap();
    let graph = std::path::Path::new(&repo.code_graph_db);
    for tool in [false, true] {
        let mut unit = view.units[0].clone();
        if tool {
            unit.tool_cmd = Some(vec!["/bin/true".into()]);
        }
        let units = vec![unit.clone()];
        let marker = crate::code_graph::test_hold_checkout_index(graph);
        let job = super::super::dispatch_probe_job(&store, &view.session, &units, &unit, &None)
            .expect("indexing requires a probe, including for a Tool with no other reads");
        let (entered, release) = hold(&run);
        let (tx, answers) = channel();
        super::start(&tx, job);
        entered
            .recv_timeout(Duration::from_secs(60))
            .expect("probe started");
        release.send(()).unwrap();
        let premature = answers.recv_timeout(Duration::from_millis(200)).ok();
        // The actor remains responsive while its repository's graph is being indexed.
        f.core.ping();
        assert!(f.seat.ran.lock().unwrap().is_empty());
        drop(marker);
        assert!(
            premature.is_none(),
            "dispatch probe answered during checkout indexing"
        );
        assert!(matches!(
            answers
                .recv_timeout(Duration::from_secs(60))
                .expect("dispatch released"),
            crate::command::Command::DispatchProbed { .. }
        ));
        super::forget(&run);
    }
    let marker = crate::code_graph::test_hold_checkout_index(graph);
    let (entered, release) = hold(&run);
    f.core
        .confirm_gate(
            &run,
            crate::HumanDecision::Approve {
                amend: None,
                amend_scope: crate::workflow::AmendScope::default(),
            },
        )
        .expect("approve while indexing");
    entered
        .recv_timeout(Duration::from_secs(60))
        .expect("gate continuation probes");
    release.send(()).unwrap();
    assert_eq!(status(&f, &run), Some(crate::SessionStatus::Executing));
    assert!(crate::repo::active_runs_on_repo(&store, &f.repo_ref)
        .unwrap()
        .contains(&run));
    assert!(
        f.seat.ran.lock().unwrap().is_empty(),
        "no unit dispatched during indexing"
    );
    f.core.ping();
    drop(marker);
    let deadline = Instant::now() + Duration::from_secs(60);
    while f.seat.ran.lock().unwrap().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        f.seat.ran.lock().unwrap().len(),
        1,
        "gate dispatch released"
    );
    drop(store);
    drop(f.core);
    let _ = std::fs::remove_dir_all(&f.dir);
}
