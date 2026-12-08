//! (core#2109, option E) The engine's acceptance pass: one per QE executor attempt, on the checks
//! floor pod, with the declared cases run in its own `cases` container against the server the
//! engine starts in `checks`. Its own entry, so [`FloorContext`] gains no field.
//!
//! The order (DES v3 §3.3): the case files' ConfigMap, then the two-container pod, proven offline,
//! with the tree copied into `checks`; a self-check that the image's node takes
//! `--disable-sigusr1` in `cases`; install and each `prepare` in `checks` under the floor's own
//! wrapper and `after`; the declared server started in `checks` and held; a TCP probe of its port
//! from `cases`; then each case in `cases`, with an argv the engine fixes. A passing exit counts
//! only when kubectl and the case's own rc file agree, no container saw an OOM kill, and the case's
//! TAP summary shows at least one test and none skipped, todo or cancelled. No step is retried,
//! save the pod's start when the run's quota refuses it (core#2149: waited out while more than
//! [`RUN_RESERVE`] of the budget is left), and the pass has one wall budget. The pod, then the
//! ConfigMap, go when the floor is dropped.

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use crate::checks_container::{ChecksFloor, Mode};
use crate::qe_acceptance::cases::{
    AcceptanceSpec, CaseOutcome, CaseRaw, NotRunClass, RawRun, ServeRaw, TapSummary,
};
use crate::repo_checks::{FloorContext, FloorStop, RepoCheck, Tree};
use crate::workflow::DeltaSink;

/// The pass's one wall budget, setup and cases together.
pub(crate) const BUDGET: Duration = Duration::from_secs(30 * 60);
/// The most chars of the API server's own text a refusal keeps.
const QUOTA_TEXT_MAX: usize = 300;
/// (core#2149) The part of [`BUDGET`] kept for the pass itself: a quota refusal is waited out only
/// while more than this is left, so headroom that comes back late still leaves the steps their time.
pub(crate) const RUN_RESERVE: Duration = Duration::from_secs(15 * 60);
/// The first gap between admission attempts after a quota refusal; it doubles up to
/// [`QUOTA_GAP_MAX`] (the steps of the runtime wait, `runtime_wait.rs`).
const QUOTA_GAP_FIRST: Duration = Duration::from_secs(2);
const QUOTA_GAP_MAX: Duration = Duration::from_secs(30);
/// How often a wait for quota headroom looks at the run's stop.
const STOP_SLICE: Duration = Duration::from_millis(250);
/// The live-stream line a quota refusal that is waited out starts with.
pub(crate) const WAIT_LEAD: &str =
    "QE acceptance is waiting for quota headroom: the run's pod quota refused the acceptance pod";
/// How long the server has to listen on its port.
const READY_WAIT_S: u64 = 60;
/// The ready probe, run by node in `cases`: TCP-connect to `127.0.0.1:<argv[1]>`, retrying every
/// 250 ms for [`READY_WAIT_S`]; exit 0 when it answers, 3 when it never did.
const READY_PROBE: &str = "const net=require('node:net');const port=Number(process.argv[1]);\
const end=Date.now()+60000;const go=()=>{const s=net.connect({host:'127.0.0.1',port});\
s.once('connect',()=>{s.destroy();process.exit(0)});s.once('error',()=>{s.destroy();\
if(Date.now()>end){process.exit(3)}setTimeout(go,250)})};go();";
/// The ready probe's exit when the port never answered.
const NOT_LISTENING: i32 = 3;
/// The self-check: this image's node takes `--disable-sigusr1` (a second layer against a process
/// opening the runner's inspector; the PID namespace split is the control).
const SELF_CHECK: [&str; 4] = ["node", "--disable-sigusr1", "-e", "0"];
/// The bound of the self-check.
const SELF_CHECK_LIMIT: Duration = Duration::from_secs(60);
/// A case runs in the `cases` container's own `/tmp`.
const CASES_CWD: &str = "/tmp";
/// How much of a case's stdout is kept: its TAP summary is at the end.
const OUT_KEEP: usize = 64 * 1024;
/// How much of any stderr, or of the server's output, is kept.
const ERR_KEEP: usize = 4 * 1024;
/// The tails a record carries (DES v3 §3.4).
const TAIL: usize = 256;

/// Run the acceptance pass for `spec` on `root`, the guarded checkout of the unit's tree (the
/// caller makes it and removes it, as for the verify floor). Never fails: a pass that cannot run
/// returns [`RawRun::not_run`] with its class and reason.
pub(crate) fn run(
    root: &Path,
    ctx: &FloorContext,
    spec: &AcceptanceSpec,
    stop: Option<&FloorStop>,
    emit: &DeltaSink,
) -> RawRun {
    run_until(root, ctx, spec, stop, emit, Instant::now() + BUDGET)
}

/// [`run`], ending at `deadline` instead of [`BUDGET`] from now (core#2149: a live row's shorter
/// wait for quota headroom, with no setting a person could turn).
pub(crate) fn run_until(
    root: &Path,
    ctx: &FloorContext,
    spec: &AcceptanceSpec,
    stop: Option<&FloorStop>,
    emit: &DeltaSink,
    deadline: Instant,
) -> RawRun {
    if let Err(why) = pass_runner(cfg!(unix), crate::checks_container::mode()) {
        return whole(why);
    }
    if let Some(why) = stop.and_then(FloorStop::reason) {
        return whole(cancelled(why));
    }
    // The floor's leaf holds only its copy's mtime record: the pass's own, removed after.
    let leaf =
        std::env::temp_dir().join(format!("wicked-accept-{}", uuid::Uuid::new_v4().simple()));
    if let Err(e) = std::fs::create_dir_all(&leaf) {
        return whole((
            NotRunClass::Infra,
            format!("the acceptance pass's scratch dir could not be made: {e}"),
        ));
    }
    let raw = match ChecksFloor::prepare(root, ctx, None, &leaf, &check_list(spec)) {
        Ok(mut floor) => {
            floor.set_acceptance(spec.texts.clone());
            let raw = pass(&floor, root, spec, stop, emit, deadline);
            drop(floor);
            raw
        }
        Err(e) => refused(
            &format!("the acceptance floor could not be prepared: {}", e.0),
            emit,
        ),
    };
    let _ = std::fs::remove_dir_all(&leaf);
    raw
}

/// Whether this engine host runs the pass, and on what: cases run only in a pod. `auto` reads as
/// the container on every unix engine host, Linux included (the checks floor's own `auto` keeps
/// Linux on the host sandbox, whose network is open).
pub(crate) fn pass_runner(
    unix: bool,
    mode: Result<Mode, String>,
) -> Result<(), (NotRunClass, String)> {
    match mode {
        Err(e) => Err((NotRunClass::Infra, e)),
        Ok(Mode::Sandbox) => Err((
            NotRunClass::HostFloor,
            format!(
                "{}=sandbox: the acceptance cases run only in a pod, never on the host floor",
                crate::checks_container::RUNNER_ENV
            ),
        )),
        Ok(Mode::Auto | Mode::Container) if !unix => Err((
            NotRunClass::HostFloor,
            "the acceptance cases run only in a pod, from a unix engine host".to_string(),
        )),
        Ok(Mode::Auto | Mode::Container) => Ok(()),
    }
}

/// The checks the floor is prepared for: the install at the manifest's `dir`, each `prepare`, and
/// the server (the image must hold every tool they name).
fn check_list(spec: &AcceptanceSpec) -> Vec<RepoCheck> {
    let check = |name: String, argv: &[String], source: &str| RepoCheck {
        name,
        argv: argv.to_vec(),
        source: source.to_string(),
        timeout_s: None,
        dir: spec.dir.clone(),
    };
    let mut v = vec![check(
        "install".into(),
        &["npm".into(), "ci".into()],
        "acceptance.json dir",
    )];
    for (i, argv) in spec.prepare.iter().enumerate() {
        v.push(check(
            format!("prepare-{i}"),
            argv,
            "acceptance.json prepare",
        ));
    }
    v.push(check(
        "serve".into(),
        &spec.serve.argv,
        "acceptance.json serve",
    ));
    v
}

fn whole(why: (NotRunClass, String)) -> RawRun {
    RawRun {
        not_run: Some(why),
        ..RawRun::default()
    }
}

fn over_budget(before: &str) -> (NotRunClass, String) {
    (
        NotRunClass::Budget,
        format!(
            "the pass's {}-minute budget ran out before {before}",
            BUDGET.as_secs() / 60
        ),
    )
}

fn cancelled(why: &str) -> (NotRunClass, String) {
    (
        NotRunClass::Cancelled,
        format!("the run stopped the acceptance pass ({why})"),
    )
}

/// The pass's pod or floor could not start: a quota refusal (the admission text names the quota)
/// is class `quota_refused` with the API server's own text, and is named on the unit's live stream
/// when the pass ends on it (after any wait for headroom, [`start_pod`]); any other refusal is
/// infrastructure.
fn refused(err: &str, emit: &DeltaSink) -> RawRun {
    match err.find("exceeded quota") {
        Some(i) => {
            let text = clean(&err[i..], QUOTA_TEXT_MAX);
            // The live-stream line leads with the review's own sentence (R1).
            emit(&format!(
                "{} ({text})",
                crate::qe_acceptance::cases::QUOTA_LEAD
            ));
            whole((NotRunClass::QuotaRefused, text))
        }
        None => whole((NotRunClass::Infra, clean(err, 1000))),
    }
}

/// (core#2149) Until when a quota refusal is waited out: while more than [`RUN_RESERVE`] of the
/// pass's budget is left.
fn quota_until(deadline: Instant) -> Instant {
    deadline
        .checked_sub(RUN_RESERVE)
        .unwrap_or_else(Instant::now)
}

/// (core#2149) The gap after the `n`th refused attempt (0-based): 2 s, doubling, at most 30 s.
fn quota_gap(n: u32) -> Duration {
    QUOTA_GAP_FIRST
        .saturating_mul(1 << n.min(5))
        .min(QUOTA_GAP_MAX)
}

/// (core#2149) Start the acceptance pod, waiting for quota headroom: `None` once it runs, else the
/// pass's end. A start the run's quota
/// refuses (`exceeded quota`) is tried again after [`quota_gap`] while `until` has not passed:
/// another of the run's pods ending gives the headroom back. The first such refusal is named on
/// the stream, and so is an admission after it; no attempt starts more than [`STOP_SLICE`] past
/// `until`. The run's stop ends the wait ([`cancelled`]); any
/// other refusal, or one still there at `until`, ends the pass through [`refused`]. Each refused
/// start has already removed its pod and ConfigMap; one whose ConfigMap deletion the API server
/// did not take ends the wait too, and leaves that ConfigMap to the floor's drop.
fn start_pod(
    floor: &ChecksFloor,
    until: Instant,
    stop: Option<&FloorStop>,
    emit: &DeltaSink,
) -> Option<RawRun> {
    let stopped = || stop.and_then(FloorStop::reason);
    let t0 = Instant::now();
    let mut n = 0;
    loop {
        let err = match floor.start_head() {
            Ok(_) => {
                if n > 0 {
                    emit(&format!(
                        "QE acceptance: the acceptance pod was admitted after {} s",
                        t0.elapsed().as_secs()
                    ));
                }
                return None;
            }
            Err(e) => e,
        };
        if let Some(why) = stopped() {
            return Some(whole(cancelled(why)));
        }
        // A start that left a ConfigMap the API server would not delete ends the wait: retries
        // would leave one each.
        let now = Instant::now();
        let Some(i) = err
            .find("exceeded quota")
            .filter(|_| now < until && !floor.has_stray_maps())
        else {
            return Some(refused(&err, emit));
        };
        if n == 0 {
            emit(&format!(
                "{WAIT_LEAD} ({}); it retries for up to {} min",
                clean(&err[i..], QUOTA_TEXT_MAX),
                (until - now).as_millis().max(1).div_ceil(60_000)
            ));
        }
        let wake = now + quota_gap(n).min(until - now);
        while let Some(left) = wake
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
        {
            std::thread::sleep(left.min(STOP_SLICE));
            if let Some(why) = stopped() {
                return Some(whole(cancelled(why)));
            }
        }
        // Looked at again before the next start, which may come late (a slow line, a busy host):
        // none starts after a stop, nor more than a slice past the window.
        if let Some(why) = stopped() {
            return Some(whole(cancelled(why)));
        }
        if Instant::now() >= until + STOP_SLICE {
            return Some(refused(&err, emit));
        }
        n += 1;
    }
}

/// `s` on one line: every control character a space, whitespace runs collapsed, at most `max`
/// chars.
fn clean(s: &str, max: usize) -> String {
    let flat: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    flat.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect()
}

/// The last `n` bytes of `b` as text (cut at a char boundary).
fn tail(b: &[u8], n: usize) -> String {
    let s = String::from_utf8_lossy(b);
    let mut start = s.len().saturating_sub(n);
    while !s.is_char_boundary(start) {
        start += 1;
    }
    s[start..].to_string()
}

/// The last TAP summary in a case's stdout: the counts after the last `# tests <n>` line at the
/// start of a line (node's reporter escapes a `#` a test prints, so a test's own output cannot
/// forge one). `None` unless every count node prints is there.
pub(crate) fn tap_summary(out: &str) -> Option<TapSummary> {
    let lines: Vec<&str> = out.lines().collect();
    let count = |l: &str, key: &str| {
        l.strip_prefix("# ")
            .and_then(|r| r.strip_prefix(key))
            .and_then(|r| r.strip_prefix(' '))
            .and_then(|n| n.trim().parse::<u32>().ok())
    };
    let at = lines.iter().rposition(|l| count(l, "tests").is_some())?;
    let mut seen = [None; 5];
    for l in lines[at + 1..].iter().take_while(|l| l.starts_with("# ")) {
        for (i, key) in ["pass", "fail", "skipped", "todo", "cancelled"]
            .into_iter()
            .enumerate()
        {
            if let Some(n) = count(l, key) {
                seen[i] = Some(n);
            }
        }
    }
    Some(TapSummary {
        tests: count(lines[at], "tests")?,
        pass: seen[0]?,
        fail: seen[1]?,
        skipped: seen[2]?,
        todo: seen[3]?,
        cancelled: seen[4]?,
    })
}

/// Whether one line of a case's TAP output is a top-level test point of a test the case
/// registered: node reports a file that registered none as one passing point named for the file.
fn registered_point(line: &str, path: &str) -> bool {
    line.strip_prefix("ok ")
        .or_else(|| line.strip_prefix("not ok "))
        .and_then(|r| r.split_once(" - "))
        .map(|(_, d)| d.split(" # ").next().unwrap_or(d).trim())
        .is_some_and(|d| d != path)
}

/// The most bytes of one output line [`Points`] looks at: a test point's lead is short.
const LINE_KEEP: usize = 4096;

/// Counts a case's registered test points as its stdout streams, so output past the kept tail
/// (a long diagnostic after the last test) cannot hide them.
struct Points {
    file: String,
    line: Vec<u8>,
    n: usize,
}

impl Points {
    fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if b == b'\n' {
                self.end_line();
            } else if self.line.len() < LINE_KEEP {
                self.line.push(b);
            }
        }
    }

    fn end_line(&mut self) {
        if registered_point(&String::from_utf8_lossy(&self.line), &self.file) {
            self.n += 1;
        }
        self.line.clear();
    }
}

/// The test-count gate on a passing exit (R4): a test the case registered ran, every test passed,
/// and none was skipped, todo or cancelled. `Err` names the rule.
fn gate(t: Option<TapSummary>, registered: usize) -> Result<(), &'static str> {
    let t = t.ok_or("no complete TAP summary in its output")?;
    if t.tests == 0 || registered == 0 {
        Err("no test ran")
    } else if t.skipped > 0 {
        Err("a test was skipped")
    } else if t.todo > 0 {
        Err("a test is todo")
    } else if t.cancelled > 0 {
        Err("a test was cancelled")
    } else if t.pass != t.tests || t.fail > 0 {
        Err("not every test passed")
    } else {
        Ok(())
    }
}

/// The pass on a prepared floor (its head pod an acceptance pod), ended by `deadline`. The floor's
/// drop is its teardown.
pub(crate) fn pass(
    floor: &ChecksFloor,
    root: &Path,
    spec: &AcceptanceSpec,
    stop: Option<&FloorStop>,
    emit: &DeltaSink,
    deadline: Instant,
) -> RawRun {
    let mut raw = steps(floor, root, spec, stop, emit, deadline);
    raw.runner = Some(floor.record());
    raw
}

fn steps(
    floor: &ChecksFloor,
    root: &Path,
    spec: &AcceptanceSpec,
    stop: Option<&FloorStop>,
    emit: &DeltaSink,
    deadline: Instant,
) -> RawRun {
    let stopped = || stop.and_then(FloorStop::reason);
    if let Some(why) = stopped() {
        return whole(cancelled(why));
    }
    if let Some(raw) = start_pod(floor, quota_until(deadline), stop, emit) {
        return raw;
    }
    if let Some(why) = stopped() {
        return whole(cancelled(why));
    }
    let left = || deadline.checked_duration_since(Instant::now());
    let self_check = match left() {
        Some(left) => floor
            .cases_exec(&SELF_CHECK)
            .and_then(|c| run_cmd(c, SELF_CHECK_LIMIT.min(left), stop, None))
            .map(|r| (r, left < SELF_CHECK_LIMIT)),
        None => return whole(over_budget("its self-check")),
    };
    match self_check {
        Ok((r, _)) if r.code == Some(0) => {}
        Ok((r, _)) if r.stopped.is_some() => {
            return whole(cancelled(r.stopped.unwrap_or_default()))
        }
        Ok((r, true)) if r.timed_out => return whole(over_budget("its self-check")),
        Ok((r, _)) => {
            return whole((
                NotRunClass::Infra,
                format!(
                    "the checks image's node does not take --disable-sigusr1 ({}: {}); no case \
                     runs without it",
                    r.code
                        .map_or("no exit code".to_string(), |c| format!("exit {c}")),
                    clean(&tail(&r.err, 200), 200)
                ),
            ))
        }
        Err(e) => return whole((NotRunClass::Infra, format!("the self-check: {e}"))),
    }
    let (load1, cpus) = crate::repo_checks::host_load();
    let factor = crate::repo_checks::load_factor(load1, cpus);
    let scaled = |base: Duration| Duration::from_secs_f64(base.as_secs_f64() * factor);
    // Install and each prepare, in `checks`, under the floor's own wrapper and `after`.
    let mut setup: Vec<(String, Vec<String>, Duration)> = vec![(
        "install".into(),
        vec!["npm".into(), "ci".into()],
        scaled(crate::repo_checks::INSTALL_TIMEOUT),
    )];
    for (i, argv) in spec.prepare.iter().enumerate() {
        setup.push((
            format!("prepare-{i}"),
            argv.clone(),
            scaled(crate::repo_checks::CHECK_TIMEOUT),
        ));
    }
    for (name, argv, bound) in setup {
        if let Some(why) = stopped() {
            return whole(cancelled(why));
        }
        let Some(left) = left() else {
            return whole(over_budget(&format!("its {name} step")));
        };
        let ran = floor
            .command(Tree::Head, root, &name, &spec.dir, &argv, &[])
            .and_then(|c| run_cmd(c, bound.min(left), stop, None));
        let ran = match ran {
            Ok(r) => r,
            Err(e) => return whole((NotRunClass::Infra, format!("the {name} step: {e}"))),
        };
        // A cancel or the budget ends the pass before `after`: a step killed mid-write leaves
        // whatever it leaves, and the pod goes with the floor.
        if let Some(why) = ran.stopped {
            return whole(cancelled(why));
        }
        if ran.timed_out {
            return whole(if bound > left {
                (
                    NotRunClass::Budget,
                    format!("the pass's budget ran out during its {name} step"),
                )
            } else {
                (
                    NotRunClass::Infra,
                    format!("the {name} step ran past its bound ({} s)", bound.as_secs()),
                )
            });
        }
        if let Some(why) = floor.after(Tree::Head, ran.code) {
            return whole((NotRunClass::Infra, format!("the {name} step: {why}")));
        }
        if ran.code != Some(0) {
            // The install is the builder's lockfile; a prepare is the QE executor's declaration.
            // Neither is a case's evidence, so neither is a fail of the work. A step with no exit
            // code was ended from outside (its exec, not its manifest).
            let class = if name == "install" || ran.code.is_none() {
                NotRunClass::Infra
            } else {
                NotRunClass::Defective
            };
            return whole((
                class,
                format!(
                    "the {name} step exited {} in checks: {}",
                    ran.code
                        .map_or("with no code".to_string(), |c| c.to_string()),
                    clean(&tail(&ran.err, 400), 400)
                ),
            ));
        }
    }
    // The server, held in `checks` until the floor goes.
    if let Some(why) = stopped() {
        return whole(cancelled(why));
    }
    if left().is_none() {
        return whole(over_budget("its server started"));
    }
    let env: Vec<(String, String)> = spec
        .serve
        .env
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut held = match floor
        .command(Tree::Head, root, "serve", &spec.dir, &spec.serve.argv, &env)
        .and_then(hold)
    {
        Ok(h) => h,
        Err(e) => return whole((NotRunClass::Infra, format!("the server did not start: {e}"))),
    };
    let port = spec.serve.port.to_string();
    let probe_bound = Duration::from_secs(READY_WAIT_S + 30);
    let probe = match left() {
        Some(left) => floor
            .cases_exec(&["node", "--disable-sigusr1", "-e", READY_PROBE, &port])
            .and_then(|c| run_cmd(c, probe_bound.min(left), stop, None))
            .map(|r| (r, left < probe_bound)),
        None => Err(String::new()),
    };
    let not_run = |why: (NotRunClass, String), held: Held| RawRun {
        serve: held.end(false),
        ..whole(why)
    };
    let ready = match probe {
        Ok((r, _)) if r.code == Some(0) => true,
        Ok((r, _)) if r.stopped.is_some() => {
            return not_run(cancelled(r.stopped.unwrap_or_default()), held)
        }
        Ok((r, cut)) if r.timed_out && cut => {
            return not_run(over_budget("its server listened"), held)
        }
        Ok((r, _)) if r.code == Some(NOT_LISTENING) => false,
        Ok((r, _)) => {
            return not_run(
                (
                    NotRunClass::Infra,
                    format!(
                        "the ready probe did not run in cases ({}): {}",
                        r.code
                            .map_or("no exit code".to_string(), |c| format!("exit {c}")),
                        clean(&tail(&r.err, 200), 200)
                    ),
                ),
                held,
            )
        }
        Err(e) if e.is_empty() => return not_run(over_budget("its server listened"), held),
        Err(e) => return not_run((NotRunClass::Infra, format!("the ready probe: {e}")), held),
    };
    let mut cases = Vec::new();
    if !ready {
        if let Some(why) = stopped() {
            return not_run(cancelled(why), held);
        }
        // An OOM kill of the server while it started, or a server exec that failed or lost its
        // stream, is the floor's, not the work's.
        if let Some(why) = floor.after_case(None) {
            return not_run((NotRunClass::Infra, why), held);
        }
        let exited = held.exited();
        if let Some(seen) = exited {
            if let Some(why) = floor.served_exit_lost(seen) {
                return not_run((NotRunClass::Infra, format!("the server: {why}")), held);
            }
        }
        let why = format!(
            "wicked-core: the server did not listen on 127.0.0.1:{port} within {READY_WAIT_S} s{}",
            exited
                .flatten()
                .map_or(String::new(), |c| format!(" (it exited {c})"))
        );
        for c in &spec.cases {
            cases.push(CaseRaw {
                id: c.id.clone(),
                outcome: CaseOutcome::Fail,
                exit: None,
                duration_ms: 0,
                tap: None,
                stdout_tail: String::new(),
                stderr_tail: why.clone(),
                log_refs: Vec::new(),
            });
        }
        emit(&format!("QE acceptance: {why}; every case fails"));
    } else {
        let url = format!("http://127.0.0.1:{port}");
        // Once the server's exec has ended: `Some(reason)` when its stream was lost (its exit is
        // not the server's own), read once.
        let mut serve_lost: Option<Option<String>> = None;
        for c in &spec.cases {
            let mut case = run_case(floor, c, &url, factor, stop, deadline);
            if matches!(case.outcome, CaseOutcome::Fail | CaseOutcome::TimedOut) {
                if let Some(seen) = held.exited() {
                    let lost = serve_lost.get_or_insert_with(|| floor.served_exit_lost(seen));
                    if let Some(why) = lost {
                        // The server's exec went from under the case: not the work's failure.
                        case.outcome = CaseOutcome::NotRun {
                            class: NotRunClass::Infra,
                            reason: format!("the server: {why}"),
                        };
                    }
                }
            }
            emit(&format!(
                "QE acceptance: case {} {}",
                case.id,
                match &case.outcome {
                    CaseOutcome::Pass => "passed".to_string(),
                    CaseOutcome::Fail => format!(
                        "failed (exit {})",
                        case.exit.map_or("?".to_string(), |e| e.to_string())
                    ),
                    CaseOutcome::TimedOut => "timed out".to_string(),
                    CaseOutcome::NotRun { reason, .. } => format!("did not run: {reason}"),
                }
            ));
            cases.push(case);
        }
    }
    RawRun {
        runner: None,
        not_run: None,
        serve: held.end(ready),
        cases,
    }
}

/// One case in `cases`, run once: the engine's argv, the server's URL, its bound (`timeout_s` x the
/// host-load factor, cut by the pass's budget), then `after_case`, then the TAP gate.
fn run_case(
    floor: &ChecksFloor,
    c: &crate::qe_acceptance::cases::CaseSpec,
    url: &str,
    factor: f64,
    stop: Option<&FloorStop>,
    deadline: Instant,
) -> CaseRaw {
    let mut raw = CaseRaw {
        id: c.id.clone(),
        outcome: CaseOutcome::Fail,
        exit: None,
        duration_ms: 0,
        tap: None,
        stdout_tail: String::new(),
        stderr_tail: String::new(),
        log_refs: Vec::new(),
    };
    let not_run = |class: NotRunClass, reason: String| CaseOutcome::NotRun { class, reason };
    if let Some(why) = stop.and_then(FloorStop::reason) {
        raw.outcome = not_run(NotRunClass::Cancelled, cancelled(why).1);
        return raw;
    }
    let Some(left) = deadline.checked_duration_since(Instant::now()) else {
        raw.outcome = not_run(
            NotRunClass::Budget,
            "the pass's budget ran out before this case".into(),
        );
        return raw;
    };
    let bound = Duration::from_secs_f64(c.timeout_s as f64 * factor);
    let argv: Vec<String> = [
        "node",
        "--disable-sigusr1",
        "--test",
        "--test-reporter=tap",
        &format!("{}/{}", crate::k8s::render::ACCEPT_DIR, c.file),
    ]
    .map(String::from)
    .to_vec();
    let ran = floor
        .case_command(
            CASES_CWD,
            &[("ACCEPT_URL".to_string(), url.to_string())],
            &argv,
        )
        .and_then(|cmd| run_cmd(cmd, bound.min(left), stop, Some(&argv[4])));
    let ran = match ran {
        Ok(r) => r,
        Err(e) => {
            raw.outcome = not_run(NotRunClass::Infra, e);
            return raw;
        }
    };
    raw.duration_ms = ran.ms;
    raw.stdout_tail = tail(&ran.out, TAIL);
    raw.stderr_tail = tail(&ran.err, TAIL);
    // A cancel or the budget ends the pass here: no later case runs, and the pod goes with the
    // floor, so its reads are skipped.
    if let Some(why) = ran.stopped {
        raw.outcome = not_run(NotRunClass::Cancelled, cancelled(why).1);
        return raw;
    }
    if ran.timed_out && bound > left {
        raw.outcome = not_run(
            NotRunClass::Budget,
            "the pass's budget ran out during this case".into(),
        );
        return raw;
    }
    let after = floor.after_case(ran.code);
    raw.outcome = if let Some(why) = after {
        not_run(NotRunClass::Infra, why)
    } else if ran.timed_out {
        CaseOutcome::TimedOut
    } else {
        match ran.code {
            None => not_run(
                NotRunClass::Infra,
                "the case's exec ended with no exit code".into(),
            ),
            Some(0) if !ran.complete => not_run(
                NotRunClass::Infra,
                "the case's output was not read to its end".into(),
            ),
            Some(0) => {
                raw.exit = Some(0);
                let out = String::from_utf8_lossy(&ran.out);
                raw.tap = tap_summary(&out);
                match gate(raw.tap, ran.registered) {
                    Ok(()) => CaseOutcome::Pass,
                    Err(rule) => not_run(NotRunClass::Defective, format!("case defective: {rule}")),
                }
            }
            Some(code) => {
                raw.exit = Some(code);
                raw.tap = tap_summary(&String::from_utf8_lossy(&ran.out));
                CaseOutcome::Fail
            }
        }
    };
    raw
}

/// What one bounded exec observed.
struct Ran {
    /// kubectl's exit code; `None` when it was cut (bound, stop) or ended by a signal.
    code: Option<i32>,
    timed_out: bool,
    stopped: Option<&'static str>,
    out: Vec<u8>,
    err: Vec<u8>,
    /// Both outputs were read to their end, with no read error.
    complete: bool,
    /// The registered test points counted on the whole of stdout (a case only).
    registered: usize,
    ms: u64,
}

/// A pipe drained on its own thread, keeping its last bytes only.
struct Drain {
    buf: Arc<Mutex<Vec<u8>>>,
    /// Sends whether the pipe was read to its end with no error, and the registered test points
    /// counted on it.
    done: mpsc::Receiver<(bool, usize)>,
    keep: usize,
}

fn drain(pipe: Option<Box<dyn Read + Send>>, keep: usize, points_of: Option<String>) -> Drain {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let (tx, done) = mpsc::channel();
    let b = buf.clone();
    std::thread::spawn(move || {
        let mut clean_end = true;
        let mut points = points_of.map(|file| Points {
            file,
            line: Vec::new(),
            n: 0,
        });
        if let Some(mut p) = pipe {
            let mut chunk = [0u8; 8192];
            loop {
                match p.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        if let Some(p) = points.as_mut() {
                            p.feed(&chunk[..n]);
                        }
                        let mut g = b.lock().unwrap_or_else(|e| e.into_inner());
                        g.extend_from_slice(&chunk[..n]);
                        if g.len() > 2 * keep {
                            let cut = g.len() - keep;
                            g.drain(..cut);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => {
                        clean_end = false;
                        break;
                    }
                }
            }
        }
        let n = points.map_or(0, |mut p| {
            p.end_line();
            p.n
        });
        let _ = tx.send((clean_end, n));
    });
    Drain { buf, done, keep }
}

impl Drain {
    /// What was read, waiting at most `wait` for the end of the stream, whether the stream was
    /// read to its end with no error, and the registered test points counted on it.
    fn take(&self, wait: Duration) -> (Vec<u8>, bool, usize) {
        let (complete, points) = self.done.recv_timeout(wait).unwrap_or((false, 0));
        let g = self.buf.lock().unwrap_or_else(|e| e.into_inner());
        (
            g[g.len().saturating_sub(self.keep)..].to_vec(),
            complete,
            points,
        )
    }
}

/// Spawn `cmd` in its own process group, both outputs drained (stdout's registered test points of
/// the case file `points_of` counted).
fn spawn(
    mut cmd: Command,
    out_keep: usize,
    points_of: Option<&str>,
) -> Result<(Child, Drain, Drain), String> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("kubectl could not start: {e}"))?;
    let out = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        out_keep,
        points_of.map(str::to_string),
    );
    let err = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        ERR_KEEP,
        None,
    );
    Ok((child, out, err))
}

/// End `child` and its process group (kubectl and anything it started).
fn kill(child: &mut Child) {
    #[cfg(unix)]
    // SAFETY: killpg on the child's own process group (pgid == its pid, set at spawn).
    unsafe {
        libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
    }
    #[cfg(not(unix))]
    let _ = child.kill();
    let _ = child.wait();
}

/// Run `cmd` to its end, at most `limit`, ended early by the run's `stop`; `points_of`: the case
/// file whose registered test points its stdout carries.
fn run_cmd(
    cmd: Command,
    limit: Duration,
    stop: Option<&FloorStop>,
    points_of: Option<&str>,
) -> Result<Ran, String> {
    let t0 = Instant::now();
    let (mut child, out, err) = spawn(cmd, OUT_KEEP, points_of)?;
    let (mut timed_out, mut stopped) = (false, None);
    let code = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s.code(),
            Ok(None) => {}
            Err(_) => {
                kill(&mut child);
                break None;
            }
        }
        if t0.elapsed() >= limit {
            timed_out = true;
            kill(&mut child);
            break None;
        }
        if let Some(why) = stop.and_then(FloorStop::reason) {
            stopped = Some(why);
            kill(&mut child);
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let grace = Duration::from_secs(5);
    let (out, out_done, registered) = out.take(grace);
    let (err, err_done, _) = err.take(grace);
    Ok(Ran {
        code,
        timed_out,
        stopped,
        out,
        err,
        complete: out_done && err_done,
        registered,
        ms: t0.elapsed().as_millis() as u64,
    })
}

/// The served process: kubectl's exec of it, held until the pass ends.
struct Held {
    child: Child,
    out: Drain,
    err: Drain,
}

fn hold(cmd: Command) -> Result<Held, String> {
    let (child, out, err) = spawn(cmd, ERR_KEEP, None)?;
    Ok(Held { child, out, err })
}

impl Held {
    /// `Some(its exit code)` once its exec has ended (`Some(None)`: ended by a signal).
    fn exited(&mut self) -> Option<Option<i32>> {
        self.child.try_wait().ok().flatten().map(|s| s.code())
    }

    /// The server as the pass saw it; its exec is ended (the pod goes with the floor).
    fn end(mut self, ready: bool) -> ServeRaw {
        let exit = match self.child.try_wait() {
            Ok(Some(s)) => s.code(),
            _ => {
                kill(&mut self.child);
                None
            }
        };
        let wait = Duration::from_secs(2);
        ServeRaw {
            ready,
            exit,
            stdout_tail: tail(&self.out.take(wait).0, TAIL),
            stderr_tail: tail(&self.err.take(wait).0, TAIL),
        }
    }
}

impl Drop for Held {
    /// An unwind before `end` still ends the served exec's process group.
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            kill(&mut self.child);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (core#2149) The wait for quota headroom polls on a schedule: 2 s, doubling, at most 30 s,
    /// so a 15-minute window holds at most 34 attempts; less than the reserve left holds none.
    #[test]
    fn the_quota_wait_backs_off_to_30_s_and_stays_bounded_2149() {
        let gaps: Vec<u64> = (0..8).map(|n| quota_gap(n).as_secs()).collect();
        assert_eq!(gaps, [2, 4, 8, 16, 30, 30, 30, 30]);
        assert_eq!(quota_gap(u32::MAX), QUOTA_GAP_MAX);
        // Attempts at 0 s and after each full gap until the window's end, the last one at it.
        let window = RUN_RESERVE.as_secs();
        let (mut t, mut attempts, mut n) = (0, 1, 0);
        while t < window {
            t = (t + quota_gap(n).as_secs()).min(window);
            attempts += 1;
            n += 1;
        }
        assert_eq!(attempts, 34);
        let now = Instant::now();
        assert!(quota_until(now + BUDGET) > now + Duration::from_secs(14 * 60));
        assert!(quota_until(now + Duration::from_secs(60)) <= Instant::now());
    }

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

        // The budget cuts a running case: that case and every later one are `not_run` (budget).
        let mut f = Fake::new(&spec, &[]);
        f.set("sleep-a.mjs", "300");
        let t0 = Instant::now();
        let raw = f.pass_until(&spec, t0 + std::time::Duration::from_secs(15));
        // The cut is the budget's, not the case's own bound (60 s x the load factor).
        assert!(
            t0.elapsed() < std::time::Duration::from_secs(40),
            "{:?}",
            t0.elapsed()
        );
        if raw.not_run.is_some() {
            // Only a host too loaded to finish the fake's setup in 15 s ends the pass before its
            // cases: then no case ran.
            assert_eq!(
                raw.not_run.as_ref().map(|n| n.0),
                Some(NotRunClass::Budget),
                "{raw:?}"
            );
            assert!(t0.elapsed() >= std::time::Duration::from_secs(15));
            assert_eq!(f.case_runs("a.mjs"), 0);
        } else {
            assert_eq!(raw.cases.len(), 2, "{raw:?}");
            for c in &raw.cases {
                let (class, why) = not_run(&c.outcome).unwrap_or_else(|| panic!("{c:?}"));
                assert_eq!(class, NotRunClass::Budget, "{c:?}");
                assert!(why.contains("budget"), "{why}");
            }
            assert_eq!(f.case_runs("a.mjs"), 1, "the cut case ran once");
            // The cut ends the pass: no after-case reads on a pod that is going.
            assert!(
                f.calls()
                    .iter()
                    .all(|c| !(c.starts_with("exec cases sh") && c.contains("kill -9 -1"))),
                "{:#?}",
                f.calls()
            );
        }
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
        // (steer, its value, kubectl's exit for case a, the rule): both directions of a lost or
        // mismatched rc, a false pass (exit 0, rc 1) and a false fail (exit 1, rc 0 or none).
        for (steer, value, exit, rule) in [
            ("oomin-a.mjs", "cases", "0", "ran out of memory"),
            ("lose-a.mjs", "", "0", "exec stream was lost"),
            ("lose-a.mjs", "", "1", "exec stream was lost"),
            ("rcmismatch-a.mjs", "0", "1", "exec stream was lost"),
            ("rcmismatch-a.mjs", "1", "0", "exec stream was lost"),
        ] {
            let mut f = Fake::new(&spec, &[]);
            f.set("tap-a.mjs", &tap(1, 1, 0, 0));
            f.set("tap-b.mjs", &tap(1, 1, 0, 0));
            f.set(steer, value);
            f.set("exit-a.mjs", exit);
            let steer = format!("{steer}={value} exit {exit}");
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
        // (R-A r2) An OOM count that cannot be read is no proof that nothing was killed: the pod
        // gives no more evidence.
        let mut f = Fake::new(&spec, &[]);
        f.set("tap-a.mjs", &tap(1, 1, 0, 0));
        f.set("tap-b.mjs", &tap(1, 1, 0, 0));
        f.set("oomjunk-a.mjs", "cases");
        let raw = f.pass(&spec);
        for c in &raw.cases {
            let (class, _) = not_run(&c.outcome).unwrap_or_else(|| panic!("{c:?}"));
            assert_eq!(class, NotRunClass::Infra, "{c:?}");
        }
        assert!(
            not_run(&raw.cases[0].outcome)
                .unwrap()
                .1
                .contains("OOM kill count"),
            "{raw:?}"
        );
        assert_eq!(f.case_runs("b.mjs"), 0);

        let mut f = Fake::new(&spec, &[]);
        f.set("changed", "");
        let raw = f.pass(&spec);
        let (class, why) = raw.not_run.clone().unwrap_or_else(|| panic!("{raw:?}"));
        assert_eq!(class, NotRunClass::Infra);
        assert!(why.contains("changed tracked files"), "{why}");
        assert_eq!(f.case_runs("a.mjs") + f.case_runs("b.mjs"), 0);
    }
}
