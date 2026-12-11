//! CODE GRAPH — operate GRAPH-NATIVELY on a repo's code/domain graph, the wicked-estate substrate the
//! whole methodology spine (recon → review → test), memory cross-edges, and routing are built on.
//!
//! ARCHITECTURE: indexing (the heavy 150+ tree-sitter language extractors) is delegated to the
//! `wicked-estate` indexer as a SUBPROCESS, so the grammars stay OUT of this engine/UI binary. The
//! engine then READS + RANKS the resulting graph with the lean `estate-core` (GraphRead) +
//! `estate-rank` (PageRank) crates it already links. Indexing is a build step; operating on the graph
//! is the runtime — keeping them separate is what lets us be graph-native without bloat.
//!
//! # WHERE A REPO'S GRAPH LIVES (ADR, 2026-08-29; revised 2026-09-10 for core#406)
//!
//! **Under the daemon's state home.** A repo's graph is at `<root>/<key>/estate.db`, where `root`
//! is [`repo_graph_root`] — in precedence order:
//!
//! 1. `$WICKED_ESTATE_REPO_GRAPH_ROOT`, when set (the escape hatch for tests and proof scripts —
//!    the same contract as crew's `WICKED_CREW_PROJECT_GRAPH_ROOT`; an ABSOLUTE path, the sandbox
//!    grants fail closed on relative ones);
//! 2. `<state home>/repo-graphs`, where the state home is the canonical parent of the engine's
//!    own `--db` (`state_home::operational_home_of_db`) — the ONE storage root the operator keeps,
//!    the directory crew's `--db` relocates wholesale (crew#330), and the directory the worker Read
//!    fence classifies entry by entry (`repo-graphs` is registered in
//!    `tests/fixtures/state-home-subtrees.json`, byte-identical in core and crew);
//! 3. `<home>/.wicked-crew/repo-graphs` — the DEFAULT state home — for a library consumer or test
//!    thread that never spawned a `Core` (the fallback crew's `crewStateHome()` makes for the
//!    same callers);
//!
//! and `<key>` is the repo record's persisted `graph_key` (core#1419). New registrations mint it
//! from the repo id; pre-#1419 records adopt their legacy path-derived key at boot. A
//! directory per key (rather than `<key>.db` files in one flat folder) keeps the db and its
//! WAL/journal siblings together, so removing a repo's graph is one `rm -rf` that cannot strand a
//! `-wal` describing a database that is gone.
//!
//! The state home reaches this resolver through [`StateHomeScope`]: the actor binds its thread to
//! the store it was spawned on before it serves a command (the `GOV_DB_PATH` idiom), and the two
//! off-actor readers (`repo::coverage_report_for_repo`, `repo::graph_kinds_for_repo`) bind a
//! scope from the store path they were handed. The launchers, which already carry the runner's
//! `operational_home`, pass it explicitly ([`repo_graph_root_for`]). No process-global: two
//! engines in one process (crew's test workers) resolve independently.
//!
//! **Why not the estate home.** The 2026-08 cut minted graphs under `<home>/.wicked-estate/
//! repo-graphs` — the OPERATOR's home, whatever `--db` said. Two daemons on one host shared and
//! clobbered each other's graphs, `--db` did not relocate the data a customer backs up or isolates,
//! and crew's diagnostics could not list a store outside the state home (core#406, F-016). That
//! directory is now read exactly once, at boot, as the MIGRATION SOURCE — see below — and never
//! written.
//!
//! **Never inside the working tree.** The pre-ADR default — `<repo>/.codegraph/estate.db`,
//! INSIDE the checkout — polluted every tree it touched, and the 2026-08 "legacy-first" rule that
//! kept adopting an existing in-tree file made placement NON-DETERMINISTIC across repos: a checkout
//! whose git history happened to TRACK `.codegraph/estate.db` (two of the family's own repos did)
//! got its graph written INTO the customer's tree by "read-only" onboarding — `git status` dirty,
//! a `git checkout .` silently reverting the graph (core#406, F-024). So this resolver NEVER reads
//! or writes a graph inside `root_path`: an in-tree `.codegraph/` is IGNORED and REPORTED — a
//! `findings` entry on the repo record (`repo::RepoFinding`, code `in_tree_code_graph_ignored`)
//! names the directory so the operator can delete/untrack it — and the live graph is minted under
//! the state home like every other repo's. The in-tree spelling survives here only as
//! [`CODE_GRAPH_DB_REL`] / [`in_tree_code_graph_dir`], to recognise and report it.
//!
//! **Migration, once, at boot.** The first actor boot over a store whose registered repos have a
//! graph under the old `<home>/.wicked-estate/repo-graphs/<key>` and none under the new root copies
//! each one — [`migrate_legacy_repo_graphs`], through SQLite's online-backup API (page-consistent
//! even for a WAL-mode db another connection still holds open; a plain file copy of
//! `estate.db`+`-wal`+`-shm` is not) — and logs one line per repo. The source uses the legacy
//! root-derived key; the destination uses the repo record's persisted key. The SOURCE IS LEFT
//! IN PLACE (an operator deletes `~/.wicked-estate/repo-graphs` once the new daemon is verified;
//! the engine never deletes anything it did not write) and a destination that already exists is
//! never overwritten. The copy is CRASH-SAFE: the backup lands in a temp sibling
//! (`<key>/estate.db.migrating-<pid>`) that is installed at `estate.db` only when the backup
//! reports `Done` — a NO-REPLACE install (`hard_link` + `remove_file`; a `rename` would silently
//! replace on Unix), so a graph that appeared meanwhile wins and the temp is discarded — and a boot
//! killed mid-copy leaves nothing at the path the resolver serves; the next boot sweeps the stray
//! temp and copies again. The backup is bounded (locked source, total
//! steps, wall clock) and a copy that fails removes its temp so the repo simply re-indexes at its
//! next onboarding instead of reading a torn database. Repos that were indexed IN-TREE (the F-024
//! checkouts) are NOT migrated — an in-tree graph is never read — so they come through the
//! upgrade with no live graph: the repo record's finding says so and names the remedy (re-run
//! onboarding), and the boot logs one such line per affected repo next to the migration notices.
//!
//! **Per-key sandbox grants.** A governed worker is granted READ only on EXACTLY its own
//! `<root>/<key>/` directory — never the `repo-graphs` root or the state home, because every
//! OTHER repo's graph lives one sibling over and a worker must not be able to reach it. At seat
//! launch, [`settle_graph_journal`] switches the graph to DELETE journal mode so a read-only open
//! needs no sidecar writes. A directory write grant would also let a seat replace `estate.db`.
//! [`classify_code_graph_db_at`] is the shape recogniser the read grant keys off; a path in the
//! in-tree shape classifies as NOTHING (no grant — the graph is never there). Note the trade: a
//! graph's file paths still anchor to the repo root the indexer ran over, but the per-key grant
//! does not include that root — a worker reads source from its own worktree instead.
//!
//! # TEAM MODE: A REPO'S GRAPH ON THE TEAM STORE (core#2173, 2026-12)
//!
//! When the daemon's `WICKED_STORE_URL` is a lowercase `postgres://` or `postgresql://` URL, a
//! repo's graph is not a file. It is a schema on that database, named by the repo's remote:
//! estate's `PgSchema::for_store(Graph, repo_key)`, where `repo_key` is the key crew's
//! `estateRepoKey` gives the remote the repo registered with ([`team_graph`], [`GraphId`]). Every
//! daemon on that database that registers the same remote reads and writes the same graph.
//!
//! - The handle (the record's `code_graph_db`, a bound `--db`, a seat's scope) is the store URL
//!   without its password, plus `schema=`. A repo registered without a remote has no graph and a
//!   `team_graph_no_remote` finding; a URL outside the one accepted shape
//!   (`wicked_apps_core::TEAM_STORE_URL_SHAPE`) gives `team_store_unusable`. Neither falls back to
//!   a file.
//! - The daemon opens a handle only when its URL is its own store's, credential-free
//!   (`wicked_apps_core::open_graph_ro` / `open_graph_rw`), so a stale or foreign handle never
//!   gets the password. An engine child (the indexer, a Tool step) gets the password as
//!   `PGPASSWORD`, and only when its argv holds one of the store's handles
//!   (`wicked_apps_core::team_child_env`); `hardened()` strips `PGPASSWORD` from every other child.
//! - Every writer holds the graph's advisory lock on the team store while it writes
//!   (`wicked_apps_core::lock_team_graph`): D8's base index, the checkout re-index and its
//!   not-a-base mark, `index_repo`, a domain ruling, `wicked-core domain-graph` run by hand, and a
//!   Tool step bound to the graph (the onboarding index, a domain build), for the child's life.
//!   `BASE_INDEX_LOCK` holds one process; the lock holds every daemon, and is taken first.
//! - A mapping run's lease holds every daemon too: it is a shared lock on (schema, base) in the team
//!   store, held from the lease to the run's release (or the daemon's death), and a writer moving
//!   the graph off commit C (D8, the checkout re-index, an index Tool step, `index_repo`) first
//!   takes (schema, C) exclusive, and answers Held when a run on any daemon leases it there.
//! - A team graph keeps no snapshot at a run's base (core#2093's snapshots are files): a run based
//!   off the graph's commit scores as with no graph, and says so. The boot migration does not run,
//!   nothing is written under the repo-graph root, and unregistering a repo leaves its schema to the
//!   other daemons.
//! - Local mode (no such URL) is unchanged.

use std::path::{Path, PathBuf};
use std::process::Command;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Condvar, LazyLock, Mutex};

use wicked_apps_core::{GraphRead, HardenedCommand, NodeKind};
use wicked_estate_core::{Direction, SymbolId};

/// CALL-SPREAD — the number of DISTINCT files that reference `id`. A LANGUAGE-AGNOSTIC, data-driven
/// ubiquity signal: generic utilities (`as_str`, `default`, `new`, `map`, `join`) are called from a
/// large FRACTION of all files, so PageRank over-ranks them; domain symbols (`recall`, `base_dir`,
/// `from_node`) are called from a few. No hardcoded word list — measured from the parsed edges. (We
/// use spread, not raw in-degree, because shallow indexes collapse out-degree but keep edge files.)
fn caller_spread<S: GraphRead>(store: &S, id: &SymbolId) -> usize {
    store
        .neighbors(id, Direction::Dependents)
        .unwrap_or_default()
        .iter()
        .filter_map(|e| e.location.as_ref().map(|l| l.file.clone()))
        .filter(|f| !f.is_empty())
        .collect::<HashSet<_>>()
        .len()
}

/// A ranked code symbol — the orchestrator's recon view of a repo (PageRank centrality over the
/// CALLS/IMPORTS graph). `score_pct` is relative to the top symbol (100 = most central).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct RankedSymbol {
    pub name: String,
    pub file: String,
    pub kind: String,
    pub score_pct: u8,
}

/// Definition kinds that can be a hotspot — substantive, human-authored declarations. Excludes
/// imports/files/modules/namespaces (structural) AND fields/constants/variables/parameters (data,
/// not "load-bearing code") + synthetic nodes. (Mirrors command_iq's function/method/class/interface
/// type filter, generalized.)
fn is_def_kind(k: &NodeKind) -> bool {
    matches!(
        k,
        NodeKind::Class
            | NodeKind::Struct
            | NodeKind::Enum
            | NodeKind::Interface
            | NodeKind::Trait
            | NodeKind::Function
            | NodeKind::Method
            | NodeKind::Constructor
            | NodeKind::TypeAlias
            | NodeKind::Macro
    )
}

/// Files that "sit outside" the human-authored source — tests, generated code, vendored deps. A
/// hotspot must come from the original source, so these are excluded (language-agnostic path match).
fn is_excluded_path(file: &str) -> bool {
    let f = file.to_lowercase();
    const PATS: &[&str] = &[
        "/test/",
        "/tests/",
        "/__tests__/",
        "/spec/",
        "/specs/",
        ".test.",
        ".spec.",
        "_test.",
        "/test_",
        "/node_modules/",
        "/vendor/",
        "/third_party/",
        "/dist/",
        "/build/",
        "/.next/",
        "/__generated__/",
        "/generated/",
        "/migrations/",
        "/target/",
        ".min.",
        ".bundle.",
        "_pb.",
        ".generated.",
        ".g.dart",
        "/gen/",
    ];
    PATS.iter().any(|p| f.contains(p))
}

/// A NodeKind's display label (e.g. "Function", or the inner string for `Other`).
fn kind_str(k: &NodeKind) -> String {
    match k {
        NodeKind::Other(s) => s.clone(),
        other => format!("{other:?}"),
    }
}

/// Resolve the `wicked-estate` indexer binary: `$WICKED_ESTATE_BIN`, then `~/.cargo/bin`, else the
/// bare name (PATH lookup).
pub(crate) fn indexer_bin() -> String {
    if let Ok(b) = std::env::var("WICKED_ESTATE_BIN") {
        if !b.is_empty() {
            return b;
        }
    }
    if let Some(home) = home_dir() {
        let p = Path::new(&home).join(".cargo/bin/wicked-estate");
        if p.exists() {
            return p.display().to_string();
        }
    }
    "wicked-estate".to_string()
}

/// The LEGACY in-tree spelling, `<repo>/.codegraph/estate.db` — a TEST STAND-IN now.
///
/// `.codegraph/estate.db` is the path crew's pre-ADR onboarding indexed to (`wicked-estate index
/// --db <repo>/.codegraph/estate.db`), and for a while the engine's own spelling disagreed with it
/// (`.wicked/code-graph.db`), so a worker queried a database nothing had written (FINDING-069).
/// The ONE spelling was then pinned here and the resolver kept ADOPTING an existing in-tree file.
/// core#406 ends that: no production code path spells this file any more (the module ADR) —
/// production recognises the DIRECTORY, [`IN_TREE_CODE_GRAPH_DIR`], to report it. The tests keep
/// this constant to build the decoys and stand-in paths they prove are never adopted or widened.
///
/// Written with `/` because that is how every other artifact in the ecosystem spells it. Do NOT
/// hand it to [`Path::join`] whole; use [`code_graph_rel`], which is the only correct way to turn
/// it into a path.
#[cfg(test)]
pub(crate) const CODE_GRAPH_DB_REL: &str = ".codegraph/estate.db";

/// `<repo>/.codegraph` — the directory a pre-core#406 engine (or crew's pre-ADR onboarding) indexed
/// INTO the working tree. The ONE production spelling of the in-tree shape: never resolved,
/// recognised by [`has_in_tree_code_graph`] so the repo record can report it.
pub(crate) const IN_TREE_CODE_GRAPH_DIR: &str = ".codegraph";

/// The filename every code-graph database carries: `<root>/<key>/estate.db`.
pub(crate) const CODE_GRAPH_DB_FILE: &str = "estate.db";

/// Settle a repo graph into DELETE journal mode: at seat launch, and after every engine write
/// ([`RepoGraphWrite`]); estate selects WAL on every read-write open.
/// DELETE mode lets the seat read without a directory write grant (core#1602). The caller logs
/// a failure and continues without retrying; opening an absent graph must not create a new db.
pub(crate) fn settle_graph_journal(db: &Path) -> rusqlite::Result<String> {
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    // A concurrent engine writer or a seat's open read holds the db for moments: wait for it
    // rather than launch a seat on a graph still in WAL mode.
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    let mode: String = conn.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("delete") {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            Some(format!("the graph stayed in {mode} journal mode")),
        ));
    }
    Ok(mode)
}

/// core#1602: held across every engine write to a repo graph. Estate sets WAL on every read-write
/// open, and when the last connection closes SQLite deletes `-wal`/`-shm` but leaves the WAL flag
/// in the db header, so a seat (read-only directory) that opens the graph next cannot create the
/// sidecars and reads nothing. Dropping the guard (declare it BEFORE the store or child it covers,
/// so it drops after them) puts the graph back in DELETE mode. A path that is not a repo graph
/// under the repo-graph root is left alone. A failure warns; it is not retried.
pub struct RepoGraphWrite {
    db: Option<PathBuf>,
}

impl RepoGraphWrite {
    /// Guard `db` if it is a repo graph: under this thread's repo-graph root, or, for a process
    /// with no bound state home (the `wicked-core domain-graph` tool a daemon on a custom `--db`
    /// spawns), anywhere shaped `<...>/repo-graphs/<key>/estate.db`.
    pub fn begin(db: &Path) -> Self {
        let own_root = db
            .parent()
            .and_then(Path::parent)
            .filter(|r| r.file_name().is_some_and(|n| n == REPO_GRAPHS_DIRNAME));
        let guard = Self::begin_at(db, repo_graph_root().as_deref());
        if guard.db.is_some() {
            return guard;
        }
        Self::begin_at(db, own_root)
    }

    pub(crate) fn begin_at(db: &Path, root: Option<&Path>) -> Self {
        Self {
            db: classify_code_graph_db_at(db, root).map(|_| db.to_path_buf()),
        }
    }
}

impl Drop for RepoGraphWrite {
    fn drop(&mut self) {
        let Some(db) = self.db.take() else { return };
        if !db.exists() {
            return;
        }
        if let Err(error) = settle_graph_journal(&db) {
            tracing::warn!(db = %db.display(), %error, "could not settle repo graph journal after a write");
        }
    }
}

/// Env var overriding the repo-graph root wholesale — precedence 1 in [`repo_graph_root`] and the
/// module ADR. TH-8's environment manifest should list it.
pub(crate) const REPO_GRAPH_ROOT_ENV: &str = "WICKED_ESTATE_REPO_GRAPH_ROOT";

/// The state-home subtree every repo graph hangs off: `<state home>/repo-graphs`. Registered in
/// `tests/fixtures/state-home-subtrees.json` (owner `engine`; crew mirrors the file byte for byte)
/// so the worker Read fence classifies — and denies — it like every other state-home store.
pub(crate) const REPO_GRAPHS_DIRNAME: &str = "repo-graphs";

/// crew's per-project graph directory under the state home: `<state home>/project-graphs/<id>/`
/// (crew `projects/graph-paths.ts`; registered in `state-home-subtrees.json`). The launcher OWNS
/// this location (`project.rs` `ProjectGraphBinding`); the engine only recognises it for the grant.
pub(crate) const PROJECT_GRAPHS_DIRNAME: &str = "project-graphs";

/// The file name of a project's co-located graph: `<state home>/project-graphs/<id>/code-graph.db`.
pub(crate) const PROJECT_GRAPH_DB_FILE: &str = "code-graph.db";

/// Where the pre-core#406 engine kept every repo graph: `<home>/.wicked-estate/repo-graphs`. Read
/// once, at boot, as the migration SOURCE ([`migrate_legacy_repo_graphs`]); never written.
pub(crate) const LEGACY_ESTATE_HOME_DIRNAME: &str = ".wicked-estate";

/// `$HOME`, or `$USERPROFILE` on Windows.
fn home_dir() -> Option<std::ffi::OsString> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
}

thread_local! {
    /// The state home this thread's resolver is bound to — the actor thread binds the store it was
    /// spawned on ([`StateHomeScope::for_store`]); an unbound thread resolves the default state
    /// home. Thread-local rather than process-global on purpose: two engines in one process (crew's
    /// test workers, a harness spawning several `Core`s) must resolve independently, and a
    /// process-global set by the latest spawn would silently hand one daemon's graphs to another's
    /// state home.
    static BOUND_STATE_HOME: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// RAII binding of the calling thread's repo-graph resolver to a state home (module ADR). Holds
/// for the guard's lifetime and restores the previous binding on drop, so an off-actor reader can
/// scope a store's state home around one `get_repo` without disturbing the thread it runs on.
#[must_use = "the binding lasts only as long as this guard is held"]
pub(crate) struct StateHomeScope {
    prev: Option<PathBuf>,
}

impl StateHomeScope {
    /// Bind to the state home of the store at `db_path` — its canonical parent directory
    /// (`state_home::operational_home_of_db`); `:memory:` and `postgres://` stores have none, and
    /// the thread then resolves the default state home.
    pub(crate) fn for_store(db_path: &str) -> Self {
        Self::bind(crate::state_home::operational_home_of_db(db_path))
    }

    /// Bind to an explicit state home (`None` unbinds).
    pub(crate) fn bind(state_home: Option<PathBuf>) -> Self {
        let prev = BOUND_STATE_HOME.with(|c| c.replace(state_home));
        StateHomeScope { prev }
    }
}

impl Drop for StateHomeScope {
    fn drop(&mut self) {
        let prev = self.prev.take();
        BOUND_STATE_HOME.with(|c| *c.borrow_mut() = prev);
    }
}

/// The state home the calling thread is bound to, if any.
pub(crate) fn bound_state_home() -> Option<PathBuf> {
    BOUND_STATE_HOME.with(|c| c.borrow().clone())
}

/// The root every repo graph hangs off, for the CALLING THREAD: the env override, else the bound
/// state home's `repo-graphs`, else the default state home's (module ADR, precedence 1–3). `None`
/// only when no override is set and no home can be resolved at all; the resolvers then answer
/// nothing — never an in-tree path.
pub(crate) fn repo_graph_root() -> Option<PathBuf> {
    repo_graph_root_for(bound_state_home().as_deref())
}

/// [`repo_graph_root`] for an EXPLICIT state home — what the launchers pass (they already carry
/// the runner's `operational_home`, derived from the same `--db` the actor binds). Env override
/// first, then `state_home`, then the default state home.
pub(crate) fn repo_graph_root_for(state_home: Option<&Path>) -> Option<PathBuf> {
    repo_graph_root_from(
        std::env::var_os(REPO_GRAPH_ROOT_ENV),
        state_home,
        home_dir(),
    )
}

/// The repo-graph root of the daemon whose operational store is at `db_path`:
/// `<canonical parent of db_path>/repo-graphs` (env override first, default state home when the
/// path names no directory — `:memory:`, `postgres://`). The one spelling an out-of-process
/// consumer (crew's diagnostics, a proof script) needs to locate a daemon's repo graphs.
pub fn repo_graph_root_for_store(db_path: &str) -> Option<PathBuf> {
    repo_graph_root_for(crate::state_home::operational_home_of_db(db_path).as_deref())
}

/// [`repo_graph_root`]'s pure core, split out so the precedence is testable without mutating
/// process env (env mutation races parallel tests; the few tests that must mutate hold
/// [`REPO_GRAPH_ROOT_ENV_LOCK`]).
fn repo_graph_root_from(
    override_root: Option<std::ffi::OsString>,
    state_home: Option<&Path>,
    home: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    if let Some(r) = override_root {
        if !r.is_empty() {
            let root = PathBuf::from(&r);
            if root.is_absolute() {
                return Some(root);
            }
            // The module contract has always required an ABSOLUTE override (the sandbox grants
            // fail closed on a relative one); before this the write resolver accepted it anyway,
            // so `WICKED_ESTATE_REPO_GRAPH_ROOT=.` could mint `./<key>/estate.db` in whatever the
            // current directory was — possibly the checkout — while the classifier granted
            // nothing. Rejected here, ONCE aloud, and the precedence falls through to the state
            // home exactly as if the variable were unset.
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                eprintln!(
                    "wicked-core: {REPO_GRAPH_ROOT_ENV}={:?} is not an absolute path and is \
                     ignored — the repo-graph root override must be absolute (the sandbox grants \
                     fail closed on a relative one); resolving under the state home instead",
                    r
                );
            });
        }
    }
    if let Some(sh) = state_home {
        return Some(sh.join(REPO_GRAPHS_DIRNAME));
    }
    home.filter(|h| !h.is_empty()).map(|h| {
        Path::new(&h)
            .join(crate::state_home::DEFAULT_STATE_HOME_DIRNAME)
            .join(REPO_GRAPHS_DIRNAME)
    })
}

/// The pre-core#406 root, `<home>/.wicked-estate/repo-graphs` — the migration SOURCE only.
pub(crate) fn legacy_repo_graph_root() -> Option<PathBuf> {
    legacy_repo_graph_root_from(home_dir())
}

fn legacy_repo_graph_root_from(home: Option<std::ffi::OsString>) -> Option<PathBuf> {
    home.filter(|h| !h.is_empty()).map(|h| {
        Path::new(&h)
            .join(LEGACY_ESTATE_HOME_DIRNAME)
            .join(REPO_GRAPHS_DIRNAME)
    })
}

/// Sanitized-stem budget: 51 + `-` + 12 hex = exactly estate's 64-byte label ceiling — the same
/// arithmetic as crew's `graph-paths.ts` (its `HASH_LEN`/`STEM_LEN`).
const KEY_HASH_LEN: usize = 12;
const KEY_STEM_LEN: usize = 64 - 1 - KEY_HASH_LEN;

/// The graph directory key for one repo:
/// `<repo-dir-name>-<first 12 hex of sha256(canonicalized absolute repo root)>`.
///
/// The dir name is what lets an operator map a key back to a repo without a lookup table; the
/// digest is what keeps two repos that share a dir name (`~/work/api` and `~/oss/api`) apart. The
/// whole key is sanitized to estate's label charset (`wicked-estate/src/repo_scope.rs::
/// validate_label`: 1–64 chars of `[A-Za-z0-9._-]`, never `.`/`..`, no leading `-`) — the label
/// rule exists because a `/` or `..` in a path segment forges paths in another namespace, and a
/// key IS a path segment here. Illegal characters collapse to `-`, the stem is capped, a leading
/// `-` is trimmed, and an empty stem falls back to `repo`; the digest is always appended, so a
/// sanitized collision still yields distinct keys.
///
/// For pre-#1419 records only. Canonicalization falls back to [`std::path::absolute`], then the
/// path as given, for a root that is gone. Boot pins this legacy derivation on the repo record;
/// subsequent reads use the persisted key.
pub(crate) fn legacy_repo_graph_key(repo: &Path) -> String {
    use sha2::{Digest, Sha256};
    let canon = std::fs::canonicalize(repo)
        .or_else(|_| std::path::absolute(repo))
        .unwrap_or_else(|_| repo.to_path_buf());
    let mut hasher = Sha256::new();
    hasher.update(canon.to_string_lossy().as_bytes());
    let digest: String = hasher
        .finalize()
        .iter()
        .take(KEY_HASH_LEN / 2)
        .map(|b| format!("{b:02x}"))
        .collect();
    // Sanitization maps every non-label char to ASCII `-`, so the stem is pure ASCII and the
    // byte cap below cannot split a char.
    let stem: String = canon
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .take(KEY_STEM_LEN)
        .collect();
    let stem = stem.trim_start_matches('-');
    let stem = if stem.is_empty() { "repo" } else { stem };
    format!("{stem}-{digest}")
}

/// Mint a label-safe graph identity from a registry id, once at registration (core#1419).
pub(crate) fn mint_repo_graph_key(repo_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest: String = Sha256::digest(repo_id.as_bytes())
        .iter()
        .take(KEY_HASH_LEN / 2)
        .map(|b| format!("{b:02x}"))
        .collect();
    let stem: String = repo_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .take(KEY_STEM_LEN)
        .collect();
    let stem = stem.trim_start_matches('-');
    let stem = if stem.is_empty() { "repo" } else { stem };
    format!("{stem}-{digest}")
}

/// (core#2173) Which repo's code graph: the graph key (its local file's directory) and, for a team
/// graph, the repo's canonical remote key (its schema, D2). [`crate::repo::RepoEntry::graph_id`]
/// builds it from the record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphId {
    pub key: String,
    pub repo_key: Option<String>,
}

impl GraphId {
    /// A graph known only by its key: a local graph, or no team graph at all.
    pub fn local(key: &str) -> Self {
        Self {
            key: key.to_string(),
            repo_key: None,
        }
    }
}

/// (core#2173) Whether a graph handle is a Postgres team spec, not a file.
pub(crate) fn is_team_graph(db: &Path) -> bool {
    wicked_apps_core::is_pg_spec(&db.to_string_lossy())
}

/// (core#2173) Whether this daemon keeps repo graphs on a team store (D1).
pub(crate) fn team_mode() -> bool {
    !matches!(wicked_apps_core::TeamStore::from_env(), Ok(None))
}

/// (core#2173) Why a team-mode daemon has no graph handle for a repo: the repo's finding code and
/// its message (value-free).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TeamGraphGap {
    pub code: &'static str,
    pub message: String,
}

/// (core#2173) In team mode (`WICKED_STORE_URL` is a `postgres://` URL), `id`'s graph handle: its
/// schema on the team store, credential-free ([`wicked_apps_core::TeamStore::graph_spec`]).
/// `None` in local mode. `Some(Err(gap))` when the daemon is in team mode but the graph has no
/// handle: the repo has no remote key, or the store URL is unusable. Nothing then falls back to a
/// local file.
pub(crate) fn team_graph(id: &GraphId) -> Option<Result<String, TeamGraphGap>> {
    let unusable = |message: String| TeamGraphGap {
        code: crate::repo::FINDING_TEAM_STORE_UNUSABLE,
        message,
    };
    let team = match wicked_apps_core::TeamStore::from_env() {
        Ok(None) => return None,
        Ok(Some(team)) => team,
        Err(why) => return Some(Err(unusable(why))),
    };
    Some(match id.repo_key.as_deref() {
        None => Err(TeamGraphGap {
            code: crate::repo::FINDING_TEAM_GRAPH_NO_REMOTE,
            message: "this daemon keeps repo code graphs on its team store, one per remote, and \
                      this repo was registered without its remote, so it has no code graph: \
                      register it again from a checkout whose origin is an https:// or ssh:// \
                      remote"
                .to_string(),
        }),
        Some(repo_key) => team
            .graph_spec(repo_key)
            .map_err(|e| unusable(e.to_string())),
    })
}

/// One repo's graph db under a given root — `<root>/<key>/estate.db` — split out so tests can
/// spell the expected path without a second hand-join.
pub(crate) fn repo_graph_db_at(root: &Path, key: &str) -> PathBuf {
    root.join(key).join(CODE_GRAPH_DB_FILE)
}

/// Where the persisted `key`'s code graph lives — or would live, for a repo never indexed.
/// THE resolver: every per-repo graph path (the record's `code_graph_db`, the indexer's `--db`,
/// the dispatch-time MCP scope) comes from here. `None` when no root resolves at all (module ADR) —
/// never a path inside a checkout.
pub(crate) fn resolved_code_graph_db(id: &GraphId) -> Option<PathBuf> {
    resolved_code_graph_db_at(id, repo_graph_root().as_deref())
}

/// [`resolved_code_graph_db`] with the root injected — the pure core tests drive without
/// mutating process env. Whether `<repo>/.codegraph/` exists is deliberately NOT consulted.
/// In team mode the handle is the graph's team spec, whatever `root` is (D1).
fn resolved_code_graph_db_at(id: &GraphId, root: Option<&Path>) -> Option<PathBuf> {
    if let Some(team) = team_graph(id) {
        return team.ok().map(PathBuf::from);
    }
    root.map(|r| repo_graph_db_at(r, &id.key))
}

/// `<repo>/.codegraph` — the directory a pre-core#406 engine (or crew's pre-ADR onboarding)
/// indexed INTO the working tree. Never resolved; recognised so it can be reported.
pub(crate) fn in_tree_code_graph_dir(repo: &Path) -> PathBuf {
    repo.join(IN_TREE_CODE_GRAPH_DIR)
}

/// Whether the checkout at `repo` carries a `.codegraph` entry of ANY kind (directory, stray
/// file, symlink — `symlink_metadata`, so a dangling link is still reported and never followed).
/// The repo record turns a `true` into its `in_tree_code_graph_ignored` finding.
pub(crate) fn has_in_tree_code_graph(repo: &Path) -> bool {
    std::fs::symlink_metadata(in_tree_code_graph_dir(repo)).is_ok()
}

/// Classify an ABSOLUTE graph path against an injected root (pure): `Some(<root>/<key>)` — the
/// EXACT key directory — for `<root>/<key>/estate.db` whose key segment passes estate's label
/// rule, `None` for everything else. This is the ONE shape recognition the sandbox read grant and
/// launch-time journal settling key off (`execute_wrapped::repo_read_root`): relative paths, wrong
/// filenames, a db directly under the root, a key dir under a DIFFERENT root (an env root that
/// moved since the path was minted), and the legacy in-tree shape `<repo>/.codegraph/estate.db`
/// all classify as nothing and grant nothing — taking a parent off an arbitrary path hands a
/// worker an over-broad root, and a graph is never in the tree (module ADR).
pub(crate) fn classify_code_graph_db_at(db: &Path, root: Option<&Path>) -> Option<PathBuf> {
    if !db.is_absolute() || db.file_name().is_none_or(|n| n != CODE_GRAPH_DB_FILE) {
        return None;
    }
    let dir = db.parent()?;
    let root = root?;
    if dir.parent() == Some(root) && dir.file_name().is_some_and(is_valid_key) {
        return Some(dir.to_path_buf());
    }
    None
}

/// `<state home>/project-graphs` of THIS daemon — `state_home` (the runner's `operational_home`),
/// else the default state home. Deliberately NO env override: crew's `WICKED_CREW_PROJECT_GRAPH_ROOT`
/// is crew's test hatch, and a project graph the engine finds anywhere else grants nothing (fail
/// closed — the unit still runs, ungrounded, and the launcher logs why).
pub(crate) fn project_graph_root_for(state_home: Option<&Path>) -> Option<PathBuf> {
    project_graph_root_from(state_home, home_dir())
}

fn project_graph_root_from(
    state_home: Option<&Path>,
    home: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    if let Some(sh) = state_home {
        return Some(sh.join(PROJECT_GRAPHS_DIRNAME));
    }
    home.filter(|h| !h.is_empty()).map(|h| {
        Path::new(&h)
            .join(crate::state_home::DEFAULT_STATE_HOME_DIRNAME)
            .join(PROJECT_GRAPHS_DIRNAME)
    })
}

/// crew#1497: classify a PROJECT graph path against `root` (= [`project_graph_root_for`]):
/// `Some(<root>/<key>)` — canonical, the EXACT directory of the ONE project this unit is bound to —
/// for `<root>/<key>/code-graph.db`, and `None` for everything else. The project graph is the other
/// store the engine vouches for (`actor::project_code_graph_db`) and hands as `WICKED_ESTATE_DB`;
/// before this it classified as nothing, so its directory was never granted or mounted and estate,
/// which opens it in WAL mode, answered every query EMPTY from a directory it could not write.
///
/// Stricter than the repo shape because the launcher, not the engine, mints this path:
///   - the same lexical shape rules (absolute, exact file name, key passes estate's label rule, the
///     key dir directly under the root — never nested, never the root itself);
///   - NO link anywhere on the grant: the `project-graphs` root, the key dir and the db must each be
///     real (lstat) — a symlinked project id could point a unit at another project's graph, or at
///     any directory (the grant is READ only since crew#1497, and it still must not land on
///     another project's graph);
///   - the root resolved through its ancestors (the state home may be reached through a link the
///     operator configured, `/var` → `/private/var`) must still hold the key dir directly, so the
///     grant can never land outside THIS state home's `project-graphs`.
///
/// Sibling projects stay out of reach: the grant is one key dir, and the boundary's root test is
/// root-or-descendant.
pub(crate) fn classify_project_graph_db_at(db: &Path, root: Option<&Path>) -> Option<PathBuf> {
    if !db.is_absolute() || db.file_name().is_none_or(|n| n != PROJECT_GRAPH_DB_FILE) {
        return None;
    }
    let dir = db.parent()?;
    let root = root?;
    let key = dir.file_name().filter(|k| is_valid_key(k))?;
    if dir.parent() != Some(root) {
        return None;
    }
    let real = |p: &Path, want_dir: bool| {
        std::fs::symlink_metadata(p).is_ok_and(|m| {
            !m.file_type().is_symlink() && if want_dir { m.is_dir() } else { m.is_file() }
        })
    };
    if !real(root, true) || !real(dir, true) || !real(db, false) {
        return None;
    }
    let canon_root = std::fs::canonicalize(root).ok()?;
    let canon_dir = std::fs::canonicalize(dir).ok()?;
    (canon_dir == canon_root.join(key)).then_some(canon_dir)
}

/// Estate's label rule (`repo_scope.rs::validate_label`), applied to a key path segment: 1–64
/// chars of `[A-Za-z0-9._-]`, never `.`/`..`, no leading `-`. [`mint_repo_graph_key`] mints only
/// passing keys; the classifier re-checks so a hand-built path cannot smuggle a traversal segment.
pub(crate) fn is_valid_key(seg: &std::ffi::OsStr) -> bool {
    let Some(s) = seg.to_str() else { return false };
    !s.is_empty()
        && s.len() <= 64
        && s != "."
        && s != ".."
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Serializes tests that MUTATE `WICKED_ESTATE_REPO_GRAPH_ROOT` (write side) against tests that
/// resolve through it (read side) — the acp_runner ENV_LOCK pattern (core#285), shared crate-wide
/// because the mutating tests live in more than one module. A bound [`StateHomeScope`] is
/// thread-local and needs no lock; the env override is process-wide and does.
#[cfg(test)]
pub(crate) static REPO_GRAPH_ROOT_ENV_LOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// [`CODE_GRAPH_DB_REL`] as a path, one segment at a time, so the separator is the platform's
/// (test stand-in, like the constant).
///
/// `repo.join(CODE_GRAPH_DB_REL)` looks like it does this and does not: `join` appends the argument
/// as a SINGLE component and leaves its `/` untouched, so on Windows it yields
/// `C:\repo\.codegraph/estate.db` — mixed separators, unequal to the `C:\repo\.codegraph\estate.db`
/// that crew's Node-side `join` produces for the same repo. Both open the same file, and every
/// comparison between them is false. The first cut of the FINDING-069 fix had exactly this bug,
/// with a doc comment asserting the opposite; Windows CI caught it and macOS/Linux could not have.
#[cfg(test)]
pub(crate) fn code_graph_rel() -> PathBuf {
    CODE_GRAPH_DB_REL.split('/').collect()
}

/// Refuse links at the repo graph's key directory, database, writer lock (itself a SQLite database)
/// and both databases' sidecars so readers and writers cannot follow them into other files.
/// Missing paths are allowed.
fn refuse_linked_graph(db: &Path) -> std::io::Result<()> {
    let siblings = [
        ".writer.lock",
        ".writer.lock-journal",
        ".writer.lock-wal",
        ".writer.lock-shm",
        "-wal",
        "-shm",
        "-journal",
    ]
    .map(|suffix| {
        let mut path = db.as_os_str().to_os_string();
        path.push(suffix);
        PathBuf::from(path)
    });
    for path in db
        .parent()
        .into_iter()
        .chain(std::iter::once(db))
        .chain(siblings.iter().map(PathBuf::as_path))
    {
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("refusing symlinked repo graph path: {}", path.display()),
                ));
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// A repo's code-graph path, resolved for a WRITER, with its key directory created.
///
/// Separate from [`existing_code_graph`] on purpose. This one is allowed to bring the directory into
/// existence; the read side is not. Collapsing them is what made FINDING-069 undetectable: the
/// consumer called this, `create_dir_all` succeeded, and it returned a path to a database that had
/// never been indexed — so "no graph" and "graph right here" were the same value.
///
/// Always under the live root (module ADR): a repo carrying an in-tree `.codegraph/` still mints
/// here, never refreshes the in-tree file. An error when no root resolves — never a fallback into
/// the working tree.
pub(crate) fn code_graph_path_for_write(id: &GraphId) -> std::io::Result<PathBuf> {
    code_graph_path_for_write_at(id, repo_graph_root().as_deref())
}

/// [`code_graph_path_for_write`] with the root injected (pure apart from the `create_dir_all`;
/// tests drive it at a scratch root so nothing touches a real home).
fn code_graph_path_for_write_at(id: &GraphId, root: Option<&Path>) -> std::io::Result<PathBuf> {
    // A team graph is a schema: no directory to make, no link to refuse (estate's writable open
    // creates the schema).
    if let Some(team) = team_graph(id) {
        return team
            .map(PathBuf::from)
            .map_err(|gap| std::io::Error::new(std::io::ErrorKind::NotFound, gap.message));
    }
    let key = id.key.as_str();
    let graph = resolved_code_graph_db_at(id, root).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!(
                "no repo-graph root resolves for graph key {key}: set {REPO_GRAPH_ROOT_ENV}, run \
                 under a daemon (the root is <state home>/{REPO_GRAPHS_DIRNAME}), or set HOME \
                 (USERPROFILE on Windows) — a graph is never minted inside the working tree"
            ),
        )
    })?;
    if let Some(parent) = graph.parent() {
        std::fs::create_dir_all(parent)?;
    }
    refuse_linked_graph(&graph)?;
    Ok(graph)
}

/// A repo's code graph if it has actually been indexed — `None` when the file is not under the
/// live root (module ADR). An in-tree `<repo>/.codegraph/estate.db` is NOT a graph this engine
/// will read.
///
/// Creates nothing. A consumer choosing a store to hand a governed worker must treat `None` as "no
/// graph, ship no estate MCP" and never as license to substitute the operational store, which is the
/// store a worker can delete (FINDING-067).
pub(crate) fn existing_code_graph(id: &GraphId) -> Option<PathBuf> {
    existing_code_graph_at(id, repo_graph_root().as_deref())
}

/// (core#2173) `id`'s team graph if it has been indexed, in one fallible lookup: `None` in local
/// mode or for a repo with no team graph; `Some(Ok(None))` for a graph never indexed;
/// `Some(Err)` when it cannot be read (a connection, password or build failure), which D8 and the
/// checkout re-index fail on instead of reading "never indexed".
fn indexed_team_graph(id: &GraphId) -> Option<Result<Option<PathBuf>, String>> {
    let spec = team_graph(id)?.ok()?;
    let unreadable = |e: &dyn std::fmt::Display| format!("the team graph could not be read: {e:#}");
    Some(
        match wicked_apps_core::open_graph_ro_if_indexed(&spec) {
            Ok(Some(store)) => store.repo_info().map_err(|e| unreadable(&e)),
            Ok(None) => Ok(None),
            Err(e) => Err(unreadable(&e)),
        }
        .map(|info| info.map(|_| PathBuf::from(&spec))),
    )
}

/// [`existing_code_graph`] with the root injected — the pure core tests drive.
/// A team graph exists when its schema opens read-only and holds an indexed repo.
fn existing_code_graph_at(id: &GraphId, root: Option<&Path>) -> Option<PathBuf> {
    if team_graph(id).is_some() {
        return indexed_team_graph(id).and_then(|found| found.ok().flatten());
    }
    resolved_code_graph_db_at(id, root).filter(|g| {
        refuse_linked_graph(g).is_ok() && std::fs::symlink_metadata(g).is_ok_and(|m| m.is_file())
    })
}

// ── one-time migration from the estate home (core#406) ──────────────────────────────────────────

/// What the boot-time migration did for one registered repo. Repos with nothing to migrate (no
/// legacy graph, or a graph already under the live root) produce no entry — the common case, and
/// silent on purpose: this runs on every boot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GraphMigration {
    /// The legacy graph was copied to the live root. The source is left in place.
    Copied {
        repo_id: String,
        from: PathBuf,
        to: PathBuf,
    },
    /// The copy failed; the partial destination was removed, so the repo re-indexes at its next
    /// onboarding rather than reading a torn database. The source is untouched.
    Failed {
        repo_id: String,
        from: PathBuf,
        to: PathBuf,
        error: String,
    },
    /// Not attempted this boot: the overall boot migration budget was already spent on the repos
    /// before it. Nothing was touched; the next boot re-takes the decision and copies it.
    Deferred {
        repo_id: String,
        from: PathBuf,
        to: PathBuf,
        budget: std::time::Duration,
    },
}

impl GraphMigration {
    /// The one-line operator notice the actor logs.
    pub(crate) fn notice(&self) -> String {
        match self {
            GraphMigration::Copied { repo_id, from, to } => format!(
                "wicked-core: migrated repo `{repo_id}`'s code graph {} -> {} (core#406: repo \
                 graphs live under the daemon state home); the old copy is left in place — remove \
                 the old `{LEGACY_ESTATE_HOME_DIRNAME}/{REPO_GRAPHS_DIRNAME}` directory once this \
                 daemon is verified",
                from.display(),
                to.display()
            ),
            GraphMigration::Failed {
                repo_id,
                from,
                to,
                error,
            } => format!(
                "wicked-core: could not migrate repo `{repo_id}`'s code graph {} -> {}: {error}; \
                 the old copy is untouched and the repo will re-index at its next onboarding",
                from.display(),
                to.display()
            ),
            GraphMigration::Deferred {
                repo_id,
                from,
                to,
                budget,
            } => format!(
                "wicked-core: deferred migrating repo `{repo_id}`'s code graph {} -> {}: this \
                 boot's migration budget ({} s across all repos) is spent; nothing was touched and \
                 the copy is retried at the next boot (or re-run onboarding to index it now)",
                from.display(),
                to.display(),
                budget.as_secs()
            ),
        }
    }
}

/// Bring every registered repo's graph from the pre-core#406 estate home under the live root —
/// ONCE (a destination that exists is never touched), through SQLite's online-backup API, leaving
/// the source in place (module ADR). `repos` is `(repo id, repo root, graph key)` per registration;
/// the root of the calling thread ([`repo_graph_root`]) is the destination.
pub(crate) fn migrate_legacy_repo_graphs<'a>(
    repos: impl IntoIterator<Item = (&'a str, &'a Path, &'a str)>,
) -> Vec<GraphMigration> {
    match (repo_graph_root(), legacy_repo_graph_root()) {
        (Some(root), Some(legacy)) => {
            migrate_legacy_repo_graphs_at(repos, &root, &legacy, BOOT_MIGRATION_BUDGET)
        }
        _ => Vec::new(),
    }
}

/// The OVERALL wall clock one boot may spend migrating, across every registered repo. The per-copy
/// [`StepBudget::BOOT`] bounds one graph at 60 s; with many stale or locked legacy graphs those
/// limits add up, and a daemon must not stay unavailable for N × 60 s. Once the budget is spent
/// the remaining repos are DEFERRED — reported, untouched, and copied on the next boot (the
/// decision is re-taken every boot, so nothing is lost, only delayed).
const BOOT_MIGRATION_BUDGET: std::time::Duration = std::time::Duration::from_secs(300);

/// [`migrate_legacy_repo_graphs`] with both roots and the overall budget injected — pure apart
/// from the copies.
fn migrate_legacy_repo_graphs_at<'a>(
    repos: impl IntoIterator<Item = (&'a str, &'a Path, &'a str)>,
    root: &Path,
    legacy_root: &Path,
    budget: std::time::Duration,
) -> Vec<GraphMigration> {
    // The override can name the legacy directory itself (an operator who pinned it); then there
    // is nothing to move and copying a graph onto itself would be the one way to corrupt it.
    if same_root(root, legacy_root) {
        return Vec::new();
    }
    let started = std::time::Instant::now();
    let mut out = Vec::new();
    for (repo_id, repo, key) in repos {
        let from = repo_graph_db_at(legacy_root, &legacy_repo_graph_key(repo));
        let to = repo_graph_db_at(root, key);
        // A boot killed mid-copy leaves `estate.db.migrating-<pid>` beside — never AT — the
        // served path; sweep it before deciding, so the copy below starts clean.
        if let Some(key_dir) = to.parent() {
            sweep_stray_migrations(key_dir);
        }
        if to.exists() || !from.is_file() {
            continue;
        }
        let remaining = budget.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            out.push(GraphMigration::Deferred {
                repo_id: repo_id.to_string(),
                from,
                to,
                budget,
            });
            continue;
        }
        // The boot budget is a TRUE bound: a copy that starts with less than the per-copy 60 s
        // left gets only what remains, so N copies can never add up past `budget` (+ one step).
        let step_budget = StepBudget {
            max_wall: StepBudget::BOOT.max_wall.min(remaining),
            ..StepBudget::BOOT
        };
        out.push(match copy_sqlite_db(&from, &to, &step_budget) {
            // The live graph appeared while the copy ran (the no-replace install refused to
            // clobber it): nothing to report — it is exactly the "destination exists" skip above,
            // decided a few seconds later.
            Ok(Install::LiveGraphWon) => continue,
            Ok(Install::Installed) => GraphMigration::Copied {
                repo_id: repo_id.to_string(),
                from,
                to,
            },
            Err(error) => {
                // The temp is already gone (`copy_sqlite_db` removes it on every error); take the
                // key dir with it when the failed copy was the only thing in it, so a repo that
                // never had a graph under the root is left exactly as it was found.
                if let Some(dir) = to.parent() {
                    let _ = std::fs::remove_dir(dir);
                }
                GraphMigration::Failed {
                    repo_id: repo_id.to_string(),
                    from,
                    to,
                    error,
                }
            }
        });
    }
    out
}

/// The infix of a migration's temp sibling: `estate.db.migrating-<pid>`, in the key dir. Not
/// `estate.db`, so nothing the resolver serves (`is_file` on `estate.db`) ever names a copy in
/// flight; not a `-wal`/`-shm` spelling, so SQLite never mistakes it for a sidecar.
const MIGRATING_INFIX: &str = ".migrating-";

/// Remove every `estate.db.migrating-*` a crashed boot left in `key_dir` (nothing else — a key
/// dir holds the live db and its WAL siblings, which are never touched here).
fn sweep_stray_migrations(key_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(key_dir) else {
        return;
    };
    let prefix = format!("{CODE_GRAPH_DB_FILE}{MIGRATING_INFIX}");
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(&prefix))
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Whether two roots name the same directory, by canonical spelling when both exist and by
/// lexical equality otherwise.
fn same_root(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// How much work one backup may do before it is declared failed (fail closed, never a boot that
/// hangs): SQLite RESTARTS an online backup whenever another connection writes the source, so a
/// still-running pre-upgrade indexer can keep `More` coming forever — hence the wall clock and the
/// step cap on top of the locked-source cap.
struct StepBudget {
    /// Pages copied per `step`.
    pages_per_step: std::ffi::c_int,
    /// Total `step` calls (any result) before giving up.
    max_steps: u32,
    /// Consecutive-or-not `Busy`/`Locked` results before giving up (each sleeps 25 ms).
    max_locked_steps: u32,
    /// Wall clock for the whole copy.
    max_wall: std::time::Duration,
}

impl StepBudget {
    /// The boot-time budget: 256 pages a step, ~5 s of a locked source, and the 60 s WALL CLOCK
    /// as the real bound. The step cap is a backstop far above any legacy graph's size (50 000 ×
    /// 256 pages ≈ 50 GB at 4 KiB pages) — it exists so a backup that a live writer keeps
    /// restarting cannot spin past the wall clock unnoticed, never to fail a large graph that the
    /// clock would have allowed (independent review R2).
    const BOOT: StepBudget = StepBudget {
        pages_per_step: 256,
        max_steps: 50_000,
        max_locked_steps: 200,
        max_wall: std::time::Duration::from_secs(60),
    };
}

/// How a completed copy was installed at the served path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Install {
    /// The temp became `estate.db`.
    Installed,
    /// `estate.db` appeared while the copy ran; the live graph wins and the temp was discarded.
    LiveGraphWon,
}

/// Install a completed temp at `to` WITHOUT ever replacing an existing file: `hard_link` fails
/// with `AlreadyExists` on every platform when `to` is already there (a `rename` would silently
/// replace it on Unix), so a graph that appeared between the `exists()` check and the install —
/// an indexer racing the boot — is never clobbered; the live graph wins and the temp goes. The
/// temp is removed on every path.
fn install_completed_temp(tmp: &Path, to: &Path) -> Result<Install, String> {
    let linked = std::fs::hard_link(tmp, to);
    let _ = std::fs::remove_file(tmp);
    match linked {
        Ok(()) => Ok(Install::Installed),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(Install::LiveGraphWon),
        Err(e) => Err(format!(
            "install {} -> {}: {e}",
            tmp.display(),
            to.display()
        )),
    }
}

/// The temp sibling [`copy_sqlite_db`] writes before it installs `to`: `<to>.migrating-<pid>`. For
/// the boot migration that is `estate.db.migrating-<pid>`, which [`sweep_stray_migrations`] owns;
/// for a base snapshot it is `estate.db.at-<commit>.db.migrating-<pid>`, which the snapshot sweep
/// owns (core#2093: under the migration's name, a dead copy was collected by neither).
fn copy_temp(to: &Path) -> Option<PathBuf> {
    let name = to.file_name()?.to_str()?;
    Some(to.with_file_name(format!("{name}{MIGRATING_INFIX}{}", std::process::id())))
}

/// Copy one SQLite database `from` → `to` with the online-backup API: a page-consistent snapshot
/// even of a WAL-mode db another process still has open, which a byte copy of `estate.db` +
/// `-wal` + `-shm` is not. CRASH-SAFE: the backup is written to a temp sibling
/// (`<to>.migrating-<pid>`) and installed at `to` only after `StepResult::Done`, with a
/// NO-REPLACE install ([`install_completed_temp`]) so an existing `to` is never clobbered. `to`'s
/// directory is created. Every error path removes the temp; the budget bounds the copy.
fn copy_sqlite_db(from: &Path, to: &Path, budget: &StepBudget) -> Result<Install, String> {
    use rusqlite::{backup::Backup, backup::StepResult, Connection, OpenFlags};
    let dir = to
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", to.display()))?;
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let tmp = copy_temp(to).ok_or_else(|| format!("{} has no file name", to.display()))?;
    let _ = std::fs::remove_file(&tmp);
    let result = (|| -> Result<Install, String> {
        let src = Connection::open_with_flags(
            from,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| format!("open source {}: {e}", from.display()))?;
        let mut dst = Connection::open(&tmp)
            .map_err(|e| format!("create destination {}: {e}", tmp.display()))?;
        {
            let backup = Backup::new(&src, &mut dst).map_err(|e| format!("start backup: {e}"))?;
            let started = std::time::Instant::now();
            let mut steps = 0u32;
            let mut locked_steps = 0u32;
            loop {
                if started.elapsed() > budget.max_wall {
                    return Err(format!(
                        "backup exceeded its wall clock ({} s)",
                        budget.max_wall.as_secs()
                    ));
                }
                steps += 1;
                if steps > budget.max_steps {
                    return Err(format!(
                        "backup exceeded its step budget ({} steps of {} pages)",
                        budget.max_steps, budget.pages_per_step
                    ));
                }
                match backup
                    .step(budget.pages_per_step)
                    .map_err(|e| format!("backup step: {e}"))?
                {
                    StepResult::Done => break,
                    StepResult::More => {}
                    StepResult::Busy | StepResult::Locked => {
                        locked_steps += 1;
                        if locked_steps > budget.max_locked_steps {
                            return Err("source database stayed locked".to_string());
                        }
                        std::thread::sleep(std::time::Duration::from_millis(25));
                    }
                    // `StepResult` is `#[non_exhaustive]`: a variant this rusqlite does not know
                    // is not a copy we can vouch for — fail closed.
                    other => return Err(format!("unexpected backup step result: {other:?}")),
                }
            }
        }
        // Both connections closed before the install: a WAL-mode `tmp` with an open connection
        // still has `-wal`/`-shm` siblings, and linking under an open handle is not portable.
        drop(dst);
        drop(src);
        install_completed_temp(&tmp, to)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// How long a launch waits for its repo graph to be re-indexed at the run's base (D8), and how long
/// a checkout re-index may run: the tree's [`crate::index_budget`] (wicked-crew#1481), sized from its
/// file count when an index is about to run. `Some(bound)` fixes it instead (tests).
pub(crate) type IndexBound = Option<std::time::Duration>;

fn budget_for(tree: &Path, fixed: IndexBound) -> crate::index_budget::IndexBudget {
    match fixed {
        Some(bound) => crate::index_budget::IndexBudget::fixed(bound),
        None => crate::index_budget::index_budget(tree),
    }
}

/// One base re-index at a time in this process: two launches on one repo never write its graph at
/// once, and concurrent indexers never stack up on the host.
static BASE_INDEX_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// core#2173 (coord ruling 2, review r2): a writer of `id`'s TEAM graph takes the graph's lock on
/// the team store first (it holds every other daemon off: [`BASE_INDEX_LOCK`] holds one process),
/// before it looks the graph up and before [`BASE_INDEX_LOCK`], so a wait on another daemon never
/// stalls this daemon's other repos. `Ok(None)` for a file graph or a repo with no team graph.
fn lock_team_graph_of(id: &GraphId) -> Result<Option<wicked_apps_core::TeamGraphLock>, String> {
    match team_graph(id) {
        Some(Ok(spec)) => wicked_apps_core::lock_team_graph(&spec).map_err(|e| format!("{e:#}")),
        _ => Ok(None),
    }
}

/// Mapping consumers hold one graph at their base for the lifetime of the run.
type GraphLeases = HashMap<PathBuf, BTreeMap<String, Option<String>>>;
static GRAPH_LEASES: LazyLock<Mutex<GraphLeases>> = LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) fn lease_graph(db: &Path, run_id: &str, base: Option<&str>) {
    GRAPH_LEASES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(db.to_path_buf())
        .or_default()
        .insert(run_id.to_string(), base.map(str::to_string));
}

/// A run's hold on its TEAM graph: the graph's spec, the base it holds it at, and the lock.
struct TeamLease {
    spec: String,
    base: String,
    held: wicked_apps_core::TeamGraphLock,
}

/// One run's [`TeamLease`], shared out of [`TEAM_LEASES`] so a check asks the store with only
/// that run's lease locked (coord R-B r2 fold, F3): a slow store never holds another run's check
/// or a release behind it. A released lease drops its lock when the last check on it ends.
type SharedLease = std::sync::Arc<Mutex<TeamLease>>;

/// core#2173 (coord ruling on round 2): each leased run's hold on its TEAM graph at its base, seen
/// by every daemon ([`wicked_apps_core::lease_team_graph`]); dropped by [`release_graph_lease`].
/// Its lock is only ever held to look a lease up, add or remove one, never across store I/O.
static TEAM_LEASES: LazyLock<Mutex<HashMap<String, SharedLease>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The run's lease, if it has one (the map's lock is held for the lookup only).
fn run_lease(run_id: &str) -> Option<SharedLease> {
    TEAM_LEASES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(run_id)
        .cloned()
}

/// Whether `run_id` holds a lease on a TEAM graph (live or not).
pub(crate) fn holds_team_lease(run_id: &str) -> bool {
    run_lease(run_id).is_some()
}

/// Drop `run_id`'s lease if it is still `lease` (a re-lease meanwhile is kept). The lock closes
/// after the map's lock is released.
fn forget_team_lease(run_id: &str, lease: &SharedLease) {
    let gone = {
        let mut leases = TEAM_LEASES.lock().unwrap_or_else(|e| e.into_inner());
        match leases.get(run_id) {
            Some(now) if std::sync::Arc::ptr_eq(now, lease) => leases.remove(run_id),
            _ => None,
        }
    };
    drop(gone);
}

/// The commit a team graph's provenance names, `None` for a graph never indexed or with none.
fn team_graph_commit(spec: &str) -> Result<Option<String>, String> {
    let unreadable = |e: &dyn std::fmt::Display| format!("the team graph could not be read: {e:#}");
    match wicked_apps_core::open_graph_ro_if_indexed(spec) {
        Ok(Some(store)) => Ok(store
            .repo_info()
            .map_err(|e| unreadable(&e))?
            .and_then(|i| i.commit)),
        Ok(None) => Ok(None),
        Err(e) => Err(unreadable(&e)),
    }
}

/// How long each statement of a lease check's provenance read may run on the server
/// (coord R-B r2 fold, F3; core#2182: `statement_timeout`, so the read itself ends).
const LEASE_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// core#2182 (coord condition B): how many bounded provenance reads run at once.
const LEASE_READ_SLOTS: usize = 2;

/// A read slot held this long no longer counts against [`LEASE_READ_SLOTS`]: its read is stuck on
/// a connection that never answers (each statement ends on the server well before), and it must
/// not hold every later check off for good.
const LEASE_READ_STALE: std::time::Duration = std::time::Duration::from_secs(60);

/// The read slots in use (each with when it was taken), and the wake-up for a read waiting for one.
static LEASE_READS: LazyLock<(Mutex<HashMap<u64, std::time::Instant>>, std::sync::Condvar)> =
    LazyLock::new(|| (Mutex::new(HashMap::new()), std::sync::Condvar::new()));

/// The next read slot's id.
static LEASE_READ_IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// One of the [`LEASE_READ_SLOTS`]; held for a read's life, freed on drop.
struct LeaseReadSlot(u64);

impl Drop for LeaseReadSlot {
    fn drop(&mut self) {
        let mut held = LEASE_READS.0.lock().unwrap_or_else(|e| e.into_inner());
        held.remove(&self.0);
        LEASE_READS.1.notify_all();
    }
}

/// A read slot, waiting at most `wait` for one; `None` when none freed in time.
fn lease_read_slot(wait: std::time::Duration) -> Option<LeaseReadSlot> {
    let deadline = std::time::Instant::now() + wait;
    let mut held = LEASE_READS.0.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let live = held
            .values()
            .filter(|t| t.elapsed() < LEASE_READ_STALE)
            .count();
        if live < LEASE_READ_SLOTS {
            let id = LEASE_READ_IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            held.insert(id, std::time::Instant::now());
            return Some(LeaseReadSlot(id));
        }
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return None;
        }
        // Woken by a freed slot; asked again at least every second, as a stuck one ages out.
        held = LEASE_READS
            .1
            .wait_timeout(held, left.min(std::time::Duration::from_secs(1)))
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

/// How long a lease check waits for its read's thread: past [`LEASE_READ_TIMEOUT`], so a store that
/// answers nothing is refused here while the thread's own statement still ends on the server.
const LEASE_READ_WAIT: std::time::Duration = std::time::Duration::from_secs(12);

/// The least time a read needs left on its check to start (a read that got its slot later is not
/// started: its answer would come after the check gave up).
const LEASE_READ_MIN_LEFT: std::time::Duration = std::time::Duration::from_secs(1);

/// core#2173 (coord R-B r2 fold, F1): `Ok` when the team graph `spec` stands at `base` as a base
/// ([`crate::review_scale::graph_age`] is `Current`). A graph at `base` marked not-a-base (an
/// index that did not finish, a re-index from a dirty tree) is refused like one at another commit.
/// The read runs on a thread of its own, through one of [`LEASE_READ_SLOTS`] (waited for within
/// the check's time), each statement bounded on the server by [`LEASE_READ_TIMEOUT`] (core#2182),
/// and is given up after [`LEASE_READ_WAIT`] (F3): a store that does not answer is a refusal. A
/// read given up on keeps its slot and its connection until its statements end on the server; a
/// read stuck on a connection that never answers stops counting against the slots after
/// [`LEASE_READ_STALE`] (its connection is then bounded only by the read pool's size).
fn graph_at_lease_base(run_id: &str, spec: &str, base: &str) -> Result<(), String> {
    use crate::review_scale::GraphAge;
    let short = |c: &str| c.get(..12).unwrap_or(c).to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    let (spec_owned, base_owned) = (spec.to_string(), base.to_string());
    let deadline = std::time::Instant::now() + LEASE_READ_WAIT;
    std::thread::Builder::new()
        .name("team-lease-read".into())
        .spawn(move || {
            // coord condition B: at most LEASE_READ_SLOTS reads counted at once, within the
            // check's own time, leaving the read enough of it to start.
            let left = || deadline.saturating_duration_since(std::time::Instant::now());
            let Some(_slot) = lease_read_slot(left().saturating_sub(LEASE_READ_MIN_LEFT)) else {
                let _ = tx.send(Err("no read slot freed in time".to_string()));
                return;
            };
            if left() < LEASE_READ_MIN_LEFT {
                let _ = tx.send(Err("no read slot freed in time".to_string()));
                return;
            }
            let age = match wicked_apps_core::open_graph_ro_if_indexed_within(
                &spec_owned,
                LEASE_READ_TIMEOUT,
            ) {
                Ok(Some(store)) => Ok(crate::review_scale::graph_age(&store, &base_owned)),
                Ok(None) => Ok(GraphAge::Missing("it was never indexed".into())),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(age);
        })
        .map_err(|e| format!("run {run_id}'s team graph could not be read: {e}"))?;
    let age = rx
        .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
        .unwrap_or_else(|_| {
            Err(format!(
                "the store did not answer within {} s",
                LEASE_READ_WAIT.as_secs()
            ))
        });
    match age.map_err(|e| format!("run {run_id}'s team graph could not be read: {e}"))? {
        GraphAge::Current => Ok(()),
        GraphAge::Dirty { .. } => Err(format!(
            "run {run_id}'s team graph at its base {} is marked not-a-base (an index that did not \
             finish, or one from a dirty tree): this or another daemon wrote it",
            short(base)
        )),
        GraphAge::Stale { indexed, .. } => Err(format!(
            "run {run_id}'s team graph is at {}, not its base {}: this or another daemon moved it",
            short(&indexed),
            short(base)
        )),
        GraphAge::Missing(why) => Err(format!(
            "run {run_id}'s team graph is not at its base {}: {why}",
            short(base)
        )),
    }
}

/// core#2182: why a [`retake_team_graph`] re-take did not hold the graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LeaseRefusal {
    /// A writer (this daemon's or another's: a bound Tool step, a base index) holds the graph's
    /// write lock right now. Not a refusal of the run: the re-take waits for it.
    Busy,
    /// The run must not map the graph: it moved off the base, it is dirty, or it cannot be read.
    Refused(String),
}

impl LeaseRefusal {
    fn message(self, run_id: &str, base: &str) -> String {
        match self {
            LeaseRefusal::Busy => format!(
                "run {run_id}'s team graph is being written by this or another daemon right now, \
                 so its hold at its base {} is not taken yet",
                base.get(..12).unwrap_or(base)
            ),
            LeaseRefusal::Refused(why) => why,
        }
    }
}

/// core#2182: a dispatch parked while its run waits for its lease: the unit, and the run's cursor
/// and attempt when it was parked (a run that moved on since dispatches on its own path).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ParkedDispatch {
    pub(crate) unit_ix: usize,
    pub(crate) cursor: usize,
    pub(crate) attempt: u32,
}

/// core#2182: one run's lease re-take waiting for a writer to release the graph's write lock.
struct LeaseWait {
    /// This wait's generation. A wait the run gave up (its release) and one begun after it (a
    /// resume) are told apart, so the old one never takes a lease or settles the run.
    generation: u64,
    /// The dispatch the run would have made next, parked until the wait settles.
    parked: Option<ParkedDispatch>,
}

/// core#2182: the runs whose lease re-take waits ([`begin_team_lease_wait`]). A run leaves it when
/// its wait settles on the actor ([`settle_team_lease_wait`]) or its leases are released
/// ([`release_graph_lease`]), which also drops its parked unit. Locked before [`TEAM_LEASES`]
/// when both are held, and never across store I/O.
static TEAM_LEASE_WAITS: LazyLock<Mutex<HashMap<String, LeaseWait>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The next wait's generation (0 is never one).
static LEASE_WAIT_GENERATIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn lease_waits() -> std::sync::MutexGuard<'static, HashMap<String, LeaseWait>> {
    TEAM_LEASE_WAITS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Begin `run_id`'s wait: its generation, `None` when the run already waits (one wait per run).
pub(crate) fn begin_team_lease_wait(run_id: &str) -> Option<u64> {
    let mut waits = lease_waits();
    if waits.contains_key(run_id) {
        return None;
    }
    let generation = LEASE_WAIT_GENERATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    waits.insert(
        run_id.to_string(),
        LeaseWait {
            generation,
            parked: None,
        },
    );
    Some(generation)
}

/// Whether `run_id`'s lease re-take waits for the graph's write lock (a unit dispatched meanwhile
/// is parked: [`park_for_team_lease`]).
#[cfg(all(test, unix, feature = "postgres"))]
pub(crate) fn team_lease_pending(run_id: &str) -> bool {
    lease_waits().contains_key(run_id)
}

/// Whether wait `generation` is still `run_id`'s wait.
pub(crate) fn team_lease_wait_current(run_id: &str, generation: u64) -> bool {
    lease_waits()
        .get(run_id)
        .is_some_and(|w| w.generation == generation)
}

/// Park `run_id`'s `dispatch` on its wait; `false` when the run does not wait.
pub(crate) fn park_for_team_lease(run_id: &str, dispatch: ParkedDispatch) -> bool {
    match lease_waits().get_mut(run_id) {
        Some(wait) => {
            wait.parked = Some(dispatch);
            true
        }
        None => false,
    }
}

/// Settle `run_id`'s wait `generation` (on the actor thread): `Some(parked unit)` when it is the
/// run's wait, which ends here; `None` for a wait the run gave up (a stale settle, ignored).
pub(crate) fn settle_team_lease_wait(
    run_id: &str,
    generation: u64,
) -> Option<Option<ParkedDispatch>> {
    let mut waits = lease_waits();
    if !waits
        .get(run_id)
        .is_some_and(|w| w.generation == generation)
    {
        return None;
    }
    waits.remove(run_id).map(|w| w.parked)
}

/// `run_id`'s wait ends, whatever its generation, and its parked unit goes: the wait's thread
/// leaves the lock's queue at its next poll, and takes no lease.
fn end_team_lease_wait(run_id: &str) {
    lease_waits().remove(run_id);
}

/// The runs waiting now (a shutting-down engine ends the waits of its own runs).
pub(crate) fn team_lease_waiting_runs() -> Vec<String> {
    lease_waits().keys().cloned().collect()
}

/// Wait `generation` could not reach its actor (the engine is gone): it ends, and a lease it took
/// goes with it. Nothing changes when the run's wait is another one by now.
pub(crate) fn abandon_team_lease_wait(run_id: &str, generation: u64) {
    let gone = {
        let mut waits = lease_waits();
        if !waits
            .get(run_id)
            .is_some_and(|w| w.generation == generation)
        {
            return;
        }
        waits.remove(run_id);
        TEAM_LEASES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(run_id)
    };
    drop(gone);
}

/// How often a waiting re-take asks whether its run still waits for it.
pub(crate) const LEASE_WAIT_POLL: std::time::Duration = std::time::Duration::from_secs(1);

/// How a [`wait_team_lease`] ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LeaseWaitEnd {
    /// The run holds its lease at its base again.
    Held,
    /// The run's wait ended (its release, a newer wait, or `keep_waiting` said stop): no lease
    /// was taken, and nothing is settled.
    Ended,
    /// The run must not map the graph: it moved, is dirty, or cannot be held or read.
    Refused(String),
}

/// core#2182: [`retake_team_graph`]'s re-take for wait `generation`, off the actor thread: one
/// request in the graph's write lock queue for the whole wait (so a writer that comes later never
/// goes ahead of it), asking every [`LEASE_WAIT_POLL`] whether the wait is still the run's and
/// `keep_waiting`; then the re-take under that lock, so an index in progress is never read. The
/// lease is kept only while the wait is still the run's ([`release_graph_lease`] in between drops
/// it).
pub(crate) fn wait_team_lease(
    db: &Path,
    run_id: &str,
    base: &str,
    generation: u64,
    mut keep_waiting: impl FnMut() -> bool,
) -> LeaseWaitEnd {
    let spec = db.to_string_lossy().into_owned();
    let writer = match wicked_apps_core::lock_team_graph_until(&spec, LEASE_WAIT_POLL, || {
        team_lease_wait_current(run_id, generation) && keep_waiting()
    }) {
        Ok(Some(writer)) => writer,
        Ok(None) => return LeaseWaitEnd::Ended,
        Err(e) => {
            return LeaseWaitEnd::Refused(format!(
                "run {run_id} could not hold its team graph: {e:#}"
            ))
        }
    };
    if !team_lease_wait_current(run_id, generation) {
        return LeaseWaitEnd::Ended;
    }
    let held = lease_team_graph_with(db, run_id, base, true, Some(generation));
    drop(writer);
    match held {
        Ok(true) => LeaseWaitEnd::Held,
        Ok(false) => LeaseWaitEnd::Ended,
        Err(e) => LeaseWaitEnd::Refused(e.message(run_id, base)),
    }
}

/// [`lease_graph`] on a TEAM graph, seen by every daemon: the run holds `db` at `base` until its
/// release. A no-op for a file graph.
///
/// core#2173 (coord R-B r1, W20): a leased run only ever reads its base's graph, through every
/// transition. A run that already holds `db` at `base` keeps that hold (a re-lease at WorktreeReady,
/// at boot or on resume has no gap another daemon's move could use). Any other hold is taken
/// first and the old one dropped after it. The hold is kept only when the graph stands at `base`
/// while it is held: once held, no daemon can move the graph off `base`, so a graph found at
/// `base` stays there for the run.
///
/// core#2173 (coord R-B r2 and its fold, W20, F1): a hold the run already has is kept only while
/// the server still grants it to the run's session ([`wicked_apps_core::TeamGraphLock::is_live`])
/// and the graph is `Current` at `base`. A hold the server ended (a restart, a terminated or
/// dropped session) is taken again under the graph's write lock, so an index in progress (estate
/// records the new provenance before it rewrites the rows) is never read. Here the write lock is
/// only tried: a writer holding it right now (this daemon's or another's) is
/// [`LeaseRefusal::Busy`], and the actor waits for it off its thread ([`wait_team_lease`],
/// core#2182) instead of refusing the run.
///
/// [`LeaseRefusal::Refused`] when the hold cannot be taken (the store is out of reach, or a mover
/// holds the base) or the graph does not stand at `base` (it moved, or was written from a dirty
/// tree, while the run held nothing): the run must not map it.
pub(crate) fn retake_team_graph(db: &Path, run_id: &str, base: &str) -> Result<(), LeaseRefusal> {
    lease_team_graph_with(db, run_id, base, false, None).map(|_| ())
}

/// [`retake_team_graph`] by a writer that holds the graph's write lock already (D8's base index).
fn lease_team_graph_under_write_lock(db: &Path, run_id: &str, base: &str) -> Result<(), String> {
    lease_team_graph_with(db, run_id, base, true, None)
        .map(|_| ())
        .map_err(|e| e.message(run_id, base))
}

/// The re-take itself. With `wait` (a [`wait_team_lease`]'s generation), the new hold is kept
/// only while that wait is still the run's, checked as it is put in place: `Ok(false)` when it is
/// not (the hold is dropped).
fn lease_team_graph_with(
    db: &Path,
    run_id: &str,
    base: &str,
    write_locked: bool,
    wait: Option<u64>,
) -> Result<bool, LeaseRefusal> {
    let refused = LeaseRefusal::Refused;
    if !is_team_graph(db) {
        return Ok(true);
    }
    let spec = db.to_string_lossy().into_owned();
    if let Some(shared) = run_lease(run_id) {
        let mut lease = shared.lock().unwrap_or_else(|e| e.into_inner());
        if lease.spec == spec && lease.base == base && lease.held.is_live() {
            let at_base = graph_at_lease_base(run_id, &spec, base);
            drop(lease);
            if at_base.is_err() {
                forget_team_lease(run_id, &shared);
            }
            return at_base.map(|_| true).map_err(refused);
        }
    }
    let short = |c: &str| c.get(..12).unwrap_or(c).to_string();
    let _writer = if write_locked {
        None
    } else {
        match wicked_apps_core::try_lock_team_graph(&spec) {
            Ok(Some(writer)) => Some(writer),
            Ok(None) => return Err(LeaseRefusal::Busy),
            Err(e) => {
                return Err(refused(format!(
                    "run {run_id} could not hold its team graph: {e:#}"
                )))
            }
        }
    };
    let held = match wicked_apps_core::lease_team_graph(&spec, base) {
        Ok(Some(held)) => held,
        Ok(None) => {
            return Err(refused(format!(
                "run {run_id}'s team graph is being moved off its base {} by this or another \
                 daemon",
                short(base)
            )))
        }
        Err(e) => {
            return Err(refused(format!(
                "run {run_id} could not hold its team graph: {e:#}"
            )))
        }
    };
    // core#2182: a wait the run gave up reads nothing more under the write lock.
    if wait.is_some_and(|generation| !team_lease_wait_current(run_id, generation)) {
        drop(held);
        return Ok(false);
    }
    graph_at_lease_base(run_id, &spec, base).map_err(refused)?;
    #[cfg(test)]
    if let Some(hook) = BEFORE_LEASE_PUBLISHED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        hook();
    }
    // core#2182: a wait's hold goes in only while the wait is still the run's; the waits' lock is
    // held until it is in, so a release in between finds it and drops it.
    let waits = wait.map(|_| lease_waits());
    let still_waiting = match (wait, &waits) {
        (Some(generation), Some(map)) => {
            map.get(run_id).is_some_and(|w| w.generation == generation)
        }
        _ => true,
    };
    if !still_waiting {
        drop(waits);
        drop(held);
        return Ok(false);
    }
    // The new hold is in place before the old one (if any) drops, after the maps' locks.
    let old = TEAM_LEASES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            run_id.to_string(),
            std::sync::Arc::new(Mutex::new(TeamLease {
                spec,
                base: base.to_string(),
                held,
            })),
        );
    drop(waits);
    drop(old);
    Ok(true)
}

/// core#2182: run once, just before a re-take's hold is put in place (a test ends the wait there).
#[cfg(test)]
type PublishHook = Box<dyn FnOnce() + Send>;
#[cfg(test)]
static BEFORE_LEASE_PUBLISHED: Mutex<Option<PublishHook>> = Mutex::new(None);

/// core#2173 (coord R-B r2, W20): whether a run that leases its TEAM graph still holds it, on the
/// same server session, with the graph standing at its base. A unit's reads happen between two of
/// these checks (its dispatch and its result), and a Tool step bound to the graph is checked under
/// the graph's write lock: a session that held the lock at both checks held it throughout, and a
/// lost one is never taken again here. `Ok` for a run with no team lease: whether a run without
/// one maps a team graph is the caller's to say from the run itself (the actor's lease check).
///
/// `Err` when the server ended the hold or the graph does not stand at the run's base: the run
/// must stop. The lease stays as it is, so every later check is refused too; only a re-lease
/// ([`retake_team_graph`]) or the run's release replaces it. Only this run's lease is locked while
/// the store is asked (coord R-B r2 fold, F3).
pub(crate) fn check_run_team_lease(run_id: &str) -> Result<(), String> {
    let Some(shared) = run_lease(run_id) else {
        return Ok(());
    };
    let mut lease = shared.lock().unwrap_or_else(|e| e.into_inner());
    if lease.held.is_live() {
        graph_at_lease_base(run_id, &lease.spec, &lease.base)
    } else {
        Err(format!(
            "run {run_id} lost its hold on its team graph (the store ended the session that \
             held it), so this or another daemon may have moved the graph off its base {}",
            lease.base.get(..12).unwrap_or(&lease.base)
        ))
    }
}

/// What a writer about to move a TEAM graph off the commit it holds found
/// ([`claim_team_graph_commit`]).
enum MoveClaim {
    /// Free: the claim (none for a file graph or a graph with no commit) is kept through the move.
    Free(Option<wicked_apps_core::TeamGraphLock>),
    /// A run on some daemon leases the graph at its commit.
    Held,
}

/// The run a [`MoveClaim::Held`] names: it may be on any daemon.
const HELD_ELSEWHERE: &str = "a run on another daemon";

/// core#2173 (coord ruling on round 2): before a writer moves `db` (a team graph) off the commit it
/// holds, no run on any daemon may lease it there. Taken under the graph's write lock. `moving_run`
/// is the run a launch indexes for: its own lease would hold its own move off, so it goes first.
fn claim_team_graph_commit(db: &Path, moving_run: Option<&str>) -> Result<MoveClaim, String> {
    if !is_team_graph(db) {
        return Ok(MoveClaim::Free(None));
    }
    if let Some(run) = moving_run {
        let gone = TEAM_LEASES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(run);
        drop(gone);
    }
    let spec = db.to_string_lossy();
    let Some(commit) = team_graph_commit(&spec)? else {
        return Ok(MoveClaim::Free(None));
    };
    match wicked_apps_core::claim_team_graph_base(&spec, &commit) {
        Ok(Some(claim)) => Ok(MoveClaim::Free(Some(claim))),
        Ok(None) => Ok(MoveClaim::Held),
        Err(e) => Err(format!("{e:#}")),
    }
}

/// core#2173: the locks a Tool step bound to a team graph runs under, until it exits: the graph's
/// write lock (the step may write it: the onboarding index, a domain build) and, for an index (it
/// moves the graph), the claim on the graph's commit, refused while a run on any daemon leases it.
/// Empty for a step bound to no team graph.
///
/// core#2173 (coord R-B r2, W20): with the write lock held no other daemon moves the graph, so a
/// step of run `run_id` that leases it runs only when [`check_run_team_lease`] finds the lease live
/// and the graph at its base then. The store ends the write lock and the lease together when it
/// restarts: the step's child may then keep writing beside another writer, and the run's next
/// check (the step's result) refuses it.
pub(crate) fn lock_tool_step_graph(
    run_id: &str,
    cmd: &[String],
) -> Result<Vec<wicked_apps_core::TeamGraphLock>, String> {
    let Some(spec) = wicked_apps_core::bound_team_graph(cmd) else {
        return Ok(Vec::new());
    };
    let mut held: Vec<_> = wicked_apps_core::lock_team_graph(&spec)
        .map_err(|e| format!("{e:#}"))?
        .into_iter()
        .collect();
    check_run_team_lease(run_id)?;
    let indexes = cmd
        .first()
        .and_then(|c| Path::new(c).file_name())
        .is_some_and(|n| n == "wicked-estate")
        && cmd.iter().any(|a| a == "index");
    if indexes {
        match claim_team_graph_commit(Path::new(&spec), None)? {
            // First, so it drops before the write lock (a Vec drops front to back).
            MoveClaim::Free(claim) => {
                if let Some(claim) = claim {
                    held.insert(0, claim);
                }
            }
            MoveClaim::Held => {
                return Err(format!(
                    "the repo's code graph is held at its commit by {HELD_ELSEWHERE}; index it \
                     again once that run ends"
                ))
            }
        };
    }
    Ok(held)
}

/// Every run holding this graph, regardless of its base or persisted session status.
pub(crate) fn graph_lease_holders(db: &Path) -> Vec<String> {
    GRAPH_LEASES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(db)
        .map(|runs| runs.keys().cloned().collect())
        .unwrap_or_default()
}

/// The run has ended (or its launch failed): its mapping lease and its base pin
/// ([`pin_run_base`]) go.
pub(crate) fn release_graph_lease(run_id: &str) {
    end_team_lease_wait(run_id);
    let gone = TEAM_LEASES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(run_id);
    drop(gone);
    GRAPH_LEASES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|_, runs| {
            runs.remove(run_id);
            !runs.is_empty()
        });
    BASE_PINS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|_, runs| {
            runs.remove(run_id);
            !runs.is_empty()
        });
}

/// Read only while holding BASE_INDEX_LOCK, before deciding whether to rewrite the graph.
fn other_graph_leases(db: &Path, run_id: &str, base: &str) -> Vec<(String, Option<String>)> {
    GRAPH_LEASES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(db)
        .map(|runs| {
            runs.iter()
                .filter(|(id, held_base)| {
                    id.as_str() != run_id && held_base.as_deref() != Some(base)
                })
                .map(|(id, base)| (id.clone(), base.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// core#2093: the base commit of every live run on a graph. A writer about to move the graph off a
/// commit one of them is based at copies it there first ([`snapshot_before_move`]), so that run's
/// later scores and floor still read its base ([`graph_at_base`]); parked runs hold nothing. Set by
/// D8 for every run ([`index_at_base`]) and by the actor for every non-terminal run with a base (at
/// boot and when its worktree is ready); cleared by [`release_graph_lease`].
type BasePins = HashMap<PathBuf, BTreeMap<String, String>>;
static BASE_PINS: LazyLock<Mutex<BasePins>> = LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) fn pin_run_base(db: &Path, run_id: &str, base: &str) {
    BASE_PINS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(db.to_path_buf())
        .or_default()
        .insert(run_id.to_string(), base.to_string());
}

/// The runs pinned on `db` (tests).
#[cfg(test)]
pub(crate) fn base_pin_holders(db: &Path) -> Vec<String> {
    BASE_PINS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(db)
        .map(|runs| runs.keys().cloned().collect())
        .unwrap_or_default()
}

fn pinned_bases(db: &Path) -> HashSet<String> {
    BASE_PINS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(db)
        .map(|runs| runs.values().cloned().collect())
        .unwrap_or_default()
}

/// A snapshot's infix: `estate.db.at-<commit>.db`, beside the graph in its key dir (so the seat's
/// per-key read grant covers it). Not `-wal`/`-shm`, and not `estate.db` itself.
const SNAPSHOT_INFIX: &str = ".at-";

/// The largest graph one snapshot copies: 4 GiB. Graphs measured on a proof daemon are about 40 MB
/// per repo; a larger one fails its run's later reads closed rather than fill the disk.
const SNAPSHOT_MAX_BYTES: u64 = 4 << 30;

/// Why a graph has no snapshot at a pinned base (skipped for disk, or the copy failed), so the
/// run's later score fails closed with that reason. Swept with the snapshots.
type SnapshotMisses = HashMap<(PathBuf, String), String>;
static SNAPSHOT_MISSES: LazyLock<Mutex<SnapshotMisses>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// What bounds one snapshot's copy: a cap on its size, the free space it must leave on the graph's
/// volume, and the copy's own budget.
struct SnapshotDisk {
    max_bytes: u64,
    /// Bytes free on the volume now; `None` when it cannot be read (the copy runs, and a full disk
    /// fails it).
    free: Option<u64>,
    min_free: u64,
    budget: StepBudget,
}

/// A test's stand-in for the disk a snapshot sees: the cap, the free-space minimum, a reading of
/// the graph's directory, and the copy's step cap.
#[cfg(all(test, unix))]
#[derive(Clone, Copy)]
pub(crate) struct SnapshotDiskForTest {
    pub(crate) max_bytes: u64,
    pub(crate) min_free: u64,
    pub(crate) free: fn(&Path) -> Option<u64>,
    pub(crate) max_steps: u32,
}

#[cfg(all(test, unix))]
thread_local! {
    /// The disk a snapshot on this thread sees. Unset, a test build reads no host disk: a nearly
    /// full CI runner must never decide a fixture.
    pub(crate) static SNAPSHOT_DISK_FOR_TEST: std::cell::Cell<Option<SnapshotDiskForTest>> =
        const { std::cell::Cell::new(None) };
}

/// The cap ([`SNAPSHOT_MAX_BYTES`]); the floor's own admission minimum as the free space a copy
/// must leave (`WICKED_FLOOR_MIN_FREE_GB`, default 15 GiB), so a snapshot never takes the host below
/// the line where every floor refuses to start; and the boot migration's copy budget (a 60 s wall
/// clock), so a copy never holds [`BASE_INDEX_LOCK`] past it. Read after the sweep, so an ended
/// run's copy is already gone.
fn snapshot_disk(dir: &Path) -> SnapshotDisk {
    #[cfg(all(test, unix))]
    {
        if let Some(t) = SNAPSHOT_DISK_FOR_TEST.with(std::cell::Cell::get) {
            return SnapshotDisk {
                max_bytes: t.max_bytes,
                free: (t.free)(dir),
                min_free: t.min_free,
                budget: StepBudget {
                    max_steps: t.max_steps,
                    ..StepBudget::BOOT
                },
            };
        }
    }
    SnapshotDisk {
        max_bytes: SNAPSHOT_MAX_BYTES,
        free: if cfg!(test) {
            None
        } else {
            crate::repo_checks::volume_space(dir).map(|s| s.free)
        },
        min_free: crate::repo_checks::floor_min_free_gib().saturating_mul(1 << 30),
        budget: StepBudget::BOOT,
    }
}

/// A full commit id (SHA-1 or SHA-256 hex), the only spelling a snapshot name takes.
fn is_commit_id(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `<db>.at-<commit>.db`, or `None` when `commit` is not a full commit id.
pub(crate) fn base_snapshot_path(db: &Path, commit: &str) -> Option<PathBuf> {
    if !is_commit_id(commit) {
        return None;
    }
    let name = db.file_name()?.to_str()?;
    Some(db.with_file_name(format!("{name}{SNAPSHOT_INFIX}{commit}.db")))
}

/// Whether the graph at `db` (a file, or a team graph's spec) is indexed exactly at `base`
/// ([`crate::review_scale::graph_age`]).
fn current_at(db: &Path, base: &str) -> bool {
    (db.is_file() || is_team_graph(db))
        && wicked_apps_core::open_graph_ro(&db.to_string_lossy()).is_ok_and(|s| {
            crate::review_scale::graph_age(&s, base) == crate::review_scale::GraphAge::Current
        })
}

/// Copy `db` to its snapshot at `commit` ([`base_snapshot_path`]) within the disk bound
/// ([`snapshot_disk`]), through [`copy_sqlite_db`]: SQLite's online backup into a temp sibling under
/// a step and wall-clock budget, installed at the final name only once complete (a reader only ever
/// opens a finished copy), then settled into DELETE journal mode so a seat can read it. A stale copy
/// at that name is removed first. `Err` says why there is none: skipped for disk, or the copy failed.
pub(crate) fn snapshot_graph_at(db: &Path, commit: &str) -> Result<PathBuf, String> {
    const GIB: f64 = (1u64 << 30) as f64;
    let to = base_snapshot_path(db, commit)
        .ok_or_else(|| format!("`{commit}` is not a full commit id"))?;
    let len = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.len());
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    let size = len(db) + len(Path::new(&wal));
    let disk = snapshot_disk(db.parent().unwrap_or(db));
    let mib = |b: u64| b.div_ceil(1 << 20);
    if size > disk.max_bytes {
        return Err(format!(
            "skipped for disk: the graph is {} MiB, over the {} MiB cap on one snapshot",
            mib(size),
            disk.max_bytes >> 20
        ));
    }
    if let Some(free) = disk.free {
        if free < size.saturating_add(disk.min_free) {
            return Err(format!(
                "skipped for disk: copying {} MiB with {:.1} GiB free would leave less than the \
                 {:.1} GiB the floor needs to start (WICKED_FLOOR_MIN_FREE_GB)",
                mib(size),
                free as f64 / GIB,
                disk.min_free as f64 / GIB
            ));
        }
    }
    match std::fs::remove_file(&to) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(format!(
                "the stale copy {} could not be removed: {e}",
                to.display()
            ))
        }
        _ => {}
    }
    copy_sqlite_db(db, &to, &disk.budget).map_err(|e| format!("the copy failed: {e}"))?;
    if let Err(e) = settle_graph_journal(&to) {
        let _ = std::fs::remove_file(&to);
        return Err(format!("the copy failed: journal mode: {e}"));
    }
    Ok(to)
}

/// Under [`BASE_INDEX_LOCK`], right before a writer moves `db` (core#2093): first sweep the
/// snapshots no live run needs (their space counts toward the next copy), then, when the graph is
/// at a commit a live run is based at, keep a copy there for that run (once per commit; a skip or
/// a failed copy is remembered for the run's reads). `staying_at` is the commit the writer is
/// proved to leave the graph at (a clean checkout at the graph's own commit): no copy then.
fn snapshot_before_move(db: &Path, staying_at: Option<&str>) {
    // core#2173 (D9): a Postgres team graph keeps no snapshot; a run whose base moved fails closed.
    if is_team_graph(db) {
        return;
    }
    sweep_base_snapshots(db);
    let pinned = pinned_bases(db);
    let at = wicked_apps_core::open_graph_ro(&db.to_string_lossy())
        .ok()
        .and_then(|s| s.repo_info().ok().flatten())
        .and_then(|info| info.commit)
        .filter(|commit| pinned.contains(commit) && staying_at != Some(commit.as_str()))
        .filter(|commit| current_at(db, commit));
    let Some(commit) = at else {
        return;
    };
    if base_snapshot_path(db, &commit).is_some_and(|p| current_at(&p, &commit)) {
        return;
    }
    let taken = snapshot_graph_at(db, &commit);
    let mut misses = SNAPSHOT_MISSES.lock().unwrap_or_else(|e| e.into_inner());
    match taken {
        Ok(_) => {
            misses.remove(&(db.to_path_buf(), commit));
        }
        Err(why) => {
            tracing::warn!(
                db = %db.display(), %commit,
                "no snapshot of the repo graph at a live run's base: {why}"
            );
            misses.insert((db.to_path_buf(), commit), why);
        }
    }
}

/// Remove every `<db>.at-*` that is not the snapshot of a base pinned now: a run's that ended, any
/// sidecar or stray name. Its remembered misses go too. A removal that fails (a reader holding the
/// file on Windows) is logged; the next sweep tries again.
fn sweep_base_snapshots(db: &Path) {
    if is_team_graph(db) {
        return;
    }
    let (Some(dir), Some(name)) = (db.parent(), db.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let pinned = pinned_bases(db);
    let prefix = format!("{name}{SNAPSHOT_INFIX}");
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let file = entry.file_name();
            let Some(rest) = file.to_str().and_then(|f| f.strip_prefix(&prefix)) else {
                continue;
            };
            if rest
                .strip_suffix(".db")
                .is_some_and(|commit| pinned.contains(commit))
            {
                continue;
            }
            match std::fs::remove_file(entry.path()) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => tracing::warn!(
                    path = %entry.path().display(),
                    "a graph snapshot no live run needs could not be removed: {e}"
                ),
                _ => {}
            }
        }
    }
    SNAPSHOT_MISSES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|(graph, commit), _| graph != db || pinned.contains(commit));
}

/// At boot, once the actor has pinned every non-terminal run's base from the store: sweep `db`'s
/// snapshots, so one whose run ended while no daemon ran, or a dead daemon's half-written copy,
/// goes.
pub(crate) fn gc_base_snapshots(db: &Path) {
    let _one_at_a_time = BASE_INDEX_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    sweep_base_snapshots(db);
}

/// The graph a run based at `base` reads (core#2093): `db` when it is at `base`, else its snapshot
/// at `base` when that is (`graph_age` re-checked on it). `Err` gives `db`'s own reason, and why no
/// snapshot was taken when one was skipped or failed. A `db` that cannot be opened, with no
/// snapshot, comes back as it is, so the caller reports its own open error.
pub(crate) fn graph_at_base(db: &Path, base: &str) -> Result<PathBuf, String> {
    // core#2173 (D9): a team graph is read only at the commit it holds; it keeps no snapshot.
    if is_team_graph(db) {
        let store =
            wicked_apps_core::open_graph_ro(&db.to_string_lossy()).map_err(|e| format!("{e:#}"))?;
        return match crate::review_scale::graph_age(&store, base).reason() {
            None => Ok(db.to_path_buf()),
            Some(why) => Err(format!(
                "{why}; a Postgres team graph keeps no snapshot at a run's base"
            )),
        };
    }
    let reason = match wicked_apps_core::open_graph_ro(&db.to_string_lossy()) {
        Ok(store) => match crate::review_scale::graph_age(&store, base).reason() {
            None => return Ok(db.to_path_buf()),
            Some(why) => Some(why),
        },
        Err(_) => None,
    };
    if let Some(snapshot) = base_snapshot_path(db, base).filter(|p| current_at(p, base)) {
        return Ok(snapshot);
    }
    let Some(reason) = reason else {
        return Ok(db.to_path_buf());
    };
    match SNAPSHOT_MISSES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(db.to_path_buf(), base.to_string()))
    {
        Some(miss) => Err(format!(
            "{reason}; its snapshot at the run base was not taken: {miss}"
        )),
        None => Err(reason),
    }
}

static CHECKOUT_INDEXING: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));
static CHECKOUT_INDEX_DONE: Condvar = Condvar::new();

pub(crate) fn checkout_index_in_flight(db: &Path) -> bool {
    CHECKOUT_INDEXING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(db)
}

pub(crate) fn wait_checkout_index(db: &Path) {
    let mut indexing = CHECKOUT_INDEXING.lock().unwrap_or_else(|e| e.into_inner());
    while indexing.contains(db) {
        indexing = CHECKOUT_INDEX_DONE
            .wait(indexing)
            .unwrap_or_else(|e| e.into_inner());
    }
}

struct CheckoutIndexGuard {
    db: PathBuf,
    started: bool,
    base_proved: bool,
}

impl CheckoutIndexGuard {
    fn begin(db: &Path) -> Self {
        CHECKOUT_INDEXING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(db.to_path_buf());
        Self {
            db: db.to_path_buf(),
            started: false,
            base_proved: false,
        }
    }
}

impl Drop for CheckoutIndexGuard {
    fn drop(&mut self) {
        // Without a clean-HEAD proof, publish not-a-base before waking dispatches,
        // including on indexer failure or panic.
        if self.started && !self.base_proved {
            mark_not_a_base(&self.db, "a checkout re-index");
        }
        CHECKOUT_INDEXING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.db);
        CHECKOUT_INDEX_DONE.notify_all();
    }
}

#[cfg(test)]
pub(crate) fn test_hold_checkout_index(db: &Path) -> impl Drop {
    CheckoutIndexGuard::begin(db)
}

/// What [`index_at_base`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BaseIndex {
    /// The repo was never indexed: onboarding builds the first graph, a launch does not.
    NoGraph,
    /// The graph is already indexed at the base.
    Current,
    /// The graph was stale and is now indexed at the base.
    Indexed,
    /// Nothing written: other mappings hold the graph at a different or unknown base.
    Held(Vec<(String, Option<String>)>),
}

/// D8: bring an indexed repo's code graph to the run's base before the run is scored. A launch
/// fetches and starts from the remote tip (`repo::create_worktree_based`), while the graph stays
/// at whatever commit onboarding indexed; the scorer reads the graph only at the base
/// (`review_scale::graph_age`), so every behavioural run on a repo whose remote had moved scored
/// 100 and paid the full floor. The fresh worktree IS the base tree, so indexing it into the
/// repo's graph (incremental: only changed files are re-extracted) records exactly the base.
/// Runs on the launch's worktree thread, off the actor, bounded by the worktree's index budget. `root` is
/// the repo-graph root the actor resolved (the thread has no state-home binding). `Err` says why
/// it did not happen, including a linked graph path; the run then scores as before (a stale graph
/// fails closed). The run's base is pinned, and a graph it moves off another live run's base is
/// snapshotted there first (core#2093, [`snapshot_before_move`]).
pub(crate) fn index_at_base(
    repo: &Path,
    id: &GraphId,
    worktree: &Path,
    base_commit: &str,
    root: Option<&Path>,
    run_id: &str,
    mapping: bool,
) -> Result<BaseIndex, String> {
    index_at_base_with(
        &indexer_bin(),
        repo,
        id,
        worktree,
        base_commit,
        root,
        None,
        run_id,
        mapping,
    )
}

#[allow(clippy::too_many_arguments)]
fn index_at_base_with(
    bin: &str,
    repo: &Path,
    id: &GraphId,
    worktree: &Path,
    base_commit: &str,
    root: Option<&Path>,
    bound: IndexBound,
    run_id: &str,
    mapping: bool,
) -> Result<BaseIndex, String> {
    // Held from the lookup through the age check, the index and its not-a-base mark.
    let _other_daemons = lock_team_graph_of(id)?;
    let _one_at_a_time = BASE_INDEX_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(db) = resolved_code_graph_db_at(id, root).filter(|db| !is_team_graph(db)) {
        refuse_linked_graph(&db).map_err(|e| e.to_string())?;
    }
    let found = match indexed_team_graph(id) {
        Some(found) => found?,
        None => existing_code_graph_at(id, root),
    };
    let Some(db) = found else {
        return Ok(BaseIndex::NoGraph);
    };
    // core#2093: a later writer moving the graph off this run's base snapshots it there first.
    pin_run_base(&db, run_id, base_commit);
    let current = wicked_apps_core::open_graph_ro(&db.to_string_lossy())
        .map(|s| crate::review_scale::graph_age(&s, base_commit))
        .is_ok_and(|age| age == crate::review_scale::GraphAge::Current);
    if current {
        if mapping {
            lease_graph(&db, run_id, Some(base_commit));
            lease_team_graph_under_write_lock(&db, run_id, base_commit)?;
        }
        return Ok(BaseIndex::Current);
    }
    let held = other_graph_leases(&db, run_id, base_commit);
    if !held.is_empty() {
        return Ok(BaseIndex::Held(held));
    }
    let _claim = match claim_team_graph_commit(&db, Some(run_id))? {
        MoveClaim::Free(claim) => claim,
        MoveClaim::Held => return Ok(BaseIndex::Held(vec![(HELD_ELSEWHERE.to_string(), None)])),
    };
    snapshot_before_move(&db, None);
    if let Err(e) = run_indexer(bin, worktree, &db, &budget_for(worktree, bound)) {
        mark_not_a_base(&db, "a launch's base index did not finish");
        return Err(e);
    }
    record_registered_root(&db, repo, worktree);
    if mapping {
        lease_graph(&db, run_id, Some(base_commit));
        drop(_claim);
        lease_team_graph_under_write_lock(&db, run_id, base_commit)?;
    }
    Ok(BaseIndex::Indexed)
}

/// Mark the graph as not any run's base: its recorded commit stays, `repo_info.dirty` is set, so
/// [`crate::review_scale::graph_age`] reads it as `Dirty` and every later check fails closed (D8
/// re-indexes at a launch; a floor runs the declared suite). For an index that did not finish
/// (estate records `repo_info` BEFORE it rewrites the graph, so a killed or failed index leaves new
/// provenance over partial rows; codex r1 on wicked-core#1230), and for checkout re-indexes unless
/// the checkout is proved clean at the same HEAD before and after indexing (wicked-core#1681:
/// the run-base checkpoint may trust estate's provenance then). A graph that cannot be opened is
/// left as it is (warned): the next index rewrites it.
fn mark_not_a_base(db: &Path, why: &str) {
    use wicked_apps_core::GraphWrite;
    let warn = |e: String| tracing::warn!(db = %db.display(), "{why}, and the graph could not be marked not-a-base: {e}");
    let _settle = RepoGraphWrite::begin(db);
    let mut store = match wicked_apps_core::open_graph_rw(&db.to_string_lossy()) {
        Ok(s) => s,
        Err(e) => return warn(format!("open: {e}")),
    };
    let mut info = match store.repo_info() {
        Ok(Some(info)) => info,
        Ok(None) => wicked_estate_core::RepoInfo::default(),
        Err(e) => return warn(format!("read: {e}")),
    };
    info.dirty = true;
    if let Err(e) = store.set_repo_info(&info) {
        warn(format!("write: {e}"));
    }
}

/// `bin index <tree> --db <db>`, bounded by `budget` (the child is killed past it). The ONE spawn
/// both writers under [`BASE_INDEX_LOCK`] use: D8's base index and the checkout re-index.
fn run_indexer(
    bin: &str,
    tree: &Path,
    db: &Path,
    budget: &crate::index_budget::IndexBudget,
) -> Result<(), String> {
    let _settle = RepoGraphWrite::begin(db);
    let mut child = Command::new(bin)
        .hardened()
        .arg("index")
        .arg(tree)
        .arg("--db")
        .arg(db)
        // core#2173 (D5): a team graph's indexer gets the team store's password, nothing else.
        .envs(wicked_apps_core::team_child_env(&[db.to_string_lossy()]))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("could not run the `{bin}` indexer: {e}"))?;
    let deadline = std::time::Instant::now() + budget.budget;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "the indexer exceeded its budget of {} and was killed",
                    budget.describe()
                ));
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
            Err(e) => return Err(format!("the indexer could not be waited on: {e}")),
        }
    };
    if !status.success() {
        return Err(format!("the indexer failed ({status})"));
    }
    Ok(())
}

/// What [`index_checkout`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckoutIndex {
    /// The repo was never indexed: onboarding builds the first graph, a re-index does not.
    NoGraph,
    /// The registered checkout, as it is on disk now, is indexed into the repo's graph.
    /// wicked-core#1681: estate's base provenance stands only with a clean, unchanged HEAD proof.
    Indexed,
    /// Nothing written: these runs on the repo hold the graph at their base: planning, distributing
    /// or executing (scoring, the floor's affected set), or a domain mapping not ended (its pages).
    /// Read under the lock, after the launch path persisted its Planning stub, so a launch whose
    /// D8 took the lock first is always seen (codex r1 on wicked-core#1230).
    Held(Vec<String>),
}

/// Re-index a registered repo's CHECKOUT (what is on disk now, uncommitted edits included) into its
/// existing code graph: the onboarding index step's command, `wicked-estate index <repo> --db <db>`,
/// taken under [`BASE_INDEX_LOCK`] so it is never a second writer beside a launch's D8 (crew's repo
/// watcher, wicked-core#1230). wicked-core#1681: a checkout proved clean at the same HEAD before and
/// after a successful index keeps estate's provenance for the run-base checkpoint; otherwise the
/// graph is marked not-a-base ([`mark_not_a_base`]) so later checks fail closed. A repo with no graph
/// yet is left to onboarding (`NoGraph`); linked graph paths return an error. A graph it moves off a
/// live run's base is snapshotted there first (core#2093, `snapshot_before_move`).
pub fn index_checkout(
    repo: &Path,
    id: &GraphId,
    held_by: impl FnOnce() -> Result<Vec<String>, String>,
) -> Result<CheckoutIndex, String> {
    index_checkout_with(
        &indexer_bin(),
        repo,
        id,
        repo_graph_root().as_deref(),
        None,
        held_by,
    )
}

fn index_checkout_with(
    bin: &str,
    repo: &Path,
    id: &GraphId,
    root: Option<&Path>,
    bound: IndexBound,
    held_by: impl FnOnce() -> Result<Vec<String>, String>,
) -> Result<CheckoutIndex, String> {
    // Declared before the guard, so the guard's not-a-base mark drops while it is still held.
    let _other_daemons = lock_team_graph_of(id)?;
    let _one_at_a_time = BASE_INDEX_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(db) = resolved_code_graph_db_at(id, root).filter(|db| !is_team_graph(db)) {
        refuse_linked_graph(&db).map_err(|e| e.to_string())?;
    }
    let found = match indexed_team_graph(id) {
        Some(found) => found?,
        None => existing_code_graph_at(id, root),
    };
    let Some(db) = found else {
        return Ok(CheckoutIndex::NoGraph);
    };
    // Set before held_by reads the store. A dispatch seeing no marker precedes this insert:
    // its run is already persisted Executing, so held_by sees it and answers Held.
    let mut indexing = CheckoutIndexGuard::begin(&db);
    let held = held_by()?;
    if !held.is_empty() {
        return Ok(CheckoutIndex::Held(held));
    }
    let _claim = match claim_team_graph_commit(&db, None)? {
        MoveClaim::Free(claim) => claim,
        MoveClaim::Held => return Ok(CheckoutIndex::Held(vec![HELD_ELSEWHERE.to_string()])),
    };
    let before = clean_head(repo);
    // A clean checkout at the graph's own commit leaves it there (proved again below): no copy.
    snapshot_before_move(&db, before.as_deref());
    indexing.started = true;
    run_indexer(bin, repo, &db, &budget_for(repo, bound))?;
    let after = clean_head(repo);
    indexing.base_proved = before.is_some() && before == after;
    Ok(CheckoutIndex::Indexed)
}

/// wicked-core#1681: prove a checkout clean without status settings or index flags hiding source edits.
/// A failed probe leaves the run-base checkpoint closed, just like an unfinished index.
fn clean_head(repo: &Path) -> Option<String> {
    let git = |args: &[&str]| -> Option<Vec<u8>> {
        let out = Command::new("git")
            .hardened()
            .arg("-C")
            .arg(repo)
            .args(["-c", "core.fsmonitor=false"])
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        out.status.success().then_some(out.stdout)
    };
    if !git(&[
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--ignore-submodules=none",
    ])?
    .is_empty()
    {
        return None;
    }
    let files = git(&["ls-files", "-v", "-z"])?;
    if files
        .split(|&b| b == 0)
        .filter(|entry| !entry.is_empty())
        .any(|entry| !entry.starts_with(b"H "))
    {
        return None;
    }
    let head = String::from_utf8(git(&["rev-parse", "--verify", "HEAD^{commit}"])?)
        .ok()?
        .trim()
        .to_string();
    (!head.is_empty()).then_some(head)
}

/// P1 (operator ruling 2026-11-06): the indexer records the root it read (`indexed_root`), which for
/// D8 is the run's WORKTREE. The worktree is removed when the run ends, and every later freshness
/// read then measured the graph against a directory that no longer exists (wicked-crew's graph called
/// files "deleted" that the checkout holds). The worktree is the base tree OF the registered
/// checkout, so the graph's root is put back to that checkout. Only a root that names this worktree
/// is rewritten; a failure leaves the graph as the indexer wrote it (the content is right either way).
fn record_registered_root(db: &Path, repo: &Path, worktree: &Path) {
    let warn = |why: String| tracing::warn!(db = %db.display(), "D8 left the graph's root at the run worktree: {why}");
    let _settle = RepoGraphWrite::begin(db);
    let mut store = match wicked_apps_core::open_graph_rw(&db.to_string_lossy()) {
        Ok(s) => s,
        Err(e) => return warn(format!("the graph could not be opened: {e}")),
    };
    let Some(recorded) = store.meta_get_key("indexed_root") else {
        return;
    };
    // Compared as paths on disk (the worktree still exists here), so any spelling estate chose
    // for it matches (codex r1: a verbatim Windows form).
    let same = |a: &Path, b: &Path| match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    };
    if !same(Path::new(&recorded), worktree) {
        return;
    }
    if let Err(e) = store.meta_set("indexed_root", &canonical_path_string(repo)) {
        warn(format!("the root could not be written: {e}"));
    }
}

/// `path` absolute with symlinks resolved (as estate records a root), or as given when it cannot
/// be resolved. On Windows the verbatim form canonicalize returns is kept: it always names this
/// exact directory, where a stripped spelling may not (a trailing dot, a reserved name, a long path;
/// codex r2).
fn canonical_path_string(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

/// garden#1370: why a run whose steps read code out of the repo graph (`graph_required`: the
/// `domain-extraction` preset) is refused when D8 could not bring that graph to the run's base:
/// its pages would frame code the run does not have. `None` lets the run start (the graph is
/// current or was just indexed, or the run only scores against it). The repo with no graph at all
/// is left to the run's own steps, which say so.
pub(crate) fn base_index_refusal(
    graph_required: bool,
    indexed: &Result<BaseIndex, String>,
    base_commit: &str,
) -> Option<String> {
    match indexed {
        Ok(BaseIndex::Held(held)) if graph_required => Some(format!(
            "the repository's code graph is held by {}. This mapping needs base {}; \
             launch again when it ends, or cancel it",
            held.iter()
                .map(|(run, base)| format!(
                    "run `{run}` at base {}",
                    base.as_deref().unwrap_or("unknown"),
                ))
                .collect::<Vec<_>>()
                .join(", "),
            base_commit,
        )),
        Err(e) if graph_required => Some(format!(
            "the repository's code graph could not be re-indexed at this run's base {} ({e}). \
             Mapping it would read code the run does not have, so the run is not started. \
             Launch it again; if this repeats, check that wicked-estate runs on this host",
            base_commit.get(..12).unwrap_or(base_commit)
        )),
        _ => None,
    }
}

/// Index `repo` into its code graph via the wicked-estate indexer subprocess. Returns the db path.
pub fn index_repo(repo: &Path, id: &GraphId) -> anyhow::Result<String> {
    let graph = code_graph_path_for_write(id)?;
    let graph_str = graph.to_string_lossy().to_string();
    let _settle = RepoGraphWrite::begin(&graph);
    let _other_daemons = lock_team_graph_of(id).map_err(anyhow::Error::msg)?;
    // core#2173 (review r2): estate records the new provenance before it rewrites the graph, so a
    // failed re-index of a team graph that was there is marked not-a-base, under the lock.
    let existed = is_team_graph(&graph) && existing_code_graph(id).is_some();
    let _claim = match claim_team_graph_commit(&graph, None).map_err(anyhow::Error::msg)? {
        MoveClaim::Free(claim) => claim,
        MoveClaim::Held => anyhow::bail!(
            "the repo's code graph is held at its commit by {HELD_ELSEWHERE}; index it again once \
             that run ends"
        ),
    };
    let handed = wicked_apps_core::team_child_env(&[graph_str.as_str()]);
    let bin = indexer_bin();
    let out = Command::new(&bin)
        .hardened()
        .arg("index")
        .arg(repo)
        .arg("--db")
        .arg(&graph_str)
        // core#2173 (D5): a team graph's indexer gets the team store's password, nothing else.
        .envs(handed.clone())
        .output()
        .map_err(|e| {
            anyhow::anyhow!(
                "could not run the `{bin}` indexer ({e}); install it (cargo install wicked-estate) \
                 or set WICKED_ESTATE_BIN to enable code-graph recon/ranking"
            )
        })?;
    if !out.status.success() {
        if existed {
            mark_not_a_base(&graph, "an onboarding index did not finish");
        }
        let said = wicked_apps_core::without_handed_password(
            handed.as_ref(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        );
        anyhow::bail!("code indexer failed: {}", said.trim());
    }
    Ok(graph_str)
}

/// Rank the top-`n` most central code symbols in an indexed graph (global PageRank over CALLS/IMPORTS).
pub fn rank_symbols(graph_path: &str, n: usize) -> anyhow::Result<Vec<RankedSymbol>> {
    let _settle = RepoGraphWrite::begin(Path::new(graph_path));
    // It only reads: a team graph opens read-only (a writable open would bring up a schema).
    let open = if is_team_graph(Path::new(graph_path)) {
        wicked_apps_core::open_graph_ro
    } else {
        wicked_apps_core::open_graph_rw
    };
    let store = open(graph_path).map_err(|e| {
        anyhow::anyhow!(
            "open code graph {}: {e}",
            wicked_apps_core::display_spec(graph_path)
        )
    })?;
    // Total distinct source files — the denominator for the call-spread ubiquity test.
    let total_files = store
        .all_nodes()
        .map(|ns| {
            ns.iter()
                .map(|n| n.location.file.clone())
                .filter(|f| !f.is_empty())
                .collect::<HashSet<_>>()
                .len()
        })
        .unwrap_or(0)
        .max(1);
    // Scale-adaptive ubiquity cutoff: a symbol referenced from this FRACTION of files (or more) is a
    // generic/library utility. The fraction shrinks as the repo grows (in a 3000-file repo even a
    // ubiquitous symbol touches a smaller % of files than in a 20-file one) — fit 0.45/ln(files).
    let ubiq_frac = 0.45 / (total_files as f32).max(3.0).ln();
    // Over-fetch generously (filters are aggressive), then keep only MEANINGFUL source definitions.
    let ranked = wicked_estate_rank::ranked_symbols(&store, &[], n.saturating_mul(12).max(96))
        .map_err(|e| anyhow::anyhow!("rank code graph: {e}"))?;
    let mut out: Vec<(RankedSymbol, f32)> = ranked
        .into_iter()
        .filter_map(|(id, score)| {
            let node = store.get_node(&id).ok().flatten()?;
            // (1) definition kinds only; (2) from the original source (not tests/generated/vendor).
            if !is_def_kind(&node.kind) || is_excluded_path(&node.location.file) {
                return None;
            }
            // (3) ubiquity: referenced from ≥ the adaptive fraction of files (≥4 absolute) ⇒ generic
            // built-in / common-lib, not a domain hotspot.
            let spread = caller_spread(&store, &id);
            if total_files >= 6 && spread >= 4 && (spread as f32 / total_files as f32) >= ubiq_frac
            {
                return None;
            }
            Some((
                RankedSymbol {
                    name: node.name,
                    file: node.location.file,
                    kind: kind_str(&node.kind),
                    score_pct: 0,
                },
                score,
            ))
        })
        .collect();
    let top = out.first().map(|(_, s)| *s).unwrap_or(1.0).max(1e-9);
    for (sym, score) in &mut out {
        sym.score_pct = ((*score / top) * 100.0).round().clamp(0.0, 100.0) as u8;
    }
    out.truncate(n);
    Ok(out.into_iter().map(|(s, _)| s).collect())
}

/// Recon a repo end-to-end: index it, then return its `n` most central symbols. This is the
/// graph-native recon view — "what matters in this codebase" — fed to the CLIs + shown in the UI.
pub fn recon_repo(repo: &Path, id: &GraphId, n: usize) -> anyhow::Result<Vec<RankedSymbol>> {
    let graph = index_repo(repo, id)?;
    rank_symbols(&graph, n)
}

/// Test support shared by every module whose tests need a KNOWN repo-graph root.
#[cfg(test)]
pub(crate) mod test_support {
    use std::path::{Path, PathBuf};

    /// Pin the repo-graph root to `<dir>/repo-graphs` for the pin's lifetime: holds the crate-wide
    /// env WRITE lock, sets `WICKED_ESTATE_REPO_GRAPH_ROOT` (precedence 1 — it outranks any bound
    /// state home and the default home alike), and restores the previous value on drop. What a
    /// test gets: a deterministic root whatever thread binding or process env is live, and
    /// hermeticity — nothing resolves into, or is minted under, a real home. Do not take the env
    /// lock again while holding a pin (`RwLock` is not reentrant).
    #[must_use = "the pin lasts only as long as this guard is held"]
    pub(crate) struct GraphRootPin {
        _env: std::sync::RwLockWriteGuard<'static, ()>,
        prev: Option<std::ffi::OsString>,
        pub root: PathBuf,
    }

    impl GraphRootPin {
        pub(crate) fn at(dir: &Path) -> Self {
            let env = super::REPO_GRAPH_ROOT_ENV_LOCK
                .write()
                .unwrap_or_else(|p| p.into_inner());
            let prev = std::env::var_os(super::REPO_GRAPH_ROOT_ENV);
            let root = dir.join(super::REPO_GRAPHS_DIRNAME);
            std::fs::create_dir_all(&root).unwrap();
            std::env::set_var(super::REPO_GRAPH_ROOT_ENV, &root);
            GraphRootPin {
                _env: env,
                prev,
                root,
            }
        }
    }

    impl Drop for GraphRootPin {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => std::env::set_var(super::REPO_GRAPH_ROOT_ENV, v),
                None => std::env::remove_var(super::REPO_GRAPH_ROOT_ENV),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wicked_apps_core::open_store;

    /// The run's lease re-take, a refusal as the message the run is failed with.
    #[cfg(all(unix, feature = "postgres"))]
    fn lease_team_graph(db: &Path, run_id: &str, base: &str) -> Result<(), String> {
        retake_team_graph(db, run_id, base).map_err(|e| e.message(run_id, base))
    }

    /// A fresh scratch dir, keyed per test name + pid + thread (never reused across the pooled
    /// test threads).
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wicked-cg-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A repo graph at `db` recording `commit` as the indexed commit.
    fn graph_at(db: &Path, commit: &str) {
        use wicked_apps_core::GraphWrite;
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let mut g = open_store(Some(&db.to_string_lossy())).unwrap();
        g.set_repo_info(&wicked_estate_core::RepoInfo {
            commit: Some(commit.to_string()),
            ..Default::default()
        })
        .unwrap();
    }

    /// The live database a team-graph test runs against; skipped without one.
    #[cfg(all(unix, feature = "postgres"))]
    fn in_team_child(test: &str) -> bool {
        match std::env::var("TEST_POSTGRES_URL") {
            Ok(url) => crate::test_env::in_team_child(test, &url),
            Err(_) => crate::test_env::in_team_child_already(test),
        }
    }

    /// core#2173 (T11, D8): a team graph's index killed at its budget leaves the graph marked
    /// not-a-base on its schema (`repo_info.dirty`), so every later check fails closed.
    #[cfg(all(unix, feature = "postgres"))]
    #[test]
    fn team_pg_a_killed_index_leaves_the_team_graph_dirty() {
        if !in_team_child("code_graph::tests::team_pg_a_killed_index_leaves_the_team_graph_dirty") {
            return;
        }
        use wicked_apps_core::{GraphRead, GraphWrite};
        const OLD: &str = "3071a7632882ade840e3c73772eaf44288c6b4c3";
        const BASE: &str = "e9d64e746433a8db220597d6030772163ce984b9";
        let dir = scratch("team-pg-t11");
        let (repo, wt) = (dir.join("repo"), dir.join("wt"));
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        let id = GraphId {
            key: "t11".into(),
            repo_key: Some(format!("test/core-t11-{}", std::process::id())),
        };
        let spec = team_graph(&id).expect("team mode").expect("a graph spec");
        wicked_apps_core::open_graph_rw(&spec)
            .unwrap()
            .set_repo_info(&wicked_estate_core::RepoInfo {
                commit: Some(OLD.into()),
                ..Default::default()
            })
            .unwrap();
        let hangs = dir.join("hangs");
        // `exec`: the kill at the budget must reach the process that sleeps, or an orphaned
        // `sleep` outlives the test holding whatever the test process held.
        crate::test_env::install_stub(&hangs, "#!/bin/sh\nexec sleep 600\n");
        let err = index_at_base_with(
            &hangs.to_string_lossy(),
            &repo,
            &id,
            &wt,
            BASE,
            None,
            Some(std::time::Duration::from_secs(1)),
            "launch",
            false,
        )
        .unwrap_err();
        assert!(err.contains("exceeded its budget of 1s"), "{err}");
        let info = wicked_apps_core::open_graph_ro(&spec)
            .unwrap()
            .repo_info()
            .unwrap()
            .expect("repo info");
        assert!(info.dirty, "{info:?}");
        assert_eq!(info.commit.as_deref(), Some(OLD));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// core#2173 (T17, coord ruling 2): two daemons on one team store never index one team graph
    /// at once. [`BASE_INDEX_LOCK`] holds one process only; the graph's lock in the team store
    /// holds the second daemon's index (and its not-a-base mark) until the first one's ends. Each
    /// daemon is a child of this test binary; the stub indexer records an overlap.
    #[cfg(all(unix, feature = "postgres"))]
    #[test]
    fn team_pg_two_daemons_never_index_one_team_graph_at_once() {
        const TEST: &str =
            "code_graph::tests::team_pg_two_daemons_never_index_one_team_graph_at_once";
        const DAEMON_DIR: &str = "WICKED_CORE_TEST_DAEMON_DIR";
        const DAEMON_REPO_KEY: &str = "WICKED_CORE_TEST_DAEMON_REPO_KEY";
        if !in_team_child(TEST) {
            return;
        }
        let id = |repo_key: String| GraphId {
            key: "t17".into(),
            repo_key: Some(repo_key),
        };
        if let (Some(dir), Ok(repo_key)) =
            (std::env::var_os(DAEMON_DIR), std::env::var(DAEMON_REPO_KEY))
        {
            // One daemon: re-index the checkout into the team graph the test set up.
            let dir = PathBuf::from(dir);
            let indexed = index_checkout_with(
                &dir.join("indexer").to_string_lossy(),
                &dir.join("repo"),
                &id(repo_key),
                None,
                Some(crate::test_env::PATIENT),
                || Ok(Vec::new()),
            );
            assert!(matches!(indexed, Ok(CheckoutIndex::Indexed)), "{indexed:?}");
            return;
        }
        use wicked_apps_core::GraphWrite;
        let dir = scratch("team-pg-t17");
        std::fs::create_dir_all(dir.join("repo")).unwrap();
        let repo_key = format!("test/core-t17-{}", std::process::id());
        let spec = team_graph(&id(repo_key.clone()))
            .expect("team mode")
            .expect("a graph spec");
        wicked_apps_core::open_graph_rw(&spec)
            .unwrap()
            .set_repo_info(&wicked_estate_core::RepoInfo {
                commit: Some("3071a7632882ade840e3c73772eaf44288c6b4c3".into()),
                ..Default::default()
            })
            .unwrap();
        crate::test_env::install_stub(
            &dir.join("indexer"),
            &format!(
                "#!/bin/sh\nmkdir '{d}/busy' 2>/dev/null || echo overlap >> '{d}/overlap'\n\
                 sleep 5\nrmdir '{d}/busy' 2>/dev/null\nexit 0\n",
                d = dir.display()
            ),
        );
        let url = std::env::var(wicked_apps_core::STORE_URL_ENV).expect("team mode");
        let daemons: Vec<_> = (0..2)
            .map(|_| {
                crate::test_env::team_child(TEST, &url)
                    .env(DAEMON_DIR, &dir)
                    .env(DAEMON_REPO_KEY, &repo_key)
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for daemon in daemons {
            let out = daemon.wait_with_output().unwrap();
            let said = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(out.status.success() && said.contains("1 passed"), "{said}");
        }
        let overlap = dir.join("overlap").exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!overlap, "two daemons indexed one team graph at once");
    }

    /// core#2173 (T18, coord ruling on round 2): a mapping run's lease on one daemon holds the team
    /// graph against every other: daemon B's launch at another base answers Held, and its indexer
    /// never runs while daemon A's run holds the graph at its base.
    #[cfg(all(unix, feature = "postgres"))]
    #[test]
    fn team_pg_a_lease_on_one_daemon_holds_the_graph_against_another() {
        const TEST: &str =
            "code_graph::tests::team_pg_a_lease_on_one_daemon_holds_the_graph_against_another";
        const ROLE: &str = "WICKED_CORE_TEST_DAEMON_ROLE";
        const DIR: &str = "WICKED_CORE_TEST_DAEMON_DIR";
        const KEY: &str = "WICKED_CORE_TEST_DAEMON_REPO_KEY";
        const X: &str = "3071a7632882ade840e3c73772eaf44288c6b4c3";
        const Y: &str = "e9d64e746433a8db220597d6030772163ce984b9";
        if !in_team_child(TEST) {
            return;
        }
        let id = |key: String| GraphId {
            key: "t18".into(),
            repo_key: Some(key),
        };
        let wait_for = |p: &Path| {
            let since = std::time::Instant::now();
            while !p.exists() && since.elapsed() < std::time::Duration::from_secs(120) {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            assert!(p.exists(), "{}", p.display());
        };
        if let (Ok(role), Some(dir), Ok(key)) = (
            std::env::var(ROLE),
            std::env::var_os(DIR),
            std::env::var(KEY),
        ) {
            let dir = PathBuf::from(dir);
            let repo = dir.join("repo");
            let at = |base: &str, run: &str, mapping: bool| {
                index_at_base_with(
                    &dir.join("indexer").to_string_lossy(),
                    &repo,
                    &id(key.clone()),
                    &repo,
                    base,
                    None,
                    Some(crate::test_env::PATIENT),
                    run,
                    mapping,
                )
            };
            if role == "a" {
                // Daemon A: a mapping run based at X holds the graph until B has tried.
                let got = at(X, "run-a", true);
                assert_eq!(got, Ok(BaseIndex::Current));
                std::fs::write(dir.join("leased"), "").unwrap();
                wait_for(&dir.join("tried"));
                release_graph_lease("run-a");
            } else {
                // Daemon B: a launch based at Y.
                wait_for(&dir.join("leased"));
                let got = at(Y, "run-b", false);
                std::fs::write(dir.join("tried"), format!("{got:?}")).unwrap();
            }
            return;
        }
        use wicked_apps_core::GraphWrite;
        let dir = scratch("team-pg-t18");
        std::fs::create_dir_all(dir.join("repo")).unwrap();
        let key = format!("test/core-t18-{}", std::process::id());
        let spec = team_graph(&id(key.clone()))
            .expect("team mode")
            .expect("a graph spec");
        wicked_apps_core::open_graph_rw(&spec)
            .unwrap()
            .set_repo_info(&wicked_estate_core::RepoInfo {
                commit: Some(X.into()),
                ..Default::default()
            })
            .unwrap();
        crate::test_env::install_stub(
            &dir.join("indexer"),
            &format!("#!/bin/sh\ntouch '{}/indexed'\nexit 0\n", dir.display()),
        );
        let url = std::env::var(wicked_apps_core::STORE_URL_ENV).expect("team mode");
        let daemons: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|role| {
                crate::test_env::team_child(TEST, &url)
                    .env(ROLE, role)
                    .env(DIR, &dir)
                    .env(KEY, &key)
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for daemon in daemons {
            let out = daemon.wait_with_output().unwrap();
            let said = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(out.status.success() && said.contains("1 passed"), "{said}");
        }
        let tried = std::fs::read_to_string(dir.join("tried")).unwrap();
        let indexed = dir.join("indexed").exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            !indexed,
            "daemon B re-indexed a graph a run on daemon A holds ({tried})"
        );
        assert!(tried.starts_with("Ok(Held("), "{tried}");
    }

    /// core#2173 (T19, coord R-B r1 W20): a re-lease while another daemon waits to move the graph
    /// keeps the run's hold, so the graph never moves under the run. The other daemon is a second
    /// session (psql) waiting for (schema, X) EXCLUSIVE, as a writer moving the graph off X takes
    /// it. A re-lease that dropped the hold before taking a new one let that writer in, and the
    /// run's own lease was then refused.
    #[cfg(all(unix, feature = "postgres"))]
    #[test]
    fn team_pg_a_re_lease_keeps_the_hold_against_a_waiting_mover() {
        const TEST: &str =
            "code_graph::tests::team_pg_a_re_lease_keeps_the_hold_against_a_waiting_mover";
        const X: &str = "3071a7632882ade840e3c73772eaf44288c6b4c3";
        if !in_team_child(TEST) {
            return;
        }
        use wicked_apps_core::GraphWrite;
        let url = std::env::var(wicked_apps_core::STORE_URL_ENV).expect("team mode");
        let id = GraphId {
            key: "t19".into(),
            repo_key: Some(format!("test/core-t19-{}", std::process::id())),
        };
        let spec = team_graph(&id).expect("team mode").expect("a graph spec");
        wicked_apps_core::open_graph_rw(&spec)
            .unwrap()
            .set_repo_info(&wicked_estate_core::RepoInfo {
                commit: Some(X.into()),
                ..Default::default()
            })
            .unwrap();
        let db = PathBuf::from(&spec);
        lease_team_graph(&db, "run-t19", X).expect("the first lease");
        let schema = spec
            .split("schema=")
            .nth(1)
            .and_then(|s| s.split('&').next())
            .expect("a schema");
        let app = format!("core-t19-{}", std::process::id());
        let psql = |sql: &str| {
            use wicked_apps_core::HardenedCommand;
            let mut c = std::process::Command::new("psql");
            c.hardened().args([
                "-X",
                "-q",
                "-t",
                "-A",
                "-v",
                "ON_ERROR_STOP=1",
                &url,
                "-c",
                sql,
            ]);
            c
        };
        let mut mover = psql(&format!(
            "SELECT pg_catalog.pg_advisory_lock(pg_catalog.hashtextextended(\
             'wicked-core.graph-lease:{schema}:{X}', 0)); SELECT 'moved';"
        ))
        .env("PGAPPNAME", &app)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("psql");
        let waiting = || {
            let out = psql(&format!(
                "SELECT count(*) FROM pg_catalog.pg_stat_activity \
                 WHERE application_name = '{app}' AND wait_event_type = 'Lock'"
            ))
            .output()
            .unwrap();
            String::from_utf8_lossy(&out.stdout).trim() == "1"
        };
        let since = std::time::Instant::now();
        while !waiting() {
            assert!(
                since.elapsed() < std::time::Duration::from_secs(60)
                    && mover.try_wait().unwrap().is_none(),
                "the mover never waited for the graph"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let relet: Vec<_> = (0..3)
            .map(|_| lease_team_graph(&db, "run-t19", X))
            .collect();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let still_waiting = mover.try_wait().unwrap().is_none() && waiting();
        release_graph_lease("run-t19");
        let out = mover.wait_with_output().unwrap();
        assert!(relet.iter().all(Result::is_ok), "{relet:?}");
        assert!(
            still_waiting,
            "another daemon took the graph while the run held it at its base"
        );
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("moved"),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// core#2182 (coord condition B): at most [`LEASE_READ_SLOTS`] bounded provenance reads are
    /// counted at once; a third waits for a slot, within the check's own bound, and takes one as
    /// soon as it is freed. A
    /// slot held past [`LEASE_READ_STALE`] (a read stuck on a connection that never answers) no
    /// longer counts, so it never holds every later check off.
    #[test]
    fn the_bounded_lease_reads_take_at_most_two_connections_at_once() {
        use std::time::{Duration, Instant};
        assert_eq!(LEASE_READ_SLOTS, 2);
        let a = lease_read_slot(Duration::from_millis(10)).expect("a slot");
        let b = lease_read_slot(Duration::from_millis(10)).expect("a slot");
        assert!(
            lease_read_slot(Duration::from_millis(50)).is_none(),
            "a third read ran at once"
        );
        // A read waiting for a slot is woken when one is freed, well within its wait.
        let third = std::thread::spawn(|| {
            let t = Instant::now();
            lease_read_slot(Duration::from_secs(5)).map(|slot| (slot, t.elapsed()))
        });
        std::thread::sleep(Duration::from_millis(200));
        drop(a);
        let (c, waited) = third.join().unwrap().expect("a freed slot was not taken");
        assert!(
            waited < Duration::from_millis(900),
            "a waiting read was not woken by a freed slot: {waited:?}"
        );
        // A slot held past LEASE_READ_STALE no longer counts.
        let stuck = Instant::now()
            .checked_sub(LEASE_READ_STALE + Duration::from_secs(1))
            .expect("an uptime past the stale bound");
        LEASE_READS.0.lock().unwrap().insert(c.0, stuck);
        let d = lease_read_slot(Duration::from_millis(50));
        assert!(d.is_some(), "a stuck read held a slot for good");
        // A lease check reads only through a slot: with both held, it is refused within its
        // bound, and never reads.
        let t = Instant::now();
        let refused = graph_at_lease_base("run-slots", "/srv/never-read.db", "c0ffee");
        assert!(
            refused
                .as_ref()
                .is_err_and(|e| e.contains("no read slot freed in time")),
            "{refused:?}"
        );
        assert!(
            t.elapsed() < LEASE_READ_WAIT + Duration::from_secs(1),
            "{:?}",
            t.elapsed()
        );
        drop((b, c, d));
        assert!(LEASE_READS.0.lock().unwrap().is_empty());
    }

    /// core#2182 (T27, R-A r2): a re-take for a wait the run gave up while it read the graph (a
    /// release, then a resume's newer wait, between its last check and its hold going in) never
    /// puts the hold in, and leaves the newer wait alone.
    #[cfg(all(unix, feature = "postgres"))]
    #[test]
    fn team_pg_a_wait_given_up_never_publishes_its_lease() {
        const TEST: &str = "code_graph::tests::team_pg_a_wait_given_up_never_publishes_its_lease";
        const X: &str = "3071a7632882ade840e3c73772eaf44288c6b4c3";
        const RUN: &str = "run-t27";
        if !in_team_child(TEST) {
            return;
        }
        use wicked_apps_core::GraphWrite;
        let id = GraphId {
            key: "t27".into(),
            repo_key: Some(format!("test/core-t27-{}", std::process::id())),
        };
        let spec = team_graph(&id).expect("team mode").expect("a graph spec");
        wicked_apps_core::open_graph_rw(&spec)
            .unwrap()
            .set_repo_info(&wicked_estate_core::RepoInfo {
                commit: Some(X.into()),
                ..Default::default()
            })
            .unwrap();
        let db = PathBuf::from(&spec);
        let old = begin_team_lease_wait(RUN).expect("a wait");
        let writer = wicked_apps_core::lock_team_graph(&spec)
            .unwrap()
            .expect("the write lock");
        let newer = std::sync::Arc::new(Mutex::new(None));
        let set = newer.clone();
        *BEFORE_LEASE_PUBLISHED.lock().unwrap() = Some(Box::new(move || {
            release_graph_lease(RUN);
            *set.lock().unwrap() = begin_team_lease_wait(RUN);
        }));
        let stale = lease_team_graph_with(&db, RUN, X, true, Some(old));
        drop(writer);
        let newer = newer.lock().unwrap().expect("a newer wait");
        let published = holds_team_lease(RUN);
        let newer_kept = team_lease_wait_current(RUN, newer);
        release_graph_lease(RUN);
        assert_eq!(stale, Ok(false));
        assert!(!published, "a wait the run gave up put its hold in");
        assert!(newer_kept, "a wait the run gave up ended its newer wait");
    }

    /// core#2173 (T21, coord R-B r2 W20): a lease whose server session ended (a restart, a terminated
    /// backend, a dropped connection) is never taken as live. The store ends the session, another
    /// daemon moves the graph X -> Y, and then the run's next read and its re-lease are refused.
    #[cfg(all(unix, feature = "postgres"))]
    #[test]
    fn team_pg_a_lease_whose_session_died_is_never_taken_as_live() {
        const TEST: &str =
            "code_graph::tests::team_pg_a_lease_whose_session_died_is_never_taken_as_live";
        const X: &str = "3071a7632882ade840e3c73772eaf44288c6b4c3";
        const Y: &str = "e9d64e746433a8db220597d6030772163ce984b9";
        if !in_team_child(TEST) {
            return;
        }
        use wicked_apps_core::GraphWrite;
        let url = std::env::var(wicked_apps_core::STORE_URL_ENV).expect("team mode");
        let id = GraphId {
            key: "t21".into(),
            repo_key: Some(format!("test/core-t21-{}", std::process::id())),
        };
        let spec = team_graph(&id).expect("team mode").expect("a graph spec");
        let at = |commit: &str| {
            wicked_apps_core::open_graph_rw(&spec)
                .unwrap()
                .set_repo_info(&wicked_estate_core::RepoInfo {
                    commit: Some(commit.into()),
                    ..Default::default()
                })
                .unwrap()
        };
        at(X);
        let db = PathBuf::from(&spec);
        lease_team_graph(&db, "run-t21", X).expect("the first lease");
        let schema = crate::test_env::schema_of(&spec);
        assert_eq!(
            crate::test_env::lease_sessions(&url, &schema, X, true).len(),
            1,
            "the store ends the lease's session"
        );
        // Another daemon moves the graph X -> Y: with the lease gone, its claim on X is granted.
        let claim = wicked_apps_core::claim_team_graph_base(&spec, X)
            .unwrap()
            .expect("no lease holds the graph at X any more");
        at(Y);
        drop(claim);
        // The next read: a Tool step bound to the graph, and the check before a unit or a result.
        let step =
            lock_tool_step_graph("run-t21", &["domain-build".into(), spec.clone()]).map(|_| ());
        let reads = [
            check_run_team_lease("run-t21"),
            check_run_team_lease("run-t21"),
        ];
        let relet = lease_team_graph(&db, "run-t21", X);
        release_graph_lease("run-t21");
        assert!(
            step.as_ref().is_err_and(|e| e.contains("lost its hold")),
            "a Tool step read the graph on a lease whose session died: {step:?}"
        );
        assert!(
            reads
                .iter()
                .all(|r| r.as_ref().is_err_and(|e| e.contains("lost its hold"))),
            "a lease whose session died was taken as live: {reads:?}"
        );
        assert!(
            relet.as_ref().is_err_and(|e| e.contains("not its base")),
            "a lease whose session died was taken as live: {relet:?}"
        );
    }

    /// core#2173 (T22, coord R-B r2): a healthy lease still reads. Re-leases and read checks keep
    /// the same server session (the hold is never taken again), and a Tool step bound to the graph
    /// runs.
    #[cfg(all(unix, feature = "postgres"))]
    #[test]
    fn team_pg_a_live_lease_passes_its_checks_on_the_same_session() {
        const TEST: &str =
            "code_graph::tests::team_pg_a_live_lease_passes_its_checks_on_the_same_session";
        const X: &str = "3071a7632882ade840e3c73772eaf44288c6b4c3";
        if !in_team_child(TEST) {
            return;
        }
        use wicked_apps_core::GraphWrite;
        let url = std::env::var(wicked_apps_core::STORE_URL_ENV).expect("team mode");
        let id = GraphId {
            key: "t22".into(),
            repo_key: Some(format!("test/core-t22-{}", std::process::id())),
        };
        let spec = team_graph(&id).expect("team mode").expect("a graph spec");
        wicked_apps_core::open_graph_rw(&spec)
            .unwrap()
            .set_repo_info(&wicked_estate_core::RepoInfo {
                commit: Some(X.into()),
                ..Default::default()
            })
            .unwrap();
        let db = PathBuf::from(&spec);
        let schema = crate::test_env::schema_of(&spec);
        lease_team_graph(&db, "run-t22", X).expect("the first lease");
        let before = crate::test_env::lease_sessions(&url, &schema, X, false);
        let checks: Vec<_> = (0..3)
            .flat_map(|_| {
                [
                    lease_team_graph(&db, "run-t22", X),
                    check_run_team_lease("run-t22"),
                ]
            })
            .collect();
        let step = lock_tool_step_graph("run-t22", &["domain-build".into(), spec.clone()])
            .map(|held| held.len());
        let after = crate::test_env::lease_sessions(&url, &schema, X, false);
        release_graph_lease("run-t22");
        let released = crate::test_env::lease_sessions(&url, &schema, X, false);
        assert!(checks.iter().all(Result::is_ok), "{checks:?}");
        assert_eq!(step, Ok(1), "the step runs under the graph's write lock");
        assert_eq!(before.len(), 1, "{before:?}");
        assert_eq!(before, after, "the hold was taken again on another session");
        assert!(released.is_empty(), "{released:?}");
    }

    /// core#2173 (T25, coord R-B r2 fold F3): a store that does not answer holds only the lease
    /// check of the run whose graph it is, and only for a bounded time: another run's check and
    /// release go on meanwhile. Another session holds the slow graph's provenance table locked.
    #[cfg(all(unix, feature = "postgres"))]
    #[test]
    fn team_pg_a_slow_store_holds_one_runs_check_and_never_anothers() {
        const TEST: &str =
            "code_graph::tests::team_pg_a_slow_store_holds_one_runs_check_and_never_anothers";
        const X: &str = "3071a7632882ade840e3c73772eaf44288c6b4c3";
        if !in_team_child(TEST) {
            return;
        }
        use std::time::{Duration, Instant};
        use wicked_apps_core::GraphWrite;
        let url = std::env::var(wicked_apps_core::STORE_URL_ENV).expect("team mode");
        let spec_of = |key: &str| {
            team_graph(&GraphId {
                key: key.into(),
                repo_key: Some(format!("test/core-{key}-{}", std::process::id())),
            })
            .expect("team mode")
            .expect("a graph spec")
        };
        let (slow, fast) = (spec_of("t25a"), spec_of("t25b"));
        for (spec, run) in [(&slow, "run-t25-slow"), (&fast, "run-t25-fast")] {
            wicked_apps_core::open_graph_rw(spec)
                .unwrap()
                .set_repo_info(&wicked_estate_core::RepoInfo {
                    commit: Some(X.into()),
                    ..Default::default()
                })
                .unwrap();
            lease_team_graph(&PathBuf::from(spec), run, X).expect("a lease");
        }
        let schema = crate::test_env::schema_of(&slow);
        let app = format!("core-t25-{}", std::process::id());
        let mut blocker = crate::test_env::psql(
            &url,
            &format!(
                "BEGIN; LOCK TABLE \"{schema}\".meta IN ACCESS EXCLUSIVE MODE; \
                 SELECT pg_catalog.pg_sleep(25); COMMIT;"
            ),
        );
        let mut blocker = blocker
            .env("PGAPPNAME", &app)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("psql");
        let in_app = |sql: &str| {
            let out = crate::test_env::psql(
                &url,
                &format!("{sql} FROM pg_catalog.pg_stat_activity WHERE application_name = '{app}'"),
            )
            .output()
            .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let since = Instant::now();
        while in_app("SELECT count(*) FILTER (WHERE wait_event = 'PgSleep')") != "1" {
            assert!(
                since.elapsed() < Duration::from_secs(60) && blocker.try_wait().unwrap().is_none(),
                "the blocker never held the table"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        let slow_check = std::thread::spawn(|| {
            let t = Instant::now();
            (check_run_team_lease("run-t25-slow"), t.elapsed())
        });
        std::thread::sleep(Duration::from_millis(500));
        let t = Instant::now();
        let fast_check = check_run_team_lease("run-t25-fast");
        release_graph_lease("run-t25-fast");
        let fast_took = t.elapsed();
        let (slow_result, slow_took) = slow_check.join().unwrap();
        release_graph_lease("run-t25-slow");
        // core#2182 (W6): the check's read itself ended on the server (`statement_timeout`), so no
        // thread is left waiting on the store with a pooled connection while the blocker holds.
        std::thread::sleep(Duration::from_secs(1));
        let left_waiting = in_app(&format!(
            "SELECT (SELECT count(*) FROM pg_catalog.pg_locks l WHERE NOT l.granted AND \
             l.relation = '\"{schema}\".meta'::regclass) AS waiting, count(*) AS blocker"
        ));
        let _ = in_app("SELECT count(pg_catalog.pg_terminate_backend(pid))");
        let _ = blocker.wait();
        assert!(
            fast_check.is_ok() && fast_took < Duration::from_secs(5),
            "another run's check waited on a slow store: {fast_check:?} after {fast_took:?}"
        );
        assert_eq!(
            left_waiting.split('|').next().map(str::trim),
            Some("0"),
            "a check that gave up left its read waiting on the store: {left_waiting}"
        );
        assert!(
            slow_result.is_err() && slow_took < Duration::from_secs(20),
            "a check on a store that did not answer was not bounded: {slow_result:?} after \
             {slow_took:?}"
        );
    }

    /// core#2173 (T10, D9): a team graph keeps no snapshot at a run's base. Read at the commit it
    /// holds it is the run's graph; a run based elsewhere scores as with no graph (100), saying
    /// there is no snapshot.
    #[cfg(all(unix, feature = "postgres"))]
    #[test]
    fn team_pg_a_team_graph_off_the_run_base_scores_without_a_graph() {
        if !in_team_child(
            "code_graph::tests::team_pg_a_team_graph_off_the_run_base_scores_without_a_graph",
        ) {
            return;
        }
        use wicked_apps_core::GraphWrite;
        const A: &str = "3071a7632882ade840e3c73772eaf44288c6b4c3";
        const B: &str = "e9d64e746433a8db220597d6030772163ce984b9";
        let id = GraphId {
            key: "t10".into(),
            repo_key: Some(format!("test/core-t10-{}", std::process::id())),
        };
        let spec = team_graph(&id).expect("team mode").expect("a graph spec");
        wicked_apps_core::open_graph_rw(&spec)
            .unwrap()
            .set_repo_info(&wicked_estate_core::RepoInfo {
                commit: Some(A.into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(existing_code_graph(&id), Some(PathBuf::from(&spec)));
        assert_eq!(graph_at_base(Path::new(&spec), A), Ok(PathBuf::from(&spec)));
        let why = graph_at_base(Path::new(&spec), B).unwrap_err();
        assert!(why.contains("no snapshot"), "{why}");
        let plan = crate::plan::PlanSteps {
            steps: vec![crate::plan::PlanStep {
                catalog: "build".into(),
                id: "build".into(),
                ..Default::default()
            }],
            touch: Some(vec!["src/lib.rs".into()]),
            ..Default::default()
        };
        let on_base = crate::plan_gate::intent_score_for_run(&plan, Some(&id), Some(A));
        assert!(
            on_base.assessment.signals.is_some(),
            "{:?}",
            on_base.assessment.reasons
        );
        let scored = crate::plan_gate::intent_score_for_run(&plan, Some(&id), Some(B));
        assert_eq!(scored.assessment.score, 100);
        assert!(scored.assessment.signals.is_none());
        assert!(
            scored
                .assessment
                .reasons
                .iter()
                .any(|r| r.contains("no snapshot")),
            "{:?}",
            scored.assessment.reasons
        );
    }

    #[cfg(unix)]
    fn age(db: &Path, base: &str) -> crate::review_scale::GraphAge {
        let s = wicked_apps_core::open_graph_ro(&db.to_string_lossy()).unwrap();
        crate::review_scale::graph_age(&s, base)
    }

    #[cfg(unix)]
    fn checkout_git(repo: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .hardened()
            .arg("-C")
            .arg(repo)
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
            ])
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    #[cfg(unix)]
    fn committed_checkout(repo: &Path) -> String {
        std::fs::create_dir_all(repo).unwrap();
        checkout_git(repo, &["init", "--quiet"]);
        checkout_git(repo, &["config", "user.name", "Checkout test"]);
        checkout_git(repo, &["config", "user.email", "checkout@example.invalid"]);
        std::fs::write(repo.join("tracked.rs"), "fn original() {}\n").unwrap();
        checkout_git(repo, &["add", "tracked.rs"]);
        checkout_git(repo, &["commit", "--quiet", "-m", "initial"]);
        checkout_git(repo, &["rev-parse", "HEAD"])
    }

    #[cfg(unix)]
    fn checkout_reindex_ages(
        tag: &str,
        before: impl FnOnce(&Path),
        during: &str,
    ) -> (
        String,
        String,
        crate::review_scale::GraphAge,
        crate::review_scale::GraphAge,
    ) {
        let dir = scratch(tag);
        let repo = dir.join("repo");
        let head = committed_checkout(&repo);
        before(&repo);
        let root = dir.join("graphs");
        let key = mint_repo_graph_key(tag);
        let db = repo_graph_db_at(&root, &key);
        graph_at(&db, "old-commit");
        let fresh = dir.join("fresh.db");
        graph_at(&fresh, &head);
        let bin = dir.join("indexer");
        crate::test_env::install_stub(
            &bin,
            &format!(
                "#!/bin/sh\nset -e\n{during}\ncp '{}' \"$4\"\n",
                fresh.display()
            ),
        );
        assert_eq!(
            index_checkout_with(
                &bin.to_string_lossy(),
                &repo,
                &GraphId::local(&key),
                Some(&root),
                Some(crate::test_env::PATIENT),
                || Ok(vec![]),
            ),
            Ok(CheckoutIndex::Indexed)
        );
        assert!(!checkout_index_in_flight(&db));
        let after = checkout_git(&repo, &["rev-parse", "HEAD"]);
        let ages = (age(&db, &head), age(&db, &after));
        let _ = std::fs::remove_dir_all(dir);
        (head, after, ages.0, ages.1)
    }

    /// core#2093: an indexer stub that writes a graph at `commit` over `--db` (what a real index
    /// of a tree at that commit records).
    #[cfg(unix)]
    fn indexer_writing(dir: &Path, name: &str, commit: &str) -> PathBuf {
        let graph = dir.join(format!("{name}.db"));
        graph_at(&graph, commit);
        let bin = dir.join(format!("index-{name}"));
        crate::test_env::install_stub(
            &bin,
            &format!("#!/bin/sh\ncp '{}' \"$4\"\n", graph.display()),
        );
        bin
    }

    #[cfg(unix)]
    fn registered(id: &str, key: &str, root: &Path) -> crate::repo::RepoEntry {
        crate::repo::RepoEntry {
            id: id.to_string(),
            name: id.to_string(),
            graph_key: key.to_string(),
            root_path: root.to_string_lossy().into_owned(),
            default_branch: "main".to_string(),
            registered_at: 1,
            code_graph_db: String::new(),
            findings: Vec::new(),
            seat_layers: Vec::new(),
            seat_layers_off: Vec::new(),
            seat_base_image: None,
            seat_memory: None,
            git_url: None,
            repo_key: None,
        }
    }

    /// A code-changing run parked at its plan gate, as its row is stored.
    #[cfg(unix)]
    fn parked(id: &str, repo: &str, base: &str) -> crate::domain::AgentSession {
        crate::domain::AgentSession {
            repo_ref: Some(repo.to_string()),
            status: crate::domain::SessionStatus::AwaitingHuman,
            base_commit: Some(base.to_string()),
            team_plan: Some(crate::plan_gate::launched_state("bug")),
            ..crate::actor::sessions_detail_fold_tests::session(id)
        }
    }

    /// A launch's D8 for `run` at `base` (the stub ignores the tree it is handed).
    #[cfg(unix)]
    fn d8(
        bin: &Path,
        repo: &Path,
        key: &str,
        root: &Path,
        base: &str,
        run: &str,
    ) -> Result<BaseIndex, String> {
        index_at_base_with(
            &bin.to_string_lossy(),
            repo,
            &GraphId::local(key),
            repo,
            base,
            Some(root),
            Some(crate::test_env::PATIENT),
            run,
            false,
        )
    }

    /// Crew's repo watcher: the engine's checkout re-index with the real hold rule.
    #[cfg(unix)]
    fn watcher_index(
        bin: &Path,
        repo: &Path,
        key: &str,
        root: &Path,
        daemon: &dyn GraphRead,
        repo_id: &str,
    ) -> Result<CheckoutIndex, String> {
        index_checkout_with(
            &bin.to_string_lossy(),
            repo,
            &GraphId::local(key),
            Some(root),
            Some(crate::test_env::PATIENT),
            || crate::repo::active_runs_on_repo(daemon, repo_id).map_err(|e| e.to_string()),
        )
    }

    /// The run's settled-diff re-score at its base, as the engine runs it while the run is parked.
    #[cfg(unix)]
    fn settled_score(key: &str, base: &str) -> crate::review_scale::Assessment {
        crate::plan_gate::diff_score_for_run(
            &["tracked.rs".to_string()],
            Some(&GraphId::local(key)),
            Some(base),
        )
        .assessment
    }

    #[cfg(unix)]
    fn fails_closed(a: &crate::review_scale::Assessment) -> bool {
        a.reasons.iter().any(|r| r.starts_with("fail closed"))
    }

    /// A checkout at main with a PR commit beside it, its graph indexed at main (onboarding).
    #[cfg(unix)]
    fn pr_fixture(
        tag: &str,
    ) -> (
        PathBuf,
        test_support::GraphRootPin,
        PathBuf,
        String,
        String,
        String,
        PathBuf,
    ) {
        let dir = scratch(tag);
        let pin = test_support::GraphRootPin::at(&dir);
        let repo = dir.join("repo");
        let main = committed_checkout(&repo);
        checkout_git(&repo, &["switch", "--quiet", "-c", "pr"]);
        std::fs::write(repo.join("tracked.rs"), "fn original() {}\nfn fixed() {}\n").unwrap();
        checkout_git(&repo, &["commit", "--quiet", "-am", "the PR"]);
        let pr_head = checkout_git(&repo, &["rev-parse", "HEAD"]);
        checkout_git(&repo, &["switch", "--quiet", "-"]);
        assert_eq!(checkout_git(&repo, &["rev-parse", "HEAD"]), main);
        let key = mint_repo_graph_key(tag);
        let db = repo_graph_db_at(&pin.root, &key);
        graph_at(&db, &main);
        (dir, pin, repo, main, pr_head, key, db)
    }

    /// core#2093 (a): a "Revise this PR" run starts at the PR head, and its launch (D8) indexes the
    /// repo graph there. Parked at its plan gate it holds nothing, so crew's watcher re-indexes the
    /// checkout (main); the run is still scored after (its settled diff, while parked and after),
    /// and reads its base from the snapshot that re-index took first. Once the run ends, the next
    /// re-index sweeps the snapshot.
    #[cfg(unix)]
    #[test]
    fn a_parked_revise_run_reads_its_pr_head_from_a_snapshot_2093() {
        use wicked_apps_core::ToNode;
        let (dir, pin, repo, main, pr_head, key, db) = pr_fixture("snap-revise");
        let index_pr = indexer_writing(&dir, "pr", &pr_head);
        let index_main = indexer_writing(&dir, "main", &main);
        let run = "revise-2093a";
        assert_eq!(
            d8(&index_pr, &repo, &key, &pin.root, &pr_head, run),
            Ok(BaseIndex::Indexed)
        );
        let mut daemon = open_store(Some(":memory:")).unwrap();
        crate::domain::put_nodes(
            &mut daemon,
            &[
                registered("snap-revise", &key, &repo).to_node(),
                parked(run, "snap-revise", &pr_head).to_node(),
            ],
        )
        .unwrap();
        let watch = || watcher_index(&index_main, &repo, &key, &pin.root, &daemon, "snap-revise");
        assert_eq!(
            watch(),
            Ok(CheckoutIndex::Indexed),
            "a parked run holds nothing"
        );
        assert_eq!(age(&db, &main), crate::review_scale::GraphAge::Current);
        let snapshot = base_snapshot_path(&db, &pr_head).unwrap();
        assert!(snapshot.is_file(), "no snapshot at the PR head");
        assert_eq!(
            age(&snapshot, &pr_head),
            crate::review_scale::GraphAge::Current
        );
        let scored = settled_score(&key, &pr_head);
        assert!(
            scored.score < 70 && !fails_closed(&scored),
            "{:?}",
            scored.reasons
        );
        // The run ends: the next re-index sweeps its snapshot.
        release_graph_lease(run);
        assert_eq!(watch(), Ok(CheckoutIndex::Indexed));
        assert!(!snapshot.exists(), "an ended run's snapshot was kept");
        drop(pin);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// core#2093 (b), (c): a registered clone behind `origin` lifts an ordinary run's base to the
    /// remote tip (`resolve_run_base`), so its base is not the checkout's HEAD from launch. Parked at
    /// its plan gate, it does not hold the graph (the watcher's index runs), and its later scores
    /// read the tip from the snapshot.
    #[cfg(unix)]
    #[test]
    fn a_lifted_run_on_a_behind_clone_reads_its_base_from_a_snapshot_2093() {
        use wicked_apps_core::ToNode;
        let dir = scratch("snap-lifted");
        let pin = test_support::GraphRootPin::at(&dir);
        let origin = dir.join("origin");
        let first = committed_checkout(&origin);
        let clone = dir.join("clone");
        checkout_git(
            &dir,
            &[
                "clone",
                "--quiet",
                &origin.to_string_lossy(),
                &clone.to_string_lossy(),
            ],
        );
        std::fs::write(
            origin.join("tracked.rs"),
            "fn original() {}\nfn landed() {}\n",
        )
        .unwrap();
        checkout_git(&origin, &["commit", "--quiet", "-am", "landed upstream"]);
        let tip = checkout_git(&origin, &["rev-parse", "HEAD"]);
        let run = "ordinary-2093b";
        let base = crate::repo::resolve_run_base(&clone.to_string_lossy(), None, run).unwrap();
        assert!(
            base.lifted && base.commit == tip && base.local_head == first,
            "{base:?}"
        );
        let key = mint_repo_graph_key("snap-lifted");
        let db = repo_graph_db_at(&pin.root, &key);
        graph_at(&db, &first);
        let index_tip = indexer_writing(&dir, "tip", &tip);
        let index_clone = indexer_writing(&dir, "clone", &first);
        assert_eq!(
            d8(&index_tip, &clone, &key, &pin.root, &base.commit, run),
            Ok(BaseIndex::Indexed)
        );
        let mut daemon = open_store(Some(":memory:")).unwrap();
        crate::domain::put_nodes(
            &mut daemon,
            &[
                registered("snap-lifted", &key, &clone).to_node(),
                parked(run, "snap-lifted", &tip).to_node(),
            ],
        )
        .unwrap();
        assert_eq!(
            watcher_index(
                &index_clone,
                &clone,
                &key,
                &pin.root,
                &daemon,
                "snap-lifted"
            ),
            Ok(CheckoutIndex::Indexed),
            "a parked ordinary run off the checkout's HEAD holds nothing"
        );
        assert_eq!(age(&db, &first), crate::review_scale::GraphAge::Current);
        let scored = settled_score(&key, &tip);
        assert!(
            scored.score < 70 && !fails_closed(&scored),
            "{:?}",
            scored.reasons
        );
        release_graph_lease(run);
        drop(pin);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// core#2093 (e): a run whose base the graph never had (its D8 failed, so the graph was marked
    /// not-a-base) gets no snapshot, and its later score fails closed with the graph's reason.
    #[cfg(unix)]
    #[test]
    fn a_run_whose_base_index_failed_gets_no_snapshot_and_fails_closed_2093() {
        use wicked_apps_core::ToNode;
        let (dir, pin, repo, main, pr_head, key, db) = pr_fixture("snap-never");
        let failing = dir.join("index-fails");
        crate::test_env::install_stub(&failing, "#!/bin/sh\nexit 1\n");
        let index_main = indexer_writing(&dir, "main", &main);
        let run = "never-2093e";
        assert!(d8(&failing, &repo, &key, &pin.root, &pr_head, run).is_err());
        let mut daemon = open_store(Some(":memory:")).unwrap();
        crate::domain::put_nodes(
            &mut daemon,
            &[
                registered("snap-never", &key, &repo).to_node(),
                parked(run, "snap-never", &pr_head).to_node(),
            ],
        )
        .unwrap();
        assert_eq!(
            watcher_index(&index_main, &repo, &key, &pin.root, &daemon, "snap-never"),
            Ok(CheckoutIndex::Indexed)
        );
        assert!(!base_snapshot_path(&db, &pr_head).unwrap().exists());
        let scored = settled_score(&key, &pr_head);
        assert!(
            fails_closed(&scored)
                && scored
                    .reasons
                    .iter()
                    .any(|r| r.contains("is not the run base")),
            "{:?}",
            scored.reasons
        );
        release_graph_lease(run);
        drop(pin);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A parked revise run at the PR head with its D8 done, and the watcher's re-index under `disk`.
    /// Returns the fixture, the run id and what the watcher answered.
    #[cfg(unix)]
    #[allow(clippy::type_complexity)]
    fn revise_watched_under(
        tag: &str,
        disk: Option<SnapshotDiskForTest>,
        before_watch: impl FnOnce(&Path),
    ) -> (
        (
            PathBuf,
            test_support::GraphRootPin,
            PathBuf,
            String,
            String,
            String,
            PathBuf,
        ),
        String,
        Result<CheckoutIndex, String>,
    ) {
        use wicked_apps_core::ToNode;
        let fixture = pr_fixture(tag);
        let (dir, pin, repo, main, pr_head, key, db) = &fixture;
        let index_pr = indexer_writing(dir, "pr", pr_head);
        let index_main = indexer_writing(dir, "main", main);
        let run = format!("{tag}-2093");
        assert_eq!(
            d8(&index_pr, repo, key, &pin.root, pr_head, &run),
            Ok(BaseIndex::Indexed)
        );
        let mut daemon = open_store(Some(":memory:")).unwrap();
        crate::domain::put_nodes(
            &mut daemon,
            &[
                registered(tag, key, repo).to_node(),
                parked(&run, tag, pr_head).to_node(),
            ],
        )
        .unwrap();
        before_watch(db.parent().unwrap());
        SNAPSHOT_DISK_FOR_TEST.with(|d| d.set(disk));
        let watched = watcher_index(&index_main, repo, key, &pin.root, &daemon, tag);
        SNAPSHOT_DISK_FOR_TEST.with(|d| d.set(None));
        (fixture, run, watched)
    }

    /// The free bytes of a 64 MiB test volume holding the snapshot files in `dir`.
    #[cfg(unix)]
    fn free_beside_snapshots(dir: &Path) -> Option<u64> {
        let used: u64 = std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(SNAPSHOT_INFIX))
            .map(|e| e.metadata().map_or(0, |m| m.len()))
            .sum();
        Some((64u64 << 20).saturating_sub(used))
    }

    /// core#2093: a snapshot over the size cap, one that would take the volume under the floor's
    /// free-space minimum (also with a minimum of 0 on a volume smaller than the graph), and a copy
    /// past its budget are not taken; the run's later score fails closed and says why.
    #[cfg(unix)]
    #[test]
    fn a_snapshot_skipped_for_disk_fails_the_score_closed_with_why_2093() {
        let steps = StepBudget::BOOT.max_steps;
        let cases = [
            (
                "snap-cap",
                SnapshotDiskForTest {
                    max_bytes: 0,
                    min_free: 0,
                    free: |_| None,
                    max_steps: steps,
                },
                "skipped for disk: the graph is",
            ),
            (
                "snap-floor",
                SnapshotDiskForTest {
                    max_bytes: u64::MAX,
                    min_free: 15 << 30,
                    free: |_| Some(1 << 30),
                    max_steps: steps,
                },
                "WICKED_FLOOR_MIN_FREE_GB",
            ),
            (
                "snap-full",
                SnapshotDiskForTest {
                    max_bytes: u64::MAX,
                    min_free: 0,
                    free: |_| Some(0),
                    max_steps: steps,
                },
                "skipped for disk: copying",
            ),
            (
                "snap-budget",
                SnapshotDiskForTest {
                    max_bytes: u64::MAX,
                    min_free: 0,
                    free: |_| None,
                    max_steps: 0,
                },
                "the copy failed: backup exceeded its step budget",
            ),
        ];
        for (tag, disk, says) in cases {
            let ((dir, pin, _, _, pr_head, key, db), run, watched) =
                revise_watched_under(tag, Some(disk), |_| {});
            assert_eq!(watched, Ok(CheckoutIndex::Indexed));
            assert!(
                !base_snapshot_path(&db, &pr_head).unwrap().exists(),
                "{tag}"
            );
            let scored = settled_score(&key, &pr_head);
            assert!(
                fails_closed(&scored)
                    && scored.reasons.iter().any(|r| {
                        r.contains("its snapshot at the run base was not taken: ")
                            && r.contains(says)
                    }),
                "{tag}: {:?}",
                scored.reasons
            );
            release_graph_lease(&run);
            drop(pin);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// core#2093 R-A: an ended run's snapshot is swept BEFORE the free space is read, so its space
    /// counts toward the copy a live run needs.
    #[cfg(unix)]
    #[test]
    fn an_ended_runs_snapshot_is_swept_before_the_free_space_is_read_2093() {
        let dead = "f".repeat(40);
        let disk = SnapshotDiskForTest {
            max_bytes: u64::MAX,
            min_free: 60 << 20,
            free: free_beside_snapshots,
            max_steps: StepBudget::BOOT.max_steps,
        };
        let ((dir, pin, _, _, pr_head, key, db), run, watched) =
            revise_watched_under("snap-reclaim", Some(disk), |key_dir| {
                // 8 MiB of an ended run's copy: with it, 64 - 8 < 60 MiB minimum.
                std::fs::write(
                    key_dir.join(format!("{CODE_GRAPH_DB_FILE}{SNAPSHOT_INFIX}{dead}.db")),
                    vec![0u8; 8 << 20],
                )
                .unwrap();
            });
        assert_eq!(watched, Ok(CheckoutIndex::Indexed));
        assert!(!base_snapshot_path(&db, &dead).unwrap().exists());
        assert!(
            base_snapshot_path(&db, &pr_head).unwrap().is_file(),
            "the live run's copy was skipped though the ended run's space was free to take"
        );
        let scored = settled_score(&key, &pr_head);
        assert!(
            scored.score < 70 && !fails_closed(&scored),
            "{:?}",
            scored.reasons
        );
        release_graph_lease(&run);
        drop(pin);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// core#2093 R-A: an ordinary run at the checkout's HEAD needs no copy while the checkout stays
    /// clean (the re-index proves the graph still at its base), and gets one once the checkout has
    /// edits (that re-index marks the graph not-a-base); its score stays real either way.
    #[cfg(unix)]
    #[test]
    fn a_run_at_a_clean_checkouts_head_takes_a_copy_only_once_the_checkout_is_dirty_2093() {
        use wicked_apps_core::ToNode;
        let (dir, pin, repo, main, _, key, db) = pr_fixture("snap-head");
        let index_main = indexer_writing(&dir, "main", &main);
        let run = "at-head-2093";
        assert_eq!(
            d8(&index_main, &repo, &key, &pin.root, &main, run),
            Ok(BaseIndex::Current)
        );
        let mut daemon = open_store(Some(":memory:")).unwrap();
        crate::domain::put_nodes(
            &mut daemon,
            &[
                registered("snap-head", &key, &repo).to_node(),
                parked(run, "snap-head", &main).to_node(),
            ],
        )
        .unwrap();
        let watch = || watcher_index(&index_main, &repo, &key, &pin.root, &daemon, "snap-head");
        let snapshot = base_snapshot_path(&db, &main).unwrap();
        assert_eq!(watch(), Ok(CheckoutIndex::Indexed));
        assert!(
            !snapshot.exists(),
            "a clean checkout at the base took a copy"
        );
        assert_eq!(age(&db, &main), crate::review_scale::GraphAge::Current);
        std::fs::write(repo.join("tracked.rs"), "fn edited() {}\n").unwrap();
        assert_eq!(watch(), Ok(CheckoutIndex::Indexed));
        assert!(
            snapshot.is_file(),
            "a dirty checkout's re-index took no copy"
        );
        assert!(matches!(
            age(&db, &main),
            crate::review_scale::GraphAge::Dirty { .. }
        ));
        let scored = settled_score(&key, &main);
        assert!(
            scored.score < 70 && !fails_closed(&scored),
            "{:?}",
            scored.reasons
        );
        release_graph_lease(run);
        drop(pin);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// core#2093: while run A is parked at its base, a later launch's D8 at another base moves the
    /// graph; it snapshots A's base first, so A's later score is still read at its base.
    #[cfg(unix)]
    #[test]
    fn a_later_launch_at_another_base_keeps_an_earlier_runs_base_2093() {
        let (dir, pin, repo, main, pr_head, key, db) = pr_fixture("snap-launch");
        let index_pr = indexer_writing(&dir, "pr", &pr_head);
        let index_main = indexer_writing(&dir, "main", &main);
        assert_eq!(
            d8(&index_pr, &repo, &key, &pin.root, &pr_head, "earlier-2093"),
            Ok(BaseIndex::Indexed)
        );
        assert_eq!(
            d8(&index_main, &repo, &key, &pin.root, &main, "later-2093"),
            Ok(BaseIndex::Indexed)
        );
        assert_eq!(age(&db, &main), crate::review_scale::GraphAge::Current);
        let scored = settled_score(&key, &pr_head);
        assert!(
            scored.score < 70 && !fails_closed(&scored),
            "{:?}",
            scored.reasons
        );
        release_graph_lease("earlier-2093");
        release_graph_lease("later-2093");
        drop(pin);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// core#2093 R-B: a snapshot copy a dead daemon left half-written, at the temp name the writer
    /// itself uses, is swept like any other copy no run needs, even at a pinned base. The boot
    /// migration's temp keeps its own name, which its own sweep owns.
    #[test]
    fn a_dead_copys_temp_at_the_writers_own_name_is_swept_2093() {
        let dir = scratch("snap-temp");
        let db = dir.join("key").join(CODE_GRAPH_DB_FILE);
        let base = "c".repeat(40);
        graph_at(&db, &base);
        pin_run_base(&db, "temp-2093", &base);
        let tmp = copy_temp(&base_snapshot_path(&db, &base).unwrap()).unwrap();
        std::fs::write(&tmp, b"half-written").unwrap();
        gc_base_snapshots(&db);
        assert!(
            !tmp.exists(),
            "a half-written snapshot copy was kept: {}",
            tmp.display()
        );
        assert!(db.is_file());
        assert_eq!(
            copy_temp(&db),
            Some(dir.join("key").join(format!(
                "{CODE_GRAPH_DB_FILE}{MIGRATING_INFIX}{}",
                std::process::id()
            )))
        );
        release_graph_lease("temp-2093");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// core#2093 GC: a sweep keeps the snapshot of a pinned base only, while any run pins it; an
    /// ended run's snapshot, a stray copy and its remembered miss go, and the graph itself is never
    /// touched. A reader at a base finds the snapshot even with the graph gone.
    #[test]
    fn a_sweep_keeps_only_the_snapshots_of_live_bases_2093() {
        let dir = scratch("snap-gc");
        let db = dir.join("key").join(CODE_GRAPH_DB_FILE);
        let (live, ended) = ("a".repeat(40), "b".repeat(40));
        graph_at(&db, &ended);
        let stale = snapshot_graph_at(&db, &ended).expect("the writer copies the graph");
        graph_at(&db, &live);
        let kept = snapshot_graph_at(&db, &live).expect("the writer copies the graph");
        // A dead daemon's copy, at the writer's temp name with another pid.
        let half = PathBuf::from(format!("{}{MIGRATING_INFIX}1", kept.display()));
        std::fs::write(&half, b"half-written").unwrap();
        SNAPSHOT_MISSES
            .lock()
            .unwrap()
            .insert((db.clone(), ended.clone()), "skipped".into());
        pin_run_base(&db, "live-2093gc", &live);
        pin_run_base(&db, "twin-2093gc", &live);
        gc_base_snapshots(&db);
        assert!(db.is_file() && kept.is_file());
        assert!(
            !stale.exists() && !half.exists(),
            "an unpinned snapshot or a stray copy was kept"
        );
        assert!(!SNAPSHOT_MISSES
            .lock()
            .unwrap()
            .contains_key(&(db.clone(), ended.clone())));
        release_graph_lease("live-2093gc");
        gc_base_snapshots(&db);
        assert!(kept.is_file(), "a run still based there lost its snapshot");
        std::fs::remove_file(&db).unwrap();
        assert_eq!(graph_at_base(&db, &live), Ok(kept.clone()));
        release_graph_lease("twin-2093gc");
        gc_base_snapshots(&db);
        assert!(!kept.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_clean_checkout_reindex_preserves_the_run_base() {
        let (head, after, at_head, _) = checkout_reindex_ages("checkout-clean", |_| {}, "");
        assert_eq!(head, after);
        assert_eq!(at_head, crate::review_scale::GraphAge::Current);
    }

    #[cfg(unix)]
    #[test]
    fn a_checkout_reindex_sees_untracked_files_hidden_by_status_config() {
        let (_, _, at_head, _) = checkout_reindex_ages(
            "checkout-hidden-untracked",
            |repo| {
                checkout_git(repo, &["config", "status.showUntrackedFiles", "no"]);
                std::fs::write(repo.join("untracked.rs"), "fn untracked() {}\n").unwrap();
                assert!(checkout_git(repo, &["status", "--porcelain"]).is_empty());
            },
            "",
        );
        assert!(matches!(
            at_head,
            crate::review_scale::GraphAge::Dirty { .. }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_checkout_reindex_with_a_moving_head_is_not_a_run_base() {
        let (head, after, at_head, at_after) = checkout_reindex_ages(
            "checkout-moving-head",
            |_| {},
            "echo 'fn added() {}' > \"$2/added.rs\"\ngit -C \"$2\" add added.rs\ngit -C \"$2\" -c commit.gpgsign=false -c core.hooksPath=/dev/null commit --quiet -m moved",
        );
        assert_ne!(head, after, "the indexer must actually move HEAD");
        assert!(matches!(
            at_head,
            crate::review_scale::GraphAge::Dirty { .. }
        ));
        // A different commit is Stale even when the graph's dirty bit is set.
        assert!(matches!(
            at_after,
            crate::review_scale::GraphAge::Stale { .. }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_checkout_reindex_rejects_assume_unchanged_files() {
        let (_, _, at_head, _) = checkout_reindex_ages(
            "checkout-assume-unchanged",
            |repo| {
                checkout_git(repo, &["update-index", "--assume-unchanged", "tracked.rs"]);
                std::fs::write(repo.join("tracked.rs"), "fn edited() {}\n").unwrap();
                assert!(checkout_git(repo, &["status", "--porcelain"]).is_empty());
            },
            "",
        );
        assert!(matches!(
            at_head,
            crate::review_scale::GraphAge::Dirty { .. }
        ));
    }

    #[cfg(unix)]
    fn leased_d8_case(
        tag: &str,
        holder_base: Option<&str>,
        release: bool,
        launch_base: &str,
    ) -> (
        Result<BaseIndex, String>,
        bool,
        crate::review_scale::GraphAge,
    ) {
        let dir = scratch(tag);
        let key = mint_repo_graph_key(tag);
        let root = dir.join("graphs");
        let db = repo_graph_db_at(&root, &key);
        graph_at(&db, "base-one");
        let fresh = dir.join("fresh.db");
        graph_at(&fresh, launch_base);
        let ran = dir.join("ran");
        let bin = dir.join("indexer");
        crate::test_env::install_stub(
            &bin,
            &format!(
                "#!/bin/sh\ntouch '{}'\ncp '{}' \"$4\"\n",
                ran.display(),
                fresh.display()
            ),
        );
        let holder = format!("{tag}-holder");
        lease_graph(&db, &holder, holder_base);
        // Establish that the lease holds before testing its compatible-base or release cases.
        assert_eq!(
            index_at_base_with(
                "never-run",
                &dir,
                &GraphId::local(&key),
                &dir,
                "conflicting-base",
                Some(&root),
                Some(crate::test_env::PATIENT),
                "other-launch",
                false,
            ),
            Ok(BaseIndex::Held(vec![(
                holder.clone(),
                holder_base.map(str::to_string)
            )]))
        );
        if release {
            release_graph_lease(&holder);
        }
        let result = index_at_base_with(
            &bin.to_string_lossy(),
            &dir,
            &GraphId::local(&key),
            &dir,
            launch_base,
            Some(&root),
            Some(crate::test_env::PATIENT),
            "other-launch",
            false,
        );
        let observed = age(&db, "base-one");
        let did_run = ran.exists();
        release_graph_lease(&holder);
        let _ = std::fs::remove_dir_all(dir);
        (result, did_run, observed)
    }

    #[cfg(unix)]
    #[test]
    fn d8_cannot_move_a_mapping_lease_to_another_base() {
        let (result, ran, age) = leased_d8_case("lease-other", Some("base-one"), false, "base-two");
        assert_eq!(
            result,
            Ok(BaseIndex::Held(vec![(
                "lease-other-holder".into(),
                Some("base-one".into()),
            )]))
        );
        assert!(!ran, "a holder's graph must not be rewritten");
        assert_eq!(age, crate::review_scale::GraphAge::Current);
    }

    #[test]
    fn a_mapping_refusal_names_the_graph_holders_and_their_bases() {
        let held = Ok(BaseIndex::Held(vec![
            ("mapping-a".into(), Some("base-one".into())),
            ("mapping-unknown".into(), None),
        ]));
        let why = base_index_refusal(true, &held, "base-two").expect("mapping refused");
        for text in [
            "mapping-a",
            "base-one",
            "mapping-unknown",
            "unknown",
            "cancel",
            "launch again when it ends",
        ] {
            assert!(why.contains(text), "{why}");
        }
        assert_eq!(base_index_refusal(false, &held, "base-two"), None);
    }

    #[cfg(unix)]
    #[test]
    fn d8_allows_a_holder_at_the_same_base() {
        // The graph needs a rewrite even though the holder's base agrees.
        let (result, ran, _) = leased_d8_case("lease-same", Some("base-two"), false, "base-two");
        assert_eq!(result, Ok(BaseIndex::Indexed));
        assert!(ran);
    }

    #[cfg(unix)]
    #[test]
    fn releasing_a_graph_lease_allows_d8_to_reindex() {
        let (result, ran, _) = leased_d8_case("lease-release", Some("base-one"), true, "base-two");
        assert_eq!(result, Ok(BaseIndex::Indexed));
        assert!(ran);
    }

    #[cfg(unix)]
    #[test]
    fn an_unknown_base_lease_holds_the_graph() {
        let (result, ran, age) = leased_d8_case("lease-unknown", None, false, "base-two");
        assert_eq!(
            result,
            Ok(BaseIndex::Held(vec![("lease-unknown-holder".into(), None)]))
        );
        assert!(!ran);
        assert_eq!(age, crate::review_scale::GraphAge::Current);
    }

    #[cfg(unix)]
    #[test]
    fn a_mapping_takes_its_base_lease_on_both_current_and_indexed_graphs() {
        for current in [false, true] {
            let dir = scratch(if current {
                "lease-current"
            } else {
                "lease-indexed"
            });
            let key = mint_repo_graph_key("mapping");
            let root = dir.join("graphs");
            let db = repo_graph_db_at(&root, &key);
            graph_at(&db, if current { "base-one" } else { "old" });
            let fresh = dir.join("fresh.db");
            graph_at(&fresh, "base-one");
            let bin = dir.join("indexer");
            crate::test_env::install_stub(
                &bin,
                &format!("#!/bin/sh\ncp '{}' \"$4\"\n", fresh.display()),
            );
            let run_id = format!("mapping-{current}");
            lease_graph(&db, &run_id, None);
            assert_eq!(
                index_at_base_with(
                    &bin.to_string_lossy(),
                    &dir,
                    &GraphId::local(&key),
                    &dir,
                    "base-one",
                    Some(&root),
                    Some(crate::test_env::PATIENT),
                    &run_id,
                    true,
                ),
                Ok(if current {
                    BaseIndex::Current
                } else {
                    BaseIndex::Indexed
                })
            );
            let held = index_at_base_with(
                "never-run",
                &dir,
                &GraphId::local(&key),
                &dir,
                "base-two",
                Some(&root),
                Some(crate::test_env::PATIENT),
                "other",
                false,
            );
            release_graph_lease(&run_id);
            assert_eq!(
                held,
                Ok(BaseIndex::Held(vec![(run_id, Some("base-one".into()))]))
            );
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[cfg(unix)]
    #[test]
    fn checkout_index_marker_covers_the_holder_read_and_indexer_and_clears_on_error() {
        use std::sync::mpsc::channel;
        for fails in [false, true] {
            let dir = scratch(if fails {
                "checkout-marker-fail"
            } else {
                "checkout-marker-ok"
            });
            let key = mint_repo_graph_key("checkout-marker");
            let root = dir.join("graphs");
            let db = repo_graph_db_at(&root, &key);
            graph_at(&db, "base");
            let started = dir.join("started");
            let release = dir.join("release");
            let bin = dir.join("indexer");
            crate::test_env::install_stub(
                &bin,
                &format!(
                    "#!/bin/sh\ntouch '{}'\nwhile [ ! -f '{}' ]; do sleep 0.05; done\nexit {}\n",
                    started.display(),
                    release.display(),
                    if fails { 3 } else { 0 },
                ),
            );
            let (entered_tx, entered) = channel();
            let (go, go_rx) = channel();
            let (r, d) = (root.clone(), dir.clone());
            let worker = std::thread::spawn(move || {
                index_checkout_with(
                    &bin.to_string_lossy(),
                    &d,
                    &GraphId::local(&key),
                    Some(&r),
                    Some(crate::test_env::PATIENT),
                    || {
                        entered_tx.send(()).unwrap();
                        go_rx.recv().unwrap();
                        Ok(vec![])
                    },
                )
            });
            entered
                .recv_timeout(crate::test_env::PATIENT)
                .expect("holder read entered");
            let during_holder_read = checkout_index_in_flight(&db);
            go.send(()).unwrap();
            let deadline = std::time::Instant::now() + crate::test_env::PATIENT;
            while !started.exists() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let during_index = checkout_index_in_flight(&db);
            let (done_tx, done) = channel();
            let waiting_db = db.clone();
            let waiter = std::thread::spawn(move || {
                wait_checkout_index(&waiting_db);
                done_tx.send(age(&waiting_db, "base")).unwrap();
            });
            let premature = done
                .recv_timeout(std::time::Duration::from_millis(100))
                .ok();
            std::fs::write(&release, "").unwrap();
            let result = worker.join().unwrap();
            waiter.join().unwrap();
            assert!(started.exists(), "the fake indexer ran");
            assert!(
                during_holder_read && during_index,
                "marker covers both reads"
            );
            assert!(
                premature.is_none(),
                "waiter returned before the index settled"
            );
            assert!(matches!(
                done.recv().unwrap(),
                crate::review_scale::GraphAge::Dirty { .. }
            ));
            assert_eq!(result.is_err(), fails);
            assert!(!checkout_index_in_flight(&db));
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[cfg(unix)]
    #[test]
    fn checkout_index_marker_clears_after_holder_errors_holds_and_panics() {
        let dir = scratch("checkout-marker-unwind");
        let key = mint_repo_graph_key("marker-unwind");
        let root = dir.join("graphs");
        let db = repo_graph_db_at(&root, &key);
        graph_at(&db, "base");
        for mode in 0..3 {
            let result = std::panic::catch_unwind(|| {
                index_checkout_with(
                    "never-run",
                    &dir,
                    &GraphId::local(&key),
                    Some(&root),
                    Some(crate::test_env::PATIENT),
                    || {
                        assert!(checkout_index_in_flight(&db));
                        match mode {
                            0 => Err("holder read failed".into()),
                            1 => Ok(vec!["holder".into()]),
                            _ => panic!("holder read panicked"),
                        }
                    },
                )
            });
            match mode {
                0 => assert!(result.unwrap().is_err()),
                1 => assert_eq!(
                    result.unwrap(),
                    Ok(CheckoutIndex::Held(vec!["holder".into()]))
                ),
                _ => assert!(result.is_err()),
            }
            assert!(!checkout_index_in_flight(&db));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// D8 (rig run 1a22f803): the launch started from the fetched remote tip e9d64e7 while the
    /// repo graph stayed at onboarding's 3071a76, so a behavioural scope failed closed at 100 on
    /// every run. A stale graph is re-indexed from the run's worktree (the base tree) into the
    /// repo's graph, and then reads as current; a current graph and a never-indexed repo are left
    /// alone (the indexer is not run); a failing or hung indexer is an `Err`, bounded.

    #[test]
    fn a_domain_mapping_is_refused_when_its_graph_could_not_reach_the_run_base() {
        let failed: Result<BaseIndex, String> =
            Err("the indexer exceeded 120s and was killed".into());
        let base = "c48ea0d7e2d4f6a33a7cbd21db961dc5d2367f89";
        let why = base_index_refusal(true, &failed, base).expect("refused");
        assert!(
            why.contains("c48ea0d7e2d4")
                && why.contains("exceeded 120s")
                && why.contains("Launch it again"),
            "{why}"
        );
        // Any other run only scores against the graph: it starts, as before.
        assert_eq!(base_index_refusal(false, &failed, base), None);
        for ok in [BaseIndex::Current, BaseIndex::Indexed, BaseIndex::NoGraph] {
            assert_eq!(base_index_refusal(true, &Ok(ok), base), None);
        }
    }

    #[cfg(unix)]
    #[test]
    fn d8_a_stale_repo_graph_is_reindexed_at_the_run_base() {
        let key = mint_repo_graph_key("test-repo");
        const OLD: &str = "3071a7632882ade840e3c73772eaf44288c6b4c3";
        const BASE: &str = "e9d64e746433a8db220597d6030772163ce984b9";
        let dir = scratch("d8-base-index");
        let (root, repo, wt) = (dir.join("graphs"), dir.join("repo"), dir.join("wt"));
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        let script = |name: &str, body: &str| {
            let p = dir.join(name);
            crate::test_env::install_stub(&p, &format!("#!/bin/sh\n{body}\n"));
            p.to_string_lossy().into_owned()
        };
        let never = dir.join("never-run").to_string_lossy().into_owned();
        let run = |bin: &str, timeout: u64| {
            index_at_base_with(
                bin,
                &repo,
                &GraphId::local(&key),
                &wt,
                BASE,
                Some(&root),
                Some(std::time::Duration::from_secs(timeout)),
                "launch",
                false,
            )
        };

        // Never indexed: onboarding's job, not the launch's.
        assert_eq!(run(&never, 5), Ok(BaseIndex::NoGraph));

        // Stale: the scorer would fail closed at 100 ...
        let db = repo_graph_db_at(&root, &key);
        graph_at(&db, OLD);
        assert!(matches!(
            age(&db, BASE),
            crate::review_scale::GraphAge::Stale { .. }
        ));
        // ... so the indexer runs over the WORKTREE into the repo's graph. The stand-in copies a
        // graph indexed at the base over `--db` and records its argv.
        let fresh = dir.join("fresh.db");
        graph_at(&fresh, BASE);
        // The real indexer records the root it read: the worktree (P1).
        {
            use wicked_apps_core::GraphStoreMutExt;
            let mut g = open_store(Some(&fresh.to_string_lossy())).unwrap();
            g.meta_set_key("indexed_root", &canonical_path_string(&wt));
        }
        let argv = dir.join("argv");
        let indexer = script(
            "indexer",
            &format!(
                "echo \"$@\" > '{}'\ncp '{}' \"$4\"",
                argv.display(),
                fresh.display()
            ),
        );
        // (core#1194) A stand-in that must ANSWER gets a failure guard, not a clock: inside the
        // repo-checks floor at load 40-60 this four-line script outlived a 30 s bound.
        let patient = crate::test_env::PATIENT.as_secs();
        assert_eq!(run(&indexer, patient), Ok(BaseIndex::Indexed));
        assert_eq!(
            std::fs::read_to_string(&argv).unwrap().trim(),
            format!("index {} --db {}", wt.display(), db.display())
        );
        assert_eq!(age(&db, BASE), crate::review_scale::GraphAge::Current);
        // P1: the graph's root is the registered checkout again, not the run's worktree.
        {
            use wicked_apps_core::GraphStoreMutExt;
            let g = open_store(Some(&db.to_string_lossy())).unwrap();
            assert_eq!(
                g.meta_get_key("indexed_root"),
                Some(canonical_path_string(&repo))
            );
        }

        // Current: nothing runs.
        assert_eq!(run(&never, 5), Ok(BaseIndex::Current));

        // A failing or hung indexer is an error, and the hung one is killed at the bound.
        graph_at(&db, OLD);
        assert!(run(&script("fails", "exit 3"), patient)
            .unwrap_err()
            .contains("failed"));
        let started = std::time::Instant::now();
        assert!(run(&script("hangs", "sleep 600"), 1)
            .unwrap_err()
            .contains("exceeded its budget of 1s"));
        // Killed at the bound, never waited out: far under the hang's own 600 s on any host.
        assert!(started.elapsed() < std::time::Duration::from_secs(300));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// wicked-core#1230 (crew's repo watcher): the CHECKOUT is re-indexed into the repo's existing
    /// graph by the onboarding command, never while a launch's D8 is writing it (both writers hold
    /// the lock for the WHOLE index). This non-git checkout has no clean-HEAD proof, so its graph
    /// is no run's base. A never-onboarded repo is left alone; a failing indexer is an `Err`.
    #[cfg(unix)]
    #[test]
    fn a_checkout_reindex_runs_the_onboarding_command_under_the_launch_lock() {
        let key = mint_repo_graph_key("test-repo");
        const BASE: &str = "e9d64e746433a8db220597d6030772163ce984b9";
        let dir = scratch("checkout-index");
        let (root, repo, wt) = (dir.join("graphs"), dir.join("repo"), dir.join("wt"));
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        let script = |name: &str, body: &str| {
            let p = dir.join(name);
            crate::test_env::install_stub(&p, &format!("#!/bin/sh\n{body}\n"));
            p.to_string_lossy().into_owned()
        };
        let patient = Some(crate::test_env::PATIENT);
        let never = dir.join("never-run").to_string_lossy().into_owned();
        // Never onboarded: nothing to re-index, nothing runs.
        assert_eq!(
            index_checkout_with(
                &never,
                &repo,
                &GraphId::local(&key),
                Some(&root),
                patient,
                || Ok(vec![])
            ),
            Ok(CheckoutIndex::NoGraph)
        );

        let db = repo_graph_db_at(&root, &key);
        graph_at(&db, "3071a7632882ade840e3c73772eaf44288c6b4c3");
        // A clean graph at the base, as estate would record a clean checkout at it.
        let clean = dir.join("clean.db");
        graph_at(&clean, BASE);
        let (started, release, log) = (dir.join("started"), dir.join("release"), dir.join("log"));
        // D8's stand-in holds its index open until released; the checkout's records that it ran.
        let d8 = script(
            "d8",
            &format!(
                "touch '{}'\nwhile [ ! -f '{}' ]; do sleep 0.05; done\necho d8-done >> '{}'\ncp '{}' \"$4\"",
                started.display(), release.display(), log.display(), clean.display()
            ),
        );
        let checkout = script(
            "checkout",
            &format!(
                "echo \"checkout $@\" >> '{}'\ncp '{}' \"$4\"",
                log.display(),
                clean.display()
            ),
        );
        let (r, d, w) = (root.clone(), repo.clone(), wt.clone());
        let base_key = key.clone();
        let base = std::thread::spawn(move || {
            index_at_base_with(
                &d8,
                &d,
                &GraphId::local(&base_key),
                &w,
                BASE,
                Some(&r),
                patient,
                "launch",
                false,
            )
        });
        while !started.exists() {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let (r, c, d) = (root.clone(), checkout.clone(), repo.clone());
        let checkout_key = key.clone();
        let waiter = std::thread::spawn(move || {
            index_checkout_with(
                &c,
                &d,
                &GraphId::local(&checkout_key),
                Some(&r),
                patient,
                || Ok(vec![]),
            )
        });
        // While D8's index is RUNNING, the checkout re-index has not started its own.
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert!(
            !log.exists(),
            "the checkout re-index ran beside a running D8 index"
        );
        std::fs::write(&release, "").unwrap();
        assert_eq!(base.join().unwrap(), Ok(BaseIndex::Indexed));
        assert_eq!(waiter.join().unwrap(), Ok(CheckoutIndex::Indexed));
        let lines = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            lines.lines().collect::<Vec<_>>(),
            vec![
                "d8-done".to_string(),
                format!("checkout index {} --db {}", repo.display(), db.display())
            ]
        );
        // The non-git checkout cannot prove a base, even with a graph recording that commit.
        assert!(matches!(
            age(&db, BASE),
            crate::review_scale::GraphAge::Dirty { .. }
        ));
        assert!(index_checkout_with(
            &script("fails", "exit 3"),
            &repo,
            &GraphId::local(&key),
            Some(&root),
            patient,
            || Ok(vec![]),
        )
        .unwrap_err()
        .contains("failed"));
        // A run executing on the repo holds the graph: nothing runs, the runs are named.
        let before = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            index_checkout_with(
                &checkout,
                &repo,
                &GraphId::local(&key),
                Some(&root),
                patient,
                || Ok(vec!["run-7".to_string()]),
            ),
            Ok(CheckoutIndex::Held(vec!["run-7".to_string()]))
        );
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            before,
            "the indexer ran over a held graph"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// codex r1 on wicked-core#1230: estate records `repo_info` before it rewrites the graph, so an
    /// index that fails or is killed leaves the NEW commit over partial rows. Such a graph is no
    /// run's base: the next launch's D8 re-indexes it instead of trusting it as `Current`.
    #[cfg(unix)]
    #[test]
    fn a_base_index_that_did_not_finish_leaves_a_graph_no_run_trusts() {
        let key = mint_repo_graph_key("test-repo");
        const BASE: &str = "e9d64e746433a8db220597d6030772163ce984b9";
        let dir = scratch("d8-partial");
        let (root, repo, wt) = (dir.join("graphs"), dir.join("repo"), dir.join("wt"));
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        let db = repo_graph_db_at(&root, &key);
        graph_at(&db, "3071a7632882ade840e3c73772eaf44288c6b4c3");
        let partial = dir.join("partial.db");
        graph_at(&partial, BASE);
        let p = dir.join("indexer");
        // The stand-in writes the base provenance (as estate does first), then dies.
        crate::test_env::install_stub(
            &p,
            &format!("#!/bin/sh\ncp '{}' \"$4\"\nexit 9\n", partial.display()),
        );
        let out = index_at_base_with(
            &p.to_string_lossy(),
            &repo,
            &GraphId::local(&key),
            &wt,
            BASE,
            Some(&root),
            Some(crate::test_env::PATIENT),
            "launch",
            false,
        );
        assert!(out.unwrap_err().contains("failed"));
        assert!(
            matches!(age(&db, BASE), crate::review_scale::GraphAge::Dirty { .. }),
            "{:?}",
            age(&db, BASE)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// wicked-core#1230: a graph indexed from a DIRTY checkout at the base commit is not the base, so
    /// a launch's D8 re-indexes it from the worktree instead of scoring against uncommitted edits.
    #[cfg(unix)]
    #[test]
    fn d8_reindexes_a_graph_indexed_from_a_dirty_checkout_at_the_base() {
        let key = mint_repo_graph_key("test-repo");
        use wicked_apps_core::GraphWrite;
        const BASE: &str = "e9d64e746433a8db220597d6030772163ce984b9";
        let dir = scratch("d8-dirty");
        let (root, repo, wt) = (dir.join("graphs"), dir.join("repo"), dir.join("wt"));
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        let db = repo_graph_db_at(&root, &key);
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        {
            let mut g = open_store(Some(&db.to_string_lossy())).unwrap();
            g.set_repo_info(&wicked_estate_core::RepoInfo {
                commit: Some(BASE.to_string()),
                dirty: true,
                ..Default::default()
            })
            .unwrap();
        }
        assert!(matches!(
            age(&db, BASE),
            crate::review_scale::GraphAge::Dirty { .. }
        ));
        let ran = dir.join("ran");
        // The stand-in records that it ran and writes the clean base provenance, as estate does.
        let clean = dir.join("clean.db");
        graph_at(&clean, BASE);
        let p = dir.join("indexer");
        crate::test_env::install_stub(
            &p,
            &format!(
                "#!/bin/sh\ntouch '{}'\ncp '{}' \"$4\"\n",
                ran.display(),
                clean.display()
            ),
        );
        let out = index_at_base_with(
            &p.to_string_lossy(),
            &repo,
            &GraphId::local(&key),
            &wt,
            BASE,
            Some(&root),
            Some(crate::test_env::PATIENT),
            "launch",
            false,
        );
        assert_eq!(out, Ok(BaseIndex::Indexed));
        assert!(ran.exists(), "D8 trusted a dirty-tree graph as the base");
        assert_eq!(age(&db, BASE), crate::review_scale::GraphAge::Current);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The consumer-facing literals, pinned. The in-tree spelling is what a checkout's `.codegraph/`
    /// is recognised by (and reported as); the root dirname is the state-home registry entry; the
    /// env name is the documented override. Changing any is a coordinated release, not a rename.
    #[test]
    fn the_spellings_are_the_ones_consumers_expect() {
        assert_eq!(CODE_GRAPH_DB_REL, ".codegraph/estate.db");
        assert_eq!(IN_TREE_CODE_GRAPH_DIR, ".codegraph");
        // The production directory spelling and the test stand-in file spelling are ONE shape.
        assert_eq!(
            CODE_GRAPH_DB_REL,
            format!("{IN_TREE_CODE_GRAPH_DIR}/{CODE_GRAPH_DB_FILE}")
        );
        assert_eq!(CODE_GRAPH_DB_FILE, "estate.db");
        assert_eq!(REPO_GRAPH_ROOT_ENV, "WICKED_ESTATE_REPO_GRAPH_ROOT");
        assert_eq!(REPO_GRAPHS_DIRNAME, "repo-graphs");
        assert_eq!(LEGACY_ESTATE_HOME_DIRNAME, ".wicked-estate");
        // The registry entry the fence classifies `<state home>/repo-graphs` by MUST exist, or
        // every governed launch on a daemon that has indexed a repo is refused by name.
        assert!(
            crate::state_home::registry()
                .expect("the embedded registry parses")
                .classify(REPO_GRAPHS_DIRNAME)
                .is_some(),
            "`{REPO_GRAPHS_DIRNAME}` must be registered in tests/fixtures/state-home-subtrees.json"
        );
        // Joined SEGMENT BY SEGMENT, so the separator is the platform's and a consumer's
        // `join(root, '.codegraph', 'estate.db')` produces a byte-identical string. This is a
        // no-op on Unix and load-bearing on Windows: `Path::join` given the whole
        // `.codegraph/estate.db` appends it as one component and leaves the `/` alone, which on
        // Unix is indistinguishable from doing it right (the first cut of the FINDING-069 fix did
        // exactly that and only Windows CI could see it). Do not "simplify" the two `join`s back
        // into one.
        assert_eq!(
            Path::new("/repo").join(code_graph_rel()),
            Path::new("/repo").join(".codegraph").join("estate.db"),
        );
        assert_eq!(
            in_tree_code_graph_dir(Path::new("/repo")),
            Path::new("/repo").join(".codegraph")
        );
    }

    /// Precedence 1–3 of the module ADR, pure: the override wins outright; a bound state home
    /// puts the root at `<state home>/repo-graphs`; an unbound thread gets the DEFAULT state home
    /// `<home>/.wicked-crew/repo-graphs`; nothing at all resolves to nothing. The legacy estate
    /// home is NEVER an answer — it is the migration source only.
    #[test]
    fn the_root_is_the_override_then_the_state_home_then_the_default_state_home() {
        // Platform-native ABSOLUTE fixtures (off `current_dir()`): `/x/graphs` is relative on
        // Windows, and a relative override is now rejected — so the override must be genuinely
        // absolute on every CI leg for this test to say what it means.
        let abs = std::env::current_dir().unwrap();
        let over_path = abs.join("x").join("graphs");
        let over = Some(over_path.clone().into_os_string());
        let home = Some(std::ffi::OsString::from("/home/u"));
        let sh = abs.join("srv").join("crew-state");
        assert_eq!(
            repo_graph_root_from(over.clone(), Some(&sh), home.clone()),
            Some(over_path),
            "the env override wins outright, even over a bound state home"
        );
        assert_eq!(
            repo_graph_root_from(None, Some(&sh), home.clone()),
            Some(sh.join("repo-graphs")),
            "a bound state home puts the root at <state home>/repo-graphs"
        );
        assert_eq!(
            repo_graph_root_from(None, None, home.clone()),
            Some(
                Path::new("/home/u")
                    .join(".wicked-crew")
                    .join("repo-graphs")
            ),
            "no binding falls back to the DEFAULT state home — never the estate home"
        );
        assert_eq!(
            repo_graph_root_from(Some(std::ffi::OsString::new()), None, None),
            None,
            "an EMPTY override does not name a root, and no home resolves to nothing"
        );
        assert_eq!(
            legacy_repo_graph_root_from(home),
            Some(
                Path::new("/home/u")
                    .join(".wicked-estate")
                    .join("repo-graphs")
            ),
            "the legacy root is the pre-#406 estate home"
        );
    }

    /// The store path → root derivation the launchers and out-of-process consumers use: the
    /// canonical parent of `--db`, plus `repo-graphs`. `:memory:` names no directory.
    #[test]
    fn the_root_for_a_store_is_its_parent_plus_repo_graphs() {
        // Holds the read side of the env lock: the override would outrank the derivation.
        let _env = REPO_GRAPH_ROOT_ENV_LOCK
            .read()
            .unwrap_or_else(|p| p.into_inner());
        if std::env::var_os(REPO_GRAPH_ROOT_ENV).is_some_and(|v| !v.is_empty()) {
            eprintln!("skipping: {REPO_GRAPH_ROOT_ENV} is set in this process");
            return;
        }
        let state_home = scratch("root-for-store");
        let db = state_home.join("core.db");
        // Spelled the way `operational_home_of_db` spells it: canonical, with Windows' `\\?\`
        // verbatim prefix stripped (`simplify_verbatim`) — a raw `canonicalize` keeps the prefix
        // and is unequal to the engine's answer on Windows.
        let canonical =
            crate::skills_snapshot::simplify_verbatim(std::fs::canonicalize(&state_home).unwrap());
        assert_eq!(
            repo_graph_root_for_store(db.to_str().unwrap()),
            Some(canonical.join("repo-graphs"))
        );
        // Through a bound scope on THIS thread, the same answer — and it is undone on drop.
        let before = repo_graph_root();
        {
            let _scope = StateHomeScope::for_store(db.to_str().unwrap());
            assert_eq!(bound_state_home(), Some(canonical.clone()));
            assert_eq!(repo_graph_root(), Some(canonical.join("repo-graphs")));
        }
        assert_eq!(bound_state_home(), None, "the scope unbinds on drop");
        assert_eq!(repo_graph_root(), before);
        // A store that names no directory binds nothing, so the default applies.
        let _scope = StateHomeScope::for_store(":memory:");
        assert_eq!(bound_state_home(), None);
        let _ = std::fs::remove_dir_all(&state_home);
    }

    #[test]
    fn minted_repo_graph_keys_are_label_legal_and_keep_ids_distinct() {
        for id in ["", "-", ".", "..", "a/b", "a b@c", "世界", &"x".repeat(200)] {
            let key = mint_repo_graph_key(id);
            assert!(is_valid_key(std::ffi::OsStr::new(&key)), "{id:?}: {key}");
            assert!(key.len() <= 64);
            let digest = key.rsplit('-').next().unwrap();
            assert_eq!(digest.len(), 12);
            assert!(digest.bytes().all(|b| b.is_ascii_hexdigit()));
            assert_eq!(mint_repo_graph_key(id), key);
        }
        assert_ne!(mint_repo_graph_key("a/b"), mint_repo_graph_key("a b"));
        let long = "x".repeat(200);
        let longer = "x".repeat(201);
        assert_eq!(mint_repo_graph_key(&long).len(), 64);
        assert_ne!(mint_repo_graph_key(&long), mint_repo_graph_key(&longer));
    }

    /// The legacy key: `<dir-name>-<12 hex>`, label-legal, stable across spellings of one root,
    /// distinct across different roots sharing a dir name.
    #[test]
    fn the_legacy_key_is_the_dir_name_plus_a_digest_and_is_label_legal() {
        let a = scratch("key-a").join("api");
        let b = scratch("key-b").join("api");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();

        let key_a = legacy_repo_graph_key(&a);
        let key_b = legacy_repo_graph_key(&b);
        assert!(
            key_a.starts_with("api-"),
            "the dir name leads, so an operator can map the key back to a repo: {key_a}"
        );
        let hex = &key_a[key_a.rfind('-').unwrap() + 1..];
        assert_eq!(hex.len(), KEY_HASH_LEN, "12-hex digest tail: {key_a}");
        assert!(hex.chars().all(|c| c.is_ascii_hexdigit()), "{key_a}");
        assert_ne!(
            key_a, key_b,
            "two repos sharing a dir name must get distinct keys — the digest is over the root"
        );
        assert_eq!(
            legacy_repo_graph_key(&a),
            key_a,
            "same root ⇒ same key, every time"
        );
        // Canonicalization folds spellings: `<a>/.` and `<a>` are the same repo.
        assert_eq!(legacy_repo_graph_key(&a.join(".")), key_a);

        // Every minted key passes estate's label rule — it becomes a path segment.
        for key in [&key_a, &key_b] {
            assert!(
                is_valid_key(std::ffi::OsStr::new(key)),
                "a minted key must pass the label rule it is checked against: {key}"
            );
            assert!(key.len() <= 64, "estate's 64-byte label ceiling: {key}");
        }

        // Sanitization: illegal chars collapse to `-`, and the key still carries the digest.
        let weird = scratch("key-w").join("a b@c");
        std::fs::create_dir_all(&weird).unwrap();
        let key_w = legacy_repo_graph_key(&weird);
        assert!(key_w.starts_with("a-b-c-"), "{key_w}");
        assert!(is_valid_key(std::ffi::OsStr::new(&key_w)), "{key_w}");
    }

    /// core#406, the headline: a checkout carrying `<repo>/.codegraph/estate.db` (a graph an older
    /// engine indexed in-tree, or one its git history TRACKS) is NEVER adopted — not for
    /// resolution, not for read, not for write. The record resolves under the live root; the read
    /// side answers `None` until something indexes THERE; the write side mints THERE; the in-tree
    /// file is neither read nor touched — it is only recognised, for the repo-card finding.
    #[test]
    fn an_in_tree_graph_is_never_adopted_for_resolution_read_or_write() {
        let key = mint_repo_graph_key("test-repo");
        let base = scratch("never-in-tree");
        let repo = base.join("repo");
        let in_tree = repo.join(code_graph_rel());
        std::fs::create_dir_all(in_tree.parent().unwrap()).unwrap();
        std::fs::write(&in_tree, b"185 MB of graph, notionally, tracked by git").unwrap();
        let in_tree_before = std::fs::metadata(&in_tree).unwrap().modified().unwrap();
        let root = base.join("state-home").join("repo-graphs");
        let want = repo_graph_db_at(&root, &key);

        assert_eq!(
            resolved_code_graph_db_at(&GraphId::local(&key), Some(&root)),
            Some(want.clone()),
            "resolution is the live root, whatever sits in the tree"
        );
        assert_eq!(
            existing_code_graph_at(&GraphId::local(&key), Some(&root)),
            None,
            "the READ path does not see the in-tree file — nothing under the root has been indexed"
        );
        assert_eq!(
            code_graph_path_for_write_at(&GraphId::local(&key), Some(&root)).unwrap(),
            want,
            "the WRITE path mints under the root — never refreshes the in-tree file"
        );
        assert!(want.parent().unwrap().is_dir(), "the key dir is created");
        assert!(
            has_in_tree_code_graph(&repo),
            "…and the in-tree directory IS recognised, so the record can report it"
        );
        assert!(!has_in_tree_code_graph(&base.join("clean")));
        assert_eq!(
            std::fs::metadata(&in_tree).unwrap().modified().unwrap(),
            in_tree_before,
            "the customer's file is untouched"
        );
        // Once the indexer writes under the root, the read side finds it there.
        std::fs::write(&want, b"indexed").unwrap();
        assert_eq!(
            existing_code_graph_at(&GraphId::local(&key), Some(&root)).as_deref(),
            Some(want.as_path())
        );
        // No root at all: NOTHING resolves — never a fallback into the tree (the pre-#406
        // behaviour), and the write side is an error rather than a path.
        assert_eq!(resolved_code_graph_db_at(&GraphId::local(&key), None), None);
        assert_eq!(existing_code_graph_at(&GraphId::local(&key), None), None);
        let err = code_graph_path_for_write_at(&GraphId::local(&key), None).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
        assert!(err.to_string().contains(REPO_GRAPH_ROOT_ENV), "{err}");

        let _ = std::fs::remove_dir_all(&base);
    }

    /// A repo with no in-tree graph mints under the root — the key dir is created, the working
    /// tree stays untouched, and the read side still answers `None` until something indexes.
    #[test]
    fn a_fresh_repo_mints_under_the_root_and_leaves_the_tree_clean() {
        let key = mint_repo_graph_key("test-repo");
        let base = scratch("mint");
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let root = base.join("repo-graphs");

        let want = repo_graph_db_at(&root, &key);
        assert_eq!(
            resolved_code_graph_db_at(&GraphId::local(&key), Some(&root)),
            Some(want.clone())
        );
        assert_eq!(
            existing_code_graph_at(&GraphId::local(&key), Some(&root)),
            None,
            "no graph anywhere ⇒ None — never a path to a database nothing wrote (FINDING-069)"
        );
        let for_write = code_graph_path_for_write_at(&GraphId::local(&key), Some(&root)).unwrap();
        assert_eq!(for_write, want);
        assert!(want.parent().unwrap().is_dir(), "the key dir is created");
        assert!(
            !in_tree_code_graph_dir(&repo).exists(),
            "the working tree is NOT polluted — that is the whole point"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_repo_graph_is_refused_for_read_and_write() {
        let key = mint_repo_graph_key("test-repo");
        let base = scratch("linked-repo-graph");
        let repo = base.join("repo");
        let root = base.join("repo-graphs");
        std::fs::create_dir_all(&repo).unwrap();
        let db = repo_graph_db_at(&root, &key);
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let target = base.join("other.db");
        std::fs::write(&target, b"indexed elsewhere").unwrap();
        std::os::unix::fs::symlink(&target, &db).unwrap();

        for dangling in [false, true] {
            if dangling {
                std::fs::remove_file(&target).unwrap();
            }
            assert_eq!(
                existing_code_graph_at(&GraphId::local(&key), Some(&root)),
                None
            );
            let err = code_graph_path_for_write_at(&GraphId::local(&key), Some(&root)).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
            assert!(err.to_string().contains(&db.display().to_string()), "{err}");
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_writer_lock_or_sidecar_is_refused_for_read_and_write() {
        let key = mint_repo_graph_key("test-repo");
        for suffix in [
            ".writer.lock",
            ".writer.lock-journal",
            ".writer.lock-wal",
            ".writer.lock-shm",
            "-wal",
            "-shm",
            "-journal",
        ] {
            let base = scratch(&format!("linked-repo-graph{suffix}"));
            let repo = base.join("repo");
            let root = base.join("repo-graphs");
            std::fs::create_dir_all(&repo).unwrap();
            let db = repo_graph_db_at(&root, &key);
            std::fs::create_dir_all(db.parent().unwrap()).unwrap();
            std::fs::write(&db, b"indexed").unwrap();
            let mut sibling = db.as_os_str().to_os_string();
            sibling.push(suffix);
            let sibling = PathBuf::from(sibling);
            let target = base.join("text-file");
            std::fs::write(&target, b"not a database").unwrap();
            std::os::unix::fs::symlink(&target, &sibling).unwrap();

            assert_eq!(
                existing_code_graph_at(&GraphId::local(&key), Some(&root)),
                None
            );
            let err = code_graph_path_for_write_at(&GraphId::local(&key), Some(&root)).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
            assert!(
                err.to_string().contains(&sibling.display().to_string()),
                "{err}"
            );

            std::fs::remove_file(&sibling).unwrap();
            assert_eq!(
                existing_code_graph_at(&GraphId::local(&key), Some(&root)),
                Some(db.clone())
            );
            assert_eq!(
                code_graph_path_for_write_at(&GraphId::local(&key), Some(&root)).unwrap(),
                db
            );
            let _ = std::fs::remove_dir_all(&base);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_planted_writer_lock_link_is_a_named_reindex_refusal() {
        let key = mint_repo_graph_key("test-repo");
        for suffix in [".writer.lock", ".writer.lock-wal"] {
            let base = scratch(&format!("linked-writer-lock-reindex{suffix}"));
            let repo = base.join("repo");
            let worktree = base.join("worktree");
            let root = base.join("repo-graphs");
            std::fs::create_dir_all(&repo).unwrap();
            std::fs::create_dir_all(&worktree).unwrap();
            let db = repo_graph_db_at(&root, &key);
            graph_at(&db, "old-commit");
            let mut lock = db.as_os_str().to_os_string();
            lock.push(suffix);
            let lock = PathBuf::from(lock);
            let target = base.join("text-file");
            std::fs::write(&target, b"not a database").unwrap();
            std::os::unix::fs::symlink(&target, &lock).unwrap();
            let marker = base.join("indexer-ran");
            let stub = base.join("indexer");
            crate::test_env::install_stub(
                &stub,
                &format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
            );
            let bin = stub.to_string_lossy();
            let patient = Some(crate::test_env::PATIENT);

            let checkout = index_checkout_with(
                &bin,
                &repo,
                &GraphId::local(&key),
                Some(&root),
                patient,
                || Ok(vec![]),
            );
            let indexed = index_at_base_with(
                &bin,
                &repo,
                &GraphId::local(&key),
                &worktree,
                "new-base",
                Some(&root),
                patient,
                "launch",
                false,
            );
            for result in [checkout.map(|_| ()), indexed.map(|_| ())] {
                let err = result.unwrap_err();
                assert!(err.contains("refusing symlinked repo graph path"), "{err}");
                assert!(err.contains(&lock.display().to_string()), "{err}");
            }
            assert!(!marker.exists(), "the indexer ran despite the planted link");

            let _ = std::fs::remove_dir_all(&base);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_repo_graph_key_dir_is_refused_for_read_and_write() {
        let key = mint_repo_graph_key("test-repo");
        let base = scratch("linked-repo-graph-key");
        let repo = base.join("repo");
        let root = base.join("repo-graphs");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let db = repo_graph_db_at(&root, &key);
        let key_dir = db.parent().unwrap();
        let target = base.join("other-key");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join(CODE_GRAPH_DB_FILE), b"indexed elsewhere").unwrap();
        std::os::unix::fs::symlink(&target, key_dir).unwrap();

        assert_eq!(
            existing_code_graph_at(&GraphId::local(&key), Some(&root)),
            None
        );
        let err = code_graph_path_for_write_at(&GraphId::local(&key), Some(&root)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(
            err.to_string().contains(&key_dir.display().to_string()),
            "{err}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn a_plain_repo_graph_still_resolves_for_read_and_write() {
        let key = mint_repo_graph_key("test-repo");
        let base = scratch("plain-repo-graph");
        let repo = base.join("repo");
        let root = base.join("repo-graphs");
        std::fs::create_dir_all(&repo).unwrap();
        let db = code_graph_path_for_write_at(&GraphId::local(&key), Some(&root)).unwrap();
        assert_eq!(
            existing_code_graph_at(&GraphId::local(&key), Some(&root)),
            None
        );
        std::fs::write(&db, b"indexed").unwrap();

        assert_eq!(
            existing_code_graph_at(&GraphId::local(&key), Some(&root)),
            Some(db.clone())
        );
        assert_eq!(
            code_graph_path_for_write_at(&GraphId::local(&key), Some(&root)).unwrap(),
            db
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// The env override, END TO END through the public (env-reading) resolvers, over a bound state
    /// home: everything lands under the override, and neither the bound state home's root nor the
    /// real default home's key dir for this repo is ever created. Holds the crate-wide write lock;
    /// every other resolver test injects its root and never reads env.
    #[test]
    fn the_env_override_redirects_the_root_away_from_every_home() {
        let key = mint_repo_graph_key("test-repo");
        let _env = REPO_GRAPH_ROOT_ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let prev = std::env::var_os(REPO_GRAPH_ROOT_ENV);

        let base = scratch("env-override");
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let over = base.join("override");
        std::env::set_var(REPO_GRAPH_ROOT_ENV, &over);
        let state_home = base.join("state-home");
        std::fs::create_dir_all(&state_home).unwrap();
        let _scope = StateHomeScope::for_store(state_home.join("core.db").to_str().unwrap());

        let resolved = resolved_code_graph_db(&GraphId::local(&key)).expect("a root resolves");
        let for_write = code_graph_path_for_write(&GraphId::local(&key)).unwrap();
        assert_eq!(resolved, repo_graph_db_at(&over, &key));
        assert_eq!(for_write, resolved);
        assert!(resolved.starts_with(&over), "{resolved:?}");
        assert!(
            !state_home.join("repo-graphs").exists(),
            "the override outranks the bound state home"
        );
        if let Some(default_root) = repo_graph_root_from(None, None, home_dir()) {
            assert!(
                !default_root.join(&key).exists(),
                "the override must keep the real home untouched"
            );
        }

        match prev {
            Some(v) => std::env::set_var(REPO_GRAPH_ROOT_ENV, v),
            None => std::env::remove_var(REPO_GRAPH_ROOT_ENV),
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The shape recognition the sandbox grants key off: exactly `<root>/<key>/estate.db` → the
    /// key dir; everything else — the legacy in-tree shape included — is NOT a graph (no grant).
    #[test]
    fn classification_recognizes_only_the_state_home_shape() {
        let base = scratch("classify");
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let root = base.join("repo-graphs");
        let key = mint_repo_graph_key("test-repo");

        let db = repo_graph_db_at(&root, &key);
        assert_eq!(
            classify_code_graph_db_at(&db, Some(&root)),
            Some(root.join(&key)),
            "the live shape classifies to EXACTLY the key dir"
        );

        for (why, bad) in [
            (
                "the legacy in-tree shape — a graph is never in the tree (core#406)",
                repo.join(code_graph_rel()),
            ),
            ("relative", PathBuf::from("repo").join(code_graph_rel())),
            ("wrong filename", root.join(&key).join("other.db")),
            ("db directly under the root", root.join(CODE_GRAPH_DB_FILE)),
            (
                "key dir under a DIFFERENT root",
                base.join("elsewhere").join(&key).join(CODE_GRAPH_DB_FILE),
            ),
            (
                "traversal-shaped key segment",
                root.join("..").join(CODE_GRAPH_DB_FILE),
            ),
        ] {
            assert!(
                classify_code_graph_db_at(&bad, Some(&root)).is_none(),
                "{why} must not classify as a graph: {bad:?}"
            );
        }
        // And with NO root resolvable, nothing classifies — not even the live shape.
        assert!(classify_code_graph_db_at(&db, None).is_none());

        let _ = std::fs::remove_dir_all(&base);
    }

    /// A real SQLite db with `n` rows in `t`, as the indexer would leave one (WAL mode). The
    /// writer connection is RETURNED and kept open by the caller, so the rows sit in an
    /// un-checkpointed WAL while another connection still holds the db — the shape a live daemon's
    /// graph has, and the case a byte copy of `estate.db` alone would get wrong.
    fn sqlite_with_rows(path: &Path, n: usize) -> rusqlite::Connection {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let c = rusqlite::Connection::open(path).unwrap();
        c.pragma_update(None, "journal_mode", "WAL").unwrap();
        c.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        c.execute_batch("CREATE TABLE t (v INTEGER)").unwrap();
        for i in 0..n {
            c.execute("INSERT INTO t (v) VALUES (?1)", [i as i64])
                .unwrap();
        }
        c
    }

    fn row_count(path: &Path) -> i64 {
        let c =
            rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        c.query_row("SELECT count(*) FROM t", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn settling_a_wal_graph_preserves_rows_for_a_read_only_seat() {
        let base = scratch("settle-journal");
        let db = base.join(CODE_GRAPH_DB_FILE);
        let writer = sqlite_with_rows(&db, 7);
        // Leave committed rows in the WAL even after dropping the engine's writer. Settling
        // must recover them before removing the sidecars, with no writer holding the db open.
        writer
            .set_db_config(
                rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
                true,
            )
            .unwrap();
        drop(writer);
        let wal = base.join(format!("{CODE_GRAPH_DB_FILE}-wal"));
        let shm = base.join(format!("{CODE_GRAPH_DB_FILE}-shm"));
        assert!(std::fs::metadata(&wal).unwrap().len() > 0);
        assert!(shm.exists());

        assert_eq!(settle_graph_journal(&db).unwrap(), "delete");
        assert!(!wal.exists(), "settling must remove the WAL");
        assert!(!shm.exists(), "settling must remove shared memory");

        let reader =
            rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        let mode: String = reader
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "delete");
        let rows: Vec<i64> = reader
            .prepare("SELECT v FROM t ORDER BY v")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(rows, (0..7).collect::<Vec<i64>>());
        drop(reader);
        assert!(!wal.exists(), "a read-only seat must need no WAL");
        assert!(!shm.exists(), "a read-only seat must need no shared memory");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn settling_a_graph_a_writer_still_holds_fails_instead_of_claiming_delete_mode() {
        let base = scratch("settle-busy");
        let db = base.join(CODE_GRAPH_DB_FILE);
        // The writer stays open with rows in the WAL: the switch cannot complete.
        let writer = sqlite_with_rows(&db, 3);
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        assert!(settle_graph_journal(&db).is_err());
        drop(writer);
        // An absent graph is an error too, and creates nothing.
        let absent = base.join("absent").join(CODE_GRAPH_DB_FILE);
        std::fs::create_dir_all(absent.parent().unwrap()).unwrap();
        assert!(settle_graph_journal(&absent).is_err());
        assert!(!absent.exists());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_guarded_engine_write_leaves_the_graph_readable_in_a_read_only_dir() {
        let root = scratch("write-guard");
        let key_dir = root.join("repo-0123456789ab");
        std::fs::create_dir_all(&key_dir).unwrap();
        let db = key_dir.join(CODE_GRAPH_DB_FILE);
        {
            // The graph as a seat finds it: DELETE mode.
            let c = rusqlite::Connection::open(&db).unwrap();
            c.execute_batch("CREATE TABLE t (v INTEGER); INSERT INTO t VALUES (1)")
                .unwrap();
        }
        // An engine writer opens it read-write the way estate does (WAL) and closes it.
        let write = |db: &Path| {
            let c = rusqlite::Connection::open(db).unwrap();
            c.pragma_update(None, "journal_mode", "WAL").unwrap();
            c.execute("INSERT INTO t VALUES (2)", []).unwrap();
        };
        let ro_count = |db: &Path| -> rusqlite::Result<i64> {
            let uri = format!("file:{}?mode=ro", db.display());
            rusqlite::Connection::open_with_flags(
                uri,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
            )?
            .query_row("SELECT count(*) FROM t", [], |r| r.get(0))
        };
        #[cfg(unix)]
        let lock_dir = |mode: u32| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&key_dir, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        #[cfg(not(unix))]
        let lock_dir = |_mode: u32| {};

        // Unguarded: the WAL flag outlives the sidecars, and a seat's read-only open fails.
        write(&db);
        lock_dir(0o555);
        #[cfg(unix)]
        assert!(
            ro_count(&db).is_err(),
            "precondition: a WAL graph with no sidecars is unreadable in a read-only dir"
        );
        lock_dir(0o755);

        // Guarded: the same write, settled when it finishes.
        {
            let _settle = RepoGraphWrite::begin_at(&db, Some(&root));
            write(&db);
        }
        lock_dir(0o555);
        assert_eq!(ro_count(&db).unwrap(), 3);
        lock_dir(0o755);

        // A path that is not a repo graph under the root is left alone.
        let other = scratch("write-guard-other").join(CODE_GRAPH_DB_FILE);
        {
            let _settle = RepoGraphWrite::begin_at(&other, Some(&root));
            let c = rusqlite::Connection::open(&other).unwrap();
            c.pragma_update(None, "journal_mode", "WAL").unwrap();
            c.execute_batch("CREATE TABLE t (v INTEGER)").unwrap();
            drop(c);
        }
        let c = rusqlite::Connection::open(&other).unwrap();
        let mode: String = c
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The boot-time migration: a registered repo whose graph sits under the legacy estate home and
    /// nowhere under the live root is copied ONCE (page-consistent, WAL included), the source is
    /// left in place, a second boot is a silent no-op, a repo already under the root is never
    /// overwritten, and a repo with no legacy graph produces nothing.
    #[test]
    fn migration_copies_a_legacy_graph_once_and_leaves_the_source_in_place() {
        let base = scratch("migrate");
        let legacy_root = base.join(".wicked-estate").join("repo-graphs");
        let root = base.join("state-home").join("repo-graphs");
        let alpha = base.join("alpha");
        let beta = base.join("beta");
        let gamma = base.join("gamma");
        for r in [&alpha, &beta, &gamma] {
            std::fs::create_dir_all(r).unwrap();
        }
        // alpha: legacy only → migrates. beta: legacy AND live → the live one wins, untouched.
        // gamma: never indexed → nothing.
        let alpha_key = mint_repo_graph_key("alpha");
        let beta_key = mint_repo_graph_key("beta");
        let alpha_legacy = repo_graph_db_at(&legacy_root, &legacy_repo_graph_key(&alpha));
        let beta_legacy = repo_graph_db_at(&legacy_root, &legacy_repo_graph_key(&beta));
        let beta_live = repo_graph_db_at(&root, &beta_key);
        let _alpha_writer = sqlite_with_rows(&alpha_legacy, 7);
        let _beta_legacy_writer = sqlite_with_rows(&beta_legacy, 3);
        let _beta_live_writer = sqlite_with_rows(&beta_live, 1);
        let beta_live_before = std::fs::read(&beta_live).unwrap();
        let gamma_key = mint_repo_graph_key("gamma");
        let repos = [
            ("alpha", alpha.as_path(), alpha_key.as_str()),
            ("beta", beta.as_path(), beta_key.as_str()),
            ("gamma", gamma.as_path(), gamma_key.as_str()),
        ];

        let out = migrate_legacy_repo_graphs_at(repos, &root, &legacy_root, BOOT_MIGRATION_BUDGET);
        assert_eq!(
            out,
            vec![GraphMigration::Copied {
                repo_id: "alpha".into(),
                from: repo_graph_db_at(&legacy_root, &legacy_repo_graph_key(&alpha)),
                to: repo_graph_db_at(&root, &mint_repo_graph_key("alpha")),
            }],
            "exactly alpha migrates: {out:?}"
        );
        assert_eq!(
            row_count(&repo_graph_db_at(&root, &mint_repo_graph_key("alpha"))),
            7,
            "the copy is page-consistent — the un-checkpointed WAL rows arrived too, with the \
             source still open"
        );
        assert!(
            repo_graph_db_at(&legacy_root, &legacy_repo_graph_key(&alpha)).is_file(),
            "the source is left in place — the engine deletes nothing it did not write"
        );
        assert_eq!(
            std::fs::read(repo_graph_db_at(&root, &mint_repo_graph_key("beta"))).unwrap(),
            beta_live_before,
            "a graph already under the root is never overwritten"
        );
        assert!(
            !root.join(mint_repo_graph_key("gamma")).exists(),
            "a repo with no legacy graph mints nothing"
        );
        assert!(out[0].notice().contains("alpha") && out[0].notice().contains("core#406"));

        // Second boot: nothing left to do.
        assert_eq!(
            migrate_legacy_repo_graphs_at(repos, &root, &legacy_root, BOOT_MIGRATION_BUDGET),
            vec![]
        );
        // The override pointed at the legacy directory itself: nothing to move, nothing touched.
        assert_eq!(
            migrate_legacy_repo_graphs_at(repos, &legacy_root, &legacy_root, BOOT_MIGRATION_BUDGET),
            vec![]
        );
        // A source that is not a database fails CLOSED: reported, the torn destination removed.
        let delta = base.join("delta");
        std::fs::create_dir_all(&delta).unwrap();
        let bad = repo_graph_db_at(&legacy_root, &legacy_repo_graph_key(&delta));
        std::fs::create_dir_all(bad.parent().unwrap()).unwrap();
        std::fs::write(&bad, b"not a sqlite database").unwrap();
        let out = migrate_legacy_repo_graphs_at(
            [(
                "delta",
                delta.as_path(),
                mint_repo_graph_key("delta").as_str(),
            )],
            &root,
            &legacy_root,
            BOOT_MIGRATION_BUDGET,
        );
        assert!(
            matches!(&out[..], [GraphMigration::Failed { repo_id, .. }] if repo_id == "delta"),
            "{out:?}"
        );
        assert!(
            !root.join(mint_repo_graph_key("delta")).exists(),
            "a failed copy leaves no torn destination for a worker to open"
        );
        assert!(bad.is_file(), "…and the source is untouched");

        let _ = std::fs::remove_dir_all(&base);
    }

    /// F1 of the independent review: the copy is crash-safe. A backup that stops early (budget
    /// exhausted here; a SIGKILL in production) leaves NOTHING at the served path — the resolver
    /// answers `None`, never a torn `estate.db` — and the next boot sweeps the stray temp sibling
    /// and copies the intact legacy source in full.
    #[test]
    fn an_interrupted_migration_leaves_no_torn_graph_and_completes_on_the_next_boot() {
        let base = scratch("migrate-interrupted");
        let legacy_root = base.join(".wicked-estate").join("repo-graphs");
        let root = base.join("state-home").join("repo-graphs");
        let repo = base.join("alpha");
        std::fs::create_dir_all(&repo).unwrap();
        // Many pages, so a one-page step cannot finish in one go.
        let from = repo_graph_db_at(&legacy_root, &legacy_repo_graph_key(&repo));
        let _writer = sqlite_with_rows(&from, 5_000);
        let to = repo_graph_db_at(&root, &mint_repo_graph_key("alpha"));
        let key_dir = to.parent().unwrap().to_path_buf();

        // 1. The copy is interrupted (one step of one page, then the budget runs out).
        let starved = StepBudget {
            pages_per_step: 1,
            max_steps: 1,
            max_locked_steps: 1,
            max_wall: std::time::Duration::from_secs(60),
        };
        let err = copy_sqlite_db(&from, &to, &starved).unwrap_err();
        assert!(err.contains("step budget"), "{err}");
        assert!(
            !to.exists(),
            "nothing is ever written AT the served path before Done"
        );
        assert_eq!(
            existing_code_graph_at(&GraphId::local(&mint_repo_graph_key("alpha")), Some(&root)),
            None,
            "the resolver never sees a copy in flight"
        );
        assert!(
            std::fs::read_dir(&key_dir)
                .map(|d| d.count() == 0)
                .unwrap_or(true),
            "the failed copy removed its temp"
        );

        // 2. A CRASH mid-copy: the temp sibling is left behind (simulated), still nothing at
        //    `estate.db` — the resolver still answers None.
        let stray = key_dir.join(format!("{CODE_GRAPH_DB_FILE}{MIGRATING_INFIX}424242"));
        std::fs::write(&stray, b"half a database").unwrap();
        assert_eq!(
            existing_code_graph_at(&GraphId::local(&mint_repo_graph_key("alpha")), Some(&root)),
            None
        );

        // 3. Next boot: the stray is swept and the legacy source is copied in full.
        let out = migrate_legacy_repo_graphs_at(
            [(
                "alpha",
                repo.as_path(),
                mint_repo_graph_key("alpha").as_str(),
            )],
            &root,
            &legacy_root,
            BOOT_MIGRATION_BUDGET,
        );
        assert!(
            matches!(&out[..], [GraphMigration::Copied { repo_id, .. }] if repo_id == "alpha"),
            "{out:?}"
        );
        assert!(
            !stray.exists(),
            "the stray temp from the crashed boot is swept"
        );
        assert_eq!(
            row_count(&to),
            5_000,
            "the second boot copies the intact source in full"
        );
        assert_eq!(
            existing_code_graph_at(&GraphId::local(&mint_repo_graph_key("alpha")), Some(&root))
                .as_deref(),
            Some(to.as_path())
        );
        assert!(
            std::fs::read_dir(&key_dir)
                .unwrap()
                .flatten()
                .all(|e| !e.file_name().to_string_lossy().contains(MIGRATING_INFIX)),
            "no temp sibling survives a completed copy"
        );
        // A third boot: nothing to do (and the completed copy is never re-copied).
        assert_eq!(
            migrate_legacy_repo_graphs_at(
                [(
                    "alpha",
                    repo.as_path(),
                    mint_repo_graph_key("alpha").as_str()
                )],
                &root,
                &legacy_root,
                BOOT_MIGRATION_BUDGET
            ),
            vec![]
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Hardening (review follow-up): the completed temp is installed WITHOUT replacing an existing
    /// `estate.db`. A graph that appeared while the copy ran — an indexer racing the boot — wins;
    /// the temp is discarded; the live file's bytes are untouched.
    #[test]
    fn the_install_never_replaces_a_live_graph_that_appeared_during_the_copy() {
        let base = scratch("install-no-replace");
        let key_dir = base.join("repo-graphs").join("alpha-0123456789ab");
        std::fs::create_dir_all(&key_dir).unwrap();
        let to = key_dir.join(CODE_GRAPH_DB_FILE);
        let tmp = key_dir.join(format!("{CODE_GRAPH_DB_FILE}{MIGRATING_INFIX}1"));

        // Nothing at `to`: the temp becomes the graph.
        std::fs::write(&tmp, b"completed copy").unwrap();
        assert_eq!(install_completed_temp(&tmp, &to), Ok(Install::Installed));
        assert_eq!(std::fs::read(&to).unwrap(), b"completed copy");
        assert!(!tmp.exists(), "the temp is gone after a successful install");

        // A live graph at `to`: the install refuses, the live bytes survive, the temp is gone.
        std::fs::write(&to, b"the live graph an indexer just wrote").unwrap();
        std::fs::write(&tmp, b"a stale copy of the legacy graph").unwrap();
        assert_eq!(install_completed_temp(&tmp, &to), Ok(Install::LiveGraphWon));
        assert_eq!(
            std::fs::read(&to).unwrap(),
            b"the live graph an indexer just wrote",
            "the live graph is never clobbered"
        );
        assert!(!tmp.exists(), "the losing temp is removed");

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Hardening (review follow-up): a RELATIVE override is ignored (warned once), and the
    /// precedence falls through to the state home exactly as if the variable were unset — the
    /// write resolver must never mint `./<key>/estate.db` in whatever the cwd is.
    #[test]
    fn a_relative_override_is_ignored_and_the_state_home_wins() {
        let abs = std::env::current_dir().unwrap();
        let sh = abs.join("srv").join("crew-state");
        let home = Some(std::ffi::OsString::from("/home/u"));
        for rel in ["relative/graphs", ".", "../elsewhere"] {
            assert_eq!(
                repo_graph_root_from(Some(std::ffi::OsString::from(rel)), Some(&sh), home.clone()),
                Some(sh.join("repo-graphs")),
                "a relative override ({rel}) must not become the root"
            );
        }
        assert_eq!(
            repo_graph_root_from(
                Some(std::ffi::OsString::from("relative/graphs")),
                None,
                home
            ),
            Some(
                Path::new("/home/u")
                    .join(".wicked-crew")
                    .join("repo-graphs")
            ),
            "…and with no state home it falls through to the default state home"
        );
        // An absolute override (platform-native, off `current_dir()`) is still precedence 1.
        let over_path = abs.join("x").join("graphs");
        assert_eq!(
            repo_graph_root_from(Some(over_path.clone().into_os_string()), Some(&sh), None),
            Some(over_path)
        );
    }

    /// Hardening (review follow-up): the boot-wide budget. With the budget already spent, every
    /// remaining legacy graph is DEFERRED — reported, untouched — and the next boot (normal
    /// budget) copies it. Repos with nothing to migrate are never reported either way.
    #[test]
    fn a_spent_boot_budget_defers_the_remaining_migrations_to_the_next_boot() {
        let base = scratch("migrate-budget");
        let legacy_root = base.join(".wicked-estate").join("repo-graphs");
        let root = base.join("state-home").join("repo-graphs");
        let alpha = base.join("alpha");
        let clean = base.join("clean");
        std::fs::create_dir_all(&alpha).unwrap();
        std::fs::create_dir_all(&clean).unwrap();
        let legacy = repo_graph_db_at(&legacy_root, &legacy_repo_graph_key(&alpha));
        let _writer = sqlite_with_rows(&legacy, 3);
        let alpha_key = mint_repo_graph_key("alpha");
        let clean_key = mint_repo_graph_key("clean");
        let repos = [
            ("alpha", alpha.as_path(), alpha_key.as_str()),
            ("clean", clean.as_path(), clean_key.as_str()),
        ];

        let out =
            migrate_legacy_repo_graphs_at(repos, &root, &legacy_root, std::time::Duration::ZERO);
        assert!(
            matches!(&out[..], [GraphMigration::Deferred { repo_id, .. }] if repo_id == "alpha"),
            "{out:?}"
        );
        assert!(
            !repo_graph_db_at(&root, &mint_repo_graph_key("alpha")).exists(),
            "a deferred repo is not touched"
        );
        assert!(out[0].notice().contains("deferred") && out[0].notice().contains("next boot"));

        // A budget that is tiny but not spent still copies a small graph — the per-copy wall clock
        // is capped to what remains, never widened to the full 60 s.
        let out = migrate_legacy_repo_graphs_at(
            repos,
            &root,
            &legacy_root,
            std::time::Duration::from_secs(5),
        );
        assert!(
            matches!(&out[..], [GraphMigration::Copied { repo_id, .. }] if repo_id == "alpha"),
            "{out:?}"
        );
        assert_eq!(
            row_count(&repo_graph_db_at(&root, &mint_repo_graph_key("alpha"))),
            3
        );
        std::fs::remove_dir_all(root.join(mint_repo_graph_key("alpha"))).unwrap();

        // Next boot, normal budget: copied.
        let out = migrate_legacy_repo_graphs_at(repos, &root, &legacy_root, BOOT_MIGRATION_BUDGET);
        assert!(
            matches!(&out[..], [GraphMigration::Copied { repo_id, .. }] if repo_id == "alpha"),
            "{out:?}"
        );
        assert_eq!(
            row_count(&repo_graph_db_at(&root, &mint_repo_graph_key("alpha"))),
            3
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
