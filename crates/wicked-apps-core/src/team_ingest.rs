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
        let (mut entries, cut) = take_dir_entries(rd, MAX_DIR_ENTRIES, |k| {
            // An entry the directory iterator could not read is a failed file, never a silent omission.
            on(Event::Failed(
                rel_of(root, &dir),
                format!("a directory entry could not be read: {k}"),
            ));
        });
        if cut {
            on(Event::Truncated);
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
    if let Some(held) = to
        .get_node(&symbol)
        .map_err(|e| format!("store read failed: {}", scrub_message(&e.to_string())))?
    {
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
    let content = match content {
        serde_json::Value::String(t) => serde_json::Value::String(mask_text_pairs(&t)),
        other => mask_secret_keys(other),
    };
    m.insert("content".to_string(), crate::emit::redact_json(&content));
    // Same id means same label, scope, path and bytes, so two hosts racing here write the same node.
    to.upsert_nodes(std::slice::from_ref(&node))
        .map_err(|e| format!("store write failed: {}", scrub_message(&e.to_string())))?;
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

/// Whether a key names a credential: estate's own rule (words split on punctuation and camelCase, so `accessToken`, `client_secret`,
/// `DB_PASSWORD`, `pwd`, `pass`, `cookie`, `auth`, `session`, `signature` all count), plus `sas`.
fn is_secret_key(key: &str) -> bool {
    use wicked_estate_core::redact::{deny_key, key_words};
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
    (len >= min).then_some((start, start + len))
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
        if !key.is_empty() && is_secret_key(key) && v < b.len() {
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

/// An error message with URL userinfo and token shapes scrubbed (a store error can echo a value it was handed).
fn scrub_message(msg: &str) -> String {
    mask_text_pairs(&crate::emit::redact_userinfo(
        &wicked_estate_core::redact::scrub(msg),
    ))
}

/// The entries of a directory listing, at most `max`: an entry that could not be read is reported through `on_err`, and a listing
/// longer than `max` is cut with `true` (the report must say so, never look complete). Shared by the Windows walk and its test.
#[cfg(any(test, not(unix)))]
fn take_dir_entries<T>(
    it: impl Iterator<Item = std::io::Result<T>>,
    max: usize,
    mut on_err: impl FnMut(std::io::ErrorKind),
) -> (Vec<T>, bool) {
    let mut out = Vec::new();
    let mut cut = false;
    for item in it {
        if out.len() >= max {
            cut = true;
            break;
        }
        match item {
            Ok(e) => out.push(e),
            Err(e) => on_err(e.kind()),
        }
    }
    (out, cut)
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

    /// Fresh review of core#2234 (W12): every spelling of a credential key, every value type, and the text formats.
    #[test]
    fn credential_keys_are_masked_in_every_spelling_value_type_and_text_format() {
        let j = mask_secret_keys(serde_json::json!({
            "accessToken": "a1", "clientSecret": "a2", "refreshToken": "a3", "pwd": "a4", "pass": "a5", "secret_key": "a6",
            "access_key": "a7", "cookie": "a8", "Authorization": "a9", "sasToken": "b1",
            "credentials": {"user": "u", "pass": "b2"}, "tokens": ["b3", "b4"], "password": 12345, "apiKey": {"v": "b5"},
            "attempts": 3, "name": "ok"
        }));
        let dump = j.to_string();
        for leaked in [
            "a1", "a2", "a3", "a4", "a5", "a6", "a7", "a8", "a9", "b1", "b2", "b3", "b4", "b5",
            "12345", "\"u\"",
        ] {
            assert!(!dump.contains(leaked), "{leaked} survived: {dump}");
        }
        assert_eq!(j["attempts"], 3);
        assert_eq!(j["name"], "ok");
        let t = mask_text_pairs("DB_PASSWORD=hunter2\nexport API_KEY='k-123' # note\npassword: hunter3\n[auth]\nclient_secret = s3cr3t\n{\"accessToken\":\"jt-1\",\"n\":1}\nurl=http://h/x?a=1&b=2 retries=4\nuser: bob\n");
        for leaked in ["hunter2", "k-123", "hunter3", "s3cr3t", "jt-1"] {
            assert!(!t.contains(leaked), "{leaked} survived: {t}");
        }
        assert!(
            t.contains("retries=4") && t.contains("user: bob") && t.contains("\"n\":1"),
            "{t}"
        );
    }

    /// The same, end to end through the importer: an `.env` and a `.jsonl` file land masked, and a store error echoing a token shape is scrubbed.
    #[test]
    fn text_evidence_files_and_error_messages_are_scrubbed() {
        let root = tree("textcred");
        std::fs::write(root.join("run.env"), "DB_PASSWORD=hunter2\nREGION=eu\n").unwrap();
        std::fs::write(
            root.join("l.jsonl"),
            "{\"clientSecret\":\"sec-9\",\"ok\":1}\n",
        )
        .unwrap();
        let mut store = SqliteStore::in_memory().unwrap();
        let r = ingest_tree(
            &root,
            &IngestOptions::new("qe-ledger", "c1"),
            &mut store,
            false,
        )
        .unwrap();
        assert_eq!((r.ingested, r.failed.len()), (2, 0));
        for rel in ["run.env", "l.jsonl"] {
            let id = record_id("qe-ledger", "c1", rel, &first_hash(&root, rel));
            let n = store
                .get_node(&synthetic_symbol(TEAM_RECORD, &id))
                .unwrap()
                .unwrap();
            let dump = serde_json::to_string(&n).unwrap();
            assert!(
                !dump.contains("hunter2") && !dump.contains("sec-9"),
                "{rel}: {dump}"
            );
        }
        let shaped = format!("boom ghp_{}", "a1B2".repeat(9));
        assert!(
            !scrub_message(&shaped).contains("a1B2a1B2"),
            "{}",
            scrub_message(&shaped)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Round 3 (fresh review, W12): a recognisable credential must not leak from text. Each shape below leaked on 8f284f68.
    #[test]
    fn authorization_shapes_blocks_arrays_and_escaped_quotes_are_masked_conservatively() {
        let t = mask_text_pairs(concat!(
            "curl -H \"Authorization: Bearer abc123\" https://h/api\n",
            "curl -H 'X: 1' -H \"Proxy: Basic dXNlcjpwYXNzd29yZA==\"\n",
            "retry with Token ghp1234567890abcd please\n",
            "password: correct horse battery staple\n",
            "{\"tokens\":[\"arr-1\",\"arr-2\"],\"n\":1}\n",
            "{\"password\":\"ab\\\"cd-esc\",\"after\":2}\n",
            "secret: |\n",
            "  block-line-1\n",
            "  block-line-2\n",
            "region: eu\n",
        ));
        for leaked in [
            "abc123",
            "dXNlcjpwYXNzd29yZA",
            "ghp1234567890abcd",
            "horse",
            "staple",
            "arr-1",
            "arr-2",
            "cd-esc",
            "block-line-1",
            "block-line-2",
        ] {
            assert!(!t.contains(leaked), "{leaked} survived:\n{t}");
        }
        assert!(
            t.contains("region: eu") && t.contains("\"n\":1") && t.contains("\"after\":2"),
            "{t}"
        );
        // The same shapes in a JSON string value and in a store error message.
        let j = mask_secret_keys(
            serde_json::json!({"cmd": "curl -H 'Authorization: Bearer jv-77'", "note": "sent Bearer zz9top"}),
        );
        assert!(
            !j.to_string().contains("jv-77") && !j.to_string().contains("zz9top"),
            "{j}"
        );
        assert!(!scrub_message("refused: Authorization: Bearer err-55").contains("err-55"));
    }

    /// The Windows listing helper (shared with the Unix test run): unreadable entries are reported, an over-long listing is cut and says so.
    #[test]
    fn a_directory_listing_reports_unreadable_entries_and_a_cut() {
        let items: Vec<std::io::Result<u32>> = vec![
            Ok(1),
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
            Ok(2),
            Ok(3),
        ];
        let mut errs = Vec::new();
        let (got, cut) = take_dir_entries(items.into_iter(), 2, |k| errs.push(k));
        assert_eq!((got, cut), (vec![1, 2], true));
        assert_eq!(errs, [std::io::ErrorKind::PermissionDenied]);
        let (all, cut) = take_dir_entries((1..=3).map(Ok::<u32, std::io::Error>), 3, |_| {});
        assert_eq!((all.len(), cut), (3, false));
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
