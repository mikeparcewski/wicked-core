//! Seam X1 (DES-TEAMING-002 §8.2, §8.4, rev 13): the PA scopes a plan that declares no scope.
//!
//! A launch plan with a creator step and no declared `touch` (every preset, and a user plan that
//! left `touch` out) is not scored at launch. The run's plan rev 1 is ONE read-only step,
//! [`SCOPE_STEP_ID`] (`pa-scope`: the catalog `understand` entry on the PA seat; a plan that
//! authors the id is refused at launch as a duplicate step id), accepted by the engine
//! without the approval matrix: it has no creator step, so nothing it does can change the tree.
//! Its output answers in one line of a fixed grammar:
//!
//! - a run on a repo: `SCOPE {"touch":["src/auth/login.rs", …]}` — the files the plan will
//!   change, found through the repo's estate graph. The touch set is scored by the SAME scorer
//!   and blast-radius rules as a user plan's declared touch ([`super::intent_score_for_run`]); no
//!   usable graph still fails closed at 100. (core#649 option A) An EMPTY touch set,
//!   `SCOPE {"touch":[]}`, is an answer only for a plan that [writes nothing]
//!   (every creator step declares `writes_nothing`): it scores as touching no code file. For any
//!   other plan it is no answer.
//!
//! [writes nothing]: crate::plan::PlanSteps::writes_nothing
//! - a run with no repo: `RISK {"score":N,"reasons":["…"]}` — the PA's judgement of the content
//!   and its audience. No graph is involved. The deterministic baseline is the lowest band
//!   (`THRESHOLDS.repo_less_baseline`) and the PA's rating can only RAISE it (S4's model rule):
//!   it rides `path.scored.model.add`, never the deterministic part.
//!
//! A missing or malformed answer fails closed: 100, reason [`PA_DECLARED_NO_SCOPE`]. At the step
//! boundary after the scope step, the launch plan (the scope step first, then its own steps) goes
//! through [`super::decide`] as the run's INITIAL plan — floor fill, compose, the approval matrix —
//! before any creator step dispatches. The diff re-score (§8.7) still ratchets from there.

use serde::{Deserialize, Serialize};

use super::{Decided, Proposal, Scored, TeamPlanState};
use crate::domain::HumanConfirm;
use crate::plan::{PlanStep, PlanSteps};
use crate::review_scale::{Assessment, ModelBonus, THRESHOLDS};
use crate::team::events::{ProposalKind, ProposalSource};
use crate::workflow::WorkflowDef;

/// The phase id of the PA's scope step (catalog `understand`).
pub(crate) const SCOPE_STEP_ID: &str = "pa-scope";

/// The first reason of a fail-closed scope score (a missing or malformed answer).
pub(crate) const PA_DECLARED_NO_SCOPE: &str = "the PA declared no scope";

/// `PlanPreview.graph` for a plan the PA will scope: the score does not exist yet.
pub(crate) const PENDING_PA_SCOPE: &str = "pending_pa_scope";

/// The line prefix of a repo run's answer.
const SCOPE_PREFIX: &str = "SCOPE";
/// The line prefix of a repo-less run's answer.
const RISK_PREFIX: &str = "RISK";

/// A launch plan the PA scopes, held on the plan state from launch until the scope step's
/// boundary applies it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeHold {
    /// The launch plan as authored (a preset's steps, or the user's plan), without the scope step.
    pub plan: PlanSteps,
    /// The run has no repo: the PA rates the risk (`RISK`) instead of declaring a touch set.
    pub unbound: bool,
    /// The scope step's answer lines, recorded when its turn folds (`None` until then).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<ScopeAnswer>,
}

impl ScopeHold {
    /// The scope step returns structured data, which may be shorter than a prose report.
    pub(crate) fn accepts_answer(&self, output: &str) -> bool {
        parse_answer(
            &scope_lines_of(output),
            self.unbound,
            self.plan.writes_nothing(),
        )
        .is_ok()
    }
}

/// The `SCOPE` / `RISK` lines of the scope step's finished turn (the rest is not kept).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeAnswer {
    pub ord: u32,
    pub attempt: u32,
    /// The seat that answered (the PA).
    pub by: String,
    pub lines: String,
}

/// The PA scores this launch plan: it has a creator step and declares no touch set.
pub(crate) fn needs_pa_scope(plan: &PlanSteps) -> bool {
    plan.has_creator() && plan.touch.as_ref().is_none_or(|t| t.is_empty())
}

/// The scope step for `plan`: catalog `understand` (read-only, the PA's by default), id
/// [`SCOPE_STEP_ID`], with the instructions that ask for the answer line.
pub(crate) fn scope_step(plan: &PlanSteps, unbound: bool) -> PlanStep {
    let steps: Vec<&str> = plan.steps.iter().map(|s| s.catalog.as_str()).collect();
    let instructions = if unbound {
        format!(
            "Rate this run's risk before any work starts (READ ONLY: change nothing). The plan: \
             {}. There is no repo: judge the content and its audience; client-facing work (a \
             customer deliverable, an RFP answer, a demo shown outside) rates higher than \
             internal work. End with exactly one line:\n\
             RISK {{\"score\":N,\"reasons\":[\"...\"]}}\n\
             N is 0-100: 0-19 internal and routine, 20-39 shared internally, 40-69 \
             client-facing, 70-100 high stakes (pauses for approval). A missing or malformed \
             RISK line scores 100.",
            steps.join(" -> ")
        )
    } else {
        // (core#649 option A) A plan whose every creator step writes nothing may answer empty.
        let empty = if plan.writes_nothing() {
            " Every step of this plan declares that it writes no file in the repo: if that holds, \
             answer SCOPE {\"touch\":[]}, which scores as touching nothing; if a step would in \
             fact change a file, list it."
        } else {
            ""
        };
        format!(
            "Scope this run before anything changes (READ ONLY: edit nothing). The plan: {}. \
             Find every file it will create, edit or delete, grounding in the repo's estate code \
             graph through the wicked-garden search skill (blast radius, lineage). End with \
             exactly one line:\n\
             SCOPE {{\"touch\":[\"repo/relative/path\", ...]}}\n\
             The word SCOPE must start no other line of your answer (explain in lines that begin \
             with another word). The engine scores the run's risk from that list against the code graph. A missing \
             or malformed SCOPE line scores 100 (high risk).{empty}",
            steps.join(" -> ")
        )
    };
    PlanStep {
        catalog: "understand".into(),
        id: SCOPE_STEP_ID.into(),
        instructions: Some(instructions),
        ..PlanStep::default()
    }
}

/// [`scope_step`] for a power-mode launch: the same step, also the run's intake QE plan
/// ([`crate::power::intake_instructions`]). A repo-less run has no intake plan (no graph).
pub(crate) fn power_scope_step(plan: &PlanSteps, unbound: bool) -> PlanStep {
    let mut step = scope_step(plan, unbound);
    if !unbound {
        if let Some(i) = step.instructions.as_mut() {
            i.push_str(crate::power::intake_instructions());
        }
    }
    step
}

/// `plan` as the launch runs it: the scope step first when the PA scopes it, else unchanged.
pub(crate) fn with_scope_step(plan: &PlanSteps, unbound: bool) -> PlanSteps {
    if !needs_pa_scope(plan) {
        return plan.clone();
    }
    let mut out = plan.clone();
    out.steps.insert(0, scope_step(plan, unbound));
    out
}

/// The run's plan rev 1 for a launch the PA scopes: the scope step alone, accepted by the engine
/// (no creator step, so no floor and never high risk; the approval matrix judges the scoped plan
/// at the step boundary). `prior` carries the roster and the deliver step; the launch plan waits
/// on the state ([`TeamPlanState::scope`]).
pub(crate) fn scope_rev(
    run_id: &str,
    plan: &PlanSteps,
    preset: Option<String>,
    unbound: bool,
    prior: TeamPlanState,
    human_confirm: &HumanConfirm,
) -> anyhow::Result<(TeamPlanState, WorkflowDef)> {
    // core#635: the scope step's id is reserved. The boundary appends the authored steps beside
    // it, so an authored `pa-scope` would dispatch as the PA's scope step and fail only then; the
    // preview refuses it up front (a duplicate id), and so does the launch.
    if plan.steps.iter().any(|s| s.id == SCOPE_STEP_ID) {
        anyhow::bail!(
            "the launch's plan is refused: step id `{SCOPE_STEP_ID}` is reserved for the PA's \
             scope step; rename the authored step"
        );
    }
    let steps = PlanSteps {
        steps: vec![if prior.power {
            power_scope_step(plan, unbound)
        } else {
            scope_step(plan, unbound)
        }],
        monitors: None,
        touch: None,
        floor_override: None,
    };
    let mut def = crate::plan::compose(crate::catalog::catalog(), &steps)
        .map_err(|r| anyhow::anyhow!("the scope step does not compose: {r}"))?;
    def.id = super::per_run_def_id(run_id, 1);
    let floor = crate::review_scale::floor_for(0, false);
    let mut state = prior;
    state.rev = 1;
    state.accepted_rev = 1;
    state.accepted_high_risk = false;
    state.preset = preset;
    state.accepted = Some(super::AcceptedPlan {
        rev: 1,
        by: "engine".into(),
        band: floor.band,
        high_risk: false,
        auto: super::is_auto(human_confirm),
        steps,
        floor_override: None,
        proposal_id: String::new(),
        // The scope rev runs the read-only scope step alone: nothing declared yet (TR-W1a).
        touch: Vec::new(),
        touch_truncated: false,
        touch_source: Some(crate::team::events::TouchSource::None),
        rules: Vec::new(),
    });
    state.scope = Some(ScopeHold {
        plan: plan.clone(),
        unbound,
        answer: None,
    });
    Ok((state, def))
}

/// The `SCOPE` / `RISK` lines of a step output.
pub(crate) fn scope_lines_of(output: &str) -> String {
    let mut fence: Option<(u8, usize)> = None;
    let mut quote = false;
    output
        .lines()
        .map(|raw| {
            let line = raw.trim_start();
            if line.is_empty() {
                quote = false;
                return line;
            }
            let indent = &raw[..raw.len() - line.len()];
            if indent.len() > 3 || !indent.bytes().all(|ch| ch == b' ') {
                return line;
            }
            let mut marker = line;
            if fence.is_none() {
                // Only unwrap declarations. A list may introduce a quote or fenced example.
                while let Some((lead, body)) = marker.split_once(char::is_whitespace) {
                    let ordered = lead.strip_suffix(['.', ')']).is_some_and(|n| {
                        !n.is_empty() && n.len() <= 9 && n.bytes().all(|b| b.is_ascii_digit())
                    });
                    if !ordered && !matches!(lead, "-" | "*" | "+") {
                        break;
                    }
                    marker = body.trim_start();
                }
                quote |= marker.starts_with('>');
            }
            if let Some(&ch @ (b'`' | b'~')) = marker.as_bytes().first() {
                let n = marker.bytes().take_while(|b| *b == ch).count();
                match fence {
                    None if n >= 3 => {
                        quote = false;
                        fence = Some((ch, n));
                    }
                    Some((open, len))
                        if open == ch && n >= len && marker[n..].trim().is_empty() =>
                    {
                        fence = None
                    }
                    _ => {}
                }
            }
            if fence.is_some() || quote {
                return line;
            }
            line.trim_end()
                .strip_prefix("**")
                .and_then(|s| s.strip_suffix("**"))
                .filter(|s| s.starts_with(RISK_PREFIX))
                .unwrap_or(line)
        })
        .filter(|l| {
            l.starts_with(SCOPE_PREFIX)
                || l.starts_with(RISK_PREFIX)
                // (power mode) The intake QE plan's line rides the answer to the boundary.
                || l.starts_with(crate::power::RIGOR_PREFIX)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// What the PA declared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Declared {
    /// A repo run: the files the plan will change (deduplicated, in order).
    Touch(Vec<String>),
    /// A repo-less run: the PA's rating and why.
    Risk { score: u8, reasons: Vec<String> },
}

/// (core#2211) What the reason says of the ignored prose lines: at most 3 lines and 200
/// characters in all, control characters and backticks removed (it is planner text on its way to
/// the plan_approval card).
fn ignored_note(ignored: &[String]) -> String {
    if ignored.is_empty() {
        return String::new();
    }
    let mut shown = String::new();
    for l in ignored.iter().take(3) {
        let clean: String = l
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .filter(|c| *c != '`')
            .collect();
        if !shown.is_empty() {
            shown.push_str(" | ");
        }
        shown.push_str(clean.trim());
    }
    let shown: String = shown.chars().take(200).collect();
    format!(
        " (ignored {} prose line(s) that only start with the word: {shown})",
        ignored.len()
    )
}

/// Parse the PA's answer: every line of the run's kind (`SCOPE` on a repo run, `RISK` on a
/// repo-less one) must parse; several are merged so the answer can only get riskier (the union of
/// the touch sets, the highest rating). `Err` names why there is no usable answer.
/// `empty_ok`: the held plan [writes nothing](crate::plan::PlanSteps::writes_nothing) (core#649
/// option A), so an empty `SCOPE` touch set is an answer; otherwise it is refused.
pub(crate) fn parse_answer(lines: &str, unbound: bool, empty_ok: bool) -> Result<Declared, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ScopeLine {
        touch: Vec<String>,
        #[serde(default)]
        #[allow(dead_code)]
        reasons: Vec<String>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct RiskLine {
        score: u8,
        reasons: Vec<String>,
    }
    let prefix = if unbound { RISK_PREFIX } else { SCOPE_PREFIX };
    let mut touch: Vec<String> = Vec::new();
    let mut risk: Option<(u8, Vec<String>)> = None;
    let mut seen = 0usize;
    let mut ignored: Vec<String> = Vec::new();
    for line in lines.lines().map(str::trim) {
        let Some(json) = line.strip_prefix(prefix) else {
            continue;
        };
        // `SCOPE {…}` / `SCOPE{…}`, never a longer word (`SCOPED …`).
        if !(json.starts_with(char::is_whitespace) || json.starts_with(['{', '['])) {
            continue;
        }
        // (core#2211) A line that merely starts with the word (`SCOPE edits: a.rs`) is prose, not
        // an answer: its remainder is not a JSON object. It is ignored and reported, never the
        // reason for a high score. A `{`-led line that fails to parse is still a malformed answer.
        // Valid JSON that is not an object (`SCOPE ["a"]`, `RISK 90`, `null`) is a malformed
        // answer, as before: it fails closed and is never skipped as prose.
        let rest = json.trim();
        if !rest.starts_with('{') {
            // Serde also accepts a positional array for a struct. These declarations
            // require named fields, even when the array has the right shape.
            if rest.starts_with('[') || serde_json::from_str::<serde_json::Value>(rest).is_ok() {
                return Err(format!("a malformed {prefix} line: expected a JSON object"));
            }
            ignored.push(line.to_string());
            continue;
        }
        seen += 1;
        let json = json.trim();
        if unbound {
            let r: RiskLine = serde_json::from_str(json)
                .map_err(|e| format!("a malformed {prefix} line: {e}"))?;
            if r.score > 100 {
                return Err(format!("a {prefix} score above 100: {}", r.score));
            }
            let reasons: Vec<String> = r
                .reasons
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if reasons.is_empty() {
                return Err(format!("a {prefix} line with no reasons"));
            }
            risk = Some(match risk.take() {
                Some((s, mut rs)) => {
                    rs.extend(reasons);
                    (s.max(r.score), rs)
                }
                None => (r.score, reasons),
            });
        } else {
            let s: ScopeLine = serde_json::from_str(json)
                .map_err(|e| format!("a malformed {prefix} line: {e}"))?;
            if s.touch.is_empty() && !empty_ok {
                return Err(format!(
                    "a {prefix} line with an empty touch set, on a plan with a step that may \
                     write files (only a plan whose every creator step declares writes_nothing \
                     may scope nothing)"
                ));
            }
            for p in s.touch {
                let p = p.trim();
                let p = p.strip_prefix("./").unwrap_or(p);
                if p.is_empty()
                    || p.starts_with('/')
                    || p.contains('\\')
                    || p.split('/').any(|c| c == "..")
                    || p.chars().nth(1) == Some(':')
                {
                    return Err(format!("a {prefix} path that is not repo-relative: `{p}`"));
                }
                if !touch.iter().any(|t| t == p) {
                    touch.push(p.to_string());
                }
            }
        }
    }
    if seen == 0 {
        let note = ignored_note(&ignored);
        return Err(format!(
            "no valid {prefix} line in the scope step's answer{note}"
        ));
    }
    if !ignored.is_empty() {
        tracing::info!(
            ignored = ignored.len(),
            "scope answer: ignored prose line(s) starting with {prefix}"
        );
    }
    Ok(match risk {
        Some((score, reasons)) => Declared::Risk { score, reasons },
        None => Declared::Touch(touch),
    })
}

/// The first reason of an empty scope on a plan that writes nothing (core#649 option A).
pub(crate) const SCOPED_NOTHING: &str =
    "the PA scoped no file, and every creator step of the plan declares writes_nothing";

/// (core#649 option A) The score of `SCOPE {"touch":[]}` on a plan that writes nothing: no code
/// file is touched, so 0, the lowest band. The diff re-score still measures what the run changes.
fn scoped_nothing() -> Scored {
    Scored {
        assessment: Assessment {
            deterministic: 0,
            score: 0,
            reasons: vec![SCOPED_NOTHING.to_string()],
            model: None,
            signals: Some(crate::review_scale::ImpactSignals::default()),
            plan: crate::review_scale::plan_for(0),
        },
        destructive: false,
    }
}

/// The fail-closed score of a missing or malformed answer (and, ASK-K2b, of a first-creator
/// `PLAN+` that declared no touch).
pub(super) fn no_scope(detail: &str) -> Scored {
    let t = &THRESHOLDS;
    Scored {
        assessment: Assessment {
            deterministic: t.no_graph_score,
            score: t.no_graph_score,
            reasons: vec![PA_DECLARED_NO_SCOPE.to_string(), detail.to_string()],
            model: None,
            signals: None,
            plan: crate::review_scale::plan_for(t.no_graph_score),
        },
        destructive: false,
    }
}

/// A repo-less run's score: the deterministic `baseline`, raised (never lowered) by the PA's
/// rating, which rides the model part (`path.scored.model.add`).
pub(crate) fn judged(baseline: u8, rating: u8, reasons: &[String]) -> Scored {
    let add = rating.saturating_sub(baseline);
    let score = baseline.saturating_add(add).min(100);
    let mut all = vec![format!(
        "no repo: the deterministic baseline is {baseline}, the lowest band; no graph is read"
    )];
    let model = (add > 0).then(|| {
        let rationale = reasons.join("; ");
        all.push(format!("PA judgement +{add}: {rationale}"));
        ModelBonus { add, rationale }
    });
    Scored {
        assessment: Assessment {
            deterministic: baseline,
            score,
            reasons: all,
            model,
            signals: None,
            plan: crate::review_scale::plan_for(score),
        },
        destructive: false,
    }
}

/// The second reason of a repo run's scope that fails closed because nothing would correct it.
pub(crate) const NO_DIFF_RESCORE: &str = "no diff re-score on an un-teamed run";

/// Score the held plan from the PA's answer, and the touch set it declared (a repo run).
/// `diff_rescored`: T4's diff re-score runs for this run (it is teamed: the supervisor measures
/// each settled diff). Without it a declared touch set is never corrected, so an under-declared
/// scope would stick: a repo run's `SCOPE` then fails closed at 100 (the answer is still
/// recorded as the proposal's touch set). A repo-less run's `RISK` has no diff to correct.
pub(crate) fn scope_score(
    hold: &ScopeHold,
    graph_key: Option<&crate::code_graph::GraphId>,
    base_commit: Option<&str>,
    diff_rescored: bool,
) -> (Scored, Option<Vec<String>>) {
    let Some(answer) = hold.answer.as_ref() else {
        return (
            no_scope("the scope step recorded no answer from the PA seat"),
            None,
        );
    };
    match parse_answer(&answer.lines, hold.unbound, hold.plan.writes_nothing()) {
        Err(why) => (no_scope(&why), None),
        Ok(Declared::Risk { score, reasons }) => {
            (judged(THRESHOLDS.repo_less_baseline, score, &reasons), None)
        }
        Ok(Declared::Touch(touch)) if !diff_rescored => (no_scope(NO_DIFF_RESCORE), Some(touch)),
        Ok(Declared::Touch(touch)) if touch.is_empty() => (scoped_nothing(), Some(touch)),
        Ok(Declared::Touch(touch)) => {
            let plan = PlanSteps {
                steps: hold.plan.steps.clone(),
                monitors: None,
                touch: Some(touch.clone()),
                floor_override: None,
            };
            (
                super::intent_score_for_run(&plan, graph_key, base_commit),
                Some(touch),
            )
        }
    }
}

/// The score a preview shows for a plan the PA will scope: nothing is known yet, so the floor is
/// the baseline's and the reason says the score is pending (never 100 as if final).
pub(crate) fn pending_scored(unbound: bool) -> Scored {
    let what = if unbound {
        "its RISK rating (no repo)"
    } else {
        "its SCOPE touch set, scored against the repo's code graph"
    };
    let baseline = THRESHOLDS.repo_less_baseline;
    Scored {
        assessment: Assessment {
            deterministic: baseline,
            score: baseline,
            reasons: vec![format!(
                "pending the PA's scope: the run's first step ({SCOPE_STEP_ID}, read-only) \
                 declares {what}; the score, band and approval are computed from it before any \
                 creator step"
            )],
            model: None,
            signals: None,
            plan: crate::review_scale::plan_for(baseline),
        },
        destructive: false,
    }
}

/// (core#747) The reason a one-seat roster's decided plan carries: its evaluator≠creator
/// separation is degraded, and what would restore it.
pub(crate) fn single_seat_reason(pa_seat: &str) -> String {
    format!(
        "single-seat roster ({pa_seat}): evaluator\u{2260}creator separation is degraded — every \
         step runs on the one seat; a review or test step needs a second signed-in seat on the \
         roster"
    )
}

/// The scoped plan (the scope rev's steps, then the launch plan's) decided as the run's INITIAL
/// plan at the scope step's boundary, through [`super::decide`]: proposed by the PA seat that
/// answered (source: its understand turn), scored from its answer. `prior` is the run's state
/// with the hold still on it; the decided state drops it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decide_scoped(
    run_id: &str,
    prior: &TeamPlanState,
    pa_seat: &str,
    scope_ord: u32,
    scope_attempt: u32,
    graph_key: Option<&crate::code_graph::GraphId>,
    base_commit: Option<&str>,
    diff_rescored: bool,
    human_confirm: &HumanConfirm,
    rules: &dyn super::RuleSource,
    now: i64,
) -> anyhow::Result<Decided> {
    let hold = prior
        .scope
        .clone()
        .ok_or_else(|| anyhow::anyhow!("run {run_id} holds no plan for its PA to scope"))?;
    let accepted = prior
        .accepted
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("run {run_id} has no scope rev"))?;
    let (mut scored, touch) = scope_score(&hold, graph_key, base_commit, diff_rescored);
    // (core#747) A one-seat roster has nothing to separate: the plan still decides here, and
    // the score's reasons say what that costs — every step lands on the one seat, and a review
    // or test step, which distribution never leaves on its creator's seat in a team run, needs
    // a second signed-in seat. Said at the decision, so the gate and the facts carry it, instead
    // of a bare refusal one layer down.
    if prior.roster.len() == 1 {
        scored.assessment.reasons.push(single_seat_reason(pa_seat));
    }
    let (by, ord, attempt) = match &hold.answer {
        Some(a) => (a.by.clone(), a.ord, a.attempt),
        None => (pa_seat.to_string(), scope_ord, scope_attempt),
    };
    let mut steps = accepted.steps.steps.clone();
    steps.extend(hold.plan.steps.iter().cloned());
    let plan = PlanSteps {
        steps,
        touch,
        floor_override: hold.plan.floor_override.clone(),
        monitors: hold.plan.monitors.clone(),
    };
    let mut base = prior.clone();
    base.scope = None;
    super::decide(
        run_id,
        Proposal {
            by,
            source: ProposalSource::Understand { ord, attempt },
            kind: ProposalKind::Initial,
            preset: base.preset.clone(),
            plan,
            reviewing_ord: Some(ord),
            approved_by_human: false,
        },
        &base,
        human_confirm,
        &scored,
        rules,
        now,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn plan(v: serde_json::Value) -> PlanSteps {
        serde_json::from_value(v).unwrap()
    }

    /// Which launch plans the PA scopes: a creator step and no declared touch set.
    #[test]
    fn a_creator_plan_without_a_touch_set_is_scoped_by_the_pa() {
        assert!(needs_pa_scope(&plan(
            json!({"steps": [{"catalog": "build"}]})
        )));
        assert!(needs_pa_scope(&plan(
            json!({"steps": [{"catalog": "produce"}], "touch": []})
        )));
        assert!(!needs_pa_scope(&plan(
            json!({"steps": [{"catalog": "build"}], "touch": ["src/a.rs"]})
        )));
        assert!(!needs_pa_scope(&plan(
            json!({"steps": [{"catalog": "understand"}]})
        )));
        let p = with_scope_step(&plan(json!({"steps": [{"catalog": "build"}]})), false);
        assert_eq!(
            p.steps
                .iter()
                .map(|s| (s.catalog.as_str(), s.id.as_str()))
                .collect::<Vec<_>>(),
            [("understand", "pa-scope"), ("build", "")]
        );
        assert!(p.steps[0]
            .instructions
            .as_deref()
            .unwrap()
            .contains("SCOPE {"));
        let u = with_scope_step(&plan(json!({"steps": [{"catalog": "produce"}]})), true);
        assert!(u.steps[0]
            .instructions
            .as_deref()
            .unwrap()
            .contains("RISK {"));
    }

    #[test]
    fn formatted_ratings_must_be_declarations_and_cannot_lower_another_score() {
        let read = |s: &str| parse_answer(&scope_lines_of(s), true, false);
        let low = r#"RISK {"score":28,"reasons":["internal"]}"#;
        let medium = r#"RISK {"score":55,"reasons":["shared"]}"#;
        let high = r#"RISK {"score":82,"reasons":["material"]}"#;
        for raw in [low, medium, high] {
            assert!(read(raw).is_ok());
            assert_eq!(
                read(&format!("Assessment\n\n---\n\n**{raw}** \r\n")),
                read(raw)
            );
            assert_eq!(read(&format!("~~~\ncode\n~~~\n**{raw}**")), read(raw));
        }
        let both = format!("{low}\n{high}");
        for gap in [" ", "  ", "\t", ""] {
            let rating = high.replace("RISK ", &format!("RISK{gap}"));
            assert_eq!(read(&format!("{low}\n**{rating}**")), read(&both));
        }
        assert_eq!(read(&format!("**{low}**\n{high}")), read(&both));
        for bad in [
            "null",
            "[]",
            "90",
            r#"[28,["text"]]"#,
            "{oops}",
            r#"{"score":101,"reasons":["x"]}"#,
        ] {
            assert!(read(&format!("{low}\n**RISK {bad}**")).is_err(), "{bad}");
            assert!(read(&format!("RISK {bad}\n{low}")).is_err(), "{bad}");
        }
        for bad in [
            format!("**{low}"),
            format!("**{low}** example"),
            format!("Example: **{low}**"),
            format!("    **{low}**"),
            format!("\t**{low}**"),
            format!("> **{low}**"),
            format!("> Example:\n**{low}**"),
            format!("~~~~\n~~~\n**{low}**"),
            format!("```md\n**{low}**\n```"),
            format!("```\n~~~\n**{low}**"),
        ] {
            assert!(read(&bad).is_err(), "{bad}");
        }
        assert_eq!(
            read(&format!("```\n{high}\n```\n**{low}**")),
            read(&format!("{high}\n{low}"))
        );
        assert!(scope_lines_of("**SCOPE {}**\n**RIGOR {}**").is_empty());
    }

    #[test]
    fn example_markers_cannot_promote_a_score_or_hide_a_higher_one() {
        let read = |s: &str| parse_answer(&scope_lines_of(s), true, false);
        let low = r#"RISK {"score":28,"reasons":["internal"]}"#;
        let high = r#"RISK {"score":82,"reasons":["material"]}"#;
        for marker in ["- ~~~", "2. ~~~", "1) - ~~~", "* >", "+ >"] {
            assert!(read(&format!("{marker}\n  **{low}**")).is_err(), "{marker}");
        }
        for gap in ["    ", "\t"] {
            assert!(read(&format!("~~~\n{gap}~~~\n**{low}**")).is_err());
            assert_eq!(
                read(&format!("{low}\n{gap}~~~\n**{high}**")),
                read(&format!("{low}\n{high}"))
            );
        }
        assert!(read(&format!("> Quote\n~~~\n\n**{low}**")).is_err());
        assert_eq!(
            read(&format!("{low}\n> Quote\n~~~\n~~~\n**{high}**")),
            read(&format!("{low}\n{high}"))
        );
        assert!(read(&format!("{low}\n**RISK[28,[\"text\"]]**")).is_err());
    }

    /// The grammar: a repo run's `SCOPE`, a repo-less run's `RISK`; merged so it only gets
    /// riskier; anything malformed is no answer.
    #[test]
    fn the_scope_grammar() {
        let out = "prose\n  SCOPE {\"touch\":[\"./docs/a.md\",\"src/b.rs\"]}\nSCOPE {\"touch\":[\"src/b.rs\",\"src/c.rs\"]}\nRISK {\"score\":5,\"reasons\":[\"x\"]}\n";
        let lines = scope_lines_of(out);
        assert_eq!(lines.lines().count(), 3);
        assert_eq!(
            parse_answer(&lines, false, false),
            Ok(Declared::Touch(vec![
                "docs/a.md".into(),
                "src/b.rs".into(),
                "src/c.rs".into()
            ]))
        );
        assert_eq!(
            parse_answer(&lines, true, false),
            Ok(Declared::Risk {
                score: 5,
                reasons: vec!["x".into()]
            })
        );
        let risk =
            "RISK {\"score\":20,\"reasons\":[\"a\"]}\nRISK {\"score\":45,\"reasons\":[\"b\"]}";
        assert_eq!(
            parse_answer(risk, true, false),
            Ok(Declared::Risk {
                score: 45,
                reasons: vec!["a".into(), "b".into()]
            })
        );
        for bad in [
            "",
            "SCOPED {\"touch\":[\"a\"]}",
            "SCOPE {\"touch\":[]}",
            "SCOPE {\"touch\":[\"/etc/passwd\"]}",
            "SCOPE {\"touch\":[\"../x.rs\"]}",
            "SCOPE {\"touch\":[\"a.rs\"], \"extra\": 1}",
            "SCOPE touch: a.rs",
            "SCOPE {\"touch\":[\"a.rs\"]}\nSCOPE {oops}",
        ] {
            assert!(parse_answer(bad, false, false).is_err(), "{bad:?}");
        }
        for bad in [
            "RISK {\"score\":101,\"reasons\":[\"a\"]}",
            "RISK {\"score\":-1,\"reasons\":[\"a\"]}",
            "RISK {\"score\":30,\"reasons\":[]}",
            "RISK {\"score\":30}",
            "SCOPE {\"touch\":[\"a.rs\"]}",
        ] {
            assert!(parse_answer(bad, true, false).is_err(), "{bad:?}");
        }
    }

    /// (core#2211) A prose line that merely starts with the word never decides the score.
    #[test]
    fn a_prose_scope_line_is_ignored_and_reported() {
        let prose = "SCOPE edits: `lib/a.mjs` (id check), `test/b.mjs`.";
        let json1 = "SCOPE {\"touch\":[\"lib/a.mjs\",\"test/b.mjs\"]}";
        let json2 = "SCOPE {\"touch\":[\"lib/c.mjs\"]}";
        let want = |v: &[&str]| Ok(Declared::Touch(v.iter().map(|s| s.to_string()).collect()));
        // prose first, JSON after (the e6-pg r2 shape, through the line filter)
        let out = format!("{prose}\n\n{json1}\nRIGOR {{\"atLeast\":null}}\n");
        assert_eq!(
            parse_answer(&scope_lines_of(&out), false, false),
            want(&["lib/a.mjs", "test/b.mjs"])
        );
        // JSON first, prose after
        assert_eq!(
            parse_answer(&format!("{json1}\n{prose}"), false, false),
            want(&["lib/a.mjs", "test/b.mjs"])
        );
        // JSON only
        assert_eq!(
            parse_answer(json1, false, false),
            want(&["lib/a.mjs", "test/b.mjs"])
        );
        // two JSON lines: merged (the documented union, only ever riskier), prose still ignored
        assert_eq!(
            parse_answer(&format!("{prose}\n{json1}\n{json2}"), false, false),
            want(&["lib/a.mjs", "test/b.mjs", "lib/c.mjs"])
        );
        // none, or prose only: no answer (high risk), and the reason names what was ignored
        assert!(parse_answer("", false, false).is_err());
        let e = parse_answer(prose, false, false).unwrap_err();
        assert!(e.contains("ignored 1 prose line"), "{e}");
        assert!(e.contains("SCOPE edits"), "{e}");
        let hold = ScopeHold {
            plan: plan(json!({"steps": [{"catalog": "produce"}]})),
            unbound: false,
            answer: Some(ScopeAnswer {
                ord: 1,
                attempt: 0,
                by: "a".into(),
                lines: prose.into(),
            }),
        };
        let (s, touch) = scope_score(&hold, None, None, true);
        assert_eq!(s.assessment.score, 100);
        assert_eq!(s.assessment.reasons[0], PA_DECLARED_NO_SCOPE);
        assert!(touch.is_none());
        // (R-B r1) valid JSON that is not an object is malformed, never prose: beside a valid
        // line it still fails closed, as before the prose rule.
        for bad in ["[\"secret/x.rs\"]", "\"x\"", "null", "12", "true"] {
            assert!(
                parse_answer(&format!("SCOPE {bad}\n{json1}"), false, false).is_err(),
                "{bad}"
            );
        }
        for bad in ["90", "\"high\"", "null", "[1]"] {
            let risk = "RISK {\"score\":5,\"reasons\":[\"x\"]}";
            assert!(
                parse_answer(&format!("RISK {bad}\n{risk}"), true, false).is_err(),
                "{bad}"
            );
            // while a RISK prose line is ignored
            assert!(parse_answer(&format!("RISK assessment: low\n{risk}"), true, false).is_ok());
        }
        // the echoed reason is bounded and clean
        let long: String = (0..10)
            .map(|i| format!("SCOPE `edits` {i} {}\u{7}\n", "y".repeat(300)))
            .collect();
        let e = parse_answer(&long, false, false).unwrap_err();
        assert!(e.contains("ignored 10 prose line(s)"), "{e}");
        assert!(!e.contains('`') && !e.contains('\u{7}'), "{e}");
        assert!(e.chars().count() < 340, "{}", e.chars().count());
        // a malformed JSON attempt is still malformed, even beside a valid line
        assert!(parse_answer(&format!("{json1}\nSCOPE {{oops}}"), false, false).is_err());
    }

    /// A missing or malformed answer fails closed at 100 with the reason; a repo-less rating
    /// raises the lowest-band baseline through the model part and can never lower it.
    /// (core#747) A one-seat roster DECIDES its PA-scoped plan — the refusal a single-seat
    /// `feature` run met lives in distribution, one layer down — and the decision names the
    /// degraded separation, so the gate and the facts say what a second seat would restore. A
    /// two-seat roster says nothing.
    #[test]
    fn a_one_seat_roster_decides_and_names_the_degraded_separation() {
        use crate::team::events::PATH_SCORED;
        let state = |roster: Vec<serde_json::Value>| TeamPlanState {
            rev: 1,
            accepted_rev: 1,
            roster,
            accepted: Some(super::super::AcceptedPlan {
                rev: 1,
                by: "engine".into(),
                band: "0-19".into(),
                high_risk: false,
                auto: true,
                steps: plan(json!({"steps": [{"catalog": "understand", "id": SCOPE_STEP_ID}]})),
                floor_override: None,
                proposal_id: "p-scope".into(),
                touch: Vec::new(),
                touch_truncated: false,
                touch_source: None,
                rules: Vec::new(),
            }),
            scope: Some(ScopeHold {
                plan: plan(json!({"steps": [{"catalog": "produce"}]})),
                unbound: true,
                answer: Some(ScopeAnswer {
                    ord: 1,
                    attempt: 0,
                    by: "a".into(),
                    lines: "RISK {\"score\":30,\"reasons\":[\"internal note\"]}".into(),
                }),
            }),
            ..TeamPlanState::default()
        };
        let scored_reasons = |d: &Decided| -> Vec<String> {
            d.events
                .iter()
                .filter(|e| e.event_type() == PATH_SCORED)
                .flat_map(|e| {
                    e.to_payload().unwrap()["reasons"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|r| r.as_str().unwrap().to_string())
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        let one = decide_scoped(
            "r1",
            &state(vec![json!({"key": "a"})]),
            "a",
            1,
            0,
            None,
            None,
            true,
            &HumanConfirm::None,
            &super::super::NoRules,
            0,
        )
        .expect("a one-seat roster decides its plan");
        assert!(
            !matches!(one.verdict, super::super::Verdict::Refused { .. }),
            "decided, not refused"
        );
        let reasons = scored_reasons(&one);
        assert!(
            reasons.iter().any(|r| r == &single_seat_reason("a")),
            "{reasons:?}"
        );
        assert!(
            single_seat_reason("a").contains("second signed-in seat"),
            "the reason names the remedy"
        );

        let two = decide_scoped(
            "r2",
            &state(vec![json!({"key": "a"}), json!({"key": "b"})]),
            "a",
            1,
            0,
            None,
            None,
            true,
            &HumanConfirm::None,
            &super::super::NoRules,
            0,
        )
        .unwrap();
        assert!(
            !scored_reasons(&two)
                .iter()
                .any(|r| r.starts_with("single-seat roster")),
            "two seats have something to separate"
        );
    }

    #[test]
    fn a_missing_answer_fails_closed_and_a_rating_only_raises() {
        let hold = |lines: Option<&str>, unbound: bool| ScopeHold {
            plan: plan(json!({"steps": [{"catalog": "produce"}]})),
            unbound,
            answer: lines.map(|l| ScopeAnswer {
                ord: 1,
                attempt: 0,
                by: "a".into(),
                lines: l.into(),
            }),
        };
        for h in [
            hold(None, false),
            hold(Some(""), false),
            hold(Some("SCOPE nope"), false),
            hold(None, true),
        ] {
            let (s, touch) = scope_score(&h, None, None, true);
            assert_eq!(s.assessment.score, 100);
            assert_eq!(s.assessment.reasons[0], PA_DECLARED_NO_SCOPE);
            assert!(touch.is_none());
        }
        let (s, _) = scope_score(
            &hold(
                Some("RISK {\"score\":45,\"reasons\":[\"client-facing RFP answer\"]}"),
                true,
            ),
            None,
            None,
            true,
        );
        assert_eq!(
            (s.assessment.deterministic, s.assessment.score),
            (0, 45),
            "the rating rides the model part over the lowest-band baseline"
        );
        assert_eq!(s.assessment.model.as_ref().map(|m| m.add), Some(45));
        // The rating can never take the score below the deterministic baseline.
        let lower = judged(30, 10, &["internal".into()]);
        assert_eq!((lower.assessment.score, lower.assessment.model), (30, None));
        // A repo run's docs-only touch set scores 0 with no graph (docs have no symbols).
        let (s, touch) = scope_score(
            &hold(Some("SCOPE {\"touch\":[\"docs/guide.md\"]}"), false),
            None,
            None,
            true,
        );
        assert_eq!(s.assessment.score, 0);
        assert_eq!(touch, Some(vec!["docs/guide.md".to_string()]));
        // (D9, rig run 1a22f803) A design doc and its HTML prototype under docs/ is docs-only too.
        let (s, _) = scope_score(
            &hold(
                Some(
                    "SCOPE {\"touch\":[\"docs/design/studio-redesign/spec.md\",\
                     \"docs/design/studio-redesign/prototype.html\"]}",
                ),
                false,
            ),
            None,
            None,
            true,
        );
        assert_eq!(s.assessment.score, 0, "{:?}", s.assessment.reasons);
        // A behavioural one with no graph fails closed as a user plan's declared touch does.
        let (s, _) = scope_score(
            &hold(Some("SCOPE {\"touch\":[\"src/auth/login.rs\"]}"), false),
            None,
            None,
            true,
        );
        assert_eq!(s.assessment.score, 100);
        assert_ne!(s.assessment.reasons[0], PA_DECLARED_NO_SCOPE);
        // (round 2, M1) With no diff re-score (an un-teamed run) a declared scope is never
        // corrected, so even a docs-only one fails closed — the touch set is still recorded.
        let (s, touch) = scope_score(
            &hold(Some("SCOPE {\"touch\":[\"docs/guide.md\"]}"), false),
            None,
            None,
            false,
        );
        assert_eq!(s.assessment.score, 100);
        assert_eq!(
            s.assessment.reasons,
            [PA_DECLARED_NO_SCOPE, NO_DIFF_RESCORE]
        );
        assert_eq!(touch, Some(vec!["docs/guide.md".to_string()]));
        // A repo-less rating has no diff to correct: it stands un-teamed.
        let (s, _) = scope_score(
            &hold(Some("RISK {\"score\":10,\"reasons\":[\"internal\"]}"), true),
            None,
            None,
            false,
        );
        assert_eq!(s.assessment.score, 10);
    }

    /// (core#649 option A) An empty scope is an answer only for a plan whose every creator step
    /// writes nothing: it scores 0 on a teamed run (the diff re-score measures what it did
    /// change), fails closed un-teamed like any declared scope, and stays no answer for a plan
    /// with a step that may write files.
    #[test]
    fn an_empty_scope_scores_as_no_touch_only_for_a_plan_that_writes_nothing() {
        let writes_nothing = plan(json!({"steps": [
            {"catalog": "understand"},
            {"catalog": "produce", "writes_nothing": true}
        ]}));
        let may_write = plan(json!({"steps": [{"catalog": "produce"}]}));
        let mixed = plan(json!({"steps": [
            {"catalog": "produce", "writes_nothing": true},
            {"catalog": "produce", "id": "docs"}
        ]}));
        assert!(writes_nothing.writes_nothing());
        assert!(!may_write.writes_nothing());
        assert!(!mixed.writes_nothing(), "every creator step must say so");
        // (codex r1) A `run` Tool step is an arbitrary command the diff re-score never measures.
        let with_run = plan(json!({"steps": [
            {"catalog": "produce", "writes_nothing": true},
            {"catalog": "run", "id": "mutate", "executor": {"type": "tool", "cmd": ["sh"]}}
        ]}));
        assert!(!with_run.writes_nothing());
        assert!(!plan(json!({"steps": [{"catalog": "understand"}]})).writes_nothing());

        let empty = "SCOPE {\"touch\":[]}";
        assert_eq!(
            parse_answer(empty, false, true),
            Ok(Declared::Touch(vec![]))
        );
        assert!(parse_answer(empty, false, false).is_err());
        // A non-empty answer still scores as declared on a plan that writes nothing.
        assert_eq!(
            parse_answer("SCOPE {\"touch\":[\"docs/a.md\"]}", false, true),
            Ok(Declared::Touch(vec!["docs/a.md".into()]))
        );

        let hold = |plan: PlanSteps| ScopeHold {
            plan,
            unbound: false,
            answer: Some(ScopeAnswer {
                ord: 1,
                attempt: 0,
                by: "a".into(),
                lines: empty.into(),
            }),
        };
        let (s, touch) = scope_score(&hold(writes_nothing.clone()), None, None, true);
        assert_eq!(s.assessment.score, 0, "{:?}", s.assessment.reasons);
        assert_eq!(s.assessment.reasons, [SCOPED_NOTHING]);
        assert!(!s.destructive);
        assert_eq!(touch, Some(vec![]));
        let (s, _) = scope_score(&hold(writes_nothing.clone()), None, None, false);
        assert_eq!(
            s.assessment.reasons,
            [PA_DECLARED_NO_SCOPE, NO_DIFF_RESCORE]
        );
        for p in [may_write, mixed] {
            let (s, touch) = scope_score(&hold(p), None, None, true);
            assert_eq!(s.assessment.score, 100);
            assert_eq!(s.assessment.reasons[0], PA_DECLARED_NO_SCOPE);
            assert!(touch.is_none());
        }

        let step = scope_step(&writes_nothing, false);
        assert!(step
            .instructions
            .as_deref()
            .unwrap()
            .contains("SCOPE {\"touch\":[]}"));
        let step = scope_step(&plan(json!({"steps": [{"catalog": "produce"}]})), false);
        assert!(!step.instructions.as_deref().unwrap().contains("[]}"));
    }
}
