//! The detached queue/poll worker — the headline.
//!
//! `queue(task)` persists the task as `Queued` (a `COUNCIL_TASK` estate node), emits
//! `wicked.council.requested`, spawns a **background `std::thread`**, and **returns the
//! `task_id` immediately**. Nothing in the dispatch path requires the requesting agent to
//! stay resident — the thread owns the subprocess fan-out, synthesis, ranking, and event
//! emission.
//!
//! `poll(task_id)` is a cheap status read of the shared ledger:
//! `queued → running → {voted | timed_out | failed}` plus the verdict when ready.
//!
//! The worker's shared state is an in-memory `Arc<Mutex<..>>` ledger (so the spawned
//! thread and the caller see the same live state), and every mutation is mirrored durably
//! to the shared estate store as Nodes (+ a task→verdict edge). The background thread is
//! detached on the hot path; `queue_blocking` is provided for tests that want determinism
//! without polling, but the **non-blocking contract is what `queue` delivers** and what
//! the E2E test asserts via poll.

use std::sync::Arc;
use std::thread::JoinHandle;

use crate::store::{Ledger, SeatFailureRecord, TaskRecord};
use crate::synthesis;
use std::time::{Duration, Instant};

use crate::types::{
    AgenticCli, BallotContext, BallotFrame, CouncilTask, DispatchOutcome, Dispatcher, EventSink,
    RankSignal, RankStore, SeatFailure, SeatFailureKind, TaskState, TimedOutcome, Verdict, SEATS,
};

/// Recover a readable message from a caught panic payload, flattened to a single line.
///
/// Flattened HERE rather than at each render site: this is the only thing that writes
/// `failure_detail`, and that value is both persisted and spliced into degrade reasons, which land
/// in single-line contexts (events, logs, the studio). A `panic!("{:#?}", x)` payload is multi-line,
/// so leaving it raw breaks whichever of those consumers is added next rather than the one that
/// exists today. Matches `SeatFailure::reason`, which already flattens its evidence (review on #151).
fn panic_detail(payload: &Box<dyn std::any::Any + Send>) -> String {
    let raw = payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        // Framing is the caller's job — this is used for both a seat's panic and the council's.
        .unwrap_or_else(|| "panicked with a non-string payload".to_string());
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Close out a council whose worker thread unwound.
///
/// Only moves a row that is still MID-LIFECYCLE. A panic after the verdict was recorded (in
/// event emission, say) leaves a real verdict behind, and overwriting it with `Failed` would
/// discard a decision the council genuinely reached — trading a lost diagnostic for a lost
/// result. The detail is recorded either way, so a completed-then-panicked council is still
/// visible as one.
fn record_council_panic(ledger: &Ledger, task_id: &str, detail: String) {
    ledger.update(task_id, |rec| {
        if !matches!(
            rec.state,
            TaskState::Voted | TaskState::TimedOut | TaskState::Failed
        ) {
            rec.state = TaskState::Failed;
        }
        rec.failure_detail = Some(detail.clone());
    });
}

/// The share of seats that must converge on one option before the council stops
/// deliberating — the approval bar every voter is told about in its ballot prompt.
pub const APPROVAL_THRESHOLD: f32 = 0.75;

/// Hard cap on ballots (first vote + runoffs) so deliberation always terminates.
/// Below-threshold after the final ballot degrades to plurality, exactly as before.
pub const MAX_BALLOTS: u32 = 3;

/// Env var overriding the council's wall-clock deadline, in whole seconds.
pub const ENV_DEADLINE_SECS: &str = "WICKED_COUNCIL_DEADLINE_SECS";

/// Default wall-clock deadline across ALL of a council's ballots.
///
/// `MAX_BALLOTS` caps deliberation in rounds; this caps it in time, because a round has no
/// fixed cost — under permit contention (several units convening councils at once) a single
/// ballot can stretch to minutes of queueing, and three such ballots were measured holding a
/// unit's first REAL dispatch to a p50 of 473 s. The deadline is checked between ballots, never
/// mid-ballot: the ballot that is out collects its votes in full (the seat threads have no
/// cancel, and half a tally is worth less than a whole one), and then the loop stops instead of
/// starting the next round. The degrade is exactly the `MAX_BALLOTS` degrade: the final
/// ballot's plurality stands.
///
/// 180 s fits three worst-case ballots of the default 40 s budget with queueing slack; the env
/// override serves rosters and hosts that deliberate slower.
const DEFAULT_DEADLINE: Duration = Duration::from_secs(180);

/// The longest a ballot's staggered spawns may be spread: the last seat starts at most this long
/// after the first (a tenth of the default deadline), so staggering never eats the budget.
pub const MAX_STAGGER_SPREAD: Duration = Duration::from_secs(18);

/// The detached worker. Holds the shared ledger plus the injected seams (dispatcher, rank
/// store, event sink) so the same engine wiring serves both the real CLI and the
/// deterministic E2E test (which injects fakes).
pub struct Worker {
    ledger: Ledger,
    dispatcher: Arc<dyn Dispatcher + Send + Sync>,
    rank_store: Arc<dyn RankStore + Send + Sync>,
    events: Arc<dyn EventSink + Send + Sync>,
    /// The CLIs convened (already probed-usable by the caller).
    roster: Arc<Vec<AgenticCli>>,
    /// The work-kind this council counts toward in ranking (criteria-derived).
    work_kind: String,
    /// Wall-clock budget across all ballots (see [`DEFAULT_DEADLINE`]).
    deadline: Duration,
    /// The pause between two seat spawns of one ballot (operator ruling 2026-10-11): seat `i`
    /// starts `i × stagger` after the ballot opens, so a council never forks its whole roster of
    /// heavy CLIs in the same instant. From [`crate::pick::spawn_stagger`].
    stagger: Duration,
    /// (DES-RULE-CHECK-001 rev 2) The ballot frame, its absolute deadline and its prompt budget.
    bounds: CouncilBounds,
}

/// (DES-RULE-CHECK-001 rev 2) What bounds one council beyond its rounds: the ballot frame, an
/// ABSOLUTE deadline (no ballot starts after it, no budget outlasts it) and the most bytes a
/// rendered ballot may hold. The default is the team councils' routing frame, unbounded as before.
#[derive(Debug, Clone, Copy, Default)]
struct CouncilBounds {
    frame: BallotFrame,
    deadline_at: Option<Instant>,
    prompt_budget: Option<usize>,
}

impl Worker {
    /// Build a worker over a shared ledger and the three seams.
    pub fn new(
        ledger: Ledger,
        dispatcher: Arc<dyn Dispatcher + Send + Sync>,
        rank_store: Arc<dyn RankStore + Send + Sync>,
        events: Arc<dyn EventSink + Send + Sync>,
        roster: Vec<AgenticCli>,
        work_kind: impl Into<String>,
    ) -> Self {
        Worker {
            ledger,
            dispatcher,
            rank_store,
            events,
            roster: Arc::new(roster),
            work_kind: work_kind.into(),
            deadline: crate::dispatch::secs_or(
                std::env::var(ENV_DEADLINE_SECS).ok(),
                DEFAULT_DEADLINE,
            ),
            stagger: crate::pick::spawn_stagger(),
            bounds: CouncilBounds::default(),
        }
    }

    /// (DES-RULE-CHECK-001 rev 2) A council on one disputed steering-rule verdict: the dispute
    /// ballot frame, an ABSOLUTE `deadline_at` (replacing the env-overridable relative deadline:
    /// nothing starts after it, every ballot's budget is cut to the time left) and the most bytes
    /// any rendered ballot of any round may hold (a round over it ends the council, no ruling).
    pub fn with_dispute(mut self, deadline_at: Instant, prompt_budget: usize) -> Self {
        self.deadline = deadline_at.saturating_duration_since(Instant::now());
        self.bounds = CouncilBounds {
            frame: BallotFrame::Dispute,
            deadline_at: Some(deadline_at),
            prompt_budget: Some(prompt_budget),
        };
        self
    }

    /// Override the spawn stagger (the constructor reads [`crate::pick::ENV_SPAWN_STAGGER_MS`]).
    pub fn with_stagger(mut self, stagger: Duration) -> Self {
        self.stagger = stagger;
        self
    }

    /// Override the wall-clock deadline (the constructor reads [`ENV_DEADLINE_SECS`], falling
    /// back to [`DEFAULT_DEADLINE`]). For callers that know their council's time budget —
    /// and for tests, which cannot set the env var without racing every other test thread.
    pub fn with_deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }

    /// **Non-blocking.** Persist the task as `Queued`, emit `wicked.council.requested`,
    /// spawn the detached fan-out thread, and return the `task_id` at once.
    ///
    /// Returns `(task_id, JoinHandle)`. The handle is the worker thread; callers on the hot
    /// path **drop it** (the thread is detached and writes its result to the ledger + estate
    /// store, including if it panics). Callers that need the result before continuing use
    /// [`Worker::queue_blocking`] instead of joining the handle themselves.
    pub fn queue(&self, task: CouncilTask) -> (String, JoinHandle<()>) {
        let task_id = task.id.clone();
        let convened: Vec<String> = self.roster.iter().map(|c| c.key.clone()).collect();

        self.ledger.insert(TaskRecord {
            task: task.clone(),
            state: TaskState::Queued,
            convened: convened.clone(),
            votes: Vec::new(),
            verdict: None,
            seat_failures: Vec::new(),
            seat_failure_history: Vec::new(),
            failure_detail: None,
        });

        self.events.emit(
            wicked_apps_core::EV_COUNCIL_REQUESTED,
            &serde_json::json!({
                "task_id": task_id,
                "topic": task.topic,
                "clis": convened,
                "session_id": task.session_id,
            }),
        );

        // Clone the shared handles into the thread. The ledger is an Arc<Mutex<…>> under
        // the hood (mirrored to the shared estate store), so the spawned thread and the
        // caller see the same live state and the same durable graph.
        let ledger = self.ledger.clone();
        let dispatcher = Arc::clone(&self.dispatcher);
        let rank_store = Arc::clone(&self.rank_store);
        let events = Arc::clone(&self.events);
        let roster = Arc::clone(&self.roster);
        let work_kind = self.work_kind.clone();
        let deadline = self.deadline;
        let stagger = self.stagger;
        let bounds = self.bounds;
        let task_for_thread = task;

        let ledger_for_panic = ledger.clone();
        let id_for_panic = task_id.clone();
        let handle = std::thread::spawn(move || {
            // Catch the council's own unwind HERE, in the thread body, so the row is closed out
            // no matter who is watching. `queue` detaches — nobody joins that handle — so a
            // panic used to vanish entirely and leave the row at `Running` forever, which the
            // caller then reported as "still running when polled" rather than as a crash.
            // Catching at the join instead would have fixed that for `queue_blocking` only.
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_council(
                    &ledger,
                    dispatcher.as_ref(),
                    rank_store.as_ref(),
                    events.as_ref(),
                    &roster,
                    &work_kind,
                    deadline,
                    stagger,
                    bounds,
                    &task_for_thread,
                );
            }));
            if let Err(e) = outcome {
                record_council_panic(&ledger_for_panic, &id_for_panic, panic_detail(&e));
            }
        });

        (task_id, handle)
    }

    /// Queue `task` and block until its council has resolved.
    ///
    /// This is production API, not a test shim. It used to be annotated as a test helper while
    /// `distribute.rs` called it for every real distribution, and it ended in
    /// `.expect("worker thread panicked")` — so one unit's council taking down its thread
    /// aborted the whole distribution, which is precisely the blast radius a quorum exists to
    /// contain (FINDING-026 E).
    ///
    /// A dead council is now reported the way every other lost council is: through the ledger.
    /// The caller polls, sees a non-`Voted` state with a named reason, and degrades that ONE
    /// unit. Nothing about that path is special-cased for panics.
    pub fn queue_blocking(&self, task: CouncilTask) -> String {
        let (id, handle) = self.queue(task);
        if let Err(e) = handle.join() {
            // Defensive: the thread body already catches its own unwind, so reaching here means
            // the panic escaped that (a panic in the catch handler, or a `panic = "abort"`-style
            // change). Record it rather than re-panicking on the caller's thread.
            record_council_panic(&self.ledger, &id, panic_detail(&e));
        }
        id
    }

    /// Cheap status read: the current state and verdict (if any) of `task_id`.
    pub fn poll(&self, task_id: &str) -> Option<PollStatus> {
        self.ledger.get(task_id).map(|rec| PollStatus {
            task_id: task_id.to_string(),
            failure_detail: rec.failure_detail,
            state: rec.state,
            returned: rec.votes.len() as u32,
            seated: rec.convened.len() as u32,
            pending: rec.convened.len().saturating_sub(rec.votes.len()) as u32,
            verdict: rec.verdict,
            seat_failures: rec.seat_failures,
            seat_failure_history: rec.seat_failure_history,
        })
    }
}

/// What `poll` returns (serialized for the CLI).
#[derive(Debug, Clone, serde::Serialize)]
pub struct PollStatus {
    /// The task polled.
    pub task_id: String,
    /// Current lifecycle state.
    pub state: TaskState,
    /// Votes collected so far.
    pub returned: u32,
    /// Seats convened — the quorum denominator `returned` must be read against.
    ///
    /// Present as a first-class field rather than left for the caller to fetch off the session's
    /// roster: `returned: 1` is a complete council or a collapsed one depending entirely on this
    /// number, and a reader that has to go looking for it will read the flattering one.
    pub seated: u32,
    /// CLIs still outstanding.
    pub pending: u32,
    /// The verdict, once `state == Voted`.
    pub verdict: Option<Verdict>,
    /// Why the COUNCIL itself failed, when it did — a panic in synthesis, ranking or emission,
    /// which belongs to no seat. `None` on every council that ran to a conclusion.
    pub failure_detail: Option<String>,
    /// Seats that were convened but did not vote on the latest ballot, and why.
    ///
    /// Do not read this off `pending`: `pending` is `convened - returned`, which lumps a seat
    /// that has not been dispatched yet together with one that was dispatched and failed. This
    /// list is only the second kind, and it is what the caller renders the degrade reason from
    /// instead of the old catch-all "council did not reach a vote".
    pub seat_failures: Vec<SeatFailureRecord>,
    /// (core#461) The seat failures of EVERY ballot, one entry per round in order. `seat_failures`
    /// is the latest round only — a runoff overwrites it, so a seat that failed round 1 on a
    /// dead-class cause and abstained (`Benched`) on round 2 read as an abstention alone. The
    /// engine's run-level bench tallies every round from here. Empty on a council that never ran.
    pub seat_failure_history: Vec<Vec<SeatFailureRecord>>,
}

/// The body the detached thread runs: dispatch → collect → synthesize → rank → emit.
///
/// Free function (not a method) so it owns only the cloned handles, never `&self` —
/// reinforcing that no part of this needs the requesting agent.
/// The stagger a ballot of `seats` actually uses: the setting, shrunk so the last seat starts at
/// most [`MAX_STAGGER_SPREAD`] after the first.
fn effective_stagger(stagger: Duration, seats: usize) -> Duration {
    match u32::try_from(seats.saturating_sub(1)) {
        Ok(gaps) if gaps > 0 => stagger.min(MAX_STAGGER_SPREAD / gaps),
        _ => stagger,
    }
}

#[allow(clippy::too_many_arguments)]
fn run_council(
    ledger: &Ledger,
    // `Sync` because seats are dispatched concurrently; the `Worker` already holds it as
    // `Arc<dyn Dispatcher + Send + Sync>`, so this only stops the bound being dropped here.
    dispatcher: &(dyn Dispatcher + Send + Sync),
    rank_store: &dyn RankStore,
    events: &dyn EventSink,
    roster: &[AgenticCli],
    work_kind: &str,
    deadline: Duration,
    stagger: Duration,
    bounds: CouncilBounds,
    task: &CouncilTask,
) {
    ledger.update(&task.id, |rec| rec.state = TaskState::Running);
    // The wall clock the deadline is measured against starts when the council starts, so it
    // covers everything a round can cost — permit queueing included, which is the cost
    // `MAX_BALLOTS` cannot see.
    let convened_at = Instant::now();

    // No usable CLIs → fail honestly (quorum 0).
    if roster.is_empty() {
        ledger.update(&task.id, |rec| rec.state = TaskState::Failed);
        return;
    }
    let past = || bounds.deadline_at.is_some_and(|d| Instant::now() >= d);
    // (DES-RULE-CHECK-001 rev 2) Nothing starts after the deadline — the first ballot included.
    if past() {
        ledger.update(&task.id, |rec| {
            rec.state = TaskState::TimedOut;
            rec.failure_detail =
                Some("the council's deadline passed before its first ballot".into());
        });
        return;
    }

    // DELIBERATION LOOP — governance as a conversation, not a one-shot poll. Each ballot
    // dispatches every seat with its unique lens (SEATS rotation) and the approval bar;
    // if the ballot lands below APPROVAL_THRESHOLD, a runoff shares the tally + dissent
    // arguments with every seat so the council can converge like a real deliberating
    // body. MAX_BALLOTS caps the loop; the final ballot's plurality stands regardless.
    // The stagger never spreads one ballot's spawns over more than MAX_STAGGER_SPREAD, however
    // large the roster and the setting (codex r1: 9 seats x 30 s would outlast the deadline).
    let stagger = effective_stagger(stagger, roster.len());
    let mut ballot: u32 = 1;
    let mut prior_tally: Vec<(String, u32)> = Vec::new();
    let mut dissent_arguments: Vec<String> = Vec::new();
    // Per-CLI ranking signal accumulated ACROSS ballots: total RUN time summed over every
    // dispatch (a 3-ballot deliberation costs 3 dispatches and is reported as such), and
    // success from the seat's final ballot (the one the verdict is synthesized from).
    let mut signal_acc: std::collections::BTreeMap<String, (bool, u64)> =
        std::collections::BTreeMap::new();
    let (votes, verdict) = loop {
        // Dispatch every seat CONCURRENTLY, recording per-CLI latency for ranking.
        //
        // Isolation is what makes this safe, and it was already a hard requirement: each seat
        // runs in its own tempdir, its own subprocess and its own budget, and no seat reads
        // another's output. Nothing was shared to begin with.
        //
        // It is also what makes the budget affordable. A ballot used to cost the SUM of its
        // seats and now costs the SLOWEST — and since a below-bar ballot re-runs the whole
        // roster, the sequential version multiplied that sum by the ballot count. Measured on
        // the shipped 3-seat roster: 4m30s to route 3 units, against a budget claiming 30s.
        //
        // Results are collected by seat index and processed below in roster order, so the votes,
        // the failure list and the emitted events are identical to the sequential version. Only
        // the wall clock changes.
        let mut votes = Vec::new();
        let mut failures: Vec<SeatFailureRecord> = Vec::new();
        let dispatched: Vec<TimedOutcome> = std::thread::scope(|scope| {
            let handles: Vec<_> = roster
                .iter()
                .enumerate()
                .map(|(i, cli)| {
                    let ctx = BallotContext {
                        seat: Some(SEATS[i % SEATS.len()].clone()),
                        ballot,
                        approval_threshold: APPROVAL_THRESHOLD,
                        prior_tally: prior_tally.clone(),
                        dissent_arguments: dissent_arguments.clone(),
                        frame: bounds.frame,
                        deadline: bounds.deadline_at,
                        prompt_budget: bounds.prompt_budget,
                    };
                    scope.spawn(move || {
                        // The spawn stagger: seat `i` opens its ballot `i × stagger` late. Its
                        // own budget starts when it is dispatched, so the wait costs it nothing.
                        if i > 0 && !stagger.is_zero() {
                            // (DES-RULE-CHECK-001 rev 2, codex r2) Never sleeping past the
                            // council's deadline: such a seat wakes at it and does not start.
                            let wait = stagger.saturating_mul(i as u32);
                            std::thread::sleep(match bounds.deadline_at {
                                Some(d) => wait.min(d.saturating_duration_since(Instant::now())),
                                None => wait,
                            });
                        }
                        // (DES-RULE-CHECK-001 rev 2) A seat whose stagger ran past the deadline
                        // never starts (whatever the dispatcher would do).
                        if past() {
                            return TimedOutcome {
                                outcome: DispatchOutcome::Failed(SeatFailure::new(
                                    SeatFailureKind::DeadlinePassed,
                                    "the council's deadline passed before this ballot could start",
                                )),
                                queued_ms: 0,
                                ran_ms: 0,
                            };
                        }
                        let started = Instant::now();
                        // Catch the unwind HERE rather than at the join, so a seat that panicked
                        // after doing real work still reports the time it spent. Reporting 0
                        // would not merely lose information: the ranking signal sums this, and a
                        // failed seat that looks instantaneous is a lie in the flattering
                        // direction.
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            dispatcher.dispatch_ballot_timed(cli, task, &ctx)
                        }))
                        .unwrap_or_else(|e| TimedOutcome {
                            outcome: DispatchOutcome::Failed(SeatFailure::new(
                                SeatFailureKind::Panicked,
                                panic_detail(&e),
                            )),
                            queued_ms: 0,
                            ran_ms: started.elapsed().as_millis() as u64,
                        })
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    // A seat that unwinds is that seat's failure, not the council's. Letting the
                    // panic propagate would abort the whole distribution over one bad seat —
                    // exactly the blast radius a quorum exists to contain.
                    h.join().unwrap_or_else(|e| TimedOutcome {
                        // Unreachable while the closure catches its own unwind; kept so a future
                        // change there cannot turn one bad seat into an aborted distribution.
                        outcome: DispatchOutcome::Failed(SeatFailure::new(
                            SeatFailureKind::Panicked,
                            panic_detail(&e),
                        )),
                        queued_ms: 0,
                        ran_ms: 0,
                    })
                })
                .collect()
        });

        for (i, timed) in dispatched.into_iter().enumerate() {
            let TimedOutcome {
                outcome,
                queued_ms,
                ran_ms,
            } = timed;
            let cli = &roster[i];
            let entry = signal_acc.entry(cli.key.clone()).or_insert((false, 0));
            // USABLE, not merely voted: `RankSignal::success` is documented as "did the CLI
            // produce a usable vote?", and tolerant parsing yields a Vote for any exit-0. A
            // hollow return is already a failure to seat health; counting it as a ranking
            // success would bias `RankStore::best_for` toward CLIs that exit 0 without
            // answering — penalized on one axis, promoted on the other.
            entry.0 = outcome.is_usable_vote();
            // Rank on run time only. Queue time measures how busy the council was, not how fast
            // this CLI is, and charging it to the seat would rank whichever seat happened to wait.
            entry.1 += ran_ms;
            match outcome {
                DispatchOutcome::Voted(v) => votes.push(v),
                DispatchOutcome::Failed(failure) => {
                    // A seat that does not vote is a governance event, not a silent gap: it
                    // shrinks the quorum the verdict rests on. Surface it per seat, with the
                    // branch and the CLI's own stderr, so the degrade is diagnosable from the
                    // event stream alone.
                    events.emit(
                        wicked_apps_core::EV_COUNCIL_SEAT_FAILED,
                        &serde_json::json!({
                            "task_id": task.id,
                            "round": ballot,
                            "cli": cli.key,
                            "kind": failure.kind.as_str(),
                            "exit_code": failure.exit_code,
                            "stderr": failure.stderr,
                            // F-031: the stdout tail and the classified cause — claude's
                            // `Not logged in` refusal is on stdout with stderr empty, so a
                            // record of stderr alone said nothing about why. `reason` is
                            // `null` when the seat's words matched no known signature.
                            "stdout": failure.stdout,
                            "reason": failure.reason.map(|r| r.as_str()),
                            "detail": failure.detail,
                            // The run, not the wall clock: this sits next to a message naming
                            // the dispatch budget, and the budget governs the run. Queue time is
                            // reported beside it rather than folded in.
                            "latency_ms": ran_ms,
                            "queued_ms": queued_ms,
                        }),
                    );
                    failures.push(SeatFailureRecord {
                        cli: cli.key.clone(),
                        failure,
                    });
                }
            }
        }

        // Persist this ballot's votes and failures (the record always reflects the latest
        // ballot). Both are written together so a reader never sees votes from this ballot
        // beside failures from the previous one.
        let collected = votes.clone();
        let collected_failures = failures.clone();
        ledger.update(&task.id, |rec| {
            rec.votes = collected;
            // (core#461) …and every ballot is KEPT: the run-level bench must see a round-1
            // dead-class failure even when the runoff replaced it with the health gate's
            // abstention.
            rec.seat_failure_history.push(collected_failures.clone());
            rec.seat_failures = collected_failures;
        });

        // (DES-RULE-CHECK-001 rev 2) A dispute round whose ballot would not fit its budget ends the
        // council with no ruling: the prior round's tally is not a ruling on the whole evidence.
        if bounds.frame == BallotFrame::Dispute
            && failures
                .iter()
                .any(|f| f.failure.kind == SeatFailureKind::PromptTooLarge)
        {
            ledger.update(&task.id, |rec| {
                rec.state = TaskState::Failed;
                rec.failure_detail = Some(format!(
                    "ballot {ballot}'s prompt is over its budget, so the council ends with no ruling"
                ));
            });
            return;
        }

        // No votes at all (every seat timed out / errored) → timed_out.
        if votes.is_empty() {
            ledger.update(&task.id, |rec| rec.state = TaskState::TimedOut);
            return;
        }

        // Synthesize the verdict (layer c) for this ballot. The roster length is the QUORUM
        // denominator: every seat that did not vote is already accounted for in `failures`, and
        // without that count a one-of-three ballot is arithmetically identical to a one-seat
        // council (FINDING-026 D). Benched seats are passed separately as ABSTENTIONS: the
        // dispatcher's health gate turned them away before anything spawned, so they could not
        // have voted, and the consensus arithmetic measures the majority against the seats
        // that could (with an absolute floor — see `synthesis::synthesize`).
        let abstained = failures
            .iter()
            .filter(|f| f.failure.kind == SeatFailureKind::Benched)
            .count() as u32;
        let verdict = synthesis::synthesize(&task.id, &votes, roster.len() as u32, abstained);

        // The council stops deliberating when the winner clears the approval bar over the
        // LIVE council — seated minus the benched abstentions — or when a budget is spent
        // (rounds or wall clock) and the plurality stands, the degrade both caps share.
        //
        // The bar itself never moves: it is APPROVAL_THRESHOLD, always. What the abstentions
        // change is only the DENOMINATOR it is measured against — a benched seat could not
        // have voted, so it does not hold the bar hostage, while a seat whose answer was
        // merely lost this round (timed out, crashed) still counts against it: it might have
        // been the dissent that mattered, and if it keeps failing, the health gate benches it
        // and it becomes an abstention. Anything weaker here — a strict-majority exit, say —
        // would quietly lower the 75% bar for fully-live councils (3A/2B halting in one
        // ballot at 60%), which is a different decision procedure, not a perf fix.
        // `verdict.consensus` (strict majority of live, floored) remains a verdict/telemetry
        // fact and deliberately NOT an exit.
        //
        // The deadline is only ever consulted BETWEEN ballots: the ballot that is out
        // finishes and its votes all count — there is no mid-ballot cancel, by design (the
        // seat threads in the scope above cannot be safely torn down mid-run).
        let live_agreement = synthesis::live_agreement(&votes, roster.len() as u32, abstained);
        if live_agreement >= APPROVAL_THRESHOLD
            || ballot >= MAX_BALLOTS
            || convened_at.elapsed() >= deadline
            || past()
        {
            break (votes, verdict);
        }

        // Below the bar with ballots remaining: surface the round, then deliberate again
        // with the tally + anonymized dissent arguments in every seat's next prompt.
        events.emit(
            wicked_apps_core::EV_COUNCIL_DELIBERATED,
            &serde_json::json!({
                "task_id": task.id,
                "round": ballot,
                // The ratio the gate actually judged (winner / live seats), not the
                // cast-only `verdict.agreement_ratio` — this event exists to explain why a
                // runoff is happening, and emitting a ratio that can sit ABOVE the threshold
                // beside it (a lost answer shrinks the cast, never the live count) would
                // read as a runoff over nothing.
                "agreement_ratio": live_agreement,
                "votes": votes.len(),
                "threshold": APPROVAL_THRESHOLD,
            }),
        );

        let matrix = synthesis::build_matrix(&votes);
        prior_tally = matrix.recommendation_counts;
        // Keyed the same way the matrix keys it (`synthesis::rec_key`), which is the same way the
        // router reads it: a vote is the option number, not the sentence explaining it. Comparing
        // full text here made a dissenter of every seat that agreed in a different sentence — and
        // since the ballot MANDATES a rationale, that was all of them but one, so `dissent` was
        // pinned at `seated - 1` no matter how the council actually voted (FINDING-056).
        let winning_key = verdict
            .winning_recommendation
            .as_deref()
            .map(synthesis::rec_key)
            .unwrap_or_default();
        dissent_arguments = votes
            .iter()
            .filter(|v| synthesis::rec_key(&v.recommendation) != winning_key)
            .filter(|v| !v.top_risk.trim().is_empty())
            .take(3)
            .map(|v| v.top_risk.clone())
            .collect();
        ballot += 1;
    };
    let winning = verdict.winning_recommendation.clone();

    // Record per-CLI ranking signals: did the seat succeed on the deciding ballot, did it
    // agree with the eventual consensus winner, and what did the whole deliberation cost?
    for (cli_key, (success, total_latency_ms)) in &signal_acc {
        // Same keying, and this one is the durable half: `agreement_with_consensus` feeds the CLI
        // ranking store, which later routing consults to pick seats. Under full-text comparison a
        // seat that voted FOR the winner but explained itself differently was recorded as having
        // disagreed — so the ranking data did not merely miss agreement, it inverted it, and every
        // council since has compounded the error into future seat selection.
        let agreement = match (&winning, votes.iter().find(|v| &v.cli == cli_key)) {
            (Some(win), Some(v)) => {
                synthesis::rec_key(&v.recommendation) == synthesis::rec_key(win)
            }
            _ => false,
        };
        rank_store.record(
            cli_key,
            work_kind,
            &RankSignal {
                success: *success,
                agreement_with_consensus: agreement,
                latency_ms: *total_latency_ms,
            },
        );
    }

    // Persist verdict + voted state (mirrored to estate as a COUNCIL_VERDICT node + edge).
    let v_for_ledger = verdict.clone();
    ledger.update(&task.id, |rec| {
        rec.verdict = Some(v_for_ledger);
        rec.state = TaskState::Voted;
    });

    // Emit signals (fire-and-forget; payload is ids + counts + ratio, never raw text).
    events.emit(
        wicked_apps_core::EV_COUNCIL_VOTED,
        &serde_json::json!({
            "task_id": task.id,
            "verdict_kind": verdict.kind,
            "consensus": verdict.consensus,
            "agreement_ratio": verdict.agreement_ratio,
            "votes": votes.len(),
            // The quorum denominator travels with the ratio. A consumer that sees only
            // `votes` cannot tell a unanimous council from a council of one survivor.
            "seated": verdict.seated,
        }),
    );
    events.emit(
        wicked_apps_core::EV_CLI_RANKED,
        &serde_json::json!({
            "task_id": task.id,
            "work_kind": work_kind,
            "updated": signal_acc.keys().collect::<Vec<_>>(),
        }),
    );
}

// The local `normalize` copy that used to live here is gone. Its own doc claimed it existed to keep
// "the agreement check consistent with the matrix" — but a copy can only hold that invariant while
// both sides agree on what a vote is, and it silently stopped holding the moment recommendations
// began keying on their option number. The worker now calls `synthesis::rec_key` directly, so the
// consistency is structural rather than asserted in a comment.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Ledger;
    use crate::types::{Confidence, NoopEventSink, RankStore, Ranking, Vote};
    use crate::EstateHandle;
    use std::sync::Mutex;
    use std::time::Duration;

    fn cli(key: &str) -> AgenticCli {
        AgenticCli {
            key: key.to_string(),
            display_name: key.to_string(),
            binary: key.to_string(),
            headless_invocation: format!("{key} {{PROMPT}}"),
            category: crate::types::Category::AgenticCoder,
            input_mode: crate::types::InputMode::PromptArg,
            version_probe: vec![],
            trust_flags: vec![],
            alt_binaries: vec![],
            confidence: crate::types::Confidence::Verified,
            enabled_for_council: true,
            seat_eligible_for_work: true,
            acp: None,
            capabilities: None,
            login_invocation: None,
            logout_invocation: None,
            governance_class: None,
            credential: None,
            free_tier: None,
            review_models: vec![],
            health: None,
        }
    }

    fn vote(cli_key: &str, rec: &str) -> Vote {
        Vote {
            cli: cli_key.to_string(),
            recommendation: rec.to_string(),
            top_risk: format!("{cli_key} risk"),
            change_my_mind: String::new(),
            disqualifier: None,
            confidence: Confidence::default(),
            provenance: String::new(),
        }
    }

    struct NoopRank;
    impl RankStore for NoopRank {
        fn record(&self, _cli: &str, _work_kind: &str, _signal: &RankSignal) {}
        fn best_for(&self, _work_kind: &str, _top: usize) -> Vec<Ranking> {
            Vec::new()
        }
    }

    /// Panics where the council does its own bookkeeping — after the ballot loop, so it is
    /// outside the per-seat `catch_unwind` and belongs to the council rather than to any seat.
    struct PanickingRank;
    impl RankStore for PanickingRank {
        fn record(&self, _cli: &str, _work_kind: &str, _signal: &RankSignal) {
            panic!("rank store exploded");
        }
        fn best_for(&self, _work_kind: &str, _top: usize) -> Vec<Ranking> {
            Vec::new()
        }
    }

    /// Panics on the post-verdict emission — the row is already `Voted` by then.
    struct PanickingEvents;
    impl EventSink for PanickingEvents {
        fn emit(&self, event: &str, _payload: &serde_json::Value) {
            if event == wicked_apps_core::EV_COUNCIL_VOTED {
                panic!("bus exploded");
            }
        }
    }

    /// Scripted deliberation: ballot 1 splits 2/1/1 (50% < 75%); on ballot 2 every seat
    /// sees the tally (ctx.ballot == 2, non-empty prior_tally) and converges on "1".
    struct ConvergingDispatcher {
        calls: Mutex<Vec<(String, u32, usize)>>, // (cli, ballot, tally_len)
    }
    impl Dispatcher for ConvergingDispatcher {
        fn dispatch(&self, _cli: &AgenticCli, _task: &CouncilTask) -> Option<Vote> {
            unreachable!("deliberation must flow through dispatch_ballot");
        }
        fn dispatch_ballot(
            &self,
            cli: &AgenticCli,
            _task: &CouncilTask,
            ctx: &BallotContext,
        ) -> Option<Vote> {
            self.calls
                .lock()
                .unwrap()
                .push((cli.key.clone(), ctx.ballot, ctx.prior_tally.len()));
            assert!(ctx.seat.is_some(), "every ballot dispatch carries a seat");
            assert!(
                (ctx.approval_threshold - APPROVAL_THRESHOLD).abs() < f32::EPSILON,
                "voters are told the approval bar"
            );
            let rec = if ctx.ballot == 1 {
                match cli.key.as_str() {
                    "a" | "b" => "1 — fits",
                    "c" => "2 — other",
                    _ => "3 — third",
                }
            } else {
                "1 — fits"
            };
            Some(vote(&cli.key, rec))
        }
    }

    fn worker_with(dispatcher: Arc<dyn Dispatcher + Send + Sync>, keys: &[&str]) -> Worker {
        worker_with_parts(
            dispatcher,
            Arc::new(NoopRank),
            Arc::new(NoopEventSink),
            keys,
        )
    }

    fn worker_with_parts(
        dispatcher: Arc<dyn Dispatcher + Send + Sync>,
        rank_store: Arc<dyn RankStore + Send + Sync>,
        events: Arc<dyn EventSink + Send + Sync>,
        keys: &[&str],
    ) -> Worker {
        let estate = EstateHandle::in_memory().expect("estate");
        Worker::new(
            Ledger::new(estate),
            dispatcher,
            rank_store,
            events,
            keys.iter().map(|k| cli(k)).collect(),
            "general",
        )
        // Hermetic: `Worker::new` reads WICKED_COUNCIL_DEADLINE_SECS, and these tests assert
        // BALLOT-count behavior — a tight deadline exported in a developer's or CI's
        // environment must not be able to end a deliberation early and flip an assertion.
        // Tests about the deadline itself override this again with their own value.
        .with_deadline(Duration::from_secs(600))
        // Hermetic for the same reason: the shipped stagger would add seconds to every ballot.
        .with_stagger(Duration::ZERO)
    }

    fn task() -> CouncilTask {
        CouncilTask {
            id: "t-deliberate".into(),
            topic: "pick a profile".into(),
            options: vec!["one".into(), "two".into(), "three".into()],
            criteria: vec!["general".into()],
            session_id: "s".into(),
        }
    }

    #[test]
    fn fragmented_first_ballot_converges_on_runoff() {
        let dispatcher = Arc::new(ConvergingDispatcher {
            calls: Mutex::new(Vec::new()),
        });
        let worker = worker_with(dispatcher.clone(), &["a", "b", "c", "d"]);
        let id = worker.queue_blocking(task());
        let status = worker.poll(&id).expect("status");

        assert_eq!(status.state, TaskState::Voted);
        let verdict = status.verdict.expect("verdict");
        assert!(
            verdict.agreement_ratio >= APPROVAL_THRESHOLD,
            "runoff converged: {}",
            verdict.agreement_ratio
        );

        let calls = dispatcher.calls.lock().unwrap();
        // 4 seats × 2 ballots — the runoff re-polled everyone.
        assert_eq!(calls.len(), 8, "two full ballots dispatched: {calls:?}");
        // Ballot-1 calls carry no tally; ballot-2 calls carry the prior tally.
        assert!(calls
            .iter()
            .all(|(_, b, tally)| if *b == 1 { *tally == 0 } else { *tally > 0 }));
    }

    /// A unanimous (or above-bar) first ballot never triggers a runoff.
    struct UnanimousDispatcher;
    impl Dispatcher for UnanimousDispatcher {
        fn dispatch(&self, _cli: &AgenticCli, _task: &CouncilTask) -> Option<Vote> {
            unreachable!("deliberation must flow through dispatch_ballot");
        }
        fn dispatch_ballot(
            &self,
            cli: &AgenticCli,
            _task: &CouncilTask,
            ctx: &BallotContext,
        ) -> Option<Vote> {
            assert_eq!(ctx.ballot, 1, "no runoff should run above the bar");
            Some(vote(&cli.key, "2 — best"))
        }
    }

    #[test]
    fn above_bar_first_ballot_needs_no_runoff() {
        let worker = worker_with(Arc::new(UnanimousDispatcher), &["a", "b", "c"]);
        let id = worker.queue_blocking(task());
        let status = worker.poll(&id).expect("status");
        assert_eq!(status.state, TaskState::Voted);
        assert!(status.verdict.expect("verdict").agreement_ratio >= APPROVAL_THRESHOLD);
    }

    /// Deliberation terminates at MAX_BALLOTS even when the council never converges,
    /// and the final plurality verdict stands.
    struct NeverConvergesDispatcher {
        ballots_seen: Mutex<u32>,
    }
    impl Dispatcher for NeverConvergesDispatcher {
        fn dispatch(&self, _cli: &AgenticCli, _task: &CouncilTask) -> Option<Vote> {
            unreachable!("deliberation must flow through dispatch_ballot");
        }
        fn dispatch_ballot(
            &self,
            cli: &AgenticCli,
            _task: &CouncilTask,
            ctx: &BallotContext,
        ) -> Option<Vote> {
            let mut seen = self.ballots_seen.lock().unwrap();
            *seen = (*seen).max(ctx.ballot);
            // Everyone votes for themselves forever — permanent 25% fragmentation.
            let rec = match cli.key.as_str() {
                "a" => "1 — mine",
                "b" => "2 — mine",
                "c" => "3 — mine",
                _ => "4 — mine",
            };
            Some(vote(&cli.key, rec))
        }
    }

    #[test]
    fn never_converging_council_stops_at_max_ballots_with_plurality() {
        let dispatcher = Arc::new(NeverConvergesDispatcher {
            ballots_seen: Mutex::new(0),
        });
        let worker = worker_with(dispatcher.clone(), &["a", "b", "c", "d"]);
        let id = worker.queue_blocking(task());
        let status = worker.poll(&id).expect("status");

        assert_eq!(status.state, TaskState::Voted, "plurality still resolves");
        let verdict = status.verdict.expect("verdict");
        assert!(verdict.agreement_ratio < APPROVAL_THRESHOLD);
        assert!(verdict.winning_recommendation.is_some());
        assert_eq!(
            *dispatcher.ballots_seen.lock().unwrap(),
            MAX_BALLOTS,
            "deliberation capped at MAX_BALLOTS"
        );
    }

    /// Sleeps a fixed span per seat so wall clock distinguishes concurrent from sequential.
    struct SlowDispatcher {
        per_seat: std::time::Duration,
        peak_concurrent: Arc<Mutex<usize>>,
        in_flight: Arc<Mutex<usize>>,
    }
    impl Dispatcher for SlowDispatcher {
        fn dispatch(&self, cli: &AgenticCli, _task: &CouncilTask) -> Option<Vote> {
            {
                let mut n = self.in_flight.lock().unwrap();
                *n += 1;
                let mut peak = self.peak_concurrent.lock().unwrap();
                *peak = (*peak).max(*n);
            }
            std::thread::sleep(self.per_seat);
            *self.in_flight.lock().unwrap() -= 1;
            Some(vote(&cli.key, "2 — best"))
        }
    }

    #[test]
    fn a_ballot_costs_its_slowest_seat_not_the_sum_of_them() {
        // The council used to dispatch seats one after another, so a ballot cost the SUM of its
        // seats and a below-bar ballot multiplied that by the ballot count. On the shipped 3-seat
        // roster that was 4m30s to route 3 units, against a 30s budget.
        let per_seat = std::time::Duration::from_millis(300);
        let peak = Arc::new(Mutex::new(0usize));
        let dispatcher = Arc::new(SlowDispatcher {
            per_seat,
            peak_concurrent: peak.clone(),
            in_flight: Arc::new(Mutex::new(0)),
        });
        let worker = worker_with(dispatcher, &["a", "b", "c", "d"]);

        let started = Instant::now();
        let id = worker.queue_blocking(task());
        let elapsed = started.elapsed();

        assert_eq!(worker.poll(&id).expect("status").state, TaskState::Voted);
        assert_eq!(
            *peak.lock().unwrap(),
            4,
            "every seat on the ballot must be in flight at once"
        );
        // Sequential would be 4 x 300ms = 1.2s. Concurrent is one 300ms span plus overhead;
        // the ceiling sits between the two so neither a slow CI box nor a partial regression
        // (say, two-at-a-time) can pass.
        assert!(
            elapsed < per_seat * 3,
            "a ballot must cost its slowest seat, not the sum: {elapsed:?}"
        );
    }

    /// Records when each seat's ballot was dispatched; every seat agrees, so one ballot ends it.
    struct StartRecorder {
        starts: Mutex<Vec<(String, Instant)>>,
    }
    impl Dispatcher for StartRecorder {
        fn dispatch(&self, cli: &AgenticCli, _task: &CouncilTask) -> Option<Vote> {
            self.starts
                .lock()
                .unwrap()
                .push((cli.key.clone(), Instant::now()));
            Some(vote(&cli.key, "1 — fits"))
        }
    }

    #[test]
    fn seat_spawns_are_staggered_not_simultaneous() {
        // Operator ruling 2026-10-11: a council never forks its whole roster in one instant.
        // Seat i opens its ballot no earlier than i x stagger after the ballot opened. Measured
        // from one reference taken before the council is queued, and `sleep` never returns
        // early, so the lower bounds hold however the scheduler orders the threads.
        let stagger = Duration::from_millis(120);
        let rec = Arc::new(StartRecorder {
            starts: Mutex::new(Vec::new()),
        });
        let worker = worker_with(rec.clone(), &["a", "b", "c"]).with_stagger(stagger);
        let opened = Instant::now();
        let id = worker.queue_blocking(task());
        assert_eq!(worker.poll(&id).expect("status").state, TaskState::Voted);

        let starts = rec.starts.lock().unwrap().clone();
        assert_eq!(starts.len(), 3, "one ballot, three seats: {starts:?}");
        let at = |k: &str| starts.iter().find(|(c, _)| c == k).expect(k).1;
        assert!(at("b").duration_since(opened) >= stagger, "{starts:?}");
        assert!(at("c").duration_since(opened) >= stagger * 2, "{starts:?}");
    }

    #[test]
    fn the_stagger_spread_is_capped_however_large_the_setting() {
        // 9 seats x 30 s would start the last seat 240 s late, past the 180 s deadline.
        for seats in 0..=9usize {
            for ms in [0u64, 3_000, 30_000] {
                let eff = effective_stagger(Duration::from_millis(ms), seats);
                let gaps = seats.saturating_sub(1) as u32;
                assert!(
                    eff <= Duration::from_millis(ms),
                    "never larger than the setting"
                );
                assert!(
                    eff * gaps <= MAX_STAGGER_SPREAD,
                    "{seats} seats, {ms} ms: {eff:?}"
                );
            }
        }
        // The shipped default on the shipped size is untouched.
        assert_eq!(
            effective_stagger(Duration::from_millis(3_000), 3),
            Duration::from_millis(3_000)
        );
    }

    /// Panics on one named seat; every other seat votes.
    struct PanickingSeatDispatcher {
        victim: String,
    }
    impl Dispatcher for PanickingSeatDispatcher {
        fn dispatch(&self, cli: &AgenticCli, _task: &CouncilTask) -> Option<Vote> {
            assert!(cli.key != self.victim, "seat {} is a crash test", cli.key);
            Some(vote(&cli.key, "2 — best"))
        }
    }

    /// Records what the ranking store was actually told, so a test can assert on the signal
    /// rather than on the code path that produces it.
    #[derive(Default)]
    struct RecordingRank {
        seen: Mutex<Vec<(String, bool, u64)>>,
    }
    impl RankStore for RecordingRank {
        fn record(&self, cli: &str, _work_kind: &str, signal: &RankSignal) {
            self.seen
                .lock()
                .unwrap()
                .push((cli.to_string(), signal.success, signal.latency_ms));
        }
        fn best_for(&self, _work_kind: &str, _top: usize) -> Vec<Ranking> {
            Vec::new()
        }
    }

    /// Panics only AFTER burning measurable time, which is the case that matters: a seat that
    /// unwinds instantly is indistinguishable from one that was never charged for its work.
    struct SlowThenPanickingDispatcher {
        victim: String,
        work: Duration,
    }
    impl Dispatcher for SlowThenPanickingDispatcher {
        fn dispatch(&self, cli: &AgenticCli, _task: &CouncilTask) -> Option<Vote> {
            std::thread::sleep(self.work);
            assert!(cli.key != self.victim, "seat {} is a crash test", cli.key);
            Some(vote(&cli.key, "2 — best"))
        }
    }

    #[test]
    fn a_panicking_seat_is_still_charged_for_the_time_it_burned() {
        // A failed seat that reports zero latency is not merely missing data - the ranking signal
        // sums it, so the seat looks FASTER than every seat that succeeded. That is a lie in the
        // flattering direction, and it biases future routing toward the CLI that crashed.
        const WORK: Duration = Duration::from_millis(150);
        let rank = Arc::new(RecordingRank::default());
        let estate = EstateHandle::in_memory().expect("estate");
        let worker = Worker::new(
            Ledger::new(estate),
            Arc::new(SlowThenPanickingDispatcher {
                victim: "b".to_string(),
                work: WORK,
            }),
            rank.clone(),
            Arc::new(NoopEventSink),
            ["a", "b", "c"].iter().map(|k| cli(k)).collect(),
            "general",
        )
        // Hermetic against an exported WICKED_COUNCIL_DEADLINE_SECS, like `worker_with_parts`.
        .with_deadline(Duration::from_secs(600))
        .with_stagger(Duration::ZERO);
        let id = worker.queue_blocking(task());
        worker.poll(&id).expect("the council must still resolve");

        let seen = rank.seen.lock().unwrap().clone();
        let (_, success, latency_ms) = seen
            .iter()
            .find(|(k, _, _)| k == "b")
            .expect("the panicking seat must still be ranked: {seen:?}");
        assert!(!success, "the seat failed");
        assert!(
            *latency_ms >= WORK.as_millis() as u64,
            "a seat that worked for {WORK:?} before panicking must not be ranked as instant, \
             got {latency_ms}ms"
        );
    }

    /// One seat "answers" with a hollow exit-0 vote (tolerant parsing: empty recommendation);
    /// the rest cast real ballots.
    struct HollowSeatDispatcher {
        victim: String,
    }
    impl Dispatcher for HollowSeatDispatcher {
        fn dispatch(&self, cli: &AgenticCli, _task: &CouncilTask) -> Option<Vote> {
            if cli.key == self.victim {
                Some(vote(&cli.key, ""))
            } else {
                Some(vote(&cli.key, "2 — best"))
            }
        }
    }

    #[test]
    fn a_hollow_vote_is_not_ranked_as_a_success() {
        // `RankSignal::success` is documented as "did the CLI produce a USABLE vote?", and the
        // dispatcher's health gate already counts a hollow exit-0 as a failure. Ranking it as
        // a success would split the two: the same return penalized on one axis and promoted on
        // the other, biasing `best_for` toward CLIs that exit 0 without answering.
        let rank = Arc::new(RecordingRank::default());
        let worker = worker_with_parts(
            Arc::new(HollowSeatDispatcher {
                victim: "b".to_string(),
            }),
            rank.clone(),
            Arc::new(NoopEventSink),
            &["a", "b", "c"],
        );
        let id = worker.queue_blocking(task());
        assert_eq!(worker.poll(&id).expect("status").state, TaskState::Voted);

        let seen = rank.seen.lock().unwrap().clone();
        let (_, success, _) = seen
            .iter()
            .find(|(k, _, _)| k == "b")
            .expect("the hollow seat is still ranked");
        assert!(
            !success,
            "an exit-0 with no usable ballot must not count as a ranking success: {seen:?}"
        );
        assert!(
            seen.iter()
                .filter(|(k, _, _)| k != "b")
                .all(|(_, success, _)| *success),
            "the seats that actually answered still rank as successes: {seen:?}"
        );
    }

    #[test]
    fn a_panicking_seat_degrades_itself_not_the_council() {
        // Seats run on their own threads now. An unwinding seat that reached the council thread
        // would abort the whole distribution over one bad CLI - the opposite of what a quorum is
        // for - so it is caught and recorded as that seat's failure.
        let worker = worker_with(
            Arc::new(PanickingSeatDispatcher {
                victim: "b".to_string(),
            }),
            &["a", "b", "c"],
        );
        let id = worker.queue_blocking(task());
        let status = worker.poll(&id).expect("the council must still resolve");

        assert_eq!(status.state, TaskState::Voted);
        assert_eq!(status.returned, 2, "the surviving seats still voted");
        let failed: Vec<&str> = status
            .seat_failures
            .iter()
            .map(|f| f.cli.as_str())
            .collect();
        assert_eq!(failed, vec!["b"], "the panicking seat is named: {failed:?}");
        assert_eq!(
            status.seat_failures[0].failure.kind,
            SeatFailureKind::Panicked
        );
    }
    #[test]
    fn a_council_that_panics_degrades_its_own_unit_instead_of_aborting_the_caller() {
        // `queue_blocking` used to end in `.expect("worker thread panicked")` on the production
        // distribute path, so one unit's council taking down its thread took the whole
        // distribution with it — the opposite of what a quorum is for (FINDING-026 E).
        let worker = worker_with_parts(
            Arc::new(UnanimousDispatcher),
            Arc::new(PanickingRank),
            Arc::new(NoopEventSink),
            &["a", "b", "c"],
        );

        // Returns normally. The assertion is that this line is reached at all.
        let id = worker.queue_blocking(task());

        let status = worker
            .poll(&id)
            .expect("a panicked council still has a row");
        assert_eq!(
            status.state,
            TaskState::Failed,
            "a dead council must not be left mid-lifecycle: {status:?}"
        );
        assert_eq!(
            status.failure_detail.as_deref(),
            Some("rank store exploded"),
            "the panic message is the only account of what happened — it must survive: {status:?}"
        );
        assert!(
            status.seat_failures.is_empty(),
            "the seats all voted; the failure is the council's own and must not be pinned on              them: {status:?}"
        );
    }

    #[test]
    fn a_panic_after_the_verdict_is_recorded_without_discarding_the_verdict() {
        // The council reached a real decision and then unwound on the way out (emission, here).
        // Overwriting `Voted` with `Failed` would trade a lost diagnostic for a lost RESULT.
        let worker = worker_with_parts(
            Arc::new(UnanimousDispatcher),
            Arc::new(NoopRank),
            Arc::new(PanickingEvents),
            &["a", "b", "c"],
        );
        let id = worker.queue_blocking(task());

        let status = worker.poll(&id).expect("status");
        assert_eq!(
            status.state,
            TaskState::Voted,
            "the verdict was reached before the panic and stands: {status:?}"
        );
        assert!(status.verdict.is_some(), "{status:?}");
        assert_eq!(
            status.failure_detail.as_deref(),
            Some("bus exploded"),
            "a completed-then-panicked council is still visible as one: {status:?}"
        );
    }

    #[test]
    fn a_detached_council_that_panics_still_closes_out_its_row() {
        // `queue` detaches — nobody joins the handle — so catching the unwind at the JOIN would
        // have left this path's rows stranded at `Running` forever, reported to whoever polled
        // as "still running" rather than as a crash.
        let worker = worker_with_parts(
            Arc::new(UnanimousDispatcher),
            Arc::new(PanickingRank),
            Arc::new(NoopEventSink),
            &["a", "b", "c"],
        );
        let (id, handle) = worker.queue(task());
        // Join only to make the test deterministic; the catch under test is in the thread body,
        // not here — this test would pass identically if the handle were dropped and polled.
        let _ = handle.join();

        let status = worker.poll(&id).expect("status");
        assert_eq!(status.state, TaskState::Failed, "{status:?}");
        assert_eq!(
            status.failure_detail.as_deref(),
            Some("rank store exploded")
        );
    }

    /// Panics with a payload that spans lines, the way `panic!("{:#?}", x)` does.
    struct MultilinePanicRank;
    impl RankStore for MultilinePanicRank {
        fn record(&self, _cli: &str, _work_kind: &str, _signal: &RankSignal) {
            panic!("rank store exploded:\n  cause: disk full\n  path:   /var/db\n");
        }
        fn best_for(&self, _work_kind: &str, _top: usize) -> Vec<Ranking> {
            Vec::new()
        }
    }

    #[test]
    fn a_multiline_panic_is_flattened_before_it_is_persisted() {
        // `failure_detail` is spliced into degrade reasons, which are rendered on single lines
        // (events, logs, the studio). A raw multi-line payload would break the line those
        // consumers assume, so it is flattened at capture rather than at each render site.
        let worker = worker_with_parts(
            Arc::new(UnanimousDispatcher),
            Arc::new(MultilinePanicRank),
            Arc::new(NoopEventSink),
            &["a", "b", "c"],
        );
        let (id, handle) = worker.queue(task());
        let _ = handle.join();

        let detail = worker
            .poll(&id)
            .expect("status")
            .failure_detail
            .expect("a panic must record its detail");
        assert_eq!(
            detail, "rank store exploded: cause: disk full path: /var/db",
            "runs of whitespace collapse to one space and the message stays on one line"
        );
        assert!(
            !detail.contains('\n'),
            "detail must be single-line: {detail:?}"
        );
    }

    /// Records the ranking store's *agreement* signal per seat. (`RecordingRank` above captures
    /// success/latency instead — this is the same store seen through the other field.)
    struct AgreementRank {
        seen: Mutex<Vec<(String, bool)>>,
    }
    impl RankStore for AgreementRank {
        fn record(&self, cli: &str, _work_kind: &str, signal: &RankSignal) {
            self.seen
                .lock()
                .unwrap()
                .push((cli.to_string(), signal.agreement_with_consensus));
        }
        fn best_for(&self, _work_kind: &str, _top: usize) -> Vec<Ranking> {
            Vec::new()
        }
    }

    /// Every seat explains itself in its own words on both ballots — which is what the ballot
    /// asks for. Ballot 1 splits 2/1/1 by option; ballot 2 is unanimous on option 1.
    struct DistinctRationalesDispatcher {
        ballot2_dissent: Mutex<Vec<String>>,
    }
    impl Dispatcher for DistinctRationalesDispatcher {
        fn dispatch(&self, _cli: &AgenticCli, _task: &CouncilTask) -> Option<Vote> {
            unreachable!("deliberation must flow through dispatch_ballot");
        }
        fn dispatch_ballot(
            &self,
            cli: &AgenticCli,
            _task: &CouncilTask,
            ctx: &BallotContext,
        ) -> Option<Vote> {
            if ctx.ballot == 1 {
                let rec = match cli.key.as_str() {
                    "a" => "1 — alpha's own phrasing",
                    "b" => "1 — worded nothing like alpha",
                    "c" => "2 — a different option entirely",
                    _ => "3 — a third option",
                };
                Some(vote(&cli.key, rec))
            } else {
                *self.ballot2_dissent.lock().unwrap() = ctx.dissent_arguments.clone();
                Some(vote(&cli.key, &format!("1 — {}'s runoff wording", cli.key)))
            }
        }
    }

    #[test]
    fn agreeing_in_different_words_is_neither_dissent_nor_a_ranking_penalty() {
        // The worker's two recommendation comparisons are the other half of FINDING-056: the
        // matrix counted votes by option number while the worker still compared whole sentences,
        // so a seat that voted WITH the winner in its own words was filed as a dissenter and
        // recorded in the ranking store as having disagreed.
        let dispatcher = Arc::new(DistinctRationalesDispatcher {
            ballot2_dissent: Mutex::new(Vec::new()),
        });
        let rank = Arc::new(AgreementRank {
            seen: Mutex::new(Vec::new()),
        });
        let worker = worker_with_parts(
            dispatcher.clone(),
            rank.clone(),
            Arc::new(NoopEventSink),
            &["a", "b", "c", "d"],
        );
        let id = worker.queue_blocking(task());
        let status = worker.poll(&id).expect("status");
        assert_eq!(status.state, TaskState::Voted);

        // Ballot 1 was 2/4 on option 1 — under the bar, so a runoff ran and carried dissent into
        // it. `b` agreed with `a` on the option, so only the seats that named OTHER options are
        // dissenters. Comparing full text made a dissenter of `b` too.
        let dissent = dispatcher.ballot2_dissent.lock().unwrap().clone();
        assert!(
            dissent.contains(&"c risk".to_string()) && dissent.contains(&"d risk".to_string()),
            "seats naming other options dissent: {dissent:?}"
        );
        assert!(
            !dissent.contains(&"b risk".to_string()),
            "b voted for the winning option and must not be quoted as dissent: {dissent:?}"
        );

        // The durable half: ballot 2 was unanimous on option 1 in four different sentences, so
        // every seat agreed with the consensus. Under full-text comparison only the seat whose
        // wording happened to become the winner's display would have scored `true`.
        let seen = rank.seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 4, "one signal per seat: {seen:?}");
        assert!(
            seen.iter().all(|(_, agreed)| *agreed),
            "all four voted option 1: {seen:?}"
        );
    }

    /// Some seats vote, some abstain the way the real dispatcher's health gate reports a
    /// benched seat (a `Benched` failure, no subprocess behind it), and some FAIL the way a
    /// live seat does (a timeout — an answer lost, not an abstention). Ballot 1 votes come
    /// from `first_ballot`; any later ballot converges on option 1, so a council that
    /// re-deliberates terminates and the test can read how many rounds it took.
    struct BenchedSeatsDispatcher {
        benched: Vec<&'static str>,
        failed: Vec<&'static str>,
        first_ballot: fn(&str) -> &'static str,
        max_ballot: Mutex<u32>,
    }
    impl Dispatcher for BenchedSeatsDispatcher {
        fn dispatch(&self, _cli: &AgenticCli, _task: &CouncilTask) -> Option<Vote> {
            unreachable!("deliberation must flow through dispatch_ballot_detailed");
        }
        fn dispatch_ballot_detailed(
            &self,
            cli: &AgenticCli,
            _task: &CouncilTask,
            ctx: &BallotContext,
        ) -> DispatchOutcome {
            {
                let mut max = self.max_ballot.lock().unwrap();
                *max = (*max).max(ctx.ballot);
            }
            if self.benched.contains(&cli.key.as_str()) {
                return DispatchOutcome::Failed(SeatFailure::new(
                    SeatFailureKind::Benched,
                    "seat benched after consecutive failures",
                ));
            }
            if self.failed.contains(&cli.key.as_str()) {
                return DispatchOutcome::Failed(SeatFailure::new(
                    SeatFailureKind::TimedOut,
                    "exceeded the dispatch budget",
                ));
            }
            let rec = if ctx.ballot == 1 {
                (self.first_ballot)(&cli.key)
            } else {
                "1 — converged"
            };
            DispatchOutcome::Voted(vote(&cli.key, rec))
        }
    }

    #[test]
    fn a_benched_abstention_does_not_reopen_deliberation() {
        // Six seats: e dissents, f is benched. The 4A/1B among the five LIVE seats must land
        // the same winner in the same single ballot as the full-roster 5A/1B control — a
        // benched seat abstained, it did not lose the council its quorum, and re-opening
        // deliberation over it would re-ask the seats that already agreed and re-abstain the
        // benched one, round after round (the measured shape: one dead seat forcing runoffs).
        //
        // The arithmetic this pins is the DENOMINATOR: 4 of 5 live = 80% clears the bar, while
        // 4 of 6 seated = 67% does not — an exit measured against the seated count would send
        // this council to a runoff and turn `max_ballot == 1` below red.
        let dissent_ballot = |key: &str| -> &'static str {
            if key == "e" {
                "2 — other"
            } else {
                "1 — fits"
            }
        };
        let abstaining = Arc::new(BenchedSeatsDispatcher {
            benched: vec!["f"],
            failed: vec![],
            first_ballot: dissent_ballot,
            max_ballot: Mutex::new(0),
        });
        let worker = worker_with(abstaining.clone(), &["a", "b", "c", "d", "e", "f"]);
        let id = worker.queue_blocking(task());
        let status = worker.poll(&id).expect("status");
        assert_eq!(status.state, TaskState::Voted);
        let verdict = status.verdict.expect("verdict");

        let full = Arc::new(BenchedSeatsDispatcher {
            benched: vec![],
            failed: vec![],
            first_ballot: dissent_ballot,
            max_ballot: Mutex::new(0),
        });
        let full_worker = worker_with(full.clone(), &["a", "b", "c", "d", "e", "f"]);
        let full_id = full_worker.queue_blocking(task());
        let full_verdict = full_worker
            .poll(&full_id)
            .expect("status")
            .verdict
            .expect("verdict");

        assert_eq!(
            *abstaining.max_ballot.lock().unwrap(),
            1,
            "one ballot — the abstention must not re-open deliberation"
        );
        assert_eq!(*full.max_ballot.lock().unwrap(), 1, "control: one ballot");
        assert_eq!(
            synthesis::rec_key(verdict.winning_recommendation.as_deref().expect("winner")),
            synthesis::rec_key(
                full_verdict
                    .winning_recommendation
                    .as_deref()
                    .expect("winner")
            ),
            "the abstention must not change WHO wins"
        );
        assert!(
            verdict.consensus,
            "4 of the 5 live seats is a strict majority: {verdict:?}"
        );
        // The abstention is on the record as one, not silently missing.
        assert_eq!(status.seat_failures.len(), 1);
        assert_eq!(status.seat_failures[0].cli, "f");
        assert_eq!(
            status.seat_failures[0].failure.kind,
            SeatFailureKind::Benched
        );
    }

    /// (core#461) Seat f fails round 1 on a quota refusal — a LIVE failure, it counts against the
    /// bar — the live seats split so the council runs a runoff, and on round 2 the dispatcher's
    /// health gate benches f. The latest round (`seat_failures`) is then the abstention alone —
    /// exactly what the engine's run-level bench used to read as "no evidence" (smoke S04: codex
    /// `r1 not_logged_in ×4, r2 benched`, copilot `r1 quota_exhausted ×4, r2 benched`, both
    /// routed). The history keeps the round-1 cause beside it.
    struct DeadThenBenchedDispatcher;
    impl Dispatcher for DeadThenBenchedDispatcher {
        fn dispatch(&self, _cli: &AgenticCli, _task: &CouncilTask) -> Option<Vote> {
            unreachable!("deliberation must flow through dispatch_ballot_detailed");
        }
        fn dispatch_ballot_detailed(
            &self,
            cli: &AgenticCli,
            _task: &CouncilTask,
            ctx: &BallotContext,
        ) -> DispatchOutcome {
            if cli.key == "f" {
                return DispatchOutcome::Failed(if ctx.ballot == 1 {
                    SeatFailure::new(SeatFailureKind::NonZeroExit, "exit 1").with_output(
                        "",
                        "Error: You have exceeded your monthly quota for premium requests.",
                    )
                } else {
                    SeatFailure::new(
                        SeatFailureKind::Benched,
                        "seat benched after consecutive failures",
                    )
                });
            }
            // Round 1: a, b, c → option 1; d, e → option 2 — 3 of 6 seated (one live failure,
            // no abstention) is 50%, below the bar. Every later round converges on option 1.
            let rec = if ctx.ballot == 1 && !matches!(cli.key.as_str(), "a" | "b" | "c") {
                "2 — other"
            } else {
                "1 — fits"
            };
            DispatchOutcome::Voted(vote(&cli.key, rec))
        }
    }

    #[test]
    fn every_ballots_seat_failures_are_kept_beside_the_latest_round() {
        let worker = worker_with(
            Arc::new(DeadThenBenchedDispatcher),
            &["a", "b", "c", "d", "e", "f"],
        );
        let id = worker.queue_blocking(task());
        let status = worker.poll(&id).expect("status");
        assert_eq!(status.state, TaskState::Voted);
        assert_eq!(
            status.seat_failure_history.len(),
            2,
            "a runoff ran: {:?}",
            status.seat_failure_history
        );
        let r1 = &status.seat_failure_history[0];
        assert_eq!(r1.len(), 1, "round 1: {r1:?}");
        assert_eq!(r1[0].cli, "f");
        assert_eq!(r1[0].failure.kind, SeatFailureKind::NonZeroExit);
        assert_eq!(
            r1[0].failure.reason,
            Some(crate::types::SeatFailureReason::QuotaExhausted),
            "the round-1 cause is classified and KEPT"
        );
        let r2 = &status.seat_failure_history[1];
        assert_eq!(r2.len(), 1, "round 2: {r2:?}");
        assert_eq!(r2[0].cli, "f");
        assert_eq!(r2[0].failure.kind, SeatFailureKind::Benched);
        assert_eq!(
            status.seat_failures, *r2,
            "`seat_failures` is still the latest round — existing readers see what they saw"
        );
    }

    #[test]
    fn a_real_split_among_live_seats_still_redeliberates() {
        // 2-2 among the live seats with two benched: a genuine disagreement, not a quorum
        // artifact. Abstentions must not hand either side the bar — the council goes to a
        // runoff exactly as a full-roster split would.
        let dispatcher = Arc::new(BenchedSeatsDispatcher {
            benched: vec!["e", "f"],
            failed: vec![],
            first_ballot: |key| match key {
                "a" | "b" => "1 — fits",
                _ => "2 — other",
            },
            max_ballot: Mutex::new(0),
        });
        let worker = worker_with(dispatcher.clone(), &["a", "b", "c", "d", "e", "f"]);
        let id = worker.queue_blocking(task());
        let status = worker.poll(&id).expect("status");
        assert_eq!(status.state, TaskState::Voted);
        assert!(
            *dispatcher.max_ballot.lock().unwrap() >= 2,
            "a genuine split among the live seats must still re-deliberate"
        );
    }

    #[test]
    fn a_lone_survivor_below_the_floor_degrades_in_one_ballot_without_consensus() {
        // Five of six benched. The lone vote is a 100% agreement ratio among the cast, so
        // deliberation does not re-open (there is no one new to ask) — but it is NOT a
        // consensus: below the answering floor the council degrades honestly, and the
        // plurality stands for routing.
        let dispatcher = Arc::new(BenchedSeatsDispatcher {
            benched: vec!["b", "c", "d", "e", "f"],
            failed: vec![],
            first_ballot: |_| "1 — fits",
            max_ballot: Mutex::new(0),
        });
        let worker = worker_with(dispatcher.clone(), &["a", "b", "c", "d", "e", "f"]);
        let id = worker.queue_blocking(task());
        let status = worker.poll(&id).expect("status");
        assert_eq!(
            status.state,
            TaskState::Voted,
            "the plurality still resolves"
        );
        assert_eq!(
            *dispatcher.max_ballot.lock().unwrap(),
            1,
            "a runoff would re-ask one seat and re-abstain five — nothing to gain"
        );
        let verdict = status.verdict.expect("verdict");
        assert!(
            !verdict.consensus,
            "1 answering seat of 6 convened is below the floor: {verdict:?}"
        );
        assert!(
            verdict.kind.contains("quorum lost"),
            "the record must name what was lost: {:?}",
            verdict.kind
        );
        assert!(
            verdict
                .winning_recommendation
                .as_deref()
                .expect("the plurality stands")
                .starts_with('1'),
            "{verdict:?}"
        );
    }

    #[test]
    fn a_fully_live_majority_below_the_bar_still_redeliberates() {
        // Five seats, everyone answers, 3A/2B: a strict majority — and 15 points below the
        // 75% approval bar. The bar is the decision procedure the voters are told about, and
        // with no abstentions in play NOTHING here may move: this council deliberates again,
        // exactly as it did before seat health existed. This is the mutation-killer for the
        // loop-exit — any exit softer than the bar (a strict-majority-of-live test, say)
        // halts this council in one ballot at 60% and turns the assertion red.
        let dispatcher = Arc::new(BenchedSeatsDispatcher {
            benched: vec![],
            failed: vec![],
            first_ballot: |key| match key {
                "a" | "b" | "c" => "1 — fits",
                _ => "2 — other",
            },
            max_ballot: Mutex::new(0),
        });
        let worker = worker_with(dispatcher.clone(), &["a", "b", "c", "d", "e"]);
        let id = worker.queue_blocking(task());
        let status = worker.poll(&id).expect("status");
        assert_eq!(status.state, TaskState::Voted);
        assert!(
            *dispatcher.max_ballot.lock().unwrap() >= 2,
            "a fully-live 3A/2B is below the 75% bar and must re-deliberate"
        );
    }

    #[test]
    fn a_lost_answer_still_counts_against_the_bar() {
        // Six seats: f is benched (abstains), e times out (an answer LOST), and the cast
        // splits 3A/1B. Of the seats that answered the winner has exactly 75% — but the bar
        // is measured against the LIVE council, and e is live: it was asked, it may have been
        // the dissent that mattered, and 3 of 5 live is 60%. The council re-deliberates,
        // giving e another chance to answer — and if e keeps failing, the health gate benches
        // it and only THEN does it stop counting. An exit measured against the votes cast
        // would close this council in one ballot and turn the assertion red.
        let dispatcher = Arc::new(BenchedSeatsDispatcher {
            benched: vec!["f"],
            failed: vec!["e"],
            first_ballot: |key| match key {
                "a" | "b" | "c" => "1 — fits",
                _ => "2 — other",
            },
            max_ballot: Mutex::new(0),
        });
        let worker = worker_with(dispatcher.clone(), &["a", "b", "c", "d", "e", "f"]);
        let id = worker.queue_blocking(task());
        let status = worker.poll(&id).expect("status");
        assert_eq!(status.state, TaskState::Voted);
        assert!(
            *dispatcher.max_ballot.lock().unwrap() >= 2,
            "3 of 5 live seats is below the bar however many of the CAST agreed"
        );
    }

    /// Splits 1-1 forever and burns real time per seat, so only a budget — rounds or wall
    /// clock — can end it. Records the highest ballot dispatched.
    struct SlowSplitDispatcher {
        per_seat: Duration,
        max_ballot: Mutex<u32>,
    }
    impl Dispatcher for SlowSplitDispatcher {
        fn dispatch(&self, _cli: &AgenticCli, _task: &CouncilTask) -> Option<Vote> {
            unreachable!("deliberation must flow through dispatch_ballot");
        }
        fn dispatch_ballot(
            &self,
            cli: &AgenticCli,
            _task: &CouncilTask,
            ctx: &BallotContext,
        ) -> Option<Vote> {
            {
                let mut max = self.max_ballot.lock().unwrap();
                *max = (*max).max(ctx.ballot);
            }
            std::thread::sleep(self.per_seat);
            let rec = if cli.key == "a" {
                "1 — mine"
            } else {
                "2 — mine"
            };
            Some(vote(&cli.key, rec))
        }
    }

    #[test]
    fn the_deadline_finishes_the_current_ballot_and_does_not_start_the_next() {
        // Ballot 1 outlives the deadline WHILE it runs. Precedence, pinned: the ballot in
        // flight completes and every vote in it counts (there is no mid-ballot cancel, by
        // design), the next ballot never starts, and the verdict is ballot 1's plurality —
        // the exact degrade MAX_BALLOTS produces, reached through time instead of rounds.
        let dispatcher = Arc::new(SlowSplitDispatcher {
            per_seat: Duration::from_millis(120),
            max_ballot: Mutex::new(0),
        });
        let worker =
            worker_with(dispatcher.clone(), &["a", "b"]).with_deadline(Duration::from_millis(50));
        let id = worker.queue_blocking(task());
        let status = worker.poll(&id).expect("status");

        assert_eq!(
            status.state,
            TaskState::Voted,
            "the deadline degrades to plurality, never to failure: {status:?}"
        );
        assert_eq!(
            status.returned, 2,
            "the ballot that was out finished — its votes all count"
        );
        assert_eq!(
            *dispatcher.max_ballot.lock().unwrap(),
            1,
            "the next ballot never started"
        );
        let verdict = status.verdict.expect("verdict");
        assert!(
            !verdict.consensus,
            "a 1-1 split did not become an agreement at the deadline: {verdict:?}"
        );
        assert!(
            verdict
                .winning_recommendation
                .as_deref()
                .expect("winner")
                .starts_with('1'),
            "ballot 1's plurality stands (tie-break low): {verdict:?}"
        );

        // The control: the identical split with a deadline too generous to ever fire
        // deliberates to the round cap — proving the deadline is what stopped round 2 above,
        // not the split resolving. Pinned explicitly (over the pin `worker_with` already
        // applies) so this control is hermetic against the process environment on its face:
        // only MAX_BALLOTS can end it.
        let control = Arc::new(SlowSplitDispatcher {
            per_seat: Duration::from_millis(1),
            max_ballot: Mutex::new(0),
        });
        let control_worker =
            worker_with(control.clone(), &["a", "b"]).with_deadline(Duration::from_secs(600));
        control_worker.queue_blocking(task());
        assert_eq!(
            *control.max_ballot.lock().unwrap(),
            MAX_BALLOTS,
            "without the deadline the same split runs to the round cap"
        );
    }
}
