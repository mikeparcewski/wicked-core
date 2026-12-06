//! Per-unit coalescing throttle for the live-output stream ([`crate::event::CoreEvent::UnitOutputDelta`]).
//!
//! The raw delta stream (`Command::CliOutputDelta` → `CoreEvent::CliOutputDelta`) arrives as
//! thousands of chunks per run — cheap to fan out in-process, but deliberately EXCLUDED from the
//! durable event log ([`crate::event_log`]) and too chatty to relay off-process. This module is the
//! actor-owned coalescer that turns that firehose into a bounded stream a remote consumer can
//! actually subscribe to:
//!
//! - **per unit ATTEMPT** (`(run_id, ord, attempt)` key), so parallel runs never share a buffer
//!   AND a re-dispatched unit (bumped attempt) never merges with — or mislabels — text still
//!   buffered from the superseded attempt (PR #279 review): each flush is labeled with the
//!   attempt its chunks arrived under, carried in-band from the dispatch site;
//! - **flush at most every [`FLUSH_INTERVAL`]** — OR immediately once **[`FLUSH_BYTES`]** of text
//!   is pending, whichever comes first (a unit's FIRST chunk also flushes immediately, so live
//!   output starts streaming without a startup delay);
//! - **each emitted text is at most [`FLUSH_BYTES`]**: a flush larger than that is SPLIT into
//!   consecutive deltas ([`pieces`]), so the live view carries the whole text (artifact-runs-fix:
//!   a CLI hands a whole assistant block as one chunk, and a 3 KB chat answer used to stream with
//!   `[… N bytes elided …]` in its middle). Only a single flush over [`FLUSH_MAX_BYTES`] is
//!   head+tail elided ([`elide_to`]) first — the tail is kept because fatal lines come last by
//!   convention (same argument as the `apply_step_result` denial snippet).
//!
//! State lives on the single-writer actor thread (the actor loop owns the instance); workers only
//! ever send raw chunks. A buffer that stops receiving chunks mid-window is flushed by the actor's
//! own clock once its window has passed ([`UnitOutputThrottle::flush_due`], core#2061: held text
//! used to wait for the next chunk, with no bound), and drained when the unit's result folds, its
//! run is cancelled or the engine shuts down ([`UnitOutputThrottle::drain_run`], core#2101; a
//! cancelled run's tail is emitted, not dropped; a run ended by any other path has its held text
//! released by the clock, after the run's terminal event) — so held text is never dropped.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Flush cadence floor: at most one coalesced flush per unit per this interval, unless the size
/// threshold fires first.
pub(crate) const FLUSH_INTERVAL: Duration = Duration::from_millis(500);

/// Dual-purpose 2KB bound: the pending-size threshold that forces an immediate flush, AND the
/// most any single emitted delta carries (a larger flush is split by [`pieces`]).
pub(crate) const FLUSH_BYTES: usize = 2048;

/// The most one flush may carry across its split deltas (eight of [`FLUSH_BYTES`]): a burst past
/// it (a CLI dumping a whole file) is head+tail elided to it, so one flush stays bounded.
pub(crate) const FLUSH_MAX_BYTES: usize = 8 * FLUSH_BYTES;

/// One unit's coalescing state.
struct Accum {
    /// Text received since the last flush.
    pending: String,
    /// When this unit last flushed. `None` until the first flush — which is why a unit's first
    /// chunk streams immediately instead of idling half a second.
    last_flush: Option<Instant>,
}

/// The actor's per-unit-attempt output coalescer. See the module docs for the contract.
#[derive(Default)]
pub(crate) struct UnitOutputThrottle {
    units: HashMap<(String, u32, u32), Accum>,
}

impl UnitOutputThrottle {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Append `chunk` to the `(run_id, ord, attempt)` buffer. Returns the coalesced text to emit
    /// as consecutive `UnitOutputDelta`s labeled with THIS `attempt` ([`pieces`]: each at most
    /// [`FLUSH_BYTES`], in order) when a flush is due at `now`; empty while the buffer is still
    /// accumulating inside the window. Empty chunks are a no-op: they never allocate an entry
    /// (PR #279 review).
    ///
    /// `now` is a parameter (not read internally) so the boundary behavior is testable with
    /// fabricated instants.
    pub(crate) fn push(
        &mut self,
        run_id: &str,
        ord: u32,
        attempt: u32,
        chunk: &str,
        now: Instant,
    ) -> Vec<String> {
        if chunk.is_empty() {
            return Vec::new();
        }
        let acc = self
            .units
            .entry((run_id.to_string(), ord, attempt))
            .or_insert_with(|| Accum {
                pending: String::new(),
                last_flush: None,
            });
        acc.pending.push_str(chunk);
        let due = match acc.last_flush {
            None => true, // first output of the unit — stream it immediately
            Some(t) => now.duration_since(t) >= FLUSH_INTERVAL || acc.pending.len() >= FLUSH_BYTES,
        };
        if !due {
            return Vec::new();
        }
        acc.last_flush = Some(now);
        pieces(std::mem::take(&mut acc.pending))
    }

    /// (core#2101) Append `chunk` to the `(run_id, ord, attempt)` buffer without flushing: a final
    /// drain adds a finished redaction carry here, so [`Self::drain_run`] emits it after the
    /// buffers ahead of it in `(ord, attempt)` order. Empty chunks are a no-op.
    pub(crate) fn hold(&mut self, run_id: &str, ord: u32, attempt: u32, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        self.units
            .entry((run_id.to_string(), ord, attempt))
            .or_insert_with(|| Accum {
                pending: String::new(),
                last_flush: None,
            })
            .pending
            .push_str(chunk);
    }

    /// (core#2061) Every buffer whose pending text has waited [`FLUSH_INTERVAL`] since its last
    /// flush at `now`, as `(run_id, ord, attempt, text)` deltas: each buffer's [`pieces`] in order,
    /// buffers `(run_id, ord, attempt)`-ascending. The actor calls it on every turn of its loop, so
    /// held text is released within one window even when no further chunk ever arrives.
    pub(crate) fn flush_due(&mut self, now: Instant) -> Vec<(String, u32, u32, String)> {
        let mut due: Vec<(&(String, u32, u32), &mut Accum)> = self
            .units
            .iter_mut()
            .filter(|(_, acc)| {
                !acc.pending.is_empty()
                    && acc
                        .last_flush
                        .is_none_or(|t| now.duration_since(t) >= FLUSH_INTERVAL)
            })
            .collect();
        due.sort_by(|a, b| a.0.cmp(b.0));
        let mut out = Vec::new();
        for ((run_id, ord, attempt), acc) in due {
            acc.last_flush = Some(now);
            for piece in pieces(std::mem::take(&mut acc.pending)) {
                out.push((run_id.clone(), *ord, *attempt, piece));
            }
        }
        out
    }

    /// (core#2061) When the earliest held buffer comes due for [`Self::flush_due`]; `None` when no
    /// text is held. The actor waits for its next command no longer than this.
    pub(crate) fn next_due(&self) -> Option<Instant> {
        self.units
            .values()
            .filter(|acc| !acc.pending.is_empty())
            .map(|acc| {
                acc.last_flush
                    .map_or_else(Instant::now, |t| t + FLUSH_INTERVAL)
            })
            .min()
    }

    /// (core#2101) Every run that holds text here or in `carried` (the runs with a redaction
    /// carry), sorted, each once: what the engine's shutdown drains.
    pub(crate) fn held_runs<'a>(
        &'a self,
        carried: impl Iterator<Item = &'a String>,
    ) -> Vec<String> {
        let mut runs: Vec<String> = self
            .units
            .keys()
            .map(|(run, ..)| run)
            .chain(carried)
            .cloned()
            .collect();
        runs.sort();
        runs.dedup();
        runs
    }

    /// Final drain for `run_id`: return every non-empty pending buffer as
    /// `(ord, attempt, text)` — each pending buffer as its [`pieces`], sorted `(ord, attempt)`-ascending, each labeled with the
    /// attempt its chunks arrived under — and drop ALL of the run's throttle state. Called by
    /// the actor when the worker's stream is over (the step result arrived) — so the live
    /// stream never loses its tail — and on cancel, whose tail is emitted too (core#2061).
    pub(crate) fn drain_run(&mut self, run_id: &str) -> Vec<(u32, u32, String)> {
        let mut out: Vec<(u32, u32, String)> = Vec::new();
        self.units.retain(|(rid, ord, attempt), acc| {
            if rid != run_id {
                return true;
            }
            if !acc.pending.is_empty() {
                for piece in pieces(std::mem::take(&mut acc.pending)) {
                    out.push((*ord, *attempt, piece));
                }
            }
            false
        });
        out.sort_by_key(|(ord, attempt, _)| (*ord, *attempt));
        out
    }
}

/// One flush as the deltas it is emitted in: [`elide_to`] [`FLUSH_MAX_BYTES`], then cut into
/// consecutive pieces of at most [`FLUSH_BYTES`] on char boundaries. Their concatenation is the
/// flush itself whenever it fits the bound — the normal case — so the live view loses nothing.
pub(crate) fn pieces(text: String) -> Vec<String> {
    let text = elide_to(text, FLUSH_MAX_BYTES);
    if text.len() <= FLUSH_BYTES {
        return vec![text];
    }
    let mut out = Vec::new();
    let mut rest = text.as_str();
    while !rest.is_empty() {
        let cut = if rest.len() <= FLUSH_BYTES {
            rest.len()
        } else {
            match floor_char_boundary(rest, FLUSH_BYTES) {
                0 => ceil_char_boundary(rest, 1),
                n => n,
            }
        };
        out.push(rest[..cut].to_string());
        rest = &rest[cut..];
    }
    out
}

/// Cap `text` at `cap` bytes. Short text passes through untouched; anything longer keeps its head
/// and its TAIL around an elision marker (fatal lines come last by convention), always cutting on
/// char boundaries so multi-byte text can never split into invalid UTF-8.
pub(crate) fn elide_to(text: String, cap: usize) -> String {
    if text.len() <= cap {
        return text;
    }
    // Head + tail + marker must stay under the cap: a ~40-byte marker between two halves.
    let keep = cap.saturating_sub(64) / 2;
    let head_end = floor_char_boundary(&text, keep);
    let tail_start = ceil_char_boundary(&text, text.len() - keep);
    format!(
        "{}\n[… {} bytes elided …]\n{}",
        &text[..head_end],
        tail_start - head_end,
        &text[tail_start..]
    )
}

/// Largest char boundary `<= i` (stable-Rust stand-in for `str::floor_char_boundary`).
fn floor_char_boundary(s: &str, mut i: usize) -> usize {
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Smallest char boundary `>= i`.
fn ceil_char_boundary(s: &str, mut i: usize) -> usize {
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (core#2101) The runs a shutdown drains: each run with a buffer or a redaction carry, once,
    /// sorted. A run held only by a carry is listed; a carry beside a buffer adds no second entry.
    #[test]
    fn held_runs_lists_each_buffered_or_carried_run_once_sorted() {
        let mut t = UnitOutputThrottle::new();
        let now = Instant::now();
        t.push("b", 0, 1, "x\n", now);
        t.push("b", 1, 1, "y\n", now);
        let carried = ["c".to_string(), "b".to_string(), "a".to_string()];
        assert_eq!(t.held_runs(carried.iter()), vec!["a", "b", "c"]);
        assert_eq!(t.held_runs(std::iter::empty()), vec!["b"]);
    }

    /// (core#2101) A held carry never flushes on its own: the final drain emits it after the
    /// buffers ahead of it, in `(ord, attempt)` order, even when its own buffer is new.
    #[test]
    fn a_held_carry_drains_after_the_buffers_ahead_of_it() {
        let mut t = UnitOutputThrottle::new();
        let now = Instant::now();
        assert_eq!(
            one(t.push("r", 2, 1, "first\n", now)),
            Some("first\n".into())
        );
        assert_eq!(one(t.push("r", 2, 1, "held\n", now)), None);
        t.hold("r", 2, 2, "carry");
        t.hold("r", 2, 2, "");
        assert_eq!(
            t.drain_run("r"),
            vec![(2, 1, "held\n".to_string()), (2, 2, "carry".to_string())]
        );
    }

    /// One flush as the text it carries (its deltas joined); `None` = nothing due.
    fn one(v: Vec<String>) -> Option<String> {
        if v.is_empty() {
            None
        } else {
            Some(v.concat())
        }
    }

    /// A unit's first chunk must stream immediately — a fresh buffer has never flushed, so there
    /// is no window to wait out. Otherwise every unit's live view starts half a second late.
    #[test]
    fn first_chunk_flushes_immediately() {
        let mut t = UnitOutputThrottle::new();
        let now = Instant::now();
        assert_eq!(
            one(t.push("r", 1, 0, "hello", now)).as_deref(),
            Some("hello")
        );
    }

    /// Inside the window and under the size threshold, chunks accumulate silently; the flush at
    /// the 500ms boundary carries the COALESCED text, in arrival order.
    #[test]
    fn coalesces_across_the_500ms_boundary() {
        let mut t = UnitOutputThrottle::new();
        let t0 = Instant::now();
        assert!(
            one(t.push("r", 1, 0, "a", t0)).is_some(),
            "first chunk flushes"
        );
        // Strictly inside the window: accumulate, no emission.
        assert_eq!(
            one(t.push("r", 1, 0, "b", t0 + Duration::from_millis(100))),
            None
        );
        assert_eq!(
            one(t.push("r", 1, 0, "c", t0 + Duration::from_millis(499))),
            None
        );
        // AT the boundary: the flush carries everything pending, coalesced in order.
        assert_eq!(
            one(t.push("r", 1, 0, "d", t0 + Duration::from_millis(500))).as_deref(),
            Some("bcd"),
            "the 500ms flush must carry the coalesced window, not just the last chunk"
        );
        // The window restarts from the flush: the next chunk accumulates again.
        assert_eq!(
            one(t.push("r", 1, 0, "e", t0 + Duration::from_millis(600))),
            None
        );
    }

    /// Crossing 2KB pending forces a flush NOW — a fast producer must not be able to pile up
    /// half a second of unbounded output between time-based flushes.
    #[test]
    fn size_threshold_flushes_inside_the_window() {
        let mut t = UnitOutputThrottle::new();
        let t0 = Instant::now();
        assert!(one(t.push("r", 1, 0, "x", t0)).is_some());
        let big = "y".repeat(FLUSH_BYTES + 100); // pending crosses the threshold on this push
        let flushed = t.push("r", 1, 0, &big, t0 + Duration::from_millis(1));
        assert!(
            !flushed.is_empty(),
            "size threshold must flush even 1ms after the last flush"
        );
        assert!(
            flushed.iter().all(|p| p.len() <= FLUSH_BYTES),
            "each delta is capped"
        );
        assert_eq!(
            flushed.concat(),
            big,
            "the whole flush streams, nothing elided"
        );
    }

    /// (artifact-runs-fix) A CLI hands a whole assistant block as ONE chunk: a 5 KB answer
    /// streamed with `[… N bytes elided …]` in its middle, and the chat's live view showed it.
    /// The flush is split into ≤2 KB deltas whose concatenation is the answer, multi-byte safe.
    #[test]
    fn a_big_chunk_streams_whole_in_bounded_deltas() {
        let mut t = UnitOutputThrottle::new();
        let answer = format!("START{}END", "é".repeat(2600)); // 5 KB+, two-byte chars
        let flushed = t.push("r", 1, 0, &answer, Instant::now());
        assert!(flushed.len() >= 3, "{} deltas", flushed.len());
        assert!(flushed
            .iter()
            .all(|p| p.len() <= FLUSH_BYTES && !p.is_empty()));
        assert_eq!(flushed.concat(), answer);
        assert!(!flushed.concat().contains("bytes elided"));
    }

    /// Past [`FLUSH_MAX_BYTES`] one flush is bounded: head+tail elided first, then split.
    #[test]
    fn a_burst_past_the_bound_is_elided_then_split() {
        let mut t = UnitOutputThrottle::new();
        let burst = format!("HEAD{}TAIL", "z".repeat(40 * 1024));
        let flushed = t.push("r", 1, 0, &burst, Instant::now());
        let joined = flushed.concat();
        assert!(joined.len() <= FLUSH_MAX_BYTES, "{}", joined.len());
        assert!(flushed.len() <= FLUSH_MAX_BYTES / FLUSH_BYTES + 1);
        assert!(joined.starts_with("HEAD") && joined.ends_with("TAIL"));
        assert_eq!(joined.matches("bytes elided").count(), 1);
    }

    /// A re-dispatched unit (bumped attempt) gets its OWN buffer: text buffered under the
    /// superseded attempt never merges into the new attempt's flushes, and the drain labels
    /// each pending tail with the attempt its chunks arrived under — so a consumer that
    /// discards superseded-attempt output can trust the label (PR #279 review).
    #[test]
    fn attempts_never_share_a_buffer_and_drain_labels_each() {
        let mut t = UnitOutputThrottle::new();
        let t0 = Instant::now();
        assert!(one(t.push("r", 1, 0, "old", t0)).is_some());
        assert_eq!(
            one(t.push("r", 1, 0, "old-tail", t0 + Duration::from_millis(1))),
            None,
            "attempt 0 leaves text pending"
        );
        // The re-dispatched attempt's FIRST chunk: a fresh buffer — flushes immediately and
        // carries ONLY the new attempt's text.
        assert_eq!(
            one(t.push("r", 1, 1, "new", t0 + Duration::from_millis(2))).as_deref(),
            Some("new"),
            "a bumped attempt starts a fresh buffer — no cross-attempt merge"
        );
        // A late straggler from the superseded attempt keeps accumulating under ITS key.
        assert_eq!(
            one(t.push("r", 1, 0, "!", t0 + Duration::from_millis(3))),
            None
        );
        assert_eq!(
            t.drain_run("r"),
            vec![(1, 0, "old-tail!".to_string())],
            "the drain labels the tail with the attempt its chunks arrived under"
        );
    }

    /// An empty chunk is a no-op: no flush, and — before any real output — no map entry is
    /// allocated at all (PR #279 review: no per-(run, ord) HashMap churn on empty deltas).
    #[test]
    fn empty_chunks_never_allocate_an_entry() {
        let mut t = UnitOutputThrottle::new();
        assert_eq!(one(t.push("r", 1, 0, "", Instant::now())), None);
        assert!(t.units.is_empty(), "an empty chunk must not allocate");
        assert!(t.drain_run("r").is_empty());
    }

    /// The cap is head+TAIL: the end of the text survives (fatal lines come last), the middle is
    /// elided, and the result never splits a multi-byte char.
    #[test]
    fn elide_keeps_head_and_tail_on_char_boundaries() {
        let text = format!("HEAD{}TAIL", "é".repeat(3000)); // multi-byte middle
        let out = elide_to(text, FLUSH_BYTES);
        assert!(out.len() <= FLUSH_BYTES, "capped at 2KB, got {}", out.len());
        assert!(out.starts_with("HEAD"), "head survives");
        assert!(
            out.ends_with("TAIL"),
            "tail survives — fatal lines come last"
        );
        assert!(out.contains("bytes elided"));
        // Under the cap: untouched.
        assert_eq!(elide_to("short".to_string(), FLUSH_BYTES), "short");
    }

    /// The final drain returns the pending tail (elided, (ord, attempt)-ascending) and drops the
    /// run's state entirely — other runs' buffers are untouched.
    #[test]
    fn drain_run_returns_the_tail_and_clears_only_that_run() {
        let mut t = UnitOutputThrottle::new();
        let t0 = Instant::now();
        assert!(one(t.push("r", 1, 0, "first", t0)).is_some());
        assert_eq!(
            one(t.push("r", 1, 0, "tail-1", t0 + Duration::from_millis(1))),
            None
        );
        assert!(one(t.push("r", 2, 0, "tail-2", t0)).is_some()); // unit 2: flushed, nothing pending
        assert_eq!(
            one(t.push("r", 2, 0, "tail-3", t0 + Duration::from_millis(1))),
            None
        );
        assert!(one(t.push("other", 1, 0, "keep", t0)).is_some());
        assert_eq!(
            one(t.push("other", 1, 0, "kept-pending", t0 + Duration::from_millis(1))),
            None
        );

        let drained = t.drain_run("r");
        assert_eq!(
            drained,
            vec![(1, 0, "tail-1".to_string()), (2, 0, "tail-3".to_string())],
            "every unit's pending tail, (ord, attempt)-ascending"
        );
        assert!(
            t.drain_run("r").is_empty(),
            "state dropped — a second drain is empty"
        );
        assert_eq!(
            t.drain_run("other"),
            vec![(1, 0, "kept-pending".to_string())],
            "an unrelated run's buffer survives another run's drain"
        );
    }
    /// core#2061: text held inside the window with no later chunk is released by the clock once
    /// the window passes, labeled with its own attempt, and never twice.
    #[test]
    fn held_text_is_released_once_its_window_passes_core2061() {
        let mut t = UnitOutputThrottle::new();
        let t0 = Instant::now();
        assert!(t.next_due().is_none(), "nothing held, nothing due");
        assert!(one(t.push("r", 1, 0, "first", t0)).is_some());
        assert!(t.next_due().is_none(), "flushed at once, nothing held");
        let held = t0 + Duration::from_millis(10);
        assert_eq!(one(t.push("r", 1, 0, "held", held)), None);
        assert_eq!(t.next_due(), Some(t0 + FLUSH_INTERVAL));
        assert!(
            t.flush_due(t0 + FLUSH_INTERVAL - Duration::from_millis(1))
                .is_empty(),
            "inside the window: still held"
        );
        assert_eq!(
            t.flush_due(t0 + FLUSH_INTERVAL),
            vec![("r".to_string(), 1, 0, "held".to_string())]
        );
        assert!(t.next_due().is_none());
        assert!(
            t.flush_due(t0 + FLUSH_INTERVAL * 4).is_empty(),
            "released once"
        );
        // The released flush opened a new window: a chunk right after it is held again.
        assert_eq!(
            one(t.push(
                "r",
                1,
                0,
                "next",
                t0 + FLUSH_INTERVAL + Duration::from_millis(1)
            )),
            None
        );
        assert_eq!(t.next_due(), Some(t0 + FLUSH_INTERVAL * 2));
    }

    /// core#2061: a due flush covers every held buffer in `(run_id, ord, attempt)` order, each in
    /// its bounded pieces, and leaves a buffer whose window has not passed alone.
    #[test]
    fn flush_due_orders_buffers_and_keeps_pieces_core2061() {
        let mut t = UnitOutputThrottle::new();
        let t0 = Instant::now();
        let later = t0 + Duration::from_millis(400);
        for (run, ord, attempt) in [("b", 1, 0), ("a", 2, 1), ("a", 2, 0)] {
            assert!(one(t.push(run, ord, attempt, "x", t0)).is_some());
        }
        assert!(one(t.push("c", 1, 0, "x", later)).is_some());
        let big = "y".repeat(FLUSH_BYTES - 1);
        assert_eq!(one(t.push("b", 1, 0, &big, t0)), None);
        assert_eq!(one(t.push("a", 2, 1, "a21", t0)), None);
        assert_eq!(one(t.push("a", 2, 0, "a20", t0)), None);
        assert_eq!(one(t.push("c", 1, 0, "c10", later)), None);
        let got = t.flush_due(t0 + FLUSH_INTERVAL);
        let keys: Vec<(&str, u32, u32)> = got
            .iter()
            .map(|(r, o, a, _)| (r.as_str(), *o, *a))
            .collect();
        assert_eq!(keys, vec![("a", 2, 0), ("a", 2, 1), ("b", 1, 0)]);
        assert_eq!(got[2].3, big);
        assert_eq!(
            t.next_due(),
            Some(later + FLUSH_INTERVAL),
            "c is still held"
        );
    }
}
