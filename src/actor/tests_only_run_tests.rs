//! The tests-only scope derives from the RUN kind fixed at launch
//! ([`AgentSession::tests_only_run`]), stamped at every dispatch (`stamp_tests_only`) and read by
//! the floor fix from the run flag. No plan step, PLAN+ addition, shadow preset, revision or
//! later `team_plan.preset` write can set or drop it. Separate from `tests_only_scope_tests`.

use super::{is_tests_only_run_kind, stamp_tests_only};
use crate::domain::{AgentSession, SessionStatus, WorkUnit};
use crate::workflow::PhaseRole;

/// A run as the launch records it: `tests_only_run` from the preset the launch named.
fn launched(preset: Option<&str>) -> AgentSession {
    let mut s = super::worker_code_graph_tests::session_at("r", SessionStatus::Executing);
    s.team_plan = preset.map(|p| crate::plan_gate::TeamPlanState {
        preset: Some(p.to_string()),
        ..Default::default()
    });
    s.tests_only_run = is_tests_only_run_kind(preset);
    s
}

/// The units a plan composes to (what the launch and every revision plan from).
fn planned(steps: serde_json::Value) -> Vec<WorkUnit> {
    let plan: crate::plan::PlanSteps =
        serde_json::from_value(serde_json::json!({ "steps": steps })).unwrap();
    let def = crate::plan::compose(crate::catalog::catalog(), &plan).expect("composes");
    crate::plan::plan_from_def(&def, "x", "r")
}

fn dispatched(session: &AgentSession, mut units: Vec<WorkUnit>) -> Vec<WorkUnit> {
    for u in &mut units {
        stamp_tests_only(session, u);
    }
    units
}

fn marked(units: &[WorkUnit]) -> Vec<String> {
    units
        .iter()
        .filter(|u| u.tests_only_scope)
        .map(|u| u.phase_id().unwrap_or(&u.id).to_string())
        .collect()
}

/// A suite-health creator unit has the flag; its evaluators and Tool units do not.
#[test]
fn a_suite_health_creator_unit_is_scoped_from_the_run_kind() {
    assert!(is_tests_only_run_kind(Some("suite-health")));
    let run = launched(Some("suite-health"));
    assert!(run.tests_only_run);
    let steps = crate::catalog::builtin_preset("suite-health").unwrap();
    let units = dispatched(&run, planned(serde_json::to_value(steps).unwrap()));
    assert_eq!(marked(&units), ["fix"]);
    assert!(
        units.iter().all(|u| u.tests_only_run),
        "every unit carries the run flag"
    );
    let mut tool = WorkUnit::pending("r:run", "r", 9, "run");
    tool.role = PhaseRole::Creator;
    tool.tool_cmd = Some(vec!["true".into()]);
    stamp_tests_only(&run, &mut tool);
    assert!(
        !tool.tests_only_scope,
        "a Tool unit is the engine's own command"
    );
}

/// A plan, or a PLAN+ addition, on a run of another kind does not
/// scope anything: the unit is stamped from the run at dispatch. A user plan names no preset, and
/// no other preset is a tests-only kind.
#[test]
fn a_plan_or_plan_plus_cannot_set_it_on_another_run_kind() {
    for preset in [
        None,
        Some("refactor"),
        Some("qe-author-tests"),
        Some("SUITE-HEALTH"),
    ] {
        assert!(!is_tests_only_run_kind(preset), "{preset:?}");
        let run = launched(preset);
        let units = dispatched(
            &run,
            planned(serde_json::json!([
                {"catalog": "build", "id": "build"},
                // A PLAN+ addition: one more creator step.
                {"catalog": "build", "id": "extra", "depends_on": ["build"]}
            ])),
        );
        assert!(
            marked(&units).is_empty(),
            "{preset:?}: {:?}",
            marked(&units)
        );
    }
}

/// A suite-health creator is scoped regardless of the steps a plan supplies.
#[test]
fn a_plan_cannot_drop_it_on_suite_health() {
    let run = launched(Some("suite-health"));
    let units = dispatched(
        &run,
        planned(serde_json::json!([
            {"catalog": "understand", "id": "diagnose"},
            {"catalog": "build", "id": "fix", "depends_on": ["diagnose"]},
            // A revision's added creator step, with no declaration at all.
            {"catalog": "build", "id": "fix-2", "depends_on": ["fix"]}
        ])),
    );
    assert_eq!(marked(&units), ["fix", "fix-2"]);
}

/// The floor fix (a creator cloned from the read-only verify unit on the worker) is scoped by
/// the RUN flag, not by the cloned unit's own scope: contained on a tests-only run even though
/// the verify unit is unscoped, and unscoped on another run even if the source carried a scope.
#[test]
fn the_floor_fix_is_contained_by_the_run_flag() {
    let fix = crate::repo_checks::FloorFix {
        note: "fix it".into(),
        seat: "claude".into(),
    };
    let run = launched(Some("suite-health"));
    let mut verify = WorkUnit::pending("r:verify", "r", 7, "verify");
    verify.role = PhaseRole::Evaluator;
    stamp_tests_only(&run, &mut verify);
    assert!(verify.tests_only_run && !verify.tests_only_scope);
    let fixer = crate::cli_runner::floor_fix_unit(&verify, &fix);
    assert_eq!(fixer.role, PhaseRole::Creator);
    assert!(fixer.tests_only_scope, "the fixer is held to test files");

    let other = launched(Some("refactor"));
    let mut source = WorkUnit::pending("r:verify", "r", 7, "verify");
    source.role = PhaseRole::Evaluator;
    source.tests_only_scope = true; // a stale or forged scope on the source unit
    stamp_tests_only(&other, &mut source);
    assert!(!crate::cli_runner::floor_fix_unit(&source, &fix).tests_only_scope);
    let mut unstamped = WorkUnit::pending("r:verify", "r", 7, "verify");
    unstamped.tests_only_scope = true;
    assert!(
        !crate::cli_runner::floor_fix_unit(&unstamped, &fix).tests_only_scope,
        "inheritance alone never scopes the fixer"
    );
}

/// The run kind is fixed at launch: a later write to `team_plan.preset` (a proposal that carries
/// one, `plan_gate::decide`; the scope step's state) changes nothing, either way.
#[test]
fn a_later_preset_write_does_not_change_the_run_kind() {
    let mut run = launched(Some("refactor"));
    run.team_plan.as_mut().unwrap().preset = Some("suite-health".into());
    let mut build = WorkUnit::pending("r:build", "r", 2, "build");
    build.role = PhaseRole::Creator;
    stamp_tests_only(&run, &mut build);
    assert!(!run.tests_only_run && !build.tests_only_scope);

    let mut run = launched(Some("suite-health"));
    run.team_plan.as_mut().unwrap().preset = Some("refactor".into());
    stamp_tests_only(&run, &mut build);
    assert!(run.tests_only_run && build.tests_only_scope);
}

/// An existing run (stored before `tests_only_run` existed) reads `false`, serializes without
/// the new key, and its units stay unmarked at their next dispatch: no migration.
#[test]
fn an_existing_run_is_unchanged() {
    let stored = launched(Some("suite-health"));
    let mut json = serde_json::to_value(&stored).unwrap();
    json.as_object_mut().unwrap().remove("tests_only_run");
    let old: AgentSession = serde_json::from_value(json.clone()).unwrap();
    assert!(
        !old.tests_only_run,
        "a run launched before the field is not a tests-only run"
    );
    assert_eq!(
        serde_json::to_value(&old).unwrap(),
        json,
        "byte-stable, no new key"
    );
    let mut fix = WorkUnit::pending("r:fix", "r", 2, "fix");
    fix.role = PhaseRole::Creator;
    let before = serde_json::to_value(&fix).unwrap();
    assert!(!stamp_tests_only(&old, &mut fix), "nothing changes");
    assert_eq!(serde_json::to_value(&fix).unwrap(), before);
}
