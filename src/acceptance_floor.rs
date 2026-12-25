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
//! TAP summary shows at least one test and none skipped, todo or cancelled. Once every case has run,
//! the engine stops the server, proves its own stand-in (every request answered `200` with the same
//! fixed text) in its place, and runs each case that passed once more (its negative control,
//! core#2143). A case a test of which still passed, or that exited 0, runs once more against a
//! second stand-in (`500`, its own text), put in place as the first was. The pass stands only when
//! the control against the first exited non-zero, was read to its end and every test of it failed,
//! or no test passed against both (tests matched by their TAP name paths; where what passed cannot
//! be matched that way the case is unproven, `not_run`, unless every test failed against the
//! second); each control starts on an emptied HOME and tmp. No step is retried, save the pod's
//! start when the run's quota refuses it (core#2149: waited out while more than [`RUN_RESERVE`] of
//! the budget is left), and the pass has one wall budget. The pod, then the ConfigMap, go when the
//! floor is dropped.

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
/// How much of a case's TAP is kept for its test list: its output without the lines its tests print.
const LIST_KEEP: usize = 1024 * 1024;
/// How much of any stderr, or of the server's output, is kept.
const ERR_KEEP: usize = 4 * 1024;
/// The tails a record carries (DES v3 §3.4).
const TAIL: usize = 256;
/// (core#2143) Run by node in `cases` before each negative control: empties the case's HOME (node's
/// `os.homedir()`: the container's, the one each case sees) and each argv dir, so the control does
/// not start on what the real run, or an earlier control, left there (R-B #2155). Every dir is
/// checked before anything goes: exit 2 on a relative path or one that resolves to `/`, 1 on one
/// that is not there. A dir under one is made writable first (a case may leave one read-only); a
/// link is removed, never followed.
const FRESH: &str = "const fs=require('node:fs'),os=require('node:os'),path=require('node:path');\
const ds=[os.homedir(),...process.argv.slice(1)].map(d=>{if(!path.isAbsolute(d)){process.exit(2)}\
const r=fs.realpathSync(d);if(r==='/'){process.exit(2)}return r});\
const open=p=>{if(fs.lstatSync(p).isDirectory()){fs.chmodSync(p,0o700);\
for(const e of fs.readdirSync(p)){open(path.join(p,e))}}};\
for(const d of ds){for(const e of fs.readdirSync(d)){const p=path.join(d,e);open(p);\
fs.rmSync(p,{recursive:true,force:true})}}";
/// (core#2143) The negative control's stand-ins, run by node in `checks` in place of the stopped
/// server: listen on `127.0.0.1:<argv[1]>` and answer every request at once (its body drained, not
/// awaited) with status `<argv[2]>` (`200`, then `500` for a second phase), `text/plain`, one fixed
/// marker line naming that status that no server under test answers. A port not yet released by
/// the stopped server is retried for 3 s. Only `node:http`.
const STAND_IN: &str = "const port=Number(process.argv[1]);const code=Number(process.argv[2]);\
const b='wicked-core negative control '+code+': not the server under test\\n';\
const end=Date.now()+3000;const s=require('node:http').createServer((q,r)=>{q.resume();\
r.writeHead(code,{'content-type':'text/plain'}).end(b)});const l=()=>s.listen(port,'127.0.0.1');\
s.on('error',e=>{if(e.code==='EADDRINUSE'&&Date.now()<end){setTimeout(l,100)}else{throw e}});l();";
/// A stand-in's proof, run by node in `cases`: GET `127.0.0.1:<argv[1]>/` every 250 ms, each
/// attempt cut at 1 s (a wall timer) or past the marker's length; exit 0 on status `<argv[2]>` with
/// exactly that stand-in's marker, [`NOT_STAND_IN`] at 10 s.
const STAND_IN_PROBE: &str = "const http=require('node:http');const port=Number(process.argv[1]);\
const code=Number(process.argv[2]);\
const want='wicked-core negative control '+code+': not the server under test\\n';\
setTimeout(()=>process.exit(4),10000);const go=()=>{let done=false;\
const again=()=>{if(!done){done=true;setTimeout(go,250)}};const q=http.get({host:'127.0.0.1',\
port,path:'/',agent:false},r=>{let t='';r.setEncoding('utf8');r.on('data',c=>{t+=c;\
if(t.length>want.length)q.destroy()});r.on('end',()=>{if(r.statusCode===code&&t===want){\
process.exit(0)}});r.on('error',()=>{})});const k=setTimeout(()=>q.destroy(),1000);\
q.on('error',()=>{});q.on('close',()=>{clearTimeout(k);again()})};go();";
/// The stand-in probe's exit when the port never answered as the stand-in.
const NOT_STAND_IN: i32 = 4;
/// The bound of the stop step and of the stand-in probe.
const STOP_LIMIT: Duration = Duration::from_secs(60);
/// How long the server's exec has, after the stop, to show that it ended.
const SERVE_END: Duration = Duration::from_secs(10);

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

/// The source of the acceptance floor's install check: the container floor resolves a lockfile
/// only for an install of this source (core#2159).
pub(crate) const INSTALL_SOURCE: &str = "acceptance.json dir";

/// The checks the floor is prepared for: the install at the manifest's `dir`, each `prepare`, and
/// the server (the image must hold every tool they name). The install is always `npm ci`: the
/// floor serves it from the `node_modules` its fill made from the tree's lockfile or, with none
/// there, from the one the engine resolved (core#2159).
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
        INSTALL_SOURCE,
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

/// (core#2143) A control's tests, each its name path (the names of the points it sits in, then its
/// own) and whether it passed.
type Tests = Vec<(Vec<String>, bool)>;

/// (core#2143) The tests (not suites: a point whose YAML says `type: 'suite'`) node's TAP reporter
/// listed in `out`. A point closes after the points nested in it, so each one's path comes from the
/// points that close it, never from a `# ` line (a test's own output is printed as one). Each point's
/// YAML block (`---` to `...`) is skipped whole, so an error message cannot add a point. `None`
/// unless every nested point is closed, every block ends, and the list accounts for exactly the
/// `tests` its summary counts.
fn tap_tests(out: &str, tests: u32) -> Option<Tests> {
    let lines: Vec<&str> = out.lines().collect();
    // Per depth, the tests met whose enclosing point has not closed yet.
    let mut open: Vec<Tests> = vec![Tests::new()];
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        i += 1;
        let body = l.trim_start_matches(' ');
        let indent = l.len() - body.len();
        let (ok, rest) = match (body.strip_prefix("ok "), body.strip_prefix("not ok ")) {
            (Some(r), _) => (true, r),
            (_, Some(r)) => (false, r),
            _ => continue,
        };
        let Some((n, name)) = rest.split_once(" - ") else {
            continue;
        };
        if !indent.is_multiple_of(4) || n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let yaml = " ".repeat(indent + 2);
        let (start, end) = (format!("{yaml}---"), format!("{yaml}..."));
        let mut suite = false;
        if lines.get(i).is_some_and(|y| y.trim_end() == start) {
            i += 1;
            loop {
                let y = lines.get(i)?;
                i += 1;
                if y.trim_end() == end {
                    break;
                }
                suite |= y
                    .strip_prefix(&yaml)
                    .is_some_and(|r| r.trim_end() == "type: 'suite'");
            }
        }
        let depth = indent / 4;
        if open.len() < depth + 2 {
            open.resize(depth + 2, Tests::new());
        }
        let name = name.split(" # ").next().unwrap_or(name).to_string();
        let inner = std::mem::take(&mut open[depth + 1]);
        for (mut p, k) in inner {
            p.insert(0, name.clone());
            open[depth].push((p, k));
        }
        if !suite {
            open[depth].push((vec![name], ok));
        }
    }
    if open[1..].iter().any(|t| !t.is_empty()) {
        return None;
    }
    let got = std::mem::take(&mut open[0]);
    (got.len() == tests as usize).then_some(got)
}

/// (core#2143, R-B #2155) After both stand-ins: `None` when every test that passed against one
/// stand-in failed against the other. Tests are matched by place when both runs list the same name
/// paths in the same order (node lists tests as the file registers them), so a duplicate name is no
/// obstacle (core#2156); otherwise by a name path that is there once in each run. A matched test that
/// passed against both makes the case defective, named. When what passed cannot be matched (a list
/// not read whole, an exit 0 with no passing test, a duplicate name, a name in only one run) nothing
/// is proven either way: `not_run` (infra), which makes a reviewer's PASS inconclusive
/// (`cases::fold`), never defective and never a pass (coord 2026-12-09T04:20Z). `why`: the second
/// control's.
fn passed_both(
    first: Option<&Tests>,
    second: Option<&Tests>,
    why: &str,
) -> Option<(NotRunClass, String)> {
    let unproven = |cause: &str| {
        Some((
            NotRunClass::Infra,
            format!(
                "its negative control: unproven ({cause}): a test passed against each of the \
                 engine's two stand-ins (200, then 500), and what passed could not be matched to \
                 one test of the same name in each run; {why}"
            ),
        ))
    };
    let (Some(a), Some(b)) = (first, second) else {
        return unproven("a test list not read whole");
    };
    let count = |l: &Tests, p: &[String]| l.iter().filter(|(q, _)| q == p).count();
    let matched = |p: &[String]| count(a, p) == 1 && count(b, p) == 1;
    let same_list = a.iter().map(|(p, _)| p).eq(b.iter().map(|(p, _)| p));
    let both = if same_list {
        a.iter().zip(b).find(|(x, y)| x.1 && y.1).map(|(x, _)| x)
    } else {
        a.iter()
            .find(|(p, ok)| *ok && matched(p) && b.iter().any(|(q, ok)| *ok && q == p))
    };
    if let Some((p, _)) = both {
        // The verdict first, the name after it and at most NAME_MAX bytes: the record keeps 300
        // chars of a reason (R-A #2155).
        const NAME_MAX: usize = 100;
        let mut name = clean(&p.join(" > "), NAME_MAX);
        while name.len() > NAME_MAX {
            name.pop();
        }
        return Some((
            NotRunClass::Defective,
            format!(
                "case defective: against stand-ins that answer every request with the same fixed \
                 text, with 200 and then with 500, a test passed against both: \"{name}\""
            ),
        ));
    }
    if !a.iter().any(|(_, ok)| *ok) || !b.iter().any(|(_, ok)| *ok) {
        return unproven("an exit 0 with no passing test");
    }
    if same_list {
        return None;
    }
    let blind: Vec<&Vec<String>> = a
        .iter()
        .chain(b)
        .filter(|(p, ok)| *ok && !matched(p))
        .map(|(p, _)| p)
        .collect();
    if blind.iter().any(|p| count(a, p) > 1 || count(b, p) > 1) {
        return unproven("a duplicate test name");
    }
    if !blind.is_empty() {
        return unproven("a test name in only one run");
    }
    None
}

/// The most bytes of one output line [`Points`] looks at: a test point's lead is short.
const LINE_KEEP: usize = 4096;

/// Counts a case's registered test points and keeps its test list as its stdout streams, so output
/// past the kept tail (a long diagnostic after the last test) cannot hide them.
struct Points {
    file: String,
    line: Vec<u8>,
    n: usize,
    /// The output without its `#` lines (node prints a test's own output as those), which
    /// [`tap_tests`] reads; `None` once it is past [`LIST_KEEP`].
    list: Option<String>,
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
        let line = String::from_utf8_lossy(&self.line);
        if registered_point(&line, &self.file) {
            self.n += 1;
        }
        if !line.starts_with('#') {
            self.list = self
                .list
                .take()
                .filter(|l| l.len() + line.len() < LIST_KEEP)
                .map(|l| l + &line + "\n");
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
            // The install is the builder's manifest (and lockfile); a prepare is the QE executor's
            // declaration.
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
    // The controls stop the server first, while its exec is still held (R-A r2).
    let stopped = controls(
        floor,
        root,
        spec,
        (&mut cases, &mut held),
        factor,
        stop,
        emit,
        deadline,
    );
    let mut serve = held.end(ready);
    if let Some(exit) = stopped {
        // The record shows the server as the cases saw it, not the engine's stop.
        serve.exit = exit;
    }
    RawRun {
        runner: None,
        not_run: None,
        serve,
        cases,
    }
}

/// (core#2143) The negative controls, once every case has run against the server: the server is
/// stopped (a no-op check in `checks`, whose wrapper ends every process there), the engine's
/// stand-in (every request `200`, a fixed text) is started on its port and proven in place from
/// `cases`, then each case that passed runs once more with the same argv and `ACCEPT_URL`. A case
/// a test of which still passed (or that exited 0) runs again against a second stand-in (`500`,
/// started and proven the same way after the first is stopped): it keeps the pass when no test
/// passed against both ([`passed_both`]), is defective when a matched test did, and is
/// unproven (`not_run`, infra) when what passed cannot be matched. Each control starts on an emptied
/// HOME and tmp. A control that shows neither makes its case `not_run`, never `fail`. Returns the
/// server's exit as of the stop, when the engine stopped it.
#[allow(clippy::too_many_arguments)]
fn controls(
    floor: &ChecksFloor,
    root: &Path,
    spec: &AcceptanceSpec,
    (cases, serve): (&mut [CaseRaw], &mut Held),
    factor: f64,
    stop: Option<&FloorStop>,
    emit: &DeltaSink,
    deadline: Instant,
) -> Option<Option<i32>> {
    let passed: Vec<usize> = (0..cases.len())
        .filter(|&i| cases[i].outcome == CaseOutcome::Pass)
        .collect();
    if passed.is_empty() {
        return None;
    }
    let before = serve.exited().flatten();
    let say = |case: &CaseRaw, held: &str| {
        emit(&format!(
            "QE acceptance: case {} {}",
            case.id,
            match &case.outcome {
                CaseOutcome::NotRun { reason, .. } => format!("did not run: {reason}"),
                _ => format!("held its negative control: {held}"),
            }
        ))
    };
    let url = format!("http://127.0.0.1:{}", spec.serve.port);
    let bound = |i: usize| Duration::from_secs_f64(spec.cases[i].timeout_s as f64 * factor);
    let mut again = Vec::new();
    let mut lost = None;
    let mut first = stand_in(
        floor,
        root,
        spec,
        (serve, "the server's exec"),
        200,
        stop,
        deadline,
    );
    for &i in &passed {
        let got = match &mut first {
            Ok(held) => controlled(
                floor,
                &spec.cases[i],
                &url,
                bound(i),
                held,
                (false, &mut lost),
                stop,
                deadline,
            ),
            Err((class, reason)) => Control::End(CaseOutcome::NotRun {
                class: *class,
                reason: reason.clone(),
            }),
        };
        match got {
            Control::Passed(_, tests) => again.push((i, tests)),
            Control::Held => cases[i].outcome = CaseOutcome::Pass,
            Control::End(o) => cases[i].outcome = o,
        }
        if !again.iter().any(|(j, _)| *j == i) {
            say(&cases[i], "every test failed against the stand-in");
        }
    }
    if again.is_empty() {
        return Some(before);
    }
    let Ok(mut first) = first else {
        return Some(before);
    };
    let mut second = stand_in(
        floor,
        root,
        spec,
        (&mut first, "the first stand-in's exec"),
        500,
        stop,
        deadline,
    );
    for (i, first_tests) in again {
        let got = match &mut second {
            Ok(held) => controlled(
                floor,
                &spec.cases[i],
                &url,
                bound(i),
                held,
                (true, &mut lost),
                stop,
                deadline,
            ),
            Err((class, reason)) => Control::End(CaseOutcome::NotRun {
                class: *class,
                reason: reason.clone(),
            }),
        };
        let mut held = "every test failed against the second stand-in (500)";
        cases[i].outcome = match got {
            Control::Passed(why, tests) => {
                match passed_both(first_tests.as_ref(), tests.as_ref(), &why) {
                    Some((class, reason)) => CaseOutcome::NotRun { class, reason },
                    None => {
                        held = "no test passed against both stand-ins";
                        CaseOutcome::Pass
                    }
                }
            }
            Control::Held => CaseOutcome::Pass,
            Control::End(o) => o,
        };
        say(&cases[i], held);
    }
    Some(before)
}

/// What a negative control showed.
enum Control {
    /// Every test failed, the exit was non-zero, and the gate's other rules held.
    Held,
    /// A test passed, or the case exited 0: why, for the record, and its tests when its output
    /// listed every one.
    Passed(String, Option<Tests>),
    /// Anything else: the case's outcome as it stands.
    End(CaseOutcome),
}

/// One case's control against a held stand-in (the second when `second`): a stand-in that ended
/// before or during it makes a held, passed or case-defective control no evidence; the run's stop
/// and the budget still name their own end.
#[allow(clippy::too_many_arguments)]
fn controlled(
    floor: &ChecksFloor,
    c: &crate::qe_acceptance::cases::CaseSpec,
    url: &str,
    bound: Duration,
    standin: &mut Held,
    (second, lost): (bool, &mut Option<()>),
    stop: Option<&FloorStop>,
    deadline: Instant,
) -> Control {
    // The run's stop, then the budget, then the stand-in's end.
    let ended = |when: &str| {
        let (class, reason) = match (
            stop.and_then(FloorStop::reason),
            deadline.checked_duration_since(Instant::now()),
        ) {
            (Some(why), _) => cancelled(why),
            (None, None) => (
                NotRunClass::Budget,
                format!("the pass's budget ran out {when} this case's negative control"),
            ),
            (None, Some(_)) => (
                NotRunClass::Infra,
                format!(
                    "its negative control: the engine's {} for the server stopped",
                    if second {
                        "second stand-in"
                    } else {
                        "stand-in"
                    }
                ),
            ),
        };
        Control::End(CaseOutcome::NotRun { class, reason })
    };
    if standin.exited().is_some() {
        return ended("before");
    }
    match control(floor, c, url, bound, (second, lost), stop, deadline) {
        Control::Held
        | Control::Passed(..)
        | Control::End(CaseOutcome::NotRun {
            class: NotRunClass::Defective,
            ..
        }) if standin.exited().is_some() => ended("during"),
        got => got,
    }
}

/// Stop the occupant of the server's port (the server, or the first stand-in) and put the engine's
/// stand-in answering `status` in its place, proven by its answer from `cases`: the held stand-in,
/// or the class and reason every case it was for takes.
fn stand_in(
    floor: &ChecksFloor,
    root: &Path,
    spec: &AcceptanceSpec,
    (occupant, named): (&mut Held, &str),
    status: u16,
    stop: Option<&FloorStop>,
    deadline: Instant,
) -> Result<Held, (NotRunClass, String)> {
    let which = if status == 200 {
        "stand-in"
    } else {
        "second stand-in (500)"
    };
    let lead = format!(
        "the engine could not put its {which} in place of the server for the negative control"
    );
    let before = format!("the {which} for the negative control was in place");
    let port = spec.serve.port.to_string();
    let status = status.to_string();
    let ready = || {
        if let Some(why) = stop.and_then(FloorStop::reason) {
            return Err(cancelled(why));
        }
        deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| over_budget(&before))
    };
    let infra = |e: String| (NotRunClass::Infra, format!("{lead}: {e}"));
    let checks = |name: &str, argv: &[&str]| {
        let argv: Vec<String> = argv.iter().map(|a| a.to_string()).collect();
        floor
            .command(Tree::Head, root, name, "", &argv, &[])
            .map_err(infra)
    };
    let ran = |r: Ran, left: Duration| match r.stopped {
        Some(why) => Err(cancelled(why)),
        None if r.timed_out && left < STOP_LIMIT => Err(over_budget(&before)),
        None => Ok(r),
    };
    // The stop: the wrapper's `kill -9 -1` after `true` ends every process in `checks`. Only its
    // `0` shows the wrapper got that far (a `cd` refused first exits 126), and only the occupant's
    // exec ending shows it went (R-A #2155).
    let left = ready()?;
    let cmd = checks("stop-port", &["true"])?;
    let stopped = ran(
        run_cmd(cmd, STOP_LIMIT.min(left), stop, None).map_err(infra)?,
        left,
    )?;
    match (stopped.timed_out, stopped.code) {
        (false, Some(0)) => {}
        (true, _) => return Err(infra("its stop ran past its bound".into())),
        (false, Some(c)) => return Err(infra(format!("its stop exited {c}"))),
        (false, None) => return Err(infra("its stop ended with no exit code".into())),
    }
    ready()?;
    let gone_by = (Instant::now() + SERVE_END).min(deadline);
    while occupant.exited().is_none() {
        ready()?;
        if Instant::now() >= gone_by {
            return Err(infra(format!("{named} did not end after its stop")));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    ready()?;
    let held = hold(checks(
        "stand-in",
        &["node", "-e", STAND_IN, &port, &status],
    )?)
    .map_err(infra)?;
    let left = ready()?;
    let probe = floor
        .cases_exec(&[
            "node",
            "--disable-sigusr1",
            "-e",
            STAND_IN_PROBE,
            &port,
            &status,
        ])
        .and_then(|c| run_cmd(c, STOP_LIMIT.min(left), stop, None))
        .map_err(infra)?;
    let probe = ran(probe, left)?;
    match (probe.timed_out, probe.code) {
        (false, Some(0)) => Ok(held),
        (true, _) => Err(infra("its probe ran past its bound".into())),
        (false, Some(NOT_STAND_IN)) => Err(infra(format!(
            "127.0.0.1:{port} never answered as the stand-in"
        ))),
        (false, Some(c)) => Err(infra(format!(
            "its probe exited {c}: {}",
            clean(&tail(&probe.err, 200), 200)
        ))),
        (false, None) => Err(infra("its probe ended with no exit code".into())),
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
    let argv = case_argv(c);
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

/// The engine's fixed argv for case `c`.
fn case_argv(c: &crate::qe_acceptance::cases::CaseSpec) -> Vec<String> {
    [
        "node",
        "--disable-sigusr1",
        "--test",
        "--test-reporter=tap",
        &format!("{}/{}", crate::k8s::render::ACCEPT_DIR, c.file),
    ]
    .map(String::from)
    .to_vec()
}

/// (core#2143) The negative control of case `c`, which passed: its argv, container, cwd and
/// `ACCEPT_URL` (`url`) once more, against a stand-in (the second when `second`), bounded by
/// `bound`, on an emptied HOME and tmp ([`FRESH`]). [`Control::Held`] only when it exited non-zero,
/// its output was read to its end and every test failed: none passed, skipped, todo or cancelled.
/// How many registered does not count: against an answering stand-in a file that dies before its
/// tests register died on the answer's content (R-B #2155), and not on a path the real run left.
/// `lost`: an emptying of an earlier control that may still run.
#[allow(clippy::too_many_arguments)]
fn control(
    floor: &ChecksFloor,
    c: &crate::qe_acceptance::cases::CaseSpec,
    url: &str,
    bound: Duration,
    (second, lost): (bool, &mut Option<()>),
    stop: Option<&FloorStop>,
    deadline: Instant,
) -> Control {
    let not_run =
        |class: NotRunClass, reason: String| Control::End(CaseOutcome::NotRun { class, reason });
    let defective = |why: String| {
        not_run(
            NotRunClass::Defective,
            if second {
                format!(
                    "case defective: against a second stand-in that answers every request 500 \
                     with the same fixed text, {why}"
                )
            } else {
                format!(
                    "case defective: against a stand-in that answers every request with the same \
                     fixed text, {why}"
                )
            },
        )
    };
    let infra = |why: String| not_run(NotRunClass::Infra, format!("its negative control: {why}"));
    if let Some(why) = stop.and_then(FloorStop::reason) {
        return not_run(NotRunClass::Cancelled, cancelled(why).1);
    }
    let Some(left) = deadline.checked_duration_since(Instant::now()) else {
        return not_run(
            NotRunClass::Budget,
            "the pass's budget ran out before this case's negative control".into(),
        );
    };
    // HOME and tmp emptied first: a fixed path the real run made there cannot fail the control.
    // An emptying cut or lost may still run in `cases` and delete what a later control makes:
    // then no later control runs (`lost`, R-A #2155).
    let lead = "the engine could not empty the case's HOME and tmp";
    if lost.is_some() {
        return infra(format!("{lead}: an earlier emptying did not end"));
    }
    let fresh = floor
        .cases_exec(&["node", "--disable-sigusr1", "-e", FRESH, CASES_CWD])
        .and_then(|cmd| run_cmd(cmd, STOP_LIMIT.min(left), stop, None));
    // The run's stop, then the budget, rank before how the emptying ended.
    if let Some(why) = stop.and_then(FloorStop::reason) {
        return not_run(NotRunClass::Cancelled, cancelled(why).1);
    }
    let Some(left) = deadline.checked_duration_since(Instant::now()) else {
        return not_run(
            NotRunClass::Budget,
            "the pass's budget ran out before this case's negative control".into(),
        );
    };
    match fresh {
        Err(e) => return infra(format!("{lead}: {e}")),
        Ok(r) => match (r.timed_out, r.code) {
            (false, Some(0)) => {}
            (false, Some(c)) => {
                let err = clean(&tail(&r.err, 200), 200);
                let err = if err.is_empty() {
                    String::new()
                } else {
                    format!(": {err}")
                };
                return infra(format!("{lead}: it exited {c}{err}"));
            }
            (true, _) | (false, None) => {
                *lost = Some(());
                return infra(format!(
                    "{lead}: it {}",
                    if r.timed_out {
                        "ran past its bound"
                    } else {
                        "ended with no exit code"
                    }
                ));
            }
        },
    }
    let argv = case_argv(c);
    let ran = floor
        .case_command(
            CASES_CWD,
            &[("ACCEPT_URL".to_string(), url.to_string())],
            &argv,
        )
        .and_then(|cmd| run_cmd(cmd, bound.min(left), stop, Some(&argv[4])));
    let ran = match ran {
        Ok(r) => r,
        Err(e) => return infra(e),
    };
    if let Some(why) = ran.stopped {
        return not_run(NotRunClass::Cancelled, cancelled(why).1);
    }
    if ran.timed_out && bound > left {
        return not_run(
            NotRunClass::Budget,
            "the pass's budget ran out during this case's negative control".into(),
        );
    }
    if let Some(why) = floor.after_case(ran.code) {
        return infra(why);
    }
    if ran.timed_out {
        return defective(format!(
            "it did not end within its bound ({} s)",
            bound.as_secs()
        ));
    }
    let Some(code) = ran.code else {
        return infra("its exec ended with no exit code".into());
    };
    if !ran.complete {
        return infra("its output was not read to its end".into());
    }
    let out = String::from_utf8_lossy(&ran.out);
    let Some(t) = tap_summary(&out) else {
        return defective("its output had no complete TAP summary".into());
    };
    let tests = || ran.list.as_ref().and_then(|l| tap_tests(l, t.tests));
    let got = if t.skipped > 0 || t.todo > 0 || t.cancelled > 0 {
        defective("a test was skipped, todo or cancelled".into())
    } else if t.pass > 0 {
        Control::Passed(
            format!("{} of its {} tests still passed", t.pass, t.tests),
            tests(),
        )
    } else if code == 0 {
        Control::Passed("it still exited 0".into(), tests())
    } else {
        Control::Held
    };
    // A stop, or the budget's end, seen once the control's after-reads ran (each REAP-bounded,
    // not by the budget): nothing more stands on this pod, and no control result is final past
    // its budget (R-A #2155 delta).
    match got {
        Control::Held | Control::Passed(..) => {
            if let Some(why) = stop.and_then(FloorStop::reason) {
                not_run(NotRunClass::Cancelled, cancelled(why).1)
            } else if Instant::now() >= deadline {
                not_run(
                    NotRunClass::Budget,
                    "the pass's budget ran out during this case's negative control".into(),
                )
            } else {
                got
            }
        }
        got => got,
    }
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
    /// The TAP that lists its tests, when it was kept whole (a case only).
    list: Option<String>,
    ms: u64,
}

/// A pipe drained on its own thread, keeping its last bytes only.
struct Drain {
    buf: Arc<Mutex<Vec<u8>>>,
    /// Sends whether the pipe was read to its end with no error, and the test points read on it.
    done: mpsc::Receiver<(bool, Option<Points>)>,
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
            list: Some(String::new()),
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
        if let Some(p) = points.as_mut() {
            p.end_line();
        }
        let _ = tx.send((clean_end, points));
    });
    Drain { buf, done, keep }
}

impl Drain {
    /// What was read, waiting at most `wait` for the end of the stream, whether the stream was
    /// read to its end with no error, and the test points read on it.
    fn take(&self, wait: Duration) -> (Vec<u8>, bool, Option<Points>) {
        let (complete, points) = self.done.recv_timeout(wait).unwrap_or((false, None));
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
    let (out, out_done, points) = out.take(grace);
    let (err, err_done, _) = err.take(grace);
    Ok(Ran {
        code,
        timed_out,
        stopped,
        out,
        err,
        complete: out_done && err_done,
        registered: points.as_ref().map_or(0, |p| p.n),
        list: points.and_then(|p| p.list),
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

    /// node's TAP output for a real case file (tests/fixtures/acceptance-tap/README.md).
    #[cfg(unix)]
    fn node_tap(name: &str) -> String {
        let p = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/acceptance-tap")
            .join(format!("node26-{name}.tap"));
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    }

    /// The index of the first call at or after `from` that ran `file` with the server's URL.
    #[cfg(unix)]
    fn run_at(calls: &[String], file: &str, from: usize) -> usize {
        use crate::checks_container::tests::acceptance_fake::*;
        let end = format!("wicked-argv {}", case_argv(file).join(" "));
        let url = format!(" /tmp /usr/bin/env -- ACCEPT_URL=http://127.0.0.1:{PORT} /bin/sh ");
        from + calls[from..]
            .iter()
            .position(|c| {
                c.starts_with("exec cases /bin/sh") && c.contains(&url) && c.ends_with(&end)
            })
            .unwrap_or_else(|| panic!("{file} after {from}: {calls:#?}"))
    }

    /// (core#2143, R-B #2155) A control's tests by name path, from node's own TAP: nested tests
    /// and their parent test count, suites do not, an escaped `#` stays in the name; a list that
    /// misses a counted test, or a point an error message prints, is no list. Unix only, as every
    /// row on the `node26-*.tap` fixtures: a Windows checkout ends their lines with CRLF.
    #[cfg(unix)]
    #[test]
    fn a_controls_tests_are_named_by_their_path_2143() {
        let nested = node_tap("nested-served");
        let t = tap_summary(&nested).unwrap();
        let got = tap_tests(&nested, t.tests).unwrap();
        let names: Vec<String> = got.iter().map(|(p, _)| p.join(" > ")).collect();
        assert_eq!(
            names,
            [
                "parent > child a",
                "parent > child b",
                "parent",
                "d > x",
                "d > e > y",
                r"a \# hash and \\ slash",
            ],
            "{got:?}"
        );
        assert!(got.iter().all(|(_, ok)| *ok));
        assert_eq!(tap_tests(&nested, t.tests + 1), None);
        let standin = node_tap("suite-standin500");
        let got = tap_tests(&standin, 2).unwrap();
        assert_eq!(
            got,
            [
                (vec!["s".to_string(), "strong".to_string()], false),
                (vec!["s".to_string(), "weak".to_string()], true),
            ]
        );
        // A failing test's error text that prints a point: its YAML is skipped whole.
        let forged = node_tap("health-standin500").replace(
            "  error: |-\n",
            "  error: |-\n    ok 2 - GET /health returns 200\n",
        );
        assert!(
            forged.contains("    ok 2 - GET /health returns 200\n"),
            "{forged}"
        );
        assert_eq!(
            tap_tests(&forged, 1),
            Some(vec![(vec!["GET /health returns 200".to_string()], false)])
        );
        // A test's own output, printed as `# ` lines (node 26 prints `console.log("Subtest: f")`
        // as `# Subtest: f` at the left edge), names no point (R-A #2155).
        let noisy = nested.replace(
            "    # Subtest: e\n",
            "# Subtest: forged\n# ok 9 - forged\n    # Subtest: e\n",
        );
        assert_ne!(noisy, nested);
        assert_eq!(tap_tests(&noisy, 6), tap_tests(&nested, 6));
        // A block with an unindented blank line, then a point in its error text: still skipped.
        let blank = node_tap("health-standin500").replace(
            "  error: |-\n",
            "  error: |-\n\n    ok 2 - GET /health returns 200\n",
        );
        assert_ne!(blank, node_tap("health-standin500"));
        assert_eq!(
            tap_tests(&blank, 1),
            Some(vec![(vec!["GET /health returns 200".to_string()], false)])
        );
        // A block that never ends, or a nested point nothing closes: no list.
        let open = node_tap("health-standin500");
        let cut = &open[..open.find("  ...").unwrap()];
        assert_eq!(tap_tests(cut, 1), None);
        assert_eq!(tap_tests("TAP version 13\n    ok 1 - x\n", 1), None);
    }

    /// (core#2143, R-B #2155) The verdict after both stand-ins: a test that passed against both is
    /// named; a 200 test beside a 500 test keeps the pass, of one name too when both runs list the
    /// same tests (core#2156); a passing test that cannot be matched one-to-one (a duplicate name in
    /// lists that differ, a name in one run only, no list, no passing test) falls back to the
    /// case-level rule, and the reason says so.
    #[test]
    fn a_test_that_passed_against_both_stand_ins_is_named_2143() {
        let list = |l: &[(&str, bool)]| -> Tests {
            l.iter()
                .map(|(p, ok)| (p.split(" > ").map(String::from).collect(), *ok))
                .collect()
        };
        let defective = |name: &str| {
            Some((
                NotRunClass::Defective,
                format!(
                    "case defective: against stand-ins that answer every request with the same \
                     fixed text, with 200 and then with 500, a test passed against both: \
                     \"{name}\""
                ),
            ))
        };
        // Unmatched: unproven, never defective (coord 2026-12-09T04:20Z).
        let unproven = |cause: &str| {
            Some((
                NotRunClass::Infra,
                format!(
                    "its negative control: unproven ({cause}): a test passed against each of the \
                     engine's two stand-ins (200, then 500), and what passed could not be matched \
                     to one test of the same name in each run; why"
                ),
            ))
        };
        for (a, b, want) in [
            (
                list(&[("health", true), ("upstream", false)]),
                list(&[("health", false), ("upstream", true)]),
                None,
            ),
            (
                list(&[("s > weak", true), ("s > strong", true)]),
                list(&[("s > weak", true), ("s > strong", false)]),
                defective("s > weak"),
            ),
            // The same leaf name in two suites: two tests.
            (
                list(&[("a > t", true), ("b > t", false)]),
                list(&[("a > t", false), ("b > t", true)]),
                None,
            ),
            (
                list(&[("same", true), ("same", false)]),
                list(&[("same", false), ("same", true)]),
                None,
            ),
            // core#2156: the second of the two passed against both.
            (
                list(&[("same", false), ("same", true)]),
                list(&[("same", true), ("same", true)]),
                defective("same"),
            ),
            // Not the same list in both runs: a duplicate name has no place to be matched by.
            (
                list(&[("same", true), ("same", false), ("x", false)]),
                list(&[("same", false), ("x", false), ("same", true)]),
                unproven("a duplicate test name"),
            ),
            // A matched test passed against both even beside a duplicate: named.
            (
                list(&[("same", true), ("same", false), ("weak", true)]),
                list(&[("same", false), ("same", true), ("weak", true)]),
                defective("weak"),
            ),
            // A name in only one run (e.g. one that carries a status).
            (
                list(&[("status 200", true)]),
                list(&[("status 500", true)]),
                unproven("a test name in only one run"),
            ),
            // Exit 0 with no passing test.
            (
                list(&[("x", false)]),
                list(&[("x", true)]),
                unproven("an exit 0 with no passing test"),
            ),
        ] {
            assert_eq!(passed_both(Some(&a), Some(&b), "why"), want, "{a:?} {b:?}");
        }
        // A long name: the verdict first, the name cut to 100 bytes (R-A #2155).
        let long = "\u{1D11E}".repeat(300);
        let a = list(&[(long.as_str(), true)]);
        assert_eq!(
            passed_both(Some(&a), Some(&a), "why"),
            defective(&"\u{1D11E}".repeat(25))
        );
        let a = list(&[("x", true), ("y", false)]);
        for (first, second) in [(None, Some(&a)), (Some(&a), None)] {
            assert_eq!(
                passed_both(first, second, "why"),
                unproven("a test list not read whole")
            );
        }
        // Every unproven reason fits the record's 300 chars whole.
        let why = "99 of its 99 tests still passed";
        for (_, r) in [
            passed_both(None, None, why),
            passed_both(Some(&a), Some(&list(&[("z", true)])), why),
        ]
        .into_iter()
        .flatten()
        {
            assert!(r.chars().count() <= 300, "{r}");
        }
    }

    /// (core#2143, R-B #2155) FRESH as node runs it: HOME and each argv dir emptied (files,
    /// read-only files and dirs, nested dirs; a link removed, its target kept), the dirs themselves
    /// kept; a relative dir or one not there refused with nothing removed (`/` checked on the
    /// text only). Skipped only where `node` is absent.
    #[cfg(unix)]
    #[test]
    fn a_control_starts_on_an_emptied_home_and_tmp_2143() {
        use std::process::Command;
        use wicked_apps_core::spawn::HardenedCommand;
        let has_node = Command::new("node")
            .hardened()
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !has_node {
            eprintln!("skipped: node is not on PATH");
            return;
        }
        let root = std::env::temp_dir().join(format!("wfc-fresh-{}", std::process::id()));
        let (home, tmp, keep) = (root.join("home"), root.join("tmp"), root.join("keep"));
        let fill = || {
            for d in [&home, &tmp] {
                std::fs::create_dir_all(d.join("fixture/deep")).unwrap();
                std::fs::write(d.join("fixture/deep/f"), "x").unwrap();
                std::fs::write(d.join(".hidden"), "x").unwrap();
                let ro = d.join("ro");
                std::fs::write(&ro, "x").unwrap();
                let mut perm = std::fs::metadata(&ro).unwrap().permissions();
                perm.set_readonly(true);
                std::fs::set_permissions(&ro, perm).unwrap();
                // A read-only dir with a file in it (R-A #2155).
                use std::os::unix::fs::PermissionsExt;
                std::fs::create_dir_all(d.join("rodir/sub")).unwrap();
                std::fs::write(d.join("rodir/sub/f"), "x").unwrap();
                for p in [d.join("rodir/sub"), d.join("rodir")] {
                    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o500)).unwrap();
                }
                let _ = std::fs::remove_file(d.join("link"));
                std::os::unix::fs::symlink(&keep, d.join("link")).unwrap();
            }
            std::fs::create_dir_all(&keep).unwrap();
            std::fs::write(keep.join("target"), "x").unwrap();
        };
        let run = |dir: &str| {
            Command::new("node")
                .hardened()
                .env("HOME", &home)
                .args(["--disable-sigusr1", "-e", FRESH, dir])
                .output()
                .unwrap()
        };
        let left = |d: &Path| std::fs::read_dir(d).unwrap().count();
        fill();
        // `/`, or a link to it, is refused by its real path before anything goes: checked on the
        // text, never run here (a broken guard would empty the host's `/`).
        assert!(FRESH.contains("const r=fs.realpathSync(d);if(r==='/'){process.exit(2)}"));
        assert!(FRESH.find("realpathSync") < FRESH.find("rmSync"));
        let out = run("relative/tmp");
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert_eq!((left(&home), left(&tmp)), (5, 5));
        // A dir that is not there: nothing removed.
        let out = run(root.join("gone").to_str().unwrap());
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert_eq!((left(&home), left(&tmp)), (5, 5));
        let out = run(tmp.to_str().unwrap());
        assert!(out.status.success(), "{out:?}");
        assert_eq!((left(&home), left(&tmp)), (0, 0));
        assert!(keep.join("target").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// (core#2159) The case's install stays `npm ci` at the manifest's dir, with or without a
    /// lockfile there: the container floor supplies the lockfile the tree lacks, decided from
    /// the tree it copies into the pod (checks_container `plan_side`).
    #[cfg(unix)]
    #[test]
    fn the_install_is_npm_ci_at_the_manifest_dir_2159() {
        let spec = crate::checks_container::tests::acceptance_fake::spec(&["a.mjs"]);
        let install = &check_list(&spec)[0];
        assert_eq!(
            (
                install.name.as_str(),
                install.argv.clone(),
                install.dir.as_str()
            ),
            ("install", vec!["npm".to_string(), "ci".to_string()], "pkg")
        );
        assert!(crate::checks_container::npm_ci(install).is_some());
    }

    /// (core#2143) The stand-in and its probe carry the same marker line.
    #[test]
    fn the_stand_in_and_its_probe_agree_on_the_marker_2143() {
        let marker = "'wicked-core negative control '+code+': not the server under test\\n'";
        assert!(STAND_IN.contains(marker), "{STAND_IN}");
        assert!(STAND_IN_PROBE.contains(marker), "{STAND_IN_PROBE}");
        let code = "const code=Number(process.argv[2]);";
        assert!(STAND_IN.contains(code) && STAND_IN_PROBE.contains(code));
        assert!(STAND_IN.contains("r.writeHead(code,") && STAND_IN.contains("'127.0.0.1'"));
    }

    /// (core#2143, C6) The stand-in and its probe as node runs them: the probe knows the stand-in;
    /// the stand-in answers a request whose body has not come yet at once; it gives up on a port
    /// another listener keeps, and the probe gives up on a listener that never answers.
    /// Skipped only where `node` is absent.
    #[cfg(unix)]
    #[test]
    fn the_stand_in_answers_at_once_and_its_probe_knows_it_2143() {
        use std::io::{Read, Write};
        use std::process::Command;
        use wicked_apps_core::spawn::HardenedCommand;
        let has_node = Command::new("node")
            .hardened()
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !has_node {
            eprintln!("skipped: node is not on PATH");
            return;
        }
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .unwrap()
            .port();
        let mut standin = Command::new("node")
            .hardened()
            .args(["-e", STAND_IN, &port.to_string(), "200"])
            .spawn()
            .unwrap();
        let probe = Command::new("node")
            .hardened()
            .args(["-e", STAND_IN_PROBE, &port.to_string(), "200"])
            .status();
        let upload = (|| {
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port))?;
            s.set_read_timeout(Some(Duration::from_secs(5)))?;
            s.write_all(b"POST /up HTTP/1.1\r\nHost: x\r\nContent-Length: 1000\r\n\r\n")?;
            let (mut head, mut got) = (Vec::new(), [0u8; 512]);
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = s.read(&mut got)?;
                if n == 0 {
                    break;
                }
                head.extend_from_slice(&got[..n]);
            }
            Ok::<_, std::io::Error>(String::from_utf8_lossy(&head).to_string())
        })();
        let _ = standin.kill();
        let _ = standin.wait();
        assert_eq!(probe.unwrap().code(), Some(0));
        let head = upload.unwrap();
        assert!(
            head.starts_with("HTTP/1.1 200") && head.contains("text/plain"),
            "{head}"
        );

        // The second stand-in answers 500 with its own marker: its probe knows it, the first's
        // does not.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .unwrap()
            .port()
            .to_string();
        let mut standin = Command::new("node")
            .hardened()
            .args(["-e", STAND_IN, &port, "500"])
            .spawn()
            .unwrap();
        let probe = |status: &str| {
            Command::new("node")
                .hardened()
                .args(["-e", STAND_IN_PROBE, &port, status])
                .status()
                .map(|s| s.code())
        };
        let (second, first) = (probe("500"), probe("200"));
        let _ = standin.kill();
        let _ = standin.wait();
        assert_eq!(second.unwrap(), Some(0));
        assert_eq!(first.unwrap(), Some(NOT_STAND_IN));

        // A port the stopped server releases a moment after the stand-in starts: it binds on retry.
        let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = busy.local_addr().unwrap().port().to_string();
        let mut standin = Command::new("node")
            .hardened()
            .args(["-e", STAND_IN, &port, "200"])
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(700));
        drop(busy);
        let probe = Command::new("node")
            .hardened()
            .args(["-e", STAND_IN_PROBE, &port, "200"])
            .status();
        let _ = standin.kill();
        let _ = standin.wait();
        assert_eq!(probe.unwrap().code(), Some(0));

        // A listener that keeps the port and never answers.
        let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = held.local_addr().unwrap().port().to_string();
        let t0 = Instant::now();
        let out = Command::new("node")
            .hardened()
            .args(["-e", STAND_IN, &port, "200"])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{out:?}");
        assert!(t0.elapsed() >= Duration::from_secs(2), "{:?}", t0.elapsed());
        let t0 = Instant::now();
        let probe = Command::new("node")
            .hardened()
            .args(["-e", STAND_IN_PROBE, &port, "200"])
            .status()
            .unwrap();
        assert_eq!(probe.code(), Some(NOT_STAND_IN));
        assert!(t0.elapsed() < Duration::from_secs(20), "{:?}", t0.elapsed());
        drop(held);
    }

    /// (core#2143, C1) Once every case has run, the engine stops the server, starts its stand-in
    /// (every request `200` with a fixed text) on the same port, proves it in place, and runs each
    /// case that passed once more with the same argv and ACCEPT_URL. A case whose every test fails
    /// keeps its pass, however few of its tests registered (a `.json()` before its tests is a
    /// content check). A case with a test that still passes runs again against a second stand-in
    /// (`500`, its own fixed text): it keeps the pass when no test (by its name path) passed
    /// against both (a status-200 scenario, a 200 test beside a 500 one); a test that passed
    /// against both, or tests that cannot be matched one-to-one, make it `not_run`
    /// (defective), never `pass`. Each control starts on an emptied HOME and tmp, so a fixed path
    /// the real run made cannot fail it (R-B #2155). A failing case gets no control. The TAP is
    /// node's own for each case file against each server.
    #[cfg(unix)]
    #[test]
    fn a_case_that_passes_against_a_stand_in_is_defective_2143() {
        use crate::checks_container::tests::acceptance_fake::*;
        let names = [
            "strong",
            "weak",
            "unchecked",
            "status",
            "health",
            "suite",
            "toplevel",
            "asyncdesc",
            "hook",
            "jsontop",
            "jsondesc",
            "twostatus",
            "dupname",
            "mkdirweak",
            "dupweak",
            "bigout",
            "fail",
        ];
        let files: Vec<String> = names.iter().map(|n| format!("{n}.mjs")).collect();
        let spec = spec(&files.iter().map(String::as_str).collect::<Vec<_>>());
        let mut f = Fake::new(&spec, &[]);
        // node exits 0 only when no test failed.
        let steer = |name: &str, phase: &str, tap: &str| {
            f.set(&format!("{phase}tap-{name}.mjs"), tap);
            let t = tap_summary(tap).unwrap();
            let code = if t.fail == 0 && t.pass > 0 { "0" } else { "1" };
            f.set(&format!("{phase}exit-{name}.mjs"), code);
        };
        // The garden template, filled: its four tests all fail against the stand-in. Its run
        // against a server is the same output with every test passing.
        let strong = node_tap("strong-standin");
        steer(
            "strong",
            "",
            &strong
                .replace("not ok ", "ok ")
                .replace("# pass 0\n# fail 4\n", "# pass 4\n# fail 0\n"),
        );
        steer("strong", "ctl", &strong);
        for name in [
            "weak",
            "unchecked",
            "suite",
            "toplevel",
            "asyncdesc",
            "hook",
            "health",
            "twostatus",
            "dupname",
            "mkdirweak",
            "dupweak",
        ] {
            steer(name, "", &node_tap(&format!("{name}-served")));
            steer(name, "ctl", &node_tap(&format!("{name}-standin")));
            steer(name, "ct2", &node_tap(&format!("{name}-standin500")));
        }
        // twostatus with a test that logs past what the engine keeps of a control's output (node
        // prints a test's own output as `# ` lines): its list is read whole (core#2156).
        steer("bigout", "", &node_tap("twostatus-served"));
        steer("bigout", "ctl", &node_tap("twostatus-standin"));
        steer(
            "bigout",
            "ct2",
            &node_tap("twostatus-standin500").replacen(
                "TAP version 13\n",
                &format!(
                    "TAP version 13\n{}",
                    "# a line the test logged\n".repeat(OUT_KEEP / 20)
                ),
                1,
            ),
        );
        steer("status", "", &tap(2, 2, 0, 0));
        steer("status", "ctl", &node_tap("status-standin"));
        steer("status", "ct2", &node_tap("status-standin500"));
        // `.json()` at module scope, or in an async `describe`, before its tests register.
        for name in ["jsontop", "jsondesc"] {
            steer(name, "", &node_tap(&format!("{name}-served")));
            steer(name, "ctl", &node_tap(&format!("{name}-standin")));
        }
        // Its module makes a fixed path in tmp: run again where the real run left it, it dies first.
        f.set(
            "eexist-mkdirweak.mjs",
            &node_tap("mkdirweak-standin-eexist"),
        );
        f.set("tap-fail.mjs", "TAP version 13\nnot ok 1 - x\n");
        f.set("exit-fail.mjs", "1");
        let raw = f.pass(&spec);
        for c in &raw.cases {
            eprintln!("C1 {}: {:?}", c.id, c.outcome);
        }
        let calls = f.calls();
        assert_eq!(raw.not_run, None, "{raw:?}");
        let by = |id: &str| raw.cases.iter().find(|c| c.id == id).unwrap().clone();

        // twostatus: its 200 test passed only against the first stand-in, its 500 test only
        // against the second.
        for id in [
            "strong",
            "status",
            "health",
            "jsontop",
            "jsondesc",
            "twostatus",
            // core#2156: a 200 check and a 500 check of one name; twostatus past the kept output.
            "dupname",
            "bigout",
        ] {
            assert_eq!(by(id).outcome, CaseOutcome::Pass, "{:?}", by(id));
        }
        assert_eq!(by("strong").tap.map(|t| (t.tests, t.pass)), Some((4, 4)));
        for (id, why) in [
            // A swallowed error and `assert.ok(true)`, and a status-only check.
            ("weak", "a test passed against both: \"the server answers\""),
            // `assert.ok(await fetch(...))` (R-A r2).
            (
                "unchecked",
                "a test passed against both: \"the MCP endpoint answers\"",
            ),
            // A weak `it` inside `describe`: its name path.
            ("suite", "a test passed against both: \"s > weak\""),
            // A module-level request, then a weak test.
            (
                "toplevel",
                "a test passed against both: \"weak after a module-level request\"",
            ),
            // An async `describe` that requests first.
            ("asyncdesc", "a test passed against both: \"s > weak\""),
            // A `before` hook that requests the server.
            ("hook", "a test passed against both: \"weak\""),
            // A fixed-path `mkdir` at module scope, then a weak test: each control starts on an
            // emptied tmp, so the path the real run made does not fail it (R-B #2155).
            (
                "mkdirweak",
                "a test passed against both: \"the server answers\"",
            ),
            // Two tests of one name, the second weak (core#2156).
            (
                "dupweak",
                "a test passed against both: \"the endpoint answers\"",
            ),
        ] {
            let c = by(id);
            let (class, reason) = not_run(&c.outcome).unwrap_or_else(|| panic!("{c:?}"));
            assert_eq!(class, NotRunClass::Defective, "{c:?}");
            assert_eq!(
                reason,
                format!(
                    "case defective: against stand-ins that answer every request with the same \
                     fixed text, with 200 and then with 500, {why}"
                ),
                "{id}"
            );
            // The passing run's own evidence stays on the record.
            assert_eq!(c.exit, Some(0), "{c:?}");
            assert!(c.tap.is_some_and(|t| t.pass == t.tests), "{c:?}");
        }
        assert_eq!(by("fail").outcome, CaseOutcome::Fail);
        // The record shows the server as the cases saw it (running), not the engine's stop.
        assert_eq!(raw.serve.exit, None, "{raw:?}");

        // Every real run; the server's stop; the first stand-in and its proof; one control per
        // passing case; the first stand-in's stop; the second and its proof; one more control for
        // each case that passed against the first. Same URL and argv throughout.
        let again = [
            "weak",
            "unchecked",
            "status",
            "health",
            "suite",
            "toplevel",
            "asyncdesc",
            "hook",
            "twostatus",
            "dupname",
            "mkdirweak",
            "dupweak",
            "bigout",
        ];
        for (file, name) in files.iter().zip(names) {
            assert_eq!(f.case_runs(file), 1, "{file}");
            let want = usize::from(name != "fail");
            assert_eq!(f.control_runs(file), want, "{file}: {calls:#?}");
            let want = usize::from(again.contains(&name));
            assert_eq!(f.control2_runs(file), want, "{file}: {calls:#?}");
        }
        let stops: Vec<usize> = (0..calls.len())
            .filter(|&i| {
                calls[i].starts_with("exec checks /bin/sh")
                    && calls[i].contains(" /work/head /usr/bin/env")
                    && calls[i].ends_with(" wicked-argv true")
            })
            .collect();
        assert_eq!(stops.len(), 2, "{calls:#?}");
        let at = |from: usize, parts: &[&str]| {
            from + calls[from..]
                .iter()
                .position(|c| parts.iter().all(|p| c.contains(p)))
                .unwrap_or_else(|| panic!("{parts:?} after {from}: {calls:#?}"))
        };
        let last_real = run_at(&calls, "fail.mjs", 0);
        for (n, status) in [(0, "200"), (1, "500")] {
            let stopped = stops[n];
            let end = format!(" {PORT} {status}");
            let stand_in = at(
                stopped,
                &["exec checks /bin/sh", "wicked-argv node -e ", &end],
            );
            let probe = at(
                stopped,
                &[
                    "exec cases node --disable-sigusr1 -e ",
                    "negative control",
                    &end,
                ],
            );
            let first = run_at(
                &calls,
                if n == 0 { "strong.mjs" } else { "weak.mjs" },
                stopped,
            );
            // A stand-in's exec is held (spawned) before its probe, but the two kubectl processes
            // start concurrently, so the log may record either first; the probe retries for 10 s.
            assert!(
                stopped < stand_in.min(probe) && stand_in.max(probe) < first,
                "{n}: {stopped} {stand_in} {probe} {first}\n{calls:#?}"
            );
        }
        assert!(last_real < stops[0], "{calls:#?}");
        assert!(
            run_at(&calls, "mkdirweak.mjs", stops[0]) < stops[1],
            "{calls:#?}"
        );
        // Every control starts on an emptied HOME and tmp: one emptying in `cases` after the case
        // exec before it (real run or control), and only for controls.
        let fresh = |c: &str| {
            c.starts_with("exec cases node --disable-sigusr1 -e ")
                && c.contains("rmSync")
                && c.ends_with(" /tmp")
        };
        let runs: Vec<usize> = (0..calls.len())
            .filter(|&i| calls[i].starts_with("exec cases /bin/sh"))
            .collect();
        for w in runs.windows(2) {
            let n = calls[w[0]..w[1]].iter().filter(|c| fresh(c)).count();
            assert_eq!(
                n,
                usize::from(w[1] > stops[0]),
                "{}: {calls:#?}",
                calls[w[1]]
            );
        }
        assert_eq!(
            calls.iter().filter(|c| fresh(c)).count(),
            (files.len() - 1) + again.len(),
            "{calls:#?}"
        );
        // Every control ends what it left running in `cases`, as a case does.
        let kills = calls
            .iter()
            .filter(|c| c.starts_with("exec cases sh") && c.contains("kill -9 -1"))
            .count();
        assert_eq!(
            kills,
            files.len() + (files.len() - 1) + again.len(),
            "{calls:#?}"
        );
        let emitted = f.emitted.lock().unwrap().clone();
        for line in [
            "QE acceptance: case weak did not run: case defective: against stand-ins",
            "QE acceptance: case strong held its negative control: every test failed against the \
             stand-in",
            "QE acceptance: case health held its negative control: every test failed against the \
             second stand-in (500)",
            "QE acceptance: case jsontop held its negative control: every test failed against the \
             stand-in",
            "QE acceptance: case twostatus held its negative control: no test passed against both \
             stand-ins",
        ] {
            assert!(
                emitted.iter().any(|l| l.starts_with(line)),
                "{line}: {emitted:#?}"
            );
        }
        // One line per case that passed, whichever phase ended it.
        for name in &names[..names.len() - 1] {
            let lines = emitted
                .iter()
                .filter(|l| {
                    l.starts_with(&format!("QE acceptance: case {name} held"))
                        || l.starts_with(&format!("QE acceptance: case {name} did not run"))
                })
                .count();
            assert_eq!(lines, 1, "{name}: {emitted:#?}");
        }
    }

    /// (core#2143, C2) A control that cannot show every test failing is never a pass, and never a
    /// fail: exit 0, a skip, a cancelled test, no summary or its bound passing is the case's
    /// (defective); an OOM kill, a lost stream or the stand-in ending is the floor's (infra); the
    /// budget and the run's stop end it as they end a case. The next case's control still runs.
    #[cfg(unix)]
    #[test]
    fn a_control_that_cannot_prove_the_case_is_never_a_pass_2143() {
        use crate::checks_container::tests::acceptance_fake::*;
        let _load = crate::repo_checks::test_seam::pin(0.0, 8);
        let summary = |pass: u32, fail: u32, cancelled: u32, skipped: u32| {
            format!(
                "TAP version 13\nnot ok 1 - x\n1..1\n# tests 1\n# suites 0\n# pass {pass}\n\
                 # fail {fail}\n# cancelled {cancelled}\n# skipped {skipped}\n# todo 0\n"
            )
        };
        for (steers, class, rule) in [
            (
                vec![
                    ("ctltap-a.mjs", summary(0, 1, 0, 0)),
                    ("ctlexit-a.mjs", "0".into()),
                    ("ct2tap-a.mjs", summary(0, 1, 0, 0)),
                    ("ct2exit-a.mjs", "0".into()),
                ],
                NotRunClass::Infra,
                "its negative control: unproven (an exit 0 with no passing test): a test passed \
                 against each of the engine's two stand-ins (200, then 500), and what passed could \
                 not be matched to one test of the same name in each run; it still exited 0",
            ),
            // TAP past what the engine keeps for the list: it is not whole, so unproven (R-A #2155,
            // coord 2026-12-09T04:20Z).
            (
                vec![
                    ("ctltap-a.mjs", tap(1, 1, 0, 0)),
                    ("ctlexit-a.mjs", "0".into()),
                    (
                        "ct2tap-a.mjs",
                        tap(1, 1, 0, 0).replacen(
                            "1..1\n",
                            &format!("1..1\n{}", "pad\n".repeat(LIST_KEEP / 4 + 1)),
                            1,
                        ),
                    ),
                    ("ct2exit-a.mjs", "0".into()),
                ],
                NotRunClass::Infra,
                "its negative control: unproven (a test list not read whole): a test passed \
                 against each of the engine's two stand-ins (200, then 500), and what passed could \
                 not be matched to one test of the same name in each run; 1 of its 1 tests still \
                 passed",
            ),
            // A test list that does not account for every test its summary counts: no test can be
            // matched by name, so unproven.
            (
                vec![
                    ("ctltap-a.mjs", tap(1, 1, 0, 0)),
                    ("ctlexit-a.mjs", "0".into()),
                    ("ct2tap-a.mjs", tap(2, 1, 0, 0)),
                ],
                NotRunClass::Infra,
                "its negative control: unproven (a test list not read whole): a test passed \
                 against each of the engine's two stand-ins (200, then 500), and what passed could \
                 not be matched to one test of the same name in each run; 1 of its 2 tests still \
                 passed",
            ),
            // A test that passed against the first stand-in, then a control against the second
            // that cannot show every test failing.
            (
                vec![
                    ("ctltap-a.mjs", summary(1, 0, 0, 0)),
                    ("ctlexit-a.mjs", "0".into()),
                    ("ct2tap-a.mjs", summary(0, 0, 1, 0)),
                ],
                NotRunClass::Defective,
                "against a second stand-in that answers every request 500 with the same fixed \
                 text, a test was skipped, todo or cancelled",
            ),
            (
                vec![
                    ("ctltap-a.mjs", summary(1, 0, 0, 0)),
                    ("ctlexit-a.mjs", "0".into()),
                    ("ct2oomin-a.mjs", "cases".into()),
                ],
                NotRunClass::Infra,
                "ran out of memory",
            ),
            (
                vec![
                    ("ctltap-a.mjs", summary(1, 0, 0, 0)),
                    ("ctlexit-a.mjs", "0".into()),
                    ("ct2sleep-a.mjs", "30".into()),
                ],
                NotRunClass::Defective,
                "with the same fixed text, it did not end within its bound (10 s)",
            ),
            (
                vec![
                    ("ctltap-a.mjs", summary(1, 0, 0, 0)),
                    ("ctlexit-a.mjs", "0".into()),
                    ("ct2lose-a.mjs", String::new()),
                ],
                NotRunClass::Infra,
                "exec stream was lost",
            ),
            (
                vec![("ctltap-a.mjs", summary(0, 0, 0, 1))],
                NotRunClass::Defective,
                "skipped, todo or cancelled",
            ),
            (
                vec![("ctltap-a.mjs", summary(0, 0, 1, 0))],
                NotRunClass::Defective,
                "skipped, todo or cancelled",
            ),
            (
                vec![("ctltap-a.mjs", "TAP version 13\nnot ok 1 - x\n".into())],
                NotRunClass::Defective,
                "no complete TAP summary",
            ),
            (
                vec![("ctlsleep-a.mjs", "30".into())],
                NotRunClass::Defective,
                "within its bound (10 s)",
            ),
            (
                vec![("ctloomin-a.mjs", "cases".into())],
                NotRunClass::Infra,
                "ran out of memory",
            ),
            (
                vec![("ctllose-a.mjs", String::new())],
                NotRunClass::Infra,
                "exec stream was lost",
            ),
        ] {
            // A short bound only where a control sleeps past it: every other row keeps the spec's
            // 60 s, so a stalled runner never times out the case's own run (core#2143 on macOS).
            let mut short = spec(&["a.mjs", "b.mjs"]);
            if steers.iter().any(|(k, _)| k.contains("sleep")) {
                short.cases[0].timeout_s = 10;
            }
            let mut f = Fake::new(&short, &[]);
            f.set("tap-a.mjs", &tap(1, 1, 0, 0));
            f.set("tap-b.mjs", &tap(1, 1, 0, 0));
            for (k, v) in &steers {
                f.set(k, v);
            }
            let raw = f.pass(&short);
            assert_eq!(raw.not_run, None, "{steers:?}: {raw:?}");
            let (got, why) = not_run(&raw.cases[0].outcome)
                .unwrap_or_else(|| panic!("{steers:?}: {:?}", raw.cases[0]));
            assert_eq!(got, class, "{steers:?}: {why}");
            assert!(why.contains(rule), "{steers:?}: {why}");
            if class == NotRunClass::Infra {
                assert!(why.starts_with("its negative control: "), "{why}");
            }
            let second = steers.iter().any(|(k, _)| k.starts_with("ct2"));
            assert_eq!(f.control2_runs("a.mjs"), usize::from(second), "{steers:?}");
            let stops = f
                .calls()
                .iter()
                .filter(|c| c.ends_with(" wicked-argv true"))
                .count();
            assert_eq!(stops, 1 + usize::from(second), "{steers:?}");
            assert_eq!(f.control2_runs("b.mjs"), 0, "{steers:?}");
            assert_eq!(f.control_runs("a.mjs"), 1, "{steers:?}");
            assert_eq!(f.control_runs("b.mjs"), 1, "{steers:?}");
            assert_eq!(
                raw.cases[1].outcome,
                CaseOutcome::Pass,
                "{steers:?}: {raw:?}"
            );
        }

        // The stand-in ends during the first control: that control and every later one are
        // infra, and no later control runs.
        let spec = spec(&["a.mjs", "b.mjs"]);
        let mut f = Fake::new(&spec, &[]);
        f.set("tap-a.mjs", &tap(1, 1, 0, 0));
        f.set("tap-b.mjs", &tap(1, 1, 0, 0));
        f.set("standin-gone", "2");
        f.set("ctlsleep-a.mjs", "4");
        let raw = f.pass(&spec);
        for c in &raw.cases {
            let (class, why) = not_run(&c.outcome).unwrap_or_else(|| panic!("{c:?}"));
            assert_eq!(class, NotRunClass::Infra, "{c:?}");
            assert!(why.contains("stand-in for the server stopped"), "{why}");
        }
        // The first control ran and held: only the stand-in's end makes it infra.
        assert_eq!(f.control_runs("a.mjs"), 1);
        assert_eq!(f.control_runs("b.mjs"), 0);

        // The budget cuts a control: that case and every later one are `not_run` (budget).
        let mut f = Fake::new(&spec, &[]);
        f.set("tap-a.mjs", &tap(1, 1, 0, 0));
        f.set("tap-b.mjs", &tap(1, 1, 0, 0));
        f.set("ctlsleep-a.mjs", "300");
        let t0 = Instant::now();
        let raw = f.pass_until(&spec, t0 + Duration::from_secs(15));
        assert!(t0.elapsed() < Duration::from_secs(40), "{:?}", t0.elapsed());
        if raw.not_run.is_none() && f.control_runs("a.mjs") == 1 {
            for c in &raw.cases {
                let (class, why) = not_run(&c.outcome).unwrap_or_else(|| panic!("{c:?}"));
                assert_eq!(class, NotRunClass::Budget, "{c:?}");
                assert!(why.contains("negative control"), "{why}");
            }
            assert_eq!(f.control_runs("b.mjs"), 0);
        } else {
            // Only a host too loaded to reach the control in 15 s ends the pass before it: still
            // no pass the control did not hold.
            assert!(t0.elapsed() >= Duration::from_secs(15), "{raw:?}");
            assert!(
                raw.not_run.is_some()
                    || raw
                        .cases
                        .iter()
                        .all(|c| not_run(&c.outcome).is_some_and(|(k, _)| k == NotRunClass::Budget)),
                "{raw:?}"
            );
        }

        // The run's stop ends a control: cancelled, and no later control runs.
        let mut f = Fake::new(&spec, &[]);
        f.set("tap-a.mjs", &tap(1, 1, 0, 0));
        f.set("tap-b.mjs", &tap(1, 1, 0, 0));
        f.set("ctlsleep-a.mjs", "30");
        let calls = f.dir.join("calls");
        let stop = crate::repo_checks::FloorStop::new(move || {
            let log = std::fs::read_to_string(&calls).unwrap_or_default();
            let stopped = log.find(" wicked-argv true\n")?;
            log[stopped..]
                .contains("wicked-argv node --disable-sigusr1 --test")
                .then_some("cancelled")
        });
        let t0 = Instant::now();
        let raw = f.pass_with(&spec, t0 + Duration::from_secs(1800), Some(&stop));
        assert!(t0.elapsed() < Duration::from_secs(25), "{:?}", t0.elapsed());
        for c in &raw.cases {
            let (class, _) = not_run(&c.outcome).unwrap_or_else(|| panic!("{c:?}"));
            assert_eq!(class, NotRunClass::Cancelled, "{c:?}");
        }
        assert_eq!(f.control_runs("b.mjs"), 0);

        // The engine cannot empty HOME and tmp: no control runs on what the real runs left there,
        // and each passing case is infra (R-B #2155).
        let mut f = Fake::new(&spec, &[]);
        f.set("tap-a.mjs", &tap(1, 1, 0, 0));
        f.set("tap-b.mjs", &tap(1, 1, 0, 0));
        f.set("fresh-exit", "1");
        let raw = f.pass(&spec);
        for c in &raw.cases {
            let (class, why) = not_run(&c.outcome).unwrap_or_else(|| panic!("{c:?}"));
            assert_eq!(class, NotRunClass::Infra, "{c:?}");
            assert!(
                why.starts_with(
                    "its negative control: the engine could not empty the case's HOME and tmp: \
                     it exited 1"
                ),
                "{why}"
            );
        }
        assert_eq!(f.control_runs("a.mjs") + f.control_runs("b.mjs"), 0);

        // The run's stop seen as the emptying ends (here, non-zero): cancelled, not infra, and no
        // control runs (R-A #2155).
        let mut f = Fake::new(&spec, &[]);
        f.set("tap-a.mjs", &tap(1, 1, 0, 0));
        f.set("tap-b.mjs", &tap(1, 1, 0, 0));
        f.set("fresh-exit", "1");
        let calls = f.dir.join("calls");
        let stop = crate::repo_checks::FloorStop::new(move || {
            let log = std::fs::read_to_string(&calls).unwrap_or_default();
            log.contains("rmSync").then_some("cancelled")
        });
        let raw = f.pass_with(
            &spec,
            Instant::now() + Duration::from_secs(1800),
            Some(&stop),
        );
        for c in &raw.cases {
            let (class, why) = not_run(&c.outcome).unwrap_or_else(|| panic!("{c:?}"));
            assert_eq!(class, NotRunClass::Cancelled, "{why}");
        }
        assert_eq!(f.control_runs("a.mjs") + f.control_runs("b.mjs"), 0);

        // An emptying whose exec was lost may still run in `cases`: no later control runs on it
        // (R-A #2155).
        let mut f = Fake::new(&spec, &[]);
        f.set("tap-a.mjs", &tap(1, 1, 0, 0));
        f.set("tap-b.mjs", &tap(1, 1, 0, 0));
        f.set("fresh-lost", "");
        let raw = f.pass(&spec);
        let lead = "its negative control: the engine could not empty the case's HOME and tmp: ";
        for (c, why) in raw.cases.iter().zip([
            "it ended with no exit code",
            "an earlier emptying did not end",
        ]) {
            let (class, got) = not_run(&c.outcome).unwrap_or_else(|| panic!("{c:?}"));
            assert_eq!(class, NotRunClass::Infra, "{got}");
            assert_eq!(got, format!("{lead}{why}"));
        }
        assert_eq!(f.control_runs("a.mjs") + f.control_runs("b.mjs"), 0);
        let fresh = f.calls().iter().filter(|c| c.contains("rmSync")).count();
        assert_eq!(fresh, 1);

        // The second phase ends as the first does. Both cases pass against the first stand-in.
        let both = |f: &Fake| {
            for x in ["a", "b"] {
                f.set(&format!("tap-{x}.mjs"), &tap(1, 1, 0, 0));
                f.set(&format!("ctltap-{x}.mjs"), &tap(1, 1, 0, 0));
                f.set(&format!("ctlexit-{x}.mjs"), "0");
            }
        };
        // The second stand-in ends during the first case's control: both cases infra, and no
        // later control runs.
        let mut f = Fake::new(&spec, &[]);
        both(&f);
        f.set("standin2-gone", "2");
        f.set("ct2sleep-a.mjs", "4");
        let raw = f.pass(&spec);
        for c in &raw.cases {
            let (class, why) = not_run(&c.outcome).unwrap_or_else(|| panic!("{c:?}"));
            assert_eq!(class, NotRunClass::Infra, "{c:?}");
            assert_eq!(
                why, "its negative control: the engine's second stand-in for the server stopped",
                "{c:?}"
            );
        }
        assert_eq!(f.control2_runs("a.mjs"), 1);
        assert_eq!(f.control2_runs("b.mjs"), 0);
        let emitted = f.emitted.lock().unwrap().clone();
        assert!(
            emitted.iter().any(|l| l
                == "QE acceptance: case b did not run: its negative control: the engine's second \
                    stand-in for the server stopped"),
            "{emitted:#?}"
        );

        // The run's stop during a second-phase control: cancelled, and no later control runs.
        let mut f = Fake::new(&spec, &[]);
        both(&f);
        f.set("ct2sleep-a.mjs", "30");
        let calls = f.dir.join("calls");
        let stop = crate::repo_checks::FloorStop::new(move || {
            let log = std::fs::read_to_string(&calls).unwrap_or_default();
            let (first, _) = log.match_indices(" wicked-argv true\n").nth(1)?;
            log[first..]
                .contains("wicked-argv node --disable-sigusr1 --test")
                .then_some("cancelled")
        });
        let t0 = Instant::now();
        let raw = f.pass_with(&spec, t0 + Duration::from_secs(1800), Some(&stop));
        assert!(t0.elapsed() < Duration::from_secs(25), "{:?}", t0.elapsed());
        for c in &raw.cases {
            let (class, _) = not_run(&c.outcome).unwrap_or_else(|| panic!("{c:?}"));
            assert_eq!(class, NotRunClass::Cancelled, "{c:?}");
        }
        assert_eq!(f.control2_runs("a.mjs"), 1);
        assert_eq!(f.control2_runs("b.mjs"), 0);

        // The run's stop seen while a second-phase control's after-reads hang: a control that
        // passed again is cancelled, not defective (no result is final past a stop).
        let mut f = Fake::new(&spec, &[]);
        both(&f);
        f.set("ct2tap-a.mjs", &tap(1, 1, 0, 0));
        f.set("ct2exit-a.mjs", "0");
        f.set("reapsleep2", "2");
        let reaping = f.dir.join("reaping2");
        let stop =
            crate::repo_checks::FloorStop::new(move || reaping.exists().then_some("cancelled"));
        let raw = f.pass_with(
            &spec,
            Instant::now() + Duration::from_secs(1800),
            Some(&stop),
        );
        let (class, why) =
            not_run(&raw.cases[0].outcome).unwrap_or_else(|| panic!("{:?}", raw.cases[0]));
        assert_eq!(class, NotRunClass::Cancelled, "{why}");
        assert_eq!(f.control2_runs("a.mjs"), 1);

        // The budget cuts a second-phase control: that case and the next are `not_run` (budget).
        let mut f = Fake::new(&spec, &[]);
        both(&f);
        f.set("ct2sleep-a.mjs", "300");
        let t0 = Instant::now();
        let raw = f.pass_until(&spec, t0 + Duration::from_secs(20));
        assert!(t0.elapsed() < Duration::from_secs(45), "{:?}", t0.elapsed());
        if raw.not_run.is_none() && f.control2_runs("a.mjs") == 1 {
            for c in &raw.cases {
                let (class, why) = not_run(&c.outcome).unwrap_or_else(|| panic!("{c:?}"));
                assert_eq!(class, NotRunClass::Budget, "{c:?}");
                assert!(why.contains("negative control"), "{why}");
            }
            assert_eq!(f.control2_runs("b.mjs"), 0);
        } else {
            // Only a host too loaded to reach the second phase in 20 s ends the pass before it:
            // still no pass a control did not hold.
            assert!(t0.elapsed() >= Duration::from_secs(20), "{raw:?}");
            assert!(
                raw.not_run.is_some()
                    || raw
                        .cases
                        .iter()
                        .all(|c| not_run(&c.outcome).is_some_and(|(k, _)| k == NotRunClass::Budget)),
                "{raw:?}"
            );
        }
    }

    /// (core#2143, C3) A stand-in that is never proven in place (the server survived its stop and
    /// holds the port, or the probe fails) gives every passing case `not_run` (infra) and runs no
    /// control; a pass with no passing case stops nothing.
    #[cfg(unix)]
    #[test]
    fn the_stand_in_must_be_proven_in_place_2143() {
        use crate::checks_container::tests::acceptance_fake::*;
        let spec = spec(&["a.mjs", "b.mjs", "c.mjs"]);
        for (probe, rule) in [
            ("4", "never answered as the stand-in"),
            ("5", "its probe exited 5"),
        ] {
            let mut f = Fake::new(&spec, &[]);
            f.set("tap-a.mjs", &tap(1, 1, 0, 0));
            f.set("tap-b.mjs", &tap(1, 1, 0, 0));
            f.set("tap-c.mjs", "TAP version 13\nnot ok 1 - x\n");
            f.set("exit-c.mjs", "1");
            f.set("standin-probe", probe);
            let raw = f.pass(&spec);
            for c in &raw.cases[..2] {
                let (class, why) = not_run(&c.outcome).unwrap_or_else(|| panic!("{c:?}"));
                assert_eq!(class, NotRunClass::Infra, "{c:?}");
                assert!(
                    why.starts_with(
                        "the engine could not put its stand-in in place of the server for the \
                         negative control: "
                    ) && why.contains(rule),
                    "{why}"
                );
            }
            assert_eq!(raw.cases[2].outcome, CaseOutcome::Fail);
            assert_eq!(f.control_runs("a.mjs") + f.control_runs("b.mjs"), 0);
        }

        // A stop that did not reach its `kill -9 -1` (its wrapper's `cd` refused: 126), or a
        // server whose exec outlives the stop, puts no stand-in in place, even where the probe
        // would answer (R-A #2155).
        for (steer, rule) in [
            ("stop-exit", "its stop exited 126"),
            (
                "serve-survives",
                "the server's exec did not end after its stop",
            ),
        ] {
            let mut f = Fake::new(&spec, &[]);
            f.set("tap-a.mjs", &tap(1, 1, 0, 0));
            f.set("tap-b.mjs", &tap(1, 1, 0, 0));
            f.set("tap-c.mjs", "TAP version 13\nnot ok 1 - x\n");
            f.set("exit-c.mjs", "1");
            f.set(steer, "126");
            let raw = f.pass(&spec);
            for c in &raw.cases[..2] {
                let (class, why) = not_run(&c.outcome).unwrap_or_else(|| panic!("{c:?}"));
                assert_eq!(class, NotRunClass::Infra, "{c:?}");
                assert!(why.ends_with(rule), "{steer}: {why}");
            }
            assert_eq!(raw.cases[2].outcome, CaseOutcome::Fail);
            assert!(
                f.calls().iter().all(|c| !c.contains("wicked-argv node -e ")
                    && !c.contains("negative control")),
                "{steer}: {:#?}",
                f.calls()
            );
            assert_eq!(f.control_runs("a.mjs") + f.control_runs("b.mjs"), 0);
            // The record shows the server as the cases saw it, not the stop.
            assert_eq!(raw.serve.exit, None, "{steer}: {raw:?}");
        }

        // The second stand-in, for a case a test of which passed against the first, is proven
        // as the first is: a stop that fails, a first stand-in that outlives it, or a probe that
        // does not see the second makes that case infra; a case whose control held keeps its pass.
        for (steer, value, rule) in [
            ("standin2-probe", "4", "never answered as the stand-in"),
            ("stop2-exit", "126", "its stop exited 126"),
            (
                "standin-survives",
                "1",
                "the first stand-in's exec did not end after its stop",
            ),
        ] {
            let mut f = Fake::new(&spec, &[]);
            f.set("tap-a.mjs", &tap(1, 1, 0, 0));
            f.set("tap-b.mjs", &tap(1, 1, 0, 0));
            f.set("ctltap-a.mjs", &tap(1, 1, 0, 0));
            f.set("ctlexit-a.mjs", "0");
            f.set("tap-c.mjs", "TAP version 13\nnot ok 1 - x\n");
            f.set("exit-c.mjs", "1");
            f.set(steer, value);
            let raw = f.pass(&spec);
            let (class, why) =
                not_run(&raw.cases[0].outcome).unwrap_or_else(|| panic!("{steer}: {raw:?}"));
            assert_eq!(class, NotRunClass::Infra, "{steer}: {why}");
            assert!(
                why.starts_with(
                    "the engine could not put its second stand-in (500) in place of the server \
                     for the negative control: "
                ) && why.ends_with(rule),
                "{steer}: {why}"
            );
            assert_eq!(raw.cases[1].outcome, CaseOutcome::Pass, "{steer}: {raw:?}");
            assert_eq!(raw.cases[2].outcome, CaseOutcome::Fail);
            assert_eq!(f.control_runs("a.mjs") + f.control_runs("b.mjs"), 2);
            assert_eq!(f.control2_runs("a.mjs") + f.control2_runs("b.mjs"), 0);
        }

        let short = crate::checks_container::tests::acceptance_fake::spec(&["a.mjs"]);
        let mut f = Fake::new(&short, &[]);
        f.set("tap-a.mjs", "TAP version 13\nnot ok 1 - x\n");
        f.set("exit-a.mjs", "1");
        let raw = f.pass(&short);
        assert_eq!(raw.cases[0].outcome, CaseOutcome::Fail);
        assert!(
            f.calls()
                .iter()
                .all(|c| !c.ends_with(" wicked-argv true") && !c.contains("negative control")),
            "{:#?}",
            f.calls()
        );
    }
}
