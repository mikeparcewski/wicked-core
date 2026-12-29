//! What a delivery that worked has published, kept so that a rule about the pull request can be
//! judged again WITHOUT delivering again.
//!
//! A rule deferred to delivery is judged after the deliver command ran, on the pull request text it
//! handed back. When that rule is held or broken, the person re-checks it or skips it with a reason.
//! Both used to run the whole deliver command a second time: it pushed again, opened a second pull
//! request where the first had been closed, and was refused where the first had been merged, where
//! main had moved, or on a revision, although the delivery had worked.
//!
//! So the engine keeps this record at the delivery and the retry reads only it ([`for_retry`]):
//! nothing is lifted, pushed, opened or edited. An explicit repeat delivery follows the normal
//! review and approval path for the current tree and commit.
//!
//! The text lives in this node of the run's own store and nowhere else: not on the unit, not on an
//! event, not on a receipt, all of which leave the engine.

use serde::{Deserialize, Serialize};
use wicked_apps_core::{
    synthetic_symbol, GraphRead, GraphStore, Language, Location, Node, NodeKind, Span,
    SYMBOL_SCHEME,
};

use crate::domain::{AgentSession, WorkUnit};

const KIND: &str = "published_delivery";

/// One delivery that worked, by the attempt that made it.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedDelivery {
    pub session_id: String,
    pub unit_id: String,
    pub attempt: u32,
    /// The registered repository delivered from.
    pub repository: Option<String>,
    /// The pull (or merge) request the deliver command named; `None` for a delivery without one.
    pub pull_request: Option<String>,
    /// The tree the lift certified for this delivery.
    pub tree: Option<String>,
    /// The digest of the repository check set that ran for it ([`crate::repo_checks::FloorKey`]).
    pub checks: Option<String>,
    /// The rules it left to be judged on its text.
    pub deferred: Vec<String>,
    /// The published title and body exactly as the command handed them back; `None` when it handed
    /// none back (a revision, a push without a pull request).
    pub text: Option<String>,
    /// SHA-256 of `text`.
    pub digest: Option<String>,
    /// What the command printed: the step's result, which a retry hands on unchanged.
    pub output: String,
    /// A new delivery of this unit has started: what the record said no longer holds.
    #[serde(default)]
    pub void: bool,
    /// Only a refusal at the pre-command rule guard proves that nothing was sent.
    #[serde(default)]
    pub stopped_before_send: bool,
    /// Private evidence beside the marker. Never consumed by send or retry.
    #[serde(skip)]
    pub(crate) held_rules: Option<crate::assurance::bom::decisions::HeldRules>,
    /// Pre-upgrade successful attempt. Never reconstruct its text or authorize a send.
    #[serde(skip)]
    pub legacy: Option<Box<crate::rule_check::RuleCheckReport>>,
}

/// Never the text: a debug print of the evidence goes to logs.
impl std::fmt::Debug for PublishedDelivery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PublishedDelivery")
            .field("unit_id", &self.unit_id)
            .field("attempt", &self.attempt)
            .field("digest", &self.digest)
            .finish_non_exhaustive()
    }
}

fn digest(text: &str) -> String {
    crate::draft_render::sha256_hex(text.as_bytes())
}

/// The last pull or merge request address in the deliver command's output.
fn pull_request_in(output: &str) -> Option<String> {
    output
        .split_whitespace()
        .rev()
        .map(|w| w.trim_matches(|c: char| !c.is_ascii_alphanumeric()))
        .find(|w| {
            w.starts_with("https://")
                && ["/pull/", "/pullrequest/", "/merge_requests/"]
                    .iter()
                    .any(|p| {
                        w.rsplit_once(p).is_some_and(|(_, n)| {
                            !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
                        })
                    })
        })
        .map(str::to_string)
}

impl PublishedDelivery {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        session_id: &str,
        unit_id: &str,
        attempt: u32,
        repository: Option<String>,
        deferred: Vec<String>,
        text: Option<String>,
        output: &str,
        tree: Option<String>,
        checks: Option<&crate::repo_checks::RepoChecksReport>,
    ) -> Self {
        let text = text.filter(|t| !t.trim().is_empty());
        Self {
            session_id: session_id.to_string(),
            unit_id: unit_id.to_string(),
            attempt,
            repository,
            pull_request: pull_request_in(output),
            tree,
            checks: checks
                .and_then(|r| r.key.as_ref())
                .map(|k| k.checks.clone()),
            deferred,
            digest: text.as_deref().map(digest),
            text,
            output: output.to_string(),
            void: false,
            stopped_before_send: false,
            held_rules: None,
            legacy: None,
        }
    }

    /// The recorded text, or why there is none to judge: none was published, or the store no longer
    /// holds exactly what was (its secret redaction rewrote a word). Never a changed text.
    pub(crate) fn text(&self) -> Result<String, String> {
        match (&self.text, &self.digest) {
            (Some(t), Some(d)) if digest(t) == *d => Ok(t.clone()),
            (None, None) => {
                Err("the delivery did not hand back the pull request text it published".into())
            }
            _ => Err(
                "the recorded pull request text is not exactly the published one any more".into(),
            ),
        }
    }
}

pub(crate) fn record(store: &mut dyn GraphStore, d: &PublishedDelivery) -> anyhow::Result<()> {
    let mut node = Node::new(
        synthetic_symbol(KIND, &d.unit_id),
        NodeKind::Other(KIND.to_string()),
        d.unit_id.clone(),
        Language::new(SYMBOL_SCHEME),
        Location::new(format!("{KIND}/{}", d.unit_id), Span::ZERO),
    );
    node.metadata
        .insert("delivery".into(), serde_json::to_value(d)?);
    if let Some(proof) = d.held_rules.as_ref().filter(|_| d.stopped_before_send) {
        node.metadata
            .insert("held_rules".into(), serde_json::to_value(proof)?);
    }
    crate::domain::put_node(store, node)
}

/// This optional observation never participates in classifying a delivery.
pub(crate) fn held_rules(
    store: &dyn GraphRead,
    id: &str,
) -> anyhow::Result<Option<crate::assurance::bom::decisions::HeldRules>> {
    Ok(store
        .get_node(&synthetic_symbol(KIND, id))?
        .and_then(|n| serde_json::from_value(n.metadata.get("held_rules")?.clone()).ok()))
}

fn read(store: &dyn GraphRead, unit_id: &str) -> anyhow::Result<Option<PublishedDelivery>> {
    Ok(store
        .get_node(&synthetic_symbol(KIND, unit_id))?
        .and_then(|n| n.metadata.get("delivery").cloned())
        .map(serde_json::from_value)
        .transpose()?)
}

/// Before the deliver command runs (again): whatever an earlier one published is no longer what a
/// retry may stand on, however this one ends.
pub(crate) fn void(store: &mut dyn GraphStore, unit_id: &str) -> anyhow::Result<()> {
    if read(&*store, unit_id)?.is_some_and(|d| !d.void) {
        record(
            store,
            &PublishedDelivery {
                unit_id: unit_id.to_string(),
                void: true,
                ..Default::default()
            },
        )?;
    }
    Ok(())
}

/// The delivery a rule re-check of `unit` is judged on: the deliver step, held on its rules after
/// a delivery that worked, with exactly that attempt's record for this run and repository. `None`
/// = this dispatch is a delivery.
pub(crate) fn for_retry(
    store: &dyn GraphRead,
    session: &AgentSession,
    unit: &WorkUnit,
) -> anyhow::Result<Option<PublishedDelivery>> {
    if !crate::deliver_lift::is_deliver_unit(unit) {
        return Ok(None);
    }
    let Some(asked) = unit.requested_rejudge.as_ref().filter(|r| !r.consumed) else {
        return Ok(None);
    };
    of_attempt(store, session, unit, asked.attempt)
}

const UNKNOWN: &str = "DELIVERY_UNKNOWN: the prior delivery could not be verified. No command was run. Review the original delivery before requesting another send.";

fn classify(
    saved: Option<PublishedDelivery>,
    run: &str,
    id: &str,
    repo: &Option<String>,
    attempt: u32,
) -> anyhow::Result<Option<PublishedDelivery>> {
    let d = saved.ok_or_else(|| anyhow::anyhow!(UNKNOWN))?;
    anyhow::ensure!(
        !d.void
            && d.session_id == run
            && d.unit_id == id
            && d.attempt == attempt
            && &d.repository == repo,
        UNKNOWN
    );
    if d.stopped_before_send {
        anyhow::ensure!(
            d.text.is_none()
                && d.digest.is_none()
                && d.output.is_empty()
                && d.tree.is_none()
                && d.checks.is_none()
                && d.pull_request.is_none()
                && d.deferred.is_empty()
                && d.legacy.is_none(),
            UNKNOWN
        );
        return Ok(None);
    }
    anyhow::ensure!(!d.deferred.is_empty() || d.legacy.is_some(), UNKNOWN);
    Ok(Some(d))
}

fn legacy_output(
    store: &dyn GraphRead,
    run: &str,
    unit: &WorkUnit,
    attempt: u32,
) -> anyhow::Result<String> {
    let old = store
        .get_node(&crate::execute::attempt_output_symbol(&unit.id, attempt))?
        .ok_or_else(|| anyhow::anyhow!(UNKNOWN))?;
    let m = &old.metadata;
    anyhow::ensure!(
        m.get("session_id").and_then(|v| v.as_str()) == Some(run)
            && m.get("unit_id").and_then(|v| v.as_str()) == Some(unit.id.as_str())
            && m.get("attempt").and_then(|v| v.as_u64()) == Some(u64::from(attempt))
            && m.get("step_status").and_then(|v| v.as_str()) == Some("ok"),
        UNKNOWN
    );
    Ok(m.get("output")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string())
}

pub(crate) fn of_attempt(
    store: &dyn GraphRead,
    session: &AgentSession,
    unit: &WorkUnit,
    attempt: u32,
) -> anyhow::Result<Option<PublishedDelivery>> {
    let mut saved = read(store, &unit.id)?;
    anyhow::ensure!(unit.session_id == session.id, UNKNOWN);
    if saved.is_none() {
        // Earlier engines already kept the tool's status separately from the rule's denial.
        // Neither a failed command (possibly a partial push) nor no record proves a safe send.
        let output = legacy_output(store, &session.id, unit, attempt)?;
        let previous = unit
            .rule_check
            .as_ref()
            .filter(|p| !p.rows.is_empty() && (p.hold().is_some() || p.denial().is_some()))
            .ok_or_else(|| anyhow::anyhow!(UNKNOWN))?;
        saved = Some(PublishedDelivery {
            session_id: session.id.clone(),
            unit_id: unit.id.clone(),
            repository: session.repo_ref.clone(),
            attempt,
            output,
            legacy: Some(Box::new(crate::rule_check::RuleCheckReport {
                rows: previous.rows.clone(),
                note: Some("The delivery completed before its published text was recorded. No new rule verdict is available.".into()),
                ..Default::default()
            })),
            ..Default::default()
        });
    }
    classify(saved, &session.id, &unit.id, &session.repo_ref, attempt)
}

/// No judgment can be made on missing published text. Preserve every prior ruling,
/// applying only this answer's validated waivers on the identical evidence and rule.
pub(crate) fn legacy_skips(
    report: &mut crate::rule_check::RuleCheckReport,
    skips: &[crate::rule_check::RuleSkip],
    attempt: u32,
    at: i64,
    rules: &[wicked_governance::ConformanceRule],
) {
    use crate::rule_check::{rule_key, RuleHow, RuleStatus};
    for row in &mut report.rows {
        if !row.may_skip()
            || !rules
                .iter()
                .any(|r| r.id == row.rule_id && rule_key(r) == row.rule_key)
        {
            continue;
        }
        if let Some(s) = skips.iter().rev().find(|s| {
            s.at == at
                && s.seat_attempt == Some(attempt)
                && s.rule_id == row.rule_id
                && s.rule_key == row.rule_key
                && Some(&s.evidence_key) == row.evidence_key.as_ref()
                && !s.reason.trim().is_empty()
        }) {
            row.status = RuleStatus::Skipped;
            row.how = RuleHow::Operator;
            row.reason = format!("skipped by {}: {}", s.by, s.reason);
            row.judge = None;
        }
    }
}

/// Whether answering `unit`'s rule gate judges the rules alone (the gate's own words say which).
pub(crate) fn rules_alone(store: &dyn GraphRead, session: &AgentSession, unit: &WorkUnit) -> bool {
    let attempt = unit
        .requested_rejudge
        .as_ref()
        .filter(|r| r.consumed)
        .map_or(unit.last_attempt.unwrap_or(0), |r| r.attempt);
    crate::deliver_lift::is_deliver_unit(unit)
        && of_attempt(store, session, unit, attempt).is_ok_and(|d| d.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn made(text: Option<&str>) -> PublishedDelivery {
        PublishedDelivery::new(
            "s",
            "s:deliver",
            2,
            Some("r".into()),
            vec!["alpha".into()],
            text.map(str::to_string),
            "pushed\nhttps://github.com/o/r/pull/7\n",
            None,
            None,
        )
    }

    #[test]
    fn only_the_exact_published_text_is_judged() {
        let mut d = made(Some("Title\n\nbody\n"));
        assert_eq!(d.text().unwrap(), "Title\n\nbody\n");
        d.text = Some("Title\n\n[redacted]\n".into());
        assert!(d.text().unwrap_err().contains("not exactly"));
        assert!(made(None).text().is_err());
        assert!(made(Some(" \n")).text().is_err());
    }

    #[test]
    fn the_pull_request_is_the_last_address_the_command_named() {
        for (out, want) in [
            (
                "https://github.com/o/r/pull/7",
                Some("https://github.com/o/r/pull/7"),
            ),
            (
                "a https://x.y/o/r/pull/7 then (https://x.y/o/r/pull/8).",
                Some("https://x.y/o/r/pull/8"),
            ),
            (
                "https://git.x/o/r/-/merge_requests/3\n",
                Some("https://git.x/o/r/-/merge_requests/3"),
            ),
            ("https://github.com/o/r/compare/main...b", None),
            ("https://github.com/o/r/pull/new", None),
        ] {
            assert_eq!(pull_request_in(out).as_deref(), want, "{out}");
        }
    }

    #[test]
    fn only_a_positive_pre_command_refusal_allows_a_retry_to_send() {
        let route = |d| classify(d, "s", "s:deliver", &Some("r".into()), 2);
        let d = made(Some("real body"));
        assert!(route(Some(d.clone())).unwrap().is_some());
        assert!(route(None).is_err());
        assert!(route(Some(PublishedDelivery {
            attempt: 1,
            ..d.clone()
        }))
        .is_err());
        assert!(route(Some(PublishedDelivery {
            void: true,
            ..d.clone()
        }))
        .is_err());
        assert!(route(Some(PublishedDelivery {
            stopped_before_send: true,
            ..d.clone()
        }))
        .is_err());
        assert!(route(Some(PublishedDelivery {
            session_id: d.session_id,
            unit_id: d.unit_id,
            repository: d.repository,
            attempt: 2,
            stopped_before_send: true,
            ..Default::default()
        }))
        .unwrap()
        .is_none());
    }

    #[test]
    fn old_command_status_must_be_successful_on_the_right_job_and_attempt() {
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let unit = WorkUnit::pending("s:deliver", "s", 1, "publish");
        crate::execute::record_attempt_output(&mut store, &unit, 0, "ok", "published").unwrap();
        crate::execute::record_attempt_output(&mut store, &unit, 1, "failed", "partial").unwrap();
        assert_eq!(legacy_output(&store, "s", &unit, 0).unwrap(), "published");
        assert!(legacy_output(&store, "other", &unit, 0).is_err());
        assert!(legacy_output(&store, "s", &unit, 1).is_err());
        assert!(legacy_output(&store, "s", &unit, 2).is_err());
    }

    #[test]
    fn legacy_answer_preserves_old_outcome_unless_the_exact_rule_is_waived() {
        use crate::rule_check::{rule_key, RuleCheckReport, RuleSkip, RuleStatus, RuleVerdict};
        let rules = vec![wicked_governance::ConformanceRule {
            id: "delivery".into(),
            statement: "Link the issue".into(),
            ..Default::default()
        }];
        let row = RuleVerdict {
            rule_id: rules[0].id.clone(),
            rule_key: rule_key(&rules[0]),
            evidence_key: Some("prior".into()),
            status: RuleStatus::Unchecked,
            ..Default::default()
        };
        let mut report = RuleCheckReport {
            rows: vec![row.clone()],
            ..Default::default()
        };
        let mut skips = vec![RuleSkip {
            rule_id: row.rule_id.clone(),
            reason: "I checked the publication".into(),
            by: "operator".into(),
            at: 12,
            rule_key: row.rule_key,
            evidence_key: "other".into(),
            seat_attempt: Some(1),
            instruction: None,
            carry_key: None,
            ord: Some(1),
            rulings_rev: None,
        }];
        legacy_skips(&mut report, &[], 1, 12, &rules);
        legacy_skips(&mut report, &skips, 1, 12, &rules);
        skips[0].evidence_key = "prior".into();
        legacy_skips(&mut report, &skips, 2, 12, &rules);
        legacy_skips(&mut report, &skips, 1, 11, &rules);
        legacy_skips(&mut report, &skips, 1, 12, &[]);
        assert_eq!(report.rows[0].status, RuleStatus::Unchecked);
        legacy_skips(&mut report, &skips, 1, 12, &rules);
        assert_eq!(report.rows[0].status, RuleStatus::Skipped);
        assert_eq!(report.calls, 0);
        report.rows[0].status = RuleStatus::Broken;
        report.rows[0].waivable = Some(false);
        legacy_skips(&mut report, &skips, 1, 12, &rules);
        assert_eq!(report.rows[0].status, RuleStatus::Broken);
    }

    #[test]
    fn a_debug_print_never_shows_the_text() {
        assert!(!format!("{:?}", made(Some("quokka"))).contains("quokka"));
    }
}
