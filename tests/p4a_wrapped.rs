//! P4a proving test — the FIRST demonstrably-functional end-to-end slice.
//!
//! Register a real git repo, launch a run that targets it, and let the REAL wrapped-CLI runner
//! (`WrappedCliStepRunner`) execute an actual CLI (`echo`) in the run's worktree. Prove the real
//! stdout flows through the governance gate into the persisted `work_output`, and the run completes.
//! (Unix-only: uses the `echo` binary. The stub dispatcher avoids the council's subprocess voting.)

#![cfg(unix)]

use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use wicked_council::types::{Category, Confidence, Dispatcher, InputMode, Vote};
use wicked_council::{AgenticCli, CouncilTask};

use wicked_core::{Core, HumanConfirm, LaunchSpec, SessionStatus, WrappedCliStepRunner};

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

/// A council seat keyed `echo` — the wrapped runner resolves it to `echo {PROMPT}` (not registered ⇒
/// key-as-binary fallback) and runs the real `echo`.
fn echo_cli() -> AgenticCli {
    AgenticCli {
        key: "echo".into(),
        display_name: "echo".into(),
        binary: "echo".into(),
        headless_invocation: "echo {PROMPT}".into(),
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

fn make_git_repo(name: &str) -> std::path::PathBuf {
    let repo = std::env::temp_dir().join(format!("wicked-core-p4a-{name}-{}", std::process::id()));
    rm_repo(&repo);
    std::fs::create_dir_all(&repo).unwrap();
    let git = |a: &[&str]| {
        Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(a)
            .output()
            .unwrap()
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@t"]);
    git(&["config", "user.name", "t"]);
    git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("README.md"), "x").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "init"]);
    repo
}

fn wait_status(core: &Core, run_id: &str, want: SessionStatus) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(views) = core.sessions_detail() {
            if let Some(v) = views.iter().find(|v| v.session.id == run_id) {
                if v.session.status == want {
                    return true;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn real_cli_runs_in_the_worktree_and_output_is_governed_and_persisted() {
    let repo = make_git_repo("e2e");
    let dir = std::env::temp_dir().join(format!("wicked-core-p4a-db-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("estate.db").to_str().unwrap().to_string();

    // REAL wrapped-CLI runner + a stub dispatcher (so distribution doesn't spawn council subprocesses).
    let core = Core::spawn_with_engine(
        db,
        Arc::new(StubDispatcher),
        Arc::new(WrappedCliStepRunner::default()),
    );

    let entry = core
        .register_repo(wicked_core::RepoSpec {
            name: "e2e".into(),
            root_path: repo.to_str().unwrap().into(),
            registered_at: 0,
            git_url: None,
            repo_key: None,
        })
        .expect("register repo");

    // One unit: the planner produces a single unit whose description becomes the echo prompt.
    core.launch_run(LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "wicked-orchestrator-marker".into(),
        clis: vec![echo_cli()],
        entity_mode: wicked_core::EntityMode::Shared,
        session_id: "run".into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: Some(entry.id.clone()),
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
        reduced_assurance: true, // (core#850) one-seat roster: creator-seat review by explicit opt-in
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
        wait_status(&core, "run", SessionStatus::Completed),
        "the real-CLI run reaches Completed"
    );

    // The unit's persisted work_output is the REAL stdout of `echo`, containing the prompt text.
    let views = core.sessions_detail().unwrap();
    let v = views.iter().find(|v| v.session.id == "run").unwrap();
    let unit = &v.units[0];
    assert_eq!(
        unit.status,
        wicked_core::UnitStatus::Done,
        "the unit was governance-approved"
    );
    let out = core
        .work_output(&unit.id)
        .expect("the approved unit has a persisted work_output");
    assert!(
        out.contains("wicked-orchestrator-marker"),
        "the work output is the real echo stdout (got: {out:?})"
    );

    // The run executed in the repo's isolated worktree. A completed run's CLEAN worktree is now
    // reaped on the terminal transition (FINDING-003, #208): the `echo` run touches no files, so
    // its tree is clean and gets removed. Asserting the directory still exists therefore RACES the
    // reaper — and loses on Linux CI, where the tree is reliably clean (macOS/Windows spared it by
    // timing/FS metadata, which is exactly the kind of platform-luck a test must not depend on).
    // Assert instead that the session RECORDED that worktree as its workdir — deterministic, and
    // the honest evidence that the run used it. `actor.rs` sets workdir to the worktree path on
    // `WorktreeReady`.
    let expected_wt = run_tree(&repo, "run");
    assert_eq!(
        v.session.workdir.as_deref(),
        Some(expected_wt.to_string_lossy().as_ref()),
        "the run recorded the repo's isolated worktree as its workdir (workdir={:?}, expected {:?})",
        v.session.workdir,
        expected_wt,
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
