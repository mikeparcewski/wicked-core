//! The tests-only scope, end to end over REAL scratch git worktrees: the edit gate
//! (`gate_hook::tests_only_denial`) and step acceptance (`actor::write_scope_denial`)
//! for a unit with tests-only scope (the `suite-health` `fix` step), and the
//! unchanged behaviour of every other unit. The regression: a tests-only fix edited
//! `workshop.js` (`makeCounter()` → `makeCounter(start = 0)`) beside `tests/flaky.test.js`.

use super::write_scope_denial;

fn tests_only_acceptance_denial(unit: &WorkUnit, workdir: Option<&str>) -> Option<String> {
    let report = crate::worktree_guard::scope_report(
        unit,
        workdir.map(Path::new),
        unit.run_base_commit.as_deref(),
    );
    write_scope_denial(unit, report.as_ref())
}
use crate::domain::WorkUnit;
use std::path::{Path, PathBuf};

const WORKSHOP: &str =
    "function makeCounter() { let n = 0; return () => ++n; }\nmodule.exports = { makeCounter };\n";
const WORKSHOP_CHANGED: &str = "function makeCounter(start = 0) { let n = start; return () => ++n; }\nmodule.exports = { makeCounter };\n";
const FLAKY: &str = "const { makeCounter } = require('../workshop');\ntest('counts', () => { expect(makeCounter()()).toBe(1); });\n";

fn git(cwd: &Path, args: &[&str]) {
    // spawn-audit: test-only — a git fixture building the worktree layout under test; it reads no engine state.
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// A clean repo in the suite health layout with a linked run worktree on `wicked/<run>`.
fn tests_only_repo(tag: &str) -> (PathBuf, PathBuf) {
    let base = std::env::temp_dir().join(format!("wicked-tests-only-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let repo = base.join("repo");
    std::fs::create_dir_all(repo.join("tests")).unwrap();
    git(&repo, &["init", "-q", "."]);
    git(&repo, &["config", "user.email", "t@example.invalid"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("workshop.js"), WORKSHOP).unwrap();
    std::fs::write(repo.join("tests").join("flaky.test.js"), FLAKY).unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "base"]);
    let wt = repo.join(".wicked").join("worktrees").join("run1");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            wt.to_str().unwrap(),
            "-b",
            "wicked/run1",
        ],
    );
    let wt = std::fs::canonicalize(&wt).unwrap();
    (base, wt)
}

fn tests_only_unit(base: &Path, wt: &Path) -> WorkUnit {
    let mut u = WorkUnit::pending("s:fix", "s", 6, "fix the flaky test");
    u.role = crate::workflow::PhaseRole::Creator;
    u.executes_code = true;
    let dispatch = crate::worktree_guard::snapshot(wt, &base.join("repo")).unwrap();
    u.run_base_commit = Some(dispatch.head.clone());
    u.worktree_baseline = Some(dispatch);
    u.tests_only_scope = true;
    u
}

fn write_call(path: &Path) -> serde_json::Value {
    serde_json::json!({ "path": path.to_string_lossy() })
}

fn bash_call(command: &str) -> serde_json::Value {
    serde_json::json!({ "command": command })
}

/// (3a) A CLEAN repo under test-only intent that edits only tests: every edit is allowed at the
/// gate, and the step is accepted — uncommitted and committed on the run branch.
#[test]
fn a_clean_repo_editing_only_tests_is_allowed_and_accepted() {
    let (base, wt) = tests_only_repo("clean");
    let unit = tests_only_unit(&base, &wt);
    let wd = wt.to_str().unwrap();
    assert_eq!(
        tests_only_acceptance_denial(&unit, Some(wd)),
        None,
        "pristine tree"
    );

    let test_file = wt.join("tests").join("flaky.test.js");
    for (tool, ctx) in [
        ("Write", write_call(&test_file)),
        ("Edit", serde_json::json!({ "path": "tests/flaky.test.js" })),
        (
            "Write",
            serde_json::json!({ "path": "tests/helpers/clock.js" }),
        ),
        (
            "Write",
            serde_json::json!({ "path": "src/counter.spec.ts" }),
        ),
        ("Bash", bash_call("echo '// fixed' >> tests/flaky.test.js")),
    ] {
        assert_eq!(
            crate::gate_hook::tests_only_denial(&ctx, tool, &wt, None),
            None,
            "`{tool}` {ctx} is a test write"
        );
    }
    // A write OUTSIDE the tree is not this gate's question (the filesystem boundary answers it).
    let outside = base.join("notes.txt");
    assert_eq!(
        crate::gate_hook::tests_only_denial(&write_call(&outside), "Write", &wt, None),
        None
    );
    // A read is never refused.
    assert_eq!(
        crate::gate_hook::tests_only_denial(
            &write_call(&wt.join("workshop.js")),
            "Read",
            &wt,
            None
        ),
        None
    );

    std::fs::write(&test_file, format!("{FLAKY}// deterministic now\n")).unwrap();
    assert_eq!(
        tests_only_acceptance_denial(&unit, Some(wd)),
        None,
        "an uncommitted test-only diff is accepted"
    );
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-qm", "test: deterministic"]);
    assert_eq!(
        tests_only_acceptance_denial(&unit, Some(wd)),
        None,
        "a committed test-only diff is accepted"
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// (3b) The regression: a changed PRODUCTION file is refused at the edit gate (every spelling) and
/// at step acceptance, uncommitted and committed, with a reason naming the file.
#[test]
fn the_production_edit_is_refused_at_edit_and_at_acceptance() {
    let (base, wt) = tests_only_repo("prod");
    let unit = tests_only_unit(&base, &wt);
    let wd = wt.to_str().unwrap();
    let workshop = wt.join("workshop.js");
    for (tool, ctx) in [
        ("Edit", write_call(&workshop)),
        ("Write", serde_json::json!({ "path": "workshop.js" })),
        (
            "Edit",
            serde_json::json!({ "path": "tests/../workshop.js" }),
        ),
        (
            "NotebookEdit",
            serde_json::json!({ "path": "./workshop.js" }),
        ),
        ("Bash", bash_call("sed -n p workshop.js > workshop.js")),
        ("Bash", bash_call("cat > workshop.js <<'EOF'\nx\nEOF")),
        ("Bash", bash_call("cp tests/flaky.test.js workshop.js")),
        ("Bash", bash_call("echo x > \"$TARGET\"")),
    ] {
        let reason = crate::gate_hook::tests_only_denial(&ctx, tool, &wt, None)
            .unwrap_or_else(|| panic!("`{tool}` {ctx} must be refused"));
        assert!(reason.starts_with("phase scope (tests only):"), "{reason}");
    }
    let named =
        crate::gate_hook::tests_only_denial(&write_call(&workshop), "Edit", &wt, None).unwrap();
    assert!(named.contains("`workshop.js` in the tree"), "{named}");

    // A link planted under tests/ that lands on production code is judged where it lands.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&workshop, wt.join("tests").join("link.test.js")).unwrap();
        assert!(crate::gate_hook::tests_only_denial(
            &serde_json::json!({ "path": "tests/link.test.js" }),
            "Write",
            &wt,
            None
        )
        .is_some());
        std::fs::remove_file(wt.join("tests").join("link.test.js")).unwrap();
    }

    // Acceptance: the production diff (test + workshop.js) is refused, naming the production file only.
    std::fs::write(&workshop, WORKSHOP_CHANGED).unwrap();
    std::fs::write(
        wt.join("tests").join("flaky.test.js"),
        format!("{FLAKY}// fixed\n"),
    )
    .unwrap();
    let denial =
        tests_only_acceptance_denial(&unit, Some(wd)).expect("uncommitted production diff");
    assert!(denial.contains("workshop.js"), "{denial}");
    assert!(!denial.contains("flaky.test.js"), "{denial}");
    assert!(denial.contains("`fix`"), "names the phase: {denial}");
    assert!(denial.contains("1 non-test (production) file"), "{denial}");
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-qm", "fix: makeCounter(start = 0)"]);
    let committed =
        tests_only_acceptance_denial(&unit, Some(wd)).expect("committed production diff");
    assert!(committed.contains("workshop.js"), "{committed}");
    // A deleted production file is a production change too.
    git(&wt, &["reset", "-q", "--hard", "HEAD~1"]);
    std::fs::remove_file(&workshop).unwrap();
    assert!(tests_only_acceptance_denial(&unit, Some(wd)).is_some());
    // Fail-closed: a marked unit with no tree is refused, never assumed clean.
    assert!(tests_only_acceptance_denial(&unit, None).is_some());
    let _ = std::fs::remove_dir_all(&base);
}

/// (3c) A NON-test-only job editing production: unchanged. The acceptance check is silent, and
/// the existing phase-scope gate (the one evaluate_tool_call ran before this change) still lets
/// an ordinary creator write production code.
#[test]
fn a_job_without_tests_only_editing_production_is_unchanged() {
    let (base, wt) = tests_only_repo("other");
    let mut unit = tests_only_unit(&base, &wt);
    unit.tests_only_scope = false;
    let wd = wt.to_str().unwrap();
    std::fs::write(wt.join("workshop.js"), WORKSHOP_CHANGED).unwrap();
    assert_eq!(tests_only_acceptance_denial(&unit, Some(wd)), None);
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-qm", "feat"]);
    assert_eq!(tests_only_acceptance_denial(&unit, Some(wd)), None);
    assert_eq!(tests_only_acceptance_denial(&unit, None), None);
    let posture = crate::write_posture::WritePosture::of(&unit, true);
    assert_eq!(posture, crate::write_posture::WritePosture::Full);
    assert_eq!(
        crate::gate_hook::phase_scope_denial(
            unit.pre_build_scope,
            posture,
            &write_call(&wt.join("workshop.js")),
            "Edit",
            &wt,
            None,
            &[],
        ),
        None,
        "an ordinary build creator still writes production code"
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// Stored runs and their decisions retain the same serialized form.
#[test]
fn existing_decisions_and_other_job_kinds_are_preserved() {
    let unit = WorkUnit::pending("s:build", "s", 1, "build it");
    let json = serde_json::to_value(&unit).unwrap();
    assert!(
        json.get("tests_only_scope").is_none(),
        "unmarked units gain no key"
    );
    let back: WorkUnit = serde_json::from_value(json.clone()).unwrap();
    assert!(!back.tests_only_scope);
    assert_eq!(
        serde_json::to_value(&back).unwrap(),
        json,
        "byte-stable round trip"
    );

    for flag in [true, false] {
        let proposed = serde_json::json!({"steps":[{"catalog":"build","tests_only":flag}]});
        assert!(
            serde_json::from_value::<crate::plan::PlanSteps>(proposed).is_err(),
            "the plan cannot declare or remove run-level scope"
        );
    }
}

#[test]
fn scope_needs_a_verifiable_tree_and_a_recorded_base() {
    let (base, wt) = tests_only_repo("evidence");
    let wd = wt.to_str().unwrap();
    let mut unit = tests_only_unit(&base, &wt);
    let missing = base.join("missing");
    assert!(tests_only_acceptance_denial(&unit, missing.to_str()).is_some());
    unit.run_base_commit = None;
    assert!(tests_only_acceptance_denial(&unit, Some(wd)).is_some());
    unit.run_base_commit = Some("0".repeat(40));
    assert!(tests_only_acceptance_denial(&unit, Some(wd)).is_some());
    unit.run_base_commit = Some(unit.worktree_baseline.as_ref().unwrap().head.clone());
    unit.worktree_baseline = None;
    assert!(tests_only_acceptance_denial(&unit, Some(wd)).is_some());
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn scope_counts_both_ends_of_moves_and_separate_index_changes() {
    let (base, wt) = tests_only_repo("move");
    let wd = wt.to_str().unwrap();
    let unit = tests_only_unit(&base, &wt);
    git(&wt, &["mv", "workshop.js", "tests/helper.js"]);
    let held = tests_only_acceptance_denial(&unit, Some(wd)).unwrap();
    assert!(held.contains("workshop.js"), "{held}");
    git(&wt, &["commit", "-qm", "move"]);
    git(&wt, &["branch", "keep"]);
    let held = tests_only_acceptance_denial(&unit, Some(wd)).unwrap();
    assert!(held.contains("workshop.js"), "{held}");
    git(&wt, &["reset", "-q", "--hard", "HEAD~1"]);
    std::fs::write(wt.join("workshop.js"), WORKSHOP_CHANGED).unwrap();
    git(&wt, &["add", "workshop.js"]);
    std::fs::write(wt.join("workshop.js"), WORKSHOP).unwrap();
    let held = tests_only_acceptance_denial(&unit, Some(wd)).unwrap();
    assert!(held.contains("workshop.js"), "{held}");
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn write_set_and_test_scope_both_apply_and_missing_evidence_holds() {
    let (base, wt) = tests_only_repo("both");
    let mut unit = tests_only_unit(&base, &wt);
    assert!(write_scope_denial(&unit, None).is_some());
    unit.write_set = vec!["tests/allowed.test.js".into()];
    std::fs::write(wt.join("tests/flaky.test.js"), "changed").unwrap();
    let held = tests_only_acceptance_denial(&unit, wt.to_str()).unwrap();
    assert!(held.contains("tests/flaky.test.js"), "{held}");
    unit.write_set = vec!["tests/".into()];
    assert!(tests_only_acceptance_denial(&unit, wt.to_str()).is_none());
    std::fs::remove_dir_all(base).unwrap();
}
