//! Structured assumptions — the external-transform convention.
//!
//! When an agent's work relies on a THIRD-PARTY library or service that TRANSFORMS a
//! payload (normalization, enrichment, format conversion — e.g. an address service
//! returning a corrected address), that transformation is business logic living outside
//! the codebase. The convention makes agents record it, and record HONESTLY when they do
//! not know its exact semantics:
//!
//! ```text
//! ASSUMPTION[external-transform] library=<name> transform=<what changes> confidence=<known|needs-research> :: <detail>
//! ```
//!
//! `confidence=needs-research` is the placeholder path: the detail explains what is
//! known ("uses libpostal for address normalization") and what still needs human
//! research. The engine parses these markers from completed unit output and emits one
//! [`crate::event::CoreEvent::AssumptionRecorded`] per marker so the studio's
//! Assumptions panel can badge needs-research entries for review, and evidence bundles
//! can carry them.

/// One parsed external-transform assumption.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalTransform {
    /// The third-party library/service (a single token, e.g. `libpostal`).
    pub library: String,
    /// What the transformation does to the payload (free text).
    pub transform: String,
    /// `true` = the agent captured the logic; `false` = placeholder, needs human review.
    pub known: bool,
    /// Captured logic, or the needs-research placeholder text.
    pub detail: String,
}

/// The marker prefix agents emit (also the parse anchor).
pub const MARKER: &str = "ASSUMPTION[external-transform]";

/// Caps: a hostile/rambling transcript cannot flood the event stream.
const MAX_MARKERS: usize = 16;
const MAX_FIELD: usize = 400;

/// The standing instruction appended to real work-unit prompts (never to engine-internal
/// judge/triage prompts — see `skill_prompt`). SINGLE-LINE by contract: PTY session
/// runners write prompts line-based, so an embedded newline would split the turn.
pub const PROMPT_CONVENTION: &str =
    " ||| CONVENTION (external transformations): omit this topic entirely when no \
     transformation applies. If a third-party library or service changes a payload \
     (normalizes, enriches or converts it), record EACH one on its own line exactly: \
     ASSUMPTION[external-transform] library=<name> transform=<what changes> \
     confidence=<known|needs-research> :: <logic; if unsure use needs-research and \
     state what a human should verify>";

/// (core#1381) The stack-check line a CODE-WRITING agent unit records (wicked-core POL-2101: check
/// what the chosen stack already provides before writing code, and record the check in the step
/// output). Appended by `execute_wrapped::skill_prompt` to every agent unit that writes code (a
/// creator, or a phase that declares `executes_code`: the same steps whose records POL-2101's record
/// clause reads, `cli_runner::creator_records`), never to an engine-internal or tool unit. Without it
/// a builder did the check and left no sentence a judge could cite, so the rule broke on the record
/// alone. SINGLE-LINE by the same pty contract as [`PROMPT_CONVENTION`].
///
/// (core#1836) The record is the output the step ENDS with (a power build's last turn), so the line
/// is asked there: asked only "before writing code", a builder wrote it nowhere in what it ended
/// with (J4, runs 179bc621 and edb67a40), and the rule held a correct fix on the record alone.
pub const STACK_CHECK_CONVENTION: &str = " ||| STACK CHECK (rule POL-2101): before writing code, \
     check what the chosen stack already provides at its pinned version, and record it in the \
     output you end with, on one line: STACK-CHECK: looked at <docs or source> :: offers <what it \
     provides for this job, or nothing this change needs>";

/// (core#1836) The same record line, asked of a REVIEWER: an evaluator agent unit that writes no
/// code (`execute_wrapped::skill_prompt`). POL-2101's record clause is kept when the reviewer at the
/// rule-check gate states its own check (`rule_check::reviewer_record`), so a correct fix whose
/// builder left no line is settled at that same gate. Both J4 reviewers wrote a `STACK-CHECK:` line
/// with no `offers` half ("looked at package.json and src/math.js :: plain JavaScript ESM ..."),
/// and the record judge broke it: the line is asked in the exact form the judge reads, with the
/// answer a one-line fix has ("nothing this change needs"). Before the VERDICT line, which reads
/// last. SINGLE-LINE by the same pty contract as [`PROMPT_CONVENTION`].
pub const REVIEWER_STACK_CHECK_CONVENTION: &str = " ||| STACK CHECK (rule POL-2101, reviewer): \
     check yourself what the chosen stack already provides for this change, and record it in the \
     output you end with, on one line: STACK-CHECK: looked at <docs or source> :: offers <what it \
     provides for this change, or nothing this change needs>";

/// The evaluator VERDICT contract line (L1↔L4 cross-lane contract; des-adjudicated §4.1). Appended
/// by `execute_wrapped::skill_prompt` to EVERY Evaluator-role work unit's prompt (all three
/// `SkillForm`s, both carriers) and to no other role, so a seat whose garden skill text is not loaded
/// (`SkillForm::Unloaded`) still knows the one output shape L1's fold parses. SINGLE-LINE by the same
/// pty contract as `PROMPT_CONVENTION`. Pinned byte-for-byte at 159 bytes: L1's parser reads the LAST
/// line whose first token normalises to `VERDICT`, PASS only → pass, everything else → FAIL into the
/// human gate — the words here must match what that parser is written against.
pub const EVALUATOR_VERDICT_CONVENTION: &str = " ||| VERDICT (evaluator unit): make the LAST line \
     of your output exactly VERDICT: PASS or VERDICT: FAIL, findings above it; no verdict line = \
     FAIL (human gate)";

/// Parse every external-transform marker in `output` (bounded). Lines that carry the
/// marker but not the full grammar are captured as needs-research placeholders rather
/// than dropped — a half-written assumption is still a signal a human should see.
pub fn parse(output: &str) -> Vec<ExternalTransform> {
    let mut found = Vec::new();
    for line in output.lines() {
        // Tolerate leading list markers / quote gutters agents love to add — but ANCHOR the marker
        // (DES-L4 PR-⑥, F-RC1-096): after the gutters the line must START with it. A token quoted
        // mid-sentence ("… the ASSUMPTION[external-transform] convention says …") is prose, not a
        // record; `find` used to parse every such mention as a malformed marker.
        let line = strip_gutters(line.trim());
        let Some(rest) = line.strip_prefix(MARKER) else {
            continue;
        };
        let rest = rest.trim();

        let (fields, detail) = match rest.split_once("::") {
            Some((f, d)) => (f.trim(), d.trim()),
            None => (rest, ""),
        };

        let library = field_token(fields, "library=").unwrap_or_default();
        let confidence = field_token(fields, "confidence=").unwrap_or_default();
        // `transform=` runs from its key to the next known key (or the end of fields).
        let transform = field_span(fields, "transform=", &["confidence=", "library="]);

        let well_formed = !library.is_empty()
            && !transform.is_empty()
            && matches!(confidence.as_str(), "known" | "needs-research");

        let entry = if well_formed {
            ExternalTransform {
                library: clip(&library),
                transform: clip(&transform),
                known: confidence == "known",
                detail: clip(if detail.is_empty() {
                    "(no detail provided)"
                } else {
                    detail
                }),
            }
        } else {
            // Malformed marker → needs-research placeholder carrying the raw line, so
            // the signal survives even when the agent fumbled the grammar.
            ExternalTransform {
                library: if library.is_empty() {
                    "(unspecified)".to_string()
                } else {
                    clip(&library)
                },
                transform: if transform.is_empty() {
                    "(unspecified transformation)".to_string()
                } else {
                    clip(&transform)
                },
                known: false,
                detail: clip(&format!("malformed marker, review the source line: {line}")),
            }
        };
        found.push(entry);
        if found.len() >= MAX_MARKERS {
            break;
        }
    }
    found
}

/// Strip the list / quote gutters agents put before a marker line — `- `, `* `, `> ` (repeated,
/// in any order) and a numbered `12. ` — and nothing else, so a marker buried mid-sentence stays
/// prose. Pure; returns a slice of the input.
fn strip_gutters(mut s: &str) -> &str {
    loop {
        let t = s.trim_start();
        if let Some(rest) = t
            .strip_prefix("- ")
            .or_else(|| t.strip_prefix("* "))
            .or_else(|| t.strip_prefix("> "))
        {
            s = rest;
            continue;
        }
        let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits > 0 {
            if let Some(rest) = t[digits..].strip_prefix(". ") {
                s = rest;
                continue;
            }
        }
        return t;
    }
}

/// The single whitespace-delimited token following `key`, if present.
fn field_token(fields: &str, key: &str) -> Option<String> {
    let ix = fields.find(key)?;
    fields[ix + key.len()..]
        .split_whitespace()
        .next()
        .map(str::to_string)
}

/// The span from after `key` up to the earliest of `stops` (or end), trimmed.
fn field_span(fields: &str, key: &str, stops: &[&str]) -> String {
    let Some(ix) = fields.find(key) else {
        return String::new();
    };
    let after = &fields[ix + key.len()..];
    let end = stops
        .iter()
        .filter_map(|s| after.find(s))
        .min()
        .unwrap_or(after.len());
    after[..end].trim().to_string()
}

fn clip(s: &str) -> String {
    s.chars().take(MAX_FIELD).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_keeps_evidence_conditional_and_on_one_line() {
        assert!(!PROMPT_CONVENTION.contains(['\n', '\r']));
        assert!(
            PROMPT_CONVENTION.contains("omit this topic entirely when no transformation applies")
        );
        assert!(PROMPT_CONVENTION.contains("record EACH one"));
        assert_eq!(PROMPT_CONVENTION.matches(MARKER).count(), 1);
        assert!(parse(PROMPT_CONVENTION).is_empty());
    }

    #[test]
    fn known_and_needs_research_markers_parse() {
        let out = "did the work\n\
            ASSUMPTION[external-transform] library=libpostal transform=address normalization to canonical form confidence=known :: expands abbreviations, reorders components per locale\n\
            more text\n\
            - ASSUMPTION[external-transform] library=stripe-tax transform=tax line enrichment confidence=needs-research :: uses stripe-tax for jurisdiction resolution; exact rounding rules unverified\n";
        let got = parse(out);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].library, "libpostal");
        assert_eq!(got[0].transform, "address normalization to canonical form");
        assert!(got[0].known);
        assert!(got[0].detail.contains("expands abbreviations"));
        assert_eq!(got[1].library, "stripe-tax");
        assert!(!got[1].known);
        assert!(got[1].detail.contains("unverified"));
    }

    #[test]
    fn malformed_markers_become_review_placeholders_not_silence() {
        let got = parse("ASSUMPTION[external-transform] libpostal does address stuff");
        assert_eq!(got.len(), 1);
        assert!(!got[0].known, "malformed → needs review");
        assert!(got[0].detail.contains("malformed marker"));

        // Wrong confidence word is not silently accepted as known.
        let got =
            parse("ASSUMPTION[external-transform] library=x transform=y confidence=certain :: z");
        assert_eq!(got.len(), 1);
        assert!(!got[0].known);
    }

    /// F-RC1-096 (DES-L4 PR-⑥): the marker is ANCHORED — gutters are stripped, but a token quoted
    /// mid-sentence is prose, not a record. Mutation: `find` instead of `strip_prefix` → the prose
    /// line parses as a malformed placeholder and the count is 3.
    #[test]
    fn a_marker_mentioned_mid_sentence_is_prose_and_gutters_are_stripped() {
        let out = "The skill text says: record each one as ASSUMPTION[external-transform] library=… \
                   — and I found none.\n\
                   > ASSUMPTION[external-transform] library=libpostal transform=normalization confidence=known :: ok\n\
                   2. * ASSUMPTION[external-transform] library=stripe transform=tax confidence=needs-research :: tbd\n";
        let got = parse(out);
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[0].library, "libpostal");
        assert_eq!(got[1].library, "stripe");
        assert_eq!(strip_gutters("  - > * 3. ASSUMPTION[x]"), "ASSUMPTION[x]");
        assert_eq!(strip_gutters("prose ASSUMPTION[x]"), "prose ASSUMPTION[x]");
    }

    #[test]
    fn no_markers_no_output_and_flood_is_capped() {
        assert!(parse("plain output with no markers").is_empty());
        let flood = "ASSUMPTION[external-transform] library=a transform=b confidence=known :: c\n"
            .repeat(50);
        assert_eq!(parse(&flood).len(), MAX_MARKERS);
    }

    /// L1↔L4 contract (des-adjudicated §4.1): the VERDICT convention is pinned byte-for-byte at
    /// 159 bytes, single-line, so L1's fold parser reads the shape the engine actually appends.
    /// Mutation: any wording drift here fails — the const is the contract, not prose.
    #[test]
    fn evaluator_verdict_convention_is_the_pinned_159_byte_line() {
        assert_eq!(
            EVALUATOR_VERDICT_CONVENTION,
            " ||| VERDICT (evaluator unit): make the LAST line of your output exactly VERDICT: PASS \
             or VERDICT: FAIL, findings above it; no verdict line = FAIL (human gate)"
        );
        assert_eq!(EVALUATOR_VERDICT_CONVENTION.len(), 159);
        assert!(
            !EVALUATOR_VERDICT_CONVENTION.contains('\n'),
            "single-line by pty contract"
        );
    }
}
