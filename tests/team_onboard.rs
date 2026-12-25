//! core#2173 (PR 5a, T9): onboarding a repo on a team daemon indexes it into its own schema on the
//! team store, through the real engine (`Core::launch_run` of the built-in `onboarding` preset)
//! and a real `wicked-estate` built with `postgres`. Nothing is written under the repo-graph root.
//!
//! Live only: it needs `TEST_POSTGRES_URL` (a database the test may create schemas in) and
//! `TEST_ESTATE_PG_BIN` (a `wicked-estate` built with its `postgres` feature); without both it
//! skips. Its own binary: team mode is process-wide.

#![cfg(all(unix, feature = "postgres"))]

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use wicked_core::{
    CheckoutIndex, Core, CoreEvent, EntityMode, HumanConfirm, LaunchSpec, RepoSpec, StepInput,
    StepOutput, StepRunner,
};
use wicked_council::types::{Dispatcher, Vote};
use wicked_council::{AgenticCli, CouncilTask};

fn fixture_root() -> PathBuf {
    std::env::temp_dir().join(format!("wicked-core-team-onboard-{}", std::process::id()))
}

/// Pre-main (one thread, so no test thread races the env writes): the hermetic emit spool; and,
/// when the live inputs are given, the real estate binary first on `PATH` (the onboarding Tool
/// steps run `wicked-estate` by name) and as `WICKED_ESTATE_BIN`, team mode on the test database,
/// a scratch `WICKED_HOME` and a repo-graph root under the fixture.
///
/// SAFETY (`ctor(unsafe)`): runs before `main` on one thread and only touches the filesystem and
/// process env vars via the std API.
#[ctor::ctor(unsafe)]
fn arm() {
    wicked_apps_core::emit::hermetic_test_spool();
    let (Ok(url), Ok(estate)) = (
        std::env::var("TEST_POSTGRES_URL"),
        std::env::var("TEST_ESTATE_PG_BIN"),
    ) else {
        return;
    };
    let root = fixture_root();
    let _ = std::fs::remove_dir_all(&root);
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).expect("fixture bin dir");
    std::fs::create_dir_all(root.join("repo-graphs")).expect("fixture repo-graph root");
    std::fs::create_dir_all(root.join("home")).expect("fixture WICKED_HOME");
    // The estate the onboarding Tool steps run by name: a wrapper that marks when a step starts,
    // waits a moment, runs the real estate and marks when it ended (the lock check below).
    let marks = root.join("marks");
    std::fs::create_dir_all(&marks).expect("fixture marks dir");
    std::fs::write(
        bin.join("wicked-estate"),
        format!(
            "#!/bin/sh\ntouch '{m}/started'\nsleep 3\n'{e}' \"$@\"\nrc=$?\ntouch '{m}/ended'\nexit $rc\n",
            m = marks.display(),
            e = estate
        ),
    )
    .expect("write the estate wrapper");
    std::fs::set_permissions(
        bin.join("wicked-estate"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .expect("make the estate wrapper executable");
    let mut paths = vec![bin];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::set_var("PATH", std::env::join_paths(paths).expect("PATH joins"));
    std::env::set_var("WICKED_ESTATE_BIN", &estate);
    std::env::set_var("WICKED_ESTATE_REPO_GRAPH_ROOT", root.join("repo-graphs"));
    std::env::set_var("WICKED_HOME", root.join("home"));
    std::env::set_var("WICKED_STORE_URL", url);
}

/// A tool-only plan convenes no council and runs no worker turn.
struct NoVotes;
impl Dispatcher for NoVotes {
    fn dispatch(&self, _: &AgenticCli, _: &CouncilTask) -> Option<Vote> {
        panic!("a tool-only plan convenes no council")
    }
}
struct NoTurns;
impl StepRunner for NoTurns {
    fn run_unit(&self, _: &StepInput) -> StepOutput {
        panic!("a tool unit runs no worker turn")
    }
}

fn make_git_repo() -> PathBuf {
    let repo = fixture_root().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@t"]);
    git(&["config", "user.name", "t"]);
    git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(
        repo.join("src/lib.rs"),
        "pub fn greet() -> &'static str { helper() }\nfn helper() -> &'static str { \"hi\" }\n",
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "init"]);
    repo
}

fn launch(session_id: &str, repo_ref: String) -> LaunchSpec {
    LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: format!("Onboard repository: {session_id}"),
        clis: Vec::new(),
        entity_mode: EntityMode::Shared,
        session_id: session_id.into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: Some(repo_ref),
        workflow: Some("onboarding".into()),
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

/// Events until the session ends (or a generous deadline: a real index runs).
fn until_terminal(events: &std::sync::mpsc::Receiver<CoreEvent>, sid: &str) -> Vec<CoreEvent> {
    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(300);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match events.recv_timeout(left.min(Duration::from_millis(500))) {
            Ok(ev) => {
                let end = matches!(&ev, CoreEvent::SessionCompleted { session } if session == sid)
                    || matches!(&ev, CoreEvent::SessionFailed { session, .. } if session == sid)
                    || matches!(&ev, CoreEvent::RunCancelled { session, .. } if session == sid)
                    || matches!(&ev, CoreEvent::AwaitingHuman { session, .. } if session == sid);
                seen.push(ev);
                if end {
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    seen
}

#[test]
fn onboarding_a_team_repo_indexes_it_into_its_own_schema() {
    if std::env::var_os("TEST_POSTGRES_URL").is_none()
        || std::env::var_os("TEST_ESTATE_PG_BIN").is_none()
    {
        eprintln!("skipping: TEST_POSTGRES_URL and TEST_ESTATE_PG_BIN are not both set");
        return;
    }
    let team = wicked_apps_core::TeamStore::from_env()
        .unwrap()
        .expect("team mode");
    let password = team
        .password()
        .expect("the test URL has a password")
        .to_string();
    let repo = make_git_repo();
    let store_dir = fixture_root().join("daemon");
    std::fs::create_dir_all(&store_dir).unwrap();
    let db = store_dir.join("estate.db").to_string_lossy().into_owned();
    let core = Core::spawn_with_engine(db.clone(), Arc::new(NoVotes), Arc::new(NoTurns));
    let events = core.subscribe();
    let key = format!("example.com/test/core-t9-{}", std::process::id());
    let entry = core
        .register_repo(RepoSpec {
            name: "t9".into(),
            root_path: repo.to_string_lossy().into_owned(),
            registered_at: 0,
            git_url: Some(format!("https://{key}.git")),
            repo_key: Some(key.clone()),
        })
        .expect("register the repo");
    assert_eq!(entry.code_graph_db, team.graph_spec(&key).unwrap());
    assert!(!entry.code_graph_db.contains(&format!(":{password}@")));

    // Not indexed yet: the engine sees no graph for the repo.
    assert_eq!(
        wicked_core::index_repo_checkout(&db, &entry.id).unwrap(),
        CheckoutIndex::NoGraph
    );

    core.launch_run(launch("t9", entry.id.clone()))
        .expect("onboarding launches");
    // Coord ruling 2: the onboarding index (a Tool step bound to the graph) runs under the graph's
    // lock. Asked for once the step started, the lock is granted only after the step ended.
    let marks = fixture_root().join("marks");
    let started = Instant::now();
    while !marks.join("started").exists() && started.elapsed() < Duration::from_secs(120) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        marks.join("started").exists(),
        "no onboarding Tool step started"
    );
    let held = wicked_apps_core::lock_team_graph(&entry.code_graph_db)
        .expect("lock")
        .expect("a team graph");
    let ended_first = marks.join("ended").exists();
    drop(held);
    assert!(
        ended_first,
        "the lock was granted while the onboarding index ran"
    );
    let seen = until_terminal(&events, "t9");
    assert!(
        seen.iter()
            .any(|e| matches!(e, CoreEvent::SessionCompleted { session } if session == "t9")),
        "onboarding did not complete: {seen:?}"
    );

    // T8: the Tool steps were bound to the credential-free spec; no event carries the password.
    let bound: Vec<&Vec<String>> = seen
        .iter()
        .filter_map(|e| match e {
            CoreEvent::ToolExecutorDispatched { session, cmd, .. } if session == "t9" => Some(cmd),
            _ => None,
        })
        .collect();
    assert_eq!(bound.len(), 2, "{bound:?}");
    assert!(
        bound.iter().all(|cmd| cmd.contains(&entry.code_graph_db)),
        "{bound:?}"
    );
    let wire = format!("{seen:?}");
    assert!(
        !wire.contains(&format!(":{password}@"))
            && !wire.contains(&format!("password={password}"))
            && !wire.contains("PGPASSWORD"),
        "an event carries the team password"
    );

    // The schema holds the index: the repo's provenance and the checkout it read.
    {
        use wicked_apps_core::GraphRead;
        let graph = wicked_apps_core::open_graph_ro(&entry.code_graph_db).unwrap();
        let info = graph
            .repo_info()
            .unwrap()
            .expect("the index recorded the repo");
        assert!(info.commit.is_some(), "{info:?}");
        assert!(graph.meta_get_key("indexed_root").is_some());
    }
    // ...and the engine now finds it: a checkout re-index runs into it.
    assert_eq!(
        wicked_core::index_repo_checkout(&db, &entry.id).unwrap(),
        CheckoutIndex::Indexed
    );
    // Nothing went to a local graph file.
    let root = fixture_root().join("repo-graphs");
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
    assert!(!store_dir.join("repo-graphs").exists());

    // `wicked-core domain-graph`, the tool a domain mapping runs on the repo's graph, is an engine
    // child: no team store, the spec on its argv, the password in `PGPASSWORD`. It opens the team
    // graph, and only then says the requirement it was asked to retire does not exist.
    let out = Command::new(env!("CARGO_BIN_EXE_wicked-core"))
        .args(["domain-graph", "--retire", "d::REQ-001", "--db"])
        .arg(&entry.code_graph_db)
        .env_remove("WICKED_STORE_URL")
        .env("PGPASSWORD", &password)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!said.contains("open store failed"), "{said}");
    assert!(said.contains("d::REQ-001 not retired"), "{said}");

    // T14 (D8): unregistering the repo leaves its team graph in place for the other daemons.
    assert!(core.unregister_repo(&entry.id).unwrap());
    {
        use wicked_apps_core::GraphRead;
        let graph = wicked_apps_core::open_graph_ro(&entry.code_graph_db).unwrap();
        assert!(graph.repo_info().unwrap().is_some());
    }
}
