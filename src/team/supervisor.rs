//! The team supervisor on the bus (DES-TEAMING-002 §4.2, §4.7, §8.8–§8.11, seam T6): the monitors'
//! host, re-homed from the engine's event fan-out onto a bus cursor.
//!
//! **One mechanism.** The supervisor reads `wicked.team.**` rows off the bus and publishes its own
//! facts (the S rows of DES-002 §7: `member.*`, `finding.*`, `help.answered`, `change.requested`,
//! `council.*`, `ledger.folded`) through [`TeamBus::publish`] on its own thread and connection. It
//! never reads a CoreEvent, never takes a direct command from a worker, and holds no buffer of rows
//! that arrived "too early": `step.claimed` is published before its turn starts (§4.3), so a
//! checkpoint for an attempt the supervisor has not seen claimed is not its to watch.
//!
//! **Restart = replay live runs, then tail (§4.7).** At spawn it snapshots the bus tail `T`, asks
//! the engine for its live teamed runs ([`LiveRuns`], P1's `Command::LiveTeamRuns`), folds each
//! run's rows from its `stream_floor` up to `T` into its state, and then polls live from `T`. An
//! attempt claimed before this process booted is dead (no attempt survives a restart): its
//! unaccepted findings are carried into the run's next attempt of that unit, marked
//! `carried_from_attempt`. A run whose `path.started` has aged out is a stream gap: an attempt whose
//! earlier rows are gone folds `stream_gap`, which pauses.
//!
//! **The attempt's final pass** runs when its `step.completed` row arrives (§8.11): one final batch
//! per member, re-confirmation against `T_final`, the hold round, one council per unresolved HIGH
//! (and per held member-step rejection), then `fold` over the attempt's rows, S's overlays, and
//! `ledger.folded` — or nothing past its deadline, where the spooled line is tombstoned.
//!
//! **Fail closed.** A council that cannot be convened, times out or is over the cap is a
//! `no_verdict` (it pauses); a member's silence in the hold round is HOLD; an S fact that did not
//! land makes the attempt's ledger `stream_gap`; a rejected member step whose member gave no
//! answer is recorded `held: null`, which the engine never reads as a counted step.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::events::{
    self as tev, AttachStatus, ChangeRequested, CouncilCalled, CouncilConvened, CouncilPosition,
    CouncilRuled, CouncilTrigger, Envelope, FindingRaised, FindingSettled, HelpAnswered,
    LedgerFolded, MemberJoined, MemberLeft, MemberRole, SettledStatus, StepCompletion, StepVerdict,
    TeamBody, TeamEvent, TeamRow, Transport,
};
use super::publish::{LiveTeamRun, PublishOutcome, TeamBus, TeamConfig};
use super::{
    cap_utf8, confirm, kind_may_change_tree, locate, parse_reply, parse_reply_for_step, AttachCtx,
    FinalPass, Finding, FindingBook, FindingStatus, LedgerMonitor, MonitorHost, MonitorScope,
    MonitorStatus, RawFinding, Rejected, ReplyKind, Repo, RepoView, Severity, TeamLedger,
    TeamLimits, TeamPlan, UnitKey, Verdict,
};
use crate::bus::BusDb;
use crate::command::CouncilReply;
use crate::decision::{DecisionRequest, DecisionVerdict};

/// The bus filter the supervisor's cursor reads (§4.2).
const TEAM_FILTER: &str = "wicked.team.**";

/// Rows per cursor read.
const READ_BATCH: usize = 500;

/// Councils per attempt (DES-001 §4.8 `MAX_DISPUTES`): past it a dispute gets `no_verdict{cap}`.
pub const MAX_DISPUTES: usize = 3;

/// Three is the ceiling (S4's bands): a monitor that flags everything is noise.
pub const MAX_MONITORS: u8 = 3;

/// How long the supervisor waits between cursor reads when nothing is due.
pub const SUPERVISOR_POLL: Duration = Duration::from_millis(250);

/// (T4, §8.7) The least time between two checkpoint re-scores of one attempt.
pub const RESCORE_MIN_INTERVAL: Duration = Duration::from_secs(60);

/// (T4, §8.7) The most checkpoint re-scores per attempt; the one at `step.completed` is always
/// added, so an attempt is re-scored at most `RESCORE_MAX + 1` times.
pub const RESCORE_MAX: u32 = 10;

/// How often an unknown run's rows make the supervisor ask the engine whether it is live.
const ARM_RETRY: Duration = Duration::from_secs(5);

/// The share of the final-pass budget the supervisor keeps back to fold and publish (§8.11): the
/// work stops at `deadline - margin`, synthesizing what it could not finish.
fn margin_of(budget: Duration) -> Duration {
    (budget / 5).clamp(Duration::from_millis(50), Duration::from_secs(30))
}

/// (core#1822) The most of the final pass's working window kept for its councils.
pub const COUNCIL_RESERVE: Duration = Duration::from_secs(90);

/// (core#1822) The tail of the working window `work` only councils may spend: the members' final
/// batches, the hold round and a member's answer to a rejected step stop before it, so a council
/// convened after them is never left the seconds they did not use. A third of the window, at most
/// [`COUNCIL_RESERVE`].
fn council_reserve_of(work: Duration) -> Duration {
    (work / 3).min(COUNCIL_RESERVE)
}

fn now_ms() -> i64 {
    crate::interaction::now_millis()
}

// ── Seats: how many members, which ones ─────────────────────────────────────────────────────────

/// The monitor target (DES-002 §6 #3): `min(max(band monitors, the PA's ask), MAX_MONITORS)`. The
/// band's monitors are S4's (`plan_for(<band floor>)`); a band the stream does not state, or one
/// that does not parse, is the top band — a missing score never watches less (S4's "no graph scores
/// 100" rule).
pub fn monitor_target(band: Option<&str>, asked: u8) -> u8 {
    let floor = band
        .and_then(|b| b.split('-').next())
        .and_then(|lo| lo.trim().parse::<u8>().ok())
        .unwrap_or(100);
    crate::review_scale::plan_for(floor)
        .monitors
        .max(asked)
        .min(MAX_MONITORS)
}

/// (core#1952) A seat as a user reads it: a stand-in (`claude~1`, DES-STANDIN-001) by its CLI's
/// display name and "a stand-in", never by the reserved key; a real seat by its key, which names
/// the instance (`claude#2`). For words only (errors, council labels and evidence): seating and
/// `parties` keep the keys.
fn seat_words(host: &dyn MonitorHost, seat: &str) -> String {
    use wicked_apps_core::spawn::seat_id;
    if !seat_id::is_stand_in(seat) {
        return seat.to_string();
    }
    let base = seat_id::credential(seat);
    let name = host
        .display_name(base)
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| base.to_string());
    format!("{name}, a stand-in")
}

// ── Councils (DES-001 §6.3, DES-002 §8.10) ──────────────────────────────────────────────────────

/// What one council call came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CouncilOutcome {
    /// `convene_decision` returned a verdict (a ruling, or none with its reason).
    Ruled(DecisionVerdict),
    /// No eligible non-party seat: nothing was convened (`seats_benched`).
    NoSeats(String),
    /// The call failed (`error`).
    Failed(String),
    /// The council's ballots started (it called `on_convened`) and no answer came within the
    /// budget (`timeout`).
    TimedOut,
    /// (core#1822) No ballot ever started (`not_convened`), with why: the host council slot stayed
    /// busy, freed only as the budget ran out, or the engine never started the ballots in time.
    NotConvened(String),
}

/// (core#1822) The `not_convened` details, spelled once.
pub(crate) mod not_convened {
    pub const SLOT_BUSY: &str = "another council held the host slot";
    pub const SLOT_LATE: &str = "the host council slot freed after the budget ran out";
    pub const NOT_STARTED: &str = "the council's ballots did not start before the budget ran out";
    pub const BUDGET_SPENT: &str = "the final pass ran out of time before this council's turn";
}

/// The council the supervisor convenes: production sends `Command::ConveneDecision` to the actor
/// ([`ActorCouncil`]); tests inject verdicts. `excluded` are the parties (the creator and every
/// author/corroborator): no seat whose instance or cli key is among them votes.
///
/// (core#1822) `on_convened` is called once, with the seats, when the council's ballots START (the
/// council worker polled its drawn voters), before any ballot returns: the caller publishes
/// `council.convened` from it. A council that never calls it never voted, so its outcome is never
/// [`CouncilOutcome::TimedOut`].
pub trait Council: Send + Sync {
    fn convene(
        &self,
        req: DecisionRequest,
        excluded: &[String],
        budget: Duration,
        on_convened: &mut dyn FnMut(&[String]),
    ) -> CouncilOutcome;
}

/// The production council: the engine's single council entry point (`Core::convene_decision`,
/// ballots off-actor), reached over the actor's command channel with a bounded wait.
///
/// (core#1289) Parties are excluded by key AND by identity ([`team_council_seats`]), and the
/// council is admitted through the host's one council slot (`cli_runner::HostCouncilLock`, the
/// same file the rule councils lock): the slot is taken HERE, on the supervisor's thread (never
/// the actor's), within the convene budget, and moved into the command. The council thread
/// drops it after its last ballot.
pub struct ActorCouncil {
    pub tx: Sender<crate::command::Command>,
    /// The host council slot's lock file (`HostCouncilLock::host_path` in production).
    pub lock_path: PathBuf,
}

impl Council for ActorCouncil {
    fn convene(
        &self,
        req: DecisionRequest,
        excluded: &[String],
        budget: Duration,
        on_convened: &mut dyn FnMut(&[String]),
    ) -> CouncilOutcome {
        self.convene_from(crate::registry_roster(), req, excluded, budget, on_convened)
    }
}

impl ActorCouncil {
    /// [`Council::convene`] over `roster` (the registry's roster in production).
    pub(crate) fn convene_from(
        &self,
        roster: Vec<wicked_council::AgenticCli>,
        req: DecisionRequest,
        excluded: &[String],
        budget: Duration,
        on_convened: &mut dyn FnMut(&[String]),
    ) -> CouncilOutcome {
        let clis = match team_council_seats(roster, excluded) {
            Ok(clis) => clis,
            Err(why) => return CouncilOutcome::NoSeats(why),
        };
        let deadline = Instant::now() + budget;
        let lock =
            match crate::cli_runner::HostCouncilLock::acquire_until(&self.lock_path, deadline) {
                // (codex r2 on #1771) Taken only as the budget ran out: the caller can no longer
                // wait for a ruling, so no council starts (the slot is released at once).
                Ok(_late) if Instant::now() >= deadline => {
                    return CouncilOutcome::NotConvened(not_convened::SLOT_LATE.into())
                }
                Ok(lock) => lock,
                // Another council held the host slot for the whole budget.
                Err(crate::cli_runner::SlotRefused::Busy) => {
                    return CouncilOutcome::NotConvened(not_convened::SLOT_BUSY.into())
                }
                Err(crate::cli_runner::SlotRefused::Unavailable(why)) => {
                    return CouncilOutcome::Failed(format!(
                        "the host council slot is unavailable: {why}"
                    ))
                }
            };
        // (core#1972, DES-STANDIN-001 T-R7; codex r1 on #1990) The engine decides, over the run:
        // with no real seat left once the council's own narrowing runs (the run's roster, its
        // benches, the launch bench), the council sits on stand-ins it reserves for the run (a
        // council's size of them, each a fresh binding with its own lens). A real seat left is
        // no reservation. Asked with the host slot held, so a council that never gets the slot
        // never reserves; with none (no consent, a reduced run) and no candidate, nobody sits.
        let stood = reserve_stand_ins(
            &self.tx,
            &req.session_id,
            crate::standin::Role::Council,
            wicked_council::pick::council_size(),
            crate::standin::BindingScope {
                ord: Some(req.ord),
                ..Default::default()
            },
            clis.clone(),
            Vec::new(),
            deadline,
        );
        // (codex r2 on #1990) The ask may have run the budget out (a slow engine): no council
        // starts that its caller can no longer wait for (the slot is released at once).
        if Instant::now() >= deadline {
            // (core#2015) Its stand-ins, if any, will run nothing: they are let go.
            if !stood.is_empty() {
                let _ = self.tx.send(crate::command::Command::AbandonStandIns {
                    run_id: req.session_id.clone(),
                    seated: stood,
                    pending: None,
                });
            }
            return CouncilOutcome::NotConvened(not_convened::NOT_STARTED.into());
        }
        let clis = if !stood.is_empty() {
            stood.into_iter().map(|s| s.record).collect()
        } else if clis.is_empty() {
            return CouncilOutcome::NoSeats(format!(
                "no council seat is left after excluding the parties [{}] by key and by identity",
                excluded.join(", ")
            ));
        } else {
            clis
        };
        let (reply, rx) = channel();
        if self
            .tx
            .send(crate::command::Command::ConveneDecision {
                req,
                clis,
                lock,
                reply,
            })
            .is_err()
        {
            return CouncilOutcome::Failed("the engine stopped".into());
        }
        // (core#1822) The engine reports the ballots starting before it reports the ruling.
        let mut convened = false;
        loop {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(CouncilReply::Convened(seats)) => {
                    if !convened {
                        convened = true;
                        on_convened(&seats);
                    }
                }
                Ok(CouncilReply::Ruled(Ok(v))) => return CouncilOutcome::Ruled(v),
                Ok(CouncilReply::Ruled(Err(e))) => return CouncilOutcome::Failed(format!("{e:#}")),
                Err(RecvTimeoutError::Timeout) if convened => return CouncilOutcome::TimedOut,
                Err(RecvTimeoutError::Timeout) => {
                    return CouncilOutcome::NotConvened(not_convened::NOT_STARTED.into())
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return CouncilOutcome::Failed("the engine dropped the council reply".into())
                }
            }
        }
    }
}

/// The longest the supervisor waits for the engine to reserve stand-ins (one write on the actor).
const RESERVE_WAIT: Duration = Duration::from_secs(10);

/// (DES-STANDIN-001 §3.2, core#1972, core#1973) Ask the engine for `need` stand-ins for `role` on
/// `run_id` (`Command::ReserveStandIns`): the bindings it reserved and persisted, or none (the run
/// takes no stand-ins, the engine stopped, or it did not answer by `deadline`, at most
/// [`RESERVE_WAIT`]). `voters` and `bases` ride the command as it documents them.
#[allow(clippy::too_many_arguments)]
pub(crate) fn reserve_stand_ins(
    tx: &Sender<crate::command::Command>,
    run_id: &str,
    role: crate::standin::Role,
    need: usize,
    scope: crate::standin::BindingScope,
    voters: Vec<wicked_council::AgenticCli>,
    bases: Vec<String>,
    deadline: Instant,
) -> Vec<crate::standin::SeatedStandIn> {
    let (reply, rx) = channel();
    // (core#1999) The engine reserves nothing past the instant this stops waiting.
    let give_up = deadline.min(Instant::now() + RESERVE_WAIT);
    if tx
        .send(crate::command::Command::ReserveStandIns {
            run_id: run_id.to_string(),
            role,
            need,
            scope,
            voters,
            bases,
            give_up,
            reply,
        })
        .is_err()
    {
        return Vec::new();
    }
    match rx.recv_timeout(give_up.saturating_duration_since(Instant::now())) {
        Ok(seated) => seated,
        // (core#2015) Stopped waiting: the receiver goes to the engine, which runs commands in
        // order, so by then it holds whatever this ask reserved, and that is let go. Dropping it
        // here instead could still take a reply sent in the instant before the drop.
        Err(RecvTimeoutError::Timeout) => {
            let _ = tx.send(crate::command::Command::AbandonStandIns {
                run_id: run_id.to_string(),
                seated: Vec::new(),
                pending: Some(rx),
            });
            Vec::new()
        }
        Err(RecvTimeoutError::Disconnected) => Vec::new(),
    }
}

/// (core#1289) The seats a team council may draw from `roster`, each party in `excluded`
/// excluded by key AND by identity, as a rule council excludes them
/// (`cli_runner::rule_council_seats`): a seat sits only when neither its key nor its cli key is a
/// party, none of the identities it may execute is one a party may execute (an alias: a second
/// key that runs a party's binary), and its launch can be verified (its invocation runs its own
/// declared binary or carrier, one the engine ships; a launcher script cannot be shown distinct).
/// `Err` (`identity_unknown`, no council) when a party's own record launches something that
/// cannot be seen through (a wrapper could run any CLI, so no seat can be shown distinct from it).
/// A party with no record keeps its key as its identity.
pub(crate) fn team_council_seats(
    roster: Vec<wicked_council::AgenticCli>,
    excluded: &[String],
) -> Result<Vec<wicked_council::AgenticCli>, String> {
    for party in excluded {
        let cli = wicked_apps_core::spawn::seat_cli_key(party);
        let record = roster
            .iter()
            .find(|c| &c.key == party)
            .or_else(|| roster.iter().find(|c| c.key == cli));
        if let Some(c) = record {
            let launched = crate::cli_runner::invocation_identity(&c.headless_invocation);
            if !crate::cli_runner::launches_its_own_binary(c, &launched) {
                return Err(format!(
                    "identity_unknown: the party `{party}` runs `{launched}`, which is no shipped \
                     CLI, so no seat can be shown distinct from it"
                ));
            }
        }
    }
    let party_ids = crate::cli_runner::excluded_identities(excluded, &roster);
    Ok(roster
        .into_iter()
        .filter(|c| {
            !super::runner::is_excluded(&c.key, excluded)
                && crate::cli_runner::launches_its_own_binary(
                    c,
                    &crate::cli_runner::invocation_identity(&c.headless_invocation),
                )
                && crate::cli_runner::record_identities(c)
                    .iter()
                    .all(|i| !party_ids.contains(i))
        })
        .collect())
}

/// The live teamed runs (P1's replay set, `Core::live_team_runs`).
pub type LiveRuns = Arc<dyn Fn() -> anyhow::Result<Vec<LiveTeamRun>> + Send + Sync>;

// ── Configuration ────────────────────────────────────────────────────────────────────────────────

/// Everything the supervisor needs, injectable: tests shorten every bound.
#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    pub bus_db: String,
    pub outbox: PathBuf,
    pub attempt_wait: Duration,
    pub limits: TeamLimits,
    /// The worker's gate wait (`TeamConfig::final_pass_budget`): S publishes an attempt's
    /// `ledger.folded` within it, measured from the attempt's `step.completed`, or not at all.
    pub final_pass_budget: Duration,
    /// The cursor's poll interval.
    pub poll: Duration,
    pub max_disputes: usize,
    /// This process's boot, epoch ms: an attempt claimed before it is dead (§4.7).
    pub boot_ms: i64,
    /// The bus tail `T` snapshotted on the spawning thread; `None` = snapshot at spawn.
    pub tail: Option<i64>,
    /// How long an S lane's spooled facts are retried before they stay for `replay_team_outbox`.
    pub publish_bound: Duration,
    /// (T4) The engine's command channel: the supervisor's diff re-scores go to the actor as
    /// `Command::TeamRescored` (§8.7). `None` = no re-score is sent.
    pub(crate) engine: Option<Sender<crate::command::Command>>,
    /// (ASK-K3b) The runner's stashed step outputs, read at the final pass of a step that
    /// changed no tree ([`super::publish::OutputStash`]).
    pub outputs: super::publish::OutputStash,
    /// (core#959) Where a finding held for the operator is recorded as evidence: wicked-vault's
    /// CLI in production ([`super::vault::CliVault`]).
    pub vault: Arc<dyn super::vault::EvidenceVault>,
}

impl SupervisorConfig {
    /// The supervisor for the engine's team config, or `None` with no bus or no outbox (then no
    /// run is ever teamed, §4.8 row 6).
    pub fn from_team(cfg: &TeamConfig, boot_ms: i64) -> Option<Self> {
        Some(Self {
            bus_db: cfg.bus_db.clone()?,
            outbox: cfg.outbox.clone()?,
            attempt_wait: cfg.attempt_wait,
            limits: TeamLimits::from_env(),
            final_pass_budget: cfg.final_pass_budget,
            poll: SUPERVISOR_POLL,
            max_disputes: MAX_DISPUTES,
            boot_ms,
            tail: None,
            publish_bound: cfg.bound(),
            engine: None,
            outputs: cfg.outputs.clone(),
            vault: Arc::new(super::vault::CliVault::default()),
        })
    }

    fn bus(&self) -> TeamBus {
        TeamBus::new(self.bus_db.clone(), self.outbox.clone(), self.attempt_wait)
    }
}

// ── Publishing S facts ───────────────────────────────────────────────────────────────────────────

/// The supervisor's publish side: the one wrapper, plus the record of whether every fact of an
/// attempt landed (an unpublished S fact makes that attempt's ledger `stream_gap`).
#[derive(Clone)]
pub(crate) struct Publisher {
    bus: TeamBus,
    /// Runs whose S lane holds a spooled fact, and when the first one spooled: the cursor thread
    /// drains those lanes until [`SupervisorConfig::publish_bound`] runs out (§4.1: bounded;
    /// past it the lines stay for `replay_team_outbox`).
    spooled: Arc<Mutex<HashMap<String, Instant>>>,
    /// Spooled `ledger.folded` facts and their deadlines (epoch ms): past it, one still waiting is
    /// tombstoned, so a late drain never publishes a ledger the gate did not use (§4.1, §8.11).
    folds: Arc<Mutex<Vec<(String, i64)>>>,
}

impl Publisher {
    fn new(bus: TeamBus) -> Self {
        Self {
            bus,
            spooled: Arc::default(),
            folds: Arc::default(),
        }
    }

    /// Tombstone every spooled fold whose deadline has passed and forget the ones that landed.
    fn expire_folds(&self) {
        let now = now_ms();
        let mut folds = self.folds.lock().unwrap_or_else(|p| p.into_inner());
        folds.retain(|(key, deadline)| {
            if !self.bus.is_pending(key) {
                return false;
            }
            if now < *deadline {
                return true;
            }
            if let Err(e) = self
                .bus
                .supersede_fact(key, "ledger.folded past its deadline")
            {
                eprintln!(
                    "wicked-core: team: a late fold's tombstone was not written ({e}); retrying"
                );
                return true;
            }
            false
        });
    }

    /// [`Self::publish`], and whether the fact is LOST (not on the bus and not in the outbox).
    fn publish_tracked(&self, ev: &TeamEvent) -> (Option<i64>, bool) {
        match self.publish(ev) {
            Some(id) => (Some(id), false),
            None => (None, !self.bus.is_pending(&ev.key().unwrap_or_default())),
        }
    }

    /// Publish `ev`; `Some(event_id)` only when it is on the bus. Spooled, superseded or
    /// unwritable facts are logged and reported `None`.
    fn publish(&self, ev: &TeamEvent) -> Option<i64> {
        match self.bus.publish(ev) {
            Ok(PublishOutcome::Published(id)) => Some(id),
            Ok(PublishOutcome::Spooled(why)) => {
                eprintln!(
                    "wicked-core: team supervisor: {} of {} spooled ({why})",
                    ev.event_type(),
                    ev.env.run_id
                );
                self.spooled
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .entry(ev.env.run_id.clone())
                    .or_insert_with(Instant::now);
                None
            }
            Ok(other) => {
                eprintln!(
                    "wicked-core: team supervisor: {} of {} not on the bus ({other:?})",
                    ev.event_type(),
                    ev.env.run_id
                );
                None
            }
            Err(e) => {
                eprintln!(
                    "wicked-core: team supervisor: {} of {} not written ({e:#})",
                    ev.event_type(),
                    ev.env.run_id
                );
                None
            }
        }
    }
}

fn env_of(key: &UnitKey, by: &str, re: Option<String>) -> Envelope {
    Envelope {
        run_id: key.0.clone(),
        ord: Some(key.1),
        attempt: Some(key.2),
        by: by.to_string(),
        at: now_ms(),
        re,
    }
}

// ── One attempt's members (DES-001 §4.1–§4.6) ───────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
enum SlotState {
    /// Admitted, session not started yet (members open lazily, with their first batch).
    Pending,
    Open,
    Failed,
}

#[derive(Debug, Clone)]
struct MonitorSlot {
    id: String,
    seat: String,
    pool_key: String,
    state: SlotState,
    /// Openings so far (`member.joined.open_seq`).
    open_seq: u32,
    batches: u32,
    budget_exhausted: bool,
    timed_out: bool,
    error: Option<String>,
    in_flight: bool,
    primed: bool,
    pending: bool,
    last_tree: String,
    last_start: Option<Instant>,
    /// (core#1973) A stand-in member: its lens and its stamp's words (`member.joined.reason`).
    stand_in: Option<StandInMember>,
}

/// (core#1973, DES-STANDIN-001 T-R10) What a stand-in monitor carries beside its binding key.
#[derive(Debug, Clone)]
struct StandInMember {
    lens: Option<String>,
    label: String,
}

/// One live attempt's team state: its members, its findings and what it published.
pub struct UnitTeam {
    ctx: AttachCtx,
    monitors: Vec<MonitorSlot>,
    summoned: bool,
    /// A tree-changing checkpoint arrived before any member was summoned.
    pending: bool,
    last_seq: u64,
    titles: Vec<String>,
    book: FindingBook,
    pub_: Publisher,
    /// Some S fact of this attempt never reached the bus or the outbox (unwritable, or
    /// superseded): its ledger is `stream_gap`. A spooled fact is checked at the fold instead.
    lost: bool,
    change_seq: u32,
    /// The `event_id` of each raise this attempt published, by `raise_seq`.
    raised_ids: BTreeMap<u32, i64>,
    /// (T4) The attempt's diff re-scores (§8.7).
    rescores: Rescores,
    /// (T4) Where a re-score goes: the engine's command channel.
    engine: Option<Sender<crate::command::Command>>,
    /// (core#959) Where a finding held for the operator is vaulted.
    vault: Arc<dyn super::vault::EvidenceVault>,
    /// (core#959) The raises this attempt already settled `held` for the operator (a carried
    /// hold): never superseded, never asked again at the hold round.
    held: BTreeSet<u32>,
    /// The members' host runs every turn as a fresh session with no file access
    /// ([`MonitorHost::one_shot`]); read once, at summon.
    one_shot: bool,
    /// (DES-TEAMING-002 §8.8) The members' host gives each turn a read-only view of the tree it
    /// is about ([`MonitorHost::repo_view`]); read once, at summon.
    repo_view: bool,
}

/// (T4, §8.7) The re-score bound of one attempt: a checkpoint re-scores only when the tree differs
/// from the last re-score's, [`RESCORE_MIN_INTERVAL`] has passed since it, and fewer than
/// [`RESCORE_MAX`] ran; the one at `step.completed` needs only a changed tree.
#[derive(Debug, Clone, Default)]
pub(crate) struct Rescores {
    last_tree: String,
    last_at: Option<Instant>,
    count: u32,
    in_flight: bool,
}

impl Rescores {
    pub(crate) fn from_baseline(baseline: &str) -> Self {
        Self {
            last_tree: baseline.to_string(),
            ..Self::default()
        }
    }

    /// A checkpoint may start one (checked before any snapshot is taken).
    pub(crate) fn may_start(&self, now: Instant) -> bool {
        !self.in_flight
            && self.count < RESCORE_MAX
            && self
                .last_at
                .is_none_or(|t| now.saturating_duration_since(t) >= RESCORE_MIN_INTERVAL)
    }

    /// Admit a re-score of `tree` and record it; `Some(rescore_seq)` when it runs.
    pub(crate) fn admit(&mut self, tree: &str, now: Instant, at_completion: bool) -> Option<u32> {
        if tree == self.last_tree {
            return None;
        }
        if !at_completion && !self.may_start_ignoring_flight(now) {
            return None;
        }
        self.last_tree = tree.to_string();
        self.last_at = Some(now);
        self.count += 1;
        Some(self.count)
    }

    fn may_start_ignoring_flight(&self, now: Instant) -> bool {
        self.count < RESCORE_MAX
            && self
                .last_at
                .is_none_or(|t| now.saturating_duration_since(t) >= RESCORE_MIN_INTERVAL)
    }

    #[cfg(test)]
    pub(crate) fn count(&self) -> u32 {
        self.count
    }
}

impl UnitTeam {
    fn new(ctx: AttachCtx, pub_: Publisher) -> Self {
        Self {
            ctx,
            monitors: Vec::new(),
            summoned: false,
            pending: false,
            last_seq: 0,
            titles: Vec::new(),
            book: FindingBook::default(),
            pub_,
            lost: false,
            change_seq: 0,
            raised_ids: BTreeMap::new(),
            rescores: Rescores::default(),
            engine: None,
            vault: Arc::new(super::vault::CliVault::default()),
            held: BTreeSet::new(),
            one_shot: false,
            repo_view: false,
        }
    }

    /// (core#959, operator decision 2026-10-17) Vault a finding held for the operator — the
    /// original finding and what holds it — under the run's evidence root. `(entry, error)`.
    fn vault_hold(
        &self,
        seq: u32,
        f: &Finding,
        hold: &OperatorHold,
        reason: &str,
        budget: Duration,
    ) -> (Option<String>, Option<String>) {
        let (run, ord, attempt) = (&self.ctx.run_id, self.ctx.ord, self.ctx.attempt);
        let artifact = serde_json::json!({
            "run": run,
            "ord": ord,
            "attempt": attempt,
            "raise_seq": seq,
            "finding": f,
            "held_for_operator": reason,
            "withdrawal_requested": hold.withdrawal_requested,
            "evidence_gone": hold.evidence_gone,
            "recorded_at": crate::interaction::now_millis(),
        });
        let kind = if hold.withdrawal_requested.is_some() {
            "withdrawal-request"
        } else {
            "evidence-gone"
        };
        let stem = format!("{run}-u{ord}-a{attempt}-r{seq}-{}-{kind}", f.finding_id);
        match super::vault::record_hold(
            &*self.vault,
            self.ctx.evidence_root.as_deref(),
            &stem,
            &artifact,
            budget,
            |path| super::vault::VaultRecord {
                scope: format!("run:{run}"),
                phase: format!("team:{ord}"),
                claim: format!("finding:{}", f.finding_id),
                kind: format!("team-finding-{kind}"),
                criteria: "a team finding naming a boundary circumvention, held for the \
                           operator: only the operator clears it (core#959)"
                    .to_string(),
                artifact: path,
                actor: f.seat.clone(),
            },
        ) {
            Ok(id) => (Some(id), None),
            Err(why) => {
                eprintln!(
                    "wicked-core: team: {run}:{ord}:{attempt} finding {} held for the operator \
                     was not vaulted: {why}",
                    f.finding_id
                );
                (None, Some(why))
            }
        }
    }

    /// (core#959) Settle raise `seq` `held` for the operator with `hold`'s marks, vaulting it
    /// first unless `hold` already names its vault entry.
    fn settle_held(
        &mut self,
        seq: u32,
        f: &Finding,
        hold: &OperatorHold,
        reason: String,
        final_line: Option<u32>,
        budget: Duration,
    ) {
        let (vault_entry, vault_error) = match &hold.vault_entry {
            Some(id) => (Some(id.clone()), None),
            None => self.vault_hold(seq, f, hold, &reason, budget),
        };
        let key = self.key();
        let ev = TeamEvent {
            env: env_of(&key, &f.seat, Some(format!("finding.raised#{seq}"))),
            body: TeamBody::FindingSettled(FindingSettled {
                raise_seq: seq,
                finding_id: f.finding_id.clone(),
                status: SettledStatus::Held,
                reason,
                final_line,
                withdrawal_requested: hold.withdrawal_requested.clone(),
                evidence_gone: hold.evidence_gone.clone(),
                vault_entry,
                vault_error,
            }),
        };
        self.held.insert(seq);
        self.publish(&ev);
    }

    fn key(&self) -> UnitKey {
        self.ctx.key()
    }

    fn publish(&mut self, ev: &TeamEvent) -> Option<i64> {
        let (id, lost) = self.pub_.publish_tracked(ev);
        self.lost |= lost;
        id
    }

    fn pool_key(&self, monitor_id: &str) -> String {
        format!(
            "team:{}:{}:{}:{monitor_id}",
            self.ctx.run_id, self.ctx.ord, self.ctx.attempt
        )
    }

    /// `seat: None` (ASK-K3b, DES-ASK-TEAM-CHAT-001 §4.6) is the absent member: the plan asked
    /// for one and NO distinct seat exists to seat it on — the row is still minted for the slot
    /// (`member_id`, `open_seq`), so it keeps a valid key and the thread can say so.
    fn joined(&mut self, i: Option<usize>, id: &str, seat: Option<&str>, error: Option<String>) {
        let open_seq = match i {
            Some(i) => {
                self.monitors[i].open_seq += 1;
                self.monitors[i].open_seq
            }
            None => 1,
        };
        let key = self.key();
        // (core#1973) A stand-in member is joined under its stamp, never as an independent one.
        let stood = i.and_then(|i| self.monitors[i].stand_in.as_ref().map(|m| m.label.clone()));
        let reason = match (seat, stood) {
            (Some(_), Some(label)) => label,
            (Some(_), None) => format!("team plan monitors={}", self.ctx.plan.monitors),
            (None, _) => "no distinct signed-in seat".to_string(),
        };
        let ev = TeamEvent {
            env: env_of(&key, seat.unwrap_or("engine"), None),
            body: TeamBody::MemberJoined(MemberJoined {
                member_id: id.to_string(),
                open_seq,
                seat: seat.map(str::to_string),
                role: MemberRole::Monitor,
                status: if error.is_some() {
                    AttachStatus::Failed
                } else {
                    AttachStatus::Attached
                },
                reason,
                error,
                // (IG1-core-3) How the member's read-only boundary holds, from its record.
                governance_class: seat.map(|s| {
                    crate::acp_runner::seat_governance_class(s)
                        .as_wire()
                        .to_string()
                }),
                // (DES-TEAMING-002 §8.8) A seated member of a unit with a repository reads it
                // through a read-only view of the tree each turn is about.
                repo_view: (seat.is_some() && self.repo_view && self.ctx.repo.is_some())
                    .then(|| super::events::REPO_VIEW_READ_ONLY.to_string()),
            }),
        };
        self.publish(&ev);
    }

    /// Summon the plan's members (DES-001 §4.1): the first `plan.monitors` candidates that are
    /// NOT the creator's instance and ARE admitted. The creator is dropped from the candidates
    /// before admission (core#1028): it was never eligible to watch its own step, so offering it
    /// recorded a bogus `member.joined{status:"failed"}` that read as "could not watch". A
    /// candidate that IS eligible but refused (the host does not admit it, no baseline) is
    /// disclosed as `member.joined{status:"failed"}` and starts no process. `plan.monitors == 0`
    /// summons nothing and publishes nothing.
    fn summon(&mut self, host: &dyn MonitorHost) {
        if self.summoned {
            return;
        }
        self.summoned = true;
        self.one_shot = host.one_shot();
        self.repo_view = host.repo_view();
        let want = usize::from(self.ctx.plan.monitors);
        if want == 0 {
            return;
        }
        // The unit's actual creator (a member on a team step, a failover's seat) is never its
        // own monitor, whatever order the plan or the pool put it in.
        let candidates: Vec<String> = self
            .ctx
            .plan
            .candidates
            .iter()
            .filter(|c| **c != self.ctx.creator)
            .cloned()
            .collect();
        // (core#1973, DES-STANDIN-001 T-R10) No real seat can watch: on a consented run the engine
        // reserves stand-ins for the slots (each a fresh binding with its lens), seated below like
        // any member. Asked only for a unit that can be watched (a baseline, or unbound) on a host
        // that admits the base.
        let watchable = (self.ctx.repo.is_none() && !self.ctx.bound)
            || (self.ctx.repo.is_some() && self.ctx.baseline_tree.is_some());
        let mut stood: Vec<crate::standin::SeatedStandIn> = Vec::new();
        if candidates.is_empty() && watchable && host.admitted(&self.ctx.creator).is_ok() {
            stood = self.reserve_monitors(want, vec![self.ctx.creator.clone()]);
        }
        // (ASK-K3b) The plan asked for a member and the roster has no seat but the PA's (or the
        // creator's): the absence is on the record with a minted identity (one signed-in seat is
        // the common single-user case; the thread renders "No reviewer — only <seat> is signed in").
        if candidates.is_empty() && stood.is_empty() {
            self.joined(
                None,
                "m1",
                None,
                Some(format!(
                    "the roster has no seat distinct from the PA ({})",
                    seat_words(host, &self.ctx.creator)
                )),
            );
            return;
        }
        let baseline = match (&self.ctx.repo, &self.ctx.baseline_tree) {
            (Some(_), Some(b)) => b.clone(),
            // (ASK-K3b, §4.6) An UNBOUND unit has no tree to diff, so its members review the
            // step's OUTPUT at the final pass (the one general rule); admitted with no baseline,
            // and no checkpoint batch is ever due for it (`due_batches`). A bound unit whose
            // baseline was not taken is refused as today: its tree may have changed unseen.
            (None, _) if !self.ctx.bound => String::new(),
            _ => {
                for (i, seat) in candidates.iter().take(want).enumerate() {
                    self.joined(
                        None,
                        &format!("m{}", i + 1),
                        Some(seat),
                        Some("no worktree baseline".to_string()),
                    );
                }
                return;
            }
        };
        let mut admitted = 0;
        let mut refused = 0;
        // The seats this host admitted as members: what a short pool may stand in on (with the
        // creator, when the host admits it too).
        let mut admits: Vec<String> = Vec::new();
        for (i, seat) in candidates.iter().enumerate() {
            if admitted == want {
                break;
            }
            let id = format!("m{}", i + 1);
            if let Err(why) = host.admitted(seat) {
                self.joined(None, &id, Some(seat), Some(why));
                refused += 1;
                continue;
            }
            admitted += 1;
            admits.push(seat.clone());
            self.seat_slot(id, seat.clone(), &baseline, None);
        }
        // (core#1973) Every real seat is seated and the target is still short: the rest stand in
        // (never in place of a real seat the host refused: that refusal is disclosed as it is).
        if stood.is_empty() && admitted < want && refused == 0 && !candidates.is_empty() {
            if host.admitted(&self.ctx.creator).is_ok() {
                admits.push(self.ctx.creator.clone());
            }
            stood = self.reserve_monitors(want - admitted, admits);
        }
        let mut n = candidates.len();
        for s in stood {
            if admitted == want {
                break;
            }
            n += 1;
            let id = format!("m{n}");
            let seat = s.binding.key.clone();
            if let Err(why) = host.admitted(&seat) {
                self.joined(None, &id, Some(&seat), Some(why));
                continue;
            }
            admitted += 1;
            self.seat_slot(
                id,
                seat,
                &baseline,
                Some(StandInMember {
                    lens: s.binding.lens.clone(),
                    label: s.label,
                }),
            );
        }
    }

    /// One admitted member's slot, pending its first batch.
    fn seat_slot(
        &mut self,
        id: String,
        seat: String,
        baseline: &str,
        stand_in: Option<StandInMember>,
    ) {
        let pool_key = self.pool_key(&id);
        self.monitors.push(MonitorSlot {
            id,
            seat,
            pool_key,
            state: SlotState::Pending,
            open_seq: 0,
            batches: 0,
            budget_exhausted: false,
            timed_out: false,
            error: None,
            in_flight: false,
            primed: false,
            pending: self.pending,
            last_tree: baseline.to_string(),
            last_start: None,
            stand_in,
        });
    }

    /// (core#1973) `need` monitor stand-ins for this attempt, reserved by the engine; none without
    /// an engine channel (or when the run takes no stand-ins).
    /// `bases`: the seats this host admits as a member (codex r1 on #1990), so the engine never
    /// reserves on a base the host would then refuse.
    fn reserve_monitors(
        &self,
        need: usize,
        bases: Vec<String>,
    ) -> Vec<crate::standin::SeatedStandIn> {
        let Some(tx) = self.engine.as_ref() else {
            return Vec::new();
        };
        reserve_stand_ins(
            tx,
            &self.ctx.run_id,
            crate::standin::Role::Monitor,
            need,
            crate::standin::BindingScope {
                ord: Some(self.ctx.ord),
                attempt: Some(self.ctx.attempt),
                ..Default::default()
            },
            Vec::new(),
            bases,
            Instant::now() + RESERVE_WAIT,
        )
    }

    fn scope(&self, monitor_id: &str) -> MonitorScope {
        let workdir = self
            .ctx
            .repo
            .as_ref()
            .map(|r| r.workdir.to_string_lossy().into_owned());
        MonitorScope {
            run_id: self.ctx.run_id.clone(),
            cwd: crate::acp_runner::ChatScope::scratch_for(&self.pool_key(monitor_id)),
            code_graph_db: self.ctx.code_graph_db.clone(),
            read_roots: workdir.into_iter().collect(),
        }
    }

    fn header(&self) -> String {
        let workdir = self
            .ctx
            .repo
            .as_ref()
            .map(|r| r.workdir.display().to_string())
            .unwrap_or_default();
        // A one-shot member reads no file: the diff (or the answer) in this prompt is all it has.
        let reach = if self.one_shot && self.repo_view && self.ctx.repo.is_some() {
            "You run in your own sealed session: your earlier turns are not available. The change \
             is shown below, and the repository as of its tree is readable (read-only) at the \
             path named at the end of this prompt. You cannot write anything."
                .to_string()
        } else if self.one_shot {
            "You run in your own sealed session with no access to the worktree: the change shown \
             below is your whole input. You cannot write anything."
                .to_string()
        } else {
            format!(
                "The worktree is {workdir}. You may Read files there for context; any write is \
                 refused."
            )
        };
        format!(
            "[wicked-core · team member · READ-ONLY reviewer]\n\
             You are a member of the team on a step another agent is working on right now. You \
             advise; you do not decide. The worker may refuse you with evidence, and the gate \
             decides.\n\
             Step criterion: {criterion}\nPhase: {phase}\n\
             {reach}\n\
             Report only defects you can pin to ONE line of the change: `high` (a real bug, data \
             loss, a security hole, or a caller the change breaks) or `medium` (a real defect \
             with limited reach). No style, naming or speculation. A finding is dropped unless \
             `evidence` is the exact text of line `line` of `path` in the tree you were shown.\n\
             Reply with zero or more lines of exactly\n\
             FINDING {{\"severity\":\"high|medium|low\",\"path\":\"<repo-relative path>\",\
             \"line\":<n>,\"evidence\":\"<the exact text of that line>\",\"claim\":\"<what is \
             wrong and why>\",\"suggestion\":\"<optional fix>\"}}\n\
             If the plan needs more steps, you may ask for them with one line\n\
             CHANGE {{\"steps\":[{{\"catalog\":\"<catalog id>\",\"id\":\"<step id>\"}}],\
             \"reason\":\"<why>\"}}\n\
             then a final line DONE. Anything else is ignored.\n",
            criterion = self.ctx.criterion,
            phase = self.ctx.phase,
        )
    }

    fn job(&self, i: usize, final_tree: Option<String>, budget: Duration, cap: usize) -> BatchJob {
        let m = &self.monitors[i];
        BatchJob {
            key: self.key(),
            slot: i,
            monitor_id: m.id.clone(),
            seat: m.seat.clone(),
            pool_key: m.pool_key.clone(),
            needs_open: m.state == SlotState::Pending,
            scope: self.scope(&m.id),
            // A one-shot member remembers nothing: the header goes with every batch.
            // (core#1973) A stand-in member's header opens with the stand-in preface and its lens.
            header: (!m.primed || self.one_shot).then(|| match &m.stand_in {
                Some(si) => format!(
                    "{}\n\n{}",
                    crate::standin::preface(si.lens.as_deref()),
                    self.header()
                ),
                None => self.header(),
            }),
            titles: self.titles.clone(),
            from_tree: m.last_tree.clone(),
            baseline_tree: self.ctx.baseline_tree.clone().unwrap_or_default(),
            final_tree,
            checkpoint_seq: self.last_seq,
            repo: self.ctx.repo.clone(),
            budget,
            until: None,
            diff_cap: cap,
            step_id: self.ctx.step_id.clone(),
            output: None,
            cumulative: self.one_shot,
        }
    }

    /// Raise one admitted finding: `finding.raised` with the attempt's next `raise_seq`.
    fn raise(&mut self, f: &Finding, seq: u32, corroborated_by: Vec<String>) {
        let key = self.key();
        let ev = TeamEvent {
            env: env_of(
                &key,
                &f.seat,
                (f.checkpoint_seq > 0).then(|| format!("checkpoint.reached#{}", f.checkpoint_seq)),
            ),
            body: TeamBody::FindingRaised(FindingRaised {
                raise_seq: seq,
                finding_id: f.finding_id.clone(),
                member_id: f.monitor_id.clone(),
                line_key: Some(super::line_key(&f.path, &f.evidence)),
                anchor: (!f.anchor.is_empty()).then(|| f.anchor.clone()),
                anchor_source: Some(if f.anchor.is_empty() {
                    tev::AnchorSource::None
                } else {
                    tev::AnchorSource::Hunk
                }),
                severity: f.severity,
                target: f.target,
                path: f.path.clone(),
                line: f.line,
                evidence: f.evidence.clone(),
                claim: f.claim.clone(),
                suggestion: f.suggestion.clone(),
                tree: f.tree.clone(),
                in_diff: f.in_diff,
                corroborated_by,
                carried_from_attempt: f.carried_from_attempt,
            }),
        };
        if let Some(id) = self.publish(&ev) {
            self.raised_ids.insert(seq, id);
        }
    }

    /// Carry a dead attempt's unaccepted finding into this attempt (§4.7 replay step 3): the same
    /// finding, re-raised under this attempt's `raise_seq`, marked with the attempt that first
    /// raised it. The final pass re-confirms it against this attempt's `T_final`.
    /// (core#959, operator decision 2026-10-17) A finding the dead attempt held for the operator
    /// keeps its hold: it is settled `held` again in this attempt with the same marks (and the
    /// same vault entry), so a redrive never drops a withdrawal request.
    fn carry(&mut self, mut f: Finding, from_attempt: u32, hold: Option<OperatorHold>) {
        f.carried_from_attempt = Some(f.carried_from_attempt.unwrap_or(from_attempt));
        // The dead attempt's member id is not this attempt's: keep it distinct, so it is never
        // mistaken for (or deduplicated against) a member watching this attempt.
        f.monitor_id = format!("a{from_attempt}:{}", f.monitor_id);
        if let super::Admit::New(lf, seq) = self.book.admit(f) {
            let f = lf.finding.clone();
            self.raise(&f, seq, Vec::new());
            if let Some(h) = hold {
                self.settle_held(
                    seq,
                    &f,
                    &h,
                    format!(
                        "held for the operator: carried from attempt {from_attempt}, where it was \
                         held for the operator; only the operator clears it (core#959)"
                    ),
                    None,
                    super::vault::VAULT_TIMEOUT,
                );
            }
        }
    }

    /// Fold one batch's outcome in: publish the opening, then dedup and raise the survivors.
    fn apply(&mut self, done: BatchDone) {
        let slot = done.slot;
        if slot >= self.monitors.len() {
            return;
        }
        self.monitors[slot].in_flight = false;
        if let Some(opened) = done.opened.clone() {
            let (id, seat) = (
                self.monitors[slot].id.clone(),
                self.monitors[slot].seat.clone(),
            );
            self.joined(Some(slot), &id, Some(&seat), opened.err());
        }
        match done.outcome {
            BatchOutcome::OpenFailed(e) => {
                let m = &mut self.monitors[slot];
                m.state = SlotState::Failed;
                m.error = Some(e);
            }
            BatchOutcome::SnapshotFailed(e) => self.monitors[slot].error = Some(e),
            // The tree did not move: nothing opened, nothing spent.
            BatchOutcome::Skipped => {}
            // The host EVICTS the session on any failed turn, so the slot goes back to `Pending`:
            // the next batch reopens it (a new `member.joined`, the next `open_seq`).
            BatchOutcome::TurnFailed { error, timed_out } => {
                let m = &mut self.monitors[slot];
                m.state = SlotState::Pending;
                m.batches += 1;
                m.primed = false;
                m.timed_out |= timed_out;
                m.error = Some(error);
            }
            BatchOutcome::Reviewed {
                tree,
                candidates,
                rejected,
                changes,
            } => {
                let m = &mut self.monitors[slot];
                m.state = SlotState::Open;
                m.batches += 1;
                m.primed = true;
                m.last_tree = tree.clone();
                let (id, seat) = (m.id.clone(), m.seat.clone());
                self.book.rejected.add(rejected);
                for c in candidates {
                    let finding = Finding {
                        finding_id: String::new(),
                        monitor_id: id.clone(),
                        seat: seat.clone(),
                        severity: c.severity,
                        path: c.raw.path,
                        line: c.raw.line,
                        // Confirmed exact and within the cap (`run_job`): never truncated.
                        evidence: c.raw.evidence,
                        claim: cap_utf8(&c.raw.claim, super::CLAIM_CAP),
                        suggestion: c
                            .raw
                            .suggestion
                            .as_deref()
                            .map(|s| cap_utf8(s, super::CLAIM_CAP)),
                        tree: tree.clone(),
                        in_diff: c.in_diff,
                        checkpoint_seq: done.checkpoint_seq,
                        anchor: c.anchor,
                        carried_from_attempt: None,
                        target: c.target,
                    };
                    if let super::Admit::New(lf, seq) = self.book.admit(finding) {
                        let f = lf.finding.clone();
                        self.raise(&f, seq, Vec::new());
                    }
                }
                for (steps, reason) in changes {
                    self.change_seq += 1;
                    let key = self.key();
                    let ev = TeamEvent {
                        env: env_of(&key, &seat, None),
                        body: TeamBody::ChangeRequested(ChangeRequested {
                            change_id: tev::mint_change_id(
                                &key.0,
                                key.1,
                                key.2,
                                &id,
                                self.change_seq,
                            ),
                            change_seq: self.change_seq,
                            steps,
                            reason,
                        }),
                    };
                    self.publish(&ev);
                }
            }
        }
    }

    /// The members as the ledger reports them (DES §7 `teamLedger.monitors[]`).
    /// [`Self::ledger_monitors`] for the fold: a slot admitted but never opened (an unbound
    /// attempt that ended before its final pass, core#745) ran nothing, so it is not folded as a
    /// `completed` member.
    fn folded_monitors(&self) -> Vec<LedgerMonitor> {
        self.monitors
            .iter()
            .zip(self.ledger_monitors())
            .filter(|(m, _)| !(m.state == SlotState::Pending && m.open_seq == 0 && m.batches == 0))
            .map(|(_, lm)| lm)
            .collect()
    }

    fn ledger_monitors(&self) -> Vec<LedgerMonitor> {
        self.monitors
            .iter()
            .map(|m| LedgerMonitor {
                monitor_id: m.id.clone(),
                seat: m.seat.clone(),
                batches: m.batches,
                status: slot_status(m),
                error: m.error.clone(),
            })
            .collect()
    }
}

fn slot_status(m: &MonitorSlot) -> MonitorStatus {
    if m.state == SlotState::Failed {
        MonitorStatus::Failed
    } else if m.budget_exhausted {
        MonitorStatus::BudgetExhausted
    } else if m.timed_out {
        MonitorStatus::TimedOut
    } else {
        MonitorStatus::Completed
    }
}

// ── Batches (DES-001 §4.3–§4.6) ─────────────────────────────────────────────────────────────────

/// One batch, runnable off the supervisor (it owns everything it reads).
#[derive(Debug, Clone)]
pub struct BatchJob {
    pub key: UnitKey,
    slot: usize,
    monitor_id: String,
    seat: String,
    pool_key: String,
    needs_open: bool,
    scope: MonitorScope,
    header: Option<String>,
    titles: Vec<String>,
    from_tree: String,
    baseline_tree: String,
    /// `Some` at the final pass: the tree is already snapshotted.
    final_tree: Option<String>,
    checkpoint_seq: u64,
    repo: Option<Repo>,
    budget: Duration,
    /// (core#1822, codex r3) A final batch's turn ends by this instant, whatever its preparation
    /// took: its budget is cut to what is left right before the turn starts.
    until: Option<Instant>,
    diff_cap: usize,
    step_id: String,
    /// (ASK-K3b, §4.6) `Some` = the OUTPUT target: the step changed no tree (or has none), so
    /// the batch reviews the worker's answer, not a diff. Set by the final pass only.
    output: Option<String>,
    /// A one-shot member ([`MonitorHost::one_shot`]) remembers no earlier batch: beside the
    /// change since its last batch (reviewed in full, as every batch is), it is told which files
    /// the step has changed since the baseline, so the new change reads in context. The diff
    /// itself stays incremental: a cumulative one would re-send the same capped prefix every
    /// batch and crowd later edits out (codex review round 7).
    cumulative: bool,
}

/// A confirmed, above-bar finding a batch found, before dedup.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Candidate {
    raw: RawFinding,
    severity: Severity,
    in_diff: bool,
    anchor: String,
    target: tev::FindingTarget,
}

#[derive(Debug, Clone, PartialEq)]
enum BatchOutcome {
    OpenFailed(String),
    SnapshotFailed(String),
    /// The tree id equals the last batch's: no model turn.
    Skipped,
    TurnFailed {
        error: String,
        timed_out: bool,
    },
    Reviewed {
        tree: String,
        candidates: Vec<Candidate>,
        rejected: Rejected,
        changes: Vec<(Vec<tev::PlanStep>, String)>,
    },
}

/// A finished batch, folded back in by the supervisor.
#[derive(Debug, Clone)]
pub struct BatchDone {
    pub key: UnitKey,
    slot: usize,
    checkpoint_seq: u64,
    /// `Some` when the batch opened the member's session (its result).
    opened: Option<Result<(), String>>,
    outcome: BatchOutcome,
}

const TITLES_PER_BATCH: usize = 20;

/// Run one batch: snapshot once and skip when the tree is unchanged; else open the session if
/// this is its first reviewed batch (members open lazily), prompt the member with the incremental
/// diff, and put every `FINDING` through parse → bar → confirm → anchor.
impl BatchJob {
    /// The turn's budget as it starts: its own, cut to what is left before `until`.
    fn turn_budget(&self) -> Duration {
        match self.until {
            Some(u) => self.budget.min(u.saturating_duration_since(Instant::now())),
            None => self.budget,
        }
    }
}

/// (core#1822) What a turn with no budget left answers: it is not started.
const NO_TIME_LEFT: &str = "no time left in the final pass for this turn";

pub fn run_job(job: &BatchJob, host: &dyn MonitorHost) -> BatchDone {
    let done = |opened, outcome| BatchDone {
        key: job.key.clone(),
        slot: job.slot,
        checkpoint_seq: job.checkpoint_seq,
        opened,
        outcome,
    };
    if let Some(text) = job.output.as_deref() {
        return review_output(job, text, host);
    }
    let Some(repo) = job.repo.as_ref() else {
        return done(
            None,
            BatchOutcome::SnapshotFailed("no worktree".to_string()),
        );
    };
    let tree = match job.final_tree.clone() {
        Some(t) => t,
        None => match repo.snapshot() {
            Ok(t) => t,
            Err(e) => return done(None, BatchOutcome::SnapshotFailed(e.to_string())),
        },
    };
    // An `execute` that wrote nothing costs one snapshot — no session, no model turn.
    if tree == job.from_tree {
        return done(None, BatchOutcome::Skipped);
    }
    let mut opened = None;
    if job.needs_open {
        let r = host.open(&job.pool_key, &job.seat, &job.scope);
        opened = Some(r.clone());
        if let Err(e) = r {
            return done(opened, BatchOutcome::OpenFailed(e));
        }
    }
    let mut prompt = job.header.clone().unwrap_or_default();
    prompt.push_str(&format!(
        "\n[{} — tree {tree}; the change since tree {}]\n",
        if job.final_tree.is_some() {
            "final pass: the worker's turn has ended, this is the settled tree"
        } else {
            "batch"
        },
        job.from_tree
    ));
    // A one-shot member remembers no earlier batch: say what the step changed before this one.
    if job.cumulative && !job.baseline_tree.is_empty() && job.from_tree != job.baseline_tree {
        let all = repo.changed_paths(&job.baseline_tree, &tree);
        let new = repo.changed_paths(&job.from_tree, &tree);
        let earlier: Vec<&String> = all.iter().filter(|p| !new.contains(*p)).collect();
        if !earlier.is_empty() {
            prompt.push_str(
                "Files this step changed earlier (reviewed in earlier batches, not shown):\n",
            );
            for p in earlier.iter().take(TITLES_PER_BATCH) {
                prompt.push_str(&format!("- {p}\n"));
            }
        }
    }
    if !job.titles.is_empty() {
        prompt.push_str("Tool calls since the last batch:\n");
        for t in job.titles.iter().rev().take(TITLES_PER_BATCH).rev() {
            prompt.push_str(&format!("- {}\n", cap_utf8(t, super::TITLE_CAP)));
        }
    }
    prompt.push_str("```diff\n");
    prompt.push_str(&repo.diff(&job.from_tree, &tree, job.diff_cap));
    prompt.push_str("\n```\n");
    let started = Instant::now();
    // (§8.8) The repository at exactly the tree this batch's diff ends at.
    let view = RepoView {
        repo: repo.clone(),
        tree: tree.clone(),
    };
    let budget = job.turn_budget();
    if budget.is_zero() {
        return done(
            opened,
            BatchOutcome::TurnFailed {
                error: NO_TIME_LEFT.into(),
                timed_out: true,
            },
        );
    }
    let reply = match host.turn(&job.pool_key, &prompt, budget, Some(&view)) {
        Ok(r) => r,
        Err(error) => {
            let timed_out = started.elapsed() >= budget;
            return done(opened, BatchOutcome::TurnFailed { error, timed_out });
        }
    };
    let (parsed, malformed) = parse_reply(&reply);
    let mut rejected = Rejected {
        malformed,
        ..Rejected::default()
    };
    let in_diff_paths = repo.changed_paths(&job.baseline_tree, &tree);
    let mut candidates = Vec::new();
    for f in parsed {
        let Some(severity) = Severity::parse(&f.severity) else {
            rejected.below_bar += 1;
            continue;
        };
        // `evidence` IS the line text (DES §7: ≤ 512 B). A longer quote is refused HERE, as
        // unconfirmed — never confirmed exact and then truncated.
        if f.evidence.len() > super::EVIDENCE_CAP {
            rejected.unconfirmed += 1;
            eprintln!(
                "wicked-core: team: {}:{}:{} member {} finding at {}:{} rejected as unconfirmed: \
                 evidence over cap ({} B > {} B)",
                job.key.0,
                job.key.1,
                job.key.2,
                job.monitor_id,
                f.path,
                f.line,
                f.evidence.len(),
                super::EVIDENCE_CAP
            );
            continue;
        }
        let text = repo.file(&tree, &f.path);
        if !confirm(text.as_deref(), f.line, &f.evidence) {
            rejected.unconfirmed += 1;
            continue;
        }
        let in_diff = in_diff_paths.contains(&f.path);
        let anchor = super::anchor_of(text.as_deref(), f.line);
        candidates.push(Candidate {
            raw: f,
            severity,
            in_diff,
            anchor,
            target: tev::FindingTarget::Tree,
        });
    }
    done(
        opened,
        BatchOutcome::Reviewed {
            tree,
            candidates,
            rejected,
            changes: super::parse_change_lines(&reply),
        },
    )
}

/// (ASK-K3b; DES-ASK-TEAM-CHAT-001 §4.6; DES-TEAMING-001 rev 14 §4.6 step 2) The final batch over
/// a step's OUTPUT: the member is shown the worker's answer (capped at `diff_cap`, truncation
/// disclosed) with the step criterion, and every `FINDING` goes through the same parse → bar →
/// confirm pipeline as a diff batch, against the answer text instead of a tree file: `path` is
/// the step id, `line` a line of the answer, `evidence` that exact line or the finding is
/// `unconfirmed`. The bar is `{medium}`: a `high` is recorded `medium` (an answer passes no work
/// through the gate, so a HIGH has no referent — T1 §6.3), `low` is `belowBar` as today.
fn review_output(job: &BatchJob, text: &str, host: &dyn MonitorHost) -> BatchDone {
    let done = |opened, outcome| BatchDone {
        key: job.key.clone(),
        slot: job.slot,
        checkpoint_seq: job.checkpoint_seq,
        opened,
        outcome,
    };
    let mut opened = None;
    if job.needs_open {
        let r = host.open(&job.pool_key, &job.seat, &job.scope);
        opened = Some(r.clone());
        if let Err(e) = r {
            return done(opened, BatchOutcome::OpenFailed(e));
        }
    }
    let shown = shown_output(text, job.diff_cap);
    let mut prompt = job.header.clone().unwrap_or_default();
    prompt.push_str(&format!(
        "
[final pass: the worker's turn has ended and this step (`{step}`) changed no tree —          review the worker's ANSWER against the step criterion]
         Report only defects you can pin to ONE line of the answer: `path` is the step id          `{step}`, `line` the 1-based line number IN THE ANSWER below, `evidence` the exact text          of that line. A repo path named inside the answer is not confirmed here. The bar is          `medium`: nothing leaves the machine from an answer, so a `high` is recorded as          `medium`.
",
        step = job.step_id
    ));
    if shown.len() < text.len() {
        prompt.push_str(&format!(
            "The answer is shown truncated at {} of {} bytes.
",
            shown.len(),
            text.len()
        ));
    }
    prompt.push_str(
        "```answer
",
    );
    prompt.push_str(&shown);
    prompt.push_str(
        "
```
",
    );
    let started = Instant::now();
    // (§8.8) A bound step that changed no tree: the member may still read the settled tree.
    let view = job
        .repo
        .as_ref()
        .zip(job.final_tree.as_ref())
        .map(|(repo, tree)| RepoView {
            repo: repo.clone(),
            tree: tree.clone(),
        });
    let budget = job.turn_budget();
    if budget.is_zero() {
        return done(
            opened,
            BatchOutcome::TurnFailed {
                error: NO_TIME_LEFT.into(),
                timed_out: true,
            },
        );
    }
    let reply = match host.turn(&job.pool_key, &prompt, budget, view.as_ref()) {
        Ok(r) => r,
        Err(error) => {
            let timed_out = started.elapsed() >= budget;
            return done(opened, BatchOutcome::TurnFailed { error, timed_out });
        }
    };
    // `path` must be the step id the prompt named, verbatim (a step id is not a repo path and may
    // carry characters one may not): a finding that cites anything else is malformed here, and a
    // finding on the answer is confirmed byte-exact against the text the member was shown.
    let (parsed, malformed) = parse_reply_for_step(&reply, &job.step_id);
    let mut rejected = Rejected {
        malformed,
        ..Rejected::default()
    };
    let mut candidates = Vec::new();
    for f in parsed {
        let Some(severity) = Severity::parse(&f.severity) else {
            rejected.below_bar += 1;
            continue;
        };
        if f.evidence.len() > super::EVIDENCE_CAP || !confirm(Some(&shown), f.line, &f.evidence) {
            rejected.unconfirmed += 1;
            continue;
        }
        let severity = match severity {
            Severity::High => Severity::Medium,
            s => s,
        };
        // T1 rev 14 §4.6 step 3: an output finding is `inDiff:false` with an empty anchor.
        candidates.push(Candidate {
            raw: f,
            severity,
            in_diff: false,
            anchor: String::new(),
            target: tev::FindingTarget::Output,
        });
    }
    done(
        opened,
        BatchOutcome::Reviewed {
            tree: job.final_tree.clone().unwrap_or_default(),
            candidates,
            rejected,
            changes: super::parse_change_lines(&reply),
        },
    )
}

/// The answer text as the member sees it (and is confirmed against): capped at `cap` bytes, cut
/// at the last LINE boundary within the cap — a partial trailing line is not shown, so no
/// fragment that equals no complete line of the answer can ever be confirmed as evidence (codex
/// review of #739 round 2). A single over-long line shows nothing confirmable.
fn shown_output(text: &str, cap: usize) -> String {
    let capped = cap_utf8(text, cap);
    if capped.len() == text.len() {
        return capped;
    }
    match capped.rfind('\n') {
        Some(i) => capped[..=i].to_string(),
        None => String::new(),
    }
}

// ── The run's stream, as the supervisor keeps it ────────────────────────────────────────────────

/// (core#959) What holds a boundary finding for the operator, as the stream recorded it: carried
/// forward into a redriven attempt, never dropped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OperatorHold {
    pub withdrawal_requested: Option<String>,
    pub evidence_gone: Option<String>,
    /// The vault entry the hold was recorded under, when it was.
    pub vault_entry: Option<String>,
}

/// What the stream says about one attempt (from replay and from the live tail alike).
#[derive(Debug, Clone, Default)]
struct AttemptSeen {
    claimed_id: i64,
    claimed_at: i64,
    by: String,
    completed: bool,
    folded: bool,
    /// Claimed by THIS process (its runner is alive to wait for a fold).
    live: bool,
    raised: Vec<(Envelope, FindingRaised)>,
    accepted: BTreeSet<String>,
    closed: BTreeSet<String>,
    /// (core#959) The findings this attempt held for the operator, by finding id.
    holds: BTreeMap<String, OperatorHold>,
}

impl AttemptSeen {
    /// The findings a dead attempt leaves unresolved: raised, and neither accepted by the worker
    /// nor withdrawn / superseded.
    /// (core#959) …each with the operator hold it carries, if any.
    /// A held finding is carried whatever the worker answered (only the operator clears it).
    fn unresolved(&self) -> Vec<(Envelope, FindingRaised, Option<OperatorHold>)> {
        self.raised
            .iter()
            .filter(|(_, f)| {
                self.holds.contains_key(&f.finding_id)
                    || (!self.accepted.contains(&f.finding_id)
                        && !self.closed.contains(&f.finding_id))
            })
            .map(|(e, f)| (e.clone(), f.clone(), self.holds.get(&f.finding_id).cloned()))
            .collect()
    }
}

#[derive(Debug, Clone, Default)]
struct RunState {
    floor: i64,
    /// The PA seat instance (`path.started.cli`): never a member candidate.
    pa: String,
    roster: Vec<String>,
    band: Option<String>,
    asked: u8,
    /// `path.started` was missing at replay: rows before the gap are gone (§4.7).
    gap: bool,
    attempts: BTreeMap<(u32, u32), AttemptSeen>,
    /// (core#959) The run's evidence root ([`LiveTeamRun::evidence_root`]).
    evidence_root: Option<String>,
}

impl RunState {
    /// The attempt's member plan: the target from the band and the PA's ask, the candidates in
    /// roster order minus the PA (the PA is never a member; a creator among the candidates is
    /// dropped by [`UnitTeam::summon`] before admission, core#1028).
    fn plan(&self) -> TeamPlan {
        TeamPlan {
            monitors: monitor_target(self.band.as_deref(), self.asked),
            candidates: self
                .roster
                .iter()
                .filter(|s| **s != self.pa)
                .cloned()
                .collect(),
        }
    }
}

impl TeamPlan {
    /// (core#810) The attempt's plan with the unit's POOL monitors (`step.claimed.monitors`, as
    /// distribution seated them) summoned first, and a target of at least their count — the band's
    /// target still applies when it is higher (a pool never watches less), and
    /// [`MAX_MONITORS`] caps both. The rest of the roster stays behind them as the fallback order,
    /// so a pool monitor that [`UnitTeam::summon`] cannot seat (the creator's own instance after a
    /// failover, dropped silently since it was never eligible, core#1028; or one the host does not
    /// admit, disclosed) is skipped and the next candidate fills in.
    pub(crate) fn with_pool(mut self, monitors: &[String]) -> Self {
        if monitors.is_empty() {
            return self;
        }
        let pooled = u8::try_from(monitors.len()).unwrap_or(MAX_MONITORS);
        self.monitors = self.monitors.max(pooled).min(MAX_MONITORS);
        let rest: Vec<String> = self
            .candidates
            .into_iter()
            .filter(|c| !monitors.contains(c))
            .collect();
        self.candidates = monitors.iter().cloned().chain(rest).collect();
        self
    }
}

// ── The supervisor core (synchronous: the thread drives it, tests pump it) ──────────────────────

/// What the core asks its driver to run off the cursor thread.
pub enum Job {
    /// One member batch; its result comes back through [`SupervisorCore::apply_batch`].
    Batch(Box<BatchJob>),
    /// An attempt's final pass (publishes its own facts, then `ledger.folded`).
    FinalPass(Box<FinalPassJob>),
    /// A member's turn answering the PA's `HELP:` question.
    Help(Box<HelpJob>),
    /// (T4) A checkpoint's diff re-score (§8.7).
    Rescore(Arc<Mutex<UnitTeam>>),
}

/// (T4, §8.7) Re-score an attempt's settled diff: snapshot the tree through the pinned git dir,
/// and when the bound admits it, send the tree and the paths that differ from the attempt's
/// baseline to the engine (`Command::TeamRescored`), which scores them against the run's graph.
/// `at_completion`: the re-score at `step.completed` (only a changed tree is needed).
pub fn rescore(unit: &Arc<Mutex<UnitTeam>>, at_completion: bool) {
    let (repo, baseline, engine, key) = {
        let mut u = unit.lock().unwrap_or_else(|p| p.into_inner());
        if !at_completion {
            u.rescores.in_flight = false;
        }
        match (
            u.ctx.repo.clone(),
            u.ctx.baseline_tree.clone(),
            u.engine.clone(),
        ) {
            (Some(r), Some(b), Some(e)) => (r, b, e, u.key()),
            _ => return,
        }
    };
    let tree = match repo.snapshot() {
        Ok(t) => t,
        Err(e) => {
            eprintln!(
                "wicked-core: team re-score of {}:{}:{} skipped: the snapshot failed ({e:#})",
                key.0, key.1, key.2
            );
            return;
        }
    };
    let seq = {
        let mut u = unit.lock().unwrap_or_else(|p| p.into_inner());
        u.rescores.admit(&tree, Instant::now(), at_completion)
    };
    let Some(rescore_seq) = seq else {
        return;
    };
    let paths: Vec<String> = repo.changed_paths(&baseline, &tree).into_iter().collect();
    let _ = engine.send(crate::command::Command::TeamRescored {
        run_id: key.0,
        ord: key.1,
        attempt: key.2,
        rescore_seq,
        tree,
        paths,
    });
}

/// The supervisor's state over every armed run.
pub struct SupervisorCore {
    pub(crate) cfg: SupervisorConfig,
    runs: HashMap<String, RunState>,
    units: HashMap<UnitKey, Arc<Mutex<UnitTeam>>>,
    host: Arc<dyn MonitorHost>,
    council: Arc<dyn Council>,
    pub_: Publisher,
    /// Runs whose rows arrived while they were not armed, and when the engine was last asked.
    unknown: HashMap<String, Option<Instant>>,
    /// Runs whose `path.ended` was seen.
    ended: HashSet<String>,
    /// Help questions already taken (`help_id`).
    helped: HashSet<String>,
}

impl SupervisorCore {
    pub fn new(
        cfg: SupervisorConfig,
        host: Arc<dyn MonitorHost>,
        council: Arc<dyn Council>,
    ) -> Self {
        let pub_ = Publisher::new(cfg.bus());
        Self {
            cfg,
            runs: HashMap::new(),
            units: HashMap::new(),
            host,
            council,
            pub_,
            unknown: HashMap::new(),
            ended: HashSet::new(),
            helped: HashSet::new(),
        }
    }

    /// Arm `run` from its persisted team state (P1's replay set): its floor is its `path.started`.
    pub fn arm(&mut self, run: &LiveTeamRun) {
        let Some(floor) = run.team.stream_floor else {
            return;
        };
        self.unknown.remove(&run.run_id);
        if let Some(st) = self.runs.get_mut(&run.run_id) {
            if st.evidence_root.is_none() {
                st.evidence_root = run.evidence_root.clone();
            }
        }
        self.runs.entry(run.run_id.clone()).or_insert(RunState {
            floor,
            // The engine's own record of the seats (the PA first): the members' candidates even
            // when `path.started` has aged off the bus. `path.started`, when read, restates them.
            pa: run.roster.first().cloned().unwrap_or_default(),
            roster: run.roster.clone(),
            // Unknown until `path.started` is read: a missing one is the gap (§4.7).
            gap: true,
            evidence_root: run.evidence_root.clone(),
            ..Default::default()
        });
    }

    /// The runs armed but not yet read from their floor, with their floors.
    pub fn floors(&self) -> Vec<(String, i64)> {
        self.runs
            .iter()
            .map(|(r, s)| (r.clone(), s.floor))
            .collect()
    }

    /// Consume one row. Returns the jobs the row makes due. Whether a row starts anything is
    /// decided by its attempt's liveness (the claim's time against this boot), never by whether
    /// it was read in replay or live (review round 2 on #628, D5). Idempotent: rows are applied
    /// by entity id, so a row seen both in replay and live changes nothing the second time.
    pub fn on_row(&mut self, row: &TeamRow) -> Vec<Job> {
        let run_id = row.event.env.run_id.clone();
        let env = row.event.env.clone();
        if let TeamBody::PathStarted(b) = &row.event.body {
            if self.ended.contains(&run_id) {
                return Vec::new();
            }
            self.unknown.remove(&run_id);
            let st = self.runs.entry(run_id.clone()).or_default();
            if st.floor == 0 || row.event_id <= st.floor {
                st.floor = row.event_id;
            }
            st.pa = b.cli.clone();
            st.roster = b.roster.clone();
            st.gap = false;
            // (core#959, codex r1) A run launched after this supervisor started learns its
            // evidence root here.
            if b.evidence_root.is_some() {
                st.evidence_root = b.evidence_root.clone();
            }
            return Vec::new();
        }
        if !self.runs.contains_key(&run_id) {
            // Asked about (rate-limited, `ARM_RETRY`) until the engine lists it or it ends: a
            // run resumed from a pause starts publishing again and is armed then.
            if !self.ended.contains(&run_id) {
                self.unknown.entry(run_id).or_insert(None);
            }
            return Vec::new();
        }
        let boot_ms = self.cfg.boot_ms;
        let key = |env: &Envelope| -> Option<(u32, u32)> { Some((env.ord?, env.attempt?)) };
        match &row.event.body {
            TeamBody::PlanProposed(b) => {
                let st = self.runs.get_mut(&run_id).expect("armed");
                // (ASK-K1b) The ask RATCHETS: a later proposal (a PA `PLAN+`, a human edit adding
                // one step) restates no ask, and must never drop the reviewer the launch asked
                // for — the ratchet is the §8.5 rule ("it only goes up") applied to members.
                st.asked = st.asked.max(b.monitors.asked);
            }
            // core#745 (a): a re-pick moves the PA, so the member candidates follow it — the new
            // PA is never offered as its own reviewer, the former PA becomes a candidate.
            TeamBody::PathRepicked(b) => {
                let st = self.runs.get_mut(&run_id).expect("armed");
                if !b.to.is_empty() {
                    st.pa = b.to.clone();
                }
            }
            TeamBody::PlanAccepted(b) => {
                let st = self.runs.get_mut(&run_id).expect("armed");
                st.band = (!b.band.trim().is_empty()).then(|| b.band.clone());
            }
            TeamBody::PlanRevised(b) => {
                let st = self.runs.get_mut(&run_id).expect("armed");
                if !b.to_band.trim().is_empty() {
                    st.band = Some(b.to_band.clone());
                }
            }
            TeamBody::StepClaimed(b) => {
                let Some(k) = key(&env) else {
                    return Vec::new();
                };
                let st = self.runs.get_mut(&run_id).expect("armed");
                // Live = claimed by THIS process (its runner is alive to wait for a fold): the
                // claim's own time against this boot, never whether the row was read in replay —
                // a claim from before the boot is dead however late the tail was read.
                let live = env.at >= boot_ms;
                let seen = st.attempts.entry(k).or_default();
                if seen.claimed_id != 0 {
                    return Vec::new();
                }
                seen.claimed_id = row.event_id;
                seen.claimed_at = env.at;
                seen.by = env.by.clone();
                seen.live = live;
                if live {
                    return self.attach(&run_id, k, row.event_id, &env, b);
                }
            }
            TeamBody::CheckpointReached(b) => {
                if let Some(k) = key(&env) {
                    let uk = (run_id.clone(), k.0, k.1);
                    if let Some(arc) = self.units.get(&uk) {
                        let mut u = arc.lock().unwrap_or_else(|p| p.into_inner());
                        u.last_seq = u.last_seq.max(b.seq);
                        u.titles.push(b.title.clone());
                        if kind_may_change_tree(&b.kind) {
                            u.pending = true;
                            for m in &mut u.monitors {
                                m.pending = true;
                            }
                            // (T4) A tree-changing checkpoint may re-score the diff (§8.7).
                            if u.engine.is_some()
                                && u.ctx.repo.is_some()
                                && u.rescores.may_start(Instant::now())
                            {
                                u.rescores.in_flight = true;
                                return vec![Job::Rescore(Arc::clone(arc))];
                            }
                        }
                    }
                }
            }
            TeamBody::FindingRaised(b) => {
                if let Some(k) = key(&env) {
                    let st = self.runs.get_mut(&run_id).expect("armed");
                    let seen = st.attempts.entry(k).or_default();
                    if !seen.raised.iter().any(|(_, f)| f.raise_seq == b.raise_seq) {
                        seen.raised.push((env.clone(), b.clone()));
                    }
                }
            }
            TeamBody::AdviceAnswered(b) => {
                if let Some(k) = key(&env) {
                    let st = self.runs.get_mut(&run_id).expect("armed");
                    let seen = st.attempts.entry(k).or_default();
                    if b.disposition == tev::AdviceDisposition::Accepted {
                        seen.accepted.insert(b.finding_id.clone());
                    } else {
                        seen.accepted.remove(&b.finding_id);
                    }
                }
            }
            TeamBody::FindingSettled(b) => {
                if let Some(k) = key(&env) {
                    let st = self.runs.get_mut(&run_id).expect("armed");
                    let seen = st.attempts.entry(k).or_default();
                    // (core#959) A `withdrawn` row on a boundary finding predates the rule: it is a
                    // withdrawal request pending the operator, never a close.
                    let boundary = seen
                        .raised
                        .iter()
                        .find(|(_, f)| f.finding_id == b.finding_id)
                        .is_some_and(|(_, f)| super::names_boundary_circumvention(&f.claim));
                    let hold = match b.status {
                        SettledStatus::Held
                            if b.withdrawal_requested.is_some() || b.evidence_gone.is_some() =>
                        {
                            Some(OperatorHold {
                                withdrawal_requested: b.withdrawal_requested.clone(),
                                evidence_gone: b.evidence_gone.clone(),
                                vault_entry: b.vault_entry.clone(),
                            })
                        }
                        SettledStatus::Withdrawn if boundary => Some(OperatorHold {
                            withdrawal_requested: Some(b.reason.clone()),
                            evidence_gone: None,
                            vault_entry: b.vault_entry.clone(),
                        }),
                        SettledStatus::Superseded if boundary => Some(OperatorHold {
                            withdrawal_requested: None,
                            evidence_gone: Some(b.reason.clone()),
                            vault_entry: b.vault_entry.clone(),
                        }),
                        _ => None,
                    };
                    match hold {
                        Some(h) => {
                            seen.holds.insert(b.finding_id.clone(), h);
                        }
                        None if b.status != SettledStatus::Held => {
                            seen.closed.insert(b.finding_id.clone());
                        }
                        None => {}
                    }
                }
            }
            TeamBody::HelpRequested(b) => {
                let Some(k) = key(&env) else {
                    return Vec::new();
                };
                let live = self
                    .runs
                    .get(&run_id)
                    .and_then(|st| st.attempts.get(&k))
                    .is_some_and(|a| a.live);
                // A dead attempt's question has nobody waiting on its answer (and a member turn
                // would burn tokens for it), in any read mode.
                if !live || !self.helped.insert(b.help_id.clone()) {
                    return Vec::new();
                }
                return self.help_job(&run_id, k, &env, b).into_iter().collect();
            }
            TeamBody::StepCompleted(b) => {
                let Some(k) = key(&env) else {
                    return Vec::new();
                };
                let st = self.runs.get_mut(&run_id).expect("armed");
                let seen = st.attempts.entry(k).or_default();
                if seen.completed {
                    return Vec::new();
                }
                seen.completed = true;
                // An attempt of this process whose claim the supervisor never read (it cannot
                // happen with a whole stream) still gets a fold — `stream_gap`, which pauses —
                // rather than none, so its runner is not left to its timeout.
                let unseen = seen.claimed_id == 0 && env.at >= boot_ms;
                if !seen.live && !unseen {
                    return Vec::new();
                }
                let claimed_id = seen.claimed_id;
                let uk = (run_id.clone(), k.0, k.1);
                let unit = match self.units.remove(&uk) {
                    Some(u) => u,
                    None if unseen => Arc::new(Mutex::new(UnitTeam::new(
                        AttachCtx {
                            run_id: run_id.clone(),
                            ord: k.0,
                            attempt: k.1,
                            creator: env.by.clone(),
                            plan: TeamPlan::default(),
                            repo: None,
                            bound: false,
                            baseline_tree: None,
                            criterion: String::new(),
                            phase: String::new(),
                            step_id: b.step_id.clone(),
                            code_graph_db: None,
                            evidence_root: st.evidence_root.clone(),
                        },
                        self.pub_.clone(),
                    ))),
                    None => return Vec::new(),
                };
                let gap = unseen
                    || st.gap && k.1 > 0 && !st.attempts.keys().any(|(o, a)| *o == k.0 && *a < k.1);
                return vec![Job::FinalPass(Box::new(FinalPassJob {
                    unit,
                    ok: b.status == StepCompletion::Ok,
                    completed_at: env.at,
                    claimed_id,
                    gap,
                    budget: self.cfg.final_pass_budget,
                    limits: self.cfg.limits,
                    max_disputes: self.cfg.max_disputes,
                    bus_db: self.cfg.bus_db.clone(),
                    members: st
                        .attempts
                        .iter()
                        .filter(|((o, _), _)| *o == k.0)
                        .map(|((_, a), s)| (*a, s.by.clone()))
                        .collect(),
                    pa: st.pa.clone(),
                    output: self.cfg.outputs.get(&b.output_ref),
                }))];
            }
            TeamBody::LedgerFolded(_) => {
                if let Some(k) = key(&env) {
                    let st = self.runs.get_mut(&run_id).expect("armed");
                    st.attempts.entry(k).or_default().folded = true;
                }
            }
            TeamBody::PathEnded(_) => {
                self.forget(&run_id);
                self.ended.insert(run_id);
            }
            _ => {}
        }
        Vec::new()
    }

    /// Start watching a live attempt: its members, and the dead attempts' findings it carries.
    fn attach(
        &mut self,
        run_id: &str,
        k: (u32, u32),
        claimed_id: i64,
        env: &Envelope,
        b: &tev::StepClaimed,
    ) -> Vec<Job> {
        let st = self.runs.get(run_id).expect("armed");
        let repo = match (&b.repo, &b.baseline_tree) {
            (Some(r), Some(_)) if !r.git_dir.is_empty() => Some(Repo {
                workdir: PathBuf::from(&r.workdir),
                git_dir: PathBuf::from(&r.git_dir),
            }),
            _ => None,
        };
        let ctx = AttachCtx {
            run_id: run_id.to_string(),
            ord: k.0,
            attempt: k.1,
            creator: env.by.clone(),
            plan: st.plan().with_pool(&b.monitors),
            repo,
            // A `repo` record of any shape means a worktree: when the dispatch snapshot failed
            // the runner still names the workdir, with an EMPTY `git_dir` (codex review of #739
            // round 2) — bound, baseline missing, refused below as today.
            bound: b.repo.is_some(),
            baseline_tree: b.baseline_tree.clone(),
            criterion: b.criterion.clone(),
            phase: b.phase.clone(),
            step_id: b.step_id.clone(),
            code_graph_db: b.code_graph_db.clone(),
            evidence_root: st.evidence_root.clone(),
        };
        // The findings a dead earlier attempt of this unit left unresolved (§4.7 step 3).
        let carried: Vec<(u32, Envelope, FindingRaised, Option<OperatorHold>)> = st
            .attempts
            .iter()
            // Any dead earlier attempt of the unit, folded or not: a fold the dead process
            // published may never have reached its gate.
            // (core#959, codex r1) …and any earlier attempt of THIS process (a same-process retry):
            // only its findings held for the operator, which no retry may drop.
            .filter(|((o, a), _)| *o == k.0 && *a < k.1)
            .flat_map(|((_, a), s)| {
                let live = s.live;
                s.unresolved()
                    .into_iter()
                    .filter(move |(_, _, h)| !live || h.is_some())
                    .map(move |(e, f, h)| (*a, e, f, h))
            })
            .collect();
        // (codex r1) The hold of each finding across every carried attempt, merged: a later
        // attempt's hold must not be lost to an earlier bare copy winning the dedup.
        let mut merged: BTreeMap<String, OperatorHold> = BTreeMap::new();
        for (_, _, f, h) in &carried {
            if let Some(h) = h {
                let m = merged.entry(f.finding_id.clone()).or_default();
                m.withdrawal_requested = m
                    .withdrawal_requested
                    .take()
                    .or_else(|| h.withdrawal_requested.clone());
                m.evidence_gone = m.evidence_gone.take().or_else(|| h.evidence_gone.clone());
                m.vault_entry = m.vault_entry.take().or_else(|| h.vault_entry.clone());
            }
        }
        let _ = claimed_id;
        let mut unit = UnitTeam::new(ctx, self.pub_.clone());
        unit.rescores = Rescores::from_baseline(b.baseline_tree.as_deref().unwrap_or_default());
        unit.engine = self.cfg.engine.clone();
        unit.vault = self.cfg.vault.clone();
        for (from, e, f, _) in carried {
            let hold = merged.get(&f.finding_id).cloned();
            unit.carry(super::runner::finding_of(&e, &f), from, hold);
        }
        // core#745 (b): an UNBOUND unit has no tree change to wait for, so its members are
        // summoned at the claim — a refusal (or "no distinct seat") is on the record while the PA
        // works, not after its step; an admitted member still opens with its final-pass batch.
        if unit.ctx.repo.is_none() && !unit.ctx.bound {
            unit.summon(&*self.host);
        }
        self.units
            .insert((run_id.to_string(), k.0, k.1), Arc::new(Mutex::new(unit)));
        Vec::new()
    }

    fn help_job(
        &self,
        run_id: &str,
        k: (u32, u32),
        env: &Envelope,
        b: &tev::HelpRequested,
    ) -> Option<Job> {
        let st = self.runs.get(run_id)?;
        let uk = (run_id.to_string(), k.0, k.1);
        // Prefer a member already watching the attempt, then the roster; never the asker or the PA.
        let watching: Vec<String> = self
            .units
            .get(&uk)
            .map(|u| {
                u.lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .monitors
                    .iter()
                    .filter(|m| m.state != SlotState::Failed)
                    .map(|m| m.seat.clone())
                    .collect()
            })
            .unwrap_or_default();
        let candidates: Vec<String> = watching
            .into_iter()
            .chain(st.roster.iter().cloned())
            .filter(|s| *s != env.by && *s != st.pa)
            .collect();
        let repo = self
            .units
            .get(&uk)
            .and_then(|u| u.lock().unwrap_or_else(|p| p.into_inner()).ctx.repo.clone());
        let workdir = repo
            .as_ref()
            .map(|r| r.workdir.to_string_lossy().into_owned());
        Some(Job::Help(Box::new(HelpJob {
            key: uk,
            help_id: b.help_id.clone(),
            question: b.question.clone(),
            context: b.context.clone(),
            candidates,
            read_roots: workdir.into_iter().collect(),
            repo,
            budget: self.cfg.limits.monitor_turn_budget,
        })))
    }

    /// Forget a run: close its members' sessions.
    fn forget(&mut self, run_id: &str) {
        let keys: Vec<UnitKey> = self
            .units
            .keys()
            .filter(|(r, _, _)| r == run_id)
            .cloned()
            .collect();
        for k in keys {
            if let Some(u) = self.units.remove(&k) {
                let u = u.lock().unwrap_or_else(|p| p.into_inner());
                for m in &u.monitors {
                    // Every admitted member, whatever its slot says: a turn may run on the host
                    // while the slot is `Pending` (a first batch in flight, or a batch overlapping
                    // a failed one; codex review rounds 2 and 6).
                    self.host.close(&m.pool_key);
                }
            }
        }
        // …and every member of the run the host still runs (a final pass in flight is no longer
        // in `units`; codex review round 3).
        self.host.close_run(run_id);
        self.runs.remove(run_id);
        self.unknown.remove(run_id);
    }

    /// The batches due at `now` (DES-001 §4.3): a member with a pending tree change, no batch in
    /// flight, budget left, and at least `batch_min_interval` since its previous batch started.
    /// Members are summoned here — lazily, when the first batch is due.
    pub fn due_batches(&mut self, now: Instant) -> Vec<Job> {
        let mut jobs = Vec::new();
        for unit in self.units.values() {
            let mut u = unit.lock().unwrap_or_else(|p| p.into_inner());
            if !u.summoned && u.pending {
                u.summon(&*self.host);
            }
            let mut took_titles = false;
            // (ASK-K3b) An unbound unit has no tree: its members review the output at the final
            // pass and no checkpoint batch is due.
            let unbound = u.ctx.repo.is_none() && !u.ctx.bound;
            for i in 0..u.monitors.len() {
                let limits = self.cfg.limits;
                let m = &mut u.monitors[i];
                if unbound {
                    m.pending = false;
                }
                if !m.pending || m.in_flight || m.state == SlotState::Failed {
                    continue;
                }
                if m.batches >= limits.max_batches {
                    m.budget_exhausted = true;
                    m.pending = false;
                    continue;
                }
                if m.last_start
                    .is_some_and(|t| now.duration_since(t) < limits.batch_min_interval)
                {
                    continue;
                }
                m.pending = false;
                m.in_flight = true;
                m.last_start = Some(now);
                jobs.push(Job::Batch(Box::new(u.job(
                    i,
                    None,
                    limits.monitor_turn_budget,
                    limits.diff_cap,
                ))));
                took_titles = true;
            }
            if took_titles {
                u.titles.clear();
            }
        }
        jobs
    }

    /// Fold a finished batch back in. A batch for an attempt already handed to its final pass is
    /// dropped (the final batch reviews the settled tree).
    pub fn apply_batch(&mut self, done: BatchDone) {
        if let Some(unit) = self.units.get(&done.key) {
            unit.lock().unwrap_or_else(|p| p.into_inner()).apply(done);
        }
    }

    pub fn host(&self) -> Arc<dyn MonitorHost> {
        Arc::clone(&self.host)
    }

    pub fn council(&self) -> Arc<dyn Council> {
        Arc::clone(&self.council)
    }

    pub fn publisher_bus(&self) -> TeamBus {
        self.pub_.bus.clone()
    }

    /// Retry the S lanes that hold spooled facts, in order (the lane drains FIFO), until each is
    /// empty or its bound has run out — then its lines stay for `replay_team_outbox`.
    fn retry_spooled(&self) {
        // Folds past their deadline die BEFORE any lane drains, so no drain publishes them late.
        self.pub_.expire_folds();
        let due: Vec<(String, Instant)> = self
            .pub_
            .spooled
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .map(|(r, t)| (r.clone(), *t))
            .collect();
        for (run, since) in due {
            let lane = super::publish::Lane {
                owner: super::publish::LaneOwner::Supervisor,
                run_id: run.clone(),
                attempt: None,
            };
            let report = self.pub_.bus.drain_lane(&lane);
            let over = since.elapsed() >= self.cfg.publish_bound;
            if report.remaining == 0 || over {
                if over && report.remaining > 0 {
                    eprintln!(
                        "wicked-core: team supervisor: {run}'s spooled facts outlived the bound; \
                         they stay for replay_team_outbox"
                    );
                }
                self.pub_
                    .spooled
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&run);
            }
        }
    }

    /// The unknown runs due for an "are you live?" question.
    fn unknown_due(&mut self, now: Instant) -> Vec<String> {
        let mut due = Vec::new();
        for (run, asked) in self.unknown.iter_mut() {
            if asked.is_none_or(|t| now.duration_since(t) >= ARM_RETRY) {
                *asked = Some(now);
                due.push(run.clone());
            }
        }
        due
    }
}

// ── Help (DES-002 §8.8 "Support") ───────────────────────────────────────────────────────────────

/// A member's turn answering one `HELP:` question.
pub struct HelpJob {
    key: UnitKey,
    help_id: String,
    question: String,
    context: String,
    candidates: Vec<String>,
    read_roots: Vec<String>,
    /// (§8.8) The asking unit's worktree: the member reads it as it stands when the question is
    /// asked, through a read-only view, on a host that gives one.
    repo: Option<Repo>,
    budget: Duration,
}

/// Run one member turn for a `help.requested` row (DES-002 §8.8 Support) and publish its
/// terminal outcome as `help.answered{outcome}` (ASK-K3b, DES-ASK-TEAM-CHAT-001 §4.5): `answered`
/// with the member's text and evidence; `no_member` when no admitted member can take it (the PA
/// was told only members answer — a human-directed question is S1 elicitation); `failed` when
/// the member did not open, its turn failed, or it replied without an answer; `timed_out` when
/// the turn ran past its budget. One row per help id, always: a consumer never infers an outcome
/// from a missing row.
pub fn run_help(job: &HelpJob, host: &dyn MonitorHost, pub_: &TeamBus) {
    // (ASK-K3a/K3b, DES-ASK-TEAM-CHAT-001 §4.5) Every terminal outcome of a help turn is a fact
    // on the row S owns — `help.answered{outcome}` — never an inference from a missing row: a
    // consumer cannot tell a timeout from a dead transport from a turn still running otherwise.
    let publish = |seat: &str, answer: Option<String>, evidence: Vec<String>, outcome, error| {
        let answer_id = format!(
            "t-{}",
            crate::bus::deterministic_key(&[&job.key.0, &job.help_id, seat])
        );
        let ev = TeamEvent {
            env: env_of(
                &job.key,
                seat,
                Some(format!("help.requested#{}", job.help_id)),
            ),
            body: TeamBody::HelpAnswered(HelpAnswered {
                help_id: job.help_id.clone(),
                answer_id,
                answer,
                evidence,
                outcome,
                error,
            }),
        };
        let _ = Publisher::new(pub_.clone()).publish(&ev);
    };
    let Some(seat) = job
        .candidates
        .iter()
        .find(|s| host.admitted(s).is_ok())
        .cloned()
    else {
        eprintln!(
            "wicked-core: team: help {} of {}:{}:{} has no admitted member to answer it",
            job.help_id, job.key.0, job.key.1, job.key.2
        );
        publish(
            "engine",
            None,
            Vec::new(),
            tev::HelpOutcome::NoMember,
            Some("no admitted member seat to answer it".to_string()),
        );
        return;
    };
    let pool_key = format!(
        "team:{}:{}:{}:help:{}",
        job.key.0, job.key.1, job.key.2, job.help_id
    );
    let scope = MonitorScope {
        run_id: job.key.0.clone(),
        cwd: crate::acp_runner::ChatScope::scratch_for(&pool_key),
        code_graph_db: None,
        read_roots: job.read_roots.clone(),
    };
    if let Err(e) = host.open(&pool_key, &seat, &scope) {
        eprintln!("wicked-core: team: help member {seat} did not open ({e})");
        publish(
            &seat,
            None,
            Vec::new(),
            tev::HelpOutcome::Failed,
            Some(format!("the member did not open: {e}")),
        );
        return;
    }
    // A one-shot member reads no file (`MonitorHost::one_shot`) unless its host gives it a view of
    // the repository: without one it answers from the question and its context, and says so,
    // rather than being told to read code it cannot reach.
    let view = if host.repo_view() {
        RepoView::now(job.repo.as_ref())
    } else {
        None
    };
    let source = if host.one_shot() && view.is_some() {
        "The repository as it stands is readable (read-only) at the path named at the end of \
         this prompt: answer it from the code, concisely, with evidence"
    } else if host.one_shot() {
        "You have no access to the repository: answer from the question and its context alone, \
         say plainly what you cannot see, and cite only what the context shows"
    } else {
        "Answer it from the code, concisely, with evidence"
    };
    let prompt = format!(
        "[wicked-core · team member · READ-ONLY]\n\
         The agent working this step asks the team for help. {source}. You advise; you do not \
         decide.\n\
         Question: {}\nContext: {}\n\
         Reply with your answer, then one line `EVIDENCE: <path:line>` per citation, then DONE.\n",
        job.question, job.context
    );
    let started = Instant::now();
    let reply = host.turn(&pool_key, &prompt, job.budget, view.as_ref());
    // The turn's own elapsed time decides timed_out vs failed — not the close that follows.
    let elapsed = started.elapsed();
    host.close(&pool_key);
    let reply = match reply {
        Ok(r) => r,
        Err(e) => {
            eprintln!("wicked-core: team: help member {seat} turn failed ({e})");
            let timed_out = elapsed >= job.budget;
            publish(
                &seat,
                None,
                Vec::new(),
                if timed_out {
                    tev::HelpOutcome::TimedOut
                } else {
                    tev::HelpOutcome::Failed
                },
                Some(if timed_out {
                    format!("member turn exceeded {} s", job.budget.as_secs())
                } else {
                    e
                }),
            );
            return;
        }
    };
    let (answer, evidence) = super::parse_help_answer(&reply);
    if answer.is_empty() {
        publish(
            &seat,
            None,
            Vec::new(),
            tev::HelpOutcome::Failed,
            Some("the member replied without an answer".to_string()),
        );
        return;
    }
    publish(
        &seat,
        Some(answer),
        evidence,
        tev::HelpOutcome::Answered,
        None,
    );
}

// ── The final pass (DES-001 §4.7, DES-002 §8.11) ────────────────────────────────────────────────

/// One attempt's final pass, handed off the cursor thread.
pub struct FinalPassJob {
    unit: Arc<Mutex<UnitTeam>>,
    ok: bool,
    /// The attempt's `step.completed.at`: the deadline is measured from it.
    completed_at: i64,
    claimed_id: i64,
    /// The attempt's earlier rows are gone (§4.7): its ledger is `stream_gap`.
    gap: bool,
    budget: Duration,
    limits: TeamLimits,
    max_disputes: usize,
    bus_db: String,
    /// Every attempt of the unit and who ran it (the member of a reviewed step).
    members: BTreeMap<u32, String>,
    pa: String,
    /// (ASK-K3b) The step's output as the runner left it (`step.completed.output_ref`), when
    /// this process ran the attempt; the final pass reviews it if the tree did not change.
    output: Option<String>,
}

impl FinalPassJob {
    pub fn key(&self) -> UnitKey {
        self.unit.lock().unwrap_or_else(|p| p.into_inner()).key()
    }
}

/// Whether the pass still has time, against a wall-clock deadline.
struct Clock {
    /// (core#1822) Members' turns (final batches, the hold round, a rejected step's answer) stop
    /// here; councils run on to `work_until`.
    review_until: i64,
    work_until: i64,
    publish_until: i64,
}

impl Clock {
    fn review_left(&self) -> Duration {
        Duration::from_millis((self.review_until - now_ms()).max(0) as u64)
    }
    /// (core#1822, codex r2) No member turn may start: none would have a budget left once its
    /// cancel drain is kept.
    fn review_expired(&self) -> bool {
        self.turn_budget().is_zero()
    }
    /// (core#1822, codex r1) A member turn's budget: what is left of the review window less the
    /// time a timed-out turn's seat is given to stop, so the whole call ends inside the window.
    fn turn_budget(&self) -> Duration {
        // The host's own drain (codex r3): a smaller allowance would let a cut turn run on.
        self.review_left()
            .saturating_sub(super::MEMBER_CANCEL_DRAIN)
    }
    fn left(&self) -> Duration {
        Duration::from_millis((self.work_until - now_ms()).max(0) as u64)
    }
    fn expired(&self) -> bool {
        now_ms() >= self.work_until
    }
    fn can_publish(&self) -> bool {
        now_ms() < self.publish_until
    }
}

/// (core#959, codex r1) What a final-pass vault record may spend: the pass's time left, less a
/// margin to publish the hold after it — the hold is never late for the gate because of the vault.
fn vault_budget(clock: &Clock) -> Duration {
    // (core#1822, codex r1) Vault records are written before the councils: they spend the review
    // window, never the councils' share.
    clock.review_left().saturating_sub(Duration::from_secs(2))
}

/// The attempt's rows, from its `step.claimed` on.
fn attempt_rows(
    bus_db: &str,
    key: &UnitKey,
    claimed_id: i64,
) -> anyhow::Result<(Vec<TeamRow>, usize)> {
    let db = BusDb::shared(bus_db)?;
    let mut floor = claimed_id.saturating_sub(1);
    let mut rows = Vec::new();
    let mut malformed = 0usize;
    loop {
        let batch = db.poll(TEAM_FILTER, floor, READ_BATCH)?;
        let n = batch.len();
        for ev in batch {
            floor = floor.max(ev.event_id);
            if ev.payload.get("run_id").and_then(Value::as_str) != Some(key.0.as_str()) {
                continue;
            }
            let (Some(o), Some(a)) = (
                ev.payload.get("ord").and_then(Value::as_u64),
                ev.payload.get("attempt").and_then(Value::as_u64),
            ) else {
                continue;
            };
            if o as u32 != key.1 || a as u32 != key.2 {
                continue;
            }
            match TeamEvent::from_payload(&ev.event_type, &ev.payload) {
                Ok(event) => rows.push(TeamRow {
                    event_id: ev.event_id,
                    event,
                }),
                Err(_) => malformed += 1,
            }
        }
        if n < READ_BATCH {
            return Ok((rows, malformed));
        }
    }
}

fn close_all(u: &mut UnitTeam, host: &dyn MonitorHost) {
    let key = u.key();
    let monitors = u.ledger_monitors();
    for (i, m) in u.monitors.clone().iter().enumerate() {
        // Every admitted member is closed, whatever its slot says: a turn may still run on the
        // host after the slot went back to `Pending` (an overlapping batch whose sibling failed;
        // codex review round 6). A close of a key with nothing open is a no-op.
        host.close(&m.pool_key);
        if m.state == SlotState::Pending && m.open_seq == 0 {
            continue;
        }
        if m.open_seq > 0 {
            let lm = &monitors[i];
            let ev = TeamEvent {
                env: env_of(&key, &m.seat, None),
                body: TeamBody::MemberLeft(MemberLeft {
                    member_id: m.id.clone(),
                    open_seq: m.open_seq,
                    seat: m.seat.clone(),
                    status: lm.status,
                    batches: lm.batches,
                    error: lm.error.clone(),
                }),
            };
            u.publish(&ev);
        }
    }
}

/// The worker's state on one unaccepted finding, as the hold round and the council read it.
fn worker_position(
    f: &super::LedgerFinding,
    deliveries: &BTreeMap<u32, String>,
    seq: u32,
) -> String {
    match f.status {
        FindingStatus::Declined => f
            .worker_reason
            .clone()
            .filter(|r| !r.trim().is_empty())
            .unwrap_or_else(|| "declined with no reason".into()),
        _ if f.delivery == super::LedgerDelivery::Injected => "no answer".into(),
        _ => format!(
            "not delivered — {}",
            deliveries
                .get(&seq)
                .cloned()
                .unwrap_or_else(|| "no delivery on record".into())
        ),
    }
}

/// Run one attempt's final pass and publish its `ledger.folded` (or tombstone it past its
/// deadline). Every S fact it publishes goes through the one wrapper.
pub fn run_final_pass(job: FinalPassJob, host: &dyn MonitorHost, council: &dyn Council) {
    let margin = margin_of(job.budget);
    let work = job.budget.saturating_sub(margin);
    let review = work.saturating_sub(council_reserve_of(work));
    let clock = Clock {
        review_until: job.completed_at + review.as_millis() as i64,
        work_until: job.completed_at + work.as_millis() as i64,
        publish_until: job.completed_at + job.budget.as_millis() as i64,
    };
    let key = job.key();
    let mut timed_out = false;
    let mut final_lines: BTreeMap<u32, u32> = BTreeMap::new();
    let s_lane = super::publish::Lane {
        owner: super::publish::LaneOwner::Supervisor,
        run_id: key.0.clone(),
        attempt: None,
    };
    let bus = job
        .unit
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .pub_
        .bus
        .clone();
    // What this supervisor spooled for the run lands first (FIFO), so every read below sees it.
    let drain = || {
        bus.drain_lane(&s_lane);
    };
    drain();

    // (T4, §8.7) The re-score at `step.completed`, always, over the settled tree: sent before the
    // fold is published, so it reaches the engine before the unit's result does.
    if job.ok {
        rescore(&job.unit, true);
    }

    // 1–3 (S2): the final batch per member over the settled target, and re-confirmation.
    // (ASK-K3b, §4.6) ONE rule picks the target: the settled diff when the tree changed, else the
    // step's output (when this process ran the attempt and left it). Not an ask rule: any
    // read-only team unit with a member is reviewed on its output the same way.
    if job.ok {
        let prepared = {
            let mut u = job.unit.lock().unwrap_or_else(|p| p.into_inner());
            let snapshot = match u.ctx.repo.clone() {
                None => Ok(None),
                Some(repo) => repo.snapshot().map(|t| Some((repo, t))),
            };
            match snapshot {
                Err(e) => {
                    for m in &mut u.monitors {
                        m.error = Some(format!("final snapshot failed: {e}"));
                    }
                    None
                }
                Ok(snap) => {
                    u.summon(host);
                    let t_final = snap.as_ref().map(|(_, t)| t.clone());
                    let tree_changed = match (&t_final, &u.ctx.baseline_tree) {
                        (Some(t), Some(b)) => t != b,
                        _ => false,
                    };
                    // The answer as the member sees it (and every output finding is
                    // re-confirmed against), capped once here; the batch gets the RAW text so it
                    // can disclose the truncation (codex review of #739).
                    let answer = job
                        .output
                        .as_deref()
                        .map(|o| shown_output(o, job.limits.diff_cap));
                    let shown = if tree_changed {
                        None
                    } else {
                        job.output.clone()
                    };
                    if t_final.is_none() && shown.is_none() {
                        None
                    } else {
                        let mut jobs = Vec::new();
                        for i in 0..u.monitors.len() {
                            let m = &mut u.monitors[i];
                            if m.state == SlotState::Failed {
                                continue;
                            }
                            if m.batches >= job.limits.max_batches {
                                m.budget_exhausted = true;
                                continue;
                            }
                            m.in_flight = true;
                            let mut b = u.job(
                                i,
                                t_final.clone(),
                                job.limits.monitor_turn_budget,
                                job.limits.diff_cap,
                            );
                            b.output = shown.clone();
                            jobs.push(b);
                        }
                        Some((snap.map(|(r, _)| r), t_final, answer, jobs))
                    }
                }
            }
        };
        if let Some((repo, t_final, answer, jobs)) = prepared {
            for mut b in jobs {
                if clock.review_expired() {
                    timed_out = true;
                    let mut u = job.unit.lock().unwrap_or_else(|p| p.into_inner());
                    u.monitors[b.slot].in_flight = false;
                    u.monitors[b.slot].timed_out = true;
                    continue;
                }
                b.budget = b.budget.min(clock.turn_budget());
                b.until = Some(Instant::now() + clock.turn_budget());
                let done = run_job(&b, host);
                // (core#1822, codex r1) A final batch the deadline cut is a timed-out pass, even
                // with nothing after it to notice.
                if matches!(
                    done.outcome,
                    BatchOutcome::TurnFailed {
                        timed_out: true,
                        ..
                    }
                ) {
                    timed_out = true;
                }
                job.unit
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .apply(done);
            }
            let mut u = job.unit.lock().unwrap_or_else(|p| p.into_inner());
            let mut superseded = Vec::new();
            for (i, f) in u.book.findings.iter().enumerate() {
                // Re-confirm each finding against what it cites: the settled tree, or the
                // answer text the member was shown — a carried output finding of a dead attempt
                // is re-confirmed against THIS attempt's answer even when its tree changed.
                let text = match f.finding.target {
                    tev::FindingTarget::Output => answer.clone(),
                    tev::FindingTarget::Tree => match (&repo, &t_final) {
                        (Some(r), Some(t)) => r.file(t, &f.finding.path),
                        // No settled tree to read (a bound unit whose baseline was not taken):
                        // a carried tree finding is neither confirmed nor superseded — it stands,
                        // unresolved, for the gate (codex review of #739 round 3).
                        _ => continue,
                    },
                };
                let seq = u.book.raises[i];
                // (core#959) A finding already held for the operator stays as it is.
                if u.held.contains(&seq) {
                    continue;
                }
                match locate(text.as_deref(), f.finding.line, &f.finding.evidence) {
                    Some(n) => {
                        final_lines.insert(seq, n);
                    }
                    None => superseded.push((seq, f.finding.clone())),
                }
            }
            for (seq, f) in superseded {
                let settled_on = match (f.target, &t_final) {
                    (tev::FindingTarget::Output, _) => "settled output".to_string(),
                    (tev::FindingTarget::Tree, Some(t)) => format!("settled tree {t}"),
                    (tev::FindingTarget::Tree, None) => "settled tree".to_string(),
                };
                // (core#959, operator decision 2026-10-17) A boundary finding is never
                // superseded: its cited text disappearing is recorded as evidence, and it is held
                // for the operator.
                if super::is_boundary_finding(&f) {
                    let gone = format!("its evidence text is gone from the {settled_on}");
                    u.settle_held(
                        seq,
                        &f,
                        &OperatorHold {
                            evidence_gone: Some(gone),
                            ..Default::default()
                        },
                        BOUNDARY_GONE_HELD.to_string(),
                        None,
                        vault_budget(&clock),
                    );
                    continue;
                }
                let ev = TeamEvent {
                    env: env_of(&key, &f.seat, Some(format!("finding.raised#{seq}"))),
                    body: TeamBody::FindingSettled(FindingSettled {
                        raise_seq: seq,
                        finding_id: f.finding_id.clone(),
                        status: SettledStatus::Superseded,
                        reason: format!("its evidence text is gone from the {settled_on}"),
                        final_line: None,
                        withdrawal_requested: None,
                        evidence_gone: None,
                        vault_entry: None,
                        vault_error: None,
                    }),
                };
                u.publish(&ev);
            }
        }
    }

    // 5 (S3): the hold round over the stream's view of the worker's answers.
    let read = || {
        drain();
        attempt_rows(&job.bus_db, &key, job.claimed_id)
    };
    if job.ok {
        match read() {
            Ok((rows, _)) => {
                let ledger = tev::fold(&rows);
                let deliveries = delivery_outcomes(&rows);
                let mut u = job.unit.lock().unwrap_or_else(|p| p.into_inner());
                hold_round(
                    &mut u,
                    &ledger,
                    &deliveries,
                    host,
                    &clock,
                    &final_lines,
                    &mut timed_out,
                );
            }
            Err(e) => eprintln!(
                "wicked-core: team: {}:{}:{} hold round could not read the stream ({e:#})",
                key.0, key.1, key.2
            ),
        }
    }

    // 6 (S6): one council per unresolved HIGH, and per held member-step rejection.
    let mut disputes = 0usize;
    let mut step_answers: BTreeMap<String, (bool, String)> = BTreeMap::new();
    if job.ok {
        let rows = read()
            .map_err(|e| {
                eprintln!(
                    "wicked-core: team: {}:{}:{} councils could not read the stream ({e:#})",
                    key.0, key.1, key.2
                )
            })
            .ok();
        if let Some((rows, _)) = rows {
            let ledger = tev::fold(&rows);
            let deliveries = delivery_outcomes(&rows);
            let mut u = job.unit.lock().unwrap_or_else(|p| p.into_inner());
            // (core#1822, codex r1) Each member answers the PA's rejection of its step in the
            // review window, before any council runs: a council that runs long never costs a
            // member its answer.
            let mut rejected: Vec<RejectedStep<'_>> = Vec::new();
            for r in &ledger.step_reviews {
                if r.verdict != StepVerdict::Rejected {
                    continue;
                }
                let Some(member) = job.members.get(&r.reviewed_attempt).cloned() else {
                    continue;
                };
                if member == job.pa {
                    continue;
                }
                let answer = member_answer(&u, host, &member, r, &clock, &mut timed_out);
                rejected.push((r, member, answer));
            }
            for f in tev::unresolved_highs(&ledger) {
                // (core#959) A finding awaiting the operator gets no council: none may clear it.
                if f.dispute.is_some() || tev::awaits_operator(f) {
                    continue;
                }
                let Some(seq) = u.book.raise_of(&f.finding.finding_id) else {
                    continue;
                };
                disputes += 1;
                let transcript: Vec<i64> = rows
                    .iter()
                    .filter(|r| names_finding(&r.event.body, seq, &f.finding.finding_id))
                    .map(|r| r.event_id)
                    .collect();
                let worker = worker_position(f, &deliveries, seq);
                let declined = f.status == FindingStatus::Declined;
                let question = if declined {
                    "The worker declined this HIGH finding and the monitor holds it. Should the run \
                     continue autonomously with the worker's refusal standing? YES = continue. NO \
                     = a human must decide."
                } else {
                    "The worker did not accept this HIGH finding (gave no answer / never received \
                     it) and the monitor holds it. Should the run continue autonomously with the \
                     work as submitted? YES = continue. NO = a human must decide."
                };
                let mut parties = vec![u.ctx.creator.clone(), f.finding.seat.clone()];
                parties.extend(f.corroborated_by.iter().cloned());
                let monitor_reason = f
                    .monitor_reply
                    .as_ref()
                    .map(|r| r.reason.clone())
                    .unwrap_or_else(|| "no reply (counted as hold)".into());
                let positions = vec![
                    CouncilPosition {
                        by: format!("worker {}", seat_words(host, &u.ctx.creator)),
                        position: if declined {
                            "YES — the refusal stands".into()
                        } else {
                            "YES — the work as submitted stands".into()
                        },
                        reason: worker,
                    },
                    CouncilPosition {
                        by: format!("monitor {}", seat_words(host, &f.finding.seat)),
                        position: "NO — the finding stands".into(),
                        reason: monitor_reason,
                    },
                ];
                let evidence = council_evidence(&u.ctx, f, final_lines.get(&seq).copied());
                let subject = tev::subject_finding(seq);
                convene_one(
                    &mut u,
                    council,
                    &clock,
                    Convening {
                        subject,
                        finding_id: Some(f.finding.finding_id.clone()),
                        trigger: CouncilTrigger::UnresolvedHigh,
                        question: question.into(),
                        positions,
                        evidence,
                        parties,
                        transcript,
                        re: format!("finding.settled#{seq}"),
                        over_cap: disputes > job.max_disputes,
                    },
                    &mut timed_out,
                );
            }
            // Member steps the PA rejected in this attempt: the member may HOLD (§8.8).
            for (r, member, answer) in rejected {
                let Some((held, why)) = answer else {
                    continue;
                };
                step_answers.insert(r.step_id.clone(), (held, why.clone()));
                if !held {
                    continue;
                }
                disputes += 1;
                let subject = tev::subject_step(&r.step_id, r.reviewed_attempt);
                let transcript: Vec<i64> = rows
                    .iter()
                    .filter(|x| matches!(&x.event.body, TeamBody::StepReviewed(b) if b.step_id == r.step_id))
                    .map(|x| x.event_id)
                    .collect();
                convene_one(
                    &mut u,
                    council,
                    &clock,
                    Convening {
                        subject,
                        finding_id: None,
                        trigger: CouncilTrigger::MemberStep,
                        question: "The PA rejected this step; the member holds its output. Should \
                                   the member's output count as submitted?"
                            .into(),
                        positions: vec![
                            CouncilPosition {
                                by: format!("member {}", seat_words(host, &member)),
                                position: "YES — the output counts".into(),
                                reason: why,
                            },
                            CouncilPosition {
                                by: format!("pa {}", seat_words(host, &job.pa)),
                                position: "NO — the rejection stands".into(),
                                reason: r.reason.clone(),
                            },
                        ],
                        evidence: cap_utf8(
                            &format!(
                                "Step {} (attempt {}) by {}; the PA's rejection: {}",
                                r.step_id,
                                r.reviewed_attempt,
                                seat_words(host, &member),
                                r.reason
                            ),
                            16 * 1024,
                        ),
                        parties: vec![member.clone(), job.pa.clone()],
                        transcript,
                        re: format!("step.reviewed#{}", r.step_id),
                        over_cap: disputes > job.max_disputes,
                    },
                    &mut timed_out,
                );
            }
        }
    }

    // 7: close the members, fold the attempt's rows, overlay S's own record, publish.
    let (ledger, transcript) = {
        let mut u = job.unit.lock().unwrap_or_else(|p| p.into_inner());
        close_all(&mut u, host);
        match read() {
            Ok((rows, malformed)) => {
                let mut l = tev::fold(&rows);
                overlay(&mut l, &u, &final_lines, &step_answers);
                // A fact of this attempt that never reached the outbox (`lost`), or one still
                // waiting in it, is not in the rows: the record is incomplete.
                bus.drain_lane(&s_lane);
                let spooled = bus.lane_has_pending(&s_lane);
                if malformed > 0
                    || job.gap
                    || u.lost
                    || spooled
                    || l.final_pass == FinalPass::StreamGap
                {
                    // An incomplete record pauses, never auto-approves (§4.7).
                    l.final_pass = FinalPass::StreamGap;
                    l.refresh_pause();
                } else if timed_out {
                    l = tev::synthesize_timeout(l, &tev::convened_councils(&rows));
                }
                (
                    l,
                    super::runner::transcript_of(&rows, super::runner::TRANSCRIPT_CAP),
                )
            }
            Err(e) => {
                eprintln!(
                    "wicked-core: team: {}:{}:{} could not read its stream to fold ({e:#}); the \
                     ledger is stream_gap",
                    key.0, key.1, key.2
                );
                (
                    TeamLedger::new(
                        FinalPass::StreamGap,
                        u.folded_monitors(),
                        Vec::new(),
                        u.book.rejected,
                    ),
                    super::runner::transcript_of(&[], super::runner::TRANSCRIPT_CAP),
                )
            }
        }
    };
    let ev = TeamEvent {
        env: env_of(&key, "engine", None),
        body: TeamBody::LedgerFolded(LedgerFolded {
            final_pass: ledger.final_pass,
            ledger,
            transport: Transport::Bus,
            transcript,
        }),
    };
    let fold_key = ev.key().ok();
    if !clock.can_publish() {
        supersede_fold(
            &job.unit,
            fold_key.as_deref(),
            "ledger.folded past its deadline",
        );
        return;
    }
    match bus.publish(&ev) {
        Ok(PublishOutcome::Published(_)) | Ok(PublishOutcome::Superseded) => {}
        // Spooled behind the lane (or unwritable): the cursor loop retries the lane within its
        // bound and tombstones the fold at its deadline if it is still waiting then.
        Ok(PublishOutcome::Spooled(_)) | Err(_) => {
            let u = job.unit.lock().unwrap_or_else(|p| p.into_inner());
            u.pub_
                .spooled
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .entry(key.0.clone())
                .or_insert_with(Instant::now);
            if let Some(k) = fold_key {
                u.pub_
                    .folds
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push((k, clock.publish_until));
            }
        }
    }
}

/// Tombstone a fold that missed its deadline (§4.1, §8.11): a late replay never publishes a
/// ledger the gate did not use.
fn supersede_fold(unit: &Arc<Mutex<UnitTeam>>, key: Option<&str>, why: &str) {
    let Some(key) = key else {
        return;
    };
    let bus = unit
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .pub_
        .bus
        .clone();
    if let Err(e) = bus.supersede_fact(key, why) {
        eprintln!("wicked-core: team: the late fold's tombstone was not written ({e})");
    }
}

/// Whether `body` is one of the rows about finding `seq` (`finding_id`) — the council's transcript.
fn names_finding(body: &TeamBody, seq: u32, id: &str) -> bool {
    match body {
        TeamBody::FindingRaised(b) => b.raise_seq == seq,
        TeamBody::AdviceDelivered(b) => b.raise_seq == seq && b.finding_id == id,
        TeamBody::AdviceAnswered(b) => b.raise_seq == seq && b.finding_id == id,
        TeamBody::FindingSettled(b) => b.raise_seq == seq && b.finding_id == id,
        _ => false,
    }
}

/// The latest delivery outcome per `raise_seq` (its channel and outcome, for "not delivered — …").
fn delivery_outcomes(rows: &[TeamRow]) -> BTreeMap<u32, String> {
    let mut out = BTreeMap::new();
    for r in rows {
        if let TeamBody::AdviceDelivered(b) = &r.event.body {
            if b.outcome != tev::DeliveryOutcome::Injected {
                out.insert(
                    b.raise_seq,
                    format!("{} ({})", b.outcome.as_str(), b.channel.as_str()),
                );
            }
        }
    }
    out
}

/// (core#959) The held reason of a boundary finding whose cited text is gone.
pub(crate) const BOUNDARY_GONE_HELD: &str =
    "held for the operator: a boundary finding is never superseded; its cited text is gone, \
     which is recorded beside it, and only the operator clears it (core#959)";

/// (core#959) The held reason of a boundary finding its monitor asked to withdraw.
pub(crate) const BOUNDARY_WITHDRAWAL_HELD: &str =
    "held for the operator: a monitor may not withdraw a boundary finding; its withdrawal request \
     is recorded beside it and only the operator clears it (core#959)";

/// DES-001 §4.7 step 5: one turn per member with ≥1 finding settling now, listing each with the
/// worker's state; `finding.settled{held|withdrawn}` exactly once per finding. Silence (no line,
/// a failed turn, no time left) is HOLD. Deferred findings wait for the hand-off review.
fn hold_round(
    u: &mut UnitTeam,
    ledger: &TeamLedger,
    deliveries: &BTreeMap<u32, String>,
    host: &dyn MonitorHost,
    clock: &Clock,
    final_lines: &BTreeMap<u32, u32>,
    timed_out: &mut bool,
) {
    let key = u.key();
    // The findings this attempt must settle now, by the member that authored them.
    let mut by_member: BTreeMap<String, Vec<(u32, super::LedgerFinding)>> = BTreeMap::new();
    for f in &ledger.findings {
        if !tev::settles_now(f) || f.monitor_reply.is_some() {
            continue;
        }
        let Some(seq) = u.book.raise_of(&f.finding.finding_id) else {
            continue;
        };
        // (core#959) Already held for the operator (a carried hold): no monitor answers it.
        if u.held.contains(&seq) {
            continue;
        }
        by_member
            .entry(f.finding.monitor_id.clone())
            .or_default()
            .push((seq, f.clone()));
    }
    for (member_id, items) in by_member {
        let slot = u.monitors.iter().position(|m| m.id == member_id);
        let replies = match slot {
            Some(i) if u.monitors[i].state != SlotState::Failed && !clock.review_expired() => {
                let m = u.monitors[i].clone();
                let mut prompt = String::from(
                    "[wicked-core · team member · hold round]\nThe worker's turn has ended. For \
                     each finding below the worker did not accept, answer `HOLD <findingId> — \
                     <reason>` to stand by it or `WITHDRAW <findingId> — <reason>` to drop it, \
                     then DONE.\n",
                );
                // A one-shot member has no memory of the batch that raised these: it is given
                // the step and each finding's evidence line again (codex review).
                if u.one_shot {
                    prompt.push_str(&format!(
                        "You run in a sealed session: your earlier turns are not available, so \
                         each finding below carries the line it cites.\nStep criterion: {}\n",
                        u.ctx.criterion
                    ));
                }
                for (seq, f) in &items {
                    prompt.push_str(&format!(
                        "- {} [{}] {}:{} — {} · worker: {}\n",
                        f.finding.finding_id,
                        f.finding.severity.as_str().to_ascii_uppercase(),
                        f.finding.path,
                        final_lines.get(seq).copied().unwrap_or(f.finding.line),
                        cap_utf8(&f.finding.claim, 512),
                        worker_position(f, deliveries, *seq)
                    ));
                    if u.one_shot {
                        prompt.push_str(&format!(
                            "  evidence: `{}`\n",
                            cap_utf8(&f.finding.evidence, super::EVIDENCE_CAP)
                        ));
                    }
                }
                let opened = if m.state == SlotState::Pending {
                    host.open(&m.pool_key, &m.seat, &u.scope(&m.id)).is_ok()
                } else {
                    true
                };
                if opened {
                    // (§8.8) The settled tree the findings are re-confirmed against.
                    let view = if u.repo_view {
                        RepoView::now(u.ctx.repo.as_ref())
                    } else {
                        None
                    };
                    // (core#1822, codex r3) The budget is read after the setup, as the turn
                    // starts: none left is no turn (silence, HOLD) and a timed-out pass.
                    let budget = clock.turn_budget().min(super::MONITOR_TURN_BUDGET);
                    let started = Instant::now();
                    let turn = if budget.is_zero() {
                        Err(String::new())
                    } else {
                        host.turn(&m.pool_key, &prompt, budget, view.as_ref())
                    };
                    match turn {
                        Ok(r) => super::parse_hold_lines(&r),
                        // (core#1822, codex r2) A hold turn the deadline cut: silence is HOLD,
                        // and the pass and the member are timed out.
                        Err(_) => {
                            if started.elapsed() >= budget {
                                *timed_out = true;
                                u.monitors[i].timed_out = true;
                            }
                            BTreeMap::new()
                        }
                    }
                } else {
                    BTreeMap::new()
                }
            }
            _ => {
                if clock.review_expired() {
                    *timed_out = true;
                    // (codex r3) The member skipped for want of time is timed out too.
                    if let Some(i) = slot {
                        u.monitors[i].timed_out = true;
                    }
                }
                BTreeMap::new()
            }
        };
        for (seq, f) in items {
            let reply = replies.get(&f.finding.finding_id).cloned();
            let (status, reason) = match reply {
                // (core#959, operator decision 2026-10-17) A monitor may not withdraw a boundary
                // finding: its request is recorded beside the finding — and in the vault — and the
                // finding stays held for the operator (`tev::awaits_operator`).
                Some(r)
                    if r.kind == ReplyKind::Withdraw && super::is_boundary_finding(&f.finding) =>
                {
                    u.settle_held(
                        seq,
                        &f.finding,
                        &OperatorHold {
                            withdrawal_requested: Some(r.reason),
                            ..Default::default()
                        },
                        BOUNDARY_WITHDRAWAL_HELD.to_string(),
                        final_lines.get(&seq).copied(),
                        vault_budget(clock),
                    );
                    continue;
                }
                Some(r) if r.kind == ReplyKind::Withdraw => (SettledStatus::Withdrawn, r.reason),
                Some(r) => (SettledStatus::Held, r.reason),
                None => (
                    SettledStatus::Held,
                    "no reply (counted as hold)".to_string(),
                ),
            };
            let ev = TeamEvent {
                env: env_of(&key, &f.finding.seat, Some(format!("finding.raised#{seq}"))),
                body: TeamBody::FindingSettled(FindingSettled {
                    raise_seq: seq,
                    finding_id: f.finding.finding_id.clone(),
                    status,
                    reason,
                    final_line: final_lines.get(&seq).copied(),
                    withdrawal_requested: None,
                    evidence_gone: None,
                    vault_entry: None,
                    vault_error: None,
                }),
            };
            u.publish(&ev);
        }
    }
}

/// The council's evidence for one finding (DES-001 §6.3): the finding, `path:finalLine`, the
/// settled hunk around it, the criterion and the tree — capped at 16 KB.
fn council_evidence(ctx: &AttachCtx, f: &super::LedgerFinding, final_line: Option<u32>) -> String {
    let mut s = format!(
        "Finding {} [{}] {}:{} — {}\nEvidence: `{}`\nSuggestion: {}\nCriterion: {}\nTree: {}\n",
        f.finding.finding_id,
        f.finding.severity.as_str(),
        f.finding.path,
        final_line.unwrap_or(f.finding.line),
        f.finding.claim,
        f.finding.evidence,
        f.finding.suggestion.as_deref().unwrap_or("none"),
        ctx.criterion,
        f.finding.tree
    );
    if let (Some(repo), Some(base)) = (ctx.repo.as_ref(), ctx.baseline_tree.as_deref()) {
        s.push_str("```diff\n");
        s.push_str(&repo.diff(base, &f.finding.tree, 12 * 1024));
        s.push_str("\n```\n");
    }
    cap_utf8(&s, 16 * 1024)
}

struct Convening {
    subject: String,
    finding_id: Option<String>,
    trigger: CouncilTrigger,
    question: String,
    positions: Vec<CouncilPosition>,
    evidence: String,
    parties: Vec<String>,
    transcript: Vec<i64>,
    re: String,
    over_cap: bool,
}

/// `council.called`, the council (unless over the cap or out of time), then `council.ruled` —
/// every failure to rule is a `no_verdict` with its reason, which pauses.
fn convene_one(
    u: &mut UnitTeam,
    council: &dyn Council,
    clock: &Clock,
    c: Convening,
    timed_out: &mut bool,
) {
    let key = u.key();
    let mut excluded: Vec<String> = Vec::new();
    for p in &c.parties {
        if !p.is_empty() && !excluded.contains(p) {
            excluded.push(p.clone());
        }
    }
    let called = TeamEvent {
        env: env_of(&key, "engine", Some(c.re.clone())),
        body: TeamBody::CouncilCalled(CouncilCalled {
            subject: c.subject.clone(),
            finding_id: c.finding_id.clone(),
            trigger: c.trigger,
            question: c.question.clone(),
            positions: c.positions.clone(),
            evidence: c.evidence.clone(),
            excluded_seats: excluded.clone(),
            transcript: c.transcript.clone(),
        }),
    };
    u.publish(&called);
    let no = |reason: tev_reason::R, detail: Option<&str>| CouncilRuled {
        detail: detail.map(str::to_string),
        subject: c.subject.clone(),
        verdict: Verdict::NoVerdict,
        reason: Some(reason.0),
        task_id: None,
        consensus: false,
        agreement_pct: 0,
        dissent: Vec::new(),
        returned: 0,
        seated: 0,
        seats: Vec::new(),
        seed: None,
        eligible: Vec::new(),
        ballots_in: None,
    };
    let (by, ruled) = if c.over_cap {
        ("engine".to_string(), no(tev_reason::CAP, None))
    } else if clock.expired() {
        // (core#1822) The budget was spent before this council's turn: it never convened.
        *timed_out = true;
        (
            "engine".to_string(),
            no(tev_reason::NOT_CONVENED, Some(not_convened::BUDGET_SPENT)),
        )
    } else {
        let req = DecisionRequest {
            session_id: key.0.clone(),
            ord: key.1,
            question: c.question.clone(),
            options: c
                .positions
                .iter()
                .map(|p| format!("{}: {}", p.position, p.reason))
                .collect(),
            evidence: c.evidence.clone(),
        };
        // (core#1822) `council.convened` goes on the stream when the ballots start, before any
        // ballot returns: a council still voting when the unit ends reads `timeout`, and one that
        // never started reads `not_convened`.
        // (core#1997, codex r1) The seats whose ballots started: a council that then times out
        // or fails still names who sat, so its voters are on the receipt.
        let mut started: Vec<String> = Vec::new();
        let mut on_convened = |seats: &[String]| {
            started = seats.to_vec();
            u.publish(&TeamEvent {
                env: env_of(
                    &key,
                    "engine",
                    Some(format!("council.called#{}", c.subject)),
                ),
                body: TeamBody::CouncilConvened(CouncilConvened {
                    subject: c.subject.clone(),
                    finding_id: c.finding_id.clone(),
                    seats: seats.to_vec(),
                }),
            });
        };
        match council.convene(req, &excluded, clock.left(), &mut on_convened) {
            CouncilOutcome::Ruled(v) => {
                let verdict = match v.winner {
                    Some(0) => Verdict::Yes,
                    Some(1) => Verdict::No,
                    _ => Verdict::NoVerdict,
                };
                (
                    format!("council:{}", v.task_id),
                    CouncilRuled {
                        subject: c.subject.clone(),
                        verdict,
                        reason: (verdict == Verdict::NoVerdict).then_some(tev_reason::NO_QUORUM.0),
                        task_id: Some(v.task_id.clone()),
                        consensus: v.consensus,
                        agreement_pct: v.agreement_pct,
                        dissent: v.dissent.clone(),
                        returned: v.returned,
                        seated: v.seated,
                        seats: v.seats.clone(),
                        seed: Some(v.seed),
                        eligible: v.eligible.clone(),
                        ballots_in: v.ballots_in.clone(),
                        detail: None,
                    },
                )
            }
            CouncilOutcome::NoSeats(_) => ("engine".into(), no(tev_reason::SEATS_BENCHED, None)),
            CouncilOutcome::Failed(_) => (
                "engine".into(),
                CouncilRuled {
                    seats: std::mem::take(&mut started),
                    ..no(tev_reason::ERROR, None)
                },
            ),
            CouncilOutcome::TimedOut => {
                *timed_out = true;
                (
                    "engine".into(),
                    CouncilRuled {
                        seats: std::mem::take(&mut started),
                        ..no(tev_reason::TIMEOUT, None)
                    },
                )
            }
            // The budget ran out with no ballot started: `finalPass` reads `timed_out` as before;
            // only the council's reason says what happened.
            CouncilOutcome::NotConvened(why) => {
                *timed_out = true;
                ("engine".into(), no(tev_reason::NOT_CONVENED, Some(&why)))
            }
        }
    };
    let ev = TeamEvent {
        env: env_of(&key, &by, Some(format!("council.called#{}", c.subject))),
        body: TeamBody::CouncilRuled(ruled),
    };
    u.publish(&ev);
}

/// (core#1822) A step the PA rejected, its member, and the member's answer (gathered before any
/// council runs).
type RejectedStep<'a> = (&'a super::StepReviewRecord, String, Option<(bool, String)>);

/// The no-verdict reasons, spelled once.
mod tev_reason {
    use super::super::NoVerdictReason;
    pub struct R(pub NoVerdictReason);
    pub const CAP: R = R(NoVerdictReason::Cap);
    pub const TIMEOUT: R = R(NoVerdictReason::Timeout);
    pub const NO_QUORUM: R = R(NoVerdictReason::NoQuorum);
    pub const SEATS_BENCHED: R = R(NoVerdictReason::SeatsBenched);
    pub const ERROR: R = R(NoVerdictReason::Error);
    pub const NOT_CONVENED: R = R(NoVerdictReason::NotConvened);
}

/// The member's answer to the PA's rejection of its step: a turn on a fresh read-only session on
/// the member's seat. `None` when it cannot be asked or gives neither line (no answer on record).
fn member_answer(
    u: &UnitTeam,
    host: &dyn MonitorHost,
    member: &str,
    r: &super::StepReviewRecord,
    clock: &Clock,
    timed_out: &mut bool,
) -> Option<(bool, String)> {
    if host.admitted(member).is_err() {
        return None;
    }
    // (core#1822, codex r3) A member not asked for want of time times the pass out.
    if clock.review_expired() {
        *timed_out = true;
        return None;
    }
    let key = u.key();
    let pool_key = format!("team:{}:{}:{}:step:{}", key.0, key.1, key.2, r.step_id);
    host.open(&pool_key, member, &u.scope("step")).ok()?;
    // A one-shot member keeps nothing from the turn that did the step and reads no file: it is
    // given the step's criterion and told plainly what it cannot see (codex review round 4).
    let view = if host.repo_view() {
        RepoView::now(u.ctx.repo.as_ref())
    } else {
        None
    };
    let context = match (host.one_shot(), &view) {
        (true, Some(_)) => format!(
            "Step criterion: {}\nYou run in a sealed session: your earlier output is not \
             available to you. The repository as it stands is readable (read-only) at the path \
             named at the end of this prompt; judge the PA's reason against it.\n",
            u.ctx.criterion
        ),
        (true, None) => format!(
            "Step criterion: {}\nYou run in a sealed session: your earlier output and the \
             repository are not available to you, so judge the PA's reason on its own terms.\n",
            u.ctx.criterion
        ),
        (false, _) => String::new(),
    };
    let prompt = format!(
        "[wicked-core · team member · your step was rejected]\nThe PA rejected your output for \
         step `{id}` (attempt {att}): {reason}\n{context}If you stand by your output, reply \
         exactly `HOLD {id} — <why it should count>`; a one-off council will decide. Otherwise \
         reply `ACCEPT {id}` and rework it. Then DONE.\n",
        id = r.step_id,
        att = r.reviewed_attempt,
        reason = r.reason
    );
    // (core#1822, codex r3) The budget is read after the setup, as the turn starts.
    let budget = clock.turn_budget().min(Duration::from_secs(240));
    let started = Instant::now();
    let reply = if budget.is_zero() {
        Err(String::new())
    } else {
        host.turn(&pool_key, &prompt, budget, view.as_ref())
    };
    if reply.is_err() && started.elapsed() >= budget {
        *timed_out = true;
    }
    host.close(&pool_key);
    super::parse_member_step_answer(&reply.ok()?, &r.step_id)
}

/// S's overlays on the fold (DES-002 T1 `fold` doc): the `rejected{}` counters, corroborations
/// that arrived after a raise, final lines of findings that moved, and the members' answers to
/// rejected steps (a `false` hold is not on the stream).
fn overlay(
    l: &mut TeamLedger,
    u: &UnitTeam,
    final_lines: &BTreeMap<u32, u32>,
    step_answers: &BTreeMap<String, (bool, String)>,
) {
    l.rejected = u.book.rejected;
    for f in &mut l.findings {
        if let Some(i) = u
            .book
            .findings
            .iter()
            .position(|b| b.finding.finding_id == f.finding.finding_id)
        {
            for s in &u.book.findings[i].corroborated_by {
                if !f.corroborated_by.contains(s) {
                    f.corroborated_by.push(s.clone());
                }
            }
            if f.final_line.is_none() {
                f.final_line = final_lines.get(&u.book.raises[i]).copied();
            }
        }
    }
    for r in &mut l.step_reviews {
        if let Some((held, why)) = step_answers.get(&r.step_id) {
            if r.held.is_none() {
                r.held = Some(*held);
            }
            if r.member_reason.is_none() {
                r.member_reason = Some(why.clone());
            }
        }
    }
    l.refresh_pause();
}

// ── The thread (§4.2, §4.7) ─────────────────────────────────────────────────────────────────────

/// A handle on the running supervisor: dropping it stops the thread.
pub struct SupervisorHandle {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SupervisorHandle {
    /// (core#2101) Ask the cursor thread to stop, without waiting: what an engine shutdown that
    /// drops no handle does ([`crate::Core::shutdown`]). Idempotent; the drop still joins it.
    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for SupervisorHandle {
    /// Stop the cursor thread and wait for it (in-flight final passes finish on their own
    /// threads, publishing through the same wrapper).
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The supervisor thread's name.
pub const SUPERVISOR_THREAD: &str = "wicked-core-team-supervisor";

enum Back {
    Batch(BatchDone),
}

/// Spawn the supervisor: snapshot `T` (unless the caller already did), arm the live runs, replay
/// each from its floor up to `T`, then tail from `T`.
pub fn spawn(
    mut cfg: SupervisorConfig,
    host: Arc<dyn MonitorHost>,
    council: Arc<dyn Council>,
    live: LiveRuns,
) -> SupervisorHandle {
    let stop = Arc::new(AtomicBool::new(false));
    if cfg.tail.is_none() {
        cfg.tail = BusDb::shared(&cfg.bus_db)
            .and_then(|db| db.tail_event_id())
            .ok();
    }
    let stop_t = Arc::clone(&stop);
    let thread = match std::thread::Builder::new()
        .name(SUPERVISOR_THREAD.into())
        .spawn(move || run(cfg, host, council, live, stop_t))
    {
        Ok(t) => Some(t),
        Err(e) => {
            // Loud: without a supervisor no attempt is folded; every teamed gate waits out its
            // budget and synthesizes its fail-closed ledger (T5).
            eprintln!("wicked-core: the team supervisor did not start ({e})");
            None
        }
    };
    SupervisorHandle { stop, thread }
}

fn run(
    cfg: SupervisorConfig,
    host: Arc<dyn MonitorHost>,
    council: Arc<dyn Council>,
    live: LiveRuns,
    stop: Arc<AtomicBool>,
) {
    let (back_tx, back_rx): (Sender<Back>, Receiver<Back>) = channel();
    let poll = cfg.poll;
    let bus_db = cfg.bus_db.clone();
    // Without a tail snapshot the replay pass reads the whole bus as history and the live tail
    // starts after the last row it read (review round 2 on #628, D5).
    let tail = cfg.tail.unwrap_or(i64::MAX);
    let mut core = SupervisorCore::new(cfg, host, council);
    // §4.7 steps 2–3: arm the live runs, replay their rows up to T.
    match live() {
        Ok(runs) => {
            for r in &runs {
                core.arm(r);
            }
        }
        Err(e) => {
            eprintln!("wicked-core: team supervisor: the live runs could not be read ({e:#})")
        }
    }
    let (mut cursor, replayed) = replay(&mut core, &bus_db, tail, None);
    let spawn_job = |job: Job, core: &SupervisorCore, back: &Sender<Back>| match job {
        Job::Batch(b) => {
            let (host, back) = (core.host(), back.clone());
            let _ = std::thread::Builder::new()
                .name("wicked-core-team-batch".into())
                .spawn(move || {
                    let _ = back.send(Back::Batch(run_job(&b, &*host)));
                });
        }
        Job::FinalPass(fp) => {
            let (host, council) = (core.host(), core.council());
            let _ = std::thread::Builder::new()
                .name("wicked-core-team-final-pass".into())
                .spawn(move || run_final_pass(*fp, &*host, &*council));
        }
        Job::Help(h) => {
            let (host, bus) = (core.host(), core.publisher_bus());
            let _ = std::thread::Builder::new()
                .name("wicked-core-team-help".into())
                .spawn(move || run_help(&h, &*host, &bus));
        }
        Job::Rescore(u) => {
            let _ = std::thread::Builder::new()
                .name("wicked-core-team-rescore".into())
                .spawn(move || rescore(&u, false));
        }
    };
    for job in replayed {
        spawn_job(job, &core, &back_tx);
    }
    while !stop.load(Ordering::SeqCst) {
        // The live tail: every row read advances the cursor, whatever run it belongs to.
        match BusDb::shared(&bus_db).and_then(|db| db.poll(TEAM_FILTER, cursor, READ_BATCH)) {
            Ok(batch) => {
                for ev in batch {
                    cursor = cursor.max(ev.event_id);
                    let Ok(event) = TeamEvent::from_payload(&ev.event_type, &ev.payload) else {
                        continue;
                    };
                    let row = TeamRow {
                        event_id: ev.event_id,
                        event,
                    };
                    for job in core.on_row(&row) {
                        spawn_job(job, &core, &back_tx);
                    }
                }
            }
            Err(e) => eprintln!("wicked-core: team supervisor: the bus could not be read ({e:#})"),
        }
        // Runs whose rows arrived while unarmed: ask the engine (rate-limited) and replay them.
        let due = core.unknown_due(Instant::now());
        if !due.is_empty() {
            if let Ok(runs) = live() {
                for r in runs.iter().filter(|r| due.contains(&r.run_id)) {
                    core.arm(r);
                    let jobs = replay_run(&mut core, &bus_db, &r.run_id, cursor);
                    for job in jobs {
                        spawn_job(job, &core, &back_tx);
                    }
                }
            }
        }
        core.retry_spooled();
        for job in core.due_batches(Instant::now()) {
            spawn_job(job, &core, &back_tx);
        }
        match back_rx.recv_timeout(poll) {
            Ok(Back::Batch(done)) => core.apply_batch(done),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        while let Ok(Back::Batch(done)) = back_rx.try_recv() {
            core.apply_batch(done);
        }
    }
}

/// §4.7 step 3: read every armed run's rows from the lowest floor up to `tail`, as history.
/// Returns the cursor to tail from, and the jobs a row of THIS process's own attempts made due
/// (a claim or a completion that landed before the tail was read).
fn replay(
    core: &mut SupervisorCore,
    bus_db: &str,
    tail: i64,
    only: Option<&str>,
) -> (i64, Vec<Job>) {
    let mut jobs = Vec::new();
    let cursor = replay_into(core, bus_db, tail, only, &mut jobs);
    (cursor, jobs)
}

fn replay_into(
    core: &mut SupervisorCore,
    bus_db: &str,
    tail: i64,
    only: Option<&str>,
    jobs: &mut Vec<Job>,
) -> i64 {
    let floors = core.floors();
    let Some(from) = floors
        .iter()
        .filter(|(r, _)| only.is_none_or(|o| o == r))
        .map(|(_, f)| *f)
        .min()
    else {
        // Nothing armed: tail live from `T`, or from the start with no snapshot.
        return if tail == i64::MAX { 0 } else { tail };
    };
    let mut floor = from.saturating_sub(1);
    // With no snapshot (`tail` = MAX) the live tail starts after the last row read.
    let resume = |floor: i64| {
        if tail == i64::MAX {
            floor
        } else {
            tail.max(floor)
        }
    };
    let db = match BusDb::shared(bus_db) {
        Ok(db) => db,
        Err(e) => {
            eprintln!("wicked-core: team supervisor: replay could not open the bus ({e:#})");
            return resume(floor);
        }
    };
    loop {
        let batch = match db.poll(TEAM_FILTER, floor, READ_BATCH) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("wicked-core: team supervisor: replay read failed ({e:#})");
                return resume(floor);
            }
        };
        let n = batch.len();
        for ev in batch {
            if ev.event_id > tail {
                return tail;
            }
            floor = floor.max(ev.event_id);
            let Ok(event) = TeamEvent::from_payload(&ev.event_type, &ev.payload) else {
                continue;
            };
            if only.is_some_and(|o| o != event.env.run_id) {
                continue;
            }
            let row = TeamRow {
                event_id: ev.event_id,
                event,
            };
            // History starts nothing (a dead attempt is neither monitored nor folded); a row of
            // this process's own attempt is live however it was read.
            jobs.extend(core.on_row(&row));
        }
        if n < READ_BATCH {
            break;
        }
    }
    for (run, st) in &core.runs {
        if st.gap {
            eprintln!(
                "wicked-core: team supervisor: stream_gap for {run}: its path.started (event {}) \
                 is no longer on the bus; nothing before the gap is carried",
                st.floor
            );
        }
    }
    resume(floor)
}

/// Arm-and-replay one run that surfaced live: its rows from its floor up to the cursor. Rows of
/// this process's attempts are live (their `at` is past boot), so they attach as usual.
fn replay_run(core: &mut SupervisorCore, bus_db: &str, run_id: &str, upto: i64) -> Vec<Job> {
    let Some(floor) = core.runs.get(run_id).map(|s| s.floor) else {
        return Vec::new();
    };
    let mut jobs = Vec::new();
    let Ok(db) = BusDb::shared(bus_db) else {
        return jobs;
    };
    let mut at = floor.saturating_sub(1);
    loop {
        let batch = match db.poll(TEAM_FILTER, at, READ_BATCH) {
            Ok(b) => b,
            Err(e) => {
                eprintln!(
                    "wicked-core: team supervisor: replaying {run_id} stopped after event {at} \
                     ({e:#}); its later rows were not read"
                );
                break;
            }
        };
        let n = batch.len();
        for ev in batch {
            if ev.event_id > upto {
                return jobs;
            }
            at = at.max(ev.event_id);
            let Ok(event) = TeamEvent::from_payload(&ev.event_type, &ev.payload) else {
                continue;
            };
            if event.env.run_id != run_id {
                continue;
            }
            jobs.extend(core.on_row(&TeamRow {
                event_id: ev.event_id,
                event,
            }));
        }
        if n < READ_BATCH {
            break;
        }
    }
    jobs
}

#[cfg(test)]
#[path = "supervisor_tests.rs"]
pub(crate) mod tests;
