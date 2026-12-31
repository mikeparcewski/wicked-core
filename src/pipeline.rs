//! PIPELINE — the full governed session: plan → distribute → execute → evidence, on ONE shared
//! store. Ported into COE from the retired wicked-agent's `run_session`, with one change: instead of
//! firing the (aspirational) bus catalog, it emits [`CoreEvent`]s through a callback so the actor
//! fans them to live subscribers as the work happens.
//!
//! Runs on the actor thread (the single writer). Stub execute path (deterministic, no subprocess);
//! the wrapped-CLI path is a later phase.

use wicked_apps_core::ToNode;
use wicked_council::AgenticCli;

use crate::domain::{put_node, AgentSession, RoutingInfo, SessionStatus, UnitStatus};
use crate::event::CoreEvent;
use crate::execute::{self, UnitOutcome};
use crate::scope::{resolve_scope, EntityMode};
use crate::workflow::{GateSpec, PhaseRole};
use crate::{distribute, plan};

/// The result of a completed session run.
#[derive(Debug, Clone)]
pub struct SessionResult {
    pub session_id: String,
    pub workflow_id: String,
    pub entity_mode: EntityMode,
    pub collection_scope: Option<String>,
    pub units: Vec<UnitOutcome>,
    pub approved: usize,
    pub rejected: usize,
}

/// The same launch restrictions apply to the recorded lead and to distribution.
/// Keep these separate from the roster: a governed-only exclusion still permits a ballot.
pub(crate) fn work_bench(
    clis: &[AgenticCli],
    bound: bool,
    apps: Option<&crate::apps::AppsContract>,
    exclude_seats: &[String],
) -> Vec<crate::domain::BenchedSeat> {
    crate::apps::with_exclusion_benches(
        apps,
        exclude_seats,
        clis,
        crate::distribute::launch_benched(
            clis,
            bound,
            crate::actor::in_process_governance().is_some(),
        ),
    )
}

/// The default floor's missing-boundary refusal and its advice: install an OS sandbox. Shared by
/// the floor's stderr, floor note and ungated reason. (core#2164) Every other refusal denies with
/// its own reason ([`crate::repo_checks::RepoChecksReport::denial_reason`]).
fn floor_refusal_advice(report: Option<&crate::repo_checks::RepoChecksReport>) -> String {
    let error = report
        .and_then(|r| r.sandbox_error.as_deref())
        .unwrap_or("no OS write boundary could be armed");
    format!("{error} (install an OS sandbox tool: sandbox-exec on macOS, bubblewrap on Linux)")
}

/// Run a full governed session SYNCHRONOUSLY, emitting [`CoreEvent`]s as it progresses. Everything
/// persists on the ONE `store`: the session node, each work-unit node, phase nodes, conformance
/// claims, and each approved unit's work-output node. This is the straight-through driver (used by
/// the operator CLI + tests); the actor's interactive engine reuses the same [`plan_and_distribute`]
/// + [`apply_and_finish_unit`] steps off-thread.
#[allow(clippy::too_many_arguments)]
pub fn run_session(
    store: &mut dyn wicked_apps_core::GraphStore,
    clis: Vec<AgenticCli>,
    problem: &str,
    entity_mode: EntityMode,
    session_id: &str,
    workflow: Option<&str>,
    emit: &mut dyn FnMut(CoreEvent),
) -> anyhow::Result<SessionResult> {
    // (DES-APPS-001 K0) The straight-through driver runs no Tool command, honours no consent gate
    // and admits nothing: an Apps preset is refused here, never run as if it were checked.
    if let Some(w) = workflow.filter(|w| crate::apps::is_apps_preset(w)) {
        anyhow::bail!(
            "`{w}` must be launched with launch_run: the straight-through driver runs no check, \
             review gate or consent"
        );
    }
    // Clear any prior run's per-run governance dir for this session id (the sync driver, like
    // launch_run_inner, must not inherit a stale decisions log — a leftover Deny would spuriously fail
    // this run; council [14]). A brand-new id is a harmless no-op.
    let _ = std::fs::remove_dir_all(crate::gate_hook::gov_run_dir(session_id));
    let Planned {
        mut session,
        mut units,
        workflow_id,
        cli_keys,
    } = plan_and_distribute(
        store,
        &clis,
        problem,
        entity_mode,
        session_id,
        crate::domain::HumanConfirm::None, // sync path runs straight through (no interactive gates)
        false, // …but a deliver unit would still be gated (the sync path composes none)
        None,  // sync path has no registered repo
        None,
        Vec::new(), // sync path declares no extra write roots (core#259)
        Vec::new(), // …no extra read roots either (core#294)
        Vec::new(), // …so none optional (core#1463)
        None,       // …and no repo (above) ⇒ no project graph to bind
        None,       // sync path is unfiled ⇒ no studio project id (BC-79)
        workflow,
        emit,
        None, // legacy sync path: no actor-owned registry (uses built-ins + overlay dir per-call)
        false, // stub not yet created
        crate::actor::in_process_governance().is_some(), // propagate governance from calling thread
        Vec::new(),
        None,
        false,
        &crate::assurance::QeOverride::Auto,
    )?;

    // ── EXECUTE — per unit: produce output (stub, inline here), then gate it. ──
    let mut outcomes: Vec<UnitOutcome> = Vec::with_capacity(units.len());
    let mut denied_ord: Option<u32> = None;
    for u in &mut units {
        emit(CoreEvent::UnitExecuting {
            session: session_id.to_string(),
            ord: u.ord,
        });
        // ONE stub emitter with `StubStepRunner` (DES-L1 PR-1A): an Evaluator unit's stub output
        // carries the `VERDICT: PASS` line the fold below now parses.
        let output = crate::workflow::stub_output(u);
        let outcome = apply_and_finish_unit(
            None,
            store,
            u,
            &output,
            &workflow_id,
            entity_mode,
            session_id,
            0, // sync straight-through path is ungoverned (stub work) — the fold is inert (no log)
            false, // the stub sync path never arms governance
            false, // …and a stub output reports no tool activity
            &cli_keys,
            None, // sync straight-through path runs no off-thread agent judge (stub work, no LLM)
            // The sync path is UNBOUND (no repo ⇒ no worktree): neither the worktree guard nor
            // the repo-checks floor applies, so there is honestly nothing to carry.
            &crate::workflow::UnitEvidence::default(),
            emit,
            None, // sync stub path has no estate db path to inject
        )?;
        let approved = outcome.approved;
        let ord = u.ord;
        outcomes.push(outcome);
        // RUN-LEVEL DENY CONTRACT (seam finding #1): the SYNC driver must NOT complete past a rejection.
        // A governance/validator/evaluator DENY halts the session as `Failed` here — mirroring the
        // interactive lane's `fail_run` and domain.rs's contract ("a Completed run means EVERY unit was
        // approved"). Stop at the first denied unit; do not run or gate any unit after it.
        if !approved {
            denied_ord = Some(ord);
            break;
        }
    }

    // ── finalize: Completed iff every unit approved; else Failed at the denied unit (finding #1). ──
    session.unit_ix = outcomes.len();
    if let Some(ord) = denied_ord {
        session.status = SessionStatus::Failed;
        put_node(store, session.to_node())?;
        emit(CoreEvent::SessionFailed {
            session: session_id.to_string(),
            ord,
        });
    } else {
        session.status = SessionStatus::Completed;
        put_node(store, session.to_node())?;
        emit(CoreEvent::SessionCompleted {
            session: session_id.to_string(),
        });
    }

    let approved = outcomes.iter().filter(|o| o.approved).count();
    let rejected = outcomes.len() - approved;
    Ok(SessionResult {
        session_id: session_id.to_string(),
        workflow_id,
        entity_mode,
        collection_scope: session.collection_scope.clone(),
        units: outcomes,
        approved,
        rejected,
    })
}

/// The result of [`plan_and_distribute`] — a session persisted at `Executing`, its ordered units
/// `Distributed` (each with an assigned CLI), and the registered workflow id + roster.
pub(crate) struct Planned {
    pub session: AgentSession,
    pub units: Vec<crate::domain::WorkUnit>,
    pub workflow_id: String,
    pub cli_keys: Vec<String>,
}

/// The result of [`pre_distribute`] — planning complete, units persisted at `Distributing`, ready
/// for the blocking council call. All fields are owned so this can be moved across a thread boundary.
pub(crate) struct PreDistributed {
    pub session_id: String,
    pub session: AgentSession,
    pub units: Vec<crate::domain::WorkUnit>,
    /// The launch roster — needed by `distribute_units_on_benched` to convene the council.
    pub clis: Vec<AgenticCli>,
    pub workflow_id: String,
    pub cli_keys: Vec<String>,
}

/// Resolve a selected workflow id to its validated [`WorkflowDef`]: a PRESET first, then a def
/// registered at runtime (`extra`, the actor's registry), else refused. X-MIG M11: no built-in def
/// and no file overlay remain (a drop-in left in `$WICKED_WORKFLOWS_DIR` is named once at boot and
/// never registered). `None` (no selection) ⇒ `Ok(None)` and the caller uses the free-text planner;
/// a requested-but-**unknown** id ⇒ `Err` (never a silent fallback).
///
/// **Presets first (DES-TEAMING-002 §8.4, seam C2).** The id is resolved as a PRESET name before
/// any registered def: the launch's project row, then the global row (built-ins are global rows
/// seeded at boot), composed over the phase catalog (`crate::preset::compose_preset`). A name with
/// no preset falls through to the runtime-registered defs below. Every launcher — `Core::launch_run`, the campaign
/// driver, the bus launch bridge — reaches this one resolver on the actor, so none resolves a
/// preset itself.
pub(crate) fn resolve_workflow_def(
    store: &dyn wicked_apps_core::GraphRead,
    project_id: Option<&str>,
    workflow: Option<&str>,
    extra: Option<&crate::workflow::WorkflowRegistry>,
) -> anyhow::Result<Option<crate::workflow::WorkflowDef>> {
    // No selection ⇒ the caller uses the free-text planner. Only THIS falls through.
    let Some(id) = workflow else {
        return Ok(None);
    };
    if let Some(preset) = crate::preset::resolve(store, project_id, id)? {
        // A preset saved under an older catalog may no longer compose: refuse the launch naming
        // the preset and the step rule, never a silent fall-through to a same-named def.
        let mut def = crate::preset::compose_preset(&preset).map_err(|e| {
            anyhow::anyhow!(
                "preset `{id}` ({}) does not compose over the phase catalog: {e}",
                preset.scope
            )
        })?;
        // The instruments a launch of it requires, as `preset::required_instruments` reads them
        // (a built-in's from the catalog, a saved one's as saved): the fixed Apps plans
        // (DES-APPS-001 K0) plan from here, and their contract is built from this def.
        def.required_instruments = if preset.created_by == crate::preset::BUILTIN_CREATED_BY {
            crate::catalog::builtin_preset_instruments(&preset.name)
        } else {
            preset.required_instruments.clone()
        };
        return Ok(Some(def));
    }
    // The actor-owned registry (the LaunchRun path) holds the runtime-registered and per-run
    // defs; a miss is a real typo or an unregistered id, refused naming what a launch can name.
    let known = |reg: &crate::workflow::WorkflowRegistry| -> String {
        let mut names: Vec<String> = crate::preset::list_presets(store, project_id)
            .map(|ps| ps.into_iter().map(|p| p.name).collect())
            .unwrap_or_default();
        names.extend(reg.ids());
        names.sort();
        names.dedup();
        names.join(", ")
    };
    if let Some(reg) = extra {
        return reg
            .get(id)
            .cloned()
            .ok_or_else(|| {
                anyhow::anyhow!("unknown workflow `{id}` — known workflows: {}", known(reg))
            })
            .map(Some);
    }
    // No actor registry (a caller outside the actor): nothing is registered at runtime here.
    let reg = crate::workflow::WorkflowRegistry::default();
    // A REQUESTED-but-unknown id is a loud error — never a silent fallback to the prose planner (a
    // `--workflow feaure` typo must not quietly produce a different plan than `--workflow feature`).
    match reg.get(id) {
        Some(def) => Ok(Some(def.clone())),
        None => anyhow::bail!("unknown workflow `{id}` — known workflows: {}", known(&reg)),
    }
}

/// The pin of the domain-extraction coverage validator core#1924 removed (a domain model has no
/// minimum). A store seeded before then may still hold it vaulted and approved, so a stored workflow
/// that pins it would attach a check whose command is gone: it is refused by name at plan time.
const RETIRED_DOMAIN_COVERAGE_PIN: &str = "9a2c71609c3e3ced";

/// Attach each phase's PINNED, already-approved validator to its unit (the producer half that makes the
/// rev0.4 dual-validator gate ENGAGE). Units are 1:1 with `def.phases` in declaration order, so this zips
/// them and, for every phase that declares a `validator_pin`, LOADS that validator from the vault (a pure
/// store read — no LLM, so actor-safe) and pins it onto `unit.validator`. A pin that does NOT resolve in
/// the vault is FAIL-CLOSED: a phase pinning a validator that isn't vaulted is a misconfiguration, so the
/// run BAILS rather than silently executing an ungated phase. A phase with no `validator_pin` leaves the
/// unit's validator `None` (the pre-gate, ungated behavior).
fn attach_pinned_validators(
    store: &dyn wicked_apps_core::GraphStore,
    units: &mut [crate::domain::WorkUnit],
    def: &crate::workflow::WorkflowDef,
) -> anyhow::Result<()> {
    // NOTE: several shipped built-in phases now carry a real `validator_pin`, so this loop is NOT a
    // no-op for them — it loads + attaches the pinned validator (the built-in evidence floor,
    // `EVIDENCE_FLOOR_PIN`, which `pre_distribute` seeds so the load resolves). Every def pins its
    // floor as authored (registration REFUSES a `verified_evidence` phase with no pin — nothing is
    // armed here), and a composed plan's pins come from the phase catalog (DES-TEAMING-002 §10,
    // seam C1): the `build`, `test`, `review` and `security_review` entries carry the evidence
    // floor as data; a step may add a pin to an unpinned entry only, never swap or remove one
    // (`plan::apply_step`). The domain-extraction coverage pin is retired (core#1924) and refused.
    // A phase with no pin still leaves the unit's validator `None` (ungated). Operators author
    // phase-specific criteria via `wicked-core provision-validator --criterion "..."` then
    // `wicked-core approve-validator --pin <pin>`, and put the approved pin in a def's `validator_pin`.
    for (unit, phase) in units.iter_mut().zip(def.phases.iter()) {
        let Some(pin) = phase.validator_pin.as_deref() else {
            continue;
        };
        if pin == RETIRED_DOMAIN_COVERAGE_PIN {
            anyhow::bail!(
                "workflow `{}` phase `{}` pins `{pin}`, the domain-extraction coverage validator, \
                 which was removed with core#1924 (a domain model has no minimum): remove the \
                 `validator_pin` from that phase",
                def.id,
                phase.id
            );
        }
        match crate::validator_vault::load_validator(store, pin)? {
            // The pin must resolve to an APPROVED validator (Lane D finding 2). An UNAPPROVED-but-vaulted
            // pin would attach and then DENY EVERY run at gate time (run_validator fails closed on an
            // unapproved validator) — a persistent DoS surfaced only as a late, misleading gate error.
            // Catch it at PLAN time with a message naming the phase + pin and pointing at approval.
            Some(validator) if validator.approved => unit.validator = Some(validator),
            Some(_) => anyhow::bail!(
                "workflow `{}` phase `{}` pins an UNAPPROVED validator `{pin}` — approve it via \
                 approve_and_store (`wicked-core approve-validator --pin {pin}`) and pin the APPROVED \
                 pin instead; refusing to run (an unapproved pin denies every run)",
                def.id,
                phase.id
            ),
            // Name the CLI, not just the Rust API — the UNAPPROVED arm above already does, and an
            // operator who hits this one is strictly worse off for the inconsistency: a pin goes
            // through the author→approve pair, commands the operator can run.
            None => anyhow::bail!(
                "workflow `{}` phase `{}` pins validator `{pin}`, which is not in the vault — \
                 refusing to run the phase ungated (fail-closed). {}",
                def.id,
                phase.id,
                missing_pin_remedy(pin)
            ),
        }
    }
    Ok(())
}

/// The operator-runnable remedy named by [`attach_pinned_validators`]'s missing-pin refusal.
///
/// It carries [`vault_is_per_db`], because naming a command is only half a remedy: the vault lives
/// in whichever database the engine opened, and every one of these commands defaults to a DIFFERENT
/// database than a long-running engine does (FINDING-066). An operator who runs
/// `provision-validator` in the wrong cwd hits the identical dead end.
fn missing_pin_remedy(pin: &str) -> String {
    format!(
        "Author + approve it first: `wicked-core provision-validator --criterion \"...\"` then \
         `wicked-core approve-validator --pin <unapproved pin>`, and pin the APPROVED pin \
         (`{pin}` resolves to nothing today). {}",
        vault_is_per_db()
    )
}

/// The sentence that turns "run this command" into a remedy that actually lands.
///
/// The validator vault is not global state — it is rows in the graph store, so it is scoped to one
/// database. The CLI resolves `--db` ELSE `WICKED_ESTATE_DB` ELSE a cwd-relative default; a daemon
/// embedding the engine resolves its own state home. Those agree only by accident, and when they
/// disagree the seed succeeds, prints the right pin, and changes nothing the engine can see.
///
/// The variable name is interpolated from [`crate::gate_hook::ESTATE_DB_ENV`], not typed out: a remedy
/// that names a variable the CLI no longer reads is the FINDING-066 failure with extra steps. The test
/// that pins this sentence deliberately hard-codes the literal instead — a test sharing the const
/// would rename itself alongside a rename and detect nothing.
fn vault_is_per_db() -> String {
    format!(
        "Pass `--db <the database the engine opened>` (ELSE `{}`, \
         ELSE a cwd-relative default): the vault is rows in that store, so seeding any other database \
         succeeds, prints the right pin, and leaves this refusal exactly as it was.",
        crate::gate_hook::ESTATE_DB_ENV
    )
}

pub(crate) fn workflow_overlay_dir() -> Option<std::path::PathBuf> {
    if let Some(d) = std::env::var_os("WICKED_WORKFLOWS_DIR") {
        return Some(std::path::PathBuf::from(d));
    }
    std::env::var_os("HOME")
        .map(|h| std::path::PathBuf::from(h).join(".config/wicked-core/workflows"))
}

/// Plan a session and persist units to the store, stopping SHORT of the blocking council call.
/// Returns a [`PreDistributed`] that carries everything the distribute thread needs (all owned).
/// Emits `SessionStarted` (when `!session_already_started`) + `UnitPlanned×n`. Leaves the session
/// at `Distributing`. Store-writing — runs on the actor (single-writer) thread.
///
/// The caller spawns a thread, calls `distribute::distribute_units_on_benched(&pre.units, &pre.clis, ...)`
/// there, then posts `Command::PlanReady` (or `PlanFailed`) back to the actor. The actor arm calls
/// [`apply_distributions`] to finish the setup and dispatch unit 0.
#[allow(clippy::too_many_arguments)]
pub(crate) fn pre_distribute(
    store: &mut dyn wicked_apps_core::GraphStore,
    clis: &[AgenticCli],
    problem: &str,
    entity_mode: EntityMode,
    session_id: &str,
    human_confirm: crate::domain::HumanConfirm,
    // The launch's EXPLICIT deliver-gate opt-out (F-E2E-030), persisted on the session so a
    // resume re-arms the same posture; `false` = the deliver unit is human-confirmed.
    auto_deliver: bool,
    repo_ref: Option<String>,
    workdir: Option<String>,
    // Launcher-declared extra write roots (core#259), already validated at launch; persisted on
    // the session so resume/redrive re-arms the boundary the launch declared.
    extra_write_roots: Vec<String>,
    // Launcher-declared extra READ-ONLY roots (core#294), same launch-time validation and same
    // persistence rationale — a resume must not silently narrow (or widen) what the run may read.
    extra_read_roots: Vec<String>,
    // (core#1463) The entries of `extra_read_roots` the launcher declared optional, persisted
    // beside them so a resume leaves out the same roots.
    optional_read_roots: Vec<String>,
    // The launcher's project-graph binding, persisted on the session for the same reason: a resume
    // re-enters with no LaunchSpec, and a run whose tools silently narrow from the whole project to
    // one repo halfway through is worse than one that never had them. VERIFIED at dispatch, never
    // here — see `actor::project_code_graph_db`.
    project_graph: Option<crate::project::ProjectGraphBinding>,
    // The launcher's studio project id (BC-79), persisted on the session for the same reason
    // `project_graph` is: a resume re-enters with no LaunchSpec, and a run whose proposals silently
    // unscope from the project to the state-home default halfway through is worse than one that
    // never carried it. `None` ⇒ a repo-only (unfiled) run.
    project_id: Option<String>,
    workflow: Option<&str>,
    emit: &mut dyn FnMut(CoreEvent),
    workflow_registry: Option<&crate::workflow::WorkflowRegistry>,
    session_already_started: bool,
    // Whether input governance is active for this run. The call site is responsible for
    // evaluating in_process_governance().is_some() and passing the result here; pre_distribute
    // must never read the GOV_DB_PATH thread-local directly, because thread-locals do not
    // propagate to spawned threads (including the sync/test path where it is unset).
    governed: bool,
    // (EP-K3) The launch's judge exclusion, recorded on a session this call CREATES (no stub):
    // in the same write as the session, never a later one. A launch stub's own value is carried
    // forward instead (`session_already_started`).
    exclude_seats: Vec<String>,
    // (WT-C2) The launch's evidence root, recorded the same way: in the write that creates the
    // session, or carried forward from a launch stub.
    evidence_root: Option<String>,
    // (core#850) The launch's explicit reduced-assurance opt-in, recorded on a session this call
    // CREATES; a launch stub's contract is carried forward instead.
    reduced_assurance: bool,
    // (QE acceptance) The operator's explicit skip or force, applied to the contract.
    qe_acceptance: &crate::assurance::QeOverride,
    stand_in: Option<&crate::LaunchStandIn>,
) -> anyhow::Result<PreDistributed> {
    let workflow_id = format!("wf-{session_id}");
    // (core#572) The run's seat pool — what failover and reassignment pick from — is its
    // WORK-eligible seats; a ballot-only seat is not part of it.
    let cli_keys: Vec<String> = clis
        .iter()
        .filter(|c| c.seat_eligible_for_work)
        .map(|c| c.key.clone())
        .collect();

    let selected_def =
        resolve_workflow_def(&*store, project_id.as_deref(), workflow, workflow_registry)?;
    let mut units = planned_units(
        store,
        selected_def.as_ref(),
        problem,
        session_id,
        repo_ref.as_deref(),
        workflow,
    )?;

    let collection_scope = match entity_mode {
        EntityMode::Shared => Some(resolve_scope(entity_mode, session_id, "shared")),
        EntityMode::Isolated => None,
    };

    // The launch bench (C5 host floor; F-EDIT-5 / F-LEARN-3 worktree), on every launch route
    // (campaign, synchronous).
    // (DES-APPS-001 K0) The run's Apps contract, from the preset the launch names (admission ran
    // on every launch route before this); on a publish its builder exclusion leads the bench.
    let apps = crate::apps::contract_for(&*store, project_id.as_deref(), workflow)?;
    let worktree_bench = work_bench(clis, repo_ref.is_some(), apps.as_ref(), &exclude_seats);
    let mut session = AgentSession {
        tests_only_run: false,
        intent_amendments: Vec::new(),
        id: session_id.to_string(),
        workflow_id: workflow_id.clone(),
        problem: problem.to_string(),
        entity_mode,
        collection_scope,
        clis: cli_keys.clone(),
        status: SessionStatus::Planning,
        human_confirm,
        auto_deliver,
        unit_ix: 0,
        attempt: 0,
        workdir,
        repo_ref,
        extra_write_roots,
        extra_read_roots,
        optional_read_roots,
        project_graph,
        project_id,
        archived_at: None,
        archive_note: None,
        verified_tree: None,
        run_branch: None,
        base_commit: None,
        finished_at: None,
        seat_failures: Vec::new(),
        benched_seats: worktree_bench,
        team: None,
        team_plan: None,
        power: None,
        exclude_seats,
        evidence_root,
        // (J6 C1b) The launch stub carries the checked scope; it is copied from the stored
        // session below (a path with no stub records it after planning).
        scope: None,
        assurance: crate::assurance::RunAssurance::new(
            selected_def
                .as_ref()
                .and_then(|d| d.required_instruments.as_deref()),
            reduced_assurance,
        ),
        run_context: None,
        revision_of: None,
        delivered_trees: Vec::new(),
    };
    // (QE acceptance) The operator's word applies where the contract is BUILT. A session whose
    // launch stub already exists carries the stub's contract forward below (the word was applied
    // there, against the def the launch named), so it is never re-judged against a later rev's def.
    if !session_already_started {
        session.assurance = crate::apps::contract(session.assurance.clone(), apps, qe_acceptance)
            .map_err(|e| anyhow::anyhow!("the launch is refused: {e}"))?;
        // Campaign nodes have no interactive launch stub. Apply the saved job
        // settings before sampling the policy and announcing the contract.
        if let Some(plan) = stand_in {
            session.assurance = plan.apply(session.assurance);
        }
    }
    if session_already_started {
        // (F-7R2-013 / F-7R2-006) The launch stub on the store already carries what the
        // worktree handler recorded (`run_branch`, `base_commit`, `revision_of`) and any seats benched before
        // this plan (a re-plan): the record written from here MUST carry them forward, or the
        // plan overwrites the durable fields with `None` the moment it lands.
        if let Some(existing) = crate::domain::get_session(&*store, session_id)? {
            session.run_branch = existing.run_branch;
            session.base_commit = existing.base_commit;
            session.delivered_trees = existing.delivered_trees;
            session.revision_of = existing.revision_of;
            // The launch bench computed above (the floor in force NOW) is folded in, the
            // recorded reason winning for a seat both name.
            let launch_bench =
                std::mem::replace(&mut session.benched_seats, existing.benched_seats);
            for seat in launch_bench {
                crate::domain::bench_seat(&mut session.benched_seats, seat);
            }
            // (EP-K3) The launch's judge exclusion is the run's, recorded on the stub.
            session.exclude_seats = existing.exclude_seats;
            // (WT-C2) …and so is its evidence root.
            session.evidence_root = existing.evidence_root;
            // (J6 C1b) …and so is the run's domain-extraction scope, which every arm of its
            // `domain-run` step hands the command.
            session.scope = existing.scope;
            // (core#850) …and its assurance contract.
            session.assurance = existing.assurance;
            // (DES-TEAMING-002 T3) The team state (P1's transport, path floor and gate counter)
            // and the plan state are the run's, not the plan's: a plan written onto a launch stub
            // (or re-planned at an edit) keeps them.
            session.team = existing.team;
            session.team_plan = existing.team_plan;
            // (program DES-POWER-MODE) …and so is its power record.
            session.power = existing.power;
            // (program context-block-core) …and so is the person's context block (a set can land
            // while the launch waits for its worktree, or before a re-plan).
            session.run_context = existing.run_context;
        }
    }
    crate::assurance::review_policy::refresh(store, &mut session)?;
    if selected_def.is_none() && workflow.is_none() {
        plan::append_prose_review(&mut units, session.assurance.review_minimum)?;
        check_unit_limit(units.len())?;
    } else {
        prepare_report_review(&mut units, &session, clis)?;
    }
    if !session_already_started {
        put_node(store, session.to_node())?;
        emit(CoreEvent::SessionStarted {
            session: session_id.to_string(),
            problem: problem.to_string(),
            workflow_id: selected_def.as_ref().map(|d| d.id.clone()),
            cli_count: clis.len() as u32,
            governed,
            entity_mode: match entity_mode {
                EntityMode::Shared => "shared".to_string(),
                EntityMode::Isolated => "isolated".to_string(),
            },
            assurance: session.assurance.clone(),
        });
    }

    // (EVT-001) WorkflowSelected — the authoritative decomposition signal for structured runs.
    // Fires once per session, after SessionStarted and before the first UnitPlanned, so consumers
    // that initialise per-session state on SessionStarted see it before any unit events arrive.
    if let Some(def) = &selected_def {
        emit(CoreEvent::WorkflowSelected {
            session: session_id.to_string(),
            workflow_id: def.id.clone(),
            unit_count: u32::try_from(units.len()).unwrap_or(u32::MAX),
        });
    }

    for u in &units {
        put_node(store, u.to_node())?;
        emit(CoreEvent::UnitPlanned {
            session: session_id.to_string(),
            ord: u.ord,
            description: u.description.clone(),
            stage: u.stage.label().to_string(),
            role: match u.role {
                PhaseRole::Neutral => "neutral",
                PhaseRole::Creator => "creator",
                PhaseRole::Evaluator => "evaluator",
            }
            .to_string(),
            gate: match &u.gate {
                GateSpec::Auto => "auto",
                GateSpec::HumanConfirm { .. } => "human_confirm",
                GateSpec::HumanConfirmIf(_) => "human_confirm_if",
                GateSpec::ConsentBefore => "consent_before",
            }
            .to_string(),
            skill_ref: u.skill_ref.clone(),
            has_validator_pin: u.validator.is_some(),
            executor_type: if u.tool_cmd.is_some() {
                "tool"
            } else {
                "agent"
            }
            .to_string(),
        });
    }
    // (EVT-009) ValidationPinAttached — emitted here, AFTER SessionStarted + UnitPlanned×n, so
    // that consumers initialising per-session state on SessionStarted see events in the natural
    // "session open → units planned → pins attached" order (Copilot).  Emitting before
    // SessionStarted (the original position) created an ordering edge-case where the session was
    // not yet "started" when the first pin event arrived.
    for u in &units {
        if let Some(v) = &u.validator {
            emit(CoreEvent::ValidationPinAttached {
                session: session_id.to_string(),
                ord: u.ord,
                pin: crate::validator_vault::pin(v),
                criterion: v.criterion.clone(),
            });
        }
    }

    session.status = SessionStatus::Distributing;
    put_node(store, session.to_node())?;

    let phase_specs: Vec<(String, String)> = units
        .iter()
        .map(|u| {
            (
                format!("{workflow_id}:unit-{}", u.ord),
                u.description.clone(),
            )
        })
        .collect();
    wicked_orchestration::register_workflow(store, &workflow_id, problem, &phase_specs)?;

    Ok(PreDistributed {
        session_id: session_id.to_string(),
        session,
        units,
        clis: clis.to_vec(),
        workflow_id,
        cli_keys,
    })
}

/// Every synchronous check a plan must pass BEFORE the run's state changes, and the units it
/// plans (DES-TEAMING-002 T3, codex round 4): the tool preflight (core#120), the base-skill intake
/// (core#468), repo-placeholder binding, the governed unit limit and the pinned-validator attach
/// (fail-closed on an unvaulted pin). Writes nothing of the run's: only the idempotent,
/// content-addressed built-in floor validator seed the attach reads. [`pre_distribute`]
/// calls it, and the plan gate calls it on an edited plan BEFORE it answers the gate or touches
/// the old units — one checker, so what was proven is what runs.
pub(crate) fn planned_units(
    store: &mut dyn wicked_apps_core::GraphStore,
    selected_def: Option<&crate::workflow::WorkflowDef>,
    problem: &str,
    session_id: &str,
    repo_ref: Option<&str>,
    workflow: Option<&str>,
) -> anyhow::Result<Vec<crate::domain::WorkUnit>> {
    // core#120: a Tool-executor phase with an unresolvable binary must refuse the launch here —
    // before anything is planned or persisted — never degrade to agent improvisation.
    if let Some(def) = selected_def {
        crate::workflow::preflight_tool_phases(def)?;
    }
    // core#468: the run's BASE skill is admitted HERE, at intake — before anything is planned or
    // persisted — in the same posture as the tool preflight above: the directive rides every
    // agent unit, so a snapshot that lacks the skill has no unit that could run, and the refusal
    // must name the skill and the fix rather than surface as the first unit's worker failure.
    // (The actor's synchronous launch path judges it too, so an interactive caller gets an `Err`
    // with no session persisted; this is the choke point `run_session` and a re-plan also cross.)
    let base_skill = crate::workflow::base_skill_ref_for(selected_def);
    if let Some(base) = base_skill.as_deref() {
        crate::skills_snapshot::admit_base_skill(base)?;
    }
    let mut units = match selected_def {
        Some(def) => plan::plan_from_def(def, problem, session_id),
        None => plan::plan_units(problem, session_id),
    };
    // …and lands on every AGENT unit of the plan, def-driven or prose-planned alike (never on a
    // Tool unit, which has no prompt).
    plan::apply_base_skill(&mut units, base_skill.as_deref());
    // Bind THIS run's repo into the placeholders its Tool phases declare, before anything is
    // persisted. The def is shared by every run of its id; the paths are not. Rewriting a shared def
    // per launch instead is what made three concurrent registrations index one repo's tree into one
    // repo's database under three different names (FINDING-075, wicked-crew#196).
    if let Some(repo_id) = repo_ref {
        if let Some(repo) = crate::repo::get_repo(store, repo_id)? {
            // (core#2185) A team-mode repo with no graph handle is refused here, before anything is
            // persisted, with its own finding: binding would dispatch `--db ""`.
            if let Some(why) = plan::team_handle_refusal(&units, &repo) {
                anyhow::bail!("{why}");
            }
            plan::bind_repo_paths(&mut units, &repo);
        }
    }
    // Refuse rather than dispatch a command carrying a literal `{repo_root}`. Reached when a def
    // declaring repo placeholders is launched with no `repo_ref`, or with one that no longer
    // resolves — both of which would otherwise hand a tool a path that cannot exist, and hand a tool
    // that treats an unknown path as "use the cwd" the FINDING-067 shape.
    let unbound = plan::unbound_repo_tokens(&units);
    if !unbound.is_empty() {
        // The RESOLVED id, not the caller's argument. A run can reach a def without naming one, and
        // an error reading "workflow `<none>` declares placeholders" tells an operator nothing about
        // which def to go look at.
        let named = selected_def
            .as_ref()
            .map(|d| d.id.as_str())
            .or(workflow)
            .unwrap_or("<none>");
        anyhow::bail!(
            "workflow `{named}` declares repo placeholders that this run cannot fill ({}); it must \
             be launched against a registered repo — pass `repoRef`",
            unbound.join(", ")
        );
    }
    check_unit_limit(units.len())?;

    if let Some(def) = selected_def {
        // The built-in floors are seeded HERE, at the plan, and not only at actor boot.
        //
        // `attach_pinned_validators` is fail-closed on a pin that is not in the vault, and the
        // shipped `feature`/`bug`/`migration` defs now pin the evidence floor. Seeding only at boot
        // made that correct for the daemon and BROKEN for everyone else: `run_session` is public and
        // takes a store directly, so an embedder — or the engine's own `pipeline` test — opened a
        // fresh store, planned a SHIPPED workflow, and got a hard bail naming a pin they never
        // wrote. A built-in floor that depends on which entry point you came through is not a floor.
        //
        // This is the one choke point both paths cross (actor launch and `run_session`), the writes
        // are content-addressed upserts, and the pin is a compile-time constant — so it is idempotent
        // and costs six `put_node`s per plan (an unapproved + approved copy of each of the three
        // built-in validators: the evidence floor and the two walkthrough pins, WT-C1). The boot-time seed stays as the loud early warning and
        // to make the floor visible in the vault before a first run; this is the invariant.
        crate::builtin_floors::seed_builtin_floors(store)?;
        attach_pinned_validators(store, &mut units, def)?;
        // EVT-009 is emitted AFTER SessionStarted + UnitPlanned×n below — see the comment there.
    }
    Ok(units)
}

/// Use the same real distribution checks at synchronous admission and at planning.
/// A stale or narrowed roster must not start a report it cannot review.
pub(crate) fn prepare_report_review(
    units: &mut Vec<crate::domain::WorkUnit>,
    session: &AgentSession,
    clis: &[AgenticCli],
) -> anyhow::Result<()> {
    if plan::append_report_review(units, session)? {
        check_unit_limit(units.len())?;
        distribute::distribute_units_on_benched_bound(
            units, clis, &session.id, &session.benched_seats, &session.assurance, false,
        ).map_err(|_| anyhow::anyhow!(
            "REVIEW_REQUIRED: choose two eligible helpers for this report, one to write and another to check it."
        ))?;
    }
    Ok(())
}

fn check_unit_limit(count: usize) -> anyhow::Result<()> {
    if count > crate::actor::DENY_PHASE_SPAN as usize {
        anyhow::bail!(
            "run has {count} units, exceeding the {}-unit governed limit; split the problem \
             into smaller runs",
            crate::actor::DENY_PHASE_SPAN
        );
    }
    Ok(())
}

/// (F-E2E-029 review F4, IG1-core-3, core#993) The `sandboxPosture` a distributed seat is
/// PREDICTED to run under. `container_floor`: the unit follows the container seat floor (the
/// carrier's own rule, `execute_wrapped::uses_container_seat` over `unit_runs_in_seat`) — it runs
/// in its own seat container, an OS-enforced boundary, so `os` with a reason that names the
/// container (a unit whose container cannot start is refused, never run on the host). Else the host
/// floor: `os` only when the seat sits on the OS-sandbox floor AND the run is bound to a linked
/// worktree AND this host's launcher arms; else `advisory`, naming which failed. A prediction: the
/// arm site's marker is the fact.
fn sandbox_posture(
    seat: &AgenticCli,
    workdir: Option<&std::path::Path>,
    container_floor: bool,
) -> (&'static str, String) {
    if container_floor {
        return (
            "os",
            "the unit runs in its own seat container (the container seat floor): the host exists \
             inside only through the floor's mounts — the unit's permitted write roots and seat \
             state read-write, the repository boundary and launch files read-only — Landlock \
             confines writes and connections inside it, and its only egress is the model gateway \
             (none for an offline seat); a unit whose container cannot start is refused, never \
             run on the host"
                .to_string(),
        );
    }
    match crate::worker_sandbox::predicted_posture(seat, workdir) {
        Ok(boundary) => (
            "os",
            format!(
                "the seat sits on the OS-sandbox floor and the run is bound to a worktree: the \
                 kernel write boundary arms ({boundary}), so writes outside the repository \
                 boundary are refused by the OS"
            ),
        ),
        Err(gap) => {
            let why = match gap {
                crate::worker_sandbox::PostureGap::NotOnTheFloor => format!(
                    "the seat is not on the OS-sandbox floor (governance class {}, \
                     acp.os_sandbox: false), so it arms no OS write boundary",
                    wicked_council::governance_class(seat).as_wire()
                ),
                crate::worker_sandbox::PostureGap::Unarmed(u) => {
                    format!("the OS write boundary will not arm — {}", u.describe())
                }
            };
            (
                "advisory",
                format!(
                    "{why}: write containment is the worktree guard plus the command-text fences \
                     (remote-write, install) — best-effort, a shell can evade a text scan"
                ),
            )
        }
    }
}

/// Apply council distributions to the pre-distributed units, persist assignments to the store, and
/// advance the session to `Executing`. Emits `UnitDistributed×n`. Store-writing — runs on the actor
/// thread (called from the `PlanReady` command arm).
pub(crate) fn apply_distributions(
    store: &mut dyn wicked_apps_core::GraphStore,
    pre: &mut PreDistributed,
    distributions: Vec<crate::distribute::Distribution>,
    emit: &mut dyn FnMut(CoreEvent),
) -> anyhow::Result<()> {
    // (core#993) Whether each unit runs on the container seat floor, by the carrier's own rule:
    // dispatch arms input governance exactly when `in_process_governance` answers (the unit's
    // StepInput, actor.rs), and this runs on the actor thread that holds it.
    let governed = crate::actor::in_process_governance().is_some();
    let container_mode = crate::container_floor::container_mode();
    for (u, dist) in pre.units.iter_mut().zip(distributions.iter()) {
        // (DES-STANDIN-001 §3.2) A stand-in is persisted on the run's contract, and announced,
        // BEFORE its unit can be dispatched: the session write below commits it with the units.
        if let Some(b) = &dist.stand_in {
            let bindings = &mut pre.session.assurance.stand_ins;
            if !bindings.iter().any(|x| x.key == b.key) {
                bindings.push(b.clone());
            }
            let display = crate::standin::display_name(&pre.clis, &b.base);
            crate::standin::note_label(&mut pre.session.assurance, b, &display);
            emit(CoreEvent::StandInSeated {
                session: pre.session_id.clone(),
                ord: Some(u.ord),
                binding: b.clone(),
                label: crate::standin::label(b, &display),
            });
        }
        u.assigned_cli = Some(dist.assigned_cli.clone());
        u.assigned_invocation = dist.assigned_invocation.clone();
        u.routing = Some(dist.routing.clone());
        // (core#810) The pool's fill (and any shortfall) is on the run record, not only the frame.
        u.pool_seating = dist.pool.clone();
        u.status = UnitStatus::Distributed;
        put_node(store, u.to_node())?;
        // (F-7R2-006 / crew#533 anchor) `degradedReason` is the DISTRIBUTION's, on every arm:
        // the Council arm used to emit `null` unconditionally, so a 1-of-5 council over four
        // signed-out seats read as an undegraded verdict. `Distribution::degraded_reason` is
        // `"N of M seats benched: …"` whenever eligible < configured, the degrade's own reason
        // (with that summary appended) for a `Degraded` routing, `None` otherwise.
        let (routing_method, agreement_pct, returned, seated, dissent) = match &dist.routing {
            RoutingInfo::Council {
                agreement_pct,
                returned,
                seated,
                dissent,
                ..
            } => (
                "council".to_string(),
                Some(*agreement_pct),
                Some(*returned),
                // Already an Option — an unknown seat count stays unknown on the wire rather
                // than being flattened into a number no one measured.
                *seated,
                Some(*dissent),
            ),
            RoutingInfo::Degraded { .. } => ("degraded".to_string(), None, None, None, None),
            RoutingInfo::EvaluatorDistinct { .. } => {
                ("evaluator_distinct".to_string(), None, None, None, None)
            }
            RoutingInfo::Tool => ("tool".to_string(), None, None, None, None),
            // (core#590 S5) The deterministic pick: no council, so no agreement and no quorum.
            RoutingInfo::Teamed { .. } => ("teamed".to_string(), None, None, None, None),
            // (DES-STANDIN-001 §5.1) A stand-in: its binding rides `standInSeated`.
            RoutingInfo::StandIn { .. } => ("stand_in".to_string(), None, None, None, None),
        };
        let degraded_reason = dist
            .degraded_reason
            .clone()
            .or_else(|| match &dist.routing {
                // A distribution built without the bench pass (a hand-built one) keeps the
                // degrade's own reason on the wire, exactly as before.
                RoutingInfo::Degraded { reason } => Some(reason.clone()),
                _ => None,
            });
        emit(CoreEvent::UnitDistributed {
            session: pre.session_id.clone(),
            ord: u.ord,
            cli: dist.assigned_cli.clone(),
            routing_method,
            agreement_pct,
            returned,
            seated,
            dissent,
            degraded_reason,
            seat_constraint: dist.seat_constraint.clone(),
            distinctness_fallback: dist.distinctness_fallback.clone(),
            pool: dist.pool.clone(),
        });
        // (F-E2E-029 review F4) Say what write containment the assigned seat actually runs under.
        // `os_sandbox` on the seat's record arms the kernel write boundary on BOTH carriers
        // (`acp_runner` for ACP, `execute_wrapped::worker_os_sandbox_enabled` for wrapped); a
        // record without it — the rig's claude ACP seat — runs under the worktree guard and the
        // command-text fences only, which a shell can evade. A Tool unit has no seat to disclose.
        if !matches!(dist.routing, RoutingInfo::Tool) {
            // A stand-in runs on its base's record (DES-STANDIN-001 §3.3).
            let seat_key = wicked_apps_core::spawn::seat_id::credential(&dist.assigned_cli);
            if let Some(seat) = pre.clis.iter().find(|c| c.key == seat_key) {
                let workdir = pre.session.workdir.as_deref().map(std::path::Path::new);
                let container_floor = crate::execute_wrapped::uses_container_seat(
                    crate::execute_wrapped::unit_runs_in_seat(u, governed),
                    container_mode,
                );
                let (posture, reason) = sandbox_posture(seat, workdir, container_floor);
                emit(CoreEvent::SandboxPosture {
                    session: pre.session_id.clone(),
                    ord: u.ord,
                    cli: dist.assigned_cli.clone(),
                    posture: posture.to_string(),
                    reason,
                });
            }
        }
    }
    // (F-7R2-006) The bench the distribution ran under is the RUN's: persisted so every dispatch
    // (failover, triage judge, agent judge) and any re-plan honours it. Union, first reason wins.
    if let Some(dist) = distributions.first() {
        for seat in &dist.benched {
            crate::domain::bench_seat(&mut pre.session.benched_seats, seat.clone());
        }
    }
    pre.session.status = SessionStatus::Executing;
    // (program context-block-core) `pre.session` is the snapshot distribution was handed; the
    // person's context block may have been set since (the actor accepts a set while distribution
    // runs off-thread): the record's block is kept, never the snapshot's.
    // A failed read refuses the write (codex r2): never the snapshot over a block it cannot see.
    if let Some(held) = crate::domain::get_session(&*store, &pre.session_id)? {
        pre.session.run_context = held.run_context;
    }
    put_node(store, pre.session.to_node())?;
    Ok(())
}

/// PLAN + DISTRIBUTE (used by the sync operator CLI + tests): the full sequential path — plan,
/// persist, distribute (deterministic, core#590 S5), apply assignments. For the interactive actor engine the
/// call is split: [`pre_distribute`] on the actor thread + `distribute_units_on_benched` off-thread +
/// [`apply_distributions`] back on the actor thread via `Command::PlanReady`.
///
/// `workflow_registry`: when `Some`, the actor-owned runtime registry is consulted first for
/// workflow resolution (enables defs registered via `RegisterWorkflow` without a restart).
/// When `session_already_started` is `true` the caller already wrote a Planning stub + emitted
/// `SessionStarted`; we skip the duplicate writes.
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_and_distribute(
    store: &mut dyn wicked_apps_core::GraphStore,
    clis: &[AgenticCli],
    problem: &str,
    entity_mode: EntityMode,
    session_id: &str,
    human_confirm: crate::domain::HumanConfirm,
    auto_deliver: bool,
    repo_ref: Option<String>,
    workdir: Option<String>,
    extra_write_roots: Vec<String>,
    extra_read_roots: Vec<String>,
    optional_read_roots: Vec<String>,
    project_graph: Option<crate::project::ProjectGraphBinding>,
    // The launcher's studio project id (BC-79), forwarded to `pre_distribute` to persist on the
    // session. `None` ⇒ a repo-only (unfiled) run.
    project_id: Option<String>,
    workflow: Option<&str>,
    emit: &mut dyn FnMut(CoreEvent),
    workflow_registry: Option<&crate::workflow::WorkflowRegistry>,
    session_already_started: bool,
    // Whether input governance is active. See pre_distribute's `governed` parameter — the call
    // site supplies this value so neither pre_distribute nor plan_and_distribute read the
    // GOV_DB_PATH thread-local internally. Pass in_process_governance().is_some() from the
    // calling thread; the sync/test path correctly gets false when GOV_DB_PATH is not set.
    governed: bool,
    // (EP-K3) The launch's judge exclusion, recorded on a session this call CREATES (no stub):
    // in the same write as the session, never a later one. A launch stub's own value is carried
    // forward instead (`session_already_started`).
    exclude_seats: Vec<String>,
    // (WT-C2) The launch's evidence root, forwarded to `pre_distribute` the same way.
    evidence_root: Option<String>,
    // (core#850) The launch's reduced-assurance opt-in, forwarded the same way.
    reduced_assurance: bool,
    // (QE acceptance) The operator's explicit skip or force, applied to the contract.
    qe_acceptance: &crate::assurance::QeOverride,
) -> anyhow::Result<Planned> {
    let mut pre = pre_distribute(
        store,
        clis,
        problem,
        entity_mode,
        session_id,
        human_confirm,
        auto_deliver,
        repo_ref,
        workdir,
        extra_write_roots,
        extra_read_roots,
        optional_read_roots,
        project_graph,
        project_id,
        workflow,
        emit,
        workflow_registry,
        session_already_started,
        governed,
        exclude_seats,
        evidence_root,
        reduced_assurance,
        qe_acceptance,
        None,
    )?;
    distribute_prepared(store, &mut pre, emit)?;
    Ok(Planned {
        session: pre.session,
        units: pre.units,
        workflow_id: pre.workflow_id,
        cli_keys: pre.cli_keys,
    })
}

pub(crate) fn distribute_prepared(
    store: &mut dyn wicked_apps_core::GraphStore,
    pre: &mut PreDistributed,
    emit: &mut dyn FnMut(CoreEvent),
) -> anyhow::Result<()> {
    // The run's launch bench (`distribute::launch_benched`, persisted on the session) is honoured
    // here as on the actor's launch route: a seat it benched is never routed a unit.
    let distributions = distribute::distribute_units_on_benched_bound(
        &pre.units,
        &pre.clis,
        &pre.session_id,
        &pre.session.benched_seats,
        &pre.session.assurance,
        // (judge starvation) As on the actor's launch route: a repo-bound launch reserves a judge seat.
        pre.session.repo_ref.is_some(),
    )?;
    apply_distributions(store, pre, distributions, emit)
}

/// Record the current worker's observation exactly once, including an attempt rejected by
/// the actor before the normal gate fold. An earlier gap remains unknown.
pub(crate) fn fold_observation(
    unit: &mut crate::domain::WorkUnit,
    evidence: &crate::workflow::UnitEvidence,
) {
    if unit.tool_cmd.is_none() && unit.observation_pending {
        match &evidence.observed_providers {
            Some(ps) => {
                for p in ps {
                    if !unit.observed_providers.contains(p) {
                        unit.observed_providers.push(p.clone());
                    }
                }
            }
            None => unit.providers_unobserved = true,
        }
        unit.observation_pending = false;
    }
}

/// Apply one unit's produced `output` (shared by both drivers): run the governance gate (creator
/// pass) + the evaluator≠creator second pass, tick the workflow cursor, persist the unit's resolved
/// status, and emit `GateDecided` + `UnitDone`/`UnitDenied`. The caller emits `UnitExecuting` BEFORE
/// the work runs. Store-writing, so it runs on the actor (single-writer) thread.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_and_finish_unit(
    actor_review: Option<(
        crate::workflow::StepStatus,
        Option<crate::validator::JudgeDecision>,
    )>,
    store: &mut dyn wicked_apps_core::GraphStore,
    unit: &mut crate::domain::WorkUnit,
    output: &str,
    workflow_id: &str,
    entity_mode: EntityMode,
    session_id: &str,
    attempt: u32,
    governed: bool,
    // (#653) Whether the runner saw the agent invoke ≥1 tool this attempt (`StepOutput.tools`
    // non-empty). A governed wrapped unit with tool activity but no proof its gate-hook ran is
    // denied `governance_unproven` by the input fold.
    tool_activity: bool,
    cli_keys: &[String],
    agent_verdict: Option<&crate::validator::AgentVerdict>,
    evidence: &crate::workflow::UnitEvidence,
    emit: &mut dyn FnMut(CoreEvent),
    db_path: Option<&str>,
) -> anyhow::Result<UnitOutcome> {
    fold_observation(unit, evidence);
    // ── PRE-RESOLVE every deny-dominant signal BEFORE the governance gate resolves the phase, so a
    //    deny drives the phase to Rejected and NO approved phase / work_output can leak past it (seam
    //    finding #2 / ADR-0003). Each signal is pure + actor-safe: the deterministic re-verify runs a
    //    fixed approved script, the agent verdict already ran OFF-THREAD (folded here), and the
    //    evaluator≠creator pass is deterministic governance.

    // (layer-1) PINNED VALIDATOR — the rev0.4 deterministic re-verify against the run's worktree. A
    // FAIL — OR the ABSENCE of a worktree (fail-closed, so the agent LLM can never lone-approve a pinned
    // phase) — denies. Pure, no LLM.
    let run_session = crate::domain::get_session(store, session_id)?;
    let workdir = run_session.as_ref().and_then(|s| s.workdir.clone());
    // (WT-C2) A walkthrough step's validator is handed its root (and the author's lint the skills
    // generation); empty for every other unit.
    let validator_env = run_session
        .as_ref()
        .map(|s| {
            crate::walkthrough::validator_env(
                s,
                unit,
                crate::walkthrough::garden_root_for(unit).as_deref(),
            )
        })
        .unwrap_or_default();

    // ── PHASE-SCOPE OBSERVABILITY (core#283, the completion-path backstop) ── A pre-build,
    // non-creator phase whose worktree contribution touches NON-documentation files jumped the
    // design-before-build ladder. Enforcement lives in `gate_hook::phase_scope_denial` (core#296),
    // which refuses the path-bearing WRITE tools at call time; the plan-time preamble is only the
    // PROMPT half and enforces nothing. This stays because the gate cannot see a `Bash` heredoc.
    // Record a WARNING onto the unit's persisted gate evidence, visible to operators, and DO NOT
    // deny: the check is a heuristic over file names, and a deny would turn it into a gate. The
    // unit (with the warning) is persisted by the `put_node` below, so the evidence rides the same
    // write as the gate's own resolution. Dedup guards a retried attempt from stacking copies.
    // (core#1390) Read on the worker thread when the payload carries it; read here otherwise.
    let scope_warning = match evidence.phase_scope.as_ref() {
        Some(read) => read.warning.clone(),
        None => crate::actor::phase_scope_warning(unit, workdir.as_deref()),
    };
    if let Some(warning) = scope_warning {
        // Log only when NEWLY recorded — a retried attempt re-derives the same warning and
        // would otherwise spam identical lines while the evidence stays unchanged (Copilot
        // review on #287).
        if !unit.scope_warnings.contains(&warning) {
            eprintln!("wicked-core: {warning}");
            unit.scope_warnings.push(warning);
        }
    }

    // (xreview r4) Whether the unit's executor seat ran this attempt: a floor re-run (`extend`,
    // `targeted`, `accept_partial`, a floor fix) and a re-judge re-read the captured output and
    // run no seat, so every layer read off a seat's work (input governance, the evaluator's own
    // verdict, the evaluator pass, the capture report) gives no fresh word.
    let seat_ran = unit
        .repo_checks
        .as_ref()
        .and_then(|r| r.requested_rerun.as_ref())
        .is_none()
        && !unit.requested_rejudge.as_ref().is_some_and(|r| !r.consumed);

    // ── (layer-0) WORKTREE GUARD (F-036) — evaluator ≠ creator held structurally. For a unit
    // whose phase declared `executes_code: false`, the worker thread compared the tree it left
    // against the baseline the actor snapshotted at dispatch (`worktree_guard`). Any non-exempt
    // change DENIES — there are no exemptions: the change under review is no longer the
    // creator's, so no verdict this unit produced can certify it. Judged FIRST — the pinned diff
    // floor below would PASS a rewritten tree (a diff exists), and the agent judge would be
    // grading the evaluator's own edit. Fail-closed: a guarded unit whose outcome is missing or
    // unverifiable is denied — a guard whose absence reads as a pass is not a guard.
    let guard_denial: Option<String> =
        if crate::worktree_guard::applies_to(unit) && workdir.is_some() {
            use crate::worktree_guard::WorktreeGuardOutcome as G;
            match &evidence.worktree_guard {
            Some(G::Clean { .. }) => None,
            Some(G::Mutated(m)) => {
                unit.worktree_mutation = Some(m.clone());
                if seat_ran {
                    crate::assurance::bom::edits::capture(
                        unit,
                        attempt,
                        m,
                        evidence.observed_providers.as_deref(),
                        crate::cli_runner::launched_identities,
                    );
                }
                // (codex/agy review on #1135) A guarded step whose edit stays in the tree (no
                // restore) authored it: its seat and binaries are stamped NOW, before a reassign
                // can replace the only reference to it (`assigned_cli`).
                if !m.restored
                    && unit.tool_cmd.is_none()
                    && !m.before.tree.is_empty()
                    && !m.after.tree.is_empty()
                    && m.before.tree != m.after.tree
                    && !m.changed.is_empty()
                {
                    if let Some(seat) = unit.assigned_cli.clone() {
                        let binaries = crate::cli_runner::launched_identities(
                            &seat,
                            unit.assigned_invocation.clone(),
                        );
                        crate::domain::stamp_author(unit, seat, binaries);
                    }
                }
                emit(CoreEvent::EvaluatorMutatedWorktree {
                    session: session_id.to_string(),
                    ord: unit.ord,
                    attempt,
                    cli: unit.assigned_cli.clone().unwrap_or_default(),
                    phase: unit.phase_id().unwrap_or_default().to_string(),
                    before_tree: m.before.tree.clone(),
                    after_tree: m.after.tree.clone(),
                    head_moved: m.head_moved,
                    changed: m.changed.clone(),
                    restored: m.restored,
                    restore_error: m.restore_error.clone(),
                });
                // core#431 (F-3R2-010): the worker thread already put the creator's tree back
                // (`cli_runner::run_unit_and_judge` → `worktree_guard::restore_creator_tree`);
                // record WHAT was discarded so the ledger and the studio can show it.
                if m.restored {
                    emit(CoreEvent::WorktreeRestored {
                        session: session_id.to_string(),
                        ord: unit.ord,
                        attempt,
                        cli: unit.assigned_cli.clone().unwrap_or_default(),
                        phase: unit.phase_id().unwrap_or_default().to_string(),
                        tree: m.before.tree.clone(),
                        head: (m.head_moved && !m.before.head.is_empty())
                            .then(|| m.before.head.clone()),
                        discarded: m.changed.clone(),
                        suggestion_ref: m.suggestion_ref.clone(),
                    });
                }
                m.denies()
                    .then(|| crate::worktree_guard::denial_reason(unit, m))
            }
            Some(G::Unverifiable(why)) => Some(format!(
                "worktree guard could not re-verify that this `executes_code: false` phase left \
                 the tree unchanged: {why} (fail-closed — an unverifiable guard is treated as a \
                 mutation, never as clean)"
            )),
            None => Some(
                "worktree guard did not run for this `executes_code: false` phase — the result \
                 reached the gate without the guard's outcome (fail-closed: a guarded unit is \
                 never assumed to have left the tree alone)"
                    .to_string(),
            ),
        }
        } else {
            None
        };

    // (core#1418) Run off the actor before the fold when it could be, and applied only when it ran
    // on exactly the inputs this fold would hand it; otherwise run here, as always (fail-closed:
    // a failure denies).
    let det_denial = match evidence.pinned_validator.as_ref().filter(|r| {
        unit.validator.as_ref() == Some(&r.validator)
            && r.workdir == workdir
            && r.db_path.as_deref() == db_path
            && r.env == validator_env
    }) {
        Some(read) => read.denial.clone(),
        None => pinned_validator_denial_with_env(
            unit,
            workdir.as_deref().map(std::path::Path::new),
            db_path,
            &validator_env,
        ),
    };

    // (F-7R2-006 / review RT-1 / F-7R3-001) A judge seat that REFUSED while this unit's judge
    // rotated — an authentication failure, a quota refusal, a binary that could not start — is
    // BENCHED for the run under its own reason, persisted on the session so the next unit's
    // judge, the failover ladder and the triage judge all skip it. `judge_refusals` carries every
    // refusal with its cause; `judge_auth_refusals` (authentication only) is read too, for a
    // payload from a serializer without the newer field.
    let mut judge_benches: Vec<(String, String, Option<i64>)> = evidence
        .judge_refusals
        .iter()
        .map(|r| (r.seat.clone(), r.reason.clone(), r.reset_at))
        .collect();
    for seat in &evidence.judge_auth_refusals {
        if !judge_benches.iter().any(|(s, _, _)| s == seat) {
            judge_benches.push((
                seat.clone(),
                wicked_council::types::SeatFailureReason::NotLoggedIn
                    .as_str()
                    .to_string(),
                None,
            ));
        }
    }
    if !judge_benches.is_empty() {
        if let Ok(Some(mut session)) = crate::domain::get_session(&*store, session_id) {
            // (review F3 on #452) The ballot ledger's rule, applied to a transcript: a
            // quota-class refusal benches only a seat with NO successful unit in this run;
            // sign-in / missing binary on first occurrence. A token this build does not know (a
            // newer serializer) benches as written — deny wins.
            let units = crate::domain::session_units(&*store, session_id).unwrap_or_default();
            let mut changed = false;
            let mut newly_benched: Vec<CoreEvent> = Vec::new();
            for (seat, token, reset_at) in judge_benches {
                let why = match wicked_council::types::SeatFailureReason::from_token(&token) {
                    Some(reason) => crate::domain::transcript_bench_reason(
                        reason,
                        crate::domain::seat_succeeded_in_run(&units, &seat),
                    ),
                    None => Some(token),
                };
                let Some(why) = why else {
                    eprintln!(
                        "wicked-core: judge seat '{seat}' refused on unit {} but has a successful \
                         unit in this run — not benched (F-7R3-001)",
                        unit.ord
                    );
                    continue;
                };
                // (PRODUCT-WORKS J4) A quota bench lifts at the provider's reset time when the
                // refusal stated one; `bench_seat` stamps the backoff otherwise.
                let quota = crate::seat_bench::quota_class(&why);
                if crate::domain::bench_seat(
                    &mut session.benched_seats,
                    crate::domain::BenchedSeat {
                        cli: seat.clone(),
                        reason: why.clone(),
                        source: "judge".to_string(),
                        governed_only: false,
                        benched_until: reset_at.filter(|_| quota),
                        strikes: u32::from(quota),
                        replaced: None,
                    },
                ) {
                    changed = true;
                    let benched_until_ms =
                        crate::seat_bench::until_of(&session.benched_seats, &seat);
                    // The bench on the wire, once (see `CoreEvent::SeatBenched`) — emitted only
                    // after the session write below, so no frame claims a bench the store lacks.
                    newly_benched.push(CoreEvent::SeatBenched {
                        session: session_id.to_string(),
                        ord: unit.ord,
                        cli: seat,
                        reason: why,
                        source: "judge".to_string(),
                        benched_until_ms,
                    });
                }
            }
            if changed {
                put_node(store, session.to_node())?;
            }
            for ev in newly_benched {
                emit(ev);
            }
        }
    }

    // ── (layer-1b) REPO CHECKS FLOOR (F-039) — for the def's code-verifying unit the worker
    // thread ran the repository's OWN checks in the worktree (`repo_checks`); their exit codes are
    // the deterministic evidence this gate rests on, not the seat's account of having run them.
    // The report is persisted on the unit and emitted whole (tails included) before the gate's
    // depth event. A failing check denies (source `repo_checks`). Fail-closed on a missing report
    // for a unit the floor governs — unless the guard already denied, in which case the checks
    // were deliberately not run over a rewritten tree and the guard's denial is the honest one.
    let guard_denied = guard_denial.is_some();
    // (F-7R2-005) The DEFAULT floor — a unit that changed its tree WITHOUT a declared
    // `verified_evidence` phase — on a host where no OS write boundary can be armed: the checks
    // are NOT run (the doctrine: never run repo-controlled scripts unsandboxed), the report says
    // so (`repoChecksEvaluated` with `checks: []` and the sandbox error), and the gate DISCLOSES
    // it instead of denying — the deterministic layer is absent (`ungatedReason` names the
    // cause), the judge still gates. The DECLARED floor keeps its fail-closed denial: a def that
    // asked for re-verification does not get a pass on a host that cannot re-verify.
    // (core#2164) Only that MISSING-BOUNDARY refusal. An environment refusal (no disk) denies with
    // the floor's own reason, so the gate parks at `floor_not_run` (retry or stop); a stop denies
    // too, through `denial_reason`, at the floor gate. Disclosing them let a rework whose last
    // floor failed pass on its other layers alone.
    // (core#469) The denial carries its SOURCE beside the reason: a floor that did not FINISH (a
    // check hit its bound) is booked under `repo_checks_timeout`, never `repo_checks` — the gate
    // keys on it to offer extend / targeted / accept instead of retry-the-same-tree.
    // (core#544) CARRIED FORWARD: a default-floor unit whose attempt left the tree exactly as it
    // was dispatched, on a tree this unit's LAST floor already judged (`RepoChecksReport::tree`
    // equals the dispatch baseline — the worker thread re-runs the checks on any other tree).
    // That verdict stands for this attempt: a `request_changes` or approve-retry that changes
    // nothing can no longer read as "no checks apply" and admit the tree the floor failed.
    // The one exception is an operator retry of the escalated unit (`RepoChecksReport::recheck`,
    // armed by `actor::arm_operator_recheck`): the worker thread re-ran the checks on this same
    // tree, so `evidence.repo_checks` is fresh and nothing is carried.
    let carried: Option<crate::repo_checks::RepoChecksReport> = (evidence.repo_checks.is_none()
        && evidence.tree_changed == Some(false)
        && unit.default_floor
        && !guard_denied)
        .then(|| {
            let baseline_tree = unit.worktree_baseline.as_ref().map(|b| b.tree.as_str());
            unit.repo_checks
                .clone()
                .filter(|r| r.tree.is_some() && r.tree.as_deref() == baseline_tree)
        })
        .flatten();
    // (F-7R2-005, core#1873) …and the same refusal CARRIED to an attempt that left the tree as
    // it was (a judge-only re-run, a retry with no edit): the floor still did not run on this tree,
    // so it is disclosed again, never turned into a denial on the re-run. Without this a re-judge
    // on a host with no OS write boundary denied `repo_checks` where the attempt that ran did not.
    // (core#1854 D1) Only the MISSING-BOUNDARY refusal is carried as a disclosure. Any other
    // refusal (no disk, a stop, a runner that could not start) of an operator retry, extend or
    // targeted run overwrites a failed report on the same tree; carrying it as a disclosure would
    // pass a tree whose checks failed.
    let default_floor_refused_unsandboxed = !unit.repo_checks_floor
        && ((evidence.tree_changed == Some(true)
            && evidence
                .repo_checks
                .as_ref()
                .is_some_and(crate::repo_checks::RepoChecksReport::missing_boundary_refusal))
            || carried
                .as_ref()
                .is_some_and(crate::repo_checks::RepoChecksReport::missing_boundary_refusal));
    // (DES-QE-EVERY-SEAT §3.2, codex r1 on the code) A floor-fix attempt's fixing seat, read
    // BEFORE a fresh floor report replaces the request that names it.
    let floor_fixer: Option<String> = unit
        .repo_checks
        .as_ref()
        .and_then(|r| r.requested_rerun.as_ref())
        .and_then(|q| q.fix.as_ref())
        .map(|f| f.seat.clone());
    // (rejudge) Whether this attempt ran no seat on a floor re-run (no fix), read for the same
    // reason: such an attempt keeps a consumed re-judge's basis.
    let floor_only_rerun = unit
        .repo_checks
        .as_ref()
        .and_then(|r| r.requested_rerun.as_ref())
        .is_some_and(|q| q.fix.is_none());
    // The operator retry's re-run (`RepoChecksReport::recheck`), read BEFORE the fresh report
    // replaces the one that armed it: `(reason, the replaced outcome, the tree it judged)`.
    let recheck: Option<(String, &'static str, Option<String>)> =
        unit.repo_checks.as_ref().and_then(|r| {
            r.recheck
                .clone()
                .map(|why| (why, r.outcome(), r.tree.clone()))
        });
    // (operator ruling 2026-10-21, xreview r1) Whether this attempt's floor denial is the unit's
    // LAST result carried onto an unchanged tree: then the judge does not re-run either
    // (`cli_runner` arms the default judge only on a changed or unfloored tree), so the layers
    // that denied behind the floor last time still stand — read before this fold replaces them.
    let mut floor_carried = false;
    let prior_denials_behind = unit.denials_behind.clone();
    // (xreview r2) The tree the unit's LAST floor result judged, read before a fresh report
    // replaces it: an attempt on the same tree that did not re-ask a layer (an operator retry
    // re-runs the checks, never the default judge) leaves that layer's last word standing.
    let prior_floor_tree = unit.repo_checks.as_ref().and_then(|r| r.tree.clone());
    // (core#1168, core#1186) An operator's floor override carried onto this floor's failure.
    let mut carried_override: Option<crate::assurance::OperatorJudgment> = None;
    // The phase of a unit of this run, for a carried override's label ("from fix (unit 3)").
    // Read only when a failed floor result could carry one.
    let run_units = if evidence.repo_checks.as_ref().is_some_and(|r| !r.passed)
        || carried.as_ref().is_some_and(|r| !r.passed)
    {
        crate::domain::session_units(store, session_id).unwrap_or_default()
    } else {
        Vec::new()
    };
    let phase_of = |ord: u32| -> Option<String> {
        run_units
            .iter()
            .find(|u| u.ord == ord)
            .and_then(|u| u.phase_id().map(str::to_string))
    };
    let mut creator_paths = None;
    let checks_denial: Option<(&'static str, String)> = match &evidence.repo_checks {
        Some(report) => {
            unit.repo_checks = Some(report.clone());
            let verify_floor = unit.repo_checks_floor || crate::deliver_lift::is_deliver_unit(unit);
            if !verify_floor {
                // (core#1418) Diffed off the actor when the trees are the ones read there.
                creator_paths = match evidence.creator_paths.as_ref().filter(|c| {
                    unit.worktree_baseline
                        .as_ref()
                        .is_some_and(|b| b.tree == c.baseline_tree)
                        && report.tree.as_deref() == Some(c.after_tree.as_str())
                }) {
                    Some(read) => read.paths.clone(),
                    None => creator_changed_paths(unit, workdir.as_deref(), report),
                };
            }
            let (changed, changed_truncated) = creator_paths.clone().unwrap_or_default();
            emit(CoreEvent::RepoChecksEvaluated {
                session: session_id.to_string(),
                ord: unit.ord,
                attempt,
                passed: report.passed,
                criterion: crate::repo_checks::CRITERION.to_string(),
                checks: report.checks.clone(),
                skipped: report.skipped.clone(),
                sandbox_level: report.sandbox_level.clone(),
                sandbox_error: report.sandbox_error.clone(),
                detect_error: report.detect_error.clone(),
                outcome: report.outcome().to_string(),
                // (L1↔L2 contract, review-L2-505 / DES-L2 §4) The deliver TOOL unit runs the
                // VERIFY floor over the tree it ships — its frame reads `verify`, never
                // `creator`, exactly like a declared `repo_checks_floor` phase.
                floor: if verify_floor {
                    crate::repo_checks::FloorStage::Verify
                } else {
                    crate::repo_checks::FloorStage::Creator
                }
                .as_wire()
                .to_string(),
                claim: report.claim.clone(),
                env: report.env.clone(),
                changed,
                changed_truncated,
                reused_from: report.reused_from.clone(),
                floor_runner: report.runner.clone().map(Box::new),
            });
            // The re-run an operator retry armed, on the SAME tree the replaced result
            // judged: said on the wire beside the fresh frame, so the gate history holds both
            // results. The fresh report alone decides the gate below (deny-dominant).
            if let Some((reason, previous_outcome, tree)) = recheck
                .as_ref()
                .filter(|(_, _, t)| t.is_some() && *t == report.tree)
            {
                emit(CoreEvent::FloorRecheck {
                    session: session_id.to_string(),
                    ord: unit.ord,
                    attempt,
                    reason: reason.clone(),
                    tree: tree.clone(),
                    previous_outcome: previous_outcome.to_string(),
                    outcome: report.outcome().to_string(),
                    passed: report.passed,
                });
            }
            // (J4) A floor that resumed one a daemon restart interrupted says what it reused.
            if let Some(r) = &report.resumed {
                emit(CoreEvent::FloorResumed {
                    session: session_id.to_string(),
                    ord: unit.ord,
                    attempt,
                    from_attempt: r.from_attempt,
                    tree: report.tree.clone(),
                    reused: r.reused.clone(),
                    restarted: r.restarted.clone(),
                });
            }
            if default_floor_refused_unsandboxed {
                eprintln!(
                    "wicked-core: unit {} changed the worktree tree but the default repo-checks \
                     floor could not run ({}); disclosed as UNGATED on the deterministic layer, \
                     not denied (F-7R2-005)",
                    unit.ord,
                    floor_refusal_advice(Some(report))
                );
                None
            } else if let Some(carry) = (!report.passed
                    && !crate::deliver_lift::is_deliver_unit(unit)
                    && unit.tool_cmd.is_none()
                    // An operator's explicit re-run asks for a fresh word on this tree.
                    && recheck.is_none())
            .then(|| {
                carried_floor_override(
                    run_session.as_ref(),
                    session_id,
                    unit,
                    attempt,
                    report,
                    false,
                    &phase_of,
                )
            })
            .flatten()
            {
                // (core#1168, core#1186) The operator already overrode this failure on this
                // tree and base: the very result this verify floor reused, or a result whose
                // failing tests include every one failing here. The override stands, labelled
                // as carried; nothing is asked again.
                eprintln!(
                    "wicked-core: unit {} floor: {} — {}",
                    unit.ord,
                    carry
                        .floor_override
                        .as_ref()
                        .map(|f| f.label.as_str())
                        .unwrap_or_default(),
                    report.summary()
                );
                carried_override = Some(carry);
                None
            } else {
                (!report.passed).then(|| {
                    (
                        report.denial_source(),
                        format!(
                            "{}{}",
                            no_change_contradicted_note(output, evidence),
                            report.denial_reason()
                        ),
                    )
                })
            }
        }
        None if unit.repo_checks_floor
            && unit.tool_cmd.is_none()
            && workdir.is_some()
            && guard_denial.is_none() =>
        {
            Some((
                crate::repo_checks::DENIAL_SOURCE,
                format!(
                    "repo checks floor did not run for this verified_evidence phase: {} — \
                         the result reached the gate without the engine's own check evidence \
                         (fail-closed)",
                    crate::repo_checks::CRITERION
                ),
            ))
        }
        None if carried.as_ref().is_some_and(|r| !r.passed)
            && !default_floor_refused_unsandboxed =>
        {
            floor_carried = true;
            let r = carried.as_ref().expect("checked");
            // (core#1186) The rework left the tree unchanged and the operator already
            // overrode this failure on it: the override stands (carried, labelled) — only
            // when nothing else denied behind that floor last time (the judge does not run
            // again on an unchanged tree, so its last word must have been clear).
            let carry = prior_denials_behind
                .as_ref()
                .is_some_and(|b| b.is_empty())
                .then(|| {
                    carried_floor_override(
                        run_session.as_ref(),
                        session_id,
                        unit,
                        attempt,
                        r,
                        true,
                        &phase_of,
                    )
                })
                .flatten();
            if let Some(carry) = carry {
                eprintln!(
                    "wicked-core: unit {} floor on the unchanged tree: {} — {}",
                    unit.ord,
                    carry
                        .floor_override
                        .as_ref()
                        .map(|f| f.label.as_str())
                        .unwrap_or_default(),
                    r.summary()
                );
                carried_override = Some(carry);
            }
            carried_override.is_none().then(|| {
                (
                    r.denial_source(),
                    format!(
                        "the rework left the tree unchanged; this unit's last floor result on \
                         this tree stands ({}): {}",
                        r.outcome(),
                        r.denial_reason()
                    ),
                )
            })
        }
        // (F-7R2-005) The DEFAULT floor: an agent unit that CHANGED the tree it was handed owes
        // the repository's own checks — a changed tree with no report is the same fail-closed
        // shape as a declared floor whose report never arrived.
        None if evidence.tree_changed == Some(true)
            && unit.tool_cmd.is_none()
            && workdir.is_some()
            && guard_denial.is_none() =>
        {
            Some((
                crate::repo_checks::DENIAL_SOURCE,
                format!(
                    "repo checks floor did not run although unit {} changed the worktree \
                         tree: {} — the result reached the gate without the engine's own check \
                         evidence (fail-closed, F-7R2-005)",
                    unit.ord,
                    crate::repo_checks::CRITERION
                ),
            ))
        }
        None => None,
    };
    unit.changed_code = changed_code(
        unit.changed_code,
        evidence.tree_changed,
        creator_paths.as_ref().map(|(paths, _)| paths.as_slice()),
        creator_paths.as_ref().is_some_and(|(_, cut)| *cut),
    );
    // (DES-STUDIO-COCKPIT-001 §3 B1) Capture the layer-1 (deterministic) pass NOW, before the
    // denials are moved into the deny-dominance fold below, so `GateEvaluated` can carry the
    // depth. Both deterministic instruments count: the pinned validator and the repo checks.
    let deterministic_pass = det_denial.is_none() && checks_denial.is_none();

    // (layer-2) AGENT VALIDATOR — fold the OFF-THREAD semantic verdict (actor::dispatch_unit's closure
    // ran `claude -p`; here we only interpret its `(pass, reasoning)` via `combine_verdict`). An agent
    // REJECT denies; the agent can never be the SOLE approver. `None` ⇒ no pinned validator.
    let agent_denial = agent_verdict_denial(agent_verdict);
    // (core#850, EX-02) The run's assurance contract. A judge the unit WANTED but could not
    // convene (no seat distinct from the work's author) is a HOLD when the contract requires the
    // judge: the gate denies under `judge_unavailable` (approve = the operator judges, core#969),
    // never a deterministic-only approve. A `reduced` run keeps the disclosed skip.
    let mut assurance = run_session
        .as_ref()
        .map(|s| s.assurance.clone())
        .unwrap_or_default();
    let folded = fold_stand_in_judges(
        store,
        session_id,
        unit,
        attempt,
        agent_verdict,
        actor_review,
        evidence,
        &mut assurance,
        emit,
    )?;
    let evidence = folded.as_ref();
    // (DES-STANDIN-001 §3.6, §3.8) On a stand-in-aware run with no consent, the missing judge is
    // the `stand_in_needed` hold (grant a stand-in, sign a helper in and retry, or reject), never
    // the reduced offer.
    // A pinned and a default judge both take a stand-in (`standin::judge_offer`, coord F1 on
    // #1854), so either one's hold is the stand-in hold.
    let stand_in_hold = crate::standin::active(&assurance)
        && !crate::standin::can_route(&assurance, crate::standin::Role::Judge)
        && unit.tool_cmd.is_none();
    // (T-R12) …and so is a judge whose every seat failed as a seat (lost during the run, no
    // fallback): a verdict-less answer stays the human's, as today.
    let agent_denial = agent_denial.map(|(source, why)| {
        let lost = agent_verdict
            .and_then(|v| v.seat_failure.as_deref())
            .is_some_and(|f| !f.contains(crate::validator::JUDGE_NO_VERDICT));
        if stand_in_hold && lost && source == crate::domain::DENIAL_SOURCE_JUDGE_UNAVAILABLE {
            (crate::standin::DENIAL_SOURCE_STAND_IN_NEEDED, why)
        } else {
            (source, why)
        }
    });
    let judge_hold = evidence
        .judge_skipped
        .as_ref()
        .filter(|_| agent_verdict.is_none() && assurance.enforces(crate::assurance::JUDGE))
        .map(|why| {
            if stand_in_hold {
                return crate::domain::UnitDenial::new(
                    crate::standin::DENIAL_SOURCE_STAND_IN_NEEDED,
                    judge_stand_in_hold_reason(why),
                );
            }
            crate::domain::UnitDenial::new(
                crate::domain::DENIAL_SOURCE_JUDGE_UNAVAILABLE,
                format!(
                    "the run requires a judge ({}) and none could run: {why}. Approve to judge \
                     the work yourself (or sign a judge seat distinct from the work's author in \
                     and relaunch, or relaunch with reduced assurance, disclosed)",
                    crate::assurance::JUDGE
                ),
            )
        });

    // (DES-L1 PR-1A, D-9 — core#488 / F-RC1-131) EVALUATOR VERDICT — the reviewer's OWN stated
    // verdict, read from THIS unit's output (which the fold already holds). Until now the only
    // parser was the layer-2 judge's over the CREATOR's cold output: an Evaluator-role unit that
    // wrote `VERDICT: FAIL` had its words recorded and the run shipped the tree anyway. Same
    // predicate as the prompt line the seat was handed (`assumptions::EVALUATOR_VERDICT_CONVENTION`
    // via `execute_wrapped::skill_prompt`): an Evaluator AGENT unit — never a scripted `tool_cmd`
    // step (it emits no verdict) and never an engine-internal judge/triage unit. The LAST
    // `VERDICT[:=]` line wins and PASS is the only pass (des-adjudicated §4.1: no alias table);
    // FAIL, any other token and a MISSING line all deny INTO THE HUMAN GATE (the existing
    // `escalate_denied_unit` → `gateEscalated{condition: verdict_not_pass, denialSource:
    // evaluator_verdict}`), never `sessionFailed`. Creator/Neutral/Tool units are not parsed
    // (`evaluatorVerdict: null` on the wire).
    let evaluator_verdict = (unit.role == crate::workflow::PhaseRole::Evaluator
        && unit.tool_cmd.is_none()
        && !crate::execute_wrapped::is_engine_internal(unit))
    .then(|| crate::validator::parse_evaluator_verdict(output));
    // (core#2230) A review the operator landed over carried items does not fail its unit again for
    // those same items: a re-raise is a note (they stay on the unit as carried), the decision
    // standing for the unit's run. Any other FAIL item, or a changed criterion, judges as ever.
    let inherits = evaluator_verdict
        .as_ref()
        .filter(|v| !v.pass && v.token.as_deref() == Some("FAIL"))
        .zip(crate::domain::get_session(store, session_id).ok().flatten())
        // (core#2256) …and only on the very tree the decision was ruled on.
        .filter(|_| {
            unit.carried_tree.is_some()
                && unit.carried_tree.as_deref()
                    == unit.worktree_baseline.as_ref().map(|b| b.tree.as_str())
        })
        .is_some_and(|(v, s)| {
            crate::review_context::inherited_carried(
                &unit.carried_keys,
                &unit.carried_items,
                &s.problem,
                &s.intent_amendments,
                &v.findings,
            )
        });
    // The carried items stay as the operator landed them: a re-raise is a note, never a rewrite.
    let evaluator_verdict_denial = evaluator_verdict
        .as_ref()
        .filter(|v| !v.pass && !inherits)
        .map(|v| {
            let mut d = crate::domain::UnitDenial::new("evaluator_verdict", v.denial_reason());
            d.findings_trimmed = v.findings_trimmed;
            d
        });
    // (core#1674) SEAT REFUSALS — a step that writes code whose own seat layer (its CLI sandbox, a
    // read-only mount, file permissions) refused writes inside its work tree it never made
    // afterwards did not do its work as built. No engine hook saw those refusals (they are not in
    // the decisions log), so without this a later check was the first to find the missing work.
    // Read only for the attempt the seat ran (a re-judge or floor re-run keeps the last word).
    let seat_refused_denial = (seat_ran && crate::execute_wrapped::writes_code(unit))
        .then(|| crate::tool_activity::seat_refusals(session_id, unit.ord, attempt))
        .filter(|r| !r.is_empty())
        .map(|r| {
            crate::domain::UnitDenial::new(
                crate::domain::DENIAL_SOURCE_SEAT_REFUSED,
                seat_refused_reason(&r),
            )
        });
    // (BC-80, core#535) CAPTURE REPORT — the output-marker deny layer for a phase that declared
    // `requires_capture_report`. A capture run whose skill loads and never runs produced 0
    // proposals and reported `completed`: nothing in the fold could tell that apart from a repo
    // with nothing worth capturing. The marker is the difference, so a missing one DENIES (into
    // the human gate, like every other fold denial — `escalate_denied_unit` reaches
    // `AwaitingHuman` even on `gate: auto`), as do a failed submission and proposals derived but
    // never submitted. An honest `0/0/0` passes. Counts are persisted on the unit below, whichever
    // way it went, so `GET /runs/:id` carries the evidence.
    let (capture_report, capture_denial) = if unit.requires_capture_report {
        let (report, reason) = crate::validator::capture_report_denial(output);
        (
            report,
            reason.map(|r| crate::domain::UnitDenial::new("capture_report", r)),
        )
    } else {
        (None, None)
    };
    // The wire token (`gateEvaluated.evaluatorVerdict`): the decisive line's token for a unit the
    // layer read; `None` for every other unit AND for an Evaluator unit that wrote no verdict line
    // (that case denies with the contract text as its reason — the denial is the twin).
    let evaluator_verdict_token = evaluator_verdict.as_ref().and_then(|v| v.token.clone());

    // (evaluator≠creator) a SECOND governance pass with a DISTINCT evaluator identity whose verdict now
    // GATES (finding #9 — previously discarded). For an Evaluator-role unit it reviews the COLD output
    // of the most recent prior Creator (real artifact-passing, finding #8 on the governance claim);
    // Neutral/Creator units keep the generic per-unit second pass. Falls back to own `output` when there
    // is no prior creator/output, so behavior never regresses. Deterministic governance — actor-safe.
    let assigned_cli = unit
        .assigned_cli
        .clone()
        .unwrap_or_else(|| "claude".to_string());
    let collection_scope = resolve_scope(entity_mode, session_id, &unit.id);
    let evaluator_cli = next_cli_in_roster(&assigned_cli, cli_keys);
    // Was EVAL_AT_BASE + ord + 1_000_000 — a timestamp field used as a namespace (FINDING-017).
    let eval_at = crate::clock::eval_now();
    let review_output = if unit.role == crate::workflow::PhaseRole::Evaluator {
        creator_output_for(store, session_id, unit.ord).unwrap_or_else(|| output.to_string())
    } else {
        output.to_string()
    };
    // (core#850, EX-05) An evaluator pass that could not RUN (a policy store that would not read,
    // a claim that would not persist) is a structured denial below — never an absent layer the
    // gate approves without.
    let (eval, eval_error, evaluator_denial) = evaluator_layer(
        execute::evaluate_unit(
            store,
            unit,
            &review_output,
            &evaluator_cli,
            &collection_scope,
            &crate::scope::unit_phase(unit.ord),
            eval_at,
        ),
        &evaluator_cli,
        unit.ord,
    );
    let evaluator_claim_id = eval.as_ref().map(|e| e.claim_id.clone());
    // (S2) The evaluator≠creator second-pass result, surfaced on `GateEvaluated` so the denying layer is
    // visible: `Some(false)` when this layer denied (det may still have passed + no agent judge ran),
    // `Some(true)` when it approved, `None` when it did not run.
    let evaluator_pass = eval.as_ref().map(|e| e.approved);
    // (FINDING-025) The policies that second pass actually applied. `evaluator_pass` is vacuously
    // true when none did — the policy engine runs on every unit and default-allows on an empty
    // selection — so this is what lets a consumer tell an ENFORCED pass from an UNGATED one.
    let evaluator_policies = eval
        .as_ref()
        .map(|e| e.policies.clone())
        .unwrap_or_default();

    // (input governance — DES-OUTGOV-003 §1) Fold this unit's INPUT-hook decisions into the SAME
    // deny-dominant gate rather than a competing phase resolver: read the run's decisions log, conform
    // each of THIS phase's claims as durable evidence, and surface any Deny. Inert (`None`) for
    // ungoverned / sync runs (no decisions log written). A denied tool-call thus drives the unit gate
    // Rejected → the run Failed through the UNCHANGED completion path.
    // `governed` is the RUNNER's authority (it armed the hook + wrote the marker), NOT a derivation from
    // unit properties — so a claude-assigned STUB/test unit (which never armed) is never false-denied for
    // a missing log. It gates evidence-integrity fail-closure: a governed unit whose armed marker is
    // missing (erased/never-fired) DENIES; an ungoverned unit's fold is inert.
    // (core#716) Whether the unit's DETERMINISTIC floor ran AND passed on this attempt: its pinned
    // validator passed, or the repository's checks RAN (at least one check — a report with no
    // detected check is no floor) and passed, fresh or carried forward on this very tree. With
    // it, a blocked filesystem-boundary write (a call refused before it ran) is disclosed, not a
    // denial: the floor re-derived the work from the tree, and the write-root witness still denies
    // a write that escaped. No floor, a vacuous one, or a failing one keeps the blocked write
    // unit-fatal.
    let checks_passed_for_fold = evidence
        .repo_checks
        .as_ref()
        .or(carried.as_ref())
        .is_some_and(|r| r.passed && !r.checks.is_empty());
    let floor_passed =
        deterministic_pass && !guard_denied && (unit.validator.is_some() || checks_passed_for_fold);
    // (j4-gates) …and the same when the repository's checks RAN and FAILED: the unit is already
    // denied by its floor, the refused call changed nothing that floor judged, and letting it deny
    // too only took the floor gate's own answers away (rig run 1940f173: one refused write turned a
    // failed floor into "a tool call was denied", with no operator judgment). The refusal is
    // disclosed beside the floor result (`workerToolCallDenied`), never instead of it.
    let checks_failed_for_fold = checks_denial.is_some()
        && evidence
            .repo_checks
            .as_ref()
            .or(carried.as_ref())
            .is_some_and(|r| {
                !r.passed
                    && !r.checks.is_empty()
                    && r.sandbox_error.is_none()
                    && r.detect_error.is_none()
            });
    let floor_judged = floor_passed || (!guard_denied && checks_failed_for_fold);
    let hook_denial = crate::gate_hook::fold_input_denial_after_floor(
        store,
        session_id,
        attempt,
        &crate::scope::unit_phase(unit.ord),
        governed,
        tool_activity,
        floor_judged,
    )?;
    // (DES-QE-EVERY-SEAT, codex r1 on the code) Each engine-run QE reviewer turn wrote its OWN
    // decisions log: folded as that turn's alone (its carrier, its hook proof, its claims), so one
    // turn's proof never masks the other's missing one. The first denial among them stands beside
    // the executor's.
    let mut qe_hook_denial: Option<crate::domain::UnitDenial> = None;
    for t in evidence.qe_review.iter().flat_map(|r| r.attempts.iter()) {
        if t.session.is_empty() {
            continue;
        }
        // The log of the attempt the turn RAN in: a floor re-run carries an earlier attempt's
        // review (codex r2 on the code).
        let log = crate::gate_hook::qe_review_decisions_path(session_id, t.attempt, &t.session);
        let denial = crate::gate_hook::fold_input_denial_in(
            store,
            &log,
            &crate::scope::unit_phase(unit.ord),
            t.governed,
            t.tool_activity,
            floor_judged,
        )?;
        qe_hook_denial = standing_first(qe_hook_denial, denial);
        // Disclosed under the reviewer's own seat, as the executor's record is under its own —
        // only for a turn of THIS attempt (a carried review was disclosed when it ran).
        if t.attempt == attempt {
            let mut seat = unit.clone();
            seat.assigned_cli = Some(t.seat.clone());
            disclose_hook_record_in(&log, session_id, attempt, &seat, t.governed, emit);
        }
    }
    // (core#1562) A standing denial wins over one whose only causes were refused before they ran,
    // so a reviewer turn's policy deny is never masked by the executor's discounted refusal.
    let hook_denial = standing_first(hook_denial, qe_hook_denial);
    // Capture whether the hook denied NOW, before `hook_denial` is moved into the deny-dominance
    // fold below and its source identity is lost in `validator_denial`. The actor uses this flag to
    // block HumanConfirmIf routing on hook vetoes (a hook-sourced deny must hard-fail the run, not
    // escalate to human review).
    let hook_denied = hook_denial.is_some();

    // (EVT-008 / DES-MCP-TOOLS-001 §4.4) The attempt's decisions-log disclosures — the brokered
    // MCP refusals for EVERY unit and, for a governed one, the hook's refusals and one
    // `governanceHookFired` per recorded call — ride `disclose_hook_record` below (core#743: the
    // same helper the terminal backstop calls for an attempt that never folds).
    // (core#716) A blocked filesystem-boundary WRITE the fold did NOT deny on, because the unit's
    // floor passed (`fold_input_denial_after_floor`): disclosed here with the tool named, exactly
    // as an advisory refusal is — never silently dropped. Read off the same log the fold read, for
    // every unit the fold discounted one on (governed by its runner or not, as the fold is).
    if floor_judged {
        for rec in crate::gate_hook::collect_hook_decisions(
            session_id,
            attempt,
            &crate::scope::unit_phase(unit.ord),
        ) {
            if let Some((reason, command)) = rec.boundary_write_refusal() {
                emit(CoreEvent::WorkerToolCallDenied {
                    session: session_id.to_string(),
                    ord: unit.ord,
                    attempt,
                    cli: unit
                        .assigned_cli
                        .clone()
                        .unwrap_or_else(|| "claude".to_string()),
                    carrier: rec
                        .carrier
                        .clone()
                        .unwrap_or_else(|| crate::gate_hook::CARRIER_WRAPPED_CLI.to_string()),
                    role: crate::write_posture::role_wire(unit.role).to_string(),
                    tool: rec.tool_name.clone(),
                    command,
                    reason,
                    remedy: if floor_passed {
                        crate::gate_hook::BOUNDARY_WRITE_AFTER_FLOOR_NOTE
                    } else {
                        crate::gate_hook::BOUNDARY_WRITE_BESIDE_FAILED_FLOOR_NOTE
                    }
                    .to_string(),
                });
            }
        }
    }
    disclose_hook_record(session_id, attempt, unit, governed, emit);

    // DENY-DOMINATES ordering: deterministic re-verify, the evaluator's own verdict, agent judge,
    // evaluator pass, input governance. Each layer is wrapped as a STRUCTURED denial naming its
    // source (usability review #1); the hook layer already carries claim id / rule ids / denied
    // tool from the decisions log. The worktree guard leads: a rewritten tree invalidates every
    // verdict rendered over it. The evaluator's own verdict sits after the floors and BEFORE the
    // judge (DES-L1 review Q2): when both deny, the reviewer's findings — not the judge's prose —
    // name the gate and feed the rework; deny-dominant either way.
    // (core#850, EX-01) The contract checked against the FACT, not only at distribution: a
    // Review/Test unit that ran on a seat that built the work it checks — a dead-seat gate's
    // provisional seating, an operator's reassignment — denies when the run requires a distinct
    // evaluator, under the dead-seat class (reassign it to a distinct seat, or relaunch reduced).
    // (DES-STANDIN-001 §3.2) A review on one of the run's own consented stand-ins is checked by a
    // stand-in BY DESIGN: it shares its base's identity, and its receipt says so (`roles`, the
    // conservative legacy projection) instead of this denial.
    let on_stand_in =
        crate::standin::binding_for(&assurance, unit.assigned_cli.as_deref()).is_some();
    let same_seat = if (assurance.enforces(crate::assurance::DISTINCT_EVALUATOR)
        || unit.reviewer_seat.is_some())
        && !on_stand_in
    {
        let units = crate::domain::session_units(&*store, session_id).unwrap_or_default();
        // (core#1540) Gate denials use this attempt's facts, never LAST_SEEN predictions.
        let rel = evaluator_relation(
            &units,
            unit,
            evidence.observed_providers.as_deref().or(Some(&[])),
        )
        .filter(|rel| rel.on_builder_seat);
        // (core#1719) A seat seen calling an author's provider is on the unit's record, so no
        // retry re-picks it, and when no other seat could review the work the gate says so.
        if let (Some(true), Some(seat)) = (
            rel.as_ref().map(|r| r.provider_only),
            unit.assigned_cli.clone(),
        ) {
            if !unit.provider_shared_seats.contains(&seat) {
                unit.provider_shared_seats.push(seat);
            }
        }
        rel.map(|rel| same_seat_denial(&units, unit, &rel, cli_keys))
    } else {
        None
    };
    // What the pinned validator concluded, for the receipt: `None` passed; a "failed" reason is a
    // verdict it REACHED; a timeout or an unrunnable script reached none.
    let det_reached_verdict = det_denial
        .as_deref()
        .is_none_or(|r| r.starts_with("pinned validator failed"));
    let det_note = det_denial.clone();
    let (unavailable, judged) = match agent_denial {
        // A judge that could not run (and an aware run's held judge, `stand_in_needed`) is no
        // verdict on the work: it never outranks a layer that gave one.
        Some((source, r))
            if source == crate::domain::DENIAL_SOURCE_JUDGE_UNAVAILABLE
                || source == crate::standin::DENIAL_SOURCE_STAND_IN_NEEDED =>
        {
            (Some((source, r)), None)
        }
        other => (None, other),
    };
    // (DES-QE-EVERY-SEAT §3.4) The isolated QE reviewer's record: a `fail` / `invalid` is a
    // substantive veto beside the evaluator's own verdict; `unavailable` (no run seat could review
    // in isolation) is the operator-judgment gate, and wins only when nothing else denied.
    let (qe_unavailable, qe_veto) = match evidence
        .qe_review
        .as_ref()
        .and_then(crate::qe_acceptance::review::denial)
    {
        // (DES-STANDIN-001 §3.8, §3.10, T-R11) On a stand-in-aware run with no consent, a QE
        // reviewer that no seat could be (none admitted, or every one failed as a seat) is the
        // `stand_in_needed` hold when a signed-in base could stand in, never the operator's
        // judgment. Same rank as `unavailable`: no verdict on the work.
        Some(d)
            if d.source == crate::qe_acceptance::review::DENIAL_SOURCE_QE_REVIEWER_UNAVAILABLE
                && run_session.as_ref().is_some_and(|s| {
                    let units =
                        crate::domain::session_units(&*store, session_id).unwrap_or_default();
                    evidence.qe_review.as_ref().is_some_and(|r| {
                        crate::qe_acceptance::review::stand_in_hold(s, &units, unit, r)
                    })
                }) =>
        {
            (
                Some(crate::domain::UnitDenial::new(
                    crate::standin::DENIAL_SOURCE_STAND_IN_NEEDED,
                    qe_stand_in_hold_reason(&d.reason),
                )),
                None,
            )
        }
        // (j4-gates) …and so does `inconclusive` (the reviewer could not run its checks): no verdict
        // on the work, so it never outranks a layer that gave one.
        Some(d) if crate::qe_acceptance::review::could_not_judge(&d) => (Some(d), None),
        other => (None, other),
    };
    // (DES-RULE-CHECK-001 S2) The review step's steering-rule check: broken denies, unchecked holds.
    let rule_broken = evidence
        .rule_check
        .as_ref()
        .and_then(crate::rule_check::RuleCheckReport::denial);
    let rule_hold = evidence
        .rule_check
        .as_ref()
        .and_then(crate::rule_check::RuleCheckReport::hold);
    // The FIRST layer that denied names the gate; (operator ruling 2026-10-21) every layer
    // after it is kept too (`WorkUnit::denials_behind`), so an answer that overrides ONE layer —
    // the operator's judgment over a failed repo-checks floor — can see the rest still deny.
    let prior_fold = PriorFold {
        behind: prior_denials_behind,
        tree: prior_floor_tree,
    };
    let fold_refresh = FoldRefresh {
        floor_carried,
        tree: evidence.repo_checks.as_ref().and_then(|r| r.tree.clone()),
        judge: agent_verdict.is_some() || evidence.judge_skipped.is_some(),
        qe: evidence.qe_review.is_some(),
        seat: seat_ran,
        rules: evidence.rule_check.is_some(),
    };
    let vetoes = [
        guard_denial.map(|r| crate::domain::UnitDenial::new("worktree_guard", r)),
        same_seat,
        det_denial.map(|r| crate::domain::UnitDenial::new("pinned_validator", r)),
        checks_denial.map(|(source, r)| crate::domain::UnitDenial::new(source, r)),
        seat_refused_denial,
        capture_denial,
        evaluator_verdict_denial,
        qe_veto,
        judged.map(|(source, r)| crate::domain::UnitDenial::new(source, r)),
        // (DES-RULE-CHECK-001 S2) A broken steering rule is a verdict on the work, beside the
        // judge's: it denies and names each rule with its cite.
        rule_broken,
        evaluator_denial,
        hook_denial,
    ];
    let holds = [
        // (operator ruling 2026-10-11, codex r1 on #907) A judge that could not rule wins only when
        // NO other layer denied — the operator's judgment at its gate then answers the one open
        // question, never a governance veto hidden behind it. (core#969, codex r1) That holds for
        // the REQUIRED judge's hold too (`judge_hold`, same source): it used to rank above the
        // evaluator's and the hook's denials, so an approve there could count a vetoed unit.
        // (DES-RULE-CHECK-001 S2, operator decision 1) A rule no judge ruled on HOLDS the gate:
        // it wins only when no verdict denied, and AHEAD of the judge's own holds, so an operator
        // judgment that answers a missing judge can never also count an unchecked rule (its gate
        // takes `retry_rules` / `skip_rules`, each skip with its reason).
        rule_hold,
        judge_hold,
        unavailable.map(|(source, r)| crate::domain::UnitDenial::new(source, r)),
        qe_unavailable,
    ];
    // #1062: an earlier, unrefreshed layer decides approval too, not just the record written
    // after a denial. Fresh words replace their layer's old word, even when it has new details.
    let (standing_holds, standing_vetoes): (Vec<_>, Vec<_>) =
        standing_denials(&prior_fold, &fold_refresh)
            .into_iter()
            .filter(|d| {
                !vetoes
                    .iter()
                    .chain(holds.iter())
                    .flatten()
                    .any(|f| f.source == d.source)
            })
            .partition(|d| {
                judge_absent_behind_floor(d)
                    || d.source == crate::rule_check::DENIAL_SOURCE_UNCHECKED
                    || crate::qe_acceptance::review::could_not_judge(d)
            });
    let mut layers = vetoes
        .into_iter()
        .flatten()
        .chain(standing_vetoes)
        .chain(holds.into_iter().flatten())
        .chain(standing_holds);
    let validator_denial = layers.next();
    // (xreview r7) The winner as the layers ranked it, kept: output governance can replace it in
    // `apply_unit`'s outcome, and the record must still hold it.
    let ranked_winner = validator_denial.clone();
    let denials_behind: Vec<crate::domain::UnitDenial> = layers.collect();

    // Resolve the governance gate WITH the pre-computed deny folded in: a validator/evaluator deny
    // drives the phase Rejected + suppresses the work_output write (see `execute::apply_unit`).
    let mut outcome = execute::apply_unit(
        store,
        unit,
        output,
        workflow_id,
        entity_mode,
        session_id,
        validator_denial,
        attempt,
    )?;
    outcome.evaluator_claim_id = evaluator_claim_id;
    outcome.hook_denied = hook_denied;

    wicked_orchestration::tick_workflow(store, workflow_id, outcome.approved)?;

    unit.phase_ref = Some(outcome.phase_id.clone());
    // (DES-L1 PR-1B) The attempt this fold judged — the next dispatch of this unit mints `+ 1`
    // (`actor::next_attempt`); an approved unit owes no rework any more.
    unit.last_attempt = Some(attempt);
    // (core#469) An operator's floor re-run is consumed by the attempt that ran it — whatever
    // this fold decided, the next dispatch is an ordinary one unless the gate arms another.
    // …and so is an operator's re-judge: the attempt that re-read the output consumed it. It
    // stays as the basis of a next re-judge (the same seat attempt is still the one judged, with
    // its monitors) until an attempt runs the seat again.
    unit.requested_rejudge = match unit.requested_rejudge.take() {
        Some(r) if !r.consumed => Some(crate::domain::RequestedRejudge {
            output: String::new(),
            team: None,
            consumed: true,
            ..r
        }),
        Some(r) if floor_only_rerun => Some(r),
        _ => None,
    };
    if let Some(r) = unit.repo_checks.as_mut() {
        r.requested_rerun = None;
        // …and so is an operator retry's armed re-run: ONCE, whether or not this attempt's floor
        // ran (a seat that failed before it), so no later automatic rework inherits it.
        r.recheck = None;
    }
    // (DES-QE-EVERY-SEAT §3.2, codex r2 F15) A floor fix's seat changed this unit's tree: it is an
    // AUTHOR of that tree from now on, so no later reviewer or judge of it runs there.
    if let Some(seat) = floor_fixer {
        // The floor fix runs with no recorded invocation (`cli_runner::floor_fix_unit`).
        let binaries = crate::cli_runner::launched_identities(&seat, None);
        crate::domain::stamp_author(unit, seat, binaries);
        // (core#1543) The floor fix's own launch is not observed here.
        unit.providers_unobserved = true;
    }
    // (DES-QE-EVERY-SEAT §3.5) The isolated QE reviewer's record — evidence on the persisted unit,
    // kept whichever way it went; `None` (no reviewer this attempt) leaves the last one.
    if let Some(review) = evidence.qe_review.as_ref() {
        unit.qe_review = Some(review.clone());
    }
    // (DES-RULE-CHECK-001 S2) The rule check's rows — the next attempt's cache; `None` (no check
    // this attempt) leaves the last one.
    if let Some(rc) = evidence.rule_check.as_ref() {
        unit.rule_check = Some(rc.clone());
    }
    if outcome.approved {
        if seat_ran && matches!(actor_review, Some((crate::workflow::StepStatus::Ok, _))) {
            crate::assurance::bom::edits::finish(
                unit,
                attempt,
                evidence.tree_after_failure.as_ref(),
            );
        }
        unit.rework_of = None;
    }
    // (BC-80, core#535) The counts the capture phase reported — evidence on the persisted unit,
    // kept whether they passed or denied. `None` leaves the field untouched, so a unit that
    // reported once and was re-dispatched never loses the earlier reading to a silent attempt.
    if capture_report.is_some() {
        unit.capture_report = capture_report;
    }
    unit.conformance_ref = outcome.claim_id.clone();
    unit.phase_status = Some(outcome.phase_status.clone());
    unit.collection_scope = Some(outcome.collection_scope.clone());
    unit.denial_reason = outcome.denial_reason.clone();
    unit.denial = outcome.denial.clone();
    // Capture the real responding seat before any reassignment at the gate.
    crate::assurance::bom::edits::returned::capture(
        unit,
        seat_ran && matches!(actor_review, Some((crate::workflow::StepStatus::Ok, _))),
        evaluator_verdict.as_ref(),
        output,
        evidence,
    );
    // Recorded on every fold — empty when one layer (or none) denied — and only by this fold, so
    // a denial that never reached it (a worker failure, the substance floor) carries `None`.
    // A carried floor keeps what denied behind it last time (deny-dominates: the judge's REJECT
    // or hold over the same tree is not cleared by an attempt that never asked the judge again);
    // with no record of last time, there is no record now (fail-closed). (xreview r2) So does a
    // fresh floor run on the SAME tree (an operator retry) for each layer this attempt did not
    // refresh: the judge when no judge answered or was skipped, the QE reviewer when none ran.
    // (xreview r5) Every layer but the repo-checks floor that denied — the winner too, so a
    // send-back that clears `denial` before redispatch loses nothing; an approved fold is a KNOWN
    // empty record, so `None` only ever means "unknown".
    let fresh_denials = fold_record(outcome.denial.clone(), ranked_winner, denials_behind);
    unit.denials_behind = if outcome.approved {
        Some(Vec::new())
    } else {
        denials_behind_after_fold(fresh_denials, prior_fold, fold_refresh)
    };
    unit.status = if outcome.approved {
        UnitStatus::Done
    } else {
        UnitStatus::Rejected
    };
    // Write this status and its decision together below. A restart must never
    // see a newly completed step with an earlier attempt's review attached.

    // (DES-STUDIO-COCKPIT-001 §3 B1) Emit the gate's DEPTH just before the back-compat `GateDecided` bool.
    // The agent (layer-2) verdict/reasoning are `Some` only when the off-thread judge actually ran (an
    // approved validator + a workdir); otherwise honestly `None`. `combined` is the full deny-dominance
    // result (all layers), identical to `GateDecided.allow`.
    let (agent_verdict_str, agent_reasoning) = match agent_verdict {
        Some(av) => (
            Some(if av.pass { "pass" } else { "reject" }.to_string()),
            Some(av.reasoning.clone()),
        ),
        // (#539) No distinct judge seat — the judge was intentionally skipped rather than run as a
        // self-grade. Emit "skipped" (not None) so consumers can distinguish "no judge wanted" from
        // "judge wanted but skipped for eligibility".
        None if evidence.judge_skipped.is_some() => (Some("skipped".to_string()), None),
        None => (None, None),
    };
    // (core#431, F-3R2-007) WHO judged: the seat the layer-2 judge ran under and whether it was
    // identity-distinct from the work's author — `None` when no judge ran, so evaluator ≠ creator
    // can be verified from the event stream instead of trusted.
    // (DES-STANDIN-001 §5.1, R9) A stand-in's verdict names its base family on the legacy wire
    // (`judgeDistinct: false`); the binding lives in the canonical receipt only.
    let judge_cli = agent_verdict.and_then(|av| av.judge_cli.clone()).map(|k| {
        if wicked_apps_core::spawn::seat_id::is_stand_in(&k) {
            wicked_apps_core::spawn::seat_id::family(&k).to_string()
        } else {
            k
        }
    });
    // (#539) When the judge was skipped for eligibility, force judge_distinct = false so the wire
    // records "no distinct judge" rather than the ambiguous None.
    let judge_distinct = agent_verdict
        .and_then(|av| av.judge_distinct)
        .or_else(|| evidence.judge_skipped.as_ref().map(|_| false));
    // (M5) HONEST criterion: `Some` ONLY when a pinned validator gated this unit (its criterion); `None`
    // for an ungated phase — the unit description is never relabeled a "criterion". `has_deterministic_floor`
    // makes the ungated case explicit so `deterministic_pass` (vacuously true with no floor) isn't misread.
    // F-039: the repo-checks floor is a deterministic instrument too — when it ran, the gate HAD a
    // floor and the criterion names both (pinned validator's, then the checks'), so a consumer
    // reading `criterion` sees exactly what was re-derived.
    // The checks floor counts whenever it APPLIES to the unit — a report that exists (ran, or
    // refused to run without a boundary) OR a floor-marked unit whose report never arrived, which
    // `checks_denial` above denies fail-closed. Deriving it from the report alone made that
    // denial read as "no floor, criterion None" (Copilot on #414).
    let checks_ran = !default_floor_refused_unsandboxed
        && (evidence.repo_checks.is_some()
            || carried.is_some()
            || ((unit.repo_checks_floor || evidence.tree_changed == Some(true))
                && unit.tool_cmd.is_none()
                && workdir.is_some()
                && !guard_denied));
    let has_deterministic_floor = unit.validator.is_some() || checks_ran;
    // (F-7R2-005) UNGATED — nothing gated this unit: no deterministic floor, no agent judge, an
    // empty evaluator-policy selection. Said on the wire, with the reason per absent layer, so no
    // consumer can render the vacuous default-allow as a pass. A Tool unit is the engine's own
    // command (its floor is the deliver lift's re-verify when it has one) and is not "ungated" in
    // this sense; a human gate, when the def declares one, is still a gate — this flag speaks
    // only for the machine layers.
    let ungated = unit.tool_cmd.is_none()
        && !has_deterministic_floor
        && agent_verdict.is_none()
        && evaluator_policies.is_empty();
    // (review FL-1) WHY the deterministic layer is absent — on the wire whenever it is, judge or
    // no judge, so a `repoChecksEvaluated {passed:false, checks:[]}` beside an approved gate is
    // never left to daemon stderr to explain.
    // (core#544 / core#469) With a floor present, the note says what the floor's verdict rests
    // on when it is not a fresh full run: a carried-forward result, or waived checks.
    let rested_note: Option<String> = match (&carried, &evidence.repo_checks) {
        // (F-7R2-005, core#2164) A changed tree whose default floor had no OS write boundary. Said
        // here, so a pinned validator that still gates the unit (it is then not UNGATED) cannot
        // leave the absent checks off the record.
        (None, Some(r)) if default_floor_refused_unsandboxed => Some(format!(
            "the unit changed the worktree tree but the repo checks could not run — {}",
            floor_refusal_advice(Some(r))
        )),
        (Some(r), _) => Some(format!(
            "the rework made no change to the tree; this unit's last floor result on this tree \
             stands ({}){}",
            r.outcome(),
            if r.waived.is_empty() {
                String::new()
            } else {
                format!(
                    " — that floor waived {} (the operator's `{}` re-run)",
                    r.waived.join(", "),
                    r.rerun.map(|m| m.as_wire()).unwrap_or("floor")
                )
            }
        )),
        // (core#782) Said on every floor-fix floor, green or red: whose change the floor judged.
        (None, Some(r)) if r.rerun == Some(crate::repo_checks::FloorRerunMode::FloorFix) => Some(
            "the operator's `floor_fix`: a seat distinct from this read-only phase made the \
                 operator's fix after its verdict — the verdict was given on the pre-fix tree, \
                 and only this floor judged the fixed tree"
                .to_string(),
        ),
        // (core#1392) An operator's waiver leads with its label: the operator, not the floor,
        // accepted the unrun checks.
        (None, Some(r)) if !r.waived.is_empty() => Some(match operator_waiver(r) {
            Some(label) => format!("{label} for this unit — unverified by the floor, not refuted"),
            None => format!(
                "the operator's `{}` re-run waived {} for this unit, in favour of the targeted \
                 tests (`test_targeted`)",
                r.rerun.map(|m| m.as_wire()).unwrap_or("floor"),
                r.waived.join(", ")
            ),
        }),
        _ => None,
    };
    // (core#546 / core#553) What the floor could not test on this host — the nested-sandbox env
    // class — and any failure it excused as a load flake are said beside whatever else the note
    // says: a floor that "passed" over tests it could not run is not a pass on them.
    let env_note: Option<String> = carried
        .as_ref()
        .or(evidence.repo_checks.as_ref())
        .and_then(|r| r.classification_note());
    let rested_note: Option<String> = match (rested_note, env_note) {
        (Some(a), Some(b)) => Some(format!("{a}; {b}")),
        (a, b) => a.or(b),
    };
    let floor_note: Option<String> = rested_note.or_else(|| {
        (unit.tool_cmd.is_none() && !has_deterministic_floor).then(|| {
            match (workdir.is_some(), evidence.tree_changed) {
            (false, _) => "no pinned validator; repo checks do not apply to an unbound run (no \
                           worktree)"
                .to_string(),
            (true, Some(false)) => {
                "no pinned validator; repo checks did not apply (the unit left the worktree tree \
                 unchanged)"
                    .to_string()
            }
            (true, None) if crate::worktree_guard::applies_to(unit) => {
                "no pinned validator; repo checks did not apply (a guarded executes_code:false \
                 unit — the worktree guard held the tree)"
                    .to_string()
            }
            (true, None) if !unit.default_floor => {
                "no pinned validator; this def phase delegates verification to a later \
                 verified_evidence phase"
                    .to_string()
            }
            (true, _) => "no pinned validator and the repo checks did not run".to_string(),
        }
        })
    });
    let judge_skipped_reason: Option<String> = evidence.judge_skipped.clone();
    let ungated_reason = ungated.then(|| {
        let mut parts: Vec<String> = Vec::new();
        parts.push(match (workdir.is_some(), evidence.tree_changed) {
            (false, _) => "no deterministic floor: no pinned validator; repo checks do not apply \
                           to an unbound run (no worktree)"
                .to_string(),
            (true, Some(false)) => "no deterministic floor: no pinned validator; repo checks did \
                                    not apply (the unit left the worktree tree unchanged)"
                .to_string(),
            (true, None) if crate::worktree_guard::applies_to(unit) => {
                "no deterministic floor: no pinned validator; repo checks did not apply (a \
                 guarded executes_code:false unit — the worktree guard held the tree)"
                    .to_string()
            }
            (true, Some(true)) if default_floor_refused_unsandboxed => format!(
                "no deterministic floor: no pinned validator; the unit changed the worktree tree \
                 but the repo checks could not run — {}",
                floor_refusal_advice(evidence.repo_checks.as_ref())
            ),
            (true, _) => "no deterministic floor: no pinned validator and the repo checks did \
                          not run"
                .to_string(),
        });
        parts.push(match &evidence.judge_skipped {
            Some(why) => format!("no judge: {why}"),
            None => "no judge: no pinned validator convened one and the unit did not change the \
                     tree"
                .to_string(),
        });
        parts.push("evaluator policies: none applied (default-allow)".to_string());
        parts.join("; ")
    });
    let criterion = match (
        unit.validator.as_ref().map(|v| v.criterion.clone()),
        checks_ran,
    ) {
        (Some(c), true) => Some(format!("{c}; {}", crate::repo_checks::CRITERION)),
        (Some(c), false) => Some(c),
        (None, true) => Some(crate::repo_checks::CRITERION.to_string()),
        (None, false) => None,
    };
    // (S2) Surface the WINNING denial reason whenever the combined gate denied, so the record is never
    // self-contradictory ("det pass + agent none + combined false" with no visible denying layer).
    let denial_reason = if outcome.approved {
        None
    } else {
        outcome.denial_reason.clone()
    };
    // (usability review #1) The MACHINE-READABLE twin — source layer, firing rule ids, recording
    // claim id, denied tool — additive beside the prose, so the UI renders a banner from structure.
    let denial = if outcome.approved {
        None
    } else {
        outcome.denial.clone()
    };
    // (core#850) The receipt: what assured this decision, persisted on the unit and on the wire.
    let receipt = gate_receipt(
        store,
        session_id,
        unit,
        &assurance,
        attempt,
        GateFacts {
            // (core#1540) An unobserved attempt proves only its seat key at the gate.
            own_observed: evidence.observed_providers.as_deref().or(Some(&[])),
            pinned: unit.validator.as_ref().filter(|v| v.approved).map(|_| {
                if workdir.is_some() && det_reached_verdict {
                    Ok(())
                } else {
                    Err(det_note
                        .clone()
                        .unwrap_or_else(|| "no worktree to re-verify against".to_string()))
                }
            }),
            // The checks RAN only when a report shows checks executed (or a prior verdict on this
            // same tree was carried); a refused, missing or empty report is a skip.
            checks: match evidence.repo_checks.as_ref().or(carried.as_ref()) {
                Some(r) if !r.checks.is_empty() => Some(Ok(())),
                Some(r) if r.environment_refusal().is_some() => {
                    Some(Err((crate::assurance::SKIP_ERROR, r.sandbox_error.clone())))
                }
                Some(r) if r.sandbox_error.is_some() => Some(Err((
                    crate::assurance::SKIP_NO_BOUNDARY,
                    r.sandbox_error.clone(),
                ))),
                Some(r) => Some(Err(match &r.detect_error {
                    Some(e) => (crate::assurance::SKIP_ERROR, Some(e.clone())),
                    None => (
                        crate::assurance::SKIP_NOT_APPLICABLE,
                        Some("the repository declares no checks the floor runs".into()),
                    ),
                })),
                None if checks_ran => Some(Err((
                    crate::assurance::SKIP_ERROR,
                    Some(
                        "the checks floor applied but no report of executed checks arrived".into(),
                    ),
                ))),
                None => None,
            },
            checks_waived: evidence
                .repo_checks
                .as_ref()
                .or(carried.as_ref())
                .and_then(operator_waiver),
            judge: agent_verdict,
            judge_skipped: evidence.judge_skipped.as_deref(),
            judge_not_due: judge_not_due(unit, workdir.is_some(), evidence.tree_changed),
            rules: evidence.rule_check.as_ref(),
            eval_ran: eval.as_ref().is_some_and(|e| !e.policies.is_empty()),
            eval_error: eval_error.as_deref(),
            tree: evidence.verified_tree.clone(),
            qe: evidence.qe_review.as_ref(),
        },
    );
    let mut receipt = receipt;
    if let Some(j) = carried_override {
        // (core#1168) On the gate's receipt, and on the run's contract: the delivery receipt lists it,
        // and the deliver phase stands on it (its key is this verify floor's) when nothing changed.
        receipt.ran(crate::assurance::OPERATOR_JUDGE);
        receipt.operator_judges.push(j.clone());
        if let Some(mut s) = crate::domain::get_session(store, session_id)? {
            // One carried record per unit: a re-run of this verify unit replaces its earlier one.
            s.assurance.floor_overrides.retain(|prev| {
                prev.floor_override
                    .as_ref()
                    .is_none_or(|f| f.carried_from.is_none() || f.ord != unit.ord)
            });
            s.assurance.floor_overrides.push(j);
            put_node(store, s.to_node())?;
        }
    }
    // The report the gate actually consulted is part of its saved record.
    if let Some(report) = evidence.repo_checks.as_ref().or(carried.as_ref()) {
        let key = crate::assurance::bom::repository_digest(report)?;
        receipt.repo_checks_attempt = if evidence.repo_checks.is_some() {
            report.rerun.is_none().then_some(attempt)
        } else {
            unit.assurance
                .as_ref()
                .filter(|r| r.repo_checks_digest.as_ref() == Some(&key))
                .and_then(|r| r.repo_checks_attempt)
        };
        receipt.repo_checks_digest = Some(key);
    }
    if let Some((status, judge_decision)) = actor_review {
        if unit.tool_cmd.is_some()
            && unit.last_attempt == Some(attempt)
            && evidence.tree_changed.is_some()
        {
            unit.run_base_commit = run_session.as_ref().and_then(|s| s.base_commit.clone());
            receipt.tree_changed = evidence.tree_changed;
        }
        if seat_ran
            && unit.tool_cmd.is_none()
            && !crate::execute_wrapped::is_engine_internal(unit)
            && status == crate::workflow::StepStatus::Ok
            && unit.last_attempt == Some(attempt)
        {
            receipt.executing_seat = unit.assigned_cli.clone();
            receipt.tree_changed = evidence.tree_changed;
        }
        if seat_ran
            && status == crate::workflow::StepStatus::Ok
            && unit.last_attempt == Some(receipt.attempt)
            && unit.tool_cmd.is_none()
            && unit
                .assigned_cli
                .as_deref()
                .is_some_and(|seat| wicked_apps_core::spawn::seat_id::family(seat) == "claude")
        {
            receipt.observed_model = evidence
                .observed_model
                .as_ref()
                .filter(|id| crate::observed_provider::claude::release_name(id).is_some())
                .cloned();
        }
        crate::assurance::review::record(
            store,
            &assurance,
            unit,
            &mut receipt,
            crate::assurance::review::Decisions {
                status,
                seat_ran,
                approved: outcome.approved,
                evaluator: evaluator_verdict.as_ref(),
                judge: agent_verdict,
                judge_decision,
                qe: evidence.qe_review.as_ref(),
            },
        );
        project_review_answers(unit, &mut receipt);
    }
    unit.assurance = Some(receipt.clone());
    crate::assurance::bom::history::commit(
        store,
        unit,
        run_session.as_ref(),
        evidence.repo_checks.as_ref().or(carried.as_ref()),
        has_deterministic_floor.then_some(deterministic_pass),
        evaluator_pass.filter(|_| !evaluator_policies.is_empty()),
    )?;
    emit(CoreEvent::GateEvaluated {
        session: session_id.to_string(),
        ord: unit.ord,
        assurance: Box::new(receipt),
        criterion,
        has_deterministic_floor,
        deterministic_pass,
        agent_verdict: agent_verdict_str,
        agent_reasoning,
        evaluator_pass,
        evaluator_policies,
        denial_reason,
        denial,
        combined: outcome.approved,
        judge_cli,
        judge_distinct,
        ungated,
        ungated_reason,
        floor_note,
        judge_skipped_reason,
        evaluator_verdict: evaluator_verdict_token,
    });
    emit(CoreEvent::GateDecided {
        session: session_id.to_string(),
        ord: unit.ord,
        allow: outcome.approved,
    });
    emit(if outcome.approved {
        CoreEvent::UnitDone {
            session: session_id.to_string(),
            ord: unit.ord,
        }
    } else {
        CoreEvent::UnitDenied {
            session: session_id.to_string(),
            ord: unit.ord,
        }
    });
    Ok(outcome)
}

/// (core#743) Replay an attempt's durable decisions-log record onto the event stream: the
/// brokered MCP refusals (every unit), then — for a GOVERNED attempt — one `governanceHookFired`
/// per recorded tool call (in log order), each preceded by the `workerToolCallDenied` disclosures
/// for the refusals the seat survived (a fenced remote write, a write-path estate command, a
/// phase-scope write). The hook — the wrapped carrier's PreToolUse
/// subprocess, or the ACP carrier's `session/request_permission` answer — has no emit seam of its
/// own: the decisions log at `decisions_path_for(session, attempt)` IS its record, and this replay
/// is the only way it reaches the wire.
///
/// Called by the fold for every governed unit that folds, AND by the actor for a governed attempt
/// that never folds — a turn captured `timed_out` or `cancelled` (run ada5b0aa: the creator's
/// rework attempt ran 2 h 49 min with 0 `governanceHookFired` on the wire against 115 on attempt
/// 0, not because the hook was silent but because the attempt's record was never replayed). An
/// attempt's governance is a fact about what the seat did, not about how the attempt ended.
pub(crate) fn disclose_hook_record(
    session_id: &str,
    attempt: u32,
    unit: &crate::domain::WorkUnit,
    governed: bool,
    emit: &mut dyn FnMut(CoreEvent),
) {
    disclose_hook_record_in(
        &crate::gate_hook::decisions_path_for(session_id, attempt),
        session_id,
        attempt,
        unit,
        governed,
        emit,
    );
}

/// [`disclose_hook_record`] over one decisions log `path` — the attempt's, or one engine-run QE
/// reviewer turn's own (DES-QE-EVERY-SEAT), so the reviewer's refusals and hook decisions reach
/// the wire under its own seat like the executor's.
pub(crate) fn disclose_hook_record_in(
    path: &std::path::Path,
    session_id: &str,
    attempt: u32,
    unit: &crate::domain::WorkUnit,
    governed: bool,
    emit: &mut dyn FnMut(CoreEvent),
) {
    let phase = crate::scope::unit_phase(unit.ord);
    // (DES-MCP-TOOLS-001 §4.4) A brokered MCP call the gate refused: blocked, the seat continued.
    // Disclosed for EVERY unit, governed by its runner or not — the broker, not the carrier, is
    // what governs an MCP call, so a codex or pi unit's refusals are as real as a claude one's.
    for rec in crate::gate_hook::collect_hook_decisions_in(path, &phase) {
        if let Some((reason, subject, remedy)) = rec.mcp_refusal() {
            emit(CoreEvent::WorkerToolCallDenied {
                session: session_id.to_string(),
                ord: unit.ord,
                attempt,
                cli: unit
                    .assigned_cli
                    .clone()
                    .unwrap_or_else(|| "claude".to_string()),
                carrier: crate::mcp_gate::CARRIER_SHIM.to_string(),
                role: crate::write_posture::role_wire(unit.role).to_string(),
                tool: rec.tool_name.clone(),
                command: subject,
                reason,
                remedy,
            });
        }
    }
    // (EVT-008) GovernanceHookFired — the hook's per-tool-call decisions, one event per claim entry
    // for this unit's phase, in log order; a governed unit only (an ungoverned one armed no hook).
    if !governed {
        return;
    }
    for rec in crate::gate_hook::collect_hook_decisions_in(path, &phase) {
        // (F-7R2-012) The wrapped carrier's gate hook refused a `git push` / `gh pr create`:
        // the hook is a subprocess with no emit seam, so the fold discloses the refusal here
        // from its durable record — the ACP carrier emits the same event live.
        if let Some((reason, command)) = rec.remote_write_refusal() {
            // The install fence (F-E2E-029) records under the same claim shape; its remedy
            // differs, and the reason's prefix says which fence spoke.
            let remedy = if reason.starts_with(crate::install_fence::REASON_PREFIX) {
                crate::install_fence::REMEDY
            } else if reason.starts_with(crate::operator_config_fence::REASON_PREFIX) {
                crate::operator_config_fence::REMEDY
            } else {
                // Which remote-write remedy the recorded reason embeds: the deliver-phase one
                // for a write, the no-credentials one for a fenced provider command (core#569
                // — a read refusal answered with "commit and let the deliver phase push" is
                // the wrong instruction, and the event is what a reviewer reads).
                crate::remote_write_fence::remedy_for_reason(&reason)
            };
            eprintln!(
                "wicked-core: unit {} ({}) on '{}' asked to run a fenced command and was \
                 refused by the gate hook: `{command}` — {remedy} (F-7R2-012 / F-E2E-029)",
                unit.ord,
                crate::write_posture::role_wire(unit.role),
                unit.assigned_cli.as_deref().unwrap_or("claude"),
            );
            emit(CoreEvent::WorkerToolCallDenied {
                session: session_id.to_string(),
                ord: unit.ord,
                attempt,
                cli: unit
                    .assigned_cli
                    .clone()
                    .unwrap_or_else(|| "claude".to_string()),
                // (issue #463) The carrier that armed the unit, read back off the armed
                // marker — this fold replays records BOTH carriers write; the wrapped label
                // stays the default for a log an older launcher wrote.
                carrier: rec
                    .carrier
                    .clone()
                    .unwrap_or_else(|| crate::gate_hook::CARRIER_WRAPPED_CLI.to_string()),
                role: crate::write_posture::role_wire(unit.role).to_string(),
                tool: rec.tool_name.clone(),
                command,
                reason,
                remedy: remedy.to_string(),
            });
        }
        // (issue #463) The ADVISORY arm of the estate-command fence — a recon / pre-build unit
        // asked for a write-path estate command (a `wicked-estate` write subcommand, or the
        // shim / MCP without `--readonly` or a pinned store): the call was blocked, the graph
        // is untouched, the seat was handed the remedy and continued. Disclosed here with the
        // tool and the command named (the record carries both; `(unknown)` never). The FATAL
        // arm (a code-executing unit) rides `boundary-deny:` into `fold_input_denial` above
        // and denies the unit — it is not a refusal the seat survived, so it is not echoed
        // here.
        if let Some((reason, command)) = rec.estate_refusal() {
            eprintln!(
                "wicked-core: unit {} ({}) on '{}' asked to run a write-path estate command \
                 and was refused by the gate hook: `{command}` — {} (issue #463)",
                unit.ord,
                crate::write_posture::role_wire(unit.role),
                unit.assigned_cli.as_deref().unwrap_or("claude"),
                crate::gate_hook::ESTATE_DENY_REMEDY,
            );
            emit(CoreEvent::WorkerToolCallDenied {
                session: session_id.to_string(),
                ord: unit.ord,
                attempt,
                cli: unit
                    .assigned_cli
                    .clone()
                    .unwrap_or_else(|| "claude".to_string()),
                // (issue #463) The carrier that armed the unit, read back off the armed
                // marker — this fold replays records BOTH carriers write; the wrapped label
                // stays the default for a log an older launcher wrote.
                carrier: rec
                    .carrier
                    .clone()
                    .unwrap_or_else(|| crate::gate_hook::CARRIER_WRAPPED_CLI.to_string()),
                role: crate::write_posture::role_wire(unit.role).to_string(),
                tool: rec.tool_name.clone(),
                command,
                reason,
                remedy: crate::gate_hook::ESTATE_DENY_REMEDY.to_string(),
            });
        }
        // (DES-L4 PR-②, R7 — GRANTED to L4 by des-adjudicated §4.2) A PHASE-SCOPE refusal the
        // seat survived — a read-only / pre-build / deliverable-roots unit asked to write
        // outside its admitted roots (a path-bearing tool, or a `Bash` redirect / heredoc /
        // tee / cp / mkdir): blocked, advisory, the unit continued. Disclosed with the tool
        // and, for the `Bash` arm, the command (the record carries both; `(unknown)` never),
        // so the wrapped carrier's Bash denies surface as `workerToolCallDenied` exactly as
        // the ACP bridge's do — not on `governanceHookFired{deny}` alone.
        if let Some((reason, command)) = rec.phase_scope_refusal() {
            emit(CoreEvent::WorkerToolCallDenied {
                session: session_id.to_string(),
                ord: unit.ord,
                attempt,
                cli: unit
                    .assigned_cli
                    .clone()
                    .unwrap_or_else(|| "claude".to_string()),
                carrier: rec
                    .carrier
                    .clone()
                    .unwrap_or_else(|| crate::gate_hook::CARRIER_WRAPPED_CLI.to_string()),
                role: crate::write_posture::role_wire(unit.role).to_string(),
                tool: rec.tool_name.clone(),
                command,
                reason,
                remedy: crate::gate_hook::PHASE_SCOPE_BASH_REMEDY.to_string(),
            });
        }
        emit(CoreEvent::GovernanceHookFired {
            session: session_id.to_string(),
            ord: unit.ord,
            attempt,
            tool_name: rec.tool_name,
            decision: rec.decision,
            denying_policy: rec.denying_policy,
            fired_policies: rec.fired_policies,
        });
    }
}

// (core#1316) A complete path list can establish no code; a code path always establishes code.
fn changed_code(
    prior: Option<bool>,
    tree_changed: Option<bool>,
    paths: Option<&[crate::worktree_guard::ChangedPath]>,
    truncated: bool,
) -> Option<bool> {
    if prior == Some(true)
        || paths.is_some_and(|paths| {
            paths.iter().any(|p| {
                crate::rule_check::is_source_path(&p.path)
                    || crate::rule_check::is_test_path(&p.path)
            })
        })
    {
        Some(true)
    } else if tree_changed == Some(false) || (paths.is_some() && !truncated) {
        Some(false)
    } else {
        None
    }
}

/// (TR-W1b, DES-trigger-registry §4.4 row 4) The paths a creator unit changed, for its floor's
/// `repoChecksEvaluated`: the unit's dispatch baseline tree against the tree its checks ran on
/// (`RepoChecksReport::tree`), through the baseline's pinned git dir, capped at
/// [`crate::worktree_guard::CHANGED_PATHS_CAP`] (`true` = cut). (core#1316) `None` when either
/// tree is unknown or the diff fails (logged): the event then reads "no paths", never a guess, and
/// [`changed_code`] stays unknown.
fn creator_changed_paths(
    unit: &crate::domain::WorkUnit,
    workdir: Option<&str>,
    report: &crate::repo_checks::RepoChecksReport,
) -> Option<(Vec<crate::worktree_guard::ChangedPath>, bool)> {
    let (Some(wd), Some(baseline), Some(after)) = (
        workdir,
        unit.worktree_baseline.as_ref(),
        report.tree.as_deref(),
    ) else {
        return None;
    };
    creator_paths_between(wd, baseline, after, unit.ord)
}

/// [`creator_changed_paths`] on given trees (core#1418: also run off the actor, before the fold).
pub(crate) fn creator_paths_between(
    wd: &str,
    baseline: &crate::worktree_guard::WorktreeSnapshot,
    after: &str,
    ord: u32,
) -> Option<(Vec<crate::worktree_guard::ChangedPath>, bool)> {
    match crate::worktree_guard::changed_since(std::path::Path::new(wd), baseline, after) {
        Ok(changed) => Some(crate::worktree_guard::capped(changed)),
        Err(e) => {
            eprintln!(
                "wicked-core: unit {ord}: the changed paths of its creator floor could not be \
                 listed: {e}"
            );
            None
        }
    }
}

/// Re-verify a unit's APPROVED pinned validator against the worktree (rev0.4 gate layer-1). Returns
/// `Some(denial_reason)` when the validator fails, errors, OR cannot be re-verified — the gate then
/// denies the unit (deny-dominates). `None` means "no denial": either the unit has NO pinned validator
/// (an ungated, pre-gate phase) or the validator PASSED. Pure + actor-safe (no LLM).
///
/// FAIL-CLOSED on a missing worktree (Lane D finding 1): a unit that carries a pinned validator but has
/// NO workdir to re-verify against is DENIED, not skipped. Skipping would leave `deterministic_pass =
/// true` for the layer-2 fold, making the agent LLM the SOLE approver of the pinned phase — the exact
/// rev0.4 violation ("Approve requires a deterministic PASS"). "Can't re-verify" is treated as
/// NOT-passed, never assumed-pass. (Consequence: a repo-less run cannot satisfy a pinned phase — that
/// is intended; register a repo so the run has a worktree.)
#[cfg(test)]
fn pinned_validator_denial(
    unit: &crate::domain::WorkUnit,
    workdir: Option<&std::path::Path>,
    db_path: Option<&str>,
) -> Option<String> {
    pinned_validator_denial_with_env(unit, workdir, db_path, &[])
}

/// [`pinned_validator_denial`] with the variables the unit's validator is handed (WT-C2:
/// [`crate::walkthrough::validator_env`]; empty for every non-walkthrough unit).
pub(crate) fn pinned_validator_denial_with_env(
    unit: &crate::domain::WorkUnit,
    workdir: Option<&std::path::Path>,
    db_path: Option<&str>,
    extra_env: &[(String, String)],
) -> Option<String> {
    // No pinned validator ⇒ ungated phase ⇒ no denial (unchanged pre-gate behavior).
    let v = unit.validator.as_ref()?;
    // Pinned but no worktree ⇒ FAIL-CLOSED (see the doc comment): the deterministic floor is REQUIRED
    // for a pinned phase, so an un-re-verifiable pin denies rather than deferring the whole gate to the
    // agent LLM.
    let Some(cwd) = workdir else {
        return Some(format!(
            "pinned validator `{}` cannot be re-verified: this run has no workdir to check it \
             against (fail-closed — a pinned phase REQUIRES the deterministic floor, so an \
             un-re-verifiable pin is treated as NOT-passed; register a repo so the run has a worktree)",
            v.criterion
        ));
    };
    match crate::validator::run_validator_reporting_with_env(v, cwd, db_path, extra_env) {
        Ok((outcome, _)) => denial_for_outcome(&outcome, &v.criterion),
        Err(e) => Some(format!("pinned validator error: {e}")),
    }
}

/// Render the operator-facing denial for a re-verify outcome (FINDING-050). Every outcome except
/// [`ValidatorOutcome::Passed`] denies — the fail-closed rule is unchanged and is NOT what this
/// distinguishes. What it distinguishes is the CLAIM: only `Failed` means the script ran and judged the
/// criterion false. `TimedOut` and `Unrunnable` mean no verdict was ever reached, and reporting those as
/// a criterion failure sends the operator to audit a diff when the fault is in their host.
///
/// Split out from [`pinned_validator_denial`] so the wording of each arm is directly testable without
/// having to provoke a real 120s timeout or a real missing shell.
fn denial_for_outcome(
    outcome: &crate::validator::ValidatorOutcome,
    criterion: &str,
) -> Option<String> {
    use crate::validator::ValidatorOutcome as O;
    match outcome {
        O::Passed => None,
        // (J6 C3) The coverage report this used to quote went with the coverage validator: a domain
        // model run has none, and no other pinned validator writes one.
        O::Failed => Some(format!("pinned validator failed: {criterion}")),
        O::TimedOut => Some(format!(
            "pinned validator TIMED OUT before reaching a verdict (fail-closed — a phase that cannot \
             be re-verified is treated as NOT-passed, so this is a DENY, not a criterion failure). \
             The criterion `{}` was never evaluated; the script was killed at the {}s bound. Check \
             the script for a command that waits on input or the network.",
            criterion,
            crate::validator::VALIDATOR_TIMEOUT.as_secs()
        )),
        O::Unrunnable(e) => Some(format!(
            "pinned validator COULD NOT BE RUN on this host (fail-closed — a phase that cannot be \
             re-verified is treated as NOT-passed, so this is a DENY, not a criterion failure). The \
             criterion `{criterion}` was never evaluated: {e}. The usual cause is resolution: the \
             script runs as `sh -c` under a cleared environment that keeps only a fixed allowlist, so \
             `sh` and anything the script calls must be found on the inherited PATH. Read the OS error \
             above first — it is the authority on what actually failed."
        )),
    }
}

/// Fold the OFF-THREAD agent verdict into the gate (rev0.4 dual-validator layer-2) via
/// [`crate::validator::combine_verdict`], deny-dominates. Called only when the unit already PASSED the
/// deterministic layer (`outcome.approved` still true), so `deterministic_pass = true` here; an agent
/// REJECT ⇒ `Some(denial_reason)` (the gate then denies). `None` verdict (no pinned validator /
/// structural phase) OR an agent PASS ⇒ `None` (no denial). PURE + actor-safe: the LLM already ran on
/// the worker thread; this only interprets the `(pass, reasoning)` it produced. `combine_verdict`
/// guarantees the agent can FAIL a gate but is never the sole approver.
///
/// (core#772) The denial names its SOURCE: `agent_validator` when a seat judged and rejected;
/// [`crate::domain::DENIAL_SOURCE_JUDGE_UNAVAILABLE`] when NO seat judged because every eligible
/// judge seat failed as a seat (`AgentVerdict::seat_failure`) — still a deny (fail-closed), but
/// the record and the gate say the judge could not run, never that the work was rejected.
/// (xreview r5/r7) What a denying fold records in [`crate::domain::WorkUnit::denials_behind`]
/// before the history merge: the gate's outcome denial (output governance can replace the ranked
/// winner there), the ranked winner itself, and every layer behind it — never the repo-checks
/// floor, each once (the phase `apply_unit` stamps is not part of a layer's identity).
pub(crate) fn fold_record(
    outcome: Option<crate::domain::UnitDenial>,
    ranked_winner: Option<crate::domain::UnitDenial>,
    behind: Vec<crate::domain::UnitDenial>,
) -> Vec<crate::domain::UnitDenial> {
    let mut out: Vec<crate::domain::UnitDenial> = Vec::new();
    for d in outcome.into_iter().chain(ranked_winner).chain(behind) {
        let d = crate::domain::UnitDenial { phase: None, ..d };
        let floor = d.source == crate::repo_checks::DENIAL_SOURCE
            || d.source == crate::repo_checks::DENIAL_SOURCE_TIMEOUT;
        if !floor && !out.contains(&d) {
            out.push(d);
        }
    }
    out
}

/// (core#1562) Of two input-governance denials, the first unless it was only refused calls
/// ([`crate::domain::UnitDenial::refused_before_run`]) and the second is a standing one; with both
/// only refusals, the first, carrying the second's refusals too, so the operator sees every one.
fn standing_first(
    a: Option<crate::domain::UnitDenial>,
    b: Option<crate::domain::UnitDenial>,
) -> Option<crate::domain::UnitDenial> {
    match (a, b) {
        (Some(a), Some(b))
            if !a.refused_before_run.is_empty() && b.refused_before_run.is_empty() =>
        {
            Some(b)
        }
        (Some(mut a), Some(b)) if !a.refused_before_run.is_empty() => {
            a.refused_before_run.extend(b.refused_before_run);
            Some(a)
        }
        (a, b) => a.or(b),
    }
}

/// (operator ruling 2026-10-20, core#1061 follow-on) Whether `d`, a denial a gate fold recorded
/// behind a failed repo-checks floor ([`crate::domain::WorkUnit::denials_behind`]), is the judge
/// layer's NO-VERDICT hold — the one other denial the operator's judgment over that floor also
/// answers, because a person already stands in for a missing judge at a `judge_unavailable` gate
/// of its own. Matched on the record's representation, never its prose: source
/// [`crate::domain::DENIAL_SOURCE_JUDGE_UNAVAILABLE`] with nothing else set, exactly as the fold
/// builds it ([`agent_verdict_denial`]'s seat-failure arms and the required judge's hold,
/// both `UnitDenial::new`, the phase stripped by [`fold_record`]). A judge that RULED is
/// `agent_validator`; that, every other source, and a `judge_unavailable` record carrying a claim,
/// a rule, a refused tool, a phase or trimmed findings are not this shape (fail-closed).
pub(crate) fn judge_absent_behind_floor(d: &crate::domain::UnitDenial) -> bool {
    d.source == crate::domain::DENIAL_SOURCE_JUDGE_UNAVAILABLE
        && d.claim_id.is_none()
        && d.rule_ids.is_empty()
        && d.denied_tool.is_none()
        && d.phase.is_none()
        && !d.findings_trimmed
        && d.refused_before_run.is_empty()
}

/// (operator ruling 2026-10-21, xreview r1-r5) What a unit's previous gate fold recorded, read
/// before this fold replaces it: every layer but the floor that denied (`None`: unknown), and the
/// tree its floor judged.
struct PriorFold {
    behind: Option<Vec<crate::domain::UnitDenial>>,
    tree: Option<String>,
}

/// Which layers THIS fold asked again: whether its floor result was carried from the last one
/// onto an unchanged tree, the tree a fresh floor ran on, whether the judge (a verdict or a
/// recorded skip) and the isolated QE reviewer produced a fresh word, and whether the executor
/// seat ran (every other layer is read off its work).
struct FoldRefresh {
    floor_carried: bool,
    tree: Option<String>,
    judge: bool,
    qe: bool,
    seat: bool,
    /// (DES-RULE-CHECK-001 S2) The steering-rule check ran this attempt.
    rules: bool,
}

/// [`crate::domain::WorkUnit::denials_behind`] after a DENYING fold: every layer but the floor that
/// denied in this fold (`fresh`), plus every earlier denial over the SAME tree that this attempt
/// did not ask again — a judge's REJECT or hold when no judge ran (an operator retry re-runs the
/// checks only; a carried floor runs nothing), the QE reviewer's when none ran. Deny-dominates:
/// an attempt that never re-asked a layer cannot clear it, so the operator's judgment over the
/// floor cannot count work another layer refused. The repo-checks floor itself is never "behind".
/// With no record of what else denied last time, a carried floor, or a same-tree attempt that did
/// not re-ask every layer, keeps none now (`None`, fail-closed); an unknown tree counts as the
/// same tree.
fn denials_behind_after_fold(
    fresh: Vec<crate::domain::UnitDenial>,
    prior: PriorFold,
    now: FoldRefresh,
) -> Option<Vec<crate::domain::UnitDenial>> {
    // No record of what denied before: unless every layer was asked again, the record
    // remains unknown (and cannot authorize an override), as it did before standing ranking.
    if now.same_tree_as(&prior) && prior.behind.is_none() && !(now.judge && now.qe && now.seat) {
        return None;
    }
    let mut out = fresh;
    for d in standing_denials(&prior, &now) {
        if !out.iter().any(|f| f.source == d.source) {
            out.push(d);
        }
    }
    Some(out)
}

impl FoldRefresh {
    fn same_tree_as(&self, prior: &PriorFold) -> bool {
        // A floor fix or a check rewriting files asked no other layer about the new tree.
        // Preserve those denials until the unit's own seat runs again, as for the fold record.
        !self.seat
            || self.floor_carried
            || self.tree.is_none()
            || prior.tree.is_none()
            || self.tree == prior.tree
    }
}

/// (core#1674) The words of a [`crate::domain::DENIAL_SOURCE_SEAT_REFUSED`] denial: what was
/// refused (the first few paths, each with the system's words), and what the person can do.
fn seat_refused_reason(refused: &[crate::tool_activity::SeatRefusal]) -> String {
    const SHOWN: usize = 5;
    let mut named: Vec<String> = refused
        .iter()
        .take(SHOWN)
        .map(|r| format!("`{}` ({})", r.path, r.why))
        .collect();
    if refused.len() > SHOWN {
        named.push(format!("and {} more", refused.len() - SHOWN));
    }
    format!(
        "the agent's own sandbox refused {} write(s) inside the project that this step never \
         made afterwards: {}. The step's work is not complete as built. Send it back to try \
         again, or reassign the step to another agent",
        refused.len(),
        named.join(", ")
    )
}

/// (DES-STANDIN-001 §3.10, T-R11) How the QE reviewer's `stand_in_needed` hold begins: the same
/// source as the judge's, so this prefix (written only by the QE arm of the fold) tells the two
/// layers apart when an earlier hold is weighed against the layers this attempt asked again.
const QE_STAND_IN_HOLD_PREFIX: &str = "The job needs a QE review of its evidence, and no helper ";

/// How the QE hold began before core#1930: a hold an engine persisted in those words (a run that
/// waits at its gate across an upgrade) is still the QE layer's.
const QE_STAND_IN_HOLD_PREFIX_BEFORE_1930: &str = "the run requires QE acceptance (";

/// The judge's `stand_in_needed` hold. (core#1930 F7) The stand-in gate prompt shows it as
/// written, so it is a person's sentence: a capital first word, and no engine token.
fn judge_stand_in_hold_reason(why: &str) -> String {
    format!("The job needs a judge, and no helper that did not build the work can be it: {why}")
}

/// The QE reviewer's `stand_in_needed` hold, in a person's words like the judge's.
fn qe_stand_in_hold_reason(why: &str) -> String {
    format!("{QE_STAND_IN_HOLD_PREFIX}that did not build the work can do it: {why}")
}

/// The QE reviewer's `stand_in_needed` hold, not the judge's (see [`QE_STAND_IN_HOLD_PREFIX`]).
fn is_qe_stand_in_hold(d: &crate::domain::UnitDenial) -> bool {
    d.source == crate::standin::DENIAL_SOURCE_STAND_IN_NEEDED
        && (d.reason.starts_with(QE_STAND_IN_HOLD_PREFIX)
            || d.reason.starts_with(QE_STAND_IN_HOLD_PREFIX_BEFORE_1930))
}

/// Earlier non-floor denials this attempt did not refresh over the same work. Unknown history
/// supplies no invented denials; the fold record separately preserves its unknown state.
fn standing_denials(prior: &PriorFold, now: &FoldRefresh) -> Vec<crate::domain::UnitDenial> {
    if !now.same_tree_as(prior) {
        return Vec::new();
    }
    // (DES-STANDIN-001 §3.10) An aware run's missing judge (`stand_in_needed`) is the judge
    // layer's hold too: a re-judge after a grant gives that layer its fresh word.
    let judge_layer = |s: &str| {
        s == "agent_validator"
            || s == crate::domain::DENIAL_SOURCE_JUDGE_UNAVAILABLE
            || s == crate::standin::DENIAL_SOURCE_STAND_IN_NEEDED
    };
    let qe_layer = |s: &str| {
        s == crate::qe_acceptance::review::DENIAL_SOURCE_QE_REVIEW
            || s == crate::qe_acceptance::review::DENIAL_SOURCE_QE_REVIEWER_UNAVAILABLE
            || s == crate::qe_acceptance::review::DENIAL_SOURCE_QE_INCONCLUSIVE
    };
    let floor = |s: &str| {
        s == crate::repo_checks::DENIAL_SOURCE || s == crate::repo_checks::DENIAL_SOURCE_TIMEOUT
    };
    // A layer gave a FRESH word this fold only when it was asked again: the judge, the QE
    // reviewer, or — for every other layer, all read off the seat's work — the seat. Anything
    // else that denied before over the same tree still stands (deny-dominates, fail-closed).
    let refreshed = |d: &crate::domain::UnitDenial| {
        let s = d.source.as_str();
        // (codex r1 on b7-standin) The QE reviewer's hold is the QE layer's, refreshed by a QE
        // review: a grant that re-runs the QE review with no judge due must clear it.
        if is_qe_stand_in_hold(d) {
            now.qe
        } else if judge_layer(s) {
            now.judge
        } else if qe_layer(s) {
            now.qe
        } else if s == crate::rule_check::DENIAL_SOURCE_BROKEN
            || s == crate::rule_check::DENIAL_SOURCE_UNCHECKED
        {
            now.rules
        } else {
            now.seat
        }
    };
    prior
        .behind
        .iter()
        .flatten()
        .filter(|d| !floor(&d.source) && !refreshed(d))
        .cloned()
        .collect()
}

fn agent_verdict_denial(
    agent: Option<&crate::validator::AgentVerdict>,
) -> Option<(&'static str, String)> {
    let verdict = agent?;
    match crate::validator::combine_verdict(true, Some(verdict)) {
        crate::validator::GateVerdict::Approve => None,
        crate::validator::GateVerdict::Reject => Some(match &verdict.seat_failure {
            // (operator ruling, revised) The judge ANSWERED without a verdict: a human decides,
            // with the answer in the details. Not benched, not a REJECT (codex r1 #3 on #902).
            Some(failures) if failures.contains(crate::validator::JUDGE_NO_VERDICT) => (
                crate::domain::DENIAL_SOURCE_JUDGE_UNAVAILABLE,
                format!(
                    "{failures}: the judge answered without a PASS/REJECT verdict, so a human \
                     decides — nothing is benched and the work is not rejected. {}",
                    verdict.reasoning
                ),
            ),
            Some(failures) => (
                crate::domain::DENIAL_SOURCE_JUDGE_UNAVAILABLE,
                format!(
                    "agent judge could not run — every eligible judge seat failed: {failures}. \
                     A seat that refused (signed out, out of quota, not installed) is benched for \
                     this run, and a retry draws another of the run's seats if one is left; \
                     otherwise approve to judge the work yourself"
                ),
            ),
            None => (
                "agent_validator",
                format!("agent validator rejected: {}", verdict.reasoning),
            ),
        }),
    }
}

/// The cold artifact an Evaluator-role unit reviews (rev0.4 §4 artifact-passing): the work-output of
/// the most recent prior Creator-role unit. `None` if there is no prior Creator or it has no output.
/// `pub(crate)` so the actor's off-thread agent-validator path (dispatch_unit) can judge the SAME cold
/// creator output the governance evaluator pass reads (seam finding #8).
pub(crate) fn creator_output_for(
    store: &dyn wicked_apps_core::GraphStore,
    session_id: &str,
    evaluator_ord: u32,
) -> Option<String> {
    let units = crate::domain::session_units(store, session_id).ok()?;
    let creator = most_recent_prior_creator(&units, evaluator_ord)?;
    crate::domain::get_work_output(store, &creator.id)
}

/// Pure selector: the highest-`ord` unit before `evaluator_ord` whose role is `Creator`.
/// (core#850, EX-05) [`crate::domain::UnitDenial::source`] when the evaluator≠creator second pass
/// could not run at all (an error, not a verdict).
pub(crate) const DENIAL_SOURCE_EVALUATOR_ERROR: &str = "evaluator_error";

/// (core#850, EX-05) The evaluator≠creator second pass as the fold reads it: the outcome, the
/// error text when the pass could not RUN, and the layer's denial — a REJECT names the pass's
/// decision and claim; an ERROR is its own structured denial ([`DENIAL_SOURCE_EVALUATOR_ERROR`]),
/// never an absent layer the gate approves without (the `.ok()` this replaces dropped it).
fn evaluator_layer(
    result: anyhow::Result<execute::EvaluationOutcome>,
    evaluator_cli: &str,
    ord: u32,
) -> (
    Option<execute::EvaluationOutcome>,
    Option<String>,
    Option<crate::domain::UnitDenial>,
) {
    match result {
        Ok(e) => {
            let denial = (!e.approved).then(|| crate::domain::UnitDenial {
                source: "evaluator".to_string(),
                reason: format!(
                    "evaluator ({evaluator_cli}) rejected unit {ord} (evaluator\u{2260}creator second \
                     pass, decision={})",
                    e.decision
                ),
                claim_id: Some(e.claim_id.clone()),
                rule_ids: e.policies.clone(),
                denied_tool: None,
                phase: None, // filled in by apply_unit with the unit-phase token
                findings_trimmed: false,
                refused: None,
                refused_before_run: Vec::new(),
            });
            (Some(e), None, denial)
        }
        Err(e) => {
            let why = format!("{e:#}");
            let denial = crate::domain::UnitDenial::new(
                DENIAL_SOURCE_EVALUATOR_ERROR,
                format!(
                    "the evaluator\u{2260}creator second pass ({evaluator_cli}) could not evaluate \
                     unit {ord}: {why} \u{2014} the gate does not approve without it"
                ),
            );
            (None, Some(why), Some(denial))
        }
    }
}

/// (core#850) [`crate::domain::UnitDenial::source`] when a Review/Test unit ran on a seat that
/// built the work it checks, on a run whose contract requires a distinct evaluator.
pub(crate) const DENIAL_SOURCE_SAME_SEAT_EVALUATOR: &str = "same_seat_evaluator";

/// A Review/Test agent unit's relation to the work it checks.
struct EvaluatorRelation {
    /// The most recent builder's seat, when identifiable.
    creator: Option<String>,
    /// Whether the unit's own seat is one of its builders' seats.
    on_builder_seat: bool,
    conflict: Option<String>,
    /// (core#1719) The conflict is a provider the seat was observed calling, not a seat key of
    /// the authors: what [`crate::domain::WorkUnit::provider_shared_seats`] records.
    provider_only: bool,
}

impl EvaluatorRelation {
    /// The gate's denial. `dead_end` ([`no_distinct_reviewer`]): no other seat of the run can
    /// review the work, so the words say that instead of asking for a reassign that cannot help.
    fn denial(
        &self,
        unit: &crate::domain::WorkUnit,
        dead_end: Option<&str>,
    ) -> crate::domain::UnitDenial {
        let next = dead_end.map_or_else(
            || {
                "reassign it to a distinct signed-in seat and approve to re-run, or relaunch \
                 with reduced assurance"
                    .to_string()
            },
            str::to_string,
        );
        crate::domain::UnitDenial::new(
            DENIAL_SOURCE_SAME_SEAT_EVALUATOR,
            format!(
                "unit {} ran on `{}`, {}; the run requires a distinct evaluator ({}) — {next}",
                unit.ord,
                unit.assigned_cli.as_deref().unwrap_or("unknown"),
                self.conflict
                    .as_deref()
                    .unwrap_or("the seat that authored the work"),
                crate::assurance::DISTINCT_EVALUATOR
            ),
        )
    }
}

/// (core#1719) Why `seat` cannot review the work `unit` checks independently, or `None`: a seat
/// key of the work's authors, a seat this unit's gate already denied for calling an author's
/// provider (the record, [`crate::domain::WorkUnit::provider_shared_seats`]), or a seat this
/// process last saw calling one.
pub(crate) fn not_distinct_reviewer(
    units: &[crate::domain::WorkUnit],
    unit: &crate::domain::WorkUnit,
    seat: &str,
) -> Option<String> {
    reviewer_conflict(units, unit, seat, None)
}

/// Scheduling may use the live provider cache. Historical evidence must use
/// only the observations saved for that work, even across a daemon restart.
pub(crate) fn reviewer_conflict(
    units: &[crate::domain::WorkUnit],
    unit: &crate::domain::WorkUnit,
    seat: &str,
    observed: Option<&[crate::observed_provider::Provider]>,
) -> Option<String> {
    let authors = work_authors(units, unit.ord);
    let providers = work_author_providers(units, unit.ord);
    if let Some(reason) = crate::assurance::bom::edits::conflict(units, unit, seat, observed) {
        return Some(reason);
    }
    crate::observed_provider::shares_identity(seat, observed, &authors, &providers).or_else(|| {
        unit.provider_shared_seats
            .iter()
            .any(|s| s == seat)
            .then(|| {
                format!(
                    "`{seat}` was seen at this step's gate calling a provider of the work's \
                     authors ({})",
                    authors.join(", ")
                )
            })
    })
}

/// (core#1719) THE dead end of a distinct-evaluator review, in plain words, or `None` while a
/// retry could still go somewhere: `unit`'s own seat is on its record as calling an author's
/// provider, and no other seat of `roster` (benched ones included: a seat signed back in can take
/// a reassign) could review the work, by [`not_distinct_reviewer`], the unit's failed seats and
/// the seats its skill admits. A retry would land on the same seat and be denied the same way, so
/// the words say so, and name a helper outside the run that could review it when one is set up.
pub(crate) fn no_distinct_reviewer(
    units: &[crate::domain::WorkUnit],
    unit: &crate::domain::WorkUnit,
    roster: &[String],
) -> Option<String> {
    use crate::domain::StageKind;
    if unit.tool_cmd.is_some() || !matches!(unit.stage, StageKind::Review | StageKind::Test) {
        return None;
    }
    let seat = unit.assigned_cli.as_deref()?;
    if !unit.provider_shared_seats.iter().any(|s| s == seat) {
        return None;
    }
    let mut why: Vec<String> = Vec::new();
    for k in roster.iter().filter(|k| k.as_str() != seat) {
        match not_distinct_reviewer(units, unit, k) {
            Some(w) => why.push(w),
            None if unit.worker_failed_clis.contains(k) => {
                why.push(format!("`{k}` already failed on this step"));
            }
            None if !crate::distribute::seat_admits_unit(unit, k, None) => {
                why.push(format!("`{k}` cannot take this step"));
            }
            None => return None,
        }
    }
    let others = if why.is_empty() {
        String::new()
    } else {
        format!("; {}", why.join("; "))
    };
    let outside = match outside_reviewer(units, unit, roster) {
        Some(k) => format!(
            "`{k}` could review it, but it is not one of this run's helpers: start the job again \
             with `{k}` among its helpers, or relaunch with reduced assurance"
        ),
        None => "start the job again with a helper that calls another provider, or relaunch \
                 with reduced assurance"
            .to_string(),
    };
    Some(format!(
        "no distinct reviewer remains among this run's helpers (`{seat}` calls a provider of the \
         work's authors{others}), so a retry would run on `{seat}` again and be denied the same \
         way: {outside}"
    ))
}

/// The same-seat evaluator denial of `unit` with its remedy: the provider dead end
/// ([`no_distinct_reviewer`]), else (G19) the relaunch words when no other seat of `cli_keys` could
/// take the review at all ([`no_reassign_target`]), else the reassign words.
fn same_seat_denial(
    units: &[crate::domain::WorkUnit],
    unit: &crate::domain::WorkUnit,
    rel: &EvaluatorRelation,
    cli_keys: &[String],
) -> crate::domain::UnitDenial {
    let dead_end = no_distinct_reviewer(units, unit, cli_keys)
        .or_else(|| no_reassign_target(units, unit, cli_keys));
    rel.denial(unit, dead_end.as_deref())
}

/// (G19) The words of a same-seat evaluator denial when NO other seat of `roster` could take the
/// unit (every other seat authored the work, or is known to share its provider): the gate then
/// offers no reassign, so the denial must not ask for one. `None` while some other seat could review
/// it. Judged by seat key alone ([`crate::observed_provider::shares_identity`] without providers),
/// the widest reading of "could take it", so the "relaunch" words never appear beside a reassign
/// action (a provider-only conflict still leaves the gate's reassign open).
pub(crate) fn no_reassign_target(
    units: &[crate::domain::WorkUnit],
    unit: &crate::domain::WorkUnit,
    roster: &[String],
) -> Option<String> {
    let seat = unit.assigned_cli.as_deref()?;
    let authors = work_authors(units, unit.ord);
    if roster
        .iter()
        .filter(|k| k.as_str() != seat)
        .any(|k| crate::observed_provider::shares_identity(k, Some(&[]), &authors, &[]).is_none())
    {
        return None;
    }
    Some(
        "no other seat of this run can review it: start the job again with a helper that calls \
         another provider, or relaunch with reduced assurance"
            .to_string(),
    )
}

/// (core#1719) A helper outside the run that could review `unit`'s work: the first usable
/// registry seat that can work, is not in `roster`, and is not known to share the authors' seat
/// keys or providers. `None` when no such seat is set up.
fn outside_reviewer(
    units: &[crate::domain::WorkUnit],
    unit: &crate::domain::WorkUnit,
    roster: &[String],
) -> Option<String> {
    let in_run = |k: &str| {
        roster
            .iter()
            .any(|r| r == k || crate::team::runner::seat_key(r) == k)
    };
    crate::registry_roster()
        .into_iter()
        .filter(|c| c.health.as_ref().is_none_or(|h| h.usable))
        .filter(|c| c.seat_eligible_for_work && !c.headless_invocation.trim().is_empty())
        .map(|c| c.key)
        .find(|k| !in_run(k) && not_distinct_reviewer(units, unit, k).is_none())
}

/// A history-only conflict can veto a review even without a positive review subject.
fn evaluator_relation(
    units: &[crate::domain::WorkUnit],
    unit: &crate::domain::WorkUnit,
    own_observed: Option<&[crate::observed_provider::Provider]>,
) -> Option<EvaluatorRelation> {
    use crate::domain::StageKind;
    if unit.tool_cmd.is_some() || !matches!(unit.stage, StageKind::Review | StageKind::Test) {
        return None;
    }
    let builder = units
        .iter()
        .filter(|u| u.ord < unit.ord && authors_work(u))
        .max_by_key(|u| u.ord);
    // (DES-CATALOG-002 §5.1) A cited-findings recheck of a report has no tree author when its
    // gatherers are read steps: its gatherers are its authors, so the relation still holds.
    let gatherers = report_gatherer_seats(units, unit);
    let authors = work_authors(units, unit.ord);
    let providers = work_author_providers(units, unit.ord);
    let conflict = unit.assigned_cli.as_deref().and_then(|seat| {
        crate::assurance::bom::edits::conflict(units, unit, seat, own_observed).or_else(|| {
            crate::observed_provider::shares_identity(seat, own_observed, &authors, &providers)
        })
    });
    // A recorded fixer can disqualify this seat. The stamp alone cannot earn
    // DISTINCT_EVALUATOR on a step that had no builder or report to check.
    if builder.is_none() && gatherers.is_empty() && conflict.is_none() {
        return None;
    }
    // A possible edit source can veto a reviewer without any network observation.
    // Only an observed overlap belongs on the durable provider denial list.
    let provider_only = conflict.is_some()
        && own_observed.is_some_and(|seen| seen.iter().any(|p| providers.contains(p)))
        && unit.assigned_cli.as_deref().is_some_and(|seat| {
            crate::observed_provider::shares_identity(seat, Some(&[]), &authors, &[]).is_none()
        });
    Some(EvaluatorRelation {
        creator: builder
            .and_then(|u| {
                if authors_by_dispatch(u) {
                    u.assigned_cli.clone()
                } else if let [fixer] = u.authored_by.as_slice() {
                    Some(fixer.clone())
                } else {
                    None
                }
            })
            .or_else(|| gatherers.last().cloned()),
        on_builder_seat: conflict.is_some(),
        conflict,
        provider_only,
    })
}

/// A creator or code-writing agent is an author at every stage, just as in
/// [`crate::plan::is_creator_step`]. Also keep the Build/Recon rule for older workflows.
/// Assignment, dispatch history, and later gates must agree about who wrote the work.
pub(crate) fn authors_by_dispatch(u: &crate::domain::WorkUnit) -> bool {
    use crate::domain::StageKind;
    u.tool_cmd.is_none()
        && (crate::plan::agent_is_creator(u.role, u.executes_code)
            || (matches!(u.stage, StageKind::Build | StageKind::Recon) && !is_read_step(u)))
}

/// A step whose own seat authors nothing a later review or test checks: a team member's read step
/// ([`is_member_read_step`]) or a GUARDED read step ([`is_guarded_read_step`]).
pub(crate) fn is_read_step(u: &crate::domain::WorkUnit) -> bool {
    is_member_read_step(u) || is_guarded_read_step(u)
}

/// (PRODUCT-WORKS J6) A read-only recon step the worktree guard held to the tree — a recon stage,
/// a neutral role, no code, `worktree_guarded` — that left the tree as it found it (no mutation
/// recorded, or one the guard restored). Its seat produced nothing in the tree a review checks:
/// counting it as an author made run 9bd0f728's floor-added `architecture` recon on codex read as
/// "codex built this work", and every codex review of claude's build was denied
/// `same_seat_evaluator`. A guarded step whose edit was KEPT (the operator approved retrying on the
/// changed tree) did change the tree, and stays an author.
pub(crate) fn is_guarded_read_step(u: &crate::domain::WorkUnit) -> bool {
    u.stage == crate::domain::StageKind::Recon
        && u.role == crate::workflow::PhaseRole::Neutral
        && !u.executes_code
        && u.worktree_guarded
        && u.worktree_mutation.as_ref().is_none_or(|m| m.restored)
}

/// Writers for review coverage and input binding, including a repaired read step.
/// Reviewer exclusions also consider history outside this set ([`fallback_author_unit`]).
pub(crate) fn authors_work(u: &crate::domain::WorkUnit) -> bool {
    authors_by_dispatch(u) || (u.tool_cmd.is_none() && is_read_step(u) && !u.authored_by.is_empty())
}

/// A retained edit or floor fix records its own seat. A later assignment on
/// a non-writing step does not identify the author of that change.
fn author_seats(u: &crate::domain::WorkUnit) -> impl Iterator<Item = &String> {
    u.assigned_cli
        .iter()
        .filter(|_| authors_by_dispatch(u))
        .chain(u.authored_by.iter())
}

/// (DES-TEAMING-002 §8.8, operator decision 2026-10-18) A member's READ step — `owner: team`, a
/// recon stage, a neutral role, no code — authors nothing a review or test judges: it changes no
/// tree (the worktree guard holds it to that), and the run's work is the PA's, the PA having
/// accepted the member's notes. Counting its seat as an author would leave a two-seat roster no
/// distinct evaluator for the PA's build. A member's Build step, or any step that executes code,
/// is still an author.
pub(crate) fn is_member_read_step(u: &crate::domain::WorkUnit) -> bool {
    u.owner == crate::workflow::StepOwner::Team
        && u.stage == crate::domain::StageKind::Recon
        && u.role == crate::workflow::PhaseRole::Neutral
        && !u.executes_code
}

/// (crew#972) Exclude earlier writing seats and all recorded agent authors,
/// including a fix on an otherwise non-writing Review or Test.
///
/// (DES-CATALOG-002 §5.1, REPORT-AUTHOR PROVENANCE) When the unit at `ord` carries a rubric that
/// excludes gatherers (cited findings, fidelity to source), the seats of the plan's earlier agent
/// `understand` units are its authors too, GUARDED READ STEPS INCLUDED ([`report_gatherer_seats`]):
/// a report's gatherer never rechecks its own findings.
pub(crate) fn work_authors(units: &[crate::domain::WorkUnit], ord: u32) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for u in units.iter().filter(|u| fallback_author_unit(u, ord)) {
        for s in author_seats(u) {
            if !out.contains(s) {
                out.push(s.clone());
            }
        }
    }
    if let Some(checker) = units.iter().find(|u| u.ord == ord) {
        for s in report_gatherer_seats(units, checker) {
            if !out.contains(&s) {
                out.push(s);
            }
        }
    }
    out
}

/// (core#1540) Conservatively exclude observed providers of contributing units.
/// A unit's observations span attempts and do not identify a particular fixer.
pub(crate) fn work_author_providers(
    units: &[crate::domain::WorkUnit],
    ord: u32,
) -> Vec<crate::observed_provider::Provider> {
    let checker = units.iter().find(|u| u.ord == ord);
    let answer = checker.and_then(|c| checked_answer_ord(units, c));
    let mut out = Vec::new();
    for edit in crate::assurance::bom::edits::possible(units, ord) {
        for provider in &edit.providers {
            if !out.contains(provider) {
                out.push(provider.clone());
            }
        }
    }
    for u in units.iter().filter(|u| {
        fallback_author_unit(u, ord)
            || checker.is_some_and(|c| report_author_unit(u, c))
            || answer == Some(u.ord)
    }) {
        for p in &u.observed_providers {
            if !out.contains(p) {
                out.push(p.clone());
            }
        }
    }
    out
}

/// (DES-CATALOG-002 §5.1) A report's gatherer: an agent unit of the catalog `understand` entry,
/// read step or not — except the PA's scope step, which states what the plan will touch and
/// gathers no finding.
pub(crate) fn is_report_gatherer(u: &crate::domain::WorkUnit) -> bool {
    u.tool_cmd.is_none()
        && u.catalog.as_deref() == Some("understand")
        && u.phase_id() != Some(crate::plan_gate::SCOPE_STEP_ID)
}

/// (DES-CATALOG-002 §5.1) The seats that gathered what a cited-findings (or fidelity-to-source)
/// unit rechecks: earlier `understand` units and report steps (core#1366), including their prior
/// seats, whether or not they are read steps. Empty when the rubric does not exclude gatherers.
pub(crate) fn report_gatherer_seats(
    units: &[crate::domain::WorkUnit],
    checker: &crate::domain::WorkUnit,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let answer = checked_answer_ord(units, checker);
    for u in units
        .iter()
        .filter(|u| report_author_unit(u, checker) || answer == Some(u.ord))
    {
        for s in u
            .assigned_cli
            .iter()
            .chain(u.authored_by.iter())
            .chain(u.gathered_by.iter())
        {
            if !out.contains(s) {
                out.push(s.clone());
            }
        }
    }
    out
}

// (core#1366) Earlier reports author the findings a later report rechecks too.
/// A read-only workflow may produce its whole answer in an understand step. When a plain
/// critique follows that answer, its author cannot also evaluate it. Keep the ordinary rule for
/// reviews of a creator's work, rubric-specific checks, and the lead's scope step. Both initial
/// distribution and subsequent dispatches consult the same assignment and gatherer history.
fn checked_answer_ord(
    units: &[crate::domain::WorkUnit],
    checker: &crate::domain::WorkUnit,
) -> Option<u32> {
    use crate::workflow::PhaseRole;
    if !checker.team_run
        || checker.tool_cmd.is_some()
        || checker.role != PhaseRole::Evaluator
        || checker.catalog.as_deref() != Some("critique")
        || checker.rubric.is_some()
    {
        return None;
    }
    let prior = units.iter().filter(|u| u.ord < checker.ord);
    if prior.clone().any(|u| u.role == PhaseRole::Creator) {
        return None;
    }
    let answer = prior.max_by_key(|u| u.ord)?;
    (answer.role == PhaseRole::Neutral && is_report_gatherer(answer)).then_some(answer.ord)
}

fn report_author_unit(u: &crate::domain::WorkUnit, checker: &crate::domain::WorkUnit) -> bool {
    u.ord < checker.ord
        && crate::rubric::excludes_gatherers(checker.rubric.as_deref())
        && (is_report_gatherer(u)
            || (u.tool_cmd.is_none() && crate::rubric::excludes_gatherers(u.rubric.as_deref())))
}

/// (operator ruling 2026-10-14, the fallback judge) The BINARIES every author of the work a unit at
/// `ord` checks actually ran ([`crate::domain::WorkUnit::authored_binaries`]) for each earlier
/// [`fallback_author_unit`] (Build/Recon, or Creator-role of any stage). `None` when an author's
/// binary cannot be established ([`author_binaries_known`]: a history from before the record).
pub(crate) fn work_author_binaries(
    units: &[crate::domain::WorkUnit],
    ord: u32,
) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for edit in crate::assurance::bom::edits::possible(units, ord) {
        if edit.seat.trim().is_empty() || edit.binaries.is_empty() {
            return None;
        }
        for bin in &edit.binaries {
            if !out.contains(bin) {
                out.push(bin.clone());
            }
        }
    }
    for u in units.iter().filter(|u| fallback_author_unit(u, ord)) {
        if !author_binaries_known(u) {
            return None;
        }
        for b in &u.authored_binaries {
            if !out.contains(b) {
                out.push(b.clone());
            }
        }
    }
    Some(out)
}

/// Shared exclusion history for reviewers and fallback judges. A legacy
/// binary record can exclude a judge even when there is no saved seat key.
pub(crate) fn fallback_author_unit(u: &crate::domain::WorkUnit, ord: u32) -> bool {
    u.ord < ord
        && u.tool_cmd.is_none()
        && (authors_by_dispatch(u) || !u.authored_by.is_empty() || !u.authored_binaries.is_empty())
}

/// Fallback judges also avoid possible edit sources and ambiguous legacy assignments.
pub(crate) fn fallback_work_authors(units: &[crate::domain::WorkUnit], ord: u32) -> Vec<String> {
    let mut out = work_authors(units, ord);
    for edit in crate::assurance::bom::edits::possible(units, ord) {
        if !edit.seat.trim().is_empty() && !out.contains(&edit.seat) {
            out.push(edit.seat.clone());
        }
    }
    // Preserve the fallback's conservative seat exclusion on a binary-only
    // legacy record. Never replace a recorded fixer with a reassigned seat.
    for u in units.iter().filter(|u| {
        fallback_author_unit(u, ord)
            && !u.authored_binaries.is_empty()
            && u.authored_by.is_empty()
            && !is_read_step(u)
    }) {
        if let Some(s) = &u.assigned_cli {
            if !out.contains(s) {
                out.push(s.clone());
            }
        }
    }
    out
}

/// Whether every binary that authored `u` is recorded: `authored_by` and `authored_binaries` are
/// stamped together ([`crate::domain::stamp_author`]); authors with no binary, or the
/// [`crate::domain::UNKNOWN_AUTHOR_BINARY`] mark, is a history from before the record (a
/// never-dispatched unit has neither).
pub(crate) fn author_binaries_known(u: &crate::domain::WorkUnit) -> bool {
    // A Creator-role unit outside Build/Recon records binaries only (no `authored_by`): one that
    // was dispatched (`last_attempt`) with none recorded is a history from before the record.
    let dispatched_unrecorded = u.authored_binaries.is_empty()
        && (!u.authored_by.is_empty()
            || (u.role == crate::workflow::PhaseRole::Creator && u.last_attempt.is_some()));
    !dispatched_unrecorded
        && !u
            .authored_binaries
            .iter()
            .any(|b| b == crate::domain::UNKNOWN_AUTHOR_BINARY)
}

/// (rig run ea73afc0) The lead of a floor denial whose attempt declared no change but changed
/// the tree anyway: the engine read it as a change (the floor ran on the new tree), and the gate
/// says so, so the operator sees why the floor ran again. Empty otherwise.
pub(crate) fn no_change_contradicted_note(
    output: &str,
    evidence: &crate::workflow::UnitEvidence,
) -> &'static str {
    if evidence.tree_changed == Some(true) && crate::actor::no_change_line(output).is_some() {
        NO_CHANGE_CONTRADICTED
    } else {
        ""
    }
}

/// [`no_change_contradicted_note`]'s words.
pub(crate) const NO_CHANGE_CONTRADICTED: &str =
    "the attempt said no change was needed but changed \
     the tree, so it was read as a change and the floor ran on the new tree: ";

/// (core#1168, core#1186) An operator's floor override CARRIED onto a later failed floor of this
/// run, so the identical (or a narrower) failure does not ask the operator again. `Some` when the
/// report ran its checks (no sandbox or detection error, nothing timed out or unfinished), is keyed,
/// and EITHER:
/// - (core#1168, exact) this is a verify floor whose every failing check it REUSED (not voided)
///   from a creator floor, and the operator overrode that unit's floor at the very attempt whose
///   result was reused, on the same tree and base; OR
/// - (core#1186, subset) an override given at a gate of this run, on the SAME tree and base, named
///   its failing tests ([`crate::assurance::FloorOverride::failing`]), every check that fails here
///   named its failures too, and each of them is in that list. Another attempt, a reused or a
///   fresh result, the next floor or the verify floor: the tree, the base and the tests decide.
///
/// Anything new asks again: a test the override did not name, a check that failed without naming
/// its tests, another tree or base, a timeout. Overrides that were themselves carried are never a
/// source. The carried judgment keeps the operator's name and rationale, names THIS floor's result
/// and key (so a deliver phase on a verify key can stand on it) and says where it came from.
/// `phase_of` names a unit's phase for the label.
pub(crate) fn carried_floor_override(
    session: Option<&crate::domain::AgentSession>,
    session_id: &str,
    unit: &crate::domain::WorkUnit,
    attempt: u32,
    report: &crate::repo_checks::RepoChecksReport,
    // The report is this unit's last result carried onto an unchanged tree (a copy, not a run).
    copy: bool,
    phase_of: &dyn Fn(u32) -> Option<String>,
) -> Option<crate::assurance::OperatorJudgment> {
    let session = session?;
    let key = report.key.as_ref()?;
    let failing: Vec<&str> = report
        .checks
        .iter()
        .filter(|c| c.denies())
        .map(|c| c.name.as_str())
        .collect();
    // A check that did not finish is never a reused result (the creator record keeps finished
    // checks only) and has no complete list of failing tests.
    // Never the deliver unit (its own override rule keys on the shipped tree, base and checks), a
    // tool step, or an operator's explicit re-run (a fresh word was asked for) — on every path
    // into this function, the unchanged-tree carry included (xreview on #1203).
    if failing.is_empty()
        || crate::deliver_lift::is_deliver_unit(unit)
        || unit.tool_cmd.is_some()
        || report.recheck.is_some()
        || report.requested_rerun.is_some()
        || report.sandbox_error.is_some()
        || report.detect_error.is_some()
        || report.timed_out()
        || report
            .checks
            .iter()
            .any(|c| c.denies() && c.did_not_finish())
    {
        return None;
    }
    let own = |j: &&crate::assurance::OperatorJudgment| {
        j.floor_override
            .as_ref()
            .is_some_and(|f| f.carried_from.is_none())
    };
    // (core#1168) The exact rule: every failing check reused from the overridden creator result.
    // Names are not unique across directories, so a name that also ran fresh here is not reused.
    let exact = report
        .reused_from
        .as_ref()
        .filter(|r| r.voided.is_none())
        .filter(|reuse| {
            failing
                .iter()
                .all(|n| reuse.reused.iter().any(|r| r == n) && !reuse.fresh.iter().any(|f| f == n))
        })
        .and_then(|reuse| {
            session
                .assurance
                .floor_overrides
                .iter()
                .rev()
                .filter(own)
                .find(|j| {
                    let f = j.floor_override.as_ref().expect("own");
                    f.key.as_ref().is_some_and(|k| {
                        f.ord == reuse.ord
                            && f.attempt == reuse.attempt
                            && k.tree == key.tree
                            && k.base == key.base
                    })
                })
                .map(|j| (j, reuse.phase.clone()))
        });
    // (core#1186) The identity rule: this floor holds a copy of the very failure overridden (a
    // verify floor's reuse, an unchanged-tree carry), whichever attempt the override was given at.
    // Only for a report that IS a copy of an earlier result: every failing check reused (not
    // voided, not also fresh) from a creator record, or the caller's unchanged-tree carry
    // (`copy`). A fresh run is never compared by identity.
    let all_reused = report
        .reused_from
        .as_ref()
        .filter(|r| r.voided.is_none())
        .is_some_and(|reuse| {
            failing
                .iter()
                .all(|n| reuse.reused.iter().any(|r| r == n) && !reuse.fresh.iter().any(|f| f == n))
        });
    // The unit whose result this is: the creator unit a verify floor reused, or this unit for an
    // unchanged-tree carry. An override of another unit's floor is never this result's.
    let source_ord = if copy {
        Some(unit.ord)
    } else {
        report.reused_from.as_ref().map(|r| r.ord)
    };
    let identity = || {
        if !(copy || all_reused) {
            return None;
        }
        let source_ord = source_ord?;
        let now = report.result_fingerprint()?;
        session
            .assurance
            .floor_overrides
            .iter()
            .rev()
            .filter(own)
            .find(|j| {
                let f = j.floor_override.as_ref().expect("own");
                f.key
                    .as_ref()
                    .is_some_and(|k| k.tree == key.tree && k.base == key.base)
                    && f.ord == source_ord
                    && f.fingerprint.as_deref() == Some(now.as_str())
            })
            .map(|j| {
                let ord = j.floor_override.as_ref().expect("own").ord;
                (j, phase_of(ord))
            })
    };
    // (core#1186) The subset rule: the same tree and base, and every failing test already ruled on
    // (both lists complete and file-qualified, `failing_set`).
    let subset = || {
        let now = report.failing_set()?;
        session
            .assurance
            .floor_overrides
            .iter()
            .rev()
            .filter(own)
            .find(|j| {
                let f = j.floor_override.as_ref().expect("own");
                f.key
                    .as_ref()
                    .is_some_and(|k| k.tree == key.tree && k.base == key.base)
                    && f.failing
                        .as_ref()
                        .is_some_and(|ruled| now.iter().all(|t| ruled.contains(t)))
            })
            .map(|j| {
                let ord = j.floor_override.as_ref().expect("own").ord;
                (j, phase_of(ord))
            })
    };
    let (judgment, phase) = exact.or_else(identity).or_else(subset)?;
    let overridden = judgment.floor_override.as_ref().expect("own");
    let layer = report.denial_source().to_string();
    let phase = phase.unwrap_or_else(|| "the creator floor".to_string());
    Some(crate::assurance::OperatorJudgment {
        by: judgment.by.clone(),
        at: crate::interaction::now_millis(),
        note: judgment.note.clone(),
        reason: Some(report.denial_reason()),
        floor_override: Some(crate::assurance::FloorOverride {
            result_id: format!("{session_id}:unit-{}:attempt-{attempt}:{layer}", unit.ord),
            layer,
            ord: unit.ord,
            attempt,
            tree: report.tree.clone().or_else(|| Some(key.tree.clone())),
            label: crate::assurance::carried_override_label(&phase, overridden.ord),
            key: Some(key.clone()),
            carried_from: Some(overridden.result_id.clone()),
            failing: report.failing_set(),
            fingerprint: report.result_fingerprint(),
        }),
        judge_stand_in: None,
    })
}

/// (core#1392) The label of floor checks the OPERATOR waived (`accept_partial`, named at the
/// gate): "tests waived by the operator (`accept_partial`): test". `None` when nothing was waived,
/// or the waived set was replaced by checks that ran (a `targeted` re-run's full suite).
///
/// A `targeted` re-run's waiver is labelled too when no targeted command ran in its place: a
/// report a daemon from before core#1392 stored (its targeted re-run waived the tests outright)
/// still carries onto an unchanged tree, and must say what it is.
pub(crate) fn operator_waiver(r: &crate::repo_checks::RepoChecksReport) -> Option<String> {
    use crate::repo_checks::FloorRerunMode;
    let mode = match r.rerun {
        _ if r.waived.is_empty() => return None,
        Some(FloorRerunMode::AcceptPartial) => "`accept_partial`",
        Some(FloorRerunMode::Targeted) if !r.checks.iter().any(|c| c.name == "test_targeted") => {
            "`targeted`, with no targeted command"
        }
        _ => return None,
    };
    let tests = r
        .waived
        .iter()
        .all(|w| crate::repo_checks::is_test_set_check(w));
    Some(format!(
        "{} waived by the operator ({mode}): {}",
        if tests { "tests" } else { "checks" },
        r.waived.join(", ")
    ))
}

// The run records and announces a new judge binding before it builds the receipt.
// Match review::record here too. The non-actor driver has no typed observations.
fn judge_lacked_verdict(
    judge: &crate::validator::AgentVerdict,
    actor_review: Option<(
        crate::workflow::StepStatus,
        Option<crate::validator::JudgeDecision>,
    )>,
) -> bool {
    use crate::validator::JudgeDecision::{Pass, Reject};
    actor_review.is_some_and(|(status, decision)| {
        status != crate::workflow::StepStatus::Ok
            || judge.seat_failure.is_some()
            || !matches!(
                (decision, judge.pass),
                (Some(Pass), true) | (Some(Reject), false)
            )
    })
}

// A seat can run without giving a verdict. Only narrow current actor answers.
// An actual rejection or a PASS vetoed by another layer remains an answer.
fn project_review_answers(
    unit: &crate::domain::WorkUnit,
    receipt: &mut crate::assurance::AssuranceReceipt,
) {
    use crate::assurance::ReviewOutcome::{ChangesRequested, Pass};
    use crate::standin::{Role, STATE_ANSWERED, STATE_FAILED};
    let attempt = receipt.attempt;
    let reviews = &receipt.reviews;
    let prior = unit
        .assurance
        .as_ref()
        .and_then(|r| r.roles.as_deref())
        .unwrap_or_default();
    for row in receipt.roles.iter_mut().flatten() {
        if row.state != STATE_ANSWERED || row.ord != Some(unit.ord) {
            continue;
        }
        let Some(role) = [Role::Evaluator, Role::Judge, Role::QeReviewer]
            .into_iter()
            .find(|r| r.as_str() == row.role)
        else {
            continue;
        };
        // A neutral read can have a stand-in seat and a valid answer
        // without an evaluator contract. Its answer is not a verdict.
        if role == Role::Evaluator && unit.role == crate::workflow::PhaseRole::Neutral {
            continue;
        }
        if role == Role::Evaluator && row.attempt == Some(attempt) {
            // Only the history-verified evaluator replay in review::record
            // can carry an earlier turn. Preserve its actual producing attempt.
            if let Some(kept) = reviews.iter().find(|r| {
                r.role == role
                    && r.ord == unit.ord
                    && r.seat == row.seat
                    && r.seat.as_deref().is_some_and(|s| !s.trim().is_empty())
                    && r.attempt < attempt
                    && r.outcome == Pass
                    && r.subject.is_some()
                    && unit
                        .requested_rejudge
                        .as_ref()
                        .is_some_and(|a| a.consumed && a.attempt == r.attempt)
            }) {
                row.attempt = Some(kept.attempt);
                continue;
            }
        }
        if row.attempt != Some(attempt) {
            // A floor retry can carry a QE turn verbatim. Its "verdict" marker
            // also covers inconclusive turns. Preserve the original role state.
            if role == Role::QeReviewer && row.attempt.is_some_and(|a| a < attempt) {
                if let Some(old) = prior.iter().find(|old| {
                    old.role == row.role
                        && old.ord == row.ord
                        && old.attempt == row.attempt
                        && old.seat == row.seat
                        && old.filled == row.filled
                        && old.subject == row.subject
                }) {
                    row.state.clone_from(&old.state);
                }
            }
            continue;
        }
        if !reviews.iter().any(|r| {
            r.ord == unit.ord
                && r.attempt == attempt
                && r.role == role
                && r.seat == row.seat
                && r.seat.as_deref().is_some_and(|s| !s.trim().is_empty())
                && matches!(r.outcome, Pass | ChangesRequested)
        }) {
            row.state = STATE_FAILED.to_string();
        }
    }
}

#[cfg(test)]
#[path = "pipeline_attempt_projection_tests.rs"]
mod attempt_projection_tests;

/// What the fold observed, for [`gate_receipt`].
struct GateFacts<'a> {
    own_observed: Option<&'a [crate::observed_provider::Provider]>,
    /// `None`: no pinned validator; `Some(Ok)`: it reached a verdict; `Some(Err)`: it reached none.
    pinned: Option<Result<(), String>>,
    /// `None`: the floor did not apply; `Some(Ok)`: checks executed; `Some(Err((reason, detail)))`.
    checks: Option<Result<(), (&'static str, Option<String>)>>,
    /// (core#1392) The operator's waiver of floor checks this gate stood on ([`operator_waiver`]).
    checks_waived: Option<String>,
    judge: Option<&'a crate::validator::AgentVerdict>,
    judge_skipped: Option<&'a str>,
    /// (core#1799) Why no judge was due at this gate ([`judge_not_due`]): recorded as a skip when
    /// the run's contract lists `judge` and no judge ran or was skipped.
    judge_not_due: (&'static str, String),
    /// (DES-RULE-CHECK-001 S2) The review step's rule check, when it ran.
    rules: Option<&'a crate::rule_check::RuleCheckReport>,
    eval_ran: bool,
    eval_error: Option<&'a str>,
    tree: Option<String>,
    /// (DES-STANDIN-001 §5.1, T-R11) The isolated QE reviewer's record at this gate, when the unit
    /// took one: on a stand-in-aware run its seat is the `qe_reviewer` role.
    qe: Option<&'a crate::domain::QeReview>,
}

/// Confirm only the offered judges before interpreting a gate or recording a pre-send
/// refusal. Persisting a binding spends its slot. This does not resolve the gate.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fold_stand_in_judges<'a>(
    store: &mut dyn wicked_apps_core::GraphStore,
    session_id: &str,
    unit: &crate::domain::WorkUnit,
    attempt: u32,
    agent_verdict: Option<&crate::validator::AgentVerdict>,
    actor_review: Option<(
        crate::workflow::StepStatus,
        Option<crate::validator::JudgeDecision>,
    )>,
    evidence: &'a crate::workflow::UnitEvidence,
    assurance: &mut crate::assurance::RunAssurance,
    emit: &mut dyn FnMut(CoreEvent),
) -> anyhow::Result<std::borrow::Cow<'a, crate::workflow::UnitEvidence>> {
    // (DES-STANDIN-001 §3.6) A stand-in judge answered: its binding joins the run's record here, on
    // the single writer, before the receipt reads it, and is announced. Only the key the actor
    // offered this unit is recorded (`standin::judge_answered`). (core#1944) The rule check's
    // stand-in is the same offer; seated for the rules alone and ruling none, it took part and
    // `failed`, so its slot is spent all the same.
    let keys = stand_in_judge_keys(agent_verdict, evidence.rule_check.as_ref());
    // (core#1944) The stand-in key this fold confirmed as the unit's own offer, if any.
    let mut confirmed: Option<String> = None;
    if !keys.is_empty() {
        let roster = crate::registry_roster();
        if let Some(mut s) = crate::domain::get_session(&*store, session_id)? {
            // (core#1965) The deliver step has no seat of its own: its rule check's stand-in is the
            // offer on a seat that authored the work.
            let judged = if crate::deliver_lift::is_deliver_unit(unit) {
                crate::standin::delivery_judge_units(
                    &crate::domain::session_units(&*store, session_id)?,
                    unit,
                )
            } else {
                vec![unit.clone()]
            };
            if let Some((key, mut b)) = keys.iter().find_map(|k| {
                judged.iter().find_map(|u| {
                    crate::standin::judge_answered(
                        &s.assurance,
                        u,
                        attempt,
                        &roster,
                        &s.clis,
                        &s.benched_seats,
                        k,
                    )
                    .map(|b| (*k, b))
                })
            }) {
                if let Some(v) = agent_verdict.filter(|v| v.judge_cli.as_deref() == Some(key)) {
                    if judge_lacked_verdict(v, actor_review) {
                        b.state = crate::standin::STATE_FAILED.to_string();
                    }
                } else {
                    // (core#1985) Seated for the rules alone: the rule check's stand-in, recorded
                    // as one (the delivery line lists the run's bindings by role; it read as a
                    // second judge).
                    b.role = crate::standin::Role::RuleJudge;
                    if !evidence
                        .rule_check
                        .as_ref()
                        .is_some_and(|rc| rule_stand_in_ruled(rc, key))
                    {
                        b.state = crate::standin::STATE_FAILED.to_string();
                    }
                }
                confirmed = Some(key.to_string());
                let display = b.display().to_string();
                s.assurance.stand_ins.push(b.clone());
                crate::standin::note_label(&mut s.assurance, &b, &display);
                put_node(store, s.to_node())?;
                emit(CoreEvent::StandInSeated {
                    session: session_id.to_string(),
                    ord: Some(unit.ord),
                    label: crate::standin::label(&b, &display),
                    binding: b,
                });
                *assurance = s.assurance;
            }
        }
    }
    // (core#1944) Fail closed: no rule verdict counts on a stand-in the run's record does not hold.
    // The stand-in this check ran on counts only as the offer this fold just confirmed; one a row
    // carries from an earlier check only as a binding the run recorded. Every other row a `~` key
    // ruled is unchecked, so the gate holds on it as on any rule nobody could rule.
    if let Some(rc) = evidence.rule_check.as_ref() {
        let current = rule_stand_in(rc);
        let valid = |k: &str| {
            if Some(k) == current {
                confirmed.as_deref() == Some(k)
            } else {
                crate::standin::binding_for(assurance, Some(k)).is_some()
            }
        };
        if unrecorded_stand_in_rows(rc, &valid) {
            let mut changed = evidence.clone();
            if let Some(rc) = changed.rule_check.as_mut() {
                drop_unrecorded_stand_ins(rc, &valid);
            }
            return Ok(std::borrow::Cow::Owned(changed));
        }
    }
    Ok(std::borrow::Cow::Borrowed(evidence))
}

/// (DES-STANDIN-001 §3.6, core#1944) The stand-in keys this unit's judges ran on, for the fold to
/// record: the semantic judge's, then the rule check's ([`rule_stand_in`]), each once. Both take
/// the one judge offer the actor made the unit ([`crate::standin::judge_offer`]); the fold records
/// the first that IS that offer ([`crate::standin::judge_answered`]).
fn stand_in_judge_keys<'a>(
    agent_verdict: Option<&'a crate::validator::AgentVerdict>,
    rules: Option<&'a crate::rule_check::RuleCheckReport>,
) -> Vec<&'a str> {
    let mut keys: Vec<&str> = agent_verdict
        .and_then(|v| v.judge_cli.as_deref())
        .filter(|k| wicked_apps_core::spawn::seat_id::is_stand_in(k))
        .into_iter()
        .collect();
    if let Some(k) = rules.and_then(rule_stand_in) {
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    keys
}

/// (core#1944) The stand-in a rule check ran on: the `~` key among the seats it drew (its whole
/// rotation when no real seat is left; core#1949, beside real seats only once it was asked, after
/// every one of them was lost: `rule_check::check` names it then), when the check made a judge
/// call at all (with every rule settled by fact, cache or skip, it was offered and never asked).
/// Never read off a row, whose judge may be a cached verdict's from an earlier attempt.
fn rule_stand_in(rc: &crate::rule_check::RuleCheckReport) -> Option<&str> {
    if rc.calls == 0 {
        return None;
    }
    rc.seats
        .iter()
        .map(String::as_str)
        .find(|k| wicked_apps_core::spawn::seat_id::is_stand_in(k))
}

/// (core#1944) Whether the rule check's stand-in `key` ruled any rule this attempt: a row it
/// answered names it (a judge row, or the machine verdict an answer it gave became), never a
/// cached one.
fn rule_stand_in_ruled(rc: &crate::rule_check::RuleCheckReport, key: &str) -> bool {
    rc.rows
        .iter()
        .any(|r| r.how != crate::rule_check::RuleHow::Cache && r.judges().any(|j| j == key))
}

/// (core#1944) The `~` keys the report's rows name, each once, in row order.
fn stand_in_row_keys(rc: &crate::rule_check::RuleCheckReport) -> Vec<&str> {
    let mut keys: Vec<&str> = Vec::new();
    for k in rc.rows.iter().flat_map(|r| r.judges()) {
        if wicked_apps_core::spawn::seat_id::is_stand_in(k) && !keys.contains(&k) {
            keys.push(k);
        }
    }
    keys
}

/// (core#1944) Whether a row names a stand-in `valid` refuses.
fn unrecorded_stand_in_rows(
    rc: &crate::rule_check::RuleCheckReport,
    valid: &dyn Fn(&str) -> bool,
) -> bool {
    stand_in_row_keys(rc).into_iter().any(|k| !valid(k))
}

/// (core#1944) Every row a stand-in `valid` refuses ruled, unchecked: the run's record does not
/// hold that stand-in, so nothing it said counts.
fn drop_unrecorded_stand_ins(
    rc: &mut crate::rule_check::RuleCheckReport,
    valid: &dyn Fn(&str) -> bool,
) {
    for r in rc.rows.iter_mut() {
        let Some(key) = r
            .judges()
            .find(|k| wicked_apps_core::spawn::seat_id::is_stand_in(k) && !valid(k))
            .map(str::to_string)
        else {
            continue;
        };
        r.status = crate::rule_check::RuleStatus::Unchecked;
        r.how = crate::rule_check::RuleHow::None;
        r.origin = None;
        r.cite = None;
        r.judge = None;
        r.record_judge = None;
        r.judge_ids = Vec::new();
        r.council = None;
        r.reason = format!(
            "the stand-in `{key}` that ruled it is not on the run's record, so its verdict does \
             not count"
        );
    }
}

/// (core#1799) Why the engine's judge did not run at `unit`'s gate, as the receipt says it: the
/// skip reason and its words. The judge reviews a bound seat's change to the tree (or a report
/// under a cited-findings rubric), so a gate without one says which of those it lacked —
/// `not_applicable`. When the unit's facts say a judge WAS due and its completion carries neither
/// a verdict nor a reason (an older completion, a lost result), that is missing evidence, never an
/// exemption: `error`, saying so (xreview r2 on #1827). Mirrors the runner's own selection
/// (`cli_runner`: `bound_agent`, `default_floor_applies`, `report_judge`).
pub(crate) fn judge_not_due(
    unit: &crate::domain::WorkUnit,
    has_workdir: bool,
    tree_changed: Option<bool>,
) -> (&'static str, String) {
    use crate::assurance::{SKIP_ERROR, SKIP_NOT_APPLICABLE};
    let ord = unit.ord;
    let guarded = crate::worktree_guard::applies_to(unit);
    let report_judge = unit.role == crate::workflow::PhaseRole::Evaluator
        && has_workdir
        && unit
            .rubric
            .as_deref()
            .and_then(crate::rubric::rubric)
            .is_some_and(|r| r.recheck_excludes_gatherers);
    let not_due = |words: String| (SKIP_NOT_APPLICABLE, words);
    if unit.tool_cmd.is_some() {
        not_due(format!(
            "unit {ord} is a scripted step: no seat's work for a judge to review"
        ))
    } else if crate::execute_wrapped::is_engine_internal(unit) {
        not_due(format!(
            "unit {ord} is the engine's own step: no seat's work for a judge to review"
        ))
    } else if unit
        .member_step
        .as_ref()
        .is_some_and(|m| m.reviewing.is_some())
    {
        not_due(format!(
            "unit {ord} is the PA's review of a member's step: the PA's verdict decides it, no judge"
        ))
    } else if has_workdir && unit.validator.as_ref().is_some_and(|v| v.approved) {
        // (xreview delta on #1827) A pinned validator's judge runs whatever the guard or the
        // default floor say (`cli_runner`: the pinned path).
        (
            SKIP_ERROR,
            format!(
                "unit {ord} has a pinned judge, and its completion carries no verdict and no \
                 reason: whether it ran is not known"
            ),
        )
    } else if report_judge {
        (
            SKIP_ERROR,
            format!(
                "unit {ord} is a report under a cited-findings rubric, which takes a judge, and its \
                 completion carries no verdict and no reason: whether a judge ran is not known"
            ),
        )
    } else if guarded && unit.role == crate::workflow::PhaseRole::Evaluator {
        not_due(format!(
            "unit {ord} is a review its phase declares read-only: its evaluator's own verdict \
             decides this gate (a judge reviews a changed tree, or a report under a cited-findings \
             rubric)"
        ))
    } else if guarded {
        // (xreview r1 on #1827) A guarded read-only step that is no review (recon, gathering)
        // has no evaluator verdict either; its phase declares it changes no files (the guard
        // denies the gate if it did), so the judge does not take it.
        not_due(format!(
            "unit {ord} is a step its phase declares read-only: the judge reviews a changed tree, \
             and this step's phase may not change one"
        ))
    } else if !has_workdir {
        not_due(format!(
            "unit {ord} ran without a worktree: no change for a judge to review"
        ))
    } else if !unit.default_floor {
        not_due(format!(
            "unit {ord}'s step takes no default floor, so the engine's judge does not review it"
        ))
    } else if tree_changed == Some(false) {
        not_due(format!(
            "unit {ord} changed no files: no change for a judge to review"
        ))
    } else {
        (
            SKIP_ERROR,
            format!(
                "unit {ord} may have changed the tree, which takes a judge, and its completion \
                 carries no verdict and no reason: whether a judge ran is not known"
            ),
        )
    }
}

/// (core#850) A gate's assurance receipt: the run's contract, the instruments that ran and the
/// ones that did not (and why), the creator / evaluator / judge seats, the tree and the attempt.
/// `distinct_evaluator` is read from the FACT — an Evaluator-role unit's seat against its
/// creator's — never from a disclosure.
fn gate_receipt(
    store: &dyn wicked_apps_core::GraphStore,
    session_id: &str,
    unit: &crate::domain::WorkUnit,
    run: &crate::assurance::RunAssurance,
    attempt: u32,
    f: GateFacts<'_>,
) -> crate::assurance::AssuranceReceipt {
    use crate::assurance as a;
    let mut r = a::AssuranceReceipt::for_run(run, attempt);
    r.tree = f.tree;
    // (DES-APPS-001 §9.2, K0) An Apps review names the tree it judged: crew issues `reviewed` for
    // exactly that tree. A review floor runs no repository checks, so no verified tree reaches it;
    // the tree it judged is the guarded baseline it was dispatched on (an evaluator that changed
    // it is denied by the guard and lands nothing).
    if r.tree.is_none()
        && run.apps.is_some()
        && unit.role == crate::workflow::PhaseRole::Evaluator
        && unit.worktree_guarded
    {
        r.tree = unit.worktree_baseline.as_ref().map(|b| b.tree.clone());
    }
    // Who decided this attempt's disputes: the councils its team ledger recorded on findings.
    // (A member-step review's council lands on the step's review record after its gate; the
    // delivery receipt carries those — one source each, so nothing is counted twice.)
    if let Some(ledger) = unit.team.as_ref().and_then(|t| t.ledger.as_ref()) {
        r.councils = ledger
            .findings
            .iter()
            .filter_map(|f| f.dispute.clone())
            .collect();
    }
    let seat = unit.assigned_cli.clone();
    // The evaluator≠creator relation exactly as distribution draws it ([`evaluator_relation`]).
    let units = crate::domain::session_units(store, session_id).unwrap_or_default();
    // (DES-STANDIN-001 §5.1) A stand-in-aware run's receipt is canonical: every independent role
    // it filled, real or stand-in. `None` for every other run (the legacy path, byte for byte).
    let mut roles: Option<Vec<a::RoleRecord>> = run.roles.as_ref().map(|_| Vec::new());
    let stand_in = crate::standin::binding_for(run, seat.as_deref());
    match evaluator_relation(&units, unit, f.own_observed) {
        // (DES-STANDIN-001 §5.1) The CONSERVATIVE LEGACY PROJECTION: a review a stand-in did is
        // never `ran` for `distinct_evaluator`, its seat field is null, and the skip says why —
        // so no reader on main ever reads it as an independent check.
        Some(rel) if stand_in.is_some() => {
            let b = stand_in.expect("guarded");
            r.creator = rel.creator;
            r.evaluator = None;
            let mut answered = b.clone();
            answered.state = crate::standin::STATE_ANSWERED.to_string();
            answered.ord = Some(unit.ord);
            answered.attempt = Some(attempt);
            r.skip(
                a::DISTINCT_EVALUATOR,
                a::SKIP_STAND_IN,
                Some(crate::standin::label(&answered, answered.display())),
            );
            if let Some(roles) = roles.as_mut() {
                roles.push(a::RoleRecord::stand_in(&answered, answered.display()));
            }
        }
        Some(rel) => {
            r.creator = rel.creator;
            r.evaluator = seat.clone();
            match (&seat, rel.on_builder_seat) {
                (Some(e), true) => {
                    r.skip(
                        a::DISTINCT_EVALUATOR,
                        if run.reduced() {
                            a::SKIP_REDUCED
                        } else {
                            a::SKIP_NO_DISTINCT_SEAT
                        },
                        Some(format!(
                            "evaluated on `{e}`, {}",
                            rel.conflict.unwrap_or_default()
                        )),
                    );
                    if let Some(roles) = roles.as_mut() {
                        roles.push(a::RoleRecord::none(
                            crate::standin::Role::Evaluator,
                            unit.ord,
                            attempt,
                        ));
                    }
                }
                (Some(e), false) => {
                    r.ran(a::DISTINCT_EVALUATOR);
                    if let Some(roles) = roles.as_mut() {
                        roles.push(a::RoleRecord::real(
                            crate::standin::Role::Evaluator,
                            e,
                            unit.ord,
                            attempt,
                        ));
                    }
                }
                (None, _) => {}
            }
        }
        // (DES-STANDIN-001 §3.8) A review of work built outside the run (no in-run builder) on a
        // stand-in — a party's stand-in — is still stamped, and projected like any other.
        None if stand_in.is_some() => {
            let b = stand_in.expect("guarded");
            // It built nothing: no creator to name (and never the binding's key).
            r.creator = None;
            let mut answered = b.clone();
            answered.state = crate::standin::STATE_ANSWERED.to_string();
            answered.ord = Some(unit.ord);
            answered.attempt = Some(attempt);
            r.skip(
                a::DISTINCT_EVALUATOR,
                a::SKIP_STAND_IN,
                Some(crate::standin::label(&answered, answered.display())),
            );
            if let Some(roles) = roles.as_mut() {
                roles.push(a::RoleRecord::stand_in(&answered, answered.display()));
            }
        }
        None => r.creator = seat,
    }
    match f.pinned {
        Some(Ok(())) => r.ran(a::PINNED_VALIDATOR),
        Some(Err(why)) => r.skip(a::PINNED_VALIDATOR, a::SKIP_ERROR, Some(why)),
        None => {}
    }
    // (core#1392) Checks the operator waived are on the receipt, so the delivery receipt (which
    // aggregates every gate's) carries the label to the delivery. Recorded FIRST: a floor whose
    // every check was waived ran none, and is the operator's waiver, not "no checks declared".
    let waived = f.checks_waived.is_some();
    if let Some(w) = f.checks_waived {
        r.skip(
            a::REPO_CHECKS,
            a::SKIP_WAIVED_BY_OPERATOR,
            Some(format!("{w} (unit {})", unit.ord)),
        );
    }
    match f.checks {
        Some(Ok(())) => r.ran(a::REPO_CHECKS),
        Some(Err(_)) if waived => {}
        Some(Err((reason, detail))) => r.skip(a::REPO_CHECKS, reason, detail),
        None => {}
    }
    match (f.judge, f.judge_skipped) {
        // A judge RAN only when a seat answered: the bus path's transport failure and an
        // unanswered request carry no `judge_cli` and are a skip, not a verdict (codex r1).
        // (DES-STANDIN-001 §3.6, §5.1) A stand-in judge's answer: the legacy projection (no judge
        // seat, the skip says `stand_in`, never `ran`), and the canonical role says who.
        (Some(v), _)
            if v.seat_failure.is_none()
                && crate::standin::binding_for(run, v.judge_cli.as_deref()).is_some() =>
        {
            let b = crate::standin::binding_for(run, v.judge_cli.as_deref()).expect("guarded");
            let mut answered = b.clone();
            answered.state = crate::standin::STATE_ANSWERED.to_string();
            r.skip(
                a::JUDGE,
                a::SKIP_STAND_IN,
                Some(crate::standin::label(&answered, answered.display())),
            );
            if let Some(roles) = roles.as_mut() {
                roles.push(a::RoleRecord::stand_in(&answered, answered.display()));
            }
        }
        // A `~` key this run never recorded is no judge (fail closed): never counted as one.
        (Some(v), _)
            if v.seat_failure.is_none()
                && v.judge_cli
                    .as_deref()
                    .is_some_and(wicked_apps_core::spawn::seat_id::is_stand_in) =>
        {
            r.skip(
                a::JUDGE,
                a::SKIP_ERROR,
                Some(format!(
                    "the judge answered as `{}`, a stand-in this run never recorded",
                    v.judge_cli.as_deref().unwrap_or_default()
                )),
            );
            if let Some(roles) = roles.as_mut() {
                roles.push(a::RoleRecord::none(
                    crate::standin::Role::Judge,
                    unit.ord,
                    attempt,
                ));
            }
        }
        (Some(v), _) if v.seat_failure.is_none() && v.judge_cli.is_some() => {
            r.ran(a::JUDGE);
            r.judge = v.judge_cli.clone();
            if let (Some(roles), Some(j)) = (roles.as_mut(), v.judge_cli.as_deref()) {
                roles.push(a::RoleRecord::real(
                    crate::standin::Role::Judge,
                    j,
                    unit.ord,
                    attempt,
                ));
            }
        }
        (Some(v), _) => {
            r.skip(
                a::JUDGE,
                a::SKIP_ERROR,
                v.seat_failure.clone().or_else(|| Some(v.reasoning.clone())),
            );
            if let Some(roles) = roles.as_mut() {
                roles.push(a::RoleRecord::none(
                    crate::standin::Role::Judge,
                    unit.ord,
                    attempt,
                ));
            }
        }
        (None, Some(why)) => {
            r.skip(
                a::JUDGE,
                if run.reduced() {
                    a::SKIP_REDUCED
                } else {
                    a::SKIP_NO_DISTINCT_SEAT
                },
                Some(why.to_string()),
            );
            if let Some(roles) = roles.as_mut() {
                roles.push(a::RoleRecord::none(
                    crate::standin::Role::Judge,
                    unit.ord,
                    attempt,
                ));
            }
        }
        // (core#1799) The run's contract lists the judge, but none was due at this gate (a review
        // that changes no files, a step that changed none, a scripted step): said on the receipt,
        // never a required instrument that silently did not run. Not a hold — nothing wanted one.
        (None, None) => r.account_required_judge(|| f.judge_not_due),
    }
    // (operator ruling 2026-10-14) A fallback judge is labelled on the receipt whatever it came
    // to — a verdict, or an answer without one (codex r1).
    if let Some(fb) = f.judge.and_then(|v| v.judge_fallback.as_ref()) {
        r.judge_fallbacks.push(fb.clone());
    }
    // (DES-RULE-CHECK-001 S2) Every rule in force with its verdict; deny-dominates reads them.
    if let Some(rc) = f.rules {
        r.rules = rc.rows.clone();
        // (DES-STANDIN-001 §3.6, core#1944) Rules the run's judge stand-in ruled: the canonical
        // `rule_judge` role, filled by that stand-in (the same binding, so one helper). A `~` key
        // the run never recorded claims nothing.
        if let Some(roles) = roles.as_mut() {
            // This check's own stand-in, at this gate, answered or failed.
            let current = rule_stand_in(rc);
            if let Some(b) = current.and_then(|k| crate::standin::binding_for(run, Some(k))) {
                let mut answered = b.clone();
                answered.role = crate::standin::Role::RuleJudge;
                answered.state = if rule_stand_in_ruled(rc, &b.key) {
                    crate::standin::STATE_ANSWERED
                } else {
                    crate::standin::STATE_FAILED
                }
                .to_string();
                answered.ord = Some(unit.ord);
                answered.attempt = Some(attempt);
                roles.push(a::RoleRecord::stand_in(&answered, answered.display()));
            }
            // A verdict this gate reused from a recorded stand-in still rests on it: disclosed
            // where and when that stand-in answered, never as having run here.
            for b in stand_in_row_keys(rc)
                .into_iter()
                .filter(|k| Some(*k) != current)
                .filter_map(|k| crate::standin::binding_for(run, Some(k)))
            {
                let mut answered = b.clone();
                answered.role = crate::standin::Role::RuleJudge;
                answered.state = crate::standin::STATE_ANSWERED.to_string();
                roles.push(a::RoleRecord::stand_in(&answered, answered.display()));
            }
        }
        match (&rc.note, rc.rows.is_empty()) {
            (Some(why), true) => r.skip(
                crate::rule_check::INSTRUMENT,
                a::SKIP_ERROR,
                Some(why.clone()),
            ),
            _ => r.ran(crate::rule_check::INSTRUMENT),
        }
    }
    if f.eval_ran {
        r.ran(a::EVALUATOR_PASS);
    } else if let Some(e) = f.eval_error {
        r.skip(a::EVALUATOR_PASS, a::SKIP_ERROR, Some(e.to_string()));
    }
    // (DES-STANDIN-001 §5.1, T-R11) The isolated QE reviewer: the seat whose turn bound the verdict,
    // real or a stand-in this run recorded; a recorded stand-in that bound none is `failed`;
    // nobody when no turn reached a verdict. A `~` key the
    // run never recorded is no reviewer (fail closed), as for the judge.
    if let (Some(roles), Some(q)) = (roles.as_mut(), f.qe) {
        let turn = q.attempts.iter().rev().find(|t| t.status == "verdict");
        roles.push(match turn {
            Some(t) => match crate::standin::binding_for(run, Some(&t.seat)) {
                Some(b)
                    if b.role == crate::standin::Role::QeReviewer
                        && !b.abandoned
                        && b.ord == Some(unit.ord)
                        && b.attempt == Some(t.attempt)
                        && !crate::domain::qe_attempt_unknown(&t.attempt)
                        && t.basis == crate::qe_acceptance::review::BASIS_STAND_IN =>
                {
                    let mut answered = b.clone();
                    answered.state = crate::standin::STATE_ANSWERED.to_string();
                    a::RoleRecord::stand_in(&answered, answered.display())
                }
                None if !wicked_apps_core::spawn::seat_id::is_stand_in(&t.seat)
                    && !crate::domain::qe_attempt_unknown(&t.attempt)
                    && t.attempt <= attempt =>
                {
                    a::RoleRecord::real(
                        crate::standin::Role::QeReviewer,
                        &t.seat,
                        unit.ord,
                        t.attempt,
                    )
                }
                _ => a::RoleRecord::none(crate::standin::Role::QeReviewer, unit.ord, attempt),
            },
            // (codex r1 on b7-standin) A stand-in this run recorded that ran and bound no verdict
            // still took part: `failed`, never dropped (a receipt must not read independent).
            None => match q
                .attempts
                .iter()
                .rev()
                .find_map(|t| crate::standin::binding_for(run, Some(t.seat.as_str())))
            {
                Some(b) => {
                    let mut failed = b.clone();
                    failed.state = crate::standin::STATE_FAILED.to_string();
                    a::RoleRecord::stand_in(&failed, failed.display())
                }
                None => a::RoleRecord::none(crate::standin::Role::QeReviewer, unit.ord, attempt),
            },
        });
    }
    if let Some(mut roles) = roles {
        // (core#1997) The attempt's team roles are role records too: each council voter and each
        // monitor its team ledger recorded.
        if let Some(ledger) = unit.team.as_ref().and_then(|t| t.ledger.as_ref()) {
            roles.extend(a::team_roles(
                run,
                unit.ord,
                attempt,
                &a::ledger_councils(ledger),
                &ledger.monitors,
            ));
        }
        r.independence = a::receipt_independence(&roles);
        if roles.iter().any(a::RoleRecord::is_stand_in) {
            r.stand_in_label = run.stand_in_label.clone();
            r.project_stand_ins(&run.stand_in_label.clone().unwrap_or_default());
        }
        r.roles = Some(roles);
    }
    r
}

pub(crate) fn most_recent_prior_creator(
    units: &[crate::domain::WorkUnit],
    evaluator_ord: u32,
) -> Option<&crate::domain::WorkUnit> {
    units
        .iter()
        .filter(|u| u.ord < evaluator_ord && u.role == crate::workflow::PhaseRole::Creator)
        .max_by_key(|u| u.ord)
}

/// (core#2145) The unit a send-back of `reviewed`'s verdict reworks: the most recent creator before
/// it ([`most_recent_prior_creator`]); else, when `reviewed` is an agent review (an Evaluator, not a
/// Tool), its producer: the most recent neutral agent step before it that ran, and only when THAT
/// step declared [`rework_on_review_fail`](crate::domain::WorkUnit::rework_on_review_fail) (the
/// review grades its own output, as analyze-codebase's check grades the map). An unmarked producer
/// in between is the one reviewed, so an earlier marked step is never reached past it. `None` when
/// neither.
pub(crate) fn send_back_target<'a>(
    units: &'a [crate::domain::WorkUnit],
    reviewed: &crate::domain::WorkUnit,
) -> Option<&'a crate::domain::WorkUnit> {
    most_recent_prior_creator(units, reviewed.ord).or_else(|| {
        (reviewed.role == crate::workflow::PhaseRole::Evaluator && reviewed.tool_cmd.is_none())
            .then(|| {
                units
                    .iter()
                    .filter(|u| {
                        u.ord < reviewed.ord
                            && u.role == crate::workflow::PhaseRole::Neutral
                            && u.tool_cmd.is_none()
                            && u.status == crate::domain::UnitStatus::Done
                    })
                    .max_by_key(|u| u.ord)
                    .filter(|u| u.rework_on_review_fail)
            })
            .flatten()
    })
}

/// A deterministic short id from parts (sha256 prefix).
pub fn deterministic_id(parts: &[&str]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(parts.join("|").as_bytes());
    format!("{:x}", hasher.finalize())[..16].to_string()
}

/// The roster seat AFTER `creator` (wrapping), used as the distinct evaluator identity.
fn next_cli_in_roster(creator: &str, roster: &[String]) -> String {
    match roster.iter().position(|k| k == creator) {
        Some(i) => roster
            .get(i + 1)
            .or_else(|| roster.first())
            .filter(|k| k.as_str() != creator)
            .cloned()
            .unwrap_or_else(|| "wicked-evaluator".to_string()),
        None => roster
            .first()
            .cloned()
            .unwrap_or_else(|| "wicked-evaluator".to_string()),
    }
}

#[cfg(test)]
mod denial_message_tests {
    use super::*;
    use crate::validator::ValidatorOutcome as O;

    const CRITERION: &str = "the run left a change in its worktree";

    /// FINDING-050. A distinguishable enum is worth nothing if the operator still reads one sentence.
    /// Asserts the property, not the prose: a no-verdict outcome must never be phrased as the criterion
    /// having failed, must say the criterion went unevaluated, and must name its own cause.
    #[test]
    fn a_no_verdict_outcome_is_never_worded_as_a_criterion_failure() {
        assert_eq!(
            denial_for_outcome(&O::Passed, CRITERION),
            None,
            "pass ⇒ no denial"
        );

        let failed = denial_for_outcome(&O::Failed, CRITERION).expect("denies");
        assert!(
            failed.starts_with(&format!("pinned validator failed: {CRITERION}")),
            "the genuine criterion failure keeps its established wording: {failed}"
        );

        let timed_out = denial_for_outcome(&O::TimedOut, CRITERION).expect("denies");
        let unrunnable = denial_for_outcome(
            &O::Unrunnable("No such file or directory (os error 2)".into()),
            CRITERION,
        )
        .expect("denies");

        for (name, msg) in [("TimedOut", &timed_out), ("Unrunnable", &unrunnable)] {
            assert_ne!(
                msg, &failed,
                "{name} must not render as the criterion-failure message"
            );
            assert!(
                msg.contains("never evaluated"),
                "{name} must say the criterion went unevaluated, not that it was judged false: {msg}"
            );
        }

        assert!(
            timed_out.contains("TIMED OUT")
                && timed_out.contains(&crate::validator::VALIDATOR_TIMEOUT.as_secs().to_string()),
            "a timeout must name itself and the bound it hit: {timed_out}"
        );
        assert!(
            unrunnable.contains("COULD NOT BE RUN")
                && unrunnable.contains("No such file or directory")
                && unrunnable.contains("PATH"),
            "an unrunnable check must carry the OS cause and point at PATH: {unrunnable}"
        );
    }
}

#[cfg(test)]
mod resolve_tests {
    use super::*;

    /// A store with no preset rows: resolution falls through to the registered defs.
    fn empty() -> wicked_apps_core::SqliteStore {
        wicked_apps_core::open_store(Some(":memory:")).unwrap()
    }

    #[test]
    fn workflow_selection_resolves_none_known_and_rejects_unknown() {
        // No selection ⇒ None (the caller uses the free-text planner).
        assert!(resolve_workflow_def(&empty(), None, None, None)
            .unwrap()
            .is_none());
        // A built-in resolves as its preset once a boot has seeded it (X-MIG M11: no built-in def).
        let mut seeded = empty();
        crate::preset::seed_builtins(&mut seeded, 0).expect("seed the built-in presets");
        assert_eq!(
            resolve_workflow_def(&seeded, None, Some("feature"), None)
                .unwrap()
                .unwrap()
                .id,
            "feature"
        );
        // An unseeded store with no registry knows no `feature`.
        assert!(resolve_workflow_def(&empty(), None, Some("feature"), None).is_err());
        // A requested-but-unknown id is a LOUD error (never a silent fall-through to prose planning).
        let err = resolve_workflow_def(&empty(), None, Some("feaure-typo-xyz"), None)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("unknown workflow") && err.contains("feaure-typo-xyz"),
            "error must name the bad id: {err}"
        );
    }

    #[test]
    fn workflow_selection_with_actor_registry() {
        use crate::workflow::WorkflowRegistry;
        let reg = WorkflowRegistry::legacy_fixtures();

        // Known id in actor registry resolves to def.
        assert_eq!(
            resolve_workflow_def(&empty(), None, Some("feature"), Some(&reg))
                .unwrap()
                .unwrap()
                .id,
            "feature"
        );
        // No selection (None) with actor registry still returns None.
        assert!(resolve_workflow_def(&empty(), None, None, Some(&reg))
            .unwrap()
            .is_none());
        // Unknown id with actor registry returns Err (not silent Ok(None)).
        let err = resolve_workflow_def(&empty(), None, Some("feaure-typo"), Some(&reg))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("unknown workflow") && err.contains("feaure-typo"),
            "error must name the bad id and say 'unknown workflow': {err}"
        );
        // Error message lists known workflow ids.
        assert!(
            err.contains("feature"),
            "error must list known workflows: {err}"
        );
    }

    /// WT-C2 (DES-walkthrough-proof §4.3 B1): both walkthrough pins, run by the REAL re-verify
    /// (`run_validator_reporting` under the OS jail) with the variables the engine derives from the
    /// session and the unit — never handed in by the test. Result pin: PASS passes; FAIL,
    /// INCONCLUSIVE (including the engine's own `unjailed_host` file) and a missing file deny, and
    /// so does a run with no evidence root. Lint pin: the garden's verdict decides; no garden root
    /// denies.
    #[cfg(unix)]
    #[test]
    fn the_walkthrough_pins_run_under_the_real_re_verify_with_the_engine_derived_roots() {
        use crate::builtin_floors as bf;
        use crate::domain::{AgentSession, WorkUnit};
        use crate::validator::DeterministicValidator;
        let dir = std::env::temp_dir().join(format!("wicked-wt-c2-pins-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let worktree = dir.join("wt");
        let evidence = dir.join("evidence");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&evidence).unwrap();
        let session = |root: Option<&std::path::Path>| -> AgentSession {
            let mut s: AgentSession = serde_json::from_value(serde_json::json!({
                "id": "s", "workflow_id": "wf-s", "problem": "p",
                "entity_mode": "shared", "clis": [], "status": "executing"
            }))
            .unwrap();
            s.workdir = Some(worktree.to_string_lossy().into_owned());
            s.evidence_root = root.map(|r| r.to_string_lossy().into_owned());
            s
        };
        let approved = |criterion: &str, script: &str| DeterministicValidator {
            criterion: criterion.into(),
            script: script.into(),
            approved: true,
        };
        let deny = |s: &AgentSession, u: &WorkUnit, garden: Option<&std::path::Path>| {
            pinned_validator_denial_with_env(
                u,
                Some(&worktree),
                None,
                &crate::walkthrough::validator_env(s, u, garden),
            )
        };

        let mut review = WorkUnit::pending("s:wr", "s", 2, "record");
        review.catalog = Some("walkthrough_review".into());
        review.tool_cmd = Some(vec!["wicked-garden".into()]);
        review.validator = Some(approved(
            bf::WALKTHROUGH_RESULT_CRITERION,
            bf::WALKTHROUGH_RESULT_SCRIPT,
        ));
        let s = session(Some(&evidence));
        let proof = evidence.join("wr");
        std::fs::create_dir_all(&proof).unwrap();
        let cases: [(&str, Option<String>, bool); 4] = [
            (
                "pass",
                Some(r#"{"overall":"PASS","chapters":[{"key":"a","verdict":"PASS"}]}"#.into()),
                true,
            ),
            (
                "fail",
                Some(r#"{"overall":"FAIL","chapters":[{"key":"a","verdict":"FAIL"}]}"#.into()),
                false,
            ),
            (
                "inconclusive",
                Some(crate::walkthrough::inconclusive_result(
                    "unjailed_host",
                    "no jail",
                )),
                false,
            ),
            ("missing", None, false),
        ];
        for (name, body, passes) in cases {
            let _ = std::fs::remove_file(proof.join("result.json"));
            if let Some(b) = body {
                std::fs::write(proof.join("result.json"), b).unwrap();
            }
            assert_eq!(
                deny(&s, &review, None).is_none(),
                passes,
                "result pin, {name}"
            );
        }
        // No evidence root on the run: the same PASS file elsewhere is never read.
        std::fs::write(proof.join("result.json"), r#"{"overall":"PASS"}"#).unwrap();
        assert!(
            deny(&session(None), &review, None).is_some(),
            "no evidence root denies"
        );

        // The author's lint: the garden's own verdict, through `WICKED_GARDEN_ROOT`.
        let mut plan = WorkUnit::pending("s:wp", "s", 1, "author");
        plan.catalog = Some("walkthrough_plan".into());
        plan.validator = Some(approved(
            bf::WALKTHROUGH_LINT_CRITERION,
            bf::WALKTHROUGH_LINT_SCRIPT,
        ));
        let garden = |name: &str, exit: u8| {
            let g = dir.join(name);
            std::fs::create_dir_all(g.join("scripts")).unwrap();
            let bin = g.join("scripts").join("wicked-garden");
            // The lint is handed its author dir as `--root`: the stub checks it got exactly that.
            let want = evidence.join("author").join("wp");
            std::fs::write(
                &bin,
                format!(
                    "#!/bin/sh\n[ \"$4\" = \"--root\" ] && [ \"$5\" = '{}' ] || exit 9\nexit {exit}\n",
                    want.display()
                ),
            )
            .unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            g
        };
        let ok = garden("garden-ok", 0);
        let refuses = garden("garden-refuses", 1);
        assert!(deny(&s, &plan, Some(&ok)).is_none(), "a clean lint passes");
        assert!(
            deny(&s, &plan, Some(&refuses)).is_some(),
            "a refused storyline denies"
        );
        assert!(deny(&s, &plan, None).is_some(), "no garden root denies");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pinned_validator_denial_is_deny_dominates_and_fail_closed() {
        use crate::domain::WorkUnit;
        use crate::validator::DeterministicValidator;
        let dir = std::env::temp_dir().join(format!("wicked-pinned-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ok.txt"), "hi").unwrap();
        let mk = |script: &str, approved: bool| DeterministicValidator {
            criterion: "c".into(),
            script: script.into(),
            approved,
        };
        let mut unit = WorkUnit::pending("s:u1", "s", 1, "d");

        // No validator ⇒ no denial.
        assert!(pinned_validator_denial(&unit, Some(&dir), None).is_none());
        // Approved + PASSES ⇒ no denial.
        unit.validator = Some(mk("test -f ok.txt", true));
        assert!(pinned_validator_denial(&unit, Some(&dir), None).is_none());
        // Approved + FAILS ⇒ denial (deny-dominates).
        unit.validator = Some(mk("test -f missing.txt", true));
        assert!(pinned_validator_denial(&unit, Some(&dir), None).is_some());
        // Pinned validator but NO worktree ⇒ FAIL-CLOSED denial (Lane D finding 1): "can't re-verify"
        // is NOT-passed, so the agent LLM can never become the sole approver of a pinned phase.
        assert!(
            pinned_validator_denial(&unit, None, None).is_some(),
            "a pinned validator with no worktree must DENY (fail-closed), not skip"
        );
        // A unit with NO pinned validator and no worktree is simply ungated ⇒ no denial.
        let ungated = WorkUnit::pending("s:u2", "s", 2, "d");
        assert!(pinned_validator_denial(&ungated, None, None).is_none());
        // UNAPPROVED ⇒ run_validator refuses ⇒ denial (fail-closed).
        unit.validator = Some(mk("test -f ok.txt", false));
        assert!(pinned_validator_denial(&unit, Some(&dir), None).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A judge verdict with no seat attribution — the shape the fold tests need.
    fn av(pass: bool, reasoning: &str) -> crate::validator::AgentVerdict {
        crate::validator::AgentVerdict {
            pass,
            reasoning: reasoning.to_string(),
            judge_cli: None,
            judge_distinct: None,
            seat_failure: None,
            judge_fallback: None,
        }
    }

    #[test]
    fn agent_verdict_denial_folds_the_rev04_combine_rule() {
        // No agent verdict (no pinned validator / structural phase) ⇒ no denial.
        assert!(agent_verdict_denial(None).is_none());
        // Agent PASS ⇒ no denial (deterministic side already passed to reach here).
        assert!(agent_verdict_denial(Some(&av(true, "looks good"))).is_none());
        // Agent REJECT ⇒ denial (deny-dominates); the reason is carried through for the UI.
        let denial = agent_verdict_denial(Some(&av(false, "diverged from criterion")));
        let (source, reason) = denial.clone().unwrap();
        assert_eq!(source, "agent_validator");
        assert!(
            reason.contains("diverged from criterion"),
            "agent reject must deny and surface the reason: {denial:?}"
        );
    }

    /// (core#772) A judge that could not run — every eligible seat refused on quota / sign-in —
    /// still DENIES (fail-closed), but under `judge_unavailable`, naming the seat failures: the
    /// operator is told the judge never ran, not that the work was rejected.
    #[test]
    fn agent_verdict_denial_books_a_seat_failure_as_judge_unavailable_not_a_reject() {
        let mut v = av(false, "agent validator could not run — …");
        v.seat_failure = Some(
            "copilot (exhausted its quota: Error: You have exceeded your monthly quota)".into(),
        );
        let (source, reason) = agent_verdict_denial(Some(&v)).expect("fail-closed: still a denial");
        assert_eq!(source, crate::domain::DENIAL_SOURCE_JUDGE_UNAVAILABLE);
        assert!(
            reason.contains("could not run") && reason.contains("exhausted its quota"),
            "the denial names the seat failure, not a verdict: {reason}"
        );
        assert!(
            !reason.contains("rejected"),
            "a seat failure must never read as a rejection: {reason}"
        );
    }

    #[test]
    fn agent_reject_flips_an_approved_unit_to_denied_in_the_gate_fold() {
        // Exercise the EXACT gate-fold shape from `apply_and_finish_unit` (combine_verdict deny path)
        // WITHOUT an LLM or a store: the deterministic layer has approved (`approved == true`); the
        // off-thread agent verdict is REJECT; the fold must flip the unit to denied and record why.
        let mut approved = true;
        let mut denial_reason: Option<String> = None;
        let agent = av(false, "output does not satisfy the acceptance criterion");
        if approved {
            if let Some((_, reason)) = agent_verdict_denial(Some(&agent)) {
                approved = false;
                denial_reason = Some(reason);
            }
        }
        assert!(
            !approved,
            "agent REJECT must flip an approved unit to denied"
        );
        assert!(denial_reason.unwrap().contains("does not satisfy"));

        // Mirror: an agent PASS leaves an approved unit approved (the agent never lone-approves, but it
        // also must not spuriously deny a passing unit).
        let mut approved2 = true;
        if approved2 && agent_verdict_denial(Some(&av(true, "ok"))).is_some() {
            approved2 = false;
        }
        assert!(approved2, "agent PASS must not flip an approved unit");
    }

    #[test]
    fn plan_attaches_an_approved_pinned_validator_so_the_gate_engages() {
        // The PRODUCER half of the inert-gate fix: a def phase that pins an already-approved validator
        // must have that validator LOADED from the vault and attached to its unit — so `unit.validator`
        // is finally non-`None` and the deterministic re-verify + agent judge actually fire. This runs
        // the EXACT sequence `plan_and_distribute` runs (plan_from_def → attach_pinned_validators),
        // deterministically and with NO LLM (the validator is constructed + vaulted directly).
        use crate::validator::DeterministicValidator;
        use crate::validator_vault::{pin, store_validator};
        use wicked_apps_core::open_store;

        let dir = std::env::temp_dir().join(format!("wicked-pin-attach-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = open_store(Some(dir.join("v.db").to_str().unwrap())).unwrap();

        // An APPROVED validator, vaulted out of band (authoring is an LLM step; here we build it directly).
        let approved = DeterministicValidator {
            criterion: "README exists".into(),
            script: "test -f README.md".into(),
            approved: true,
        };
        let p = store_validator(&mut store, &approved).unwrap();
        assert_eq!(p, pin(&approved), "store returns the content-hash pin");

        // A 1-phase def whose phase PINS that approved validator (authored as pure JSON data).
        let def: crate::workflow::WorkflowDef = serde_json::from_str(&format!(
            r#"{{ "id": "gated", "phases": [ {{ "id": "build", "kind": "build", "validator_pin": "{p}" }} ] }}"#
        ))
        .unwrap();
        def.validate().unwrap();

        let mut units = crate::plan::plan_from_def(&def, "do it", "s");
        assert!(
            units[0].validator.is_none(),
            "before the producer runs, the unit is UNGATED (the inert-gate state)"
        );
        attach_pinned_validators(&store, &mut units, &def).unwrap();

        assert_eq!(
            units[0].validator.as_ref(),
            Some(&approved),
            "the phase's approved validator is loaded from the vault and pinned onto the unit — the gate ENGAGES"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A SHIPPED workflow must plan against a store nobody seeded.
    ///
    /// Regression, and a sharp one: the evidence floor was seeded at actor boot only, so the daemon
    /// worked and every other caller broke. `run_session` is public and takes a store directly — an
    /// embedder opening a fresh store and asking for the shipped `feature` workflow got a fail-closed
    /// bail naming a pin they had never heard of. The test above uses a HAND-BUILT def and vaults its
    /// validator by hand, which is precisely why it did not catch this.
    ///
    /// This one drives `pre_distribute` — the actual function that was fixed — rather than replaying
    /// the seed and attach calls itself. Replaying them tests that the two functions compose, which
    /// was never in doubt; the defect was that the plan path did not CALL one of them, and a test
    /// that makes the call itself cannot observe that. Delete the seed from `pre_distribute` and this
    /// test fails; that is the whole point of it.
    #[test]
    fn a_shipped_def_plans_against_a_store_nobody_seeded() {
        use wicked_apps_core::open_store;
        let dir = std::env::temp_dir().join(format!("wicked-unseeded-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = open_store(Some(dir.join("v.db").to_str().unwrap())).unwrap();

        let registry = crate::workflow::WorkflowRegistry::legacy_fixtures();
        let pinned = registry
            .get("feature")
            .expect("the shipped feature def")
            .phases
            .iter()
            .filter(|p| p.validator_pin.is_some())
            .count();
        assert!(
            pinned > 0,
            "this test is only meaningful while a shipped def pins a floor"
        );

        // No CLIs: `pre_distribute` only counts them and copies the keys onto the session — it does
        // not distribute (that is the caller's thread). Nothing here needs a seat.
        let pre = pre_distribute(
            &mut store,
            &[],
            "do it",
            EntityMode::Isolated,
            "s-unseeded",
            crate::domain::HumanConfirm::None,
            false,
            None,
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            None,
            Some("feature"),
            &mut |_| {},
            Some(&registry),
            false,
            false,
            Vec::new(),
            None,
            false,
            &crate::assurance::QeOverride::Auto,
            None,
        )
        .expect("a shipped def must never bail on its own built-in floor");

        let gated = pre
            .units
            .iter()
            .filter(|u| u.validator.as_ref().is_some_and(|v| v.approved))
            .count();
        assert_eq!(
            gated, pinned,
            "every pinned phase came back with an APPROVED validator attached"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// core#2100 (codex/agy R-A): the worktree handler records the revision on the launch stub,
    /// then the plan lands on that started session. The plan's record must carry the revision
    /// forward with the base, or deliver no longer knows the run revises a pull request.
    #[test]
    fn the_plan_landing_keeps_the_revision_the_worktree_recorded_2100() {
        use wicked_apps_core::open_store;
        let mut store = open_store(Some(":memory:")).unwrap();
        let registry = crate::workflow::WorkflowRegistry::legacy_fixtures();
        let plan = |store: &mut dyn wicked_apps_core::GraphStore, started: bool| {
            pre_distribute(
                store,
                &[],
                "revise it",
                EntityMode::Isolated,
                "s-rev2100",
                crate::domain::HumanConfirm::None,
                false,
                None,
                None,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                None,
                None,
                Some("feature"),
                &mut |_| {},
                Some(&registry),
                started,
                false,
                Vec::new(),
                None,
                false,
                &crate::assurance::QeOverride::Auto,
                None,
            )
            .expect("plan")
        };
        plan(&mut store, false);
        // What `WorktreeReady` writes for a revision minted with no merge.
        let mut stub = crate::domain::get_session(&store, "s-rev2100")
            .unwrap()
            .unwrap();
        stub.base_commit = Some("0123abcd".into());
        stub.revision_of = Some("wicked/prior-run".into());
        crate::domain::put_node(&mut store, stub.to_node()).unwrap();
        plan(&mut store, true);
        let kept = crate::domain::get_session(&store, "s-rev2100")
            .unwrap()
            .unwrap();
        assert_eq!(kept.base_commit.as_deref(), Some("0123abcd"));
        assert_eq!(kept.revision_of.as_deref(), Some("wicked/prior-run"));
    }

    /// FINDING-066. Naming a command is only half a remedy when the vault is per-database, so every
    /// arm of the refusal must say which database to seed. Pinned as a property of the function rather
    /// than of one message, because the generic arm is the live one and it was the arm with no hint at
    /// all — an operator running `provision-validator` in the wrong cwd hits the identical dead end.
    #[test]
    fn every_missing_pin_remedy_names_the_database() {
        for pin in ["deadbeefdeadbeef", "0123456789abcdef"] {
            let remedy = missing_pin_remedy(pin);
            assert!(
                remedy.contains("--db"),
                "remedy for `{pin}` must name the db flag, got: {remedy}"
            );
            assert!(
                remedy.contains("WICKED_ESTATE_DB"),
                "remedy for `{pin}` must name the env fallback, got: {remedy}"
            );
        }
    }

    /// Seam C1 acceptance (e): a def composed from EVERY catalog entry plans with each entry's pin
    /// attached (the evidence floor on `build`/`test`/`review`/`security_review`, the walkthrough
    /// pins on their two entries, nothing on the rest), and a step that ADDS an UNAPPROVED pin to an
    /// unpinned entry is refused at attach (a swap is refused earlier, by `compose`: `pin_changed`).
    #[test]
    fn attach_pinned_validators_attaches_every_catalog_pin() {
        use crate::validator::DeterministicValidator;
        use crate::validator_vault::store_validator;
        use wicked_apps_core::open_store;

        let dir = std::env::temp_dir().join(format!("wicked-pin-catalog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = open_store(Some(dir.join("v.db").to_str().unwrap())).unwrap();
        crate::builtin_floors::seed_builtin_floors(&mut store).unwrap();

        let steps = |add: Option<&str>| -> crate::plan::PlanSteps {
            let mut steps = Vec::new();
            let mut prev: Option<String> = None;
            for id in crate::catalog::CATALOG_IDS {
                let mut step = serde_json::json!({ "catalog": id, "id": id });
                if matches!(id, "run" | "deliver") {
                    step["executor"] = serde_json::json!({ "type": "tool", "cmd": ["true"] });
                }
                if let (Some(pin), "critique") = (add, id) {
                    step["validator_pin"] = serde_json::json!(pin);
                }
                if let Some(p) = prev.replace(id.to_string()) {
                    step["depends_on"] = serde_json::json!([p]);
                }
                steps.push(step);
            }
            serde_json::from_value(serde_json::json!({ "steps": steps })).unwrap()
        };

        let def = crate::plan::compose(crate::catalog::catalog(), &steps(None)).unwrap();
        let mut units = crate::plan::plan_from_def(&def, "do it", "s");
        attach_pinned_validators(&store, &mut units, &def).unwrap();
        let floor = crate::validator_vault::load_validator(
            &store,
            crate::builtin_floors::EVIDENCE_FLOOR_PIN,
        )
        .unwrap()
        .unwrap();
        let pinned: Vec<&str> = units
            .iter()
            .zip(def.phases.iter())
            .filter(|(u, _)| u.validator.is_some())
            .map(|(u, p)| {
                let walkthrough;
                let want = match p.id.as_str() {
                    "walkthrough_plan" | "walkthrough_review" => {
                        walkthrough = crate::validator_vault::load_validator(
                            &store,
                            p.validator_pin.as_deref().unwrap(),
                        )
                        .unwrap()
                        .expect("the walkthrough pins are seeded with the floors (WT-C1)");
                        &walkthrough
                    }
                    _ => &floor,
                };
                assert_eq!(u.validator.as_ref(), Some(want), "{} carries its pin", p.id);
                p.id.as_str()
            })
            .collect();
        assert_eq!(
            pinned,
            [
                "build",
                "test",
                "walkthrough_plan",
                "walkthrough_review",
                "review",
                "security_review",
            ]
        );

        // An unapproved (vaulted) pin ADDED to an unpinned entry is refused at attach
        // (pipeline.rs's UNAPPROVED arm) — adding a pin never bypasses approval.
        let unapproved = DeterministicValidator {
            criterion: "README exists".into(),
            script: "test -f README.md".into(),
            approved: false,
        };
        let p = store_validator(&mut store, &unapproved).unwrap();
        let def = crate::plan::compose(crate::catalog::catalog(), &steps(Some(&p))).unwrap();
        let mut units = crate::plan::plan_from_def(&def, "do it", "s");
        let err = attach_pinned_validators(&store, &mut units, &def)
            .expect_err("an unapproved added pin must be refused")
            .to_string();
        assert!(
            err.contains("UNAPPROVED") && err.contains(&p) && err.contains("`critique`"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unresolvable_validator_pin_fails_closed() {
        // A phase that pins a validator missing from the vault is a MISCONFIGURATION; rather than run the
        // phase silently ungated, the producer BAILS (fail-closed) with an error naming the phase + pin.
        use wicked_apps_core::open_store;
        let dir = std::env::temp_dir().join(format!("wicked-pin-miss-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = open_store(Some(dir.join("v.db").to_str().unwrap())).unwrap();

        let def: crate::workflow::WorkflowDef = serde_json::from_str(
            r#"{ "id": "gated", "phases": [ { "id": "build", "kind": "build", "validator_pin": "deadbeefdeadbeef" } ] }"#,
        )
        .unwrap();
        def.validate().unwrap();
        let mut units = crate::plan::plan_from_def(&def, "do it", "s");
        let err = attach_pinned_validators(&store, &mut units, &def)
            .expect_err("an unresolvable pin must bail, not silently run ungated");
        let msg = err.to_string();
        assert!(
            msg.contains("deadbeefdeadbeef") && msg.contains("not in the vault"),
            "the fail-closed error must name the missing pin: {msg}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// core#1924: the retired domain-extraction coverage pin is refused by name at plan time, before
    /// the vault is read, so a store that still holds it approved never attaches it.
    #[test]
    fn the_retired_domain_coverage_pin_is_refused_by_name() {
        use wicked_apps_core::open_store;
        let dir = std::env::temp_dir().join(format!("wicked-pin-retired-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = open_store(Some(dir.join("v.db").to_str().unwrap())).unwrap();
        let def: crate::workflow::WorkflowDef = serde_json::from_str(
            r#"{ "id": "old", "phases": [ { "id": "coverage", "kind": "build", "validator_pin": "9a2c71609c3e3ced" } ] }"#,
        )
        .unwrap();
        def.validate().unwrap();
        let mut units = crate::plan::plan_from_def(&def, "do it", "s");
        let msg = attach_pinned_validators(&store, &mut units, &def)
            .expect_err("the retired pin is refused")
            .to_string();
        assert!(
            msg.contains("core#1924") && msg.contains("phase `coverage`"),
            "{msg}"
        );
        assert!(units.iter().all(|u| u.validator.is_none()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unapproved_pinned_validator_bails_at_plan_time() {
        // Lane D finding 2: a phase that pins an UNAPPROVED-but-vaulted validator must be caught at PLAN
        // time (attach), not attached and then denying every run at gate time. The bail names the phase
        // + pin and points at approval.
        use crate::validator::DeterministicValidator;
        use crate::validator_vault::{pin, store_validator};
        use wicked_apps_core::open_store;

        let dir = std::env::temp_dir().join(format!("wicked-pin-unappr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = open_store(Some(dir.join("v.db").to_str().unwrap())).unwrap();

        // Vault an UNAPPROVED validator and pin THAT (unapproved) pin from a phase.
        let unapproved = DeterministicValidator {
            criterion: "README exists".into(),
            script: "test -f README.md".into(),
            approved: false,
        };
        let p = store_validator(&mut store, &unapproved).unwrap();
        assert_eq!(p, pin(&unapproved), "the unapproved validator's pin");

        let def: crate::workflow::WorkflowDef = serde_json::from_str(&format!(
            r#"{{ "id": "gated", "phases": [ {{ "id": "build", "kind": "build", "validator_pin": "{p}" }} ] }}"#
        ))
        .unwrap();
        def.validate().unwrap();
        let mut units = crate::plan::plan_from_def(&def, "do it", "s");
        let err = attach_pinned_validators(&store, &mut units, &def)
            .expect_err("an unapproved pin must bail at plan time, not attach + DoS every run");
        let msg = err.to_string();
        assert!(
            msg.contains(&p) && msg.contains("UNAPPROVED") && msg.contains("approve-validator"),
            "the bail must name the pin + point at approval: {msg}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn work_unit_validator_survives_the_store_round_trip() {
        // Lane D finding 4: dispatch/apply read `unit.validator` back from the store (via session_units),
        // so an attached pinned validator must survive put_node → session_units losslessly. Attach an
        // APPROVED validator, persist the unit, read it back, and assert the validator is byte-identical.
        use crate::domain::{put_node, session_units, WorkUnit};
        use crate::validator::DeterministicValidator;
        use wicked_apps_core::{open_store, ToNode};

        let dir = std::env::temp_dir().join(format!("wicked-unit-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = open_store(Some(dir.join("v.db").to_str().unwrap())).unwrap();

        let approved = DeterministicValidator {
            criterion: "README exists".into(),
            script: "test -f README.md".into(),
            approved: true,
        };
        let mut unit = WorkUnit::pending("rt:u1", "rt", 1, "build the thing");
        unit.validator = Some(approved.clone());
        put_node(&mut store, unit.to_node()).unwrap();

        let read = session_units(&store, "rt").unwrap();
        assert_eq!(read.len(), 1, "one unit persisted for the session");
        assert_eq!(
            read[0].validator.as_ref(),
            Some(&approved),
            "the approved pinned validator survives put_node → session_units intact (dispatch/apply rely on this)"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn artifact_passing_picks_the_latest_prior_creator() {
        use crate::domain::WorkUnit;
        use crate::workflow::PhaseRole;
        let mk = |ord: u32, role: PhaseRole| {
            let mut u = WorkUnit::pending(format!("s:u{ord}"), "s", ord, "d");
            u.role = role;
            u
        };
        let units = vec![
            mk(1, PhaseRole::Neutral),
            mk(2, PhaseRole::Creator),
            mk(3, PhaseRole::Creator), // most recent creator before the evaluator
            mk(4, PhaseRole::Evaluator),
        ];
        assert_eq!(most_recent_prior_creator(&units, 4).unwrap().ord, 3);
        assert_eq!(most_recent_prior_creator(&units, 3).unwrap().ord, 2);
        // no creator before ord 2 ⇒ None (the evaluator falls back to its own output)
        assert!(most_recent_prior_creator(&units, 2).is_none());
    }

    #[test]
    fn creator_output_for_reads_the_prior_creators_cold_output_from_the_store() {
        // Seam finding #8: the artifact an Evaluator judges is the most-recent prior Creator's COLD
        // stored output — the SAME source both the governance evaluator pass and (now) the off-thread
        // agent validator read. Persist a Creator unit + run its gate so its work_output is stored,
        // then assert an evaluator at a later ord resolves that exact output.
        use crate::domain::{put_node, WorkUnit};
        use crate::workflow::PhaseRole;
        use wicked_apps_core::{open_store, ToNode};

        let mut store = open_store(Some(":memory:")).unwrap();
        let mut creator = WorkUnit::pending("s:u1", "s", 1, "build it");
        creator.role = PhaseRole::Creator;
        creator.assigned_cli = Some("claude".into());
        put_node(&mut store, creator.to_node()).unwrap();
        // Run the creator's gate (governance allows) so its cold output is persisted as work_output.
        crate::execute::apply_unit(
            &mut store,
            &creator,
            "CREATOR-COLD-OUTPUT",
            "wf-s",
            EntityMode::Shared,
            "s",
            None,
            0,
        )
        .unwrap();

        // An evaluator at ord 2 resolves the creator's cold output (not its own).
        assert_eq!(
            creator_output_for(&store, "s", 2).as_deref(),
            Some("CREATOR-COLD-OUTPUT"),
            "the evaluator's artifact is the prior creator's cold stored output"
        );
        // No prior creator before ord 1 ⇒ None (the caller falls back to the unit's own output).
        assert!(creator_output_for(&store, "s", 1).is_none());
    }

    /// Any other unresolved pin is an operator-authored one: name the author→approve pair, and name
    /// it as a CLI (the UNAPPROVED sibling arm already does — this arm used to name only the Rust API).
    #[test]
    fn an_unknown_pin_is_pointed_at_the_author_approve_pair() {
        let remedy = missing_pin_remedy("deadbeefdeadbeef");
        assert!(
            remedy.contains("wicked-core provision-validator"),
            "{remedy}"
        );
        assert!(remedy.contains("wicked-core approve-validator"), "{remedy}");
        assert!(
            remedy.contains("deadbeefdeadbeef"),
            "the message must name the pin that failed to resolve: {remedy}"
        );
    }

    /// F-7R2-006 (wave 6, crew#533's anchor): `unitDistributed.degradedReason` is the
    /// DISTRIBUTION's on the council arm — "N of M seats benched: …" when the launcher's health
    /// probe benched a seat — and the bench is persisted on the session for every later dispatch.
    #[test]
    fn apply_distributions_carries_degraded_reason_on_the_teamed_arm_and_persists_the_bench() {
        use wicked_council::types::{Category, Confidence, InputMode};
        fn mk_cli(key: &str) -> AgenticCli {
            AgenticCli {
                key: key.into(),
                display_name: key.into(),
                binary: "unused".into(),
                headless_invocation: format!("{key} -p {{PROMPT}}"),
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
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let mut signed_out = mk_cli("codex");
        signed_out.health = Some(wicked_council::types::SeatHealth::unusable("signed out"));
        let clis = vec![mk_cli("claude"), signed_out, mk_cli("pi")];
        let mut events: Vec<CoreEvent> = Vec::new();
        let sid = format!("w6-degraded-{}", std::process::id());
        let planned = plan_and_distribute(
            &mut store,
            &clis,
            "Build the thing.",
            EntityMode::Isolated,
            &sid,
            crate::domain::HumanConfirm::None,
            false,
            None,
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            None,
            None,
            &mut |ev| events.push(ev),
            None,
            false,
            false,
            Vec::new(),
            None,
            false,
            &crate::assurance::QeOverride::Auto,
        )
        .expect("plans");
        assert!(!planned.units.is_empty());
        let distributed: Vec<(String, Option<String>)> = events
            .iter()
            .filter_map(|ev| match ev {
                CoreEvent::UnitDistributed {
                    routing_method,
                    degraded_reason,
                    cli,
                    ..
                } => {
                    assert_ne!(cli, "codex", "a benched seat is never assigned");
                    Some((routing_method.clone(), degraded_reason.clone()))
                }
                _ => None,
            })
            .collect();
        assert!(!distributed.is_empty());
        for (method, why) in &distributed {
            assert_eq!(
                why.as_deref(),
                Some("1 of 3 seats benched: codex (signed out — launcher)"),
                "degradedReason on the `{method}` arm"
            );
        }
        // (F-E2E-029 review F4) Every agent unit's seat discloses its write containment; these
        // seats carry no ACP record ⇒ no OS write boundary ⇒ `advisory`, never claimed hermetic.
        let postures: Vec<(String, String)> = events
            .iter()
            .filter_map(|ev| match ev {
                CoreEvent::SandboxPosture {
                    posture, reason, ..
                } => Some((posture.clone(), reason.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            postures.len(),
            distributed.len(),
            "one sandboxPosture per distributed agent unit"
        );
        for (posture, reason) in &postures {
            assert_eq!(posture, "advisory");
            // (IG1-core-3) The stub seats sit on the floor, but the run is not bound to a
            // worktree: the reason names that failure.
            assert!(reason.contains("not_a_worktree"), "{reason}");
            assert!(reason.contains("best-effort"), "{reason}");
        }
        let session = crate::domain::get_session(&store, &sid).unwrap().unwrap();
        assert_eq!(session.benched_seats.len(), 1);
        assert_eq!(
            (
                session.benched_seats[0].cli.as_str(),
                session.benched_seats[0].source.as_str()
            ),
            ("codex", "launcher")
        );
        let _ = std::fs::remove_dir_all(crate::gate_hook::gov_run_dir(&sid));
    }

    /// core#993: on the container seat floor a governed seat's posture is `os` naming its seat
    /// container — never the host floor's `sandbox-exec` / "not on the OS-sandbox floor" — whatever
    /// the seat's host-floor record says; off it, the host-floor prediction is unchanged. The
    /// floor decision is the carrier's: a governed or engine-internal unit in container mode.
    #[test]
    fn the_container_floor_posture_names_the_container_not_the_host_floor() {
        use wicked_council::types::{Category, Confidence, InputMode};
        let mk = |key: &str, class: Option<&str>| AgenticCli {
            key: key.into(),
            display_name: key.into(),
            binary: key.into(),
            headless_invocation: format!("{key} -p {{PROMPT}}"),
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
            governance_class: class.map(str::to_string),
            credential: None,
            free_tier: None,
            review_models: vec![],
            health: None,
        };
        for seat in [mk("pi", None), mk("copilot", Some("os_sandbox"))] {
            let (posture, reason) = sandbox_posture(&seat, None, true);
            assert_eq!(posture, "os", "{}", seat.key);
            assert!(reason.contains("its own seat container"), "{reason}");
            assert!(
                !reason.contains("sandbox-exec") && !reason.contains("not on the"),
                "{reason}"
            );
            let (host, _) = sandbox_posture(&seat, None, false);
            assert_eq!(
                host, "advisory",
                "{}: no worktree off the container floor",
                seat.key
            );
        }
        let unit = crate::domain::WorkUnit::pending("r:build", "r", 1, "build");
        let floor = |u: &crate::domain::WorkUnit, governed, mode| {
            crate::execute_wrapped::uses_container_seat(
                crate::execute_wrapped::unit_runs_in_seat(u, governed),
                mode,
            )
        };
        assert!(floor(&unit, true, true));
        assert!(
            !floor(&unit, false, true),
            "an ungoverned work unit runs on the host"
        );
        assert!(!floor(&unit, true, false), "the host floor");
        let triage = crate::domain::WorkUnit::pending("triage-agent", "triage", 1, "x");
        assert!(
            floor(&triage, false, true),
            "an engine session follows the floor"
        );
    }

    /// DES-TEAMING-002 C2: a preset row resolves BEFORE a registered def of the same name, and the
    /// composed def is named after the preset.
    #[test]
    fn a_preset_resolves_before_a_registered_def() {
        use crate::workflow::WorkflowRegistry;
        let reg = WorkflowRegistry::legacy_fixtures();
        let mut store = empty();
        crate::preset::seed_builtins(&mut store, 1).unwrap();
        let def = resolve_workflow_def(&store, None, Some("feature"), Some(&reg))
            .unwrap()
            .unwrap();
        assert_eq!(def.id, "feature");
        let roles: Vec<_> = def
            .phases
            .iter()
            .map(|p| serde_json::to_value(p.role).unwrap())
            .collect();
        assert_eq!(
            roles,
            [
                "neutral",
                "neutral",
                "creator",
                "evaluator",
                "evaluator",
                "evaluator"
            ],
            "the preset's composition (test and review on the evaluator role), not feature_def's"
        );
        // A name with no preset still resolves its def.
        assert_eq!(
            resolve_workflow_def(&store, None, Some("bug"), Some(&reg))
                .unwrap()
                .unwrap()
                .id,
            "bug"
        );
    }
}

#[cfg(test)]
mod judge_bench_tests {
    use super::*;
    use wicked_council::types::{Category, Confidence, InputMode};

    fn cli(key: &str) -> AgenticCli {
        AgenticCli {
            key: key.into(),
            display_name: key.into(),
            binary: key.into(),
            alt_binaries: Vec::new(),
            headless_invocation: format!("{key} -p {{PROMPT}}"),
            category: Category::AgenticCoder,
            input_mode: InputMode::PromptArg,
            version_probe: Vec::new(),
            trust_flags: Vec::new(),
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

    #[test]
    fn strict_prose_persists_a_bounded_plan_and_seats_an_independent_reviewer() {
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        crate::assurance::review_policy::set(&mut store, None, true, 0, "admin").unwrap();
        let roster = [cli("one"), cli("two")];
        let pre = pre_distribute(
            &mut store,
            &roster,
            "Review the draft",
            EntityMode::Isolated,
            "prose",
            crate::domain::HumanConfirm::None,
            false,
            None,
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            None,
            None,
            &mut |_| {},
            None,
            false,
            false,
            Vec::new(),
            None,
            false,
            &crate::assurance::QeOverride::Auto,
            None,
        )
        .unwrap();
        let units = crate::domain::review_units(&store, "prose").unwrap();
        assert_eq!(units.len(), 2);
        assert_eq!(send_back_target(&units, &units[1]).unwrap().ord, 1);
        let bom = crate::assurance::bom::read(&store, "prose")
            .unwrap()
            .unwrap();
        assert!(bom.review_applies);
        assert_eq!(bom.review_coverage.unwrap().missing, Some(1));
        let inputs = bom.steps[1].review_inputs.as_ref().unwrap();
        assert_eq!(inputs.len(), 1);
        assert!(inputs[0].ord == 1 && inputs[0].required_input && inputs[0].target);
        let seat = |clis: &[AgenticCli]| {
            crate::distribute::distribute_seated_bound(
                &units,
                clis,
                "prose",
                None,
                &[],
                &pre.session.assurance,
                false,
            )
        };
        let d = seat(&roster).unwrap();
        assert_ne!(d[0].assigned_cli, d[1].assigned_cli);
        assert!(d[1].stand_in.is_none());
        let mut another_login = roster[0].clone();
        another_login.key.push_str("#2");
        let three = [roster[0].clone(), another_login, roster[1].clone()];
        for seats in [&three[..1], &three[..2]] {
            let refusal = seat(seats).unwrap_err().to_string();
            assert!(refusal.starts_with("REVIEW_REQUIRED"), "{refusal}");
        }
        assert_eq!(seat(&three).unwrap()[1].assigned_cli, "two");
        let limit = crate::actor::DENY_PHASE_SPAN as usize;
        assert!(check_unit_limit(limit).is_ok());
        assert!(check_unit_limit(limit + 1).is_err());
    }

    /// core#850 (EX-05): the evaluator pass that could not RUN is a structured denial naming the
    /// error — before, `.ok()` turned it into an absent layer and the gate approved without it. A
    /// REJECT keeps its own source; an approve denies nothing.
    #[test]
    fn ex05_an_evaluator_pass_that_errors_denies_instead_of_vanishing() {
        let (eval, err, denial) = evaluator_layer(
            Err(anyhow::anyhow!("claim write failed: disk full")),
            "codex",
            3,
        );
        assert!(eval.is_none());
        assert_eq!(err.as_deref(), Some("claim write failed: disk full"));
        let d = denial.expect("an error denies");
        assert_eq!(d.source, DENIAL_SOURCE_EVALUATOR_ERROR);
        assert!(
            d.reason.contains("codex") && d.reason.contains("unit 3"),
            "{}",
            d.reason
        );
        assert!(d.reason.contains("disk full"), "{}", d.reason);
        let outcome = |approved: bool| execute::EvaluationOutcome {
            evaluator_identity: "wicked-evaluator:codex".into(),
            claim_id: "c1".into(),
            decision: if approved { "allow" } else { "deny" }.into(),
            approved,
            policies: vec!["p1".into()],
        };
        let (_, _, rejected) = evaluator_layer(Ok(outcome(false)), "codex", 3);
        assert_eq!(rejected.expect("a reject denies").source, "evaluator");
        let (eval, err, none) = evaluator_layer(Ok(outcome(true)), "codex", 3);
        assert!(eval.is_some() && err.is_none() && none.is_none());
    }

    /// The fold of one creator unit on a one-seat run whose judge was SKIPPED (no seat distinct
    /// from the author), under the contract `reduced` selects. Returns the outcome's approval, its
    /// denial source and the `gateEvaluated.assurance` receipt.
    fn fold_with_skipped_judge(
        sid: &str,
        reduced: bool,
    ) -> (bool, Option<String>, crate::assurance::AssuranceReceipt) {
        fold_with_skipped_judge_on(sid, reduced, false)
    }

    /// `governed`: the output reports a governed run with tool calls and no hook record at all —
    /// the hook's own fail-closed denial.
    fn fold_with_skipped_judge_on(
        sid: &str,
        reduced: bool,
        governed: bool,
    ) -> (bool, Option<String>, crate::assurance::AssuranceReceipt) {
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let mut sink = |_e: CoreEvent| {};
        let Planned {
            mut units,
            workflow_id,
            cli_keys,
            ..
        } = plan_and_distribute(
            &mut store,
            &[cli("a")],
            "Do step one.",
            EntityMode::Shared,
            sid,
            crate::domain::HumanConfirm::None,
            false,
            None,
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            None,
            None,
            &mut sink,
            None,
            false,
            false,
            Vec::new(),
            None,
            reduced,
            &crate::assurance::QeOverride::Auto,
        )
        .expect("plan");
        let evidence = crate::workflow::UnitEvidence {
            judge_skipped: Some("no eligible judge seat distinct from creator 'a'".into()),
            ..Default::default()
        };
        let mut seen: Vec<CoreEvent> = Vec::new();
        let output = crate::workflow::stub_output(&units[0]);
        let outcome = apply_and_finish_unit(
            None,
            &mut store,
            &mut units[0],
            &output,
            &workflow_id,
            EntityMode::Shared,
            sid,
            0,
            governed,
            governed,
            &cli_keys,
            None,
            &evidence,
            &mut |e| seen.push(e),
            None,
        )
        .expect("apply");
        let receipt = seen
            .iter()
            .find_map(|e| match e {
                CoreEvent::GateEvaluated { assurance, .. } => Some((**assurance).clone()),
                _ => None,
            })
            .expect("gateEvaluated");
        let persisted = crate::domain::session_units(&store, sid).unwrap()[0]
            .assurance
            .clone();
        assert_eq!(
            persisted.as_ref(),
            Some(&receipt),
            "the receipt is persisted on the unit"
        );
        (outcome.approved, outcome.denial.map(|d| d.source), receipt)
    }

    /// core#1418: the fold applies a pinned-validator read made off the actor only when it ran on
    /// the fold's own inputs (the same validator, worktree, code graph and variables), and then
    /// does not run the validator itself. A read on other inputs (here another worktree) is
    /// ignored and the fold runs the validator, whose failure denies (fail-closed).
    #[test]
    fn the_fold_applies_an_off_actor_validator_read_only_on_its_own_inputs() {
        let dir = std::env::temp_dir().join(format!(
            "wicked-pinned-read-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let wd = dir.to_string_lossy().into_owned();
        let validator = crate::validator::DeterministicValidator {
            criterion: "c".into(),
            script: "exit 1".into(),
            approved: true,
        };
        // The pinned-validator denial reasons the fold recorded: the outcome's winner and the
        // unit's record (which holds the winner too), each reason once.
        let fold = |sid: &str, read_workdir: &str| -> Vec<String> {
            let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
            let mut sink = |_e: CoreEvent| {};
            let Planned {
                mut units,
                workflow_id,
                cli_keys,
                ..
            } = plan_and_distribute(
                &mut store,
                &[cli("a")],
                "Do step one.",
                EntityMode::Shared,
                sid,
                crate::domain::HumanConfirm::None,
                false,
                None,
                Some(wd.clone()),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                None,
                None,
                None,
                &mut sink,
                None,
                false,
                false,
                Vec::new(),
                None,
                true,
                &crate::assurance::QeOverride::Auto,
            )
            .expect("plan");
            units[0].validator = Some(validator.clone());
            let evidence = crate::workflow::UnitEvidence {
                judge_skipped: Some("no eligible judge seat distinct from creator 'a'".into()),
                pinned_validator: Some(crate::workflow::PinnedValidatorRead {
                    validator: validator.clone(),
                    workdir: Some(read_workdir.to_string()),
                    db_path: None,
                    env: Vec::new(),
                    denial: Some("read off the actor".into()),
                }),
                ..Default::default()
            };
            let output = crate::workflow::stub_output(&units[0]);
            let outcome = apply_and_finish_unit(
                None,
                &mut store,
                &mut units[0],
                &output,
                &workflow_id,
                EntityMode::Shared,
                sid,
                0,
                false,
                false,
                &cli_keys,
                None,
                &evidence,
                &mut |_e| {},
                None,
            )
            .expect("apply");
            outcome
                .denial
                .into_iter()
                .chain(units[0].denials_behind.clone().unwrap_or_default())
                .filter(|d| d.source == "pinned_validator")
                .map(|d| d.reason)
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect()
        };
        let read = fold("pinned-read-same", &wd);
        assert_eq!(
            read,
            vec!["read off the actor".to_string()],
            "a read on the fold's own inputs is applied as it is: {read:?}"
        );
        let other = fold("pinned-read-other", "/elsewhere");
        assert_eq!(other.len(), 1, "{other:?}");
        assert!(
            other[0].starts_with("pinned validator failed"),
            "a read on other inputs is ignored and the fold runs the validator: {other:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn fold_with_evidence(
        sid: &str,
        reduced: bool,
        governed: bool,
        evidence: crate::workflow::UnitEvidence,
    ) -> (bool, Option<String>, crate::assurance::AssuranceReceipt) {
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let mut sink = |_e: CoreEvent| {};
        let Planned {
            mut units,
            workflow_id,
            cli_keys,
            ..
        } = plan_and_distribute(
            &mut store,
            &[cli("a")],
            "Do step one.",
            EntityMode::Shared,
            sid,
            crate::domain::HumanConfirm::None,
            false,
            None,
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            None,
            None,
            &mut sink,
            None,
            false,
            false,
            Vec::new(),
            None,
            reduced,
            &crate::assurance::QeOverride::Auto,
        )
        .expect("plan");
        let mut seen: Vec<CoreEvent> = Vec::new();
        let output = crate::workflow::stub_output(&units[0]);
        let outcome = apply_and_finish_unit(
            None,
            &mut store,
            &mut units[0],
            &output,
            &workflow_id,
            EntityMode::Shared,
            sid,
            0,
            governed,
            governed,
            &cli_keys,
            None,
            &evidence,
            &mut |e| seen.push(e),
            None,
        )
        .expect("apply");
        let receipt = seen
            .iter()
            .find_map(|e| match e {
                CoreEvent::GateEvaluated { assurance, .. } => Some((**assurance).clone()),
                _ => None,
            })
            .expect("gateEvaluated");
        let persisted = crate::domain::session_units(&store, sid).unwrap()[0]
            .assurance
            .clone();
        assert_eq!(
            persisted.as_ref(),
            Some(&receipt),
            "the receipt is persisted on the unit"
        );
        (outcome.approved, outcome.denial.map(|d| d.source), receipt)
    }

    /// core#1392 (review): a floor whose EVERY check the operator waived (`accept_partial` on a
    /// repo whose only check timed out) ran none — its receipt says it was the operator's waiver,
    /// never "the repository declares no checks", and names the unit.
    #[test]
    fn an_entirely_waived_floor_is_the_operators_waiver_on_the_receipt() {
        let mut report = crate::repo_checks::red_report(&["a"], None);
        report.passed = true;
        report.checks = Vec::new();
        report.waived = vec!["test".into()];
        report.rerun = Some(crate::repo_checks::FloorRerunMode::AcceptPartial);
        let evidence = crate::workflow::UnitEvidence {
            judge_skipped: Some("no eligible judge seat distinct from creator 'a'".into()),
            repo_checks: Some(report),
            ..Default::default()
        };
        let (_, _, receipt) = fold_with_evidence("waived-all-1392", true, false, evidence);
        let floor: Vec<_> = receipt
            .skipped
            .iter()
            .filter(|k| k.instrument == crate::assurance::REPO_CHECKS)
            .collect();
        assert_eq!(floor.len(), 1, "{:?}", receipt.skipped);
        assert_eq!(floor[0].reason, crate::assurance::SKIP_WAIVED_BY_OPERATOR);
        assert!(
            floor[0]
                .detail
                .as_deref()
                .is_some_and(|d| d
                    .starts_with("tests waived by the operator (`accept_partial`): test (unit ")),
            "{:?}",
            floor[0].detail
        );
    }

    /// (core#1168) A failed verify-floor report keyed on `T`/`B`: `typecheck` passes, `test` fails,
    /// and `reused` names the checks taken from the creator floor of unit 42.
    fn verify_floor_report(reused: &[&str]) -> crate::repo_checks::RepoChecksReport {
        let run = |name: &str, exit: i32| {
            serde_json::json!({
                "name": name, "argv": ["npm", "run", name], "source": "t", "exit_code": exit,
                "timed_out": false, "duration_ms": 1, "stdout_tail": "", "stderr_tail": "",
            })
        };
        serde_json::from_value(serde_json::json!({
            "detected": [], "checks": [run("typecheck", 0), run("test", 1)], "skipped": [],
            "passed": false, "sandbox_level": "sandboxed", "tree": "T",
            "key": {"tree": "T", "base": "B", "checks": "verify-digest"},
            "reused_from": {"phase": "fix", "ord": 42, "attempt": 0, "reused": reused},
        }))
        .expect("a report")
    }

    /// (core#1168) The verify fold with an operator override of the creator floor (unit 42) on the
    /// same tree and base recorded on the run: returns the approval, the denial source, the unit's
    /// receipt and the run's floor overrides after the fold.
    fn fold_verify_floor(
        sid: &str,
        report: crate::repo_checks::RepoChecksReport,
    ) -> (
        bool,
        Option<String>,
        crate::assurance::AssuranceReceipt,
        Vec<crate::assurance::OperatorJudgment>,
    ) {
        fold_verify_floor_n(sid, report, 1)
    }

    /// The same, the verify unit folded at attempts 0 and 1 (a re-run on the same tree).
    fn fold_verify_floor_twice(
        sid: &str,
    ) -> (
        bool,
        Option<String>,
        crate::assurance::AssuranceReceipt,
        Vec<crate::assurance::OperatorJudgment>,
    ) {
        fold_verify_floor_n(sid, verify_floor_report(&["typecheck", "test"]), 2)
    }

    fn fold_verify_floor_n(
        sid: &str,
        report: crate::repo_checks::RepoChecksReport,
        times: u32,
    ) -> (
        bool,
        Option<String>,
        crate::assurance::AssuranceReceipt,
        Vec<crate::assurance::OperatorJudgment>,
    ) {
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let mut sink = |_e: CoreEvent| {};
        let Planned {
            mut units,
            workflow_id,
            cli_keys,
            ..
        } = plan_and_distribute(
            &mut store,
            &[cli("a")],
            "Do step one.",
            EntityMode::Shared,
            sid,
            crate::domain::HumanConfirm::None,
            false,
            None,
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            None,
            None,
            &mut sink,
            None,
            false,
            false,
            Vec::new(),
            None,
            true,
            &crate::assurance::QeOverride::Auto,
        )
        .expect("plan");
        let mut session = crate::domain::get_session(&store, sid).unwrap().unwrap();
        session
            .assurance
            .floor_overrides
            .push(crate::assurance::OperatorJudgment {
                by: "local (human)".into(),
                at: 1,
                note: Some("the failing tests fail on the base too".into()),
                reason: Some("repo checks failed".into()),
                floor_override: Some(crate::assurance::FloorOverride {
                    layer: "repo_checks".into(),
                    result_id: format!("{sid}:unit-42:attempt-0:repo_checks"),
                    ord: 42,
                    attempt: 0,
                    tree: Some("T".into()),
                    label: crate::assurance::FLOOR_OVERRIDE_LABEL.into(),
                    key: Some(crate::repo_checks::FloorKey {
                        tree: "T".into(),
                        base: Some("B".into()),
                        checks: "creator-digest".into(),
                    }),
                    carried_from: None,
                    failing: None,
                    fingerprint: None,
                }),
                judge_stand_in: None,
            });
        put_node(&mut store, session.to_node()).unwrap();
        units[0].repo_checks_floor = true;
        let evidence = crate::workflow::UnitEvidence {
            repo_checks: Some(report),
            judge_skipped: Some("no eligible judge seat distinct from creator 'a'".into()),
            ..Default::default()
        };
        let output = crate::workflow::stub_output(&units[0]);
        let mut outcome = None;
        for attempt in 0..times {
            outcome = Some(
                apply_and_finish_unit(
                    None,
                    &mut store,
                    &mut units[0],
                    &output,
                    &workflow_id,
                    EntityMode::Shared,
                    sid,
                    attempt,
                    false,
                    false,
                    &cli_keys,
                    None,
                    &evidence,
                    &mut |_e| {},
                    None,
                )
                .expect("apply"),
            );
        }
        let outcome = outcome.expect("folded");
        let receipt = crate::domain::session_units(&store, sid).unwrap()[0]
            .assurance
            .clone()
            .expect("a receipt");
        let overrides = crate::domain::get_session(&store, sid)
            .unwrap()
            .unwrap()
            .assurance
            .floor_overrides;
        (
            outcome.approved,
            outcome.denial.map(|d| d.source),
            receipt,
            overrides,
        )
    }

    /// (core#1168) Through the fold: a verify floor whose failing checks were ALL reused from the
    /// overridden creator floor result stands on that override — no floor denial, labelled on the
    /// gate's receipt and recorded on the run's contract (so the delivery shows it and the deliver
    /// phase can stand on it). A failing check that ran fresh here asks again: the floor denies.
    #[test]
    fn a_verify_floor_stands_on_the_carried_fix_override_and_a_fresh_failure_asks_again() {
        let (approved, denial, receipt, overrides) =
            fold_verify_floor("carry-1168-a", verify_floor_report(&["typecheck", "test"]));
        assert!(approved, "carried: {denial:?}");
        let labels: Vec<&str> = receipt
            .operator_judges
            .iter()
            .filter_map(|j| j.floor_override.as_ref())
            .map(|o| o.label.as_str())
            .collect();
        assert_eq!(labels, ["override carried from fix (unit 42), same tree"]);
        assert!(receipt
            .ran
            .iter()
            .any(|i| i == crate::assurance::OPERATOR_JUDGE));
        assert_eq!(overrides.len(), 2, "the run's contract carries it");
        let carried = overrides[1].floor_override.as_ref().unwrap();
        assert_eq!(
            carried.carried_from.as_deref(),
            Some("carry-1168-a:unit-42:attempt-0:repo_checks")
        );
        assert_eq!(
            carried.key.as_ref().map(|k| k.checks.as_str()),
            Some("verify-digest"),
            "keyed as the verify result, which the deliver phase stands on"
        );
        assert_eq!(overrides[1].by, "local (human)");

        let (approved, _, _, overrides) = fold_verify_floor_twice("carry-1168-r");
        assert!(approved);
        assert_eq!(
            overrides
                .iter()
                .filter(|j| j
                    .floor_override
                    .as_ref()
                    .is_some_and(|f| f.carried_from.is_some()))
                .count(),
            1,
            "a re-run of the verify unit replaces its carried record (xreview on #1170)"
        );

        let (approved, denial, receipt, overrides) =
            fold_verify_floor("carry-1168-b", verify_floor_report(&["typecheck"]));
        assert!(!approved);
        assert_eq!(denial.as_deref(), Some(crate::repo_checks::DENIAL_SOURCE));
        assert!(receipt.operator_judges.is_empty());
        assert_eq!(overrides.len(), 1, "nothing carried");
    }

    /// (rejudge) The fold of a RE-JUDGE attempt: one unit whose last floor FAILED on tree `t1`, the
    /// re-judge armed, the seat not run (tree unchanged, no fresh floor report) and the judge's
    /// `verdict`. Returns the approval, the winning denial source and the persisted unit.
    fn fold_rejudge(
        sid: &str,
        judge_pass: bool,
        floor_passed: bool,
    ) -> (bool, Option<String>, crate::domain::WorkUnit) {
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let mut sink = |_e: CoreEvent| {};
        let Planned {
            mut units,
            workflow_id,
            cli_keys,
            ..
        } = plan_and_distribute(
            &mut store,
            &[cli("a"), cli("b")],
            "Do step one.",
            EntityMode::Shared,
            sid,
            crate::domain::HumanConfirm::None,
            false,
            None,
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            None,
            None,
            &mut sink,
            None,
            false,
            false,
            Vec::new(),
            None,
            true,
            &crate::assurance::QeOverride::Auto,
        )
        .expect("plan");
        let unit = &mut units[0];
        unit.default_floor = true;
        unit.worktree_baseline = Some(
            serde_json::from_value(
                serde_json::json!({"head": "h1", "tree": "t1", "taken_at_ms": 0}),
            )
            .unwrap(),
        );
        unit.repo_checks = Some(
            serde_json::from_value(serde_json::json!({
                "detected": [], "checks": [], "skipped": [], "passed": floor_passed,
                "sandbox_level": "none", "tree": "t1"
            }))
            .unwrap(),
        );
        unit.requested_rejudge = Some(crate::domain::RequestedRejudge {
            team: Some(Box::new(crate::domain::UnitTeamSnapshot::stamped(
                crate::team::events::Transport::Bus,
                None,
                None,
            ))),
            output: "the reviewed output".into(),
            attempt: 1,
            seats: vec!["b".into()],
            monitors: Vec::new(),
            consumed: false,
            at: 0,
        });
        let evidence = crate::workflow::UnitEvidence {
            tree_changed: Some(false),
            ..Default::default()
        };
        let verdict = crate::validator::AgentVerdict {
            pass: judge_pass,
            reasoning: if judge_pass {
                "PASS".into()
            } else {
                "REJECT: wrong".into()
            },
            judge_cli: Some("b".into()),
            judge_distinct: Some(true),
            seat_failure: None,
            judge_fallback: None,
        };
        let outcome = apply_and_finish_unit(
            None,
            &mut store,
            unit,
            "the reviewed output",
            &workflow_id,
            EntityMode::Shared,
            sid,
            2,
            false,
            false,
            &cli_keys,
            Some(&verdict),
            &evidence,
            &mut |_| {},
            None,
        )
        .expect("apply");
        (
            outcome.approved,
            outcome.denial.map(|d| d.source),
            units[0].clone(),
        )
    }

    /// (core#1186) The fold of a creator attempt that left the tree `t1` unchanged (a hand-off or
    /// retry round answered with no edit), its last floor result on `t1` failed naming `now`, and
    /// the operator had overridden a floor on `t1` / base `b1` that named `ruled`. `behind`: what
    /// denied behind the floor last time. Returns the approval, the denial source and the receipt.
    fn fold_unchanged_tree_after_override(
        sid: &str,
        now: &[&str],
        ruled: &[&str],
        behind: Option<Vec<crate::domain::UnitDenial>>,
    ) -> (
        bool,
        Option<String>,
        Option<crate::assurance::AssuranceReceipt>,
    ) {
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let mut sink = |_e: CoreEvent| {};
        let Planned {
            mut units,
            workflow_id,
            cli_keys,
            ..
        } = plan_and_distribute(
            &mut store,
            &[cli("a"), cli("b")],
            "Do step one.",
            EntityMode::Shared,
            sid,
            crate::domain::HumanConfirm::None,
            false,
            None,
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            None,
            None,
            &mut sink,
            None,
            false,
            false,
            Vec::new(),
            None,
            true,
            &crate::assurance::QeOverride::Auto,
        )
        .expect("plan");
        let report = |ids: &[&str]| -> crate::repo_checks::RepoChecksReport {
            serde_json::from_value(serde_json::json!({
                "detected": [], "skipped": [], "passed": false, "sandbox_level": "sandboxed",
                "tree": "t1", "key": {"tree": "t1", "base": "b1", "checks": "creator-digest"},
                "checks": [{"name": "test", "argv": ["cargo", "test"], "source": "t",
                    "exit_code": 101, "timed_out": false, "duration_ms": 1,
                    "stdout_tail": "", "stderr_tail": "", "failure_ids": ids}],
            }))
            .unwrap()
        };
        let mut session = crate::domain::get_session(&store, sid).unwrap().unwrap();
        session
            .assurance
            .floor_overrides
            .push(crate::assurance::OperatorJudgment {
                by: "local (human)".into(),
                at: 1,
                note: Some("load-bound tests".into()),
                reason: None,
                floor_override: Some(crate::assurance::FloorOverride {
                    layer: "repo_checks".into(),
                    result_id: format!("{sid}:unit-{}:attempt-1:repo_checks", units[0].ord),
                    ord: units[0].ord,
                    attempt: 1,
                    tree: Some("t1".into()),
                    label: crate::assurance::FLOOR_OVERRIDE_LABEL.into(),
                    key: report(ruled).key,
                    carried_from: None,
                    failing: None,
                    fingerprint: report(ruled).result_fingerprint(),
                }),
                judge_stand_in: None,
            });
        put_node(&mut store, session.to_node()).unwrap();
        let unit = &mut units[0];
        unit.default_floor = true;
        unit.worktree_baseline = Some(
            serde_json::from_value(
                serde_json::json!({"head": "h1", "tree": "t1", "taken_at_ms": 0}),
            )
            .unwrap(),
        );
        unit.repo_checks = Some(report(now));
        unit.denials_behind = behind;
        let evidence = crate::workflow::UnitEvidence {
            tree_changed: Some(false),
            ..Default::default()
        };
        let outcome = apply_and_finish_unit(
            None,
            &mut store,
            unit,
            "the step's output, unchanged tree:\nNO-CHANGE: the failures are load-bound",
            &workflow_id,
            EntityMode::Shared,
            sid,
            2,
            false,
            false,
            &cli_keys,
            None,
            &evidence,
            &mut |_| {},
            None,
        )
        .expect("apply");
        (
            outcome.approved,
            outcome.denial.map(|d| d.source),
            units[0].assurance.clone(),
        )
    }

    /// The fold of a default-floor attempt that left the tree `t1` as it was dispatched (a
    /// judge-only re-run), whose last floor result on `t1` is `report`. Returns the denial source.
    fn fold_unchanged_tree(sid: &str, report: serde_json::Value) -> Option<String> {
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let mut sink = |_e: CoreEvent| {};
        let Planned {
            mut units,
            workflow_id,
            cli_keys,
            ..
        } = plan_and_distribute(
            &mut store,
            &[cli("a"), cli("b")],
            "Do step one.",
            EntityMode::Shared,
            sid,
            crate::domain::HumanConfirm::None,
            false,
            None,
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            None,
            None,
            &mut sink,
            None,
            false,
            false,
            Vec::new(),
            None,
            true,
            &crate::assurance::QeOverride::Auto,
        )
        .expect("plan");
        let unit = &mut units[0];
        unit.default_floor = true;
        unit.worktree_baseline = Some(
            serde_json::from_value(
                serde_json::json!({"head": "h1", "tree": "t1", "taken_at_ms": 0}),
            )
            .unwrap(),
        );
        unit.repo_checks = Some(serde_json::from_value(report).unwrap());
        let evidence = crate::workflow::UnitEvidence {
            tree_changed: Some(false),
            ..Default::default()
        };
        apply_and_finish_unit(
            None,
            &mut store,
            unit,
            "the reviewed output, judged again",
            &workflow_id,
            EntityMode::Shared,
            sid,
            2,
            false,
            false,
            &cli_keys,
            None,
            &evidence,
            &mut |_| {},
            None,
        )
        .expect("apply")
        .denial
        .map(|d| d.source)
    }

    /// (F-7R2-005, core#1873) On a host with no OS write boundary the default floor is disclosed,
    /// never denied: also when that refusal is carried to an attempt that left the tree unchanged
    /// (a judge-only re-run). A floor whose checks RAN and failed on that tree still denies.
    #[test]
    fn a_carried_unsandboxed_refusal_of_the_default_floor_is_disclosed_not_denied() {
        let refused = serde_json::json!({
            "detected": [], "skipped": [], "passed": false, "sandbox_level": "none",
            "sandbox_error": format!(
                "{} (no OS-sandbox tool on PATH)",
                crate::repo_checks::NO_BOUNDARY_REFUSAL_PREFIX
            ),
            "tree": "t1", "checks": [],
        });
        assert_ne!(
            fold_unchanged_tree("carry-refused", refused).as_deref(),
            Some(crate::repo_checks::DENIAL_SOURCE),
            "the carried refusal is disclosed, not denied"
        );
        let failed = serde_json::json!({
            "detected": [], "skipped": [], "passed": false, "sandbox_level": "sandboxed",
            "tree": "t1",
            "checks": [{"name": "test", "argv": ["cargo", "test"], "source": "t",
                "exit_code": 101, "timed_out": false, "duration_ms": 1,
                "stdout_tail": "", "stderr_tail": "", "failure_ids": []}],
        });
        assert_eq!(
            fold_unchanged_tree("carry-failed", failed).as_deref(),
            Some(crate::repo_checks::DENIAL_SOURCE),
            "the control: a carried failure still denies"
        );
    }

    /// (core#1854 D1) Only the missing-boundary refusal is carried as a disclosure. An ENVIRONMENT
    /// refusal (no disk) or a stop of an operator retry, extend or targeted run overwrites the
    /// failed report on the same tree; carried to a rework that left that tree unchanged, it still
    /// denies, or a tree whose checks failed would pass the machine gate.
    #[test]
    fn a_carried_environment_refusal_of_the_default_floor_still_denies() {
        // The writer's shape: the admission refusal (repo_checks.rs `FloorSlot::admit` →
        // `runner_refused`) with the disk guard's own text, or a stop's (`floor_stop_text` + ": its
        // floor does not start"), stamped with the tree it was asked to judge (cli_runner.rs
        // `FloorPlan::finish`).
        let disk = crate::repo_checks::disk_guard(Some(1 << 30), 15).expect("refused");
        assert!(crate::repo_checks::is_environment_refusal(&disk));
        for (sid, why) in [
            ("carry-environment", disk),
            (
                "carry-stopped",
                "the run was cancelled: its floor does not start".to_string(),
            ),
        ] {
            let refused = serde_json::json!({
                "detected": [], "skipped": [], "passed": false,
                "sandbox_level": crate::validator::SandboxLevel::BestEffort.as_wire(),
                "sandbox_error": why, "tree": "t1", "checks": [],
            });
            let report: crate::repo_checks::RepoChecksReport =
                serde_json::from_value(refused.clone()).unwrap();
            assert!(!report.missing_boundary_refusal(), "{sid}");
            assert_eq!(
                fold_unchanged_tree(sid, refused).as_deref(),
                Some(crate::repo_checks::DENIAL_SOURCE),
                "{sid}: a carried refusal that is not a missing boundary denies"
            );
        }
    }

    /// (core#1186) On an unchanged tree the floor's last result stands; when the operator already
    /// overrode that very failure on that tree (its identity) and nothing else denied behind it,
    /// the override is carried instead of asking again. Another failure, or a layer that denied
    /// behind the floor last time, still denies.
    #[test]
    fn core_1186_an_unchanged_tree_stands_on_the_override_of_its_failure() {
        let ruled = ["test a ... FAILED", "test b ... FAILED"];
        let (approved, denial, receipt) =
            fold_unchanged_tree_after_override("carry-1186-a", &ruled, &ruled, Some(Vec::new()));
        assert!(approved, "carried: {denial:?}");
        let r = receipt.expect("a receipt");
        let labels: Vec<&str> = r
            .operator_judges
            .iter()
            .filter_map(|j| j.floor_override.as_ref())
            .map(|o| o.label.as_str())
            .collect();
        assert_eq!(labels.len(), 1, "{labels:?}");
        assert!(
            labels[0].starts_with("override carried from "),
            "{labels:?}"
        );
        assert!(r.ran.iter().any(|i| i == crate::assurance::OPERATOR_JUDGE));

        let (approved, denial, _) = fold_unchanged_tree_after_override(
            "carry-1186-b",
            &["test a ... FAILED", "test z ... FAILED"],
            &ruled,
            Some(Vec::new()),
        );
        assert!(
            !approved,
            "a failure the operator did not rule on asks again"
        );
        assert_eq!(denial.as_deref(), Some(crate::repo_checks::DENIAL_SOURCE));

        let (approved, _, _) = fold_unchanged_tree_after_override(
            "carry-1186-c",
            &ruled,
            &ruled,
            Some(vec![crate::domain::UnitDenial::new(
                "agent_validator",
                "REJECT: wrong",
            )]),
        );
        assert!(
            !approved,
            "a judge REJECT behind the floor last time still stands"
        );
        let (approved, _, _) = fold_unchanged_tree_after_override(
            "carry-1186-d",
            &["test a ... FAILED"],
            &ruled,
            None,
        );
        assert!(!approved, "no record of what denied behind it: fail-closed");
    }

    /// #1062: an extend re-run asks the checks and judge again, but never the executor's
    /// input governance. Its earlier veto must decide the fold even when every fresh layer passes.
    #[test]
    fn a_passing_extend_fold_still_rejects_a_standing_governance_denial() {
        let sid = "extend-standing-governance";
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let Planned {
            mut units,
            workflow_id,
            cli_keys,
            ..
        } = plan_and_distribute(
            &mut store,
            &[cli("a"), cli("b")],
            "Do step one.",
            EntityMode::Shared,
            sid,
            crate::domain::HumanConfirm::None,
            false,
            None,
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            None,
            None,
            &mut |_| {},
            None,
            false,
            false,
            Vec::new(),
            None,
            true,
            &crate::assurance::QeOverride::Auto,
        )
        .expect("plan");
        units[0].repo_checks_floor = true;
        let output = crate::workflow::stub_output(&units[0]);
        let report = |passed: bool| {
            serde_json::from_value(serde_json::json!({
                "detected": [], "skipped": [], "passed": passed,
                "sandbox_level": "sandboxed", "tree": "same-tree",
                "checks": [{"name": "test", "argv": ["npm", "test"], "source": "t",
                    "exit_code": if passed { Some(0) } else { None },
                    "timed_out": !passed, "duration_ms": 1,
                    "stdout_tail": "", "stderr_tail": ""}]
            }))
            .unwrap()
        };
        let judge = crate::validator::AgentVerdict {
            pass: true,
            reasoning: "PASS".into(),
            judge_cli: Some("b".into()),
            judge_distinct: Some(true),
            seat_failure: None,
            judge_fallback: None,
        };
        let first = apply_and_finish_unit(
            None,
            &mut store,
            &mut units[0],
            &output,
            &workflow_id,
            EntityMode::Shared,
            sid,
            0,
            true, // A governed turn with no hook proof: a real input-governance denial.
            true,
            &cli_keys,
            Some(&judge),
            &crate::workflow::UnitEvidence {
                repo_checks: Some(report(false)),
                ..Default::default()
            },
            &mut |_| {},
            None,
        )
        .expect("first fold");
        assert!(!first.approved);
        assert_eq!(
            first.denial.unwrap().source,
            crate::repo_checks::DENIAL_SOURCE_TIMEOUT
        );
        let mut unit = crate::domain::session_units(&store, sid).unwrap().remove(0);
        assert!(unit
            .denials_behind
            .as_ref()
            .unwrap()
            .iter()
            .any(|d| d.source == "input_governance"));
        unit.repo_checks.as_mut().unwrap().requested_rerun = Some(crate::repo_checks::FloorRerun {
            mode: crate::repo_checks::FloorRerunMode::Extend,
            waive: Vec::new(),
            output: output.clone(),
            fix: None,
        });
        put_node(&mut store, unit.to_node()).unwrap();
        let second = apply_and_finish_unit(
            None,
            &mut store,
            &mut unit,
            &output,
            &workflow_id,
            EntityMode::Shared,
            sid,
            1,
            false, // No executor seat and no fresh input-governance log.
            false,
            &cli_keys,
            Some(&judge),
            &crate::workflow::UnitEvidence {
                repo_checks: Some(report(true)),
                ..Default::default()
            },
            &mut |_| {},
            None,
        )
        .expect("extend fold");
        assert!(
            !second.approved,
            "passing checks cannot clear an unrefreshed veto"
        );
        assert_eq!(second.denial.unwrap().source, "input_governance");
        let persisted = crate::domain::session_units(&store, sid).unwrap().remove(0);
        assert_eq!(persisted.status, UnitStatus::Rejected);
        assert_eq!(persisted.denial.unwrap().source, "input_governance");
        assert!(persisted.repo_checks.unwrap().requested_rerun.is_none());
    }

    /// (rig run ea73afc0) A creator attempt's fold with a fresh FAILED floor report: `reply` is the
    /// seat's answer and `tree_changed` what the engine measured. Returns the unit's denial reason.
    fn fold_retry_answer(sid: &str, reply: &str, tree_changed: Option<bool>) -> Option<String> {
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let mut sink = |_e: CoreEvent| {};
        let Planned {
            mut units,
            workflow_id,
            cli_keys,
            ..
        } = plan_and_distribute(
            &mut store,
            &[cli("a"), cli("b")],
            "Do step one.",
            EntityMode::Shared,
            sid,
            crate::domain::HumanConfirm::None,
            false,
            None,
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            None,
            None,
            &mut sink,
            None,
            false,
            false,
            Vec::new(),
            None,
            true,
            &crate::assurance::QeOverride::Auto,
        )
        .expect("plan");
        let unit = &mut units[0];
        unit.default_floor = true;
        let report: crate::repo_checks::RepoChecksReport =
            serde_json::from_value(serde_json::json!({
                "detected": [], "skipped": [], "passed": false, "sandbox_level": "sandboxed",
                "tree": "t2", "checks": [{"name": "test", "argv": ["npm", "test"], "source": "t",
                    "exit_code": 1, "timed_out": false, "duration_ms": 1,
                    "stdout_tail": "", "stderr_tail": "", "failure_ids": ["FAIL a.test.ts > x"]}],
            }))
            .unwrap();
        let evidence = crate::workflow::UnitEvidence {
            tree_changed,
            repo_checks: Some(report),
            ..Default::default()
        };
        apply_and_finish_unit(
            None,
            &mut store,
            unit,
            reply,
            &workflow_id,
            EntityMode::Shared,
            sid,
            1,
            false,
            false,
            &cli_keys,
            None,
            &evidence,
            &mut |_| {},
            None,
        )
        .expect("apply");
        units[0].denial_reason.clone()
    }

    /// (rig run ea73afc0) An automatic retry turn that declared no change but changed the tree
    /// (it applied a team member's unrelated advice) is a change: its floor ran on the new tree,
    /// and the floor's denial says so first. Without the declaration, or on an unchanged tree,
    /// the denial reads as before.
    #[test]
    fn a_no_change_answer_that_changed_the_tree_is_read_as_a_change() {
        let said = "Also tried PATHEXT on Windows.\nNO-CHANGE: the failures are load-bound.";
        let reason = fold_retry_answer("nochange-contradicted", said, Some(true)).expect("denied");
        assert!(reason.starts_with(NO_CHANGE_CONTRADICTED), "{reason}");
        assert!(reason.contains("repo checks floor failed"), "{reason}");
        assert!(
            crate::actor::no_change_line(&reason).is_none(),
            "the disclosure is not itself a declaration a later fold could read"
        );
        let plain =
            fold_retry_answer("nochange-plain", "Fixed the test.", Some(true)).expect("denied");
        assert!(!plain.contains(NO_CHANGE_CONTRADICTED), "{plain}");
        let unknown = fold_retry_answer("nochange-unknown", said, None).expect("denied");
        assert!(!unknown.contains(NO_CHANGE_CONTRADICTED), "{unknown}");
    }

    /// (rejudge) Deny-dominates holds on a re-judge attempt: the judge's PASS does not admit a
    /// tree whose floor failed (the floor's last result on the unchanged tree stands), a REJECT
    /// denies, and only a passing floor plus a PASS approves. Every way, the re-judge is consumed.
    #[test]
    fn a_rejudge_attempt_is_folded_deny_dominant_and_consumes_the_request() {
        // Consumed: never honored again, its output dropped, its basis (the seat attempt judged
        // and its monitors) kept for a next re-judge.
        let consumed = |u: &crate::domain::WorkUnit| {
            u.requested_rejudge.as_ref().is_some_and(|r| {
                r.consumed && r.output.is_empty() && r.team.is_none() && r.attempt == 1
            })
        };
        let (approved, source, u) = fold_rejudge("rejudge-floor-red", true, false);
        assert!(!approved, "a judge PASS never admits a failed floor");
        assert_eq!(source.as_deref(), Some(crate::repo_checks::DENIAL_SOURCE));
        assert!(consumed(&u), "{:?}", u.requested_rejudge);
        let (approved, source, u) = fold_rejudge("rejudge-reject", false, true);
        assert!(!approved, "the judge's REJECT denies");
        assert_eq!(source.as_deref(), Some("agent_validator"));
        assert!(consumed(&u), "{:?}", u.requested_rejudge);
        let (approved, source, u) = fold_rejudge("rejudge-pass", true, true);
        assert!(approved, "{source:?}");
        assert!(consumed(&u), "{:?}", u.requested_rejudge);
    }

    /// (DES-QE-EVERY-SEAT §3.4) The fold of one unit carrying an isolated QE reviewer's record:
    /// its approval, its winning denial source, and the record as persisted on the unit.
    fn fold_with_qe_review(
        sid: &str,
        outcome: &str,
        floor_fix_seat: Option<&str>,
    ) -> (bool, Option<String>, crate::domain::WorkUnit) {
        fold_with_qe_review_and(sid, outcome, floor_fix_seat, false, Vec::new())
    }

    /// [`fold_with_qe_review`] with a FRESH floor report in the evidence (a floor-fix attempt's
    /// own checks) and the reviewer turns' records.
    fn fold_with_qe_review_and(
        sid: &str,
        outcome: &str,
        floor_fix_seat: Option<&str>,
        fresh_floor_report: bool,
        attempts: Vec<crate::domain::QeReviewAttempt>,
    ) -> (bool, Option<String>, crate::domain::WorkUnit) {
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let mut sink = |_e: CoreEvent| {};
        let Planned {
            mut units,
            workflow_id,
            cli_keys,
            ..
        } = plan_and_distribute(
            &mut store,
            &[cli("a")],
            "Do step one.",
            EntityMode::Shared,
            sid,
            crate::domain::HumanConfirm::None,
            false,
            None,
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            None,
            None,
            &mut sink,
            None,
            false,
            false,
            Vec::new(),
            None,
            true,
            &crate::assurance::QeOverride::Auto,
        )
        .expect("plan");
        if let Some(seat) = floor_fix_seat {
            let mut report: crate::repo_checks::RepoChecksReport =
                serde_json::from_value(serde_json::json!({
                    "detected": [], "checks": [], "skipped": [], "passed": true,
                    "sandbox_level": "none"
                }))
                .expect("a report");
            report.requested_rerun = Some(crate::repo_checks::FloorRerun {
                mode: crate::repo_checks::FloorRerunMode::FloorFix,
                waive: Vec::new(),
                output: String::new(),
                fix: Some(crate::repo_checks::FloorFix {
                    note: "fix it".into(),
                    seat: seat.into(),
                }),
            });
            units[0].repo_checks = Some(report);
        }
        let review = crate::domain::QeReview {
            cases: None,
            outcome: outcome.into(),
            reason: format!("the reviewer said {outcome}"),
            evidence_dir: Some("/l/.wicked-qe/evidence/x".into()),
            qe_run_id: Some("x".into()),
            tree: Some("t".into()),
            verdict: None,
            attempts,
        };
        let fresh: Option<crate::repo_checks::RepoChecksReport> = fresh_floor_report.then(|| {
            serde_json::from_value(serde_json::json!({
                "detected": [], "checks": [], "skipped": [], "passed": true,
                "sandbox_level": "none"
            }))
            .expect("a report")
        });
        let evidence = crate::workflow::UnitEvidence {
            qe_review: Some(review),
            repo_checks: fresh,
            ..Default::default()
        };
        let output = crate::workflow::stub_output(&units[0]);
        let outcome = apply_and_finish_unit(
            None,
            &mut store,
            &mut units[0],
            &output,
            &workflow_id,
            EntityMode::Shared,
            sid,
            0,
            false,
            false,
            &cli_keys,
            None,
            &evidence,
            &mut |_e| {},
            None,
        )
        .expect("apply");
        let persisted = crate::domain::session_units(&store, sid).unwrap()[0].clone();
        (
            outcome.approved,
            outcome.denial.map(|d| d.source),
            persisted,
        )
    }

    /// (DES-STANDIN-001 T-R11) The fold of a QE reviewer record on a STAND-IN-AWARE run (roster
    /// `a`, the run's contract as an aware launch persists it), with or without consent and with
    /// any bindings the dispatch recorded: the winning denial source and the persisted unit.
    fn fold_qe_review_aware(
        sid: &str,
        aware: bool,
        consent: bool,
        outcome: &str,
        attempts: Vec<crate::domain::QeReviewAttempt>,
        bindings: Vec<crate::standin::StandInBinding>,
    ) -> (Option<String>, crate::domain::WorkUnit) {
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let mut sink = |_e: CoreEvent| {};
        let Planned {
            mut units,
            workflow_id,
            cli_keys,
            ..
        } = plan_and_distribute(
            &mut store,
            // Two seats, full assurance: an aware run is never reduced (`LaunchStandIn::validate`).
            &[cli("a"), cli("b")],
            "Do step one.",
            EntityMode::Shared,
            sid,
            crate::domain::HumanConfirm::None,
            false,
            None,
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            None,
            None,
            &mut sink,
            None,
            false,
            false,
            Vec::new(),
            None,
            false,
            &crate::assurance::QeOverride::Auto,
        )
        .expect("plan");
        let mut s = crate::domain::get_session(&store, sid)
            .unwrap()
            .expect("the plan wrote the run");
        // What an aware launch persists (`LaunchStandIn::apply`), plus what dispatch recorded.
        s.assurance = crate::standin::LaunchStandIn {
            pause_on_reviewer_quota: false,
            review_routing: None,
            review_models: Default::default(),
            aware,
            parties: Vec::new(),
            consent: consent.then(|| crate::standin::StandInConsent {
                scope: crate::standin::SCOPE_JOB.into(),
                by: "operator".into(),
                at: 1,
                via: "launch".into(),
            }),
        }
        .apply(s.assurance);
        s.assurance.stand_ins = bindings;
        crate::domain::put_node(&mut store, s.to_node()).unwrap();
        let review = crate::domain::QeReview {
            cases: None,
            outcome: outcome.into(),
            reason: format!("the reviewer said {outcome}"),
            evidence_dir: Some("/l/.wicked-qe/evidence/x".into()),
            qe_run_id: Some("x".into()),
            tree: Some("t".into()),
            verdict: (outcome == "pass").then(|| "PASS".to_string()),
            attempts,
        };
        let evidence = crate::workflow::UnitEvidence {
            qe_review: Some(review),
            ..Default::default()
        };
        let output = crate::workflow::stub_output(&units[0]);
        let outcome = apply_and_finish_unit(
            None,
            &mut store,
            &mut units[0],
            &output,
            &workflow_id,
            EntityMode::Shared,
            sid,
            0,
            false,
            false,
            &cli_keys,
            None,
            &evidence,
            &mut |_e| {},
            None,
        )
        .expect("apply");
        let persisted = crate::domain::session_units(&store, sid).unwrap()[0].clone();
        (outcome.denial.map(|d| d.source), persisted)
    }

    fn qe_attempt(seat: &str, status: &str) -> crate::domain::QeReviewAttempt {
        crate::domain::QeReviewAttempt {
            seat: seat.into(),
            basis: "stand_in".into(),
            same_cli: false,
            status: status.into(),
            session: String::new(),
            governed: false,
            tool_activity: false,
            attempt: 0,
        }
    }

    /// T-R11 (DES-STANDIN-001 §3.8, §3.10): on a stand-in-aware run with no consent, a QE review
    /// no seat could take (none admitted, or every one failed as a seat) is the `stand_in_needed`
    /// hold, because the run's signed-in helper could stand in. Without awareness, or with
    /// consent already given, it stays today's `qe_reviewer_unavailable`.
    #[test]
    fn t_r11_a_qe_review_with_no_reviewer_holds_for_a_stand_in_on_an_aware_run() {
        let pid = std::process::id();
        let (source, _) = fold_qe_review_aware(
            &format!("tr11-hold-{pid}"),
            true,
            false,
            "unavailable",
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(source.as_deref(), Some("stand_in_needed"));
        let lost = vec![qe_attempt("a", "seat_failure:quota")];
        let (source, _) = fold_qe_review_aware(
            &format!("tr11-lost-{pid}"),
            true,
            false,
            "unavailable",
            lost,
            Vec::new(),
        );
        assert_eq!(source.as_deref(), Some("stand_in_needed"));
        // Controls: an unaware run, and a consented one, keep the operator's judgment gate.
        let (source, _) = fold_qe_review_aware(
            &format!("tr11-unaware-{pid}"),
            false,
            false,
            "unavailable",
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(source.as_deref(), Some("qe_reviewer_unavailable"));
        let (source, _) = fold_qe_review_aware(
            &format!("tr11-consent-{pid}"),
            true,
            true,
            "unavailable",
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(source.as_deref(), Some("qe_reviewer_unavailable"));
    }

    /// T-R11 (DES-STANDIN-001 §5.1): the gate receipt of an aware run names the QE reviewer's role:
    /// `stand_in` (answered) for the binding the run recorded, `real` for a roster seat, `none` for
    /// a `~` key the run never recorded or recorded for another step or attempt (fail closed).
    #[test]
    fn t_r11_the_receipt_records_the_qe_reviewer_role() {
        let pid = std::process::id();
        // A binding holds only for the step it was recorded for, so take that from the plan.
        let (_, planned) = fold_qe_review_aware(
            &format!("tr11-rec-planned-{pid}"),
            true,
            true,
            "pass",
            vec![qe_attempt("b", "verdict")],
            Vec::new(),
        );
        let binding = crate::standin::StandInBinding {
            key: "a~1".into(),
            base: "a".into(),
            role: crate::standin::Role::QeReviewer,
            slot: 1,
            model: None,
            builder_model: None,
            lens: None,
            ord: Some(planned.ord),
            attempt: Some(0),
            subject: None,
            evidence: None,
            invocation: "i-1".into(),
            reason: crate::standin::Reason::OnlyOneHelper { cli: "a".into() },
            state: crate::standin::STATE_SEATED.into(),
            display: Some("a".into()),
            abandoned: false,
        };
        let qe_role = |u: &crate::domain::WorkUnit| {
            u.assurance
                .as_ref()
                .and_then(|r| r.roles.as_ref())
                .and_then(|roles| roles.iter().find(|r| r.role == "qe_reviewer").cloned())
        };
        let (source, u) = fold_qe_review_aware(
            &format!("tr11-rec-standin-{pid}"),
            true,
            true,
            "pass",
            vec![qe_attempt("a~1", "verdict")],
            vec![binding.clone()],
        );
        assert_eq!(source, None);
        let role = qe_role(&u).expect("the QE reviewer's role is on the receipt");
        assert_eq!(
            (
                role.filled.as_str(),
                role.state.as_str(),
                role.seat.as_deref()
            ),
            ("stand_in", "answered", Some("a~1"))
        );
        assert!(role
            .stand_in
            .is_some_and(|s| s.label.contains("stood in for the QE review")));
        let receipt = u.assurance.as_ref().unwrap();
        assert_eq!(receipt.independence.as_deref(), Some("stand_in"));
        let (_, u) = fold_qe_review_aware(
            &format!("tr11-rec-real-{pid}"),
            true,
            true,
            "pass",
            vec![qe_attempt("b", "verdict")],
            vec![binding.clone()],
        );
        let role = qe_role(&u).expect("a real reviewer's role");
        assert_eq!(
            (role.filled.as_str(), role.seat.as_deref()),
            ("real", Some("b"))
        );
        let (_, u) = fold_qe_review_aware(
            &format!("tr11-rec-forged-{pid}"),
            true,
            true,
            "pass",
            vec![qe_attempt("a~9", "verdict")],
            Vec::new(),
        );
        assert_eq!(qe_role(&u).map(|r| r.filled), Some("none".to_string()));
        // A stand-in recorded for another step or another attempt did not review this one.
        for (case, ord, attempt) in [("step", planned.ord + 1, 0), ("attempt", planned.ord, 1)] {
            let mut other = binding.clone();
            other.ord = Some(ord);
            other.attempt = Some(attempt);
            let (_, u) = fold_qe_review_aware(
                &format!("tr11-rec-other-{case}-{pid}"),
                true,
                true,
                "pass",
                vec![qe_attempt("a~1", "verdict")],
                vec![other],
            );
            let role = qe_role(&u).expect("the unfilled role is on the receipt");
            assert_eq!(
                (
                    role.filled.as_str(),
                    role.state.as_str(),
                    role.seat.as_deref()
                ),
                ("none", "failed", None),
                "bound to another {case}"
            );
        }
        // (codex r1 on b7-standin) A recorded stand-in that ran and bound no verdict took part:
        // `failed`, and the receipt does not read independent.
        let (_, u) = fold_qe_review_aware(
            &format!("tr11-rec-failed-{pid}"),
            true,
            true,
            crate::qe_acceptance::review::OUTCOME_UNAVAILABLE,
            vec![qe_attempt("a~1", "seat_failure:timeout")],
            vec![binding.clone()],
        );
        let role = qe_role(&u).expect("the failed stand-in's role");
        assert_eq!(
            (
                role.filled.as_str(),
                role.state.as_str(),
                role.seat.as_deref()
            ),
            ("stand_in", "failed", Some("a~1"))
        );
        assert_eq!(
            u.assurance.as_ref().unwrap().independence.as_deref(),
            Some("stand_in")
        );
        // An unaware run's receipt stays on the legacy path: no roles at all.
        let (_, u) = fold_qe_review_aware(
            &format!("tr11-rec-unaware-{pid}"),
            false,
            false,
            "pass",
            vec![qe_attempt("b", "verdict")],
            Vec::new(),
        );
        assert!(u.assurance.as_ref().is_some_and(|r| r.roles.is_none()));
    }

    /// (codex/agy review on #1135) A guarded read step whose edit STAYS in the tree (the guard could
    /// not restore it) authored that edit: the fold stamps its seat and binaries at once, so a later
    /// reassign cannot erase the only reference to it. A restored edit stamps nothing.
    #[test]
    fn a_kept_guarded_edit_stamps_its_author_at_the_fold_a_restored_one_does_not() {
        for restored in [false, true] {
            let sid = format!("kept-guarded-{restored}-{}", std::process::id());
            let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
            let mut sink = |_e: CoreEvent| {};
            let Planned {
                mut units,
                workflow_id,
                cli_keys,
                ..
            } = plan_and_distribute(
                &mut store,
                &[cli("a")],
                "Do step one.",
                EntityMode::Shared,
                &sid,
                crate::domain::HumanConfirm::None,
                false,
                None,
                None,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                None,
                None,
                None,
                &mut sink,
                None,
                false,
                false,
                Vec::new(),
                None,
                true,
                &crate::assurance::QeOverride::Auto,
            )
            .expect("plan");
            let mut session = crate::domain::get_session(&store, &sid).unwrap().unwrap();
            session.workdir = Some("/nonexistent/wt".into());
            crate::domain::put_node(&mut store, session.to_node()).unwrap();
            let u = &mut units[0];
            u.stage = crate::domain::StageKind::Recon;
            u.role = crate::workflow::PhaseRole::Neutral;
            u.executes_code = false;
            u.worktree_guarded = true;
            u.assigned_cli = Some("codex".into());
            u.authored_by.clear();
            u.authored_binaries.clear();
            let snap = |tree: &str| crate::worktree_guard::WorktreeSnapshot {
                head: "h".into(),
                head_ref: None,
                tree: tree.into(),
                taken_at_ms: 0,
                git_dir: None,
            };
            let evidence = crate::workflow::UnitEvidence {
                worktree_guard: Some(crate::worktree_guard::WorktreeGuardOutcome::Mutated(
                    crate::worktree_guard::WorktreeMutation {
                        before: snap("t0"),
                        after: snap("t1"),
                        changed: vec![crate::worktree_guard::ChangedPath {
                            status: "M".into(),
                            path: "a.txt".into(),
                        }],
                        head_moved: false,
                        restored,
                        restore_error: None,
                        suggestion_ref: None,
                    },
                )),
                ..Default::default()
            };
            let output = crate::workflow::stub_output(&units[0]);
            let _ = apply_and_finish_unit(
                None,
                &mut store,
                &mut units[0],
                &output,
                &workflow_id,
                EntityMode::Shared,
                &sid,
                0,
                false,
                false,
                &cli_keys,
                None,
                &evidence,
                &mut |_e| {},
                None,
            )
            .expect("apply");
            let persisted = crate::domain::session_units(&store, &sid).unwrap()[0].clone();
            assert_eq!(
                persisted.authored_by.contains(&"codex".to_string()),
                !restored,
                "restored={restored}: {:?}",
                persisted.authored_by
            );
            assert_eq!(
                !persisted.authored_binaries.is_empty(),
                !restored,
                "restored={restored}"
            );
        }
    }

    /// (DES-QE-EVERY-SEAT §3.4) A reviewer FAIL or a broken binding is a substantive veto under
    /// its own source; no isolated reviewer is the operator-judgment gate; a PASS adds nothing.
    /// The record is persisted on the unit either way.
    #[test]
    fn the_isolated_qe_reviewer_record_folds_into_the_gate() {
        let (approved, source, unit) = fold_with_qe_review("qe-fold-fail", "fail", None);
        assert!(!approved);
        assert_eq!(source.as_deref(), Some("qe_review"));
        assert_eq!(
            unit.qe_review.as_ref().map(|r| r.outcome.as_str()),
            Some("fail")
        );
        let (approved, source, _) = fold_with_qe_review("qe-fold-invalid", "invalid", None);
        assert!(!approved);
        assert_eq!(source.as_deref(), Some("qe_review"));
        let (approved, source, _) = fold_with_qe_review("qe-fold-unavail", "unavailable", None);
        assert!(!approved);
        assert_eq!(source.as_deref(), Some("qe_reviewer_unavailable"));
        let (approved, source, unit) = fold_with_qe_review("qe-fold-pass", "pass", None);
        assert!(approved, "{source:?}");
        assert_eq!(
            unit.qe_review.as_ref().map(|r| r.outcome.as_str()),
            Some("pass")
        );
    }

    /// (DES-QE-EVERY-SEAT, codex r1 on the code) Each reviewer turn's governance is folded from its
    /// OWN decisions log: a governed reviewer turn whose log is missing denies the unit, whatever
    /// the reviewer's verdict — the executor's log can never vouch for it.
    #[test]
    fn a_governed_reviewer_turn_with_no_decisions_log_denies() {
        let turn = crate::domain::QeReviewAttempt {
            seat: "b".into(),
            basis: "distinct".into(),
            same_cli: false,
            status: "verdict".into(),
            session: format!("no-log-{}", std::process::id()),
            governed: true,
            tool_activity: true,
            attempt: 0,
        };
        let (approved, source, _) =
            fold_with_qe_review_and("qe-fold-gov", "pass", None, false, vec![turn]);
        assert!(!approved);
        assert_eq!(source.as_deref(), Some("input_governance"));
    }

    /// (codex r2 on the code) A floor re-run CARRIES an earlier attempt's review: its reviewer
    /// turn's governance is read from the log of the attempt it ran in, not the re-run's.
    #[test]
    fn a_carried_reviewer_turn_is_folded_from_the_attempt_it_ran_in() {
        let session = format!("carried-{}", std::process::id());
        let log = crate::gate_hook::qe_review_decisions_path("qe-fold-carried", 7, &session);
        let _ = std::fs::remove_dir_all(crate::gate_hook::gov_run_dir("qe-fold-carried"));
        crate::gate_hook::write_armed_marker(&log, "unit-1").unwrap();
        let turn = crate::domain::QeReviewAttempt {
            seat: "b".into(),
            basis: "distinct".into(),
            same_cli: false,
            status: "verdict".into(),
            session,
            governed: true,
            tool_activity: false,
            attempt: 7,
        };
        let (approved, source, _) =
            fold_with_qe_review_and("qe-fold-carried", "pass", None, false, vec![turn]);
        let _ = std::fs::remove_dir_all(crate::gate_hook::gov_run_dir("qe-fold-carried"));
        assert!(approved, "{source:?}");
    }

    /// (DES-QE-EVERY-SEAT §3.2, codex r2 F15) The fold of a floor-fix attempt records the fixing
    /// seat as an author of the unit's tree, so no later reviewer or judge of it runs there.
    #[test]
    fn a_floor_fix_seat_becomes_an_author_of_the_unit() {
        let (_, _, unit) = fold_with_qe_review("qe-fold-fixer", "invalid", Some("claude"));
        assert!(
            unit.authored_by.contains(&"claude".to_string()),
            "{:?}",
            unit.authored_by
        );
        // …also when the attempt's own fresh floor report replaces the request (codex r1).
        let (_, _, fresh) = fold_with_qe_review_and(
            "qe-fold-fixer-2",
            "invalid",
            Some("claude"),
            true,
            Vec::new(),
        );
        assert!(
            fresh.authored_by.contains(&"claude".to_string()),
            "{:?}",
            fresh.authored_by
        );
        assert!(unit
            .repo_checks
            .as_ref()
            .is_some_and(|r| r.requested_rerun.is_none()));
    }

    /// core#850 (EX-02): a run whose contract requires the judge HOLDS when the judge could not
    /// run — the gate denies under `judge_unavailable` (approve = the operator judges, core#969) —
    /// and its receipt says the judge was skipped for want of a distinct seat. Before, the gate
    /// approved deterministic-only and said so only in `agentVerdict: "skipped"`.
    #[test]
    fn ex02_a_required_judge_that_was_skipped_holds_the_gate() {
        let (approved, source, r) = fold_with_skipped_judge("ex02-full", false);
        assert!(
            !approved,
            "a full-assurance gate does not approve without its judge"
        );
        assert_eq!(
            source.as_deref(),
            Some(crate::domain::DENIAL_SOURCE_JUDGE_UNAVAILABLE)
        );
        assert_eq!(r.mode, "full");
        assert_eq!(r.required, ["distinct_evaluator", "judge"]);
        assert_eq!(r.creator.as_deref(), Some("a"));
        assert!(r.judge.is_none());
        let skip = r
            .skipped
            .iter()
            .find(|s| s.instrument == "judge")
            .expect("judge skipped");
        assert_eq!(skip.reason, "no_distinct_seat");
        assert!(skip
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("distinct")));
    }

    /// (core#1674) crew#972 item 2: a codex creator whose own sandbox refused its implementation
    /// write passed its gate as built. The refusal (the codex item as the seat's stream carried
    /// it, the tree-relative path the sink kept) now denies the creator's gate under its own
    /// source, naming the path; the same fold with nothing refused approves.
    #[test]
    fn core1674_a_creator_refused_a_write_inside_its_tree_does_not_pass_its_gate() {
        fn fold(sid: &str, refused: bool) -> (bool, Option<crate::domain::UnitDenial>) {
            let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
            let mut sink = |_e: CoreEvent| {};
            let Planned {
                mut units,
                workflow_id,
                cli_keys,
                ..
            } = plan_and_distribute(
                &mut store,
                &[cli("a")],
                "Do step one.",
                EntityMode::Shared,
                sid,
                crate::domain::HumanConfirm::None,
                false,
                None,
                None,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                None,
                None,
                None,
                &mut sink,
                None,
                false,
                false,
                Vec::new(),
                None,
                true,
                &crate::assurance::QeOverride::Auto,
            )
            .expect("plan");
            units[0].role = crate::workflow::PhaseRole::Creator;
            assert!(crate::execute_wrapped::writes_code(&units[0]));
            if refused {
                // The seat's stream, as `CodexJsonl` hands each item to the unit's sink.
                let mut live = crate::tool_activity::ToolActivitySink::new(
                    sid,
                    units[0].ord,
                    0,
                    std::path::Path::new("/w/repo"),
                    Box::new(|_| {}),
                );
                let item = serde_json::json!({"type": "item.completed", "item": {
                    "id": "item_7", "type": "command_execution",
                    "command": "/bin/bash -lc \"cat > src/math.js <<'EOF'\nexport const sum = (xs) => xs.reduce((a, b) => a + b, 0);\nEOF\"",
                    "aggregated_output": "/bin/bash: line 1: src/math.js: Operation not permitted\n",
                    "exit_code": 1, "status": "failed"}});
                live.call(&crate::tool_activity::codex_item(&item).expect("a command"));
            }
            let evidence = crate::workflow::UnitEvidence {
                judge_skipped: Some("no eligible judge seat distinct from creator 'a'".into()),
                ..Default::default()
            };
            let output = crate::workflow::stub_output(&units[0]);
            let outcome = apply_and_finish_unit(
                None,
                &mut store,
                &mut units[0],
                &output,
                &workflow_id,
                EntityMode::Shared,
                sid,
                0,
                false,
                false,
                &cli_keys,
                None,
                &evidence,
                &mut |_e| {},
                None,
            )
            .expect("apply");
            crate::tool_activity::forget_run(sid);
            (outcome.approved, outcome.denial)
        }
        let (approved, denial) = fold("core1674-clean", false);
        assert!(approved, "{denial:?}");
        let (approved, denial) = fold("core1674-refused", true);
        assert!(!approved);
        let d = denial.expect("denied");
        assert_eq!(d.source, crate::domain::DENIAL_SOURCE_SEAT_REFUSED);
        assert!(
            d.reason.contains("`src/math.js` (Operation not permitted)"),
            "{}",
            d.reason
        );
        assert!(d.reason.contains("Send it back"), "{}", d.reason);
    }

    /// core#969 (codex r1): the required judge's hold (`judge_unavailable`) answers only the judge's
    /// open question. A governance denial on the same fold wins over it, so the operator's Approve at
    /// a `judge_unavailable` gate can never count a unit the hook vetoed.
    #[test]
    fn core_969_a_governance_denial_outranks_the_required_judges_hold() {
        let (approved, source, _) = fold_with_skipped_judge_on("core969-hook", false, true);
        assert!(!approved);
        assert_ne!(
            source.as_deref(),
            Some(crate::domain::DENIAL_SOURCE_JUDGE_UNAVAILABLE),
            "the hook's veto must not hide behind the judge hold"
        );
    }

    /// core#850 (EX-02): the explicit `reduced` opt-in keeps the disclosed skip — the gate
    /// approves and its receipt says `mode: "reduced"` and why the judge is absent.
    #[test]
    fn ex02_a_reduced_run_passes_with_the_skip_disclosed() {
        let (approved, source, r) = fold_with_skipped_judge("ex02-reduced", true);
        assert!(approved, "{source:?}");
        assert_eq!(r.mode, "reduced");
        let skip = r
            .skipped
            .iter()
            .find(|s| s.instrument == "judge")
            .expect("judge skipped");
        assert_eq!(skip.reason, "reduced_assurance");
    }

    /// A JUDGE seat that refused on quota is benched for the run (`source: "judge"`) and the bench
    /// is on the wire once, as `seatBenched`, with the persisted reason. A second refusal by the
    /// same seat adds nothing and emits nothing (the bench is already there; the first reason
    /// wins). The frame is emitted after the session write (the code orders it so), and the bench
    /// is read back from the store here.
    #[test]
    fn a_judge_refusal_benches_the_seat_once_and_emits_seat_benched() {
        let sid = "judge-bench-once";
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let mut sink = |_e: CoreEvent| {};
        let Planned {
            mut units,
            workflow_id,
            cli_keys,
            ..
        } = plan_and_distribute(
            &mut store,
            &[cli("a"), cli("j")],
            "Do step one.",
            EntityMode::Shared,
            sid,
            crate::domain::HumanConfirm::None,
            false,
            None,
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            None,
            None,
            &mut sink,
            None,
            false,
            false,
            Vec::new(),
            None,
            false,
            &crate::assurance::QeOverride::Auto,
        )
        .expect("plan");
        let evidence = crate::workflow::UnitEvidence {
            judge_refusals: vec![
                crate::workflow::JudgeRefusal {
                    seat: "j".into(),
                    reason: "quota_exhausted".into(),
                    reset_at: None,
                },
                // The same seat again (a second judge rotation): already benched, so no frame.
                crate::workflow::JudgeRefusal {
                    seat: "j".into(),
                    reason: "not_logged_in".into(),
                    reset_at: None,
                },
            ],
            ..Default::default()
        };
        let first = {
            let mut seen: Vec<CoreEvent> = Vec::new();
            let output = crate::workflow::stub_output(&units[0]);
            let mut emit = |e: CoreEvent| seen.push(e);
            apply_and_finish_unit(
                None,
                &mut store,
                &mut units[0],
                &output,
                &workflow_id,
                EntityMode::Shared,
                sid,
                0,
                false,
                false,
                &cli_keys,
                None,
                &evidence,
                &mut emit,
                None,
            )
            .expect("apply");
            seen
        };
        let benched: Vec<(String, String, String)> = first
            .iter()
            .filter_map(|e| match e {
                CoreEvent::SeatBenched {
                    session,
                    cli,
                    reason,
                    source,
                    ..
                } if session == sid => Some((cli.clone(), reason.clone(), source.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            benched,
            vec![(
                "j".to_string(),
                "quota_exhausted (no success in the run)".to_string(),
                "judge".to_string()
            )],
            "exactly one seatBenched frame for the judge seat, with the first reason: {first:?}"
        );
        let session = crate::domain::get_session(&store, sid)
            .expect("read")
            .expect("the run is on record");
        assert!(
            session
                .benched_seats
                .iter()
                .any(|b| b.cli == "j" && b.source == "judge"),
            "the bench is persisted: {:?}",
            session.benched_seats
        );
    }
}

#[cfg(test)]
mod member_read_step_tests {
    use crate::domain::{StageKind, WorkUnit};
    use crate::workflow::{PhaseRole, StepOwner};

    fn unit(ord: u32, stage: StageKind, seat: &str) -> WorkUnit {
        let mut u = WorkUnit::pending(format!("r:{ord}"), "r", ord, "x");
        u.stage = stage;
        u.assigned_cli = Some(seat.to_string());
        u.authored_by = vec![seat.to_string()];
        u
    }

    /// (codex review on #1022) A member's read step authors nothing, on EVERY path that reads
    /// authors: the dispatch stamp, `work_authors` (the gate's `same_seat_evaluator` and the
    /// dispatch re-seat) and the fallback judge's set. A member build, a member step that executes
    /// code, and the PA's own recon still author.
    #[test]
    fn a_member_read_step_authors_nothing_on_every_path() {
        let mut triage = unit(1, StageKind::Recon, "codex");
        triage.owner = StepOwner::Team;
        // The dispatch stamp records no author for it (`actor`, `authors_work`).
        triage.authored_by.clear();
        let mut fix = unit(2, StageKind::Build, "claude");
        fix.role = PhaseRole::Creator;
        let verify = unit(3, StageKind::Test, "codex");
        assert!(super::is_member_read_step(&triage));
        assert!(!super::authors_work(&triage));
        let units = [triage.clone(), fix, verify.clone()];
        assert_eq!(super::work_authors(&units, 3), vec!["claude".to_string()]);
        assert!(!super::fallback_work_authors(&units, 3).contains(&"codex".to_string()));
        let rel =
            super::evaluator_relation(&units, &verify, Some(&[])).expect("a builder precedes it");
        assert!(
            !rel.on_builder_seat,
            "codex authored nothing the test checks"
        );

        // (codex review round 2) …unless a floor fix on it recorded an author: that seat changed
        // the tree, so it is an author on every path; the member's own seat still is not.
        let mut fixed = triage.clone();
        fixed.authored_by = vec!["pi".to_string()];
        assert!(super::authors_work(&fixed) && !super::authors_by_dispatch(&fixed));
        let rel = super::evaluator_relation(&[fixed.clone(), verify.clone()], &verify, Some(&[]))
            .expect("a fixer was recorded");
        assert_eq!(rel.creator.as_deref(), Some("pi"));
        assert!(!rel.on_builder_seat);
        let with_fix = [fixed, units[1].clone(), verify.clone()];
        assert_eq!(
            super::work_authors(&with_fix, 3),
            vec!["pi".to_string(), "claude".to_string()]
        );
        assert!(!super::fallback_work_authors(&with_fix, 3).contains(&"codex".to_string()));

        let mut member_build = triage.clone();
        member_build.stage = StageKind::Build;
        let mut member_code = triage.clone();
        member_code.executes_code = true;
        let mut pa_recon = triage;
        pa_recon.owner = StepOwner::Pa;
        for u in [member_build, member_code, pa_recon] {
            assert!(super::authors_by_dispatch(&u), "{u:?}");
        }
    }
}

#[cfg(test)]
mod guarded_read_step_tests {
    use crate::domain::{StageKind, WorkUnit};
    use crate::workflow::PhaseRole;

    fn unit(ord: u32, stage: StageKind, role: PhaseRole, seat: &str) -> WorkUnit {
        let mut u = WorkUnit::pending(format!("r:{ord}"), "r", ord, "x");
        u.stage = stage;
        u.role = role;
        u.assigned_cli = Some(seat.to_string());
        u
    }

    fn snap() -> crate::worktree_guard::WorktreeSnapshot {
        crate::worktree_guard::WorktreeSnapshot {
            head: "h".into(),
            head_ref: None,
            tree: "t".into(),
            taken_at_ms: 0,
            git_dir: None,
        }
    }

    #[test]
    fn the_fixer_on_a_non_writing_check_stays_excluded_after_reassignment() {
        for (stage, role) in [
            (StageKind::Review, PhaseRole::Evaluator),
            (StageKind::Test, PhaseRole::Neutral),
        ] {
            let mut fixed = unit(1, stage, role, "codex");
            crate::domain::stamp_author(&mut fixed, "codex".into(), vec!["codex".into()]);
            fixed.observed_providers.push("prior".into());
            fixed.assigned_cli = Some("pi".into());
            assert!(!super::authors_by_dispatch(&fixed));
            assert!(!super::authors_work(&fixed));
            let check = unit(2, StageKind::Review, PhaseRole::Evaluator, "codex");
            let units = [fixed.clone(), check.clone()];
            assert!(super::work_authors(&units, 1).is_empty());
            assert_eq!(super::work_authors(&units, 2), ["codex"]);
            assert_eq!(super::fallback_work_authors(&units, 2), ["codex"]);
            let conflict = super::evaluator_relation(&units, &check, Some(&[])).unwrap();
            assert!(conflict.on_builder_seat && !conflict.provider_only);
            assert!(conflict.creator.is_none());
            let mut other = check.clone();
            other.assigned_cli = Some("pi".into());
            assert!(super::reviewer_conflict(&units, &other, "pi", Some(&[])).is_none());
            assert!(super::evaluator_relation(&units, &other, Some(&[])).is_none());
            let shared =
                super::evaluator_relation(&units, &other, Some(&["prior".into()])).unwrap();
            assert!(shared.on_builder_seat && shared.provider_only);
            fixed.tool_cmd = Some(vec!["codex".into()]);
            let scripted = [fixed, check];
            assert!(super::work_authors(&scripted, 2).is_empty());
            assert!(super::work_author_providers(&scripted, 2).is_empty());
        }
    }

    #[test]
    fn a_possible_editor_is_excluded_without_claiming_a_provider_observation() {
        let mut build = unit(1, StageKind::Build, PhaseRole::Creator, "claude");
        let review = unit(2, StageKind::Review, PhaseRole::Evaluator, "codex");
        let possible = serde_json::json!({
            "ord": 2, "attempt": 0, "seat": "codex",
            "before": "before", "after": "edit", "accepted": false
        });
        build
            .review_edits
            .push(serde_json::from_value(possible).unwrap());
        let units = [build, review.clone()];
        assert_eq!(super::work_authors(&units, 2), ["claude"]);
        let rel = super::evaluator_relation(&units, &review, Some(&[])).unwrap();
        assert!(rel.on_builder_seat && !rel.provider_only);
    }

    #[test]
    fn a_binary_only_history_keeps_the_fallback_fence_without_naming_a_writer() {
        let mut old = unit(1, StageKind::Test, PhaseRole::Neutral, "pi");
        old.authored_binaries.push("legacy".into());
        let units = [old];
        assert!(super::work_authors(&units, 2).is_empty());
        assert_eq!(super::fallback_work_authors(&units, 2), ["pi"]);
        assert_eq!(super::work_author_binaries(&units, 2).unwrap(), ["legacy"]);
    }

    /// (xreview r1 on #1827) Why a required judge was not due names what the step was: a review's
    /// own verdict decides its gate; a guarded read-only step that is no review (recon) claims no
    /// verdict it never had; a scripted step has no seat's work at all.
    #[test]
    fn a_not_due_judge_says_what_the_step_was() {
        use crate::assurance::{SKIP_ERROR, SKIP_NOT_APPLICABLE};
        let mut review = unit(3, StageKind::Review, PhaseRole::Evaluator, "codex");
        review.worktree_guarded = true;
        let mut recon = unit(2, StageKind::Recon, PhaseRole::Neutral, "codex");
        recon.worktree_guarded = true;
        let mut tool = unit(4, StageKind::Test, PhaseRole::Neutral, "codex");
        tool.tool_cmd = Some(vec!["npm".into(), "test".into()]);
        let (k, r) = super::judge_not_due(&review, true, None);
        assert_eq!(k, SKIP_NOT_APPLICABLE);
        assert!(
            r.contains("unit 3 is a review") && r.contains("verdict"),
            "{r}"
        );
        let (k, n) = super::judge_not_due(&recon, true, None);
        assert_eq!(k, SKIP_NOT_APPLICABLE);
        assert!(
            n.contains("unit 2 is a step its phase declares read-only"),
            "{n}"
        );
        // It claims no verdict, and no observed tree (the guard's outcome is not its to say).
        assert!(
            !n.contains("verdict") && !n.contains("changes no files"),
            "{n}"
        );
        let (k, t) = super::judge_not_due(&tool, true, None);
        assert_eq!(k, SKIP_NOT_APPLICABLE);
        assert!(t.contains("unit 4 is a scripted step"), "{t}");
        // (xreview r2 on #1827) A bound creator whose completion carries no tree comparison, no
        // verdict and no reason (an older payload): a judge was due, so that is not known — never
        // an exemption. The same step with an unchanged tree, or without a default floor, is not due.
        let mut build = unit(5, StageKind::Build, PhaseRole::Creator, "claude");
        build.default_floor = true;
        let (k, m) = super::judge_not_due(&build, true, None);
        assert_eq!(k, SKIP_ERROR);
        assert!(m.contains("unit 5") && m.contains("not known"), "{m}");
        assert_eq!(
            super::judge_not_due(&build, true, Some(false)).0,
            SKIP_NOT_APPLICABLE
        );
        build.default_floor = false;
        assert_eq!(
            super::judge_not_due(&build, true, None).0,
            SKIP_NOT_APPLICABLE
        );
        // An unguarded review that may have changed the tree under a default floor takes a judge.
        let mut open_review = unit(6, StageKind::Review, PhaseRole::Evaluator, "codex");
        open_review.default_floor = true;
        assert_eq!(
            super::judge_not_due(&open_review, true, Some(true)).0,
            SKIP_ERROR
        );
        // (xreview delta) A pinned judge runs whatever the guard or the default floor say: a
        // guarded review and a no-floor step with one, and no verdict, are not known.
        let pinned = crate::validator::DeterministicValidator {
            criterion: "c".into(),
            script: "true".into(),
            approved: true,
        };
        let mut pinned_review = review.clone();
        pinned_review.validator = Some(pinned.clone());
        assert_eq!(
            super::judge_not_due(&pinned_review, true, None).0,
            SKIP_ERROR
        );
        let mut pinned_step = build.clone();
        pinned_step.validator = Some(pinned);
        assert_eq!(
            super::judge_not_due(&pinned_step, true, Some(false)).0,
            SKIP_ERROR
        );
    }

    /// PRODUCT-WORKS J6 (run 9bd0f728): claude built (unit 6), the floor-added `architecture`
    /// recon ran read-only on codex (unit 7), and the test on codex (unit 8) was denied
    /// `same_seat_evaluator` — "codex built this work". A guarded read step that left the tree as
    /// it found it authors nothing; one whose edit was kept does; an unguarded recon still does.
    #[test]
    fn a_guarded_read_step_is_not_an_author_of_the_work_j6() {
        let mut build = unit(6, StageKind::Build, PhaseRole::Creator, "claude");
        build.authored_by = vec!["claude".into()];
        let mut arch = unit(7, StageKind::Recon, PhaseRole::Neutral, "codex");
        arch.worktree_guarded = true;
        let test = unit(8, StageKind::Test, PhaseRole::Evaluator, "codex");
        assert!(super::is_guarded_read_step(&arch));
        assert!(
            !super::authors_by_dispatch(&arch),
            "no author stamp at dispatch"
        );
        let units = [build.clone(), arch.clone(), test.clone()];
        assert_eq!(super::work_authors(&units, 8), vec!["claude".to_string()]);
        let rel =
            super::evaluator_relation(&units, &test, Some(&[])).expect("a builder precedes it");
        assert!(!rel.on_builder_seat, "codex built nothing the test checks");
        assert_eq!(rel.creator.as_deref(), Some("claude"));
        assert!(!super::fallback_work_authors(&units, 8).contains(&"codex".to_string()));

        // A mutation the guard RESTORED changed nothing either.
        let mut restored = arch.clone();
        restored.worktree_mutation = Some(crate::worktree_guard::WorktreeMutation {
            before: snap(),
            after: snap(),
            changed: Vec::new(),
            head_moved: false,
            restored: true,
            restore_error: None,
            suggestion_ref: None,
        });
        assert!(super::is_guarded_read_step(&restored));

        // A kept edit (the operator retried on the changed tree) authored it.
        let mut kept = restored.clone();
        kept.worktree_mutation.as_mut().unwrap().restored = false;
        assert!(super::authors_by_dispatch(&kept));
        let with_kept = [build.clone(), kept, test.clone()];
        assert!(super::work_authors(&with_kept, 8).contains(&"codex".to_string()));

        // Unguarded recon, and a recon that executes code, keep their author rule.
        let mut unguarded = arch.clone();
        unguarded.worktree_guarded = false;
        let mut runs_code = arch;
        runs_code.executes_code = true;
        for u in [unguarded, runs_code] {
            assert!(super::authors_by_dispatch(&u), "{u:?}");
        }
    }

    /// The failure-side retraction (`domain::retract_unproductive_author`): only the probe's own
    /// seat and attempt, only when the tree is the one the attempt started on.
    #[test]
    fn an_unproductive_author_is_retracted_only_on_its_own_unchanged_attempt() {
        let probe = || crate::domain::AuthorProbe {
            seat: "codex".into(),
            attempt: 3,
            tree: "t0".into(),
            git_dir: "/g".into(),
            binaries_before: vec!["/bin/claude".into()],
        };
        let base = || {
            let mut u = unit(6, StageKind::Build, PhaseRole::Creator, "codex");
            u.authored_by = vec!["claude".into(), "codex".into()];
            u.authored_binaries = vec!["/bin/claude".into(), "/bin/codex".into()];
            u.author_probe = Some(probe());
            u
        };
        let mut u = base();
        assert!(crate::domain::retract_unproductive_author(
            &mut u,
            "codex",
            3,
            Some("t0")
        ));
        assert_eq!(u.authored_by, vec!["claude".to_string()]);
        assert_eq!(u.authored_binaries, vec!["/bin/claude".to_string()]);
        assert_eq!(u.author_probe, None);
        // The tree moved, or could not be read: the stamp stays, the probe is consumed.
        for now in [Some("t1"), None] {
            let mut u = base();
            assert!(crate::domain::retract_unproductive_author(
                &mut u, "codex", 3, now
            ));
            assert_eq!(u.authored_by.len(), 2, "{now:?}");
            assert_eq!(u.author_probe, None);
        }
        // Another attempt or seat: untouched.
        let mut u = base();
        assert!(!crate::domain::retract_unproductive_author(
            &mut u,
            "codex",
            4,
            Some("t0")
        ));
        assert!(!crate::domain::retract_unproductive_author(
            &mut u,
            "claude",
            3,
            Some("t0")
        ));
        assert_eq!(u.author_probe, Some(probe()));
        assert_eq!(u.authored_by.len(), 2);
    }

    /// (DES-CATALOG-002 §5.1, report-author provenance) For a unit whose rubric excludes gatherers,
    /// the seats of the plan's earlier agent `understand` units are its authors — a GUARDED read
    /// step (no author by dispatch, J6) included, and every seat it ran on — but never the PA's
    /// scope step, and never for a unit without such a rubric.
    #[test]
    fn a_cited_findings_unit_counts_its_gatherers_guarded_read_steps_included() {
        let mut scope = crate::domain::WorkUnit::pending("s:pa-scope", "s", 1, "scope");
        scope.stage = crate::domain::StageKind::Recon;
        scope.catalog = Some("understand".into());
        scope.assigned_cli = Some("p".into());
        scope.worktree_guarded = true;
        let mut gather = crate::domain::WorkUnit::pending("s:claims", "s", 2, "claims");
        gather.stage = crate::domain::StageKind::Recon;
        gather.catalog = Some("understand".into());
        gather.assigned_cli = Some("a".into());
        gather.authored_by = vec!["a2".into()];
        gather.worktree_guarded = true;
        assert!(super::is_guarded_read_step(&gather));
        let mut check = crate::domain::WorkUnit::pending("s:verify", "s", 3, "verify");
        check.stage = crate::domain::StageKind::Review;
        check.role = crate::workflow::PhaseRole::Evaluator;
        check.catalog = Some("critique".into());
        check.assigned_cli = Some("b".into());
        for (rubric, want) in [
            (Some("cited-findings"), vec!["a", "a2"]),
            (Some("fidelity-to-source"), vec!["a", "a2"]),
            // Without the rubric, today's rule: a guarded read step's own seat authors nothing,
            // a seat it RECORDED as an author (a2) still does.
            (Some("parity"), vec!["a2"]),
            (None, vec!["a2"]),
        ] {
            let mut check = check.clone();
            check.rubric = rubric.map(str::to_string);
            let units = [scope.clone(), gather.clone(), check];
            // The guarded scope step is a read step too: never an author here, rubric or not.
            let mut got = super::work_authors(&units, 3);
            got.sort();
            assert_eq!(got, want, "{rubric:?}");
        }
        // A gatherer-only report (no tree author at all): its recheck on a gatherer's seat still
        // has an evaluator relation, so the same-seat fence and the gate's denial reach it; and a
        // gatherer's earlier seat (`gathered_by`, a reassigned read step) stays its author.
        let mut gather = gather.clone();
        gather.authored_by.clear();
        gather.gathered_by = vec!["z".into()];
        let mut check = check.clone();
        check.rubric = Some("cited-findings".into());
        check.assigned_cli = Some("a".into());
        let units = [gather.clone(), check.clone()];
        let rel = super::evaluator_relation(&units, &units[1], Some(&[])).expect("a relation");
        assert!(rel.on_builder_seat);
        let mut got = super::work_authors(&units, check.ord);
        got.sort();
        assert_eq!(got, ["a", "z"]);
        check.rubric = None;
        let units = [gather, check];
        assert!(super::evaluator_relation(&units, &units[1], Some(&[])).is_none());
    }

    #[test]
    fn semantic_counts_the_earlier_review_as_a_report_author() {
        let mut diff = unit(1, StageKind::Recon, PhaseRole::Neutral, "claude");
        diff.catalog = Some("understand".into());
        diff.worktree_guarded = true;
        diff.observed_providers = vec!["gatherer:443".into()];
        let mut review = unit(2, StageKind::Review, PhaseRole::Evaluator, "codex");
        review.catalog = Some("critique".into());
        review.rubric = Some("cited-findings".into());
        review.observed_providers = vec!["report:443".into()];
        review.authored_by = vec!["earlier-review-seat".into()];
        review.gathered_by = vec!["earlier-report-seat".into()];
        let mut semantic = review.clone();
        semantic.ord = 3;
        semantic.authored_by.clear();
        semantic.gathered_by.clear();
        let units = [diff, review, semantic];
        let authors = super::work_authors(&units, 3);
        assert_eq!(
            super::work_author_providers(&units, 3),
            vec!["gatherer:443", "report:443"]
        );
        for author in [
            "claude",
            "codex",
            "earlier-review-seat",
            "earlier-report-seat",
        ] {
            assert!(authors.iter().any(|a| a == author), "{author}: {authors:?}");
        }
        assert!(
            super::evaluator_relation(&units, &units[2], Some(&[]))
                .unwrap()
                .on_builder_seat
        );
    }

    /// core#1719: a reviewer denied for a provider it was OBSERVED calling (not a seat key of the
    /// authors) is what the unit's record keeps; with no other seat of the run able to review the
    /// work, the gate's words say the dead end instead of asking for a reassign.
    #[test]
    fn core_1719_a_provider_only_denial_is_recorded_and_names_the_dead_end() {
        let provider = format!("t1719p-{}:443", uuid::Uuid::new_v4());
        let mut build = unit(1, StageKind::Build, PhaseRole::Creator, "t1719p-codex");
        build.authored_by = vec!["t1719p-claude".into(), "t1719p-codex".into()];
        build.observed_providers = vec![provider.clone()];
        let review = unit(2, StageKind::Review, PhaseRole::Evaluator, "t1719p-pi");
        let units = [build, review.clone()];
        let seen = [provider.clone()];
        let rel = super::evaluator_relation(&units, &review, Some(&seen)).unwrap();
        assert!(rel.on_builder_seat && rel.provider_only);
        let mut on_author = review.clone();
        on_author.assigned_cli = Some("t1719p-claude".into());
        let rel_author = super::evaluator_relation(&units, &on_author, Some(&seen)).unwrap();
        assert!(rel_author.on_builder_seat && !rel_author.provider_only);

        let roster: Vec<String> = ["t1719p-claude", "t1719p-codex", "t1719p-pi"]
            .iter()
            .map(|k| k.to_string())
            .collect();
        // Not on the record yet: nothing is a dead end.
        assert_eq!(super::no_distinct_reviewer(&units, &review, &roster), None);
        let mut recorded = review.clone();
        recorded.provider_shared_seats = vec!["t1719p-pi".into()];
        let dead_end = super::no_distinct_reviewer(&units, &recorded, &roster).expect("dead end");
        let d = rel.denial(&recorded, Some(dead_end.as_str()));
        assert_eq!(d.source, super::DENIAL_SOURCE_SAME_SEAT_EVALUATOR);
        assert!(
            d.reason.contains("requires a distinct evaluator"),
            "{}",
            d.reason
        );
        assert!(
            d.reason.contains("no distinct reviewer remains"),
            "{}",
            d.reason
        );
        assert!(
            !d.reason.contains("reassign it to a distinct"),
            "{}",
            d.reason
        );
        // Another seat that could review it: the reassign words stay.
        let mut wider = roster.clone();
        wider.push("t1719p-opencode".into());
        assert_eq!(super::no_distinct_reviewer(&units, &recorded, &wider), None);
        assert!(rel
            .denial(&recorded, None)
            .reason
            .contains("reassign it to a distinct signed-in seat"));
    }

    /// G19 (D2): when no other seat of the run can take the review (a failed-over creator left
    /// both seats of a two-seat roster as authors), the same-seat denial says to relaunch and
    /// offers no reassign; while some other seat could review it, the reassign words stay.
    #[test]
    fn g19_the_same_seat_denial_asks_for_a_relaunch_when_no_seat_could_take_the_review() {
        let mut build = unit(1, StageKind::Build, PhaseRole::Creator, "g19-codex");
        build.authored_by = vec!["g19-claude".into(), "g19-codex".into()];
        let review = unit(2, StageKind::Review, PhaseRole::Evaluator, "g19-codex");
        let units = [build, review.clone()];
        let rel = super::evaluator_relation(&units, &review, Some(&[])).unwrap();
        assert!(rel.on_builder_seat);
        let two: Vec<String> = ["g19-claude", "g19-codex"]
            .iter()
            .map(|k| k.to_string())
            .collect();
        assert!(super::no_reassign_target(&units, &review, &two).is_some());
        // Through the wiring the gate uses, not the helper alone.
        let d = super::same_seat_denial(&units, &review, &rel, &two);
        assert_eq!(d.source, super::DENIAL_SOURCE_SAME_SEAT_EVALUATOR);
        assert!(
            d.reason.contains("relaunch with reduced assurance"),
            "{}",
            d.reason
        );
        assert!(
            !d.reason.contains("reassign it to a distinct"),
            "{}",
            d.reason
        );
        // A third family: a reassign target exists, so the words stay as they were.
        let mut three = two.clone();
        three.push("g19-pi".into());
        assert_eq!(super::no_reassign_target(&units, &review, &three), None);
        assert!(super::same_seat_denial(&units, &review, &rel, &three)
            .reason
            .contains("reassign it to a distinct signed-in seat"));
    }

    /// core#1997: a two-helper run whose evaluator and judge are real seats, but whose team
    /// council seated stand-in voters (or a monitor ran on a stand-in binding), never reads
    /// `independent`: the gate and the delivery read `mixed`, and their legacy projection drops the
    /// independent checks, as for a stood-in role. Without a team stand-in both read independent.
    #[test]
    fn a_team_stand_in_makes_the_gate_and_the_delivery_mixed_1997() {
        use crate::team::events as tev;
        use wicked_apps_core::ToNode;
        let build = unit(1, StageKind::Build, PhaseRole::Creator, "sj-claude");
        let review = unit(2, StageKind::Review, PhaseRole::Evaluator, "sj-codex");
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        crate::domain::put_nodes(&mut store, &[build.to_node(), review.to_node()]).unwrap();
        let mut run = crate::standin::LaunchStandIn {
            review_models: Default::default(),
            aware: true,
            consent: Some(crate::standin::StandInConsent {
                scope: crate::standin::SCOPE_JOB.into(),
                by: "operator".into(),
                at: 1,
                via: "launch".into(),
            }),
            ..Default::default()
        }
        .apply(crate::assurance::RunAssurance::default());
        // (core#1997) The run's team bindings as the engine mints them (`standin::fill`, the call
        // `stand_in_gate::reserve_team` makes): a council of three (`sj-claude~1..3`) and then a
        // monitor (`sj-claude~4`) on the one base, scoped to the review unit.
        for (role, need) in [
            (crate::standin::Role::Council, 3),
            (crate::standin::Role::Monitor, 1),
        ] {
            let crate::standin::Fill::Seats { stand_ins, .. } =
                crate::standin::fill(crate::standin::FillRequest {
                    role,
                    need,
                    real: Vec::new(),
                    bases: vec!["sj-claude".into()],
                    builder_model: None,
                    authorized: run.stand_in.is_some(),
                    reason: crate::standin::Reason::OnlyOneHelper {
                        cli: "sj-claude".into(),
                    },
                    scope: crate::standin::BindingScope {
                        ord: Some(2),
                        ..Default::default()
                    },
                    taken: &run.stand_ins,
                })
            else {
                panic!("the run mints its team stand-ins");
            };
            run.stand_ins.extend(stand_ins);
        }
        let verdict = crate::validator::AgentVerdict {
            pass: true,
            reasoning: "ok".into(),
            judge_cli: Some("sj-claude".into()),
            judge_distinct: Some(true),
            seat_failure: None,
            judge_fallback: None,
        };
        let facts = || super::GateFacts {
            own_observed: Some(&[]),
            pinned: None,
            checks: None,
            checks_waived: None,
            judge: Some(&verdict),
            judge_skipped: None,
            judge_not_due: (crate::assurance::SKIP_NOT_APPLICABLE, String::new()),
            rules: None,
            eval_ran: true,
            eval_error: None,
            qe: None,
            tree: None,
        };
        // The council's ruling as the product writes it (`team::events::dispute_of`).
        let dispute = tev::dispute_of(&tev::CouncilRuled {
            subject: tev::subject_finding(1),
            verdict: crate::team::Verdict::Yes,
            reason: None,
            task_id: Some("task-1".into()),
            consensus: true,
            agreement_pct: 100,
            dissent: vec![],
            returned: 3,
            seated: 3,
            seats: vec![
                "sj-claude~1".into(),
                "sj-claude~2".into(),
                "sj-claude~3".into(),
            ],
            seed: Some(1),
            eligible: Vec::new(),
            ballots_in: None,
            detail: None,
        });
        let finding = crate::team::LedgerFinding {
            finding: crate::team::Finding {
                finding_id: "f1".into(),
                monitor_id: "m1".into(),
                seat: "sj-claude".into(),
                severity: crate::team::Severity::High,
                path: "src/a.rs".into(),
                line: 1,
                evidence: "e".into(),
                claim: "c".into(),
                suggestion: None,
                tree: "t".into(),
                in_diff: true,
                checkpoint_seq: 0,
                anchor: String::new(),
                carried_from_attempt: None,
                target: Default::default(),
            },
            final_line: None,
            corroborated_by: vec![],
            delivery: crate::team::LedgerDelivery::Injected,
            status: crate::team::FindingStatus::Declined,
            worker_reason: None,
            monitor_reply: None,
            dispute: Some(dispute),
        };
        let teamed = |monitors: Vec<crate::team::LedgerMonitor>, findings| {
            let mut u = review.clone();
            let mut stamp =
                crate::domain::UnitTeamSnapshot::stamped(tev::Transport::Bus, None, None);
            stamp.ledger = Some(crate::team::TeamLedger::new(
                crate::team::FinalPass::Completed,
                monitors,
                findings,
                Default::default(),
            ));
            u.team = Some(stamp);
            u
        };
        let mut session: crate::domain::AgentSession = serde_json::from_value(serde_json::json!({
            "id": "r", "workflow_id": "wf", "problem": "p",
            "entity_mode": "shared", "clis": [], "status": "executing"
        }))
        .unwrap();
        session.assurance = run.clone();
        let delivered = |u: &crate::domain::WorkUnit| {
            let gate = super::gate_receipt(&store, "r", u, &run, 1, facts());
            let mut carried = u.clone();
            carried.assurance = Some(gate.clone());
            let delivery = crate::deliver_lift::delivery_receipt(&session, &[carried]);
            (gate, delivery)
        };
        // All real: independent at the gate and at delivery, both checks ran. A real monitor is a
        // record of its own and changes nothing (codex r1).
        let (gate, delivery) = delivered(&teamed(
            vec![crate::team::LedgerMonitor {
                monitor_id: "m1".into(),
                seat: "sj-codex".into(),
                batches: 1,
                status: crate::team::MonitorStatus::Completed,
                error: None,
            }],
            vec![],
        ));
        for r in [&gate, &delivery] {
            let monitor = team_records(r, "monitor");
            assert_eq!(monitor.len(), 1, "{monitor:?}");
            assert_eq!(monitor[0].filled, crate::assurance::FILLED_REAL);
        }
        assert_eq!(
            gate.independence.as_deref(),
            Some(crate::assurance::INDEPENDENT)
        );
        assert_eq!(
            delivery.independence.as_deref(),
            Some(crate::assurance::INDEPENDENT)
        );
        assert!(gate
            .ran
            .iter()
            .any(|i| i == crate::assurance::DISTINCT_EVALUATOR));
        // A stand-in council decided a dispute: mixed, and no independent check reads `ran`.
        for u in [
            teamed(vec![], vec![finding.clone()]),
            teamed(
                vec![crate::team::LedgerMonitor {
                    monitor_id: "m1".into(),
                    seat: "sj-claude~4".into(),
                    batches: 1,
                    status: crate::team::MonitorStatus::Completed,
                    error: None,
                }],
                vec![],
            ),
        ] {
            let (gate, delivery) = delivered(&u);
            assert_eq!(
                gate.independence.as_deref(),
                Some(crate::assurance::INDEPENDENCE_MIXED)
            );
            assert_eq!(
                delivery.independence.as_deref(),
                Some(crate::assurance::INDEPENDENCE_MIXED)
            );
            for r in [&gate, &delivery] {
                assert!(!r
                    .ran
                    .iter()
                    .any(|i| i == crate::assurance::DISTINCT_EVALUATOR
                        || i == crate::assurance::JUDGE));
                assert!(r
                    .skipped
                    .iter()
                    .any(|k| k.instrument == crate::assurance::DISTINCT_EVALUATOR
                        && k.reason == crate::assurance::SKIP_STAND_IN));
            }
            assert_eq!(gate.evaluator, None);
            assert_eq!(gate.judge, None);
            // (core#1997) Each team role that took part is a role record of its own, at the gate
            // and at delivery: its binding, its unit, and what it decided on.
            let council = !u
                .team
                .as_ref()
                .unwrap()
                .ledger
                .as_ref()
                .unwrap()
                .findings
                .is_empty();
            let (role, seats, subject): (&str, &[&str], &str) = if council {
                (
                    "council",
                    &["sj-claude~1", "sj-claude~2", "sj-claude~3"],
                    "finding:f1",
                )
            } else {
                ("monitor", &["sj-claude~4"], "monitor:m1")
            };
            for r in [&gate, &delivery] {
                let team = team_records(r, role);
                assert_eq!(team.len(), seats.len(), "{role}: {team:?}");
                for (rec, seat) in team.iter().zip(seats) {
                    assert_eq!(rec.seat.as_deref(), Some(*seat));
                    assert_eq!(rec.filled, crate::assurance::FILLED_STAND_IN);
                    assert_eq!(rec.state, crate::standin::STATE_ANSWERED);
                    assert_eq!(rec.ord, Some(2));
                    assert_eq!(rec.subject.as_deref(), Some(subject));
                    let stamp = rec.stand_in.as_ref().expect("the binding's stamp");
                    assert_eq!(stamp.base, "sj-claude");
                }
            }
        }
        // A gate cut before the team was read (it says independent) still delivers mixed: the
        // delivery reads the unit's own ledger, never the gate's reading alone.
        let old_gate = super::gate_receipt(&store, "r", &teamed(vec![], vec![]), &run, 1, facts());
        let mut carried = teamed(
            vec![crate::team::LedgerMonitor {
                monitor_id: "m1".into(),
                seat: "sj-claude~4".into(),
                batches: 1,
                status: crate::team::MonitorStatus::Completed,
                error: None,
            }],
            vec![],
        );
        carried.assurance = Some(old_gate);
        let delivery = crate::deliver_lift::delivery_receipt(&session, &[carried]);
        assert_eq!(
            delivery.independence.as_deref(),
            Some(crate::assurance::INDEPENDENCE_MIXED)
        );
        assert_eq!(
            team_records(&delivery, "monitor").len(),
            1,
            "the delivery records the monitor off the unit's own ledger"
        );
        // (codex r1) A unit with no ledger left delivers the councils its gate recorded, though
        // that gate predates team role records; a member-step council keeps the attempt its
        // review judged.
        let mut gate = super::gate_receipt(
            &store,
            "r",
            &teamed(vec![], vec![finding.clone()]),
            &run,
            1,
            facts(),
        );
        gate.roles.as_mut().unwrap().retain(|x| x.role != "council");
        let mut ledgerless = review.clone();
        ledgerless.assurance = Some(gate);
        ledgerless.member_step = Some(crate::domain::MemberStepState {
            reviews: vec![crate::team::StepReviewRecord {
                step_id: "s1".into(),
                reviewed_attempt: 0,
                verdict: crate::team::events::StepVerdict::Rejected,
                to: None,
                reason: "r".into(),
                held: Some(true),
                member_reason: None,
                dispute: finding.dispute.clone(),
            }],
            ..Default::default()
        });
        let delivery = crate::deliver_lift::delivery_receipt(&session, &[ledgerless]);
        let council = team_records(&delivery, "council");
        let on = |subject: &str| {
            council
                .iter()
                .filter(|r| r.subject.as_deref() == Some(subject))
                .map(|r| r.attempt)
                .collect::<Vec<_>>()
        };
        assert_eq!(on("council:0"), vec![Some(1); 3], "{council:?}");
        assert!(on("finding:f1").is_empty(), "{council:?}");
        assert_eq!(on("step:s1:0"), vec![Some(0); 3], "{council:?}");
        assert_eq!(
            delivery.independence.as_deref(),
            Some(crate::assurance::INDEPENDENCE_MIXED)
        );
        // (codex r2) A ledgerless unit whose gate already has its council records delivers each
        // voter once, under the gate's own subject.
        let mut ledgerless = review.clone();
        ledgerless.assurance = Some(super::gate_receipt(
            &store,
            "r",
            &teamed(vec![], vec![finding.clone()]),
            &run,
            1,
            facts(),
        ));
        let delivery = crate::deliver_lift::delivery_receipt(&session, &[ledgerless]);
        let council = team_records(&delivery, "council");
        assert_eq!(council.len(), 3, "{council:?}");
        assert!(council
            .iter()
            .all(|r| r.subject.as_deref() == Some("finding:f1")));
    }

    /// The role records a receipt keeps for one team role, in seat order.
    fn team_records<'a>(
        r: &'a crate::assurance::AssuranceReceipt,
        role: &str,
    ) -> Vec<&'a crate::assurance::RoleRecord> {
        let mut v: Vec<&crate::assurance::RoleRecord> = r
            .roles
            .iter()
            .flatten()
            .filter(|x| x.role == role)
            .collect();
        v.sort_by(|a, b| a.seat.cmp(&b.seat));
        v
    }

    /// T-R5 (the receipt, DES-STANDIN-001 §5.1): a stand-in judge's PASS is never `ran` for the
    /// judge; the legacy projection has no judge seat and a `stand_in` skip, and the canonical role
    /// says a stand-in filled it. A `~` key the run never recorded is read as an ordinary seat.
    #[test]
    fn a_stand_in_judge_is_projected_conservatively_on_the_receipt() {
        use wicked_apps_core::ToNode;
        let build = unit(1, StageKind::Build, PhaseRole::Creator, "sj-claude");
        let review = unit(2, StageKind::Review, PhaseRole::Evaluator, "sj-codex");
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        crate::domain::put_nodes(&mut store, &[build.to_node(), review.to_node()]).unwrap();
        let mut run = crate::standin::LaunchStandIn {
            review_models: Default::default(),
            aware: true,
            consent: Some(crate::standin::StandInConsent {
                scope: crate::standin::SCOPE_JOB.into(),
                by: "operator".into(),
                at: 1,
                via: "launch".into(),
            }),
            ..Default::default()
        }
        .apply(crate::assurance::RunAssurance::default());
        let mut review_pinned = review.clone();
        review_pinned.validator = Some(crate::validator::DeterministicValidator {
            criterion: "c".into(),
            script: "true".into(),
            approved: true,
        });
        review_pinned.assigned_cli = Some("sj-claude".into());
        let b =
            crate::standin::judge_answered(&run, &review_pinned, 1, &[], &[], &[], "sj-claude~1")
                .expect("the run's own offer");
        run.stand_ins.push(b);
        let verdict = crate::validator::AgentVerdict {
            pass: true,
            reasoning: "ok".into(),
            judge_cli: Some("sj-claude~1".into()),
            judge_distinct: Some(false),
            seat_failure: None,
            judge_fallback: None,
        };
        let facts = |judge| super::GateFacts {
            own_observed: Some(&[]),
            pinned: None,
            checks: None,
            checks_waived: None,
            judge,
            judge_skipped: None,
            judge_not_due: (crate::assurance::SKIP_NOT_APPLICABLE, String::new()),
            rules: None,
            eval_ran: false,
            eval_error: None,
            qe: None,
            tree: None,
        };
        let receipt = super::gate_receipt(&store, "r", &review, &run, 1, facts(Some(&verdict)));
        assert_eq!(receipt.judge, None);
        assert!(!receipt.ran.iter().any(|i| i == crate::assurance::JUDGE));
        let skip = receipt
            .skipped
            .iter()
            .find(|s| s.instrument == crate::assurance::JUDGE)
            .expect("the judge's skip");
        assert_eq!(skip.reason, crate::assurance::SKIP_STAND_IN);
        let roles = receipt.roles.expect("an aware run's receipt is canonical");
        assert!(roles
            .iter()
            .any(|r| r.role == "judge" && r.filled == crate::assurance::FILLED_STAND_IN));
        assert_eq!(
            receipt.independence.as_deref(),
            Some(crate::assurance::INDEPENDENCE_MIXED),
            "a real evaluator and a stand-in judge"
        );
        // The whole receipt is projected: the real evaluator is not `ran` either, and its seat is
        // null, so no reader on main reads an independent check off it.
        assert!(!receipt
            .ran
            .iter()
            .any(|i| i == crate::assurance::DISTINCT_EVALUATOR));
        assert!(receipt.skipped.iter().any(|s| {
            s.instrument == crate::assurance::DISTINCT_EVALUATOR
                && s.reason == crate::assurance::SKIP_STAND_IN
        }));
        assert_eq!(receipt.evaluator, None);
        // A key the run never recorded is no judge (fail closed): an error skip and an unfilled
        // obligation, never `ran`.
        let mut forged = verdict.clone();
        forged.judge_cli = Some("sj-claude~9".into());
        let receipt = super::gate_receipt(&store, "r", &review, &run, 1, facts(Some(&forged)));
        assert_eq!(receipt.judge, None);
        assert!(!receipt.ran.iter().any(|i| i == crate::assurance::JUDGE));
        assert!(receipt.skipped.iter().any(|s| {
            s.instrument == crate::assurance::JUDGE && s.reason == crate::assurance::SKIP_ERROR
        }));
        assert!(receipt
            .roles
            .expect("canonical")
            .iter()
            .any(|r| r.role == "judge" && r.filled == crate::assurance::FILLED_NONE));
    }

    /// (core#1944) The rule check's judge stand-in on the receipt: a row the run's own judge
    /// stand-in ruled is the canonical `rule_judge` role, filled by that stand-in and labelled "stood
    /// in for the rule check". A `~` key the run never recorded adds no role (fail closed).
    #[test]
    fn a_rule_check_by_the_judge_stand_in_is_a_stand_in_rule_judge_on_the_receipt() {
        use wicked_apps_core::ToNode;
        let build = unit(1, StageKind::Build, PhaseRole::Creator, "rj-claude");
        let mut review = unit(2, StageKind::Review, PhaseRole::Evaluator, "rj-claude");
        review.assigned_cli = Some("rj-claude".into());
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        crate::domain::put_nodes(&mut store, &[build.to_node(), review.to_node()]).unwrap();
        let mut run = crate::standin::LaunchStandIn {
            review_models: Default::default(),
            aware: true,
            consent: Some(crate::standin::StandInConsent {
                scope: crate::standin::SCOPE_JOB.into(),
                by: "operator".into(),
                at: 1,
                via: "launch".into(),
            }),
            ..Default::default()
        }
        .apply(crate::assurance::RunAssurance::default());
        let b = crate::standin::judge_answered(&run, &review, 1, &[], &[], &[], "rj-claude~1")
            .expect("the run's own offer");
        run.stand_ins.push(b);
        let rules = |judge: &str| crate::rule_check::RuleCheckReport {
            rows: vec![crate::rule_check::RuleVerdict {
                rule_id: "POL-2101".into(),
                status: crate::rule_check::RuleStatus::Kept,
                how: crate::rule_check::RuleHow::Judge,
                reason: "kept".into(),
                judge: Some(judge.into()),
                ..Default::default()
            }],
            seats: vec![judge.into()],
            calls: 1,
            ..Default::default()
        };
        let facts = |rules| super::GateFacts {
            own_observed: Some(&[]),
            pinned: None,
            checks: None,
            checks_waived: None,
            judge: None,
            judge_skipped: None,
            judge_not_due: (crate::assurance::SKIP_NOT_APPLICABLE, String::new()),
            rules,
            eval_ran: false,
            eval_error: None,
            qe: None,
            tree: None,
        };
        let report = rules("rj-claude~1");
        let receipt = super::gate_receipt(&store, "r", &review, &run, 1, facts(Some(&report)));
        let roles = receipt.roles.expect("an aware run's receipt is canonical");
        let rj = roles
            .iter()
            .find(|r| r.role == "rule_judge")
            .expect("the rule judge's role");
        assert_eq!(rj.filled, crate::assurance::FILLED_STAND_IN);
        assert_eq!(rj.seat.as_deref(), Some("rj-claude~1"));
        let label = &rj.stand_in.as_ref().expect("the stand-in's stamp").label;
        assert!(label.contains("stood in for the rule check"), "{label}");
        assert_eq!(receipt.rules.len(), 1);
        // A key the run never recorded is no stand-in: no role is claimed for it.
        let forged = rules("rj-claude~9");
        let receipt = super::gate_receipt(&store, "r", &review, &run, 1, facts(Some(&forged)));
        assert!(!receipt
            .roles
            .expect("canonical")
            .iter()
            .any(|r| r.role == "rule_judge" && r.filled == crate::assurance::FILLED_STAND_IN));
    }

    #[test]
    fn a_refused_delivery_saves_the_rule_judge_and_cache_spends_no_new_slot() {
        use crate::rule_check::{RuleCheckReport, RuleHow, RuleOrigin, RuleStatus, RuleVerdict};
        use crate::standin as si;
        use wicked_apps_core::ToNode;
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        let build = unit(1, StageKind::Build, PhaseRole::Creator, "rj-claude");
        let mut deliver = WorkUnit::pending("r:deliver", "r", 2, "deliver");
        deliver.tool_cmd = Some(vec!["true".into()]);
        let mut s = crate::actor::sessions_detail_fold_tests::session("r");
        s.unit_ix = 1;
        s.clis = vec!["rj-claude".into()];
        s.assurance = si::LaunchStandIn {
            aware: true,
            consent: Some(si::StandInConsent {
                scope: si::SCOPE_JOB.into(),
                by: "operator".into(),
                at: 1,
                via: "launch".into(),
            }),
            ..Default::default()
        }
        .apply(Default::default());
        crate::domain::put_nodes(
            &mut store,
            &[s.to_node(), build.to_node(), deliver.to_node()],
        )
        .unwrap();
        let mut events = Vec::new();
        let mut check = |attempt: u32, calls: u32, how: RuleHow, key: &str| {
            let evidence = crate::workflow::UnitEvidence {
                rule_check: Some(RuleCheckReport {
                    rows: vec![
                        RuleVerdict {
                            rule_id: "R1".into(),
                            how,
                            origin: Some(RuleOrigin::Judge),
                            judge: Some(key.into()),
                            status: RuleStatus::Kept,
                            ..Default::default()
                        },
                        RuleVerdict {
                            rule_id: "R2".into(),
                            status: RuleStatus::Unchecked,
                            ..Default::default()
                        },
                    ],
                    seats: vec![format!("rj-claude~{}", attempt + 1)],
                    calls,
                    ..Default::default()
                }),
                ..Default::default()
            };
            let folded = super::fold_stand_in_judges(
                &mut store,
                "r",
                &deliver,
                attempt,
                None,
                None,
                &evidence,
                &mut s.assurance,
                &mut |e| events.push(e),
            )
            .unwrap();
            let report = folded.rule_check.as_ref().unwrap();
            assert_eq!(report.rows[1].status, RuleStatus::Unchecked);
            report.rows[0].how
        };
        assert_eq!(check(0, 1, RuleHow::Judge, "rj-claude~1"), RuleHow::Judge);
        assert_eq!(check(1, 0, RuleHow::Cache, "rj-claude~1"), RuleHow::Cache);
        assert_eq!(check(1, 0, RuleHow::Cache, "rj-claude~9"), RuleHow::None);
        assert_eq!(events.len(), 1);
        let saved = crate::domain::get_session(&store, "r").unwrap().unwrap();
        assert_eq!(saved.assurance.stand_ins, s.assurance.stand_ins);
        assert_eq!(saved.assurance.stand_ins.len(), 1);
        let actual = &saved.assurance.stand_ins[0];
        assert_eq!(actual.key, "rj-claude~1");
        assert_eq!(actual.role, si::Role::RuleJudge);
        assert_eq!(actual.state, si::STATE_ANSWERED);
        assert_eq!((actual.ord, actual.attempt), (Some(2), Some(0)));
    }

    /// (core#1944) The fold records the judge stand-in the rule check ran on, read from the seats it
    /// drew (never a row's judge, which may be a cached verdict's from an earlier attempt); the
    /// semantic judge's own stand-in key comes first (both take the one offer).
    #[test]
    fn the_fold_records_the_judge_stand_in_the_rule_check_took() {
        let row = |judge: Option<&str>| crate::rule_check::RuleVerdict {
            rule_id: "R1".into(),
            how: crate::rule_check::RuleHow::Judge,
            judge: judge.map(str::to_string),
            ..Default::default()
        };
        // A cached row ruled by an earlier attempt's stand-in, and this attempt's on `claude~3`.
        let report = crate::rule_check::RuleCheckReport {
            rows: vec![row(Some("claude~2")), row(Some("claude~3"))],
            seats: vec!["claude~3".into()],
            calls: 1,
            ..Default::default()
        };
        assert_eq!(
            super::stand_in_judge_keys(None, Some(&report)),
            ["claude~3"]
        );
        // Seated, and it ruled nothing: still the key (it took part, and failed).
        let failed = crate::rule_check::RuleCheckReport {
            seats: vec!["claude~3".into()],
            calls: 1,
            ..Default::default()
        };
        assert_eq!(
            super::stand_in_judge_keys(None, Some(&failed)),
            ["claude~3"]
        );
        assert!(!super::rule_stand_in_ruled(&failed, "claude~3"));
        // Offered and never asked (every rule settled by fact, cache or skip): not a participant.
        let unasked = crate::rule_check::RuleCheckReport {
            seats: vec!["claude~3".into()],
            ..Default::default()
        };
        assert!(super::stand_in_judge_keys(None, Some(&unasked)).is_empty());
        assert!(super::rule_stand_in_ruled(&report, "claude~3"));
        let real = crate::rule_check::RuleCheckReport {
            rows: vec![row(Some("codex")), row(Some("claude~2"))],
            seats: vec!["codex".into()],
            ..Default::default()
        };
        assert!(super::stand_in_judge_keys(None, Some(&real)).is_empty());
        // (core#1949) POL-2101's record part ruled by the stand-in once the change's real judge
        // was lost: the stand-in took part in the row, so the fold records it, and a run that does
        // not hold it voids the row.
        let split = crate::rule_check::RuleCheckReport {
            rows: vec![crate::rule_check::RuleVerdict {
                record_judge: Some("claude~3".into()),
                status: crate::rule_check::RuleStatus::Kept,
                ..row(Some("codex"))
            }],
            seats: vec!["codex".into(), "claude~3".into()],
            calls: 2,
            ..Default::default()
        };
        assert!(super::rule_stand_in_ruled(&split, "claude~3"));
        assert_eq!(super::stand_in_row_keys(&split), ["claude~3"]);
        let mut voided = split.clone();
        super::drop_unrecorded_stand_ins(&mut voided, &|_| false);
        assert_eq!(
            voided.rows[0].status,
            crate::rule_check::RuleStatus::Unchecked
        );
        assert_eq!(voided.rows[0].record_judge, None);
        let verdict = crate::validator::AgentVerdict {
            pass: true,
            reasoning: "ok".into(),
            judge_cli: Some("claude~2".into()),
            judge_distinct: Some(false),
            seat_failure: None,
            judge_fallback: None,
        };
        assert_eq!(
            super::stand_in_judge_keys(Some(&verdict), Some(&real)),
            ["claude~2"]
        );
        // Both, each once, the semantic judge's first: the fold records the one that is the offer.
        assert_eq!(
            super::stand_in_judge_keys(Some(&verdict), Some(&report)),
            ["claude~2", "claude~3"]
        );
        let same = crate::rule_check::RuleCheckReport {
            seats: vec!["claude~2".into()],
            calls: 1,
            ..Default::default()
        };
        assert_eq!(
            super::stand_in_judge_keys(Some(&verdict), Some(&same)),
            ["claude~2"]
        );
    }

    #[test]
    fn an_unobserved_evaluator_is_not_denied_on_last_seen_at_the_gate() {
        use wicked_apps_core::ToNode;

        // (core#1540) An earlier launch sharing the author provider is only a seat-selection hint.
        let provider = format!("gate-fact-{}:443", uuid::Uuid::new_v4());
        let mut build = unit(1, StageKind::Build, PhaseRole::Creator, "gate-fact-author");
        build.observed_providers = vec![provider.clone()];
        let review = unit(
            2,
            StageKind::Review,
            PhaseRole::Evaluator,
            "gate-fact-reviewer",
        );
        let units = [build, review.clone()];
        crate::observed_provider::record_receipt(
            "gate-fact-reviewer",
            Some(vec![provider.clone()]),
        );
        crate::observed_provider::record_receipt("gate-fact-reviewer", None);
        let evidence = crate::workflow::UnitEvidence::default();
        assert!(
            super::evaluator_relation(&units, &review, None)
                .unwrap()
                .on_builder_seat
        );
        let gate_observed = evidence.observed_providers.as_deref().or(Some(&[]));
        let rel = super::evaluator_relation(&units, &review, gate_observed).unwrap();
        assert!(!rel.on_builder_seat);
        assert!(rel.conflict.is_none());
        let mut store = wicked_apps_core::open_store(Some(":memory:")).unwrap();
        crate::domain::put_nodes(&mut store, &[units[0].to_node(), review.to_node()]).unwrap();
        let receipt = super::gate_receipt(
            &store,
            "r",
            &review,
            &crate::assurance::RunAssurance::default(),
            1,
            super::GateFacts {
                own_observed: gate_observed,
                pinned: None,
                checks: None,
                checks_waived: None,
                judge: None,
                judge_skipped: None,
                judge_not_due: (crate::assurance::SKIP_NOT_APPLICABLE, String::new()),
                rules: None,
                eval_ran: false,
                eval_error: None,
                qe: None,
                tree: None,
            },
        );
        assert!(receipt
            .ran
            .iter()
            .any(|i| i == crate::assurance::DISTINCT_EVALUATOR));
        assert!(!receipt
            .skipped
            .iter()
            .any(|s| s.instrument == crate::assurance::DISTINCT_EVALUATOR));
        let observed = [provider];
        assert!(
            super::evaluator_relation(&units, &review, Some(&observed))
                .unwrap()
                .on_builder_seat
        );
        let mut on_author = review;
        on_author.assigned_cli = Some("gate-fact-author".into());
        assert!(
            super::evaluator_relation(&units, &on_author, gate_observed)
                .unwrap()
                .on_builder_seat
        );
        crate::observed_provider::take_receipts();
    }

    #[test]
    fn evaluator_on_another_key_calling_the_authors_provider_is_not_distinct() {
        let mut build = unit(1, StageKind::Build, PhaseRole::Creator, "codex");
        build.observed_providers = vec!["chatgpt.com:443".into()];
        let review = unit(2, StageKind::Review, PhaseRole::Evaluator, "claude");
        let units = [build, review.clone()];
        let observed = vec!["chatgpt.com:443".into()];
        assert_eq!(super::work_author_providers(&units, 2), observed);
        let rel = super::evaluator_relation(&units, &review, Some(&observed)).unwrap();
        assert!(rel.on_builder_seat);
        let denial = rel.denial(&review, None);
        assert_eq!(denial.source, super::DENIAL_SOURCE_SAME_SEAT_EVALUATOR);
        assert!(denial.reason.contains("observed calling `chatgpt.com:443`"));
        assert!(denial.reason.contains("`codex`"));
    }
}

#[cfg(test)]
mod stand_in_hold_words_tests {
    use super::{is_qe_stand_in_hold, judge_stand_in_hold_reason, qe_stand_in_hold_reason};
    use crate::domain::{UnitDenial, WorkUnit};

    /// (core#1930 F7) The stand-in gate prompt shows a hold's reason as written, so the holds
    /// read as a person's sentence: a capital first word, no engine token.
    #[test]
    fn the_stand_in_holds_read_as_a_persons_sentence_in_the_gate_prompt() {
        let unit = WorkUnit::pending("r:3", "r", 3, "review");
        let qe = crate::actor::stand_in_gate::prompt(
            &unit,
            &qe_stand_in_hold_reason("no isolated QE reviewer could run"),
            "",
        );
        assert_eq!(
            qe,
            "Unit 3: it is held before it runs. The job needs a QE review of its evidence, and \
             no helper that did not build the work can do it: no isolated QE reviewer could run. \
             Use a stand-in (for this job, or for every job), sign another helper in and approve \
             to retry, or reject to stop the run"
        );
        let judge = crate::actor::stand_in_gate::prompt(
            &unit,
            &judge_stand_in_hold_reason("no distinct seat"),
            "",
        );
        assert!(
            judge.contains(
                "The job needs a judge, and no helper that did not build the work can be it: \
                 no distinct seat."
            ),
            "{judge}"
        );
        for words in [qe, judge] {
            assert!(
                !words.contains("qe_acceptance") && !words.contains("(judge)"),
                "{words}"
            );
        }
    }

    /// A QE hold an engine wrote before core#1930 is still the QE layer's.
    #[test]
    fn a_qe_hold_in_the_words_before_core_1930_is_still_the_qe_layers() {
        let hold =
            |reason: String| UnitDenial::new(crate::standin::DENIAL_SOURCE_STAND_IN_NEEDED, reason);
        assert!(is_qe_stand_in_hold(&hold(qe_stand_in_hold_reason("x"))));
        assert!(is_qe_stand_in_hold(&hold(
            "the run requires QE acceptance (qe_acceptance) and no helper that did not build \
             the work can review its evidence: x"
                .into()
        )));
        assert!(!is_qe_stand_in_hold(&hold(judge_stand_in_hold_reason("x"))));
    }
}

#[cfg(test)]
mod denials_behind_tests {
    use super::{denials_behind_after_fold, standing_denials, FoldRefresh, PriorFold};
    use crate::domain::UnitDenial;

    fn d(source: &str) -> UnitDenial {
        UnitDenial::new(source, format!("{source} denied"))
    }
    fn sources(v: &Option<Vec<UnitDenial>>) -> Option<Vec<&str>> {
        v.as_ref()
            .map(|v| v.iter().map(|d| d.source.as_str()).collect())
    }
    /// An attempt whose seat ran (a retry, a rework); [`floor_only`] is one whose seat did not.
    fn refresh(floor_carried: bool, tree: &str, judge: bool, qe: bool) -> FoldRefresh {
        FoldRefresh {
            floor_carried,
            tree: Some(tree.into()),
            judge,
            qe,
            seat: true,
            rules: false,
        }
    }
    fn floor_only(tree: &str) -> FoldRefresh {
        FoldRefresh {
            seat: false,
            ..refresh(false, tree, false, false)
        }
    }

    /// xreview r4: input governance denied the attempt; the operator's `extend` re-runs only the
    /// checks (no seat, no fresh decisions log) on the same tree. The governance denial still
    /// stands behind the floor — and a re-judge alone (the judge answered, no seat) keeps it too.
    #[test]
    fn a_floor_only_rerun_keeps_every_seat_layer_denial() {
        let out = denials_behind_after_fold(
            Vec::new(),
            prior(
                Some(vec![d("input_governance")]),
                "repo_checks_timeout",
                "t1",
            ),
            floor_only("t1"),
        );
        assert_eq!(sources(&out), Some(vec!["input_governance"]));
        let rejudged = FoldRefresh {
            judge: true,
            ..floor_only("t1")
        };
        let out = denials_behind_after_fold(
            Vec::new(),
            prior(
                Some(vec![d("evaluator_verdict"), d("agent_validator")]),
                "repo_checks",
                "t1",
            ),
            rejudged,
        );
        assert_eq!(sources(&out), Some(vec!["evaluator_verdict"]));
        // A seat that ran again re-derives those layers from its own work.
        let out = denials_behind_after_fold(
            Vec::new(),
            prior(Some(vec![d("input_governance")]), "repo_checks", "t1"),
            refresh(false, "t1", false, false),
        );
        assert_eq!(sources(&out), Some(vec![]));
    }
    /// (codex r1 on b7-standin) The QE reviewer's `stand_in_needed` hold is the QE layer's: a
    /// same-tree attempt that re-ran only the QE review (the grant's re-dispatch, no judge due)
    /// clears it, and one that re-ran only the judge does not. The judge's own hold (same source)
    /// stays the judge layer's.
    #[test]
    fn a_qe_stand_in_hold_is_refreshed_by_the_qe_review_not_the_judge() {
        let qe_hold = UnitDenial::new(
            crate::standin::DENIAL_SOURCE_STAND_IN_NEEDED,
            super::qe_stand_in_hold_reason("no helper that did not build"),
        );
        let judge_hold = d(crate::standin::DENIAL_SOURCE_STAND_IN_NEEDED);
        let prior_with = |hold: &UnitDenial| PriorFold {
            behind: Some(vec![hold.clone()]),
            tree: Some("t1".into()),
        };
        let qe_only = FoldRefresh {
            qe: true,
            ..floor_only("t1")
        };
        let judge_only = FoldRefresh {
            judge: true,
            ..floor_only("t1")
        };
        assert!(standing_denials(&prior_with(&qe_hold), &qe_only).is_empty());
        assert_eq!(
            standing_denials(&prior_with(&qe_hold), &judge_only),
            vec![qe_hold.clone()]
        );
        assert_eq!(
            standing_denials(&prior_with(&judge_hold), &qe_only),
            vec![judge_hold.clone()]
        );
        assert!(standing_denials(&prior_with(&judge_hold), &judge_only).is_empty());
    }

    /// The record a previous fold left: what denied behind its winner, and the winner itself
    /// unless it was the floor (as the fold records it).
    fn prior(behind: Option<Vec<UnitDenial>>, winner: &str, tree: &str) -> PriorFold {
        let floor = winner == "repo_checks" || winner == "repo_checks_timeout";
        PriorFold {
            behind: behind.map(|mut b| {
                if !floor {
                    b.push(d(winner));
                }
                b
            }),
            tree: Some(tree.into()),
        }
    }

    /// xreview r2: the judge REJECTED with the floor; an operator retry re-runs the checks on the
    /// same tree but never the judge. Its REJECT still stands behind the floor.
    #[test]
    fn a_retry_that_does_not_re_ask_the_judge_keeps_its_reject() {
        let out = denials_behind_after_fold(
            Vec::new(),
            prior(Some(vec![d("agent_validator")]), "repo_checks", "t1"),
            refresh(false, "t1", false, false),
        );
        assert_eq!(sources(&out), Some(vec!["agent_validator"]));
    }

    /// The judge's REJECT WON the last fold (the floor passed then); a retry on the same tree whose
    /// flaky checks now fail keeps it — the floor itself is never carried "behind".
    #[test]
    fn a_reject_that_named_the_last_gate_is_kept_too_and_the_floor_is_never_behind() {
        let out = denials_behind_after_fold(
            Vec::new(),
            prior(Some(Vec::new()), "agent_validator", "t1"),
            refresh(false, "t1", false, false),
        );
        assert_eq!(sources(&out), Some(vec!["agent_validator"]));
        let out = denials_behind_after_fold(
            Vec::new(),
            prior(Some(vec![d("repo_checks_timeout")]), "repo_checks", "t1"),
            refresh(false, "t1", false, false),
        );
        assert_eq!(sources(&out), Some(vec![]));
    }

    /// A layer this fold DID ask again speaks for itself: a judge that ran now (and passed) clears
    /// its earlier REJECT; a QE reviewer that did not run keeps its earlier veto.
    #[test]
    fn a_re_asked_layer_replaces_its_earlier_word_and_an_unasked_one_keeps_it() {
        let earlier = Some(vec![d("agent_validator"), d("qe_review")]);
        let out = denials_behind_after_fold(
            Vec::new(),
            prior(earlier.clone(), "repo_checks", "t1"),
            refresh(false, "t1", true, false),
        );
        assert_eq!(sources(&out), Some(vec!["qe_review"]));
        // The same on a carried floor.
        let out = denials_behind_after_fold(
            Vec::new(),
            prior(earlier, "repo_checks", "t1"),
            refresh(true, "t1", true, false),
        );
        assert_eq!(sources(&out), Some(vec!["qe_review"]));
    }

    /// xreview r1: a carried floor (nothing re-ran) keeps every earlier layer; with no record of
    /// the last fold it keeps none (fail-closed: the override is refused).
    #[test]
    fn a_carried_floor_keeps_every_earlier_layer_or_records_unknown() {
        let out = denials_behind_after_fold(
            vec![d("input_governance")],
            prior(Some(vec![d("agent_validator")]), "repo_checks", "t1"),
            refresh(true, "t1", false, false),
        );
        assert_eq!(
            sources(&out),
            Some(vec!["input_governance", "agent_validator"])
        );
        let out = denials_behind_after_fold(
            Vec::new(),
            PriorFold {
                behind: None,
                tree: Some("t1".into()),
            },
            refresh(true, "t1", false, false),
        );
        assert_eq!(out, None);
    }

    /// #1062: a fresh QE word replaces a could-not-judge hold even when no executor seat ran.
    #[test]
    fn a_fresh_qe_review_clears_an_earlier_inconclusive_hold() {
        let out = denials_behind_after_fold(
            Vec::new(),
            prior(
                Some(vec![d(
                    crate::qe_acceptance::review::DENIAL_SOURCE_QE_INCONCLUSIVE,
                )]),
                "repo_checks",
                "t1",
            ),
            FoldRefresh {
                qe: true,
                ..floor_only("t1")
            },
        );
        assert_eq!(sources(&out), Some(vec![]));
    }

    /// A changed tree is new work: only this fold's own layers count.
    #[test]
    fn a_changed_tree_counts_only_this_fold() {
        let out = denials_behind_after_fold(
            Vec::new(),
            prior(Some(vec![d("agent_validator")]), "agent_validator", "t1"),
            refresh(false, "t2", false, false),
        );
        assert_eq!(sources(&out), Some(vec![]));
    }
}

#[cfg(test)]
mod denials_behind_unknown_tests {
    use super::{denials_behind_after_fold, FoldRefresh, PriorFold};
    use crate::domain::UnitDenial;

    /// xreview r3: a gate from before the record existed (the floor won, nothing recorded behind
    /// it) stays UNKNOWN through a floor-only retry on the same tree — the judge was not asked
    /// again — so the override stays refused. A fold on a changed tree, or a unit whose last fold
    /// passed, knows its own layers.
    #[test]
    fn unknown_history_stays_unknown_through_a_retry_that_does_not_re_ask_the_judge() {
        let unknown = || PriorFold {
            behind: None,
            tree: Some("t1".into()),
        };
        let at = |tree: &str, judge: bool| FoldRefresh {
            floor_carried: false,
            tree: Some(tree.into()),
            judge,
            qe: false,
            seat: true,
            rules: false,
        };
        assert_eq!(
            denials_behind_after_fold(Vec::new(), unknown(), at("t1", false)),
            None
        );
        // xreview r6: a legacy record whose floor named no tree stays unknown too.
        let no_tree = PriorFold {
            behind: None,
            tree: None,
        };
        let floor_only = FoldRefresh {
            seat: false,
            ..at("t1", false)
        };
        assert_eq!(
            denials_behind_after_fold(Vec::new(), no_tree, floor_only),
            None
        );
        // A new unit starts with a known, empty record.
        assert_eq!(
            crate::domain::WorkUnit::pending("r:u", "r", 1, "u").denials_behind,
            Some(Vec::new())
        );
        // xreview r7: a floor fix changed the tree, but no seat of the unit's own, judge or QE
        // reviewer looked at the new one: the earlier REJECT stands, and unknown stays unknown.
        let fixed = FoldRefresh {
            seat: false,
            ..at("t2", false)
        };
        let rejected = PriorFold {
            behind: Some(vec![UnitDenial::new("agent_validator", "REJECT")]),
            tree: Some("t1".into()),
        };
        assert_eq!(
            denials_behind_after_fold(Vec::new(), rejected, fixed)
                .map(|v| v.into_iter().map(|d| d.source).collect::<Vec<_>>()),
            Some(vec!["agent_validator".to_string()])
        );
        let fixed = FoldRefresh {
            seat: false,
            ..at("t2", false)
        };
        assert_eq!(
            denials_behind_after_fold(Vec::new(), unknown(), fixed),
            None
        );
        assert_eq!(
            denials_behind_after_fold(Vec::new(), unknown(), at("t2", true)),
            Some(Vec::new())
        );
        // A unit whose last fold PASSED records a known empty list; one never folded, nothing.
        let passed_last = PriorFold {
            behind: Some(Vec::new()),
            tree: Some("t1".into()),
        };
        assert_eq!(
            denials_behind_after_fold(Vec::new(), passed_last, at("t1", false)),
            Some(Vec::new())
        );
    }
}

#[cfg(test)]
mod fold_record_tests {
    use super::fold_record;
    use crate::domain::UnitDenial;

    /// xreview r7: output governance replaced the ranked winner (the judge's REJECT) in the gate's
    /// outcome; the record keeps both. The floor is never recorded, and a layer is recorded once
    /// even when `apply_unit` stamped its phase.
    #[test]
    fn governance_beside_the_judge_keeps_both_and_never_the_floor() {
        let judge = UnitDenial::new("agent_validator", "REJECT");
        let governance = UnitDenial::new("governance", "policy denied");
        let rec = fold_record(Some(governance.clone()), Some(judge.clone()), Vec::new());
        assert_eq!(rec, vec![governance, judge.clone()]);
        let stamped = UnitDenial {
            phase: Some("build".into()),
            ..judge.clone()
        };
        let floor = UnitDenial::new("repo_checks", "checks failed");
        let rec = fold_record(Some(stamped), Some(judge.clone()), vec![floor]);
        assert_eq!(rec, vec![judge]);
        assert!(
            fold_record(Some(UnitDenial::new("repo_checks", "x")), None, Vec::new()).is_empty()
        );
    }
}

/// (operator ruling 2026-10-20, core#1061 follow-on) Which denial behind a failed floor the
/// operator's judgment over that floor also answers: the judge's no-verdict hold, exactly as the
/// fold records it — and nothing else (fail-closed).
#[cfg(test)]
mod judge_absent_behind_floor_tests {
    use super::{
        agent_verdict_denial, denials_behind_after_fold, fold_record, judge_absent_behind_floor,
        FoldRefresh, PriorFold,
    };
    use crate::domain::{UnitDenial, DENIAL_SOURCE_JUDGE_UNAVAILABLE};

    fn verdict(pass: bool, seat_failure: Option<&str>) -> crate::validator::AgentVerdict {
        crate::validator::AgentVerdict {
            pass,
            reasoning: "agent validator could not run".into(),
            judge_cli: None,
            judge_distinct: None,
            seat_failure: seat_failure.map(str::to_string),
            judge_fallback: None,
        }
    }
    /// What the fold records behind a floor that won, from the judge's own word.
    fn recorded(v: &crate::validator::AgentVerdict) -> Vec<UnitDenial> {
        let (source, reason) = agent_verdict_denial(Some(v)).expect("a denial");
        let floor = UnitDenial::new(crate::repo_checks::DENIAL_SOURCE, "checks failed");
        fold_record(
            Some(UnitDenial {
                phase: Some("unit-6".into()),
                ..floor.clone()
            }),
            Some(floor),
            vec![UnitDenial::new(source, reason)],
        )
    }

    /// Run 2ebd9da2's shape: every eligible judge seat benched on quota, so no seat produced a
    /// verdict — the fold records `judge_unavailable` behind the floor, which is coverable. So is
    /// a judge that answered without a verdict, and the required judge's hold (no distinct seat).
    #[test]
    fn a_judge_no_verdict_behind_the_floor_is_coverable() {
        let benched = verdict(
            false,
            Some("copilot (benched for this run: recent quota_exhausted)"),
        );
        let rec = recorded(&benched);
        assert_eq!(rec.len(), 1, "{rec:?}");
        assert_eq!(rec[0].source, DENIAL_SOURCE_JUDGE_UNAVAILABLE);
        assert!(judge_absent_behind_floor(&rec[0]), "{rec:?}");
        let no_verdict = verdict(
            false,
            Some(&format!("agy ({})", crate::validator::JUDGE_NO_VERDICT)),
        );
        let rec = recorded(&no_verdict);
        assert!(judge_absent_behind_floor(&rec[0]), "{rec:?}");
        // The required judge's hold is built the same way (`UnitDenial::new`, same source).
        assert!(judge_absent_behind_floor(&UnitDenial::new(
            DENIAL_SOURCE_JUDGE_UNAVAILABLE,
            "the run requires a judge (judge) and none could run: no distinct seat",
        )));
        // A retry that did not re-ask the judge keeps the hold, still coverable.
        let kept = denials_behind_after_fold(
            Vec::new(),
            PriorFold {
                behind: Some(rec.clone()),
                tree: Some("t1".into()),
            },
            FoldRefresh {
                floor_carried: false,
                tree: Some("t1".into()),
                judge: false,
                qe: false,
                seat: false,
                rules: false,
            },
        )
        .expect("known");
        assert_eq!(kept, rec);
        assert!(kept.iter().all(judge_absent_behind_floor));
    }

    /// A judge that RULED REJECT is `agent_validator`, never coverable — however its reasoning reads.
    #[test]
    fn a_judge_reject_with_a_verdict_is_never_coverable() {
        let mut reject = verdict(false, None);
        reject.reasoning = "no eligible seat produced a verdict (judge_unavailable)".into();
        let rec = recorded(&reject);
        assert_eq!(rec[0].source, "agent_validator");
        assert!(!judge_absent_behind_floor(&rec[0]), "{rec:?}");
    }

    /// Every other source, and a `judge_unavailable` record in any other shape (a claim, a rule, a
    /// refused tool, a phase, trimmed findings — not what the fold records), is not coverable.
    #[test]
    fn every_other_denial_and_any_other_shape_is_not_coverable() {
        for source in [
            "agent_validator",
            "evaluator",
            "evaluator_verdict",
            "distinct_evaluator",
            "governance",
            "input_governance",
            "pinned_validator",
            "substance",
            "deliverables",
            "worktree_guard",
            "elicitation",
            "dead_seat",
            "consent",
            crate::qe_acceptance::review::DENIAL_SOURCE_QE_REVIEW,
            crate::qe_acceptance::review::DENIAL_SOURCE_QE_REVIEWER_UNAVAILABLE,
            crate::repo_checks::DENIAL_SOURCE,
            "",
            "JUDGE_UNAVAILABLE",
            "judge_unavailable ",
        ] {
            assert!(
                !judge_absent_behind_floor(&UnitDenial::new(source, "denied")),
                "{source:?}"
            );
        }
        let hold = UnitDenial::new(DENIAL_SOURCE_JUDGE_UNAVAILABLE, "no verdict");
        for other in [
            UnitDenial {
                claim_id: Some("boundary-deny:unit-6".into()),
                ..hold.clone()
            },
            UnitDenial {
                rule_ids: vec!["engine:pre-build-scope".into()],
                ..hold.clone()
            },
            UnitDenial {
                denied_tool: Some("Bash".into()),
                ..hold.clone()
            },
            UnitDenial {
                phase: Some("unit-6".into()),
                ..hold.clone()
            },
            UnitDenial {
                findings_trimmed: true,
                refused_before_run: Vec::new(),
                ..hold.clone()
            },
        ] {
            assert!(!judge_absent_behind_floor(&other), "{other:?}");
        }
    }
}

#[cfg(test)]
#[path = "pipeline_rule_check_tests.rs"]
mod rule_check_fold_tests;

#[cfg(test)]
mod operator_waiver_tests {
    use super::operator_waiver;
    use crate::repo_checks::{red_report, FloorRerunMode};

    /// core#1392: only the operator's `accept_partial` is labelled a waiver BY THE OPERATOR; a
    /// `targeted` re-run's replaced full suite (the targeted tests ran) and an ordinary floor are
    /// not, and the label says tests or checks by what was waived.
    #[test]
    fn only_an_accept_partial_waiver_is_labelled_the_operators() {
        let mut r = red_report(&["a"], None);
        assert_eq!(operator_waiver(&r), None, "nothing waived");
        r.waived = vec!["test".into()];
        r.rerun = Some(FloorRerunMode::Targeted);
        r.checks[0].name = "test_targeted".into();
        assert_eq!(operator_waiver(&r), None, "the targeted tests ran");
        // A report a daemon from before core#1392 stored: its targeted re-run ran no targeted
        // command, and the tests it waived are labelled the operator's when it carries.
        r.checks[0].name = "lint".into();
        assert_eq!(
            operator_waiver(&r).as_deref(),
            Some("tests waived by the operator (`targeted`, with no targeted command): test")
        );
        r.rerun = Some(FloorRerunMode::AcceptPartial);
        assert_eq!(
            operator_waiver(&r).as_deref(),
            Some("tests waived by the operator (`accept_partial`): test")
        );
        r.waived = vec!["test".into(), "lint".into()];
        assert_eq!(
            operator_waiver(&r).as_deref(),
            Some("checks waived by the operator (`accept_partial`): test, lint")
        );
    }
}

#[cfg(test)]
mod standing_first_tests {
    use super::standing_first;
    use crate::domain::{RefusedCall, UnitDenial};

    fn refusal(cmd: &str) -> UnitDenial {
        UnitDenial {
            refused_before_run: vec![RefusedCall {
                evaluator: "wicked-governance-boundary".into(),
                rule: "engine:estate-command-fence".into(),
                tool: Some("Bash".into()),
                command: Some(cmd.into()),
                reason: "estate-deny fence".into(),
                path: None,
                access: None,
            }],
            ..UnitDenial::new("input_governance", "refused")
        }
    }

    /// core#1562 — the executor's refused-calls-only denial never masks a QE reviewer turn's standing one (or the
    /// other way round), and two refused-only denials keep every refusal.
    #[test]
    fn a_standing_denial_wins_over_refused_calls_only() {
        let standing = UnitDenial::new("input_governance", "policy denied");
        assert_eq!(
            standing_first(Some(refusal("a")), Some(standing.clone())),
            Some(standing.clone())
        );
        assert_eq!(
            standing_first(Some(standing.clone()), Some(refusal("a"))),
            Some(standing.clone())
        );
        let both = standing_first(Some(refusal("a")), Some(refusal("b"))).unwrap();
        let cmds: Vec<_> = both
            .refused_before_run
            .iter()
            .filter_map(|r| r.command.as_deref())
            .collect();
        assert_eq!(cmds, vec!["a", "b"]);
        assert_eq!(standing_first(None, Some(refusal("a"))), Some(refusal("a")));
        assert_eq!(standing_first(Some(refusal("a")), None), Some(refusal("a")));
        assert_eq!(standing_first(None, None), None);
    }
}

#[cfg(test)]
mod changed_code_tests {
    use super::changed_code;
    use crate::worktree_guard::ChangedPath;

    #[test]
    fn stamp_tracks_code_non_code_unknown_and_sticky_code_changes() {
        let source = [ChangedPath {
            status: "M".into(),
            path: "src/lib.rs".into(),
        }];
        let tests = [ChangedPath {
            status: "A".into(),
            path: "tests/check.rs".into(),
        }];
        let docs = [ChangedPath {
            status: "M".into(),
            path: "README.md".into(),
        }];
        assert_eq!(
            changed_code(None, Some(true), Some(&source), false),
            Some(true)
        );
        assert_eq!(
            changed_code(None, Some(true), Some(&tests), true),
            Some(true)
        );
        assert_eq!(
            changed_code(None, Some(true), Some(&docs), false),
            Some(false)
        );
        assert_eq!(
            changed_code(None, Some(true), Some(&[]), false),
            Some(false)
        );
        assert_eq!(changed_code(None, Some(false), None, false), Some(false));
        assert_eq!(changed_code(None, Some(true), Some(&docs), true), None);
        assert_eq!(changed_code(None, Some(true), None, false), None);
        assert_eq!(changed_code(None, None, None, false), None);
        assert_eq!(changed_code(Some(false), None, None, false), None);
        assert_eq!(
            changed_code(Some(false), Some(true), Some(&source), false),
            Some(true)
        );
        assert_eq!(
            changed_code(Some(true), Some(false), Some(&docs), false),
            Some(true)
        );
        assert_eq!(changed_code(Some(true), None, None, false), Some(true));
    }
}
