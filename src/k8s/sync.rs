//! The replica sync (PARITY B11, D1): how a unit's host paths reach its run's replica volume and
//! how a creator's changes come back.
//!
//! **One stream format, both directions.** The engine never parses a tar header written by a
//! seat. Both directions use one framed stream: [`MAGIC`], then roots ([`ROOT`] marker: the
//! root's replica path and its mode), each followed by its entries (a kind byte, a length-prefixed
//! path relative to the root, a length-prefixed body), then [`END`]. A stream without its end
//! marker is truncated and refused whole. The engine side is [`encode_root`] / [`decode`]; the
//! pod side is [`POD_CODEC`], a fixed Python program run with `python3 -I` in the run's sync pod
//! (the checks image), which only reads and writes bytes: it never runs repository code.
//!
//! **Modes.** `tree` = a unit's worktree: the files git lists (tracked, plus untracked and not
//! ignored), never anything under `.git`. `git` = the replica's own `.git`, rebuilt by the engine
//! at every copy-in (a seat's hooks or config never reach a later unit). `plain` = any other
//! root, copied whole. `seed` = a cache, copied only when the replica has none yet.
//!
//! **Write-back is untrusted input.** [`check_entries`] refuses absolute paths, `..`, a `.git`
//! component (in any case or spelling a case-insensitive file system folds), anything but regular
//! files and symlinks, and symlinks whose target leaves the root; [`apply`] writes on the host
//! with a no-follow walk (`openat(O_NOFOLLOW)`, component by component), so a directory the seat
//! replaced with a link is never followed, and replaces each file by rename, so no partial file
//! is ever visible.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// The stream's first bytes.
pub(crate) const MAGIC: &[u8] = b"WKS1\n";
/// Kind byte: a root marker (path = the root's replica path, body = its mode).
pub(crate) const ROOT: u8 = b'R';
/// Kind byte: the end of the stream.
pub(crate) const END: u8 = b'E';
/// The most bytes one stream may carry (a write-back larger than this is refused, not cut).
pub(crate) const MAX_STREAM: u64 = 512 << 20;
/// The most entries one stream may carry.
pub(crate) const MAX_ENTRIES: usize = 400_000;
/// The most left-out paths a write-back may report.
pub(crate) const MAX_SKIPS: usize = 100_000;
/// The most roots one stream may carry (a unit has a handful).
pub(crate) const MAX_ROOTS: usize = 4096;

/// A root's sync mode (see the module doc).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Tree,
    Git,
    Plain,
    Seed,
    /// Single files of a directory, named one by one (bound files: launch settings, a prompt).
    Files,
    /// A seat home (review r7 #1): the engine's files copied in over what the replica holds, never
    /// mirrored (the CLI's sessions of earlier units stay, so a resume finds them), never written
    /// back. Per run and posture, like the session it serves.
    Home,
}

impl Mode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Mode::Tree => "tree",
            Mode::Git => "git",
            Mode::Plain => "plain",
            Mode::Seed => "seed",
            Mode::Files => "files",
            Mode::Home => "home",
        }
    }
    fn parse(s: &[u8]) -> Option<Self> {
        match s {
            b"tree" => Some(Mode::Tree),
            b"git" => Some(Mode::Git),
            b"plain" => Some(Mode::Plain),
            b"seed" => Some(Mode::Seed),
            b"files" => Some(Mode::Files),
            b"home" => Some(Mode::Home),
            _ => None,
        }
    }
}

/// What an entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A regular file.
    File,
    /// A regular file with its execute bit.
    Exec,
    /// A symlink (the body is its target).
    Link,
    /// Anything else the pod found (a fifo, a socket, a device): always refused on write-back.
    Other,
    /// (core#1498) A path the pod LEFT OUT of a write-back, never written and never a deletion:
    /// the path (a directory or a file, never the root) and why in the body (`cache`: a
    /// build-output directory, marked by a cache-directory tag; `limit`: the file would take the
    /// stream past its limit). Only the pod sends it; [`take_skipped`] removes it before any check.
    Skipped,
}

impl Kind {
    fn byte(self) -> u8 {
        match self {
            Kind::File => b'f',
            Kind::Exec => b'x',
            Kind::Link => b'l',
            Kind::Other => b'o',
            Kind::Skipped => b's',
        }
    }
    fn parse(b: u8) -> Option<Self> {
        match b {
            b'f' => Some(Kind::File),
            b'x' => Some(Kind::Exec),
            b'l' => Some(Kind::Link),
            b'o' => Some(Kind::Other),
            b's' => Some(Kind::Skipped),
            _ => None,
        }
    }
}

/// One file of a root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) kind: Kind,
    /// Relative to its root, `/`-separated, UTF-8.
    pub(crate) path: String,
    pub(crate) data: Vec<u8>,
}

/// One root of a stream and its entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Root {
    /// The root's path in the replica: its host path without the leading `/`.
    pub(crate) replica: String,
    pub(crate) mode: Mode,
    pub(crate) entries: Vec<Entry>,
}

fn put(out: &mut dyn Write, kind: u8, path: &[u8], data: &[u8]) -> std::io::Result<()> {
    out.write_all(&[kind])?;
    out.write_all(&(path.len() as u32).to_be_bytes())?;
    out.write_all(path)?;
    out.write_all(&(data.len() as u64).to_be_bytes())?;
    out.write_all(data)
}

/// Write one root and its entries.
pub(crate) fn encode_root(out: &mut dyn Write, root: &Root) -> std::io::Result<()> {
    put(
        out,
        ROOT,
        root.replica.as_bytes(),
        root.mode.as_str().as_bytes(),
    )?;
    for e in &root.entries {
        put(out, e.kind.byte(), e.path.as_bytes(), &e.data)?;
    }
    Ok(())
}

/// A whole stream of `roots`.
pub(crate) fn encode(roots: &[Root]) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    for r in roots {
        encode_root(&mut out, r).expect("writing to a Vec");
    }
    put(&mut out, END, b"", b"").expect("writing to a Vec");
    out
}

fn read_exact_or(r: &mut dyn Read, buf: &mut [u8], what: &str) -> Result<(), String> {
    r.read_exact(buf)
        .map_err(|_| format!("the sync stream was truncated ({what})"))
}

/// Read a whole stream: every root and entry, or `Err` (truncated, oversized, malformed). A
/// stream is never applied in part.
pub(crate) fn decode(r: &mut dyn Read, limit: u64) -> Result<Vec<Root>, String> {
    let mut magic = [0u8; 5];
    read_exact_or(r, &mut magic, "magic")?;
    if magic != MAGIC {
        return Err("the sync stream does not start with its magic".into());
    }
    let mut roots: Vec<Root> = Vec::new();
    let mut total: u64 = 0;
    let mut count = 0usize;
    loop {
        let mut kind = [0u8; 1];
        read_exact_or(r, &mut kind, "kind")?;
        let mut len4 = [0u8; 4];
        read_exact_or(r, &mut len4, "path length")?;
        let plen = u32::from_be_bytes(len4) as u64;
        if plen > 64 * 1024 {
            return Err("a sync path is longer than 64 KiB".into());
        }
        let mut path = vec![0u8; plen as usize];
        read_exact_or(r, &mut path, "path")?;
        let mut len8 = [0u8; 8];
        read_exact_or(r, &mut len8, "body length")?;
        let dlen = u64::from_be_bytes(len8);
        total = total.saturating_add(dlen).saturating_add(plen + 13);
        if total > limit {
            return Err(format!("the sync stream is larger than {limit} bytes"));
        }
        let mut data = vec![0u8; dlen as usize];
        read_exact_or(r, &mut data, "body")?;
        if kind[0] == END {
            if !path.is_empty() || !data.is_empty() {
                return Err("a malformed end marker".into());
            }
            return Ok(roots);
        }
        let path = String::from_utf8(path).map_err(|_| "a sync path is not UTF-8".to_string())?;
        if kind[0] == ROOT {
            // Root records are bounded too (codex b2-sync #18): a stream of tiny roots is
            // refused as it is read, never allocated by the million.
            if roots.len() >= MAX_ROOTS {
                return Err(format!("the sync stream has more than {MAX_ROOTS} roots"));
            }
            let mode = Mode::parse(&data).ok_or("a sync root has an unknown mode")?;
            roots.push(Root {
                replica: path,
                mode,
                entries: Vec::new(),
            });
            continue;
        }
        let kind = Kind::parse(kind[0]).ok_or("a sync entry has an unknown kind")?;
        count += 1;
        if count > MAX_ENTRIES {
            return Err(format!(
                "the sync stream has more than {MAX_ENTRIES} entries"
            ));
        }
        let root = roots.last_mut().ok_or("a sync entry precedes every root")?;
        root.entries.push(Entry { kind, path, data });
    }
}

/// (core#1498) One path the pod left out of a write-back ([`Kind::Skipped`]): relative to its root,
/// and why (`cache` | `limit`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Skipped {
    pub(crate) path: String,
    pub(crate) why: String,
}

impl Skipped {
    /// (core#1518 codex confirm #5) Whether `rel` may be the same host path as one this skip left
    /// out, on a folding host (`cache/x` under a skipped `CACHE`): such a path is never deleted.
    #[cfg(test)]
    pub(crate) fn may_alias(&self, rel: &str) -> bool {
        let (r, p) = (fold(rel), fold(&self.path));
        r == p
            || (self.why != "limit"
                && r.strip_prefix(p.as_str())
                    .is_some_and(|x| x.starts_with('/')))
    }

    /// Whether `rel` is left out by this skip: a cache dir covers everything under it; a file left
    /// out for the limit covers that one path only (codex r1: never a subtree it replaced).
    #[cfg(test)]
    pub(crate) fn covers(&self, rel: &str) -> bool {
        // (codex r2) EXACT spelling, never folded: the pod lists paths as they are and the copy-in
        // baseline keeps the host's spelling, so a folded alias (`s\u{200c}rc`, `SRC`) can never
        // make one directory's tag cover another's files.
        if self.why == "limit" {
            rel == self.path
        } else {
            rel == self.path
                || rel
                    .strip_prefix(self.path.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        }
    }

    /// The step warning's words for it, `root` being the host root it was left out of.
    pub(crate) fn describe(&self, root: &Path) -> String {
        let at = format!("{} in {}", self.path, root.display());
        match self.why.as_str() {
            "cache" => format!(
                "the write-back left out {at}: build output (a directory holding a cache-directory \
                 tag, as cargo's target dirs do); it stays in the seat"
            ),
            "limit" => format!(
                "the write-back left out {at}: an untracked file with no room left in the \
                 write-back's {MAX_STREAM}-byte stream limit (tracked changes and evidence come \
                 back first); it stays in the seat"
            ),
            other => format!("the write-back left out {at} ({other})"),
        }
    }
}

/// (core#1517) Build once per root: exact limit paths and cache ancestor prefixes, with folded
/// sets for deletion protection on a host that aliases names. Matching never scans the skips.
pub(crate) struct SkipSet {
    limits: HashSet<String>,
    caches: HashSet<String>,
    folded_limits: HashSet<String>,
    folded_caches: HashSet<String>,
}

impl SkipSet {
    pub(crate) fn new(skips: &[Skipped]) -> Self {
        let mut set = Self {
            limits: HashSet::new(),
            caches: HashSet::new(),
            folded_limits: HashSet::new(),
            folded_caches: HashSet::new(),
        };
        for skip in skips {
            let (exact, folded) = if skip.why == "limit" {
                (&mut set.limits, &mut set.folded_limits)
            } else {
                (&mut set.caches, &mut set.folded_caches)
            };
            exact.insert(skip.path.clone());
            folded.insert(fold(&skip.path));
        }
        set
    }

    fn matches(limits: &HashSet<String>, caches: &HashSet<String>, rel: &str) -> bool {
        if limits.contains(rel) {
            return true;
        }
        let mut prefix = rel;
        loop {
            if caches.contains(prefix) {
                return true;
            }
            match prefix.rsplit_once('/') {
                Some((parent, _)) => prefix = parent,
                None => return false,
            }
        }
    }

    pub(crate) fn covers(&self, rel: &str) -> bool {
        Self::matches(&self.limits, &self.caches, rel)
    }

    pub(crate) fn may_alias(&self, rel: &str) -> bool {
        Self::matches(&self.folded_limits, &self.folded_caches, &fold(rel))
    }
}

/// (core#1498) Remove the [`Kind::Skipped`] entries from a written-back root and return them, each
/// path checked as a plain relative, non-git path with a known reason: nothing the pod skipped is
/// ever written, and none of it reads as a deletion.
pub(crate) fn take_skipped(root: &mut Root) -> Result<Vec<Skipped>, String> {
    let count = root
        .entries
        .iter()
        .filter(|e| e.kind == Kind::Skipped)
        .count();
    if count > MAX_SKIPS {
        return Err(format!(
            "the pod reported {count} left-out paths, more than the write-back's limit of \
             {MAX_SKIPS}; nothing was written back"
        ));
    }
    let mut out = Vec::new();
    let mut kept = Vec::with_capacity(root.entries.len());
    for e in std::mem::take(&mut root.entries) {
        if e.kind != Kind::Skipped {
            kept.push(e);
            continue;
        }
        // Never the whole root, never a git path, and only the two reasons the pod sends.
        components(&e.path)?;
        if e.path.split('/').any(is_git_name) {
            return Err(format!("`{}` is a git path, never a skip", e.path));
        }
        let why = String::from_utf8_lossy(&e.data).into_owned();
        if why != "cache" && why != "limit" {
            return Err(format!("`{}` is skipped for an unknown reason", e.path));
        }
        out.push(Skipped { path: e.path, why });
    }
    root.entries = kept;
    Ok(out)
}

/// (core#1518 codex-check) The host's own check of what the pod left out, against what the host
/// knows and no seat can change: a `limit` skip only in a written-back git tree (a `tree` root
/// with a repository), and no skip of either kind covering a file the host's repository tracks,
/// compared folded (a zero-width or re-cased alias of a tracked dir is caught). Either refuses the
/// whole write-back naming the path: tracked work and the QE evidence (a plain root) are never
/// left behind under a success, whatever the seat did to its own index or names.
/// (core#1535) A root with no repository on the host honors no skip (the seat's tag is the only
/// evidence there), and `incoming` (the tip the landing installs in the unit's tree) counts as
/// tracked too: the installed index never names a file the write-back left out.
pub(crate) fn refuse_unsafe_skips(
    host: &Path,
    mode: Mode,
    left: &[Skipped],
    incoming: Option<&str>,
) -> Result<(), String> {
    if left.is_empty() {
        return Ok(());
    }
    let mut tracked = host_tracked(host)?;
    // (core#1535 item 2) The index the landing installs protects files too.
    if let Some(new) = incoming {
        let out = git(host)
            .args(["ls-tree", "-r", "-z", "--name-only", new])
            .output()
            .map_err(|e| format!("git ls-tree in {}: {e}", host.display()))?;
        if !out.status.success() {
            return Err(format!(
                "git ls-tree in {} failed: {}",
                host.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let paths = tracked.get_or_insert_with(Vec::new);
        paths.extend(
            out.stdout
                .split(|b| *b == 0)
                .filter(|x| !x.is_empty())
                .map(|x| String::from_utf8_lossy(x).into_owned()),
        );
        paths.sort();
        paths.dedup();
    }
    // (core#1535 item 1) A seat's tag proves nothing without a host repository.
    if tracked.is_none() {
        let s = &left[0];
        return Err(format!(
            "`{}` was left out ({}), but this {} root has no repository on the host, so nothing \
             proves it is build output; nothing was written back",
            s.path,
            s.why,
            mode.as_str()
        ));
    }
    if let Some(s) = left
        .iter()
        .find(|s| s.why == "limit" && (mode != Mode::Tree || tracked.is_none()))
    {
        return Err(format!(
            "`{}` was left out for the stream limit, but only an untracked file of a git tree \
             may be (this is a {} root); nothing was written back",
            s.path,
            mode.as_str()
        ));
    }
    // (core#1518 codex-check b, confirm 3) One rule: a skip covers no `.git` entry at any depth
    // and no file ANY repository on the host tracks. Every host dir on the skip's path is found
    // by folded name from the root (an exact dir never hides a folded sibling); the repository of
    // the root and every repository rooted on that path (an enclosing one, a nested one, a folded
    // alias of one) is asked for its tracked files under the skip; every dir the skip names is
    // walked for a `.git` entry. Each dir is listed once and each repository asked once.
    let mut asked: std::collections::HashMap<PathBuf, Option<Vec<String>>> =
        std::collections::HashMap::new();
    asked.insert(host.to_path_buf(), tracked);
    let mut listed: std::collections::HashMap<PathBuf, Vec<(String, PathBuf)>> =
        std::collections::HashMap::new();
    for s in left {
        let parts: Vec<&str> = s.path.split('/').collect();
        let mut level: Vec<PathBuf> = vec![host.to_path_buf()];
        for i in 0..=parts.len() {
            let suffix = fold(&parts[i..].join("/"));
            for d in &level {
                let repo_root =
                    d.as_path() == host || std::fs::symlink_metadata(d.join(".git")).is_ok();
                if !repo_root {
                    continue;
                }
                if !asked.contains_key(d) {
                    let t = host_tracked(d)?;
                    asked.insert(d.clone(), t);
                }
                let Some(tracked) = asked.get(d).and_then(|t| t.as_ref()) else {
                    continue;
                };
                if let Some(t) = tracked.iter().find(|t| {
                    let ft = fold(t);
                    suffix.is_empty()
                        || ft == suffix
                        || ft
                            .strip_prefix(suffix.as_str())
                            .is_some_and(|r| r.starts_with('/'))
                }) {
                    let at = d.join(t);
                    return Err(format!(
                        "`{}` was left out ({}), but it holds `{}`, which a repository on the host \
                         tracks; nothing was written back",
                        s.path,
                        s.why,
                        at.strip_prefix(host).unwrap_or(&at).display()
                    ));
                }
            }
            if i == parts.len() {
                break;
            }
            let want = fold(parts[i]);
            let mut next = Vec::new();
            for d in &level {
                if !listed.contains_key(d) {
                    let mut kids = Vec::new();
                    if let Ok(rd) = std::fs::read_dir(d) {
                        for e in rd.flatten() {
                            if e.file_type().is_ok_and(|t| t.is_dir()) {
                                kids.push((fold(&e.file_name().to_string_lossy()), e.path()));
                            }
                        }
                    }
                    listed.insert(d.clone(), kids);
                }
                next.extend(
                    listed[d]
                        .iter()
                        .filter(|(n, _)| *n == want)
                        .map(|(_, p)| p.clone()),
                );
            }
            level = next;
        }
        for d in &level {
            if let Some(g) = git_entry_below(d)? {
                return Err(format!(
                    "`{}` was left out ({}), but it holds `{}`, a repository's git entry; \
                     nothing was written back",
                    s.path,
                    s.why,
                    g.strip_prefix(host).unwrap_or(&g).display()
                ));
            }
        }
    }
    Ok(())
}

/// (core#1518 codex-check b) The first `.git` entry (any spelling a folding host reads as one) at
/// any depth below `dir` on the host, links never followed; `Err` when it cannot be checked (an
/// unreadable dir, or more than 200,000 entries): a skip is refused when in doubt.
fn git_entry_below(dir: &Path) -> Result<Option<PathBuf>, String> {
    let mut left = 200_000usize;
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        let rd = std::fs::read_dir(&d)
            .map_err(|e| format!("{} could not be checked for a repository: {e}", d.display()))?;
        for e in rd {
            let e = e.map_err(|e| format!("{} could not be checked: {e}", d.display()))?;
            left = left.checked_sub(1).ok_or_else(|| {
                format!(
                    "{} holds too many entries to check for a repository",
                    dir.display()
                )
            })?;
            if is_git_name(&e.file_name().to_string_lossy()) {
                return Ok(Some(e.path()));
            }
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                todo.push(e.path());
            }
        }
    }
    Ok(None)
}

/// The files the host's repository tracks under `root` (relative to it), or `None` when `root`
/// is in no git work tree; `Err` when git cannot list a repository that is there.
pub(crate) fn host_tracked(root: &Path) -> Result<Option<Vec<String>>, String> {
    let inside = git(root)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .map_err(|e| format!("git rev-parse in {}: {e}", root.display()))?;
    if !inside.status.success() || String::from_utf8_lossy(&inside.stdout).trim() != "true" {
        return Ok(None);
    }
    let out = git(root)
        .args(["ls-files", "-z", "-c"])
        .output()
        .map_err(|e| format!("git ls-files in {}: {e}", root.display()))?;
    if !out.status.success() {
        return Err(format!(
            "git ls-files in {} failed: {}",
            root.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(Some(
        out.stdout
            .split(|b| *b == 0)
            .filter(|x| !x.is_empty())
            .map(|x| String::from_utf8_lossy(x).into_owned())
            .collect(),
    ))
}

/// Characters a case-insensitive, normalizing file system ignores in a name (HFS+), so `.g\u{200c}it`
/// would land as `.git` (the class of CVE-2014-9390).
fn ignorable(c: char) -> bool {
    matches!(c as u32, 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F | 0xFEFF)
}

/// Whether a path component names a git dir on any host file system.
pub(crate) fn is_git_name(c: &str) -> bool {
    let folded: String = c.chars().filter(|c| !ignorable(*c)).collect::<String>();
    let folded = fold(&folded);
    let folded = folded.trim_end_matches(['.', ' ']);
    folded == ".git" || folded == "git~1"
}

/// A relative path's components, or `Err` when it is absolute, empty or walks up.
pub(crate) fn components(rel: &str) -> Result<Vec<&str>, String> {
    if rel.is_empty() || rel.starts_with('/') || rel.contains('\0') || rel.contains('\\') {
        return Err(format!("`{rel}` is not a relative path"));
    }
    let parts: Vec<&str> = rel.split('/').collect();
    if parts
        .iter()
        .any(|c| c.is_empty() || *c == "." || *c == "..")
    {
        return Err(format!("`{rel}` is not a plain relative path"));
    }
    Ok(parts)
}

/// Whether `target` (a symlink's text at `rel`) stays inside the root, read lexically.
pub(crate) fn link_stays_inside(rel: &str, target: &[u8]) -> bool {
    let Ok(t) = std::str::from_utf8(target) else {
        return false;
    };
    if t.is_empty() || t.starts_with('/') || t.contains('\0') {
        return false;
    }
    let mut depth: Vec<&str> = rel.split('/').collect();
    depth.pop();
    for c in t.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                if depth.pop().is_none() {
                    return false;
                }
            }
            c => depth.push(c),
        }
    }
    true
}

/// A path as a case-insensitive, normalizing host file system compares it (review r1: a mask
/// for `.env` must also cover `.ENV`): decomposed (NFD, so `\u{e9}` and `e\u{301}` agree, review
/// r3), ignorable characters dropped, and case-folded through upper then lower case (so `\u{17f}`,
/// the long s, folds to `s` as APFS folds it, review r3). Coarser than any one file system's rule
/// on purpose: two names it folds together are refused or masked, never both written.
pub(crate) fn fold(p: &str) -> String {
    use unicode_normalization::UnicodeNormalization as _;
    p.nfd()
        .filter(|c| !ignorable(*c))
        .collect::<String>()
        .to_uppercase()
        .to_lowercase()
}

/// Whether `rel` (under a root) is `prefix` or lies under it, compared folded ([`fold`]).
pub(crate) fn under(rel: &str, prefix: &str) -> bool {
    let (rel, prefix) = (fold(rel), fold(prefix));
    rel == prefix || rel.starts_with(&format!("{prefix}/"))
}

/// Every link among `entries` resolves inside the root, following the other links of the set
/// on the way (review r1: `a -> .` and `b -> a/../out` are each lexically inside, together not).
pub(crate) fn links_stay_inside(entries: &[Entry]) -> Result<(), String> {
    links_stay_inside_on(None, entries)
}

/// [`links_stay_inside`], also following the links already on the host under `root` that the
/// write-back keeps (review r2: an ignored host link `a -> .` the seat never saw).
pub(crate) fn links_stay_inside_on(root: Option<&Path>, entries: &[Entry]) -> Result<(), String> {
    links_stay_inside_final(root, entries, &[], &[])
}

/// Host links that survive a write-back, including ignored paths absent from its stream.
/// Walk directory entries without following links, and leave separately owned roots alone.
pub(crate) fn surviving_host_links(
    root: &Path,
    writes: &[Entry],
    deletes: &[String],
    fence: &[String],
) -> Result<Vec<Entry>, String> {
    let mut links = Vec::new();
    let mut skip = fence.to_vec();
    skip.push(".git".into());
    for rel in host_plain_listing(root, &skip)? {
        if rel.split('/').any(is_git_name) {
            continue;
        }
        let path = root.join(&rel);
        let kind = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if !kind.file_type().is_symlink()
            || deletes
                .iter()
                .any(|d| rel == *d || rel.starts_with(&format!("{d}/")))
            || writes.iter().any(|w| {
                rel == w.path
                    || rel.starts_with(&format!("{}/", w.path))
                    || w.path.starts_with(&format!("{rel}/"))
            })
        {
            continue;
        }
        let target = std::fs::read_link(path).map_err(|e| e.to_string())?;
        links.push(Entry {
            kind: Kind::Link,
            path: rel,
            data: target
                .to_str()
                .ok_or("a host link is not Unicode")?
                .as_bytes()
                .to_vec(),
        });
    }
    Ok(links)
}

/// [`links_stay_inside_on`] over the tree as the write-back will leave it (review r4): a host
/// link the same write-back deletes or replaces (by an entry at its path or under it) is not
/// followed, and no link may lead into `fence` (the root's nested roots and masks, written back
/// on their own terms), so links checked in two roots can never combine into an escape.
pub(crate) fn links_stay_inside_final(
    root: Option<&Path>,
    entries: &[Entry],
    deletes: &[String],
    fence: &[String],
) -> Result<(), String> {
    // Host paths the write-back replaces, by their exact spelling (codex b2-sync #3): on a
    // case-sensitive host `A` replaces nothing at `a`, so a host link at `a` is still followed.
    let gone: std::collections::HashSet<String> = deletes
        .iter()
        .cloned()
        .chain(entries.iter().map(|e| e.path.clone()))
        .collect();
    let ancestors: std::collections::HashSet<String> = entries
        .iter()
        .flat_map(|e| {
            let parts: Vec<String> = e.path.split('/').map(str::to_string).collect();
            (1..parts.len())
                .map(|i| parts[..i].join("/"))
                .collect::<Vec<_>>()
        })
        .collect();
    let links_exact: std::collections::HashSet<String> = entries
        .iter()
        .filter(|e| e.kind == Kind::Link)
        .map(|e| e.path.clone())
        .collect();
    let links: std::collections::HashMap<String, String> = entries
        .iter()
        .filter(|e| e.kind == Kind::Link)
        .map(|e| (fold(&e.path), String::from_utf8_lossy(&e.data).into_owned()))
        .collect();
    for e in entries.iter().filter(|e| e.kind == Kind::Link) {
        let mut stack: Vec<String> = e.path.split('/').map(str::to_string).collect();
        stack.pop();
        let mut todo: std::collections::VecDeque<String> = String::from_utf8_lossy(&e.data)
            .split('/')
            .map(str::to_string)
            .collect();
        let mut steps = 0;
        while let Some(c) = todo.pop_front() {
            steps += 1;
            if steps > 4096 {
                return Err(format!("`{}`: its links do not resolve", e.path));
            }
            match c.as_str() {
                "" | "." => {}
                ".." => {
                    if stack.pop().is_none() {
                        return Err(format!("`{}` resolves outside its root", e.path));
                    }
                }
                _ => {
                    if c.starts_with('/') {
                        return Err(format!("`{}` resolves outside its root", e.path));
                    }
                    stack.push(c);
                    let here = fold(&stack.join("/"));
                    if fence.iter().any(|f| under(&here, f)) {
                        return Err(format!(
                            "`{}` leads into `{}`, a root the write-back keeps apart",
                            e.path,
                            stack.join("/")
                        ));
                    }
                    let exact = stack.join("/");
                    let host_link = || {
                        if gone.contains(&exact) || ancestors.contains(&exact) {
                            return None;
                        }
                        let p = root?.join(stack.join("/"));
                        std::fs::symlink_metadata(&p)
                            .ok()
                            .filter(|m| m.file_type().is_symlink())?;
                        std::fs::read_link(&p)
                            .ok()
                            .map(|t| t.to_string_lossy().into_owned())
                    };
                    let seat_link = links.get(&here).cloned();
                    let host = host_link();
                    // A seat link and a distinct host link under two spellings of one folded
                    // name: which one the host resolves is its own rule, so neither is trusted.
                    if seat_link.is_some() && host.is_some() && !links_exact.contains(&exact) {
                        return Err(format!(
                            "`{}` passes `{exact}`, which names both a host link and a link of \
                             the write-back under another spelling",
                            e.path
                        ));
                    }
                    let found = seat_link.or(host);
                    if let Some(t) = found.as_ref() {
                        if t.starts_with('/') {
                            return Err(format!("`{}` resolves outside its root", e.path));
                        }
                        stack.pop();
                        for (i, part) in t.split('/').enumerate() {
                            todo.insert(i, part.to_string());
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// A content digest of one entry (its kind and its bytes), for the copy-in baseline.
pub(crate) fn digest(e: &Entry) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update([e.kind.byte()]);
    h.update(&e.data);
    h.finalize().into()
}

/// The write-back's checks on one root's entries (untrusted: they came from a seat's replica).
/// `skip` = relative paths the seat could never write on the host (masks, nested roots): their
/// entries are dropped, never applied. `Err` names the first refused entry.
#[cfg(test)]
pub(crate) fn check_entries(root: &Root, skip: &[String]) -> Result<Vec<Entry>, String> {
    check_entries_against(root, skip, &std::collections::HashMap::new())
}

/// [`check_entries`] against the copy-in `baseline` (path -> digest; review r6 #3): an entry the
/// seat left exactly as the host gave it is the host's own content, so the fold, link and
/// file-or-directory checks judge only what the seat added or changed (a case-sensitive host's
/// `a.c`/`A.c` pair, or a tracked absolute link, is written back unchanged, never refused). The
/// name checks apply to every entry; how changed links resolve against the host is checked again
/// at preflight.
pub(crate) fn check_entries_against(
    root: &Root,
    skip: &[String],
    baseline: &std::collections::HashMap<String, [u8; 32]>,
) -> Result<Vec<Entry>, String> {
    let unchanged = |e: &Entry| baseline.get(&e.path) == Some(&digest(e));
    let mut out = Vec::with_capacity(root.entries.len());
    let mut seen: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
    for e in &root.entries {
        let parts = components(&e.path)?;
        if parts.iter().any(|c| is_git_name(c)) {
            return Err(format!("`{}` is inside a git dir", e.path));
        }
        let same = unchanged(e);
        if let Some(other_same) = seen.insert(fold(&e.path), same) {
            if !(same && other_same) {
                return Err(format!(
                    "`{}` appears twice (or twice in a spelling the host folds together)",
                    e.path
                ));
            }
        }
        match e.kind {
            Kind::Other => return Err(format!("`{}` is not a regular file or a symlink", e.path)),
            Kind::Link if !same && !link_stays_inside(&e.path, &e.data) => {
                return Err(format!("`{}` is a symlink that leaves its root", e.path))
            }
            _ => {}
        }
        if skip.iter().any(|s| under(&e.path, s)) {
            continue;
        }
        out.push(e.clone());
    }
    let changed: Vec<Entry> = out.iter().filter(|e| !unchanged(e)).cloned().collect();
    links_stay_inside(&changed)?;
    // A path cannot be both a file and the parent of another entry: every ancestor of every
    // entry is checked against the whole set (review r4: `A`, `A-`, `a/b` are not adjacent), when
    // either of the two is the seat's.
    let paths: std::collections::HashSet<String> = out.iter().map(|e| fold(&e.path)).collect();
    let changed_paths: std::collections::HashSet<String> =
        changed.iter().map(|e| fold(&e.path)).collect();
    for p in &paths {
        let parts: Vec<&str> = p.split('/').collect();
        for i in 1..parts.len() {
            let anc = parts[..i].join("/");
            if paths.contains(&anc) && (changed_paths.contains(p) || changed_paths.contains(&anc)) {
                return Err(format!("`{anc}` is a file and a directory"));
            }
        }
    }
    Ok(out)
}

/// (core#2121) [`fold`] repeated until it no longer changes the path: one pass leaves some
/// aliases apart (`\u{1e9e}`, the capital sharp s, folds to `\u{df}`, which folds to `ss`), and
/// a link is taken out of the write-back only when no host spelling of it is the host's.
fn caseless(p: &str) -> String {
    let mut f = fold(p);
    for _ in 0..4 {
        let g = fold(&f);
        if g == f {
            break;
        }
        f = g;
    }
    f
}

/// (core#2121) The hash of a folded path and the hashes of each directory above it, in one pass:
/// each component and a byte no UTF-8 text holds go into one running hasher, read after each.
fn prefix_hashes(f: &str) -> (u64, Vec<u64>) {
    use std::hash::Hasher as _;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut above: Vec<u64> = Vec::new();
    let mut parts = f.split('/').peekable();
    while let Some(c) = parts.next() {
        h.write(c.as_bytes());
        h.write_u8(0xff);
        if parts.peek().is_some() {
            above.push(h.finish());
        }
    }
    (h.finish(), above)
}

/// (core#2121) The links [`take_added_escaping_links`] left out of a tree's write-back must not be
/// paths the unit's commits track (`incoming`, the tip the landing installs): the host would get
/// an index naming a file it never gets. Either refuses the whole write-back naming the path.
pub(crate) fn refuse_tracked_left_out_links(
    host: &Path,
    links: &[String],
    incoming: &str,
) -> Result<(), String> {
    if links.is_empty() {
        return Ok(());
    }
    let out = git(host)
        .args(["ls-tree", "-r", "-z", "--name-only", incoming])
        .output()
        .map_err(|e| format!("git ls-tree in {}: {e}", host.display()))?;
    if !out.status.success() {
        return Err(format!(
            "git ls-tree in {} failed: {}",
            host.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let tracked: HashSet<String> = out
        .stdout
        .split(|b| *b == 0)
        .filter(|x| !x.is_empty())
        .map(|x| caseless(&String::from_utf8_lossy(x)))
        .collect();
    match links.iter().find(|p| tracked.contains(&caseless(p))) {
        Some(p) => Err(format!(
            "`{p}` is a symlink the seat added that leaves its root, and the unit's commits track \
             it; nothing was written back"
        )),
        None => Ok(()),
    }
}

/// (core#2121) Takes out of `root` the links the seat ADDED that leave it (pytest's absolute
/// `pytest-current`, a tool's link to a home cache) and returns their paths: never written, and
/// nothing the host gave the seat is at, under or above them. Only a link with a plain path
/// ([`components`], no git name), outside `skip` (no mask or nested root at, under or above it),
/// that is not in `baseline` (any spelling, [`caseless`]), and that no other entry or baseline path lies at,
/// under or above, is taken. Everything else stays for [`check_entries_against`], so a baseline
/// link changed to escape still refuses the root.
pub(crate) fn take_added_escaping_links(
    root: &mut Root,
    skip: &[String],
    baseline: &std::collections::HashMap<String, [u8; 32]>,
) -> Vec<String> {
    let escaping = |e: &Entry| {
        e.kind == Kind::Link
            && !baseline.contains_key(&e.path)
            && !link_stays_inside(&e.path, &e.data)
            && components(&e.path).is_ok_and(|c| !c.iter().any(|c| is_git_name(c)))
            && !skip.iter().any(|s| under(&e.path, s) || under(s, &e.path))
    };
    if !root.entries.iter().any(escaping) {
        return Vec::new();
    }
    // Every path of the stream and the baseline, folded, by how many times it appears, and every
    // directory above one of them, each kept as a hash of its components made in one pass over
    // the path: time and memory linear in the input, however deep a forged path is. Two paths
    // with one hash only keep a link in, for the checks to refuse.
    let mut count: std::collections::HashMap<u64, usize> = std::collections::HashMap::new();
    let mut parents: HashSet<u64> = HashSet::new();
    for p in root.entries.iter().map(|e| &e.path).chain(baseline.keys()) {
        let (own, above) = prefix_hashes(&caseless(p));
        parents.extend(above);
        *count.entry(own).or_default() += 1;
    }
    let alone = |p: &str| {
        let (own, above) = prefix_hashes(&caseless(p));
        count.get(&own) == Some(&1)
            && !parents.contains(&own)
            && above.iter().all(|a| !count.contains_key(a))
    };
    let mut left = Vec::new();
    root.entries.retain(|e| {
        if escaping(e) && alone(&e.path) {
            left.push(e.path.clone());
            false
        } else {
            true
        }
    });
    left
}

/// The host files of a root that the write-back deletes: those `listed` on the host and absent
/// from the replica's `entries`, except what the seat could never see (`skip`).
#[cfg(test)]
pub(crate) fn deletions(listed: &[String], entries: &[Entry], skip: &[String]) -> Vec<String> {
    let have: std::collections::HashSet<&str> = entries.iter().map(|e| e.path.as_str()).collect();
    listed
        .iter()
        .filter(|p| !have.contains(p.as_str()))
        .filter(|p| !skip.iter().any(|s| under(p, s)))
        .filter(|p| components(p).is_ok_and(|c| !c.iter().any(|c| is_git_name(c))))
        .cloned()
        .collect()
}

/// The files of a host `root` git lists (tracked, plus untracked and not ignored), relative.
/// Run with the engine's hardened git and no fsmonitor; `Err` when git fails.
pub(crate) fn host_tree_listing(root: &Path) -> Result<Vec<String>, String> {
    // Not a repository (an engine session's scratch tree): every file but a `.git`. Decided by
    // the root itself having no `.git` (codex b2-sync #10): a repository git cannot read is
    // refused, never copied in whole with its ignored files.
    if std::fs::symlink_metadata(root.join(".git")).is_err() {
        let inside = git(root)
            .args(["rev-parse", "--is-inside-work-tree"])
            .output()
            .map_err(|e| format!("git rev-parse in {}: {e}", root.display()))?;
        if !inside.status.success() {
            return host_plain_listing(root, &[".git".to_string()]);
        }
    }
    git_listing(root, true)
}

/// The files of a host repository `root` git lists (tracked, plus untracked and not ignored),
/// relative; never a plain listing: `Err` when git fails or `root` is no repository (a read-only
/// repository root, fix-k8s-chat). An untracked embedded repository (git's `dir/` record) is a
/// directory, so it is left out, as [`read_host_entry`] leaves a directory out.
pub(crate) fn host_repo_listing(root: &Path) -> Result<Vec<String>, String> {
    if std::fs::symlink_metadata(root.join(".git")).is_err() {
        return Err(format!("{} is no longer a repository", root.display()));
    }
    git_listing(root, false)
}

/// What git lists in `root` (tracked, plus untracked and not ignored); `Err` when git fails. A
/// tree keeps git's `dir/` records (an embedded repository refuses its copy-in, as it did).
fn git_listing(root: &Path, dirs: bool) -> Result<Vec<String>, String> {
    let out = git(root)
        .args(["ls-files", "-z", "-c", "-o", "--exclude-standard"])
        .output()
        .map_err(|e| format!("git ls-files: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git ls-files in {} failed: {}",
            root.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    // A name the stream cannot carry refuses the copy-in (review r5): left out, the seat's
    // `git add -A` would record its deletion.
    let mut v: Vec<String> = Vec::new();
    for raw in out
        .stdout
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty() && (dirs || !s.ends_with(b"/")))
    {
        match String::from_utf8(raw.to_vec()) {
            Ok(p) => v.push(p),
            Err(_) => {
                return Err(format!(
                    "`{}` is not a UTF-8 path; the copy-in carries UTF-8 names only",
                    String::from_utf8_lossy(raw)
                ))
            }
        }
    }
    v.sort();
    v.dedup();
    Ok(v)
}

/// The engine's git for a host worktree: no system or global configuration, no fsmonitor, no
/// prompts (the worktree's own repository configuration is the engine's clone's).
pub(crate) fn git(dir: &Path) -> std::process::Command {
    use wicked_apps_core::HardenedCommand;
    let mut c = std::process::Command::new("git");
    c.hardened()
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT")
        .stdin(std::process::Stdio::null());
    c
}

/// What reading `rel` under `root` would add to a stream (its size, never following a link), for
/// a caller's running budget. `0` = gone or not a file or link.
pub(crate) fn entry_size(root: &Path, rel: &str) -> u64 {
    std::fs::symlink_metadata(root.join(rel))
        .map(|m| {
            if m.file_type().is_file() {
                m.len()
            } else {
                256
            }
        })
        .unwrap_or(0)
}

/// Read one host file or link for the copy-in, never following a link (codex b2-sync #5/#9):
/// `Ok(None)` = gone, a directory, or under an ancestor that is not a real directory (not a
/// file of this root); `Err` = there but unreadable, not a regular file or link, a link whose
/// target is not UTF-8, or larger than a whole stream. A caller never reads `Err` as absent.
pub(crate) fn read_host_entry(root: &Path, rel: &str) -> Result<Option<Entry>, String> {
    let p = root.join(rel);
    let shown = || p.display().to_string();
    let md = match std::fs::symlink_metadata(&p) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("`{}` could not be read: {e}", shown())),
    };
    // Every ancestor must be a real directory: a link on the way would read another file.
    let parts = components(rel)?;
    let mut cur = root.to_path_buf();
    for c in &parts[..parts.len() - 1] {
        cur.push(c);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_dir() => {}
            _ => return Ok(None),
        }
    }
    let ft = md.file_type();
    if ft.is_dir() {
        return Ok(None);
    }
    if ft.is_symlink() {
        let t = std::fs::read_link(&p).map_err(|e| format!("`{}`: {e}", shown()))?;
        let t = t
            .to_str()
            .ok_or_else(|| format!("`{}` is a link whose target is not UTF-8", shown()))?;
        return Ok(Some(Entry {
            kind: Kind::Link,
            path: rel.to_string(),
            data: t.as_bytes().to_vec(),
        }));
    }
    if !ft.is_file() {
        return Err(format!("`{}` is not a regular file or a link", shown()));
    }
    // Opened without following a link and without blocking (a fifo swapped in), and judged by
    // the opened file's own type and size; never more than one stream's worth is read.
    let f = open_nofollow(&p).map_err(|e| format!("`{}` could not be read: {e}", shown()))?;
    let fmd = f
        .metadata()
        .map_err(|e| format!("`{}` could not be read: {e}", shown()))?;
    if !fmd.file_type().is_file() {
        return Err(format!("`{}` is not a regular file", shown()));
    }
    if fmd.len() > MAX_STREAM {
        return Err(format!(
            "`{}` is larger than the stream's {MAX_STREAM} bytes",
            shown()
        ));
    }
    let mut data = Vec::new();
    {
        use std::io::Read as _;
        f.take(MAX_STREAM + 1)
            .read_to_end(&mut data)
            .map_err(|e| format!("`{}` could not be read: {e}", shown()))?;
    }
    if data.len() as u64 > MAX_STREAM {
        return Err(format!(
            "`{}` is larger than the stream's {MAX_STREAM} bytes",
            shown()
        ));
    }
    #[cfg(unix)]
    let exec = {
        use std::os::unix::fs::PermissionsExt;
        fmd.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let exec = false;
    Ok(Some(Entry {
        kind: if exec { Kind::Exec } else { Kind::File },
        path: rel.to_string(),
        data,
    }))
}

/// Open a file for reading without following a final link and without blocking.
fn open_nofollow(p: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    o.open(p)
}

/// Every file and link under a host `root` (no link followed), relative, except under `skip`.
/// `Err` when a directory or entry cannot be read or a name is not UTF-8 (codex b2-sync #11): a
/// listing is whole or refused, never silently short. A missing `root` lists nothing.
pub(crate) fn host_plain_listing(root: &Path, skip: &[String]) -> Result<Vec<String>, String> {
    fn walk(base: &Path, dir: &Path, skip: &[String], out: &mut Vec<String>) -> Result<(), String> {
        let rd = match std::fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(e) if dir == base && e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("{} could not be listed: {e}", dir.display())),
        };
        for e in rd {
            let e = e.map_err(|e| format!("{} could not be listed: {e}", dir.display()))?;
            let p = e.path();
            let rel = p
                .strip_prefix(base)
                .ok()
                .and_then(|r| r.to_str())
                .map(str::to_string)
                .ok_or_else(|| {
                    format!(
                        "`{}` is not a UTF-8 path; the stream carries UTF-8 names only",
                        p.display()
                    )
                })?;
            if skip.iter().any(|s| under(&rel, s)) {
                continue;
            }
            let ft = e
                .file_type()
                .map_err(|e| format!("`{}` could not be read: {e}", p.display()))?;
            // A socket or fifo (a CLI's own IPC) is no file the stream carries: left out.
            if ft.is_dir() {
                walk(base, &p, skip, out)?;
            } else if ft.is_file() || ft.is_symlink() {
                out.push(rel);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, root, skip, &mut out)?;
    out.sort();
    Ok(out)
}

/// Paths of `others` that lie strictly under `root`, relative to it (nested roots and masks).
pub(crate) fn nested(root: &Path, others: &[PathBuf]) -> Vec<String> {
    others
        .iter()
        .filter(|o| o.as_path() != root)
        .filter_map(|o| o.strip_prefix(root).ok())
        .filter_map(|r| r.to_str())
        .filter(|r| !r.is_empty())
        .map(str::to_string)
        .collect()
}

/// What one root's write-back did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Applied {
    pub(crate) written: usize,
    pub(crate) unchanged: usize,
    pub(crate) deleted: usize,
}

/// The paths the seat may never write, as the host's own file system resolves them (review r2:
/// on APFS `.ſsh` names `.ssh`; no case or normalization rule of ours can know that, the inode
/// can). `Err` names the first of `paths` (relative to `root`) whose path, or any ancestor of
/// it, is one of `guard`. Run for every root before any is applied (review r3), and for every
/// path an imported commit changes, which no file write may show (review r3).
#[cfg(unix)]
pub(crate) fn guard_refusal<'a>(
    root: &Path,
    guard: &[String],
    paths: impl IntoIterator<Item = &'a str>,
) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let guarded: std::collections::HashSet<(u64, u64)> = guard
        .iter()
        .filter_map(|g| std::fs::symlink_metadata(root.join(g)).ok())
        .map(|m| (m.dev(), m.ino()))
        .collect();
    if guarded.is_empty() {
        return Ok(());
    }
    let hits = |rel: &str| -> bool {
        let mut cur = root.to_path_buf();
        rel.split('/').any(|c| {
            cur.push(c);
            std::fs::symlink_metadata(&cur).is_ok_and(|m| guarded.contains(&(m.dev(), m.ino())))
        })
    };
    match paths.into_iter().find(|p| hits(p)) {
        Some(p) => Err(format!(
            "`{p}` is a path the seat may not write (it names a masked path on this host)"
        )),
        None => Ok(()),
    }
}

/// Windows hosts run no seat pods (the seat runner is Unix-only).
#[cfg(not(unix))]
pub(crate) fn guard_refusal<'a>(
    _root: &Path,
    _guard: &[String],
    _paths: impl IntoIterator<Item = &'a str>,
) -> Result<(), String> {
    Ok(())
}

/// Apply checked `entries` and `delete` to the host `root` with a no-follow walk: deletions
/// first, then each file or link replaced by rename. Never follows a link on the way.
#[cfg(unix)]
// `mode_t` is u16 on macOS and u32 on Linux: the casts are needed on one of them.
#[allow(clippy::unnecessary_cast)]
pub(crate) fn apply(
    root: &Path,
    entries: &[Entry],
    delete: &[String],
    guard: &[String],
) -> Result<Applied, String> {
    guard_refusal(
        root,
        guard,
        entries
            .iter()
            .map(|e| e.path.as_str())
            .chain(delete.iter().map(String::as_str)),
    )?;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = |s: &str| CString::new(s).map_err(|_| format!("`{s}` has a NUL"));
    let root_c = CString::new(root.as_os_str().as_bytes()).map_err(|_| "root has a NUL")?;
    // SAFETY: plain libc calls on owned, NUL-terminated strings; every fd opened is closed.
    let open_dir = |at: i32, name: &CString| unsafe {
        libc::openat(
            at,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    let root_fd = unsafe {
        libc::open(
            root_c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if root_fd < 0 {
        return Err(format!(
            "{} is not a directory the write-back can open",
            root.display()
        ));
    }
    struct Fd(i32);
    impl Drop for Fd {
        fn drop(&mut self) {
            unsafe { libc::close(self.0) };
        }
    }
    let root_fd = Fd(root_fd);
    // `Ok(None)` only when the name is not there (codex b2-sync #12): any other failure is an
    // error, never read as absent.
    let stat_at = |dir: i32, name: &CString| -> Result<Option<libc::stat>, String> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let r = unsafe { libc::fstatat(dir, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) };
        if r == 0 {
            return Ok(Some(st));
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::ENOENT) => Ok(None),
            _ => Err(format!("{name:?}: {err}")),
        }
    };
    let kind_at = |dir: i32, name: &CString| -> Result<Option<u32>, String> {
        Ok(stat_at(dir, name)?.map(|st| st.st_mode as u32 & libc::S_IFMT as u32))
    };
    // The parent directory of `rel`, walked without following links; `create` makes missing
    // directories and replaces a file or link standing where a directory belongs.
    let parent = |rel: &str, create: bool| -> Result<Option<(Fd, CString)>, String> {
        let parts = components(rel)?;
        // Close-on-exec from the start and checked (codex b2-sync #12/#19).
        let d = unsafe { libc::fcntl(root_fd.0, libc::F_DUPFD_CLOEXEC, 0) };
        if d < 0 {
            return Err(format!("`{rel}`: {}", std::io::Error::last_os_error()));
        }
        let mut fd = Fd(d);
        for comp in &parts[..parts.len() - 1] {
            let name = c(comp)?;
            let mut next = open_dir(fd.0, &name);
            if next < 0 {
                let err = std::io::Error::last_os_error();
                if !create {
                    // Gone, or not a real directory (a file or a link on the way): nothing of
                    // the root is there to delete. Any other failure is the write-back's.
                    return match err.raw_os_error() {
                        Some(libc::ENOENT) | Some(libc::ENOTDIR) | Some(libc::ELOOP) => Ok(None),
                        _ => Err(format!("`{rel}`: a directory on the way: {err}")),
                    };
                }
                match kind_at(fd.0, &name)? {
                    None => {}
                    Some(k) if k == libc::S_IFDIR as u32 => {
                        return Err(format!("`{rel}`: a directory on the way cannot be opened"))
                    }
                    Some(_) if unsafe { libc::unlinkat(fd.0, name.as_ptr(), 0) } != 0 => {
                        return Err(format!("`{rel}`: could not replace a file on the way"));
                    }
                    Some(_) => {}
                }
                if unsafe { libc::mkdirat(fd.0, name.as_ptr(), 0o755) } != 0 {
                    return Err(format!("`{rel}`: could not create a directory on the way"));
                }
                next = open_dir(fd.0, &name);
                if next < 0 {
                    return Err(format!("`{rel}`: could not open a directory on the way"));
                }
            }
            fd = Fd(next);
        }
        Ok(Some((fd, c(parts[parts.len() - 1])?)))
    };
    let mut done = Applied::default();
    for rel in delete {
        let Some((dir, name)) = parent(rel, false)? else {
            continue;
        };
        match kind_at(dir.0, &name)? {
            None => {}
            Some(k) if k == libc::S_IFDIR as u32 => {}
            Some(_) => {
                if unsafe { libc::unlinkat(dir.0, name.as_ptr(), 0) } != 0 {
                    return Err(format!("could not delete `{rel}`"));
                }
                done.deleted += 1;
            }
        }
    }
    for e in entries {
        let (dir, name) = parent(&e.path, true)?.expect("created");
        let existing_st = stat_at(dir.0, &name)?;
        let existing = existing_st.map(|st| st.st_mode as u32 & libc::S_IFMT as u32);
        // A replaced file keeps its own permission bits (codex b2-sync #7): only the execute
        // bits follow the entry, so a private `0600` file never comes back world-readable.
        let kept_mode: Option<u32> = existing_st
            .filter(|_| existing == Some(libc::S_IFREG as u32))
            .map(|st| st.st_mode as u32 & 0o666);
        if existing == Some(libc::S_IFREG as u32)
            && e.kind != Kind::Link
            && existing_st.is_some_and(|st| st.st_size as u64 == e.data.len() as u64)
        {
            // Unchanged content and mode: left alone (no mtime churn for build tools). Read no
            // more than the entry's own length plus one (codex b2-sync #15).
            let fd = unsafe {
                libc::openat(
                    dir.0,
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
                )
            };
            if fd >= 0 {
                use std::os::unix::io::FromRawFd;
                let f = unsafe { std::fs::File::from_raw_fd(fd) };
                let mut cur = Vec::new();
                let mode = f
                    .metadata()
                    .map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()))
                    .unwrap_or(0);
                if f.take(e.data.len() as u64 + 1)
                    .read_to_end(&mut cur)
                    .is_ok()
                    && cur == e.data
                    && ((mode & 0o111 != 0) == (e.kind == Kind::Exec))
                {
                    done.unchanged += 1;
                    continue;
                }
            }
        }
        if existing == Some(libc::S_IFDIR as u32) && !remove_empty_dirs(dir.0, &name) {
            return Err(format!(
                "`{}` replaces a directory that is not empty",
                e.path
            ));
        }
        let tmp = c(&format!(".wicked-wb-{}", uuid::Uuid::new_v4().simple()))?;
        match e.kind {
            Kind::Link => {
                let target = CString::new(e.data.clone()).map_err(|_| "a link target has a NUL")?;
                if unsafe { libc::symlinkat(target.as_ptr(), dir.0, tmp.as_ptr()) } != 0 {
                    return Err(format!("could not write the link `{}`", e.path));
                }
            }
            _ => {
                let base = kept_mode.unwrap_or(0o644);
                let mode = if e.kind == Kind::Exec {
                    base | ((base & 0o444) >> 2)
                } else {
                    base
                };
                let fd = unsafe {
                    libc::openat(
                        dir.0,
                        tmp.as_ptr(),
                        libc::O_WRONLY
                            | libc::O_CREAT
                            | libc::O_EXCL
                            | libc::O_NOFOLLOW
                            | libc::O_CLOEXEC,
                        mode as libc::c_uint,
                    )
                };
                if fd < 0 {
                    return Err(format!("could not write `{}`", e.path));
                }
                use std::os::unix::io::FromRawFd;
                let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
                // A replaced file's own mode exactly, whatever the umask; a new file keeps the
                // umask's say (codex r2: never widened past it).
                let wrote = match kept_mode {
                    Some(_) => {
                        f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(mode as u32))
                    }
                    None => Ok(()),
                }
                .and_then(|()| f.write_all(&e.data))
                .and_then(|()| f.sync_data());
                drop(f);
                if wrote.is_err() {
                    unsafe { libc::unlinkat(dir.0, tmp.as_ptr(), 0) };
                    return Err(format!("could not write `{}`", e.path));
                }
            }
        }
        if unsafe { libc::renameat(dir.0, tmp.as_ptr(), dir.0, name.as_ptr()) } != 0 {
            unsafe { libc::unlinkat(dir.0, tmp.as_ptr(), 0) };
            return Err(format!("could not put `{}` in place", e.path));
        }
        done.written += 1;
    }
    Ok(done)
}

/// Remove the directory `name` of `dir` and the empty directories under it, never following a
/// link; `false` when anything but an empty directory is left in it (review r1: a deletion
/// empties a nested tree, its directories go before a file takes its place).
#[cfg(unix)]
fn remove_empty_dirs(dir: i32, name: &std::ffi::CStr) -> bool {
    // SAFETY: fd-relative libc calls on NUL-terminated names; every fd opened is closed.
    unsafe {
        if libc::unlinkat(dir, name.as_ptr(), libc::AT_REMOVEDIR) == 0 {
            return true;
        }
        let fd = libc::openat(
            dir,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        );
        if fd < 0 {
            return false;
        }
        let dup = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0);
        if dup < 0 {
            libc::close(fd);
            return false;
        }
        let d = libc::fdopendir(dup);
        if d.is_null() {
            libc::close(dup);
            libc::close(fd);
            return false;
        }
        let mut subdirs: Vec<std::ffi::CString> = Vec::new();
        loop {
            let ent = libc::readdir(d);
            if ent.is_null() {
                break;
            }
            let n = std::ffi::CStr::from_ptr((*ent).d_name.as_ptr());
            if n.to_bytes() == b"." || n.to_bytes() == b".." {
                continue;
            }
            subdirs.push(n.to_owned());
        }
        libc::closedir(d);
        let ok = subdirs.iter().all(|s| remove_empty_dirs(fd, s));
        libc::close(fd);
        ok && libc::unlinkat(dir, name.as_ptr(), libc::AT_REMOVEDIR) == 0
    }
}

#[cfg(not(unix))]
pub(crate) fn apply(
    _root: &Path,
    _entries: &[Entry],
    _delete: &[String],
    _guard: &[String],
) -> Result<Applied, String> {
    Err("the Kubernetes write-back needs a Unix host".into())
}

/// The sync pod's half of the stream (run as `python3 -I -c POD_CODEC <op> <plan-json>`): reads
/// and writes bytes only, with the same no-follow walk, and runs git only as `ls-files`, `bundle`
/// and `rev-parse` with fsmonitor and hooks off (a seat-written `.git/config` cannot make it run
/// anything). Ops:
/// - `unpack <plan>`: the stream on stdin into `/replica`, root by root; `tree` and `plain` roots
///   are mirrored (a replica file the stream does not carry is deleted; for `tree` only files git
///   lists, so ignored build output stays), `git` replaces the root whole, `seed` writes only when
///   the root does not exist yet.
/// - `pack <plan>`: the roots of the plan (JSON `[[replica, mode, [skip...]], ...]`) as a stream on
///   stdout: `tree` = what git lists, `plain` = every file and link. Stdin supplies the host
///   copy-in tracked sets as JSON `{replica: [paths]}`; absent roots have no repository.
/// - `stamps <paths>`: the keys of stamped repository roots still present in the replica.
/// - `bundle <tree> <base>`: the commits on the tree's HEAD since `base`, as a git bundle on
///   stdout (empty output = none).
pub(crate) const POD_CODEC: &str = r#"
import errno, hashlib, json, os, shutil, stat, struct, subprocess, sys, tempfile
R = os.environ.get("WICKED_SYNC_ROOT", "/replica")
# Every git call runs under Landlock (codex b2-seat #1, b2-sync #1/#2): the `.git` it reads is
# the seat's, and the sync pod mounts every scope of the namespace, so git (and anything a
# seat-written config makes it run) reads only the unit's own tree and writes only a private
# temp dir. `--best-effort` lets the launcher use the ABI the kernel has, so before the first
# git call the jail is PROVEN in force (a file it grants reads, one beside it is refused); a
# kernel without Landlock refuses the write-back, never runs it open. `-` = no jail (the
# engine's tests on a host without Landlock only).
JAIL = os.environ.get("WICKED_SYNC_JAIL", "/floor/landrun")
PROVEN = False
def die(m):
    sys.stderr.write("wicked-sync: " + m + "\n"); sys.exit(3)
def prove_jail():
    global PROVEN
    if JAIL == "-" or PROVEN: return
    d = tempfile.mkdtemp(prefix="wicked-jail-", dir="/tmp")
    try:
        ok = d + "/granted"; bad = d + "-canary"
        for f in (ok, bad):
            with open(f, "w") as fh: fh.write("x")
        probe = ("import sys\nopen(%r).read()\ntry: open(%r).read()\n"
                 "except PermissionError: sys.exit(7)\nsys.exit(0)") % (ok, bad)
        r = subprocess.run(jail(d, None, {}) + [sys.executable, "-I", "-c", probe], env={},
                           stdin=subprocess.DEVNULL, capture_output=True)
        if r.returncode != 7:
            die("Landlock is not in force in the sync pod (probe exit %s: %s); the replica is "
                "not read" % (r.returncode, r.stderr.decode(errors="replace").strip()[-300:]))
    finally:
        shutil.rmtree(d, ignore_errors=True)
        try: os.unlink(d + "-canary")
        except FileNotFoundError: pass
    PROVEN = True
def jail(root, rw, env):
    if JAIL == "-": return []
    a = [JAIL, "--best-effort", "--ignore-missing"]
    for p in ("/usr", "/bin", "/lib", "/lib64", "/sbin"): a += ["--rox", p]
    for p in ("/etc", "/proc", "/dev", root): a += ["--ro", p]
    a += ["--rw", "/dev/null"]
    if rw: a += ["--rw", rw]
    for k in sorted(env): a += ["--env", k]
    return a + ["--"]
def git(root, *args, rw=None):
    # The git dir and work tree named, never discovered (a gitfile or a parent repository could
    # name another scope's), no lazy fetch and no transport at all (a promisor remote's
    # `core.sshCommand` never runs), no hooks, no fsmonitor.
    env = {"PATH": "/usr/bin:/bin", "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null",
           "HOME": rw or "/nonexistent", "GIT_TERMINAL_PROMPT": "0", "GIT_NO_LAZY_FETCH": "1",
           "GIT_DIR": root + "/.git", "GIT_WORK_TREE": root, "GIT_CEILING_DIRECTORIES": R,
           "GIT_ALLOW_PROTOCOL": "none", "GIT_OPTIONAL_LOCKS": "0"}
    prove_jail()
    return subprocess.run(jail(root, rw, env) +
                          ["git", "-c", "core.fsmonitor=false",
                           "-c", "core.untrackedCache=false", "-c", "core.hooksPath=/dev/null",
                           "-c", "protocol.allow=never", "-c", "safe.directory=*"] + list(args),
                          env=env, stdin=subprocess.DEVNULL, capture_output=True)
def comps(rel):
    if not rel or rel.startswith("/") or "\0" in rel: die("bad path " + repr(rel))
    p = rel.split("/")
    if any(c in ("", ".", "..") for c in p): die("bad path " + repr(rel))
    return p
IGN = set(range(0x200B, 0x2010)) | set(range(0x202A, 0x202F)) | set(range(0x2060, 0x2070)) | {0xFEFF}
try:
    from unicodedata import normalize as _nfd
except ImportError:
    _nfd = lambda form, p: p
def fold(p): return "".join(c for c in _nfd("NFD", p) if ord(c) not in IGN).upper().lower()
def under(rel, pre):
    rel, pre = fold(rel), fold(pre)
    return rel == pre or rel.startswith(pre + "/")
skip = []
def opendir(fd, name): return os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=fd)
def remove_any(fd, name):
    st = os.stat(name, dir_fd=fd, follow_symlinks=False)
    if stat.S_ISDIR(st.st_mode): shutil.rmtree(name, dir_fd=fd)
    else: os.unlink(name, dir_fd=fd)
def parent(rootfd, rel, create):
    p = comps(rel); fd = os.dup(rootfd)
    for c in p[:-1]:
        try:
            n = opendir(fd, c)
        except FileNotFoundError:
            if not create: os.close(fd); return None, None
            os.mkdir(c, 0o755, dir_fd=fd); n = opendir(fd, c)
        except OSError as e:
            if e.errno not in (errno.ENOTDIR, errno.ELOOP): raise
            if not create: os.close(fd); return None, None
            remove_any(fd, c); os.mkdir(c, 0o755, dir_fd=fd); n = opendir(fd, c)
        os.close(fd); fd = n
    return fd, p[-1]
def openroot(rel, create):
    fd = os.open(R, os.O_RDONLY | os.O_DIRECTORY)
    for c in comps(rel):
        try:
            n = opendir(fd, c)
        except FileNotFoundError:
            if not create: os.close(fd); return None
            os.mkdir(c, 0o755, dir_fd=fd); n = opendir(fd, c)
        except OSError as e:
            if e.errno not in (errno.ENOTDIR, errno.ELOOP): raise
            if not create: os.close(fd); return None
            remove_any(fd, c); os.mkdir(c, 0o755, dir_fd=fd); n = opendir(fd, c)
        os.close(fd); fd = n
    return fd
def rd(f, n):
    b = f.read(n)
    if len(b) != n: die("truncated stream")
    return b
def entries(f):
    if rd(f, 5) != b"WKS1\n": die("bad magic")
    while True:
        k = rd(f, 1); pl = struct.unpack(">I", rd(f, 4))[0]; p = rd(f, pl)
        dl = struct.unpack(">Q", rd(f, 8))[0]; d = rd(f, dl)
        if k == b"E": return
        yield k, p.decode("utf-8"), d
def tree_list(root, repos=None, deps=False):
    if not os.path.isdir(root + "/.git") or os.path.islink(root + "/.git"):
        fd = os.open(root, os.O_RDONLY | os.O_DIRECTORY)
        try: return [p for p in plain_list(fd, deps) if not under(p, ".git")]
        finally: os.close(fd)
    r = git(root, "ls-files", "-z", "-c", "-o", "--exclude-standard")
    if r.returncode != 0: die("git ls-files failed: " + r.stderr.decode(errors="replace").strip())
    out = sorted(set(x.decode("utf-8", "surrogateescape") for x in r.stdout.split(b"\0") if x))
    # An untracked embedded repository is listed as `dir/` (review r6 #2): it is not a file of the
    # tree, never written back, and the mirror removes it (`repos`).
    if repos is not None: repos.extend(x[:-1] for x in out if x.endswith("/"))
    return [x for x in out if not x.endswith("/")]
def plain_list(rootfd, deps=False):
    out = []
    def walk(fd, pre):
        for name in os.listdir(fd):
            if deps and fold(name) == "node_modules": continue
            st = os.stat(name, dir_fd=fd, follow_symlinks=False)
            rel = pre + name
            if stat.S_ISDIR(st.st_mode):
                n = opendir(fd, name)
                try: walk(n, rel + "/")
                finally: os.close(n)
            else: out.append(rel)
    walk(rootfd, "")
    return sorted(out)
def head(out, k, p, n):
    global SENT, ENTRIES, SKIPS
    if k == b"s":
        SKIPS += 1
        if SKIPS > MAX_SKIPS:
            die("the pod reported %d left-out paths, more than the write-back's limit of %d; "
                "nothing was written back" % (SKIPS, MAX_SKIPS))
    p = p.encode("utf-8", "surrogateescape")
    # (core#1498, codex r1) Every record is counted against both limits the engine's decoder
    # enforces, so a pack that the engine would refuse dies here, never mid-stream.
    # Only file, link and skip records count against the decoder's entry limit (roots and the
    # end marker do not, as in decode()).
    if k not in (b"R", b"E"):
        ENTRIES += 1
        if ENTRIES > MAX_ENTRIES: die("the write-back has more entries than the stream's limit")
    if SENT + 13 + len(p) + n > MAX:
        die("the write-back is larger than the stream's limit at " + repr(p.decode("utf-8", "surrogateescape")))
    SENT += 13 + len(p)
    out.write(k + struct.pack(">I", len(p)) + p + struct.pack(">Q", n))
def put(out, k, p, d):
    global SENT
    head(out, k, p, len(d)); SENT += len(d); out.write(d)
def isgit(rel): return any(c == ".git" for c in rel.split("/"))
MAX = 536870912
# (core#1498) What file bodies and headers may take: the stream's limit less a reserve for the
# skip markers and the end marker, so a write-back that leaves files out still fits.
BUDGET = MAX - (64 << 20)
SENT = 0
MAX_ENTRIES = 400000
ENTRIES = 0
MAX_SKIPS = 100000
SKIPS = 0
# (core#1498) The cache-directory tag (bford.info/cachedir): cargo writes it into every target
# dir, whatever its name; a directory holding it is build output and never comes back.
TAG = "CACHEDIR.TAG"
TAG_SIG = b"Signature: 8a477f597d28d172789f06886806bc55"
def isgitname(n):
    f = fold(n).rstrip(". ")
    return f == ".git" or f == "git~1"
def holds_git(rootfd, rel):
    # True when `rel` holds a `.git` entry at any depth, or cannot be read through (no links).
    def boom(e): raise e
    try:
        for _, dirs, files, _ in os.fwalk(rel, dir_fd=rootfd, follow_symlinks=False, onerror=boom):
            if any(isgitname(n) for n in dirs) or any(isgitname(n) for n in files): return True
    except OSError: return True
    return False
def is_tag(rootfd, rel):
    fd, name = parent(rootfd, rel, False)
    if fd is None: return False
    try:
        h = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd)
    except OSError:
        return False
    finally: os.close(fd)
    with os.fdopen(h, "rb") as fh:
        if not stat.S_ISREG(os.fstat(fh.fileno()).st_mode): return False
        return fh.read(len(TAG_SIG)) == TAG_SIG
def inside(rel, d): return rel == d or rel.startswith(d + "/")
def caches(rootfd, rels, tracked):
    # Every directory the listed paths sit in is checked for the tag, listed or not (codex r1: an
    # ignored CACHEDIR.TAG still marks its dir). Never the root itself, and in a repository never a
    # dir that holds a tracked file (codex r1: a planted tag never hides tracked edits or deletions),
    # compared folded (core#1518 codex-check: a tagged `s<ZWNJ>rc` is `src` on a folding host, so
    # it would hide tracked `src/file.rs` and the host would delete it).
    dirs = set()
    for rel in rels:
        p = rel.split("/")
        for i in range(1, len(p)): dirs.add("/".join(p[:i]))
    held = set()
    for t in tracked or ():
        p = t.split("/")
        # The tracked path itself too (codex confirm #4): a tracked file `src` replaced by a
        # tagged dir `src/` is no cache.
        for i in range(1, len(p) + 1): held.add(fold("/".join(p[:i])))
    out = []
    for d in sorted(dirs, key=lambda x: (x.count("/"), x)):
        if any(d == o or d.startswith(o + "/") for o in out): continue
        # Never inside git metadata (codex r2): the engine refuses a git skip path.
        if isgit(d): continue
        if fold(d) in held: continue
        # (core#1518 codex-check b) Never a dir with a `.git` entry at any depth (a nested
        # repository or a submodule below it): when in doubt, it is not skipped.
        if is_tag(rootfd, d + "/" + TAG) and not holds_git(rootfd, d): out.append(d)
    return out
SEEDING = ".wicked-seeding"
def emit(out, rootfd, rel, leave=None):
    fd, name = parent(rootfd, rel, False)
    if fd is None: return
    try:
        try: st = os.stat(name, dir_fd=fd, follow_symlinks=False)
        except FileNotFoundError: return
        if stat.S_ISLNK(st.st_mode):
            put(out, b"l", rel, os.readlink(name, dir_fd=fd).encode("utf-8", "surrogateescape"))
        elif stat.S_ISREG(st.st_mode):
            # Never more than the stream may carry (review r4): a sparse multi-gigabyte file a
            # seat left is refused before it is read, and the read itself is capped.
            # Streamed in bounded chunks (codex b2-sync #14): a file near the limit is never held
            # whole in the pod's memory, and the length sent is the opened file's own.
            global SENT
            h = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd)
            with os.fdopen(h, "rb") as fh:
                fs = os.fstat(fh.fileno())
                if not stat.S_ISREG(fs.st_mode): die("not a regular file: " + rel)
                n = fs.st_size
                # (core#1498) An untracked file of a git tree the plan could not fit is left
                # out, never the whole write-back refused: the seat's other changes still come
                # back, and the step says what stayed behind. A tracked file or anything of a
                # plain root (QE evidence) is never left out (core#1518 codex-check): past the
                # limit, `head` refuses the write-back and names it.
                # `leave`: None = never left out, "out" = no room was left for it, "fit" = it had
                # room when sized (left out only if it grew past it since).
                if leave == "out" or (leave == "fit" and n + 13 + len(rel.encode("utf-8", "surrogateescape")) > BUDGET - SENT):
                    put(out, b"s", rel, b"limit"); return
                head(out, b"x" if fs.st_mode & 0o111 else b"f", rel, n)
                SENT += n
                left = n
                while left:
                    b = fh.read(min(left, 1 << 20))
                    if not b: die("a file shrank while it was read: " + rel)
                    out.write(b); left -= len(b)
        elif stat.S_ISDIR(st.st_mode): return
        else: put(out, b"o", rel, b"")
    finally: os.close(fd)
# (core#1463) Stamps belong to the replica, outside every seat-mounted root.
def stamp_name(rep): return hashlib.sha256(rep.encode()).hexdigest()
def read_stamps():
    fd = openroot(".wicked-stamps", False)
    if fd is None: return {}
    result = {}
    try:
        for name in os.listdir(fd):
            try:
                h = os.open(name, os.O_RDONLY | os.O_NOFOLLOW, dir_fd=fd)
                with os.fdopen(h) as f:
                    if not stat.S_ISREG(os.fstat(f.fileno()).st_mode): continue
                    value = f.read(65537)
                if len(value) > 65536: continue
                rep, key = value.split("\n")
                comps(rep)
                if name == stamp_name(rep) and key: result[rep] = key
            except (OSError, ValueError): continue
    finally: os.close(fd)
    return result
def stamps(paths):
    have = read_stamps(); result = {}
    for rep in paths:
        if rep not in have: continue
        fd = openroot(rep, False)
        if fd is not None:
            os.close(fd); result[rep] = have[rep]
    print(json.dumps(result))
def invalidate_stamps(rep):
    have = read_stamps()
    if not have: return
    fd = openroot(".wicked-stamps", False)
    try:
        for path in have:
            if under(path, rep) or under(rep, path):
                try: os.unlink(stamp_name(path), dir_fd=fd)
                except FileNotFoundError: pass
    finally: os.close(fd)
def write_stamp(rep, key):
    if not isinstance(key, str) or not key or "\n" in key: die("bad stamp key")
    fd = openroot(".wicked-stamps", True)
    name = stamp_name(rep); tmp = name + ".tmp"
    try:
        try: os.unlink(tmp, dir_fd=fd)
        except FileNotFoundError: pass
        h = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=fd)
        with os.fdopen(h, "w") as f: f.write(rep + "\n" + key)
        os.rename(tmp, name, src_dir_fd=fd, dst_dir_fd=fd)
    finally: os.close(fd)
def unpack(plan):
    f = sys.stdin.buffer; cur = None; rootfd = None; wrote = set(); mode = None
    def finish():
        if cur is None: return
        r, m, skip = cur
        # A masked path the replica holds (a seat planted it, or it predates the mask) goes: a
        # mask is the absence of the path (review r1).
        masks = plan[r][2]
        if masks:
            for rel in plain_list(rootfd):
                if any(under(rel, mk) for mk in masks):
                    fd, name = parent(rootfd, rel, False)
                    if fd is None: continue
                    try: os.unlink(name, dir_fd=fd)
                    except FileNotFoundError: pass
                    finally: os.close(fd)
        if m == "git" and not wrote:
            os.close(rootfd)
            pfd = openroot(os.path.dirname(r), False) if "/" in r else os.open(R, os.O_RDONLY)
            if pfd is not None:
                try: remove_any(pfd, os.path.basename(r))
                except FileNotFoundError: pass
                finally: os.close(pfd)
            return
        if m == "seed":
            os.close(rootfd)
            pfd = openroot(os.path.dirname(r), False) if "/" in r else os.open(R, os.O_RDONLY)
            try:
                b = os.path.basename(r)
                os.rename(b + SEEDING, b, src_dir_fd=pfd, dst_dir_fd=pfd)
            finally: os.close(pfd)
            if plan[r][3] is not None: write_stamp(r, plan[r][3])
            return
        if m in ("tree", "plain"):
            repos = []
            have = tree_list(R + "/" + r, repos) if m == "tree" else plain_list(rootfd)
            for rel in repos:
                if rel in wrote or any(under(rel, s) for s in skip): continue
                if any(c == ".git" for c in rel.split("/")): continue
                fd, name = parent(rootfd, rel, False)
                if fd is None: continue
                try: remove_any(fd, name)
                except FileNotFoundError: pass
                finally: os.close(fd)
            have = [h for h in have if not (m == "tree" and under(h, ".git"))]
            for rel in have:
                if rel in wrote or any(under(rel, s) for s in skip): continue
                if m == "tree" and any(c == ".git" for c in rel.split("/")): continue
                fd, name = parent(rootfd, rel, False)
                if fd is None: continue
                try:
                    st = os.stat(name, dir_fd=fd, follow_symlinks=False)
                    if not stat.S_ISDIR(st.st_mode): os.unlink(name, dir_fd=fd)
                except FileNotFoundError: pass
                finally: os.close(fd)
        os.close(rootfd)
        if plan[r][3] is not None: write_stamp(r, plan[r][3])
    plan = {p[0]: (p[1], p[2], p[3] if len(p) > 3 else [],
                   p[4] if len(p) > 4 else None) for p in plan}
    for k, p, d in entries(f):
        if k == b"R":
            finish(); cur = None; wrote = set(); m = d.decode()
            if p not in plan or plan[p][0] != m: die("root not in plan: " + p)
            if under(p, ".wicked-stamps"): die("root in the stamp store: " + p)
            skip = plan[p][1]
            invalidate_stamps(p)
            if m == "git":
                pfd = openroot(os.path.dirname(p), True) if "/" in p else os.open(R, os.O_RDONLY)
                try:
                    try: remove_any(pfd, os.path.basename(p))
                    except FileNotFoundError: pass
                finally: os.close(pfd)
            if m == "seed":
                ex = openroot(p, False)
                if ex is not None:
                    os.close(ex); cur = None; rootfd = None; mode = "skip"; continue
                # Written to a staging dir and renamed into place whole (codex b2-sync #13): a
                # cut seed leaves no partial cache a later arm would take as seeded.
                pfd = openroot(os.path.dirname(p), True) if "/" in p else os.open(R, os.O_RDONLY)
                try:
                    try: remove_any(pfd, os.path.basename(p) + SEEDING)
                    except FileNotFoundError: pass
                finally: os.close(pfd)
                rootfd = openroot(p + SEEDING, True); cur = (p, m, skip); mode = m; continue
            rootfd = openroot(p, True); cur = (p, m, skip); mode = m; continue
        if mode == "skip": continue
        if cur is None: die("entry before root")
        rel = p
        if mode in ("tree", "plain") and any(c == ".git" for c in comps(rel)): die("entry in .git: " + rel)
        if mode == "files" and rel not in skip: die("file not in plan: " + rel)
        fd, name = parent(rootfd, rel, True)
        try:
            try: remove_any(fd, name)
            except FileNotFoundError: pass
            if k == b"l":
                os.symlink(d.decode("utf-8", "surrogateescape"), name, dir_fd=fd)
            else:
                h = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW,
                            0o755 if k == b"x" else 0o644, dir_fd=fd)
                with os.fdopen(h, "wb") as fh: fh.write(d)
        finally: os.close(fd)
        wrote.add(rel)
    finish()
def planned(rootfd, rel):
    # (bytes on the stream, whether it is a regular file), or None for a path that is gone or a dir.
    fd, name = parent(rootfd, rel, False)
    if fd is None: return None
    try:
        try: st = os.stat(name, dir_fd=fd, follow_symlinks=False)
        except FileNotFoundError: return None
        if stat.S_ISDIR(st.st_mode): return None
        reg = stat.S_ISREG(st.st_mode)
        n = st.st_size if reg or stat.S_ISLNK(st.st_mode) else 0
        return 13 + len(rel.encode("utf-8", "surrogateescape")) + n, reg
    finally: os.close(fd)
def pack(plan, host_tracked):
    out = sys.stdout.buffer; out.write(b"WKS1\n")
    work = []; fits = set()
    try:
        for item in plan:
            r, m, skip = item[0], item[1], item[2]
            deps = len(item) > 4 and item[4] is True
            rootfd = openroot(r, False)
            work.append((r, m, rootfd, [], []))
            if rootfd is None: continue
            if m == "files":
                work[-1][4].extend((rel, False) for rel in skip)
                continue
            # The seat can rewrite its index; only the host's copy-in set protects work.
            # Absence means no host repository there (a `.git` the seat made counts for nothing).
            # (core#1535 item 1) Written-back plain repositories use the host snapshot too.
            tracked = host_tracked.get(r) if m in ("tree", "plain") else None
            # (core#1535 item 4) Untracking and ignoring a host file cannot hide its edit.
            if m == "tree":
                rels = sorted(set(tree_list(R + "/" + r, deps=deps)) | set(tracked or ()))
            else: rels = plain_list(rootfd, deps)
            # No root but the tree's own `.git` root carries git metadata, either way (codex
            # b2-sync #17): a plain root's repository stays on the host.
            rels = [x for x in rels if not (deps and any(fold(c) == "node_modules" for c in x.split("/")))
                    and not any(under(x, s) for s in skip)
                    and not (m in ("tree", "plain") and isgit(x))]
            # (core#1498) Build output (a tagged cache dir) never comes back: named once, so
            # the host keeps whatever it had there and the step says it was left out. Matched
            # exactly (core#1518 codex-check), as the host matches it.
            left = caches(rootfd, rels, tracked) if tracked is not None else []
            work[-1][3].extend(left)
            # Only an untracked file of a tree WITH a repository may be left out for the limit
            # (codex confirm #2): a repository-free tree's files all come back, like a plain root's.
            held = set(tracked or ())
            work[-1][4].extend((rel, m == "tree" and tracked is not None and rel not in held)
                               for rel in rels if not any(inside(rel, c) for c in left))
        # (core#1518 codex-check) What MUST come back (a tree's tracked files, everything of a
        # plain root, the planned files) is sized first, and only the room it leaves goes to the
        # untracked files of a git tree, smallest first: a large artifact never pushes a tracked
        # edit or the QE evidence out. If what must come back cannot fit, the write-back is
        # refused naming the largest of it, never a success that silently dropped it.
        must, may = [], []
        for r, m, rootfd, left, items in work:
            for rel, leavable in items:
                got = planned(rootfd, rel)
                if got is None: continue
                cost, reg = got
                (may if leavable and reg else must).append((cost, r, rel))
        # (core#1535 item 5) Root, cache and END records always need room too.
        need = 13 + sum(c for c, _, _ in must)
        for r, m, _, left, _ in work:
            need += 13 + len(r.encode("utf-8", "surrogateescape")) + len(m)
            need += sum(13 + len(c.encode("utf-8", "surrogateescape")) + len("cache")
                        for c in left)
        if need > MAX:
            big = ", ".join("%s/%s (%d bytes)" % (r, rel, c) for c, r, rel in sorted(must, reverse=True)[:5])
            die("the unit's tracked changes and evidence need %d bytes, more than the write-back's "
                "limit of %d; nothing was written back. Largest: %s" % (need, MAX, big))
        room = BUDGET - need
        for c, r, rel in sorted(may):
            if c > room: break
            fits.add((r, rel)); room -= c
        for r, m, rootfd, left, items in work:
            put(out, b"R", r, m.encode())
            if rootfd is None: continue
            for c in left: put(out, b"s", c, b"cache")
            for rel, leavable in items:
                emit(out, rootfd, rel, ("fit" if (r, rel) in fits else "out") if leavable else None)
    finally:
        for w in work:
            if w[2] is not None: os.close(w[2])
    put(out, b"E", "", b""); out.flush()
def prune_scopes(keep):
    fd = os.open(R, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        for name in os.listdir(fd):
            if (len(name) == 26 and name.startswith("s-")
                    and all(c in "0123456789abcdef" for c in name[2:]) and name not in keep):
                remove_any(fd, name)
    finally: os.close(fd)
def prepare_deps(tree):
    fd = openroot(tree, False)
    if fd is None: die("the dependency tree is missing")
    try:
        try: child = opendir(fd, "node_modules")
        except OSError as e:
            if e.errno not in (errno.ENOENT, errno.ENOTDIR, errno.ELOOP): raise
            try: remove_any(fd, "node_modules")
            except FileNotFoundError: pass
            os.mkdir("node_modules", 0o755, dir_fd=fd)
        else: os.close(child)
    finally: os.close(fd)
def bundle(tree, base):
    root = R + "/" + tree
    # A seat-written link to another replica scope's objects (review r6 #13): refused before git
    # reads the dir, so a bundle never packs objects the seat could not see.
    # The git dir itself must be a real directory with nothing linked in (review r7 #8): a gitfile
    # or a link could name a sibling scope's repository.
    g = root + "/.git"
    # A tree with no history on the host was copied in with no `.git` (codex b2-seat #6): still
    # none = no commits; a `.git` the seat made is read below, and a first commit refused.
    if base == "-" and not os.path.lexists(g): return
    if os.path.islink(g) or not os.path.isdir(g): die("the replica's git dir is not a directory")
    for rel in ("objects", "refs", "HEAD", "objects/info", "objects/pack"):
        if os.path.islink(g + "/" + rel): die("the replica's git dir names another object store")
    for rel in (".git/objects/info/alternates", ".git/objects/info/http-alternates", ".git/commondir"):
        if os.path.lexists(root + "/" + rel): die("the replica's git dir names another object store")
    head = git(root, "rev-parse", "--verify", "-q", "HEAD^{commit}")
    if base == "-":
        if head.returncode == 0: die("the seat made a first commit in a tree with no history")
        return
    if head.returncode != 0: die("the replica has no HEAD commit")
    if head.stdout.decode().strip() == base: return
    d = tempfile.mkdtemp(prefix="wicked-unit-", dir="/tmp")
    path = d + "/unit.bundle"
    try:
        b = git(root, "bundle", "create", path, "HEAD", "^" + base, rw=d)
        if b.returncode != 0: die("git bundle failed: " + b.stderr.decode(errors="replace").strip())
        with open(path, "rb") as fh: shutil.copyfileobj(fh, sys.stdout.buffer)
    finally:
        shutil.rmtree(d, ignore_errors=True)
op = sys.argv[1]
# Every ending is an exit code the engine reads (review r7 #6): 0 done, 3 refused; anything else
# (a cut stream, a kill) is a client that may have left this codec running.
try:
    if op == "unpack": unpack(json.loads(sys.argv[2]))
    elif op == "stamps": stamps(json.loads(sys.argv[2]))
    elif op == "pack": pack(json.loads(sys.argv[2]), json.load(sys.stdin))
    elif op == "deps": prepare_deps(sys.argv[2])
    elif op == "scopes": prune_scopes(json.loads(sys.argv[2]))
    elif op == "bundle": bundle(sys.argv[2], sys.argv[3])
    else: die("unknown op")
except SystemExit: raise
except BaseException as e: die("internal error: " + type(e).__name__)
"#;
