//! core#1965: the rules deferred to the deliver step, through the REAL engine on a repository
//! (`Core::launch_run` -> build -> review -> the deliver command -> its rule check -> the fold ->
//! the gate). With one signed-in helper and consent, the rule check at delivery stands in as the
//! review's does: labelled, recorded, and a missing, failed or broken check never passes. With a
//! second helper that did not write the work, that one judges and nothing stands in.
//!
//! Nothing stubbed but the seats and the delivery (a shell script that hands back the pull request
//! text, as crew's does). POSIX only for that script.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wicked_core::{
    Core, CoreEvent, HumanConfirm, HumanDecision, LaunchSpec, LaunchStandIn, RepoSpec,
    StandInConsent, StepInput, StepOutput, StepRunner, StepStatus,
};
use wicked_council::types::{Category, Confidence, Dispatcher, InputMode, Vote};
use wicked_council::{AgenticCli, CouncilTask};

const RULE: &str = "learn-linked-issue";
const PR_TEXT: &str = "Divide the percentage by 100. Fixes 17";

/// Pre-main: arm the hermetic emit spool (core#311). SAFETY (`ctor(unsafe)`): runs before `main`
/// on one thread and only sets process env vars via the std API.
#[ctor::ctor(unsafe)]
fn arm_hermetic_emit_spool() {
    wicked_apps_core::emit::hermetic_test_spool();
    std::env::set_var("WICKED_JUDGE_FALLBACK", "off");
    // The fixture repository has no checks of its own; the run must not depend on this host's OS
    // sandbox (disclosed on every report).
    std::env::set_var("WICKED_REPO_CHECKS_UNSANDBOXED", "1");
    let home = std::env::temp_dir().join(format!(
        "wicked-core-standin-delivery-home-{}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(home.join(".config/wicked-council"));
    std::fs::write(
        home.join(".config/wicked-council/clis.toml"),
        "[[cli]]\nkey = \"pal\"\ndisplay_name = \"Pal\"\nbinary = \"pal-bin\"\nheadless_invocation = \"pal-bin -p {PROMPT}\"\n",
    )
    .unwrap();
    std::env::set_var("HOME", &home);
}

struct NoBallots;
impl Dispatcher for NoBallots {
    fn dispatch(&self, _c: &AgenticCli, _: &CouncilTask) -> Option<Vote> {
        None
    }
}

/// The fix writes the fix, the review passes it. A rule judge
/// answers N/A to every rule at review; on the pull request's text it answers `answer` (`KEPT`, `BROKEN`, or `out`
/// = refuses as a signed-out seat does). Records every rule-judge call as (seat, prompt).
struct Seat {
    answer: Arc<Mutex<&'static str>>,
    asked: Arc<Mutex<Vec<(String, String)>>>,
}
impl StepRunner for Seat {
    fn run_unit(&self, input: &StepInput) -> StepOutput {
        let seat = input.unit.assigned_cli.clone().unwrap_or_default();
        let prompt = &input.unit.description;
        let output = if let Some((_, rest)) = prompt.split_once("BEGIN VERDICTS ") {
            self.asked.lock().unwrap().push((seat, prompt.to_string()));
            let nonce = rest.split('`').next().unwrap();
            if prompt.contains("NEWRULE") {
                return done(input,&format!("BEGIN VERDICTS {nonce}\nRULE NEWRULE: BROKEN — src/app.ts:1 has no issue number\nEND VERDICTS {nonce}"));
            }
            let body = match *self.answer.lock().unwrap() {
                _ if !prompt.contains(PR_TEXT) => {
                    return done(input, &wicked_core::stub_rule_verdicts(prompt).unwrap())
                }
                "out" => return done(input, "Not logged in · Please run /login"),
                v => format!("RULE {RULE}: {v} — \"{PR_TEXT}\"\n"),
            };
            format!("BEGIN VERDICTS {nonce}\n{body}END VERDICTS {nonce}")
        } else if input.unit.session_id == "validator" {
            "PASS\nthe fix divides the percentage by 100\nPASS".to_string()
        } else {
            if let (Some(wd), Some("fix")) = (&input.workdir, input.unit.phase_id()) {
                let result = if input.unit.rework_of == Some(3) {
                    "fixed again\n"
                } else {
                    "fixed\n"
                };
                std::fs::write(wd.join("src/app.ts"), result).unwrap();
            }
            "checked\nVERDICT: PASS".to_string()
        };
        done(input, &output)
    }
}

fn done(input: &StepInput, output: &str) -> StepOutput {
    StepOutput {
        run_id: input.run_id.clone(),
        unit_ix: input.unit_ix,
        attempt: input.attempt,
        output: output.into(),
        status: StepStatus::Ok,
        usage: None,
        files: Vec::new(),
        tools: Vec::new(),
        governed: false,
    }
}

fn cli(key: &str) -> AgenticCli {
    AgenticCli {
        key: key.into(),
        display_name: "Claude Code".into(),
        binary: "unused".into(),
        headless_invocation: format!("{key}-bin -p {{PROMPT}}"),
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

fn git(repo: &Path, args: &[&str]) {
    // spawn-audit: test-only — a git fixture building the layout under test.
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

fn tmp_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "wicked-core-standin-delivery-{name}-{}",
        std::process::id()
    ))
}

fn tmp(name: &str) -> PathBuf {
    let d = tmp_path(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn make_repo(name: &str) -> PathBuf {
    let repo = tmp(name);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "t@example.invalid"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    git(&repo, &["config", "core.autocrlf", "false"]);
    std::fs::write(repo.join("README.md"), "tiny tip\n").unwrap();
    std::fs::write(repo.join("src/app.ts"), "buggy\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "init"]);
    repo
}

fn consent() -> StandInConsent {
    StandInConsent {
        scope: "job".into(),
        by: "operator".into(),
        at: 1,
        via: "launch".into(),
    }
}

fn spec(sid: &str, repo_ref: &str, def: &str, consent: Option<StandInConsent>) -> LaunchSpec {
    LaunchSpec {
        scope: None,
        base_ref: None,
        project_id: None,
        problem: "perPerson(120, 20, 3) returns 840 instead of 48: fix it".into(),
        clis: vec![cli("claude")],
        entity_mode: wicked_core::EntityMode::Shared,
        session_id: sid.into(),
        human_confirm: HumanConfirm::None,
        auto_deliver: false,
        repo_ref: Some(repo_ref.to_string()),
        workflow: Some(def.into()),
        extra_write_roots: Vec::new(),
        extra_read_roots: Vec::new(),
        optional_read_roots: Vec::new(),
        project_graph: None,
        plan: None,
        deliver_step: None,
        exclude_seats: Vec::new(),
        evidence_root: None,
        primary: None,
        reduced_assurance: false,
        helper_gate_seats: Vec::new(),
        rigor_profile: None,
        stand_in: LaunchStandIn {
            pause_on_reviewer_quota: false,
            review_routing: None,
            review_models: Default::default(),
            aware: true,
            parties: Vec::new(),
            consent,
        },
        power: false,
        voice: None,
        deliverables: Vec::new(),
        qe_acceptance: Default::default(),
    }
}

fn collect_until(
    events: &std::sync::mpsc::Receiver<CoreEvent>,
    until: impl Fn(&CoreEvent) -> bool,
) -> Vec<CoreEvent> {
    let mut out = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(120);
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        match events.recv_timeout(remaining.min(Duration::from_millis(200))) {
            Ok(ev) => {
                let done = until(&ev);
                out.push(ev);
                if done {
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
        }
    }
    out
}

fn ends(sid: &str) -> impl Fn(&CoreEvent) -> bool + '_ {
    move |e| {
        matches!(e, CoreEvent::SessionCompleted { session } if session == sid)
            || matches!(e, CoreEvent::SessionFailed { session, .. } if session == sid)
            || matches!(e, CoreEvent::AwaitingHuman { session, .. } if session == sid)
    }
}

fn escalations(evs: &[CoreEvent], sid: &str) -> Vec<(String, String)> {
    evs.iter()
        .filter_map(|e| match e {
            CoreEvent::GateEscalated {
                session,
                condition,
                verdict_summary,
                ..
            } if session == sid => Some((condition.clone(), verdict_summary.clone())),
            _ => None,
        })
        .collect()
}

struct Rig {
    core: Core,
    repo_ref: String,
    answer: Arc<Mutex<&'static str>>,
    asked: Arc<Mutex<Vec<(String, String)>>>,
    deliveries: PathBuf,
    dirs: Vec<PathBuf>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        for d in &self.dirs {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

impl Rig {
    /// The seats asked to judge the pull request's text, in order.
    fn delivery_judges(&self) -> Vec<String> {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, p)| p.contains(PR_TEXT))
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// How often the deliver command ran.
    fn deliveries(&self) -> usize {
        std::fs::read_to_string(&self.deliveries)
            .map(|t| t.lines().count())
            .unwrap_or(0)
    }
}

/// A store whose one rule is checked on the pull request, a repository, and the workflow
/// `fix` (creator) -> `review` (evaluator) -> `deliver` (a Tool that hands back [`PR_TEXT`]).
fn rig(name: &str, answer: &'static str) -> Rig {
    let repo = make_repo(&format!("{name}-repo"));
    let db = tmp(&format!("{name}-db"));
    let path = db.join("estate.db").to_str().unwrap().to_string();
    {
        let mut store = wicked_apps_core::open_store(Some(path.as_str())).unwrap();
        wicked_governance::register_rule(
            &mut store,
            &wicked_governance::ConformanceRule {
                id: RULE.into(),
                rule_type: wicked_governance::RuleType::Pattern,
                statement: "The pull request names the issue it closes.".into(),
                severity: wicked_governance::ConfSeverity::Warn,
                obligations: vec!["evidence:delivery".into()],
                ..Default::default()
            },
        )
        .unwrap();
    }
    let answer = Arc::new(Mutex::new(answer));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let core = Core::spawn_with_engine(
        path,
        Arc::new(NoBallots),
        Arc::new(Seat {
            answer: answer.clone(),
            asked: asked.clone(),
        }),
    );
    let deliveries = db.join("deliveries");
    let script = format!(
        "echo ran >> '{}'; [ -z \"${{WICKED_DELIVER_TEXT_OUT:-}}\" ] || echo '{PR_TEXT}' > \
         \"$WICKED_DELIVER_TEXT_OUT\"; echo https://github.com/o/r/pull/7",
        deliveries.display()
    );
    core.register_workflow(
        serde_json::json!({ "id": format!("{name}-def"), "phases": [
            { "id": "fix", "kind": "build", "gate_type": "execution", "gate": "auto",
              "role": "creator", "executor": { "type": "agent" } },
            { "id": "review", "kind": "review", "gate_type": "value", "gate": "auto",
              "role": "evaluator", "depends_on": ["fix"], "executor": { "type": "agent" } },
            { "id": "deliver", "kind": "build", "gate_type": "value", "gate": "auto",
              "role": "neutral", "depends_on": ["review"],
              "executor": { "type": "tool", "cmd": ["bash", "-c", script] } }
        ]})
        .to_string(),
    )
    .expect("the def registers");
    let entry = core
        .register_repo(RepoSpec {
            name: format!("{name}-tip"),
            root_path: repo.to_str().unwrap().into(),
            registered_at: 1,
            git_url: None,
            repo_key: None,
        })
        .expect("register");
    Rig {
        core,
        repo_ref: entry.id,
        answer,
        asked,
        deliveries,
        dirs: vec![repo, db],
    }
}

/// Launch on `clis` and collect to the end or the first gate.
fn launch(rig: &Rig, sid: &str, def: &str, clis: &[&str]) -> Vec<CoreEvent> {
    let ev = rig.core.subscribe();
    let mut s = spec(sid, &rig.repo_ref, def, Some(consent()));
    s.clis = clis.iter().map(|k| cli(k)).collect();
    s.auto_deliver = true;
    rig.core.launch_run(s).expect("an aware launch is admitted");
    let mut events = collect_until(&ev, ends(sid));
    if clis.len() == 1 {
        assert!(
            events.iter().any(
                |event| matches!(event, CoreEvent::AwaitingHuman { session, gate_kind, .. }
            if session == sid && gate_kind == "deliver")
            ),
            "One seat must ask before delivery: {events:?}"
        );
        assert_eq!(rig.deliveries(), 0);
        events.extend(answer(
            rig,
            sid,
            HumanDecision::Approve {
                amend: None,
                amend_scope: Default::default(),
            },
        ));
    }
    events
}

/// Answer the open gate as the person `ana`, and collect to the end or the next gate.
fn answer(rig: &Rig, sid: &str, decision: HumanDecision) -> Vec<CoreEvent> {
    let ev = rig.core.subscribe();
    // `ana` is a person: the caller vouches for it.
    rig.core
        .confirm_gate_by(sid, decision, Some("ana".into()), None, true)
        .expect("the gate takes the answer");
    collect_until(&ev, ends(sid))
}

fn completed(evs: &[CoreEvent], sid: &str) -> bool {
    evs.iter()
        .any(|e| matches!(e, CoreEvent::SessionCompleted { session } if session == sid))
}

/// The deliver gate's receipt (`gateEvaluated.assurance` on ord 3) as JSON, the last one.
fn deliver_receipt(evs: &[CoreEvent], sid: &str) -> serde_json::Value {
    evs.iter()
        .filter_map(|e| match e {
            CoreEvent::GateEvaluated {
                session,
                ord,
                assurance,
                ..
            } if session == sid && *ord == 3 => Some(serde_json::to_value(assurance).unwrap()),
            _ => None,
        })
        .next_back()
        .unwrap_or_else(|| panic!("the delivery's gateEvaluated: {evs:?}"))
}

/// One helper, consent: the rule deferred at review is judged at delivery by a stand-in on that
/// helper, against the published text; the run ends, and its receipt and record say who judged.
/// Red before: held `rules_unchecked`, "no signed-in judge seat distinct from the work's creators".
// A receipt can also contain the applicable repository checks. The
// delivery rule has its own durable id, independent of row order.
fn delivery_rule(r: &serde_json::Value) -> &serde_json::Value {
    let mut matches = r["rules"]
        .as_array()
        .expect("rule rows")
        .iter()
        .filter(|v| v["ruleId"] == RULE);
    let row = matches.next().expect("delivery rule result");
    assert!(matches.next().is_none(), "one result per delivery rule");
    row
}

#[test]
fn before_delivery_a_newly_applicable_rule_is_asked_before_the_command() {
    let rig = rig("tight", "KEPT");
    let sid = "standin-delivery-tight";
    let mut job = spec(sid, &rig.repo_ref, "tight-def", Some(consent()));
    job.clis = vec![cli("claude")];
    job.auto_deliver = true;
    let ev = rig.core.subscribe();
    rig.core.launch_run(job).unwrap();
    let events = collect_until(&ev, ends(sid));
    assert!(
        events.iter().any(
            |e| matches!(e,CoreEvent::AwaitingHuman {session,gate_kind,..}
                if session==sid && gate_kind=="deliver")
        ),
        "{events:?}"
    );
    let asked = || {
        rig.asked
            .lock()
            .unwrap()
            .iter()
            .any(|(_, p)| p.contains("NEWRULE"))
    };
    assert!(!asked());
    assert_eq!(rig.deliveries(), 0);
    rig.core
        .upsert_conformance_rule(
            serde_json::to_string(&wicked_governance::ConformanceRule {
                id: "NEWRULE".into(),
                rule_type: wicked_governance::RuleType::Pattern,
                statement: "The change includes the issue number as a comment.".into(),
                severity: wicked_governance::ConfSeverity::Warn,
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();
    let ended = answer(
        &rig,
        sid,
        HumanDecision::Approve {
            amend: None,
            amend_scope: Default::default(),
        },
    );
    assert!(asked(), "{ended:?}");
    assert!(!completed(&ended, sid), "{ended:?}");
    assert_eq!(rig.deliveries(), 0);
    let gate = || rig.core.gate_actions(sid).unwrap().unwrap();
    let rules = gate();
    assert_eq!(rules.gate_kind, "escalation");
    assert!(rules.actions.iter().any(|a| a.action == "retry_rules"));
    assert!(rules
        .actions
        .iter()
        .any(|a| a.action == "skip_rules" && a.rules == ["NEWRULE"]));
    let skip = |id: &str, why: &str| HumanDecision::RecheckRules {
        skips: vec![(id.into(), why.into())],
    };
    for invalid in [skip("NEWRULE", "  "), skip(RULE, "still deferred")] {
        rig.core
            .confirm_gate_as(sid, invalid, Some("ana".into()))
            .expect_err("only active rules with a written reason");
        assert_eq!(gate().gate_seq, rules.gate_seq);
    }
    let approve = || HumanDecision::Approve {
        amend: None,
        amend_scope: Default::default(),
    };
    let retry = || HumanDecision::RecheckRules { skips: Vec::new() };
    let fresh = || {
        let g = gate();
        assert_eq!(g.gate_kind, "deliver");
        assert!(g.gate_seq.is_some());
        assert!(!g
            .actions
            .iter()
            .any(|a| matches!(a.action.as_str(), "retry_rules" | "skip_rules")));
        assert_eq!(rig.deliveries(), 0);
        g.gate_seq
    };
    answer(&rig, sid, retry());
    let confirmation = fresh();
    assert_ne!(confirmation, rules.gate_seq);
    rig.core
        .confirm_gate_as(sid, retry(), Some("ana".into()))
        .expect_err("rule actions cannot approve delivery");
    assert_eq!(fresh(), confirmation);
    answer(&rig, sid, approve());
    assert_eq!(gate().gate_kind, "escalation", "still broken");
    assert_eq!(rig.deliveries(), 0);

    let why = "This sample is tracked in the change description";
    let events = answer(&rig, sid, skip("NEWRULE", why));
    assert!(events.iter().any(|e| matches!(
        e, CoreEvent::JudgeRerunRequested {session, skips, ..}
        if session == sid && skips.len() == 1 && skips[0].rule_id == "NEWRULE"
            && skips[0].reason == why && skips[0].by == "ana"
    )));
    assert_ne!(fresh(), confirmation);
    // A decision about the old rule must not skip an edited rule with the same id.
    rig.core
        .upsert_conformance_rule(
            serde_json::to_string(&wicked_governance::ConformanceRule {
                id: "NEWRULE".into(),
                rule_type: wicked_governance::RuleType::Pattern,
                statement: "The changed source file must name the issue in its first line.".into(),
                severity: wicked_governance::ConfSeverity::Warn,
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();
    answer(&rig, sid, approve());
    assert_eq!(gate().gate_kind, "escalation");
    assert_eq!(rig.deliveries(), 0);

    let amended = "I accept a header exception for this sample";
    answer(&rig, sid, skip("NEWRULE", amended));
    fresh();
    let sent = answer(&rig, sid, approve());
    assert!(completed(&sent, sid), "{sent:?}");
    assert_eq!(rig.deliveries(), 1);
    let receipt = deliver_receipt(&sent, sid);
    let held = receipt["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["ruleId"] == "NEWRULE")
        .expect("the approved warning is on the delivery");
    assert_eq!(held["status"], "skipped", "{receipt}");
    let reason = held["reason"].as_str().unwrap();
    assert!(
        reason.contains(amended) && reason.contains("ana"),
        "{receipt}"
    );
    assert_eq!(delivery_rule(&receipt)["status"], "kept");
}

// A failed pre-send check leaves the Tool Rejected. Once the rule answer
// opens a new delivery question, sending back must rework the file first.
fn changed_after_skip(name: &str, reduced: bool, reject: bool) {
    use wicked_core::{GateActions, GateExpect, SessionStatus};
    let rig = rig(name, "KEPT");
    let mut job = spec(name, &rig.repo_ref, &format!("{name}-def"), Some(consent()));
    job.auto_deliver = true;
    if reduced {
        job.stand_in = Default::default();
        job.reduced_assurance = true;
    }
    let gate = || rig.core.gate_actions(name).unwrap().expect("open gate");
    let view = || rig.core.session_detail(name).unwrap().unwrap();
    let approve = || HumanDecision::Approve {
        amend: None,
        amend_scope: Default::default(),
    };
    let reply = |g: &GateActions, decision| {
        rig.core.confirm_gate_by(
            name,
            decision,
            Some("ana".into()),
            Some(GateExpect {
                ord: Some(g.ord),
                plan_rev: g.plan_rev,
                gate_seq: Some(g.gate_seq.expect("numbered question")),
            }),
            true,
        )
    };
    let events = rig.core.subscribe();
    rig.core.launch_run(job).unwrap();
    let mut opening = collect_until(&events, ends(name));
    if reduced {
        let review = gate();
        assert_eq!(review.ord, 2);
        assert!(review
            .actions
            .iter()
            .any(|a| a.action == "skip_rules" && a.rules == ["POL-2101"]));
        reply(
            &review,
            HumanDecision::RecheckRules {
                skips: vec![(
                    "POL-2101".into(),
                    "accept this initial review without a second judge".into(),
                )],
            },
        )
        .unwrap();
        opening = collect_until(&events, ends(name));
    }
    let first = gate();
    assert_eq!(
        first.gate_kind,
        "deliver",
        "{name} {:?}",
        escalations(&opening, name)
    );
    rig.core
        .upsert_conformance_rule(
            serde_json::to_string(&wicked_governance::ConformanceRule {
                id: "NEWRULE".into(),
                rule_type: wicked_governance::RuleType::Pattern,
                statement: "The change includes the issue number as a comment.".into(),
                severity: wicked_governance::ConfSeverity::Warn,
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();
    reply(&first, approve()).unwrap();
    collect_until(&events, ends(name));
    let warning = gate();
    assert_eq!(warning.ord, 3);
    let open = &warning
        .actions
        .iter()
        .find(|a| a.action == "skip_rules")
        .expect("a pre-send rule is open")
        .rules;
    assert!(open.iter().any(|id| id == "NEWRULE"), "{name} {warning:?}");
    assert!(open
        .iter()
        .all(|id| id == "NEWRULE" || (reduced && id == "POL-2101")));
    reply(
        &warning,
        HumanDecision::RecheckRules {
            skips: open
                .iter()
                .map(|id| (id.clone(), "first version only".into()))
                .collect(),
        },
    )
    .unwrap();
    collect_until(&events, ends(name));
    let held = gate();
    assert_eq!(held.gate_kind, "deliver");
    let initial = view();
    let old = initial.units[2]
        .rule_skips
        .iter()
        .find(|s| s.rule_id == "NEWRULE")
        .unwrap()
        .clone();
    assert_eq!(old.reason, "first version only");
    let workdir = Path::new(initial.session.workdir.as_deref().unwrap());
    std::fs::write(workdir.join("src/app.ts"), "changed by hand\n").unwrap();
    let err = reply(&held, approve()).unwrap_err();
    assert!(err.to_string().contains("DELIVERY_CHANGED"), "{err}");
    let changed = gate();
    assert_eq!(changed.gate_seq, held.gate_seq);
    assert!(!changed.actions.iter().any(|a| a.action == "approve"));
    assert!(changed
        .actions
        .iter()
        .any(|a| a.action == "request_changes"));
    assert!(changed.actions.iter().any(|a| a.action == "reject"));
    assert_eq!(rig.deliveries(), 0);
    if reject {
        assert_eq!(
            reply(&changed, HumanDecision::Reject).unwrap(),
            SessionStatus::Cancelled
        );
        assert_eq!(view().session.status, SessionStatus::Cancelled);
        assert_eq!(rig.deliveries(), 0);
        return;
    }

    let events = rig.core.subscribe();
    reply(
        &changed,
        HumanDecision::RequestChanges {
            note: Some("Please check the edited file again.".into()),
        },
    )
    .unwrap();
    let mut sent_for_review = false;
    let mut new_ruling = false;
    let mut approvals = 0;
    for _ in 0..6 {
        let seen = collect_until(&events, ends(name));
        if !sent_for_review {
            let steps: Vec<_> = seen
                .iter()
                .filter_map(|e| match e {
                    CoreEvent::UnitDispatched {
                        session,
                        ord,
                        attempt,
                        ..
                    } if session == name => Some((*ord, *attempt)),
                    _ => None,
                })
                .collect();
            assert_eq!(steps.first(), Some(&(1, 1)), "{seen:?}");
            assert!(
                steps.contains(&(2, initial.units[1].last_attempt.unwrap() + 1)),
                "{steps:?}"
            );
            assert!(!steps.iter().any(|(ord, _)| *ord == 3), "{seen:?}");
            assert_eq!(rig.deliveries(), 0);
            assert!(view().units[2].rule_skips.contains(&old));
            sent_for_review = true;
        }
        if completed(&seen, name) {
            assert!(new_ruling && approvals > 0);
            assert_eq!(rig.deliveries(), 1);
            return;
        }
        let fresh = gate();
        assert_ne!(fresh.gate_seq, changed.gate_seq);
        if fresh.gate_kind == "deliver" {
            assert_eq!(rig.deliveries(), 0);
            assert!(fresh.actions.iter().any(|a| a.action == "approve"));
            assert!(reply(&changed, approve())
                .unwrap_err()
                .to_string()
                .contains("gate_changed"));
            assert_eq!(gate().gate_seq, fresh.gate_seq);
            assert!(!view().session.assurance.delivery_decision.unwrap().approved);
            reply(&fresh, approve()).unwrap();
            approvals += 1;
        } else {
            let ids = &fresh
                .actions
                .iter()
                .find(|a| a.action == "skip_rules")
                .unwrap_or_else(|| panic!("unexpected gate {fresh:?}"))
                .rules;
            assert!(
                !ids.is_empty()
                    && ids
                        .iter()
                        .all(|id| id == "NEWRULE" || id == RULE || (reduced && id == "POL-2101"))
            );
            new_ruling |= ids.iter().any(|id| id == "NEWRULE");
            reply(
                &fresh,
                HumanDecision::RecheckRules {
                    skips: ids
                        .iter()
                        .map(|id| (id.clone(), "revised version only".into()))
                        .collect(),
                },
            )
            .unwrap();
        }
    }
    panic!("did not finish within six questions");
}

#[test]
fn changed_delivery_after_skip_reworks_then_asks_before_sending() {
    changed_after_skip("changed-work", false, false);
    changed_after_skip("changed-reduced", true, false);
}

#[test]
fn changed_delivery_after_skip_reject_never_sends() {
    changed_after_skip("reject-work", false, true);
    changed_after_skip("reject-reduced", true, true);
}

#[test]
fn one_helper_the_delivery_rule_check_stands_in_and_says_so() {
    let rig = rig("one", "KEPT");
    let sid = "standin-delivery-one";
    let evs = launch(&rig, sid, "one-def", &["claude"]);
    assert!(
        completed(&evs, sid),
        "the run ends: {:?}",
        escalations(&evs, sid)
    );
    let judges = rig.delivery_judges();
    assert_eq!(judges.len(), 1, "{judges:?}");
    assert!(judges[0].starts_with("claude~"), "{judges:?}");
    let r = deliver_receipt(&evs, sid);
    assert_eq!(delivery_rule(&r)["status"], "kept", "{r}");
    assert_eq!(delivery_rule(&r)["judge"], judges[0].as_str(), "{r}");
    let role = r["roles"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["role"] == "rule_judge").cloned())
        .unwrap_or_else(|| panic!("a rule_judge role on the receipt: {r}"));
    assert_eq!(role["filled"], "stand_in", "{r}");
    assert_eq!(role["state"], "answered", "{r}");
    assert_ne!(r["independence"], "independent", "{r}");
    let label = evs
        .iter()
        .find_map(|e| match e {
            CoreEvent::StandInSeated {
                session,
                binding,
                label,
                ord,
            } if session == sid && binding.key == judges[0] => {
                assert_eq!(*ord, Some(3));
                Some(label.clone())
            }
            _ => None,
        })
        .expect("standInSeated for the delivery's rule judge");
    assert!(label.contains("stood in for the rule check"), "{label}");
}

/// A rule the stand-in finds broken denies the delivery: standing in relaxes nothing.
#[test]
fn one_helper_a_rule_broken_at_delivery_denies() {
    let rig = rig("broken", "BROKEN");
    let sid = "standin-delivery-broken";
    let evs = launch(&rig, sid, "broken-def", &["claude"]);
    assert!(!completed(&evs, sid));
    assert_eq!(rig.delivery_judges().len(), 1);
    let held = escalations(&evs, sid);
    assert_eq!(
        held.last().map(|(c, _)| c.as_str()),
        Some("rule_broken"),
        "{held:?}"
    );
}

/// A stand-in that cannot answer leaves the rule unchecked and the delivery held; the person may
/// skip it with a reason, and that is what lets the run end.
#[test]
fn one_helper_a_failed_check_holds_and_a_person_can_decide() {
    let rig = rig("fails", "out");
    let sid = "standin-delivery-fails";
    let evs = launch(&rig, sid, "fails-def", &["claude"]);
    assert!(!completed(&evs, sid), "a failed check never passes");
    assert!(!rig.delivery_judges().is_empty(), "the stand-in was asked");
    let held = escalations(&evs, sid);
    assert_eq!(
        held.last().map(|(c, _)| c.as_str()),
        Some("rules_unchecked"),
        "{held:?}"
    );
    let evs = answer(
        &rig,
        sid,
        HumanDecision::RecheckRules {
            skips: vec![(RULE.into(), "I read the pull request: it closes 17".into())],
        },
    );
    assert!(completed(&evs, sid), "{:?}", escalations(&evs, sid));
    let r = deliver_receipt(&evs, sid);
    assert_eq!(delivery_rule(&r)["status"], "skipped", "{r}");
    // The delivery had worked: only its rule was decided, nothing was delivered again.
    assert_eq!(rig.deliveries(), 1);
}

/// The other way on: the same rules checked again once the helper answers.
#[test]
fn one_helper_a_re_check_passes_once_the_helper_answers() {
    let rig = rig("recheck", "out");
    let sid = "standin-delivery-recheck";
    let evs = launch(&rig, sid, "recheck-def", &["claude"]);
    assert!(!completed(&evs, sid));
    *rig.answer.lock().unwrap() = "KEPT";
    let evs = answer(&rig, sid, HumanDecision::RecheckRules { skips: Vec::new() });
    assert!(completed(&evs, sid), "{:?}", escalations(&evs, sid));
    let r = deliver_receipt(&evs, sid);
    assert_eq!(delivery_rule(&r)["status"], "kept", "{r}");
    assert!(
        delivery_rule(&r)["judge"]
            .as_str()
            .is_some_and(|k| k.starts_with("claude~")),
        "{r}"
    );
}

/// Two helpers: the one that did not write the work judges at delivery, and nothing stands in.
#[test]
fn two_helpers_the_other_one_judges_and_nothing_stands_in() {
    let rig = rig("two", "KEPT");
    let sid = "standin-delivery-two";
    let evs = launch(&rig, sid, "two-def", &["claude", "pal"]);
    assert!(
        completed(&evs, sid),
        "the run ends: {:?}",
        escalations(&evs, sid)
    );
    let judges = rig.delivery_judges();
    assert_eq!(judges.len(), 1, "{judges:?}");
    assert!(!judges[0].contains('~'), "a real seat: {judges:?}");
    let r = deliver_receipt(&evs, sid);
    assert_eq!(delivery_rule(&r)["judge"], judges[0].as_str(), "{r}");
    assert!(
        !evs.iter()
            .any(|e| matches!(e, CoreEvent::StandInSeated { ord: Some(3), .. })),
        "nothing stands in at delivery"
    );
}
