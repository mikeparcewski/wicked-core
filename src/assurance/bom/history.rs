//! A gate fold is retained even if a retry or rewind replaces the unit.
//! The actor is the single writer. Only the two bounded lookup cursors move.
//! This log never evaluates policy or confers credit on a later attempt.
use super::{digest, domain, Facts, PhaseRole, ReviewCheck, ReviewMinimum, UnitStatus, WorkUnit};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use wicked_apps_core::{
    synthetic_symbol, GraphRead, GraphStore, Language, Location, Node, NodeKind, Span, ToNode,
    SYMBOL_SCHEME,
};
use wicked_estate_core::SymbolQuery;

const ROW: &str = "workflow_gate_record";
const RUN: &str = "workflow_gate_sequence";
const ATTEMPT: &str = "workflow_gate_attempt";

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecordedJudgment {
    pub decision: ReviewCheck,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GateRecord {
    /// Separate occurrence for an explicit judgment. Preserve the earlier
    /// machine denial, including the judge's failure and all its reasons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_judge: Option<OperatorDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_decision_digest: Option<String>,
    pub run_id: String,
    pub unit_id: String,
    pub revision: Option<u32>,
    pub ord: u32,
    pub attempt: u32,
    /// One-based commit order within the run and within this attempt.
    pub occurrence: u64,
    pub evaluation: u64,
    /// Status at this machine gate. Team or human acceptance may still be pending.
    pub status: UnitStatus,
    pub gate: crate::workflow::GateSpec,
    pub role: PhaseRole,
    pub intent_digest: Option<String>,
    pub definition_digest: String,
    pub review_minimum: Option<ReviewMinimum>,
    pub output_digest: Option<String>,
    pub output_attempt: Option<u32>,
    pub assigned_seat: Option<String>,
    pub output_by: Option<String>,
    pub excluded_contributors: Vec<String>,
    pub authors: Vec<String>,
    pub gatherers: Vec<String>,
    pub review_edits: Vec<domain::ReviewEdit>,
    /// None when the layer did not apply. A default allow is not a check.
    pub deterministic_pass: Option<bool>,
    pub evaluator_policy_pass: Option<bool>,
    pub facts: Facts<RecordedJudgment>,
}

// The run cursor binds all observations in order. The attempt cursor binds just
// its last observation so a rule-only retry never has to walk earlier jobs.
#[derive(Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Head {
    count: u64,
    hash: String,
}

impl Head {
    fn next(&self) -> Result<u64> {
        self.count.checked_add(1).context("gate history overflow")
    }

    fn append(&self, row: &GateRecord) -> Result<Self> {
        ensure!(row.occurrence == self.next()?, "ambiguous gate order");
        Ok(Self {
            count: row.occurrence,
            hash: digest(&(&self.hash, row))?,
        })
    }
}

fn node(kind: &str, key: &str, name: &str, value: &impl Serialize) -> Result<Node> {
    let mut n = Node::new(
        synthetic_symbol(kind, key),
        NodeKind::Other(kind.into()),
        name.to_owned(),
        Language::new(SYMBOL_SCHEME),
        Location::new(format!("{kind}/{key}"), Span::ZERO),
    );
    n.metadata = serde_json::to_value(value)?
        .as_object()
        .context("missing gate fields")?
        .clone();
    Ok(n)
}

fn head(store: &dyn GraphRead, kind: &str, key: &str) -> Result<Head> {
    let symbol = synthetic_symbol(kind, key);
    let Some(n) = store.get_node(&symbol)? else {
        return Ok(Head::default());
    };
    ensure!(
        n.kind == NodeKind::Other(kind.into()) && n.symbol == symbol && n.name == key,
        "wrong gate cursor"
    );
    let h: Head = serde_json::from_value(serde_json::Value::Object(n.metadata))?;
    ensure!(
        h.count > 0 && h.hash.len() == 64 && h.hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid gate cursor"
    );
    Ok(h)
}

fn row_key(series: &str, index: u64) -> String {
    format!("{series}:{index}")
}

fn decode(n: Node, run_id: &str) -> Result<(String, GateRecord)> {
    let row: GateRecord = serde_json::from_value(serde_json::Value::Object(n.metadata))?;
    let series = digest(&(run_id, &row.unit_id, row.revision, row.ord, row.attempt))?;
    ensure!(
        n.kind == NodeKind::Other(ROW.into())
            && n.symbol == synthetic_symbol(ROW, &row_key(&series, row.evaluation))
            && n.name == digest(&run_id)?
            && row.run_id == run_id
            && row.facts.attempt == row.attempt
            && row.output_attempt.is_some() == row.output_digest.is_some()
            && matches!(row.status, UnitStatus::Done | UnitStatus::Rejected),
        "inconsistent gate record"
    );
    Ok((series, row))
}

fn series(run_id: &str, u: &WorkUnit, attempt: u32) -> Result<String> {
    ensure!(u.session_id == run_id, "gate belongs to another job");
    digest(&(run_id, &u.id, u.plan_rev, u.ord, attempt))
}

/// Exact source attempt only. A missing or stale cursor cannot hide a later
/// decision on that attempt. Never search backwards for an acceptable answer.
pub(crate) fn latest(
    store: &dyn GraphRead,
    run_id: &str,
    u: &WorkUnit,
    attempt: u32,
) -> Result<Option<GateRecord>> {
    let series = series(run_id, u, attempt)?;
    let h = head(store, ATTEMPT, &series)?;
    ensure!(
        store
            .get_node(&synthetic_symbol(ROW, &row_key(&series, h.next()?)))?
            .is_none(),
        "unindexed gate record"
    );
    if h.count == 0 {
        return Ok(None);
    }
    let n = store
        .get_node(&synthetic_symbol(ROW, &row_key(&series, h.count)))?
        .context("missing gate record")?;
    let (found, row) = decode(n, run_id)?;
    ensure!(
        found == series
            && row.evaluation == h.count
            && digest(&row)? == h.hash
            && row.occurrence > 0
            && row.occurrence <= head(store, RUN, &digest(&run_id)?)?.count,
        "gate record does not match attempt"
    );
    Ok(Some(row))
}

fn rows(store: &dyn GraphRead, scope: &str) -> Result<Vec<Node>> {
    Ok(store.find_symbols(&SymbolQuery {
        exact_name: Some(scope.into()),
        kinds: vec![NodeKind::Other(ROW.into())],
        ..Default::default()
    })?)
}

pub(crate) fn read(store: &dyn GraphRead, run_id: &str) -> Result<Vec<GateRecord>> {
    let scope = digest(&run_id)?;
    let mut entries = rows(store, &scope)?
        .into_iter()
        .map(|n| decode(n, run_id))
        .collect::<Result<Vec<_>>>()?;
    entries.sort_unstable_by_key(|(_, row)| row.occurrence);
    let mut run = Head::default();
    let mut attempts = std::collections::BTreeMap::<String, Head>::new();
    let mut result = Vec::with_capacity(entries.len());
    for (series, row) in entries {
        run = run.append(&row)?;
        let index = attempts.entry(series).or_default();
        ensure!(row.evaluation == index.next()?, "ambiguous gate evaluation");
        *index = Head {
            count: row.evaluation,
            hash: digest(&row)?,
        };
        result.push(row);
    }
    ensure!(run == head(store, RUN, &scope)?, "incomplete gate history");
    for (series, index) in attempts {
        ensure!(
            index == head(store, ATTEMPT, &series)?,
            "inconsistent gate attempt"
        );
    }
    Ok(result)
}

pub(crate) fn commit(
    store: &mut dyn GraphStore,
    u: &WorkUnit,
    session: Option<&domain::AgentSession>,
    report: Option<&crate::repo_checks::RepoChecksReport>,
    deterministic_pass: Option<bool>,
    evaluator_policy_pass: Option<bool>,
) -> Result<()> {
    let run_id = &u.session_id;
    let receipt = u.assurance.as_ref().context("missing gate receipt")?;
    ensure!(
        Some(receipt.attempt) == u.last_attempt
            && matches!(u.status, UnitStatus::Done | UnitStatus::Rejected)
            && session.is_none_or(|s| &s.id == run_id),
        "gate receipt disagrees with unit"
    );
    let scope = digest(run_id)?;
    let run = head(store, RUN, &scope)?;
    if run.count == 0 {
        ensure!(
            rows(store, &scope)?.is_empty(),
            "missing gate history cursor"
        );
    }
    let series = series(run_id, u, receipt.attempt)?;
    let previous = latest(store, run_id, u, receipt.attempt)?;
    let (output_digest, output_attempt) = super::output(store, u);
    let judgments = receipt
        .reviews
        .iter()
        .cloned()
        .map(|decision| RecordedJudgment { decision })
        .collect();
    let row = GateRecord {
        operator_judge: None,
        rule_decision_digest: super::decisions::binding(u)?,
        run_id: run_id.clone(),
        unit_id: u.id.clone(),
        revision: u.plan_rev,
        ord: u.ord,
        attempt: receipt.attempt,
        occurrence: previous.as_ref().map_or(0, |p| p.occurrence),
        evaluation: previous.as_ref().map_or(0, |p| p.evaluation),
        status: u.status,
        gate: u.gate,
        role: u.role,
        intent_digest: session.map(super::intent).transpose()?,
        definition_digest: super::definition_digest(u)?,
        review_minimum: session.map(|s| s.assurance.review_minimum),
        output_digest,
        output_attempt,
        assigned_seat: u.assigned_cli.clone(),
        output_by: super::output_by(store, u),
        excluded_contributors: u.work_authors(),
        authors: super::authors(store, u),
        gatherers: u.gathered_by.clone(),
        review_edits: super::edits::public(u),
        deterministic_pass,
        evaluator_policy_pass,
        facts: super::receipt_facts(report, receipt, judgments)?,
    };
    // Only a repeat of the most recent observation for THIS key is idempotent.
    // A -> B -> A on the same attempt is three distinct decisions.
    if let Some(last) = previous {
        if digest(&row)? == digest(&last)? {
            return domain::put_node(store, u.to_node());
        }
    }
    let mut nodes = append(&run, &scope, &series, row)?;
    nodes.push(u.to_node());
    domain::put_nodes(store, &nodes)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OperatorDecision {
    pub by: String,
    pub at: i64,
    pub source_occurrence: u64,
}

/// Called only from the existing explicit approval path while the original
/// denial and output are still intact. Commit these rows with the changed
/// unit. Never infer a pass from a role, a human note, or an old seat.
pub(crate) fn operator_review(
    store: &dyn GraphRead,
    session: &domain::AgentSession,
    units: &[WorkUnit],
    unit: &WorkUnit,
    receipt: &mut crate::assurance::AssuranceReceipt,
    by: &str,
    at: i64,
) -> Result<Vec<Node>> {
    if by.trim().is_empty() {
        return Ok(vec![]);
    }
    let Some((mut row, evaluator)) = judge_candidate(store, session, units, unit, receipt, None)?
    else {
        return Ok(vec![]);
    };
    // The answer records the person's acceptance. Only a previously
    // verified, independent evaluator PASS can also become current.
    if let Some(index) = evaluator
        .filter(|&i| receipt.reviews[i].method == crate::assurance::ReviewMethod::OtherAgent)
    {
        receipt.reviews[index].accepted = true;
        row.facts.judgments[index].decision.accepted = true;
    }
    row.operator_judge = Some(OperatorDecision {
        by: by.to_owned(),
        at,
        source_occurrence: row.occurrence,
    });
    row.status = UnitStatus::Done;
    let scope = digest(&session.id)?;
    let run = head(store, RUN, &scope)?;
    append(
        &run,
        &scope,
        &series(&session.id, unit, receipt.attempt)?,
        row,
    )
}

/// The same saved result backs the question and the explicit answer.
/// A builder need not be an evaluator. The optional index identifies
/// an existing evaluator PASS, never a decision made by the operator.
pub(crate) fn judge_candidate(
    store: &dyn GraphRead,
    session: &domain::AgentSession,
    units: &[WorkUnit],
    unit: &WorkUnit,
    receipt: &crate::assurance::AssuranceReceipt,
    at_tree: Option<&str>,
) -> Result<Option<(GateRecord, Option<usize>)>> {
    use crate::assurance::{ReviewOutcome, JUDGE, SKIP_ERROR, SKIP_NO_DISTINCT_SEAT};
    use crate::standin::Role;
    if unit.status != UnitStatus::Rejected
        || unit.member_step.is_some()
        || unit.last_attempt != Some(receipt.attempt)
        || unit
            .denial
            .as_ref()
            .is_none_or(|d| d.source != domain::DENIAL_SOURCE_JUDGE_UNAVAILABLE)
        || !matches!(unit.denials_behind.as_deref(), Some([only]) if
            crate::pipeline::judge_absent_behind_floor(only)
            && unit.denial.as_ref().is_some_and(|d| *only == domain::UnitDenial { phase: None, ..d.clone() }))
    {
        return Ok(None);
    }
    let Some(row) = crate::assurance::validation::event_for(store, session, unit)? else {
        return Ok(None);
    };
    if row.operator_judge.is_some()
        || row.deterministic_pass == Some(false)
        || row.evaluator_policy_pass == Some(false)
        || row.output_digest.is_none()
        || row.assigned_seat != unit.assigned_cli
        || row.facts.tree != receipt.tree
        || row.facts.model != receipt.observed_model
        || row.facts.executing_seat != receipt.executing_seat
        || row.rule_decision_digest != super::decisions::binding(unit)?
        || row.facts.judgments.len() != receipt.reviews.len()
        || row
            .facts
            .judgments
            .iter()
            .zip(&receipt.reviews)
            .any(|(j, r)| {
                j.decision != *r
                    || r.ord != unit.ord
                    || r.accepted
                    || if r.role == Role::Judge {
                        r.attempt != receipt.attempt || r.outcome != ReviewOutcome::Unavailable
                    } else {
                        r.outcome != ReviewOutcome::Pass
                    }
            })
    {
        return Ok(None);
    }
    let mut evaluators = receipt
        .reviews
        .iter()
        .enumerate()
        .filter(|(_, r)| r.role == Role::Evaluator);
    if unit.role == PhaseRole::Evaluator {
        let Some((index, check)) = evaluators.next() else {
            return Ok(None);
        };
        if evaluators.next().is_some()
            || !crate::assurance::review::held_review(
                store,
                &session.assurance,
                units,
                unit,
                check,
                at_tree,
            )
        {
            return Ok(None);
        }
        return Ok(Some((row, Some(index))));
    }
    // For an ordinary build, bind the successful worker attempt as well
    // as the gate's saved output. Never turn a skip alone into authority.
    let judges = receipt
        .reviews
        .iter()
        .filter(|c| c.role == Role::Judge)
        .count();
    let skipped = row.facts.skipped.iter().any(|(name, reason)| {
        name == JUDGE && matches!(reason.as_str(), SKIP_ERROR | SKIP_NO_DISTINCT_SEAT)
    });
    if evaluators.next().is_some()
        || judges > 1
        || (judges == 0 && !skipped)
        || row.output_by.is_none()
        || row.output_by != super::output_by(store, unit)
        || (at_tree.is_some() && at_tree != row.facts.tree.as_deref())
        || (unit.repo_checks_floor
            && row.facts.repository.as_ref().is_none_or(|r| {
                r.missing_boundary
                    || !r.report_passed
                    || r.checks.is_empty()
                    || r.checks.iter().any(|c| !c.passed)
            }))
    {
        return Ok(None);
    }
    Ok(Some((row, None)))
}

fn append(run: &Head, scope: &str, series: &str, mut row: GateRecord) -> Result<Vec<Node>> {
    row.occurrence = run.next()?;
    row.evaluation = row
        .evaluation
        .checked_add(1)
        .context("gate evaluation overflow")?;
    let index = Head {
        count: row.evaluation,
        hash: digest(&row)?,
    };
    Ok(vec![
        node(ROW, &row_key(series, row.evaluation), scope, &row)?,
        node(ATTEMPT, series, series, &index)?,
        node(RUN, scope, scope, &run.append(&row)?)?,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::sessions_detail_fold_tests::session;
    use crate::assurance::AssuranceReceipt;
    use crate::domain::put_node;
    use wicked_apps_core::open_store;

    fn step(attempt: u32) -> WorkUnit {
        let mut u = WorkUnit::pending("job:check", "job", 2, "private instructions");
        u.plan_rev = Some(1);
        u.role = PhaseRole::Evaluator;
        u.status = UnitStatus::Rejected;
        u.assigned_cli = Some("claude".into());
        u.last_attempt = Some(attempt);
        u.authored_by.push("builder".into());
        u.gathered_by.push("research".into());
        let mut receipt = AssuranceReceipt::for_run(&session("job").assurance, attempt);
        receipt.executing_seat = u.assigned_cli.clone();
        receipt.tree = Some("tree-at-gate".into());
        receipt.observed_model = Some("claude-opus-4-5".into());
        receipt.ran("review");
        receipt.skip("rule_check", "error", Some("/private/path".into()));
        receipt.reviews.push(
            serde_json::from_value(serde_json::json!({
                "ord":2, "attempt":attempt,"role":"evaluator","method":"other_agent",
                "seat":"claude","outcome":"pass","subject":"reviewed-materials","accepted":false
            }))
            .unwrap(),
        );
        u.assurance = Some(receipt);
        u
    }

    fn save(store: &mut dyn GraphStore, u: &WorkUnit) -> Result<()> {
        commit(store, u, Some(&session("job")), None, None, None)
    }

    #[test]
    fn rejected_answer_survives_restart_and_rewind_without_current_credit() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("gate-history-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir)?;
        let path = dir.join("run.db");
        let mut u = step(0);
        let mut store = open_store(Some(path.to_str().unwrap()))?;
        put_node(&mut store, session("job").to_node())?;
        put_node(&mut store, u.to_node())?;
        // Opening an existing job does not reconstruct decisions from the live unit.
        assert!(super::super::read(&store, "job")?
            .unwrap()
            .gate_history
            .is_empty());
        let answer = "private rejected answer";
        let result = node(
            crate::execute::WORK_OUTPUT,
            &u.id,
            &u.id,
            &serde_json::json!({
                "unit_id":u.id, "session_id":"job", "attempt":0,
                "assigned_cli":"claude", "resolution":"rejected","output":answer
            }),
        )?;
        put_node(&mut store, result)?;
        crate::execute::record_attempt_output(&mut store, &u, 0, "ok", answer)?;
        save(&mut store, &u)?;
        save(&mut store, &u)?;
        u.assurance = None;
        u.status = UnitStatus::Pending;
        u.last_attempt = None;
        put_node(&mut store, u.to_node())?;
        drop(store);
        let mut store = open_store(Some(path.to_str().unwrap()))?;
        let bom = super::super::read(&store, "job")?.unwrap();
        assert_eq!(bom.steps[0].status, UnitStatus::Pending);
        assert!(bom.steps[0].facts.is_none());
        assert_eq!(bom.gate_history.len(), 1);
        let original = latest(&store, "job", &u, 0)?.unwrap();
        assert_eq!(original.status, UnitStatus::Rejected);
        assert_eq!(original.facts.executing_seat.as_deref(), Some("claude"));
        assert_eq!(original.assigned_seat.as_deref(), Some("claude"));
        assert_eq!(original.output_by.as_deref(), Some("claude"));
        assert!(original.authors.is_empty());
        assert!(original
            .excluded_contributors
            .iter()
            .any(|s| s == "builder"));
        assert_eq!(original.output_attempt, Some(0));
        use sha2::{Digest, Sha256};
        assert_eq!(
            original.output_digest,
            Some(format!("{:x}", Sha256::digest(answer.as_bytes())))
        );
        assert_eq!(original.facts.tree.as_deref(), Some("tree-at-gate"));
        assert_eq!(original.facts.model.as_deref(), Some("claude-opus-4-5"));
        assert_eq!(original.gatherers, vec!["research"]);
        let review = &original.facts.judgments[0].decision;
        assert_eq!(review.subject.as_deref(), Some("reviewed-materials"));
        assert!(!review.accepted);
        let wire = serde_json::to_string(&bom.gate_history)?;
        assert!(!wire.contains("private") && !wire.contains("currentForSavedMaterials"));
        // A retry must never inherit the rejected answer under its new attempt.
        save(&mut store, &step(1))?;
        let retry = latest(&store, "job", &u, 1)?.unwrap();
        assert_eq!(retry.occurrence, 2);
        assert!(retry.output_digest.is_none() && retry.output_attempt.is_none());
        assert_eq!(
            digest(&original)?,
            digest(&latest(&store, "job", &u, 0)?.unwrap())?
        );
        drop(store);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn repeated_decisions_are_ordered_and_attempt_identity_is_exact() -> Result<()> {
        let mut store = open_store(Some(":memory:"))?;
        let mut u = step(4);
        save(&mut store, &u)?;
        u.status = UnitStatus::Done;
        u.assurance.as_mut().unwrap().reviews[0].accepted = true;
        u.assurance.as_mut().unwrap().executing_seat = None;
        commit(
            &mut store,
            &u,
            Some(&session("job")),
            None,
            Some(true),
            None,
        )?;
        save(&mut store, &step(4))?;
        let history = read(&store, "job")?;
        assert_eq!(
            history
                .iter()
                .map(|r| (r.occurrence, r.evaluation))
                .collect::<Vec<_>>(),
            [(1, 1), (2, 2), (3, 3)]
        );
        assert!(history[1].facts.executing_seat.is_none());
        assert!(history[1].facts.judgments[0].decision.accepted);
        assert_eq!(
            latest(&store, "job", &u, 4)?.unwrap().status,
            UnitStatus::Rejected
        );
        assert!(latest(&store, "different", &u, 4).is_err());
        assert!(read(&store, "different")?.is_empty());
        u.plan_rev = Some(2);
        assert!(latest(&store, "job", &u, 4)?.is_none());
        u.plan_rev = Some(1);
        u.ord += 1;
        assert!(latest(&store, "job", &u, 4)?.is_none());
        u.ord -= 1;
        u.id.push_str(":other");
        assert!(latest(&store, "job", &u, 4)?.is_none());
        Ok(())
    }

    #[test]
    fn ambiguous_history_is_an_error_and_cannot_be_overwritten() -> Result<()> {
        let mut store = open_store(Some(":memory:"))?;
        let mut u = step(0);
        save(&mut store, &u)?;
        let key = series("job", &u, 0)?;
        let stale_head = store.get_node(&synthetic_symbol(ATTEMPT, &key))?.unwrap();
        u.status = UnitStatus::Done;
        save(&mut store, &u)?;
        let current = store.get_node(&stale_head.symbol)?.unwrap();
        put_node(&mut store, stale_head)?;
        assert!(latest(&store, "job", &u, 0).is_err());
        assert!(read(&store, "job").is_err());
        assert!(save(&mut store, &u).is_err());
        put_node(&mut store, current)?;
        let mut row = store
            .get_node(&synthetic_symbol(ROW, &row_key(&key, 2)))?
            .unwrap();
        row.metadata
            .insert("occurrence".into(), serde_json::json!(1));
        put_node(&mut store, row)?;
        assert!(latest(&store, "job", &u, 0).is_err());
        assert!(read(&store, "job").is_err());
        assert!(save(&mut store, &u).is_err());
        Ok(())
    }
}
