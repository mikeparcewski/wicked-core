//! Append-only team records: audit trail, decisions and broker calls on the team store (crew#2155, DES-governance slice A).
//!
//! crew keeps three append-only files in its state home (`audit.log`, `decisions/*.jsonl`, `mcp/calls.ndjson`). In the team profile a
//! shipper in the daemon tails them and hands complete lines to [`append_records`], which lands each as one node in the `<p>_audit`
//! schema. The caller names every record's id (`<source>/<file>/<byte offset>`), so a batch re-sent after a crash lands once, and
//! the call is ONE batch (a single Postgres transaction: all of it or none of it), and a failure is returned, so the caller's cursor only ever moves past records that are stored; a re-send of a partly stored batch is idempotent anyway.
//!
//! Append-only: an id that already holds a DIFFERENT record is reported (`rejected`), never overwritten. Every string of a record is
//! passed through [`crate::emit::redact_json`] before it is stored (credential URLs never reach the shared store). Decision lines
//! carry the operator's own words and are stored as they are; who may read them is crew's API (admin/auditor), not this crate.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::emit::redact_json;
use crate::{
    synthetic_symbol, GraphRead, GraphStore, Language, Location, Node, NodeKind, Span,
    SYMBOL_SCHEME,
};

/// The record kinds a team audit store holds.
pub const AUDIT_RECORD: &str = "audit_record";
pub const DECISION_LINE: &str = "decision_line";
pub const BROKER_CALL: &str = "broker_call";

/// Most records in one call, and the largest one (serialized): the call is one transaction.
pub const MAX_BATCH: usize = 1000;
pub const MAX_RECORD_BYTES: usize = 1024 * 1024;
/// The whole call's serialized size: a batch is read into memory, copied for redaction and written in one transaction, so it is bounded.
pub const MAX_BATCH_BYTES: usize = 16 * 1024 * 1024;

/// The variable naming the team store the audit records go to (`postgres://...?schema=<prefix>_audit`): exported by the daemon, read by
/// crew's shipper through the engine, stripped from every spawn (it carries the credential).
pub const AUDIT_TEAM_DB_ENV: &str = "WICKED_AUDIT_TEAM_DB";

/// One record to append: its caller-assigned id and the line verbatim.
#[derive(Debug, Clone, Deserialize)]
pub struct NewRecord {
    pub id: String,
    pub line: serde_json::Value,
}

/// What an append found and did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppendReport {
    pub received: usize,
    pub appended: usize,
    pub already_present: usize,
    pub dry_run: bool,
    /// `(index in the batch, reason)` of each record refused: a bad id, too large, or an id that holds a different record. A call with
    /// any rejection writes NOTHING, so a poison line is the caller's to isolate, never a half-stored batch.
    pub rejected: Vec<(usize, String)>,
}

fn valid_kind(kind: &str) -> bool {
    matches!(kind, AUDIT_RECORD | DECISION_LINE | BROKER_CALL)
}

/// A record id: slash-separated segments of `[A-Za-z0-9._@-]` (no empty segment, no `..`), at most 300 bytes.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 300
        && id.split('/').all(|seg| {
            !seg.is_empty()
                && seg != ".."
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'@' | b'-'))
        })
}

/// `team:<kind>/day:<YYYY-MM-DD>` (UTC) for a record stamped `ts_ms`, `day:undated` without a stamp.
fn scope_path(kind: &str, ts_ms: Option<u64>) -> String {
    let day = ts_ms.map_or_else(|| "undated".to_string(), |t| day_of(t / 1000));
    format!("team:{kind}/day:{day}")
}

/// The civil UTC date of `secs` since the epoch (days-from-civil inverse; no time crate).
fn day_of(secs: u64) -> String {
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

/// When a line happened, in unix millis, from the field each of crew's three writers uses: `ts` (the audit trail, `src/api/audit.ts`),
/// `at` (decision lines, `src/decisions/types.ts` DecisionRecord/DecisionOutcome) or `start`, an ISO-8601 UTC string (the broker's call
/// record, `src/mcp/broker.ts` `new Date(span.start).toISOString()`).
fn record_ts_ms(v: &serde_json::Value) -> Option<u64> {
    ["ts", "at"]
        .iter()
        .find_map(|k| v.get(*k).and_then(|t| t.as_u64()))
        .or_else(|| {
            v.get("start")
                .and_then(|t| t.as_str())
                .and_then(parse_iso_ms)
        })
}

/// `YYYY-MM-DDTHH:MM:SS(.mmm)Z` (what `Date.toISOString` writes) to unix millis; anything else is `None`.
fn parse_iso_ms(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 20
        || !s.is_ascii()
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || !s.ends_with('Z')
    {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d, hh, mi, ss) = (
        n(0..4)?,
        n(5..7)?,
        n(8..10)?,
        n(11..13)?,
        n(14..16)?,
        n(17..19)?,
    );
    let ms = match s.get(19..s.len() - 1)? {
        "" => 0,
        f if f.starts_with('.') && f.len() > 1 => format!("{:0<3}", &f[1..f.len().min(4)])
            .parse::<i64>()
            .ok()?,
        _ => return None,
    };
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mi > 59 || ss > 60 {
        return None;
    }
    // days from civil (Hinnant)
    let yy = if m <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let total = ((days * 24 + hh) * 60 + mi) * 60 + ss;
    u64::try_from(total * 1000 + ms).ok()
}

/// Whether a key names a credential: estate's own rule (words split on punctuation and camelCase, so `accessToken`, `client_secret`,
/// `DB_PASSWORD`, `pwd`, `pass`, `cookie`, `auth`, `session`, `signature` all count), plus `sas`.
fn is_secret_key(key: &str) -> bool {
    use wicked_estate_core::redact::{deny_key, key_words};
    // crew's decision origin names HOW a person authenticated (`auth_mode: "token"|"local"`): a mode, not a credential.
    if key.eq_ignore_ascii_case("auth_mode") {
        return false;
    }
    deny_key(key) || key_words(key).iter().any(|w| w == "sas")
}

/// `v` with the WHOLE value of every credential-named key masked, whatever its type (a string, a number, an array, an object subtree).
fn mask_secret_keys(v: serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Object(m) => serde_json::Value::Object(
            m.into_iter()
                .map(|(k, val)| {
                    let masked = if is_secret_key(&k) {
                        serde_json::Value::String("[redacted]".to_string())
                    } else {
                        mask_secret_keys(val)
                    };
                    (k, masked)
                })
                .collect(),
        ),
        serde_json::Value::Array(a) => {
            serde_json::Value::Array(a.into_iter().map(mask_secret_keys).collect())
        }
        serde_json::Value::String(t) => serde_json::Value::String(mask_text_pairs(&t)),
        other => other,
    }
}

/// Text (`.env`, `.ini`, `.yaml`, `.jsonl`, `.log`, `.md`, curl output): conservative masking.
/// - After every `key=` / `key:` whose key is credential-named, the value is masked: through its closing quote (escaped quotes
///   skipped) when quoted, through its matching bracket when it starts an array or object, else to the END OF THE LINE (a value with
///   spaces, `Bearer x`, a header, all of it).
/// - A YAML block scalar (`password: |`, `>`) masks the indented lines that follow it.
/// - An authorization shape, `Bearer <v>`, `Basic <v>` or `Token <v>`, is masked wherever it stands in a line.
fn mask_text_pairs(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut block: Option<usize> = None;
    for (n, line) in text.split('\n').enumerate() {
        if n > 0 {
            out.push('\n');
        }
        let indent = line.len() - line.trim_start().len();
        if let Some(k) = block {
            if line.trim().is_empty() || indent > k {
                out.push_str(if line.trim().is_empty() {
                    line
                } else {
                    "[redacted]"
                });
                continue;
            }
            block = None;
        }
        let (masked, opens_block) = mask_line(line);
        out.push_str(&masked);
        if opens_block {
            block = Some(indent);
        }
    }
    out
}

/// The word `bearer`/`basic`/`token` (any case) at `i` followed by one space and a value: the value's byte range.
fn scheme_value(b: &[u8], i: usize) -> Option<(usize, usize)> {
    if i > 0 && b[i - 1].is_ascii_alphanumeric() {
        return None;
    }
    let rest = &b[i..];
    let (name, min) = [
        (&b"bearer"[..], 1usize),
        (&b"basic"[..], 6),
        (&b"token"[..], 8),
    ]
    .into_iter()
    .find(|(w, _)| rest.len() > w.len() && rest[..w.len()].eq_ignore_ascii_case(w))?;
    if rest[name.len()] != b' ' {
        return None;
    }
    let start = i + name.len() + 1;
    let len = b[start..]
        .iter()
        .take_while(|c| {
            c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-')
        })
        .count();
    // `Basic`/`Token` are also ordinary English ("basic requirements"): only a value shaped like a credential (a digit, or the
    // base64 characters `+ / =`) is masked. A `Bearer` value is always masked.
    let shaped = min == 1
        || b[start..start + len]
            .iter()
            .any(|c| c.is_ascii_digit() || matches!(c, b'+' | b'/' | b'='));
    (len >= min && shaped).then_some((start, start + len))
}

/// The end (exclusive) of the value starting at `v`: its closing quote, its matching bracket, or the end of the line.
fn value_end(b: &[u8], v: usize) -> usize {
    match b[v] {
        q @ (b'"' | b'\'') => {
            let mut j = v + 1;
            while j < b.len() {
                if b[j] == b'\\' {
                    j += 2;
                } else if b[j] == q {
                    return j + 1;
                } else {
                    j += 1;
                }
            }
            b.len()
        }
        b'[' | b'{' => {
            let (mut depth, mut j, mut quote) = (0i32, v, 0u8);
            while j < b.len() {
                let c = b[j];
                if quote != 0 {
                    if c == b'\\' {
                        j += 1;
                    } else if c == quote {
                        quote = 0;
                    }
                } else if c == b'"' || c == b'\'' {
                    quote = c;
                } else if c == b'[' || c == b'{' {
                    depth += 1;
                } else if c == b']' || c == b'}' {
                    depth -= 1;
                    if depth == 0 {
                        return j + 1;
                    }
                }
                j += 1;
            }
            b.len()
        }
        _ => b.len(),
    }
}

/// One line masked; the flag says it opened a YAML block scalar under a credential key.
fn mask_line(line: &str) -> (String, bool) {
    let b = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    let mut last = 0;
    let mut opens_block = false;
    while i < b.len() {
        if let Some((vs, ve)) = scheme_value(b, i) {
            out.push_str(&line[last..vs]);
            out.push_str("[redacted]");
            last = ve;
            i = ve;
            continue;
        }
        if b[i] != b'=' && b[i] != b':' {
            i += 1;
            continue;
        }
        // The key: the identifier before the delimiter (spaces and one closing quote skipped).
        let mut k_end = i;
        while k_end > 0 && b[k_end - 1] == b' ' {
            k_end -= 1;
        }
        if k_end > 0 && (b[k_end - 1] == b'"' || b[k_end - 1] == b'\'') {
            k_end -= 1;
        }
        let mut k_start = k_end;
        while k_start > 0
            && (b[k_start - 1].is_ascii_alphanumeric()
                || matches!(b[k_start - 1], b'_' | b'-' | b'.'))
        {
            k_start -= 1;
        }
        let key = &line[k_start..k_end];
        let mut v = i + 1;
        while v < b.len() && b[v] == b' ' {
            v += 1;
        }
        // An ambiguous label (`session`, `pass`, `auth` ...) is a credential only when its value looks like one (estate's entropy rule):
        // `session: 3` stays, `session=<opaque value>` goes.
        let first = line[v.min(line.len())..]
            .split(|c: char| c.is_whitespace() || c == ',' || c == ';' || c == '"' || c == '\'')
            .find(|t| !t.is_empty())
            .unwrap_or("");
        if !key.is_empty()
            && v < b.len()
            && (is_secret_text_key(key)
                || (is_secret_key(key) && wicked_estate_core::redact::value_looks_secret(first)))
        {
            let rest = line[v..].trim();
            if matches!(
                rest.split('#').next().unwrap_or("").trim(),
                "|" | ">" | "|-" | ">-" | "|+" | ">+"
            ) {
                opens_block = true;
            }
            let end = value_end(b, v);
            out.push_str(&line[last..i + 1]);
            out.push_str(" [redacted]");
            last = end;
            i = end;
            continue;
        }
        i += 1;
    }
    out.push_str(&line[last..]);
    (out, opens_block)
}

/// The key rule for TYPED TEXT (an operator's words, a log line): the same as [`is_secret_key`] minus the words that are ordinary
/// English before a colon (`session: 3`, `auth: none`, `pass: yes`, `private: true`, `salt`, `cert`, `dsn`, `signature`, `oauth`), so
/// a decision's words keep their meaning. A JSON key still uses the full rule.
fn is_secret_text_key(key: &str) -> bool {
    use wicked_estate_core::redact::{deny_key, key_words};
    const AMBIGUOUS: [&str; 9] = [
        "session",
        "auth",
        "pass",
        "private",
        "salt",
        "cert",
        "dsn",
        "signature",
        "oauth",
    ];
    if key.eq_ignore_ascii_case("auth_mode") {
        return false;
    }
    let words = key_words(key);
    words
        .iter()
        .any(|w| deny_key(w) && !AMBIGUOUS.contains(&w.as_str()))
        || words
            .windows(2)
            .any(|p| deny_key(&format!("{} {}", p[0], p[1])))
}

/// What the store will hold for `node`: estate scrubs every node on write, so the comparison with a held record is made on that form
/// (an identical resend must be `already_present`, not a "different record").
fn stored_form(node: Node) -> Node {
    wicked_estate_core::redact::scrub_node(&node).unwrap_or(node)
}

fn node_for(kind: &str, rec: &NewRecord) -> Node {
    let full = format!("{kind}/{}", rec.id);
    let mut node = Node::new(
        synthetic_symbol(kind, &rec.id),
        NodeKind::Other(kind.to_string()),
        rec.id.clone(),
        Language::new(SYMBOL_SCHEME),
        Location::new(full, Span::ZERO),
    );
    let content = mask_secret_keys(redact_json(&rec.line));
    // Partitioned by UTC day so a read of a time window is pushed into the store's scope index, never a scan of every record.
    node.scope = wicked_estate_core::Scope::parse(&scope_path(kind, record_ts_ms(&content)));
    let m = &mut node.metadata;
    m.insert("kind".to_string(), kind.into());
    m.insert("record_id".to_string(), rec.id.clone().into());
    if let Some(ts) = record_ts_ms(&content) {
        m.insert("ts".to_string(), serde_json::json!(ts));
    }
    m.insert("content".to_string(), content);
    node
}

/// Append `records` of `kind` to `to`: one transaction, deterministic ids, idempotent, append-only. `dry_run` reads and writes nothing.
pub fn append_records(
    kind: &str,
    records: &[NewRecord],
    to: &mut dyn GraphStore,
    dry_run: bool,
) -> anyhow::Result<AppendReport> {
    if !valid_kind(kind) {
        anyhow::bail!("unknown team record kind (audit_record, decision_line, broker_call)");
    }
    if records.len() > MAX_BATCH {
        anyhow::bail!("at most {MAX_BATCH} records per call");
    }
    let mut report = AppendReport {
        received: records.len(),
        dry_run,
        ..Default::default()
    };
    let total: usize = records
        .iter()
        .map(|r| serde_json::to_string(&r.line).map_or(0, |s| s.len()))
        .sum();
    if total > MAX_BATCH_BYTES {
        anyhow::bail!("a call carries at most {MAX_BATCH_BYTES} bytes of records");
    }
    let mut fresh: Vec<Node> = Vec::new();
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, rec) in records.iter().enumerate() {
        if !valid_id(&rec.id) {
            report
                .rejected
                .push((i, "the record id is not valid".to_string()));
            continue;
        }
        if serde_json::to_string(&rec.line).map_or(usize::MAX, |s| s.len()) > MAX_RECORD_BYTES {
            report
                .rejected
                .push((i, "the record is larger than 1 MiB".to_string()));
            continue;
        }
        if let Some(first) = seen.insert(rec.id.as_str(), i) {
            // The same id twice in one batch: identical lines are one record, different lines are a collision.
            if records[first].line == rec.line {
                report.already_present += 1;
            } else {
                report.rejected.push((
                    i,
                    "the id appears twice in the batch with different lines".to_string(),
                ));
            }
            continue;
        }
        let node = stored_form(node_for(kind, rec));
        match to.get_node(&node.symbol)? {
            Some(held) if held.metadata.get("content") == node.metadata.get("content") => {
                report.already_present += 1;
            }
            Some(_) => report.rejected.push((
                i,
                "a different record already holds this id: not overwritten".to_string(),
            )),
            None => fresh.push(node),
        }
    }
    if !report.rejected.is_empty() || dry_run {
        // Nothing is written when any record is refused (all or none), and a dry run counts what WOULD land.
        report.appended = if report.rejected.is_empty() {
            fresh.len()
        } else {
            0
        };
        return Ok(report);
    }
    if !fresh.is_empty() {
        to.begin_batch()?;
        // A failed write is returned WITHOUT committing: the open transaction is the caller's to drop (the engine opens a store per call
        // and drops it, which rolls the batch back), so a half-written batch is never committed.
        to.upsert_nodes(&fresh)?;
        to.commit_batch()?;
    }
    report.appended = fresh.len();
    Ok(report)
}

/// What a read asks for. `since_ms` defaults to seven days before `now_ms`; the window is at most [`MAX_DAYS`] days.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ListFilter {
    pub since_ms: Option<u64>,
    pub until_ms: Option<u64>,
    /// Only records whose actor is this: `actor.id` (audit, broker), `origin.actor.id` / `by.id` (decision lines), or the seat a
    /// broker call ran for (`attrs["wicked.seat"]`; a broker call has no human actor).
    pub actor: Option<String>,
    /// Only records of this run: `runId` (audit), `origin.run_id` (decision lines) or `traceId` (broker calls).
    pub run_id: Option<String>,
    /// At most this many (default 100, at most 500).
    pub limit: Option<usize>,
    /// Keyset cursor: continue after this `(ts, id)`.
    pub after: Option<(u64, String)>,
}

pub const MAX_DAYS: u64 = 400;

/// One stored record as a reader sees it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StoredRecord {
    pub id: String,
    pub ts: u64,
    pub content: serde_json::Value,
}

/// A page of records ordered by `(ts, id)` and the cursor of the next page (`None` at the end).
#[derive(Debug, Clone, Serialize)]
pub struct Page {
    pub records: Vec<StoredRecord>,
    pub next: Option<(u64, String)>,
}

/// Read records of `kind` in a time window, filtered, ordered `(ts, id)`, one page. The window is read one UTC day at a time through the
/// store's scope index (see [`scope_path`]), so a read costs the days it names, not the whole store.
pub fn list_records(
    store: &dyn GraphRead,
    kind: &str,
    filter: &ListFilter,
    now_ms: u64,
) -> anyhow::Result<Page> {
    use wicked_estate_core::SymbolQuery;
    if !valid_kind(kind) {
        anyhow::bail!("unknown team record kind");
    }
    let until = filter.until_ms.unwrap_or(now_ms);
    let since = filter
        .since_ms
        .unwrap_or_else(|| until.saturating_sub(7 * 86_400_000));
    if since > until {
        anyhow::bail!("since is after until");
    }
    // A continuation never re-reads the days before its cursor (a page costs the days from there on, not the whole window again).
    let since = filter
        .after
        .as_ref()
        .map_or(since, |(ats, _)| since.max(*ats));
    if since > until {
        anyhow::bail!("the cursor is after the end of the window: start again without it");
    }
    let first_day = since / 86_400_000;
    let last_day = until / 86_400_000;
    // `since <= until` holds here, so the subtraction cannot underflow; checked anyway.
    if last_day
        .checked_sub(first_day)
        .is_none_or(|d| d >= MAX_DAYS)
    {
        anyhow::bail!("the window is longer than {MAX_DAYS} days: narrow it");
    }
    let limit = filter.limit.unwrap_or(100).clamp(1, 500);
    let mut found: Vec<StoredRecord> = Vec::new();
    for day in first_day..=last_day {
        let prefix = scope_path(kind, Some(day * 86_400_000));
        let nodes = store.find_symbols(&SymbolQuery {
            kinds: vec![NodeKind::Other(kind.to_string())],
            scope_prefix: Some(prefix),
            ..Default::default()
        })?;
        for n in nodes {
            let ts = n.metadata.get("ts").and_then(|t| t.as_u64()).unwrap_or(0);
            if ts < since || ts > until {
                continue;
            }
            let content = n
                .metadata
                .get("content")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            if let Some(a) = &filter.actor {
                let ok = [
                    "/actor/id",
                    "/origin/actor/id",
                    "/by/id",
                    "/attrs/wicked.seat",
                ]
                .iter()
                .any(|p| content.pointer(p).and_then(|v| v.as_str()) == Some(a.as_str()));
                if !ok {
                    continue;
                }
            }
            if let Some(r) = &filter.run_id {
                if !["/runId", "/run_id", "/traceId", "/origin/run_id"]
                    .iter()
                    .any(|p| content.pointer(p).and_then(|v| v.as_str()) == Some(r.as_str()))
                {
                    continue;
                }
            }
            let id = n
                .metadata
                .get("record_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            // Already-served records (at or before the cursor) never join the page.
            if filter
                .after
                .as_ref()
                .is_some_and(|(ats, aid)| (ts, &id) <= (*ats, aid))
            {
                continue;
            }
            found.push(StoredRecord { id, ts, content });
        }
        // Days come in time order, so once whole days hold more than a page, every later day sorts after them: stop reading.
        if found.len() > limit {
            break;
        }
    }
    found.sort_by(|a, b| (a.ts, &a.id).cmp(&(b.ts, &b.id)));
    let more = found.len() > limit;
    found.truncate(limit);
    let next = if more {
        found.last().map(|r| (r.ts, r.id.clone()))
    } else {
        None
    };
    Ok(Page {
        records: found,
        next,
    })
}

/// Count of records of `kind` on `store`: a sanity figure only. Equal totals can hide a missing id (another install's records count
/// too), so the proof that every local line is stored compares ids (`record_ids`, crew `audit prove`), not totals. On Postgres this
/// reads the matching nodes (estate has no payload-free count), so it is an operator step, not a hot path.
pub fn count_records(store: &dyn GraphRead, kind: &str) -> anyhow::Result<usize> {
    use wicked_estate_core::SymbolQuery;
    if !valid_kind(kind) {
        anyhow::bail!("unknown team record kind");
    }
    Ok(store.count_symbols(&SymbolQuery {
        kinds: vec![NodeKind::Other(kind.to_string())],
        ..Default::default()
    })?)
}

/// Every record id of `kind` held by `store`, sorted: the proof step compares them with the ids the local files should have produced
/// (so a matching total cannot hide a missing record). Reads the kind's nodes; an operator's check, not a hot path.
pub fn record_ids(store: &dyn GraphRead, kind: &str) -> anyhow::Result<Vec<String>> {
    use wicked_estate_core::SymbolQuery;
    if !valid_kind(kind) {
        anyhow::bail!("unknown team record kind");
    }
    let mut ids: Vec<String> = store
        .find_symbols(&SymbolQuery {
            kinds: vec![NodeKind::Other(kind.to_string())],
            ..Default::default()
        })?
        .into_iter()
        .filter_map(|n| {
            n.metadata
                .get("record_id")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .collect();
    ids.sort();
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SqliteStore;

    /// The shape crew's audit writer produces (`packages/crew/src/api/audit.ts` entryOf: ts, action, actor, runId?, detail?).
    fn audit(ts: u64, action: &str) -> serde_json::Value {
        serde_json::json!({"ts": ts, "action": action, "actor": {"id": "daemon", "kind": "system", "trust": "admin"}, "runId": "r1", "detail": {"workflow": "onboarding"}})
    }

    fn rec(id: &str, line: serde_json::Value) -> NewRecord {
        NewRecord {
            id: id.to_string(),
            line,
        }
    }

    #[test]
    fn a_batch_lands_once_and_a_resend_changes_nothing() {
        let mut store = SqliteStore::in_memory().unwrap();
        let batch = vec![
            rec("s1/audit.log/0", audit(1_000, "run.launched")),
            rec("s1/audit.log/130", audit(2_000, "gate.answered")),
        ];
        let first = append_records(AUDIT_RECORD, &batch, &mut store, false).unwrap();
        assert_eq!(
            (first.received, first.appended, first.already_present),
            (2, 2, 0)
        );
        assert_eq!(count_records(&store, AUDIT_RECORD).unwrap(), 2);
        let again = append_records(AUDIT_RECORD, &batch, &mut store, false).unwrap();
        assert_eq!(
            (again.appended, again.already_present),
            (0, 2),
            "a batch re-sent after a crash lands once"
        );
        assert_eq!(
            count_records(&store, DECISION_LINE).unwrap(),
            0,
            "kinds are separate"
        );
    }

    #[test]
    fn dry_run_counts_and_writes_nothing() {
        let mut store = SqliteStore::in_memory().unwrap();
        let r = append_records(
            AUDIT_RECORD,
            &[rec("s1/audit.log/0", audit(1, "a"))],
            &mut store,
            true,
        )
        .unwrap();
        assert_eq!((r.appended, r.dry_run), (1, true));
        assert_eq!(count_records(&store, AUDIT_RECORD).unwrap(), 0);
    }

    /// Append-only and all-or-none: an id holding a DIFFERENT record is refused and the rest of that call is not written either.
    #[test]
    fn a_colliding_id_is_refused_and_nothing_of_that_call_is_written() {
        let mut store = SqliteStore::in_memory().unwrap();
        append_records(
            AUDIT_RECORD,
            &[rec("s1/audit.log/0", audit(1, "a"))],
            &mut store,
            false,
        )
        .unwrap();
        let bad = vec![
            rec("s1/audit.log/50", audit(2, "b")),
            rec("s1/audit.log/0", audit(1, "TAMPERED")),
        ];
        let r = append_records(AUDIT_RECORD, &bad, &mut store, false).unwrap();
        assert_eq!(r.rejected.len(), 1);
        assert_eq!(r.rejected[0].0, 1);
        assert_eq!(r.appended, 0);
        assert_eq!(
            count_records(&store, AUDIT_RECORD).unwrap(),
            1,
            "the good record of a refused call was written"
        );
        let held = store
            .get_node(&synthetic_symbol(AUDIT_RECORD, "s1/audit.log/0"))
            .unwrap()
            .unwrap();
        assert_eq!(
            held.metadata["content"]["action"], "a",
            "the stored record was overwritten"
        );
    }

    #[test]
    fn ids_kinds_and_sizes_are_validated() {
        let mut store = SqliteStore::in_memory().unwrap();
        for bad in ["", "../x", "a//b", "a/b c", "x/\u{e9}", &"a".repeat(301)] {
            let r = append_records(AUDIT_RECORD, &[rec(bad, audit(1, "a"))], &mut store, false)
                .unwrap();
            assert_eq!(r.rejected.len(), 1, "{bad:?}");
        }
        assert!(append_records("other", &[], &mut store, false).is_err());
        let big = serde_json::json!({"x": "y".repeat(MAX_RECORD_BYTES)});
        let r = append_records(DECISION_LINE, &[rec("s/d/0", big)], &mut store, false).unwrap();
        assert_eq!(r.rejected.len(), 1);
        let many: Vec<NewRecord> = (0..=MAX_BATCH)
            .map(|i| rec(&format!("s/f/{i}"), audit(1, "a")))
            .collect();
        assert!(append_records(AUDIT_RECORD, &many, &mut store, false).is_err());
    }

    /// Credential URLs in any string are redacted before they are stored; decision words are kept as written.
    #[test]
    fn credentials_are_redacted_and_decision_words_are_kept() {
        let pw = ["Zx9Qv7", "Lm2RtKq"].concat(); // built at run time: not a literal credential
        let pw = pw.as_str();
        let mut store = SqliteStore::in_memory().unwrap();
        let line = serde_json::json!({"op": "record", "words": "please deploy to staging", "detail": {"u": format!("postgres://u:{pw}@h/d")}});
        append_records(
            DECISION_LINE,
            &[rec("s1/decisions/_unscoped.jsonl/0", line)],
            &mut store,
            false,
        )
        .unwrap();
        let n = store
            .get_node(&synthetic_symbol(
                DECISION_LINE,
                "s1/decisions/_unscoped.jsonl/0",
            ))
            .unwrap()
            .unwrap();
        let dump = serde_json::to_string(&n).unwrap();
        assert!(!dump.contains(pw), "{dump}");
        assert_eq!(n.metadata["content"]["words"], "please deploy to staging");
    }

    /// A value under a credential-named key is masked (an opaque token has no shape to find); a resend of a line that estate itself
    /// rewrites on write (a token-shaped string) is `already_present`, never "a different record"; an oversized call is refused.
    #[test]
    fn secret_keys_are_masked_a_scrubbed_resend_is_a_no_op_and_a_huge_call_is_refused() {
        let mut store = SqliteStore::in_memory().unwrap();
        let opaque = "opaque-session-value-1234";
        let shaped = format!("ghp_{}", "a1B2".repeat(9)); // built at run time: not a literal credential
        let line = serde_json::json!({"ts": 5, "action": "x", "detail": {"api_key": opaque, "refresh_token": opaque, "attempts": 12, "note": shaped}});
        let batch = vec![rec("s1/audit.log/0", line)];
        let first = append_records(AUDIT_RECORD, &batch, &mut store, false).unwrap();
        assert_eq!((first.appended, first.rejected.len()), (1, 0));
        let again = append_records(AUDIT_RECORD, &batch, &mut store, false).unwrap();
        assert_eq!(
            (again.appended, again.already_present, again.rejected.len()),
            (0, 1, 0),
            "{again:?}"
        );
        let n = store
            .get_node(&synthetic_symbol(AUDIT_RECORD, "s1/audit.log/0"))
            .unwrap()
            .unwrap();
        let dump = serde_json::to_string(&n).unwrap();
        assert!(!dump.contains(opaque) && !dump.contains(&shaped), "{dump}");
        assert_eq!(n.metadata["content"]["detail"]["attempts"], 12);
        let big: Vec<NewRecord> = (0..40)
            .map(|i| {
                rec(
                    &format!("s/f/{i}"),
                    serde_json::json!({"ts": 1, "x": "y".repeat(500_000)}),
                )
            })
            .collect();
        assert!(append_records(AUDIT_RECORD, &big, &mut store, false).is_err());
    }

    /// Fresh checks (W20): every spelling and value type of a credential key, the operator's typed words, and nothing else lost.
    #[test]
    fn credential_keys_and_typed_pairs_are_masked_whatever_the_spelling_or_type() {
        let mut store = SqliteStore::in_memory().unwrap();
        let line = serde_json::json!({
            "op": "record", "at": 1_797_191_521_000u64, "origin": {"auth_mode": "token", "actor": {"id": "alice"}},
            "words": "deploy with DB_PASSWORD=hunter2 and api_key: k-123 please",
            "detail": {"accessToken": "a1", "clientSecret": "a2", "pwd": "a3", "cookie": "a4",
                       "credentials": {"user": "u9", "pass": "a5"}, "tokens": ["a6"], "password": 12345, "attempts": 3}
        });
        append_records(DECISION_LINE, &[rec("s/d/0", line)], &mut store, false).unwrap();
        let n = store
            .get_node(&synthetic_symbol(DECISION_LINE, "s/d/0"))
            .unwrap()
            .unwrap();
        let dump = serde_json::to_string(&n).unwrap();
        for leaked in [
            "hunter2", "k-123", "a1\"", "a2\"", "a3\"", "a4\"", "u9", "a5\"", "a6\"", "12345",
        ] {
            assert!(!dump.contains(leaked), "{leaked} survived: {dump}");
        }
        assert_eq!(n.metadata["content"]["origin"]["auth_mode"], "token");
        assert_eq!(n.metadata["content"]["detail"]["attempts"], 3);
        assert!(dump.contains("deploy with"));
    }

    /// Round 3 (fresh review W12 + codex W20): a recognisable credential in typed words never lands, and ordinary words survive.
    #[test]
    fn typed_authorization_shapes_are_masked_and_ordinary_words_keep_their_meaning() {
        let mut store = SqliteStore::in_memory().unwrap();
        let tok = ["ghp1234", "567890abcd"].concat(); // built at run time
        let words = format!(
            "run curl -H \"Authorization: Bearer abc123\" then retry with Token {tok}; password: correct horse; \
             session: 3, auth: none, pass: yes, private: true, deploy to staging"
        );
        let line = serde_json::json!({"op": "record", "at": 1_797_191_521_000u64, "words": words, "detail": {"tokens": ["arr-1", "arr-2"]}});
        append_records(DECISION_LINE, &[rec("s/d/1", line)], &mut store, false).unwrap();
        let n = store
            .get_node(&synthetic_symbol(DECISION_LINE, "s/d/1"))
            .unwrap()
            .unwrap();
        let dump = serde_json::to_string(&n).unwrap();
        for leaked in ["abc123", tok.as_str(), "horse", "arr-1", "arr-2"] {
            assert!(!dump.contains(leaked), "{leaked} survived: {dump}");
        }

        // After a credential key the rest of the line goes (conservative); the words BEFORE it and the ordinary labels are kept.
        let kept = n.metadata["content"]["words"].as_str().unwrap();
        assert!(
            kept.starts_with("run curl -H \"Authorization: [redacted]"),
            "{kept}"
        );
        let ordinary =
            mask_text_pairs("session: 3, auth: none, pass: yes, private: true, deploy to staging");
        assert_eq!(
            ordinary,
            "session: 3, auth: none, pass: yes, private: true, deploy to staging"
        );
        assert_eq!(
            mask_text_pairs("secret: |\n  l1\n  l2\nregion: eu"),
            "secret: [redacted]\n[redacted]\n[redacted]\nregion: eu"
        );
        assert_eq!(
            mask_text_pairs("{\"password\":\"ab\\\"cd\",\"n\":2}"),
            "{\"password\": [redacted],\"n\":2}"
        );
    }

    /// codex-check round 4: an opaque value under an ambiguous label is masked, ordinary English is not.
    #[test]
    fn ambiguous_labels_mask_credential_shaped_values_only_and_basic_prose_is_kept() {
        // Built at run time: no secret-shaped literal exists in the source.
        let opaque = ["Zx9Qv7Lm2R", "tKq4WpHs8N", "c3Yb"].concat();
        let basic = [["dXNlcjpw", "YXNzd29y"].concat(), "ZA==".to_string()].concat();
        let t = mask_text_pairs(&format!("session={opaque} and pass: {opaque}"));
        assert!(!t.contains(opaque.as_str()), "{t}");
        let kept = "basic requirements: token budget, session: 3, pass: yes, auth: none";
        assert_eq!(mask_text_pairs(kept), kept);
        assert!(!mask_text_pairs(&format!("Authorization: Basic {basic}")).contains(basic.as_str()));
    }

    #[test]
    fn the_same_id_twice_in_a_batch_is_one_record_or_a_collision() {
        let mut store = SqliteStore::in_memory().unwrap();
        let ok = vec![rec("s/f/0", audit(1, "a")), rec("s/f/0", audit(1, "a"))];
        let r = append_records(AUDIT_RECORD, &ok, &mut store, false).unwrap();
        assert_eq!((r.appended, r.already_present, r.rejected.len()), (1, 1, 0));
        let bad = vec![rec("s/f/9", audit(1, "a")), rec("s/f/9", audit(2, "b"))];
        let r = append_records(AUDIT_RECORD, &bad, &mut store, false).unwrap();
        assert_eq!((r.rejected.len(), r.appended), (1, 0));
    }

    #[test]
    fn days_are_civil_utc() {
        assert_eq!(day_of(0), "1970-01-01");
        assert_eq!(day_of(1_797_123_880), "2026-12-13");
        assert_eq!(day_of(951_782_400), "2000-02-29");
        assert_eq!(
            scope_path(AUDIT_RECORD, None),
            "team:audit_record/day:undated"
        );
    }

    /// The shapes crew's own writers produce, not the audit one: a decision line stamps `at` (types.ts DecisionOutcome: `at`, `by.id`),
    /// a broker call stamps `start` as an ISO string and names its run `traceId` (broker.ts:727-733). All three must land in their day.
    #[test]
    fn record_ids_lists_every_id_of_the_kind_only() {
        let mut store = SqliteStore::in_memory().unwrap();
        append_records(
            AUDIT_RECORD,
            &[rec("s/f/10", audit(1, "a")), rec("s/f/2", audit(2, "b"))],
            &mut store,
            false,
        )
        .unwrap();
        append_records(
            DECISION_LINE,
            &[rec("s/d/0", audit(1, "a"))],
            &mut store,
            false,
        )
        .unwrap();
        assert_eq!(
            record_ids(&store, AUDIT_RECORD).unwrap(),
            ["s/f/10", "s/f/2"]
        );
        assert!(record_ids(&store, "nope").is_err());
    }

    #[test]
    fn decision_and_broker_lines_are_dated_and_filtered_by_their_own_fields() {
        assert_eq!(
            parse_iso_ms("2026-12-13T19:52:01.123Z"),
            Some(1_797_191_521_123)
        );
        assert_eq!(parse_iso_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso_ms("2026-12-13 19:52:01Z"), None);
        let mut store = SqliteStore::in_memory().unwrap();
        let outcome = serde_json::json!({"op": "outcome", "id": "d1", "at": 1_797_191_521_000u64, "state": "applied", "by": {"id": "alice", "kind": "human"}});
        let call = serde_json::json!({"traceId": "run-9", "spanId": "s1", "parentSpanId": null, "name": "mcp.tool.call", "start": "2026-12-13T19:52:01.123Z", "end": "2026-12-13T19:52:01.200Z", "ms": 77, "status": {"code": "ok", "errorClass": null}, "outcome": "ok", "attrs": {"mcp.subject": "estate/memory.recall"}});
        append_records(
            DECISION_LINE,
            &[rec("s/decisions/_unscoped.jsonl/0", outcome)],
            &mut store,
            false,
        )
        .unwrap();
        append_records(BROKER_CALL, &[rec("s/h1", call)], &mut store, false).unwrap();
        let now = 1_797_191_600_000u64;
        let d = list_records(
            &store,
            DECISION_LINE,
            &ListFilter {
                actor: Some("alice".into()),
                ..Default::default()
            },
            now,
        )
        .unwrap();
        assert_eq!(d.records.len(), 1);
        let b = list_records(
            &store,
            BROKER_CALL,
            &ListFilter {
                run_id: Some("run-9".into()),
                ..Default::default()
            },
            now,
        )
        .unwrap();
        assert_eq!((b.records.len(), b.records[0].ts), (1, 1_797_191_521_123));
    }

    /// Codex check on core#2259: the run filter finds a decision by `origin.run_id` and a broker call by `traceId`; the actor filter finds a
    /// broker call by its seat; a continuation does not re-read earlier days.
    #[test]
    fn run_and_actor_filters_match_each_writers_own_fields() {
        let mut store = SqliteStore::in_memory().unwrap();
        let dec = serde_json::json!({"op": "record", "at": 1_797_191_521_000u64, "origin": {"actor": {"id": "alice"}, "run_id": "run-7"}});
        let brk = serde_json::json!({"traceId": "run-7", "start": "2026-12-13T19:52:01.123Z", "attrs": {"wicked.seat": "builder"}});
        append_records(DECISION_LINE, &[rec("s/d/0", dec)], &mut store, false).unwrap();
        append_records(BROKER_CALL, &[rec("s/h1", brk)], &mut store, false).unwrap();
        let now = 1_797_191_600_000u64;
        let f = |actor: Option<&str>, run: Option<&str>| ListFilter {
            actor: actor.map(str::to_string),
            run_id: run.map(str::to_string),
            ..Default::default()
        };
        assert_eq!(
            list_records(&store, DECISION_LINE, &f(None, Some("run-7")), now)
                .unwrap()
                .records
                .len(),
            1
        );
        assert_eq!(
            list_records(&store, DECISION_LINE, &f(Some("alice"), Some("run-7")), now)
                .unwrap()
                .records
                .len(),
            1
        );
        assert_eq!(
            list_records(&store, DECISION_LINE, &f(None, Some("other")), now)
                .unwrap()
                .records
                .len(),
            0
        );
        assert_eq!(
            list_records(&store, BROKER_CALL, &f(Some("builder"), Some("run-7")), now)
                .unwrap()
                .records
                .len(),
            1
        );
        assert_eq!(
            list_records(&store, BROKER_CALL, &f(Some("nobody"), None), now)
                .unwrap()
                .records
                .len(),
            0
        );
    }

    /// Delta review of core#2259: a cursor past the window is refused (no underflow), a malformed cursor does not parse, ties order by id,
    /// records at the day edges land in their own day, exactly 400 days is allowed and 401 is not, and a page stops reading once full.
    #[test]
    fn cursors_ties_day_edges_and_the_window_bound_are_exact() {
        let day = 86_400_000u64;
        let d0 = 1_797_033_600_000u64; // 2026-12-12T00:00:00Z
        assert_eq!(d0 % day, 0);
        let mut store = SqliteStore::in_memory().unwrap();
        let mk = |ts: u64| serde_json::json!({"ts": ts, "action": "x"});
        append_records(
            AUDIT_RECORD,
            &[
                rec("s/f/b", mk(d0 + 5)),
                rec("s/f/a", mk(d0 + 5)),        // same ts: ordered by id
                rec("s/f/e1", mk(d0 + day - 1)), // last millisecond of day 0
                rec("s/f/e2", mk(d0 + day)),     // first millisecond of day 1
            ],
            &mut store,
            false,
        )
        .unwrap();
        let until = d0 + 2 * day;
        let list = |after: Option<(u64, &str)>, since: Option<u64>, limit: usize| {
            list_records(
                &store,
                AUDIT_RECORD,
                &ListFilter {
                    since_ms: since,
                    until_ms: Some(until),
                    limit: Some(limit),
                    after: after.map(|(t, i)| (t, i.to_string())),
                    ..Default::default()
                },
                until,
            )
        };
        let all = list(None, Some(d0), 10).unwrap();
        let ids: Vec<&str> = all.records.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["s/f/a", "s/f/b", "s/f/e1", "s/f/e2"]);
        // Paging by two walks every record once, ties and the day edge included.
        let p1 = list(None, Some(d0), 2).unwrap();
        assert_eq!(
            p1.records.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["s/f/a", "s/f/b"]
        );
        let (t, i) = p1.next.clone().unwrap();
        let p2 = list(Some((t, &i)), Some(d0), 2).unwrap();
        assert_eq!(
            p2.records.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["s/f/e1", "s/f/e2"]
        );
        assert!(p2.next.is_none());
        // A cursor after the end of the window is a clear error, never a panic or a wrapped count.
        let err = list(Some((until + day * 5, "z")), Some(d0), 10)
            .unwrap_err()
            .to_string();
        assert!(err.contains("cursor is after the end"), "{err}");
        // A cursor that is not `[ts, id]` does not parse.
        assert!(serde_json::from_str::<ListFilter>(r#"{"after":"nope"}"#).is_err());
        assert!(serde_json::from_str::<ListFilter>(r#"{"after":[1]}"#).is_err());
        // Exactly 400 days (400 calendar days: first day .. first day + 399) is allowed; 401 is refused.
        let f = |days: u64| ListFilter {
            since_ms: Some(d0),
            until_ms: Some(d0 + days * day - 1),
            ..Default::default()
        };
        assert!(list_records(&store, AUDIT_RECORD, &f(400), until).is_ok());
        let e = list_records(&store, AUDIT_RECORD, &f(401), until)
            .unwrap_err()
            .to_string();
        assert!(e.contains("longer than 400 days"), "{e}");
    }

    /// A read of a window returns only that window's records, filtered, ordered (ts, id), paged by keyset, and a reader never sees
    /// another kind's records.
    #[test]
    fn a_window_is_filtered_ordered_and_paged() {
        let day = 86_400_000u64;
        let base = 1_797_100_000_000u64; // 2026-12-12
        let mut store = SqliteStore::in_memory().unwrap();
        let mk = |ts: u64, actor: &str, run: &str| serde_json::json!({"ts": ts, "action": "x", "actor": {"id": actor, "kind": "human", "trust": "admin"}, "runId": run});
        let batch = vec![
            rec("s/f/10", mk(base, "alice", "r1")),
            rec("s/f/20", mk(base + 5, "bob", "r1")),
            rec("s/f/30", mk(base + day, "alice", "r2")),
            rec("s/f/40", mk(base - 30 * day, "alice", "r0")),
        ];
        append_records(AUDIT_RECORD, &batch, &mut store, false).unwrap();
        append_records(
            DECISION_LINE,
            &[rec("s/d/0", mk(base, "alice", "r1"))],
            &mut store,
            false,
        )
        .unwrap();
        let now = base + 2 * day;
        let all = list_records(&store, AUDIT_RECORD, &ListFilter::default(), now).unwrap();
        assert_eq!(
            all.records
                .iter()
                .map(|r| r.id.as_str())
                .collect::<Vec<_>>(),
            ["s/f/10", "s/f/20", "s/f/30"],
            "the 30-day-old record is outside the default 7-day window; decisions are another kind"
        );
        let alice = list_records(
            &store,
            AUDIT_RECORD,
            &ListFilter {
                actor: Some("alice".into()),
                ..Default::default()
            },
            now,
        )
        .unwrap();
        assert_eq!(alice.records.len(), 2);
        let run2 = list_records(
            &store,
            AUDIT_RECORD,
            &ListFilter {
                run_id: Some("r2".into()),
                ..Default::default()
            },
            now,
        )
        .unwrap();
        assert_eq!(run2.records[0].id, "s/f/30");
        let p1 = list_records(
            &store,
            AUDIT_RECORD,
            &ListFilter {
                limit: Some(2),
                ..Default::default()
            },
            now,
        )
        .unwrap();
        assert_eq!(p1.records.len(), 2);
        let p2 = list_records(
            &store,
            AUDIT_RECORD,
            &ListFilter {
                limit: Some(2),
                after: p1.next.clone(),
                ..Default::default()
            },
            now,
        )
        .unwrap();
        assert_eq!(
            p2.records.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["s/f/30"]
        );
        assert!(p2.next.is_none());
        let wide = list_records(
            &store,
            AUDIT_RECORD,
            &ListFilter {
                since_ms: Some(base - 40 * day),
                ..Default::default()
            },
            now,
        )
        .unwrap();
        assert_eq!(wide.records.len(), 4);
        assert!(
            list_records(
                &store,
                AUDIT_RECORD,
                &ListFilter {
                    since_ms: Some(0),
                    ..Default::default()
                },
                now
            )
            .is_err(),
            "a window over 400 days is refused"
        );
        assert!(list_records(&store, "nope", &ListFilter::default(), now).is_err());
    }

    /// Against a real Postgres (`TEST_POSTGRES_URL`): one transaction, idempotent, read-only count.
    #[cfg(feature = "postgres")]
    #[test]
    fn records_land_on_postgres_once() {
        let Ok(base) = std::env::var("TEST_POSTGRES_URL") else {
            eprintln!("skipping: TEST_POSTGRES_URL is not set");
            return;
        };
        let schema = format!("audit_{}", &uuid::Uuid::new_v4().simple().to_string()[..16]);
        let sep = if base.contains('?') { '&' } else { '?' };
        let spec = format!("{base}{sep}schema={schema}");
        let mut rw = crate::open_store_any(Some(&spec)).unwrap();
        let batch: Vec<NewRecord> = (0..50)
            .map(|i| {
                rec(
                    &format!("s1/audit.log/{}", i * 100),
                    audit(1_000 + i, "run.launched"),
                )
            })
            .collect();
        let first = append_records(AUDIT_RECORD, &batch, &mut rw, false).unwrap();
        assert_eq!((first.appended, first.rejected.len()), (50, 0));
        let mut again_store = crate::open_store_any(Some(&spec)).unwrap();
        let again = append_records(AUDIT_RECORD, &batch, &mut again_store, false).unwrap();
        assert_eq!((again.appended, again.already_present), (0, 50));
        let ro = crate::open_store_any_ro(Some(&spec)).unwrap();
        assert_eq!(count_records(&ro, AUDIT_RECORD).unwrap(), 50);
        // The scope index serves a window read on Postgres too.
        let page = list_records(
            &ro,
            AUDIT_RECORD,
            &ListFilter {
                since_ms: Some(0),
                until_ms: Some(2_000),
                limit: Some(500),
                ..Default::default()
            },
            2_000,
        )
        .unwrap();
        assert_eq!(page.records.len(), 50);
        assert!(page
            .records
            .windows(2)
            .all(|w| (w[0].ts, &w[0].id) <= (w[1].ts, &w[1].id)));
    }
}
