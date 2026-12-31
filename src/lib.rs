//! wicked-core — the in-process composition runtime for the wicked-estate core services.
//!
//! One thread (the [`actor`]) owns the writable estate store; everything else holds a clonable
//! [`Core`] handle and talks to it via commands + a live event stream. This separates the
//! system-of-record (SQLite, single writer) from the orchestration seam (a command API + events),
//! so consumers (agent, UI, MCP) stop re-opening and racing on the shared file. See `DESIGN.md`.
//!
//! Built: the actor + command/reply + event fan-out, the full plan → distribute → execute →
//! evidence pipeline ([`Core::launch`]), the read API ([`Core::sessions_detail`],
//! [`Core::work_output`]), and real worker execution — persistent ACP sessions (`acp_runner`)
//! and the wrapped/PTY CLI carrier (`execute_wrapped`, `cli_runner`) — with the validator,
//! semantic-judge and repo-check gates folded on the actor. The stub execute path remains for
//! tests.

// (core#957) A diagnostic line never kills the thread that writes it. std's `eprintln!` PANICS when
// the write fails, and a Node host hands this addon a stderr that is a non-blocking pipe: when the
// reader lags, a write fails with EAGAIN. The panic message is lost the same way, so the thread
// died with no trace — a worker took its unit's result with it (the run hung in `executing`) and the
// actor took the engine ("core actor stopped"). This crate-wide shadow of `eprintln!` (textual
// scope: every module declared below) writes the same line and drops it when stderr refuses it.
// Unit tests keep std's macro, whose output the test harness captures.
#[cfg(not(test))]
macro_rules! eprintln {
    ($($arg:tt)*) => {{
        use ::std::io::Write as _;
        let _ = ::std::writeln!(::std::io::stderr(), $($arg)*);
    }};
}

mod acceptance_floor;
mod acp_permission;
mod acp_runner;
mod actor;
mod actor_stats;
pub(crate) mod ask;
pub use ask::{AskError, AskMulti, AskRequest, AskTicket, AskUnit};

/// The behaviours this engine build enforces that a host (crew) must not assume
/// from a version string: the host asks the LOADED engine (`Core#capabilities` over napi) and
/// refuses a feature whose capability is missing. One list for every such check:
/// - `operator_pick`: a run launched from a preset that owes the operator's pick (`decide`) cannot
///   complete without a person's answer to its deciding step's offered choices
///   (`Core::resolve_elicitation_as(.., answered_by_human = true)`).
///
/// Append a capability here when the behaviour ships; never remove one a host may require.
pub const ENGINE_CAPABILITIES: &[&str] = &["operator_pick", HUMAN_ONLY_DELIVERY];

/// A required delivery approval is accepted only with the host's assertion of a human decision.
pub const HUMAN_ONLY_DELIVERY: &str = "human_only_delivery";
mod applications;
pub mod apps;
pub mod assumptions;
pub mod assurance;
mod builtin_floors;
mod bus;
mod campaign;
mod catalog;
pub mod checks_container;
mod cli_runner;
mod clock;
mod code_graph;
mod codex_skills;
mod command;
mod consent_plan;
mod container_floor;
mod copilot_account;
mod decision;
mod deliver_lift;
// Read by the delivery's check of its obligations; unused until that lands.
#[cfg_attr(not(test), allow(dead_code))]
mod delivery_rules;
mod diagnostic;
mod distribute;
mod docs;
mod document_rules;
mod domain;
mod domain_extraction;
mod editor_gate;
mod event;
pub mod event_log;
mod execute;
mod execute_wrapped;
mod gate_hook;
mod graph_browser;
mod headless;
mod hook_relay;
mod image_archive;
mod independence;
mod index_budget;
mod install_fence;
mod interaction;
mod k8s;
mod knowledge;
mod local_models;
#[cfg(test)]
mod lockstep;
mod mcp_gate;
/// The broker's output decision (DES-MCP-TOOLS-001 §6 step 8), beside `evaluate_mcp_call_json`.
pub use editor_gate::{
    evaluate_editor_grants, evaluate_editor_grants_json, grant_token as editor_grant_token,
    plugin_grant_token, EditorGrant, EditorGrantError, EditorGrantRequest, EditorGrantSubject,
    EditorGrants, EDITOR_PERMISSIONS,
};
pub use mcp_gate::evaluate_mcp_output_json;
/// (DES-RULE-CHECK-001) A stub or scripted judge's answer to a rule-check prompt (every rule N/A).
pub use rule_check::stub_rule_verdicts;

/// (core#709) The conformance-rule ids the BOOT SEED owns — the `mcp-defaults` and
/// `editor-defaults` packs' JSON rules (their approvals ledgers `MCP-FIRST-USE` / `EDITOR-GRANTS`
/// and their posture rules). The boot seed is insert-only for these ids, so the store's copy
/// carries the operator's state (approved tokens in a ledger's `excludes`, a retired posture row);
/// `rules ingest` of either pack must honour the same contract instead of re-registering them over
/// that state.
pub fn boot_seeded_rule_ids() -> anyhow::Result<std::collections::BTreeSet<String>> {
    Ok(mcp_gate::mcp_default_rules()?
        .into_iter()
        .chain(editor_gate::editor_default_rules()?)
        .map(|r| r.id)
        .collect())
}
#[cfg(test)]
mod roster_local_models_tests {
    /// T8 (core#2204): the launcher's roster names each served CLI's local models (as its `-m`
    /// takes them) and whether that CLI's local route was proven live; a CLI no backend is
    /// enabled for (or the engine has not admitted) carries nothing; none declared means nothing
    /// anywhere; a roster handed back still parses.
    #[test]
    fn the_roster_names_each_served_clis_local_models() {
        let roster = super::registry_roster();
        let declared = crate::local_models::parse(
            "[[backend]]\nname = \"ollama\"\nbase_url = \"http://127.0.0.1:11434/v1\"\n\
             models = [\"qwen3-coder:30b\"]\nseats = [\"opencode\", \"pi\", \"claude\"]\n",
        )
        .unwrap();
        let json = super::roster_json_with_local(&roster, &declared);
        let want = serde_json::json!(["local-ollama/qwen3-coder:30b"]);
        for seat in json.as_array().unwrap() {
            match seat["key"].as_str().unwrap() {
                "opencode" => {
                    assert_eq!(seat["local_models"], want);
                    assert_eq!(seat["local_cli_proof"], "proven");
                }
                "pi" => {
                    assert_eq!(seat["local_models"], want);
                    assert_eq!(seat["local_cli_proof"], "unproven");
                }
                // claude is declared but not admitted: nothing is claimed for it.
                other => assert!(seat.get("local_models").is_none(), "{other}"),
            }
        }
        let back: Vec<super::AgenticCli> = serde_json::from_value(json).unwrap();
        assert_eq!(back.len(), roster.len());
        let none = super::roster_json_with_local(&roster, &Default::default());
        assert!(!none.to_string().contains("local_models"));
    }
}
#[cfg(test)]
mod codegraph_gate_tests;
pub mod floor_affected;
pub mod floor_guide;
mod floor_log;
pub mod floor_probe;
mod mcp_isolation;
mod memory;
pub mod model_call;
mod observed_provider;
mod operator_config_fence;
mod output_throttle;
mod outstanding_work;
pub mod path_policy;
mod pipeline;
mod plan;
mod plan_gate;
pub mod power;
mod preset;
mod project;
mod published_delivery;
mod qe_acceptance;
mod read_model;
#[cfg(test)]
mod read_model_tests;
mod remote_write_fence;
mod repeat;
mod repo;
mod repo_checks;
mod repo_intel;
mod review_context;
pub mod rubric;
mod rule_check;
pub mod run_context;
mod run_mirror;
mod runtime_wait;
mod skill_use;
mod standin;
pub mod tool_activity;
// S4 of #590: summoned by S2 (monitors) and S5 (teamed mode); unused until they land.
#[allow(dead_code)]
mod review_scale;
mod scope;
mod seat_bench;
mod seat_credentials;
mod seat_deps;
mod seat_gateway;
mod seat_layers;
mod seat_login;
mod seat_refresh;
mod seat_secret_guard;
mod session_runner;
mod skills_snapshot;
mod sources;
mod spawn_audit;
mod state_home;
mod steering_packs;
mod team;
mod terminal;
/// (core#1068) Test support: a test that needs a loopback listener or a PTY skips loudly inside
/// the seat sandbox, and fails as before anywhere else (CI included).
#[doc(hidden)]
pub mod test_sandbox;
mod validator;
/// Test support for integration tests: whether the engine's sandbox cannot be applied because this
/// process is already inside one (see `validator::nested_sandbox`).
#[doc(hidden)]
pub fn nested_sandbox() -> bool {
    validator::nested_sandbox()
}
/// (DES-DEMO-RECORD-001, core#1249) The Demo video's host-run Tools: demo root, jail, receipt, fold.
pub mod demo_record;
/// (PLAN G12) The draft's page count, printed by the engine on the host in a no-network jail; its
/// record is the fact the draft's reviewer cites and crew's publication floor reuses.
pub mod draft_render;
/// (DES-EDITOR-CONFORMANCE-HOST, e2e F18) The editor-plugin workflow's conformance step, run by the
/// engine on the host in a one-port jail; its record is the fact the review cites.
pub mod editor_conformance;
mod validator_vault;
pub mod walkthrough;
mod worker_sandbox;
mod workflow;
mod worktree_guard;
mod write_posture;

/// The ONE lock every test in this binary takes before touching process-global environment.
///
/// `cargo test` runs a crate's tests on many threads in one process, and environment variables
/// are process-global: an unsynchronized `set_var` is a flake generator at best and UB on POSIX
/// at worst. Each module used to keep its OWN lock, which serialized its tests against each
/// other and against nothing else — `execute_wrapped` pinning `HOME` or `WICKED_SKILLS_SNAPSHOT`
/// could still race an `acp_runner` test resolving the same variables mid-spawn. A crate-wide
/// lock closes that: tests that MUTATE hold `write()`; tests that only READ a variable a
/// mutator might change (a real spawn resolving `HOME`/`WICKED_WORKER_HOME`) hold `read()`.
/// Poison-tolerant on purpose (`unwrap_or_else(|p| p.into_inner())`): one panicking test must not
/// cascade.
/// (core#1194) A production deadline that no unit test provokes on purpose: `production` in a
/// build, and under `cfg(test)` [`test_env::PATIENT`]'s failure guard. A unit test's stand-in
/// must ANSWER and is judged on the answer, never on how long a loaded host (the repo-checks
/// floor runs at load 40-60) took to start it. The tests of each deadline pass their own short
/// one.
pub(crate) const fn answer_deadline(production: std::time::Duration) -> std::time::Duration {
    if cfg!(test) {
        std::time::Duration::from_secs(600)
    } else {
        production
    }
}

#[cfg(test)]
pub(crate) mod test_env {
    pub(crate) static ENV_LOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());

    /// (core#1194) The bound a test gives an operation that must ANSWER: a failure guard, never
    /// the condition. Inside the repo-checks floor at host load 40-60 a freshly written stub
    /// shell script took more than 15 s to start, so a test bounded by the production deadline
    /// failed on the clock, not on the behaviour it checks. A test that needs a deadline to FIRE
    /// keeps a short one of its own.
    pub(crate) const PATIENT: std::time::Duration = std::time::Duration::from_secs(600);

    /// core#2173: team mode is process-wide (`WICKED_STORE_URL`), so a team-mode test runs its
    /// body in a child of this test binary with the variable set to `url`, never beside the
    /// tests sharing this process. `true` in that child (run the body); in the parent `false`
    /// once the child passed.
    pub(crate) fn in_team_child(test: &str, url: &str) -> bool {
        if std::env::var_os(TEAM_CHILD_ENV).is_some() {
            return true;
        }
        let out = team_child(test, url).output().unwrap();
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.status.success() && said.contains("1 passed"),
            "{test} in team mode:\n{said}"
        );
        false
    }

    /// The command that runs `test` alone in a child of this test binary in team mode on `url`
    /// (a second daemon, for a test of two).
    pub(crate) fn team_child(test: &str, url: &str) -> std::process::Command {
        use wicked_apps_core::HardenedCommand;
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .hardened()
            .args([test, "--exact", "--nocapture", "--test-threads=1"])
            .env(TEAM_CHILD_ENV, "1")
            .env(wicked_apps_core::STORE_URL_ENV, url);
        child
    }

    /// [`in_team_child`] with no URL to give: `true` only inside such a child; otherwise the test
    /// is skipped (it says so).
    #[cfg(feature = "postgres")]
    pub(crate) fn in_team_child_already(test: &str) -> bool {
        if std::env::var_os(TEAM_CHILD_ENV).is_some() {
            return true;
        }
        eprintln!("skipping {test}: TEST_POSTGRES_URL is not set");
        false
    }

    /// core#2173: `psql` on the live test database, for a test that plays another session.
    #[cfg(all(unix, feature = "postgres"))]
    pub(crate) fn psql(url: &str, sql: &str) -> std::process::Command {
        use wicked_apps_core::HardenedCommand;
        let mut c = std::process::Command::new("psql");
        c.hardened().args([
            "-X",
            "-q",
            "-t",
            "-A",
            "-v",
            "ON_ERROR_STOP=1",
            url,
            "-c",
            sql,
        ]);
        c
    }

    /// The schema a team graph spec names.
    #[cfg(all(unix, feature = "postgres"))]
    pub(crate) fn schema_of(spec: &str) -> String {
        spec.split("schema=")
            .nth(1)
            .and_then(|s| s.split('&').next())
            .expect("a schema")
            .to_string()
    }

    /// core#2173 (coord R-B r2): the backends holding a run lease on the team graph `schema` at
    /// `base`, read from `pg_locks` by the key's two halves; with `end`, the store ends each of
    /// those sessions (as a restart, a terminated backend or a dropped connection does).
    #[cfg(all(unix, feature = "postgres"))]
    pub(crate) fn lease_sessions(url: &str, schema: &str, base: &str, end: bool) -> Vec<String> {
        let pick = if end {
            "l.pid || ':' || pg_catalog.pg_terminate_backend(l.pid)"
        } else {
            "l.pid::text"
        };
        let out = psql(
            url,
            &format!(
                "WITH k AS (SELECT pg_catalog.hashtextextended(\
                 'wicked-core.graph-lease:{schema}:{base}', 0) AS h) \
                 SELECT {pick} FROM pg_catalog.pg_locks l, k WHERE l.locktype = 'advisory' \
                 AND l.granted AND l.objsubid = 1 AND l.classid = ((k.h >> 32) & 4294967295)::oid \
                 AND l.objid = (k.h & 4294967295)::oid ORDER BY l.pid"
            ),
        )
        .output()
        .expect("psql");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        if end {
            assert!(rows.iter().all(|r| r.ends_with(":true")), "{rows:?}");
        }
        rows
    }

    const TEAM_CHILD_ENV: &str = "WICKED_CORE_TEAM_CHILD";

    /// Install an executable test stub (mode 0700) at `path` WITHOUT this process ever holding a
    /// writable descriptor to it. A stub written in-process can fail its first exec with
    /// `ETXTBSY` on Linux: a child that another test thread forks while the write is open keeps
    /// a writable copy of the descriptor until its own exec. A `/bin/sh` child writes the file
    /// instead, and every writer has exited once it returns, so every later exec succeeds.
    #[cfg(unix)]
    pub(crate) fn install_stub(path: &std::path::Path, body: &str) {
        use std::io::Write;
        // spawn-audit: test-only — `/bin/sh` writes the test's own stub file.
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "cat > \"$1\" && chmod 700 \"$1\"", "sh"])
            .arg(path)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("spawn /bin/sh to write a test stub");
        child
            .stdin
            .take()
            .expect("stub stdin")
            .write_all(body.as_bytes())
            .expect("write the test stub");
        let status = child.wait().expect("wait for the stub writer");
        assert!(
            status.success(),
            "could not install the stub {}",
            path.display()
        );
    }
}

pub use acp_runner::AcpStepRunner;
pub use actor::gate_actions::{GateAction, GateActions, NoteRule};
pub use actor::{NoEligibleSeat, RunBusy, RunExists, CONTINUE_WITHOUT_TEAM, TEAM_TRANSPORT_GATE};
pub use actor_stats::{ActorStatsView, CommandTiming, RunningCommand, SlowCommand};
pub use applications::{
    attach_doc, attach_repo, create_app, delete_app, get_app, list_apps, AppDoc, AppRepo,
    Application, SeedKind,
};
pub use bus::{
    deterministic_key, live_bus_bridges, matches_filter, shared_bus_stats, BusBridge,
    BusBridgeState, BusDb, BusEmit, BusEvent, BusPage, BUS_ARM_TIMEOUT, BUS_EXEC_INIT_THREAD,
    BUS_POLLER_THREAD, CORE_DOMAIN, RUN_LAUNCHED, RUN_REQUESTED,
};
pub use campaign::{
    all_campaigns, blocked_by_failure, get_campaign, ready_set, satisfied,
    validate as validate_campaign, Campaign, CampaignDef, CampaignEdge, CampaignGateDecision,
    CampaignNode, CampaignReview, CampaignStatus, DenialGatePolicy, EdgeCondition, FailurePolicy,
    NodeStatus, RunSpec,
};
pub use cli_runner::{TASK_COMPLETED, TASK_DISPATCHED};
pub use code_graph::{
    index_repo, rank_symbols, recon_repo, repo_graph_root_for_store, CheckoutIndex, GraphId,
    RankedSymbol, RepoGraphWrite,
};
pub use command::InjectTarget;
pub use container_floor::{
    default_seat_floor, seat_image_main, seat_image_main_for, seat_image_repo,
    seat_image_repo_args, SeatImageArgs, SeatImageRepo,
};
pub use decision::{DecisionRequest, DecisionVerdict};
pub use docs::{list_docs, new_doc, read_doc, write_doc, DocMeta};
pub use domain::{
    all_sessions, get_session, get_unit_transcript, get_unit_transcript_at, get_work_output,
    put_node, put_nodes, session_units, AgentSession, BenchedSeat, HumanConfirm, MissingJudgeSeat,
    RejudgeReadiness, RoutingInfo, SeatFailureMark, SessionStatus, SessionView, StageKind,
    UnitDenial, UnitStatus, UnitTranscript, WorkUnit,
};
pub use domain_extraction::DOMAIN_EXTRACTION_WORKFLOW_ID;
/// (J6 C1b) The launch's scope: the strict parse core-ts uses for `scopeJson`, and its check.
pub use domain_extraction::{check_launch_scope, parse_scope_json};
pub use event::{ArmPhase, BaseSkill, CoreEvent, InjectedContext, StepFailureKind};
pub use execute_wrapped::WrappedCliStepRunner;
pub use gate_hook::{
    count_claims, decisions_path_for, gov_run_dir, parse_protocol_version, protocol_version_line,
    run_gate_hook, run_output_gate_hook, HookDrainSummary, COVERAGE_DB_ENV, DECISIONS_PATH_ENV,
    ESTATE_DB_ENV, ESTATE_READ_VERBS, GATE_CATALOG_ENV, GATE_DB_ENV, GATE_PHASE_ENV,
    GATE_PHASE_ID_ENV, GATE_PROTOCOL_VERSION, GATE_SCOPE_ENV,
};
pub use hook_relay::relay_client;
pub use independence::{
    judge_coverage, AuthorCoverage, Diversity, IndependencePreflight, Judge, JudgeCoverage,
    NotJudge, PreflightShape, ProviderSharing, RolePreflight, ShortReason, StandInFrom,
};
pub use index_budget::{
    index_budget, index_budget_for_files, IndexBudget, IndexBudgetCount, INDEX_BUDGET_FLOOR,
    INDEX_BUDGET_PAD_PERCENT, INDEX_BUDGET_PER_FILE,
};
pub use k8s::cli::cluster_main;
pub use mcp_gate::{
    classify as mcp_tool_class, evaluate_mcp_call_json, judge_mcp_call_json, list_mcp_tools_json,
    preview_mcp_calls_json, record_mcp_boundary_escape_json, resolve_estate_scope_json,
    McpAnnotations, McpClass, APPROVAL_OBLIGATION as MCP_APPROVAL_OBLIGATION,
    CREW_URL_ENV as MCP_CREW_URL_ENV, MCP_REST_BOUNDARY_RULE, TOKEN_ENV as MCP_TOKEN_ENV,
};
pub use seat_login::seat_login_main;
/// The team wire contract (DES-TEAMING-002 T1): `wicked.team.*` types, payloads, keys, `fold`.
pub use team::events as team_events;
pub use team::publish::{
    DrainReport, LiveTeamRun, PublishOutcome, RunTeamView, TeamBus, TeamConfig, UnitTeamView,
    TEAM_OUTBOX_FILE,
};
pub use team::{TeamLedger, TeamPlan};
// Governance evals — the JSON-string seams the core-ts binding wraps 1:1
// (`core.governanceEvals(argsJson)` / `core.governanceCorpusImport(argsJson)`); the report and
// receipt JSON these return are the pinned crew `/testing/evals` wire contract, passed through
// verbatim. Typed surface (samples/report/corpus sources) rides along for in-process callers.
// DES-RULE-CHECK-001 (S1): which in-force rules a job is checked against, each with the facts that decided it
// (`Core.matchRules(argsJson)`). No store, no model.
const LAUNCH_MCP_PACK_OUT_OF_SCOPE: &str = "the mcp-server pack: this job is not the mcp-server \
    workflow and no manifest at the repository root names an MCP server SDK; if the change adds \
    one, the review's rule check judges these rules";

/// Match rules with governance's facts and the repository's shipped-pack fit (wicked-core#1703).
/// `job.repoRoot`, when supplied with `job.workflow`, is the absolute repository root.
pub fn match_rules_json(args_json: &str) -> anyhow::Result<String> {
    #[derive(serde::Deserialize)]
    struct Args {
        rules: Vec<serde_json::Value>,
        #[serde(default)]
        job: wicked_governance::JobFacts,
    }
    let args: Args =
        serde_json::from_str(args_json).map_err(|e| anyhow::anyhow!("bad_request: {e}"))?;
    let rules = args
        .rules
        .iter()
        .cloned()
        .map(serde_json::from_value::<wicked_governance::MatchRule>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| anyhow::anyhow!("bad_request: {e}"))?;
    let fit = args
        .job
        .workflow
        .as_ref()
        .zip(args.job.repo_root.as_deref())
        .filter(|(_, root)| std::path::Path::new(root).is_absolute())
        .map(|(workflow, root)| steering_packs::RunFit {
            preset: Some(Some(workflow.clone())),
            builds_mcp_server: steering_packs::builds_mcp_server(
                std::path::Path::new(root),
                &[],
                "",
            ),
        });
    let Some(fit) = fit.filter(|fit| fit.builds_mcp_server.is_some()) else {
        let matches = wicked_governance::match_rules(&rules, &args.job);
        return Ok(serde_json::to_string(
            &serde_json::json!({"matches": matches}),
        )?);
    };
    // wicked-core#1703: keep each match beside its handed rule, even if ids are repeated.
    let mut rows: Vec<_> = rules
        .iter()
        .zip(&args.rules)
        .map(|(rule, raw)| {
            let mut matched = wicked_governance::match_rules(std::slice::from_ref(rule), &args.job)
                .pop()
                .expect("one handed rule yields one match");
            if let Ok(full) =
                serde_json::from_value::<wicked_governance::ConformanceRule>(raw.clone())
            {
                if steering_packs::out_of_scope(&full, &fit).is_some() {
                    matched.status = wicked_governance::MatchStatus::NotApplicable;
                    matched.facts = vec![wicked_governance::MatchFact {
                        kind: "pack".into(),
                        detail: LAUNCH_MCP_PACK_OUT_OF_SCOPE.into(),
                    }];
                }
            }
            (rule, matched)
        })
        .collect();
    wicked_governance::sort_rule_matches(&mut rows, &args.job);
    let matches: Vec<_> = rows.into_iter().map(|(_, matched)| matched).collect();
    Ok(serde_json::to_string(
        &serde_json::json!({"matches": matches}),
    )?)
}

pub use wicked_governance::{
    governance_corpus_import, governance_evals, import_corpus as governance_import_corpus,
    load_corpus as governance_load_corpus, run_evals as governance_run_evals, CorpusSource,
    EvalReport, EvalSample, ImportReceipt,
};

pub use catalog::{
    builtin_preset_descriptor, builtin_preset_instruments, builtin_presets, catalog,
    catalog_entries, catalog_entry, CatalogEntry, PresetDescriptor, CATALOG_IDS,
    SECURITY_REVIEW_SKILL,
};
pub use floor_log::{read_blob, read_range, toc, LogRef, LogToc};
pub use graph_browser::{
    browse_nodes, graph_kinds, list_node_notes, node_detail, NeighborEdge, NodeDetail, NodeNote,
    NodeSummary, SymbolAnnotation,
};
pub use interaction::{
    list_interactions, now_millis, InteractionKind, InteractionRequest, InteractionStatus,
    INTERACTION_REQUEST,
};
pub use knowledge::RecalledKnowledge;
pub use memory::{now_secs, validate_scope_path, RecalledMemory};
pub use pipeline::SessionResult;
pub use plan::{
    compose, floor_fill, plan_from_def, AddedBy, FieldRule, FloorFilled, FloorInput, FloorOverride,
    PlanRefusal, PlanStep, PlanSteps, COMPOSED_DEF_ID, STEP_FIELD_RULES,
};
pub use plan_gate::{
    PendingPlan, PlanPreview, PlanProposal, ScopeAnswer, ScopeHold, SendBack, TeamPlanState,
};
pub use preset::{
    compose_preset, gated_preset_name, list_all_presets, put_preset, put_preset_requiring,
    resolve as resolve_preset, Preset, PresetError, PresetSpec, BUILTIN_CREATED_BY, GLOBAL_SCOPE,
    PLAN_PRESET,
};
pub use project::{
    get_project, list_members, list_projects, member_projects, members_of_kind, MemberSpec,
    Project, ProjectGraphBinding, ProjectMember, ProjectPatch, ProjectStatus, DEFAULT_PROJECT_ID,
    MEMBER_KIND_RUN, PROJECT, PROJECT_MEMBER,
};
pub use repo::{
    coverage_report_for_repo, domain_ruling, domain_ruling_for_repo, get_repo,
    graph_kinds_for_repo, index_repo_checkout, repo_graph_indexed, requirements_graph_for_repo,
    RepoEntry, RepoFinding, RepoSpec, FINDING_CODE_GRAPH_ROOT_UNRESOLVABLE,
    FINDING_IN_TREE_CODE_GRAPH_IGNORED,
};
pub use repo_checks::{
    is_environment_refusal, BaseRun, CheckDecision, CheckRun, ClaimCheck, FloorContext, FloorEnv,
    FloorStage, RepoCheck, RepoChecksReport, ENVIRONMENT_REFUSAL_PREFIX,
};
pub use repo_intel::{
    change_digest_since, commits_since, profile_repo, Commit, GraphStats, Hotspot, RepoProfile,
};
pub use scope::{resolve_scope, EntityMode};
pub use session_runner::PersistentStepRunner;
pub use sources::{add_node_note, add_source, base_dir, enrich_source, index_docs, ReconDoc};
pub use standin::{
    refuse_forged_stand_ins, LaunchStandIn, Reason as StandInReason,
    ReviewModels as StandInReviewModels, ReviewRouting, Role as StandInRole, StandInBinding,
    StandInConsent,
};
pub use state_home::{
    preflight_state_home, StateHomeConfigError, StateHomePreflight, UnregisteredEntry,
};
pub use validator::{
    agent_validate, author_deterministic_validator, combine_verdict, gate_phase, run_validator,
    run_validator_reporting, run_validator_reporting_with_env, sandbox_availability, AgentVerdict,
    DeterministicValidator, GateVerdict, JudgeUnavailable, SandboxLevel, ValidatorOutcome,
    DETERMINISTIC_VALIDATOR_SEAT,
};
pub use validator_vault::{
    approve_and_store, load_validator, pin, provision_validator, store_validator, VALIDATOR_VAULT,
};
pub use wicked_council::AgenticCli;
pub use workflow::{
    bug_def, feature_def, leftover_drop_ins, migration_def, AmendScope, GateCond, GateExpect,
    GateSpec, GateType, HumanDecision, PhaseDef, PhaseRole, PhaseScopeRead, PostStepTree,
    StepInput, StepOutput, StepOwner, StepRunner, StepStatus, StubStepRunner, UnitEvidence, Usage,
    WorkflowDef, WorkflowDefError, WorkflowRegistry, GATE_CHANGED,
};
pub use worktree_guard::{ChangedPath, WorktreeGuardOutcome, WorktreeMutation, WorktreeSnapshot};

/// What to run: the problem to decompose, the council roster (`AgenticCli` seats), the scope toggle,
/// and a stable session id. The roster is passed explicitly so callers (tests, UI) control it; the
/// UI resolves it from the council registry.
pub struct LaunchSpec {
    pub problem: String,
    pub clis: Vec<AgenticCli>,
    pub entity_mode: EntityMode,
    pub session_id: String,
    /// The human-confirm gate policy: pause before none / every / a specific unit. Defaults to
    /// `None` (run straight through) when built without it.
    pub human_confirm: HumanConfirm,
    /// EXPLICIT opt-out of the deliver gate (F-E2E-030): `true` lets the run's `deliver` Tool
    /// unit push and open its PR unattended; `false` (the default — an absent wire field lands
    /// here) pauses for a human before it regardless of `human_confirm`. Delivery leaves the
    /// machine under the daemon's active `gh` account, so the default is the gate, never the push.
    pub auto_deliver: bool,
    /// The id of a registered repo to run within (P3). When set, COE creates an isolated git
    /// worktree for the run and executes there; `None` runs without a repo (no worktree).
    pub repo_ref: Option<String>,
    /// An EXPLICIT base for the run worktree (DES-L9 / crew#550 `revisesPr`, BC-59): the name of
    /// a branch on `origin` — the head of an OPEN pull request (`wicked/<prior run>`) the run
    /// revises — that the run starts from instead of the remote default branch. Resolved by
    /// [`crate::repo::create_worktree_based`] AFTER its `git fetch origin` as `origin/<base_ref>`
    /// and recorded on `runBaseResolved` (`baseRef: "origin/<x>"`, `lifted: false`); a ref that
    /// does not resolve fails the launch loudly (`WorktreeFailed` → `sessionFailed`) naming it —
    /// never a silent fall-back to the default branch, which would push a duplicate PR. The run
    /// still lives on its own `wicked/<run>` branch; only the base commit changes. A read-only
    /// `review-change` run can use `commit:<hex-id>` for a locally resolved immutable commit.
    /// When the PR's
    /// head lacks the default branch's tip, the base is the engine's merge of that tip into the
    /// head, conflict markers and all, so the run can resolve a conflict with main (core#2098).
    /// `None` (an absent wire field) ⇒ today's resolution: the remote default tip when the clone
    /// is behind it, else the clone's `HEAD`.
    pub base_ref: Option<String>,
    /// The registered `WorkflowDef` id to run (`feature`/`bug`/`migration` or a drop-in). When set,
    /// planning is DATA-DRIVEN: units come from the def's phases (stage from the phase's declared
    /// `kind`) via [`crate::plan_from_def`]. `None` ⇒ the legacy free-text planner (prose split +
    /// keyword classify), so existing callers are unchanged.
    pub workflow: Option<String>,
    /// The project this run is filed into (DES-PROJECT-001 §2.2). When set, the actor validates
    /// the project (must exist and be active) and attaches the `crew.run` membership IN THE SAME
    /// BATCH as the run's launch record — a crash cannot leave the run outside its project. An
    /// invalid or archived id fails the launch with no session persisted. `None` ⇒ unfiled (the
    /// synthesized `default` project).
    pub project_id: Option<String>,
    /// ADDITIONAL absolute write roots for this run's deliverables (core#259) — e.g. an inbox dir
    /// the workflow's contract names as the output destination. Widens the governed units'
    /// filesystem boundary (`WICKED_WRITE_ROOTS`) by exactly these roots, after the unit cwd.
    /// Validated at launch: each root must be absolute and outside the engine's config/pin tree
    /// ([`crate::path_policy::validate_extra_write_roots`]) — an invalid root fails the launch
    /// loudly with no session persisted. Empty for runs that deliver inside their own workdir.
    pub extra_write_roots: Vec<String>,
    /// ADDITIONAL absolute READ-ONLY roots for this run (core#294) — the read mirror of
    /// [`Self::extra_write_roots`], for "ground this run in X without letting it touch X": a repo
    /// the worker must read but never edit. Widens the governed units' READ boundary
    /// (`WICKED_READ_ROOTS` / the ACP carrier's [`crate::gate_hook::BoundaryCtx`]) by exactly
    /// these roots; writes there stay denied — a read root never joins the write list, so write
    /// containment is unchanged (fail-closed). Validated at launch by
    /// [`crate::path_policy::validate_extra_read_roots`] (absolute, outside the engine's
    /// config/pin tree) — an invalid root fails the launch loudly with no session persisted.
    /// Empty means the read boundary stays exactly the evidence-derived assembly.
    pub extra_read_roots: Vec<String>,
    /// (core#1463) The entries of [`Self::extra_read_roots`] this run can do without: on the
    /// container floor, one that does not fit the copy-in's caps is left out of the unit's replica
    /// (its directory holds only a note saying so) instead of refusing the unit. It widens nothing:
    /// each entry must equal an entry of `extra_read_roots`, or the launch is refused
    /// ([`crate::path_policy::validate_optional_read_roots`]). A root another source also requires
    /// (skills, a write root, a file the unit is handed) is never left out. Empty = every read root
    /// is required (the default).
    pub optional_read_roots: Vec<String>,
    /// The PROJECT code graph this run's governed workers should query instead of the run repo's
    /// own graph — the launcher's answer to "where is this project's graph, and what is this run's
    /// repo called in it" ([`crate::project::ProjectGraphBinding`]).
    ///
    /// A HINT, not an instruction. The engine verifies it against the database before any worker
    /// sees it and falls back to the per-repo graph when it cannot vouch for it, so an unusable or
    /// hostile value degrades the run's tools instead of widening its blast radius. `None` ⇒ the
    /// per-repo graph, unchanged.
    pub project_graph: Option<crate::project::ProjectGraphBinding>,
    /// A USER-COMPOSED plan (DES-TEAMING-002 §8.4, seam T3): the launch's `steps[]` with its
    /// optional `touch` and `override`. The engine publishes `plan.proposed{by:"human",
    /// kind:"initial"}`, scores it from `touch`, floor-fills and composes it into the per-run def
    /// `<run>:plan-1` (a TEAM run), and holds it at a `plan_approval` gate when the approval
    /// matrix (§8.6) says so. Mutually exclusive with [`Self::workflow`] (a plan or a preset,
    /// never both). `None` ⇒ planned from `workflow` as before.
    pub plan: Option<crate::plan::PlanSteps>,
    /// (DES-TEAMING-002 §8.5, T3) The run DELIVERS: the launcher's `deliver` step (catalog
    /// `deliver`, id `deliver`, a Tool command — crew's hardened push-and-PR script). Only with a
    /// [`Self::plan`] or a preset `workflow`: it is appended to the plan's steps when the plan has
    /// no `deliver` step of its own, and its command is what puts `deliver` in the floor. A launch
    /// carrying it without a plan or preset is refused (never a silently dropped delivery).
    pub deliver_step: Option<crate::plan::PlanStep>,
    /// (EP-K3, DES-artifact-editor-plugins §7.6) Seats never to convene as a JUDGE on this run —
    /// cli keys (`codex`) or seat instances (`claude#2`; excluding an instance excludes its cli
    /// key too). UNIONED into the engine's computed exclusion (the work author, the team monitors),
    /// so a caller can only narrow the judge choice, never widen it: evaluator ≠ creator holds
    /// whatever this says. Empty = today's behaviour. Crew fills it from the run that authored
    /// the version under review, which a new review run cannot see in its own ledger.
    pub exclude_seats: Vec<String>,
    /// (WT-C2, DES-walkthrough-proof §4.2) The run's EVIDENCE ROOT — an absolute directory the
    /// launcher minted for this run (crew: `<home>/.wicked/walkthroughs/<runId>`). The walkthrough
    /// author writes under `<root>/author/<step>/` (the launcher lists `<root>/author` in
    /// [`Self::extra_write_roots`]); the jailed `walkthrough_review` Tool writes its proof root
    /// `<root>/<step>/`, which is in NO unit's write roots. Validated at launch like a write root
    /// (absolute, outside the engine's config/pin tree) and persisted on the session. `None` ⇒ no
    /// walkthrough can pass on this run (its pinned validators fail closed).
    pub evidence_root: Option<String>,
    /// (DES-ASK-TEAM-CHAT-001 §4.1; DES-TEAMING-002 §8.1) The PA seat the launcher CHOSE — a key
    /// of `clis`. `None` ⇒ for a TEAM run (a plan or a preset) the engine draws one uniformly at
    /// random among the roster's usable seats and `path.started` says `selection:"random"`; a
    /// legacy (un-planned) run keeps the roster's first seat. A key not on the roster REJECTS
    /// the launch. The roster is re-ordered so the pick is first: every `owner:"pa"` unit of a
    /// team run lands on it (`distribute::teamed_distribution`).
    pub primary: Option<String>,
    /// (core#850, EX-01/EX-02) The EXPLICIT opt-in to reduced assurance: the run may evaluate on
    /// its creator's seat and pass a pinned gate whose judge had no distinct seat — both disclosed
    /// on every receipt (`mode: "reduced"`). `false` (the default; an absent wire field) refuses a
    /// creator-seat evaluator at distribution and holds a gate whose required judge was skipped.
    pub reduced_assurance: bool,
    /// Independent CLI reviewers chosen by the person when starting a governed job.
    pub helper_gate_seats: Vec<String>,
    /// An operator's requested starting rigor for a governed plan.
    pub rigor_profile: Option<power::RigorProfile>,
    /// (X-MIG M9, core#649) The run's DECLARED DELIVERABLES on a plan or preset launch: absolute
    /// paths (inside a declared write root) or worktree-relative paths the run must write. They
    /// join the `required_deliverables` of the plan's LAST creator step (TightenOnly: a list may
    /// only grow), so the engine's own deliverable floor (core#297: runner-independent, written by
    /// THIS run) judges them — the per-run artifact a preset cannot name (an interactive draft's
    /// output file). Empty = none. Refused on a launch with neither a plan nor a preset, and on a
    /// plan with no creator step (never silently dropped).
    pub deliverables: Vec<String>,
    /// (QE acceptance, operator ruling 2026-10-10) The operator's EXPLICIT word on QE acceptance:
    /// `Skip(reason)` (non-empty) skips a required QE acceptance, `Force` requires it whatever the
    /// run's score says. Persisted on the contract (`assurance.qe`, `basis: "operator"`) and
    /// labelled on every receipt. `Auto` (the default; absent on the wire) lets the run's diff
    /// decide at its QE phase. Either word on a run whose workflow does not require QE acceptance
    /// refuses the launch.
    pub qe_acceptance: crate::assurance::QeOverride,
    /// (program DES-POWER-MODE) Run in POWER MODE: the PA's scope step also plans the run's rigor
    /// (the intake QE plan), the `build` step runs as one multi-turn orchestrator session, the
    /// band's `test_plan` and `design` are satisfied by the intake plan and the hand-off review,
    /// and a hand-off NOT-PASS goes back to the same session on its own ([`crate::power`]). Only
    /// for a plan or preset launch (a team run); ignored, with a log line, on any other.
    pub power: bool,
    /// (core#1216) The person's VOICE BLOCK — their personality as the launcher resolved it for
    /// the run's project (the project's override, else the person's own): how the power-mode
    /// ORCHESTRATOR talks to them. Tone only: appended last to the orchestrator's brief under a
    /// governance line, and to each of its later turns; the PA's scope step, the hand-off's
    /// reviewers, judges and QE are never briefed with it, and no gate, check or rule reads it
    /// (under reduced assurance a reviewer on the orchestrator's own seat and posture resumes its
    /// session, history included: the disclosed creator-seat waiver). At most
    /// [`power::VOICE_MAX_BYTES`] (a longer one refuses the launch, nothing persisted). Ignored
    /// on a phased run (there is no orchestrator). `None` ⇒ no voice section.
    pub voice: Option<String>,
    /// (DES-STANDIN-001 §3.8) The launch's stand-in facts: `standInAware` (the activation switch;
    /// `false`, the default, keeps today's behaviour), the parties and any human consent.
    /// Persisted on the run's contract, never re-read from here.
    pub stand_in: crate::standin::LaunchStandIn,
    /// (J6 C1b) The domain-extraction run's SCOPE, as studio's Start carries it from the preview:
    /// `{intent, phrases?, scope_hash?, description?}`. Checked at launch
    /// ([`crate::domain_extraction::check_launch_scope`]): a `domain-extraction` launch without
    /// one is refused by name, and a scope on any other launch is refused, never dropped. It is
    /// persisted on the session, and each arm of the `domain-run` step writes it into the step's
    /// private channel directory and names the file in `WICKED_DOMAIN_SCOPE`.
    pub scope: Option<serde_json::Value>,
}

/// (core#678 item 1) What this host can contain, known before any run (the boot probe, cached):
/// `{ platform, armed, tool: "sandbox-exec"|"bwrap"|null, reason: "no_launcher"|"cannot_arm"|null,
/// reasonText, unsandboxedOptIn, verifyFloor: "contained"|"uncontained"|"refused" }`. `refused`
/// means every check-running verify floor on this host will deny — say so before the run.
pub fn host_boundary() -> serde_json::Value {
    crate::worker_sandbox::host_boundary()
}

pub use deliver_lift::TreeRecheck;

/// (crew#1493) The repository's own checks (the verify floor, as the deliver re-verify runs it) on
/// the tree of `workdir`'s `HEAD`, for run `run_id`, measured against `base_commit` — so crew can
/// re-deliver a finished run's pull request rebased onto its current base without pushing a tree
/// no check ran on. See [`deliver_lift::check_run_tree`]. Blocks for the floor's duration.
pub fn check_run_tree(
    run_id: &str,
    workdir: &std::path::Path,
    repo_root: &std::path::Path,
    base_commit: &str,
) -> anyhow::Result<TreeRecheck> {
    deliver_lift::check_run_tree(run_id, workdir, repo_root, base_commit)
}

pub use actor::run_editor_conformance;
pub use actor::silent_seat::SilentWorker;
pub use editor_conformance::{install_harnesses_settled, shut_down_install_harnesses};

/// (core#1122) What the repo-checks floor holds on disk — the build cache at
/// `<worker home>/repo-checks` (by repository, largest first, with its caps) and the floor log
/// store — for crew's diagnostics and the Nerve Center's disk row. Read-only; walks the cache.
pub fn floor_cache_usage() -> serde_json::Value {
    crate::repo_checks::floor_cache_usage()
}

/// (core#769, crew Agents page A5) The engine's launch bench as a pure predicate: the seats a run
/// (BOUND to one repository, or not) benches before routing, with the reason that run would
/// persist on [`AgentSession::benched_seats`] (source `launcher`). Two rules
/// (`distribute::launch_benched`): on the interim host floor (`WICKED_SEAT_FLOOR` set to anything
/// but `container`), every seat that cannot keep a per-call check there — anything but claude and a
/// bounded codex — bound or not (C5); and on a bound run every codex seat, unless the seat floor is
/// the container floor. `WICKED_SEAT_FLOOR` is read at call time, as the launch reads it. An unbound run off the host floor benches none. Exported so a consumer (crew's roster) can say a seat will be benched on repository
/// work without restating the rule.
pub fn worktree_benched(clis: &[AgenticCli], bound: bool) -> Vec<BenchedSeat> {
    // A consumer's question is about a daemon on its file-backed store (crew's), whose governed
    // units are armed in seat containers under the container floor.
    crate::distribute::launch_benched(clis, bound, true)
}

/// (crew Agents page A4) Whether this host's skill routing admits `key` (with its roster
/// `invocation` template) to the engine's isolated QE reviewer turn (wicked-core#917): the reviewer
/// unit runs the QE skill, and a seat the routing snapshot does not admit for it (a Claude-only
/// skills root, or a non-portable QE skill, on a non-claude seat) is never a reviewer candidate
/// (`qe_acceptance::review::candidates`). Run-specific exclusions (authors, the launch exclusion,
/// the run's benches) are not judged here. Reads the skills root at call time, as a launch does.
pub fn qe_reviewer_admitted(key: &str, invocation: Option<String>) -> bool {
    crate::distribute::qe_reviewer_admitted_against(
        crate::skills_snapshot::routing_snapshot().as_ref(),
        key,
        invocation,
    )
}

/// Judge a whole roster's QE reviewer admission against one routing snapshot, in input order.
/// Each result is the same as calling [`qe_reviewer_admitted`] for that seat against the same
/// skills root; the skills ladder is resolved only once for the whole batch.
pub fn qe_reviewers_admitted(seats: &[(String, Option<String>)]) -> Vec<bool> {
    if seats.is_empty() {
        return Vec::new(); // no seat, no skills-root walk (agy on #956)
    }
    let snapshot = crate::skills_snapshot::routing_snapshot();
    seats
        .iter()
        .map(|(key, invocation)| {
            crate::distribute::qe_reviewer_admitted_against(
                snapshot.as_ref(),
                key,
                invocation.clone(),
            )
        })
        .collect()
}

/// (studio#1170) The registry's seat records as [`registry_roster`] filters them — usable for
/// council or work — WITHOUT filling the sign-in / sign-out commands (resolving those prepares the
/// seats' config directories). What a READ-ONLY path (a gate's published actions) consults for a
/// seat's eligibility; anything that shows or runs a sign-in reads [`registry_roster`].
pub fn registry_records() -> Vec<AgenticCli> {
    let user = std::env::var_os("HOME")
        .map(|h| std::path::PathBuf::from(h).join(".config/wicked-council/clis.toml"));
    wicked_council::registry::load(user.as_deref())
        .unwrap_or_default()
        .into_iter()
        .filter(|c| c.enabled_for_council || c.seat_eligible_for_work)
        .collect()
}

/// The usable registry records with their governance classes, without filling sign-in / sign-out
/// commands or preparing seat directories. Read-only judge selection consults these records.
pub fn registry_records_classed() -> Vec<AgenticCli> {
    registry_records()
        .into_iter()
        .map(|mut c| {
            // (IG1-core-3) The seat's governance class, derived per call from its record.
            c.governance_class = Some(wicked_council::governance_class(&c).as_wire().to_string());
            c
        })
        .collect()
}

/// Resolve the council roster from the registry (built-ins merged with the user's
/// `~/.config/wicked-council/clis.toml`), keeping every seat that may vote OR work (core#572:
/// routing reads `seat_eligible_for_work`, a decision's ballots `enabled_for_council`). This is
/// what a consumer passes as [`LaunchSpec::clis`] for a real run.
pub fn registry_roster() -> Vec<AgenticCli> {
    registry_records_classed()
        .into_iter()
        .map(|mut c| {
            // Fill the seat's sign-in command from the built-in table when the registry entry
            // does not override it — consumers (the studio's sign-in terminal) read it off the
            // roster and never hardcode per-provider flows. The claude command names the RESOLVED
            // worker config dir (the one the ballots and the ACP workers run under), so it is
            // derived here per call, never a literal (F-013).
            if c.login_invocation.is_none() {
                c.login_invocation = wicked_council::types::default_login_invocation(&c.key);
            }
            // (crew#615) …and its sign-OUT command, the same way: the CLI's own documented
            // logout in the seat's root, or none.
            if c.logout_invocation.is_none() {
                c.logout_invocation = wicked_council::types::default_logout_invocation(&c.key);
            }
            c
        })
        .collect()
}

/// [`registry_roster`] as the launcher's wire JSON (what `registryRoster()` hands crew), with each
/// seat that runs on the operator's local model backends carrying `local_models`: the
/// `local-<backend>/<model>` ids its `-m` takes (core#2204), read from `WICKED_LOCAL_MODELS_FILE`
/// per call. Additive and computed: absent when none are declared or the file is refused, and
/// never read back from a roster (an `AgenticCli` ignores it).
pub fn registry_roster_json() -> serde_json::Value {
    let declared = local_models::from_env().unwrap_or_default();
    roster_json_with_local(&registry_roster(), &declared)
}

/// The roster with each admitted CLI's local models (`local_models`: `local-<backend>/<model>`
/// qualified ids. opencode takes one as `-m`; pi as `--provider local-<backend> --model <model>`) and
/// `local_cli_proof` (`proven` when the CLI's local adapter was proven live, else `unproven`; about the
/// CLI, never about a backend's reachability, which its status reports): only on
/// a CLI some declared backend serves.
fn roster_json_with_local(
    roster: &[AgenticCli],
    declared: &local_models::LocalModels,
) -> serde_json::Value {
    let mut value = serde_json::to_value(roster).unwrap_or_else(|_| serde_json::json!([]));
    if declared.backends.is_empty() {
        return value;
    }
    for seat in value.as_array_mut().into_iter().flatten() {
        let Some(key) = seat.get("key").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let ids = local_models::model_ids_for(declared, key);
        if ids.is_empty() {
            continue;
        }
        let proof = if seat_gateway::LOCAL_PROVEN_SEATS.contains(&key) {
            "proven"
        } else {
            "unproven"
        };
        seat["local_models"] = serde_json::json!(ids);
        seat["local_cli_proof"] = serde_json::json!(proof);
    }
    value
}

use command::Command;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

/// Sends `Shutdown` when the LAST `Core` handle drops. The actor holds its own `self_tx` (so workers
/// can post results back), which means the command channel never closes on its own — this guard is
/// the real termination signal: when every external `Core` clone is gone, the shared `Arc` drops,
/// this fires `Shutdown`, the actor breaks its loop, and the store handle + thread are released.
struct ShutdownGuard {
    tx: Sender<Command>,
}
impl Drop for ShutdownGuard {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Shutdown);
    }
}

/// A handle to the core runtime. Clone freely — every clone funnels into the single store-owning
/// actor thread, so callers compose the core services without contending on the SQLite file. When
/// the last clone drops, the actor shuts down (see [`ShutdownGuard`]).
#[derive(Clone)]
pub struct Core {
    tx: Sender<Command>,
    /// (core#1390) Run reads answered off the actor, from a read-only connection
    /// ([`read_model`]). Reads only: no decision path holds it.
    run_read_model: Arc<read_model::ReadModel>,
    /// (core#1390) The actor's per-command timing and backlog ([`Core::actor_stats`]).
    stats: Arc<actor_stats::ActorStats>,
    /// Whether this core's actor publishes team runs (its `TeamLink` is a publisher) — fixed at
    /// spawn, so a team view read off the actor says what the actor's would.
    team_publishes: bool,
    /// The off-actor PTY writer/master/child map (DES-TERMINAL-001 §4). `write_terminal` /
    /// `resize_terminal` act on this DIRECTLY — no store round-trip — so keystroke I/O never queues
    /// behind the single store-writer actor. Shared (cloned) with the actor, which owns open/close.
    pty: terminal::PtyMap,
    /// Where this core's durable event logs live (`<store>.events`, see [`crate::event_log`]). Held on
    /// the handle rather than fetched from the actor because reading a run's history is a plain file
    /// read: routing it through the command channel would queue an evidence read behind whatever the
    /// single writer is doing.
    log_root: Option<std::path::PathBuf>,
    /// (core#2101) Records the log's writer had lost under [`Core::log_root`] when this core
    /// opened: [`Core::shutdown`] answers false once any more are lost.
    log_losses_at_open: u64,
    /// What arming the launch bridge came to at spawn (DES-TEAMING-002 T0) — see
    /// [`Core::bus_bridge_state`].
    bus_bridge_state: crate::bus::BusBridgeState,
    /// The host's standing QE word for the launches the engine makes on its own (campaign nodes,
    /// bus requests) — see [`Core::set_qe_acceptance_off`].
    qe_host: crate::assurance::HostQeAcceptance,
    /// Where this core publishes team facts (DES-TEAMING-002 P1) — read by
    /// [`Core::replay_team_outbox`], which drains on the caller's thread, never the actor's.
    team: crate::team::publish::TeamConfig,
    /// (DES-TEAMING-002 T6) The team supervisor on the bus, when this core runs one
    /// (`spawn_with_acp_sessions` with a bus): stopped when the last handle drops.
    _team_supervisor: Option<Arc<crate::team::supervisor::SupervisorHandle>>,
    /// (core#1305) Marked once the actor thread has returned (its store connection is closed by
    /// then); [`Core::shutdown`] waits on it, as tests do ([`Core::actor_exit_for_test`]).
    _actor_exit: Arc<ActorExit>,
    _shutdown: Arc<ShutdownGuard>,
}

/// (core#1305, core#2101) How a core's actor thread ended, shared by every handle: `None` while it
/// runs, `Some(true)` once `actor::run` returned, `Some(false)` when it unwound from a panic. Marked
/// after its store connection closed.
#[derive(Default)]
pub(crate) struct ActorExit {
    ended: std::sync::Mutex<Option<bool>>,
    changed: std::sync::Condvar,
}

impl ActorExit {
    /// Wait until `deadline` for the actor to end: `Some(returned)` once it has, `None` at the
    /// deadline. The lock is released while waiting, so concurrent callers each keep their own bound.
    pub(crate) fn wait_until(&self, deadline: std::time::Instant) -> Option<bool> {
        let mut ended = self
            .ended
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if let Some(returned) = *ended {
                return Some(returned);
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return None;
            }
            ended = self
                .changed
                .wait_timeout(ended, left)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }
}

/// Held by the actor thread; marks [`ActorExit`] when dropped, after `actor::run` returned or
/// while it unwinds.
struct ActorExitMark(Arc<ActorExit>);

impl Drop for ActorExitMark {
    fn drop(&mut self) {
        *self
            .0
            .ended
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(!std::thread::panicking());
        self.0.changed.notify_all();
    }
}

/// (core#2101) Records the log's writer has lost so far under the log root of the store at
/// `log_path` (0 for a store with no log). Read before the actor starts, so its losses count.
fn log_losses(log_path: &str) -> u64 {
    actor::event_log_root(log_path).map_or(0, |root| crate::event_log::losses_under(&root))
}

/// (core#1305) The mark the actor thread holds until `actor::run` has returned, and the state it
/// marks. A test that reopens a store waits on it rather than sleeping: the actor's teardown (bus
/// bridge join, bounded exec joins) outlasted a 300 ms sleep on Windows, and the reopen met
/// `database is locked`.
fn actor_exit_signal() -> (ActorExitMark, Arc<ActorExit>) {
    let exit = Arc::new(ActorExit::default());
    (ActorExitMark(exit.clone()), exit)
}

/// Arm the launch bridge for a `Core` about to spawn, when `WICKED_BUS_DB` names a bus
/// (DES-TEAMING-002 T0). Runs on the `spawn` caller's thread; bounded by
/// [`crate::bus::BUS_ARM_TIMEOUT`].
fn arm_bus_bridge(
    tx: &Sender<Command>,
    slot: &crate::bus::BridgeSlot,
    qe_host: &crate::assurance::HostQeAcceptance,
) -> crate::bus::BusBridgeState {
    match std::env::var("WICKED_BUS_DB")
        .ok()
        .filter(|p| !p.is_empty())
    {
        None => crate::bus::BusBridgeState::NoBus,
        Some(bus_db) => {
            let armed = crate::bus::arm_run_requested_bridge(
                bus_db,
                tx.clone(),
                crate::registry_roster(),
                crate::scope::EntityMode::Shared,
                std::time::Duration::from_millis(500),
                crate::bus::BUS_ARM_TIMEOUT,
                qe_host.clone(),
            );
            let state = armed.state.clone();
            *slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(armed);
            state
        }
    }
}

impl Core {
    /// What arming the launch bridge came to when this `Core` spawned (DES-TEAMING-002 T0):
    /// [`BusBridgeState::NoBus`] without `WICKED_BUS_DB`, `Armed { floor }` when it polls from the
    /// bus tail as of `spawn`, or `NotArmed { reason }` when the bus did not open or answer within
    /// [`BUS_ARM_TIMEOUT`] — the engine then launches nothing from the bus, and says so here.
    pub fn bus_bridge_state(&self) -> &BusBridgeState {
        &self.bus_bridge_state
    }

    /// Spawn the store actor over the estate store at `path`, with the production engine seams: the
    /// real council dispatcher + the ACP multi-CLI session runner. ACP is the default — each CLI
    /// runs its wrapper binary in a persistent session so turns within a run share prompt-cache.
    /// Governed units (gate-hook injection required) always route to the single-shot wrapped runner;
    /// ACP is not used for those. When an ACP binary is absent, the runner falls back to
    /// single-shot invocation automatically and discloses it on `CoreEvent::AcpFallback` (and the
    /// daemon log), never in the step output (core#970). The actor lives until
    /// every `Core` handle is dropped. Tests use [`Core::spawn_with_engine`] to inject a stub
    /// runner instead.
    pub fn spawn(path: impl Into<String>) -> Core {
        let (core, _runner) = Core::spawn_with_acp_sessions(path);
        core
    }

    /// Spawn the store actor with INJECTED engine seams — the council `dispatcher` (vote collection)
    /// and the `runner` (per-unit slow work). Tests inject a stub dispatcher + a controllable step
    /// runner to exercise the interactive engine without real subprocesses; `spawn` wires the
    /// production defaults.
    pub fn spawn_with_engine(
        path: impl Into<String>,
        dispatcher: std::sync::Arc<dyn wicked_council::types::Dispatcher + Send + Sync>,
        runner: std::sync::Arc<dyn StepRunner>,
    ) -> Core {
        Core::spawn_inner(path, dispatcher, runner, None, None)
    }

    /// [`Core::spawn_with_engine`] with an explicit team-publishing config (DES-TEAMING-002 P1) —
    /// the bus, the team outbox and the retry schedule — instead of [`TeamConfig::for_store`]'s
    /// env-derived one. For tests that must not touch process env or a real home, and that scale
    /// the 31 s bound down.
    #[doc(hidden)]
    pub fn spawn_with_engine_team(
        path: impl Into<String>,
        dispatcher: std::sync::Arc<dyn wicked_council::types::Dispatcher + Send + Sync>,
        runner: std::sync::Arc<dyn StepRunner>,
        team: TeamConfig,
    ) -> Core {
        Core::spawn_inner(path, dispatcher, runner, None, Some(team))
    }

    /// [`Core::spawn_with_engine_team`] plus the team supervisor on the bus (DES-TEAMING-002 T6),
    /// with an injected member host and council — for tests that exercise the supervisor end to
    /// end without real ACP seats. `exec_bus` turns exec mediation on as
    /// [`Core::spawn_with_engine_exec`] does; `tune` adjusts the supervisor's bounds.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_with_engine_team_supervised(
        path: impl Into<String>,
        dispatcher: std::sync::Arc<dyn wicked_council::types::Dispatcher + Send + Sync>,
        runner: std::sync::Arc<dyn StepRunner>,
        team: TeamConfig,
        exec_bus: Option<String>,
        host: std::sync::Arc<dyn crate::team::MonitorHost>,
        council: std::sync::Arc<dyn crate::team::supervisor::Council>,
        tune: impl FnOnce(&mut crate::team::supervisor::SupervisorConfig),
    ) -> Core {
        let boot_ms = crate::interaction::now_millis();
        let mut core = Core::spawn_inner(path, dispatcher, runner, exec_bus, Some(team.clone()));
        if let Some(mut cfg) = crate::team::supervisor::SupervisorConfig::from_team(&team, boot_ms)
        {
            cfg.engine = Some(core.tx.clone());
            tune(&mut cfg);
            let tx = core.tx.clone();
            let live: crate::team::supervisor::LiveRuns = std::sync::Arc::new(move || {
                let (reply, rx) = channel();
                tx.send(Command::LiveTeamRuns { reply })
                    .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
                rx.recv()
                    .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
            });
            core._team_supervisor = Some(Arc::new(crate::team::supervisor::spawn(
                cfg, host, council, live,
            )));
        }
        core
    }

    /// Spawn with the Law 1 EXECUTION-MEDIATION SEAM (DES-EXEC-001 §2.3) turned ON EXPLICITLY against the
    /// bus db at `bus_db_path` — the actor publishes `wicked.task.dispatched` for a `cli-runner`
    /// subscriber instead of dispatching units in-process, and consumes `wicked.task.completed` back. This
    /// is the env-free entry (no `WICKED_BUS_EXEC` global) so a test can prove the round-trip without
    /// racing other tests on process env. Production opts in via `WICKED_BUS_EXEC` + `WICKED_BUS_DB`
    /// (read by [`spawn_with_engine`]).
    pub fn spawn_with_engine_exec(
        path: impl Into<String>,
        dispatcher: std::sync::Arc<dyn wicked_council::types::Dispatcher + Send + Sync>,
        runner: std::sync::Arc<dyn StepRunner>,
        bus_db_path: impl Into<String>,
    ) -> Core {
        Core::spawn_inner(path, dispatcher, runner, Some(bus_db_path.into()), None)
    }

    /// Spawn the store actor with a [`PersistentStepRunner`] as the execution seam — units within
    /// the same run share a single live PTY session (no per-unit cold-start). Uses the real council
    /// dispatcher. The returned `Core` also exposes a [`PersistentStepRunner`] handle so the caller
    /// can call [`PersistentStepRunner::drop_session`] after each run completes.
    pub fn spawn_with_pty_sessions(
        path: impl Into<String>,
    ) -> (Core, std::sync::Arc<PersistentStepRunner>) {
        // (core#1390) One resolution of the store path, for the actor and the read model alike.
        let path = read_model::resolve_spec(path.into());
        let (tx, rx) = channel();
        let self_tx = tx.clone();
        let pty = terminal::new_map();
        let pty_actor = pty.clone();
        let runner = std::sync::Arc::new(session_runner::PersistentStepRunner::new(
            tx.clone(),
            pty.clone(),
        ));
        let runner_actor = runner.clone();
        // Captured before `path` moves into the actor thread: the handle needs the same store path to
        // resolve the event-log root, and both sides must agree (see `actor::sidecar_base`).
        let log_path = path.clone();
        let log_losses_at_open = log_losses(&log_path);
        let team_cfg = crate::team::publish::TeamConfig::for_store(&log_path);
        // Each actor gets its own lifecycle maps (epoch tracking + tombstone).
        let lifecycle_arc = std::sync::Arc::new(std::sync::Mutex::new(
            crate::acp_runner::ElicitationMaps::new(),
        ));
        // DES-TEAMING-002 T0: the launch bridge is armed below, on THIS (the caller's) thread, never
        // the actor's; the actor starts first and joins the bridge from `bus_bridge` at its exit.
        let bus_bridge: crate::bus::BridgeSlot = Default::default();
        let bus_bridge_actor = bus_bridge.clone();
        // The host's standing QE word (`set_qe_acceptance_off`), shared with the actor (campaign
        // nodes) and the bus bridge (bus requests).
        let qe_host = crate::assurance::HostQeAcceptance::from_env();
        let qe_host_actor = qe_host.clone();
        let team_link = crate::team::publish::TeamLink::spawn(&team_cfg, tx.clone());
        let team_publishes = matches!(team_link, crate::team::publish::TeamLink::Publisher { .. });
        let stats = Arc::new(actor_stats::ActorStats::starting());
        let stats_actor = stats.clone();
        let reads = Arc::new(read_model::ReadModel::for_store(&log_path, stats.clone()));
        let (actor_exited, actor_exit) = actor_exit_signal();
        std::thread::spawn(move || {
            // Dropped after `actor::run` returns, i.e. after its store connection closed (core#1305).
            let _exited = actor_exited;
            actor::run(
                bus_bridge_actor,
                path,
                rx,
                self_tx,
                decision::real_dispatcher(),
                runner_actor,
                pty_actor,
                None,
                false, // is_acp
                Some(lifecycle_arc),
                team_link,
                qe_host_actor,
                stats_actor,
            )
        });
        // Arm the launch bridge (bounded handshake) while the actor starts; `spawn` returns only once
        // it polls strictly after the bus tail as of now, or has reported itself not armed.
        let bus_bridge_state = arm_bus_bridge(&tx, &bus_bridge, &qe_host);
        let core = Core {
            tx: tx.clone(),
            run_read_model: reads,
            stats,
            team_publishes,
            pty,
            log_root: actor::event_log_root(&log_path),
            log_losses_at_open,
            bus_bridge_state,
            qe_host,
            team: team_cfg,
            _team_supervisor: None,
            _actor_exit: actor_exit,
            _shutdown: Arc::new(ShutdownGuard { tx }),
        };
        (core, runner)
    }

    /// Spawn the store actor with an [`AcpStepRunner`] as the execution seam (every unit runs its
    /// CLI's headless mode on the wrapped carrier since C5). Uses the real council dispatcher. The
    /// returned `Core` also exposes the [`AcpStepRunner`] handle. See [`Core::spawn`] for the
    /// simpler version that manages the runner internally.
    pub fn spawn_with_acp_sessions(
        path: impl Into<String>,
    ) -> (Core, std::sync::Arc<AcpStepRunner>) {
        // (core#678 item 1) Probe the host's repository boundary ONCE, at boot — cached for every
        // later floor and for `host_boundary()`, so a host that cannot contain a verify floor is
        // known before a run spends on councils.
        let _ = crate::worker_sandbox::host_boundary();
        let (tx, rx) = channel();
        // (core#1390) One resolution of the store path, for the actor and the read model alike.
        let path = read_model::resolve_spec(path.into());
        let self_tx = tx.clone();
        let pty = terminal::new_map();
        let pty_actor = pty.clone();
        // The runner knows the store it serves (codex round 8): the database's canonical parent is
        // the daemon's operational state home, fenced on every launch — snapshot or not.
        let runner = std::sync::Arc::new(AcpStepRunner::new_for_store(tx.clone(), &path));
        // Share the maps already inside the runner so the actor and the execution layer use a
        // single consistent lock.
        let actor_maps = runner.elicitation_maps().clone();
        let runner_actor = runner.clone();
        // Captured before `path` moves into the actor thread: the handle needs the same store path to
        // resolve the event-log root, and both sides must agree (see `actor::sidecar_base`).
        let log_path = path.clone();
        let log_losses_at_open = log_losses(&log_path);
        let team_cfg = crate::team::publish::TeamConfig::for_store(&log_path);
        // DES-TEAMING-002 T6: this process's boot — an attempt claimed before it is dead (§4.7).
        let boot_ms = crate::interaction::now_millis();
        // The carrier publishes a claimed attempt's checkpoints and steer rows on the same bus and
        // outbox as the engine and the worker thread.
        if let Some(r) = crate::team::runner::TeamRunner::from_config(&team_cfg) {
            runner.install_team_runner(r);
        }
        // DES-TEAMING-002 T0: the launch bridge is armed below, on THIS (the caller's) thread, never
        // the actor's; the actor starts first and joins the bridge from `bus_bridge` at its exit.
        let bus_bridge: crate::bus::BridgeSlot = Default::default();
        let bus_bridge_actor = bus_bridge.clone();
        // The host's standing QE word (`set_qe_acceptance_off`), shared with the actor (campaign
        // nodes) and the bus bridge (bus requests).
        let qe_host = crate::assurance::HostQeAcceptance::from_env();
        let qe_host_actor = qe_host.clone();
        let team_link = crate::team::publish::TeamLink::spawn(&team_cfg, tx.clone());
        let team_publishes = matches!(team_link, crate::team::publish::TeamLink::Publisher { .. });
        let stats = Arc::new(actor_stats::ActorStats::starting());
        let stats_actor = stats.clone();
        let reads = Arc::new(read_model::ReadModel::for_store(&log_path, stats.clone()));
        let publishes = matches!(team_link, crate::team::publish::TeamLink::Publisher { .. });
        let (actor_exited, actor_exit) = actor_exit_signal();
        std::thread::spawn(move || {
            // Dropped after `actor::run` returns, i.e. after its store connection closed (core#1305).
            let _exited = actor_exited;
            actor::run(
                bus_bridge_actor,
                path,
                rx,
                self_tx,
                decision::real_dispatcher(),
                runner_actor,
                pty_actor,
                None,
                true, // is_acp
                Some(actor_maps),
                team_link,
                qe_host_actor,
                stats_actor,
            )
        });
        // Arm the launch bridge (bounded handshake) while the actor starts; `spawn` returns only once
        // it polls strictly after the bus tail as of now, or has reported itself not armed.
        let bus_bridge_state = arm_bus_bridge(&tx, &bus_bridge, &qe_host);
        // DES-TEAMING-002 T6: the team supervisor on the bus — armed only from the engine's live
        // teamed runs (P1's replay set) and from `path.started` rows. Its members run through a
        // WEAK handle on this runner; its councils go through the engine's one council entry
        // point. No bus (or no publisher) = no team run, so no supervisor.
        let supervisor = crate::team::supervisor::SupervisorConfig::from_team(&team_cfg, boot_ms)
            .filter(|_| publishes)
            .map(|mut cfg| {
                // (T4) The supervisor's diff re-scores come back on the actor's channel.
                cfg.engine = Some(tx.clone());
                let host: std::sync::Arc<dyn crate::team::MonitorHost> =
                    std::sync::Arc::new(crate::acp_runner::RunnerHost::new({
                        let r: std::sync::Arc<dyn StepRunner> = runner.clone();
                        std::sync::Arc::downgrade(&r)
                    }));
                let council: std::sync::Arc<dyn crate::team::supervisor::Council> =
                    std::sync::Arc::new(crate::team::supervisor::ActorCouncil {
                        tx: tx.clone(),
                        lock_path: crate::cli_runner::HostCouncilLock::host_path(),
                    });
                let live_tx = tx.clone();
                let live: crate::team::supervisor::LiveRuns = std::sync::Arc::new(move || {
                    let (reply, rx) = channel();
                    live_tx
                        .send(Command::LiveTeamRuns { reply })
                        .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
                    rx.recv()
                        .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
                });
                Arc::new(crate::team::supervisor::spawn(cfg, host, council, live))
            });
        let core = Core {
            tx: tx.clone(),
            run_read_model: reads,
            stats,
            team_publishes,
            pty,
            log_root: actor::event_log_root(&log_path),
            log_losses_at_open,
            bus_bridge_state,
            qe_host,
            team: team_cfg,
            _team_supervisor: supervisor,
            _actor_exit: actor_exit,
            _shutdown: Arc::new(ShutdownGuard { tx }),
        };
        (core, runner)
    }

    fn spawn_inner(
        path: impl Into<String>,
        dispatcher: std::sync::Arc<dyn wicked_council::types::Dispatcher + Send + Sync>,
        runner: std::sync::Arc<dyn StepRunner>,
        exec_bus: Option<String>,
        team: Option<crate::team::publish::TeamConfig>,
    ) -> Core {
        let (tx, rx) = channel();
        // (core#1390) One resolution of the store path, for the actor and the read model alike.
        let path = read_model::resolve_spec(path.into());
        let self_tx = tx.clone();
        // The off-actor PTY I/O map: one clone drives write/resize from `Core`, one is owned by the
        // actor for open/close/shutdown. Both reach the same sessions behind its mutex.
        let pty = terminal::new_map();
        let pty_actor = pty.clone();
        // Captured before `path` moves into the actor thread (see `spawn_with_pty_sessions`).
        let log_path = path.clone();
        let log_losses_at_open = log_losses(&log_path);
        let team_cfg =
            team.unwrap_or_else(|| crate::team::publish::TeamConfig::for_store(&log_path));
        let spawn_lifecycle_arc = std::sync::Arc::new(std::sync::Mutex::new(
            crate::acp_runner::ElicitationMaps::new(),
        ));
        // DES-TEAMING-002 T0: the launch bridge is armed below, on THIS (the caller's) thread, never
        // the actor's; the actor starts first and joins the bridge from `bus_bridge` at its exit.
        let bus_bridge: crate::bus::BridgeSlot = Default::default();
        let bus_bridge_actor = bus_bridge.clone();
        // The host's standing QE word (`set_qe_acceptance_off`), shared with the actor (campaign
        // nodes) and the bus bridge (bus requests).
        let qe_host = crate::assurance::HostQeAcceptance::from_env();
        let qe_host_actor = qe_host.clone();
        let team_link = crate::team::publish::TeamLink::spawn(&team_cfg, tx.clone());
        let team_publishes = matches!(team_link, crate::team::publish::TeamLink::Publisher { .. });
        let stats = Arc::new(actor_stats::ActorStats::starting());
        let stats_actor = stats.clone();
        let reads = Arc::new(read_model::ReadModel::for_store(&log_path, stats.clone()));
        let (actor_exited, actor_exit) = actor_exit_signal();
        std::thread::spawn(move || {
            // Dropped after `actor::run` returns, i.e. after its store connection closed (core#1305).
            let _exited = actor_exited;
            actor::run(
                bus_bridge_actor,
                path,
                rx,
                self_tx,
                dispatcher,
                runner,
                pty_actor,
                exec_bus,
                false, // is_acp
                Some(spawn_lifecycle_arc),
                team_link,
                qe_host_actor,
                stats_actor,
            )
        });
        // Arm the launch bridge (bounded handshake) while the actor starts; `spawn` returns only once
        // it polls strictly after the bus tail as of now, or has reported itself not armed.
        let bus_bridge_state = arm_bus_bridge(&tx, &bus_bridge, &qe_host);
        Core {
            tx: tx.clone(),
            run_read_model: reads,
            stats,
            team_publishes,
            pty,
            log_root: actor::event_log_root(&log_path),
            log_losses_at_open,
            bus_bridge_state,
            qe_host,
            team: team_cfg,
            _team_supervisor: None,
            _actor_exit: actor_exit,
            _shutdown: Arc::new(ShutdownGuard { tx }),
        }
    }

    /// Subscribe to the live event stream. Returns a receiver that gets every [`CoreEvent`] emitted
    /// after this call (the UI watches work happen instead of polling).
    pub fn subscribe(&self) -> Receiver<CoreEvent> {
        let (s, r) = channel();
        let _ = self.tx.send(Command::Subscribe(s));
        r
    }

    /// Connect this Core to a wicked-bus event log (DES-EXEC-001 §2.5): spawn the launch bridge — a
    /// dedicated poller thread that turns each `wicked.run.requested {workflow, problem, args}` on the
    /// bus into a `LaunchRun` on this actor, and emits `wicked.run.launched` back onto the bus when a
    /// run starts. `roster` is the council seats a launched run runs with (a caller passes
    /// [`registry_roster`] in production). The returned [`BusBridge`] owns the thread — drop it (or
    /// call [`BusBridge::stop`]) to stop polling. The poller polls through the process-wide shared
    /// bus handle ([`BusDb::shared`]); it is actor-safe because it runs entirely off the actor thread
    /// and reaches the actor only via commands.
    pub fn connect_bus(
        &self,
        bus_db_path: impl Into<String>,
        roster: Vec<AgenticCli>,
    ) -> BusBridge {
        bus::connect(
            self.tx.clone(),
            bus_db_path,
            roster,
            EntityMode::Shared,
            std::time::Duration::from_millis(200),
            self.qe_host.clone(),
        )
    }

    /// (QE acceptance) Turn QE acceptance OFF for the launches the engine makes on its own — campaign
    /// nodes as they dispatch, and bus `wicked.crew.run.requested` requests — with this reason
    /// (non-empty), or back on with `None`. A host's own launches (`launch_run`) carry their word in
    /// [`LaunchSpec::qe_acceptance`] and are not affected. While it is off, such a launch that gives
    /// no QE word of its own (`skip_qe_acceptance_reason` / `force_qe_acceptance` on its run spec or
    /// request args) and whose contract requires QE acceptance is skipped with `reason`, persisted
    /// and labelled exactly like an operator skip ("QE acceptance skipped by operator: <reason>",
    /// `basis: "operator"`) on the run, every gate and the delivery. A launch whose contract does
    /// not require it is left as it is: the setting is never a refusal. Read at each launch. A
    /// `Core` starts with [`crate::assurance::QE_ACCEPTANCE_OFF_ENV`]'s reason when the host set it
    /// before spawning (so no bus request can launch under the default in between).
    pub fn set_qe_acceptance_off(&self, reason: Option<String>) -> Result<(), String> {
        self.qe_host.set(reason)
    }

    /// The standing reason while QE acceptance is off for engine-originated launches, else `None`.
    pub fn qe_acceptance_off(&self) -> Option<String> {
        self.qe_host.get()
    }

    /// (core#1390) The actor's per-command timing — p50/p99/max per command variant over its last
    /// runs, the slow commands (at or past `WICKED_ACTOR_SLOW_MS`, default 1000) — and how many
    /// commands waited behind it. Read without the actor: it answers while the actor is busy.
    pub fn actor_stats(&self) -> actor_stats::ActorStatsView {
        self.stats.view(actor_stats::slow_threshold_from_env())
    }

    /// (core#2101) Stop the engine now and wait, at most `within` in all, until its actor has
    /// returned (the `Shutdown` arm drains every run's held output) and the log's writer has
    /// written what it drained ([`event_log::flush`]). For a host that ends its own process (crew's
    /// daemon exits with `process.exit`, where no handle is dropped): call it before exiting, never
    /// from the actor's own thread (it would wait out `within`). The team supervisor, if any, is
    /// asked to stop. True only when the actor returned (not a panic), the barrier was reached in
    /// time and the writer lost no record under this core's log since the core opened (a loss stays
    /// a loss after a later write marks it with a gap); false means some output may not be on disk. Once the actor has returned, its commands fail as stopped; reads served off the
    /// actor (`actor_stats`, `run_events`) still answer.
    pub fn shutdown(&self, within: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + within;
        let _ = self.tx.send(Command::Shutdown);
        if let Some(supervisor) = &self._team_supervisor {
            supervisor.stop();
        }
        self._actor_exit.wait_until(deadline) == Some(true)
            && crate::event_log::flush_within(
                deadline.saturating_duration_since(std::time::Instant::now()),
            )
            && self
                .log_root
                .as_deref()
                .map_or(0, crate::event_log::losses_under)
                == self.log_losses_at_open
    }

    /// Liveness probe — emits a `Heartbeat` to subscribers and waits for the actor to ack.
    pub fn ping(&self) {
        let (reply, rx) = channel();
        if self.tx.send(Command::Ping(reply)).is_ok() {
            let _ = rx.recv();
        }
    }

    /// Launch a full governed session. Fire-and-forget: returns the session id immediately while the
    /// run proceeds on the actor thread, streaming progress (and any failure) as [`CoreEvent`]s.
    /// `subscribe()` BEFORE calling this to catch the whole sequence.
    pub fn launch(&self, mut spec: LaunchSpec) -> String {
        if spec.session_id.trim().is_empty() {
            spec.session_id = format!(
                "sess-{}",
                pipeline::deterministic_id(&[&spec.problem, &spec.clis.len().to_string()])
            );
        }
        let session_id = spec.session_id.clone();
        let _ = self.tx.send(Command::Launch(spec));
        session_id
    }

    /// Launch an INTERACTIVE, resumable run. Plans + distributes on the actor, then executes each
    /// unit off-thread (the actor stays responsive). Returns the run id, or a [`RunBusy`] error if a
    /// run with that id is already in flight. Progress arrives as [`CoreEvent`]s — `subscribe()`
    /// first to catch the whole sequence.
    pub fn launch_run(&self, spec: LaunchSpec) -> anyhow::Result<String> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::LaunchRun { spec, reply })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Resume an interactive run from its persisted cursor (after a pause, crash, or a fresh
    /// process). Re-dispatches the next not-yet-done unit. Returns the resulting status, or a
    /// [`RunBusy`] error if the run is already in flight.
    pub fn resume_run(&self, run_id: &str) -> anyhow::Result<SessionStatus> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::ResumeRun {
                run_id: run_id.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Resolve a human-confirm gate on a PAUSED run: [`HumanDecision::Approve`] (optionally amending
    /// the next unit's instruction) resumes execution; [`HumanDecision::Reject`] cancels the run.
    /// Errors if the run is not currently paused at a gate.
    pub fn confirm_gate(
        &self,
        run_id: &str,
        decision: HumanDecision,
    ) -> anyhow::Result<SessionStatus> {
        self.confirm_gate_as(run_id, decision, None)
    }

    /// [`Self::confirm_gate`] naming WHO answered (the gate API's actor). An approve at a
    /// `judge_unavailable` escalation is then recorded as the operator's judgment by that actor.
    pub fn confirm_gate_as(
        &self,
        run_id: &str,
        decision: HumanDecision,
        actor: Option<String>,
    ) -> anyhow::Result<SessionStatus> {
        self.confirm_gate_expecting(run_id, decision, actor, None)
    }

    /// (DES-CATALOG-002 §4.6) [`Self::confirm_gate_as`] with what the answer EXPECTS the open gate
    /// to be: its unit `ord` and, at a `plan_approval` gate, its plan revision. The engine compares
    /// them inside its serialized decision path and refuses a mismatch with an error that starts
    /// `gate_changed:` ([`crate::workflow::GATE_CHANGED`]), so an answer to a plan that was
    /// replaced (a re-plan that landed after the caller's read, a second tab) never applies. A
    /// plan-gate SEND-BACK (`RequestChanges` at `plan_approval`) is accepted only with the plan
    /// revision: the lead re-plans with the note, and the next revision is held for approval.
    pub fn confirm_gate_expecting(
        &self,
        run_id: &str,
        decision: HumanDecision,
        actor: Option<String>,
        expect: Option<crate::workflow::GateExpect>,
    ) -> anyhow::Result<SessionStatus> {
        self.submit_gate_answer(run_id, decision, actor, expect, None, false)
    }

    /// [`Self::confirm_gate_expecting`], saying whether a PERSON answered.
    /// While delivery approval is required, an approve at a `deliver` gate is accepted only with
    /// `answered_by_human`; otherwise it is refused with an error that starts
    /// `DELIVERY_HUMAN_REQUIRED:` and the gate stays open, unanswered. The older entry points
    /// ([`Self::confirm_gate`], [`Self::confirm_gate_as`], [`Self::confirm_gate_expecting`]) say
    /// nothing, so they are treated as not a person there (fail closed, like the operator pick's
    /// [`Self::resolve_elicitation`]). No other gate or answer depends on the flag.
    pub fn confirm_gate_by(
        &self,
        run_id: &str,
        decision: HumanDecision,
        actor: Option<String>,
        expect: Option<crate::workflow::GateExpect>,
        answered_by_human: bool,
    ) -> anyhow::Result<SessionStatus> {
        self.submit_gate_answer(run_id, decision, actor, expect, None, answered_by_human)
    }

    /// Answer one specific terminal chat opening and append its next answer in one actor command.
    /// An old opening or a spent request id returns `gate_changed:` without holding an edit.
    pub fn continue_chat_turn(
        &self,
        run_id: &str,
        plan: PlanSteps,
        request_id: &str,
        expect_ord: u32,
        expect_gate_seq: u32,
        actor: Option<String>,
    ) -> anyhow::Result<SessionStatus> {
        let request_id = request_id.trim();
        if request_id.is_empty()
            || plan.touch.is_some()
            || plan.floor_override.is_some()
            || plan.monitors.is_some()
            || plan.steps.len() != 1
        {
            anyhow::bail!("a chat turn needs a request id and just one answer step");
        }
        self.submit_gate_answer(
            run_id,
            HumanDecision::Approve {
                amend: None,
                amend_scope: Default::default(),
            },
            actor,
            Some(crate::workflow::GateExpect {
                ord: Some(expect_ord),
                plan_rev: None,
                gate_seq: Some(expect_gate_seq),
            }),
            Some(crate::plan_gate::HeldEdit {
                request_id: request_id.to_string(),
                steps: plan.steps,
            }),
            false,
        )
    }

    fn submit_gate_answer(
        &self,
        run_id: &str,
        decision: HumanDecision,
        actor: Option<String>,
        expect: Option<crate::workflow::GateExpect>,
        next_turn: Option<crate::plan_gate::HeldEdit>,
        answered_by_human: bool,
    ) -> anyhow::Result<SessionStatus> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::ConfirmGate {
                run_id: run_id.to_string(),
                decision,
                actor,
                expect,
                next_turn,
                answered_by_human,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// (DES-STANDIN-001 §3.8, §3.10) USE STAND-INS at `run_id`'s open `stand_in_needed` gate —
    /// studio's `{approve: true, action: "use_stand_ins", scope}`: the consent (`scope` `job` |
    /// `always`, `by` = `actor`, recorded `via: "grant"`) goes on the run's contract and exactly the
    /// held check continues, on a stand-in where no real helper can take it. Refused at any other
    /// gate, on a run that is not stand-in-aware or runs reduced, and (through `expect`) for a gate
    /// that is no longer the open one. Idempotent per gate: the gate it answered is closed.
    pub fn grant_stand_ins(
        &self,
        run_id: &str,
        scope: &str,
        actor: Option<String>,
        gate_seq: u32,
        ord: Option<u32>,
    ) -> anyhow::Result<SessionStatus> {
        // (DES-STANDIN-001 §3.10, T-R12) A grant always names the opening it answers: a delayed
        // grant never answers a later `stand_in_needed` opening (`gate_changed`).
        self.confirm_gate_expecting(
            run_id,
            HumanDecision::UseStandIns {
                scope: scope.to_string(),
            },
            actor,
            Some(crate::workflow::GateExpect {
                ord,
                plan_rev: None,
                gate_seq: Some(gate_seq),
            }),
        )
    }

    /// (rejudge) Whether `run_id`'s open gate can RE-RUN ITS JUDGE now
    /// ([`HumanDecision::Rejudge`], wire action `rejudge`): it applies to a unit denied
    /// `judge_unavailable`, and is available when the engine's own judge selection names a seat as
    /// the run's roster, bench and the registry stand now. Read-only.
    pub fn rejudge_readiness(&self, run_id: &str) -> anyhow::Result<RejudgeReadiness> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::RejudgeReadiness {
                run_id: run_id.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// (studio#1170, crew#1512) Every answer the run's open gate takes NOW — its token, what it
    /// does at this gate, whether it needs a note, and a reassign's seats — computed by running
    /// each candidate through the decision path's own pre-checks, so the list is exactly what
    /// [`Core::confirm_gate`] (and a parked reassign) accepts — except at an Apps publish's consent
    /// gate, judged on the QE record's tree (a tree changed since the QE PASS is refused on answer,
    /// wicked-core#1534). `None` when the run is not awaiting
    /// a human. Roster and review checks leave the store and seat directories unchanged.
    ///
    /// (core#1795) Answered off the actor from the read model, in one read transaction, so a gate
    /// card does not queue behind a long command (a worktree snapshot). It goes through the actor
    /// (and waits for it) when the store has no read model, or when the read-model read fails: the
    /// connection cannot be opened, its transaction fails, or the fold errs (an unknown run). The
    /// list is advisory: [`Core::confirm_gate`] checks the answer again on the actor.
    pub fn gate_actions(&self, run_id: &str) -> anyhow::Result<Option<GateActions>> {
        if let Some(listed) = self
            .run_read_model
            .read(|s| actor::gate_actions::gate_actions(s, run_id))
        {
            return Ok(listed);
        }
        let (reply, rx) = channel();
        self.tx
            .send(Command::GateActions {
                run_id: run_id.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Cancel a run — mark it terminally `Cancelled` and stop advancing it. Safe to call whether the
    /// run is executing or paused.
    pub fn cancel_run(&self, run_id: &str) -> anyhow::Result<SessionStatus> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::CancelRun {
                run_id: run_id.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// (core#1434) Whether a cancel's worktree cleanup for `run_id` is still going: the reap runs
    /// off the actor after the cancel replies, and a kept tree's `worktreeRetained` is said when it
    /// ends. Asked through the actor, so a `false` answer comes after that event was emitted: a
    /// caller that keeps reading events until this answers `false` sees the outcome.
    pub fn worktree_cleanup_pending(&self, run_id: &str) -> anyhow::Result<bool> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::WorktreeCleanupPending {
                run_id: run_id.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Open an operator question for a still-bound unit on a nonterminal run, through the actor.
    pub fn open_ask(&self, token: &str, request: AskRequest) -> Result<AskTicket, AskError> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::OpenAsk {
                unit: token.into(),
                request,
                reply,
            })
            .map_err(|_| AskError::RunEnded("core actor stopped".into()))?;
        rx.recv()
            .map_err(|_| AskError::RunEnded("core actor dropped the reply".into()))?
    }

    /// The unit `token` is bound to, as JSON (`invalid_token: …` otherwise); records nothing.
    pub fn ask_unit_json(&self, token: &str) -> Result<String, String> {
        ask::ask_unit_json(token)
    }

    /// JSON face for the napi binding. The capability is never inferred from caller identity.
    pub fn open_ask_json(&self, request_json: &str) -> Result<String, String> {
        ask::open_ask_json(self, request_json)
    }

    /// Close a question once; a concurrent human resolution wins if it removed the ticket first.
    pub fn close_ask(&self, elicitation_id: &str, reason: &str) -> bool {
        let (reply, rx) = channel();
        self.tx
            .send(Command::CloseAsk {
                id: elicitation_id.into(),
                reason: reason.into(),
                reply,
            })
            .is_ok()
            && rx.recv().unwrap_or(false)
    }

    /// Resolve a pending ACP elicitation for `run_id`. The `action` must be one of `"accept"`,
    /// `"decline"`, or `"cancel"`; `response` carries the human's typed/selected value when
    /// `action == "accept"`, and is `None` otherwise.
    ///
    /// Returns `Ok(())` when the elicitation was found and the resolution was delivered to the
    /// waiting turn, or an error when no matching elicitation exists (already resolved, unknown
    /// run, or elicitation not supported for this runner).
    pub fn resolve_elicitation(
        &self,
        run_id: &str,
        elicitation_id: &str,
        action: String,
        response: Option<serde_json::Value>,
    ) -> anyhow::Result<()> {
        self.resolve_elicitation_as(run_id, elicitation_id, action, response, false)
    }

    /// [`Self::resolve_elicitation`], saying whether a PERSON answered. Only an
    /// `answered_by_human` accept of an offered choice on a run's deciding step can be recorded as
    /// the operator's pick; any other caller resolves the question and records no pick.
    pub fn resolve_elicitation_as(
        &self,
        run_id: &str,
        elicitation_id: &str,
        action: String,
        response: Option<serde_json::Value>,
        answered_by_human: bool,
    ) -> anyhow::Result<()> {
        let (reply, rx) = std::sync::mpsc::sync_channel(1);
        self.tx
            .send(Command::ResolveElicitation {
                run_id: run_id.to_string(),
                elicitation_id: elicitation_id.to_string(),
                action,
                response,
                answered_by_human,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Register a git repository the orchestrator can run within. Validates it is a git repo with at
    /// least one commit; returns the persisted [`RepoEntry`] (with its resolved id + default branch).
    pub fn register_repo(&self, spec: RepoSpec) -> anyhow::Result<RepoEntry> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::RegisterRepo { spec, reply })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Unregister a repository, returning false if it is unknown. Refuses live runs, graph leases,
    /// and project memberships. Leaves the checkout folder, code graph database, and worktrees on
    /// disk.
    pub fn unregister_repo(&self, repo_id: &str) -> anyhow::Result<bool> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::UnregisterRepo {
                repo_id: repo_id.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// (core#1043 part 2) Turn the seat layers `off` off for the repo `repo_id` (`[]` turns every
    /// layer back on): its seats' images leave them out from the next unit dispatched. Each id must
    /// be in the layer catalog (`go`, `java`, `node`, `python`, `rust`); an unknown id or repo is
    /// refused by name. Returns the updated [`RepoEntry`], whose `seat_layers` show the result.
    pub fn set_repo_seat_layers_off(
        &self,
        repo_id: &str,
        off: Vec<String>,
    ) -> anyhow::Result<RepoEntry> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::SetRepoSeatLayersOff {
                repo_id: repo_id.to_string(),
                off,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        let mut entry = rx
            .recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))??;
        // (DES-2047b) What a person sees, derived on the caller's thread, never on the actor.
        crate::repo::shown(&mut entry);
        Ok(entry)
    }

    /// (core#1043 part 3) Set the repo `repo_id`'s own seat base image (`None` or a blank reference
    /// clears it): its seats are built on that local image instead of the daemon's base from the
    /// next unit dispatched, with no toolchain layer composed on it, and a base the container
    /// runtime lacks is refused at the arm (`seat_base_missing`), never pulled. A reference that is
    /// not a local image name, or an unknown repo, is refused by name and nothing is written.
    /// Returns the updated [`RepoEntry`].
    pub fn set_repo_seat_base_image(
        &self,
        repo_id: &str,
        image: Option<String>,
    ) -> anyhow::Result<RepoEntry> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::SetRepoSeatBaseImage {
                repo_id: repo_id.to_string(),
                image,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        let mut entry = rx
            .recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))??;
        // (DES-2047b) What a person sees, derived on the caller's thread, never on the actor.
        crate::repo::shown(&mut entry);
        Ok(entry)
    }

    /// (core#2024) Set the repo `repo_id`'s own seat memory limit (`None` or a blank size clears
    /// it): its seats get that limit instead of the daemon's (`WICKED_SEAT_MEMORY`, else `3g`) from
    /// the next unit dispatched. A size that is not a whole number with a unit (`6g`, `512m`), or an
    /// unknown repo, is refused by name and nothing is written. Returns the updated [`RepoEntry`].
    pub fn set_repo_seat_memory(
        &self,
        repo_id: &str,
        memory: Option<String>,
    ) -> anyhow::Result<RepoEntry> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::SetRepoSeatMemory {
                repo_id: repo_id.to_string(),
                memory,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        let mut entry = rx
            .recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))??;
        // (DES-2047b) What a person sees, derived on the caller's thread, never on the actor.
        crate::repo::shown(&mut entry);
        Ok(entry)
    }

    /// List every registered repository, with what each one's checkout shows a person (its layer
    /// rows and the partial-clone warning, core#1933 and core#2047).
    pub fn list_repos(&self) -> anyhow::Result<Vec<RepoEntry>> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::ListRepos { reply })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        let mut repos = rx
            .recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))??;
        // (core#1933, DES-2047b) What a person sees, derived here on the caller's thread (the
        // binding's pool), never on the actor: it reads the disk and runs git.
        for entry in &mut repos {
            crate::repo::shown(entry);
        }
        Ok(repos)
    }

    // ── Projects (DES-PROJECT-001) ───────────────────────────────────────────────
    // Writes go through the actor (the single writer); reads are open_store_ro at the
    // binding layer, exactly like governance reads.

    /// Apply the recorded workflow contract to one subject in a single read snapshot.
    /// Calling this method cannot approve a gate or deliver work.
    pub fn job_decision(
        &self,
        run_id: &str,
        about: assurance::validation::About,
    ) -> anyhow::Result<Option<assurance::validation::JobDecision>> {
        if let Some(view) = self
            .run_read_model
            .read(|s| assurance::validation::job_decision(s, run_id, &about))
        {
            if !view.as_ref().is_some_and(|row| row.needs_actions()) {
                return Ok(view);
            }
        }
        let (reply, rx) = channel();
        self.tx
            .send(Command::JobDecision {
                run_id: run_id.to_owned(),
                about,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Read the effective workflow contract and evidence from a single snapshot.
    /// No transcript, command arguments or file contents are returned.
    pub fn workflow_bom(
        &self,
        run_id: &str,
    ) -> anyhow::Result<Option<assurance::bom::WorkflowBom>> {
        if let Some(view) = self
            .run_read_model
            .read(|s| assurance::bom::read(s, run_id))
        {
            return Ok(view);
        }
        let (reply, rx) = channel();
        self.tx
            .send(Command::WorkflowBom {
                run_id: run_id.to_owned(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Check the exact tree about to leave this job. The host resolves the tree
    /// from the final immutable commit and still enforces every other gate.
    pub fn delivery_review(
        &self,
        run_id: &str,
        tree: &str,
    ) -> anyhow::Result<assurance::DeliveryReview> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::DeliveryReview {
                run_id: run_id.to_owned(),
                tree: tree.to_owned(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// A fresh or upgraded installation requires sign-off for work lacking an independent review.
    pub fn delivery_approval(&self) -> anyhow::Result<assurance::DeliveryApprovalView> {
        self.delivery_approval_request(None)
    }

    /// The host authorizes the signed-in administrator, and the actor records the change.
    pub fn set_delivery_approval(
        &self,
        required: bool,
        expected_sequence: u32,
        actor_id: &str,
    ) -> anyhow::Result<assurance::DeliveryApprovalView> {
        self.delivery_approval_request(Some((required, expected_sequence, actor_id.to_owned())))
    }

    fn delivery_approval_request(
        &self,
        change: Option<(bool, u32, String)>,
    ) -> anyhow::Result<assurance::DeliveryApprovalView> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::DeliveryApproval { change, reply })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// The service-wide or project review minimum, including the service's requirement.
    pub fn review_minimum(
        &self,
        project_id: Option<&str>,
    ) -> anyhow::Result<assurance::ReviewMinimumView> {
        self.review_minimum_request(project_id, None)
    }

    /// Set the review requirement. The host authenticates the administrator.
    pub fn set_review_minimum(
        &self,
        required: bool,
        expected_sequence: u32,
        actor_id: &str,
        project_id: Option<&str>,
    ) -> anyhow::Result<assurance::ReviewMinimumView> {
        self.review_minimum_request(
            project_id,
            Some((required, expected_sequence, actor_id.to_owned())),
        )
    }

    fn review_minimum_request(
        &self,
        project_id: Option<&str>,
        change: Option<(bool, u32, String)>,
    ) -> anyhow::Result<assurance::ReviewMinimumView> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::ReviewMinimum {
                project_id: project_id.map(str::to_owned),
                change,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Create a project: validate the name (1–120 chars, unique among active projects), mint the
    /// `proj_<sortable>` id + `project:<id>` scope, persist. Returns the created [`Project`].
    pub fn project_create(
        &self,
        name: &str,
        description: Option<String>,
    ) -> anyhow::Result<Project> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::ProjectCreate {
                name: name.to_string(),
                description,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Rename / describe / archive / restore a project (`active ⇄ archived`; no hard delete).
    pub fn project_update(&self, id: &str, patch: ProjectPatch) -> anyhow::Result<Project> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::ProjectUpdate {
                id: id.to_string(),
                patch,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Attach a member to a project. Idempotent on `(project, kind, ref)` — the bool is `true`
    /// only when a NEW membership was written (the caller emits its bus event on that).
    pub fn project_attach_member(&self, spec: MemberSpec) -> anyhow::Result<(ProjectMember, bool)> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::ProjectMemberAttach { spec, reply })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Detach a member (tombstone — the member's own data is never touched). `false` = not found.
    pub fn project_detach_member(&self, project_id: &str, member_id: &str) -> anyhow::Result<bool> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::ProjectMemberDetach {
                project_id: project_id.to_string(),
                member_id: member_id.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    // ── Presets (DES-TEAMING-002 §8.4, seam C2) ─────────────────────────────────
    // Commands through the actor (the single writer), like every other store write (§4.0).

    /// Save a preset: a named phase selection, global (`project_id: None`) or project-scoped.
    /// Refused (a [`PresetError`] reason leads the message) for an invalid name, steps that do
    /// not compose over the catalog, an unknown project, or a global write to a built-in's name.
    pub fn put_preset(&self, spec: PresetSpec) -> anyhow::Result<Preset> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::PutPreset { spec, reply })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Delete a preset in its scope. `Ok(false)` = no such live preset. A built-in is refused.
    pub fn delete_preset(&self, name: &str, project_id: Option<&str>) -> anyhow::Result<bool> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::DeletePreset {
                name: name.to_string(),
                project_id: project_id.map(str::to_string),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// The presets a launch in `project_id` sees, sorted by name: every global preset (built-ins
    /// included), with a project row replacing the global row of the same name.
    pub fn list_presets(&self, project_id: Option<&str>) -> anyhow::Result<Vec<Preset>> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::ListPresets {
                project_id: project_id.map(str::to_string),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    // ── Campaign DAG scheduler (DES-CAMPAIGN-001) ────────────────────────────────

    /// Validate + launch a [`CampaignDef`] — a DAG of Runs. Independent nodes dispatch immediately;
    /// a dependent node dispatches the instant its deps reach their completion condition, bounded by
    /// `max_concurrency`. Fire-and-forget: returns the campaign id; progress arrives as `Campaign*`
    /// [`CoreEvent`]s (`subscribe()` first). Rejects a cycle / empty / duplicate-edge def at launch.
    pub fn launch_campaign(&self, def: CampaignDef) -> anyhow::Result<String> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::LaunchCampaign { def, reply })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Resume a campaign from its persisted state (after a pause, crash, or a fresh process) — the
    /// scheduler re-derives the ready set from the persisted terminal statuses and re-attaches any
    /// mid-run node, never re-running a completed node or duplicating.
    pub fn resume_campaign(&self, id: &str) -> anyhow::Result<CampaignStatus> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::ResumeCampaign {
                id: id.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Cancel a campaign — cancel every in-flight node's Run and mark the rest `Cancelled`.
    pub fn cancel_campaign(&self, id: &str) -> anyhow::Result<CampaignStatus> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::CancelCampaign {
                id: id.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Pause a campaign — dispatch no new nodes; in-flight nodes continue cooperatively.
    /// `resume_campaign` re-enables dispatch.
    pub fn pause_campaign(&self, id: &str) -> anyhow::Result<CampaignStatus> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::PauseCampaign {
                id: id.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Resolve a campaign gate. A per-node HITL gate uses [`CampaignGateDecision::Approve`] /
    /// [`CampaignGateDecision::Reject`] (the node is `AwaitingHuman`); the `HumanGateOnFailure` policy
    /// gate uses `Retry` / `Skip` / `Abort` (the node `Failed` and is queued).
    pub fn confirm_campaign_gate(
        &self,
        id: &str,
        node_id: &str,
        decision: CampaignGateDecision,
    ) -> anyhow::Result<CampaignStatus> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::ConfirmCampaignGate {
                id: id.to_string(),
                node_id: node_id.to_string(),
                decision,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// A campaign's lifecycle status (`None` if the id is unknown).
    pub fn campaign_status(&self, id: &str) -> anyhow::Result<Option<CampaignStatus>> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::CampaignStatusQuery {
                id: id.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// A campaign's full state (DAG + per-node statuses + run ids) — the read a DAG view builds from.
    pub fn campaign_detail(&self, id: &str) -> anyhow::Result<Option<Campaign>> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::CampaignDetailQuery {
                id: id.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Register a deny policy (real governance) through the actor — blocks any tool-call in `phase`
    /// whose context contains `trigger` (literal). Single-writer; persists on the shared store.
    pub fn register_deny_policy(&self, phase: &str, trigger: &str) -> anyhow::Result<()> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::RegisterDenyPolicy {
                phase: phase.to_string(),
                trigger: trigger.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Upsert a governance policy. `policy_json` is a JSON-serialized `wicked_governance::Policy`
    /// (fields: id, kind, applies_to, effect, trigger, severity, criteria, rule, obligations).
    /// Validates, then stores via the single-writer actor. Fails closed on validation errors.
    pub fn upsert_policy(&self, policy_json: impl Into<String>) -> anyhow::Result<()> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::UpsertPolicy {
                policy_json: policy_json.into(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Upsert a conformance rule. `rule_json` is a JSON-serialized `wicked_governance::ConformanceRule`
    /// (fields: id, rule_type, statement, severity, confidence, targets, provenance).
    /// Validates (INV-C1/C2/C4), then stores via the single-writer actor. Fails closed on validation errors.
    pub fn upsert_conformance_rule(&self, rule_json: impl Into<String>) -> anyhow::Result<()> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::UpsertConformanceRule {
                rule_json: rule_json.into(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Withdraw a governance policy from enforcement. Returns `false` if no policy has that id.
    ///
    /// Retire, not delete: a governance system whose rules cannot be withdrawn cannot correct a
    /// mistake, but hard-deleting would strand every past decision that cites the id. The node
    /// stays readable and stops being selected.
    /// Archive (or unarchive) a TERMINAL run (crew#265) — write-off, not delete. `Ok(false)` when
    /// no session with that id exists; `Err` when the run is non-terminal (the caller answers 409).
    pub fn archive_run(
        &self,
        run_id: &str,
        archived: bool,
        note: Option<String>,
    ) -> anyhow::Result<bool> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::ArchiveRun {
                run_id: run_id.to_string(),
                archived,
                note,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    pub fn retire_policy(&self, id: &str) -> anyhow::Result<bool> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::RetirePolicy {
                id: id.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Withdraw a conformance rule from recall. Returns `false` if no rule has that id. Same
    /// retire-not-delete contract as [`Self::retire_policy`].
    pub fn retire_conformance_rule(&self, id: &str) -> anyhow::Result<bool> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::RetireConformanceRule {
                id: id.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Capture an episodic memory (a learned fact/decision) into the orchestrator's memory store.
    pub fn capture_memory(&self, content: &str, scope: &str) -> anyhow::Result<()> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::CaptureMemory {
                content: content.to_string(),
                scope: scope.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Recall up to `k` memories relevant to `query` (hybrid recall, salience-reranked). Returns an
    /// empty vec if the memory store is unavailable.
    pub fn recall_memories(&self, query: &str, k: usize) -> anyhow::Result<Vec<RecalledMemory>> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::RecallMemory {
                query: query.to_string(),
                k,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// LIST captured memories (newest first), up to `limit` — a direct listing, not a similarity
    /// search. The Memory surface uses this so stored memories always appear.
    pub fn list_memories(&self, scope: &str, limit: usize) -> anyhow::Result<Vec<RecalledMemory>> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::ListMemories {
                scope: scope.to_string(),
                limit,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Dispatch an MCP JSON-RPC request to the in-process memory tool server (the 6 `memory.*` tools).
    /// Returns the JSON-RPC response (`None` for a notification). This is the MCP tool surface other
    /// agents / surfaces call to use the orchestrator's memory.
    pub fn mcp_call(
        &self,
        request: serde_json::Value,
    ) -> anyhow::Result<Option<serde_json::Value>> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::McpCall { request, reply })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Ingest a document (title + chunks) into the orchestrator's knowledge base. Returns the chunk
    /// count.
    pub fn ingest_knowledge(&self, title: &str, chunks: Vec<String>) -> anyhow::Result<usize> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::IngestKnowledge {
                title: title.to_string(),
                chunks,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Recall up to `k` knowledge chunks relevant to `query` (empty if the store is unavailable).
    pub fn recall_knowledge(
        &self,
        query: &str,
        k: usize,
    ) -> anyhow::Result<Vec<RecalledKnowledge>> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::RecallKnowledge {
                query: query.to_string(),
                k,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// The agent session ids currently on the store (lightweight; use [`sessions_detail`] for the
    /// full project list).
    pub fn sessions(&self) -> anyhow::Result<Vec<String>> {
        if let Some(ids) = self.run_read_model.read(actor::list_sessions) {
            return Ok(ids);
        }
        let (reply, rx) = channel();
        self.tx
            .send(Command::Sessions(reply))
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }
    /// Replay the team outbox (DES-TEAMING-002 §4.1, the shape of `replay_emit_outbox`): drain
    /// every lane in order onto the bus, skipping and compacting superseded lines. Idempotent — a
    /// line replayed twice lands once (its key resolves to the existing row). Runs on the CALLER's
    /// thread, never the actor's. Errors when this core has no bus or no team outbox.
    pub fn replay_team_outbox(&self) -> anyhow::Result<DrainReport> {
        let (Some(bus), Some(outbox)) = (&self.team.bus_db, &self.team.outbox) else {
            anyhow::bail!("no team outbox to replay: this core has no bus or no state home");
        };
        Ok(TeamBus::new(bus.clone(), outbox.clone(), self.team.attempt_wait).drain_all())
    }

    /// This core's bus (`WICKED_BUS_DB`) through the process-wide handle ([`BusDb::shared`]) —
    /// opened on the CALLER's thread, never the actor's.
    fn bus(&self) -> anyhow::Result<BusDb> {
        let Some(path) = &self.team.bus_db else {
            anyhow::bail!("this engine has no bus (WICKED_BUS_DB is not set)");
        };
        BusDb::shared(path)
    }

    /// Publish one event on this core's bus, given as wicked-bus `emit()` takes it (JSON
    /// `{ event_type, domain, subdomain?, payload, idempotency_key?, producer_id?, ttl_hours? }`),
    /// and return its `event_id` (wicked-core#631: the engine is the one writer on its bus, so crew
    /// writes through here instead of through a second SQLite library in the same process). A key
    /// already on the bus resolves to the existing row's id. See [`BusDb::emit_wire`] for the
    /// validation (`WB-001`). Runs on the caller's thread over the shared connection: it never
    /// goes through the actor, and the actor's own bus publish is bounded, so neither waits on
    /// the other. Errors when this core has no bus. Unlike wicked-bus `emit()`, it runs no schema
    /// registry or CAS offload and takes no causality fields from the environment.
    pub fn bus_emit(&self, event_json: &str) -> anyhow::Result<i64> {
        self.bus()?.emit_wire(event_json)
    }

    /// Read this core's bus: rows after `after_id` whose type starts with `type_prefix`, at most
    /// `limit` of them, live ones only unless `include_expired`, and the cursor to pass next (see
    /// [`BusDb::read_after`]). Same thread rule as [`Core::bus_emit`]. Errors when this core has
    /// no bus.
    pub fn bus_read(
        &self,
        after_id: i64,
        limit: usize,
        type_prefix: Option<&str>,
        include_expired: bool,
    ) -> anyhow::Result<BusPage> {
        self.bus()?
            .read_after(after_id, limit, type_prefix, include_expired)
    }

    /// A team run's transport and its units' team snapshots — the persisted state behind crew's
    /// `GET /api/v1/runs/:id/team` (`{transport, reason}`). `Ok(None)` for a run that is not a
    /// team run; `Err` for an unknown run.
    pub fn run_team(&self, run_id: &str) -> anyhow::Result<Option<RunTeamView>> {
        // Off the actor (core#1390), as the actor's own `RunTeam` arm reads it; an unknown run is
        // the actor's answer (its error) to give.
        if let Some(Some(view)) = self.run_read_model.read(|s| {
            domain::get_session(s, run_id)?
                .map(|session| {
                    let units = domain::session_units(s, run_id)?;
                    Ok(team::publish::run_team_view(
                        &session,
                        &units,
                        self.team_publishes,
                    ))
                })
                .transpose()
        }) {
            return Ok(view);
        }
        let (reply, rx) = channel();
        self.tx
            .send(Command::RunTeam {
                run_id: run_id.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// (DES-TEAMING-002 T8 (e)) Preview a launch of `plan`: what the launch would compute, with
    /// nothing persisted or published — the launch's synchronous refusals, the intent score, floor
    /// fill, approval matrix and the def's planning checks. `project_id` resolves a preset NAME
    /// as the launch does, and selects the project's `plan.compose` testing rules (WT-C3): a rule
    /// can raise the floor (add a step) or refuse the preview, exactly as it would the launch. A
    /// plan pending the PA's scope reads no rule yet. `repo_ref` names the registered repo the launch would run on; for a behavioural
    /// touch set the score reads that repo's code graph at the base a launch would start from, read
    /// locally with NO fetch (the local remote-default tip, else HEAD — the launch fetches first,
    /// so a stale clone may start further on). No usable graph: `graph: "unavailable"` and the
    /// fail-closed score. A creator plan with no declared touch set (DES-TEAMING-002 X1) is scored
    /// by its PA after launch: `graph: "pending_pa_scope"`, the `pa-scope` step first and the
    /// baseline's floor, never the fail-closed score as if final. `deliver_step` is the launch's. `Err` carries the launch's refusal, an
    /// unregistered repo, or a base that cannot be resolved.
    pub fn preview_plan(
        &self,
        plan: PlanSteps,
        project_id: Option<&str>,
        repo_ref: Option<&str>,
        deliver_step: Option<PlanStep>,
        human_confirm: HumanConfirm,
    ) -> anyhow::Result<PlanPreview> {
        // The repo the launch would run on and the base its worktree would start from, read on
        // the caller's thread with NO fetch (`repo::local_run_base`: the local remote-default tip,
        // else HEAD) — a preview never touches the user's refs or waits on the network. The base
        // is read only when the score needs the graph (a behavioural touch set); an unresolvable
        // base is an error, never a silent fail-closed score.
        let behavioural = plan.touch.as_ref().is_some_and(|t| {
            let t: Vec<&str> = t.iter().map(String::as_str).collect();
            !t.is_empty() && crate::review_scale::signals_from_paths(&t).behavioural()
        });
        let (graph_key, base_commit) = match repo_ref {
            None => (None, None),
            Some(id) => {
                let repo = self
                    .list_repos()?
                    .into_iter()
                    .find(|r| r.id == id)
                    .ok_or_else(|| anyhow::anyhow!("repo not registered: {id}"))?;
                let base = if behavioural {
                    Some(crate::repo::local_run_base(&repo.root_path)?)
                } else {
                    None
                };
                (Some(repo.graph_id()), base)
            }
        };
        let (reply, rx) = channel();
        self.tx
            .send(Command::PreviewPlan {
                plan,
                project_id: project_id.map(str::to_string),
                repo_ref: repo_ref.map(str::to_string),
                graph_key,
                base_commit,
                deliver_step,
                human_confirm,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// (DES-STANDIN-001 §3.9; core#1721) Before a launch: which independent roles the job needs
    /// and how many real seats can fill each on the shape it would take, so a launcher asks once,
    /// before anything runs, when the roster is short. `clis`: the launch roster (as `launchRun`'s
    /// `clisJson`); `shape`: the launch options that decide the contract and the shape. The
    /// contract is resolved by the engine through the launch's own code (an actor command: presets
    /// and defs live in the store); the roles, over this process's registry and observed providers.
    /// Diagnostic: every role keeps its own admission at its gate. `Err`: the shape is one the
    /// launch refuses (malformed plan JSON, a plan beside a preset, a bad QE word, an unknown or
    /// ballot-only primary); the launch's own plan checks stay the launch's.
    pub fn independence_preflight(
        &self,
        clis: &[AgenticCli],
        shape: &PreflightShape,
    ) -> anyhow::Result<IndependencePreflight> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::IndependencePreflight {
                shape: shape.clone(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        let contract = rx
            .recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))??;
        let registry = registry_roster();
        let skills = crate::skills_snapshot::routing_snapshot();
        let host = independence::HostFacts {
            registry: &registry,
            skills: skills.as_ref(),
            seen: &crate::observed_provider::last_seen,
        };
        independence::independence_preflight_in(clis, &host, shape, contract)
    }

    /// (DES-TEAMING-002 T8 (c)) A mid-run human plan edit (`POST /api/v1/runs/:id/plan`): the
    /// steps to ADD, held and applied at the run's next step boundary through the same revision
    /// path as the PA's `PLAN+` (the ratchet and floor fill apply; the edit only adds), published
    /// as `plan.proposed{by:"human", kind:"edit"}`. Its author approved it, like an edit at the
    /// gate: no `plan_approval` gate opens for it, and it is accepted as `plan.accepted{by:"human"}`
    /// — so the answer carries what it does to the run (`band`, `high_risk`, `floor_added`, from
    /// the dry run it is validated by). Idempotent by `request_id`: a repeat holds and publishes
    /// nothing (`duplicate: true`). `Err` for an unknown, finished or un-planned run, a plan held
    /// for approval (edit it at the gate), a started deliver step, an edit the revision would
    /// refuse, or a plan carrying `touch` / `override` (launch-plan fields: an edit only adds). An
    /// edit still held when the run ends is refused on the bus (`plan.refused`).
    pub fn propose_plan(
        &self,
        run_id: &str,
        plan: PlanSteps,
        request_id: &str,
    ) -> anyhow::Result<PlanProposal> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::ProposePlan {
                run_id: run_id.to_string(),
                plan,
                request_id: request_id.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// The live TEAMED runs (§4.7 replay step 2): an un-teamed run (`transport: none`) is never
    /// listed, so a supervisor replaying from this set never arms it.
    pub fn live_team_runs(&self) -> anyhow::Result<Vec<LiveTeamRun>> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::LiveTeamRuns { reply })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// TEST-ONLY (core#1305): this core's actor-exit state, marked once its actor thread has
    /// returned, so its store connection is closed. Take it before the last handle drops.
    #[cfg(test)]
    pub(crate) fn actor_exit_for_test(&self) -> Arc<ActorExit> {
        self._actor_exit.clone()
    }

    /// TEST-ONLY (core#1390): send the actor `Shutdown` while this handle lives on.
    #[cfg(test)]
    pub(crate) fn shutdown_for_test(&self) {
        let _ = self.tx.send(Command::Shutdown);
    }

    /// TEST-ONLY (core#1390): park the actor on one command until `release` fires (or drops);
    /// `entered` fires once it is parked. Stands in for a long command.
    #[cfg(test)]
    pub(crate) fn hold_actor(&self, entered: Sender<()>, release: Receiver<()>) {
        let _ = self.tx.send(Command::HoldActor { entered, release });
    }

    /// TEST-ONLY: how many `confirm_gate` replies the actor holds for the team publisher.
    #[cfg(test)]
    pub(crate) fn held_team_replies(&self) -> usize {
        let (reply, rx) = channel();
        let _ = self.tx.send(Command::HeldTeamReplies { reply });
        rx.recv().unwrap_or(usize::MAX)
    }

    /// Register the engine's own composed per-run def (`"<run>:plan-<rev>"`); a run launched on it
    /// is a team run. Crate-internal: only the engine composes per-run defs.
    #[allow(dead_code)]
    pub(crate) fn register_composed(&self, def: WorkflowDef) -> anyhow::Result<()> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::RegisterComposed {
                def: Box::new(def),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Every session + its ordered units — the read the UI builds its project list from.
    ///
    /// Answered off the actor from the read model (core#1390) — one read transaction, so the
    /// sessions and their units come from one committed state — and through the actor only when
    /// this store has none.
    pub fn sessions_detail(&self) -> anyhow::Result<Vec<SessionView>> {
        if let Some(views) = self.run_read_model.read(actor::list_projects) {
            return Ok(views);
        }
        let (reply, rx) = channel();
        self.tx
            .send(Command::Projects(reply))
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// (crew#1950) The durable interaction requests ([`list_interactions`]) answered off the actor
    /// from the read model's last committed state (no wait for the actor, as the read-only open it
    /// replaces never waited), on one of its pooled connections, so a read opens no store file:
    /// crew's `GET /runs/:id/gate` reads them on every request, and under endpoint load a fresh
    /// read-only open of the store took that part to 1.0 s while the pooled run view beside it
    /// took 7 ms. `None` when this store has no read model or the read fails: the caller then
    /// opens the store read-only itself, as before.
    pub fn interaction_requests(
        &self,
        session_id: Option<&str>,
        status: Option<InteractionStatus>,
    ) -> Option<Vec<InteractionRequest>> {
        let read = |s: &wicked_apps_core::SqliteStore| list_interactions(s, session_id, status);
        self.run_read_model.read_committed(read)
    }

    /// (core#1346) One run's session + its ordered units, or `None` for a run the store does not
    /// hold: the per-run read behind a run page's poll, so a read about one run never folds every
    /// run on the store ([`Core::sessions_detail`]).
    ///
    /// Answered off the actor from the read model (core#1390), in one read transaction, and through
    /// the actor only when this store has none.
    pub fn session_detail(&self, run_id: &str) -> anyhow::Result<Option<SessionView>> {
        if let Some(view) = self.run_read_model.read(|s| actor::project_view(s, run_id)) {
            return Ok(view);
        }
        let (reply, rx) = channel();
        self.tx
            .send(Command::Project {
                run_id: run_id.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// A unit's captured work output (the transcript), if any. A REJECTED unit answers with
    /// whatever PARTIAL output existed at rejection (usability review #1) — read the unit record's
    /// status/`denial` (or [`Core::unit_transcript`]) to distinguish partial from resolved; `None`
    /// only when no output was ever stored (never ran, or denied before any output existed).
    pub fn work_output(&self, unit_id: &str) -> Option<String> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::WorkOutput(unit_id.to_string(), reply))
            .ok()?;
        rx.recv().ok().flatten()
    }

    /// A unit's full transcript RECORD (usability review #1): the output (resolved, or a rejected
    /// unit's partial output), the `resolution`/`partial` flags that distinguish the two, and the
    /// structured denial (claim id, rule ids, denied tool) when the unit was denied — including the
    /// EXPLICIT FAILURE RECORD of a unit denied before any output existed (`output: None`).
    /// `None` when the unit never ran far enough to leave a record.
    pub fn unit_transcript(&self, unit_id: &str) -> Option<domain::UnitTranscript> {
        self.unit_transcript_at(unit_id, None)
    }

    /// (core#791) [`Core::unit_transcript`] by attempt, with `attempts` listing every attempt that
    /// left an output record: `None` reads the resolution record (or, when there is none, the
    /// newest attempt's); `Some(n)` reads attempt `n`'s own bytes — including an attempt that
    /// ended `timed_out` / `cancelled` / `failed`, or one a rework superseded
    /// ([`domain::get_unit_transcript_at`]).
    pub fn unit_transcript_at(
        &self,
        unit_id: &str,
        attempt: Option<u32>,
    ) -> Option<domain::UnitTranscript> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::UnitTranscript(unit_id.to_string(), attempt, reply))
            .ok()?;
        rx.recv().ok().flatten()
    }

    /// A run's recorded event history, oldest first — each entry the event's own tagged JSON
    /// ([`CoreEvent::to_json`], the same object `/ws` carries) plus a capture-time `ts` and an
    /// ordering `seq`.
    ///
    /// `seq` is strictly increasing within a run for the run's whole life, ACROSS daemon restarts
    /// (core#408): a fresh engine continues a run's `seq` from its persisted log rather than from 0,
    /// so the tail of this list is the run's latest event. The first entry a restarted engine
    /// records for a run carries `daemonRestarted: true`; see [`crate::event_log`].
    ///
    /// This is the read half of FINDING-014. Consumers that need a run's event trail after the fact
    /// (evidence bundles, above all) read it HERE rather than re-deriving pseudo-events from unit
    /// records — a re-derivation cannot recover what it never saw, and invents its own type names
    /// doing it. Reads the log directly rather than going through the actor: the log is
    /// independently owned and append-only, so a read needs no store handle and cannot block on the
    /// actor's queue while a run is mid-flight.
    ///
    /// Empty for a run that emitted nothing, one that predates the log, or an unknown id — an absent
    /// history is not an error — and always empty for an in-memory core (`:memory:`), which records
    /// no log ([`crate::event_log::log_root_for`]). Streaming chunk events are excluded by design;
    /// see [`crate::event_log`].
    ///
    /// (core#2051) Lost records show as the `eventLogGap` record the log holds, with the `seq` and
    /// `ts` of the last one lost. An error, not a history that looks complete, when the log writer
    /// did not drain in time, the log exists but cannot be read, or records were lost that the log
    /// does not mark yet.
    pub fn run_events(&self, run_id: &str) -> std::io::Result<Vec<serde_json::Value>> {
        self.log_root.as_deref().map_or_else(
            || Ok(Vec::new()),
            |root| crate::event_log::read_run(root, run_id),
        )
    }

    /// Drain a run's out-of-process gate-hook decisions (`decisions.ndjson`) into the store. The
    /// out-of-process hook only appended to the file; this is the single point where those claims
    /// are written to the store (single-writer). Idempotent — safe to call repeatedly. Returns a
    /// summary of what was applied this pass.
    pub fn apply_hook_decisions(
        &self,
        run_id: &str,
        ndjson_path: impl Into<std::path::PathBuf>,
    ) -> anyhow::Result<HookDrainSummary> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::ApplyHookDecisions {
                run_id: run_id.to_string(),
                ndjson_path: ndjson_path.into(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Register (or replace) a workflow definition in the actor's runtime registry. `json` is a
    /// JSON-serialised [`WorkflowDef`]; validates before inserting and rejects invalid JSON or a
    /// def that fails its own structural validation. Idempotent on id — calling twice with the same
    /// id replaces the first registration. Returns the registered workflow id.
    ///
    /// Registered defs are visible immediately: the next `launch_run` call with a matching `workflow`
    /// id will plan from this def without a process restart.
    /// Convene a council on ONE concrete, disputed decision (core#590 S5) — a question, the
    /// competing positions and the evidence in; the ruling, its agreement and its dissent out.
    /// The engine's single council entry point: distribution no longer convenes one per unit, so
    /// this is the only way a council runs. Blocks until the council returns (its ballots run on
    /// a worker thread, never on the actor, so the engine keeps serving meanwhile) and relays the
    /// council's lifecycle events scoped to `req.session_id` / `req.ord`.
    ///
    /// `clis` is the roster to convene — the caller hands only the seats it may use. An `Err` is a
    /// request the council refuses (fewer than two positions, no question, no seat, an unwritable
    /// ballot fence); a council that cannot rule returns `Ok` with `winner: None` and the reason.
    /// Nothing calls it yet: gate adjudication of disputes (core#590 S6) is its caller.
    pub fn convene_decision(
        &self,
        req: DecisionRequest,
        clis: Vec<AgenticCli>,
    ) -> anyhow::Result<DecisionVerdict> {
        // (core#1289) Every council is admitted through the host's one council slot, taken here on
        // the caller's thread (never the actor's) and dropped by the council after its last ballot.
        let lock = crate::cli_runner::HostCouncilLock::acquire_until(
            &crate::cli_runner::HostCouncilLock::host_path(),
            std::time::Instant::now() + crate::cli_runner::HostCouncilLock::ADMISSION_WAIT,
        )
        .map_err(|why| match why {
            crate::cli_runner::SlotRefused::Busy => anyhow::anyhow!(
                "the host council slot stayed busy for {:?}",
                crate::cli_runner::HostCouncilLock::ADMISSION_WAIT
            ),
            crate::cli_runner::SlotRefused::Unavailable(e) => {
                anyhow::anyhow!("the host council slot is unavailable: {e}")
            }
        })?;
        let (reply, rx) = channel();
        self.tx
            .send(Command::ConveneDecision {
                req,
                clis,
                lock,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        // (core#1822) The ballots starting is reported first; this caller waits for the ruling.
        loop {
            match rx
                .recv()
                .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
            {
                crate::command::CouncilReply::Convened(_) => continue,
                crate::command::CouncilReply::Ruled(r) => return r,
            }
        }
    }

    /// (core#677) Vault a deterministic validator the HOST authored — `criterion` (what it checks)
    /// and `script` (a POSIX shell check that exits 0 iff it holds) — UNAPPROVED, returning its
    /// content-addressed pin. The napi twin of `wicked-core provision-validator` without the live
    /// writer: a host (crew) that owns its check can provision it on a machine nobody seeded by
    /// hand. Approve it with [`Core::approve_validator`]; a def pins the APPROVED pin.
    pub fn vault_validator(
        &self,
        criterion: impl Into<String>,
        script: impl Into<String>,
    ) -> anyhow::Result<String> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::VaultValidator {
                criterion: criterion.into(),
                script: script.into(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// (core#677) Approve a vaulted validator (the audited step `approve-validator` takes) and
    /// return the APPROVED pin a workflow def's `validator_pin` names. An unknown pin is an error
    /// (`not_found: …`); a def pinning an unapproved or unvaulted pin still bails at plan time.
    pub fn approve_validator(&self, pin: impl Into<String>) -> anyhow::Result<String> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::ApproveValidator {
                pin: pin.into(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    pub fn register_workflow(&self, json: impl Into<String>) -> anyhow::Result<String> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::RegisterWorkflow {
                json: json.into(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    // ── PTY terminal sessions (DES-TERMINAL-001) ─────────────────────────────────────────────────

    /// Open a PTY terminal session running `cmd` (or the login shell if `None`) in `cwd`, sized
    /// `cols`x`rows`. Registry state is written on the actor (single writer); the byte-I/O runs
    /// off-actor. `governed=false` is a loud, opt-in ungoverned operator shell (bypasses the
    /// gate-hook — DES §7); default to `true`. Returns the new terminal id. Output arrives as
    /// [`CoreEvent::TerminalOutput`]; `subscribe()` BEFORE calling to catch `TerminalOpened` + bytes.
    pub fn open_terminal(
        &self,
        cwd: impl Into<std::path::PathBuf>,
        cmd: Option<Vec<String>>,
        cols: u16,
        rows: u16,
        governed: bool,
    ) -> anyhow::Result<String> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::OpenTerminal {
                cwd: cwd.into(),
                cmd,
                cols,
                rows,
                governed,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Write raw input bytes (keystrokes) to a terminal. Acts on the off-actor PTY writer map
    /// DIRECTLY (no store round-trip, DES §4), so high-frequency input never queues behind the store
    /// writer. Fire-and-forget in spirit; errors only if the terminal id is unknown / the write fails.
    ///
    /// SIG-2: the shared map lock is held ONLY long enough to clone out this session's per-session
    /// writer `Arc`; the (possibly blocking) `write_all`+`flush` then runs under the PER-SESSION
    /// writer lock. So a stuck write on a child that isn't draining its stdin holds only THIS
    /// terminal's writer lock — it can NEVER stall close/open/resize or I/O on OTHER terminals.
    pub fn write_terminal(&self, id: &str, bytes: &[u8]) -> anyhow::Result<()> {
        use std::io::Write;
        let writer = {
            let map = terminal::lock(&self.pty);
            let s = map
                .get(id)
                .ok_or_else(|| anyhow::anyhow!("no such terminal: {id}"))?;
            s.writer.clone() // clone the Arc, then release the map lock below
        };
        let mut w = writer.lock().unwrap_or_else(|p| p.into_inner());
        w.write_all(bytes)?;
        w.flush()?;
        Ok(())
    }

    /// Resize a terminal's PTY to `cols`x`rows`. Acts on the off-actor master map DIRECTLY (no store
    /// round-trip, DES §4). Errors only if the terminal id is unknown / the resize fails.
    ///
    /// SIG-2: like `write_terminal`, holds the shared map lock only to clone out the per-session
    /// master `Arc`, then resizes under the per-session lock — never across the map lock.
    pub fn resize_terminal(&self, id: &str, cols: u16, rows: u16) -> anyhow::Result<()> {
        let master = {
            let map = terminal::lock(&self.pty);
            let s = map
                .get(id)
                .ok_or_else(|| anyhow::anyhow!("no such terminal: {id}"))?;
            s.master.clone() // clone the Arc, then release the map lock below
        };
        let m = master.lock().unwrap_or_else(|p| p.into_inner());
        m.resize(portable_pty::PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| anyhow::anyhow!("resize failed: {e}"))?;
        Ok(())
    }

    /// Close a terminal: the actor kills the child, joins the reader thread, and drops the registry +
    /// I/O entries (no orphaned process/thread — DES §5, R1). Blocks until teardown completes; a
    /// [`CoreEvent::TerminalExited`] is emitted.
    pub fn close_terminal(&self, id: &str) -> anyhow::Result<()> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::CloseTerminal {
                id: id.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?;
        Ok(())
    }

    /// Inject an operator message into active PTY worker(s) for `run_id`.
    ///
    /// The message is written verbatim to stdin (with a trailing `\n`) of every PTY session whose
    /// CLI key matches `target`. ACP-backed sessions have no PTY and are skipped silently (with a
    /// warning logged to stderr). A [`CoreEvent::WorkerMessageInjected`] is emitted for each
    /// successful write.
    ///
    /// Fire-and-forget in spirit — the actor returns `Ok(())` even when no sessions were found;
    /// failures reach the caller only if the actor channel is dead.
    pub fn inject_worker_message(
        &self,
        run_id: &str,
        message: &str,
        target: InjectTarget,
    ) -> anyhow::Result<()> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::InjectWorkerMessage {
                run_id: run_id.to_string(),
                message: message.to_string(),
                target,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// (program context-block-core) Replace `run_id`'s context block WHOLE: the person's own Goal /
    /// Approach / Constraints, attached to every seat prompt the engine builds for the run from the
    /// next launch on. Strictly increasing `version`: an older or equal one is a no-op answering
    /// the version in force (`accepted: false`). Refused (`bad_request:`, nothing stored, never
    /// clipped) when a section is not a person's, oversize, blank or unknown; `not_found:` for an
    /// unknown run; `conflict:` once the run has ended. Durable with the session.
    pub fn set_run_context(
        &self,
        run_id: &str,
        ctx: run_context::RunContext,
    ) -> anyhow::Result<run_context::RunContextAck> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::SetRunContext {
                run_id: run_id.to_string(),
                ctx,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// (program DES-POWER-MODE) Flip a run's power switch. On -> Off is always allowed; Off -> On
    /// only when the run is available for it (`refused: …` otherwise). Errors carry a `not_found:`
    /// / `conflict:` / `refused:` prefix the HTTP layer maps.
    pub fn set_power_mode(
        &self,
        run_id: &str,
        on: bool,
        actor: &str,
        reason: Option<String>,
    ) -> anyhow::Result<power::PowerState> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::SetPowerMode {
                run_id: run_id.to_string(),
                on,
                actor: actor.to_string(),
                reason,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// (program DES-POWER-MODE) Raise a power run's rigor to at least `at_least` (never lower).
    pub fn raise_rigor(
        &self,
        run_id: &str,
        at_least: power::Rigor,
        actor: &str,
        reason: &str,
    ) -> anyhow::Result<power::PowerState> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::RaiseRigor {
                run_id: run_id.to_string(),
                at_least,
                actor: actor.to_string(),
                reason: reason.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// (program DES-POWER-MODE) Answer a power run's checkpoint pause.
    pub fn answer_power_pause(
        &self,
        run_id: &str,
        decision: power::PauseDecision,
        note: Option<String>,
        actor: &str,
    ) -> anyhow::Result<power::PowerState> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::AnswerPowerPause {
                run_id: run_id.to_string(),
                decision,
                note,
                actor: actor.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// Stop the current worker for `ord` inside run `run_id` and re-dispatch it.
    ///
    /// * `new_cli = Some(key)` — re-dispatch immediately to that CLI (no council re-run).
    /// * `new_cli = None` — re-convene the council and let it pick; the re-dispatch happens once
    ///   the council vote returns (the method returns `Ok(())` before that happens — the result
    ///   appears as a [`CoreEvent::UnitReassigned`] followed by the normal unit-lifecycle events).
    ///
    /// * (core#773) On a run PARKED at a gate (`AwaitingHuman`), `new_cli = Some(key)` re-seats the
    ///   cursor unit in place: nothing is dispatched and the attempt does not move
    ///   (`UnitReassigned{previousAttemptReaped: true}`); the gate's approve then dispatches the
    ///   unit once, on the new seat. A re-route (`None`), a completed unit, or a held plan is
    ///   refused there.
    ///
    /// Returns an error if the run is neither `Executing` nor parked at a gate, or if `ord` is not
    /// the cursor unit.
    pub fn reassign_unit(
        &self,
        run_id: &str,
        ord: u32,
        new_cli: Option<String>,
    ) -> anyhow::Result<()> {
        self.reassign(run_id, ord, new_cli, None)
    }

    /// The launcher found the worker of unit `ord` SILENT past its limit: stop it, take its seat out
    /// for this run (`seatBenched{source: "silence"}`, never seated again by itself) and go on with
    /// the next eligible seat. With no such seat the run pauses at the dead-seat gate.
    ///
    /// `worker` names what the launcher saw. The call is refused, and nothing changes, unless exactly
    /// that seat and attempt is still the running worker of the current unit and waits for no
    /// person's answer. Whether it was silent is the launcher's judgement. A person who wants
    /// another seat uses [`Self::reassign_unit`], which takes no seat out.
    pub fn reassign_silent_unit(
        &self,
        run_id: &str,
        ord: u32,
        worker: SilentWorker,
    ) -> anyhow::Result<()> {
        self.reassign(run_id, ord, None, Some(worker))
    }

    fn reassign(
        &self,
        run_id: &str,
        ord: u32,
        new_cli: Option<String>,
        silent: Option<SilentWorker>,
    ) -> anyhow::Result<()> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::ReassignUnit {
                run_id: run_id.to_string(),
                ord,
                new_cli,
                silent,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }

    /// A PERSON (`by`, whom the launcher has authorized) brings a seat back that this run took out for
    /// silence (`seatBenchLifted{by}`). Later steps may go to it again; nothing is dispatched or
    /// moved. Only the silence is lifted: `Some(why)` says the seat is still out for another reason
    /// (signed out, quota, excluded). A seat that is not out for silence is refused.
    pub fn return_seat(&self, run_id: &str, cli: &str, by: &str) -> anyhow::Result<Option<String>> {
        let (reply, rx) = channel();
        self.tx
            .send(Command::ReturnSeat {
                run_id: run_id.to_string(),
                cli: cli.to_string(),
                by: by.to_string(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("core actor stopped"))?;
        rx.recv()
            .map_err(|_| anyhow::anyhow!("core actor dropped the reply"))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    // Proves the P1 pattern end to end: one actor owns the store, serves a read, and fans events
    // out to subscribers — all in-process, no file polling, no second writer.
    #[test]
    fn actor_owns_store_serves_reads_and_emits_events() {
        let dir = std::env::temp_dir().join("wicked-core-test");
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("core-test.db");
        let _ = std::fs::remove_file(&db);

        let core = Core::spawn(db.display().to_string());
        let events = core.subscribe();

        // Read path: a fresh store has no agent sessions, and the read succeeds (actor owns it).
        let sessions = core.sessions().expect("sessions read should succeed");
        assert!(sessions.is_empty(), "a fresh store has no sessions");

        // Event path: ping emits a Heartbeat to the subscriber registered above (FIFO ordering on
        // the command channel guarantees Subscribe was processed before Ping).
        core.ping();
        let ev = events
            .recv_timeout(Duration::from_secs(2))
            .expect("a Heartbeat event should arrive");
        assert_eq!(ev, CoreEvent::Heartbeat);
    }

    // The whole point of COE: the pipeline composes plan → distribute (deterministic, core#590 S5)
    // → execute (governance + orchestration) → evidence, and STREAMS the progress as live events.
    #[test]
    fn pipeline_composes_and_streams_events_deterministically() {
        use wicked_council::types::{Category, Confidence, InputMode};

        let cli = |key: &str| AgenticCli {
            key: key.into(),
            display_name: key.into(),
            binary: "unused".into(),
            headless_invocation: "unused {PROMPT}".into(),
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
        };

        let dir = std::env::temp_dir().join("wicked-core-pipeline-test");
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("pipeline.db");
        let _ = std::fs::remove_file(&db);
        let mut store = wicked_apps_core::open_store(Some(db.to_str().unwrap())).unwrap();

        let mut events: Vec<CoreEvent> = Vec::new();
        let result = crate::pipeline::run_session(
            &mut store,
            vec![cli("fake-a"), cli("fake-b")],
            "Do step one. Do step two",
            EntityMode::Shared,
            "test-pipeline",
            None, // free-text planner (legacy path)
            &mut |ev| events.push(ev),
        )
        .expect("run_session");

        // Composition result — D-11: the free-text planner mints ONE unit, the brief verbatim
        // ("Do step one. Do step two" is no longer split on its sentence terminator).
        assert_eq!(result.units.len(), 1);
        assert_eq!(result.approved, 1, "no deny policy ⇒ approve");
        assert_eq!(result.rejected, 0);

        // Live event sequence — emitted in order, bookended by Started/Completed.
        let n = |pred: fn(&CoreEvent) -> bool| events.iter().filter(|e| pred(e)).count();
        assert_eq!(n(|e| matches!(e, CoreEvent::SessionStarted { .. })), 1);
        assert_eq!(n(|e| matches!(e, CoreEvent::UnitPlanned { .. })), 1);
        assert_eq!(n(|e| matches!(e, CoreEvent::UnitDistributed { .. })), 1);
        assert_eq!(n(|e| matches!(e, CoreEvent::GateDecided { .. })), 1);
        assert_eq!(n(|e| matches!(e, CoreEvent::UnitDone { .. })), 1);
        assert!(matches!(
            events.first(),
            Some(CoreEvent::SessionStarted { .. })
        ));
        assert!(matches!(
            events.last(),
            Some(CoreEvent::SessionCompleted { .. })
        ));

        // Persisted + readable through the same domain the read API serves.
        let units = session_units(&store, "test-pipeline").unwrap();
        assert_eq!(units.len(), 1);
        assert!(units.iter().all(|u| u.status == UnitStatus::Done));
        let out = get_work_output(&store, "test-pipeline:u1").expect("unit 1 output");
        assert!(out.contains("stub-output"), "transcript: {out}");

        // ── Law 2 AT RUNTIME: selecting a workflow makes the run a function of WorkflowDef DATA. ──
        // Same driver, same prose, but `Some("feature")` — the units now come from the feature def's
        // phases (ids + declared stage), NOT the sentence-splitter. This is the proof the slice-1
        // adversarial review's critical finding demanded: a runtime consumer of the registry.
        // (X-MIG M11) `feature` resolves as the built-in preset, which a boot seeds into the store.
        crate::preset::seed_builtins(&mut store, 0).expect("seed the built-in presets");
        let feature = crate::feature_def();
        let mut ev2: Vec<CoreEvent> = Vec::new();
        crate::pipeline::run_session(
            &mut store,
            vec![cli("fake-a"), cli("fake-b")],
            "add SSO login", // under the legacy planner this prose is ONE unit; the def makes it 6
            EntityMode::Shared,
            "test-feature",
            Some("feature"),
            &mut |e| ev2.push(e),
        )
        .expect("def-driven run_session");
        let funits = session_units(&store, "test-feature").unwrap();
        assert_eq!(
            funits.len(),
            feature.phases.len(),
            "one unit per feature phase — the def drove planning, not the prose splitter"
        );
        for (u, p) in funits.iter().zip(feature.phases.iter()) {
            // The unit id encodes the backing phase (plan-time linkage the execute path can't clobber).
            assert_eq!(
                u.id,
                format!("test-feature:{}", p.id),
                "unit id backs its phase"
            );
            assert_eq!(
                u.stage, p.kind,
                "stage came from the phase's declared kind, not a keyword guess over the prose"
            );
        }
        assert!(
            funits.len() > 1,
            "the free-text planner would have made 1 unit from this prose; the def made {}",
            funits.len()
        );
    }

    /// core#590 S5 — `Core::convene_decision` is the engine's one council entry point: it reaches
    /// the actor's dispatcher (not a new one), ballots every handed seat, and returns the ruling.
    /// Driven with a stub dispute; nothing in the engine calls it yet (S6 will).
    #[test]
    fn convene_decision_rules_a_stub_dispute_through_the_engine_dispatcher() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use wicked_council::types::{Category, Confidence, Dispatcher, InputMode, Vote};
        use wicked_council::CouncilTask;
        struct Votes2(Arc<AtomicUsize>);
        impl Dispatcher for Votes2 {
            fn dispatch(&self, cli: &AgenticCli, _t: &CouncilTask) -> Option<Vote> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Some(Vote {
                    cli: cli.key.clone(),
                    recommendation: "2 — the refutation holds".into(),
                    top_risk: "none".into(),
                    change_my_mind: "no".into(),
                    disqualifier: None,
                    confidence: Confidence::default(),
                    provenance: "stub".into(),
                })
            }
        }
        let seat = |key: &str| AgenticCli {
            key: key.into(),
            display_name: key.into(),
            binary: "unused".into(),
            headless_invocation: "unused {PROMPT}".into(),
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
        };
        struct NoRun;
        impl crate::workflow::StepRunner for NoRun {
            fn run_unit(&self, _i: &crate::workflow::StepInput) -> crate::workflow::StepOutput {
                unreachable!("no unit runs in a decision council")
            }
        }
        let dir = std::env::temp_dir().join(format!("wcore-decision-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let core = Core::spawn_with_engine(
            dir.join("core.db").to_str().unwrap(),
            Arc::new(Votes2(calls.clone())),
            Arc::new(NoRun),
        );
        let events = core.subscribe();
        let verdict = core
            .convene_decision(
                DecisionRequest {
                    session_id: "run-d".into(),
                    ord: 2,
                    question: "Is the finding at src/a.rs:10 a defect?".into(),
                    options: vec!["Monitor: yes".into(), "Worker: no".into()],
                    evidence: "src/a.rs:10 and the refutation at src/a.rs:4".into(),
                },
                vec![seat("a"), seat("b")],
            )
            .expect("the council rules");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(verdict.winner, Some(1));
        assert!(verdict.consensus);
        assert_eq!(verdict.agreement_pct, 100);
        assert_eq!((verdict.returned, verdict.seated), (2, 2));
        assert!(verdict.dissent.is_empty());
        // The council's events reach subscribers through the actor's emit point, which may run
        // after the reply lands — so wait for the frame instead of draining what has arrived.
        let convened = std::iter::from_fn(|| events.recv_timeout(Duration::from_secs(10)).ok())
            .find(|e| matches!(e, CoreEvent::CouncilConvened { .. }));
        assert!(
            matches!(&convened, Some(CoreEvent::CouncilConvened { session, ord: 2, .. }) if session == "run-d"),
            "{convened:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Operator ruling 2026-10-11 — the council size is a system setting (default 3), so a
    /// dispute handed five eligible seats ballots three of them, not all five. Driven through the
    /// unchanged public entry point, so it is red on an engine that seats every handed seat.
    #[test]
    fn a_council_seats_the_configured_size_not_every_eligible_seat() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use wicked_council::types::{Category, Confidence, Dispatcher, InputMode, Vote};
        use wicked_council::CouncilTask;
        struct Counts(Arc<AtomicUsize>);
        impl Dispatcher for Counts {
            fn dispatch(&self, cli: &AgenticCli, _t: &CouncilTask) -> Option<Vote> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Some(Vote {
                    cli: cli.key.clone(),
                    recommendation: "2 — the refutation holds".into(),
                    top_risk: "none".into(),
                    change_my_mind: "no".into(),
                    disqualifier: None,
                    confidence: Confidence::default(),
                    provenance: "stub".into(),
                })
            }
        }
        let seat = |key: &str| AgenticCli {
            key: key.into(),
            display_name: key.into(),
            binary: "unused".into(),
            headless_invocation: "unused {PROMPT}".into(),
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
        };
        struct NoRun;
        impl crate::workflow::StepRunner for NoRun {
            fn run_unit(&self, _i: &crate::workflow::StepInput) -> crate::workflow::StepOutput {
                unreachable!("no unit runs in a decision council")
            }
        }
        let dir = std::env::temp_dir().join(format!("wcore-council-size-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let core = Core::spawn_with_engine(
            dir.join("core.db").to_str().unwrap(),
            Arc::new(Counts(calls.clone())),
            Arc::new(NoRun),
        );
        let verdict = core
            .convene_decision(
                DecisionRequest {
                    session_id: "run-size".into(),
                    ord: 1,
                    question: "Is the finding at src/a.rs:10 a defect?".into(),
                    options: vec!["Monitor: yes".into(), "Worker: no".into()],
                    evidence: "src/a.rs:10".into(),
                },
                ["a", "b", "c", "d", "e"].iter().map(|k| seat(k)).collect(),
            )
            .expect("the council rules");
        // The configured size (the shipped default, 3, when nothing is exported), never all five.
        let size = wicked_council::pick::council_size().min(5);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            size,
            "{size} ballots, not five"
        );
        assert_eq!(verdict.seated as usize, size);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// C5 follow-up: a decision council's ballots follow the seat floor, as the judges and triage
    /// do. Driven through the PRODUCTION dispatcher (`RealDispatcher`) and the public entry point:
    /// under the container floor every ballot is a `council` session handed to the engine's step
    /// runner (the worker arming path, ungoverned, no repository) and the host CLI never runs; the
    /// verdict says the ballots ran in seat containers. Under the host floor the same seats run
    /// their host programs and the runner is never asked.
    #[cfg(unix)]
    #[test]
    fn council_ballots_follow_the_seat_floor() {
        use std::sync::{Arc, Mutex};
        use wicked_council::types::{Category, Confidence, InputMode};
        let _env = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::env::temp_dir().join(format!("wcore-council-floor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("worker")).unwrap();
        // The host tripwire: a seat program that records it ran on the host, then votes 1.
        let marker = dir.join("host-ballots.log");
        let host_cli = dir.join("host-seat");
        std::fs::write(
            &host_cli,
            format!(
                "#!/bin/sh\necho ran-on-host >> '{}'\necho 'RECOMMENDATION: 1 — host'\n",
                marker.display()
            ),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&host_cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let seat = |key: &str| AgenticCli {
            key: key.into(),
            display_name: key.into(),
            binary: host_cli.display().to_string(),
            headless_invocation: format!("{} {{PROMPT}}", host_cli.display()),
            category: Category::AgenticCoder,
            input_mode: InputMode::PromptArg,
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
        };
        /// The seat runner: records each unit and answers as a seat container would.
        #[derive(Default)]
        struct Seats(Mutex<Vec<crate::workflow::StepInput>>);
        impl crate::workflow::StepRunner for Seats {
            fn run_unit(&self, i: &crate::workflow::StepInput) -> crate::workflow::StepOutput {
                self.0.lock().unwrap().push(i.clone());
                crate::workflow::StepOutput {
                    run_id: i.run_id.clone(),
                    unit_ix: i.unit_ix,
                    attempt: i.attempt,
                    output: "RECOMMENDATION: 2 — ran in a seat container\nTOP_RISK: none\n".into(),
                    status: crate::workflow::StepStatus::Ok,
                    usage: None,
                    files: Vec::new(),
                    tools: Vec::new(),
                    governed: false,
                }
            }
        }
        let set = |k: &str, v: &std::ffi::OsStr| std::env::set_var(k, v);
        let prev: Vec<(&str, Option<std::ffi::OsString>)> = [
            crate::container_floor::SEAT_FLOOR_ENV,
            wicked_apps_core::spawn::WORKER_HOME_ENV,
        ]
        .into_iter()
        .map(|k| (k, std::env::var_os(k)))
        .collect();
        set(
            wicked_apps_core::spawn::WORKER_HOME_ENV,
            dir.join("worker").as_os_str(),
        );
        let convene = |floor: &str, n: usize| {
            set(
                crate::container_floor::SEAT_FLOOR_ENV,
                std::ffi::OsStr::new(floor),
            );
            let runner = Arc::new(Seats::default());
            let core = Core::spawn_with_engine(
                dir.join(format!("core-{n}.db")).to_str().unwrap(),
                Arc::new(wicked_council::dispatch::RealDispatcher::default()),
                runner.clone(),
            );
            let verdict = core
                .convene_decision(
                    DecisionRequest {
                        session_id: format!("run-floor-{n}"),
                        ord: 1,
                        question: "Is the finding at src/a.rs:10 a defect?".into(),
                        options: vec!["Monitor: yes".into(), "Worker: no".into()],
                        evidence: "src/a.rs:10".into(),
                    },
                    vec![seat("a"), seat("b")],
                )
                .expect("the council rules");
            let seen = runner.0.lock().unwrap().clone();
            (verdict, seen)
        };

        let (verdict, seen) = convene("container", 1);
        assert!(
            !marker.exists(),
            "no ballot runs the host CLI under the container floor: {:?}",
            std::fs::read_to_string(&marker)
        );
        let mut keys: Vec<_> = seen
            .iter()
            .map(|i| i.unit.assigned_cli.clone().unwrap_or_default())
            .collect();
        keys.sort();
        assert_eq!(keys, vec!["a", "b"], "every ballot went to its seat");
        for i in &seen {
            assert_eq!(i.unit.session_id, "council");
            assert!(
                crate::execute_wrapped::runs_in_seat(i),
                "the worker arming path"
            );
            assert!(i.governance.is_none(), "a ballot stays ungoverned");
            assert!(i.workdir.is_none(), "a ballot gets no repository");
            assert!(i
                .unit
                .description
                .contains("Is the finding at src/a.rs:10 a defect?"));
            assert!(i.run_id.starts_with("council-"), "{}", i.run_id);
        }
        assert_ne!(seen[0].run_id, seen[1].run_id, "one run id per ballot");
        assert_eq!(
            verdict.winner,
            Some(1),
            "the seats' votes decide: {verdict:?}"
        );
        assert_eq!(
            verdict.ballots_in.as_deref(),
            Some(crate::decision::BALLOTS_IN_SEAT_CONTAINER)
        );

        let (verdict, seen) = convene("host", 2);
        assert!(
            seen.is_empty(),
            "the host floor never hands a ballot to the seat runner"
        );
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap().lines().count(),
            2,
            "both ballots ran their host CLI"
        );
        assert_eq!(verdict.winner, Some(0), "{verdict:?}");
        assert_eq!(
            verdict.ballots_in.as_deref(),
            Some(crate::decision::BALLOTS_IN_HOST)
        );

        for (k, v) in prev {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ── Test-harness hygiene (core#311) — the LIB test binary's pre-main arming ──────────────────
/// Arm the hermetic emit spool BEFORE main for `cargo test --lib`: unit tests across this crate
/// drive gate and governance paths whose fire-and-forget `wicked.*` emissions would otherwise
/// spool to the operator's real `~/.something-wicked/wicked-apps/emit-outbox.ndjson` replay
/// queue. Pre-main is single-threaded, so no test thread can emit before the override is set.
/// The integration-test binaries each carry their own copy of this block (enforced by
/// `tests/harness_hygiene.rs`); this one covers the inline `#[cfg(test)]` modules.
// macOS and Linux only: the verify gate's repo-checks floor has no OS write boundary on Windows,
// where a code-verifying phase fails closed by design (see the module).
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod two_seat_e2e_tests;

#[cfg(test)]
mod test_harness_hygiene {
    /// SAFETY (`ctor(unsafe)`): runs before `main` on one thread and only sets process env vars
    /// via the std API — no allocator setup, no threads, no panics across the FFI boundary.
    #[ctor::ctor(unsafe)]
    fn arm_hermetic_emit_spool() {
        wicked_apps_core::emit::hermetic_test_spool();
        // The floor's exclusion is ON by default (core#1101); pinned ON here so an operator's own
        // `WICKED_FLOOR_EXCLUDE` never changes what the tests exercise (one test pins it off).
        std::env::set_var(crate::repo_checks::FLOOR_EXCLUDE_ENV, "on");
    }
}

#[cfg(test)]
mod engine_capability_tests {
    /// The loaded engine reports the operator-pick enforcement it carries.
    #[test]
    fn the_engine_reports_the_operator_pick_capability() {
        assert!(super::ENGINE_CAPABILITIES.contains(&"operator_pick"));
    }
}
