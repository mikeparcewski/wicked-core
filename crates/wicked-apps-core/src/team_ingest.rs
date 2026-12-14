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
use std::path::Path;
#[cfg(not(unix))]
use std::path::PathBuf;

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

/// What a tree walk yields.
enum Event {
    /// A regular file, already OPENED (the handle is what is read: nothing re-resolves its path afterwards).
    File(String, std::fs::File),
    /// Something that could not be walked or opened, with the reason.
    Failed(String, String),
    /// A link or other non-regular entry, skipped.
    Skipped,
    /// A cap cut the walk.
    Truncated,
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
    let mut report = IngestReport {
        dry_run,
        ..Default::default()
    };
    walk(root, &mut |ev| match ev {
        Event::Skipped => report.skipped_links += 1,
        Event::Truncated => report.truncated = true,
        Event::Failed(rel, why) => report.failed.push((rel, why)),
        Event::File(rel, file) => {
            if report.files >= MAX_FILES {
                report.truncated = true;
                return;
            }
            report.files += 1;
            let source = rel.split('/').next().unwrap_or("").to_string();
            let counts = report.by_source.entry(source).or_insert((0, 0));
            counts.0 += 1;
            match ingest_file(file, &rel, opts, to, dry_run) {
                Ok(Outcome::Present) => report.already_present += 1,
                Ok(Outcome::Landed) => {
                    counts.1 += 1;
                    report.ingested += 1;
                }
                Err(reason) => report.failed.push((rel, reason)),
            }
        }
    })?;
    Ok(report)
}

enum Outcome {
    Present,
    Landed,
}

/// The walk, Unix: every directory and file is reached by `openat` from the handle of its PARENT, with `O_NOFOLLOW`
/// (and `O_DIRECTORY` for a directory), starting from the handle of the root. No path is ever resolved a second time, so a
/// directory swapped for a link, or a parent swapped under the walk, cannot redirect it: it was already open, or the open
/// is refused.
#[cfg(unix)]
fn walk(root: &Path, on: &mut dyn FnMut(Event)) -> anyhow::Result<()> {
    use std::ffi::{CStr, CString};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    let croot = CString::new(root.as_os_str().as_bytes())
        .map_err(|_| anyhow::anyhow!("the ingest root has a NUL in its name"))?;
    // SAFETY: a valid NUL-terminated path; the fd is owned immediately.
    let fd = unsafe {
        libc::open(
            croot.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        anyhow::bail!("the ingest root is not a plain directory");
    }
    // SAFETY: `fd` is a fresh descriptor nobody else owns.
    let root_fd = unsafe { OwnedFd::from_raw_fd(fd) };

    fn names(dir: &OwnedFd) -> Result<(Vec<CString>, bool), std::io::ErrorKind> {
        // SAFETY: dup'd descriptor handed to fdopendir, which then owns it (closedir closes it).
        let dup = unsafe { libc::dup(dir.as_raw_fd()) };
        if dup < 0 {
            return Err(std::io::Error::last_os_error().kind());
        }
        let d = unsafe { libc::fdopendir(dup) };
        if d.is_null() {
            let k = std::io::Error::last_os_error().kind();
            unsafe { libc::close(dup) };
            return Err(k);
        }
        let mut out = Vec::new();
        let mut cut = false;
        loop {
            // readdir answers NULL for both the end and an error; only errno tells them apart. An error is a failed directory, never
            // an empty rest (the report would look complete after an incomplete import).
            unsafe { *errno_ptr() = 0 };
            let e = unsafe { libc::readdir(d) };
            if e.is_null() {
                let errno = std::io::Error::last_os_error();
                if errno.raw_os_error().unwrap_or(0) != 0 {
                    unsafe { libc::closedir(d) };
                    return Err(errno.kind());
                }
                break;
            }
            let name = unsafe { CStr::from_ptr((*e).d_name.as_ptr()) };
            if name.to_bytes() == b"." || name.to_bytes() == b".." {
                continue;
            }
            if out.len() >= MAX_DIR_ENTRIES {
                cut = true;
                break;
            }
            out.push(name.to_owned());
        }
        unsafe { libc::closedir(d) };
        out.sort();
        Ok((out, cut))
    }

    #[cfg(target_os = "macos")]
    unsafe fn errno_ptr() -> *mut libc::c_int {
        libc::__error()
    }
    #[cfg(not(target_os = "macos"))]
    unsafe fn errno_ptr() -> *mut libc::c_int {
        libc::__errno_location()
    }

    fn rec(dir: &OwnedFd, rel: &str, depth: usize, visited: &mut usize, on: &mut dyn FnMut(Event)) {
        let (list, cut) = match names(dir) {
            Ok(v) => v,
            Err(k) => {
                on(Event::Failed(
                    rel.to_string(),
                    format!("directory not readable: {k}"),
                ));
                return;
            }
        };
        if cut {
            on(Event::Truncated);
        }
        for name in list {
            *visited += 1;
            if *visited > MAX_ENTRIES {
                on(Event::Truncated);
                return;
            }
            let Ok(n) = name.to_str() else {
                on(Event::Failed(
                    format!("{rel}{}", name.to_string_lossy()),
                    "name is not valid UTF-8: not ingested".to_string(),
                ));
                continue;
            };
            let child = format!("{rel}{n}");
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: valid fd and C string; `st` is a zeroed out-parameter.
            let r = unsafe {
                libc::fstatat(
                    dir.as_raw_fd(),
                    name.as_ptr(),
                    &mut st,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if r != 0 {
                on(Event::Failed(child, "not readable".to_string()));
                continue;
            }
            match st.st_mode & libc::S_IFMT {
                libc::S_IFDIR => {
                    if depth >= MAX_DEPTH {
                        on(Event::Truncated);
                        continue;
                    }
                    let fd = unsafe {
                        libc::openat(
                            dir.as_raw_fd(),
                            name.as_ptr(),
                            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                        )
                    };
                    if fd < 0 {
                        on(Event::Failed(
                            child,
                            "directory not openable (changed during the walk)".to_string(),
                        ));
                        continue;
                    }
                    let sub = unsafe { OwnedFd::from_raw_fd(fd) };
                    rec(&sub, &format!("{child}/"), depth + 1, visited, on);
                }
                libc::S_IFREG => {
                    let fd = unsafe {
                        libc::openat(
                            dir.as_raw_fd(),
                            name.as_ptr(),
                            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
                        )
                    };
                    if fd < 0 {
                        on(Event::Failed(
                            child,
                            "not readable (changed during the walk)".to_string(),
                        ));
                        continue;
                    }
                    let file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
                    match file.metadata() {
                        Ok(m) if m.is_file() => on(Event::File(child, file)),
                        _ => on(Event::Failed(child, "not a regular file".to_string())),
                    }
                }
                _ => on(Event::Skipped),
            }
        }
    }

    let mut visited = 0usize;
    rec(&root_fd, "", 0, &mut visited, on);
    Ok(())
}

/// The walk, other platforms: path based (no `openat`), each file opened without following a final-component link.
#[cfg(not(unix))]
fn walk(root: &Path, on: &mut dyn FnMut(Event)) -> anyhow::Result<()> {
    let meta = std::fs::symlink_metadata(root)
        .map_err(|e| anyhow::anyhow!("cannot read the ingest root: {}", e.kind()))?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        anyhow::bail!("the ingest root is not a plain directory");
    }
    let canonical_root = std::fs::canonicalize(root)
        .map_err(|e| anyhow::anyhow!("cannot resolve the ingest root: {}", e.kind()))?;
    let mut visited = 0usize;
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        match std::fs::canonicalize(&dir) {
            Ok(c) if c.starts_with(&canonical_root) => {}
            _ => {
                on(Event::Failed(
                    rel_of(root, &dir),
                    "directory is not inside the ingest root".to_string(),
                ));
                continue;
            }
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            on(Event::Failed(
                rel_of(root, &dir),
                "directory not readable".to_string(),
            ));
            continue;
        };
        let mut entries: Vec<_> = Vec::new();
        for item in rd.take(MAX_DIR_ENTRIES) {
            match item {
                Ok(e) => entries.push(e),
                // An entry the directory iterator could not read is a failed file, never a silent omission.
                Err(e) => on(Event::Failed(
                    rel_of(root, &dir),
                    format!("a directory entry could not be read: {}", e.kind()),
                )),
            }
        }
        entries.sort_by_key(|e| e.file_name());
        let mut subdirs = Vec::new();
        for entry in entries {
            visited += 1;
            if visited > MAX_ENTRIES {
                on(Event::Truncated);
                return Ok(());
            }
            let path = entry.path();
            let rel = rel_of(root, &path);
            if path.file_name().and_then(|n| n.to_str()).is_none() {
                on(Event::Failed(
                    rel,
                    "name is not valid UTF-8: not ingested".to_string(),
                ));
                continue;
            }
            let Ok(m) = std::fs::symlink_metadata(&path) else {
                on(Event::Failed(rel, "not readable".to_string()));
                continue;
            };
            let ft = m.file_type();
            if ft.is_symlink() || !(ft.is_dir() || ft.is_file()) {
                on(Event::Skipped);
            } else if ft.is_dir() {
                if depth < MAX_DEPTH {
                    subdirs.push((path, depth + 1));
                } else {
                    on(Event::Truncated);
                }
            } else {
                match std::fs::File::open(&path) {
                    Ok(f) => on(Event::File(rel, f)),
                    Err(e) => on(Event::Failed(rel, format!("not readable: {}", e.kind()))),
                }
            }
        }
        stack.extend(subdirs.into_iter().rev());
    }
    Ok(())
}

#[cfg(not(unix))]
fn rel_of(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn ingest_file(
    file: std::fs::File,
    rel: &str,
    opts: &IngestOptions,
    to: &mut dyn GraphStore,
    dry_run: bool,
) -> Result<Outcome, String> {
    let listed_len = file
        .metadata()
        .map_err(|e| format!("not readable: {}", e.kind()))?
        .len();
    // A file the handle already shows as over the cap is refused without reading it.
    if listed_len > opts.hash_max {
        return Err(format!("larger than {} bytes: not ingested", opts.hash_max));
    }
    // ONE pass over ONE opened file: the hash, the size and the bounded inline content all come from the same
    // bytes, so the node can never describe one version under another's identity, and a file that grows is read
    // no further than the cap.
    let (digest, total, head) = {
        use std::io::Read;
        let mut limited = file.take(opts.hash_max.saturating_add(1));
        let mut h = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut total = 0u64;
        let mut head: Vec<u8> = Vec::new();
        loop {
            let n = limited
                .read(&mut buf)
                .map_err(|e| format!("read failed: {}", e.kind()))?;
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
    if let Some(held) = to.get_node(&symbol).map_err(|e| {
        format!(
            "store read failed: {}",
            crate::emit::redact_userinfo(&e.to_string())
        )
    })? {
        // The id carries only 16 hex of the hash: confirm the stored full hash, so a truncated-hash collision is reported,
        // never silently counted as already present.
        return match held.metadata.get("sha256").and_then(|v| v.as_str()) {
            Some(stored) if stored == sha_full => Ok(Outcome::Present),
            _ => Err(
                "a different record already holds this id (hash mismatch): not ingested"
                    .to_string(),
            ),
        };
    }
    if dry_run {
        return Ok(Outcome::Landed);
    }
    let (content_kind, content) = if total <= opts.inline_max {
        match std::str::from_utf8(&head) {
            // A NUL is not text: it would be rejected by the database's text types, so it is binary (hash and size only).
            Ok(text) if text.contains('\0') => ("binary", serde_json::Value::Null),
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
    // Credentials: URL userinfo and token shapes are redacted, and a string under a credential-named key (`password`, `api_key`,
    // `*_token` ...) is masked; estate scrubs the recognised patterns again on write. An opaque value in free text cannot be found.
    m.insert(
        "content".to_string(),
        mask_secret_keys(crate::emit::redact_json(&content)),
    );
    // Same id means same label, scope, path and bytes, so two hosts racing here write the same node.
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

/// Whether a JSON key names a credential: its STRING value is masked (an opaque token has no shape to find, only a place).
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
        .any(|x| k.ends_with(x))
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SqliteStore;
    use std::path::PathBuf;
    use wicked_estate_core::GraphWrite;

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

    /// R-B (W20): the walk holds directory handles, not paths. A sibling directory swapped for a link to somewhere else
    /// while the walk is running is never entered (nothing under it, and nothing it points at, is ingested).
    #[cfg(unix)]
    #[test]
    fn a_directory_swapped_for_a_link_mid_walk_is_never_entered() {
        let root = tree("swap");
        let outside = tree("swap-outside");
        std::fs::write(outside.join("secret.txt"), b"not for the team").unwrap();
        for d in ["a", "b"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
            std::fs::write(root.join(d).join("f.txt"), format!("{d} file")).unwrap();
        }
        let mut seen = Vec::new();
        let mut swapped = false;
        walk(&root, &mut |ev| {
            if let Event::File(rel, _) = ev {
                if !swapped {
                    swapped = true;
                    std::fs::rename(root.join("b"), root.join("b-moved")).unwrap();
                    std::os::unix::fs::symlink(&outside, root.join("b")).unwrap();
                }
                seen.push(rel);
            }
        })
        .unwrap();
        assert!(seen.contains(&"a/f.txt".to_string()));
        assert!(
            seen.iter()
                .all(|r| !r.starts_with("b/") && !r.contains("secret")),
            "{seen:?}"
        );
        for d in [&root, &outside] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// R-B: a stored record that shares the 16-hex id but not the full hash is reported, never counted as present; a file with a
    /// NUL is binary (hash and size only), not text.
    #[test]
    fn an_id_collision_is_reported_and_a_nul_file_is_binary() {
        let root = tree("coll");
        std::fs::write(root.join("a.txt"), b"hello").unwrap();
        std::fs::write(root.join("n.txt"), b"a\0b").unwrap();
        let opts = IngestOptions::new("qe-ledger", "c1");
        let mut store = SqliteStore::in_memory().unwrap();
        let first = ingest_tree(&root, &opts, &mut store, false).unwrap();
        assert_eq!((first.ingested, first.failed.len()), (2, 0));
        let nul_id = record_id("qe-ledger", "c1", "n.txt", &first_hash(&root, "n.txt"));
        let nul = store
            .get_node(&synthetic_symbol(TEAM_RECORD, &nul_id))
            .unwrap()
            .unwrap();
        assert_eq!(nul.metadata["content_kind"], "binary");
        // Forge a different record under a.txt's id.
        let a_id = record_id("qe-ledger", "c1", "a.txt", &first_hash(&root, "a.txt"));
        let mut forged = store
            .get_node(&synthetic_symbol(TEAM_RECORD, &a_id))
            .unwrap()
            .unwrap();
        forged
            .metadata
            .insert("sha256".to_string(), "0".repeat(64).into());
        store.upsert_nodes(&[forged]).unwrap();
        let again = ingest_tree(&root, &opts, &mut store, false).unwrap();
        assert_eq!(again.already_present, 1, "n.txt is genuinely present");
        assert!(
            again
                .failed
                .iter()
                .any(|(rel, why)| rel == "a.txt" && why.contains("hash mismatch")),
            "{:?}",
            again.failed
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Codex check (W20): a credential in an imported evidence file does not reach the shared store: a URL's userinfo, a token shape
    /// and the string under a credential-named key are all masked, and numbers and structure are kept.
    #[test]
    fn credentials_in_evidence_files_are_masked_before_they_are_stored() {
        let root = tree("cred");
        let shaped = format!("ghp_{}", "a1B2".repeat(9)); // built at run time: not a literal credential
        let body = serde_json::json!({
            "url": "postgres://u:Zx9Qv7Lm2RtKq@h:5432/d",
            "password": "opaque-value-1", "nested": {"api_key": "opaque-value-2", "deploy_token": "opaque-value-3"},
            "note": shaped, "attempts": 3
        });
        std::fs::write(root.join("e.json"), body.to_string()).unwrap();
        let mut store = SqliteStore::in_memory().unwrap();
        let r = ingest_tree(
            &root,
            &IngestOptions::new("qe-ledger", "c1"),
            &mut store,
            false,
        )
        .unwrap();
        assert_eq!((r.ingested, r.failed.len()), (1, 0));
        let id = record_id("qe-ledger", "c1", "e.json", &first_hash(&root, "e.json"));
        let n = store
            .get_node(&synthetic_symbol(TEAM_RECORD, &id))
            .unwrap()
            .unwrap();
        let dump = serde_json::to_string(&n).unwrap();
        for leaked in [
            "Zx9Qv7Lm2RtKq",
            "opaque-value-1",
            "opaque-value-2",
            "opaque-value-3",
            &shaped,
        ] {
            assert!(!dump.contains(leaked), "{leaked} reached the store: {dump}");
        }
        assert_eq!(n.metadata["content"]["attempts"], 3);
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
