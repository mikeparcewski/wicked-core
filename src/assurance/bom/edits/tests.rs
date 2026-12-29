use super::*;
use crate::worktree_guard::{ChangedPath, WorktreeSnapshot};

fn snap(tree: &str) -> WorktreeSnapshot {
    WorktreeSnapshot {
        head: "head".into(),
        head_ref: None,
        tree: tree.into(),
        taken_at_ms: 0,
        git_dir: Some("pin".into()),
    }
}

fn mutation() -> WorktreeMutation {
    WorktreeMutation {
        before: snap("before"),
        after: snap("edit"),
        changed: vec![ChangedPath {
            status: "M".into(),
            path: "private-path".into(),
        }],
        head_moved: false,
        restored: true,
        restore_error: None,
        suggestion_ref: Some("pinned".into()),
    }
}

fn reviewer() -> WorkUnit {
    let mut u = WorkUnit::pending("job:review", "job", 2, "review");
    u.role = PhaseRole::Evaluator;
    u.assigned_cli = Some("reviewer".into());
    u.assigned_invocation = Some("private-command".into());
    u.last_attempt = Some(0);
    u
}

#[test]
fn possible_editor_is_excluded_without_an_authorship_claim() {
    let review = recorded();
    let mut target = builder(&review, false);
    assert!(begin(&mut target, 1, Some("before")));
    finish(&mut target, 1, Some(&end("partial")));
    let mut checker = reviewer();
    checker.assigned_invocation = None;
    let units = [target, checker.clone()];
    assert_eq!(crate::pipeline::work_authors(&units, 2), ["builder"]);
    assert!(conflict(&units, &checker, "reviewer", None).is_some());
    assert!(conflict(&units, &checker, "reviewer#2", None).is_some());
    assert!(conflict(&units, &checker, "other", Some(&["provider".into()])).is_some());
    assert!(conflict(&units, &checker, "other", Some(&[])).is_none());
    let mut other = checker.clone();
    other.assigned_cli = Some("other".into());
    other.assigned_invocation = Some("binary".into());
    assert!(conflict(&units, &other, "other", Some(&[])).is_some());
    let old = builder(&reviewer(), true);
    assert!(conflict(&[old], &checker, "other", Some(&[])).is_some());
    assert!(public(&review).is_empty());
}

fn recorded() -> WorkUnit {
    let mut u = reviewer();
    capture(
        &mut u,
        0,
        &mutation(),
        Some(&["provider".into()]),
        |seat, cmd| {
            assert_eq!(seat, "reviewer");
            assert_eq!(cmd.as_deref(), Some("private-command"));
            vec!["binary".into()]
        },
    );
    u
}

fn builder(source: &WorkUnit, accepted: bool) -> WorkUnit {
    let mut u = WorkUnit::pending("job:build", "job", 1, "build");
    u.role = PhaseRole::Creator;
    u.assigned_cli = Some("builder".into());
    u.authored_by = vec!["builder".into()];
    u.authored_binaries = vec!["original".into()];
    u.observed_providers = vec!["original-provider".into()];
    u.last_attempt = Some(1);
    u.worktree_baseline = Some(snap("before"));
    u.rework_of = Some(2);
    rewind(&mut u, offer(source, &mutation(), 1, accepted));
    u
}

fn end(tree: &str) -> PostStepTree {
    PostStepTree {
        returned: None,
        git_dir: "pin".into(),
        tree: Some(tree.into()),
    }
}

#[test]
fn acceptance_keeps_the_original_dispatch_across_parked_reseat_and_reload() {
    let mut cursor = recorded();
    cursor.assigned_cli = Some("replacement".into());
    cursor.assigned_invocation = None;
    cursor.observed_providers = vec!["unrelated".into()];
    let saved = serde_json::to_vec(&cursor).unwrap();
    let cursor: WorkUnit = serde_json::from_slice(&saved).unwrap();
    assert!(public(&cursor).is_empty());
    let mut u = builder(&cursor, true);
    rewind(&mut u, offer(&cursor, &mutation(), 1, true));
    assert_eq!(u.review_edits.len(), 1);
    assert!(u.review_edits[0].accepted);
    assert_eq!(u.review_edits[0].attempt, Some(0));
    assert_eq!(u.review_edits[0].matched_attempt, None);
    assert_eq!(u.authored_by, ["builder", "reviewer"]);
    assert_eq!(u.authored_binaries, ["original", "binary"]);
    assert_eq!(u.observed_providers, ["original-provider", "provider"]);
    assert!(!needs_probe(&u));
    assert_eq!(uncertain(&u).count(), 0);
}

#[test]
fn exact_result_binds_the_original_edit_without_claiming_a_human_acceptance() {
    let mut u = builder(&recorded(), false);
    assert!(needs_probe(&u));
    assert_eq!(u.authored_by, ["builder"]);
    assert_eq!(uncertain(&u).next().unwrap().seat, "reviewer");
    assert!(begin(&mut u, 1, Some("before")));
    assert_eq!(post_dir(&u, 1), Some("pin"));
    let view = serde_json::to_string(&public(&u)).unwrap();
    for hidden in ["provider", "binary", "private-", "probeAttempt", "pending"] {
        assert!(!view.contains(hidden));
    }
    finish(&mut u, 1, Some(&end("edit")));
    finish(&mut u, 1, Some(&end("edit")));
    assert_eq!(u.authored_by, ["builder", "reviewer"]);
    assert_eq!(uncertain(&u).count(), 0);
    let result = public(&u);
    assert!(!result[0].accepted);
    assert_eq!(result[0].matched_attempt, Some(1));
}

#[test]
fn a_partial_or_unreadable_result_is_unresolved_and_never_stamped() {
    for after in [
        None,
        Some(end("partial")),
        Some(PostStepTree {
            tree: None,
            ..end("edit")
        }),
        Some(PostStepTree {
            git_dir: "other".into(),
            ..end("edit")
        }),
    ] {
        let mut u = builder(&recorded(), false);
        assert!(begin(&mut u, 1, Some("before")));
        finish(&mut u, 1, after.as_ref());
        assert_eq!(u.authored_by, ["builder"]);
        assert_eq!(uncertain(&u).next().unwrap().seat, "reviewer");
    }
}

#[test]
fn a_new_attempt_needs_a_fresh_start_on_the_reviewed_tree() {
    let mut u = builder(&recorded(), false);
    begin(&mut u, 1, Some("before"));
    u.last_attempt = Some(2);
    assert_eq!(post_dir(&u, 1), None);
    assert_eq!(post_dir(&u, 2), None);
    for start in [None, Some("unrelated"), Some("edit")] {
        begin(&mut u, 2, start);
        finish(&mut u, 2, Some(&end("edit")));
        assert_eq!(u.authored_by, ["builder"]);
    }
    u.last_attempt = Some(3);
    begin(&mut u, 3, Some("before"));
    finish(&mut u, 2, Some(&end("edit")));
    assert_eq!(u.authored_by, ["builder"]);
    finish(&mut u, 3, Some(&end("edit")));
    assert_eq!(public(&u)[0].matched_attempt, Some(3));
}

#[test]
fn an_unchanged_result_adds_no_maker_and_a_finding_cannot_rearm_a_patch() {
    let mut u = builder(&recorded(), false);
    begin(&mut u, 1, Some("before"));
    finish(&mut u, 1, Some(&end("before")));
    assert_eq!(u.authored_by, ["builder"]);
    assert_eq!(public(&u)[0].unchanged_attempt, Some(1));
    assert_eq!(uncertain(&u).count(), 0);
    let mut pending = builder(&recorded(), false);
    rewind(&mut pending, None);
    assert!(!needs_probe(&pending));
    assert_eq!(uncertain(&pending).count(), 1);
    let mut fresh = reviewer();
    rewind(&mut fresh, None);
    assert!(fresh.review_edits.is_empty());
    assert!(fresh.authored_by.is_empty());
}

#[test]
fn no_stamp_for_a_head_only_or_unpinned_change() {
    let mut u = reviewer();
    let mut head = mutation();
    head.after.tree = head.before.tree.clone();
    head.head_moved = true;
    head.changed.clear();
    let mut unpinned = mutation();
    unpinned.suggestion_ref = None;
    let mut moved = mutation();
    moved.after.git_dir = Some("other".into());
    capture(&mut u, 0, &moved, None, |_, _| unreachable!());
    for m in [head, unpinned] {
        capture(&mut u, 0, &m, None, |_, _| unreachable!());
        assert!(offer(&u, &m, 1, true).is_none());
    }
    assert!(u.review_edits.is_empty());
}

#[test]
fn a_stale_or_conflicting_source_cannot_silently_become_the_current_seat() {
    let mut stale = recorded();
    stale.last_attempt = Some(1);
    let mut conflict = recorded();
    conflict.assigned_cli = Some("other".into());
    capture(&mut conflict, 0, &mutation(), None, |_, _| {
        vec!["other".into()]
    });
    for cursor in [reviewer(), stale, conflict] {
        let u = builder(&cursor, true);
        assert_eq!(u.authored_by, ["builder"]);
        assert!(uncertain(&u).next().unwrap().seat.is_empty());
        assert!(!needs_probe(&builder(&cursor, false)));
    }
}

#[test]
fn different_sources_for_the_same_unresolved_change_do_not_prove_either_maker() {
    let mut u = builder(&recorded(), false);
    let mut other = reviewer();
    other.assigned_cli = Some("other".into());
    other.last_attempt = Some(1);
    capture(
        &mut other,
        1,
        &mutation(),
        None,
        |_, _| vec!["other".into()],
    );
    rewind(&mut u, offer(&other, &mutation(), 2, false));
    u.last_attempt = Some(2);
    assert!(!begin(&mut u, 2, Some("before")));
    finish(&mut u, 2, Some(&end("edit")));
    assert_eq!(u.authored_by, ["builder"]);
    assert_eq!(uncertain(&u).count(), 2);
}

#[test]
fn old_offer_roundtrips_without_an_invented_binding_or_provider() {
    let wire = serde_json::json!({
        "ord": 2, "attempt": 0, "seat": "reviewer",
        "before": "before", "after": "edit", "accepted": false
    });
    let mut u = builder(&recorded(), false);
    u.review_edits = vec![serde_json::from_value(wire.clone()).unwrap()];
    assert_eq!(serde_json::to_value(&public(&u)[0]).unwrap(), wire);
    assert!(!begin(&mut u, 1, Some("before")));
    assert_eq!(uncertain(&u).count(), 1);

    let mut source = reviewer();
    capture(&mut source, 0, &mutation(), None, |_, _| vec!["bin".into()]);
    let target = builder(&source, true);
    assert!(target.providers_unobserved);
    assert_eq!(target.observed_providers, ["original-provider"]);
    assert!(!serde_json::to_string(&public(&target))
        .unwrap()
        .contains("bin"));
}
