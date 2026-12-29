use super::*;
use crate::steering_packs::RunFit;
use wicked_governance::{ConfSeverity, JobStep, RuleType};

fn rule(id: &str, words: &str) -> ConformanceRule {
    ConformanceRule {
        id: id.into(),
        rule_type: RuleType::Pattern,
        statement: words.into(),
        severity: ConfSeverity::Warn,
        ..Default::default()
    }
}

/// The row a review recorded on `rule` as it was then.
fn kept(rule: &ConformanceRule) -> RuleVerdict {
    RuleVerdict {
        rule_id: rule.id.clone(),
        status: RuleStatus::Kept,
        how: RuleHow::Judge,
        rule_key: rule_key(rule),
        evidence_key: Some("change-1".into()),
        ..Default::default()
    }
}

fn job() -> JobFacts {
    JobFacts {
        steps: Some(
            ["build", "review"]
                .iter()
                .enumerate()
                .map(|(i, k)| JobStep {
                    tokens: vec![format!("unit-{}", i + 1), k.to_string()],
                    kind: Some(k.to_string()),
                })
                .collect(),
        ),
        languages: Some(vec!["rust".into()]),
        diff: Some("+fn add() {}".into()),
        ..Default::default()
    }
}

fn at(rules: &[ConformanceRule], rows: &[(u32, &RuleVerdict)]) -> RulesAtDelivery {
    rules_at_delivery(rules, &RunFit::default(), &job(), rows, true)
}

fn one<'a>(r: &'a RulesAtDelivery, id: &str) -> &'a DeliveryRule {
    r.rules
        .iter()
        .find(|x| x.id == id)
        .unwrap_or_else(|| panic!("{id} is listed: {r:?}"))
}

/// The ids that must be checked, in the list's order.
fn due(r: &RulesAtDelivery) -> Vec<&str> {
    r.rules
        .iter()
        .filter(|x| x.needs_check())
        .map(|x| x.id.as_str())
        .collect()
}

/// Through a real rule store: while the job waits for approval one rule is made stricter, one is
/// added, one is retired and one is left alone. Exactly the first two are due; the untouched one is
/// not asked again.
#[test]
fn a_rule_changed_or_added_while_the_job_waits_is_due_and_no_other() {
    let dir = std::env::temp_dir().join(format!("delivery-rules-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("rules.db").to_string_lossy().into_owned();
    let _ = wicked_apps_core::emit::hermetic_test_spool();
    let put = |r: &ConformanceRule| {
        let mut store = wicked_apps_core::open_store(Some(db.as_str())).unwrap();
        wicked_governance::register_rule(&mut store, r).unwrap();
    };
    put(&rule("A", "names are clear"));
    put(&rule("B", "a fix has a test"));
    put(&rule("C", "no new dependency"));
    let reviewed = crate::rule_check::rules_in_force(&db, None).unwrap();
    let rows: Vec<RuleVerdict> = reviewed.iter().map(kept).collect();
    let rows: Vec<(u32, &RuleVerdict)> = rows.iter().map(|r| (2, r)).collect();
    assert!(due(&at(&reviewed, &rows)).is_empty(), "nothing changed");

    put(&rule("B", "a fix has a test that fails without it"));
    put(&rule("D", "every public function is documented"));
    let mut retired = rule("C", "no new dependency");
    retired.retired = true;
    put(&retired);
    let now = crate::rule_check::rules_in_force(&db, None).unwrap();
    let r = at(&now, &rows);
    assert_eq!(due(&r), ["B", "D"]);
    let Standing::Changed(was) = &one(&r, "B").standing else {
        panic!("{r:?}")
    };
    assert_eq!((was.ord, was.status), (2, RuleStatus::Kept));
    assert_ne!(was.rule_key, one(&r, "B").key);
    assert_eq!(one(&r, "D").standing, Standing::New);
    let gone: Vec<&str> = r.gone.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(gone, ["C"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every judged field is part of the identity, one at a time.
#[test]
fn any_edit_that_changes_what_is_judged_makes_the_old_verdict_not_count() {
    let was = rule("A", "names are clear");
    let row = kept(&was);
    type Edit = (&'static str, fn(&mut ConformanceRule));
    let edits: [Edit; 7] = [
        ("words", |r| r.statement.push('!')),
        ("severity", |r| r.severity = ConfSeverity::Critical),
        ("criteria", |r| r.criteria = "no abbreviations".into()),
        ("obligation", |r| {
            r.obligations = vec!["evidence:delivery".into()]
        }),
        ("steps", |r| r.applies_to = vec!["review".into()]),
        ("excluded steps", |r| r.excludes = vec!["unit-9".into()]),
        ("language", |r| r.targets.language = Some("rust".into())),
    ];
    for (what, edit) in edits {
        let mut now = was.clone();
        edit(&mut now);
        let r = at(&[now], &[(2, &row)]);
        assert!(
            matches!(one(&r, "A").standing, Standing::Changed(_)),
            "{what}: {r:?}"
        );
        assert!(one(&r, "A").needs_check(), "{what}");
    }
}

/// The latest gate's row speaks for the rule, wherever it stands in the list; an earlier row on the
/// rule's present words never hides a later one on other words.
#[test]
fn the_latest_row_counts() {
    let (old, now) = (rule("A", "old words"), rule("A", "new words"));
    let (on_old, on_now) = (kept(&old), kept(&now));
    let r = at(std::slice::from_ref(&now), &[(3, &on_now), (2, &on_old)]);
    assert!(matches!(&one(&r, "A").standing, Standing::Same(e) if e.ord == 3));
    let r = at(&[now], &[(3, &on_old), (2, &on_now)]);
    assert!(matches!(&one(&r, "A").standing, Standing::Changed(e) if e.ord == 3));
}

/// Why it applies is said in words; a rule ruled out by a fact is listed with that fact, not dropped.
#[test]
fn each_rule_says_why_it_applies_or_not() {
    let everywhere = rule("A", "names are clear");
    let mut elsewhere = rule("P", "ours only");
    elsewhere.targets.project = Some("other".into());
    let mut here = rule("S", "reviews are signed");
    here.applies_to = vec!["review".into()];
    let r = at(&[everywhere, elsewhere, here], &[]);
    assert_eq!(r.rules.len(), 3);
    assert!(r.rules.iter().all(|x| !x.why.is_empty()), "{r:?}");
    assert_eq!(one(&r, "P").applies, MatchStatus::NotApplicable);
    assert!(one(&r, "P").why[0].contains("project other"), "{r:?}");
    assert_eq!(one(&r, "S").applies, MatchStatus::Applies);
    assert!(
        one(&r, "S").why.iter().any(|w| w.contains("review")),
        "{r:?}"
    );
    assert!(!due(&r).contains(&"P") && due(&r).contains(&"S"));
}

/// A shipped pack rule that does not fit the run is out by that fact, as at review; edited, it is in.
#[test]
fn a_pack_rule_that_does_not_fit_is_out_until_it_is_edited() {
    let shipped = crate::steering_packs::shipped_pack_rules()
        .into_iter()
        .find(|r| r.id == "MCPS-1007")
        .unwrap();
    let fit = RunFit {
        preset: Some(Some("feature".into())),
        builds_mcp_server: Some(false),
    };
    let mut edited = shipped.clone();
    edited.statement.push_str(" Every service, MCP or not.");
    let r = rules_at_delivery(&[shipped], &fit, &job(), &[], true);
    assert_eq!(r.rules[0].applies, MatchStatus::NotApplicable);
    assert!(r.rules[0].why[0].contains("mcp-server"), "{r:?}");
    let r = rules_at_delivery(&[edited], &fit, &job(), &[], true);
    assert_ne!(r.rules[0].applies, MatchStatus::NotApplicable, "{r:?}");
}

/// A rule on the pull request is always due at the deliver step, a deferral being no verdict; with no
/// deliver step it does not apply.
#[test]
fn a_rule_on_the_pull_request_is_always_due_where_there_is_one() {
    let mut pr = rule("A", "names the issue it closes");
    pr.obligations = vec!["evidence:delivery".into()];
    let mut row = kept(&pr);
    row.status = RuleStatus::Deferred;
    row.how = RuleHow::Fact;
    row.evidence_key = None;
    let r = at(&[pr.clone()], &[(2, &row)]);
    assert_eq!(one(&r, "A").judged_on, JudgedOn::PullRequestText);
    assert_eq!(due(&r), ["A"]);
    let r = rules_at_delivery(&[pr], &RunFit::default(), &job(), &[(2, &row)], false);
    assert_eq!(one(&r, "A").applies, MatchStatus::NotApplicable);
    assert!(due(&r).is_empty());
}

/// What the caller must still compare is handed on: the status and evidence of a same-rule verdict,
/// and that a fact has none. A row recorded with no rule content is no verdict on the rule.
#[test]
fn the_earlier_verdict_is_handed_on_as_recorded() {
    let a = rule("A", "names are clear");
    let mut row = kept(&a);
    row.status = RuleStatus::Unchecked;
    let r = at(std::slice::from_ref(&a), &[(2, &row)]);
    let Standing::Same(e) = &one(&r, "A").standing else {
        panic!("{r:?}")
    };
    assert_eq!(e.status, RuleStatus::Unchecked);
    assert_eq!(e.evidence_key.as_deref(), Some("change-1"));
    assert!(!e.by_fact);
    row.how = RuleHow::Fact;
    row.evidence_key = None;
    let r = at(std::slice::from_ref(&a), &[(2, &row)]);
    assert!(matches!(&one(&r, "A").standing, Standing::Same(e) if e.by_fact));
    row.rule_key.clear();
    let r = at(&[a], &[(2, &row)]);
    assert_eq!(one(&r, "A").standing, Standing::New);
    assert!(one(&r, "A").needs_check());
}

/// The review ruled a rule out by a fact (no Python in the change); a Python file came in before
/// delivery. Nobody ever decided on it, so it is due. A judge's own "does not apply" stays decided.
#[test]
fn a_rule_ruled_out_by_a_fact_then_and_applying_now_is_due() {
    let mut python = rule("A", "names are clear");
    python.targets.language = Some("python".into());
    let mut row = kept(&python);
    row.status = RuleStatus::NotApplicable;
    row.how = RuleHow::Fact;
    row.evidence_key = None;
    let mut now = job();
    assert!(due(&at(std::slice::from_ref(&python), &[(2, &row)])).is_empty());
    now.languages = Some(vec!["rust".into(), "python".into()]);
    let ask = |row: &RuleVerdict| {
        let r = rules_at_delivery(
            std::slice::from_ref(&python),
            &RunFit::default(),
            &now,
            &[(2, row)],
            true,
        );
        one(&r, "A").needs_check()
    };
    assert!(ask(&row));
    row.how = RuleHow::Judge;
    row.evidence_key = Some("change-1".into());
    assert!(!ask(&row));
    for open in [RuleStatus::Unchecked, RuleStatus::Disputed] {
        row.status = open;
        assert!(ask(&row), "{open:?}");
    }
}
