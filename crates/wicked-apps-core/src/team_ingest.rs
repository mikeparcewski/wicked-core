//! Ingest a directory of local records into a team store as append-only nodes (crew#2155).
//!
//! The QE acceptance ledger (`<evidence root>/.wicked-qe/{verdicts,runs,scenarios,projects,evidence}`), the vault's
//! evidence and the learnings are written by seats and tools as plain files, because a seat never holds the
//! database credential. This is the daemon's half: it walks such a tree READ-ONLY and lands every regular file as
//! one `team_record` node on the team store, so a teammate (or an auditor) can see it from any machine and the file
//! inventory can prove the files are no longer the only copy.
//!
//! Identity: a record's id is `<label>/<scope>/<relative path>@<sha256 of the bytes, 16 hex>`. The same bytes at the
//! same path land once however many times and from however many hosts they are ingested; a file that changed lands as
//! a NEW node beside the old one (append-only history, never an overwrite). A run twice, or cut short and run again,
//! writes only what is missing.
//!
//! Content: a `.json` file's parsed value rides in the node (`content`), a small text file's text does, anything
//! larger or binary carries its hash and size only (`content: null`) and stays where it is (the committed branch or
//! the evidence directory). A symlink is never followed and never ingested (counted), so the walk can not be aimed at
//! a file outside the tree.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::{
    synthetic_symbol, GraphRead, GraphStore, Language, Location, Node, NodeKind, Span,
    SYMBOL_SCHEME,
};

/// The node kind every ingested record carries.
pub const TEAM_RECORD: &str = "team_record";

/// What to ingest and how.
#[derive(Debug, Clone)]
pub struct IngestOptions {
    /// What the tree is, e.g. `qe-ledger`, `vault`, `learnings`: the first part of every record id.
    pub label: String,
    /// Whose tree it is, e.g. the crew run id: the second part of every record id.
    pub scope: String,
    /// A text or JSON file up to this many bytes carries its content in the node (default 256 KiB).
    pub inline_max: u64,
    /// A file larger than this is recorded by hash and size only, and not read into memory (default 64 MiB).
    pub hash_max: u64,
}

impl IngestOptions {
    pub fn new(label: impl Into<String>, scope: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            scope: scope.into(),
            inline_max: 256 * 1024,
            hash_max: 64 * 1024 * 1024,
        }
    }
}

/// What an ingest found and did. `ingested` counts nodes written (or, on a dry run, that WOULD be written).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct IngestReport {
    /// Regular files seen.
    pub files: usize,
    pub already_present: usize,
    pub ingested: usize,
    pub dry_run: bool,
    /// Links and other non-regular entries skipped (never followed).
    pub skipped_links: usize,
    /// First path component (`verdicts`, `runs`, ...) -> (files, ingested).
    pub by_source: BTreeMap<String, (usize, usize)>,
    /// `(relative path, reason)` for each file that could not be read or written; the rest still landed.
    pub failed: Vec<(String, String)>,
    /// The tree was cut short at the file-count cap: the counts are a floor.
    pub truncated: bool,
}

const MAX_FILES: usize = 200_000;
const MAX_DEPTH: usize = 12;

fn hex16(d: &[u8]) -> String {
    d.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// The record id of a file with these bytes (see the module doc).
pub fn record_id(label: &str, scope: &str, rel: &str, sha16: &str) -> String {
    format!("{label}/{scope}/{rel}@{sha16}")
}

/// Walk `root` read-only and land every regular file on `to`. `dry_run` reads both sides and writes nothing.
pub fn ingest_tree(
    root: &Path,
    opts: &IngestOptions,
    to: &mut dyn GraphStore,
    dry_run: bool,
) -> anyhow::Result<IngestReport> {
    let meta = std::fs::symlink_metadata(root)
        .map_err(|e| anyhow::anyhow!("cannot read the ingest root: {}", e.kind()))?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        anyhow::bail!("the ingest root is not a plain directory");
    }
    let mut report = IngestReport {
        dry_run,
        ..Default::default()
    };
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let mut entries: Vec<_> = match std::fs::read_dir(&dir) {
            Ok(rd) => rd.filter_map(|e| e.ok()).collect(),
            Err(e) => {
                let rel = rel_of(root, &dir);
                report
                    .failed
                    .push((rel, format!("directory not readable: {}", e.kind())));
                continue;
            }
        };
        entries.sort_by_key(|e| e.file_name());
        // Pushed in reverse so the walk visits in name order (a stable, repeatable report).
        let mut subdirs = Vec::new();
        for entry in entries {
            let path = entry.path();
            let Ok(m) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let ft = m.file_type();
            if ft.is_symlink() || !(ft.is_dir() || ft.is_file()) {
                report.skipped_links += 1;
                continue;
            }
            if ft.is_dir() {
                if depth < MAX_DEPTH {
                    subdirs.push((path, depth + 1));
                } else {
                    report.truncated = true;
                }
                continue;
            }
            if report.files >= MAX_FILES {
                report.truncated = true;
                continue;
            }
            report.files += 1;
            let rel = rel_of(root, &path);
            let source = rel.split('/').next().unwrap_or("").to_string();
            let counts = report.by_source.entry(source).or_insert((0, 0));
            counts.0 += 1;
            match ingest_file(&path, &rel, m.len(), opts, to, dry_run) {
                Ok(Outcome::Present) => report.already_present += 1,
                Ok(Outcome::Landed) => {
                    counts.1 += 1;
                    report.ingested += 1;
                }
                Err(reason) => report.failed.push((rel, reason)),
            }
        }
        stack.extend(subdirs.into_iter().rev());
    }
    Ok(report)
}

enum Outcome {
    Present,
    Landed,
}

fn rel_of(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn ingest_file(
    path: &Path,
    rel: &str,
    len: u64,
    opts: &IngestOptions,
    to: &mut dyn GraphStore,
    dry_run: bool,
) -> Result<Outcome, String> {
    // Hash by streaming: a large file is never held whole.
    let digest = {
        use std::io::Read;
        let mut f = std::fs::File::open(path).map_err(|e| format!("not readable: {}", e.kind()))?;
        let mut h = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut read_total = 0u64;
        loop {
            let n = f
                .read(&mut buf)
                .map_err(|e| format!("read failed: {}", e.kind()))?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
            read_total += n as u64;
            if read_total > opts.hash_max {
                return Err(format!("larger than {} bytes: not ingested", opts.hash_max));
            }
        }
        h.finalize()
    };
    let sha_full: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let id = record_id(&opts.label, &opts.scope, rel, &hex16(&digest));
    let symbol = synthetic_symbol(TEAM_RECORD, &id);
    if to
        .get_node(&symbol)
        .map_err(|e| format!("store read failed: {e}"))?
        .is_some()
    {
        return Ok(Outcome::Present);
    }
    if dry_run {
        return Ok(Outcome::Landed);
    }
    let (content_kind, content) = if len <= opts.inline_max {
        match std::fs::read(path) {
            Ok(bytes) => match std::str::from_utf8(&bytes) {
                Ok(text) if rel.ends_with(".json") => {
                    match serde_json::from_str::<serde_json::Value>(text) {
                        Ok(v) => ("json", v),
                        Err(_) => ("text", serde_json::Value::String(text.to_string())),
                    }
                }
                Ok(text) => ("text", serde_json::Value::String(text.to_string())),
                Err(_) => ("binary", serde_json::Value::Null),
            },
            Err(e) => return Err(format!("read failed: {}", e.kind())),
        }
    } else {
        ("large", serde_json::Value::Null)
    };
    let mut node = Node::new(
        symbol,
        NodeKind::Other(TEAM_RECORD.to_string()),
        rel.to_string(),
        Language::new(SYMBOL_SCHEME),
        Location::new(format!("{TEAM_RECORD}/{id}"), Span::ZERO),
    );
    let m = &mut node.metadata;
    m.insert("label".to_string(), opts.label.clone().into());
    m.insert("scope".to_string(), opts.scope.clone().into());
    m.insert("rel".to_string(), rel.to_string().into());
    m.insert("sha256".to_string(), sha_full.into());
    m.insert("bytes".to_string(), serde_json::json!(len));
    m.insert("content_kind".to_string(), content_kind.into());
    m.insert("content".to_string(), content);
    to.upsert_nodes(std::slice::from_ref(&node)).map_err(|e| {
        format!(
            "store write failed: {}",
            crate::emit::redact_userinfo(&e.to_string())
        )
    })?;
    Ok(Outcome::Landed)
}

/// Count of `team_record` nodes on `store` (the read side, for a before/after comparison).
pub fn count_records(store: &dyn GraphRead) -> anyhow::Result<usize> {
    use wicked_estate_core::SymbolQuery;
    Ok(store
        .find_symbols(&SymbolQuery {
            kinds: vec![NodeKind::Other(TEAM_RECORD.to_string())],
            ..Default::default()
        })?
        .len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SqliteStore;

    fn tree(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("wicked-team-ingest-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The shape wicked-core writes for a QE verdict (`src/qe_acceptance/review.rs:1166`), with paths scrubbed.
    fn write_ledger(root: &Path) {
        for d in ["verdicts", "runs", "evidence/r1"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let verdict = serde_json::json!({
            "id": "v1", "run_id": "r1", "verdict": "PASS",
            "evidence_path": "/scrubbed/.wicked-qe/evidence/r1",
            "reviewer": "acceptance-test-reviewer", "reason": "recorded by wicked-core",
            "crew_run_id": "c1", "review_session": "n1", "recorded_by": "wicked-core",
            "reviewer_seat": "copilot", "created_at": "2026-12-13T01:39:41.686Z",
            "updated_at": "2026-12-13T01:39:41.686Z", "deleted": 0, "deleted_at": null
        });
        std::fs::write(
            root.join("verdicts/v1.json"),
            serde_json::to_vec_pretty(&verdict).unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("runs/r1.json"),
            br#"{"id":"r1","status":"running"}"#,
        )
        .unwrap();
        std::fs::write(root.join("evidence/r1/scenario.md"), b"# scenario\n").unwrap();
        std::fs::write(
            root.join("evidence/r1/blob.bin"),
            [0xffu8, 0xfe, 0x00, 0x01],
        )
        .unwrap();
        std::fs::write(root.join("config.json"), br#"{"version":"1.0"}"#).unwrap();
    }

    #[test]
    fn a_ledger_tree_lands_once_and_a_second_run_changes_nothing() {
        let root = tree("a");
        write_ledger(&root);
        let mut store = SqliteStore::in_memory().unwrap();
        let opts = IngestOptions::new("qe-ledger", "c1");
        let dry = ingest_tree(&root, &opts, &mut store, true).unwrap();
        assert_eq!(
            (dry.files, dry.ingested, dry.already_present, dry.dry_run),
            (5, 5, 0, true)
        );
        assert_eq!(
            count_records(&store).unwrap(),
            0,
            "a dry run writes nothing"
        );
        let first = ingest_tree(&root, &opts, &mut store, false).unwrap();
        assert_eq!(
            (first.files, first.ingested, first.already_present),
            (5, 5, 0)
        );
        assert_eq!(first.by_source["verdicts"], (1, 1));
        assert_eq!(first.by_source["evidence"], (2, 2));
        assert_eq!(count_records(&store).unwrap(), 5);
        let again = ingest_tree(&root, &opts, &mut store, false).unwrap();
        assert_eq!(
            (again.ingested, again.already_present),
            (0, 5),
            "idempotent"
        );
        // The verdict's JSON rides in the node; the binary carries its hash only.
        let id = record_id(
            "qe-ledger",
            "c1",
            "verdicts/v1.json",
            &first_hash(&root, "verdicts/v1.json"),
        );
        let node = store
            .get_node(&synthetic_symbol(TEAM_RECORD, &id))
            .unwrap()
            .unwrap();
        assert_eq!(node.metadata["content"]["verdict"], "PASS");
        assert_eq!(node.metadata["content_kind"], "json");
        let bin = record_id(
            "qe-ledger",
            "c1",
            "evidence/r1/blob.bin",
            &first_hash(&root, "evidence/r1/blob.bin"),
        );
        let node = store
            .get_node(&synthetic_symbol(TEAM_RECORD, &bin))
            .unwrap()
            .unwrap();
        assert_eq!(node.metadata["content_kind"], "binary");
        assert!(node.metadata["content"].is_null());
        let _ = std::fs::remove_dir_all(&root);
    }

    fn first_hash(root: &Path, rel: &str) -> String {
        hex16(&Sha256::digest(std::fs::read(root.join(rel)).unwrap()))
    }

    /// A changed file is a new record beside the old one (append-only); the same scope and bytes elsewhere
    /// (another run's tree) do not collide.
    #[test]
    fn a_changed_file_is_a_new_record_and_scopes_do_not_collide() {
        let root = tree("b");
        write_ledger(&root);
        let mut store = SqliteStore::in_memory().unwrap();
        ingest_tree(
            &root,
            &IngestOptions::new("qe-ledger", "c1"),
            &mut store,
            false,
        )
        .unwrap();
        std::fs::write(
            root.join("runs/r1.json"),
            br#"{"id":"r1","status":"passed"}"#,
        )
        .unwrap();
        let r = ingest_tree(
            &root,
            &IngestOptions::new("qe-ledger", "c1"),
            &mut store,
            false,
        )
        .unwrap();
        assert_eq!((r.ingested, r.already_present), (1, 4));
        assert_eq!(count_records(&store).unwrap(), 6);
        let other = ingest_tree(
            &root,
            &IngestOptions::new("qe-ledger", "c2"),
            &mut store,
            false,
        )
        .unwrap();
        assert_eq!(other.ingested, 5, "another scope ingests its own copies");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Links are never followed or ingested; a non-directory root is refused; a file over the hash cap is
    /// reported, not read.
    #[cfg(unix)]
    #[test]
    fn links_are_skipped_the_root_must_be_a_plain_directory_and_huge_files_are_refused() {
        let root = tree("c");
        write_ledger(&root);
        let outside = tree("c-outside");
        std::fs::write(outside.join("secret.txt"), b"not for the team").unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), root.join("link.txt")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("dirlink")).unwrap();
        let mut store = SqliteStore::in_memory().unwrap();
        let mut opts = IngestOptions::new("qe-ledger", "c1");
        opts.hash_max = 8;
        let r = ingest_tree(&root, &opts, &mut store, false).unwrap();
        assert_eq!(r.skipped_links, 2);
        assert!(r
            .failed
            .iter()
            .any(|(rel, why)| rel == "verdicts/v1.json" && why.contains("not ingested")));
        let dump =
            serde_json::to_string(&store.find_symbols(&Default::default()).unwrap()).unwrap();
        assert!(
            !dump.contains("not for the team"),
            "a link's target is never read"
        );
        assert!(ingest_tree(&root.join("config.json"), &opts, &mut store, false).is_err());
        let link_root = tree("c-linkroot");
        std::os::unix::fs::symlink(&root, link_root.join("r")).unwrap();
        assert!(
            ingest_tree(&link_root.join("r"), &opts, &mut store, false).is_err(),
            "a link as the root is refused"
        );
        for d in [&root, &outside, &link_root] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// Against a real Postgres (`TEST_POSTGRES_URL`): the same tree lands on a team schema once, a second run
    /// (even from a fresh connection) lands nothing, and the read-only opener sees the records.
    #[cfg(feature = "postgres")]
    #[test]
    fn a_ledger_tree_lands_on_postgres_once() {
        let Ok(base) = std::env::var("TEST_POSTGRES_URL") else {
            eprintln!("skipping: TEST_POSTGRES_URL is not set");
            return;
        };
        let root = tree("pg");
        write_ledger(&root);
        let schema = format!(
            "qe_ingest_{}",
            &uuid::Uuid::new_v4().simple().to_string()[..16]
        );
        let sep = if base.contains('?') { '&' } else { '?' };
        let spec = format!("{base}{sep}schema={schema}");
        let opts = IngestOptions::new("qe-ledger", "c1");
        let mut rw = crate::open_store_any(Some(&spec)).unwrap();
        let first = ingest_tree(&root, &opts, &mut rw, false).unwrap();
        assert_eq!((first.ingested, first.failed.len()), (5, 0));
        let mut again_store = crate::open_store_any(Some(&spec)).unwrap();
        let again = ingest_tree(&root, &opts, &mut again_store, false).unwrap();
        assert_eq!((again.ingested, again.already_present), (0, 5));
        let ro = crate::open_store_any_ro(Some(&spec)).unwrap();
        assert_eq!(count_records(&ro).unwrap(), 5);
        let _ = std::fs::remove_dir_all(&root);
    }
}
