use super::*;
use crate::domain::{StageKind, UnitDenial, UnitStatus};
use crate::workflow::{StepInput, StepOutput, StepStatus, UnitEvidence};
use crate::worktree_guard::{self, WorktreeSnapshot};

const BODY: &str =
    "// Calculate net fare for each destination\nexport const netFare = grossFare - discount;\n";
const LINE: &str = "// Calculate net fare for each destination\n";

fn reviewer(before: &WorktreeSnapshot, raw: &str) -> WorkUnit {
    let mut u = WorkUnit::pending("job:check", "job", 2, "check");
    u.assigned_cli = Some("source".into());
    u.assigned_invocation = Some("source --review".into());
    u.stage = StageKind::Review;
    u.role = PhaseRole::Evaluator;
    u.status = UnitStatus::Rejected;
    u.last_attempt = Some(0);
    u.worktree_baseline = Some(before.clone());
    u.assurance = Some(crate::assurance::AssuranceReceipt {
        attempt: 0,
        executing_seat: u.assigned_cli.clone(),
        ..Default::default()
    });
    let v = crate::validator::parse_evaluator_verdict(raw);
    assert!(!v.pass);
    u.denial_reason = Some(v.denial_reason());
    u.denial = Some(UnitDenial::new("evaluator_verdict", v.denial_reason()));
    let evidence = UnitEvidence {
        observed_providers: Some(vec!["observed".into()]),
        worktree_guard: Some(WorktreeGuardOutcome::Clean {
            before: before.clone(),
            after: before.clone(),
        }),
        ..Default::default()
    };
    capture(&mut u, true, Some(&v), raw, &evidence);
    assert!(super::super::public(&u).is_empty());
    u
}

fn prepare(c: &WorkUnit, note: &str) -> WorkUnit {
    let mut u = WorkUnit::pending("job:build", "job", 1, "build");
    u.stage = StageKind::Build;
    u.role = PhaseRole::Creator;
    u.executes_code = true;
    u.assigned_cli = Some("builder".into());
    u.authored_by = vec!["previous".into(), "builder".into()];
    u.worktree_baseline = c.worktree_baseline.clone();
    let text = format!("{}\n{note}", c.denial_reason.as_ref().unwrap());
    let offer = offer(c, &u, 1, &text).expect("review handoff");
    super::super::rewind(&mut u, Some(offer));
    u.last_attempt = Some(1);
    u.rework_of = Some(2);
    u.rework_amendment = Some(text);
    assert!(super::super::begin(
        &mut u,
        1,
        Some(&c.worktree_baseline.as_ref().unwrap().tree)
    ));
    serde_json::from_str(&serde_json::to_string(&u).unwrap()).unwrap()
}

fn snapshot() -> WorktreeSnapshot {
    WorktreeSnapshot {
        head: "h".into(),
        head_ref: None,
        tree: "before".into(),
        taken_at_ms: 0,
        git_dir: Some("pinned".into()),
    }
}

#[test]
fn a_capped_review_retains_the_actual_adjacent_lines_even_after_a_duplicate_and_crlf() {
    for sep in ["\n", "\r\n"] {
        let raw = format!(
            "{LINE}{}{BODY}VERDICT: FAIL",
            "Explanatory details\n".repeat(300)
        )
        .replace('\n', sep);
        let c = reviewer(&snapshot(), &raw);
        let e = &c.review_edits[0];
        let t = e.returned.as_ref().unwrap();
        let text = c.denial_reason.as_deref().unwrap();
        let shown = handed(text, t, 1).unwrap();
        assert!(shown.iter().any(|s| s.contains(BODY)));
        assert!(shown.iter().all(|s| !s.contains("not shown here")));
        let x = Sources {
            shown,
            outside: [""; 3],
        };
        assert_eq!(
            x.overlap("", &format!("{BODY}// later\n")),
            Some(ReviewOverlap::Partial)
        );
    }
}

#[test]
fn the_whole_file_still_requires_novel_material() {
    let indented = BODY.lines().map(|l| format!("  {l}\n")).collect::<String>();
    let imports = "import foo from 'very-long-name';\nimport bar from 'some-package';\n";
    let mut x = Sources {
        shown: vec![&indented, imports],
        outside: [""; 3],
    };
    assert_eq!(x.overlap(BODY, &indented), None);
    assert_eq!(x.overlap("", imports), None);
    x.outside[0] = BODY;
    assert_eq!(x.overlap("", &indented), None);
}

#[test]
fn a_cut_instruction_or_a_human_note_cannot_supply_the_reviewers_bytes() {
    let raw = format!(
        "{BODY}{}\nVERDICT: FAIL",
        "Details on further testing\n".repeat(400)
    );
    let v = crate::validator::parse_evaluator_verdict(&raw);
    assert!(v.findings_trimmed && !v.findings.contains(BODY));
    let shown = v
        .finding_spans
        .into_iter()
        .map(|(a, b)| &v.findings[a..b])
        .collect();
    let cut = Sources {
        shown,
        outside: [""; 3],
    };
    assert_eq!(cut.overlap("", BODY), None);
    let note = Sources {
        shown: vec![BODY],
        outside: [BODY, "", ""],
    };
    assert_eq!(note.overlap("", BODY), None);
    let imports = "import { strict as assert } from 'node:assert';\n";
    let boilerplate = Sources {
        shown: vec![imports],
        outside: [""; 3],
    };
    assert_eq!(
        boilerplate.overlap("", &format!("{imports}unrelated result\n")),
        None
    );
    let finding = Sources {
        shown: vec!["Discount is not subtracted twice."],
        outside: [""; 3],
    };
    assert_eq!(finding.overlap("", BODY), None);
}

#[test]
fn guard_and_quoted_line_remain_visible_but_only_contiguous_novel_blocks_disqualify() {
    use ReviewOverlap::*;
    let guard = "if (invoices.length === 0) {";
    let calc = "    const balanceDue = calculateBalance(invoices);";
    let source = format!("Please keep '{guard}' in mind\n{guard}\n{calc}\n}}\n");
    let quoted = format!("See '{guard}' when empty");
    for sample in [&quoted, &source] {
        let x = Sources {
            shown: vec![sample],
            outside: [""; 3],
        };
        assert_eq!(
            x.overlap("", &format!("{guard}\n    return 0;\n}}\n")),
            Some(IsolatedLines(1))
        );
    }
    let x = Sources {
        shown: vec![&source],
        outside: [""; 3],
    };
    assert_eq!(
        x.overlap("", &format!("{guard}\n{calc}\n// more\n")),
        Some(Partial)
    );
    assert_eq!(
        x.overlap(guard, &format!("{guard}\n{calc}\n// more\n")),
        Some(IsolatedLines(1))
    );
    for marker in ["", "> "] {
        let example = format!("{marker}{guard}\n{marker}{calc}\n");
        let example = Sources {
            shown: vec![&example],
            outside: [""; 3],
        };
        assert_eq!(
            example.overlap("", &format!("  {guard}\n  {calc}\n// more\n")),
            Some(Partial)
        );
    }
    for content in [
        format!("{guard}\n// gap\n{calc}\n"),
        format!("{calc}\n{guard}\n"),
        format!("{guard}\n{guard}\n"),
    ] {
        assert_eq!(x.overlap("", &content), Some(IsolatedLines(2)));
    }
}

#[test]
fn punctuation_tokens_and_preexisting_lines_do_not_establish_a_transfer() {
    let shown = Sources {
        shown: vec![BODY, "{}\nreturn true;\n// ---------------------\n"],
        outside: [""; 3],
    };
    for line in [
        "{}\n",
        "return true;\n",
        "// ---------------------\n",
        "netFare",
    ] {
        assert_eq!(shown.overlap("", line), None);
    }
    assert_eq!(shown.overlap(BODY, BODY), None);
    assert_eq!(
        shown.overlap(LINE, &format!("{LINE}a different calculation\n")),
        None
    );
}

#[test]
fn only_the_scoped_successful_builder_attempt_can_confirm_a_return() {
    let c = reviewer(&snapshot(), &format!("{BODY}VERDICT: FAIL"));
    let u = prepare(&c, "try again");
    let t = u.review_edits[0].returned.as_ref().unwrap();
    let envelope = u.rework_amendment.as_deref().unwrap();
    let clipped = handed(
        envelope,
        t,
        crate::execute_wrapped::PRIOR_CONTEXT_BUDGET / 16,
    )
    .unwrap();
    assert!(clipped.iter().all(|s| !s.contains(BODY)));
    assert!(handed(envelope, t, 1)
        .unwrap()
        .iter()
        .any(|s| s.contains(BODY)));
    let mut post = PostStepTree {
        git_dir: "pinned".into(),
        tree: Some("after".into()),
        returned: None,
    };
    let key = binding(&u, 0, 1, &post).unwrap();
    let whole = ReviewOverlap::WholeFile;
    post.returned = Some((super::super::super::digest(&(key, whole)).unwrap(), whole));
    for scenario in 0..8 {
        let mut b = u.clone();
        let mut result = post.clone();
        match scenario {
            0 => b.session_id = "elsewhere".into(),
            1 => b.plan_rev = Some(2),
            2 => b.last_attempt = Some(2),
            3 => b.rework_amendment = Some(BODY.into()),
            4 => result.git_dir = "other".into(),
            5 => result.tree = Some("changed".into()),
            6 => result.returned = None,
            _ => b.rework_of = Some(99),
        }
        super::super::finish(&mut b, 1, Some(&result));
        assert_eq!(b.authored_by, ["previous", "builder"]);
        assert_eq!(super::super::uncertain(&b).count(), 1);
    }
    let mut next = u.clone();
    next.last_attempt = Some(2);
    super::super::begin(&mut next, 2, Some("before"));
    assert!(binding(&next, 0, 2, &post).is_none());
}

#[test]
fn worker_compares_only_forwarded_novel_blobs_and_keeps_the_original_source() {
    let wt = worktree_guard::tests::creator_worktree("reviewer-transfer");
    let base = wt.parent().unwrap();
    let repo = base.join("repo");
    std::fs::write(
        wt.join("src/c.ts"),
        "export const previousValue = 40 + 2;\n",
    )
    .unwrap();
    let before = worktree_guard::snapshot(&wt, &repo).unwrap();
    let mut c=reviewer(&before,&format!("Alternative A: {BODY}Alternative B: export const previousValue = 40 + 2;\nVERDICT: FAIL"));
    c.assigned_cli = Some("replacement".into());
    c.assigned_invocation = None;
    let process = |body: &str, note: &str| {
        std::fs::write(wt.join("src/a.ts"), body).unwrap();
        let mut u = prepare(&c, note);
        let input = StepInput {
            run_id: "job".into(),
            unit_ix: 0,
            attempt: 1,
            unit: u.clone(),
            workflow_id: "test".into(),
            entity_mode: crate::scope::EntityMode::Shared,
            workdir: Some(wt.clone()),
            base_commit: None,
            governance: None,
            prior_outputs: vec![crate::workflow::PriorUnitOutput {
                label: "[review — unit 2 — requested changes]".into(),
                output: u.rework_amendment.clone().unwrap(),
            }],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 1,
            required_skills: vec![],
        };
        let output = StepOutput {
            run_id: "job".into(),
            unit_ix: 0,
            attempt: 1,
            output: "done".into(),
            status: StepStatus::Ok,
            usage: None,
            files: vec![],
            tools: vec![],
            governed: false,
        };
        let (_, post) = crate::actor::post_step_reads(&input, &output);
        super::super::finish(&mut u, 1, post.as_ref());
        u.rework_of = None;
        u.status = UnitStatus::Done;
        u
    };
    let exact = process(BODY, "please revise");
    assert_eq!(exact.authored_by, ["previous", "builder", "source"]);
    assert!(!exact.review_edits[0].accepted);
    assert_eq!(
        exact.review_edits[0].overlap,
        Some(ReviewOverlap::WholeFile)
    );
    assert_eq!(exact.review_edits[0].matched_attempt, Some(1));
    let db = wicked_apps_core::open_store(Some(":memory:")).unwrap();
    assert!(crate::assurance::bom::authors(&db, &exact).is_empty());
    let wire = serde_json::to_string(&super::super::public(&exact)).unwrap();
    for private in [
        "netFare", "src/a.ts", "observed", "--review", "returned", "spans",
    ] {
        assert!(!wire.contains(private));
    }
    let mut line = process(
        &format!("{LINE}export const anotherResult = 4;\n"),
        "try again",
    );
    assert_eq!(
        line.review_edits[0].overlap,
        Some(ReviewOverlap::IsolatedLines(1))
    );
    assert!(crate::pipeline::reviewer_conflict(
        &[line.clone(), c.clone()],
        &c,
        "source",
        Some(&[])
    )
    .is_none());
    line.review_edits[0].overlap = Some(ReviewOverlap::IsolatedLines(2));
    assert_eq!(super::super::uncertain(&line).count(), 1);
    let partial = process(
        &format!("{BODY}export const anotherResult = 4;\n"),
        "try again",
    );
    assert_eq!(partial.authored_by, ["previous", "builder"]);
    assert_eq!(
        partial.review_edits[0].overlap,
        Some(ReviewOverlap::Partial)
    );
    let units = [partial, c.clone()];
    assert!(crate::pipeline::reviewer_conflict(&units, &c, "source", Some(&[])).is_some());
    assert!(crate::pipeline::reviewer_conflict(&units, &c, "third", Some(&[])).is_none());
    for (body, note) in [
        (BODY, BODY),
        ("export const previousValue = 40 + 2;\n", ""),
        ("export const newFormula = 9;\n", ""),
    ] {
        let other = process(body, note);
        assert_eq!(other.authored_by, ["previous", "builder"]);
        assert_eq!(
            other.review_edits[0].overlap,
            Some(ReviewOverlap::NoOverlap)
        );
        assert!(super::super::uncertain(&other).next().is_none());
        let mut stale = other;
        stale.review_edits[0].after = "other".into();
        assert_eq!(super::super::uncertain(&stale).count(), 1);
    }
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn a_parked_handoff_without_an_observation_uses_only_the_original_receipt() {
    let mut c = reviewer(&snapshot(), &format!("{BODY}VERDICT: FAIL"));
    c.review_edits.clear();
    c.assigned_cli = Some("reassigned".into());
    let mut u = WorkUnit::pending("job:build", "job", 1, "build");
    u.role = PhaseRole::Creator;
    u.executes_code = true;
    let text = format!("{}\nPlease change this", c.denial_reason.as_ref().unwrap());
    assert!(offer(&c, &u, 1, "only the person's note").is_none());
    let e = offer(&c, &u, 1, &text).unwrap();
    assert_eq!(e.seat, "source");
    assert_eq!(e.overlap, Some(ReviewOverlap::Unresolved));
    u.review_edits.push(e);
    assert_eq!(super::super::uncertain(&u).count(), 1);
    c.last_attempt = Some(1);
    assert!(offer(&c, &u, 1, &text).unwrap().seat.is_empty());
    c.denial.as_mut().unwrap().source = "other".into();
    assert!(offer(&c, &u, 1, &text).is_none());
}

#[test]
fn missing_or_swapped_return_measurement_keeps_only_that_source_unresolved() {
    let c = reviewer(&snapshot(), &format!("{BODY}VERDICT: FAIL"));
    let u = prepare(&c, "try again");
    let mut post = PostStepTree {
        git_dir: "pinned".into(),
        tree: Some("after".into()),
        returned: None,
    };
    let key = binding(&u, 0, 1, &post).unwrap();
    let sealed = super::super::super::digest(&(key, ReviewOverlap::Partial)).unwrap();
    for k in 0..5 {
        let mut b = u.clone();
        post.returned = Some((sealed.clone(), ReviewOverlap::NoOverlap));
        match k {
            0 => post.returned = None,
            1 => b.rework_amendment = None,
            2 => b.worktree_baseline = None,
            3 => b.assigned_cli = Some("different".into()),
            _ => {} // stale outcome paired with a partial observation
        }
        super::super::finish(&mut b, 1, Some(&post));
        assert_eq!(b.authored_by, ["previous", "builder"]);
        let units = [b, c.clone()];
        assert!(crate::pipeline::reviewer_conflict(&units, &c, "source", Some(&[])).is_some());
        assert!(crate::pipeline::reviewer_conflict(&units, &c, "third", Some(&[])).is_none());
    }
}
