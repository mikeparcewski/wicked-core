//! Wave 6 (F-7R2-005 / F-7R2-013) — the DEFAULT floor and the retained run branch, through the
//! real actor against a real registered repo + linked worktree.
//!
//! The Phase 7 re-run (run b86c14c1) passed seven vacuous gates: every free-text unit evaluated
//! as `hasDeterministicFloor:false, judgeCli:null, evaluatorPolicies:[]` — including the one that
//! wrote 298 lines of tests — and the worktree was reaped seconds after `sessionCompleted`, so
//! the run page had no files view. These tests pin what the engine must now do for a bound
//! PROSE-PLANNED run (no workflow def, no pinned validator):
//!
//! 1. a unit that CHANGES the worktree tree gets the default repo-checks floor
//!    (`repoChecksEvaluated` for the unit — the checks ran, or the host could not arm an OS
//!    sandbox and the record says so) and a judge distinct from the creator, so its gate is
//!    NOT `ungated`;
//! 2. a unit that leaves the tree alone is honestly `ungated: true`, with the reason on the wire;
//! 3. `runBaseResolved.runBranch` and the session's `run_branch` / `base_commit` /
//!    `finished_at` are recorded, and the completed run's worktree is RETAINED until the run is
//!    archived — then reaped (clean-only).

#[path = "support/libtest_guide.rs"]
mod guide_support;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wicked_council::types::{Category, Confidence, Dispatcher, InputMode, Vote};
use wicked_council::{AgenticCli, CouncilTask};

#[cfg(unix)]
use wicked_core::{AmendScope, GateExpect, HumanDecision};
use wicked_core::{
    Core, CoreEvent, HumanConfirm, LaunchSpec, RepoSpec, SessionStatus, StepInput, StepOutput,
    StepRunner, StepStatus,
};

/// Route every fire-and-forget `wicked.*` emission this binary triggers to a per-process temp spool
/// instead of the operator's real replay queue (core#311). Every binary in this suite carries this
/// block; `harness_hygiene.rs` fails the suite if one is missing.
///
/// SAFETY (`ctor(unsafe)`): runs before `main` on one thread and only sets one process env var
/// via the std API — no allocator setup, no threads, no panics across the FFI boundary.
#[ctor::ctor(unsafe)]
fn arm_hermetic_emit_spool() {
    // The floor's exclusion is ON by default (`WICKED_FLOOR_EXCLUDE`); pinned ON here so an
    // operator's own setting never changes what these tests exercise.
    std::env::set_var("WICKED_FLOOR_EXCLUDE", "on");
    // DES-FLOOR-V2: a failed floor on an oversubscribed host retries once; this harness does not
    // wait for headroom first (the bound's own behaviour is the unit tests').
    std::env::set_var("WICKED_REPO_CHECKS_RETRY_WAIT_S", "0");
    wicked_apps_core::emit::hermetic_test_spool();
}

struct StubDispatcher;
impl Dispatcher for StubDispatcher {
    fn dispatch(&self, cli: &AgenticCli, _t: &CouncilTask) -> Option<Vote> {
        Some(Vote {
            cli: cli.key.clone(),
            recommendation: "1 — fit".into(),
            top_risk: "none".into(),
            change_my_mind: "no".into(),
            disqualifier: None,
            confidence: Confidence::default(),
            provenance: "stub".into(),
        })
    }
}

/// `(ord, assigned seat)` of every run unit the seat executed.
type Ran = Arc<Mutex<Vec<(u32, String)>>>;

/// A seat that COMMITS a new file on the run's first unit, touches nothing on any later unit,
/// and answers the engine's judge sessions (`session_id == "validator"`) with a well-formed PASS.
struct ScriptedSeat {
    ran: Ran,
}
impl StepRunner for ScriptedSeat {
    fn run_unit(&self, input: &StepInput) -> StepOutput {
        let mut output = format!("did unit {}", input.unit.ord);
        if input.unit.session_id == "validator" {
            output = "PASS\nthe work meets the criterion\nPASS".to_string();
        } else {
            self.ran.lock().unwrap().push((
                input.unit.ord,
                input.unit.assigned_cli.clone().unwrap_or_default(),
            ));
            // A run whose id ends in `-ro` is the READER: it touches nothing (D-11 reshaped the
            // two-unit prose run into two one-unit prose runs; see the floor test).
            let reader = input.run_id.ends_with("-ro");
            if let (1, false, Some(wd)) = (input.unit.ord, reader, &input.workdir) {
                std::fs::create_dir_all(wd.join("src")).unwrap();
                std::fs::write(wd.join("src/note.txt"), "a note\n").unwrap();
                git(wd, &["add", "-A"]);
                git(wd, &["commit", "-qm", "add the note"]);
            }
        }
        StepOutput {
            run_id: input.run_id.clone(),
            unit_ix: input.unit_ix,
            attempt: input.attempt,
            output,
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
        headless_invocation: format!("{key} -p {{PROMPT}}"),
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

fn git(repo: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// A throwaway repo with one commit and NO detectable checks (no Cargo.toml, no package.json), so
/// the floor's detection is empty wherever it can run — the test is about the floor ARMING.
fn make_git_repo(name: &str) -> PathBuf {
    let repo = std::env::temp_dir().join(format!(
        "wicked-core-w6floor-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&repo);
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "t@example.invalid"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    // The Windows runner checks out with `core.autocrlf=true`; pinned off BEFORE the first add so
    // the tree ids the floor compares are byte-exact on every host.
    git(&repo, &["config", "core.autocrlf", "false"]);
    std::fs::write(repo.join("README.md"), "hello\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "init"]);
    repo
}

fn core_for(name: &str) -> (Core, Ran) {
    let dir = std::env::temp_dir().join(format!(
        "wicked-core-w6floor-db-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let ran = Arc::new(Mutex::new(Vec::new()));
    let core = Core::spawn_with_engine(
        db,
        Arc::new(StubDispatcher),
        Arc::new(ScriptedSeat { ran: ran.clone() }),
    );
    (core, ran)
}

// Hosted Unix runners must prove the floor actually ran. Elsewhere retain the
// existing explicit no-boundary assertions (notably nested sandbox-exec).
fn require_boundary() -> bool {
    cfg!(any(target_os = "linux", target_os = "macos")) && std::env::var_os("CI").is_some()
}

// The source-scan case has no run. Exercise the same real validator boundary
// there and in each runtime case. A launcher name alone does not prove it ran.
fn prove_boundary() {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use wicked_core::{
            run_validator_reporting, DeterministicValidator, SandboxLevel, ValidatorOutcome,
        };
        if !require_boundary() {
            return;
        }
        // The macOS validator explicitly allows writes throughout TMPDIR.
        // Put the negative control in Cargo's separate integration-test scratch.
        let scratch = Path::new(env!("CARGO_TARGET_TMPDIR"));
        std::fs::create_dir_all(scratch).unwrap();
        let root = scratch.join(format!(
            "w6-proof-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let inside = root.join("inside");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&inside).unwrap();
        std::fs::write(root.join("control"), "readable").unwrap();
        let v = DeterministicValidator {
            criterion: "write inside, read but cannot write outside".into(),
            script: "test -r ../control && touch written && ! touch ../escaped".into(),
            approved: false,
        }
        .approve();
        let (outcome, level) = run_validator_reporting(&v, &inside, None).unwrap();
        assert_eq!(
            (outcome, level),
            (ValidatorOutcome::Passed, SandboxLevel::Sandboxed)
        );
        assert!(inside.join("written").is_file());
        assert!(!root.join("escaped").try_exists().unwrap());
        std::fs::remove_dir_all(root).unwrap();
        eprintln!("w6: verified validator containment");
    }
}

fn prove_floor(events: &[CoreEvent], id: &str) {
    if require_boundary() {
        let mut creator = false;
        for ev in events {
            if let CoreEvent::RepoChecksEvaluated {
                session,
                ord,
                passed,
                sandbox_level,
                sandbox_error,
                detect_error,
                outcome,
                ..
            } = ev
            {
                assert_eq!(session, id);
                assert_eq!(sandbox_level, "sandboxed");
                assert!(sandbox_error.is_none() && detect_error.is_none());
                assert!(*passed && outcome == "passed", "{id} unit {ord}: {outcome}");
                creator |= *ord == 1;
            }
        }
        assert!(creator, "no sandboxed creator floor recorded for {id}");
    }
}

const WAIT_BUDGET: Duration = Duration::from_secs(180);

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
        std::thread::sleep(Duration::from_millis(25));
    }
    eprintln!(
        "wait_status({run_id}): timed out after {:?} waiting for {want:?}; last observed {last:?}",
        start.elapsed()
    );
    false
}

fn drain(events: &std::sync::mpsc::Receiver<CoreEvent>) -> Vec<CoreEvent> {
    let mut out = Vec::new();
    while let Ok(ev) = events.recv_timeout(Duration::from_millis(400)) {
        out.push(ev);
    }
    out
}

/// The `gateEvaluated` record for `ord`, destructured into what this test asserts on.
struct Gate {
    has_floor: bool,
    agent_verdict: Option<String>,
    judge_cli: Option<String>,
    combined: bool,
    ungated: bool,
    ungated_reason: Option<String>,
    floor_note: Option<String>,
}

fn gate_for(events: &[CoreEvent], want_session: &str, want_ord: u32) -> Gate {
    events
        .iter()
        .find_map(|ev| match ev {
            CoreEvent::GateEvaluated {
                session,
                ord,
                has_deterministic_floor,
                agent_verdict,
                judge_cli,
                combined,
                ungated,
                ungated_reason,
                floor_note,
                ..
            } if session == want_session && *ord == want_ord => Some(Gate {
                has_floor: *has_deterministic_floor,
                agent_verdict: agent_verdict.clone(),
                judge_cli: judge_cli.clone(),
                combined: *combined,
                ungated: *ungated,
                ungated_reason: ungated_reason.clone(),
                floor_note: floor_note.clone(),
            }),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no gateEvaluated for ord {want_ord}"))
}

/// D-11 (core#393): a free-text problem plans ONE unit, so the old two-unit prose run became TWO
/// one-unit PROSE runs on the same repo — `r-w6-floor` (the seat commits) and `r-w6-floor-ro`
/// (the seat touches nothing). Both units declare nothing and carry the DEFAULT floor
/// (F-7R2-005) — exactly what this test is about; a def would change the posture under test.
#[test]
fn a_changed_tree_gets_the_default_floor_and_judge_an_unchanged_one_is_honestly_ungated() {
    prove_boundary();
    let repo = make_git_repo("floor");
    let (core, ran) = core_for("floor");
    let entry = core
        .register_repo(RepoSpec {
            name: "floor".into(),
            root_path: repo.to_str().unwrap().into(),
            registered_at: 1,
            git_url: None,
            repo_key: None,
        })
        .expect("register");
    let events = core.subscribe();
    let run_id = "r-w6-floor";
    let ro_id = "r-w6-floor-ro";
    let launch = |id: &str, problem: &str| {
        core.launch_run(LaunchSpec {
            scope: None,
            base_ref: None,
            project_id: None,
            problem: problem.into(),
            clis: vec![cli("a"), cli("b")],
            entity_mode: wicked_core::EntityMode::Shared,
            session_id: id.into(),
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
    };
    launch(run_id, "Add a note file under src.");
    assert!(
        wait_status(&core, run_id, SessionStatus::Completed),
        "a bound prose run with a committing seat and a passing judge completes"
    );
    launch(ro_id, "Confirm the note reads well.");
    assert!(
        wait_status(&core, ro_id, SessionStatus::Completed),
        "a bound prose run whose seat changes nothing completes ungated"
    );
    let evs = drain(&events);
    let ran = ran.lock().unwrap().clone();
    assert!(
        ran.len() >= 2,
        "both prose runs ran their unit, ran {ran:?}"
    );

    // (1) The unit that CHANGED the tree: the default floor armed — `repoChecksEvaluated` exists
    // for it (checks ran, or the host could not arm an OS sandbox and the record says so) — and
    // a judge distinct from the creator rendered the verdict. Never `ungated`.
    prove_floor(&evs, run_id);
    let checks_for_1 = evs.iter().find_map(|ev| match ev {
        CoreEvent::RepoChecksEvaluated {
            session,
            ord,
            passed,
            checks,
            sandbox_error,
            ..
        } if session == run_id && *ord == 1 => Some((*passed, checks.len(), sandbox_error.clone())),
        _ => None,
    });
    assert!(
        checks_for_1.is_some(),
        "the default repo-checks floor ran (or disclosed it could not) for the unit that changed \
         the tree; events: {}",
        evs.len()
    );
    let g1 = gate_for(&evs, run_id, 1);
    assert!(
        !g1.ungated,
        "a unit that changed the tree is never UNGATED: {:?}",
        g1.ungated_reason
    );
    assert_eq!(
        g1.agent_verdict.as_deref(),
        Some("pass"),
        "the default judge rendered the verdict"
    );
    let judge = g1.judge_cli.expect("the judge seat is named on the gate");
    let creator = ran
        .iter()
        .find(|(o, _)| *o == 1)
        .map(|(_, c)| c.clone())
        .unwrap_or_default();
    assert_ne!(
        judge, creator,
        "evaluator ≠ creator: judge {judge}, creator {creator}"
    );
    assert!(g1.combined, "floor + judge both passed");
    // The floor COUNTS as deterministic when it ran; when the host could not arm a sandbox it is
    // disclosed, not counted — and never a denial for the default floor.
    match checks_for_1 {
        Some((true, _, _)) => {
            assert!(g1.has_floor, "checks ran ⇒ a deterministic floor");
            assert!(g1.floor_note.is_none(), "{:?}", g1.floor_note);
        }
        Some((false, 0, sandbox_error)) => {
            eprintln!(
                "governed_floor_and_fence: no OS-sandbox tool on this host — the default floor \
                 is disclosed (not counted, not denied)"
            );
            assert!(!g1.has_floor);
            // Review of #449, FL-1: the CAUSE is on the wire — on the checks frame and on the
            // gate — even though a judge ran and the gate is not `ungated`.
            let sandbox_error =
                sandbox_error.expect("repoChecksEvaluated.sandboxError names the cause");
            assert!(
                sandbox_error.contains("no OS write boundary"),
                "{sandbox_error}"
            );
            let note = g1
                .floor_note
                .as_deref()
                .expect("gateEvaluated.floorNote names the absent floor's cause");
            assert!(
                note.contains("could not run") && note.contains("sandbox"),
                "{note}"
            );
        }
        other => panic!("unexpected repoChecksEvaluated shape for ord 1: {other:?}"),
    }

    // (2) The run whose unit left the tree alone: honestly UNGATED, with the reason per absent layer.
    let g2 = gate_for(&evs, ro_id, 1);
    assert!(
        g2.ungated,
        "an unchanged tree with no judge is UNGATED, never 'pass'"
    );
    let why = g2
        .ungated_reason
        .expect("ungatedReason rides beside ungated");
    assert!(
        why.contains("unchanged") && why.contains("no judge"),
        "the reason names the absent layers: {why}"
    );
    assert!(g2.judge_cli.is_none() && !g2.has_floor);
    assert!(
        g2.floor_note
            .as_deref()
            .is_some_and(|n| n.contains("unchanged")),
        "floorNote rides every gate without a deterministic floor: {:?}",
        g2.floor_note
    );
    assert!(
        !evs.iter().any(
            |ev| matches!(ev, CoreEvent::RepoChecksEvaluated { session, .. } if session == ro_id)
        ),
        "no checks ran for a unit that changed nothing — the narrator must never say they did"
    );

    // (3) The run branch and its base are recorded — on the event and, durably, on the session.
    let expected_branch = format!("wicked/{run_id}");
    let run_branch_event = evs
        .iter()
        .find_map(|ev| match ev {
            CoreEvent::RunBaseResolved {
                session,
                run_branch,
                base_commit,
                ..
            } if session == run_id => Some((run_branch.clone(), base_commit.clone())),
            _ => None,
        })
        .expect("runBaseResolved emitted for a fresh worktree");
    assert_eq!(run_branch_event.0, expected_branch);
    let view = core
        .sessions_detail()
        .unwrap()
        .into_iter()
        .find(|v| v.session.id == run_id)
        .expect("the run's view");
    assert_eq!(
        view.session.run_branch.as_deref(),
        Some(expected_branch.as_str())
    );
    assert_eq!(
        view.session.base_commit.as_deref(),
        Some(run_branch_event.1.as_str()),
        "the session's base_commit is the resolved base"
    );
    assert!(
        view.session
            .base_commit
            .as_deref()
            .is_some_and(|c| c.len() == 40 && c.chars().all(|ch| ch.is_ascii_hexdigit())),
        "a full commit id: {:?}",
        view.session.base_commit
    );
    assert!(
        view.session.finished_at.is_some(),
        "finished_at stamped on completion"
    );

    // The completed run's worktree is RETAINED (the default 14-day window)…
    let workdir = PathBuf::from(
        view.session
            .workdir
            .clone()
            .expect("a bound run has a workdir"),
    );
    assert!(
        workdir.join("src/note.txt").is_file(),
        "the worktree at {} is kept after completion — the files view needs it",
        workdir.display()
    );
    // …until the operator ARCHIVES the run: the clean tree is reaped, the branch stays.
    assert!(core.archive_run(run_id, true, None).expect("archive"));
    let start = Instant::now();
    while workdir.exists() && start.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !workdir.exists(),
        "archiving reaps the retained (clean) worktree at {}",
        workdir.display()
    );
    let branches = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["branch", "--list", &expected_branch])
        .output()
        .expect("git runs");
    assert!(
        String::from_utf8_lossy(&branches.stdout).contains(&expected_branch),
        "the run branch is the record and survives the reap"
    );

    drop(core);
    let _ = std::fs::remove_dir_all(&repo);
}

// ── DES-L2 2E (core #489 / F-RC1-132, P7 "qe verify said PASS, deliver denied the same tree") ──
//
// The deliver unit's re-verify is the SAME baseline-diff floor verify runs — through the REAL
// engine: a `bug`-shaped def (creator `fix` → TOOL `verify`, the mirror of crew's qe verify phase,
// which arms no floor → TOOL `deliver`, `auto_deliver: true`) against a registered repo whose
// `test` is RED on the run base and on the head alike. Before 2E the deliver floor ran with no
// base and that shared failure denied the deliver outright; now the floor runs against the run's
// base commit (no remote ⇒ the lift is `skipped` ⇒ `LiftContext::base_commit`), the failure is
// classified against it and the deliver is CLEARED — the run completes.

/// A seat that COMMITS a change on the first agent unit it is handed (whatever its ord) and
/// answers judge sessions with a PASS; every later unit touches nothing.
#[cfg(unix)]
struct CommittingSeat {
    committed: Arc<Mutex<bool>>,
}
#[cfg(unix)]
impl StepRunner for CommittingSeat {
    fn run_unit(&self, input: &StepInput) -> StepOutput {
        let mut output = format!("did unit {}", input.unit.ord);
        if input.unit.session_id == "validator" {
            output = "PASS\nthe work meets the criterion\nPASS".to_string();
        } else if let Some(wd) = &input.workdir {
            let mut done = self.committed.lock().unwrap();
            if !*done {
                std::fs::create_dir_all(wd.join("src")).unwrap();
                std::fs::write(wd.join("src/fix.txt"), "the fix\n").unwrap();
                git(wd, &["add", "-A"]);
                git(wd, &["commit", "-qm", "fix: the run's work"]);
                *done = true;
            }
        }
        StepOutput {
            run_id: input.run_id.clone(),
            unit_ix: input.unit_ix,
            attempt: input.attempt,
            output,
            status: StepStatus::Ok,
            usage: None,
            files: Vec::new(),
            tools: Vec::new(),
            governed: false,
        }
    }
}

/// [`make_git_repo`] plus a `.wicked/checks.json` whose `test` FAILS with a cargo-style id line on
/// EVERY tree (the base shares the failure with any head) — the shape P7 hit: a red suite the
/// change did not cause.
#[cfg(unix)]
fn make_git_repo_with_a_red_test_on_the_base(name: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let repo = make_git_repo(name);
    // DES-FLOOR-V2: the shared red is excluded by NAME, so the runner must be one the floor can
    // inventory and deselect: a stand-in `cargo test` (absolute path, outside the tree) whose
    // only test `shared` fails, listed under `-- --list`, skipped under `--skip=shared`.
    let bin = std::env::temp_dir().join(format!(
        "wicked-core-w6floor-bin-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&bin);
    std::fs::create_dir_all(&bin).unwrap();
    let cargo = bin.join("cargo");
    std::fs::write(
        &cargo,
        "#!/bin/sh\nlist=0; skip=0\nfor a in \"$@\"; do case \"$a\" in\n\
         --list) list=1;; --skip=shared) skip=1;;\n\
         esac; done\necho '     Running unittests src/lib.rs (target/debug/deps/fixture-0)' >&2\n\
         if [ $list = 1 ]; then [ $skip = 0 ] && echo 'shared: test'; echo; echo '1 test, 0 benchmarks'; exit 0; fi\n\
         if [ $skip = 1 ]; then echo 'running 0 tests'; echo 'test result: ok. 0 passed; 0 failed; 1 filtered out'; exit 0; fi\n\
         echo 'running 1 test'; echo 'test shared ... FAILED'\necho; echo 'failures:'; echo '    shared'; echo\n\
         echo 'test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out'; exit 101\n",
    )
    .unwrap();
    std::fs::set_permissions(&cargo, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::create_dir_all(repo.join(".wicked")).unwrap();
    std::fs::write(
        repo.join(".wicked/checks.json"),
        serde_json::json!({ "test": [cargo.to_str().unwrap(), "test", "--no-fail-fast"], "timeout_s": 60 })
            .to_string(),
    )
    .unwrap();
    std::fs::write(repo.join(".gitignore"), "tmp/\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "a red test the base carries"]);
    // DES-BUILD-GUIDE: the base's build guide for the stand-in, verified on the commit before it.
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    let verified = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let argv: Vec<String> = [cargo.to_str().unwrap(), "test", "--no-fail-fast"]
        .iter()
        .map(|a| a.to_string())
        .collect();
    std::fs::write(
        repo.join(".wicked/build-guide.json"),
        serde_json::json!({"version": 1, "checks": [guide_support::libtest_guide(&argv, &verified)]})
        .to_string(),
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "the build guide"]);
    repo
}

#[cfg(unix)]
fn wait_terminal(core: &Core, run_id: &str) -> Option<SessionStatus> {
    let start = Instant::now();
    while start.elapsed() < WAIT_BUDGET {
        if let Ok(views) = core.sessions_detail() {
            if let Some(v) = views.iter().find(|v| v.session.id == run_id) {
                if matches!(
                    v.session.status,
                    SessionStatus::Completed
                        | SessionStatus::Failed
                        | SessionStatus::Cancelled
                        | SessionStatus::AwaitingHuman
                ) {
                    return Some(v.session.status);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    None
}

// These fixtures have a creator and a Tool verifier. Neither their two available
// seats nor auto_deliver is independent review. Answer only this run's current,
// numbered delivery opening (or its script's retry), exactly as a client would.
#[cfg(unix)]
fn answer_fixture_gate(core: &Core, id: &str, events: &[CoreEvent], retry: bool) {
    let (kind, intent, reviewed) = if retry {
        ("escalation", "retry", 3)
    } else {
        ("deliver", "deliver", 2)
    };
    let view = core.session_detail(id).unwrap().expect("the fixture run");
    let unit = &view.units[view.session.unit_ix];
    assert_eq!((unit.ord, unit.phase_id()), (3, Some("deliver")));
    assert!(unit.tool_cmd.is_some());
    let gate = core.gate_actions(id).unwrap().expect("a live gate");
    assert_eq!((gate.ord, gate.gate_kind.as_str()), (3, kind));
    let seq = gate.gate_seq.expect("a numbered gate");
    assert!(seq > 0);
    let last = events
        .iter()
        .rev()
        .find(|e| matches!(e, CoreEvent::AwaitingHuman { session, .. } if session == id));
    assert!(matches!(last, Some(CoreEvent::AwaitingHuman {
        ord: 3, reviewing_ord: Some(ord), gate_kind, gate_seq, ..
    }) if *ord == reviewed && gate_kind == kind && *gate_seq == seq));
    assert!(
        gate.actions
            .iter()
            .any(|a| a.action == "approve" && a.intent == intent),
        "{gate:?}"
    );
    core.confirm_gate_by(
        id,
        HumanDecision::Approve {
            amend: None,
            amend_scope: AmendScope::default(),
        },
        Some("fixture-operator".into()),
        Some(GateExpect {
            ord: Some(3),
            plan_rev: gate.plan_rev,
            gate_seq: Some(seq),
        }),
        true, // The fixture operator answered this numbered opening in person.
    )
    .expect("the offered answer still matches this opening");
}

// Preserve the original unsupported-sandbox path before any answer. A card
// before dispatch is not the script refusal these fixtures are exercising.
#[cfg(unix)]
fn first_delivery(
    core: &Core,
    id: &str,
    events: &std::sync::mpsc::Receiver<CoreEvent>,
) -> (Option<SessionStatus>, Vec<CoreEvent>) {
    prove_boundary();
    let first = wait_terminal(core, id);
    let mut seen = drain(events);
    prove_floor(&seen, id);
    if seen.iter().any(|e| {
        matches!(
            e,
            CoreEvent::RepoChecksEvaluated {
                sandbox_error: Some(_),
                ..
            }
        )
    }) {
        return (first, seen);
    }
    assert_eq!(first, Some(SessionStatus::AwaitingHuman));
    assert!(!seen.iter().any(|e| matches!(e,
        CoreEvent::UnitDispatched { session, ord: 3, .. } if session == id)));
    answer_fixture_gate(core, id, &seen, false);
    let status = wait_terminal(core, id);
    seen.extend(drain(events));
    prove_floor(&seen, id);
    assert!(seen.iter().any(|e| matches!(e,
        CoreEvent::UnitDispatched { session, ord: 3, attempt: 0, .. } if session == id)));
    (status, seen)
}

#[cfg(unix)]
#[test]
fn deliver_reverify_runs_the_baseline_diff_floor_against_the_run_base_2e() {
    let repo = make_git_repo_with_a_red_test_on_the_base("deliver-2e");
    let dir = std::env::temp_dir().join(format!(
        "wicked-core-w6floor-db-deliver-2e-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("estate.db").to_str().unwrap().to_string();
    let core = Core::spawn_with_engine(
        db,
        Arc::new(StubDispatcher),
        Arc::new(CommittingSeat {
            committed: Arc::new(Mutex::new(false)),
        }),
    );
    let entry = core
        .register_repo(RepoSpec {
            name: "deliver-2e".into(),
            root_path: repo.to_str().unwrap().into(),
            registered_at: 1,
            git_url: None,
            repo_key: None,
        })
        .expect("register");
    // crew's composed `bug` shape: the creator fixes, qe `verify` is a TOOL unit (no floor of its
    // own), `deliver` is the TOOL unit the engine lifts + re-verifies before the push.
    core.register_workflow(
        serde_json::json!({
            "id": "l2-2e-deliver",
            "phases": [
                // An `executes_code` creator must pin a validator or carry a human gate (the
                // registry refuses a gate that "approves with nothing checked"): the built-in
                // evidence floor (`EVIDENCE_FLOOR_PIN`, named by the registry's own refusal) —
                // the seat COMMITS, so clause 2 (commits on the run branch) passes.
                {"id": "fix", "executes_code": true, "role": "creator",
                 "validator_pin": "e2e7af1db9e48454"},
                {"id": "verify", "depends_on": ["fix"],
                 "executor": {"type": "tool", "cmd": ["true"]}},
                {"id": "deliver", "depends_on": ["verify"],
                 "executor": {"type": "tool", "cmd": ["true"]}}
            ]
        })
        .to_string(),
    )
    .expect("register the def");
    let events = core.subscribe();
    let run_id = "r-l2-2e";
    core.launch_run(LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "Fix the bug.".into(),
        clis: vec![cli("a"), cli("b")],
        entity_mode: wicked_core::EntityMode::Shared,
        session_id: run_id.into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: true,
        repo_ref: Some(entry.id.clone()),
        workflow: Some("l2-2e-deliver".into()),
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
    let (status, evs) = first_delivery(&core, run_id, &events);
    let frames: Vec<(u32, bool, Option<String>)> = evs
        .iter()
        .filter_map(|ev| match ev {
            CoreEvent::RepoChecksEvaluated {
                ord,
                passed,
                sandbox_error,
                ..
            } => Some((*ord, *passed, sandbox_error.clone())),
            _ => None,
        })
        .collect();
    if frames.iter().any(|(_, _, e)| e.is_some()) {
        eprintln!(
            "governed_floor_and_fence: no OS-sandbox tool on this host — the deliver floor cannot \
             run; skipped ({frames:?})"
        );
        drop(core);
        let _ = std::fs::remove_dir_all(&repo);
        return;
    }
    assert_eq!(
        status,
        Some(SessionStatus::Completed),
        "a red test the base shares must not deny the deliver (2E); checks frames: {frames:?}"
    );
    let (deliver_ord, lift) = evs
        .iter()
        .find_map(|ev| match ev {
            CoreEvent::DeliverLiftEvaluated { ord, outcome, .. } => Some((*ord, outcome.clone())),
            _ => None,
        })
        .expect("the deliver unit was lifted (or the lift was decided)");
    assert_eq!(
        lift, "skipped",
        "no remote ⇒ the lift is skipped, the run base measures"
    );
    let base_commit = core
        .sessions_detail()
        .unwrap()
        .into_iter()
        .find(|v| v.session.id == run_id)
        .and_then(|v| v.session.base_commit)
        .expect("a bound run records its base commit");
    let deliver_frame = evs
        .iter()
        .find_map(|ev| match ev {
            CoreEvent::RepoChecksEvaluated {
                ord,
                passed,
                checks,
                env,
                ..
            } if *ord == deliver_ord => Some((*passed, checks.clone(), env.clone())),
            _ => None,
        })
        .expect("the deliver re-verify's repoChecksEvaluated frame");
    let (passed, checks, env) = deliver_frame;
    assert!(
        passed,
        "the deliver floor PASSED with the shared failure classified: {checks:?}"
    );
    let c = checks.first().expect("the repo's `test` ran at deliver");
    assert_eq!(c.name, "test");
    assert_eq!(c.failure_ids, vec!["test shared".to_string()]);
    assert!(
        c.classification.is_some() && !c.denies(),
        "a failure the base shares is classified, never a bare failure: {c:?}"
    );
    let base = c
        .base
        .as_ref()
        .expect("the deliver floor ran WITH a base — the run's base commit rides the frame");
    assert_eq!(
        base.head, base_commit,
        "the deliver re-verify measured against the session's base_commit"
    );
    assert_eq!(
        base.run.as_ref().map(|r| r.failure_ids.clone()),
        Some(vec!["test shared".to_string()]),
        "the base run itself is on the record"
    );
    let env = env.expect("the env record rides a floor that ran");
    assert!(
        env.tmpdir.len() < 60,
        "the deliver floor's TMPDIR is the short private dir (2A): {} ({} bytes)",
        env.tmpdir,
        env.tmpdir.len()
    );
    assert!(
        !evs.iter().any(|ev| matches!(
            ev,
            CoreEvent::RepoChecksEvaluated { ord, passed: false, .. } if *ord == deliver_ord
        )),
        "nothing was refused at deliver"
    );
    drop(core);
    let _ = std::fs::remove_dir_all(&repo);
}

/// A seat that, on the first agent unit, commits the run's own change AND lands another pull
/// request's bump to `servers/giphy/config.json` on `origin` (the garden#1680 giphy shape: main
/// moves while the run is open). Judge sessions get a PASS.
#[cfg(unix)]
struct CommitAndLandSeat {
    origin: PathBuf,
    done: Arc<Mutex<bool>>,
}
#[cfg(unix)]
impl StepRunner for CommitAndLandSeat {
    fn run_unit(&self, input: &StepInput) -> StepOutput {
        let mut output = format!("did unit {}", input.unit.ord);
        if input.unit.session_id == "validator" {
            output = "PASS\nthe work meets the criterion\nPASS".to_string();
        } else if let Some(wd) = &input.workdir {
            let mut done = self.done.lock().unwrap();
            if !*done {
                std::fs::create_dir_all(wd.join("src")).unwrap();
                std::fs::write(wd.join("src/fix.txt"), "the fix\n").unwrap();
                git(wd, &["add", "-A"]);
                git(wd, &["commit", "-qm", "fix: the run's work"]);
                land_giphy_bump(&self.origin);
                *done = true;
            }
        }
        StepOutput {
            run_id: input.run_id.clone(),
            unit_ix: input.unit_ix,
            attempt: input.attempt,
            output,
            status: StepStatus::Ok,
            usage: None,
            files: Vec::new(),
            tools: Vec::new(),
            governed: false,
        }
    }
}

/// Another pull request lands on `origin`'s default branch: giphy's config is bumped.
#[cfg(unix)]
fn land_giphy_bump(origin: &Path) {
    let other = origin.with_extension("other");
    let _ = std::fs::remove_dir_all(&other);
    let out = Command::new("git")
        .args(["clone", "-q"])
        .arg(origin)
        .arg(&other)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    git(&other, &["config", "user.email", "t@example.invalid"]);
    git(&other, &["config", "user.name", "t"]);
    git(&other, &["config", "commit.gpgsign", "false"]);
    std::fs::write(
        other.join("servers/giphy/config.json"),
        "{\"version\": 2}\n",
    )
    .unwrap();
    git(&other, &["commit", "-qam", "bump giphy"]);
    // A fixture push to the bare remote it made (the same hermetic shape as `deliver_lift`'s
    // `run_git`: a fenced seat's push kill rides `GIT_CONFIG_*`).
    let out = Command::new("git")
        .arg("-C")
        .arg(&other)
        .args(["push", "-q", "origin", "HEAD"])
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

/// A launched core#2124 run (test helper): `origin` is a bare clone of a repo holding giphy's
/// config, the seat commits `src/fix.txt` and lands a giphy bump on `origin` while the run is open,
/// and the deliver TOOL unit runs `deliver` (the deliver script's stand-in). Returns at the run's
/// first stop (terminal, or parked at a gate), or `None` when this host has no OS sandbox for the
/// deliver floor (skipped, said on stderr).
#[cfg(unix)]
struct Run2124 {
    core: Core,
    events: std::sync::mpsc::Receiver<CoreEvent>,
    repo: PathBuf,
    origin: PathBuf,
    run_id: String,
    status: Option<SessionStatus>,
    stopped: Vec<CoreEvent>,
}

#[cfg(unix)]
impl Run2124 {
    fn launch(name: &str, deliver: &str) -> Option<Run2124> {
        let repo = make_git_repo(name);
        std::fs::create_dir_all(repo.join("servers/giphy")).unwrap();
        std::fs::write(repo.join("servers/giphy/config.json"), "{\"version\": 1}\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "giphy"]);
        let origin = repo.with_extension("origin.git");
        let _ = std::fs::remove_dir_all(&origin);
        let out = Command::new("git")
            .args(["clone", "-q", "--bare"])
            .arg(&repo)
            .arg(&origin)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        git(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&repo, &["fetch", "-q", "origin"]);
        git(&repo, &["remote", "set-head", "origin", "-a"]);
        let dir = std::env::temp_dir().join(format!(
            "wicked-core-w6floor-db-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("estate.db").to_str().unwrap().to_string();
        let core = Core::spawn_with_engine(
            db,
            Arc::new(StubDispatcher),
            Arc::new(CommitAndLandSeat {
                origin: origin.clone(),
                done: Arc::new(Mutex::new(false)),
            }),
        );
        let entry = core
            .register_repo(RepoSpec {
                name: name.into(),
                root_path: repo.to_str().unwrap().into(),
                registered_at: 1,
                git_url: None,
                repo_key: None,
            })
            .expect("register");
        core.register_workflow(
            serde_json::json!({
                "id": name,
                "phases": [
                    {"id": "fix", "executes_code": true, "role": "creator",
                     "validator_pin": "e2e7af1db9e48454"},
                    {"id": "verify", "depends_on": ["fix"],
                     "executor": {"type": "tool", "cmd": ["true"]}},
                    {"id": "deliver", "depends_on": ["verify"],
                     "executor": {"type": "tool", "cmd": ["sh", "-c", deliver]}},
                    // A reader of the run's base after deliver: install-plan's
                    // `WICKED_RUN_BASE..HEAD` (core#2131 row e).
                    {"id": "install", "depends_on": ["deliver"],
                     "executor": {"type": "tool", "cmd": ["sh", "-c", RUN_BASE_READER]}}
                ]
            })
            .to_string(),
        )
        .expect("register the def");
        let events = core.subscribe();
        let run_id = format!("r-{name}");
        core.launch_run(LaunchSpec {
            scope: None,
            base_ref: None,
            project_id: None,
            problem: "Fix the bug.".into(),
            clis: vec![cli("a"), cli("b")],
            entity_mode: wicked_core::EntityMode::Shared,
            session_id: run_id.clone(),
            human_confirm: HumanConfirm::None,
            auto_deliver: true,
            repo_ref: Some(entry.id.clone()),
            workflow: Some(name.into()),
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
        let (status, evs) = first_delivery(&core, &run_id, &events);
        if evs.iter().any(|ev| {
            matches!(
                ev,
                CoreEvent::RepoChecksEvaluated {
                    sandbox_error: Some(_),
                    ..
                }
            )
        }) {
            eprintln!(
                "governed_floor_and_fence: no OS-sandbox tool on this host — the deliver floor \
                 cannot run; skipped"
            );
            drop(core);
            let _ = std::fs::remove_dir_all(&repo);
            let _ = std::fs::remove_dir_all(&origin);
            return None;
        }
        // A waiting card alone could be the initial approval, or a guard refusal.
        let expected = match deliver {
            REFUSING_DELIVER => Some("deliver: the push was refused"),
            FOLLOW_UP_DELIVER => Some("deliver: the pull request could not be opened"),
            _ => None,
        };
        if let Some(refusal) = expected {
            assert!(
                evs.iter().any(|e| matches!(e,
                CoreEvent::StepFailed { session, ord: 3, attempt: 0, detail, .. }
                if session == &run_id && detail.contains(refusal))),
                "the first delivery command must refuse: {refusal}"
            );
        }
        Some(Run2124 {
            stopped: evs,
            core,
            events,
            repo,
            origin,
            run_id,
            status,
        })
    }

    fn rev(&self, r: &str) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.repo)
            .args(["rev-parse", r])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// The run's recorded base and its run branch, as the session stores them.
    fn base_and_branch(&self) -> (String, String) {
        let session = self
            .core
            .sessions_detail()
            .unwrap()
            .into_iter()
            .find(|v| v.session.id == self.run_id)
            .map(|v| v.session)
            .expect("the run");
        (
            session.base_commit.expect("the run's base"),
            session.run_branch.expect("the run branch"),
        )
    }

    /// The run's worktree: the one `git worktree list` has on `branch`.
    fn worktree(&self, branch: &str) -> PathBuf {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.repo)
            .args(["worktree", "list", "--porcelain"])
            .output()
            .unwrap();
        let listed = String::from_utf8_lossy(&out.stdout).to_string();
        let want = format!("branch refs/heads/{branch}");
        listed
            .split("\n\n")
            .find(|entry| entry.lines().any(|l| l == want))
            .and_then(|entry| entry.lines().next()?.strip_prefix("worktree "))
            .map(PathBuf::from)
            .unwrap_or_else(|| panic!("no worktree on {branch}: {listed}"))
    }

    /// `git diff --name-only base..run_branch`: what the run diff names.
    fn diff(&self) -> String {
        let (base, branch) = self.base_and_branch();
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.repo)
            .args(["diff", "--name-only", &format!("{base}..{branch}")])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// The refusal offers a retry. The fresh delivery gate then asks separately
    /// about the new subject. An escalation answer alone cannot dispatch it.
    fn approve_retry(&self) -> Vec<CoreEvent> {
        let id = &self.run_id;
        answer_fixture_gate(&self.core, id, &self.stopped, true);
        assert_eq!(
            wait_terminal(&self.core, id),
            Some(SessionStatus::AwaitingHuman)
        );
        let mut seen = drain(&self.events);
        assert!(!seen.iter().any(|e| matches!(e,
            CoreEvent::UnitDispatched { session, .. } if session == id)));
        answer_fixture_gate(&self.core, id, &seen, false);
        let status = wait_terminal(&self.core, id);
        seen.extend(drain(&self.events));
        assert!(matches!(
            status,
            Some(SessionStatus::Completed | SessionStatus::AwaitingHuman)
        ));
        assert!(seen.iter().any(|e| matches!(e,
            CoreEvent::UnitDispatched { session, ord: 3, attempt: n, .. }
            if session == id && *n == 1)));
        seen
    }
}

#[cfg(unix)]
impl Drop for Run2124 {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.repo);
        let _ = std::fs::remove_dir_all(&self.origin);
        let _ = std::fs::remove_dir_all(self.origin.with_extension("other"));
    }
}

/// core#2124, through the real entry point (a launched run whose deliver TOOL unit rebases onto
/// `origin`'s moved default branch, as crew's `deliver.ts` does): the run's base follows deliver.
/// After the run, the session's `base_commit` is `origin`'s new tip, and `base..run_branch` names
/// only the run's own file. Before core#2124 the base stayed at the mint commit and the diff also
/// named giphy's config (main's commit), which is what install-plan read.
#[cfg(unix)]
#[test]
fn a_delivered_runs_base_is_the_tip_deliver_rebased_it_onto_2124() {
    // The deliver script's own fetch and rebase (crew `deliver.ts`), nothing pushed.
    let Some(run) = Run2124::launch(
        "deliver-2124",
        "git fetch -q origin && git rebase -q origin/HEAD",
    ) else {
        return;
    };
    assert_eq!(run.status, Some(SessionStatus::Completed));
    let (base, _) = run.base_and_branch();
    assert_eq!(
        base,
        run.rev("origin/HEAD"),
        "the base is the tip deliver rebased the run onto"
    );
    assert_eq!(
        run.diff(),
        "src/fix.txt",
        "the run's diff holds only its own change, not main's giphy bump"
    );
}

/// The Tool unit after deliver: what `WICKED_RUN_BASE..HEAD` names, on one line.
#[cfg(unix)]
const RUN_BASE_READER: &str =
    "echo \"run-base-diff: $(git diff --name-only \"$WICKED_RUN_BASE\"..HEAD | tr '\\n' ' ')\"";

/// The deliver script's stand-in for the retry rows: fetch and rebase onto `origin`'s default
/// branch, then refuse, as `deliver.ts` does, with "nothing to deliver" once the branch holds
/// nothing `origin` lacks, else as a push that failed. Both park the run at the deliver gate.
#[cfg(unix)]
const REFUSING_DELIVER: &str =
    "echo entered >> \"$(git rev-parse --git-path w6-script)\" || exit 97; \
    git fetch -q origin && git rebase -q origin/HEAD && \
    if [ -z \"$(git rev-list origin/HEAD..HEAD)\" ]; then echo 'deliver: nothing to deliver'; \
    else echo 'deliver: the push was refused'; fi; exit 1";

/// core#2124 R-B: a deliver retried after the run's pull request merged. The first attempt moves
/// the run onto main's tip and fails (its base is that tip: the branch moved and holds the run's
/// commit). The pull request then merges (`merge`), and the operator retries: the lift pins main's
/// new tip, which now holds the run's commit. The guard refuses the empty change before the script.
/// The run's diff still names only its own file; before the R-B fold the retry recorded main's
/// tip as the base and the diff went empty.
#[cfg(unix)]
fn a_retry_after_the_merge_keeps_the_run_diff(name: &str, merge: impl Fn(&Run2124, &str)) {
    let Some(run) = Run2124::launch(name, REFUSING_DELIVER) else {
        return;
    };
    assert_eq!(
        run.status,
        Some(SessionStatus::AwaitingHuman),
        "the push refusal parks"
    );
    let tip = run.rev("origin/HEAD");
    let (base, branch) = run.base_and_branch();
    assert_eq!(
        base, tip,
        "the failed first attempt moved the branch: its base followed"
    );
    assert_eq!(run.diff(), "src/fix.txt");
    merge(&run, &branch);
    // The first line of this synthetic script appends once on every actual
    // invocation. Its witness is in the disposable worktree's private Git
    // directory so it neither changes the tested tree nor travels on push.
    let dir = Command::new("git")
        .arg("-C")
        .arg(run.worktree(&branch))
        .args(["rev-parse", "--absolute-git-dir"])
        .output()
        .unwrap();
    assert!(dir.status.success());
    let marker = PathBuf::from(String::from_utf8(dir.stdout).unwrap().trim()).join("w6-script");
    assert_eq!(std::fs::read(&marker).unwrap(), b"entered\n");
    let refs = || {
        let output = Command::new("git")
            .arg("-C")
            .arg(&run.origin)
            .args(["show-ref", "--head"])
            .output()
            .unwrap();
        assert!(output.status.success() && !output.stdout.is_empty());
        output.stdout
    };
    let before = refs();
    let retry = run.approve_retry();
    assert_eq!(
        run.diff(),
        "src/fix.txt",
        "a retry after the merge keeps the run's own diff"
    );
    let (after, _) = run.base_and_branch();
    assert_eq!(after, tip, "the retry moved nothing");
    // The only two retry fixtures here have already merged, so there is no
    // current change to judge. Never count a string in ToolExecutorDispatched.cmd
    // as script output. The rule guard stops this attempt before the shell.
    let id = &run.run_id;
    let view = run.core.session_detail(id).unwrap().unwrap();
    assert_eq!(view.session.status, SessionStatus::AwaitingHuman);
    let unit = &view.units[view.session.unit_ix];
    assert_eq!(
        (unit.ord, unit.phase_id(), unit.last_attempt),
        (3, Some("deliver"), Some(1))
    );
    assert_eq!(unit.status, wicked_core::UnitStatus::Rejected);
    assert_eq!(unit.denial.as_ref().unwrap().source, "deliver_refusal");
    let held = unit.denials_behind.as_ref().unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].source, "rules_unchecked");
    let note = unit.rule_check.as_ref().unwrap().note.as_deref().unwrap();
    assert_eq!(note, "Rule RVWL-1001 requires a current result for this change. Review this version before delivery.");
    let gate = run.core.gate_actions(id).unwrap().unwrap();
    assert_eq!((gate.ord, gate.gate_kind.as_str()), (3, "escalation"));
    assert!(gate.actions.iter().any(|a| a.action == "retry_rules"));
    let mut chain = Vec::new();
    let mut output = String::new();
    for e in &retry {
        match e {
            CoreEvent::UnitDispatched {
                session,
                ord: 3,
                attempt: 1,
                ..
            } if session == id => chain.push("attempt"),
            CoreEvent::UnitOutputDelta {
                session,
                ord: 3,
                attempt: 1,
                text,
            } if session == id => output.push_str(text),
            CoreEvent::UnitOutputCaptured {
                session,
                ord: 3,
                attempt: 1,
                step_status,
                output_bytes,
                ..
            } if session == id => {
                assert_eq!(step_status, "failed");
                assert_eq!(*output_bytes, output.len());
                chain.push("captured");
            }
            CoreEvent::StepFailed {
                session,
                ord: 3,
                attempt: 1,
                detail,
                failure_kind: wicked_core::StepFailureKind::WorkerError,
            } if session == id => {
                assert_eq!(detail, &output);
                assert!(detail.contains(note) && detail.ends_with("Nothing was pushed."));
                chain.push("refused");
            }
            CoreEvent::AwaitingHuman {
                session,
                ord: 3,
                reviewing_ord: Some(3),
                prompt,
                gate_kind,
                gate_seq,
                ..
            } if session == id && gate_kind == "escalation" => {
                assert_eq!(Some(*gate_seq), gate.gate_seq);
                assert!(prompt.starts_with(&output));
                chain.push("held");
            }
            CoreEvent::UnitDone { session, ord: 3 } | CoreEvent::SessionCompleted { session }
                if session == id =>
            {
                panic!("the refused send cannot complete")
            }
            _ => {}
        }
    }
    assert_eq!(chain, ["attempt", "captured", "refused", "held"]);
    assert_eq!(std::fs::read(&marker).unwrap(), b"entered\n");
    assert_eq!(refs(), before);
    assert_eq!(
        run.rev(&format!("{branch}^{{tree}}")),
        run.rev("origin/HEAD^{tree}")
    );
}

/// A fixture push to the bare remote (`land_giphy_bump`'s hermetic shape).
#[cfg(unix)]
fn push_to_origin(repo: &Path, refspec: &str) {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["push", "-q", "origin", refspec])
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

#[cfg(unix)]
#[test]
fn a_deliver_retried_after_a_fast_forward_merge_keeps_the_run_diff_2124() {
    a_retry_after_the_merge_keeps_the_run_diff("deliver-2124-ff", fast_forward_merge);
}

#[cfg(unix)]
#[test]
fn a_deliver_retried_after_a_merge_commit_keeps_the_run_diff_2124() {
    a_retry_after_the_merge_keeps_the_run_diff("deliver-2124-mc", merge_commit_merge);
}

/// A clone of `origin` on its default branch, with the run branch fetched as `pr`: where a
/// fixture merges the run's pull request, then pushes `HEAD`.
#[cfg(unix)]
fn clone_with_the_pull_request(run: &Run2124, branch: &str) -> PathBuf {
    let other = run.origin.with_extension("other");
    let _ = std::fs::remove_dir_all(&other);
    let out = Command::new("git")
        .args(["clone", "-q"])
        .arg(&run.origin)
        .arg(&other)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    git(&other, &["config", "user.email", "t@example.invalid"]);
    git(&other, &["config", "user.name", "merger"]);
    git(&other, &["config", "commit.gpgsign", "false"]);
    git(
        &other,
        &[
            "fetch",
            "-q",
            run.repo.to_str().unwrap(),
            &format!("{branch}:pr"),
        ],
    );
    other
}

/// The pull request merges by fast-forward, on the forge: the default branch IS the run branch's
/// tip. The operator's clone has not fetched it.
#[cfg(unix)]
fn fast_forward_merge(run: &Run2124, branch: &str) {
    let other = clone_with_the_pull_request(run, branch);
    git(&other, &["merge", "-q", "--ff-only", "pr"]);
    push_to_origin(&other, "HEAD");
}

/// The pull request merges with a merge commit on main (the retry's rebase then moves the branch
/// onto it). The clone's checked-out branch is origin's default: the merge lands there.
#[cfg(unix)]
fn merge_commit_merge(run: &Run2124, branch: &str) {
    let other = clone_with_the_pull_request(run, branch);
    git(
        &other,
        &["merge", "-q", "--no-ff", "-m", "Merge pull request", "pr"],
    );
    push_to_origin(&other, "HEAD");
}

/// The pull request merges as one squashed commit: main never holds the run's commit itself.
#[cfg(unix)]
fn squash_merge(run: &Run2124, branch: &str) {
    let other = clone_with_the_pull_request(run, branch);
    git(&other, &["merge", "-q", "--squash", "pr"]);
    git(&other, &["commit", "-qm", "The pull request (#1)"]);
    assert_not_ancestor(&other, "pr", "HEAD");
    push_to_origin(&other, "HEAD");
}

/// The pull request merges by rebase: main gets a copy of the run's commit (another committer),
/// never the commit itself.
#[cfg(unix)]
fn rebase_merge(run: &Run2124, branch: &str) {
    let other = clone_with_the_pull_request(run, branch);
    let base = String::from_utf8_lossy(
        &Command::new("git")
            .arg("-C")
            .arg(&other)
            .args(["merge-base", "HEAD", "pr"])
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();
    git(
        &other,
        &["cherry-pick", "--allow-empty", &format!("{base}..pr")],
    );
    assert_not_ancestor(&other, "pr", "HEAD");
    push_to_origin(&other, "HEAD");
}

#[cfg(unix)]
fn assert_not_ancestor(repo: &Path, ancestor: &str, descendant: &str) {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "premise: main holds a copy: {out:?}"
    );
}

/// The deliver script's stand-in for the core#2131 rows: fetch and rebase onto `origin`'s default
/// branch, then deliver once the follow-up (`src/b.txt`) is there, else refuse as a pull request
/// that could not be opened (the run parks at the deliver gate).
#[cfg(unix)]
const FOLLOW_UP_DELIVER: &str = "git fetch -q origin && git rebase -q origin/HEAD && \
    if [ -e src/b.txt ]; then echo 'deliver: delivered the follow-up'; \
    else echo 'deliver: the pull request could not be opened'; exit 1; fi";

/// The core#2131 setup: the first attempt moved the run onto main's tip (its base) and failed
/// after its push; the pull request merges (`merge`); a send-back commits `src/b.txt`; the
/// operator retries. Answers the run, the first attempt's base, the run branch and the retry's
/// events; `None` when this host has no OS sandbox for the deliver floor.
#[cfg(unix)]
fn retry_a_follow_up_after(
    name: &str,
    merge: impl Fn(&Run2124, &str),
    fetched_after_the_merge: bool,
) -> Option<(Run2124, String, String, String)> {
    let run = Run2124::launch(name, FOLLOW_UP_DELIVER)?;
    assert_eq!(
        run.status,
        Some(SessionStatus::AwaitingHuman),
        "the refusal parks"
    );
    let tip = run.rev("origin/HEAD");
    let (base, branch) = run.base_and_branch();
    assert_eq!(
        base, tip,
        "the first attempt moved the run: its base followed"
    );
    // The first attempt's push (`git push -u origin <branch>`) landed before the step that
    // failed: the clone's tracking ref of the run branch is the delivered tip, and the branch
    // tracks it (a later fetch moves `HEAD@{upstream}` to whatever the pull request's head
    // became, as the parked core#2133 read it).
    push_to_origin(&run.repo, &format!("{branch}:refs/heads/{branch}"));
    git(
        &run.repo,
        &[
            "branch",
            "-q",
            "--set-upstream-to",
            &format!("origin/{branch}"),
            &branch,
        ],
    );
    merge(&run, &branch);
    if fetched_after_the_merge {
        // Another deliver in the same clone fetched main after the merge, before the retry.
        git(&run.repo, &["fetch", "-q", "origin"]);
    }
    let wt = run.worktree(&branch);
    std::fs::write(wt.join("src/b.txt"), "the follow-up\n").unwrap();
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-qm", "the follow-up"]);
    let retry = run.approve_retry();
    assert!(retry.iter().any(|e| matches!(e,
        CoreEvent::UnitDone { session, ord: 3 } if session == &run.run_id)));
    let evs = format!("{retry:?}");
    Some((run, tip, branch, evs))
}

/// core#2131: a follow-up delivered after the run's pull request merged. The first attempt moves
/// the run onto main's tip, which becomes its base, and fails. The pull request merges (`merge`),
/// a send-back to the creator commits `src/b.txt` on the run branch, and the operator retries: the
/// deliver script rebases onto main's tip, which holds the run's merged commit, and delivers.
/// That tip must not become the base: before core#2131 it did, and the run diff and the next
/// Tool unit's `WICKED_RUN_BASE..HEAD` were `src/b.txt` alone. The base stays, so both keep the
/// merged commit, whichever way the pull request merged.
#[cfg(unix)]
fn a_follow_up_after_the_merge_keeps_the_merged_work(
    name: &str,
    merge: impl Fn(&Run2124, &str),
    fetched_after_the_merge: bool,
) {
    let Some((run, tip, branch, evs)) =
        retry_a_follow_up_after(name, merge, fetched_after_the_merge)
    else {
        return;
    };
    let tail: String = evs
        .chars()
        .skip(evs.chars().count().saturating_sub(6000))
        .collect();
    assert!(
        evs.contains("delivered the follow-up"),
        "the retry ran the deliver script and it delivered the follow-up: {tail}"
    );
    assert_eq!(
        run_base_diff(&evs).as_deref(),
        Some("src/b.txt src/fix.txt "),
        "the Tool unit after deliver reads the merged commit in `WICKED_RUN_BASE..HEAD`: {tail}"
    );
    assert_eq!(
        run.diff(),
        "src/b.txt\nsrc/fix.txt",
        "the follow-up's diff keeps the run's merged commit"
    );
    let (after, _) = run.base_and_branch();
    assert_eq!(after, tip, "the base stayed where the first attempt put it");
    // Premise: the retry rebased the branch onto the merged tip, which holds the run's commit.
    let merged = run.rev("origin/HEAD");
    assert_ne!(merged, tip, "premise: main moved");
    let out = Command::new("git")
        .arg("-C")
        .arg(&run.repo)
        .args(["diff", "--name-only", &format!("{merged}..{branch}")])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "src/b.txt",
        "premise: from the merged tip the branch adds only the follow-up"
    );
}

#[cfg(unix)]
#[test]
fn a_follow_up_after_a_fast_forward_merge_keeps_the_merged_work_2131() {
    a_follow_up_after_the_merge_keeps_the_merged_work("deliver-2131-ff", fast_forward_merge, false);
}

#[cfg(unix)]
#[test]
fn a_follow_up_after_a_merge_commit_merge_keeps_the_merged_work_2131() {
    a_follow_up_after_the_merge_keeps_the_merged_work("deliver-2131-mc", merge_commit_merge, false);
}

#[cfg(unix)]
#[test]
fn a_follow_up_after_a_squash_merge_keeps_the_merged_work_2131() {
    a_follow_up_after_the_merge_keeps_the_merged_work("deliver-2131-sq", squash_merge, false);
}

/// core#2131, coord 13:37Z: the clone fetched main after a fast-forward or merge-commit merge,
/// before the retry read it, so main's commits include the run's own. Main's tip still carries
/// the tree the engine recorded on the first deliver, so the base stays.
#[cfg(unix)]
#[test]
fn a_follow_up_after_a_fast_forward_merge_fetched_before_the_retry_keeps_the_merged_work_2131() {
    a_follow_up_after_the_merge_keeps_the_merged_work("deliver-2131-fff", fast_forward_merge, true);
}

#[cfg(unix)]
#[test]
fn a_follow_up_after_a_merge_commit_merge_fetched_before_the_retry_keeps_the_merged_work_2131() {
    a_follow_up_after_the_merge_keeps_the_merged_work("deliver-2131-fmc", merge_commit_merge, true);
}

#[cfg(unix)]
#[test]
fn a_follow_up_after_a_rebase_merge_keeps_the_merged_work_2131() {
    a_follow_up_after_the_merge_keeps_the_merged_work("deliver-2131-rb", rebase_merge, false);
}

/// The pull request merges by fast-forward, then main reverts it (core#2131 R-B r1).
#[cfg(unix)]
fn fast_forward_merge_then_revert(run: &Run2124, branch: &str) {
    let other = clone_with_the_pull_request(run, branch);
    git(&other, &["merge", "-q", "--ff-only", "pr"]);
    git(&other, &["revert", "--no-edit", "HEAD"]);
    push_to_origin(&other, "HEAD");
}

/// The pull request merges by fast-forward, then another pull request bumps giphy's config.
#[cfg(unix)]
fn fast_forward_merge_then_a_giphy_bump(run: &Run2124, branch: &str) {
    let other = clone_with_the_pull_request(run, branch);
    git(&other, &["merge", "-q", "--ff-only", "pr"]);
    std::fs::write(
        other.join("servers/giphy/config.json"),
        "{\"version\": 3}\n",
    )
    .unwrap();
    git(&other, &["commit", "-qam", "bump giphy again"]);
    push_to_origin(&other, "HEAD");
}

/// The follow-up retried after `merge`: it delivered, the base moved onto main's tip, and the
/// run diff and the next Tool unit's `WICKED_RUN_BASE..HEAD` name the follow-up alone, never
/// giphy's config (core#2131's loud shape, the side that installs nothing wrongly).
#[cfg(unix)]
fn a_follow_up_after_moves_the_base(
    name: &str,
    merge: impl Fn(&Run2124, &str),
    fetched_after_the_merge: bool,
) {
    let Some((run, tip, _, evs)) = retry_a_follow_up_after(name, merge, fetched_after_the_merge)
    else {
        return;
    };
    let tail: String = evs
        .chars()
        .skip(evs.chars().count().saturating_sub(6000))
        .collect();
    assert!(
        evs.contains("delivered the follow-up"),
        "the retry ran the deliver script and it delivered the follow-up: {tail}"
    );
    assert_eq!(
        run_base_diff(&evs).as_deref(),
        Some("src/b.txt "),
        "the Tool unit after deliver reads only the follow-up, never giphy's config: {tail}"
    );
    assert_eq!(run.diff(), "src/b.txt", "the follow-up's diff");
    let (after, _) = run.base_and_branch();
    assert_ne!(after, tip, "the base moved");
    assert_eq!(after, run.rev("origin/HEAD"), "onto main's tip");
}

/// What the Tool unit after deliver printed (`RUN_BASE_READER`): the paths `WICKED_RUN_BASE..HEAD`
/// names, read from the events' debug text up to the end of that line (the command's own text,
/// which the dispatch event carries, is skipped). `None` when it never ran.
#[cfg(unix)]
fn run_base_diff(evs: &str) -> Option<String> {
    const MARK: &str = "run-base-diff: ";
    evs.match_indices(MARK)
        .map(|(at, _)| &evs[at + MARK.len()..])
        .find(|rest| !rest.starts_with('$'))
        .map(|rest| rest[..rest.find(['\\', '"']).unwrap_or(rest.len())].to_string())
}

/// core#2131 (DES row 3): the run's pull request merged, then main reverted it. Main's tip holds
/// no tree the engine delivered, so the base moves (main's behaviour): the follow-up's diff is
/// its own file, and the retry is not refused by name.
#[cfg(unix)]
#[test]
fn a_follow_up_after_the_merge_was_reverted_moves_the_base_2131() {
    a_follow_up_after_moves_the_base("deliver-2131-rv", fast_forward_merge_then_revert, false);
}

/// Another pull request bumps giphy's config on main; the pull request's branch takes main in
/// (`absorb`, run in a clone on the pull request's head `pr`), that head is pushed onto the run's
/// branch on `origin` (a revision run, GitHub's "Update branch", a manual push), and the pull
/// request merges by fast-forward. Main's tip then carries giphy's bump on top of the run's work.
/// The rows fetch before the retry, so the run branch's tracking ref is the absorbed head (as when
/// a revision run pushes onto the pull request from the same clone).
#[cfg(unix)]
fn main_absorbed_then_fast_forward(run: &Run2124, branch: &str, absorb: &[&[&str]]) {
    let other = clone_with_the_pull_request(run, branch);
    std::fs::write(
        other.join("servers/giphy/config.json"),
        "{\"version\": 3}\n",
    )
    .unwrap();
    git(&other, &["commit", "-qam", "bump giphy again"]);
    push_to_origin(&other, "HEAD");
    git(&other, &["checkout", "-q", "pr"]);
    for step in absorb {
        git(&other, step);
    }
    push_to_origin(&other, &format!("+pr:refs/heads/{branch}"));
    let default = String::from_utf8_lossy(
        &Command::new("git")
            .arg("-C")
            .arg(&other)
            .args(["rev-parse", "--abbrev-ref", "origin/HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();
    let default = default
        .strip_prefix("origin/")
        .expect("origin/HEAD names a branch")
        .to_string();
    push_to_origin(&other, &format!("pr:refs/heads/{default}"));
}

/// core#2131 DES row 2 (the wrong install the parked core#2133 made: adjudications of its r2):
/// main is merged into the pull request's head, which merges by fast-forward. A kept base would
/// put giphy's bump into `WICKED_RUN_BASE..HEAD`, where install-plan reads it as the run's one
/// changed config. Main's tip is not a tree the engine delivered: the base moves.
#[cfg(unix)]
#[test]
fn a_follow_up_after_main_was_merged_into_the_pull_request_moves_the_base_2131() {
    a_follow_up_after_moves_the_base(
        "deliver-2131-um",
        |run, branch| {
            main_absorbed_then_fast_forward(
                run,
                branch,
                &[&["merge", "-q", "--no-edit", "origin/HEAD"]],
            )
        },
        true,
    );
}

/// core#2131 DES row 2, the update-by-rebase variant: the pull request's branch is rebased onto
/// main (which holds giphy's bump) and pushed, then merges by fast-forward. The base moves.
#[cfg(unix)]
#[test]
fn a_follow_up_after_the_pull_request_was_rebased_onto_main_moves_the_base_2131() {
    a_follow_up_after_moves_the_base(
        "deliver-2131-ur",
        |run, branch| {
            main_absorbed_then_fast_forward(run, branch, &[&["rebase", "-q", "origin/HEAD"]])
        },
        true,
    );
}

/// core#2131 (DES row 3, the residual W4): the run's pull request merged, then another pull
/// request bumped giphy's config. A kept base would put that bump into `WICKED_RUN_BASE..HEAD`,
/// where install-plan reads giphy's as the one config the run changed. Main's tip is not a tree
/// the engine delivered, so the base moves onto it (the core#2131 shape, disclosed).
#[cfg(unix)]
#[test]
fn a_follow_up_after_a_merge_beside_another_pull_request_moves_the_base_2131() {
    a_follow_up_after_moves_the_base(
        "deliver-2131-gb",
        fast_forward_merge_then_a_giphy_bump,
        false,
    );
}

/// 2E deletes `run_forcing_install` (the no-base deliver floor); this pins that nothing in the
/// engine calls — or defines — it again. Text scan of `src/`, like `spawn_audit`.
#[test]
fn run_forcing_install_has_no_caller_and_no_definition() {
    prove_boundary();
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("read src") {
            let p = entry.expect("entry").path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|e| e == "rs") {
                out.push(p);
            }
        }
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&src, &mut files);
    assert!(
        files.len() > 20,
        "the walk found the engine sources: {}",
        files.len()
    );
    let hits: Vec<String> = files
        .iter()
        .filter(|f| {
            std::fs::read_to_string(f)
                .map(|t| t.contains("run_forcing_install"))
                .unwrap_or(false)
        })
        .map(|f| f.display().to_string())
        .collect();
    assert!(
        hits.is_empty(),
        "run_forcing_install must stay deleted — the deliver floor is run_floor with a real \
         FloorContext (DES-L2 2E): {hits:?}"
    );
}
