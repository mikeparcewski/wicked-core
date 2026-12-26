//! (core#1543) The observation flags at dispatch: `arm_observation`, and the PA's review of a
//! member's step (DES-002 §8.8), which is a dispatch with no fold behind it.
//!
//! The unit's state is driven through the same transitions the engine makes: a dispatch calls
//! [`arm_observation`]; the member attempt's fold is `pipeline::apply_and_finish_unit`'s first
//! block (`pipeline.rs`, "What this attempt's own launch was observed calling joins the unit's
//! record"), mirrored by [`fold`] below; the PA's review never folds (`pipeline.rs`: a review
//! goes to `team_gate::apply_review` and returns); a counted step changes no observation flag
//! (`team_gate::accept_member_step`); a rework clears `reviewing` before it re-dispatches the
//! member (`team_gate::rework_member_step`); `team_gate::enter_review` sets `reviewing` before the
//! review dispatch.

use super::arm_observation;
use crate::domain::{MemberStepState, WorkUnit};

fn member_unit() -> WorkUnit {
    let mut u = WorkUnit::pending("run-obs:2", "run-obs", 2, "triage");
    u.assigned_cli = Some("codex".into());
    u.team_run = true;
    u.owner = crate::workflow::StepOwner::Team;
    u.member_step = Some(MemberStepState {
        member: "codex".into(),
        ..Default::default()
    });
    u
}

/// The engine's dispatch: what `dispatch_unit_with` does to the flags, then stamps the attempt.
fn dispatch(u: &mut WorkUnit, attempt: u32) {
    let previously_dispatched = u.last_attempt.is_some();
    arm_observation(u, previously_dispatched);
    u.last_attempt = Some(attempt);
}

/// The fold of a worker attempt (`pipeline::apply_and_finish_unit`, core#1543 block).
fn fold(u: &mut WorkUnit, observed: Option<Vec<String>>) {
    if u.tool_cmd.is_none() && u.observation_pending {
        match &observed {
            Some(ps) => {
                for p in ps {
                    if !u.observed_providers.contains(p) {
                        u.observed_providers.push(p.clone());
                    }
                }
            }
            None => u.providers_unobserved = true,
        }
        u.observation_pending = false;
    }
}

/// `team_gate::enter_review`: the member's work passed its gate; the unit's next dispatch is the
/// PA's review of it.
fn enter_review(u: &mut WorkUnit, member_attempt: u32) {
    u.member_step.as_mut().unwrap().reviewing = Some(member_attempt);
}

const OPENAI: &str = "api.openai.com:443";

/// The worker attempt, folded, then the PA's review dispatched: the leak this fixes.
fn reviewed_member() -> WorkUnit {
    let mut u = member_unit();
    dispatch(&mut u, 0);
    assert!(u.observation_pending, "a worker dispatch arms the flag");
    fold(&mut u, Some(vec![OPENAI.into()]));
    assert!(!u.observation_pending);
    enter_review(&mut u, 0);
    dispatch(&mut u, 1);
    u
}

/// ACCEPT: the PA accepts the review. The review dispatch armed nothing, nothing folds it, and the
/// counted step leaves the member's provider record as it was.
#[test]
fn an_accepted_pa_review_leaves_no_pending_observation() {
    let mut u = reviewed_member();
    assert!(
        super::team_gate::is_review(&u),
        "the second dispatch is the PA's review"
    );
    // accept_member_step: reviewing cleared, counted; no observation flag touched.
    let ms = u.member_step.as_mut().unwrap();
    ms.reviewing = None;
    ms.counted = true;
    assert!(
        !u.observation_pending,
        "the review armed no fold that never comes"
    );
    assert!(!u.providers_unobserved);
    assert_eq!(u.observed_providers, vec![OPENAI.to_string()]);
}

/// REJECT: the PA rejects and the member is re-dispatched. Its history is not marked unknown by a
/// review that was never going to fold; its own dispatch arms again.
#[test]
fn a_rejected_pa_review_does_not_make_the_members_rework_unobserved() {
    let mut u = reviewed_member();
    // rework_member_step: back to the member (reviewing cleared), then dispatch.
    u.member_step.as_mut().unwrap().reviewing = None;
    dispatch(&mut u, 2);
    assert!(
        !u.providers_unobserved,
        "the member's provider history was observed and stays known"
    );
    assert!(
        u.observation_pending,
        "the member's rework dispatch is armed"
    );
    assert_eq!(u.observed_providers, vec![OPENAI.to_string()]);
    fold(&mut u, Some(vec!["api.anthropic.com:443".into()]));
    assert!(!u.observation_pending);
    assert!(!u.providers_unobserved);
    assert_eq!(u.observed_providers.len(), 2);
}

/// The review's providers are never folded into the unit: the member's record is the work's.
#[test]
fn the_pa_reviews_providers_never_join_the_unit() {
    let mut u = reviewed_member();
    // A (hypothetical) stray fold with the review's evidence changes nothing: the flag is down.
    fold(&mut u, Some(vec!["api.anthropic.com:443".into()]));
    assert_eq!(u.observed_providers, vec![OPENAI.to_string()]);
}

/// NEGATIVE CONTROL: a worker attempt whose observation never folded (it died) is still unknown
/// at the unit's next dispatch.
#[test]
fn a_worker_that_died_before_its_fold_still_makes_the_next_dispatch_unobserved() {
    let mut u = member_unit();
    dispatch(&mut u, 0);
    assert!(u.observation_pending);
    // no fold: the worker died.
    dispatch(&mut u, 1);
    assert!(
        u.providers_unobserved,
        "an unfolded worker launch's providers are unknown"
    );
    assert!(u.observation_pending, "the new worker dispatch is armed");
}

/// NEGATIVE CONTROL: the same death, with the next dispatch being the PA's review: the review does
/// not hide it. The unobserved mark is set by the check that runs before the arm.
#[test]
fn a_worker_that_died_before_its_fold_is_not_hidden_by_a_review_dispatch() {
    let mut u = member_unit();
    dispatch(&mut u, 0);
    // no fold; the unit is somehow handed to review anyway (a restart redrive).
    enter_review(&mut u, 0);
    dispatch(&mut u, 1);
    assert!(u.providers_unobserved);
}

/// NEGATIVE CONTROL: a normal worker dispatch (no member step at all) still arms the flag, and a
/// scripted tool unit still arms nothing.
#[test]
fn a_plain_worker_dispatch_still_arms_and_a_tool_unit_still_does_not() {
    let mut w = WorkUnit::pending("run-obs:1", "run-obs", 1, "build");
    dispatch(&mut w, 0);
    assert!(w.observation_pending);
    assert!(!w.providers_unobserved);

    let mut t = WorkUnit::pending("run-obs:3", "run-obs", 3, "check");
    t.tool_cmd = Some(vec!["true".to_string()]);
    dispatch(&mut t, 0);
    assert!(!t.observation_pending);
    assert!(!t.providers_unobserved);
}

/// NEGATIVE CONTROL: a history from before the record (dispatched before, no providers, no reset)
/// is still unknown at the next worker dispatch; a repeat-page reset (core#1549) is still known empty.
#[test]
fn old_history_and_repeat_resets_keep_their_meaning() {
    let mut old = WorkUnit::pending("run-obs:4", "run-obs", 4, "build");
    old.last_attempt = Some(3);
    dispatch(&mut old, 4);
    assert!(old.providers_unobserved);

    let mut reset = WorkUnit::pending("run-obs:5", "run-obs", 5, "build");
    reset.last_attempt = Some(3);
    reset.observation_reset = true;
    dispatch(&mut reset, 4);
    assert!(!reset.providers_unobserved);
    assert!(
        !reset.observation_reset,
        "the reset is consumed by the dispatch"
    );
    assert!(reset.observation_pending);
}
