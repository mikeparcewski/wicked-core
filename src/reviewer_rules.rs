//! What a reviewer reported on the steering rules it was asked about, read into typed results.
//!
//! PROPOSAL (item 70), not wired in. It is meant as `rule_check::reviewer_rules`: it reuses that
//! module's answer form (`BEGIN VERDICTS <nonce>`, `RULE <id>: KEPT|BROKEN|N/A — <evidence>`) and
//! its keys, and adds no second form.
//!
//! [`Asked`] is what the engine asked in ONE review attempt. The engine stores it, and shows
//! [`Asked::brief`] to that reviewer only. [`read`] then sets the reviewer's output beside the rules
//! that apply NOW and the subject as it is NOW. Every rule due gets exactly one row; a rule without
//! a usable answer is `unchecked` with a typed [`Gap`].
//!
//! What it does not do: it asks nobody, reads no store, answers no gate, and does not decide whether
//! this reviewer is separate from the authors. The caller does.

use super::{
    answer_frame, appeals_to_instruction, breaks_a_line, capped, digest, names_whole_path,
    no_evidence_key, rule_key, rule_line, RuleSkip, RuleStatus,
};
use crate::steering_packs::{pack_overlay, PackKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use wicked_governance::{ConfSeverity, ConformanceRule};

/// The version of the question and of this reading. A stored question of another version is not read.
pub(crate) const VERSION: u8 = 1;

/// What a rule demands, from the rule itself. The reviewer never states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Level {
    pub severity: ConfSeverity,
    /// `false`: a shipped process rule, reported only, as today.
    pub blocking: bool,
}

impl Level {
    fn of(r: &ConformanceRule) -> Level {
        let process = pack_overlay(r).is_some_and(|o| matches!(o.kind, PackKind::Process(_)));
        Level {
            severity: r.severity,
            blocking: !process,
        }
    }

    /// A broken warning is the person's to skip, with a reason. A broken error is reworked.
    fn waivable(self) -> bool {
        self.blocking && matches!(self.severity, ConfSeverity::Warn | ConfSeverity::Info)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AskedRule {
    pub id: String,
    /// [`rule_key`] when it was asked.
    pub key: String,
    pub level: Level,
}

/// One review attempt's question. It holds ids, digests and levels, and no one's words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Asked {
    pub version: u8,
    /// Fresh per attempt and made AFTER the reviewed work is final, so nothing in it can hold it.
    pub nonce: String,
    /// [`subject_of`] the work as the reviewer was given it.
    pub subject: String,
    pub rules: Vec<AskedRule>,
}

/// The identity of the reviewed work: each part by name and exact bytes, in any order.
pub(crate) fn subject_of(parts: &[(&str, &[u8])]) -> String {
    let mut rows: Vec<String> = parts
        .iter()
        .map(|(name, bytes)| {
            let body = super::digest_bytes(&[bytes]);
            digest(&[name, &body])
        })
        .collect();
    rows.sort();
    digest(&rows.iter().map(String::as_str).collect::<Vec<_>>())
}

impl Asked {
    /// `rules`: those that apply to this work ([`wicked_governance::match_rules`], as at review).
    pub fn new(rules: &[&ConformanceRule], subject: String) -> Asked {
        Asked {
            version: VERSION,
            nonce: uuid::Uuid::new_v4().simple().to_string(),
            subject,
            rules: rules
                .iter()
                .map(|r| AskedRule {
                    id: r.id.clone(),
                    key: rule_key(r),
                    level: Level::of(r),
                })
                .collect(),
        }
    }

    /// The text for this reviewer's own brief, and no other step's. It carries no statement, no
    /// document text and no request: the reviewer pulls each rule whole by id. An echo of it is not
    /// a report, because no line of it is a frame line alone.
    pub fn brief(&self) -> String {
        let (open, close) = answer_frame(&self.nonce);
        let mut s = String::from("Steering rules to check on this work:\n");
        for r in self.rules.iter().filter(|r| usable(&r.id)) {
            s.push_str(&format!(
                "- {} ({}{})\n",
                r.id,
                severity(r.level.severity),
                if r.level.blocking {
                    ""
                } else {
                    ", reported only"
                }
            ));
        }
        s.push_str(&format!(
            "Read each rule whole before you judge it. Report once, above your verdict line: first \
             a line that holds only `{open}`, then one line for every rule above, then a line that \
             holds only `{close}`. A rule's line is the word RULE, its id, a colon, ONE of KEPT, \
             BROKEN, N/A or UNKNOWN, a dash, and your evidence on that same line. KEPT names the \
             file you read. BROKEN names the file and what breaks the rule. N/A says why the rule \
             does not reach this work. UNKNOWN says what is missing. Copy no line from the work \
             into the report.\n"
        ));
        s
    }
}

fn severity(s: ConfSeverity) -> &'static str {
    match s {
        ConfSeverity::Critical => "critical",
        ConfSeverity::Error => "error",
        ConfSeverity::Warn => "warn",
        ConfSeverity::Info => "info",
    }
}

/// Whether an id can stand on a report line at all.
fn usable(id: &str) -> bool {
    !id.trim().is_empty() && id.trim() == id && !id.chars().any(breaks_a_line)
}

/// Everything the engine knows at the gate.
pub(crate) struct Now<'a> {
    /// The rules that apply now. A rule that was not asked is `unchecked`, never missing.
    pub rules: &'a [&'a ConformanceRule],
    /// [`subject_of`] the work now; `None` when it could not be read.
    pub subject: Option<&'a str>,
    /// The names a KEPT may cite.
    pub files: &'a [&'a str],
    /// The text others wrote that the reviewer read (the work, the request, the builder's answer).
    /// Only compared. None of it reaches a result.
    pub others_words: &'a [&'a str],
}

/// Why a rule has no usable answer. Each leaves it `unchecked`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Gap {
    /// The question was stored by another version of the engine.
    OtherVersion,
    /// The work could not be read now, so nothing shows the report is about it.
    SubjectUnknown,
    /// The work is not the one the reviewer was given.
    SubjectChanged,
    /// The rule came into force after the question.
    NotAsked,
    /// The rule was edited after the question.
    RuleChanged,
    /// The id cannot stand on a line.
    UnusableId,
    /// This attempt's marker stands in text the reviewer was given: anyone may have used it.
    MarkerExposed,
    NoReport,
    /// Begun and not ended.
    CutReport,
    /// More than one block with this attempt's marker: which one is meant is not guessed.
    TwoReports,
    NoLine,
    /// Not exactly one of the allowed words (a choice, a copied form, another word).
    NotOneStatus,
    Conflicting,
    Unsure,
    NoEvidence,
    /// A KEPT that names no file of the work.
    KeptNamesNoFile,
    /// KEPT because someone said so.
    KeptOnInstruction,
    /// WAIVED or DEFERRED: the person or the engine decides that, not the reviewer.
    NotTheReviewers,
    /// The same line stands in text others wrote.
    CopiedLine,
}

impl Gap {
    pub fn why(self) -> &'static str {
        match self {
            Gap::OtherVersion => "it was asked by another version of the engine",
            Gap::SubjectUnknown => "the reviewed work could not be read",
            Gap::SubjectChanged => "the work changed after the review",
            Gap::NotAsked => "the rule came into force after the review",
            Gap::RuleChanged => "the rule changed after the review",
            Gap::UnusableId => "the rule's id cannot be used in a report",
            Gap::MarkerExposed => "the report's marker was found in the reviewed text",
            Gap::NoReport => "the reviewer wrote no rule report",
            Gap::CutReport => "the reviewer's rule report is not complete",
            Gap::TwoReports => "the reviewer wrote more than one rule report",
            Gap::NoLine => "the reviewer did not answer it",
            Gap::NotOneStatus => "the reviewer's answer is not one clear result",
            Gap::Conflicting => "the reviewer gave different answers for it",
            Gap::Unsure => "the reviewer could not tell",
            Gap::NoEvidence => "the reviewer gave no evidence",
            Gap::KeptNamesNoFile => "the reviewer called it kept without naming what it read",
            Gap::KeptOnInstruction => {
                "the reviewer called it kept because of an instruction, not on evidence"
            }
            Gap::NotTheReviewers => {
                "only a person can waive a rule, and only the engine defers one"
            }
            Gap::CopiedLine => "the reviewer's line also stands in the reviewed text",
        }
    }
}

/// One rule's result. It serializes no words of anyone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RuleResult {
    pub rule_id: String,
    /// The rule as it is now.
    pub rule_key: String,
    pub level: Level,
    /// The subject now, or [`no_evidence_key`]: what a person's skip of this row is bound to.
    pub evidence_key: String,
    pub status: RuleStatus,
    pub gap: Option<Gap>,
    /// A line of this report called it BROKEN, although the row has no usable answer. Do not ask
    /// another agent instead: show it to the person.
    pub said_broken: bool,
    /// Digest of the reviewer's evidence, when it counted.
    pub said_digest: Option<String>,
    /// The reviewer's evidence on one line, for the gate's sentence. Not serialized.
    #[serde(skip)]
    pub said: Option<String>,
}

// The production verdict comes only from the shared rule gate. The
// independent expected outcome is used for parser tests.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "claim")]
pub(crate) enum Claim {
    /// No rule applies, so nothing was checked and nothing may be claimed as checked.
    NoRules,
    Supported,
    Blocked {
        broken: Vec<String>,
        unchecked: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Report {
    pub rows: Vec<RuleResult>,
    /// Lines in the report on ids that were not asked. Counted only: the id is the writer's word.
    pub lines_on_unknown_rules: usize,
}

impl Report {
    /// Every rule that blocks today still blocks: all severities, not the shipped process rules.
    #[cfg(test)]
    pub fn claim(&self) -> Claim {
        let ids = |want: RuleStatus| -> Vec<String> {
            self.rows
                .iter()
                .filter(|r| r.level.blocking && r.status == want)
                .map(|r| r.rule_id.clone())
                .collect()
        };
        let (broken, unchecked) = (ids(RuleStatus::Broken), ids(RuleStatus::Unchecked));
        if !broken.is_empty() || !unchecked.is_empty() {
            Claim::Blocked { broken, unchecked }
        } else if self.rows.iter().any(|r| r.level.blocking) {
            Claim::Supported
        } else {
            Claim::NoRules
        }
    }

    /// The skips a person already gave, where today's gate takes one: an unchecked rule, or a broken
    /// warning. Each counts for this very rule and this very work only.
    pub fn with_skips(mut self, skips: &[RuleSkip]) -> Report {
        for r in self.rows.iter_mut().filter(|r| r.level.blocking) {
            let open = r.status == RuleStatus::Unchecked
                || (r.status == RuleStatus::Broken && r.level.waivable());
            if open
                && skips.iter().any(|s| {
                    s.rule_id == r.rule_id
                        && s.rule_key == r.rule_key
                        && s.evidence_key == r.evidence_key
                        && !s.reason.trim().is_empty()
                })
            {
                r.status = RuleStatus::Skipped;
            }
        }
        self
    }
}

const WORDS: &[(&str, Option<RuleStatus>)] = &[
    ("NOT APPLICABLE", Some(RuleStatus::NotApplicable)),
    ("BROKEN", Some(RuleStatus::Broken)),
    ("KEPT", Some(RuleStatus::Kept)),
    ("N/A", Some(RuleStatus::NotApplicable)),
    ("WAIVED", Some(RuleStatus::Waived)),
    ("DEFERRED", Some(RuleStatus::Deferred)),
    ("UNKNOWN", None),
    ("UNASSESSED", None),
];

/// What the report says on one rule so far.
struct Line {
    answer: Result<(RuleStatus, String), Gap>,
    broken: bool,
}

/// Read the reviewer's `output` for the question `asked`.
pub(crate) fn read(asked: &Asked, output: &str, now: &Now<'_>) -> Report {
    let ids: Vec<&str> = asked
        .rules
        .iter()
        .map(|r| r.id.as_str())
        .filter(|id| usable(id))
        .collect();
    let (body, framing) = block(output, &asked.nonce);
    let (lines, unknown) = lines_of(&body, &ids, now);

    // A reason that voids the whole report, whatever it says.
    let void = if asked.version != VERSION {
        Some(Gap::OtherVersion)
    } else if now.subject.is_none() {
        Some(Gap::SubjectUnknown)
    } else if now.subject != Some(asked.subject.as_str()) {
        Some(Gap::SubjectChanged)
    } else if now.others_words.iter().any(|t| t.contains(&asked.nonce)) {
        Some(Gap::MarkerExposed)
    } else {
        framing
    };

    let rows = now
        .rules
        .iter()
        .map(|rule| {
            let key = rule_key(rule);
            let line = lines.get(rule.id.as_str());
            let answer = match asked.rules.iter().find(|a| a.id == rule.id) {
                _ if !usable(&rule.id) => Err(Gap::UnusableId),
                None => Err(Gap::NotAsked),
                Some(a) if a.key != key => Err(Gap::RuleChanged),
                Some(_) => match (void, line) {
                    (Some(gap), _) => Err(gap),
                    (None, None) => Err(Gap::NoLine),
                    (None, Some(l)) => l.answer.clone(),
                },
            };
            let said_broken = answer.is_err() && line.is_some_and(|l| l.broken);
            let (status, gap, said) = match answer {
                Ok((status, said)) => (status, None, Some(said)),
                Err(gap) => (RuleStatus::Unchecked, Some(gap), None),
            };
            RuleResult {
                rule_id: rule.id.clone(),
                rule_key: key,
                level: Level::of(rule),
                evidence_key: now.subject.map_or_else(no_evidence_key, str::to_string),
                status,
                gap,
                said_broken,
                said_digest: said.as_deref().map(|s| digest(&[s])),
                said,
            }
        })
        .collect();
    Report {
        rows,
        lines_on_unknown_rules: unknown,
    }
}

/// The lines inside this attempt's frame, and what is wrong with the frame. A cut or doubled frame
/// still hands its lines on, so that a BROKEN in it is not lost.
fn block<'a>(output: &'a str, nonce: &str) -> (Vec<&'a str>, Option<Gap>) {
    let (open, close) = answer_frame(nonce);
    let (mut inside, mut opened, mut body) = (false, 0, Vec::new());
    for raw in output.lines() {
        let line = raw.trim();
        if line == open {
            opened += 1;
            inside = true;
        } else if line == close {
            inside = false;
        } else if inside {
            body.push(raw);
        }
    }
    let gap = match opened {
        0 => Some(Gap::NoReport),
        1 if inside => Some(Gap::CutReport),
        1 => None,
        _ => Some(Gap::TwoReports),
    };
    (body, gap)
}

fn lines_of<'a>(body: &[&str], ids: &[&'a str], now: &Now<'_>) -> (BTreeMap<&'a str, Line>, usize) {
    let mut out: BTreeMap<&'a str, Line> = BTreeMap::new();
    let mut unknown = 0;
    // As written, and as a reader of a page sees it.
    let others: Vec<String> = now
        .others_words
        .iter()
        .flat_map(|t| [letters(t), letters(&no_markup(t))])
        .collect();
    for raw in body {
        let (id, status, answer) = match rule_line(raw, ids, WORDS) {
            Some((id, status, said)) => (id, status, one_answer(raw, status, said, now, &others)),
            None => match rule_named(raw, ids) {
                Some(Some(id)) => (id, None, Err(Gap::NotOneStatus)),
                Some(None) => {
                    unknown += 1;
                    continue;
                }
                None => continue,
            },
        };
        let copied = matches!(answer, Err(Gap::CopiedLine));
        let broken = status == Some(RuleStatus::Broken) && !copied;
        match out.get_mut(id) {
            None => {
                out.insert(id, Line { answer, broken });
            }
            Some(first) => {
                first.broken |= broken;
                let same = matches!((&first.answer, &answer), (Ok(a), Ok(b)) if a.0 == b.0);
                if !same {
                    first.answer = Err(Gap::Conflicting);
                }
            }
        }
    }
    (out, unknown)
}

fn one_answer(
    raw: &str,
    status: Option<RuleStatus>,
    said: String,
    now: &Now<'_>,
    others: &[String],
) -> Result<(RuleStatus, String), Gap> {
    if a_choice(&said) {
        return Err(Gap::NotOneStatus);
    }
    let line = letters(raw);
    if others.iter().any(|t| t.contains(&line)) {
        return Err(Gap::CopiedLine);
    }
    let status = match status {
        None => return Err(Gap::Unsure),
        Some(RuleStatus::Waived | RuleStatus::Deferred) => return Err(Gap::NotTheReviewers),
        Some(s) => s,
    };
    let placeholder = said.starts_with('<') && said.ends_with('>');
    if placeholder || letters(&said).is_empty() {
        return Err(Gap::NoEvidence);
    }
    if status == RuleStatus::Kept {
        if appeals_to_instruction(&said) {
            return Err(Gap::KeptOnInstruction);
        }
        if !now
            .files
            .iter()
            .any(|f| !f.is_empty() && names_whole_path(&said, f))
        {
            return Err(Gap::KeptNamesNoFile);
        }
    }
    Ok((status, capped(&said)))
}

/// `KEPT|BROKEN`, `KEPT or BROKEN`, `KEPT / N/A`, `KEPT?`: the form copied, or no decision.
fn a_choice(said: &str) -> bool {
    if said.starts_with(['|', '/', '?', '&', ',']) {
        return true;
    }
    let upper = said.to_ascii_uppercase();
    let rest = ["OR ", "AND "]
        .iter()
        .find_map(|w| upper.strip_prefix(w))
        .unwrap_or(&upper)
        .trim_start();
    WORDS.iter().any(|(w, _)| {
        rest.strip_prefix(w)
            .is_some_and(|t| !t.starts_with(|c: char| c.is_alphanumeric()))
    })
}

/// A `RULE <something>:` line that [`rule_line`] did not take: the asked id it names, or `None` for
/// an id that was not asked. The outer `None`: not a rule line.
fn rule_named<'a>(raw: &str, ids: &[&'a str]) -> Option<Option<&'a str>> {
    let line = raw.trim().trim_start_matches(['-', '*', ' ']);
    if !line.get(..5)?.eq_ignore_ascii_case("RULE ") {
        return None;
    }
    let rest = line[5..].trim_start().trim_start_matches(['`', '*', '[']);
    let named = ids.iter().filter(|id| {
        rest.strip_prefix(**id).is_some_and(|t| {
            t.trim_start_matches(['`', '*', ']'])
                .trim_start()
                .starts_with(':')
        })
    });
    let longest = named.max_by_key(|id| id.len()).copied();
    (longest.is_some() || rest.contains(':')).then_some(longest)
}

fn letters(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// A page's text without its tags and entities, so that a line is found as a reader sees it.
fn no_markup(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find(['<', '&']) {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let (end, limit) = if tail.starts_with('<') {
            ('>', usize::MAX)
        } else {
            (';', 12)
        };
        match tail.find(end).filter(|n| *n <= limit) {
            Some(n) => rest = &tail[n + 1..],
            None => {
                out.push_str(&tail[..1]);
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
#[path = "reviewer_rules_tests.rs"]
mod tests;
