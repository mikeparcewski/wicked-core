//! (core#2109, option E) The engine's acceptance pass: one per QE executor attempt, on the checks
//! floor pod, with the declared cases run in its own `cases` container against the server the
//! engine starts in `checks`. Its own entry, so [`FloorContext`] gains no field.

use std::path::Path;
use std::time::Instant;

use crate::checks_container::{ChecksFloor, Mode};
use crate::qe_acceptance::cases::{AcceptanceSpec, NotRunClass, RawRun};
use crate::repo_checks::{FloorContext, FloorStop};
use crate::workflow::DeltaSink;

/// Run the acceptance pass for `spec` on `root`, the guarded checkout of the unit's tree (the
/// caller makes it and removes it, as for the verify floor). Never fails: a pass that cannot run
/// returns [`RawRun::not_run`] with its class and reason.
// Not called until the review wires it (core#2109 lane Q); the allow goes then.
#[allow(dead_code)]
pub(crate) fn run(
    _root: &Path,
    _ctx: &FloorContext,
    _spec: &AcceptanceSpec,
    _stop: Option<&FloorStop>,
    _emit: &DeltaSink,
) -> RawRun {
    RawRun {
        not_run: Some((
            NotRunClass::Infra,
            "the acceptance pass is not built".to_string(),
        )),
        ..RawRun::default()
    }
}

/// The pass's one wall budget, setup and cases together.
pub(crate) const BUDGET: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// Whether this engine host runs the pass, and on what: cases run only in a pod.
pub(crate) fn pass_runner(
    unix: bool,
    mode: Result<Mode, String>,
) -> Result<(), (NotRunClass, String)> {
    let _ = (unix, mode);
    Err((
        NotRunClass::Infra,
        "the acceptance pass is not built".to_string(),
    ))
}

/// The pass on a prepared floor, ended by `deadline` (the pass's wall budget).
#[allow(dead_code)]
pub(crate) fn pass(
    floor: &ChecksFloor,
    root: &Path,
    spec: &AcceptanceSpec,
    stop: Option<&FloorStop>,
    emit: &DeltaSink,
    deadline: Instant,
) -> RawRun {
    let _ = (floor, root, spec, stop, emit, deadline);
    RawRun {
        not_run: Some((
            NotRunClass::Infra,
            "the acceptance pass is not built".to_string(),
        )),
        ..RawRun::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::qe_acceptance::cases::CaseOutcome;

    /// (core#2109, T10) The pass runs on pods on every unix engine host under `auto`, Linux
    /// included (main's `auto` keeps Linux on the host floor), and under `container`. An explicit
    /// `sandbox`, or a host that is not unix, is `not_run` and prepares nothing.
    #[test]
    fn auto_runs_the_acceptance_pass_on_pods_on_every_unix_host_2109() {
        assert_eq!(pass_runner(true, Ok(Mode::Auto)), Ok(()));
        assert_eq!(pass_runner(true, Ok(Mode::Container)), Ok(()));
        let (class, why) = pass_runner(true, Ok(Mode::Sandbox)).unwrap_err();
        assert_eq!(class, NotRunClass::HostFloor);
        assert!(why.contains("sandbox") && why.contains("pod"), "{why}");
        let (class, why) = pass_runner(false, Ok(Mode::Auto)).unwrap_err();
        assert_eq!(class, NotRunClass::HostFloor);
        assert!(why.contains("unix"), "{why}");
        let (class, why) =
            pass_runner(true, Err("WICKED_FLOOR_RUNNER=x is not".into())).unwrap_err();
        assert_eq!(class, NotRunClass::Infra);
        assert!(why.contains("WICKED_FLOOR_RUNNER=x"), "{why}");
        // This crate's tests run `sandbox` unless a test asks otherwise: nothing is prepared.
        let spec = AcceptanceSpec::default();
        let raw = run(
            Path::new("/nonexistent/tree"),
            &FloorContext::default(),
            &spec,
            None,
            &|_: &str| {},
        );
        assert_eq!(raw.not_run.map(|n| n.0), Some(NotRunClass::HostFloor));
        assert!(raw.runner.is_none());
        assert!(raw.cases.is_empty());
    }

    /// (core#2109, T9) A case that fails on an oversubscribed host is a fail, run once (no flaky
    /// retry); the pass has one 30-minute budget, and the case it cuts and every later one are
    /// `not_run` (budget).
    #[cfg(unix)]
    #[test]
    fn acceptance_cases_get_no_retry_and_one_budget_2109() {
        use crate::checks_container::tests::acceptance_fake::*;
        assert_eq!(BUDGET, std::time::Duration::from_secs(30 * 60));
        let spec = spec(&["a.mjs", "b.mjs"]);
        let load = crate::repo_checks::test_seam::pin(1000.0, 1);
        let mut f = Fake::new(&spec, &[]);
        f.set("tap-a.mjs", "TAP version 13\nnot ok 1 - x\n");
        f.set("exit-a.mjs", "1");
        f.set("tap-b.mjs", &tap(1, 1, 0, 0));
        let raw = f.pass(&spec);
        drop(load);
        assert_eq!(raw.cases.len(), 2, "{raw:?}");
        assert_eq!(raw.cases[0].outcome, CaseOutcome::Fail, "{raw:?}");
        assert_eq!(raw.cases[0].exit, Some(1));
        assert_eq!(f.case_runs("a.mjs"), 1, "no retry");
        assert_eq!(raw.cases[1].outcome, CaseOutcome::Pass);

        let mut f = Fake::new(&spec, &[]);
        f.set("sleep-a.mjs", "60");
        let raw = f.pass_until(&spec, Instant::now() + std::time::Duration::from_secs(10));
        match &raw.not_run {
            Some((class, _)) => assert_eq!(*class, NotRunClass::Budget, "{raw:?}"),
            None => {
                assert_eq!(raw.cases.len(), 2, "{raw:?}");
                for c in &raw.cases {
                    assert_eq!(
                        not_run(&c.outcome).map(|n| n.0),
                        Some(NotRunClass::Budget),
                        "{c:?}"
                    );
                }
            }
        }
        assert!(f.case_runs("a.mjs") <= 1);
        assert_eq!(f.case_runs("b.mjs"), 0);
    }

    /// (core#2109, T11) Every `after` reason is `not_run`, never `pass` or `fail`: an OOM kill in
    /// `cases` (that case only), a stream lost before the exit code, a wrapper whose exit code
    /// disagrees with kubectl's, and a tracked file changed by install or prepare (the whole pass).
    #[cfg(unix)]
    #[test]
    fn every_after_reason_is_not_run_2109() {
        use crate::checks_container::tests::acceptance_fake::*;
        let spec = spec(&["a.mjs", "b.mjs"]);
        for (steer, rule) in [
            ("oomin-a.mjs", "ran out of memory"),
            ("lose-a.mjs", "exec stream was lost"),
            ("rcmismatch-a.mjs", "exec stream was lost"),
        ] {
            let mut f = Fake::new(&spec, &[]);
            f.set("tap-a.mjs", &tap(1, 1, 0, 0));
            f.set("tap-b.mjs", &tap(1, 1, 0, 0));
            f.set(steer, "cases");
            if steer == "rcmismatch-a.mjs" {
                f.set("exit-a.mjs", "1");
            }
            let raw = f.pass(&spec);
            assert_eq!(raw.not_run, None, "{steer}: {raw:?}");
            let (class, why) = not_run(&raw.cases[0].outcome)
                .unwrap_or_else(|| panic!("{steer}: {:?}", raw.cases[0]));
            assert_eq!(class, NotRunClass::Infra, "{steer}");
            assert!(why.contains(rule), "{steer}: {why}");
            assert_eq!(
                raw.cases[1].outcome,
                CaseOutcome::Pass,
                "{steer}: the next case runs"
            );
        }
        let mut f = Fake::new(&spec, &[]);
        f.set("changed", "");
        let raw = f.pass(&spec);
        let (class, why) = raw.not_run.clone().unwrap_or_else(|| panic!("{raw:?}"));
        assert_eq!(class, NotRunClass::Infra);
        assert!(why.contains("changed tracked files"), "{why}");
        assert_eq!(f.case_runs("a.mjs") + f.case_runs("b.mjs"), 0);
    }
}
