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

    /// The outbox record: the envelope plus the reason it was spooled, stamped with WHEN (`ts`,
    /// epoch milliseconds — the CoreEvent convention) and BY WHOM (`pid`, and `origin` when the
    /// launcher set [`ORIGIN_ENV`]). Serialized as one NDJSON line. Before the stamps (crew#495 /
    /// F-022) a 3,400-entry outbox had no recoverable order and no way to tell two daemons' entries
    /// apart; [`replay_outbox`] restores `ts` onto the replayed node so an id-ordered scan of the
    /// store is still chronological.
    pub fn spool_record(&self, reason: &str) -> serde_json::Value {
        let mut record = serde_json::json!({
            "type": self.event_type,
            "domain": self.domain,
            "subdomain": self.subdomain,
            "payload": self.payload,
            "deadletter_reason": reason,
            "ts": now_millis(),
            "pid": std::process::id(),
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
            let team = is_pg_spec(&p);
            if team {
                // (crew#2155) A shared Postgres store can be unreachable: do not make the emitting
                // thread wait out the pool's 30 s acquire timeout on every event. The event goes to
                // the outbox (the write buffer; `replay_outbox` drains it, idempotently).
                if let Some(why) = pg_unavailable(&p) {
                    spool(event, &why);
                    return false;
                }
            }
            match open_store_any(Some(&p)) {
                Ok(mut store) => {
                    let stored = emit_event_to(&mut store, event);
                    if team {
                        pg_outcome(&p, stored);
                    }
                    stored
                }
                Err(e) => {
                    if team {
                        pg_outcome(&p, false);
                    }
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

/// How long the shared store's host may take to accept a TCP connection before the emit seam treats
/// it as unreachable (crew#2155). A partition that drops packets would otherwise hold the emitting
/// thread for the pool's 30 s acquire timeout.
const PG_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// After a failed write or probe, the seam spools straight to the outbox for this long without
/// touching the network (crew#2155). One failure costs at most [`PG_PROBE_TIMEOUT`] once per window.
const PG_BREAKER_WINDOW: Duration = Duration::from_secs(30);

/// The breaker: hash of the store spec that failed (`0` = none) and the epoch-ms until which the seam
/// does not try it. Two atomics, no lock: a torn read only makes one emit try or skip the store once,
/// and either way the event is stored or spooled, never lost.
static PG_DOWN_SPEC: AtomicU64 = AtomicU64::new(0);
static PG_DOWN_UNTIL_MS: AtomicU64 = AtomicU64::new(0);

fn spec_hash(spec: &str) -> u64 {
    let d = Sha256::digest(spec.as_bytes());
    u64::from_be_bytes(d[..8].try_into().expect("8 bytes")) | 1
}

/// `Some(reason)` when the seam must not try the Postgres store now: its breaker is open, or its host
/// does not accept a connection within [`PG_PROBE_TIMEOUT`]. The reason never carries the spec.
fn pg_unavailable(spec: &str) -> Option<String> {
    let hash = spec_hash(spec);
    if PG_DOWN_SPEC.load(Ordering::Relaxed) == hash
        && now_millis() < PG_DOWN_UNTIL_MS.load(Ordering::Relaxed)
    {
        return Some("shared store unavailable (circuit open after a recent failure)".to_string());
    }
    match pg_probe(spec) {
        Ok(()) => None,
        Err(why) => {
            pg_outcome(spec, false);
            Some(format!("shared store unreachable: {why}"))
        }
    }
}

/// Record the outcome of a Postgres write: success closes the breaker, failure opens it.
fn pg_outcome(spec: &str, stored: bool) {
    let hash = spec_hash(spec);
    if stored {
        if PG_DOWN_SPEC.load(Ordering::Relaxed) == hash {
            PG_DOWN_UNTIL_MS.store(0, Ordering::Relaxed);
        }
    } else {
        PG_DOWN_SPEC.store(hash, Ordering::Relaxed);
        PG_DOWN_UNTIL_MS.store(
            now_millis().saturating_add(PG_BREAKER_WINDOW.as_millis() as u64),
            Ordering::Relaxed,
        );
    }
}

/// Test seam: close the breaker.
#[doc(hidden)]
pub fn reset_pg_breaker() {
    PG_DOWN_SPEC.store(0, Ordering::Relaxed);
    PG_DOWN_UNTIL_MS.store(0, Ordering::Relaxed);
}

/// The `host:port` a Postgres spec connects to, from the URL's authority (userinfo dropped, IPv6
/// brackets kept, port 5432 by default). `None` when the URL names no host (a socket path in a
/// `host=` parameter, or none): nothing to probe, the open decides.
fn pg_host_port(spec: &str) -> Option<(String, u16)> {
    let rest = spec.trim_start().split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if hostport.is_empty() {
        return None;
    }
    let (host, port) = match hostport.strip_prefix('[') {
        Some(v6) => {
            let (h, after) = v6.split_once(']')?;
            (h.to_string(), after.strip_prefix(':'))
        }
        None => match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), Some(p)),
            None => (hostport.to_string(), None),
        },
    };
    if host.is_empty() {
        return None;
    }
    let port = match port {
        Some(p) => p.parse::<u16>().ok()?,
        None => 5432,
    };
    Some((host, port))
}

fn pg_probe(spec: &str) -> Result<(), String> {
    use std::net::{TcpStream, ToSocketAddrs};
    let Some((host, port)) = pg_host_port(spec) else {
        return Ok(());
    };
    let addrs = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|_| "its host name did not resolve".to_string())?;
    let mut last = "no address".to_string();
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, PG_PROBE_TIMEOUT) {
            Ok(_) => return Ok(()),
            Err(e) => last = format!("connect failed ({})", e.kind()),
        }
    }
    Err(last)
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
    let nodes = store.find_symbols(&SymbolQuery {
        kinds: vec![NodeKind::Other(EVENT.to_string())],
        ..Default::default()
    })?;
    Ok(nodes.len())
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
        if to.get_node(&node.symbol)?.is_some() {
            report.already_present += 1;
            continue;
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
    let reader = BufReader::new(std::fs::File::open(path)?);
    let mut report = ReplayReport::default();
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        report.read += 1;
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
        let id = replay_id(&line, ts);
        let symbol = synthetic_symbol(EVENT, &id);
        let existed = match store.get_node(&symbol) {
            Ok(found) => found.is_some(),
            Err(e) => {
                report.failed.push(ReplayFailure {
                    line,
                    reason: format!("store read failed: {e}"),
                });
                continue;
            }
        };
        let mut node = node_with_id(&parsed.event, id, ts, 0);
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
            Err(e) => report.failed.push(ReplayFailure {
                line,
                reason: format!("store write failed: {e}"),
            }),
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
    use wicked_estate_core::SymbolQuery;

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

    use super::{copy_events, pg_host_port, reset_pg_breaker};

    #[test]
    fn pg_host_port_reads_the_authority_only() {
        let hp = |s: &str| pg_host_port(s);
        assert_eq!(
            hp("postgres://u:p@db.example:6543/d?schema=a"),
            Some(("db.example".into(), 6543))
        );
        assert_eq!(hp("postgresql://u@h/d?schema=a"), Some(("h".into(), 5432)));
        // A percent-encoded `@` and `/` in the password are dropped with the rest of the userinfo (a raw
        // `/` ends the authority for the driver too, so it is the driver's reading that is probed).
        assert_eq!(
            hp("postgres://u:p%40ss%2Fw@10.0.0.5:5433/d"),
            Some(("10.0.0.5".into(), 5433))
        );
        assert_eq!(hp("postgres://u@[::1]:5444/d"), Some(("::1".into(), 5444)));
        // No host (socket in a parameter): nothing to probe.
        assert_eq!(hp("postgres:///d?host=/tmp/s&schema=a"), None);
        assert_eq!(hp("postgres://u@:5432/d"), None);
    }

    /// An unreachable shared store must not stall the emitting thread and must not lose the event:
    /// it is spooled with a reason that never carries the credential, the second emit does not even
    /// probe (breaker open), and recovery is automatic once the window passes (here: reset).
    /// Falsifier: the old `open_store` refused a URL outright, the first fix without the probe waited
    /// out the pool timeout.
    #[test]
    fn unreachable_shared_store_spools_fast_without_the_credential() {
        let _g = lock_env();
        reset_pg_breaker();
        let dir = std::env::temp_dir().join(format!("wicked-apps-pgdown-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let spool = dir.join("outbox.ndjson");
        let _ = std::fs::remove_file(&spool);
        let prior = (
            std::env::var_os(DEADLETTER_ENV),
            std::env::var_os(ESTATE_DB_ENV),
        );
        // Port 1 on loopback: refused at once.
        let spec = "postgres://u:hunter2secret@127.0.0.1:1/d?schema=gov";
        unsafe {
            std::env::set_var(DEADLETTER_ENV, &spool);
            std::env::set_var(ESTATE_DB_ENV, spec);
        }
        let ev = EmitEvent::new(
            EV_POLICY_EVALUATED,
            "wicked-governance",
            "governance.evaluation",
            serde_json::json!({"k": 1}),
        );
        let started = std::time::Instant::now();
        assert!(!emit_event(&ev));
        assert!(!emit_event(&ev));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "no pool-timeout stall"
        );
        let lines = read_lines(&spool);
        assert_eq!(
            lines.len(),
            2,
            "both events are in the outbox, none dropped"
        );
        assert!(lines[0]["deadletter_reason"]
            .as_str()
            .unwrap()
            .contains("unreachable"));
        assert!(lines[1]["deadletter_reason"]
            .as_str()
            .unwrap()
            .contains("circuit open"));
        let text = std::fs::read_to_string(&spool).unwrap();
        assert!(
            !text.contains("hunter2secret"),
            "the credential is never spooled"
        );
        reset_pg_breaker();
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

    /// Two live ids from one process differ and carry the process tag (two hosts, one shared store).
    #[test]
    fn live_event_ids_carry_a_process_tag() {
        let ev = EmitEvent::new(EV_POLICY_EVALUATED, "d", "s", serde_json::json!({}));
        let a = super::event_to_node(&ev, 1, 0);
        let b = super::event_to_node(&ev, 1, 1);
        assert_ne!(a.symbol, b.symbol);
        let id = a.location.file.split_once('/').unwrap().1.to_string();
        let parts: Vec<&str> = id.split('-').collect();
        assert_eq!(parts.len(), 4, "{id}");
        assert_eq!(parts[2].len(), 8);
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

    /// Against a real Postgres (`TEST_POSTGRES_URL`, the CI round-trip job): the seam writes the EVENT
    /// node to `?schema=...`, the read-only opener counts it, a replay of the outbox and a copy from a
    /// SQLite store both land there, and the credential is in no stored node.
    #[cfg(feature = "postgres")]
    #[test]
    fn emit_seam_writes_to_a_postgres_governance_schema() {
        let Ok(base) = std::env::var("TEST_POSTGRES_URL") else {
            eprintln!("skipping: TEST_POSTGRES_URL is not set");
            return;
        };
        let _g = lock_env();
        reset_pg_breaker();
        let schema = format!("gov_emit_{}", std::process::id());
        let sep = if base.contains('?') { '&' } else { '?' };
        let spec = format!("{base}{sep}schema={schema}");
        let prior = std::env::var_os(ESTATE_DB_ENV);
        unsafe { std::env::set_var(ESTATE_DB_ENV, &spec) };
        // The read-only opener refuses a schema that holds no store, as the count must not create it.
        let missing = crate::open_store_any_ro(Some(&spec));
        assert!(missing.is_err(), "a read open never creates the store");
        let ev = EmitEvent::new(
            "wicked.crew.governance.conformance_recorded",
            "wicked-crew",
            "governance.conformance",
            serde_json::json!({"claim": "c1"}),
        );
        assert!(emit_event(&ev), "stored on Postgres");
        let ro = crate::open_store_any_ro(Some(&spec))
            .expect("read-only open of the now existing store");
        assert_eq!(count_events(&ro).unwrap(), 1);
        // The outbox replays into it, idempotently.
        let dir = std::env::temp_dir().join(format!("wicked-apps-pgreplay-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let outbox = dir.join("o.ndjson");
        std::fs::write(&outbox, format!("{}\n", ev.spool_record("test"))).unwrap();
        let mut rw = crate::open_store_any(Some(&spec)).unwrap();
        assert_eq!(replay_outbox(&outbox, &mut rw).unwrap().replayed, 1);
        assert_eq!(
            replay_outbox(&outbox, &mut rw).unwrap().replayed,
            0,
            "second replay lands nothing"
        );
        // A copy from a SQLite store keeps ids and is idempotent.
        let mut local = SqliteStore::in_memory().unwrap();
        assert!(emit_event_to(&mut local, &ev));
        assert_eq!(copy_events(&local, &mut rw, false).unwrap().copied, 1);
        assert_eq!(copy_events(&local, &mut rw, false).unwrap().copied, 0);
        assert_eq!(count_events(&rw).unwrap(), 3);
        let all = rw
            .find_symbols(&SymbolQuery {
                kinds: vec![NodeKind::Other(EVENT.to_string())],
                ..Default::default()
            })
            .unwrap();
        let dump = serde_json::to_string(&all).unwrap();
        assert!(!dump.contains("password"), "no credential in a stored node");
        let _ = std::fs::remove_dir_all(&dir);
        reset_pg_breaker();
        unsafe {
            match prior {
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
