use super::*;

fn session(files: &[&std::path::Path], root: &std::path::Path) -> AgentSession {
    let mut s = crate::actor::sessions_detail_fold_tests::session("s");
    s.team_plan = Some(crate::plan_gate::TeamPlanState {
        preset: Some("interactive-edit".into()),
        deliverables: files
            .iter()
            .map(|f| f.to_string_lossy().into_owned())
            .collect(),
        ..Default::default()
    });
    s.extra_write_roots = vec![root.to_string_lossy().into_owned()];
    s
}

#[test]
fn only_the_launchs_own_files_are_the_document() {
    let dir = std::env::temp_dir().join(format!("wicked-59b-files-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let root = dir.join("run");
    std::fs::create_dir_all(&root).unwrap();
    let (a, b) = (root.join("fragment-1.html"), root.join("fragment-2.html"));
    let outside = dir.join("other.html");
    for f in [&a, &b, &outside] {
        std::fs::write(f, f.to_string_lossy().as_bytes()).unwrap();
    }
    // Every declared file, in order.
    let s = session(&[&a, &b], &root);
    let parts = declared(&s).unwrap().unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[1].0, b.to_string_lossy());
    // One outside the root, one missing or one relative: the whole set is unreadable.
    for bad in [
        outside.as_path(),
        &root.join("missing.html"),
        std::path::Path::new("fragment-1.html"),
    ] {
        assert!(declared(&session(&[&a, bad], &root)).unwrap().is_err());
    }
    #[cfg(unix)]
    {
        let link = root.join("link.html");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        assert!(declared(&session(&[&link], &root)).unwrap().is_err());
    }
    // Not a document run: another preset, a repository, nothing declared.
    let mut other = s.clone();
    other.team_plan.as_mut().unwrap().preset = Some("docs".into());
    assert!(declared(&other).is_none());
    let mut other = s.clone();
    other.workdir = Some("/tmp".into());
    assert!(declared(&other).is_none());
    assert!(declared(&session(&[], &root)).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_last_review_after_the_last_writer_is_the_one_asked() {
    let unit = |ord: u32, role: PhaseRole| {
        let mut u = WorkUnit::pending(format!("s:{ord}"), "s", ord, "step");
        u.role = role;
        u.status = crate::domain::UnitStatus::Done;
        u
    };
    let (w, r1, r2) = (
        unit(1, PhaseRole::Creator),
        unit(2, PhaseRole::Evaluator),
        unit(3, PhaseRole::Evaluator),
    );
    let all = [w.clone(), r1.clone(), r2.clone()];
    assert!(reviews_the_document(&all, &r2) && !reviews_the_document(&all, &r1));
    assert!(!reviews_the_document(&all, &w));
    // A writer after it, or one that has not finished: not the document's review.
    let later = [r1.clone(), unit(4, PhaseRole::Creator)];
    assert!(!reviews_the_document(&later, &r1));
    let mut open = w;
    open.status = crate::domain::UnitStatus::Pending;
    assert!(!reviews_the_document(&[open, r1.clone()], &r1));
    assert!(!reviews_the_document(std::slice::from_ref(&r1), &r1));
}
