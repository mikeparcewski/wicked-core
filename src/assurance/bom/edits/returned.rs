//! Byte overlap is evidence for excluding a source, never evidence of intent.
//! The actor pins the handoff. Only the worker reads immutable Git objects.
use super::{active, empty, stamp, PhaseRole, PostStepTree, ReviewEdit, WorkUnit};
use crate::domain::{ReturnedText, ReviewOverlap};
use crate::worktree_guard::WorktreeGuardOutcome;
use sha2::{Digest, Sha256};

#[cfg(test)]
mod tests;

fn digest(bytes: &str) -> String {
    format!("{:x}", Sha256::digest(bytes.as_bytes()))
}

pub(crate) fn capture(
    u: &mut WorkUnit,
    ran: bool,
    verdict: Option<&crate::validator::EvaluatorVerdict>,
    output: &str,
    evidence: &crate::workflow::UnitEvidence,
) {
    // This is a transient source on the rejected evaluator. Recipient records
    // (including exclusions from older attempts) survive every reassignment.
    u.review_edits.retain(|e| !e.source || e.returned.is_none());
    let (Some(v), Some(WorktreeGuardOutcome::Clean { before, after }), Some(attempt), Some(seat)) = (
        verdict,
        evidence.worktree_guard.as_ref(),
        u.last_attempt,
        u.assigned_cli.as_ref(),
    ) else {
        return;
    };
    if !ran
        || u.role != PhaseRole::Evaluator
        || u.tool_cmd.is_some()
        || seat.trim().is_empty()
        || v.pass
        || v.findings.is_empty()
        || !u
            .denial
            .as_ref()
            .is_some_and(|d| d.source == "evaluator_verdict")
        || before.tree.is_empty()
        || before.tree != after.tree
        || before.git_dir != after.git_dir
        || before.git_dir.as_deref().is_none_or(str::is_empty)
    {
        return;
    }
    let Some(forwarded) = u.denial_reason.as_deref() else {
        return;
    };
    let Some(head) = forwarded.strip_suffix(&v.findings) else {
        return;
    };
    let mut e = empty(u.ord, Some(attempt), &before.tree, "");
    e.source = true;
    e.seat = seat.clone();
    e.binaries = crate::cli_runner::launched_identities(seat, u.assigned_invocation.clone());
    e.providers = evidence.observed_providers.clone().unwrap_or_default();
    e.providers_unobserved = evidence.observed_providers.is_none();
    e.returned = Some(ReturnedText {
        scope: super::super::digest(&(&u.session_id, &u.id, u.plan_rev, &before.git_dir))
            .unwrap_or_default(),
        answer: digest(output),
        forwarded: digest(forwarded),
        end: forwarded.len(),
        spans: v
            .finding_spans
            .iter()
            .map(|(a, b)| (head.len() + a, head.len() + b))
            .collect(),
        target: None,
        observed: None,
    });
    u.review_edits.push(e);
}

pub(crate) fn offer(c: &WorkUnit, u: &WorkUnit, round: u32, amendment: &str) -> Option<ReviewEdit> {
    if c.role != PhaseRole::Evaluator
        || c.tool_cmd.is_some()
        || u.role != PhaseRole::Creator
        || u.tool_cmd.is_some()
        || !u.executes_code
        || c.ord <= u.ord
        || c.session_id != u.session_id
        || c.plan_rev != u.plan_rev
    {
        return None;
    }
    let mut sources = c.review_edits.iter().filter(|e| {
        e.source && e.returned.is_some() && e.ord == c.ord && e.attempt == c.last_attempt
    });
    let (Some(source), None) = (sources.next(), sources.next()) else {
        // A parked review from an earlier version can carry findings
        // without a source witness. Preserve the gap, never guess from
        // the seat now assigned to the step or a person's extra note.
        let d = c.denial.as_ref()?;
        let base = c.worktree_baseline.as_ref()?;
        if base.tree.is_empty()
            || d.source != "evaluator_verdict"
            || d.reason
                .split_once('\n')
                .is_none_or(|(_, body)| body.trim().is_empty())
            || c.denial_reason.as_ref() != Some(&d.reason)
            || !amendment.starts_with(&d.reason)
        {
            return None;
        }
        let mut gap = empty(c.ord, c.last_attempt, &base.tree, "");
        gap.seat = c
            .assurance
            .as_ref()
            .filter(|r| Some(r.attempt) == c.last_attempt)
            .and_then(|r| r.executing_seat.clone())
            .unwrap_or_default();
        gap.for_attempt = Some(round);
        gap.overlap = Some(ReviewOverlap::Unresolved);
        return Some(gap);
    };
    let mut e = source.clone();
    let t = e.returned.as_mut()?;
    let verified = c.assurance.as_ref().is_some_and(|r| {
        Some(r.attempt) == e.attempt && r.executing_seat.as_ref() == Some(&e.seat)
    }) && c.worktree_baseline.as_ref().is_some_and(|base| {
        base.tree == e.before
            && super::super::digest(&(&c.session_id, &c.id, c.plan_rev, &base.git_dir))
                .ok()
                .as_ref()
                == Some(&t.scope)
    });
    if verified {
        t.scope = digest(c.worktree_baseline.as_ref()?.git_dir.as_deref()?);
        t.target =
            super::super::digest(&(&u.session_id, &u.id, u.ord, u.plan_rev, round, amendment)).ok();
    }
    e.pending = verified;
    e.source = false;
    e.overlap = Some(ReviewOverlap::Unresolved);
    e.for_attempt = Some(round);
    Some(e)
}

// A clean read belongs to a particular post tree and handoff only. Keep its
// witness separate from the next offer, even when the same reviewer returns.
fn observation(e: &ReviewEdit, tree: &str, result: ReviewOverlap) -> Option<String> {
    let t = e.returned.as_ref()?;
    super::super::digest(&(
        e.ord,
        e.attempt,
        &e.seat,
        e.for_attempt,
        &e.before,
        &t.scope,
        &t.answer,
        &t.forwarded,
        &t.spans,
        t.target.as_ref()?,
        tree,
        result,
    ))
    .ok()
}

pub(crate) fn clean(e: &ReviewEdit) -> bool {
    // A shared guard or quoted line is reportable context, not evidence
    // that the reviewer supplied the implementation. Bind the count too.
    let Some(result @ (ReviewOverlap::NoOverlap | ReviewOverlap::IsolatedLines(1..))) = e.overlap
    else {
        return false;
    };
    !e.after.is_empty()
        && e.returned
            .as_ref()
            .and_then(|t| t.observed.as_ref())
            .is_some_and(|key| observation(e, &e.after, result).as_ref() == Some(key))
}

fn binding(u: &WorkUnit, i: usize, attempt: u32, post: &PostStepTree) -> Option<String> {
    let e = &u.review_edits[i];
    let t = e.returned.as_ref()?;
    let body = u.rework_amendment.as_deref()?;
    if u.last_attempt != Some(attempt)
        || e.for_attempt != Some(attempt)
        || digest(&post.git_dir) != t.scope
        || post.tree.as_deref()?.is_empty()
        || digest(body.get(..t.end)?) != t.forwarded
        || super::super::digest(&(&u.session_id, &u.id, u.ord, u.plan_rev, attempt, body)).ok()?
            != *t.target.as_ref()?
    {
        return None;
    }
    super::super::digest(&(e, &post.tree, &u.assigned_cli)).ok()
}

// A large context clips the amendment a second time on both carriers.
// Intersect the original spans with the head and tail that actually survived.
fn handed<'a>(body: &'a str, t: &ReturnedText, count: usize) -> Option<Vec<&'a str>> {
    let (front, back) = crate::execute_wrapped::prior_output_budget(count);
    let (head, tail) = crate::cli_runner::retained_bounds(body, front, back);
    let mut shown = Vec::new();
    for &(a, b) in &t.spans {
        if a >= b || b > t.end {
            return None;
        }
        if a < head {
            shown.push(body.get(a..b.min(head))?);
        }
        if b > tail {
            shown.push(body.get(a.max(tail)..b)?);
        }
    }
    Some(shown)
}

pub(crate) fn measure(
    input: &crate::workflow::StepInput,
    output: &crate::workflow::StepOutput,
    post: &PostStepTree,
) -> Option<(String, ReviewOverlap)> {
    let u = &input.unit;
    let attempt = input.attempt;
    if input.run_id != u.session_id
        || output.run_id != input.run_id
        || output.attempt != attempt
        || output.unit_ix != input.unit_ix
    {
        return None;
    }
    let i = active(u)?;
    let e = &u.review_edits[i];
    let t = e.returned.as_ref()?;
    let key = binding(u, i, attempt, post)?;
    let body = u.rework_amendment.as_deref()?;
    let label = format!("[review — unit {} — requested changes]", e.ord);
    let mut blocks = input.prior_outputs.iter().filter(|p| p.label == label);
    if blocks.next()?.output != body || blocks.next().is_some() {
        return None;
    }
    let shown = handed(body, t, input.prior_outputs.len())?;
    let sources = Sources {
        shown,
        outside: [
            body.get(t.end..)?,
            &u.description,
            u.instructions.as_deref().unwrap_or(""),
        ],
    };
    let overlap = compare(&post.git_dir, &e.before, post.tree.as_deref()?, &sources)?;
    let result = overlap.unwrap_or(ReviewOverlap::NoOverlap);
    Some((super::super::digest(&(key, result)).ok()?, result))
}

pub(super) fn finish(u: &mut WorkUnit, i: usize, attempt: u32, post: &PostStepTree) {
    let Some((key, result)) = post.returned.as_ref() else {
        return;
    };
    let Some(bound) = binding(u, i, attempt, post) else {
        return;
    };
    if super::super::digest(&(bound, result)).ok().as_ref() != Some(key) {
        return;
    }
    let Some(observed) = observation(
        &u.review_edits[i],
        post.tree.as_deref().unwrap_or(""),
        *result,
    ) else {
        return;
    };
    let e = &mut u.review_edits[i];
    e.pending = false;
    e.probe_attempt = None;
    e.after = post.tree.clone().unwrap_or_default();
    e.overlap = Some(*result);
    if let Some(text) = &mut e.returned {
        text.observed = Some(observed);
    }
    if *result == ReviewOverlap::WholeFile {
        e.matched_attempt = Some(attempt);
        let contributor = e.clone();
        stamp(u, &contributor);
    }
}

struct Sources<'a> {
    shown: Vec<&'a str>,
    outside: [&'a str; 3],
}

impl Sources<'_> {
    fn overlap(&self, old: &str, new: &str) -> Option<ReviewOverlap> {
        // A fixed byte floor and several distinct words avoid punctuation,
        // tiny literals and isolated tokens. No parsing of the sentence.
        let novel = |s: &str| {
            let bare = s.trim_end_matches(['\r', '\n']);
            let text = bare.trim();
            text.len() >= 16
                && self.shown.iter().any(|p| p.contains(s))
                && ![
                    "import ",
                    "import{",
                    "from ",
                    "use ",
                    "#include ",
                    "package ",
                    "require(",
                ]
                .iter()
                .any(|prefix| text.starts_with(*prefix) && !text.contains('\n'))
                && bare
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|s| s.len() >= 2)
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
                    >= 3
                && !old.contains(bare)
                && !self.outside.iter().any(|p| p.contains(bare))
        };
        if novel(new) && new.lines().map(str::trim).any(novel) {
            return Some(ReviewOverlap::WholeFile);
        }
        // A block must be consecutive in one visible source span too.
        // Compare lines after indentation and a shared blockquote marker.
        let adjacent = |a: &str, b: &str| {
            a != b
                && self.shown.iter().any(|span| {
                    span.lines().zip(span.lines().skip(1)).any(|(x, y)| {
                        ["", ">"].iter().any(|marker| {
                            // The span can begin with an introduction on
                            // the first line. The break between both parts
                            // still has to match, without intervening text.
                            x.trim()
                                .strip_prefix(marker)
                                .is_some_and(|s| s.ends_with(a))
                                && y.trim().strip_prefix(marker).map(str::trim) == Some(b)
                        })
                    })
                })
        };
        let mut last = None;
        let mut count = 0;
        for text in new.lines().map(str::trim) {
            if novel(text) {
                if last.is_some_and(|prev| adjacent(prev, text)) {
                    return Some(ReviewOverlap::Partial);
                }
                count += 1;
                last = Some(text);
            } else {
                last = None;
            }
        }
        (count > 0).then_some(ReviewOverlap::IsolatedLines(count))
    }
}

// Reuse the hardened, no-fetch object reader. No path from the answer or
// checkout is passed to git. Never read through a live working-tree path.
fn compare(
    dir: &str,
    before: &str,
    after: &str,
    sources: &Sources<'_>,
) -> Option<Option<ReviewOverlap>> {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};
    let limit = Instant::now() + Duration::from_secs(3);
    let git = |args: &[&str]| {
        let mut command = crate::checks_container::git_cmd(dir.as_ref(), args);
        command.stdin(std::process::Stdio::null());
        let out = crate::container_floor::output_within(
            command,
            limit.checked_duration_since(Instant::now())?,
        )?;
        out.status.success().then_some(out.stdout)
    };
    let list = |id: &str| {
        if !matches!(id.len(), 40 | 64) || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let raw = git(&["ls-tree", "-r", "-z", "--full-tree", id])?;
        if raw.is_empty() {
            if git(&["cat-file", "-s", id])?.as_slice() != b"0\n" {
                return None;
            }
        } else if !raw.ends_with(&[0]) {
            return None;
        }
        crate::checks_container::parse_ls_tree(&raw).ok()
    };
    let blob = |id: &str| {
        let size: usize = std::str::from_utf8(&git(&["cat-file", "-s", id])?)
            .ok()?
            .trim()
            .parse()
            .ok()?;
        if size > 256 * 1024 {
            return None;
        }
        let bytes = git(&["cat-file", "blob", id])?;
        (bytes.len() == size).then_some(bytes)
    };
    if before == after {
        return Some(None);
    }
    let old = list(before)?;
    let prior: HashMap<_, _> = old.iter().map(|e| (&e.path, &e.oid)).collect();
    let all: std::collections::HashSet<_> = prior.values().copied().collect();
    let mut partial = None;
    for f in list(after)? {
        if !matches!(f.mode, 0o100644 | 0o100755) || all.contains(&f.oid) {
            continue;
        }
        let data = blob(&f.oid)?;
        if data.contains(&0) {
            continue;
        }
        let new = std::str::from_utf8(&data).ok()?;
        if sources.overlap("", new).is_none() {
            continue;
        }
        let previous = match prior.get(&f.path) {
            Some(id) => blob(id)?,
            None => vec![],
        };
        match sources.overlap(std::str::from_utf8(&previous).ok()?, new) {
            Some(ReviewOverlap::WholeFile) => return Some(Some(ReviewOverlap::WholeFile)),
            Some(ReviewOverlap::IsolatedLines(n)) => match &mut partial {
                Some(ReviewOverlap::IsolatedLines(total)) => *total += n,
                None => partial = Some(ReviewOverlap::IsolatedLines(n)),
                _ => {}
            },
            Some(other) => partial = Some(other),
            None => {}
        }
    }
    Some(partial)
}
