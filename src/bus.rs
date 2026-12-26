//! The Rust↔wicked-bus bridge (DES-EXEC-001 §2.5) — the seam that makes launch-as-event + lifecycle
//! events REAL across the language boundary. wicked-bus is a local-first SQLite event log (a Node
//! package) living in its OWN database file, separate from the estate store the actor owns. This
//! module gives core three capabilities against that log, all speaking the *same* SQLite schema the
//! JS bus reads/writes so a row written here is indistinguishable from one the JS `emit()` wrote:
//!
//!  1. [`BusDb::emit`] — publish a dot-separated `wicked.*` event (production events follow the
//!     `wicked.<event_domain>.<noun>.<verb>` 4-segment convention; the bus itself accepts any prefix,
//!     and filter matching uses glob-style `**` for depth; deterministic idempotency key, the
//!     bus's two-timer TTL) into the `events` table.
//!  2. [`BusDb::poll`] — read events by filter past an integer cursor floor (at-least-once, idempotent
//!     — the caller advances its own floor; a re-read is harmless because the launch it drives is
//!     idempotent by run id).
//!  3. [`spawn_run_requested_poller`] / [`connect`] — a DEDICATED thread that turns each
//!     `wicked.crew.run.requested {workflow, problem, args}` into a `Command::LaunchRun` posted to the
//!     actor, and (proof of the publish path) emits `wicked.crew.run.launched` back onto the bus.
//!
//! ## Why raw SQL and not `wicked_apps_core::emit_event_to`
//! `emit_event_to` writes an `EVENT` *node* onto the ESTATE graph store — a different database with a
//! different (graph-node) schema. The wicked-bus `events` table is a distinct relational log. §2.5's
//! "same events table" is the wicked-bus table, so the bridge writes it directly. The row shape is
//! taken from wicked-bus `lib/schema.sql` + migration 3 (the added causality/registry columns are all
//! nullable, so writing the base NOT NULL columns is sufficient and forward-compatible).
//!
//! ## Actor-safety (the load-bearing invariant)
//! The poll loop NEVER runs on the single-writer actor thread. The launch bridge runs on its own
//! `std::thread` and polls through the process-wide shared bus handle ([`BusDb::shared`] — see the
//! connection rule below; the bus is a different file from the estate store, so there is no
//! writer-lock contention with the actor). It is actor-safe because it runs off the actor thread and
//! reaches the actor ONLY by sending
//! `Command::LaunchRun` over a `Sender<Command>` clone. That is exactly the `self_tx` write-back
//! pattern the unit workers already use: a blocking SQLite poll on the bus db can never stall the
//! actor, and the launch itself is applied serially on the actor like any other command.
//!
//! ## One connection per bus file per process (DES-TEAMING-002 T0)
//! Production code never opens a private connection: it takes [`BusDb::shared`], a process-wide
//! handle (one `rusqlite` connection per bus file, behind a mutex) that is opened once and NEVER
//! closed for the life of the process. Why: crew hands the engine the SAME bus file its own
//! better-sqlite3 seams hold open in the same process. SQLite's POSIX advisory locks belong to the
//! process, and closing ANY descriptor for the file drops all of them; one SQLite library defers
//! such a close while its own siblings hold locks, a second library does not know about them. A
//! connection this library opened and later closed would therefore release the locks crew's seams
//! hold, and the next external emitter's close could checkpoint and unlink `-wal`/`-shm` under them
//! (F-E2E-021). A handle that never closes cannot do that. Clones of a [`BusDb`] share the one
//! connection; dropping a clone closes nothing. [`BusDb::open`] (a private connection) is kept for
//! tests that play an external writer; `tests/bus_handoff.rs` fails the build if production code
//! calls it.
//!
//! ## Cross-platform
//! `rusqlite` is built with the `bundled` feature (SQLite compiled from source — no system libsqlite
//! dependency), timestamps are plain `SystemTime` epoch-millis, and paths are caller-supplied — no
//! unix-only APIs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use rusqlite::{Connection, ErrorCode, OptionalExtension};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use wicked_council::AgenticCli;

use crate::assurance::{HostQeAcceptance, QeOverride, QeOverrideRefused};
use crate::command::Command;
use crate::scope::EntityMode;
use crate::{HumanConfirm, LaunchSpec};

/// wicked-bus config default: an event is pollable for 72h (`config.ttl_hours`).
pub const DEFAULT_TTL_HOURS: i64 = 72;
/// wicked-bus config default: an idempotency key is claimed for 24h (`config.dedup_ttl_hours`). Since
/// wicked-bus 2.4.0 this is only the dedup WINDOW (whether a reused key is a duplicate); it no
/// longer deletes the row, which lives until its `expires_at`.
pub const DEFAULT_DEDUP_TTL_HOURS: i64 = 24;
/// wicked-bus config default: the largest payload `emit()` accepts (`config.max_payload_bytes`).
pub const DEFAULT_MAX_PAYLOAD_BYTES: usize = 1_048_576;
/// The most rows one [`BusDb::read_after`] returns; a caller pages with [`BusPage::next`].
pub const READ_LIMIT_MAX: usize = 1000;
const MS_PER_HOUR: i64 = 3_600_000;

/// The base `events` table DDL — byte-for-byte the NOT NULL/UNIQUE shape from wicked-bus
/// `lib/schema.sql` (schema versions 1+2). `CREATE ... IF NOT EXISTS`, so it is a no-op when the JS
/// bus already created the file, and JS `openDb()` is equally a no-op (plus its migration 3, which
/// only *adds nullable columns*) when Rust created it first. The seeded `schema_migrations` rows keep
/// the JS `checkSchemaVersion` happy and let JS `migrate()` layer its v3 columns on top.
const EVENTS_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS events (
    event_id          INTEGER PRIMARY KEY AUTOINCREMENT,
    event_type        TEXT    NOT NULL CHECK(length(event_type) <= 128),
    domain            TEXT    NOT NULL CHECK(length(domain) <= 64),
    subdomain         TEXT    NOT NULL DEFAULT '' CHECK(length(subdomain) <= 64),
    payload           TEXT    NOT NULL,
    schema_version    TEXT    NOT NULL DEFAULT '1.0.0',
    idempotency_key   TEXT    NOT NULL UNIQUE,
    emitted_at        INTEGER NOT NULL,
    expires_at        INTEGER NOT NULL,
    dedup_expires_at  INTEGER NOT NULL,
    metadata          TEXT
);
CREATE INDEX IF NOT EXISTS idx_events_event_type ON events(event_type);
CREATE INDEX IF NOT EXISTS idx_events_domain     ON events(domain);
CREATE INDEX IF NOT EXISTS idx_events_expires_at ON events(expires_at);
CREATE TABLE IF NOT EXISTS schema_migrations (
    version     INTEGER PRIMARY KEY,
    applied_at  INTEGER NOT NULL,
    description TEXT
);
INSERT OR IGNORE INTO schema_migrations(version, applied_at, description)
VALUES (1, (strftime('%s','now') * 1000), 'initial schema');
INSERT OR IGNORE INTO schema_migrations(version, applied_at, description)
VALUES (2, (strftime('%s','now') * 1000), 'add dead_letters and delivery_attempts tables');
"#;

/// DURABLE per-consumer cursor table for wicked-core's OWN exec-mediation consumers (the `cli-runner`
/// and the `task.completed` poller). This is the fix for the LOST-ON-CRASH seam finding: without a
/// persisted cursor, a consumer re-snapshots to the CURRENT bus tail on every start, so a
/// `task.dispatched`-but-not-`completed` across a crash/restart is skipped forever and the run wedges.
///
/// ## Why NOT the JS bus's `cursors` table
/// wicked-bus already owns a `cursors` table with a COMPLETELY different schema (`cursor_id` PK,
/// `subscription_id` FK → `subscriptions`, `created_at NOT NULL`, plus migration-3 push-state columns).
/// Reusing that name would COLLIDE: our `CREATE TABLE IF NOT EXISTS cursors(...)` would no-op against
/// the JS table (or vice-versa), and one side's reads/writes would hit missing columns. So we use a
/// DISTINCT, namespaced table the JS bus never touches. The JS `openDb()` only `CREATE ... IF NOT
/// EXISTS`-es its OWN tables and never validates the table set (it errors only when `schema_migrations`
/// MAX(version) exceeds its target), so an extra unknown table is silently ignored — interop-safe in
/// BOTH directions. We deliberately do NOT bump `schema_migrations` (that WOULD break JS via WB-005).
const CURSORS_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS core_exec_cursors (
    consumer_name  TEXT    PRIMARY KEY,
    last_event_id  INTEGER NOT NULL
);
"#;

/// Stable-owner registry for wicked-core's bus consumer name generation (DES-002 startup
/// reclamation). Maps an arbitrary `key` (e.g. `"cli-runner-owner"`) to the CURRENT canonical
/// consumer name so a new daemon can find the predecessor's cursor name and migrate its position.
///
/// ## Distinct from `core_exec_cursors`
/// `core_exec_cursors` stores per-consumer CURSOR POSITIONS (integer event ids); `core_exec_meta`
/// stores per-key STRING METADATA (the current owner name). Never touch `schema_migrations`
/// (would break JS WB-005). The JS bus silently ignores unknown tables.
const CURSOR_OWNERS_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS core_exec_meta (
    key    TEXT PRIMARY KEY,
    value  TEXT NOT NULL
);
"#;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// An event ready to publish onto the bus. The `event_type` string is a dot-separated `wicked.*`
/// identifier; by convention production events follow `wicked.<event_domain>.<noun>.<verb>`
/// (e.g. `wicked.crew.run.requested`), but the bus accepts any depth and filter matching uses
/// glob-style `**` — see `matches_filter` for the exact rules.
///
/// Note on naming: the `domain` field here is the **publisher identity** (e.g. `wicked-core`),
/// not the `<event_domain>` segment of the event-type string — those two happen to share the
/// word "domain" but carry different information. The `subdomain` field is the functional area
/// within the publisher (e.g. `core.run`).
///
/// A `None` idempotency_key means "always a new row" (a fresh UUID is minted); pass `Some(..)`
/// for a deterministic, dedup-able event (the bus enforces UNIQUE on the key).
#[derive(Debug, Clone)]
pub struct BusEmit {
    pub event_type: String,
    pub domain: String,
    pub subdomain: String,
    pub payload: serde_json::Value,
    pub idempotency_key: Option<String>,
    /// Per-event TTL override in hours (defaults to [`DEFAULT_TTL_HOURS`]).
    pub ttl_hours: Option<i64>,
    /// The emitting process's identity (wicked-bus migration 3's `producer_id` column); `None` =
    /// NULL, as wicked-bus writes it when no producer is named.
    pub producer_id: Option<String>,
}

impl BusEmit {
    /// Construct an event with the default 72h TTL and no fixed idempotency key.
    pub fn new(
        event_type: impl Into<String>,
        domain: impl Into<String>,
        subdomain: impl Into<String>,
        payload: serde_json::Value,
    ) -> Self {
        Self {
            event_type: event_type.into(),
            domain: domain.into(),
            subdomain: subdomain.into(),
            payload,
            idempotency_key: None,
            ttl_hours: None,
            producer_id: None,
        }
    }

    /// Pin a deterministic idempotency key so re-emitting the same logical event is a no-op dedup.
    pub fn with_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }
}

/// One row read back from the bus `events` table.
#[derive(Debug, Clone)]
pub struct BusEvent {
    pub event_id: i64,
    pub event_type: String,
    pub domain: String,
    pub subdomain: String,
    pub payload: serde_json::Value,
}

/// The subset of the wicked-bus `config.json` the bridge cares about: the two TTL timers JS `emit()`
/// reads (`config.ttl_hours` / `config.dedup_ttl_hours`). Every other key is ignored so operator/CLI
/// additions to the file never break parsing (forward-compatible, mirroring JS `loadConfig`).
#[derive(Debug, Deserialize)]
struct BusConfig {
    ttl_hours: Option<i64>,
    dedup_ttl_hours: Option<i64>,
    max_payload_bytes: Option<usize>,
}

/// The operator's wicked-bus `config.json` values this bridge honours (see [`load_bus_config`]).
#[derive(Debug, Clone, Copy)]
struct BusLimits {
    ttl_hours: i64,
    dedup_ttl_hours: i64,
    max_payload_bytes: usize,
}

/// Resolve the wicked-bus data dir the way JS `paths.js`/`config.js` do — for the sole purpose of
/// locating `config.json`. `WICKED_BUS_DATA_DIR` wins if set (matches `resolveDataDir()`); otherwise
/// the directory CONTAINING the bus db (the default layout is `<dataDir>/bus.db`, so the db's parent
/// IS the data dir). `None` when neither yields a directory (a bare-filename db path) → caller uses
/// the built-in defaults, exactly as JS falls back when the file is absent.
fn resolve_config_dir(db_path: &str) -> Option<std::path::PathBuf> {
    if let Some(dir) = std::env::var_os("WICKED_BUS_DATA_DIR") {
        if !dir.is_empty() {
            return Some(std::path::PathBuf::from(dir));
        }
    }
    std::path::Path::new(db_path)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
}

/// Load `ttl_hours`, `dedup_ttl_hours` and `max_payload_bytes` from `<dataDir>/config.json`,
/// matching JS `loadConfig()`: a missing file or malformed JSON silently yields the defaults
/// (72/24/1 MiB), and an absent key falls back to its own default. This is what makes the Rust
/// two-timer TTL agree with JS under a NON-default operator config: Rust rows carry the same
/// `expires_at` (the lifetime the wicked-bus >= 2.4.0 sweep keys on — and it never sweeps an
/// expired row an active cursor has not acked, under the default `unacked_policy: "retain"`) and the
/// same `dedup_expires_at` (the dedup window JS `emit()` reads) as JS-written rows.
fn load_bus_config(db_path: &str) -> BusLimits {
    let cfg = resolve_config_dir(db_path)
        .map(|dir| dir.join("config.json"))
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|raw| serde_json::from_str::<BusConfig>(&raw).ok());
    BusLimits {
        ttl_hours: cfg
            .as_ref()
            .and_then(|c| c.ttl_hours)
            .unwrap_or(DEFAULT_TTL_HOURS),
        dedup_ttl_hours: cfg
            .as_ref()
            .and_then(|c| c.dedup_ttl_hours)
            .unwrap_or(DEFAULT_DEDUP_TTL_HOURS),
        max_payload_bytes: cfg
            .as_ref()
            .and_then(|c| c.max_payload_bytes)
            .unwrap_or(DEFAULT_MAX_PAYLOAD_BYTES),
    }
}

/// A handle to a wicked-bus SQLite event log. Wraps a `rusqlite::Connection` so callers never name
/// `rusqlite` directly. The connection sits behind a mutex (each call locks it for its own
/// statements), so a handle is `Send + Sync` and clones share ONE connection. Production code takes
/// [`BusDb::shared`] — see the module doc's connection rule.
#[derive(Clone)]
pub struct BusDb {
    conn: Arc<Mutex<Connection>>,
    /// The path this handle was opened at — so a consumer holding the handle can name its bus
    /// (e.g. exec mediation's judge publishes over the SAME bus it consumes, with no env lookup).
    path: Arc<str>,
    /// Default event TTL in hours (`config.ttl_hours`), loaded from the wicked-bus `config.json` at
    /// open time (falls back to [`DEFAULT_TTL_HOURS`]). Threaded into [`emit`] so `expires_at` matches
    /// what JS `emit()` computes under the SAME operator config.
    default_ttl_hours: i64,
    /// Dedup-row TTL in hours (`config.dedup_ttl_hours`), same provenance as `default_ttl_hours`
    /// (falls back to [`DEFAULT_DEDUP_TTL_HOURS`]). Drives `dedup_expires_at`, the dedup window JS
    /// `emit()` reads to decide whether a reused key is a duplicate — so it must agree with JS. (Since
    /// wicked-bus 2.4.0 no sweep deletes on it; the row lives until `expires_at`.)
    dedup_ttl_hours: i64,
    /// The largest payload a wire emit ([`BusDb::emit_wire`]) accepts (`config.max_payload_bytes`),
    /// same provenance.
    max_payload_bytes: usize,
}

impl BusDb {
    /// Open (creating if absent) the bus db at `path`, apply the bus's PRAGMAs, and ensure the base
    /// `events` schema exists. Safe against a JS-created db (idempotent DDL) and safe for JS to open
    /// afterwards (JS layers its migration-3 nullable columns on top). Also loads the operator's
    /// `ttl_hours`/`dedup_ttl_hours` from `config.json` so emitted rows carry the SAME two-timer TTL a
    /// JS `emit()` would under that config.
    ///
    /// A PRIVATE connection, closed when the last clone drops: for tests that play an external
    /// writer. Production code takes [`BusDb::shared`].
    pub fn open(path: &str) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("open bus db at {path}"))?;
        let limits = init_bus_connection(&conn, path)?;
        Ok(Self::with_connection(conn, path, limits))
    }

    /// The process-wide handle to the bus db at `path`: opened on first use, then the SAME
    /// connection for every caller in this process, and never closed (the registry holds it for the
    /// life of the process). A failed open is not cached, so a later call retries; a connection
    /// that opened but could not be initialized is leaked rather than closed, because closing it
    /// would be exactly the open-and-close this handle exists to prevent. Opens run on the calling
    /// thread: callers keep them off the actor thread (`actor::run` opens only from bus threads).
    ///
    /// (core#887) Opens of one path take turns on that path's own lock; the process-wide registry
    /// is locked only to look up and to record. An open of a locked bus file can sit in SQLite's
    /// busy handler for [`BUSY_TIMEOUT_MS`], and under one registry lock every other bus file in
    /// the process waited behind it (a second engine's launch bridge missed its arming deadline).
    pub fn shared(path: &str) -> Result<Self> {
        let key = shared_key(path);
        let opening = shared_open_lock(&key);
        let _opening = opening
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = shared_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
        {
            // A bus file deleted and recreated under the same path is a DIFFERENT database: reuse
            // the handle only while the path still names the file it opened (same identity). On a
            // mismatch the old connection stays open (never closed) and a fresh one is registered.
            if entry.identity.is_some() && file_identity(&key) == entry.identity {
                return Ok(entry.db.clone());
            }
        }
        #[cfg(test)]
        tests::open_checkpoint(&key);
        let conn = Connection::open(path).with_context(|| format!("open bus db at {path}"))?;
        let limits = match init_bus_connection(&conn, path) {
            Ok(limits) => limits,
            Err(e) => {
                std::mem::forget(conn);
                return Err(e);
            }
        };
        let db = Self::with_connection(conn, path, limits);
        let opener = std::thread::current().name().unwrap_or("").to_string();
        let identity = file_identity(&key);
        let mut registry = shared_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let opens = match registry.get(&key) {
            Some(replaced) => {
                // Never close the replaced connection either: leak one strong reference to it.
                std::mem::forget(replaced.db.clone());
                replaced.opens + 1
            }
            None => 1,
        };
        registry.insert(
            key,
            SharedEntry {
                db: db.clone(),
                opens,
                opener,
                identity,
            },
        );
        SHARED_OPENS_TOTAL.fetch_add(1, Ordering::SeqCst);
        Ok(db)
    }

    fn with_connection(conn: Connection, path: &str, limits: BusLimits) -> Self {
        Self {
            conn: Arc::new(Mutex::new(conn)),
            path: Arc::from(path),
            default_ttl_hours: limits.ttl_hours,
            dedup_ttl_hours: limits.dedup_ttl_hours,
            max_payload_bytes: limits.max_payload_bytes,
        }
    }

    /// Lock the connection, waiting at most `max_wait` for another thread's statement to finish.
    /// `None` when the wait runs out. For the actor's bounded publish (it must never block on the
    /// bus); everything else locks unbounded through the methods below.
    fn try_lock_for(&self, max_wait: Duration) -> Option<MutexGuard<'_, Connection>> {
        let deadline = std::time::Instant::now() + max_wait;
        loop {
            match self.conn.try_lock() {
                Ok(g) => return Some(g),
                Err(std::sync::TryLockError::Poisoned(p)) => return Some(p.into_inner()),
                Err(std::sync::TryLockError::WouldBlock) => {
                    if std::time::Instant::now() >= deadline {
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        }
    }

    /// The path this handle was opened at.
    pub fn path(&self) -> &str {
        &self.path
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Publish with a BOUNDED cost: wait at most `max_wait` for the shared connection and at most
    /// `max_wait` on SQLite's busy handler, then give up. `Ok(None)` = the connection was busy in
    /// this process. For the exec seam's actor-thread publish (finding #8): a stall there stalls
    /// every actor command, so a busy bus must surface fast and the caller falls back in-process.
    pub fn emit_bounded(&self, event: &BusEmit, max_wait: Duration) -> Result<Option<i64>> {
        let Some(conn) = self.try_lock_for(max_wait) else {
            return Ok(None);
        };
        conn.busy_timeout(max_wait)?;
        let res = self.emit_on(&conn, event);
        conn.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS))?;
        res.map(Some)
    }
}

/// The busy timeout every bus connection runs with (wicked-bus lib/db.js uses the same).
const BUSY_TIMEOUT_MS: u64 = 5000;

struct SharedEntry {
    db: BusDb,
    /// How many connections this process opened for the path (1 unless the file was replaced).
    opens: usize,
    /// The name of the thread that opened the current connection ("" when unnamed).
    opener: String,
    /// The identity of the file the current connection opened ([`file_identity`]), taken right
    /// after the open; `None` if it could not be read (the next lookup then reopens).
    identity: Option<FileIdentity>,
}

/// Which file a path names, as the OS identifies it.
///
/// - Unix: `(st_dev, st_ino)`. While our connection holds the old file open its inode cannot be
///   reused, so a file deleted and recreated under the same path always has a different identity.
/// - Windows: the file's creation time (`MetadataExt::creation_time`, stable std; the volume serial
///   and file index are not stable std). The case this guards barely exists there: SQLite opens the file without
///   `FILE_SHARE_DELETE`, so the OS refuses to delete a bus file our handle holds open. Creation
///   time is a best-effort second line (NTFS "tunneling" can carry it over to a file recreated
///   under the same name within seconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity(u64, u64);

fn file_identity(path: &Path) -> Option<FileIdentity> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(FileIdentity(meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        Some(FileIdentity(meta.creation_time(), 0))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = meta;
        None
    }
}

static SHARED_OPENS_TOTAL: AtomicUsize = AtomicUsize::new(0);

fn shared_registry() -> &'static Mutex<HashMap<PathBuf, SharedEntry>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, SharedEntry>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The lock that serializes opens of ONE bus file (core#887): held across `Connection::open` and
/// the PRAGMAs, so a path still gets exactly one connection, while other paths open freely. One
/// entry per bus path this process ever opened, never removed (a handful per process).
fn shared_open_lock(key: &Path) -> Arc<Mutex<()>> {
    static OPENING: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    OPENING
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(key.to_path_buf())
        .or_default()
        .clone()
}

/// The registry key: the path with its PARENT canonicalized (the file itself may not exist yet), so
/// two spellings of one bus file share one connection.
fn shared_key(path: &str) -> PathBuf {
    let p = Path::new(path);
    match (p.parent(), p.file_name()) {
        (Some(parent), Some(name)) => {
            let parent = if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            };
            std::fs::canonicalize(parent)
                .map(|dir| dir.join(name))
                .unwrap_or_else(|_| p.to_path_buf())
        }
        _ => p.to_path_buf(),
    }
}

/// What the process-wide registry knows about the bus file at `path`: `(connections opened, name of
/// the thread that opened the current one)`, or `None` if this process never opened it. Test and
/// diagnostic surface for the connection rule.
#[doc(hidden)]
pub fn shared_bus_stats(path: &str) -> Option<(usize, String)> {
    let registry = shared_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    registry
        .get(&shared_key(path))
        .map(|e| (e.opens, e.opener.clone()))
}

/// Apply the bus PRAGMAs and ensure the schema on a fresh connection; returns the operator's config.
fn init_bus_connection(conn: &Connection, path: &str) -> Result<BusLimits> {
    {
        // Match wicked-bus lib/db.js PRAGMAs. WAL + a busy timeout so a concurrent JS writer/sweeper
        // never trips us with SQLITE_BUSY.
        conn.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(EVENTS_DDL)
            .context("ensure wicked-bus events schema")?;
        // wicked-core's OWN durable-cursor table (namespaced, JS-bus-ignored — see CURSORS_DDL).
        conn.execute_batch(CURSORS_DDL)
            .context("ensure core_exec_cursors table")?;
        // Stable-owner registry (DES-002 startup reclamation — see CURSOR_OWNERS_DDL).
        conn.execute_batch(CURSOR_OWNERS_DDL)
            .context("ensure core_exec_meta table")?;
        // wicked-bus migration 3's seven `events` columns (every emit writes `producer_id`), each
        // added only if missing and in that migration's order, so an engine-created file has the
        // column ORDER of a wicked-bus-created one: wicked-bus's archive sweep copies rows by
        // position (`INSERT INTO events_archive SELECT * FROM events`). A JS `migrate()` that runs
        // later finds them present and skips them; `schema_migrations` is left alone (see
        // CURSORS_DDL).
        let existing: Vec<String> = conn
            .prepare("SELECT name FROM pragma_table_info('events')")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        for (column, decl) in MIGRATION_3_EVENTS_COLUMNS {
            if !existing.iter().any(|c| c == column) {
                add_events_column(conn, column, decl)?;
            }
        }
    }
    Ok(load_bus_config(path))
}

/// wicked-bus migration 3's `events` columns, in its order (`lib/migrate.js` `applyMigration3`).
const MIGRATION_3_EVENTS_COLUMNS: [(&str, &str); 7] = [
    ("parent_event_id", "INTEGER"),
    ("session_id", "TEXT"),
    ("correlation_id", "TEXT"),
    ("producer_id", "TEXT"),
    ("origin_node_id", "TEXT"),
    ("registry_schema_version", "INTEGER"),
    ("payload_cas_sha", "TEXT"),
];

/// Add `column` to `events`. "duplicate column name" is success: a JS migrator added it between
/// our existence check and this ALTER (wicked-bus's `addColumnIfMissing` race).
fn add_events_column(conn: &Connection, column: &str, decl: &str) -> Result<()> {
    match conn.execute_batch(&format!("ALTER TABLE events ADD COLUMN {column} {decl}")) {
        Ok(()) => Ok(()),
        Err(rusqlite::Error::SqliteFailure(_, Some(msg)))
            if msg.starts_with("duplicate column name") =>
        {
            Ok(())
        }
        Err(e) => Err(e).with_context(|| format!("add events.{column}")),
    }
}

impl BusDb {
    /// Publish `event`. Computes the bus's two-timer TTL (`expires_at = emitted_at + ttl`, 72h by
    /// default; `dedup_expires_at = emitted_at + dedup_ttl`, 24h) exactly as JS `emit()` does. Since
    /// wicked-bus 2.4.0 the sweep keys on `expires_at` alone (the full lifetime) and, under the
    /// default `unacked_policy: "retain"`, never sweeps an expired row an active cursor still owes;
    /// `dedup_expires_at` only bounds the dedup window. Returns the new `event_id`. IDEMPOTENT: a
    /// duplicate idempotency key is not an error — the existing row's id is returned (the JS bus
    /// raises WB-002 for a hard dup; here a re-emit of a *deterministic* event is the normal
    /// at-least-once case, so we resolve to the existing row instead). Unlike JS 2.4.0 `emit()`, a
    /// key whose dedup window has passed is NOT released here: the re-emit still resolves to the
    /// holder row while it lives.
    pub fn emit(&self, event: &BusEmit) -> Result<i64> {
        let conn = self.lock();
        self.emit_on(&conn, event)
    }

    fn emit_on(&self, conn: &Connection, event: &BusEmit) -> Result<i64> {
        let idempotency_key = event.idempotency_key.clone().unwrap_or_else(fresh_key);
        let emitted_at = now_ms();
        // Per-event TTL override wins, else the operator config's `ttl_hours` (mirrors JS `emit`:
        // `event.ttl_hours != null ? event.ttl_hours : config.ttl_hours`).
        let ttl_hours = event.ttl_hours.unwrap_or(self.default_ttl_hours);
        let expires_at = emitted_at + ttl_hours * MS_PER_HOUR;
        let dedup_expires_at = emitted_at + self.dedup_ttl_hours * MS_PER_HOUR;
        let payload_str = serde_json::to_string(&event.payload)?;

        let res = conn.execute(
            "INSERT INTO events (event_type, domain, subdomain, payload, schema_version, \
             idempotency_key, emitted_at, expires_at, dedup_expires_at, producer_id) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            rusqlite::params![
                event.event_type,
                event.domain,
                event.subdomain,
                payload_str,
                "1.0.0",
                idempotency_key,
                emitted_at,
                expires_at,
                dedup_expires_at,
                event.producer_id,
            ],
        );
        match res {
            Ok(_) => Ok(conn.last_insert_rowid()),
            // A UNIQUE(idempotency_key) collision → the event is already on the bus. Resolve its id
            // (at-least-once idempotency, not a failure). Narrowed to the UNIQUE extended code: a
            // CHECK(length)/NOT NULL breach is ALSO a `ConstraintViolation`, but it is NOT a dedup —
            // the by-key SELECT would then find no row and we'd surface a confusing
            // `QueryReturnedNoRows` instead of the real constraint error. So we (a) only treat the
            // UNIQUE code as dedup, and (b) if the by-key SELECT unexpectedly finds nothing, propagate
            // the ORIGINAL constraint error rather than a no-rows error.
            Err(rusqlite::Error::SqliteFailure(e, msg))
                if e.code == ErrorCode::ConstraintViolation
                    && e.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE =>
            {
                let existing: Option<i64> = conn
                    .query_row(
                        "SELECT event_id FROM events WHERE idempotency_key = ?1",
                        [&idempotency_key],
                        |r| r.get(0),
                    )
                    .optional()?;
                match existing {
                    Some(id) => Ok(id),
                    None => Err(rusqlite::Error::SqliteFailure(e, msg).into()),
                }
            }
            Err(e) => Err(e.into()),
        }
    }

    /// The current tail — `MAX(event_id)` (0 on an empty log). Used to snapshot a poller's cursor floor
    /// SYNCHRONOUSLY before spawning it, so it starts at "latest" (never replays history) yet cannot miss
    /// an event emitted right after the snapshot. See [`spawn_run_requested_poller`]'s doc for why this
    /// must be read on the caller's thread, not lazily inside the poller.
    pub fn tail_event_id(&self) -> Result<i64> {
        Ok(self
            .lock()
            .query_row("SELECT COALESCE(MAX(event_id), 0) FROM events", [], |r| {
                r.get(0)
            })?)
    }

    /// Override the connection's SQLite busy timeout. Used by the exec-mediation PUBLISHER (finding #8):
    /// the actor's `task.dispatched` INSERT runs on the single-writer thread, so a 5s busy-wait behind a
    /// concurrent JS writer/sweeper would stall EVERY other actor command for up to 5s. A short timeout
    /// makes `SQLITE_BUSY` surface fast → `try_publish_dispatched` returns `false` → the in-process
    /// fallback runs the unit instead of the actor blocking. (Consumers keep the default 5s — they poll
    /// off-actor, so a busy-wait there costs nothing on the critical path.)
    pub fn set_busy_timeout(&self, timeout: Duration) -> Result<()> {
        self.lock().busy_timeout(timeout)?;
        Ok(())
    }

    /// Load a DURABLE per-consumer cursor from `core_exec_cursors`. `Ok(None)` ⇒ this consumer has never
    /// persisted a cursor (a true first run) — the caller then starts at [`tail_event_id`] (no replay).
    /// A persisted value ⇒ resume STRICTLY after it, so a `task.dispatched`-but-unhandled event that
    /// existed before a crash/restart is re-polled and run (the LOST-ON-CRASH fix) rather than skipped.
    pub fn load_cursor(&self, consumer: &str) -> Result<Option<i64>> {
        load_cursor_on(&self.lock(), consumer)
    }

    /// Persist a consumer's cursor (upsert). Called ONLY AFTER an event has been handled+acked (the
    /// completed event published, or the `ApplyStepResult` enqueued) so the durable floor never advances
    /// past unfinished work — at-least-once across restarts.
    pub fn save_cursor(&self, consumer: &str, last_event_id: i64) -> Result<()> {
        self.lock().execute(
            "INSERT INTO core_exec_cursors(consumer_name, last_event_id) VALUES (?1, ?2) \
             ON CONFLICT(consumer_name) DO UPDATE SET last_event_id = excluded.last_event_id",
            rusqlite::params![consumer, last_event_id],
        )?;
        Ok(())
    }

    /// Remove a consumer's cursor row from `core_exec_cursors`. Used by startup cursor reclamation
    /// (DES-002) to delete the predecessor's cursor row AFTER migrating its position to the new name.
    /// A missing row is a no-op (idempotent delete).
    pub fn delete_cursor(&self, name: &str) -> Result<()> {
        self.lock().execute(
            "DELETE FROM core_exec_cursors WHERE consumer_name = ?1",
            rusqlite::params![name],
        )?;
        Ok(())
    }

    /// Read the current stable-owner value for `key` from `core_exec_meta`.
    /// Returns `Ok(None)` when no row exists (first boot), `Ok(Some(value))` when one does,
    /// or `Err(...)` on a SQLite error. The `Err` path is intentional — callers must fail
    /// closed rather than silently minting a new owner and racing with the old one.
    pub fn get_stable(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .lock()
            .query_row(
                "SELECT value FROM core_exec_meta WHERE key = ?1",
                rusqlite::params![key],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Upsert the stable-owner value for `key` in `core_exec_meta`. Called by startup cursor
    /// reclamation AFTER migrating predecessor cursor positions and deleting old rows, so the
    /// stable record always reflects a consumer whose cursor row actually exists.
    pub fn set_stable(&self, key: &str, value: &str) -> Result<()> {
        self.lock().execute(
            "INSERT INTO core_exec_meta(key, value) VALUES (?1, ?2) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            rusqlite::params![key, value],
        )?;
        Ok(())
    }

    /// Scan the `wicked.crew.task.completed` stream starting from `consumer`'s durable cursor floor and
    /// return the FIRST event whose payload `run_id` and `launch_seq` match. Does NOT advance the
    /// consumer's cursor — the caller decides whether and when to persist the floor.
    ///
    /// ## Why scan, not peek
    /// Interleaved completions from other runs may sit BEFORE the target event in the stream. A
    /// peek-only implementation returns `None` incorrectly, causing the caller to treat a
    /// succeeded task as unresolved. Scanning all events until the match (or stream-end) is correct.
    ///
    /// ## Filter by payload fields
    /// The match uses `serde_json::Value` field inspection so it is forward-compatible: a field
    /// absent from older wire payloads yields `None` (via `as_str()`/`as_u64()` returning `None`),
    /// and those older events are skipped, not matched. `launch_seq=0` rows from pre-DES-002
    /// payloads are therefore never matched (callers always pass a non-zero `launch_seq`).
    pub fn find_completed(
        &self,
        consumer: &str,
        run_id: &str,
        launch_seq: u64,
    ) -> Result<Option<BusEvent>> {
        let conn = self.lock();
        let floor = load_cursor_on(&conn, consumer)?.unwrap_or(0);
        let now = now_ms();
        let mut stmt = conn.prepare(
            "SELECT event_id, event_type, domain, subdomain, payload FROM events \
             WHERE event_id > ?1 AND expires_at > ?2 AND event_type = ?3 ORDER BY event_id ASC",
        )?;
        let rows = stmt.query_map(
            rusqlite::params![floor, now, "wicked.crew.task.completed"],
            |row| {
                let payload_str: String = row.get(4)?;
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    payload_str,
                ))
            },
        )?;
        for row in rows {
            let (event_id, event_type, domain, subdomain, payload_str) = row?;
            let payload: serde_json::Value = serde_json::from_str(&payload_str)
                .with_context(|| format!("corrupt JSON in bus event {event_id}"))?;
            let row_run_id = payload.get("run_id").and_then(|v| v.as_str());
            let row_launch_seq = payload.get("launch_seq").and_then(|v| v.as_u64());
            if row_run_id == Some(run_id) && row_launch_seq == Some(launch_seq) {
                return Ok(Some(BusEvent {
                    event_id,
                    event_type,
                    domain,
                    subdomain,
                    payload,
                }));
            }
        }
        Ok(None)
    }

    /// Poll up to `batch` events matching `filter`, strictly after `after_event_id`, that have not
    /// expired. `after_event_id` is the caller's durable cursor floor (the JS bus persists an
    /// equivalent per-cursor `last_event_id`); the caller advances it past what it has handled. Rows
    /// are returned oldest-first. Filter grammar mirrors wicked-bus `matchesFilter` (see
    /// [`matches_filter`]).
    pub fn poll(&self, filter: &str, after_event_id: i64, batch: usize) -> Result<Vec<BusEvent>> {
        let now = now_ms();
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT event_id, event_type, domain, subdomain, payload FROM events \
             WHERE event_id > ?1 AND expires_at > ?2 ORDER BY event_id ASC",
        )?;
        let rows = stmt.query_map(rusqlite::params![after_event_id, now], |row| {
            let payload_str: String = row.get(4)?;
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                payload_str,
            ))
        })?;

        let mut out = Vec::new();
        for row in rows {
            let (event_id, event_type, domain, subdomain, payload_str) = row?;
            if !matches_filter(&event_type, &domain, filter) {
                continue;
            }
            let payload = serde_json::from_str(&payload_str).unwrap_or(serde_json::Value::Null);
            out.push(BusEvent {
                event_id,
                event_type,
                domain,
                subdomain,
                payload,
            });
            if out.len() >= batch {
                break;
            }
        }
        Ok(out)
    }
}

/// One event as a wicked-bus producer hands it to `emit()` — the wire shape of
/// [`BusDb::emit_wire`] (crew's rows since wicked-core#631). Only the fields this bridge writes are
/// accepted; any other field (`metadata`, `schema_version`, the causality columns) is refused
/// rather than silently dropped.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireEmit {
    event_type: Option<serde_json::Value>,
    domain: Option<serde_json::Value>,
    subdomain: Option<serde_json::Value>,
    payload: Option<serde_json::Value>,
    idempotency_key: Option<String>,
    producer_id: Option<String>,
    ttl_hours: Option<i64>,
}

/// wicked-bus `EVENT_TYPE_REGEX`: `^wicked\.[a-z0-9_]+(\.[a-z0-9_]+)*$`.
fn valid_event_type(t: &str) -> bool {
    let mut segments = t.split('.');
    segments.next() == Some("wicked")
        && t.len() > "wicked.".len()
        && segments.all(|seg| {
            !seg.is_empty()
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        })
}

/// A wicked-bus `WB-001 INVALID_EVENT_SCHEMA` refusal.
fn wb001(msg: impl std::fmt::Display) -> anyhow::Error {
    anyhow::anyhow!("WB-001 invalid event: {msg}")
}

/// A required string field, checked as wicked-bus `validateEvent` checks it.
fn wire_str(v: Option<serde_json::Value>, name: &str, max: usize) -> Result<String> {
    match v {
        None | Some(serde_json::Value::Null) => Err(wb001(format!("missing {name}"))),
        Some(serde_json::Value::String(s)) if s.is_empty() => Err(wb001(format!("missing {name}"))),
        Some(serde_json::Value::String(s)) if s.chars().count() > max => Err(wb001(format!(
            "{name} exceeds {max} chars (got {})",
            s.chars().count()
        ))),
        Some(serde_json::Value::String(s)) => Ok(s),
        Some(_) => Err(wb001(format!("{name} must be a string"))),
    }
}

/// One page of [`BusDb::read_after`].
#[derive(Debug, Clone, serde::Serialize)]
pub struct BusPage {
    /// The cursor to pass as `after_id` next: the last row's id when the page is full (more may
    /// follow), else the bus tail as of this read, so rows the prefix skipped are not scanned again.
    /// `0` when `after_id` is past the tail: the path names a file whose ids restarted (the bus
    /// file was replaced), so every row in it is new to the caller.
    pub next: i64,
    /// Whole `events` rows (every column the file has, wicked-bus's `SELECT *`), oldest first, with
    /// `payload` parsed (the stored string when it is not JSON, as wicked-bus's poll delivers it).
    pub rows: Vec<serde_json::Value>,
}

impl BusDb {
    /// Publish one event given as wicked-bus `emit()` takes it, as JSON
    /// `{ event_type, domain, subdomain?, payload, idempotency_key?, producer_id?, ttl_hours? }`
    /// (wicked-core#631: crew's bus writes). Validated as wicked-bus `validateEvent` validates
    /// (`WB-001` on a refusal, nothing written): `event_type` matches `wicked.<seg>(.<seg>)*` in at
    /// most 128 chars, `domain` at most 64, `subdomain` at most 64, `payload` a JSON object (or a
    /// JSON string holding one) of at most `config.max_payload_bytes`. Written by [`BusDb::emit`]:
    /// the same row, the same two-timer TTL, and a key already on the bus resolves to its existing
    /// row's id (where wicked-bus raises WB-002, which its callers treat as success).
    /// Not wicked-bus `emit()` in full: it runs no schema registry (no size policy, no CAS
    /// offload of a large payload, no JSON Schema check) and takes no causality fields
    /// (`correlation_id`, `session_id`, `parent_event_id`) from the environment — those columns
    /// stay NULL.
    pub fn emit_wire(&self, event_json: &str) -> Result<i64> {
        let wire: WireEmit = serde_json::from_str(event_json).map_err(wb001)?;
        let event_type = wire_str(wire.event_type, "event_type", 128)?;
        if !valid_event_type(&event_type) {
            return Err(wb001(format!(
                "event_type {event_type:?} does not match wicked.<segment>(.<segment>)* \
                 (lowercase letters, digits, _)"
            )));
        }
        let domain = wire_str(wire.domain, "domain", 64)?;
        let subdomain = match wire.subdomain {
            None | Some(serde_json::Value::Null) => String::new(),
            Some(serde_json::Value::String(s)) if s.is_empty() => s,
            v => wire_str(v, "subdomain", 64)?,
        };
        let payload = match wire.payload {
            None | Some(serde_json::Value::Null) => return Err(wb001("missing payload")),
            Some(serde_json::Value::String(s)) => serde_json::from_str::<serde_json::Value>(&s)
                .ok()
                .filter(serde_json::Value::is_object)
                .ok_or_else(|| wb001("payload must be a valid JSON object"))?,
            Some(v) if v.is_object() => v,
            Some(_) => return Err(wb001("payload must be a valid JSON object")),
        };
        let bytes = serde_json::to_string(&payload)?.len();
        if bytes > self.max_payload_bytes {
            return Err(wb001(format!(
                "payload size {bytes} bytes exceeds max_payload_bytes ({})",
                self.max_payload_bytes
            )));
        }
        self.emit(&BusEmit {
            event_type,
            domain,
            subdomain,
            payload,
            idempotency_key: wire.idempotency_key.filter(|k| !k.is_empty()),
            ttl_hours: wire.ttl_hours,
            producer_id: wire.producer_id,
        })
    }

    /// Up to `limit` (at most [`READ_LIMIT_MAX`]) rows strictly after `after_id`, oldest first,
    /// whose `event_type` starts with `type_prefix` (a literal prefix, compared in SQL; `None` =
    /// every type). Expired rows (`expires_at <= now`) are skipped, as wicked-bus's poll skips
    /// them, unless `include_expired` (history readers: nothing may have swept the file, and a row
    /// past its TTL is still the record). `limit` 0 reads no rows and returns the tail as [`BusPage::next`] (where a reader that
    /// starts at the newest row begins). Reads nothing a caller could not also read through
    /// wicked-bus, and writes nothing (wicked-core#631: crew's bus reads).
    pub fn read_after(
        &self,
        after_id: i64,
        limit: usize,
        type_prefix: Option<&str>,
        include_expired: bool,
    ) -> Result<BusPage> {
        let limit = limit.min(READ_LIMIT_MAX);
        // `i64::MIN` as the floor admits every row: an expired one included.
        let now = if include_expired { i64::MIN } else { now_ms() };
        let conn = self.lock();
        // The tail first, then rows up to it: every row at or below it is committed (one writer at
        // a time allocates ids), so a short page can move the cursor to the tail without skipping
        // a row that commits between the two statements.
        let tail: i64 =
            conn.query_row("SELECT COALESCE(MAX(event_id), 0) FROM events", [], |r| {
                r.get(0)
            })?;
        if after_id > tail {
            return Ok(BusPage {
                next: 0,
                rows: Vec::new(),
            });
        }
        if limit == 0 {
            return Ok(BusPage {
                next: tail,
                rows: Vec::new(),
            });
        }
        let mut stmt = conn.prepare(
            "SELECT * FROM events WHERE event_id > ?1 AND event_id <= ?2 AND expires_at > ?3 \
             AND (?4 IS NULL OR substr(event_type, 1, length(?4)) = ?4) \
             ORDER BY event_id ASC LIMIT ?5",
        )?;
        let names: Vec<String> = stmt.column_names().iter().map(|n| n.to_string()).collect();
        let rows = stmt
            .query_map(
                rusqlite::params![after_id, tail, now, type_prefix, limit as i64],
                |r| {
                    let mut row = serde_json::Map::with_capacity(names.len());
                    for (i, name) in names.iter().enumerate() {
                        let v = match r.get_ref(i)? {
                            rusqlite::types::ValueRef::Null => serde_json::Value::Null,
                            rusqlite::types::ValueRef::Integer(n) => n.into(),
                            rusqlite::types::ValueRef::Real(f) => f.into(),
                            rusqlite::types::ValueRef::Text(t) => {
                                let t = String::from_utf8_lossy(t);
                                if name == "payload" {
                                    serde_json::from_str(&t)
                                        .unwrap_or_else(|_| serde_json::Value::String(t.into()))
                                } else {
                                    serde_json::Value::String(t.into())
                                }
                            }
                            rusqlite::types::ValueRef::Blob(_) => serde_json::Value::Null,
                        };
                        row.insert(name.clone(), v);
                    }
                    Ok(serde_json::Value::Object(row))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let next = if rows.len() == limit {
            rows.last()
                .and_then(|r| r["event_id"].as_i64())
                .unwrap_or(tail)
        } else {
            tail
        };
        Ok(BusPage { next, rows })
    }
}

fn load_cursor_on(conn: &Connection, consumer: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT last_event_id FROM core_exec_cursors WHERE consumer_name = ?1",
            [consumer],
            |r| r.get(0),
        )
        .optional()?)
}

/// A guaranteed-unique idempotency key for an event the caller did NOT pin one for (i.e. "always a new
/// row"). `pid`+`now_ms` alone collide when two keyless events are emitted in the same millisecond, so
/// a process-global monotonic counter is the disambiguator. Avoids pulling in a `uuid`/`rand` crate.
fn fresh_key() -> String {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("core-{}-{}-{}", std::process::id(), now_ms(), seq)
}

/// A deterministic idempotency key from parts (SHA-256 hex, truncated). Use for lifecycle events that
/// must dedup across at-least-once redelivery (e.g. `wicked.crew.run.launched` keyed on the run id).
pub fn deterministic_key(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update([0u8]);
    }
    let d = h.finalize();
    d.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

/// Match an `event_type` (+ its `domain`) against a wicked-bus filter string. Mirrors
/// `lib/poll.js#matchesFilter`:
///  * `*` (usually `*@domain`) — catch-all.
///  * exact `event_type`.
///  * `prefix.**` — one-or-more trailing segments.
///  * `prefix.*` — exactly one trailing segment.
///  * a trailing `@domain` constrains the publisher.
pub fn matches_filter(event_type: &str, domain: &str, filter: &str) -> bool {
    let (type_pattern, domain_filter) = match filter.find('@') {
        Some(i) => (&filter[..i], Some(&filter[i + 1..])),
        None => (filter, None),
    };
    // JS treats an empty domain segment (`type@` / a bare `@`) as a FALSY filter and skips the domain
    // check entirely (`if (domainFilter && domain !== domainFilter)`). Mirror that truthiness: only a
    // non-empty domain segment constrains the publisher.
    if let Some(df) = domain_filter {
        if !df.is_empty() && domain != df {
            return false;
        }
    }
    if type_pattern == "*" {
        return true;
    }
    if type_pattern == event_type {
        return true;
    }
    if let Some(prefix) = type_pattern.strip_suffix(".**") {
        let lead = format!("{prefix}.");
        if let Some(rem) = event_type.strip_prefix(&lead) {
            return !rem.is_empty();
        }
        return false;
    }
    if let Some(prefix) = type_pattern.strip_suffix(".*") {
        let lead = format!("{prefix}.");
        if let Some(rem) = event_type.strip_prefix(&lead) {
            return !rem.is_empty() && !rem.contains('.');
        }
    }
    false
}

/// The event type the launch poller consumes.
pub const RUN_REQUESTED: &str = "wicked.crew.run.requested";
/// The lifecycle event the launch poller emits back onto the bus when a run starts.
pub const RUN_LAUNCHED: &str = "wicked.crew.run.launched";
/// The domain core publishes under.
pub const CORE_DOMAIN: &str = "wicked-core";

/// The `wicked.crew.run.requested` payload contract: `{ workflow?, problem, args? }`.
#[derive(Debug, Deserialize)]
struct RunRequested {
    /// A registered `WorkflowDef` id (`feature`/`bug`/`migration`/drop-in). `None` ⇒ the free-text planner.
    workflow: Option<String>,
    /// The problem statement to decompose + run.
    problem: String,
    #[serde(default)]
    args: RunArgs,
}

#[derive(Debug, Default, Deserialize)]
struct RunArgs {
    /// A stable run id; defaults to `run-<event_id>` when omitted.
    session_id: Option<String>,
    /// A registered repo id to run within (creates an isolated worktree).
    repo_ref: Option<String>,
    /// `"all"` pauses before every unit; anything else ⇒ no human gate.
    human_confirm: Option<String>,
    /// (QE acceptance) Skip a required QE acceptance on this run, for this reason (non-empty) — the
    /// bus twin of `LaunchOptions.skipQeAcceptanceReason`, labelled on the run, every gate and the
    /// delivery. Refused (the request is dropped, never retried) beside `force_qe_acceptance`, when
    /// blank, or when the run's workflow does not require QE acceptance.
    #[serde(default)]
    skip_qe_acceptance_reason: Option<String>,
    /// (QE acceptance) Require QE acceptance whatever the run's impact score says. Same refusals.
    /// Neither set: the host's standing "QE acceptance off" (`Core::set_qe_acceptance_off`) applies.
    #[serde(default)]
    force_qe_acceptance: bool,
}

/// A running bridge: the poller thread plus its stop flag. Dropping it (or calling [`stop`]) signals
/// the thread to finish its current poll and join.
///
/// [`stop`]: BusBridge::stop
pub struct BusBridge {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl BusBridge {
    /// Signal the poller to stop and wait for it to exit.
    pub fn stop(mut self) {
        self.shutdown();
    }
    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for BusBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Spawn the launch bridge: a dedicated poller thread reading `wicked.crew.run.requested` from the bus db
/// at `bus_db_path` and posting a `Command::LaunchRun` (built from each event) to the actor over `tx`.
/// Returns a [`BusBridge`] owning the thread. See the module docs for the actor-safety argument.
pub fn connect(
    tx: Sender<Command>,
    bus_db_path: impl Into<String>,
    roster: Vec<AgenticCli>,
    entity_mode: EntityMode,
    poll_interval: Duration,
    qe_host: HostQeAcceptance,
) -> BusBridge {
    let stop = Arc::new(AtomicBool::new(false));
    let handle = spawn_run_requested_poller(
        bus_db_path.into(),
        tx,
        roster,
        entity_mode,
        poll_interval,
        stop.clone(),
        qe_host,
    );
    BusBridge {
        stop,
        handle: Some(handle),
    }
}

/// The raw poller spawn (used by [`connect`] and by the actor's env-gated startup wiring). Runs until
/// `stop` is set OR the actor's command channel closes. Its cursor floor starts at the bus's current
/// MAX(event_id) — like a `cursor_init: latest` subscription — so it launches only requests emitted
/// AFTER the bridge came up, never replaying historical requests. At-least-once within a process run:
/// the floor advances only after a request has been posted to the actor, and the launch is idempotent
/// by run id (the actor rejects a re-plan of a live run), so a duplicate poll is harmless.
///
/// ## The floor is snapshotted SYNCHRONOUSLY (a happens-before guarantee, not a race)
/// The cursor floor is read from the bus db HERE, on the caller's thread, BEFORE the poller thread is
/// spawned — not lazily inside the thread. This is load-bearing: a caller that connects the bridge and
/// THEN emits a request (the `connect_bus` → `emit` ordering the bridge is designed around) is
/// guaranteed that the floor reflects only events that existed at connect time, so the just-emitted
/// request always has `event_id > floor` and is delivered. Reading the floor lazily on the spawned
/// thread made this a race: under load the emit could win, the thread would then read `MAX(event_id)`
/// as the just-emitted id, set the floor PAST it, and silently drop the only request forever.
pub fn spawn_run_requested_poller(
    bus_db_path: String,
    tx: Sender<Command>,
    roster: Vec<AgenticCli>,
    entity_mode: EntityMode,
    poll_interval: Duration,
    stop: Arc<AtomicBool>,
    qe_host: HostQeAcceptance,
) -> JoinHandle<()> {
    // Snapshot the tail SYNCHRONOUSLY on the caller's thread (see the doc comment): once this function
    // returns, any subsequently-emitted request has a strictly higher id than the floor. If the
    // snapshot CANNOT be read here, the floor is UNKNOWN — we must NOT fall back to 0. Starting at 0
    // would replay EVERY non-expired historical `run.requested` (up to the TTL window, ~72h) as a fresh
    // launch: a mass-duplicate storm. Instead treat the bridge as un-initialized and disable it,
    // spawning a thread that just exits. The snapshot reads the SAME process-wide connection the
    // poller then polls on (no open-and-close).
    let snapshot = BusDb::shared(&bus_db_path).and_then(|db| db.tail_event_id().map(|t| (db, t)));
    let (db, floor_init) = match snapshot {
        Ok(ok) => ok,
        Err(e) => {
            eprintln!(
                "wicked-core: bus bridge disabled — cannot snapshot cursor floor from bus db                  {bus_db_path}: {e:#}; refusing to replay history"
            );
            return std::thread::spawn(|| {});
        }
    };
    std::thread::Builder::new()
        .name(BUS_POLLER_THREAD.into())
        .spawn(move || {
            let _live = LiveBridge::enter();
            run_requested_poll_loop(
                db,
                floor_init,
                tx,
                roster,
                entity_mode,
                poll_interval,
                stop,
                qe_host,
            )
        })
        .expect("spawn the bus bridge thread")
}

/// The name of the launch-bridge thread (the thread that opens and owns the engine's bus handle on a
/// default boot). Tests assert the handle was opened here, never on the actor thread.
pub const BUS_POLLER_THREAD: &str = "wicked-core-bus-poller";

/// Launch-bridge threads alive in this process (test + diagnostic surface: a bridge must never
/// outlive the engine that armed it).
static LIVE_BUS_BRIDGES: AtomicUsize = AtomicUsize::new(0);

/// Counts one live bridge thread for as long as it is held.
struct LiveBridge;
impl LiveBridge {
    fn enter() -> Self {
        LIVE_BUS_BRIDGES.fetch_add(1, Ordering::SeqCst);
        LiveBridge
    }
}
impl Drop for LiveBridge {
    fn drop(&mut self) {
        LIVE_BUS_BRIDGES.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How many launch-bridge threads are alive in this process.
#[doc(hidden)]
pub fn live_bus_bridges() -> usize {
    LIVE_BUS_BRIDGES.load(Ordering::SeqCst)
}

/// The name of the thread that opens the bus and runs exec mediation's consumer init at actor start
/// (DES-TEAMING-002 T0 — never the actor thread).
pub const BUS_EXEC_INIT_THREAD: &str = "wicked-core-bus-exec-init";

/// How long `Core::spawn*` waits for the launch bridge to open the bus and read its start point
/// before it reports the bridge not armed (DES-TEAMING-002 T0).
pub const BUS_ARM_TIMEOUT: Duration = Duration::from_secs(2);

/// What arming the launch bridge came to, as `Core::bus_bridge_state` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BusBridgeState {
    /// No bus was configured (`WICKED_BUS_DB` unset): no bridge.
    NoBus,
    /// The bridge polls `wicked.crew.run.requested` strictly after event id `floor` — the bus tail
    /// when `spawn` returned.
    Armed { floor: i64 },
    /// The bridge could not open the bus or read its start point within [`BUS_ARM_TIMEOUT`]; it
    /// polls nothing (it never guesses a start point). `reason` says why.
    NotArmed { reason: String },
}

/// Where `Core::spawn*` leaves the armed bridge. The actor thread starts FIRST (its store open runs
/// while the bridge arms), so the slot is filled after it. Both `spawn` and the actor hold it, and
/// the bridge has ONE owner in the end: whichever drops the last reference drops the
/// [`ArmedBridge`], which stops and joins it — the actor at its exit, or `spawn` itself when the
/// actor already returned early (e.g. it could not open its store). No path leaves it running.
pub(crate) type BridgeSlot = Arc<Mutex<Option<ArmedBridge>>>;

/// The launch bridge as `Core::spawn*` armed it: the thread to stop + join at actor exit, and the
/// state to report.
pub(crate) struct ArmedBridge {
    pub(crate) handle: Option<JoinHandle<()>>,
    pub(crate) stop: Arc<AtomicBool>,
    pub(crate) state: BusBridgeState,
}

impl Drop for ArmedBridge {
    /// Stop the bridge thread and join it: dropping the bridge is how its owner ends it.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Arm the launch bridge with a synchronous, BOUNDED handshake (DES-TEAMING-002 T0). Runs on the
/// caller of `Core::spawn*` — never the actor. The bridge thread opens the process-wide bus handle
/// and reads `MAX(event_id)`; the caller waits at most `timeout` for that floor and returns only
/// once the bridge is armed with it. So a request emitted after `spawn` returns has an id above
/// the floor and is delivered, and a row already on the bus is history and is never launched —
/// whatever its `emitted_at` says (the floor is an event id, never a wall-clock time). On a
/// timeout or an open error the bridge is NOT armed: the thread exits without polling (a late
/// snapshot would be a guess), and the state says why.
pub(crate) fn arm_run_requested_bridge(
    bus_db_path: String,
    tx: Sender<Command>,
    roster: Vec<AgenticCli>,
    entity_mode: EntityMode,
    poll_interval: Duration,
    timeout: Duration,
    qe_host: HostQeAcceptance,
) -> ArmedBridge {
    let stop = Arc::new(AtomicBool::new(false));
    let (floor_tx, floor_rx) = std::sync::mpsc::sync_channel::<Result<i64, String>>(1);
    let (go_tx, go_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let thread_stop = stop.clone();
    let path = bus_db_path.clone();
    let spawned = std::thread::Builder::new()
        .name(BUS_POLLER_THREAD.into())
        .spawn(move || {
            let _live = LiveBridge::enter();
            let snapshot = BusDb::shared(&path).and_then(|db| db.tail_event_id().map(|t| (db, t)));
            match snapshot {
                Ok((db, floor)) => {
                    // The caller gave up (timed out) → it dropped its ends: exit without polling.
                    if floor_tx.send(Ok(floor)).is_err() || go_rx.recv().is_err() {
                        return;
                    }
                    run_requested_poll_loop(
                        db,
                        floor,
                        tx,
                        roster,
                        entity_mode,
                        poll_interval,
                        thread_stop,
                        qe_host,
                    )
                }
                Err(e) => {
                    let _ = floor_tx.send(Err(format!("{e:#}")));
                }
            }
        });
    let handle = match spawned {
        Ok(h) => h,
        Err(e) => {
            return ArmedBridge {
                handle: None,
                stop,
                state: BusBridgeState::NotArmed {
                    reason: format!("cannot spawn the bus bridge thread: {e}"),
                },
            }
        }
    };
    let state = match floor_rx.recv_timeout(timeout) {
        Ok(Ok(floor)) if go_tx.send(()).is_ok() => BusBridgeState::Armed { floor },
        Ok(Ok(_)) => BusBridgeState::NotArmed {
            reason: "the bus bridge thread exited before it was armed".into(),
        },
        Ok(Err(reason)) => BusBridgeState::NotArmed {
            reason: format!("cannot open bus db {bus_db_path}: {reason}"),
        },
        Err(_) => BusBridgeState::NotArmed {
            reason: format!(
                "bus db {bus_db_path} did not answer within {timeout:?} (locked or slow)"
            ),
        },
    };
    if let BusBridgeState::NotArmed { reason } = &state {
        eprintln!(
            "wicked-core: bus bridge NOT armed — {reason}; no `wicked.crew.run.requested` is \
             launched from the bus by this engine"
        );
    }
    ArmedBridge {
        handle: Some(handle),
        stop,
        state,
    }
}

#[allow(clippy::too_many_arguments)]
fn run_requested_poll_loop(
    db: BusDb,
    floor_init: i64,
    tx: Sender<Command>,
    roster: Vec<AgenticCli>,
    entity_mode: EntityMode,
    poll_interval: Duration,
    stop: Arc<AtomicBool>,
    qe_host: HostQeAcceptance,
) {
    // Start at `floor_init` — an event id read synchronously before the caller returned (the
    // caller's own snapshot, or the arming handshake): only requests after it drive launches, and
    // none emitted after the caller returned is missed.
    let mut floor: i64 = floor_init;
    let filter = RUN_REQUESTED; // exact-match filter

    while !stop.load(Ordering::SeqCst) {
        let events = match db.poll(filter, floor, 100) {
            Ok(evs) => evs,
            Err(e) => {
                eprintln!("wicked-core: bus poll error: {e}");
                Vec::new()
            }
        };
        for ev in events {
            match launch_from_event(&tx, &db, &roster, entity_mode, &ev, &stop, &qe_host) {
                // Handled (launched OR idempotent redelivery) → advance PAST this request.
                Ok(()) => {
                    floor = ev.event_id;
                }
                // The Core dropped, or we're stopping — exit the thread so its `join()` returns.
                Err(BridgeError::ActorGone) | Err(BridgeError::Stopped) => return,
                // Poison payload → advance past it (retrying is futile; don't wedge the batch).
                Err(BridgeError::Permanent(e)) => {
                    eprintln!(
                        "wicked-core: bus bridge dropping unprocessable event {} (permanent): {e}",
                        ev.event_id
                    );
                    floor = ev.event_id;
                }
                // Transient fault → do NOT advance the floor; break the batch and re-poll after the
                // sleep so this request is RETRIED (at-least-once, not at-most-once).
                Err(BridgeError::Retriable(e)) => {
                    eprintln!(
                        "wicked-core: bus bridge could not launch run for event {} (transient, \
                         will retry): {e}",
                        ev.event_id
                    );
                    break;
                }
            }
        }
        // Sleep in short slices so `stop` is honored promptly.
        let mut slept = Duration::ZERO;
        let slice = Duration::from_millis(50);
        while slept < poll_interval && !stop.load(Ordering::SeqCst) {
            std::thread::sleep(slice);
            slept += slice;
        }
    }
}

enum BridgeError {
    /// The actor's command receiver is gone (Core dropped) — the poller should exit.
    ActorGone,
    /// The stop flag was observed while waiting for the actor's reply — the poller should exit.
    Stopped,
    /// A TRANSIENT store/IO/worktree/dispatch fault. The event was NOT handled: do NOT advance the
    /// floor, re-poll after the sleep so it is retried (at-least-once). This is the retriable class.
    Retriable(anyhow::Error),
    /// A PERMANENT fault — a payload that can never parse (poison). Retrying is futile, so the floor
    /// IS advanced past it (dropping the poison row) rather than wedging the batch forever.
    Permanent(anyhow::Error),
}

/// Turn one `wicked.crew.run.requested` event into a `LaunchRun` posted to the actor, then emit
/// `wicked.crew.run.launched` back onto the bus (proof of the publish path). Idempotent redeliveries (the
/// run is already in flight — [`RunBusy`] — or already exists non-terminally — [`RunExists`]) are
/// treated as SUCCESS, not failure: the launched event is still (idempotently) emitted so downstream
/// consumers see a stable signal, and the poller advances its floor past the request.
///
/// Error classification (drives whether the caller advances the floor):
///  * payload can never parse ⇒ [`BridgeError::Permanent`] (poison — advance past it).
///  * a genuine store/IO/worktree/dispatch fault ⇒ [`BridgeError::Retriable`] (do NOT advance — retry).
///  * actor channel closed ⇒ [`BridgeError::ActorGone`]; stop flag observed ⇒ [`BridgeError::Stopped`].
///
/// `stop` is polled while waiting for the actor's reply so a shutting-down actor (which will never
/// reply) cannot wedge this thread in an un-cancellable `recv()` — that deadlocked the actor's
/// `join()` on the poller at shutdown.
fn launch_from_event(
    tx: &Sender<Command>,
    db: &BusDb,
    roster: &[AgenticCli],
    entity_mode: EntityMode,
    ev: &BusEvent,
    stop: &Arc<AtomicBool>,
    qe_host: &HostQeAcceptance,
) -> Result<(), BridgeError> {
    // A malformed payload is a PERMANENT poison — it will never parse, so retrying it forever would
    // wedge every later request behind it. Advance past it instead.
    let req: RunRequested = serde_json::from_value(ev.payload.clone())
        .with_context(|| format!("parse {RUN_REQUESTED} payload"))
        .map_err(BridgeError::Permanent)?;
    let session_id = req
        .args
        .session_id
        .clone()
        .unwrap_or_else(|| format!("run-{}", ev.event_id));
    // Route through the ONE canonical parser (FINDING-019). The old inline match dropped
    // `before:<ord>` ENTIRELY — a bus launch that asked to pause silently ran unattended. A bad token
    // is a PERMANENT poison (it will never parse), so we refuse the launch and advance past it rather
    // than fail OPEN into an ungoverned run.
    let human_confirm = HumanConfirm::parse(req.args.human_confirm.as_deref())
        .map_err(|e| BridgeError::Permanent(anyhow::anyhow!(e)))?;
    // (QE acceptance) The request's own word (both at once is a poison: it will never launch), else
    // the host's standing word, read NOW so a setting changed after the bridge armed applies.
    let qe_acceptance = qe_host.word_for(
        QeOverride::from_wire(
            req.args.skip_qe_acceptance_reason.clone(),
            req.args.force_qe_acceptance,
        )
        .map_err(|e| BridgeError::Permanent(anyhow::anyhow!(e)))?,
    );
    let spec = LaunchSpec {
        scope: None,
        base_ref: None,
        problem: req.problem.clone(),
        clis: roster.to_vec(),
        entity_mode,
        session_id: session_id.clone(),
        human_confirm,
        // Bus launches carry no auto-deliver opt-out in v1 (F-E2E-030): a deliver unit composed
        // into such a run is human-confirmed. Wire it through `req.args` only as an explicit,
        // validated token, never implicitly.
        auto_deliver: false,
        repo_ref: req.args.repo_ref.clone(),
        workflow: req.workflow.clone(),
        // Bus-requested runs are unfiled in v1 — filing arrives via the daemon API's `projectId`.
        project_id: None,
        // Bus launches declare no deliverable roots in v1 (core#259) — the boundary stays the
        // unit cwd. Wire through `req.args` only with launch-side validation, never implicitly.
        extra_write_roots: Vec::new(),
        // Same rule for read roots (core#294): none in v1, and never implicit.
        extra_read_roots: Vec::new(),
        optional_read_roots: Vec::new(),
        // No project filing on this path (above), so there is no project whose graph to bind:
        // workers get the run repo's own graph. Binding one would mean minting an estate label
        // here, and the label rule belongs to whoever owns the project graph — not the bus bridge.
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
        qe_acceptance,
    };

    let (reply, rx) = channel();
    if tx.send(Command::LaunchRun { spec, reply }).is_err() {
        return Err(BridgeError::ActorGone);
    }
    // The actor plans+distributes synchronously then replies with the run id. Blocking here is fine —
    // this is the poller thread, never the actor thread — BUT the wait MUST be cancellable: at
    // shutdown the actor breaks its loop without replying, so an un-bounded `recv()` here would hang
    // forever and the actor's `join()` on this thread would deadlock. Poll `stop` on a short timeout.
    let reply = loop {
        if stop.load(Ordering::SeqCst) {
            return Err(BridgeError::Stopped);
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(r) => break r,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Err(BridgeError::ActorGone),
        }
    };
    match reply {
        Ok(run_id) => {
            emit_run_launched(db, &run_id, req.workflow.as_deref(), &req.problem);
            Ok(())
        }
        Err(e) => {
            // TYPED idempotency: a run already in flight (RunBusy) or an existing non-terminal run
            // (RunExists) is a duplicate REQUEST, not a fault. Both dedup to the live run — surface a
            // stable launched signal and let the caller advance the floor (no retry). Anything else is
            // a genuine transient fault → retriable (do NOT advance the floor).
            if e.downcast_ref::<crate::RunBusy>().is_some()
                || e.downcast_ref::<crate::RunExists>().is_some()
            {
                emit_run_launched(db, &session_id, req.workflow.as_deref(), &req.problem);
                Ok(())
            } else if e.downcast_ref::<QeOverrideRefused>().is_some()
                || e.downcast_ref::<crate::apps::AppsLaunchRefused>().is_some()
            {
                // A QE word that cannot apply (a blank reason, or nothing to skip or force), or an
                // Apps launch its admission refuses (DES-APPS-001 K0), is refused the same way on
                // every retry: drop it rather than wedge the bridge.
                Err(BridgeError::Permanent(e))
            } else {
                Err(BridgeError::Retriable(e))
            }
        }
    }
}

/// Emit `wicked.crew.run.launched {run_id, workflow, problem}` — deterministically keyed on the run id so
/// at-least-once redelivery dedups to one row. Best-effort: a failed publish is logged, never fatal.
fn emit_run_launched(db: &BusDb, run_id: &str, workflow: Option<&str>, problem: &str) {
    let payload = serde_json::json!({
        "run_id": run_id,
        "workflow": workflow,
        "problem": problem,
    });
    let ev = BusEmit::new(RUN_LAUNCHED, CORE_DOMAIN, "core.run", payload)
        .with_key(deterministic_key(&[RUN_LAUNCHED, run_id]));
    if let Err(e) = db.emit(&ev) {
        eprintln!("wicked-core: failed to emit {RUN_LAUNCHED} for {run_id}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_bus(name: &str) -> String {
        let dir =
            std::env::temp_dir().join(format!("wicked-core-bus-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("bus.db").to_str().unwrap().to_string()
    }

    /// T0 connection rule, file identity: a bus file deleted and recreated under the same path is a
    /// DIFFERENT database. `shared` must notice (the path still exists) and open the new file — the
    /// old handle is leaked, never closed — instead of polling and emitting on the unlinked one.
    #[cfg(unix)] // Windows refuses to delete a file SQLite holds open — see `FileIdentity`.
    #[test]
    fn shared_reopens_a_bus_file_recreated_under_the_same_path() {
        let path = tmp_bus("shared-recreated");
        let old = BusDb::shared(&path).unwrap();
        old.emit(&BusEmit::new(
            RUN_REQUESTED,
            "t",
            "t",
            serde_json::json!({"n": "old"}),
        ))
        .unwrap();
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{path}{suffix}"));
        }
        // Another writer recreates the bus at the same path and emits one row.
        let external = BusDb::open(&path).unwrap();
        let fresh_id = external
            .emit(&BusEmit::new(
                RUN_REQUESTED,
                "t",
                "t",
                serde_json::json!({"n": "new"}),
            ))
            .unwrap();
        drop(external);

        let again = BusDb::shared(&path).unwrap();
        let rows = again.poll(RUN_REQUESTED, 0, 10).unwrap();
        assert_eq!(
            rows.iter()
                .map(|r| r.payload["n"].clone())
                .collect::<Vec<_>>(),
            vec![serde_json::json!("new")],
            "the next shared() handle reads the recreated file"
        );
        assert_eq!(again.tail_event_id().unwrap(), fresh_id);
        assert_eq!(
            shared_bus_stats(&path).map(|s| s.0),
            Some(2),
            "the reopen is counted"
        );
    }

    type Park = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);

    /// Opens a test has parked, by registry key: (entered, release).
    fn parked_opens() -> &'static Mutex<HashMap<PathBuf, Park>> {
        static PARKED: OnceLock<Mutex<HashMap<PathBuf, Park>>> = OnceLock::new();
        PARKED.get_or_init(Default::default)
    }

    /// TEST-ONLY (core#887): called by [`BusDb::shared`] right before `Connection::open`. An open
    /// a test parked for `key` reports that it got there and waits for the release, standing in
    /// for an open that sits in SQLite's busy handler on a locked file. Any other key passes.
    pub(super) fn open_checkpoint(key: &Path) {
        let parked = parked_opens()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(key);
        if let Some((entered, release)) = parked {
            let _ = entered.send(());
            let _ = release.recv();
        }
    }

    /// (core#887) An open that blocks (on a locked bus file it sits in SQLite's busy handler for
    /// up to `BUSY_TIMEOUT_MS`) must not hold every OTHER bus file in the process hostage. On
    /// Windows CI a second engine's launch bridge missed its 2 s arming deadline behind an earlier
    /// test's open of a locked bus, because the registry lock was held across the open. One
    /// connection per bus file still holds: a second opener of the parked path waits its turn.
    #[test]
    fn a_blocked_open_of_one_bus_file_does_not_block_another_887() {
        let parked = tmp_bus("887-parked");
        let free = tmp_bus("887-free");
        let (entered_tx, entered) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        parked_opens()
            .lock()
            .unwrap()
            .insert(shared_key(&parked), (entered_tx, release_rx));
        let in_background = |path: &str| {
            let (tx, rx) = std::sync::mpsc::channel();
            let path = path.to_string();
            std::thread::spawn(move || {
                let _ = tx.send(BusDb::shared(&path).map(|_| ()).map_err(|e| e.to_string()));
            });
            rx
        };
        let first = in_background(&parked);
        entered
            .recv_timeout(crate::test_env::PATIENT)
            .expect("the parked open reached Connection::open");
        let second = in_background(&parked);
        let opened = in_background(&free).recv_timeout(crate::test_env::PATIENT);
        // Release before asserting, so a failure never leaves the parked open behind.
        release.send(()).unwrap();
        assert_eq!(
            opened,
            Ok(Ok(())),
            "the open of {free} waited on the blocked open of another bus file"
        );
        for opener in [first, second] {
            assert_eq!(opener.recv_timeout(crate::test_env::PATIENT), Ok(Ok(())));
        }
        assert_eq!(
            shared_bus_stats(&parked).map(|s| s.0),
            Some(1),
            "the second opener of the parked path reused its one connection"
        );
        assert_eq!(shared_bus_stats(&free).map(|s| s.0), Some(1));
    }

    /// T0 connection rule: one handle per bus file per process; clones and repeat calls share it.
    #[test]
    fn shared_opens_once_per_file_and_clones_share_the_connection() {
        let path = tmp_bus("shared-once");
        let a = BusDb::shared(&path).unwrap();
        let b = BusDb::shared(&path).unwrap();
        assert!(Arc::ptr_eq(&a.conn, &b.conn), "one connection");
        let id = a
            .emit(&BusEmit::new(
                RUN_REQUESTED,
                "t",
                "t",
                serde_json::json!({}),
            ))
            .unwrap();
        assert_eq!(b.tail_event_id().unwrap(), id);
        drop(a);
        drop(b);
        assert_eq!(shared_bus_stats(&path).map(|s| s.0), Some(1));
        let c = BusDb::shared(&path).unwrap();
        assert_eq!(
            c.tail_event_id().unwrap(),
            id,
            "dropping handles closed nothing"
        );
        assert_eq!(
            shared_bus_stats(&path).map(|s| s.0),
            Some(1),
            "and reopened nothing"
        );
    }

    #[test]
    fn emit_then_poll_roundtrips_within_rust() {
        let db = BusDb::open(&tmp_bus("rt")).unwrap();
        let id = db
            .emit(&BusEmit::new(
                RUN_REQUESTED,
                "wicked-cli",
                "cli.run",
                serde_json::json!({ "workflow": "feature", "problem": "add SSO" }),
            ))
            .unwrap();
        assert!(id > 0);
        let got = db.poll(RUN_REQUESTED, 0, 10).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].event_id, id);
        assert_eq!(got[0].event_type, RUN_REQUESTED);
        assert_eq!(got[0].payload["problem"], "add SSO");
        // The floor is exclusive: polling past this id yields nothing.
        assert!(db.poll(RUN_REQUESTED, id, 10).unwrap().is_empty());
    }

    #[test]
    fn duplicate_idempotency_key_resolves_to_the_same_row() {
        let db = BusDb::open(&tmp_bus("idem")).unwrap();
        let ev = BusEmit::new(
            RUN_LAUNCHED,
            CORE_DOMAIN,
            "core.run",
            serde_json::json!({"run_id":"r1"}),
        )
        .with_key(deterministic_key(&[RUN_LAUNCHED, "r1"]));
        let a = db.emit(&ev).unwrap();
        let b = db.emit(&ev).unwrap();
        assert_eq!(
            a, b,
            "a re-emit of a pinned-key event dedups to the same id"
        );
        let count: i64 = db
            .lock()
            .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1, "only one physical row exists");
    }

    #[test]
    fn poll_respects_filter_and_expiry() {
        let db = BusDb::open(&tmp_bus("filter")).unwrap();
        db.emit(&BusEmit::new(
            RUN_REQUESTED,
            "d",
            "s",
            serde_json::json!({}),
        ))
        .unwrap();
        db.emit(&BusEmit::new(
            "wicked.skill.needed",
            "d",
            "s",
            serde_json::json!({}),
        ))
        .unwrap();
        // Exact filter picks only the run.requested event.
        assert_eq!(db.poll(RUN_REQUESTED, 0, 10).unwrap().len(), 1);
        // Multi-level wildcard picks both.
        assert_eq!(db.poll("wicked.**", 0, 10).unwrap().len(), 2);
        // Domain-constrained catch-all.
        assert_eq!(db.poll("*@d", 0, 10).unwrap().len(), 2);
        assert_eq!(db.poll("*@other", 0, 10).unwrap().len(), 0);
        // An already-expired event is invisible to poll.
        let expired = BusEmit {
            ttl_hours: Some(-1), // expires_at = emitted_at - 1h  →  < now
            ..BusEmit::new("wicked.old.event", "d", "s", serde_json::json!({}))
        };
        db.emit(&expired).unwrap();
        assert!(db.poll("wicked.old.event", 0, 10).unwrap().is_empty());
    }

    #[test]
    fn filter_grammar_matches_the_js_bus() {
        assert!(matches_filter(
            "wicked.run.requested",
            "d",
            "wicked.run.requested"
        ));
        assert!(matches_filter("wicked.run.requested", "d", "wicked.run.*"));
        assert!(!matches_filter(
            "wicked.run.requested.v2",
            "d",
            "wicked.run.*"
        )); // single-level only
        assert!(matches_filter(
            "wicked.run.requested.v2",
            "d",
            "wicked.run.**"
        ));
        assert!(matches_filter("anything", "d", "*"));
        assert!(matches_filter("x.y.z", "core", "*@core"));
        assert!(!matches_filter("x.y.z", "other", "*@core"));
        assert!(matches_filter(
            "wicked.run.requested",
            "core",
            "wicked.run.requested@core"
        ));
        assert!(!matches_filter(
            "wicked.run.requested",
            "other",
            "wicked.run.requested@core"
        ));
        // An EMPTY domain segment (a trailing `@`, or a bare `@`) is a FALSY domain filter in JS —
        // the domain check is skipped, so any publisher matches. Rust used to reject every non-empty
        // domain here (finding #6).
        assert!(matches_filter(
            "wicked.run.requested",
            "any-domain",
            "wicked.run.requested@"
        ));
        assert!(matches_filter("x.y.z", "core", "x.y.z@"));
        assert!(matches_filter("anything", "whatever", "*@"));
    }

    /// Finding #1: under a NON-default operator `config.json` (next to the bus db) the two-timer TTL
    /// must be read from it — not hardcoded to 72/24 — so Rust rows carry the same `expires_at` /
    /// `dedup_expires_at` a JS `emit()` would compute (otherwise the JS sweep and dedup window judge
    /// Rust rows on a different clock).
    #[test]
    fn emit_uses_config_json_ttls() {
        let path = tmp_bus("cfgttl");
        let dir = std::path::Path::new(&path).parent().unwrap();
        std::fs::write(
            dir.join("config.json"),
            r#"{"ttl_hours": 5, "dedup_ttl_hours": 3}"#,
        )
        .unwrap();
        let db = BusDb::open(&path).unwrap();
        assert_eq!(db.default_ttl_hours, 5, "ttl_hours read from config.json");
        assert_eq!(
            db.dedup_ttl_hours, 3,
            "dedup_ttl_hours read from config.json"
        );

        let before = now_ms();
        let id = db
            .emit(&BusEmit::new(
                RUN_REQUESTED,
                "d",
                "s",
                serde_json::json!({}),
            ))
            .unwrap();
        let (expires_at, dedup_expires_at): (i64, i64) = db
            .lock()
            .query_row(
                "SELECT expires_at, dedup_expires_at FROM events WHERE event_id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        // 5h / 3h from emitted_at (~`before`), NOT the 72h/24h defaults.
        assert!(
            expires_at >= before + 5 * MS_PER_HOUR && expires_at < before + 6 * MS_PER_HOUR,
            "expires_at reflects config ttl_hours=5, got {expires_at} (before={before})"
        );
        assert!(
            dedup_expires_at >= before + 3 * MS_PER_HOUR
                && dedup_expires_at < before + 4 * MS_PER_HOUR,
            "dedup_expires_at reflects config dedup_ttl_hours=3"
        );
    }

    /// The DURABLE per-consumer cursor round-trips (the LOST-ON-CRASH fix): an unknown consumer reads
    /// back `None` (→ caller starts at tail, no replay), a saved cursor reads back exactly, and a
    /// re-save upserts in place (one row per consumer). Reopening the SAME db resurfaces the value —
    /// the "resume across a restart" property the cli-runner relies on.
    #[test]
    fn durable_cursor_round_trips_and_survives_reopen() {
        let path = tmp_bus("cursor");
        {
            let db = BusDb::open(&path).unwrap();
            assert_eq!(
                db.load_cursor("wicked-core.cli-runner").unwrap(),
                None,
                "an unknown consumer has no cursor (true first run → start at tail)"
            );
            db.save_cursor("wicked-core.cli-runner", 42).unwrap();
            assert_eq!(db.load_cursor("wicked-core.cli-runner").unwrap(), Some(42));
            db.save_cursor("wicked-core.cli-runner", 99).unwrap();
            assert_eq!(
                db.load_cursor("wicked-core.cli-runner").unwrap(),
                Some(99),
                "re-save upserts in place"
            );
            let count: i64 = db
                .lock()
                .query_row("SELECT COUNT(*) FROM core_exec_cursors", [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 1, "one row per consumer");
        }
        // Reopen — the cursor persists (this is what makes a restart resume, not re-snapshot to tail).
        let db2 = BusDb::open(&path).unwrap();
        assert_eq!(db2.load_cursor("wicked-core.cli-runner").unwrap(), Some(99));
        assert_eq!(
            db2.load_cursor("wicked-core.task-completed").unwrap(),
            None,
            "a different consumer is independent"
        );
    }

    /// An absent `config.json` (or one missing the keys) falls back to the built-in 72/24 defaults,
    /// mirroring JS `loadConfig()`.
    #[test]
    fn emit_falls_back_to_default_ttls_without_config() {
        let db = BusDb::open(&tmp_bus("noconfig")).unwrap();
        assert_eq!(db.default_ttl_hours, DEFAULT_TTL_HOURS);
        assert_eq!(db.dedup_ttl_hours, DEFAULT_DEDUP_TTL_HOURS);
    }

    // ── Bridge error-classification + retry tests (findings #2/#9, #4, #5) ──────────────────────────
    // These drive the real poller / `launch_from_event` against a FAKE actor (a plain
    // `Receiver<Command>` loop) so no store/engine is needed. The fake actor's reply models each
    // outcome: transient fault, RunBusy/RunExists idempotency, or success.

    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc::Receiver;

    fn fake_actor<F>(rx: Receiver<Command>, mut handler: F) -> JoinHandle<()>
    where
        F: FnMut(usize) -> anyhow::Result<String> + Send + 'static,
    {
        std::thread::spawn(move || {
            let mut n = 0usize;
            while let Ok(cmd) = rx.recv() {
                if let Command::LaunchRun { reply, .. } = cmd {
                    let res = handler(n);
                    n += 1;
                    let _ = reply.send(res);
                }
            }
        })
    }

    fn requested(event_id: i64, session: &str) -> BusEvent {
        BusEvent {
            event_id,
            event_type: RUN_REQUESTED.to_string(),
            domain: "d".to_string(),
            subdomain: "s".to_string(),
            payload: serde_json::json!({ "problem": "p", "args": { "session_id": session } }),
        }
    }

    /// A bus request's QE word: its own `args` word, else the host's standing word read at the
    /// request; both at once is a poison (never sent to the actor); a QE refusal from the actor is
    /// PERMANENT (dropped), never retried forever.
    #[test]
    fn a_bus_request_carries_its_qe_word_or_the_hosts_and_a_qe_refusal_is_dropped() {
        let db = BusDb::open(&tmp_bus("qeword")).unwrap();
        let (tx, rx) = channel();
        let seen = Arc::new(Mutex::new(Vec::<QeOverride>::new()));
        let seen_actor = seen.clone();
        let actor = std::thread::spawn(move || {
            while let Ok(cmd) = rx.recv() {
                if let Command::LaunchRun { spec, reply } = cmd {
                    let word = spec.qe_acceptance.clone();
                    seen_actor.lock().unwrap().push(word.clone());
                    let res = match word {
                        QeOverride::Force => Err(anyhow::Error::new(QeOverrideRefused(
                            "this run's workflow does not require QE acceptance".into(),
                        ))),
                        _ => Ok(spec.session_id.clone()),
                    };
                    let _ = reply.send(res);
                }
            }
        });
        let stop = Arc::new(AtomicBool::new(false));
        let host = HostQeAcceptance::default();
        let ev = |id: i64, args: serde_json::Value| BusEvent {
            event_id: id,
            event_type: RUN_REQUESTED.to_string(),
            domain: "d".to_string(),
            subdomain: "s".to_string(),
            payload: serde_json::json!({ "problem": "p", "workflow": "bug", "args": args }),
        };
        let go = |e: &BusEvent, host: &HostQeAcceptance| {
            launch_from_event(&tx, &db, &[], EntityMode::Shared, e, &stop, host)
        };

        // No word, setting on: Auto.
        assert!(go(&ev(1, serde_json::json!({"session_id": "q1"})), &host).is_ok());
        // Its own skip.
        let own = serde_json::json!({"session_id": "q2", "skip_qe_acceptance_reason": "docs only"});
        assert!(go(&ev(2, own.clone()), &host).is_ok());
        // Setting off: a request with no word gets the standing skip; its own word still wins.
        host.set(Some("QE acceptance is off on this daemon".into()))
            .unwrap();
        assert!(go(&ev(3, serde_json::json!({"session_id": "q3"})), &host).is_ok());
        assert!(go(&ev(4, own), &host).is_ok());
        // Both at once: a poison, never sent to the actor.
        let both = serde_json::json!({
            "session_id": "q5", "skip_qe_acceptance_reason": "x", "force_qe_acceptance": true
        });
        assert!(matches!(
            go(&ev(5, both), &host),
            Err(BridgeError::Permanent(_))
        ));
        // The engine refusing the word (nothing to force): dropped, not retried.
        let force = serde_json::json!({"session_id": "q6", "force_qe_acceptance": true});
        assert!(matches!(
            go(&ev(6, force), &host),
            Err(BridgeError::Permanent(_))
        ));
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                QeOverride::Auto,
                QeOverride::Skip("docs only".into()),
                QeOverride::Standing("QE acceptance is off on this daemon".into()),
                QeOverride::Skip("docs only".into()),
                QeOverride::Force,
            ]
        );
        drop(tx);
        actor.join().unwrap();
    }

    /// Finding #2/#9: a TRANSIENT launch fault is surfaced as `Retriable` (which the poller uses to
    /// NOT advance the floor), and a later attempt on the SAME event succeeds — at-least-once, not
    /// at-most-once.
    #[test]
    fn transient_launch_failure_is_retriable_then_succeeds() {
        let db = BusDb::open(&tmp_bus("retry")).unwrap();
        let (tx, rx) = channel();
        let actor = fake_actor(rx, |n| {
            if n == 0 {
                anyhow::bail!("transient store/worktree fault")
            } else {
                Ok("run-x".to_string())
            }
        });
        let stop = Arc::new(AtomicBool::new(false));
        let ev = requested(1, "run-x");

        let r1 = launch_from_event(
            &tx,
            &db,
            &[],
            EntityMode::Shared,
            &ev,
            &stop,
            &Default::default(),
        );
        assert!(
            matches!(r1, Err(BridgeError::Retriable(_))),
            "a transient fault is retriable (floor must not advance)"
        );
        // No launched signal yet — the run never started.
        assert_eq!(db.poll(RUN_LAUNCHED, 0, 10).unwrap().len(), 0);

        let r2 = launch_from_event(
            &tx,
            &db,
            &[],
            EntityMode::Shared,
            &ev,
            &stop,
            &Default::default(),
        );
        assert!(r2.is_ok(), "the retry succeeds");
        assert_eq!(
            db.poll(RUN_LAUNCHED, 0, 10).unwrap().len(),
            1,
            "launched emitted only after success"
        );

        drop(tx);
        actor.join().unwrap();
    }

    /// Finding #4: a duplicate request against a still-running run (actor replies `RunBusy`) — and an
    /// existing non-terminal run (`RunExists`) — are IDEMPOTENT redeliveries, not faults. Both resolve
    /// to `Ok` and still emit a stable `run.launched` signal.
    #[test]
    fn runbusy_and_runexists_duplicates_are_idempotent() {
        let db = BusDb::open(&tmp_bus("idembusy")).unwrap();
        let (tx, rx) = channel();
        let actor = fake_actor(rx, |n| {
            if n == 0 {
                Err(crate::RunBusy("run-dup".to_string()).into())
            } else {
                Err(crate::RunExists("run-dup".to_string(), "Executing".to_string()).into())
            }
        });
        let stop = Arc::new(AtomicBool::new(false));
        let ev = requested(7, "run-dup");

        let r_busy = launch_from_event(
            &tx,
            &db,
            &[],
            EntityMode::Shared,
            &ev,
            &stop,
            &Default::default(),
        );
        assert!(
            r_busy.is_ok(),
            "RunBusy is an idempotent redelivery, not a fault"
        );

        let r_exists = launch_from_event(
            &tx,
            &db,
            &[],
            EntityMode::Shared,
            &ev,
            &stop,
            &Default::default(),
        );
        assert!(
            r_exists.is_ok(),
            "RunExists is an idempotent redelivery, not a fault"
        );

        // Both dedup to the same run id → the launched event is keyed on it and appears once.
        let launched = db.poll(RUN_LAUNCHED, 0, 10).unwrap();
        assert_eq!(
            launched.len(),
            1,
            "one stable launched signal (deterministic key)"
        );
        assert_eq!(launched[0].payload["run_id"], "run-dup");

        drop(tx);
        actor.join().unwrap();
    }

    /// Finding #2/#9 at the POLLER level: a transient failure does NOT advance the floor, so the SAME
    /// emitted request is re-attempted (>= 2 LaunchRun commands reach the actor) and eventually
    /// launches — proving the event is never silently dropped.
    #[test]
    fn poller_retries_transient_failure_without_dropping() {
        let path = tmp_bus("pollerretry");
        let (tx, rx) = channel();
        let attempts = Arc::new(AtomicUsize::new(0));
        let a2 = attempts.clone();
        let actor = std::thread::spawn(move || {
            while let Ok(cmd) = rx.recv() {
                if let Command::LaunchRun { reply, .. } = cmd {
                    let n = a2.fetch_add(1, Ordering::SeqCst);
                    let res: anyhow::Result<String> = if n == 0 {
                        Err(anyhow::anyhow!("transient"))
                    } else {
                        Ok("run-1".to_string())
                    };
                    let _ = reply.send(res);
                }
            }
        });
        let stop = Arc::new(AtomicBool::new(false));
        // Connect BEFORE emitting: floor snapshot = 0 on the empty db, so the request (id 1 > 0) is seen.
        let handle = spawn_run_requested_poller(
            path.clone(),
            tx,
            vec![],
            EntityMode::Shared,
            Duration::from_millis(20),
            stop.clone(),
            HostQeAcceptance::default(),
        );
        let db = BusDb::open(&path).unwrap();
        db.emit(&BusEmit::new(
            RUN_REQUESTED,
            "d",
            "s",
            serde_json::json!({ "problem": "p", "args": { "session_id": "run-1" } }),
        ))
        .unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while attempts.load(Ordering::SeqCst) < 2 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            attempts.load(Ordering::SeqCst) >= 2,
            "the transient failure did not advance the floor → the request was retried"
        );

        // After the retry succeeds, exactly one run.launched lands.
        let deadline2 = std::time::Instant::now() + Duration::from_secs(3);
        let mut launched = 0;
        while std::time::Instant::now() < deadline2 {
            launched = db.poll(RUN_LAUNCHED, 0, 10).unwrap().len();
            if launched >= 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            launched, 1,
            "launched emitted once after the retry succeeds"
        );

        stop.store(true, Ordering::SeqCst);
        handle.join().unwrap();
        drop(db);
        actor.join().unwrap();
    }

    /// Finding #5: the poller's wait for the actor's reply is CANCELLABLE. A shutting-down actor never
    /// replies; the poller must still observe the stop flag and exit so the actor's `join()` on it
    /// returns instead of deadlocking. The fake actor here receives the LaunchRun but NEVER replies.
    #[test]
    fn poller_reply_wait_is_cancellable_on_stop() {
        let path = tmp_bus("cancelwait");
        let (tx, rx) = channel::<Command>();
        let held: Arc<std::sync::Mutex<Vec<std::sync::mpsc::Sender<anyhow::Result<String>>>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let held2 = held.clone();
        let actor = std::thread::spawn(move || {
            while let Ok(cmd) = rx.recv() {
                if let Command::LaunchRun { reply, .. } = cmd {
                    held2.lock().unwrap().push(reply); // deliberately never reply
                }
            }
        });
        let stop = Arc::new(AtomicBool::new(false));
        let handle = spawn_run_requested_poller(
            path.clone(),
            tx,
            vec![],
            EntityMode::Shared,
            Duration::from_millis(20),
            stop.clone(),
            HostQeAcceptance::default(),
        );
        let db = BusDb::open(&path).unwrap();
        db.emit(&BusEmit::new(
            RUN_REQUESTED,
            "d",
            "s",
            serde_json::json!({ "problem": "p" }),
        ))
        .unwrap();
        // Let the poller send LaunchRun and block in the bounded reply-wait.
        std::thread::sleep(Duration::from_millis(250));
        stop.store(true, Ordering::SeqCst);

        // The poller MUST exit promptly (bounded-join to avoid hanging the suite on a regression).
        let (done_tx, done_rx) = channel();
        std::thread::spawn(move || {
            let _ = handle.join();
            let _ = done_tx.send(());
        });
        assert!(
            done_rx.recv_timeout(Duration::from_secs(3)).is_ok(),
            "poller exited after stop despite an un-answered reply (no deadlock)"
        );

        drop(db);
        drop(held);
        actor.join().unwrap();
    }

    // ── DES-002: cursor metadata APIs (T2) ───────────────────────────────────────────────────────

    /// `delete_cursor` removes the named cursor row; subsequent `load_cursor` returns `None`.
    #[test]
    fn delete_cursor_removes_row_and_load_returns_none() {
        let db = BusDb::open(&tmp_bus("del-cur")).unwrap();
        db.save_cursor("c1", 77).unwrap();
        assert_eq!(db.load_cursor("c1").unwrap(), Some(77));
        db.delete_cursor("c1").unwrap();
        assert_eq!(db.load_cursor("c1").unwrap(), None, "deleted row is gone");
        // Deleting a non-existent cursor is a no-op, not an error.
        db.delete_cursor("ghost").unwrap();
    }

    /// `get_stable` returns `None` before any `set_stable` call, then `Some(value)` after.
    #[test]
    fn get_stable_returns_none_then_some_after_set() {
        let db = BusDb::open(&tmp_bus("stable")).unwrap();
        assert_eq!(
            db.get_stable("cli-runner-owner").unwrap(),
            None,
            "no row on first boot"
        );
        db.set_stable("cli-runner-owner", "wicked-core.cli-runner.v2.proc-42")
            .unwrap();
        assert_eq!(
            db.get_stable("cli-runner-owner").unwrap(),
            Some("wicked-core.cli-runner.v2.proc-42".to_string()),
        );
        // Upsert: a second set_stable replaces the value.
        db.set_stable("cli-runner-owner", "wicked-core.cli-runner.v3.proc-99")
            .unwrap();
        assert_eq!(
            db.get_stable("cli-runner-owner").unwrap(),
            Some("wicked-core.cli-runner.v3.proc-99".to_string()),
            "upsert replaces old value"
        );
    }

    /// Startup cursor reclamation order: migrate positions → delete old rows → set_stable.
    /// Verifies that an old consumer's cursor can be read, migrated, deleted, and a new stable
    /// entry written — the ordering that spec §Always do mandates.
    #[test]
    fn startup_cursor_reclamation_ordering() {
        let path = tmp_bus("reclaim");
        // Simulate a predecessor's state: cursor exists, stable points to old name.
        let old_name = "wicked-core.cli-runner.v1";
        let new_name = "wicked-core.cli-runner.v2";
        let db = BusDb::open(&path).unwrap();
        db.save_cursor(old_name, 55).unwrap();
        db.set_stable("cli-runner-owner", old_name).unwrap();

        // New daemon startup: read stable (get predecessor), migrate, delete old, set new stable.
        let old_owner = db.get_stable("cli-runner-owner").unwrap().unwrap();
        assert_eq!(old_owner, old_name, "predecessor identified");

        // Migrate: copy old cursor position to new consumer name.
        let old_pos = db.load_cursor(&old_owner).unwrap().unwrap_or(0);
        db.save_cursor(new_name, old_pos).unwrap();

        // Delete old cursor row only after migration.
        db.delete_cursor(&old_owner).unwrap();
        assert_eq!(db.load_cursor(old_name).unwrap(), None);
        assert_eq!(db.load_cursor(new_name).unwrap(), Some(55));

        // Set new stable only after migration and deletion.
        db.set_stable("cli-runner-owner", new_name).unwrap();
        assert_eq!(
            db.get_stable("cli-runner-owner").unwrap(),
            Some(new_name.to_string())
        );
    }

    /// `find_completed` returns the matching event even when unrelated events (other `run_id`s)
    /// precede it in the stream. Does NOT advance the consumer's cursor.
    #[test]
    fn find_completed_scans_past_unrelated_events() {
        let db = BusDb::open(&tmp_bus("find-compl")).unwrap();

        // Two unrelated completions from other run_ids or launch_seqs come first.
        db.emit(&BusEmit::new(
            "wicked.crew.task.completed",
            "wicked-core",
            "core.task",
            serde_json::json!({ "run_id": "other-run", "launch_seq": 1, "status": "ok", "output": "" }),
        ))
        .unwrap();
        db.emit(&BusEmit::new(
            "wicked.crew.task.completed",
            "wicked-core",
            "core.task",
            serde_json::json!({ "run_id": "my-run", "launch_seq": 5, "status": "ok", "output": "" }),
        ))
        .unwrap();
        // The target event.
        let target_id = db
            .emit(&BusEmit::new(
                "wicked.crew.task.completed",
                "wicked-core",
                "core.task",
                serde_json::json!({ "run_id": "my-run", "launch_seq": 7, "status": "ok", "output": "done" }),
            ))
            .unwrap();

        let result = db.find_completed("test-consumer", "my-run", 7).unwrap();
        assert!(
            result.is_some(),
            "target event found despite preceding unrelated events"
        );
        let ev = result.unwrap();
        assert_eq!(ev.event_id, target_id);
        assert_eq!(ev.payload["run_id"], "my-run");
        assert_eq!(ev.payload["launch_seq"], 7);

        // Consumer cursor was NOT advanced by find_completed.
        assert_eq!(
            db.load_cursor("test-consumer").unwrap(),
            None,
            "find_completed does not advance the cursor"
        );
    }

    /// `find_completed` returns `None` when no matching event exists in the stream.
    #[test]
    fn find_completed_returns_none_when_no_match() {
        let db = BusDb::open(&tmp_bus("find-none")).unwrap();
        db.emit(&BusEmit::new(
            "wicked.crew.task.completed",
            "wicked-core",
            "core.task",
            serde_json::json!({ "run_id": "other", "launch_seq": 1, "status": "ok", "output": "" }),
        ))
        .unwrap();
        let result = db.find_completed("c", "my-run", 99).unwrap();
        assert!(result.is_none(), "no match → None");
    }

    // ── wire emit / read (wicked-core#631: crew's one bus writer and reader) ─────────────────────

    /// The columns of the row with `event_id` in the file at `path`, read through a raw connection.
    fn raw_row(path: &str, event_id: i64) -> serde_json::Map<String, serde_json::Value> {
        let conn = Connection::open(path).unwrap();
        let mut stmt = conn
            .prepare("SELECT * FROM events WHERE event_id = ?1")
            .unwrap();
        let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
        stmt.query_row([event_id], |r| {
            let mut m = serde_json::Map::new();
            for (i, n) in names.iter().enumerate() {
                let v = match r.get_ref(i)? {
                    rusqlite::types::ValueRef::Null => serde_json::Value::Null,
                    rusqlite::types::ValueRef::Integer(n) => serde_json::json!(n),
                    rusqlite::types::ValueRef::Text(t) => {
                        serde_json::json!(String::from_utf8_lossy(t))
                    }
                    other => panic!("unexpected column type {other:?}"),
                };
                m.insert(n.clone(), v);
            }
            Ok(m)
        })
        .unwrap()
    }

    /// A wire emit writes the row wicked-bus `emit()` writes: the given fields, `schema_version`
    /// 1.0.0, the two-timer TTL, and the `producer_id` column (wicked-bus migration 3).
    #[test]
    fn emit_wire_writes_the_wicked_bus_row() {
        let path = tmp_bus("wire-row");
        let db = BusDb::open(&path).unwrap();
        let id = db
            .emit_wire(
                &serde_json::json!({
                    "event_type": "wicked.interactive.status.posted",
                    "domain": "wicked-interactive",
                    "subdomain": "status",
                    "payload": {"document_id": "d1", "n": 1},
                    "idempotency_key": "k-row",
                    "producer_id": "wi-crew"
                })
                .to_string(),
            )
            .unwrap();
        let row = raw_row(&path, id);
        assert_eq!(row["event_type"], "wicked.interactive.status.posted");
        assert_eq!(row["domain"], "wicked-interactive");
        assert_eq!(row["subdomain"], "status");
        assert_eq!(row["idempotency_key"], "k-row");
        assert_eq!(row["producer_id"], "wi-crew");
        assert_eq!(row["schema_version"], "1.0.0");
        let payload: serde_json::Value =
            serde_json::from_str(row["payload"].as_str().unwrap()).unwrap();
        assert_eq!(payload, serde_json::json!({"document_id": "d1", "n": 1}));
        let emitted = row["emitted_at"].as_i64().unwrap();
        assert_eq!(
            row["expires_at"].as_i64().unwrap() - emitted,
            DEFAULT_TTL_HOURS * MS_PER_HOUR
        );
        assert_eq!(
            row["dedup_expires_at"].as_i64().unwrap() - emitted,
            DEFAULT_DEDUP_TTL_HOURS * MS_PER_HOUR
        );

        // No key: a fresh one, so two identical emits are two rows. No subdomain: ''.
        let bare = serde_json::json!({
            "event_type": "wicked.crew.project.created",
            "domain": "wicked-crew",
            "payload": {}
        })
        .to_string();
        let a = db.emit_wire(&bare).unwrap();
        let b = db.emit_wire(&bare).unwrap();
        assert_ne!(a, b);
        assert_eq!(raw_row(&path, a)["subdomain"], "");
        assert_eq!(raw_row(&path, a)["producer_id"], serde_json::Value::Null);
    }

    /// A key already on the bus resolves to its existing row (wicked-bus raises WB-002, which crew
    /// treats as success): the same id back, and no second row.
    #[test]
    fn emit_wire_duplicate_key_returns_the_existing_row() {
        let path = tmp_bus("wire-dup");
        let db = BusDb::open(&path).unwrap();
        let ev = |n: i64| {
            serde_json::json!({
                "event_type": "wicked.crew.project.created",
                "domain": "wicked-crew",
                "payload": {"n": n},
                "idempotency_key": "k-dup"
            })
            .to_string()
        };
        let first = db.emit_wire(&ev(1)).unwrap();
        let again = db.emit_wire(&ev(2)).unwrap();
        assert_eq!(again, first);
        assert_eq!(db.read_after(0, 100, None, false).unwrap().rows.len(), 1);
    }

    /// What wicked-bus `validateEvent` refuses (WB-001) is refused here too, and nothing is written;
    /// a field wicked-bus would store but this emit does not is refused rather than dropped.
    #[test]
    fn emit_wire_refuses_what_wicked_bus_refuses() {
        let path = tmp_bus("wire-refuse");
        std::fs::write(
            Path::new(&path).parent().unwrap().join("config.json"),
            serde_json::json!({"max_payload_bytes": 64}).to_string(),
        )
        .unwrap();
        let db = BusDb::open(&path).unwrap();
        let long = "x".repeat(65);
        let long_type = "x".repeat(128);
        let j = |v: serde_json::Value| v.to_string();
        for bad in [
            "not json".to_string(),
            j(serde_json::json!({"domain": "d", "payload": {}})),
            j(serde_json::json!({"event_type": "wicked.a.b", "payload": {}})),
            j(serde_json::json!({"event_type": "wicked.a.b", "domain": "d"})),
            j(serde_json::json!({"event_type": "wicked.a.b", "domain": "d", "payload": null})),
            j(serde_json::json!({"event_type": "other.a.b", "domain": "d", "payload": {}})),
            j(serde_json::json!({"event_type": "wicked.A.b", "domain": "d", "payload": {}})),
            j(
                serde_json::json!({"event_type": format!("wicked.{long_type}"), "domain": "d", "payload": {}}),
            ),
            j(serde_json::json!({"event_type": "wicked.a.b", "domain": long, "payload": {}})),
            j(
                serde_json::json!({"event_type": "wicked.a.b", "domain": "d", "subdomain": long, "payload": {}}),
            ),
            j(serde_json::json!({"event_type": "wicked.a.b", "domain": "d", "payload": [1]})),
            j(serde_json::json!({"event_type": "wicked.a.b", "domain": "d", "payload": "[1]"})),
            j(
                serde_json::json!({"event_type": "wicked.a.b", "domain": "d", "payload": {"s": long}}),
            ),
            j(
                serde_json::json!({"event_type": "wicked.a.b", "domain": "d", "payload": {}, "metadata": {}}),
            ),
            j(
                serde_json::json!({"event_type": "wicked.a.b", "domain": "d", "payload": {}, "ttl_hours": 1.5}),
            ),
        ] {
            let err = db.emit_wire(&bad).expect_err(&bad).to_string();
            assert!(err.starts_with("WB-001"), "{bad} → {err}");
        }
        assert_eq!(db.tail_event_id().unwrap(), 0, "nothing was written");
        // A payload given as a JSON string of an object is accepted, as wicked-bus accepts it.
        let id = db
            .emit_wire(&j(serde_json::json!({
                "event_type": "wicked.a.b",
                "domain": "d",
                "payload": serde_json::json!({"n": 1}).to_string()
            })))
            .unwrap();
        let payload: serde_json::Value =
            serde_json::from_str(raw_row(&path, id)["payload"].as_str().unwrap()).unwrap();
        assert_eq!(payload, serde_json::json!({"n": 1}));
    }

    /// A bus file created before wicked-bus migration 3 has no `producer_id` column: opening it
    /// adds the column (as that migration's idempotent column-add does), so a wire emit lands.
    #[test]
    fn open_adds_producer_id_to_a_pre_migration_3_bus() {
        let path = tmp_bus("wire-premig3");
        Connection::open(&path)
            .unwrap()
            .execute_batch(EVENTS_DDL)
            .unwrap();
        let db = BusDb::open(&path).unwrap();
        let id = db
            .emit_wire(
                &serde_json::json!({
                    "event_type": "wicked.a.b",
                    "domain": "d",
                    "payload": {},
                    "producer_id": "p"
                })
                .to_string(),
            )
            .unwrap();
        assert_eq!(raw_row(&path, id)["producer_id"], "p");
        // Idempotent: a second open of a file that already has the column is fine.
        drop(db);
        BusDb::open(&path).unwrap();
    }

    /// `read_after`: rows strictly after the cursor, oldest first, whole wicked-bus rows (payload
    /// parsed), filtered by a literal type prefix in SQL, expired rows skipped, bounded by `limit`,
    /// and `next` the cursor to pass back (the tail once the page is short, so non-matching rows are
    /// never rescanned).
    #[test]
    fn read_after_pages_by_prefix_and_honours_expiry() {
        let path = tmp_bus("read-after");
        let db = BusDb::open(&path).unwrap();
        let emit = |t: &str, n: i64| {
            db.emit_wire(
                &serde_json::json!({
                    "event_type": t,
                    "domain": "d",
                    "subdomain": "s",
                    "payload": {"n": n},
                    "producer_id": "p"
                })
                .to_string(),
            )
            .unwrap()
        };
        let a1 = emit("wicked.team.gate.opened", 1);
        let _x = emit("wicked.interactive.doc.created", 2);
        let a2 = emit("wicked.team.ledger.folded", 3);
        let _y = emit("wicked.teamx.other", 4); // shares the text "wicked.team" but not the prefix
        let _z = emit("wicked.team_b.other", 5); // `_` is literal, not a LIKE wildcard
        db.emit(&BusEmit {
            ttl_hours: Some(-1),
            ..BusEmit::new("wicked.team.expired", "d", "s", serde_json::json!({"n": 6}))
        })
        .unwrap();
        let tail = db.tail_event_id().unwrap();

        let page = db.read_after(0, 100, Some("wicked.team."), false).unwrap();
        let ids: Vec<i64> = page
            .rows
            .iter()
            .map(|r| r["event_id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids, vec![a1, a2]);
        assert_eq!(page.next, tail, "a short page moves the cursor to the tail");
        let row = &page.rows[0];
        assert_eq!(row["event_type"], "wicked.team.gate.opened");
        assert_eq!(row["domain"], "d");
        assert_eq!(row["subdomain"], "s");
        assert_eq!(
            row["payload"],
            serde_json::json!({"n": 1}),
            "payload is parsed"
        );
        assert_eq!(row["producer_id"], "p");
        assert_eq!(row["schema_version"], "1.0.0");
        assert!(row["idempotency_key"].is_string());
        assert!(row["emitted_at"].is_i64() && row["expires_at"].is_i64());

        // A full page stops at its last row; the next page resumes after it.
        let first = db.read_after(0, 1, Some("wicked.team."), false).unwrap();
        assert_eq!(first.rows.len(), 1);
        assert_eq!(first.next, a1);
        let second = db
            .read_after(first.next, 1, Some("wicked.team."), false)
            .unwrap();
        assert_eq!(second.rows[0]["event_id"].as_i64().unwrap(), a2);

        // No prefix: every live row. Limit 0: no rows, the cursor at the tail (a tap's start).
        assert_eq!(db.read_after(0, 100, None, false).unwrap().rows.len(), 5);
        let start = db.read_after(0, 0, None, false).unwrap();
        assert!(start.rows.is_empty());
        assert_eq!(start.next, tail);
        // Past the tail — the path now names a file whose ids restarted: start over at 0.
        let restarted = db.read_after(tail + 50, 100, None, false).unwrap();
        assert!(restarted.rows.is_empty());
        assert_eq!(restarted.next, 0);
        // An empty bus reads as empty, cursor 0.
        let empty = BusDb::open(&tmp_bus("read-empty")).unwrap();
        let page = empty.read_after(0, 10, None, false).unwrap();
        assert!(page.rows.is_empty());
        assert_eq!(page.next, 0);
    }

    /// A stored payload that is not JSON is delivered as the stored string (as wicked-bus's poll does).
    #[test]
    fn read_after_delivers_an_unparseable_payload_as_stored() {
        let path = tmp_bus("read-raw");
        let db = BusDb::open(&path).unwrap();
        Connection::open(&path)
            .unwrap()
            .execute(
                "INSERT INTO events (event_type, domain, payload, idempotency_key, emitted_at, \
                 expires_at, dedup_expires_at) VALUES ('wicked.a.b', 'd', 'not json', 'k', 1, ?1, 1)",
                [now_ms() + 60_000],
            )
            .unwrap();
        let page = db.read_after(0, 10, None, false).unwrap();
        assert_eq!(page.rows[0]["payload"], "not json");
    }

    /// wicked-bus `lib/schema.sql` events columns, then migration 3's seven (`lib/migrate.js`
    /// `applyMigration3`), in that order: the shape a wicked-bus-created file has. Its archive sweep
    /// copies rows by position (`INSERT INTO events_archive SELECT * FROM events`), so an engine-
    /// created file must have the same column ORDER, not only the same set.
    const WICKED_BUS_EVENTS_COLUMNS: [&str; 18] = [
        "event_id",
        "event_type",
        "domain",
        "subdomain",
        "payload",
        "schema_version",
        "idempotency_key",
        "emitted_at",
        "expires_at",
        "dedup_expires_at",
        "metadata",
        "parent_event_id",
        "session_id",
        "correlation_id",
        "producer_id",
        "origin_node_id",
        "registry_schema_version",
        "payload_cas_sha",
    ];

    fn events_columns(path: &str) -> Vec<String> {
        let conn = Connection::open(path).unwrap();
        let mut stmt = conn
            .prepare("SELECT name FROM pragma_table_info('events') ORDER BY cid")
            .unwrap();
        let cols = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        cols
    }

    /// An engine-created bus file has wicked-bus's column order (all seven migration-3 columns,
    /// in migration 3's order), and so does a pre-migration-3 file the engine opens; a file that
    /// already has some of them (a JS migrator got there first, or ran half-way) keeps them and
    /// gets the rest.
    #[test]
    fn engine_created_bus_has_the_wicked_bus_column_order() {
        let fresh = tmp_bus("cols-fresh");
        BusDb::open(&fresh).unwrap();
        assert_eq!(events_columns(&fresh), WICKED_BUS_EVENTS_COLUMNS);

        let base = tmp_bus("cols-base");
        Connection::open(&base)
            .unwrap()
            .execute_batch(EVENTS_DDL)
            .unwrap();
        BusDb::open(&base).unwrap();
        assert_eq!(events_columns(&base), WICKED_BUS_EVENTS_COLUMNS);

        // Half-migrated: the first three are there already; opening adds the other four, in order.
        let half = tmp_bus("cols-half");
        Connection::open(&half)
            .unwrap()
            .execute_batch(&format!(
                "{EVENTS_DDL} ALTER TABLE events ADD COLUMN parent_event_id INTEGER; \
                 ALTER TABLE events ADD COLUMN session_id TEXT; \
                 ALTER TABLE events ADD COLUMN correlation_id TEXT;"
            ))
            .unwrap();
        BusDb::open(&half).unwrap();
        assert_eq!(events_columns(&half), WICKED_BUS_EVENTS_COLUMNS);
        // And a second open changes nothing.
        BusDb::open(&half).unwrap();
        assert_eq!(events_columns(&half), WICKED_BUS_EVENTS_COLUMNS);
    }

    /// A column-add that loses a race with a JS migrator ("duplicate column name") is success.
    #[test]
    fn a_duplicate_column_from_a_racing_migrator_is_success() {
        let path = tmp_bus("cols-race");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(EVENTS_DDL).unwrap();
        conn.execute_batch("ALTER TABLE events ADD COLUMN producer_id TEXT")
            .unwrap();
        // The add itself, as if the existence check had run before the other migrator's ALTER.
        add_events_column(&conn, "producer_id", "TEXT").unwrap();
        assert!(add_events_column(&conn, "no such type!", "(").is_err());
    }

    /// History readers (crew's activity feed, the team route) read expired rows too: nothing
    /// sweeps the daemon's bus, and a row past its TTL is still the record.
    #[test]
    fn read_after_can_include_expired_rows() {
        let db = BusDb::open(&tmp_bus("read-expired")).unwrap();
        let live = db
            .emit(&BusEmit::new(
                "wicked.a.live",
                "d",
                "s",
                serde_json::json!({}),
            ))
            .unwrap();
        let old = db
            .emit(&BusEmit {
                ttl_hours: Some(-1),
                ..BusEmit::new("wicked.a.old", "d", "s", serde_json::json!({}))
            })
            .unwrap();
        let ids = |page: BusPage| -> Vec<i64> {
            page.rows
                .iter()
                .map(|r| r["event_id"].as_i64().unwrap())
                .collect()
        };
        assert_eq!(ids(db.read_after(0, 10, None, false).unwrap()), vec![live]);
        assert_eq!(
            ids(db.read_after(0, 10, Some("wicked.a."), true).unwrap()),
            vec![live, old]
        );
    }
}
