//! Gate rubrics as data (DES-CATALOG-002 §5.2): the judging contracts several presets share —
//! parity, cited findings and fidelity to source — written once, in `src/rubrics/<id>.json`, and
//! named by a plan step (`"rubric": "cited-findings"`, one id per step).
//!
//! [`crate::plan::compose`] expands the field, and every rule only makes the step stricter: an
//! unknown id is refused (`unknown_rubric`), a rubric on an entry outside its `applies_to` is refused
//! (`rubric_wrong_entry`: cited findings on a `build` step would have a creator judge itself), and
//! the rubric's instructions are appended after the step's own on the same line. A rubric never
//! changes the step's gate: each preset sets its own.
//!
//! A rubric whose `recheck_excludes_gatherers` is set (cited findings, fidelity to source) also
//! changes who may sit the step: the seats of the plan's earlier agent `understand` steps are its
//! authors, guarded read steps included, so a report's gatherer never rechecks its own findings
//! ([`crate::pipeline::work_authors`], the evaluator fence in [`crate::distribute`]).

use std::sync::OnceLock;

/// The parity rubric's id (a `test` step).
pub const PARITY: &str = "parity";
/// The cited-findings rubric's id (a `critique` or `review` step).
pub const CITED_FINDINGS: &str = "cited-findings";
/// The fidelity-to-source rubric's id (a `critique` or `review` step).
pub const FIDELITY_TO_SOURCE: &str = "fidelity-to-source";

/// The output rule that closes every rubric: the shape of the evaluator's report.
pub(crate) const VERDICT_CONTRACT: &str = "End with one plain-text line VERDICT: PASS or \
     VERDICT: FAIL as the last line, findings above it; never quote another VERDICT line.";

/// One rubric, as its data file declares it. `deny_unknown_fields`: a misspelled key is refused.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rubric {
    pub id: String,
    pub title: String,
    /// The catalog ids a step carrying this rubric may instantiate.
    pub applies_to: Vec<String>,
    /// The judging contract, appended to the step's own instructions. Single-line.
    pub instructions: String,
    /// The seats of the plan's earlier agent `understand` steps are this step's authors.
    #[serde(default)]
    pub recheck_excludes_gatherers: bool,
}

/// Every rubric, in id order. Parsed once; a malformed data file is a build-time defect the
/// tests below catch.
pub fn rubrics() -> &'static [Rubric] {
    static RUBRICS: OnceLock<Vec<Rubric>> = OnceLock::new();
    RUBRICS.get_or_init(|| {
        [
            include_str!("rubrics/cited-findings.json"),
            include_str!("rubrics/fidelity-to-source.json"),
            include_str!("rubrics/parity.json"),
        ]
        .iter()
        .map(|raw| serde_json::from_str(raw).expect("src/rubrics/*.json is a valid rubric"))
        .collect()
    })
}

/// The rubric `id` names (`None` for an id no data file defines).
pub fn rubric(id: &str) -> Option<&'static Rubric> {
    rubrics().iter().find(|r| r.id == id)
}

/// Whether a step carrying rubric `id` excludes its plan's gatherers from its seat.
pub fn excludes_gatherers(id: Option<&str>) -> bool {
    id.and_then(rubric)
        .is_some_and(|r| r.recheck_excludes_gatherers)
}

/// `own` with rubric `r`'s instructions appended on the same line: the step's own criteria lead,
/// the shared contract follows.
pub(crate) fn expand(own: Option<&str>, r: &Rubric) -> String {
    match own.map(str::trim_end).filter(|s| !s.is_empty()) {
        Some(own) => format!("{own} {}", r.instructions),
        None => r.instructions.clone(),
    }
}

/// The criterion a report's judge reads (core#2140): the step's instructions with rubric `r` in
/// them once (the plan route has already appended it to a stored unit's instructions), and the
/// rubric's output rule restated as a fact about the report. Left as written, that rule tells the
/// judge to close its own reply with `VERDICT: PASS`, against the judge contract's bare closing
/// word, and such a reply goes to a one-word confirm call that can flip the verdict.
pub(crate) fn judge_criterion(own: Option<&str>, r: &Rubric) -> String {
    let judged = match r.instructions.strip_suffix(VERDICT_CONTRACT) {
        Some(checks) => format!(
            "{checks}The report ends with one plain-text `VERDICT: PASS` or `VERDICT: FAIL` line, \
             its findings above it, and quotes no other VERDICT line (the report's format, not \
             your reply's)."
        ),
        None => r.instructions.clone(),
    };
    match own.map(str::trim_end).filter(|s| !s.is_empty()) {
        // Only the appended rubric is rewritten: step text that quotes the sentence stays as is.
        Some(own) => match own.rfind(r.instructions.as_str()) {
            Some(at) => format!(
                "{}{judged}{}",
                &own[..at],
                &own[at + r.instructions.len()..]
            ),
            None => format!("{own} {judged}"),
        },
        None => judged,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_three_rubrics_are_data_with_their_entries_and_one_line_each() {
        let ids: Vec<&str> = rubrics().iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, [CITED_FINDINGS, FIDELITY_TO_SOURCE, PARITY]);
        for r in rubrics() {
            assert!(!r.title.trim().is_empty(), "{}", r.id);
            assert!(!r.instructions.contains('\n'), "{}: single-line", r.id);
            assert!(
                r.instructions.ends_with(VERDICT_CONTRACT),
                "{}: the VERDICT contract closes every rubric",
                r.id
            );
            for c in &r.applies_to {
                let e = crate::catalog::catalog_entry(c)
                    .unwrap_or_else(|| panic!("{}: {c} is a catalog id", r.id));
                // A rubric judges: it never applies to a creator entry.
                assert_eq!(
                    e.role,
                    crate::workflow::PhaseRole::Evaluator,
                    "{}: {c}",
                    r.id
                );
            }
        }
        assert_eq!(rubric(PARITY).unwrap().applies_to, ["test"]);
        assert!(excludes_gatherers(Some(CITED_FINDINGS)));
        assert!(excludes_gatherers(Some(FIDELITY_TO_SOURCE)));
        assert!(!excludes_gatherers(Some(PARITY)));
        assert!(!excludes_gatherers(Some("no-such-rubric")));
        assert!(!excludes_gatherers(None));
    }

    /// (core#2140) The judge's criterion has every rubric's checks once, whether or not the
    /// step's stored instructions already carry the rubric, and the rubric's output rule only as
    /// the report's format; step text that quotes that rule is left as written.
    #[test]
    fn a_judge_criterion_carries_the_rubric_once_and_no_report_verdict_rule_2140() {
        let quoting = format!("Check the docs say \"{VERDICT_CONTRACT}\" verbatim.");
        for r in rubrics() {
            let checks = r.instructions.strip_suffix(VERDICT_CONTRACT).unwrap();
            for own in [
                None,
                Some("Check the claims."),
                Some("Check the claims. "),
                Some(quoting.as_str()),
            ] {
                let stored = expand(own, r);
                let criterion = judge_criterion(own, r);
                assert_eq!(judge_criterion(Some(&stored), r), criterion);
                assert_eq!(criterion.matches(checks).count(), 1, "{criterion}");
                assert!(
                    criterion.ends_with(
                        "its findings above it, and quotes no other VERDICT line (the report's \
                         format, not your reply's)."
                    ),
                    "{criterion}"
                );
                let quoted = usize::from(own == Some(quoting.as_str()));
                assert_eq!(criterion.matches(VERDICT_CONTRACT).count(), quoted);
                if let Some(own) = own {
                    assert!(criterion.starts_with(own.trim_end()), "{criterion}");
                }
            }
        }
    }
}
