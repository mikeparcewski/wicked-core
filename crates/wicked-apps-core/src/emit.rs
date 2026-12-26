//! Shared event-emit seam for the four apps — the NATIVE path every app calls to publish a
//! `wicked.*` event onto the shared estate store. NO Node `wicked-bus` subprocess.
//!
//! ## v0.2.0 — native, store-backed eventing
//! The Rust collection's toolbox is Rust-only and the shared estate store IS the integration
//! substrate, so eventing no longer shells out to the Node `wicked-bus` CLI. An event is written as
//! a coarse `Node(NodeKind::Other(`[`EVENT`](crate::EVENT)`))` on the store:
//! - [`emit_event_to`] — the caller passes the store handle it ALREADY holds (no second connection,
//!   no process spawn). PREFER this on any path that already has a store open.
//! - [`emit_event`] — no store handle: resolves the shared store from [`ESTATE_DB_ENV`] and writes
//!   there; if the env is unset (tests, ephemeral/in-memory scope) it appends the event to a local
//!   append-only outbox spool instead. Still never spawns a subprocess.
//!
//! Emit is fire-and-forget by design (it must never block or fail the caller), but never silent: a
//! failed store write falls back to the outbox spool (NDJSON) with a loud [`DEADLETTER_MARKER`] on
//! stderr. A dropped event is a defect, never silent.
//!
//! Events are coarse + off the hot path (counts/ids). They are queryable from the store via
//! `find_symbols(kind = EVENT)` and ordered by the timestamp-prefixed node id (a `changes_since`-
//! style cursor drain can layer on later).
//!
//! ## Where the spool lives (core#749)
//! Never the host-shared file under HOME. [`DEADLETTER_ENV`] when set (the launcher's choice:
//! wicked-crew points its workers at its own state home); else beside the store this process was
//! configured with (the directory of a file-path [`ESTATE_DB_ENV`] — the daemon's state home is
//! the directory of its `--db`, the current directory for a bare file name); else a
//! PROCESS-SCOPED file under `std::env::temp_dir()` named with the pid (on Windows the temp dir
//! itself sits under the profile — the guarantee is process-scoped, not "outside the profile").
//! A store-less CLI or test process used to append to one host-shared file under HOME that every
//! daemon on the host then reported as foreign dead letters it could not replay (crew#829).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use wicked_estate_core::SymbolQuery;

use crate::{
    is_pg_spec, open_store_any, synthetic_symbol, GraphRead, GraphStore, Language, Location, Node,
    NodeKind, Span, ESTATE_DB_ENV, EVENT, SYMBOL_SCHEME,
};

/// Overrides the outbox / dead-letter spool file path. When unset, the spool resolves as
/// [`deadletter_path`] says: beside this process's configured store, else a per-process temp file
/// — never the host-shared file under HOME (core#749).
pub const DEADLETTER_ENV: &str = "WICKED_APPS_EMIT_DEADLETTER";

/// The spool file's name under a state home: `<state home>/wicked-apps/emit-outbox.ndjson`.
pub const OUTBOX_FILE: &str = "emit-outbox.ndjson";

/// Optional origin stamp for spooled records (wicked-crew#495): the launcher that owns this
/// process sets it to a human-readable "who am I" (wicked-crew `serve` writes
/// `wicked-crew@<version> serve pid=<pid> port=<port> db=<core db>`), and every dead letter carries
/// it as `origin` beside the engine's own `ts` and `pid` — so a record read months later, in a
/// drained outbox, still says WHICH daemon could not store it. Unset → no `origin` key.
pub const ORIGIN_ENV: &str = "WICKED_APPS_EMIT_ORIGIN";

/// Loud, greppable marker written to stderr whenever an event is spooled instead of stored.
pub const DEADLETTER_MARKER: &str = "EMIT-DEADLETTER:";

/// Process-local monotonic counter, mixed into the event node id so concurrent emits never collide.
static EMIT_SEQ: AtomicU64 = AtomicU64::new(0);

/// A coarse wicked event ready to publish through the shared seam.
///
/// `event_type` follows the ecosystem convention `wicked.<noun>.<verb>` (validate with
/// [`crate::validate_event_type`] before constructing). `payload` is an already-built JSON object.
#[derive(Debug, Clone)]
pub struct EmitEvent {
    /// `wicked.<domain>.<noun>.<verb>` — e.g. `wicked.crew.policy.evaluated`.
    pub event_type: String,
    /// Top-level domain — e.g. `wicked-governance`.
    pub domain: String,
    /// Subdomain — e.g. `governance.evaluation`.
    pub subdomain: String,
    /// Structured event payload (a JSON object).
    pub payload: serde_json::Value,
}

impl EmitEvent {
    /// Construct an event. `domain` is the producing app (e.g. `wicked-governance`); `subdomain`
    /// is the dotted subdomain (e.g. `governance.evaluation`); `event_type` is the full
    /// `wicked.<noun>.<verb>` name.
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
        }
    }

    /// This event with every payload string passed through [`redact_userinfo`]: what a TEAM store, its queue and its outbox
    /// get (crew#2155, W12 review), so a credential-bearing URL in a payload never reaches a file or the shared store. The
    /// default local (SQLite) path stores the payload exactly as emitted and never calls this.
    pub fn redacted(&self) -> EmitEvent {
        EmitEvent {
            event_type: self.event_type.clone(),
            domain: self.domain.clone(),
            subdomain: self.subdomain.clone(),
            payload: redact_json(&self.payload),
        }
    }

    /// The outbox record: the envelope plus the reason it was spooled, stamped with WHEN (`ts`,
    /// epoch milliseconds — the CoreEvent convention) and BY WHOM (`pid`, and `origin` when the
    /// launcher set [`ORIGIN_ENV`]). Serialized as one NDJSON line. Before the stamps (crew#495 /
    /// F-022) a 3,400-entry outbox had no recoverable order and no way to tell two daemons' entries
    /// apart; [`replay_outbox`] restores `ts` onto the replayed node so an id-ordered scan of the
    /// store is still chronological.
    pub fn spool_record(&self, reason: &str) -> serde_json::Value {
        self.spool_record_with(reason, &new_event_id(), now_millis())
    }

    /// [`Self::spool_record`] under an identity and stamp fixed by the caller. Every spool record carries
    /// its `event_id` (crew#2155): the replay id is built from it, so two events that spool the same
    /// envelope in the same millisecond (two hosts of one shared store, or one process repeating itself)
    /// stay two events, and a record replayed twice stays one.
    pub fn spool_record_with(&self, reason: &str, event_id: &str, ts_ms: u64) -> serde_json::Value {
        let mut record = serde_json::json!({
            "type": self.event_type,
            "domain": self.domain,
            "subdomain": self.subdomain,
            "payload": self.payload,
            "deadletter_reason": reason,
            "ts": ts_ms,
            "pid": std::process::id(),
            "event_id": event_id,
        });
        if let Some(origin) = std::env::var_os(ORIGIN_ENV).filter(|o| !o.is_empty()) {
            record["origin"] = serde_json::Value::String(origin.to_string_lossy().into_owned());
        }
        record
    }
}

/// Milliseconds since the Unix epoch as a `u64`; `0` if the clock predates the epoch.
fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Nanoseconds since the Unix epoch as a `u64` (fits until year ~2262); `0` if the clock predates
/// the epoch (never, in practice).
fn now_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

/// A random tag, fixed for this process: two daemons on different hosts of one SHARED store can have
/// the same pid and the same nanosecond-and-sequence (crew#2155), which a pid alone cannot tell apart.
fn process_tag() -> &'static str {
    static TAG: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TAG.get_or_init(|| uuid::Uuid::new_v4().simple().to_string()[..8].to_string())
}

/// Build the estate [`Node`] for one LIVE event. Id = `<zero-padded-nanos>-<pid>-<tag>-<seq>` — unique
/// across concurrent emitters, across hosts sharing one store, AND lexically time-ordered (so an id-ordered scan is a chronological
/// drain). The full envelope rides in `metadata`.
fn event_to_node(event: &EmitEvent, ts_nanos: u64, seq: u64) -> Node {
    let id = format!(
        "{ts_nanos:020}-{}-{}-{seq}",
        std::process::id(),
        process_tag()
    );
    node_with_id(event, id, ts_nanos, seq)
}

/// Build the estate [`Node`] for one event under an explicit id (the live path derives it from the
/// clock and a sequence; the replay path from the spool line's content, so it is deterministic).
fn node_with_id(event: &EmitEvent, id: String, ts_nanos: u64, seq: u64) -> Node {
    let mut node = Node::new(
        synthetic_symbol(EVENT, &id),
        NodeKind::Other(EVENT.to_string()),
        event.event_type.clone(),
        Language::new(SYMBOL_SCHEME),
        Location::new(format!("{EVENT}/{id}"), Span::ZERO),
    );
    let m = &mut node.metadata;
    m.insert(
        "event_type".to_string(),
        serde_json::Value::String(event.event_type.clone()),
    );
    m.insert(
        "domain".to_string(),
        serde_json::Value::String(event.domain.clone()),
    );
    m.insert(
        "subdomain".to_string(),
        serde_json::Value::String(event.subdomain.clone()),
    );
    m.insert("payload".to_string(), event.payload.clone());
    m.insert("ts_nanos".to_string(), serde_json::json!(ts_nanos));
    m.insert("seq".to_string(), serde_json::json!(seq));
    node
}

/// Publish `event` onto the shared store through a store handle the caller ALREADY holds — no second
/// connection, no subprocess. PREFER this wherever a store is open.
///
/// Must be called OUTSIDE an open write batch (it opens its own `begin_batch`/`commit_batch`).
/// Fire-and-forget: on a store-write error the event is spooled to the outbox and `false` returned.
pub fn emit_event_to(store: &mut dyn GraphStore, event: &EmitEvent) -> bool {
    let ts = now_nanos();
    let seq = EMIT_SEQ.fetch_add(1, Ordering::Relaxed);
    let node = event_to_node(event, ts, seq);
    match write_event_node(store, node) {
        Ok(()) => true,
        Err(e) => {
            spool(event, &format!("store write failed: {e}"));
            false
        }
    }
}

/// Write one event node through the caller's store via the batch path.
fn write_event_node(store: &mut dyn GraphStore, node: Node) -> anyhow::Result<()> {
    store.begin_batch()?;
    store.upsert_nodes(&[node])?;
    store.commit_batch()?;
    Ok(())
}

/// Publish `event` without a caller-supplied store. Resolves the shared store from [`ESTATE_DB_ENV`]
/// and writes there; if the env is unset/`:memory:` (ephemeral/test scope) the event is appended to
/// the outbox spool instead. NEVER spawns a subprocess.
///
/// Returns `true` if the event was written to the store, `false` if it was spooled. (Callers that
/// already hold a store should use [`emit_event_to`] — it avoids opening a second connection.)
pub fn emit_event(event: &EmitEvent) -> bool {
    match std::env::var(ESTATE_DB_ENV) {
        Ok(p) if !p.is_empty() && p != ":memory:" => {
            if is_pg_spec(&p) {
                return emit_to_team_store(event, &p);
            }
            match open_store_any(Some(&p)) {
                Ok(mut store) => emit_event_to(&mut store, event),
                Err(e) => {
                    // The error names the store spec; a URL spec may carry credentials, and this text
                    // goes to stderr and onto the spool as `deadletter_reason` — redact before either.
                    spool(
                        event,
                        &redact_userinfo(&format!("open shared store failed: {e}")),
                    );
                    false
                }
            }
        }
        _ => {
            spool(event, "no shared store (WICKED_ESTATE_DB unset)");
            false
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// The team store (crew#2155): an event bound for a shared Postgres store is made durable on the local disk
// first (the queue), and a drain thread delivers it. The emitting thread never waits on the network.
// ─────────────────────────────────────────────────────────────────────────────

/// The write buffer of a daemon whose events go to a shared store: `emit-queue.ndjson`, beside the
/// dead-letter outbox. It holds an event from the moment it is emitted until the drain has landed it on
/// the shared store; an unreachable store leaves it growing and the drain retrying, never an event lost.
pub const QUEUE_FILE: &str = "emit-queue.ndjson";

/// A pass that is moving records takes the queue by renaming it to `<queue>.draining.<unique>`; a pass
/// that is interrupted leaves that file, and the next pass finishes every such leftover first.
const DRAINING_INFIX: &str = ".draining.";

/// A record the store refuses this many times (an error that is not "the store is away": a payload the
/// database rejects, say) is moved to the dead-letter outbox, where diagnostics and `governance replay` see
/// it, instead of holding the drain in permanent retry.
const MAX_STORE_ATTEMPTS: u64 = 8;

/// The queue's path when this process OWNS one: only when the launcher named an outbox
/// ([`DEADLETTER_ENV`], a daemon's state home) is there a durable place a later process will find the
/// file again. A short-lived process with no named outbox (a CLI) has none, and writes synchronously.
pub fn queue_path() -> Option<PathBuf> {
    std::env::var_os(DEADLETTER_ENV)
        .filter(|p| !p.is_empty())
        .map(|p| PathBuf::from(p).with_file_name(QUEUE_FILE))
}

/// The node id of an event whose identity was fixed when it was emitted: the stamp (epoch ms, as the
/// record carries it) plus the unique `event_id`. The same id whether the event is written directly,
/// replayed from the queue, or replayed twice, so a retry can never duplicate it and two hosts' events
/// can never collapse into one.
fn team_event_id(ts_millis: u64, event_id: &str) -> String {
    format!("{:020}-e-{event_id}", ts_millis.saturating_mul(1_000_000))
}

/// A fresh unique identity for one emitted event.
fn new_event_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Serializes the in-process queue file operations (an append against the drain's rename), so a record
/// is never appended to a file the drain has already read to its end. Held for one file operation, never
/// across the network.
static QUEUE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// One queue file operation at a time across THREADS and PROCESSES: the in-process mutex plus an exclusive advisory
/// file lock on `<queue>.lock`, so a process that inherited the outbox variable (a child that also holds a Postgres
/// spec) cannot append between another's rename and read, and a second drainer's rename waits its turn. The file lock
/// is released when the guard drops (or the process dies). If the lock file cannot be opened or locked the in-process
/// mutex alone holds, which is the previous guarantee, and the first such failure is reported on stderr (core#2247).
struct QueueGuard {
    _m: std::sync::MutexGuard<'static, ()>,
    _f: Option<std::fs::File>,
}

/// Done once this process has reported a queue lock file it could not take.
static LOCK_REPORTED: std::sync::Once = std::sync::Once::new();

fn lock_queue(queue: &Path) -> QueueGuard {
    let m = QUEUE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let f = queue
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .and_then(|d| {
            let _ = std::fs::create_dir_all(d);
            let path = d.join(format!(
                "{}.lock",
                queue
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(QUEUE_FILE)
            ));
            // read + write, not append-only: on Windows `LockFileEx` needs write access, and without it the lock would
            // never be taken.
            std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .open(&path)
                .and_then(|f| f.lock().map(|()| f))
                .map_err(|e| {
                    LOCK_REPORTED.call_once(|| {
                        eprintln!(
                            "{DEADLETTER_MARKER} could not lock {}: {e}; another process on this host may write the \
                             event queue at the same time (reported once)",
                            path.display()
                        );
                    });
                })
                .ok()
        });
    QueueGuard { _m: m, _f: f }
}

/// One drain pass at a time per process (the public [`drain_queue_once`] can be called by more than the
/// drain thread). Held for the whole pass, which is the point: a pass owns the files it moved aside.
static PASS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Emit to a shared Postgres store. With a queue (a daemon): append the record, wake the drain, return
/// `false` (queued, not yet stored). Without one (a short-lived process): write synchronously and spool
/// on failure, as there is no later process to drain a file.
fn emit_to_team_store(event: &EmitEvent, spec: &str) -> bool {
    emit_to_team_store_as(event, spec, &new_event_id(), now_millis())
}

fn emit_to_team_store_as(event: &EmitEvent, spec: &str, event_id: &str, ts_ms: u64) -> bool {
    // Everything below (queue record, outbox spool, direct write) is the team path: redact once, up front, before any write.
    let redacted = event.redacted();
    let event = &redacted;
    if !cfg!(feature = "postgres") {
        // Fail loudly and closed, as the SQLite-only seam did: nothing could ever deliver this event.
        spool_with_id(
            event,
            "the Postgres store is not compiled in (build with the `postgres` feature)",
            event_id,
            ts_ms,
        );
        return false;
    }
    if let Some(queue) = queue_path() {
        let mut record = event.spool_record_with("queued for the team store", event_id, ts_ms);
        record["queued"] = serde_json::Value::Bool(true);
        let appended = {
            let _g = lock_queue(&queue);
            append_record(&queue, &record)
        };
        return match appended {
            Ok(()) => {
                wake_drain();
                false
            }
            Err(e) => {
                // The queue cannot be written (disk full, permissions). Still no network on this
                // thread: the outbox is the fallback, and if that fails too the marker says so.
                spool_with_id(
                    event,
                    &format!("could not queue for the team store: {e}"),
                    event_id,
                    ts_ms,
                );
                false
            }
        };
    }
    // No queue: a short-lived process with nothing that could drain a file later. Write at once.
    match open_store_any(Some(spec)) {
        Ok(mut store) => {
            let node = node_with_id(
                event,
                team_event_id(ts_ms, event_id),
                ts_ms.saturating_mul(1_000_000),
                0,
            );
            match write_event_node(&mut store, node) {
                Ok(()) => true,
                Err(e) => {
                    spool_with_id(
                        event,
                        &redact_userinfo(&format!("store write failed: {e}")),
                        event_id,
                        ts_ms,
                    );
                    false
                }
            }
        }
        Err(e) => {
            spool_with_id(
                event,
                &redact_userinfo(&format!("open shared store failed: {e}")),
                event_id,
                ts_ms,
            );
            false
        }
    }
}

fn spool_with_id(event: &EmitEvent, reason: &str, event_id: &str, ts_ms: u64) {
    let reason = redact_userinfo(reason);
    let reason = reason.as_str();
    eprintln!(
        "{DEADLETTER_MARKER} event `{}` not stored ({reason}); spooling to outbox",
        event.event_type
    );
    let record = event.spool_record_with(reason, event_id, ts_ms);
    if let Err(e) = append_record(&deadletter_path(), &record) {
        eprintln!(
            "{DEADLETTER_MARKER} FAILED to spool `{}` to outbox: {e}",
            event.event_type
        );
    }
}

/// The drain's wake-up channel. `None` until the first queued event (or [`resume_queue`]) starts the
/// thread; re-created when the thread is gone (it panicked, or could not be spawned), so one failure never
/// stops delivery for the life of the process.
static DRAIN: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>> = std::sync::Mutex::new(None);

/// Test seam: stop queued events from starting or waking the drain thread (a test that wants to read the
/// queue as the emitter left it, with no delivery attempt, even a doomed one, in flight).
#[cfg(all(test, feature = "postgres"))]
static DRAIN_PAUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(all(test, feature = "postgres"))]
fn pause_drain_for_test(paused: bool) {
    DRAIN_PAUSED.store(paused, Ordering::SeqCst);
}

fn wake_drain() {
    #[cfg(all(test, feature = "postgres"))]
    if DRAIN_PAUSED.load(Ordering::SeqCst) {
        return;
    }
    let mut slot = DRAIN.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(tx) = slot.as_ref() {
        if tx.send(()).is_ok() {
            return;
        }
    }
    // No thread, or it is gone (its receiver dropped): start one.
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    match std::thread::Builder::new()
        .name("wicked-emit-drain".to_string())
        .spawn(move || drain_loop(rx))
    {
        Ok(_) => {
            let _ = tx.send(());
            *slot = Some(tx);
        }
        Err(e) => {
            *slot = None;
            eprintln!("{DEADLETTER_MARKER} could not start the emit drain thread: {e}");
        }
    }
}

/// Start the drain for whatever an earlier process left in the queue (a restart): a daemon that boots with
/// a Postgres store and an outbox calls this once, so queued events are delivered without waiting for the
/// next governance event.
pub fn resume_queue() {
    if let (Ok(spec), Some(_)) = (std::env::var(ESTATE_DB_ENV), queue_path()) {
        if is_pg_spec(&spec) {
            wake_drain();
        }
    }
}

/// How often an idle drain thread looks at the queue by itself (leftovers a crash left, events another
/// process appended): a stat, nothing more, when there is nothing to do.
const IDLE_TICK: Duration = Duration::from_secs(60);

/// The drain thread: wait for a wake (or the idle tick), deliver the queue, and while the store is
/// unreachable retry after a doubling pause (1 s up to 60 s) that new events do not shorten. Everything
/// slow (DNS, TCP, authentication, SQL, lock waits) happens here and never on an emitting thread.
fn drain_loop(rx: std::sync::mpsc::Receiver<()>) {
    const MIN_SPACING: Duration = Duration::from_secs(1);
    let mut pause = MIN_SPACING;
    let mut last_attempt: Option<std::time::Instant> = None;
    loop {
        match rx.recv_timeout(IDLE_TICK) {
            Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
        }
        while rx.try_recv().is_ok() {}
        loop {
            if let Some(at) = last_attempt {
                let since = at.elapsed();
                if since < MIN_SPACING {
                    std::thread::sleep(MIN_SPACING - since);
                }
            }
            last_attempt = Some(std::time::Instant::now());
            // A panic in one pass (an unforeseen store error path) must not end delivery.
            let outcome = std::panic::catch_unwind(drain_queue_once).unwrap_or_else(|_| {
                eprintln!("{DEADLETTER_MARKER} the emit drain pass panicked; retrying");
                DrainOutcome::Unavailable
            });
            match outcome {
                DrainOutcome::Empty | DrainOutcome::Landed => {
                    pause = MIN_SPACING;
                    break;
                }
                DrainOutcome::Unavailable => {
                    std::thread::sleep(pause);
                    pause = (pause * 2).min(Duration::from_secs(60));
                    while rx.try_recv().is_ok() {}
                }
            }
        }
    }
}

/// What one delivery pass found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainOutcome {
    /// Nothing queued, or nothing this process may deliver (no queue, store not Postgres).
    Empty,
    /// Everything queued was delivered (or moved to the outbox as unreadable or refused).
    Landed,
    /// The store could not be opened or written; the queue is intact and will be retried.
    Unavailable,
}

/// Deliver the queue to the shared store once (see [`drain_with`]).
pub fn drain_queue_once() -> DrainOutcome {
    let Ok(spec) = std::env::var(ESTATE_DB_ENV) else {
        return DrainOutcome::Empty;
    };
    let Some(queue) = queue_path() else {
        return DrainOutcome::Empty;
    };
    if !is_pg_spec(&spec) {
        return DrainOutcome::Empty;
    }
    drain_with(&queue, &deadletter_path(), &mut || {
        open_store_any(Some(&spec))
    })
}

/// One delivery pass over the queue at `queue`, with `outbox` as the dead-letter file and `open` as the
/// way to reach the store. The pass owns the files it works on: it moves the queue aside by an atomic
/// rename to a name of its own (`<queue>.draining.<unique>`), and first finishes every such file an
/// interrupted pass left. Each record lands under its deterministic id, so a second pass over the same
/// records changes nothing. A record the store refused goes back onto the queue with its attempt count
/// raised (and to the outbox after [`MAX_STORE_ATTEMPTS`]); a line that is not a spool record, or not
/// UTF-8, goes to the outbox. The moved-aside file is removed only after EVERY leftover record has been
/// put back, so a failure to put one back keeps the file for the next pass instead of losing it. The pass
/// stops at the first store error, so a stall costs one timeout, not one per queued record.
pub fn drain_with(
    queue: &Path,
    outbox: &Path,
    open: &mut dyn FnMut() -> anyhow::Result<crate::AnyStore>,
) -> DrainOutcome {
    drain_with_probe(queue, outbox, open, &|store| {
        // A trivial read on the same store: if even that fails the store is away (an outage), whatever the failed write said.
        store
            .get_node(&synthetic_symbol(EVENT, "drain-probe"))
            .is_ok()
    })
}

/// [`drain_with`] with the liveness probe injected: `probe(store)` is true when the store still answers. A refused WRITE
/// counts as an attempt against its record only when the store is alive (the database said no to THIS record); a failure
/// while the store does not answer (a dropped connection, a pooler up with the database down) is an outage and leaves
/// every counter alone, so a flapping link can never dead-letter healthy records.
pub fn drain_with_probe(
    queue: &Path,
    outbox: &Path,
    open: &mut dyn FnMut() -> anyhow::Result<crate::AnyStore>,
    probe: &dyn Fn(&mut crate::AnyStore) -> bool,
) -> DrainOutcome {
    let _pass = PASS_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut landed_any = false;
    loop {
        // Leftovers of an interrupted pass first, then the live queue.
        let work = match next_draining(queue) {
            Some(f) => f,
            None => {
                let aside = queue.with_file_name(format!(
                    "{}{DRAINING_INFIX}{}",
                    queue
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(QUEUE_FILE),
                    new_event_id()
                ));
                let moved = {
                    let _g = lock_queue(queue);
                    match std::fs::metadata(queue) {
                        Ok(m) if m.len() > 0 => std::fs::rename(queue, &aside).is_ok(),
                        _ => false,
                    }
                };
                if !moved {
                    return if landed_any {
                        DrainOutcome::Landed
                    } else {
                        DrainOutcome::Empty
                    };
                }
                aside
            }
        };
        let mut store = match open() {
            Ok(s) => s,
            Err(e) => {
                eprintln!(
                    "{DEADLETTER_MARKER} the team store is unreachable; {} stays queued ({})",
                    work.display(),
                    redact_userinfo(&e.to_string())
                );
                return DrainOutcome::Unavailable;
            }
        };
        let report = match replay_outbox_with(&work, &mut store, true) {
            Ok(r) => r,
            Err(e) => {
                eprintln!(
                    "{DEADLETTER_MARKER} could not read {}: {}",
                    work.display(),
                    redact_userinfo(&e.to_string())
                );
                return DrainOutcome::Unavailable;
            }
        };
        let alive = !report
            .failed
            .iter()
            .any(|f| f.reason.starts_with("store write failed"))
            || probe(&mut store);
        // Put every leftover back FIRST; only if all of them are safe does the file go.
        let mut all_safe = true;
        let mut store_trouble = false;
        // A record that timed out goes back BEHIND the ones this pass did not reach, so the next pass tries those first: a statement
        // that keeps timing out cannot hold every later event behind it for the 24 passes it takes to spend its attempts.
        let failed = timeouts_last(&report.failed);
        {
            let _g = lock_queue(queue);
            for failure in failed {
                let was_write = failure.reason.starts_with("store write failed");
                let transient = failure.reason.starts_with("store ");
                let mut record = serde_json::from_str::<serde_json::Value>(&failure.line)
                    .unwrap_or_else(|_| serde_json::json!({"raw": failure.line}));
                // Structural (wicked-estate#764): the attempt follows the error KIND carried in the reason, not its text. An outage
                // (read-only interval, connection loss, serialization, deadlock) spends nothing; a statement timeout spends one
                // attempt per TIMEOUTS_PER_ATTEMPT; a refusal by a store that still answers its probe spends one.
                let attempted = attempt_spent(was_write, &failure.reason, alive, &mut record);
                let target = if transient {
                    store_trouble = true;
                    let attempts = record.get("attempts").and_then(|a| a.as_u64()).unwrap_or(0)
                        + u64::from(attempted);
                    if attempted {
                        record["attempts"] = serde_json::json!(attempts);
                    }
                    if attempts >= MAX_STORE_ATTEMPTS {
                        // A dead letter is no longer merely queued: a later replay keeps its markers and this reason.
                        record["queued"] = serde_json::Value::Bool(false);
                        record["deadletter_reason"] = serde_json::json!(format!(
                            "the team store refused it {attempts} times: {}",
                            redact_userinfo(&failure.reason)
                        ));
                        outbox
                    } else {
                        queue
                    }
                } else {
                    outbox
                };
                if append_record(target, &record).is_err() {
                    all_safe = false;
                }
            }
        }
        if !all_safe {
            // Some leftover could not be written back: keep the file, a later pass finishes it
            // (ids are deterministic, so what already landed lands once).
            return DrainOutcome::Unavailable;
        }
        let _ = std::fs::remove_file(&work);
        landed_any = true;
        if store_trouble {
            return DrainOutcome::Unavailable;
        }
    }
}

/// Whether a failed write spends one of a record's poison attempts (wicked-estate#764: by the error KIND carried in the reason, not its
/// text). An outage (read-only interval, connection loss, serialization, deadlock) spends nothing; a statement timeout spends one per
/// TIMEOUTS_PER_ATTEMPT but only while the store answers its probe (against one that does not, it is an outage); a refusal by a store
/// that still answers spends one.
fn attempt_spent(
    was_write: bool,
    reason: &str,
    alive: bool,
    record: &mut serde_json::Value,
) -> bool {
    use crate::store_failure::{classify, count_timeout, FailureClass};
    was_write
        && match classify(reason) {
            FailureClass::Outage => false,
            FailureClass::Timeout => alive && count_timeout(record),
            FailureClass::Refused => alive,
        }
}

/// The failures in the order they go back on the queue: a record that timed out behind the ones this pass did not reach, so the next
/// pass tries those first (a statement that keeps timing out cannot hold every later event behind it while its attempts are spent).
fn timeouts_last(failed: &[ReplayFailure]) -> Vec<&ReplayFailure> {
    let mut v: Vec<&ReplayFailure> = failed.iter().collect();
    v.sort_by_key(|f| {
        f.reason.starts_with("store write failed")
            && matches!(
                crate::store_failure::classify(&f.reason),
                crate::store_failure::FailureClass::Timeout
            )
    });
    v
}

/// The oldest moved-aside file an interrupted pass left beside `queue`, if any.
fn next_draining(queue: &Path) -> Option<PathBuf> {
    let dir = queue.parent().filter(|p| !p.as_os_str().is_empty())?;
    let name = queue.file_name()?.to_str()?;
    let prefix = format!("{name}{DRAINING_INFIX}");
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .map(|e| e.path())
        .collect();
    found.sort();
    found.into_iter().next()
}

/// [`redact_userinfo`] over every string of a JSON value (keys untouched), so a payload that carries a credential-bearing URL
/// is stored without it.
pub fn redact_json(v: &serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::String(t) => serde_json::Value::String(redact_userinfo(t)),
        serde_json::Value::Array(a) => {
            serde_json::Value::Array(a.iter().map(redact_json).collect())
        }
        serde_json::Value::Object(o) => {
            serde_json::Value::Object(o.iter().map(|(k, x)| (k.clone(), redact_json(x))).collect())
        }
        other => other.clone(),
    }
}

/// Redact the userinfo of every `scheme://user:password@host` URL inside `text` (`scheme://***@host`),
/// so a store spec that carries credentials is never printed to stderr or written into a spool
/// record's `deadletter_reason`. GREEDY on purpose: a raw password may contain `/`, `?` or `#`
/// (`postgres://u:p/a?s#s@h/db`), so the userinfo is taken up to the LAST `@` before the URL ends
/// (whitespace, a quote, `)` or `]` — characters no URL contains); over-redacting a rare `@` in a
/// path (`…/db@x` → `***@x`) is the safe failure. Text without a URL, or a URL without an `@`,
/// is unchanged.
pub fn redact_userinfo(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(scheme_end) = rest.find("://") {
        let (head, tail) = rest.split_at(scheme_end + 3);
        out.push_str(head);
        let url_end = tail
            .find(|c: char| matches!(c, '"' | '\'' | ')' | ']') || c.is_whitespace())
            .unwrap_or(tail.len());
        match tail[..url_end].rfind('@') {
            Some(at) => {
                out.push_str("***");
                rest = &tail[at..];
            }
            None => rest = tail,
        }
    }
    out.push_str(rest);
    out
}

/// (core#466 / F-RC2-031) Redact the FILESYSTEM PREFIXES that name a person or a machine from
/// text about to be persisted on the wire — a council seat's stderr/stdout/detail, a dead-seat
/// gate's summary: the operator's home → `<home>`; the worker home (`WICKED_WORKER_HOME`,
/// default `<home>/.wicked-worker`) → `<worker home>`; the process temp root
/// (`std::env::temp_dir()`) and the fixed system temp dirs (`/tmp`, `/private/tmp`, the macOS
/// `/var/folders` roots) → `<tmp>`; and OTHER users' home directories (`/Users/<name>`,
/// `/home/<name>`, `<drive>:\Users\<name>`) → `<home>`. Longest prefix first, so the worker home
/// wins over the home it lives under. A prefix matches only at a PATH START (not inside a word or
/// after another path token, so `<home>/tmp` is never re-redacted) and only up to a path boundary
/// (`/tmpfoo` is not `/tmp`); matching is separator- and ASCII-case-insensitive (Windows drive
/// paths arrive with either separator and any case) while everything after the prefix is kept as
/// written. A tilde-rooted string is left alone. Not redacted, by decision (DES-L3 §11 (3)): a
/// `--db` parent outside home and temp — this crate holds no db path and no setter is added
/// until a journey shows the need. Compose with [`redact_userinfo`] for URL credentials.
pub fn redact_paths(text: &str) -> String {
    let mut prefixes: Vec<(String, &'static str)> = Vec::new();
    if let Ok(worker) = crate::spawn::worker_home_base() {
        prefixes.push((worker.to_string_lossy().into_owned(), "<worker home>"));
    }
    if let Some(home) = home_dir() {
        prefixes.push((home.to_string_lossy().into_owned(), "<home>"));
    }
    prefixes.push((std::env::temp_dir().to_string_lossy().into_owned(), "<tmp>"));
    for lit in [
        "/private/var/folders",
        "/var/folders",
        "/private/tmp",
        "/tmp",
    ] {
        prefixes.push((lit.to_string(), "<tmp>"));
    }
    redact_prefixes(text, &prefixes)
}

/// [`redact_paths`] over an explicit prefix table (the testable core): replaces each `(prefix,
/// token)` — longest prefix first — then the other-users' home shapes.
fn redact_prefixes(text: &str, prefixes: &[(String, &str)]) -> String {
    let mut table: Vec<(String, &str)> = prefixes
        .iter()
        .map(|(p, t)| (normalize_path(p.trim_end_matches(['/', '\\'])), *t))
        .filter(|(p, _)| !p.is_empty() && p != "/")
        .collect();
    table.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
    table.dedup_by(|a, b| a.0 == b.0);
    let mut out = text.to_string();
    for (prefix, token) in &table {
        out = replace_path_prefix(&out, prefix, token);
    }
    redact_user_dirs(&out)
}

/// Byte-length-preserving matching form: `\` → `/`, ASCII lowercased (both 1:1 on bytes, so an
/// offset found in the normalized copy indexes the original).
fn normalize_path(s: &str) -> String {
    s.replace('\\', "/").to_ascii_lowercase()
}

/// A byte that continues a path token — the prefix must not be preceded by one (`x/tmp`,
/// `<home>/tmp`) so an already-redacted or embedded segment is never matched again.
fn continues_path(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'/' | b'\\' | b'.' | b'_' | b'-' | b'>' | b'~' | b'%' | b'$'
        )
}

/// A byte that continues a path COMPONENT — the prefix must end before one (`/tmpfoo` ≠ `/tmp`).
fn continues_component(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
}

fn replace_path_prefix(text: &str, prefix_norm: &str, token: &str) -> String {
    let hay = normalize_path(text);
    let hb = hay.as_bytes();
    let mut out = String::with_capacity(text.len());
    let (mut i, mut last) = (0usize, 0usize);
    while let Some(pos) = hay[i..].find(prefix_norm) {
        let start = i + pos;
        let end = start + prefix_norm.len();
        // A path start — or a `file://` URL body (Node ESM stack frames: `file:///Users/…`).
        let before_ok =
            start == 0 || !continues_path(hb[start - 1]) || hay[..start].ends_with("file://");
        let after_ok = end == hb.len() || !continues_component(hb[end]);
        if before_ok && after_ok && text.is_char_boundary(start) && text.is_char_boundary(end) {
            out.push_str(&text[last..start]);
            out.push_str(token);
            last = end;
            i = end;
        } else {
            i = start + 1;
            while !hay.is_char_boundary(i) {
                i += 1;
            }
        }
    }
    out.push_str(&text[last..]);
    out
}

/// `/Users/<name>`, `/home/<name>`, `<drive>:/Users/<name>` (either separator, any case) →
/// `<home>` — another user's directory is as identifying as the operator's own.
fn redact_user_dirs(text: &str) -> String {
    let hay = normalize_path(text);
    let hb = hay.as_bytes();
    let mut out = String::with_capacity(text.len());
    let (mut i, mut last) = (0usize, 0usize);
    while i < hb.len() {
        if !hay.is_char_boundary(i) {
            i += 1;
            continue;
        }
        let marker = ["/users/", "/home/"]
            .into_iter()
            .find(|m| hay[i..].starts_with(m));
        if let Some(m) = marker {
            // A drive letter may precede (`c:/users/`): swallow it with the marker.
            let mut start = i;
            if i >= 2 && hb[i - 1] == b':' && hb[i - 2].is_ascii_alphabetic() {
                start = i - 2;
            }
            let before_ok =
                start == 0 || !continues_path(hb[start - 1]) || hay[..start].ends_with("file://");
            let name_start = i + m.len();
            let mut name_end = name_start;
            while name_end < hb.len() && (continues_component(hb[name_end]) || hb[name_end] >= 0x80)
            {
                name_end += 1;
            }
            if before_ok && name_end > name_start && text.is_char_boundary(name_end) {
                out.push_str(&text[last..start]);
                out.push_str("<home>");
                last = name_end;
                i = name_end;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&text[last..]);
    out
}

/// Resolve the home directory cross-platform without external deps: `HOME` (unix) or `USERPROFILE`
/// (Windows).
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// Resolve the outbox spool path (core#749): the [`DEADLETTER_ENV`] override if set; else
/// `<state home>/wicked-apps/emit-outbox.ndjson` where the state home is the directory of the
/// file-path store [`ESTATE_DB_ENV`] names (the daemon's state home is the directory of its
/// `--db`, the current directory for a bare file name — the same reading as the engine's
/// `operational_home_of_db`; a URL spec or `:memory:` names none); else a process-scoped
/// `<temp dir>/wicked-apps-emit-outbox-<pid>.ndjson`. Never the host-shared file under HOME: a
/// store-less process's dead letters belong to that process, not to every daemon on the host.
pub fn deadletter_path() -> PathBuf {
    if let Some(p) = std::env::var_os(DEADLETTER_ENV) {
        return PathBuf::from(p);
    }
    if let Some(home) = state_home() {
        return home.join("wicked-apps").join(OUTBOX_FILE);
    }
    std::env::temp_dir().join(format!(
        "wicked-apps-emit-outbox-{}.ndjson",
        std::process::id()
    ))
}

/// The state home this process has, when it has one: the directory of the FILE the store spec
/// in [`ESTATE_DB_ENV`] names, spelled absolute (a bare file name or a relative parent resolves
/// against the current directory — the engine's `operational_home_of_db` reads `--db` the same
/// way). A URL spec (`postgres://…`), `:memory:` or an empty value is none.
fn state_home() -> Option<PathBuf> {
    let spec = std::env::var(ESTATE_DB_ENV).ok()?;
    if spec.is_empty() || spec == ":memory:" || spec.contains("://") {
        return None;
    }
    let parent = Path::new(&spec).parent()?;
    if parent.as_os_str().is_empty() {
        std::env::current_dir().ok()
    } else if parent.is_absolute() {
        Some(parent.to_path_buf())
    } else {
        std::env::current_dir().ok().map(|cwd| cwd.join(parent))
    }
}

/// TEST-SUPPORT — never call from runtime code. Redirects the outbox spool to one per-process
/// temp file for the REST of the process, so a test suite that trips a fire-and-forget emission
/// (a gate transition, conformance recording, a rule-lifecycle event) can never append junk to
/// a real spool — historically the operator's `<home>/.something-wicked/wicked-apps/emit-outbox.ndjson`
/// replay queue (core#311), since core#749 the daemon's own state-home outbox.
///
/// One shared helper instead of a copy per test binary. Idempotent (`Once`) and deliberately
/// NEVER unset: an unset window would leak a parallel test's emission to the real spool (the
/// per-test set/remove pattern had exactly that race). Returns the armed spool path — every
/// caller in the same process gets the same file. Spawned subprocesses (e.g. the real
/// `wicked-core` binary under `CARGO_BIN_EXE_*`) inherit the env var, so arming the test process
/// covers its children. Tests that assert spool CONTENTS under their own path must live in a
/// binary that manages [`DEADLETTER_ENV`] itself and must not call this.
///
/// This only sets the already-honored [`DEADLETTER_ENV`] override, and only in processes that
/// opt in; the DEFAULT runtime resolution ([`deadletter_path`]) is untouched.
///
/// Also arms [`crate::spawn::hermetic_test_worker_home`] — the worker-config-home override is the
/// same test-hygiene guarantee for the engine's ACP spawn path (a real start re-sanitizes the
/// resolved worker home, which must never be the operator's real `~/.wicked-worker/claude`), and
/// riding here means every existing pre-main arming block covers both without edits.
pub fn hermetic_test_spool() -> PathBuf {
    crate::spawn::hermetic_test_worker_home();
    static ARMED: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    ARMED
        .get_or_init(|| {
            let path = std::env::temp_dir().join(format!(
                "wicked-apps-test-outbox-{}.ndjson",
                std::process::id()
            ));
            // SAFETY: process-global env write, serialized by `OnceLock` and never removed
            // afterwards, so there is no read-during-unset window to race.
            unsafe { std::env::set_var(DEADLETTER_ENV, &path) };
            path
        })
        .clone()
}

/// Append one NDJSON line for `event` to the outbox spool, writing the loud [`DEADLETTER_MARKER`]
/// lines to stderr. Used whenever the event could not be written to the shared store.
fn spool(event: &EmitEvent, reason: &str) {
    let _ = spool_to(&deadletter_path(), event, reason, serde_json::Map::new());
}

/// THE spool writer (one mechanism): announce `event` on stderr with the loud
/// [`DEADLETTER_MARKER`], then append its outbox record ([`EmitEvent::spool_record`] — the envelope,
/// `deadletter_reason`, `ts`, `pid`, `origin`) plus the caller's `extra` fields as ONE NDJSON line
/// to the outbox at `path`, creating parent dirs as needed. The engine's own outbox
/// (`emit-outbox.ndjson`) and the team outbox (DES-TEAMING-002 §4.1, `team-outbox.ndjson`, whose
/// lines add the idempotency key, run and owner) both write through here, so a dead letter reads
/// the same whichever seam spooled it. An `extra` key never overwrites an envelope field.
pub fn spool_to(
    path: &Path,
    event: &EmitEvent,
    reason: &str,
    extra: serde_json::Map<String, serde_json::Value>,
) -> std::io::Result<()> {
    eprintln!(
        "{DEADLETTER_MARKER} event `{}` not stored ({reason}); spooling to outbox",
        event.event_type
    );
    let mut record = event.spool_record(reason);
    if let serde_json::Value::Object(map) = &mut record {
        for (k, v) in extra {
            map.entry(k).or_insert(v);
        }
    }
    match append_record(path, &record) {
        Ok(()) => {
            eprintln!(
                "{DEADLETTER_MARKER} spooled `{}` to {}",
                event.event_type,
                path.display()
            );
            Ok(())
        }
        Err(e) => {
            eprintln!(
                "{DEADLETTER_MARKER} FAILED to spool `{}` to outbox: {e}",
                event.event_type
            );
            Err(e)
        }
    }
}

/// Append `record` as one NDJSON line to the outbox at `path`, creating parent dirs as needed. The
/// line is written with ONE `write_all` of the line plus its newline, so a concurrent appender in
/// another process can interleave whole lines but never split one.
pub fn append_record(path: &Path, record: &serde_json::Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let mut line = serde_json::to_string(record)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    line.push('\n');
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    f.write_all(line.as_bytes())
}

// ─────────────────────────────────────────────────────────────────────────────
// The read side and the drain (wicked-crew#495 / F-022): count what landed, replay what did not.
// ─────────────────────────────────────────────────────────────────────────────

/// EVENT nodes on `store` — the read side of this seam. wicked-crew's `/diagnostics` reports this
/// at boot and live (`records.total` / `records.sinceBoot`) so an operator can see governance
/// evidence LANDING rather than infer it from the absence of dead letters. `GraphRead` has no
/// count primitive, so this loads the event nodes; the governance store is small (thousands, not
/// millions) and the caller caches.
pub fn count_events(store: &dyn GraphRead) -> anyhow::Result<usize> {
    // A count, never the payloads (a shared store holds the whole team's events).
    Ok(store.count_symbols(&SymbolQuery {
        kinds: vec![NodeKind::Other(EVENT.to_string())],
        ..Default::default()
    })?)
}

/// The outcome of [`copy_events`]: EVENT nodes read from the source, the ones the target already
/// held (same id), the ones written (or, on a dry run, the ones that WOULD be written), and the
/// per-`event_type` counts so an operator can compare source and target.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CopyReport {
    pub read: usize,
    pub already_present: usize,
    pub copied: usize,
    pub dry_run: bool,
    /// `event_type` -> (read, copied-or-would-copy).
    pub by_type: std::collections::BTreeMap<String, (usize, usize)>,
    /// Nodes whose id the target holds for a DIFFERENT event (two pre-tag stores that collided on
    /// `<nanos>-<pid>-<seq>`): copied under a derived id so neither is lost, counted here. Included in
    /// `copied` (or `would copy` on a dry run).
    #[serde(default)]
    pub renamed: usize,
    /// Nodes whose write failed, as `(id, reason)`; the rest still landed.
    pub failed: Vec<(String, String)>,
}

/// Copy every EVENT node of `from` onto `to` KEEPING ITS ID (crew#2155: the local governance store
/// moves to the team store). IDEMPOTENT and resumable: a node whose id the target already holds is
/// skipped, so a second run lands only what is missing and a run cut short by a lost connection is
/// finished by running it again. Never deletes or changes the source. `dry_run` reads both sides and
/// writes nothing. Each node is its own autocommit upsert (the `GraphStore` trait has no rollback, so
/// a failed write cannot poison the next), and a failed write is reported, not fatal.
pub fn copy_events(
    from: &dyn GraphRead,
    to: &mut dyn GraphStore,
    dry_run: bool,
) -> anyhow::Result<CopyReport> {
    let nodes = from.find_symbols(&SymbolQuery {
        kinds: vec![NodeKind::Other(EVENT.to_string())],
        ..Default::default()
    })?;
    let mut report = CopyReport {
        dry_run,
        ..Default::default()
    };
    for node in nodes {
        report.read += 1;
        let event_type = node
            .metadata
            .get("event_type")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let entry = report.by_type.entry(event_type).or_insert((0, 0));
        entry.0 += 1;
        let mut node = node;
        let held = to.get_node(&node.symbol).map_err(|e| {
            anyhow::anyhow!("{}", redact_userinfo(&format!("store read failed: {e}")))
        })?;
        if let Some(existing) = held {
            if same_event(&existing.metadata, &node.metadata) {
                report.already_present += 1;
                continue;
            }
            // Same id, different event: two stores written before live ids carried a process tag can
            // collide across hosts. Keep both: this one lands under an id derived from its content.
            let digest = Sha256::digest(
                serde_json::to_string(&node.metadata)
                    .unwrap_or_default()
                    .as_bytes(),
            );
            let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
            let old_id = node
                .location
                .file
                .split_once('/')
                .map_or("", |x| x.1)
                .to_string();
            let new_id = format!("{old_id}-dup-{hex}");
            node.symbol = synthetic_symbol(EVENT, &new_id);
            node.location = Location::new(format!("{EVENT}/{new_id}"), Span::ZERO);
            let dup_held = to.get_node(&node.symbol).map_err(|e| {
                anyhow::anyhow!("{}", redact_userinfo(&format!("store read failed: {e}")))
            })?;
            if dup_held.is_some() {
                report.already_present += 1;
                continue;
            }
            report.renamed += 1;
        }
        if dry_run {
            entry.1 += 1;
            report.copied += 1;
            continue;
        }
        match to.upsert_nodes(std::slice::from_ref(&node)) {
            Ok(()) => {
                entry.1 += 1;
                report.copied += 1;
            }
            Err(e) => report.failed.push((
                node.location.file.to_string(),
                redact_userinfo(&e.to_string()),
            )),
        }
    }
    Ok(report)
}

/// Whether two EVENT nodes' metadata describe the same emitted event: the identity fields and the payload,
/// compared as the stored JSON text. A store that normalizes the jsonb it keeps (key order is irrelevant to
/// `serde_json`'s sorted maps) does not make an identical event look like a collision.
fn same_event(a: &crate::Metadata, b: &crate::Metadata) -> bool {
    [
        "event_type",
        "domain",
        "subdomain",
        "ts_nanos",
        "seq",
        "payload",
    ]
    .iter()
    .all(|k| a.get(*k) == b.get(*k))
}

/// One entry of an outbox that did not land on replay — the ORIGINAL line verbatim (so the caller
/// can keep it dead-lettered without re-serializing) and why.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReplayFailure {
    pub line: String,
    pub reason: String,
}

/// The outcome of [`replay_outbox`]: non-empty lines read, entries newly written as EVENT nodes,
/// entries an earlier replay had ALREADY landed (their deterministic id was on the store — the
/// re-replay is a no-op), and the entries that did not land (torn lines, records that are not spool
/// records, store write errors).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReplayReport {
    pub read: usize,
    pub replayed: usize,
    #[serde(default)]
    pub already_present: usize,
    pub failed: Vec<ReplayFailure>,
}

/// The deterministic id of a replayed spool line: its original stamp (`ts` millis → nanos; `0`
/// when the record carried none — never the replay clock, which would make the id differ per run)
/// plus the first 16 hex chars of the SHA-256 of the line VERBATIM. The same line replayed twice —
/// a second CLI run on an archive, or the "engine threw → outbox restored whole → run again" path —
/// therefore resolves to the same node id, and `upsert_nodes` makes the second landing a no-op.
fn replay_id(line: &str, ts_nanos: u64) -> String {
    let digest = Sha256::digest(line.as_bytes());
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        hex.push_str(&format!("{byte:02x}"));
    }
    format!("{ts_nanos:020}-replay-{hex}")
}

/// A spool line parsed back: the envelope, the original spool stamp (`ts` in millis) if the
/// record carried one, and the provenance fields the replayed node keeps.
struct SpoolLine {
    event: EmitEvent,
    event_id: Option<String>,
    /// The record was written by the team queue (an ordinary event on its way to the store), not spooled
    /// as a dead letter.
    queued: bool,
    ts_millis: Option<u64>,
    reason: Option<String>,
    origin: Option<String>,
}

/// Parse one NDJSON spool line (the shape [`EmitEvent::spool_record`] writes — with or without
/// the `ts`/`pid`/`origin` stamps older engines did not write). Strict on the envelope: a record
/// missing `type`/`domain`/`subdomain` strings or a `payload` object is not an event and is
/// refused with the reason, never guessed at.
fn parse_spool_line(line: &str) -> Result<SpoolLine, String> {
    let v: serde_json::Value =
        serde_json::from_str(line).map_err(|e| format!("not a JSON spool record: {e}"))?;
    let obj = v
        .as_object()
        .ok_or_else(|| "spool record is not a JSON object".to_string())?;
    let str_field = |k: &str| -> Result<String, String> {
        obj.get(k)
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| format!("spool record has no `{k}` string"))
    };
    let event_type = str_field("type")?;
    let domain = str_field("domain")?;
    let subdomain = str_field("subdomain")?;
    let payload = obj
        .get("payload")
        .filter(|p| p.is_object())
        .cloned()
        .ok_or_else(|| "spool record has no `payload` object".to_string())?;
    Ok(SpoolLine {
        event: EmitEvent::new(event_type, domain, subdomain, payload),
        event_id: obj
            .get("event_id")
            .and_then(|e| e.as_str())
            .filter(|e| !e.is_empty())
            .map(str::to_owned),
        queued: obj.get("queued").and_then(|q| q.as_bool()) == Some(true),
        ts_millis: obj.get("ts").and_then(|t| t.as_u64()),
        reason: obj
            .get("deadletter_reason")
            .and_then(|r| r.as_str())
            .map(str::to_owned),
        origin: obj
            .get("origin")
            .and_then(|o| o.as_str())
            .map(str::to_owned),
    })
}

/// Replay every record in the outbox at `path` onto `store` as the EVENT node it should have
/// been. IDEMPOTENT: the node id is derived from the spool line's content and original stamp
/// ([`replay_id`]), so replaying the same file — or the same line — twice lands nothing twice;
/// lines already on the store are counted as `already_present` (the upsert still runs, so a record
/// a previous replay left half-written is completed rather than skipped). A record's original `ts`
/// (millis) — when it carries one — becomes the node's `ts_nanos` and the id prefix, so the store's
/// id-ordered scan stays chronological; a record without a stamp keeps `ts_nanos: 0` (unknown, not
/// invented) and lands at the front of that order — and, being content-addressed with no stamp to
/// tell them apart, BYTE-IDENTICAL unstamped lines (two pre-stamp dead letters of the same event)
/// share one id and land once; the second is reported `already_present`. Stamped lines never
/// conflate unless their `ts` and content both match. Every replayed node keeps its provenance:
/// `replayed: true`, `replayed_at_ms`, the `deadletter_reason` it was spooled with, and `spooled_by`
/// (the origin) when present. Each record is written on its OWN autocommit statement — no shared
/// write batch — so a failed record leaves no open transaction for the next one to commit into,
/// and the deterministic id lets the next replay repair it. Failures are REPORTED, never re-spooled
/// here (the caller owns the live outbox and decides what to append back); one bad line never stops
/// the rest. Streams the file line by line — never the whole outbox in memory (a host-wide outbox
/// once reached 227 MB); an I/O error mid-file surfaces as the `Err`. The caller is expected to have
/// moved the live outbox aside first so a concurrent emitter's appends are not read half-written.
pub fn replay_outbox(path: &Path, store: &mut dyn GraphStore) -> std::io::Result<ReplayReport> {
    replay_outbox_with(path, store, false)
}

/// [`replay_outbox`], optionally stopping at the first STORE error (`stop_on_store_error`, the queue drain's
/// mode): the record that failed is reported with `store write failed` / `store read failed`, and every record
/// after it is reported unattempted (`store not attempted`, its line verbatim), so a store that stalls costs
/// one timeout rather than one per record. A line that is not valid UTF-8 is a failed line like a torn one
/// (its bytes cannot be kept verbatim; the lossy text is), never an error that wedges the whole file.
pub fn replay_outbox_with(
    path: &Path,
    store: &mut dyn GraphStore,
    stop_on_store_error: bool,
) -> std::io::Result<ReplayReport> {
    let mut reader = BufReader::new(std::fs::File::open(path)?);
    let mut report = ReplayReport::default();
    let mut stopped = false;
    let mut buf: Vec<u8> = Vec::new();
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf)? == 0 {
            break;
        }
        let (line, utf8_ok) = match std::str::from_utf8(&buf) {
            Ok(t) => (t.trim_end_matches(['\n', '\r']).to_string(), true),
            Err(_) => (
                String::from_utf8_lossy(&buf)
                    .trim_end_matches(['\n', '\r'])
                    .to_string(),
                false,
            ),
        };
        if line.trim().is_empty() {
            continue;
        }
        report.read += 1;
        if !utf8_ok {
            report.failed.push(ReplayFailure {
                line,
                reason: "not valid UTF-8".to_string(),
            });
            continue;
        }
        if stopped {
            report.failed.push(ReplayFailure {
                line,
                reason: "store not attempted: an earlier record failed".to_string(),
            });
            continue;
        }
        let parsed = match parse_spool_line(&line) {
            Ok(p) => p,
            Err(reason) => {
                report.failed.push(ReplayFailure { line, reason });
                continue;
            }
        };
        let ts = parsed
            .ts_millis
            .map(|ms| ms.saturating_mul(1_000_000))
            .unwrap_or(0);
        // A record with an `event_id` keeps the identity it was emitted under (the id a direct write
        // would have used); an older record, with none, is content-addressed as before.
        let id = match (&parsed.event_id, parsed.ts_millis) {
            (Some(eid), Some(ms)) => team_event_id(ms, eid),
            _ => replay_id(&line, ts),
        };
        let symbol = synthetic_symbol(EVENT, &id);
        let existed = match store.get_node(&symbol) {
            Ok(found) => found.is_some(),
            Err(e) => {
                report.failed.push(ReplayFailure {
                    line,
                    reason: redact_userinfo(&format!("store read failed: {e}")),
                });
                stopped = stop_on_store_error;
                continue;
            }
        };
        let mut node = node_with_id(&parsed.event, id, ts, 0);
        // A record that was merely QUEUED (never a dead letter) is stored as the direct write would have
        // stored it: no replay markers, so nothing that counts replays sees an ordinary event as one.
        if !parsed.queued {
            node.metadata
                .insert("replayed".to_string(), serde_json::Value::Bool(true));
            node.metadata.insert(
                "replayed_at_ms".to_string(),
                serde_json::json!(now_millis()),
            );
            // A LEGACY line (written before the open-failure reason was redacted) can carry a
            // credentialed URL in its reason; it must not become durable store metadata. The line
            // itself stays verbatim in `ReplayFailure` — the caller needs it byte-exact.
            if let Some(reason) = parsed.reason {
                node.metadata.insert(
                    "deadletter_reason".to_string(),
                    serde_json::Value::String(redact_userinfo(&reason)),
                );
            }
        }
        if let Some(origin) = parsed.origin {
            node.metadata.insert(
                "spooled_by".to_string(),
                serde_json::Value::String(redact_userinfo(&origin)),
            );
        }
        // One autocommit upsert per record — deliberately NOT `write_event_node`'s batch: the
        // `GraphStore` trait has no rollback, so a batch left open by a failed record would be
        // committed by the next record's `commit_batch`.
        match store.upsert_nodes(&[node]) {
            Ok(()) if existed => report.already_present += 1,
            Ok(()) => report.replayed += 1,
            Err(e) => {
                report.failed.push(ReplayFailure {
                    line,
                    reason: redact_userinfo(&format!("store write failed: {e}")),
                });
                stopped = stop_on_store_error;
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::{
        count_events, deadletter_path, emit_event, emit_event_to, redact_userinfo, replay_id,
        replay_outbox, EmitEvent, DEADLETTER_ENV, ORIGIN_ENV,
    };
    use crate::{GraphRead, NodeKind, SqliteStore, ESTATE_DB_ENV, EVENT, EV_POLICY_EVALUATED};
    use std::sync::{Mutex, MutexGuard};
    use wicked_estate_core::{GraphWrite, SymbolQuery};

    // `emit_event` reads process-global env vars; serialize the env-mutating tests.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn lock_env() -> MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn read_lines(path: &std::path::Path) -> Vec<serde_json::Value> {
        let body = std::fs::read_to_string(path).expect("spool file must exist");
        body.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("each spool line must be valid JSON"))
            .collect()
    }

    /// `emit_event_to` writes the event as an `EVENT` node on the SAME store, queryable by kind,
    /// payload intact — and no subprocess. Falsifier: a write that lands no event node → empty
    /// `find_symbols` → fail.
    #[test]
    fn emit_event_to_writes_an_event_node() {
        let mut store = SqliteStore::in_memory().expect("open in-memory estate store");
        let ev = EmitEvent::new(
            EV_POLICY_EVALUATED,
            "wicked-governance",
            "governance.evaluation",
            serde_json::json!({ "claim_id": "c1", "decision": "allow" }),
        );
        assert!(
            emit_event_to(&mut store, &ev),
            "store-backed emit must report stored"
        );

        let nodes = store
            .find_symbols(&SymbolQuery {
                kinds: vec![NodeKind::Other(EVENT.to_string())],
                ..Default::default()
            })
            .expect("find_symbols ok");
        assert_eq!(nodes.len(), 1, "exactly one event node must be written");
        let n = &nodes[0];
        assert_eq!(n.metadata.get("event_type").unwrap(), EV_POLICY_EVALUATED);
        assert_eq!(n.metadata.get("domain").unwrap(), "wicked-governance");
        assert_eq!(n.metadata.get("payload").unwrap()["claim_id"], "c1");
        assert!(
            n.metadata.get("ts_nanos").unwrap().is_u64(),
            "ts_nanos must be a u64 for chronological ordering"
        );
    }

    /// With no shared store configured, `emit_event` appends a parseable NDJSON line to the outbox
    /// (and never spawns a subprocess). Falsifier: nothing spooled → `read_lines` empty → fail.
    #[test]
    fn emit_event_without_store_spools_to_outbox() {
        let _guard = lock_env();
        let dir = std::env::temp_dir().join(format!("wicked-apps-emit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let spool = dir.join("emit-outbox.ndjson");
        let _ = std::fs::remove_file(&spool);

        // SAFETY: env access is serialized by ENV_LOCK; vars are restored before unlock.
        unsafe {
            std::env::set_var(DEADLETTER_ENV, &spool);
            std::env::remove_var(ESTATE_DB_ENV);
        }

        let ev = EmitEvent::new(
            EV_POLICY_EVALUATED,
            "wicked-governance",
            "governance.evaluation",
            serde_json::json!({ "claim_id": "c1" }),
        );
        let stored = emit_event(&ev);

        let lines = read_lines(&spool);

        unsafe {
            std::env::remove_var(DEADLETTER_ENV);
        }
        let _ = std::fs::remove_file(&spool);

        assert!(!stored, "no WICKED_ESTATE_DB ⇒ spooled, not stored");
        assert_eq!(lines.len(), 1, "exactly one NDJSON line must be spooled");
        assert_eq!(lines[0]["type"], EV_POLICY_EVALUATED);
        assert!(
            lines[0]["deadletter_reason"].is_string(),
            "the spooled record records why it was not stored"
        );
    }

    /// The default outbox path (core#749): no store and no override -> a pid-named file under
    /// the temp dir, never the legacy host-shared file under HOME; a file-path store -> that
    /// store's state home; a URL / `:memory:` store -> the temp file again; the override wins.
    /// Never a hardcoded `~`.
    #[test]
    fn default_outbox_path_is_never_under_home() {
        let _guard = lock_env();
        let prior_db = std::env::var_os(ESTATE_DB_ENV);
        unsafe {
            std::env::remove_var(DEADLETTER_ENV);
            std::env::remove_var(ESTATE_DB_ENV);
        }
        let legacy = super::home_dir()
            .expect("HOME or USERPROFILE")
            .join(".something-wicked")
            .join("wicked-apps")
            .join("emit-outbox.ndjson");
        // No store, no override: a PROCESS-SCOPED temp file (the pid in its name), never the
        // host-shared file under HOME (core#749). (On Windows the temp dir itself sits under the
        // profile, so the pin is "not the legacy file" + "under the temp dir", not "not under
        // home".)
        let p = deadletter_path();
        assert_ne!(p, legacy, "the legacy HOME-shared spool is gone");
        assert!(p.starts_with(std::env::temp_dir()), "{}", p.display());
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(
            name,
            format!("wicked-apps-emit-outbox-{}.ndjson", std::process::id()),
            "{name}"
        );
        // Expanded, not a literal `~` shorthand. (`is_absolute`, not "no `~` anywhere": a
        // Windows temp dir carries 8.3 short names like `RUNNER~1`.)
        assert!(p.is_absolute(), "expanded, not literal ~: {}", p.display());
        // A file-path store: the spool lives in that store's state home.
        let state = std::env::temp_dir().join("wicked-apps-state-home-749");
        unsafe {
            std::env::set_var(ESTATE_DB_ENV, state.join("core.db"));
        }
        assert_eq!(
            deadletter_path(),
            state.join("wicked-apps").join(super::OUTBOX_FILE)
        );
        // A bare file name is a store in the current directory: its state home is the cwd.
        unsafe {
            std::env::set_var(ESTATE_DB_ENV, "core.db");
        }
        assert_eq!(
            deadletter_path(),
            std::env::current_dir()
                .unwrap()
                .join("wicked-apps")
                .join(super::OUTBOX_FILE)
        );
        // A URL store names no directory: back to the process-scoped temp file.
        unsafe {
            std::env::set_var(ESTATE_DB_ENV, "postgres://u:p@h/db");
        }
        assert!(deadletter_path().starts_with(std::env::temp_dir()));
        unsafe {
            std::env::set_var(ESTATE_DB_ENV, ":memory:");
        }
        assert!(deadletter_path().starts_with(std::env::temp_dir()));
        // The override still wins over everything.
        unsafe {
            std::env::set_var(DEADLETTER_ENV, state.join("override.ndjson"));
        }
        assert_eq!(deadletter_path(), state.join("override.ndjson"));
        unsafe {
            std::env::remove_var(DEADLETTER_ENV);
            match prior_db {
                Some(v) => std::env::set_var(ESTATE_DB_ENV, v),
                None => std::env::remove_var(ESTATE_DB_ENV),
            }
        }
    }

    /// Every spooled record is stamped with WHEN and BY WHOM (crew#495 / F-022): `ts` (epoch
    /// millis), `pid`, and `origin` exactly as the launcher exported it — absent when it did not.
    /// Falsifier: an unstamped record (the pre-fix shape, whose replay order was unrecoverable).
    #[test]
    fn spooled_records_carry_ts_pid_and_origin() {
        let _guard = lock_env();
        let dir = std::env::temp_dir().join(format!("wicked-apps-stamp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let spool = dir.join("emit-outbox.ndjson");
        let _ = std::fs::remove_file(&spool);
        unsafe {
            std::env::set_var(DEADLETTER_ENV, &spool);
            std::env::remove_var(ESTATE_DB_ENV);
            std::env::set_var(
                ORIGIN_ENV,
                "wicked-crew@0.7.28 serve pid=4242 port=7701 db=/s/core.db",
            );
        }
        let ev = EmitEvent::new(
            EV_POLICY_EVALUATED,
            "wicked-governance",
            "governance.evaluation",
            serde_json::json!({ "claim_id": "c1" }),
        );
        let before = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        assert!(!emit_event(&ev), "no store ⇒ spooled");
        unsafe {
            std::env::remove_var(ORIGIN_ENV);
        }
        assert!(
            !emit_event(&ev),
            "no store ⇒ spooled (second record, no origin)"
        );
        let lines = read_lines(&spool);
        unsafe {
            std::env::remove_var(DEADLETTER_ENV);
        }
        let _ = std::fs::remove_file(&spool);

        assert_eq!(lines.len(), 2);
        let ts = lines[0]["ts"].as_u64().expect("ts is a u64 (epoch millis)");
        assert!(
            ts >= before && ts < before + 60_000,
            "ts {ts} is not 'now' ({before})"
        );
        assert_eq!(
            lines[0]["pid"].as_u64(),
            Some(u64::from(std::process::id()))
        );
        assert_eq!(
            lines[0]["origin"],
            "wicked-crew@0.7.28 serve pid=4242 port=7701 db=/s/core.db"
        );
        assert!(
            lines[1].get("origin").is_none(),
            "no launcher origin ⇒ no `origin` key, never an invented one"
        );
        assert!(lines[1]["ts"].is_u64());
    }

    /// The drain (crew#495): replaying an outbox lands each valid record as an EVENT node with its
    /// ORIGINAL `ts` restored (chronological id order survives), keeps its dead-letter provenance,
    /// counts through `count_events`, and reports torn / non-record lines VERBATIM instead of
    /// stopping. Falsifier: a torn line that aborts the replay, or a replayed node stamped at
    /// replay time when the record carried its own time.
    #[test]
    fn replay_outbox_lands_records_and_reports_torn_lines() {
        let dir = std::env::temp_dir().join(format!("wicked-apps-replay-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let outbox = dir.join("emit-outbox.ndjson");
        let stamped = serde_json::json!({
            "type": "wicked.crew.phase.transitioned",
            "domain": "wicked-crew",
            "subdomain": "crew.phase",
            "payload": { "run": "r1" },
            "deadletter_reason": "no shared store (WICKED_ESTATE_DB unset)",
            "ts": 1_757_500_000_000u64,
            "pid": 4242,
            "origin": "wicked-crew@0.7.28 serve pid=4242 db=/s/core.db"
        });
        let unstamped = serde_json::json!({
            "type": EV_POLICY_EVALUATED,
            "domain": "wicked-governance",
            "subdomain": "governance.evaluation",
            "payload": { "claim_id": "c1" },
            "deadletter_reason": "store write failed: locked"
        });
        let torn = r#"{"type":"wicked.crew.phase.transitioned","domain":"wicked-c"#;
        let not_a_record = r#"{"hello":"world"}"#;
        std::fs::write(
            &outbox,
            format!("{stamped}\n{unstamped}\n\n{torn}\n{not_a_record}\n"),
        )
        .unwrap();

        let mut store = SqliteStore::in_memory().expect("open in-memory estate store");
        assert_eq!(count_events(&store).unwrap(), 0);
        let report = replay_outbox(&outbox, &mut store).expect("outbox readable");
        let _ = std::fs::remove_file(&outbox);

        assert_eq!(report.read, 4, "blank lines are not entries");
        assert_eq!(report.replayed, 2);
        assert_eq!(report.failed.len(), 2);
        assert_eq!(report.failed[0].line, torn);
        assert!(report.failed[0].reason.contains("not a JSON spool record"));
        assert_eq!(report.failed[1].line, not_a_record);
        assert!(report.failed[1].reason.contains("`type`"));
        assert_eq!(count_events(&store).unwrap(), 2);

        let nodes = store
            .find_symbols(&SymbolQuery {
                kinds: vec![NodeKind::Other(EVENT.to_string())],
                ..Default::default()
            })
            .unwrap();
        let phase = nodes
            .iter()
            .find(|n| n.metadata["event_type"] == "wicked.crew.phase.transitioned")
            .expect("the stamped record landed");
        assert_eq!(
            phase.metadata["ts_nanos"].as_u64(),
            Some(1_757_500_000_000u64 * 1_000_000),
            "the ORIGINAL spool time is restored, not the replay time"
        );
        assert_eq!(phase.metadata["replayed"], true);
        assert_eq!(
            phase.metadata["deadletter_reason"],
            "no shared store (WICKED_ESTATE_DB unset)"
        );
        assert_eq!(
            phase.metadata["spooled_by"],
            "wicked-crew@0.7.28 serve pid=4242 db=/s/core.db"
        );
        assert_eq!(phase.metadata["payload"]["run"], "r1");
        let policy = nodes
            .iter()
            .find(|n| n.metadata["event_type"] == EV_POLICY_EVALUATED)
            .expect("the unstamped record landed");
        assert_eq!(
            policy.metadata["ts_nanos"].as_u64(),
            Some(0),
            "an unstamped record keeps an UNKNOWN time (0), never an invented replay time"
        );
        assert!(
            policy.metadata["replayed_at_ms"].as_u64().unwrap() > 1_700_000_000_000,
            "the replay time rides as provenance, not as the record's time"
        );
        assert!(policy.metadata.get("spooled_by").is_none());
        // The serde shape crew parses: `{ read, replayed, already_present, failed: [{ line, reason }] }`.
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["read"], 4);
        assert_eq!(json["replayed"], 2);
        assert_eq!(json["already_present"], 0);
        assert_eq!(json["failed"][0]["line"], torn);
        assert!(json["failed"][0]["reason"].is_string());
    }

    /// IDEMPOTENT replay: the same file replayed twice lands each record ONCE — the replayed id is
    /// the spool line's content hash plus its original stamp, never the replaying pid or a fresh
    /// sequence — and the second run reports every line as `already_present`. Falsifier: the
    /// pre-fix ids (`{ts}-{pid}-{seq}`), under which a restore-and-retry doubled every record.
    #[test]
    fn replaying_the_same_outbox_twice_lands_each_record_once() {
        let dir =
            std::env::temp_dir().join(format!("wicked-apps-replay-twice-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let outbox = dir.join("emit-outbox.ndjson");
        let stamped = serde_json::json!({
            "type": "wicked.crew.phase.transitioned",
            "domain": "wicked-crew",
            "subdomain": "crew.phase",
            "payload": { "run": "r1" },
            "deadletter_reason": "no shared store (WICKED_ESTATE_DB unset)",
            "ts": 1_757_500_000_000u64,
            "pid": 4242
        });
        let unstamped = serde_json::json!({
            "type": EV_POLICY_EVALUATED,
            "domain": "wicked-governance",
            "subdomain": "governance.evaluation",
            "payload": { "claim_id": "c1" },
            "deadletter_reason": "store write failed: locked"
        });
        std::fs::write(&outbox, format!("{stamped}\n{unstamped}\n")).unwrap();

        let mut store = SqliteStore::in_memory().expect("open in-memory estate store");
        let first = replay_outbox(&outbox, &mut store).unwrap();
        assert_eq!(
            (first.replayed, first.already_present, first.failed.len()),
            (2, 0, 0)
        );
        assert_eq!(count_events(&store).unwrap(), 2);

        let second = replay_outbox(&outbox, &mut store).unwrap();
        let _ = std::fs::remove_file(&outbox);
        assert_eq!(
            (
                second.read,
                second.replayed,
                second.already_present,
                second.failed.len()
            ),
            (2, 0, 2, 0),
            "a re-replay is a no-op that says so"
        );
        assert_eq!(count_events(&store).unwrap(), 2, "nothing landed twice");

        // The id is a pure function of (stamp, line): same inputs, same id; a different line or a
        // different stamp, a different id.
        let line = stamped.to_string();
        assert_eq!(
            replay_id(&line, 1_757_500_000_000 * 1_000_000),
            replay_id(&line, 1_757_500_000_000 * 1_000_000)
        );
        assert_ne!(replay_id(&line, 1), replay_id(&line, 2));
        assert_ne!(replay_id(&line, 1), replay_id(&unstamped.to_string(), 1));
        assert!(replay_id(&line, 0).starts_with("00000000000000000000-replay-"));
        assert_eq!(replay_id(&line, 0).len(), 20 + "-replay-".len() + 16);
    }

    /// A store spec's credentials never reach stderr or the spool: the "open shared store failed"
    /// reason is redacted before it is printed or written. Falsifier: `s3cret` in the output.
    #[test]
    fn open_failure_reasons_redact_url_userinfo() {
        assert_eq!(
            redact_userinfo(
                "open shared store failed: open estate store at \"postgres://u:s3cret@h:5432/db\": boom"
            ),
            "open shared store failed: open estate store at \"postgres://***@h:5432/db\": boom"
        );
        assert_eq!(
            redact_userinfo("postgresql://user@h/db and mysql://a:b@c/d"),
            "postgresql://***@h/db and mysql://***@c/d"
        );
        assert_eq!(redact_userinfo("postgres://h/db"), "postgres://h/db");
        // GREEDY: a raw password containing `/`, `?` or `#` is still redacted up to the last `@`.
        assert_eq!(
            redact_userinfo("open estate store at \"postgres://u:p/a?s#s@h:5432/db\": boom"),
            "open estate store at \"postgres://***@h:5432/db\": boom"
        );
        assert_eq!(redact_userinfo("mysql://u:p@ss@h/db"), "mysql://***@h/db");
        // Over-redaction of a rare `@` in a path is the safe failure, never a leak.
        assert_eq!(redact_userinfo("postgres://h/db@x"), "postgres://***@x");
        assert_eq!(
            redact_userinfo(
                "open estate store at \"/state/core.db.governance/governance.db\": locked"
            ),
            "open estate store at \"/state/core.db.governance/governance.db\": locked"
        );
        assert_eq!(
            redact_userinfo("no shared store (WICKED_ESTATE_DB unset)"),
            "no shared store (WICKED_ESTATE_DB unset)"
        );
    }

    /// #428 — a LEGACY spool line whose reason (or origin) carries a credentialed URL is redacted
    /// before it becomes durable store metadata; the failure report still carries lines verbatim.
    /// And C6: byte-identical UNSTAMPED lines are content-addressed with no stamp to tell them
    /// apart, so they conflate onto one node (the second is `already_present`).
    #[test]
    fn replay_redacts_legacy_reasons_and_conflates_identical_unstamped_lines() {
        let dir =
            std::env::temp_dir().join(format!("wicked-apps-replay-legacy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let outbox = dir.join("emit-outbox.ndjson");
        let legacy = serde_json::json!({
            "type": EV_POLICY_EVALUATED,
            "domain": "wicked-governance",
            "subdomain": "governance.evaluation",
            "payload": { "claim_id": "c1" },
            "deadletter_reason": "open shared store failed: open estate store at \"postgres://u:s3cret@h/db\": boom",
            "origin": "postgres://u:s3cret@h/db"
        });
        let torn = r#"{"type":"x","domain":"postgres://u:s3cret@h/db"#;
        std::fs::write(&outbox, format!("{legacy}\n{legacy}\n{torn}\n")).unwrap();
        let mut store = SqliteStore::in_memory().expect("open in-memory estate store");
        let report = replay_outbox(&outbox, &mut store).unwrap();
        let _ = std::fs::remove_file(&outbox);
        assert_eq!(
            (
                report.read,
                report.replayed,
                report.already_present,
                report.failed.len()
            ),
            (3, 1, 1, 1),
            "two identical unstamped lines conflate onto one node"
        );
        assert_eq!(count_events(&store).unwrap(), 1);
        let nodes = store
            .find_symbols(&SymbolQuery {
                kinds: vec![NodeKind::Other(EVENT.to_string())],
                ..Default::default()
            })
            .unwrap();
        let stored = serde_json::to_string(&nodes[0].metadata).unwrap();
        assert!(
            !stored.contains("s3cret"),
            "no credential in store metadata: {stored}"
        );
        assert_eq!(
            nodes[0].metadata["deadletter_reason"],
            "open shared store failed: open estate store at \"postgres://***@h/db\": boom"
        );
        assert_eq!(nodes[0].metadata["spooled_by"], "postgres://***@h/db");
        // The failure report keeps the line VERBATIM — the caller must be able to re-spool it byte-exact.
        assert_eq!(report.failed[0].line, torn);
    }

    // ---- crew#2155: the emit seam on a shared Postgres store ----

    #[cfg(feature = "postgres")]
    use super::pause_drain_for_test;
    use super::{
        copy_events, drain_with, team_event_id, DrainOutcome, MAX_STORE_ATTEMPTS, QUEUE_FILE,
    };
    use crate::AnyStore;
    use std::path::{Path, PathBuf};

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wicked-apps-{tag}-{}-{}",
            std::process::id(),
            super::new_event_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn event() -> EmitEvent {
        EmitEvent::new(
            EV_POLICY_EVALUATED,
            "wicked-governance",
            "governance.evaluation",
            serde_json::json!({"k": 1}),
        )
    }

    fn queued_line(event_id: &str, ts: u64) -> String {
        let mut r = event().spool_record_with("queued for the team store", event_id, ts);
        r["queued"] = serde_json::Value::Bool(true);
        r.to_string()
    }

    fn lines_of(path: &Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    /// A SQLite estate store that exists on disk, and the same store opened read-only: a deterministic
    /// "the store refuses every write" without a fake backend.
    fn read_only_store(dir: &Path) -> impl FnMut() -> anyhow::Result<AnyStore> {
        let db = dir.join("ro.db");
        drop(crate::open_store(Some(db.to_str().unwrap())).unwrap());
        move || crate::open_store_ro(Some(db.to_str().unwrap())).map(AnyStore::sqlite)
    }

    /// An event's node id is built from its `event_id` and stamp whatever its line says: the same event
    /// under two different reasons (two different lines) lands once; two events with different ids land
    /// twice. Falsifier: the content-hash id made the first two different nodes.
    #[test]
    fn replay_id_is_the_emitted_identity_not_the_line() {
        let ev = event();
        let eid = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let a = ev.spool_record_with("reason one", eid, 1_700_000_000_000);
        let b = ev.spool_record_with("a different reason", eid, 1_700_000_000_000);
        let c = ev.spool_record_with(
            "reason one",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            1_700_000_000_000,
        );
        let dir = scratch("evid");
        let outbox = dir.join("o.ndjson");
        std::fs::write(&outbox, format!("{a}\n{b}\n{c}\n")).unwrap();
        let mut store = SqliteStore::in_memory().unwrap();
        let report = replay_outbox(&outbox, &mut store).unwrap();
        assert_eq!(
            (report.read, report.replayed, report.already_present),
            (3, 2, 1)
        );
        assert_eq!(count_events(&store).unwrap(), 2);
        let want = team_event_id(1_700_000_000_000, eid);
        assert!(store
            .get_node(&crate::synthetic_symbol(EVENT, &want))
            .unwrap()
            .is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The live id's process tag is part of the id (two hosts, one shared store).
    #[test]
    fn live_event_ids_carry_the_process_tag() {
        let node = super::event_to_node(&event(), 1, 7);
        let id = node.location.file.split_once('/').unwrap().1.to_string();
        assert!(id.contains(&format!("-{}-", super::process_tag())), "{id}");
        assert_eq!(super::process_tag().len(), 8);
    }

    /// A daemon (an outbox is named) emitting to a store it cannot reach appends to a file and returns:
    /// the event is in the queue with its identity and no credential, and the dead-letter outbox stays
    /// empty (a queued event is not a dead letter).
    #[cfg(feature = "postgres")]
    #[test]
    fn team_emit_queues_the_event_without_the_credential() {
        let _g = lock_env();
        let dir = scratch("pgq");
        let outbox = dir.join("emit-outbox.ndjson");
        let prior = (
            std::env::var_os(DEADLETTER_ENV),
            std::env::var_os(ESTATE_DB_ENV),
        );
        pause_drain_for_test(true);
        unsafe {
            std::env::set_var(DEADLETTER_ENV, &outbox);
            std::env::set_var(
                ESTATE_DB_ENV,
                "postgres://wk_user:Zx9Qv7Lm2Rt@127.0.0.1:1/d?schema=gov",
            );
        }
        assert!(!emit_event(&event()), "queued, not yet stored");
        assert!(!emit_event(&event()));
        let queued = lines_of(&dir.join(QUEUE_FILE));
        assert_eq!(queued.len(), 2, "both events are queued, none dropped");
        assert_ne!(queued[0]["event_id"], queued[1]["event_id"]);
        assert_eq!(queued[0]["queued"], true);
        let text = std::fs::read_to_string(dir.join(QUEUE_FILE)).unwrap();
        assert!(
            !text.contains("Zx9Qv7Lm2Rt"),
            "the credential is never written to the queue"
        );
        assert!(!outbox.exists(), "a queued event is not a dead letter");
        pause_drain_for_test(false);
        unsafe {
            match prior.0 {
                Some(v) => std::env::set_var(DEADLETTER_ENV, v),
                None => std::env::remove_var(DEADLETTER_ENV),
            }
            match prior.1 {
                Some(v) => std::env::set_var(ESTATE_DB_ENV, v),
                None => std::env::remove_var(ESTATE_DB_ENV),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A short-lived process (no outbox named) writes synchronously; when the store cannot be opened the
    /// event is spooled, with a reason that carries no credential.
    #[cfg(feature = "postgres")]
    #[test]
    fn synchronous_team_emit_spools_without_the_credential() {
        let _g = lock_env();
        let dir = scratch("pgsync");
        let prior = (
            std::env::var_os(DEADLETTER_ENV),
            std::env::var_os(ESTATE_DB_ENV),
        );
        let spool = dir.join("o.ndjson");
        unsafe {
            std::env::remove_var(DEADLETTER_ENV);
            std::env::set_var(
                ESTATE_DB_ENV,
                "postgres://wk_user:Zx9Qv7Lm2Rt@no-such-host.invalid:5432/d?schema=gov",
            );
        }
        // The spool path of a process with no outbox is process-scoped; read it where the seam says.
        let path = deadletter_path();
        let _ = std::fs::remove_file(&path);
        assert!(!emit_event(&event()));
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(!text.is_empty(), "the event is spooled, not dropped");
        assert!(
            !text.contains("Zx9Qv7Lm2Rt"),
            "no credential in the spool reason"
        );
        assert!(lines_of(&path)[0]["event_id"].is_string());
        let _ = std::fs::remove_file(&path);
        let _ = spool;
        unsafe {
            match prior.0 {
                Some(v) => std::env::set_var(DEADLETTER_ENV, v),
                None => std::env::remove_var(DEADLETTER_ENV),
            }
            match prior.1 {
                Some(v) => std::env::set_var(ESTATE_DB_ENV, v),
                None => std::env::remove_var(ESTATE_DB_ENV),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The pass delivers the queue, stores a queued record as the direct write would (no replay
    /// markers), and removes the file it moved aside.
    #[test]
    fn drain_lands_the_queue_and_leaves_nothing_behind() {
        let dir = scratch("drain1");
        let queue = dir.join(QUEUE_FILE);
        let outbox = dir.join("o.ndjson");
        std::fs::write(
            &queue,
            format!(
                "{}\n{}\n",
                queued_line("11111111111111111111111111111111", 1_700_000_000_001),
                queued_line("22222222222222222222222222222222", 1_700_000_000_002)
            ),
        )
        .unwrap();
        let db = dir.join("t.db");
        let out = drain_with(&queue, &outbox, &mut || {
            crate::open_store(Some(db.to_str().unwrap())).map(AnyStore::sqlite)
        });
        assert_eq!(out, DrainOutcome::Landed);
        let store = crate::open_store(Some(db.to_str().unwrap())).unwrap();
        assert_eq!(count_events(&store).unwrap(), 2);
        let node = store
            .get_node(&crate::synthetic_symbol(
                EVENT,
                &team_event_id(1_700_000_000_001, "11111111111111111111111111111111"),
            ))
            .unwrap()
            .unwrap();
        assert!(
            node.metadata.get("replayed").is_none(),
            "a queued event is not a replayed dead letter"
        );
        assert!(!queue.exists() && !outbox.exists());
        assert!(std::fs::read_dir(&dir).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".draining.")));
        assert_eq!(
            drain_with(&queue, &outbox, &mut || unreachable!()),
            DrainOutcome::Empty
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A store that refuses writes: the pass stops at the first record (the rest are untouched), the
    /// refused record goes back with its attempt count raised, and after the limit it is dead-lettered
    /// to the outbox instead of holding the drain in permanent retry.
    #[test]
    fn a_refusing_store_stops_the_pass_and_a_poison_record_is_dead_lettered() {
        let dir = scratch("drain2");
        let queue = dir.join(QUEUE_FILE);
        let outbox = dir.join("o.ndjson");
        let mut open = read_only_store(&dir);
        std::fs::write(
            &queue,
            format!(
                "{}\n{}\n{}\n",
                queued_line("11111111111111111111111111111111", 1_700_000_000_001),
                queued_line("22222222222222222222222222222222", 1_700_000_000_002),
                queued_line("33333333333333333333333333333333", 1_700_000_000_003)
            ),
        )
        .unwrap();
        assert_eq!(
            drain_with(&queue, &outbox, &mut open),
            DrainOutcome::Unavailable
        );
        let back = lines_of(&queue);
        assert_eq!(back.len(), 3, "nothing lost");
        assert_eq!(
            back[0]["attempts"], 1,
            "the record that was tried is counted"
        );
        assert!(
            back[1].get("attempts").is_none() && back[2].get("attempts").is_none(),
            "the rest were not attempted, so not counted"
        );
        assert!(!outbox.exists());
        for _ in 1..MAX_STORE_ATTEMPTS {
            let _ = drain_with(&queue, &outbox, &mut open);
        }
        let dead = lines_of(&outbox);
        assert_eq!(
            dead.len(),
            1,
            "the poison record gave up after the limit: {dead:?}"
        );
        assert!(dead[0]["deadletter_reason"]
            .as_str()
            .unwrap()
            .contains("refused it"));
        assert_eq!(lines_of(&queue).len(), 2, "the others stay queued");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// W12 review: a credential-bearing URL that rides in an event's payload or reason is redacted BEFORE the queue write and
    /// is in no field of the stored node (name, doc, signature, location, every metadata value), with the credential
    /// distinctive (a bare-substring check on a common word proved nothing).
    #[test]
    fn a_credential_in_a_payload_never_reaches_the_queue_or_a_stored_node() {
        const PW: &str = "Zx9Qv7Lm2RtKq";
        let dir = scratch("cred");
        let queue = dir.join(QUEUE_FILE);
        let outbox = dir.join("o.ndjson");
        let ev = EmitEvent::new(
            EV_POLICY_EVALUATED,
            "wicked-governance",
            "governance.evaluation",
            serde_json::json!({"note": format!("connect postgres://wk:{PW}@db.internal:5432/d?schema=x failed"), "nested": [{"u": format!("postgresql://a:{PW}@h/d")}]}),
        );
        let mut rec = ev.redacted().spool_record_with(
            &redact_userinfo(&format!("open failed: postgres://wk:{PW}@h/d")),
            "88888888888888888888888888888888",
            1_700_000_000_008,
        );
        rec["queued"] = serde_json::Value::Bool(true);
        assert!(
            !rec.to_string().contains(PW),
            "the record written to the queue carries the credential: {rec}"
        );
        std::fs::write(&queue, format!("{rec}\n")).unwrap();
        let db = dir.join("t.db");
        assert_eq!(
            drain_with(&queue, &outbox, &mut || crate::open_store(Some(
                db.to_str().unwrap()
            ))
            .map(AnyStore::sqlite)),
            DrainOutcome::Landed
        );
        let store = crate::open_store(Some(db.to_str().unwrap())).unwrap();
        let nodes = store
            .find_symbols(&SymbolQuery {
                kinds: vec![NodeKind::Other(EVENT.to_string())],
                ..Default::default()
            })
            .unwrap();
        assert_eq!(nodes.len(), 1);
        let n = &nodes[0];
        for (field, text) in [
            ("name", n.name.clone()),
            ("doc", n.doc.clone().unwrap_or_default()),
            ("signature", n.signature.clone().unwrap_or_default()),
            ("location", n.location.file.clone()),
            ("symbol", format!("{:?}", n.symbol)),
            ("metadata", serde_json::to_string(&n.metadata).unwrap()),
        ] {
            assert!(
                !text.contains(PW),
                "the credential is in the stored node's {field}: {text}"
            );
        }
        // The direct (synchronous) path redacts the payload too.
        let direct = super::node_with_id(&ev.redacted(), "x".to_string(), 1, 0);
        assert!(!serde_json::to_string(&direct.metadata)
            .unwrap()
            .contains(PW));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// W12 delta review: the DEFAULT local (SQLite) path stores a payload exactly as emitted (a URL with userinfo, an email in a
    /// query, an ssh URL), and its spool record is unchanged; only the team path redacts.
    #[test]
    fn the_local_sqlite_path_stores_the_payload_byte_identical() {
        let payload = serde_json::json!({
            "a": "https://host/p?email=a@b.com",
            "b": "ssh://git@github.com/x/y.git",
        });
        // (The estate store itself scrubs a credential-bearing URL on write, before and after this change; the cases below are
        // the ones that must come back untouched.)
        let with_creds = serde_json::json!({"c": ["postgres://u:pw@h/d"]});
        let ev = EmitEvent::new(
            EV_POLICY_EVALUATED,
            "wicked-governance",
            "governance.evaluation",
            payload.clone(),
        );
        let mut store = SqliteStore::in_memory().unwrap();
        assert!(emit_event_to(&mut store, &ev));
        let nodes = store
            .find_symbols(&SymbolQuery {
                kinds: vec![NodeKind::Other(EVENT.to_string())],
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            nodes[0].metadata["payload"], payload,
            "the local store mangled the payload"
        );
        assert_eq!(
            ev.spool_record_with("r", "e", 1)["payload"],
            payload,
            "the local spool record mangled the payload"
        );
        assert_eq!(
            EmitEvent::new(EV_POLICY_EVALUATED, "d", "s", with_creds.clone())
                .spool_record_with("r", "e", 1)["payload"],
            with_creds,
            "the local spool record is not the team path"
        );
        // The team path redacts (the same event).
        assert_ne!(ev.redacted().payload, payload);
        assert!(!ev.redacted().payload.to_string().contains(":pw@"));
        // And a replay of an old local spool line into a store keeps its payload as written.
        let dir = scratch("localid");
        let outbox = dir.join("o.ndjson");
        std::fs::write(
            &outbox,
            format!(
                "{}\n",
                ev.spool_record_with("r", "99999999999999999999999999999999", 1_700_000_000_009)
            ),
        )
        .unwrap();
        let mut rep = SqliteStore::in_memory().unwrap();
        replay_outbox(&outbox, &mut rep).unwrap();
        let n = rep
            .find_symbols(&SymbolQuery {
                kinds: vec![NodeKind::Other(EVENT.to_string())],
                ..Default::default()
            })
            .unwrap();
        assert_eq!(n[0].metadata["payload"], payload);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// R-B (W12): a connection-level outage must never dead-letter healthy records. The store refuses the write AND does
    /// not answer the probe, ten passes in a row: no attempt is counted, nothing reaches the outbox, and when the store
    /// answers again the record lands.
    #[test]
    fn an_outage_leaves_the_attempt_counter_alone_and_the_record_lands_after() {
        let dir = scratch("outage");
        let queue = dir.join(QUEUE_FILE);
        let outbox = dir.join("o.ndjson");
        std::fs::write(
            &queue,
            format!(
                "{}\n",
                queued_line("77777777777777777777777777777777", 1_700_000_000_007)
            ),
        )
        .unwrap();
        let mut open = read_only_store(&dir);
        for _ in 0..(MAX_STORE_ATTEMPTS * 2) {
            assert_eq!(
                super::drain_with_probe(&queue, &outbox, &mut open, &|_| false),
                DrainOutcome::Unavailable
            );
        }
        assert!(!outbox.exists(), "an outage dead-lettered a healthy record");
        let back = lines_of(&queue);
        assert_eq!(back.len(), 1);
        assert!(
            back[0].get("attempts").is_none(),
            "an outage was counted as a refusal: {back:?}"
        );
        let db = dir.join("ok.db");
        let landed = drain_with(&queue, &outbox, &mut || {
            crate::open_store(Some(db.to_str().unwrap())).map(AnyStore::sqlite)
        });
        assert_eq!(landed, DrainOutcome::Landed);
        assert_eq!(
            count_events(&crate::open_store(Some(db.to_str().unwrap())).unwrap()).unwrap(),
            1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Codex check on core#2238: a timeout against a store that does not answer its probe is an outage (spends nothing); one against a
    /// live store spends an attempt every third time; and a record that timed out goes back behind the ones not reached.
    #[test]
    fn timeouts_spend_only_against_a_live_store_and_go_last() {
        use wicked_estate_core::{Error, ErrorKind};
        let timeout = format!(
            "store write failed: {}",
            Error::storage_classified(ErrorKind::Timeout, Some("57014"), "canceling statement")
        );
        let mut rec = serde_json::json!({});
        for _ in 0..9 {
            assert!(!super::attempt_spent(true, &timeout, false, &mut rec));
        }
        assert!(rec.get("timeouts").is_none(), "an outage counted timeouts");
        let spent: Vec<bool> = (0..6)
            .map(|_| super::attempt_spent(true, &timeout, true, &mut rec))
            .collect();
        assert_eq!(spent, [false, false, true, false, false, true]);
        let fails = vec![
            super::ReplayFailure {
                line: "a".into(),
                reason: timeout.clone(),
            },
            super::ReplayFailure {
                line: "b".into(),
                reason: "store not attempted: an earlier record failed".into(),
            },
        ];
        let order: Vec<&str> = super::timeouts_last(&fails)
            .iter()
            .map(|f| f.line.as_str())
            .collect();
        assert_eq!(order, ["b", "a"]);
    }

    /// R-B (W10): another PROCESS holding the queue lock (here: a second open file description on the lock file) holds an
    /// append off until it lets go, so an append can never land between a drainer's rename and its read.
    #[test]
    fn the_queue_lock_holds_another_process_off() {
        let dir = scratch("xproc");
        let queue = dir.join(QUEUE_FILE);
        let lock_path = dir.join(format!("{QUEUE_FILE}.lock"));
        let other = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        other.lock().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let q = queue.clone();
        let t = std::thread::spawn(move || {
            let _g = super::lock_queue(&q);
            tx.send(()).unwrap();
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(400))
                .is_err(),
            "the lock was granted while another holder had it"
        );
        drop(other);
        assert!(
            rx.recv_timeout(std::time::Duration::from_secs(5)).is_ok(),
            "the lock was never granted after release"
        );
        t.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// core#2247: a queue lock file that cannot be opened (here: a folder has its name) is reported, and the append still
    /// goes on under the in-process mutex.
    #[test]
    fn a_queue_lock_that_cannot_be_taken_is_reported_and_the_append_goes_on() {
        let dir = scratch("nolock");
        let queue = dir.join(QUEUE_FILE);
        std::fs::create_dir_all(dir.join(format!("{QUEUE_FILE}.lock"))).unwrap();
        let guard = super::lock_queue(&queue);
        assert!(guard._f.is_none(), "a folder was locked as the lock file");
        assert!(super::LOCK_REPORTED.is_completed(), "nothing was reported");
        super::append_record(&queue, &serde_json::json!({"a": 1})).unwrap();
        assert!(queue.is_file());
        drop(guard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// R-B (W10): a spec the seam queues as Postgres (other letter case, leading space) is never opened as a SQLite path:
    /// without the feature it is refused (fail closed), and no file named after it appears.
    #[cfg(not(feature = "postgres"))]
    #[test]
    fn a_postgres_spec_in_any_case_is_never_opened_as_a_path() {
        for spec in [
            " postgres://u:pw@h:5432/d?schema=a",
            "Postgres://u:pw@h:5432/d?schema=a",
            "POSTGRESQL://u@h:5432/d?schema=a",
        ] {
            let err = crate::open_store_any(Some(spec))
                .err()
                .expect("refused")
                .to_string();
            assert!(err.contains("postgres"), "{err}");
            assert!(!err.contains(":pw@"), "{err}");
        }
    }

    /// A line that is not a spool record, and a line that is not UTF-8, go to the outbox at once: they
    /// can never land, and must not wedge the records behind them.
    #[test]
    fn unreadable_lines_go_to_the_outbox_and_do_not_wedge_the_queue() {
        let dir = scratch("drain3");
        let queue = dir.join(QUEUE_FILE);
        let outbox = dir.join("o.ndjson");
        let mut bytes = b"not json at all\n".to_vec();
        bytes.extend_from_slice(b"{\"type\":\"x\xff\xfe\"}\n");
        bytes.extend_from_slice(
            format!(
                "{}\n",
                queued_line("44444444444444444444444444444444", 1_700_000_000_004)
            )
            .as_bytes(),
        );
        std::fs::write(&queue, bytes).unwrap();
        let db = dir.join("t.db");
        let out = drain_with(&queue, &outbox, &mut || {
            crate::open_store(Some(db.to_str().unwrap())).map(AnyStore::sqlite)
        });
        assert_eq!(out, DrainOutcome::Landed);
        assert_eq!(
            count_events(&crate::open_store(Some(db.to_str().unwrap())).unwrap()).unwrap(),
            1
        );
        assert_eq!(std::fs::read_to_string(&outbox).unwrap().lines().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A pass the process died in leaves its moved-aside file; the next pass finishes it before the live
    /// queue. And if a refused record cannot be put back (here the queue path is unwritable), the file is
    /// KEPT, not deleted: nothing is lost.
    #[test]
    fn a_leftover_is_finished_first_and_never_deleted_while_a_record_cannot_be_put_back() {
        let dir = scratch("drain4");
        let queue = dir.join(QUEUE_FILE);
        let outbox = dir.join("o.ndjson");
        let leftover = dir.join(format!("{QUEUE_FILE}.draining.crashed"));
        std::fs::write(
            &leftover,
            format!(
                "{}\n",
                queued_line("55555555555555555555555555555555", 1_700_000_000_005)
            ),
        )
        .unwrap();
        let db = dir.join("t.db");
        let landed = drain_with(&queue, &outbox, &mut || {
            crate::open_store(Some(db.to_str().unwrap())).map(AnyStore::sqlite)
        });
        assert_eq!(landed, DrainOutcome::Landed);
        assert!(!leftover.exists());
        assert_eq!(
            count_events(&crate::open_store(Some(db.to_str().unwrap())).unwrap()).unwrap(),
            1
        );
        // Now a refused record that cannot be queued again: make the queue path a directory.
        std::fs::write(
            &leftover,
            format!(
                "{}\n",
                queued_line("66666666666666666666666666666666", 1_700_000_000_006)
            ),
        )
        .unwrap();
        std::fs::create_dir_all(&queue).unwrap();
        let mut open = read_only_store(&dir);
        assert_eq!(
            drain_with(&queue, &outbox, &mut open),
            DrainOutcome::Unavailable
        );
        assert!(
            leftover.exists(),
            "the file stays while a record could not be put back"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `copy_events` keeps ids, skips what the target holds (resumable) and a dry run writes nothing.
    #[test]
    fn copy_events_is_idempotent_and_dry_run_writes_nothing() {
        let mut from = SqliteStore::in_memory().unwrap();
        for i in 0..3 {
            let ev = EmitEvent::new(
                EV_POLICY_EVALUATED,
                "wicked-governance",
                "governance.evaluation",
                serde_json::json!({"i": i}),
            );
            assert!(emit_event_to(&mut from, &ev));
        }
        let mut to = SqliteStore::in_memory().unwrap();
        let dry = copy_events(&from, &mut to, true).unwrap();
        assert_eq!(
            (dry.read, dry.copied, dry.already_present, dry.dry_run),
            (3, 3, 0, true)
        );
        assert_eq!(count_events(&to).unwrap(), 0, "a dry run writes nothing");
        let first = copy_events(&from, &mut to, false).unwrap();
        assert_eq!((first.read, first.copied), (3, 3));
        assert_eq!(first.by_type[EV_POLICY_EVALUATED], (3, 3));
        assert_eq!(count_events(&to).unwrap(), 3);
        let again = copy_events(&from, &mut to, false).unwrap();
        assert_eq!(
            (again.copied, again.already_present),
            (0, 3),
            "a second run lands nothing twice"
        );
        assert_eq!(count_events(&from).unwrap(), 3, "the source is untouched");
    }

    /// Two local stores written before live ids carried a process tag can hold DIFFERENT events under one
    /// id: the second copy keeps both (derived id, counted `renamed`), once, and an identical event is not
    /// mistaken for a collision.
    #[test]
    fn copy_keeps_a_colliding_event_under_a_derived_id() {
        let mut a = SqliteStore::in_memory().unwrap();
        assert!(emit_event_to(&mut a, &event()));
        let mut node = a
            .find_symbols(&SymbolQuery {
                kinds: vec![NodeKind::Other(EVENT.to_string())],
                ..Default::default()
            })
            .unwrap()
            .remove(0);
        let mut to = SqliteStore::in_memory().unwrap();
        assert_eq!(copy_events(&a, &mut to, false).unwrap().copied, 1);
        let same = copy_events(&a, &mut to, false).unwrap();
        assert_eq!(
            (same.copied, same.renamed, same.already_present),
            (0, 0, 1),
            "identical is not a collision"
        );
        node.metadata.insert(
            "payload".to_string(),
            serde_json::json!({"k": "another host"}),
        );
        let mut b = SqliteStore::in_memory().unwrap();
        b.upsert_nodes(&[node]).unwrap();
        let kept = copy_events(&b, &mut to, false).unwrap();
        assert_eq!((kept.copied, kept.renamed), (1, 1));
        assert_eq!(
            copy_events(&b, &mut to, false).unwrap().copied,
            0,
            "and only once"
        );
        assert_eq!(count_events(&to).unwrap(), 2);
    }

    /// Against a real Postgres (`TEST_POSTGRES_URL`, the CI round-trip job): a daemon's queued events are
    /// delivered by the drain under their emitted identity; the synchronous path (no outbox named) writes
    /// directly under the SAME id scheme, so a later replay of its record changes nothing; a copy from a
    /// SQLite store keeps ids, is idempotent, and keeps a colliding event under a derived id.
    #[cfg(feature = "postgres")]
    #[test]
    fn emit_seam_delivers_to_a_postgres_governance_schema() {
        use super::emit_to_team_store_as;
        let Ok(base) = std::env::var("TEST_POSTGRES_URL") else {
            eprintln!("skipping: TEST_POSTGRES_URL is not set");
            return;
        };
        let _g = lock_env();
        // A name of its own per run (a reused pid must not meet an earlier run's schema).
        let schema = format!("gov_emit_{}", &super::new_event_id()[..16]);
        let sep = if base.contains('?') { '&' } else { '?' };
        let spec = format!("{base}{sep}schema={schema}");
        let dir = std::env::temp_dir().join(format!("wicked-apps-pgq2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let prior = (
            std::env::var_os(DEADLETTER_ENV),
            std::env::var_os(ESTATE_DB_ENV),
        );
        unsafe { std::env::set_var(ESTATE_DB_ENV, &spec) };
        // The read-only opener refuses a schema that holds no store: a count must not create it.
        assert!(
            crate::open_store_any_ro(Some(&spec)).is_err(),
            "a read open never creates the store"
        );
        let ev = EmitEvent::new(
            "wicked.crew.governance.conformance_recorded",
            "wicked-crew",
            "governance.conformance",
            serde_json::json!({"claim": "c1"}),
        );

        // 1. Synchronous path: no outbox named (a CLI). Stored at once.
        unsafe { std::env::remove_var(DEADLETTER_ENV) };
        assert!(emit_event(&ev), "stored on Postgres");
        let ro = crate::open_store_any_ro(Some(&spec)).expect("the store exists now");
        assert_eq!(count_events(&ro).unwrap(), 1);

        // 2. Daemon path: an outbox is named; the event is queued and the drain delivers it.
        let outbox = dir.join("emit-outbox.ndjson");
        unsafe { std::env::set_var(DEADLETTER_ENV, &outbox) };
        assert!(!emit_event(&ev), "queued");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let n = count_events(&crate::open_store_any_ro(Some(&spec)).unwrap()).unwrap();
            if n == 2 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the drain delivered the queued event (have {n})"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let queue = dir.join(QUEUE_FILE);
        assert_eq!(
            std::fs::read_to_string(&queue)
                .map(|t| t.trim().len())
                .unwrap_or(0),
            0,
            "the queue is empty once delivered"
        );
        assert_eq!(super::drain_queue_once(), DrainOutcome::Empty);

        // 3. One identity, three paths: the synchronous write, the queue's replay and a second replay of
        // the same record all land ONE node (the id is built from the emitted event_id, not the line).
        let eid = "0123456789abcdef0123456789abcdef";
        let ts = 1_700_000_000_000u64;
        unsafe { std::env::remove_var(DEADLETTER_ENV) }; // no outbox named: the synchronous path
        assert!(emit_to_team_store_as(&ev, &spec, eid, ts), "direct write");
        let before = count_events(&crate::open_store_any_ro(Some(&spec)).unwrap()).unwrap();
        let rec = ev.spool_record_with("a reason the direct write never had", eid, ts);
        let replay = dir.join("r.ndjson");
        std::fs::write(&replay, format!("{rec}\n")).unwrap();
        let mut rw = crate::open_store_any(Some(&spec)).unwrap();
        let r = replay_outbox(&replay, &mut rw).unwrap();
        assert_eq!(
            (r.replayed, r.already_present),
            (0, 1),
            "the replay found the direct write's node"
        );
        assert_eq!(count_events(&rw).unwrap(), before, "nothing duplicated");

        // 4. A copy from SQLite keeps ids and is idempotent; a colliding id with other content is kept.
        let mut local = SqliteStore::in_memory().unwrap();
        assert!(emit_event_to(&mut local, &ev));
        let first = copy_events(&local, &mut rw, false).unwrap();
        assert_eq!((first.copied, first.renamed), (1, 0));
        assert_eq!(copy_events(&local, &mut rw, false).unwrap().copied, 0);
        let mut collide = local
            .find_symbols(&SymbolQuery {
                kinds: vec![NodeKind::Other(EVENT.to_string())],
                ..Default::default()
            })
            .unwrap()
            .remove(0);
        collide.metadata.insert(
            "payload".to_string(),
            serde_json::json!({"claim": "another host"}),
        );
        let mut other = SqliteStore::in_memory().unwrap();
        other.upsert_nodes(&[collide]).unwrap();
        let second = copy_events(&other, &mut rw, false).unwrap();
        assert_eq!(
            (second.copied, second.renamed),
            (1, 1),
            "a colliding event is kept under a derived id"
        );
        assert_eq!(
            copy_events(&other, &mut rw, false).unwrap().copied,
            0,
            "and only once"
        );
        let total = count_events(&rw).unwrap();
        assert_eq!(total, before + 2);
        let all = rw
            .find_symbols(&SymbolQuery {
                kinds: vec![NodeKind::Other(EVENT.to_string())],
                ..Default::default()
            })
            .unwrap();
        let dump = serde_json::to_string(&all).unwrap();
        // No credential in any stored node, whatever the test database's password is: no URL userinfo, no `:<password>@`, no
        // password parameter. (The bare password is not searched for: a short or common one, CI's is `wicked`, is a substring of
        // ordinary fields such as the `wicked-crew` domain.)
        let password = base
            .split_once("://")
            .and_then(|(_, r)| r.split_once('@'))
            .and_then(|(userinfo, _)| userinfo.split_once(':'))
            .map(|(_, p)| p.to_string())
            .filter(|p| !p.is_empty());
        assert!(
            !dump.contains("postgres://") && !dump.contains("postgresql://"),
            "a connection URL in a stored node"
        );
        assert!(
            !dump.to_ascii_lowercase().contains("password"),
            "a password parameter in a stored node"
        );
        if let Some(pw) = password {
            assert!(
                !dump.contains(&format!(":{pw}@")),
                "userinfo with the password in a stored node"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
        unsafe {
            match prior.0 {
                Some(v) => std::env::set_var(DEADLETTER_ENV, v),
                None => std::env::remove_var(DEADLETTER_ENV),
            }
            match prior.1 {
                Some(v) => std::env::set_var(ESTATE_DB_ENV, v),
                None => std::env::remove_var(ESTATE_DB_ENV),
            }
        }
    }
}

/// core#466 / F-RC2-031 — `redact_paths` token shapes (DES-L3 r2 F8).
#[cfg(test)]
mod redact_paths_tests {
    use super::*;

    fn table(rows: &[(&str, &str)]) -> Vec<(String, &'static str)> {
        rows.iter()
            .map(|(p, t)| {
                (
                    p.to_string(),
                    match *t {
                        "<home>" => "<home>",
                        "<worker home>" => "<worker home>",
                        _ => "<tmp>",
                    },
                )
            })
            .collect()
    }

    #[test]
    fn home_worker_home_and_temp_prefixes_become_tokens_longest_first() {
        let t = table(&[
            ("/Users/op", "<home>"),
            ("/Users/op/.wicked-worker", "<worker home>"),
            ("/tmp", "<tmp>"),
        ]);
        let text = "ls /Users/op/.config failed; see /Users/op/.wicked-worker/codex/x, \
                    /tmp/y and /tmp";
        assert_eq!(
            redact_prefixes(text, &t),
            "ls <home>/.config failed; see <worker home>/codex/x, <tmp>/y and <tmp>"
        );
    }

    #[test]
    fn a_prefix_matches_only_at_a_path_start_and_up_to_a_component_boundary() {
        let t = table(&[("/tmp", "<tmp>"), ("/Users/op", "<home>")]);
        // Not a path start (inside a word / after a token), not a whole component.
        assert_eq!(redact_prefixes("x/tmp/a", &t), "x/tmp/a");
        assert_eq!(redact_prefixes("/tmpfoo/a", &t), "/tmpfoo/a");
        assert_eq!(
            redact_prefixes("/Users/opal/a", &t),
            "<home>/a",
            "another user's dir"
        );
        // An already-redacted `<home>/tmp` is never re-redacted into `<home><tmp>`.
        assert_eq!(redact_prefixes("/Users/op/tmp/z", &t), "<home>/tmp/z");
        // A tilde-rooted string is left alone.
        assert_eq!(redact_prefixes("~/proj/x", &t), "~/proj/x");
        // Quoted / parenthesised paths are still paths.
        assert_eq!(
            redact_prefixes("cwd=\"/Users/op/p\" (/tmp/q)", &t),
            "cwd=\"<home>/p\" (<tmp>/q)"
        );
    }

    #[test]
    fn windows_drive_paths_match_either_separator_and_any_case() {
        let t = table(&[(r"C:\Users\Op", "<home>")]);
        assert_eq!(
            redact_prefixes(r"C:\Users\Op\AppData and c:/users/op/x", &t),
            r"<home>\AppData and <home>/x"
        );
        // Another user's Windows home, either separator, drive letter swallowed.
        assert_eq!(
            redact_prefixes(r"D:\Users\Zed\q and e:/Users/Ann/r", &t),
            r"<home>\q and <home>/r"
        );
    }

    /// Review on #523 (MED): Node ESM stack frames spell paths as `file:///Users/…` — the `///`
    /// put the prefix behind a path character, so nothing matched. The scheme is a legitimate
    /// path start.
    #[test]
    fn a_file_url_stack_frame_is_redacted_behind_its_scheme() {
        let t = table(&[("/Users/op", "<home>"), ("/tmp", "<tmp>")]);
        assert_eq!(
            redact_prefixes(
                "    at run (file:///Users/op/proj/dist/x.mjs:12:3)\n    at file:///tmp/y.mjs:1:1 \
                 and file:///home/alice/z.mjs",
                &t
            ),
            "    at run (file://<home>/proj/dist/x.mjs:12:3)\n    at file://<tmp>/y.mjs:1:1 \
             and file://<home>/z.mjs"
        );
    }

    #[test]
    fn other_users_home_directories_are_redacted_too() {
        let t = table(&[("/Users/op", "<home>")]);
        assert_eq!(
            redact_prefixes("/home/alice/proj and /Users/bob/x; /Users/op/y", &t),
            "<home>/proj and <home>/x; <home>/y"
        );
    }

    #[test]
    fn the_live_table_redacts_this_process_home_and_temp_dir() {
        let home = super::home_dir().expect("HOME or USERPROFILE");
        let tmp = std::env::temp_dir();
        let text = format!(
            "err at {}/.config/x and {}/scratch",
            home.display(),
            tmp.display()
        );
        let out = redact_paths(&text);
        assert!(!out.contains(&home.to_string_lossy().into_owned()), "{out}");
        assert!(
            out.contains("<home>/.config/x") || out.contains("<worker home>"),
            "{out}"
        );
        assert!(out.contains("<tmp>"), "{out}");
    }
}
