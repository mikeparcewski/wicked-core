//! (core#2109, option E) The engine's acceptance pass: one per QE executor attempt, on the checks
//! floor pod, with the declared cases run in its own `cases` container against the server the
//! engine starts in `checks`. Its own entry, so [`FloorContext`] gains no field.

use std::path::Path;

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
