//! (core#2053) A worker superseded by a reassign says when it is gone.
//!
//! A reassign of an Executing run's cursor unit cancels the running worker and dispatches the
//! replacement at once: the actor never waits for the old worker (a reassign is the lever for a
//! STUCK one). Until that worker notices its cancel, it can still write to the run's worktree, and
//! commit. Its late result then reaches the actor and is dropped as stale (the run ended, the
//! cursor moved on, or a newer attempt runs), and before this module nothing said when it was
//! gone: a reader of the run's frames could not tell a commit from Deliver from one the superseded
//! worker made after it.
//!
//! A worker posts its result only after its run returned: its seat child was reaped (with its
//! process group), a pod's write-back is done or skipped, and its guards are dropped. So the
//! ARRIVAL of that result on the actor is the point after which the worker writes nothing more to
//! the worktree, except what its reap does not reach (a descendant that left the process group, a
//! Windows grandchild, a process past SIGKILL in an uninterruptible call, the PTY session
//! carrier's terminal): see `CoreEvent::SupersededWorkerExited`.
//!
//! This module keeps the workers that are OUT, by the identity their result carries: `(run, unit
//! index, attempt)`. A worker is counted when it is started ([`started`]: the in-process thread,
//! the tool thread, or the exec-mediation publish) and uncounted when its result arrives
//! ([`arrived`]). A reassign marks the cursor's key superseded only when a worker is out on it
//! ([`supersede`]): a reassign while nothing runs (a dispatch probe, a re-route still choosing)
//! supersedes no worker, and `unitReassigned.supersededAttempt` is `null`. The actor emits
//! `supersededWorkerExited {ord, attempt}` when the LAST worker out on a superseded key has
//! returned, so two workers that share a key (a stale re-route reply, or a previous life's worker
//! after a relaunch) are both gone before the frame is said. A relaunch of the run id clears the
//! superseded marks ([`new_life`]) but keeps the counts: a previous life's worker never says
//! "exited" into the new life, and still holds back a new-life frame on the same key until it too
//! has returned.
//!
//! Entries live on the actor thread only. An entry whose worker never returns (a hung thread)
//! stays until the process ends: a few bytes per worker. A daemon that restarts forgets every
//! entry, so no frame is ever emitted for a worker it superseded before the restart; a reader
//! that waits for the frame reads that case as "not known gone", the safe side.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

/// The workers out on one `(run, unit index, attempt)`.
#[derive(Debug, Default)]
struct Out {
    /// Started and not yet returned.
    count: u32,
    /// The unit's `ord`, once this life's reassign superseded the key.
    superseded: Option<u32>,
}

thread_local! {
    /// The workers out, by `(run id, unit index, attempt)`. Thread-local: the actor's own (every
    /// dispatch, reassign, result and launch is handled on the actor thread), never another
    /// actor's in the process.
    static OUT: RefCell<HashMap<(String, usize, u32), Out>> = RefCell::new(HashMap::new());
    /// The launch sequences (`> 0`) whose result already arrived, by run. A run's launch sequence
    /// is never reused in the process (it only grows, across lives too), so a second copy of one
    /// result (a bus redelivery, even after its key was emptied and reused) is never a second
    /// worker's return. Kept for the process: 8 bytes per such worker.
    static ARRIVED: RefCell<HashMap<String, HashSet<u64>>> = RefCell::new(HashMap::new());
}

fn key(run_id: &str, unit_ix: usize, attempt: u32) -> (String, usize, u32) {
    (run_id.to_string(), unit_ix, attempt)
}

/// On the actor, when a worker is started for `attempt` of the unit at `unit_ix`.
pub(crate) fn started(run_id: &str, unit_ix: usize, attempt: u32) {
    OUT.with(|o| {
        o.borrow_mut()
            .entry(key(run_id, unit_ix, attempt))
            .or_default()
            .count += 1;
    });
}

/// On the actor: is a worker still out on `attempt` of the unit at `unit_ix`?
pub(crate) fn is_out(run_id: &str, unit_ix: usize, attempt: u32) -> bool {
    OUT.with(|o| {
        o.borrow()
            .get(&key(run_id, unit_ix, attempt))
            .is_some_and(|out| out.count > 0)
    })
}

/// On the actor, at a reassign of the unit at `unit_ix` (its `ord` is `ord`) running `attempt`:
/// is a worker out on it? If so it is superseded now, and the frame will name `attempt`.
pub(crate) fn supersede(run_id: &str, unit_ix: usize, ord: u32, attempt: u32) -> bool {
    OUT.with(
        |o| match o.borrow_mut().get_mut(&key(run_id, unit_ix, attempt)) {
            Some(out) if out.count > 0 => {
                out.superseded = Some(ord);
                true
            }
            _ => false,
        },
    )
}

/// On the actor, when a worker's result arrives (a fold hand-off coming back is not a second
/// arrival). `launch_seq` is the one the result carries (`0` when none): a second copy of a result
/// with a launch sequence is ignored. The unit's `ord` when this was the last worker out on a
/// superseded key: the caller emits `supersededWorkerExited`.
pub(crate) fn arrived(run_id: &str, unit_ix: usize, attempt: u32, launch_seq: u64) -> Option<u32> {
    if launch_seq > 0
        && !ARRIVED.with(|a| {
            a.borrow_mut()
                .entry(run_id.to_string())
                .or_default()
                .insert(launch_seq)
        })
    {
        return None;
    }
    OUT.with(|o| {
        let mut o = o.borrow_mut();
        let k = key(run_id, unit_ix, attempt);
        let out = o.get_mut(&k)?;
        out.count = out.count.saturating_sub(1);
        if out.count > 0 {
            return None;
        }
        o.remove(&k).and_then(|out| out.superseded)
    })
}

/// On the actor: `run_id` starts a new life. A worker an earlier life superseded is not this life's
/// to report; it stays counted, so a new-life frame on its key waits for it too.
pub(crate) fn new_life(run_id: &str) {
    OUT.with(|o| {
        for ((run, _, _), out) in o.borrow_mut().iter_mut() {
            if run == run_id {
                out.superseded = None;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_superseded_worker_is_reported_once_when_it_returns() {
        started("r-once", 0, 0);
        assert!(supersede("r-once", 0, 1, 0));
        assert_eq!(arrived("r-once", 0, 0, 0), Some(1));
        assert_eq!(
            arrived("r-once", 0, 0, 0),
            None,
            "a second copy says nothing"
        );
    }

    #[test]
    fn a_reassign_with_no_worker_out_supersedes_nothing() {
        assert!(!supersede("r-none", 0, 1, 0), "nothing was started");
        started("r-none", 0, 0);
        assert_eq!(arrived("r-none", 0, 0, 0), None, "never superseded");
        assert!(!supersede("r-none", 0, 1, 0), "its worker already returned");
        assert_eq!(arrived("r-none", 0, 0, 0), None);
    }

    #[test]
    fn two_workers_on_one_key_are_both_gone_before_the_frame() {
        started("r-two", 0, 2);
        started("r-two", 0, 2);
        assert!(supersede("r-two", 0, 1, 2));
        assert_eq!(arrived("r-two", 0, 2, 0), None, "one is still out");
        assert_eq!(arrived("r-two", 0, 2, 0), Some(1));
    }

    #[test]
    fn a_second_copy_of_one_result_is_not_a_second_return() {
        started("r-dup", 0, 0);
        started("r-dup", 0, 0);
        assert!(supersede("r-dup", 0, 1, 0));
        assert_eq!(arrived("r-dup", 0, 0, 7), None, "one of two is back");
        assert_eq!(arrived("r-dup", 0, 0, 7), None, "the same result again");
        assert_eq!(
            arrived("r-dup", 0, 0, 8),
            Some(1),
            "the other one: both gone"
        );
    }

    #[test]
    fn a_late_copy_never_counts_against_a_later_worker_on_the_key() {
        // R-B on #2054: the copy arrives after its key was emptied and reused by a new life.
        started("r-replay", 0, 0);
        assert!(supersede("r-replay", 0, 1, 0));
        assert_eq!(arrived("r-replay", 0, 0, 7), Some(1));
        new_life("r-replay");
        started("r-replay", 0, 0);
        assert!(supersede("r-replay", 0, 1, 0));
        assert_eq!(
            arrived("r-replay", 0, 0, 7),
            None,
            "a copy of the first life's result"
        );
        assert_eq!(
            arrived("r-replay", 0, 0, 9),
            Some(1),
            "the new worker's own return"
        );
    }

    #[test]
    fn a_relaunch_clears_the_marks_but_an_old_worker_still_holds_its_key() {
        // Life 1: attempt 0 superseded and still out.
        started("r-life", 0, 0);
        assert!(supersede("r-life", 0, 1, 0));
        started("r-other", 0, 0);
        assert!(supersede("r-other", 0, 1, 0));
        new_life("r-life");
        // Life 2 runs the same key and supersedes it while the old worker is out.
        started("r-life", 0, 0);
        assert!(supersede("r-life", 0, 1, 0));
        assert_eq!(
            arrived("r-life", 0, 0, 0),
            None,
            "one of the two is still out"
        );
        assert_eq!(
            arrived("r-life", 0, 0, 0),
            Some(1),
            "both gone: life 2's frame"
        );
        // A previous life's superseded worker alone: no frame into the new life.
        started("r-life", 1, 0);
        assert!(supersede("r-life", 1, 2, 0));
        new_life("r-life");
        assert_eq!(arrived("r-life", 1, 0, 0), None);
        assert_eq!(
            arrived("r-other", 0, 0, 0),
            Some(1),
            "another run is untouched"
        );
    }
}
