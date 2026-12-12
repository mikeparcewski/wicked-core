//! DURABLE PER-RUN EVENT LOG (FINDING-014) — the audit trail behind a run's evidence packet.
//!
//! Before this, [`CoreEvent`]s were fanned out to live subscribers and then DROPPED. A run's event
//! history existed only for whoever happened to be holding a socket at the time, so an evidence
//! bundle assembled after the fact had nothing to read: the daemon re-DERIVED a couple of pseudo-event
//! types from unit records and shipped those instead, which is how a 49-event run exported as "6
//! events" of two invented types. Evidence that only exists if a client was watching is not evidence.
//!
//! ## Shape
//!
//! One append-only NDJSON file per run, at [`run_log_path`]. Each line is the event's own tagged JSON
//! ([`CoreEvent::to_json`] — the SAME object the `/ws` stream carries, so the log and the socket cannot
//! drift) plus two envelope fields this module owns:
//!
//! - `ts` — capture-time epoch millis. Nothing in the domain model carries a time value (`WorkUnit`,
//!   `AgentSession` and `Node` are all timeless), so ordering and duration were previously
//!   unrecoverable after the fact. Stamped here, at the single emit point, rather than inferred later.
//! - `seq` — a monotonic counter. Millisecond stamps collide freely (a burst of events from one actor
//!   turn shares a millisecond), so `ts` alone cannot order a run. `seq` is the tiebreak and makes the
//!   total order recoverable. It is strictly increasing within a run for the run's WHOLE life — across
//!   daemon restarts, not just within one process (core#408): the counter is process-wide, but the
//!   first record a process writes for a run continues from the largest `seq` already in that run's
//!   log. Before that seed the counter restarted at 0 with the daemon, so a resumed run's new events
//!   sorted BEFORE its old ones and every "latest event" consumer (the studio now-bar, crew's relays,
//!   the acceptance poller) read the pre-restart tail as current — at exactly the moment an operator
//!   most needed the truth.
//! - `daemonRestarted: true` — on ONE record per restart: the first one a fresh engine writes for a
//!   run that already had history. A consumer keeping per-run state across the gap can see the
//!   boundary rather than infer it from a `seq` jump. Absent everywhere else (never `false`).
//!
//! All three are envelope fields of the durable log only. The live `/ws` frame is the bare
//! [`CoreEvent::to_json`] object and carries none of them.
//!
//! ## A gap says so (core#2051)
//!
//! The log is best effort: a full disk or a permissions problem costs the record, never the run. A
//! reader must still be able to tell a complete history from a prefix:
//!
//! - **Lost records** become an `eventLogGap` record (`session`, `reason: "writeFailed"`, `dropped`,
//!   and the `seq` and `ts` of the LAST lost record). That `seq` was allocated and never written, so
//!   the history stays strictly increasing in `seq` and `ts` is a real capture time. The writer puts
//!   the gap into the file before the next record that lands (never a record ahead of its gap), so a
//!   restarted engine still reads it and seeds its counter past it.
//! - **A read barrier that gave up, a log that exists but cannot be read, or lost records the file
//!   does not mark yet**, is an error from [`read_run`], not an entry. A gap is returned only once it
//!   is in the file: a `seq` a reader sees must be durable, or a restart could hand it to a real
//!   event and a reader using it as a cursor would skip that event.
//!
//! So a history [`read_run`] returns is complete as of the call, or names each hole in place. Limits,
//! all on the safe or the disclosed side: `dropped` can over-count when a gap write itself fails after
//! its JSON landed (the next gap counts those losses again); a write that fails after all but its
//! final newline landed leaves that record whole AND counted in the next gap, so the two share a
//! `seq` (an over-report, never a silent hole); and losses still pending when the process exits go
//! with it, so a crash between a lost record and the run's next good write leaves that hole unmarked
//! (no reader was shown it: reads rejected until then). The next life's first record still carries
//! `daemonRestarted: true`.
//!
//! The seed costs one read of the run's own log per run per process — lossy decode plus a `Value`
//! parse of every line, on the emitting thread because the seed must precede that record's stamp —
//! bounded by the log itself (tens of KB typically, a few MB for the longest runs) and paid once, not
//! per event.
//!
//! ## Where it lives: beside the store, not in a global directory
//!
//! The root is [`log_root`] — `<store-path>.events/`, the same sidecar convention the actor already
//! uses for `<store>.mem` and `<store>.knowledge`. A run's evidence belongs next to the store that
//! holds the run.
//!
//! This is deliberately NOT a process-global path such as `~/.wicked/runs`. Anchoring to the store
//! means a `Core` opened against a scratch database keeps its logs in that scratch directory, so two
//! `Core`s cannot interleave into one tree and `cargo test` cannot deposit run logs in a developer's
//! home directory. (It did, before this: a full suite run left 76 logs and 1.6 MB in `~/.wicked`, and
//! the resulting contention was measurable — see the note on [`is_high_volume`].) It is also NOT the
//! governance root, which a fresh re-launch of a run id deliberately wipes and the OS clears; an audit
//! trail has to outlive both.
//!
//! ## Why a file and not the store
//!
//! Core's store is single-writer by design: the actor thread owns it, which is what keeps SQLite free
//! of races. The emit point cannot borrow it — call sites already pass `&mut store` and the emit sink
//! as separate arguments to the same call, so a sink that captured the store would not borrow-check.
//! An independently-owned file handle sidesteps that entirely, and the codebase already has the
//! precedent: the gate-hook decisions log ([`crate::gate_hook`]) is append-only NDJSON written by
//! out-of-process hooks with no store handle at all.
//!
//! wicked-bus is deliberately NOT the home for this despite being the ecosystem's event substrate. It
//! is a DELIVERY fabric with TTLs — an audit trail has to outlive delivery, so it belongs next to the
//! run it documents.
//!
//! ## What is not logged
//!
//! Streaming variants (`cliOutputDelta`, `chatDelta`, `terminalOutput`) and `heartbeat` are skipped —
//! see [`is_high_volume`]. They are chunk-level transport, not run history; their content is already
//! persisted as captured work output. This is a deliberate, named exclusion rather than a silent one:
//! every other variant is recorded, so a missing event in the log means a missing event, not a filter.
//!
//! ## Retention — this grows without bound, on purpose
//!
//! Nothing here prunes. A run's log is on the order of 20–80 KB (roughly 50–200 records with the
//! streaming variants excluded), so a host that has executed ten thousand runs holds a few hundred MB.
//! That is real growth and it is stated here rather than discovered later.
//!
//! Deleting it is an OPERATOR action, and the alternatives are worse. A per-run size cap would silently
//! truncate a long run's evidence — turning a complete record into a partial one with no marker, which
//! is the same class of defect as the re-derivation this replaces. A global age-based sweep would
//! delete the audit trail of exactly the old runs an audit is most likely to ask about. If retention
//! policy is wanted it belongs above this module, as an explicit operator-facing prune with its own
//! record of what it removed — not as an implicit default that quietly loses evidence.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use crate::event::CoreEvent;

/// Process-wide monotonic sequence. Shared across runs on purpose: it makes the interleaving of
/// concurrent runs recoverable too, which a per-run counter would lose.
///
/// Starts at 0 with the process and is raised (`fetch_max`) past a run's persisted history the first
/// time this process records for that run — see [`inspect_log`] and the module docs. Raising
/// rather than assigning keeps it monotonic for every OTHER run already in flight: a seed can only
/// move the counter forward.
static SEQ: AtomicU64 = AtomicU64::new(0);

/// Path-escape a run id injectively so it can name a file. Same scheme as [`crate::gate_hook`]'s:
/// alphanumerics and `-` survive, everything else becomes `_<hex>`. Injective, so two run ids can
/// never collide onto one log, and `..` / `/` cannot escape the root.
fn encode_run_id(run_id: &str) -> String {
    let enc: String = run_id
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'-' {
                (b as char).to_string()
            } else {
                format!("_{b:02x}")
            }
        })
        .collect();
    if enc.is_empty() {
        "_empty".to_string()
    } else {
        enc
    }
}

/// The log directory for a core whose store is at `store_path` — `<store_path>.events`.
///
/// Matches the actor's existing sidecar convention (`<store>.mem`, `<store>.knowledge`). Anchoring to
/// the store rather than a global directory is what makes each `Core` self-contained; see the module
/// docs for why that matters.
pub fn log_root(store_path: &str) -> PathBuf {
    PathBuf::from(format!("{store_path}.events"))
}

/// [`log_root`], or `None` for an in-memory store, which has no sidecar anchor and must create no
/// directory: `:memory:.events/` would land in the process's working directory.
pub fn log_root_for(store_path: &str) -> Option<PathBuf> {
    (!in_memory_spec(store_path)).then(|| log_root(store_path))
}

/// (core#1131) Does SQLite open `spec` as an in-memory (or private temporary) database?
/// `:memory:`; `""` (a private temporary database, deleted on close); and the URI forms the store
/// accepts (rusqlite opens with `SQLITE_OPEN_URI`), parsed as SQLite parses them: the fragment
/// (`#…`) dropped first, an optional `//` authority, the filename and every query key and value
/// percent-decoded, and the LAST `mode` / `vfs` option winning. A decoded filename `:memory:` or
/// empty, `mode=memory` or `vfs=memdb` is in memory.
pub(crate) fn in_memory_spec(spec: &str) -> bool {
    if spec == ":memory:" || spec.is_empty() {
        return true;
    }
    let Some(uri) = spec.strip_prefix("file:") else {
        return false;
    };
    let uri = uri.split_once('#').map_or(uri, |(u, _)| u);
    let (path, query) = uri.split_once('?').unwrap_or((uri, ""));
    let path = match path.strip_prefix("//") {
        // `file://<authority>/<path>`: SQLite takes the path after the authority.
        Some(rest) => rest.find('/').map_or("", |i| &rest[i..]),
        None => path,
    };
    let file = percent_decoded(path);
    if file.is_empty() || file == b":memory:" {
        return true;
    }
    let (mut mode, mut vfs) = (None, None);
    for kv in query.split('&').filter(|kv| !kv.is_empty()) {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        match percent_decoded(k).as_slice() {
            b"mode" => mode = Some(percent_decoded(v)),
            b"vfs" => vfs = Some(percent_decoded(v)),
            _ => {}
        }
    }
    mode.as_deref() == Some(b"memory".as_slice()) || vfs.as_deref() == Some(b"memdb".as_slice())
}

/// `%HH` decoded as SQLite's URI parser does: a `%00` ends the component (the rest is dropped);
/// any other byte (a `%` without two hex digits too) kept as is.
fn percent_decoded(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                // (review on #1765) SQLite drops the rest of the component at a `%00`.
                let byte = (h << 4) | l;
                if byte == 0 {
                    break;
                }
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// `<root>/<encoded-run-id>.ndjson`.
pub fn run_log_path(root: &Path, run_id: &str) -> PathBuf {
    root.join(format!("{}.ndjson", encode_run_id(run_id)))
}

/// Chunk-level streaming events, excluded from the log (see the module docs).
///
/// Matched on the ENUM, before any serialization. These variants are the overwhelming majority of all
/// emissions — a CLI's stdout arrives as thousands of `CliOutputDelta` chunks per run — so encoding one
/// to JSON just to read its `type` and throw it away is work done on the single-writer actor thread,
/// the thread that drives every run in the process. Doing exactly that was a measured regression: a
/// governed-run test blew its 8s budget and its binary went 20s → 47s. Deciding on the variant costs a
/// discriminant compare.
///
/// [`high_volume_type_names`] holds the same set as the `type` strings the log stores, and
/// `the_two_spellings_of_the_exclusion_set_agree` pins them together.
fn is_high_volume(ev: &CoreEvent) -> bool {
    matches!(
        ev,
        CoreEvent::CliOutputDelta { .. }
            | CoreEvent::ChatDelta { .. }
            | CoreEvent::TerminalOutput { .. }
            | CoreEvent::Heartbeat
    )
}

/// The exclusion set spelled as the tagged `type` names that appear in the log — the vocabulary a
/// reader of the NDJSON sees, and what the docs and tests talk in.
#[cfg(test)]
const fn high_volume_type_names() -> [&'static str; 4] {
    ["cliOutputDelta", "chatDelta", "terminalOutput", "heartbeat"]
}

/// The run a tagged event belongs to, read out of the JSON rather than re-matched per variant.
///
/// Most variants carry `session`; campaign node events carry the node's run as `runId`. Deriving
/// the key from the emitted object means a NEW variant that follows the convention is logged
/// automatically — a second hand-written 125-arm match would be a second thing to forget.
/// `None` ⇒ not run-scoped (chat, terminal, campaign-level), so not part of any run's evidence.
///
/// The key is `runId`, not `run_id`, because the emitted JSON is camelCase throughout. An earlier
/// cut of this function looked for `run_id` — a key `to_json` emits nowhere — so both campaign node
/// events were dropped from every run's history while the code read as though it handled them.
/// `campaign_node_events_are_routed_to_their_run` pins the live spelling.
pub fn run_key(json: &serde_json::Value) -> Option<&str> {
    json.get("session")
        .and_then(|v| v.as_str())
        .or_else(|| json.get("runId").and_then(|v| v.as_str()))
}

/// One unit of work for the writer thread: a fully-resolved destination and the exact line to append.
///
/// The PATH is resolved on the calling thread, not the writer's, so a single shared writer can serve
/// any number of `Core`s with different log roots.
enum LogMsg {
    Record {
        path: PathBuf,
        /// The run the line belongs to, for the gap record the writer may have to write first.
        run_id: String,
        /// The record's own `seq` and `ts`: if it is lost, the gap carries them (core#2051).
        seq: u64,
        ts: u64,
        line: String,
    },
    /// Round-trip barrier: everything queued before this has been written when the reply lands.
    Flush(std::sync::mpsc::Sender<()>),
}

/// Handle to the single background writer thread, started on first use.
static WRITER: std::sync::OnceLock<std::sync::mpsc::Sender<LogMsg>> = std::sync::OnceLock::new();

/// How many per-run file handles the writer keeps open before dropping the cache. Bounded because a
/// daemon outlives thousands of runs; dropped wholesale rather than LRU-evicted because reopening is
/// cheap and the access pattern (a handful of concurrent runs) makes a precise policy pointless.
pub(crate) const HANDLE_CACHE_CAP: usize = 64;

/// The writer thread's sender, starting it on first use.
///
/// Why a thread at all: `emit` runs on the SINGLE-WRITER ACTOR, the thread that owns the store and
/// drives every run in the process. Doing `create_dir_all` + `open` + `write` + `close` inline there
/// put filesystem latency on the critical path of every event and serialized all runs behind it — a
/// measured regression (one governed-run test's 8s budget started blowing) and not a cost an audit
/// trail is allowed to impose. Handing the line to a channel keeps the actor's work to a JSON encode
/// and a send.
///
/// Ordering survives the move: `ts` and `seq` are stamped on the ACTOR thread before the send, and the
/// channel is FIFO, so the file's order is the emission order.
fn writer() -> &'static std::sync::mpsc::Sender<LogMsg> {
    WRITER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<LogMsg>();
        std::thread::Builder::new()
            .name("wicked-event-log".into())
            .spawn(move || {
                // `None` = this path was tried and could not be opened. Remembering the FAILURE
                // matters as much as remembering the handle: a log root that is unwritable (read-only
                // volume, wrong ownership, sandbox) is unwritable for the whole run, and without this
                // every event pays a fresh `create_dir_all` + `open` that is going to fail again.
                let mut open: std::collections::HashMap<PathBuf, Option<std::fs::File>> =
                    std::collections::HashMap::new();
                while let Ok(msg) = rx.recv() {
                    match msg {
                        LogMsg::Flush(reply) => {
                            let _ = reply.send(());
                        }
                        LogMsg::Record {
                            path,
                            run_id,
                            seq,
                            ts,
                            line,
                        } => {
                            if open.len() >= HANDLE_CACHE_CAP {
                                open.clear();
                            }
                            let slot = match open.entry(path.clone()) {
                                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                                std::collections::hash_map::Entry::Vacant(e) => {
                                    // Best-effort: an unwritable log costs the record, never the run.
                                    let opened = path.parent().and_then(|parent| {
                                        std::fs::create_dir_all(parent).ok()?;
                                        std::fs::OpenOptions::new()
                                            .create(true)
                                            .append(true)
                                            .open(&path)
                                            .ok()
                                    });
                                    e.insert(opened)
                                }
                            };
                            match slot {
                                Some(f) => write_record(f, &path, &run_id, seq, ts, &line),
                                // (core#2051) Lost, and counted, so a reader is told.
                                None => note_lost(&path, seq, ts),
                            }
                        }
                    }
                }
            })
            .expect("spawn event-log writer");
        tx
    })
}

/// The `type` of the record that stands for lost records (core#2051, module docs).
pub const GAP_TYPE: &str = "eventLogGap";

/// Records lost for one log and not yet written into it as a gap (core#2051).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Lost {
    count: u64,
    /// `seq` and `ts` of the last lost record: the gap record's own.
    seq: u64,
    ts: u64,
}

/// Lost records per log path. Only ever locked for a lookup or an update, never across I/O, so a
/// reader can always take it.
static LOST: OnceLock<Mutex<HashMap<PathBuf, Lost>>> = OnceLock::new();

fn lost_records() -> std::sync::MutexGuard<'static, HashMap<PathBuf, Lost>> {
    LOST.get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// (core#2101) Records ever lost per log path. Only ever grows: the gap a later write puts in the
/// file marks a loss, it does not undo it.
static LOST_EVER: OnceLock<Mutex<HashMap<PathBuf, u64>>> = OnceLock::new();

fn lost_ever() -> std::sync::MutexGuard<'static, HashMap<PathBuf, u64>> {
    LOST_EVER
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Count one lost record for `path`.
fn note_lost(path: &Path, seq: u64, ts: u64) {
    *lost_ever().entry(path.to_path_buf()).or_insert(0) += 1;
    let mut lost = lost_records();
    let entry = lost
        .entry(path.to_path_buf())
        .or_insert(Lost { count: 0, seq, ts });
    entry.count += 1;
    if seq >= entry.seq {
        entry.seq = seq;
        entry.ts = ts;
    }
}

/// The losses for `path` not yet written into it.
fn pending_lost(path: &Path) -> Option<Lost> {
    lost_records().get(path).copied()
}

/// `written` is now in the file: take its count off `path`'s pending losses.
fn settle_lost(path: &Path, written: Lost) {
    let mut lost = lost_records();
    if let Some(entry) = lost.get_mut(path) {
        entry.count = entry.count.saturating_sub(written.count);
        if entry.count == 0 {
            lost.remove(path);
        }
    }
}

/// The gap record for `lost` records of `run_id` (see the module docs).
fn gap_record(run_id: &str, lost: Lost) -> serde_json::Value {
    serde_json::json!({
        "type": GAP_TYPE,
        "session": run_id,
        "reason": "writeFailed",
        "dropped": lost.count,
        "seq": lost.seq,
        "ts": lost.ts,
    })
}

/// Write one record to its open log, its pending gap first (core#2051).
///
/// The gap goes on its own line (a leading newline), so the fragment a failed write may have left
/// cannot swallow it; a blank line is skipped by every reader. If the gap cannot be written, THIS
/// record is not written either and is counted lost too: a record never lands ahead of its gap.
fn write_record(f: &mut impl Write, path: &Path, run_id: &str, seq: u64, ts: u64, line: &str) {
    if let Some(lost) = pending_lost(path) {
        let gap = format!("\n{}\n", gap_record(run_id, lost));
        if f.write_all(gap.as_bytes()).is_err() {
            note_lost(path, seq, ts);
            return;
        }
        settle_lost(path, lost);
    }
    // The whole `line + '\n'` in ONE `write_all`: a lone small append is atomic on POSIX
    // (`O_APPEND`) and Windows (`FILE_APPEND_DATA`), so no concurrent writer can interleave a
    // partial line.
    if f.write_all(line.as_bytes()).is_err() {
        note_lost(path, seq, ts);
    }
}

/// Epoch millis now; `0` on a clock before the epoch.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Block until every record queued so far has hit disk. Called before a read so a caller cannot
/// observe a history that is missing events it just emitted. Returns whether the barrier was reached
/// (`false`: it timed out, or the writer is gone).
#[must_use = "a barrier that was not reached means records may still be queued"]
pub fn flush() -> bool {
    flush_within(FLUSH_BOUND)
}

/// [`flush`], waiting at most `within`.
#[must_use = "a barrier that was not reached means records may still be queued"]
pub(crate) fn flush_within(within: std::time::Duration) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    writer().send(LogMsg::Flush(tx)).is_ok() && await_barrier(&rx, within)
}

/// (core#2101) How many records the writer has lost under `root` in this process (a log it could
/// not open or write), including those a later gap in the file marks: that output is not on disk.
pub(crate) fn losses_under(root: &Path) -> u64 {
    lost_ever()
        .iter()
        .filter(|(path, _)| path.starts_with(root))
        .map(|(_, n)| n)
        .sum()
}

/// How long a read waits for the writer to drain.
const FLUSH_BOUND: std::time::Duration = std::time::Duration::from_secs(5);

/// core#2183: [`flush`] for a test. The writer is shared by every test in the process, so on a
/// loaded runner it can take longer than [`FLUSH_BOUND`] to drain; a test waits up to 60 s, and
/// the runtime bound is unchanged.
#[cfg(test)]
#[must_use = "a barrier that was not reached means records may still be queued"]
pub(crate) fn flush_for_test() -> bool {
    flush_within(std::time::Duration::from_secs(60))
}

/// Did the writer answer the barrier within `within`? `false` when it is silent or gone.
fn await_barrier(rx: &std::sync::mpsc::Receiver<()>, within: std::time::Duration) -> bool {
    rx.recv_timeout(within).is_ok()
}

/// The envelope `seq` of a recorded line, if it carries one.
fn seq_of(v: &serde_json::Value) -> Option<u64> {
    v.get("seq").and_then(|s| s.as_u64())
}

/// Every parseable record in a raw NDJSON log, in file order. Unparseable lines are skipped rather
/// than failing the read: a torn final line from a crash mid-append must not make the preceding
/// history unreadable — and must not stop a restarted engine from seeding its counter off it.
fn parse_log(raw: &str) -> Vec<serde_json::Value> {
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// What a fresh engine finds in a run's log before writing its first record for that run.
struct PriorHistory {
    /// The largest `seq` already recorded — where the counter must continue from. `None` when the
    /// log is absent or holds no parseable record, i.e. the run has no history to continue.
    max_seq: Option<u64>,
    /// The file ends mid-line: a crash mid-append left a fragment with no terminating newline.
    torn_tail: bool,
}

/// A run's log as text, tolerant of a torn multi-byte character.
///
/// A crash mid-append can cut a UTF-8 sequence in the final line, leaving the file invalid UTF-8.
/// `read_to_string` refuses the WHOLE file for that one byte — a complete history would read as
/// empty, and a restarted engine, finding "no history", would seed nothing and restart `seq` at 0:
/// the very failure this module fixes, back through a side door. Lossy decoding confines the damage
/// to the torn line, which is unparseable either way and already skipped. `None` ⇒ no log.
fn read_log(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Inspect a run's log once, on the first record this engine writes for it.
///
/// Reads the whole file rather than seeking to its tail: a torn trailing line (crash mid-append) or
/// a log a pre-#408 engine wrote across a restart (a second `seq` run starting at 0 AFTER the higher
/// values) both defeat "the last line is the max". It runs once per run per engine lifetime — a
/// per-run file of tens of KB — not once per event, so the cost stays off the emission path.
fn inspect_log(path: &Path) -> PriorHistory {
    let Some(raw) = read_log(path) else {
        return PriorHistory {
            max_seq: None,
            torn_tail: false,
        };
    };
    PriorHistory {
        max_seq: parse_log(&raw).iter().filter_map(seq_of).max(),
        torn_tail: !raw.is_empty() && !raw.ends_with('\n'),
    }
}

/// The largest `seq` already recorded in the log at `path` — where a fresh engine's counter must
/// continue from for that run. `None` when the log is absent or holds no parseable record. Test-only
/// accessor over [`inspect_log`]; nothing outside the tests needs the max on its own.
#[cfg(test)]
fn persisted_max_seq(path: &Path) -> Option<u64> {
    inspect_log(path).max_seq
}

/// Log paths this PROCESS has already appended to, and the lock every record is stamped under.
///
/// Process-wide, like [`SEQ`], and for the same reason: "the engine that wrote the previous record
/// is gone" is a property of the process, not of any one [`EventSink`] — and it is what lets
/// [`append`] keep its plain `(root, event)` signature while still seeding. First touch of a path
/// in this process ⇒ consult the persisted history. One entry per run the process touches over its
/// lifetime, a few dozen bytes each — the same growth the writer's handle cache is bounded against,
/// and the same order of magnitude as the run ids the store already holds.
///
/// The guard is held from the first-touch check through the seed, the `seq` allocation AND the
/// enqueue — one critical section per record. That is what makes the guarantee hold for ANY set of
/// callers rather than only the single actor thread: a concurrent `append` for the same run cannot
/// slip in between another caller's first touch and its seed and stamp below the persisted max (an
/// earlier cut released the lock after the check — review of #420, F2), and `seq` order, the
/// writer's FIFO order and therefore file order are one and the same. Uncontended in production
/// (every emit is on the actor thread), so the cost is one lock/unlock pair per record.
static CONTINUED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();

/// Queue one event for its run's log under `root`. Returns whether a record was ENQUEUED — the write
/// itself happens on the writer thread, so this is not a durability acknowledgement (use [`flush`]).
///
/// The FIRST record this process writes for a run is where the persisted history is consulted: the
/// process-wide counter is raised past the run's largest recorded `seq`, so a daemon restart cannot
/// make the new events sort before the old ones (core#408), and — when there WAS history — the
/// record is stamped `daemonRestarted: true`. Every later record for that run is a plain append. The
/// state lives in this module, under [`CONTINUED`]'s lock, rather than in a caller-supplied argument
/// so that every path to the log, including this public one, upholds the guarantee by construction —
/// for concurrent callers too.
///
/// `false` means one of three things: the event was a declared streaming exclusion, it was not
/// run-scoped, or the writer channel is gone. Best-effort throughout: a full disk or a permissions
/// problem costs the record, never the run and never the live fanout.
pub fn append(root: &Path, ev: &CoreEvent) -> bool {
    // Cheapest test first, and deliberately BEFORE `to_json`: the excluded variants outnumber
    // everything else by orders of magnitude, and this runs on the actor thread.
    if is_high_volume(ev) {
        return false;
    }
    let mut json = ev.to_json();
    let Some(run_id) = run_key(&json).map(str::to_string) else {
        return false;
    };
    let path = run_log_path(root, &run_id);
    // Capture time, taken before the critical section: it is when the event happened, not when the
    // record won the lock. (`ts` was never an order — `seq` is.)
    let ts = now_ms();
    // One critical section: first-touch check → seed → stamp → enqueue (see `CONTINUED`).
    let mut touched = CONTINUED
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    // First record THIS process writes for the run: continue from wherever the run's history already
    // reached. No flush of the writer queue is needed here — anything still queued for this run was
    // stamped by this same process's counter, which is already past it; only a PREVIOUS process's
    // records (on disk) can be ahead of the counter.
    let prior = if touched.contains(&path) {
        None
    } else {
        let prior = inspect_log(&path);
        if let Some(max) = prior.max_seq {
            SEQ.fetch_max(max.saturating_add(1), Ordering::Relaxed);
        }
        touched.insert(path.clone());
        Some(prior)
    };
    let restarted = prior.as_ref().is_some_and(|p| p.max_seq.is_some());
    let torn_tail = prior.as_ref().is_some_and(|p| p.torn_tail);
    // Stamped HERE, on the emitting thread, not on the writer: `seq` must reflect emission order,
    // which does not survive being assigned after a queue hop.
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    if let Some(obj) = json.as_object_mut() {
        obj.insert("ts".to_string(), serde_json::json!(ts));
        obj.insert("seq".to_string(), serde_json::json!(seq));
        if restarted {
            obj.insert("daemonRestarted".to_string(), serde_json::json!(true));
        }
    }
    // A torn trailing line (the crash that precedes a restart) has no newline. Appending straight
    // after it would glue THIS record — the seeded, marked first one after the restart — onto the
    // fragment, and the reader would drop both as one unparseable line. Start on a fresh line
    // instead: the fragment stays its own unparseable line, which the reader already skips, so the
    // crash still costs exactly the torn record and nothing after it.
    let line = if torn_tail {
        format!("\n{json}\n")
    } else {
        format!("{json}\n")
    };
    let enqueued = writer()
        .send(LogMsg::Record {
            path: path.clone(),
            run_id,
            seq,
            ts,
            line,
        })
        .is_ok();
    drop(touched);
    if !enqueued {
        // (core#2051) The writer is gone: the record is lost and counted. Every read now rejects at
        // its barrier, so no reader is handed a prefix.
        note_lost(&path, seq, ts);
    }
    // (program DES-PLUGIN-EVENTS §3.1) The lifecycle set is mirrored onto the bus, stamped with
    // the same seq, so a bus row and the log record it mirrors name one event.
    if enqueued {
        crate::run_mirror::mirror(&json, seq, ts);
    }
    enqueued
}

/// Read a run's recorded events, oldest first — in FILE order. Missing log ⇒ empty (a run that never
/// emitted, or one from before this existed — not an error). Unparseable lines are skipped rather
/// than failing the read: a torn final line from a crash mid-append must not make the preceding
/// history unreadable.
///
/// (core#2051) Lost records read as the `eventLogGap` record the writer put into the file. A barrier
/// that was not reached, a log that exists but cannot be read, or lost records the file does not mark
/// yet, is an `Err`, never a history that looks complete (see the module docs).
///
/// File order IS the emission order: the log is append-only with one writer (the FIFO writer thread,
/// fed under the same lock that allocates `seq`), so nothing else can be — and the reader therefore
/// never reorders. `seq` is the contract consumers read (strictly increasing within the run, its
/// tail the latest event) and for every log written since #408 it agrees with file order by
/// construction; it is NOT a sort key. An earlier cut sorted by `seq` "for robustness", and that is
/// exactly what turned a pre-#408 restart — the counter reset to 0, so a second `seq` run AFTER
/// higher values — into the reported interleaving. A repeated value is detectable; a gapped one is
/// not (the old counter was process-wide, so a run that was not the daemon's first has gaps
/// everywhere, and the second run can fall entirely into one — review of #420, F1). The only rule
/// that reads every such log back as emitted is to leave the order alone.
pub fn read_run(root: &Path, run_id: &str) -> std::io::Result<Vec<serde_json::Value>> {
    // Drain the writer first: without this a caller could read back a history missing the events it
    // just emitted, purely because they were still in the queue.
    read_run_after(root, run_id, flush)
}

/// [`read_run`] after `barrier` (core#2051): a barrier that was not reached, a log that exists but
/// cannot be read, or lost records the log does not mark yet, is an error rather than a history that
/// looks complete. Only gaps already in the file are returned, so every `seq` a reader sees is durable.
fn read_run_after(
    root: &Path,
    run_id: &str,
    barrier: impl FnOnce() -> bool,
) -> std::io::Result<Vec<serde_json::Value>> {
    if !barrier() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "the event log writer did not drain in time; the run's history may be incomplete",
        ));
    }
    let path = run_log_path(root, run_id);
    // The losses FIRST, then the file: the writer puts a gap into the file before it takes it off this
    // map, so a gap read here as pending is either still pending or already in the file read below.
    let pending = pending_lost(&path);
    let events = match std::fs::read(&path) {
        Ok(bytes) => parse_log(&String::from_utf8_lossy(&bytes)),
        // No file at that path (its directory may not exist, or not be a directory): no history.
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Vec::new()
        }
        Err(e) => return Err(e),
    };
    if let Some(lost) = pending {
        // In the file already if ANY entry sits at or above its `seq`: the writer never writes a
        // record while a gap is pending, and a later loss before the gap lands widens the same gap
        // to a higher `seq` (round 2 of #2052). This process's `seq` is past every older record.
        let written = events
            .iter()
            .any(|v| seq_of(v).is_some_and(|s| s >= lost.seq));
        // Not in the file yet: the read cannot vouch for the history. It is never answered with a
        // gap the file does not hold, because that gap's `seq` is not durable: a restart would drop
        // it, seed the counter from the file and hand the same `seq` to a real event, and a reader
        // that took the gap as its cursor would skip that event (R-B on #2052).
        if !written {
            return Err(std::io::Error::other(format!(
                "{} record(s) of this run's event log were lost and are not yet marked in the log; \
                 its history is incomplete",
                lost.count
            )));
        }
    }
    Ok(events)
}

/// The `type` of the one event the engine emits per LAUNCH — `pipeline::plan_and_distribute` and
/// the actor's launch handler each emit exactly one, and a resume, a redrive or a re-plan emits
/// none. `the_launch_marker_matches_the_emitted_event_type` pins the spelling against the event's
/// own JSON so this cannot drift into a silent no-match.
const LAUNCH_TYPE: &str = "sessionStarted";

/// When a run's CURRENT life LAUNCHED, in epoch millis: the `ts` of its last `sessionStarted`
/// record, else of its first record.
///
/// The run's launch clock, for the callers that need to date a run against the filesystem — the
/// deliverable floor's freshness half (`path_policy::missing_deliverables`, core#640), which has to
/// tell this run's output from a prior run's leftover in a write root both runs were handed.
///
/// **The LAST launch marker, not the first record** (review of PR #674, HIGH). A run id may be
/// re-launched once its prior life is terminal — `LaunchRun` allows it and deliberately clears that
/// life's governance dir so a stale Deny cannot fail the new run. This log is NOT cleared with it
/// (an audit trail has to outlive the run — see the module docs), so the first record belongs to
/// the FIRST life, and dating a relaunch against it would admit the previous life's leftovers: the
/// core#640 defect, surviving on exactly the path the engine invites. Every launch appends its own
/// marker, so the last one is the current life's start.
///
/// Within one life it is still the earliest thing that life emitted, before any unit could write
/// anything, and a resume or a redrive appends no marker — so a resumed run keeps its ORIGINAL
/// launch stamp, which is what a freshness floor wants: never newer than the run's own earlier
/// output.
///
/// The first-record fallback covers a log with no marker at all (a pre-#674 log, a hand-truncated
/// one): same value this function used to return.
///
/// `None` when the run has no log yet, the file cannot be read, or nothing in it carries a numeric
/// `ts`. Callers decide what an undatable run means; this function never guesses a stamp.
pub(crate) fn run_started_ms(root: &Path, run_id: &str) -> Option<i64> {
    // Same reason [`read_run`] drains first: a caller must not read a log that is missing records
    // already handed to the writer. A barrier that was not reached still reads the file: this
    // returns the CURRENT life's launch marker unless that marker itself is still queued (the writer
    // stalled since launch), and refusing instead would fail a phase on a stall (core#2051).
    let _ = flush();
    let raw = read_log(&run_log_path(root, run_id))?;
    let ts_of = |line: &str| {
        serde_json::from_str::<serde_json::Value>(line)
            .ok()
            .and_then(|v| v.get("ts")?.as_i64())
    };
    let mut first = None;
    let mut launched = None;
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        // (core#2051) A gap stands for lost records; it is not the run's own first record.
        let gap = line.contains(GAP_TYPE)
            && serde_json::from_str::<serde_json::Value>(line)
                .is_ok_and(|v| v.get("type").and_then(|t| t.as_str()) == Some(GAP_TYPE));
        if first.is_none() && !gap {
            first = ts_of(line);
        }
        // Substring pre-filter, then the real field check: JSON-parsing every line of a multi-MB
        // log per floor evaluation is work on the actor thread, and keying on the serialized field
        // ORDER instead would be a textual assumption one `json!` edit could break.
        if line.contains(LAUNCH_TYPE) {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            if v.get("type").and_then(|t| t.as_str()) == Some(LAUNCH_TYPE) {
                launched = v.get("ts").and_then(|t| t.as_i64()).or(launched);
            }
        }
    }
    launched.or(first)
}

/// The live subscriber list PLUS the durable log, bundled so the actor's single emit point reaches
/// both through one `&mut` argument.
///
/// This exists because of a borrow, not a taxonomy: the emit closure is passed alongside `&mut store`
/// to the same call, so the sink cannot capture the store — but it CAN own a log root that needs no
/// store. Bundling here also means every one of the actor's emissions is recorded by construction;
/// there is no second path an event could take to the socket while skipping the log.
#[derive(Default)]
pub struct EventSink {
    /// Ask state belongs to this actor, and is released with it even on unwinding.
    pub(crate) asks: crate::ask::Registry,
    subscribers: Vec<std::sync::mpsc::Sender<CoreEvent>>,
    /// Where this sink records. `None` ⇒ fan out only, for embedders and tests that want no
    /// filesystem writes.
    root: Option<PathBuf>,
    /// (core#1131) With no `root`: when each run's CURRENT life launched (the epoch millis of its
    /// last `sessionStarted`, as [`run_started_ms`] reads it from a log), kept in memory so an
    /// in-memory core's deliverable floor can still date its output. A relaunch replaces the stamp;
    /// a resume emits no marker and keeps it.
    launches: std::collections::HashMap<String, i64>,
}

impl EventSink {
    /// A sink that both fans out and records, under `root` (see [`log_root`]).
    pub fn persistent(root: PathBuf) -> Self {
        Self {
            subscribers: Vec::new(),
            root: Some(root),
            asks: Default::default(),
            launches: Default::default(),
        }
    }

    /// Where this sink records, if anywhere — the root [`run_started_ms`] and [`read_run`] read
    /// back through. `None` for a fanout-only sink (an embedder, or a test that wants no
    /// filesystem writes), and a caller that needs the durable trail has to handle that.
    pub(crate) fn log_root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    /// (core#1131) A sink with no root: when `run_id`'s current life launched, as this sink saw
    /// its `sessionStarted`. `None` for a run it never saw launch (an embedder that drives the
    /// fold directly) — and always for a recording sink, whose log is the record.
    pub(crate) fn launched_ms(&self, run_id: &str) -> Option<i64> {
        self.launches.get(run_id).copied()
    }

    /// Resolve displayed asks and discard queued asks before the actor exits.
    pub(crate) fn close_asks(&mut self) {
        for resolved in self.asks.drain() {
            self.emit(resolved);
        }
    }

    /// Register a live subscriber.
    pub fn push(&mut self, s: std::sync::mpsc::Sender<CoreEvent>) {
        self.subscribers.push(s);
    }

    /// Record then fan out, dropping subscribers whose receiver has hung up.
    ///
    /// Recording happens FIRST and unconditionally: the whole point of FINDING-014 is that the trail
    /// must not depend on anyone listening, so a run with zero subscribers still produces complete
    /// evidence.
    pub fn emit(&mut self, ev: CoreEvent) {
        if let Some(root) = &self.root {
            append(root, &ev);
        } else if let CoreEvent::SessionStarted { session, .. } = &ev {
            self.launches
                .insert(session.clone(), crate::interaction::now_millis());
        }
        self.subscribers.retain(|s| s.send(ev.clone()).is_ok());
        if let CoreEvent::RunCancelled { session, .. }
        | CoreEvent::SessionFailed { session, .. }
        | CoreEvent::SessionCompleted { session } = &ev
        {
            for resolved in self.asks.close_run(session) {
                self.emit(resolved);
            }
        }
    }
}

impl Drop for EventSink {
    fn drop(&mut self) {
        // Also release questions on an abnormal actor exit; never touch another actor's queue.
        self.close_asks();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_ask(sink: &mut EventSink, run: &str) -> (crate::AskTicket, Option<CoreEvent>) {
        sink.asks.open(
            crate::mcp_gate::McpUnit {
                run_id: run.into(),
                ord: 3,
                attempt: 2,
                seat: "claude".into(),
                scope: "scope".into(),
                phase: "unit-3".into(),
                phase_id: "build".into(),
                catalog: String::new(),
                role: crate::workflow::PhaseRole::Creator,
                posture: crate::write_posture::WritePosture::Full,
                mode: crate::mcp_gate::McpMode::Ask,
                decisions_path: "/unused".into(),
                db_path: String::new(),
                estate: Default::default(),
                apps: None,
                recall_only: false,
            },
            crate::AskRequest {
                question: "Continue?".into(),
                choices: None,
                recommended: None,
                multi: None,
            },
        )
    }

    #[test]
    fn ask_terminal_frames_close_open_question_and_drop_queue_after_recording_and_fanout() {
        for kind in ["cancelled", "failed", "completed"] {
            let root = tmp(&format!("ask-terminal-{kind}"));
            let run = format!("ask-terminal-{kind}");
            let other_run = format!("ask-other-{kind}");
            let mut sink = EventSink::persistent(root.clone());
            let (tx, rx) = std::sync::mpsc::channel();
            sink.push(tx);
            let (first, created) = open_ask(&mut sink, &run);
            sink.emit(created.unwrap());
            let (second, created) = open_ask(&mut sink, &run);
            assert!(created.is_none());
            let (other, _) = open_ask(&mut sink, &other_run);
            let terminal = match kind {
                "cancelled" => CoreEvent::RunCancelled {
                    session: run.clone(),
                    tool_children_killed: 0,
                },
                "failed" => CoreEvent::SessionFailed {
                    session: run.clone(),
                    ord: 3,
                },
                _ => CoreEvent::SessionCompleted {
                    session: run.clone(),
                },
            };
            let terminal_type = terminal.to_json()["type"].clone();
            sink.emit(terminal);
            let records = read_run(&root, &run);
            let live: Vec<_> = rx.try_iter().map(|ev| ev.to_json()).collect();
            assert_eq!(records.len(), 3);
            assert_eq!(live.len(), 3);
            assert_eq!(records[0]["type"], "elicitationCreated");
            assert_eq!(records[0]["elicitationId"], first.elicitation_id);
            assert_eq!(records[1]["type"], terminal_type);
            for (record, frame) in records.iter().zip(&live) {
                assert_eq!(record["type"], frame["type"]);
                assert_eq!(record["elicitationId"], frame["elicitationId"]);
            }
            for ticket in [&first, &second] {
                assert!(!sink.asks.is_open(&ticket.elicitation_id));
                assert!(sink.asks.close(&ticket.elicitation_id, "timeout").is_none());
            }
            let resolved = &records[2];
            assert_eq!(resolved["elicitationId"], first.elicitation_id);
            assert_eq!(resolved["type"], "elicitationResolved");
            assert_eq!(resolved["action"], "cancel");
            assert_eq!(resolved["reason"], "teardown");
            assert!(resolved.get("answer").is_none());
            assert!(resolved["heldMs"].is_u64());
            assert!(!records
                .iter()
                .any(|ev| ev["elicitationId"] == second.elicitation_id));
            assert!(sink.asks.close_run(&run).is_empty());
            assert!(sink.asks.is_open(&other.elicitation_id));
            sink.asks.close_run(&other_run);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn ask_sink_unwind_teardown_does_not_touch_another_engines_same_run_queue() {
        let root = tmp("ask-sink-unwind");
        let run = "same-run";
        let mut other = EventSink::default();
        let (other_first, _) = open_ask(&mut other, run);
        let (other_queued, created) = open_ask(&mut other, run);
        assert!(created.is_none());
        let (tx, rx) = std::sync::mpsc::channel();
        let mut sink = EventSink::persistent(root.clone());
        sink.push(tx);
        let (first, created) = open_ask(&mut sink, run);
        assert!(
            created.is_some(),
            "each engine has its own queue even for the same run id"
        );
        sink.emit(created.unwrap());
        let (queued, created) = open_ask(&mut sink, run);
        assert!(created.is_none());
        assert!(std::panic::catch_unwind(move || {
            let _sink = sink;
            panic!("simulate abnormal actor exit");
        })
        .is_err());
        let records = read_run(&root, run);
        let live: Vec<_> = rx.try_iter().map(|event| event.to_json()).collect();
        for frames in [&records, &live] {
            assert_eq!(frames.len(), 2, "{frames:?}");
            assert_eq!(frames[0]["elicitationId"], first.elicitation_id);
            assert_eq!(frames[1]["elicitationId"], first.elicitation_id);
            assert_eq!(frames[1]["action"], "cancel");
            assert_eq!(frames[1]["reason"], "teardown");
            assert!(!frames
                .iter()
                .any(|event| event["elicitationId"] == queued.elicitation_id));
        }
        assert!(other.asks.is_open(&other_first.elicitation_id));
        assert!(!other.asks.is_open(&other_queued.elicitation_id));
        let promoted = other
            .asks
            .close(&other_first.elicitation_id, "timeout")
            .unwrap();
        assert_eq!(
            promoted[1].to_json()["elicitationId"],
            other_queued.elicitation_id
        );
        other.close_asks();
        assert!(other.asks.drain().is_empty(), "teardown is idempotent");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn ask_created_frame_is_recorded_before_its_resolution() {
        let root = tmp("ask-created-resolved");
        let mut sink = EventSink::persistent(root.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        sink.push(tx);
        let run = "ask-created-resolved";
        let (ticket, created) = open_ask(&mut sink, run);
        // Even if the registry entry is already closed, the durable question must survive.
        let resolved = sink.asks.close(&ticket.elicitation_id, "timeout").unwrap();
        sink.emit(created.unwrap());
        for resolved in resolved {
            sink.emit(resolved);
        }
        let records = read_run(&root, run);
        let live: Vec<_> = rx.try_iter().map(|ev| ev.to_json()).collect();
        for frames in [&records, &live] {
            assert_eq!(frames.len(), 2);
            assert_eq!(frames[0]["type"], "elicitationCreated");
            assert_eq!(frames[1]["type"], "elicitationResolved");
            assert_eq!(frames[0]["elicitationId"], ticket.elicitation_id);
            assert_eq!(frames[1]["elicitationId"], ticket.elicitation_id);
        }
        let _ = std::fs::remove_dir_all(root);
    }

    /// A scratch log root. No env var and no thread-local: the root is a plain argument now, so tests
    /// are isolated by construction and can run in parallel with nothing to restore.
    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wicked-evlog-test-{name}"));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// (core#640) The run's launch clock, for the deliverable floor's freshness half: within one
    /// life it is the `ts` of the earliest record, so a resumed run keeps its ORIGINAL launch and
    /// its own earlier output never reads as a prior run's leftover. A run with no log has no
    /// clock — never a guess.
    #[test]
    fn a_runs_launch_clock_is_its_first_records_stamp() {
        let root = tmp("launch-clock");
        assert_eq!(
            run_started_ms(&root, "run-never-launched"),
            None,
            "a run with no log has no launch clock, and the caller must handle that"
        );
        let mut sink = EventSink::persistent(root.clone());
        assert_eq!(sink.log_root(), Some(root.as_path()));
        sink.emit(CoreEvent::UnitDone {
            session: "run-clock".to_string(),
            ord: 0,
        });
        let first = run_started_ms(&root, "run-clock").expect("the launched run has a clock");
        // Later events never move it: the floor must not drift forward past output the run's own
        // earlier units produced.
        for ord in 1..4u32 {
            sink.emit(CoreEvent::UnitDone {
                session: "run-clock".to_string(),
                ord,
            });
        }
        assert_eq!(run_started_ms(&root, "run-clock"), Some(first));
        let records = read_run(&root, "run-clock");
        assert_eq!(
            records
                .first()
                .and_then(|r| r.get("ts"))
                .and_then(|t| t.as_i64()),
            Some(first),
            "the clock IS the first record's own stamp, not a re-read of `now`"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Review of PR #674, HIGH. A run id may be RE-LAUNCHED once its prior life is terminal, and
    /// this log is deliberately not cleared with that life's governance dir — an audit trail
    /// outlives the run. So the first record belongs to the FIRST life, and a deliverable floor
    /// dating a relaunch against it would admit the previous life's leftovers: the core#640 defect
    /// surviving on exactly the path the engine invites. Every launch appends its own marker, so
    /// the clock is the LAST one.
    #[test]
    fn a_relaunched_run_id_is_dated_from_its_latest_launch_not_its_first() {
        let root = tmp("relaunch-clock");
        let run = "run-relaunched";
        let launch = |ts: i64| {
            format!("{{\"type\":\"{LAUNCH_TYPE}\",\"session\":\"{run}\",\"problem\":\"p\",\"ts\":{ts},\"seq\":0}}\n")
        };
        let unit = |ts: i64| {
            format!(
                "{{\"type\":\"unitDone\",\"session\":\"{run}\",\"ord\":0,\"ts\":{ts},\"seq\":1}}\n"
            )
        };
        // Life one launched at 1000 and produced something at 2000; life two launched at 9000.
        std::fs::write(
            run_log_path(&root, run),
            format!("{}{}{}", launch(1_000), unit(2_000), launch(9_000)),
        )
        .unwrap();
        assert_eq!(
            run_started_ms(&root, run),
            Some(9_000),
            "the current life's launch, so life one's 2000-stamped output reads as stale"
        );

        // No marker at all (a pre-#674 log, or a hand-truncated one): the first record, exactly
        // what this function used to return.
        let legacy = "run-legacy";
        std::fs::write(
            run_log_path(&root, legacy),
            format!(
                "{{\"type\":\"unitDone\",\"session\":\"{legacy}\",\"ord\":0,\"ts\":4242,\"seq\":0}}\n"
            ),
        )
        .unwrap();
        assert_eq!(run_started_ms(&root, legacy), Some(4_242));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The marker is matched on the event's own wire `type`, so the spelling cannot drift into a
    /// silent no-match — which would put the clock back on the first record and quietly restore
    /// the relaunch hole above.
    #[test]
    fn the_launch_marker_matches_the_emitted_event_type() {
        let emitted = CoreEvent::SessionStarted {
            session: "run-x".to_string(),
            problem: "p".to_string(),
            workflow_id: None,
            cli_count: 1,
            governed: false,
            entity_mode: "shared".to_string(),
            assurance: Default::default(),
        }
        .to_json();
        assert_eq!(
            emitted.get("type").and_then(|t| t.as_str()),
            Some(LAUNCH_TYPE),
            "the one event the engine emits per launch is what the clock keys on"
        );
    }

    /// (core#1131) A sink with no root (an in-memory core) remembers when each run's current life
    /// launched, so its deliverable floor can date output; a relaunch replaces the stamp, another
    /// run keeps its own, and a recording sink keeps none (its log is the record).
    #[test]
    fn a_rootless_sink_remembers_each_runs_launch() {
        let started = |run: &str| CoreEvent::SessionStarted {
            session: run.to_string(),
            problem: "p".to_string(),
            workflow_id: None,
            cli_count: 1,
            governed: false,
            entity_mode: "shared".to_string(),
            assurance: Default::default(),
        };
        let mut sink = EventSink::default();
        assert_eq!(sink.launched_ms("r1"), None);
        let before = crate::interaction::now_millis();
        sink.emit(started("r1"));
        let first = sink.launched_ms("r1").expect("the launch is remembered");
        assert!(first >= before, "{first} >= {before}");
        assert_eq!(sink.launched_ms("r2"), None, "another run keeps its own");
        // (review on #1765) Launching another run keeps the first's; relaunching the first keeps
        // the other's.
        std::thread::sleep(std::time::Duration::from_millis(5));
        sink.emit(started("r2"));
        let second = sink.launched_ms("r2").expect("r2's launch");
        assert_eq!(sink.launched_ms("r1"), Some(first));
        std::thread::sleep(std::time::Duration::from_millis(5));
        sink.emit(started("r1"));
        assert!(
            sink.launched_ms("r1").unwrap() > first,
            "a relaunch replaces it"
        );
        assert_eq!(sink.launched_ms("r2"), Some(second));
        let root = tmp("rootless-launch");
        let mut recording = EventSink::persistent(root.clone());
        recording.emit(started("r3"));
        assert_eq!(recording.launched_ms("r3"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The whole point of the finding: a run with NO live subscriber must still leave a complete,
    /// ordered, timestamped trail. Under the old fanout-only `emit` this recorded nothing at all.
    ///
    /// Also pins the two properties an evidence reader depends on and that the old path could not
    /// offer: every record carries a capture-time `ts` (no time value exists anywhere in the domain
    /// model to recover it from later), and `seq` totally orders events that share a millisecond.
    #[test]
    fn unwatched_run_still_leaves_an_ordered_timestamped_trail() {
        let root = tmp("unwatched");
        let mut sink = EventSink::persistent(root.clone());
        assert!(sink.subscribers.is_empty(), "no listener, by construction");
        for ord in 0..25u32 {
            sink.emit(CoreEvent::UnitDone {
                session: "run-a".to_string(),
                ord,
            });
        }
        let got = read_run(&root, "run-a");
        assert_eq!(
            got.len(),
            25,
            "every emission recorded with nobody watching"
        );
        for (i, v) in got.iter().enumerate() {
            assert_eq!(v["type"], "unitDone");
            assert_eq!(v["ord"], i as u64, "read back in emit order");
            assert!(
                v["ts"].as_u64().unwrap_or(0) > 1_600_000_000_000,
                "capture-time epoch millis, not a placeholder: {v}"
            );
        }
        let seqs: Vec<u64> = got.iter().map(|v| v["seq"].as_u64().unwrap()).collect();
        let mut sorted = seqs.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(seqs, sorted, "seq is strictly increasing — a total order");
        // Deliberately NOT asserted: that this burst shares a millisecond. It usually does — which is
        // the reason `seq` exists at all, since `ts` alone cannot order a run — but it is a timing
        // incident, not a property, and asserting it would make the suite flaky on a slow filesystem.
        // The `seq` assertion above is the one that has to hold.
    }

    /// Two concurrent runs must not contaminate each other's evidence — the leakage property, at the
    /// log level. `run_key` routes by the event's OWN session id, and `encode_run_id` is injective, so
    /// no pair of run ids can land in one file.
    #[test]
    fn runs_are_isolated_and_non_run_events_are_not_attributed_to_any_run() {
        let root = tmp("isolation");
        let mut sink = EventSink::persistent(root.clone());
        sink.emit(CoreEvent::UnitDone {
            session: "org-a/repo".to_string(),
            ord: 1,
        });
        sink.emit(CoreEvent::UnitDone {
            session: "org-b/repo".to_string(),
            ord: 2,
        });
        // Not run-scoped: must not be filed under either run.
        sink.emit(CoreEvent::ChatClosed {
            chat: "c1".to_string(),
            reason: "requested".to_string(),
        });
        sink.emit(CoreEvent::RepoRegistered {
            repo_ref: "org-a/repo".to_string(),
        });
        let a = read_run(&root, "org-a/repo");
        let b = read_run(&root, "org-b/repo");
        assert_eq!(a.len(), 1, "run a sees only its own event: {a:?}");
        assert_eq!(b.len(), 1, "run b sees only its own event: {b:?}");
        assert_eq!(a[0]["ord"], 1);
        assert_eq!(b[0]["ord"], 2);
        assert_ne!(
            run_log_path(&root, "org-a/repo"),
            run_log_path(&root, "org-b/repo"),
            "distinct run ids ⇒ distinct files"
        );
        // A `/`-bearing run id must stay inside the root rather than escaping via the path.
        assert!(
            run_log_path(&root, "../../etc/passwd").starts_with(&root),
            "run ids are path-escaped, not interpolated"
        );
    }

    /// Two `Core`s on different stores must not share a log tree. This is the property that anchoring
    /// the root to the store buys, and the reason a full test run no longer writes into `~/.wicked`.
    #[test]
    fn separate_stores_get_separate_logs() {
        let a = tmp("store-a");
        let b = tmp("store-b");
        let mut sink_a = EventSink::persistent(a.clone());
        let mut sink_b = EventSink::persistent(b.clone());
        // SAME run id in both — only the root distinguishes them.
        sink_a.emit(CoreEvent::UnitDone {
            session: "shared-id".to_string(),
            ord: 7,
        });
        sink_b.emit(CoreEvent::UnitDone {
            session: "shared-id".to_string(),
            ord: 9,
        });
        let ra = read_run(&a, "shared-id");
        let rb = read_run(&b, "shared-id");
        assert_eq!(ra.len(), 1, "store a holds only its own: {ra:?}");
        assert_eq!(rb.len(), 1, "store b holds only its own: {rb:?}");
        assert_eq!(ra[0]["ord"], 7);
        assert_eq!(rb[0]["ord"], 9);
    }

    /// Streaming chunks are excluded, and the exclusion list is the whole of it — anything not on it is
    /// recorded. This is the test that would fail if someone widened the filter and quietly dropped
    /// real history.
    #[test]
    fn only_the_named_streaming_variants_are_excluded() {
        let root = tmp("filter");
        let mut sink = EventSink::persistent(root.clone());
        sink.emit(CoreEvent::CliOutputDelta {
            session: "r".to_string(),
            ord: 0,
            chunk: "noise".to_string(),
        });
        assert_eq!(
            read_run(&root, "r").len(),
            0,
            "delta chunks are not run history"
        );
        sink.emit(CoreEvent::UnitContextInjected {
            session: "r".to_string(),
            ord: 1,
            recipient_cli: "claude".to_string(),
            prior_units: vec![],
        });
        sink.emit(CoreEvent::SessionCompleted {
            session: "r".to_string(),
        });
        let got = read_run(&root, "r");
        assert_eq!(got.len(), 2, "everything else is recorded: {got:?}");
        assert_eq!(got[0]["type"], "unitContextInjected");
        assert_eq!(got[1]["type"], "sessionCompleted");
    }

    /// The exclusion set exists twice — as an enum match (what [`append`] actually filters on, chosen
    /// so no delta is ever serialized) and as `type` strings (what the module docs promise and what a
    /// reader of the log sees). Two spellings of one rule drift; this makes them fail loudly instead.
    #[test]
    fn the_two_spellings_of_the_exclusion_set_agree() {
        let excluded = [
            CoreEvent::CliOutputDelta {
                session: "r".to_string(),
                ord: 0,
                chunk: String::new(),
            },
            CoreEvent::ChatDelta {
                chat: "c".to_string(),
                cli_key: "claude".to_string(),
                text: String::new(),
            },
            CoreEvent::TerminalOutput {
                id: "t".to_string(),
                seq: 0,
                bytes_b64: String::new(),
            },
            CoreEvent::Heartbeat,
        ];
        let mut names: Vec<String> = Vec::new();
        for ev in &excluded {
            assert!(
                is_high_volume(ev),
                "{} is a documented exclusion but append would record it",
                ev.to_json()["type"]
            );
            names.push(ev.to_json()["type"].as_str().unwrap().to_string());
        }
        names.sort();
        let mut declared: Vec<String> = high_volume_type_names()
            .iter()
            .map(|s| s.to_string())
            .collect();
        declared.sort();
        assert_eq!(
            names, declared,
            "the variants append filters and the type names the docs/log use have diverged"
        );

        // And nothing load-bearing gets caught by the filter.
        for ev in [
            CoreEvent::SessionCompleted {
                session: "r".to_string(),
            },
            CoreEvent::UnitExecuting {
                session: "r".to_string(),
                ord: 0,
            },
        ] {
            assert!(
                !is_high_volume(&ev),
                "{} must never be filtered out of the evidence trail",
                ev.to_json()["type"]
            );
        }
    }

    /// Campaign node events name their run as `runId`, not `session`. They are the ONLY variants
    /// routed by the second key, so a wrong spelling there costs an entire class of history while
    /// every other test still passes — which is exactly what happened: `run_key` first looked for
    /// `run_id`, a key nothing emits, and both variants were dropped.
    #[test]
    fn campaign_node_events_are_routed_to_their_run() {
        let events = [
            CoreEvent::CampaignNodeStarted {
                campaign: "c1".to_string(),
                node: "n1".to_string(),
                run_id: "run-7".to_string(),
            },
            CoreEvent::CampaignNodeAwaitingHuman {
                campaign: "c1".to_string(),
                node: "n1".to_string(),
                run_id: "run-7".to_string(),
                prompt: "approve?".to_string(),
            },
        ];
        for ev in &events {
            let json = ev.to_json();
            assert_eq!(
                run_key(&json),
                Some("run-7"),
                "{} carries a run but was not routed to it",
                json["type"]
            );
        }

        // And end-to-end through the sink, so the routing key and the file it lands in agree.
        let root = tmp("campaign-node");
        let mut sink = EventSink::persistent(root.clone());
        for ev in events {
            sink.emit(ev);
        }
        let recorded = read_run(&root, "run-7");
        assert_eq!(
            recorded.len(),
            2,
            "campaign node events must appear in their run's history, got {recorded:?}"
        );
    }

    /// A crash mid-append leaves a torn final line. That must cost the torn record only — not the
    /// history in front of it, which is the part an operator is reading the log for.
    #[test]
    fn a_torn_trailing_line_does_not_destroy_the_history_before_it() {
        let root = tmp("torn");
        let mut sink = EventSink::persistent(root.clone());
        for ord in 0..3u32 {
            sink.emit(CoreEvent::UnitDone {
                session: "t".to_string(),
                ord,
            });
        }
        // Reaching around `read_run` to corrupt the file, so drain the writer by hand first —
        // `append` only ENQUEUES, and the file need not exist yet.
        assert!(flush_for_test());
        let path = run_log_path(&root, "t");
        let mut raw = std::fs::read_to_string(&path).unwrap();
        raw.push_str("{\"type\":\"unitDone\",\"sess");
        std::fs::write(&path, raw).unwrap();
        let got = read_run(&root, "t");
        assert_eq!(got.len(), 3, "three intact records survive the torn tail");
        assert_eq!(got[2]["ord"], 2);
    }

    /// Reading a run that never existed is an empty history, not an error — an evidence bundle for a
    /// pre-existing run (or one that emitted nothing) must still assemble.
    #[test]
    fn absent_log_reads_as_empty() {
        assert!(read_run(&tmp("absent"), "never-ran").is_empty());
    }

    /// The root is derived from the store path, so it inherits the store's durability. Pin both halves:
    /// it sits beside the store (the `.mem` / `.knowledge` sidecar convention), and it does NOT live
    /// under the temp-dir governance root, which a run's fresh re-launch wipes and the OS clears —
    /// either would silently destroy the trail this module exists to keep.
    #[test]
    fn an_in_memory_store_has_no_log_root() {
        assert_eq!(log_root_for(":memory:"), None);
        // (core#1131) Every spelling SQLite opens in memory, and the private temporary database.
        for spec in [
            "",
            "file::memory:",
            "file::memory:?cache=shared",
            "file:x?mode=memory",
            "file:x?cache=shared&mode=memory",
            "file:/x/core.db?vfs=memdb",
            // (review on #1765) Percent-encoded, the last option winning, an empty filename
            // (a private temporary database), and an authority.
            "file:%3Amemory%3A",
            "file:x?mode=mem%6fry",
            "file:x?m%6fde=memory",
            "file:x?mode=rwc&mode=memory",
            "file:/x/core.db?vfs=unix&vfs=memdb",
            "file:",
            "file:?cache=private",
            "file:///x/core.db?mode=memory",
            "file://localhost/x/core.db?mode=memory",
            // (review on #1765) `%00` ends a component, as in SQLite.
            "file:x?mode=memory%00ignored",
            "file:%3Amemory%3A%00junk",
        ] {
            assert_eq!(log_root_for(spec), None, "{spec:?}");
        }
        for spec in [
            "file:/x/core.db",
            "file:/x/core.db?mode=rwc",
            "memory.db",
            // (review on #1765) A fragment is not the query; a later option overrides.
            "file:core.db#ignored?mode=memory",
            "file:/x/core.db?vfs=memdb&vfs=unix",
            "file:x?mode=memory&mode=rwc",
            "file:%3Amemory%3Ax",
            "file:core.db?mode=memory&mode%00ignored=rwc",
        ] {
            assert!(log_root_for(spec).is_some(), "{spec:?}");
        }
        assert_eq!(
            log_root_for("/var/lib/wicked/core.db"),
            Some(log_root("/var/lib/wicked/core.db"))
        );
        // (review on #1765) The production root (actor and `Core`) classifies the ORIGINAL spec:
        // a `file:///…` memory URI holds `://`, which the sidecar fallback would otherwise anchor
        // at the estate default.
        assert_eq!(
            crate::actor::event_log_root("file:///x/core.db?mode=memory"),
            None
        );
        assert_eq!(
            crate::actor::event_log_root("file:core.db?mode=memory&mode%00ignored=rwc"),
            Some(log_root("file:core.db?mode=memory&mode%00ignored=rwc"))
        );
        assert_eq!(
            crate::actor::event_log_root("postgres://h/db"),
            Some(log_root(".wicked-estate/graph.db"))
        );
        assert_eq!(
            crate::actor::event_log_root("/x/core.db"),
            Some(log_root("/x/core.db"))
        );
    }

    #[test]
    fn the_log_root_is_a_sidecar_of_the_store_not_the_wiped_governance_root() {
        let root = log_root("/var/lib/wicked/core.db");
        assert_eq!(root, PathBuf::from("/var/lib/wicked/core.db.events"));
        assert_eq!(
            root.parent().unwrap(),
            Path::new("/var/lib/wicked"),
            "sibling of the store, like <store>.mem and <store>.knowledge"
        );
        assert!(
            !root.starts_with(std::env::temp_dir().join("wicked-core-gov")),
            "must not live under the gov root, which a fresh re-launch wipes: {root:?}"
        );
        let p = run_log_path(&root, "run-x");
        assert_eq!(p.file_name().unwrap(), "run-x.ndjson");
    }

    /// A sink with no root writes nothing — the default used by embedders and tests.
    #[test]
    fn rootless_sink_writes_nothing() {
        let root = tmp("nonpersist");
        let mut sink = EventSink::default();
        sink.emit(CoreEvent::UnitDone {
            session: "np".to_string(),
            ord: 0,
        });
        assert!(read_run(&root, "np").is_empty());
        assert!(!run_log_path(&root, "np").exists());
    }

    // ── core#408: `seq` survives a daemon restart ─────────────────────────────────────────────

    /// One recorded line for run `r`, as a log left by a PREVIOUS process would hold it. The only
    /// thing one test process cannot produce for real is history stamped by another process's
    /// counter, so these tests write that history by hand.
    fn recorded_line(ty: &str, ord: u32, ts: u64, seq: u64) -> String {
        format!("{{\"type\":\"{ty}\",\"session\":\"r\",\"ord\":{ord},\"ts\":{ts},\"seq\":{seq}}}\n")
    }

    fn write_log(root: &Path, run_id: &str, raw: &str) -> PathBuf {
        let path = run_log_path(root, run_id);
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(&path, raw).unwrap();
        path
    }

    /// The finding: a fresh engine over a run that already has history must CONTINUE the run's
    /// `seq`, not restart it. The counter is process-wide and this binary is one process, so the
    /// history is given a `seq` far beyond anything this process has stamped — the exact relation a
    /// restarted daemon (counter at 0) has to the log it finds on disk. Without the seed the new
    /// records would carry a small `seq`, sort BEFORE the history, and the tail — what every
    /// "latest event" consumer reads — would be the stale pre-restart `awaitingHuman`.
    #[test]
    fn a_fresh_engine_continues_a_runs_seq_from_its_persisted_log() {
        let root = tmp("restart-seed");
        const PRIOR_MAX: u64 = 1 << 40;
        let mut raw = String::new();
        raw.push_str(&recorded_line(
            "sessionStarted",
            0,
            1_700_000_000_000,
            PRIOR_MAX - 2,
        ));
        raw.push_str(&recorded_line(
            "unitDone",
            1,
            1_700_000_000_001,
            PRIOR_MAX - 1,
        ));
        raw.push_str(&recorded_line(
            "awaitingHuman",
            2,
            1_700_000_000_002,
            PRIOR_MAX,
        ));
        write_log(&root, "r", &raw);

        // This process has never appended to that log — exactly the restarted daemon's position.
        let mut sink = EventSink::persistent(root.clone());
        sink.emit(CoreEvent::Resumed {
            session: "r".to_string(),
            ord: 2,
        });
        sink.emit(CoreEvent::UnitExecuting {
            session: "r".to_string(),
            ord: 2,
        });

        let got = read_run(&root, "r");
        let types: Vec<&str> = got.iter().map(|v| v["type"].as_str().unwrap()).collect();
        assert_eq!(
            types,
            [
                "sessionStarted",
                "unitDone",
                "awaitingHuman",
                "resumed",
                "unitExecuting"
            ],
            "history first, then the resumption — the tail is the latest event"
        );
        let seqs: Vec<u64> = got.iter().map(|v| v["seq"].as_u64().unwrap()).collect();
        assert!(
            seqs.windows(2).all(|w| w[0] < w[1]),
            "strictly increasing across the restart: {seqs:?}"
        );
        assert!(
            seqs[3] > PRIOR_MAX,
            "the first post-restart seq continues past the persisted max, not from this \
             process's counter: {seqs:?}"
        );

        // The boundary is marked exactly once, on the first post-restart record.
        assert_eq!(got[3]["daemonRestarted"], serde_json::json!(true));
        let marked: Vec<usize> = got
            .iter()
            .enumerate()
            .filter(|(_, v)| v.get("daemonRestarted").is_some())
            .map(|(i, _)| i)
            .collect();
        assert_eq!(
            marked,
            vec![3],
            "one marker per restart, on the first record after it: {got:#?}"
        );
    }

    /// A run with no history is simply a new run: nothing to continue from and no restart to mark.
    /// A marker here would make every run read as resumed and the field useless.
    #[test]
    fn a_run_without_prior_history_is_not_marked_as_restarted() {
        let root = tmp("fresh-run");
        let mut sink = EventSink::persistent(root.clone());
        for ord in 0..3u32 {
            sink.emit(CoreEvent::UnitDone {
                session: "r".to_string(),
                ord,
            });
        }
        let got = read_run(&root, "r");
        assert_eq!(got.len(), 3);
        assert!(
            got.iter().all(|v| v.get("daemonRestarted").is_none()),
            "a fresh run carries no restart marker: {got:#?}"
        );
    }

    /// The seed reads past a torn trailing line — the crash that most plausibly precedes a restart.
    /// The max is taken over every parseable record, not read off the last line. And the first
    /// post-restart record starts on a fresh line: appended straight after the newline-less
    /// fragment it would glue onto it and both would read as one unparseable line — losing the very
    /// record that carries the seeded `seq` and the restart marker.
    #[test]
    fn the_seed_survives_a_torn_trailing_line() {
        let root = tmp("restart-torn");
        const PRIOR_MAX: u64 = 1 << 41;
        let mut raw = recorded_line("unitDone", 0, 1_700_000_000_000, PRIOR_MAX);
        raw.push_str("{\"type\":\"unitDone\",\"sess");
        let path = write_log(&root, "r", &raw);
        assert_eq!(persisted_max_seq(&path), Some(PRIOR_MAX));

        let mut sink = EventSink::persistent(root.clone());
        sink.emit(CoreEvent::UnitDone {
            session: "r".to_string(),
            ord: 1,
        });
        let got = read_run(&root, "r");
        assert_eq!(got.len(), 2, "the intact record plus the new one: {got:#?}");
        assert!(got[1]["seq"].as_u64().unwrap() > PRIOR_MAX);
        assert_eq!(got[1]["daemonRestarted"], serde_json::json!(true));
    }

    /// Copilot on #420: the crash can cut a MULTI-BYTE character in the torn line, leaving the file
    /// invalid UTF-8. `read_to_string` would then refuse the whole file — the history would read as
    /// empty, and the restarted engine, finding "no history", would seed nothing and restart `seq`
    /// at 0: the finding, back through a side door. The torn line must cost only itself, for the
    /// seed AND for the read.
    #[test]
    fn a_torn_multibyte_character_costs_only_the_torn_line() {
        let root = tmp("restart-torn-utf8");
        const PRIOR_MAX: u64 = 1 << 42;
        let mut bytes = recorded_line("unitDone", 0, 1_700_000_000_000, PRIOR_MAX).into_bytes();
        // "—" is E2 80 94; the crash landed after its second byte.
        bytes.extend_from_slice(
            b"{\"type\":\"error\",\"session\":\"r\",\"message\":\"gate \xE2\x80",
        );
        assert!(
            std::str::from_utf8(&bytes).is_err(),
            "the fixture really is invalid UTF-8"
        );
        let path = run_log_path(&root, "r");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&path, &bytes).unwrap();

        assert_eq!(persisted_max_seq(&path), Some(PRIOR_MAX));
        assert_eq!(
            read_run(&root, "r").len(),
            1,
            "the intact record survives the torn one"
        );

        let mut sink = EventSink::persistent(root.clone());
        sink.emit(CoreEvent::UnitDone {
            session: "r".to_string(),
            ord: 1,
        });
        let got = read_run(&root, "r");
        assert_eq!(got.len(), 2, "{got:#?}");
        assert!(got[1]["seq"].as_u64().unwrap() > PRIOR_MAX);
        assert_eq!(got[1]["daemonRestarted"], serde_json::json!(true));
    }

    /// An absent or record-less log has no max — the fresh-run case, spelled at the helper.
    #[test]
    fn no_history_has_no_max_seq() {
        let root = tmp("no-max");
        assert_eq!(persisted_max_seq(&run_log_path(&root, "never")), None);
        let path = write_log(&root, "empty", "\n\n");
        assert_eq!(persisted_max_seq(&path), None);
    }

    /// What a pre-#408 engine left on disk: `seq` 0..=2 before the restart, then 0..=1 again after
    /// it. File order is emission order (append-only, single writer); sorting by the REPEATED `seq`
    /// is what put the post-restart `resumed` ahead of `sessionStarted` and left `awaitingHuman` at
    /// the tail. The reader must hand such a log back in file order.
    #[test]
    fn a_log_written_across_a_pre_fix_restart_reads_back_in_emission_order() {
        let root = tmp("legacy-restart");
        let mut raw = String::new();
        raw.push_str(&recorded_line("sessionStarted", 0, 1_000, 0));
        raw.push_str(&recorded_line("unitPlanned", 1, 1_000, 1));
        raw.push_str(&recorded_line("awaitingHuman", 1, 1_001, 2));
        // — daemon restart: the old counter started over —
        raw.push_str(&recorded_line("resumed", 1, 5_000, 0));
        raw.push_str(&recorded_line("unitExecuting", 1, 5_001, 1));
        write_log(&root, "r", &raw);

        let types: Vec<String> = read_run(&root, "r")
            .iter()
            .map(|v| v["type"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            types,
            [
                "sessionStarted",
                "unitPlanned",
                "awaitingHuman",
                "resumed",
                "unitExecuting"
            ],
            "a repeated seq means the counter restarted; file order is the emission order"
        );
    }

    /// Copilot on #420: a record WITHOUT a `seq` must not be read as `seq: 0` and sorted ahead of the
    /// history. Nothing writes such a record today, but a log is data on disk; if one is there,
    /// `seq` is not an order for that file and file order stands — here `[2, none, 1]` stays put
    /// rather than becoming `[none, 1, 2]`.
    #[test]
    fn a_record_without_seq_pins_the_read_to_file_order() {
        let root = tmp("seqless");
        let mut raw = String::new();
        raw.push_str(&recorded_line("unitDone", 2, 1_000, 2));
        raw.push_str("{\"type\":\"unitDone\",\"session\":\"r\",\"ord\":7,\"ts\":1000}\n");
        raw.push_str(&recorded_line("unitDone", 1, 1_000, 1));
        write_log(&root, "r", &raw);
        let ords: Vec<u64> = read_run(&root, "r")
            .iter()
            .map(|v| v["ord"].as_u64().unwrap())
            .collect();
        assert_eq!(
            ords,
            [2, 7, 1],
            "file order — seq is not an order for this file"
        );
    }

    /// The reader never reorders — even a file whose line order disagrees with `seq` reads back in
    /// file order. The single-writer log cannot produce such a file; if one exists, the lines are the
    /// record and `seq` is what each says, not a licence to move them.
    #[test]
    fn a_file_whose_line_order_disagrees_with_seq_still_reads_back_in_file_order() {
        let root = tmp("shuffled");
        let mut raw = String::new();
        raw.push_str(&recorded_line("unitDone", 2, 1_000, 2));
        raw.push_str(&recorded_line("unitDone", 0, 1_000, 0));
        raw.push_str(&recorded_line("unitDone", 1, 1_000, 1));
        write_log(&root, "r", &raw);
        let ords: Vec<u64> = read_run(&root, "r")
            .iter()
            .map(|v| v["ord"].as_u64().unwrap())
            .collect();
        assert_eq!(ords, [2, 0, 1], "file order, whatever seq says");
    }

    /// Review of #420, F1: a pre-#408 daemon's counter was process-wide, so a run that was not the
    /// daemon's first had GAPS in its `seq` — and after a restart the run's next values could fall
    /// entirely into one. No value repeats, so a "distinct ⇒ sort by seq" rule sorted the file and put
    /// the post-restart events BETWEEN the pre-restart ones: the F-035 interleaving, with the stale
    /// `awaitingHuman` back at the tail. File order is emission order; the reader must not reorder.
    #[test]
    fn a_pre_fix_restart_whose_seqs_fell_into_a_gap_reads_back_in_emission_order() {
        let root = tmp("legacy-gap");
        let mut raw = String::new();
        for (ty, ord, seq) in [
            ("sessionStarted", 0, 0),
            ("unitPlanned", 1, 1),
            ("unitExecuting", 1, 2),
            ("unitDone", 1, 30),
            ("awaitingHuman", 2, 31),
        ] {
            raw.push_str(&recorded_line(ty, ord, 1_000 + seq, seq));
        }
        // — daemon restart: the old counter started over, and this run's next values landed in the
        //   gap another run had left —
        for (ty, ord, seq) in [
            ("resumed", 2, 10),
            ("unitExecuting", 2, 11),
            ("sessionCompleted", 2, 12),
        ] {
            raw.push_str(&recorded_line(ty, ord, 5_000 + seq, seq));
        }
        write_log(&root, "r", &raw);

        let types: Vec<String> = read_run(&root, "r")
            .iter()
            .map(|v| v["type"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            types,
            [
                "sessionStarted",
                "unitPlanned",
                "unitExecuting",
                "unitDone",
                "awaitingHuman",
                "resumed",
                "unitExecuting",
                "sessionCompleted"
            ],
            "emission order, gap or no gap"
        );
        assert_eq!(
            types.last().map(String::as_str),
            Some("sessionCompleted"),
            "the tail is the latest event, not the pre-restart gate prompt"
        );
    }

    /// Review of #420, F2: the seed must happen under the same lock as the first-touch check and the
    /// stamp. With the lock released in between, a second concurrent `append` for the same run saw
    /// "already touched", stamped from the still-unseeded counter, and landed BELOW the persisted max
    /// (seven of eight did, in the reviewer's probe). Eight threads released together by a barrier,
    /// each appending once to a run with a few hundred records of history: every new `seq` must be
    /// above the history, the marker must sit on exactly one record — the lowest new `seq`, which is
    /// also first in file order — and file order must equal `seq` order.
    #[test]
    fn concurrent_appends_for_one_run_all_land_above_the_persisted_history() {
        let root = tmp("concurrent-seed");
        const PRIOR_MAX: u64 = 1 << 44;
        const HISTORY: u64 = 300;
        let mut raw = String::new();
        for i in 0..HISTORY {
            raw.push_str(&recorded_line(
                "unitDone",
                i as u32,
                1_700_000_000_000 + i,
                PRIOR_MAX - (HISTORY - 1) + i,
            ));
        }
        write_log(&root, "r", &raw);

        const THREADS: u32 = 8;
        let barrier = std::sync::Barrier::new(THREADS as usize);
        std::thread::scope(|s| {
            for t in 0..THREADS {
                let (root, barrier) = (&root, &barrier);
                s.spawn(move || {
                    let ev = CoreEvent::UnitDone {
                        session: "r".to_string(),
                        ord: 1_000 + t,
                    };
                    barrier.wait();
                    assert!(append(root, &ev), "every record is enqueued");
                });
            }
        });

        let got = read_run(&root, "r");
        assert_eq!(got.len(), (HISTORY + u64::from(THREADS)) as usize);
        let new = &got[HISTORY as usize..];
        let seqs: Vec<u64> = new.iter().map(|v| v["seq"].as_u64().unwrap()).collect();
        assert!(
            seqs.iter().all(|s| *s > PRIOR_MAX),
            "every concurrent record lands above the history (max {PRIOR_MAX}): {seqs:?}"
        );
        assert!(
            seqs.windows(2).all(|w| w[0] < w[1]),
            "file order is seq order even under concurrency: {seqs:?}"
        );
        let marked: Vec<usize> = new
            .iter()
            .enumerate()
            .filter(|(_, v)| v.get("daemonRestarted").is_some())
            .map(|(i, _)| i)
            .collect();
        assert_eq!(
            marked,
            vec![0],
            "exactly one marker, on the first post-restart record: {new:#?}"
        );
    }

    // ---- core#2051: an incomplete log says so on read ----

    /// The tests read a history that must be readable; the error paths have their own tests.
    fn read_run(root: &Path, run_id: &str) -> Vec<serde_json::Value> {
        super::read_run(root, run_id).expect("a readable log")
    }

    /// The gap records in a history (core#2051).
    fn gaps(got: &[serde_json::Value]) -> Vec<&serde_json::Value> {
        got.iter().filter(|v| v["type"] == GAP_TYPE).collect()
    }

    /// A root the writer cannot create: a regular file where the log directory should be.
    fn blocked_root(name: &str) -> PathBuf {
        let blocked = tmp(name).join("blocked");
        std::fs::write(&blocked, b"").unwrap();
        blocked
    }

    fn done(run: &str, ord: u32) -> CoreEvent {
        CoreEvent::UnitDone {
            session: run.to_string(),
            ord,
        }
    }

    /// (core#2051) A record whose file cannot be opened is lost and counted, with the last lost
    /// record's `seq` and `ts`. While the log does not mark that loss, a read of the run is an error,
    /// not an empty history that looks complete, and not a gap whose `seq` is not durable (R-B on
    /// #2052: a restart would hand that `seq` to a real event). Another run is not affected.
    #[test]
    fn a_record_the_writer_cannot_store_fails_the_read_until_the_log_marks_it() {
        let root = blocked_root("gap-unwritable");
        append(&root, &done("g", 0));
        append(&root, &done("g", 1));
        let err = super::read_run(&root, "g").expect_err("a loss the log does not mark yet");
        assert!(err.to_string().contains("2 record(s)"), "{err}");
        assert!(flush_for_test());
        let lost = pending_lost(&run_log_path(&root, "g")).expect("counted");
        assert_eq!(lost.count, 2, "every lost record counted");
        assert!(lost.ts > 1_600_000_000_000, "{lost:?}");
        assert!(read_run(&root, "other").is_empty());
    }

    /// (core#2051) Once the log can be written again, the gap goes INTO the file before the next
    /// record, with the last lost record's `seq` (below the next record's). The read resolves again,
    /// and a restarted engine seeds its counter past the gap, so its `seq` is never reused.
    #[test]
    fn a_gap_is_written_into_the_log_once_the_log_is_writable_again() {
        let root = blocked_root("gap-recovers");
        append(&root, &done("h", 0));
        assert!(super::read_run(&root, "h").is_err(), "not marked yet");
        let path = run_log_path(&root, "h");
        let pending = pending_lost(&path).expect("counted");
        std::fs::remove_file(&root).unwrap();
        // The writer remembers a failed open until its handle cache turns over: fill it.
        let filler = tmp("gap-recovers-filler");
        for i in 0..HANDLE_CACHE_CAP {
            append(&filler, &done(&format!("filler-{i}"), 0));
        }
        append(&root, &done("h", 1));
        let got = read_run(&root, "h");
        assert_eq!(got.len(), 2, "the gap, then the record: {got:#?}");
        assert_eq!(got[0]["type"], GAP_TYPE);
        assert_eq!(got[0]["session"], "h");
        assert_eq!(got[0]["reason"], "writeFailed");
        assert_eq!(got[0]["dropped"], 1);
        assert_eq!(got[0]["seq"], pending.seq, "the lost record's own seq");
        assert_eq!(got[0]["ts"], pending.ts);
        assert!(got[0]["seq"].as_u64() < got[1]["seq"].as_u64(), "{got:#?}");
        assert_eq!(got[1]["ord"], 1);
        assert_eq!(pending_lost(&path), None, "settled once in the file");
        let raw = std::fs::read_to_string(&path).unwrap();
        assert_eq!(raw.matches(GAP_TYPE).count(), 1, "durable, once: {raw}");
        assert_eq!(read_run(&root, "h").len(), 2, "a second read adds nothing");
        assert!(
            persisted_max_seq(&path) >= Some(pending.seq),
            "a restarted engine seeds past every seq a reader was shown"
        );
    }

    /// A `Write` that fails on chosen calls, optionally after writing part of the buffer.
    struct Flaky {
        out: Vec<u8>,
        calls: usize,
        fail_on: Vec<usize>,
        partial: bool,
    }

    impl Write for Flaky {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.calls += 1;
            if self.fail_on.contains(&self.calls) {
                if self.partial {
                    self.out.extend_from_slice(&buf[..buf.len() / 2]);
                }
                return Err(std::io::Error::other("disk full"));
            }
            self.out.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn line(seq: u64) -> String {
        format!(
            "{{\"type\":\"unitDone\",\"session\":\"w\",\"ord\":0,\"ts\":{seq},\"seq\":{seq}}}\n"
        )
    }

    /// (core#2051) A record never lands ahead of its gap: when the gap cannot be written, the record
    /// is held back and counted too; the next good write carries both.
    #[test]
    fn a_gap_that_cannot_be_written_holds_the_record_back() {
        let path = tmp("gap-flaky").join("w.ndjson");
        // seq 1 is lost (its write fails); seq 2's gap write fails, so 2 is lost too; seq 3 lands.
        let mut f = Flaky {
            out: Vec::new(),
            calls: 0,
            fail_on: vec![1, 2],
            partial: false,
        };
        write_record(&mut f, &path, "w", 1, 1, &line(1));
        write_record(&mut f, &path, "w", 2, 2, &line(2));
        assert!(f.out.is_empty(), "nothing landed ahead of its gap");
        write_record(&mut f, &path, "w", 3, 3, &line(3));
        let got = parse_log(&String::from_utf8(f.out).unwrap());
        assert_eq!(got.len(), 2, "{got:#?}");
        assert_eq!(got[0]["type"], GAP_TYPE);
        assert_eq!(got[0]["dropped"], 2);
        assert_eq!(got[0]["seq"], 2, "the last lost record's seq");
        assert_eq!(got[1]["seq"], 3);
        assert_eq!(pending_lost(&path), None, "settled once written");
    }

    /// (core#2051) A write that fails after part of the line leaves a fragment; the gap starts on a
    /// fresh line, so neither it nor the next record is swallowed.
    #[test]
    fn a_torn_failed_write_cannot_swallow_the_gap_or_the_next_record() {
        let path = tmp("gap-torn").join("w.ndjson");
        let mut f = Flaky {
            out: Vec::new(),
            calls: 0,
            fail_on: vec![1],
            partial: true,
        };
        write_record(&mut f, &path, "w", 1, 1, &line(1));
        write_record(&mut f, &path, "w", 2, 2, &line(2));
        let got = parse_log(&String::from_utf8(f.out).unwrap());
        assert_eq!(
            got.len(),
            2,
            "the fragment is skipped, nothing else is: {got:#?}"
        );
        assert_eq!(got[0]["type"], GAP_TYPE);
        assert_eq!(got[0]["seq"], 1);
        assert_eq!(got[1]["seq"], 2);
    }

    /// (core#2051) The reader takes the pending losses first, then the file. A gap the writer put
    /// into the file in between (still pending when the reader looked) shows once, not twice.
    #[test]
    fn a_pending_gap_already_in_the_file_shows_once() {
        let root = tmp("gap-once");
        let path = run_log_path(&root, "d");
        note_lost(&path, 7, 70);
        let lost = pending_lost(&path).expect("pending");
        std::fs::write(&path, format!("\n{}\n", gap_record("d", lost))).unwrap();
        let got = read_run_after(&root, "d", || true).unwrap();
        assert_eq!(gaps(&got).len(), 1, "{got:#?}");
        assert_eq!(got[0]["seq"], 7);
        settle_lost(&path, lost);
        assert_eq!(
            read_run(&root, "d").len(),
            1,
            "settled: the file's gap only"
        );
    }

    /// (core#2051, round 2 of #2052) The reader's snapshot is the gap at `seq` 10. Before its file
    /// read, a second loss widens that gap to `seq` 11 and the writer persists it ahead of record 12.
    /// The file then covers the snapshot: nothing is added at the tail, so `seq` stays increasing.
    #[test]
    fn a_pending_gap_widened_before_it_landed_is_not_added_again() {
        let root = tmp("gap-widened");
        let path = run_log_path(&root, "e");
        // The stale snapshot the reader holds; the map is left at it on purpose.
        note_lost(&path, 10, 100);
        let widened = Lost {
            count: 2,
            seq: 11,
            ts: 110,
        };
        std::fs::write(
            &path,
            format!(
                "\n{}\n{{\"type\":\"unitDone\",\"session\":\"e\",\"ord\":0,\"seq\":12,\"ts\":120}}\n",
                gap_record("e", widened)
            ),
        )
        .unwrap();
        let got = read_run_after(&root, "e", || true).unwrap();
        let seqs: Vec<u64> = got.iter().filter_map(seq_of).collect();
        assert_eq!(seqs, vec![11, 12], "{got:#?}");
        assert_eq!(gaps(&got).len(), 1);
    }

    /// (core#2051) A barrier that was not reached is an error, not a history that looks complete;
    /// the barrier itself reports a silent or a gone writer.
    #[test]
    fn a_read_whose_barrier_was_not_reached_is_an_error() {
        let root = tmp("gap-timeout");
        append(&root, &done("f", 0));
        assert!(flush_for_test(), "a live writer answers");
        let err = read_run_after(&root, "f", || false).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert_eq!(read_run_after(&root, "f", || true).unwrap().len(), 1);
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        assert!(
            !await_barrier(&rx, std::time::Duration::from_millis(20)),
            "silent"
        );
        drop(tx);
        assert!(
            !await_barrier(&rx, std::time::Duration::from_millis(20)),
            "gone"
        );
    }

    /// (core#2051) A log that exists but cannot be read is an error, not an empty history.
    #[test]
    fn a_log_that_cannot_be_read_is_an_error_not_empty() {
        let root = tmp("gap-unreadable");
        std::fs::create_dir_all(run_log_path(&root, "u")).unwrap();
        assert!(super::read_run(&root, "u").is_err());
        assert!(
            super::read_run(&root, "absent").unwrap().is_empty(),
            "absent is still empty"
        );
    }

    /// (core#2051) A gap record is not the run's first record: the launch clock skips it.
    #[test]
    fn a_gap_is_never_the_launch_clock() {
        let root = tmp("gap-clock");
        let path = run_log_path(&root, "c");
        std::fs::write(
            &path,
            "{\"type\":\"eventLogGap\",\"session\":\"c\",\"reason\":\"writeFailed\",\"dropped\":1,\"seq\":4,\"ts\":900}\n\
             {\"type\":\"unitDone\",\"session\":\"c\",\"ord\":1,\"seq\":5,\"ts\":1000}\n",
        )
        .unwrap();
        assert_eq!(run_started_ms(&root, "c"), Some(1000));
    }
}
