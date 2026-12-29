//! (DES-STANDIN-001 §3.9; core#1721) Independence before a launch: which independent roles a job
//! needs and how many real seats can fill each on the shape the launch will take, so a launcher
//! asks the person ONCE, before anything runs, when the roster is short. Diagnostic: it decides
//! nothing at run time; every role keeps its own admission at its gate.
//!
//! It also keeps the judge half it grew from (crew#972, below), which the preflight's `judges`
//! carries as the diagnostic it always was.
//!
//! (crew#972) Judge coverage: whether a launch's seats can cover an AUTHOR plus an independent JUDGE of its work,
//! asked before the launch so the launcher can say so up front instead of the run holding at a
//! judge gate mid-run.
//!
//! Not a second rule: the answer walks the runtime's own pool with the runtime's own helpers. For
//! each seat that can author governed work, its judges are the seats the DEFAULT judge rotation of a
//! gate on that seat's work walks (`cli_runner`'s `eligible_run`, then `agent_validate_in`'s order):
//! the registry records of the run's seats ([`crate::cli_runner::judge_pool`], registry order),
//! minus a record the registry marks unusable, minus the bench the run starts with
//! ([`crate::distribute::launcher_benched`] + [`crate::distribute::launch_benched`], assembled as
//! `actor.rs`'s launch check does; the ungoverned bench, as a judge is an ungoverned call), minus
//! seats sharing the author's binary ([`crate::cli_runner::without_author_binaries`]), walked by
//! [`crate::validator::distinct_judge_keys`]; the seats KNOWN by observation to call a provider the
//! author was seen calling go last ([`crate::observed_provider::shared_with`], the rule
//! `known_to_share` sorts the rotation by). Such a seat is still a judge, flagged: its approval
//! stands only if its own launch at the gate is not seen calling that provider again.
//!
//! `covered`: some author has a judge not flagged. A roster none of whose keys names a registry
//! seat (wholly ad hoc) is judged, as at the gate, from the registry's default pool, so its judges
//! may be seats outside the launch. What this does not predict, named so a launcher never says more: the fallback ladder's judge-only seats outside the run (operator ruling
//! 2026-10-14), a pinned gate's exclusion of the validator's author and its re-admission on an
//! observed launch (core#1548), team monitors (core#1165), and which seats a plan makes authors.

use serde::{Deserialize, Serialize};

use crate::domain::BenchedSeat;
use crate::AgenticCli;

/// A seat that judges one author's work, in rotation order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Judge {
    pub seat: String,
    /// Its latest observed launch called this provider, which the author's did too: tried last,
    /// and its approval stands only if the gate's launch is not seen calling it again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seen_sharing: Option<String>,
}

/// Why a seat of the run does not judge one author's work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotJudge {
    pub seat: String,
    /// `same_identity` (it runs the author's CLI), `benched` (the run starts with it benched for
    /// every call) or `not_eligible` (no registry record, no invocation, not eligible for work, or
    /// marked unusable).
    pub reason: String,
    /// The bench's words, for `benched`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// One seat that can author governed work, and who could judge it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthorCoverage {
    pub seat: String,
    /// The judges in the order the runtime rotation tries them.
    pub judges: Vec<Judge>,
    /// (core#1594) Exactly one judge has not been seen sharing the author's provider.
    pub sole_judge: Option<String>,
    /// Every other seat of the run, with why it does not judge this author's work.
    pub not_judges: Vec<NotJudge>,
}

/// [`judge_coverage`]'s answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JudgeCoverage {
    /// Some work seat's work has a judge that is not [seen sharing](Judge::seen_sharing) its provider.
    pub covered: bool,
    /// Every work seat runs one CLI identity (the one-CLI quickstart).
    pub single_identity: bool,
    /// The seats that can author governed work, in launch order.
    pub authors: Vec<AuthorCoverage>,
    /// The seats the run would start with benched, with the bench's words.
    pub benched: Vec<NotJudge>,
    /// (core#1594) Provider-sharing observations the launcher can say before launching.
    pub notes: Vec<String>,
}

/// See the module doc. `clis`: the launch roster (as `launchRun`'s `clisJson`); `bound`: the run is
/// bound to a repository (the launch's worktree bench). The judges' records are this process's
/// registry, as at the gate.
pub fn judge_coverage(clis: &[AgenticCli], bound: bool) -> JudgeCoverage {
    judge_coverage_in(
        clis,
        &crate::registry_roster(),
        bound,
        true,
        &crate::observed_provider::last_seen,
    )
}

/// The bench the run would start with: the launcher's word, then the engine's host-floor and
/// worktree benches, assembled as the launch does (`actor.rs`, the `NoEligibleSeat` check; a
/// consumer's question is about a file-backed daemon, whose governed units are armed).
pub(crate) fn launch_bench(clis: &[AgenticCli], bound: bool, contained: bool) -> Vec<BenchedSeat> {
    let mut bench: Vec<BenchedSeat> = crate::distribute::launcher_benched(clis);
    for seat in crate::distribute::launch_benched(clis, bound, contained) {
        crate::domain::bench_seat(&mut bench, seat);
    }
    bench
}

/// [`judge_coverage`] over an explicit `registry` (the gate's `registry_roster()`).
pub(crate) fn judge_coverage_in(
    clis: &[AgenticCli],
    registry: &[AgenticCli],
    bound: bool,
    contained: bool,
    seen: &dyn Fn(&str) -> Option<Vec<String>>,
) -> JudgeCoverage {
    let bench = launch_bench(clis, bound, contained);
    let judge_bench = crate::domain::ungoverned_bench(&bench);
    let run_roster: Vec<String> = clis.iter().map(|c| c.key.clone()).collect();
    // The default judge's pool, as the gate builds it (`eligible_run`).
    let pool = crate::cli_runner::judge_pool(registry, &run_roster);
    let run_has_registry_seat = registry
        .iter()
        .any(|c| crate::cli_runner::in_run_roster(&run_roster, &c.key));
    let eligible_run: Vec<AgenticCli> = pool
        .iter()
        .filter(|c| c.health.as_ref().is_none_or(|h| h.usable))
        .filter(|c| !judge_bench.iter().any(|b| b.cli == c.key))
        .filter(|c| !run_has_registry_seat || crate::cli_runner::in_run_roster(&run_roster, &c.key))
        .map(|c| (*c).clone())
        .collect();
    let benched_any = |k: &str| bench.iter().any(|b| b.cli == k);
    let can_work =
        |c: &AgenticCli| c.seat_eligible_for_work && !c.headless_invocation.trim().is_empty();

    let authors: Vec<AuthorCoverage> = clis
        .iter()
        .filter(|c| can_work(c) && !benched_any(&c.key))
        .map(|author| {
            // As the gate excludes a dispatched unit's author: its seat, then (from `authored_by`)
            // instance and CLI key, so an instance's rotation anchors on its CLI's record.
            let cli_key = crate::team::runner::seat_key(&author.key);
            let ex: Vec<&str> = if cli_key == author.key {
                vec![author.key.as_str()]
            } else {
                vec![author.key.as_str(), cli_key]
            };
            let ids = crate::cli_runner::author_identities(&ex, registry);
            let roster = crate::cli_runner::without_author_binaries(&eligible_run, &ex, &ids);
            let avoid = seen(&author.key).unwrap_or_default();
            let mut judges: Vec<Judge> = crate::validator::distinct_judge_keys(&ex, &roster)
                .into_iter()
                .map(|seat| Judge {
                    // `observed_provider::shared_with` over `seen`.
                    seen_sharing: seen(&seat)
                        .and_then(|ps| ps.into_iter().find(|p| avoid.contains(p))),
                    seat,
                })
                .collect();
            // The rotation's own order: a stable sort, seats known to share last.
            judges.sort_by_key(|j| j.seen_sharing.is_some());
            // A judge is a registry record; a configured instance seat is judged through its CLI's.
            let on_record =
                |c: &AgenticCli, k: &str| k == c.key || k == crate::team::runner::seat_key(&c.key);
            let not_judges = clis
                .iter()
                .filter(|c| c.key != author.key && !judges.iter().any(|j| on_record(c, &j.seat)))
                .map(|c| {
                    let (reason, detail) =
                        if let Some(b) = judge_bench.iter().find(|b| b.cli == c.key) {
                            ("benched", Some(b.reason.clone()))
                        } else if !eligible_run
                            .iter()
                            .any(|e| on_record(c, &e.key) && can_work(e))
                        {
                            ("not_eligible", None)
                        } else {
                            ("same_identity", None)
                        };
                    NotJudge {
                        seat: c.key.clone(),
                        reason: reason.into(),
                        detail,
                    }
                })
                .collect();
            AuthorCoverage {
                seat: author.key.clone(),
                sole_judge: {
                    let mut independent = judges.iter().filter(|j| j.seen_sharing.is_none());
                    independent
                        .next()
                        .filter(|_| independent.next().is_none())
                        .map(|j| j.seat.clone())
                },
                judges,
                not_judges,
            }
        })
        .collect();

    let identities: std::collections::HashSet<String> = clis
        .iter()
        .filter(|c| authors.iter().any(|a| a.seat == c.key))
        .map(crate::validator::seat_identity)
        .collect();
    let notes = authors
        .iter()
        .filter_map(|a| {
            let sharing = a
                .judges
                .iter()
                .filter_map(|j| {
                    j.seen_sharing.as_ref().map(|p| {
                        format!(
                            "{} was seen calling {p}, the provider {} calls",
                            j.seat, a.seat,
                        )
                    })
                })
                .collect::<Vec<_>>();
            if sharing.is_empty() {
                return None;
            }
            let consequence = match &a.sole_judge {
                Some(seat) => format!("only {seat} can judge {}'s work", a.seat),
                None if a.judges.iter().all(|j| j.seen_sharing.is_some()) => {
                    format!("no seat can judge {}'s work independently", a.seat)
                }
                None => format!(
                    "{} can judge {}'s work independently",
                    a.judges
                        .iter()
                        .filter(|j| j.seen_sharing.is_none())
                        .map(|j| j.seat.as_str())
                        .collect::<Vec<_>>()
                        .join(" and "),
                    a.seat,
                ),
            };
            Some(format!("{}, so {consequence}.", sharing.join("; ")))
        })
        .collect();
    JudgeCoverage {
        covered: authors
            .iter()
            .any(|a| a.judges.iter().any(|j| j.seen_sharing.is_none())),
        single_identity: identities.len() == 1,
        notes,
        benched: bench
            .iter()
            .map(|b| NotJudge {
                seat: b.cli.clone(),
                reason: "benched".into(),
                detail: Some(b.reason.clone()),
            })
            .collect(),
        authors,
    }
}

// ── The preflight (DES-STANDIN-001 §3.9, rev 3) ─────────────────────────────────────────────────

/// A launch option the launch reads as optional: absent and `null` are its default, as at the
/// launch boundary (`LaunchOptions`' `Option` fields).
fn null_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Option::unwrap_or_default)
}

/// The launch options that decide a job's contract and shape, as `launchRun` reads them
/// (`IndependencePreflight`'s `shapeJson`). Every field is optional on the wire; `null` is absent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PreflightShape {
    /// A preset name or a registered workflow id, as the launch's `workflow`.
    pub workflow: Option<String>,
    pub project_id: Option<String>,
    /// A user-composed plan, as `launchRun`'s `planJson`: the launch is a team run.
    pub plan_json: Option<String>,
    /// Accepted for parity with the launch options; it changes no role (a power launch drops
    /// pre-build phases, never a review).
    #[serde(deserialize_with = "null_default")]
    pub power: bool,
    /// The launch's reduced-assurance opt-in (it lowers the contract's floors).
    #[serde(deserialize_with = "null_default")]
    pub reduced_assurance: bool,
    /// The PA seat the launcher chose (refused as the launch refuses it). Absent: every work seat
    /// is tried as the author and each role reports its worst case.
    pub primary: Option<String>,
    /// Seats that authored the work under review (review-change) or ran the work in the window
    /// (insights): never real seats for an independent role of this job.
    #[serde(deserialize_with = "null_default")]
    pub parties: Vec<String>,
    /// The launch's judge exclusions (`excludeSeats`).
    #[serde(deserialize_with = "null_default")]
    pub exclude_seats: Vec<String>,
    pub skip_qe_acceptance_reason: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub force_qe_acceptance: bool,
    /// The launch is bound to a repository (its worktree bench, and its steering rules).
    #[serde(deserialize_with = "null_default")]
    pub repo_bound: bool,
    /// Registered repository ID, when known. A boolean alone cannot identify project
    /// memberships. Launch always reads these from the actual run and repository.
    pub repo_ref: Option<String>,
    /// The council size (`WICKED_COUNCIL_SIZE` when absent), bounded as that setting is.
    pub council_size: Option<usize>,
}

impl PreflightShape {
    /// Older callers only know whether a worktree will be created. A registered
    /// repository also implies one, even if the caller omitted the boolean.
    fn has_repository(&self) -> bool {
        self.repo_bound || self.repo_ref.is_some()
    }
}

/// The contract and host facts the launch would run under, resolved by the engine
/// ([`crate::Core::independence_preflight`]); the launcher never predicts them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PreflightContract {
    pub evaluator: bool,
    /// Evaluator, QE and party-excluded roles cannot be filled by stand-ins.
    pub requires_other: bool,
    pub judge: bool,
    pub qe: bool,
    /// A plan or a preset launch: a team run, with its councils and monitors.
    pub team: bool,
    /// A repo-bound launch with at least one steering rule in force for its project.
    pub rules: bool,
    /// The engine's governed units are armed (`in_process_governance`): the launch's benches.
    pub contained: bool,
    /// (core#1954) No plan and no workflow. A compulsory review adds an evaluator.
    /// The prose unit's default judge is still conditional on a worktree change.
    pub planless: bool,
    /// A registered report that gains a compulsory guarded evaluator.
    pub registered_report: bool,
    /// Every step in a resolved, nonempty plan is neutral. Unknown plans keep the
    /// ordinary separation of reviewer and judge.
    pub neutral_plan: bool,
    /// (core#1954) A team run's monitor target at its launch score (`monitor_target` over the
    /// band of `intent_score_for_run`, with the plan's own ask). The preflight reads no code graph,
    /// so a code touch set scores as an unbound launch's does (fail-closed, the top band) where the
    /// run, reading its repo's graph, may seat fewer. `None` when the score waits for the PA's
    /// scope step (the preflight reports the most that step can set, the top band), and for a
    /// launch that is not a team run.
    pub monitors: Option<u8>,
}

/// Resolve the contract `shape` would launch under, through the launch's own code (`actor.rs`, the
/// launch's sync fast path): a plan or a preset is a team run whose instruments are the preset's
/// declaration (`preset::required_instruments`), else the registered def's `required_instruments`;
/// then the QE word, refused as the launch refuses it (`apps::contract`, core#1847). A team run
/// that is not reduced never grades its own work, whatever its instruments (`distribute.rs`,
/// `allow_same_seat`). Reads the store: the actor calls it.
pub(crate) fn preflight_contract(
    store: &dyn wicked_apps_core::GraphRead,
    registry: &crate::workflow::WorkflowRegistry,
    shape: &PreflightShape,
) -> anyhow::Result<PreflightContract> {
    let plan = shape
        .plan_json
        .as_deref()
        .map(serde_json::from_str::<crate::plan::PlanSteps>)
        .transpose()
        .map_err(|e| anyhow::anyhow!("planJson is not a valid plan: {e}"))?;
    let qe = crate::assurance::QeOverride::from_wire(
        shape.skip_qe_acceptance_reason.clone(),
        shape.force_qe_acceptance,
    )
    .map_err(anyhow::Error::msg)?;
    let project = shape.project_id.as_deref();
    let launch = crate::plan_gate::launch_plan(
        store,
        plan.as_ref(),
        shape.workflow.as_deref(),
        project,
        &[],
    )?;
    let team = launch.is_some();
    let planless = launch.is_none() && shape.workflow.is_none();
    // Use the catalog roles assigned by composition. A caller-supplied role cannot
    // remove a review, and a neutral step that runs code can still be a creator.
    let neutral_plan = launch.as_ref().is_some_and(|(plan, _)| {
        let catalog = crate::catalog::catalog();
        !plan.steps.is_empty()
            && plan.steps.iter().all(|step| {
                catalog.iter().any(|entry| {
                    entry.id == step.catalog && entry.role == crate::workflow::PhaseRole::Neutral
                }) && !crate::plan::is_creator_step(catalog, step)
            })
    });
    // The monitor target the launch's plan starts at (`actor.rs`: a plan the PA scopes waits for
    // its scope step; else `intent_score_for_run`, its band `review_scale::floor_for`). The
    // preflight reads no code graph, so a behavioural touch set fails closed high, as an
    // unbound launch's does.
    let monitors = match &launch {
        Some((plan, _)) if !crate::plan_gate::needs_pa_scope(plan) => {
            let scored = crate::plan_gate::intent_score_for_run(plan, None, None);
            let band =
                crate::review_scale::floor_for(scored.assessment.score, scored.destructive).band;
            let asked = plan.monitors.as_ref().map_or(0, |m| m.asked);
            Some(crate::team::supervisor::monitor_target(
                Some(band.as_str()),
                asked,
            ))
        }
        _ => None,
    };
    let registered = if launch.is_none() {
        crate::pipeline::resolve_workflow_def(
            store,
            project,
            shape.workflow.as_deref(),
            Some(registry),
        )?
    } else {
        None
    };
    let instruments = match &launch {
        Some((_, Some(preset))) => crate::preset::required_instruments(store, project, preset)?,
        Some((_, None)) => None,
        None => registered
            .as_ref()
            .and_then(|d| d.required_instruments.clone()),
    };
    // (core#1847) The QE word through the launch's own contract: an Apps preset's (a publish's QE
    // is forced, so its skip is refused; an Apps turn takes neither word), else the plain override.
    let apps = crate::apps::contract_for(store, project, shape.workflow.as_deref())?;
    let assurance = crate::apps::contract(
        crate::assurance::RunAssurance::new(instruments.as_deref(), shape.reduced_assurance),
        apps,
        &qe,
    )
    .map_err(anyhow::Error::msg)?;
    let minimum = crate::assurance::review_policy::prospective_minimum(
        store,
        project,
        shape.repo_ref.as_deref(),
    )?;
    let plan_review = launch.as_ref().is_some_and(|(plan, _)| {
        plan.has_creator()
            && crate::plan::launch_owes_review(&assurance, instruments.as_deref(), minimum)
    });
    let rules = shape.has_repository() && {
        let query = wicked_governance::RuleQuery {
            projects: project.map(|p| vec![p.to_string()]).unwrap_or_default(),
            ..Default::default()
        };
        !wicked_governance::consider_rules(store, &query)?
            .in_force
            .is_empty()
    };
    let requires_other = minimum == crate::assurance::ReviewMinimum::OtherAgent;
    // Apply the same prospective rule to composition and runtime registration.
    // Explicit pins and requested instruments still have their own obligations.
    let exempt =
        requires_other
            && assurance.apps.is_none()
            && instruments.as_ref().is_none_or(Vec::is_empty)
            && {
                let composed = launch.as_ref().and_then(|(plan, _)| {
                    let plan = crate::plan_gate::with_default_ids(plan);
                    crate::plan::compose(crate::catalog::catalog(), &plan).ok()
                });
                composed
                    .as_ref()
                    .or(registered.as_ref())
                    .is_some_and(|def| {
                        def.phases.iter().all(|p| p.validator_pin.is_none())
                            && !crate::assurance::bom::planned_eligibility(
                                &crate::plan::plan_from_def(def, "", "preflight"),
                            )
                            .required()
                    })
            };
    let registered_report = requires_other
        && !shape.has_repository()
        && assurance.apps.is_none()
        && registered.as_ref().is_some_and(|def| {
            crate::plan::report_writer(&crate::plan::plan_from_def(def, "", "preflight")).is_some()
        });
    Ok(PreflightContract {
        evaluator: if planless {
            requires_other
        } else if exempt {
            false
        } else {
            assurance.enforces(crate::assurance::DISTINCT_EVALUATOR)
                || (team && !assurance.reduced())
                || plan_review
                || (registered.is_some() && assurance.apps.is_none() && requires_other)
        },
        requires_other,
        judge: !exempt && assurance.enforces(crate::assurance::JUDGE),
        qe: assurance.enforces(crate::assurance::QE_ACCEPTANCE),
        team,
        rules,
        contained: false,
        planless,
        registered_report,
        neutral_plan,
        monitors,
    })
}

/// One independent role the job may need.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RolePreflight {
    /// `evaluator` | `judge` | `rule_judge` | `qe_reviewer` | `council` | `rule_council` |
    /// `monitor` | `party_excluded`.
    pub role: String,
    pub needed: usize,
    /// The real seats that can fill it on the expected shape, in admission order.
    pub real: Vec<String>,
    pub short_by: usize,
    /// Some signed-in seat could perform the role as a stand-in (its base).
    pub can_stand_in: bool,
    pub stand_in_from: Option<StandInFrom>,
    /// Needed only if an event of the run calls for it (a dispute, a band, a rule disputed).
    pub conditional: bool,
    /// Why the real seats are short, in words; `None` when not short.
    pub why: Option<String>,
}

/// The base a stand-in for a role would run on, and the models it would use (`null`: the CLI's
/// default model; model choice lands with the registry's `review_models`, DES §3.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StandInFrom {
    pub cli: String,
    pub models: Vec<Option<String>>,
}

/// A compulsory review shortage takes precedence over a roster count (DES §3.7).
pub type ShortReason = crate::standin::Reason;

/// (core#1721) Provider diversity among the signed-in work seats.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Diversity {
    /// Distinct providers the seats reach: those they were seen calling, and one per CLI for a
    /// seat never observed.
    pub providers: usize,
    /// Independent providers the job's reviews need (the author's and a reviewer's).
    pub needed: usize,
    /// …plus one to survive a failover.
    pub needed_with_failover: usize,
    /// Seats seen calling one provider.
    pub sharing: Vec<ProviderSharing>,
    /// A registry helper not signed in that runs none of the signed-in CLIs and was not seen
    /// calling their providers.
    pub outside_helper: Option<String>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderSharing {
    pub seats: Vec<String>,
    pub provider: String,
}

/// [`independence_preflight_in`]'s answer (`Core.independencePreflight`'s JSON).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndependencePreflight {
    /// Some role (conditional ones included) has fewer real seats than it needs.
    pub short: bool,
    /// The PA seat the launcher chose; `None` when the launch draws it (each role's worst case).
    pub primary: Option<String>,
    pub roles: Vec<RolePreflight>,
    /// The review requirement or the first short role's reason. `None` when not short.
    pub reason: Option<String>,
    pub reason_data: Option<ShortReason>,
    /// The work seats the run would start with (signed in, not benched).
    pub signed_in: Vec<String>,
    pub benched: Vec<NotJudge>,
    /// Today's judge coverage, per author (diagnostic only).
    pub judges: Vec<AuthorCoverage>,
    pub diversity: Diversity,
}

/// What the preflight reads from the host besides the roster: the registry (the process's
/// `registry_roster()`), the skills routing snapshot (QE admission) and each seat's latest observed
/// providers. Explicit so a test reads only its own.
pub(crate) struct HostFacts<'a> {
    pub registry: &'a [AgenticCli],
    pub skills: Option<&'a crate::skills_snapshot::SkillsSnapshot>,
    pub seen: &'a dyn Fn(&str) -> Option<Vec<String>>,
}

/// Seats a list names, as the gate excludes a work author: by key or cli key (an instance or its
/// cli), and by the binary the named record runs (`validator::excluded_identity` over the roster
/// and the registry, so an alias of a named CLI is named too).
struct Named {
    keys: Vec<String>,
    ids: Vec<String>,
}

impl Named {
    fn new(keys: Vec<String>, records: &[AgenticCli]) -> Self {
        let ids = keys
            .iter()
            .map(|k| crate::validator::excluded_identity(k, records))
            .collect();
        Named { keys, ids }
    }

    fn key(&self, seat: &str) -> bool {
        use wicked_apps_core::spawn::seat_id::family;
        self.keys
            .iter()
            .any(|p| p == seat || family(p) == family(seat))
    }

    fn names(&self, c: &AgenticCli) -> bool {
        self.key(&c.key) || self.ids.contains(&crate::validator::seat_identity(c))
    }

    /// A seat known only by its key (a judge): its record's binary when there is one.
    fn names_key(&self, seat: &str, records: &[AgenticCli]) -> bool {
        self.key(seat)
            || self
                .ids
                .contains(&crate::validator::excluded_identity(seat, records))
    }
}

/// Only the session-isolation check. Use the same template, binary classification and
/// seat boundary as the wrapped runner. Runtime readiness and model choice remain separate.
pub(crate) fn admits_fresh_stand_in(invocation: &str, seated: bool, container_mode: bool) -> bool {
    use crate::execute_wrapped::{host_stand_in_admits, template_binary, uses_container_seat};
    use wicked_apps_core::spawn::SeatCli;

    if invocation.trim().is_empty() {
        return false;
    }
    uses_container_seat(seated, container_mode)
        || host_stand_in_admits(
            invocation,
            SeatCli::from_binary(&template_binary(invocation)),
        )
        .is_ok()
}

/// The preflight over `clis` (the launch roster) and the contract the engine resolved.
pub(crate) fn independence_preflight_in(
    clis: &[AgenticCli],
    host: &HostFacts<'_>,
    shape: &PreflightShape,
    contract: PreflightContract,
) -> anyhow::Result<IndependencePreflight> {
    let identity = crate::validator::seat_identity;
    // The PA the launcher chose, refused as the launch refuses it (`team_gate::pick_primary`).
    let chosen = match shape.primary.as_deref() {
        None => None,
        Some(key) => match clis.iter().find(|c| c.key == key) {
            Some(c) if c.seat_eligible_for_work => Some(c),
            Some(_) => anyhow::bail!(
                "primary seat `{key}` is a ballot-only seat (seat_eligible_for_work = false) and \
                 cannot run the path's work"
            ),
            None => anyhow::bail!(
                "primary seat `{key}` is not on the roster [{}]",
                clis.iter()
                    .map(|c| c.key.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        },
    };
    let records: Vec<AgenticCli> = clis.iter().chain(host.registry).cloned().collect();
    let bench = launch_bench(clis, shape.has_repository(), contract.contained);
    // A council call is not governed work: only the bench that holds for every call stops a voter
    // (`actor::council_roster`), as for a judge.
    let ungoverned = crate::domain::ungoverned_bench(&bench);
    let health = |c: &AgenticCli| c.health.as_ref().is_none_or(|h| h.usable);
    let can_work =
        |c: &AgenticCli| c.seat_eligible_for_work && !c.headless_invocation.trim().is_empty();
    let workers: Vec<&AgenticCli> = clis
        .iter()
        .filter(|c| health(c) && can_work(c) && !bench.iter().any(|b| b.cli == c.key))
        .collect();
    let voters: Vec<&AgenticCli> = clis
        .iter()
        .filter(|c| {
            health(c) && c.enabled_for_council && !ungoverned.iter().any(|b| b.cli == c.key)
        })
        .collect();
    let coverage = judge_coverage_in(
        clis,
        host.registry,
        shape.has_repository(),
        contract.contained,
        host.seen,
    );
    let council_size = match shape.council_size {
        Some(n) => wicked_council::pick::council_size_from(Some(&n.to_string())),
        None => wicked_council::pick::council_size(),
    };
    let parties = Named::new(
        crate::domain::normalize_exclude_seats(&shape.parties),
        &records,
    );
    let excluded = Named::new(
        crate::domain::normalize_exclude_seats(&shape.exclude_seats),
        &records,
    );
    let qe_admits = |c: &AgenticCli| {
        crate::distribute::qe_reviewer_admitted_against(
            host.skills,
            &c.key,
            Some(c.headless_invocation.clone()),
        )
    };
    // Filter only possible stand-ins. Real reviewers do not run on a stand-in template.
    let container = crate::container_floor::container_mode();
    let fresh = |c: &AgenticCli, seated| {
        !crate::distribute::agy_unproven(c)
            && admits_fresh_stand_in(&c.headless_invocation, seated, container)
    };
    let work_base = workers
        .iter()
        .find(|c| !contract.requires_other && fresh(c, contract.contained))
        .map(|c| c.key.clone());
    // Validator calls are engine-internal even when ordinary work is ungoverned.
    // This is an eligible candidate. Dispatch rechecks the unit's actual assigned base.
    let judge_base = workers
        .iter()
        .find(|c| !excluded.names(c) && fresh(c, true))
        .map(|c| c.key.clone());

    // (core#1847) Each role's real seats come from its gate's own admission function, called with
    // the launch's facts; the differences the launch cannot share with a gate are named in DES §8
    // (the C2 row): the per-unit report gatherers (no report exists at launch), the parties on the
    // QE reviewer, judge, rule judge and councils (DES §3.8: a party never decides; the gates take
    // them in C3c), and a seat's observed providers, read through the host seam.
    let party_keys = crate::domain::normalize_exclude_seats(&shape.parties);
    let exclude_keys = crate::domain::normalize_exclude_seats(&shape.exclude_seats);
    let qe_base = workers
        .iter()
        .find(|c| {
            !contract.requires_other
                && !crate::qe_acceptance::review::qe_seat_excluded(&c.key, &exclude_keys)
                && qe_admits(c)
                && fresh(c, contract.contained)
        })
        .map(|c| c.key.clone());
    let owned = |cs: &[&AgenticCli]| cs.iter().map(|c| (*c).clone()).collect::<Vec<AgenticCli>>();
    // One voter per identity: a council resolves a seat by its CLI's record.
    let one_per_identity = |seats: &mut dyn Iterator<Item = &AgenticCli>| -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        seats
            .filter(|c| {
                let id = identity(c);
                let fresh = !ids.contains(&id);
                if fresh {
                    ids.push(id);
                }
                fresh
            })
            .map(|c| c.key.clone())
            .collect()
    };

    // The roles for one author: `None` for the author means no seat can author at all.
    let roles_for = |author: Option<&AgenticCli>| -> Vec<RolePreflight> {
        let author_seen = author.and_then(|a| (host.seen)(&a.key)).unwrap_or_default();
        let shares_author = |c: &AgenticCli| {
            (host.seen)(&c.key).is_some_and(|ps| ps.iter().any(|p| author_seen.contains(p)))
        };
        let author_keys: Vec<String> = author.map(|a| a.key.clone()).into_iter().collect();
        let author_bins: Option<Vec<String>> = author.map(crate::cli_runner::record_identities);
        // A second login can fill an ordinary review. The new compulsory prose
        // reviewer cannot use same_cli_instance at distribution.
        let prose_review = contract.planless && contract.requires_other;
        let evaluators: Vec<&AgenticCli> = workers
            .iter()
            .copied()
            .filter(|c| {
                if contract.registered_report
                    && !author.is_some_and(|a| crate::assurance::review::report_reviewer(a, c))
                {
                    return false;
                }
                crate::distribute::evaluator_seat_admitted(
                    &c.key,
                    &|k| {
                        author_keys.iter().any(|a| {
                            a == k
                                || (prose_review
                                    && crate::distribute::model_of(a)
                                        == crate::distribute::model_of(k))
                        })
                    },
                    &party_keys,
                    &records,
                )
            })
            .collect();
        let keys = |cs: &[&AgenticCli]| cs.iter().map(|c| c.key.clone()).collect::<Vec<_>>();
        let judges: Vec<String> = author
            .and_then(|a| coverage.authors.iter().find(|x| x.seat == a.key))
            .map(|a| {
                a.judges
                    .iter()
                    .filter(|j| {
                        j.seen_sharing.is_none()
                            && !parties.names_key(&j.seat, &records)
                            && !excluded.names_key(&j.seat, &records)
                    })
                    .map(|j| j.seat.clone())
                    .collect()
            })
            .unwrap_or_default();
        // The QE reviewer (`qe_acceptance::review::candidates`): not launch-excluded by key or
        // CLI, admitted by the QE skill's routing, not the author by key, credential or CLI (so a
        // second instance of the author's CLI is NOT a real QE reviewer), not seen calling the
        // author's provider.
        let qe_reviewers: Vec<&AgenticCli> = workers
            .iter()
            .copied()
            .filter(|c| {
                let seen = (host.seen)(&c.key).unwrap_or_default();
                !parties.names(c)
                    && !crate::qe_acceptance::review::qe_seat_excluded(&c.key, &exclude_keys)
                    && qe_admits(c)
                    && !crate::qe_acceptance::review::qe_seat_authored(
                        &c.key,
                        Some(&seen),
                        &author_keys,
                        &author_seen,
                    )
            })
            .collect();
        // A team council excludes the creator and the party raising the issue.
        // This predicts the common two-party case. Any corroborators are known
        // and excluded at runtime (team::supervisor). A separate gate judge
        // does not become a party to a monitor finding by judging the work.
        let reviewer = if contract.evaluator {
            evaluators.first().map(|c| c.key.clone())
        } else {
            None
        };
        // On a planned repo-bound review, the gate excludes the evaluator's own
        // seat as well as the work's authors. Surface that shortage before launch.
        let judge_apart_from_reviewer = shape.has_repository()
            && contract.evaluator
            && contract.judge
            && !contract.planless
            && !contract.neutral_plan;
        let judges_before = judges.len();
        let judges: Vec<String> = match (&reviewer, judge_apart_from_reviewer) {
            (Some(r), true) => judges
                .into_iter()
                .filter(|j| {
                    use wicked_apps_core::spawn::seat_id::family;
                    family(j) != family(r)
                        && crate::validator::excluded_identity(j, &records)
                            != crate::validator::excluded_identity(r, &records)
                })
                .collect(),
            _ => judges,
        };
        let judge_lost_to_reviewer = judges_before > 0 && judges.is_empty();
        let mut seated: Vec<String> = author.map(|a| a.key.clone()).into_iter().collect();
        if let Some(r) = &reviewer {
            seated.push(r.clone());
        } else if contract.judge {
            seated.extend(judges.first().cloned());
        }
        // The team council (`team::supervisor::team_council_seats`, by key and identity) over the
        // voters, its parties the launch's plus the expected shape's.
        let mut team_parties = party_keys.clone();
        team_parties.extend(seated);
        let council: Vec<String> =
            crate::team::supervisor::team_council_seats(owned(&voters), &team_parties)
                .map(|seats| one_per_identity(&mut seats.iter()))
                .unwrap_or_default();
        let non_party_workers: Vec<String> = workers
            .iter()
            .filter(|c| !parties.names(c))
            .map(|c| c.key.clone())
            .collect();
        let mut roles = Vec::new();
        // (core#1954) `base` is the stand-in a role offers: `no_base` for a role no stand-in
        // fills today (a council, a rule council, a monitor seat).
        let no_base: Option<String> = None;
        let mut push = |role: &str,
                        needed: usize,
                        real: Vec<String>,
                        base: &Option<String>,
                        conditional: bool| {
            let short_by = needed.saturating_sub(real.len());
            let name = role.replace('_', " ");
            roles.push(RolePreflight {
                role: role.to_string(),
                needed,
                why: (short_by > 0).then(|| match real.len() {
                    0 if role == "judge" && !shape.has_repository() => {
                        "No independent judge is available. This job has no worktree, so it needs no worktree judge."
                            .to_string()
                    }
                    0 => {
                        format!("no signed-in helper that did not build the work can be the {name}")
                    }
                    n => format!("{n} of {needed} can be the {name}"),
                }),
                real,
                short_by,
                can_stand_in: base.is_some(),
                stand_in_from: base.as_ref().map(|cli| StandInFrom {
                    cli: cli.clone(),
                    models: vec![None],
                }),
                conditional,
            });
        };
        if contract.evaluator {
            push("evaluator", 1, keys(&evaluators), &work_base, false);
        }
        if contract.judge {
            // A pinned, default or report judge requires a worktree (cli_runner).
            // Keep the coverage diagnostic without blocking a job that cannot call it.
            push(
                "judge",
                1,
                judges,
                &judge_base,
                contract.planless || !shape.has_repository(),
            );
        }
        if contract.qe {
            push("qe_reviewer", 1, keys(&qe_reviewers), &qe_base, false);
        }
        if shape.has_repository() && contract.rules {
            // The rule judge (`cli_runner::rule_judge_seats`) over the work seats, the author its
            // creator; a party never judges (DES §3.8).
            let (rj, _) = crate::cli_runner::rule_judge_seats(
                &author_keys,
                author_bins.as_deref(),
                &author_seen,
                &exclude_keys,
                &[],
                &[],
                &owned(&workers),
                &records,
                false,
            );
            let rule_judges: Vec<String> = rj
                .into_iter()
                .filter(|k| !parties.names_key(k, &records))
                .collect();
            // The rule council (`cli_runner::rule_council_candidates`): its parties the author,
            // the rule judge and the reviewer (the rule judge when no reviewer sits), launch
            // exclusions by identity, no seat seen calling the author's provider; drawn from the
            // voters, never a party.
            let rule_judge_ids: Vec<String> = rule_judges
                .first()
                .and_then(|k| records.iter().find(|c| &c.key == k))
                .map(crate::cli_runner::record_identities)
                .unwrap_or_default();
            let rule_reviewer = reviewer.clone().or_else(|| rule_judges.first().cloned());
            // The reviewer's launch as the gate reads it (its unit's `assigned_invocation`): its
            // record's own template, so a launch-roster record is never looked up in the registry.
            let rule_reviewer_inv: Option<String> = rule_reviewer
                .as_deref()
                .and_then(|k| records.iter().find(|c| c.key == k))
                .map(|c| c.headless_invocation.clone());
            let rule_council: Vec<String> = crate::cli_runner::rule_council_candidates(
                &author_keys,
                author_bins.as_deref(),
                &author_seen,
                &exclude_keys,
                &[],
                &[],
                (rule_judges.first().map(String::as_str), &rule_judge_ids),
                (rule_reviewer.as_deref(), rule_reviewer_inv.as_deref()),
                None,
                &records,
                false,
            )
            .map(|seats| {
                let mut seen_keys: Vec<&str> = Vec::new();
                one_per_identity(&mut seats.iter().filter(|c| {
                    let fresh = !seen_keys.contains(&c.key.as_str());
                    seen_keys.push(c.key.as_str());
                    fresh
                        && voters.iter().any(|v| v.key == c.key)
                        && !parties.names(c)
                        && !shares_author(c)
                }))
            })
            .unwrap_or_default();
            // (core#1944) The rule check falls back to the run's judge offer, which
            // `standin::judge_offer` never mints on a reduced run (whatever its instruments).
            let rule_base = if shape.reduced_assurance {
                &no_base
            } else {
                &judge_base
            };
            push("rule_judge", 1, rule_judges, rule_base, true);
            push(
                "rule_council",
                crate::decision::RULE_COUNCIL_SIZE,
                rule_council,
                &no_base,
                true,
            );
        }
        if contract.team {
            push("council", council_size, council, &no_base, true);
            let target = usize::from(
                contract
                    .monitors
                    .unwrap_or_else(|| crate::team::supervisor::monitor_target(None, 0)),
            );
            // The worker pool (`distribute::pool_seating`): an instance distinct from the creator
            // and from the run's PA; never a party.
            let pa = chosen.map(|c| c.key.as_str());
            let monitors: Vec<String> = workers
                .iter()
                .filter(|c| {
                    author.is_some_and(|a| {
                        crate::distribute::monitor_seat_admitted(&c.key, &a.key, pa)
                    }) && !crate::distribute::is_party(&c.key, &party_keys, &records)
                })
                .map(|c| c.key.clone())
                .collect();
            if target > 0 {
                push("monitor", target, monitors, &no_base, true);
            }
        }
        if !parties.keys.is_empty() {
            push("party_excluded", 1, non_party_workers, &work_base, false);
        }
        // Say why, in words: the judge exists but is the reviewer (a third CLI is the fix).
        if judge_lost_to_reviewer {
            if let Some(j) = roles.iter_mut().find(|r| r.role == "judge") {
                j.why = Some(
                    "This job needs a third helper to judge the work independently of the builder and reviewer. Sign in to another CLI."
                        .to_string(),
                );
            }
        }
        roles
    };

    // The author: the launcher's PA, else every work seat (a random draw may meet any). Each role
    // reports its worst case over those authors.
    let candidates: Vec<Option<&AgenticCli>> = match chosen {
        Some(c) => vec![Some(c)],
        None if workers.is_empty() => vec![None],
        None => workers.iter().copied().map(Some).collect(),
    };
    let shapes: Vec<Vec<RolePreflight>> = candidates.into_iter().map(roles_for).collect();
    let roles: Vec<RolePreflight> = (0..shapes.first().map_or(0, Vec::len))
        .filter_map(|i| {
            shapes
                .iter()
                .filter_map(|s| s.get(i))
                .reduce(|worst, r| {
                    if r.short_by > worst.short_by {
                        r
                    } else {
                        worst
                    }
                })
                .cloned()
        })
        .collect();

    let signed_in: Vec<String> = workers.iter().map(|c| c.key.clone()).collect();
    let display = |key: &str| {
        records
            .iter()
            .find(|c| c.key == key || c.key == wicked_apps_core::spawn::seat_id::family(key))
            .map(|c| c.display_name.clone())
            .unwrap_or_else(|| key.to_string())
    };
    let identities: std::collections::BTreeSet<String> =
        workers.iter().map(|c| identity(c)).collect();
    let short = roles.iter().any(|r| r.short_by > 0);
    let reason_data = short.then(|| {
        // Crew checks this before offering a fresh session or honoring prior
        // consent. An unrelated judge or conditional shortage keeps its own path.
        if contract.requires_other
            && roles.iter().any(|r| {
                r.short_by > 0
                    && !r.conditional
                    && matches!(
                        r.role.as_str(),
                        "evaluator" | "qe_reviewer" | "party_excluded"
                    )
            })
        {
            ShortReason::ReviewRequired
        } else if identities.len() == 1 {
            ShortReason::OnlyOneHelper {
                cli: display(&signed_in[0]),
            }
        } else if !signed_in.is_empty() && workers.iter().all(|c| parties.names(c)) {
            ShortReason::AllParties {
                seats: signed_in.iter().map(|k| display(k)).collect(),
            }
        } else {
            let first = roles.iter().find(|r| r.short_by > 0).expect("short");
            ShortReason::HelpersShort {
                signed_in: signed_in.len(),
                need: first.needed,
                have: first.real.len(),
            }
        }
    });
    Ok(IndependencePreflight {
        short,
        primary: chosen.map(|c| c.key.clone()),
        reason: reason_data.as_ref().map(ShortReason::words),
        reason_data,
        signed_in,
        benched: coverage.benched.clone(),
        diversity: diversity(&workers, clis, host, &contract),
        judges: coverage.authors,
        roles,
    })
}

/// What one work seat reaches: the providers it was seen calling (`seen`), else its CLI as its
/// own provider (`reached`).
struct Reach<'a> {
    seat: &'a str,
    seen: Option<Vec<String>>,
    reached: Vec<String>,
}

/// (core#1721) How many independent providers the signed-in work seats reach, which of them were
/// seen calling one provider, and who could add one.
fn diversity(
    workers: &[&AgenticCli],
    clis: &[AgenticCli],
    host: &HostFacts<'_>,
    contract: &PreflightContract,
) -> Diversity {
    let identity = crate::validator::seat_identity;
    // What each seat reaches: the providers it was seen calling, else its CLI (never observed).
    let reach: Vec<Reach<'_>> = workers
        .iter()
        .map(|c| {
            let seen = (host.seen)(&c.key).filter(|p| !p.is_empty());
            let reached = seen
                .clone()
                .unwrap_or_else(|| vec![format!("cli:{}", identity(c))]);
            Reach {
                seat: c.key.as_str(),
                seen,
                reached,
            }
        })
        .collect();
    // Independent providers: seats picked in roster order, each sharing nothing with one picked
    // before it, so overlap never counts twice (`{X,Y}` and `{X,Y}` are one, not two).
    let mut taken: Vec<&String> = Vec::new();
    let mut independent = 0;
    for r in &reach {
        if !r.reached.iter().any(|p| taken.contains(&p)) {
            independent += 1;
            taken.extend(&r.reached);
        }
    }
    // Sharing: only what was observed, per provider, in roster order.
    let mut observed: Vec<&String> = Vec::new();
    for p in reach.iter().filter_map(|r| r.seen.as_ref()).flatten() {
        if !observed.contains(&p) {
            observed.push(p);
        }
    }
    let sharing: Vec<ProviderSharing> = observed
        .into_iter()
        .filter_map(|p| {
            let seats: Vec<String> = reach
                .iter()
                .filter(|r| r.seen.as_ref().is_some_and(|s| s.contains(p)))
                .map(|r| r.seat.to_string())
                .collect();
            (seats.len() > 1).then(|| ProviderSharing {
                seats,
                provider: p.clone(),
            })
        })
        .collect();
    let needed = if contract.evaluator || contract.judge || contract.qe {
        2
    } else {
        1
    };
    let needed_with_failover = needed + 1;
    let ids: Vec<String> = clis.iter().map(identity).collect();
    let outside_helper = host
        .registry
        .iter()
        .find(|r| {
            r.seat_eligible_for_work
                && !r.headless_invocation.trim().is_empty()
                && !ids.contains(&identity(r))
                && (host.seen)(&r.key).is_none_or(|ps| !ps.iter().any(|p| taken.contains(&p)))
        })
        .map(|r| r.display_name.clone());
    let note = (independent < needed_with_failover && !workers.is_empty()).then(|| {
        let mut note = String::new();
        for s in &sharing {
            note.push_str(&format!(
                "{} were seen calling {}, one provider. ",
                s.seats.join(" and "),
                s.provider
            ));
        }
        note.push_str(&format!(
            "This job has {independent} independent provider{}; its reviews need {needed}, plus 1 \
             to survive one failover.",
            if independent == 1 { "" } else { "s" }
        ));
        if let Some(h) = &outside_helper {
            note.push_str(&format!(" Signing in {h} could add another."));
        }
        note
    });
    Diversity {
        providers: independent,
        needed,
        needed_with_failover,
        sharing,
        outside_helper,
        note,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observed_provider::{record_receipt, take_receipts};

    fn seat(key: &str, invocation: &str) -> AgenticCli {
        use wicked_council::{Category, Confidence, InputMode};
        AgenticCli {
            key: key.into(),
            display_name: key.into(),
            binary: "unused".into(),
            headless_invocation: invocation.into(),
            category: Category::default(),
            input_mode: InputMode::default(),
            version_probe: vec![],
            trust_flags: vec![],
            alt_binaries: vec![],
            confidence: Confidence::default(),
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

    /// Runs `f` with the container floor pinned (the benches read the floor; other tests change it).
    fn on_container_floor<T>(f: impl FnOnce() -> T) -> T {
        on_floor("container", f)
    }

    fn on_floor<T>(floor: &str, f: impl FnOnce() -> T) -> T {
        let _env = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let prev = std::env::var_os(crate::container_floor::SEAT_FLOOR_ENV);
        std::env::set_var(crate::container_floor::SEAT_FLOOR_ENV, floor);
        let out = f();
        match prev {
            Some(v) => std::env::set_var(crate::container_floor::SEAT_FLOOR_ENV, v),
            None => std::env::remove_var(crate::container_floor::SEAT_FLOOR_ENV),
        }
        out
    }

    #[test]
    fn a_seat_seen_on_the_authors_provider_judges_last_and_flagged() {
        let clis = [
            seat("jcu1-claude", "claude -p {PROMPT}"),
            seat("jcu1-pi", "pi -p {PROMPT}"),
            seat("jcu1-codex", "codex -p {PROMPT}"),
        ];
        record_receipt("jcu1-claude", Some(vec!["api.anthropic.com:443".into()]));
        record_receipt("jcu1-pi", Some(vec!["api.anthropic.com:443".into()]));
        record_receipt("jcu1-codex", Some(vec!["chatgpt.com:443".into()]));
        let _ = take_receipts();
        let cov = on_container_floor(|| {
            judge_coverage_in(
                &clis,
                &clis,
                false,
                true,
                &crate::observed_provider::last_seen,
            )
        });
        assert!(cov.covered);
        let claude = &cov.authors[0];
        assert_eq!(claude.judges[0].seat, "jcu1-codex");
        assert_eq!(claude.judges[1].seat, "jcu1-pi");
        assert_eq!(
            claude.judges[1].seen_sharing.as_deref(),
            Some("api.anthropic.com:443")
        );
        assert_eq!(claude.sole_judge.as_deref(), Some("jcu1-codex"));
        assert!(
            cov.notes.iter().any(|n| {
                n.contains("jcu1-pi was seen calling api.anthropic.com:443")
                    && n.contains("only jcu1-codex can judge jcu1-claude's work")
            }),
            "{:?}",
            cov.notes
        );
    }

    #[test]
    fn coverage_names_when_every_judge_was_seen_sharing() {
        let clis = [
            seat("jcu3-author", "claude {PROMPT}"),
            seat("jcu3-judge", "pi {PROMPT}"),
        ];
        for cli in &clis {
            record_receipt(&cli.key, Some(vec!["coverage-shared:443".into()]));
        }
        take_receipts();
        let cov = on_container_floor(|| {
            judge_coverage_in(
                &clis,
                &clis,
                false,
                true,
                &crate::observed_provider::last_seen,
            )
        });
        assert_eq!(cov.authors[0].sole_judge, None);
        assert!(cov
            .notes
            .iter()
            .any(|n| { n.contains("no seat can judge jcu3-author's work independently") }));
    }

    #[test]
    fn a_launcher_benched_or_ballot_only_seat_neither_authors_nor_judges() {
        let mut clis = [
            seat("jcu2-claude", "claude -p {PROMPT}"),
            seat("jcu2-codex", "codex -p {PROMPT}"),
            seat("jcu2-pi", "pi -p {PROMPT}"),
        ];
        clis[1].health = Some(wicked_council::types::SeatHealth::unusable("signed out"));
        clis[2].seat_eligible_for_work = false;
        let registry = clis.clone();
        let cov = on_container_floor(|| {
            judge_coverage_in(
                &clis,
                &registry,
                false,
                true,
                &crate::observed_provider::last_seen,
            )
        });
        assert!(!cov.covered);
        assert_eq!(cov.authors.len(), 1);
        let reasons: Vec<&str> = cov.authors[0]
            .not_judges
            .iter()
            .map(|n| n.reason.as_str())
            .collect();
        assert_eq!(reasons, ["benched", "not_eligible"]);
        assert_eq!(cov.benched[0].detail.as_deref(), Some("signed out"));
    }

    // ── The preflight (DES-STANDIN-001 §3.9; T-R2, T-R3) ─────────────────────────────────────

    /// A seat as the launch receives it from crew: the engine's own registry record
    /// (`wicked_council::registry::builtin`, crates/wicked-council/src/registry.rs:164) passed through
    /// crew's `toEngineSeat` (wicked-crew packages/crew/src/core/engine-roster.ts:129-150), which
    /// keeps the record and adds `health: {usable: true}` for a signed-in seat (:140-141). Re-keyed
    /// with `tag` because the judge rotation reads the process-wide observed providers, which other
    /// tests record under the production keys (`claude`, `codex`, `pi`, `opencode`); every test here
    /// passes the same re-keyed records as the registry, so roster and registry agree as they do
    /// in production. The identity is the record's invocation, which the re-key keeps.
    fn roster_seat(tag: &str, key: &str) -> AgenticCli {
        let mut c = wicked_council::registry::builtin()
            .into_iter()
            .find(|c| c.key == key)
            .unwrap_or_else(|| panic!("no built-in seat `{key}`"));
        c.key = format!("{tag}-{key}");
        c.health = Some(wicked_council::types::SeatHealth {
            usable: true,
            reason: None,
        });
        c
    }

    fn never_seen(_: &str) -> Option<Vec<String>> {
        None
    }

    fn host<'a>(
        registry: &'a [AgenticCli],
        seen: &'a dyn Fn(&str) -> Option<Vec<String>>,
    ) -> HostFacts<'a> {
        HostFacts {
            registry,
            skills: None,
            seen,
        }
    }

    fn role<'a>(p: &'a IndependencePreflight, name: &str) -> &'a RolePreflight {
        p.roles
            .iter()
            .find(|r| r.role == name)
            .unwrap_or_else(|| panic!("no `{name}` role in {:?}", p.roles))
    }

    fn role_names(p: &IndependencePreflight) -> Vec<&str> {
        p.roles.iter().map(|r| r.role.as_str()).collect()
    }

    /// The contract a launch of `shape` resolves to through the launch's own code, over a store
    /// seeded as the daemon seeds it at boot (`preset::seed_builtins`, `actor.rs`), with one steering
    /// rule in force when `rule` (registered by the store writer the actor's
    /// `UpsertConformanceRule` uses, `wicked_governance::register_rule`).
    fn contract_for(shape: &PreflightShape, rule: bool) -> PreflightContract {
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        crate::preset::seed_builtins(&mut store, 10).unwrap();
        if rule {
            wicked_governance::register_rule(
                &mut store,
                &wicked_governance::ConformanceRule {
                    id: "R1".into(),
                    rule_type: wicked_governance::RuleType::Pattern,
                    statement: "every fix ships a test".into(),
                    severity: wicked_governance::ConfSeverity::Warn,
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let registry = crate::workflow::WorkflowRegistry::default();
        // The actor adds the host fact: a file-backed daemon's governed units are armed
        // (`in_process_governance`), so the launch's benches are the contained ones.
        PreflightContract {
            contained: true,
            ..preflight_contract(&store, &registry, shape).unwrap()
        }
    }

    fn bug_shape() -> PreflightShape {
        PreflightShape {
            workflow: Some("bug".into()),
            repo_bound: true,
            council_size: Some(3),
            ..PreflightShape::default()
        }
    }

    fn preflight(
        clis: &[AgenticCli],
        shape: &PreflightShape,
        contract: PreflightContract,
    ) -> IndependencePreflight {
        on_container_floor(|| {
            independence_preflight_in(clis, &host(clis, &never_seen), shape, contract).unwrap()
        })
    }

    #[test]
    fn registered_report_review_matches_preflight_and_distribution() {
        let mut db = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        crate::preset::seed_builtins(&mut db, 10).unwrap();
        let mut registry = crate::workflow::WorkflowRegistry::default();
        let def = crate::plan::report_fixture(true, None);
        registry.register(def.clone()).unwrap();
        let shape = PreflightShape {
            workflow: Some(def.id.clone()),
            ..Default::default()
        };
        let off = preflight_contract(&db, &registry, &shape).unwrap();
        assert!(!off.evaluator && !off.registered_report);
        crate::assurance::review_policy::set(&mut db, None, true, 0, "admin").unwrap();
        let on = preflight_contract(&db, &registry, &shape).unwrap();
        assert!(on.evaluator && on.registered_report && !on.judge && !on.team);
        let lead = seat("a", "node first.mjs {PROMPT}");
        let alias = seat("alias", "node first.mjs {PROMPT}");
        let login = seat("a#2", "node second.mjs {PROMPT}");
        let other = seat("b", "node second.mjs {PROMPT}");
        let mut session = crate::actor::sessions_detail_fold_tests::session("r");
        session.assurance = crate::assurance::RunAssurance::new(Some(&[]), false);
        session.assurance.review_minimum = crate::assurance::ReviewMinimum::OtherAgent;
        for seats in [
            vec![lead.clone()],
            vec![lead.clone(), alias.clone()],
            vec![lead.clone(), login],
        ] {
            let before = preflight(&seats, &shape, on);
            assert_eq!(before.reason_data, Some(ShortReason::ReviewRequired));
            assert!(!role(&before, "evaluator").can_stand_in);
            let mut units = crate::plan::plan_from_def(&def, "", "r");
            let err =
                crate::pipeline::prepare_report_review(&mut units, &session, &seats).unwrap_err();
            assert!(err.to_string().contains("REVIEW_REQUIRED"));
        }
        let seats = [lead, alias, other];
        assert!(!preflight(&seats, &shape, on).short);
        let mut units = crate::plan::plan_from_def(&def, "", "r");
        crate::pipeline::prepare_report_review(&mut units, &session, &seats).unwrap();
        let picks = crate::distribute::distribute_units_on_benched_bound(
            &units,
            &seats,
            "r",
            &[],
            &session.assurance,
            false,
        )
        .unwrap();
        assert_eq!(picks[1].assigned_cli, "a");
        assert_eq!(picks[2].assigned_cli, "b");
    }

    #[test]
    fn strict_review_classifies_composed_and_registered_steps_before_start() {
        let mut db = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        crate::preset::seed_builtins(&mut db, 10).unwrap();
        crate::assurance::review_policy::set(&mut db, None, true, 0, "admin").unwrap();
        let mut registry = crate::workflow::WorkflowRegistry::default();
        for (id, role) in [("inspect-fixture", "neutral"), ("learn-fixture", "creator")] {
            registry.register(serde_json::from_value(serde_json::json!({
                "id":id, "required_instruments":[],
                "phases":[{"id":"inspect","kind":"recon","role":role,"executes_code":false,"gate_type":"execution"}]
            })).unwrap()).unwrap();
        }
        for (id, review) in [
            ("onboarding", false),
            ("inspect-fixture", false),
            ("learn-fixture", true),
            ("sourced-report", true),
        ] {
            let shape = PreflightShape {
                workflow: Some(id.into()),
                repo_bound: true,
                ..Default::default()
            };
            let c = preflight_contract(&db, &registry, &shape).unwrap();
            assert!(c.requires_other);
            assert_eq!(c.evaluator, review, "{id}");
            if !review {
                assert!(!c.judge, "{id}");
            }
        }
    }

    #[test]
    fn strict_read_turn_preflight_keeps_one_helper_and_retains_review_for_outputs() {
        let mut db = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        crate::preset::seed_builtins(&mut db, 10).unwrap();
        let registry = crate::workflow::WorkflowRegistry::default();
        crate::assurance::review_policy::set(&mut db, None, true, 0, "admin").unwrap();
        let one = [roster_seat("read-turn", "claude")];
        for repo_bound in [true, false] {
            for (input, read) in [
                ("chat", true),
                ("analyze", true),
                (r#"{"steps":[{"catalog":"understand"}]}"#, true),
                (
                    r#"{"steps":[{"catalog":"understand","answer_only":true}]}"#,
                    true,
                ),
                (
                    r#"{"steps":[{"catalog":"understand","executes_code":true}]}"#,
                    false,
                ),
                (
                    r#"{"steps":[{"catalog":"understand"},{"catalog":"understand"}]}"#,
                    false,
                ),
                (r#"{"steps":[{"catalog":"produce"}]}"#, false),
            ] {
                let custom = input.starts_with('{');
                let shape = PreflightShape {
                    repo_bound,
                    workflow: (!custom).then(|| input.into()),
                    plan_json: custom.then(|| input.into()),
                    ..Default::default()
                };
                let contract = PreflightContract {
                    contained: true,
                    ..preflight_contract(&db, &registry, &shape).unwrap()
                };
                assert!(contract.requires_other);
                assert_eq!(contract.evaluator, !read, "{input}");
                let p = preflight(&one, &shape, contract);
                if read {
                    assert!(
                        p.roles.iter().all(|r| r.conditional || r.short_by == 0),
                        "{input}: {:?}",
                        p.roles
                    );
                } else {
                    assert_eq!(p.reason_data, Some(ShortReason::ReviewRequired), "{input}");
                }
            }
        }
    }

    #[test]
    fn strict_prose_requires_another_helper_and_keeps_the_judge_conditional() {
        let mut db = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let registry = crate::workflow::WorkflowRegistry::default();
        let shape = PreflightShape {
            repo_bound: true,
            ..Default::default()
        };
        assert!(
            !preflight_contract(&db, &registry, &shape)
                .unwrap()
                .evaluator
        );
        crate::assurance::review_policy::set(&mut db, None, true, 0, "admin").unwrap();
        let contract = PreflightContract {
            contained: true,
            ..preflight_contract(&db, &registry, &shape).unwrap()
        };
        assert!(contract.planless && contract.evaluator && !contract.team);
        let first = roster_seat("strict-prose", "claude");
        let mut second_login = first.clone();
        second_login.key.push_str("#2");
        let same = [first.clone(), second_login];
        for seats in [&same[..1], &same[..]] {
            let p = preflight(seats, &shape, contract);
            assert_eq!(role(&p, "evaluator").short_by, 1);
            assert!(!role(&p, "evaluator").can_stand_in);
            assert_eq!(p.reason_data, Some(ShortReason::ReviewRequired));
        }
        let two = [first, roster_seat("strict-prose", "codex")];
        let ready = preflight(&two, &shape, contract);
        assert_eq!(role(&ready, "evaluator").short_by, 0);
        assert!(role(&ready, "judge").conditional);
        let reduced = PreflightShape {
            reduced_assurance: true,
            ..shape
        };
        assert!(
            preflight_contract(&db, &registry, &reduced)
                .unwrap()
                .evaluator
        );
    }

    #[test]
    fn minimum_schedules_a_real_reviewer_on_reduced_work_only() {
        let mut db = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        crate::preset::seed_builtins(&mut db, 10).unwrap();
        let registry = crate::workflow::WorkflowRegistry::default();
        let shape = PreflightShape {
            reduced_assurance: true,
            plan_json: Some(r#"{"steps":[{"catalog":"produce"}]}"#.into()),
            ..Default::default()
        };
        assert!(
            !preflight_contract(&db, &registry, &shape)
                .unwrap()
                .evaluator
        );
        crate::assurance::review_policy::set(&mut db, None, true, 0, "admin").unwrap();
        let contract = preflight_contract(&db, &registry, &shape).unwrap();
        assert!(contract.evaluator && contract.requires_other);
        let one = [seat("alias", "copilot -p {PROMPT}")];
        let p = preflight(
            &one,
            &shape,
            PreflightContract {
                contained: true,
                ..contract
            },
        );
        assert_eq!(role(&p, "evaluator").short_by, 1);
        assert!(!role(&p, "evaluator").can_stand_in);
        assert_eq!(
            serde_json::to_value(&p).unwrap()["reasonData"],
            serde_json::json!({"kind": "review_required"})
        );
        let read = PreflightShape {
            plan_json: Some(r#"{"steps":[{"catalog":"understand"}]}"#.into()),
            ..shape
        };
        assert!(!preflight_contract(&db, &registry, &read).unwrap().evaluator);
        let solo = PreflightShape {
            workflow: Some(crate::apps::APPS_TURN_SOLO.into()),
            reduced_assurance: true,
            ..Default::default()
        };
        assert!(!preflight_contract(&db, &registry, &solo).unwrap().evaluator);
    }

    #[test]
    fn a_second_project_on_the_repo_can_require_a_real_reviewer() {
        use crate::project::{attach_member, create_project, MemberSpec};
        let mut db = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let registry = crate::workflow::WorkflowRegistry::default();
        let launch = create_project(&mut db, "launch", None, 1).unwrap();
        let scoped = create_project(&mut db, "scoped", None, 2).unwrap();
        attach_member(
            &mut db,
            MemberSpec {
                project_id: scoped.id.clone(),
                member_kind: "crew.repo".into(),
                member_ref: "repo".into(),
                meta: None,
                attached_by: "test".into(),
            },
            3,
        )
        .unwrap();
        crate::assurance::review_policy::set(&mut db, Some(&scoped.id), true, 0, "admin").unwrap();
        let shape = PreflightShape {
            project_id: Some(launch.id),
            repo_ref: Some("repo".into()),
            plan_json: Some(r#"{"steps":[{"catalog":"produce"}]}"#.into()),
            reduced_assurance: true,
            ..Default::default()
        };
        let contract = PreflightContract {
            contained: true,
            ..preflight_contract(&db, &registry, &shape).unwrap()
        };
        let clis = [roster_seat("g1", "claude"), roster_seat("g1", "codex")];
        let one = preflight(&clis[..1], &shape, contract);
        assert!(one.short && !role(&one, "evaluator").can_stand_in);
        assert_eq!(one.reason_data, Some(ShortReason::ReviewRequired));
        let two = preflight(&clis, &shape, contract);
        assert_eq!(role(&two, "evaluator").short_by, 0);
        assert_ne!(two.reason_data, Some(ShortReason::ReviewRequired));
    }

    #[test]
    fn only_a_missing_required_reviewer_uses_the_review_refusal() {
        let one = [roster_seat("g1-roles", "claude")];
        let mut shape = PreflightShape::default();
        let mut contract = PreflightContract {
            judge: true,
            requires_other: true,
            contained: true,
            ..Default::default()
        };
        let judge = preflight(&one, &shape, contract);
        assert!(judge.short && role(&judge, "judge").conditional);
        assert_ne!(judge.reason_data, Some(ShortReason::ReviewRequired));
        shape.repo_bound = true;
        let bound = preflight(&one, &shape, contract);
        assert!(bound.short && !role(&bound, "judge").conditional);
        assert_ne!(bound.reason_data, Some(ShortReason::ReviewRequired));
        contract.qe = true;
        assert_eq!(
            preflight(&one, &shape, contract).reason_data,
            Some(ShortReason::ReviewRequired)
        );
        contract.qe = false;
        shape.parties = vec![one[0].key.clone()];
        assert_eq!(
            preflight(&one, &shape, contract).reason_data,
            Some(ShortReason::ReviewRequired)
        );
    }

    #[test]
    fn fresh_stand_in_checks_the_template_and_actual_seat_boundary() {
        for (template, host_ok) in [
            ("claude -p {PROMPT}", true),
            ("codex exec {PROMPT}", true),
            ("pi -p {PROMPT}", true),
            ("claude --continue {PROMPT}", false),
            ("codex {PROMPT}", false),
            ("codex exec resume {PROMPT}", false),
            ("copilot -p {PROMPT}", false),
            ("opencode run {PROMPT}", false),
        ] {
            assert_eq!(admits_fresh_stand_in(template, true, false), host_ok);
            assert_eq!(admits_fresh_stand_in(template, false, true), host_ok);
            assert!(admits_fresh_stand_in(template, true, true));
        }
        assert!(!admits_fresh_stand_in("", true, true));
    }

    #[test]
    fn preflight_reports_only_fresh_fallbacks_and_keeps_real_seats() {
        let one = [seat("alias", "copilot -p {PROMPT}")];
        let shape = PreflightShape::default();
        let contract = PreflightContract {
            evaluator: true,
            judge: true,
            qe: true,
            ..Default::default()
        };
        let on_host = |clis: &[AgenticCli], shape: &PreflightShape| {
            on_floor("host", || {
                independence_preflight_in(clis, &host(clis, &never_seen), shape, contract).unwrap()
            })
        };
        let unavailable = on_host(&one, &shape);
        let internal_only = preflight(&one, &shape, contract);
        let contained = preflight(
            &one,
            &shape,
            PreflightContract {
                contained: true,
                ..contract
            },
        );
        for name in ["evaluator", "judge", "qe_reviewer"] {
            let r = role(&unavailable, name);
            assert_eq!(r.short_by, 1);
            assert!(!r.can_stand_in && r.stand_in_from.is_none());
            assert_eq!(role(&internal_only, name).can_stand_in, name == "judge");
            assert!(role(&contained, name).can_stand_in);
        }
        let pair = [one[0].clone(), seat("second", "claude -p {PROMPT}")];
        let shape = PreflightShape {
            primary: Some("alias".into()),
            ..shape
        };
        let picks = on_host(&pair, &shape);
        for name in ["evaluator", "judge", "qe_reviewer"] {
            let candidate = role(&picks, name).stand_in_from.as_ref().unwrap();
            assert_eq!(candidate.cli, "second");
        }
        assert_eq!(picks.primary.as_deref(), Some("alias"));
        let fixed = PreflightShape {
            exclude_seats: vec!["second".into()],
            ..shape
        };
        let selected = on_host(&pair, &fixed);
        assert_eq!(role(&selected, "evaluator").real, ["second"]);
        assert!(!role(&selected, "judge").can_stand_in);
        assert!(!role(&selected, "qe_reviewer").can_stand_in);
    }

    /// T-R2 (red: no API on main). One signed-in CLI, a repo-bound bug fix with a rule in force:
    /// every independent role is short, the rule council needs 3 if a rule is disputed, and the
    /// reason names the helper.
    #[test]
    fn t_r2_one_signed_in_cli_is_short_for_every_independent_role() {
        let shape = bug_shape();
        let contract = contract_for(&shape, true);
        assert_eq!(
            contract,
            PreflightContract {
                evaluator: true,
                requires_other: false,
                judge: true,
                qe: true,
                team: true,
                rules: true,
                contained: true,
                planless: false,
                registered_report: false,
                neutral_plan: false,
                monitors: None,
            },
            "a bug launch is a team run under the full contract, its score pending the PA's scope"
        );
        let clis = [roster_seat("tr2", "claude")];
        let p = preflight(&clis, &shape, contract);
        assert!(p.short);
        assert_eq!(p.primary, None, "the launch draws its PA");
        for name in ["evaluator", "judge", "qe_reviewer"] {
            let r = role(&p, name);
            assert_eq!(
                (r.needed, r.short_by, r.conditional),
                (1, 1, false),
                "{name}"
            );
            assert!(r.real.is_empty(), "{name}: {:?}", r.real);
            assert_eq!(
                r.stand_in_from,
                Some(StandInFrom {
                    cli: "tr2-claude".into(),
                    models: vec![None]
                }),
                "{name}"
            );
        }
        let rule_council = role(&p, "rule_council");
        assert_eq!(
            (
                rule_council.needed,
                rule_council.short_by,
                rule_council.conditional
            ),
            (3, 3, true)
        );
        assert!(role(&p, "rule_judge").conditional);
        assert_eq!(role(&p, "council").short_by, 3);
        assert_eq!(
            p.reason.as_deref(),
            Some("only Claude Code was available for this part of the job")
        );
        assert_eq!(
            p.reason_data,
            Some(ShortReason::OnlyOneHelper {
                cli: "Claude Code".into()
            })
        );
        assert_eq!(p.signed_in, ["tr2-claude"]);
        let wire = serde_json::to_value(&p).unwrap();
        assert_eq!(
            wire["roles"][0]["shortBy"], 1,
            "camelCase on the wire: {wire}"
        );
        assert_eq!(wire["reasonData"]["kind"], "only_one_helper");
        assert!(wire["primary"].is_null(), "null, never absent: {wire}");
    }

    /// No rule in force: the rule roles are not asked about (`cli_runner.rs`: an empty rule set
    /// checks nothing).
    #[test]
    fn no_rule_in_force_needs_no_rule_judge_or_rule_council() {
        let shape = bug_shape();
        let contract = contract_for(&shape, false);
        assert!(!contract.rules);
        let p = preflight(&[roster_seat("tnr", "claude")], &shape, contract);
        assert_eq!(
            role_names(&p),
            ["evaluator", "judge", "qe_reviewer", "council", "monitor"]
        );
    }

    #[test]
    fn unbound_registered_review_needs_an_evaluator_but_no_worktree_judge() {
        use crate::domain::StageKind;
        use crate::workflow::{PhaseDef, PhaseRole, WorkflowDef, WorkflowRegistry};

        let db = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let mut registry = WorkflowRegistry::default();
        let mut check = PhaseDef::new("review", StageKind::Review);
        check.role = PhaseRole::Evaluator;
        check.depends_on = vec!["build".into()];
        registry
            .register(WorkflowDef {
                id: "check-draft".into(),
                phases: vec![PhaseDef::new("build", StageKind::Build), check],
                base_skill_ref: None,
                required_instruments: None,
            })
            .unwrap();
        let shape = PreflightShape {
            workflow: Some("check-draft".into()),
            ..Default::default()
        };
        // Two distinct seats use the same runtime. One can evaluate the other;
        // neither is a distinct judge or an admissible host stand-in.
        let seats = [
            seat("alpha", "node helper.mjs {PROMPT}"),
            seat("beta", "node helper.mjs {PROMPT}"),
        ];
        let inspect = |shape: &PreflightShape, seats: &[AgenticCli]| {
            let contract = preflight_contract(&db, &registry, shape).unwrap();
            on_floor("host", || {
                independence_preflight_in(seats, &host(seats, &never_seen), shape, contract)
                    .unwrap()
            })
        };
        let unbound = inspect(&shape, &seats);
        assert_eq!(role_names(&unbound), ["evaluator", "judge"]);
        assert_eq!(role(&unbound, "evaluator").short_by, 0);
        let judge = role(&unbound, "judge");
        assert_eq!(judge.short_by, 1);
        assert!(judge.conditional && !judge.can_stand_in);
        assert!(judge.why.as_deref().unwrap().contains("no worktree"));
        assert!(unbound
            .roles
            .iter()
            .all(|r| r.conditional || r.short_by == 0));
        assert_eq!(unbound.judges.len(), 2);
        assert!(unbound.judges.iter().all(|row| row.judges.is_empty()));

        let only = [seat("open", "opencode run {PROMPT}")];
        let still_short = inspect(&shape, &only);
        let evaluator = role(&still_short, "evaluator");
        assert_eq!(evaluator.short_by, 1);
        assert!(!evaluator.conditional && !evaluator.can_stand_in);

        for (repo_bound, repo_ref) in [(true, None), (false, Some("r")), (true, Some("r"))] {
            let bound = PreflightShape {
                repo_bound,
                repo_ref: repo_ref.map(str::to_owned),
                ..shape.clone()
            };
            let p = inspect(&bound, &seats);
            let judge = role(&p, "judge");
            assert_eq!(judge.short_by, 1);
            assert!(!judge.conditional && !judge.can_stand_in);
            assert!(!judge.why.as_deref().unwrap().contains("no worktree"));
            assert_eq!(role(&p, "evaluator").short_by, 0);
        }
    }

    /// core#1954 (1): a launch with no plan and no workflow plans ONE prose unit
    /// (`plan::plan_units`) with no review step, so no evaluator is seated; its default floor
    /// convenes a judge only when the unit changes the worktree tree, so the judge is conditional.
    #[test]
    fn a_planless_launch_has_no_reviewer_and_a_conditional_judge() {
        let shape = PreflightShape {
            repo_bound: true,
            ..PreflightShape::default()
        };
        let contract = contract_for(&shape, false);
        assert!(!contract.team, "no plan, no preset: not a team run");
        let p = preflight(&[roster_seat("t1954p", "claude")], &shape, contract);
        assert_eq!(
            role_names(&p),
            ["judge"],
            "a planless launch has no review step"
        );
        let judge = role(&p, "judge");
        assert!(
            judge.conditional,
            "the planless unit seats a judge only when it changes code"
        );
        assert_eq!((judge.needed, judge.short_by), (1, 1));
        assert!(
            judge.can_stand_in,
            "the judge's stand-in hold still applies"
        );
    }

    /// core#1954 (2): the monitor row is sized from the plan's score as the launch scores it
    /// (`review_scale::floor_for` over `plan_gate::intent_score_for_run`, then `monitor_target`
    /// with the plan's own ask), not the top band. A docs-only build lands in the lowest band: no
    /// monitors unless the plan asks for one.
    #[test]
    fn the_monitor_row_is_sized_from_the_plans_score() {
        let clis = [roster_seat("t1954m", "claude")];
        let docs = |asked: &str| PreflightShape {
            plan_json: Some(format!(
                r#"{{"steps":[{{"catalog":"build"}}],"touch":["docs/a.md"]{asked}}}"#
            )),
            repo_bound: true,
            council_size: Some(3),
            ..PreflightShape::default()
        };
        let quiet = docs("");
        let p = preflight(&clis, &quiet, contract_for(&quiet, false));
        assert!(
            !role_names(&p).contains(&"monitor"),
            "a lowest-band plan seats no monitor: {:?}",
            p.roles
        );
        let asked = docs(r#","monitors":{"asked":1}"#);
        let p = preflight(&clis, &asked, contract_for(&asked, false));
        assert_eq!(role(&p, "monitor").needed, 1, "the plan's ask raises it");
        // A code touch set with no graph to read scores fail-closed: the top band, never fewer.
        let code = PreflightShape {
            plan_json: Some(r#"{"steps":[{"catalog":"build"}],"touch":["src/lib.rs"]}"#.into()),
            ..quiet.clone()
        };
        let p = preflight(&clis, &code, contract_for(&code, false));
        assert_eq!(
            role(&p, "monitor").needed,
            usize::from(crate::team::supervisor::MAX_MONITORS)
        );
        // A preset's score waits for the PA's scope step: the row keeps the most it can set.
        let bug = bug_shape();
        let p = preflight(&clis, &bug, contract_for(&bug, false));
        assert_eq!(
            role(&p, "monitor").needed,
            usize::from(crate::team::supervisor::MAX_MONITORS)
        );
    }

    /// core#1954 (3): a stand-in fills the evaluator, the judge, the QE reviewer, a party's place
    /// and (core#1944) the rule judge through the run's judge offer. No stand-in sits on a council,
    /// a rule council or a monitor seat, so those rows offer none.
    #[test]
    fn only_roles_a_stand_in_fills_offer_one() {
        let shape = bug_shape();
        let p = preflight(
            &[roster_seat("t1954s", "claude")],
            &shape,
            contract_for(&shape, true),
        );
        for name in ["evaluator", "judge", "qe_reviewer", "rule_judge"] {
            assert!(role(&p, name).can_stand_in, "{name}");
        }
        for name in ["council", "rule_council", "monitor"] {
            let r = role(&p, name);
            assert!(!r.can_stand_in, "{name}");
            assert_eq!(r.stand_in_from, None, "{name}");
        }
        // The rule check's stand-in is the run's judge offer (`standin::judge_offer`): minted on a
        // full run whatever its instruments, never on a reduced one.
        let no_judge = PreflightContract {
            rules: true,
            contained: true,
            ..PreflightContract::default()
        };
        let p = preflight(&[roster_seat("t1954s", "claude")], &shape, no_judge);
        assert!(
            role(&p, "rule_judge").can_stand_in,
            "a full run without the judge instrument still mints the offer"
        );
        let reduced = PreflightShape {
            reduced_assurance: true,
            ..bug_shape()
        };
        let contract = contract_for(&reduced, true);
        assert!(contract.rules && !contract.judge, "{contract:?}");
        let p = preflight(&[roster_seat("t1954s", "claude")], &reduced, contract);
        assert!(
            !role(&p, "rule_judge").can_stand_in,
            "a reduced run mints none"
        );
    }

    /// DES §2.2: two CLIs. On the expected shape Codex reviews and judges Claude Code's work, so
    /// those roles are real; a council has no non-party voter and the monitors want more seats.
    #[test]
    fn two_clis_are_real_for_review_and_short_for_a_council_and_monitors() {
        let clis = [roster_seat("tr22", "claude"), roster_seat("tr22", "codex")];
        let shape = PreflightShape {
            primary: Some("tr22-claude".into()),
            ..bug_shape()
        };
        let p = preflight(&clis, &shape, contract_for(&shape, true));
        assert_eq!(p.primary.as_deref(), Some("tr22-claude"));
        assert_eq!(
            role_names(&p),
            [
                "evaluator",
                "judge",
                "qe_reviewer",
                "rule_judge",
                "rule_council",
                "council",
                "monitor"
            ]
        );
        for name in ["evaluator", "qe_reviewer", "rule_judge"] {
            let r = role(&p, name);
            assert_eq!(r.real, ["tr22-codex"], "{name}");
            assert_eq!((r.short_by, r.why.as_deref()), (0, None), "{name}");
        }
        // (judge starvation) On a bound plan the first reviewer does not also judge: the gate's
        // judge excludes the evaluator unit's own seat, so Codex reviews and NO one judges.
        let judge = role(&p, "judge");
        assert!(judge.real.is_empty(), "{:?}", judge.real);
        assert_eq!((judge.short_by, judge.conditional), (1, false));
        assert!(judge.can_stand_in, "the stand-in choice card is offered");
        for name in ["council", "rule_council"] {
            let r = role(&p, name);
            assert!(r.real.is_empty() && r.conditional, "{name}");
            assert_eq!(r.short_by, 3, "{name}");
        }
        let target = usize::from(crate::team::supervisor::monitor_target(None, 0));
        let monitor = role(&p, "monitor");
        assert_eq!(monitor.real, ["tr22-codex"]);
        assert_eq!(monitor.short_by, target - 1);
        // The first short role in order is now the judge (need 1), not the council (need 3).
        assert_eq!(
            p.reason_data,
            Some(ShortReason::HelpersShort {
                signed_in: 2,
                need: 1,
                have: 0
            })
        );
    }

    /// The four shapes whose evaluator unit takes a judge (bug, feature, write-tests, plan-tests):
    /// two DIFFERENT CLIs are short of a judge at launch, three are not, a second instance of a CLI
    /// is not a third one, an unbound launch needs no judge, and a launch with no judge, no
    /// evaluator, reduced assurance or a planless prose unit is unchanged.
    #[test]
    fn bound_neutral_plans_do_not_need_a_third_seat() {
        let two = [roster_seat("jsa", "claude"), roster_seat("jsa", "codex")];
        for workflow in [
            "domain-extraction",
            "analyze",
            "infrastructure",
            "workflow-author",
        ] {
            let shape = PreflightShape {
                workflow: Some(workflow.into()),
                primary: Some("jsa-claude".into()),
                repo_bound: true,
                council_size: Some(3),
                ..PreflightShape::default()
            };
            let contract = contract_for(&shape, false);
            assert!(
                contract.team && contract.judge && contract.evaluator,
                "{workflow}"
            );
            assert!(contract.neutral_plan, "{workflow}");
            let p = preflight(&two, &shape, contract);
            // A conditional council can still be short. Crew asks to supply
            // stand-ins only when an unconditional role is short.
            assert!(
                p.roles.iter().all(|r| r.conditional || r.short_by == 0),
                "{workflow}: {:?}",
                p.roles
            );
            assert_eq!(role(&p, "judge").short_by, 0, "{workflow}");
        }
    }

    #[test]
    fn a_bound_plan_needs_a_judge_distinct_from_author_and_reviewer() {
        let shapes = [
            "bug",
            "feature",
            "qe-author-tests",
            "test-plan",
            "sourced-report",
        ];
        let bound = |wf: &str| PreflightShape {
            workflow: Some(wf.into()),
            primary: Some("jsa-claude".into()),
            repo_bound: true,
            council_size: Some(3),
            ..PreflightShape::default()
        };
        let two = [roster_seat("jsa", "claude"), roster_seat("jsa", "codex")];
        let three = [
            roster_seat("jsa", "claude"),
            roster_seat("jsa", "codex"),
            roster_seat("jsa", "opencode"),
        ];
        let mut second_codex = roster_seat("jsa", "codex");
        second_codex.key = "jsa-codex#2".into();
        let repeated = [
            roster_seat("jsa", "claude"),
            roster_seat("jsa", "codex"),
            second_codex,
        ];
        for wf in shapes {
            let shape = bound(wf);
            let contract = contract_for(&shape, false);
            assert!(contract.evaluator && contract.judge, "{wf}");
            // 2 different CLIs: judge short, reported through the ordinary short/stand-in channel.
            let p = preflight(&two, &shape, contract);
            let j = role(&p, "judge");
            assert_eq!((j.real.len(), j.short_by), (0, 1), "{wf}: {:?}", p.roles);
            assert!(p.short && j.can_stand_in, "{wf}");
            assert!(j.why.as_deref().unwrap().contains("third helper"), "{wf}");
            assert_eq!(role(&p, "evaluator").short_by, 0, "{wf}");
            // 3 different CLIs: a judge exists and it is not the reviewer.
            let p = preflight(&three, &shape, contract);
            let j = role(&p, "judge");
            assert_eq!(j.short_by, 0, "{wf}");
            assert_eq!(j.real, ["jsa-opencode"], "{wf}");
            // claude + codex + a second codex = 2 distinct CLIs: still short.
            let p = preflight(&repeated, &shape, contract);
            assert_eq!(
                role(&p, "judge").short_by,
                1,
                "{wf}: {:?}",
                role(&p, "judge")
            );
            // Unbound: no judge is required of the review, so today's answer stands.
            let unbound = PreflightShape {
                repo_bound: false,
                ..shape.clone()
            };
            let p = preflight(&two, &unbound, contract_for(&unbound, false));
            assert_eq!(role(&p, "judge").short_by, 0, "{wf} unbound");
            // Reduced assurance: the judge is waived, the role is not asked.
            let reduced = PreflightShape {
                reduced_assurance: true,
                ..shape.clone()
            };
            let rc = contract_for(&reduced, false);
            assert!(!rc.judge, "{wf}");
            assert!(
                !role_names(&preflight(&two, &reduced, rc)).contains(&"judge"),
                "{wf}"
            );
        }
        // No evaluator: the first-reviewer expectation is unchanged (a judge may be the only seat).
        let shape = bound("bug");
        let no_evaluator = PreflightContract {
            evaluator: false,
            ..contract_for(&shape, false)
        };
        let p = preflight(&two, &shape, no_evaluator);
        assert_eq!(role(&p, "judge").real, ["jsa-codex"]);
        // No judge: no judge role at all.
        let no_judge = PreflightContract {
            judge: false,
            ..contract_for(&shape, false)
        };
        assert!(!role_names(&preflight(&two, &shape, no_judge)).contains(&"judge"));
        // Planless: still a conditional judge with today's answer (no review step seats a reviewer).
        let planless = PreflightShape {
            repo_bound: true,
            ..PreflightShape::default()
        };
        let p = preflight(&two, &planless, contract_for(&planless, false));
        assert_eq!(role(&p, "judge").real, ["jsa-codex"]);
        // One CLI: short for every role today and still (OnlyOneHelper), unchanged.
        let p = preflight(&two[..1], &shape, contract_for(&shape, false));
        assert_eq!(
            p.reason_data,
            Some(ShortReason::OnlyOneHelper {
                cli: "Claude Code".into()
            })
        );
        // The caller's consent is not read here: the preflight only reports; crew's
        // `preflightRefusal` offers the stand-in choice when there is none (unchanged).
        assert!(preflight(&two, &shape, contract_for(&shape, false)).short);
    }

    /// core#1847: a `claude` + `claude#2` roster has a real evaluator (the second instance, as
    /// the evaluator gate seats it) and a short judge (the judge excludes the author's binary),
    /// and its QE reviewer is short too (the QE gate fences the author's whole CLI).
    #[test]
    fn a_second_instance_is_a_real_evaluator_and_no_judge() {
        let mut second = roster_seat("i2", "claude");
        second.key = "i2-claude#2".into();
        let clis = [roster_seat("i2", "claude"), second];
        let shape = PreflightShape {
            primary: Some("i2-claude".into()),
            ..bug_shape()
        };
        let p = preflight(&clis, &shape, contract_for(&shape, false));
        assert_eq!(role(&p, "evaluator").real, ["i2-claude#2"]);
        assert_eq!(role(&p, "evaluator").short_by, 0);
        assert!(role(&p, "judge").real.is_empty());
        assert_eq!(role(&p, "judge").short_by, 1);
        assert!(role(&p, "qe_reviewer").real.is_empty());
        assert_eq!(role(&p, "qe_reviewer").short_by, 1);
        // The gates' own answers on the same seats, so the preflight cannot drift from them.
        assert!(crate::distribute::evaluator_seat_admitted(
            "i2-claude#2",
            &|k| k == "i2-claude",
            &[],
            &clis
        ));
        assert!(crate::qe_acceptance::review::qe_seat_authored(
            "i2-claude#2",
            Some(&[]),
            &["i2-claude".to_string()],
            &[]
        ));
    }

    /// The other side of §3.9: a full roster is not asked. Five signed-in CLIs on a repo-bound bug
    /// fix with a rule in force, the PA drawn: every role has its real seats for every draw.
    #[test]
    fn five_signed_in_clis_are_not_short() {
        let clis: Vec<AgenticCli> = ["claude", "codex", "pi", "copilot", "opencode"]
            .into_iter()
            .map(|k| roster_seat("tr5", k))
            .collect();
        let shape = bug_shape();
        let p = preflight(&clis, &shape, contract_for(&shape, true));
        assert!(!p.short, "{:#?}", p.roles);
        // The independent verifier is eligible to vote on a separate monitor dispute.
        assert_eq!(role(&p, "council").real.len(), 3);
        assert_eq!(role(&p, "judge").real.len(), 3);
        assert_eq!((p.reason, p.reason_data), (None, None));
    }

    /// The launch's parties (review-change: who built the work) are never real seats, by key or
    /// by cli key, as the gate excludes a work author; a roster of nothing but parties says so.
    #[test]
    fn parties_are_never_real_seats_for_the_job() {
        let clis = [roster_seat("trp", "claude"), roster_seat("trp", "codex")];
        let shape = PreflightShape {
            parties: vec![" trp-claude#2 ".into(), "trp-codex".into()],
            ..PreflightShape::default()
        };
        let contract = PreflightContract {
            evaluator: true,
            ..PreflightContract::default()
        };
        let p = preflight(&clis, &shape, contract);
        assert!(role(&p, "evaluator").real.is_empty());
        assert_eq!(role(&p, "party_excluded").short_by, 1);
        assert_eq!(
            p.reason_data,
            Some(ShortReason::AllParties {
                seats: vec!["Claude Code".into(), "Codex".into()]
            })
        );
    }

    /// A party is named by the binary its record runs too: `claude` names a differently keyed seat
    /// that invokes Claude Code, as the gate's author exclusion resolves identities.
    #[test]
    fn a_party_names_every_seat_on_its_binary() {
        let clis = [roster_seat("tal", "claude"), roster_seat("tal", "codex")];
        let shape = PreflightShape {
            parties: vec!["claude".into()],
            ..PreflightShape::default()
        };
        let contract = PreflightContract {
            evaluator: true,
            ..PreflightContract::default()
        };
        let p = preflight(&clis, &shape, contract);
        assert_eq!(role(&p, "evaluator").short_by, 1, "{:?}", p.roles);
        assert_eq!(role(&p, "party_excluded").real, ["tal-codex"]);
    }

    /// The PA the launcher names is refused as the launch refuses it; `null` in the shape is the
    /// option's default, as at the launch boundary.
    #[test]
    fn a_primary_the_launch_refuses_is_refused_and_null_is_absent() {
        let clis = [roster_seat("trq", "claude")];
        let shape: PreflightShape = serde_json::from_str(
            r#"{"workflow":"bug","primary":"trq-codex","parties":null,"excludeSeats":null,
                "power":null,"reducedAssurance":null,"forceQeAcceptance":null,"repoBound":null}"#,
        )
        .unwrap();
        assert_eq!(shape.parties, Vec::<String>::new());
        let err = on_container_floor(|| {
            independence_preflight_in(
                &clis,
                &host(&clis, &never_seen),
                &shape,
                PreflightContract::default(),
            )
        })
        .unwrap_err();
        assert!(err.to_string().contains("not on the roster"), "{err}");
    }

    /// T-R3 (core#1721; red: no API on main). Pi was last seen calling Claude Code's provider, so
    /// three signed-in CLIs reach two providers; reviews need two plus one for a failover, and a
    /// registry helper running none of their CLIs is named. Observations are this test's own.
    #[test]
    fn t_r3_seats_seen_on_one_provider_count_once() {
        let registry = wicked_council::registry::builtin();
        let clis: Vec<AgenticCli> = ["claude", "pi", "codex"]
            .into_iter()
            .map(|k| {
                let mut c = registry.iter().find(|c| c.key == k).unwrap().clone();
                c.health = Some(wicked_council::types::SeatHealth {
                    usable: true,
                    reason: None,
                });
                c
            })
            .collect();
        let seen = |seat: &str| match seat {
            "claude" | "pi" => Some(vec!["api.anthropic.com:443".to_string()]),
            "codex" => Some(vec!["chatgpt.com:443".to_string()]),
            _ => None,
        };
        let contract = PreflightContract {
            evaluator: true,
            judge: true,
            qe: true,
            team: true,
            ..PreflightContract::default()
        };
        let host = HostFacts {
            registry: &registry,
            skills: None,
            seen: &seen,
        };
        let p = on_container_floor(|| {
            independence_preflight_in(&clis, &host, &PreflightShape::default(), contract).unwrap()
        });
        let d = &p.diversity;
        assert_eq!(d.providers, 2);
        assert_eq!((d.needed, d.needed_with_failover), (2, 3));
        assert_eq!(
            d.sharing,
            [ProviderSharing {
                seats: vec!["claude".into(), "pi".into()],
                provider: "api.anthropic.com:443".into()
            }]
        );
        let outside = d
            .outside_helper
            .as_deref()
            .expect("a helper outside the roster");
        assert!(
            !["Claude Code", "Pi CLI", "Codex"].contains(&outside),
            "{outside}"
        );
        let note = d.note.as_deref().unwrap();
        assert!(
            note.contains("claude and pi were seen calling api.anthropic.com:443")
                && note.contains("2 independent providers")
                && note.contains(&format!("Signing in {outside} could add another")),
            "{note}"
        );
        // QE admission and the judge rotation read the same observations: pi was seen on the
        // author's provider, so for a Claude Code PA only Codex can be the QE reviewer or judge.
        assert_eq!(role(&p, "qe_reviewer").real, ["codex"]);
        assert_eq!(role(&p, "judge").real, ["codex"]);
    }

    /// Seats seen on overlapping providers are not one group, and a seat never observed shares
    /// nothing it was not seen calling.
    #[test]
    fn overlap_is_not_a_shared_provider_and_unobserved_seats_share_nothing() {
        let clis = [
            roster_seat("tov", "claude"),
            roster_seat("tov", "codex"),
            roster_seat("tov", "pi"),
            roster_seat("tov", "opencode"),
        ];
        let seen = |seat: &str| match seat {
            "tov-claude" => Some(vec!["x:443".to_string()]),
            "tov-codex" => Some(vec!["x:443".to_string(), "y:443".to_string()]),
            "tov-pi" => Some(vec!["y:443".to_string()]),
            _ => None,
        };
        let p = on_container_floor(|| {
            independence_preflight_in(
                &clis,
                &host(&clis, &seen),
                &PreflightShape::default(),
                PreflightContract::default(),
            )
            .unwrap()
        });
        let d = &p.diversity;
        assert_eq!(d.providers, 3, "x, y and opencode's own");
        assert_eq!(
            d.sharing,
            [
                ProviderSharing {
                    seats: vec!["tov-claude".into(), "tov-codex".into()],
                    provider: "x:443".into()
                },
                ProviderSharing {
                    seats: vec!["tov-codex".into(), "tov-pi".into()],
                    provider: "y:443".into()
                }
            ]
        );
        // Two seats seen on the same providers are one independent provider, however many.
        let both = [roster_seat("tov2", "claude"), roster_seat("tov2", "codex")];
        let same = |_: &str| Some(vec!["x:443".to_string(), "y:443".to_string()]);
        let contract = PreflightContract {
            evaluator: true,
            ..PreflightContract::default()
        };
        let p = on_container_floor(|| {
            independence_preflight_in(
                &both,
                &host(&both, &same),
                &PreflightShape::default(),
                contract,
            )
            .unwrap()
        });
        assert_eq!(p.diversity.providers, 1);
        assert!(p.diversity.note.is_some());
    }

    /// The public seam: `Core::independence_preflight` resolves the contract on the actor (the
    /// boot-seeded presets) and refuses a primary the launch would refuse.
    #[test]
    fn core_independence_preflight_resolves_the_contract_on_the_actor() {
        struct NoCouncil;
        impl wicked_council::types::Dispatcher for NoCouncil {
            fn dispatch(
                &self,
                _: &AgenticCli,
                _: &wicked_council::CouncilTask,
            ) -> Option<wicked_council::types::Vote> {
                None
            }
        }
        let core = crate::Core::spawn_with_engine(
            ":memory:",
            std::sync::Arc::new(NoCouncil),
            std::sync::Arc::new(crate::workflow::StubStepRunner),
        );
        let clis = [roster_seat("trc", "claude")];
        let shape = PreflightShape {
            workflow: Some("bug".into()),
            ..PreflightShape::default()
        };
        let p = core.independence_preflight(&clis, &shape).unwrap();
        assert!(p.short);
        assert_eq!(role(&p, "evaluator").short_by, 1);
        assert!(role_names(&p).contains(&"council"), "bug is a team run");
        let err = core
            .independence_preflight(
                &clis,
                &PreflightShape {
                    primary: Some("nobody".into()),
                    ..shape
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("not on the roster"), "{err}");
        let bad = PreflightShape {
            plan_json: Some("{".into()),
            ..PreflightShape::default()
        };
        let err = core.independence_preflight(&clis, &bad).unwrap_err();
        assert!(
            err.to_string().contains("planJson is not a valid plan"),
            "{err}"
        );
    }

    /// core#1847: the preflight takes the launch's QE word through the launch's own contract
    /// (`apps::contract`): an Apps publish refuses a skip (its QE is forced), an Apps turn refuses
    /// a skip or a force, and any other workflow takes the word as before.
    #[test]
    fn an_apps_qe_word_is_refused_as_the_launch_refuses_it() {
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        crate::preset::seed_builtins(&mut store, 10).unwrap();
        let registry = crate::workflow::WorkflowRegistry::default();
        let shape = |workflow: &str, skip: Option<&str>, force: bool| PreflightShape {
            workflow: Some(workflow.into()),
            skip_qe_acceptance_reason: skip.map(str::to_string),
            force_qe_acceptance: force,
            ..PreflightShape::default()
        };
        let refused = |s: PreflightShape| {
            preflight_contract(&store, &registry, &s)
                .expect_err("refused as the launch refuses it")
                .to_string()
        };
        let e = refused(shape(crate::apps::APPS_PUBLISH, Some("no time"), false));
        assert!(e.contains("cannot be skipped on an Apps publish"), "{e}");
        let e = refused(shape(crate::apps::APPS_TURN, None, true));
        assert!(e.contains("an Apps turn has no QE acceptance"), "{e}");
        let e = refused(shape(crate::apps::APPS_TURN, Some("no time"), false));
        assert!(e.contains("an Apps turn has no QE acceptance"), "{e}");
        // The publish's QE stays required, and a plain workflow still takes either word.
        assert!(
            preflight_contract(
                &store,
                &registry,
                &shape(crate::apps::APPS_PUBLISH, None, false)
            )
            .unwrap()
            .qe
        );
        assert!(
            preflight_contract(&store, &registry, &shape("bug", Some("no time"), false)).is_ok()
        );
        assert!(preflight_contract(&store, &registry, &shape("bug", None, true)).is_ok());
    }
}
