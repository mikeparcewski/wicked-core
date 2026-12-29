//! One read-only workflow contract for shipped, edited and user-defined jobs.
//! The plan supplies the obligations. Saved attempts supply facts and judgments.
//! Nothing here grants a permission or starts a second evaluation.
pub(crate) mod decisions;
pub(crate) mod edits;
pub mod history;
pub(super) mod inputs;
use super::{review, review_policy, ReviewCheck, ReviewMinimum};
use crate::domain::{self, UnitStatus, WorkUnit};
use crate::pipeline;
use crate::workflow::{GateSpec, PhaseRole};
use serde::Serialize;
use sha2::{Digest, Sha256};
use wicked_apps_core::GraphRead;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowBom {
    pub version: u8,
    pub run_id: String,
    pub workflow: String,
    pub intent_digest: String,
    pub review_minimum: ReviewMinimum,
    pub review_applies: bool,
    pub review_coverage: Option<Coverage>,
    pub instruments: Vec<Instrument>,
    pub steps: Vec<Step>,
    /// Gate observations in commit order, including work subsequently rewound.
    pub gate_history: Vec<history::GateRecord>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Instrument {
    pub id: String,
    // The job may require an instrument only where applicable, e.g. a judge
    // at a pinned gate. Never multiply the job's requirements across every step.
    pub enforced: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    pub ord: u32,
    pub role: PhaseRole,
    pub revision: Option<u32>,
    pub status: UnitStatus,
    pub attempt: Option<u32>,
    pub definition_digest: String,
    pub output_digest: Option<String>,
    pub output_attempt: Option<u32>,
    /// None means the input lineage is incomplete or no review is called for.
    pub review_inputs: Option<Vec<MaterialRef>>,
    pub assigned_seat: Option<String>,
    pub output_by: Option<String>,
    pub excluded_contributors: Vec<String>,
    pub authors: Vec<String>,
    pub review_edits: Vec<domain::ReviewEdit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outside_step: Option<OutsideStep>,
    pub gatherers: Vec<String>,
    pub declared_inputs: Vec<u32>,
    pub unresolved_inputs: usize,
    pub rework_of: Option<u32>,
    pub gate: GateSpec,
    pub obligations: Vec<Obligation>,
    pub facts: Option<Facts>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Obligation {
    pub check: &'static str,
    pub kind: Kind,
    pub reason: &'static str,
    pub target: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Deterministic,
    Judgment,
    Decision,
}

#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Facts<J = Judgment> {
    pub attempt: u32,
    pub tree: Option<String>,
    pub model: Option<String>,
    pub executing_seat: Option<String>,
    pub tree_changed: Option<bool>,
    /// Executed and passed are deliberately different facts.
    pub ran: Vec<String>,
    pub skipped: Vec<(String, String)>,
    pub repository: Option<RepositoryFacts>,
    pub rules: Vec<RuleFact>,
    pub judgments: Vec<J>,
}

#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryFacts {
    pub attempt: Option<u32>,
    pub tree: Option<String>,
    pub checks: Vec<CheckFact>,
    pub waived: usize,
    pub skipped: usize,
    pub report_passed: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub missing_boundary: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_checks: bool,
}

#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckFact {
    pub source_ord: Option<u32>,
    pub delta_base: Option<(u32, u32, String)>,
    pub attempt: Option<u32>,
    pub definition: String,
    pub passed: bool,
}

#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleFact {
    // Omit absent fields when hashing pre-upgrade timeline entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_judge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_source: Option<String>,
    pub rule_key: String,
    pub evidence_key: Option<String>,
    pub status: crate::rule_check::RuleStatus,
    pub how: crate::rule_check::RuleHow,
}

impl<J> Facts<J> {
    /// One recorded fact can attest to exactly one row, including on pre-ID timelines.
    pub(super) fn confirmation(
        &self,
        rows: &[crate::rule_check::RuleVerdict],
        rule: &crate::rule_check::RuleVerdict,
    ) -> Option<&RuleFact> {
        let exact = |r: &RuleFact, v: &crate::rule_check::RuleVerdict| {
            r.rule_id.as_ref().is_none_or(|id| id == &v.rule_id)
                && r.rule_key == v.rule_key
                && r.evidence_key == v.evidence_key
                && r.how == v.how
                && r.status == v.status
                && r.blocking == v.blocking
                && r.judge == v.judge
                && r.record_judge == v.record_judge
                && r.skip_source == v.skip_source
        };
        let mut facts = self.rules.iter().filter(|r| exact(r, rule));
        let fact = facts.next()?;
        (facts.next().is_none() && rows.iter().filter(|v| exact(fact, v)).count() == 1)
            .then_some(fact)
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Judgment {
    pub decision: ReviewCheck,
    /// Re-validated against saved materials only. Delivery must also match
    /// the tree that will actually leave the job.
    pub current_for_saved_materials: bool,
}

fn digest(value: &impl Serialize) -> anyhow::Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Coverage {
    pub writers: usize,
    pub missing: Option<u32>,
    pub targets: Vec<u32>,
    pub covered: Vec<u32>,
}

impl Coverage {
    pub(super) fn complete(&self) -> bool {
        self.writers > 0 && self.missing.is_none()
    }
}

/// A difference between two measurements, not evidence of who made it.
/// Report only object ids, never a path, file content or a guessed seat.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutsideStep {
    pub after_ord: u32,
    pub checked_tree: String,
    pub input_tree: String,
    pub attribution: &'static str,
}

pub(super) fn outside_step(
    store: &dyn GraphRead,
    units: &[WorkUnit],
    checker: &WorkUnit,
) -> Option<OutsideStep> {
    if !checker.worktree_guarded
        || (checker.role != PhaseRole::Evaluator && checker.qe_review.is_none())
        || checker.last_attempt? != checker.assurance.as_ref()?.attempt
    {
        return None;
    }
    let writer = pipeline::most_recent_prior_creator(units, checker.ord)?;
    let origin = writer.worktree_baseline.as_ref()?;
    let input = checker.worktree_baseline.as_ref()?;
    if writer.status != UnitStatus::Done
        || !pipeline::authors_work(writer)
        || writer.session_id != checker.session_id
        || writer.plan_rev != checker.plan_rev
        || writer.run_base_commit != checker.run_base_commit
        || origin.git_dir.as_deref()?.is_empty()
        || origin.git_dir != input.git_dir
        || origin.head != input.head
        || origin.head_ref != input.head_ref
    {
        return None;
    }
    // The creator baseline is PRE-work. Use the tree actually verified by
    // the gate, or its digest-bound repository check on this very attempt.
    let prior =
        history::latest(store, &checker.session_id, writer, writer.last_attempt?).ok()??;
    if prior.status != UnitStatus::Done
        || prior.definition_digest != definition_digest(writer).ok()?
        || prior.attempt != writer.assurance.as_ref()?.attempt
        || prior.deterministic_pass == Some(false)
    {
        return None;
    }
    let checked = prior.facts.tree.as_ref().or_else(|| {
        let report = prior.facts.repository.as_ref()?;
        (report.attempt == Some(prior.attempt)
            && report.report_passed
            && !report.missing_boundary
            && !report.checks.is_empty())
        .then_some(report.tree.as_ref()?)
    })?;
    if checked == &input.tree || checked.len() != input.tree.len() {
        return None;
    }
    super::validation::valid_tree(checked).ok()?;
    super::validation::valid_tree(&input.tree).ok()?;

    // Only cross a continuous sequence of guarded non-writers. Check the
    // actual occurrence order too: retries and rewinds can reuse ordinals.
    let end =
        history::latest(store, &checker.session_id, checker, checker.last_attempt?).ok()??;
    if end.status != checker.status
        || end.occurrence <= prior.occurrence
        || end.facts.tree.as_ref().is_some_and(|t| t != &input.tree)
    {
        return None;
    }
    // A movable baseline alone is not proof of what a reviewer saw.
    // The subject digest covers the guarded input tree, even when the
    // verdict has no delivery tree. A check-only retry keeps its source.
    let decision = end.facts.judgments.iter().map(|j| &j.decision).find(|c| {
        matches!(
            c.role,
            crate::standin::Role::Evaluator | crate::standin::Role::QeReviewer
        )
    })?;
    let original;
    let source = if decision.attempt == end.attempt {
        &end
    } else {
        original =
            history::latest(store, &checker.session_id, checker, decision.attempt).ok()??;
        &original
    };
    let subject = review::fingerprint(
        store,
        units,
        checker,
        source.attempt,
        source.facts.tree.as_deref(),
        source.facts.model.as_deref(),
    )?;
    if decision.subject.as_ref() != Some(&subject) {
        return None;
    }
    let mut through = writer.ord;
    for row in history::read(store, &checker.session_id)
        .ok()?
        .iter()
        .filter(|g| g.occurrence > prior.occurrence && g.occurrence <= end.occurrence)
    {
        let read = units
            .iter()
            .find(|u| u.ord == row.ord && u.id == row.unit_id)?;
        if row.ord <= writer.ord
            || row.ord < through
            || row.ord > through.checked_add(1)?
            || row.revision != checker.plan_rev
            || read.plan_rev != row.revision
            || row.definition_digest != definition_digest(read).ok()?
            || !read.worktree_guarded
            || read.tool_cmd.is_some()
            || pipeline::authors_work(read)
            || !read.authored_by.is_empty()
            || !row.authors.is_empty()
            || row.facts.tree_changed == Some(true)
            || read.worktree_mutation.as_ref().is_some_and(|m| !m.restored)
            || read.worktree_baseline.as_ref()?.git_dir != input.git_dir
        {
            return None;
        }
        through = row.ord;
    }
    (through == checker.ord).then(|| OutsideStep {
        after_ord: writer.ord,
        checked_tree: checked.clone(),
        input_tree: input.tree.clone(),
        attribution: "unknown",
    })
}

/// The same coverage rule is used at completion, dispatch and later delivery.
/// A judge is an additional check. It cannot replace the review of the result.
/// A review of an earlier revision cannot cover a writer who came later.
pub(super) fn coverage(
    store: &dyn GraphRead,
    session: &domain::AgentSession,
    at_tree: Option<&str>,
    minimum: super::ReviewMinimum,
) -> anyhow::Result<Coverage> {
    let units = domain::review_units(store, &session.id)?;
    let applies = eligibility(store, session, &units)?;
    evaluate(store, session, &units, at_tree, minimum, applies)
}

pub(super) fn evaluate(
    store: &dyn GraphRead,
    session: &domain::AgentSession,
    units: &[WorkUnit],
    at_tree: Option<&str>,
    minimum: ReviewMinimum,
    applies: ReviewEligibility,
) -> anyhow::Result<Coverage> {
    use crate::standin::Role;
    anyhow::ensure!(
        !units.is_empty(),
        "no steps available to check for this job"
    );
    // No review target is not a reviewed tree. Delivery still requires a writer
    // and re-observes the current subject through validation::delivery_evidence.
    if !applies.required() {
        return Ok(Coverage::default());
    }
    let mut result = Coverage::default();
    let mut whole_tree_through = None;
    let mut covered = std::collections::BTreeSet::new();
    let mut targets = std::collections::BTreeSet::new();
    // An answer produced after the last review is a fresh outcome even
    // when it left the repository untouched.
    if let Some(last) = units.iter().rev().find(|u| u.tool_cmd.is_none()) {
        if pipeline::is_report_gatherer(last) {
            targets.insert(last.ord);
        }
    }
    for u in units {
        let target = inputs::target(units, u);
        targets.extend(target);
        let Some(receipt) = &u.assurance else {
            continue;
        };
        // A previous review still describes the earlier tree. Do not
        // carry it across a measured change in the current job view.
        if at_tree.is_none() && target.is_some_and(|ord| covered.contains(&ord)) {
            if let Some(change) = outside_step(store, units, u) {
                covered.remove(&change.after_ord);
            }
        }
        if !receipt.reviews.iter().any(|check| {
            matches!(check.role, Role::Evaluator | Role::QeReviewer)
                && minimum.allows(check.method)
                && review::current(store, &session.assurance, units, u, check, at_tree)
        }) {
            continue;
        }
        // A matching tree covers its earlier writers. A guarded answer
        // requires a current review of that answer, even on the same tree.
        if target.is_some_and(|ord| {
            units
                .iter()
                .any(|w| w.ord == ord && pipeline::authors_work(w))
        }) {
            if at_tree.is_some() {
                whole_tree_through = Some(whole_tree_through.unwrap_or(0u32).max(u.ord));
            }
            // The accepted subject binds each required producer attempt and
            // its saved output. A seat exclusion alone proves no such check.
            if let Some(materials) = inputs::select(units, u) {
                covered.extend(
                    materials
                        .into_iter()
                        .filter(|i| i.required_input && pipeline::authors_work(i.unit))
                        .map(|i| i.unit.ord),
                );
            }
        }
        covered.extend(target);
    }
    for writer in units {
        let tree_writer = pipeline::authors_work(writer);
        if !tree_writer && !targets.contains(&writer.ord) {
            continue;
        }
        // An answer can satisfy the job's check without proving that the
        // job produced an independently reviewed Git tree for delivery.
        if tree_writer {
            result.writers += 1;
        }
        let tree_ok = tree_writer && whole_tree_through.is_some_and(|ord| ord > writer.ord);
        result.targets.push(writer.ord);
        if tree_ok || covered.contains(&writer.ord) {
            result.covered.push(writer.ord);
        } else {
            result.missing.get_or_insert(writer.ord);
        }
    }
    // A required check with no identifiable work cannot silently succeed.
    if result.writers == 0 && targets.is_empty() {
        result.missing = units.last().map(|u| u.ord);
    }
    Ok(result)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterialRef {
    pub ord: u32,
    pub target: bool,
    pub required_input: bool,
    pub contributes_to_work: bool,
}

pub(super) fn intent(session: &domain::AgentSession) -> anyhow::Result<String> {
    // Attribution and version bookkeeping cannot by themselves change the request.
    digest(&(
        &session.problem,
        session
            .intent_amendments
            .iter()
            .map(|a| (a.ord, &a.text))
            .collect::<Vec<_>>(),
        session.run_context.as_ref().map(|c| {
            c.sections
                .iter()
                .map(|s| (&s.id, &s.text))
                .collect::<Vec<_>>()
        }),
    ))
}

/// The plan establishes what can be exempt. Only saved gate facts establish
/// what actually ran. This decides agent review, never tools, consent or delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReviewEligibility {
    Required,
    ToolsOnly,
    ReadOnly,
}

impl ReviewEligibility {
    pub(crate) fn required(self) -> bool {
        self == Self::Required
    }
}

// Prospective only. No command name or phase label proves a tool did no work.
// Eligibility at close also requires the corresponding immutable gate facts.
pub(crate) fn planned_eligibility(units: &[WorkUnit]) -> ReviewEligibility {
    use ReviewEligibility::*;
    let Some(first) = units.first() else {
        return Required;
    };
    let tools = first.tool_cmd.is_some();
    for (i, u) in units.iter().enumerate() {
        if u.session_id != first.session_id
            || u.ord as usize != i + 1
            || u.phase_id().is_none()
            || units[..i].iter().any(|p| p.id == u.id)
            || u.depends_on.iter().any(|dep| {
                !units[..i]
                    .iter()
                    .any(|p| p.phase_id() == Some(dep.as_str()))
            })
            || u.role != PhaseRole::Neutral
            || u.executes_code
            || crate::deliver_lift::is_deliver_unit(u)
            || !u.required_deliverables.is_empty()
            || u.requires_capture_report
            || u.capture_report.is_some()
            || u.repo_checks_floor
            || !u.write_set.is_empty()
            || u.rubric.is_some()
            || u.validator.is_some()
            || u.reviewer_seat.is_some()
            || u.document_review.is_some()
            || u.draft_render.is_some()
            || u.editor_conformance.is_some()
            || u.qe_review.is_some()
            || u.qe_acceptance
                .as_ref()
                .is_some_and(super::QeAcceptance::required)
            || !u.authored_by.is_empty()
            || !u.authored_binaries.is_empty()
            || u.worktree_mutation.is_some()
            || !u.review_edits.is_empty()
            || u.changed_code == Some(true)
            || !u.scope_warnings.is_empty()
            || u.assurance
                .as_ref()
                .is_some_and(|r| r.tree_changed == Some(true))
        {
            return Required;
        }
        if tools {
            if !u.structured_description
                // Specialized executors may keep recordings or other artifacts.
                || u.catalog.as_deref().is_some_and(|id| id != "run")
                || u.tool_cmd
                    .as_ref()
                    .and_then(|c| c.first())
                    .is_none_or(|p| p.trim().is_empty())
                || u.member_step.is_some()
                || !u.gathered_by.is_empty()
                || u.consent_choice.is_some()
                || matches!(u.gate, GateSpec::ConsentBefore)
            {
                return Required;
            }
        } else if pipeline::is_report_gatherer(u) {
            // Only prepare_chat_turn's gated answer sequence can grow.
            if units.len() != 1
                && !(u.phase_id() == Some(format!("answer-{}", i + 1).as_str())
                    && matches!(
                        u.gate,
                        GateSpec::HumanConfirm {
                            unconditional: true
                        }
                    ))
            {
                return Required;
            }
        } else if units.len() != 1
            || u.tool_cmd.is_some()
            || u.catalog.is_some()
            || !u.structured_description
            || !pipeline::is_guarded_read_step(u)
        {
            return Required;
        }
    }
    if tools {
        ToolsOnly
    } else {
        ReadOnly
    }
}

pub(crate) fn transient(units: &[WorkUnit]) -> bool {
    planned_eligibility(units) == ReviewEligibility::ReadOnly
}

pub(crate) fn eligibility(
    store: &dyn GraphRead,
    session: &domain::AgentSession,
    units: &[WorkUnit],
) -> anyhow::Result<ReviewEligibility> {
    let planned = bound_plan(store, session, units)?;
    if planned.required() {
        return Ok(planned);
    }
    observed(
        store,
        planned,
        units,
        &history::read(store, &session.id)?,
        &intent(session)?,
    )
}

// Crew reserves exactly one walkthrough author directory for every repository
// launch, even an index-only run. This is a shape check on already validated
// launch metadata, never a grant to write or a substitute for saved gate facts.
fn has_other_write_roots(session: &domain::AgentSession) -> bool {
    use std::path::{Component, Path};
    let [only] = session.extra_write_roots.as_slice() else {
        return !session.extra_write_roots.is_empty();
    };
    let (Some(repo), Some(root)) = (&session.repo_ref, session.evidence_root.as_deref()) else {
        return true;
    };
    let root = Path::new(root);
    let id = session.id.as_str();
    repo.trim().is_empty()
        || !root.is_absolute()
        || root.components().any(|p| p == Component::ParentDir)
        || id.starts_with('.')
        || id.len() > 128
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        || root.file_name().and_then(|s| s.to_str()) != Some(id)
        || root.join(crate::walkthrough::AUTHOR_SUBDIR).as_os_str() != std::ffi::OsStr::new(only)
}

// The engine's graph maintenance command already binds its effects to the
// registered graph and can run without a managed checkout.
fn graph_maintenance(u: &WorkUnit, repo: &crate::repo::RepoEntry) -> bool {
    let Some([program, op, subject, flag, graph]) = u.tool_cmd.as_deref() else {
        return false;
    };
    let (root, db) = (repo.root_path.as_str(), repo.code_graph_db.as_str());
    u.stage == domain::StageKind::Recon
        && program == "wicked-estate"
        && flag == "--db"
        && !db.is_empty()
        && (graph == db
            || (wicked_apps_core::is_pg_spec(db)
                && wicked_apps_core::same_graph_but_user(graph, db)))
        && ((op == "index" && !root.is_empty() && subject == root)
            || (op == "clusters" && subject == "--annotate"))
}

/// Capture a generic tool's registered checkout identity on the actor. The
/// worker reads Git only on strict tool-only jobs, never while answering a query.
pub(crate) fn tool_probe(
    store: &dyn GraphRead,
    session: &domain::AgentSession,
    units: &[WorkUnit],
    unit: &WorkUnit,
) -> Option<(String, String)> {
    if session.assurance.review_minimum.is_default()
        || session.workdir.is_none()
        || session.assurance.apps.is_some()
        || has_other_write_roots(session)
        || planned_eligibility(units) != ReviewEligibility::ToolsOnly
    {
        return None;
    }
    let repo = crate::repo::get_repo(store, session.repo_ref.as_deref()?).ok()??;
    if graph_maintenance(unit, &repo) {
        return None;
    }
    Some((repo.root_path, session.base_commit.clone()?))
}

fn bound_plan(
    store: &dyn GraphRead,
    session: &domain::AgentSession,
    units: &[WorkUnit],
) -> anyhow::Result<ReviewEligibility> {
    use ReviewEligibility::Required;
    if session.assurance.apps.is_some()
        || session.assurance.delivery_decision.is_some()
        || !session.delivered_trees.is_empty()
        || has_other_write_roots(session)
        || session.revision_of.is_some()
        || units.first().is_none_or(|u| u.session_id != session.id)
    {
        return Ok(Required);
    }
    let planned = planned_eligibility(units);
    if planned == ReviewEligibility::ToolsOnly {
        let repo = match session.repo_ref.as_deref() {
            Some(id) => {
                let Some(repo) = crate::repo::get_repo(store, id)? else {
                    return Ok(Required);
                };
                Some(repo)
            }
            None if session.workdir.is_none()
                && session.base_commit.is_none()
                && session.run_branch.is_none()
                && session.verified_tree.is_none() =>
            {
                None
            }
            None => return Ok(Required),
        };
        // No managed checkout, extra write roots, or declared artifacts means
        // no repository result to review. This makes no claim about host I/O.
        for u in units {
            if crate::actor::crew_tool_channel(session, u)
                || crate::model_call::shipped_step(
                    session.team_plan.as_ref().and_then(|p| p.preset.as_deref()),
                    u,
                    || repo.clone(),
                )
                || repo.as_ref().is_some_and(|r| {
                    !graph_maintenance(u, r)
                        && (session.workdir.is_none()
                            || session.base_commit.is_none()
                            || u.run_base_commit != session.base_commit
                            || u.assurance.as_ref().and_then(|a| a.tree_changed) != Some(false))
                })
            {
                return Ok(Required);
            }
        }
    }
    Ok(planned)
}

fn observed(
    store: &dyn GraphRead,
    planned: ReviewEligibility,
    units: &[WorkUnit],
    rows: &[history::GateRecord],
    intent_digest: &str,
) -> anyhow::Result<ReviewEligibility> {
    use ReviewEligibility::*;
    // Replacing the current unit cannot erase evidence from an earlier attempt.
    if planned.required()
        || rows.iter().any(|r| {
            !r.authors.is_empty()
                || !r.excluded_contributors.is_empty()
                || !r.review_edits.is_empty()
                || r.facts.tree_changed == Some(true)
                || r.role != PhaseRole::Neutral
                || (planned == ToolsOnly
                    && (r.facts.executing_seat.is_some()
                        || r.facts.model.is_some()
                        || !r.facts.judgments.is_empty()
                        || !r.gatherers.is_empty()
                        || r.output_by.is_some()
                        || r.intent_digest.as_deref() != Some(intent_digest)))
                || !units
                    .iter()
                    .any(|u| u.id == r.unit_id && u.ord == r.ord && u.plan_rev == r.revision)
        })
    {
        return Ok(Required);
    }
    for u in units {
        let (Some(receipt), Some(row)) =
            (&u.assurance, rows.iter().rev().find(|r| r.unit_id == u.id))
        else {
            return Ok(Required);
        };
        let definition = definition_digest(u)?;
        if u.status != UnitStatus::Done
            || row.status != UnitStatus::Done
            || row.run_id != u.session_id
            || rows
                .iter()
                .any(|r| r.unit_id == u.id && r.definition_digest != definition)
            || Some(row.attempt) != u.last_attempt
            || row.facts.attempt != row.attempt
            || receipt.attempt != row.attempt
            || row.assigned_seat != u.assigned_cli
            || row.facts.executing_seat != receipt.executing_seat
            || row.deterministic_pass == Some(false)
            || row.evaluator_policy_pass == Some(false)
        {
            return Ok(Required);
        }
        if planned == ToolsOnly {
            if !matches!(u.routing, Some(domain::RoutingInfo::Tool))
                || u.assigned_invocation.is_some()
                || u.tool_cmd.as_ref().and_then(|c| c.first()) != u.assigned_cli.as_ref()
                || receipt.executing_seat.is_some()
                || !receipt.reviews.is_empty()
                || u.denial.is_some()
                || rows.iter().filter(|r| r.unit_id == u.id).any(|r| {
                    r.assigned_seat != u.assigned_cli
                        || r.facts.tree_changed != receipt.tree_changed
                })
            {
                return Ok(Required);
            }
        } else if !pipeline::is_guarded_read_step(u)
            || u.assigned_cli
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
            || receipt.executing_seat != u.assigned_cli
            || row.output_by != u.assigned_cli
            || output_by(store, u) != row.output_by
            || output(store, u) != (row.output_digest.clone(), row.output_attempt)
            || matches!(u.routing, Some(domain::RoutingInfo::Tool))
        {
            return Ok(Required);
        }
    }
    Ok(planned)
}

pub(crate) const HOLD: &str = "review_required";

pub(crate) fn requires_other(run: &super::RunAssurance) -> bool {
    run.effective_review_minimum() == ReviewMinimum::OtherAgent
}

/// A missing evaluator is a routing issue. A monitor is not a reviewer.
pub(crate) fn needs_real_seat(run: &super::RunAssurance, role: crate::standin::Role) -> bool {
    use crate::standin::Role;
    requires_other(run)
        && matches!(
            role,
            Role::Evaluator | Role::QeReviewer | Role::PartyExcluded
        )
}

pub(crate) fn explanation(run: &super::RunAssurance, ord: u32) -> String {
    let need = match run.review_minimum {
        ReviewMinimum::DifferentModel => "a verified different model",
        ReviewMinimum::FreshSession => "a fresh review session",
        _ => "an independent review by another agent",
    };
    format!("REVIEW_REQUIRED: step {ord} needs {need} for this version. Choose an eligible reviewer or revise the plan. Your work is saved.")
}

/// A seat can be assigned or benched without producing an answer. Only a
/// matching successful attempt identifies the producer of the resolution.
pub(crate) fn attempt_output(
    store: &dyn GraphRead,
    unit: &WorkUnit,
    attempt: u32,
) -> Option<[u8; 32]> {
    let node = store
        .get_node(&crate::execute::attempt_output_symbol(&unit.id, attempt))
        .ok()??;
    let m = &node.metadata;
    let text = m.get("output")?.as_str()?;
    let seat = unit.assigned_cli.as_deref()?;
    if text.trim().is_empty()
        || seat.trim().is_empty()
        || node.kind
            != wicked_apps_core::NodeKind::Other(crate::execute::WORK_OUTPUT_ATTEMPT.to_string())
        || node.name != unit.id
        || m.get("unit_id")?.as_str()? != unit.id
        || m.get("session_id")?.as_str()? != unit.session_id
        || m.get("assigned_cli")?.as_str()? != seat
        || m.get("step_status")?.as_str()? != "ok"
        || m.get("attempt")?.as_u64()? != u64::from(attempt)
    {
        return None;
    }
    Some(Sha256::digest(text.as_bytes()).into())
}

/// A seat may have produced an answer without writing an artifact. A newer
/// check-only attempt must not inherit credit as an additional execution.
pub(super) fn output_by(store: &dyn GraphRead, u: &WorkUnit) -> Option<String> {
    let r = u.assurance.as_ref()?;
    let seat = r.executing_seat.as_ref()?;
    if u.tool_cmd.is_some()
        || Some(seat) != u.assigned_cli.as_ref()
        || seat.trim().is_empty()
        || review::saved_work(store, u)? != attempt_output(store, u, r.attempt)?
        || inputs::producer_attempt(u)? != r.attempt
    {
        return None;
    }
    Some(seat.clone())
}

/// Only positive evidence of a change can identify a tree writer. A
/// recorded response, proposed edit and dispatch exclusion each have
/// separate fields and may outlive this version.
pub(crate) fn authors(store: &dyn GraphRead, u: &WorkUnit) -> Vec<String> {
    let mut seats = Vec::new();
    if u.status == UnitStatus::Done {
        if u.assurance
            .as_ref()
            .is_some_and(|r| r.tree_changed == Some(true))
        {
            seats.extend(output_by(store, u));
        }
        for e in u.review_edits.iter().filter(|e| {
            !e.source
                && !e.seat.trim().is_empty()
                && e.overlap.is_none()
                && e.matched_attempt.is_some()
                && e.matched_attempt == u.last_attempt
        }) {
            seats.push(e.seat.clone());
        }
    }
    seats.sort();
    seats.dedup();
    seats
}

pub(crate) fn repository_digest(
    r: &crate::repo_checks::RepoChecksReport,
) -> anyhow::Result<String> {
    digest(&(
        &r.tree,
        &r.checks,
        &r.detected,
        &r.waived,
        &r.skipped,
        r.passed,
        &r.detect_error,
    ))
}

fn exclusions(u: &WorkUnit) -> Vec<String> {
    // An assigned seat does not establish authorship before work starts.
    let mut seats = u.authored_by.clone();
    if u.status == UnitStatus::Done && pipeline::authors_by_dispatch(u) {
        seats.extend(u.assigned_cli.iter().cloned());
    }
    seats.sort();
    seats.dedup();
    seats
}

impl WorkUnit {
    /// Seats to exclude when selecting a reviewer, including potential writers.
    /// This conservative list cannot establish authorship.
    pub fn work_authors(&self) -> Vec<String> {
        exclusions(self)
    }
}

fn obligations(u: &WorkUnit) -> anyhow::Result<Vec<Obligation>> {
    use Kind::*;
    let mut checks = vec![];
    let mut add = |check, kind, reason, target| {
        checks.push(Obligation {
            check,
            kind,
            reason,
            target,
        })
    };
    if let Some(pin) = &u.validator {
        add(
            super::PINNED_VALIDATOR,
            Deterministic,
            "validator",
            Some(digest(pin)?),
        );
    }
    if u.repo_checks_floor {
        add(super::REPO_CHECKS, Deterministic, "repository", None);
    }
    for path in &u.required_deliverables {
        add(
            "deliverable",
            Deterministic,
            "declared_output",
            Some(digest(path)?),
        );
    }
    if u.requires_capture_report {
        add("capture_report", Deterministic, "capture", None);
    }
    if u.role == PhaseRole::Evaluator {
        add("review", Judgment, "evaluator", None);
    }
    if u.qe_acceptance
        .as_ref()
        .is_some_and(super::QeAcceptance::required)
    {
        add(super::QE_ACCEPTANCE, Judgment, "qe_policy", None);
    }
    if !matches!(u.gate, GateSpec::Auto) {
        add("decision", Decision, "workflow_gate", None);
    }
    Ok(checks)
}

pub(super) fn definition_digest(u: &WorkUnit) -> anyhow::Result<String> {
    digest(&(
        &u.description,
        &u.instructions,
        &u.amendments,
        &u.gate,
        &u.role,
        &u.stage,
        &u.validator,
        &u.required_deliverables,
        &u.depends_on,
        &u.rubric,
        &u.tool_cmd,
        &u.skill_ref,
        &u.executes_code,
        &u.reviewer_seat,
        u.requires_capture_report,
        u.repo_checks_floor,
    ))
}

pub(super) fn output(store: &dyn GraphRead, u: &WorkUnit) -> (Option<String>, Option<u32>) {
    let output_digest = review::saved_work(store, u)
        .map(|d| format!("{:x}", sha2::digest::Output::<Sha256>::from(d)));
    let output_attempt = output_digest.as_ref().and_then(|_| match u.status {
        UnitStatus::Rejected => u.last_attempt,
        _ => inputs::producer_attempt(u),
    });
    (output_digest, output_attempt)
}

fn facts(
    store: &dyn GraphRead,
    run: &super::RunAssurance,
    units: &[WorkUnit],
    u: &WorkUnit,
    output_attempt: Option<u32>,
) -> anyhow::Result<Option<Facts>> {
    let Some(r) = u
        .assurance
        .as_ref()
        .filter(|r| Some(r.attempt) == output_attempt.or(u.last_attempt))
    else {
        return Ok(None);
    };
    let judgments = r
        .reviews
        .iter()
        .map(|d| Judgment {
            decision: d.clone(),
            current_for_saved_materials: review::current(store, run, units, u, d, None),
        })
        .collect();
    Ok(Some(receipt_facts(u.repo_checks.as_ref(), r, judgments)?))
}

// Both the live view and the immutable observation use the same safe projection.
// Only the live view can decide whether a judgment still applies.
fn receipt_facts<J>(
    report: Option<&crate::repo_checks::RepoChecksReport>,
    r: &super::AssuranceReceipt,
    judgments: Vec<J>,
) -> anyhow::Result<Facts<J>> {
    let checked = if let (Some(report), Some(key)) = (report, &r.repo_checks_digest) {
        (repository_digest(report)? == *key).then_some(report)
    } else {
        None
    };
    let repository = if let Some(report) = checked {
        let mut checks = Vec::new();
        for c in &report.checks {
            let resumed = report
                .resumed
                .as_ref()
                .filter(|s| s.restarted.is_none() && s.reused.contains(&c.name));
            checks.push(CheckFact {
                source_ord: c.reused_from.as_ref().map(|reuse| reuse.ord),
                delta_base: c
                    .delta
                    .as_ref()
                    .map(|d| (d.ord, d.attempt, d.from_tree.clone())),
                attempt: c
                    .reused_from
                    .as_ref()
                    .map(|reuse| reuse.attempt)
                    .or_else(|| resumed.map(|s| s.from_attempt))
                    .or(r.repo_checks_attempt),
                definition: digest(&(&c.name, &c.argv, &c.source))?,
                passed: c.passed(),
            });
        }
        Some(RepositoryFacts {
            attempt: r.repo_checks_attempt,
            tree: report.tree.clone(),
            checks,
            waived: report.waived.len(),
            skipped: report.skipped.len(),
            report_passed: report.passed,
            missing_boundary: report.missing_boundary_refusal(),
            no_checks: report.checks.is_empty()
                && report.detected.is_empty()
                && report.sandbox_error.is_none()
                && report.waived.is_empty()
                && report.skipped.is_empty()
                && report.passed,
        })
    } else {
        None
    };
    let rules = r
        .rules
        .iter()
        .map(|v| RuleFact {
            rule_id: Some(v.rule_id.clone()),
            blocking: v.blocking,
            judge: v.judge.clone(),
            record_judge: v.record_judge.clone(),
            skip_source: v.skip_source.clone(),
            rule_key: v.rule_key.clone(),
            evidence_key: v.evidence_key.clone(),
            status: v.status,
            how: v.how,
        })
        .collect();
    Ok(Facts {
        attempt: r.attempt,
        tree: r.tree.clone(),
        model: r.observed_model.clone(),
        executing_seat: r.executing_seat.clone(),
        tree_changed: r.tree_changed,
        ran: r.ran.clone(),
        skipped: r
            .skipped
            .iter()
            .map(|v| (v.instrument.clone(), v.reason.clone()))
            .collect(),
        repository,
        rules,
        judgments,
    })
}

pub(super) fn load_job(
    store: &dyn GraphRead,
    id: &str,
    current: bool,
) -> anyhow::Result<Option<(domain::AgentSession, Vec<WorkUnit>)>> {
    let Some(mut session) = domain::get_session(store, id)? else {
        return Ok(None);
    };
    anyhow::ensure!(session.id == id, "unexpected job in the workflow record");
    // A finished record answers what applied when it ended. Delivery
    // separately refreshes today's requirements before starting new work.
    if current
        || !matches!(
            session.status,
            domain::SessionStatus::Completed
                | domain::SessionStatus::Cancelled
                | domain::SessionStatus::Failed
        )
    {
        review_policy::refresh(store, &mut session)?;
    }
    Ok(Some((session, domain::review_units(store, id)?)))
}

pub(crate) fn read(store: &dyn GraphRead, id: &str) -> anyhow::Result<Option<WorkflowBom>> {
    let Some((session, units)) = load_job(store, id, false)? else {
        return Ok(None);
    };
    let run = &session.assurance;
    let intent_digest = intent(&session)?;
    let gate_history = history::read(store, id)?;
    let applies = observed(
        store,
        bound_plan(store, &session, &units)?,
        &units,
        &gate_history,
        &intent_digest,
    )?;
    let review_coverage = (!units.is_empty())
        .then(|| evaluate(store, &session, &units, None, run.review_minimum, applies))
        .transpose()?;
    let mut steps = Vec::with_capacity(units.len());
    for u in &units {
        let mut declared_inputs = Vec::new();
        let mut unresolved_inputs = 0;
        for dep in &u.depends_on {
            let mut matches = units
                .iter()
                .filter(|x| x.ord < u.ord && x.phase_id() == Some(dep.as_str()));
            match (matches.next(), matches.next()) {
                (Some(x), None) => declared_inputs.push(x.ord),
                _ => unresolved_inputs += 1,
            }
        }
        let definition_digest = definition_digest(u)?;
        let (output_digest, output_attempt) = output(store, u);
        let review_inputs = if u.role == PhaseRole::Evaluator || u.qe_review.is_some() {
            inputs::select(&units, u).map(|inputs| {
                inputs
                    .into_iter()
                    .map(|i| MaterialRef {
                        ord: i.unit.ord,
                        target: i.target,
                        required_input: i.required_input,
                        contributes_to_work: i.contributes_to_work(),
                    })
                    .collect()
            })
        } else {
            None
        };
        steps.push(Step {
            ord: u.ord,
            role: u.role,
            revision: u.plan_rev,
            status: u.status,
            attempt: u.last_attempt,
            definition_digest,
            output_digest,
            output_attempt,
            review_inputs,
            assigned_seat: u.assigned_cli.clone(),
            output_by: output_by(store, u),
            excluded_contributors: u.work_authors(),
            authors: authors(store, u),
            review_edits: edits::public(u),
            outside_step: outside_step(store, &units, u),
            gatherers: u.gathered_by.clone(),
            declared_inputs,
            unresolved_inputs,
            rework_of: u.rework_of,
            gate: u.gate,
            obligations: obligations(u)?,
            facts: facts(store, run, &units, u, output_attempt)?,
        });
    }
    Ok(Some(WorkflowBom {
        version: 1,
        run_id: session.id,
        workflow: session.workflow_id,
        intent_digest,
        review_coverage,
        review_minimum: run.review_minimum,
        review_applies: !run.review_minimum.is_default() && applies.required(),
        instruments: run
            .required
            .iter()
            .map(|id| Instrument {
                id: id.clone(),
                enforced: run.enforces(id),
            })
            .collect(),
        steps,
        gate_history,
    }))
}
