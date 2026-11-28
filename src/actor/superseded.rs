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
//! ARRIVAL of that result on the actor is the point after which the worker cannot touch the
//! worktree. The reassign records the superseded worker here ([`record`]) as `(run, unit index,
//! attempt)`, the identity its result carries (the attempt is the one before the bump), with the
//! unit's `ord` for the frame; the result's arrival takes it out ([`exited`]) and the actor emits
//! `supersededWorkerExited {ord, attempt}` once, before any guard drops the result. A relaunch of the run id forgets its entries ([`forget_run`]): a previous life's worker
//! never pairs with the new life.
//!
//! In-process workers post their result with `launch_seq: 0`, so the attempt is the identity the
//! result carries, and attempts only grow within a life (the stale guard `attempt <
//! session.attempt` already relies on it). An entry whose worker never returns (a hung thread)
//! stays until the process ends: a few bytes per reassign. A daemon that restarts forgets every
//! entry, so no frame is ever emitted for a worker it superseded before the restart; a reader
//! that waits for the frame reads that case as "not known gone", the safe side.

use std::cell::RefCell;
use std::collections::HashMap;

thread_local! {
    /// The superseded workers still out, by `(run id, unit index, attempt)`, each with its
    /// unit's `ord`. Thread-local: the actor's own (every reassign, result and launch is handled
    /// on the actor thread), never another actor's in the process.
    static SUPERSEDED: RefCell<HashMap<(String, usize, u32), u32>> = RefCell::new(HashMap::new());
}

/// On the actor, at a reassign: the worker running `attempt` of the unit at `unit_ix` (whose
/// `ord` is `ord`) is superseded.
pub(crate) fn record(run_id: &str, unit_ix: usize, ord: u32, attempt: u32) {
    SUPERSEDED.with(|s| {
        s.borrow_mut()
            .insert((run_id.to_string(), unit_ix, attempt), ord);
    });
}

/// On the actor, when a step result arrives: was it a superseded worker's? The unit's `ord` if
/// so. Takes the entry out, so a second copy of the result (a hand-off coming back, a duplicate
/// delivery) answers `None`.
pub(crate) fn exited(run_id: &str, unit_ix: usize, attempt: u32) -> Option<u32> {
    SUPERSEDED.with(|s| {
        s.borrow_mut()
            .remove(&(run_id.to_string(), unit_ix, attempt))
    })
}

/// On the actor: `run_id` is relaunched. A superseded worker of an earlier life is not this one's.
pub(crate) fn forget_run(run_id: &str) {
    SUPERSEDED.with(|s| s.borrow_mut().retain(|(r, _, _), _| r != run_id));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exit_is_reported_once_and_a_relaunch_forgets_the_run() {
        record("r-sup", 0, 1, 0);
        record("r-sup", 0, 1, 1);
        record("r-other", 0, 1, 0);
        assert_eq!(exited("r-sup", 0, 2), None, "never superseded");
        assert_eq!(exited("r-sup", 1, 0), None, "another unit");
        assert_eq!(exited("r-sup", 0, 0), Some(1));
        assert_eq!(exited("r-sup", 0, 0), None, "once");
        forget_run("r-sup");
        assert_eq!(exited("r-sup", 0, 1), None, "forgotten by the relaunch");
        assert_eq!(exited("r-other", 0, 0), Some(1), "another run is untouched");
    }
}
