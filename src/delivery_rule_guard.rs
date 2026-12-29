//! Refresh current rules for the exact change the delivery worker will send.
//! Only rule_check evaluates the rules. This adapter reconstructs the inputs
//! and refuses permission when a result or the policy baseline is missing.
use super::*;
use crate::deliver_lift::{LiftClearance, LiftRefusal};
use crate::delivery_rules::{rules_at_delivery, JudgedOn};
use crate::rule_check::{self as rules, RuleCheckReport, RuleStatus};
use std::path::Path;
use wicked_governance::{ConformanceRule, MatchStatus};

fn unreadable(why: &str) -> Box<RuleCheckReport> {
    Box::new(RuleCheckReport {
        note: Some(why.into()),
        ..Default::default()
    })
}

fn check_coverage(
    plan: &crate::delivery_rules::RulesAtDelivery,
    result: Option<RuleCheckReport>,
) -> Result<Option<RuleCheckReport>, Box<RuleCheckReport>> {
    if let Some(report) = &result {
        // A missing judge also leaves a note when only process checks went unanswered.
        // Keep those rows visible. All other notes, holds and denials still stop delivery.
        let advisory_gap = report
            .rows
            .iter()
            .any(|r| r.reported_only() && r.status == RuleStatus::Unchecked);
        if (report.note.is_some() && !advisory_gap)
            || report.hold().is_some()
            || report.denial().is_some()
        {
            return Err(Box::new(result.unwrap()));
        }
    }
    for rule in &plan.rules {
        if rule.applies == MatchStatus::NotApplicable || rule.judged_on != JudgedOn::Change {
            continue;
        }
        let mut matches = result.iter().flat_map(|r| &r.rows).filter(|row| {
            row.rule_id == rule.id && row.rule_key == rule.key && row.status != RuleStatus::Deferred
        });
        if matches.next().is_none() || matches.next().is_some() {
            return Err(unreadable(&format!(
                "Rule {} requires a current result for this change. Review this version before delivery.", rule.id
            )));
        }
    }
    Ok(result)
}

type Refreshed = (Option<RuleCheckReport>, Vec<ConformanceRule>);

/// Missing, changed and previously judged rules all use the same evaluation
/// path. Its evidence keys preserve valid decisions and expire stale ones.
fn refresh(
    ctx: &mut DeliveryRuleCtx,
    input: &StepInput,
    clearance: &LiftClearance,
    stop: Option<crate::repo_checks::FloorStop>,
) -> Result<Refreshed, Box<RuleCheckReport>> {
    let read = || {
        rules::rules_in_force(&ctx.db_path, ctx.project.as_deref())
            .map_err(|_| unreadable("Could not read the current steering rules."))
    };
    let in_force = read()?;
    if in_force.is_empty() {
        ctx.deferred.clear();
        return Ok((None, in_force));
    }
    let data = wicked_apps_core::open_store_ro(Some(&ctx.db_path))
        .map_err(|_| unreadable("Could not open the job record."))?;
    let job = crate::domain::get_session(&data, &ctx.run_id)
        .ok()
        .flatten()
        .ok_or_else(|| unreadable("Could not read the current job."))?;
    let units = crate::domain::review_units(&data, &ctx.run_id)
        .map_err(|_| unreadable("Could not read the job steps."))?;
    if input.run_id != ctx.run_id
        || job.project_id != ctx.project
        || job.repo_ref != ctx.repo
        || job.attempt != input.attempt
        || job.unit_ix != input.unit_ix
        || units.get(job.unit_ix).is_none_or(|u| u.id != input.unit.id)
        || input.governance.as_ref().is_none_or(|g| {
            g.db_path != ctx.db_path || g.project_id != ctx.project || g.repo_id != ctx.repo
        })
    {
        return Err(unreadable("Job or project changed during delivery."));
    }
    let snapshot = &clearance.snapshot;
    let base = clearance.verified_base.as_deref().unwrap_or(&ctx.base);
    let binding = crate::assurance::bom::decisions::PreSend::for_job(
        &job,
        &units,
        &snapshot.tree,
        &snapshot.head,
        base,
    )
    .map_err(|_| unreadable("Could not identify the subject of this delivery."))?;
    // Delivery-only rules are deferred before the command. Their own skips
    // have no change carry key. Never apply a pre-send skip to a PR-text check.
    ctx.skips.retain(|s| s.carry_key.is_none());
    let standing = crate::assurance::bom::decisions::standing(
        &data,
        &job,
        &units,
        &snapshot.tree,
        &snapshot.head,
        base,
    )
    .map_err(|_| unreadable("Could not verify the recorded rule decisions."))?;
    drop(data);
    let root = input
        .workdir
        .as_deref()
        .ok_or_else(|| unreadable("Missing working directory."))?;
    let git = snapshot
        .git_dir
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(Path::new)
        .ok_or_else(|| unreadable("Could not verify the repository."))?;
    let change = rules::worktree_diff(root, Some(git), base)
        .map_err(|_| unreadable("Could not read the change against the delivery base."))?;
    if change.tree.as_deref() != Some(snapshot.tree.as_str()) {
        return Err(unreadable(
            "The work changed before the steering rules could be checked.",
        ));
    }
    let steps = rules::steps_of(&units);
    let fit = crate::steering_packs::RunFit {
        preset: launch_preset(&ctx.db_path, &ctx.run_id),
        builds_mcp_server: crate::steering_packs::builds_mcp_server(
            root,
            &change.paths,
            &change.diff,
        ),
    };
    let facts = rules::job_facts(&steps, ctx.project.as_deref(), ctx.repo.as_deref(), &change);
    let rows = units
        .iter()
        .filter(|u| u.ord < input.unit.ord)
        .flat_map(|u| {
            u.rule_check
                .iter()
                .flat_map(|r| &r.rows)
                .map(move |r| (u.ord, r))
        })
        .collect::<Vec<_>>();
    let plan = rules_at_delivery(&in_force, &fit, &facts, &rows, true);
    ctx.deferred = plan
        .rules
        .iter()
        .filter(|r| r.judged_on == JudgedOn::PullRequestText && r.needs_check())
        .map(|r| r.id.clone())
        .collect();
    let mut result = None;
    if plan
        .rules
        .iter()
        .any(|r| r.applies != MatchStatus::NotApplicable && r.judged_on == JudgedOn::Change)
    {
        let mut request = input.clone();
        let u = &mut request.unit;
        u.worktree_baseline = Some(snapshot.clone());
        u.run_base_commit = Some(base.to_string());
        u.rule_steps = steps;
        u.rule_instructions = Some(crate::actor::rule_instructions_words(
            &job.problem,
            &job.intent_amendments,
            &units,
        ));
        u.rule_deliver_tokens = rules::deliver_tokens_of(&units);
        // Delivery checks the BOM's attested answers, never an unbound skip list.
        u.rule_carried_skips.clear();
        binding.select(u);
        u.rule_settled = rows
            .iter()
            .filter(|(_, r)| {
                r.origin == Some(rules::RuleOrigin::Council)
                    && matches!(
                        r.status,
                        RuleStatus::Kept | RuleStatus::Broken | RuleStatus::NotApplicable
                    )
            })
            .map(|(_, r)| (*r).clone())
            .collect();
        let floor = clearance.checks.as_ref().or_else(|| {
            units
                .iter()
                .rev()
                .filter(|step| step.ord < input.unit.ord)
                .filter_map(|step| step.repo_checks.as_ref())
                .find(|checks| checks.tree.as_deref() == Some(snapshot.tree.as_str()))
        });
        let offered = delivery_judge_binding(ctx);
        let prior_same = u.rule_check.as_ref().is_some_and(|r| {
            units[job.unit_ix].rule_check.as_ref() == Some(r) && binding.matches(r)
        });
        result = run_rule_check_with(
            &request,
            &ctx.creators,
            ctx.creator_bins.as_deref(),
            &ctx.pool,
            &ctx.registry,
            floor,
            ctx.runner.as_ref(),
            &|_| {},
            None,
            stop,
            offered.as_ref().map(|(b, _)| b),
            Some(DeliveryFacts {
                run: &job,
                prior_same,
                change,
                standing: &standing,
                subject: binding.subject(),
            }),
        );
    }
    let current: Vec<ConformanceRule> = read()?;
    if current != in_force {
        return Err(unreadable(
            "The steering rules changed during the check. Check this version again.",
        ));
    }
    if let Some(r) = result.as_mut() {
        binding
            .stamp(r)
            .map_err(|_| unreadable("Could not bind the rule decision to the work."))?;
    }
    let report = check_coverage(&plan, result).inspect_err(|held| {
        ctx.held_rules = crate::assurance::bom::decisions::HeldRules::capture(
            &job,
            &units,
            (&snapshot.tree, &snapshot.head, base),
            held,
            &standing,
        );
    })?;
    Ok((report, in_force))
}

fn refuse(
    held: RuleCheckReport,
    record: &mut Option<RuleCheckReport>,
    stopped: &mut bool,
) -> LiftRefusal {
    let why = held
        .denial()
        .or_else(|| held.hold())
        .map(|d| d.reason)
        .or_else(|| held.note.clone())
        .unwrap_or_else(|| held.summary());
    *record = Some(held);
    *stopped = true;
    format!("deliver: steering checks need attention. {why} Nothing was pushed.").into()
}

fn unchanged(
    checked: &[ConformanceRule],
    current: anyhow::Result<Vec<ConformanceRule>>,
) -> Result<(), Box<RuleCheckReport>> {
    let current = current
        .map_err(|_| unreadable("Could not confirm the current steering rules before delivery."))?;
    if current != checked {
        return Err(unreadable(
            "The steering rules changed during delivery review. Check this version again.",
        ));
    }
    Ok(())
}

/// The returned check runs after the actor answers. Keep even an empty
/// baseline and read the same project once, without asking a judge again.
pub(crate) fn before<'a>(
    ctx: Option<&'a mut DeliveryRuleCtx>,
    input: &StepInput,
    clearance: &LiftClearance,
    stop: Option<crate::repo_checks::FloorStop>,
    record: &'a mut Option<RuleCheckReport>,
    stopped: &'a mut bool,
) -> Result<impl FnOnce() -> Result<(), LiftRefusal> + 'a, LiftRefusal> {
    let snapshot = if let Some(ctx) = ctx {
        let (receipt, checked) =
            refresh(ctx, input, clearance, stop).map_err(|held| refuse(*held, record, stopped))?;
        *record = receipt;
        Some((ctx, checked))
    } else {
        None
    };
    Ok(move || {
        if let Some((ctx, checked)) = snapshot {
            let current = rules::rules_in_force(&ctx.db_path, ctx.project.as_deref());
            unchanged(&checked, current).map_err(|held| refuse(*held, record, stopped))?;
        }
        Ok(())
    })
}

pub(crate) fn combine(
    before: Option<RuleCheckReport>,
    after: Option<RuleCheckReport>,
) -> Option<RuleCheckReport> {
    let Some(mut before) = before else {
        return after;
    };
    before.rows.retain(|r| r.status != RuleStatus::Deferred);
    if let Some(after) = after {
        // A missing post-delivery record is still a hold, even if every
        // row checked before the command was positive.
        if after.rows.is_empty() && after.note.is_some() {
            return Some(after);
        }
        before
            .rows
            .retain(|a| !after.rows.iter().any(|b| b.rule_id == a.rule_id));
        before.rows.extend(after.rows);
        before.calls = before.calls.saturating_add(after.calls);
        before.waves = before.waves.saturating_add(after.waves);
        before.elapsed_ms = before.elapsed_ms.saturating_add(after.elapsed_ms);
        before.batch_size = before.batch_size.max(after.batch_size);
        before.parallel = before.parallel.max(after.parallel);
        before.councils = before.councils.saturating_add(after.councils);
        before.refused.extend(after.refused);
        for seat in after.seats {
            if !before.seats.contains(&seat) {
                before.seats.push(seat);
            }
        }
        before.note = after.note.or(before.note);
    }
    Some(before)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery_rules::{DeliveryRule, RulesAtDelivery, Standing};

    fn plan() -> RulesAtDelivery {
        RulesAtDelivery {
            rules: vec![DeliveryRule {
                id: "alpha".into(),
                key: "current".into(),
                applies: MatchStatus::MayApply,
                why: vec![],
                judged_on: JudgedOn::Change,
                standing: Standing::New,
            }],
            ..Default::default()
        }
    }

    fn record(status: RuleStatus) -> RuleCheckReport {
        RuleCheckReport {
            rows: vec![rules::RuleVerdict {
                rule_id: "alpha".into(),
                rule_key: "current".into(),
                status,
                how: rules::RuleHow::Judge,
                evidence_key: Some("checked".into()),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn final_read_holds_a_new_removed_edited_or_unreadable_policy() {
        let rule = |statement: &str| ConformanceRule {
            id: "alpha".into(),
            statement: statement.into(),
            ..Default::default()
        };
        let old = [rule("first")];
        assert!(unchanged(&[], Ok(vec![])).is_ok());
        assert!(unchanged(&old, Ok(vec![rule("first")])).is_ok());
        assert!(unchanged(&[], Ok(vec![rule("first")])).is_err());
        assert!(unchanged(&old, Ok(vec![])).is_err());
        for now in [
            Ok(vec![rule("revised")]),
            Err(anyhow::anyhow!("private store detail")),
        ] {
            let mut receipt = Some(record(RuleStatus::Kept));
            let mut stopped = false;
            let held = unchanged(&old, now).unwrap_err();
            let reason = refuse(*held, &mut receipt, &mut stopped);
            assert!(stopped && reason.contains("Nothing was pushed"));
            assert!(!reason.contains("private store detail"));
            let receipt = receipt.unwrap();
            assert!(receipt.rows.is_empty() && receipt.note.is_some());
        }
    }

    #[test]
    fn a_current_rule_needs_one_usable_current_answer() {
        assert!(check_coverage(&plan(), None).is_err());
        for invalid in [
            RuleStatus::Deferred,
            RuleStatus::Unchecked,
            RuleStatus::Broken,
        ] {
            assert!(check_coverage(&plan(), Some(record(invalid))).is_err());
        }
        let mut r = record(RuleStatus::Kept);
        assert!(check_coverage(&plan(), Some(r.clone())).is_ok());
        r.rows.push(r.rows[0].clone());
        assert!(check_coverage(&plan(), Some(r.clone())).is_err());
        r.rows.pop();
        r.rows[0].rule_key = "retired".into();
        assert!(check_coverage(&plan(), Some(r)).is_err());
        let mut text = plan();
        text.rules[0].judged_on = JudgedOn::PullRequestText;
        assert!(check_coverage(&text, None).is_ok());
        let mut unrelated = plan();
        unrelated.rules[0].applies = MatchStatus::NotApplicable;
        assert!(check_coverage(&unrelated, None).is_ok());
    }

    #[test]
    fn process_note_preserves_the_advisory_and_never_clears_a_required_hold() {
        let mut p = plan();
        let mut process = p.rules[0].clone();
        process.id = "process".into();
        p.rules.push(process);
        let mut r = record(RuleStatus::Skipped);
        let mut advisory = record(RuleStatus::Unchecked).rows.remove(0);
        advisory.rule_id = "process".into();
        advisory.blocking = Some(false);
        advisory.party = Some("engine".into());
        advisory.reason = "no judge seat".into();
        r.note = Some(advisory.reason.clone());
        r.rows.push(advisory);
        let kept = check_coverage(&p, Some(r.clone())).unwrap().unwrap();
        assert_eq!(kept.note, r.note);
        assert_eq!(kept.rows[0].status, RuleStatus::Skipped);
        assert_eq!(kept.rows[1].status, RuleStatus::Unchecked);
        for status in [
            RuleStatus::Unchecked,
            RuleStatus::Broken,
            RuleStatus::Waived,
            RuleStatus::Disputed,
            RuleStatus::Deferred,
        ] {
            r.rows[0].status = status;
            assert!(check_coverage(&p, Some(r.clone())).is_err());
        }
        r.rows.remove(0);
        assert!(check_coverage(&p, Some(r)).is_err());
    }

    #[test]
    fn unreadable_report_or_unexplained_note_still_holds() {
        let missing = *unreadable("could not read the diff");
        assert!(check_coverage(&RulesAtDelivery::default(), Some(missing)).is_err());
        let mut r = record(RuleStatus::Kept);
        r.note = Some("incomplete report".into());
        assert!(check_coverage(&plan(), Some(r)).is_err());
    }

    #[test]
    fn preflight_cannot_hide_an_unreadable_or_broken_publication_check() {
        let before = record(RuleStatus::Kept);
        let after = *unreadable("No text was returned");
        let held = combine(Some(before.clone()), Some(after)).unwrap();
        assert!(held.hold().is_some());
        let mut broken = record(RuleStatus::Broken);
        broken.rows[0].rule_id = "publication".into();
        let full = combine(Some(before), Some(broken)).unwrap();
        assert_eq!(full.rows.len(), 2);
        assert!(full.denial().is_some());
    }
}
