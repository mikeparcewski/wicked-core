//! P3 proving test — the repo registry + git-worktree isolation.
//!
//! Register a real git repo, launch a run targeting it, and prove: a worktree is created at
//! `<repo>.wicked/wicked-worktrees/<run_id>` beside the checkout (crew#276: non-dotted; core#1109: outside
//! the checkout), the worker receives that path as its `workdir`, the run's
//! work lands there, a COMPLETED run keeps its worktree (for review), and a CANCELLED run discards it.

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wicked_council::types::{Category, Confidence, Dispatcher, InputMode, Vote};
use wicked_council::{AgenticCli, CouncilTask};

use wicked_core::{
    Core, HumanConfirm, LaunchSpec, PlanSteps, PresetSpec, RepoSpec, SessionStatus, StepInput,
    StepOutput, StepRunner, StepStatus,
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

/// Records the workdir each unit received, and (proof the run really executes there) writes a file
/// into the workdir so the test can confirm work landed in the worktree.
struct WorkdirRunner {
    seen: Arc<Mutex<Vec<Option<PathBuf>>>>,
}
impl StepRunner for WorkdirRunner {
    fn run_unit(&self, input: &StepInput) -> StepOutput {
        // Wave 6 (F-7R2-005): a prose unit that changes its worktree tree is JUDGED by a seat
        // distinct from the creator; the engine's judge session (`session_id == "validator"`)
        // gets a well-formed PASS so the run under test completes.
        if input.unit.session_id == "validator" {
            return StepOutput {
                run_id: input.run_id.clone(),
                unit_ix: input.unit_ix,
                attempt: input.attempt,
                output: "PASS\nthe work meets the criterion\nPASS".into(),
                status: StepStatus::Ok,
                usage: None,
                files: Vec::new(),
                tools: Vec::new(),
                governed: false,
            };
        }
        self.seen.lock().unwrap().push(input.workdir.clone());
        if let Some(dir) = &input.workdir {
            let _ = std::fs::write(dir.join(format!("unit-{}.txt", input.unit.ord)), "done");
        }
        StepOutput {
            run_id: input.run_id.clone(),
            unit_ix: input.unit_ix,
            attempt: input.attempt,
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

/// Create a throwaway git repo with one commit; returns its absolute path.
fn make_git_repo(name: &str) -> PathBuf {
    let repo = std::env::temp_dir().join(format!("wicked-core-p3-{name}-{}", std::process::id()));
    rm_repo(&repo);
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .unwrap()
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@t"]);
    git(&["config", "user.name", "t"]);
    git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("README.md"), "hello").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "init"]);
    repo
}

fn core_for(name: &str) -> (Core, Arc<Mutex<Vec<Option<PathBuf>>>>) {
    let dir = std::env::temp_dir().join(format!("wicked-core-p3db-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let core = Core::spawn_with_engine(
        db,
        Arc::new(StubDispatcher),
        Arc::new(WorkdirRunner { seen: seen.clone() }),
    );
    (core, seen)
}

fn spec(session_id: &str, repo_ref: Option<String>) -> LaunchSpec {
    LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "Do the one task".into(),
        clis: vec![cli("a")],
        entity_mode: wicked_core::EntityMode::Shared,
        session_id: session_id.into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref,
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
    }
}

/// How long a status wait may take before it is called a failure.
///
/// Far above the ~2s an unloaded run needs, because the only thing a longer budget can change is
/// whether a slow-but-correct run under concurrent test load is misreported as a broken one.
const WAIT_BUDGET: Duration = Duration::from_secs(180);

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

#[test]
fn register_validates_git_repo_and_lists_it() {
    let repo = make_git_repo("reg");
    let (core, _) = core_for("reg");

    let entry = core
        .register_repo(RepoSpec {
            name: "My Demo Repo".into(),
            root_path: repo.to_str().unwrap().into(),
            registered_at: 100,
            git_url: None,
            repo_key: None,
        })
        .expect("register a valid git repo");
    assert_eq!(entry.id, "my-demo-repo", "id is a slug of the name");
    assert!(!entry.default_branch.is_empty());

    let repos = core.list_repos().unwrap();
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0].root_path, repo.to_str().unwrap());

    // A non-git path is rejected.
    let bad = std::env::temp_dir().join(format!("wicked-core-p3-not-git-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&bad);
    assert!(
        core.register_repo(RepoSpec {
            name: "nope".into(),
            root_path: bad.to_str().unwrap().into(),
            registered_at: 0,
            git_url: None,
            repo_key: None,
        })
        .is_err(),
        "registering a non-git path must fail"
    );
}

#[test]
fn launch_in_repo_creates_worktree_and_passes_workdir() {
    let repo = make_git_repo("launch");
    let (core, seen) = core_for("launch");
    let entry = core
        .register_repo(RepoSpec {
            name: "proj".into(),
            root_path: repo.to_str().unwrap().into(),
            registered_at: 0,
            git_url: None,
            repo_key: None,
        })
        .unwrap();

    core.launch_run(spec("run1", Some(entry.id.clone())))
        .expect("launch in repo");
    assert!(wait_status(&core, "run1", SessionStatus::Completed));

    let expected_wt = run_tree(&repo, "run1");
    assert!(
        expected_wt.is_dir(),
        "worktree created at <repo>.wicked/wicked-worktrees/<run_id>"
    );
    // The worker ran in that worktree and its work landed there.
    assert_eq!(
        seen.lock().unwrap().first().cloned().flatten(),
        Some(expected_wt.clone()),
        "the worker received the worktree as its workdir"
    );
    assert!(
        expected_wt.join("unit-1.txt").is_file(),
        "the unit's work landed in the worktree"
    );
    // A COMPLETED run keeps its worktree for review.
    assert!(
        expected_wt.is_dir(),
        "a completed run's worktree is preserved (not auto-removed)"
    );
    // And the session records its workdir.
    let views = core.sessions_detail().unwrap();
    let v = views.iter().find(|v| v.session.id == "run1").unwrap();
    assert_eq!(v.session.workdir.as_deref(), expected_wt.to_str());
    assert_eq!(v.session.repo_ref.as_deref(), Some(entry.id.as_str()));
}

#[test]
fn a_commit_review_launch_uses_the_pin_and_holds_before_review() {
    let repo = make_git_repo("review-pin");
    let git = |args: &[&str]| {
        let result = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "{args:?}: {:?}", result.stderr);
        String::from_utf8(result.stdout).unwrap().trim().to_string()
    };
    let parent = git(&["rev-parse", "HEAD"]);
    git(&["switch", "-qc", "review-target"]);
    std::fs::write(repo.join("README.md"), "review this change").unwrap();
    git(&["commit", "-qam", "candidate"]);
    let head = git(&["rev-parse", "HEAD"]);
    git(&["switch", "-q", "--detach", &parent]);

    let (core, seen) = core_for("review-pin");
    let project = core.project_create("Pinned review", None).unwrap();
    let plan: PlanSteps =
        serde_json::from_str(r#"{"steps":[{"catalog":"understand","id":"diff"}]}"#).unwrap();
    core.put_preset(PresetSpec {
        name: "review-change".into(),
        project_id: Some(project.id.clone()),
        steps: plan.steps,
        created_by: "test".into(),
    })
    .unwrap();
    let entry = core
        .register_repo(RepoSpec {
            name: "review-fixture".into(),
            root_path: repo.to_str().unwrap().into(),
            registered_at: 0,
            git_url: None,
            repo_key: None,
        })
        .unwrap();
    let pin = format!("commit:{head}");
    let mut other_workflow = spec("unrelated-pin", Some(entry.id.clone()));
    other_workflow.base_ref = Some(pin.clone());
    assert!(core
        .launch_run(other_workflow)
        .unwrap_err()
        .to_string()
        .contains("review-change"));

    let run = "commit-review-pin";
    let mut review = spec(run, Some(entry.id.clone()));
    review.base_ref = Some(pin.clone());
    review.workflow = Some("review-change".into());
    review.auto_deliver = true;
    assert!(core
        .launch_run(review)
        .unwrap_err()
        .to_string()
        .contains("no delivery"));

    let mut review = spec(run, Some(entry.id));
    review.base_ref = Some(pin);
    review.workflow = Some("review-change".into());
    review.project_id = Some(project.id);
    review.human_confirm = HumanConfirm::Before(1);
    review.clis = vec![cli("a"), cli("b"), cli("c")];
    let events = core.subscribe();
    core.launch_run(review)
        .expect("launch the read-only review");
    let deadline = Instant::now() + WAIT_BUDGET;
    loop {
        let event = events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("review plan decision");
        match event {
            wicked_core::CoreEvent::AwaitingHuman {
                session, gate_kind, ..
            } if session == run => {
                assert_eq!(gate_kind, "plan_approval");
                break;
            }
            wicked_core::CoreEvent::Error { session, message }
                if session.as_deref() == Some(run) =>
            {
                panic!("review launch failed: {message}");
            }
            _ => {}
        }
    }
    let views = core.sessions_detail().unwrap();
    let view = views.iter().find(|view| view.session.id == run).unwrap();
    assert_eq!(view.session.base_commit.as_deref(), Some(head.as_str()));
    assert!(view.session.revision_of.is_none());
    assert!(!view.session.auto_deliver);
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(
        std::fs::read_to_string(run_tree(&repo, run).join("README.md")).unwrap(),
        "review this change"
    );
    assert_eq!(git(&["rev-parse", "HEAD"]), parent);
    assert_eq!(core.cancel_run(run).unwrap(), SessionStatus::Cancelled);
    wait_cleanup_settled(&core, run);
    rm_repo(&repo);
}

/// A review of another commit under a used run id is refused, and the earlier run keeps its record and
/// its worktree, with or without uncommitted files.
#[test]
fn a_refused_commit_review_leaves_the_earlier_run_alone() {
    let repo = make_git_repo("review-reuse");
    let git = |args: &[&str]| {
        let result = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "{args:?}: {:?}", result.stderr);
        String::from_utf8(result.stdout).unwrap().trim().to_string()
    };
    let (core, _) = core_for("review-reuse");
    let project = core.project_create("Reused review", None).unwrap();
    let plan: PlanSteps =
        serde_json::from_str(r#"{"steps":[{"catalog":"understand","id":"diff"}]}"#).unwrap();
    core.put_preset(PresetSpec {
        name: "review-change".into(),
        project_id: Some(project.id.clone()),
        steps: plan.steps,
        created_by: "test".into(),
    })
    .unwrap();
    let entry = core
        .register_repo(RepoSpec {
            name: "reuse-fixture".into(),
            root_path: repo.to_str().unwrap().into(),
            registered_at: 0,
            git_url: None,
            repo_key: None,
        })
        .unwrap();
    let run = "used-review-id";
    core.launch_run(spec(run, Some(entry.id.clone()))).unwrap();
    assert!(wait_status(&core, run, SessionStatus::Completed));
    let tree = run_tree(&repo, run);
    let leftover = tree.join("unit-1.txt");
    assert!(leftover.is_file());

    std::fs::write(repo.join("README.md"), "another commit").unwrap();
    git(&["commit", "-qam", "another commit"]);
    let other = format!("commit:{}", git(&["rev-parse", "HEAD"]));
    let refuse = |base: &str| {
        let mut review = spec(run, Some(entry.id.clone()));
        review.base_ref = Some(base.into());
        review.workflow = Some("review-change".into());
        review.project_id = Some(project.id.clone());
        review.human_confirm = HumanConfirm::Before(1);
        review.clis = vec![cli("a"), cli("b"), cli("c")];
        let refused = core.launch_run(review);
        let views = core.sessions_detail().unwrap();
        let view = views.iter().find(|view| view.session.id == run).unwrap();
        assert_eq!(view.session.status, SessionStatus::Completed, "{base}");
        assert!(tree.join("README.md").is_file(), "{base}");
        refused.unwrap_err().to_string()
    };
    assert!(refuse(&other).contains("new run id"));
    assert!(refuse("commit:0000000").contains("unavailable"));
    assert_eq!(std::fs::read_to_string(&leftover).unwrap(), "done");
    std::fs::remove_file(&leftover).unwrap();
    assert!(refuse(&other).contains("new run id"));
    drop(core);
    assert!(tree.join("README.md").is_file(), "a clean tree stays too");
    rm_repo(&repo);
}

/// (core#1434) Wait until `run_id`'s cancel cleanup has ended. The bound only fails a reap that
/// never ends.
fn wait_cleanup_settled(core: &Core, run_id: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while core.worktree_cleanup_pending(run_id).unwrap() {
        assert!(
            std::time::Instant::now() < deadline,
            "{run_id}'s worktree cleanup never ended"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn cancel_reaps_a_clean_worktree_but_keeps_one_holding_uncommitted_work() {
    // F-E2E-028: cancel used to FORCE-discard the worktree — run 01234444's creator fix (3 files)
    // survived only as an unreferenced tree object after the operator rejected an escalation
    // gate. Cancel now reaps by the same rule as every other terminal status (FINDING-003): a
    // clean tree goes, a dirty one stays.
    let repo = make_git_repo("cancel");
    let (core, _) = core_for("cancel");
    let entry = core
        .register_repo(RepoSpec {
            name: "proj".into(),
            root_path: repo.to_str().unwrap().into(),
            registered_at: 0,
            git_url: None,
            repo_key: None,
        })
        .unwrap();

    // Pause before the first unit so the run is parked while we cancel it.
    let mut s = spec("run2", Some(entry.id.clone()));
    s.human_confirm = HumanConfirm::Before(1);
    core.launch_run(s).expect("launch");
    assert!(wait_status(&core, "run2", SessionStatus::AwaitingHuman));

    let wt = run_tree(&repo, "run2");
    assert!(wt.is_dir(), "worktree exists while the run is parked");

    assert_eq!(core.cancel_run("run2").unwrap(), SessionStatus::Cancelled);
    // The cancel's cleanup runs off the actor after the cancel replies (core#1409): wait for it to
    // end, then a CLEAN worktree is gone.
    wait_cleanup_settled(&core, "run2");
    assert!(
        !wt.is_dir(),
        "cancelling a run with a clean worktree reaps it (nothing to lose)"
    );

    // The same cancel over a worktree carrying UNCOMMITTED work keeps it.
    let mut s = spec("run3", Some(entry.id.clone()));
    s.human_confirm = HumanConfirm::Before(1);
    core.launch_run(s).expect("launch");
    assert!(wait_status(&core, "run3", SessionStatus::AwaitingHuman));
    let wt = run_tree(&repo, "run3");
    assert!(wt.is_dir());
    std::fs::write(wt.join("fix.txt"), "the creator's uncommitted fix\n").unwrap();
    assert_eq!(core.cancel_run("run3").unwrap(), SessionStatus::Cancelled);
    wait_cleanup_settled(&core, "run3");
    assert!(
        wt.join("fix.txt").is_file(),
        "cancelling a run whose worktree holds uncommitted work keeps the worktree and the work"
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

/// The folder beside the checkout `repo` that holds its run trees (core#1109).
fn trees_beside(repo: &std::path::Path) -> std::path::PathBuf {
    let mut name = repo.file_name().unwrap().to_os_string();
    name.push(".wicked");
    repo.with_file_name(name)
}

/// Where the engine mints run `id`'s tree for the checkout `repo`:
/// `<parent>/<name>.wicked/wicked-worktrees/<id>`, beside it (core#1109).
fn run_tree(repo: &std::path::Path, id: &str) -> std::path::PathBuf {
    trees_beside(repo).join("wicked-worktrees").join(id)
}

/// Remove a test checkout and the folder beside it that holds its run trees.
fn rm_repo(repo: &std::path::Path) {
    let _ = std::fs::remove_dir_all(trees_beside(repo));
    let _ = std::fs::remove_dir_all(repo);
}

/// core#2173 (PR 4): a repo registers with its remote and that remote's canonical key. The record
/// keeps both, with the remote's credential removed (an https token in the userinfo), and a
/// re-registration that gives neither keeps them. In team mode the key names the repo's graph.
#[test]
fn a_repo_registers_with_its_remote_and_key_and_keeps_them() {
    let repo = make_git_repo("remote");
    let (core, _) = core_for("remote");
    let entry = core
        .register_repo(RepoSpec {
            name: "remote".into(),
            root_path: repo.to_str().unwrap().into(),
            registered_at: 1,
            git_url: Some("https://x-access-token:tok3n@github.com/o/r.git".into()), // ggignore: made-up test value
            repo_key: Some("github.com/o/r".into()),
        })
        .expect("register with a remote");
    assert_eq!(entry.git_url.as_deref(), Some("https://github.com/o/r.git"));
    assert_eq!(entry.repo_key.as_deref(), Some("github.com/o/r"));

    let listed = core.list_repos().unwrap();
    assert_eq!(
        listed[0].git_url.as_deref(),
        Some("https://github.com/o/r.git")
    );
    assert_eq!(listed[0].repo_key.as_deref(), Some("github.com/o/r"));
    let wire = serde_json::to_string(&listed[0]).unwrap();
    assert!(!wire.contains("tok3n"), "the token reached the record");
    assert!(
        wire.contains(r#""git_url":"https://github.com/o/r.git""#),
        "{wire}"
    );

    // A re-registration without a remote keeps the stored pair.
    let again = core
        .register_repo(RepoSpec {
            name: "remote".into(),
            root_path: repo.to_str().unwrap().into(),
            registered_at: 2,
            git_url: None,
            repo_key: None,
        })
        .unwrap();
    assert_eq!(again.git_url.as_deref(), Some("https://github.com/o/r.git"));
    assert_eq!(again.repo_key.as_deref(), Some("github.com/o/r"));

    // A key without its remote, or a key that is blank, too long or carries a control
    // character, is refused, and the stored pair stays.
    let url = || Some("https://github.com/o/r.git".to_string());
    for (git_url, repo_key) in [
        (None, Some("github.com/o/r".to_string())),
        (url(), None),
        (url(), Some("  ".to_string())),
        (url(), Some("github.com/o/tok3n\nx".to_string())),
        (url(), Some(format!("tok3n{}", "k".repeat(508)))),
        (
            Some("https::https://tok3n@github.com/o/r.git".to_string()), // ggignore: made-up test value
            Some("github.com/o/r".to_string()),
        ),
    ] {
        let refused = core.register_repo(RepoSpec {
            name: "remote".into(),
            root_path: repo.to_str().unwrap().into(),
            registered_at: 3,
            git_url: git_url.clone(),
            repo_key: repo_key.clone(),
        });
        let err = refused
            .err()
            .unwrap_or_else(|| panic!("{git_url:?} / {repo_key:?} must be refused"))
            .to_string();
        assert!(
            !err.contains("tok3n"),
            "the refusal repeated a value: {err}"
        );
    }
    let kept = &core.list_repos().unwrap()[0];
    assert_eq!(kept.repo_key.as_deref(), Some("github.com/o/r"));

    // A new pair replaces the stored one.
    let moved = core
        .register_repo(RepoSpec {
            name: "remote".into(),
            root_path: repo.to_str().unwrap().into(),
            registered_at: 4,
            git_url: Some("git@github.com:o/r2.git".into()),
            repo_key: Some("github.com/o/r2".into()),
        })
        .unwrap();
    assert_eq!(moved.git_url.as_deref(), Some("git@github.com:o/r2.git"));
    assert_eq!(moved.repo_key.as_deref(), Some("github.com/o/r2"));

    // Crew's own keys (`estateRepoKey`, crew packages/crew/src/core/governance-store.ts:367, run on
    // each remote) keep an ssh account and a decoded space or `#`: each is stored as given.
    for (git_url, repo_key) in [
        (
            "git@corp.example:org/r.git",
            "scp://git@corp.example:org/r.git",
        ),
        (
            "ssh://git@corp.example/org/r.git",
            "ssh://git@corp.example/org/r.git",
        ),
        (
            "https://dev.azure.com/org/My%20Project/_git/r",
            "https://dev.azure.com/org/My Project/_git/r",
        ),
        (
            "https://dev.azure.com/org/a%23b/_git/r",
            "https://dev.azure.com/org/a#b/_git/r",
        ),
    ] {
        let entry = core
            .register_repo(RepoSpec {
                name: "remote".into(),
                root_path: repo.to_str().unwrap().into(),
                registered_at: 4,
                git_url: Some(git_url.into()),
                repo_key: Some(repo_key.into()),
            })
            .unwrap_or_else(|e| panic!("crew's key {repo_key:?} must be accepted: {e}"));
        assert_eq!(entry.repo_key.as_deref(), Some(repo_key));
        assert_eq!(entry.git_url.as_deref(), Some(git_url));
    }

    // A repo registered without a remote carries neither field on the wire.
    let local = make_git_repo("remote-local");
    let plain = core
        .register_repo(RepoSpec {
            name: "plain".into(),
            root_path: local.to_str().unwrap().into(),
            registered_at: 5,
            git_url: None,
            repo_key: None,
        })
        .unwrap();
    let wire = serde_json::to_string(&plain).unwrap();
    assert!(
        !wire.contains("git_url") && !wire.contains("repo_key"),
        "{wire}"
    );
}
