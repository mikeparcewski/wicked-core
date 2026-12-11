//! core#2173 (PR 5a): in team mode (`WICKED_STORE_URL` is a `postgres://` URL) each registered repo's
//! code graph is its own schema on the team store, named by the repo's remote key, and the handle a
//! record carries never holds the password. Its own test binary: the variable is process-wide.

use std::path::{Path, PathBuf};
use std::process::Command;

use wicked_core::{Core, RepoEntry, RepoSpec};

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
