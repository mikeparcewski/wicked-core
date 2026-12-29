//! DISTRIBUTE — assign each planned unit a seat, deterministically (core#590 S5).
//!
//! Distribution convenes NO council. It used to convene one per unit to vote on a seat; that cost
//! a council of heavy CLI subprocesses per phase whether or not anything was in question, and it
//! degraded silently when seats benched (core#590, run `aee254f1`: twelve failed ballots, no
//! contribution to any verdict). A council is now summoned only for a concrete, disputed decision
//! ([`crate::decision`]). Routing here is the engine's existing deterministic path:
//!
//! * a Tool unit runs the engine's own command (`RoutingInfo::Tool`), as before;
//! * a seated unit takes the FIRST of its candidate seats in roster order — the eligible seats
//!   its skills admit ([`seat_candidates`], core#401) — recorded `RoutingInfo::Teamed`. That is
//!   the seat the council path itself fell back to when it could not agree;
//! * the evaluator≠creator fence ([`enforce_evaluator_distinct`]) then runs unchanged: a
//!   review/test unit on a builder seat moves to a seat that did not build
//!   (`RoutingInfo::EvaluatorDistinct`), is disclosed when none exists on a bench-free roster, and
//!   is REFUSED when a bench is what emptied the pool.
//!
//! * (crew#477) a BUILD unit — the unit that writes — prefers a seat that ENFORCES input
//!   governance on its tool calls ([`seat_governs`]): with one available it is never routed to an
//!   ungoverned seat (governance class `none`: the OS-sandbox floor refused or switched off) just
//!   because that seat comes first in the roster; with none, it is routed anyway and `degraded_reason` says so, by seat.
//!
//! The ONE thing distribution refuses — at plan time, before any unit runs — is a roster with no
//! eligible seat for a unit ([`crate::skills_snapshot::SkillsError::NoEligibleSeat`],
//! [`crate::NoEligibleSeat`]).

use wicked_council::{types::SeatHealth, AgenticCli};

use crate::domain::{BenchedSeat, PoolSeating, RoutingInfo, WorkUnit};
use crate::skills_snapshot::{SeatRequirement, SkillsError, SkillsSnapshot, NONPORTABLE_SEAT};

/// The distribution decision for one unit (positionally aligned with the input units).
#[derive(Debug, Clone)]
pub struct Distribution {
    pub assigned_cli: String,
    /// The assigned CLI's invocation template (so the runner can execute an ad-hoc CLI not in the
    /// registry). Resolved from the launch roster.
    pub assigned_invocation: Option<String>,
    /// WHY this seat — `teamed` (the deterministic pick), `evaluator_distinct` (the fence moved
    /// it) or `tool` — made visible for the UI.
    pub routing: RoutingInfo,
    /// WHY the candidate seats were narrowed before routing (core#401) — the unit's
    /// skills admit only a claude seat — or `None` when every roster seat was a candidate. Rides
    /// [`CoreEvent::UnitDistributed`]`.seat_constraint`; `routing` reads exactly as before.
    pub seat_constraint: Option<String>,
    /// (F-7R2-006, wave 6) WHY the seats this unit was routed among were FEWER than the roster
    /// the launcher configured — `"N of M seats benched: codex (signed out — launcher), pi
    /// (not_logged_in — worker)"`. `None` when every configured seat was eligible and for a tool
    /// unit. Rides `unitDistributed.degradedReason` for every seated routing method (crew#533's
    /// anchor).
    pub degraded_reason: Option<String>,
    /// (F-7R2-006) The run-level bench set this distribution ran under — the launcher's unusable
    /// seats plus the session's persisted bench (a worker's auth refusal, a recorded run's ballot
    /// bench) — identical on every unit of one
    /// distribution; `apply_distributions` persists it on the session.
    pub benched: Vec<BenchedSeat>,
    /// (core#461, core#591) The evaluator≠creator DISCLOSURE, first-class. Two values:
    ///
    /// * `Some("creator_seat")` — this is a review/test unit that STAYS on a seat that built what
    ///   it checks because no eligible seat distinct from the builders admits it.
    /// * `Some("same_cli_instance")` (core#591) — this review/test unit IS on a seat distinct from
    ///   every builder seat, but that seat runs the SAME CLI as a builder (`claude#2` grading
    ///   `claude#1`). A second instance removes context contamination — the evaluator holds none
    ///   of the creator's authoring reasoning — but NOT model-level blind spots: same weights,
    ///   same failure modes. Reading it as a model-distinct evaluator is the silent degradation
    ///   this field exists to prevent, so it is disclosed rather than assumed away.
    ///
    /// `creator_seat` DOMINATES: a unit that stays on a builder seat is disclosed as that, not as
    /// an instance fallback.
    ///
    /// The `creator_seat` paragraphs below describe that value only.
    ///
    /// The roster is necessarily BENCH-FREE when this is set (core#560/#567): a bench that leaves
    /// a review/test unit no distinct seat refuses the plan instead (`NoEligibleSeat`), so it never
    /// reaches this field. Three bench-free shapes reach it — a one-seat roster; a roster of two or
    /// more seats where EVERY seat was assigned a Build/Recon unit; and a roster that does have a
    /// non-builder seat which this unit's skills refuse (`seat_candidates`). `degraded_reason` does
    /// NOT name this — it is disclosed by this field alone.
    ///
    /// The seat the unit stays on is therefore always a still-ELIGIBLE one, and by construction
    /// rather than by any reseating: `launcher_benched` is folded into `benched` before anything
    /// else runs, so an empty bench means no seat was benched by a worker, a recorded ballot OR the
    /// launcher's health probe — which is exactly what `eligible_seats` filters on. (Before
    /// core#560 this field could be set WITH a bench, and the guarantee rested on the bench pass
    /// having reseated the unit first; that path is now refused, so the reseat pass can no longer
    /// be what makes this true.)
    ///
    /// `None` when the unit is separated, is not an evaluator, or is a tool unit. Rides
    /// `unitDistributed.distinctnessFallback`.
    pub distinctness_fallback: Option<String>,
    /// (core#810) How the unit's worker pool was filled ([`pool_seating`]): `None` for a pool of
    /// 1 and for a tool unit. Rides `unitDistributed.pool` and is persisted on the unit.
    pub pool: Option<crate::domain::PoolSeating>,
    /// (DES-STANDIN-001 §3.2) The stand-in this unit was seated on — `assigned_cli` is its key —
    /// for the actor to persist on the run's contract before anything is dispatched. `None` for
    /// every real seat.
    pub stand_in: Option<crate::standin::StandInBinding>,
}

/// (core#461) [`Distribution::distinctness_fallback`] when the evaluator STAYS on a creator seat.
pub(crate) const DISTINCTNESS_FALLBACK_CREATOR_SEAT: &str = "creator_seat";

/// (core#591) [`Distribution::distinctness_fallback`] when the evaluator is a DIFFERENT seat
/// instance that runs the SAME CLI as a creator — instance-distinct, not model-distinct.
pub(crate) const DISTINCTNESS_FALLBACK_SAME_CLI_INSTANCE: &str = "same_cli_instance";

/// The CLI (MODEL) key a roster seat key names (core#591): `claude#2` and `claude` are two seat
/// INSTANCES of one CLI. Spelled once, over [`wicked_apps_core::spawn::seat_cli_key`] — the same
/// split the configuration-home resolver keys a seat's root on — so routing and isolation cannot
/// disagree about which seats share a model.
pub(crate) fn model_of(key: &str) -> &str {
    wicked_apps_core::spawn::seat_cli_key(key)
}

/// The invocation template for `key` from the launch roster (`None` if not found).
///
/// `key` is a seat INSTANCE key, which is unique across the roster: `refuse_duplicate_seat_keys`
/// rejects the plan before any distribution runs, so this `find` is unambiguous by construction
/// rather than by luck. Before core#591 a duplicate key silently resolved to the FIRST record and
/// the second instance's own template was unreachable.
pub(crate) fn invocation_of(clis: &[AgenticCli], key: &str) -> Option<String> {
    clis.iter()
        .find(|c| c.key == key)
        .map(|c| c.headless_invocation.clone())
        .filter(|s| !s.trim().is_empty())
}

/// (core#591) Refuse a launch roster that names one seat key twice, BEFORE anything routes.
///
/// A seat key is an INSTANCE identity: it is what `assigned_cli` carries, what
/// [`invocation_of`] resolves a launch template through, what the evaluator≠creator fence
/// compares seats by, and what the configuration-home resolver keys a seat's root on. Two records
/// sharing one key make all four ambiguous at once and NONE of them say so — the template resolves
/// to whichever record came first, and the fence reads the two records as one seat and leaves a
/// review unit on its creator. A second instance of one CLI is spelled
/// `claude{SEAT_INSTANCE_SEP}2`, which is a different key.
fn refuse_duplicate_seat_keys(configured: &[AgenticCli]) -> anyhow::Result<()> {
    use wicked_apps_core::spawn::{seat_id, SEAT_INSTANCE_SEP, STAND_IN_SEP};
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for c in configured {
        // (DES-STANDIN-001 §3.3) `~` spells an engine-minted stand-in binding, never a roster
        // seat: a launcher cannot hand the engine a seat that reads as a stand-in.
        if seat_id::is_stand_in(&c.key) {
            anyhow::bail!(
                "launch roster names the seat key '{key}', which contains '{STAND_IN_SEP}': that \
                 separator is reserved for the stand-ins the engine seats itself. Rename the seat.",
                key = c.key
            );
        }
        if !seen.insert(c.key.as_str()) {
            anyhow::bail!(
                "launch roster names the seat key '{key}' more than once. A key is a seat \
                 INSTANCE identity (core#591): duplicates make the launch template, the \
                 evaluator\u{2260}creator fence and the seat's configuration home all resolve to \
                 whichever record came first. Spell a second instance of one cli as \
                 '{key}{SEAT_INSTANCE_SEP}2'.",
                key = c.key
            );
        }
    }
    Ok(())
}

/// The distribution of a Tool-executor unit: the engine's own command, handed to no seat — its
/// `assigned_cli` is the tool's program token (the operator reads `wicked-estate`, not a seat
/// key), no invocation, routing `tool`. The caller sets `benched` when a bench rides.
fn tool_distribution(unit: &WorkUnit) -> Distribution {
    Distribution {
        assigned_cli: unit
            .tool_cmd
            .as_ref()
            .and_then(|c| c.first())
            .cloned()
            .unwrap_or_else(|| "__tool__".to_string()),
        assigned_invocation: None,
        routing: RoutingInfo::Tool,
        seat_constraint: None,
        degraded_reason: None,
        benched: Vec::new(),
        distinctness_fallback: None,
        pool: None,
        stand_in: None,
    }
}

/// (core#590 S5) The distribution of a seated unit: its FIRST candidate seat, in roster order —
/// no council, no ballot. `candidates` is never empty here: an empty eligible set and a unit no
/// seat admits are both refused before any unit is routed.
fn teamed_distribution(candidates: &[AgenticCli]) -> Distribution {
    let winner = candidates
        .first()
        .map(|c| c.key.clone())
        .expect("routing is reached only with an eligible candidate seat");
    Distribution {
        assigned_invocation: invocation_of(candidates, &winner),
        assigned_cli: winner.clone(),
        routing: RoutingInfo::Teamed { winner },
        seat_constraint: None,
        degraded_reason: None,
        benched: Vec::new(),
        distinctness_fallback: None,
        pool: None,
        stand_in: None,
    }
}

/// Route every unit to a seat (deterministic — no council; see the module docs), for a run that
/// may already have BENCHED seats (F-7R2-006): `prior_benched` — the session's persisted bench set
/// (its launch bench, a resume, a re-plan) — is honoured beside the roster's own health verdicts;
/// a benched seat is never routed to.
pub fn distribute_units_on_benched(
    units: &[WorkUnit],
    clis: &[AgenticCli],
    session_id: &str,
    prior_benched: &[BenchedSeat],
    // (core#850, EX-01; core#991) The run's assurance contract: it decides whether a review may
    // stay on its creator's seat (see `distribute_seated_bound`).
    assurance: &crate::assurance::RunAssurance,
) -> anyhow::Result<Vec<Distribution>> {
    distribute_units_on_benched_bound(units, clis, session_id, prior_benched, assurance, false)
}

/// [`distribute_units_on_benched`] for a LAUNCH that knows whether the run is bound to a repository
/// (`repo_bound`: the session has a `repo_ref`). A repo-bound report convenes a judge on its check
/// (`cli_runner` `report_judge`); an unbound one does not, so only a bound launch may reserve a
/// judge seat at plan time ([`report_gather_on_lead_for_judge`]). The plain entry point passes
/// `false` (a mid-run re-route, a test): today's routing, unchanged.
pub(crate) fn distribute_units_on_benched_bound(
    units: &[WorkUnit],
    clis: &[AgenticCli],
    session_id: &str,
    prior_benched: &[BenchedSeat],
    assurance: &crate::assurance::RunAssurance,
    repo_bound: bool,
) -> anyhow::Result<Vec<Distribution>> {
    // core#401: the skills root the seats are judged against. Resolved ONLY when a seated unit
    // names a skill — a skill-free run consults no ladder and logs no fallback line, exactly as
    // its launches would not — and never a refusal of its own: absent, failed or misconfigured,
    // the routing is unconstrained and the launch admission decides at the first unit, as today.
    let names_a_skill = units
        .iter()
        .any(|u| u.tool_cmd.is_none() && u.skill_ref.as_deref().is_some_and(|r| !r.is_empty()));
    let snapshot = if names_a_skill {
        crate::skills_snapshot::routing_snapshot()
    } else {
        None
    };
    distribute_seated_bound(
        units,
        clis,
        session_id,
        snapshot.as_ref(),
        prior_benched,
        assurance,
        repo_bound,
    )
}

/// (crew#477, IG1-core-2) Whether a seat GOVERNS a governed unit's tool calls: its governance
/// class ([`wicked_council::governance_class`]) is `AcpInputGovernance` (an admitted ACP adapter
/// answers every call through the engine's gate) or `OsSandboxFloor` (no per-call adapter; the OS
/// write boundary is armed around the worker — repository containment, disclosed by the arm site
/// when it cannot arm). A seat of class `None` — `governance_floor = false`, or codex with its own
/// sandbox switched off — does not. Judged on the roster record the run was handed, so it is pure.
pub(crate) fn seat_governs(seat: &AgenticCli) -> bool {
    wicked_council::governance_class(seat) != wicked_council::GovernanceClass::None
}

/// (crew#477) Is `unit` one whose seat must enforce governance — a seated BUILD unit, the stage
/// that writes? Review/test units run read-only (the write posture), and a tool unit has no seat.
fn needs_governed_seat(unit: &WorkUnit) -> bool {
    unit.tool_cmd.is_none()
        && (matches!(unit.stage, crate::domain::StageKind::Build)
            // WT-C1 (Copilot review on #691): the walkthrough author is a WRITING evaluator (its
            // storyline, into the declared author dir) — it wants a seat whose boundary enforces
            // the deliverable-roots fence per call, first.
            || unit.catalog.as_deref() == Some(crate::catalog::WALKTHROUGH_PLAN))
}

/// `pool` with the seats that enforce governance first (stable, so roster order holds within
/// each half) for a unit that [`needs_governed_seat`]; `pool` as is otherwise.
fn governed_first(unit: &WorkUnit, pool: &[AgenticCli]) -> Vec<AgenticCli> {
    let mut out = pool.to_vec();
    if needs_governed_seat(unit) {
        out.sort_by_key(|c| !seat_governs(c));
    }
    out
}

/// The candidate seats for one unit: the roster records routing picks among, and WHY they were
/// narrowed — or `None` when every roster seat is a candidate.
type Candidates = Option<(Vec<AgenticCli>, String)>;

/// A read-only report's checker must be independent of both the gatherer and the
/// writer. With just two seats, delegating the first read consumes the only reviewer.
/// Keep both reads on the lead before dispatch. The usual evaluator fence still
/// selects the checker and the actor records the member step as replanned.
fn report_reviewer_to_reserve<'a>(
    units: &[WorkUnit],
    roster: &'a [AgenticCli],
    candidates: &[Candidates],
    assurance: &crate::assurance::RunAssurance,
) -> Option<&'a str> {
    use crate::workflow::{PhaseRole, StepOwner};
    let ([gather, write, check], [lead, reviewer], [reads, writers, checks]) =
        (units, roster, candidates)
    else {
        return None;
    };
    let admits = |choices: &Candidates, key: &str| {
        choices
            .as_ref()
            .is_none_or(|(seats, _)| seats.iter().any(|c| c.key == key))
    };
    let unstarted = units.iter().all(|u| {
        u.team_run
            && u.last_attempt.is_none()
            && u.member_step.is_none()
            && u.authored_by.is_empty()
            && u.gathered_by.is_empty()
    });
    let report_read = |u: &WorkUnit| {
        crate::pipeline::is_report_gatherer(u) && crate::pipeline::is_guarded_read_step(u)
    };
    (unstarted
        && assurance.enforces(crate::assurance::DISTINCT_EVALUATOR)
        && gather.owner == StepOwner::Team
        && write.owner == StepOwner::Pa
        && report_read(gather)
        && report_read(write)
        && check.owner == StepOwner::Pa
        && check.stage == crate::domain::StageKind::Review
        && check.role == PhaseRole::Evaluator
        && check.tool_cmd.is_none()
        && crate::rubric::excludes_gatherers(check.rubric.as_deref())
        && admits(reads, &lead.key)
        && admits(writers, &lead.key)
        && admits(checks, &reviewer.key)
        && !is_party(&reviewer.key, &assurance.parties, roster))
    .then_some(reviewer.key.as_str())
}

/// A pre-start edit must preserve a report's reservation. Inspect the persisted
/// units, since replacement units look unstarted even when work has already run.
pub(crate) fn may_reserve_on_edit(cursor: usize, old: &[WorkUnit]) -> bool {
    cursor == 0 && !old.is_empty() && old.iter().all(report_unit_unstarted)
}

fn report_unit_unstarted(u: &WorkUnit) -> bool {
    use crate::domain::UnitStatus;
    u.team_run
        && matches!(u.status, UnitStatus::Pending | UnitStatus::Distributed)
        && u.last_attempt.is_none()
        && u.member_step.is_none()
        && u.authored_by.is_empty()
        && u.gathered_by.is_empty()
}

/// Two guarded report reads and one evaluation can use three helpers if the lead
/// owns both reads. Otherwise the member is also a work author, so no independent
/// judge remains after the evaluator is chosen. Leave pins and skill limits alone.
fn report_gather_on_lead_for_judge(
    units: &[WorkUnit],
    roster: &[AgenticCli],
    candidates: &[Candidates],
    assurance: &crate::assurance::RunAssurance,
    repo_bound: bool,
) -> bool {
    use crate::workflow::{PhaseRole, StepOwner};
    if !repo_bound
        || assurance.reduced()
        || !assurance.enforces(crate::assurance::DISTINCT_EVALUATOR)
        || !assurance.enforces(crate::assurance::JUDGE)
    {
        return false;
    }
    let ([first, second, check], [lead, other_a, other_b], [reads_a, reads_b, checks]) =
        (units, roster, candidates)
    else {
        return false;
    };
    let admits = |choices: &Candidates, key: &str| {
        choices
            .as_ref()
            .is_none_or(|(seats, _)| seats.iter().any(|c| c.key == key))
    };
    let unstarted = units.iter().all(report_unit_unstarted);
    let report_read = |u: &WorkUnit| {
        crate::pipeline::is_report_gatherer(u) && crate::pipeline::is_guarded_read_step(u)
    };
    // One member's gather and one PA step, in either order.
    let one_member_one_pa = matches!(
        (first.owner, second.owner),
        (StepOwner::Team, StepOwner::Pa) | (StepOwner::Pa, StepOwner::Team)
    );
    let party = |k: &str| is_party(k, &assurance.parties, roster);
    let check_seat_exists = [other_a, other_b]
        .into_iter()
        .any(|c| admits(checks, &c.key));
    unstarted
        && one_member_one_pa
        && report_read(first)
        && report_read(second)
        && check.owner == StepOwner::Pa
        && check.stage == crate::domain::StageKind::Review
        && check.role == PhaseRole::Evaluator
        && check.tool_cmd.is_none()
        && check.reviewer_seat.is_none()
        && crate::rubric::excludes_gatherers(check.rubric.as_deref())
        && admits(reads_a, &lead.key)
        && admits(reads_b, &lead.key)
        && check_seat_exists
        && !party(&other_a.key)
        && !party(&other_b.key)
        && !party(&lead.key)
}

/// [`distribute_units_on_benched`] against an explicit skills root (`None` ⇒ no seat is constrained), so
/// the routing is testable without the process environment — the same split the admission has
/// (`resolve_ladder` / `resolve_ladder_in`).
#[cfg(test)]
pub(crate) fn distribute_units_against(
    units: &[WorkUnit],
    clis: &[AgenticCli],
    session_id: &str,
    snapshot: Option<&SkillsSnapshot>,
) -> anyhow::Result<Vec<Distribution>> {
    distribute_units_against_benched(units, clis, session_id, snapshot, &[])
}

/// The routing tests' seam: [`distribute_seated`] for a `reduced` run (the creator-seat fallback
/// allowed), so the routing mechanics are tested apart from the core#850 refusal, which its own
/// tests pin.
#[cfg(test)]
pub(crate) fn distribute_units_against_benched(
    units: &[WorkUnit],
    configured: &[AgenticCli],
    session_id: &str,
    snapshot: Option<&SkillsSnapshot>,
    prior_benched: &[BenchedSeat],
) -> anyhow::Result<Vec<Distribution>> {
    distribute_seated(
        units,
        configured,
        session_id,
        snapshot,
        prior_benched,
        &crate::assurance::RunAssurance::new(None, true),
    )
}

/// Common availability for launch, automatic replacement and triage. Each
/// caller keeps its role checks and roster order. A saved key has no health reading.
pub(crate) fn seat_available(key: &str, health: Option<&SeatHealth>, benched: bool) -> bool {
    !benched && health.map_or_else(|| !requires_health(key), |h| h.usable)
}

fn requires_health(key: &str) -> bool {
    key.split('#').next() == Some("agy")
}

/// Only work seats may be routed at launch, including to an evaluator (core#572).
pub(crate) fn eligible_seats<'a>(
    clis: &'a [AgenticCli],
    benched: &[BenchedSeat],
) -> Vec<&'a AgenticCli> {
    clis.iter()
        .filter(|c| c.seat_eligible_for_work)
        .filter(|c| {
            let on_bench = benched.iter().any(|b| b.cli == c.key);
            seat_available(&c.key, c.health.as_ref(), on_bench)
        })
        .collect()
}

/// (core#1103) An agy seat is routable only on a launcher health reading that says it is usable
/// (signed in): with no reading (unproven) or an unusable one it is never seated, never a failover
/// or judge target. Every other seat keeps "no reading = usable". agy has no read-only lever and a
/// soft-denied turn exits 0, so an unproven agy is never the seat that rotates in.
pub(crate) fn agy_unproven(c: &AgenticCli) -> bool {
    requires_health(&c.key) && !c.health.as_ref().is_some_and(|h| h.usable)
}

/// (F-EDIT-5 / F-LEARN-3, core#769) Why a codex seat is benched for a worktree-bound run.
pub(crate) const CODEX_WORKTREE_BENCH: &str = "codex cannot work in this run's worktree on this \
    host: its commands come back `approval request failed` (the account's approval policy has no \
    approver), so it can neither read nor write the repository — benched for worktree-bound runs \
    on the host floor (the container floor keeps codex: set WICKED_SEAT_FLOOR=container)";

/// The LAUNCH bench: the seats a run sets aside before anything routes, persisted on
/// [`AgentSession::benched_seats`](crate::domain::AgentSession) — what routing, the
/// evaluator≠creator reassignment, the failover ladder and the judge/triage selection all read
/// through [`eligible_seats`]. Two rules, the first reason winning for a seat both take:
///
/// 1. (C5) The HOST-FLOOR bench: when the interim host floor is chosen
///    ([`crate::container_floor::host_floor_chosen`]) and this run's units are armed (`contained`,
///    below), every seat that cannot keep a per-call check there
///    ([`crate::execute_wrapped::host_floor_bench_reason`] — claude, or a bounded codex) is
///    benched with [`HOST_FLOOR_BENCH`], bound or not: the executor refuses such a governed unit
///    `needs_container_floor`, so routing one to it only strands the run. So is a claude seat whose
///    managed settings silence its gate hook, with the engine's #653 refusal (core#1744).
/// 2. (F-EDIT-5 / F-LEARN-3) The worktree bench: on a run BOUND to a repository, every codex seat
///    (any instance) is benched with [`CODEX_WORKTREE_BENCH`], so it is never routed a unit, failed
///    over to, or seated as a judge — a codex seat that cannot run a command used to pass a build
///    it never wrote (run 7d8c9c98) and FAIL a review it never read (run 07965bf6). Unbound runs
///    and the container floor keep codex ([`codex_worktree_ok`]). The old host opt-out
///    (`WICKED_CODEX_WORKTREE_OK`) is retired (crew#2013): it re-admitted codex on exactly these runs.
///
/// `contained` is whether this run's work units are armed at all: they are armed only with a
/// governance context, which a store the gate hook cannot open (`:memory:`, `postgres://`;
/// `actor::in_process_governance`) does not give, and then they run on the host ungoverned — the
/// executor's host-floor refusal does not apply, and codex keeps the worktree bench.
pub(crate) fn launch_benched(
    clis: &[AgenticCli],
    bound: bool,
    contained: bool,
) -> Vec<BenchedSeat> {
    let mut benched = host_floor_benched_with(
        clis,
        contained && crate::container_floor::host_floor_chosen(),
        |c| crate::execute_wrapped::host_floor_bench_reason(&c.key, invocation_of(clis, &c.key)),
    );
    let worktree = worktree_benched_with(
        clis,
        bound,
        codex_worktree_ok(
            std::env::var(crate::container_floor::SEAT_FLOOR_ENV)
                .ok()
                .as_deref()
                .filter(|_| contained),
        ) || test_keeps_codex(),
    );
    for seat in worktree {
        crate::domain::bench_seat(&mut benched, seat);
    }
    benched
}

/// (C5) Why a seat is benched on the interim host floor.
pub(crate) const HOST_FLOOR_BENCH: &str = "runs only on the container floor: on the host floor \
    only claude and a bounded codex keep a per-call check, so a governed unit on this seat is \
    refused (needs_container_floor) — set WICKED_SEAT_FLOOR=container or remove the seat";

/// The host-floor rule of [`launch_benched`], pure: with the host floor in force, every seat
/// `bench_reason` gives a reason for ([`HOST_FLOOR_BENCH`], or core#1744's managed-hooks refusal),
/// with that reason (source `launcher`).
pub(crate) fn host_floor_benched_with(
    clis: &[AgenticCli],
    host_floor: bool,
    bench_reason: impl Fn(&AgenticCli) -> Option<String>,
) -> Vec<BenchedSeat> {
    if !host_floor {
        return Vec::new();
    }
    clis.iter()
        .filter_map(|c| bench_reason(c).map(|reason| (c, reason)))
        .map(|(c, reason)| BenchedSeat {
            cli: c.key.clone(),
            reason,
            source: "launcher".to_string(),
            governed_only: true,
            benched_until: None,
            strikes: 0,
            replaced: None,
        })
        .collect()
}

/// Whether a bound run keeps its codex seats: only when the seat floor is the container floor
/// (the host opt-out `WICKED_CODEX_WORKTREE_OK` is retired, crew#2013). The bench's cause is the account's signed
/// requirements bundle forbidding `approval_policy = "never"` (`allowed_approval_policies =
/// ["on-request", "untrusted"]`, core#769): `codex exec` falls back to `on-request`, and on the
/// host its own sandbox sends a command for an approval nobody can give. In a seat container the
/// engine runs codex with `--sandbox danger-full-access` inside the container's own boundary
/// ([`crate::worker_sandbox::codex_sandbox_off_under_floor`]), and under `on-request` a command
/// that needs no escalation runs with no approval asked: the real codex 0.162.1 seat image, with
/// that requirements bundle, ran the command and returned its output. A bundle that allows only
/// `untrusted` still refuses commands in a container; that shape is caught when it happens, by
/// the `approval_unavailable` seat refusal (core#670, core#769), which benches the seat and fails
/// the unit over.
pub(crate) fn codex_worktree_ok(seat_floor: Option<&str>) -> bool {
    crate::container_floor::container_mode_from(seat_floor)
}

/// Test-only: keep codex on a bound host-floor run. The two-seat journey test
/// (`two_seat_e2e_tests`) runs claude and codex stubs on the host floor. Production has no way to
/// set it (crew#2013 retired `WICKED_CODEX_WORKTREE_OK`). Set it only while holding the write half
/// of `test_env::ENV_LOCK`, as every test that reads the bench does.
#[cfg(test)]
pub(crate) static KEEP_CODEX_FOR_TEST: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn test_keeps_codex() -> bool {
    #[cfg(test)]
    {
        KEEP_CODEX_FOR_TEST.load(std::sync::atomic::Ordering::SeqCst)
    }
    #[cfg(not(test))]
    {
        false
    }
}

pub(crate) fn worktree_benched_with(
    clis: &[AgenticCli],
    bound: bool,
    codex_ok: bool,
) -> Vec<BenchedSeat> {
    if !bound || codex_ok {
        return Vec::new();
    }
    clis.iter()
        .filter(|c| model_of(&c.key) == "codex")
        .map(|c| BenchedSeat {
            cli: c.key.clone(),
            reason: CODEX_WORKTREE_BENCH.to_string(),
            source: "launcher".to_string(),
            governed_only: false,
            benched_until: None,
            strikes: 0,
            replaced: None,
        })
        .collect()
}

/// (F-7R2-006) The launcher-declared bench: every seat whose roster record says
/// `health.usable == false`, with the launcher's reason. (PRODUCT-WORKS J4) A quota-class one (crew's
/// `recent quota_exhausted`) takes the first backoff from the launch ([`crate::seat_bench::stamp`]):
/// the launcher just kept the seat out on its own clock, so the run re-probes it 15 minutes in rather
/// than at once.
pub(crate) fn launcher_benched(clis: &[AgenticCli]) -> Vec<BenchedSeat> {
    let now = crate::seat_bench::now_ms();
    clis.iter()
        .filter_map(|c| {
            let h = c.health.as_ref()?;
            (!h.usable).then(|| {
                crate::seat_bench::stamp(
                    BenchedSeat {
                        cli: c.key.clone(),
                        reason: h
                            .reason
                            .clone()
                            .unwrap_or_else(|| "unusable (launcher health probe)".to_string()),
                        source: "launcher".to_string(),
                        governed_only: false,
                        benched_until: None,
                        strikes: 0,
                        replaced: None,
                    },
                    now,
                )
            })
        })
        .collect()
}

/// Unbound routing for tests that have no repository context.
#[cfg(test)]
fn distribute_seated(
    units: &[WorkUnit],
    configured: &[AgenticCli],
    session_id: &str,
    snapshot: Option<&SkillsSnapshot>,
    prior_benched: &[BenchedSeat],
    assurance: &crate::assurance::RunAssurance,
) -> anyhow::Result<Vec<Distribution>> {
    distribute_seated_bound(
        units,
        configured,
        session_id,
        snapshot,
        prior_benched,
        assurance,
        false,
    )
}

/// The routing core, honouring a bench set (F-7R2-006). Rules, in order:
///
/// SEAT IDENTITY, under every rule below (core#591): a roster seat key is an INSTANCE identity —
/// `claude` and `claude#2` are two seats running one cli — and it must be unique across the
/// roster, which is refused at entry if it is not (`refuse_duplicate_seat_keys`). Routing,
/// `assigned_cli` and the wire carry the INSTANCE; a predicate about the MODEL reads the cli key
/// behind it (`model_of`): `seat_is_claude`, and the `same_cli_instance` disclosure in rule 3.
///
/// 0. SEAT REQUIREMENT is per UNIT (F-E2E-011) — a Tool-executor unit (`tool_cmd`) is the engine's
///    own command and is handed to no seat. A plan whose EVERY unit is a tool therefore needs no
///    seat at all and is routed `tool` before any eligibility verdict — crew launches such a run
///    (`onboarding`: index + annotate) with `clis: []` by design (wicked-crew#533). Rules 1–4
///    apply once at least one planned unit needs a seat.
/// 1. ELIGIBILITY — the seats the launcher declared unusable (`health.usable == false`) and every
///    seat in `prior_benched` are set aside. An empty eligible set REFUSES the plan by name —
///    better than five human gates on dead seats.
/// 2. PICK (core#590 S5) — each seated unit takes the first of its candidate seats in roster order
///    (the eligible seats its skills admit, core#401): `RoutingInfo::Teamed`. No council, no
///    ballot, so no seat is benched here.
/// 3. EVALUATOR ≠ CREATOR — [`enforce_evaluator_distinct`] moves a review/test unit off a builder
///    seat onto a still-eligible seat its skills admit (`RoutingInfo::EvaluatorDistinct`). When a
///    BENCH leaves a review/test unit no seat distinct from its creator the plan is REFUSED
///    (`NoEligibleSeat`, core#560). A BENCH-FREE roster with no seat distinct from the builders
///    instead keeps the review/test unit on its creator seat: a one-seat roster, a roster whose
///    every seat was assigned a Build/Recon unit, or one whose only non-builder seats this unit's
///    skills refuse. That case is disclosed by the `distinctness_fallback: "creator_seat"` field
///    (core#461), not by `degraded_reason`; only the all-seats-built shape ALSO warns on stderr
///    (a one-seat roster never does — it had nothing to separate). A review/test unit that DID get
///    a seat distinct from every builder seat, but one running the same CLI (`claude#2` grading
///    `claude#1` — two seat INSTANCES of one cli, core#591), is disclosed by the same field as
///    `"same_cli_instance"`: instance-distinct, not model-distinct.
/// 4. `degraded_reason` names the bench on EVERY unit whenever eligible < configured, and the
///    whole bench rides each `Distribution` for the actor to persist.
///
/// A repo-bound launch can also reserve a judge for a guarded read-only report.
/// See [`report_gather_on_lead_for_judge`].
pub(crate) fn distribute_seated_bound(
    units: &[WorkUnit],
    configured: &[AgenticCli],
    session_id: &str,
    snapshot: Option<&SkillsSnapshot>,
    prior_benched: &[BenchedSeat],
    assurance: &crate::assurance::RunAssurance,
    repo_bound: bool,
) -> anyhow::Result<Vec<Distribution>> {
    // (core#591) BEFORE anything reads the roster: a duplicate seat key makes the launch template,
    // the evaluator≠creator fence and the seat's configuration home all ambiguous at once, and
    // none of the three says so. Refused, not disambiguated — a plan whose seat identities are
    // ambiguous is not a plan. Runs even for an all-tool plan: the roster is wrong either way.
    refuse_duplicate_seat_keys(configured)?;
    let mut benched: Vec<BenchedSeat> = prior_benched.to_vec();
    for seat in launcher_benched(configured) {
        crate::domain::bench_seat(&mut benched, seat);
    }
    // (F-E2E-011, rule 0) No planned unit needs a seat ⇒ nothing to pick and nothing to refuse:
    // every unit is routed `tool` here, before the eligibility verdict below can read an empty
    // roster as "every configured seat is benched" (a 1-second `sessionFailed` on every
    // onboarding run, with a "sign a seat in" remedy for a run that seats nobody). The bench still
    // rides every distribution, so a launcher-declared unusable seat is persisted exactly as it
    // would be for a seated plan.
    if units.iter().all(|u| u.tool_cmd.is_some()) {
        return Ok(units
            .iter()
            .map(|u| Distribution {
                benched: benched.clone(),
                ..tool_distribution(u)
            })
            .collect());
    }
    let eligible: Vec<AgenticCli> = eligible_seats(configured, &benched)
        .into_iter()
        .cloned()
        .collect();
    if eligible.is_empty() && configured.is_empty() {
        // An EMPTY roster with a unit that needs a seat is a configuration error, not a bench:
        // there is no seat to sign in, so the run fails as before (F-E2E-011: crew hands a
        // tool-only def `clis: []` by design; an agent unit on that roster is crew's bug).
        anyhow::bail!(
            "no eligible seat for {session_id}: every configured seat is benched — {} (sign a \
             seat in, or add one; routing to dead seats would only park the run at a human \
             gate per unit)",
            crate::domain::benched_summary(&benched, configured.len()).unwrap_or_default()
        );
    }
    if eligible.is_empty() {
        // (D-10) The SAME typed refusal the intake uses, with the bench as data: the actor's
        // `PlanFailed` arm parks the run at the cursor's `dead_seat` gate instead of failing it.
        return Err(crate::NoEligibleSeat {
            run_id: session_id.to_string(),
            benched: crate::domain::benched_summary(&benched, configured.len()).unwrap_or_default(),
            benched_seats: benched.clone(),
        }
        .into());
    }
    if benched.len() > prior_benched.len() {
        eprintln!(
            "wicked-core: distribution for {session_id} routes among {} of {} configured seats — {}",
            eligible.len(),
            configured.len(),
            crate::domain::benched_summary(&benched, configured.len()).unwrap_or_default()
        );
    }
    let clis: &[AgenticCli] = &eligible;
    // Plan-time refusal (core#401): a unit whose skills only a claude seat can be handed, on a
    // roster with none, is refused HERE — before any unit does work — naming the skill, its
    // portability and the seat kind required. The ladder would have refused the same unit by name
    // at launch; by then work may have been done and the escalation gate cannot retarget a seat,
    // so the run could only be cancelled.
    let mut candidates = seat_candidates(units, clis, snapshot)?;
    let reviewers: Vec<String> = units
        .iter()
        .filter(|u| u.auto_rework_on_fail)
        .filter_map(|u| u.reviewer_seat.clone())
        .collect();
    for (unit, candidates) in units.iter().zip(&mut candidates) {
        if !reviewers.is_empty() && crate::pipeline::authors_by_dispatch(unit) {
            let allowed = candidates
                .as_ref()
                .map_or(clis, |(seats, _)| seats)
                .iter()
                .filter(|seat| !is_party(&seat.key, &reviewers, clis))
                .cloned()
                .collect::<Vec<_>>();
            if allowed.is_empty() {
                anyhow::bail!(
                    "unit {} has no eligible author distinct from the selected reviewers",
                    unit.ord
                );
            }
            let why = candidates.as_ref().map_or_else(
                || "author distinct from the selected reviewers".to_string(),
                |(_, why)| why.clone(),
            );
            *candidates = Some((allowed, why));
        }
        let Some(key) = unit.reviewer_seat.as_deref() else {
            continue;
        };
        let admitted = candidates.as_ref().map_or(clis, |(seats, _)| seats);
        let seat = admitted
            .iter()
            .find(|seat| seat.key == key && !seat.headless_invocation.trim().is_empty());
        let Some(seat) = seat else {
            anyhow::bail!("unit {} requires reviewer CLI '{key}', which is unavailable or cannot run this review", unit.ord);
        };
        *candidates = Some((vec![seat.clone()], format!("selected reviewer CLI: {key}")));
    }
    // (core#590 S5, rule 2) The pick: deterministic, no council.
    let mut dists: Vec<Distribution> = units
        .iter()
        .zip(candidates.iter())
        .map(|(unit, candidates)| {
            if unit.tool_cmd.is_some() {
                return tool_distribution(unit);
            }
            match candidates {
                Some((admitted, why)) => Distribution {
                    seat_constraint: Some(why.clone()),
                    ..teamed_distribution(&governed_first(unit, admitted))
                },
                None => teamed_distribution(&governed_first(unit, clis)),
            }
        })
        .collect();
    let still_eligible: Vec<String> = clis.iter().map(|c| c.key.clone()).collect();
    let team_run = units.iter().any(|u| u.team_run);
    let pa = team_run
        .then(|| clis.first().map(|c| c.key.clone()))
        .flatten();
    // (DES-ASK-TEAM-CHAT-001 §4.1; DES-TEAMING-002 §8.1) The PA is the run's CREATOR seat: every
    // step it owns (`owner: pa`; not an evaluator — the fence below seats those distinctly — and
    // not a Tool) lands on it whatever order `governed_first` gave the unit's candidates, when the
    // PA admits the unit. The roster already has the pick first (`team_gate::pick_primary` rotated
    // it; a re-pick rotates it again), so `clis.first()` IS the pick.
    if let Some(pa) = pa.as_deref() {
        for ((u, d), cands) in units.iter().zip(dists.iter_mut()).zip(candidates.iter()) {
            if u.tool_cmd.is_some()
                || u.owner != crate::workflow::StepOwner::Pa
                || u.role == crate::workflow::PhaseRole::Evaluator
                || d.assigned_cli == pa
            {
                continue;
            }
            let admits = match cands {
                Some((eligible, _)) => eligible.iter().any(|c| c.key == pa),
                None => true,
            };
            if admits {
                d.assigned_invocation = invocation_of(clis, pa);
                d.routing = RoutingInfo::Teamed {
                    winner: pa.to_string(),
                };
                d.assigned_cli = pa.to_string();
            }
        }
    }
    // (DES-TEAMING-002 §8.8, seam T6) A member's step (`owner: team`) of a team run runs on a
    // MEMBER seat — never the PA's, the first eligible seat every PA step lands on. A
    // model-distinct seat first, then another instance. With none that admits the step (one
    // signed-in seat is the common case, and the built-in presets mark steps `owner: team`), the
    // step stays on the PA and says so on `unitDistributed.seatConstraint`; the actor then runs
    // it as the PA's own step (`team_gate::stamp_member_step`, `replanned`). Never silent.
    //
    // Placed BEFORE the evaluator≠creator fence (review round 2 on #628, D1): the fence reads
    // the builder seats, and a member build it did not see on its final seat would let a
    // review/test unit land on that very seat (codex grading codex's build). One ordering — the
    // fence judges final seats — not a second check.
    if team_run {
        let reserved = report_reviewer_to_reserve(units, clis, &candidates, assurance);
        // (judge starvation) A repo-bound 3-seat report keeps its member gather on the lead so an
        // evaluator AND a judge seat remain; never when the 2-seat reservation already applies.
        let judge_reserved = reserved.is_none()
            && report_gather_on_lead_for_judge(units, clis, &candidates, assurance, repo_bound);
        for ((u, d), cands) in units.iter().zip(dists.iter_mut()).zip(candidates.iter()) {
            let Some(pa) = pa.as_deref() else {
                break;
            };
            if u.tool_cmd.is_some()
                || u.owner != crate::workflow::StepOwner::Team
                || d.assigned_cli != pa
            {
                continue;
            }
            if let Some(reviewer) = reserved {
                let reason = format!(
                    "the lead gathers the sources and writes the report so {reviewer} can check it independently"
                );
                d.seat_constraint = Some(match d.seat_constraint.take() {
                    Some(prior) => format!("{prior}; {reason}"),
                    None => reason,
                });
                continue;
            }
            if judge_reserved {
                let reason =
                    "the lead gathers the sources and writes the report so one helper can \
                              check it independently and another can judge that check"
                        .to_string();
                d.seat_constraint = Some(match d.seat_constraint.take() {
                    Some(prior) => format!("{prior}; {reason}"),
                    None => reason,
                });
                continue;
            }
            let admits = |k: &&String| {
                k.as_str() != pa
                    && match cands {
                        Some((eligible, _)) => eligible.iter().any(|c| &c.key == *k),
                        None => true,
                    }
            };
            // (crew#477) A member BUILD step takes a seat that enforces governance before one
            // that does not; model-distinct first within each.
            let governs = |k: &&String| {
                !needs_governed_seat(u) || clis.iter().any(|c| &c.key == *k && seat_governs(c))
            };
            let model_distinct = |k: &&String| model_of(k) != model_of(pa);
            let pick = still_eligible
                .iter()
                .filter(admits)
                .find(|k| governs(k) && model_distinct(k))
                .or_else(|| still_eligible.iter().filter(admits).find(|k| governs(k)))
                .or_else(|| {
                    still_eligible
                        .iter()
                        .filter(admits)
                        .find(|k| model_distinct(k))
                })
                .or_else(|| still_eligible.iter().find(admits))
                .cloned();
            match pick {
                Some(k) => {
                    d.assigned_invocation = invocation_of(clis, &k);
                    d.routing = RoutingInfo::Teamed { winner: k.clone() };
                    d.assigned_cli = k;
                }
                None => {
                    let why = format!(
                        "member step: no signed-in seat distinct from the PA ({pa}) admits it, so \
                         it runs on the PA; add a signed-in {} to spread it",
                        next_instance_key(configured, model_of(pa))
                    );
                    d.seat_constraint = Some(match d.seat_constraint.take() {
                        Some(prior) => format!("{prior}; {why}"),
                        None => why,
                    });
                }
            }
        }
    }
    // (DES-TEAMING-002 §8.1, seam D1) A TEAM RUN — units of the run's composed per-run def,
    // stamped `team_run` at plan time — never grades on its creator seat and prefers a distinct
    // CLI over a second instance of the creator's.
    let stand_ins_on = crate::standin::active(assurance);
    let parties: &[String] = if stand_ins_on {
        &assurance.parties
    } else {
        &[]
    };
    // A strict prose run also needs the model-distinct pick. Every registered
    // definition sets structured_description on its first unit.
    let prose_review = crate::assurance::bom::requires_other(assurance)
        && matches!(units, [writer, check]
            if !writer.structured_description && check.catalog.as_deref() == Some("critique"));
    let (mut same_seat, same_cli_instance) = enforce_evaluator_distinct(
        units,
        &mut dists,
        &still_eligible,
        clis,
        &candidates,
        team_run || prose_review,
        pa.as_deref(),
        parties,
    );
    if units.iter().any(|u| u.reviewer_seat.is_some()) {
        let mut authors: Vec<String> = units
            .iter()
            .zip(&dists)
            .filter(|(u, _)| crate::pipeline::authors_by_dispatch(u))
            .map(|(_, d)| d.assigned_cli.clone())
            .collect();
        // A floor fix or retained edit can belong to a non-writing step.
        for unit in units.iter().filter(|u| u.tool_cmd.is_none()) {
            authors.extend(unit.authored_by.iter().cloned());
        }
        for (unit, dist) in units.iter().zip(&dists) {
            if let Some(key) = unit.reviewer_seat.as_deref() {
                if dist.assigned_cli != key
                    || same_seat.contains(&unit.ord)
                    || is_party(key, &authors, clis)
                {
                    anyhow::bail!("unit {} requires reviewer CLI '{key}', which must be distinct from the helpers that built its work", unit.ord);
                }
            }
        }
    }
    if crate::assurance::bom::requires_other(assurance) {
        if let Some(ord) = same_seat
            .iter()
            .chain(same_cli_instance.iter())
            .find(|ord| {
                units.iter().any(|u| {
                    u.ord == **ord
                        && u.tool_cmd.is_none()
                        && u.role == crate::workflow::PhaseRole::Evaluator
                })
            })
        {
            anyhow::bail!("{}", crate::assurance::bom::explanation(assurance, *ord));
        }
    }
    let allow_same_seat = !assurance.enforces(crate::assurance::DISTINCT_EVALUATOR)
        && (!team_run || assurance.reduced());
    // (DES-STANDIN-001 §3.2) On a stand-in-aware run, a review the fence could not seat
    // independently — the roster is too small, a bench emptied it, or every other seat is a
    // party — is filled by a stand-in with consent, and asks for consent without it. This
    // replaces the creator-seat fallback and both refusals below for that run; an unaware run
    // never reaches it (`stand_ins_on`), and a review the contract does not require stays on the
    // creator-seat disclosure as today.
    if stand_ins_on
        && !same_seat.is_empty()
        && (!benched.is_empty() || !allow_same_seat || !parties.is_empty())
    {
        let builders: std::collections::HashSet<String> = units
            .iter()
            .zip(dists.iter())
            .filter(|(u, _)| crate::pipeline::authors_by_dispatch(u))
            .map(|(_, d)| d.assigned_cli.clone())
            .collect();
        let mut taken = assurance.stand_ins.clone();
        let mut needed: Vec<(u32, crate::standin::Role, crate::standin::Reason)> = Vec::new();
        for (u, d) in units.iter().zip(dists.iter_mut()) {
            if u.tool_cmd.is_some() || !same_seat.contains(&u.ord) {
                continue;
            }
            // The seat the review stayed on passed the unit's own admission: it is the base.
            let base = wicked_apps_core::spawn::seat_id::credential(&d.assigned_cli).to_string();
            // A review kept off a party seat that built nothing here is the party exclusion's
            // stand-in; one that stayed on a builder seat is the evaluator's.
            let role = if is_party(&d.assigned_cli, parties, configured)
                && !builders.contains(&d.assigned_cli)
            {
                crate::standin::Role::PartyExcluded
            } else {
                crate::standin::Role::Evaluator
            };
            let reason = stand_in_reason(clis, configured, parties, 1, 0);
            match crate::standin::fill(crate::standin::FillRequest {
                role,
                need: 1,
                real: Vec::new(),
                bases: vec![base],
                builder_model: None,
                authorized: crate::standin::can_route(assurance, role),
                reason: reason.clone(),
                scope: crate::standin::BindingScope {
                    ord: Some(u.ord),
                    ..Default::default()
                },
                taken: &taken,
            }) {
                crate::standin::Fill::Seats { stand_ins, .. } => {
                    let mut b = stand_ins
                        .into_iter()
                        .next()
                        .expect("one stand-in asked for");
                    b.display = Some(crate::standin::display_name(configured, &b.base));
                    let worker_template = d.assigned_invocation.clone();
                    d.assigned_invocation = invocation_of(clis, &b.base);
                    // (c-xmodel-review) A base that declares `review_models` runs the stand-in on a model other
                    // than the one its template pins (the builder's), or the unit is refused: never the builder's.
                    if let Some(rec) = clis.iter().find(|c| c.key == b.base) {
                        match crate::standin::choose_model(rec) {
                            Ok(Some(choice)) => {
                                crate::standin::note_model(&mut b, &choice);
                                d.assigned_invocation = Some(choice.invocation);
                            }
                            Ok(None) => {
                                // A launch catalog supplies the alternative only on seats
                                // without a registry policy. A refused policy stays refused.
                                if let Some(template) = d.assigned_invocation.as_deref() {
                                    crate::standin::choose_review_model(
                                        assurance,
                                        &mut b,
                                        template,
                                        worker_template.as_deref(),
                                    );
                                    d.assigned_invocation =
                                        crate::standin::binding_invocation(&b, template);
                                }
                            }
                            Err(why) => {
                                return Err(crate::NoEligibleSeat {
                                    run_id: session_id.to_string(),
                                    benched: format!(
                                        "a stand-in check on another model is not possible for unit {}: {why}",
                                        u.ord
                                    ),
                                    benched_seats: benched.clone(),
                                }
                                .into());
                            }
                        }
                    }
                    d.routing = RoutingInfo::StandIn {
                        winner: b.key.clone(),
                        base: b.base.clone(),
                        role: b.role.as_str().to_string(),
                    };
                    d.assigned_cli = b.key.clone();
                    taken.push(b.clone());
                    d.stand_in = Some(b);
                }
                crate::standin::Fill::NeedConsent(s) => needed.push((u.ord, s.role, s.reason)),
                // Unreachable with a base in hand; refused below exactly as today if it ever is.
                crate::standin::Fill::NoUsableBase(..) => continue,
            }
            same_seat.retain(|o| *o != u.ord);
        }
        if let Some((_, role, reason)) = needed.first().cloned() {
            return Err(StandInNeeded {
                run_id: session_id.to_string(),
                ords: needed.iter().map(|(o, _, _)| *o).collect(),
                role,
                reason,
                benched_seats: benched.clone(),
            }
            .into());
        }
    }
    // (AC-3 / core#537, core#560) When a benched seat — from ANY source (launcher health probe,
    // or a worker transcript persisted on the session) — made evaluator≠creator unsatisfiable,
    // fail CLOSED: the operator must relaunch once the seat recovers. A silent creator_seat
    // fallback lets a compromised or broken seat evaluate its own work — the fence exists to
    // prevent that. A bench-free roster that is simply too small is unchanged: when benched is
    // empty, the condition is false and the pre-existing creator_seat fallback applies.
    if !same_seat.is_empty() && !benched.is_empty() {
        let blocked: Vec<u32> = units
            .iter()
            .filter(|u| u.tool_cmd.is_none() && same_seat.contains(&u.ord))
            .map(|u| u.ord)
            .collect();
        return Err(crate::NoEligibleSeat {
            run_id: session_id.to_string(),
            benched: format!(
                "evaluator\u{2260}creator unsatisfiable for unit(s) {:?}: distinct seat(s) \
                 benched; {}",
                blocked,
                crate::domain::benched_summary(&benched, configured.len()).unwrap_or_default()
            ),
            benched_seats: benched.clone(),
        }
        .into());
    }
    // (core#850, EX-01) A run whose assurance contract enforces `distinct_evaluator` refuses the
    // creator-seat fallback even on a BENCH-FREE roster: no distinct CLI and no usable second
    // instance ⇒ `NoEligibleSeat`, naming the units and the instance that would satisfy them. The
    // engine never mints or signs in an instance; the launcher adds the ones it has configured to
    // the roster. The fallback is admitted, and disclosed, only when the contract waives the
    // instrument: an explicit `reduced` launch, or — for a run that is not a team run — a workflow
    // that does not require it. (DES-TEAMING-002 §8.1, D1; core#991) A TEAM run takes it only from
    // the explicit `reduced` launch: a workflow that omits the instrument never makes a team run
    // grade its own work, and a reduced one-seat team run reviews on its creator seat.
    if !same_seat.is_empty() && !allow_same_seat {
        // Reached only BENCH-FREE (the bench arm above returned otherwise), so every configured
        // seat is usable: an instance the roster already holds is a builder or refused by the
        // unit's skills, and the remedy is a FRESH key. An unusable configured instance is named
        // by the bench arm instead (codex round 5 on #618).
        debug_assert!(benched.is_empty());
        let blocked: Vec<&WorkUnit> = units
            .iter()
            .filter(|u| u.tool_cmd.is_none() && same_seat.contains(&u.ord))
            .collect();
        let ords: Vec<u32> = blocked.iter().map(|u| u.ord).collect();
        let mut missing: Vec<String> = Vec::new();
        for (u, d) in units.iter().zip(dists.iter()) {
            if blocked.iter().any(|b| b.ord == u.ord) {
                let key = next_instance_key(configured, model_of(&d.assigned_cli));
                if !missing.contains(&key) {
                    missing.push(key);
                }
            }
        }
        return Err(crate::NoEligibleSeat {
            run_id: session_id.to_string(),
            benched: format!(
                "evaluator\u{2260}creator unsatisfiable for unit(s) {ords:?}: {} \u{2014} no \
                 seat distinct from the creator and no usable second instance (add a signed-in \
                 {} to the roster); the run requires a distinct evaluator ({}) \u{2014} launch \
                 with reduced assurance to let the creator's seat evaluate, disclosed on every \
                 receipt",
                if team_run { "team run" } else { "this run" },
                missing.join(" or "),
                crate::assurance::DISTINCT_EVALUATOR
            ),
            benched_seats: benched.clone(),
        }
        .into());
    }
    // (F-7R2-006 rule 4) `degradedReason` on EVERY unit whenever eligible < configured. The
    // evaluator≠creator fallback is a FIELD (core#461, core#591): `creator_seat` for a
    // review/test unit left on a seat that built what it checks (necessarily on a BENCH-FREE
    // roster — every bench-induced distinctness failure is refused above), `same_cli_instance`
    // for one on a distinct seat instance of a builder's own cli. `creator_seat` dominates;
    // `enforce_evaluator_distinct` returns the two sets already disjoint.
    let summary = crate::domain::benched_summary(&benched, configured.len());
    for (u, d) in units.iter().zip(dists.iter_mut()) {
        d.benched = benched.clone();
        d.distinctness_fallback = if u.tool_cmd.is_some() {
            None
        } else if same_seat.contains(&u.ord) {
            Some(DISTINCTNESS_FALLBACK_CREATOR_SEAT.to_string())
        } else if same_cli_instance.contains(&u.ord) {
            Some(DISTINCTNESS_FALLBACK_SAME_CLI_INSTANCE.to_string())
        } else {
            None
        };
        // (crew#477) A build unit left on a seat that does not enforce governance — no eligible
        // seat that does admits it — is DEGRADED, by name: its tool calls run unchecked, and the
        // operator reads that at the intake gate instead of after the unit has run.
        let ungoverned = (needs_governed_seat(u)
            && clis
                .iter()
                .any(|c| c.key == d.assigned_cli && !seat_governs(c)))
        .then(|| {
            // The walkthrough author is the other unit that needs a governed seat (WT-C1); name
            // the unit by what it is, never "build" for every one (WT-C2, Copilot on #691).
            let what = match u.catalog.as_deref() {
                Some(crate::walkthrough::PLAN_CATALOG) => crate::walkthrough::PLAN_CATALOG,
                _ => "build",
            };
            format!(
                "unit {} ({what}) runs on '{}', which does not enforce input governance \
                 (governance class none: no admitted ACP adapter and the OS-sandbox floor is \
                 refused or switched off): no eligible seat that enforces it admits this unit, \
                 so its tool calls run unchecked",
                u.ord, d.assigned_cli
            )
        });
        d.degraded_reason = match (&d.routing, summary.clone(), ungoverned) {
            (RoutingInfo::Tool, _, _) => None,
            (_, Some(bench), Some(gov)) => Some(format!("{bench}; {gov}")),
            (_, bench, gov) => bench.or(gov),
        };
        // (core#810) The unit's worker pool, judged on its FINAL seat (after the fence moved it).
        // A stand-in reviews alone: it is one binding, never a pool of seats.
        d.pool = if d.stand_in.is_some() {
            None
        } else {
            pool_seating(u, &d.assigned_cli, pa.as_deref(), &still_eligible, &benched)
        };
    }
    Ok(dists)
}

/// (core#810) [`pool_seating`] RE-DERIVED at dispatch, against the run's CURRENT seats: the
/// unit's `assigned_cli` as it stands (a failover, a bench reseat or an operator reassign may
/// have moved it since distribution), the roster minus every seat benched since (`clis` minus
/// `benched`, the failover ladder's rule), and the PA as the run recorded it (`primary`, else the
/// first eligible seat — distribution's rule). Pure; `None` for a pool of 1 or an unseated unit.
pub(crate) fn refill_pool(
    unit: &WorkUnit,
    clis: &[String],
    benched: &[BenchedSeat],
    primary: Option<&str>,
) -> Option<PoolSeating> {
    let creator = unit.assigned_cli.as_deref()?;
    let eligible: Vec<String> = clis
        .iter()
        .filter(|k| !benched.iter().any(|b| &b.cli == *k))
        .cloned()
        .collect();
    let pa = unit
        .team_run
        .then(|| primary.or(eligible.first().map(String::as_str)))
        .flatten();
    pool_seating(unit, creator, pa, &eligible, benched)
}

/// (core#810) Fill a unit's worker pool: ONE creator — the seat routing already gave the unit —
/// plus up to `pool − 1` MONITORS that watch its attempt. Never parallel creators.
///
/// The monitors come from the still-ELIGIBLE (signed-in, unbenched) seat instances only, each
/// distinct from the creator's instance and from the run's PA (which the team supervisor never
/// seats as a member): a model-distinct seat first, then another instance of the creator's cli,
/// roster order within each — the member-step pick's preference. The evaluator≠creator fence is
/// untouched: the creator here is the unit's final seat, and the supervisor re-checks at summon
/// that no member is the creator's instance (a later failover cannot slip one in unseen).
///
/// A pool larger than what is signed in is SEATED SHORT and disclosed — requested, seated, the
/// configured instances that are not signed in (`missing`), and why — never refused. Monitors
/// watch an attempt only on a TEAM run (the supervisor's bus); any other unit seats its creator
/// alone and says so. `None` for a pool of 1 and for a tool unit: nothing to disclose.
fn pool_seating(
    unit: &WorkUnit,
    creator: &str,
    pa: Option<&str>,
    eligible: &[String],
    benched: &[BenchedSeat],
) -> Option<PoolSeating> {
    let requested = unit.pool.unwrap_or(1);
    if unit.tool_cmd.is_some() || requested <= 1 {
        return None;
    }
    let distinct = |k: &str| monitor_seat_admitted(k, creator, pa);
    let monitors: Vec<String> = if unit.team_run {
        let (model_distinct, same_cli): (Vec<&String>, Vec<&String>) = eligible
            .iter()
            .filter(|k| distinct(k))
            .partition(|k| model_of(k) != model_of(creator));
        model_distinct
            .into_iter()
            .chain(same_cli)
            .take(usize::from(requested - 1))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let seated = 1 + u8::try_from(monitors.len()).unwrap_or(u8::MAX - 1);
    if seated >= requested {
        return Some(PoolSeating {
            requested,
            seated,
            monitors,
            missing: Vec::new(),
            shortfall: None,
        });
    }
    if !unit.team_run {
        return Some(PoolSeating {
            requested,
            seated,
            monitors,
            missing: Vec::new(),
            shortfall: Some(format!(
                "pool {requested}, seated 1: monitors watch an attempt only on a team run (a \
                 catalog-composed plan), so unit {} runs on its creator '{creator}' alone",
                unit.ord
            )),
        });
    }
    let mut missing: Vec<String> = Vec::new();
    for b in benched {
        if distinct(&b.cli) && !missing.contains(&b.cli) {
            missing.push(b.cli.clone());
        }
    }
    let remedy = if missing.is_empty() {
        "declare and sign in another seat instance (e.g. claude#2) to fill it".to_string()
    } else {
        format!("not signed in: {}", missing.join(", "))
    };
    Some(PoolSeating {
        requested,
        seated,
        shortfall: Some(format!(
            "pool {requested}, seated {seated}: {} signed-in seat instance(s) distinct from the \
             creator '{creator}'{} — the run continues short; {remedy}",
            monitors.len(),
            pa.filter(|p| *p != creator)
                .map(|p| format!(" and the PA '{p}'"))
                .unwrap_or_default(),
        )),
        monitors,
        missing,
    })
}

/// The first seat-instance key of `cli` (`<cli>#2`, `<cli>#3`, …) the roster does not already
/// hold: the instance a refused team run names as its remedy (DES-TEAMING-002 §8.1).
fn next_instance_key(configured: &[AgenticCli], cli: &str) -> String {
    (2u32..)
        .map(|n| format!("{cli}#{n}"))
        .find(|k| !configured.iter().any(|c| &c.key == k))
        .expect("an unbounded range always yields a free key")
}

/// The candidate seats of every unit (positionally aligned), narrowed by what its skills admit
/// (core#401): a unit whose `skill_ref` — or a transitive mandate — is `portable: false` in the
/// handed snapshot, or whose root is the Claude-only live-cache fallback, may be seated only on a
/// claude seat ([`crate::skills_snapshot::seat_requirement`]); every other unit, and every tool
/// unit, is unconstrained. A roster with NO eligible seat for such a unit is refused here, by
/// name — the plan-time half of the refusal `admit_refs` would otherwise make at launch.
fn seat_candidates(
    units: &[WorkUnit],
    clis: &[AgenticCli],
    snapshot: Option<&SkillsSnapshot>,
) -> Result<Vec<Candidates>, SkillsError> {
    let Some(snapshot) = snapshot else {
        return Ok(units.iter().map(|_| None).collect());
    };
    // The eligible claude seats depend on the roster alone, never on the unit, so they are judged
    // ONCE per call: the first Claude-only unit resolves every seat on both carriers (each a read
    // of the merged registry) and every later one reuses that verdict — not once per unit per
    // seat, so a `clis.toml` that changes under one distribution cannot hand two of its units two
    // different rosters (Copilot, #402 review pass 4).
    let mut eligible_claude: Option<Vec<AgenticCli>> = None;
    units
        .iter()
        .map(|u| {
            if u.tool_cmd.is_some() {
                return Ok(None);
            }
            match crate::skills_snapshot::seat_requirement(snapshot, u.skill_ref.as_deref()) {
                SeatRequirement::Any => Ok(None),
                SeatRequirement::ClaudeOnly { skills, why } => {
                    let eligible = eligible_claude
                        .get_or_insert_with(|| {
                            clis.iter()
                                .filter(|c| seat_is_claude(clis, &c.key))
                                .cloned()
                                .collect()
                        })
                        .clone();
                    if eligible.is_empty() {
                        return Err(SkillsError::NoEligibleSeat {
                            ord: u.ord,
                            skills,
                            required_seat: NONPORTABLE_SEAT,
                            roster: clis.iter().map(|c| c.key.clone()).collect(),
                            why,
                        });
                    }
                    Ok(Some((eligible, why)))
                }
            }
        })
        .collect()
}

/// Whether the roster seat `key` may take `unit` as far as its skills say (core#401), judged the
/// way routing judged it: a unit whose skills are Claude-only goes only to a claude seat; every
/// other unit, and a tool unit, goes anywhere. For a MID-RUN re-seat (`actor::reseat_off_benched_seat`),
/// where the distribution's own candidate list is gone: `clis` is the registry roster the run
/// resolves invocations from. With no skills snapshot to judge against, the unit is unconstrained,
/// exactly as routing treats it. `invocation` is the template the unit WILL carry on that seat, so
/// the wrapped carrier's identity is judged on what will actually run (the [`seat_is_claude`] rule).
pub(crate) fn seat_admits_unit(unit: &WorkUnit, key: &str, invocation: Option<String>) -> bool {
    if unit.tool_cmd.is_some() {
        return true;
    }
    reviewer_mismatch(unit, key).is_none()
        && seat_admits_skill(unit.skill_ref.as_deref(), key, invocation)
}

/// The requested reviewer is an exact seat. Another instance or a stand-in
/// cannot fill an explicit choice. Return the requested key for refusal messages.
pub(crate) fn reviewer_mismatch<'a>(unit: &'a WorkUnit, key: &str) -> Option<&'a str> {
    unit.reviewer_seat.as_deref().filter(|seat| *seat != key)
}

/// [`seat_admits_unit`] for a skill-bearing unit, by its skill alone: no skill, no routing
/// snapshot, or a skill every seat may run admits the seat; a Claude-only skill admits a claude
/// seat only.
pub(crate) fn seat_admits_skill(
    skill_ref: Option<&str>,
    key: &str,
    invocation: Option<String>,
) -> bool {
    if skill_ref.is_none_or(str::is_empty) {
        return true;
    }
    seat_admits_skill_against(
        crate::skills_snapshot::routing_snapshot().as_ref(),
        skill_ref,
        key,
        invocation,
    )
}

/// (crew Agents page A4) The QE reviewer's admission for a ROSTER seat, against a resolved routing
/// snapshot. The roster's template is read the way the reviewer candidates read a run's
/// ([`invocation_of`]): a blank template is no template. Only this outside entry normalizes — the
/// engine's own callers keep their exact values (a mid-run reseat judges the raw registry template).
pub(crate) fn qe_reviewer_admitted_against(
    snapshot: Option<&crate::skills_snapshot::SkillsSnapshot>,
    key: &str,
    invocation: Option<String>,
) -> bool {
    let invocation = invocation.filter(|s| !s.trim().is_empty());
    seat_admits_skill_against(
        snapshot,
        Some(crate::execute_wrapped::QE_SKILL),
        key,
        invocation,
    )
}

/// [`seat_admits_skill`] against an already-resolved routing snapshot (`None`: no root, so the
/// seat is unconstrained).
pub(crate) fn seat_admits_skill_against(
    snapshot: Option<&crate::skills_snapshot::SkillsSnapshot>,
    skill_ref: Option<&str>,
    key: &str,
    invocation: Option<String>,
) -> bool {
    let Some(snapshot) = snapshot else {
        return true;
    };
    match crate::skills_snapshot::seat_requirement(snapshot, skill_ref) {
        SeatRequirement::Any => true,
        SeatRequirement::ClaudeOnly { .. } => seat_runs_claude(key, invocation),
    }
}

#[cfg(test)]
thread_local! {
    /// Test-only: how many seat judgements [`seat_is_claude`] has made on THIS thread.
    /// [`seat_candidates`] judges on its caller's thread, so a test reads exactly its own pass —
    /// each roster seat once, not once per unit per seat.
    static SEAT_JUDGEMENTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Is the roster seat `key` one the delivery can hand a NON-PORTABLE skill to — a claude seat on
/// BOTH carriers (design v3.2 §3)? Judged by the SAME resolutions the two runners make at launch
/// (#402 review pass 2), never by the roster record's own fields: the ACP carrier reloads the
/// MERGED registry by key and judges that record's `binary` (`acp_runner::acp_seat_identity`);
/// the wrapped carrier judges the first token of the template the unit will carry — this
/// roster's template for the key (its `assigned_invocation`), else the registry's, else the key
/// (`execute_wrapped::wrapped_seat_identity`). Both must say claude: the routing cannot know
/// which carrier a launch takes (ACP first, the wrapped runner as its fallback), and a seat the
/// operator's `clis.toml` re-points at another carrier — or a roster record keyed `claude` whose
/// template runs something else — is exactly the seat the ladder would refuse mid-run. A seat the
/// two carriers would disagree about is therefore refused loudly at plan time, not seated.
/// (core#591) `key` is a seat INSTANCE key; both identity resolvers are asked about the seat's
/// CLI ([`model_of`]), because this predicate is about the MODEL — whether the ladder would refuse
/// a Claude-only unit on this seat. Reading the registry by the instance key would find no record
/// for `claude#2` and classify a claude instance as `Other`, so a second claude instance could
/// never take a Claude-only review. The INVOCATION stays the instance's own (`invocation_of(clis,
/// key)`): what the seat EXECUTES is per-instance, what it IS is per-cli.
fn seat_is_claude(clis: &[AgenticCli], key: &str) -> bool {
    #[cfg(test)]
    SEAT_JUDGEMENTS.with(|n| n.set(n.get() + 1));
    seat_runs_claude(key, invocation_of(clis, key))
}

/// [`seat_is_claude`]'s judgement for one seat and the template it will run: both carriers'
/// identity resolutions must say claude.
fn seat_runs_claude(key: &str, invocation: Option<String>) -> bool {
    use crate::skills_snapshot::WorkerCli;
    let cli_key = model_of(key);
    let acp = crate::acp_runner::acp_seat_identity(cli_key);
    let wrapped = crate::execute_wrapped::wrapped_seat_identity(cli_key, invocation);
    matches!(acp, WorkerCli::Claude) && matches!(wrapped, WorkerCli::Claude)
}

/// METHODOLOGY: evaluator ≠ creator. A REVIEW/TEST unit must not run on a CLI that produced the work
/// it checks, so after distribution we reassign any review/test unit whose routed CLI matches
/// a build/recon CLI to a roster seat NOT used for building (when the roster has the seats to do so)
/// — a seat the unit's skills ADMIT (core#401): a Claude-only review unit is never moved onto a seat
/// the ladder would refuse it on; with no such alternative it stays where routing put it.
/// Returns TWO ord sets (core#591):
///
/// * `same_seat` — the review/test units that STAY on a builder seat because no eligible seat
///   distinct from the builders admits them (F-7R3-001). The caller REFUSES the plan when a bench
///   is what emptied the pool (`NoEligibleSeat`, core#560): the run parks at the dead-seat gate
///   instead of executing, so there is no per-unit disclosure to make. On a BENCH-FREE roster it
///   keeps the unit where it is and sets `distinctness_fallback: "creator_seat"` instead.
/// * `same_cli_instance` — the review/test units that ARE on a seat distinct from every builder
///   SEAT, but whose seat runs the same CLI as a builder (`claude#2` grading `claude#1`'s work).
///   The separation is real but partial: no context contamination, the same model-level blind
///   spots. The caller discloses it as `distinctness_fallback: "same_cli_instance"`. Disjoint from
///   `same_seat` by construction — a unit still on a builder seat is in `same_seat` only.
///
/// Seats are compared by INSTANCE key for the reassignment (two instances of one cli ARE two
/// seats, and pooling them is the point of core#591) and by CLI key ([`model_of`]) for the
/// disclosure, because that is the axis the disclosure is about.
#[allow(clippy::too_many_arguments)]
fn enforce_evaluator_distinct(
    units: &[WorkUnit],
    dists: &mut [Distribution],
    roster_keys: &[String],
    clis: &[AgenticCli],
    candidates: &[Candidates],
    // (DES-TEAMING-002 §8.1) A team run takes a MODEL-distinct seat first and a second instance
    // of a builder's cli only when no model-distinct seat admits the unit. `false` keeps today's
    // roster-order pick.
    prefer_model_distinct: bool,
    // (DES-TEAMING-002 §8.8) A team run's PA seat: a member's own step (`owner: team`) the fence
    // moves is never moved onto it — a member step is never the PA's.
    team_pa: Option<&str>,
    // (DES-STANDIN-001 §3.8) A stand-in-aware run's parties: never seated for real on a review or
    // test unit. Empty on every other run, which keeps today's fence exactly.
    parties: &[String],
) -> (Vec<u32>, Vec<u32>) {
    use crate::domain::StageKind;
    let mut same_seat: Vec<u32> = Vec::new();
    let builder_clis: std::collections::HashSet<String> = units
        .iter()
        .zip(dists.iter())
        // A TOOL unit is no creator seat: its `assigned_cli` is its own program token
        // (`tool_distribution`), which may spell a seat key (`claude --version`) — D1 review.
        // Review and Test may themselves write. Their initial picks are provisional.
        // Count their final seats only as authors for subsequent checks.
        .filter(|(u, _)| {
            !matches!(u.stage, StageKind::Review | StageKind::Test)
                && crate::pipeline::authors_by_dispatch(u)
        })
        .map(|(_, d)| d.assigned_cli.clone())
        .collect();
    // The MODELS behind those seats — `{claude}` for builders on `claude#1` and `claude#2` alike.
    let builder_models: std::collections::HashSet<&str> =
        builder_clis.iter().map(|k| model_of(k)).collect();
    // Authors and report gatherers follow each earlier step's final seating.
    let mut seated_units: Vec<WorkUnit> = units
        .iter()
        .zip(dists.iter())
        .map(|(u, d)| {
            let mut seated = u.clone();
            seated.assigned_cli = Some(d.assigned_cli.clone());
            seated
        })
        .collect();
    // Warn when every roster seat is a builder CLI so operators can detect degraded separation.
    // `find` below will return `None` for every Review/Test unit in this configuration, leaving
    // them on their original (builder) CLI with no routing change — silently, unless we speak up.
    // A SINGLE-seat roster never warns: it has nothing to separate and never did (review F2 on
    // #452 — main's `len() < 2` guard, kept as `warns_about_missing_evaluator_seat`).
    if warns_about_missing_evaluator_seat(roster_keys, &builder_clis) {
        let review_test_affected = units.iter().zip(dists.iter()).any(|(u, d)| {
            u.tool_cmd.is_none()
                && matches!(u.stage, StageKind::Review | StageKind::Test)
                && builder_clis.contains(&d.assigned_cli)
        });
        if review_test_affected {
            eprintln!(
                "wicked-core: evaluator\u{2260}creator separation cannot be enforced: all roster \
                 seats are assigned Build/Recon phases; Review/Test phases will use builder CLIs. \
                 Consider adding a dedicated evaluator seat."
            );
        }
    }
    for (ix, ((u, d), candidates)) in units
        .iter()
        .zip(dists.iter_mut())
        .zip(candidates.iter())
        .enumerate()
    {
        if u.tool_cmd.is_some() {
            continue; // Tool phases have no CLI to distinct
        }
        let gathered = crate::pipeline::work_authors(&seated_units, u.ord);
        let forbidden = |k: &String| {
            !evaluator_seat_admitted(k, &|b| builder_clis.contains(b), parties, clis)
                || gathered.contains(k)
                || (crate::plan::is_report_check(u)
                    && !clis.iter().any(|candidate| {
                        &candidate.key == k
                            && gathered.iter().all(|author| {
                                clis.iter().any(|writer| {
                                    &writer.key == author
                                        && crate::assurance::review::report_reviewer(
                                            writer, candidate,
                                        )
                                })
                            })
                    }))
        };
        if matches!(u.stage, StageKind::Review | StageKind::Test) && forbidden(&d.assigned_cli) {
            let admits = |k: &String| match candidates {
                Some((eligible, _)) => eligible.iter().any(|c| &c.key == k),
                None => true,
            };
            let member_step = u.owner == crate::workflow::StepOwner::Team;
            let distinct = |k: &&String| {
                !forbidden(k)
                    && admits(k)
                    && !(member_step && team_pa.is_some_and(|pa| pa == k.as_str()))
            };
            let model_distinct = prefer_model_distinct
                .then(|| {
                    roster_keys.iter().filter(distinct).find(|k| {
                        !builder_models.contains(model_of(k))
                            && !gathered.iter().any(|g| model_of(g) == model_of(k))
                    })
                })
                .flatten();
            match model_distinct.or_else(|| roster_keys.iter().find(distinct)) {
                Some(alt) => {
                    let was = std::mem::replace(&mut d.assigned_cli, alt.clone());
                    d.assigned_invocation = invocation_of(clis, alt);
                    d.routing = RoutingInfo::EvaluatorDistinct {
                        winner: alt.clone(),
                        was,
                    };
                }
                None => same_seat.push(u.ord),
            }
        }
        seated_units[ix].assigned_cli = Some(d.assigned_cli.clone());
    }
    // (core#591) The disclosure pass, over the FINAL seats — it must see where each review/test
    // unit actually landed, whether routing put it there or the reassignment above did. A unit
    // on a seat distinct from every builder SEAT whose CLI is nonetheless a builder's CLI is
    // instance-distinct, not model-distinct, and the operator must be able to see that on the
    // wire. `same_seat` units are excluded: `creator_seat` is the stronger, dominating disclosure.
    //
    // `!builder_clis.contains(&d.assigned_cli)` is not redundant with `!same_seat.contains(&u.ord)`:
    // the loop above zips `units` with `candidates`, so a unit past the end of a SHORTER
    // `candidates` is never visited by it and can sit on a builder seat without being in
    // `same_seat`. Stating the condition here makes the predicate mean what it says — a seat
    // distinct from every builder SEAT — instead of inheriting that from another loop's bounds.
    let same_cli_instance: Vec<u32> = units
        .iter()
        .zip(dists.iter())
        .zip(
            units
                .iter()
                .map(|u| crate::pipeline::work_authors(&seated_units, u.ord)),
        )
        .filter(|((u, d), gathered)| {
            let model = model_of(&d.assigned_cli);
            u.tool_cmd.is_none()
                && matches!(u.stage, StageKind::Review | StageKind::Test)
                && !same_seat.contains(&u.ord)
                && !builder_clis.contains(&d.assigned_cli)
                && !gathered.contains(&d.assigned_cli)
                && (builder_models.contains(model) || gathered.iter().any(|g| model_of(g) == model))
        })
        .map(|((u, _), _)| u.ord)
        .collect();
    (same_seat, same_cli_instance)
}

/// (core#1847) The evaluator gate's admission of one seat, shared with the launch preflight
/// (`independence::independence_preflight_in`): never a seat that built the work (by SEAT key, so a
/// configured second instance `claude#2` of a `claude` builder is admitted and disclosed
/// `same_cli_instance`), never one of a stand-in-aware run's parties. The per-unit report
/// gatherers are excluded on top, at the gate only (no report exists at launch).
pub(crate) fn evaluator_seat_admitted(
    k: &str,
    is_builder: &dyn Fn(&str) -> bool,
    parties: &[String],
    records: &[AgenticCli],
) -> bool {
    !is_builder(k) && !is_party(k, parties, records)
}

/// (core#1847) The worker pool's admission of one monitor, shared with the launch preflight: a
/// seat instance distinct from the unit's creator and from the run's PA.
pub(crate) fn monitor_seat_admitted(k: &str, creator: &str, pa: Option<&str>) -> bool {
    k != creator && Some(k) != pa
}

/// (DES-STANDIN-001 §3.8, rev 3.1) Whether seat `k` is one of the run's parties. A party matches by
/// key, by CLI key (`claude#2` and `claude` are one CLI) or by the binary its record runs
/// (`validator::excluded_identity` over `records`), so an alias record `reviewer` that invokes
/// `claude` is a `claude` party too: the preflight's `Named` rule. Empty `parties` (every run not
/// launched stand-in-aware) is never a party.
pub(crate) fn is_party(k: &str, parties: &[String], records: &[AgenticCli]) -> bool {
    use wicked_apps_core::spawn::seat_id::{credential, family};
    if parties.is_empty() {
        return false;
    }
    let k = credential(k);
    let id = crate::validator::excluded_identity(k, records);
    parties.iter().any(|p| {
        p == k
            || family(p) == family(k)
            || (!id.is_empty() && crate::validator::excluded_identity(p, records) == id)
    })
}

/// (DES-STANDIN-001 §3.7) Why a review is short, as data: every usable seat a party, one
/// signed-in helper, or fewer helpers than the job needs.
fn stand_in_reason(
    clis: &[AgenticCli],
    configured: &[AgenticCli],
    parties: &[String],
    need: usize,
    have: usize,
) -> crate::standin::Reason {
    let display = |k: &str| {
        configured
            .iter()
            .find(|c| c.key == k)
            .map(|c| c.display_name.clone())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| k.to_string())
    };
    if !parties.is_empty() && clis.iter().all(|c| is_party(&c.key, parties, configured)) {
        return crate::standin::Reason::AllParties {
            seats: clis.iter().map(|c| display(&c.key)).collect(),
        };
    }
    match clis {
        [only] => crate::standin::Reason::OnlyOneHelper {
            cli: display(&only.key),
        },
        _ => crate::standin::Reason::HelpersShort {
            signed_in: clis.len(),
            need,
            have,
        },
    }
}

/// (DES-STANDIN-001 §3.2) A plan whose review cannot be seated independently and that no one has
/// consented to stand in for: the run parks at the `stand_in_needed` gate on the first blocked
/// unit, with the pending check persisted, instead of failing. Typed, so the `PlanFailed` arm
/// can tell it from a bench.
#[derive(Debug)]
pub struct StandInNeeded {
    pub run_id: String,
    pub ords: Vec<u32>,
    pub role: crate::standin::Role,
    pub reason: crate::standin::Reason,
    pub benched_seats: Vec<BenchedSeat>,
}

impl std::fmt::Display for StandInNeeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} for unit(s) {:?} of {} has no independent helper ({}): use a stand-in, or sign \
             another helper in and retry",
            self.role.words(),
            self.ords,
            self.run_id,
            self.reason.words()
        )
    }
}

impl std::error::Error for StandInNeeded {}

/// Whether [`enforce_evaluator_distinct`] warns that evaluator≠creator cannot be enforced: a
/// roster of TWO or more seats, every one of which built. One seat has nothing to separate and
/// stays silent — main's `len() < 2` guard, kept (review F2 on #452).
fn warns_about_missing_evaluator_seat(
    roster_keys: &[String],
    builder_clis: &std::collections::HashSet<String>,
) -> bool {
    roster_keys.len() >= 2 && roster_keys.iter().all(|k| builder_clis.contains(k))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wicked_council::types::{Category, Confidence, InputMode};

    /// core#572: a ballot-only seat (`seat_eligible_for_work = false`) is no seat for work —
    /// not routed, not the evaluator the fence moves a review onto, not a failover pick.
    #[test]
    fn a_ballot_only_seat_is_never_eligible_for_work() {
        let mut ballot_only = seat("b");
        ballot_only.seat_eligible_for_work = false;
        let roster = [seat("a"), ballot_only, seat("c")];
        let keys: Vec<&str> = eligible_seats(&roster, &[])
            .iter()
            .map(|c| c.key.as_str())
            .collect();
        assert_eq!(keys, ["a", "c"]);
    }

    /// core#1103: an agy seat is routable only on a launcher reading that says it is usable. No
    /// reading (unproven) and a signed-out one are never eligible (so never seated, never a failover
    /// or judge target); every other seat keeps "no reading = usable".
    #[test]
    fn an_agy_seat_is_eligible_only_on_a_usable_health_reading() {
        let unproven = seat("agy");
        let mut signed_out = seat("agy#2");
        signed_out.health = Some(wicked_council::types::SeatHealth::unusable("signed out"));
        let mut proven = seat("agy#3");
        proven.health = Some(wicked_council::types::SeatHealth::usable());
        let plain = seat("codex");
        let pool = [unproven, signed_out, proven, plain];
        let keys: Vec<&str> = eligible_seats(&pool, &[])
            .iter()
            .map(|c| c.key.as_str())
            .collect();
        assert_eq!(keys, ["agy#3", "codex"]);
    }

    #[test]
    fn seat_availability_preserves_unknown_health_and_bench_precedence() {
        let ready = SeatHealth::usable();
        let down = SeatHealth::unusable("signed out");
        for (key, unknown) in [
            ("codex", true),
            ("claude#2", true),
            ("agy", false),
            ("agy#2", false),
        ] {
            assert_eq!(seat_available(key, None, false), unknown);
            assert!(seat_available(key, Some(&ready), false));
            assert!(!seat_available(key, Some(&down), false));
            for reading in [None, Some(&ready), Some(&down)] {
                assert!(!seat_available(key, reading, true));
            }
        }
    }

    #[test]
    fn explicit_reviewer_requires_the_exact_instance_for_agent_work() {
        let mut unit = WorkUnit::pending("r:check", "r", 1, "check");
        assert!(seat_admits_unit(&unit, "other", None));
        unit.reviewer_seat = Some("claude#2".into());
        assert!(seat_admits_unit(&unit, "claude#2", None));
        for other in ["claude", "claude#3", "claude#2~1"] {
            assert!(!seat_admits_unit(&unit, other, None));
        }
        unit.tool_cmd = Some(vec!["true".into()]);
        assert!(seat_admits_unit(&unit, "other", None));
    }

    fn seat(key: &str) -> AgenticCli {
        AgenticCli {
            key: key.into(),
            display_name: key.into(),
            binary: "unused".into(),
            headless_invocation: format!("run-{key} {{PROMPT}}"),
            category: Category::default(),
            input_mode: InputMode::default(),
            version_probe: vec![],
            trust_flags: vec![],
            alt_binaries: vec![],
            confidence: Confidence::default(),
            enabled_for_council: true,
            seat_eligible_for_work: true,
            // (crew#477) A stub seat ENFORCES input governance (an admitted ACP adapter), so the
            // routing these tests pin is roster order; the governance preference has its own
            // tests below, on seats that do not.
            acp: Some(wicked_council::types::AcpConfig {
                binary: format!("{key}-acp"),
                start_args: vec![],
                transport: Default::default(),
                auth_method: None,
                acp_input_governance: true,
                os_sandbox: false,
                acp_governance_env: None,
                verified_version: None,
                governance_floor: None,
            }),
            capabilities: Some(format!("{key} capabilities")),
            login_invocation: None,
            logout_invocation: None,
            governance_class: None,
            credential: None,
            free_tier: None,
            review_models: vec![],
            health: None,
        }
    }

    /// A seat whose INVOCATION execs `claude` — the carrier identity the runners judge.
    fn claude_seat(key: &str) -> AgenticCli {
        let mut c = seat(key);
        c.binary = "claude".into();
        c.headless_invocation = "claude -p {PROMPT}".into();
        c.trust_flags = vec!["--dangerously-skip-permissions".into()];
        c
    }

    // ── Seat selection honours skill portability (core#401) ────────────────────────────────

    use crate::domain::StageKind;
    use crate::skills_snapshot::test_support::{
        gen_dir, live_root, load, scratch, snapshot_root_with,
    };

    /// A roster seat whose record AND template both run `binary` — a claude seat when `binary` is
    /// `claude`, exactly as both runners would judge it at launch.
    fn seat_running(key: &str, binary: &str) -> AgenticCli {
        AgenticCli {
            binary: binary.into(),
            headless_invocation: format!("{binary} -p {{PROMPT}}"),
            ..seat(key)
        }
    }

    /// A unit at `ord` carrying `skill_ref`.
    fn skilled(ord: u32, skill_ref: &str) -> WorkUnit {
        let mut u = WorkUnit::pending(format!("u{ord}"), "s1", ord, format!("Unit {ord}"));
        u.skill_ref = Some(skill_ref.to_string());
        u
    }

    fn selected_review_plan(step: &str, writes: bool) -> Vec<WorkUnit> {
        let plan: crate::plan::PlanSteps = serde_json::from_value(serde_json::json!({"steps": [
            {"catalog":"build", "id":"build"},
            {"catalog":step, "id":"check", "executes_code":writes},
            {"catalog":"critique", "id":"helper-gate-1", "reviewer_seat":"codex",
             "auto_rework_on_fail":true, "depends_on":["build", "check"]}
        ]}))
        .unwrap();
        let catalog = crate::catalog::catalog();
        assert_eq!(
            crate::plan::is_creator_step(catalog, &plan.steps[1]),
            writes
        );
        let def = crate::plan::compose(catalog, &plan).unwrap();
        let mut units = crate::plan::plan_from_def(&def, "implement", "pick");
        for u in &mut units {
            u.team_run = true;
        }
        units
    }

    fn selected_review_roster() -> [AgenticCli; 3] {
        [
            seat_running("claude", "claude"),
            seat_running("codex", "codex"),
            seat_running("pi", "pi"),
        ]
    }

    #[test]
    fn selected_reviewer_stays_off_a_writing_check_with_three_seats() {
        let roster = selected_review_roster();
        let assurance = crate::assurance::RunAssurance::new(None, false);
        for step in ["test", "review"] {
            let mut units = selected_review_plan(step, true);
            let route = |units: &[WorkUnit]| {
                distribute_seated(units, &roster, "pick", None, &[], &assurance)
            };
            let plan = route(&units).unwrap();
            assert_eq!(seats_of(&plan), ["claude", "pi", "codex"], "{step}");
            units[1].authored_by.push("codex".into());
            let conflict = route(&units).unwrap_err();
            assert!(conflict.to_string().contains("distinct from the helpers"));
        }
    }

    #[test]
    fn selected_reviewer_refuses_two_seats_when_the_check_must_write() {
        let roster = selected_review_roster();
        let assurance = crate::assurance::RunAssurance::new(None, false);
        for step in ["test", "review"] {
            let units = selected_review_plan(step, true);
            let route = |pool: &[AgenticCli]| {
                distribute_seated(&units, pool, "pick", None, &[], &assurance)
            };
            let two = route(&roster[..2]).unwrap_err();
            assert!(two.downcast_ref::<crate::NoEligibleSeat>().is_some());
            let only_reviewer = route(&roster[1..2]).unwrap_err();
            assert!(only_reviewer.to_string().contains("no eligible author"));
        }
    }

    #[test]
    fn selected_reviewer_can_still_run_a_read_only_check() {
        let roster = selected_review_roster();
        for step in ["test", "review"] {
            let mut units = selected_review_plan(step, false);
            let plan = distribute_units_against(&units, &roster[..2], "pick", None).unwrap();
            assert_eq!(seats_of(&plan), ["claude", "codex", "codex"], "{step}");
            assert!(!crate::pipeline::authors_by_dispatch(&units[1]));

            // A clean read can share the reviewer. A recorded fix cannot.
            units[1].authored_by.push("codex".into());
            let conflict = distribute_units_against(&units, &roster, "pick", None).unwrap_err();
            assert!(conflict.to_string().contains("distinct from the helpers"));
        }
    }

    #[test]
    fn selected_reviewers_run_in_order_without_substitution_or_self_review() {
        use crate::workflow::PhaseRole;
        let mut author = WorkUnit::pending("build", "pick", 1, "Build");
        author.stage = StageKind::Build;
        author.role = PhaseRole::Creator;
        let mut review_a = WorkUnit::pending("first-review", "pick", 2, "Review first");
        review_a.stage = StageKind::Review;
        review_a.role = PhaseRole::Evaluator;
        review_a.reviewer_seat = Some("pi".into());
        let mut review_b = review_a.clone();
        review_b.id = "second-review".into();
        review_b.ord = 3;
        review_b.reviewer_seat = Some("codex".into());
        let roster = [
            seat_running("claude", "claude"),
            seat_running("codex", "codex"),
            seat_running("pi", "pi"),
        ];
        let mut steps = [author, review_a, review_b];
        let routed = distribute_units_against(&steps, &roster, "pick", None).unwrap();
        let keys: Vec<_> = routed.iter().map(|u| u.assigned_cli.as_str()).collect();
        assert_eq!(keys, ["claude", "pi", "codex"]);
        assert!(!seat_admits_unit(&steps[1], "codex", None));

        let unavailable = distribute_units_against(&steps, &roster[..2], "pick", None).unwrap_err();
        assert!(unavailable.to_string().contains("reviewer CLI 'pi'"));
        steps[1].reviewer_seat = Some("claude".into());
        let self_review = distribute_units_against(&steps, &roster, "pick", None).unwrap_err();
        assert!(self_review
            .to_string()
            .contains("distinct from the helpers"));
    }

    /// A published snapshot holding a non-portable `wicked-garden-repo-learn` and a portable
    /// `wicked-garden-search` — the live shape (design v3.2 §3; 78 of garden's 142 skills are
    /// non-portable).
    fn published(name: &str) -> crate::skills_snapshot::SkillsSnapshot {
        let root = snapshot_root_with(
            &gen_dir(&scratch(name), "7"),
            "7",
            &[
                ("repo-learn", "wicked-garden-repo-learn", false, &[]),
                ("search", "wicked-garden-search", true, &[]),
            ],
        );
        load(&root)
    }

    /// Pins `HOME` to a directory for the test's lifetime (restored on drop). The merged council
    /// registry the carriers resolve seats from lives at `$HOME/.config/wicked-council/clis.toml`
    /// (`registry::default_user_path`), so every eligibility test reads a registry IT wrote — or
    /// the built-ins, when it wrote none — never the operator's.
    struct HomePin(Option<std::ffi::OsString>);

    impl HomePin {
        fn set(dir: &std::path::Path) -> Self {
            let prev = std::env::var_os("HOME");
            std::env::set_var("HOME", dir);
            Self(prev)
        }
    }

    impl Drop for HomePin {
        fn drop(&mut self) {
            match self.0.take() {
                Some(prev) => std::env::set_var("HOME", prev),
                None => std::env::remove_var("HOME"),
            }
        }
    }

    /// A hermetic registry home for one test: `HOME` pinned to a fresh canonical scratch dir under
    /// the crate's env write lock (like every other env-pinning test), and that dir. The pin is
    /// the FIRST element so it restores `HOME` before the lock is released.
    fn hermetic_home(
        name: &str,
    ) -> (
        HomePin,
        std::sync::RwLockWriteGuard<'static, ()>,
        std::path::PathBuf,
    ) {
        let env = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let dir = scratch(name);
        let pin = HomePin::set(&dir);
        (pin, env, dir)
    }

    /// The operator's `clis.toml` under `home`, re-pointing the registry record for `key` at
    /// `binary` — a user record replaces its built-in WHOLESALE (`registry::load`), so this is
    /// what both carriers will resolve for that key from now on.
    fn override_seat(home: &std::path::Path, key: &str, binary: &str) {
        let council = home.join(".config").join("wicked-council");
        std::fs::create_dir_all(&council).unwrap();
        std::fs::write(
            council.join("clis.toml"),
            format!(
                "[[cli]]\nkey = \"{key}\"\ndisplay_name = \"{key} (override)\"\nbinary = \
                 \"{binary}\"\nheadless_invocation = \"{binary} run {{PROMPT}}\"\n"
            ),
        )
        .unwrap();
    }

    /// The live defect (core#401): a `capture-learnings` unit carrying `wicked-garden-repo-learn`
    /// (`portable: false`) was routed to copilot, which the ladder then refused by name. Now the
    /// unit's candidates are the claude seats — one here — so it lands on claude with the
    /// constraint named. A unit whose skill IS portable routes over the WHOLE roster (its first
    /// seat, core#590 S5) and no constraint is recorded. Mutation: drop the narrowing in
    /// `seat_candidates` and the first unit lands on copilot (the roster's first seat).
    #[test]
    fn a_nonportable_skill_ref_is_seated_on_claude_while_a_portable_one_routes_over_the_whole_roster(
    ) {
        let (_home, _env, _) = hermetic_home("route-nonportable-home");
        let snapshot = published("route-nonportable");
        let roster = [
            seat_running("copilot", "copilot"),
            seat_running("claude", "claude"),
            seat_running("pi", "pi"),
        ];

        // Non-portable ⇒ claude, never the roster's first seat.
        let dists = distribute_units_against(
            &[skilled(1, "wicked-garden-repo-learn")],
            &roster,
            "s1",
            Some(&snapshot),
        )
        .expect("a claude seat is on the roster: no refusal");
        assert_eq!(dists.len(), 1);
        assert_eq!(dists[0].assigned_cli, "claude", "{:?}", dists[0].routing);
        assert_eq!(
            dists[0].assigned_invocation.as_deref(),
            Some("claude -p {PROMPT}")
        );
        assert_eq!(
            dists[0].routing,
            RoutingInfo::Teamed {
                winner: "claude".into()
            }
        );
        let why = dists[0]
            .seat_constraint
            .as_deref()
            .expect("the narrowing is recorded");
        assert!(
            why.contains("wicked-garden-repo-learn") && why.contains("portable: false"),
            "the constraint names the skill and its portability: {why}"
        );
        assert!(
            why.contains("gen=7"),
            "…and the generation it was read from: {why}"
        );

        // Portable ⇒ unconstrained: the whole roster is the candidate set, no constraint.
        let dists = distribute_units_against(
            &[skilled(2, "wicked-garden-search")],
            &roster,
            "s1",
            Some(&snapshot),
        )
        .expect("portable skill: routed as before");
        assert!(
            dists[0].seat_constraint.is_none(),
            "{:?}",
            dists[0].seat_constraint
        );
        assert_eq!(
            dists[0].assigned_cli, "copilot",
            "the first seat of the FULL roster"
        );
    }

    /// core#468: the run's BASE skill is EXISTENCE-only — it never joins the seat requirement, so a
    /// `portable: false` base skill neither narrows the candidates onto claude nor records a
    /// constraint: the unit routes over the WHOLE roster exactly as for a skill-free unit,
    /// with or without a portable phase `skill_ref` beside it. Mutation: feed `base_skill_ref`
    /// into `seat_requirement` inside `seat_candidates` and both units collapse onto claude with
    /// a constraint naming `wicked-garden-repo-learn`.
    #[test]
    fn a_nonportable_base_skill_never_narrows_seating_onto_claude() {
        let (_home, _env, _) = hermetic_home("route-base-skill-home");
        let snapshot = published("route-base-skill");
        let roster = [
            seat_running("copilot", "copilot"),
            seat_running("claude", "claude"),
            seat_running("pi", "pi"),
        ];
        // The live shape: `wicked-garden-repo-learn` is `portable: false` in this generation.
        let mut bare = WorkUnit::pending("u1", "s1", 1, "Triage the report");
        bare.base_skill_ref = Some("wicked-garden-repo-learn".to_string());
        let mut with_phase_skill = skilled(2, "wicked-garden-search");
        with_phase_skill.base_skill_ref = Some("wicked-garden-repo-learn".to_string());
        let dists =
            distribute_units_against(&[bare, with_phase_skill], &roster, "s1", Some(&snapshot))
                .expect("a base skill constrains nothing at distribution");
        assert_eq!(dists.len(), 2);
        for (d, ord) in dists.iter().zip([1u32, 2]) {
            assert!(
                d.seat_constraint.is_none(),
                "unit {ord}: no constraint is recorded, got {:?}",
                d.seat_constraint
            );
            assert_eq!(
                d.assigned_cli, "copilot",
                "unit {ord}: the first seat of the FULL roster"
            );
        }
    }

    /// A Claude-less roster cannot seat a non-portable skill anywhere, so the run is refused at
    /// DISTRIBUTION — plan-wide, before any unit ran (the skill-free first unit included), with no
    /// seat assigned — naming the skill, its portability, the seat kind required and the roster
    /// that lacks it. Before: routing seated it, the ladder refused it mid-run, and the
    /// escalation gate could only re-dispatch to the same seat or cancel.
    #[test]
    fn a_claude_less_roster_is_refused_at_plan_time_naming_skill_portability_and_seat_kind() {
        let (_home, _env, _) = hermetic_home("route-refuse-home");
        let snapshot = published("route-refuse");
        let roster = [seat_running("copilot", "copilot"), seat_running("pi", "pi")];
        let mut first = WorkUnit::pending("u1", "s1", 1, "Recon: read the repo");
        first.skill_ref = None;
        let err = distribute_units_against(
            &[first, skilled(2, "wicked-garden-repo-learn")],
            &roster,
            "s1",
            Some(&snapshot),
        )
        .expect_err("no claude seat on the roster");
        let refusal = err
            .downcast_ref::<SkillsError>()
            .unwrap_or_else(|| panic!("a skills refusal, got {err:?}"));
        assert!(
            matches!(refusal, SkillsError::NoEligibleSeat { ord: 2, required_seat: "claude", skills, roster, .. }
                if skills == &["wicked-garden-repo-learn".to_string()]
                    && roster == &["copilot".to_string(), "pi".into()]),
            "{refusal:?}"
        );
        let text = err.to_string();
        for needle in [
            "unit 2 requires wicked-garden-repo-learn",
            "only a claude seat can be handed",
            "portable: false",
            "roster [copilot, pi] holds no seat that resolves to claude",
            "before any unit ran",
        ] {
            assert!(text.contains(needle), "missing {needle:?} in: {text}");
        }
    }

    /// The live-cache FALLBACK (no snapshot published) is Claude-only for ANY skill it holds —
    /// what the ladder already enforces at launch (`FallbackClaudeOnly`, #396 codex round 7) — so
    /// the routing seats a skill-bearing unit on claude before routing can pick otherwise,
    /// and a Claude-less roster is refused saying so.
    #[test]
    fn the_live_cache_fallback_seats_every_skill_bearing_unit_on_claude() {
        let (_home, _env, _) = hermetic_home("route-live-home");
        let config = scratch("route-live").join("claude-config");
        live_root(
            &config
                .join("plugins")
                .join("cache")
                .join("wicked-garden")
                .join("wicked-garden")
                .join("1.0.0"),
            "1.0.0",
            &[("search", "wicked-garden-search")],
        );
        let snapshot = crate::skills_snapshot::resolve_in(None, Some(config), None, &mut |_| {})
            .unwrap()
            .expect("the live cache is a root");
        assert_eq!(
            snapshot.source,
            crate::skills_snapshot::SnapshotSource::LiveCache
        );
        // The same skill is PORTABLE by the text approximation — irrelevant: nobody published it.
        assert!(snapshot.skill("wicked-garden-search").unwrap().portable);
        let dists = distribute_units_against(
            &[skilled(1, "wicked-garden-search")],
            &[seat_running("pi", "pi"), seat_running("claude", "claude")],
            "s1",
            Some(&snapshot),
        )
        .expect("a claude seat is on the roster");
        assert_eq!(dists[0].assigned_cli, "claude");
        let why = dists[0].seat_constraint.as_deref().expect("constrained");
        assert!(
            why.contains("live plugin cache") && why.contains("wicked-garden-search"),
            "{why}"
        );

        let err = distribute_units_against(
            &[skilled(1, "wicked-garden-search")],
            &[seat_running("pi", "pi")],
            "s1",
            Some(&snapshot),
        )
        .expect_err("Claude-less roster under the fallback");
        assert!(
            err.to_string().contains("live plugin cache")
                && err
                    .to_string()
                    .contains("holds no seat that resolves to claude"),
            "{err}"
        );
    }

    /// (crew Agents page A4) The QE reviewer's admission by skill alone: the live-cache fallback
    /// admits only a claude seat to the QE skill, a published PORTABLE QE skill admits every seat,
    /// and no root admits every seat — the same verdicts the reviewer candidates read.
    #[test]
    fn the_qe_reviewer_admission_follows_the_routing_snapshot() {
        // Held whole: the tuple drops in order, so HOME is restored before the env lock releases.
        let _home_env = hermetic_home("qe-admit-home");
        let qe = Some(crate::execute_wrapped::QE_SKILL);
        let config = scratch("qe-admit-live").join("claude-config");
        live_root(
            &config
                .join("plugins")
                .join("cache")
                .join("wicked-garden")
                .join("wicked-garden")
                .join("1.0.0"),
            "1.0.0",
            &[("qe", crate::execute_wrapped::QE_SKILL)],
        );
        let live = crate::skills_snapshot::resolve_in(None, Some(config), None, &mut |_| {})
            .unwrap()
            .expect("the live cache is a root");
        assert!(!seat_admits_skill_against(Some(&live), qe, "pi", None));
        assert!(seat_admits_skill_against(Some(&live), qe, "claude", None));
        let root = snapshot_root_with(
            &gen_dir(&scratch("qe-admit-pub"), "7"),
            "7",
            &[("qe", crate::execute_wrapped::QE_SKILL, true, &[])],
        );
        let published = load(&root);
        assert!(seat_admits_skill_against(Some(&published), qe, "pi", None));
        assert!(seat_admits_skill_against(None, qe, "pi", None));
        // The roster entry reads a blank template as none (the engine's rule), not as an empty
        // binary; the shared judgement keeps the raw value for the engine's own callers.
        assert!(qe_reviewer_admitted_against(
            Some(&live),
            "claude",
            Some("  ".into())
        ));
        assert!(!qe_reviewer_admitted_against(Some(&live), "pi", None));
        assert!(!seat_admits_skill_against(
            Some(&live),
            qe,
            "claude",
            Some("  ".into())
        ));
    }

    #[test]
    fn qe_reviewers_admitted_matches_per_seat_calls_for_portable_and_nonportable_qe() {
        let _home_env = hermetic_home("qe-batch-home");
        struct SnapshotPin(Option<std::ffi::OsString>);
        impl Drop for SnapshotPin {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(value) => std::env::set_var("WICKED_SKILLS_SNAPSHOT", value),
                    None => std::env::remove_var("WICKED_SKILLS_SNAPSHOT"),
                }
            }
        }
        let _snapshot = SnapshotPin(std::env::var_os("WICKED_SKILLS_SNAPSHOT"));
        let seats = vec![
            ("claude".into(), None),
            ("pi".into(), None),
            ("claude#2".into(), Some("claude -p {PROMPT}".into())),
            ("claude#3".into(), Some("pi {PROMPT}".into())),
            ("claude#4".into(), Some("  ".into())),
        ];
        for portable in [true, false] {
            let base = scratch("qe-batch-pub");
            let root = snapshot_root_with(
                &gen_dir(&base, "7"),
                "7",
                &[
                    ("qe", crate::execute_wrapped::QE_SKILL, portable, &[]),
                    (
                        "qe-semantic-reviewer",
                        "wicked-garden-qe-semantic-reviewer",
                        !portable,
                        &[],
                    ),
                ],
            );
            // Ensure a broken fixture cannot silently exercise the unconstrained fallback.
            assert_eq!(
                load(&root)
                    .skill(crate::execute_wrapped::QE_SKILL)
                    .unwrap()
                    .portable,
                portable
            );
            std::env::set_var("WICKED_SKILLS_SNAPSHOT", &root);
            let batch = crate::qe_reviewers_admitted(&seats);
            let per_seat: Vec<_> = seats
                .iter()
                .map(|(key, invocation)| crate::qe_reviewer_admitted(key, invocation.clone()))
                .collect();
            assert_eq!(batch, per_seat);
            assert_eq!(batch, vec![true, portable, true, portable, true]);
            assert!(crate::qe_reviewers_admitted(&[]).is_empty());
            let _ = std::fs::remove_dir_all(base);
        }
    }

    /// No root to judge against (`None`: the ladder was absent, failed or misconfigured) ⇒ no
    /// seat is constrained and nothing is refused here — the launch admission decides at the first
    /// unit, exactly as before this change. A tool unit is never constrained either.
    #[test]
    fn without_a_root_or_for_a_tool_unit_nothing_is_constrained() {
        let mut tool = skilled(2, "wicked-garden-repo-learn");
        tool.tool_cmd = Some(vec!["echo".into(), "hi".into()]);
        let dists = distribute_units_against(
            &[skilled(1, "wicked-garden-repo-learn"), tool],
            &[seat_running("pi", "pi"), seat_running("claude", "claude")],
            "s1",
            None,
        )
        .expect("no root ⇒ no routing-time refusal");
        assert!(
            dists.iter().all(|d| d.seat_constraint.is_none()),
            "{dists:?}"
        );
        assert_eq!(
            dists[0].assigned_cli, "pi",
            "the first seat of the whole roster"
        );
        assert!(matches!(dists[1].routing, RoutingInfo::Tool));

        // A tool unit is skipped even WITH a root that would constrain an agent unit.
        let snapshot = published("route-tool");
        let mut tool = skilled(1, "wicked-garden-repo-learn");
        tool.tool_cmd = Some(vec!["echo".into()]);
        let dists =
            distribute_units_against(&[tool], &[seat_running("pi", "pi")], "s1", Some(&snapshot))
                .expect("a tool unit has no seat to constrain");
        assert!(dists[0].seat_constraint.is_none());
    }

    /// The eligible claude seats are judged ONCE per pass (Copilot, #402 review pass 4): a plan
    /// with several Claude-only units resolves each roster seat exactly once — one merged-registry
    /// read per seat, not per seat per unit — and every such unit receives the identical roster.
    /// Mutation: recompute inside the per-unit closure and the count becomes units × seats.
    #[test]
    fn several_claude_only_units_judge_each_roster_seat_once_and_see_one_roster() {
        let (_home, _env, _) = hermetic_home("route-once-home");
        let snapshot = published("route-once");
        let roster = [seat_running("claude", "claude"), seat_running("pi", "pi")];
        let units: Vec<WorkUnit> = (1..=4)
            .map(|ord| skilled(ord, "wicked-garden-repo-learn"))
            .collect();
        let before = super::SEAT_JUDGEMENTS.with(|n| n.get());
        let candidates = seat_candidates(&units, &roster, Some(&snapshot)).expect("candidates");
        let judged = super::SEAT_JUDGEMENTS.with(|n| n.get()) - before;
        assert_eq!(
            judged,
            roster.len(),
            "each roster seat is judged once per pass, not {} units × {} seats",
            units.len(),
            roster.len()
        );
        let rosters: Vec<Vec<String>> = candidates
            .iter()
            .map(|c| {
                let (eligible, _why) = c.as_ref().expect("a Claude-only unit is constrained");
                eligible.iter().map(|s| s.key.clone()).collect()
            })
            .collect();
        assert_eq!(rosters.len(), units.len());
        assert!(rosters.iter().all(|r| r == &rosters[0]), "{rosters:?}");
        assert_eq!(rosters[0], vec!["claude".to_string()]);
    }

    /// Evaluator ≠ creator must not undo the narrowing: a Claude-only REVIEW unit whose routed
    /// seat is the builder's seat is NOT moved onto a seat that cannot take it (it stays put,
    /// exactly as when the roster has no alternative at all), while an unconstrained review unit
    /// is still moved off the builder as before. Mutation: drop the `admits` filter and the
    /// constrained review unit lands on pi — the refusal this change exists to prevent.
    #[test]
    fn evaluator_distinct_never_moves_a_claude_only_review_unit_onto_a_seat_that_cannot_take_it() {
        let (_home, _env, _) = hermetic_home("route-evaluator-home");
        let snapshot = published("route-evaluator");
        let roster = [seat_running("claude", "claude"), seat_running("pi", "pi")];
        let mut build = WorkUnit::pending("u1", "s1", 1, "Build the thing");
        build.stage = StageKind::Build;
        let mut review_nonportable = skilled(2, "wicked-garden-repo-learn");
        review_nonportable.stage = StageKind::Review;
        let mut review_portable = skilled(3, "wicked-garden-search");
        review_portable.stage = StageKind::Review;
        let dists = distribute_units_against(
            &[build, review_nonportable, review_portable],
            &roster,
            "s1",
            Some(&snapshot),
        )
        .expect("distributed");
        // The first seat routes everywhere: the builder is claude.
        assert_eq!(dists[0].assigned_cli, "claude");
        // Claude-only review: claude is the builder, pi cannot take the skill ⇒ stays on claude,
        // routing untouched (no EvaluatorDistinct claim for a move that did not happen).
        assert_eq!(dists[1].assigned_cli, "claude");
        assert_eq!(
            dists[1].routing,
            RoutingInfo::Teamed {
                winner: "claude".into()
            }
        );
        assert!(dists[1].seat_constraint.is_some());
        // Unconstrained review: moved off the builder onto pi, as before.
        assert_eq!(dists[2].assigned_cli, "pi");
        assert!(
            matches!(&dists[2].routing, RoutingInfo::EvaluatorDistinct { winner, was }
                if winner == "pi" && was == "claude"),
            "{:?}",
            dists[2].routing
        );
        assert!(dists[2].seat_constraint.is_none());
    }

    /// #402 review pass 2: eligibility is judged by the SAME resolutions the carriers execute —
    /// the ACP carrier's merged registry record by key (`acp_seat_identity`, the very function
    /// `exec_turn_inner` calls) and the wrapped carrier's launch template
    /// (`wrapped_seat_identity`, composed of the two resolutions `exec` makes) — and NEVER by the
    /// roster record's own fields, so a custom or overridden record cannot pass routing as claude
    /// and execute as something else (the #401 mid-run refusal, recreated). Hermetic: `HOME` is
    /// pinned, so the registry is the built-ins plus whatever `clis.toml` THIS test writes.
    /// Mutation: judge the roster record's `binary` instead and the override case below seats the
    /// unit on a seat the ACP carrier would refuse.
    #[test]
    fn eligibility_follows_the_carriers_seat_resolution_not_the_roster_record() {
        use crate::acp_runner::acp_seat_identity;
        use crate::execute_wrapped::wrapped_seat_identity;
        use crate::skills_snapshot::WorkerCli;
        let (_home, _env, home) = hermetic_home("route-override");
        let snapshot = published("route-override");

        // Built-in registry: `claude` resolves to claude on both carriers ⇒ eligible, and the ACP
        // runner's own judgement agrees. A quoted template path with spaces is one token.
        let claude = seat_running("claude", "claude");
        assert!(seat_is_claude(std::slice::from_ref(&claude), "claude"));
        assert!(matches!(acp_seat_identity("claude"), WorkerCli::Claude));
        assert!(seat_is_claude(
            &[AgenticCli {
                headless_invocation: r#""/Applications/Claude Tools/claude" -p {PROMPT}"#.into(),
                ..seat("claude")
            }],
            "claude"
        ));
        assert!(!seat_is_claude(&[seat_running("pi", "pi")], "pi"));

        // A roster record keyed `claude` whose TEMPLATE runs codex: the wrapped carrier would run
        // codex ⇒ not eligible, although the registry (the ACP carrier) says claude. The record's
        // own `binary` saying `claude` changes nothing — no runner reads it.
        let codex_template = AgenticCli {
            binary: "claude".into(),
            headless_invocation: "codex exec {PROMPT}".into(),
            ..seat("claude")
        };
        assert!(matches!(
            wrapped_seat_identity(
                "claude",
                invocation_of(std::slice::from_ref(&codex_template), "claude")
            ),
            WorkerCli::Other { .. }
        ));
        assert!(!seat_is_claude(
            std::slice::from_ref(&codex_template),
            "claude"
        ));

        // An unregistered key whose template is claude: the ACP carrier judges the key as its own
        // binary ⇒ the carriers disagree ⇒ not eligible (refused at plan time, never seated).
        assert!(!seat_is_claude(
            &[seat_running("my-claude", "claude")],
            "my-claude"
        ));

        // THE OVERRIDE, end to end: the operator's clis.toml re-points `claude` at a codex
        // carrier. The ACP runner's resolution says codex; so does routing; and a Claude-only
        // unit on [claude, pi] — a roster whose `claude` record LOOKS like claude — is refused at
        // plan time, before any unit is routed, instead of seated and refused mid-run.
        override_seat(&home, "claude", "codex");
        assert!(
            matches!(acp_seat_identity("claude"), WorkerCli::Other { ref key, .. } if key == "claude"),
            "the ACP carrier would execute the override"
        );
        assert!(!seat_is_claude(std::slice::from_ref(&claude), "claude"));
        let err = distribute_units_against(
            &[skilled(1, "wicked-garden-repo-learn")],
            &[claude.clone(), seat_running("pi", "pi")],
            "s1",
            Some(&snapshot),
        )
        .expect_err("no seat resolves to claude on both carriers");
        assert!(
            matches!(err.downcast_ref::<SkillsError>(), Some(SkillsError::NoEligibleSeat { roster, .. })
                if roster == &["claude".to_string(), "pi".into()]),
            "{err:?}"
        );
        assert!(err.to_string().contains("not the key's spelling"), "{err}");

        // …and vice versa: the override re-points `codex` at claude. A roster seat keyed `codex`
        // with an EMPTY template (so the wrapped carrier resolves the registry's) resolves to
        // claude on both carriers ⇒ eligible ⇒ the unit is seated on it, no refusal.
        override_seat(&home, "codex", "claude");
        assert!(matches!(acp_seat_identity("codex"), WorkerCli::Claude));
        let codex_key = AgenticCli {
            headless_invocation: String::new(),
            ..seat("codex")
        };
        assert!(seat_is_claude(std::slice::from_ref(&codex_key), "codex"));
        let dists = distribute_units_against(
            &[skilled(1, "wicked-garden-repo-learn")],
            &[seat_running("pi", "pi"), codex_key],
            "s1",
            Some(&snapshot),
        )
        .expect("the overridden `codex` seat IS a claude seat");
        assert_eq!(dists[0].assigned_cli, "codex");
        assert!(dists[0].seat_constraint.is_some());
        // Its launch resolves the registry template — no roster template was carried.
        assert_eq!(dists[0].assigned_invocation, None);
    }

    /// F-7R2-006 (wave 6): a seat the launcher's health probe found unusable is BENCHED — never
    /// routed to — and `degradedReason` names it on the routed unit.
    #[test]
    fn a_launcher_benched_seat_is_never_routed_to_and_degraded_reason_names_it() {
        let mut signed_out = seat("codex");
        signed_out.health = Some(wicked_council::types::SeatHealth::unusable("signed out"));
        let roster = [seat("claude"), signed_out, seat("pi")];
        let unit = WorkUnit::pending("u1", "s1", 1, "Build the thing");
        let dists = distribute_units_against_benched(&[unit], &roster, "s1", None, &[])
            .expect("two eligible seats route");
        assert_eq!(dists[0].assigned_cli, "claude");
        assert_eq!(
            dists[0].routing,
            RoutingInfo::Teamed {
                winner: "claude".into()
            }
        );
        assert_eq!(
            dists[0].degraded_reason.as_deref(),
            Some("1 of 3 seats benched: codex (signed out — launcher)")
        );
        assert_eq!(dists[0].benched.len(), 1);
        assert_eq!(dists[0].benched[0].source, "launcher");
    }

    /// Every configured seat benched ⇒ the plan is REFUSED by name, before any unit is routed.
    #[test]
    fn an_all_benched_roster_is_refused_by_name() {
        let mut a = seat("codex");
        a.health = Some(wicked_council::types::SeatHealth::unusable("signed out"));
        let mut b = seat("pi");
        b.health = Some(wicked_council::types::SeatHealth::unusable(
            "dispatch budget",
        ));
        let err = distribute_units_against_benched(
            &[WorkUnit::pending("u1", "s1", 1, "Build")],
            &[a, b],
            "s1",
            None,
            &[],
        )
        .expect_err("no eligible seat");
        // (D-10) The SAME typed refusal the intake raises, carrying the bench as data, with the
        // intake's byte-identical `Display` (crew's parser keys on it).
        let refusal = err
            .downcast_ref::<crate::NoEligibleSeat>()
            .expect("an all-benched roster is a typed NoEligibleSeat, not a bare message");
        assert_eq!(refusal.run_id, "s1");
        assert_eq!(refusal.benched_seats.len(), 2);
        assert_eq!(
            err.to_string(),
            "no eligible seat for s1: 2 of 2 seats benched: codex (signed out — launcher), pi \
             (dispatch budget — launcher) — sign a seat in, or add one, before launching"
        );
    }

    // ── F-E2E-011: the seat requirement is per UNIT — a tool-only plan needs no seat ──────────

    /// A Tool-executor unit in the seeded onboarding shape (`wicked-estate <verb> …`).
    fn tool_unit(ord: u32, verb: &str) -> WorkUnit {
        let mut u = WorkUnit::pending(format!("u{ord}"), "s1", ord, format!("{verb} the repo"));
        u.tool_cmd = Some(vec!["wicked-estate".into(), verb.into()]);
        u
    }

    /// crew hands a tool-only workflow (`onboarding`) `clis: []` (wicked-crew#533): every unit
    /// routes `tool` to the tool's own program and nothing is refused —
    /// core-ts 0.7.22 bailed "every configured seat is benched" here, 1 s into every onboarding.
    #[test]
    fn a_tool_only_plan_needs_no_seat_and_routes_tool_on_an_empty_roster() {
        let dists = distribute_units_against_benched(
            &[tool_unit(1, "index"), tool_unit(2, "clusters")],
            &[],
            "s1",
            None,
            &[],
        )
        .expect("a plan that seats nobody is not refused for having no seat");
        assert_eq!(dists.len(), 2);
        for d in &dists {
            assert_eq!(d.assigned_cli, "wicked-estate");
            assert!(matches!(d.routing, RoutingInfo::Tool), "{:?}", d.routing);
            assert_eq!(d.assigned_invocation, None);
            assert_eq!(d.degraded_reason, None);
            assert!(d.benched.is_empty());
        }
    }

    /// A tool-only plan on a roster whose EVERY seat is benched proceeds too — the seats are
    /// irrelevant to it — and the whole bench (prior + launcher) rides each distribution for the
    /// actor to persist, exactly as it would for a seated plan.
    #[test]
    fn a_tool_only_plan_on_an_all_benched_roster_routes_tool_and_carries_the_bench() {
        let mut codex = seat("codex");
        codex.health = Some(wicked_council::types::SeatHealth::unusable("signed out"));
        let prior = BenchedSeat {
            cli: "pi".into(),
            reason: "not_logged_in".into(),
            source: "ballot".into(),
            governed_only: false,
            benched_until: None,
            strikes: 0,
            replaced: None,
        };
        let dists = distribute_units_against_benched(
            &[tool_unit(1, "index")],
            &[codex, seat("pi")],
            "s1",
            None,
            &[prior],
        )
        .expect("the tool unit routes; the bench is not a refusal");
        assert_eq!(dists[0].assigned_cli, "wicked-estate");
        assert!(matches!(dists[0].routing, RoutingInfo::Tool));
        assert_eq!(
            dists[0].degraded_reason, None,
            "a tool unit is never degraded by the bench"
        );
        let mut benched: Vec<(&str, &str)> = dists[0]
            .benched
            .iter()
            .map(|b| (b.cli.as_str(), b.source.as_str()))
            .collect();
        benched.sort();
        assert_eq!(benched, vec![("codex", "launcher"), ("pi", "ballot")]);
    }

    /// The refusal is unchanged the moment a unit NEEDS a seat: a tool unit beside an agent unit
    /// on an empty roster is refused by the existing message, before anything is routed.
    #[test]
    fn a_mixed_plan_with_an_agent_unit_and_no_seat_is_still_refused() {
        let err = distribute_units_against_benched(
            &[
                tool_unit(1, "index"),
                WorkUnit::pending("u2", "s1", 2, "Build the thing"),
            ],
            &[],
            "s1",
            None,
            &[],
        )
        .expect_err("the agent unit needs a seat and none is configured");
        let msg = err.to_string();
        assert!(
            msg.contains("no eligible seat for s1")
                && msg.contains("every configured seat is benched"),
            "{msg}"
        );
    }

    /// (F-7R2-006 unchanged) …and on a roster whose every seat is benched, the refusal still
    /// names the benched seats — the tool unit does not lend the agent unit a seat.
    #[test]
    fn a_mixed_plan_on_an_all_benched_roster_is_still_refused_by_name() {
        let mut codex = seat("codex");
        codex.health = Some(wicked_council::types::SeatHealth::unusable("signed out"));
        let err = distribute_units_against_benched(
            &[
                tool_unit(1, "index"),
                WorkUnit::pending("u2", "s1", 2, "Build the thing"),
            ],
            &[codex],
            "s1",
            None,
            &[],
        )
        .expect_err("no eligible seat for the agent unit");
        let refusal = err
            .downcast_ref::<crate::NoEligibleSeat>()
            .expect("typed NoEligibleSeat");
        assert_eq!(refusal.benched_seats[0].cli, "codex");
        assert!(
            err.to_string()
                .contains("1 of 1 seats benched: codex (signed out — launcher)"),
            "{err}"
        );
    }

    /// The evaluator≠creator reassignment picks only among still-eligible seats — a benched
    /// seat is skipped even when it is the first non-builder on the roster.
    #[test]
    fn evaluator_distinct_never_moves_a_review_unit_onto_a_benched_seat() {
        let mut benched = seat("b");
        benched.health = Some(wicked_council::types::SeatHealth::unusable("signed out"));
        let roster = [seat("a"), benched, seat("c")];
        let build = WorkUnit::pending("u1", "s1", 1, "Build the thing");
        let mut review = WorkUnit::pending("u2", "s1", 2, "Review the thing");
        review.stage = crate::domain::StageKind::Review;
        let dists = distribute_units_against_benched(&[build, review], &roster, "s1", None, &[])
            .expect("routes");
        assert_eq!(dists[0].assigned_cli, "a");
        assert_eq!(
            dists[1].assigned_cli, "c",
            "the review moves past the benched seat: {:?}",
            dists[1].routing
        );
        assert!(matches!(
            &dists[1].routing,
            RoutingInfo::EvaluatorDistinct { winner, was } if winner == "c" && was == "a"
        ));
        assert!(
            dists[1]
                .degraded_reason
                .as_deref()
                .is_some_and(|w| w.contains("b (signed out — launcher)")),
            "degradedReason rides the evaluator_distinct arm too: {:?}",
            dists[1].degraded_reason
        );
        assert!(
            dists[1].distinctness_fallback.is_none(),
            "separated — no fallback to disclose: {:?}",
            dists[1].distinctness_fallback
        );
    }

    // ── core#591: seat-instance identity ─────────────────────────────────────────────────────

    /// A routed distribution on `key`, for the routing passes that take `dists` directly.
    fn routed_dist(key: &str, invocation: &str) -> Distribution {
        Distribution {
            assigned_cli: key.into(),
            assigned_invocation: Some(invocation.into()),
            routing: RoutingInfo::Teamed { winner: key.into() },
            seat_constraint: None,
            degraded_reason: None,
            benched: Vec::new(),
            distinctness_fallback: None,
            pool: None,
            stand_in: None,
        }
    }

    /// (core#591 collision 1) Two instances of ONE cli are TWO seats, so the review unit leaves
    /// the seat that built what it checks.
    ///
    /// PREMISE, verified on origin/main before the change: spelled the only way main's roster
    /// could spell two instances — two records with the SAME `key` — `builder_clis` (a
    /// `HashSet<String>` of `assigned_cli`) collapsed both to one entry and this returned
    /// `same_seat == [2]` with the review left on `"claude"`. Under #591 the second instance is a
    /// different key, so the set holds two entries and the fence has a seat to move the review to.
    ///
    /// The expected values are the methodology rule written out (evaluator ≠ creator ⇒ no unit in
    /// `same_seat`, and the review's seat is not the build's), never read back from the predicate.
    #[test]
    fn two_instances_of_one_cli_are_two_seats_not_one() {
        let units = build_and_review();
        let mut dists = [
            routed_dist("claude", "claude -p {PROMPT}"),
            routed_dist("claude", "claude -p {PROMPT}"),
        ];
        let clis = [seat("claude"), seat("claude#2")];
        let roster_keys = vec!["claude".to_string(), "claude#2".to_string()];
        let (same, same_cli) = enforce_evaluator_distinct(
            &units,
            &mut dists,
            &roster_keys,
            &clis,
            &[None, None],
            false,
            None,
            &[],
        );
        assert_eq!(
            same,
            Vec::<u32>::new(),
            "a SECOND instance of claude is a second seat: the review must not stay on the seat \
             that built it (review landed on {:?})",
            dists[1].assigned_cli
        );
        assert_eq!(dists[0].assigned_cli, "claude", "the build is untouched");
        assert_eq!(
            dists[1].assigned_cli, "claude#2",
            "the review moves to the second instance"
        );
        assert_eq!(
            dists[1].assigned_invocation.as_deref(),
            Some("run-claude#2 {PROMPT}"),
            "…and carries THAT instance's own launch template, not the first record's"
        );
        // …and the separation it got is disclosed for what it is: same model, different instance.
        assert_eq!(
            same_cli,
            vec![2],
            "an instance-distinct evaluator on the creator's cli is disclosed"
        );
    }

    /// (core#591 collision 2) A roster that names one seat key twice is REFUSED at plan time.
    ///
    /// PREMISE, verified on origin/main before the change: `invocation_of` resolves with
    /// `.find(|c| c.key == key)`, so two records sharing a key silently resolved to the FIRST —
    /// `invocation_of(&clis, "claude")` returned `Some("claude --instance-a {PROMPT}")` and the
    /// second record's template was unreachable. Nothing refused the roster. The fix is the
    /// refusal, not a disambiguation rule: an identifier that names two different seats is not an
    /// identifier.
    #[test]
    fn a_duplicate_seat_key_is_refused_at_plan_time() {
        let mut a = seat("claude");
        a.headless_invocation = "claude --instance-a {PROMPT}".into();
        let mut b = seat("claude");
        b.headless_invocation = "claude --instance-b {PROMPT}".into();

        let err = refuse_duplicate_seat_keys(&[a.clone(), b.clone()])
            .expect_err("a duplicate seat key must be refused");
        let msg = err.to_string();
        assert!(msg.contains("'claude'"), "the refusal names the key: {msg}");
        assert!(
            msg.contains("claude#2"),
            "…and the remedy, so an operator does not have to guess the spelling: {msg}"
        );

        // The refusal runs on the WHOLE-PLAN path, before any routing — including for an all-tool
        // plan, whose roster is just as wrong.
        for units in [build_and_review().to_vec(), vec![tool_unit(1, "index")]] {
            let err =
                distribute_units_against_benched(&units, &[a.clone(), b.clone()], "s1", None, &[])
                    .expect_err("the plan is refused before anything routes");
            assert!(err.to_string().contains("more than once"), "{err}");
        }

        // The distinct spelling is accepted, and each instance resolves its OWN template.
        let mut two = b.clone();
        two.key = "claude#2".into();
        refuse_duplicate_seat_keys(&[a.clone(), two.clone()]).expect("two instances, two keys");

        // (DES-STANDIN-001 T-R1) A key spelled like a stand-in binding is refused on the same
        // whole-plan path: only the engine mints one.
        let mut forged = seat("claude");
        forged.key = "claude~1".into();
        let err = refuse_duplicate_seat_keys(&[a.clone(), forged.clone()])
            .expect_err("a reserved stand-in key must be refused");
        assert!(err.to_string().contains("'claude~1'"), "{err}");
        let err = distribute_units_against_benched(&build_and_review(), &[forged], "s1", None, &[])
            .expect_err("the plan is refused before anything routes");
        assert!(err.to_string().contains("reserved"), "{err}");
        assert_eq!(
            invocation_of(&[a.clone(), two.clone()], "claude").as_deref(),
            Some("claude --instance-a {PROMPT}")
        );
        assert_eq!(
            invocation_of(&[a, two], "claude#2").as_deref(),
            Some("claude --instance-b {PROMPT}")
        );
    }

    /// (core#591 S3, BOTH directions) The `distinctnessFallback` disclosure separates the two
    /// kinds of evaluator distinctness that are NOT the same thing:
    ///
    /// * a MODEL-distinct evaluator (codex grading claude) discloses NOTHING — it is the
    ///   methodology working;
    /// * an INSTANCE-distinct evaluator (`claude#2` grading `claude#1`) discloses
    ///   `same_cli_instance` — context separated, model not.
    ///
    /// The negative half is the one that matters: a disclosure that fires on every reassignment
    /// carries no information. Both expected values are the governance rule written out, not read
    /// back from the routing.
    #[test]
    fn an_instance_distinct_evaluator_discloses_and_a_model_distinct_one_does_not() {
        let fallback_of = |roster: &[AgenticCli]| -> (Option<String>, String) {
            let dists =
                distribute_units_against_benched(&build_and_review(), roster, "s1", None, &[])
                    .expect("routes");
            assert_eq!(
                dists[0].distinctness_fallback, None,
                "the build is no evaluator"
            );
            (
                dists[1].distinctness_fallback.clone(),
                dists[1].assigned_cli.clone(),
            )
        };

        // Instance-distinct: two seats, ONE cli.
        let (fallback, seat_key) = fallback_of(&[seat("claude"), seat("claude#2")]);
        assert_ne!(seat_key, "claude", "the review did move off the build seat");
        assert_eq!(
            fallback.as_deref(),
            Some(DISTINCTNESS_FALLBACK_SAME_CLI_INSTANCE),
            "an evaluator on another INSTANCE of the creator's cli must be disclosed"
        );

        // Model-distinct: two seats, TWO clis. Nothing to disclose.
        let (fallback, seat_key) = fallback_of(&[seat("claude"), seat("codex")]);
        assert_ne!(seat_key, "claude", "the review did move off the build seat");
        assert_eq!(
            fallback, None,
            "a genuinely model-distinct evaluator discloses nothing — otherwise the disclosure \
             says nothing about the run it rides"
        );
    }

    /// (core#591) `creator_seat` DOMINATES `same_cli_instance`: a review unit that never left the
    /// seat that built its work is disclosed as that, not as the weaker instance fallback. Without
    /// the dominance rule a single-instance roster (`claude` alone) would satisfy both conditions
    /// — its seat IS a builder seat AND its cli IS a builder cli — and the consumer would read the
    /// stronger failure as the weaker one.
    #[test]
    fn creator_seat_dominates_the_instance_disclosure() {
        let dists = distribute_units_against_benched(
            &build_and_review(),
            &[seat("claude")],
            "s1",
            None,
            &[],
        )
        .expect("routes");
        assert_eq!(dists[1].assigned_cli, "claude");
        assert_eq!(
            dists[1].distinctness_fallback.as_deref(),
            Some(DISTINCTNESS_FALLBACK_CREATOR_SEAT),
            "a unit still on its creator's seat is the STRONGER disclosure"
        );
    }

    /// (core#591) `seat_is_claude` is a question about the MODEL, so it reads the cli key behind
    /// the instance key. A registry lookup by `claude#2` finds no record and would classify a
    /// claude instance as `Other` — which would silently bar every second claude instance from
    /// every Claude-only review unit, the exact pooling core#591 exists to allow.
    #[test]
    fn a_second_claude_instance_is_still_judged_a_claude_seat() {
        let first = claude_seat("claude");
        let mut second = claude_seat("claude#2");
        second.headless_invocation = "claude -p {PROMPT}".into();
        let clis = [first, second];
        assert!(seat_is_claude(&clis, "claude"), "the control");
        assert!(
            seat_is_claude(&clis, "claude#2"),
            "a second INSTANCE of claude is still a claude seat"
        );
        // …and the split it relies on is the same one the configuration home is keyed on.
        assert_eq!(model_of("claude#2"), "claude");
        assert_eq!(model_of("claude"), "claude");
        assert_eq!(model_of("codex#7"), "codex");
    }

    /// A build unit (ord 1) and the review unit (ord 2) that must not share its seat.
    fn build_and_review() -> [WorkUnit; 2] {
        let build = WorkUnit::pending("u1", "s1", 1, "Build the thing");
        let mut review = WorkUnit::pending("u2", "s1", 2, "Review the thing");
        review.stage = crate::domain::StageKind::Review;
        [build, review]
    }

    /// (core#560) When a LAUNCHER-bench empties the evaluator pool (the distinct seat was found
    /// unusable by the health probe before routing), distribution fails closed. The error names
    /// the launcher as the source.
    #[test]
    fn when_a_launcher_bench_makes_evaluator_creator_unsatisfiable_distribution_fails_closed() {
        let mut pi = seat("pi");
        pi.health = Some(wicked_council::types::SeatHealth::unusable(
            "unusable (launcher health probe)",
        ));
        let roster = [seat("claude"), pi];
        let err = distribute_units_against_benched(&build_and_review(), &roster, "s1", None, &[])
            .expect_err("launcher-bench must fail closed — no silent creator_seat fallback");
        let msg = err.to_string();
        assert!(
            msg.contains("evaluator\u{2260}creator unsatisfiable"),
            "error must name the constraint: {msg}"
        );
        assert!(
            msg.contains("distinct seat(s) benched"),
            "error must name benched seats as the cause: {msg}"
        );
        assert!(
            msg.contains("— launcher"),
            "error must name launcher as the source: {msg}"
        );
        assert!(
            err.downcast_ref::<crate::NoEligibleSeat>().is_some(),
            "must be NoEligibleSeat: {err:?}"
        );
    }

    /// (core#560) When a WORKER-bench empties the evaluator pool (a prior dispatch's worker
    /// returned an auth refusal, benching the distinct seat before this re-plan), distribution
    /// fails closed. The error names the worker as the source.
    #[test]
    fn when_a_worker_bench_makes_evaluator_creator_unsatisfiable_distribution_fails_closed() {
        let roster = [seat("claude"), seat("pi")];
        let worker_bench = crate::domain::BenchedSeat {
            cli: "pi".to_string(),
            reason: "auth_refusal (worker transcript)".to_string(),
            source: "worker".to_string(),
            governed_only: false,
            benched_until: None,
            strikes: 0,
            replaced: None,
        };
        let err = distribute_units_against_benched(
            &build_and_review(),
            &roster,
            "s1",
            None,
            &[worker_bench],
        )
        .expect_err("worker-bench must fail closed — no silent creator_seat fallback");
        let msg = err.to_string();
        assert!(
            msg.contains("evaluator\u{2260}creator unsatisfiable"),
            "error must name the constraint: {msg}"
        );
        assert!(
            msg.contains("distinct seat(s) benched"),
            "error must name benched seats as the cause: {msg}"
        );
        assert!(
            msg.contains("— worker"),
            "error must name worker as the source: {msg}"
        );
        assert!(
            err.downcast_ref::<crate::NoEligibleSeat>().is_some(),
            "must be NoEligibleSeat: {err:?}"
        );
    }

    /// (AC-3) When BOTH seats are healthy, routing is unchanged — fail-closed only fires on bench.
    #[test]
    fn when_both_seats_are_healthy_evaluator_distinct_routes_normally() {
        let roster = [seat("claude"), seat("copilot")];
        let dists = distribute_units_against_benched(&build_and_review(), &roster, "s1", None, &[])
            .expect("both healthy — routing must succeed");
        assert_eq!(dists[0].assigned_cli, "claude", "build stays on claude");
        assert_ne!(
            dists[1].assigned_cli, dists[0].assigned_cli,
            "review must be on a distinct seat: {:?}",
            dists[1].routing
        );
    }

    /// (review F2 on #452) A bench-free SINGLE-seat roster is unchanged: no bench, `degradedReason`
    /// `null`, the review stays on the only seat — and the evaluator≠creator stderr warning is for
    /// a roster that COULD have separated, never for one seat.
    #[test]
    fn a_single_seat_roster_is_unchanged_and_never_warned_about() {
        let dists = distribute_units_against_benched(
            &build_and_review(),
            &[seat("claude")],
            "s1",
            None,
            &[],
        )
        .expect("routes");
        assert!(dists
            .iter()
            .all(|d| d.degraded_reason.is_none() && d.benched.is_empty()));
        assert_eq!(dists[1].assigned_cli, "claude");
        // (core#461) …but the fallback is DISCLOSED as a field: the review stays on the seat that
        // built, and the wire says so without prose (`degradedReason` stays `null` here).
        assert_eq!(
            dists[0].distinctness_fallback, None,
            "the build unit is no evaluator"
        );
        assert_eq!(
            dists[1].distinctness_fallback.as_deref(),
            Some(DISTINCTNESS_FALLBACK_CREATOR_SEAT)
        );

        let keys = |ks: &[&str]| ks.iter().map(|k| k.to_string()).collect::<Vec<_>>();
        let builders = |ks: &[&str]| {
            ks.iter()
                .map(|k| k.to_string())
                .collect::<std::collections::HashSet<_>>()
        };
        assert!(
            !warns_about_missing_evaluator_seat(&keys(&["claude"]), &builders(&["claude"])),
            "one seat has nothing to separate"
        );
        assert!(warns_about_missing_evaluator_seat(
            &keys(&["claude", "codex"]),
            &builders(&["claude", "codex"])
        ));
        assert!(!warns_about_missing_evaluator_seat(
            &keys(&["claude", "codex"]),
            &builders(&["claude"])
        ));
    }

    // ── core#590 S5: routing convenes no council ──────────────────────────────────────────────

    fn staged(ord: u32, stage: crate::domain::StageKind) -> WorkUnit {
        let mut u = WorkUnit::pending(format!("u{ord}"), "s1", ord, "Do the thing");
        u.stage = stage;
        u
    }

    /// core#590 S5 — two builders, a review and a test unit on a three-seat roster: every builder
    /// records `Teamed` on the first seat, and evaluator ≠ creator moves the review AND the test
    /// unit off it, exactly as it did when a council routed. Fixed expected values, the rule written out.
    #[test]
    fn routing_is_teamed_and_the_evaluator_fence_still_holds() {
        use crate::domain::StageKind;
        let units = [
            staged(1, StageKind::Build),
            staged(2, StageKind::Build),
            staged(3, StageKind::Review),
            staged(4, StageKind::Test),
        ];
        let dists =
            distribute_units_against(&units, &[seat("a"), seat("b"), seat("c")], "s1", None)
                .expect("routes");
        let seats: Vec<&str> = dists.iter().map(|d| d.assigned_cli.as_str()).collect();
        assert_eq!(seats, ["a", "a", "b", "b"]);
        let teamed_a = RoutingInfo::Teamed { winner: "a".into() };
        let moved = RoutingInfo::EvaluatorDistinct {
            winner: "b".into(),
            was: "a".into(),
        };
        let routings: Vec<RoutingInfo> = dists.iter().map(|d| d.routing.clone()).collect();
        assert_eq!(routings, [teamed_a.clone(), teamed_a, moved.clone(), moved]);
        let invocations: Vec<Option<&str>> = dists
            .iter()
            .map(|d| d.assigned_invocation.as_deref())
            .collect();
        assert_eq!(
            invocations,
            [
                Some("run-a {PROMPT}"),
                Some("run-a {PROMPT}"),
                Some("run-b {PROMPT}"),
                Some("run-b {PROMPT}")
            ]
        );
        for d in &dists {
            assert_eq!(d.distinctness_fallback, None);
            assert_eq!(d.degraded_reason, None);
            assert_eq!(d.seat_constraint, None);
        }
        // The fence's own invariant, stated independently of the routing labels: no review/test
        // unit sits on a seat that built.
        let builders: Vec<&str> = seats[..2].to_vec();
        assert!(seats[2..].iter().all(|s| !builders.contains(s)));
    }

    /// core#590 S5 — on a ONE-seat roster the review has nowhere distinct to go: it stays on the
    /// builder's seat, records `Teamed`, and is DISCLOSED (`creator_seat`) — never silently.
    #[test]
    fn a_one_seat_roster_routes_teamed_and_discloses_the_creator_seat() {
        let dists = distribute_units_against(&build_and_review(), &[seat("solo")], "s1", None)
            .expect("routes");
        let solo = RoutingInfo::Teamed {
            winner: "solo".into(),
        };
        assert_eq!(dists[0].routing, solo);
        assert_eq!(dists[1].routing, solo);
        assert_eq!(dists[0].distinctness_fallback, None);
        assert_eq!(
            dists[1].distinctness_fallback.as_deref(),
            Some(DISTINCTNESS_FALLBACK_CREATOR_SEAT)
        );
    }

    /// core#590 S5 — a bench that empties the evaluator pool still REFUSES the plan (core#560):
    /// the typed `NoEligibleSeat` naming the blocked unit, never a creator-seat review.
    #[test]
    fn a_bench_that_empties_the_evaluator_pool_still_refuses_the_plan() {
        let mut b = seat("b");
        b.health = Some(wicked_council::types::SeatHealth::unusable(
            "unusable (launcher health probe)",
        ));
        let err = distribute_units_against(&build_and_review(), &[seat("a"), b], "s1", None)
            .expect_err("no distinct evaluator ⇒ refused");
        assert!(
            err.downcast_ref::<crate::NoEligibleSeat>().is_some(),
            "{err:?}"
        );
        assert!(
            err.to_string()
                .contains("evaluator\u{2260}creator unsatisfiable for unit(s) [2]"),
            "{err}"
        );
    }
    // ── DES-TEAMING-002 D1: a team run never grades on its creator seat ─────────────────────

    /// `build_and_review` as a TEAM RUN (units of the run's composed def, `team_run` stamped).
    fn team_build_and_review() -> [WorkUnit; 2] {
        let mut units = build_and_review();
        for u in &mut units {
            u.team_run = true;
        }
        units
    }

    fn unusable(mut c: AgenticCli) -> AgenticCli {
        c.health = Some(wicked_council::types::SeatHealth::unusable(
            "not signed in (launcher health probe)",
        ));
        c
    }

    /// D1 (a): roster `[claude]` plus a usable `claude#2` — the review lands on `claude#2`,
    /// disclosed `same_cli_instance`.
    #[test]
    fn d1_a_team_review_moves_to_a_usable_second_instance() {
        let dists = distribute_units_against_benched(
            &team_build_and_review(),
            &[seat("claude"), seat("claude#2")],
            "r1",
            None,
            &[],
        )
        .expect("a usable second instance satisfies a team run");
        assert_eq!(dists[0].assigned_cli, "claude");
        assert_eq!(dists[0].distinctness_fallback, None);
        assert_eq!(dists[1].assigned_cli, "claude#2");
        assert_eq!(
            dists[1].routing,
            RoutingInfo::EvaluatorDistinct {
                winner: "claude#2".into(),
                was: "claude".into()
            }
        );
        assert_eq!(
            dists[1].distinctness_fallback.as_deref(),
            Some(DISTINCTNESS_FALLBACK_SAME_CLI_INSTANCE)
        );
    }

    /// D1 (b): roster `[claude]`, bench-free, full assurance — refused `NoEligibleSeat`, naming
    /// the unit and the missing instance. Never `creator_seat` (a `reduced` launch is core#991).
    #[test]
    fn d1_b_team_run_without_a_second_instance_is_refused_bench_free() {
        let err = distribute_seated(
            &team_build_and_review(),
            &[seat("claude")],
            "r1",
            None,
            &[],
            &crate::assurance::RunAssurance::default(),
        )
        .expect_err("a full-assurance team run never falls back to the creator seat");
        let refusal = err
            .downcast_ref::<crate::NoEligibleSeat>()
            .unwrap_or_else(|| panic!("must be NoEligibleSeat: {err:?}"));
        assert_eq!(refusal.run_id, "r1");
        assert!(refusal.benched_seats.is_empty(), "no bench caused it");
        assert_eq!(
            refusal.benched,
            "evaluator\u{2260}creator unsatisfiable for unit(s) [2]: team run \u{2014} no seat \
             distinct from the creator and no usable second instance (add a signed-in claude#2 \
             to the roster); the run requires a distinct evaluator (distinct_evaluator) \u{2014} \
             launch with reduced assurance to let the creator's seat evaluate, disclosed on every \
             receipt"
        );
    }

    /// core#991: a team run launched `reduced` (the contract waives `distinct_evaluator`) on a
    /// one-seat roster seats its review on the creator seat, disclosed `creator_seat` — the
    /// assurance contract, not the run's shape, decides whether the creator's seat may evaluate.
    #[test]
    fn a_reduced_team_run_on_one_seat_reviews_on_the_creator_seat_disclosed() {
        let dists = distribute_seated(
            &team_build_and_review(),
            &[seat("pi")],
            "r1",
            None,
            &[],
            &crate::assurance::RunAssurance::new(None, true),
        )
        .expect("a reduced team run is not refused");
        assert_eq!(dists[1].assigned_cli, "pi");
        assert_eq!(
            dists[1].distinctness_fallback.as_deref(),
            Some(DISTINCTNESS_FALLBACK_CREATOR_SEAT)
        );
        assert_eq!(dists[0].distinctness_fallback, None);
    }

    /// core#991 (codex r1): the creator seat grades a TEAM run only by the explicit `reduced`
    /// launch. A full contract whose workflow omits `distinct_evaluator` (a saved preset with
    /// `required_instruments: []` or `["judge"]`) still refuses the team run; the NON-team run of
    /// that contract keeps the disclosed fallback (core#850).
    #[test]
    fn a_full_contract_without_the_instrument_never_lets_a_team_run_grade_itself() {
        for declared in [vec![], vec![crate::assurance::JUDGE.to_string()]] {
            let full = crate::assurance::RunAssurance::new(Some(&declared), false);
            assert!(!full.enforces(crate::assurance::DISTINCT_EVALUATOR));
            let err = distribute_seated(
                &team_build_and_review(),
                &[seat("pi")],
                "r1",
                None,
                &[],
                &full,
            )
            .expect_err("a full team run is refused");
            assert!(
                err.downcast_ref::<crate::NoEligibleSeat>().is_some(),
                "{err:?}"
            );
            let dists =
                distribute_seated(&build_and_review(), &[seat("pi")], "r1", None, &[], &full)
                    .expect("a non-team run keeps the fallback");
            assert_eq!(
                dists[1].distinctness_fallback.as_deref(),
                Some(DISTINCTNESS_FALLBACK_CREATOR_SEAT)
            );
        }
    }

    /// D1 (c): `claude#2` listed but not signed in (health not usable) — refused too. The bench
    /// names it.
    #[test]
    fn d1_c_team_run_with_an_unusable_second_instance_is_refused() {
        let err = distribute_units_against_benched(
            &team_build_and_review(),
            &[seat("claude"), unusable(seat("claude#2"))],
            "r1",
            None,
            &[],
        )
        .expect_err("an instance that is not signed in cannot grade");
        let refusal = err
            .downcast_ref::<crate::NoEligibleSeat>()
            .unwrap_or_else(|| panic!("must be NoEligibleSeat: {err:?}"));
        assert_eq!(refusal.benched_seats.len(), 1);
        assert_eq!(refusal.benched_seats[0].cli, "claude#2");
        assert!(
            refusal
                .benched
                .starts_with("evaluator\u{2260}creator unsatisfiable for unit(s) [2]"),
            "{}",
            refusal.benched
        );
    }

    /// The all-builder shape: roster `[codex, claude(, claude#2)]`, a Claude-only build on claude,
    /// an unconstrained build on codex (first seat), and an unconstrained review that routes to
    /// codex — every roster seat but `claude#2` built.
    fn all_builder_units(team: bool) -> Vec<WorkUnit> {
        let mut b1 = skilled(1, "wicked-garden-repo-learn");
        b1.stage = StageKind::Build;
        let mut b2 = WorkUnit::pending("u2", "r1", 2, "Build the other thing");
        b2.stage = StageKind::Build;
        let mut review = WorkUnit::pending("u3", "r1", 3, "Review the things");
        review.stage = StageKind::Review;
        let mut units = vec![b1, b2, review];
        for u in &mut units {
            u.team_run = team;
        }
        units
    }

    /// D1 (d): an all-builder roster behaves like (a) with a second instance, like (b) without;
    /// and (e) the NON-team run of the same shape keeps today's `creator_seat`.
    #[test]
    fn d1_d_an_all_builder_roster_behaves_like_a_or_b() {
        let (_home, _env, _) = hermetic_home("d1-all-builder-home");
        let snapshot = published("d1-all-builder");
        let without = [seat_running("codex", "codex"), claude_seat("claude")];

        // (e) twin: non-team, today's behaviour — the review stays on a builder seat, disclosed.
        let dists =
            distribute_units_against(&all_builder_units(false), &without, "r1", Some(&snapshot))
                .expect("non-team routes");
        assert_eq!(dists[0].assigned_cli, "claude");
        assert_eq!(dists[1].assigned_cli, "codex");
        assert_eq!(dists[2].assigned_cli, "codex");
        assert_eq!(
            dists[2].distinctness_fallback.as_deref(),
            Some(DISTINCTNESS_FALLBACK_CREATOR_SEAT)
        );

        // (b) shape: team, full assurance, no second instance ⇒ refused, naming the unit.
        let err = distribute_seated(
            &all_builder_units(true),
            &without,
            "r1",
            Some(&snapshot),
            &[],
            &crate::assurance::RunAssurance::default(),
        )
        .expect_err("team run on an all-builder roster is refused");
        let refusal = err
            .downcast_ref::<crate::NoEligibleSeat>()
            .unwrap_or_else(|| panic!("must be NoEligibleSeat: {err:?}"));
        assert_eq!(
            refusal.benched,
            "evaluator\u{2260}creator unsatisfiable for unit(s) [3]: team run \u{2014} no seat \
             distinct from the creator and no usable second instance (add a signed-in codex#2 \
             to the roster); the run requires a distinct evaluator (distinct_evaluator) \u{2014} \
             launch with reduced assurance to let the creator's seat evaluate, disclosed on every \
             receipt"
        );

        // (a) shape: team, a usable claude#2 ⇒ the review moves there, `same_cli_instance`.
        let with = [
            seat_running("codex", "codex"),
            claude_seat("claude"),
            claude_seat("claude#2"),
        ];
        let dists =
            distribute_units_against(&all_builder_units(true), &with, "r1", Some(&snapshot))
                .expect("a usable instance satisfies it");
        assert_eq!(dists[2].assigned_cli, "claude#2");
        assert_eq!(
            dists[2].distinctness_fallback.as_deref(),
            Some(DISTINCTNESS_FALLBACK_SAME_CLI_INSTANCE)
        );
    }

    /// D1 (e): the NON-team launch of the (a)/(b) shape is byte-for-byte today's routing.
    #[test]
    fn d1_e_a_non_team_run_keeps_the_creator_seat_fallback() {
        let dists = distribute_units_against_benched(
            &build_and_review(),
            &[seat("claude")],
            "r1",
            None,
            &[],
        )
        .expect("a non-team run is not refused");
        assert_eq!(dists[1].assigned_cli, "claude");
        assert_eq!(
            dists[1].routing,
            RoutingInfo::Teamed {
                winner: "claude".into()
            }
        );
        assert_eq!(
            dists[1].distinctness_fallback.as_deref(),
            Some(DISTINCTNESS_FALLBACK_CREATOR_SEAT)
        );
        // …and with a second instance, the non-team run takes it exactly as today.
        let dists = distribute_units_against_benched(
            &build_and_review(),
            &[seat("claude"), seat("claude#2")],
            "r1",
            None,
            &[],
        )
        .expect("routes");
        assert_eq!(dists[1].assigned_cli, "claude#2");
        assert_eq!(
            dists[1].distinctness_fallback.as_deref(),
            Some(DISTINCTNESS_FALLBACK_SAME_CLI_INSTANCE)
        );
    }

    /// core#850 (EX-01): an ordinary run whose contract enforces `distinct_evaluator` — every run
    /// not launched `reduced` — refuses the bench-free creator-seat fallback with `NoEligibleSeat`,
    /// naming the units and the instance that would satisfy them; a second instance satisfies it,
    /// and a reduced run keeps the disclosed fallback (D1 (e) above).
    #[test]
    fn ex01_a_full_assurance_run_refuses_the_creator_seat_fallback() {
        let err = distribute_seated(
            &build_and_review(),
            &[seat("claude")],
            "r1",
            None,
            &[],
            &crate::assurance::RunAssurance::default(),
        )
        .expect_err("a full-assurance run is refused");
        let refusal = err
            .downcast_ref::<crate::NoEligibleSeat>()
            .expect("NoEligibleSeat");
        assert!(
            refusal.benched.contains("this run")
                && refusal.benched.contains("distinct_evaluator")
                && refusal.benched.contains("reduced assurance")
                && refusal.benched.contains("claude#2"),
            "{}",
            refusal.benched
        );
        let dists = distribute_seated(
            &build_and_review(),
            &[seat("claude"), seat("claude#2")],
            "r1",
            None,
            &[],
            &crate::assurance::RunAssurance::default(),
        )
        .expect("a second instance satisfies it");
        assert_eq!(dists[1].assigned_cli, "claude#2");
    }

    /// D1 (f): a bench-caused shortfall on a team run is refused exactly as today (the bench
    /// message, the bench as data).
    #[test]
    fn d1_f_a_bench_caused_team_shortfall_is_refused_as_today() {
        let roster = [seat("claude"), unusable(seat("codex"))];
        let team =
            distribute_units_against_benched(&team_build_and_review(), &roster, "r1", None, &[])
                .expect_err("refused");
        let legacy =
            distribute_units_against_benched(&build_and_review(), &roster, "r1", None, &[])
                .expect_err("refused");
        let (t, l) = (
            team.downcast_ref::<crate::NoEligibleSeat>().expect("typed"),
            legacy
                .downcast_ref::<crate::NoEligibleSeat>()
                .expect("typed"),
        );
        assert_eq!(t.benched, l.benched);
        // (core#1479) A sign-in bench is stamped with its re-probe time at the launch: two launches
        // a millisecond apart differ only there.
        let unstamped = |b: &[crate::domain::BenchedSeat]| {
            b.iter()
                .map(|s| crate::domain::BenchedSeat {
                    benched_until: None,
                    ..s.clone()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(unstamped(&t.benched_seats), unstamped(&l.benched_seats));
        assert_eq!(
            t.benched,
            "evaluator\u{2260}creator unsatisfiable for unit(s) [2]: distinct seat(s) benched; \
             1 of 2 seats benched: codex (not signed in (launcher health probe) \u{2014} launcher)"
        );
    }

    /// §8.1 order for a team run: a distinct CLI before a second instance of the creator's CLI.
    /// A non-team run keeps today's roster-order pick (the instance, listed first).
    #[test]
    fn d1_a_team_run_prefers_a_distinct_cli_over_a_second_instance() {
        let roster = [seat("claude"), seat("claude#2"), seat("codex")];
        let team =
            distribute_units_against_benched(&team_build_and_review(), &roster, "r1", None, &[])
                .expect("routes");
        assert_eq!(team[1].assigned_cli, "codex");
        assert_eq!(team[1].distinctness_fallback, None);
        let legacy =
            distribute_units_against_benched(&build_and_review(), &roster, "r1", None, &[])
                .expect("routes");
        assert_eq!(legacy[1].assigned_cli, "claude#2");
        assert_eq!(
            legacy[1].distinctness_fallback.as_deref(),
            Some(DISTINCTNESS_FALLBACK_SAME_CLI_INSTANCE)
        );
    }
    /// (DES-ASK-TEAM-CHAT-001 §4.1; T2 §8.1) The PA is the run's creator seat: on a team run every
    /// step the PA owns lands on the roster's FIRST seat (the pick, rotated there at launch) even
    /// when `governed_first` would order a governing seat ahead of it for a build unit; the
    /// evaluator still goes to a distinct seat. A legacy run keeps the governed-first order.
    #[test]
    fn a_team_runs_pa_steps_land_on_the_rosters_first_seat_whatever_governance_ordered() {
        let roster = [acp_seat("codex", false), acp_seat("claude", true)];
        assert!(!seat_governs(&roster[0]) && seat_governs(&roster[1]));
        let team =
            distribute_units_against_benched(&team_build_and_review(), &roster, "r1", None, &[])
                .expect("routes");
        assert_eq!(team[0].assigned_cli, "codex", "the PA builds");
        assert_eq!(
            team[0].routing,
            RoutingInfo::Teamed {
                winner: "codex".into()
            }
        );
        assert_eq!(
            team[0].assigned_invocation.as_deref(),
            Some("codex -p {PROMPT}")
        );
        assert_eq!(
            team[1].assigned_cli, "claude",
            "the review is seat-distinct"
        );
        let legacy =
            distribute_units_against_benched(&build_and_review(), &roster, "r1", None, &[])
                .expect("routes");
        assert_eq!(
            legacy[0].assigned_cli, "claude",
            "legacy: the governing seat builds"
        );
    }

    /// D1 (codex on #618): a TOOL build unit is no creator seat. Its `assigned_cli` is its own
    /// program token (`tool_distribution`), which here equals the only seat key (`claude`); a
    /// team run must not read that as "the review grades its creator" and refuse the plan.
    #[test]
    fn d1_a_tool_build_whose_program_is_a_seat_key_is_no_creator_seat() {
        for team in [true, false] {
            let mut build = WorkUnit::pending("u1", "r1", 1, "Build the thing");
            build.stage = StageKind::Build;
            build.tool_cmd = Some(vec!["claude".into(), "--version".into()]);
            let mut review = WorkUnit::pending("u2", "r1", 2, "Review the thing");
            review.stage = StageKind::Review;
            let mut units = [build, review];
            for u in &mut units {
                u.team_run = team;
            }
            let dists =
                distribute_units_against_benched(&units, &[seat("claude")], "r1", None, &[])
                    .unwrap_or_else(|e| {
                        panic!("team={team}: no seated creator, nothing to refuse: {e}")
                    });
            assert_eq!(dists[0].routing, RoutingInfo::Tool);
            assert_eq!(dists[0].assigned_cli, "claude");
            assert_eq!(dists[1].assigned_cli, "claude");
            assert_eq!(
                dists[1].routing,
                RoutingInfo::Teamed {
                    winner: "claude".into()
                }
            );
            assert_eq!(dists[1].distinctness_fallback, None, "team={team}");
        }
    }
    /// D1 (codex round 5 on #618): roster `[claude, claude#2]` with `claude#2` configured but NOT
    /// usable. The remedy must name `claude#2` — signing it in satisfies the run — and never send
    /// the operator to add a `claude#3`. An unusable seat is benched (`launcher_benched`), so this
    /// refusal is the BENCH arm's: it names `claude#2` and its reason. The team arm (and its
    /// `next_instance_key` remedy) is reached only on a bench-free roster, where every configured
    /// instance is usable.
    #[test]
    fn d1_an_unusable_configured_instance_is_named_not_a_fresh_one() {
        let err = distribute_units_against_benched(
            &team_build_and_review(),
            &[seat("claude"), unusable(seat("claude#2"))],
            "r1",
            None,
            &[],
        )
        .expect_err("refused");
        let refusal = err
            .downcast_ref::<crate::NoEligibleSeat>()
            .unwrap_or_else(|| panic!("must be NoEligibleSeat: {err:?}"));
        assert_eq!(
            refusal.benched,
            "evaluator\u{2260}creator unsatisfiable for unit(s) [2]: distinct seat(s) benched; \
             1 of 2 seats benched: claude#2 (not signed in (launcher health probe) \u{2014} launcher)"
        );
        assert!(!refusal.benched.contains("claude#3"), "{}", refusal.benched);
        assert_eq!(
            err.to_string(),
            "no eligible seat for r1: evaluator\u{2260}creator unsatisfiable for unit(s) [2]: \
             distinct seat(s) benched; 1 of 2 seats benched: claude#2 (not signed in (launcher \
             health probe) \u{2014} launcher) \u{2014} sign a seat in, or add one, before launching"
        );
    }

    // ── DES-TEAMING-002 T6 review round 2, D1: member steps are placed BEFORE the fence ────────

    /// A team run of `[member build (owner: team), <evaluator stage>]` (optionally led by a PA
    /// build), every unit stamped `team_run`.
    fn team_member_build_then(stage: StageKind, pa_build: bool) -> Vec<WorkUnit> {
        let mut units = Vec::new();
        if pa_build {
            let mut b = WorkUnit::pending("u0", "r1", 0, "Build the base");
            b.stage = StageKind::Build;
            units.push(b);
        }
        let mut member = WorkUnit::pending("u1", "r1", 1, "Build the thing");
        member.stage = StageKind::Build;
        member.owner = crate::workflow::StepOwner::Team;
        units.push(member);
        let mut check = WorkUnit::pending("u2", "r1", 2, "Check the thing");
        check.stage = stage;
        units.push(check);
        for u in &mut units {
            u.team_run = true;
        }
        units
    }

    /// D1 (review round 2 on #628): roster `[claude (PA), codex]`, a member Build step and a
    /// Review unit. The member's build lands on codex, so the review must NOT land on codex too
    /// (codex would grade codex's build). evaluator≠creator must see the member's FINAL seat.
    #[test]
    fn t6_d1_a_review_never_lands_on_the_seat_a_member_build_was_moved_to() {
        for stage in [StageKind::Review, StageKind::Test] {
            let units = team_member_build_then(stage, false);
            let dists = distribute_units_against_benched(
                &units,
                &[seat("claude"), seat("codex")],
                "r1",
                None,
                &[],
            )
            .unwrap_or_else(|e| panic!("{stage:?}: {e:#}"));
            assert_eq!(
                dists[0].assigned_cli, "codex",
                "{stage:?}: the member's seat"
            );
            assert_ne!(
                dists[1].assigned_cli, dists[0].assigned_cli,
                "{stage:?}: the evaluator is on the member builder's seat"
            );
            assert_eq!(
                dists[1].assigned_cli, "claude",
                "{stage:?}: claude built nothing"
            );
            assert_eq!(dists[1].distinctness_fallback, None, "{stage:?}");
        }
    }

    /// D1: with a PA build AND a member build, every seat of `[claude, codex]` built: the
    /// evaluator has nowhere distinct to go, and the team run is refused by name (never graded on
    /// a builder seat, never silently).
    #[test]
    fn t6_d1_a_pa_build_and_a_member_build_leave_no_evaluator_seat_and_refuse() {
        for stage in [StageKind::Review, StageKind::Test] {
            let units = team_member_build_then(stage, true);
            // Full assurance (a team run's contract unless launched reduced, core#991).
            let err = distribute_seated(
                &units,
                &[seat("claude"), seat("codex")],
                "r1",
                None,
                &[],
                &crate::assurance::RunAssurance::default(),
            )
            .expect_err("both seats built: no distinct evaluator");
            let refusal = err
                .downcast_ref::<crate::NoEligibleSeat>()
                .unwrap_or_else(|| panic!("{stage:?}: must be NoEligibleSeat: {err:?}"));
            assert!(
                refusal
                    .benched
                    .starts_with("evaluator\u{2260}creator unsatisfiable for unit(s) [2]"),
                "{stage:?}: {}",
                refusal.benched
            );
        }
    }

    /// D1: a member's own Review step (owner: team) of a member build is moved off the builder's
    /// seat by the fence, but never onto the PA's (a member step is never the PA's): with a third
    /// seat it lands there.
    #[test]
    fn t6_d1_a_member_review_moved_by_the_fence_never_lands_on_the_pa() {
        let mut units = team_member_build_then(StageKind::Review, false);
        units[1].owner = crate::workflow::StepOwner::Team;
        let dists = distribute_units_against_benched(
            &units,
            &[seat("claude"), seat("codex"), seat("pi")],
            "r1",
            None,
            &[],
        )
        .expect("a third seat is distinct from the builder and the PA");
        assert_eq!(dists[0].assigned_cli, "codex");
        assert_eq!(dists[1].assigned_cli, "pi", "not the PA, not the builder");
        // Without the third seat, full assurance: refused, never the PA and never the builder.
        let err = distribute_seated(
            &units,
            &[seat("claude"), seat("codex")],
            "r1",
            None,
            &[],
            &crate::assurance::RunAssurance::default(),
        )
        .expect_err("no seat is distinct from both the member builder and the PA");
        assert!(
            err.downcast_ref::<crate::NoEligibleSeat>().is_some(),
            "{err:?}"
        );
    }

    /// (operator decision 2026-10-18) A member step on a roster with no seat but the PA's is not a
    /// refused run: it stays on the PA, disclosed on `seatConstraint`. With a second seat it goes
    /// there, and nothing is disclosed.
    #[test]
    fn a_member_step_with_no_member_seat_runs_on_the_pa_disclosed() {
        let team_step = || {
            let mut u = WorkUnit::pending("u1", "r1", 1, "Reproduce the bug");
            u.stage = StageKind::Recon;
            u.owner = crate::workflow::StepOwner::Team;
            u.team_run = true;
            vec![u]
        };
        let dists =
            distribute_units_against_benched(&team_step(), &[seat("claude")], "r1", None, &[])
                .expect("a one-seat team run is not refused for its member step");
        assert_eq!(dists[0].assigned_cli, "claude", "it runs on the PA");
        let why = dists[0].seat_constraint.as_deref().unwrap_or_default();
        assert!(
            why.contains("no signed-in seat distinct from the PA (claude)"),
            "disclosed: {why}"
        );
        let dists = distribute_units_against_benched(
            &team_step(),
            &[seat("claude"), seat("codex")],
            "r1",
            None,
            &[],
        )
        .unwrap();
        assert_eq!(dists[0].assigned_cli, "codex", "a member seat takes it");
        assert_eq!(dists[0].seat_constraint, None);
    }

    /// A member's read step (neutral, no code) is no creator seat: on `[claude (PA), codex]` a
    /// member triage on codex, a PA build on claude and a review leave the review its distinct
    /// seat (codex), under full assurance. A member BUILD still is a creator seat (the D1 test
    /// above refuses that roster).
    #[test]
    fn a_member_read_step_does_not_take_the_evaluator_seat() {
        let mut triage = WorkUnit::pending("u1", "r1", 1, "Triage");
        triage.stage = StageKind::Recon;
        triage.owner = crate::workflow::StepOwner::Team;
        let mut build = WorkUnit::pending("u2", "r1", 2, "Fix");
        build.stage = StageKind::Build;
        build.role = crate::workflow::PhaseRole::Creator;
        build.executes_code = true;
        let mut review = WorkUnit::pending("u3", "r1", 3, "Review");
        review.stage = StageKind::Review;
        review.role = crate::workflow::PhaseRole::Evaluator;
        let mut units = vec![triage, build, review];
        for u in &mut units {
            u.team_run = true;
        }
        let dists = distribute_seated(
            &units,
            &[seat("claude"), seat("codex")],
            "r1",
            None,
            &[],
            &crate::assurance::RunAssurance::default(),
        )
        .expect("the review has a distinct seat");
        assert_eq!(dists[0].assigned_cli, "codex", "the member's triage");
        assert_eq!(dists[1].assigned_cli, "claude", "the PA's build");
        assert_eq!(
            dists[2].assigned_cli, "codex",
            "reviewed off the builder's seat"
        );
        assert_eq!(dists[2].distinctness_fallback, None);
    }

    // ── crew#477: a build unit is never routed to an ungoverned seat while a governed one is
    //    eligible; with none, the plan is degraded with the reason ─────────────────────────────

    /// A seat with an ACP adapter whose admission to input governance is `admitted`.
    fn acp_seat(key: &str, admitted: bool) -> AgenticCli {
        let mut c = seat_running(key, key);
        c.acp = Some(wicked_council::types::AcpConfig {
            binary: format!("{key}-acp"),
            start_args: vec![],
            transport: Default::default(),
            auth_method: None,
            acp_input_governance: admitted,
            os_sandbox: false,
            acp_governance_env: None,
            verified_version: None,
            // IG1-core-2: an unadmitted seat here REFUSES the OS-sandbox floor, so it is of class
            // `none` and the governed-first / degrade tests keep their negative case.
            governance_floor: (!admitted).then_some(false),
        });
        c
    }

    /// A unit at `ord` whose description classifies to `stage`.
    fn described(ord: u32, description: &str, stage: StageKind) -> WorkUnit {
        let u = WorkUnit::pending(format!("u{ord}"), "s1", ord, description.to_string());
        assert_eq!(
            u.stage, stage,
            "fixture description must classify as {stage:?}"
        );
        u
    }

    #[test]
    fn seat_governs_reads_the_seats_governance_class() {
        // AcpInputGovernance.
        assert!(seat_governs(&acp_seat("claude", true)));
        // None: an unadmitted adapter whose record refuses the floor (`governance_floor = false`).
        assert!(!seat_governs(&acp_seat("pi", false)));
        // OsSandboxFloor: an unadmitted adapter with the floor left on, and a wrapped seat.
        let mut floor_pi = acp_seat("pi", false);
        floor_pi.acp.as_mut().unwrap().governance_floor = None;
        assert!(
            seat_governs(&floor_pi),
            "pi-acp sits on the OS-sandbox floor"
        );
        let wrapped = |key: &str| AgenticCli {
            acp: None,
            ..seat_running(key, key)
        };
        assert!(seat_governs(&wrapped("claude")));
        assert!(
            seat_governs(&wrapped("copilot")),
            "copilot sits on the floor"
        );
        // codex: on the floor only while its own sandbox is bounded.
        assert!(
            !seat_governs(&wrapped("codex")),
            "codex with no --sandbox mode has no recorded boundary"
        );
        let bounded = AgenticCli {
            trust_flags: vec!["--sandbox".into(), "workspace-write".into()],
            ..wrapped("codex")
        };
        assert!(seat_governs(&bounded));
    }

    #[test]
    fn a_build_unit_skips_an_ungoverned_seat_first_in_the_roster_for_a_governed_one() {
        // crew#477's shape: "Present the proposed plan … launch nothing until it is approved"
        // became its own BUILD unit and landed on pi (acp_input_governance=false), which then ran
        // the whole test suite unchecked. With a governed seat eligible it must not.
        let roster = [acp_seat("pi", false), acp_seat("claude", true)];
        let units = [
            described(1, "Research the repository layout", StageKind::Recon),
            described(
                2,
                "Present the proposed plan at the intake gate and launch nothing until it is approved.",
                StageKind::Build,
            ),
        ];
        let dists = distribute_units_against(&units, &roster, "s1", None).unwrap();
        assert_eq!(
            dists[0].assigned_cli, "pi",
            "a recon unit keeps roster order"
        );
        assert_eq!(dists[1].assigned_cli, "claude", "{:?}", dists[1]);
        assert_eq!(dists[1].degraded_reason, None);
    }

    #[test]
    fn a_build_unit_with_no_governed_seat_eligible_is_routed_degraded_by_name() {
        // claude is on the roster but benched: pi is the only eligible seat.
        let mut claude = acp_seat("claude", true);
        claude.health = Some(wicked_council::types::SeatHealth {
            usable: false,
            reason: Some("signed out".into()),
        });
        let roster = [claude, acp_seat("pi", false)];
        let units = [described(1, "Implement the fix", StageKind::Build)];
        let dists = distribute_units_against(&units, &roster, "s1", None).unwrap();
        assert_eq!(dists[0].assigned_cli, "pi");
        let why = dists[0].degraded_reason.as_deref().expect("degraded");
        assert!(
            why.contains("1 of 2"),
            "the bench summary still leads: {why}"
        );
        assert!(
            why.contains("unit 1 (build) runs on 'pi', which does not enforce input governance"),
            "{why}"
        );
    }

    #[test]
    fn review_units_are_not_degraded_for_an_ungoverned_seat() {
        // The evaluator≠creator fence moves the review OFF the governed builder seat by design;
        // it runs read-only, so its seat is not a governance degrade.
        let roster = [acp_seat("claude", true), acp_seat("pi", false)];
        let units = [
            described(1, "Implement the fix", StageKind::Build),
            described(2, "Review the change", StageKind::Review),
        ];
        let dists = distribute_units_against(&units, &roster, "s1", None).unwrap();
        assert_eq!(dists[0].assigned_cli, "claude");
        assert_eq!(dists[1].assigned_cli, "pi");
        assert_eq!(dists[0].degraded_reason, None);
        assert_eq!(dists[1].degraded_reason, None);
    }

    // ── core#810: the per-phase worker pool (one creator + pool − 1 monitors) ─────────────────

    /// core#810: the dispatch-time re-fill. After a failover moved the creator onto a former
    /// monitor, and a monitor was benched since distribution, the fill never names the creator,
    /// the PA or a benched seat; the freed seat fills in, and a new shortfall names what is
    /// missing.
    #[test]
    fn the_pool_is_refilled_against_the_current_seats_at_dispatch_810() {
        use crate::domain::StageKind;
        let mut u = pooled(staged(1, StageKind::Build), 3, true);
        let clis: Vec<String> = ["claude", "codex", "pi", "claude#2"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        // As distributed: creator codex (a member step), PA claude, monitors pi + claude#2.
        u.assigned_cli = Some("codex".into());
        let p = refill_pool(&u, &clis, &[], Some("claude")).unwrap();
        assert_eq!(p.monitors, ["pi", "claude#2"]);
        // Failover onto pi, and claude#2 benched since: pi is the creator now, codex is free.
        u.assigned_cli = Some("pi".into());
        let bench = [BenchedSeat {
            cli: "claude#2".into(),
            reason: "not_logged_in".into(),
            source: "worker".into(),
            governed_only: false,
            benched_until: None,
            strikes: 0,
            replaced: None,
        }];
        let p = refill_pool(&u, &clis, &bench, Some("claude")).unwrap();
        assert_eq!(p.monitors, ["codex"], "{p:?}");
        assert_eq!((p.requested, p.seated), (3, 2));
        assert_eq!(p.missing, ["claude#2"]);
        assert!(p.shortfall.is_some());
        // No primary recorded: the PA is the first eligible seat, as distribution has it.
        let p = refill_pool(&u, &clis, &bench, None).unwrap();
        assert!(!p.monitors.contains(&"claude".to_string()), "{p:?}");
        // A pool of 1 or an unseated unit: nothing.
        u.assigned_cli = None;
        assert_eq!(refill_pool(&u, &clis, &[], None), None);
    }

    fn pooled(mut u: WorkUnit, pool: u8, team_run: bool) -> WorkUnit {
        u.pool = Some(pool);
        u.team_run = team_run;
        u
    }

    /// core#810, N ≤ available: a team build with pool 3 seats its creator (the PA, `claude`)
    /// plus two monitors from DISTINCT signed-in instances — model-distinct first (`codex`, `pi`)
    /// before another instance of the creator's cli — and a team review with pool 2 keeps the
    /// evaluator≠creator fence (it lands off the builder) and takes a monitor that is neither its
    /// own seat nor the PA. No shortfall, nothing missing.
    #[test]
    fn pool_fills_monitors_from_distinct_signed_in_instances_810() {
        use crate::domain::StageKind;
        let units = [
            pooled(staged(1, StageKind::Build), 3, true),
            pooled(staged(2, StageKind::Review), 2, true),
        ];
        let roster = [seat("claude"), seat("claude#2"), seat("codex"), seat("pi")];
        let dists = distribute_units_against_benched(&units, &roster, "r1", None, &[])
            .expect("a pool never refuses the run");
        assert_eq!(dists[0].assigned_cli, "claude");
        let build = dists[0].pool.as_ref().expect("pool 3 is disclosed");
        assert_eq!(
            build,
            &PoolSeating {
                requested: 3,
                seated: 3,
                monitors: vec!["codex".into(), "pi".into()],
                missing: vec![],
                shortfall: None,
            }
        );
        let review_seat = dists[1].assigned_cli.as_str();
        assert_ne!(review_seat, "claude", "evaluator≠creator still holds");
        let review = dists[1].pool.as_ref().expect("pool 2 is disclosed");
        assert_eq!((review.requested, review.seated), (2, 2));
        assert_eq!(review.monitors.len(), 1);
        assert!(
            review.monitors[0] != review_seat && review.monitors[0] != "claude",
            "a monitor is never the unit's own seat nor the PA: {review:?}"
        );
        for d in &dists {
            let p = d.pool.as_ref().unwrap();
            assert!(!p.monitors.contains(&d.assigned_cli), "{p:?}");
        }
    }

    /// core#810, N > available: pool 4 on a roster with one more signed-in instance and a
    /// signed-out `codex` seats SHORT — creator + `claude#2` — and discloses requested 4 /
    /// seated 2 / missing `[codex]` with the reason. The run is NOT refused.
    #[test]
    fn pool_larger_than_the_signed_in_instances_seats_short_and_discloses_810() {
        use crate::domain::StageKind;
        let units = [pooled(staged(1, StageKind::Build), 4, true)];
        let roster = [seat("claude"), seat("claude#2"), unusable(seat("codex"))];
        let dists = distribute_units_against_benched(&units, &roster, "r1", None, &[])
            .expect("a shortfall continues with what is available");
        let p = dists[0].pool.as_ref().unwrap();
        assert_eq!((p.requested, p.seated), (4, 2));
        assert_eq!(p.monitors, vec!["claude#2".to_string()]);
        assert_eq!(p.missing, vec!["codex".to_string()]);
        let why = p.shortfall.as_deref().expect("a shortfall says why");
        assert!(
            why.starts_with("pool 4, seated 2:") && why.contains("not signed in: codex"),
            "{why}"
        );
        // A one-seat roster: nothing distinct to seat and nothing benched — the remedy is a new
        // instance, still not a refusal.
        let dists =
            distribute_units_against_benched(&units, &[seat("claude")], "r1", None, &[]).unwrap();
        let p = dists[0].pool.as_ref().unwrap();
        assert_eq!((p.requested, p.seated, p.monitors.len()), (4, 1, 0));
        assert!(p.missing.is_empty());
        assert!(
            p.shortfall
                .as_deref()
                .unwrap()
                .contains("declare and sign in another seat instance"),
            "{p:?}"
        );
    }

    /// core#810: a pool of 1 (or none) and a tool unit disclose nothing; a pool on a NON-team
    /// unit seats its creator alone and says monitors watch only on a team run.
    #[test]
    fn pool_of_one_is_silent_and_a_non_team_pool_says_why_810() {
        use crate::domain::StageKind;
        let roster = [seat("claude"), seat("codex")];
        let units = [
            staged(1, StageKind::Build),
            pooled(staged(2, StageKind::Build), 1, true),
            pooled(staged(3, StageKind::Build), 3, false),
        ];
        let dists = distribute_units_against_benched(&units, &roster, "r1", None, &[]).unwrap();
        assert_eq!(dists[0].pool, None);
        assert_eq!(dists[1].pool, None);
        let p = dists[2].pool.as_ref().unwrap();
        assert_eq!((p.requested, p.seated, p.monitors.len()), (3, 1, 0));
        assert!(
            p.shortfall
                .as_deref()
                .unwrap()
                .contains("only on a team run"),
            "{p:?}"
        );
    }

    /// A report plan as distribution sees it: a team member's read step gathering (`understand`,
    /// owner team — no author by dispatch) and the critique that rechecks it, both routed to `a`.
    fn gather_and_check(rubric: Option<&str>) -> [WorkUnit; 2] {
        let mut gather = WorkUnit::pending("s1:trace", "s1", 1, "Trace the cause");
        gather.stage = crate::domain::StageKind::Recon;
        gather.catalog = Some("understand".into());
        gather.owner = crate::workflow::StepOwner::Team;
        let mut check = WorkUnit::pending("s1:findings", "s1", 2, "Recheck the findings");
        check.stage = crate::domain::StageKind::Review;
        check.role = crate::workflow::PhaseRole::Evaluator;
        check.catalog = Some("critique".into());
        check.rubric = rubric.map(str::to_string);
        [gather, check]
    }

    /// (DES-CATALOG-002 §5.1, report-author provenance) A cited-findings step is never seated on its
    /// gatherer's seat — a read step's, which authors nothing by dispatch, included — while a check
    /// without that rubric keeps today's rule (no builder, nothing to be distinct from).
    #[test]
    fn a_cited_findings_step_is_never_seated_on_its_gatherers_seat() {
        let clis = [seat("a"), seat("b")];
        let keys = vec!["a".to_string(), "b".to_string()];
        for (rubric, want) in [
            (Some(crate::rubric::CITED_FINDINGS), "b"),
            (Some(crate::rubric::FIDELITY_TO_SOURCE), "b"),
            (Some(crate::rubric::PARITY), "a"),
            (None, "a"),
        ] {
            let units = gather_and_check(rubric);
            let mut dists = [
                routed_dist("a", "run-a {PROMPT}"),
                routed_dist("a", "run-a {PROMPT}"),
            ];
            let (same, _) = enforce_evaluator_distinct(
                &units,
                &mut dists,
                &keys,
                &clis,
                &[None, None],
                false,
                None,
                &[],
            );
            assert!(same.is_empty(), "{rubric:?}");
            assert_eq!(dists[0].assigned_cli, "a", "the gatherer stays");
            assert_eq!(dists[1].assigned_cli, want, "{rubric:?}");
        }
        // With no other seat the check stays, and is reported for the existing disclosure.
        let units = gather_and_check(Some(crate::rubric::CITED_FINDINGS));
        let mut dists = [
            routed_dist("a", "run-a {PROMPT}"),
            routed_dist("a", "run-a {PROMPT}"),
        ];
        let (same, _) = enforce_evaluator_distinct(
            &units,
            &mut dists,
            &["a".to_string()],
            &[seat("a")],
            &[None, None],
            false,
            None,
            &[],
        );
        assert_eq!(same, vec![2]);
    }

    #[test]
    fn semantic_is_seated_off_the_reports_final_seat_and_two_seats_disclose() {
        let [gather, review] = gather_and_check(Some(crate::rubric::CITED_FINDINGS));
        let mut semantic = review.clone();
        semantic.ord = 3;
        let units = [gather, review, semantic];
        for keys in [
            vec!["a".into(), "b".into(), "c".into()],
            vec!["a".into(), "b".into()],
        ] {
            let clis = keys.iter().map(|k: &String| seat(k)).collect::<Vec<_>>();
            let mut dists = [
                routed_dist("a", "run-a {PROMPT}"),
                routed_dist("a", "run-a {PROMPT}"),
                routed_dist("b", "run-b {PROMPT}"),
            ];
            let (same, _) = enforce_evaluator_distinct(
                &units,
                &mut dists,
                &keys,
                &clis,
                &[None, None, None],
                false,
                None,
                &[],
            );
            assert_eq!(dists[1].assigned_cli, "b");
            if keys.len() == 3 {
                assert_eq!(dists[2].assigned_cli, "c");
                assert!(same.is_empty());
            } else {
                assert_eq!(same, [3]);
            }
        }
    }

    // ── DES-STANDIN-001 C3: stand-in fill at distribution ──────────────────────────────────

    fn aware(consent: bool, parties: &[&str]) -> crate::assurance::RunAssurance {
        crate::standin::LaunchStandIn {
            pause_on_reviewer_quota: false,
            review_routing: None,
            review_models: Default::default(),
            aware: true,
            parties: parties.iter().map(|p| p.to_string()).collect(),
            consent: consent.then(|| crate::standin::StandInConsent {
                scope: crate::standin::SCOPE_JOB.into(),
                by: "operator".into(),
                at: 1,
                via: "launch".into(),
            }),
        }
        .apply(crate::assurance::RunAssurance::new(None, false))
    }

    fn two_seat_report() -> [WorkUnit; 3] {
        use crate::workflow::{PhaseRole, StepOwner};
        let read = |n, name: &str| {
            let mut unit = WorkUnit::pending(format!("r:{name}"), "r", n, name);
            unit.team_run = true;
            unit.stage = StageKind::Recon;
            unit.role = PhaseRole::Neutral;
            unit.catalog = Some("understand".into());
            unit.worktree_guarded = true;
            unit.executes_code = false;
            unit
        };
        let mut gather = read(1, "gather");
        gather.owner = StepOwner::Team;
        let synthesize = read(2, "synthesize");
        let mut check = WorkUnit::pending("r:check", "r", 3, "Check the report against the source");
        check.team_run = true;
        check.stage = StageKind::Review;
        check.role = PhaseRole::Evaluator;
        check.catalog = Some("critique".into());
        check.rubric = Some(crate::rubric::FIDELITY_TO_SOURCE.into());
        check.worktree_guarded = true;
        [gather, synthesize, check]
    }

    fn read_and_check() -> [WorkUnit; 2] {
        let [_, mut read, mut check] = two_seat_report();
        read.ord = 1;
        check.ord = 2;
        check.rubric = None;
        [read, check]
    }

    #[test]
    fn a_saved_answer_is_checked_by_another_eligible_seat() {
        for (lead, reviewer) in [("claude", "codex"), ("codex", "claude")] {
            let plan = distribute_seated(
                &read_and_check(),
                &[seat(lead), seat(reviewer)],
                "r",
                None,
                &[],
                &aware(false, &[]),
            )
            .expect("two ready seats can split a read-only brief and its critique");
            assert_eq!(plan[0].assigned_cli, lead);
            assert_eq!(plan[1].assigned_cli, reviewer);
            assert!(plan[1].stand_in.is_none());
        }
    }

    #[test]
    fn a_saved_answer_tracks_reassignment_without_claiming_unrelated_reads() {
        let [mut read, check] = read_and_check();
        read.assigned_cli = Some("claude".into());
        read.gathered_by = vec!["codex".into()];
        let mut units = [read, check];
        assert_eq!(
            crate::pipeline::work_authors(&units, 2),
            ["claude", "codex"]
        );
        units[1].catalog = Some("review".into());
        assert!(crate::pipeline::work_authors(&units, 2).is_empty());
        units[1].catalog = Some("critique".into());
        units[0].id = "r:pa-scope".into();
        assert!(crate::pipeline::work_authors(&units, 2).is_empty());
    }

    #[test]
    fn a_saved_answer_uses_a_different_review_model_with_one_seat() {
        let mut claude = seat_named("claude", "Claude Code");
        claude.review_models = vec!["m1".into(), "m2".into()];
        claude.headless_invocation = "run-claude --model m1 {PROMPT}".into();
        let plan = distribute_seated(
            &read_and_check(),
            &[claude],
            "r",
            None,
            &[],
            &aware(true, &[]),
        )
        .expect("a consented stand-in on the alternate model");
        assert_eq!(plan[0].assigned_cli, "claude");
        assert_eq!(plan[1].assigned_cli, "claude~1");
        let review = plan[1].stand_in.as_ref().expect("disclosed stand-in");
        assert_eq!(review.builder_model.as_deref(), Some("m1"));
        assert_eq!(review.model.as_deref(), Some("m2"));
    }

    #[test]
    fn two_seat_report_keeps_a_real_evaluator_before_asking_for_a_stand_in() {
        for (lead, reviewer) in [("claude", "codex"), ("codex", "claude")] {
            for consent in [false, true] {
                let plan = distribute_seated(
                    &two_seat_report(),
                    &[seat(lead), seat(reviewer)],
                    "r",
                    None,
                    &[],
                    &aware(consent, &[]),
                )
                .expect("the lead can gather and synthesize without consuming the reviewer");
                assert_eq!(plan[0].assigned_cli, lead);
                assert_eq!(plan[1].assigned_cli, lead);
                assert_eq!(plan[2].assigned_cli, reviewer);
                assert!(plan.iter().all(|p| p.stand_in.is_none()));
                assert!(plan[2].distinctness_fallback.is_none());
                assert!(plan[0].seat_constraint.as_ref().unwrap().contains(reviewer));
            }
        }
    }

    #[test]
    fn two_seat_report_does_not_change_a_three_seat_or_single_seat_plan() {
        let units = two_seat_report();
        let roster = [seat("claude"), seat("codex"), seat("opencode")];
        let plan = distribute_seated(&units, &roster, "r", None, &[], &aware(false, &[])).unwrap();
        assert_eq!(plan[0].assigned_cli, "codex");
        assert_eq!(plan[1].assigned_cli, "claude");
        assert_eq!(plan[2].assigned_cli, "opencode");
        let single = &roster[..1];
        let err =
            distribute_seated(&units, single, "r", None, &[], &aware(false, &[])).unwrap_err();
        assert!(err.is::<StandInNeeded>());
        let plan = distribute_seated(&units, single, "r", None, &[], &aware(true, &[])).unwrap();
        assert!(plan[2].stand_in.is_some());
    }

    // ── judge starvation: a repo-bound 3-seat report keeps its member gather on the lead ──────────

    /// The incident shape: triage (PA), trace (the member's step), findings (the check). The same
    /// three-unit report as [`two_seat_report`] with the first two units' owners and order swapped.
    fn incident_report() -> [WorkUnit; 3] {
        use crate::workflow::StepOwner;
        let [mut gather, mut write, mut check] = two_seat_report();
        // triage is the PA's, trace the member's
        gather.owner = StepOwner::Pa;
        write.owner = StepOwner::Team;
        check.rubric = Some(crate::rubric::CITED_FINDINGS.into());
        [gather, write, check]
    }

    fn roster3() -> [AgenticCli; 3] {
        [seat("claude"), seat("codex"), seat("opencode")]
    }

    fn seats_of(plan: &[Distribution]) -> Vec<String> {
        plan.iter().map(|d| d.assigned_cli.clone()).collect()
    }

    /// The seats that may judge the check of a plan: not a gatherer or writer (units 0 and 1) and not
    /// the evaluator's own seat (unit 2), exactly the gate's exclusion for a report check.
    fn judge_seats(plan: &[Distribution], roster: &[AgenticCli]) -> Vec<String> {
        roster
            .iter()
            .map(|c| c.key.clone())
            .filter(|k| {
                *k != plan[0].assigned_cli
                    && *k != plan[1].assigned_cli
                    && *k != plan[2].assigned_cli
            })
            .collect()
    }

    #[test]
    fn a_bound_three_seat_report_keeps_the_gather_on_the_lead_and_leaves_an_evaluator_and_a_judge()
    {
        for (name, units) in [
            ("sourced-report", two_seat_report()),
            ("investigate-incident", incident_report()),
        ] {
            for consent in [false, true] {
                let roster = roster3();
                let plan = distribute_seated_bound(
                    &units,
                    &roster,
                    "r",
                    None,
                    &[],
                    &aware(consent, &[]),
                    true,
                )
                .unwrap();
                // both reads on the lead, the check elsewhere
                assert_eq!(plan[0].assigned_cli, "claude", "{name}");
                assert_eq!(plan[1].assigned_cli, "claude", "{name}");
                assert_ne!(plan[2].assigned_cli, "claude", "{name}");
                // a real evaluator and a seat left for the judge, pairwise distinct from the authors
                assert!(plan[2].distinctness_fallback.is_none(), "{name}");
                assert!(plan.iter().all(|p| p.stand_in.is_none()), "{name}");
                let judges = judge_seats(&plan, &roster);
                assert_eq!(judges.len(), 1, "{name}: {plan:?}");
                assert!(judges[0] != "claude" && judges[0] != plan[2].assigned_cli);
                // disclosed on the member's unit
                let member = if name == "sourced-report" { 0 } else { 1 };
                let said = plan[member].seat_constraint.as_deref().unwrap_or_default();
                assert!(said.contains("judge"), "{name}: {said}");
            }
        }
    }

    #[test]
    fn an_unbound_or_legacy_three_seat_report_keeps_the_member_gather() {
        for units in [two_seat_report(), incident_report()] {
            let roster = roster3();
            let today = seats_of(
                &distribute_seated(&units, &roster, "r", None, &[], &aware(false, &[])).unwrap(),
            );
            let unbound = seats_of(
                &distribute_seated_bound(
                    &units,
                    &roster,
                    "r",
                    None,
                    &[],
                    &aware(false, &[]),
                    false,
                )
                .unwrap(),
            );
            assert_eq!(unbound, today);
            // the member's step is on a seat other than the lead, as the guard test above pins
            let member = units
                .iter()
                .position(|u| u.owner == crate::workflow::StepOwner::Team)
                .unwrap();
            assert_ne!(today[member], "claude");
        }
    }

    #[test]
    fn editing_a_plan_reserves_the_judge_only_before_any_work_has_run() {
        use crate::domain::UnitStatus;
        let mut old = two_seat_report();
        let edited = two_seat_report();
        let plan = |cursor, units: &[WorkUnit]| {
            distribute_seated_bound(
                &edited,
                &roster3(),
                "r",
                None,
                &[],
                &aware(false, &[]),
                may_reserve_on_edit(cursor, units),
            )
            .unwrap()
        };
        for status in [UnitStatus::Pending, UnitStatus::Distributed] {
            for u in &mut old {
                u.status = status;
            }
            assert!(may_reserve_on_edit(0, &old));
            let planned = plan(0, &old);
            assert_eq!(planned[0].assigned_cli, planned[1].assigned_cli);
            assert_ne!(planned[1].assigned_cli, planned[2].assigned_cli);
            assert_eq!(judge_seats(&planned, &roster3()).len(), 1);
        }
        assert!(!may_reserve_on_edit(0, &[]));
        assert!(!may_reserve_on_edit(1, &old));
        for status in [UnitStatus::Done, UnitStatus::Rejected] {
            old[0].status = status;
            assert!(!may_reserve_on_edit(0, &old));
            let planned = plan(0, &old);
            assert_ne!(planned[0].assigned_cli, planned[1].assigned_cli);
        }
    }

    #[test]
    fn the_judge_reservation_leaves_pins_started_runs_and_limits_alone() {
        let roster = roster3();
        let assurance = aware(false, &[]);
        let candidates: [Candidates; 3] = [None, None, None];
        let ok = |units: &[WorkUnit], cands: &[Candidates]| {
            report_gather_on_lead_for_judge(units, &roster, cands, &assurance, true)
        };
        assert!(ok(&two_seat_report(), &candidates));
        assert!(ok(&incident_report(), &candidates));
        // unbound
        assert!(!report_gather_on_lead_for_judge(
            &two_seat_report(),
            &roster,
            &candidates,
            &assurance,
            false
        ));
        // a skill limit that excludes the lead on either read keeps its seat
        for index in [0, 1] {
            let mut cands: [Candidates; 3] = [None, None, None];
            cands[index] = Some((vec![seat("codex")], "skill constraint".into()));
            assert!(!ok(&two_seat_report(), &cands), "read {index}");
        }
        // no seat other than the lead admits the check
        let mut cands: [Candidates; 3] = [None, None, None];
        cands[2] = Some((vec![seat("claude")], "skill constraint".into()));
        assert!(!ok(&two_seat_report(), &cands));
        // an explicit reviewer pin on the check
        let mut units = two_seat_report();
        units[2].reviewer_seat = Some("opencode".into());
        assert!(!ok(&units, &candidates));
        // started or reassigned: any attempt, member step, author or gatherer record
        let started: [fn(&mut WorkUnit); 4] = [
            |u| u.last_attempt = Some(0),
            |u| u.member_step = Some(Default::default()),
            |u| u.authored_by.push("codex".into()),
            |u| u.gathered_by.push("codex".into()),
        ];
        for mark in started {
            let mut units = two_seat_report();
            mark(&mut units[0]);
            assert!(!ok(&units, &candidates));
        }
        // a pinned reviewer's plan is today's plan, end to end
        let mut units = two_seat_report();
        units[2].reviewer_seat = Some("opencode".into());
        let pinned = seats_of(
            &distribute_seated_bound(&units, &roster, "r", None, &[], &assurance, true).unwrap(),
        );
        let today =
            seats_of(&distribute_seated(&units, &roster, "r", None, &[], &assurance).unwrap());
        assert_eq!(pinned, today);
        assert_eq!(pinned, ["codex", "claude", "opencode"]);
    }

    #[test]
    fn the_judge_reservation_does_not_change_two_seat_four_seat_party_or_reduced_plans() {
        let units = two_seat_report();
        let same = |roster: &[AgenticCli], assurance: &crate::assurance::RunAssurance| {
            let today = distribute_seated(&units, roster, "r", None, &[], assurance);
            let bound = distribute_seated_bound(&units, roster, "r", None, &[], assurance, true);
            match (today, bound) {
                (Ok(a), Ok(b)) => assert_eq!(seats_of(&a), seats_of(&b)),
                (Err(a), Err(b)) => assert_eq!(a.to_string(), b.to_string()),
                (a, b) => panic!("a bound launch changed the outcome: {a:?} vs {b:?}"),
            }
        };
        // the 2-seat reservation keeps its plan, and a single seat its stand-in hold
        same(&[seat("claude"), seat("codex")], &aware(false, &[]));
        same(&[seat("claude"), seat("codex")], &aware(true, &[]));
        same(&[seat("claude")], &aware(false, &[]));
        same(&[seat("claude")], &aware(true, &[]));
        // four seats already leave an evaluator and a judge
        same(
            &[seat("claude"), seat("codex"), seat("opencode"), seat("pi")],
            &aware(false, &[]),
        );
        // a party among the other seats, and a reduced run
        same(&roster3(), &aware(false, &["codex"]));
        same(&roster3(), &crate::assurance::RunAssurance::new(None, true));
        // the 2-seat plan is still the lead on both reads, the other seat the reviewer
        let plan = distribute_seated_bound(
            &units,
            &[seat("claude"), seat("codex")],
            "r",
            None,
            &[],
            &aware(false, &[]),
            true,
        )
        .unwrap();
        assert_eq!(seats_of(&plan), ["claude", "claude", "codex"]);
    }

    #[test]
    fn a_report_keeps_its_author_evaluator_and_judge_distinct_on_two_to_four_seats() {
        let pool = [seat("claude"), seat("codex"), seat("opencode"), seat("pi")];
        for units in [two_seat_report(), incident_report()] {
            for n in 2..=4 {
                for bound in [false, true] {
                    let roster = &pool[..n];
                    let Ok(plan) = distribute_seated_bound(
                        &units,
                        roster,
                        "r",
                        None,
                        &[],
                        &aware(false, &[]),
                        bound,
                    ) else {
                        continue; // a held plan (no independent reviewer) has no seats to compare
                    };
                    let evaluator = &plan[2].assigned_cli;
                    let authors = [&plan[0].assigned_cli, &plan[1].assigned_cli];
                    assert!(
                        !authors.contains(&evaluator),
                        "{n} seats, bound {bound}: the evaluator wrote the report"
                    );
                    for judge in judge_seats(&plan, roster) {
                        assert!(!authors.contains(&&judge) && &judge != evaluator);
                    }
                    // the new guarantee: a bound three-seat report always has a judge left
                    if bound && n == 3 {
                        assert_eq!(judge_seats(&plan, roster).len(), 1, "{plan:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn two_seat_report_cannot_use_a_party_a_prior_gatherer_or_a_benched_reviewer() {
        let mut units = two_seat_report();
        let roster = [
            seat_running("claude", "claude"),
            seat_running("codex", "codex"),
        ];
        let must_hold = |units: &[WorkUnit], roster: &[AgenticCli], parties: &[&str]| {
            let err = distribute_seated(units, roster, "r", None, &[], &aware(false, parties))
                .expect_err("no independent reviewer");
            assert!(err.is::<StandInNeeded>(), "{err}");
        };
        must_hold(&units, &roster, &["codex"]);
        must_hold(&units, &[seat("claude"), unusable(seat("codex"))], &[]);
        units[0].gathered_by.push("codex".into());
        must_hold(&units, &roster, &[]);
    }

    #[test]
    fn two_seat_report_does_not_treat_a_second_instance_as_a_different_cli() {
        let plan = distribute_seated(
            &two_seat_report(),
            &[seat("claude"), seat("claude#2")],
            "r",
            None,
            &[],
            &aware(false, &[]),
        )
        .unwrap();
        assert_eq!(plan[2].assigned_cli, "claude#2");
        assert_eq!(
            plan[2].distinctness_fallback.as_deref(),
            Some("same_cli_instance")
        );
    }

    #[test]
    fn two_seat_report_preserves_skill_limits_and_other_team_assignments() {
        let mut units = two_seat_report();
        let roster = [seat("claude"), seat("codex")];
        let assurance = aware(false, &[]);
        for (index, allowed) in [(0, "codex"), (1, "codex"), (2, "claude")] {
            let mut candidates = [None, None, None];
            candidates[index] = Some((vec![seat(allowed)], "skill constraint".into()));
            assert_eq!(
                report_reviewer_to_reserve(&units, &roster, &candidates, &assurance),
                None
            );
        }
        units[2].rubric = None;
        let plan = distribute_seated(&units, &roster, "r", None, &[], &assurance).unwrap();
        assert_eq!(plan[0].assigned_cli, "codex", "ordinary team read");
        let mut units = two_seat_report();
        units[0].worktree_guarded = false;
        let err = distribute_seated(&units, &roster, "r", None, &[], &assurance).unwrap_err();
        assert!(err.is::<StandInNeeded>());
    }

    fn seat_named(key: &str, name: &str) -> AgenticCli {
        let mut c = seat(key);
        c.display_name = name.into();
        c
    }

    /// T-R4 (distribution half): a one-seat aware run with consent seats its review on the
    /// stand-in `claude~1`, routed `stand_in`, on claude's own template, with the binding for the
    /// actor to persist; no creator-seat disclosure.
    #[test]
    fn t_r4_a_one_seat_review_with_consent_is_seated_on_a_stand_in() {
        let dists = distribute_seated(
            &build_and_review(),
            &[seat_named("claude", "Claude Code")],
            "r1",
            None,
            &[],
            &aware(true, &[]),
        )
        .expect("filled by a stand-in");
        assert_eq!(dists[0].assigned_cli, "claude");
        assert!(dists[0].stand_in.is_none());
        assert_eq!(dists[1].assigned_cli, "claude~1");
        assert_eq!(
            dists[1].routing,
            RoutingInfo::StandIn {
                winner: "claude~1".into(),
                base: "claude".into(),
                role: "evaluator".into(),
            }
        );
        assert_eq!(
            dists[1].assigned_invocation.as_deref(),
            Some("run-claude {PROMPT}")
        );
        assert_eq!(dists[1].distinctness_fallback, None);
        assert_eq!(dists[1].pool, None);
        let b = dists[1].stand_in.as_ref().expect("the binding rides");
        assert_eq!((b.base.as_str(), b.slot, b.ord), ("claude", 1, Some(2)));
        assert_eq!(b.display(), "Claude Code");
        assert_eq!(
            b.reason,
            crate::standin::Reason::OnlyOneHelper {
                cli: "Claude Code".into()
            }
        );
    }

    /// (c-xmodel-review) A one-seat run whose seat declares `review_models` and pins the builder's model: the review
    /// stand-in runs ANOTHER model (recorded on its binding, template rewritten); with the builder's model unknown (no
    /// pin) the unit is refused with `NoEligibleSeat`, never seated on the builder's model.
    #[test]
    fn a_stand_in_on_a_declared_models_seat_runs_another_model_or_is_refused() {
        let mut claude = seat_named("claude", "Claude Code");
        claude.review_models = vec!["m1".into(), "m2".into()];
        claude.headless_invocation = "run-claude --model m1 {PROMPT}".into();
        let dists = distribute_seated(
            &build_and_review(),
            &[claude.clone()],
            "r1",
            None,
            &[],
            &aware(true, &[]),
        )
        .expect("filled by a stand-in on another model");
        assert_eq!(dists[1].assigned_cli, "claude~1");
        assert_eq!(
            dists[1].assigned_invocation.as_deref(),
            Some("run-claude --model m2 {PROMPT}")
        );
        let b = dists[1].stand_in.as_ref().expect("the binding rides");
        assert_eq!(
            (b.model.as_deref(), b.builder_model.as_deref()),
            (Some("m2"), Some("m1"))
        );
        // The builder's own unit keeps its template.
        assert_eq!(dists[0].assigned_cli, "claude");

        claude.headless_invocation = "run-claude {PROMPT}".into();
        let err = distribute_seated(
            &build_and_review(),
            &[claude],
            "r1",
            None,
            &[],
            &aware(true, &[]),
        )
        .expect_err("the builder's model is unknown");
        let no = err
            .downcast_ref::<crate::NoEligibleSeat>()
            .unwrap_or_else(|| panic!("NoEligibleSeat: {err:?}"));
        assert!(
            no.benched
                .contains("another model is not possible for unit 2"),
            "{}",
            no.benched
        );
    }

    #[test]
    fn unbound_plan_can_route_a_fresh_evaluator_without_waiving_consent() {
        let def = crate::preset::builtin_preset_def("plan");
        let units = crate::plan::plan_from_def(&def, "", "r");
        let seats = [seat_running("claude", "claude")];
        let route = |run: &crate::assurance::RunAssurance| {
            distribute_seated(&units, &seats, "r", None, &[], run)
        };
        let mut run = aware(false, &[]);
        run.review_models.insert(
            "claude".into(),
            crate::standin::ReviewModels {
                default_model: "claude-sonnet-4-5".into(),
                models: vec!["claude-sonnet-4-5".into(), "claude-opus-4-5".into()],
            },
        );
        let err = route(&run).unwrap_err();
        assert_eq!(err.downcast_ref::<StandInNeeded>().unwrap().ords, [3]);
        run.review_routing = Some(crate::standin::ReviewRouting::Automatic);
        let picks = route(&run).unwrap();
        assert!(picks[..2].iter().all(|d| d.assigned_cli == "claude"));
        let offer = picks[2].stand_in.as_ref().unwrap();
        assert_eq!(offer.role, crate::standin::Role::Evaluator);
        assert_eq!(offer.model.as_deref(), Some("claude-opus-4-5"));
        run.review_minimum = crate::assurance::ReviewMinimum::OtherAgent;
        assert!(route(&run)
            .unwrap_err()
            .to_string()
            .contains("REVIEW_REQUIRED"));
    }

    /// T-R4 (no consent): the same run is refused with the typed `StandInNeeded` naming the
    /// review, never a creator-seat review and never `NoEligibleSeat`.
    #[test]
    fn t_r4_without_consent_the_review_needs_a_stand_in() {
        let err = distribute_seated(
            &build_and_review(),
            &[seat("claude")],
            "r1",
            None,
            &[],
            &aware(false, &[]),
        )
        .expect_err("short with no consent");
        let need = err
            .downcast_ref::<StandInNeeded>()
            .unwrap_or_else(|| panic!("typed StandInNeeded: {err:?}"));
        assert_eq!(need.ords, [2]);
        assert_eq!(need.role, crate::standin::Role::Evaluator);
        assert!(err.downcast_ref::<crate::NoEligibleSeat>().is_none());
    }

    /// T-B1: a roster with a distinct seat, consent `always`: no binding, and every distribution
    /// is exactly the unaware run's.
    #[test]
    fn t_b1_a_full_roster_never_mints_a_stand_in() {
        let roster = [seat("claude"), seat("codex")];
        let mut consented = aware(true, &[]);
        consented.stand_in.as_mut().unwrap().scope = crate::standin::SCOPE_ALWAYS.into();
        let with = distribute_seated(&build_and_review(), &roster, "r1", None, &[], &consented)
            .expect("routes");
        let without = distribute_seated(
            &build_and_review(),
            &roster,
            "r1",
            None,
            &[],
            &crate::assurance::RunAssurance::new(None, false),
        )
        .expect("routes");
        for (a, b) in with.iter().zip(without.iter()) {
            assert_eq!(a.assigned_cli, b.assigned_cli);
            assert_eq!(a.assigned_invocation, b.assigned_invocation);
            assert_eq!(a.routing, b.routing);
            assert_eq!(a.distinctness_fallback, b.distinctness_fallback);
            assert_eq!(a.pool, b.pool);
            assert!(a.stand_in.is_none());
        }
    }

    /// T-B3: an unaware launch keeps today's refusal (full) and creator-seat fallback (reduced).
    #[test]
    fn t_b3_an_unaware_one_seat_run_is_unchanged() {
        let full = distribute_seated(
            &build_and_review(),
            &[seat("claude")],
            "r1",
            None,
            &[],
            &crate::assurance::RunAssurance::new(None, false),
        )
        .expect_err("refused as on main");
        assert!(full.downcast_ref::<crate::NoEligibleSeat>().is_some());
        let reduced = distribute_seated(
            &build_and_review(),
            &[seat("claude")],
            "r1",
            None,
            &[],
            &crate::assurance::RunAssurance::new(None, true),
        )
        .expect("reduced keeps the creator seat");
        assert_eq!(reduced[1].assigned_cli, "claude");
        assert_eq!(
            reduced[1].distinctness_fallback.as_deref(),
            Some(DISTINCTNESS_FALLBACK_CREATOR_SEAT)
        );
        assert!(reduced.iter().all(|d| d.stand_in.is_none()));
    }

    /// §3.8: a party is never the real reviewer. `codex` is the only seat distinct from the
    /// builder and a party, so the review is stood in on its builder's base; with a third,
    /// non-party seat it is reviewed for real there.
    #[test]
    fn a_party_is_never_the_real_reviewer() {
        let dists = distribute_seated(
            &build_and_review(),
            &[seat("claude"), seat("codex")],
            "r1",
            None,
            &[],
            &aware(true, &["codex"]),
        )
        .expect("filled");
        assert_eq!(dists[1].assigned_cli, "claude~1");
        let dists = distribute_seated(
            &build_and_review(),
            &[seat("claude"), seat("codex"), seat("pi")],
            "r1",
            None,
            &[],
            &aware(true, &["codex"]),
        )
        .expect("routes");
        assert_eq!(dists[1].assigned_cli, "pi");
        assert!(dists[1].stand_in.is_none());
        // A party names a seat, its whole CLI, or the binary a record runs (codex r1 B3).
        let records = [seat("claude"), seat("codex")];
        let party = |k: &str, p: &str| is_party(k, &[p.to_string()], &records);
        assert!(party("codex#2", "codex"));
        assert!(party("codex#2~1", "codex#2"));
        assert!(party("codex", "codex#2"));
        assert!(!party("claude", "codex"));
        assert!(!is_party("codex", &[], &records));
        let mut alias = seat("reviewer");
        alias.headless_invocation = seat("claude").headless_invocation;
        let records = [seat("claude"), alias];
        assert!(is_party("reviewer", &["claude".to_string()], &records));
        assert!(is_party("claude", &["reviewer".to_string()], &records));
        // A party the records do not hold still names its binary.
        let mut bare = seat("reviewer");
        bare.headless_invocation = "claude -p {PROMPT}".into();
        assert!(is_party("reviewer", &["claude".to_string()], &[bare]));
    }

    /// T-B2: no candidate set, pool or bench a distribution writes ever holds a `~` key; the only
    /// one is the stand-in unit's own seat.
    #[test]
    fn t_b2_no_candidate_set_holds_a_stand_in_key() {
        let roster = [seat("claude")];
        assert!(eligible_seats(&roster, &[])
            .iter()
            .all(|c| !c.key.contains('~')));
        let dists = distribute_seated(
            &build_and_review(),
            &roster,
            "r1",
            None,
            &[],
            &aware(true, &[]),
        )
        .expect("filled");
        for d in &dists {
            assert!(d.benched.iter().all(|b| !b.cli.contains('~')));
            if let Some(p) = &d.pool {
                assert!(p.monitors.iter().all(|k| !k.contains('~')));
            }
        }
    }
}

#[cfg(test)]
mod walkthrough_routing_tests {
    use super::*;

    /// WT-C1 (Copilot review on #691): the walkthrough author is a writing evaluator, so it asks
    /// for a governing seat first exactly as a build unit does; another evaluator does not, and a
    /// tool unit never does.
    #[test]
    fn the_walkthrough_author_wants_a_governing_seat_first() {
        let mut author = WorkUnit::pending("r:wt", "r", 3, "write the storyline");
        author.stage = crate::domain::StageKind::Test;
        author.role = crate::workflow::PhaseRole::Evaluator;
        author.catalog = Some(crate::catalog::WALKTHROUGH_PLAN.into());
        assert!(needs_governed_seat(&author));
        let mut test = author.clone();
        test.catalog = Some("test".into());
        assert!(!needs_governed_seat(&test));
        let mut tool = author.clone();
        tool.tool_cmd = Some(vec!["true".into()]);
        assert!(!needs_governed_seat(&tool));
    }
}

/// F-EDIT-5 / F-LEARN-3 (core#769): on a worktree-bound run every codex seat is benched with a
/// plain reason (it cannot run a command there on this host); unbound runs and an operator
/// opt-out keep it.
#[cfg(test)]
mod worktree_bench_tests {
    use super::*;

    fn seat(key: &str) -> AgenticCli {
        let mut c = crate::registry_roster()
            .into_iter()
            .next()
            .expect("a builtin seat");
        c.key = key.to_string();
        c
    }

    /// (crew#2013) `WICKED_CODEX_WORKTREE_OK` is retired: a host that still sets it gets the bench
    /// rule like every other host, and the bench reason no longer offers it as a way out.
    #[test]
    fn the_retired_codex_worktree_hatch_no_longer_keeps_codex_on_a_bound_run() {
        let _env = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let prev = std::env::var_os("WICKED_CODEX_WORKTREE_OK");
        std::env::set_var("WICKED_CODEX_WORKTREE_OK", "1");
        // Not contained: the seat floor is not consulted, so only the retired hatch could keep codex.
        let benched = launch_benched(&[seat("claude"), seat("codex")], true, false);
        match prev {
            Some(v) => std::env::set_var("WICKED_CODEX_WORKTREE_OK", v),
            None => std::env::remove_var("WICKED_CODEX_WORKTREE_OK"),
        }
        let keys: Vec<&str> = benched.iter().map(|b| b.cli.as_str()).collect();
        assert_eq!(keys, vec!["codex"]);
        assert!(
            !CODEX_WORKTREE_BENCH.contains("WICKED_CODEX_WORKTREE_OK"),
            "{CODEX_WORKTREE_BENCH}"
        );
    }

    #[test]
    fn a_bound_run_benches_every_codex_seat_with_a_plain_reason() {
        let clis = [seat("claude"), seat("codex"), seat("codex#2"), seat("pi")];
        let b = worktree_benched_with(&clis, true, false);
        let keys: Vec<&str> = b.iter().map(|s| s.cli.as_str()).collect();
        assert_eq!(keys, vec!["codex", "codex#2"]);
        assert!(
            b[0].reason.contains("approval request failed"),
            "{}",
            b[0].reason
        );
        // The bench is what routing, failover and the judge read: codex is never seated.
        let eligible: Vec<&str> = eligible_seats(&clis, &b)
            .iter()
            .map(|c| c.key.as_str())
            .collect();
        assert_eq!(eligible, vec!["claude", "pi"]);
        assert!(
            worktree_benched_with(&clis, false, false).is_empty(),
            "unbound run"
        );
        assert!(
            worktree_benched_with(&clis, true, true).is_empty(),
            "operator opt-out"
        );
    }

    /// The container floor keeps codex on a bound run (its seat runs commands there under the
    /// account's `on-request` fallback); the host floor, an unset floor and a typo keep the bench
    /// (the host opt-out is retired, crew#2013).
    #[test]
    fn the_container_floor_keeps_codex_on_a_bound_run_and_the_host_floor_benches_it() {
        assert!(codex_worktree_ok(Some("container")));
        assert!(codex_worktree_ok(Some(" Container ")));
        assert!(!codex_worktree_ok(Some("host")));
        assert!(!codex_worktree_ok(Some("contianer")));
        assert!(!codex_worktree_ok(None));
        // A run whose units cannot be armed (a store the gate hook cannot open) stays on the host.
        let _env = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let prev = (
            std::env::var_os("WICKED_CODEX_WORKTREE_OK"),
            std::env::var_os(crate::container_floor::SEAT_FLOOR_ENV),
        );
        std::env::remove_var("WICKED_CODEX_WORKTREE_OK");
        std::env::set_var(crate::container_floor::SEAT_FLOOR_ENV, "container");
        let two = [seat("claude"), seat("codex")];
        assert!(launch_benched(&two, true, true).is_empty(), "contained");
        assert_eq!(launch_benched(&two, true, false).len(), 1, "not contained");
        for (k, v) in [
            ("WICKED_CODEX_WORKTREE_OK", prev.0),
            (crate::container_floor::SEAT_FLOOR_ENV, prev.1),
        ] {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        drop(_env);
        let clis = [seat("claude"), seat("codex")];
        assert!(
            worktree_benched_with(&clis, true, codex_worktree_ok(Some("container"))).is_empty()
        );
        assert_eq!(
            worktree_benched_with(&clis, true, codex_worktree_ok(Some("host"))).len(),
            1
        );
        assert!(
            CODEX_WORKTREE_BENCH.contains("host floor"),
            "{CODEX_WORKTREE_BENCH}"
        );
    }
    /// A builtin registry record by key (its own template and posture) — the builtins only, never
    /// the operator's clis.toml.
    fn record(key: &str) -> AgenticCli {
        wicked_council::registry::builtin()
            .into_iter()
            .find(|c| c.key == key)
            .unwrap_or_else(|| panic!("a builtin `{key}` seat"))
    }

    /// (C5) On the interim host floor every seat that keeps no per-call check is benched with a
    /// reason that names the fix, and the bench is what routing reads: such a seat is never routed
    /// a unit. Off the host floor nothing is benched by this rule.
    #[test]
    fn the_host_floor_benches_seats_that_keep_no_check_and_routing_never_seats_them() {
        let clis = [
            record("claude"),
            record("codex"),
            record("opencode"),
            record("copilot"),
            record("pi"),
        ];
        let keeps = |c: &AgenticCli| {
            (!matches!(c.key.as_str(), "claude" | "codex")).then(|| HOST_FLOOR_BENCH.to_string())
        };
        let b = host_floor_benched_with(&clis, true, keeps);
        let keys: Vec<&str> = b.iter().map(|s| s.cli.as_str()).collect();
        assert_eq!(keys, vec!["opencode", "copilot", "pi"]);
        assert!(b
            .iter()
            .all(|s| s.reason == HOST_FLOOR_BENCH && s.source == "launcher"));
        assert!(HOST_FLOOR_BENCH.contains("WICKED_SEAT_FLOOR=container"));
        let eligible: Vec<&str> = eligible_seats(&clis, &b)
            .iter()
            .map(|c| c.key.as_str())
            .collect();
        assert_eq!(eligible, vec!["claude", "codex"]);
        assert!(host_floor_benched_with(&clis, false, keeps).is_empty());

        // Routing: the first seat in roster order that is NOT benched takes the unit — the
        // smoke's opencode-first roster no longer routes its first unit to opencode.
        let roster = [record("opencode"), record("pi"), record("claude")];
        let bench = host_floor_benched_with(&roster, true, keeps);
        let unit = WorkUnit::pending("u1", "s1", 1, "Build the thing");
        let dists = distribute_units_against_benched(&[unit], &roster, "s1", None, &bench)
            .expect("claude is eligible");
        assert_eq!(dists[0].assigned_cli, "claude");
        assert!(dists[0]
            .degraded_reason
            .as_deref()
            .is_some_and(|r| r.contains("2 of 3 seats benched") && r.contains("container floor")));

        // No seat keeps a check ⇒ the plan is refused by name (NoEligibleSeat), never routed.
        let only = [record("opencode"), record("copilot")];
        let bench = host_floor_benched_with(&only, true, keeps);
        let err = distribute_units_against_benched(
            &[WorkUnit::pending("u1", "s1", 1, "Build")],
            &only,
            "s1",
            None,
            &bench,
        )
        .expect_err("no eligible seat");
        let refusal = err
            .downcast_ref::<crate::NoEligibleSeat>()
            .expect("a typed NoEligibleSeat");
        assert_eq!(refusal.benched_seats.len(), 2);
        assert!(err.to_string().contains("container floor"), "{err}");
    }

    /// (C5) [`launch_benched`] end to end: the floor read at call time, the seat's own record
    /// judged by the executor's predicate (a custom seat included), containment honoured, and the
    /// worktree bench layered on a bound run.
    #[test]
    fn launch_benched_reads_the_floor_and_judges_each_seat_record() {
        let _env = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let home = std::env::temp_dir().join(format!("wc-hostfloor-bench-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let keys = [
            "HOME",
            "USERPROFILE",
            "WICKED_CODEX_WORKTREE_OK",
            crate::container_floor::SEAT_FLOOR_ENV,
        ];
        let prev: Vec<_> = keys.iter().map(std::env::var_os).collect();
        // No operator clis.toml: the builtin records decide.
        std::env::set_var("HOME", &home);
        std::env::set_var("USERPROFILE", &home);
        std::env::remove_var("WICKED_CODEX_WORKTREE_OK");
        let mut judge = record("pi");
        judge.key = "smoke-judge".into();
        judge.binary = "smoke-judge".into();
        judge.headless_invocation = "smoke-judge {PROMPT}".into();
        let clis = [
            record("claude"),
            record("codex"),
            record("opencode"),
            record("copilot"),
            record("pi"),
            judge,
        ];
        let keys_of =
            |b: &[BenchedSeat]| -> Vec<String> { b.iter().map(|s| s.cli.clone()).collect() };

        std::env::set_var(crate::container_floor::SEAT_FLOOR_ENV, "host");
        let unbound = launch_benched(&clis, false, true);
        assert_eq!(
            keys_of(&unbound),
            vec!["opencode", "copilot", "pi", "smoke-judge"]
        );
        assert!(unbound
            .iter()
            .all(|s| s.reason == HOST_FLOOR_BENCH && s.governed_only));
        let bound = launch_benched(&clis, true, true);
        assert_eq!(
            keys_of(&bound),
            vec!["opencode", "copilot", "pi", "smoke-judge", "codex"]
        );
        assert_eq!(bound[4].reason, CODEX_WORKTREE_BENCH);
        // The worktree bench binds every call (judges and ballots included), as before.
        assert!(!bound[4].governed_only);
        // On the wire the flag rides only when set.
        let wire = serde_json::to_value(&bound).unwrap();
        assert_eq!(wire[0]["governed_only"], serde_json::json!(true));
        assert!(wire[4].get("governed_only").is_none(), "{wire}");
        // A codex seat both rules name (a template that turns its sandbox off): the worktree bench,
        // which binds every call, wins over the governed-only host-floor bench.
        let mut loose = record("codex");
        loose.headless_invocation = "codex --yolo exec {PROMPT}".into();
        let both = launch_benched(std::slice::from_ref(&loose), true, true);
        assert_eq!(both.len(), 1);
        assert_eq!(both[0].reason, CODEX_WORKTREE_BENCH);
        assert!(!both[0].governed_only);
        assert_eq!(
            launch_benched(std::slice::from_ref(&loose), false, true)[0].reason,
            HOST_FLOOR_BENCH
        );
        // Units that are not armed are not refused by the executor: no host-floor bench.
        assert!(launch_benched(&clis, false, false).is_empty());
        assert_eq!(keys_of(&launch_benched(&clis, true, false)), vec!["codex"]);

        // The container floor keeps every seat.
        std::env::set_var(crate::container_floor::SEAT_FLOOR_ENV, "container");
        assert!(launch_benched(&clis, false, true).is_empty());
        assert!(launch_benched(&clis, true, true).is_empty());

        for (k, v) in keys.iter().zip(prev) {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        let _ = std::fs::remove_dir_all(&home);
    }
}
