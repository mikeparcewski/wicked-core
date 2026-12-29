//! The saved outputs that matter to one check. A prompt can also contain incidental
//! cross-seat carry, previous verdicts and operator notes. Those do not create edges.
use super::{pipeline, GraphRead, WorkUnit};
use crate::domain::{StageKind, UnitStatus};
use crate::workflow::{PhaseRole, StepOwner};
use std::collections::{BTreeMap, BTreeSet};

/// The producing attempt is normally the last dispatch. A counted team step
/// preserves the member's resolution while a later attempt records the lead's
/// decision. Never substitute a historical attempt on an ordinary retry.
pub(crate) fn producer_attempt(unit: &WorkUnit) -> Option<u32> {
    let latest = unit.last_attempt?;
    let Some(member) = &unit.member_step else {
        return (!(unit.team_run && unit.owner == StepOwner::Team && unit.tool_cmd.is_none()))
            .then_some(latest);
    };
    if member.reviewing.is_some() {
        return None;
    }
    if member.replanned {
        return (!member.counted).then_some(latest);
    }
    // The lead, a council, or a person can count the member's result. The
    // gate receipt pins the producing turn even if the lead returned no line.
    let attempt = unit.assurance.as_ref()?.attempt;
    if !unit.team_run
        || unit.owner != StepOwner::Team
        || !member.counted
        || unit.status != UnitStatus::Done
        || unit.assigned_cli.as_ref() != Some(&member.member)
        || member.member.trim().is_empty()
        || attempt >= latest
    {
        return None;
    }
    if let Some(review) = member.reviews.last() {
        if review.step_id != unit.phase_id()? || review.reviewed_attempt != attempt {
            return None;
        }
    }
    Some(attempt)
}

pub(crate) struct Input<'a> {
    pub(crate) unit: &'a WorkUnit,
    /// A required output as distinct from a conservative tree-author exclusion.
    pub(crate) required_input: bool,
    /// The specific result this review can cover without a matching tree.
    pub(crate) target: bool,
}

impl Input<'_> {
    /// Keep prior checks in the record (and in the subject digest). Merely
    /// reporting a test or giving a review does not write its successor.
    /// Actual edits and recorded producers still take precedence over a role.
    pub(crate) fn contributes_to_work(&self) -> bool {
        let u = self.unit;
        let check = matches!(
            (u.stage, u.role),
            (StageKind::Review | StageKind::Test, PhaseRole::Evaluator)
                | (StageKind::Test, PhaseRole::Neutral)
        );
        self.target
            || !check
            || report(u)
            || pipeline::authors_work(u)
            || u.executes_code
            || !u.gathered_by.is_empty()
            || !u.authored_by.is_empty()
            || !u.authored_binaries.is_empty()
            || u.worktree_mutation.as_ref().is_some_and(|m| !m.restored)
            || u.review_edits
                .iter()
                .any(|edit| edit.accepted || edit.pending)
    }

    /// A clean, accepted read that `seat` made as a team member: context for work that
    /// SOMEONE ELSE, the lead, then produced and that is judged now (DES-TEAMING-002 §8.8).
    /// It stays an input, a contribution and part of the subject digest. Ask this only for
    /// the identity of a reviewer or judge, never in place of [`Self::contributes_to_work`].
    ///
    /// `checker` is the step whose gate asks: a review or test of an earlier writer, or, for
    /// a judge, the writing step itself. Whatever is not shown here keeps the exclusion.
    pub(crate) fn own_clean_context(
        &self,
        units: &[WorkUnit],
        checker: &WorkUnit,
        seat: &str,
    ) -> bool {
        use wicked_apps_core::spawn::seat_id::family;
        let u = self.unit;
        let target = target(units, checker);
        // A separate checker that names the read, or runs the read's own skill, goes over
        // the findings themselves.
        let rechecks_findings = target.is_some()
            && (checker
                .depends_on
                .iter()
                .any(|d| Some(d.as_str()) == u.phase_id())
                || (u.skill_ref.is_some() && u.skill_ref == checker.skill_ref));
        let judged = match target {
            Some(ord) => units.iter().find(|w| w.ord == ord),
            None => Some(checker),
        };
        self.required_input
            && !self.target
            && !rechecks_findings
            && u.rubric.is_none()
            && !crate::rubric::excludes_gatherers(checker.rubric.as_deref())
            // The member's own read, accepted by the LEAD, and not taken over by the lead. A
            // person or a council can count a step the lead refused: `counted` alone is not it.
            && u.team_run
            && pipeline::is_member_read_step(u)
            && pipeline::is_guarded_read_step(u)
            && u.assigned_cli.as_deref() == Some(seat)
            && u.member_step
                .as_ref()
                .is_some_and(|m| {
                    m.member == seat
                        && m.counted
                        && !m.replanned
                        && m.reviews.last().is_some_and(|r| {
                            r.verdict == crate::team::events::StepVerdict::Accepted
                                && Some(r.reviewed_attempt) == producer_attempt(u)
                                && r.held.is_none()
                                && r.dispute.is_none()
                        })
                })
            && u.status == UnitStatus::Done
            // It left no edit and no author. An unmeasured tree is not a change.
            && u.authored_by.is_empty()
            && u.authored_binaries.is_empty()
            && u.worktree_mutation.is_none()
            && u.review_edits.is_empty()
            && u.assurance.as_ref().is_some_and(|r| {
                r.tree_changed != Some(true)
                    && match (&r.tree, &u.worktree_baseline) {
                        (Some(tree), Some(base)) => tree == &base.tree,
                        _ => true,
                    }
            })
            // What is judged is the lead's own later work: a real creator's build step (`build`
            // or `produce`), by another agent. The read's addresses are left out as a whole, the
            // lead's among them, so the work has to bring its own.
            && judged.is_some_and(|w| {
                w.ord > u.ord
                    && (w.stage, w.role) == (StageKind::Build, PhaseRole::Creator)
                    && w.owner == StepOwner::Pa
                    && w.tool_cmd.is_none()
                    && !crate::rubric::excludes_gatherers(w.rubric.as_deref())
                    // A capture report is made of the findings it captures.
                    && !w.requires_capture_report
                    && pipeline::authors_work(w)
                    && producer_attempt(w).is_some()
                    && (u.observed_providers.is_empty() || !w.observed_providers.is_empty())
                    && w.assigned_cli
                        .as_deref()
                        .is_some_and(|a| family(a) != family(seat))
            })
    }

    /// The producer's own turn and digest of the saved resolution, with no
    /// transcript in the result. Only these checked rows can support credit.
    pub(crate) fn saved(&self, store: &dyn GraphRead) -> Option<(u32, [u8; 32])> {
        if self.unit.status != UnitStatus::Done {
            return None;
        }
        let attempt = producer_attempt(self.unit)?;
        Some((attempt, super::review::saved_at(store, self.unit, attempt)?))
    }
}

fn report(u: &WorkUnit) -> bool {
    pipeline::is_report_gatherer(u)
        || (u.tool_cmd.is_none() && crate::rubric::excludes_gatherers(u.rubric.as_deref()))
}

/// Keep the existing send-back relation. In a read-only workflow a final
/// answer or cited report can be the very thing evaluated without being a
/// writable step. Never walk past an intervening answer to find one.
pub(crate) fn target(units: &[WorkUnit], checker: &WorkUnit) -> Option<u32> {
    if checker.role != PhaseRole::Evaluator && checker.qe_review.is_none() {
        return None;
    }
    if let Some(u) = pipeline::send_back_target(units, checker) {
        return u.tool_cmd.is_none().then_some(u.ord);
    }
    if checker.role != PhaseRole::Evaluator || checker.tool_cmd.is_some() {
        return None;
    }
    let last = units
        .iter()
        .filter(|u| u.ord < checker.ord)
        .max_by_key(|u| u.ord)?;
    let answer = checker.team_run
        && checker.catalog.as_deref() == Some("critique")
        && checker.rubric.is_none()
        && last.role == PhaseRole::Neutral
        && pipeline::is_report_gatherer(last);
    let cited = crate::rubric::excludes_gatherers(checker.rubric.as_deref()) && report(last);
    let named = last.phase_id().is_some_and(|id| {
        id != crate::plan_gate::SCOPE_STEP_ID
            && last.tool_cmd.is_none()
            && last.role == PhaseRole::Neutral
            && pipeline::is_read_step(last)
            && checker.depends_on.iter().any(|dep| dep == id)
    });
    (answer || cited || named).then_some(last.ord)
}

/// Edges point only to earlier phases. Walk backwards once to include named
/// inputs of the accepted work, in addition to the engine's author rules.
/// Missing or ambiguous references cannot establish a review.
pub(crate) fn select<'a>(units: &'a [WorkUnit], checker: &'a WorkUnit) -> Option<Vec<Input<'a>>> {
    let mut phases = BTreeMap::new();
    let mut prior = BTreeMap::new();
    for u in units.iter().filter(|u| u.ord < checker.ord) {
        if u.session_id != checker.session_id || prior.insert(u.ord, u).is_some() {
            return None;
        }
        if let Some(id) = u.phase_id() {
            if phases.insert(id, u).is_some() {
                return None;
            }
        }
    }
    let target = target(units, checker);
    let cited = crate::rubric::excludes_gatherers(checker.rubric.as_deref());
    let mut required = BTreeSet::new();
    let mut selected = Vec::new();
    for u in std::iter::once(checker).chain(prior.into_values().rev()) {
        if u.ord != checker.ord {
            let target = target == Some(u.ord);
            let required_input = target || required.contains(&u.ord) || (cited && report(u));
            if !required_input && !pipeline::authors_work(u) {
                continue;
            }
            selected.push(Input {
                unit: u,
                required_input,
                target,
            });
            // Retain other writers when ruling out a reviewer. Their separate
            // dependencies do not become part of this review's required work.
            if !required_input {
                continue;
            }
        }
        let stand_in = crate::execute_wrapped::is_stand_in_unit(u);
        for dep in &u.depends_on {
            let parent = *phases.get(dep.as_str())?;
            if parent.ord >= u.ord {
                return None;
            }
            if parent.tool_cmd.is_some() || dep == crate::plan_gate::SCOPE_STEP_ID {
                continue;
            }
            if stand_in
                && (parent.role == PhaseRole::Evaluator
                    || matches!(parent.stage, StageKind::Review | StageKind::Test))
            {
                continue;
            }
            required.insert(parent.ord);
        }
    }
    selected.reverse();
    Some(selected)
}
