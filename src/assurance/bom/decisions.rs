//! A delivery can reuse an explicit answer only from the work the person saw.
//! The job store supplies the answer. The gate log must independently agree.
use super::{domain, history, UnitStatus, WorkUnit};
use crate::rule_check::{RuleCheckReport, RuleHow, RuleOrigin, RuleSkip, RuleStatus};
use wicked_apps_core::GraphRead;

/// Keep pre-send answers separate from the later PR-text check. The same work
/// under another commit or another set of instructions needs a new decision.
pub(crate) struct PreSend {
    scope: String,
    approved: bool,
}

impl PreSend {
    pub(crate) fn for_job(
        job: &domain::AgentSession,
        units: &[WorkUnit],
        tree: &str,
        head: &str,
        base: &str,
    ) -> anyhow::Result<Self> {
        let unit = units
            .get(job.unit_ix)
            .ok_or_else(|| anyhow::anyhow!("missing delivery step"))?;
        let revision = crate::actor::rulings_revision(&job.problem, &job.intent_amendments, units);
        let inputs: Vec<_> = units[..job.unit_ix]
            .iter()
            .map(|u| {
                (
                    &u.id,
                    u.plan_rev,
                    u.last_attempt,
                    u.status,
                    u.assurance.as_ref().map(|a| a.attempt),
                )
            })
            .collect();
        let scope = super::digest(&(
            "pre-send",
            &job.id,
            &unit.id,
            unit.plan_rev,
            unit.ord,
            super::definition_digest(unit)?,
            super::intent(job)?,
            revision,
            tree,
            head,
            base,
            inputs,
        ))?;
        let approved = job
            .assurance
            .delivery_decision
            .as_ref()
            .is_some_and(|d| d.approved && d.covers(unit.ord, tree, head));
        Ok(Self { scope, approved })
    }

    pub(crate) fn subject(&self) -> &str {
        &self.scope
    }

    /// Validate the original delivery's own evidence before even looking at
    /// which seats are still eligible. A key on one rule cannot attest another.
    pub(crate) fn matches(&self, report: &RuleCheckReport) -> bool {
        if !self.approved || report.carry_keys.is_empty() {
            return false;
        }
        let mut checked = std::collections::BTreeSet::new();
        for row in &report.rows {
            if row.status == RuleStatus::Deferred {
                continue;
            }
            let Some(key) = &row.evidence_key else {
                continue;
            };
            let Some(saved) = report.carry_keys.get(&row.rule_id) else {
                return false;
            };
            if !checked.insert(&row.rule_id)
                || self.key(&row.rule_id, &row.rule_key, key).as_ref().ok() != Some(saved)
            {
                return false;
            }
        }
        checked.len() == report.carry_keys.len()
    }

    fn key(&self, id: &str, rule: &str, evidence: &str) -> anyhow::Result<String> {
        super::digest(&(&self.scope, id, rule, evidence))
    }

    pub(crate) fn stamp(&self, r: &mut RuleCheckReport) -> anyhow::Result<()> {
        r.carry_keys.clear();
        for v in &r.rows {
            if v.status == RuleStatus::Deferred {
                continue;
            }
            if let Some(ek) = &v.evidence_key {
                r.carry_keys
                    .insert(v.rule_id.clone(), self.key(&v.rule_id, &v.rule_key, ek)?);
            }
        }
        Ok(())
    }

    pub(crate) fn select(&self, unit: &mut WorkUnit) {
        unit.rule_skips.retain_mut(|s| {
            let fits = self.approved
                && s.ord == Some(unit.ord)
                && !s.by.trim().is_empty()
                && !s.reason.trim().is_empty()
                && s.carry_key.is_some()
                && s.evidence_key != crate::rule_check::no_evidence_key()
                && s.carry_key == self.key(&s.rule_id, &s.rule_key, &s.evidence_key).ok();
            // In this transient dispatch copy only, match the fresh rule and
            // evidence keys exactly. A shared seat attempt is never sufficient.
            s.seat_attempt = None;
            s.carry_key = None;
            fits
        });
    }
}

pub(crate) struct Answer<'a> {
    pub skip: &'a RuleSkip,
    pub change_key: &'a str,
    pub occurrence: u64,
}

/// Bind the operator's original decision and the assessed material as one fact.
/// No instructions, paths or operator text are duplicated in the timeline.
pub(in crate::assurance) fn binding(unit: &WorkUnit) -> anyhow::Result<Option<String>> {
    if unit.rule_skips.is_empty() {
        return Ok(None);
    }
    let snapshot = unit.worktree_baseline.as_ref().map(|s| (&s.tree, &s.head));
    super::digest(&(
        snapshot,
        &unit.run_base_commit,
        &unit.rule_skips,
        unit.rule_check
            .as_ref()
            .map(|r| (&r.change_key, &r.carry_keys)),
    ))
    .map(Some)
}

fn operator_skip(rule: &crate::rule_check::RuleVerdict, s: &RuleSkip, ord: u32) -> bool {
    !s.by.trim().is_empty()
        && !s.reason.trim().is_empty()
        && s.ord == Some(ord)
        && !s.evidence_key.is_empty()
        && rule.status == RuleStatus::Skipped
        && rule.how == RuleHow::Operator
        && rule.origin == Some(RuleOrigin::Operator)
        && s.rule_id == rule.rule_id
        && s.rule_key == rule.rule_key
        && rule.skip_source.is_none()
        && rule.evidence_key.as_ref() == Some(&s.evidence_key)
}

/// Describing a saved decision never gives it permission to transfer.
pub(in crate::assurance) fn recorded<'a>(
    u: &'a WorkUnit,
    gate: &history::GateRecord,
    rule: &crate::rule_check::RuleVerdict,
) -> Option<&'a RuleSkip> {
    let attempt = u
        .requested_rejudge
        .as_ref()
        .filter(|r| r.consumed)
        .map_or(gate.attempt, |r| r.attempt);
    u.rule_skips.iter().rev().find(|s| {
        operator_skip(rule, s, gate.ord)
            && (s.seat_attempt == Some(attempt)
                || (s.carry_key.is_some()
                    && u.rule_check
                        .as_ref()
                        .and_then(|r| r.carry_keys.get(&s.rule_id))
                        == s.carry_key.as_ref()))
    })
}

/// A transferred answer is readable only if the checker named it and
/// both the later fact and its original, separately sealed gate agree.
/// The two gates may read different evidence (such as the accumulated
/// step record). This is deliberately not a check for future permission.
pub(in crate::assurance) fn transferred<'a>(
    store: &dyn GraphRead,
    run: &domain::AgentSession,
    units: &'a [WorkUnit],
    target: &history::GateRecord,
    rule: &crate::rule_check::RuleVerdict,
) -> anyhow::Result<Option<&'a RuleSkip>> {
    original(store, run, units, target.ord, rule, |seen| {
        seen < target.occurrence
    })
}

// A held target has no gate occurrence. Its worker recorded the exact
// source gate it accepted. In both cases require the full original proof.
fn original<'a>(
    store: &dyn GraphRead,
    run: &domain::AgentSession,
    units: &'a [WorkUnit],
    target_ord: u32,
    rule: &crate::rule_check::RuleVerdict,
    check: impl FnOnce(u64) -> bool,
) -> anyhow::Result<Option<&'a RuleSkip>> {
    let Some(key) = rule.skip_source.as_deref() else {
        return Ok(None);
    };
    if rule.status != RuleStatus::Skipped
        || rule.how != RuleHow::Operator
        || rule.origin != Some(RuleOrigin::Operator)
    {
        return Ok(None);
    }
    let mut sources = units
        .iter()
        .take_while(|u| u.ord != target_ord)
        .filter(|u| u.status == UnitStatus::Done && u.session_id == run.id)
        .flat_map(|u| {
            u.rule_skips.iter().filter_map(move |s| {
                (s.ord == Some(u.ord)
                    && s.rule_id == rule.rule_id
                    && s.rule_key == rule.rule_key
                    && s.instruction.is_none()
                    && s.source().as_deref() == Some(key))
                .then_some((u, s))
            })
        });
    let Some((unit, source)) = sources.next() else {
        return Ok(None);
    };
    if sources.next().is_some() {
        return Ok(None);
    }
    let (Some(report), Some(gate)) = (
        &unit.rule_check,
        super::super::validation::event_for(store, run, unit)?,
    ) else {
        return Ok(None);
    };
    if check(gate.occurrence)
        && gate.rule_decision_digest.is_some()
        && gate.rule_decision_digest == binding(unit)?
        && report.rows.iter().any(|row| {
            recorded(unit, &gate, row) == Some(source)
                && gate.facts.confirmation(&report.rows, row).is_some()
        })
    {
        return Ok(Some(source));
    }
    Ok(None)
}

fn answered(gate: &history::GateRecord, report: &RuleCheckReport, s: &RuleSkip) -> bool {
    let Some(carry) = &s.carry_key else {
        return false;
    };
    let mut original = report.rows.iter().filter(|r| r.rule_id == s.rule_id);
    let Some(r) = original.next() else {
        return false;
    };
    original.next().is_none()
        && operator_skip(r, s, gate.ord)
        && s.instruction.is_none()
        && s.evidence_key != crate::rule_check::no_evidence_key()
        && report.carry_keys.get(&s.rule_id) == Some(carry)
        && gate.facts.confirmation(&report.rows, r).is_some()
        && gate
            .facts
            .rules
            .iter()
            .filter(|f| f.rule_key == s.rule_key)
            .count()
            == 1
}

pub(crate) fn standing<'a>(
    store: &dyn GraphRead,
    job: &domain::AgentSession,
    units: &'a [WorkUnit],
    tree: &str,
    head: &str,
    base: &str,
) -> anyhow::Result<Vec<Answer<'a>>> {
    let Some((target, source)) = job
        .unit_ix
        .checked_sub(1)
        .and_then(|ix| units.get(job.unit_ix).zip(units.get(ix)))
    else {
        return Ok(vec![]);
    };
    // No intervening agent, tool or new review may add work or a contrary judgment.
    if source.status != UnitStatus::Done
        || source.rule_skips.is_empty()
        || !crate::deliver_lift::is_deliver_unit(target)
        || source.run_base_commit.as_deref() != Some(base)
        || source
            .worktree_baseline
            .as_ref()
            .is_none_or(|snap| snap.tree != tree || snap.head != head)
        || !job
            .assurance
            .delivery_decision
            .as_ref()
            .is_some_and(|d| d.approved && d.covers(target.ord, tree, head))
    {
        return Ok(vec![]);
    }
    let Some((attempt, report)) = source.last_attempt.zip(source.rule_check.as_ref()) else {
        return Ok(vec![]);
    };
    let Some(change_key) = report.change_key.as_deref().filter(|k| !k.is_empty()) else {
        return Ok(vec![]);
    };
    let Some(gate) = history::latest(store, &job.id, source, attempt)? else {
        return Ok(vec![]);
    };
    if gate.status != UnitStatus::Done
        || gate.attempt != attempt
        || gate.facts.attempt != attempt
        || gate.unit_id != source.id
        || gate.revision != source.plan_rev
        || gate.ord != source.ord
        || gate.rule_decision_digest.is_none()
        || gate.rule_decision_digest != binding(source)?
        || gate.intent_digest.as_ref() != Some(&super::intent(job)?)
        || gate.definition_digest != super::definition_digest(source)?
        || gate.output_digest.is_none()
        || (gate.output_digest.clone(), gate.output_attempt) != super::output(store, source)
        || gate.deterministic_pass == Some(false)
        || gate.evaluator_policy_pass == Some(false)
        || gate.facts.tree.as_deref().is_some_and(|t| t != tree)
    {
        return Ok(vec![]);
    }
    let reviewed = source
        .requested_rejudge
        .as_ref()
        .filter(|r| r.consumed)
        .map_or(attempt, |r| r.attempt);
    let current =
        crate::actor::carried_skips(&job.problem, &job.intent_amendments, units, target.ord);
    Ok(source
        .rule_skips
        .iter()
        .filter(|s| {
            s.seat_attempt == Some(reviewed) && current.contains(s) && answered(&gate, report, s)
        })
        .map(|skip| Answer {
            skip,
            change_key,
            occurrence: gate.occurrence,
        })
        .collect())
}

// A worker observation on the existing delivery-attempt record. It is
// neither a completed gate nor permission to send, retry or skip a rule.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HeldRules {
    pub(crate) tree: String,
    head: String,
    base: String,
    opening: u32,
    sources: Vec<(String, u64)>,
    seal: String,
}

impl HeldRules {
    fn signature(
        &self,
        job: &domain::AgentSession,
        u: &WorkUnit,
        binding: &PreSend,
        report: &RuleCheckReport,
    ) -> Option<String> {
        super::digest(&(
            "held-rules-v1",
            binding.subject(),
            job.attempt,
            &job.project_id,
            &job.repo_ref,
            &job.base_commit,
            self.opening,
            &u.rule_skips,
            &self.sources,
            report,
        ))
        .ok()
    }

    /// Produced at the worker's actual refusal, before its report is
    /// installed on the unit. Never infer this observation at read time.
    pub(crate) fn capture(
        job: &domain::AgentSession,
        units: &[WorkUnit],
        subject: (&str, &str, &str),
        report: &RuleCheckReport,
        standing: &[Answer<'_>],
    ) -> Option<Self> {
        let u = units.get(job.unit_ix)?;
        let (tree, head, base) = subject;
        let binding = PreSend::for_job(job, units, tree, head, base).ok()?;
        if !crate::deliver_lift::is_deliver_unit(u)
            || u.last_attempt != Some(job.attempt)
            || tree.is_empty()
            || head.is_empty()
            || base.is_empty()
            || !binding.matches(report)
        {
            return None;
        }
        let sources = standing
            .iter()
            .filter_map(|a| Some((a.skip.source()?, a.occurrence)))
            .collect();
        let mut saved = Self {
            tree: tree.into(),
            head: head.into(),
            base: base.into(),
            opening: job.assurance.delivery_decision.as_ref()?.opening,
            sources,
            seal: String::new(),
        };
        // The actor stores only the pre-send rows on refusal. Validate the
        // complete worker report above, then seal exactly what it will store.
        let persisted = crate::cli_runner::delivery_guard::combine(Some(report.clone()), None)?;
        saved.seal = saved.signature(job, u, &binding, &persisted)?;
        Some(saved)
    }

    /// Reopening the same approval leaves a past observation intact.
    /// This comparison never approves the current question.
    pub(crate) fn verify(
        &self,
        job: &domain::AgentSession,
        units: &[WorkUnit],
        u: &WorkUnit,
    ) -> bool {
        if u.status != UnitStatus::Rejected
            || u.last_attempt != Some(job.attempt)
            || units
                .get(job.unit_ix)
                .is_none_or(|current| current.id != u.id)
            || !job.assurance.delivery_decision.as_ref().is_some_and(|d| {
                d.opening >= self.opening && d.covers(u.ord, &self.tree, &self.head)
            })
        {
            return false;
        }
        let (Some(report), Ok(binding)) = (
            &u.rule_check,
            PreSend::for_job(job, units, &self.tree, &self.head, &self.base),
        ) else {
            return false;
        };
        self.signature(job, u, &binding, report).as_ref() == Some(&self.seal)
    }

    pub(crate) fn skip<'a>(
        &self,
        store: &dyn GraphRead,
        run: &domain::AgentSession,
        units: &'a [WorkUnit],
        u: &'a WorkUnit,
        r: &crate::rule_check::RuleVerdict,
    ) -> anyhow::Result<Option<&'a RuleSkip>> {
        if r.status != RuleStatus::Skipped
            || r.how != RuleHow::Operator
            || r.origin != Some(RuleOrigin::Operator)
        {
            return Ok(None);
        }
        if let Some(source) = r.skip_source.as_deref() {
            let mut hits = self.sources.iter().filter(|(s, _)| s == source);
            let Some((_, occurrence)) = hits.next() else {
                return Ok(None);
            };
            if hits.next().is_some() {
                return Ok(None);
            }
            return original(store, run, units, u.ord, r, |seen| seen == *occurrence);
        }
        let Some(carry) = u
            .rule_check
            .as_ref()
            .and_then(|report| report.carry_keys.get(&r.rule_id))
        else {
            return Ok(None);
        };
        Ok(u.rule_skips.iter().rev().find(|s| {
            operator_skip(r, s, u.ord)
                && s.carry_key.as_ref() == Some(carry)
                && s.instruction.is_none()
        }))
    }
}
