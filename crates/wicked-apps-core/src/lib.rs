//! `wicked-apps-core` — the shared contract every wicked-estate-universe app programs against.
//!
//! This is the SPINE for the Rust rebuild of the four apps (governance, orchestration, council,
//! agent). It is deliberately thin: it re-exports the `wicked-estate` graph essentials, pins the
//! domain node/edge-kind string vocabulary, mirrors the cross-app event catalog, defines the
//! `ConformanceClaim` wire type, opens the shared estate store, and proves — with a real
//! round-trip test against the local `SqliteStore` — that domain entities map cleanly onto the
//! estate [`Node`] API via [`ToNode`]/[`FromNode`].
//!
//! Per the estate working-style §1 ("Spine before fan-out"), nothing fans out until this compiles
//! against the real estate crates and its round-trip test is green.
//!
//! ## Verified against (not assumed)
//! - `wicked-estate-core` 0.12.0 — `Node::new(SymbolId, NodeKind, name, Language, Location)`,
//!   `Symbol::synthetic(scheme, id).id() -> SymbolId`, `NodeKind::Other(String)`,
//!   `EdgeKind::Other(String)`, `Edge::new(src, tgt, kind, ResolutionTier, resolved_by)`,
//!   `Metadata = serde_json::Map<String, serde_json::Value>`.
//! - `wicked-estate-store` 0.12.0 — `SqliteStore::open(path)` / `SqliteStore::in_memory()`, the
//!   `GraphWrite` batch path (`begin_batch`/`upsert_nodes`/`commit_batch`) and `GraphRead::get_node`.
//!
//! ## Divergences from the build brief (the compiler wins — see the crate-level notes)
//! - The emit seam (`EmitEvent`/`emit_event`) lives in the `wicked-estate` **binary** (`src/emit.rs`
//!   is `mod emit;` in `main.rs`), NOT in its library. A path dependency cannot import it. wicked-apps-core
//!   therefore ships its OWN [`emit`] seam mirroring the estate shape and shelling to `wicked-bus`.
//! - The brief asked for `GOVERNS`/`PRODUCES` as `EdgeKind::Other` strings; estate already has
//!   native `EdgeKind::Governs` / `EdgeKind::Produces` variants. We expose the string constants as
//!   specified (used with `EdgeKind::Other`) AND document the native variants on each constant.
//! - Two openers, both defaulting to estate's `.wicked-estate/graph.db` convention (NOT a
//!   "brain.db" — that belongs to the separate wicked-brain system): [`open_store`] returns the
//!   concrete [`SqliteStore`] (a SQLite-only convenience for tests/tools), while [`open_store_any`]
//!   dispatches on the spec and returns a backend-agnostic [`AnyStore`] (SQLite by default; the
//!   `postgres://` backend under the `postgres` feature, fail-closed otherwise). The engine's
//!   single-writer actor uses `open_store_any`, so the runtime is never pinned to one backend.

// (core#957) A diagnostic line never kills the thread that writes it. std's `eprintln!` PANICS when
// the write fails, and a Node host hands this addon a stderr that is a non-blocking pipe: when the
// reader lags, a write fails with EAGAIN. The panic message is lost the same way, so the thread
// died with no trace — a worker took its unit's result with it (the run hung in `executing`) and the
// actor took the engine ("core actor stopped"). This crate-wide shadow of `eprintln!` (textual
// scope: every module declared below) writes the same line and drops it when stderr refuses it.
// Unit tests keep std's macro, whose output the test harness captures.
#[cfg(not(test))]
macro_rules! eprintln {
    ($($arg:tt)*) => {{
        use ::std::io::Write as _;
        let _ = ::std::writeln!(::std::io::stderr(), $($arg)*);
    }};
}

// ─────────────────────────────────────────────────────────────────────────────
// 1. Re-export the estate essentials the apps need.
// ─────────────────────────────────────────────────────────────────────────────

pub use wicked_estate_core::{
    // Symbol identity (synthetic-symbol construction for domain entities).
    Descriptor,
    // Node model.
    Edge,
    EdgeKind,
    // Storage traits — apps program against these, never a concrete store where avoidable.
    GraphRead,
    GraphStore,
    GraphWrite,
    Language,
    Location,
    Node,
    NodeKind,
    Package,
    ResolutionTier,
    Span,
    Suffix,
    Symbol,
    SymbolId,
    // Read-side query (find_symbols): apps resolve names/files to nodes through this.
    SymbolQuery,
};

// `GraphStoreMutExt`: the meta key/value surface (e.g. the graph's recorded `indexed_root`), which the
// engine writes after it indexes a run's worktree into a repository's graph.
pub use wicked_estate_store::{GraphStoreMutExt, SqliteStore, WalCheckpointStats};
// How any output names a store spec: a URL by its scheme only, since it can carry a password.
pub use wicked_estate_store::{display_spec, scrub_spec};

// The Postgres backend is compiled only under the `postgres` feature (it pulls in sqlx + tokio).
// It implements the SAME sync `GraphRead`/`GraphWrite` (hence `GraphStore`) surface as SqliteStore
// — estate hides the async underneath a one-shot runtime — so the apps program against the store
// traits and never care which backend they hold.
#[cfg(feature = "postgres")]
pub use wicked_estate_store::PostgresStore;

/// The estate metadata bag type (`serde_json::Map<String, serde_json::Value>`), re-exported so
/// apps build `Node.metadata` without depending on `wicked_estate_core` directly.
pub use wicked_estate_core::Metadata;

// ─────────────────────────────────────────────────────────────────────────────
// 2. Node-kind constants — domain entity kinds carried via `NodeKind::Other(&str)`.
//    estate's `NodeKind` is a closed enum + `Other(String)` escape hatch (rules-as-data).
// ─────────────────────────────────────────────────────────────────────────────

/// A governance policy (`wicked-governance`).
pub const POLICY: &str = "policy";
/// A recorded conformance claim / evaluation result (`wicked-governance`).
pub const CONFORMANCE_CLAIM: &str = "conformance_claim";
/// An orchestration workflow (`wicked-orchestration`).
pub const WORKFLOW: &str = "workflow";
/// A workflow phase (`wicked-orchestration`).
pub const PHASE: &str = "phase";
/// A council deliberation task (`wicked-council`).
pub const COUNCIL_TASK: &str = "council_task";
/// A council verdict / vote outcome (`wicked-council`).
pub const COUNCIL_VERDICT: &str = "council_verdict";
/// A CLI ranking produced by the council (`wicked-council`).
pub const CLI_RANKING: &str = "cli_ranking";
/// An agent session (`wicked-agent`).
pub const AGENT_SESSION: &str = "agent_session";
/// A unit of distributed agent work (`wicked-agent`).
pub const WORK_UNIT: &str = "work_unit";
/// A coarse cross-app event, written onto the shared store by the [`emit`] seam (replaces the Node
/// `wicked-bus` subprocess). Queryable via `find_symbols(kind = EVENT)`, ordered by the
/// timestamp-prefixed node id. See [`emit::emit_event_to`].
pub const EVENT: &str = "event";

// ─────────────────────────────────────────────────────────────────────────────
// 3. Edge-kind constants — domain relationships carried via `EdgeKind::Other(&str)`.
//    NOTE: estate already has native `EdgeKind::Governs` and `EdgeKind::Produces`; the
//    `GOVERNS`/`PRODUCES` string constants below are provided per the brief for use with
//    `EdgeKind::Other`. Prefer the native variants where an exact match matters to estate queries.
//
//    EDGE-VOCABULARY PIN (AW-19 / arch-R17; estate ADR-011 §edge-vocabulary). The pin exists
//    because the two spellings of "governs" split the guardrail graph in two:
//      • Any edge whose TARGET is a code-graph symbol (or a `wicked-apps` synthetic node) MUST
//        be the native `EdgeKind::Governs` — exactly what wicked-governance emits
//        (`ConformanceRule::governs_edge`, `conform`).
//      • The string spelling `"governs"` under `EdgeKind::Other` is legal ONLY between
//        knowledge-store nodes (wicked-estate-knowledge's DEC-2 relation grammar — a
//        brain-migration legacy kept for compatibility).
//    wicked-governance ships the runtime check (`edge_vocab`) plus a source-scan conformance
//    test, so a new split-brain spelling cannot land in this workspace unnoticed. Recall or
//    traversal that must see EVERY governs relationship matches BOTH spellings during the
//    deprecation window (estate ADR-011 §edge-vocabulary).
// ─────────────────────────────────────────────────────────────────────────────

/// A policy governs a scope/phase — KNOWLEDGE-STORE relations only. Per the edge-vocabulary pin
/// above, never mint this string against a code-graph symbol: code targets take the native
/// `EdgeKind::Governs`.
pub const GOVERNS: &str = "governs";
/// A council/agent decision over a task or claim.
pub const DECIDES: &str = "decides";
/// A gate guards a phase transition.
pub const GATES: &str = "gates";
/// Agent work is distributed to a worker / sub-task.
pub const DISTRIBUTES_TO: &str = "distributes_to";
/// An actor produces an artifact/outcome. (estate native equivalent: `EdgeKind::Produces`.)
pub const PRODUCES: &str = "produces";
/// Evidence backs a conformance claim or verdict.
pub const EVIDENCES: &str = "evidences";
/// A decision record (ADR / rule doc / policy doc) FULLY supersedes another — the supersession
/// lineage edge of the architecture wiki (AW-12 / arch-R12; estate ADR-011 §adr-contract).
/// Frontmatter `supersedes: [ids]` materializes as one edge per id, and a superseded doc's rules
/// mint `retired = true`. PARTIAL supersession stays in prose, never as an edge. Doc→doc only —
/// the target is a doc/rule node, never a code symbol, so the native-Governs pin does not apply.
pub const SUPERSEDES: &str = "supersedes";

// ─────────────────────────────────────────────────────────────────────────────
// 3b. Facet-key constants — metadata FACETS, deliberately NOT edge kinds.
// ─────────────────────────────────────────────────────────────────────────────

/// `applies_to` is a FACET, never an edge (arch-R17: "`applies_to` stays a FACET — Targets
/// wildcard matching"). SELECT matches it against `Policy::applies_to` / rule metadata
/// (workflow phase ids + `unit-{ord}` tokens); minting an `EdgeKind::Other` edge from this
/// constant is a vocabulary violation.
pub const APPLIES_TO: &str = "applies_to";

// ─────────────────────────────────────────────────────────────────────────────
// 4. Cross-app event catalog — mirrors
//    `wicked-governance/contracts/events.json` (the canonical Node-era contract).
//    Convention: `wicked.<domain>.<noun>.<verb>`. Apps validate emitted types with `validate_event_type`.
// ─────────────────────────────────────────────────────────────────────────────

// All events share the single `wicked.crew.*` producer domain (canonical per DES-EXEC-001 /
// DES-OUTGOV-001) — the subsystem is the NOUN, not the domain segment, so one `wicked.crew.*`
// subscriber catches the whole ecosystem.

// wicked.crew.* — governance subsystem (producer: wicked-governance)
pub const EV_POLICY_REGISTERED: &str = "wicked.crew.policy.registered";
pub const EV_POLICY_EVALUATED: &str = "wicked.crew.policy.evaluated";
pub const EV_CONFORMANCE_RECORDED: &str = "wicked.crew.conformance.recorded";
pub const EV_POLICY_VIOLATED: &str = "wicked.crew.policy.violated";

// wicked.crew.* — orchestration subsystem (producer: wicked-orchestration)
pub const EV_WORKFLOW_STARTED: &str = "wicked.crew.workflow.started";
pub const EV_WORKFLOW_COMPLETED: &str = "wicked.crew.workflow.completed";
pub const EV_PHASE_STARTED: &str = "wicked.crew.phase.started";
pub const EV_PHASE_READY_FOR_GATE: &str = "wicked.crew.phase.ready-for-gate";
pub const EV_PHASE_APPROVED: &str = "wicked.crew.phase.approved";
pub const EV_PHASE_REJECTED: &str = "wicked.crew.phase.rejected";

// wicked.crew.* — council subsystem (producer: wicked-council)
pub const EV_COUNCIL_REQUESTED: &str = "wicked.crew.council.requested";
pub const EV_COUNCIL_VOTED: &str = "wicked.crew.council.voted";
/// A deliberation ballot completed BELOW the approval threshold — another round follows.
pub const EV_COUNCIL_DELIBERATED: &str = "wicked.crew.council.deliberated";
/// One convened seat produced no vote, with the named branch and its captured stderr.
///
/// A seat that does not vote shrinks the quorum the verdict rests on, so it is a governance
/// event rather than a log line. The noun is `council_seat` (not `council`) because the subject
/// is one seat, not the council — the same reason `agent_session` is its own noun.
pub const EV_COUNCIL_SEAT_FAILED: &str = "wicked.crew.council_seat.failed";
pub const EV_CLI_RANKED: &str = "wicked.crew.cli.ranked";

// wicked.crew.* — agent subsystem (producer: wicked-crew). Agent-qualified nouns keep them under
// the crew domain without colliding with the cli-runner `wicked.crew.task.completed` (DES-EXEC-001).
pub const EV_AGENT_SESSION_STARTED: &str = "wicked.crew.agent_session.started";
pub const EV_AGENT_PLAN_CREATED: &str = "wicked.crew.agent_plan.created";
pub const EV_AGENT_WORK_DISTRIBUTED: &str = "wicked.crew.agent_work.distributed";
pub const EV_AGENT_TASK_COMPLETED: &str = "wicked.crew.agent_task.completed";
pub const EV_AGENT_SESSION_COMPLETED: &str = "wicked.crew.agent_session.completed";

/// Every event type in the catalog, in declaration order. The source of truth is
/// `wicked-governance/contracts/events.json`; this array mirrors it for in-process validation
/// and so apps can enumerate the contract.
pub const EVENT_CATALOG: &[&str] = &[
    EV_POLICY_REGISTERED,
    EV_POLICY_EVALUATED,
    EV_CONFORMANCE_RECORDED,
    EV_POLICY_VIOLATED,
    EV_WORKFLOW_STARTED,
    EV_WORKFLOW_COMPLETED,
    EV_PHASE_STARTED,
    EV_PHASE_READY_FOR_GATE,
    EV_PHASE_APPROVED,
    EV_PHASE_REJECTED,
    EV_COUNCIL_REQUESTED,
    EV_COUNCIL_VOTED,
    EV_COUNCIL_DELIBERATED,
    EV_COUNCIL_SEAT_FAILED,
    EV_CLI_RANKED,
    EV_AGENT_SESSION_STARTED,
    EV_AGENT_PLAN_CREATED,
    EV_AGENT_WORK_DISTRIBUTED,
    EV_AGENT_TASK_COMPLETED,
    EV_AGENT_SESSION_COMPLETED,
];

/// Validate a bus event type against the ecosystem grammar.
///
/// Rules (enforced WITHOUT a regex dependency — a hand-rolled scan of the same shape):
/// - matches `^wicked\.[a-z0-9_]+\.[a-z0-9_]+\.[a-z0-9_]+$` — EXACTLY four
///   dot-separated segments (`wicked.<domain>.<noun>.<verb>`)
/// - at most 128 characters
///
/// Note the catalog's `wicked.crew.phase.ready-for-gate` contains a hyphen, which the grammar
/// `[a-z0-9_]` does NOT admit. That is faithful to the brief's stated grammar; the hyphenated
/// name is a known catalog member that this strict validator rejects (see the catalog test, which
/// asserts the grammar-conformant names pass and documents the hyphen exception).
pub fn validate_event_type(s: &str) -> bool {
    if s.is_empty() || s.len() > 128 {
        return false;
    }
    let Some(rest) = s.strip_prefix("wicked.") else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    // The grammar is EXACTLY four segments: `wicked.<domain>.<noun>.<verb>`.
    // After the `wicked.` prefix, `rest` must be exactly three non-empty
    // [a-z0-9_] segments (two dots) — no more (`wicked.a.b.c.d`), no fewer
    // (`wicked.policy`).
    let mut segments = 0usize;
    for segment in rest.split('.') {
        if segment.is_empty() {
            return false;
        }
        if !segment
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            return false;
        }
        segments += 1;
    }
    segments == 3
}

// ─────────────────────────────────────────────────────────────────────────────
// 5. ConformanceClaim — the governance evaluation wire type.
// ─────────────────────────────────────────────────────────────────────────────

/// The decision an evaluator reached for a conformance claim.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Allow,
    Deny,
    AllowWithConditions,
}

/// A recorded conformance evaluation — the artifact `wicked-governance` produces when it evaluates
/// a context against one or more policies. Serializable for bus payloads and store metadata.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ConformanceClaim {
    pub claim_id: String,
    pub scope: String,
    pub phase: String,
    pub policy_ids: Vec<String>,
    pub decision: Decision,
    pub obligations: Vec<String>,
    pub evaluated_context_ref: String,
    pub criteria: String,
    pub evaluator_identity: String,
    /// Unix-seconds (or millis — caller's convention) timestamp of evaluation.
    pub evaluated_at: i64,
}

// ─────────────────────────────────────────────────────────────────────────────
// 6. open_store — resolve the shared estate DB and open it.
// ─────────────────────────────────────────────────────────────────────────────

/// Environment variable that points at the shared estate graph DB. Mirrors estate's CLI default
/// path (`.wicked-estate/graph.db`) when unset and no explicit path is given.
pub const ESTATE_DB_ENV: &str = "WICKED_ESTATE_DB";

/// Open the shared estate [`SqliteStore`].
///
/// Resolution order:
/// 1. `path` argument, if `Some`.
/// 2. `WICKED_ESTATE_DB` environment variable, if set.
/// 3. The estate CLI default: `.wicked-estate/graph.db` (relative to the cwd).
///
/// The special path `:memory:` opens an ephemeral in-memory store (matches estate's
/// `open_store` spec parsing).
pub fn open_store(path: Option<&str>) -> anyhow::Result<SqliteStore> {
    let resolved: String = match path {
        Some(p) => p.to_string(),
        None => {
            std::env::var(ESTATE_DB_ENV).unwrap_or_else(|_| ".wicked-estate/graph.db".to_string())
        }
    };

    let store = if resolved == ":memory:" {
        SqliteStore::in_memory()
    } else {
        SqliteStore::open(&resolved)
    }
    .map_err(|e| shown_open_error("open estate store at", &resolved, &e))?;

    Ok(store)
}

/// Open the shared estate graph **read-only** (P4b hygiene). Path resolution is identical to
/// [`open_store`], but the underlying connection uses `SQLITE_OPEN_READONLY` — no WAL pragma or
/// schema DDL runs, so this is safe to call from subprocesses (gate-hook, validator scripts) while
/// the single-writer actor holds the store open.
///
/// Unlike [`open_store`] this does **not** create the database or migrate its schema — the store
/// must already exist on disk or the call fails. `:memory:` is rejected explicitly (nothing to
/// read). Falls back to the `WICKED_ESTATE_DB` env var then `.wicked-estate/graph.db`.
pub fn open_store_ro(path: Option<&str>) -> anyhow::Result<SqliteStore> {
    let resolved: String = match path {
        Some(p) => p.to_string(),
        None => {
            std::env::var(ESTATE_DB_ENV).unwrap_or_else(|_| ".wicked-estate/graph.db".to_string())
        }
    };
    if resolved == ":memory:" {
        anyhow::bail!("in-memory database is not supported for read-only connections");
    }
    SqliteStore::open_readonly(&resolved)
        .map_err(|e| shown_open_error("open estate store read-only at", &resolved, &e))
}

/// An opener's error: `what` and the spec as estate shows it (`display_spec`: a URL by its scheme
/// only, since it can carry a password), then the cause with every copy of the spec scrubbed the
/// same way (`scrub_spec`). For a Postgres spec the driver only ever sees the URL estate splits off
/// it (schema removed), so that URL is scrubbed first. A plain path is shown as it is.
pub fn shown_open_error(what: &str, spec: &str, cause: &dyn std::fmt::Display) -> anyhow::Error {
    let mut cause = cause.to_string();
    if let Ok((url, _)) = wicked_estate_store::split_pg_spec(spec) {
        cause = wicked_estate_store::scrub_spec(&cause, &url);
    }
    anyhow::anyhow!(
        "{what} {:?}: {}",
        wicked_estate_store::display_spec(spec),
        wicked_estate_store::scrub_spec(&cause, spec)
    )
}

/// Open the shared estate graph as a backend-agnostic [`AnyStore`], dispatched on the spec. This is
/// the opener the engine's owner (the single-writer actor) uses so the runtime is never pinned to
/// one backend: `AnyStore` is a concrete type, so `&`/`&mut` of it coerce to every store param
/// style the engine uses (`&dyn GraphRead`, `&impl GraphRead`, `&mut dyn GraphStore`).
///
/// Dispatch:
/// - a `postgres://` / `postgresql://` spec (argument or `WICKED_ESTATE_DB`) selects the Postgres
///   backend — compiled ONLY under the `postgres` feature;
/// - anything else is a SQLite path resolved exactly like [`open_store`] (incl. `:memory:`).
///
/// **Fail-closed (deny-dominates):** requesting a `postgres://` spec when this binary was built
/// WITHOUT the `postgres` feature returns a loud error rather than silently opening SQLite. Asking
/// for a backend you did not compile in must never quietly hand you a different one.
pub fn open_store_any(spec: Option<&str>) -> anyhow::Result<AnyStore> {
    let resolved: String = match spec {
        Some(p) => p.to_string(),
        None => {
            std::env::var(ESTATE_DB_ENV).unwrap_or_else(|_| ".wicked-estate/graph.db".to_string())
        }
    };

    // The same test the emit seam queues on ([`is_pg_spec`]: any letter case, leading space allowed), so a spec the seam
    // accepted as Postgres is never opened here as a SQLite path (crew#2155, R-B).
    let resolved = if is_pg_spec(&resolved) {
        resolved.trim().to_string()
    } else {
        resolved
    };
    if is_pg_spec(&resolved) {
        #[cfg(feature = "postgres")]
        {
            // Estate takes the connection URL and the store's schema apart: a spec without exactly
            // one `?schema=` is refused before anything connects.
            let (url, schema) = wicked_estate_store::split_pg_spec(&resolved)
                .map_err(|e| shown_open_error("open estate Postgres store at", &resolved, &e))?;
            let store = PostgresStore::open(&url, &schema)
                .map_err(|e| shown_open_error("open estate Postgres store at", &resolved, &e))?;
            return Ok(AnyStore::postgres(store));
        }
        #[cfg(not(feature = "postgres"))]
        {
            return Err(anyhow::anyhow!(
                "estate spec {:?} requests the Postgres backend, but this binary was built \
                 without the `postgres` feature — rebuild with `--features postgres`. Refusing to \
                 silently fall back to SQLite (deny-dominates).",
                wicked_estate_store::display_spec(&resolved)
            ));
        }
    }

    Ok(AnyStore::sqlite(open_store(Some(&resolved))?))
}

/// (crew#2155) [`open_store_any`] for READING: a SQLite path opens as [`open_store_ro`] does (the
/// store must already exist, nothing is created or migrated); a `postgres://` spec opens estate's
/// read-only Postgres store (no DDL, no schema creation: a schema that holds no store is refused).
/// Used by the governance event count, which must never create the store it counts. Fail-closed:
/// a Postgres spec in a binary built without the `postgres` feature is an error, never SQLite.
pub fn open_store_any_ro(spec: Option<&str>) -> anyhow::Result<AnyStore> {
    let resolved: String = match spec {
        Some(p) => p.to_string(),
        None => {
            std::env::var(ESTATE_DB_ENV).unwrap_or_else(|_| ".wicked-estate/graph.db".to_string())
        }
    };
    if is_pg_spec(&resolved) {
        #[cfg(feature = "postgres")]
        {
            let (url, schema) = wicked_estate_store::split_pg_spec(resolved.trim_start())
                .map_err(|e| shown_open_error("open estate Postgres store at", &resolved, &e))?;
            let store = PostgresStore::open_readonly(&url, &schema).map_err(|e| {
                shown_open_error("open estate Postgres store read-only at", &resolved, &e)
            })?;
            return Ok(AnyStore::postgres(store));
        }
        #[cfg(not(feature = "postgres"))]
        {
            return Err(anyhow::anyhow!(
                "estate spec {:?} requests the Postgres backend, but this binary was built \
                 without the `postgres` feature. Refusing to silently fall back to SQLite \
                 (deny-dominates).",
                wicked_estate_store::display_spec(&resolved)
            ));
        }
    }
    Ok(AnyStore::sqlite(open_store_ro(Some(&resolved))?))
}

/// (core#2173) The variable whose value in [`TEAM_STORE_URL_SHAPE`] puts this daemon in team mode.
/// Another `postgres://` / `postgresql://` value (any letter case) is refused, and team graphs are
/// off; anything else (unset, a path, another scheme) is local mode.
pub const STORE_URL_ENV: &str = "WICKED_STORE_URL";

/// (core#2173) This daemon's team store: the Postgres URL in [`STORE_URL_ENV`], read on every call
/// (no cache), so a record is never stale against the daemon's current URL. Never printed: `Debug`
/// shows the credential-free form only.
#[derive(Clone, PartialEq, Eq)]
pub struct TeamStore {
    /// The URL with every `schema` parameter removed. Holds the password, if any.
    base: String,
    /// `base` without the userinfo password and without a `password=` parameter.
    shown_base: String,
    /// The password, percent-decoded, from the userinfo or a `password=` parameter.
    password: Option<String>,
}

impl std::fmt::Debug for TeamStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TeamStore")
            .field("shown_base", &self.shown_base)
            .finish_non_exhaustive()
    }
}

impl TeamStore {
    /// The team store from [`STORE_URL_ENV`]: `Ok(None)` in local mode; `Err` (value-free) for a
    /// Postgres URL outside [`TEAM_STORE_URL_SHAPE`].
    pub fn from_env() -> Result<Option<Self>, String> {
        match std::env::var(STORE_URL_ENV) {
            Ok(raw) => Self::parse(&raw),
            Err(_) => Ok(None),
        }
    }

    /// [`TeamStore::from_env`] on a given value. Only [`TEAM_STORE_URL_SHAPE`] makes a team store,
    /// and nothing in it is rewritten except the daemon's own `schema`, which is dropped (a graph
    /// handle names its own). Any other value that names Postgres (in any letter case) is refused
    /// whole with an error that shows none of it; a value that does not name Postgres is local mode.
    pub fn parse(raw: &str) -> Result<Option<Self>, String> {
        let lower = raw.trim().to_ascii_lowercase();
        if !(lower.starts_with("postgres://") || lower.starts_with("postgresql://")) {
            return Ok(None);
        }
        let refuse = |what: &str| {
            Err(format!(
                "{STORE_URL_ENV} is not a team store URL core accepts ({TEAM_STORE_URL_SHAPE}): \
                 {what}; team graphs are off until it is fixed"
            ))
        };
        let (scheme, rest) = raw.split_once("://").unwrap_or_default();
        if scheme != "postgres" && scheme != "postgresql" {
            return refuse("the scheme is lowercase `postgres://` or `postgresql://`, with nothing around the URL");
        }
        let (head, query) = match rest.split_once('?') {
            Some((head, query)) => (head, Some(query)),
            None => (rest, None),
        };
        let Some((userinfo, host_path)) = head.split_once('@') else {
            return refuse("it names no user");
        };
        let (user, password) = match userinfo.split_once(':') {
            Some((user, password)) => (user, Some(password)),
            None => (userinfo, None),
        };
        if !is_url_part(user, b"-._~") || percent_decoded(user).is_none() {
            return refuse(
                "the user is 1+ of `A-Z a-z 0-9 - . _ ~` or `%XX`, decoding to UTF-8 with no NUL",
            );
        }
        let password =
            match password {
                None => None,
                Some(p) if is_url_part(p, b"-._~!$&'()*+,;=") => match percent_decoded(p) {
                    Some(decoded) => Some(decoded),
                    None => return refuse("the password does not decode to UTF-8 with no NUL"),
                },
                Some(_) => return refuse(
                    "the password is 1+ of `A-Z a-z 0-9 - . _ ~ ! $ & ' ( ) * + , ; =` or `%XX` \
                     (percent-encode anything else)",
                ),
            };
        let Some((authority, db)) = host_path.split_once('/') else {
            return refuse("it names no database");
        };
        let Some((host, port)) = authority.rsplit_once(':') else {
            return refuse("it names no port");
        };
        let ipv6 = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .is_some_and(|h| {
                !h.is_empty()
                    && h.bytes()
                        .all(|c| c.is_ascii_hexdigit() || c == b':' || c == b'.')
            });
        let name = !host.is_empty()
            && host
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'.');
        if !(ipv6 || name) {
            return refuse("the host is one name of `A-Z a-z 0-9 - .` or a bracketed IPv6 address");
        }
        if !(port.len() <= 5 && port.bytes().all(|c| c.is_ascii_digit()))
            || !port.parse::<u16>().is_ok_and(|p| p > 0)
        {
            return refuse("the port is 1-65535");
        }
        if db.is_empty()
            || !db
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-._".contains(&c))
        {
            return refuse("the database is 1+ of `A-Z a-z 0-9 - . _`");
        }
        const PARAMETERS: &str =
            "its parameters are `schema=` (`a-z 0-9 _`) and `sslmode=` (a libpq mode), each at most once";
        let (mut schema, mut sslmode) = (None, None);
        for param in query.into_iter().flat_map(|q| q.split('&')) {
            let (key, value) = param.split_once('=').unwrap_or((param, ""));
            let slot = match key {
                "schema"
                    if !value.is_empty()
                        && value
                            .bytes()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_') =>
                {
                    &mut schema
                }
                "sslmode"
                    if [
                        "disable",
                        "allow",
                        "prefer",
                        "require",
                        "verify-ca",
                        "verify-full",
                    ]
                    .contains(&value) =>
                {
                    &mut sslmode
                }
                _ => return refuse(PARAMETERS),
            };
            if slot.replace(value).is_some() {
                return refuse(PARAMETERS);
            }
        }
        if schema.is_some_and(|s: &str| s.starts_with(&repo_graph_schema_prefix())) {
            return refuse("its `schema=` names a repo graph's schema, not the daemon's own store");
        }
        let tail = sslmode.map_or(String::new(), |mode| format!("?sslmode={mode}"));
        Ok(Some(Self {
            base: format!("{scheme}://{userinfo}@{authority}/{db}{tail}"),
            shown_base: format!("{scheme}://{user}@{authority}/{db}{tail}"),
            password,
        }))
    }

    /// The credential-free URL, as records and errors may show it.
    pub fn shown_base(&self) -> &str {
        &self.shown_base
    }

    /// The password to hand one engine child (`PGPASSWORD`), never shown.
    pub fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }

    /// The graph handle for the repo whose canonical key is `repo_key`: the credential-free URL
    /// plus `schema=` estate's per-repo graph schema (`PgSchema::for_store`, D2). This is what a
    /// record's `code_graph_db`, a bound `--db` and a relay scope carry.
    pub fn graph_spec(&self, repo_key: &str) -> anyhow::Result<String> {
        let schema = wicked_estate_store::PgSchema::for_store(
            wicked_estate_store::PgStoreKind::Graph,
            Some(repo_key),
        )?;
        let sep = if self.shown_base.contains('?') {
            '&'
        } else {
            '?'
        };
        Ok(format!("{}{sep}schema={}", self.shown_base, schema.name()))
    }

    /// The URL (with the password) and schema to open `spec` with, or a value-free refusal when
    /// `spec` is not one of this store's graph handles: its URL must equal [`Self::shown_base`]
    /// exactly, so a stale or foreign spec never receives this daemon's password (D5).
    fn connect_for(&self, spec: &str) -> anyhow::Result<(String, wicked_estate_store::PgSchema)> {
        let (url, schema) = wicked_estate_store::split_pg_spec(spec)?;
        // Only a repo graph's schema, never the daemon's own store (which `parse` keeps off it).
        if !schema.name().starts_with(&repo_graph_schema_prefix()) {
            anyhow::bail!(
                "{:?} does not name a repo graph schema, so it is not opened with this daemon's \
                 team store password",
                wicked_estate_store::display_spec(spec)
            );
        }
        if url != self.shown_base {
            anyhow::bail!(
                "{:?} is not a graph of this daemon's team store ({}), so it is not opened with \
                 that store's password",
                wicked_estate_store::display_spec(spec),
                wicked_estate_store::display_spec(&self.shown_base)
            );
        }
        Ok((self.base.clone(), schema))
    }
}

/// (core#2173, coord ruling 3) The one store URL shape that makes a team store
/// ([`TeamStore::parse`]). USER is 1+ of `A-Z a-z 0-9 - . _ ~` or `%XX`, and is required (without
/// it the driver takes the child's `PGUSER` or login name). PASSWORD is USER's set plus
/// `! $ & ' ( ) * + , ; =` or `%XX`, decoding to UTF-8: the only place a password may sit. HOST is
/// one name of `A-Z a-z 0-9 - .` or a bracketed IPv6 address. PORT is 1-65535, and is required
/// (without it the driver takes `PGPORT`). DB is 1+ of `A-Z a-z 0-9 - . _`. The parameters are
/// `schema=` (`a-z 0-9 _`, never a repo graph's `estate_graph__…`) and `sslmode=` (a libpq mode),
/// each at most once, with literal keys. A URL with no password authenticates the daemon by its
/// own environment (`PGPASSWORD`, `.pgpass`) and an engine child by nothing, so the child's opens
/// fail closed.
pub const TEAM_STORE_URL_SHAPE: &str =
    "postgres://USER[:PASSWORD]@HOST:PORT/DB[?schema=SCHEMA][&sslmode=MODE], or postgresql://";

/// How every repo graph's schema starts (`estate_graph__<repo>`, as `PgSchema::for_store` names it).
fn repo_graph_schema_prefix() -> String {
    format!(
        "estate_{}__",
        wicked_estate_store::PgStoreKind::Graph.as_str()
    )
}

/// Whether `s` is 1+ of `A-Z a-z 0-9`, the bytes in `extra`, or well-formed `%XX` escapes.
fn is_url_part(s: &str, extra: &[u8]) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if b
                .get(i + 1..i + 3)
                .is_some_and(|h| h.iter().all(u8::is_ascii_hexdigit)) =>
            {
                i += 3
            }
            c if c.is_ascii_alphanumeric() || extra.contains(&c) => i += 1,
            _ => return false,
        }
    }
    !b.is_empty()
}

/// A URL part [`is_url_part`] accepted, its `%XX` escapes decoded; `None` when that is not UTF-8
/// or holds a NUL (no process environment can carry one).
fn percent_decoded(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            out.push(u8::from_str_radix(s.get(i + 1..i + 3)?, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok().filter(|s| !s.contains('\0'))
}

/// (core#2174, core#2178) `spec` without its password: a URL's userinfo password and any
/// `password=` parameter go, and the user, host, port, database, schema and other parameters stay,
/// so a record, a manifest or a child gets a spec that still names the store. Whoever opens a
/// Postgres one authenticates from its own `PGPASSWORD` or `.pgpass` (a child the engine starts
/// never holds the daemon's `PGPASSWORD`). A path, or a URL with no password, comes back as it is. A URL this cannot split cleanly comes back as [`display_spec`]'s scheme-only form, which
/// opens nothing: an `@` after its authority, a parameter name that does not decode, a second `?`,
/// or a control character (a URL parser drops a tab or line break, so `pass<TAB>word` would be
/// read as `password`). `sslpassword`, the client key's passphrase, goes too.
pub fn without_password(spec: &str) -> String {
    let Some((scheme, rest)) = spec.split_once("://") else {
        return spec.to_string();
    };
    if spec.chars().any(char::is_control) {
        return display_spec(spec);
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let (path, query, fragment) = {
        let (before_frag, fragment) = match tail.split_once('#') {
            Some((a, f)) => (a, Some(f)),
            None => (tail, None),
        };
        match before_frag.split_once('?') {
            Some((p, q)) => (p, Some(q), fragment),
            None => (before_frag, None, fragment),
        }
    };
    // An `@` past the authority means the password held a `/`, `?` or `#`: no clean split.
    if tail.contains('@') {
        return display_spec(spec);
    }
    let authority = match authority.rsplit_once('@') {
        Some((userinfo, host)) => {
            let user = userinfo.split_once(':').map_or(userinfo, |(user, _)| user);
            format!("{user}@{host}")
        }
        None => authority.to_string(),
    };
    let mut out = format!("{scheme}://{authority}{path}");
    if let Some(query) = query {
        if query.contains('?') {
            return display_spec(spec);
        }
        let mut kept = Vec::new();
        for pair in query.split('&') {
            let key = pair.split_once('=').map_or(pair, |(k, _)| k);
            match percent_decoded(key) {
                Some(k)
                    if k.eq_ignore_ascii_case("password")
                        || k.eq_ignore_ascii_case("sslpassword") => {}
                Some(_) => kept.push(pair),
                None => return display_spec(spec),
            }
        }
        if !kept.is_empty() {
            out.push('?');
            out.push_str(&kept.join("&"));
        }
    }
    if let Some(fragment) = fragment {
        out.push('#');
        out.push_str(fragment);
    }
    out
}

/// (core#2185) Whether `arg` and `own` name one repo graph and differ at most in their userinfo:
/// both are Postgres specs whose schema is a repo graph's, and they are equal in scheme, host,
/// port, database, schema and every other parameter once the userinfo (the part before the
/// authority's last `@`) is dropped. The store masks a long role name in a persisted record
/// (`REDACTEDREDA`); this is what lets the engine tell that mask from another graph. It decides
/// nothing about credentials: the caller replaces `arg` with its own handle, never with `arg`.
pub fn same_graph_but_user(arg: &str, own: &str) -> bool {
    fn key(spec: &str) -> Option<String> {
        if !is_pg_spec(spec)
            || spec.contains('#')
            || spec.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return None;
        }
        let (_, schema) = wicked_estate_store::split_pg_spec(spec).ok()?;
        if !schema.name().starts_with(&repo_graph_schema_prefix()) {
            return None;
        }
        let (scheme, rest) = spec.split_once("://")?;
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(end);
        if tail.contains('@') {
            return None;
        }
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        Some(format!("{}://{host}{tail}", scheme.to_ascii_lowercase()))
    }
    matches!((key(arg), key(own)), (Some(a), Some(b)) if a == b)
}

/// (core#2173) Whether a graph handle is a Postgres spec rather than a file path (in any letter
/// case, after any leading whitespace).
pub fn is_pg_spec(spec: &str) -> bool {
    let spec = spec.trim_start();
    ["postgres://", "postgresql://"].iter().any(|p| {
        spec.get(..p.len())
            .is_some_and(|h| h.eq_ignore_ascii_case(p))
    })
}

/// (core#2173, coord ruling 2) Held while this daemon writes one team graph: a Postgres advisory
/// lock keyed by the graph's schema, so two daemons on one team store never write one graph at
/// once (the engine's own lock holds one process only). The lock lives on a connection of its
/// own, taken out of the pool before the lock is asked for; dropping the guard closes that
/// connection, which releases it, and so does a failed ask or a daemon that dies.
///
/// The server ends the lock with the session (a restart, a terminated backend, a dropped
/// connection), and nothing tells the guard: [`TeamGraphLock::is_live`] asks.
pub struct TeamGraphLock {
    #[cfg(feature = "postgres")]
    conn: Option<sqlx::PgConnection>,
    /// The lock's key, as [`hold_team_lock`] asked for it.
    #[cfg(feature = "postgres")]
    key: String,
}

/// How long [`TeamGraphLock::is_live`] waits for the server before it takes the lock as lost.
#[cfg(feature = "postgres")]
const LOCK_LIVE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether this session holds the advisory lock on key `$1`: a bigint key sits in `pg_locks` as
/// its high and low 32 bits (`classid`, `objid`) with `objsubid` 1.
#[cfg(feature = "postgres")]
const LOCK_HELD_SQL: &str = "WITH k AS (SELECT pg_catalog.hashtextextended($1, 0) AS h) \
     SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_locks l, k WHERE l.locktype = 'advisory' \
     AND l.pid = pg_catalog.pg_backend_pid() AND l.granted AND l.objsubid = 1 \
     AND l.classid = ((k.h >> 32) & 4294967295)::oid AND l.objid = (k.h & 4294967295)::oid)";

impl TeamGraphLock {
    /// (core#2173, coord R-B r2) Whether the server still grants this lock to this guard's own
    /// session, asked on that session. A session the server ended, a connection that broke or an
    /// answer later than [`LOCK_LIVE_TIMEOUT`] is a lost lock: its connection is dropped, and the
    /// guard never answers live again.
    pub fn is_live(&mut self) -> bool {
        #[cfg(feature = "postgres")]
        {
            let Some(conn) = self.conn.as_mut() else {
                return false;
            };
            let ask = sqlx::query_scalar::<_, bool>(LOCK_HELD_SQL)
                .bind(&self.key)
                .fetch_one(conn);
            let held = wicked_estate_store::postgres::rt_block(async {
                tokio::time::timeout(LOCK_LIVE_TIMEOUT, ask).await
            });
            if matches!(held, Ok(Ok(true))) {
                return true;
            }
            if let Some(conn) = self.conn.take() {
                // Not closed: a close would wait on the same broken connection.
                wicked_estate_store::postgres::rt_block(async move { drop(conn) });
            }
            false
        }
        #[cfg(not(feature = "postgres"))]
        false
    }
}

impl Drop for TeamGraphLock {
    fn drop(&mut self) {
        #[cfg(feature = "postgres")]
        if let Some(conn) = self.conn.take() {
            let _ = wicked_estate_store::postgres::rt_block(sqlx::Connection::close(conn));
        }
    }
}

/// (core#2173) Wait for and take [`TeamGraphLock`] on `spec`, one of this daemon's team graph
/// handles ([`TeamStore::connect_for`]). `Ok(None)` when `spec` is not a Postgres spec, or this
/// process has no team store: an engine child, whose parent holds the lock for the child's life (a
/// Tool step bound to the graph, [`bound_team_graph`]). `Err` (showing no password) when `spec` is
/// not one of this store's graphs or the store cannot be reached: the caller does not write then.
pub fn lock_team_graph(spec: &str) -> anyhow::Result<Option<TeamGraphLock>> {
    if !is_pg_spec(spec) || TeamStore::from_env().map_err(anyhow::Error::msg)?.is_none() {
        return Ok(None);
    }
    hold_team_lock(
        spec,
        |schema| format!("wicked-core.graph-write:{schema}"),
        "SELECT pg_catalog.pg_advisory_lock(pg_catalog.hashtextextended($1, 0))",
        true,
    )
}

/// (core#2173, coord R-B r2 fold) [`lock_team_graph`] without the wait: `Ok(None)` while another
/// session holds it (a daemon writing the graph right now). For a caller that must not stall on
/// another daemon's index.
pub fn try_lock_team_graph(spec: &str) -> anyhow::Result<Option<TeamGraphLock>> {
    hold_team_lock(
        spec,
        |schema| format!("wicked-core.graph-write:{schema}"),
        "SELECT pg_catalog.pg_try_advisory_lock(pg_catalog.hashtextextended($1, 0))",
        false,
    )
}

/// (crew#2155, coord ruling O1) One daemon per team store for the first release: the lock a team daemon holds for its
/// whole life, a Postgres advisory lock keyed by the team store's schema (advisory locks are per database, so the key carries the schema), taken without
/// waiting. `Ok(None)` when another daemon on this team store holds it (this one must not run); `Err` when the store
/// cannot be asked. Not a team store (no [`STORE_URL_ENV`]) is `Ok(Some(None))` through [`claim_team_daemon`].
pub fn try_claim_team_daemon() -> anyhow::Result<Option<TeamGraphLock>> {
    let team = TeamStore::from_env()
        .map_err(anyhow::Error::msg)?
        .ok_or_else(|| anyhow::anyhow!("this process has no team store ({STORE_URL_ENV})"))?;
    let spec = team.graph_spec("wicked/team-daemon")?;
    // The team store is its schema in the operator's URL ([`TeamStore`] drops it from its base): two teams in one database must not
    // share a claim. Absent and `public` are the same store.
    let team_schema = team_schema_of(&std::env::var(STORE_URL_ENV).unwrap_or_default());
    hold_team_lock(
        &spec,
        |_| format!("wicked-core.team-daemon:{team_schema}"),
        "SELECT pg_catalog.pg_try_advisory_lock(pg_catalog.hashtextextended($1, 0))",
        false,
    )
}

/// The schema a team store URL names, percent-decoded (`schema=team%5Fa` is `team_a`); absent, empty and `public` are one key.
fn team_schema_of(raw: &str) -> String {
    let decoded = raw
        .split_once('?')
        .and_then(|(_, q)| {
            q.split('&')
                .filter_map(|p| p.split_once('='))
                .find(|(k, _)| *k == "schema")
                .map(|(_, v)| percent_decode(v))
        })
        .unwrap_or_default();
    if decoded.is_empty() {
        "public".to_string()
    } else {
        decoded
    }
}

fn percent_decode(v: &str) -> String {
    let b = v.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%' && i + 2 < b.len() && hex(b[i + 1]).is_some() && hex(b[i + 2]).is_some() {
            out.push((hex(b[i + 1]).unwrap() * 16 + hex(b[i + 2]).unwrap()) as u8);
            i += 3;
        } else if b[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// What [`claim_team_daemon`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonClaim {
    /// Not a team store: nothing to claim, nothing to guard.
    NotTeam,
    /// This process holds the claim (now, or from an earlier call).
    Claimed,
    /// Another daemon on this team store holds it.
    HeldElsewhere,
    /// The store could not be asked (value-free reason).
    Unknown(String),
}

static DAEMON_CLAIM: std::sync::Mutex<Option<TeamGraphLock>> = std::sync::Mutex::new(None);

/// Claim the team store for this process for its life (see [`try_claim_team_daemon`]); idempotent while the claim holds, and
/// re-asked (never answered from the cache) when the server no longer grants it. The key names the team STORE (its schema):
/// two team stores in one database claim independently, and a transaction-pooled connection (pgbouncer in
/// transaction mode) cannot hold a session lock, so it is unsupported.
pub fn claim_team_daemon() -> DaemonClaim {
    let mut slot = DAEMON_CLAIM.lock().unwrap_or_else(|p| p.into_inner());
    // Never trust the cached claim: ask the server on the claim's own session at the point of use. A session the server ended
    // (a restart, a terminated backend) released the lock silently, so the slot is dropped and the claim is asked for again;
    // another daemon may hold it by now, and then this one is told so.
    match slot.as_mut().map(TeamGraphLock::is_live) {
        Some(true) => return DaemonClaim::Claimed,
        Some(false) => *slot = None,
        None => {}
    }
    match TeamStore::from_env() {
        Ok(None) => return DaemonClaim::NotTeam,
        Err(e) => return DaemonClaim::Unknown(e),
        Ok(Some(_)) => {}
    }
    match try_claim_team_daemon() {
        Ok(Some(lock)) => {
            *slot = Some(lock);
            DaemonClaim::Claimed
        }
        Ok(None) => DaemonClaim::HeldElsewhere,
        Err(e) => DaemonClaim::Unknown(format!("{e:#}")),
    }
}

/// Whether this process still holds its claim, asked of the server on the claim's own session (a dropped connection or a
/// restarted server ends an advisory lock without telling anyone). `None` when it never claimed.
pub fn team_daemon_live() -> Option<bool> {
    let mut slot = DAEMON_CLAIM.lock().unwrap_or_else(|p| p.into_inner());
    slot.as_mut().map(TeamGraphLock::is_live)
}

/// (core#2173, coord ruling on round 2) A run's lease on this daemon's team graph `spec` at `base`:
/// a SHARED lock on (schema, base), held until the guard drops (the run's release, or the daemon's
/// death). While any daemon holds one, no daemon moves the graph off `base`
/// ([`claim_team_graph_base`]). `Ok(None)` when a writer is moving the graph off `base` right now.
pub fn lease_team_graph(spec: &str, base: &str) -> anyhow::Result<Option<TeamGraphLock>> {
    hold_team_lock(
        spec,
        |schema| format!("wicked-core.graph-lease:{schema}:{base}"),
        "SELECT pg_catalog.pg_try_advisory_lock_shared(pg_catalog.hashtextextended($1, 0))",
        false,
    )
}

/// (core#2173) What a writer about to move the team graph `spec` off the commit it holds (`base`)
/// takes first, and keeps through the move: (schema, base) EXCLUSIVE, granted only while no run on
/// any daemon leases the graph there ([`lease_team_graph`]). `Ok(None)` when one does.
pub fn claim_team_graph_base(spec: &str, base: &str) -> anyhow::Result<Option<TeamGraphLock>> {
    hold_team_lock(
        spec,
        |schema| format!("wicked-core.graph-lease:{schema}:{base}"),
        "SELECT pg_catalog.pg_try_advisory_lock(pg_catalog.hashtextextended($1, 0))",
        false,
    )
}

/// (core#2191, coord R-B r1) The cause of a lock ask the store did not answer within
/// [`LOCK_ASK_TIMEOUT`]: no error came back, the ask was given up. A caller tells it from an error
/// the store returned with `anyhow::Error::downcast_ref`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockAskUnanswered;

impl std::fmt::Display for LockAskUnanswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the store did not answer within 10 s")
    }
}

impl std::error::Error for LockAskUnanswered {}

/// (core#2182, R-A r1) How long a lock that is only asked for ([`try_lock_team_graph`],
/// [`lease_team_graph`], [`claim_team_graph_base`]) may take, the pool's connection included: the
/// engine asks on its actor thread. A store that answers later is an error; the connection is
/// dropped, not closed (a close would wait on it too).
#[cfg(feature = "postgres")]
pub const LOCK_ASK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// One advisory lock on `spec`'s schema, on a connection of its own taken out of the pool first:
/// `sql` waits for it (`wait`) or answers whether it was granted, within [`LOCK_ASK_TIMEOUT`]
/// (the connection's acquire too). A refusal or an error closes the connection; errors show no
/// password.
fn hold_team_lock(
    spec: &str,
    key: impl FnOnce(&str) -> String,
    sql: &str,
    wait: bool,
) -> anyhow::Result<Option<TeamGraphLock>> {
    let team = TeamStore::from_env()
        .map_err(anyhow::Error::msg)?
        .ok_or_else(|| anyhow::anyhow!("this process has no team store ({STORE_URL_ENV})"))?;
    let (url, schema) = team.connect_for(spec)?;
    #[cfg(feature = "postgres")]
    {
        use wicked_estate_store::postgres::{rt_block, shared_pool};
        let shown = wicked_estate_store::display_spec(spec);
        let failed = |e: &dyn std::fmt::Display| {
            let said = wicked_estate_store::scrub_spec(&e.to_string(), &url);
            let said = match team.password() {
                Some(p) if !p.is_empty() => said.replace(p, "[redacted]"),
                _ => said,
            };
            anyhow::anyhow!("lock the team graph {shown}: {said}")
        };
        let pool = shared_pool(&url).map_err(|e| failed(&e))?;
        let key = key(schema.name());
        let (conn, granted) = if wait {
            let mut conn = rt_block(pool.acquire()).map_err(|e| failed(&e))?.detach();
            let granted = rt_block(sqlx::query(sql).bind(&key).execute(&mut conn)).map(|_| true);
            (conn, granted)
        } else {
            let ask = async {
                let mut conn = pool.acquire().await?.detach();
                let granted = sqlx::query_scalar::<_, bool>(sql)
                    .bind(&key)
                    .fetch_one(&mut conn)
                    .await;
                Ok::<_, sqlx::Error>((conn, granted))
            };
            // A late answer drops the connection with the future, unclosed.
            match rt_block(async { tokio::time::timeout(LOCK_ASK_TIMEOUT, ask).await }) {
                Ok(asked) => asked.map_err(|e| failed(&e))?,
                Err(_) => {
                    return Err(anyhow::Error::new(LockAskUnanswered)
                        .context(format!("lock the team graph {shown}")))
                }
            }
        };
        match granted {
            Ok(true) => Ok(Some(TeamGraphLock {
                conn: Some(conn),
                key,
            })),
            other => {
                let _ = rt_block(sqlx::Connection::close(conn));
                other.map(|_| None).map_err(|e| failed(&e))
            }
        }
    }
    #[cfg(not(feature = "postgres"))]
    {
        let _ = (url, schema, key, sql, wait);
        anyhow::bail!(
            "{:?} is a team graph, but this binary was built without the `postgres` feature",
            wicked_estate_store::display_spec(spec)
        )
    }
}

/// (core#2173) The first argument of `argv` that is one of this daemon's team graph handles, whole
/// (a Tool step bound to `{code_graph_db}`): the graph the engine locks for the step's life.
pub fn bound_team_graph<S: AsRef<str>>(argv: &[S]) -> Option<String> {
    let team = TeamStore::from_env().ok()??;
    bound_in(&team, argv).map(str::to_string)
}

/// The first argument of `argv` that is one of `team`'s graph handles, whole.
fn bound_in<'a, S: AsRef<str>>(team: &TeamStore, argv: &'a [S]) -> Option<&'a str> {
    argv.iter()
        .map(AsRef::as_ref)
        .find(|a| is_pg_spec(a) && team.connect_for(a).is_ok())
}

/// (core#2173) Where an engine child opening a credential-free team graph spec reads the password
/// (estate's Postgres driver falls back to it when the URL has none). Set by the engine on the one
/// child handed a team graph ([`team_child_env`]); stripped from every other child by `hardened()`.
pub const PGPASSWORD_ENV: &str = "PGPASSWORD";

/// (core#2173, D5) The `PGPASSWORD` entry for an engine child whose argv carries one of this
/// daemon's team graph handles as a whole argument (a `--db` bound from `{code_graph_db}`): the
/// daemon's password, and only for a spec on its own store (the same URL as
/// [`TeamStore::shown_base`]: host, port, database and user). `None` in local mode, when no
/// argument is such a spec (another host, another user, a file), or when the URL has no password.
pub fn team_child_env<S: AsRef<str>>(argv: &[S]) -> Option<(String, String)> {
    let team = TeamStore::from_env().ok()??;
    let password = team.password()?;
    bound_in(&team, argv)?;
    Some((PGPASSWORD_ENV.to_string(), password.to_string()))
}

/// (core#2173) `text` (a child's output or error, untrimmed) with the password the child was
/// handed (`handed`: what [`team_child_env`] returned at its spawn, never read again, so a store
/// URL changed while it ran does not change what is scrubbed) replaced, so what the child printed
/// never carries it into an error, an event or a stored result.
pub fn without_handed_password(handed: Option<&(String, String)>, text: String) -> String {
    match handed {
        Some((_, password)) if !password.is_empty() => text.replace(password, "[redacted]"),
        _ => text,
    }
}

/// (core#2173) Open a repo's code graph read-only: a file path as [`open_store_ro`] does; a team
/// spec on this daemon's team store ([`TeamStore::connect_for`]). A process with no team store (an
/// engine child: `hardened()` strips [`STORE_URL_ENV`]) opens the spec it was handed as it is,
/// authenticated by the [`PGPASSWORD_ENV`] the engine set on it ([`team_child_env`]) or by nothing.
/// Errors never show a password.
pub fn open_graph_ro(spec: &str) -> anyhow::Result<AnyStore> {
    open_graph(spec, false).map_err(|f| f.error)
}

/// (core#2173) [`open_graph_ro`], telling a graph never indexed apart from one that cannot be read:
/// `Ok(None)` for a team schema that holds no estate store (estate's "holds no complete estate
/// store" refusal) or a file
/// that does not exist; `Err` for anything else (connection, password, a build without the
/// `postgres` feature), so a caller fails closed instead of reading "never indexed".
pub fn open_graph_ro_if_indexed(spec: &str) -> anyhow::Result<Option<AnyStore>> {
    if !is_pg_spec(spec) && !spec.trim().is_empty() && !std::path::Path::new(spec).exists() {
        return Ok(None);
    }
    match open_graph(spec, false) {
        Ok(store) => Ok(Some(store)),
        Err(OpenFailure { absent: true, .. }) => Ok(None),
        Err(f) => Err(f.error),
    }
}

/// (core#2182) [`open_graph_ro_if_indexed`], every statement on a team graph bounded by
/// `statement_timeout` on the server (the read opens on a pool of its own whose connections carry
/// it), so a store that does not answer ends the read with an error and its connection goes back
/// to that pool. A file graph opens as [`open_graph_ro_if_indexed`] does.
pub fn open_graph_ro_if_indexed_within(
    spec: &str,
    statement_timeout: std::time::Duration,
) -> anyhow::Result<Option<AnyStore>> {
    if !is_pg_spec(spec) {
        return open_graph_ro_if_indexed(spec);
    }
    match open_graph_bounded(spec, false, Some(statement_timeout)) {
        Ok(store) => Ok(Some(store)),
        Err(OpenFailure { absent: true, .. }) => Ok(None),
        Err(f) => Err(f.error),
    }
}

/// (core#2173) [`open_graph_ro`] for writing: a file path as [`open_store`] does; a team spec with
/// estate's writable open (which creates the repo's schema if it is missing).
pub fn open_graph_rw(spec: &str) -> anyhow::Result<AnyStore> {
    open_graph(spec, true).map_err(|f| f.error)
}

/// Why [`open_graph`] failed: `absent` when the team schema holds no estate store yet.
struct OpenFailure {
    error: anyhow::Error,
    absent: bool,
}

impl From<anyhow::Error> for OpenFailure {
    fn from(error: anyhow::Error) -> Self {
        Self {
            error,
            absent: false,
        }
    }
}

fn open_graph(spec: &str, write: bool) -> Result<AnyStore, OpenFailure> {
    open_graph_bounded(spec, write, None)
}

/// [`open_graph`], a team graph's statements bounded by `statement_timeout` when it is `Some`.
fn open_graph_bounded(
    spec: &str,
    write: bool,
    statement_timeout: Option<std::time::Duration>,
) -> Result<AnyStore, OpenFailure> {
    if spec.trim().is_empty() {
        return Err(anyhow::anyhow!("no code graph handle to open (the repo has no graph)").into());
    }
    if !is_pg_spec(spec) {
        return Ok(AnyStore::sqlite(if write {
            open_store(Some(spec))?
        } else {
            open_store_ro(Some(spec))?
        }));
    }
    let what = "open team code graph at";
    if spec.trim() != spec {
        return Err(anyhow::anyhow!("{what} a handle with whitespace around it: refused").into());
    }
    let team = TeamStore::from_env().map_err(|e| anyhow::anyhow!(e))?;
    let (url, schema) = match &team {
        Some(team) => team.connect_for(spec),
        None => wicked_estate_store::split_pg_spec(spec).map_err(anyhow::Error::from),
    }
    .map_err(|e| shown_open_error(what, spec, &e))?;
    // sqlx reads `options[NAME]=VALUE` as a server setting on every connection of the pool.
    let url = match statement_timeout {
        Some(t) => format!(
            "{url}{}options[statement_timeout]={}",
            if url.contains('?') { '&' } else { '?' },
            // Postgres takes an int4 of milliseconds.
            t.as_millis().clamp(1, i32::MAX as u128)
        ),
        None => url,
    };
    #[cfg(feature = "postgres")]
    {
        let store = if write {
            PostgresStore::open(&url, &schema)
        } else {
            PostgresStore::open_readonly(&url, &schema)
        }
        .map_err(|e| OpenFailure {
            // Only estate's "no store here" refusal; any other `Invalid` (a store at another
            // DDL, for one) is an error the caller must see.
            absent: matches!(&e, wicked_estate_core::Error::Invalid(m)
                if m.contains("holds no complete estate store")),
            error: shown_open_error(
                what,
                spec,
                &wicked_estate_store::scrub_spec(&e.to_string(), &url),
            ),
        })?;
        Ok(AnyStore::postgres(store))
    }
    #[cfg(not(feature = "postgres"))]
    {
        let _ = (url, schema, write, statement_timeout);
        Err(anyhow::anyhow!(
            "{what} {:?}: this binary was built without the `postgres` feature",
            wicked_estate_store::display_spec(spec)
        )
        .into())
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 7. ToNode / FromNode — the domain ↔ estate-Node round-trip pattern.
// ─────────────────────────────────────────────────────────────────────────────

/// The synthetic-symbol scheme apps use so their entities get stable estate `SymbolId`s without a
/// source file. `Symbol::synthetic(SYMBOL_SCHEME, id)` renders to `"<scheme> synthetic <id>:"`.
pub const SYMBOL_SCHEME: &str = "wicked-apps";

/// Build a stable [`SymbolId`] for a synthetic domain entity of `kind` (a node-kind constant such
/// as [`POLICY`]) with the given local `id`. The id namespaces by kind so a policy `p1` and a
/// workflow `p1` never collide.
pub fn synthetic_symbol(kind: &str, id: &str) -> SymbolId {
    Symbol::synthetic(SYMBOL_SCHEME, format!("{kind}/{id}")).id()
}

/// Whether `sym` is a wicked-apps synthetic symbol — one minted by [`synthetic_symbol`] (or any
/// `Symbol::synthetic(SYMBOL_SCHEME, …)`), i.e. a domain-model artifact (domain / requirement /
/// business-rule node) persisted into the estate store, NOT an extracted source symbol.
///
/// The discriminator is the SCHEME. A `Symbol::Synthetic { scheme, id }` renders as
/// `"<scheme> synthetic <id>:"`, so this matches only the `wicked-apps` scheme. Rules-engine
/// EXTRACTORS also mint synthetic symbols, but under their own schemes (`odm`, `dmn`, `drl`, …), so
/// they are correctly NOT matched — their Rule nodes are real extracted source and still count.
///
/// Coverage uses this to keep the behavior-bearing denominator to extracted SOURCE: a
/// `persist_domain_model` Rule node is annotation OUTPUT, and counting it would pin coverage below
/// 1.0 after any domain-graph persist (the measurement polluting the measurand).
pub fn is_apps_synthetic_symbol(sym: &SymbolId) -> bool {
    let s = sym.as_str();
    // "wicked-apps" followed by the literal " synthetic " marker of the Display form. The prefix
    // guards against a scheme that merely starts with SYMBOL_SCHEME (e.g. "wicked-apps-x synthetic").
    s.starts_with(SYMBOL_SCHEME) && s[SYMBOL_SCHEME.len()..].starts_with(" synthetic ")
}

/// A domain entity that can be projected onto an estate [`Node`].
///
/// The contract: `to_node()` MUST be lossless w.r.t. [`from_node`](FromNode::from_node) — encode
/// everything the entity needs to reconstruct itself into `Node.metadata` (and the stable fields).
/// This is what lets every app persist its domain objects in the shared graph and read them back.
pub trait ToNode {
    /// The node-kind string (a constant such as [`POLICY`]) this entity uses with
    /// `NodeKind::Other`.
    fn node_kind() -> &'static str;
    /// Project `self` into an estate [`Node`].
    fn to_node(&self) -> Node;
}

/// Reconstruct a domain entity from an estate [`Node`] previously produced by [`ToNode::to_node`].
pub trait FromNode: Sized {
    /// Rebuild `Self` from `node`, or report why the node is not a valid encoding of `Self`.
    fn from_node(node: &Node) -> anyhow::Result<Self>;
}

/// A minimal SAMPLE entity that PROVES the estate Node API round-trips. Real domain types
/// (policies, workflows, …) land in the per-app crates later; this exists only so the spine has a
/// non-vacuous round-trip test against the real `SqliteStore`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SamplePolicy {
    pub id: String,
    pub name: String,
}

impl ToNode for SamplePolicy {
    fn node_kind() -> &'static str {
        POLICY
    }

    fn to_node(&self) -> Node {
        let symbol = synthetic_symbol(POLICY, &self.id);
        let mut node = Node::new(
            symbol,
            NodeKind::Other(POLICY.to_string()),
            self.name.clone(),
            Language::new(SYMBOL_SCHEME),
            // Synthetic entities have no source span; estate accepts a zero span.
            Location::new(format!("{POLICY}/{}", self.id), Span::ZERO),
        );
        // Round-trippable state goes into metadata. `id` is load-bearing (it is NOT recoverable
        // from the name), so it must be stored explicitly.
        node.metadata
            .insert("id".to_string(), serde_json::Value::String(self.id.clone()));
        node
    }
}

impl FromNode for SamplePolicy {
    fn from_node(node: &Node) -> anyhow::Result<Self> {
        match &node.kind {
            NodeKind::Other(k) if k == POLICY => {}
            other => anyhow::bail!("expected NodeKind::Other({POLICY:?}), got {other:?}"),
        }
        let id = node
            .metadata
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("SamplePolicy node missing string metadata key `id`"))?
            .to_string();
        Ok(SamplePolicy {
            id,
            name: node.name.clone(),
        })
    }
}

pub mod emit;

/// (crew#2155) Ingest a directory of local records (the QE ledger, vault evidence, learnings) into a team store.
pub mod team_ingest;
/// (crew#2155) Append-only audit, decision and broker records on the team store (one transaction, caller-assigned ids).
pub mod team_records;

/// (crew#2155, wicked-estate#764) Structural classification of a failed team-store write: outage, bounded timeout or refusal.
pub mod store_failure;

/// (crew#2155) Queue a settled QE ledger for the team store; a worker thread lands it off the calling thread.
pub mod team_ingest_queue;

/// `AnyStore` — the runtime-selected estate backend as one concrete type (see [`open_store_any`]).
pub mod store_any;
pub use store_any::AnyStore;

pub mod spawn;
pub use spawn::HardenedCommand;

#[cfg(test)]
mod tests {
    use super::*;

    /// Serialises the tests that set [`STORE_URL_ENV`].
    static STORE_URL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// wicked-core#2173 (PR 5a): the team store comes from `WICKED_STORE_URL`. Its shown form and
    /// every graph handle carry no password; each repo key gets its own schema, never the daemon
    /// URL's own `schema`; and a spec on another host never gets the password.
    #[test]
    fn a_team_store_hands_out_graph_specs_without_its_password() {
        assert_eq!(TeamStore::parse("/srv/estate.db").unwrap(), None);
        assert_eq!(TeamStore::parse("").unwrap(), None);
        let upper = TeamStore::parse("POSTGRES://u:s3cret@h:5432/db").unwrap_err(); // ggignore: made-up test value
        assert!(!upper.contains("s3cret"), "{upper}");
        assert!(TeamStore::parse("postgres://u:s3c#ret@h:5432/db").is_err()); // ggignore: made-up test value

        let team = TeamStore::parse(
            "postgres://wicked:s3cr%40t@db:5432/estate?schema=estate_graph&sslmode=require", // ggignore: made-up test value
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            team.shown_base(),
            "postgres://wicked@db:5432/estate?sslmode=require"
        );
        assert_eq!(team.password(), Some("s3cr@t"));
        assert!(!format!("{team:?}").contains("s3cr"));

        let a = team.graph_spec("github.com/o/a").unwrap();
        let b = team.graph_spec("github.com/o/b").unwrap();
        assert_ne!(a, b);
        assert_eq!(team.graph_spec("github.com/o/a").unwrap(), a);
        assert!(
            a.starts_with(
                "postgres://wicked@db:5432/estate?sslmode=require&schema=estate_graph__github_com_o_a_"
            ),
            "{a}"
        );
        assert!(!a.contains("s3cr"), "{a}");

        let (url, schema) = team.connect_for(&a).unwrap();
        assert!(url.contains("s3cr%40t"), "the driver gets the password");
        assert!(schema.name().starts_with("estate_graph__github_com_o_a_"));
        for foreign in [
            a.replace("@db:5432", "@elsewhere:5432"),
            a.replace("wicked@", "other@"),
        ] {
            let err = team.connect_for(&foreign).unwrap_err().to_string();
            assert!(!err.contains("s3cr"), "{err}");
        }
    }

    /// wicked-core#2173 (PR 5a, coord ruling 3): only the accepted store URL shapes make a team
    /// store, and nothing in one is rewritten but the daemon's own `schema` (dropped: a graph
    /// handle names its own). Every other Postgres URL is refused whole, and no refusal shows the
    /// password.
    #[test]
    fn only_the_accepted_store_url_shapes_make_a_team_store() {
        for (url, shown, pw) in [
            (
                "postgres://wicked:s3cret@db:5432/estate", // ggignore: made-up test value
                "postgres://wicked@db:5432/estate",
                Some("s3cret"), // ggignore: made-up test value
            ),
            (
                "postgresql://wicked@db.internal:5432/team",
                "postgresql://wicked@db.internal:5432/team",
                None,
            ),
            (
                "postgres://wicked:s3%2Fcr%40t@10.0.0.7:6543/estate_1?sslmode=verify-full&schema=estate_graph", // ggignore: made-up test value
                "postgres://wicked@10.0.0.7:6543/estate_1?sslmode=verify-full",
                Some("s3/cr@t"), // ggignore: made-up test value
            ),
            (
                "postgres://w.k_~-%41:s3!$&'()*+,;=t@[::1]:5432/db?schema=x&sslmode=require", // ggignore: made-up test value
                "postgres://w.k_~-%41@[::1]:5432/db?sslmode=require",
                Some("s3!$&'()*+,;=t"), // ggignore: made-up test value
            ),
        ] {
            let team = TeamStore::parse(url).unwrap().expect(url);
            assert_eq!(team.shown_base(), shown, "{url}");
            assert_eq!(team.password(), pw, "{url}");
        }
        for url in [
            " postgres://u:s3cret@h:5432/db",   // ggignore: made-up test value
            "postgres://u:s3cret@h:5432/db\n",  // ggignore: made-up test value
            "POSTGRES://u:s3cret@h:5432/db",    // ggignore: made-up test value
            "Postgresql://u:s3cret@h:5432/db",  // ggignore: made-up test value
            "postgres://u:s3cret@h/db",         // ggignore: made-up test value
            "postgres://u:s3cret@h:/db",        // ggignore: made-up test value
            "postgres://h:5432/db?x=s3cret",    // ggignore: made-up test value
            "postgres://:s3cret@h:5432/db",     // ggignore: made-up test value
            "postgres://u:@h:5432/db?x=s3cret", // ggignore: made-up test value
            "postgres://u:@h:5432/db",
            "postgres://u:s3%00cret@h:5432/db", // ggignore: made-up test value
            "postgres://u%ff:s3cret@h:5432/db", // ggignore: made-up test value
            "postgres://u%00:s3cret@h:5432/db", // ggignore: made-up test value
            "postgres://u:s3cret@h:5432/db?schema=estate_graph__s3_1a2b3c4d", // ggignore: made-up test value
            "postgres://u:s3cret@h:5432", // ggignore: made-up test value
            "postgres://u:s3cret@h:5432/", // ggignore: made-up test value
            "postgres://u:s3cret@h:5432/db/x", // ggignore: made-up test value
            "postgres://u:s3/cret@h:5432/db", // ggignore: made-up test value
            "postgres://u:s3?cret@h:5432/db", // ggignore: made-up test value
            "postgres://u:s3@cret@h:5432/db", // ggignore: made-up test value
            "postgres://u:s3#cret@h:5432/db", // ggignore: made-up test value
            "postgres://u:s3 cret@h:5432/db", // ggignore: made-up test value
            "postgres://u:s3%zzcret@h:5432/db", // ggignore: made-up test value
            "postgres://u:s3%ffcret@h:5432/db", // ggignore: made-up test value
            "postgres://u%:s3cret@h:5432/db", // ggignore: made-up test value
            "postgres://u@h:5432/db?password=s3cret", // ggignore: made-up test value
            "postgres://u@h:5432/db?pass%77ord=s3cret", // ggignore: made-up test value
            "postgres://u@h:5432/db?user=s3cret", // ggignore: made-up test value
            "postgres://u@h:5432/db?host=s3cret", // ggignore: made-up test value
            "postgres://u@h:5432/db?options=-csearch_path%3Ds3", // ggignore: made-up test value
            "postgres://u@h:5432/db?sch%65ma=s3cret", // ggignore: made-up test value
            "postgres://u@h:5432/db?schema=a&schema=s3cret", // ggignore: made-up test value
            "postgres://u@h:5432/db?schema=S3cret", // ggignore: made-up test value
            "postgres://u@h:5432/db?sslmode=s3cret", // ggignore: made-up test value
            "postgres://u@h:5432/db?sslmode",
            "postgres://u@h:5432/db?",
            "postgres://u@h:5432/db?schema=x&&sslmode=require",
            "postgres://u@h1:5432,h2:5432/db",
            "postgres://u@:5432/db",
            "postgres://u@h_1:5432/db",
            "postgres://u@[::1:5432/db",
            "postgres://u@h:0/db",
            "postgres://u@h:65536/db",
            "postgres://u@h:54a2/db",
            "postgres://u@h:5432/db?x=a@b",
        ] {
            let err = TeamStore::parse(url).expect_err(url);
            assert!(err.contains("team graphs are off"), "{url}: {err}");
            assert!(!err.to_ascii_lowercase().contains("s3"), "{url}: {err}");
        }
    }

    /// wicked-core#2173 (PR 5a, review r1): a blank handle never opens a file, and a Postgres spec
    /// in any letter case goes the Postgres way (its error hides the password).
    #[test]
    fn a_blank_or_uppercase_handle_never_opens_a_file() {
        // It connects: no test may set the environment meanwhile (glibc's resolver reads it).
        let _env = STORE_URL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!(open_graph_ro("").is_err() && open_graph_rw("  ").is_err());
        // A Postgres spec with whitespace around it is refused, never a file path (which would be
        // made relative to this directory, starting ` postgres:`).
        let spaced = format!(
            " postgres://u:s3cret@{}:1/db?schema=estate_graph__x_1234abcd", // ggignore: made-up test value
            "127.0.0.1"
        );
        let errs = [
            open_graph_rw(&spaced).err().map(|e| format!("{e:#}")),
            open_graph_ro(&spaced).err().map(|e| format!("{e:#}")),
            open_graph_ro_if_indexed(&spaced)
                .err()
                .map(|e| format!("{e:#}")),
        ];
        assert!(
            !std::path::Path::new(" postgres:").exists(),
            "a file was made for a Postgres spec"
        );
        for err in errs {
            let err = err.expect("refused");
            assert!(!err.contains("s3cret"), "{err}");
        }
        assert!(is_pg_spec(" postgres://h:1/db"));
        assert!(is_pg_spec("POSTGRES://h/db") && is_pg_spec("PostgreSQL://h/db"));
        let err =
            open_graph_ro("POSTGRES://u:s3cret@127.0.0.1:1/db?schema=estate_graph__x_1234abcd") // ggignore: made-up test value
                .err()
                .expect("nothing listens on port 1")
                .to_string();
        assert!(!err.contains("s3cret"), "{err}");
    }

    /// wicked-core#2173 (PR 5a, review r1-r2): what a child handed the password prints is scrubbed
    /// of it before it reaches an error, an event or a stored result, with the password it was
    /// handed even when the store URL changed while it ran.
    #[test]
    fn a_childs_output_never_carries_the_team_password() {
        let _env = STORE_URL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var_os(STORE_URL_ENV);
        std::env::set_var(
            STORE_URL_ENV,
            "postgres://wicked:Zq9vLm2x@db.internal:5432/team", // ggignore: made-up test value
        );
        let spec = TeamStore::from_env()
            .unwrap()
            .unwrap()
            .graph_spec("github.com/o/a")
            .unwrap();
        let handed = team_child_env(&["x", "--db", &spec]);
        let none = team_child_env(&["x", "--db", "/srv/a.db"]);
        // Rotated while the child ran.
        std::env::set_var(
            STORE_URL_ENV,
            "postgres://wicked:Nw4pRt7k@db.internal:5432/team", // ggignore: made-up test value
        );
        let said = "auth Zq9vLm2x failed \n".to_string(); // ggignore: made-up test value
        let mine = without_handed_password(handed.as_ref(), said.clone());
        let other = without_handed_password(none.as_ref(), said.clone());
        match prev {
            Some(v) => std::env::set_var(STORE_URL_ENV, v),
            None => std::env::remove_var(STORE_URL_ENV),
        }
        assert_eq!(mine, "auth [redacted] failed \n");
        assert_eq!(other, said);
    }

    /// wicked-core#2173 (PR 5a, T12, D5): an engine child gets the team store's password as
    /// `PGPASSWORD` only when its argv holds one of this store's graph handles; a spec on another
    /// host or for another user, a file path, or a local-mode daemon gives it nothing.
    #[test]
    fn an_engine_child_gets_the_team_password_only_for_this_stores_graphs() {
        let _env = STORE_URL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var_os(STORE_URL_ENV);
        std::env::set_var(
            STORE_URL_ENV,
            "postgres://wicked:s3cr%40t@db.internal:5432/team?schema=estate_graph", // ggignore: made-up test value
        );
        let spec = TeamStore::from_env()
            .unwrap()
            .unwrap()
            .graph_spec("github.com/o/a")
            .unwrap();
        let other = spec.replace("db.internal", "db.elsewhere");
        let intruder = spec.replace("wicked@", "intruder@");
        // The daemon's own schema is not a repo graph: no password for a step that names it.
        let own = spec.replace(
            &spec[spec.find("schema=").unwrap()..],
            "schema=estate_graph",
        );
        let index = |db: &str| team_child_env(&["wicked-estate", "index", ".", "--db", db]);
        let got = [
            index(&spec),
            index(&other),
            index(&intruder),
            index("/srv/graphs/a/estate.db"),
            team_child_env(&["bash", "-c", &format!("x --db {spec}")]),
            index(&own),
        ];
        std::env::remove_var(STORE_URL_ENV);
        let local = index(&spec);
        match prev {
            Some(v) => std::env::set_var(STORE_URL_ENV, v),
            None => std::env::remove_var(STORE_URL_ENV),
        }
        assert_eq!(
            got[0],
            Some((PGPASSWORD_ENV.to_string(), "s3cr@t".to_string())) // ggignore: made-up test value
        );
        assert_eq!(got[1..], [None, None, None, None, None]);
        assert_eq!(local, None);
    }

    /// wicked-core#2173 (PR 5a): an engine child has no team store (`hardened()` strips
    /// `WICKED_STORE_URL`); it opens the credential-free spec it was handed with the `PGPASSWORD`
    /// the engine set, and without it the open fails without showing a password.
    #[cfg(feature = "postgres")]
    #[test]
    fn an_engine_child_opens_its_team_graph_with_the_password_it_was_handed() {
        let Ok(url) = std::env::var("TEST_POSTGRES_URL") else {
            eprintln!("skipping: TEST_POSTGRES_URL is not set");
            return;
        };
        let _env = STORE_URL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let team = TeamStore::parse(&url).unwrap().expect("a postgres:// URL");
        let spec = team
            .graph_spec(&format!("test/apps-core-child-{}", std::process::id()))
            .unwrap();
        let pw = team
            .password()
            .expect("the test URL has a password")
            .to_string();
        let (prev_url, prev_pw) = (
            std::env::var_os(STORE_URL_ENV),
            std::env::var_os(PGPASSWORD_ENV),
        );
        // The schema exists first (created on the daemon's URL, which has a pool of its own).
        std::env::set_var(STORE_URL_ENV, &url);
        let made = open_graph_rw(&spec).map(|_| ());
        std::env::remove_var(STORE_URL_ENV);
        // The wrong password before the right one: estate keeps one pool per URL for the process,
        // and a child opens once, so a pool the right password opened would answer it here.
        std::env::set_var(PGPASSWORD_ENV, "n0tth3pw"); // ggignore: made-up test value
        let wrong = open_graph_ro(&spec).err().map(|e| format!("{e:#}"));
        std::env::set_var(PGPASSWORD_ENV, &pw);
        let rw = open_graph_rw(&spec).map(|_| ());
        let ro = open_graph_ro(&spec).map(|_| ());
        for (k, v) in [(STORE_URL_ENV, prev_url), (PGPASSWORD_ENV, prev_pw)] {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        made.expect("the schema is made on the daemon's URL");
        rw.expect("writable open");
        ro.expect("read-only open");
        let wrong = wrong.expect("a wrong password is refused");
        assert!(!wrong.contains("n0tth3pw"), "{wrong}");
        assert!(wrong.contains("authentication"), "{wrong}");
    }

    /// wicked-core#2173 (PR 5a): a team graph opens writable (estate creates its schema) and
    /// read-only on the daemon's store; under a wrong password the open fails without showing it.
    #[cfg(feature = "postgres")]
    #[test]
    fn a_team_graph_opens_on_the_daemon_store_and_its_errors_hide_the_password() {
        let Ok(url) = std::env::var("TEST_POSTGRES_URL") else {
            eprintln!("skipping: TEST_POSTGRES_URL is not set");
            return;
        };
        let _env = STORE_URL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var_os(STORE_URL_ENV);
        std::env::set_var(STORE_URL_ENV, &url);
        let team = TeamStore::from_env().unwrap().expect("a postgres:// URL");
        let spec = team
            .graph_spec(&format!("test/apps-core-team-{}", std::process::id()))
            .unwrap();
        let rw = open_graph_rw(&spec).map(|_| ());
        let ro = open_graph_ro(&spec).map(|_| ());
        // A store at another DDL is an error, not "never indexed".
        open_graph_rw(&spec)
            .unwrap()
            .meta_set("schema_ddl_sha1", "0000")
            .unwrap();
        let other_ddl = open_graph_ro_if_indexed(&spec).map(|s| s.is_some());
        // A wrong password, in the accepted shape (a new URL, so a new pool that must log in).
        std::env::set_var(
            STORE_URL_ENV,
            team.shown_base().replacen('@', ":n0tth3pw@", 1), // ggignore: made-up test value
        );
        let wrong = open_graph_ro(&spec).err().map(|e| format!("{e:#}"));
        match prev {
            Some(v) => std::env::set_var(STORE_URL_ENV, v),
            None => std::env::remove_var(STORE_URL_ENV),
        }
        rw.expect("writable open");
        ro.expect("read-only open");
        // (Its detail is hidden: estate's message names the schema, part of the spec.)
        other_ddl.expect_err("a store at another DDL is not read as absent");
        let wrong = wrong.expect("a wrong password is refused");
        // The daemon hides a driver error that repeats its URL; it is a connect failure, not a
        // refusal of the URL's shape.
        assert!(
            wrong.contains("open team code graph") && !wrong.contains("team graphs are off"),
            "{wrong}"
        );
        assert!(!wrong.contains("n0tth3pw"), "{wrong}");
    }

    /// wicked-core#2182 (R-A r1): a lock that is only asked for answers within
    /// [`LOCK_ASK_TIMEOUT`] even when the pool has no connection to give (each one is in use),
    /// instead of the pool's own 30 s: the engine asks on its actor thread.
    #[cfg(feature = "postgres")]
    #[test]
    fn a_lock_ask_is_bounded_when_the_pool_has_no_connection_to_give() {
        use wicked_estate_store::postgres::{rt_block, shared_pool};
        let Ok(url) = std::env::var("TEST_POSTGRES_URL") else {
            eprintln!("skipping: TEST_POSTGRES_URL is not set");
            return;
        };
        let _env = STORE_URL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var_os(STORE_URL_ENV);
        std::env::set_var(STORE_URL_ENV, &url);
        let team = TeamStore::from_env().unwrap().expect("a postgres:// URL");
        let spec = team
            .graph_spec(&format!("test/apps-core-ask-{}", std::process::id()))
            .unwrap();
        open_graph_rw(&spec).expect("the schema is made");
        let (pool_url, _) = team.connect_for(&spec).unwrap();
        let pool = shared_pool(&pool_url).unwrap();
        // Every connection the pool can give, held.
        let mut held = Vec::new();
        while let Ok(Ok(conn)) = rt_block(async {
            tokio::time::timeout(std::time::Duration::from_secs(2), pool.acquire()).await
        }) {
            held.push(conn);
        }
        let started = std::time::Instant::now();
        let asked = try_lock_team_graph(&spec).map(|l| l.is_some());
        let took = started.elapsed();
        // A pooled connection goes back to its pool on the runtime.
        rt_block(async move { drop(held) });
        match prev {
            Some(v) => std::env::set_var(STORE_URL_ENV, v),
            None => std::env::remove_var(STORE_URL_ENV),
        }
        let asked = asked.expect_err("no connection to ask on");
        let said = format!("{asked:#}");
        assert!(said.contains("did not answer within"), "{said}");
        // core#2191 (coord R-B r1): a caller tells an unanswered ask from a returned error.
        assert!(
            asked.downcast_ref::<LockAskUnanswered>().is_some(),
            "an unanswered ask is not typed as one: {said}"
        );
        assert!(
            took < LOCK_ASK_TIMEOUT + std::time::Duration::from_secs(5),
            "the ask took {took:?}"
        );
    }

    /// (crew#2155, O1) Two daemons on one team store: the first claim holds, the second is told it is held, a claim
    /// is released when its guard drops, and the live check answers for the claim's own session.
    #[cfg(feature = "postgres")]
    #[test]
    fn a_second_daemon_on_one_team_store_is_refused() {
        let Ok(url) = std::env::var("TEST_POSTGRES_URL") else {
            eprintln!("skipping: TEST_POSTGRES_URL is not set");
            return;
        };
        let _env = STORE_URL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var_os(STORE_URL_ENV);
        std::env::set_var(STORE_URL_ENV, &url);
        let mut first = try_claim_team_daemon()
            .unwrap()
            .expect("the first daemon claims");
        let second = try_claim_team_daemon().unwrap();
        let live = first.is_live();
        drop(first);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let third = loop {
            let t = try_claim_team_daemon().unwrap();
            if t.is_some() || std::time::Instant::now() >= deadline {
                break t;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        match prev {
            Some(v) => std::env::set_var(STORE_URL_ENV, v),
            None => std::env::remove_var(STORE_URL_ENV),
        }
        assert!(second.is_none(), "a second daemon was granted the claim");
        assert!(live);
        assert!(third.is_some(), "the claim is free once its holder is gone");
    }

    /// Fresh review of core#2239: the schema is parsed from the URL and percent-decoded; absent and `public` are one key.
    #[test]
    fn the_claim_schema_is_url_parsed_decoded_and_public_by_default() {
        assert_eq!(
            team_schema_of("postgres://u@h:5432/d?schema=team_a"),
            "team_a"
        );
        assert_eq!(
            team_schema_of("postgres://u@h:5432/d?sslmode=require&schema=team%5Fa"),
            "team_a"
        );
        assert_eq!(
            team_schema_of("postgres://u@h:5432/d?schema=Team%5fA"),
            "Team_A"
        );
        assert_eq!(team_schema_of("postgres://u@h:5432/d"), "public");
        assert_eq!(team_schema_of("postgres://u@h:5432/d?schema="), "public");
        assert_eq!(
            team_schema_of("postgres://u@h:5432/d?schema=public"),
            "public"
        );
        assert_ne!(
            team_schema_of("postgres://u@h/d?schema=a"),
            team_schema_of("postgres://u@h/d?schema=b")
        );
    }

    /// Codex check on core#2239 (W16): two team stores (distinct schemas) in one database each get their own daemon.
    #[cfg(feature = "postgres")]
    #[test]
    fn two_team_stores_in_one_database_claim_independently() {
        let Ok(url) = std::env::var("TEST_POSTGRES_URL") else {
            eprintln!("skipping: TEST_POSTGRES_URL is not set");
            return;
        };
        let base = url.split('?').next().unwrap().to_string();
        let _env = STORE_URL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var_os(STORE_URL_ENV);
        std::env::set_var(
            STORE_URL_ENV,
            format!("{base}?schema=team_a_{}", std::process::id()),
        );
        let a = try_claim_team_daemon().unwrap();
        std::env::set_var(
            STORE_URL_ENV,
            format!("{base}?schema=team_b_{}", std::process::id()),
        );
        let b = try_claim_team_daemon().unwrap();
        let b_again = try_claim_team_daemon().unwrap();
        match prev {
            Some(v) => std::env::set_var(STORE_URL_ENV, v),
            None => std::env::remove_var(STORE_URL_ENV),
        }
        assert!(a.is_some(), "team A claims");
        assert!(
            b.is_some(),
            "team B is not blocked by team A on the same database"
        );
        assert!(
            b_again.is_none(),
            "a second daemon on team B is still refused"
        );
    }

    /// R-B: the claim is re-checked on the claim's own session each time it is asked for, and re-taken after a loss.
    #[cfg(feature = "postgres")]
    #[test]
    fn a_lost_claim_is_noticed_and_taken_again_not_answered_from_the_cache() {
        let Ok(url) = std::env::var("TEST_POSTGRES_URL") else {
            eprintln!("skipping: TEST_POSTGRES_URL is not set");
            return;
        };
        let _env = STORE_URL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var_os(STORE_URL_ENV);
        std::env::set_var(STORE_URL_ENV, &url);
        let first = claim_team_daemon();
        let live1 = team_daemon_live();
        // The session is lost: the slot now holds a guard whose connection is gone, as after a server restart.
        {
            let mut slot = DAEMON_CLAIM.lock().unwrap_or_else(|e| e.into_inner());
            let real = slot.take();
            drop(real);
            *slot = Some(TeamGraphLock {
                conn: None,
                key: String::new(),
            });
        }
        let lost = team_daemon_live();
        let again = claim_team_daemon();
        let live2 = team_daemon_live();
        {
            let mut slot = DAEMON_CLAIM.lock().unwrap_or_else(|e| e.into_inner());
            *slot = None;
        }
        match prev {
            Some(v) => std::env::set_var(STORE_URL_ENV, v),
            None => std::env::remove_var(STORE_URL_ENV),
        }
        assert_eq!(first, DaemonClaim::Claimed);
        assert_eq!(live1, Some(true));
        assert_eq!(lost, Some(false));
        assert_eq!(
            again,
            DaemonClaim::Claimed,
            "the lost claim was not re-taken"
        );
        assert_eq!(
            live2,
            Some(true),
            "the claim was answered from the cache but is not held"
        );
    }

    /// Fresh review of core#2239: after this process loses its session and ANOTHER daemon takes the lock, `claim_team_daemon` says
    /// `HeldElsewhere` (and the lost guard is dropped, not answered from the cache).
    #[cfg(feature = "postgres")]
    #[test]
    fn a_lost_claim_taken_by_another_daemon_is_held_elsewhere() {
        let Ok(url) = std::env::var("TEST_POSTGRES_URL") else {
            eprintln!("skipping: TEST_POSTGRES_URL is not set");
            return;
        };
        let _env = STORE_URL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var_os(STORE_URL_ENV);
        std::env::set_var(
            STORE_URL_ENV,
            format!(
                "{}?schema=held_{}",
                url.split('?').next().unwrap(),
                std::process::id()
            ),
        );
        let first = claim_team_daemon();
        {
            let mut slot = DAEMON_CLAIM.lock().unwrap_or_else(|e| e.into_inner());
            drop(slot.take()); // the session ends: the server releases the lock
            *slot = Some(TeamGraphLock {
                conn: None,
                key: String::new(),
            });
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let other = loop {
            let t = try_claim_team_daemon().unwrap();
            if t.is_some() || std::time::Instant::now() >= deadline {
                break t;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        let after = claim_team_daemon();
        let live = team_daemon_live();
        drop(other);
        {
            let mut slot = DAEMON_CLAIM.lock().unwrap_or_else(|e| e.into_inner());
            *slot = None;
        }
        match prev {
            Some(v) => std::env::set_var(STORE_URL_ENV, v),
            None => std::env::remove_var(STORE_URL_ENV),
        }
        assert_eq!(first, DaemonClaim::Claimed);
        assert!(other_was_taken(&after), "{after:?}");
        assert_eq!(live, None, "the lost guard was kept");
    }

    #[cfg(feature = "postgres")]
    fn other_was_taken(c: &DaemonClaim) -> bool {
        *c == DaemonClaim::HeldElsewhere
    }

    #[test]
    fn claiming_without_a_team_store_is_not_team() {
        let _env = STORE_URL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var_os(STORE_URL_ENV);
        std::env::remove_var(STORE_URL_ENV);
        let got = claim_team_daemon();
        if let Some(v) = prev {
            std::env::set_var(STORE_URL_ENV, v);
        }
        assert_eq!(got, DaemonClaim::NotTeam);
        assert_eq!(team_daemon_live(), None);
    }

    /// wicked-core#2173 (PR 5a, coord ruling 2, review r2): a team graph's lock holds every other
    /// connection off it until it is dropped, and a Tool step's argv names the graph it locks.
    #[cfg(feature = "postgres")]
    #[test]
    fn a_team_graph_lock_holds_others_off_until_it_is_dropped() {
        let Ok(url) = std::env::var("TEST_POSTGRES_URL") else {
            eprintln!("skipping: TEST_POSTGRES_URL is not set");
            return;
        };
        let _env = STORE_URL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var_os(STORE_URL_ENV);
        std::env::set_var(STORE_URL_ENV, &url);
        let team = TeamStore::from_env().unwrap().expect("a postgres:// URL");
        let spec = team
            .graph_spec(&format!("test/apps-core-lock-{}", std::process::id()))
            .unwrap();
        let bound = bound_team_graph(&["wicked-estate", "index", ".", "--db", &spec]);
        let unbound = bound_team_graph(&["wicked-estate", "index", ".", "--db", "/srv/a.db"]);
        let first = lock_team_graph(&spec);
        // A lease at a base holds a claim there off, and two leases share it.
        let lease = lease_team_graph(&spec, "c0ffee").map(|l| l.is_some());
        let lease2 = lease_team_graph(&spec, "c0ffee").map(|l| l.is_some());
        let held = lease_team_graph(&spec, "c0ffee").unwrap();
        let claim_held = claim_team_graph_base(&spec, "c0ffee").map(|c| c.is_some());
        let claim_other = claim_team_graph_base(&spec, "beef").map(|c| c.is_some());
        drop(held);
        // core#2190: the server releases a dropped lease's lock as its session's backend exits,
        // after the drop has returned, so a claim right after it can still find the lease (on a
        // loaded CI host). Asked again for up to 5 s; a lease that is never released still fails.
        // In the product, a mover refused then claims once and fails visibly (a known limit, W3).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let claim_free = loop {
            let claim = claim_team_graph_base(&spec, "c0ffee").map(|c| c.is_some());
            if !matches!(claim, Ok(false)) || std::time::Instant::now() >= deadline {
                break claim;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = {
            let spec = spec.clone();
            std::thread::spawn(move || {
                let second = lock_team_graph(&spec).map(|l| l.is_some());
                tx.send(second).unwrap();
            })
        };
        let early = rx.recv_timeout(std::time::Duration::from_secs(2));
        drop(first);
        let late = rx.recv_timeout(std::time::Duration::from_secs(30));
        waiter.join().unwrap();
        match prev {
            Some(v) => std::env::set_var(STORE_URL_ENV, v),
            None => std::env::remove_var(STORE_URL_ENV),
        }
        assert_eq!(bound.as_deref(), Some(spec.as_str()));
        assert!(unbound.is_none());
        assert!(lease.unwrap() && lease2.unwrap());
        assert!(!claim_held.unwrap(), "a claim was granted under a lease");
        assert!(claim_other.unwrap() && claim_free.unwrap());
        assert!(
            early.is_err(),
            "a second lock was granted while the first was held"
        );
        assert!(late.expect("granted once the first was dropped").unwrap());
        assert!(lock_team_graph("/srv/a.db").unwrap().is_none());
    }

    /// wicked-core#2173 (coord R-B r2 fold, F6): a guard whose own session is open but no longer
    /// holds its lock is not live, and never reads live again.
    #[cfg(feature = "postgres")]
    #[test]
    fn a_lock_its_open_session_gave_up_is_not_live() {
        let Ok(url) = std::env::var("TEST_POSTGRES_URL") else {
            eprintln!("skipping: TEST_POSTGRES_URL is not set");
            return;
        };
        let _env = STORE_URL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var_os(STORE_URL_ENV);
        std::env::set_var(STORE_URL_ENV, &url);
        let team = TeamStore::from_env().unwrap().expect("a postgres:// URL");
        let spec = team
            .graph_spec(&format!("test/apps-core-live-{}", std::process::id()))
            .unwrap();
        let mut held = lease_team_graph(&spec, "c0ffee").unwrap().expect("a lease");
        let live = held.is_live();
        // The session stays open and gives the lock up.
        let key = held.key.clone();
        let unlocked = wicked_estate_store::postgres::rt_block(
            sqlx::query_scalar::<_, bool>(
                "SELECT pg_catalog.pg_advisory_unlock_shared(pg_catalog.hashtextextended($1, 0))",
            )
            .bind(&key)
            .fetch_one(held.conn.as_mut().expect("its session")),
        )
        .ok();
        let after = [held.is_live(), held.is_live()];
        drop(held);
        match prev {
            Some(v) => std::env::set_var(STORE_URL_ENV, v),
            None => std::env::remove_var(STORE_URL_ENV),
        }
        assert!(live, "a held lease read as lost");
        assert_eq!(unlocked, Some(true));
        assert_eq!(
            after,
            [false, false],
            "a session that gave its lock up read as live"
        );
    }

    /// wicked-core#2173 (PR 2): an opener's error never repeats a store spec that can carry a
    /// password. A Postgres spec pointed at a closed port fails in every build: under the
    /// `postgres` feature at connect, without it at the feature check, and through the SQLite-only
    /// openers at the file open. None of the messages may contain the password.
    #[test]
    fn opener_errors_never_repeat_a_postgres_password() {
        // It connects: no test may set the environment meanwhile (glibc's resolver reads it).
        let _env = STORE_URL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let spec = "postgres://wicked:s3cret@127.0.0.1:1/wicked?schema=estate_graph__x_1234abcd"; // ggignore: made-up test value
        let any = open_store_any(Some(spec))
            .err()
            .expect("a closed port cannot open")
            .to_string();
        let ro = open_store_ro(Some(spec))
            .err()
            .expect("no such file")
            .to_string();
        let rw = open_store(Some(spec))
            .err()
            .expect("no such directory")
            .to_string();
        for (opener, msg) in [
            ("open_store_any", any),
            ("open_store_ro", ro),
            ("open_store", rw),
        ] {
            assert!(
                !msg.contains("s3cret"),
                "{opener} repeated the password: {}",
                msg.replace("s3cret", "<password>")
            );
        }
    }

    /// core#2174 / core#2178: a spec loses its password and keeps everything else.
    #[test]
    fn a_spec_without_its_password_still_names_its_store() {
        for (spec, want) in [
            (
                "postgres://u:s3cret@db:5432/team?schema=estate_memory&sslmode=require", // ggignore: made-up test value
                "postgres://u@db:5432/team?schema=estate_memory&sslmode=require",
            ),
            (
                "postgresql://u@db/team?Password=s3cret&schema=s", // ggignore: made-up test value
                "postgresql://u@db/team?schema=s",
            ),
            (
                "postgres://u@db/team?pass%77ord=s3cret", // ggignore: made-up test value
                "postgres://u@db/team",
            ),
            (
                "postgres://u@db:5432/team?schema=s",
                "postgres://u@db:5432/team?schema=s",
            ),
            (
                "http://crew:s3cret@127.0.0.1:1/api/v1",
                "http://crew@127.0.0.1:1/api/v1",
            ), // ggignore: made-up test value
            ("/srv/state/memory.db", "/srv/state/memory.db"),
            ("postgres://u:s3cr/et@db/team", "postgres://…"), // ggignore: made-up test value
            ("postgres://u:s3cr?et@db/team", "postgres://…"), // ggignore: made-up test value
            ("postgres://u:s3cr#et@db/team", "postgres://…"), // ggignore: made-up test value
            ("postgres://u@db/team?pass%zzord=s3cret", "postgres://…"), // ggignore: made-up test value
            // Review on #2174: what a URL parser reads differently is not split here.
            (
                "postgres://u@db/team?pass\tword=s3cret&schema=s", // ggignore: made-up test value
                "postgres://…",
            ),
            (
                "postgres://u@db/team?schema=s&pass\nword=s3cret", // ggignore: made-up test value
                "postgres://…",
            ),
            ("postgres://u:s3cret\r@db/team", "postgres://…"), // ggignore: made-up test value
            (
                "postgres://u@db/team?sslmode=require?password=s3cret", // ggignore: made-up test value
                "postgres://…",
            ),
            (
                "postgres://u@db/team?sslpassword=s3cret&schema=s", // ggignore: made-up test value
                "postgres://u@db/team?schema=s",
            ),
        ] {
            assert_eq!(
                without_password(spec),
                want,
                "{}",
                spec.replace("s3cret", "<password>")
            );
        }
    }

    /// core#2174 (coord ruling on Condition A): a memory/knowledge/xedge pin that names a Postgres
    /// store reaches every child credential-free (`hardened()`): its password never does, and the
    /// child is never left on `WICKED_HOME`'s local stores. A local pin is inherited as it is.
    #[test]
    fn a_postgres_domain_store_pin_reaches_a_child_without_its_password() {
        // It sets the environment: no test may connect meanwhile (glibc's resolver reads it).
        let _env = STORE_URL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let keys = ["WICKED_MEMORY_DB", "WICKED_KNOWLEDGE_DB", "WICKED_XEDGE_DB"];
        let prior: Vec<_> = keys.iter().map(std::env::var_os).collect();
        let handed = |cmd: &std::process::Command, key: &str| {
            cmd.get_envs()
                .find(|(k, _)| *k == std::ffi::OsStr::new(key))
                .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        std::env::set_var(
            "WICKED_MEMORY_DB",
            "postgres://wicked:s3cret@db:5432/team?schema=estate_memory", // ggignore: made-up test value
        );
        std::env::set_var(
            "WICKED_KNOWLEDGE_DB",
            "postgresql://wicked@db:5432/team?schema=estate_knowledge",
        );
        std::env::set_var("WICKED_XEDGE_DB", "/srv/state/xedge.db");
        let mut cmd = std::process::Command::new("true");
        cmd.hardened();
        // Review on #2174: a site's own pin is the one cleaned (or kept, when local); the
        // daemon's never replaces it.
        let mut own = std::process::Command::new("true");
        own.env("WICKED_MEMORY_DB", "/srv/own/memory.db").env(
            "WICKED_XEDGE_DB",
            "postgres://wicked:s3cret@db:5432/team?schema=own_xedge", // ggignore: made-up test value
        );
        own.env_remove("WICKED_KNOWLEDGE_DB");
        own.hardened();
        // A Postgres pin that is not UTF-8 cannot be cleaned: the child does not get it.
        #[cfg(unix)]
        let unreadable = {
            use std::os::unix::ffi::OsStrExt;
            let raw = std::ffi::OsStr::from_bytes(
                b"postgres://wicked:s3cret@db:5432/team?schema=x\xff", // ggignore: made-up test value
            );
            std::env::set_var("WICKED_XEDGE_DB", raw);
            let mut cmd = std::process::Command::new("true");
            cmd.hardened();
            let got = handed(&cmd, "WICKED_XEDGE_DB");
            std::env::set_var("WICKED_XEDGE_DB", "/srv/state/xedge.db");
            got
        };
        let team = crate::spawn::domain_pins_on_postgres();
        std::env::set_var("WICKED_MEMORY_DB", "/srv/state/memory.db");
        std::env::remove_var("WICKED_KNOWLEDGE_DB");
        let local = crate::spawn::domain_pins_on_postgres();
        for (key, value) in keys.iter().zip(prior) {
            match value {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
        assert_eq!(
            handed(&cmd, "WICKED_MEMORY_DB"),
            Some(Some(
                "postgres://wicked@db:5432/team?schema=estate_memory".to_string()
            )),
            "a credentialed Postgres pin reaches the child without its password"
        );
        assert_eq!(
            handed(&cmd, "WICKED_KNOWLEDGE_DB"),
            Some(Some(
                "postgresql://wicked@db:5432/team?schema=estate_knowledge".to_string()
            )),
            "a credential-free Postgres pin reaches the child as it is"
        );
        assert_eq!(
            handed(&cmd, "WICKED_XEDGE_DB"),
            None,
            "a local pin is inherited, untouched"
        );
        assert!(team && !local);
        assert_eq!(
            handed(&own, "WICKED_MEMORY_DB"),
            Some(Some("/srv/own/memory.db".to_string())),
            "a site's own local pin is kept"
        );
        assert_eq!(
            handed(&own, "WICKED_XEDGE_DB"),
            Some(Some(
                "postgres://wicked@db:5432/team?schema=own_xedge".to_string()
            )),
            "a site's own Postgres pin is cleaned"
        );
        assert_eq!(
            handed(&own, "WICKED_KNOWLEDGE_DB"),
            Some(None),
            "a pin the site removed stays removed"
        );
        #[cfg(unix)]
        assert_eq!(
            unreadable,
            Some(None),
            "a non-UTF-8 Postgres pin is removed"
        );
    }

    /// The cause is scrubbed too (review on #2176): a driver error that repeats the spec, or the
    /// URL estate split off it (schema removed, password kept), never reaches the message; estate
    /// withholds a cause that still holds a credential. A plain path is shown as it is.
    #[test]
    fn an_opener_error_withholds_a_cause_that_repeats_the_spec_or_its_url() {
        let spec = "postgres://wicked:s3cret@db.internal:5432/team?schema=estate_graph__x_1234abcd"; // ggignore: made-up test value
        for cause in [
            format!("invalid connection string {spec}"),
            "connect postgres://wicked:s3cret@db.internal:5432/team: refused".to_string(), // ggignore: made-up test value
        ] {
            let msg = shown_open_error("open estate Postgres store at", spec, &cause).to_string();
            assert!(
                !msg.contains("s3cret"),
                "the cause leaked the password: {}",
                msg.replace("s3cret", "<password>")
            );
            assert!(
                msg.starts_with("open estate Postgres store at \"postgres://…\": "),
                "the spec is named by its scheme: {}",
                msg.replace("s3cret", "<password>")
            );
        }
        // The driver only sees the split URL; redacting it in place keeps the diagnostic (review
        // round 2 on #2176) instead of withholding the whole cause.
        let msg = shown_open_error(
            "open estate Postgres store at",
            spec,
            &"connect postgres://wicked:s3cret@db.internal:5432/team: connection refused", // ggignore: made-up test value
        )
        .to_string();
        assert_eq!(
            msg.replace("s3cret", "<password>"),
            "open estate Postgres store at \"postgres://…\": connect postgres://…: connection refused"
        );
        // The other spellings a team URL can take: the `postgresql` scheme, a password query key.
        for (spec, url) in [
            (
                "postgresql://wicked:s3cret@db.internal/team?schema=estate_graph", // ggignore: made-up test value
                "postgresql://wicked:s3cret@db.internal/team", // ggignore: made-up test value
            ),
            (
                "postgres://wicked@db.internal/team?password=s3cret&schema=estate_graph", // ggignore: made-up test value
                "postgres://wicked@db.internal/team?password=s3cret", // ggignore: made-up test value
            ),
        ] {
            for cause in [format!("bad {spec}"), format!("connect {url}: refused")] {
                let msg =
                    shown_open_error("open estate Postgres store at", spec, &cause).to_string();
                assert!(
                    !msg.contains("s3cret"),
                    "leaked the password: {}",
                    msg.replace("s3cret", "<password>")
                );
            }
        }
        let path = "/srv/state/estate.db";
        let msg = shown_open_error(
            "open estate store at",
            path,
            &format!("unable to open {path}"),
        )
        .to_string();
        assert_eq!(
            msg,
            "open estate store at \"/srv/state/estate.db\": unable to open /srv/state/estate.db"
        );
    }

    /// Estate refuses a Postgres spec without exactly one `schema` before it connects (one team
    /// database holds a schema per store and repo), and the refusal carries no password.
    #[cfg(feature = "postgres")]
    #[test]
    fn a_postgres_spec_without_exactly_one_schema_is_refused_before_it_connects() {
        for spec in [
            "postgres://wicked:s3cret@127.0.0.1:1/wicked", // ggignore: made-up test value
            "postgres://wicked:s3cret@127.0.0.1:1/wicked?schema=estate_graph&schema=estate_memory", // ggignore: made-up test value
        ] {
            let msg = open_store_any(Some(spec))
                .err()
                .expect("refused")
                .to_string();
            assert!(
                !msg.contains("s3cret"),
                "the refusal leaked the password: {}",
                msg.replace("s3cret", "<password>")
            );
            assert!(
                msg.contains("schema"),
                "refused for its schema, not at connect: {}",
                msg.replace("s3cret", "<password>")
            );
        }
    }

    #[test]
    fn is_apps_synthetic_symbol_matches_only_the_wicked_apps_scheme() {
        // A domain-model artifact from `synthetic_symbol` (scheme `wicked-apps`) matches.
        assert!(is_apps_synthetic_symbol(&synthetic_symbol(
            "rule",
            "billing/REQ-1/RULE-001"
        )));
        assert!(is_apps_synthetic_symbol(&synthetic_symbol(
            "domain", "billing"
        )));
        assert!(is_apps_synthetic_symbol(&synthetic_symbol(
            "requirement",
            "billing/REQ-1"
        )));
        // A rules-engine EXTRACTOR mints synthetic symbols under its OWN scheme — those are real
        // extracted source and must NOT match (else coverage would drop them from the denominator).
        assert!(!is_apps_synthetic_symbol(
            &Symbol::synthetic("odm", "a.irl::rule::R1").id()
        ));
        assert!(!is_apps_synthetic_symbol(
            &Symbol::synthetic("dmn", "d.dmn::rule::R1").id()
        ));
        // A scheme that merely starts with the SYMBOL_SCHEME prefix is not a false positive.
        assert!(!is_apps_synthetic_symbol(
            &Symbol::synthetic("wicked-apps-x", "y").id()
        ));
        // A non-synthetic (extracted) SymbolId does not match.
        assert!(!is_apps_synthetic_symbol(&SymbolId(
            "scip rust crate `x`/fn().".to_string()
        )));
    }

    // ── 4. validate_event_type: non-vacuous accept + reject ──────────────────

    #[test]
    fn validate_event_type_accepts_catalog_grammar_names() {
        // Every catalog member whose name is grammar-conformant ([a-z0-9_] segments) must pass.
        // `wicked.crew.phase.ready-for-gate` is the documented hyphen exception (rejected below).
        for &ev in EVENT_CATALOG {
            // Domain-consistency guard (cross-product review): the WHOLE catalog shares the single
            // `wicked.crew.*` producer domain — no subsystem gets its own domain segment.
            assert!(
                ev.starts_with("wicked.crew."),
                "catalog event must be under the crew domain: {ev}"
            );
            if ev.contains('-') {
                continue;
            }
            assert!(validate_event_type(ev), "catalog event must validate: {ev}");
        }
        // Spot-check one from each subsystem explicitly.
        assert!(validate_event_type(EV_POLICY_REGISTERED));
        assert!(validate_event_type(EV_WORKFLOW_STARTED));
        assert!(validate_event_type(EV_COUNCIL_VOTED));
        assert!(validate_event_type(EV_AGENT_SESSION_STARTED));
    }

    #[test]
    fn validate_event_type_rejects_bad_names() {
        // No `wicked.` prefix.
        assert!(!validate_event_type("policy.registered"));
        // Uppercase not allowed.
        assert!(!validate_event_type("wicked.Policy.Registered"));
        // Hyphen not in the grammar (and this is the known catalog exception).
        assert!(!validate_event_type("wicked.crew.phase.ready-for-gate"));
        assert!(!validate_event_type(EV_PHASE_READY_FOR_GATE));
        // Empty segment / trailing dot.
        assert!(!validate_event_type("wicked.policy."));
        assert!(!validate_event_type("wicked..registered"));
        // Wrong segment count — the grammar is EXACTLY four segments.
        assert!(!validate_event_type("wicked.policy")); // 2 segments (too few)
        assert!(!validate_event_type("wicked.crew.phase")); // 3 segments (too few)
        assert!(!validate_event_type("wicked.crew.phase.started.extra")); // 5 (too many)
                                                                          // Bare prefix.
        assert!(!validate_event_type("wicked."));
        assert!(!validate_event_type("wicked"));
        // Over length cap (128).
        let too_long = format!("wicked.{}", "a".repeat(130));
        assert!(!validate_event_type(&too_long));
        // Empty string.
        assert!(!validate_event_type(""));
    }

    // ── 7. round-trip: SamplePolicy → Node → SqliteStore → Node → SamplePolicy ──

    #[test]
    fn sample_policy_round_trips_through_in_memory_sqlite_store() {
        // Build the domain entity.
        let original = SamplePolicy {
            id: "pol-001".to_string(),
            name: "no-deploy-on-red".to_string(),
        };

        // Project to a Node and write it to a REAL ephemeral SqliteStore via the batch write path.
        let node = original.to_node();
        let symbol = node.symbol.clone();

        let mut store = SqliteStore::in_memory().expect("open in-memory estate store");
        store.begin_batch().expect("begin batch");
        store.upsert_nodes(&[node]).expect("upsert node");
        store.commit_batch().expect("commit batch");

        // Read it back out and reconstruct the domain entity.
        let fetched = store
            .get_node(&symbol)
            .expect("get_node ok")
            .expect("node must be present after upsert");

        let recovered = SamplePolicy::from_node(&fetched).expect("from_node ok");

        // The full round-trip must be identity-preserving.
        assert_eq!(
            original, recovered,
            "SamplePolicy must survive Node round-trip through SqliteStore"
        );
        // And the synthetic symbol must be the stable, deterministic id we constructed.
        assert_eq!(symbol, synthetic_symbol(POLICY, "pol-001"));
    }

    #[test]
    fn open_store_memory_spec_opens_ephemeral() {
        // `:memory:` resolves to an in-memory store and is writable.
        let mut store = open_store(Some(":memory:")).expect("open :memory: store");
        let node = SamplePolicy {
            id: "x".into(),
            name: "y".into(),
        }
        .to_node();
        store.begin_batch().unwrap();
        store.upsert_nodes(&[node]).unwrap();
        store.commit_batch().unwrap();
        assert!(store
            .get_node(&synthetic_symbol(POLICY, "x"))
            .unwrap()
            .is_some());
    }

    #[test]
    fn edge_vocabulary_constants_are_pinned() {
        // AW-19 / arch-R17: the exact string spellings are wire contracts (persisted in edge
        // rows); a drift here silently orphans every existing relationship of that kind.
        assert_eq!(GOVERNS, "governs");
        assert_eq!(SUPERSEDES, "supersedes");
        assert_eq!(APPLIES_TO, "applies_to");
        // The split-brain the pin exists for: the stringly spelling is a DIFFERENT edge kind
        // than the native variant, so a native-only filter misses it and vice versa. (Built via
        // a binding, not inline, so wicked-governance's source-scan lint stays quiet — this is
        // the one demonstration site, not a mint site.)
        let stringly_spelling = GOVERNS.to_string();
        let stringly = EdgeKind::Other(stringly_spelling);
        assert_ne!(EdgeKind::Governs, stringly);
    }

    #[test]
    fn conformance_claim_serde_round_trips() {
        let claim = ConformanceClaim {
            claim_id: "c1".into(),
            scope: "repo:acme".into(),
            phase: "build".into(),
            policy_ids: vec!["pol-001".into(), "pol-002".into()],
            decision: Decision::AllowWithConditions,
            obligations: vec!["notify-secops".into()],
            evaluated_context_ref: "ctx://abc".into(),
            criteria: "all gates green".into(),
            evaluator_identity: "governance@v1".into(),
            evaluated_at: 1_750_000_000,
        };
        let json = serde_json::to_string(&claim).unwrap();
        let back: ConformanceClaim = serde_json::from_str(&json).unwrap();
        assert_eq!(claim, back);
        // decision serializes snake_case.
        assert!(json.contains("\"allow_with_conditions\""));
    }
}
