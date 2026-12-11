//! core#2173 (PR 5a): in team mode (`WICKED_STORE_URL` is a `postgres://` URL) each registered repo's
//! code graph is its own schema on the team store, named by the repo's remote key, and the handle a
//! record carries never holds the password. Its own test binary: the variable is process-wide.

use std::path::{Path, PathBuf};
use std::process::Command;

use wicked_core::{Core, RepoEntry, RepoSpec};

/// The tests here set process-wide variables; one runs at a time.
static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Pre-main: the hermetic emit spool (core#311), as every test binary arms it.
///
/// SAFETY (`ctor(unsafe)`): runs before `main` on one thread and only arms the spool.
#[ctor::ctor(unsafe)]
fn arm_hermetic_emit_spool() {
    wicked_apps_core::emit::hermetic_test_spool();
}

const TEAM_URL: &str = "postgres://wicked:s3cret@db.example:5432/estate?schema=estate_graph"; // ggignore: made-up test value

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wicked-core-team-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn git_repo(name: &str) -> PathBuf {
    let repo = scratch(&format!("repo-{name}"));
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
    std::fs::write(repo.join("README.md"), "hello").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "init"]);
    repo
}

fn daemon(name: &str) -> Core {
    Core::spawn(
        scratch(&format!("store-{name}"))
            .join("estate.db")
            .to_str()
            .unwrap(),
    )
}

fn register(core: &Core, name: &str, root: &Path, remote: Option<(&str, &str)>) -> RepoEntry {
    core.register_repo(RepoSpec {
        name: name.into(),
        root_path: root.to_str().unwrap().into(),
        registered_at: 1,
        git_url: remote.map(|r| r.0.to_string()),
        repo_key: remote.map(|r| r.1.to_string()),
    })
    .unwrap()
}

#[test]
fn team_mode_gives_each_remote_its_own_schema_and_never_shows_the_password() {
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let graphs = scratch("graphs");
    std::env::set_var("WICKED_ESTATE_REPO_GRAPH_ROOT", &graphs);
    std::env::set_var("WICKED_STORE_URL", TEAM_URL);
    let (a, b, c) = (git_repo("a"), git_repo("b"), git_repo("c"));

    // (a) Two repos on one daemon: two schemas, neither the daemon URL's own `schema`.
    let one = daemon("one");
    let ra = register(
        &one,
        "app",
        &a,
        Some(("https://github.com/o/a.git", "github.com/o/a")),
    );
    let rb = register(
        &one,
        "lib",
        &b,
        Some(("git@github.com:o/b.git", "github.com/o/b")),
    );
    assert!(
        ra.code_graph_db.starts_with(
            "postgres://wicked@db.example:5432/estate?schema=estate_graph__github_com_o_a_"
        ),
        "{}",
        ra.code_graph_db
    );
    assert_ne!(ra.code_graph_db, rb.code_graph_db);
    for r in [&ra, &rb] {
        assert!(
            !r.code_graph_db.ends_with("schema=estate_graph"),
            "{}",
            r.code_graph_db
        );
        assert!(
            r.findings.iter().all(|f| !f.code.starts_with("team_")),
            "{:?}",
            r.findings
        );
    }

    // (c) Another daemon (its own store): a repo named `app` on another remote gets another
    // schema; the same remote, spelled another way, gets the same one.
    let two = daemon("two");
    let other = register(
        &two,
        "app",
        &c,
        Some(("https://github.com/o/c.git", "github.com/o/c")),
    );
    assert_ne!(other.code_graph_db, ra.code_graph_db);
    let same = register(
        &two,
        "mirror",
        &a,
        Some(("ssh://git@github.com/o/a.git", "github.com/o/a")),
    );
    assert_eq!(same.code_graph_db, ra.code_graph_db);

    // (i) No remote: a finding and no handle; nothing falls back to a local graph file.
    let loose = register(&one, "loose", &c, None);
    assert!(loose.code_graph_db.is_empty(), "{}", loose.code_graph_db);
    assert!(
        loose
            .findings
            .iter()
            .any(|f| f.code == "team_graph_no_remote"),
        "{:?}",
        loose.findings
    );
    assert_eq!(
        std::fs::read_dir(&graphs).unwrap().count(),
        0,
        "a local graph dir appeared"
    );

    // (d) The read route derives the same handles, and nothing on the wire holds the password.
    let listed = one.list_repos().unwrap();
    let wire = serde_json::to_string(&listed).unwrap();
    assert!(!wire.contains("s3cret"), "{wire}");
    assert!(listed.iter().any(|r| r.code_graph_db == ra.code_graph_db));

    // An unusable store URL is a finding on every repo, never a local graph, never the password.
    std::env::set_var(
        "WICKED_STORE_URL",
        TEAM_URL.replace("postgres://", "POSTGRES://"),
    );
    let listed = one.list_repos().unwrap();
    assert!(listed.iter().all(|r| r.code_graph_db.is_empty()
        && r.findings.iter().any(|f| f.code == "team_store_unusable")));
    assert!(!serde_json::to_string(&listed).unwrap().contains("s3cret"));
}

/// T12 (D5, D7): the indexer for a team graph is handed the team store's password as `PGPASSWORD`,
/// never the daemon's own `PGPASSWORD` or its `WICKED_STORE_URL`; what a failing indexer prints
/// never carries the password into the error. The index takes the graph's write lock in the team
/// store, so this runs on a live one (`TEST_POSTGRES_URL`).
#[cfg(all(unix, feature = "postgres"))]
#[test]
fn a_team_graphs_indexer_gets_the_team_password_and_nothing_else() {
    use std::os::unix::fs::PermissionsExt;
    let Ok(url) = std::env::var("TEST_POSTGRES_URL") else {
        eprintln!("skipping: TEST_POSTGRES_URL is not set");
        return;
    };
    let team = wicked_apps_core::TeamStore::parse(&url)
        .unwrap()
        .expect("a postgres:// URL");
    let pw = team
        .password()
        .expect("the test URL has a password")
        .to_string();
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("t12");
    let seen = dir.join("seen");
    let stub = dir.join("wicked-estate");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\nprintf '%s|%s' \"${{PGPASSWORD-UNSET}}\" \"${{WICKED_STORE_URL-UNSET}}\" > '{}'\n\
             [ -n \"$FAIL_LOUD\" ] && {{ echo \"denied for $PGPASSWORD\" >&2; exit 1; }}\nexit 0\n",
            seen.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("WICKED_ESTATE_BIN", &stub);
    std::env::set_var("WICKED_ESTATE_REPO_GRAPH_ROOT", dir.join("graphs"));
    std::env::set_var("WICKED_STORE_URL", &url);
    std::env::set_var("PGPASSWORD", "the-daemons-own"); // ggignore: made-up test value
    let repo = git_repo("t12");
    let id = wicked_core::GraphId {
        key: "t12".into(),
        repo_key: Some("github.com/o/t12".into()),
    };
    let spec = wicked_core::index_repo(&repo, &id);
    std::env::set_var("FAIL_LOUD", "1");
    let failed = wicked_core::index_repo(&repo, &id);
    std::env::remove_var("FAIL_LOUD");
    std::env::remove_var("PGPASSWORD");
    std::env::remove_var("WICKED_ESTATE_BIN");
    std::env::remove_var("WICKED_STORE_URL");
    let spec = spec.unwrap();
    let failed = failed.expect_err("the stub failed").to_string();
    assert!(
        failed.contains("denied for [redacted]") && !failed.contains(&pw),
        "the error carries the password"
    );
    assert_eq!(spec, team.graph_spec("github.com/o/t12").unwrap());
    assert_eq!(
        std::fs::read_to_string(&seen).unwrap(),
        format!("{pw}|UNSET"),
        "the indexer's PGPASSWORD|WICKED_STORE_URL"
    );
}
