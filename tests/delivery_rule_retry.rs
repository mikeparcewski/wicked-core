//! A rule about the pull request, asked again after a delivery that WORKED, through the real engine:
//! only the rule is judged again, on the exact text that was published. Nothing is delivered,
//! pushed, opened or edited a second time, whatever happened to the pull request or to main in the
//! meantime, and nothing passes that was not judged or skipped with a reason.
//!
//! The deliver command is a script that does what crew's does to the outside: it commits, pushes to
//! a real (bare, local) remote, opens a pull request unless one is open, refuses a merged one, and
//! hands back the published text. POSIX only for that script.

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
const STRICT: &str = "learn-names-the-test";
const ON_CHANGE: &str = "learn-on-the-change";
const PR_TEXT: &str = "Divide the percentage by 100. Fixes 17";
/// The published text as a whole: several lines, quotes, a non-ASCII letter, a word nobody quotes.
const BODY: &str =
    "Divide the percentage by 100. Fixes 17\n\n  - \"80 %\" for caf\u{e9}s\n\tquokka-7c1\n";

/// Pre-main: arm the hermetic emit spool (core#311). SAFETY (`ctor(unsafe)`): runs before `main`
/// on one thread and only sets process env vars via the std API.
#[ctor::ctor(unsafe)]
fn arm_hermetic_emit_spool() {
    wicked_apps_core::emit::hermetic_test_spool();
    std::env::set_var("WICKED_JUDGE_FALLBACK", "off");
    // The bare origin is a disposable directory. No external transports or host Git profiles.
    std::env::set_var("GIT_ALLOW_PROTOCOL", "file");
    std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null");
    std::env::set_var("GIT_TERMINAL_PROMPT", "0");
    // The fixture repository has no checks of its own; the run must not depend on this host's OS
    // sandbox (disclosed on every report).
    std::env::set_var("WICKED_REPO_CHECKS_UNSANDBOXED", "1");
    let home = std::env::temp_dir().join(format!(
        "wicked-core-rule-retry-home-{}",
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
            let body = match *self.answer.lock().unwrap() {
                _ if !prompt.contains(PR_TEXT) => {
                    return done(input, &wicked_core::stub_rule_verdicts(prompt).unwrap())
                }
                "out" => return done(input, "Not logged in · Please run /login"),
                v => {
                    let strict = if v == "STRICT-BROKEN" { "BROKEN" } else { v };
                    let v = if v == "STRICT-BROKEN" { "UNKNOWN" } else { v };
                    let mut b = format!("RULE {RULE}: {v} — \"{PR_TEXT}\"\n");
                    if prompt.contains(STRICT) {
                        b.push_str(&format!("RULE {STRICT}: {strict} — \"{PR_TEXT}\"\n"));
                    }
                    b
                }
            };
            format!("BEGIN VERDICTS {nonce}\n{body}END VERDICTS {nonce}")
        } else if input.unit.session_id == "validator" {
            "PASS\nthe fix divides the percentage by 100\nPASS".to_string()
        } else {
            if let (Some(wd), Some("fix")) = (&input.workdir, input.unit.phase_id()) {
                std::fs::write(wd.join("src/app.ts"), "fixed\n").unwrap();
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
        "wicked-core-rule-retry-{name}-{}",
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
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.invalid"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    git(&repo, &["config", "core.autocrlf", "false"]);
    std::fs::write(repo.join("README.md"), "tiny tip\n").unwrap();
    std::fs::write(repo.join("src/app.ts"), "buggy\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "init"]);
    let remote = tmp(&format!("{name}-remote"));
    git(&remote, &["init", "-q", "--bare", "-b", "main"]);
    git(
        &repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&repo, &["push", "-q", "origin", "main"]);
    git(&repo, &["fetch", "-q", "origin"]);
    git(&repo, &["remote", "set-head", "origin", "main"]);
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
    db: String,
    repo: PathBuf,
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

    fn dir(&self) -> &Path {
        self.deliveries.parent().unwrap()
    }

    /// How often a pull request was opened.
    fn opened(&self) -> usize {
        std::fs::read_to_string(self.dir().join("opened")).map_or(0, |t| t.lines().count())
    }

    /// What a person outside does to the pull request.
    fn pull_request(&self, state: &str) {
        std::fs::write(self.dir().join("pr"), state).unwrap();
    }

    /// Every branch of the remote and where it stands.
    fn remote(&self) -> String {
        // spawn-audit: test-only — reads the fixture's own remote.
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.repo)
            .args(["ls-remote", "origin"])
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    /// A colleague's commit, on the same file, reaches main.
    fn main_moves(&self) {
        std::fs::write(self.repo.join("src/app.ts"), "a colleague's\n").unwrap();
        git(&self.repo, &["commit", "-qam", "colleague"]);
        git(&self.repo, &["push", "-q", "origin", "main"]);
    }

    /// The delivered branch is merged into main, and deleted.
    fn merged(&self) {
        git(&self.repo, &["fetch", "-q", "origin", "job"]);
        git(&self.repo, &["merge", "-q", "--no-edit", "FETCH_HEAD"]);
        git(&self.repo, &["push", "-q", "origin", "main", ":job"]);
        self.pull_request("merged");
    }

    /// The deliver step's rule rows: (rule, status, reason of a skip).
    fn rows(&self, sid: &str) -> serde_json::Value {
        let view = self
            .core
            .sessions_detail()
            .unwrap()
            .into_iter()
            .find(|v| v.session.id == sid)
            .unwrap();
        let unit = view.units.iter().find(|u| u.ord == 3).unwrap();
        serde_json::to_value(&unit.rule_check).unwrap()["rows"].clone()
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
    rig_with(name, answer, true, false)
}

/// `text`: the command hands its published text back. `strict`: a second, unwaivable text rule.
fn rig_with(name: &str, answer: &'static str, text: bool, strict: bool) -> Rig {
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
        let mut more = vec![(ON_CHANGE, vec![])];
        if strict {
            more.push((STRICT, vec!["evidence:delivery".to_string()]));
        }
        for (id, obligations) in more {
            wicked_governance::register_rule(
                &mut store,
                &wicked_governance::ConformanceRule {
                    id: id.into(),
                    rule_type: wicked_governance::RuleType::Pattern,
                    statement: format!("The work follows {id}."),
                    severity: wicked_governance::ConfSeverity::Error,
                    obligations,
                    ..Default::default()
                },
            )
            .unwrap();
        }
    }
    let answer = Arc::new(Mutex::new(answer));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let core = Core::spawn_with_engine(
        path.clone(),
        Arc::new(NoBallots),
        Arc::new(Seat {
            answer: answer.clone(),
            asked: asked.clone(),
        }),
    );
    let deliveries = db.join("deliveries");
    std::fs::write(db.join("body"), BODY).unwrap();
    let script = format!(
        r#"set -e; cd "$PWD"; d='{}'; echo ran >> "$d/deliveries"
state=$(cat "$d/pr" 2>/dev/null || true)
if [ "$state" = merged ]; then echo "nothing to deliver" >&2; exit 1; fi
git add -A
git -c user.name=t -c user.email=t@example.invalid -c commit.gpgsign=false commit -qm work || true
if [ -e "$d/no-push" ]; then echo "push: the remote is not reachable" >&2; exit 1; fi
git push -q origin HEAD:refs/heads/job
if [ "$state" != open ]; then echo opened >> "$d/opened"; echo open > "$d/pr"; fi
{}
echo https://github.com/o/r/pull/7"#,
        db.display(),
        if text {
            r#"cp "$d/body" "$WICKED_DELIVER_TEXT_OUT""#
        } else {
            ":"
        }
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
        db: path,
        dirs: vec![repo.clone(), tmp_path(&format!("{name}-repo-remote")), db],
        repo,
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

/// The last gate this run stopped at, or `completed`.
fn state(evs: &[CoreEvent], sid: &str) -> String {
    if completed(evs, sid) {
        return "completed".into();
    }
    escalations(evs, sid)
        .last()
        .map(|(c, _)| c.clone())
        .unwrap_or_else(|| format!("{evs:?}"))
}

/// Launch on one helper and stop at the delivery's held rule: delivered once, one pull request.
fn delivered_and_held(rig: &Rig, sid: &str, def: &str) -> Vec<CoreEvent> {
    let evs = launch(rig, sid, def, &["claude"]);
    assert_eq!(state(&evs, sid), "rules_unchecked");
    assert_eq!((rig.deliveries(), rig.opened()), (1, 1));
    evs
}

fn recheck() -> HumanDecision {
    HumanDecision::RecheckRules { skips: Vec::new() }
}

fn skip(reason: &str) -> HumanDecision {
    HumanDecision::RecheckRules {
        skips: vec![(RULE.into(), reason.into())],
    }
}

/// The answer ran no delivery and asked for no delivery.
fn nothing_delivered(rig: &Rig, evs: &[CoreEvent], sid: &str, remote: &str) {
    assert_eq!(rig.deliveries(), 1, "the deliver command ran again");
    assert_eq!(rig.opened(), 1, "a second pull request");
    assert_eq!(rig.remote(), remote, "something was pushed");
    for e in evs {
        assert!(
            !matches!(e, CoreEvent::ToolExecutorDispatched { session, .. } if session == sid),
            "a delivery was announced: {e:?}"
        );
        assert!(
            !matches!(e, CoreEvent::AwaitingHuman { session, gate_kind, .. }
                if session == sid && gate_kind == "deliver"),
            "asked to approve a delivery that already happened: {e:?}"
        );
    }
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

/// The pull request's text as each delivery judge was given it, one entry per question.
fn texts_judged(rig: &Rig) -> Vec<bool> {
    let whole = BODY.trim_end();
    rig.asked
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, p)| p.contains(PR_TEXT))
        .map(|(_, p)| p.contains(whole))
        .collect()
}

/// Checked again once the helper answers: judged on the exact published text, not delivered again,
/// although the text the command would publish now is another one.
#[test]
fn a_re_check_judges_the_recorded_text_and_delivers_nothing() {
    let rig = rig("recheck", "out");
    let sid = "rule-retry-recheck";
    let first = delivered_and_held(&rig, sid, "recheck-def");
    let gate = first
        .iter()
        .rev()
        .find_map(|e| match e {
            CoreEvent::AwaitingHuman { prompt, .. } => Some(prompt.clone()),
            _ => None,
        })
        .unwrap();
    assert!(gate.contains("delivers nothing"), "{gate}");
    let before = rig.rows(sid);
    let remote = rig.remote();
    // The delivery committed the working tree. A changed policy cannot turn a rule answer into a send.
    rig.core.set_delivery_approval(false, 0, "admin").unwrap();
    std::fs::write(rig.dir().join("body"), "another text, never published").unwrap();
    *rig.answer.lock().unwrap() = "KEPT";
    let evs = answer(&rig, sid, recheck());
    assert_eq!(state(&evs, sid), "completed");
    nothing_delivered(&rig, &evs, sid, &remote);
    let judged = texts_judged(&rig);
    assert!(judged.len() >= 2 && judged.iter().all(|t| *t), "{judged:?}");
    let r = deliver_receipt(&evs, sid);
    let kept = r["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["ruleId"] == RULE);
    assert_eq!(
        kept.unwrap_or_else(|| panic!("{r}"))["status"],
        "kept",
        "{r}"
    );
    // The answers given on the change before the delivery stand beside the new one.
    let ids = |v: &serde_json::Value| {
        let mut i: Vec<String> = v
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["ruleId"].as_str().unwrap().to_string())
            .collect();
        i.sort();
        i
    };
    let after = rig.rows(sid);
    assert_eq!(ids(&before), ids(&after));
    assert!(ids(&after).contains(&ON_CHANGE.to_string()), "{after}");
    // The step's result is still the delivery's own.
    let unit = format!("{sid}:deliver");
    let out = rig.core.unit_transcript(&unit).and_then(|t| t.output);
    assert!(
        out.is_some_and(|o| o.contains("/pull/7")),
        "the pull request's address"
    );
}

/// Closed, merged, or main moved on the same file meanwhile: a re-check and a skip both end the run
/// without a delivery, a second pull request or a refusal.
#[test]
fn a_retry_never_meets_what_happened_outside() {
    for (n, meanwhile) in ["closed", "merged", "moved"].into_iter().enumerate() {
        for by_skip in [false, true] {
            let name = format!("out{n}{}", u8::from(by_skip));
            let rig = rig(&name, "out");
            let sid = format!("rule-retry-{name}");
            delivered_and_held(&rig, &sid, &format!("{name}-def"));
            match meanwhile {
                "closed" => rig.pull_request("closed"),
                "merged" => rig.merged(),
                _ => rig.main_moves(),
            }
            let remote = rig.remote();
            *rig.answer.lock().unwrap() = if by_skip { "out" } else { "KEPT" };
            let evs = answer(
                &rig,
                &sid,
                if by_skip {
                    skip("I read it: closes 17")
                } else {
                    recheck()
                },
            );
            assert_eq!(
                state(&evs, &sid),
                "completed",
                "{meanwhile}, skip {by_skip}"
            );
            nothing_delivered(&rig, &evs, &sid, &remote);
        }
    }
}

/// A skip is taken only with a reason, and keeps it with the person's name; it decides that rule.
#[test]
fn a_skip_keeps_its_reason() {
    let rig = rig("skip", "out");
    let sid = "rule-retry-skip";
    delivered_and_held(&rig, sid, "skip-def");
    let remote = rig.remote();
    assert!(rig
        .core
        .confirm_gate_as(sid, skip("  "), Some("ana".into()))
        .is_err());
    let evs = answer(&rig, sid, skip("I read it: closes 17"));
    assert_eq!(state(&evs, sid), "completed");
    nothing_delivered(&rig, &evs, sid, &remote);
    let rows = rig.rows(sid);
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["ruleId"] == RULE)
        .unwrap();
    assert_eq!(row["status"], "skipped", "{row}");
    let whole = row.to_string();
    assert!(
        whole.contains("I read it: closes 17") && whole.contains("ana"),
        "{whole}"
    );
}

/// Still no answer: held again. Broken: stopped. Skipping one rule does not carry a broken one past.
#[test]
fn a_retry_overrides_nothing() {
    let rig = rig_with("strict", "out", true, true);
    let sid = "rule-retry-strict";
    delivered_and_held(&rig, sid, "strict-def");
    let remote = rig.remote();
    let evs = answer(&rig, sid, recheck());
    assert_eq!(state(&evs, sid), "rules_unchecked");
    nothing_delivered(&rig, &evs, sid, &remote);
    *rig.answer.lock().unwrap() = "STRICT-BROKEN";
    let evs = answer(&rig, sid, skip("I read it: closes 17"));
    assert_eq!(state(&evs, sid), "rule_broken");
    nothing_delivered(&rig, &evs, sid, &remote);
    assert!(rig
        .core
        .confirm_gate_as(
            sid,
            HumanDecision::RecheckRules {
                skips: vec![(STRICT.into(), "no matter".into())]
            },
            Some("ana".into()),
        )
        .is_err());
}

/// A delivery that handed no text back (a revision): nothing to judge, so a re-check holds again,
/// and only the person's skip ends it. Neither delivers.
#[test]
fn without_a_text_only_a_skip_ends_it() {
    let rig = rig_with("notext", "KEPT", false, false);
    let sid = "rule-retry-notext";
    delivered_and_held(&rig, sid, "notext-def");
    let remote = rig.remote();
    let evs = answer(&rig, sid, recheck());
    assert_eq!(state(&evs, sid), "rules_unchecked");
    nothing_delivered(&rig, &evs, sid, &remote);
    assert!(
        rig.delivery_judges().is_empty(),
        "nobody was asked about no text"
    );
    let evs = answer(&rig, sid, skip("I read it: closes 17"));
    assert_eq!(state(&evs, sid), "completed");
    nothing_delivered(&rig, &evs, sid, &remote);
}

/// The engine restarts while the rule waits: the record is there, and the retry still delivers
/// nothing.
#[test]
fn a_restart_keeps_the_record() {
    let mut rig = rig("restart", "out");
    let sid = "rule-retry-restart";
    delivered_and_held(&rig, sid, "restart-def");
    let remote = rig.remote();
    let idle = tmp("restart-idle");
    rig.dirs.push(idle.clone());
    let seat = |r: &Rig| {
        Arc::new(Seat {
            answer: r.answer.clone(),
            asked: r.asked.clone(),
        })
    };
    let other = Core::spawn_with_engine(
        idle.join("e.db").to_str().unwrap().to_string(),
        Arc::new(NoBallots),
        seat(&rig),
    );
    drop(std::mem::replace(&mut rig.core, other));
    std::thread::sleep(Duration::from_secs(2));
    rig.core = Core::spawn_with_engine(rig.db.clone(), Arc::new(NoBallots), seat(&rig));
    *rig.answer.lock().unwrap() = "KEPT";
    let evs = answer(&rig, sid, recheck());
    assert_eq!(state(&evs, sid), "completed");
    nothing_delivered(&rig, &evs, sid, &remote);
}

/// Approving requests a new send, even after the approval policy becomes less strict.
#[test]
fn another_delivery_requires_fresh_approval_of_the_new_commit() {
    let rig = rig("again", "out");
    let sid = "rule-retry-again";
    delivered_and_held(&rig, sid, "again-def");
    let again = || HumanDecision::Approve {
        amend: None,
        amend_scope: Default::default(),
    };
    rig.core.set_delivery_approval(false, 0, "admin").unwrap();
    let ask = answer(&rig, sid, again());
    assert!(
        ask.iter().any(|e| matches!(e,
            CoreEvent::AwaitingHuman { session, gate_kind, prompt, .. }
            if session == sid && gate_kind == "deliver" && prompt.contains("branch tip")
        )),
        "{ask:?}"
    );
    assert_eq!(rig.deliveries(), 1);
    assert!(!ask
        .iter()
        .any(|e| matches!(e,CoreEvent::ToolExecutorDispatched { session, .. } if session == sid)));
    let evs = answer(&rig, sid, again());
    assert_eq!(state(&evs, sid), "rules_unchecked");
    assert_eq!((rig.deliveries(), rig.opened()), (2, 1));
    *rig.answer.lock().unwrap() = "KEPT";
    let evs = answer(&rig, sid, recheck());
    assert_eq!(state(&evs, sid), "completed");
    assert_eq!(rig.deliveries(), 2);
}

fn approve() -> HumanDecision {
    HumanDecision::Approve {
        amend: None,
        amend_scope: Default::default(),
    }
}

/// Approves another delivery: asked first for the new commit, delivered only then.
fn approve_again(rig: &Rig, sid: &str) -> Vec<CoreEvent> {
    let before = rig.deliveries();
    let ask = answer(rig, sid, approve());
    assert!(
        ask.iter().any(
            |e| matches!(e, CoreEvent::AwaitingHuman { session, gate_kind, .. }
                if session == sid && gate_kind == "deliver")
        ),
        "{ask:?}"
    );
    assert_eq!(rig.deliveries(), before);
    answer(rig, sid, approve())
}

/// The delivery committed and its push failed: approving, twice, tries it again.
#[test]
fn a_failed_push_can_be_tried_again() {
    let rig = rig("push", "KEPT");
    let sid = "rule-retry-push";
    std::fs::write(rig.dir().join("no-push"), "").unwrap();
    let evs = launch(&rig, sid, "push-def", &["claude"]);
    assert!(!completed(&evs, sid));
    assert_eq!((rig.deliveries(), rig.opened()), (1, 0), "{evs:?}");
    std::fs::remove_file(rig.dir().join("no-push")).unwrap();
    let evs = approve_again(&rig, sid);
    assert_eq!(state(&evs, sid), "completed");
    assert_eq!((rig.deliveries(), rig.opened()), (2, 1));
}

/// Stops the engine, takes the record away and starts it again: a job that an engine without the
/// record had delivered and left waiting.
fn as_from_before_the_upgrade(rig: &mut Rig, sid: &str) {
    let idle = tmp(&format!("{sid}-idle"));
    rig.dirs.push(idle.clone());
    let seat = |r: &Rig| {
        Arc::new(Seat {
            answer: r.answer.clone(),
            asked: r.asked.clone(),
        })
    };
    let other = Core::spawn_with_engine(
        idle.join("e.db").to_str().unwrap().to_string(),
        Arc::new(NoBallots),
        seat(rig),
    );
    drop(std::mem::replace(&mut rig.core, other));
    std::thread::sleep(Duration::from_secs(2));
    {
        use wicked_apps_core::GraphRead;
        let mut store = wicked_apps_core::open_store(Some(rig.db.as_str())).unwrap();
        let at =
            wicked_apps_core::synthetic_symbol("published_delivery", &format!("{sid}:deliver"));
        let mut node = store.get_node(&at).unwrap().expect("the record was there");
        assert!(node.metadata.remove("delivery").is_some());
        wicked_core::put_node(&mut store, node).unwrap();
    }
    rig.core = Core::spawn_with_engine(rig.db.clone(), Arc::new(NoBallots), seat(rig));
}

/// Delivered and held by the engine before this one. A re-check has no text to judge: held again.
/// The person's skip settles the rule, with the reason and the name. Neither delivers.
#[test]
fn a_job_from_before_the_upgrade_is_not_delivered_again() {
    let mut rig = rig("old", "out");
    let sid = "rule-retry-old";
    delivered_and_held(&rig, sid, "old-def");
    as_from_before_the_upgrade(&mut rig, sid);
    *rig.answer.lock().unwrap() = "KEPT";
    let remote = rig.remote();
    let asked = rig.delivery_judges().len();
    let evs = answer(&rig, sid, recheck());
    assert_eq!(state(&evs, sid), "rules_unchecked");
    nothing_delivered(&rig, &evs, sid, &remote);
    let evs = answer(&rig, sid, skip("I read it: closes 17"));
    assert_eq!(state(&evs, sid), "completed");
    nothing_delivered(&rig, &evs, sid, &remote);
    assert_eq!(rig.delivery_judges().len(), asked, "nobody judges no text");
    let rows = rig.rows(sid);
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["ruleId"] == RULE)
        .unwrap();
    assert_eq!(row["status"], "skipped", "{row}");
    let whole = row.to_string();
    assert!(
        whole.contains("I read it: closes 17") && whole.contains("ana"),
        "{whole}"
    );
}

/// Approving there still delivers again, after the question for the new commit.
#[test]
fn a_job_from_before_the_upgrade_can_still_be_delivered_again() {
    let mut rig = rig("oldagain", "out");
    let sid = "rule-retry-oldagain";
    delivered_and_held(&rig, sid, "oldagain-def");
    as_from_before_the_upgrade(&mut rig, sid);
    *rig.answer.lock().unwrap() = "KEPT";
    let evs = approve_again(&rig, sid);
    assert_eq!(state(&evs, sid), "completed");
    assert_eq!((rig.deliveries(), rig.opened()), (2, 1));
}

/// Without the text a broken rule stays broken: skipping the other one does not soften it.
#[test]
fn without_the_text_a_broken_rule_still_stops() {
    let mut rig = rig_with("oldstrict", "STRICT-BROKEN", true, true);
    let sid = "rule-retry-oldstrict";
    let evs = launch(&rig, sid, "oldstrict-def", &["claude"]);
    assert_eq!(state(&evs, sid), "rule_broken");
    as_from_before_the_upgrade(&mut rig, sid);
    let remote = rig.remote();
    let evs = answer(&rig, sid, skip("I read it: closes 17"));
    assert_eq!(state(&evs, sid), "rule_broken");
    nothing_delivered(&rig, &evs, sid, &remote);
}

/// The published text stays in the run's own store: on no event, no unit, no file beside it.
#[test]
fn the_text_leaves_the_store_nowhere() {
    let rig = rig("private", "out");
    let sid = "rule-retry-private";
    let mut evs = delivered_and_held(&rig, sid, "private-def");
    evs.extend(answer(&rig, sid, skip("I read it: closes 17")));
    assert!(completed(&evs, sid));
    let word = "quokka-7c1";
    for e in &evs {
        assert!(!format!("{e:?}").contains(word), "{e:?}");
    }
    let views = rig.core.sessions_detail().unwrap();
    assert!(!format!("{views:?}").contains(word));
    std::fs::remove_file(rig.dir().join("body")).unwrap();
    let mut dirs = vec![rig.dir().to_path_buf()];
    let mut stores = 0;
    while let Some(d) = dirs.pop() {
        for f in std::fs::read_dir(d).unwrap().flatten().map(|f| f.path()) {
            if f.is_dir() {
                dirs.push(f);
            } else if String::from_utf8_lossy(&std::fs::read(&f).unwrap()).contains(word) {
                let n = f.file_name().unwrap().to_string_lossy().into_owned();
                assert!(["estate.db", "estate.db-wal"].contains(&n.as_str()), "{n}");
                stores += 1;
            }
        }
    }
    assert!(stores > 0, "the record itself was found");
    let left = std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .flatten()
        .any(|f| {
            f.file_name()
                .to_string_lossy()
                .starts_with(&format!("wicked-deliver-text-{sid}"))
        });
    assert!(!left, "the handed-back file is gone");
}
