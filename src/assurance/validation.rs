//! Resolve the recorded contract for one subject. No prompt, tool, policy
//! mutation or delivery is performed by a query. The effect boundary reuses
//! the same probes after checking caller permissions and the live subject.
use super::{
    bom, review, review_policy, DeliveryReview, ReviewMethod, ReviewMinimum, ReviewOutcome,
};
use crate::domain::{self, AgentSession, UnitStatus, WorkUnit};
use crate::standin::Role;
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use wicked_apps_core::GraphRead;

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Job,
    Step,
    Delivery,
    Document,
    App,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Outside {
    review_run_id: String,
    digest: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct About {
    pub kind: Kind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ord: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "requested_files"
    )]
    pub files: Option<Vec<FileDigest>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outside: Option<Outside>,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum State {
    NotApplicable,
    Satisfied,
    Open,
    Unknown,
    Broken,
}
use State::*;

#[derive(Debug, Default, Serialize)]
pub struct Subject {
    #[serde(skip_serializing_if = "Option::is_none")]
    tree: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    base: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct Gap {
    field: &'static str,
    writer: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Obligation {
    pub id: String,
    pub check: &'static str,
    pub state: State,
    pub blocking: bool,
    pub code: &'static str,
    pub reason: &'static str,
    pub waiting_for: &'static str,
    pub next: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_off: Option<super::RuleOff>,
    pub changed: Vec<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<Gap>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<ReviewMethod>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<Subject>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ord: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub occurrence: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by_kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<i64>,
}

// An explicit null is not an omitted list. Never turn an invalid manifest
// request into a question about whether a review was owed.
fn requested_files<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> std::result::Result<Option<Vec<FileDigest>>, D::Error> {
    Vec::deserialize(input).map(Some)
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FileDigest {
    path: String,
    digest: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobDecision {
    pub version: u8,
    pub run_id: String,
    pub kind: Kind,
    pub about: About,
    pub state: State,
    pub obligations: Vec<Obligation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<DeliveryReview>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub judge_unavailable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<FileDigest>>,
}

impl JobDecision {
    pub(crate) fn needs_actions(&self) -> bool {
        self.obligations.iter().any(|r| {
            matches!(
                r.code,
                "gate_open" | "judge_unavailable" | "review_required" | "approval_needed"
            ) && r.blocking
        })
    }
    /// Only the actor knows which answers this specific opening accepts right now.
    pub(crate) fn bind_actions(&mut self, gate: &crate::actor::gate_actions::GateActions) {
        for r in &mut self.obligations {
            for choice in &gate.actions {
                let applies = match r.code {
                    "review_required" => choice.action == "release_review",
                    "approval_needed" => choice.intent == "deliver",
                    "judge_unavailable" => {
                        choice.action == "approve" && choice.intent == "operator_judgment"
                    }
                    "gate_open" => true,
                    _ => false,
                };
                if applies {
                    r.next.push(choice.action.clone());
                    r.waiting_for = "person";
                    if choice.rule_off.is_some() {
                        r.rule_off = choice.rule_off.clone();
                    }
                }
            }
        }
    }
    fn add(
        &mut self,
        check: &'static str,
        state: State,
        code: &'static str,
        reason: &'static str,
    ) -> &mut Obligation {
        self.obligations.push(Obligation {
            id: check.to_owned(),
            check,
            state,
            code,
            reason,
            blocking: state > Satisfied,
            waiting_for: match state {
                Open => "agent",
                Broken | Unknown => "system",
                _ => "none",
            },
            outcome: match state {
                Satisfied => Some("passed"),
                Broken => Some("failed"),
                Open | Unknown => Some("unanswered"),
                _ => None,
            },
            next: vec![],
            rule_off: None,
            changed: vec![],
            missing: vec![],
            subject: None,
            ord: None,
            attempt: None,
            occurrence: None,
            method: None,
            rule_id: None,
            by: None,
            by_kind: None,
            at: None,
        });
        self.obligations.last_mut().expect("just inserted")
    }
    fn finish(mut self) -> Self {
        self.state = self
            .obligations
            .iter()
            .filter(|o| o.blocking || o.state == Satisfied)
            .map(|o| o.state)
            .max()
            .unwrap_or(NotApplicable);
        self
    }
}
impl Obligation {
    fn step(&mut self, u: &WorkUnit, event: Option<&bom::history::GateRecord>) -> &mut Self {
        self.id = format!("{}:{}", self.check, u.ord);
        self.ord = Some(u.ord);
        self.attempt = u.last_attempt;
        self.occurrence = event.map(|r| r.occurrence);
        self.subject = Some(Subject {
            revision: u.plan_rev,
            tree: event.and_then(|e| e.facts.tree.clone()),
            digest: event.and_then(|e| e.output_digest.clone()),
            ..Default::default()
        });
        self
    }
    fn advisory(&mut self) {
        self.blocking = false;
        self.waiting_for = "none";
    }
    fn gap(&mut self, field: &'static str, writer: &'static str) {
        self.changed.push("missing_evidence");
        self.missing.push(Gap { field, writer });
    }
    fn actor(&mut self, by: Option<&str>, kind: &'static str, at: Option<i64>) {
        if let Some(name) = by.filter(|name| !name.trim().is_empty()) {
            self.by = Some(name.to_owned());
            self.by_kind = Some(kind);
            self.at = at.filter(|t| *t > 0);
        }
    }
}

pub(crate) fn missing_review(
    store: &dyn GraphRead,
    session: &domain::AgentSession,
    at_tree: Option<&str>,
) -> anyhow::Result<Option<u32>> {
    let minimum = session.assurance.review_minimum;
    if minimum.is_default() || session.assurance.released_review_for_tree(at_tree) {
        return Ok(None);
    }
    Ok(bom::coverage(store, session, at_tree, minimum)?.missing)
}

pub(crate) fn delivery_evidence(
    store: &dyn GraphRead,
    session: &domain::AgentSession,
    tree: &str,
) -> anyhow::Result<DeliveryReview> {
    let evidence = bom::coverage(store, session, Some(tree), ReviewMinimum::OtherAgent)?;
    let independently_reviewed = evidence.complete();
    let released = session.assurance.released_review_for_tree(Some(tree));
    let required = !released && session.assurance.review_minimum == ReviewMinimum::OtherAgent;
    let bypass_enabled = !review_policy::approval(store)?.required && !released;
    let blocked = if required {
        !independently_reviewed
    } else {
        !released
            && !session.assurance.review_minimum.is_default()
            && (evidence.writers == 0 || missing_review(store, session, Some(tree))?.is_some())
    };
    Ok(DeliveryReview {
        required,
        independently_reviewed,
        approval_required: !blocked && (released || (!independently_reviewed && !bypass_enabled)),
        bypass_enabled,
        blocked,
        tree: tree.to_owned(),
    })
}

/// For host-initiated delivery and redelivery. Refresh even on a negative
/// decision so a later policy downgrade cannot erase a stronger requirement.
pub(crate) fn refresh_delivery(
    store: &mut dyn wicked_apps_core::GraphStore,
    run_id: &str,
    tree: &str,
) -> anyhow::Result<DeliveryReview> {
    valid_tree(tree)?;
    let mut session = domain::get_session(store, run_id)?
        .ok_or_else(|| anyhow::anyhow!("REVIEW_RUN_UNKNOWN: no such job"))?;
    super::review_policy::refresh_saved(store, &mut session)?;
    delivery_evidence(store, &session, tree)
}

pub(super) fn valid_tree(tree: &str) -> Result<()> {
    anyhow::ensure!(
        matches!(tree.len(), 40 | 64)
            && tree
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            && tree.bytes().any(|b| b != b'0'),
        "REVIEW_TREE_REQUIRED: expected a resolved Git tree id"
    );
    Ok(())
}

// Only a completed reduced plan that omitted the review can explain its
// absence. A lost reviewer, missing step or missing writer receipt cannot.
fn reduced_without_document_review(run: &AgentSession, units: &[WorkUnit]) -> bool {
    use crate::workflow::PhaseRole;
    let Some(plan) = &run.team_plan else {
        return false;
    };
    let Some(accepted) = &plan.accepted else {
        return false;
    };
    run.status == domain::SessionStatus::Completed
        && run.assurance.reduced()
        && run.assurance.review_minimum.is_default()
        && !plan.requires_evaluator
        && !plan.reviews_last_write
        && !plan.requires_qe
        && accepted.rev > 0
        && accepted.rev == plan.accepted_rev
        && !accepted.steps.steps.is_empty()
        && accepted.steps.steps.iter().all(|step| {
            units.iter().any(|u| {
                u.phase_id() == Some(step.id.as_str())
                    && u.catalog.as_deref() == Some(step.catalog.as_str())
            })
        })
        && plan
            .deliverables
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            == plan.deliverables.len()
        && units.iter().any(|u| u.role == PhaseRole::Creator)
        && units.iter().all(|u| {
            u.status == UnitStatus::Done
                && u.role != PhaseRole::Evaluator
                && u.document_review.is_none()
                && u.qe_review.is_none()
                && (u.role != PhaseRole::Creator
                    || u.assurance.as_ref().is_some_and(|a| {
                        Some(a.attempt) == u.last_attempt && a.mode == run.assurance.mode
                    }))
        })
}

fn document(answer: &mut JobDecision, run: &AgentSession, units: &[WorkUnit]) -> Result<()> {
    let expected = answer.about.files.is_some() || answer.about.digest.is_some();
    let proof = match crate::document_rules::verified(run, units) {
        Ok(None) if expected => {
            answer
                .add(
                    "document",
                    Unknown,
                    "document_declaration_missing",
                    "No declared document can verify the requested files.",
                )
                .gap("deliverables", "workflow");
            return Ok(());
        }
        Ok(None) => {
            answer.add(
                "document",
                NotApplicable,
                "no_document",
                "This job does not declare a document.",
            );
            return Ok(());
        }
        Err("document_review_missing")
            if !expected && reduced_without_document_review(run, units) =>
        {
            let row = answer.add(
                "document",
                Open,
                "review_missing",
                "This reduced-assurance plan had no document review step. The files were not reviewed.",
            );
            row.advisory();
            row.outcome = Some("skipped");
            return Ok(());
        }
        Err(code) => {
            let state = match code {
                "document_review_missing" | "document_review_stale" => Open,
                _ => Unknown,
            };
            let row = answer.add(
                "document",
                state,
                code,
                "The current files do not have a matching verified review.",
            );
            if code == "document_review_stale" {
                row.changed.push("output");
            } else {
                row.gap("documentReview.files", "document_review");
            }
            return Ok(());
        }
        Ok(Some(saved)) => saved,
    };
    let mut entries: Vec<_> = proof
        .files
        .iter()
        .map(|file| (&file.path, &file.sha256))
        .collect();
    entries.sort_unstable_by_key(|p| p.0);
    ensure!(
        !entries.is_empty() && entries.windows(2).all(|pair| pair[0].0 != pair[1].0),
        "ambiguous document manifest"
    );
    let digest = crate::draft_render::sha256_hex(&serde_json::to_vec(&entries)?);
    // Compare every pair, including multiplicity. Requests never select files
    // to open, replace the recorded manifest or change the order in about.
    let matches = answer.about.digest.as_ref().is_none_or(|d| *d == digest)
        && answer.about.files.as_ref().is_none_or(|files| {
            let mut requested: Vec<_> = files.iter().map(|f| (&f.path, &f.digest)).collect();
            requested.sort_unstable();
            requested == entries
        });
    let row = if matches {
        answer.add(
            "document",
            Satisfied,
            "document_reviewed",
            "Every declared file matches the reviewed bytes.",
        )
    } else {
        let row = answer.add(
            "document",
            Open,
            "manifest_changed",
            "The requested version differs from the reviewed files.",
        );
        row.changed.push("output");
        row
    };
    row.ord = Some(proof.ord);
    row.attempt = Some(proof.attempt);
    row.actor(Some(&proof.seat), "agent", None);
    row.subject = Some(Subject {
        digest: Some(digest.clone()),
        ..Default::default()
    });
    answer.digest = Some(digest);
    answer.files = Some(
        entries
            .into_iter()
            .map(|(path, digest)| FileDigest {
                path: path.clone(),
                digest: digest.clone(),
            })
            .collect(),
    );
    Ok(())
}

use crate::rule_check::{RuleStatus, RuleVerdict};
impl RuleVerdict {
    pub(crate) fn awaits_answer(&self) -> bool {
        !self.reported_only() && self.decision().0 == Open
    }
    pub(crate) fn blocks_gate(&self) -> bool {
        !self.reported_only() && self.decision().0 > Satisfied
    }
    pub(crate) fn may_skip(&self) -> bool {
        self.awaits_answer() || (self.blocks_gate() && self.waivable == Some(true))
    }
    fn decision(&self) -> (State, &'static str) {
        use RuleStatus::{
            Broken, Deferred, Disputed, Kept, NotApplicable, Skipped, Unchecked, Waived,
        };
        match self.status {
            Kept => (Satisfied, "The rule was met."),
            Skipped => (Satisfied, "The rule was skipped with a recorded reason."),
            Broken => (State::Broken, "The rule was broken."),
            Unchecked => (Open, "The rule has no verdict."),
            Disputed => (Open, "The reviewers disagreed."),
            Waived => (Open, "The proposed waiver needs a decision."),
            Deferred => (State::NotApplicable, "This rule is checked at delivery."),
            NotApplicable => (State::NotApplicable, "This rule does not apply here."),
        }
    }
}

/// An event belongs to this exact plan, attempt and output. Rewinding a job
/// retains old events for inspection without reactivating them.
pub(super) fn event_for(
    store: &dyn GraphRead,
    run: &AgentSession,
    u: &WorkUnit,
) -> Result<Option<bom::history::GateRecord>> {
    let Some(attempt) = u.last_attempt else {
        return Ok(None);
    };
    let Some(event) = bom::history::latest(store, &run.id, u, attempt)? else {
        return Ok(None);
    };
    if event.revision != u.plan_rev
        || event.ord != u.ord
        || event.status != u.status
        || event.definition_digest != bom::definition_digest(u)?
        || event.intent_digest.as_ref() != Some(&bom::intent(run)?)
        || (event.output_digest.clone(), event.output_attempt) != bom::output(store, u)
    {
        return Ok(None);
    }
    Ok(Some(event))
}

/// A rejected command and a rule refusal are different. The private
/// marker establishes only that this exact attempt stopped before send.
fn stopped_at_rules(store: &dyn GraphRead, run: &AgentSession, u: &WorkUnit) -> bool {
    u.status == UnitStatus::Rejected
        && crate::deliver_lift::is_deliver_unit(u)
        && u.denial
            .as_ref()
            .is_some_and(|d| d.source == crate::deliver_lift::DENIAL_SOURCE_DELIVER_REFUSAL)
        && u.last_attempt.is_some_and(|n| {
            matches!(
                crate::published_delivery::of_attempt(store, run, u, n),
                Ok(None)
            )
        })
}

/// Explain disagreement with a sealed decision. Never revive an older
/// answer, or infer the changed input from a refusal message.
fn changed_skip(
    run: &AgentSession,
    units: &[WorkUnit],
    u: &WorkUnit,
    rule: &RuleVerdict,
) -> Option<&'static str> {
    use crate::rule_check::{RuleHow, RuleOrigin};
    if rule.status != RuleStatus::Skipped
        || rule.how != RuleHow::Operator
        || rule.origin != Some(RuleOrigin::Operator)
        || rule.skip_source.is_some()
    {
        return None;
    }
    let s = u.rule_skips.iter().rev().find(|s| {
        s.ord == Some(u.ord)
            && s.rule_id == rule.rule_id
            && s.rule_key == rule.rule_key
            && !s.evidence_key.is_empty()
            && !s.reason.trim().is_empty()
            && !s.by.trim().is_empty()
    })?;
    let now = rule.evidence_key.as_deref().filter(|k| !k.is_empty())?;
    if now == s.evidence_key {
        return None;
    }
    if s.rulings_rev.as_ref().is_some_and(|rev| {
        rev.len() == 64
            && rev.bytes().all(|b| b.is_ascii_hexdigit())
            && rev != &crate::actor::rulings_revision(&run.problem, &run.intent_amendments, units)
    }) {
        return Some("intent");
    }
    // A changed evidence key alone cannot distinguish a changed tree
    // from a different floor, match or instruction.
    Some("inputs")
}

fn rules(
    answer: &mut JobDecision,
    store: &dyn GraphRead,
    run: &AgentSession,
    units: &[WorkUnit],
    u: &WorkUnit,
    event: Option<&bom::history::GateRecord>,
) -> Result<()> {
    let rows = match (&u.rule_check, &u.assurance) {
        (Some(report), _) if !report.rows.is_empty() => &report.rows,
        (Some(r), _) if r.note.is_some() => {
            answer
                .add(
                    "rule",
                    Unknown,
                    "rules_unreadable",
                    "The rule check could not run.",
                )
                .step(u, event)
                .gap("ruleCheck.rows", "rule_check");
            return Ok(());
        }
        (_, Some(receipt)) => &receipt.rules,
        _ => return Ok(()),
    };
    let bound = bom::decisions::binding(u)?;
    let stopped = event.is_none() && !rows.is_empty() && stopped_at_rules(store, run, u);
    let observation = if stopped {
        crate::published_delivery::held_rules(store, &u.id)?.filter(|p| p.verify(run, units, u))
    } else {
        None
    };
    for rule in rows {
        let (state, reason) = rule.decision();
        let fact = event.and_then(|e| e.facts.confirmation(rows, rule));
        let mut skip = event
            .filter(|e| bound.is_some() && e.rule_decision_digest == bound)
            .and_then(|e| bom::decisions::recorded(u, e, rule));
        if let Some(target) = event.filter(|_| fact.is_some() && rule.skip_source.is_some()) {
            skip = bom::decisions::transferred(store, run, units, target, rule)?;
        }
        // The exact worker observation can explain a settled sibling on a
        // refused attempt. It cannot answer a different rule or open a gate.
        let observed = observation.as_ref().filter(|_| {
            if !u
                .rule_check
                .as_ref()
                .is_some_and(|r| r.carry_keys.contains_key(&rule.rule_id))
                || rule.evidence_key.as_deref().is_none_or(str::is_empty)
                || rule.rule_key.is_empty()
            {
                return false;
            }
            if rule.status == RuleStatus::Skipped {
                return true;
            }
            rule.status == RuleStatus::Kept
                && rule.how == crate::rule_check::RuleHow::Judge
                && rule.origin == Some(crate::rule_check::RuleOrigin::Judge)
                && rule.judge.as_deref().is_some_and(|j| !j.trim().is_empty())
                && rule.judge.iter().chain(rule.record_judge.iter()).all(|s| {
                    !wicked_apps_core::spawn::seat_id::is_stand_in(s)
                        || crate::standin::binding_for(&run.assurance, Some(s)).is_some_and(|b| {
                            b.role == crate::standin::Role::RuleJudge
                                && b.ord == Some(u.ord)
                                && b.attempt == u.last_attempt
                                && b.state == crate::standin::STATE_ANSWERED
                                && !b.abandoned
                        })
                })
        });
        if let Some(proof) = observed {
            skip = proof.skip(store, run, units, u, rule)?;
        }
        let needs_fact = state == Satisfied
            && ((fact.is_none() && observed.is_none())
                || (rule.status == RuleStatus::Skipped && skip.is_none()));
        let row = if needs_fact {
            let changed = if fact.is_some()
                && bound.is_some()
                && event.is_some_and(|e| e.rule_decision_digest == bound)
            {
                changed_skip(run, units, u, rule)
            } else {
                None
            };
            let reason = match changed {
                Some("intent") => { "The instructions changed after this skip. The earlier decision no longer verifies this answer." }
                Some(_) => { "The rule inputs changed after this skip. The earlier decision no longer verifies this answer." }
                None if stopped => { "Delivery stopped before sending. The stop record does not verify this rule answer." }
                None => "The recorded gate does not confirm this rule answer.",
            };
            let r = answer.add("rule", Unknown, "rule_unbound", reason);
            if let Some(field) = changed {
                r.changed.push(field);
            } else if stopped {
                r.gap("preSend.rules", "delivery_rule_guard");
            } else {
                r.gap("gate.rules", "rule_check");
            }
            r
        } else {
            answer.add("rule", state, rule.status.as_wire(), reason)
        };
        row.step(u, event);
        row.id.push(':');
        row.id.push_str(&rule.rule_id);
        row.rule_id = Some(rule.rule_id.clone());
        row.blocking = if needs_fact {
            !rule.reported_only()
        } else {
            rule.blocks_gate()
        };
        if !row.blocking {
            row.waiting_for = "none";
        }
        if let Some(subject) = row.subject.as_mut() {
            subject.digest = rule.evidence_key.clone();
            if let Some(proof) = observed.filter(|_| !needs_fact) {
                subject.tree = Some(proof.tree.clone());
            }
        }
        if let Some(s) = skip.filter(|_| !needs_fact) {
            // The legacy actor label does not prove that the actor was human.
            row.actor(Some(&s.by), "unknown", Some(s.at));
            row.outcome = Some(if s.instruction.is_some() {
                "waived"
            } else {
                "skipped"
            });
        } else if observed.is_some() && !needs_fact {
            row.actor(rule.judge.as_deref(), "agent", None);
        } else if let Some(r) = fact.filter(|_| !needs_fact) {
            row.actor(
                r.judge.as_deref().or(r.record_judge.as_deref()),
                "agent",
                None,
            );
        }
    }
    Ok(())
}

/// A role in the plan, a recorded skip and an actual decision are different facts.
fn check_instruments(
    answer: &mut JobDecision,
    run: &AgentSession,
    u: &WorkUnit,
    receipt: &super::AssuranceReceipt,
    e: &bom::history::GateRecord,
) {
    use super::{DISTINCT_EVALUATOR, JUDGE, QE_ACCEPTANCE};
    for (name, role, check, due) in [
        (
            DISTINCT_EVALUATOR,
            Role::Evaluator,
            "review",
            u.role == crate::workflow::PhaseRole::Evaluator,
        ),
        (
            JUDGE,
            Role::Judge,
            "judge",
            u.validator.as_ref().is_some_and(|v| v.approved),
        ),
        (
            QE_ACCEPTANCE,
            Role::QeReviewer,
            "qe",
            u.qe_acceptance
                .as_ref()
                .is_some_and(super::QeAcceptance::required),
        ),
    ] {
        if receipt.reviews.iter().any(|r| r.role == role) {
            continue;
        }
        let skipped = e.facts.skipped.iter().find(|(key, _)| key == name);
        let ran = e.facts.ran.iter().any(|key| key == name);
        if let (Role::Judge, Some(h)) = (role, &e.operator_judge) {
            let r = answer
                .add(
                    check,
                    Satisfied,
                    "operator_judgment",
                    "An operator accepted this result when a judge was unavailable.",
                )
                .step(u, Some(e));
            r.actor(Some(&h.by), "person", Some(h.at));
            r.outcome = Some("accepted");
        } else if let Some((_, why)) = skipped {
            let r = answer
                .add(check, Open, "instrument_skipped", "This check was skipped.")
                .step(u, Some(e));
            r.outcome = Some(
                if matches!(
                    why.as_str(),
                    super::SKIP_WAIVED_BY_OPERATOR | super::SKIP_QE_WAIVED
                ) {
                    "waived"
                } else {
                    "skipped"
                },
            );
            if !due || !run.assurance.enforces(name) || why == super::SKIP_NOT_APPLICABLE {
                r.advisory();
            }
        } else if ran || (due && run.assurance.enforces(name)) {
            let r = answer
                .add(
                    check,
                    Unknown,
                    "decision_missing",
                    "The gate has no matching decision for this check.",
                )
                .step(u, Some(e));
            r.gap(name, "review");
        } else if due {
            answer
                .add(
                    check,
                    Open,
                    "review_missing",
                    "No review of this result is recorded.",
                )
                .step(u, Some(e))
                .advisory();
        }
    }
}

fn step(
    answer: &mut JobDecision,
    store: &dyn GraphRead,
    run: &AgentSession,
    units: &[WorkUnit],
    u: &WorkUnit,
    gate: Option<&crate::interaction::InteractionRequest>,
) -> Result<()> {
    let event = event_for(store, run, u)?;
    let saved = event.as_ref();
    if answer.kind == Kind::Step {
        let actual = saved.and_then(|e| e.output_digest.as_deref());
        let tree = saved.and_then(|e| e.facts.tree.as_deref());
        for (field, expected, observed) in [
            ("output", answer.about.digest.clone(), actual),
            ("tree", answer.about.tree.clone(), tree),
        ] {
            if expected.is_some() && expected.as_deref() != observed {
                let r = answer
                    .add(
                        "output",
                        Unknown,
                        "step_mismatch",
                        "The record does not verify this requested result.",
                    )
                    .step(u, saved);
                r.changed.push(field);
                if observed.is_none() {
                    r.gap(field, "execution");
                }
                return Ok(());
            }
        }
    }
    let row = match u.status {
        UnitStatus::Done
            if saved.is_some_and(|e| e.output_digest.is_some() || u.tool_cmd.is_some()) =>
        {
            answer.add(
                "output",
                Satisfied,
                "output_recorded",
                "The step finished and its result is recorded.",
            )
        }
        UnitStatus::Done => {
            let r = answer.add(
                "output",
                Unknown,
                "output_unbound",
                "The saved record cannot verify this result.",
            );
            r.gap("attempt.output", "execution");
            r
        }
        UnitStatus::Rejected => answer.add(
            "output",
            Open,
            "step_held",
            "The step was held at its gate.",
        ),
        _ => answer.add("output", Open, "step_pending", "The step has not finished."),
    }
    .step(u, saved);
    if let Some(e) = saved {
        row.actor(e.output_by.as_deref(), "agent", None);
        if row.by.is_none() {
            if let Some(check) = u.assurance.iter().flat_map(|r| &r.reviews).find(|c| {
                c.role == Role::Evaluator
                    && c.attempt < e.attempt
                    && review::matches_history(store, &run.assurance, units, u, c, None)
            }) {
                row.actor(check.seat.as_deref(), "agent", None);
                row.attempt = Some(check.attempt);
            }
        }
        if e.deterministic_pass == Some(false) {
            answer
                .add("check", Broken, "checks_failed", "A required check failed.")
                .step(u, saved);
        }
        if let Some(repo) = &e.facts.repository {
            let (state, code, reason) = if repo.missing_boundary {
                (
                    Unknown,
                    "repository_not_run",
                    "The host could not isolate repository checks. They did not run.",
                )
            } else if repo.no_checks && !u.repo_checks_floor {
                (
                    NotApplicable,
                    "no_repository_checks",
                    "No repository checks were detected.",
                )
            } else {
                let state = if !repo.report_passed || repo.checks.iter().any(|c| !c.passed) {
                    Broken
                } else if repo.waived > 0 || repo.skipped > 0 {
                    Open
                } else if repo.checks.is_empty() {
                    Unknown
                } else {
                    Satisfied
                };
                (
                    state,
                    "repository_checks",
                    "Repository checks recorded at this gate.",
                )
            };
            let r = answer.add("repository", state, code, reason).step(u, saved);
            if repo.missing_boundary && !u.repo_checks_floor {
                r.advisory();
            } else if state == Open {
                r.advisory();
                r.outcome = Some(if repo.waived > 0 { "waived" } else { "skipped" });
            } else if state == Unknown {
                r.gap("repository.checks", "repository_checks");
            }
        } else if u.repo_checks_floor && u.status == UnitStatus::Done {
            answer
                .add(
                    "repository",
                    Unknown,
                    "repository_missing",
                    "No matching check report was recorded.",
                )
                .step(u, saved)
                .gap("repository", "repository_checks");
        }
    }
    rules(answer, store, run, units, u, saved)?;
    if let Some(receipt) = &u.assurance {
        if let Some(e) = saved {
            check_instruments(answer, run, u, receipt, e);
        }
        let tree = answer.about.tree.clone();
        for check in &receipt.reviews {
            if !matches!(check.role, Role::Evaluator | Role::Judge | Role::QeReviewer) {
                continue;
            }
            let kind = match check.role {
                Role::Judge => "judge",
                Role::QeReviewer => "qe",
                _ => "review",
            };
            // The creator's judge can be bound to a saved output without
            // certifying a tree. A repository report beside that verdict
            // is not a tree attestation. Delivery and app review above
            // still require an independent evaluator for the exact tree.
            let output_only = check.role == Role::Judge
                && receipt.tree.is_none()
                && !(u.worktree_guarded && u.worktree_baseline.is_some());
            let requested = if output_only { None } else { tree.as_deref() };
            let current = review::current(store, &run.assurance, units, u, check, requested);
            let human = saved
                .filter(|e| {
                    check.role == Role::Judge
                        && check.outcome == ReviewOutcome::Unavailable
                        && e.facts.judgments.iter().any(|j| &j.decision == check)
                })
                .and_then(|e| e.operator_judge.as_ref());
            let row = if current {
                answer.add(
                    kind,
                    Satisfied,
                    "current_review",
                    if output_only {
                        "The judge checked the saved step output."
                    } else {
                        "The recorded decision matches this work."
                    },
                )
            } else if let Some(h) = human {
                let r = answer.add(
                    kind,
                    Satisfied,
                    "operator_judgment",
                    "A person judged the work when the judge was unavailable.",
                );
                r.actor(Some(&h.by), "person", Some(h.at));
                r.outcome = Some("accepted");
                r
            } else if check.accepted
                && u.status == UnitStatus::Done
                && check.method != ReviewMethod::Unverified
                && bom::outside_step(store, units, u).is_some()
                && review::matches_history(store, &run.assurance, units, u, check, requested)
            {
                // This decision was recorded, but its independence cannot
                // be shown. The existing job/delivery minimum controls holds.
                let r = answer.add(kind, Unknown, "changed_outside_step",
                    "The review input differs from the checked tree. The author of the change is unknown.");
                r.changed.push("tree");
                r.gap("contributors", "worktree");
                r.outcome = None;
                r.method = Some(ReviewMethod::Unverified);
                r.advisory();
                r
            } else if check.outcome == ReviewOutcome::ChangesRequested {
                answer.add(
                    kind,
                    Broken,
                    "changes_requested",
                    "The reviewer asked for changes.",
                )
            } else if check.outcome == ReviewOutcome::Unavailable {
                answer.add(
                    kind,
                    Open,
                    "review_unavailable",
                    "The reviewer did not return a verdict.",
                )
            } else {
                let r = answer.add(
                    kind,
                    Open,
                    "review_not_current",
                    "The verdict does not cover the current work.",
                );
                r.changed.push("subject");
                r
            };
            row.step(u, saved);
            if human.is_some() {
                // Keep the accepted output and the operator's occurrence. A
                // missing judge cannot supply a reviewer or a review method.
                continue;
            }
            row.method.get_or_insert(check.method);
            if check.role == Role::Evaluator
                && check.outcome == ReviewOutcome::Pass
                && !current
                && (saved.is_some_and(|e| e.operator_judge.is_some())
                    || !run.assurance.enforces(super::DISTINCT_EVALUATOR))
                && run.assurance.effective_review_minimum().is_default()
                && review::matches_history(store, &run.assurance, units, u, check, tree.as_deref())
            {
                row.advisory();
            }
            row.attempt = Some(check.attempt);
            row.actor(check.seat.as_deref(), "agent", None);
            if let Some(subject) = row.subject.as_mut() {
                subject.digest = check.subject.clone();
            }
        }
        if run.status == domain::SessionStatus::AwaitingHuman
            && gate.is_some_and(|g| g.ord == Some(u.ord) && g.gate_seq > 0)
            && units.get(run.unit_ix).is_some_and(|unit| unit.id == u.id)
            && u.member_step.is_none()
            && crate::actor::approve_is_operator_judgment(run, u)
            && bom::history::judge_candidate(store, run, units, u, receipt, tree.as_deref())?
                .is_some()
        {
            // The pending decision is distinct from the machine's skip
            // or failed attempt to answer. Keep all other obligations.
            answer.judge_unavailable = Some(true);
            answer
                .obligations
                .retain(|o| o.check != "judge" || o.ord != Some(u.ord));
            answer
                .add(
                    "judge",
                    Open,
                    "judge_unavailable",
                    "No judge returned a verdict. A person can judge the saved result.",
                )
                .step(u, saved)
                .waiting_for = "person";
        }
    }
    Ok(())
}

/// Never derive a reviewer's identity from a seat reservation. A retry can
/// have a different executor from the evaluator whose PASS it retained.
pub(crate) fn independent<'a>(
    store: &'a dyn GraphRead,
    run: &'a AgentSession,
    units: &'a [WorkUnit],
    u: &'a WorkUnit,
    tree: &'a str,
) -> impl Iterator<Item = &'a super::ReviewCheck> {
    u.assurance
        .iter()
        .flat_map(|r| &r.reviews)
        .filter(move |c| {
            c.method == ReviewMethod::OtherAgent
                && review::current(store, &run.assurance, units, u, c, Some(tree))
        })
}

fn delivery_question(
    answer: &mut JobDecision,
    store: &dyn GraphRead,
    run: &AgentSession,
    units: &[WorkUnit],
    tree: &str,
) -> Result<()> {
    valid_tree(tree)?;
    let evidence = delivery_evidence(store, run, tree)?;
    let request = answer.about.clone();
    let app = answer.kind == Kind::App;
    if app {
        let Some(u) = units.iter().find(|u| Some(u.ord) == request.ord) else {
            answer
                .add(
                    "review",
                    Unknown,
                    "review_step_missing",
                    "The requested review step was not found.",
                )
                .gap("ord", "workflow");
            return Ok(());
        };
        let mut valid =
            independent(store, run, units, u, tree).filter(|e| e.role == Role::Evaluator);
        if let Some(one) = valid.next().filter(|_| valid.next().is_none()) {
            answer.reviewer = one.seat.clone();
        }
    }
    let reviewed = evidence.independently_reviewed && (!app || answer.reviewer.is_some());
    let reviewer = answer.reviewer.clone();
    let row = if reviewed {
        answer.add(
            "review",
            Satisfied,
            "review_current",
            "Another agent reviewed the work in this tree.",
        )
    } else if evidence.blocked || app {
        answer.add(
            "review",
            Open,
            "review_required",
            "The recorded review does not cover this work.",
        )
    } else {
        let r = answer.add(
            "review",
            Open,
            "review_missing",
            "There is no independent review of this tree.",
        );
        r.blocking = false;
        r.waiting_for = "none";
        r
    };
    if !reviewed && run.assurance.released_review_for_tree(Some(tree)) {
        if let Some(record) = run.assurance.review_released.as_ref() {
            row.outcome = Some("waived");
            row.actor(Some(&record.by), "person", Some(record.at));
            row.rule_off = Some(record.rule_off.clone());
        }
    }
    if reviewed {
        row.method = Some(ReviewMethod::OtherAgent);
        row.actor(reviewer.as_deref(), "agent", None);
        row.subject = Some(Subject {
            tree: Some(tree.to_owned()),
            ..Default::default()
        });
    } else if run.verified_tree.as_deref().is_some_and(|old| old != tree) {
        row.changed.push("tree");
    }
    if !app {
        let saved = run.assurance.delivery_decision.as_ref();
        let exact = saved.is_some_and(|d| {
            d.approved
                && units
                    .get(run.unit_ix)
                    .is_some_and(|u| crate::deliver_lift::is_deliver_unit(u) && u.ord == d.ord)
                && request
                    .head
                    .as_deref()
                    .is_some_and(|h| d.covers(d.ord, tree, h))
                && request.destination.is_none()
                && request
                    .base
                    .as_ref()
                    .is_none_or(|b| run.base_commit.as_ref() == Some(b))
        });
        if evidence.approval_required || saved.is_some() || request.destination.is_some() {
            let row = if exact {
                let r = answer.add(
                    "approval",
                    Satisfied,
                    "opening_approved",
                    "The recorded delivery opening was approved for this tree and commit.",
                );
                r.outcome = Some("approved");
                r
            } else if request.destination.is_some() {
                let r = answer.add(
                    "approval",
                    Unknown,
                    "destination_unverified",
                    "The delivery service must check destination and approval together.",
                );
                r.gap("destination", "delivery_service");
                r
            } else {
                let r = answer.add(
                    "approval",
                    Open,
                    "approval_needed",
                    "The delivery needs approval for the exact state being sent.",
                );
                r.waiting_for = "person";
                r
            };
            if let Some(d) = saved {
                row.ord = Some(d.ord);
                row.id = format!("approval:{}:{}", d.ord, d.opening);
                row.subject = Some(Subject {
                    tree: Some(d.tree.clone()),
                    head: d.head.clone(),
                    base: run.base_commit.clone(),
                    ..Default::default()
                });
                if d.tree != tree {
                    row.changed.push("tree");
                }
                if request
                    .head
                    .as_ref()
                    .is_some_and(|h| Some(h) != d.head.as_ref())
                {
                    row.changed.push("head");
                }
                if request
                    .base
                    .as_ref()
                    .is_some_and(|b| Some(b) != run.base_commit.as_ref())
                {
                    row.changed.push("base");
                }
            }
        }
    }
    answer.review = Some(evidence);
    Ok(())
}

/// Request fields are expectations. Do not interpret them as saved facts.
pub(crate) fn job_decision(
    store: &dyn GraphRead,
    run_id: &str,
    about: &About,
) -> Result<Option<JobDecision>> {
    use crate::interaction::{list_interactions, InteractionKind, InteractionStatus};
    let current = matches!(about.kind, Kind::App | Kind::Delivery);
    let Some((run, units)) = bom::load_job(store, run_id, current)? else {
        return Ok(None);
    };
    let mut answer = JobDecision {
        version: 1,
        run_id: run_id.to_owned(),
        kind: about.kind,
        about: about.clone(),
        state: Unknown,
        obligations: vec![],
        review: None,
        reviewer: None,
        judge_unavailable: None,
        digest: None,
        files: None,
    };
    if about.outside.is_some() {
        answer
            .add(
                "review",
                Unknown,
                "outside_unsupported",
                "This installation cannot verify an outside review.",
            )
            .gap("outside", "outside_review");
        return Ok(Some(answer.finish()));
    }
    if units.is_empty() {
        answer
            .add(
                "output",
                Unknown,
                "plan_missing",
                "The job has no steps to inspect.",
            )
            .gap("steps", "workflow");
        return Ok(Some(answer.finish()));
    }
    if matches!(about.kind, Kind::App | Kind::Step) {
        ensure!(about.ord.is_some(), "Step number required");
    }
    ensure!(
        (about.ord.is_none() || matches!(about.kind, Kind::Step | Kind::App))
            && (about.tree.is_none() || current || about.kind == Kind::Step)
            && (about.files.is_none() || about.kind == Kind::Document)
            && (about.digest.is_none() || matches!(about.kind, Kind::Step | Kind::Document))
            && (about.kind == Kind::Delivery
                || (about.head.is_none() && about.base.is_none() && about.destination.is_none())),
        "These expectations cannot be verified for this subject"
    );
    if current {
        delivery_question(
            &mut answer,
            store,
            &run,
            &units,
            about
                .tree
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("Tree required"))?,
        )?;
    }
    if about.kind == Kind::Document {
        document(&mut answer, &run, &units)?;
    }
    if about.kind != Kind::Document {
        let open = list_interactions(store, Some(run_id), Some(InteractionStatus::Open))?;
        let mut gates = open.iter().filter(|g| g.kind == InteractionKind::Gate);
        let gate = gates.next();
        ensure!(gates.next().is_none(), "ambiguous gate opening");
        let mut found = false;
        for u in &units {
            if matches!(about.kind, Kind::App | Kind::Step) && Some(u.ord) != about.ord {
                continue;
            }
            if about.kind == Kind::Delivery
                && crate::deliver_lift::is_deliver_unit(u)
                && u.status == UnitStatus::Pending
            {
                continue;
            }
            found = true;
            step(&mut answer, store, &run, &units, u, gate)?;
        }
        if !found && matches!(about.kind, Kind::App | Kind::Step) {
            answer
                .add(
                    "output",
                    Unknown,
                    "step_missing",
                    "This step is absent from the current plan.",
                )
                .gap("ord", "workflow");
        }
        if about.kind == Kind::Job {
            let applies = bom::eligibility(store, &run, &units)?;
            if !applies.required() {
                answer.add(
                    "review",
                    NotApplicable,
                    "no_review_target",
                    "This work produced no retained agent deliverable.",
                );
            } else if let Some(record) = run.assurance.review_released.as_ref().filter(|_| {
                run.assurance.effective_review_minimum().is_default()
                    && !run.assurance.review_minimum.is_default()
            }) {
                let r=answer.add("review",Open,"review_released","A person released this job after the independent review rule was turned off. The review remains missing.");
                r.outcome = Some("waived");
                r.actor(Some(&record.by), "person", Some(record.at));
                r.rule_off = Some(record.rule_off.clone());
                r.blocking = false;
                r.waiting_for = "none";
            } else if let Some(ord) = bom::evaluate(
                store,
                &run,
                &units,
                None,
                run.assurance.effective_review_minimum(),
                applies,
            )?
            .missing
            {
                let required = !run.assurance.effective_review_minimum().is_default();
                let r = answer.add(
                    "review",
                    Open,
                    if required {
                        "review_required"
                    } else {
                        "review_missing"
                    },
                    if required {
                        "The job needs review of its current work."
                    } else {
                        "A review of this work is missing."
                    },
                );
                r.ord = Some(ord);
                r.id = format!("review:job:{ord}");
                if !required {
                    r.advisory();
                }
            }
            if let Some(g) = gate {
                let r = answer.add(
                    "approval",
                    Open,
                    "gate_open",
                    "This job is waiting for a decision.",
                );
                r.ord = g.ord;
                r.id = format!("gate:{}", g.gate_seq);
                r.waiting_for = "person";
            }
            match run.status {
                domain::SessionStatus::Failed | domain::SessionStatus::Cancelled => {
                    answer.add(
                        "job",
                        Broken,
                        "job_stopped",
                        "The job stopped before completion.",
                    );
                }
                domain::SessionStatus::Completed => {}
                _ if gate.is_none() => {
                    answer.add(
                        "job",
                        Open,
                        "job_in_progress",
                        "The job is still in progress.",
                    );
                }
                _ => {}
            }
        }
    }
    Ok(Some(answer.finish()))
}

#[cfg(test)]
mod reader_evidence_tests {
    use super::*;
    use crate::actor::sessions_detail_fold_tests::session;
    use crate::assurance::AssuranceReceipt;
    use crate::domain::{put_node, StageKind};
    use crate::execute::{record_attempt_output, WORK_OUTPUT};
    use crate::rule_check::{RuleHow, RuleStatus, RuleVerdict};
    use crate::workflow::PhaseRole;
    use serde_json::json;
    use wicked_apps_core::{
        open_store, synthetic_symbol, Language, Location, Node, NodeKind, Span, SqliteStore,
        ToNode, SYMBOL_SCHEME,
    };

    fn recorded(
        role: PhaseRole,
        rules: Vec<RuleVerdict>,
    ) -> Result<(SqliteStore, AgentSession, WorkUnit)> {
        let mut db = open_store(Some(":memory:"))?;
        let mut job = session("read");
        job.assurance = crate::assurance::RunAssurance::new(Some(&[]), false);
        job.unit_ix = 1;
        put_node(&mut db, job.to_node())?;
        let mut unit = WorkUnit::pending("read:step", "read", 1, "work");
        unit.role = role;
        unit.stage = if role == PhaseRole::Evaluator {
            StageKind::Review
        } else {
            StageKind::Build
        };
        unit.status = UnitStatus::Done;
        unit.assigned_cli = Some("claude".into());
        unit.last_attempt = Some(0);
        let mut receipt = AssuranceReceipt::for_run(&job.assurance, 0);
        receipt.executing_seat = unit.assigned_cli.clone();
        receipt.tree = Some("1".repeat(40));
        receipt.rules = rules;
        if role == PhaseRole::Evaluator {
            receipt.skip("distinct_evaluator", "not_required", None);
            receipt.skip("judge", "not_required", None);
        }
        unit.assurance = Some(receipt);
        let mut output = Node::new(
            synthetic_symbol(WORK_OUTPUT, &unit.id),
            NodeKind::Other(WORK_OUTPUT.into()),
            unit.id.clone(),
            Language::new(SYMBOL_SCHEME),
            Location::new("test", Span::ZERO),
        );
        output.metadata = json!({
            "unit_id":unit.id,"session_id":job.id,"assigned_cli":"claude",
            "attempt":0,"resolution":"resolved","output":"original"
        })
        .as_object()
        .unwrap()
        .clone();
        put_node(&mut db, output)?;
        record_attempt_output(&mut db, &unit, 0, "ok", "original")?;
        bom::history::commit(&mut db, &unit, Some(&job), None, Some(true), None)?;
        Ok((db, job, unit))
    }

    fn ask(db: &SqliteStore) -> Result<JobDecision> {
        let q: About = serde_json::from_value(json!({"kind":"step","ord":1}))?;
        Ok(job_decision(db, "read", &q)?.unwrap())
    }

    #[test]
    fn operator_judgment_binds_the_build_output_without_making_a_reviewer() -> Result<()> {
        use crate::assurance::{ReviewCheck, JUDGE, OPERATOR_JUDGE, SKIP_NO_DISTINCT_SEAT};
        use crate::interaction::{open_gate, InteractionStatus};
        for typed in [false, true] {
            let (mut db, mut job, mut unit) = recorded(PhaseRole::Creator, vec![])?;
            job.unit_ix = 0;
            job.assurance = Default::default();
            job.status = domain::SessionStatus::AwaitingHuman;
            let mut gate = open_gate(
                &job.id,
                unit.ord,
                None,
                "Judge the work",
                "judge_unavailable",
                7,
            );
            gate.gate_seq = 1;
            unit.status = UnitStatus::Rejected;
            unit.denial = Some(domain::UnitDenial::new(
                domain::DENIAL_SOURCE_JUDGE_UNAVAILABLE,
                "no verdict",
            ));
            unit.denials_behind = Some(crate::pipeline::fold_record(
                unit.denial.clone(),
                None,
                vec![],
            ));
            let mut receipt = AssuranceReceipt::for_run(&job.assurance, 0);
            receipt.executing_seat = unit.assigned_cli.clone();
            receipt.tree = Some("1".repeat(40));
            if typed {
                receipt.reviews.push(ReviewCheck {
                    role: Role::Judge,
                    ord: unit.ord,
                    attempt: 0,
                    seat: None,
                    method: ReviewMethod::Unverified,
                    outcome: ReviewOutcome::Unavailable,
                    accepted: false,
                    subject: None,
                });
            } else {
                receipt.skip(JUDGE, SKIP_NO_DISTINCT_SEAT, None);
            }
            unit.assurance = Some(receipt.clone());
            let mut output = db
                .get_node(&synthetic_symbol(WORK_OUTPUT, &unit.id))?
                .unwrap();
            output
                .metadata
                .insert("resolution".into(), json!("rejected"));
            domain::put_nodes(&mut db, &[job.to_node(), gate.to_node(), output.clone()])?;
            bom::history::commit(&mut db, &unit, Some(&job), None, Some(true), None)?;
            let question = ask(&db)?;
            assert_eq!(question.judge_unavailable, Some(true));
            let judge = question
                .obligations
                .iter()
                .find(|r| r.check == "judge")
                .unwrap();
            assert_eq!(
                (judge.code, judge.state, judge.waiting_for),
                ("judge_unavailable", Open, "person")
            );
            assert!(judge.blocking && judge.by.is_none() && question.needs_actions());
            let act = |u: &WorkUnit, r: &mut AssuranceReceipt| {
                bom::history::operator_review(
                    &db,
                    &job,
                    std::slice::from_ref(u),
                    u,
                    r,
                    "operator-1",
                    9,
                )
            };
            let mut unsafe_unit = unit.clone();
            unsafe_unit
                .denials_behind
                .as_mut()
                .unwrap()
                .push(domain::UnitDenial::new("governance", "hold"));
            assert!(act(&unsafe_unit, &mut receipt.clone())?.is_empty());
            let mut changed = unit.clone();
            changed.last_attempt = Some(1);
            assert!(act(&changed, &mut receipt.clone())?.is_empty());
            receipt.ran(OPERATOR_JUDGE);
            receipt.judge = Some("operator:operator-1".into());
            let mut nodes = act(&unit, &mut receipt)?;
            assert!(!nodes.is_empty());
            assert!(receipt.reviews.iter().all(|r| !r.accepted));
            unit.status = UnitStatus::Done;
            unit.denial = None;
            unit.denials_behind = Some(vec![]);
            unit.assurance = Some(receipt);
            gate.status = InteractionStatus::Answered;
            job.status = domain::SessionStatus::Completed;
            output
                .metadata
                .insert("resolution".into(), json!("resolved"));
            nodes.extend([
                unit.to_node(),
                gate.to_node(),
                job.to_node(),
                output.clone(),
            ]);
            domain::put_nodes(&mut db, &nodes)?;
            let accepted = ask(&db)?;
            assert_eq!(accepted.judge_unavailable, None);
            assert_eq!(accepted.state, Satisfied);
            let judge = accepted
                .obligations
                .iter()
                .find(|r| r.check == "judge")
                .unwrap();
            let result = accepted
                .obligations
                .iter()
                .find(|r| r.check == "output")
                .unwrap();
            assert_eq!(
                (judge.code, judge.outcome, judge.method),
                ("operator_judgment", Some("accepted"), None)
            );
            assert_eq!(
                (judge.by.as_deref(), judge.by_kind, judge.at),
                (Some("operator-1"), Some("person"), Some(9))
            );
            assert_eq!(
                (result.state, result.by.as_deref()),
                (Satisfied, Some("claude"))
            );
            assert_eq!(
                judge.subject.as_ref().unwrap().digest,
                result.subject.as_ref().unwrap().digest
            );
            let history = bom::history::read(&db, &job.id)?;
            let last = history.last().unwrap();
            assert_eq!(
                last.operator_judge.as_ref().unwrap().source_occurrence,
                history[history.len() - 2].occurrence
            );
            assert_eq!(history[history.len() - 2].status, UnitStatus::Rejected);
            output.metadata.insert("output".into(), json!("different"));
            put_node(&mut db, output)?;
            let stale = ask(&db)?;
            assert!(!stale
                .obligations
                .iter()
                .any(|r| r.code == "operator_judgment"));
            assert_ne!(stale.state, Satisfied);
        }
        Ok(())
    }

    #[test]
    fn step_expectations_cannot_be_echoed_as_a_matching_result() -> Result<()> {
        let (db, _, _) = recorded(PhaseRole::Creator, vec![])?;
        let valid = ask(&db)?;
        assert_eq!(valid.state, Satisfied);
        for extra in [
            json!({"digest":"2".repeat(64)}),
            json!({"tree":"3".repeat(40)}),
        ] {
            let mut query = json!({"kind":"step","ord":1});
            query
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            // A shape that this reader cannot verify may also be rejected up front.
            if let Ok(q) = serde_json::from_value::<About>(query) {
                if let Ok(Some(answer)) = job_decision(&db, "read", &q) {
                    assert_ne!(answer.state, Satisfied, "ignored {:?}", q);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn optional_skips_are_visible_without_requiring_an_extra_review() -> Result<()> {
        let (db, _, _) = recorded(PhaseRole::Evaluator, vec![])?;
        let answer = ask(&db)?;
        assert_eq!(answer.state, Satisfied);
        for kind in ["review", "judge"] {
            assert!(
                answer
                    .obligations
                    .iter()
                    .any(|o| o.check == kind && !o.blocking && o.outcome == Some("skipped")),
                "missing nonblocking {kind} skip"
            );
        }
        Ok(())
    }

    #[test]
    fn a_required_instrument_cannot_be_dropped_by_a_skip_label() -> Result<()> {
        let (mut db, mut job, _) = recorded(PhaseRole::Evaluator, vec![])?;
        job.assurance = crate::assurance::RunAssurance::default();
        put_node(&mut db, job.to_node())?;
        let answer = ask(&db)?;
        assert!(answer
            .obligations
            .iter()
            .any(|o| o.check == "review" && o.blocking && o.state == Open));
        Ok(())
    }

    fn verdict(status: RuleStatus, how: RuleHow) -> RuleVerdict {
        RuleVerdict {
            rule_id: "first".into(),
            status,
            how,
            rule_key: "a".repeat(64),
            evidence_key: Some("b".repeat(64)),
            ..Default::default()
        }
    }

    #[test]
    fn held_rules_distinguish_missing_worker_proof_from_ordinary_failure() -> Result<()> {
        let (mut db, mut job, _) = recorded(PhaseRole::Creator, vec![])?;
        let mut unit = WorkUnit::pending("read:deliver", "read", 2, "send");
        unit.status = UnitStatus::Rejected;
        unit.last_attempt = Some(0);
        unit.tool_cmd = Some(vec!["deliver".into()]);
        unit.denial = Some(domain::UnitDenial::new(
            crate::deliver_lift::DENIAL_SOURCE_DELIVER_REFUSAL,
            "held",
        ));
        unit.rule_check = Some(crate::rule_check::RuleCheckReport {
            rows: vec![
                verdict(RuleStatus::Kept, RuleHow::Judge),
                RuleVerdict {
                    rule_id: "other".into(),
                    ..verdict(RuleStatus::Unchecked, RuleHow::None)
                },
            ],
            ..Default::default()
        });
        put_node(&mut db, unit.to_node())?;
        job.unit_ix = 1;
        put_node(&mut db, job.to_node())?;
        let q = serde_json::from_value(json!({"kind":"step","ord":2}))?;
        for attempt in [0, 1] {
            crate::published_delivery::record(
                &mut db,
                &crate::published_delivery::PublishedDelivery {
                    session_id: job.id.clone(),
                    unit_id: unit.id.clone(),
                    attempt,
                    repository: job.repo_ref.clone(),
                    stopped_before_send: true,
                    ..Default::default()
                },
            )?;
            let answer = job_decision(&db, "read", &q)?.unwrap();
            let row = answer
                .obligations
                .iter()
                .find(|r| r.rule_id.as_deref() == Some("first"))
                .unwrap();
            assert_eq!(
                (row.state, row.code, row.by.as_ref(), row.occurrence),
                (Unknown, "rule_unbound", None, None)
            );
            assert_eq!(
                (row.missing[0].field, row.missing[0].writer),
                if attempt == 0 {
                    ("preSend.rules", "delivery_rule_guard")
                } else {
                    ("gate.rules", "rule_check")
                }
            );
            assert!(answer
                .obligations
                .iter()
                .any(|x| x.rule_id.as_deref() == Some("other") && x.state == Open));
        }
        Ok(())
    }

    #[test]
    fn held_skip_uses_the_ruling_revision_even_when_the_tree_is_restored() -> Result<()> {
        use crate::rule_check::tests::{carried_skip, reviewed_skip};
        let (mut db, job, mut unit) = recorded(PhaseRole::Evaluator, vec![])?;
        let mut skip = carried_skip(&reviewed_skip(&[], None), "inspected");
        skip.ord = Some(unit.ord);
        skip.seat_attempt = Some(0);
        skip.rulings_rev = Some(crate::actor::rulings_revision(&job.problem, &[], &[]));
        unit.rule_skips.push(skip);
        let mut latest = reviewed_skip(&unit.rule_skips, None);
        latest.rows[0].evidence_key = Some("c".repeat(64));
        unit.assurance.as_mut().unwrap().rules = latest.rows.clone();
        unit.rule_check = Some(latest);
        bom::history::commit(&mut db, &unit, Some(&job), None, Some(true), None)?;
        let mut to = WorkUnit::pending("read:deliver", "read", 2, "delivery");
        for expected in ["inputs", "intent"] {
            if expected == "intent" {
                to.operator_rulings.push(domain::OperatorRuling {
                    action: "request_changes".into(),
                    text: "Check again.".into(),
                    attempt: 0,
                    at: 2,
                });
                put_node(&mut db, to.to_node())?;
            }
            let row = ask(&db)?
                .obligations
                .into_iter()
                .find(|r| r.check == "rule")
                .unwrap();
            assert_eq!(
                (row.state, row.code, row.outcome, row.by),
                (Unknown, "rule_unbound", Some("unanswered"), None)
            );
            assert_eq!(row.changed, [expected]);
            assert!(row.missing.is_empty());
        }
        Ok(())
    }

    #[test]
    fn skipped_status_alone_cannot_attest_a_recorded_operator_reason() -> Result<()> {
        let (db, _, _) = recorded(
            PhaseRole::Creator,
            vec![verdict(RuleStatus::Skipped, RuleHow::Operator)],
        )?;
        let answer = ask(&db)?;
        assert!(answer
            .obligations
            .iter()
            .any(|o| o.check == "rule" && o.state == Unknown && !o.missing.is_empty()));
        Ok(())
    }

    #[test]
    fn one_unidentified_gate_fact_cannot_attest_two_distinct_rules() -> Result<()> {
        let first = verdict(RuleStatus::Kept, RuleHow::Machine);
        let (db, job, mut unit) = recorded(PhaseRole::Creator, vec![first.clone()])?;
        let mut answer = ask(&db)?;
        assert!(answer
            .obligations
            .iter()
            .any(|o| o.check == "rule" && o.state == Satisfied));
        let mut event = event_for(&db, &job, &unit)?.unwrap();
        // Simulate a pre-ID event and a report with two otherwise identical rules.
        event.facts.rules[0].rule_id = None;
        unit.assurance.as_mut().unwrap().rules.push(RuleVerdict {
            rule_id: "second".into(),
            ..first
        });
        answer.obligations.clear();
        rules(
            &mut answer,
            &db,
            &job,
            std::slice::from_ref(&unit),
            &unit,
            Some(&event),
        )?;
        assert_eq!(
            answer
                .obligations
                .iter()
                .filter(|o| o.check == "rule" && o.state == Unknown)
                .count(),
            2
        );
        Ok(())
    }
}
