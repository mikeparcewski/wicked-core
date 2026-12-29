//! (59 part B) The steering rules of a DOCUMENT run, checked by the reviewer that already reads it.
//!
//! A document run has no worktree, so the change-based rule check has nothing to read. Here the
//! subject is the files the LAUNCH declared as deliverables, inside the launch's own write roots:
//! never a path an agent named. At the dispatch of the last review step the engine records what it
//! asks ([`question`]) and shows the form to that reviewer only ([`DocumentReview::brief`]). When the
//! step ends, [`check`] reads the reviewer's whole output beside the files and rules as they are then.
//!
//! The result is an ordinary [`RuleCheckReport`]: the gate, the receipt, `retry_rules` and
//! `skip_rules` treat it as any other. It adds no agent call. It is the reviewer's report, never a
//! judge's: no row names a judge, and nothing here meets a required judge or a separate review.

use crate::domain::{AgentSession, WorkUnit};
use crate::rule_check::{
    self, delivery_only,
    reviewer_rules::{read, subject_of, Asked, Now, RuleResult},
    rule_key, Change, RuleCheckReport, RuleHow, RulePosition, RuleStatus, RuleVerdict, BY_REVIEWER,
};
use crate::steering_packs::{pack_overlay, PackKind};
use crate::workflow::{PhaseRole, StepInput};
use serde::{Deserialize, Serialize};
use wicked_governance::{ConformanceRule, MatchRule, MatchStatus};

/// The presets that make a document and have a reviewer. The name only limits where this applies:
/// the trust is in the launch's declared files and roots.
const PRESETS: [&str; 4] = [
    "interactive-draft",
    "interactive-draft-sourced",
    "interactive-chat",
    "interactive-edit",
];

/// One declared file as the reviewer was given it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentFile {
    /// The path the launch declared.
    pub path: String,
    /// SHA-256 (64 hex) of its raw bytes. What lands must hash to this.
    pub sha256: String,
}

/// What one review attempt was asked about the document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentReview {
    pub run_id: String,
    pub ord: u32,
    pub attempt: u32,
    pub seat: String,
    /// Every declared file, in the launch's order. Empty: they could not be read, so nothing counts.
    pub files: Vec<DocumentFile>,
    pub(crate) asked: Asked,
}

/// The declared files of a document run with their bytes. `None`: not a document run. `Err`: it is
/// one, and a file cannot be read.
type Parts = Vec<(String, Vec<u8>)>;
fn declared(session: &AgentSession) -> Option<Result<Parts, String>> {
    let plan = session.team_plan.as_ref()?;
    let ours = plan.preset.as_deref().is_some_and(|p| PRESETS.contains(&p));
    if !ours
        || session.workdir.is_some()
        || session.repo_ref.is_some()
        || plan.deliverables.is_empty()
        || session.extra_write_roots.is_empty()
    {
        return None;
    }
    // One entry at a time: a list resolves to its last page only, and an edit declares several.
    let read_one = |d: &String| {
        if !std::path::Path::new(d.trim()).is_absolute() {
            return Err(format!("{d} is not an absolute path"));
        }
        let file = crate::draft_render::resolve_draft(
            std::slice::from_ref(d),
            std::path::Path::new(""),
            &session.extra_write_roots,
        )?;
        Ok((d.clone(), crate::draft_render::read_draft(&file)?))
    };
    Some(plan.deliverables.iter().map(read_one).collect())
}

/// A registered report has no preset. Its fixed filename is bound by the launch's
/// verification step, and the read is anchored beneath the approved output root.
fn declared_for(session: &AgentSession, units: &[WorkUnit]) -> Option<Result<Parts, String>> {
    let Some((check, body)) = units.split_last() else {
        return declared(session);
    };
    if session.team_plan.is_some() || !crate::plan::is_report_check(check) {
        return declared(session);
    }
    let file = match crate::plan::report_file(body, &session.extra_write_roots) {
        Ok(Some(file)) => file,
        Ok(None) => return None,
        Err(e) => return Some(Err(e.to_string())),
    };
    let path = std::path::Path::new(file);
    let draft = crate::draft_render::Draft {
        declared: file.to_owned(),
        root: path.parent()?.to_owned(),
        real: path.to_owned(),
    };
    Some(crate::draft_render::read_draft(&draft).and_then(|bytes| {
        if bytes.is_empty() {
            return Err("the declared report is empty".into());
        }
        Ok(vec![(file.to_owned(), bytes)])
    }))
}

fn subject(parts: &Parts) -> String {
    let named: Vec<(&str, &[u8])> = parts
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_slice()))
        .collect();
    subject_of(&named)
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The rules in force for this document: those to put to the reviewer, and the rows a fact settles.
struct Due {
    ask: Vec<ConformanceRule>,
    settled: Vec<RuleVerdict>,
}

/// Whether a step of this job writes code: an agent step whose phase says it executes code.
fn writes_code(units: &[WorkUnit]) -> bool {
    units
        .iter()
        .any(|u| u.tool_cmd.is_none() && u.executes_code)
}

fn due(db: &str, session: &AgentSession, units: &[WorkUnit], parts: &Parts) -> anyhow::Result<Due> {
    let code = writes_code(units);
    let fit = crate::steering_packs::RunFit {
        preset: Some(session.team_plan.as_ref().and_then(|t| t.preset.clone())),
        // A job that writes no code builds no server. One that does is not known to build none.
        builds_mcp_server: (!code).then_some(false),
    };
    let rules: Vec<ConformanceRule> =
        rule_check::rules_in_force(db, session.project_id.as_deref())?
            .into_iter()
            .filter(|r| crate::steering_packs::out_of_scope(r, &fit).is_none())
            .collect();
    let text: Vec<String> = parts
        .iter()
        .map(|(_, b)| String::from_utf8_lossy(b).into_owned())
        .collect();
    let change = Change {
        diff: text.join("\n"),
        paths: parts
            .iter()
            .map(|(p, _)| (base_name(p).to_string(), true))
            .collect(),
        ..Default::default()
    };
    // No step facts: a document's steps are named "critique" or "check", so a person's rule for
    // "review" would drop out by its name alone. Unknown keeps it, and the reviewer answers.
    let facts = rule_check::job_facts(&[], session.project_id.as_deref(), None, &change);
    let matched: Vec<MatchRule> = rules.iter().map(MatchRule::from).collect();
    let mut out = Due {
        ask: Vec::new(),
        settled: Vec::new(),
    };
    for m in wicked_governance::match_rules(&matched, &facts) {
        let Some(rule) = rules.iter().find(|r| r.id == m.rule_id) else {
            continue;
        };
        // What a built-in rule is about, by its own kind. An edited one has no overlay: it is asked.
        let kind = pack_overlay(rule).map(|o| o.kind);
        let process = matches!(kind, Some(PackKind::Process(_)));
        let about_code = matches!(kind, Some(PackKind::Work | PackKind::WorkWithRecord));
        let (status, how, reason) = if m.status == MatchStatus::NotApplicable {
            let facts: Vec<&str> = m.facts.iter().map(|f| f.detail.as_str()).collect();
            (RuleStatus::NotApplicable, RuleHow::Fact, facts.join("; "))
        } else if delivery_only(rule) {
            (
                RuleStatus::NotApplicable,
                RuleHow::Fact,
                "it is checked on a pull request, and a document has none".to_string(),
            )
        } else if about_code && !code {
            (
                RuleStatus::NotApplicable,
                RuleHow::Fact,
                "a built-in rule about code, and no step of this job writes code".to_string(),
            )
        } else if process {
            // About how the reviewer or the engine works: not put to the reviewer itself.
            (
                RuleStatus::Unchecked,
                RuleHow::None,
                "a rule on how the review is run: not judged on a document".to_string(),
            )
        } else {
            out.ask.push(rule.clone());
            continue;
        };
        out.settled.push(RuleVerdict {
            rule_id: rule.id.clone(),
            status,
            how,
            reason,
            rule_key: rule_key(rule),
            blocking: process.then_some(false),
            ..Default::default()
        });
    }
    Ok(out)
}

/// Whether `unit` is the document's last review by an agent, after its last writer finished.
fn reviews_the_document(units: &[WorkUnit], unit: &WorkUnit) -> bool {
    let agent = |u: &WorkUnit| u.tool_cmd.is_none() && u.member_step.is_none();
    unit.role == PhaseRole::Evaluator
        && agent(unit)
        && !crate::deliver_lift::is_deliver_unit(unit)
        && units
            .iter()
            .filter(|u| u.role == PhaseRole::Evaluator && agent(u))
            .all(|u| u.ord <= unit.ord)
        && units.iter().any(|u| u.role == PhaseRole::Creator)
        && units
            .iter()
            .filter(|u| u.role == PhaseRole::Creator)
            .all(|u| u.ord < unit.ord && u.status == crate::domain::UnitStatus::Done)
}

/// Keep the file manifest even when no steering rule needs a question.
/// A check-only retry keeps the question its original reviewer answered.
pub(crate) fn question(
    db: Option<&str>,
    session: &AgentSession,
    units: &[WorkUnit],
    unit: &WorkUnit,
) -> Option<DocumentReview> {
    if unit.requested_rejudge.is_some() {
        return unit.document_review.clone();
    }
    // The report file is evidence even on an embedded run with no rule store.
    if db.is_none() && !crate::plan::is_report_check(unit) {
        return None;
    }
    let seat = unit.assigned_cli.clone().filter(|s| !s.trim().is_empty())?;
    if !reviews_the_document(units, unit) {
        return None;
    }
    // Unreadable files or rules are asked as nothing: `check` then finds nothing that counts and
    // holds, rather than letting the document pass unasked.
    let parts = declared_for(session, units)?.unwrap_or_default();
    let ask = db
        .and_then(|db| due(db, session, units, &parts).ok())
        .map(|d| d.ask)
        .unwrap_or_default();
    let subject = if parts.is_empty() {
        String::new()
    } else {
        subject(&parts)
    };
    Some(DocumentReview {
        run_id: session.id.clone(),
        ord: unit.ord,
        attempt: session.attempt,
        seat,
        files: parts
            .iter()
            .map(|(path, bytes)| DocumentFile {
                path: path.clone(),
                sha256: crate::draft_render::sha256_hex(bytes),
            })
            .collect(),
        asked: Asked::new(&ask.iter().collect::<Vec<_>>(), subject),
    })
}

impl DocumentReview {
    /// A rule skip can settle an unanswered rule, never a change of subject.
    fn matches(&self, unit: &WorkUnit, attempt: u32, parts: &Parts, now: &str) -> bool {
        let source = unit
            .requested_rejudge
            .as_ref()
            .map_or(attempt, |r| r.attempt);
        self.run_id == unit.session_id
            && self.ord == unit.ord
            && self.attempt == source
            && !self.seat.trim().is_empty()
            && unit.assigned_cli.as_deref() == Some(self.seat.as_str())
            && !parts.is_empty()
            && self.asked.subject == now
            && self.files.len() == parts.len()
            && self.files.iter().zip(parts).all(|(file, (path, bytes))| {
                file.path == *path && file.sha256 == crate::draft_render::sha256_hex(bytes)
            })
    }

    /// The block for this reviewer's own prompt; `None` when there is nothing to answer.
    pub(crate) fn brief(&self) -> Option<String> {
        if let [file] = self.files.as_slice() {
            if base_name(&file.path) == "report.json" && self.asked.rules.is_empty() {
                return Some(format!(
                    "The declared report to review, read only: {:?}",
                    file.path
                ));
            }
        }
        if self.asked.rules.is_empty() || self.files.is_empty() {
            return None;
        }
        let files: Vec<String> = self.files.iter().map(|f| format!("- {}", f.path)).collect();
        Some(format!(
            "The work these rules are checked on, and nothing else:\n{}\n{}",
            files.join("\n"),
            self.asked.brief()
        ))
    }
}

/// A person can leave a gate open while a file changes. Check the launch's
/// own files at strict completion. Historical BOM reads never open these paths.
pub(crate) fn current(session: &AgentSession, units: &[WorkUnit]) -> bool {
    verified(session, units).is_ok()
}

/// Resolve only the document declared by this job. Keep absence distinct
/// from a missing, stale, or unreadable review.
pub(crate) fn verified<'a>(
    session: &AgentSession,
    units: &'a [WorkUnit],
) -> Result<Option<&'a DocumentReview>, &'static str> {
    let Some(files) = declared_for(session, units) else {
        return if units.iter().all(|u| u.document_review.is_none()) {
            Ok(None)
        } else {
            Err("document_declaration_missing")
        };
    };
    let parts = files.map_err(|_| "document_unreadable")?;
    let unit = units
        .iter()
        .rev()
        .find(|u| reviews_the_document(units, u))
        .ok_or("document_review_missing")?;
    let (Some(review), Some(attempt)) = (&unit.document_review, unit.last_attempt) else {
        return Err("document_review_missing");
    };
    if unit.status != crate::domain::UnitStatus::Done
        || review.run_id != session.id
        || !review.matches(unit, attempt, &parts, &subject(&parts))
    {
        return Err("document_review_stale");
    }
    Ok(Some(review))
}

/// The rule check of a document's review, from the reviewer's `output`. `authors`: the seats that
/// wrote the work.
pub(crate) fn check(
    input: &StepInput,
    review: &DocumentReview,
    authors: &[String],
    output: &str,
) -> RuleCheckReport {
    let held = |why: String| RuleCheckReport {
        note: Some(why),
        ..Default::default()
    };
    let Some(gov) = input.governance.as_ref() else {
        return held("the steering rules could not be read: this run has no rule store".into());
    };
    let store = match wicked_apps_core::open_store_ro(Some(&gov.db_path)) {
        Ok(s) => s,
        Err(e) => return held(format!("the run's record could not be read: {e:#}")),
    };
    let (session, units) = match (
        crate::domain::get_session(&store, &input.run_id),
        crate::domain::review_units(&store, &input.run_id),
    ) {
        (Ok(Some(s)), Ok(u)) => (s, u),
        _ => return held("the run's record could not be read".into()),
    };
    let parts = declared_for(&session, &units)
        .and_then(Result::ok)
        .unwrap_or_default();
    let due = match due(&gov.db_path, &session, &units, &parts) {
        Ok(d) => d,
        Err(e) => {
            return held(format!(
                "the steering rules could not be read from the store: {e:#}"
            ))
        }
    };

    let now_subject = subject(&parts);
    if review.run_id != input.run_id
        || session.id != input.run_id
        || !review.matches(&input.unit, input.attempt, &parts, &now_subject)
    {
        // No evidence key exists for a skip. With no applicable rules the
        // report's note alone holds the gate and offers a fresh review.
        let why = "the document changed after the review started or its files and reviewer \
                   cannot be verified. Check the document again";
        let mut out = held(why.into());
        for rule in &due.ask {
            out.rows.push(RuleVerdict {
                rule_id: rule.id.clone(),
                rule_key: rule_key(rule),
                status: RuleStatus::Unchecked,
                how: RuleHow::None,
                reason: why.into(),
                ..Default::default()
            });
        }
        return out;
    }
    let stand_in = wicked_apps_core::spawn::seat_id::is_stand_in(&review.seat);
    let barred = if !stand_in
        && authors
            .iter()
            .any(|a| a == &review.seat || a == crate::team::runner::seat_key(&review.seat))
    {
        Some("the reviewer also wrote the document")
    } else {
        None
    };

    let mut others: Vec<String> = parts
        .iter()
        .map(|(_, b)| String::from_utf8_lossy(b).into_owned())
        .collect();
    others.push(session.problem.clone());
    others.extend(session.intent_amendments.iter().map(|a| a.text.clone()));
    others.extend(
        units
            .iter()
            .filter(|u| u.ord < input.unit.ord)
            .filter_map(|u| crate::domain::get_work_output(&store, &u.id)),
    );
    let names: Vec<&str> = parts
        .iter()
        .flat_map(|(p, _)| [p.as_str(), base_name(p)])
        .collect();
    let report = read(
        &review.asked,
        if barred.is_some() { "" } else { output },
        &Now {
            rules: &due.ask.iter().collect::<Vec<_>>(),
            subject: Some(&now_subject),
            files: &names,
            others_words: &others.iter().map(String::as_str).collect::<Vec<_>>(),
        },
    )
    .with_skips(&input.unit.rule_skips);

    let mut out = RuleCheckReport {
        rows: report
            .rows
            .iter()
            .map(|r| row(r, review, barred, &input.unit))
            .chain(due.settled)
            .collect(),
        ..Default::default()
    };
    out.mark_waivable(&due.ask);
    out
}

/// One result as the row the gate, the receipt and the pages already read.
fn row(
    r: &RuleResult,
    review: &DocumentReview,
    barred: Option<&str>,
    unit: &WorkUnit,
) -> RuleVerdict {
    let seat = &review.seat;
    let (how, reason) = match (r.status, r.gap) {
        (RuleStatus::Skipped, _) => {
            let skip = unit.rule_skips.iter().rev().find(|s| {
                s.rule_id == r.rule_id
                    && s.rule_key == r.rule_key
                    && s.evidence_key == r.evidence_key
            });
            (
                RuleHow::Operator,
                skip.map_or_else(
                    || "skipped by the person".to_string(),
                    |s| format!("skipped by {}: {}", s.by, s.reason),
                ),
            )
        }
        (_, Some(gap)) => {
            let why = barred.unwrap_or_else(|| gap.why());
            let broken = if r.said_broken {
                ". A line of the report calls it broken: a person decides"
            } else {
                ""
            };
            (RuleHow::None, format!("{why}{broken}"))
        }
        (_, None) => (
            RuleHow::Judge,
            format!("the document's reviewer ({seat}) reported it"),
        ),
    };
    RuleVerdict {
        rule_id: r.rule_id.clone(),
        status: r.status,
        how,
        origin: (how == RuleHow::Operator).then_some(crate::rule_check::RuleOrigin::Operator),
        reason,
        cite: r.said.clone(),
        rule_key: r.rule_key.clone(),
        evidence_key: Some(r.evidence_key.clone()),
        evidence_complete: r.gap.is_none().then_some(true),
        reviewer: r.said.as_ref().map(|said| RulePosition {
            by: BY_REVIEWER.to_string(),
            seat: seat.clone(),
            status: r.status,
            cite: said.clone(),
            ids: Vec::new(),
        }),
        ..Default::default()
    }
}

/// The ids put to the reviewer of this run's document, for the engine tests.
#[cfg(all(test, unix))]
pub(crate) fn asked_ids(db: &str, session: &AgentSession, units: &[WorkUnit]) -> Vec<String> {
    let parts = declared(session).expect("a document").expect("readable");
    let due = due(db, session, units, &parts).expect("rules");
    due.ask.into_iter().map(|r| r.id).collect()
}

#[cfg(test)]
#[path = "document_rules_tests.rs"]
mod tests;
