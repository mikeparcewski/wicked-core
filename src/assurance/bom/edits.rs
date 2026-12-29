//! Bind a restored evaluator edit to its original seat and the work that used it.
use crate::domain::{self, ReviewEdit, WorkUnit};
use crate::workflow::{PhaseRole, PostStepTree};
use crate::worktree_guard::WorktreeMutation;

pub(crate) mod returned;
#[cfg(test)]
mod tests;

fn content(m: &WorktreeMutation) -> bool {
    m.restored
        && m.suggestion_ref.as_deref().is_some_and(|r| !r.is_empty())
        && !m.before.tree.is_empty()
        && !m.after.tree.is_empty()
        && m.before.tree != m.after.tree
        && !m.changed.is_empty()
}

fn unknown(ord: u32, attempt: Option<u32>, m: &WorktreeMutation) -> ReviewEdit {
    empty(ord, attempt, &m.before.tree, &m.after.tree)
}

fn empty(ord: u32, attempt: Option<u32>, before: &str, after: &str) -> ReviewEdit {
    ReviewEdit {
        ord,
        attempt,
        seat: String::new(),
        before: before.into(),
        after: after.into(),
        overlap: None,
        returned: None,
        accepted: false,
        for_attempt: None,
        matched_attempt: None,
        unchanged_attempt: None,
        source: false,
        pending: false,
        probe_attempt: None,
        binaries: Vec::new(),
        providers: Vec::new(),
        providers_unobserved: true,
    }
}

/// Called at the guard before a parked reassignment can replace the seat.
pub(crate) fn capture(
    u: &mut WorkUnit,
    attempt: u32,
    m: &WorktreeMutation,
    observed: Option<&[String]>,
    identities: impl FnOnce(&str, Option<String>) -> Vec<String>,
) {
    if u.role != PhaseRole::Evaluator
        || u.tool_cmd.is_some()
        || !content(m)
        || m.before.git_dir.as_deref().is_none_or(str::is_empty)
        || m.before.git_dir != m.after.git_dir
    {
        return;
    }
    let mut edit = unknown(u.ord, Some(attempt), m);
    edit.source = true;
    if let Some(seat) = u.assigned_cli.as_ref().filter(|s| !s.trim().is_empty()) {
        edit.seat = seat.clone();
        edit.binaries = identities(seat, u.assigned_invocation.clone());
    }
    edit.providers = observed.unwrap_or_default().to_vec();
    edit.providers_unobserved = observed.is_none();
    if !u.review_edits.contains(&edit) {
        u.review_edits.push(edit);
    }
}

/// Rewind copies the captured facts to the recipient. Missing or conflicting
/// old records preserve the offer with unknown identity. Never infer a seat
/// from a parked assignment, a later attempt, or a mutable registry.
pub(crate) fn offer(
    cursor: &WorkUnit,
    m: &WorktreeMutation,
    round: u32,
    accepted: bool,
) -> Option<ReviewEdit> {
    if cursor.role != PhaseRole::Evaluator || !content(m) {
        return None;
    }
    let mut recorded = cursor.review_edits.iter().filter(|e| {
        e.source
            && e.returned.is_none()
            && e.ord == cursor.ord
            && e.attempt.is_some()
            && e.attempt == cursor.last_attempt
    });
    let mut edit = match (recorded.next(), recorded.next()) {
        (Some(e), None) if e.before == m.before.tree && e.after == m.after.tree => e.clone(),
        _ => unknown(cursor.ord, cursor.last_attempt, m),
    };
    edit.source = false;
    edit.accepted = accepted;
    edit.pending = !accepted;
    edit.for_attempt = Some(round);
    Some(edit)
}

fn stamp(u: &mut WorkUnit, edit: &ReviewEdit) {
    if edit.seat.trim().is_empty() {
        return;
    }
    domain::stamp_author(u, edit.seat.clone(), edit.binaries.clone());
    for provider in &edit.providers {
        if !u.observed_providers.contains(provider) {
            u.observed_providers.push(provider.clone());
        }
    }
    u.providers_unobserved |= edit.providers_unobserved;
}

pub(crate) fn rewind(u: &mut WorkUnit, offered: Option<ReviewEdit>) {
    if let Some(edit) = &offered {
        if u.review_edits.contains(edit) {
            return;
        }
    }
    for old in &mut u.review_edits {
        old.pending = false;
        old.probe_attempt = None;
    }
    if let Some(edit) = offered {
        if edit.accepted {
            stamp(u, &edit);
        }
        u.review_edits.push(edit);
    }
}

fn unresolved(e: &ReviewEdit) -> bool {
    !e.source
        && !e.accepted
        && e.matched_attempt.is_none()
        && e.unchanged_attempt.is_none()
        && !returned::clean(e)
}

/// Exclude unresolved sources when claiming independent review. They are not
/// proven authors. An unknown source cannot establish a distinct reviewer.
pub(crate) fn uncertain(u: &WorkUnit) -> impl Iterator<Item = &ReviewEdit> {
    u.review_edits.iter().filter(|e| {
        !e.source
            && (e.before != e.after || e.returned.is_some())
            && (unresolved(e) || (e.seat.trim().is_empty() && e.unchanged_attempt.is_none()))
    })
}

/// A possible edit is a reason to avoid a reviewer, never a new author.
pub(crate) fn possible(units: &[WorkUnit], ord: u32) -> impl Iterator<Item = &ReviewEdit> {
    units
        .iter()
        .filter(move |u| u.ord < ord)
        .flat_map(uncertain)
}

pub(crate) fn conflict(
    units: &[WorkUnit],
    unit: &WorkUnit,
    seat: &str,
    observed: Option<&[String]>,
) -> Option<String> {
    use wicked_apps_core::spawn::seat_id;
    let mut identities = None;
    for edit in possible(units, unit.ord) {
        if edit.seat.trim().is_empty() {
            return Some(format!(
                "the source of an edit from step {} could not be verified",
                edit.ord
            ));
        }
        if seat_id::family(&edit.seat) == seat_id::family(seat)
            || crate::observed_provider::shares_identity(
                seat,
                observed,
                std::slice::from_ref(&edit.seat),
                &edit.providers,
            )
            .is_some()
            || !edit.binaries.is_empty()
                && identities
                    .get_or_insert_with(|| {
                        let cmd = (unit.assigned_cli.as_deref() == Some(seat))
                            .then(|| unit.assigned_invocation.clone())
                            .flatten();
                        crate::cli_runner::launched_identities(seat, cmd)
                    })
                    .iter()
                    .any(|b| edit.binaries.contains(b))
        {
            return Some(format!(
                "this seat may have contributed an edit from step {}",
                edit.ord
            ));
        }
    }
    None
}

pub(crate) fn public(u: &WorkUnit) -> Vec<ReviewEdit> {
    u.review_edits
        .iter()
        .filter(|e| !e.source)
        .cloned()
        .map(|mut e| {
            e.probe_attempt = None;
            e.pending = false;
            e.returned = None;
            e.binaries.clear();
            e.providers.clear();
            e.providers_unobserved = false;
            e
        })
        .collect()
}

// Only the most recent rewind can identify what this builder received.
// A failed attempt may be retried on another seat. Never scan older offers
// looking for any one whose after-tree happens to match.
fn active(u: &WorkUnit) -> Option<usize> {
    let from = u.rework_of?;
    let (index, e) = u
        .review_edits
        .iter()
        .enumerate()
        .rfind(|(_, e)| !e.source)?;
    let round = e.for_attempt?;
    (e.pending
        && e.ord == from
        && e.attempt.is_some()
        && !e.seat.trim().is_empty()
        && unresolved(e)
        && u.tool_cmd.is_none()
        && !u.review_edits[..index].iter().any(|old| {
            old.for_attempt == Some(round)
                || (!e.after.is_empty()
                    && unresolved(old)
                    && old.after == e.after
                    && old.seat != e.seat)
        }))
    .then_some(index)
}

pub(crate) fn needs_probe(u: &WorkUnit) -> bool {
    active(u).is_some()
}

/// Arm only this dispatch, only if it actually starts on the reviewed tree.
/// Caller supplies the fresh registered-repository probe, never a reused baseline.
pub(crate) fn begin(u: &mut WorkUnit, attempt: u32, tree: Option<&str>) -> bool {
    let Some(i) = active(u) else {
        return false;
    };
    let e = &mut u.review_edits[i];
    let armed = (e.for_attempt.is_some_and(|first| attempt >= first)
        && tree == Some(e.before.as_str()))
    .then_some(attempt);
    let changed = e.probe_attempt != armed;
    e.probe_attempt = armed;
    changed
}

/// A worktree snapshot on a successful builder turn. The worker reuses the
/// existing post-step carrier. No extra Git read for unrelated turns.
pub(crate) fn post_dir(u: &WorkUnit, attempt: u32) -> Option<&str> {
    let e = &u.review_edits[active(u)?];
    if e.probe_attempt != Some(attempt) || u.last_attempt != Some(attempt) || e.before == e.after {
        return None;
    }
    u.worktree_baseline
        .as_ref()?
        .git_dir
        .as_deref()
        .filter(|d| !d.is_empty())
}

/// Called before a successful seat fold clears rework_of. A partial, a
/// mismatched pin, or absent evidence leaves the source unresolved.
pub(crate) fn finish(u: &mut WorkUnit, attempt: u32, post: Option<&PostStepTree>) {
    let Some(i) = active(u) else { return };
    let Some(post) = post else { return };
    if post_dir(u, attempt) != Some(post.git_dir.as_str()) {
        return;
    }
    if u.review_edits[i].returned.is_some() {
        return returned::finish(u, i, attempt, post);
    }
    let e = &mut u.review_edits[i];
    e.probe_attempt = None;
    e.pending = false;
    if post.tree.as_deref() == Some(e.after.as_str()) {
        e.matched_attempt = Some(attempt);
        let accepted = e.clone();
        stamp(u, &accepted);
    } else if post.tree.as_deref() == Some(e.before.as_str()) {
        e.unchanged_attempt = Some(attempt);
    }
}
