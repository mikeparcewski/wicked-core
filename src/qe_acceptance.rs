//! (QE-IN-APP-WORKFLOWS, operator ruling 2026-10-10) The BINDING QE acceptance decision.
//!
//! A run whose contract requires `qe_acceptance` launches with a provisional decision
//! (`basis: plan`, always `required`: a plan has no diff, so it cannot waive) or the operator's
//! (`basis: operator`: an explicit skip with a reason, or a force). When the run's QE phase — its
//! code-verifying unit (`repo_checks_floor`: `verified_evidence` with an `executes_code` creator
//! before it) — dispatches, the engine scores the run's ACTUAL diff (base commit .. the tree the
//! unit starts on) through the one scorer, `review_scale::assess`, with the history of the
//! touched paths, and decides: `waived` only when `review_scale::qe_waivable` holds (every
//! dimension in its lowest band), else `required`. The decision is persisted on the session's
//! contract, published (`qeAcceptanceDecided`), stamped on the unit (its prompt says whether to
//! run garden's acceptance pipeline) and carried on every later receipt.
//!
//! A waiver covers the tree it scored and nothing after it: a creator unit dispatched after a
//! waiver revokes it (`required`), and the QE phase re-scores at its next dispatch; a QE dispatch
//! that carries a floor fix (a seat changes the tree after the score) is `required`. Anything that
//! cannot be read — no repo, no base, no snapshot, a git failure, no current graph — is
//! `required` with the reason (fail-closed). An operator decision is never re-scored.

use std::collections::BTreeSet;
use std::path::Path;

use crate::assurance::{self as a, QeAcceptance};
use crate::domain::{AgentSession, WorkUnit};
use crate::review_scale::{self as rs, ChangeSignals, Graph};

/// (wicked-crew#951) The variable that hands the QE unit its run's QE ledger root — the one
/// wicked-ledger's `resolveLedgerRoot` (>= 0.6.0), garden's QE runner and crew's acceptance
/// reader all honour (an absolute value IS the root).
pub(crate) const LEDGER_DIR_ENV: &str = "WICKED_QE_LEDGER_DIR";

/// (core#1009) The variable garden's QE pipeline resolves wicked-ledger through first
/// (`scripts/qe/lib/ledger-pkg.mjs`). On the host floor the daemon's own environment carries it:
/// crew exports its bundled package dir there (crew#951) and the worker inherits it. The container
/// floor passes a seat only what the carrier sets explicitly, and a host package dir means nothing
/// inside the seat, so a container seat's QE unit is handed [`SEAT_LEDGER_PKG_DIR`] instead.
pub(crate) const LEDGER_PKG_ENV: &str = "WICKED_LEDGER_PKG_DIR";

/// (core#1009) The wicked-ledger package every seat image carries
/// (`containers/seats/seat.Dockerfile`, installed with `--prefix /opt/wicked-ledger`). It is under
/// `/opt`, which the seat's landrun policy admits read-only, and its SQLite addon is built for the
/// image.
pub(crate) const SEAT_LEDGER_PKG_DIR: &str = "/opt/wicked-ledger/node_modules/wicked-ledger";

/// The ledger dirname under the run's evidence root — the wire contract's own name, so the run's
/// ledger reads like any repo's (`<base>/.wicked-qe`).
pub(crate) const LEDGER_DIRNAME: &str = ".wicked-qe";

/// (wicked-crew#951) The run's QE LEDGER ROOT: `<session.evidence_root>/.wicked-qe`. The evidence
/// root is minted per repo-bound run by the launcher OUTSIDE every worktree and state home, so a
/// verdict recorded here is never in the tree the worktree guard protects (which discarded it,
/// with the PASS, when the QE seat wrote `<worktree>/.wicked-qe`), never swept into the PR, and
/// is exactly where crew's acceptance check reads this run's verdict. `None` for a run without an
/// evidence root (the QE seat then gets no root and its verdict cannot satisfy delivery).
pub(crate) fn ledger_root(session: &AgentSession) -> Option<std::path::PathBuf> {
    session
        .evidence_root
        .as_deref()
        .filter(|r| !r.trim().is_empty())
        .map(|r| Path::new(r).join(LEDGER_DIRNAME))
}

/// Create the run's QE ledger root at dispatch and VOUCH for it before any boundary is widened by
/// it: a plain directory directly under the run's evidence root — never a planted link or a path
/// that resolves elsewhere (the walkthrough proof root's rule; codex r1 on core#878). `None` for a
/// run without an evidence root; `Some(Err(why))` when the root cannot be created or vouched for
/// (the unit then runs without one, and its verdict cannot satisfy delivery — fail closed).
pub(crate) fn mint_ledger_root(
    session: &AgentSession,
) -> Option<Result<std::path::PathBuf, String>> {
    let dir = ledger_root(session)?;
    Some(vouch_ledger_root(&dir).map(|()| dir))
}

fn vouch_ledger_root(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("it could not be created: {e}"))?;
    let meta = std::fs::symlink_metadata(dir).map_err(|e| format!("it could not be read: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err("it is not a plain directory (a link or a file is in its place)".to_string());
    }
    let parent = dir
        .parent()
        .ok_or_else(|| "it has no parent directory".to_string())?;
    let real = std::fs::canonicalize(dir).map_err(|e| format!("it could not be resolved: {e}"))?;
    let real_parent = std::fs::canonicalize(parent)
        .map_err(|e| format!("its evidence root could not be resolved: {e}"))?;
    if real != real_parent.join(LEDGER_DIRNAME) {
        return Err(format!(
            "it resolves to {}, outside the run's evidence root",
            real.display()
        ));
    }
    Ok(())
}

/// (wicked-core#881) The run's QE unit carrying its QE ledger root — the ONE predicate behind its
/// deliverable-roots posture, its own-roots-only boundary and its seat's read-only argv lever. A
/// floor-fix creator cloned from it is no longer the QE unit (`repo_checks_floor` cleared).
pub(crate) fn carries_ledger_root(unit: &WorkUnit) -> bool {
    is_qe_unit(unit) && unit.qe_ledger_root.is_some()
}

/// The worker variable a unit carrying a QE ledger root is handed (both carriers stamp it beside
/// the run markers); empty for every other unit.
/// (DES-QE-EVERY-SEAT) …and the engine's reviewer turn alone also gets its nonce
/// ([`review::REVIEW_SESSION_ENV`]).
/// (core#2109) …and [`ACCEPTANCE_CASES_ENV`]: `1` for the executor attempt whose acceptance pass
/// will run, `0` for every other unit carrying the root (stamped, so a value the daemon inherited
/// never reaches a seat).
pub(crate) fn ledger_env(unit: &WorkUnit) -> Vec<(String, String)> {
    ledger_env_on(unit, acceptance_host)
}

/// [`ledger_env`] with this host's answer to "does the acceptance pass run here" as `host`.
pub(crate) fn ledger_env_on(unit: &WorkUnit, host: impl FnOnce() -> bool) -> Vec<(String, String)> {
    let Some(root) = unit.qe_ledger_root.as_ref() else {
        return Vec::new();
    };
    let mut env = vec![(LEDGER_DIR_ENV.to_string(), root.clone())];
    if let Some(nonce) = unit.qe_review_session.as_ref() {
        env.push((review::REVIEW_SESSION_ENV.to_string(), nonce.clone()));
    }
    // The pass runs in `review::run` (which `applies` gates, the reviewer turn never applies, and
    // which returns before it with no reviewer seat), on a guarded checkout through the pinned
    // git dir (cli_runner's `floor_acceptance`).
    let runs = review::applies(unit)
        && !unit.qe_reviewer_seats.is_empty()
        && unit
            .worktree_baseline
            .as_ref()
            .is_some_and(|b| b.git_dir.is_some())
        && host();
    env.push((
        ACCEPTANCE_CASES_ENV.to_string(),
        if runs { "1" } else { "0" }.to_string(),
    ));
    env
}

/// (core#2109, garden#1684) The engine capability marker garden's QE skills gate every
/// acceptance-case rule on: `1` only for the executor attempt whose acceptance pass will run.
/// Otherwise the executor declares no cases and QE runs as before.
pub(crate) const ACCEPTANCE_CASES_ENV: &str = "WICKED_QE_ACCEPTANCE_CASES";

/// Whether this engine host runs the acceptance pass: a unix host whose floor runner is not the
/// host sandbox, with the daemon's cluster configured.
fn acceptance_host() -> bool {
    acceptance_host_on(cfg!(unix), crate::checks_container::mode(), || {
        crate::k8s::engine_home().is_some_and(|h| crate::k8s::kube_for(&h).is_ok())
    })
}

/// [`acceptance_host`] on its inputs: the host's family, the floor runner mode, and the cluster.
pub(crate) fn acceptance_host_on(
    unix: bool,
    mode: Result<crate::checks_container::Mode, String>,
    cluster: impl FnOnce() -> bool,
) -> bool {
    use crate::checks_container::Mode;
    unix && matches!(mode, Ok(Mode::Auto | Mode::Container)) && cluster()
}

/// [`ledger_env`] as the unit's carrier stamps it. A unit that runs in a CONTAINER seat
/// (`container_seat`) and carries a QE ledger root is also handed [`LEDGER_PKG_ENV`] naming the
/// seat image's own wicked-ledger ([`SEAT_LEDGER_PKG_DIR`], core#1009). Without it, the QE unit
/// could not resolve the package and every app-change run on the container floor failed QE
/// registration. A host-floor unit gets [`ledger_env`] unchanged: it inherits the daemon's own value.
pub(crate) fn seat_ledger_env(unit: &WorkUnit, container_seat: bool) -> Vec<(String, String)> {
    let mut env = ledger_env(unit);
    if container_seat && !env.is_empty() {
        env.push((LEDGER_PKG_ENV.to_string(), SEAT_LEDGER_PKG_DIR.to_string()));
    }
    env
}

/// At most this many touched paths have their history read (each is one `git rev-list`).
const HISTORY_PATH_CAP: usize = 50;

/// The QE phase of a run: its code-verifying unit.
pub(crate) fn is_qe_unit(unit: &WorkUnit) -> bool {
    unit.repo_checks_floor && unit.tool_cmd.is_none()
}

/// A unit that may change the tree a waiver scored: every creator, whatever its executor or its
/// `executes_code` (a `produce` creator writes too, and so does a creator Tool step), and every
/// `executes_code` unit whatever its role (a neutral cutover) — except the deliver step, which
/// ships the tree and changes nothing the waiver covered.
fn may_change_the_tree(unit: &WorkUnit) -> bool {
    (unit.role == crate::workflow::PhaseRole::Creator || unit.executes_code)
        && !crate::deliver_lift::is_deliver_unit(unit)
}

/// (core#782) The QE unit's dispatch carries a FLOOR FIX: a seat changes the tree after this
/// dispatch scores it, so the scored tree is not the one that will be verified and delivered.
fn floor_fix_pending(unit: &WorkUnit) -> bool {
    unit.repo_checks
        .as_ref()
        .and_then(|r| r.requested_rerun.as_ref())
        .is_some_and(|r| r.fix.is_some())
}

/// What a dispatch did to the run's decision, for the caller to persist and publish.
pub(crate) enum Dispatched {
    /// Nothing changed.
    Unchanged,
    /// The run's decision is now this (persist it on the session and publish it).
    Decided(QeAcceptance),
}

/// The decision a dispatch of `unit` makes, from the session as persisted. `tree` is the tree the
/// unit starts on (its dispatch baseline) and `git_dir` the registered repo's pinned git dir;
/// `repo_root` is the registered repo, whose code graph is read at the run's base commit.
#[cfg(test)]
pub(crate) fn on_dispatch(
    session: &AgentSession,
    unit: &WorkUnit,
    repo_root: Option<&Path>,
    graph_key: Option<&crate::code_graph::GraphId>,
    baseline: Option<(&str, &Path)>,
) -> Dispatched {
    on_dispatch_with(session, unit, repo_root, graph_key, baseline, None)
}

/// The diff score [`on_dispatch`] would compute for `session`'s QE unit `ord` on `baseline`
/// (`tree`, pinned `git_dir`) — the code-graph and git reads, run ahead on the dispatch probe
/// thread (core#1390). It depends only on these inputs and the run's base commit.
pub(crate) fn score_ahead(
    session: &AgentSession,
    ord: u32,
    repo_root: Option<&Path>,
    graph_key: Option<&crate::code_graph::GraphId>,
    baseline: Option<(&str, &Path)>,
) -> QeAcceptance {
    decide(session, ord, repo_root, graph_key, baseline)
}

/// [`on_dispatch`] with a score already computed by [`score_ahead`] on the same inputs; `None`
/// computes it here.
pub(crate) fn on_dispatch_with(
    session: &AgentSession,
    unit: &WorkUnit,
    repo_root: Option<&Path>,
    graph_key: Option<&crate::code_graph::GraphId>,
    baseline: Option<(&str, &Path)>,
    scored: Option<QeAcceptance>,
) -> Dispatched {
    let Some(current) = session.assurance.qe.as_ref() else {
        return Dispatched::Unchanged;
    };
    // An operator's decision, or an Apps publish's forced one, is never re-scored.
    if current.fixed() {
        return Dispatched::Unchanged;
    }
    if may_change_the_tree(unit) && current.status == a::QE_WAIVED {
        return Dispatched::Decided(QeAcceptance {
            status: a::QE_REQUIRED.to_string(),
            basis: a::QE_BASIS_DIFF.to_string(),
            reason: format!(
                "required: creator unit {} runs after the waiver at unit {}, and a waiver covers \
                 only the tree it scored ({})",
                unit.ord,
                current.ord.map_or("?".to_string(), |o| o.to_string()),
                current.reason
            ),
            ord: Some(unit.ord),
            ..current.clone()
        });
    }
    if !is_qe_unit(unit) {
        return Dispatched::Unchanged;
    }
    // (F23) A redo of the QE check keeps the decision it redoes: a required QE step whose reviewer
    // gave no verdict on this tree is not re-scored into a waiver by its redo; only the new
    // reviewer's bound PASS counts it.
    if current.required() && review::redos_on(unit, baseline.map(|(t, _)| t)) > 0 {
        return Dispatched::Unchanged;
    }
    let decided = if floor_fix_pending(unit) {
        QeAcceptance {
            status: a::QE_REQUIRED.to_string(),
            basis: a::QE_BASIS_DIFF.to_string(),
            score: None,
            threshold: rs::THRESHOLDS.qe_waiver_max_score,
            reason:
                "required: a floor fix changes the tree after this dispatch, so no score of it \
                     can waive the tree that will be delivered"
                    .to_string(),
            reasons: Vec::new(),
            ord: Some(unit.ord),
            tree: None,
        }
    } else {
        match scored {
            Some(d) => d,
            None => decide(session, unit.ord, repo_root, graph_key, baseline),
        }
    };
    if decided == *current {
        Dispatched::Unchanged
    } else {
        Dispatched::Decided(decided)
    }
}

/// Score the run's diff and decide, against the run repo's code graph at the base. Every
/// unreadable input is `required` with its reason.
fn decide(
    session: &AgentSession,
    ord: u32,
    repo_root: Option<&Path>,
    graph_key: Option<&crate::code_graph::GraphId>,
    baseline: Option<(&str, &Path)>,
) -> QeAcceptance {
    decide_with(session, ord, repo_root, baseline, |signals, root, base| {
        graph_assess(signals, root, base, graph_key)
    })
}

/// Score `signals` against the run repo's code graph (`graph_key`) at `base`: the one scorer, with
/// an unindexed or unopenable graph read as unavailable (fail-closed in `assess`).
fn graph_assess(
    signals: &ChangeSignals,
    root: &Path,
    base: &str,
    graph_key: Option<&crate::code_graph::GraphId>,
) -> rs::Assessment {
    match graph_key.and_then(crate::code_graph::existing_code_graph) {
        None => rs::assess(
            signals,
            Graph::Unavailable(format!("no code graph is indexed for {}", root.display())),
            None,
        ),
        Some(db) => match wicked_apps_core::open_graph_ro(&db.to_string_lossy()) {
            Ok(store) => rs::assess(
                signals,
                Graph::Ready {
                    store: &store,
                    base_commit: base,
                },
                None,
            ),
            Err(e) => rs::assess(
                signals,
                Graph::Unavailable(format!("the code graph could not be opened: {e}")),
                None,
            ),
        },
    }
}

/// The run's diff signals from `base` to `tree` exactly as the QE decision reads them: the diff,
/// the touched paths' history and their whole files.
pub(crate) fn diff_signals(
    root: &Path,
    git_dir: &Path,
    base: &str,
    tree: &str,
) -> Result<ChangeSignals, String> {
    let diff = run_diff(root, git_dir, base, tree)
        .map_err(|e| format!("the run's diff could not be read: {e}"))?;
    let mut signals = rs::signals_from_diff(&diff);
    with_history(&mut signals, root, git_dir, base);
    with_whole_files(&mut signals, root, git_dir, base, tree);
    Ok(signals)
}

/// (core#1709) The score the QE decision gives a diff it read ([`diff_signals`]) against the run
/// repo's graph (`graph_key`, at `base`; `root` names the repo in a reason), and whether the
/// change is destructive: a power checkpoint's re-score before the hand-off reads the same
/// evidence acceptance does.
pub(crate) fn diff_assessment(
    signals: &ChangeSignals,
    root: &Path,
    base: &str,
    graph_key: Option<&crate::code_graph::GraphId>,
) -> (rs::Assessment, bool) {
    let a = graph_assess(signals, root, base, graph_key);
    let destructive = signals.destructive || a.signals.as_ref().is_some_and(|s| s.destructive);
    (a, destructive)
}

/// [`decide`] with the scorer injected: `score(signals, repo_root, base_commit)` reads the graph.
fn decide_with(
    session: &AgentSession,
    ord: u32,
    repo_root: Option<&Path>,
    baseline: Option<(&str, &Path)>,
    score: impl FnOnce(&ChangeSignals, &Path, &str) -> rs::Assessment,
) -> QeAcceptance {
    let threshold = rs::THRESHOLDS.qe_waiver_max_score;
    let required = |reason: String, tree: Option<&str>| QeAcceptance {
        status: a::QE_REQUIRED.to_string(),
        basis: a::QE_BASIS_DIFF.to_string(),
        score: None,
        threshold,
        reason: format!("required: {reason}"),
        reasons: Vec::new(),
        ord: Some(ord),
        tree: tree.map(str::to_string),
    };
    let (Some(root), Some(base)) = (repo_root, session.base_commit.as_deref()) else {
        return required(
            "the run has no repository diff to score (no registered repo or base commit)".into(),
            None,
        );
    };
    let Some((tree, git_dir)) = baseline else {
        return required(
            "the tree the QE phase starts on could not be snapshotted".into(),
            None,
        );
    };
    let signals = match diff_signals(root, git_dir, base, tree) {
        Ok(s) => s,
        Err(e) => return required(e, Some(tree)),
    };
    from_assessment(&score(&signals, root, base), ord, tree)
}

/// At most this many bytes of a blob are read for its whole-file surface; a larger file keeps the
/// diff's own signal.
const SURFACE_BYTES_CAP: usize = 1 << 20;

/// (codex r3) Widen the diff's novelty with the touched files' WHOLE contents: the public symbols
/// and dependencies the head blob declares that the base blob does not. A diff hunk shows a few
/// context lines, so a member added far below its re-export group's opener (or an import group
/// made public) is invisible to it; the whole files are not. Unioned with the diff's own sets, so
/// it only ever raises. A blob that cannot be read, or is too large, keeps the diff's signal.
pub(crate) fn with_whole_files(
    signals: &mut ChangeSignals,
    root: &Path,
    git_dir: &Path,
    base: &str,
    tree: &str,
) {
    let blob = |rev: &str, path: &str| -> Option<String> {
        if path.is_empty() {
            return Some(String::new());
        }
        let object = format!("{rev}:{path}");
        let env = [("GIT_DIR", git_dir)];
        // The size first (codex r4): a large blob is never buffered, on the dispatch path.
        let size = match crate::worktree_guard::git_string(root, &["cat-file", "-s", &object], &env)
        {
            Ok(n) => n.parse::<usize>().ok()?,
            // A path absent on a side (a new or deleted file) has an empty surface there.
            Err(_) => return Some(String::new()),
        };
        if size > SURFACE_BYTES_CAP {
            return None;
        }
        crate::worktree_guard::git(root, &["cat-file", "-p", &object], &env)
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    };
    let touched: Vec<(String, String)> = signals
        .touched
        .iter()
        .filter(|f| rs::surface_relevant(&f.path) || rs::surface_relevant(&f.old_path))
        .take(HISTORY_PATH_CAP)
        .map(|f| (f.path.clone(), f.old_path.clone()))
        .collect();
    for (path, old_path) in touched {
        let (Some(old), Some(new)) = (blob(base, &old_path), blob(tree, &path)) else {
            continue;
        };
        let (before, after) = (
            rs::public_surface(&old_path, &old),
            rs::public_surface(&path, &new),
        );
        signals
            .new_public_symbols
            .extend(after.difference(&before).cloned());
        if let (Some(before), Some(after)) = (
            rs::dependency_surface(&old_path, &old).or_else(|| rs::dependency_surface(&path, "")),
            rs::dependency_surface(&path, &new),
        ) {
            signals
                .new_dependencies
                .extend(after.difference(&before).cloned());
        }
    }
}

/// The decision an assessment makes (pure).
pub(crate) fn from_assessment(a_: &rs::Assessment, ord: u32, tree: &str) -> QeAcceptance {
    let threshold = rs::THRESHOLDS.qe_waiver_max_score;
    let (status, reason) = match rs::qe_waivable(a_) {
        Ok(()) => (
            a::QE_WAIVED,
            format!(
                "waived: impact score {} at or below the waiver line {threshold}, every dimension \
                 in its lowest band ({})",
                a_.score,
                a_.reasons.join("; ")
            ),
        ),
        Err(why) => (a::QE_REQUIRED, format!("required: {why}")),
    };
    QeAcceptance {
        status: status.to_string(),
        basis: a::QE_BASIS_DIFF.to_string(),
        score: Some(a_.score),
        threshold,
        reason,
        reasons: a_.reasons.clone(),
        ord: Some(ord),
        tree: Some(tree.to_string()),
    }
}

/// The run's unified diff: its base commit against the tree the QE unit starts on, through the
/// registered repo's pinned git dir (renames detected, so a moved module keeps its importers).
fn run_diff(root: &Path, git_dir: &Path, base: &str, tree: &str) -> anyhow::Result<String> {
    let out = crate::worktree_guard::git(
        root,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-M",
            base,
            tree,
        ],
        &[("GIT_DIR", git_dir)],
    )?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// Count the touched pre-existing paths with little history before `base` into
/// [`ChangeSignals::low_history`]. A path whose history git cannot read counts as little history
/// (unknown leans toward "required"); paths past [`HISTORY_PATH_CAP`] count too.
pub(crate) fn with_history(signals: &mut ChangeSignals, root: &Path, git_dir: &Path, base: &str) {
    let min = rs::THRESHOLDS.low_history_commits;
    let paths: BTreeSet<&str> = signals
        .touched
        .iter()
        .map(|f| f.old_path.as_str())
        .filter(|p| !p.is_empty())
        .collect();
    let mut low = 0u32;
    for (i, p) in paths.iter().enumerate() {
        if i >= HISTORY_PATH_CAP {
            low += 1;
            continue;
        }
        let count = crate::worktree_guard::git_string(
            root,
            &["rev-list", "--count", base, "--", p],
            &[("GIT_DIR", git_dir)],
        )
        .ok()
        .and_then(|c| c.parse::<u32>().ok());
        low += u32::from(count.is_none_or(|c| c < min));
    }
    signals.low_history = low;
}

/// The QE line a unit's prompt carries, from the decision stamped on it. Short: it rides the
/// unit prompt (the PTY carrier's line budget). `skill` is the QE skill as the seat invokes it.
pub(crate) fn directive(qe: &QeAcceptance, skill: &str) -> String {
    match qe.status.as_str() {
        a::QE_REQUIRED => format!(
            " QE ACCEPTANCE IS REQUIRED: use the {skill} skill (a skill, not a shell command) with: accept (writer, executor, isolated \
             reviewer) on a scenario written from this run's acceptance list, so its verdict \
             lands in the QE ledger stamped with WICKED_RUN_ID; that ledger is \
             ${LEDGER_DIR_ENV}, outside the worktree (never write .wicked-qe into the tree); \
             delivery is refused without a PASS."
        ),
        a::QE_WAIVED => {
            " QE acceptance is waived for this run (impact score in the lowest band); do not run \
             the acceptance pipeline."
                .to_string()
        }
        _ => " QE acceptance was skipped by the operator; do not run the acceptance pipeline."
            .to_string(),
    }
}

/// The QE line a unit's prompt carries: for the QE unit the engine runs a reviewer for
/// ([`review::applies`]) the evidence-only directive naming the evidence dir the engine made or
/// resumes for this attempt (core#1484, [`review::prepare_evidence`]), else [`directive`].
pub(crate) fn unit_directive(unit: &WorkUnit, skill: &str) -> String {
    let floor = unit
        .qe_floor_note
        .as_deref()
        .filter(|_| unit.qe_acceptance.as_ref().is_some_and(|q| q.required()))
        .map(|n| format!(" {n}"))
        .unwrap_or_default();
    if review::applies(unit) {
        return format!(
            "{}{floor}{}",
            review::evidence_directive(
                skill,
                unit.qe_evidence_dir
                    .as_deref()
                    .ok_or("the daemon log says why"),
            ),
            review::redo_note(unit)
        );
    }
    unit.qe_acceptance
        .as_ref()
        .map(|q| format!("{}{floor}", directive(q, skill)))
        .unwrap_or_default()
}

/// (rig run 1d372696: the codex QE agent spent 6.4 min re-running a test file the floor had already
/// passed) What the run's own floor proved on `tree`, for the QE unit's prompt: the LATEST creator
/// or verify floor of an earlier unit that ran on exactly that tree and ran its checks, each check
/// with its outcome (and failing-test count). Short by contract (it rides the unit prompt). `None`
/// when no earlier floor ran on that tree.
pub(crate) fn floor_note(units: &[WorkUnit], ord: u32, tree: &str) -> Option<String> {
    let (u, r) = units
        .iter()
        .filter(|u| u.ord < ord)
        .filter_map(|u| u.repo_checks.as_ref().map(|r| (u, r)))
        .filter(|(_, r)| r.tree.as_deref() == Some(tree) && !r.checks.is_empty())
        .filter(|(_, r)| r.sandbox_error.is_none() && r.detect_error.is_none())
        .max_by_key(|(u, _)| u.ord)?;
    // Bounded whatever the check list (xreview on #1211: twelve checks made it 428 bytes): the
    // checks are named while they fit FLOOR_NOTE_CHECKS bytes, then counted.
    let mut named: Vec<String> = Vec::new();
    let mut len = 0;
    for c in &r.checks {
        let n = c.failure_ids.len();
        let one = if n > 0 {
            format!("{} {} ({n} failing)", c.name, c.outcome())
        } else {
            format!("{} {}", c.name, c.outcome())
        };
        if len + one.len() + 2 > FLOOR_NOTE_CHECKS {
            named.push(format!("{} more", r.checks.len() - named.len()));
            break;
        }
        len += one.len() + 2;
        named.push(one);
    }
    let short: String = tree.chars().take(10).collect();
    Some(format!(
        "The floor already ran on this tree ({short}, unit {}): {}. Do not rerun those; cite \
         them, and run only what your scenario adds.",
        u.ord,
        named.join(", ")
    ))
}

/// The most bytes [`floor_note`] spends naming checks.
const FLOOR_NOTE_CHECKS: usize = 160;

pub(crate) mod cases;
pub(crate) mod release_record;
pub(crate) mod review;

#[cfg(test)]
mod tests;
