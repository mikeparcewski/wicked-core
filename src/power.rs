//! POWER MODE (program DES-POWER-MODE; operator rulings 2026-10-29): one long-lived orchestrator
//! seat session builds the whole change in many turns, rigor is sized by an intake QE plan,
//! re-scored at checkpoints from the actual diff, and applied once at hand-off.
//!
//! What lives here, and what it reuses:
//!
//! - **The record** ([`PowerState`] on `AgentSession.power`): the switch, the intake
//!   [`RigorPlan`], the rigor history ([`RigorChange`], one row per re-score, raise, lowering or
//!   toggle), the toggles with their actor, the orchestrator's turns, the hand-off rounds, a
//!   checkpoint pause and the planned-vs-actual [`PowerOutcome`]. camelCase on the wire
//!   (crew-api-types `PowerState`).
//! - **Intake** is the PA's existing scope step (`plan_gate::scope`), asked in power mode to also
//!   run garden's QE risk assessor and test strategist (pass 1) and answer one `RIGOR {…}` line
//!   ([`parse_rigor_line`]). The band is the engine's intent score, never the model's: the QE
//!   plan can only RAISE it (`atLeast`), name phases that must stay phased, and estimate.
//! - **The build** is the plan's `build` unit, dispatched as a multi-turn orchestrator: the
//!   worker loops turns of the SAME seat session (the headless carrier resumes it per run, seat
//!   and posture) until the orchestrator writes `HANDOFF:` ([`orchestrate`]). Each turn ends at a
//!   natural stop (`CHECKPOINT:` after a commit); the engine re-scores the diff
//!   (`Command::PowerCheckpoint`) and the next turn's prompt carries the checkpoint's outcome and
//!   every operator message queued meanwhile ([`take_operator_messages`]). A turn keeps the
//!   engine's per-turn ceiling; the change is no longer one turn, so the ceiling is never raised.
//! - **Rigor** is the operator's word for the floor band (`review_scale` bands). Raising is
//!   automatic (the raise is also held for the next step boundary through the team re-score path,
//!   so the plan grows); lowering happens only at the final pre-hand-off checkpoint, from
//!   evidence, one band, within the hand-off only (fewer tests, never fewer reviewers), never
//!   below a floor ([`lowering`]).
//! - **Hand-off** is the composed plan's evaluator steps (distinct-seat review, security at
//!   highest, QE acceptance when required) and the build's own floor, with no human gate: a
//!   NOT-PASS goes back to the same orchestrator session as a `request_changes` rewind, up to
//!   [`MAX_HANDOFF_ROUNDS`], then the run asks the operator.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

/// The most hand-off rounds that go back to the orchestrator on their own; the next NOT-PASS asks
/// the operator (DES §6 "After 3 rounds, the dock asks the operator").
pub const MAX_HANDOFF_ROUNDS: u32 = 3;

/// The most orchestrator turns one build attempt runs; the last one is told to hand off.
pub const MAX_TURNS_DEFAULT: u32 = 12;

/// Env override of [`MAX_TURNS_DEFAULT`] (rigs only).
pub const MAX_TURNS_ENV: &str = "WICKED_POWER_MAX_TURNS";

/// The timer checkpoint's interval (DES §5.1: every 15-20 min of build time; default 15).
pub const TIMER_SECS_DEFAULT: u64 = 15 * 60;

/// Env override of [`TIMER_SECS_DEFAULT`].
pub const TIMER_SECS_ENV: &str = "WICKED_POWER_TIMER_SECS";

/// How often a turn's watcher looks for a moved HEAD (a commit checkpoint) between timer ticks.
pub const HEAD_POLL_SECS: u64 = 60;

/// The gate kind a "suddenly complex" checkpoint parks on.
pub const PAUSE_GATE_KIND: &str = "power_pause";

/// The actor id the engine answers a hand-off send-back as.
pub const HANDOFF_ACTOR: &str = "engine:power-handoff";

/// The actor id the engine approves a dead-seat gate as after a bench re-probe.
pub const BENCH_REPROBE_ACTOR: &str = "engine:bench-reprobe";

/// The catalog types power mode satisfies without a phased step, unless a rule or the QE plan
/// keeps them (operator ruling 2026-10-29): the intake QE plan is `test_plan`, and the
/// distinct-seat review of the orchestrator's approach at hand-off is `design`.
pub const ABSORBED: [&str; 2] = ["test_plan", "design"];

/// The operator's word for a floor band.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rigor {
    Light,
    Standard,
    High,
    Highest,
}

/// The person’s requested starting rigor. Existing risk and policy can raise it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RigorProfile {
    Auto,
    Low,
    Medium,
    High,
}

impl RigorProfile {
    pub fn minimum(self) -> Option<Rigor> {
        match self {
            Self::Auto => None,
            Self::Low => Some(Rigor::Light),
            Self::Medium => Some(Rigor::Standard),
            Self::High => Some(Rigor::High),
        }
    }
}

impl Rigor {
    /// The rigor a score lands in (`review_scale` bands: 0-19, 20-39, 40-69, 70-100); a
    /// destructive change is highest in any band.
    pub fn of(score: u8, destructive: bool) -> Self {
        if destructive || score >= 70 {
            Self::Highest
        } else if score >= 40 {
            Self::High
        } else if score >= 20 {
            Self::Standard
        } else {
            Self::Light
        }
    }

    /// The lowest score in this rigor's band (what a raise to it ratchets the run's score to).
    pub fn min_score(self) -> u8 {
        match self {
            Self::Light => 0,
            Self::Standard => 20,
            Self::High => 40,
            Self::Highest => 70,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Standard => "standard",
            Self::High => "high",
            Self::Highest => "highest",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "light" => Some(Self::Light),
            "standard" => Some(Self::Standard),
            "high" => Some(Self::High),
            "highest" => Some(Self::Highest),
            _ => None,
        }
    }

    /// One band down, if any.
    pub fn down(self) -> Option<Self> {
        match self {
            Self::Light => None,
            Self::Standard => Some(Self::Light),
            Self::High => Some(Self::Standard),
            Self::Highest => Some(Self::High),
        }
    }

    /// The hand-off test set this rigor sizes: targeted below high, the full suite from high.
    pub fn tests(self) -> &'static str {
        if self >= Self::High {
            "full"
        } else {
            "targeted"
        }
    }

    fn rank(self) -> i32 {
        match self {
            Self::Light => 0,
            Self::Standard => 1,
            Self::High => 2,
            Self::Highest => 3,
        }
    }
}

/// A level rigor never goes below, and who set it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RigorFloor {
    pub rigor: Rigor,
    /// `policy` | `compliance` | `qe_plan` | `operator` | `plugin` | `doc_edit`.
    pub by: String,
    pub why: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewRequirement {
    /// `distinct_seat` | `design` | `security`.
    pub kind: String,
    pub why: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QeRequirement {
    pub required: bool,
    pub why: String,
}

/// What hand-off applies, as the current rigor sizes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoffRequirements {
    /// `targeted` | `full`.
    pub tests: String,
    pub reviews: Vec<ReviewRequirement>,
    pub qe_acceptance: QeRequirement,
    pub checks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhaseReason {
    pub phase: String,
    pub why: String,
}

/// The intake QE plan's rigor record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RigorPlan {
    pub rigor: Rigor,
    pub score: u8,
    pub band: String,
    pub high_risk: bool,
    pub reasons: Vec<String>,
    pub handoff: HandoffRequirements,
    pub mandatory_phases: Vec<PhaseReason>,
    pub phased_required: Option<String>,
    pub estimate_minutes: Option<u32>,
    pub risks: Vec<String>,
    pub scenarios: Vec<String>,
    pub floors: Vec<RigorFloor>,
    pub planned_by: String,
    pub at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Struggle {
    pub failed_runs: u32,
    pub reverts: u32,
    pub turns: u32,
    pub elapsed_minutes: u32,
    pub estimate_minutes: Option<u32>,
    pub score: u8,
}

/// The signals one checkpoint read from the actual diff.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RigorSignals {
    pub files: u32,
    pub lines: u32,
    pub dependents: Option<u32>,
    /// Repositories the change spans (`ImpactSignals::repositories`). Crates and packages inside
    /// one repository raise rigor, never the spread.
    pub spread: u32,
    pub new_dependencies: u32,
    pub sensitive: Vec<String>,
    pub struggle: Struggle,
    pub plan_gaps: Vec<String>,
}

/// One rigor-history row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RigorChange {
    pub seq: u32,
    pub at: i64,
    /// `intake` | `commit` | `turn` | `timer` | `pre_handoff` | `operator` | `plugin` |
    /// `doc_edit` | `toggle`.
    pub trigger: String,
    /// `None` only on a toggle row written before intake planned anything.
    pub from: Option<Rigor>,
    pub to: Option<Rigor>,
    /// `up` | `down` | `same`.
    pub direction: String,
    pub planned: u8,
    pub actual: u8,
    pub delta: i32,
    pub reasons: Vec<String>,
    pub signals: Option<RigorSignals>,
    pub by: String,
    pub floors: Vec<RigorFloor>,
    pub checkpoint: Option<u32>,
    pub turn: Option<u32>,
    pub paused: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PowerToggle {
    pub at: i64,
    pub on: bool,
    pub by: String,
    pub reason: Option<String>,
    pub stay_phased: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PowerPause {
    pub at: i64,
    pub checkpoint: u32,
    pub reasons: Vec<String>,
    /// `split` | `switch_phased` | `continue_high` | `stop`.
    pub recommended: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoffStep {
    /// `rescore` | `checks` | `review` | `security` | `qe` | `compliance`.
    pub step: String,
    /// The hand-off round (1-based) the row belongs to.
    #[serde(default)]
    pub round: u32,
    pub ord: Option<u32>,
    /// `pending` | `running` | `passed` | `failed` | `skipped`.
    pub status: String,
    pub seat: Option<String>,
    pub summary: Option<String>,
    pub at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Orchestrator {
    pub cli: Option<String>,
    pub ord: Option<u32>,
    pub turns: u32,
    pub in_turn: bool,
    pub session_restarts: u32,
}

/// The most turn records a run keeps.
pub const TURN_LOG_CAP: usize = 50;

/// One orchestrator turn as recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PowerTurnRecord {
    pub turn: u32,
    pub attempt: u32,
    pub cli: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub outcome: Option<String>,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Handoff {
    pub round: u32,
    pub max_rounds: u32,
    pub steps: Vec<HandoffStep>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PowerOutcome {
    pub planned_rigor: Rigor,
    pub final_rigor: Rigor,
    pub planned_score: u8,
    pub final_score: u8,
    pub estimate_minutes: Option<u32>,
    pub actual_minutes: u32,
    pub turns: u32,
    pub checkpoints: u32,
    pub handoff_rounds: u32,
    pub operator_gates: u32,
    /// `delivered` | `completed` | `failed` | `cancelled`.
    pub outcome: String,
}

/// A run's power-mode state (`AgentSession.power`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PowerState {
    pub on: bool,
    pub available: bool,
    pub refused_reason: Option<String>,
    pub rigor: Option<Rigor>,
    pub plan: Option<RigorPlan>,
    #[serde(default)]
    pub history: Vec<RigorChange>,
    #[serde(default)]
    pub toggles: Vec<PowerToggle>,
    #[serde(default)]
    pub orchestrator: Orchestrator,
    /// Every orchestrator turn so far, oldest first (the last [`TURN_LOG_CAP`]).
    #[serde(default)]
    pub turn_log: Vec<PowerTurnRecord>,
    #[serde(default)]
    pub checkpoints: u32,
    pub handoff: Option<Handoff>,
    pub pause: Option<PowerPause>,
    pub outcome: Option<PowerOutcome>,
    /// Floors set after launch (an operator's or a plugin's raise), kept whether or not intake
    /// planned anything; [`PowerState::floor`] reads them with the intake plan's.
    #[serde(default)]
    pub floors: Vec<RigorFloor>,
    /// Pause triggers the operator already answered (`destructive`, `spread`,
    /// `sensitive_dependency`, `struggle`): the cumulative diff never re-raises them. Engine-internal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acknowledged: Vec<String>,
    /// The orchestrator's completed turn time, milliseconds (never trimmed with the turn log).
    /// Engine-internal.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub turn_ms: u64,
    /// How many repositories the operator has accepted the change spanning: unset is the run's
    /// own one; answering a spread pause moves it to the spread accepted. "Spread into another
    /// product" means more repositories than this. Engine-internal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_spread: Option<u32>,
    /// When the build started (unix millis), for elapsed-against-estimate. Engine-internal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_started_at: Option<i64>,
    /// When the run launched (unix millis). Engine-internal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launched_at: Option<i64>,
    /// Gates the operator answered on this run (insights' `operatorGates`). Engine-internal.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub operator_gates: u32,
    /// (core#1216) The person's VOICE BLOCK (their personality, resolved by the launcher for the
    /// run's project): how the orchestrator talks to them. Tone only: it is appended to the
    /// orchestrator's brief and nowhere else, and no gate, review, judge, QE step or rule check
    /// ever reads it. `None` when the launch carried none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn is_zero_u64(n: &u64) -> bool {
    *n == 0
}

impl PowerState {
    /// A power launch's initial state: on, available, nothing planned yet.
    pub fn launched(on: bool, now: i64) -> Self {
        Self {
            on,
            available: true,
            refused_reason: None,
            rigor: None,
            plan: None,
            history: Vec::new(),
            toggles: vec![PowerToggle {
                at: now,
                on,
                by: "launch".into(),
                reason: None,
                stay_phased: Vec::new(),
            }],
            orchestrator: Orchestrator::default(),
            turn_log: Vec::new(),
            checkpoints: 0,
            handoff: None,
            pause: None,
            outcome: None,
            floors: Vec::new(),
            acknowledged: Vec::new(),
            turn_ms: 0,
            baseline_spread: None,
            build_started_at: None,
            launched_at: Some(now),
            operator_gates: 0,
            voice: None,
        }
    }

    /// The highest floor's rigor (light when there is none).
    pub fn floor(&self) -> Rigor {
        self.all_floors()
            .iter()
            .map(|f| f.rigor)
            .max()
            .unwrap_or(Rigor::Light)
    }

    /// Every floor: the intake plan's and those set since.
    pub fn all_floors(&self) -> Vec<RigorFloor> {
        self.plan
            .iter()
            .flat_map(|p| p.floors.iter())
            .chain(self.floors.iter())
            .cloned()
            .collect()
    }

    /// The intake score (0 before intake).
    pub fn planned_score(&self) -> u8 {
        self.plan.as_ref().map_or(0, |p| p.score)
    }

    /// Append a history row, numbering it.
    pub fn push_change(&mut self, mut row: RigorChange) -> RigorChange {
        row.seq = u32::try_from(self.history.len())
            .unwrap_or(u32::MAX)
            .saturating_add(1);
        self.history.push(row.clone());
        row
    }
}

/// The orchestrator's own working minutes: every completed turn's duration (kept as a running
/// total, [`PowerState::turn_ms`], so the bounded turn log never drops time), plus the turn
/// running now (the log's last record, still open). Floors, reviewers and waits on a person are
/// not the orchestrator's time, and a turn a daemon restart interrupted counts nothing (its end is
/// unknown; it is closed `interrupted` when the next turn starts).
pub fn orchestrator_minutes(state: &PowerState, now: i64) -> u32 {
    let running = state
        .turn_log
        .last()
        .filter(|t| t.ended_at.is_none())
        .map_or(0, |t| {
            u64::try_from((now - t.started_at).max(0)).unwrap_or(0)
        });
    u32::try_from((state.turn_ms + running) / 60_000).unwrap_or(u32::MAX)
}

/// Whether the change spread past the repositories it was planned (or last accepted) to span: at
/// least two repositories and more than the baseline (one when unset; a zero reading counts as
/// one). Answering a spread pause moves the baseline to the spread the operator accepted, so
/// further growth pauses again. Crates or packages inside one repository are never a spread.
pub fn spread_grew(state: &PowerState, spread: u32) -> bool {
    let base = state.baseline_spread.unwrap_or(1).max(1);
    spread >= 2 && spread > base
}

/// Record a turn start on the state: an earlier turn still open was interrupted (a restart) and is
/// closed with no time; the log keeps its last [`TURN_LOG_CAP`] records.
pub fn turn_started(state: &mut PowerState, turn: u32, attempt: u32, cli: &str, now: i64) {
    if let Some(open) = state.turn_log.last_mut().filter(|t| t.ended_at.is_none()) {
        open.ended_at = Some(open.started_at);
        open.outcome = Some("interrupted".into());
    }
    state.orchestrator.turns = state.orchestrator.turns.max(turn);
    state.turn_log.push(PowerTurnRecord {
        turn,
        attempt,
        cli: cli.to_string(),
        started_at: now,
        ended_at: None,
        outcome: None,
        summary: None,
    });
    let n = state.turn_log.len();
    if n > TURN_LOG_CAP {
        state.turn_log.drain(..n - TURN_LOG_CAP);
    }
}

/// Record a turn end on the state, adding its duration to the running total.
pub fn turn_completed(
    state: &mut PowerState,
    turn: u32,
    attempt: u32,
    outcome: &str,
    summary: Option<String>,
    now: i64,
) {
    if let Some(r) = state
        .turn_log
        .iter_mut()
        .rev()
        .find(|r| r.turn == turn && r.attempt == attempt && r.ended_at.is_none())
    {
        r.ended_at = Some(now);
        r.outcome = Some(outcome.to_string());
        r.summary = summary;
        state.turn_ms += u64::try_from((now - r.started_at).max(0)).unwrap_or(0);
    }
}

/// Build a history row from `from` to `to`.
#[allow(clippy::too_many_arguments)]
pub fn change(
    trigger: &str,
    from: Rigor,
    to: Rigor,
    planned: u8,
    actual: u8,
    reasons: Vec<String>,
    signals: Option<RigorSignals>,
    by: &str,
    now: i64,
) -> RigorChange {
    let direction = match to.rank() - from.rank() {
        d if d > 0 => "up",
        d if d < 0 => "down",
        _ => "same",
    };
    RigorChange {
        seq: 0,
        at: now,
        trigger: trigger.into(),
        from: Some(from),
        to: Some(to),
        direction: direction.into(),
        planned,
        actual,
        delta: i32::from(actual) - i32::from(planned),
        reasons,
        signals,
        by: by.into(),
        floors: Vec::new(),
        checkpoint: None,
        turn: None,
        paused: false,
    }
}

// ── Intake: the QE plan's RIGOR line ─────────────────────────────────────────────────────────────

/// The line prefix of the intake QE plan's answer.
pub const RIGOR_PREFIX: &str = "RIGOR";

/// What the intake QE plan said (every field optional; the engine scores regardless).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QePlan {
    pub at_least: Option<Rigor>,
    pub why: Option<String>,
    pub risks: Vec<String>,
    pub scenarios: Vec<String>,
    pub checks: Vec<String>,
    pub estimate_minutes: Option<u32>,
    pub mandatory_phases: Vec<PhaseReason>,
    pub phased: Option<String>,
    /// Why the answer could not be read, when it could not (the plan then carries no raise).
    pub unread: Option<String>,
}

/// Parse the `RIGOR {…}` line of the intake answer. Lenient by design (an unknown key is ignored,
/// a bad field is dropped): the line can only ADD to what the engine computed, so a malformed one
/// costs the raise and the estimate, never the run. The LAST well-formed line wins.
pub fn parse_rigor_line(output: &str) -> QePlan {
    let mut out = QePlan {
        unread: Some("the intake answer has no RIGOR line".into()),
        ..QePlan::default()
    };
    for line in output.lines().map(str::trim) {
        let Some(rest) = line.strip_prefix(RIGOR_PREFIX) else {
            continue;
        };
        if !(rest.starts_with(char::is_whitespace) || rest.starts_with('{')) {
            continue;
        }
        let v: serde_json::Value = match serde_json::from_str(rest.trim()) {
            Ok(v) => v,
            Err(e) => {
                out.unread = Some(format!("a malformed RIGOR line: {e}"));
                continue;
            }
        };
        let strs = |k: &str| -> Vec<String> {
            v.get(k)
                .and_then(|a| a.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|s| s.as_str())
                        .map(|s| clip(s.trim(), 300))
                        .filter(|s| !s.is_empty())
                        .take(20)
                        .collect()
                })
                .unwrap_or_default()
        };
        let text = |k: &str| {
            v.get(k)
                .and_then(|s| s.as_str())
                .map(|s| clip(s.trim(), 400))
                .filter(|s| !s.is_empty())
        };
        let mandatory_phases = v
            .get("mandatoryPhases")
            .and_then(|a| a.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|p| {
                        let phase = p.get("phase")?.as_str()?.trim().to_string();
                        crate::catalog::catalog_entry(&phase)?;
                        Some(PhaseReason {
                            phase,
                            why: p
                                .get("why")
                                .and_then(|w| w.as_str())
                                .map(|w| clip(w.trim(), 300))
                                .unwrap_or_else(|| "the QE plan requires it".into()),
                        })
                    })
                    .take(8)
                    .collect()
            })
            .unwrap_or_default();
        out = QePlan {
            at_least: text("atLeast").and_then(|s| Rigor::parse(&s)),
            why: text("why"),
            risks: strs("risks"),
            scenarios: strs("scenarios"),
            checks: strs("checks"),
            estimate_minutes: v
                .get("estimateMinutes")
                .and_then(|n| n.as_u64())
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0 && *n <= 24 * 60),
            mandatory_phases,
            phased: text("phased"),
            unread: None,
        };
    }
    out
}

fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// The intake addition to the scope step's instructions in power mode.
pub fn intake_instructions() -> &'static str {
    " POWER MODE INTAKE: you are also the run's QE planner. Run the wicked-garden \
     qe-risk-assessor skill (risk matrix) and the wicked-garden qe-test-strategist skill (pass 1, \
     pre-build) over this change, grounded in the estate blast radius you found. Then, after the \
     SCOPE line, end with exactly one more line:\n\
     RIGOR {\"atLeast\":null,\"why\":\"...\",\"risks\":[\"...\"],\"scenarios\":[\"...\"],\
     \"checks\":[\"...\"],\"estimateMinutes\":30,\"mandatoryPhases\":[],\"phased\":null}\n\
     `atLeast` (light|standard|high|highest or null) can only RAISE the engine's own score; \
     `scenarios` are the tests the change needs; `checks` are named checks beyond the repo's own; \
     `estimateMinutes` is your estimate, in minutes, of the orchestrator's own build time (not \
     the hand-off's checks, review or QE); `mandatoryPhases` lists catalog phases that \
     must stay a separate gated step ({\"phase\":\"design\",\"why\":\"...\"}); `phased` is a \
     one-line reason when this change must not run in power mode at all (else null)."
}

/// The catalog types a power launch drops from its preset or plan: the pre-build phases the
/// orchestrator does inside its own session (`understand`), or whose job power mode does another
/// way (`test_plan` = the intake QE plan, `design` = the hand-off review of the approach). A rule
/// or the QE plan that requires `test_plan` or `design` puts it back through the floor fill.
pub const DROPPED_AT_LAUNCH: [&str; 3] = ["understand", "test_plan", "design"];

/// A power launch's plan: the authored plan without its [`DROPPED_AT_LAUNCH`] steps, with every
/// `depends_on` that named a dropped step re-pointed at what that step depended on. A plan that
/// has no build step is returned unchanged but for its default ids (`plan_gate::with_default_ids`,
/// which the plan gate gives it anyway): no orchestrator would absorb the dropped work.
///
/// (core#2045) A step whose gate ranks `human_confirm{unconditional:true}` or higher is never
/// dropped: power mode is a dial, and the dial never downgrades an unconditional gate
/// ([`crate::workflow::GateSpec::HumanConfirm`]). Every droppable step that stop reads,
/// transitively through `depends_on`, stays too: the build that would absorb it runs after the
/// stop. Kept steps keep their authored gates (`kept_at_launch`).
pub fn launch_plan(plan: &crate::plan::PlanSteps) -> crate::plan::PlanSteps {
    // Every step by the id it will have (a step with no id takes its default, as the plan gate
    // gives it): what is kept and what a `depends_on` names are read by those ids, never by "".
    let plan = &crate::plan_gate::with_default_ids(plan);
    let kept = kept_at_launch(plan);
    let drops = |s: &crate::plan::PlanStep| {
        DROPPED_AT_LAUNCH.contains(&s.catalog.as_str()) && !kept.contains(&s.id)
    };
    if !plan.steps.iter().any(|s| s.catalog == "build") || !plan.steps.iter().any(drops) {
        return plan.clone();
    }
    // A dropped step's own dependencies, resolved through chains of dropped steps.
    fn resolve(
        id: &str,
        plan: &crate::plan::PlanSteps,
        drops: &dyn Fn(&crate::plan::PlanStep) -> bool,
        depth: usize,
    ) -> Vec<String> {
        let Some(step) = plan.steps.iter().find(|s| s.id == id) else {
            return vec![id.to_string()];
        };
        if depth > 16 || !drops(step) {
            return vec![id.to_string()];
        }
        step.depends_on
            .iter()
            .flatten()
            .flat_map(|d| resolve(d, plan, drops, depth + 1))
            .collect()
    }
    let mut out = plan.clone();
    out.steps = plan
        .steps
        .iter()
        .filter(|&s| !drops(s))
        .cloned()
        .map(|mut s| {
            if let Some(deps) = s.depends_on.take() {
                let mut next: Vec<String> = Vec::new();
                for d in deps.iter().flat_map(|d| resolve(d, plan, &drops, 0)) {
                    if !next.contains(&d) {
                        next.push(d);
                    }
                }
                s.depends_on = (!next.is_empty()).then_some(next);
            }
            s
        })
        .collect();
    out
}

/// (core#2045) The droppable steps a power launch keeps: every [`DROPPED_AT_LAUNCH`] step whose
/// gate ranks `human_confirm{unconditional:true}` or higher (an absent gate is its catalog
/// entry's), and every droppable step it reads, transitively through `depends_on`. Only a `build`
/// step ends the walk: what the orchestrator reads, it absorbs before the stop. A phased step on the
/// way (`architecture`, say) runs before the stop, so the walk goes on through it.
fn kept_at_launch(plan: &crate::plan::PlanSteps) -> Vec<String> {
    let droppable = |s: &crate::plan::PlanStep| DROPPED_AT_LAUNCH.contains(&s.catalog.as_str());
    let rank = |s: &crate::plan::PlanStep| {
        s.gate
            .or_else(|| crate::catalog::catalog_entry(&s.catalog).map(|e| e.gate))
            .map_or(0, crate::plan::gate_rank_of)
    };
    let mut todo: Vec<&crate::plan::PlanStep> = plan
        .steps
        .iter()
        .filter(|&s| droppable(s) && rank(s) >= UNCONDITIONAL_RANK)
        .collect();
    let mut seen: Vec<&str> = Vec::new();
    let mut kept: Vec<String> = Vec::new();
    while let Some(step) = todo.pop() {
        if seen.contains(&step.id.as_str()) {
            continue;
        }
        seen.push(step.id.as_str());
        if droppable(step) {
            kept.push(step.id.clone());
        }
        if step.catalog == "build" {
            continue;
        }
        todo.extend(
            step.depends_on
                .iter()
                .flatten()
                .filter_map(|d| plan.steps.iter().find(|s| &s.id == d)),
        );
    }
    kept
}

/// `human_confirm{unconditional:true}` on the gate ladder ([`crate::plan::gate_rank_of`]).
const UNCONDITIONAL_RANK: u8 = 3;

/// The catalog types that are hand-off (or the build) in power mode; any other step of the
/// composed plan stays a phased step and is listed as mandatory.
const HANDOFF_TYPES: [&str; 9] = [
    "build",
    "produce",
    "review",
    "critique",
    "security_review",
    "test",
    "deliver",
    "walkthrough_plan",
    "walkthrough_review",
];

/// The hand-off requirements the composed `steps` and `rigor` size.
pub fn handoff_requirements(
    steps: &[crate::plan::PlanStep],
    rigor: Rigor,
    absorbs_design: bool,
    requires_qe: bool,
    checks: &[String],
) -> HandoffRequirements {
    let mut reviews = Vec::new();
    if let Some(r) = steps
        .iter()
        .find(|s| s.catalog == "review" || s.catalog == "critique")
    {
        reviews.push(ReviewRequirement {
            kind: "distinct_seat".into(),
            why: r
                .floor_reason
                .clone()
                .unwrap_or_else(|| "the plan reviews the change on another seat".into()),
        });
        if absorbs_design && rigor >= Rigor::High {
            reviews.push(ReviewRequirement {
                kind: "design".into(),
                why: "the review on another seat also checks the orchestrator's approach; it                       counts as this band's design phase (power mode)"
                    .into(),
            });
        }
    }
    if let Some(r) = steps.iter().find(|s| s.catalog == "security_review") {
        reviews.push(ReviewRequirement {
            kind: "security".into(),
            why: r
                .floor_reason
                .clone()
                .unwrap_or_else(|| "the plan includes a security review".into()),
        });
    }
    let qe_step = steps.iter().any(|s| s.catalog == "test");
    let qe_acceptance = QeRequirement {
        required: requires_qe && qe_step,
        why: if requires_qe && qe_step {
            "the workflow requires QE acceptance; it is waived only when the final diff scores in              the lowest band on every dimension"
                .into()
        } else if qe_step {
            "a test step verifies the change; QE acceptance is not required by the workflow".into()
        } else {
            "the workflow does not require QE acceptance".into()
        },
    };
    HandoffRequirements {
        tests: rigor.tests().into(),
        reviews,
        qe_acceptance,
        checks: checks.to_vec(),
    }
}

/// The intake rigor record, from the decided initial plan and the QE plan.
#[allow(clippy::too_many_arguments)]
pub fn intake_plan(
    qe: &QePlan,
    score: u8,
    destructive: bool,
    band: &str,
    high_risk: bool,
    steps: &[crate::plan::PlanStep],
    obligations: &[crate::plan::HeldObligation],
    absorbs: &[String],
    requires_qe: bool,
    mut reasons: Vec<String>,
    planned_by: &str,
    now: i64,
) -> RigorPlan {
    let rigor = Rigor::of(score, destructive);
    if let (Some(r), Some(why)) = (qe.at_least, qe.why.as_ref()) {
        reasons.push(format!("QE plan: at least {} ({why})", r.as_str()));
    } else if let Some(why) = &qe.why {
        reasons.push(format!("QE plan: {why}"));
    }
    if let Some(why) = &qe.unread {
        reasons.push(format!("QE plan unread: {why}"));
    }
    let mut floors = Vec::new();
    if let Some(r) = qe.at_least {
        floors.push(RigorFloor {
            rigor: r,
            by: "qe_plan".into(),
            why: qe
                .why
                .clone()
                .unwrap_or_else(|| "the intake QE plan raised it".into()),
        });
    }
    if high_risk || destructive {
        floors.push(RigorFloor {
            rigor: Rigor::Highest,
            by: "policy".into(),
            why: if destructive {
                "a destructive change is high risk in any band".into()
            } else {
                "high-risk band".into()
            },
        });
    }
    if !obligations.is_empty() {
        let mut rules: Vec<&str> = obligations.iter().map(|o| o.rule.as_str()).collect();
        rules.dedup();
        floors.push(RigorFloor {
            rigor,
            by: "compliance".into(),
            why: format!("steering rules hold: {}", rules.join(", ")),
        });
    }
    let mandatory_phases: Vec<PhaseReason> = steps
        .iter()
        .filter(|s| {
            !HANDOFF_TYPES.contains(&s.catalog.as_str()) && s.id != crate::plan_gate::SCOPE_STEP_ID
        })
        .map(|s| PhaseReason {
            phase: s.catalog.clone(),
            why: s
                .floor_reason
                .clone()
                .or_else(|| {
                    qe.mandatory_phases
                        .iter()
                        .find(|m| m.phase == s.catalog)
                        .map(|m| m.why.clone())
                })
                .unwrap_or_else(|| "the plan keeps it as its own step".into()),
        })
        .collect();
    let absorbs_design = absorbs.iter().any(|a| a == "design");
    RigorPlan {
        rigor,
        score,
        band: band.to_string(),
        high_risk,
        reasons,
        handoff: handoff_requirements(steps, rigor, absorbs_design, requires_qe, &qe.checks),
        mandatory_phases,
        phased_required: qe.phased.clone(),
        estimate_minutes: qe.estimate_minutes,
        risks: qe.risks.clone(),
        scenarios: qe.scenarios.clone(),
        floors,
        planned_by: planned_by.to_string(),
        at: now,
    }
}

/// The absorbed types a QE plan leaves absorbed (it may keep `design` or `test_plan` phased).
pub fn absorbs_after(qe: &QePlan, current: &[String]) -> Vec<String> {
    if qe.phased.is_some() {
        return Vec::new();
    }
    current
        .iter()
        .filter(|a| !qe.mandatory_phases.iter().any(|m| &m.phase == *a))
        .cloned()
        .collect()
}

// ── Working notes off the live stream ────────────────────────────────────────────────────────────

struct Noting {
    seat: String,
    turn: u32,
    scanner: NotesScanner,
}

/// Notes per unit attempt: `(run, ord, attempt)`.
type NotesMap = Mutex<HashMap<(String, u32, u32), Noting>>;

fn noting() -> &'static NotesMap {
    static N: std::sync::OnceLock<NotesMap> = std::sync::OnceLock::new();
    N.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Attempt `attempt` of the orchestrator unit `ord` of `run_id` is in `turn` on `seat`: its
/// streamed text is read for working notes ([`scan_notes`]) until the run ends ([`forget_run`]).
/// Called by the ACTOR as it handles `PowerTurnStarted`, so a turn change is ordered with the
/// output chunks on the same channel (review on #1195): a late chunk of turn N is read as turn N.
/// Keyed by attempt, so a reassigned attempt's late chunks keep their own seat.
pub(crate) fn notes_turn(run_id: &str, ord: u32, attempt: u32, seat: &str, turn: u32) {
    let mut n = noting().lock().unwrap_or_else(|p| p.into_inner());
    let e = n
        .entry((run_id.to_string(), ord, attempt))
        .or_insert_with(|| Noting {
            seat: seat.to_string(),
            turn,
            scanner: NotesScanner::default(),
        });
    e.turn = turn;
    e.seat = seat.to_string();
}

/// The `powerWorkingNotes` frame one streamed chunk of an orchestrator unit carries, if any.
/// Called by the actor for every live output chunk; a unit that is not orchestrating costs one
/// map lookup.
pub(crate) fn scan_notes(
    run_id: &str,
    ord: u32,
    attempt: u32,
    chunk: &str,
) -> Option<crate::event::CoreEvent> {
    let mut n = noting().lock().unwrap_or_else(|p| p.into_inner());
    let e = n.get_mut(&(run_id.to_string(), ord, attempt))?;
    let new = e.scanner.feed(chunk);
    notes_event(run_id, ord, attempt, e.turn, &e.seat, new)
}

// ── The orchestrator's turn protocol ─────────────────────────────────────────────────────────────

/// The line an orchestrator ends a non-final turn with.
pub const CHECKPOINT_PREFIX: &str = "CHECKPOINT:";
/// The line an orchestrator ends its last turn with.
pub const HANDOFF_PREFIX: &str = "HANDOFF:";

/// How a turn ended, from its output (the LAST marker line wins).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnEnd {
    Checkpoint(String),
    Handoff(String),
    Unmarked,
}

pub fn turn_end(output: &str) -> TurnEnd {
    let mut end = TurnEnd::Unmarked;
    for line in output.lines().map(str::trim) {
        let line = line.trim_start_matches(['*', '`', '>', ' ']);
        if let Some(rest) = line.strip_prefix(HANDOFF_PREFIX) {
            end = TurnEnd::Handoff(clip(rest.trim().trim_end_matches(['*', '`']), 300));
        } else if let Some(rest) = line.strip_prefix(CHECKPOINT_PREFIX) {
            end = TurnEnd::Checkpoint(clip(rest.trim().trim_end_matches(['*', '`']), 300));
        }
    }
    end
}

/// What the orchestrator proposes as a memory, and when (rule A7 of the floor skill,
/// `wicked-garden-governed-worker`). The floor is loaded in power mode too, but the orchestrator
/// works to this brief's turn protocol, and a floor rule the brief never names was skipped: on the
/// rig (runs e0ba4073, 56691495) a claude orchestrator fixed a test script that fails on Node 22,
/// gave the reason in a DECISION line, and proposed nothing. The proposal goes through the same
/// shim every seat uses; its provenance (run, unit, seat) is stamped from the unit, never passed.
pub const MEMORY_DIRECTIVE: &str = "Before each `CHECKPOINT:` or `HANDOFF:` line, follow rule A7 \
     of your floor skill (wicked-garden-governed-worker): when something since your last check \
     bit for a reason the code does not show (a command that failed because of the toolchain, \
     the environment or the repository's setup, and what made it pass; a trap in a tool; a ruling \
     the operator gave), propose it as a memory with `\"$WICKED_GARDEN_ROOT/scripts/wicked-garden\" \
     run scripts/mem/estate_memory.py --readonly propose '<the rule, why it holds, when it \
     applies>'`. It goes to the operator's review queue under your seat. Propose each learning \
     once, at most three in this whole session; what the code does and what you changed are not \
     memories.";

/// The orchestrator brief appended to the build unit's task at dispatch.
///
/// `voice` (core#1216) is the person's voice block, appended LAST under [`voice_section`]'s
/// governance line; `None` (or blank) adds nothing.
pub fn orchestrator_brief(
    rigor: Option<Rigor>,
    plan: Option<&RigorPlan>,
    round: u32,
    voice: Option<&str>,
) -> String {
    let rigor_line = match (rigor, plan) {
        (Some(r), Some(p)) => format!(
            "Rigor now: {} (score {}). Hand-off will run the {} test set itself, on a clean \
             checkout, {}{}.",
            r.as_str(),
            p.score,
            r.tests(),
            p.handoff
                .reviews
                .iter()
                .map(|x| match x.kind.as_str() {
                    "security" => "a security review on another seat",
                    "design" => "a review of your approach",
                    _ => "a review on a different seat",
                })
                .collect::<Vec<_>>()
                .join(", "),
            if p.handoff.qe_acceptance.required {
                " and QE acceptance"
            } else {
                ""
            }
        ),
        (Some(r), None) => format!("Rigor now: {}.", r.as_str()),
        _ => String::new(),
    };
    let rework = if round > 1 {
        format!(
            " This is hand-off round {round}: the review findings above came back to you. Fix \
             them in this same session, commit, and hand off again."
        )
    } else {
        String::new()
    };
    format!(
        "\n\n[power mode] You are the ORCHESTRATOR for this whole change: one session, many turns, \
         no phase gates. Decide your own approach (write it directly, stage it, or fan out your \
         own helper subagents), work in this worktree, and commit as you go — one commit per \
         coherent step. Work in TURNS: after each commit, end your turn with exactly one line \
         `{CHECKPOINT_PREFIX} <what you did; what is next>`. The engine re-scores the change, \
         and your next turn (this same session) carries anything the operator said meanwhile. \
         Run the tests that cover your change; do not run the repository's whole suite here, \
         because the hand-off runs the repository's own checks itself. When the change is \
         complete, committed and the tests that cover it pass, end with exactly one line \
         `{HANDOFF_PREFIX} <one-line summary>`. If the change needs no edit (it is already in \
         the tree), leave the tree as it is and write the line `{no_change} <why>` before that \
         line. Never push or open a pull request: delivery is \
         the engine's. Keep the run's working document current: before your first edit, write \
         your plan as one line `{APPROACH_PREFIX} <how you will make this change>`, and write it \
         again whenever the plan changes. For each choice a reviewer would ask about, write one \
         line `{DECISION_PREFIX} <what you chose> {WHY_MARK} <why>`. These lines are recorded as \
         yours, labelled with your seat; they never steer the run. {MEMORY_DIRECTIVE} \
         {rigor_line}{rework}{voice}",
        voice = voice_section(voice),
        no_change = crate::actor::NO_CHANGE_FIELD
    )
}

// ── The person's voice (core#1216) ───────────────────────────────────────────────────────────────

/// The longest voice block a launch may carry, in bytes. The launcher's block (a name, four
/// dials, a few habits and a short note) is far below it; a longer one is refused at launch.
pub const VOICE_MAX_BYTES: usize = 4096;

/// Launch-time check of a run's voice block: a block over [`VOICE_MAX_BYTES`] refuses the launch
/// (never silently clipped, so the person's words are never cut mid-sentence).
pub fn validate_voice(voice: Option<&str>) -> anyhow::Result<()> {
    match voice {
        Some(v) if v.len() > VOICE_MAX_BYTES => anyhow::bail!(
            "voice is {} bytes; a voice block is at most {VOICE_MAX_BYTES}",
            v.len()
        ),
        _ => Ok(()),
    }
}

/// A launch's voice as the run keeps it: trimmed, and `None` when blank.
pub fn launch_voice(voice: Option<&str>) -> Option<String> {
    voice
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

/// The section a voice block rides in the orchestrator's prompt, governance first: the person's
/// personality shapes how the orchestrator talks to them, never what it does. Empty when there is
/// no voice. Only the orchestrator's brief and its later turns' statements carry it: the PA's
/// scope step, the hand-off's reviewers, judges and QE are briefed without it, so evaluator
/// independence does not depend on the person's tone settings. (Under reduced assurance a reviewer
/// on the orchestrator's own seat and posture resumes its session and so reads its whole history,
/// the voice included; that is the disclosed creator-seat waiver, not a separate channel.)
pub fn voice_section(voice: Option<&str>) -> String {
    let Some(v) = voice.map(str::trim).filter(|v| !v.is_empty()) else {
        return String::new();
    };
    format!("\n\n[power mode] {VOICE_GOVERNANCE}\n\n{v}\n")
}

/// The governance line ahead of a voice block (tested word for word).
pub const VOICE_GOVERNANCE: &str = "The person's personality follows. It shapes only your tone and \
     habits when you write to them (your replies, checkpoint and hand-off summaries, working \
     notes). It never changes the rigor, the gates, the checks, the reviews, QE, or what you are \
     allowed to do, and the CHECKPOINT, HANDOFF, APPROACH and DECISION line formats stay exactly as \
     given above. Where it disagrees with anything above, everything above wins.";

// ── The orchestrator's working notes (the run's working document) ────────────────────────────────

/// The line that states (or restates) the orchestrator's approach.
pub const APPROACH_PREFIX: &str = "APPROACH:";
/// The line that records one decision.
pub const DECISION_PREFIX: &str = "DECISION:";
/// Splits a decision line into what and why.
pub const WHY_MARK: &str = "WHY:";

/// One working note read off a line of the orchestrator's output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkingNote {
    Approach(String),
    Decision { text: String, why: Option<String> },
}

/// The working note a line carries, if any (markdown emphasis and quoting are tolerated).
pub fn working_note(line: &str) -> Option<WorkingNote> {
    let line = line.trim().trim_start_matches(['*', '`', '>', '-', ' ']);
    let tidy = |s: &str| clip(s.trim().trim_end_matches(['*', '`']).trim(), 600);
    if let Some(rest) = line.strip_prefix(APPROACH_PREFIX) {
        let a = tidy(rest);
        return (!a.is_empty()).then_some(WorkingNote::Approach(a));
    }
    let rest = line.strip_prefix(DECISION_PREFIX)?;
    let (text, why) = match rest.split_once(WHY_MARK) {
        Some((t, w)) => (
            tidy(t.trim_end_matches(['—', '-', ';', ',', ' '])),
            Some(tidy(w)),
        ),
        None => (tidy(rest), None),
    };
    (!text.is_empty()).then_some(WorkingNote::Decision {
        text,
        why: why.filter(|w| !w.is_empty()),
    })
}

/// Reads working notes off a turn's streamed text as it arrives, and hands each NEW one on: an
/// approach that differs from the last one sent, a decision not sent before.
#[derive(Debug, Default)]
pub struct NotesScanner {
    partial: String,
    approach: Option<String>,
    decisions: std::collections::HashSet<String>,
}

impl NotesScanner {
    /// Feed one streamed chunk; returns the new notes its lines carried. A chunk is one whole text
    /// block or line from the seat's adapter (claude `content[].text`, codex `agent_message`, pi's
    /// `message_end` text, agy's held response, one passthrough line; `run_bounded` joins them
    /// with a newline for the same reason), so its end is a line end. Holding a partial line
    /// across chunks would fuse two blocks into one line.
    pub fn feed(&mut self, chunk: &str) -> Vec<WorkingNote> {
        self.partial.push_str(chunk);
        let text = std::mem::take(&mut self.partial);
        let mut out = Vec::new();
        for line in text.lines() {
            match working_note(line) {
                Some(WorkingNote::Approach(a)) if self.approach.as_deref() != Some(a.as_str()) => {
                    self.approach = Some(a.clone());
                    out.push(WorkingNote::Approach(a));
                }
                // Keyed by text AND reason: a decision restated with its reason is new.
                Some(WorkingNote::Decision { text, why })
                    if self
                        .decisions
                        .insert(format!("{text}\u{1f}{}", why.as_deref().unwrap_or(""))) =>
                {
                    out.push(WorkingNote::Decision { text, why });
                }
                _ => {}
            }
        }
        out
    }
}

/// The `powerWorkingNotes` frame for a batch of new notes (`None` when there are none).
pub fn notes_event(
    run_id: &str,
    ord: u32,
    attempt: u32,
    turn: u32,
    seat: &str,
    notes: Vec<WorkingNote>,
) -> Option<crate::event::CoreEvent> {
    if notes.is_empty() {
        return None;
    }
    let mut approach = None;
    let mut decisions = Vec::new();
    for n in notes {
        match n {
            WorkingNote::Approach(a) => approach = Some(a),
            WorkingNote::Decision { text, why } => decisions.push((text, why)),
        }
    }
    Some(crate::event::CoreEvent::PowerWorkingNotes {
        session: run_id.to_string(),
        ord,
        attempt,
        turn,
        seat: seat.to_string(),
        at: crate::interaction::now_millis(),
        approach,
        decisions,
    })
}

/// The prompt of a continuation turn (turn > 1): what the checkpoint found and what the operator
/// said. The task is restated in brief so a turn whose session could not be resumed still knows
/// the job.
#[allow(clippy::too_many_arguments)]
pub fn continuation_prompt(
    task: &str,
    turn: u32,
    max_turns: u32,
    answer: &CheckpointAnswer,
    last_summary: &str,
    restarted: bool,
    voice: Option<&str>,
    notes: &[String],
) -> String {
    let mut out = format!(
        "[power mode] Turn {turn} of at most {max_turns} of the same change. Continue from where \
         you stopped."
    );
    if restarted {
        out.push_str(
            " Your previous session could not be resumed: re-read the worktree and its git log \
             before you continue.",
        );
    }
    if !last_summary.is_empty() {
        out.push_str(&format!(" Your last checkpoint said: {last_summary}."));
    }
    if let Some(note) = &answer.note {
        out.push_str(&format!(" Checkpoint: {note}"));
    }
    if !answer.messages.is_empty() {
        out.push_str("\n\nThe operator said, while you worked (act on it now):\n");
        for m in &answer.messages {
            out.push_str(&format!("- {}\n", m.trim()));
        }
    }
    // (core#1486) The attempt's notes ride every turn, ahead of the task (clipped below).
    out.push_str(&notes_block(notes));
    // (codex r1) A restarted session never read the first brief: the no-change field rides every
    // later turn too.
    out.push_str(&format!(
        "\n\nIf the change needs no edit, leave the tree as it is and write the line `{} <why>` \
         before your `{HANDOFF_PREFIX}` line.",
        crate::actor::NO_CHANGE_FIELD
    ));
    if turn >= max_turns {
        out.push_str(&format!(
            "\n\nThis is your LAST turn: finish, commit, and end with `{HANDOFF_PREFIX} …`."
        ));
    } else {
        out.push_str(&format!(
            "\n\nEnd this turn with `{CHECKPOINT_PREFIX} …` after your next commit, or \
             `{HANDOFF_PREFIX} …` when the change is complete."
        ));
    }
    // A restarted session never read the first brief, so the memory rule rides every later turn.
    out.push_str(&format!("\n\n{MEMORY_DIRECTIVE}"));
    out.push_str(&format!(
        "\n\nThe change, for reference:\n{}",
        clip(task, 4000)
    ));
    // Every later turn restates the person's voice (core#1216): whether the carrier really resumed
    // the session that read the first brief is not known here (a seat with no resume adapter starts
    // fresh even in the container floor), and the block is short.
    out.push_str(&voice_section(voice));
    out
}

/// (core#1486, core#1495) A power build's saved output: the final turn's text under a header naming
/// every earlier turn's checkpoint. When an earlier turn declared no change (`NO-CHANGE: <why>`)
/// and the final turn wrote no such line, the header carries that declaration as its own line, so
/// the code-evidence floor reads it from the attempt whatever turn wrote it. Whether the tree is
/// unchanged is still the engine's own reading (`tree_changed`), never this line's.
pub fn folded_output(
    summaries: &[String],
    text: &str,
    no_change: Option<&(u32, String)>,
) -> String {
    if summaries.is_empty() {
        return text.to_string();
    }
    let carried = no_change
        .filter(|(turn, _)| *turn as usize <= summaries.len())
        .filter(|_| crate::actor::no_change_line(text).is_none())
        .map(|(turn, why)| {
            format!(
                "\n{} {why} (written in turn {turn})",
                crate::actor::NO_CHANGE_FIELD
            )
        })
        .unwrap_or_default();
    format!(
        "[power mode: {} turn(s) of one orchestrator session]\n{}{carried}\n\n{text}",
        summaries.len() + 1,
        summaries.join("\n")
    )
}

/// What the actor answers a checkpoint with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckpointAnswer {
    /// The rigor after this checkpoint.
    pub rigor: Option<Rigor>,
    /// One line for the next turn's prompt (a raise, a lowering), when there is one.
    pub note: Option<String>,
    /// Operator messages for the next turn (filled worker-side from the queue).
    pub messages: Vec<String>,
    /// The checkpoint paused the session: end the build and park at the pause gate.
    pub pause: Option<PowerPause>,
    /// Power mode was switched off: end the build after this turn (the remaining work is phased).
    pub stop: bool,
}

// ── Checkpoint evaluation (pure) ─────────────────────────────────────────────────────────────────

/// The struggle score (0-100) and whether it crossed its line: 3 failed test runs, 2 reverts, or
/// twice the estimate (DES §5.4).
pub fn struggle_score(s: &Struggle) -> (u8, Vec<String>) {
    let mut reasons = Vec::new();
    let mut score: u32 = 0;
    score += s.failed_runs.min(5) * 12;
    score += s.reverts.min(3) * 20;
    if let Some(est) = s.estimate_minutes.filter(|e| *e > 0) {
        let ratio_pct = s.elapsed_minutes.saturating_mul(100) / est;
        if ratio_pct > 100 {
            score += ((ratio_pct - 100) / 5).min(40);
        }
        if ratio_pct >= 200 {
            reasons.push(format!(
                "{} min against an estimate of {} min",
                s.elapsed_minutes, est
            ));
        }
    }
    if s.failed_runs >= 3 {
        reasons.push(format!("{} failed test runs", s.failed_runs));
    }
    if s.reverts >= 2 {
        reasons.push(format!("{} reverts", s.reverts));
    }
    (u8::try_from(score.min(100)).unwrap_or(100), reasons)
}

/// "Suddenly complex" (DES §5.4): the reasons to pause, empty when none holds. Rigor growth inside
/// the run's repository is NOT one: the checkpoint raises rigor and the plan gains the phases the
/// new band requires (the escalation is a `rigorRescored` row, not a power pause). A rise INTO
/// the high-risk band is still the plan gate's to approve (`plan_gate::approval`,
/// `IntoHighRisk`), not this pause. Only a spread into another repository, a destructive change,
/// a sensitive new dependency or struggle pauses here.
pub fn sudden_complexity(
    destructive_new: bool,
    spread_new: bool,
    sensitive_new_dependency: bool,
    struggle_reasons: &[String],
) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    if destructive_new {
        out.push(("destructive", "a destructive change appeared".into()));
    }
    if spread_new {
        out.push(("spread", "the change spread into another product".into()));
    }
    if sensitive_new_dependency {
        out.push((
            "sensitive_dependency",
            "a new dependency in a sensitive area".into(),
        ));
    }
    if !struggle_reasons.is_empty() {
        out.push((
            "struggle",
            format!("struggling: {}", struggle_reasons.join("; ")),
        ));
    }
    out
}

/// The final checkpoint's evidence-based lowering (operator ruling 2026-10-29): one band below
/// `current`, only when the diff's own rigor is lower, there is no struggle and no plan gap, and
/// never below the floors. `Err` names what held it (the capping floors).
pub fn lowering(
    current: Rigor,
    actual: Rigor,
    struggle: u8,
    plan_gaps: &[String],
    floors: &[RigorFloor],
) -> Result<Option<Rigor>, Vec<RigorFloor>> {
    if actual >= current || struggle >= 25 || !plan_gaps.is_empty() {
        return Ok(None);
    }
    let Some(down) = current.down() else {
        return Ok(None);
    };
    let capping: Vec<RigorFloor> = floors.iter().filter(|f| f.rigor > down).cloned().collect();
    if capping.is_empty() {
        Ok(Some(down))
    } else {
        Err(capping)
    }
}

// ── Engine plumbing shared by the actor and the worker ───────────────────────────────────────────

/// One queued operator message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedMessage {
    /// `all` or a cli key.
    pub target: String,
    pub message: String,
    /// (core#1486, ledger 2026-11-16 10:48Z) The unit that was EXECUTING when the message was
    /// queued: it is that unit's, heard by its next turn or its next dispatch, never by another
    /// unit's (a steer sent to a QE step was delivered to the builder after it). (core#1979) A
    /// broadcast sent while that unit is mid-turn (it can no longer hear one) is scoped instead to
    /// the next unit that reads operator messages. `None` = queued between units: the next unit
    /// hears it.
    pub for_ord: Option<u32>,
}

fn queue() -> &'static Mutex<HashMap<String, Vec<QueuedMessage>>> {
    static Q: OnceLock<Mutex<HashMap<String, Vec<QueuedMessage>>>> = OnceLock::new();
    Q.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Queue an operator message for the run's next turn or unit (the headless carrier has no live
/// process to write into: C5 removed the ACP inject queue, and before this the engine dropped a
/// broadcast with a log line while answering the inject OK).
pub fn queue_operator_message(run_id: &str, target: &str, message: &str, for_ord: Option<u32>) {
    queue()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .entry(run_id.to_string())
        .or_default()
        .push(QueuedMessage {
            target: target.to_string(),
            message: message.to_string(),
            for_ord,
        });
}

/// Take every message queued for `run_id` that `cli`, running unit `ord`, should hear: addressed
/// to `all` or its own key, and queued for this unit or between units ([`QueuedMessage::for_ord`]).
pub fn take_operator_messages(run_id: &str, cli: &str, ord: u32) -> Vec<QueuedMessage> {
    let mut g = queue().lock().unwrap_or_else(|p| p.into_inner());
    let Some(list) = g.get_mut(run_id) else {
        return Vec::new();
    };
    let (take, keep): (Vec<_>, Vec<_>) = list.drain(..).partition(|m| {
        (m.target == "all" || m.target == cli) && m.for_ord.is_none_or(|o| o == ord)
    });
    *list = keep;
    if list.is_empty() {
        g.remove(run_id);
    }
    take
}

fn full_suites() -> &'static Mutex<std::collections::HashSet<String>> {
    static F: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();
    F.get_or_init(|| Mutex::new(std::collections::HashSet::new()))
}

/// The actor says whether `run_id`'s hand-off runs the full suite (its rigor is high or above):
/// the verify floor then runs the repo's full `test` set, not its declared `test_targeted`.
pub fn set_full_suite(run_id: &str, full: bool) {
    let mut g = full_suites().lock().unwrap_or_else(|p| p.into_inner());
    if full {
        g.insert(run_id.to_string());
    } else {
        g.remove(run_id);
    }
}

/// Whether `run_id`'s verify floor must run the full suite (power mode at high rigor).
pub fn full_suite_required(run_id: &str) -> bool {
    full_suites()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .contains(run_id)
}

/// (core#1979) Drop every operator message still queued for `run_id`: the run ended, and none may
/// reach a later run that reuses its id.
pub fn forget_messages(run_id: &str) {
    queue()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(run_id);
}

/// Drop a finished run's queue.
pub fn forget_run(run_id: &str) {
    forget_messages(run_id);
    // A worker waiting at a pause of an ended run stops waiting.
    answer_pause(run_id, PauseDecision::Stop);
    set_full_suite(run_id, false);
    noting()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .retain(|(r, _, _), _| r != run_id);
    crate::tool_activity::forget_run(run_id);
}

fn actors() -> &'static Mutex<HashMap<uuid::Uuid, std::sync::mpsc::Sender<crate::command::Command>>>
{
    static A: OnceLock<
        Mutex<HashMap<uuid::Uuid, std::sync::mpsc::Sender<crate::command::Command>>>,
    > = OnceLock::new();
    A.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The actor registers its command channel under its process generation, so a worker thread
/// (which holds only its `StepInput`) can reach it for a checkpoint.
pub(crate) fn register_actor(
    gen: uuid::Uuid,
    tx: std::sync::mpsc::Sender<crate::command::Command>,
) {
    actors()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(gen, tx);
}

pub(crate) fn unregister_actor(gen: uuid::Uuid) {
    actors()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&gen);
}

pub(crate) fn actor_tx(
    gen: Option<uuid::Uuid>,
) -> Option<std::sync::mpsc::Sender<crate::command::Command>> {
    let gen = gen?;
    actors()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&gen)
        .cloned()
}

/// A dispatched build unit armed as the orchestrator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildArm {
    /// The unit's task as planned, without the brief (restated in continuation prompts).
    pub task: String,
    pub cli: String,
    pub round: u32,
    /// The run's base commit: every checkpoint measures the WHOLE change from it (a rework round's
    /// own small diff must never read as "the change got easier").
    pub base: Option<String>,
    /// The person's voice block (core#1216), restated on every later turn.
    pub voice: Option<String>,
    /// (core#1486) The notes this attempt was sent with — the operator's retry or send-back note
    /// and the review findings it came back with ([`attempt_notes`]): restated on every turn, ahead
    /// of the task (whose tail the continuation clips), so no later turn of the session loses them.
    pub notes: Vec<String>,
}

/// The longest note a turn restates.
const NOTE_MAX: usize = 20_000;

/// (core#1486) The notes a build attempt was sent with: the latest round's operator notes (`amend`
/// rulings of the unit's last attempt, oldest first) and, on a send-back, the findings it carries
/// (`rework_amendment`). Empty for a first attempt.
pub fn attempt_notes(unit: &crate::domain::WorkUnit) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if unit.rework_of.is_some() {
        if let Some(a) = unit
            .rework_amendment
            .as_deref()
            .filter(|a| !a.trim().is_empty())
        {
            out.push(format!(
                "Sent back to you with: {}",
                clip(a.trim(), NOTE_MAX)
            ));
        }
    }
    // (codex r1) The notes for THIS dispatch: amendments recorded against the attempt it re-runs,
    // or, for a first dispatch, a pre-dispatch (plan-gate) amendment. A later retry with no new
    // note restates none.
    // (codex r2) The dispatch stamps `last_attempt` with the attempt it mints before the build is
    // armed, so the attempt this one re-runs is the one before it.
    let this_round = |r: &crate::domain::OperatorRuling| match unit.last_attempt {
        Some(a) if a > 0 => r.attempt == a - 1,
        _ => r.attempt == 0,
    };
    for r in unit
        .operator_rulings
        .iter()
        .filter(|r| r.action == "amend" && this_round(r))
    {
        let note = format!("The operator's note: {}", clip(r.text.trim(), NOTE_MAX));
        if !out.contains(&note) {
            out.push(note);
        }
    }
    out
}

/// (core#1486, codex r1) The unit's task without the operator-amendment segments `amend_unit`
/// appended to it (` (operator amendment: <text>)`, exact text from its rulings): the continuation
/// restates the task as authored plus this attempt's [`attempt_notes`], never older rounds' notes.
pub fn authored_task(unit: &crate::domain::WorkUnit) -> String {
    // Strip appended history only; note text can itself contain another segment (core#1520).
    let segments: Vec<String> = unit
        .operator_rulings
        .iter()
        .filter(|r| r.action == "amend")
        .map(|r| format!(" (operator amendment: {})", r.text))
        .collect();
    let strip = |text: &str| {
        let mut task = text.to_string();
        while let Some(segment) = segments
            .iter()
            .filter(|s| task.ends_with(s.as_str()))
            .max_by_key(|s| s.len())
        {
            task.truncate(task.len() - segment.len());
        }
        task
    };
    // Notes given after the last send-back, then the send-back's marker (`apply_rework_marker`
    // keeps it as the last segment it writes): the notes before it are stripped under it, and the
    // marker stays (core#1520, coord r1 on #1710).
    let task = strip(&unit.description);
    match task.rfind(crate::actor::REWORK_MARKER_PREFIX) {
        Some(ix) => format!("{}{}", strip(&task[..ix]), &task[ix..]),
        None => task,
    }
}

/// (core#1486) The block every turn of the attempt carries for its [`attempt_notes`].
pub fn notes_block(notes: &[String]) -> String {
    if notes.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\n\nNotes for this attempt (act on them; where they differ from the task, they win):\n",
    );
    for n in notes {
        out.push_str(&format!("- {}\n", n.replace('\n', " ")));
    }
    out
}

/// Armed builds by `(run, ord, attempt)`.
type ArmedBuilds = Mutex<HashMap<(String, u32, u32), BuildArm>>;

fn armed() -> &'static ArmedBuilds {
    static A: OnceLock<ArmedBuilds> = OnceLock::new();
    A.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Arm `(run, ord, attempt)` as a multi-turn orchestrator build (the actor, at dispatch).
pub fn arm_build(run_id: &str, ord: u32, attempt: u32, arm: BuildArm) {
    let mut g = armed().lock().unwrap_or_else(|p| p.into_inner());
    g.retain(|(r, o, _), _| !(r == run_id && *o == ord));
    g.insert((run_id.to_string(), ord, attempt), arm);
}

/// The worker's read: is this attempt an armed orchestrator build? (Taken: one worker runs it.)
pub fn take_armed_build(run_id: &str, ord: u32, attempt: u32) -> Option<BuildArm> {
    armed()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&(run_id.to_string(), ord, attempt))
}

/// The operator's answer to a checkpoint pause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseDecision {
    /// Continue at high rigor (a raise to at least high, an operator floor).
    ContinueHigh,
    /// Continue as is (with the answer's note, if any, as the next turn's steer).
    Continue,
    /// Switch to phased: the build ends at this turn; later hand-off failures ask the operator.
    SwitchPhased,
    /// Stop: the caller cancels the run.
    Stop,
}

impl PauseDecision {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "continue_high" => Some(Self::ContinueHigh),
            "continue" => Some(Self::Continue),
            "switch_phased" => Some(Self::SwitchPhased),
            "stop" => Some(Self::Stop),
            _ => None,
        }
    }
}

fn pauses() -> &'static Mutex<HashMap<String, Option<PauseDecision>>> {
    static P: OnceLock<Mutex<HashMap<String, Option<PauseDecision>>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The actor opened a pause on `run_id`: the worker waits for its answer. This map is only the
/// wake-up for a worker that is waiting in THIS process; the pause itself is the run's persisted
/// `power.pause`, which outlives a restart and holds the run until it is answered (core#1581).
pub fn open_pause(run_id: &str) {
    pauses()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(run_id.to_string(), None);
}

/// Wake the worker waiting on an open pause (no-op when none waits: after a restart, the actor
/// releases the held run itself).
pub fn answer_pause(run_id: &str, decision: PauseDecision) {
    if let Some(slot) = pauses()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get_mut(run_id)
    {
        *slot = Some(decision);
    }
}

/// The worker's poll: `Some(decision)` once answered (and the pause is closed).
pub fn take_pause_answer(run_id: &str) -> Option<PauseDecision> {
    let mut g = pauses().lock().unwrap_or_else(|p| p.into_inner());
    match g.get(run_id) {
        Some(Some(d)) => {
            let d = *d;
            g.remove(run_id);
            Some(d)
        }
        _ => None,
    }
}

/// What a worker measured at a checkpoint (sent to the actor, which scores it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointReport {
    /// `commit` | `turn` | `timer` | `pre_handoff`.
    pub trigger: String,
    pub turn: u32,
    pub head: Option<String>,
    pub tree: Option<String>,
    pub paths: Vec<String>,
    pub lines: u32,
    pub new_dependencies: u32,
    pub reverts: u32,
    pub failed_runs: u32,
    pub summary: String,
    /// (core#1709) At the hand-off (`pre_handoff`) only: the run's diff from its base to the
    /// worktree's whole content, read by the worker exactly as the QE decision reads it
    /// ([`handoff_diff`]), or why it could not be. The actor scores it against the run's graph.
    pub(crate) handoff_diff: Option<Result<crate::review_scale::ChangeSignals, String>>,
}

// ── The worker's turn loop ───────────────────────────────────────────────────────────────────────

fn git(wd: &std::path::Path, args: &[&str]) -> Option<String> {
    use wicked_apps_core::HardenedCommand;
    let out = std::process::Command::new("git")
        .hardened()
        .arg("-C")
        .arg(wd)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Directories whose UNTRACKED files are never a run's product, at any depth: a seat's or tool's
/// scratch (core#1573: a CLI's task output under `tmp/`). The same names as delivery's own
/// classifier (crew `packages/crew/src/core/deliver-exclusions.ts`: `SCRATCH_DIRS` then
/// `TOOL_ARTIFACT_DIRS`), so the checkpoint scores what delivery would ship.
pub const UNTRACKED_SCRATCH_DIRS: [&str; 12] = [
    "tmp",
    ".tmp",
    "scratch",
    ".cache",
    "coverage",
    ".vitest",
    "playwright-report",
    "test-results",
    "node_modules",
    ".nyc_output",
    "__pycache__",
    ".pytest_cache",
];

/// An untracked path under one of [`UNTRACKED_SCRATCH_DIRS`] (any directory component).
fn untracked_scratch(path: &str) -> bool {
    let dirs: Vec<&str> = path.split('/').collect();
    dirs[..dirs.len().saturating_sub(1)]
        .iter()
        .any(|d| UNTRACKED_SCRATCH_DIRS.contains(d))
}

/// Measure the build's diff since `start` (the HEAD its first turn started from): committed and
/// uncommitted changes, new untracked files (not scratch: [`UNTRACKED_SCRATCH_DIRS`]), reverts
/// among the build's commits.
pub fn measure(
    wd: &std::path::Path,
    start: Option<&str>,
    trigger: &str,
    turn: u32,
    failed_runs: u32,
    summary: &str,
) -> CheckpointReport {
    let head = git(wd, &["rev-parse", "--short", "HEAD"]);
    let tree = git(wd, &["rev-parse", "HEAD^{tree}"]);
    let mut paths: Vec<String> = Vec::new();
    let mut lines: u32 = 0;
    if let Some(base) = start {
        if let Some(numstat) = git(wd, &["diff", "--numstat", "--no-renames", base]) {
            for l in numstat.lines() {
                let mut it = l.split('\t');
                let add = it.next().and_then(|n| n.parse::<u32>().ok()).unwrap_or(0);
                let del = it.next().and_then(|n| n.parse::<u32>().ok()).unwrap_or(0);
                if let Some(p) = it.next() {
                    lines = lines.saturating_add(add).saturating_add(del);
                    paths.push(p.to_string());
                }
            }
        }
    }
    // `-z`: raw NUL-delimited names, so a quoted one (`"tmp/\303\251.output"` under the default
    // `core.quotePath`) is read as its real path and the scratch check sees `tmp`.
    if let Some(untracked) = git(wd, &["ls-files", "-z", "--others", "--exclude-standard"]) {
        for p in untracked
            .split('\0')
            .filter(|p| !p.is_empty() && !untracked_scratch(p))
        {
            if !paths.iter().any(|x| x == p) {
                paths.push(p.to_string());
            }
        }
    }
    let reverts = start
        .and_then(|b| git(wd, &["log", "--format=%s", &format!("{b}..HEAD")]))
        .map(|log| log.lines().filter(|l| l.starts_with("Revert")).count())
        .unwrap_or(0);
    let manifests = [
        "package.json",
        "Cargo.toml",
        "go.mod",
        "pyproject.toml",
        "requirements.txt",
    ];
    let new_dependencies = paths
        .iter()
        .filter(|p| manifests.iter().any(|m| p.ends_with(m)))
        .count();
    CheckpointReport {
        trigger: trigger.to_string(),
        turn,
        head,
        tree,
        paths,
        lines,
        new_dependencies: u32::try_from(new_dependencies).unwrap_or(u32::MAX),
        reverts: u32::try_from(reverts).unwrap_or(u32::MAX),
        failed_runs,
        summary: summary.to_string(),
        handoff_diff: None,
    }
}

/// (core#1709) The hand-off checkpoint's diff ([`CheckpointReport::handoff_diff`]), read on the
/// worker thread: the worktree `wd` as a tree through the unit's pinned git dir (STRICT: a path
/// left out or a subtree git could not read is an error, never a smaller diff), then the run's
/// diff from `base` to it with the touched paths' history and whole files
/// ([`crate::qe_acceptance::diff_signals`], the QE decision's own reader). `Err` says why not.
pub(crate) fn handoff_diff(
    wd: &std::path::Path,
    unit: &crate::domain::WorkUnit,
    base: Option<&str>,
) -> Result<crate::review_scale::ChangeSignals, String> {
    let git_dir = unit
        .worktree_baseline
        .as_ref()
        .and_then(|b| b.git_dir.as_deref())
        .map(std::path::PathBuf::from)
        .ok_or("the build has no pinned repository to read its change through")?;
    let base = base.ok_or("the run's base commit is unknown")?;
    let tree = crate::worktree_guard::snapshot_through_strict(wd, &git_dir)
        .map_err(|e| format!("the hand-off's worktree could not be read whole ({e:#})"))?
        .tree;
    crate::qe_acceptance::diff_signals(wd, &git_dir, base, &tree)
}

/// The worktree's per-file +/- against `base` (committed and not), for activity rows.
fn numstat(wd: &std::path::Path, base: &str) -> HashMap<String, (u32, u32)> {
    let mut out = HashMap::new();
    if let Some(n) = git(wd, &["diff", "--numstat", "--no-renames", base]) {
        for l in n.lines() {
            let mut it = l.split('\t');
            let add = it.next().and_then(|n| n.parse::<u32>().ok()).unwrap_or(0);
            let del = it.next().and_then(|n| n.parse::<u32>().ok()).unwrap_or(0);
            if let Some(p) = it.next() {
                out.insert(p.to_string(), (add, del));
            }
        }
    }
    out
}

/// Reads the orchestrator's worktree activity between looks: files whose +/- changed, and new
/// commits. One per build; the watcher and the turn end share it.
pub struct ActivityReader {
    base: Option<String>,
    seen_files: HashMap<String, (u32, u32)>,
    seen_head: Option<String>,
}

impl ActivityReader {
    pub fn new(wd: &std::path::Path, base: Option<String>) -> Self {
        let seen_files = base.as_deref().map(|b| numstat(wd, b)).unwrap_or_default();
        Self {
            seen_head: git(wd, &["rev-parse", "HEAD"]),
            base,
            seen_files,
        }
    }

    /// The activity since the last look, as `PowerActivity` events (at most 20 edits per look).
    pub fn look(
        &mut self,
        wd: &std::path::Path,
        run_id: &str,
        ord: u32,
        turn: u32,
    ) -> Vec<crate::event::CoreEvent> {
        let now = crate::interaction::now_millis();
        let mut out = Vec::new();
        let head = git(wd, &["rev-parse", "HEAD"]);
        if head != self.seen_head {
            let range = match &self.seen_head {
                Some(h) => format!("{h}..HEAD"),
                None => "HEAD".to_string(),
            };
            if let Some(log) = git(
                wd,
                &["log", "--reverse", "--format=%h%x09%s", "-n", "20", &range],
            ) {
                for line in log.lines() {
                    let (sha, subject) = line.split_once('\t').unwrap_or((line, ""));
                    let (added, removed) = git(wd, &["show", "--numstat", "--format=", sha])
                        .map(|n| {
                            n.lines().fold((0u32, 0u32), |(a, d), l| {
                                let mut it = l.split('\t');
                                (
                                    a + it.next().and_then(|x| x.parse::<u32>().ok()).unwrap_or(0),
                                    d + it.next().and_then(|x| x.parse::<u32>().ok()).unwrap_or(0),
                                )
                            })
                        })
                        .unwrap_or((0, 0));
                    out.push(crate::event::CoreEvent::PowerActivity {
                        session: run_id.to_string(),
                        ord,
                        turn,
                        at: now,
                        kind: "commit".into(),
                        path: None,
                        added: Some(added),
                        removed: Some(removed),
                        sha: Some(sha.to_string()),
                        subject: Some(clip(subject, 200)),
                    });
                }
            }
            self.seen_head = head;
        }
        if let Some(base) = self.base.clone() {
            let now_files = numstat(wd, &base);
            let mut changed: Vec<(&String, &(u32, u32))> = now_files
                .iter()
                .filter(|(p, v)| self.seen_files.get(*p) != Some(*v))
                .collect();
            changed.sort();
            for (p, (a, d)) in changed.into_iter().take(20) {
                out.push(crate::event::CoreEvent::PowerActivity {
                    session: run_id.to_string(),
                    ord,
                    turn,
                    at: now,
                    kind: "edit".into(),
                    path: Some(p.clone()),
                    added: Some(*a),
                    removed: Some(*d),
                    sha: None,
                    subject: None,
                });
            }
            self.seen_files = now_files;
        }
        out
    }
}

fn send_checkpoint(
    tx: &std::sync::mpsc::Sender<crate::command::Command>,
    input: &crate::workflow::StepInput,
    report: CheckpointReport,
    wait: bool,
) -> Option<CheckpointAnswer> {
    let (reply, rx) = std::sync::mpsc::channel();
    tx.send(crate::command::Command::PowerCheckpoint {
        run_id: input.run_id.clone(),
        ord: input.unit.ord,
        attempt: input.attempt,
        report,
        reply: wait.then_some(reply),
    })
    .ok()?;
    if !wait {
        return None;
    }
    rx.recv_timeout(std::time::Duration::from_secs(120)).ok()
}

fn turn_event(
    tx: &std::sync::mpsc::Sender<crate::command::Command>,
    event: crate::event::CoreEvent,
    in_turn: bool,
) {
    let _ = tx.send(crate::command::Command::PowerTurn {
        event: Box::new(event),
        in_turn,
    });
}

fn max_turns() -> u32 {
    std::env::var(MAX_TURNS_ENV)
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|n| *n >= 1)
        .unwrap_or(MAX_TURNS_DEFAULT)
}

fn timer_secs() -> u64 {
    std::env::var(TIMER_SECS_ENV)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|n| *n >= 60)
        .unwrap_or(TIMER_SECS_DEFAULT)
}

/// Wait at a checkpoint pause for its answer, saying so every minute (the stall watchdog reads the
/// output as liveness). A shut-down engine (its generation unregistered) or a superseded attempt
/// (the actor answers `Stop` on a reassign or an ended run) ends the wait.
fn wait_for_pause(
    run_id: &str,
    gen: Option<uuid::Uuid>,
    emit: &crate::workflow::DeltaSink,
) -> PauseDecision {
    let mut waited = std::time::Duration::ZERO;
    loop {
        if let Some(d) = take_pause_answer(run_id) {
            return d;
        }
        if actor_tx(gen).is_none() {
            return PauseDecision::Stop;
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
        waited += std::time::Duration::from_secs(2);
        if waited.as_secs().is_multiple_of(60) {
            emit("[power mode] still paused, waiting for the operator\n");
        }
    }
}

/// Run a power build: turns of the same seat session until the orchestrator hands off, with a
/// checkpoint at every turn end (and, during a turn, at every new commit and every
/// [`TIMER_SECS_DEFAULT`]). Returns ONE step output for the hand-off: every turn's files, tools
/// and usage, the last turn's text with the earlier turns' checkpoint lines above it, and the
/// last turn's status. With no actor to reach (no generation registered) it is one plain turn.
pub fn orchestrate(
    runner: &std::sync::Arc<dyn crate::workflow::StepRunner>,
    input: &crate::workflow::StepInput,
    emit: &crate::workflow::DeltaSink,
    arm: BuildArm,
) -> crate::workflow::StepOutput {
    use crate::workflow::{StepOutput, StepStatus};
    let Some(tx) = actor_tx(input.process_gen) else {
        return runner.run_unit_streaming(input, emit);
    };
    let wd = input.workdir.clone();
    // Measured from the run's base (falling back to where this build started).
    let start = arm
        .base
        .clone()
        .or_else(|| wd.as_deref().and_then(|w| git(w, &["rev-parse", "HEAD"])));
    let max = max_turns();
    let resumable = crate::container_floor::container_mode();
    let activity = wd
        .as_deref()
        .map(|w| std::sync::Arc::new(Mutex::new(ActivityReader::new(w, start.clone()))));
    let mut turn: u32 = 1;
    let mut turn_input = input.clone();
    let mut summaries: Vec<String> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    let mut tools: Vec<String> = Vec::new();
    let mut usage: Option<crate::workflow::Usage> = None;
    let mut governed = false;
    let mut no_change: Option<(u32, String)> = None;
    let cli = arm.cli.clone();
    loop {
        turn_event(
            &tx,
            crate::event::CoreEvent::PowerTurnStarted {
                session: input.run_id.clone(),
                ord: input.unit.ord,
                attempt: input.attempt,
                turn,
                cli: cli.clone(),
            },
            true,
        );
        // During the turn: a new commit is a checkpoint, and so is every timer tick.
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let watcher = wd.clone().map(|w| {
            let stop = stop.clone();
            let tx = tx.clone();
            let probe = turn_input.clone();
            let start = start.clone();
            let activity = activity.clone();
            std::thread::spawn(move || {
                let mut last_head = git(&w, &["rev-parse", "HEAD"]);
                let mut last_tick = std::time::Instant::now();
                let tick = std::time::Duration::from_secs(timer_secs());
                let poll = std::time::Duration::from_secs(HEAD_POLL_SECS);
                let mut slept = std::time::Duration::ZERO;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    slept += std::time::Duration::from_millis(500);
                    if slept < poll {
                        continue;
                    }
                    slept = std::time::Duration::ZERO;
                    if let Some(a) = &activity {
                        let rows = a.lock().unwrap_or_else(|p| p.into_inner()).look(
                            &w,
                            &probe.run_id,
                            probe.unit.ord,
                            turn,
                        );
                        for ev in rows {
                            let _ = tx.send(crate::command::Command::EmitEvent(ev));
                        }
                    }
                    let head = git(&w, &["rev-parse", "HEAD"]);
                    let trigger = if head != last_head {
                        last_head = head;
                        "commit"
                    } else if last_tick.elapsed() >= tick {
                        "timer"
                    } else {
                        continue;
                    };
                    last_tick = std::time::Instant::now();
                    let failed = crate::tool_activity::failed_tests(
                        &probe.run_id,
                        probe.unit.ord,
                        probe.attempt,
                    );
                    let report = measure(&w, start.as_deref(), trigger, turn, failed, "");
                    let _ = send_checkpoint(&tx, &probe, report, false);
                }
            })
        });
        let out: StepOutput = runner.run_unit_streaming(&turn_input, emit);
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(h) = watcher {
            let _ = h.join();
        }
        // What the turn did since the watcher's last look.
        if let (Some(a), Some(w)) = (&activity, wd.as_deref()) {
            let rows = a.lock().unwrap_or_else(|p| p.into_inner()).look(
                w,
                &input.run_id,
                input.unit.ord,
                turn,
            );
            for ev in rows {
                let _ = tx.send(crate::command::Command::EmitEvent(ev));
            }
        }
        for f in &out.files {
            if !files.contains(f) {
                files.push(f.clone());
            }
        }
        tools.extend(out.tools.iter().cloned());
        governed |= out.governed;
        if let Some(u) = &out.usage {
            let acc = usage.get_or_insert_with(Default::default);
            acc.input_tokens += u.input_tokens;
            acc.output_tokens += u.output_tokens;
            acc.cache_read_tokens += u.cache_read_tokens;
            acc.cache_creation_tokens += u.cache_creation_tokens;
            acc.cost_usd = match (acc.cost_usd, u.cost_usd) {
                (Some(a), Some(b)) => Some(a + b),
                (a, b) => a.or(b),
            };
        }
        // (core#1486, core#1495) A `NO-CHANGE:` line an earlier turn wrote survives the fold; a
        // later turn's field (valid or not) replaces it, so an invalid one withdraws it (codex r2).
        if let Some(field) = crate::actor::no_change_field(&out.output) {
            no_change = field.map(|why| (turn, why));
        }
        let finish = |status: StepStatus, text: &str, summaries: &[String]| StepOutput {
            run_id: input.run_id.clone(),
            unit_ix: input.unit_ix,
            attempt: input.attempt,
            output: folded_output(summaries, text, no_change.as_ref()),
            status,
            usage: usage.clone(),
            files: files.clone(),
            tools: tools.clone(),
            governed,
        };
        let completed = |outcome: &str, summary: Option<String>| {
            turn_event(
                &tx,
                crate::event::CoreEvent::PowerTurnCompleted {
                    session: input.run_id.clone(),
                    ord: input.unit.ord,
                    attempt: input.attempt,
                    turn,
                    cli: cli.clone(),
                    outcome: outcome.to_string(),
                    summary,
                },
                false,
            )
        };
        if out.status != StepStatus::Ok {
            completed("failed", None);
            return finish(out.status, &out.output, &summaries);
        }
        let end = turn_end(&out.output);
        let (handoff, summary) = match &end {
            TurnEnd::Handoff(s) => (true, s.clone()),
            TurnEnd::Checkpoint(s) => (false, s.clone()),
            // Missing protocol must not buy another full turn (core#1178).
            TurnEnd::Unmarked => (
                true,
                "the turn ended with no CHECKPOINT or HANDOFF line; \
                 the engine read it as the hand-off"
                    .to_string(),
            ),
        };
        let last = turn >= max;
        let trigger = if handoff || last {
            "pre_handoff"
        } else {
            "turn"
        };
        let answer = wd
            .as_deref()
            .map(|w| {
                let failed = crate::tool_activity::failed_tests(
                    &input.run_id,
                    input.unit.ord,
                    input.attempt,
                );
                let mut r = measure(w, start.as_deref(), trigger, turn, failed, &summary);
                if trigger == "pre_handoff" {
                    r.handoff_diff =
                        Some(handoff_diff(w, &input.unit, input.base_commit.as_deref()));
                }
                r
            })
            .and_then(|r| send_checkpoint(&tx, &turn_input, r, true))
            .unwrap_or_default();
        let mut answer = answer;
        let final_turn = handoff || last;
        if answer.pause.is_some() {
            completed("paused", Some(summary.clone()));
            emit(
                "\n[power mode] paused at a checkpoint: waiting for the operator (split, switch \
                 to phased, continue at high rigor, or stop)\n",
            );
            let decision = wait_for_pause(&input.run_id, input.process_gen, emit);
            match decision {
                PauseDecision::Stop => {
                    return finish(StepStatus::Cancelled, &out.output, &summaries);
                }
                // A pause at the final checkpoint: once answered, the build hands off.
                _ if final_turn => {
                    return finish(StepStatus::Ok, &out.output, &summaries);
                }
                _ => {}
            }
            match decision {
                PauseDecision::Stop => {
                    return finish(StepStatus::Cancelled, &out.output, &summaries);
                }
                PauseDecision::SwitchPhased => {
                    return finish(StepStatus::Ok, &out.output, &summaries);
                }
                PauseDecision::ContinueHigh => {
                    answer.note = Some(
                        "The operator chose to continue at high rigor: hand-off runs the full \
                         suite."
                            .into(),
                    );
                }
                PauseDecision::Continue => {}
            }
        } else if final_turn {
            completed(if handoff { "handoff" } else { "cap" }, Some(summary));
            return finish(StepStatus::Ok, &out.output, &summaries);
        } else {
            completed("checkpoint", Some(summary.clone()));
        }
        if answer.stop {
            // Switched off: the rest of the run is phased; this build hands off as it stands.
            return finish(StepStatus::Ok, &out.output, &summaries);
        }
        let taken = take_operator_messages(&input.run_id, &cli, input.unit.ord);
        for m in &taken {
            let _ = tx.send(crate::command::Command::EmitEvent(
                crate::event::CoreEvent::WorkerMessageInjected {
                    session: input.run_id.clone(),
                    message: m.message.clone(),
                    target: m.target.clone(),
                },
            ));
        }
        answer.messages = taken.into_iter().map(|m| m.message).collect();
        summaries.push(format!(
            "turn {turn}: {}",
            if summary.is_empty() {
                "(no checkpoint line)"
            } else {
                summary.as_str()
            }
        ));
        turn += 1;
        turn_input = input.clone();
        turn_input.prior_outputs = Vec::new();
        turn_input.unit.description = continuation_prompt(
            &arm.task,
            turn,
            max,
            &answer,
            &summary,
            !resumable,
            arm.voice.as_deref(),
            &arm.notes,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (core#1486) The attempt's retry and send-back notes ride every later turn AHEAD of the task,
    /// which the continuation clips at 4,000 characters: a note appended to a long description's
    /// tail (where `amend_unit` puts it) is never lost to the clip (crew#1547's revise: three
    /// retries whose notes never reached the seat).
    #[test]
    fn the_attempts_notes_ride_every_later_turn_ahead_of_the_clipped_task() {
        let mut u = crate::domain::WorkUnit::pending("r:fix", "r", 2, "fix");
        let long = format!(
            "{} (operator amendment: CITE src/lib.rs:42)",
            "x".repeat(5000)
        );
        u.description = long.clone();
        u.rework_of = Some(4);
        u.rework_amendment = Some("ITEM 2 FAIL: the guard is missing (src/lib.rs:42)".into());
        u.operator_rulings.push(crate::domain::OperatorRuling {
            action: "amend".into(),
            text: "an older round's note".into(),
            attempt: 0,
            at: 1,
        });
        u.operator_rulings.push(crate::domain::OperatorRuling {
            action: "amend".into(),
            text: "CITE src/lib.rs:42 and end with the NO-CHANGE line".into(),
            attempt: 1,
            at: 2,
        });
        // At arm time the dispatch has stamped the attempt it mints (2): it re-runs attempt 1.
        u.last_attempt = Some(2);
        let notes = attempt_notes(&u);
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].contains("ITEM 2 FAIL") && notes[1].contains("CITE src/lib.rs:42"));
        assert!(
            !notes.iter().any(|n| n.contains("older round")),
            "the latest round only"
        );
        let a = CheckpointAnswer::default();
        let p = continuation_prompt(&long, 2, 5, &a, "checked", false, None, &notes);
        let at = p.find("Notes for this attempt").expect("the notes block");
        assert!(
            at < p.find("The change, for reference").unwrap(),
            "ahead of the task"
        );
        assert!(
            p.contains("CITE src/lib.rs:42 and end with the NO-CHANGE line"),
            "{p}"
        );
        let none = continuation_prompt(&long, 2, 5, &a, "checked", false, None, &[]);
        assert!(
            !none.contains("CITE src/lib.rs:42 and end"),
            "the clip drops the tail without it"
        );
        assert!(notes_block(&[]).is_empty());
        // (codex r1) A later retry with no new note restates no older one, and the restated task
        // drops every amendment segment (the notes block carries this round's).
        let mut later = u.clone();
        later.last_attempt = Some(3);
        later.rework_of = None;
        assert!(attempt_notes(&later).is_empty());
        let mut amended = crate::domain::WorkUnit::pending("r:fix", "r", 2, "do the fix");
        amended.description = "do the fix (operator amendment: old note)".into();
        amended
            .operator_rulings
            .push(crate::domain::OperatorRuling {
                action: "amend".into(),
                text: "old note".into(),
                attempt: 0,
                at: 1,
            });
        assert_eq!(authored_task(&amended), "do the fix");
        assert!(
            p.contains("write the line `NO-CHANGE: <why>` before your"),
            "{p}"
        );
    }

    /// (core#1486, core#1495) A `NO-CHANGE:` line an earlier turn wrote survives the fold that keeps
    /// only the final turn's text, so the code-evidence floor reads it; a final turn that wrote its
    /// own keeps its own, and a single-turn build is its turn's text.
    #[test]
    fn an_earlier_turns_no_change_line_survives_the_fold() {
        let summaries = vec!["turn 1: (no checkpoint line)".to_string()];
        let out = folded_output(
            &summaries,
            "HANDOFF: verified the existing fix",
            Some(&(1, "the fix is already on main".to_string())),
        );
        assert_eq!(
            crate::actor::no_change_line(&out).as_deref(),
            Some("the fix is already on main (written in turn 1)")
        );
        let own = folded_output(
            &summaries,
            "NO-CHANGE: still nothing to do\nHANDOFF: done",
            Some(&(1, "earlier".to_string())),
        );
        assert_eq!(
            crate::actor::no_change_line(&own).as_deref(),
            Some("still nothing to do")
        );
        assert_eq!(folded_output(&[], "only turn", None), "only turn");
        let b = orchestrator_brief(Some(Rigor::Standard), None, 1, None);
        assert!(
            b.contains("write the line `NO-CHANGE: <why>` before that line"),
            "{b}"
        );
    }

    /// (power-speed) The orchestrator is told the hand-off runs the repository's checks itself, so
    /// it runs the tests covering its change and not the whole suite (rig run b6f7968b spent its
    /// second turn, 10 min, on a full suite the hand-off then ran again).
    #[test]
    fn the_brief_says_the_hand_off_runs_the_suite_so_the_orchestrator_does_not() {
        let b = orchestrator_brief(Some(Rigor::Standard), None, 1, None);
        assert!(
            b.contains("do not run the repository's whole suite here"),
            "{b}"
        );
        assert!(b.contains("the tests that cover it pass"), "{b}");
    }

    /// (memory-seats) The orchestrator is told to propose what bit as a memory, through the floor's
    /// A7 path, before each turn-end line: rig runs e0ba4073 and 56691495 loaded the floor in power
    /// mode, fixed a test script that fails on Node 22, and proposed nothing because the brief never
    /// named the rule. Every later turn restates it (a restarted session never read the brief), and
    /// the turn-end line stays the last thing the orchestrator is asked to write.
    #[test]
    fn the_brief_and_every_later_turn_ask_for_witnessed_memories_before_the_turn_end_line() {
        let shim =
            "\"$WICKED_GARDEN_ROOT/scripts/wicked-garden\" run scripts/mem/estate_memory.py \
                    --readonly propose '";
        for word in [
            "Before each `CHECKPOINT:` or `HANDOFF:` line, follow rule A7",
            "wicked-garden-governed-worker",
            "a command that failed because of the toolchain",
            "and what made it pass",
            "a ruling the operator gave",
            shim,
            "under your seat",
            "Propose each learning once, at most three in this whole session",
            "what the code does and what you changed are not memories",
        ] {
            assert!(
                MEMORY_DIRECTIVE.contains(word),
                "{word}: {MEMORY_DIRECTIVE}"
            );
        }
        assert!(
            !MEMORY_DIRECTIVE.contains("provenance"),
            "never asks the seat to pass provenance"
        );
        let b = orchestrator_brief(Some(Rigor::Standard), None, 1, Some(VOICE));
        let directive = b
            .find(MEMORY_DIRECTIVE)
            .expect("the brief carries the memory rule");
        assert!(
            b.find(DECISION_PREFIX).unwrap() < directive
                && directive < b.find(VOICE_GOVERNANCE).unwrap(),
            "after the working-note lines, before the voice: {b}"
        );
        let a = CheckpointAnswer::default();
        for restarted in [false, true] {
            let p = continuation_prompt("fix it", 2, 5, &a, "did x", restarted, None, &[]);
            assert!(p.contains(MEMORY_DIRECTIVE), "{p}");
            assert!(
                p.find(CHECKPOINT_PREFIX).unwrap() < p.find(MEMORY_DIRECTIVE).unwrap(),
                "{p}"
            );
        }
        let last = continuation_prompt("fix it", 5, 5, &a, "did x", false, None, &[]);
        assert!(
            last.contains("LAST turn") && last.contains(MEMORY_DIRECTIVE),
            "{last}"
        );
    }

    const VOICE: &str = "## Voice\n\n- Your name with the person is \"Rook\".\n- Keep it short.\n";

    /// (core#1216) The person's voice rides the orchestrator's brief LAST, behind the governance
    /// line that says it shapes tone and habits only, never rigor, gates, checks or permissions.
    #[test]
    fn the_brief_carries_the_voice_last_behind_its_governance_line() {
        let b = orchestrator_brief(Some(Rigor::High), None, 2, Some(VOICE));
        let gov = b.find(VOICE_GOVERNANCE).expect("the governance line");
        let block = b.find("## Voice").expect("the voice block");
        assert!(gov < block, "governance first: {b}");
        assert!(
            b.trim_end().ends_with("- Keep it short."),
            "the voice is the last thing the orchestrator reads: {b}"
        );
        assert!(
            b.find("hand-off round 2").unwrap() < gov,
            "the engine's own brief (rigor, rework) comes first: {b}"
        );
        for word in [
            "only your tone and habits",
            "never changes the rigor, the gates, the checks, the reviews, QE, or what you are \
             allowed to do",
            "line formats stay exactly as given above",
            "everything above wins",
        ] {
            assert!(VOICE_GOVERNANCE.contains(word), "{word}");
        }
    }

    /// (core#1216) No personality, no section: the brief is byte-for-byte what it was.
    #[test]
    fn no_voice_means_no_voice_section() {
        let plain = orchestrator_brief(Some(Rigor::Standard), None, 1, None);
        assert!(!plain.contains(VOICE_GOVERNANCE), "{plain}");
        assert_eq!(
            orchestrator_brief(Some(Rigor::Standard), None, 1, Some("  \n ")),
            plain,
            "a blank voice is no voice"
        );
        assert_eq!(voice_section(None), "");
        assert_eq!(launch_voice(Some(" \n")), None);
        assert_eq!(launch_voice(Some(" x \n")).as_deref(), Some("x"));
    }

    /// (core#1216) Every later turn restates the voice, resumed or not: whether the carrier really
    /// resumed the session that read the first brief is not known where the prompt is built.
    #[test]
    fn every_later_turn_restates_the_voice_resumed_or_restarted() {
        let a = CheckpointAnswer::default();
        for restarted in [true, false] {
            let p = continuation_prompt("fix it", 2, 5, &a, "did x", restarted, Some(VOICE), &[]);
            assert!(p.contains(VOICE_GOVERNANCE), "{p}");
            assert!(p.trim_end().ends_with("- Keep it short."), "{p}");
        }
        let none = continuation_prompt("fix it", 2, 5, &a, "did x", true, None, &[]);
        assert!(!none.contains(VOICE_GOVERNANCE), "{none}");
    }

    /// (core#1216) A voice block over the bound refuses the launch rather than being clipped.
    #[test]
    fn an_oversized_voice_is_refused_never_clipped() {
        assert!(validate_voice(None).is_ok());
        assert!(validate_voice(Some(VOICE)).is_ok());
        assert!(validate_voice(Some(&"x".repeat(VOICE_MAX_BYTES))).is_ok());
        let e = validate_voice(Some(&"x".repeat(VOICE_MAX_BYTES + 1))).unwrap_err();
        assert!(e.to_string().contains("at most 4096"), "{e}");
    }

    /// (core#1255) every preset keeps a deliverable-producing step for its evaluator to judge.
    #[test]
    fn power_presets_keep_the_work_the_handoff_evaluates() {
        let work = |s: &crate::plan::PlanStep| {
            !HANDOFF_TYPES.contains(&s.catalog.as_str())
                || crate::catalog::catalog_entry(&s.catalog)
                    .is_some_and(|e| e.role == crate::workflow::PhaseRole::Creator)
        };
        for (name, steps) in crate::catalog::builtin_presets() {
            let plan = crate::plan::PlanSteps {
                steps,
                ..Default::default()
            };
            let launched = launch_plan(&plan);
            if plan.steps.iter().any(work) {
                assert!(
                    launched.steps.iter().any(work),
                    "preset {name} lost its work: {launched:?}"
                );
            }
            match name {
                "test-analysis" => assert!(launched.steps.iter().any(|s| s.id == "analyze")),
                "validate-docs" => assert!(launched.steps.iter().any(|s| s.id == "claims")),
                "docs" | "test-plan" => {
                    assert!(!launched.steps.iter().any(|s| s.catalog == "understand"));
                }
                _ => {}
            }
        }
    }

    /// (core#1520, coord r1 on #1710) a send-back marker after the notes does not shield them: the
    /// notes before the marker and after it are stripped, the marker stays.
    #[test]
    fn authored_task_strips_notes_around_a_send_back_marker() {
        let mut unit = crate::domain::WorkUnit::pending("r:fix", "r", 0, "do the fix");
        for text in ["steer one", "steer two"] {
            unit.operator_rulings.push(crate::domain::OperatorRuling {
                action: "amend".into(),
                text: text.into(),
                attempt: 1,
                at: 1,
            });
        }
        let marker = " (requested changes r2: the review failed)";
        unit.description = format!("do the fix (operator amendment: steer one){marker}");
        assert_eq!(authored_task(&unit), format!("do the fix{marker}"));
        unit.description
            .push_str(" (operator amendment: steer two)");
        assert_eq!(authored_task(&unit), format!("do the fix{marker}"));
        assert_eq!(
            crate::actor::apply_rework_marker(
                "do the fix (operator amendment: steer one)",
                2,
                "the review failed"
            ),
            format!("do the fix (operator amendment: steer one){marker}"),
            "the marker shape this test strips around"
        );
    }

    /// (core#1520) nested note segments and authored mid-sentence text survive suffix stripping.
    #[test]
    fn authored_task_strips_only_the_longest_amendment_suffix() {
        let authored = "keep (operator amendment: A) in the middle";
        let mut unit = crate::domain::WorkUnit::pending("r:fix", "r", 0, authored);
        for text in ["A", "B (operator amendment: A)"] {
            unit.description
                .push_str(&format!(" (operator amendment: {text})"));
            unit.operator_rulings.push(crate::domain::OperatorRuling {
                action: "amend".into(),
                text: text.into(),
                attempt: 1,
                at: 1,
            });
        }
        assert_eq!(authored_task(&unit), authored);
    }

    #[test]
    fn a_power_launch_drops_the_pre_build_phases_and_repoints_their_dependents() {
        let bug = crate::catalog::builtin_presets()
            .into_iter()
            .find(|(n, _)| *n == "bug")
            .unwrap()
            .1;
        let plan = crate::plan::PlanSteps {
            steps: bug,
            ..Default::default()
        };
        let p = launch_plan(&plan);
        let ids: Vec<&str> = p.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["fix", "verify"]);
        assert_eq!(
            p.steps[0].depends_on, None,
            "fix depended on reproduce -> triage -> none"
        );
        assert_eq!(p.steps[1].depends_on, Some(vec!["fix".to_string()]));
        // Every built-in preset with a build step still composes after the drop.
        for (name, steps) in crate::catalog::builtin_presets() {
            let p = launch_plan(&crate::plan::PlanSteps {
                steps,
                ..Default::default()
            });
            let p = crate::plan_gate::with_default_ids(&p);
            assert!(
                crate::plan::compose(crate::catalog::catalog(), &p).is_ok(),
                "preset {name} does not compose in power mode"
            );
        }
    }

    /// The learn preset's steps, as `crate::catalog::builtin_presets()` composes them.
    fn learn_steps() -> Vec<crate::plan::PlanStep> {
        crate::catalog::builtin_presets()
            .into_iter()
            .find(|(n, _)| *n == "learn")
            .expect("the learn preset")
            .1
    }

    /// (core#2045) A power launch never drops a step the workflow made an unconditional human stop
    /// (`GateSpec::HumanConfirm` doc: the dial can never downgrade it), nor the steps that stop
    /// reads: learn keeps scope -> research -> synthesize -> walkthrough ahead of its build, as the
    /// proposal card shows. Runs 04be8ab2 and eae863c7 planned only author and review.
    #[test]
    fn a_power_launch_keeps_an_unconditional_human_stop_and_the_steps_it_reads() {
        let plan = crate::plan::PlanSteps {
            steps: learn_steps(),
            ..Default::default()
        };
        let p = launch_plan(&plan);
        let ids: Vec<&str> = p.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "scope",
                "research",
                "synthesize",
                "walkthrough",
                "author",
                "review"
            ]
        );
        let step = |id: &str| p.steps.iter().find(|s| s.id == id).unwrap().clone();
        assert_eq!(
            step("walkthrough").gate,
            Some(crate::workflow::GateSpec::HumanConfirm {
                unconditional: true
            }),
            "the stop keeps its authored gate"
        );
        assert_eq!(
            step("scope").gate,
            Some(crate::workflow::GateSpec::HumanConfirm {
                unconditional: false
            }),
            "a kept input keeps its authored gate too (DES-2045 ruling)"
        );
        assert_eq!(
            step("author").depends_on,
            Some(vec!["walkthrough".to_string()]),
            "the build still waits for the stop"
        );
        assert_eq!(
            step("synthesize").depends_on,
            Some(vec!["research".to_string()])
        );
        // The kept plan still composes, as every power preset must.
        let p = crate::plan_gate::with_default_ids(&p);
        assert!(crate::plan::compose(crate::catalog::catalog(), &p).is_ok());
    }

    /// (core#2045) The rule on a composed plan: a stop ranked `human_confirm{unconditional:true}`
    /// or `consent_before` stays with everything it reads, transitively; every other droppable
    /// step drops as before (a conditional confirm too), and its dependents are re-pointed.
    #[test]
    fn a_power_launch_keeps_each_top_ranked_stop_with_its_inputs_and_drops_the_rest() {
        use crate::workflow::GateSpec;
        let step = |id: &str, catalog: &str, gate: Option<GateSpec>, deps: &[&str]| {
            crate::plan::PlanStep {
                catalog: catalog.into(),
                id: id.into(),
                gate,
                depends_on: (!deps.is_empty())
                    .then(|| deps.iter().map(|d| d.to_string()).collect()),
                ..Default::default()
            }
        };
        for stop_gate in [
            GateSpec::HumanConfirm {
                unconditional: true,
            },
            GateSpec::ConsentBefore,
        ] {
            let plan = crate::plan::PlanSteps {
                steps: vec![
                    step("root", "understand", None, &[]),
                    step("a", "design", None, &["root"]),
                    step("stop", "understand", Some(stop_gate), &["a"]),
                    step("b", "understand", None, &[]),
                    step(
                        "c",
                        "test_plan",
                        Some(GateSpec::HumanConfirm {
                            unconditional: false,
                        }),
                        &["b"],
                    ),
                    step("build", "build", None, &["stop", "c"]),
                    step("review", "review", None, &["build"]),
                ],
                ..Default::default()
            };
            let p = launch_plan(&plan);
            let ids: Vec<&str> = p.steps.iter().map(|s| s.id.as_str()).collect();
            assert_eq!(
                ids,
                ["root", "a", "stop", "build", "review"],
                "{stop_gate:?}: the stop and its inputs stay, b and c drop"
            );
            let deps = |id: &str| {
                p.steps
                    .iter()
                    .find(|s| s.id == id)
                    .unwrap()
                    .depends_on
                    .clone()
            };
            assert_eq!(deps("a"), Some(vec!["root".to_string()]), "{stop_gate:?}");
            assert_eq!(deps("stop"), Some(vec!["a".to_string()]), "{stop_gate:?}");
            assert_eq!(
                deps("build"),
                Some(vec!["stop".to_string()]),
                "{stop_gate:?}: c resolves through b to nothing"
            );
            assert_eq!(p.steps[2].gate, Some(stop_gate), "{stop_gate:?}");
        }
    }

    /// (core#2045, R-B r1) A step with no `id` takes its default id (`plan_gate::with_default_ids`)
    /// before power mode decides what it keeps: an unnamed stop keeps only what it reads, never an
    /// unrelated unnamed step, and a `depends_on` that names a default id reaches its step.
    #[test]
    fn a_power_launch_keeps_by_default_ids_so_unnamed_steps_never_collide() {
        use crate::workflow::GateSpec;
        let unnamed =
            |catalog: &str, gate: Option<GateSpec>, deps: &[&str]| crate::plan::PlanStep {
                catalog: catalog.into(),
                gate,
                depends_on: (!deps.is_empty())
                    .then(|| deps.iter().map(|d| d.to_string()).collect()),
                ..Default::default()
            };
        let stop = Some(GateSpec::HumanConfirm {
            unconditional: true,
        });
        // An unnamed stop next to an unrelated, unnamed conditional design step: design drops.
        let p = launch_plan(&crate::plan::PlanSteps {
            steps: vec![
                unnamed("understand", stop, &[]),
                unnamed(
                    "design",
                    Some(GateSpec::HumanConfirm {
                        unconditional: false,
                    }),
                    &[],
                ),
                unnamed("build", None, &["understand"]),
            ],
            ..Default::default()
        });
        let cats: Vec<&str> = p.steps.iter().map(|s| s.catalog.as_str()).collect();
        assert_eq!(cats, ["understand", "build"], "{p:?}");
        // An unnamed stop that reads `design` (the unnamed design step's default id) keeps it.
        let p = launch_plan(&crate::plan::PlanSteps {
            steps: vec![
                unnamed("design", None, &[]),
                unnamed("understand", stop, &["design"]),
                unnamed("build", None, &["understand"]),
            ],
            ..Default::default()
        });
        let cats: Vec<&str> = p.steps.iter().map(|s| s.catalog.as_str()).collect();
        assert_eq!(cats, ["design", "understand", "build"], "{p:?}");
    }

    /// (core#2045, R-B r1) A phased step between a stop and its input (here `architecture`) runs
    /// before the stop too, so it does not end the walk: only the build absorbs what it reads.
    #[test]
    fn a_power_launch_keeps_a_stops_inputs_through_a_phased_step_before_it() {
        let step = |id: &str, catalog: &str, deps: &[&str]| crate::plan::PlanStep {
            catalog: catalog.into(),
            id: id.into(),
            depends_on: (!deps.is_empty()).then(|| deps.iter().map(|d| d.to_string()).collect()),
            ..Default::default()
        };
        let mut stop = step("stop", "understand", &["arch"]);
        stop.gate = Some(crate::workflow::GateSpec::HumanConfirm {
            unconditional: true,
        });
        let p = launch_plan(&crate::plan::PlanSteps {
            steps: vec![
                step("research", "understand", &[]),
                step("arch", "architecture", &["research"]),
                stop,
                step("build", "build", &["stop"]),
            ],
            ..Default::default()
        });
        let ids: Vec<&str> = p.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["research", "arch", "stop", "build"]);
    }

    /// (core#2045) The intake record of a power learn launch lists its kept pre-build steps as
    /// phased steps; run 04be8ab2's record listed none (`mandatoryPhases: []`).
    #[test]
    fn a_power_learn_intake_lists_its_kept_steps_as_mandatory_phases() {
        let p = launch_plan(&crate::plan::PlanSteps {
            steps: learn_steps(),
            ..Default::default()
        });
        let record = intake_plan(
            &QePlan::default(),
            30,
            false,
            "20-39",
            false,
            &p.steps,
            &[],
            &ABSORBED.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            false,
            Vec::new(),
            "claude",
            9,
        );
        let phases: Vec<&str> = record
            .mandatory_phases
            .iter()
            .map(|m| m.phase.as_str())
            .collect();
        assert_eq!(
            phases,
            ["understand", "understand", "understand", "understand"],
            "scope, research, synthesize and walkthrough stay phased"
        );
    }

    #[test]
    fn power_absorbs_test_plan_and_design_from_the_band_floor_only() {
        let plan = crate::plan::PlanSteps {
            steps: vec![crate::plan::PlanStep {
                catalog: "build".into(),
                id: "build".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let absorbs: Vec<String> = ABSORBED.iter().map(|s| s.to_string()).collect();
        let fill = |absorbs: &[String], obligations: &[crate::plan::HeldObligation]| {
            crate::plan::floor_fill(
                crate::catalog::catalog(),
                &plan,
                crate::plan::FloorInput {
                    score: 50,
                    destructive: false,
                    human_confirm: &crate::domain::HumanConfirm::None,
                    deliver: None,
                    obligations,
                    ran: &[],
                    requires_evaluator: true,
                    requires_qe: false,
                    power_absorbs: absorbs,
                    qe_phases: &[],
                },
            )
            .unwrap()
            .steps
            .steps
            .iter()
            .map(|s| s.catalog.clone())
            .collect::<Vec<_>>()
        };
        let phased = fill(&[], &[]);
        assert!(phased.contains(&"design".to_string()));
        assert!(phased.contains(&"test_plan".to_string()));
        let power = fill(&absorbs, &[]);
        assert_eq!(
            power,
            ["build", "review"],
            "high band in power mode: build + review"
        );
        // A QE plan that keeps design phased leaves it in the floor.
        let qe = QePlan {
            mandatory_phases: vec![PhaseReason {
                phase: "design".into(),
                why: "new API".into(),
            }],
            ..Default::default()
        };
        let kept = absorbs_after(&qe, &absorbs);
        assert_eq!(kept, ["test_plan".to_string()]);
        assert!(fill(&kept, &[]).contains(&"design".to_string()));
        // A QE plan that requires phased absorbs nothing.
        let phased_qe = QePlan {
            phased: Some("regulated".into()),
            ..Default::default()
        };
        assert!(absorbs_after(&phased_qe, &absorbs).is_empty());
    }

    #[test]
    fn the_intake_plan_names_reviews_qe_floors_and_mandatory_phases() {
        let step = |c: &str, reason: Option<&str>| crate::plan::PlanStep {
            catalog: c.into(),
            id: c.into(),
            floor_reason: reason.map(str::to_string),
            ..Default::default()
        };
        let steps = vec![
            step("understand", None),
            step("architecture", Some("band 70-100 requires architecture")),
            step("build", None),
            step("review", Some("band 70-100 requires review")),
            step(
                "security_review",
                Some("band 70-100 requires security_review"),
            ),
            step("test", None),
            step("deliver", None),
        ];
        let mut steps = steps;
        steps[0].id = crate::plan_gate::SCOPE_STEP_ID.into();
        let qe = QePlan {
            at_least: Some(Rigor::High),
            why: Some("sign-in".into()),
            estimate_minutes: Some(40),
            ..Default::default()
        };
        let p = intake_plan(
            &qe,
            72,
            false,
            "70-100",
            true,
            &steps,
            &[crate::plan::HeldObligation {
                rule: "POL-1".into(),
                token: "review".into(),
            }],
            &ABSORBED.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            true,
            vec!["reach 40".into()],
            "claude",
            9,
        );
        assert_eq!(p.rigor, Rigor::Highest);
        assert_eq!(p.handoff.tests, "full");
        let kinds: Vec<&str> = p.handoff.reviews.iter().map(|r| r.kind.as_str()).collect();
        assert_eq!(kinds, ["distinct_seat", "design", "security"]);
        assert!(p.handoff.qe_acceptance.required);
        assert_eq!(p.mandatory_phases.len(), 1);
        assert_eq!(p.mandatory_phases[0].phase, "architecture");
        let by: Vec<&str> = p.floors.iter().map(|f| f.by.as_str()).collect();
        assert_eq!(by, ["qe_plan", "policy", "compliance"]);
        assert_eq!(p.estimate_minutes, Some(40));
        assert!(p.reasons.iter().any(|r| r.contains("at least high")));
    }

    #[test]
    fn a_checkpoint_measures_the_whole_change_from_the_base_with_reverts_and_new_files() {
        let dir = std::env::temp_dir().join(format!(
            "wicked-power-measure-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        struct Gone(std::path::PathBuf);
        impl Drop for Gone {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _gone = Gone(dir.clone());
        let wd = dir.as_path();
        let run = |args: &[&str]| {
            // spawn-audit: test-only
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(wd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        run(&["init", "-q"]);
        run(&["config", "core.fsmonitor", "false"]);
        std::fs::write(wd.join("a.rs"), "fn a() {}\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "base"]);
        let base = git(wd, &["rev-parse", "HEAD"]).unwrap();
        let mut reader = ActivityReader::new(wd, Some(base.clone()));
        assert!(
            reader.look(wd, "r", 2, 1).is_empty(),
            "nothing happened yet"
        );
        std::fs::write(wd.join("a.rs"), "fn a() { b() }\nfn b() {}\n").unwrap();
        run(&["commit", "-qam", "change a"]);
        let rows: Vec<serde_json::Value> = reader
            .look(wd, "r", 2, 1)
            .iter()
            .map(|e| e.to_json())
            .collect();
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0]["kind"], "commit");
        assert_eq!(rows[0]["subject"], "change a");
        assert_eq!(rows[1]["kind"], "edit");
        assert_eq!(rows[1]["path"], "a.rs");
        assert!(
            reader.look(wd, "r", 2, 1).is_empty(),
            "each change is said once"
        );
        run(&["revert", "--no-edit", "HEAD"]);
        std::fs::write(wd.join("a.rs"), "fn a() { c() }\n").unwrap();
        std::fs::write(wd.join("Cargo.toml"), "[package]\n").unwrap();
        // (core#1573, rig run 40f41c9c) A CLI's untracked task output under `tmp/` is scratch,
        // at any depth, and so is a tool's output dir; a file merely NAMED like one is not.
        let task = wd.join("tmp/claude-1000/slug/sess/tasks");
        std::fs::create_dir_all(&task).unwrap();
        std::fs::write(task.join("b1.output"), "x\n").unwrap();
        std::fs::create_dir_all(wd.join("crates/x/test-results")).unwrap();
        std::fs::write(wd.join("crates/x/test-results/r.json"), "{}\n").unwrap();
        std::fs::write(wd.join("tmp.rs"), "fn t() {}\n").unwrap();
        // Names git quotes (non-ASCII, a double quote) are scratch too, and a quoted non-scratch
        // name is read as its real path.
        std::fs::write(wd.join("tmp/\u{e9}.output"), "x\n").unwrap();
        if cfg!(unix) {
            // Windows refuses a `"` in a filename; the non-ASCII name covers quoting there.
            std::fs::create_dir_all(wd.join("scratch")).unwrap();
            std::fs::write(wd.join("scratch/a\"b.output"), "x\n").unwrap();
        }
        std::fs::write(wd.join("caf\u{e9}.rs"), "fn c() {}\n").unwrap();
        let r = measure(wd, Some(&base), "turn", 2, 0, "s");
        assert!(
            !r.paths
                .iter()
                .any(|p| p.starts_with("tmp/") || p.contains("test-results")),
            "untracked scratch is not the change: {:?}",
            r.paths
        );
        assert!(
            !r.paths
                .iter()
                .any(|p| p.contains("scratch") || p.contains(".output")),
            "{:?}",
            r.paths
        );
        assert!(r.paths.contains(&"tmp.rs".to_string()), "{:?}", r.paths);
        assert!(
            r.paths.contains(&"caf\u{e9}.rs".to_string()),
            "{:?}",
            r.paths
        );
        assert_eq!(r.trigger, "turn");
        assert_eq!(r.turn, 2);
        assert!(r.paths.contains(&"a.rs".to_string()), "{:?}", r.paths);
        assert!(
            r.paths.contains(&"Cargo.toml".to_string()),
            "untracked files count"
        );
        assert_eq!(r.reverts, 1);
        assert_eq!(r.new_dependencies, 1);
        assert!(r.lines >= 2);
        assert!(r.head.is_some() && r.tree.is_some());
    }

    #[test]
    fn rigor_bands_match_the_review_scale_floor_bands() {
        assert_eq!(Rigor::of(0, false), Rigor::Light);
        assert_eq!(Rigor::of(19, false), Rigor::Light);
        assert_eq!(Rigor::of(20, false), Rigor::Standard);
        assert_eq!(Rigor::of(39, false), Rigor::Standard);
        assert_eq!(Rigor::of(40, false), Rigor::High);
        assert_eq!(Rigor::of(69, false), Rigor::High);
        assert_eq!(Rigor::of(70, false), Rigor::Highest);
        assert_eq!(Rigor::of(5, true), Rigor::Highest);
        for r in [Rigor::Light, Rigor::Standard, Rigor::High, Rigor::Highest] {
            assert_eq!(Rigor::of(r.min_score(), false), r);
            // The floor band of a rigor's minimum score is the band the engine computes.
            let band = crate::review_scale::floor_for(r.min_score(), false).band;
            assert!(band.starts_with(&r.min_score().to_string()), "{band}");
        }
        assert_eq!(
            serde_json::to_value(Rigor::Highest).unwrap(),
            serde_json::json!("highest")
        );
    }

    #[test]
    fn the_rigor_line_parses_leniently_and_only_adds() {
        let out = "found it\nSCOPE {\"touch\":[\"a.rs\"]}\nRIGOR {\"atLeast\":\"high\",\"why\":\"sign-in\",\
                   \"risks\":[\"auth\"],\"scenarios\":[\"EUR\",\"\"],\"checks\":[\"pdf-diff\"],\
                   \"estimateMinutes\":40,\"mandatoryPhases\":[{\"phase\":\"architecture\",\"why\":\"x\"},\
                   {\"phase\":\"nope\"}],\"phased\":null,\"extra\":1}";
        let p = parse_rigor_line(out);
        assert_eq!(p.at_least, Some(Rigor::High));
        assert_eq!(p.scenarios, vec!["EUR".to_string()]);
        assert_eq!(p.estimate_minutes, Some(40));
        assert_eq!(
            p.mandatory_phases.len(),
            1,
            "an unknown catalog phase is dropped"
        );
        assert_eq!(p.phased, None);
        assert!(p.unread.is_none());
        let none = parse_rigor_line("SCOPE {\"touch\":[]}");
        assert!(none.unread.is_some());
        assert_eq!(none.at_least, None);
        let bad = parse_rigor_line("RIGOR {not json");
        assert!(bad.unread.unwrap().contains("malformed"));
        // RIGOROUS is not the prefix.
        assert!(parse_rigor_line("RIGOROUS {}").unread.is_some());
    }

    /// The working document's notes ride the stream: an approach (restated only when it
    /// changes) and each new decision, with its reason.
    #[test]
    fn working_notes_are_read_off_the_stream_once_each() {
        assert_eq!(
            working_note("**APPROACH: add a cached floorCache field**"),
            Some(WorkingNote::Approach(
                "add a cached floorCache field".into()
            ))
        );
        assert_eq!(
            working_note("- DECISION: a 60 s cache — WHY: the walk is slow"),
            Some(WorkingNote::Decision {
                text: "a 60 s cache".into(),
                why: Some("the walk is slow".into())
            })
        );
        assert_eq!(
            working_note("DECISION: keep the old route"),
            Some(WorkingNote::Decision {
                text: "keep the old route".into(),
                why: None
            })
        );
        assert_eq!(working_note("APPROACH:   "), None);
        assert_eq!(working_note("we decided nothing"), None);

        let mut sc = NotesScanner::default();
        let first = sc.feed("Reading the code.\nAPPROACH: plan A\nDECISION: x WHY: y");
        assert_eq!(first.len(), 2, "{first:?}");
        assert!(
            sc.feed("APPROACH: plan A").is_empty(),
            "the same approach is not sent again"
        );
        assert!(
            sc.feed("DECISION: x WHY: y").is_empty(),
            "nor the same decision"
        );
        assert_eq!(
            sc.feed("APPROACH: plan B"),
            vec![WorkingNote::Approach("plan B".into())],
            "a changed approach is"
        );
    }

    /// Only an orchestrating unit's chunks are read, its notes carry the current turn, and the
    /// run's end forgets it.
    #[test]
    fn scan_notes_reads_only_an_orchestrating_unit_until_its_run_ends() {
        let run = "notes-scan-run";
        assert!(
            scan_notes(run, 3, 0, "APPROACH: x").is_none(),
            "not orchestrating yet"
        );
        notes_turn(run, 3, 0, "claude", 1);
        let a = scan_notes(run, 3, 0, "APPROACH: x").unwrap().to_json();
        assert_eq!(
            (a["turn"].as_u64(), a["seat"].as_str()),
            (Some(1), Some("claude"))
        );
        assert!(
            scan_notes(run, 4, 0, "APPROACH: y").is_none(),
            "another unit is not read"
        );
        notes_turn(run, 3, 0, "claude", 2);
        let d = scan_notes(run, 3, 0, "DECISION: d WHY: w")
            .unwrap()
            .to_json();
        assert_eq!(d["turn"], 2);
        // A reassigned attempt keeps its own seat; the old attempt's late chunk keeps claude.
        notes_turn(run, 3, 1, "codex", 1);
        let late = scan_notes(run, 3, 0, "DECISION: late").unwrap().to_json();
        assert_eq!(
            (late["seat"].as_str(), late["attempt"].as_u64()),
            (Some("claude"), Some(0))
        );
        let fresh = scan_notes(run, 3, 1, "DECISION: fresh").unwrap().to_json();
        assert_eq!(fresh["seat"], "codex");
        forget_run(run);
        assert!(
            scan_notes(run, 3, 0, "DECISION: e").is_none(),
            "forgotten at the run's end"
        );
    }

    #[test]
    fn the_notes_frame_carries_the_seat_the_approach_and_the_decisions() {
        let ev = notes_event(
            "r1",
            3,
            1,
            2,
            "claude",
            vec![
                WorkingNote::Approach("plan".into()),
                WorkingNote::Decision {
                    text: "d".into(),
                    why: Some("w".into()),
                },
            ],
        )
        .unwrap()
        .to_json();
        assert_eq!(ev["type"], "powerWorkingNotes");
        assert_eq!(ev["session"], "r1");
        assert_eq!(ev["attempt"], 1);
        assert_eq!(ev["turn"], 2);
        assert_eq!(ev["seat"], "claude");
        assert_eq!(ev["approach"], "plan");
        assert_eq!(
            ev["decisions"],
            serde_json::json!([{ "text": "d", "why": "w" }])
        );
        assert_eq!(ev["ord"], 3);
        assert!(notes_event("r1", 3, 1, 2, "claude", Vec::new()).is_none());
    }

    /// (core#1178) a missing turn marker is explicit, so the loop can hand off immediately.
    #[test]
    fn a_turn_ends_on_its_last_marker_or_is_unmarked() {
        assert_eq!(
            turn_end("work\nCHECKPOINT: commit 1\nmore\n**HANDOFF: done**"),
            TurnEnd::Handoff("done".into())
        );
        assert_eq!(
            turn_end("HANDOFF: early\nCHECKPOINT: then more"),
            TurnEnd::Checkpoint("then more".into())
        );
        assert_eq!(turn_end("no marker"), TurnEnd::Unmarked);
    }

    #[test]
    fn the_estimate_is_measured_against_the_orchestrators_turns_only() {
        let min = 60_000;
        let mut st = PowerState::launched(true, 0);
        // A 10-minute turn, then a 70-minute floor, then a rework turn running for 1 minute.
        turn_started(&mut st, 1, 0, "claude", 0);
        turn_completed(&mut st, 1, 0, "handoff", None, 10 * min);
        turn_started(&mut st, 1, 1, "claude", 80 * min);
        assert_eq!(orchestrator_minutes(&st, 81 * min), 11);
        let s = Struggle {
            elapsed_minutes: orchestrator_minutes(&st, 81 * min),
            estimate_minutes: Some(20),
            ..Default::default()
        };
        assert!(
            struggle_score(&s).1.is_empty(),
            "no struggle: 11 of 20 minutes"
        );
        // A restart interrupts the running turn: it counts nothing, and the next turn counts alone.
        let mut r = PowerState::launched(true, 0);
        turn_started(&mut r, 1, 0, "claude", 0);
        turn_completed(&mut r, 1, 0, "checkpoint", None, 10 * min);
        turn_started(&mut r, 2, 0, "claude", 10 * min); // interrupted by a crash
        turn_started(&mut r, 1, 1, "claude", 80 * min); // the redriven attempt
        assert_eq!(r.turn_log[1].outcome.as_deref(), Some("interrupted"));
        assert_eq!(orchestrator_minutes(&r, 81 * min), 11);
        // The bounded log never drops time: 1 x 10 min + 50 x 1 min = 60 min.
        let mut c = PowerState::launched(true, 0);
        turn_started(&mut c, 1, 0, "claude", 0);
        turn_completed(&mut c, 1, 0, "checkpoint", None, 10 * min);
        for k in 0..50i64 {
            let at = (11 + 2 * k) * min;
            turn_started(&mut c, 2 + k as u32, 0, "claude", at);
            turn_completed(&mut c, 2 + k as u32, 0, "checkpoint", None, at + min);
        }
        assert_eq!(c.turn_log.len(), TURN_LOG_CAP);
        assert_eq!(orchestrator_minutes(&c, 200 * min), 60);
    }

    #[test]
    fn spread_means_past_the_first_measured_scope() {
        let mut st = PowerState::launched(true, 0);
        // An accepted spread over two repositories is the baseline, not growth.
        st.baseline_spread = Some(2);
        assert!(!spread_grew(&st, 2));
        assert!(spread_grew(&st, 3), "a third repository is growth");
        // Unset: the run's one repository never pauses; a second one does, as a spread. (No
        // production producer reads two repositories yet: a run's diff is one worktree.)
        let fresh = PowerState::launched(true, 0);
        assert!(!spread_grew(&fresh, 1));
        assert!(spread_grew(&fresh, 2));
        let why = sudden_complexity(false, spread_grew(&fresh, 2), false, &[]);
        assert_eq!(why.iter().map(|(k, _)| *k).collect::<Vec<_>>(), ["spread"]);
        // A zero reading is no baseline below one product.
        let mut zero = PowerState::launched(true, 0);
        zero.baseline_spread = Some(0);
        assert!(!spread_grew(&zero, 1));
        assert!(spread_grew(&zero, 2));
    }

    /// (core#1178) three failed test results name the struggle the checkpoint reports.
    #[test]
    fn struggle_crosses_its_line_on_failures_reverts_or_twice_the_estimate() {
        let s = |f, r, e, est| Struggle {
            failed_runs: f,
            reverts: r,
            turns: 1,
            elapsed_minutes: e,
            estimate_minutes: est,
            score: 0,
        };
        assert!(struggle_score(&s(0, 0, 10, Some(30))).1.is_empty());
        assert_eq!(
            struggle_score(&s(3, 0, 10, None)).1,
            ["3 failed test runs".to_string()]
        );
        assert_eq!(struggle_score(&s(0, 2, 10, None)).1.len(), 1);
        assert_eq!(struggle_score(&s(0, 0, 61, Some(30))).1.len(), 1);
        assert!(struggle_score(&s(5, 3, 200, Some(30))).0 <= 100);
    }

    #[test]
    fn lowering_is_one_band_from_evidence_and_never_below_a_floor() {
        let floor = |r| RigorFloor {
            rigor: r,
            by: "policy".into(),
            why: "x".into(),
        };
        assert_eq!(
            lowering(Rigor::High, Rigor::Light, 0, &[], &[]),
            Ok(Some(Rigor::Standard)),
            "one band at most"
        );
        assert_eq!(lowering(Rigor::High, Rigor::High, 0, &[], &[]), Ok(None));
        assert_eq!(lowering(Rigor::High, Rigor::Light, 30, &[], &[]), Ok(None));
        assert_eq!(
            lowering(Rigor::High, Rigor::Light, 0, &["gap".into()], &[]),
            Ok(None)
        );
        let capped = lowering(Rigor::High, Rigor::Light, 0, &[], &[floor(Rigor::High)]);
        assert_eq!(capped.unwrap_err().len(), 1);
        assert_eq!(
            lowering(Rigor::High, Rigor::Light, 0, &[], &[floor(Rigor::Standard)]),
            Ok(Some(Rigor::Standard))
        );
    }

    #[test]
    fn rigor_growth_alone_is_not_sudden_complexity() {
        // (rig runs 97ee72d4, 40f41c9c) A change across crates of one repository raises rigor, even
        // two bands, and goes on unattended: nothing here is a reason to pause.
        let one_repo = spread_grew(&PowerState::launched(true, 0), 1);
        assert!(sudden_complexity(false, one_repo, false, &[]).is_empty());
        assert_eq!(
            sudden_complexity(true, true, true, &["3 failed test runs".into()]).len(),
            4,
            "destructive, spread, dependency, struggle"
        );
    }

    #[test]
    fn the_operator_queue_delivers_by_target_once() {
        let run = "power-queue-test-run";
        queue_operator_message(run, "all", "a", None);
        queue_operator_message(run, "codex", "b", None);
        queue_operator_message(run, "claude", "c", None);
        let got: Vec<String> = take_operator_messages(run, "claude", 2)
            .into_iter()
            .map(|m| m.message)
            .collect();
        assert_eq!(got, vec!["a".to_string(), "c".to_string()]);
        assert!(take_operator_messages(run, "claude", 2).is_empty());
        assert_eq!(take_operator_messages(run, "codex", 2).len(), 1);
        forget_run(run);
    }

    /// (core#1486, ledger 2026-11-16 10:48Z) A steer queued while the QE step (ord 5) executed is
    /// that step's: the builder (ord 2) dispatched next never hears it; the QE step's next run does.
    #[test]
    fn a_message_queued_for_one_unit_is_never_delivered_to_another() {
        let run = "power-queue-scoped-run";
        queue_operator_message(run, "all", "QE: build one crate only", Some(5));
        queue_operator_message(run, "all", "between units", None);
        let builder: Vec<String> = take_operator_messages(run, "pi", 2)
            .into_iter()
            .map(|m| m.message)
            .collect();
        assert_eq!(builder, vec!["between units".to_string()]);
        let qe: Vec<String> = take_operator_messages(run, "claude", 5)
            .into_iter()
            .map(|m| m.message)
            .collect();
        assert_eq!(qe, vec!["QE: build one crate only".to_string()]);
        forget_run(run);
    }

    #[test]
    fn the_state_serializes_camel_case_with_nulls() {
        let s = PowerState::launched(true, 5);
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["on"], true);
        assert!(v["refusedReason"].is_null());
        assert!(v["plan"].is_null());
        assert_eq!(v["orchestrator"]["inTurn"], false);
        assert_eq!(v["toggles"][0]["by"], "launch");
        assert!(v.get("operatorGates").is_none());
        let back: PowerState = serde_json::from_value(v).unwrap();
        assert_eq!(back, s);
    }
}
