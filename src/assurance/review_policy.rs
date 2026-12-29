//! Read the installation's governance graph on the actor's consistent snapshot.
//! Persist the returned floor and cursors together before acting. Sample membership
//! on attach and before detach too. A project added and removed between two reads
//! cannot be discovered from live membership alone.

use super::ReviewMinimum;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use wicked_apps_core::{
    synthetic_symbol, GraphRead, Language, Location, Node, NodeKind, Span, SYMBOL_SCHEME,
};

pub(crate) const HEAD_KIND: &str = "review_minimum";
pub(crate) const REVISION_KIND: &str = "review_minimum_revision";
const MAX_CHANGES: u64 = 256;

pub(crate) fn scope_key(project: Option<&str>) -> Result<String> {
    let Some(id) = project else {
        return Ok("installation".into());
    };
    ensure!(
        !id.is_empty() && id.trim() == id && !id.chars().any(char::is_control),
        "invalid review policy project"
    );
    Ok(format!("project:{id}"))
}

pub(crate) fn revision_key(scope: &str, sequence: u64) -> String {
    format!("{sequence}:{scope}")
}

/// The same metadata for the current head and its immutable revision. Sequence
/// zero is only the cursor for a scope that has never been configured.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReviewSetting {
    pub sequence: u64,
    pub minimum: ReviewMinimum,
}

impl ReviewSetting {
    pub(crate) fn current(store: &dyn GraphRead, scope: &str) -> Result<Self> {
        let mut remaining = 0;
        sample(store, scope, None, &mut remaining, None).map(|(head, _)| head)
    }

    /// The authorized writer must reject an occupied revision and commit both
    /// nodes in one batch. Clearing a minimum is another revision, never deletion.
    pub(crate) fn nodes(self, scope: &str) -> Result<[Node; 2]> {
        ensure!(
            (1..u64::MAX).contains(&self.sequence),
            "invalid review sequence"
        );
        let metadata = serde_json::to_value(self)?;
        let fields = metadata.as_object().context("invalid review metadata")?;
        let node = |kind: &str, key: &str| {
            let mut row = Node::new(
                synthetic_symbol(kind, key),
                NodeKind::Other(kind.into()),
                key.to_owned(),
                Language::new(SYMBOL_SCHEME),
                Location::new(format!("{kind}/{key}"), Span::ZERO),
            );
            row.metadata = fields.clone();
            row
        };
        Ok([
            node(HEAD_KIND, scope),
            node(REVISION_KIND, &revision_key(scope, self.sequence)),
        ])
    }
}

fn read(store: &dyn GraphRead, kind: &str, key: &str) -> Result<Option<ReviewSetting>> {
    let symbol = synthetic_symbol(kind, key);
    let Some(node) = store.get_node(&symbol)? else {
        return Ok(None);
    };
    ensure!(
        node.kind == NodeKind::Other(kind.into()) && node.name == key && node.symbol == symbol,
        "wrong review policy identity at {key}"
    );
    let row: ReviewSetting = serde_json::from_value(serde_json::Value::Object(node.metadata))
        .with_context(|| format!("malformed review policy at {key}"))?;
    ensure!(row.sequence > 0, "invalid review sequence at {key}");
    Ok(Some(row))
}

/// Read every intervening change, including a raise that was subsequently undone.
fn sample(
    store: &dyn GraphRead,
    scope: &str,
    saved: Option<ReviewSetting>,
    remaining: &mut u64,
    mut origins: Option<&mut Origins>,
) -> Result<(ReviewSetting, ReviewMinimum)> {
    let head = read(store, HEAD_KIND, scope)?.unwrap_or_default();
    let seq = head.sequence;
    let next = seq.checked_add(1).context("review sequence exhausted")?;
    ensure!(
        read(store, REVISION_KIND, &revision_key(scope, next))?.is_none(),
        "missing or stale review policy head for {scope}"
    );
    let start = saved.map_or(seq, |s| s.sequence);
    let changes = seq
        .checked_sub(start)
        .context("review policy rolled back")?;
    *remaining = remaining
        .checked_sub(changes)
        .context("too many review changes")?;
    let mut highest = head.minimum;
    for n in start.max(1)..=seq {
        let row = read(store, REVISION_KIND, &revision_key(scope, n))?
            .with_context(|| format!("missing review revision {n} for {scope}"))?;
        ensure!(
            row.sequence == n
                && (n != seq || row == head)
                && !saved.is_some_and(|s| s.sequence == n && row != s),
            "inconsistent review revision {n} for {scope}"
        );
        if let Some(trace) = origins.as_deref_mut() {
            trace.observe(scope, row);
        }
        highest = highest.strengthen(row.minimum);
    }
    Ok((head, highest))
}

/// Only the engine's persisted session supplies this snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewPolicy {
    pub minimum: ReviewMinimum,
    run: String,
    launch: String,
    repo: Option<String>,
    seen: BTreeMap<String, ReviewSetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origins: Option<Origins>,
}

/// The exact immutable change, so the UI can look up its audit entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RuleOff {
    pub by: String,
    pub at: i64,
    pub sequence: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewRelease {
    pub by: String,
    pub at: i64,
    pub rule_off: RuleOff,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    record: ReviewRelease,
    subject: String,
    tree: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    before_work: bool,
}

/// A scope disappearing is not a change to its requirement. Keep the last
/// observed strict revision even after detach. A job-specific floor, or a
/// different kind of minimum, cannot be waived by the other-agent switch.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Origins {
    protected: ReviewMinimum,
    strict: BTreeMap<String, u64>,
    grant: Option<Grant>,
}

impl Origins {
    fn observe(&mut self, scope: &str, setting: ReviewSetting) {
        if setting.minimum == ReviewMinimum::OtherAgent {
            self.strict.insert(scope.into(), setting.sequence);
            self.grant = None;
        } else if !setting.minimum.is_default() {
            self.protected = self.protected.strengthen(setting.minimum);
            self.grant = None;
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Switch {
    scope: String,
    sequence: u64,
    by: String,
    at: i64,
    before: bool,
    after: bool,
}

fn named(by: &str) -> bool {
    !by.is_empty() && by == by.trim() && !by.chars().any(char::is_control)
}

impl ReviewPolicy {
    fn switched_off(&self, store: &dyn GraphRead) -> Result<Option<RuleOff>> {
        let Some(origins) = &self.origins else {
            return Ok(None);
        };
        if self.minimum != ReviewMinimum::OtherAgent
            || !origins.protected.is_default()
            || self.seen.values().any(|s| !s.minimum.is_default())
        {
            return Ok(None);
        }
        let mut latest: Option<RuleOff> = None;
        for (scope, on) in &origins.strict {
            let Some(head) = self.seen.get(scope) else {
                return Ok(None);
            };
            if *on == 0
                || on.checked_add(1) != Some(head.sequence)
                || read(store, REVISION_KIND, &revision_key(scope, *on))?
                    != Some(ReviewSetting {
                        sequence: *on,
                        minimum: ReviewMinimum::OtherAgent,
                    })
            {
                return Ok(None);
            }
            let key = revision_key(scope, head.sequence);
            let kind = "review_minimum_change";
            let symbol = synthetic_symbol(kind, &key);
            let Some(row) = store.get_node(&symbol)? else {
                return Ok(None);
            };
            let Ok(change) =
                serde_json::from_value::<Switch>(serde_json::Value::Object(row.metadata))
            else {
                return Ok(None);
            };
            if row.kind != NodeKind::Other(kind.into())
                || row.symbol != symbol
                || row.name != key
                || change.scope != *scope
                || change.sequence != head.sequence
                || !change.before
                || change.after
                || change.at <= 0
                || !named(&change.by)
            {
                return Ok(None);
            }
            if latest.as_ref().is_none_or(|s| s.at < change.at) {
                latest = Some(RuleOff {
                    by: change.by,
                    at: change.at,
                    sequence: change.sequence,
                    project_id: scope.strip_prefix("project:").map(str::to_owned),
                });
            }
        }
        Ok(latest)
    }
}

impl super::RunAssurance {
    // A release is spent after another raise. The same switch change can
    // never be consumed twice. A later, audited OFF allows a new question.
    fn fresh_off(&self, off: &RuleOff) -> bool {
        self.review_released.as_ref().is_none_or(|last| {
            off.at >= last.at
                && if off.project_id == last.rule_off.project_id {
                    off.sequence > last.rule_off.sequence
                } else {
                    off.at > last.at
                }
        })
    }

    fn live_release(&self) -> Option<&Grant> {
        let grant = self
            .review_snapshot
            .as_ref()?
            .origins
            .as_ref()?
            .grant
            .as_ref()?;
        (self.review_minimum == ReviewMinimum::OtherAgent
            && self.review_released.as_ref() == Some(&grant.record))
        .then_some(grant)
    }

    /// Read after policy refresh. An authenticated release changes no
    /// workflow obligation, no saved verdict and no delivery authorization.
    pub fn effective_review_minimum(&self) -> ReviewMinimum {
        if self.live_release().is_some() {
            ReviewMinimum::default()
        } else {
            self.review_minimum
        }
    }

    pub(crate) fn released_review_for_tree(&self, tree: Option<&str>) -> bool {
        self.live_release()
            .is_some_and(|g| g.before_work || g.tree.as_deref() == tree)
    }
}

pub(crate) fn releasable(
    store: &dyn GraphRead,
    session: &crate::domain::AgentSession,
) -> Result<Option<RuleOff>> {
    let run = &session.assurance;
    let Some(old) = run.review_snapshot.as_ref() else {
        return Ok(None);
    };
    if old.minimum != run.review_minimum {
        return Ok(None);
    }
    let now = for_run(
        store,
        &session.id,
        session.project_id.as_deref(),
        session.repo_ref.as_deref(),
        Some(run.review_minimum),
        Some(old),
    )?;
    // A held opening may span more than one switch cycle. for_run checked
    // every revision and retained each scope's most recent raise. Only a
    // fresh answer can consume the latest audited OFF, never a prior grant.
    if (!old.minimum.is_default() && old.minimum != ReviewMinimum::OtherAgent)
        || now.origins.as_ref().is_some_and(|trace| {
            trace
                .strict
                .keys()
                .any(|scope| !old.seen.contains_key(scope))
        })
    {
        return Ok(None);
    }
    Ok(now.switched_off(store)?.filter(|off| run.fresh_off(off)))
}

// Bind each plan entry once. A step waiting for its first dispatch has
// no stamp yet. Use the exact accepted revision it will receive, without
// reassigning any completed work to a newer revision.
fn release_step<'a>(
    session: &crate::domain::AgentSession,
    unit: &'a crate::domain::WorkUnit,
) -> Result<(&'a str, u32, Option<u32>, String)> {
    let revision = if unit.last_attempt.is_none() && unit.plan_rev.is_none() {
        session.dispatch_revision()
    } else {
        unit.plan_rev
    };
    Ok((
        &unit.id,
        unit.ord,
        revision,
        super::bom::definition_digest(unit)?,
    ))
}

/// A release authorizes only the saved work. A later delivery may create a
/// receipt of its own, but a different plan, intent, item or attempt cannot
/// inherit this exception. No output text is added to the record.
fn materials(
    store: &dyn GraphRead,
    session: &crate::domain::AgentSession,
    units: &[crate::domain::WorkUnit],
    tree: Option<&str>,
) -> Result<Option<String>> {
    use super::ReviewOutcome;
    use crate::domain::UnitStatus;
    use sha2::{Digest, Sha256};

    let intent = super::bom::intent(session)?;
    let mut binding = Sha256::new();
    binding.update(serde_json::to_vec(&(
        &session.id,
        &intent,
        &session.assurance.required,
        &session.assurance.mode,
        &session.assurance.parties,
        session.dispatch_revision(),
        tree,
    ))?);
    let mut last_tree = None;
    let mut completed = false;
    for unit in units {
        binding.update(serde_json::to_vec(&release_step(session, unit)?)?);
        if crate::deliver_lift::is_deliver_unit(unit) {
            continue;
        }
        let (Some(attempt), Some(receipt)) = (unit.last_attempt, unit.assurance.as_ref()) else {
            return Ok(None);
        };
        if unit.status != UnitStatus::Done || unit.denial.is_some() || attempt != receipt.attempt {
            return Ok(None);
        }
        let Some(record) = super::validation::event_for(store, session, unit)? else {
            return Ok(None);
        };
        if record.assigned_seat != unit.assigned_cli
            || record.facts.tree != receipt.tree
            || record.deterministic_pass == Some(false)
            || record.evaluator_policy_pass == Some(false)
            || record.facts.repository.as_ref().is_some_and(|r| {
                !r.report_passed && (!r.missing_boundary || unit.repo_checks_floor)
            })
            || record
                .facts
                .judgments
                .iter()
                .any(|j| j.decision.outcome == ReviewOutcome::ChangesRequested)
            || (unit.tool_cmd.is_none()
                && !crate::execute_wrapped::is_engine_internal(unit)
                && record.output_digest.is_none())
        {
            return Ok(None);
        }
        completed = true;
        if let Some(t) = receipt
            .tree
            .as_deref()
            .or_else(|| unit.worktree_baseline.as_ref().map(|b| b.tree.as_str()))
        {
            last_tree = Some(t)
        }
        binding.update(serde_json::to_vec(&(
            record.occurrence,
            record.evaluation,
            attempt,
            &record.output_digest,
            record.output_attempt,
            &record.facts,
            &unit.review_edits,
            &unit.authored_by,
        ))?);
    }
    if !completed || tree.is_some() && tree != last_tree {
        return Ok(None);
    }
    Ok(Some(format!("{:x}", binding.finalize())))
}

/// Before the first assignment, only this job's unchanged plan and intent
/// can be released. Subsequent work still needs its own delivery approval.
fn plan_subject(
    session: &crate::domain::AgentSession,
    units: &[crate::domain::WorkUnit],
) -> Result<String> {
    use sha2::{Digest, Sha256};
    let steps = units
        .iter()
        .map(|u| release_step(session, u))
        .collect::<Result<Vec<_>>>()?;
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(
            &session.id,
            super::bom::intent(session)?,
            &session.project_id,
            &session.repo_ref,
            &session.assurance.mode,
            &session.assurance.required,
            &session.assurance.parties,
            session.dispatch_revision(),
            steps,
        ))?)
    ))
}

/// Called on a refreshed private copy, in both listing and answering. A
/// normal workflow review remains owed. This code never creates a PASS.
pub(crate) fn prepare_release(
    store: &dyn GraphRead,
    session: &mut crate::domain::AgentSession,
    units: &[crate::domain::WorkUnit],
    tree: Option<&str>,
    off: RuleOff,
    by: &str,
    at: i64,
) -> Result<bool> {
    use super::{bom, review};
    use crate::{standin::Role, workflow::PhaseRole};
    if !named(by)
        || at < off.at
        || !session.assurance.fresh_off(&off)
        || session.assurance.review_minimum != ReviewMinimum::OtherAgent
        || !crate::document_rules::current(session, units)
    {
        return Ok(false);
    }
    let before_work = session.unit_ix == 0 && session.assurance.pending_stand_in.is_some();
    let subject = if before_work {
        if units.is_empty()
            || units
                .iter()
                .any(|u| u.last_attempt.is_some() || u.assurance.is_some())
            || !bom::history::read(store, &session.id)?.is_empty()
        {
            return Ok(false);
        }
        plan_subject(session, units)?
    } else {
        let Some(subject) = materials(store, session, units, tree)? else {
            return Ok(false);
        };
        let coverage = bom::coverage(store, session, tree, ReviewMinimum::OtherAgent)?;
        if coverage.missing.is_none() || coverage.targets.is_empty() {
            return Ok(false);
        }
        subject
    };
    let record = ReviewRelease {
        by: by.into(),
        at,
        rule_off: off,
    };
    let Some(snapshot) = session.assurance.review_snapshot.as_mut() else {
        return Ok(false);
    };
    if snapshot.switched_off(store)?.as_ref() != Some(&record.rule_off) {
        return Ok(false);
    }
    let Some(origins) = snapshot.origins.as_mut() else {
        return Ok(false);
    };
    origins.grant = Some(Grant {
        record: record.clone(),
        subject,
        before_work,
        tree: tree.map(str::to_owned),
    });
    session.assurance.review_released = Some(record);
    for unit in units {
        let Some(receipt) = unit.assurance.as_ref() else {
            continue;
        };
        let valid = |role| {
            receipt.reviews.iter().any(|r| {
                r.role == role && review::current(store, &session.assurance, units, unit, r, None)
            })
        };
        if (unit.role == PhaseRole::Evaluator && !valid(Role::Evaluator))
            || (unit.qe_review.is_some() && !valid(Role::QeReviewer))
        {
            return Ok(false);
        }
    }
    session.assurance.delivery_decision = None;
    Ok(true)
}

/// Check the prepared grant on the answer transaction. Refresh compares every
/// source and revision, the audited switch and the work the grant was made for.
/// Do not silently replace the candidate with one based on a newer setting.
pub(crate) fn recheck_release(
    store: &dyn GraphRead,
    prepared: &mut crate::domain::AgentSession,
) -> Result<()> {
    ensure!(
        prepared.assurance.live_release().is_some() && !refresh(store, prepared)?,
        "REVIEW_REQUIRED: the review policy or work changed before release. Read the gate again."
    );
    Ok(())
}

fn add_repo_projects(
    store: &dyn GraphRead,
    projects: &mut Vec<String>,
    repo_ref: Option<&str>,
) -> Result<()> {
    if let Some(id) = repo_ref {
        ensure!(
            !id.is_empty() && id.trim() == id && !id.chars().any(char::is_control),
            "invalid registered repo"
        );
        projects.extend(crate::project::member_projects(store, "crew.repo", id)?);
        projects.sort();
        projects.dedup();
    }
    Ok(())
}

/// Preview and preflight have no run identity or saved history. Read the same current
/// scopes as launch, without borrowing membership from an invented run ID.
pub(crate) fn prospective_minimum(
    store: &dyn GraphRead,
    project: Option<&str>,
    repo_ref: Option<&str>,
) -> Result<ReviewMinimum> {
    let mut projects = project.map(str::to_owned).into_iter().collect();
    add_repo_projects(store, &mut projects, repo_ref)?;
    let mut minimum = ReviewSetting::current(store, "installation")?.minimum;
    for id in projects {
        let scope = scope_key(Some(&id))?;
        minimum = minimum.strengthen(ReviewSetting::current(store, &scope)?.minimum);
    }
    Ok(minimum)
}

/// Pass `None` for prior only at launch. The optional job requirement can only
/// raise the floor. Use the session's original project and registered repo ID.
pub(crate) fn for_run(
    store: &dyn GraphRead,
    run_id: &str,
    launch_project: Option<&str>,
    repo_ref: Option<&str>,
    job: Option<ReviewMinimum>,
    prior: Option<&ReviewPolicy>,
) -> Result<ReviewPolicy> {
    ensure!(!run_id.trim().is_empty(), "missing review policy run");
    let launch = scope_key(launch_project)?;
    let mut minimum = job.unwrap_or_default();
    if let Some(old) = prior {
        ensure!(
            old.run == run_id
                && old.launch == launch
                && old.repo.as_deref() == repo_ref
                && old.seen.contains_key("installation")
                && old.seen.contains_key(&launch)
                && old.seen.values().all(|s| {
                    s.minimum <= old.minimum && (s.sequence > 0 || *s == ReviewSetting::default())
                }),
            "invalid saved review policy"
        );
        minimum = minimum.strengthen(old.minimum);
    }
    let mut origins = prior
        .and_then(|old| old.origins.clone())
        .unwrap_or_default();
    // Older snapshots with no provable source stay strict. An explicit job
    // floor never becomes a project switch, even at the same strength.
    if let Some(old) = prior.filter(|p| p.origins.is_none()) {
        for (scope, row) in &old.seen {
            origins.observe(scope, *row)
        }
        // A legacy snapshot cannot rule out a coincident job-specific floor.
        origins.protected = old.minimum;
    }
    if let Some(floor) = job.filter(|m| prior.is_none_or(|old| *m > old.minimum)) {
        origins.protected = origins.protected.strengthen(floor);
    }
    let mut projects =
        crate::plan_gate::StoreRules::for_run(store, run_id, launch_project, false)?.projects;
    add_repo_projects(store, &mut projects, repo_ref)?;
    let mut seen = BTreeMap::new();
    let mut remaining = MAX_CHANGES;
    for project in std::iter::once(None).chain(projects.iter().map(|p| Some(p.as_str()))) {
        let scope = scope_key(project)?;
        let saved = prior.and_then(|old| old.seen.get(&scope).copied());
        let (head, highest) = sample(store, &scope, saved, &mut remaining, Some(&mut origins))?;
        minimum = minimum.strengthen(highest);
        seen.insert(scope, head);
    }
    if prior.is_some_and(|old| old.seen != seen) {
        origins.grant = None
    }
    Ok(ReviewPolicy {
        minimum,
        origins: Some(origins),
        run: run_id.into(),
        launch,
        repo: repo_ref.map(str::to_owned),
        seen,
    })
}

/// This installation-wide switch controls human sign-off on external delivery
/// without a verified independent reviewer. It cannot change the review floor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryApprovalView {
    pub required: bool,
    pub sequence: u32,
}

const DELIVERY: &str = "delivery_approval";
const DELIVERY_CHANGE: &str = "delivery_approval_change";

pub(crate) fn approval(store: &dyn GraphRead) -> Result<DeliveryApprovalView> {
    let read = |kind: &str, key: &str| store.get_node(&synthetic_symbol(kind, key));
    let Some(head) = read(DELIVERY, "installation")? else {
        ensure!(
            read(DELIVERY_CHANGE, "1")?.is_none(),
            "missing delivery approval setting"
        );
        return Ok(DeliveryApprovalView {
            required: true,
            sequence: 0,
        });
    };
    let v: DeliveryApprovalView = serde_json::from_value(serde_json::Value::Object(head.metadata))?;
    let change = read(DELIVERY_CHANGE, &v.sequence.to_string())?
        .context("missing delivery approval revision")?;
    ensure!(
        v.sequence != 0
            && change.metadata.get("after").and_then(|v| v.as_bool()) == Some(v.required)
            && change.metadata.get("sequence").and_then(|v| v.as_u64())
                == Some(u64::from(v.sequence))
            && read(DELIVERY_CHANGE, &(u64::from(v.sequence) + 1).to_string())?.is_none(),
        "inconsistent delivery approval revision"
    );
    Ok(v)
}

pub(crate) fn set_approval(
    store: &mut dyn wicked_apps_core::GraphStore,
    required: bool,
    expected: u32,
    actor: &str,
) -> Result<DeliveryApprovalView> {
    ensure!(
        !actor.is_empty() && actor.trim() == actor && !actor.chars().any(char::is_control),
        "a verified administrator identity is required"
    );
    let previous = approval(store)?;
    ensure!(
        previous.sequence == expected,
        "REVIEW_POLICY_STALE: reload delivery approvals"
    );
    if previous.required == required {
        return Ok(previous);
    }
    let sequence = expected
        .checked_add(1)
        .context("delivery approval sequence exhausted")?;
    let next = DeliveryApprovalView { required, sequence };
    let make = |kind: &str, key: &str| {
        Node::new(
            synthetic_symbol(kind, key),
            NodeKind::Other(kind.into()),
            key.to_owned(),
            Language::new(SYMBOL_SCHEME),
            Location::new(format!("{kind}/{key}"), Span::ZERO),
        )
    };
    let mut head = make(DELIVERY, "installation");
    head.metadata = serde_json::to_value(next)?
        .as_object()
        .context("invalid setting")?
        .clone();
    let mut change = make(DELIVERY_CHANGE, &sequence.to_string());
    change.metadata = serde_json::json!({
        "sequence":sequence,"by":actor,"at":crate::interaction::now_millis(),
        "before":previous.required,"after":required
    })
    .as_object()
    .context("invalid audit record")?
    .clone();
    crate::domain::put_nodes(store, &[head, change])?;
    Ok(next)
}

/// The locally configured choice and the minimum once installation policy applies.
/// Scope membership and audit identities never leave through this response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewMinimumView {
    pub required: bool,
    pub sequence: u32,
    pub effective_required: bool,
}

pub(crate) fn view(store: &dyn GraphRead, project: Option<&str>) -> Result<ReviewMinimumView> {
    let scope = scope_key(project)?;
    if let Some(id) = project {
        ensure!(
            crate::project::get_project(store, id)?.is_some(),
            "REVIEW_PROJECT_UNKNOWN: unknown review policy project"
        );
    }
    let local = ReviewSetting::current(store, &scope)?;
    let required = local.minimum == ReviewMinimum::OtherAgent;
    let inherited = project.is_some()
        && ReviewSetting::current(store, "installation")?.minimum == ReviewMinimum::OtherAgent;
    Ok(ReviewMinimumView {
        required,
        sequence: local
            .sequence
            .try_into()
            .context("invalid review policy sequence")?,
        effective_required: required || inherited,
    })
}

/// Called only by the host's authorized administrative path, on the single writer.
/// Compare the exact revision displayed to the administrator. Save the change
/// record and scope setting in a single graph commit before acknowledging it.
pub(crate) fn set(
    store: &mut dyn wicked_apps_core::GraphStore,
    project: Option<&str>,
    required: bool,
    expected_sequence: u32,
    actor: &str,
) -> Result<ReviewMinimumView> {
    ensure!(
        !actor.is_empty() && actor.trim() == actor && !actor.chars().any(char::is_control),
        "a verified administrator identity is required"
    );
    let previous = view(store, project)?;
    if let Some(id) = project {
        ensure!(
            crate::project::get_project(store, id)?
                .is_some_and(|p| p.status == crate::project::ProjectStatus::Active),
            "REVIEW_PROJECT_ARCHIVED: restore this project before editing its review requirement"
        );
    }
    ensure!(
        previous.sequence == expected_sequence,
        "REVIEW_POLICY_STALE: reload the current review requirement"
    );
    if previous.required == required {
        return Ok(previous);
    }
    let scope = scope_key(project)?;
    let sequence = previous
        .sequence
        .checked_add(1)
        .context("review policy revision exhausted")?;
    let setting = ReviewSetting {
        sequence: sequence.into(),
        minimum: if required {
            ReviewMinimum::OtherAgent
        } else {
            ReviewMinimum::default()
        },
    };
    let [head, revision] = setting.nodes(&scope)?;
    let audit_kind = "review_minimum_change";
    let key = revision_key(&scope, setting.sequence);
    let mut audit = Node::new(
        synthetic_symbol(audit_kind, &key),
        NodeKind::Other(audit_kind.into()),
        key.clone(),
        Language::new(SYMBOL_SCHEME),
        Location::new(format!("{audit_kind}/{key}"), Span::ZERO),
    );
    ensure!(
        store.get_node(&revision.symbol)?.is_none() && store.get_node(&audit.symbol)?.is_none(),
        "existing review revision cannot be replaced"
    );
    audit.metadata = serde_json::json!({
        "scope":scope, "sequence":sequence, "by":actor, "at":crate::interaction::now_millis(),
        "before":previous.required,"after":required
    })
    .as_object()
    .context("invalid review audit record")?
    .clone();
    crate::domain::put_nodes(store, &[revision, head, audit])?;
    view(store, project)
}

/// Sample the boundary in the same batch as a change to project membership.
/// A job keeps its high-water mark, but no longer follows future changes to a
/// project it has left. Launch membership is permanent for that job.
pub(crate) fn observe_membership(
    store: &dyn GraphRead,
    run: &mut crate::domain::AgentSession,
    member: &crate::project::ProjectMember,
) -> Result<bool> {
    let prior = run.assurance.review_snapshot.clone();
    refresh(store, run)?;
    let snapshot = run
        .assurance
        .review_snapshot
        .as_mut()
        .context("missing review policy")?;
    let key = scope_key(Some(&member.project_id))?;
    if member.detached_at.is_none() {
        let current = ReviewSetting::current(store, &key)?;
        snapshot.minimum = snapshot.minimum.strengthen(current.minimum);
        if let Some(trace) = snapshot.origins.as_mut() {
            trace.observe(&key, current);
        }
        snapshot.seen.insert(key, current);
    } else if snapshot.launch != key {
        let other_source = if member.member_kind == crate::project::MEMBER_KIND_RUN {
            run.repo_ref.as_deref().map(|id| ("crew.repo", id))
        } else {
            Some((crate::project::MEMBER_KIND_RUN, run.id.as_str()))
        };
        let retained = other_source
            .map(|(kind, id)| crate::project::member_projects(store, kind, id))
            .transpose()?
            .is_some_and(|ids| ids.contains(&member.project_id));
        if !retained {
            snapshot.seen.remove(&key);
        }
    }
    if prior.as_ref().is_some_and(|old| old.seen != snapshot.seen) {
        if let Some(trace) = snapshot.origins.as_mut() {
            trace.grant = None
        }
    }
    run.assurance.review_minimum = snapshot.minimum;
    Ok(prior.as_ref() != Some(snapshot))
}

/// Called on the single writer. The launch saves the new session in its usual
/// transaction. Later readings must be durable before a worker is dispatched.
pub(crate) fn refresh(
    store: &dyn GraphRead,
    run: &mut crate::domain::AgentSession,
) -> Result<bool> {
    let contract = &run.assurance;
    let mut next = for_run(
        store,
        &run.id,
        run.project_id.as_deref(),
        run.repo_ref.as_deref(),
        Some(contract.review_minimum),
        contract.review_snapshot.as_deref(),
    )?;
    if let Some(grant) = next.origins.as_ref().and_then(|o| o.grant.as_ref()) {
        let units = crate::domain::review_units(store, &run.id)?;
        let current = if grant.before_work {
            Some(plan_subject(run, &units)?)
        } else {
            materials(store, run, &units, grant.tree.as_deref())?
        };
        if contract.review_released.as_ref() != Some(&grant.record)
            || next.switched_off(store)?.as_ref() != Some(&grant.record.rule_off)
            || current.as_deref() != Some(grant.subject.as_str())
        {
            if let Some(trace) = next.origins.as_mut() {
                trace.grant = None
            }
        }
    }
    let contract = &mut run.assurance;
    if contract.review_snapshot.as_deref() == Some(&next) {
        return Ok(false);
    }
    contract.review_minimum = next.minimum;
    contract.review_snapshot = Some(Box::new(next));
    Ok(true)
}

pub(crate) fn refresh_saved(
    store: &mut dyn wicked_apps_core::GraphStore,
    run: &mut crate::domain::AgentSession,
) -> Result<()> {
    use wicked_apps_core::ToNode;
    if refresh(store, run)? {
        crate::domain::put_node(store, run.to_node())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::ReviewMinimum::*;
    use super::*;
    use crate::domain::{put_node, put_nodes};
    use crate::project::{
        attach_member, create_project, detach_member, MemberSpec, MEMBER_KIND_RUN,
    };
    use wicked_apps_core::{open_store, SqliteStore};

    fn store() -> SqliteStore {
        open_store(Some(":memory:")).unwrap()
    }

    fn pair(scope: &str, sequence: u64, minimum: ReviewMinimum) -> [Node; 2] {
        ReviewSetting { sequence, minimum }.nodes(scope).unwrap()
    }

    #[test]
    fn launch_plus_live_membership_and_job_only_strengthen() -> Result<()> {
        let mut db = store();
        let p = create_project(&mut db, "live", None, 1)?;
        let key = scope_key(Some(&p.id))?;
        put_nodes(&mut db, &pair("installation", 1, NoExtraRequirement))?;
        put_nodes(&mut db, &pair("project:start", 1, FreshSession))?;
        put_nodes(&mut db, &pair(&key, 1, OtherAgent))?;
        let read = |db: &SqliteStore, prior: Option<&ReviewPolicy>| {
            for_run(db, "run", Some("start"), None, None, prior)
        };
        let first = read(&db, None)?;
        assert_eq!(first.minimum, FreshSession);
        let (member, _) = attach_member(
            &mut db,
            MemberSpec {
                project_id: p.id.clone(),
                member_kind: MEMBER_KIND_RUN.into(),
                member_ref: "run".into(),
                meta: None,
                attached_by: "test".into(),
            },
            2,
        )?;
        let raised = read(&db, Some(&first))?;
        assert_eq!(raised.minimum, OtherAgent);
        assert!(detach_member(&mut db, &p.id, &member.id, 3)?);
        assert_eq!(read(&db, Some(&raised))?.minimum, OtherAgent);
        assert_eq!(read(&db, None)?.minimum, FreshSession);
        let job = for_run(&db, "new", None, None, Some(OtherAgent), None)?;
        let resumed = for_run(&db, "new", None, None, None, Some(&job))?;
        assert_eq!(resumed.minimum, OtherAgent);
        Ok(())
    }

    #[test]
    fn repo_membership_applies_without_a_launch_project() -> Result<()> {
        let mut db = store();
        let p = create_project(&mut db, "scoped", None, 1)?;
        attach_member(
            &mut db,
            MemberSpec {
                project_id: p.id.clone(),
                member_kind: "crew.repo".into(),
                member_ref: "r".into(),
                meta: None,
                attached_by: "test".into(),
            },
            2,
        )?;
        put_nodes(&mut db, &pair(&scope_key(Some(&p.id))?, 1, OtherAgent))?;
        assert_eq!(prospective_minimum(&db, None, None)?, NoExtraRequirement);
        assert_eq!(prospective_minimum(&db, Some(&p.id), None)?, OtherAgent);
        assert_eq!(prospective_minimum(&db, None, Some("r"))?, OtherAgent);
        assert!(prospective_minimum(&db, None, Some(" ")).is_err());
        let scoped = for_run(&db, "job", None, Some("r"), None, None)?;
        assert_eq!(scoped.minimum, OtherAgent);
        assert!(for_run(&db, "job", None, None, None, Some(&scoped)).is_err());
        Ok(())
    }

    #[test]
    fn transient_raise_survives_restart_but_does_not_bind_new_jobs() -> Result<()> {
        let mut db = store();
        let start = for_run(&db, "run", None, None, None, None)?;
        assert_eq!(start.minimum, NoExtraRequirement);
        let restored = serde_json::from_slice(&serde_json::to_vec(&start)?)?;
        put_nodes(&mut db, &pair("installation", 1, OtherAgent))?;
        put_nodes(&mut db, &pair("installation", 2, FreshSession))?;
        let updated = for_run(&db, "run", None, None, None, Some(&restored))?;
        assert_eq!(updated.minimum, OtherAgent);
        let new = for_run(&db, "new", None, None, None, None)?;
        assert_eq!(new.minimum, FreshSession);
        assert!(for_run(&db, "another", None, None, None, Some(&updated)).is_err());
        assert!(for_run(&db, "run", Some("other"), None, None, Some(&updated)).is_err());
        Ok(())
    }

    #[test]
    fn missing_replaced_stale_or_damaged_revisions_hold() -> Result<()> {
        let mut db = store();
        let scope = "installation";
        put_nodes(&mut db, &pair(scope, 1, FreshSession))?;
        let first = for_run(&db, "run", None, None, None, None)?;
        let held = |db: &SqliteStore| for_run(db, "run", None, None, None, Some(&first)).is_err();
        put_nodes(&mut db, &pair(scope, 3, FreshSession))?;
        assert!(held(&db)); // missing revision 2
        put_nodes(&mut db, &pair(scope, 2, OtherAgent))?;
        assert!(held(&db)); // head 2 while revision 3 exists
        put_nodes(&mut db, &pair(scope, 1, NoExtraRequirement))?;
        put_nodes(&mut db, &pair(scope, 3, FreshSession))?;
        assert!(held(&db)); // the saved revision changed
                            // Repair only the first revision. Replacing the current head would
                            // itself be a rollback and must continue to be refused.
        let [_, original] = pair(scope, 1, FreshSession);
        put_node(&mut db, original)?;
        let caught_up = for_run(&db, "run", None, None, None, Some(&first))?;
        assert_eq!(caught_up.minimum, OtherAgent);
        put_nodes(&mut db, &pair(scope, 2 + MAX_CHANGES, FreshSession))?;
        let err = for_run(&db, "run", None, None, None, Some(&first)).unwrap_err();
        assert!(err.to_string().contains("too many review changes"));
        Ok(())
    }

    #[test]
    fn absence_is_distinct_from_a_partial_write_or_malformed_setting() -> Result<()> {
        let mut db = store();
        let scope = "installation";
        let [mut head, revision] = pair(scope, 1, FreshSession);
        put_node(&mut db, revision)?;
        assert!(ReviewSetting::current(&db, scope).is_err());
        for value in [
            serde_json::json!("future"),
            serde_json::Value::Null,
            serde_json::json!("no_extra_requirement"), // head disagrees with revision
        ] {
            head.metadata.insert("minimum".into(), value);
            put_node(&mut db, head.clone())?;
            assert!(ReviewSetting::current(&db, scope).is_err());
        }
        Ok(())
    }
}

#[cfg(test)]
mod release_tests {
    use super::*;
    use crate::actor::sessions_detail_fold_tests::session;
    use crate::domain::put_node;
    use wicked_apps_core::{open_store, ToNode};

    #[test]
    fn release_review_demands_an_audited_switch_for_every_source() -> Result<()> {
        let mut db = open_store(Some(":memory:"))?;
        let project = crate::project::create_project(&mut db, "review", None, 1)?;
        set(&mut db, None, true, 0, "admin")?;
        set(&mut db, Some(&project.id), true, 0, "owner")?;
        let mut job = session("scopes");
        job.project_id = Some(project.id.clone());
        refresh(&db, &mut job)?;
        set(&mut db, None, false, 1, "admin")?;
        assert!(releasable(&db, &job)?.is_none());
        set(&mut db, Some(&project.id), false, 1, "owner")?;
        assert!(releasable(&db, &job)?.is_some());
        // The private cursor survives serialization even when all settings are off.
        refresh(&db, &mut job)?;
        put_node(&mut db, job.to_node())?;
        let saved = crate::domain::get_session(&db, &job.id)?.unwrap();
        assert_eq!(releasable(&db, &saved)?, releasable(&db, &job)?);
        let symbol = synthetic_symbol("review_minimum_change", "2:installation");
        let row = db.get_node(&symbol)?.unwrap();
        for (k, v) in [
            ("sequence", serde_json::json!(1)),
            ("scope", serde_json::json!("project:wrong")),
            ("before", serde_json::json!(false)),
            ("after", serde_json::json!(true)),
            ("by", serde_json::json!("")),
            ("at", serde_json::json!(0)),
        ] {
            let mut bad = row.clone();
            bad.metadata.insert(k.into(), v);
            put_node(&mut db, bad)?;
            assert!(releasable(&db, &saved)?.is_none(), "{k}");
        }
        put_node(&mut db, row)?;
        let first = releasable(&db, &saved)?.unwrap();
        set(&mut db, None, true, 2, "admin")?;
        assert!(releasable(&db, &saved)?.is_none());
        set(&mut db, None, false, 3, "latest")?;
        let last = releasable(&db, &saved)?.unwrap();
        assert_ne!(last, first);
        assert_eq!((last.sequence, last.by.as_str()), (4, "latest"));
        let mut current = saved.clone();
        refresh(&db, &mut current)?;
        assert_ne!(
            current
                .assurance
                .review_snapshot
                .unwrap()
                .switched_off(&db)?,
            Some(first)
        );
        Ok(())
    }

    #[test]
    fn release_review_never_uses_an_unlogged_or_job_floor_drop() -> Result<()> {
        let mut db = open_store(Some(":memory:"))?;
        set(&mut db, None, true, 0, "admin")?;
        let mut explicit = session("explicit");
        explicit.assurance.review_minimum = ReviewMinimum::OtherAgent;
        let mut job = session("unlogged");
        refresh(&db, &mut job)?;
        refresh(&db, &mut explicit)?;
        let invalid = ReviewSetting {
            sequence: 2,
            minimum: ReviewMinimum::default(),
        }
        .nodes("installation")?;
        crate::domain::put_nodes(&mut db, &invalid)?;
        assert!(releasable(&db, &job)?.is_none());
        let mut db = open_store(Some(":memory:"))?;
        set(&mut db, None, true, 0, "admin")?;
        set(&mut db, None, false, 1, "admin")?;
        assert!(releasable(&db, &explicit)?.is_none());
        explicit.assurance.review_snapshot.as_mut().unwrap().origins = None;
        assert!(releasable(&db, &explicit)?.is_none());
        assert!(releasable(&db, &job)?.is_some());
        let mut other = session("ordinary");
        refresh(&db, &mut other)?;
        assert!(releasable(&db, &other)?.is_none());
        Ok(())
    }

    #[test]
    fn release_review_tracks_real_revisions_across_the_first_delivery_dispatch() -> Result<()> {
        use crate::assurance::{bom, AssuranceReceipt};
        use crate::domain::{UnitStatus, WorkUnit};
        let mut db = open_store(Some(":memory:"))?;
        let mut job = session("team");
        job.team_plan = Some(crate::plan_gate::TeamPlanState {
            accepted_rev: 2,
            rev: 2,
            ..Default::default()
        });
        job.unit_ix = 1;
        let mut step = WorkUnit::pending("team:checked", "team", 1, "check");
        step.status = UnitStatus::Done;
        step.tool_cmd = Some(vec!["true".into()]);
        step.plan_rev = Some(1);
        step.last_attempt = Some(0);
        step.assurance = Some(AssuranceReceipt::for_run(&job.assurance, 0));
        bom::history::commit(&mut db, &step, Some(&job), None, Some(true), None)?;
        let mut send = WorkUnit::pending("team:deliver", "team", 2, "send");
        send.tool_cmd = Some(vec!["deliver".into()]);
        let mut units = [step, send];
        let subjects = |job: &crate::domain::AgentSession, units: &[WorkUnit]| -> Result<_> {
            Ok((plan_subject(job, units)?, materials(&db, job, units, None)?))
        };
        let before = subjects(&job, &units)?;
        assert!(before.1.is_some());
        units[1].plan_rev = job.dispatch_revision();
        units[1].last_attempt = Some(0);
        assert_eq!(before, subjects(&job, &units)?);
        for change in 0..4 {
            let (mut changed, mut plan) = (job.clone(), units.clone());
            match change {
                0 => plan[1].plan_rev = Some(3),
                1 => plan[1].tool_cmd = Some(vec!["different command".into()]),
                2 => changed.team_plan.as_mut().unwrap().accepted_rev = 3,
                _ => plan[0].plan_rev = Some(2),
            }
            let after = subjects(&changed, &plan)?;
            assert_ne!(before.0, after.0);
            assert_ne!(before.1, after.1);
        }
        Ok(())
    }

    #[test]
    fn a_completed_step_with_a_negative_judgment_cannot_be_released() -> Result<()> {
        use crate::assurance::{bom, AssuranceReceipt, ReviewCheck, ReviewMethod, ReviewOutcome};
        use crate::domain::{UnitStatus, WorkUnit};
        let mut db = open_store(Some(":memory:"))?;
        let mut job = session("refused");
        job.unit_ix = 1;
        let mut step = WorkUnit::pending("refused:w", "refused", 1, "check");
        step.status = UnitStatus::Done;
        step.tool_cmd = Some(vec!["true".into()]);
        step.last_attempt = Some(0);
        step.assurance = Some(AssuranceReceipt::for_run(&job.assurance, 0));
        let commit = |db: &mut dyn wicked_apps_core::GraphStore, step: &WorkUnit| {
            bom::history::commit(db, step, Some(&job), None, Some(true), None)?;
            materials(db, &job, std::slice::from_ref(step), None)
        };
        assert!(commit(&mut db, &step)?.is_some());
        step.assurance.as_mut().unwrap().reviews.push(ReviewCheck {
            role: crate::standin::Role::Judge,
            ord: step.ord,
            attempt: 0,
            seat: Some("codex".into()),
            method: ReviewMethod::OtherAgent,
            outcome: ReviewOutcome::ChangesRequested,
            accepted: false,
            subject: None,
        });
        assert!(commit(&mut db, &step)?.is_none());
        Ok(())
    }

    #[test]
    fn release_review_binds_the_recorded_work_even_without_a_reviewer() -> Result<()> {
        use crate::assurance::{bom, AssuranceReceipt};
        use crate::domain::{get_session, UnitStatus, WorkUnit};
        use crate::execute::{record_attempt_output, WORK_OUTPUT};
        let mut db = open_store(Some(":memory:"))?;
        set(&mut db, None, true, 0, "admin")?;
        let mut job = session("saved-work");
        job.unit_ix = 1;
        refresh(&db, &mut job)?;
        put_node(&mut db, job.to_node())?;
        let mut step = WorkUnit::pending("saved-work:w", "saved-work", 1, "write");
        step.status = UnitStatus::Done;
        step.role = crate::workflow::PhaseRole::Creator;
        step.last_attempt = Some(0);
        step.assigned_cli = Some("claude".into());
        let mut receipt = AssuranceReceipt::for_run(&job.assurance, 0);
        receipt.executing_seat = step.assigned_cli.clone();
        receipt.tree = Some("tree-v1".into());
        step.assurance = Some(receipt);
        let mut output = Node::new(
            synthetic_symbol(WORK_OUTPUT, &step.id),
            NodeKind::Other(WORK_OUTPUT.into()),
            step.id.clone(),
            Language::new(SYMBOL_SCHEME),
            Location::new("work_output/saved-work:w", Span::ZERO),
        );
        output.metadata = serde_json::json!({
            "session_id":job.id,"unit_id":step.id,"attempt":0,"assigned_cli":"claude",
            "resolution":"resolved","output":"original"
        })
        .as_object()
        .unwrap()
        .clone();
        put_node(&mut db, output.clone())?;
        record_attempt_output(&mut db, &step, 0, "ok", "original")?;
        bom::history::commit(&mut db, &step, Some(&job), None, Some(true), None)?;
        set(&mut db, None, false, 1, "admin")?;
        let off = releasable(&db, &job)?.unwrap();
        refresh(&db, &mut job)?;
        let at = off.at;
        let steps = std::slice::from_ref(&step);
        assert!(!prepare_release(
            &db,
            &mut job.clone(),
            steps,
            Some("tree-v2"),
            off.clone(),
            "pat",
            at
        )?);
        assert!(prepare_release(
            &db,
            &mut job,
            steps,
            Some("tree-v1"),
            off,
            "pat",
            at
        )?);
        put_node(&mut db, job.to_node())?;
        let mut saved = get_session(&db, &job.id)?.unwrap();
        refresh(&db, &mut saved)?;
        assert!(saved.assurance.released_review_for_tree(Some("tree-v1")));
        assert!(!saved.assurance.released_review_for_tree(Some("tree-v2")));
        assert!(step.assurance.as_ref().unwrap().reviews.is_empty());
        assert!(saved.assurance.delivery_decision.is_none());
        let mut changed = saved.clone();
        changed.problem.push_str(" with a new requirement");
        refresh(&db, &mut changed)?;
        assert_eq!(
            changed.assurance.effective_review_minimum(),
            ReviewMinimum::OtherAgent
        );
        let original = output.clone();
        output
            .metadata
            .insert("output".into(), serde_json::json!("different output"));
        put_node(&mut db, output)?;
        refresh(&db, &mut saved)?;
        assert_eq!(
            saved.assurance.effective_review_minimum(),
            ReviewMinimum::OtherAgent
        );
        assert_eq!(
            saved.assurance.review_released,
            job.assurance.review_released
        );
        assert!(recheck_release(&db, &mut job.clone()).is_err());
        put_node(&mut db, original)?;
        recheck_release(&db, &mut job.clone())?;
        // A second writer changed the setting between preparation and
        // the transaction. Even switching it back cannot revive this grant.
        set(&mut db, None, true, 2, "admin")?;
        assert!(recheck_release(&db, &mut job.clone()).is_err());
        set(&mut db, None, false, 3, "admin")?;
        assert!(recheck_release(&db, &mut job.clone()).is_err());
        Ok(())
    }
}
