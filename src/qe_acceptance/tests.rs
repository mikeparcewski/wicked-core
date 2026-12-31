use super::*;
use crate::assurance::{QeOverride, RunAssurance};
use crate::domain::{HumanConfirm, SessionStatus};
use crate::scope::EntityMode;
use crate::workflow::PhaseRole;
use wicked_apps_core::spawn::HardenedCommand;

fn session(assurance: RunAssurance) -> AgentSession {
    AgentSession {
        tests_only_run: false,
        intent_amendments: Vec::new(),
        id: "s".into(),
        workflow_id: "wf-s".into(),
        problem: "p".into(),
        entity_mode: EntityMode::Shared,
        collection_scope: None,
        clis: vec![],
        status: SessionStatus::Executing,
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        unit_ix: 0,
        attempt: 0,
        workdir: None,
        repo_ref: None,
        extra_write_roots: Vec::new(),
        extra_read_roots: Vec::new(),
        optional_read_roots: Vec::new(),
        project_graph: None,
        project_id: None,
        archived_at: None,
        archive_note: None,
        verified_tree: None,
        run_branch: None,
        base_commit: None,
        finished_at: None,
        seat_failures: Vec::new(),
        benched_seats: Vec::new(),
        team: None,
        team_plan: None,
        exclude_seats: Vec::new(),
        evidence_root: None,
        scope: None,
        assurance,
        power: None,
        run_context: None,
        revision_of: None,
        delivered_trees: Vec::new(),
    }
}

fn requiring() -> RunAssurance {
    let declared = vec![
        a::DISTINCT_EVALUATOR.to_string(),
        a::JUDGE.to_string(),
        a::QE_ACCEPTANCE.to_string(),
    ];
    RunAssurance::new(Some(&declared), false)
}

fn qe_unit(ord: u32) -> WorkUnit {
    let mut u = WorkUnit::pending(format!("s:test{ord}"), "s", ord, "verify");
    u.repo_checks_floor = true;
    u.role = PhaseRole::Evaluator;
    u
}

fn creator(ord: u32) -> WorkUnit {
    let mut u = WorkUnit::pending(format!("s:build{ord}"), "s", ord, "build");
    u.role = PhaseRole::Creator;
    u.executes_code = true;
    u
}

fn waived_at(ord: u32) -> QeAcceptance {
    QeAcceptance {
        status: a::QE_WAIVED.into(),
        basis: a::QE_BASIS_DIFF.into(),
        score: Some(20),
        threshold: 20,
        reason: "waived: impact score 20".into(),
        reasons: vec!["reach 20: 1 changed symbol(s)".into()],
        ord: Some(ord),
        tree: Some("t1".into()),
    }
}

#[test]
fn a_run_that_does_not_require_qe_acceptance_is_never_decided() {
    let s = session(RunAssurance::default());
    assert!(matches!(
        on_dispatch(&s, &qe_unit(3), None, None, None),
        Dispatched::Unchanged
    ));
}

#[test]
fn an_operator_decision_is_never_rescored_or_revoked() {
    for over in [QeOverride::Skip("hotfix".into()), QeOverride::Force] {
        let mut s = session(requiring().with_qe_override(&over).unwrap());
        s.base_commit = Some("b".into());
        for u in [qe_unit(3), creator(2)] {
            assert!(
                matches!(on_dispatch(&s, &u, None, None, None), Dispatched::Unchanged),
                "{over:?}"
            );
        }
    }
}

#[test]
fn the_qe_unit_with_no_repo_diff_is_required_with_the_reason() {
    let s = session(requiring());
    let Dispatched::Decided(d) = on_dispatch(&s, &qe_unit(3), None, None, None) else {
        panic!("decided");
    };
    assert_eq!((d.status.as_str(), d.basis.as_str()), ("required", "diff"));
    assert_eq!(d.ord, Some(3));
    assert!(d.reason.contains("no repository diff to score"), "{d:?}");
    // The same dispatch again changes nothing.
    let mut s2 = s.clone();
    s2.assurance.qe = Some(d);
    assert!(matches!(
        on_dispatch(&s2, &qe_unit(3), None, None, None),
        Dispatched::Unchanged
    ));
}

/// (core#1390) The dispatch probe scores the QE unit off the actor: a score computed ahead on the
/// dispatch's inputs is the one the dispatch would compute, and the dispatch decides on it.
#[test]
fn a_score_computed_ahead_is_the_dispatchs_own_and_is_the_one_used() {
    let s = session(requiring());
    let ahead = score_ahead(&s, 3, None, None, None);
    let Dispatched::Decided(own) = on_dispatch(&s, &qe_unit(3), None, None, None) else {
        panic!("decided");
    };
    assert_eq!(ahead, own, "same inputs, same score");
    let mut marked = ahead.clone();
    marked.reason = "scored ahead".into();
    let Dispatched::Decided(used) =
        on_dispatch_with(&s, &qe_unit(3), None, None, None, Some(marked.clone()))
    else {
        panic!("decided");
    };
    assert_eq!(
        used, marked,
        "the dispatch decides on the score it is handed"
    );
    // An operator decision is still never rescored, whatever score is handed in.
    let fixed = session(requiring().with_qe_override(&QeOverride::Force).unwrap());
    assert!(matches!(
        on_dispatch_with(&fixed, &qe_unit(3), None, None, None, Some(marked)),
        Dispatched::Unchanged
    ));
}

#[test]
fn a_creator_after_a_waiver_revokes_it() {
    let mut s = session(requiring());
    s.assurance.qe = Some(waived_at(4));
    let Dispatched::Decided(d) = on_dispatch(&s, &creator(5), None, None, None) else {
        panic!("revoked");
    };
    assert_eq!(d.status, "required");
    assert!(
        d.reason
            .contains("creator unit 5 runs after the waiver at unit 4"),
        "{d:?}"
    );
    // A non-creator after the waiver (a review, the deliver tool) leaves it standing.
    let mut review = WorkUnit::pending("s:review", "s", 5, "review");
    review.role = PhaseRole::Evaluator;
    assert!(matches!(
        on_dispatch(&s, &review, None, None, None),
        Dispatched::Unchanged
    ));
}

/// A real repository: the diff is the base commit against the QE unit's starting tree, and a
/// file with one commit of history is low history.
#[test]
fn the_run_diff_and_history_come_from_the_repository() {
    let dir = std::env::temp_dir().join(format!("wicked-qe-diff-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .hardened()
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["init", "-q"]);
    std::fs::write(dir.join("src/a.rs"), "fn a() {\n    1\n}\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    std::fs::write(dir.join("src/a.rs"), "fn a() {\n    2\n}\n").unwrap();
    std::fs::write(dir.join("src/b.rs"), "pub fn b() {}\n").unwrap();
    git(&["add", "-A"]);
    let tree = git(&["write-tree"]);
    let git_dir = dir.join(".git");
    let diff = run_diff(&dir, &git_dir, &base, &tree).unwrap();
    let mut signals = rs::signals_from_diff(&diff);
    assert_eq!(signals.code_files, 2, "{diff}");
    assert_eq!(
        signals.new_public_symbols,
        BTreeSet::from(["b".to_string()]),
        "{diff}"
    );
    with_history(&mut signals, &dir, &git_dir, &base);
    assert_eq!(
        signals.low_history, 1,
        "src/a.rs has one commit; src/b.rs is new"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_decision_words_name_the_score_and_the_line() {
    let a_ = rs::Assessment {
        deterministic: 20,
        score: 20,
        reasons: vec!["reach 20: 1 changed symbol(s), 0 dependent(s) within 3 hops".into()],
        model: None,
        signals: Some(rs::ImpactSignals {
            changed_symbols: 1,
            products: 1,
            ..Default::default()
        }),
        plan: rs::plan_for(20),
    };
    let d = from_assessment(&a_, 4, "t1");
    assert_eq!(
        (d.status.as_str(), d.score, d.threshold),
        ("waived", Some(20), 20)
    );
    assert!(
        d.reason
            .starts_with("waived: impact score 20 at or below the waiver line 20"),
        "{d:?}"
    );
    let a_ = rs::Assessment {
        score: 30,
        deterministic: 30,
        signals: Some(rs::ImpactSignals {
            changed_symbols: 1,
            products: 1,
            unindexed: 1,
            ..Default::default()
        }),
        ..a_
    };
    let d = from_assessment(&a_, 4, "t1");
    assert_eq!(d.status, "required");
    assert!(
        d.reason
            .starts_with("required: impact score 30 above the waiver line 20"),
        "{d:?}"
    );
}

/// wicked-crew#951: the run's QE ledger is `<evidence root>/.wicked-qe` — outside every worktree —
/// and a run without an evidence root (or a blank one) has none; only a unit carrying the root is
/// handed `WICKED_QE_LEDGER_DIR`.
#[test]
fn the_run_qe_ledger_root_is_the_evidence_roots_ledger_and_rides_only_its_unit() {
    let mut s = session(requiring());
    assert_eq!(ledger_root(&s), None, "no evidence root, no QE ledger root");
    s.evidence_root = Some("  ".into());
    assert_eq!(ledger_root(&s), None, "a blank evidence root is none");
    s.evidence_root = Some("/home/u/.wicked/walkthroughs/run-1".into());
    assert_eq!(
        ledger_root(&s),
        Some(Path::new("/home/u/.wicked/walkthroughs/run-1").join(".wicked-qe"))
    );
    let mut u = qe_unit(4);
    assert!(ledger_env(&u).is_empty(), "no root, no variable");
    u.qe_ledger_root = Some("/e/.wicked-qe".into());
    assert_eq!(
        ledger_env(&u),
        vec![
            (
                "WICKED_QE_LEDGER_DIR".to_string(),
                "/e/.wicked-qe".to_string()
            ),
            ("WICKED_QE_ACCEPTANCE_CASES".to_string(), "0".to_string())
        ]
    );
}

/// core#1009: on the container floor the QE unit is also handed the seat image's own wicked-ledger
/// (the daemon's inherited `WICKED_LEDGER_PKG_DIR` never reaches a seat); on the host floor, and
/// for any unit without a QE ledger root, nothing is added. Red on 0.14.0: the container seat's QE
/// unit saw no `WICKED_LEDGER_PKG_DIR` and every app-change run failed QE registration.
#[test]
fn a_container_seats_qe_unit_is_handed_the_images_wicked_ledger() {
    let mut u = qe_unit(4);
    assert!(seat_ledger_env(&u, true).is_empty(), "no root, no variable");
    u.qe_ledger_root = Some("/e/.wicked-qe".into());
    assert_eq!(
        seat_ledger_env(&u, false),
        ledger_env(&u),
        "host floor: unchanged"
    );
    let env = seat_ledger_env(&u, true);
    assert!(env.contains(&(
        "WICKED_QE_LEDGER_DIR".to_string(),
        "/e/.wicked-qe".to_string()
    )));
    assert!(env.contains(&(
        "WICKED_LEDGER_PKG_DIR".to_string(),
        "/opt/wicked-ledger/node_modules/wicked-ledger".to_string()
    )));
    assert_eq!(
        LEDGER_PKG_ENV, "WICKED_LEDGER_PKG_DIR",
        "garden's resolver's variable"
    );
}

/// codex r1 on core#878: the minted QE ledger root is vouched for before it widens a boundary — a
/// plain directory directly under the evidence root is minted; a planted link in its place is
/// refused (it would admit writes wherever it points).
#[cfg(unix)]
#[test]
fn the_qe_ledger_root_is_minted_plain_and_a_planted_link_is_refused() {
    let base = std::env::temp_dir().join(format!("wicked-qe-mint-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let evidence = base.join("evidence");
    let elsewhere = base.join("elsewhere");
    std::fs::create_dir_all(&evidence).unwrap();
    std::fs::create_dir_all(&elsewhere).unwrap();
    let mut s = session(requiring());
    assert!(
        mint_ledger_root(&s).is_none(),
        "no evidence root, nothing minted"
    );
    s.evidence_root = Some(evidence.to_string_lossy().into_owned());
    let minted = mint_ledger_root(&s)
        .expect("an evidence root")
        .expect("minted");
    assert_eq!(minted, evidence.join(".wicked-qe"));
    assert!(minted.is_dir());
    std::fs::remove_dir(&minted).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &minted).unwrap();
    let refused = mint_ledger_root(&s).expect("an evidence root");
    assert!(
        refused
            .as_ref()
            .is_err_and(|why| why.contains("not a plain directory")),
        "{refused:?}"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn the_prompt_directive_says_run_or_do_not_run() {
    let mut q = waived_at(4);
    assert!(directive(&q, "wicked-garden:qe").contains("do not run the acceptance pipeline"));
    q.status = a::QE_REQUIRED.into();
    let line = directive(&q, "wicked-garden:qe");
    assert!(
        line.contains("use the wicked-garden:qe skill (a skill, not a shell command)")
            && line.contains("accept")
            && line.contains("WICKED_RUN_ID"),
        "{line}"
    );
    // (wicked-crew#951) …and names the ledger root it is handed, outside the worktree.
    assert!(
        line.contains("$WICKED_QE_LEDGER_DIR") && line.contains("outside the worktree"),
        "{line}"
    );
    q.status = a::QE_SKIPPED.into();
    assert!(directive(&q, "x").contains("skipped by the operator"));
}

/// A temp repository with `src/a.rs` committed `commits` times (`fn a` on lines 1-3), the run base
/// at its head, and a graph indexed AT the base holding `fn a`.
struct Repo {
    dir: std::path::PathBuf,
    base: String,
}

impl Repo {
    fn new(name: &str, commits: u32) -> Self {
        let dir = std::env::temp_dir().join(format!("wicked-qe-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let mut r = Self {
            dir,
            base: String::new(),
        };
        r.git(&["init", "-q"]);
        for i in 0..commits {
            std::fs::write(r.dir.join("src/a.rs"), format!("fn a() {{\n    {i}\n}}\n")).unwrap();
            r.git(&["add", "-A"]);
            r.git(&["commit", "-q", "-m", &format!("c{i}")]);
        }
        r.base = r.git(&["rev-parse", "HEAD"]);
        r
    }
    fn git(&self, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .hardened()
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(&self.dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }
    /// Write the change, stage it, and return the tree the QE unit would start on.
    fn change(&self, files: &[(&str, &str)]) -> String {
        for (p, text) in files {
            let path = self.dir.join(p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        self.git(&["add", "-A"]);
        self.git(&["write-tree"])
    }
    fn graph(&self) -> wicked_apps_core::SqliteStore {
        use wicked_apps_core::{
            Descriptor, GraphWrite, Language, Location, Node, NodeKind, Span, Symbol,
        };
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let node = Node::new(
            Symbol::global("test", None, vec![Descriptor::method("a", None)]).id(),
            NodeKind::Function,
            "a",
            Language::new("rust"),
            Location::new(
                "src/a.rs",
                Span {
                    start_byte: 0,
                    end_byte: 0,
                    start_line: 1,
                    start_col: 0,
                    end_line: 3,
                    end_col: 0,
                },
            ),
        );
        store.begin_batch().unwrap();
        store.upsert_nodes(&[node]).unwrap();
        store.commit_batch().unwrap();
        store
            .set_repo_info(&wicked_estate_core::RepoInfo {
                commit: Some(self.base.clone()),
                ..Default::default()
            })
            .unwrap();
        store
    }
    fn decide(&self, tree: &str) -> QeAcceptance {
        let mut s = session(requiring());
        s.base_commit = Some(self.base.clone());
        let store = self.graph();
        let git_dir = self.dir.join(".git");
        decide_with(
            &s,
            4,
            Some(&self.dir),
            Some((tree, &git_dir)),
            |signals, _, base| {
                rs::assess(
                    signals,
                    Graph::Ready {
                        store: &store,
                        base_commit: base,
                    },
                    None,
                )
            },
        )
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// THE low-score proof: a one-line edit inside a leaf function with history, on a graph indexed at
/// the base, is waived — and the decision names the score and the line.
#[test]
fn a_one_line_leaf_edit_with_history_is_waived_with_its_reason() {
    let repo = Repo::new("waive", 3);
    let tree = repo.change(&[("src/a.rs", "fn a() {\n    42\n}\n")]);
    let d = repo.decide(&tree);
    assert_eq!((d.status.as_str(), d.score), ("waived", Some(20)), "{d:?}");
    assert!(
        d.reason
            .starts_with("waived: impact score 20 at or below the waiver line 20"),
        "{d:?}"
    );
    assert_eq!(d.tree.as_deref(), Some(tree.as_str()));
}

/// The same edit on a file with one commit of history is novelty, so required.
#[test]
fn the_same_edit_on_a_first_touch_file_is_required() {
    let repo = Repo::new("history", 1);
    let tree = repo.change(&[("src/a.rs", "fn a() {\n    42\n}\n")]);
    let d = repo.decide(&tree);
    assert_eq!(d.status, "required", "{d:?}");
    assert!(
        d.reason.contains("touched path(s) with under 3 commits"),
        "{d:?}"
    );
}

/// A brand-new file that adds a dependency, with nothing depending on it: required.
#[test]
fn a_new_file_with_a_new_dependency_is_required_end_to_end() {
    let repo = Repo::new("newdep", 3);
    let tree = repo.change(&[
        ("src/b.rs", "fn b() {}\n"),
        (
            "Cargo.toml",
            "[package]\nname = \"x\"\n\n[dependencies]\nserde_json = \"1\"\n",
        ),
    ]);
    let d = repo.decide(&tree);
    assert_eq!(d.status, "required", "{d:?}");
    assert!(
        d.reason.contains("new dependency") && d.reason.contains("new or unindexed file"),
        "{d:?}"
    );
}

/// codex r1: every unit that may change the scored tree revokes a waiver — a `produce` creator
/// (no `executes_code`), a creator Tool step, a neutral `executes_code` unit — but not the deliver
/// step.
#[test]
fn any_tree_changing_unit_after_a_waiver_revokes_it() {
    let mut s = session(requiring());
    s.assurance.qe = Some(waived_at(4));
    let mut produce = WorkUnit::pending("s:produce", "s", 5, "produce");
    produce.role = PhaseRole::Creator;
    let mut tool = WorkUnit::pending("s:run", "s", 5, "run");
    tool.role = PhaseRole::Creator;
    tool.tool_cmd = Some(vec!["make".into()]);
    let mut cutover = WorkUnit::pending("s:cutover", "s", 5, "cutover");
    cutover.executes_code = true;
    for u in [produce, tool, cutover] {
        assert!(
            matches!(
                on_dispatch(&s, &u, None, None, None),
                Dispatched::Decided(ref d) if d.status == "required"
            ),
            "{}",
            u.id
        );
    }
    let mut deliver = WorkUnit::pending("s:deliver", "s", 6, "deliver");
    deliver.role = PhaseRole::Creator;
    deliver.tool_cmd = Some(vec!["deliver".into()]);
    assert!(matches!(
        on_dispatch(&s, &deliver, None, None, None),
        Dispatched::Unchanged
    ));
}

/// codex r1: a QE dispatch that carries a floor fix (a seat changes the tree after the score) is
/// required whatever the diff scores.
#[test]
fn a_qe_dispatch_carrying_a_floor_fix_is_required() {
    let repo = Repo::new("floorfix", 3);
    let tree = repo.change(&[("src/a.rs", "fn a() {\n    42\n}\n")]);
    assert_eq!(
        repo.decide(&tree).status,
        "waived",
        "the tree alone would be waived"
    );
    let mut s = session(requiring());
    s.base_commit = Some(repo.base.clone());
    let mut u = qe_unit(4);
    u.repo_checks = Some(
        serde_json::from_value(serde_json::json!({
            "detected": [], "checks": [], "skipped": [], "passed": false,
            "requested_rerun": {"mode": "floor_fix", "output": "", "fix": {"note": "fix the test", "seat": "codex"}}
        }))
        .expect("a repo-checks report with a requested fix"),
    );
    let git_dir = repo.dir.join(".git");
    let Dispatched::Decided(d) =
        on_dispatch(&s, &u, Some(&repo.dir), None, Some((&tree, &git_dir)))
    else {
        panic!("decided");
    };
    assert_eq!(d.status, "required");
    assert!(d.reason.contains("floor fix"), "{d:?}");
}

/// codex r3: what a hunk's context window cannot see, the whole files can — a member added far
/// below its group's opener, and an import group made public, are new public symbols.
#[test]
fn whole_files_see_what_the_hunk_window_cannot() {
    let mut repo = Repo::new("surface", 3);
    let mut base_lib = String::from("pub use inner::{\n    A,\n");
    for i in 0..10 {
        base_lib.push_str(&format!("    M{i},\n"));
    }
    base_lib.push_str("};\nuse other::{\n    X,\n};\n");
    std::fs::write(repo.dir.join("src/lib.rs"), &base_lib).unwrap();
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "lib"]);
    repo.base = repo.git(&["rev-parse", "HEAD"]);
    // A member appended far below the opener, and the private group made public.
    let head_lib = base_lib
        .replace("    M9,\n};", "    M9,\n    Z,\n};")
        .replace("use other::{", "pub use other::{");
    let tree = repo.change(&[("src/lib.rs", &head_lib)]);
    let git_dir = repo.dir.join(".git");
    let diff = run_diff(&repo.dir, &git_dir, &repo.base, &tree).unwrap();
    let mut signals = rs::signals_from_diff(&diff);
    with_whole_files(&mut signals, &repo.dir, &git_dir, &repo.base, &tree);
    assert!(
        signals.new_public_symbols.contains("use inner::Z")
            && signals.new_public_symbols.contains("use other::X"),
        "{:?}",
        signals.new_public_symbols
    );
}

/// (rig run 1d372696: the codex QE agent spent 6.4 min re-running a file the floor had passed) The
/// QE unit is told what the run's own floor proved on the exact tree it starts on, and to run only
/// what its scenario needs beyond that. Another tree, a later unit, or no floor says nothing.
#[test]
fn the_qe_directive_carries_the_floors_evidence_on_its_own_tree() {
    let mut build = qe_unit(2);
    build.repo_checks = Some(
        serde_json::from_value(serde_json::json!({
            "detected": [], "skipped": [], "passed": true, "sandbox_level": "sandboxed",
            "tree": "1c55725e574acc24d5",
            "checks": [
                {"name": "install", "argv": ["npm", "ci"], "source": "t", "exit_code": 0,
                 "timed_out": false, "duration_ms": 1, "stdout_tail": "", "stderr_tail": ""},
                {"name": "test_targeted", "argv": ["node", "x"], "source": "t", "exit_code": 0,
                 "timed_out": false, "duration_ms": 1, "stdout_tail": "", "stderr_tail": ""}
            ],
        }))
        .unwrap(),
    );
    let later = WorkUnit {
        ord: 5,
        ..build.clone()
    };
    let units = vec![build.clone(), later];
    let note = floor_note(&units, 4, "1c55725e574acc24d5").expect("a floor on this tree");
    assert!(
        note.contains("install passed, test_targeted passed")
            && note.contains("unit 2")
            && note.contains("1c55725e57")
            && note.contains("Do not rerun those"),
        "{note}"
    );
    assert!(
        note.len() < 400,
        "short: it rides the unit prompt ({})",
        note.len()
    );
    assert_eq!(floor_note(&units, 4, "another-tree"), None);
    assert_eq!(
        floor_note(&units, 2, "1c55725e574acc24d5"),
        None,
        "only earlier units"
    );
    let mut qe = qe_unit(4);
    qe.qe_floor_note = Some(note.clone());
    let mut q = waived_at(4);
    q.status = a::QE_REQUIRED.into();
    qe.qe_acceptance = Some(q.clone());
    assert!(unit_directive(&qe, "wicked-garden:qe").ends_with(&note));
    q.status = a::QE_WAIVED.into();
    qe.qe_acceptance = Some(q);
    assert!(!unit_directive(&qe, "wicked-garden:qe").contains(&note));
}

/// (F23, xreview) A redo of the QE check keeps the decision it redoes: the redone dispatch of a
/// required QE step is not re-scored on that tree (a re-score could waive it with no reviewer
/// PASS); on another tree, or with no redo, the dispatch scores as before.
#[test]
fn a_redo_dispatch_keeps_qe_required_on_its_tree() {
    let mut s = session(requiring());
    s.assurance.qe = Some(QeAcceptance {
        status: a::QE_REQUIRED.into(),
        basis: a::QE_BASIS_DIFF.into(),
        score: Some(60),
        threshold: 20,
        reason: "required: score 60".into(),
        reasons: Vec::new(),
        ord: Some(3),
        tree: Some("t1".into()),
    });
    let git = std::path::Path::new("/nonexistent/.git");
    let mut u = qe_unit(3);
    // No redo: the dispatch re-scores (here, to "no repository diff").
    assert!(matches!(
        on_dispatch(&s, &u, None, None, Some(("t1", git))),
        Dispatched::Decided(_)
    ));
    u.qe_redos.push(crate::domain::QeRedo {
        tree: Some("t1".into()),
        from_attempt: 1,
        outcome: "inconclusive".into(),
        qe_run_id: None,
        seats: vec!["codex".into()],
        reason: "no sandbox tool".into(),
        by: "mike".into(),
        at: 1,
        cases: None,
    });
    assert!(matches!(
        on_dispatch(&s, &u, None, None, Some(("t1", git))),
        Dispatched::Unchanged
    ));
    // Another tree is new work: it scores again.
    assert!(matches!(
        on_dispatch(&s, &u, None, None, Some(("t2", git))),
        Dispatched::Decided(_)
    ));
}

/// (core#2109, garden#1684) The engine capability marker `WICKED_QE_ACCEPTANCE_CASES=1` rides the
/// QE executor attempt beside its ledger root ONLY when that attempt's acceptance pass will run:
/// the attempt runs the engine's reviewer (so `review::run` reaches the pass), its tree is pinned
/// with a git dir (the pass's checkout), and the host is unix with a floor runner that is not the
/// host sandbox and a configured cluster. Never on the reviewer turn, on Windows, on the host
/// floor, or with no cluster: garden then declares no cases and QE runs as on main.
#[test]
fn the_acceptance_cases_marker_rides_only_an_attempt_whose_pass_runs_2109() {
    use crate::checks_container::Mode;
    let marker = ("WICKED_QE_ACCEPTANCE_CASES".to_string(), "1".to_string());
    let off = ("WICKED_QE_ACCEPTANCE_CASES".to_string(), "0".to_string());
    assert_eq!(
        ACCEPTANCE_CASES_ENV, "WICKED_QE_ACCEPTANCE_CASES",
        "garden#1684's variable"
    );

    // The host half.
    let cluster = |up: bool| move || up;
    assert!(
        acceptance_host_on(true, Ok(Mode::Auto), cluster(true)),
        "unix, auto"
    );
    assert!(
        acceptance_host_on(true, Ok(Mode::Container), cluster(true)),
        "unix, container"
    );
    assert!(
        !acceptance_host_on(true, Ok(Mode::Sandbox), cluster(true)),
        "explicit sandbox"
    );
    assert!(
        !acceptance_host_on(false, Ok(Mode::Auto), cluster(true)),
        "Windows"
    );
    assert!(
        !acceptance_host_on(false, Ok(Mode::Container), cluster(true)),
        "Windows"
    );
    assert!(
        !acceptance_host_on(true, Ok(Mode::Auto), cluster(false)),
        "no cluster"
    );
    assert!(
        !acceptance_host_on(true, Ok(Mode::Container), cluster(false)),
        "no cluster"
    );
    assert!(
        !acceptance_host_on(true, Err("WICKED_FLOOR_RUNNER=x".into()), cluster(true)),
        "an unreadable runner"
    );
    assert!(
        !acceptance_host_on(true, Ok(Mode::Sandbox), || panic!(
            "the cluster is not read"
        )),
        "the host floor reads no cluster"
    );

    // The unit half: the QE executor attempt, required, on a pinned tree with its git dir.
    let mut u = qe_unit(4);
    u.qe_ledger_root = Some("/e/.wicked-qe".into());
    let mut d = waived_at(4);
    d.status = a::QE_REQUIRED.into();
    u.qe_acceptance = Some(d);
    u.qe_reviewer_seats = vec![crate::domain::QeReviewerSeat {
        seat: "claude".into(),
        basis: "distinct".into(),
        same_cli: false,
        invocation: None,
    }];
    u.worktree_baseline = Some(crate::worktree_guard::WorktreeSnapshot {
        head: "h".into(),
        head_ref: None,
        tree: "t1".into(),
        taken_at_ms: 0,
        git_dir: Some("/r/.git".into()),
    });
    let env = ledger_env_on(&u, || true);
    assert_eq!(
        env,
        vec![
            (LEDGER_DIR_ENV.to_string(), "/e/.wicked-qe".to_string()),
            marker.clone()
        ],
        "beside the ledger root"
    );
    assert!(
        ledger_env_on(&u, || false).contains(&off),
        "the pass does not run here"
    );
    // This crate's unit tests run the host floor (`checks_container::mode` is its test seam,
    // whatever the environment says): the real path stamps `0`.
    assert!(ledger_env(&u).contains(&off), "{:?}", ledger_env(&u));
    // No reviewer seat: `review::run` returns before the pass.
    let mut seatless = u.clone();
    seatless.qe_reviewer_seats.clear();
    assert!(
        ledger_env_on(&seatless, || true).contains(&off),
        "no reviewer seat"
    );
    // The reviewer turn never gets it, whatever the host.
    let mut r = u.clone();
    r.qe_review_session = Some("n-1".into());
    assert!(
        ledger_env_on(&r, || true).contains(&off),
        "the reviewer turn"
    );
    // An attempt that runs no reviewer runs no pass.
    let mut waived = u.clone();
    waived.qe_acceptance = Some(waived_at(4));
    assert!(
        ledger_env_on(&waived, || true).contains(&off),
        "a waived QE"
    );
    // No pinned git dir: the pass has no tree to check out.
    let mut loose = u.clone();
    loose.worktree_baseline.as_mut().unwrap().git_dir = None;
    assert!(ledger_env_on(&loose, || true).contains(&off), "no git dir");
    loose.worktree_baseline = None;
    assert!(ledger_env_on(&loose, || true).contains(&off), "no baseline");
    // An off marker is stamped, never left out: a value the daemon inherited is overwritten.
    assert_eq!(
        ledger_env_on(&u, || false)
            .iter()
            .filter(|(k, _)| k == ACCEPTANCE_CASES_ENV)
            .count(),
        1
    );
    // No ledger root: nothing at all.
    let mut bare = u.clone();
    bare.qe_ledger_root = None;
    assert!(ledger_env_on(&bare, || true).is_empty());
}
