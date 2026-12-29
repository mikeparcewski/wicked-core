//! Which steering rules apply at the deliver step, each with its identity and why it applies, and
//! what the run's earlier verdict on it was ruled on.
//!
//! A run reads its rules at each review. A rule added or edited while the run waits for delivery was
//! never put to that review, and a verdict given on the rule's old words says nothing about its new
//! ones. [`rules_at_delivery`] sets the rules in force NOW beside the rows the run's gates recorded.
//! It is pure, reads no store, asks no judge and answers no gate: the caller enforces.
//!
//! Identity is [`crate::rule_check::rule_key`], the digest every recorded row already carries, so
//! nothing here can call a rule the same that a review would check again. Applicability is the
//! review's own: the same scope fit ([`crate::steering_packs::out_of_scope`]) and the same match
//! ([`wicked_governance::match_rules`]).
//!
//! It compares the RULE only. Whether the verdict's change, instructions and policy are the ones being
//! delivered is the caller's comparison, on [`EarlierVerdict::evidence_key`].

use crate::rule_check::{delivery_only, rule_key, RuleHow, RuleStatus, RuleVerdict};
use wicked_governance::{ConformanceRule, JobFacts, MatchRule, MatchStatus, RuleMatch};

/// One rule in force at delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeliveryRule {
    pub id: String,
    /// The rule's content now ([`rule_key`]): severity, type, words, criteria, obligations, scope.
    pub key: String,
    /// Whether it applies to this job, with every fact that decided it.
    pub applies: MatchStatus,
    pub why: Vec<String>,
    pub judged_on: JudgedOn,
    pub standing: Standing,
}

/// What a check of the rule reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JudgedOn {
    Change,
    /// Its recorded data puts its subject at the delivery ([`delivery_only`]).
    PullRequestText,
}

/// What the run's latest row on a rule is worth for the rule as it is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Standing {
    /// No earlier gate recorded the rule: it was added, or came into scope, afterwards.
    New,
    /// The latest row was ruled on other content of the rule: it never counts for this one.
    Changed(EarlierVerdict),
    /// The latest row was ruled on this very rule.
    Same(EarlierVerdict),
}

/// The run's latest row on a rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EarlierVerdict {
    /// The unit whose gate recorded it.
    pub ord: u32,
    pub status: RuleStatus,
    pub rule_key: String,
    /// The evidence it read. `None` on a row settled by a fact ([`Self::by_fact`]): there is nothing
    /// to compare, so the caller re-derives the fact rather than trust it.
    pub evidence_key: Option<String>,
    pub by_fact: bool,
}

/// The rules at delivery, in the review's reading order, and the verdicts whose rule is not in force
/// any more.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RulesAtDelivery {
    pub rules: Vec<DeliveryRule>,
    /// Rule id and its latest row: retired, replaced or out of the project's scope since.
    pub gone: Vec<(String, EarlierVerdict)>,
}

impl DeliveryRule {
    /// Whether the rule must be checked at delivery whatever the change is: it is not ruled out by a
    /// fact now, and either only the delivery can show it, or nobody decided on this very rule. A rule
    /// the review ruled out by a fact and that applies now was never decided on. `false` is NOT
    /// "settled": the verdict's status and evidence are still to be compared.
    pub fn needs_check(&self) -> bool {
        self.applies != MatchStatus::NotApplicable
            && (self.judged_on == JudgedOn::PullRequestText
                || match &self.standing {
                    Standing::Same(e) => {
                        matches!(
                            e.status,
                            RuleStatus::Unchecked | RuleStatus::Disputed | RuleStatus::Deferred
                        ) || (e.status == RuleStatus::NotApplicable && e.by_fact)
                    }
                    Standing::New | Standing::Changed(_) => true,
                })
    }
}

/// `in_force`: [`crate::rule_check::rules_in_force`], read at delivery. `fit` and `facts`: as the
/// review builds them for the delivered change, with the whole run's steps
/// ([`crate::rule_check::steps_of`]; a deliver unit's own `rule_steps` is empty). `rows`: every rule row of the run's earlier gates with
/// its unit's ord, in any order. `delivers`: whether the run has a deliver step.
pub(crate) fn rules_at_delivery(
    in_force: &[ConformanceRule],
    fit: &crate::steering_packs::RunFit,
    facts: &JobFacts,
    rows: &[(u32, &RuleVerdict)],
    delivers: bool,
) -> RulesAtDelivery {
    let earlier = |id: &str| {
        rows.iter()
            .filter(|(_, r)| r.rule_id == id)
            // The last one recorded at the highest ord.
            .max_by_key(|(ord, _)| *ord)
            .map(|(ord, r)| EarlierVerdict {
                ord: *ord,
                status: r.status,
                rule_key: r.rule_key.clone(),
                evidence_key: r.evidence_key.clone(),
                by_fact: r.how == RuleHow::Fact,
            })
    };
    let match_rules: Vec<MatchRule> = in_force.iter().map(MatchRule::from).collect();
    let rules = wicked_governance::match_rules(&match_rules, facts)
        .into_iter()
        .filter_map(|m| {
            let rule = in_force.iter().find(|r| r.id == m.rule_id)?;
            Some(at_delivery(rule, m, fit, delivers, earlier(&rule.id)))
        })
        .collect();
    let mut gone: Vec<(String, EarlierVerdict)> = Vec::new();
    for (_, r) in rows {
        if in_force.iter().any(|f| f.id == r.rule_id) || gone.iter().any(|(id, _)| *id == r.rule_id)
        {
            continue;
        }
        gone.extend(earlier(&r.rule_id).map(|e| (r.rule_id.clone(), e)));
    }
    RulesAtDelivery { rules, gone }
}

fn at_delivery(
    rule: &ConformanceRule,
    m: RuleMatch,
    fit: &crate::steering_packs::RunFit,
    delivers: bool,
    earlier: Option<EarlierVerdict>,
) -> DeliveryRule {
    let key = rule_key(rule);
    let judged_on = if delivery_only(rule) {
        JudgedOn::PullRequestText
    } else {
        JudgedOn::Change
    };
    let ruled_out = crate::steering_packs::out_of_scope(rule, fit).or_else(|| {
        (judged_on == JudgedOn::PullRequestText && !delivers)
            .then_some("its subject is the delivery and this run has no deliver step")
    });
    let (applies, why) = match ruled_out {
        Some(why) => (MatchStatus::NotApplicable, vec![why.to_string()]),
        None => (m.status, m.facts.into_iter().map(|f| f.detail).collect()),
    };
    let standing = match earlier {
        // A row with no key was recorded when the rules could not be read: it names no rule content.
        Some(e) if e.rule_key.is_empty() => Standing::New,
        Some(e) if e.rule_key == key => Standing::Same(e),
        Some(e) => Standing::Changed(e),
        None => Standing::New,
    };
    DeliveryRule {
        id: rule.id.clone(),
        key,
        applies,
        why,
        judged_on,
        standing,
    }
}

#[cfg(test)]
#[path = "delivery_rules_tests.rs"]
mod tests;
