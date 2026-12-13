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
//! a file outside the tree: every file is opened with `O_NOFOLLOW | O_NONBLOCK` and judged by the OPENED handle (a
//! regular file, one pass for the hash, the size and the inline content), so a link or FIFO planted after the check
//! cannot be read or block the worker; a directory is re-checked against the root just before it is listed. The
//! intended use is after the writer has finished (a QE unit has settled); a tree still being written is read as it is.
//! The store redacts token-shaped strings in node metadata on write (estate's `scrub_node`), so the stored `content`
//! of a file that carries one differs from the file; the `sha256` and `bytes` always describe the file.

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
    /// What the tree is, e.g. `qe-ledger`, `vault`, `learnings`: the first part of every record id. One plain path
    /// segment (`[A-Za-z0-9._-]+`).
    pub label: String,
    /// Whose tree it is, e.g. the crew run id: the second part of every record id. One plain path segment.
    pub scope: String,
    /// A text or JSON file up to this many bytes carries its content in the node (default 256 KiB).
    pub inline_max: u64,
    /// A file larger than this is REFUSED (reported in `failed`, not ingested), and is never read past this many
    /// bytes (default 64 MiB).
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
/// Directories and files together: the budget on the WALK (a directory of millions of entries is cut, not listed).
const MAX_ENTRIES: usize = 500_000;
/// Entries read from one directory before it is cut.
const MAX_DIR_ENTRIES: usize = 100_000;
const MAX_DEPTH: usize = 12;

fn plain_segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.starts_with('.')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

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
    if !plain_segment(&opts.label) || !plain_segment(&opts.scope) {
        anyhow::bail!("the label and the scope must each be one plain path segment ([A-Za-z0-9._-], not starting with a dot)");
    }
    let meta = std::fs::symlink_metadata(root)
        .map_err(|e| anyhow::anyhow!("cannot read the ingest root: {}", e.kind()))?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        anyhow::bail!("the ingest root is not a plain directory");
    }
    let canonical_root = std::fs::canonicalize(root)
        .map_err(|e| anyhow::anyhow!("cannot resolve the ingest root: {}", e.kind()))?;
    let mut report = IngestReport {
        dry_run,
        ..Default::default()
    };
    let mut visited = 0usize;
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        // A directory swapped for a link since it was queued would list somewhere else: it must still resolve
        // inside the root.
        match std::fs::canonicalize(&dir) {
            Ok(c) if c.starts_with(&canonical_root) => {}
            _ => {
                report.failed.push((
                    rel_of(root, &dir),
                    "directory is not inside the ingest root".to_string(),
                ));
                continue;
            }
        }
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) => {
                report.failed.push((
                    rel_of(root, &dir),
                    format!("directory not readable: {}", e.kind()),
                ));
                continue;
            }
        };
        let mut entries = Vec::new();
        for item in rd {
            if entries.len() >= MAX_DIR_ENTRIES {
                report.truncated = true;
                break;
            }
            match item {
                Ok(e) => entries.push(e),
                Err(e) => report.failed.push((
                    rel_of(root, &dir),
                    format!("directory entry not readable: {}", e.kind()),
                )),
            }
        }
        entries.sort_by_key(|e| e.file_name());
        let mut subdirs = Vec::new();
        for entry in entries {
            visited += 1;
            if visited > MAX_ENTRIES {
                report.truncated = true;
                break;
            }
            let path = entry.path();
            let rel = rel_of(root, &path);
            if path.file_name().and_then(|n| n.to_str()).is_none() {
                report
                    .failed
                    .push((rel, "name is not valid UTF-8: not ingested".to_string()));
                continue;
            }
            let m = match std::fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(e) => {
                    report
                        .failed
                        .push((rel, format!("not readable: {}", e.kind())));
                    continue;
                }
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
        if visited > MAX_ENTRIES {
            break;
        }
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

/// Open `path` as a regular file and nothing else: a final-component link is refused by the open itself and a FIFO
/// cannot block it (Unix); the opened handle, not an earlier `lstat`, decides that it is a regular file.
fn open_regular(path: &Path) -> Result<std::fs::File, String> {
    let mut oo = std::fs::OpenOptions::new();
    oo.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        oo.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    let f = oo
        .open(path)
        .map_err(|e| format!("not readable: {}", e.kind()))?;
    match f.metadata() {
        Ok(m) if m.is_file() => Ok(f),
        Ok(_) => Err("not a regular file".to_string()),
        Err(e) => Err(format!("not readable: {}", e.kind())),
    }
}

fn ingest_file(
    path: &Path,
    rel: &str,
    listed_len: u64,
    opts: &IngestOptions,
    to: &mut dyn GraphStore,
    dry_run: bool,
) -> Result<Outcome, String> {
    // A file the listing already showed as over the cap is refused without opening it.
    if listed_len > opts.hash_max {
        return Err(format!("larger than {} bytes: not ingested", opts.hash_max));
    }
    // ONE pass over ONE opened file: the hash, the size and the bounded inline content all come from the same
    // bytes, so the node can never describe one version under another's identity, and a file that grows is read
    // no further than the cap.
    let f = open_regular(path)?;
    let (digest, total, head) = {
        use std::io::Read;
        let mut limited = f.take(opts.hash_max.saturating_add(1));
        let mut h = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut total = 0u64;
        let mut head: Vec<u8> = Vec::new();
        loop {
            let n = match limited.read(&mut buf) {
                Ok(n) => n,
                // A non-blocking descriptor with nothing to read yet: a regular file never does this; a
                // file replaced by something that does is not ours to wait for.
                Err(e) => return Err(format!("read failed: {}", e.kind())),
            };
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
            let room = (opts.inline_max as usize + 1).saturating_sub(head.len());
            head.extend_from_slice(&buf[..n.min(room)]);
            total += n as u64;
        }
        if total > opts.hash_max {
            return Err(format!("larger than {} bytes: not ingested", opts.hash_max));
        }
        (h.finalize(), total, head)
    };
    let sha_full: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let id = record_id(&opts.label, &opts.scope, rel, &hex16(&digest));
    let symbol = synthetic_symbol(TEAM_RECORD, &id);
    if to
        .get_node(&symbol)
        .map_err(|e| {
            format!(
                "store read failed: {}",
                crate::emit::redact_userinfo(&e.to_string())
            )
        })?
        .is_some()
    {
        return Ok(Outcome::Present);
    }
    if dry_run {
        return Ok(Outcome::Landed);
    }
    let (content_kind, content) = if total <= opts.inline_max {
        match std::str::from_utf8(&head) {
            Ok(text) if rel.ends_with(".json") => {
                match serde_json::from_str::<serde_json::Value>(text) {
                    Ok(v) => ("json", v),
                    Err(_) => ("text", serde_json::Value::String(text.to_string())),
                }
            }
            Ok(text) => ("text", serde_json::Value::String(text.to_string())),
            Err(_) => ("binary", serde_json::Value::Null),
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
    m.insert("bytes".to_string(), serde_json::json!(total));
    m.insert("content_kind".to_string(), content_kind.into());
    m.insert("content".to_string(), content);
    // Same id means same label, scope, path and bytes, so two hosts racing here write the same node: an upsert
    // over an identical record is not an overwrite of anything different.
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
    // A count, never the payloads: a store of inline records is large.
    Ok(store.count_symbols(&SymbolQuery {
        kinds: vec![NodeKind::Other(TEAM_RECORD.to_string())],
        ..Default::default()
    })?)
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

    /// Links are never followed or ingested: the file a link points at is perfectly ingestible (default caps), and
    /// still never lands; a link as the root, and a non-directory root, are refused.
    #[cfg(unix)]
    #[test]
    fn links_are_never_followed_and_the_root_must_be_a_plain_directory() {
        let root = tree("c");
        write_ledger(&root);
        let outside = tree("c-outside");
        std::fs::write(outside.join("secret.txt"), b"not for the team").unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), root.join("link.txt")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("dirlink")).unwrap();
        let mut store = SqliteStore::in_memory().unwrap();
        let opts = IngestOptions::new("qe-ledger", "c1");
        let r = ingest_tree(&root, &opts, &mut store, false).unwrap();
        assert_eq!((r.skipped_links, r.ingested), (2, 5));
        let dump =
            serde_json::to_string(&store.find_symbols(&Default::default()).unwrap()).unwrap();
        assert!(
            !dump.contains("not for the team"),
            "a link's target is never read"
        );
        // The opener itself refuses a link even if one is swapped in after the listing.
        assert!(open_regular(&root.join("link.txt")).is_err());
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

    /// A file over the cap is refused with a reason (never read past the cap, never partly recorded) and the
    /// rest still land.
    #[test]
    fn a_file_over_the_cap_is_refused_and_the_rest_land() {
        let root = tree("cap");
        write_ledger(&root);
        let mut opts = IngestOptions::new("qe-ledger", "c1");
        opts.hash_max = 40;
        let mut store = SqliteStore::in_memory().unwrap();
        let r = ingest_tree(&root, &opts, &mut store, false).unwrap();
        assert!(
            r.failed
                .iter()
                .any(|(rel, why)| rel == "verdicts/v1.json" && why.contains("not ingested")),
            "{:?}",
            r.failed
        );
        assert_eq!(r.ingested + r.failed.len(), 5);
        assert!(r.ingested >= 1, "the small files still landed");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A store that refuses writes: every file is reported with a reason and none is lost; the same tree run
    /// again against a store that accepts lands exactly the files that failed.
    #[test]
    fn a_refusing_store_fails_files_individually_and_a_retry_lands_them() {
        let root = tree("retry");
        write_ledger(&root);
        let dir = tree("retry-db");
        let db = dir.join("t.db");
        drop(crate::open_store(Some(db.to_str().unwrap())).unwrap());
        let mut ro = crate::open_store_ro(Some(db.to_str().unwrap())).unwrap();
        let opts = IngestOptions::new("qe-ledger", "c1");
        let first = ingest_tree(&root, &opts, &mut ro, false).unwrap();
        assert_eq!((first.ingested, first.failed.len()), (0, 5));
        assert!(first
            .failed
            .iter()
            .all(|(_, why)| why.starts_with("store write failed")));
        let mut rw = crate::open_store(Some(db.to_str().unwrap())).unwrap();
        let second = ingest_tree(&root, &opts, &mut rw, false).unwrap();
        assert_eq!(
            (second.ingested, second.already_present, second.failed.len()),
            (5, 0, 0)
        );
        assert_eq!(count_records(&rw).unwrap(), 5);
        for d in [&root, &dir] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// The label and scope are single plain path segments (two different tuples can never share an id), a file
    /// name that is not UTF-8 is reported (never merged with another), a FIFO planted in the tree neither blocks
    /// nor is ingested, and a file the opened handle shows to be other than regular is refused.
    #[cfg(unix)]
    #[test]
    fn hostile_names_and_special_files_are_refused_without_blocking() {
        use std::os::unix::ffi::OsStrExt;
        let root = tree("d");
        write_ledger(&root);
        let mut store = SqliteStore::in_memory().unwrap();
        assert!(ingest_tree(&root, &IngestOptions::new("a", "b/c"), &mut store, false).is_err());
        assert!(ingest_tree(&root, &IngestOptions::new("a/b", "c"), &mut store, false).is_err());
        assert!(ingest_tree(&root, &IngestOptions::new("", "c"), &mut store, false).is_err());
        let bad = std::ffi::OsStr::from_bytes(b"bad-\xff\xfe.json");
        // Some filesystems (APFS) refuse a non-UTF-8 name outright: nothing to ingest then.
        let bad_created = std::fs::write(root.join(bad), b"{}").is_ok();
        let fifo = root.join("pipe");
        let c = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let started = std::time::Instant::now();
        let r = ingest_tree(
            &root,
            &IngestOptions::new("qe-ledger", "c1"),
            &mut store,
            false,
        )
        .unwrap();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "a FIFO never blocks the walk"
        );
        assert_eq!(r.ingested, 5, "only the ledger's own files landed");
        assert_eq!(r.skipped_links, 1, "the FIFO is not a file or a directory");
        if bad_created {
            assert!(
                r.failed
                    .iter()
                    .any(|(_, why)| why.contains("not valid UTF-8")),
                "{:?}",
                r.failed
            );
        }
        let _ = std::fs::remove_dir_all(&root);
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
