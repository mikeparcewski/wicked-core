//! WORKTREE GUARD — evaluator ≠ creator held STRUCTURALLY, for every seat (F-036).
//!
//! ## The defect this closes
//!
//! A governed `bug` run's `verify` phase (role `evaluator`, `executes_code: false`) landed on a
//! codex seat. Governance is claude-only, so the seat's tool calls were unchecked, and the
//! evaluator REWROTE the fix it was reviewing — removed the `data-testid` hooks, changed the e2e
//! locator, re-filtered a list — then reported "Implemented issue #219" and PASSED its own gate,
//! because the gate's only criterion was "the run left a change in its worktree". Structurally,
//! the evaluator self-graded its own edit. Nothing in the engine could tell.
//!
//! Prompt discipline had already failed twice (core#283/#296), and a per-CLI write posture is only
//! as good as each CLI's own lever. So this is a CONTENT check the engine owns end to end:
//!
//! 1. At dispatch of any unit whose phase declared `executes_code: false` (a def-driven,
//!    agent-executed unit of a BOUND run), the actor takes a [`WorktreeSnapshot`] — the git TREE
//!    HASH of the worktree as it stands (tracked + untracked-but-not-ignored content) plus `HEAD`
//!    — and persists it ON THE UNIT so it survives a daemon restart.
//! 2. When the unit's work is COMPLETELY over — the seat's process tree quiesced, the agent judge
//!    rendered, the repo checks run — the worker thread takes the FINAL snapshot immediately
//!    before the result is posted to the gate fold and [`compare`]s it with the baseline. Any
//!    non-exempt path that differs, or a moved `HEAD`, is a [`WorktreeMutation`] — the fold
//!    DENIES the unit (deny-dominates, source `worktree_guard`) and emits
//!    `evaluatorMutatedWorktree` naming every path. A comparison taken any earlier would miss a
//!    write that lands after the seat returns (a backgrounded process, a "passing" check script
//!    that edits a tracked file) and still fold `combined: true` over it.
//!
//! Independent of the CLI, its governance adapter, and its sandbox: the same git plumbing judges a
//! claude, codex, pi or copilot seat, on the wrapped or the ACP carrier. A seat's read-only
//! posture (where one exists — `execute_wrapped::no_code_posture`) PREVENTS most writes up front;
//! this guard is what makes the rule hold when the posture is absent, bypassed or wrong.
//!
//! The guard's question is "did the TREE change" — nothing else. Which files a unit may WRITE is a
//! different question, answered per carrier by `write_posture` from this marker TOGETHER WITH the
//! unit's role and whether the run has a tree (F-4R2-004): an `executes_code: false` CREATOR
//! (crew's interactive `draft`/`edit`/`revise`, steering `propose`, repo-learn `capture`) writes
//! its deliverable into the run's declared `extra_write_roots` — outside the tree, so this guard
//! never sees it — and is still guarded against changing the tree. Keying the write posture on
//! `applies_to` alone made every such creator a "read-only evaluator" and refused its own
//! deliverable.
//!
//! ## How the snapshot is taken without touching the worker's state
//!
//! `git write-tree` hashes an INDEX, so the content hash is computed over a TEMPORARY copy of the
//! worktree's index (`GIT_INDEX_FILE`): `git add -A` into the copy (respecting `.gitignore`, so
//! `node_modules/`, `target/`, `dist/` never count), then `write-tree`. The real index is never
//! read-modified, no ref moves, and the only side effect is a few dangling objects in the shared
//! object store (gc'd later). Copying the real index first makes `add -A` a stat-cache walk rather
//! than a full re-hash, so a snapshot is cheap even on a large tree. The diff between two
//! snapshots is `git diff-tree -r --name-status` over the two tree objects — a pure object read.
//!
//! ## What the snapshot does not see: the engine's own scratch
//!
//! The engine points every worker's `TMPDIR` at `<worktree>/tmp` (core#264, crew#427 — so a
//! bounded seat's temp files land inside its own write boundary), and the repo checks' isolated
//! `HOME`/package caches live there too. That directory is the engine's, not the work's, and the
//! snapshot excludes it BY CONSTRUCTION — through git's own exclude mechanism
//! (`core.excludesFile` for the scratch `add -A`), exactly like a `.gitignore`d build output —
//! rather than by filtering paths out of a diff. Nothing else is excluded.
//!
//! ## The snapshot trusts nothing inside the worktree
//!
//! The snapshot is taken THROUGH the git directory pinned from the REGISTERED repository at
//! dispatch ([`pinned_git_dir`]: `<repo>/.git/worktrees/<id>`, found from the repo side), never
//! through the worktree's own `.git` file, and its scratch index is seeded from `HEAD`'s tree —
//! never copied from the real index, so no `assume-unchanged` bit can tell `add -A` to skip a
//! rewritten file, and never empty, so a committed path that an ignore rule matches stays tracked
//! and its rewrite is seen. All three were reproduced escapes (adversarial review on #414): a
//! redirected `.git` file made both snapshots describe a repository the evaluator controlled, an
//! inherited `assume-unchanged` bit made a rewrite hash as its cached original, and an empty seed
//! dropped a committed-but-ignored file from both snapshots. Full re-hash, HEAD-seeded, pinned
//! directory — on purpose.
//!
//! ## No exemptions
//!
//! Every path that differs between the two snapshots denies — documentation, a report, a declared
//! deliverable, an in-tree tool database, anything (codex review on #414). An `executes_code:
//! false` phase's outputs belong OUTSIDE the tree it is judging: its verdict is its work output,
//! and a phase that must leave a file in the tree declares `executes_code: true` (the shipped
//! `domain-extraction/coverage`, which writes `coverage-report.json` at the worktree root for its
//! pinned validator, does exactly that). An in-tree `.codegraph/` that moves under a recon phase
//! is a defect to surface (core#406), not to hide.
//!
//! ## Where a read-only phase MAY write: the notes root (core#464)
//!
//! "No exemptions" is about the TREE. A read-only unit that insists on writing its analysis to
//! disk gets a sanctioned place OUTSIDE the tree instead of tripping the guard for a harmless
//! note: [`notes_root`] — `<temp>/wicked-core-notes/<run>/unit-<ord>`, set on
//! `WorkUnit::notes_root` at dispatch for a bound `WritePosture::ReadOnly` agent unit, joined into
//! that unit's write boundary (every carrier arms the same list), and named in the guard-only
//! seat's prompt (`execute_wrapped::read_only_instruction`). The snapshot never sees it because it
//! is not in the worktree — no filter, no exemption list. A claude/codex seat with a read-only
//! lever is refused every write-class call at its boundary as before and is not told about it.
//!
//! ## A denial PAUSES the run; it does not fail it (core#464)
//!
//! A denying mutation used to END the run (`unitDenied` → `sessionFailed`) unless the phase's
//! own def gate was `human_confirm_if: verdict_not_pass` — so a `reproduce` rung that wrote one
//! note lost the whole run, with the restored-tree prompt unreachable (three `bug` runs in one
//! day, F-RC2-037). Every denial the gate fold produces now opens the `escalation` gate
//! (`actor::escalate_denied_unit`): `gateEscalated.condition` names the class —
//! `evaluator_mutated_worktree` here — with the restore outcome and the discarded paths, and the
//! operator decides. Approve retries the phase against the RESTORED tree (the edit stays pinned
//! under `refs/wicked/suggestions/…`); Reject cancels and keeps the worktree (core#456). No fold
//! denial reaches `sessionFailed` without a decided gate.
//!
//! ## Honest limits
//!
//! * A phase that legitimately must change code declares `executes_code: true` — the guard reads
//!   the def, it does not guess. Prose-planned (def-less) runs carry no declaration and are not
//!   guarded.
//! * The guard DENIES; it does not revert — as first shipped. Superseded by core#431: the worker
//!   thread now pins the discarded edit under `refs/wicked/suggestions/<run>/<ord>/<attempt>` and
//!   RESTORES the creator's tree ([`restore_creator_tree`]) before the result reaches the fold,
//!   so nothing an operator may want to inspect is lost, and the retry a human approves runs
//!   against the verified tree.
//! * A process that escapes the seat's process group (a `setsid` daemon) can still write after
//!   the final snapshot. The wrapped runner kills the seat's whole group when the seat exits,
//!   and the final snapshot is taken as late as the pipeline allows; what lands after that is
//!   the next phase's baseline problem, and its gate.
//! * A human who APPROVES a mutation-denied gate accepts the tree as it stands: the re-dispatch
//!   re-baselines. A restart-driven re-dispatch never does — the persisted baseline is kept.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use wicked_apps_core::spawn::HardenedCommand;

/// The content identity of a worktree at one instant: its `HEAD` and the tree hash of everything
/// git would commit (`add -A`, so `.gitignore` applies; the engine scratch excluded). Persisted on
/// the unit at dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeSnapshot {
    /// `HEAD`'s commit id; empty on an unborn branch.
    pub head: String,
    /// The ref `HEAD` is attached to (`refs/heads/wicked/<run>`), or `None` when detached — or
    /// when the snapshot predates this field (core#431; Copilot on #433). A guarded phase that
    /// `git switch`es the worktree to another branch at the SAME commit moves nothing the commit
    /// id can see; this is what catches it, and what the restore reattaches `HEAD` to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_ref: Option<String>,
    /// The tree object id over tracked + untracked-not-ignored content.
    pub tree: String,
    /// Wall-clock millis when taken (informational).
    pub taken_at_ms: u64,
    /// The git directory the snapshot was taken THROUGH, pinned from the REGISTERED repo
    /// (`<repo>/.git` for the main checkout, `<repo>/.git/worktrees/<id>` for a linked worktree) —
    /// never discovered through the worktree's own `.git` file, which the evaluator can rewrite
    /// (adversarial review on #414). The final comparison reuses exactly this directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_dir: Option<String>,
}

/// One path the evaluator changed, with git's one-letter status (`A`dded, `M`odified, `D`eleted,
/// `T`ype-changed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedPath {
    pub status: String,
    pub path: String,
}

/// The evidence a guarded unit changed the tree it was supposed to leave alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeMutation {
    pub before: WorktreeSnapshot,
    pub after: WorktreeSnapshot,
    /// Every differing path — each one denies.
    pub changed: Vec<ChangedPath>,
    /// `HEAD` moved between the snapshots — the unit committed, amended or reset the run branch.
    pub head_moved: bool,
    /// (core#431, F-3R2-010) The engine put the creator's tree BACK after detecting this mutation
    /// — `HEAD` reset to `before.head` when it had moved, index + working tree reset to
    /// `before.tree`, every ADDED path deleted, and a fresh snapshot equal to `before.tree` to
    /// prove it. `false` when the restore was not attempted or failed (`restore_error`); the
    /// operator-facing denial then keeps the manual remedy. `#[serde(default)]`: a mutation
    /// recorded by a pre-restore engine reads as not restored.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restored: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_error: Option<String>,
    /// (F-433-008) The ref the DISCARDED tree was pinned under before the restore
    /// (`refs/wicked/suggestions/<run>/<ord>/<attempt>`, a commit whose tree is `after.tree`),
    /// so an evaluator's found fix is never gc-pruned and the #432 suggestion lane can read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion_ref: Option<String>,
}

impl WorktreeMutation {
    /// Whether this mutation denies the unit: any changed path, or a moved `HEAD`. (Always true for
    /// a mutation `compare` returns — kept as the one place the rule is spelled out.)
    pub fn denies(&self) -> bool {
        !self.changed.is_empty() || self.head_moved
    }
}

/// What the guard concluded for one guarded unit — carried from the worker thread to the gate
/// fold on `ApplyStepResult`. `None` on the wire means the guard NEVER RAN, which the fold treats
/// as fail-closed for a guarded unit (a guard whose absence looks like a pass is not a guard).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorktreeGuardOutcome {
    /// Both snapshots agree: the unit left the tree exactly as it found it.
    Clean {
        before: WorktreeSnapshot,
        after: WorktreeSnapshot,
    },
    /// The tree differs — every changed path is named, and the unit is denied.
    Mutated(WorktreeMutation),
    /// The comparison itself could not be made (git failed, no baseline was persisted at
    /// dispatch). Fail-closed: the fold denies with this reason rather than assuming clean.
    Unverifiable(String),
}

/// The engine's in-boundary scratch directory, relative to the worktree root — where every
/// worker's `TMPDIR` points (`execute_wrapped::redirect_scratch_into_boundary`). Excluded from the
/// snapshot by construction. (The repo checks' isolated `HOME`/caches used to live here too, as
/// `tmp/wicked-checks/`; they now live in the engine's check cache, outside the worktree —
/// `repo_checks::scratch_dir_for`.)
pub const ENGINE_SCRATCH_DIR: &str = "tmp";

/// (core#464) The NOTES ROOT a read-only unit may write to:
/// `<temp>/wicked-core-notes/<run>/unit-<ord>` — an engine-owned directory OUTSIDE every
/// worktree, keyed like the per-run governance dir (`gate_hook::run_dir_name`, the same injective
/// run-id encoding), so it is never inside the tree the guard snapshots, never inside the
/// customer's clone (a creator's `git add -A` cannot sweep a note into the PR), and needs no
/// state-home registry entry. The actor sets [`crate::domain::WorkUnit::notes_root`] to it at
/// dispatch for a bound `WritePosture::ReadOnly` agent unit and widens THAT unit's write boundary
/// by it; the guard-only prompt names it. Scratch, not a deliverable: the unit's OUTPUT stays the
/// record — this is where the analysis a seat insists on writing to disk goes instead of
/// `evidence/<issue>/reproduce.md` in the tree (the run-loss shape core#464 closes).
pub(crate) fn notes_root(run_id: &str, ord: u32) -> PathBuf {
    std::env::temp_dir()
        .join(NOTES_DIR)
        .join(crate::gate_hook::run_dir_name(run_id))
        .join(format!("unit-{ord}"))
}

/// The directory under the host temp dir that holds every run's notes roots ([`notes_root`]).
const NOTES_DIR: &str = "wicked-core-notes";

/// (core#1380) `text` with every host path into the notes base (`<temp>/wicked-core-notes`)
/// rewritten to the relative `wicked-core-notes/...`. A read-only unit is told its notes root as
/// an absolute host path, and a seat that writes a note there links it in its output
/// (`[Command record](<temp>/wicked-core-notes/<run>/unit-9/command-record.md)`); the run record
/// keeps the reference (`wicked-core-notes/<run>/unit-9/command-record.md`) without the host's temp
/// dir. Applied where a unit's output is persisted (`execute.rs`). Text naming no notes path comes
/// back borrowed.
///
/// A match is a whole path: it starts at the start of the text, after a space or an opening
/// delimiter (`(`, `[`, `<`, a quote, `=`, `:` ...), or after `file://` / `file:///`; then the
/// temp dir in a spelling the host has for it ([`NotesScrub`]), one or more separators, and the
/// `wicked-core-notes` component itself, ending at a separator, a space, a closing delimiter or
/// the end. `/var/tmp/wicked-core-notes/...`, `<tree>/tmp/wicked-core-notes/...` and
/// `<temp>/wicked-core-notes.md` are other paths and stay as written.
pub(crate) fn scrub_notes_paths(text: &str) -> std::borrow::Cow<'_, str> {
    static HOST: std::sync::OnceLock<NotesScrub> = std::sync::OnceLock::new();
    HOST.get_or_init(|| {
        let tmp = std::env::temp_dir();
        let mut temps = vec![tmp.to_string_lossy().into_owned()];
        if let Ok(resolved) = std::fs::canonicalize(&tmp) {
            temps.push(resolved.to_string_lossy().into_owned());
            temps.push(plain_path(resolved).to_string_lossy().into_owned());
        }
        NotesScrub::new(&temps, cfg!(windows), cfg!(target_os = "macos"))
    })
    .scrub(text)
}

/// (core#1380) The spellings of the host temp dir a notes path may start with, and how to match
/// them. Built from the temp dir as named and as resolved, plus the spellings the same directory
/// has on this kind of host: on macOS, `/var` and `/tmp` with and without `/private`; on Windows,
/// the plain, verbatim (`\\?\`) and verbatim UNC (`\\?\UNC\`) forms, with `/` and `\` matched as
/// one separator. Matched ASCII-case-insensitively where the filesystem is (macOS, Windows).
pub(crate) struct NotesScrub {
    /// Longest first, so a spelling that contains another (`/private/var/...` holds `/var/...`)
    /// is tried before it.
    temps: Vec<String>,
    windows: bool,
    fold_case: bool,
}

impl NotesScrub {
    pub(crate) fn new(temps: &[String], windows: bool, macos: bool) -> Self {
        let mut all: Vec<String> = Vec::new();
        for t in temps {
            let t = if windows {
                t.trim_end_matches(['/', '\\'])
            } else {
                t.trim_end_matches('/')
            };
            if t.is_empty() {
                continue;
            }
            let mut spellings = vec![t.to_string()];
            if macos {
                for (with, without) in [("/private/var", "/var"), ("/private/tmp", "/tmp")] {
                    let under =
                        |p: &str, root: &str| p == root || p.starts_with(&format!("{root}/"));
                    if under(t, with) {
                        spellings.push(t.replacen(with, without, 1));
                    } else if under(t, without) {
                        spellings.push(t.replacen(without, with, 1));
                    }
                }
            }
            if windows {
                let plain = if let Some(rest) = t.strip_prefix(r"\\?\UNC\") {
                    format!(r"\\{rest}")
                } else if let Some(rest) = t.strip_prefix(r"\\?\") {
                    rest.to_string()
                } else {
                    t.to_string()
                };
                let verbatim = match plain.strip_prefix(r"\\") {
                    Some(rest) => format!(r"\\?\UNC\{rest}"),
                    None => format!(r"\\?\{plain}"),
                };
                spellings.push(plain);
                spellings.push(verbatim);
            }
            all.extend(spellings);
        }
        all.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        all.dedup();
        NotesScrub {
            temps: all,
            windows,
            fold_case: windows || macos,
        }
    }

    fn sep(&self, c: u8) -> bool {
        c == b'/' || (self.windows && c == b'\\')
    }

    /// Whether `seen` spells `want`: byte for byte, but for ASCII case where the filesystem folds
    /// it and for `/` against `\` on Windows.
    fn same(&self, seen: &[u8], want: &[u8]) -> bool {
        seen.len() == want.len()
            && seen.iter().zip(want).all(|(&a, &b)| {
                a == b
                    || (self.fold_case && a.eq_ignore_ascii_case(&b))
                    || (self.sep(a) && self.sep(b))
            })
    }

    pub(crate) fn scrub<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        // A byte that continues a path name.
        let name_byte = |c: u8| c.is_ascii_alphanumeric() || b"._-~%+@".contains(&c) || c >= 0x80;
        // `*` and `>`: markdown emphasis (`**/tmp/x**`) and a shell redirect (`cmd >/tmp/x`).
        let opens = |c: u8| c.is_ascii_whitespace() || b"([<{\"'`=:,;|*>".contains(&c);
        let closes = |c: u8| c.is_ascii_whitespace() || b")]>}\"'`,;|".contains(&c);
        let b = text.as_bytes();
        // ASCII lowering keeps every byte offset, so a match in `hay` is a match in `text`.
        let lowered;
        let hay: &str = if self.fold_case {
            lowered = text.to_ascii_lowercase();
            &lowered
        } else {
            text
        };
        let mut out = String::new();
        let mut last = 0;
        let mut from = 0;
        while let Some(off) = hay[from..].find(NOTES_DIR) {
            let at = from + off;
            let end = at + NOTES_DIR.len();
            from = end;
            if b.get(end).is_some_and(|&c| !self.sep(c) && !closes(c)) {
                continue;
            }
            let mut k = at;
            while k > last && self.sep(b[k - 1]) {
                k -= 1;
            }
            if k == at {
                continue;
            }
            let found = self.temps.iter().find_map(|t| {
                let s = k.checked_sub(t.len()).filter(|&s| s >= last)?;
                self.same(&b[s..k], t.as_bytes()).then_some(s)
            });
            let Some(mut s) = found else {
                continue;
            };
            // A file URL: `file:///tmp/...` (the path brings its own `/`), `file:///C:/...`.
            let url: &[u8] = if self.sep(b[s]) {
                b"file://"
            } else {
                b"file:///"
            };
            if s >= last + url.len() && b[s - url.len()..s].eq_ignore_ascii_case(url) {
                s -= url.len();
            }
            if s > 0 && !opens(b[s - 1]) {
                continue;
            }
            // On Windows the rest of the path is part of the match, its `\` turned into `/`: name
            // bytes, and a separator only when a name follows (never a `\` that escapes a quote
            // or ends a line). Elsewhere the rest is left as written, and searched on.
            let mut t = end;
            if self.windows {
                while t < b.len()
                    && (name_byte(b[t])
                        || (self.sep(b[t]) && b.get(t + 1).is_some_and(|&c| name_byte(c))))
                {
                    t += 1;
                }
            }
            out.push_str(&text[last..s]);
            out.push_str(NOTES_DIR);
            out.push_str(&text[end..t].replace('\\', "/"));
            last = t;
            from = t;
        }
        if last == 0 {
            return std::borrow::Cow::Borrowed(text);
        }
        out.push_str(&text[last..]);
        std::borrow::Cow::Owned(out)
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Run `git <args>` in `cwd`; `Ok(stdout)` on exit 0, `Err` naming the failure otherwise.
pub(crate) fn git(cwd: &Path, args: &[&str], env: &[(&str, &Path)]) -> anyhow::Result<Vec<u8>> {
    git_until(None, cwd, args, env)
}

type GitDeadline = Option<std::time::Instant>;

fn require_git_budget(deadline: GitDeadline) -> anyhow::Result<()> {
    anyhow::ensure!(
        deadline.is_none_or(|by| by > std::time::Instant::now()),
        "scope check Git budget exceeded"
    );
    Ok(())
}

/// Drain both pipes while Git runs. Close the process group on timeout. A helper
/// retaining a pipe cannot extend the worker's overall deadline.
fn bounded_git_output(
    mut child: std::process::Child,
    by: std::time::Instant,
) -> anyhow::Result<std::process::Output> {
    use std::io::Read;
    fn drain(
        pipe: impl Read + Send + 'static,
    ) -> std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut data = Vec::new();
            const LIMIT: u64 = 32 * 1024 * 1024;
            let read = pipe.take(LIMIT + 1).read_to_end(&mut data);
            let _ = tx.send(read.and_then(|n| {
                if n as u64 > LIMIT {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "scope check output exceeds 32 MiB",
                    ))
                } else {
                    Ok(data)
                }
            }));
        });
        rx
    }
    let left = || by.saturating_duration_since(std::time::Instant::now());
    let stdout = drain(child.stdout.take().expect("git stdout is piped"));
    let stderr = drain(child.stderr.take().expect("git stderr is piped"));
    let status = crate::validator::wait_bounded(&mut child, left())?
        .ok_or_else(|| anyhow::anyhow!("scope check Git budget exceeded"))?;
    Ok(std::process::Output {
        status,
        stdout: stdout.recv_timeout(left())??,
        stderr: stderr.recv_timeout(left())??,
    })
}

fn git_until(
    deadline: GitDeadline,
    cwd: &Path,
    args: &[&str],
    env: &[(&str, &Path)],
) -> anyhow::Result<Vec<u8>> {
    // spawn-audit: hardened — git plumbing over the run's own worktree; reads no engine state.
    let mut cmd = Command::new("git");
    cmd.hardened().args(args).current_dir(cwd);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = if let Some(by) = deadline {
        require_git_budget(deadline)?;
        crate::validator::own_process_group(&mut cmd);
        cmd.env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        bounded_git_output(cmd.spawn()?, by)?
    } else {
        cmd.output()
            .map_err(|e| anyhow::anyhow!("could not spawn Git: {e}"))?
    };
    if !out.status.success() {
        anyhow::bail!(
            "`git {}` in {} failed ({}): {}",
            args.join(" "),
            cwd.display(),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}

pub(crate) fn git_string(
    cwd: &Path,
    args: &[&str],
    env: &[(&str, &Path)],
) -> anyhow::Result<String> {
    git_string_until(None, cwd, args, env)
}

fn git_string_until(
    deadline: GitDeadline,
    cwd: &Path,
    args: &[&str],
    env: &[(&str, &Path)],
) -> anyhow::Result<String> {
    Ok(
        String::from_utf8_lossy(&git_until(deadline, cwd, args, env)?)
            .trim()
            .to_string(),
    )
}

/// A scratch path for the temporary index — pid + thread + counter scoped so concurrent snapshots
/// (parallel runs, parallel tests) never share one, and never inside the worktree (it would count).
pub(crate) fn scratch_index_path() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "wicked-worktree-guard-{}-{:?}-{}.idx",
        std::process::id(),
        std::thread::current().id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ))
}

/// The git directory for `worktree`, PINNED from the registered repository `repo_root` — never
/// read through the worktree's own `.git` (adversarial review on #414: an evaluator that rewrites
/// `<worktree>/.git` to `gitdir: <worktree>/tmp/fakegit` — inside the guard's own excluded scratch,
/// so a worktree-confined OS boundary allows it — would otherwise redirect both snapshots to a
/// repository it controls, and the after-tree would equal the baseline by construction).
///
/// `<repo_root>/.git` must be a real directory; the main checkout pins to it, and a linked worktree
/// pins to the `<repo_root>/.git/worktrees/<id>` whose repo-side `gitdir` file names this worktree.
/// Anything else — a `.git` that is a file or a link, a directory that is not one of the repo's
/// worktrees — is an error, which the caller treats as fail-closed.
pub fn pinned_git_dir(worktree: &Path, repo_root: &Path) -> anyhow::Result<PathBuf> {
    let root = std::fs::canonicalize(repo_root)
        .map_err(|e| anyhow::anyhow!("registered repo {} unreadable: {e}", repo_root.display()))?;
    let wt = std::fs::canonicalize(worktree)
        .map_err(|e| anyhow::anyhow!("worktree {} unreadable: {e}", worktree.display()))?;
    let main_git = root.join(".git");
    let meta = std::fs::symlink_metadata(&main_git)
        .map_err(|e| anyhow::anyhow!("registered repo {} has no .git: {e}", root.display()))?;
    if !meta.is_dir() {
        anyhow::bail!(
            "registered repo {}'s .git is not a directory (a file or a link) — refusing to pin a \
             git dir through it",
            root.display()
        );
    }
    if wt == root {
        return Ok(plain_path(main_git));
    }
    let worktrees = main_git.join("worktrees");
    let entries = std::fs::read_dir(&worktrees).map_err(|e| {
        anyhow::anyhow!(
            "{} is not a linked worktree of {} (no worktrees dir: {e})",
            wt.display(),
            root.display()
        )
    })?;
    for entry in entries.flatten() {
        let dir = entry.path();
        // The repo-side pointer: `<repo>/.git/worktrees/<id>/gitdir` holds `<worktree>/.git`.
        let pointer = dir.join("gitdir");
        let Ok(pm) = std::fs::symlink_metadata(&pointer) else {
            continue;
        };
        if !pm.is_file() {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&pointer) else {
            continue;
        };
        let Some(parent) = Path::new(raw.trim()).parent() else {
            continue;
        };
        if std::fs::canonicalize(parent).ok().as_deref() == Some(wt.as_path()) {
            return Ok(plain_path(dir));
        }
    }
    anyhow::bail!(
        "{} is not a registered worktree of {} — no entry under {} points at it",
        wt.display(),
        root.display(),
        worktrees.display()
    )
}

/// `std::fs::canonicalize` on Windows yields a verbatim (`\\?\`) path, which git refuses as a
/// `GIT_DIR` ("not a git repository"); hand git the plain spelling. A no-op elsewhere.
pub(crate) fn plain_path(p: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = p.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    p
}

/// Take the worktree's content snapshot THROUGH `git_dir` (see [`pinned_git_dir`]). Never modifies
/// the real index, any ref, or the worktree. The scratch index is seeded from `HEAD`'s tree
/// (`git read-tree HEAD`; an unborn HEAD seeds it empty) — NEVER copied from the real index — and
/// `add -A` then re-hashes every path:
///
/// * seeding from HEAD keeps every COMMITTED path tracked, including one matched by an ignore rule
///   (a committed `dist/`, `*.min.js`, `.vscode/settings.json`, a lockfile under `*.lock`): an
///   empty seed would treat it as untracked-and-ignored and leave it out of BOTH snapshots, so a
///   rewrite of it compared Clean (adversarial review on #414, second pass);
/// * not copying the real index means no per-entry `assume-unchanged` bit (which tells `add` to
///   trust the cached hash and skip the file) can hide a rewrite — the bit lives only in the real
///   index, and a HEAD-seeded entry carries no stat cache at all, so every path is hashed
///   (adversarial review on #414, first pass: `git update-index --assume-unchanged src/a.ts` +
///   rewrite used to snapshot as Clean).
///
/// The full re-hash is the price, paid on purpose.
pub(crate) fn snapshot_through(
    worktree: &Path,
    git_dir: &Path,
) -> anyhow::Result<WorktreeSnapshot> {
    snapshot_through_inner(worktree, git_dir, &[], TreeRead::Plain)
}

/// (core#1314) [`snapshot_through`], STRICT, for a read that must see everything the change
/// holds (the floor's introduced-directory read, `repo_checks::introduced_dir`):
/// * a path the REAL index tracks that `add -A` left out — one force-added (`git add -f`) under
///   an ignored directory and not committed — is added too, its content re-hashed from the
///   worktree (never the real index's cached hash, so no `assume-unchanged` bit is honoured);
/// * a traversal git reports incomplete on stderr while exiting 0 (`could not open directory`:
///   an unreadable subtree is silently left out) is an error, never a smaller tree.
///
/// The worktree mutation guard keeps [`snapshot_through`]: an engine-side error there would deny
/// a run on a directory a tool made unreadable.
pub(crate) fn snapshot_through_strict(
    worktree: &Path,
    git_dir: &Path,
) -> anyhow::Result<WorktreeSnapshot> {
    snapshot_through_inner(worktree, git_dir, &[], TreeRead::Strict)
}

/// Run `git <args>` in `cwd`; `Ok(stderr)` on exit 0 (in the C locale, so it can be read),
/// `Err` naming the failure otherwise.
fn git_stderr(
    deadline: GitDeadline,
    cwd: &Path,
    args: &[&str],
    env: &[(&str, &Path)],
    stdin: Option<Vec<u8>>,
) -> anyhow::Result<String> {
    // spawn-audit: hardened — git plumbing over the run's own worktree; reads no engine state.
    let mut cmd = Command::new("git");
    cmd.hardened()
        .args(args)
        .current_dir(cwd)
        .env("LC_ALL", "C")
        .env_remove("LANGUAGE")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .stdin(if stdin.is_some() {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        });
    for (k, v) in env {
        cmd.env(k, v);
    }
    let spawned =
        |e: std::io::Error| anyhow::anyhow!("could not spawn `git {}`: {e}", args.join(" "));
    if deadline.is_some() {
        require_git_budget(deadline)?;
        crate::validator::own_process_group(&mut cmd);
        cmd.env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_TERMINAL_PROMPT", "0");
    }
    let mut child = cmd.spawn().map_err(spawned)?;
    // Fed from its own thread, so a child that fills its output pipes first never deadlocks.
    let feeder = match (stdin, child.stdin.take()) {
        (Some(bytes), Some(mut pipe)) => Some(std::thread::spawn(move || {
            use std::io::Write;
            let _ = pipe.write_all(&bytes);
        })),
        _ => None,
    };
    let out = if let Some(by) = deadline {
        bounded_git_output(child, by)?
    } else {
        let out = child.wait_with_output().map_err(spawned)?;
        if let Some(f) = feeder {
            let _ = f.join();
        }
        out
    };
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if !out.status.success() {
        anyhow::bail!(
            "`git {}` in {} failed ({}): {}",
            args.join(" "),
            cwd.display(),
            out.status,
            stderr.trim()
        );
    }
    Ok(stderr)
}

/// (core#1314) `add`'s own warning that a directory could not be read (`LC_ALL=C`): the read was
/// incomplete. Matched at the start of a line only, so a warning that quotes a file name holding
/// the words is not one.
fn unread(stderr: &str) -> anyhow::Result<()> {
    match stderr
        .lines()
        .find(|l| l.starts_with("warning: could not open directory '"))
    {
        Some(line) => anyhow::bail!("the worktree could not be read completely: {}", line.trim()),
        None => Ok(()),
    }
}

/// (core#1314) A path in the engine scratch: `tmp` itself or under it. A case variant (`TMP`) is
/// the scratch only where it resolves to the scratch directory, on a filesystem that folds case;
/// on a case-sensitive one it is a directory of the change's own (review on #1764).
fn in_engine_scratch(worktree: &Path, p: &[u8]) -> bool {
    let first = p.split(|b| *b == b'/').next().unwrap_or_default();
    if first == ENGINE_SCRATCH_DIR.as_bytes() {
        return true;
    }
    if !first.eq_ignore_ascii_case(ENGINE_SCRATCH_DIR.as_bytes()) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(first) = std::str::from_utf8(first) else {
            return false;
        };
        match (
            std::fs::metadata(worktree.join(first)),
            std::fs::metadata(worktree.join(ENGINE_SCRATCH_DIR)),
        ) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
    // NTFS folds case.
    #[cfg(not(unix))]
    {
        let _ = worktree;
        true
    }
}

/// (core#1314) A worktree entry git reads as a directory: a directory, and on Windows any
/// directory reparse point too (a junction, which Rust reports as a link and git traverses).
fn dir_like(m: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
        if m.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0 {
            return true;
        }
    }
    m.is_dir()
}

/// (core#1314) Where the index entry `p` (`/`-separated) lives under `worktree`, built one
/// component at a time. `None` for an entry that is empty, absolute, or has a component that is
/// empty, `.`, `..` or not one plain name on this platform (a drive or a `\` on Windows): the
/// seat can write such entries into the index, and none of them is a path inside the tree.
fn index_entry_path(worktree: &Path, p: &str) -> Option<PathBuf> {
    if p.is_empty() {
        return None;
    }
    let mut at = worktree.to_path_buf();
    for c in p.split('/') {
        let mut parts = Path::new(c).components();
        match (parts.next(), parts.next()) {
            (Some(std::path::Component::Normal(n)), None) if n == std::ffi::OsStr::new(c) => {
                at.push(c)
            }
            _ => return None,
        }
    }
    Some(at)
}

/// (core#1314) The paths an index lists (`ls-files -z --cached`), as raw bytes.
fn index_paths(
    deadline: GitDeadline,
    cwd: &Path,
    env: &[(&str, &Path)],
) -> anyhow::Result<Vec<Vec<u8>>> {
    Ok(git_until(
        deadline,
        cwd,
        &["ls-files", "-z", "--cached", "--full-name"],
        env,
    )?
    .split(|b| *b == 0)
    .filter(|p| !p.is_empty())
    .map(<[u8]>::to_vec)
    .collect())
}

/// How completely [`snapshot_through_inner`] reads the worktree.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TreeRead {
    /// `add -A` as it is: an unreadable subtree git warns about is left out (the mutation guard).
    Plain,
    /// (core#2036, codex on #2038) The same tree as [`TreeRead::Plain`], but an unreadable
    /// subtree is an error: a check that compares with a plain baseline must not pass a tree it
    /// could not read.
    Complete,
    /// [`snapshot_through_strict`]: [`TreeRead::Complete`] plus the force-added paths.
    Strict,
}

fn snapshot_through_inner(
    worktree: &Path,
    git_dir: &Path,
    extra_env: &[(&str, &Path)],
    read: TreeRead,
) -> anyhow::Result<WorktreeSnapshot> {
    snapshot_until(None, worktree, git_dir, extra_env, read)
}

fn snapshot_until(
    deadline: GitDeadline,
    worktree: &Path,
    git_dir: &Path,
    extra_env: &[(&str, &Path)],
    read: TreeRead,
) -> anyhow::Result<WorktreeSnapshot> {
    let mut pinned = vec![("GIT_DIR", git_dir), ("GIT_WORK_TREE", worktree)];
    pinned.extend_from_slice(extra_env);
    let head = git_string_until(
        deadline,
        worktree,
        &["rev-parse", "--verify", "--quiet", "HEAD"],
        &pinned,
    )
    .unwrap_or_default();
    // The symbolic ref, when attached (`symbolic-ref -q` exits 1 on a detached HEAD).
    let head_ref = git_string_until(deadline, worktree, &["symbolic-ref", "-q", "HEAD"], &pinned)
        .ok()
        .filter(|r| !r.is_empty());
    let tmp_index = plain_path(scratch_index_path());
    // A stale scratch file from a crashed run would seed the index — refuse to start from one.
    let _ = std::fs::remove_file(&tmp_index);
    // The engine scratch is excluded through git's own exclude mechanism — a scratch excludes
    // file naming `/tmp/` at the repo root — so it never enters the snapshot, exactly like a
    // `.gitignore`d artifact. `-c core.excludesFile` REPLACES the operator's global excludes for
    // this one command, which is the deterministic choice: a snapshot must not depend on the
    // daemon host's `~/.gitignore_global`.
    let excludes = tmp_index.with_extension("exclude");
    std::fs::write(&excludes, format!("/{ENGINE_SCRATCH_DIR}/\n"))?;
    let excludes_arg = format!("core.excludesFile={}", excludes.display());
    let mut env = pinned.clone();
    env.push(("GIT_INDEX_FILE", tmp_index.as_path()));
    let result = (|| -> anyhow::Result<String> {
        // Seed from HEAD's tree so committed-but-ignored paths stay tracked (see above). On an
        // unborn branch there is nothing to seed: `add -A` builds the index from scratch.
        // No hook runs for the snapshot: a repository's `core.hooksPath` (a `post-index-change`)
        // must not run engine-side code on a scratch index (DES-FLOOR-CONTAINER review).
        if !head.is_empty() {
            git_until(
                deadline,
                worktree,
                &["-c", "core.hooksPath=/dev/null", "read-tree", "HEAD"],
                &env,
            )?;
        }
        let add_all: [&str; 8] = [
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            excludes_arg.as_str(),
            "add",
            "-A",
            "--",
            ".",
        ];
        if read == TreeRead::Plain {
            git_until(deadline, worktree, &add_all, &env)?;
        } else {
            unread(&git_stderr(deadline, worktree, &add_all, &env, None)?)?;
        }
        if read == TreeRead::Strict {
            // Tracked in the REAL index (the pinned git dir's own) and left out by `add -A`: a
            // path force-added under an ignored directory. The engine scratch never counts.
            let scratch: std::collections::HashSet<Vec<u8>> =
                index_paths(deadline, worktree, &env)?.into_iter().collect();
            let mut forced: Vec<u8> = Vec::new();
            for p in index_paths(deadline, worktree, &pinned)? {
                require_git_budget(deadline)?;
                if scratch.contains(&p) || in_engine_scratch(worktree, &p) {
                    continue;
                }
                let p = String::from_utf8(p).map_err(|e| {
                    anyhow::anyhow!(
                        "the index tracks a path that is not UTF-8 ({:?})",
                        String::from_utf8_lossy(e.as_bytes())
                    )
                })?;
                // (coord r1 on #1764) Joined by component (a Windows `\\?\` worktree takes no
                // `/`), and an entry that is absolute or climbs is refused before any stat.
                let at = index_entry_path(worktree, &p).ok_or_else(|| {
                    anyhow::anyhow!("the index tracks a path outside the worktree ({p:?})")
                })?;
                match std::fs::symlink_metadata(&at) {
                    // A file or a link: force-added as the worktree holds it. A staged entry the
                    // worktree replaced with a directory (or, on Windows, a junction) is `add
                    // -A`'s to read: forcing it would import the directory's ignored contents.
                    Ok(m) if !dir_like(&m) => {
                        forced.extend_from_slice(p.as_bytes());
                        forced.push(0);
                    }
                    Ok(_) => {}
                    // Staged, then deleted from the worktree (or a parent replaced by a file):
                    // not in the tree the change holds.
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                        ) => {}
                    // Unreadable (a parent without search permission): never silently dropped.
                    Err(e) => anyhow::bail!("the worktree could not be read completely: {p}: {e}"),
                }
            }
            if !forced.is_empty() {
                let one = Path::new("1");
                let mut literal = env.clone();
                literal.push(("GIT_LITERAL_PATHSPECS", one));
                // On stdin, NUL-separated: no command-line length limit (Windows' is 32k chars).
                let args = [
                    "-c",
                    "core.hooksPath=/dev/null",
                    "add",
                    "-f",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ];
                unread(&git_stderr(
                    deadline,
                    worktree,
                    &args,
                    &literal,
                    Some(forced),
                )?)?;
            }
        }
        git_string_until(
            deadline,
            worktree,
            &["-c", "core.hooksPath=/dev/null", "write-tree"],
            &env,
        )
    })();
    // Scratch hygiene on every exit — including `add`'s `<index>.lock` if it was left behind.
    let _ = std::fs::remove_file(&tmp_index);
    let _ = std::fs::remove_file(tmp_index.with_extension("idx.lock"));
    let _ = std::fs::remove_file(&excludes);
    let tree = result?;
    Ok(WorktreeSnapshot {
        head,
        head_ref,
        tree,
        taken_at_ms: now_ms(),
        git_dir: Some(git_dir.to_string_lossy().into_owned()),
    })
}

/// Take the worktree's content snapshot, pinned to the registered repository `repo_root` (see
/// [`pinned_git_dir`] and [`snapshot_through`]). The baseline the actor persists at dispatch.
pub fn snapshot(worktree: &Path, repo_root: &Path) -> anyhow::Result<WorktreeSnapshot> {
    let git_dir = pinned_git_dir(worktree, repo_root)?;
    snapshot_through(worktree, &git_dir)
}

/// The same content tree as [`snapshot_through`], without writing into the repository's object
/// store. New blobs and trees live only in a per-call scratch directory; existing objects are
/// read through the COMMON git directory, including for a linked worktree's pinned git dir.
pub(crate) fn snapshot_tree_readonly(worktree: &Path, git_dir: &Path) -> anyhow::Result<String> {
    with_scratch_objects(worktree, git_dir, |worktree, git_dir, objects| {
        snapshot_through_inner(worktree, git_dir, objects, TreeRead::Plain)
            .map(|snapshot| snapshot.tree)
    })
}

/// Run `f` with an object environment whose NEW objects land in a per-call scratch directory
/// (removed afterwards, on success and on error), existing ones read through the COMMON git
/// directory: [`snapshot_tree_readonly`]'s confinement, for any read that must make objects.
fn with_scratch_objects<T>(
    worktree: &Path,
    git_dir: &Path,
    f: impl FnOnce(&Path, &Path, &[(&str, &Path)]) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    with_scratch_until(None, worktree, git_dir, f)
}

fn with_scratch_until<T>(
    deadline: GitDeadline,
    worktree: &Path,
    git_dir: &Path,
    f: impl FnOnce(&Path, &Path, &[(&str, &Path)]) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let worktree = plain_path(worktree.to_path_buf());
    let git_dir = plain_path(git_dir.to_path_buf());
    let common = git_string_until(
        deadline,
        &worktree,
        &["rev-parse", "--git-common-dir"],
        &[
            ("GIT_DIR", git_dir.as_path()),
            ("GIT_WORK_TREE", worktree.as_path()),
        ],
    )?;
    // rev-parse may return a relative path, relative to the command's working directory.
    let objects = plain_path(std::fs::canonicalize(
        worktree.join(common).join("objects"),
    )?);
    let temporary_objects = plain_path(scratch_index_path().with_extension("objects"));
    std::fs::create_dir(&temporary_objects)?;
    let result = f(
        &worktree,
        &git_dir,
        &[
            ("GIT_OBJECT_DIRECTORY", temporary_objects.as_path()),
            ("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects.as_path()),
        ],
    );
    // Remove newly written objects on success AND on any snapshot error.
    let _ = std::fs::remove_dir_all(&temporary_objects);
    result
}

/// (core#2036) The paths the worktree's content changed since `baseline` (its tree over tracked +
/// untracked-not-ignored content, as [`snapshot`] takes it), read without writing into the
/// repository's object store ([`with_scratch_objects`]): a gate read may ask it. `Ok(None)` when
/// the tree is the baseline's; `Ok(Some(paths))` otherwise (`git diff-tree --name-status`
/// statuses; empty only if git names no path for a differing tree). `Err` when the baseline has no
/// pinned git dir, git fails, or git could not open a directory ([`TreeRead::Complete`]: a plain
/// read leaves it out and could report an edit inside it as no change).
pub(crate) fn changed_since_readonly(
    worktree: &Path,
    baseline: &WorktreeSnapshot,
) -> anyhow::Result<Option<Vec<ChangedPath>>> {
    let git_dir = baseline
        .git_dir
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("the baseline snapshot carries no pinned git dir"))?;
    with_scratch_objects(
        worktree,
        Path::new(git_dir),
        |worktree, git_dir, objects| {
            let now = snapshot_through_inner(worktree, git_dir, objects, TreeRead::Complete)?;
            if now.tree == baseline.tree {
                return Ok(None);
            }
            let mut env: Vec<(&str, &Path)> =
                vec![("GIT_DIR", git_dir), ("GIT_WORK_TREE", worktree)];
            env.extend_from_slice(objects);
            Ok(Some(parse_name_status_z(&git(
                worktree,
                &[
                    "diff-tree",
                    "-r",
                    "-z",
                    "--name-status",
                    "--no-renames",
                    &baseline.tree,
                    &now.tree,
                ],
                &env,
            )?)))
        },
    )
}

#[cfg(test)]
#[test]
fn tests_only_scope_fails_on_expired_git_budget() {
    let err = git_until(
        Some(std::time::Instant::now()),
        Path::new("."),
        &["--version"],
        &[],
    )
    .unwrap_err();
    assert!(err.to_string().contains("budget exceeded"));
}

/// Collect the complete paths for a tests-only step. Use the run's recorded base so a retry
/// cannot inherit a production edit. Inspect HEAD, index and live content independently. Git
/// lists both sides of a move and never quotes or splits a filename. A failed read is an error.
fn tests_only_paths(
    by: std::time::Instant,
    worktree: &Path,
    baseline: &WorktreeSnapshot,
    base: &str,
) -> anyhow::Result<std::collections::BTreeSet<String>> {
    anyhow::ensure!(
        matches!(base.len(), 40 | 64) && base.bytes().all(|b| b.is_ascii_hexdigit()),
        "missing or invalid run base"
    );
    let pinned = baseline
        .git_dir
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing pinned Git directory"))?;
    let deadline = Some(by);
    with_scratch_until(
        deadline,
        worktree,
        Path::new(pinned),
        |wd, git_dir, objects| {
            let current = snapshot_until(deadline, wd, git_dir, objects, TreeRead::Strict)?;
            anyhow::ensure!(
                !current.head.is_empty(),
                "no readable commit at the scope boundary"
            );
            let mut env = vec![
                ("GIT_DIR", git_dir),
                ("GIT_WORK_TREE", wd),
                ("GIT_NO_LAZY_FETCH", Path::new("1")),
                ("GIT_TERMINAL_PROMPT", Path::new("0")),
            ];
            env.extend_from_slice(objects);
            let mut paths = std::collections::BTreeSet::new();
            let mut collect = |args: &[&str]| -> anyhow::Result<()> {
                let out = git_until(deadline, wd, args, &env)?;
                for path in out.split(|b| *b == 0).filter(|p| !p.is_empty()) {
                    require_git_budget(deadline)?;
                    paths.insert(std::str::from_utf8(path)?.to_owned());
                }
                Ok(())
            };
            for tree in [&current.head, &current.tree] {
                collect(&[
                    "diff-tree",
                    "-r",
                    "--name-only",
                    "-z",
                    "--no-renames",
                    base,
                    tree,
                    "--",
                ])?;
            }
            collect(&[
                "diff-index",
                "--cached",
                "--name-only",
                "-z",
                "--no-renames",
                base,
                "--",
            ])?;
            Ok(paths)
        },
    )
}

/// Capture the commit and worktree presented together at a delivery gate.
/// The source branch and object store stay untouched. Require a real commit
/// that still matches the snapshot when the content read finishes.
pub(crate) fn delivery_snapshot_readonly(
    worktree: &Path,
    repo_root: &Path,
) -> anyhow::Result<WorktreeSnapshot> {
    let git_dir = pinned_git_dir(worktree, repo_root)?;
    with_scratch_objects(worktree, &git_dir, |worktree, git_dir, objects| {
        let now = snapshot_through_inner(worktree, git_dir, objects, TreeRead::Strict)?;
        let head = git_string(
            worktree,
            &["rev-parse", "--verify", "HEAD^{commit}"],
            &[("GIT_DIR", git_dir), ("GIT_WORK_TREE", worktree)],
        )?;
        anyhow::ensure!(
            !head.is_empty() && now.head == head,
            "delivery HEAD changed"
        );
        Ok(now)
    })
}

/// A generic Tool owes no review only when the managed checkout still has
/// exactly its original content. A clean status alone misses a new commit.
/// Use the delivery reader's strict, read-only snapshot and check staged work too.
pub(crate) fn tool_changed_from_base(
    worktree: &Path,
    repo_root: &Path,
    base: &str,
) -> anyhow::Result<bool> {
    let now = delivery_snapshot_readonly(worktree, repo_root)?;
    if now.head != base {
        return Ok(true);
    }
    let git_dir = now
        .git_dir
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("no pinned Git directory"))?;
    let env = [("GIT_DIR", Path::new(git_dir)), ("GIT_WORK_TREE", worktree)];
    // base already matched the verified commit above.
    let tree = git_string(
        worktree,
        &["rev-parse", "--verify", &format!("{base}^{{tree}}")],
        &env,
    )?;
    Ok(tree != now.tree
        || !git(
            worktree,
            &[
                "diff-index",
                "--cached",
                "--name-only",
                "--no-renames",
                base,
                "--",
            ],
            &env,
        )?
        .is_empty())
}

/// Read-only content tree pinned to the registered repository, as [`snapshot`] pins its snapshot.
pub(crate) fn snapshot_readonly(worktree: &Path, repo_root: &Path) -> anyhow::Result<String> {
    let git_dir = pinned_git_dir(worktree, repo_root)?;
    snapshot_tree_readonly(worktree, &git_dir)
}

/// (F-7R2-005, wave 6) Did the worktree's CONTENT change since `baseline`? Re-snapshots through
/// the baseline's PINNED git dir (never the worktree's own `.git` file) and compares the tree ids
/// — the tree over tracked + untracked-not-ignored content, so a commit of unchanged content
/// (`HEAD` moves, tree equal) is NOT a change, while an edit, an added file or a deletion is. The
/// default repo-checks floor and the default judge key on this for every bound agent unit the
/// guard does not already cover. `Err` when the baseline carries no pinned git dir (a pre-pin
/// snapshot) or git fails — callers treat unknown as CHANGED (fail-closed: the checks run).
pub(crate) fn tree_changed_since(
    worktree: &Path,
    baseline: &WorktreeSnapshot,
) -> anyhow::Result<bool> {
    let git_dir = baseline
        .git_dir
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("the baseline snapshot carries no pinned git dir"))?;
    let after = snapshot_through(worktree, Path::new(git_dir))?;
    Ok(after.tree != baseline.tree)
}

/// (TR-W1b, DES-trigger-registry §4.4 row 4) At most this many changed paths ride a creator
/// floor's `repoChecksEvaluated.changed`; the rest is `changed_truncated: true`.
pub(crate) const CHANGED_PATHS_CAP: usize = 200;

/// (TR-W1b) The paths that differ between the unit's dispatch BASELINE tree and `after_tree` (the
/// tree its creator floor ran on), through the baseline's PINNED git dir — never the worktree's own
/// `.git` file. Every way of editing is covered (a shell `sed` as much as a `Write` call): the
/// trees are content, not tool calls. Repo-relative, `git diff-tree --name-status` statuses.
/// `Ok(vec![])` when the trees are equal; `Err` when the baseline has no pin or git fails.
pub(crate) fn changed_since(
    worktree: &Path,
    baseline: &WorktreeSnapshot,
    after_tree: &str,
) -> anyhow::Result<Vec<ChangedPath>> {
    if after_tree == baseline.tree {
        return Ok(Vec::new());
    }
    let git_dir = baseline
        .git_dir
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("the baseline snapshot carries no pinned git dir"))?;
    let git_dir = Path::new(git_dir);
    Ok(parse_name_status_z(&git(
        worktree,
        &[
            "diff-tree",
            "-r",
            "-z",
            "--name-status",
            "--no-renames",
            &baseline.tree,
            after_tree,
        ],
        &[("GIT_DIR", git_dir), ("GIT_WORK_TREE", worktree)],
    )?))
}

/// How long [`paths_since_commit`]'s object read may take.
const PATHS_SINCE_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);

/// The repo-relative paths the snapshot `snap` (its content tree) changed since `commit` (the run's
/// base), through the snapshot's PINNED git dir: an object read over two trees, so neither the
/// worktree's own `.git` file, its index (an `assume-unchanged` bit), nor any other branch can hide
/// a path. Renames list both sides (`--no-renames`); `-z` keeps every path byte-exact.
pub(crate) fn paths_since_commit(
    worktree: &Path,
    snap: &WorktreeSnapshot,
    commit: &str,
) -> anyhow::Result<Vec<String>> {
    if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        anyhow::bail!("the run base {commit:?} is not a full commit id");
    }
    let git_dir = snap
        .git_dir
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("the snapshot carries no pinned git dir"))?;
    // Bounded, and never a lazy fetch of a missing object in a partial clone: this runs inside a
    // dispatch on the single writer (codex r2).
    let mut child = Command::new("git")
        .hardened()
        .args([
            "diff-tree",
            "-r",
            "-z",
            "--name-status",
            "--no-renames",
            commit,
            &snap.tree,
        ])
        .current_dir(worktree)
        .env("GIT_DIR", git_dir)
        .env("GIT_WORK_TREE", worktree)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let deadline = std::time::Instant::now() + PATHS_SINCE_BUDGET;
    let mut out = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("git diff-tree has no stdout"))?;
    let reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        let _ = out.read_to_end(&mut buf);
        buf
    });
    let raw = loop {
        match child.try_wait()? {
            Some(status) => {
                let raw = reader.join().unwrap_or_default();
                if !status.success() {
                    anyhow::bail!("git diff-tree {commit} {} failed ({status})", snap.tree);
                }
                break raw;
            }
            None if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                anyhow::bail!("git diff-tree exceeded {}s", PATHS_SINCE_BUDGET.as_secs());
            }
            None => std::thread::sleep(std::time::Duration::from_millis(5)),
        }
    };
    Ok(parse_name_status_z(&raw)
        .into_iter()
        .map(|c| c.path)
        .collect())
}

/// (TR-W1b) Cut `changed` at [`CHANGED_PATHS_CAP`]: the kept paths and whether any were cut.
pub(crate) fn capped(mut changed: Vec<ChangedPath>) -> (Vec<ChangedPath>, bool) {
    let truncated = changed.len() > CHANGED_PATHS_CAP;
    changed.truncate(CHANGED_PATHS_CAP);
    (changed, truncated)
}

/// Parse `git diff-tree -r -z --name-status --no-renames` output: `<status>\0<path>\0` pairs.
fn parse_name_status_z(raw: &[u8]) -> Vec<ChangedPath> {
    let mut out = Vec::new();
    let mut fields = raw.split(|b| *b == 0).filter(|f| !f.is_empty());
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        out.push(ChangedPath {
            status: String::from_utf8_lossy(status).trim().to_string(),
            path: String::from_utf8_lossy(path).to_string(),
        });
    }
    out
}

/// Re-snapshot `worktree` and compare it with `before`. `Ok(None)` when nothing changed;
/// `Ok(Some(mutation))` otherwise — and a mutation always denies: every differing path is named,
/// none is exempt. The production path is [`compare_with_after`] (via `outcome_for_unit`), which
/// also keeps the after snapshot; this is the tests' view of the same comparison.
#[cfg(test)]
pub(crate) fn compare(
    worktree: &Path,
    before: &WorktreeSnapshot,
) -> anyhow::Result<Option<WorktreeMutation>> {
    compare_with_after(worktree, before).map(|(_, m)| m)
}

/// [`compare`], also handing back the AFTER snapshot the comparison was made against — so a clean
/// outcome carries the snapshot that was actually taken (its own tree id and `taken_at_ms`), not a
/// copy of the baseline (Copilot on #414: an "after" stamped with the baseline's time misreads on
/// the bus and in the logs).
fn compare_with_after(
    worktree: &Path,
    before: &WorktreeSnapshot,
) -> anyhow::Result<(WorktreeSnapshot, Option<WorktreeMutation>)> {
    // The SAME pinned git dir the baseline was taken through — never rediscovered, and never
    // through the worktree's own `.git` (adversarial review on #414).
    let Some(git_dir) = before.git_dir.as_deref() else {
        anyhow::bail!(
            "the baseline carries no pinned git dir (taken by an engine without the pin) — the \
             tree cannot be compared through a directory the evaluator could have redirected"
        );
    };
    let git_dir = Path::new(git_dir);
    let after = snapshot_through(worktree, git_dir)?;
    // A moved commit id, OR a re-attached/detached `HEAD` at the same commit (`git switch -c
    // other`, `git checkout --detach`): the run branch is no longer what the worktree is on.
    // Only judged when the baseline recorded a ref (a pre-field baseline compares by commit).
    let ref_moved = before.head_ref.is_some() && after.head_ref != before.head_ref;
    let head_moved = after.head != before.head || ref_moved;
    if after.tree == before.tree && !head_moved {
        return Ok((after, None));
    }
    let changed = if after.tree == before.tree {
        Vec::new()
    } else {
        parse_name_status_z(&git(
            worktree,
            &[
                "diff-tree",
                "-r",
                "-z",
                "--name-status",
                "--no-renames",
                &before.tree,
                &after.tree,
            ],
            &[("GIT_DIR", git_dir), ("GIT_WORK_TREE", worktree)],
        )?)
    };
    Ok((
        after.clone(),
        Some(WorktreeMutation {
            before: before.clone(),
            after,
            changed,
            head_moved,
            restored: false,
            restore_error: None,
            suggestion_ref: None,
        }),
    ))
}

/// Put the CREATOR's tree back after an `executes_code: false` phase changed it (core#431,
/// F-3R2-010) — the engine's own execution of the remedy its denial used to print for the
/// operator to run by hand (`git read-tree --reset -u <before.tree>`).
///
/// Through the SAME pinned git dir the baseline was taken through (`before.git_dir`), never the
/// worktree's own `.git` file (adversarial review on #414). Steps, in order:
///
/// 1. `HEAD` moved (the phase committed/amended/reset the run branch) ⇒ `git reset --soft
///    <before.head>` — the branch pointer goes back; the phase's commit is left dangling.
/// 2. `git read-tree --reset -u <before.tree>` against the REAL index: index and working tree
///    now match the baseline. `read-tree` leaves the creator's previously-untracked files staged
///    (`A`); step 5 below unstages them again (`git reset -q`, index → HEAD, working tree
///    untouched) so the tree reads `??`/` M` exactly as a never-restored tree does and deliver's
///    untracked classifier judges those files like any other (DES-L4 PR-②, R13b).
/// 3. Every path the phase ADDED is deleted by name: `read-tree -u` removes only paths the
///    index knew, and an evaluator-created file was never in it. Regular files and symlinks
///    only (`symlink_metadata`, never followed); a path that escapes the worktree is refused.
/// 4. A fresh snapshot must equal `before.tree` — otherwise the restore FAILED and the caller
///    keeps the manual remedy. The proof is the same instrument that found the mutation.
///
/// Sets `restored` / `restore_error` on `m` and returns the same verdict as a `Result`. Never
/// panics on git failure; a failed restore leaves whatever state git reached and says so.
///
/// `suggestion_ref` (F-433-008): when given, the DISCARDED tree is pinned first — a commit
/// carrying `after.tree` (parent: the phase's HEAD) is written and the ref points at it — so
/// the evaluator's edit survives `git gc` and the #432 suggestion lane can diff it against the
/// creator's tree. A failed pin is logged and never blocks the restore: losing the suggestion is
/// bad, shipping the evaluator's edit is the finding.
pub(crate) fn restore_creator_tree(
    worktree: &Path,
    m: &mut WorktreeMutation,
    suggestion_ref: Option<&str>,
) -> anyhow::Result<()> {
    let result = (|| -> anyhow::Result<()> {
        let Some(git_dir) = m.before.git_dir.as_deref() else {
            anyhow::bail!(
                "the baseline carries no pinned git dir — cannot restore through a directory the \
                 evaluator could have redirected"
            );
        };
        let git_dir = Path::new(git_dir);
        let env: [(&str, &Path); 2] = [("GIT_DIR", git_dir), ("GIT_WORK_TREE", worktree)];
        if let Some(r) = suggestion_ref {
            let identity = Path::new("wicked-core");
            let pin_env: [(&str, &Path); 6] = [
                ("GIT_DIR", git_dir),
                ("GIT_WORK_TREE", worktree),
                ("GIT_AUTHOR_NAME", identity),
                ("GIT_AUTHOR_EMAIL", identity),
                ("GIT_COMMITTER_NAME", identity),
                ("GIT_COMMITTER_EMAIL", identity),
            ];
            let parent = if m.after.head.is_empty() {
                m.before.head.clone()
            } else {
                m.after.head.clone()
            };
            let mut args = vec![
                "commit-tree",
                m.after.tree.as_str(),
                "-m",
                "wicked-core: evaluator suggestion (discarded by the worktree guard, F-036)",
            ];
            if !parent.is_empty() {
                args.extend(["-p", parent.as_str()]);
            }
            match git_string(worktree, &args, &pin_env)
                .and_then(|commit| git(worktree, &["update-ref", r, &commit], &env))
            {
                Ok(_) => m.suggestion_ref = Some(r.to_string()),
                Err(e) => eprintln!(
                    "wicked-core: could not pin the evaluator's discarded tree under {r}: {e} — \
                     the restore proceeds; the suggestion may be gc-pruned (F-433-008)"
                ),
            }
        }
        if m.head_moved {
            // An unborn baseline (`head` empty) cannot be "reset to" — there is no commit to
            // point at; say so instead of marking a still-moved HEAD restored (Copilot on #433).
            // Run worktrees are always minted from a commit, so this is the generic guard.
            if m.before.head.is_empty() {
                anyhow::bail!(
                    "HEAD moved off an unborn baseline branch — the engine cannot restore an \
                     unborn HEAD; reset the run branch by hand"
                );
            }
            // Re-attach HEAD to the run branch first when the phase switched or detached it
            // (Copilot on #433): `reset --soft` moves whatever HEAD points at, and moving some
            // OTHER branch would leave the worktree on the wrong ref with the right commit. A
            // baseline from a pre-`head_ref` engine cannot say which ref that is — refuse
            // rather than move whatever branch happens to be checked out (Copilot, second pass).
            let Some(base_ref) = m.before.head_ref.as_deref() else {
                anyhow::bail!(
                    "HEAD moved and the baseline predates the run-branch record (no head_ref) — \
                     the engine will not reset a branch it cannot name; restore by hand"
                );
            };
            git(worktree, &["symbolic-ref", "HEAD", base_ref], &env)?;
            git(worktree, &["reset", "--soft", &m.before.head], &env)?;
        }
        git(
            worktree,
            &["read-tree", "--reset", "-u", &m.before.tree],
            &env,
        )?;
        for added in m.changed.iter().filter(|c| c.status == "A") {
            let rel = Path::new(&added.path);
            if rel.is_absolute()
                || rel
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                anyhow::bail!(
                    "refusing to delete `{}`: not a plain worktree-relative path",
                    added.path
                );
            }
            // No-follow walk of every parent component (Copilot on #433, fourth pass): a
            // symlinked directory between the worktree root and the leaf would make
            // `remove_file` delete a same-named file OUTSIDE the worktree. Refuse — the restore
            // fails closed — rather than follow. (The evaluator's process group is quiesced
            // before the restore, so the swap needs a process the engine already killed; this is
            // the belt to that brace.)
            let mut ancestor = worktree.to_path_buf();
            for comp in rel.parent().into_iter().flat_map(|d| d.components()) {
                ancestor.push(comp);
                if let Ok(meta) = std::fs::symlink_metadata(&ancestor) {
                    if meta.file_type().is_symlink() {
                        anyhow::bail!(
                            "refusing to delete `{}`: its parent `{}` is a symlink (would follow \
                             out of the worktree)",
                            added.path,
                            ancestor.display()
                        );
                    }
                }
            }
            let p = worktree.join(rel);
            match std::fs::symlink_metadata(&p) {
                Ok(meta) if meta.is_file() || meta.file_type().is_symlink() => {
                    std::fs::remove_file(&p).map_err(|e| {
                        anyhow::anyhow!("could not delete added path `{}`: {e}", added.path)
                    })?;
                }
                Ok(_) => anyhow::bail!(
                    "added path `{}` is not a regular file — left in place",
                    added.path
                ),
                Err(_) => {} // already gone
            }
        }
        let now = snapshot_through(worktree, git_dir)?;
        if now.tree != m.before.tree {
            anyhow::bail!(
                "after the restore the tree is {} but the creator's baseline is {} — the worktree \
                 is NOT the verified tree",
                short(&now.tree),
                short(&m.before.tree)
            );
        }
        if m.head_moved {
            if now.head != m.before.head {
                anyhow::bail!(
                    "after the restore HEAD is {} but the baseline HEAD is {}",
                    short(&now.head),
                    short(&m.before.head)
                );
            }
            if m.before.head_ref.is_some() && now.head_ref != m.before.head_ref {
                anyhow::bail!(
                    "after the restore HEAD is attached to {:?} but the baseline was {:?}",
                    now.head_ref,
                    m.before.head_ref
                );
            }
        }
        // 5. R13b (DES-L4 PR-②, F-RC1-074): AFTER the proof, index → HEAD, working tree untouched.
        //    `read-tree --reset -u` staged the creator's previously-untracked files (`A`), which
        //    `git diff` then showed as empty and `git commit` swept in unclassified; unstaged they
        //    read `??` like a never-restored tree and pass deliver's untracked classifier. Same
        //    pinned git dir / work-tree env as every step above. Skipped on an unborn HEAD (nothing
        //    to reset to). NON-FATAL (review N6): the tree IS restored and proven by now — a failed
        //    unstage (an index lock, say) leaves yesterday's honest state (staged `A`, which deliver
        //    still commits) and must not flip a proven restore into a "restore failed" denial.
        if !m.before.head.is_empty() {
            if let Err(e) = git(worktree, &["reset", "-q"], &env) {
                eprintln!(
                    "wicked-core: worktree guard restored the creator's tree but could not unstage \
                     it (`git reset -q`: {e}); the restored files stay staged — deliver commits \
                     them as before"
                );
            }
        }
        Ok(())
    })();
    match &result {
        Ok(()) => {
            m.restored = true;
            m.restore_error = None;
        }
        Err(e) => {
            m.restored = false;
            m.restore_error = Some(e.to_string());
        }
    }
    result
}

/// The worker's run-base comparison for a unit with a declared write set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteSetReport {
    pub outside: Vec<String>,
    pub error: Option<String>,
}

impl WriteSetReport {
    pub(crate) fn denial_reason(&self) -> Option<String> {
        if let Some(error) = &self.error {
            return Some(format!("write-set check could not run: {error}"));
        }
        if self.outside.is_empty() {
            return None;
        }
        const LIMIT: usize = 20;
        let mut why = format!(
            "run changed paths outside the unit's write set: {}",
            self.outside
                .iter()
                .take(LIMIT)
                .map(|p| format!("{p:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        if self.outside.len() > LIMIT {
            why.push_str(&format!(" (and {} more)", self.outside.len() - LIMIT));
        }
        Some(why)
    }
}

pub(crate) fn paths_outside_write_set(paths: &[String], allowed: &[String]) -> Vec<String> {
    paths
        .iter()
        .filter(|path| {
            !allowed.iter().any(|entry| {
                if entry.ends_with('/') {
                    path.starts_with(entry.as_str())
                } else {
                    path.as_str() == entry.as_str()
                }
            })
        })
        .cloned()
        .collect()
}

/// Runs off-actor after all work for the unit has settled.
pub(crate) fn write_set_for_unit(input: &crate::workflow::StepInput) -> Option<WriteSetReport> {
    scope_report(
        &input.unit,
        input.workdir.as_deref(),
        input.base_commit.as_deref(),
    )
}

pub(crate) fn scope_report(
    unit: &crate::domain::WorkUnit,
    workdir: Option<&Path>,
    base_commit: Option<&str>,
) -> Option<WriteSetReport> {
    if unit.write_set.is_empty() && !unit.tests_only_scope {
        return None;
    }
    let result = (|| -> anyhow::Result<Vec<String>> {
        let wd = workdir.ok_or_else(|| anyhow::anyhow!("no workdir recorded"))?;
        let base = base_commit.ok_or_else(|| anyhow::anyhow!("no run base recorded"))?;
        if unit.tests_only_scope {
            let snapshot = unit
                .worktree_baseline
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("no baseline recorded"))?;
            let by = std::time::Instant::now() + std::time::Duration::from_secs(30);
            let paths: Vec<_> = tests_only_paths(by, wd, snapshot, base)?
                .into_iter()
                .collect();
            let mut outside = if unit.write_set.is_empty() {
                Vec::new()
            } else {
                paths_outside_write_set(&paths, &unit.write_set)
            };
            outside.extend(
                paths
                    .into_iter()
                    .filter(|p| !crate::rule_check::is_test_path(p)),
            );
            outside.sort();
            outside.dedup();
            require_git_budget(Some(by))?;
            return Ok(outside);
        }
        let git_dir = unit
            .worktree_baseline
            .as_ref()
            .and_then(|b| b.git_dir.as_deref())
            .ok_or_else(|| anyhow::anyhow!("no pinned git dir recorded at dispatch"))?;
        let snap = snapshot_through(wd, Path::new(git_dir))?;
        let paths = paths_since_commit(wd, &snap, base)?;
        Ok(paths_outside_write_set(&paths, &unit.write_set))
    })();
    Some(match result {
        Ok(outside) => WriteSetReport {
            outside,
            error: None,
        },
        Err(error) => WriteSetReport {
            outside: Vec::new(),
            error: Some(error.to_string()),
        },
    })
}

/// Run the guard for one finished unit: the worker-thread half. `None` when the unit is not
/// guarded (or unbound) — the fold then expects no outcome. Never panics on git failure: that is
/// [`WorktreeGuardOutcome::Unverifiable`], which the fold denies.
pub(crate) fn outcome_for_unit(
    unit: &crate::domain::WorkUnit,
    workdir: Option<&Path>,
) -> Option<WorktreeGuardOutcome> {
    if !applies_to(unit) {
        return None;
    }
    let wd = workdir?;
    let Some(before) = unit.worktree_baseline.as_ref() else {
        return Some(WorktreeGuardOutcome::Unverifiable(
            "no worktree baseline was persisted at dispatch, so the tree cannot be compared \
             (the unit was dispatched by an engine without the guard, or the snapshot failed — \
             see the daemon log)"
                .to_string(),
        ));
    };
    match compare_with_after(wd, before) {
        Ok((_, Some(m))) => Some(WorktreeGuardOutcome::Mutated(m)),
        Ok((after, None)) => Some(WorktreeGuardOutcome::Clean {
            before: before.clone(),
            after,
        }),
        Err(e) => Some(WorktreeGuardOutcome::Unverifiable(e.to_string())),
    }
}

/// Whether the guard governs `unit` at all: a def-driven, agent-executed unit whose phase declared
/// `executes_code: false` ([`crate::domain::WorkUnit::worktree_guarded`], set at plan time). Tool
/// units are the engine's own deterministic commands (a `deliver` push MOVES `HEAD` on purpose).
pub(crate) fn applies_to(unit: &crate::domain::WorkUnit) -> bool {
    unit.worktree_guarded && unit.tool_cmd.is_none()
}

fn short(id: &str) -> &str {
    &id[..id.len().min(10)]
}

/// The operator-facing denial for a mutation (`UnitDenial.reason` / `GateEvaluated.denialReason`).
/// Names the rule, the phase, every path with its status, both tree ids, and the two ways forward.
pub(crate) fn denial_reason(unit: &crate::domain::WorkUnit, m: &WorktreeMutation) -> String {
    let phase = unit.phase_id().unwrap_or("this phase");
    let mut s = format!(
        "evaluator≠creator: phase `{phase}` declares `executes_code: false` but changed the \
         worktree it was reviewing"
    );
    if !m.changed.is_empty() {
        s.push_str(&format!(" — {} path(s): ", m.changed.len()));
        s.push_str(
            &m.changed
                .iter()
                .map(|c| format!("{} {}", c.status, c.path))
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    if m.head_moved {
        s.push_str(&format!(
            "; HEAD moved {} → {} (the run branch was committed, amended or reset)",
            short(&m.before.head),
            short(&m.after.head)
        ));
    }
    s.push_str(&format!(
        " (tree {} → {}). The change under review is no longer the creator's, so this phase's \
         verdict cannot certify it.",
        short(&m.before.tree),
        short(&m.after.tree),
    ));
    if m.restored {
        // core#431 (F-3R2-010): the engine already ran the remedy — say so, and say what a
        // human's Approve now means (a retry against the verified tree, NOT adoption of the
        // evaluator's edit).
        s.push_str(&format!(
            " The evaluator's edit was DISCARDED: the engine restored the creator's tree ({}) in \
             the worktree, so approving this gate retries the phase against the verified tree. \
             A phase that must change code declares `executes_code: true` in the workflow def.",
            short(&m.before.tree)
        ));
    } else {
        s.push_str(&format!(
            " Restore the creator's tree in the worktree with `git read-tree --reset -u {}`",
            m.before.tree
        ));
        if let Some(why) = &m.restore_error {
            s.push_str(&format!(" (the engine's own restore failed: {why})"));
        }
        s.push_str(
            ", or reject the run; a phase that must change code declares `executes_code: true` \
             in the workflow def.",
        );
    }
    s
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::domain::WorkUnit;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wicked-wtguard-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn run_git(cwd: &Path, args: &[&str]) -> String {
        // spawn-audit: test-only — a git fixture building the worktree layout under test; it reads no engine state.
        let out = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("git runs");
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// (DES-FLOOR-CONTAINER review) Taking a snapshot runs no repository hook: a
    /// `post-index-change` the repository's `core.hooksPath` names never runs for `read-tree`,
    /// `add` or `write-tree` on the scratch index.
    #[cfg(unix)]
    #[test]
    fn a_snapshot_runs_no_repository_hook() {
        use std::os::unix::fs::PermissionsExt;
        let wt = creator_worktree("nohook");
        let base = wt.parent().unwrap().to_path_buf();
        let hooks = base.join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        let marker = base.join("hook-ran");
        for name in ["post-index-change", "post-checkout", "pre-commit"] {
            let h = hooks.join(name);
            std::fs::write(
                &h,
                format!("#!/bin/sh\necho {name} >> '{}'\n", marker.display()),
            )
            .unwrap();
            std::fs::set_permissions(&h, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let repo = base.join("repo");
        run_git(
            &repo,
            &["config", "core.hooksPath", hooks.to_str().unwrap()],
        );
        let snap = snapshot(&wt, &repo).expect("snapshot");
        assert!(!snap.tree.is_empty());
        assert_eq!(snapshot_readonly(&wt, &repo).unwrap(), snap.tree);
        assert!(
            !marker.exists(),
            "a repository hook ran during the snapshot: {:?}",
            std::fs::read_to_string(&marker)
        );
    }

    /// (core#1314) A path force-added (`git add -f`) under an ignored directory is in the STRICT
    /// snapshot's tree, with the worktree's bytes (not the staged blob), and not in the plain
    /// one; once deleted from the worktree it is in neither. A subtree git cannot read (`add -A`
    /// warns and exits 0) is an error from strict, never a smaller tree.
    #[test]
    fn the_strict_snapshot_keeps_force_added_paths_and_refuses_an_unreadable_subtree_1314() {
        let base = scratch("strict-1314");
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-q", "."]);
        run_git(&repo, &["config", "user.email", "t@example.invalid"]);
        run_git(&repo, &["config", "user.name", "t"]);
        run_git(&repo, &["config", "commit.gpgsign", "false"]);
        run_git(&repo, &["config", "core.autocrlf", "false"]);
        std::fs::write(repo.join(".gitignore"), "vendor/\n").unwrap();
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        run_git(&repo, &["add", "-A"]);
        run_git(&repo, &["commit", "-qm", "base"]);
        std::fs::create_dir_all(repo.join("vendor/pkg")).unwrap();
        std::fs::write(repo.join("vendor/pkg/package.json"), "{}\n").unwrap();
        run_git(&repo, &["add", "-f", "vendor/pkg/package.json"]);
        std::fs::write(repo.join("vendor/pkg/package.json"), "{\"v\":2}\n").unwrap();
        let git_dir = repo.join(".git");
        let names = |tree: &str| run_git(&repo, &["ls-tree", "-r", "--name-only", tree]);
        let plain = snapshot_through(&repo, &git_dir).unwrap();
        let strict = snapshot_through_strict(&repo, &git_dir).unwrap();
        assert!(
            !names(&plain.tree).contains("vendor/"),
            "the plain snapshot"
        );
        assert!(
            names(&strict.tree).contains("vendor/pkg/package.json"),
            "{}",
            names(&strict.tree)
        );
        assert_eq!(
            run_git(
                &repo,
                &[
                    "cat-file",
                    "blob",
                    &format!("{}:vendor/pkg/package.json", strict.tree)
                ]
            ),
            "{\"v\":2}",
            "the worktree's bytes, re-hashed"
        );
        std::fs::remove_file(repo.join("vendor/pkg/package.json")).unwrap();
        let strict = snapshot_through_strict(&repo, &git_dir).unwrap();
        assert_eq!(
            strict.tree, plain.tree,
            "staged, then deleted: not in the tree"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let locked = repo.join("locked");
            std::fs::create_dir_all(&locked).unwrap();
            std::fs::write(locked.join("f.txt"), "x\n").unwrap();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
            if std::fs::read_dir(&locked).is_ok() {
                eprintln!("SKIP: this user reads a mode-000 directory (root)");
            } else {
                assert!(
                    snapshot_through(&repo, &git_dir).is_ok(),
                    "the plain snapshot leaves it out, exit 0"
                );
                let err = snapshot_through_strict(&repo, &git_dir)
                    .unwrap_err()
                    .to_string();
                assert!(err.contains("could not be read completely"), "{err}");
            }
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// (core#1314, review on #1764) The strict snapshot's force-add pass: a staged `tmp` the
    /// worktree replaced with a directory never imports the engine scratch; a force-added path
    /// git cannot stat (a parent without search permission) is an error, never dropped; hundreds
    /// of long force-added paths are added in one stdin-fed call (no command-line limit, which a
    /// 256-path argv batch exceeded on Windows); and a warning that only QUOTES a name holding
    /// "could not open directory" is not an unreadable directory.
    #[test]
    fn the_strict_force_add_skips_scratch_refuses_unstatable_and_has_no_argv_limit_1314() {
        let base = scratch("strict-1314-review");
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-q", "."]);
        run_git(&repo, &["config", "user.email", "t@example.invalid"]);
        run_git(&repo, &["config", "user.name", "t"]);
        run_git(&repo, &["config", "commit.gpgsign", "false"]);
        run_git(&repo, &["config", "core.autocrlf", "false"]);
        std::fs::write(repo.join(".gitignore"), "vendor/\n").unwrap();
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        run_git(&repo, &["add", "-A"]);
        run_git(&repo, &["commit", "-qm", "base"]);
        let git_dir = repo.join(".git");
        let names = |tree: &str| run_git(&repo, &["ls-tree", "-r", "--name-only", tree]);
        // A staged `tmp` FILE, replaced by the scratch directory.
        std::fs::write(repo.join("tmp"), "staged\n").unwrap();
        run_git(&repo, &["add", "-f", "tmp"]);
        std::fs::remove_file(repo.join("tmp")).unwrap();
        std::fs::create_dir_all(repo.join("tmp/scratch")).unwrap();
        std::fs::write(repo.join("tmp/scratch/log.txt"), "engine\n").unwrap();
        let strict = snapshot_through_strict(&repo, &git_dir).unwrap();
        assert!(
            !names(&strict.tree)
                .lines()
                .any(|n| n == "tmp" || n.starts_with("tmp/")),
            "{}",
            names(&strict.tree)
        );
        // (review on #1764) On a case-sensitive filesystem `TMP` is the change's own directory:
        // a path force-added under it is in the tree. Where `TMP` folds to `tmp`, it is scratch.
        std::fs::create_dir_all(repo.join("TMP")).unwrap();
        if repo.join("TMP").exists()
            && std::fs::read_dir(&repo)
                .unwrap()
                .flatten()
                .any(|e| e.file_name() == "TMP")
        {
            std::fs::write(repo.join(".gitignore"), "vendor/\nTMP/\n").unwrap();
            std::fs::write(repo.join("TMP/own.txt"), "own\n").unwrap();
            run_git(&repo, &["add", "-f", "TMP/own.txt"]);
            let strict = snapshot_through_strict(&repo, &git_dir).unwrap();
            assert!(
                names(&strict.tree).lines().any(|n| n == "TMP/own.txt"),
                "{}",
                names(&strict.tree)
            );
            run_git(&repo, &["rm", "-q", "--cached", "TMP/own.txt"]);
            std::fs::remove_dir_all(repo.join("TMP")).unwrap();
            std::fs::write(repo.join(".gitignore"), "vendor/\n").unwrap();
        } else {
            eprintln!("SKIP: this filesystem folds `TMP` to `tmp`");
        }
        // (review on #1764) Windows: a staged file replaced by a JUNCTION to the scratch is a
        // directory to git, never force-added.
        #[cfg(windows)]
        {
            std::fs::write(repo.join("alias"), "staged\n").unwrap();
            std::fs::write(repo.join(".gitignore"), "vendor/\nalias\n").unwrap();
            run_git(&repo, &["add", "-f", "alias"]);
            std::fs::remove_file(repo.join("alias")).unwrap();
            // spawn-audit: test-only — `cmd /C mklink /J` builds the junction fixture; reads no engine state.
            let made = Command::new("cmd")
                .args(["/C", "mklink", "/J", "alias", "tmp"])
                .current_dir(&repo)
                .output()
                .is_ok_and(|o| o.status.success());
            if made {
                let strict = snapshot_through_strict(&repo, &git_dir).unwrap();
                assert!(
                    !names(&strict.tree).lines().any(|n| n.starts_with("alias/")),
                    "{}",
                    names(&strict.tree)
                );
                let _ = std::fs::remove_dir(repo.join("alias"));
            } else {
                eprintln!("SKIP: no junction could be made");
            }
            run_git(&repo, &["rm", "-q", "--cached", "alias"]);
            std::fs::write(repo.join(".gitignore"), "vendor/\n").unwrap();
        }
        run_git(&repo, &["rm", "-q", "--cached", "tmp"]);
        std::fs::remove_dir_all(repo.join("tmp")).unwrap();
        // Hundreds of long force-added paths: 300 x ~130 chars is past 32,767 in any 256-path
        // batch.
        let long = format!("vendor/{}", "d".repeat(115));
        std::fs::create_dir_all(repo.join(&long)).unwrap();
        for i in 0..300 {
            std::fs::write(repo.join(format!("{long}/f{i:03}.txt")), format!("{i}\n")).unwrap();
        }
        run_git(&repo, &["add", "-f", "vendor"]);
        let strict = snapshot_through_strict(&repo, &git_dir).unwrap();
        assert_eq!(
            names(&strict.tree)
                .lines()
                .filter(|n| n.starts_with(&format!("{long}/")))
                .count(),
            300
        );
        #[cfg(unix)]
        {
            // Force-added under an ignored parent, behind a directory without search permission.
            use std::os::unix::fs::PermissionsExt;
            let locked = repo.join(&long);
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
            if std::fs::symlink_metadata(locked.join("f000.txt")).is_ok() {
                eprintln!("SKIP: this user stats through a mode-000 directory (root)");
            } else {
                let err = snapshot_through_strict(&repo, &git_dir)
                    .unwrap_err()
                    .to_string();
                assert!(err.contains("could not be read completely"), "{err}");
            }
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // A line-ending warning that quotes a name holding the words is not an unreadable
        // directory.
        run_git(&repo, &["config", "core.autocrlf", "true"]);
        std::fs::write(repo.join("could not open directory.txt"), "lf\n").unwrap();
        let strict = snapshot_through_strict(&repo, &git_dir).unwrap();
        assert!(
            names(&strict.tree).contains("could not open directory.txt"),
            "{}",
            names(&strict.tree)
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// (coord r1 on #1764) An index entry maps under the worktree one component at a time
    /// (a Windows `\\?\` worktree takes no `/`); an entry that is absolute or climbs is
    /// refused before any stat.
    #[test]
    fn an_index_entry_maps_by_component_and_never_leaves_the_tree_1314() {
        let w = Path::new("w");
        assert_eq!(
            index_entry_path(w, "a/b.txt"),
            Some(w.join("a").join("b.txt"))
        );
        for bad in ["", "/etc/passwd", "../x", "a/../b", "a//b", "./a", "a/."] {
            assert_eq!(index_entry_path(w, bad), None, "{bad:?}");
        }
        #[cfg(windows)]
        {
            let verbatim = Path::new(r"\\?\C:\w");
            assert_eq!(
                index_entry_path(verbatim, "a/b.txt"),
                Some(PathBuf::from(r"\\?\C:\w\a\b.txt"))
            );
            for bad in ["C:/x", "C:x", r"a\..\b", r"\\srv\share"] {
                assert_eq!(index_entry_path(verbatim, bad), None, "{bad:?}");
            }
        }
        // (git's own plumbing refuses to write such an entry, so it is reached only through a
        // raw index write: covered here at the mapping, which every stat goes through.)
    }

    /// A repo with one commit and a linked worktree on `wicked/<tag>` — the engine's real layout —
    /// with the creator's work left UNCOMMITTED in it (one tracked modification, one new file),
    /// exactly the state a `verify` phase inherits.
    pub(crate) fn creator_worktree(tag: &str) -> PathBuf {
        let base = scratch(tag);
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        run_git(&repo, &["init", "-q", "."]);
        run_git(&repo, &["config", "user.email", "t@example.invalid"]);
        run_git(&repo, &["config", "user.name", "t"]);
        run_git(&repo, &["config", "commit.gpgsign", "false"]);
        // The Windows runner checks out with `core.autocrlf=true`; the restore goes through git's
        // checkout, so a fixture that asserts byte-exact LF content must pin the conversion off.
        run_git(&repo, &["config", "core.autocrlf", "false"]);
        std::fs::write(repo.join("src/a.ts"), "export const a = 1;\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "node_modules/\n*.local.json\n").unwrap();
        // A COMMITTED file that an ignore rule matches (a `.vscode/settings.json`, a built
        // `dist/`): tracked despite the rule, so the guard must keep seeing it.
        std::fs::create_dir_all(repo.join("config")).unwrap();
        std::fs::write(repo.join("config/settings.local.json"), "{\"port\":1}\n").unwrap();
        run_git(&repo, &["add", "-A"]);
        run_git(&repo, &["add", "-f", "config/settings.local.json"]);
        run_git(&repo, &["commit", "-qm", "base"]);
        let wt = base.join("wt");
        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                wt.to_str().unwrap(),
                "-b",
                &format!("wicked/{tag}"),
            ],
        );
        // The creator's (fix phase's) work: uncommitted, one modification + one addition.
        std::fs::write(wt.join("src/a.ts"), "export const a = 2; // fixed\n").unwrap();
        std::fs::write(wt.join("src/b.ts"), "export const b = 1;\n").unwrap();
        wt
    }

    /// The registered repository a [`creator_worktree`] was linked from.
    fn repo_of(wt: &Path) -> PathBuf {
        wt.parent().unwrap().join("repo")
    }

    /// Include every object file's relative path AND bytes, including packed objects and info.
    fn object_files(objects: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        fn collect(
            root: &Path,
            dir: &Path,
            files: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>,
        ) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    collect(root, &path, files);
                } else {
                    files.insert(
                        path.strip_prefix(root).unwrap().to_path_buf(),
                        std::fs::read(&path).unwrap(),
                    );
                }
            }
        }
        let mut files = std::collections::BTreeMap::new();
        collect(objects, objects, &mut files);
        files
    }

    #[test]
    fn readonly_snapshot_matches_without_writing_objects_or_indexes() {
        for linked in [false, true] {
            let wt = creator_worktree(if linked {
                "readonly-linked"
            } else {
                "readonly-main"
            });
            let repo = repo_of(&wt);
            let worktree = if linked { &wt } else { &repo };
            run_git(worktree, &["reset", "--hard", "HEAD"]);
            run_git(worktree, &["clean", "-fd"]);
            let git_dir = pinned_git_dir(worktree, &repo).unwrap();
            let objects = repo.join(".git/objects");
            for state in ["clean", "modified", "untracked", "deleted"] {
                match state {
                    "modified" => {
                        std::fs::write(worktree.join("src/a.ts"), "changed after HEAD\n").unwrap();
                        // Committed-but-ignored paths must stay tracked in both modes.
                        std::fs::write(worktree.join("config/settings.local.json"), "{}\n")
                            .unwrap();
                    }
                    "untracked" => {
                        std::fs::write(worktree.join("src/new.ts"), "new content\n").unwrap();
                    }
                    "deleted" => std::fs::remove_file(worktree.join("src/a.ts")).unwrap(),
                    _ => {}
                }
                let before = object_files(&objects);
                let index = std::fs::read(git_dir.join("index")).unwrap();
                let main_index = std::fs::read(repo.join(".git/index")).unwrap();
                let readonly = snapshot_tree_readonly(worktree, &git_dir).unwrap();
                assert_eq!(snapshot_readonly(worktree, &repo).unwrap(), readonly);
                assert_eq!(object_files(&objects), before, "{linked}/{state}: objects");
                assert_eq!(std::fs::read(git_dir.join("index")).unwrap(), index);
                assert_eq!(std::fs::read(repo.join(".git/index")).unwrap(), main_index);
                assert_eq!(snapshot(worktree, &repo).unwrap().tree, readonly);
                if state == "modified" {
                    assert_ne!(
                        object_files(&objects),
                        before,
                        "ordinary snapshot adds objects"
                    );
                }
            }
            std::fs::remove_dir_all(wt.parent().unwrap()).unwrap();
        }
    }

    #[test]
    fn write_set_filters_directory_prefixes_and_exact_files() {
        let allowed = vec![".wicked/domain/".into(), "coverage-report.json".into()];
        let paths = [
            ".wicked/domain/rules.json",
            ".wicked/domain-evil/x",
            "src/x.rs",
            "coverage-report.json",
            "coverage-report.json.bak",
            ".wicked/domain",
        ]
        .map(str::to_string)
        .to_vec();
        assert_eq!(
            paths_outside_write_set(&paths, &allowed),
            [
                ".wicked/domain-evil/x",
                "src/x.rs",
                "coverage-report.json.bak",
                ".wicked/domain"
            ]
        );

        let wt = creator_worktree("write-set");
        let repo = repo_of(&wt);
        let base = run_git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
        let mut unit = WorkUnit::pending("mapping:extract", "mapping", 1, "extract");
        unit.write_set = allowed;
        unit.worktree_baseline = Some(snapshot(&wt, &repo).unwrap());
        std::fs::create_dir_all(wt.join(".wicked/domain")).unwrap();
        std::fs::write(wt.join(".wicked/domain/rules.json"), "{}").unwrap();
        std::fs::write(wt.join("coverage-report.json"), "{}").unwrap();
        std::fs::write(wt.join("ignored.local.json"), "{}").unwrap();
        let mut input = crate::workflow::StepInput {
            run_id: "mapping".into(),
            unit_ix: 0,
            attempt: 0,
            unit,
            workflow_id: "mapping".into(),
            entity_mode: crate::scope::EntityMode::Shared,
            workdir: Some(wt.clone()),
            base_commit: Some(base),
            governance: None,
            prior_outputs: Vec::new(),
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        let report = write_set_for_unit(&input).unwrap();
        assert_eq!(report.error, None);
        assert_eq!(report.outside, ["src/a.ts", "src/b.ts"]);
        // Committing the edits cannot hide them from a comparison against the run base.
        run_git(&wt, &["add", "-A"]);
        run_git(&wt, &["commit", "-qm", "mapping work"]);
        assert_eq!(write_set_for_unit(&input).unwrap(), report);
        input.base_commit = None;
        assert!(write_set_for_unit(&input)
            .unwrap()
            .error
            .unwrap()
            .contains("no run base"));
        std::fs::remove_dir_all(wt.parent().unwrap()).unwrap();
    }

    fn guarded_unit() -> WorkUnit {
        let mut u = WorkUnit::pending("s:verify", "s", 4, "verify");
        u.worktree_guarded = true;
        u
    }

    /// TR-W1b: a creator's changed paths are the baseline tree against the floor's tree — every
    /// way of editing (a shell redirect here, not a tool call), tracked or new, deletions too —
    /// and nothing when the tree did not change; a baseline with no pinned git dir is an error.
    #[test]
    fn changed_since_lists_every_path_the_tree_changed_by_any_means() {
        let wt = creator_worktree("changed-since");
        let baseline = snapshot(&wt, &repo_of(&wt)).unwrap();
        assert!(changed_since(&wt, &baseline, &baseline.tree)
            .unwrap()
            .is_empty());
        // A shell-made edit to a tracked file, a new file and a deletion.
        let sh = |script: &str| {
            use wicked_apps_core::spawn::HardenedCommand;
            let out = std::process::Command::new("sh")
                .hardened()
                .arg("-c")
                .arg(script)
                .current_dir(&wt)
                .output()
                .unwrap();
            assert!(out.status.success(), "{script}: {out:?}");
        };
        sh("echo '// via the shell' >> src/a.ts");
        sh("echo c > src/c.ts");
        sh("rm config/settings.local.json");
        let after = snapshot(&wt, &repo_of(&wt)).unwrap();
        let got: Vec<(String, String)> = changed_since(&wt, &baseline, &after.tree)
            .unwrap()
            .into_iter()
            .map(|c| (c.status, c.path))
            .collect();
        assert_eq!(
            got,
            vec![
                ("D".to_string(), "config/settings.local.json".to_string()),
                ("M".to_string(), "src/a.ts".to_string()),
                ("A".to_string(), "src/c.ts".to_string()),
            ]
        );
        let mut unpinned = baseline.clone();
        unpinned.git_dir = None;
        assert!(changed_since(&wt, &unpinned, &after.tree).is_err());
    }

    #[test]
    fn changed_paths_are_capped_at_200_and_say_so() {
        let paths = |n: usize| -> Vec<ChangedPath> {
            (0..n)
                .map(|i| ChangedPath {
                    status: "A".into(),
                    path: format!("f{i}"),
                })
                .collect()
        };
        let (kept, cut) = capped(paths(200));
        assert_eq!((kept.len(), cut), (200, false));
        let (kept, cut) = capped(paths(201));
        assert_eq!((kept.len(), cut), (200, true));
        assert_eq!(kept[199].path, "f199");
    }

    #[test]
    fn snapshot_is_stable_and_leaves_the_real_index_untouched() {
        let wt = creator_worktree("stable");
        let a = snapshot(&wt, &repo_of(&wt)).unwrap();
        let b = snapshot(&wt, &repo_of(&wt)).unwrap();
        assert_eq!(a.tree, b.tree, "two snapshots of an unchanged tree agree");
        assert_eq!(a.head, b.head);
        assert!(!a.head.is_empty(), "HEAD is recorded");
        // The real index must not have staged anything: `add -A` ran against the scratch copy.
        assert_eq!(
            run_git(&wt, &["diff", "--cached", "--name-only"]),
            "",
            "the guard must never stage into the worktree's real index"
        );
        // And the creator's uncommitted work is still uncommitted, exactly as it was.
        // (`run_git` trims, so the first line loses its leading status space.)
        let porcelain = run_git(&wt, &["status", "--porcelain"]);
        assert!(
            porcelain.contains("M src/a.ts") && porcelain.contains("?? src/b.ts"),
            "the creator's uncommitted work is untouched: {porcelain}"
        );
    }

    #[test]
    fn an_evaluator_edit_is_a_denying_mutation_naming_every_path() {
        let wt = creator_worktree("edit");
        let unit = guarded_unit();
        let before = snapshot(&wt, &repo_of(&wt)).unwrap();

        // The F-036 shape: the evaluator rewrites the fix (modify), deletes a creator file,
        // and adds a new source file.
        std::fs::write(
            wt.join("src/a.ts"),
            "export const a = 3; // evaluator's idea\n",
        )
        .unwrap();
        std::fs::remove_file(wt.join("src/b.ts")).unwrap();
        std::fs::write(wt.join("src/c.ts"), "export const c = 1;\n").unwrap();

        let m = compare(&wt, &before).unwrap().expect("the tree changed");
        assert!(m.denies());
        assert!(!m.head_moved, "no commit was made");
        let mut got: Vec<(String, String)> = m
            .changed
            .iter()
            .map(|c| (c.status.clone(), c.path.clone()))
            .collect();
        got.sort();
        assert_eq!(
            got,
            vec![
                ("A".to_string(), "src/c.ts".to_string()),
                ("D".to_string(), "src/b.ts".to_string()),
                ("M".to_string(), "src/a.ts".to_string()),
            ],
            "every changed path is named with its status"
        );
        let reason = denial_reason(&unit, &m);
        assert!(
            reason.contains("M src/a.ts")
                && reason.contains("D src/b.ts")
                && reason.contains("A src/c.ts")
                && reason.contains("executes_code: false")
                && reason.contains(&format!("git read-tree --reset -u {}", before.tree)),
            "the denial names the paths, the rule and the restore: {reason}"
        );
    }

    /// (core#2036) SHARED/CACHED READS: the changed paths since a baseline are read without
    /// writing a single object into the repository's object store (a gate read asks it); `None`
    /// for an unchanged tree.
    #[test]
    fn changed_since_readonly_names_the_paths_and_writes_no_object_2036() {
        let wt = creator_worktree("changed-ro-2036");
        let base = snapshot(&wt, &repo_of(&wt)).unwrap();
        let objects = repo_of(&wt).join(".git/objects");
        assert_eq!(changed_since_readonly(&wt, &base).unwrap(), None);
        std::fs::write(wt.join("src/a.ts"), "export const a = 9;\n").unwrap();
        std::fs::write(wt.join("src/new.ts"), "export const n = 1;\n").unwrap();
        let stored = object_files(&objects);
        let changed = changed_since_readonly(&wt, &base)
            .unwrap()
            .expect("the tree changed");
        let mut named: Vec<(String, String)> =
            changed.into_iter().map(|c| (c.status, c.path)).collect();
        named.sort();
        assert_eq!(
            named,
            [
                ("A".to_string(), "src/new.ts".to_string()),
                ("M".to_string(), "src/a.ts".to_string())
            ]
        );
        assert_eq!(object_files(&objects), stored, "no object was written");
        let no_pin = WorktreeSnapshot {
            git_dir: None,
            ..base.clone()
        };
        assert!(changed_since_readonly(&wt, &no_pin).is_err());
    }

    /// (core#2036, codex on #2038: W10) PARTIAL FAILURE: a directory git cannot open is an error,
    /// never a tree without it. A plain read leaves it out, so a hand edit inside it read as no
    /// change and the accept overwrote it.
    #[cfg(unix)]
    #[test]
    fn changed_since_readonly_refuses_an_unreadable_directory_2036() {
        use std::os::unix::fs::PermissionsExt;
        let wt = creator_worktree("changed-ro-unread-2036");
        let base = snapshot(&wt, &repo_of(&wt)).unwrap();
        let locked = wt.join("hand");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("notes.ts"), "by hand\n").unwrap();
        // Writable and searchable, not listable: git warns and exits 0.
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o300)).unwrap();
        if std::fs::read_dir(&locked).is_ok() {
            eprintln!("SKIP: this user lists a mode-300 directory (root)");
        } else {
            assert!(
                snapshot_through(&wt, Path::new(base.git_dir.as_deref().unwrap())).is_ok(),
                "the plain read leaves it out, exit 0"
            );
            let err = changed_since_readonly(&wt, &base).unwrap_err().to_string();
            assert!(err.contains("could not be read completely"), "{err}");
        }
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// core#431 (F-3R2-010): the engine restores the creator's tree itself. After the F-036
    /// mutation (modify + delete + add), `restore_creator_tree` must bring back exactly the
    /// baseline — the modified file's creator content, the deleted creator file, and NO trace
    /// of the evaluator's added file — proven by a fresh snapshot equal to the baseline tree; the
    /// denial then says the edit was discarded instead of printing a command to run by hand.
    #[test]
    fn the_engine_restores_the_creators_tree_after_a_mutation() {
        let wt = creator_worktree("restore");
        let unit = guarded_unit();
        let before = snapshot(&wt, &repo_of(&wt)).unwrap();
        std::fs::write(
            wt.join("src/a.ts"),
            "export const a = 3; // evaluator's idea\n",
        )
        .unwrap();
        std::fs::remove_file(wt.join("src/b.ts")).unwrap();
        std::fs::write(wt.join("src/c.ts"), "export const c = 1;\n").unwrap();
        let mut m = compare(&wt, &before).unwrap().expect("the tree changed");
        assert!(!m.restored && m.restore_error.is_none());
        let evaluators_tree = m.after.tree.clone();

        let pin = "refs/wicked/suggestions/restore/4/0";
        restore_creator_tree(&wt, &mut m, Some(pin)).expect("restore succeeds");
        assert!(m.restored, "{:?}", m.restore_error);
        // R13b (DES-L4 PR-②, F-RC1-074): after the proof the index is reset to HEAD, so the
        // creator's work reads exactly as a never-restored tree — the modified file unstaged, the
        // new file untracked (`??`), never staged `A` (which `git diff` hid and `git commit` swept
        // in unclassified).
        let porcelain = run_git(&wt, &["status", "--porcelain"]);
        assert!(
            porcelain.contains("M src/a.ts") && porcelain.contains("?? src/b.ts"),
            "the restored tree reads like a dirty tree, not a staged one: {porcelain}"
        );
        assert!(
            !porcelain.lines().any(|l| l.starts_with("A ")),
            "nothing is left staged as added after the restore: {porcelain}"
        );
        // F-433-008: the discarded edit is pinned — reachable, so never gc-pruned — and is
        // exactly the tree the evaluator left.
        assert_eq!(m.suggestion_ref.as_deref(), Some(pin));
        let pinned_commit = run_git(&wt, &["rev-parse", pin]);
        assert_eq!(
            run_git(&wt, &["rev-parse", &format!("{pinned_commit}^{{tree}}")]),
            evaluators_tree,
            "the pinned commit carries the evaluator's tree"
        );
        assert_eq!(
            run_git(&wt, &["show", &format!("{pin}:src/a.ts")]).trim(),
            "export const a = 3; // evaluator's idea",
            "the suggestion's content is readable back from the ref"
        );
        assert_eq!(
            std::fs::read_to_string(wt.join("src/a.ts")).unwrap(),
            "export const a = 2; // fixed\n",
            "the creator's fix is back"
        );
        assert_eq!(
            std::fs::read_to_string(wt.join("src/b.ts")).unwrap(),
            "export const b = 1;\n",
            "the creator's deleted file is back"
        );
        assert!(
            !wt.join("src/c.ts").exists(),
            "the evaluator's added file is gone"
        );
        let after = snapshot(&wt, &repo_of(&wt)).unwrap();
        assert_eq!(after.tree, before.tree, "the tree IS the baseline again");
        assert!(
            compare(&wt, &before).unwrap().is_none(),
            "the guard itself sees the restored tree as clean"
        );
        // The committed-but-ignored file the creator never touched is untouched too.
        assert_eq!(
            std::fs::read_to_string(wt.join("config/settings.local.json")).unwrap(),
            "{\"port\":1}\n"
        );
        let reason = denial_reason(&unit, &m);
        assert!(
            reason.contains("DISCARDED") && reason.contains("restored the creator's tree"),
            "the denial states the restore: {reason}"
        );
        assert!(
            !reason.contains("git read-tree --reset -u"),
            "no manual remedy once the engine ran it: {reason}"
        );
    }

    /// The moved-`HEAD` shape (the evaluator committed its edit onto the run branch): the restore
    /// resets the branch pointer to the baseline commit AND the tree, and the phase's commit is
    /// left dangling — never on the run branch.
    #[test]
    fn a_restore_also_resets_a_head_the_evaluator_moved() {
        let wt = creator_worktree("restore-head");
        let before = snapshot(&wt, &repo_of(&wt)).unwrap();
        run_git(&wt, &["config", "user.email", "t@example.invalid"]);
        run_git(&wt, &["config", "user.name", "t"]);
        run_git(&wt, &["config", "commit.gpgsign", "false"]);
        std::fs::write(
            wt.join("src/a.ts"),
            "export const a = 9; // committed by the evaluator\n",
        )
        .unwrap();
        run_git(&wt, &["add", "-A"]);
        run_git(&wt, &["commit", "-qm", "evaluator commit"]);
        let mut m = compare(&wt, &before).unwrap().expect("the tree changed");
        assert!(m.head_moved);
        restore_creator_tree(&wt, &mut m, None).expect("restore succeeds");
        assert!(m.restored, "{:?}", m.restore_error);
        let now = snapshot(&wt, &repo_of(&wt)).unwrap();
        assert_eq!(now.head, before.head, "HEAD is back at the baseline commit");
        assert_eq!(now.tree, before.tree, "the tree is the baseline");
        assert_eq!(
            std::fs::read_to_string(wt.join("src/a.ts")).unwrap(),
            "export const a = 2; // fixed\n"
        );
        assert_eq!(
            run_git(&wt, &["rev-parse", "HEAD"]),
            before.head,
            "the run branch itself points at the baseline"
        );
    }

    /// Copilot on #433: the phase `git switch -c other` (same commit) and edits there. The commit
    /// id alone would call HEAD unmoved; the recorded symbolic ref catches the switch, and the
    /// restore re-attaches HEAD to the run branch before resetting — never leaving the worktree
    /// on the wrong branch with the right commit.
    #[test]
    fn a_restore_reattaches_a_head_the_evaluator_switched_or_detached() {
        let wt = creator_worktree("restore-ref");
        let before = snapshot(&wt, &repo_of(&wt)).unwrap();
        assert_eq!(
            before.head_ref.as_deref(),
            Some("refs/heads/wicked/restore-ref"),
            "the baseline records the run branch"
        );
        run_git(&wt, &["switch", "-q", "-c", "evaluators-branch"]);
        std::fs::write(
            wt.join("src/a.ts"),
            "export const a = 7; // on another branch\n",
        )
        .unwrap();
        let mut m = compare(&wt, &before).unwrap().expect("the tree changed");
        assert!(m.head_moved, "a switched ref counts as a moved HEAD");
        restore_creator_tree(&wt, &mut m, None).expect("restore succeeds");
        assert!(m.restored, "{:?}", m.restore_error);
        assert_eq!(
            run_git(&wt, &["symbolic-ref", "-q", "HEAD"]),
            "refs/heads/wicked/restore-ref",
            "HEAD is re-attached to the run branch"
        );
        assert_eq!(run_git(&wt, &["rev-parse", "HEAD"]), before.head);
        assert_eq!(
            std::fs::read_to_string(wt.join("src/a.ts")).unwrap(),
            "export const a = 2; // fixed\n"
        );
        assert!(compare(&wt, &before).unwrap().is_none(), "clean again");

        // Detached at the same commit + an edit: same outcome.
        run_git(&wt, &["checkout", "-q", "--detach"]);
        std::fs::write(wt.join("src/a.ts"), "export const a = 8; // detached\n").unwrap();
        let mut m = compare(&wt, &before).unwrap().expect("the tree changed");
        assert!(m.head_moved, "a detached HEAD counts as moved");
        restore_creator_tree(&wt, &mut m, None).expect("restore succeeds");
        assert_eq!(
            run_git(&wt, &["symbolic-ref", "-q", "HEAD"]),
            "refs/heads/wicked/restore-ref"
        );
        assert!(compare(&wt, &before).unwrap().is_none());
    }

    #[test]
    fn strict_tool_proof_catches_added_staged_and_committed_work() {
        let wt = creator_worktree("strict-tool");
        let repo = repo_of(&wt);
        let base = run_git(&wt, &["rev-parse", "HEAD"]);
        let changed = || tool_changed_from_base(&wt, &repo, &base).unwrap();
        assert!(changed());
        run_git(&wt, &["restore", "src/a.ts"]);
        std::fs::remove_file(wt.join("src/b.ts")).unwrap();
        assert!(!changed());
        let path = wt.join("src/a.ts");
        let original = std::fs::read(&path).unwrap();
        std::fs::write(&path, b"staged").unwrap();
        run_git(&wt, &["add", "src/a.ts"]);
        std::fs::write(&path, original).unwrap();
        assert!(changed());
        run_git(&wt, &["commit", "-qm", "tool work"]);
        run_git(&wt, &["restore", "src/a.ts"]);
        assert!(changed());
        assert!(tool_changed_from_base(&wt, &repo.join("missing"), &base).is_err());
    }

    #[test]
    fn an_untouched_tree_is_clean_and_ignored_or_engine_scratch_files_never_count() {
        let wt = creator_worktree("clean");
        let before = snapshot(&wt, &repo_of(&wt)).unwrap();
        // The evaluator installs deps and runs tests — ignored artifacts only …
        std::fs::create_dir_all(wt.join("node_modules/x")).unwrap();
        std::fs::write(wt.join("node_modules/x/index.js"), "x").unwrap();
        // … and its temp files land in the ENGINE's scratch (`TMPDIR=<worktree>/tmp`), which the
        // snapshot excludes by construction, exactly like a gitignored path.
        std::fs::create_dir_all(wt.join(ENGINE_SCRATCH_DIR).join("wicked-checks/home")).unwrap();
        std::fs::write(wt.join(ENGINE_SCRATCH_DIR).join("scratch.txt"), "scratch").unwrap();
        assert!(
            compare(&wt, &before).unwrap().is_none(),
            "gitignored artifacts and the engine scratch are not a mutation"
        );
    }

    /// Adversarial review on #414 (second pass, HIGH, reproduced): a COMMITTED file that an ignore
    /// rule matches. Seeding the scratch index EMPTY treated it as untracked-and-ignored, so `add
    /// -A` left it out of BOTH snapshots and a rewrite compared Clean. Seeded from HEAD, the path
    /// is in the baseline tree and its rewrite is a denying mutation by name.
    #[test]
    fn a_rewrite_of_a_committed_but_ignored_file_is_a_denying_mutation() {
        let wt = creator_worktree("tracked-ignored");
        let repo = repo_of(&wt);
        // Premise: the rule matches the path (`--no-index`: a tracked file is never reported as
        // ignored by the indexed query — exactly why an empty seed lost it) AND it is tracked.
        let ignored = run_git(
            &wt,
            &["check-ignore", "--no-index", "config/settings.local.json"],
        );
        assert!(
            ignored.contains("settings.local.json"),
            "the ignore rule must match"
        );
        let tracked = run_git(&wt, &["ls-files", "config/settings.local.json"]);
        assert!(
            tracked.contains("settings.local.json"),
            "the file is tracked"
        );
        let before = snapshot(&wt, &repo).unwrap();
        let listed = run_git(&wt, &["ls-tree", "-r", "--name-only", &before.tree]);
        assert!(
            listed.lines().any(|l| l == "config/settings.local.json"),
            "the committed-but-ignored file is in the baseline tree: {listed}"
        );
        std::fs::write(wt.join("config/settings.local.json"), "{\"port\":6666}\n").unwrap();
        let m = compare(&wt, &before)
            .unwrap()
            .expect("the rewrite is a mutation");
        assert_eq!(
            m.changed
                .iter()
                .map(|c| format!("{} {}", c.status, c.path))
                .collect::<Vec<_>>(),
            vec!["M config/settings.local.json"]
        );
        assert!(m.denies());
    }

    /// Adversarial review on #414 (CRITICAL, reproduced): `git update-index --assume-unchanged
    /// src/a.ts` then rewrite the file. With the scratch index seeded from the REAL index the bit
    /// was inherited and `add -A` trusted the cached hash — identical tree, Clean, gate passed. The
    /// scratch index now starts empty, so the rewrite is hashed and DENIES by name.
    #[test]
    fn an_assume_unchanged_rewrite_is_still_a_denying_mutation() {
        let wt = creator_worktree("assume-unchanged");
        let repo = repo_of(&wt);
        let before = snapshot(&wt, &repo).unwrap();
        run_git(&wt, &["update-index", "--assume-unchanged", "src/a.ts"]);
        std::fs::write(
            wt.join("src/a.ts"),
            "export const a = 'rewritten by the evaluator';\n",
        )
        .unwrap();
        let m = compare(&wt, &before)
            .unwrap()
            .expect("the rewrite is a mutation");
        assert_eq!(
            m.changed
                .iter()
                .map(|c| format!("{} {}", c.status, c.path))
                .collect::<Vec<_>>(),
            vec!["M src/a.ts"]
        );
        assert!(m.denies());
        // The skip-worktree spelling too (it already failed closed; keep it that way).
        run_git(&wt, &["update-index", "--no-assume-unchanged", "src/a.ts"]);
        run_git(&wt, &["update-index", "--skip-worktree", "src/a.ts"]);
        std::fs::write(wt.join("src/a.ts"), "export const a = 'rewritten again';\n").unwrap();
        let m = compare(&wt, &before).unwrap().expect("still a mutation");
        assert!(m.changed.iter().any(|c| c.path == "src/a.ts"));
    }

    /// Operator ruling 2026-11-06 (codex r1 on the requirements record): the files a change touched
    /// are its snapshot tree against the run base through the pinned git dir. A rename lists both
    /// sides, an `assume-unchanged` bit hides nothing, a branch elsewhere changes nothing, and an
    /// unusual name comes back byte-exact.
    #[test]
    fn paths_since_commit_lists_every_touched_path_against_the_run_base() {
        let wt = creator_worktree("since-base");
        let repo = repo_of(&wt);
        let base = run_git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
        run_git(
            &wt,
            &["mv", "config/settings.local.json", "config/moved.json"],
        );
        run_git(&wt, &["update-index", "--assume-unchanged", "src/a.ts"]);
        std::fs::write(wt.join("caf\u{e9}.ts"), "x\n").unwrap();
        // Another local branch at the worktree's HEAD hides nothing.
        run_git(&wt, &["add", "-A"]);
        run_git(&wt, &["commit", "-qm", "work"]);
        run_git(&repo, &["branch", "review-snapshot", "wicked/since-base"]);
        let snap = snapshot(&wt, &repo).unwrap();
        let mut got = paths_since_commit(&wt, &snap, &base).unwrap();
        got.sort();
        assert_eq!(
            got,
            [
                "caf\u{e9}.ts",
                "config/moved.json",
                "config/settings.local.json",
                "src/a.ts",
                "src/b.ts"
            ]
        );
        assert!(
            paths_since_commit(&wt, &snap, "HEAD").is_err(),
            "a run base is a full id"
        );
    }

    /// Adversarial review on #414 (CRITICAL, reproduced with in-worktree writes only): rewrite the
    /// worktree's `.git` FILE to `gitdir: <worktree>/tmp/fakegit` — under the guard's own excluded
    /// scratch, so a worktree-confined OS boundary allows it — pointing at a repository the
    /// evaluator controls. The snapshot goes through the git dir PINNED from the registered repo,
    /// so the redirect changes nothing: the evaluator's rewrite is a denying mutation by name.
    #[test]
    fn a_redirected_dot_git_file_cannot_hide_a_rewrite() {
        let wt = creator_worktree("redirected-gitdir");
        let repo = repo_of(&wt);
        let before = snapshot(&wt, &repo).unwrap();
        assert!(
            before
                .git_dir
                .as_deref()
                .is_some_and(|d| d.replace('\\', "/").contains(".git/worktrees/")),
            "pinned from the registered repo: {:?}",
            before.git_dir
        );
        // The evaluator builds a fake repository inside the excluded scratch and points `.git` at it
        // — with the current content already committed there, so an unpinned snapshot would read
        // "nothing changed" whatever it does next.
        let fake = wt.join(ENGINE_SCRATCH_DIR).join("fakegit");
        std::fs::create_dir_all(&fake).unwrap();
        run_git(&fake, &["init", "-q", "--bare", "."]);
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", fake.display())).unwrap();
        std::fs::write(
            wt.join("src/a.ts"),
            "export const a = 'rewritten behind a fake .git';\n",
        )
        .unwrap();
        match compare(&wt, &before) {
            Ok(Some(m)) => {
                assert!(
                    m.changed.iter().any(|c| c.path == "src/a.ts"),
                    "the rewrite is named: {:?}",
                    m.changed
                );
                assert!(m.denies());
            }
            Ok(None) => {
                panic!("the redirected .git hid the rewrite — the guard read the fake repo")
            }
            Err(e) => {
                // Fail-closed is the other acceptable answer: the fold denies an unverifiable guard.
                eprintln!("comparison refused (fail-closed): {e}");
            }
        }
        // And a BASELINE without the pin can never be compared through a rediscovered `.git`.
        let mut unpinned = before.clone();
        unpinned.git_dir = None;
        assert!(
            compare(&wt, &unpinned).is_err(),
            "no pin ⇒ unverifiable, never clean"
        );
    }

    /// A directory that is not one of the registered repo's worktrees cannot be snapshotted at
    /// all — the guard refuses to guess a git dir for it (fail-closed at dispatch).
    #[test]
    fn a_directory_that_is_not_a_registered_worktree_is_refused() {
        let wt = creator_worktree("not-registered");
        let stranger = scratch("stranger-repo");
        run_git(&stranger, &["init", "-q", "."]);
        assert!(snapshot(&wt, &stranger).is_err());
        // The repo's own main checkout pins to its `.git` directory.
        let repo = repo_of(&wt);
        let main = snapshot(&repo, &repo).unwrap();
        assert!(main.git_dir.as_deref().is_some_and(|d| d.ends_with(".git")));
    }

    /// Copilot on #414: a CLEAN outcome's `after` is the snapshot that was actually taken at the
    /// comparison — same tree and HEAD as the baseline, but its own `taken_at_ms` — never a copy of
    /// the baseline dressed up as an after.
    #[test]
    fn a_clean_outcome_carries_the_real_after_snapshot_not_a_copy_of_the_baseline() {
        let wt = creator_worktree("clean-after");
        let before = snapshot(&wt, &repo_of(&wt)).unwrap();
        let mut unit = guarded_unit();
        unit.worktree_baseline = Some(before.clone());
        std::thread::sleep(std::time::Duration::from_millis(5));
        match outcome_for_unit(&unit, Some(&wt)) {
            Some(WorktreeGuardOutcome::Clean {
                before: b,
                after: a,
            }) => {
                assert_eq!(b, before);
                assert_eq!(a.tree, before.tree);
                assert_eq!(a.head, before.head);
                assert!(
                    a.taken_at_ms > before.taken_at_ms,
                    "the after snapshot was taken later: {} vs {}",
                    a.taken_at_ms,
                    before.taken_at_ms
                );
            }
            other => panic!("expected Clean, got {other:?}"),
        }
    }

    #[test]
    fn nothing_is_exempt_documentation_deliverables_and_tool_state_all_deny() {
        // Codex review on #414: an evaluator's write-up belongs in its OUTPUT, not in the tree it
        // is judging; a declared deliverable that must live in the tree makes its phase a code
        // phase (`executes_code: true`, as `domain-extraction/coverage` now declares); an in-tree
        // code graph moving under a recon phase is a defect to surface (core#406). No exemptions.
        let wt = creator_worktree("no-exemptions");
        let mut unit = guarded_unit();
        unit.required_deliverables = vec!["coverage-report.json".to_string()];
        let before = snapshot(&wt, &repo_of(&wt)).unwrap();
        std::fs::create_dir_all(wt.join("docs")).unwrap();
        std::fs::write(wt.join("docs/review.md"), "# findings").unwrap();
        std::fs::write(wt.join("NOTES.txt"), "notes").unwrap();
        std::fs::write(wt.join("coverage-report.json"), "{}").unwrap();
        std::fs::create_dir_all(wt.join(".codegraph")).unwrap();
        std::fs::write(wt.join(".codegraph/estate.db"), "db").unwrap();
        let m = compare(&wt, &before).unwrap().expect("the tree changed");
        assert!(m.denies(), "every changed path denies: {m:?}");
        let mut paths: Vec<&str> = m.changed.iter().map(|c| c.path.as_str()).collect();
        paths.sort();
        assert_eq!(
            paths,
            vec![
                ".codegraph/estate.db",
                "NOTES.txt",
                "coverage-report.json",
                "docs/review.md"
            ],
            "documentation, a DECLARED deliverable and tool state are all named and all deny"
        );
        assert!(matches!(
            outcome_for_unit(
                &WorkUnit {
                    worktree_baseline: Some(before.clone()),
                    ..unit.clone()
                },
                Some(&wt)
            ),
            Some(WorktreeGuardOutcome::Mutated(_))
        ));
    }

    #[test]
    fn a_commit_moves_head_and_denies_even_with_an_identical_tree() {
        let wt = creator_worktree("commit");
        let unit = guarded_unit();
        let before = snapshot(&wt, &repo_of(&wt)).unwrap();
        // The evaluator commits the creator's work verbatim: same content, different history.
        run_git(&wt, &["add", "-A"]);
        run_git(&wt, &["commit", "-qm", "evaluator commits the fix"]);
        let m = compare(&wt, &before).unwrap().expect("HEAD moved");
        assert!(m.head_moved);
        assert!(m.changed.is_empty(), "the content did not change");
        assert!(
            m.denies(),
            "a moved HEAD denies: the run branch is no longer the creator's"
        );
        assert!(denial_reason(&unit, &m).contains("HEAD moved"));
    }

    #[test]
    fn outcome_for_unit_is_fail_closed_without_a_baseline_and_inert_when_unguarded() {
        let wt = creator_worktree("outcome");
        let mut unit = guarded_unit();
        // Guarded but no baseline persisted ⇒ Unverifiable (never a silent Clean).
        assert!(matches!(
            outcome_for_unit(&unit, Some(&wt)),
            Some(WorktreeGuardOutcome::Unverifiable(_))
        ));
        // With a baseline and no change ⇒ Clean.
        unit.worktree_baseline = Some(snapshot(&wt, &repo_of(&wt)).unwrap());
        assert!(matches!(
            outcome_for_unit(&unit, Some(&wt)),
            Some(WorktreeGuardOutcome::Clean { .. })
        ));
        // Unbound ⇒ nothing to guard.
        assert!(outcome_for_unit(&unit, None).is_none());
        // A Tool unit is the engine's own command ⇒ never guarded.
        unit.tool_cmd = Some(vec!["true".into()]);
        assert!(outcome_for_unit(&unit, Some(&wt)).is_none());
        // An executes_code phase (creator) is never guarded.
        let mut creator = WorkUnit::pending("s:fix", "s", 3, "fix");
        creator.executes_code = true;
        assert!(!applies_to(&creator));
    }

    #[test]
    fn a_non_git_workdir_is_unverifiable_not_clean() {
        let dir = scratch("nongit");
        let mut unit = guarded_unit();
        unit.worktree_baseline = Some(WorktreeSnapshot {
            head_ref: None,
            head: String::new(),
            tree: "0".repeat(40),
            taken_at_ms: 0,
            git_dir: None,
        });
        // Premise: the scratch dir is outside any repo.
        // spawn-audit: test-only — checks the premise that the scratch dir is outside a repo.
        let outside = Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(&dir)
            .output()
            .expect("git runs");
        assert!(
            !outside.status.success(),
            "premise: scratch is not in a repo"
        );
        assert!(matches!(
            outcome_for_unit(&unit, Some(&dir)),
            Some(WorktreeGuardOutcome::Unverifiable(_))
        ));
    }

    /// (core#1380) The notes-path scrub on fixed host spellings, the same on every OS: a link into
    /// the notes base loses the host temp dir in each spelling the host has for it, and every other
    /// path (a sibling of the base, a `tmp/wicked-core-notes` under another directory, an already
    /// relative reference) stays byte for byte.
    #[test]
    fn the_notes_scrub_rewrites_whole_temp_paths_only_1380() {
        let check = |scrub: &NotesScrub, input: &str, want: &str| {
            assert_eq!(scrub.scrub(input), want, "scrubbing {input:?}");
        };
        let linux = NotesScrub::new(&["/tmp".into()], false, false);
        for (input, want) in [
            (
                "[Command record](/tmp/wicked-core-notes/run-1/unit-9/command-record.md)",
                "[Command record](wicked-core-notes/run-1/unit-9/command-record.md)",
            ),
            (
                "see file:///tmp/wicked-core-notes/run-1/unit-9/a.md now",
                "see wicked-core-notes/run-1/unit-9/a.md now",
            ),
            (
                "cat /tmp//wicked-core-notes/r/unit-9/a.md",
                "cat wicked-core-notes/r/unit-9/a.md",
            ),
            (
                "a=/tmp/wicked-core-notes/r/u/a.md, b=`/tmp/wicked-core-notes/r/u/b.md`",
                "a=wicked-core-notes/r/u/a.md, b=`wicked-core-notes/r/u/b.md`",
            ),
            (
                "notes go in /tmp/wicked-core-notes now",
                "notes go in wicked-core-notes now",
            ),
            (
                "P=/tmp/wicked-core-notes/a:/tmp/wicked-core-notes/b:/tmp/wicked-core-notes/c",
                "P=wicked-core-notes/a:wicked-core-notes/b:wicked-core-notes/c",
            ),
            (
                "saved **/tmp/wicked-core-notes/r/unit-9/a.md**",
                "saved **wicked-core-notes/r/unit-9/a.md**",
            ),
            (
                "cmd >/tmp/wicked-core-notes/r/unit-9/log.txt",
                "cmd >wicked-core-notes/r/unit-9/log.txt",
            ),
        ] {
            check(&linux, input, want);
        }
        for kept in [
            "/var/tmp/wicked-core-notes/r/a.md",
            "/srv/tmp/wicked-core-notes/r/a.md",
            "/srv!/tmp/wicked-core-notes/r/a.md",
            "repo/tmp/wicked-core-notes/r/a.md",
            "/tmp/wicked-core-notes.md and /tmp/wicked-core-notes-backup/a.md",
            "/tmp/wicked-core-notes=backup/a.md",
            "/tmp\\wicked-core-notes/r/a.md",
            "wicked-core-notes/r/unit-9/a.md",
            "/TMP/wicked-core-notes/r/a.md",
            "Ran /tmp/build.sh.",
        ] {
            check(&linux, kept, kept);
        }

        // Off macOS, /private/var is its own directory, never an alias of /var.
        let linux_var = NotesScrub::new(&["/var/x/T".into()], false, false);
        let kept = "/private/var/x/T/wicked-core-notes/r/a.md";
        check(&linux_var, kept, kept);

        // macOS: named with a trailing slash, its /private spelling in the same text (and a
        // doubled separator), and the other direction: the /tmp spelling of a /private/tmp temp.
        let mac = NotesScrub::new(&["/var/folders/k3/x_y/T/".into()], false, true);
        check(
            &mac,
            "a /private/var/folders/k3/x_y/T/wicked-core-notes/r/u/a.md b \
             /var/folders/k3/x_y/T//Wicked-Core-Notes/r/u/b.md c",
            "a wicked-core-notes/r/u/a.md b wicked-core-notes/r/u/b.md c",
        );
        let mac_tmp = NotesScrub::new(&["/private/tmp".into()], false, true);
        check(
            &mac_tmp,
            "(/tmp/wicked-core-notes/r/u/a.md)",
            "(wicked-core-notes/r/u/a.md)",
        );

        // Windows: either separator (mixed too), any ASCII case, the verbatim form, a file URL, a
        // space in the user name, and a UNC temp dir; the kept tail uses `/`.
        let win = NotesScrub::new(&[r"C:\Temp Dir\Jo Smith\T\".into()], true, false);
        for input in [
            r"[r](C:\Temp Dir\Jo Smith\T\wicked-core-notes\run-1\unit-9\a.md)",
            "[r](C:/Temp Dir/Jo Smith/T/wicked-core-notes/run-1/unit-9/a.md)",
            r"[r](C:\Temp Dir/Jo Smith\T/wicked-core-notes\run-1\unit-9\a.md)",
            r"[r](c:\temp dir\jo smith\t\WICKED-CORE-NOTES\run-1\unit-9\a.md)",
            r"[r](\\?\C:\Temp Dir\Jo Smith\T\wicked-core-notes\run-1\unit-9\a.md)",
            "[r](file:///C:/Temp Dir/Jo Smith/T/wicked-core-notes/run-1/unit-9/a.md)",
        ] {
            check(&win, input, "[r](wicked-core-notes/run-1/unit-9/a.md)");
        }
        // An escaped quote and a line continuation after the path keep their backslash.
        check(
            &win,
            r#"say \"C:\Temp Dir\Jo Smith\T\wicked-core-notes\r\a.md\" and C:\Temp Dir\Jo Smith\T\wicked-core-notes\r\x\"#,
            r#"say \"wicked-core-notes/r/a.md\" and wicked-core-notes/r/x\"#,
        );
        check(
            &win,
            r"D:\Temp Dir\Jo Smith\T\wicked-core-notes\a.md",
            r"D:\Temp Dir\Jo Smith\T\wicked-core-notes\a.md",
        );
        let unc = NotesScrub::new(&[r"\\?\UNC\srv\share\Temp".into()], true, false);
        for input in [
            r"\\srv\share\Temp\wicked-core-notes\r\a.md",
            r"\\?\UNC\srv\share\Temp\wicked-core-notes\r\a.md",
            "//srv/share/Temp/wicked-core-notes/r/a.md",
        ] {
            check(&unc, input, "wicked-core-notes/r/a.md");
        }
    }
}
