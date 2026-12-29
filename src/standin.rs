//! (DES-STANDIN-001 §3) Stand-in review: one mechanism for a run whose roster is short of the
//! independent seats its contract asks for.
//!
//! A stand-in is a BINDING, never a roster seat (§3.3). It is minted only here, after consent and
//! the role's own admission, as `<base>~<slot>`: `base` is the credential instance it runs on
//! (`claude`, `codex#2`), so every identity fence reads it as its base, and the binding key is the
//! unit's `assigned_cli` for events and attribution only. Bindings live on the run's assurance
//! contract (`RunAssurance::stand_ins`) and nowhere else: no roster, candidate set or failover
//! ladder ever holds one.
//!
//! Everything here is inert unless the launch carried `standInAware` (§8, "activation is separate
//! from support"): every caller checks [`active`] first, and an unaware run takes today's path
//! byte for byte.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use wicked_apps_core::spawn::seat_id;

/// (§3.1) The independent roles a stand-in can fill. Wire: snake_case tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Evaluator,
    Judge,
    RuleJudge,
    QeReviewer,
    Council,
    Monitor,
    PartyExcluded,
}

impl Role {
    /// The wire token.
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Evaluator => "evaluator",
            Role::Judge => "judge",
            Role::RuleJudge => "rule_judge",
            Role::QeReviewer => "qe_reviewer",
            Role::Council => "council",
            Role::Monitor => "monitor",
            Role::PartyExcluded => "party_excluded",
        }
    }

    /// The role in a person's words.
    pub fn words(self) -> &'static str {
        match self {
            Role::Evaluator => "the review",
            Role::Judge => "the judge",
            Role::RuleJudge => "the rule check",
            Role::QeReviewer => "the QE review",
            Role::Council => "the council",
            Role::Monitor => "the monitors",
            Role::PartyExcluded => "the review",
        }
    }
}

/// Consent scopes (§3.8).
pub const SCOPE_JOB: &str = "job";
pub const SCOPE_ALWAYS: &str = "always";
/// Where a consent came from (§3.8).
pub const VIA: [&str; 5] = ["proposal", "launch", "setting", "schedule", "grant"];

/// (§3.8) A human's consent to stand-ins. `by` and `at` are set by the launcher's server from an
/// authenticated human actor, never taken from a request body; the engine records them as given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandInConsent {
    /// `job` | `always`.
    pub scope: String,
    pub by: String,
    pub at: i64,
    /// `proposal` | `launch` | `setting` | `schedule` | `grant`.
    pub via: String,
}

impl StandInConsent {
    /// Refuses a consent the launcher could not have built: an unknown scope or source, or no
    /// actor.
    pub fn validate(&self) -> Result<(), String> {
        if self.scope != SCOPE_JOB && self.scope != SCOPE_ALWAYS {
            return Err(format!(
                "standIn.scope must be `{SCOPE_JOB}` or `{SCOPE_ALWAYS}`, not `{}`",
                self.scope
            ));
        }
        if !VIA.contains(&self.via.as_str()) {
            return Err(format!(
                "standIn.via must be one of {}, not `{}`",
                VIA.join(", "),
                self.via
            ));
        }
        if self.by.trim().is_empty() {
            return Err("standIn.by names no one: consent is a person's".to_string());
        }
        Ok(())
    }
}

/// A default assignment policy, distinct from somebody's explicit consent.
/// An old run with no routing policy keeps its original behavior.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReviewRouting {
    Automatic,
    JudgeOnly,
}

/// A role can use an existing human choice or a permitted automatic assignment.
/// It still has to pass that role's own admission checks and the review floor.
/// Do not use routing to fill a council, monitor, or explicitly excluded party.
pub(crate) fn can_route(run: &crate::assurance::RunAssurance, role: Role) -> bool {
    if !active(run) || run.reduced() || crate::assurance::bom::needs_real_seat(run, role) {
        return false;
    }
    if run.stand_in.is_some() {
        return true;
    }
    if let Some(app) = &run.apps {
        return !app.publish()
            && !app.solo()
            && run.review_routing == Some(ReviewRouting::JudgeOnly)
            && role == Role::Judge;
    }
    match run.review_routing {
        Some(ReviewRouting::Automatic) => matches!(
            role,
            Role::Evaluator | Role::Judge | Role::QeReviewer | Role::RuleJudge
        ),
        Some(ReviewRouting::JudgeOnly) => role == Role::Judge,
        None => false,
    }
}

/// (§3.8) The launch's stand-in facts, as the launcher sent them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchStandIn {
    /// Models returned by the configured seat's provider, resolved before launch.
    pub review_models: BTreeMap<String, ReviewModels>,
    /// `standInAware`: the activation switch. Only a launcher that implements the choice sends
    /// it; `false` keeps today's behaviour, reduced assurance included.
    pub aware: bool,
    /// Seats that authored the work under review (review-change) or ran the work in the window
    /// (insights).
    pub parties: Vec<String>,
    /// A human's consent, built by the launcher's server.
    pub consent: Option<StandInConsent>,
    pub review_routing: Option<ReviewRouting>,
    /// Ask for help on exhausted evaluator quota. Independent of routing and consent.
    pub pause_on_reviewer_quota: bool,
}

impl LaunchStandIn {
    /// (§3.8, rev 3 N4) Refuse a launch whose stand-in facts cannot hold together: stand-ins and
    /// reduced assurance are mutually exclusive (with or without consent), and consent or parties
    /// on a launch that is not `standInAware` would be silently dropped, so they are refused.
    pub fn validate(&self, reduced_assurance: bool) -> Result<(), String> {
        if self.review_routing.is_some() && (!self.aware || self.consent.is_some()) {
            return Err(
                "reviewRouting requires standInAware and cannot supply a person's standIn consent"
                    .into(),
            );
        }
        if self.aware && reduced_assurance {
            return Err(
                "a standInAware launch cannot also be reduced-assurance: stand-ins replace the \
                 creator-seat waiver (DES-STANDIN-001 §3.8)"
                    .to_string(),
            );
        }
        if !self.aware && (self.consent.is_some() || !self.parties.is_empty()) {
            return Err(
                "standIn and parties are honoured only on a standInAware launch".to_string(),
            );
        }
        if !self.aware && !self.review_models.is_empty() {
            return Err("model catalogs belong to a standInAware launch".to_string());
        }
        for (seat, models) in &self.review_models {
            if seat_id::is_stand_in(seat)
                || !valid_catalog_model_id(&models.default_model)
                || models.models.len() > 100
                || models
                    .models
                    .iter()
                    .any(|model| !valid_catalog_model_id(model))
            {
                return Err(format!("invalid stand-in model catalog for {seat}"));
            }
        }
        if let Some(c) = &self.consent {
            c.validate()?;
        }
        if let Some(p) = self.parties.iter().find(|p| seat_id::is_stand_in(p)) {
            return Err(format!(
                "party `{p}` is a stand-in key: parties are roster seats"
            ));
        }
        Ok(())
    }

    /// Persist the facts on the run's contract (§3.3, rev 3 N3): every later fill, grant, replay
    /// and fence reads them from there.
    pub(crate) fn apply(
        &self,
        mut run: crate::assurance::RunAssurance,
    ) -> crate::assurance::RunAssurance {
        run.pause_on_reviewer_quota = self.pause_on_reviewer_quota;
        run.stand_in_aware = self.aware;
        if self.aware {
            let mut parties: Vec<String> = Vec::new();
            for p in &self.parties {
                let p = p.trim().to_string();
                if !p.is_empty() && !parties.contains(&p) {
                    parties.push(p);
                }
            }
            run.parties = parties;
            run.stand_in = self.consent.clone();
            run.review_routing = self.review_routing;
            run.review_models.clone_from(&self.review_models);
            run.roles = Some(Vec::new());
        }
        run
    }
}

/// (§3.3, T-R14) A launch roster (`clisJson`, before it is typed) that carries a stand-in: a
/// record with a `standIn` field, or a key in the reserved grammar. Bindings are minted only by
/// the engine, after consent; a roster can never hand one in.
pub fn refuse_forged_stand_ins(raw: &[serde_json::Value]) -> Result<(), String> {
    for rec in raw {
        let key = rec.get("key").and_then(|k| k.as_str()).unwrap_or("");
        if rec.get("standIn").is_some() || rec.get("stand_in").is_some() {
            return Err(format!(
                "roster seat `{key}` carries a standIn field: stand-ins are minted by the engine, \
                 never handed in"
            ));
        }
        if seat_id::is_stand_in(key) {
            return Err(format!(
                "roster seat `{key}` uses the reserved stand-in separator `{}`: rename the seat",
                wicked_apps_core::spawn::STAND_IN_SEP
            ));
        }
    }
    Ok(())
}

/// (§3.7) Role and preflight reasons are built from facts, never parsed from words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reason {
    /// Preflight only. A stand-in cannot satisfy this requirement.
    ReviewRequired,
    OnlyOneHelper {
        cli: String,
    },
    AllParties {
        seats: Vec<String>,
    },
    HelpersShort {
        signed_in: usize,
        need: usize,
        have: usize,
    },
    LostMidRun {
        seat: String,
        cause: String,
    },
    SharesProvider {
        seat: String,
        provider: String,
    },
}

impl Reason {
    /// The reason in a person's words (display names are the caller's, from the roster).
    ///
    /// (core#1985) The engine counts the helpers ON the run (the launch's own seats), never which
    /// other helpers are signed in, so the words say "picked for this job": a run that picked one
    /// helper while others were signed in was recorded as "only Claude Code was signed in". (The
    /// `signed_in` field keeps its wire name; it counts the job's helpers.)
    pub fn words(&self) -> String {
        match self {
            Reason::ReviewRequired => {
                "This job needs a review by another agent. Add an eligible reviewer to the job."
                    .into()
            }
            Reason::OnlyOneHelper { cli } => {
                format!("only {cli} was available for this part of the job")
            }
            Reason::AllParties { seats } => format!(
                "every helper picked for this job ({}) built or reviewed this work",
                seats.join(", ")
            ),
            Reason::HelpersShort {
                signed_in,
                need,
                have,
            } => format!(
                "{signed_in} helper{} picked for this job: {have} can check this job \
                 independently and it needs {need}",
                if *signed_in == 1 { " is" } else { "s are" }
            ),
            Reason::LostMidRun { seat, cause } => format!("{seat} stopped mid-run ({cause})"),
            Reason::SharesProvider { seat, provider } => {
                format!("{seat} calls the same provider ({provider}) as the work it would check")
            }
        }
    }
}

/// Binding states (§5.1, rev 3 N6). Only `answered` satisfies a check; every state counts as
/// taking part. (`failed` comes with the councils' stand-ins, whose seats can fail and still count;
/// a role record nobody filled carries it too, core#1864.)
pub const STATE_SEATED: &str = "seated";
pub const STATE_ANSWERED: &str = "answered";
pub const STATE_FAILED: &str = "failed";

/// (§3.3) One stand-in: a role filled on a base credential, for one scope. Durable on the run's
/// contract (`RunAssurance::stand_ins`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandInBinding {
    /// `claude~1`: the base and its slot. The unit's `assigned_cli` for events and attribution.
    pub key: String,
    /// The credential instance it runs on: `claude`, `codex#2`.
    pub base: String,
    pub role: Role,
    pub slot: u32,
    /// The model it runs, when the base's record names how to pick one (§3.5); `None` = the CLI's
    /// default model, relationship to the builder's unknown.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub builder_model: Option<String>,
    /// Councils and monitors only, by position (§3.5).
    #[serde(default)]
    pub lens: Option<String>,
    #[serde(default)]
    pub ord: Option<u32>,
    #[serde(default)]
    pub attempt: Option<u32>,
    #[serde(default)]
    pub subject: Option<String>,
    /// (§3.4, rev 3 N8) The immutable evidence the role reviews, persisted before dispatch.
    #[serde(default)]
    pub evidence: Option<String>,
    /// A fresh id per reservation: a retry or a continuation always reserves a new binding.
    pub invocation: String,
    pub reason: Reason,
    /// `seated` | `answered` | `failed`.
    pub state: String,
    /// The base's display name when it was seated (`Claude Code`), for the stamp's words.
    #[serde(default)]
    pub display: Option<String>,
    /// (core#2015) Reserved, then abandoned before anything ran on it: its asker stopped waiting
    /// or let the reservation go. Always with `state: failed`; its key stays taken. Absent on the
    /// wire unless set, so every other binding serializes as before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub abandoned: bool,
}

impl StandInBinding {
    /// The base's display name, else its key.
    pub fn display(&self) -> &str {
        self.display.as_deref().unwrap_or(&self.base)
    }
}

/// The binding a unit on seat `seat` runs on, when the run admits that role and
/// the seat is one of the run's OWN recorded bindings. A `~` key the run never minted is no
/// stand-in (fail closed: every fence then reads it as its base).
pub(crate) fn binding_for<'a>(
    run: &'a crate::assurance::RunAssurance,
    seat: Option<&str>,
) -> Option<&'a StandInBinding> {
    let seat = seat.filter(|s| seat_id::is_stand_in(s))?;
    run.stand_ins
        .iter()
        .find(|b| b.key == seat && can_route(run, b.role))
}

/// (§3.2) Where a binding applies: the role's unit, attempt, subject and evidence.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct BindingScope {
    pub ord: Option<u32>,
    pub attempt: Option<u32>,
    pub subject: Option<String>,
    pub evidence: Option<String>,
}

/// (§3.5) The lenses, by position inside one council or monitor pool (never by session slot).
pub(crate) const LENSES: [&str; 9] = [
    "correctness",
    "security and safety",
    "user impact",
    "operability",
    "maintainability",
    "cost",
    "data handling",
    "accessibility",
    "compatibility",
];

/// The lens at `position` inside one council or pool.
pub(crate) fn lens_at(position: usize) -> &'static str {
    LENSES[position % LENSES.len()]
}

/// (§3.2, core#1972, core#1973) A stand-in the actor reserved for a team role: its binding as the
/// run's contract now holds it, the base's record re-keyed to the binding (what a ballot or a
/// member turn runs), and its stamp's words.
#[derive(Debug, Clone)]
pub(crate) struct SeatedStandIn {
    pub binding: StandInBinding,
    pub record: crate::AgenticCli,
    pub label: String,
}

/// (§3.2) What one role asks [`fill`] for, after its own admission gave up.
pub(crate) struct FillRequest<'a> {
    pub role: Role,
    pub need: usize,
    /// What the role's own admission already accepted, in its order.
    pub real: Vec<String>,
    /// Credential instances that PASS this role's admission (minus the exclusion that made it
    /// short), in preference order.
    pub bases: Vec<String>,
    pub builder_model: Option<&'a str>,
    pub authorized: bool,
    pub reason: Reason,
    pub scope: BindingScope,
    /// The run's bindings so far, so slots never repeat.
    pub taken: &'a [StandInBinding],
}

/// (§3.2) Why a role could not be filled without consent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Shortfall {
    pub role: Role,
    pub need: usize,
    pub have: usize,
    pub reason: Reason,
}

/// (§3.2) The one answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fill {
    /// Enough: real seats plus any stand-ins (empty when the real seats sufficed).
    Seats {
        real: Vec<String>,
        stand_ins: Vec<StandInBinding>,
    },
    /// Short, and nobody has consented: the caller raises `stand_in_needed`.
    NeedConsent(Shortfall),
    /// Short, and nothing can perform the role: the existing dead-seat path.
    NoUsableBase(Role, String),
}

/// (§3.8) The denial source and gate class of a check held for want of consent.
pub(crate) const DENIAL_SOURCE_STAND_IN_NEEDED: &str = "stand_in_needed";

/// Whether stand-ins can apply to this run at all: the launch was `standInAware`. Every fill site
/// checks this first, so an unaware run never reaches [`fill`].
pub(crate) fn active(run: &crate::assurance::RunAssurance) -> bool {
    run.stand_in_aware
}

/// The next free slot on `base` across the run's bindings (slots never repeat, so two fills never
/// mint one key).
pub(crate) fn next_slot<'a>(
    taken: impl IntoIterator<Item = &'a StandInBinding>,
    base: &str,
) -> u32 {
    taken
        .into_iter()
        .filter(|b| b.base == base)
        .map(|b| b.slot)
        .max()
        .unwrap_or(0)
        + 1
}

/// (codex r1 on #1990) `taken` plus, for each base in `in_flight`, the next slot held back: the
/// one a judge dispatched with a stand-in offer on that base may hold unrecorded until it answers
/// ([`judge_offer`] mints at dispatch, [`judge_answered`] records). A team reservation counts
/// these as taken, so a team role never takes an in-flight judge's key.
pub(crate) fn with_judge_slots_held(
    taken: &[StandInBinding],
    in_flight: &[String],
) -> Vec<StandInBinding> {
    let mut out = taken.to_vec();
    for base in in_flight {
        if out
            .iter()
            .any(|b| b.base == *base && b.invocation.is_empty())
        {
            continue;
        }
        let slot = next_slot(out.iter(), base);
        out.push(StandInBinding {
            key: binding_key(base, slot),
            base: base.clone(),
            role: Role::Judge,
            slot,
            model: None,
            builder_model: None,
            lens: None,
            ord: None,
            attempt: None,
            subject: None,
            evidence: None,
            // Empty: held back, never a binding.
            invocation: String::new(),
            reason: Reason::OnlyOneHelper { cli: base.clone() },
            state: STATE_SEATED.to_string(),
            display: None,
            abandoned: false,
        });
    }
    out
}

/// `<base>~<slot>`, the reserved grammar ([`seat_id`]).
pub(crate) fn binding_key(base: &str, slot: u32) -> String {
    format!("{base}{}{slot}", wicked_apps_core::spawn::STAND_IN_SEP)
}

/// (§3.2) Fill a short role. Pure: never writes a binding; the caller persists what it returns
/// through the run's single writer before anything is dispatched.
pub(crate) fn fill(req: FillRequest<'_>) -> Fill {
    if req.real.len() >= req.need {
        return Fill::Seats {
            real: req.real,
            stand_ins: Vec::new(),
        };
    }
    let bases: Vec<&String> = req
        .bases
        .iter()
        .filter(|b| !seat_id::is_stand_in(b))
        .collect();
    if bases.is_empty() {
        return Fill::NoUsableBase(
            req.role,
            format!(
                "no signed-in helper can perform {}, even as a stand-in",
                req.role.words()
            ),
        );
    }
    if !req.authorized {
        return Fill::NeedConsent(Shortfall {
            role: req.role,
            need: req.need,
            have: req.real.len(),
            reason: req.reason,
        });
    };
    let mut minted: Vec<StandInBinding> = Vec::new();
    for i in 0..(req.need - req.real.len()) {
        let base = bases[i % bases.len()].clone();
        let slot = next_slot(req.taken.iter().chain(minted.iter()), &base);
        minted.push(StandInBinding {
            key: binding_key(&base, slot),
            base,
            role: req.role,
            slot,
            model: None,
            builder_model: req.builder_model.map(str::to_string),
            lens: None,
            ord: req.scope.ord,
            attempt: req.scope.attempt,
            subject: req.scope.subject.clone(),
            evidence: req.scope.evidence.clone(),
            invocation: uuid::Uuid::new_v4().to_string(),
            reason: req.reason.clone(),
            state: STATE_SEATED.to_string(),
            display: None,
            abandoned: false,
        });
    }
    Fill::Seats {
        real: req.real,
        stand_ins: minted,
    }
}

/// (§3.6) What a unit's judge knows of the run's stand-ins, handed to it by the actor: the run is
/// stand-in-aware (then a work creator is never re-admitted as its judge: the stand-in path or the
/// hold decides instead), and the stand-in it may take ([`judge_offer`]).
#[derive(Debug, Clone, Default)]
pub(crate) struct JudgeStandIn {
    pub aware: bool,
    pub offer: Option<StandInBinding>,
}

/// (§3.6) The stand-in a unit's judge (pinned, or the default judge a changed tree convenes) may
/// run on when no distinct judge is left: minted on
/// the actor at dispatch (so slots never repeat), on the work's own seat (its base when that seat
/// is itself a stand-in), and recorded only if the judge path takes it ([`judge_answered`]).
/// `None` unless the run is stand-in-aware, consented and not reduced, and the unit is an agent
/// unit (a tool step has no judge). The judge path decides whether a judge runs at all; the offer
/// is only what it may take.
pub(crate) fn judge_offer(
    run: &crate::assurance::RunAssurance,
    unit: &crate::domain::WorkUnit,
    attempt: u32,
    roster: &[crate::AgenticCli],
    run_seats: &[String],
    benched: &[crate::domain::BenchedSeat],
) -> Option<StandInBinding> {
    if !can_route(run, Role::Judge) {
        return None;
    }
    if unit.tool_cmd.is_some() {
        return None;
    }
    let base = seat_id::credential(unit.assigned_cli.as_deref()?).to_string();
    // (T-R13) A benched base stands nothing in: its credential is what failed.
    if benched.iter().any(|b| seat_id::credential(&b.cli) == base) {
        return None;
    }
    let reason = reason_from_run(roster, run_seats, benched, &base);
    match fill(FillRequest {
        role: Role::Judge,
        need: 1,
        real: Vec::new(),
        bases: vec![base],
        builder_model: None,
        authorized: can_route(run, Role::Judge),
        reason,
        scope: BindingScope {
            ord: Some(unit.ord),
            attempt: Some(attempt),
            ..Default::default()
        },
        taken: &run.stand_ins,
    }) {
        Fill::Seats { stand_ins, .. } => {
            let mut b = stand_ins.into_iter().next()?;
            b.display = Some(display_name(roster, &b.base));
            if let Some(rec) = base_record(roster, &[], &b.key) {
                match choose_model(rec) {
                    Ok(Some(choice)) => note_model(&mut b, &choice),
                    Ok(None) => choose_review_model(
                        run,
                        &mut b,
                        &rec.headless_invocation,
                        unit.assigned_invocation.as_deref(),
                    ),
                    Err(_) => return None,
                }
            }
            Some(b)
        }
        Fill::NeedConsent(_) | Fill::NoUsableBase(..) => None,
    }
}

/// (core#1965) The deliver step as its rule check's stand-in reads it: one view per seat that
/// authored the delivered work, in author order, each `unit` itself as an agent unit on that seat.
/// The deliver step is the engine's own command, so it has no seat of its own for [`judge_offer`]
/// to stand in for: the helper left to judge the rules deferred to it is one that wrote the work.
/// Empty for any other unit, and when no agent authored the work. [`judge_offer`] still decides on
/// each view (consented, aware, not reduced, base not benched), and the rule check on the seat (never
/// one the launch excluded).
pub(crate) fn delivery_judge_units(
    units: &[crate::domain::WorkUnit],
    unit: &crate::domain::WorkUnit,
) -> Vec<crate::domain::WorkUnit> {
    if !crate::deliver_lift::is_deliver_unit(unit) {
        return Vec::new();
    }
    let mut views: Vec<crate::domain::WorkUnit> = Vec::new();
    for author in crate::pipeline::fallback_work_authors(units, unit.ord) {
        let base = seat_id::credential(&author);
        if views
            .iter()
            .any(|v| v.assigned_cli.as_deref() == Some(base))
        {
            continue;
        }
        let mut view = unit.clone();
        view.tool_cmd = None;
        view.assigned_cli = Some(base.to_string());
        // What the author ran, so the stand-in's model is chosen against the builder's.
        view.assigned_invocation = units
            .iter()
            .rev()
            .filter(|u| crate::pipeline::fallback_author_unit(u, unit.ord))
            .find(|u| {
                u.assigned_cli
                    .as_deref()
                    .is_some_and(|k| seat_id::credential(k) == base)
            })
            .and_then(|u| u.assigned_invocation.clone());
        views.push(view);
    }
    views
}

/// (rejudge readiness) What the judge's stand-in path would do for `unit` NOW, for the human-facing
/// re-judge readiness ([`crate::cli_runner::rejudge_seats_for`]): the offer dispatch would mint
/// ([`judge_offer`], the same call), or — on a stand-in-aware run with no consent yet — the key it
/// would mint once consent is given, so the readiness can say "consent needed" rather than name
/// nothing. Pure; writes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum JudgeStandInReadiness {
    /// Consented: the stand-in dispatch would offer (its `key`, base and model are the minted ones).
    Offer(Box<StandInBinding>),
    /// Aware, the unit has a usable base, and the run has not consented: the key it would take.
    NeedsConsent { key: String },
    /// No stand-in applies (unaware, reduced, a tool step, a benched or unknown base).
    None,
}

pub(crate) fn judge_readiness(
    run: &crate::assurance::RunAssurance,
    unit: &crate::domain::WorkUnit,
    attempt: u32,
    roster: &[crate::AgenticCli],
    run_seats: &[String],
    benched: &[crate::domain::BenchedSeat],
) -> JudgeStandInReadiness {
    if !active(run) || run.reduced() || unit.tool_cmd.is_some() {
        return JudgeStandInReadiness::None;
    }
    if can_route(run, Role::Judge) {
        return match judge_offer(run, unit, attempt, roster, run_seats, benched) {
            Some(b) => JudgeStandInReadiness::Offer(Box::new(b)),
            None => JudgeStandInReadiness::None,
        };
    }
    let Some(cli) = unit.assigned_cli.as_deref() else {
        return JudgeStandInReadiness::None;
    };
    let base = seat_id::credential(cli).to_string();
    if benched.iter().any(|b| seat_id::credential(&b.cli) == base) {
        return JudgeStandInReadiness::None;
    }
    let slot = next_slot(run.stand_ins.iter(), &base);
    JudgeStandInReadiness::NeedsConsent {
        key: binding_key(&base, slot),
    }
}

/// (rejudge readiness) The stand-in step of the re-judge readiness, on a stand-in-AWARE run only:
/// when no real seat is eligible, dispatch takes the stand-in offer ([`judge_offer`]) — so `eligible`
/// names its key — or holds for consent, which `missing` says. A real eligible seat always stays
/// the answer (dispatch tries it first and takes the stand-in only after it). Pure.
#[allow(clippy::too_many_arguments)]
pub(crate) fn add_judge_stand_in(
    eligible: &mut Vec<String>,
    missing: &mut Vec<crate::MissingJudgeSeat>,
    run: &crate::assurance::RunAssurance,
    unit: &crate::domain::WorkUnit,
    attempt: u32,
    roster: &[crate::AgenticCli],
    run_seats: &[String],
    benched: &[crate::domain::BenchedSeat],
) {
    if !eligible.is_empty() {
        return;
    }
    match judge_readiness(run, unit, attempt, roster, run_seats, benched) {
        JudgeStandInReadiness::Offer(b) => eligible.push(b.key),
        JudgeStandInReadiness::NeedsConsent { key } => missing.push(crate::MissingJudgeSeat {
            seat: key,
            reason: "needs your consent to stand in: no other helper can check this work and this \
                     job has not allowed a stand-in"
                .to_string(),
        }),
        JudgeStandInReadiness::None => {}
    }
}

/// (§3.7) Why one role on the run has no independent helper, from the run's facts: a helper lost
/// during the run; else only one helper on the run; else fewer helpers than the role needs (every
/// other one built the work or shares it). `base` is the credential the stand-in would run on.
pub(crate) fn reason_from_run(
    roster: &[crate::AgenticCli],
    run_seats: &[String],
    benched: &[crate::domain::BenchedSeat],
    base: &str,
) -> Reason {
    let credentials: std::collections::BTreeSet<&str> =
        run_seats.iter().map(|k| seat_id::credential(k)).collect();
    // A launch exclusion says nothing about a mid-run loss. Only evidence of another
    // selected credential failing on this run supports naming a helper that stopped.
    let lost = benched.iter().find(|b| {
        let key = seat_id::credential(&b.cli);
        !b.governed_only
            && matches!(
                b.source.as_str(),
                "worker" | "judge" | "ballot" | crate::actor::SILENCE_BENCH_SOURCE
            )
            && !b.reason.trim().is_empty()
            && !key.trim().is_empty()
            && key != seat_id::credential(base)
            && credentials.contains(key)
    });
    match lost {
        Some(b) => Reason::LostMidRun {
            seat: display_name(roster, &b.cli),
            cause: b.reason.clone(),
        },
        None if credentials.len() <= 1 => Reason::OnlyOneHelper {
            cli: display_name(roster, base),
        },
        None => Reason::HelpersShort {
            signed_in: credentials.len(),
            need: 1,
            have: 0,
        },
    }
}

/// (§3.6) The binding of a stand-in judge that ANSWERED as `key`, for the fold to record: the
/// unit's own offer, recomputed on the single writer, when `key` is exactly that offer's key, or
/// an earlier slot on the offer's base that no recorded binding holds (a team reservation made
/// while the judge ran moved the next slot on, codex r1 on #1990). `None` for any other key (fail
/// closed: a recorded or foreign `~` key is no stand-in judge, and the receipt reads it as an
/// ordinary judge seat).
pub(crate) fn judge_answered(
    run: &crate::assurance::RunAssurance,
    unit: &crate::domain::WorkUnit,
    attempt: u32,
    roster: &[crate::AgenticCli],
    run_seats: &[String],
    benched: &[crate::domain::BenchedSeat],
    key: &str,
) -> Option<StandInBinding> {
    let mut b = judge_offer(run, unit, attempt, roster, run_seats, benched)?;
    if b.key != key {
        // (codex r1 on #1990) A team reservation recorded while this judge ran moves the next
        // slot past its offer (the reservation held the judge's slot back,
        // [`with_judge_slots_held`]): the judge's own earlier slot on the same base stands, as
        // long as no recorded binding holds it.
        let prefix = format!("{}{}", b.base, wicked_apps_core::spawn::STAND_IN_SEP);
        let slot = key.strip_prefix(prefix.as_str())?.parse::<u32>().ok()?;
        if slot == 0
            || slot >= b.slot
            || binding_key(&b.base, slot) != key
            || run.stand_ins.iter().any(|t| t.key == key)
        {
            return None;
        }
        b.key = key.to_string();
        b.slot = slot;
    }
    b.state = STATE_ANSWERED.to_string();
    Some(b)
}

/// (c-xmodel-review) A model id the engine will put on a command line: `[A-Za-z0-9._:/@+-]`, at most 64 characters,
/// never a leading dash, `@` or `+` (no flag or option-file injection), no quote, whitespace, brace or control character.
pub(crate) fn valid_model_id(m: &str) -> bool {
    !m.is_empty()
        && m.len() <= 64
        && !m.starts_with(['-', '@', '+'])
        && m.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '@' | '+' | '-')
        })
}

/// (c-xmodel-review) The model a template pins: the value of `--model`, `--model=` or `-m` before any `--`.
pub(crate) fn pinned_model(invocation: &str) -> Option<String> {
    let toks = crate::execute_wrapped::tokenize(invocation);
    let end = toks.iter().position(|t| t == "--").unwrap_or(toks.len());
    let toks = &toks[..end];
    toks.iter().enumerate().find_map(|(i, t)| {
        if t == "--model" || t == "-m" {
            toks.get(i + 1).filter(|v| !v.starts_with('-')).cloned()
        } else {
            t.strip_prefix("--model=").map(str::to_string)
        }
    })
}

/// `invocation` with its pinned model replaced by `model`; `None` when it pins none (never inserts a pin).
pub(crate) fn with_model(invocation: &str, model: &str) -> Option<String> {
    // A model id is data, never a flag or a placeholder: the conservative charset below has no quote, space, `{` or
    // leading dash, so nothing it carries can become another argument or be expanded.
    if !valid_model_id(model) {
        return None;
    }
    let mut toks = crate::execute_wrapped::tokenize(invocation);
    let end = toks.iter().position(|t| t == "--").unwrap_or(toks.len());
    let at = (0..end)
        .find(|&i| toks[i] == "--model" || toks[i] == "-m" || toks[i].starts_with("--model="))?;
    if toks[at].starts_with("--model=") {
        toks[at] = format!("--model={model}");
    } else {
        *toks.get_mut(at + 1).filter(|_| at + 1 < end)? = model.to_string();
    }
    Some(
        toks.iter()
            .map(|t| {
                if t.is_empty() || t.chars().any(char::is_whitespace) {
                    format!("\"{t}\"")
                } else {
                    t.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// Whether a template's executable is agy: the basename after splitting on both separators, without an extension
/// (`agy`, `/opt/bin/agy`, `C:\\tools\\agy.exe`).
fn binary_is_agy(invocation: &str) -> bool {
    let first = crate::execute_wrapped::tokenize(invocation)
        .into_iter()
        .next()
        .unwrap_or_default();
    let base = first.rsplit(['/', '\\']).next().unwrap_or("");
    base.split('.')
        .next()
        .is_some_and(|stem| stem.eq_ignore_ascii_case("agy"))
}

/// (c-xmodel-review) The model a stand-in on `base` runs: the first of the record's `review_models` that differs from
/// the model its template pins (the builder's).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModelChoice {
    pub model: String,
    pub builder_model: String,
    /// The base's template with the model replaced.
    pub invocation: String,
}

/// `Ok(None)`: the record declares no `review_models`, the engine does not manage the stand-in's model (today's
/// behaviour). `Ok(Some)`: the pick. `Err`: a record that DOES declare models and cannot be shown to run another one
/// (the builder's model is not pinned, so unknown; or no model differs): the stand-in is refused, never run on the
/// builder's model.
pub(crate) fn choose_model(base: &crate::AgenticCli) -> Result<Option<ModelChoice>, String> {
    if base.review_models.is_empty() {
        return Ok(None);
    }
    let name = &base.display_name;
    // agy's carrier strips `--model`, so a pin would run the default model while the record said "another model".
    if wicked_apps_core::spawn::seat_id::family(&base.key) == "agy"
        || binary_is_agy(&base.headless_invocation)
    {
        return Err(format!(
            "{name} cannot be told which model to use, so a check on another model cannot be shown"
        ));
    }
    // Models are compared as declared CANONICAL ids: an alias is not resolved here, so a builder pin that is not one of
    // the declared ids is unknown, never assumed different (or the same).
    let mut declared: Vec<&String> = Vec::new();
    for m in base.review_models.iter().filter(|m| valid_model_id(m)) {
        if !declared.iter().any(|d| d.eq_ignore_ascii_case(m)) {
            declared.push(m);
        }
    }
    if declared.is_empty() {
        return Err(format!(
            "none of the models declared for {name} is a valid model id"
        ));
    }
    let Some(builder) = pinned_model(&base.headless_invocation) else {
        return Err(format!(
            "which model {name} built this work with is not known (its template pins none), so a check on another model cannot be shown to differ"
        ));
    };
    if !declared.iter().any(|d| d.eq_ignore_ascii_case(&builder)) {
        return Err(format!(
            "{name} built this work on {builder}, which is not one of its declared canonical models, so a check on another model cannot be shown to differ"
        ));
    }
    let Some(model) = declared.iter().find(|m| !m.eq_ignore_ascii_case(&builder)) else {
        return Err(format!(
            "{name} built this work on {builder}, the only model declared for its check"
        ));
    };
    let invocation = with_model(&base.headless_invocation, model)
        .ok_or_else(|| "the template's model pin cannot be replaced".to_string())?;
    Ok(Some(ModelChoice {
        model: (*model).clone(),
        builder_model: builder,
        invocation,
    }))
}

/// Records the choice on a binding about to be persisted: its `model` and `builderModel`.
pub(crate) fn note_model(binding: &mut StandInBinding, choice: &ModelChoice) {
    binding.model = Some(choice.model.clone());
    binding.builder_model = Some(choice.builder_model.clone());
}

/// An account's default and callable models at launch time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewModels {
    pub default_model: String,
    pub models: Vec<String>,
}

fn valid_catalog_model_id(model: &str) -> bool {
    let mut bytes = model.bytes();
    model.len() <= 128
        && bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && bytes.all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b))
}

fn model_option(template: &str) -> Option<&str> {
    let mut words = template.split_whitespace();
    while let Some(word) = words.next() {
        if word == "--" {
            break;
        }
        if matches!(word, "--model" | "-m") {
            return Some(words.next().unwrap_or(""));
        }
        if let Some(model) = word
            .strip_prefix("--model=")
            .or_else(|| word.strip_prefix("-m="))
        {
            return Some(model);
        }
    }
    None
}

/// Pin only a recognised CLI template. An explicit operator pin or a custom wrapper remains
/// authoritative. Model IDs are data and may not introduce another argument.
pub(crate) fn with_review_model(base: &str, template: &str, model: &str) -> Option<String> {
    let prefix = match seat_id::family(base) {
        "claude" => "claude ",
        "codex" => "codex exec ",
        _ => return None,
    };
    let tail = template.strip_prefix(prefix)?;
    if !valid_catalog_model_id(model) {
        return None;
    }
    if let Some(existing) = model_option(template) {
        // Studio profiles use this single leading option. Operator-pinned registry
        // templates continue to be authoritative for both workers and stand-ins.
        if seat_id::configuration(base) == seat_id::credential(base)
            || !valid_catalog_model_id(existing)
        {
            return None;
        }
        let tail = tail
            .strip_prefix("--model=")?
            .strip_prefix(existing)?
            .strip_prefix(' ')?;
        return Some(format!("{prefix}--model={model} {tail}"));
    }
    Some(format!("{prefix}--model={model} {tail}"))
}

pub(crate) fn choose_review_model(
    run: &crate::assurance::RunAssurance,
    binding: &mut StandInBinding,
    template: &str,
    work_template: Option<&str>,
) {
    let Some(catalog) = run.review_models.get(&binding.base) else {
        return;
    };
    let work_model = work_template
        .and_then(model_option)
        .unwrap_or(&catalog.default_model);
    // An unrecognised alias might resolve to the same model as the alternative.
    if work_model != catalog.default_model && !catalog.models.iter().any(|m| m == work_model) {
        return;
    }
    if let Some(model) = catalog.models.iter().find(|model| {
        !model.eq_ignore_ascii_case(work_model)
            && with_review_model(&binding.base, template, model).is_some()
    }) {
        binding.model = Some(model.clone());
        binding.builder_model = Some(work_model.to_string());
    }
}

pub(crate) fn binding_invocation(binding: &StandInBinding, template: &str) -> Option<String> {
    match binding.model.as_deref() {
        Some(model) if pinned_model(template).is_some() => with_model(template, model),
        Some(model) => with_review_model(&binding.base, template, model),
        None => Some(template.to_string()),
    }
}

/// (§3.3, rev 3 N2, R7) The invocation a binding runs: its base's EXACT record on the run roster
/// (the one the launch admitted), else the registry's exact record, else the family's. `None`
/// (fail closed) when no record resolves. Only for a `~` key; real seats keep their own
/// resolution.
pub(crate) fn resolve(
    roster: &[crate::AgenticCli],
    registry: &[crate::AgenticCli],
    key: &str,
) -> Option<String> {
    let base = base_record(roster, registry, key)?;
    match choose_model(base) {
        Ok(Some(choice)) => Some(choice.invocation),
        Ok(None) => Some(base.headless_invocation.clone()),
        // Fail closed: a base that cannot show a different model never runs as a stand-in.
        Err(_) => None,
    }
}

/// The base record a binding `key` runs on, resolved as [`resolve`] reads it. `None` for a key
/// outside the stand-in grammar or a base with no record.
pub(crate) fn base_record<'a>(
    roster: &'a [crate::AgenticCli],
    registry: &'a [crate::AgenticCli],
    key: &str,
) -> Option<&'a crate::AgenticCli> {
    if !seat_id::is_stand_in(key) {
        return None;
    }
    let base = seat_id::credential(key);
    roster
        .iter()
        .find(|c| c.key == base)
        .or_else(|| registry.iter().find(|c| c.key == base))
        .or_else(|| registry.iter().find(|c| c.key == seat_id::family(base)))
}

/// (§3.4) The preface every stand-in prompt opens with. Real-seat prompts never carry it.
pub(crate) fn preface(lens: Option<&str>) -> String {
    let mut s = String::from(
        "You are a stand-in reviewer. You did not build this work and you have none of its \
         builder's reasoning. Review it as a skeptical outside reviewer would.",
    );
    if let Some(l) = lens {
        s.push_str(&format!(" Look at it first for {l}."));
    }
    s
}

/// The label the stand-in preface rides in a unit's context.
pub(crate) const PREFACE_LABEL: &str = "[stand-in reviewer — read this first]";

/// (§3.4, core#1862) The context blocks a stand-in may be handed besides the work, by label: an
/// ALLOW-LIST of the engine's own records (the step's checklist, the operator's rulings, the floor,
/// requirements, editor conformance and draft render records). These are facts. Everything else is
/// dropped, including any label added later: team findings, earlier verdicts, a send-back's
/// findings, a team step's record, operator messages, and whatever carries the builder's (or
/// another reviewer's) reasoning. The work itself (the earlier non-verdict units' outputs) is kept
/// by position, not by label (`dispatch_unit_with`): its label names a seat, which no list can.
pub(crate) fn packet_keeps(label: &str) -> bool {
    const ENGINE_RECORDS: [&str; 4] = [
        // (59 part B) The rules this reviewer is asked about, by id, and the files it reads.
        "[steering rules — unit ",
        "[review checklist — unit ",
        "[operator rulings — unit ",
        "[floor record — unit ",
    ];
    label == crate::review_context::SELECTED_REQUIREMENTS_LABEL
        || label == crate::qe_acceptance::release_record::LABEL
        || ENGINE_RECORDS.iter().any(|r| label.starts_with(r))
        || [
            crate::repo::REQUIREMENTS_RECORD_LABEL,
            crate::editor_conformance::RECORD_LABEL,
            crate::draft_render::RECORD_LABEL,
        ]
        .iter()
        .any(|r| label.starts_with(&format!("{r} — ")))
}

/// (§3.7) The stamp's label: who stood in, on what, and why ("Claude Code stood in for the
/// review, using Claude Code's default model: only Claude Code was available for this part of the job").
pub(crate) fn label(binding: &StandInBinding, display: &str) -> String {
    let model = match (&binding.model, &binding.builder_model) {
        (Some(m), Some(b)) if m != b => format!("using another model ({m})"),
        (Some(m), _) => format!("using {m}"),
        (None, _) => format!("using {display}'s default model"),
    };
    format!(
        "{display} stood in for {}, {model}: {}",
        binding.role.words(),
        binding.reason.words()
    )
}

/// A seat's display name from the roster (`Claude Code`), else its key.
pub(crate) fn display_name(roster: &[crate::AgenticCli], key: &str) -> String {
    let base = seat_id::credential(key);
    roster
        .iter()
        .find(|c| c.key == base)
        .or_else(|| roster.iter().find(|c| c.key == seat_id::family(base)))
        .map(|c| c.display_name.clone())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| base.to_string())
}

/// (§3.7) The run's `standInLabel`: the first stand-in's label; a later stand-in for a different
/// reason appends "and later: …" once.
pub(crate) fn note_label(
    run: &mut crate::assurance::RunAssurance,
    binding: &StandInBinding,
    display: &str,
) {
    let this = label(binding, display);
    match run.stand_in_label.as_mut() {
        None => run.stand_in_label = Some(this),
        Some(first) => {
            let reason = binding.reason.words();
            if !first.contains("and later:") && !first.ends_with(&reason) {
                first.push_str(&format!("; and later: {reason}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternate_invocation_preserves_pins_and_custom_commands() {
        assert_eq!(
            with_review_model("codex", "codex exec --json {PROMPT}", "qwen/review-1").as_deref(),
            Some("codex exec --model=qwen/review-1 --json {PROMPT}")
        );
        assert!(with_review_model("claude", "claude -p --model=opus {PROMPT}", "sonnet").is_none());
        assert!(with_review_model("claude", "./wrapper -p {PROMPT}", "sonnet").is_none());
        assert!(with_review_model("claude", "claude -p {PROMPT}", "sonnet --other").is_none());
        assert_eq!(
            with_review_model(
                "codex#studio_0123456789abcdef0123456789abcdef",
                "codex exec --model=gpt-5.4 -c model_reasoning_effort=high {PROMPT}",
                "gpt-5.3-codex"
            )
            .as_deref(),
            Some("codex exec --model=gpt-5.3-codex -c model_reasoning_effort=high {PROMPT}")
        );
    }

    fn consent() -> StandInConsent {
        StandInConsent {
            scope: SCOPE_JOB.into(),
            by: "operator".into(),
            at: 1,
            via: "launch".into(),
        }
    }

    fn req<'a>(
        real: &[&str],
        bases: &[&str],
        consent: Option<&'a StandInConsent>,
        taken: &'a [StandInBinding],
    ) -> FillRequest<'a> {
        FillRequest {
            role: Role::Evaluator,
            need: 1,
            real: real.iter().map(|s| s.to_string()).collect(),
            bases: bases.iter().map(|s| s.to_string()).collect(),
            builder_model: None,
            authorized: consent.is_some(),
            reason: Reason::OnlyOneHelper {
                cli: "Claude Code".into(),
            },
            scope: BindingScope {
                ord: Some(2),
                attempt: Some(0),
                ..Default::default()
            },
            taken,
        }
    }

    /// T-B1's unit form: enough real seats changes nothing.
    #[test]
    fn enough_real_seats_mint_nothing() {
        let c = consent();
        assert_eq!(
            fill(req(&["codex"], &["claude"], Some(&c), &[])),
            Fill::Seats {
                real: vec!["codex".into()],
                stand_ins: vec![]
            }
        );
    }

    #[test]
    fn short_without_consent_asks() {
        assert!(matches!(
            fill(req(&[], &["claude"], None, &[])),
            Fill::NeedConsent(Shortfall {
                role: Role::Evaluator,
                need: 1,
                have: 0,
                ..
            })
        ));
    }

    #[test]
    fn short_with_no_base_is_no_usable_base() {
        let c = consent();
        assert!(matches!(
            fill(req(&[], &[], Some(&c), &[])),
            Fill::NoUsableBase(Role::Evaluator, _)
        ));
        // A binding is never a base.
        assert!(matches!(
            fill(req(&[], &["claude~1"], Some(&c), &[])),
            Fill::NoUsableBase(Role::Evaluator, _)
        ));
    }

    #[test]
    fn slots_never_repeat_per_base() {
        let c = consent();
        let Fill::Seats { stand_ins, .. } = fill(req(&[], &["codex#2"], Some(&c), &[])) else {
            panic!("filled")
        };
        assert_eq!(stand_ins[0].key, "codex#2~1");
        assert_eq!(seat_id::credential(&stand_ins[0].key), "codex#2");
        let Fill::Seats {
            stand_ins: again, ..
        } = fill(req(&[], &["codex#2"], Some(&c), &stand_ins))
        else {
            panic!("filled")
        };
        assert_eq!(again[0].key, "codex#2~2");
        assert_ne!(again[0].invocation, stand_ins[0].invocation);
    }

    #[test]
    fn consent_is_validated() {
        assert!(consent().validate().is_ok());
        let mut c = consent();
        c.scope = "forever".into();
        assert!(c.validate().is_err());
        let mut c = consent();
        c.by = " ".into();
        assert!(c.validate().is_err());
        let mut c = consent();
        c.via = "model".into();
        assert!(c.validate().is_err());
    }

    /// T-B3 / rev 3 N4: aware + reduced is refused with or without consent; consent or parties
    /// on an unaware launch are refused, never dropped.
    #[test]
    fn launch_facts_hold_together() {
        let aware = LaunchStandIn {
            aware: true,
            ..Default::default()
        };
        assert!(aware.validate(false).is_ok());
        assert!(aware.validate(true).is_err());
        let with_consent = LaunchStandIn {
            consent: Some(consent()),
            ..aware.clone()
        };
        assert!(with_consent.validate(true).is_err());
        assert!(LaunchStandIn::default().validate(true).is_ok());
        assert!(LaunchStandIn {
            consent: Some(consent()),
            ..Default::default()
        }
        .validate(false)
        .is_err());
        assert!(LaunchStandIn {
            parties: vec!["claude".into()],
            ..Default::default()
        }
        .validate(false)
        .is_err());
        let run = with_consent.apply(crate::assurance::RunAssurance::default());
        assert!(run.stand_in_aware && run.stand_in.is_some() && run.roles == Some(vec![]));
        let unaware = LaunchStandIn::default().apply(crate::assurance::RunAssurance::default());
        assert_eq!(unaware, crate::assurance::RunAssurance::default());
    }

    /// T-R14: a forged `standIn` field or a `~` key in the launch roster is refused.
    #[test]
    fn a_forged_stand_in_in_the_roster_is_refused() {
        let ok = serde_json::json!([{"key": "claude"}, {"key": "codex#2"}]);
        assert!(refuse_forged_stand_ins(ok.as_array().unwrap()).is_ok());
        let forged = serde_json::json!([{"key": "claude", "standIn": {"base": "claude"}}]);
        assert!(refuse_forged_stand_ins(forged.as_array().unwrap()).is_err());
        let tilde = serde_json::json!([{"key": "claude~1"}]);
        assert!(refuse_forged_stand_ins(tilde.as_array().unwrap())
            .unwrap_err()
            .contains("rename the seat"));
    }

    /// T-R18 (rev 3 R7/N1): a binding on `codex#2` runs `codex#2`'s own record, never `codex`'s;
    /// a family record is the fallback only when the exact one is gone; a real key is never
    /// resolved here.
    #[test]
    fn a_binding_resolves_to_its_exact_credential_record() {
        let codex = wicked_council::registry::builtin()
            .into_iter()
            .find(|c| c.key == "codex")
            .expect("built-in codex");
        let mut codex2 = codex.clone();
        codex2.key = "codex#2".into();
        codex2.headless_invocation = "codex exec --profile two {PROMPT}".into();
        let roster = vec![codex.clone(), codex2.clone()];
        assert_eq!(
            resolve(&roster, &[], "codex#2~1").as_deref(),
            Some("codex exec --profile two {PROMPT}")
        );
        assert_eq!(
            resolve(&roster, &[], "codex~1"),
            Some(codex.headless_invocation.clone())
        );
        assert_eq!(
            resolve(&[], std::slice::from_ref(&codex), "codex#2~1"),
            Some(codex.headless_invocation.clone()),
            "the family's record when the exact one is gone"
        );
        assert_eq!(resolve(&roster, &[], "codex#2"), None);
        assert_eq!(seat_id::credential("codex#2~1"), "codex#2");
    }

    #[test]
    fn the_preface_names_a_lens_only_when_given_one() {
        assert!(preface(Some("security and safety")).ends_with("for security and safety."));
        assert!(!preface(None).contains("Look at it first"));
    }

    /// T-R5 (offer): a consented aware run offers its pinned judge a stand-in on the work's own
    /// base, at the next free slot; an unconsented, unaware or unpinned one offers none. The fold
    /// records only the key the run offered.
    #[test]
    fn a_pinned_judge_is_offered_a_stand_in_only_with_consent() {
        let mut unit = crate::domain::WorkUnit::pending("u1", "r1", 2, "review");
        unit.assigned_cli = Some("claude~1".into());
        unit.validator = Some(crate::validator::DeterministicValidator {
            criterion: "c".into(),
            script: "true".into(),
            approved: true,
        });
        let aware = LaunchStandIn {
            aware: true,
            consent: Some(consent()),
            ..Default::default()
        }
        .apply(crate::assurance::RunAssurance::default());
        let mut run = aware.clone();
        run.stand_ins.push(StandInBinding {
            key: "claude~1".into(),
            base: "claude".into(),
            role: Role::Evaluator,
            slot: 1,
            model: None,
            builder_model: None,
            lens: None,
            ord: Some(2),
            attempt: None,
            subject: None,
            evidence: None,
            invocation: "i".into(),
            reason: Reason::OnlyOneHelper {
                cli: "claude".into(),
            },
            state: STATE_SEATED.into(),
            display: None,
            abandoned: false,
        });
        let offer = judge_offer(&run, &unit, 1, &[], &[], &[]).expect("consented aware run");
        assert_eq!(
            (offer.key.as_str(), offer.base.as_str()),
            ("claude~2", "claude")
        );
        assert_eq!(
            (offer.role, offer.ord, offer.attempt),
            (Role::Judge, Some(2), Some(1))
        );
        let answered =
            judge_answered(&run, &unit, 1, &[], &[], &[], "claude~2").expect("its own offer");
        assert_eq!(answered.state, STATE_ANSWERED);
        assert!(
            judge_answered(&run, &unit, 1, &[], &[], &[], "claude~1").is_none(),
            "taken"
        );
        assert!(
            judge_answered(&run, &unit, 1, &[], &[], &[], "codex~2").is_none(),
            "another base"
        );
        assert!(
            judge_answered(&run, &unit, 1, &[], &[], &[], "claude").is_none(),
            "a real seat"
        );

        let mut no_consent = run.clone();
        no_consent.stand_in = None;
        assert!(judge_offer(&no_consent, &unit, 1, &[], &[], &[]).is_none());
        assert!(judge_offer(
            &crate::assurance::RunAssurance::default(),
            &unit,
            1,
            &[],
            &[],
            &[]
        )
        .is_none());
        // (coord F1 on #1854) The default judge (no pinned validator) is offered one too; a tool
        // step, which has no judge, is not.
        let mut unpinned = unit.clone();
        unpinned.validator = None;
        assert!(judge_offer(&run, &unpinned, 1, &[], &[], &[]).is_some());
        let mut tool = unit.clone();
        tool.tool_cmd = Some(vec!["cargo".into(), "test".into()]);
        assert!(judge_offer(&run, &tool, 1, &[], &[], &[]).is_none());
        // T-R13: a benched base stands nothing in; a helper lost during the run is the reason.
        let bench = |cli: &str| crate::domain::BenchedSeat {
            cli: cli.into(),
            reason: "quota_exhausted".into(),
            source: "judge".into(),
            governed_only: false,
            benched_until: None,
            strikes: 1,
            replaced: None,
        };
        assert!(judge_offer(&run, &unit, 1, &[], &[], &[bench("claude")]).is_none());
        let seats = ["claude".into(), "codex".into()];
        let lost =
            judge_offer(&run, &unit, 1, &[], &seats, &[bench("codex")]).expect("claude is up");
        assert_eq!(
            lost.reason,
            Reason::LostMidRun {
                seat: "codex".into(),
                cause: "quota_exhausted".into()
            }
        );
    }

    #[test]
    fn a_launch_exclusion_is_not_a_mid_run_loss() {
        let launch = crate::domain::BenchedSeat {
            cli: "codex".into(),
            reason: "signed out".into(),
            source: "launcher".into(),
            governed_only: false,
            benched_until: None,
            strikes: 0,
            replaced: None,
        };
        let seats = ["claude".into(), "codex".into()];
        let short = Reason::HelpersShort {
            signed_in: 2,
            need: 1,
            have: 0,
        };
        assert_eq!(
            serde_json::to_value(&short).unwrap(),
            serde_json::json!({"kind":"helpers_short","signed_in":2,"need":1,"have":0})
        );
        for (cli, source, reason, governed) in [
            ("codex", "launcher", "signed out", false),
            ("codex", "launcher", "host floor", true),
            ("codex", "worker", "host floor", true),
            ("codex", "unknown", "quota_exhausted", false),
            ("codex", "worker", " ", false),
            ("other", "worker", "quota_exhausted", false),
            ("claude~2", "judge", "quota_exhausted", false),
        ] {
            let bench = crate::domain::BenchedSeat {
                cli: cli.into(),
                source: source.into(),
                reason: reason.into(),
                governed_only: governed,
                ..launch.clone()
            };
            assert_eq!(reason_from_run(&[], &seats, &[bench], "claude"), short);
        }
        assert_eq!(
            reason_from_run(&[], &seats[..1], std::slice::from_ref(&launch), "claude"),
            Reason::OnlyOneHelper {
                cli: "claude".into()
            }
        );
        let seats = ["claude".into(), "codex".into(), "pi".into()];
        for source in [
            "judge",
            "worker",
            "ballot",
            crate::actor::SILENCE_BENCH_SOURCE,
        ] {
            let late = crate::domain::BenchedSeat {
                cli: "pi".into(),
                source: source.into(),
                reason: "timed_out".into(),
                ..launch.clone()
            };
            assert_eq!(
                reason_from_run(&[], &seats, &[launch.clone(), late], "claude"),
                Reason::LostMidRun {
                    seat: "pi".into(),
                    cause: "timed_out".into()
                }
            );
        }
    }

    /// (core#1862) Every context label `dispatch_unit_with` hands a seat today, classified: the
    /// engine's records are kept, everything carrying someone's reasoning or communications is
    /// dropped, and a label nobody classified (a block added later) is dropped by default.
    #[test]
    fn the_stand_in_packet_is_an_allow_list_of_engine_records() {
        let kept = [
            "[steering rules — unit 3]".to_string(),
            "[review checklist — unit 3]".to_string(),
            "[operator rulings — unit 3]".to_string(),
            "[floor record — unit 2]".to_string(),
            format!(
                "{} — engine record]",
                crate::repo::REQUIREMENTS_RECORD_LABEL
            ),
            format!("{} — unit 2]", crate::editor_conformance::RECORD_LABEL),
            format!("{} — unit 2]", crate::draft_render::RECORD_LABEL),
        ];
        for l in &kept {
            assert!(packet_keeps(l), "an engine record is kept: {l}");
        }
        let dropped = [
            "[review — unit 2 — requested changes]",
            "[team findings — unit 1]",
            "[prior verdicts — unit 3]",
            "[team step — build by claude#2]",
            "[operator messages — said while the run worked; act on them]",
            crate::team::runner::ADVICE_LABEL,
            // The work's labels name a seat: kept by position in the actor, never by label.
            "[claude — unit 1]",
            "[codex — unit 1 — depends_on `build`]",
            // A block added later is dropped until someone classifies it.
            "[a new context block — unit 2]",
            "",
        ];
        for l in dropped {
            assert!(!packet_keeps(l), "dropped by default: {l}");
        }
    }

    /// core#1985: the engine knows the helpers ON the run (the launch's own seats), never which
    /// other helpers are signed in. A run that picked one helper while others were signed in was
    /// recorded "only Claude Code was signed in", on the run page and in the pull request. The
    /// reason says what the run's facts hold: the helpers picked for this job.
    #[test]
    fn a_reason_names_the_helpers_picked_for_the_job_never_who_was_signed_in_1985() {
        let one = Reason::OnlyOneHelper {
            cli: "Claude Code".into(),
        };
        assert_eq!(
            one.words(),
            "only Claude Code was available for this part of the job"
        );
        let short = Reason::HelpersShort {
            signed_in: 2,
            need: 2,
            have: 1,
        };
        assert_eq!(
            short.words(),
            "2 helpers are picked for this job: 1 can check this job independently and it needs 2"
        );
        let all = Reason::AllParties {
            seats: vec!["Claude Code".into(), "Codex".into()],
        };
        assert_eq!(
            all.words(),
            "every helper picked for this job (Claude Code, Codex) built or reviewed this work"
        );
        for r in [one, short, all] {
            assert!(!r.words().contains("signed in"), "{}", r.words());
        }
    }

    // ── (c-xmodel-review) a stand-in runs another model than the builder's, or is refused ──────────

    fn consent_run() -> crate::assurance::RunAssurance {
        LaunchStandIn {
            aware: true,
            consent: Some(consent()),
            ..Default::default()
        }
        .apply(crate::assurance::RunAssurance::default())
    }

    fn judge_unit() -> crate::domain::WorkUnit {
        let mut u = crate::domain::WorkUnit::pending("r:u1".to_string(), "r", 1, "build");
        u.assigned_cli = Some("claude".into());
        u
    }

    fn claude_pinned(models: &[&str], pin: Option<&str>) -> crate::AgenticCli {
        let mut c = wicked_council::registry::builtin()
            .into_iter()
            .find(|c| c.key == "claude")
            .expect("built-in claude");
        c.review_models = models.iter().map(|m| m.to_string()).collect();
        if let Some(p) = pin {
            c.headless_invocation = format!("claude -p --model {p} \"{{PROMPT}}\"");
        }
        c
    }

    #[test]
    fn the_pinned_model_is_read_and_replaced_without_touching_the_prompt() {
        assert_eq!(
            pinned_model("claude -p --model m1 \"{PROMPT}\"").as_deref(),
            Some("m1")
        );
        assert_eq!(
            pinned_model("claude --model=m1 -p {PROMPT}").as_deref(),
            Some("m1")
        );
        assert_eq!(
            pinned_model("codex exec -m g1 {PROMPT}").as_deref(),
            Some("g1")
        );
        // A flag after the `--` guard is prompt, not a pin; none pinned reads None.
        assert_eq!(pinned_model("claude -p -- --model m1 {PROMPT}"), None);
        assert_eq!(pinned_model("claude -p {PROMPT}"), None);
        assert_eq!(
            with_model("claude -p --model m1 \"{PROMPT}\"", "m2").as_deref(),
            Some("claude -p --model m2 {PROMPT}")
        );
        assert_eq!(
            with_model("claude --model=m1 {PROMPT}", "m2").as_deref(),
            Some("claude --model=m2 {PROMPT}")
        );
        // Never inserts a pin the template did not have.
        assert_eq!(with_model("claude -p {PROMPT}", "m2"), None);
    }

    #[test]
    fn a_record_with_review_models_runs_another_model_or_is_refused() {
        // Unmanaged (today): no declared models, the template runs as written.
        assert_eq!(choose_model(&claude_pinned(&[], Some("m1"))), Ok(None));
        let pick = choose_model(&claude_pinned(&["m1", "m2"], Some("M1")))
            .unwrap()
            .unwrap();
        assert_eq!(
            (pick.model.as_str(), pick.builder_model.as_str()),
            ("m2", "M1")
        );
        assert_eq!(pinned_model(&pick.invocation).as_deref(), Some("m2"));
        // The builder's model is not known (no pin): cannot show a different one, refused.
        assert!(choose_model(&claude_pinned(&["m1", "m2"], None))
            .unwrap_err()
            .contains("not known"));
        // Only the builder's own model declared: refused, never the same model.
        assert!(choose_model(&claude_pinned(&["m1"], Some("m1")))
            .unwrap_err()
            .contains("only model declared"));
    }

    #[test]
    fn the_stand_in_judge_offer_records_both_models_and_the_label_says_another_model() {
        let c = consent_run();
        let roster = vec![claude_pinned(&["m1", "m2"], Some("m1"))];
        let unit = judge_unit();
        let b = judge_offer(&c, &unit, 0, &roster, &["claude".to_string()], &[]).expect("an offer");
        assert_eq!(
            (b.model.as_deref(), b.builder_model.as_deref()),
            (Some("m2"), Some("m1"))
        );
        assert!(
            label(&b, "Claude Code").contains("using another model (m2)"),
            "{}",
            label(&b, "Claude Code")
        );
        assert_eq!(
            resolve(&roster, &[], &b.key).map(|i| pinned_model(&i)),
            Some(Some("m2".to_string()))
        );
        // No pin, so the builder's model is unknown: NO offer (refused, not a same-model judge).
        let unknown = vec![claude_pinned(&["m1", "m2"], None)];
        assert!(judge_offer(&c, &unit, 0, &unknown, &["claude".to_string()], &[]).is_none());
        assert_eq!(resolve(&unknown, &[], &binding_key("claude", 1)), None);
        // A record that declares no models is exactly today's offer: default model, none recorded.
        let today = vec![claude_pinned(&[], Some("m1"))];
        let b = judge_offer(&c, &unit, 0, &today, &["claude".to_string()], &[]).expect("an offer");
        assert_eq!((b.model, b.builder_model), (None, None));
    }

    /// (g23) The readiness helper reports exactly the offer dispatch mints, a consent need when the
    /// run has not consented, and nothing on an unaware run, a benched base or a tool step.
    #[test]
    fn g23_judge_readiness_is_the_dispatch_offer_or_a_consent_need() {
        let unit = judge_unit();
        let seats = ["claude".to_string()];
        let c = consent_run();
        let mut offer = judge_offer(&c, &unit, 1, &[], &seats, &[]).unwrap();
        let JudgeStandInReadiness::Offer(said) = judge_readiness(&c, &unit, 1, &[], &seats, &[])
        else {
            panic!("a consented aware run reads an offer");
        };
        // The invocation id is a fresh uuid per mint; everything else is the offer.
        offer.invocation = said.invocation.clone();
        assert_eq!(*said, offer);
        let mut no_consent = c.clone();
        no_consent.stand_in = None;
        assert_eq!(
            judge_readiness(&no_consent, &unit, 1, &[], &seats, &[]),
            JudgeStandInReadiness::NeedsConsent {
                key: "claude~1".into()
            }
        );
        assert_eq!(
            judge_readiness(
                &crate::assurance::RunAssurance::default(),
                &unit,
                1,
                &[],
                &seats,
                &[]
            ),
            JudgeStandInReadiness::None
        );
        let benched = [crate::domain::BenchedSeat {
            cli: "claude".into(),
            reason: "quota_exhausted".into(),
            source: "judge".into(),
            governed_only: false,
            benched_until: None,
            strikes: 1,
            replaced: None,
        }];
        assert_eq!(
            judge_readiness(&c, &unit, 1, &[], &seats, &benched),
            JudgeStandInReadiness::None
        );
        assert_eq!(
            judge_readiness(&no_consent, &unit, 1, &[], &seats, &benched),
            JudgeStandInReadiness::None
        );
        let mut tool = unit.clone();
        tool.tool_cmd = Some(vec!["true".into()]);
        assert_eq!(
            judge_readiness(&c, &tool, 1, &[], &seats, &[]),
            JudgeStandInReadiness::None
        );
        // A real eligible seat is never replaced by a stand-in.
        let (mut eligible, mut missing) = (vec!["pi".to_string()], Vec::new());
        add_judge_stand_in(&mut eligible, &mut missing, &c, &unit, 1, &[], &seats, &[]);
        assert_eq!((eligible, missing.len()), (vec!["pi".to_string()], 0));
    }

    /// A model-distinct stand-in is still a stand-in: its role record is `filled: stand_in`, so the decision is
    /// never `independent` and an independent-only requirement stays unmet.
    #[test]
    fn a_model_distinct_stand_in_is_never_independent() {
        let c = consent_run();
        let roster = vec![claude_pinned(&["m1", "m2"], Some("m1"))];
        let mut b =
            judge_offer(&c, &judge_unit(), 0, &roster, &["claude".to_string()], &[]).unwrap();
        b.state = STATE_ANSWERED.to_string();
        let rec = crate::assurance::RoleRecord::stand_in(&b, "Claude Code");
        assert!(rec.is_stand_in());
        assert_eq!(
            crate::assurance::independence_of(&[rec]).as_deref(),
            Some(crate::assurance::INDEPENDENCE_STAND_IN)
        );
    }

    /// Table-driven: every string that could be read as a flag, option file, placeholder, extra argument or
    /// non-ASCII text is refused as a model id and never written into a template.
    #[test]
    fn model_ids_are_an_allow_list_and_never_reach_a_template_otherwise() {
        let long = "a".repeat(65);
        for bad in [
            "",
            "-x",
            "--model",
            "@file",
            "+x",
            "a b",
            "a\tb",
            "a\nb",
            "a\0b",
            "m\"2",
            "m'2",
            "m;2",
            "m$(x)",
            "m`x`",
            "{PROMPT}",
            "m{PROMPT}",
            "m\\2",
            "mod\u{e9}l",
            "\u{202e}m",
            long.as_str(),
        ] {
            assert!(!valid_model_id(bad), "{bad:?} must be refused");
            assert_eq!(
                with_model("claude --model m1 {PROMPT}", bad),
                None,
                "{bad:?}"
            );
        }
        let longest = "a".repeat(64);
        for ok in [
            "m1",
            "claude-opus-5-5",
            "openai/gpt-5.6:high",
            "a@b",
            "x+y",
            longest.as_str(),
        ] {
            assert!(valid_model_id(ok), "{ok:?}");
        }
    }

    /// An alias is not a canonical id: a builder pin the declared list does not name is unknown (refused), and
    /// `sonnet` against `claude-sonnet-5-5` is never "different".
    #[test]
    fn an_alias_builder_pin_is_unknown_not_different() {
        let aliased = claude_pinned(&["claude-sonnet-5-5", "claude-opus-5-5"], Some("sonnet"));
        let why = choose_model(&aliased).unwrap_err();
        assert!(
            why.contains("not one of its declared canonical models"),
            "{why}"
        );
        let canonical = claude_pinned(
            &["claude-sonnet-5-5", "claude-opus-5-5"],
            Some("claude-sonnet-5-5"),
        );
        assert_eq!(
            choose_model(&canonical).unwrap().unwrap().model,
            "claude-opus-5-5"
        );
        let upper = claude_pinned(&["m1", "m2"], Some("M1"));
        assert_eq!(choose_model(&upper).unwrap().unwrap().model, "m2");
        assert_eq!(
            choose_model(&claude_pinned(&["-x", "m1", "m2"], Some("m1")))
                .unwrap()
                .unwrap()
                .model,
            "m2"
        );
        let none = choose_model(&claude_pinned(&["-x", "a b"], Some("m1"))).unwrap_err();
        assert!(none.contains("valid model id"), "{none}");
    }

    /// agy's carrier strips `--model`: refused by key or by executable, whatever its spelling.
    #[test]
    fn agy_is_refused_by_key_and_by_every_spelling_of_its_executable() {
        for (key, template) in [
            ("agy", "agy --model m1 -p {PROMPT}"),
            ("agy#2", "agy --model m1 -p {PROMPT}"),
            ("custom", "agy --model m1 -p {PROMPT}"),
            ("custom", "/opt/bin/agy --model m1 -p {PROMPT}"),
            ("custom", "agy.exe --model m1 -p {PROMPT}"),
            ("custom", "C:\\tools\\agy.exe --model m1 -p {PROMPT}"),
            (
                "custom",
                "\"C:\\Program Files\\agy\\AGY.EXE\" --model m1 -p {PROMPT}",
            ),
        ] {
            let mut c = claude_pinned(&["m1", "m2"], Some("m1"));
            c.key = key.into();
            c.headless_invocation = template.into();
            let why = choose_model(&c).unwrap_err();
            assert!(
                why.contains("cannot be told which model"),
                "{key} {template}: {why}"
            );
        }
        // A seat that merely mentions agy is not agy.
        let mut other = claude_pinned(&["m1", "m2"], Some("m1"));
        other.headless_invocation = "claude -p --model m1 --note agy {PROMPT}".into();
        assert!(choose_model(&other).unwrap().is_some());
    }
}
