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

/// Whether a JSON key names a credential (`password`, `api_key`, `refresh_token`, `x_secret` ...): its STRING value is masked, because a
/// token with no recognisable shape (an opaque id) is only ever found by where it sits. Numbers and structure are kept.
fn is_secret_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase().replace('-', "_");
    matches!(
        k.as_str(),
        "password"
            | "passwd"
            | "secret"
            | "token"
            | "apikey"
            | "api_key"
            | "authorization"
            | "credential"
            | "credentials"
            | "private_key"
    ) || ["_token", "_secret", "_password", "_passwd", "_api_key"]
        .iter()
        .any(|s| k.ends_with(s))
}

/// `v` with the string value of every credential-named key masked, at any depth.
fn mask_secret_keys(v: serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Object(m) => serde_json::Value::Object(
            m.into_iter()
                .map(|(k, val)| {
                    let masked = if is_secret_key(&k) && val.is_string() {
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
        other => other,
    }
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
    let m = &mut node.metadata;
    m.insert("kind".to_string(), kind.into());
    m.insert("record_id".to_string(), rec.id.clone().into());
    if let Some(ts) = content.get("ts").and_then(|t| t.as_u64()) {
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

/// Count of records of `kind` on `store` (a count, never the payloads), for the proof that every local line is stored.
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
        const PW: &str = "Zx9Qv7Lm2RtKq";
        let mut store = SqliteStore::in_memory().unwrap();
        let line = serde_json::json!({"op": "record", "words": "please deploy to staging", "detail": {"u": format!("postgres://u:{PW}@h/d")}});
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
        assert!(!dump.contains(PW), "{dump}");
        assert_eq!(n.metadata["content"]["words"], "please deploy to staging");
    }

    /// A value under a credential-named key is masked (an opaque token has no shape to find); a resend of a line that estate itself
    /// rewrites on write (a token-shaped string) is `already_present`, never "a different record"; an oversized call is refused.
    #[test]
    fn secret_keys_are_masked_a_scrubbed_resend_is_a_no_op_and_a_huge_call_is_refused() {
        let mut store = SqliteStore::in_memory().unwrap();
        let opaque = "opaque-session-value-1234";
        let shaped = format!("ghp_{}", "a1B2".repeat(9)); // built at run time: not a literal credential
        let line = serde_json::json!({"ts": 5, "action": "x", "detail": {"api_key": opaque, "refresh_token": opaque, "tokens": 12, "note": shaped}});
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
        assert_eq!(n.metadata["content"]["detail"]["tokens"], 12);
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
    }
}
