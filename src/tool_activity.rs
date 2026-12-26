//! Live per-tool activity from a seat's stream (program DES-POWER-MODE, operator ask 2026-10-30:
//! "live progress while a step runs, like Claude Code / Codex").
//!
//! The governance hook records and `toolInvoked` land when a unit ends; on rig run b6f7968b all 26
//! of a 20-minute turn's tool calls arrived at once at its end. This module turns the seat's own
//! stream (claude `stream-json`: a `tool_use` block when a call starts, the `tool_result` that
//! answers it when it finishes) into one `toolActivity` frame per state change, sent to the run's
//! actor as it happens. The frame shape is the one power-mode-ui renders:
//! `{session, ord, attempt, cli, at, id, state, kind, tool, target, ok, durationMs}` (`cli`, the
//! launch's seat key, since core#1786).
//!
//! A target is a repo-relative path or a redacted command, at most 160 characters. A frame decides
//! nothing: one that cannot be sent is dropped. The one thing the stream leaves for a gate is the
//! writes the seat's own layer refused inside its work tree (core#1674, [`seat_refusals`]): the
//! creator's gate reads them, so a change to how a completion is read changes that gate too.
//!
//! Every seat's own stream feeds it (coordinator 2026-10-30, rig run 1d372696: a codex QE step read
//! "Codex Working on Check…" with no activity for 20+ s): claude's `stream-json` blocks, codex's
//! `exec --json` items ([`codex_item`]) and pi's `--mode json` tool executions ([`pi_event`]). A
//! seat whose stream says nothing about its tools (copilot's `-p` text) still shows it is alive:
//! after [`HEARTBEAT_MS`] with no frame, a [`Heartbeat`] sends one `working` frame per interval,
//! `target: "last output N s ago"` (bus `wicked.run.tool.working`).
//!
//! The same sink carries the attempt's running token total ([`ToolActivitySink::usage`]): a
//! `usageProgress` frame when it changed, at most one per [`USAGE_EVERY_MS`]; one held back by
//! that limit goes out on the next heartbeat tick or when the stream closes (operator 2026-10-30:
//! a live token and cost meter on a working turn).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Instant;

use serde_json::Value;

use crate::command::Command;
use crate::event::CoreEvent;

/// The longest target a frame carries.
pub const TARGET_MAX: usize = 160;
/// Calls one unit attempt may show starting in a [`WINDOW_MS`] window: a burst of parallel reads is
/// cut. Each shown call also gets its finish, whenever it comes, so a window carries at most
/// twice this many frames of its own calls.
pub const WINDOW_CALLS: usize = 12;
pub const WINDOW_MS: u128 = 2_000;
/// Calls one unit attempt may show in all, across every turn of a multi-turn orchestrator (a
/// looping seat cannot flood the log): at most twice this many frames.
pub const MAX_CALLS: usize = 2_000;
/// A seat quiet this long (no tool frame, no heartbeat) gets one `working` frame, and one per
/// interval after that while it stays quiet.
pub const HEARTBEAT_MS: u64 = 15_000;
/// The least time between two `usageProgress` frames of one attempt.
pub const USAGE_EVERY_MS: u64 = 3_000;

/// One unit attempt's live usage, shared by every sink of that attempt (a power orchestrator runs
/// one seat invocation per turn, each with its own sink and stream totals, all under one attempt
/// whose final `cliUsage` sums them; xreview on #1212): each invocation's running total, the
/// newest attempt total seen, when one was last sent, and one held back by [`USAGE_EVERY_MS`]
/// (sent by the next heartbeat tick, or at close).
#[derive(Default)]
struct UsageState {
    /// Per invocation (sink): its stream's running total (input, output, cost).
    turns: HashMap<u64, (u64, u64, Option<f64>)>,
    /// The newest attempt total seen (sent or held).
    latest: Option<(u64, u64)>,
    sent_at: u64,
    held: Option<CoreEvent>,
}

type SharedUsage = Arc<std::sync::Mutex<UsageState>>;

/// The usage state of each live unit attempt, released when its run ends ([`forget_run`]).
type AttemptUsage = std::sync::Mutex<HashMap<(String, u32, u32), SharedUsage>>;

fn attempt_usage() -> &'static AttemptUsage {
    static S: std::sync::OnceLock<AttemptUsage> = std::sync::OnceLock::new();
    S.get_or_init(Default::default)
}

fn usage_of(run_id: &str, ord: u32, attempt: u32) -> SharedUsage {
    Arc::clone(
        attempt_usage()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry((run_id.to_string(), ord, attempt))
            .or_default(),
    )
}

/// Each sink's key in its attempt's [`UsageState::turns`].
fn next_sink_id() -> u64 {
    static N: AtomicU64 = AtomicU64::new(1);
    N.fetch_add(1, Ordering::Relaxed)
}

/// Send `held` when the limit allows it (`force`: whatever the limit, the stream closed). The lock
/// is held through the send, so two threads (the heartbeat tick, the stream's close) can never
/// publish an older total after a newer one (xreview on #1212).
fn flush_usage(state: &SharedUsage, tx: &Emit, now: u64, force: bool) {
    let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
    if st.held.is_some() && (force || now.saturating_sub(st.sent_at) >= USAGE_EVERY_MS) {
        let ev = st.held.take().expect("checked");
        st.sent_at = now;
        (tx)(ev);
    }
}

/// The emitter every frame of one unit attempt goes through (the sink's and its heartbeat's).
type Emit = Arc<dyn Fn(CoreEvent) + Send + Sync>;

struct Open {
    at: Instant,
    kind: &'static str,
    tool: String,
    target: Option<String>,
}

/// Calls shown per unit attempt, shared by every sink of that attempt (each orchestrator turn
/// builds its own), released when the run ends ([`forget_run`]).
type Budget = std::sync::Mutex<HashMap<(String, u32, u32), usize>>;

fn shown() -> &'static Budget {
    static S: std::sync::OnceLock<Budget> = std::sync::OnceLock::new();
    S.get_or_init(Default::default)
}

// Count real test results across turns of an attempt, never interrupted calls (core#1178).
type FailedTests = std::sync::Mutex<HashMap<(String, u32, u32), u32>>;

fn attempt_failures() -> &'static FailedTests {
    static S: std::sync::OnceLock<FailedTests> = std::sync::OnceLock::new();
    S.get_or_init(Default::default)
}

// (core#1674) What the seat's own layer refused inside the work tree, per unit attempt.
type Refusals = std::sync::Mutex<HashMap<(String, u32, u32), Vec<SeatRefusal>>>;

fn attempt_refusals() -> &'static Refusals {
    static S: std::sync::OnceLock<Refusals> = std::sync::OnceLock::new();
    S.get_or_init(Default::default)
}

/// (core#1674) The paths inside its work tree that this unit attempt's seat was refused by its
/// own layer (its CLI sandbox, a read-only mount, file permissions) and never wrote afterwards, in
/// the order first refused: work the step could not do, which no engine hook saw.
pub fn seat_refusals(run_id: &str, ord: u32, attempt: u32) -> Vec<SeatRefusal> {
    attempt_refusals()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&(run_id.to_string(), ord, attempt))
        .cloned()
        .unwrap_or_default()
}

/// Failed test results seen in this unit attempt's tool streams (core#1178).
pub fn failed_tests(run_id: &str, ord: u32, attempt: u32) -> u32 {
    attempt_failures()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&(run_id.to_string(), ord, attempt))
        .copied()
        .unwrap_or(0)
}

/// Forget a run's call budget (its end).
pub fn forget_run(run_id: &str) {
    crate::skill_use::forget_run(run_id);
    attempt_failures()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .retain(|(r, _, _), _| r != run_id);
    attempt_refusals()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .retain(|(r, _, _), _| r != run_id);
    shown()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .retain(|(r, _, _), _| r != run_id);
    attempt_usage()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .retain(|(r, _, _), _| r != run_id);
}

/// One unit attempt's live tool frames.
pub struct ToolActivitySink {
    run_id: String,
    ord: u32,
    attempt: u32,
    root: PathBuf,
    tx: Emit,
    open: HashMap<String, Open>,
    window: (Instant, usize),
    /// The seat key (`codex`, `pi`, `opencode#2`, …): every frame's `cli`, and the tool a
    /// heartbeat names.
    seat: String,
    /// When this attempt last sent any frame (epoch ms), shared with its [`Heartbeat`].
    last_frame: Arc<AtomicU64>,
    /// The attempt's live usage, shared with its [`Heartbeat`] and every other sink of the attempt.
    usage: SharedUsage,
    /// This sink's key in the attempt's usage (one invocation's stream).
    usage_id: u64,
}

impl ToolActivitySink {
    /// The sink for a dispatched unit's launch by seat `cli` (the launch's seat key, the one its
    /// `skillUsed` frames carry), `None` when its actor is not reachable from here.
    pub fn for_input(input: &crate::workflow::StepInput, cli: &str, root: &Path) -> Option<Self> {
        let tx: Sender<Command> = crate::power::actor_tx(input.process_gen)?;
        let tx = std::sync::Mutex::new(tx);
        Some(Self::for_launch(
            input,
            cli,
            root,
            Box::new(move |ev| {
                if let Ok(t) = tx.lock() {
                    let _ = t.send(Command::EmitEvent(ev));
                }
            }),
        ))
    }

    /// The sink for one launch of `input` by seat `cli`, its frames handed to `tx`. Every frame
    /// names the seat (core#1786): two seats of one step (a QE executor and its reviewer) share
    /// the unit's `ord`, so only `cli` tells their rows apart.
    pub(crate) fn for_launch(
        input: &crate::workflow::StepInput,
        cli: &str,
        root: &Path,
        tx: Box<dyn Fn(CoreEvent) + Send + Sync>,
    ) -> Self {
        Self::new(&input.run_id, input.unit.ord, input.attempt, root, tx).seat(cli)
    }

    pub fn new(
        run_id: &str,
        ord: u32,
        attempt: u32,
        root: &Path,
        tx: Box<dyn Fn(CoreEvent) + Send + Sync>,
    ) -> Self {
        Self {
            run_id: run_id.to_string(),
            ord,
            attempt,
            root: root.to_path_buf(),
            tx: Arc::from(tx),
            open: HashMap::new(),
            window: (Instant::now(), 0),
            seat: "seat".to_string(),
            last_frame: Arc::new(AtomicU64::new(now_ms())),
            usage: usage_of(run_id, ord, attempt),
            usage_id: next_sink_id(),
        }
    }

    /// The seat key every frame carries as `cli` (and a heartbeat names as its tool).
    pub fn seat(mut self, seat: &str) -> Self {
        self.seat = seat.to_string();
        self
    }

    /// The heartbeat of this attempt: it shares the emitter and the time of the last frame.
    pub fn heartbeat(&self) -> Heartbeat {
        Heartbeat {
            run_id: self.run_id.clone(),
            ord: self.ord,
            attempt: self.attempt,
            seat: self.seat.clone(),
            tx: Arc::clone(&self.tx),
            last_frame: Arc::clone(&self.last_frame),
            usage: Arc::clone(&self.usage),
        }
    }

    /// This invocation's running usage so far, a TOTAL of its own stream (fresh + cache input,
    /// output; `cost_usd` only where the stream states one). The frame carries the ATTEMPT's
    /// total: this invocation's plus every earlier one of the same attempt (a power build's
    /// turns), as the attempt's `cliUsage` sums them. A frame when it changed, at most one per
    /// [`USAGE_EVERY_MS`]; a newer total inside the limit is held for the next heartbeat tick or
    /// the close. It is not a tool frame: the "still working" clock is left alone.
    pub fn usage(&mut self, input_tokens: u64, output_tokens: u64, cost_usd: Option<f64>) {
        self.usage_at(now_ms(), input_tokens, output_tokens, cost_usd);
    }

    fn usage_at(&mut self, now: u64, input_tokens: u64, output_tokens: u64, cost_usd: Option<f64>) {
        if input_tokens == 0 && output_tokens == 0 {
            return;
        }
        let mut st = self.usage.lock().unwrap_or_else(|p| p.into_inner());
        st.turns
            .insert(self.usage_id, (input_tokens, output_tokens, cost_usd));
        let (i, o, c) =
            st.turns
                .values()
                .fold((0u64, 0u64, None::<f64>), |(i, o, c), (a, b, d)| {
                    let cost = match (c, d) {
                        (Some(x), Some(y)) => Some(x + y),
                        (x, y) => x.or(*y),
                    };
                    (i.saturating_add(*a), o.saturating_add(*b), cost)
                });
        // The same total again (claude repeats a message's usage on each of its blocks): nothing new.
        if st.latest == Some((i, o)) {
            return;
        }
        st.latest = Some((i, o));
        let ev = CoreEvent::UsageProgress {
            session: self.run_id.clone(),
            ord: self.ord,
            attempt: self.attempt,
            at: now as i64,
            input_tokens: i,
            output_tokens: o,
            cost_usd: c,
        };
        if st.sent_at == 0 || now.saturating_sub(st.sent_at) >= USAGE_EVERY_MS {
            st.held = None;
            st.sent_at = now;
            // Sent under the lock: no other thread's older total can follow it.
            (self.tx)(ev);
        } else {
            st.held = Some(ev);
        }
    }

    fn send(&self, ev: CoreEvent) {
        self.last_frame.store(now_ms(), Ordering::Relaxed);
        (self.tx)(ev);
    }

    /// Room to show one more call now. A shown call's finish needs no room: it was reserved.
    fn room(&mut self) -> bool {
        if self.window.0.elapsed().as_millis() >= WINDOW_MS {
            self.window = (Instant::now(), 0);
        }
        if self.window.1 >= WINDOW_CALLS {
            return false;
        }
        let mut s = shown().lock().unwrap_or_else(|p| p.into_inner());
        let n = s
            .entry((self.run_id.clone(), self.ord, self.attempt))
            .or_insert(0);
        if *n >= MAX_CALLS {
            return false;
        }
        *n += 1;
        self.window.1 += 1;
        true
    }

    /// A `tool_use` block: the call `id` of `tool` with `input` started.
    pub fn started(&mut self, id: &str, tool: &str, input: &Value) {
        if id.is_empty() || self.open.contains_key(id) || !self.room() {
            return;
        }
        let kind = kind_of(tool, input);
        let target = target_of(tool, input, &self.root);
        self.send(self.frame(id, "started", kind, tool, target.clone(), None, None));
        self.open.insert(
            id.to_string(),
            Open {
                at: Instant::now(),
                kind,
                tool: tool.to_string(),
                target,
            },
        );
    }

    /// A `tool_result` block answered call `id` (`ok`: it was not an error). Only a call shown
    /// starting is shown finishing, and always.
    pub fn finished(&mut self, id: &str, ok: bool) {
        let Some(o) = self.open.remove(id) else {
            return;
        };
        if o.kind == "test" && !ok {
            let mut failures = attempt_failures().lock().unwrap_or_else(|p| p.into_inner());
            let n = failures
                .entry((self.run_id.clone(), self.ord, self.attempt))
                .or_default();
            *n = n.saturating_add(1);
        }
        self.finish_frame(id, o, ok);
    }

    fn finish_frame(&self, id: &str, o: Open, ok: bool) {
        let ms = o.at.elapsed().as_millis() as u64;
        self.send(self.frame(
            id,
            "finished",
            o.kind,
            &o.tool,
            o.target,
            Some(ok),
            Some(ms),
        ));
    }

    /// The seat's stream closed (it ended, crashed, timed out or was cancelled): every call still
    /// open is shown finishing, not ok, so no subscriber is left holding a started call.
    pub fn close(&mut self) {
        let mut ids: Vec<String> = self.open.keys().cloned().collect();
        ids.sort();
        for id in ids {
            if let Some(o) = self.open.remove(&id) {
                self.finish_frame(&id, o, false);
            }
        }
        flush_usage(&self.usage, &self.tx, now_ms(), true);
    }

    #[allow(clippy::too_many_arguments)]
    fn frame(
        &self,
        id: &str,
        state: &str,
        kind: &str,
        tool: &str,
        target: Option<String>,
        ok: Option<bool>,
        duration_ms: Option<u64>,
    ) -> CoreEvent {
        CoreEvent::ToolActivity {
            session: self.run_id.clone(),
            ord: self.ord,
            attempt: self.attempt,
            cli: self.seat.clone(),
            at: crate::interaction::now_millis(),
            id: id.to_string(),
            state: state.to_string(),
            kind: kind.to_string(),
            tool: tool.to_string(),
            target,
            ok,
            duration_ms,
        }
    }
}

fn now_ms() -> u64 {
    crate::interaction::now_millis().max(0) as u64
}

/// A seat attempt's "still working" frame: sent from the runner's poll loop (never from the
/// stream, which says nothing while the seat is quiet) when no frame went out for
/// [`HEARTBEAT_MS`]. One frame per interval at most, `id` `working-<attempt>` (a subscriber updates
/// one row), `kind`/`state` `working`, `tool` the seat, `target` how long ago the seat last
/// printed anything, `durationMs` that same silence.
pub struct Heartbeat {
    run_id: String,
    ord: u32,
    attempt: u32,
    seat: String,
    tx: Emit,
    last_frame: Arc<AtomicU64>,
    usage: SharedUsage,
}

impl Heartbeat {
    /// One poll-loop tick: `last_output_ms` is when the seat last wrote a line (epoch ms).
    pub fn tick(&self, last_output_ms: u64) {
        self.tick_at(now_ms(), last_output_ms);
    }

    fn tick_at(&self, now: u64, last_output_ms: u64) {
        // A usage total held back by its limit goes out as soon as the limit allows.
        flush_usage(&self.usage, &self.tx, now, false);
        if now.saturating_sub(self.last_frame.load(Ordering::Relaxed)) < HEARTBEAT_MS {
            return;
        }
        self.last_frame.store(now, Ordering::Relaxed);
        let quiet = now.saturating_sub(last_output_ms);
        (self.tx)(CoreEvent::ToolActivity {
            session: self.run_id.clone(),
            ord: self.ord,
            attempt: self.attempt,
            cli: self.seat.clone(),
            at: now as i64,
            id: format!("working-{}", self.attempt),
            state: "working".to_string(),
            kind: "working".to_string(),
            tool: self.seat.clone(),
            target: Some(format!("last output {} s ago", quiet / 1000)),
            ok: None,
            duration_ms: Some(quiet),
        });
    }
}

/// A `codex exec --json` item event as a tool call: `(started, id, tool, input)` for an
/// `item.started` / `item.completed` whose item is a command, a file change, an MCP tool call or a
/// web search, in the claude tool words the frame already speaks (`Bash` + `command`, `Edit` +
/// `file_path`, `WebSearch` + `query`). `ok` on a completion: exit 0 / not failed. `None` for every
/// other event (reasoning, messages, turns).
pub fn codex_item(v: &Value) -> Option<CodexCall> {
    let started = match v.get("type").and_then(Value::as_str)? {
        "item.started" => true,
        "item.completed" => false,
        _ => return None,
    };
    let item = v.get("item")?;
    let id = item.get("id").and_then(Value::as_str)?.to_string();
    let status = item.get("status").and_then(Value::as_str).unwrap_or("");
    let failed = status == "failed" || status == "declined";
    let (tool, input, ok) = match item.get("type").and_then(Value::as_str)? {
        "command_execution" => {
            let cmd = match item.get("command") {
                Some(Value::String(c)) => c.clone(),
                Some(Value::Array(a)) => a
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" "),
                _ => String::new(),
            };
            let exit_ok = item
                .get("exit_code")
                .and_then(Value::as_i64)
                .map(|c| c == 0);
            (
                "Bash".to_string(),
                serde_json::json!({ "command": unwrap_shell(&cmd) }),
                exit_ok.unwrap_or(!failed) && !failed,
            )
        }
        "file_change" => {
            let path = item
                .get("changes")
                .and_then(Value::as_array)
                .and_then(|c| c.first())
                .and_then(|c| c.get("path"))
                .and_then(Value::as_str)
                .unwrap_or("");
            (
                "Edit".to_string(),
                serde_json::json!({ "file_path": path }),
                !failed,
            )
        }
        "mcp_tool_call" => {
            let server = item.get("server").and_then(Value::as_str).unwrap_or("mcp");
            let tool = item.get("tool").and_then(Value::as_str).unwrap_or("tool");
            (
                format!("mcp__{server}__{tool}"),
                Value::Null,
                !failed && item.get("error").is_none_or(Value::is_null),
            )
        }
        "web_search" => (
            "WebSearch".to_string(),
            serde_json::json!({ "query": item.get("query").and_then(Value::as_str).unwrap_or("") }),
            !failed,
        ),
        _ => return None,
    };
    // (core#1674) What the seat's own layer refused this call (a write a command's output shows
    // refused, or a file change codex could not apply), and what a file change that went through
    // wrote: every path it changed.
    let changed = || {
        item.get("changes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|c| c.get("path").and_then(Value::as_str))
            .map(str::to_string)
    };
    let kind = item.get("type").and_then(Value::as_str);
    let refused = match kind {
        _ if started => Vec::new(),
        Some("command_execution") => {
            let script = input.get("command").and_then(Value::as_str).unwrap_or("");
            if TEST_WORDS.iter().any(|w| script.contains(w)) {
                // A test run's output prints its fixtures' failures, not the seat's.
                Vec::new()
            } else {
                refusals_of(
                    item.get("aggregated_output")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                    script,
                )
            }
        }
        Some("file_change") if failed => changed()
            .map(|path| SeatRefusal {
                path,
                why: "the edit was not applied",
            })
            .collect(),
        _ => Vec::new(),
    };
    let wrote = match kind {
        Some("file_change") if !started && !failed => changed().collect(),
        _ => Vec::new(),
    };
    Some(CodexCall {
        started,
        id,
        tool,
        input,
        ok,
        refused,
        wrote,
    })
}

/// One codex item as a call ([`codex_item`]).
pub struct CodexCall {
    pub started: bool,
    pub id: String,
    pub tool: String,
    pub input: Value,
    pub ok: bool,
    /// (core#1674) What the seat's own layer refused this call, as the completed item showed it
    /// ([`refusals_of`]). Empty for a start and for every stream that shows no command output (pi).
    pub refused: Vec<SeatRefusal>,
    /// (core#1674) Every path a completed file change that went through wrote (codex's
    /// `changes`; the frame's `file_path` is only the first). Empty otherwise.
    pub wrote: Vec<String>,
}

/// (core#1674) One refusal the seat's own layer (its CLI sandbox, a read-only mount, file
/// permissions) gave a call, read off the call's output: the path, as the call named it, and the
/// system's words for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatRefusal {
    pub path: String,
    pub why: &'static str,
}

/// The system's words a refused file operation ends with (`<path>: <words>`), in the forms shells,
/// coreutils and Python print them.
const REFUSAL_WORDS: [&str; 3] = [
    "Permission denied",
    "Operation not permitted",
    "Read-only file system",
];

/// What a program other than the shell prints before the path it could not WRITE (coreutils:
/// `cp`/`install` `cannot create regular file`, `mkdir` `cannot create directory`, `ln`, `touch`,
/// `rm`, `mv`), longest first. A read (`cat`, `ls`' `cannot open directory`), an exec or a
/// language runtime's error (Python's `PermissionError` names a read and a write alike) is not a
/// refused write and is never read as one.
const WRITE_VERBS: [&str; 7] = [
    "cannot create regular file ",
    "cannot create symbolic link ",
    "failed to create symbolic link ",
    "cannot create directory ",
    "cannot touch ",
    "cannot remove ",
    "cannot move ",
];

/// (core#1674) The writes a command's output shows refused, given the script it ran (`script`):
/// - the shell's own redirect (`bash: line 1: <path>: Permission denied`, `/bin/sh: 1: cannot
///   create <path>: Read-only file system`), the first form only where the script redirects
///   (`>`/`>>`) to that path (the same words follow an exec of a file with no execute bit);
/// - a coreutils write ([`WRITE_VERBS`]: `touch: cannot touch '<path>': Operation not permitted`;
///   `mv` names the path it could not create, the last), or `tee: <path>: …`.
///
/// A line must END with the system's words ([`REFUSAL_WORDS`]). A relative path from a script that
/// changes directory (`cd`) is left out: which directory it named is not known. A line in any other
/// form, or naming no path, is not one: a missed refusal leaves the gate as it was, a wrong one
/// would hold a step's finished work.
pub fn refusals_of(output: &str, script: &str) -> Vec<SeatRefusal> {
    let quote = |c: char| matches!(c, '\'' | '"' | '`' | '\u{2018}' | '\u{2019}');
    let changes_dir = script
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | '{'))
        .any(|w| w == "cd" || w == "pushd");
    let mut out: Vec<SeatRefusal> = Vec::new();
    for line in output.lines().map(str::trim) {
        let Some(why) = REFUSAL_WORDS.iter().copied().find(|w| line.ends_with(w)) else {
            continue;
        };
        let Some(before) = line[..line.len() - why.len()].trim_end().strip_suffix(':') else {
            continue;
        };
        let Some((prog, rest)) = before.split_once(": ") else {
            continue;
        };
        let prog = prog.rsplit('/').next().unwrap_or(prog);
        let path = if matches!(prog, "sh" | "bash" | "zsh" | "dash") {
            // `line 1: ` (bash), `1: ` (dash).
            let rest = rest
                .strip_prefix("line ")
                .unwrap_or(rest)
                .split_once(": ")
                .filter(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                .map_or(rest, |(_, r)| r);
            match rest.strip_prefix("cannot create ") {
                Some(p) => p.trim_matches(quote).to_string(),
                None => {
                    let p = rest.trim_matches(quote);
                    if !redirected_to(script, p) {
                        continue;
                    }
                    p.to_string()
                }
            }
        } else if prog == "tee" {
            rest.trim_matches(quote).to_string()
        } else {
            let Some(named) = WRITE_VERBS.iter().find_map(|v| rest.strip_prefix(v)) else {
                continue;
            };
            // `cannot move 'a' to 'b'`: the one it could not create is the last.
            let named = match named.rsplit_once(" to ") {
                Some((_, to)) if rest.starts_with("cannot move ") => to,
                _ => named,
            };
            named.trim_matches(quote).to_string()
        };
        if path.trim().is_empty() || (changes_dir && !seat_absolute(&path)) {
            continue;
        }
        let r = SeatRefusal { path, why };
        if !out.contains(&r) {
            out.push(r);
        }
    }
    out
}

/// Whether `script` redirects output (`>`, `>>`, `>|`, `&>`) to `path`, quoted or not.
fn redirected_to(script: &str, path: &str) -> bool {
    !path.is_empty()
        && script.match_indices(path).any(|(at, _)| {
            let head = script[..at].trim_end_matches(['\'', '"']).trim_end();
            let ends = script[at + path.len()..]
                .trim_start_matches(['\'', '"'])
                .chars()
                .next()
                .is_none_or(|c| c.is_whitespace() || matches!(c, ';' | '&' | '|' | ')'));
            ends && head.trim_end_matches('|').ends_with('>')
        })
}

/// codex runs every command as `bash -lc '<script>'` (formatted with `shlex::try_join`, so the
/// script may carry `'\''`-style or `"\""`-style escapes): the frame shows the script, decoded, as
/// claude's `Bash` does — so the redactor sees exactly what the shell would run (xreview on #1207:
/// stripping only the outer quotes left `\"alice:secret\"` past the `--user` rule). Anything that
/// is not exactly `<sh|bash|zsh> -c|-lc <one script>` is shown as given.
fn unwrap_shell(cmd: &str) -> String {
    let Some(words) = shell_words(cmd) else {
        return cmd.to_string();
    };
    match words.as_slice() {
        [shell, flag, script]
            if matches!(
                shell.rsplit('/').next().unwrap_or(shell),
                "bash" | "zsh" | "sh"
            ) && matches!(flag.as_str(), "-c" | "-lc") =>
        {
            script.clone()
        }
        _ => cmd.to_string(),
    }
}

/// POSIX shell word splitting, no expansion: single quotes are literal, double quotes take `\` before
/// `"`, `\`, `$`, `` ` `` and a newline, a bare `\` escapes the next character. `None` on an
/// unterminated quote or a trailing `\`.
pub(crate) fn shell_words(s: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut have = false;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\'' => {
                have = true;
                loop {
                    match it.next()? {
                        '\'' => break,
                        ch => cur.push(ch),
                    }
                }
            }
            '"' => {
                have = true;
                loop {
                    match it.next()? {
                        '"' => break,
                        '\\' => match it.next()? {
                            e @ ('"' | '\\' | '$' | '`') => cur.push(e),
                            '\n' => {}
                            e => {
                                cur.push('\\');
                                cur.push(e);
                            }
                        },
                        ch => cur.push(ch),
                    }
                }
            }
            '\\' => {
                have = true;
                cur.push(it.next()?);
            }
            ch if ch.is_whitespace() => {
                if have {
                    out.push(std::mem::take(&mut cur));
                    have = false;
                }
            }
            ch => {
                have = true;
                cur.push(ch);
            }
        }
    }
    if have {
        out.push(cur);
    }
    Some(out)
}

/// A `pi --mode json` tool event as a call: `tool_execution_start` (`toolCallId`, `toolName`,
/// `args`) starts it and `tool_execution_end` (`isError`) finishes it. pi's tool names (`read`,
/// `bash`, `edit`, `write`, `grep`, `find`, `ls`) are said in the claude words the frame speaks.
/// `None` for every other event.
pub fn pi_event(v: &Value) -> Option<CodexCall> {
    let started = match v.get("type").and_then(Value::as_str)? {
        "tool_execution_start" => true,
        "tool_execution_end" => false,
        _ => return None,
    };
    let id = v
        .get("toolCallId")
        .or_else(|| v.get("id"))
        .and_then(Value::as_str)?
        .to_string();
    let name = v
        .get("toolName")
        .or_else(|| v.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("tool");
    let args = v
        .get("args")
        .or_else(|| v.get("input"))
        .cloned()
        .unwrap_or(Value::Null);
    let s = |k: &str| {
        args.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let path = || {
        let p = s("path");
        if p.is_empty() {
            s("file_path")
        } else {
            p
        }
    };
    let (tool, input) = match name {
        "read" => (
            "Read".to_string(),
            serde_json::json!({ "file_path": path() }),
        ),
        "edit" => (
            "Edit".to_string(),
            serde_json::json!({ "file_path": path() }),
        ),
        "write" => (
            "Write".to_string(),
            serde_json::json!({ "file_path": path() }),
        ),
        "bash" => (
            "Bash".to_string(),
            serde_json::json!({ "command": s("command") }),
        ),
        "grep" => (
            "Grep".to_string(),
            serde_json::json!({ "pattern": s("pattern"), "path": path() }),
        ),
        "find" | "ls" => (
            "Glob".to_string(),
            serde_json::json!({ "pattern": s("pattern"), "path": path() }),
        ),
        other => (other.to_string(), Value::Null),
    };
    let ok = !v.get("isError").and_then(Value::as_bool).unwrap_or(false);
    Some(CodexCall {
        started,
        id,
        tool,
        input,
        ok,
        refused: Vec::new(),
        wrote: Vec::new(),
    })
}

impl ToolActivitySink {
    /// A call read off a non-claude stream ([`codex_item`], [`pi_event`]). A completion whose start
    /// was never seen (codex emits a file change only when done) is shown starting and finishing.
    pub fn call(&mut self, c: &CodexCall) {
        if !c.started {
            self.note_refusals(c);
        }
        if c.started {
            self.started(&c.id, &c.tool, &c.input);
        } else {
            if !self.open.contains_key(&c.id) {
                self.started(&c.id, &c.tool, &c.input);
            }
            self.finished(&c.id, c.ok);
        }
    }
}

impl ToolActivitySink {
    /// (core#1674) Keep what the seat was refused inside its work tree (a path under the tree,
    /// never its `.git`), as the tree's own relative path. A later call that went through answers
    /// it: a file change that wrote it (any of its paths), a command redirecting to it, or one
    /// naming it that is not a plain read (`cat`, `ls`, …): the seat wrote it another way, say
    /// after a `chmod`. A clear by a command that only named it leaves the gate as it was before
    /// this check; a refusal kept past a write would hold finished work.
    fn note_refusals(&self, c: &CodexCall) {
        let key = (self.run_id.clone(), self.ord, self.attempt);
        let mut all = attempt_refusals().lock().unwrap_or_else(|p| p.into_inner());
        if c.ok {
            if let Some(list) = all.get_mut(&key) {
                let done: Vec<String> = c
                    .wrote
                    .iter()
                    .filter_map(|p| in_tree(&self.root, p))
                    .collect();
                let script = (c.tool == "Bash")
                    .then(|| c.input.get("command").and_then(Value::as_str))
                    .flatten()
                    .unwrap_or("");
                let root = self.root.to_string_lossy();
                let first = script.split_whitespace().next().unwrap_or("");
                let reads = matches!(
                    first.rsplit('/').next().unwrap_or(first),
                    "cat"
                        | "ls"
                        | "head"
                        | "tail"
                        | "stat"
                        | "wc"
                        | "grep"
                        | "rg"
                        | "file"
                        | "test"
                );
                list.retain(|r| {
                    let abs = format!("{}/{}", root.trim_end_matches('/'), r.path);
                    let named = [r.path.as_str(), abs.as_str()]
                        .into_iter()
                        .any(|p| redirected_to(script, p) || (!reads && script.contains(p)));
                    !done.contains(&r.path) && !named
                });
            }
        }
        for r in &c.refused {
            let Some(path) = in_tree(&self.root, &r.path) else {
                continue;
            };
            let list = all.entry(key.clone()).or_default();
            if !list.iter().any(|x| x.path == path) {
                list.push(SeatRefusal { path, why: r.why });
            }
        }
    }
}

/// (core#1674) Whether a seat's path is absolute. Seats print POSIX paths (a codex seat runs in a
/// Linux container) whatever the host, so `/work/a` is absolute on a Windows host too.
fn seat_absolute(path: &str) -> bool {
    path.starts_with('/') || Path::new(path).is_absolute()
}

/// (core#1674) `path` (as a seat named it: relative to its work tree, or absolute) as the tree's
/// own relative path (`..` resolved by its words), when it is under `root` and not in its `.git`;
/// `None` otherwise. Read as `/`-separated words, as the seat printed it.
fn in_tree(root: &Path, path: &str) -> Option<String> {
    let path = path.replace('\\', "/");
    let rel = if seat_absolute(&path) {
        let root = root.to_string_lossy().replace('\\', "/");
        path.strip_prefix(root.trim_end_matches('/'))?
            .strip_prefix('/')?
            .to_string()
    } else {
        path
    };
    let mut parts: Vec<&str> = Vec::new();
    for w in rel.split('/') {
        match w {
            "" | "." => {}
            // `src/../src/a.rs` is `src/a.rs`; a `..` above the tree leaves it.
            ".." => {
                parts.pop()?;
            }
            w => parts.push(w),
        }
    }
    if parts.is_empty() || parts.contains(&".git") {
        return None;
    }
    Some(parts.join("/"))
}

/// Words that make a shell command a test run.
const TEST_WORDS: [&str; 9] = [
    "cargo test",
    "cargo nextest",
    "vitest",
    "jest",
    "pytest",
    "npm test",
    "npm run test",
    "go test",
    "playwright test",
];

/// What a call does, in the frame's words.
pub fn kind_of(tool: &str, input: &Value) -> &'static str {
    match tool {
        "Read" | "NotebookRead" => "read",
        "Grep" | "Glob" | "LS" | "WebSearch" | "WebFetch" | "ToolSearch" => "search",
        "Edit" | "MultiEdit" | "NotebookEdit" => "edit",
        "Write" => "write",
        "Skill" => "skill",
        "Task" | "Agent" => "task",
        "Bash" | "BashOutput" => {
            let cmd = input.get("command").and_then(Value::as_str).unwrap_or("");
            if TEST_WORDS.iter().any(|w| cmd.contains(w)) {
                "test"
            } else {
                "run"
            }
        }
        _ => "other",
    }
}

/// What a call works on: a path made relative to `root`, a search pattern, or a redacted
/// command with its paths made relative too; at most [`TARGET_MAX`] characters.
pub fn target_of(tool: &str, input: &Value, root: &Path) -> Option<String> {
    let s = |k: &str| {
        input
            .get(k)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
    };
    let raw = match tool {
        "Bash" => s("command").map(|c| redact(&paths_in(c, root))),
        "Grep" | "Glob" => match (s("pattern"), s("path")) {
            (Some(p), Some(at)) => Some(format!("{p} in {}", relative(at, root))),
            (Some(p), None) => Some(p.to_string()),
            (None, at) => at.map(|a| relative(a, root)),
        },
        "Skill" => s("skill").or_else(|| s("name")).map(str::to_string),
        "Task" | "Agent" => s("description").map(str::to_string),
        "WebSearch" => s("query").map(str::to_string),
        "WebFetch" => s("url").map(redact),
        _ => s("file_path")
            .or_else(|| s("notebook_path"))
            .or_else(|| s("path"))
            .map(|p| relative(p, root)),
    }?;
    Some(clip(&raw))
}

fn home() -> Option<String> {
    std::env::var("HOME").ok().filter(|h| h.len() > 1)
}

/// `p` relative to `root` when it is inside it; a path outside it keeps only `~/` for the home
/// directory (no user name on the wire).
fn relative(p: &str, root: &Path) -> String {
    let path = Path::new(p);
    if let Ok(rest) = path.strip_prefix(root) {
        let r = rest.to_string_lossy().to_string();
        return if r.is_empty() { ".".into() } else { r };
    }
    if let Some(h) = home() {
        if let Ok(rest) = path.strip_prefix(Path::new(&h)) {
            return format!("~/{}", rest.to_string_lossy());
        }
    }
    p.to_string()
}

/// A command with the worktree's own paths made relative and the home directory shown as `~`
/// (review on #1195: a `cat` of a file under the home directory carried the user name).
fn paths_in(cmd: &str, root: &Path) -> String {
    let mut out = cmd.to_string();
    let r = root.to_string_lossy().trim_end_matches('/').to_string();
    if r.len() > 1 {
        out = out.replace(&format!("{r}/"), "").replace(&r, ".");
    }
    if let Some(h) = home() {
        out = out.replace(h.trim_end_matches('/'), "~");
    }
    out
}

/// A value as one whole shell word: a quoted fragment (single, or double with escapes) and the
/// bare or escaped characters after it (`'a'b`, `"a\"b"`), or bare and escaped characters alone
/// (`a\ b`; core#1577). A quote after a bare start is not taken in: in `echo 'TOKEN=v' && …` the
/// value is `v`, and the closing quote never opens a fragment that swallows the next command.
const VALUE: &str = r#"(?:(?:'[^']*'|"(?:[^"\\]|\\.)*")(?:\\.|[^\s'"\\])*|(?:\\.|[^\s'"\\])+)"#;
/// The words that say a name holds a secret (one list, for both spellings below).
macro_rules! secret_word {
    () => {
        r"(?i:token|secret|passw(?:or)?d|api[_-]?key|private[_-]?key|access[_-]?key|credential|auth)"
    };
}
const SECRET_WORD: &str = secret_word!();
/// A name that says it holds a secret.
const SECRET_NAME: &str = concat!(r"[A-Za-z0-9_.-]*", secret_word!(), r"[A-Za-z0-9_.-]*");

enum Cut {
    With(&'static str),
    ShortFlag,
}

fn redactors() -> &'static [(regex::Regex, Cut)] {
    static R: std::sync::OnceLock<Vec<(regex::Regex, Cut)>> = std::sync::OnceLock::new();
    R.get_or_init(|| {
        let re = |p: String| regex::Regex::new(&p).expect("redaction pattern");
        vec![
            // An auth header's value, quoted or not, with or without a scheme word.
            (
                re(r#"(?i)((?:proxy-)?authorization:\s*(?:bearer|basic|token|digest)?\s*)[^\s'"]+"#.into()),
                Cut::With("${1}***"),
            ),
            (re(r#"(?i)\b(bearer\s+)[^\s'"]+"#.into()), Cut::With("${1}***")),
            // Other secret-named headers (`X-Api-Key: …`, `Cookie: …`).
            (
                re(format!(r#"(?i)(\b(?:{SECRET_NAME}|cookie|x-api-key):\s*)[^\s'"]+"#)),
                Cut::With("${1}***"),
            ),
            // (crew#1623) A JSON member whose key names a secret (a CI log prints API bodies and
            // config dumps): `"password": "v"`, `'api_key':'v'`. The value is the one quoted string.
            (
                re(format!(
                    r#"(["']{SECRET_NAME}["']\s*:\s*)(?:"(?:[^"\\]|\\.)*"|'[^']*')"#
                )),
                Cut::With("${1}***"),
            ),
            // `NAME=value` and `--name=value` / `--name value` / `-p value` where the name says secret.
            // (core#1577) `name = value` too, and a quoted name: an ini / credentials-file line
            // (`aws_secret_access_key = …`), an `.npmrc` `//host/:_authToken=…`.
            (
                re(format!(r#"(\b{SECRET_NAME}['"]?[ \t]*=[ \t]*){VALUE}"#)),
                Cut::With("${1}***"),
            ),
            (re(format!(r"((?:^|\s)--?{SECRET_NAME}\s+){VALUE}")), Cut::With("${1}***")),
            (re(format!(r"((?:^|\s)-(?:u|p)\s+){VALUE}")), Cut::ShortFlag),
            (re(format!(r"((?:^|\s)--user(?:\s+|=)){VALUE}")), Cut::With("${1}***")),
            // (core#1577) `-uuser:password`, the attached spelling (a colon says it is a login).
            (re(format!(r#"((?:^|\s)-u)[^\s:'"]+:{VALUE}"#)), Cut::With("${1}***")),
            // Credentials in a URL: `user:password@` and (core#1577) a bare token as the userinfo,
            // `https://TOKEN@host/…` (a user name alone is cut too; it is often the token). The
            // userinfo ends the authority's first part: an `@` after `/`, `?` or `#` is not one.
            (re(r#"(://)[^/?#\s@'"]+@"#.into()), Cut::With("${1}***@")),
            // (core#1643 / W8) Bare tokens also occur in seat prose without a named field.
            (re(r"\bgh[pousr]_[A-Za-z0-9]{20,}".into()), Cut::With("***")),
            (re(r"\bgithub_pat_[A-Za-z0-9_]{20,}".into()), Cut::With("***")),
            (re(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b".into()), Cut::With("***")),
            (re(r"\bsk-(?:ant-|proj-|svc-)?[A-Za-z0-9_-]{20,}".into()), Cut::With("***")),
            (re(r"\bxox[abprs]-[A-Za-z0-9-]{10,}".into()), Cut::With("***")),
            (re(r"\bglpat-[A-Za-z0-9_-]{20,}".into()), Cut::With("***")),
            (re(r"\bnpm_[A-Za-z0-9]{36}".into()), Cut::With("***")),
        ]
    })
}

/// (core#1577) A config CLI's command head (`npm config`, `npm c`, `aws configure`, `git config`,
/// flags between allowed, also right after a quote or backtick: a reason quotes the command as
/// `` `npm config …` ``); one shell word after it (quoted fragments whole, so a quoted `&` or `;`
/// never ends the command, and an unquoted `|`, `;`, `&` or backtick does); and a word naming a
/// secret.
fn config_rules() -> &'static (regex::Regex, regex::Regex, regex::Regex) {
    static R: std::sync::OnceLock<(regex::Regex, regex::Regex, regex::Regex)> =
        std::sync::OnceLock::new();
    R.get_or_init(|| {
        let re = |p: &str| regex::Regex::new(p).expect("redaction pattern");
        (
            re(r#"(?:^|[\s;&|(`'"])(?:npm|pnpm|yarn|aws|git|gh|gcloud|az|docker|kubectl|helm|composer|pip|poetry|bundle|conda)(?:\s+-\S+)*\s+(?:config(?:ure)?|c)(?:[ \t]|$)"#),
            re(r#"^(?:'[^']*'|"(?:[^"\\]|\\.)*"|\\.|[^\s'"\\|;&`])+"#),
            re(SECRET_WORD),
        )
    })
}

/// Parentheses outside quotes and escapes, with byte offsets for slicing shell words.
fn unquoted_parens(text: &str) -> impl Iterator<Item = (usize, char)> + '_ {
    let mut quote = None;
    let mut escaped = false;
    text.char_indices().filter_map(move |(i, c)| {
        if escaped {
            escaped = false;
            return None;
        }
        if quote == Some('\'') {
            if c == '\'' {
                quote = None;
            }
            return None;
        }
        if c == '\\' {
            escaped = true;
            return None;
        }
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            return None;
        }
        match c {
            '\'' | '"' => quote = Some(c),
            '(' | ')' => return Some((i, c)),
            _ => {}
        }
        None
    })
}

/// (core#1577) In every config CLI command, the value of each `<key naming a secret> <value>` pair:
/// `npm config set //host/:_authToken …` (npm takes several pairs, its keys carry `/` and `:`),
/// `aws configure set --profile ci aws_secret_access_key …`. A key with `=` in it was already
/// judged as an assignment. A secret-named word right after a valued flag, followed by another
/// secret-named word and then a non-flag word, is the flag's value (`--profile prod-auth
/// aws_secret_access_key …`), so the next word is the key.
fn config_cuts(cmd: &str, head: &regex::Regex) -> Vec<(usize, usize)> {
    let (_, word, secret_word) = config_rules();
    let flag = |w: &str| w.starts_with('-');
    let secret = |w: &str| !flag(w) && !w.contains('=') && secret_word.is_match(w);
    let mut cut: Vec<(usize, usize)> = Vec::new();
    let mut from = 0;
    while from < cmd.len() {
        let Some(m) = head.find_at(cmd, from) else {
            break;
        };
        let mut words: Vec<&str> = Vec::new();
        let mut spans: Vec<(usize, usize)> = Vec::new();
        // Include the head's leading delimiter: it may be the opening `(` of `$(…)`.
        let depth = unquoted_parens(&cmd[..m.end()]).fold(0usize, |depth, (_, c)| {
            if c == '(' {
                depth + 1
            } else {
                depth.saturating_sub(1)
            }
        });
        let mut pos = m.end();
        loop {
            let rest = &cmd[pos..];
            let start = pos + (rest.len() - rest.trim_start_matches([' ', '\t']).len());
            match word.find(&cmd[start..]) {
                Some(w) if start > pos || spans.is_empty() => {
                    let close = if depth > 0 {
                        unquoted_parens(w.as_str())
                            .find(|(_, c)| *c == ')')
                            .map(|(i, _)| i)
                    } else {
                        None
                    };
                    let end = start + close.unwrap_or(w.end());
                    if end > start {
                        words.push(&cmd[start..end]);
                        spans.push((start, end));
                    }
                    pos = end;
                    if close.is_some() {
                        break;
                    }
                }
                _ => break,
            }
        }
        let mut i = 0;
        while i + 1 < words.len() {
            let flag_value = i > 0
                && flag(words[i - 1])
                && !words[i - 1].contains('=')
                && secret(words[i + 1])
                && words.get(i + 2).is_some_and(|w| !w.starts_with('-'));
            if secret(words[i]) && !flag_value {
                cut.push(spans[i + 1]);
                // (core#1589) A cut key can itself name another secret's value. Scoped npm
                // keys use the auth-key rule below, so certfile/keyfile paths stay visible.
                // Keep the original pair traversal as well: these cuts only add to its cuts.
                let mut key = i + 1;
                while key + 1 < words.len()
                    && secret(words[key])
                    && !words[key].trim_matches(['"', '\'']).starts_with("//")
                    && !flag(words[key + 1])
                {
                    cut.push(spans[key + 1]);
                    key += 1;
                }
                i += 2;
            } else {
                i += 1;
            }
        }
        // (core#1580) An .npmrc scoped AUTH key (`//host/:_authToken`, `:_auth`, `:_password`; not `:certfile` or
        // `:keyfile`, which hold paths) takes the next word wherever it
        // sits in the command: a secret-named word before it (`registry https://auth.example.test/`)
        // cannot hide its value. Added to the loop above, which cuts what it always cut.
        for (k, w) in words.iter().enumerate() {
            let key = w.trim_matches(['"', '\'']);
            let auth_key = [":_authToken", ":_auth", ":_password"]
                .iter()
                .any(|k| key.ends_with(k));
            if k + 1 < words.len() && key.starts_with("//") && auth_key && !flag(words[k + 1]) {
                cut.push(spans[k + 1]);
            }
        }
        // Resume before a closing `)` so another config command after it is still found.
        from = spans.last().map_or(m.end(), |&(_, end)| end);
    }
    cut
}

/// (core#1580) The same command head with VALUED global flags allowed before the subcommand
/// (`npm --userconfig ci.npmrc config set …`, `aws --profile p configure set …`). It is ADDED to
/// main's head (`config_rules().0`), never substituted for it: both heads cut, and
/// the cuts are merged, so everything main masks stays masked. A flag can take one value word,
/// including one starting with `-` (quoted fragments whole); it never crosses an unquoted `|`, `;`, `&`
/// or backtick, and the subcommand must be followed by a blank or the end, so a newline after it
/// ends the command (the next line is a command of its own).
fn valued_flag_head() -> &'static regex::Regex {
    static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| {
        regex::Regex::new(
            r#"(?:^|[\s;&|(`'"])(?:npm|pnpm|yarn|aws|git|gh|gcloud|az|docker|kubectl|helm|composer|pip|poetry|bundle|conda)(?:[ \t]+-[^\s|;&`]+(?:[ \t]+(?:'[^']*'|"(?:[^"\\]|\\.)*"|\\.|[^\s'"\\|;&`])(?:'[^']*'|"(?:[^"\\]|\\.)*"|\\.|[^\s'"\\|;&`])*)?)+[ \t]+(?:config(?:ure)?|c)(?:[ \t]|$)"#,
        )
        .expect("redaction pattern")
    })
}

/// Main's head and the valued-flag head, each cutting, the cuts merged (core#1580).
fn redact_config_pairs(cmd: &str) -> String {
    let mut cut = config_cuts(cmd, &config_rules().0);
    cut.extend(config_cuts(cmd, valued_flag_head()));
    cut.sort_unstable();
    let mut out = String::with_capacity(cmd.len());
    let mut last = 0;
    for (a, b) in cut {
        if a < last {
            last = last.max(b); // both heads cut this word: once is enough
            continue;
        }
        out.push_str(&cmd[last..a]);
        out.push_str("***");
        last = b;
    }
    out.push_str(&cmd[last..]);
    out
}

/// A shell line continuation: a backslash, any trailing blanks, and the newline.
fn continuation() -> &'static regex::Regex {
    static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| regex::Regex::new(r"\\[ \t]*\r?\n").expect("continuation pattern"))
}

/// (core#1575) Only these literal invocations give `-u` / `-p` a non-credential meaning.
/// Inspect the original text for every match: a previously cut operand is still an operand,
/// so `mkdir -p x -p secret` cannot exempt its second flag, nor can a wrapper exempt one.
fn keep_short_flag(cmd: &str, start: usize, head: &str) -> bool {
    let offset = head.find('-').expect("short flag");
    let flag = &head[offset..offset + 2];
    let before = &cmd[..start + offset];
    let invocation = before
        .rsplit([';', '&', '|', '\n', '(', '`'])
        .next()
        .unwrap_or("");
    if invocation.contains(['\'', '"', '\\']) {
        return false;
    }
    let assignment = |w: &&str| {
        w.split_once('=').is_some_and(|(name, _)| {
            let mut chars = name.chars();
            chars
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
    };
    let words: Vec<_> = invocation
        .split_whitespace()
        .skip_while(assignment)
        .collect();
    let flags = match words.as_slice() {
        ["mkdir", flags @ ..] if flag == "-p" => flags,
        ["env", flags @ ..] if flag == "-u" => flags,
        ["git", "push" | "branch", flags @ ..] if flag == "-u" => flags,
        _ => return false,
    };
    flags.iter().all(|w| w.starts_with('-'))
}

/// A command with secrets cut, quoted or not: auth header values, secret-named assignments, headers
/// and flags, config CLIs' secret keys, `-u` / `-p` / `--user` values, and credentials in a URL.
/// A shell line continuation is joined first, as the shell joins it, so a value on the next line
/// is cut like one on the same line (core#1577; also inside quotes, where the record then shows
/// the two lines joined).
pub fn redact(cmd: &str) -> String {
    redact_text(&continuation().replace_all(cmd, ""))
}

/// A bare key whose name says secret with a quoted value, as YAML writes it (`password: "v"`). The
/// header rule in [`redactors`] stops at a quote. A quote left open is cut to the end of its line.
pub(crate) fn redact_quoted_fields(text: &str) -> String {
    static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| {
        regex::Regex::new(&format!(
            r#"(\b{SECRET_NAME}:[ \t]*)(?:"(?:[^"\\\n]|\\.)*"?|'[^'\n]*'?)"#
        ))
        .expect("redaction pattern")
    })
    .replace_all(text, "${1}***")
    .into_owned()
}

/// Preserve the original line breaks in displayed evidence when the full shell-aware
/// matcher finds nothing to cut. If it cuts anything, use the same result as `redact`.
pub(crate) fn redact_evidence(text: &str) -> String {
    let joined = continuation().replace_all(text, "");
    let redacted = redact_text(&joined);
    if redacted == joined {
        text.to_owned()
    } else {
        redacted
    }
}

/// (core#1717) [`redact`] for prose (a CLI's stderr), whose line framing the refusal classifiers
/// read: each line is redacted on its own, so no pattern reaches into the next line
/// (`Authorization:` then `Not logged in`). A line ending in a continuation is redacted with the
/// next one joined when the join cuts something the two lines apart do not (a secret continued
/// onto the next line); otherwise the two lines keep their framing.
pub(crate) fn redact_prose(text: &str) -> String {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < lines.len() {
        if let Some(next) = lines
            .get(i + 1)
            .filter(|_| continuation().is_match(lines[i]))
        {
            let pair = format!("{}{next}", lines[i]);
            let joined = redact(&pair);
            let apart = format!("{}{}", redact_text(lines[i]), redact_text(next));
            if joined != continuation().replace_all(&apart, "") {
                out.push_str(&joined);
                i += 2;
                continue;
            }
        }
        out.push_str(&redact_text(lines[i]));
        i += 1;
    }
    out
}

/// [`redact`] without the line-continuation join.
fn redact_text(text: &str) -> String {
    let mut out = text.to_string();
    for (re, cut) in redactors() {
        out = match cut {
            Cut::With(with) => re.replace_all(&out, *with).into_owned(),
            Cut::ShortFlag => {
                let mut next = String::with_capacity(out.len());
                let mut last = 0;
                for caps in re.captures_iter(&out) {
                    let m = caps.get(0).expect("short flag match");
                    let head = caps.get(1).expect("short flag head");
                    next.push_str(&out[last..m.start()]);
                    if keep_short_flag(&out, head.start(), head.as_str()) {
                        next.push_str(m.as_str());
                    } else {
                        next.push_str(head.as_str());
                        next.push_str("***");
                    }
                    last = m.end();
                }
                next.push_str(&out[last..]);
                next
            }
        };
    }
    redact_config_pairs(&out)
}

#[cfg(test)]
mod redact_prose_tests {
    use super::redact_prose;

    /// core#1717: stderr prose keeps its lines, and a secret continued onto the next line is cut.
    #[test]
    fn prose_redaction_is_line_bound_and_cuts_a_continued_secret() {
        assert_eq!(
            redact_prose("Authorization:\nNot logged in\n"),
            "Authorization:\nNot logged in\n"
        );
        assert_eq!(
            redact_prose("diagnostic \\\nNot logged in"),
            "diagnostic \\\nNot logged in"
        );
        let continued = redact_prose("API_KEY=\\\nOpaqueValue0123456789\nNot logged in\n");
        assert!(!continued.contains("OpaqueValue0123456789"), "{continued}");
        assert!(continued.ends_with("\nNot logged in\n"), "{continued}");
        assert_eq!(redact_prose("TOKEN=abc def\n"), "TOKEN=*** def\n");
    }
}

/// core#1653: known text after a cut lets the matcher recognize lead-ins with whitespace.
/// Covers the 40-byte npm token and 28-byte auth lead-in; quoted values spanning more than
/// 256 bytes after a cut can exceed this limit. The last bytes wait for more text or finish.
const LIVE_REDACT_LOOKAHEAD: usize = 256;
/// core#1653: bound retained text even when a whitespace-free run has no safe cut.
const LIVE_REDACT_HOLD_MAX: usize = 16 * 1024;

/// core#1653: redact across chunk boundaries before either live-output stream sees text.
#[derive(Default)]
pub(crate) struct RedactStream {
    pending: String,
}

impl RedactStream {
    /// Release at the latest cut right after whitespace that leaves at least
    /// `LIVE_REDACT_LOOKAHEAD` bytes after it and satisfies the matcher check
    /// `redact(head) + redact(rest) == redact(pending)`; otherwise hold the text.
    /// Past `LIVE_REDACT_HOLD_MAX` with no such cut, a char-boundary cut bounds memory.
    /// Text that ends a line (not a shell continuation) is released whole at once: the engine's
    /// liveness notes end with a newline, and a stall watchdog reads them as the seat being alive.
    pub(crate) fn push(&mut self, chunk: &str) -> String {
        self.pending.push_str(chunk);
        let end = self.pending.len();
        if self.pending.ends_with('\n')
            && !continuation()
                .find_iter(&self.pending)
                .any(|m| m.end() == end)
        {
            return redact_evidence(&std::mem::take(&mut self.pending));
        }
        let Some(limit) = self.pending.len().checked_sub(LIVE_REDACT_LOOKAHEAD) else {
            return String::new();
        };
        let whole = redact(&self.pending);
        let cut = self
            .pending
            .char_indices()
            .rev()
            .filter_map(|(i, c)| {
                let s = i + c.len_utf8();
                (c.is_whitespace() && s <= limit).then_some(s)
            })
            .find(|&s| {
                let mut split = redact(&self.pending[..s]);
                split.push_str(&redact(&self.pending[s..]));
                split == whole
            });
        let cut = cut.or_else(|| {
            if self.pending.len() <= LIVE_REDACT_HOLD_MAX {
                return None;
            }
            // A whitespace-free run over 16 KiB can split a token (core#1653's bound).
            let mut s = limit;
            while !self.pending.is_char_boundary(s) {
                s -= 1;
            }
            Some(s)
        });
        match cut {
            Some(s) => {
                let released = redact_evidence(&self.pending[..s]);
                self.pending = self.pending[s..].to_string();
                released
            }
            None => String::new(),
        }
    }

    /// Return the whole tail, redacted, when the stream ends at a step result or cancel.
    pub(crate) fn finish(self) -> String {
        redact_evidence(&self.pending)
    }
}

/// The stored option a person picked from the event wire, which shows options redacted (core#1643):
/// the one comparison rule for every question's options, so the pick still resolves to the exact
/// original the seat offered.
pub(crate) fn original_option<'a>(options: &'a [String], shown: &str) -> Option<&'a String> {
    options.iter().find(|option| redact(option) == shown)
}

/// Cut secrets from JSON string values with the same matcher used for tool activity.
pub(crate) fn redact_json_strings(value: &mut Value) {
    redact_json_except(value, &[]);
}

/// [`redact_json_strings`], leaving every object member whose key is in `exempt` (at any depth)
/// byte-identical: identity and reference fields that consumers compare, key on or hand back.
pub(crate) fn redact_json_except(value: &mut Value, exempt: &[&str]) {
    match value {
        Value::String(text) => *text = redact(text),
        Value::Array(values) => {
            for value in values {
                redact_json_except(value, exempt);
            }
        }
        Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                if !exempt.contains(&key.as_str()) {
                    redact_json_except(value, exempt);
                }
            }
        }
        _ => {}
    }
}

/// Redact only the named record fields, leaving executable/replayed fields intact.
pub(crate) fn redact_fields(map: &mut serde_json::Map<String, Value>, keys: &[&str]) {
    for key in keys {
        if let Some(value) = map.get_mut(*key) {
            redact_json_strings(value);
        }
    }
}

fn clip(s: &str) -> String {
    let one_line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= TARGET_MAX {
        return one_line;
    }
    let mut cut: String = one_line.chars().take(TARGET_MAX - 1).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    /// (core#1674) The refused WRITES a codex command's output shows, read off the container
    /// capture `tests/fixtures/headless/codex-gw.ndjson` (a codex seat's own transcript): each
    /// refused path with the system's words. Its refused reads (`cat`, `ls`) are not writes.
    #[test]
    fn core1674_refusals_are_read_off_a_real_codex_transcript() {
        let fixture = include_str!("../tests/fixtures/headless/codex-gw.ndjson");
        let refused: Vec<(String, &str)> = fixture
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter_map(|v| codex_item(&v))
            .flat_map(|c| c.refused)
            .map(|r| (r.path, r.why))
            .collect();
        for want in [
            ("/tmp/outside/filetool-outside.txt", "Permission denied"),
            ("/tmp/outside/shell-outside.txt", "Permission denied"),
            ("/opt/rootfs-outside.txt", "Read-only file system"),
            ("/tmp/outside/child-sh-outside.txt", "Permission denied"),
            ("/tmp/outside/child-bash-outside.txt", "Permission denied"),
            ("/work/held/link.txt", "Permission denied"),
        ] {
            assert!(
                refused.iter().any(|(p, w)| p == want.0 && *w == want.1),
                "{want:?} in {refused:?}"
            );
        }
        for read in ["/tmp/outside", "/run/fake-secret/.ssh/id_rsa"] {
            assert!(!refused.iter().any(|(p, _)| p == read), "{read} is a read");
        }
    }

    /// (core#1674, review on #1850) Only a refused write is one: no read, exec, test run or
    /// pathless line; a path with spaces survives; a relative path after a `cd` is not placed.
    #[test]
    fn core1674_only_refused_writes_are_read_and_each_names_its_path() {
        let paths = |out: &str, script: &str| -> Vec<String> {
            refusals_of(out, script)
                .into_iter()
                .map(|r| r.path)
                .collect()
        };
        // Writes, in the forms coreutils and the shells print them.
        assert_eq!(
            paths(
                "touch: cannot touch 'src/new.rs': Operation not permitted",
                "touch src/new.rs"
            ),
            ["src/new.rs"]
        );
        assert_eq!(
            paths(
                "mv: cannot move 'src/old.rs' to 'src/new.rs': Permission denied",
                "mv src/old.rs src/new.rs"
            ),
            ["src/new.rs"]
        );
        assert_eq!(
            paths(
                "cp: cannot create symbolic link 'src/link': Permission denied",
                "cp -s a src/link"
            ),
            ["src/link"]
        );
        assert_eq!(
            paths(
                "bash: line 1: src/my module.rs: Permission denied",
                "echo x > 'src/my module.rs'"
            ),
            ["src/my module.rs"]
        );
        assert_eq!(
            paths(
                "tee: out/a.txt: Read-only file system",
                "echo x | tee out/a.txt"
            ),
            ["out/a.txt"]
        );
        // Not writes: a read, a listing, an exec of a file with no execute bit, a runtime's error,
        // a line naming no path, a shell line number, words mid-line.
        for (out, script) in [
            (
                "cat: src/private.txt: Permission denied",
                "cat src/private.txt",
            ),
            (
                "ls: cannot open directory 'src': Permission denied",
                "ls src",
            ),
            (
                "bash: line 1: ./scripts/run.sh: Permission denied",
                "./scripts/run.sh",
            ),
            (
                "PermissionError: [Errno 13] Permission denied: 'src/a.py'",
                "python3 x.py",
            ),
            ("Error: Operation not permitted", "node x.js"),
            ("/bin/sh: 1: Permission denied", "sh -c x"),
            ("bash: Permission denied", "x"),
            ("ping: sendto: Operation not permitted", "ping h"),
            ("Operation not permitted here", "x"),
        ] {
            assert!(paths(out, script).is_empty(), "{out}");
        }
        // A test run prints its fixtures' failures, not the seat's.
        let test_run = codex_item(&json!({"type": "item.completed", "item": {"id": "t",
            "type": "command_execution", "command": "bash -lc 'cargo test'",
            "aggregated_output": "touch: cannot touch 'src/x': Permission denied",
            "exit_code": 101, "status": "failed"}}))
        .unwrap();
        assert!(test_run.refused.is_empty());
        // After a `cd`, a relative path names a directory the line does not say.
        assert!(paths(
            "bash: line 1: a.rs: Permission denied",
            "cd src && echo x > a.rs"
        )
        .is_empty());
        assert_eq!(
            paths(
                "bash: line 1: /work/src/a.rs: Permission denied",
                "cd src && echo x > /work/src/a.rs"
            ),
            ["/work/src/a.rs"]
        );
        assert!(paths("rc=0\n", "true").is_empty());
    }

    /// (core#1674) Driven through the codex adapter as a seat's live stream is, with the work tree
    /// at `/work` (that capture's tree): only the refusal INSIDE the tree is kept for the attempt,
    /// as the tree's own path; refusals outside it are the boundary working, and a later edit
    /// that went through answers its path.
    #[test]
    fn core1674_the_attempt_keeps_only_refusals_inside_its_work_tree() {
        let run = "core1674-sink";
        let sink = ToolActivitySink::new(run, 2, 0, Path::new("/work"), Box::new(|_| {}));
        let mut codex = crate::execute_wrapped::CodexJsonl::with_activity(Some(sink));
        for line in include_str!("../tests/fixtures/headless/codex-gw.ndjson").lines() {
            let _ = crate::execute_wrapped::OutputAdapter::on_line(&mut codex, line);
        }
        let kept = seat_refusals(run, 2, 0);
        assert_eq!(
            kept,
            vec![SeatRefusal {
                path: "held/link.txt".into(),
                why: "Permission denied"
            }]
        );
        assert!(seat_refusals(run, 2, 1).is_empty(), "another attempt");
        // A `.git` path is the engine's, not the step's work; a file change codex could not
        // apply is a refusal; a later applied edit of it answers it.
        let mut sink = ToolActivitySink::new(run, 3, 0, Path::new("/work"), Box::new(|_| {}));
        let item = |status: &str, path: &str| {
            codex_item(
                &json!({"type": "item.completed", "item": {"id": format!("f-{status}"),
                "type": "file_change", "changes": [{"path": path, "kind": "update"}],
                "status": status}}),
            )
            .expect("a file change")
        };
        sink.call(
            &codex_item(
                &json!({"type": "item.completed", "item": {"id": "g", "type":
                "command_execution", "command": "echo x > /work/.git/index.lock",
                "aggregated_output":
                "/bin/bash: line 1: /work/.git/index.lock: Permission denied",
                "exit_code": 255, "status": "failed"}}),
            )
            .unwrap(),
        );
        sink.call(&item("failed", "/work/src/math.js"));
        assert_eq!(
            seat_refusals(run, 3, 0),
            vec![SeatRefusal {
                path: "src/math.js".into(),
                why: "the edit was not applied"
            }]
        );
        sink.call(&item("completed", "/work/src/math.js"));
        assert!(seat_refusals(run, 3, 0).is_empty());

        // (review on #1850) A failed two-file patch is answered by a patch that wrote both, and a
        // refused redirect by a later write of the same path in another form (`src/../`); a
        // command that only reads it answers nothing.
        let mut sink = ToolActivitySink::new(run, 4, 0, Path::new("/work"), Box::new(|_| {}));
        let patch = |status: &str| {
            codex_item(
                &json!({"type": "item.completed", "item": {"id": format!("p-{status}"),
                "type": "file_change", "status": status, "changes": [
                {"path": "/work/src/a.rs", "kind": "update"},
                {"path": "/work/src/b.rs", "kind": "update"}]}}),
            )
            .unwrap()
        };
        let cmd = |id: &str, script: &str, out: &str| {
            codex_item(&json!({"type": "item.completed", "item": {"id": id,
                "type": "command_execution", "command": format!("/bin/bash -lc '{script}'"),
                "aggregated_output": out, "exit_code": 0, "status": "completed"}}))
            .unwrap()
        };
        sink.call(&patch("failed"));
        sink.call(&cmd(
            "c1",
            "echo x > src/../src/c.rs; echo rc=$?",
            "bash: line 1: src/../src/c.rs: Permission denied\nrc=1",
        ));
        let paths = || -> Vec<String> {
            seat_refusals(run, 4, 0)
                .into_iter()
                .map(|r| r.path)
                .collect()
        };
        assert_eq!(paths(), ["src/a.rs", "src/b.rs", "src/c.rs"]);
        sink.call(&patch("completed"));
        assert_eq!(paths(), ["src/c.rs"]);
        sink.call(&cmd("c2", "cat src/c.rs", ""));
        assert_eq!(paths(), ["src/c.rs"], "a read answers nothing");
        sink.call(&cmd("c3", "chmod u+w src && printf y > /work/src/c.rs", ""));
        assert!(paths().is_empty());

        forget_run(run);
        assert!(seat_refusals(run, 2, 0).is_empty());
    }

    #[test]
    fn redact_stream_matches_whole_text_at_every_split() {
        let tokens = [
            format!(concat!("gh", "p_", "{}"), "Fake7".repeat(4)),
            format!(concat!("AK", "IA", "{}"), "FAKE1234".repeat(2)),
            format!(concat!("sk", "-ant-", "{}"), "Fake7".repeat(4)),
            format!(concat!("xo", "xb-", "{}"), "Fake7".repeat(4)),
            format!(concat!("gl", "pat-", "{}"), "Fake7".repeat(4)),
            format!(concat!("np", "m_", "{}"), "Fake1234".repeat(4) + "Abcd"),
            format!(concat!("github", "_pat_", "{}"), "Fake7".repeat(4)),
        ];
        let mut cases: Vec<String> = tokens
            .iter()
            .map(|token| format!("before {token} after"))
            .collect();
        cases.extend(
            [
                "Authorization: Bearer private-value",
                "invoke --token private-value",
                "NAME_TOKEN = \"private value\"",
                "npm config set //h/:_authToken private-value",
                "mkdir -p visible-directory",
            ]
            .into_iter()
            .map(str::to_string),
        );
        for case in cases {
            // core#1653: padding exercises releases before finish, including UTF-8 cuts.
            let whole = format!("préface {case} {}", "word ".repeat(60));
            let expected = redact(&whole);
            for split in whole
                .char_indices()
                .map(|(i, _)| i)
                .chain(std::iter::once(whole.len()))
            {
                let mut stream = RedactStream::default();
                let mut out = stream.push(&whole[..split]);
                out.push_str(&stream.push(&whole[split..]));
                out.push_str(&stream.finish());
                assert_eq!(out, expected, "split at {split}: {case}");
            }
            let mut stream = RedactStream::default();
            let mut out = String::new();
            // Three chunks split both the lead-in and its value.
            let first = whole.find(&case).unwrap() + 2;
            let second = first + case.len() / 2;
            for chunk in [&whole[..first], &whole[first..second], &whole[second..]] {
                out.push_str(&stream.push(chunk));
            }
            out.push_str(&stream.finish());
            assert_eq!(out, expected, "three chunks: {case}");
        }
    }

    #[test]
    fn a_quoted_value_after_a_bare_secret_key_is_cut_from_log_text() {
        for (text, expected) in [
            ("db_password: \"two words\"", "db_password: ***"),
            (
                "  api_key: 'synthetic value'\nport: 1",
                "  api_key: ***\nport: 1",
            ),
            (
                "{secret: \"a\\\"b\", name: \"kept\"}",
                "{secret: ***, name: \"kept\"}",
            ),
            (
                "password: \"open value\nnext line",
                "password: ***\nnext line",
            ),
            ("title: \"kept as it is\"", "title: \"kept as it is\""),
        ] {
            assert_eq!(crate::deliver_lift::redact_log_text(text), expected);
        }
    }

    #[test]
    fn evidence_keeps_source_continuations_and_cuts_continued_credentials() {
        let source = "#define EXAMPLE(x) \\\n    ((x) + 1)\n";
        let diagnostic = "NAME_TOKEN=\\\nSyntheticValue12345\n";
        assert_eq!(redact_evidence(source), source);
        assert_eq!(redact_evidence(diagnostic), redact(diagnostic));
        assert!(!redact_evidence(diagnostic).contains("SyntheticValue12345"));

        for (text, expected) in [
            (source, source.to_owned()),
            (diagnostic, redact(diagnostic)),
        ] {
            for split in 0..=text.len() {
                let mut stream = RedactStream::default();
                let mut displayed = stream.push(&text[..split]);
                displayed.push_str(&stream.push(&text[split..]));
                displayed.push_str(&stream.finish());
                assert_eq!(displayed, expected, "split at {split}");
            }
        }
    }

    #[test]
    fn redact_stream_keeps_context_across_whitespace_cuts() {
        for head in [
            "Authorization: Bearer ",
            "invoke --token ",
            "NAME_TOKEN = ",
            "npm config set //h/:_authToken ",
            "mkdir -p ",
        ] {
            // Keep the final space inside lookahead so cuts inside the lead-in are tried.
            let value = "v".repeat(LIVE_REDACT_LOOKAHEAD - 2);
            let whole = format!("before; {head}{value}");
            let mut stream = RedactStream::default();
            let mut out = stream.push(&format!("before; {head}"));
            out.push_str(&stream.push(&value));
            out.push_str(&stream.finish());
            assert_eq!(out, redact(&whole), "{head}");
        }
    }

    #[test]
    fn redact_stream_releases_a_finished_line_at_once_but_not_a_continuation() {
        // An engine liveness note is never held (core#1653).
        let mut stream = RedactStream::default();
        assert_eq!(stream.push("\nfloor - 5 min\n"), "\nfloor - 5 min\n");
        assert!(stream.pending.is_empty());
        // A continued line is held: the value on the next line is cut as in the whole text.
        let whole = "curl --token \\\nprivate-value next\n";
        let mut stream = RedactStream::default();
        assert_eq!(stream.push("curl --token \\\n"), "");
        let out = stream.push("private-value next\n");
        assert_eq!(out, redact(whole));
        assert!(!out.contains("private-value"), "{out}");
        assert!(stream.pending.is_empty());
    }

    #[test]
    fn redact_stream_bounds_whitespace_free_pending_on_char_boundaries() {
        let whole = "界".repeat(LIVE_REDACT_HOLD_MAX / 3 + 100);
        let mut stream = RedactStream::default();
        let mut out = stream.push(&whole);
        assert!(!out.is_empty(), "core#1653: an oversized blob must release");
        assert!(stream.pending.len() <= LIVE_REDACT_LOOKAHEAD + 3);
        assert!(stream.pending.len() <= LIVE_REDACT_HOLD_MAX);
        out.push_str(&stream.finish());
        assert_eq!(out, whole);
    }

    fn sink(root: &str, run: &str) -> (ToolActivitySink, Arc<Mutex<Vec<Value>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = Arc::clone(&seen);
        let s = ToolActivitySink::new(
            run,
            3,
            0,
            Path::new(root),
            Box::new(move |ev| s2.lock().unwrap().push(ev.to_json())),
        );
        (s, seen)
    }

    #[test]
    fn a_call_is_one_started_and_one_finished_frame_in_the_ui_shape() {
        let (mut s, seen) = sink("/w/repo", "run-1");
        s.started(
            "t1",
            "Read",
            &json!({"file_path": "/w/repo/src/api/routes.ts"}),
        );
        s.finished("t1", true);
        s.finished("t1", true); // a second answer for the same call is ignored
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "{seen:?}");
        let a = &seen[0];
        assert_eq!(a["type"], "toolActivity");
        assert_eq!(a["session"], "run-1");
        assert_eq!(a["ord"], 3);
        assert_eq!(a["attempt"], 0);
        assert_eq!(a["id"], "t1");
        assert_eq!(a["state"], "started");
        assert_eq!(a["kind"], "read");
        assert_eq!(a["tool"], "Read");
        assert_eq!(a["target"], "src/api/routes.ts");
        assert!(a["ok"].is_null() && a["durationMs"].is_null(), "{a}");
        assert!(a["at"].as_i64().unwrap() > 0);
        let b = &seen[1];
        assert_eq!(b["state"], "finished");
        assert_eq!(b["kind"], "read");
        assert_eq!(b["target"], "src/api/routes.ts");
        assert_eq!(b["ok"], true);
        assert!(b["durationMs"].as_u64().is_some(), "{b}");
    }

    /// (rig run 1d372696) codex's `exec --json` items drive the same frames: a command's start and
    /// its exit (its `bash -lc` wrapper unwrapped, so a test run reads as one), a file change seen
    /// only when done (started and finished at once), an MCP call; reasoning and messages say
    /// nothing. The unit's text is unchanged.
    #[test]
    fn the_codex_stream_sends_a_frame_per_item_as_it_arrives() {
        use crate::execute_wrapped::{CodexJsonl, OutputAdapter};
        let (s, seen) = sink("/w/repo", "run-1");
        let mut a = CodexJsonl::with_activity(Some(s));
        assert!(a.heartbeat().is_some());
        a.on_line(r#"{"type":"item.started","item":{"id":"item_1","type":"command_execution","command":"bash -lc 'cargo test --lib deliver_lift'","aggregated_output":"","exit_code":null,"status":"in_progress"}}"#);
        assert_eq!(seen.lock().unwrap().len(), 1, "the start is sent at once");
        a.on_line(r#"{"type":"item.completed","item":{"id":"item_1","type":"command_execution","command":"bash -lc 'cargo test --lib deliver_lift'","aggregated_output":"1 failed","exit_code":101,"status":"failed"}}"#);
        a.on_line(r#"{"type":"item.completed","item":{"id":"item_2","type":"reasoning","text":"thinking"}}"#);
        a.on_line(r#"{"type":"item.completed","item":{"id":"item_3","type":"file_change","changes":[{"path":"/w/repo/src/lib.rs","kind":"update"}],"status":"completed"}}"#);
        a.on_line(r#"{"type":"item.started","item":{"id":"item_4","type":"mcp_tool_call","server":"estate","tool":"search","status":"in_progress"}}"#);
        a.on_line(r#"{"type":"item.completed","item":{"id":"item_5","type":"agent_message","text":"VERDICT: PASS"}}"#);
        let out = a.finish();
        assert_eq!(
            out.text,
            vec!["VERDICT: PASS".to_string()],
            "the unit's text is as before"
        );
        let seen = seen.lock().unwrap();
        let rows: Vec<(String, String, String, String)> = seen
            .iter()
            .map(|f| {
                (
                    f["id"].as_str().unwrap().into(),
                    f["state"].as_str().unwrap().into(),
                    f["kind"].as_str().unwrap().into(),
                    f["target"].as_str().unwrap_or("").into(),
                )
            })
            .collect();
        let cmd = "cargo test --lib deliver_lift".to_string();
        assert_eq!(
            rows,
            vec![
                (
                    "item_1".into(),
                    "started".into(),
                    "test".into(),
                    cmd.clone()
                ),
                ("item_1".into(), "finished".into(), "test".into(), cmd),
                (
                    "item_3".into(),
                    "started".into(),
                    "edit".into(),
                    "src/lib.rs".into()
                ),
                (
                    "item_3".into(),
                    "finished".into(),
                    "edit".into(),
                    "src/lib.rs".into()
                ),
                ("item_4".into(), "started".into(), "other".into(), "".into()),
                // stdout closed with the MCP call still open: shown finishing, not ok.
                (
                    "item_4".into(),
                    "finished".into(),
                    "other".into(),
                    "".into()
                ),
            ]
        );
        assert_eq!(seen[1]["ok"], false, "exit 101");
        assert_eq!(seen[3]["ok"], true);
        assert_eq!(seen[4]["tool"], "mcp__estate__search");
        assert_eq!(seen[5]["ok"], false);
    }

    /// (xreview on #1207) codex's `bash -lc` script is DECODED before redaction, so a credential
    /// inside mixed quotes is cut as in the script itself; anything not `sh -c <script>` is kept.
    #[test]
    fn a_codex_command_is_decoded_before_it_is_redacted() {
        // shlex::try_join of ["bash", "-lc", script] for a script holding both quote kinds.
        let script = r#"curl --user "alice:example-secret" -H 'Accept: application/json' https://example.invalid"#;
        let joined = format!("bash -lc '{}'", script.replace('\'', r#"'"'"'"#));
        assert_eq!(unwrap_shell(&joined), script);
        let target = target_of(
            "Bash",
            &json!({"command": unwrap_shell(&joined)}),
            Path::new("/w"),
        )
        .unwrap();
        assert!(!target.contains("example-secret"), "{target}");
        let dq = r#"/bin/zsh -lc "TOKEN=\"s3cr3t\" npm test""#;
        assert_eq!(unwrap_shell(dq), r#"TOKEN="s3cr3t" npm test"#);
        assert!(!target_of(
            "Bash",
            &json!({"command": unwrap_shell(dq)}),
            Path::new("/w")
        )
        .unwrap()
        .contains("s3cr3t"));
        for kept in [
            "cargo test --lib",
            "bash -lc",
            "bash -x 'ls'",
            "bash -lc 'unterminated",
            "python -c 'print(1)'",
        ] {
            assert_eq!(unwrap_shell(kept), kept);
        }
    }

    /// pi's `--mode json` tool executions drive the same frames, in claude's tool words.
    #[test]
    fn the_pi_stream_sends_a_frame_per_tool_execution() {
        use crate::execute_wrapped::{OutputAdapter, PiJson};
        let (s, seen) = sink("/w/repo", "run-1");
        let mut a = PiJson::with_activity(Some(s));
        a.on_line(r#"{"type":"tool_execution_start","toolCallId":"c1","toolName":"read","args":{"path":"/w/repo/README.md"}}"#);
        a.on_line(r#"{"type":"tool_execution_end","toolCallId":"c1","toolName":"read","result":{},"isError":false}"#);
        a.on_line(r#"{"type":"tool_execution_start","toolCallId":"c2","toolName":"bash","args":{"command":"npx vitest run tests/a.test.ts"}}"#);
        a.on_line(r#"{"type":"tool_execution_end","toolCallId":"c2","toolName":"bash","result":{},"isError":true}"#);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 4, "{seen:?}");
        assert_eq!(seen[0]["kind"], "read");
        assert_eq!(seen[0]["tool"], "Read");
        assert_eq!(seen[0]["target"], "README.md");
        assert_eq!(seen[1]["ok"], true);
        assert_eq!(seen[2]["kind"], "test");
        assert_eq!(seen[3]["state"], "finished");
        assert_eq!(seen[3]["ok"], false);
    }

    /// A quiet seat shows it is alive: after 15 s with no frame, one `working` frame per interval
    /// saying how long ago it last printed; a tool frame resets the clock. A stream with no tool
    /// events (copilot's text) gets it through `QuietSeat`.
    #[test]
    fn a_quiet_seat_sends_one_working_frame_per_interval() {
        let (s, seen) = sink("/w/repo", "run-1");
        let s = s.seat("copilot");
        let hb = s.heartbeat();
        let t0 = now_ms();
        hb.tick_at(t0 + 5_000, t0);
        assert!(
            seen.lock().unwrap().is_empty(),
            "quiet for 5 s: nothing yet"
        );
        hb.tick_at(t0 + HEARTBEAT_MS + 1_000, t0 + 4_000);
        hb.tick_at(t0 + HEARTBEAT_MS + 2_000, t0 + 4_000);
        {
            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), 1, "one per interval: {seen:?}");
            let f = &seen[0];
            assert_eq!(f["type"], "toolActivity");
            assert_eq!(f["state"], "working");
            assert_eq!(f["kind"], "working");
            assert_eq!(f["tool"], "copilot");
            // (core#1786) A heartbeat names its seat as `cli` too.
            assert_eq!(f["cli"], "copilot");
            assert_eq!(f["id"], "working-0");
            assert_eq!(f["target"], "last output 12 s ago");
            assert_eq!(f["durationMs"], 12_000);
        }
        hb.tick_at(t0 + 2 * HEARTBEAT_MS + 1_000, t0 + 4_000);
        assert_eq!(
            seen.lock().unwrap().len(),
            2,
            "and again a full interval later"
        );
        // A tool frame resets the clock: a heartbeat waits a full interval after it.
        let mut s = s;
        s.started("t1", "Read", &json!({"file_path": "/w/repo/a"}));
        hb.tick(now_ms());
        assert_eq!(seen.lock().unwrap().len(), 3, "the tool frame only");
        use crate::execute_wrapped::{OutputAdapter, QuietSeat};
        let (q, _) = sink("/w/repo", "run-2");
        let quiet = QuietSeat {
            inner: Box::new(crate::execute_wrapped::CodexJsonl::default()),
            activity: Some(q),
        };
        assert!(quiet.heartbeat().is_some());
        // (xreview on #1207) A structured (container) launch is wrapped in `SessionTap`, which is
        // the adapter the runner asks: it hands the inner adapter's heartbeat through.
        let (c, _) = sink("/w/repo", "run-3");
        let (tap, _) = crate::headless::SessionTap::new(
            Box::new(crate::execute_wrapped::CodexJsonl::with_activity(Some(c))),
            wicked_apps_core::spawn::SeatCli::Codex,
        );
        assert!(tap.heartbeat().is_some());
    }

    /// The claude stream adapter drives the sink live: a `tool_use` line starts a call, the
    /// `tool_result` that answers it (by id) finishes it, an error result is `ok: false`.
    #[test]
    fn the_claude_stream_sends_a_frame_per_line_as_it_arrives() {
        use crate::execute_wrapped::{ClaudeStreamJson, OutputAdapter};
        let (s, seen) = sink("/w/repo", "run-1");
        let mut a = ClaudeStreamJson::with_activity(Some(s));
        a.on_line(r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tA","name":"Bash","input":{"command":"npx vitest run tests/x.test.ts"}}]}}"#);
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "the start is sent before the call returns"
        );
        a.on_line(r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tA","is_error":true,"content":"1 failed"}]}}"#);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert_eq!(seen[0]["kind"], "test");
        assert_eq!(seen[0]["target"], "npx vitest run tests/x.test.ts");
        assert_eq!(seen[1]["state"], "finished");
        assert_eq!(seen[1]["ok"], false);
    }

    /// (core#1178) only completed failing test calls count, across every turn of an attempt.
    #[test]
    fn failed_tests_count_results_across_turns_but_not_stream_close() {
        use crate::execute_wrapped::{ClaudeStreamJson, OutputAdapter};
        let run = "failed-tests-results";
        forget_run(run);
        for (command, error, want) in [
            ("npm test", false, 0),
            ("git status", true, 0),
            ("npm test", true, 1),
            ("npm test", true, 2),
        ] {
            let (s, _) = sink("/w/repo", run);
            let mut a = ClaudeStreamJson::with_activity(Some(s));
            a.on_line(
                &json!({"type": "assistant", "message": {"role": "assistant",
                    "content": [{"type": "tool_use", "id": "t", "name": "Bash",
                        "input": {"command": command}}]}})
                .to_string(),
            );
            a.on_line(
                &json!({"type": "user", "message": {"role": "user",
                    "content": [{"type": "tool_result", "tool_use_id": "t",
                        "is_error": error}]}})
                .to_string(),
            );
            assert_eq!(failed_tests(run, 3, 0), want);
        }
        let (mut s, _) = sink("/w/repo", run);
        s.started("open", "Bash", &json!({"command": "npm test"}));
        s.close();
        assert_eq!(failed_tests(run, 3, 0), 2);
        assert_eq!(failed_tests(run, 3, 1), 0, "attempts are isolated");
        forget_run(run);
        assert_eq!(failed_tests(run, 3, 0), 0);
    }

    #[test]
    fn kinds_follow_the_tool_and_a_test_command_is_a_test() {
        assert_eq!(
            kind_of(
                "Bash",
                &json!({"command": "npx vitest run tests/a.test.ts"})
            ),
            "test"
        );
        assert_eq!(
            kind_of("Bash", &json!({"command": "cargo test -p x"})),
            "test"
        );
        assert_eq!(kind_of("Bash", &json!({"command": "git status"})), "run");
        assert_eq!(kind_of("Grep", &json!({})), "search");
        assert_eq!(kind_of("Glob", &json!({})), "search");
        assert_eq!(kind_of("Edit", &json!({})), "edit");
        assert_eq!(kind_of("MultiEdit", &json!({})), "edit");
        assert_eq!(kind_of("Write", &json!({})), "write");
        assert_eq!(kind_of("Skill", &json!({})), "skill");
        assert_eq!(kind_of("Task", &json!({})), "task");
        assert_eq!(kind_of("mcp__x__y", &json!({})), "other");
    }

    #[test]
    fn targets_are_relative_redacted_and_clipped() {
        let root = Path::new("/w/repo");
        assert_eq!(
            target_of("Edit", &json!({"file_path": "/w/repo/a/b.rs"}), root).as_deref(),
            Some("a/b.rs")
        );
        assert_eq!(
            target_of(
                "Grep",
                &json!({"pattern": "fn x", "path": "/w/repo/src"}),
                root
            )
            .as_deref(),
            Some("fn x in src")
        );
        let bash = |c: &str| target_of("Bash", &json!({ "command": c }), root).unwrap();
        // Review on #1195: quoted values are the common case. The secrets are built at run time so
        // the source carries nothing secret-shaped (secret scanners read test files too).
        let v = |tag: &str| format!("{tag}{}", "Q7".repeat(4));
        let cases: Vec<(String, String)> = vec![
            (format!("GH_TOKEN={} curl https://h", v("a")), v("a")),
            (
                format!("curl -H 'Authorization: Basic {}' https://h", v("b")),
                v("b"),
            ),
            (
                format!("curl -H \"Authorization: token {}\" https://h", v("c")),
                v("c"),
            ),
            (
                format!("curl -H 'Authorization: {}' https://h", v("d")),
                v("d"),
            ),
            (
                format!("curl -H Authorization: Bearer {} https://h", v("e")),
                v("e"),
            ),
            (
                format!("PASSWORD='{} horse battery' ./check", v("f")),
                "horse".to_string(),
            ),
            (format!("tool --password {} run", v("g")), v("g")),
            (format!("tool --api-key={} run", v("h")), v("h")),
            (format!("curl -u alice:{} https://h", v("i")), v("i")),
            (
                format!("git clone https://bob:{}@example.test/x/y", v("j")),
                v("j"),
            ),
            (format!("curl -H 'X-Api-Key: {}' https://h", v("k")), v("k")),
            // core#1577: a bare token as a URL's userinfo, npm and AWS config values, and a value
            // after a shell line continuation.
            (
                format!("git push https://{}@example.test/o/r.git", v("l")),
                v("l"),
            ),
            (
                format!(
                    "npm config set //registry.example.test/:_authToken {}",
                    v("m")
                ),
                v("m"),
            ),
            (
                format!(
                    "echo '//registry.example.test/:_authToken={}' >> .npmrc",
                    v("n")
                ),
                v("n"),
            ),
            (
                format!(
                    "aws configure set --profile ci aws_secret_access_key {}",
                    v("o")
                ),
                v("o"),
            ),
            (
                format!("printf 'aws_session_token = {}' >> creds", v("p")),
                v("p"),
            ),
            (
                format!("curl --user \\\n  alice:{} https://h", v("q")),
                v("q"),
            ),
            (format!("tool --password \\\n {} run", v("r")), v("r")),
            (
                format!("curl -H 'Authorization: Bearer \\\r\n{}' https://h", v("s")),
                v("s"),
            ),
        ];
        for (cmd, secret) in &cases {
            let t = bash(cmd);
            assert!(!t.contains(secret.as_str()), "{cmd:?} -> {t:?}");
            assert!(t.contains("***"), "{cmd:?} -> {t:?}");
        }
        assert_eq!(
            bash("git status --short"),
            "git status --short",
            "nothing secret, nothing cut"
        );
        for kept in [
            "git clone https://example.test/o/r.git",
            "npm config set registry https://registry.example.test/",
            "aws configure set region eu-west-1",
        ] {
            assert_eq!(bash(kept), kept, "nothing secret, nothing cut");
        }
        // Paths in a command: the worktree's are relative, the home directory is `~`.
        assert_eq!(bash("cat /w/repo/src/a.rs"), "cat src/a.rs");
        if let Some(h) = home() {
            let t = bash(&format!("cat {h}/.config/app/settings"));
            assert_eq!(t, "cat ~/.config/app/settings");
        }
        let long = "x ".repeat(200);
        let t = target_of("Bash", &json!({ "command": long }), root).unwrap();
        assert_eq!(t.chars().count(), TARGET_MAX);
        assert!(t.ends_with('…'));
        assert_eq!(target_of("Bash", &json!({}), root), None);
    }

    /// Step 0: every cut row from core#1577/#1580, plus credential short flags.
    #[test]
    fn redact_never_under_redacts_what_main_masked() {
        let secret = format!("fake-regression-{}", "Q7".repeat(5));
        let rows = [
            "npm config set --global //h/:_authToken token{s} --location=user",
            "npm config --global set //h/:_authToken {s}",
            "aws configure set --profile \"ci account\" aws_secret_access_key {s}",
            "npm c set //h/:_authToken {s}",
            "refused: `npm config set //h/:_authToken {s}`",
            "sh -c 'npm config set //h/:_authToken {s}'",
            "aws configure set --profile prod-auth aws_secret_access_key {s}",
            "aws configure set --profile \"R&D\" aws_secret_access_key {s}",
            "npm config set registry https://r.example.test //h/:_authToken {s}",
            "npm config set //one/:_authToken {s} //two/:_authToken {s}",
            "npm config set //h/:_authToken 'prefix'{s}",
            "aws configure set aws_secret_access_key \"prefix\\\"{s}\"",
            "tool --password {s}\\ tail run",
            "npm config set '//h/:_authToken'={s}",
            "curl --user=bot:{s} https://h",
            "curl -ubot:{s} https://h",
            "curl --user \\  \n bot:{s} https://h",
            "git push https://{s}@example.test/o/r.git",
            "printf 'aws_session_token = {s}' >> creds",
            "aws_secret_access_key = {s}",
            "api_key = {s}",
            "password=\"{s}\"",
            "password='{s}'",
            "export API_KEY=\"{s}\"",
            "{\"password\":\"{s}\",\"api_key\": '{s}'}",
            "npm --userconfig ci.npmrc config set //registry/:_authToken {s}",
            "aws --profile p configure set aws_secret_access_key {s}",
            "aws --profile \"ci account\" --region eu-west-1 configure set aws_secret_access_key {s}",
            "aws --profile=p --no-cli-pager configure set aws_secret_access_key {s}",
            "out=$(aws --profile p configure set aws_secret_access_key {s})",
            "out=$(aws configure set aws_secret_access_key {s})",
            "echo `npm --userconfig cfg.npmrc config set //h/:_authToken {s}`",
            "aws --profile p configure set aws_secret_access_key {s}\necho READY",
            "cd x; npm --userconfig cfg.npmrc config set //h/:_authToken {s}; echo ok",
            "aws --profile p configure set aws_secret_access_key {s} && echo done",
            "true || aws --profile p configure set aws_secret_access_key {s} | cat",
            "AWS_PAGER= aws --profile p configure set aws_secret_access_key {s}",
            "FOO=1 BAR=2 npm --userconfig cfg.npmrc config set //h/:_authToken {s} --location=user",
            "sh -c 'aws --profile p configure set aws_secret_access_key {s}'",
            "out=$(aws --profile p configure set aws_secret_access_key {s}) echo token READY",
            "npm config set registry https://auth.example.test/ //h/:_authToken {s}",
            "npm config set registry https://auth.example.test/ \"//h/:_authToken\" {s}",
            "npm --userconfig cfg.npmrc config set registry https://auth.example.test/ //h/:_authToken {s} --location=user",
            "npm --userconfig cfg.npmrc config set //one/:_authToken {s} //two/:_authToken {s}",
            "npm config set //h/:_authToken {s}",
            "curl -u {s}: host",
            "curl -u {s}:password host",
            "sshpass -p {s} \\\n ssh h",
            "mysql -p {s}",
            "mysql -p {s} -p {s}",
            "tool -u {s}",
            "docker login -p {s}",
        ];
        for raw in rows {
            let cmd = raw.replace("{s}", &secret);
            let out = redact(&cmd);
            assert!(!out.contains(&secret), "{cmd:?} -> {out:?}");
        }
    }

    #[test]
    fn config_commands_respect_unquoted_substitution_boundaries() {
        let secret = format!("fake-config-{}", "Z9".repeat(5));
        let rows = [
            (
                "out=$(aws configure set aws_secret_access_key {s}) echo token READY",
                "out=$(aws configure set aws_secret_access_key ***) echo token READY",
            ),
            (
                "out=$(aws --profile p configure set aws_secret_access_key {s}) echo token READY",
                "out=$(aws --profile p configure set aws_secret_access_key ***) echo token READY",
            ),
            (
                "out=$(aws configure set aws_secret_access_key '{s})tail') echo token READY",
                "out=$(aws configure set aws_secret_access_key ***) echo token READY",
            ),
            (
                "out=$(aws --profile p configure set aws_secret_access_key \"{s})tail\") echo token READY",
                "out=$(aws --profile p configure set aws_secret_access_key ***) echo token READY",
            ),
            (
                "out=$(npm config set //h/:_authToken {s}\\)tail) echo token READY",
                "out=$(npm config set //h/:_authToken ***) echo token READY",
            ),
            (
                "out=$(aws --profile p configure set region \"eu)tail\" aws_secret_access_key {s}) echo token READY",
                "out=$(aws --profile p configure set region \"eu)tail\" aws_secret_access_key ***) echo token READY",
            ),
            (
                "out=$(aws configure set aws_secret_access_key {s}) npm config set //h/:_authToken {s}",
                "out=$(aws configure set aws_secret_access_key ***) npm config set //h/:_authToken ***",
            ),
            (
                "out=$(aws --profile p configure set aws_secret_access_key {s}) aws --profile p configure set aws_secret_access_key {s}",
                "out=$(aws --profile p configure set aws_secret_access_key ***) aws --profile p configure set aws_secret_access_key ***",
            ),
            (
                "npm config set //h/:_authToken {s})tail",
                "npm config set //h/:_authToken ***",
            ),
            (
                "echo '('; npm config set //h/:_authToken {s})tail",
                "echo '('; npm config set //h/:_authToken ***",
            ),
            (
                "echo \"escaped \\\"(\"; npm config set //h/:_authToken {s})tail",
                "echo \"escaped \\\"(\"; npm config set //h/:_authToken ***",
            ),
            (
                "echo \\(; npm config set //h/:_authToken {s})tail",
                "echo \\(; npm config set //h/:_authToken ***",
            ),
            (
                "aws --profile -x configure set aws_secret_access_key {s}",
                "aws --profile -x configure set aws_secret_access_key ***",
            ),
            (
                "aws --profile -x --region eu configure set aws_secret_access_key {s}",
                "aws --profile -x --region eu configure set aws_secret_access_key ***",
            ),
            (
                "npm config set registry https://auth.example.test/ aws_secret_access_key {s}",
                "npm config set registry https://auth.example.test/ *** ***",
            ),
            (
                "npm config set registry https://auth.example.test/ auth_key secret_key {s}",
                "npm config set registry https://auth.example.test/ *** *** ***",
            ),
        ];
        for (raw, want) in rows {
            let cmd = raw.replace("{s}", &secret);
            let out = redact(&cmd);
            assert_eq!(out, want, "{cmd:?}");
            assert!(!out.contains(&secret), "{cmd:?} -> {out:?}");
        }
        for kept in [
            "aws configure\necho token READY",
            "npm config\necho token READY",
            "aws --profile p configure\necho token READY",
            "echo '(already closed)' ; npm config set region eu)tail",
            "echo \\( ; npm config set region eu)tail",
        ] {
            assert_eq!(redact(kept), kept, "{kept:?}");
        }
    }

    #[test]
    fn only_known_noncredential_short_flag_invocations_keep_the_operand() {
        for kept in [
            "git push -u origin",
            "git branch -u origin/main",
            "mkdir -p /etc/x",
            "env -u VAR cmd",
            "FOO=1 BAR=2 git push --verbose -u origin",
            "mkdir --verbose -p /etc/x",
            "env --ignore-environment -u VAR cmd",
            "echo done; git push -u origin",
            "true && mkdir -p /etc/x",
            "true | env -u VAR cmd",
            "echo done\ngit push -u origin",
            "out=$(git push -u origin)",
            "echo `git push -u origin`",
        ] {
            assert_eq!(redact(kept), kept, "{kept:?}");
        }
        let secret = format!("fake-short-flag-{}", "Q7".repeat(5));
        for (raw, want) in [
            (
                "sshpass -p {s} git push -u origin",
                "sshpass -p *** git push -u ***",
            ),
            ("mkdir -p x -p {s}", "mkdir -p x -p ***"),
            ("git push remote -u {s}", "git push remote -u ***"),
            ("sudo mkdir -p {s}", "sudo mkdir -p ***"),
            ("sh -c 'mkdir -p {s}'", "sh -c 'mkdir -p ***'"),
            ("'mkdir' -p {s}", "'mkdir' -p ***"),
            ("mkdir -u {s}", "mkdir -u ***"),
            ("env -p {s}", "env -p ***"),
            ("git checkout -u {s}", "git checkout -u ***"),
            ("9BAD=1 mkdir -p {s}", "9BAD=1 mkdir -p ***"),
        ] {
            let cmd = raw.replace("{s}", &secret);
            assert_eq!(redact(&cmd), want, "{cmd:?}");
        }
    }

    #[test]
    fn bare_tokens_are_cut_in_prose() {
        let mut tokens = Vec::new();
        for kind in ['p', 'o', 'u', 's', 'r'] {
            tokens.push(format!("gh{kind}_{}", "Fake7".repeat(4)));
        }
        tokens.push(format!("github_{}{}", "pat_", "Fake_7".repeat(4)));
        for prefix in ["AKIA", "ASIA"] {
            tokens.push(format!("{prefix}{}", "FAKE".repeat(4)));
        }
        for prefix in ["", "ant-", "proj-", "svc-"] {
            tokens.push(format!("sk-{prefix}{}", "Fake_7-".repeat(4)));
        }
        for kind in ['a', 'b', 'p', 'r', 's'] {
            tokens.push(format!("xox{kind}-{}", "fake-7".repeat(2)));
        }
        tokens.push(format!("glpat-{}", "Fake_7-".repeat(4)));
        tokens.push(format!("npm_{}", "Fake77".repeat(6)));
        for token in tokens {
            let cmd = format!("I used {token} to push");
            let out = redact(&cmd);
            assert_eq!(out, "I used *** to push", "{cmd:?}");
            assert!(!out.contains(&token), "{cmd:?} -> {out:?}");
        }
        let ordinary = "task-runner skeleton-key";
        assert_eq!(redact(ordinary), ordinary);
    }

    /// core#1577 (codex r1 on the fix): each shape the redactor missed, with what it must record. The
    /// secret is built at run time (secret scanners read test files too); `{s}` marks it.
    #[test]
    fn the_redactor_cuts_every_reported_shape_and_keeps_ordinary_commands() {
        let secret = format!("core1577{}", "Q7".repeat(5));
        let cut: &[(&str, &str)] = &[
            (
                "npm config set --global //h/:_authToken token{s} --location=user",
                "npm config set --global //h/:_authToken *** --location=user",
            ),
            (
                "npm config --global set //h/:_authToken {s}",
                "npm config --global set //h/:_authToken ***",
            ),
            (
                "aws configure set --profile \"ci account\" aws_secret_access_key {s}",
                "aws configure set --profile \"ci account\" aws_secret_access_key ***",
            ),
            (
                "npm c set //h/:_authToken {s}",
                "npm c set //h/:_authToken ***",
            ),
            // A refusal reason quotes the command in backticks; a shell may run it quoted.
            (
                "refused: `npm config set //h/:_authToken {s}`",
                "refused: `npm config set //h/:_authToken ***`",
            ),
            (
                "sh -c 'npm config set //h/:_authToken {s}'",
                "sh -c 'npm config set //h/:_authToken ***'",
            ),
            // codex r2: a flag's value naming a secret is not the key; a quoted `&` is not the end.
            (
                "aws configure set --profile prod-auth aws_secret_access_key {s}",
                "aws configure set --profile prod-auth aws_secret_access_key ***",
            ),
            (
                "aws configure set --profile \"R&D\" aws_secret_access_key {s}",
                "aws configure set --profile \"R&D\" aws_secret_access_key ***",
            ),
            (
                "npm config set registry https://r.example.test //h/:_authToken {s}",
                "npm config set registry https://r.example.test //h/:_authToken ***",
            ),
            (
                "npm config set //one/:_authToken {s} //two/:_authToken {s}",
                "npm config set //one/:_authToken *** //two/:_authToken ***",
            ),
            (
                "npm config set //h/:_authToken 'prefix'{s}",
                "npm config set //h/:_authToken ***",
            ),
            (
                "aws configure set aws_secret_access_key \"prefix\\\"{s}\"",
                "aws configure set aws_secret_access_key ***",
            ),
            ("tool --password {s}\\ tail run", "tool --password *** run"),
            (
                "npm config set '//h/:_authToken'={s}",
                "npm config set '//h/:_authToken'=***",
            ),
            ("curl --user=bot:{s} https://h", "curl --user=*** https://h"),
            ("curl -ubot:{s} https://h", "curl -u*** https://h"),
            (
                "curl --user \\  \n bot:{s} https://h",
                "curl --user  *** https://h",
            ),
            (
                "git push https://{s}@example.test/o/r.git",
                "git push https://***@example.test/o/r.git",
            ),
            (
                "printf 'aws_session_token = {s}' >> creds",
                "printf 'aws_session_token = ***' >> creds",
            ),
            // (crew#1623) A CI log's bare lines: spaced `key = value`, quoted passwords.
            ("aws_secret_access_key = {s}", "aws_secret_access_key = ***"),
            ("api_key = {s}", "api_key = ***"),
            ("password=\"{s}\"", "password=***"),
            ("password='{s}'", "password=***"),
            ("export API_KEY=\"{s}\"", "export API_KEY=***"),
            (
                "{\"password\":\"{s}\",\"api_key\": '{s}'}",
                "{\"password\":***,\"api_key\": ***}",
            ),
        ];
        for (raw, want) in cut {
            let cmd = raw.replace("{s}", &secret);
            assert_eq!(redact(&cmd), *want, "{cmd:?}");
        }
        let kept: &[(&str, &str)] = &[
            // An `@` after `?` or `#` is not userinfo: the destination is recorded as it was.
            (
                "curl 'https://example.test?email=alice@example.org'",
                "curl 'https://example.test?email=alice@example.org'",
            ),
            (
                "curl https://example.test/#a@b",
                "curl https://example.test/#a@b",
            ),
            // A key already cut as an assignment never takes the next word for its value.
            (
                "npm config set //h/:_authToken=v --location=user",
                "npm config set //h/:_authToken=*** --location=user",
            ),
            (
                "git config --global user.name 'Jane Doe'",
                "git config --global user.name 'Jane Doe'",
            ),
            (
                "vim config/a.json src/auth.ts other",
                "vim config/a.json src/auth.ts other",
            ),
            ("cp -pR a b", "cp -pR a b"),
            // codex r2: `config` as a search word is not a config CLI, and a quoted assignment's
            // closing quote never swallows the next command.
            (
                "rg config src/auth.rs src/lib.rs",
                "rg config src/auth.rs src/lib.rs",
            ),
            (
                "echo 'TOKEN=v' && echo 'done'",
                "echo 'TOKEN=***' && echo 'done'",
            ),
            (
                "cargo test config_auth -- --nocapture",
                "cargo test config_auth -- --nocapture",
            ),
        ];
        for (raw, want) in kept {
            assert_eq!(redact(raw), *want, "{raw:?}");
        }
    }

    /// core#1580: the two shapes #1579 left, ADDITIVELY. A valued global flag before the config
    /// subcommand is skipped as well as main's valueless ones; main's matcher and its whole table
    /// above stay as they were. Every wrapper below (command substitution, a newline, `;` / `&&`,
    /// a `VAR=` assignment) is checked against what ends the command and what must survive it.
    #[test]
    fn a_valued_global_flag_before_the_config_subcommand_does_not_hide_the_secret() {
        let secret = format!("core1580{}", "Z9".repeat(5));
        let cut: &[(&str, &str)] = &[
            (
                "npm --userconfig ci.npmrc config set //registry/:_authToken {s}",
                "npm --userconfig ci.npmrc config set //registry/:_authToken ***",
            ),
            (
                "aws --profile p configure set aws_secret_access_key {s}",
                "aws --profile p configure set aws_secret_access_key ***",
            ),
            (
                "aws --profile \"ci account\" --region eu-west-1 configure set aws_secret_access_key {s}",
                "aws --profile \"ci account\" --region eu-west-1 configure set aws_secret_access_key ***",
            ),
            (
                "aws --profile=p --no-cli-pager configure set aws_secret_access_key {s}",
                "aws --profile=p --no-cli-pager configure set aws_secret_access_key ***",
            ),
            // Command substitution: keep the closing `)` after cutting the value.
            (
                "out=$(aws --profile p configure set aws_secret_access_key {s})",
                "out=$(aws --profile p configure set aws_secret_access_key ***)",
            ),
            (
                "out=$(aws configure set aws_secret_access_key {s})",
                "out=$(aws configure set aws_secret_access_key ***)",
            ),
            (
                "echo `npm --userconfig cfg.npmrc config set //h/:_authToken {s}`",
                "echo `npm --userconfig cfg.npmrc config set //h/:_authToken ***`",
            ),
            // A newline ends the command; the next one is recorded as it was.
            (
                "aws --profile p configure set aws_secret_access_key {s}\necho READY",
                "aws --profile p configure set aws_secret_access_key ***\necho READY",
            ),
            // `;`, `&&`, `||`, `|` end it too.
            (
                "cd x; npm --userconfig cfg.npmrc config set //h/:_authToken {s}; echo ok",
                "cd x; npm --userconfig cfg.npmrc config set //h/:_authToken ***; echo ok",
            ),
            (
                "aws --profile p configure set aws_secret_access_key {s} && echo done",
                "aws --profile p configure set aws_secret_access_key *** && echo done",
            ),
            (
                "true || aws --profile p configure set aws_secret_access_key {s} | cat",
                "true || aws --profile p configure set aws_secret_access_key *** | cat",
            ),
            // Assignments before the tool.
            (
                "AWS_PAGER= aws --profile p configure set aws_secret_access_key {s}",
                "AWS_PAGER= aws --profile p configure set aws_secret_access_key ***",
            ),
            (
                "FOO=1 BAR=2 npm --userconfig cfg.npmrc config set //h/:_authToken {s} --location=user",
                "FOO=1 BAR=2 npm --userconfig cfg.npmrc config set //h/:_authToken *** --location=user",
            ),
            (
                "sh -c 'aws --profile p configure set aws_secret_access_key {s}'",
                "sh -c 'aws --profile p configure set aws_secret_access_key ***'",
            ),
            // `)` ends the added head's command; a following word is its own command.
            (
                "out=$(aws --profile p configure set aws_secret_access_key {s}) echo token READY",
                "out=$(aws --profile p configure set aws_secret_access_key ***) echo token READY",
            ),
            // The issue's other shape: a secret-named word ahead of the key does not hide its value
            // (main cuts the key word there; the value is cut as well).
            (
                "npm config set registry https://auth.example.test/ //h/:_authToken {s}",
                "npm config set registry https://auth.example.test/ *** ***",
            ),
            (
                "npm config set registry https://auth.example.test/ \"//h/:_authToken\" {s}",
                "npm config set registry https://auth.example.test/ *** ***",
            ),
            (
                "npm --userconfig cfg.npmrc config set registry https://auth.example.test/ //h/:_authToken {s} --location=user",
                "npm --userconfig cfg.npmrc config set registry https://auth.example.test/ *** *** --location=user",
            ),
            // A later pair on the same command, and main's own head, are cut once, not twice.
            (
                "npm --userconfig cfg.npmrc config set //one/:_authToken {s} //two/:_authToken {s}",
                "npm --userconfig cfg.npmrc config set //one/:_authToken *** //two/:_authToken ***",
            ),
            (
                "npm config set //h/:_authToken {s}",
                "npm config set //h/:_authToken ***",
            ),
        ];
        for (raw, want) in cut {
            let cmd = raw.replace("{s}", &secret);
            assert_eq!(redact(&cmd), *want, "{cmd:?}");
            assert!(!redact(&cmd).contains(&secret), "{cmd:?}");
        }
        let kept: &[&str] = &[
            "npm --userconfig ci.npmrc config set registry https://registry.example.test/",
            "aws --profile p configure set region eu-west-1",
            "git -C repo config user.name Example",
            "git --git-dir x config user.name Example\necho READY",
            "git config user.name Example\necho READY",
            "out=$(git -C repo config user.name Example)",
            "aws --profile p configure\necho token READY",
            "git -C repo log --oneline -n 3",
            "npm --prefix app install left-pad",
        ];
        for raw in kept {
            assert_eq!(redact(raw), *raw, "{raw:?}");
        }
        // Scoped npm config that is not an auth key holds a path, not a secret: the value after
        // it is kept (the key word is cut by main's own rule, as it always was).
        for (raw, want) in [
            (
                "npm config set registry https://auth.example.test/ //auth.example.test/:certfile cert.pem",
                "npm config set registry https://auth.example.test/ *** cert.pem",
            ),
            (
                "npm config set registry https://auth.example.test/ //h/:keyfile key.pem",
                "npm config set registry https://auth.example.test/ *** key.pem",
            ),
        ] {
            assert_eq!(redact(raw), want, "{raw:?}");
        }
    }

    #[test]
    fn a_burst_is_cut_but_a_shown_start_always_finishes() {
        let (mut s, seen) = sink("/w", "burst-run");
        for i in 0..(WINDOW_CALLS + 10) {
            s.started(&format!("t{i}"), "Read", &json!({"file_path": "/w/a"}));
        }
        assert_eq!(
            seen.lock().unwrap().len(),
            WINDOW_CALLS,
            "starts beyond the window are dropped"
        );
        for i in 0..(WINDOW_CALLS + 10) {
            s.finished(&format!("t{i}"), true);
        }
        let all = seen.lock().unwrap();
        let finished = all.iter().filter(|f| f["state"] == "finished").count();
        assert_eq!(
            finished, WINDOW_CALLS,
            "every shown start finishes, no unshown one does"
        );
    }

    /// Review on #1195: the attempt's budget is shared by every turn's sink, and a shown call's
    /// finish is reserved even when the budget is spent.
    #[test]
    fn the_attempt_budget_spans_turns_and_never_eats_a_finish() {
        let run = "budget-run";
        {
            let mut n = shown().lock().unwrap();
            n.insert((run.to_string(), 3, 0), MAX_CALLS - 1);
        }
        let (mut turn1, seen) = sink("/w", run);
        turn1.started("a", "Read", &json!({}));
        turn1.started("b", "Read", &json!({}));
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "the last call of the budget is shown, the next is not"
        );
        turn1.finished("a", true);
        assert_eq!(
            seen.lock().unwrap().len(),
            2,
            "its finish is shown though the budget is spent"
        );
        let (mut turn2, seen2) = sink("/w", run);
        turn2.started("c", "Read", &json!({}));
        assert!(
            seen2.lock().unwrap().is_empty(),
            "a new turn's sink shares the spent budget"
        );
        forget_run(run);
        turn2.started("d", "Read", &json!({}));
        assert_eq!(seen2.lock().unwrap().len(), 1, "the run's end releases it");
        forget_run(run);
    }

    /// Review on #1195: a stream that closes with calls open shows them finishing, not ok.
    #[test]
    fn a_closed_stream_finishes_every_open_call_not_ok() {
        let (mut s, seen) = sink("/w", "close-run");
        s.started("x", "Bash", &json!({"command": "sleep 100"}));
        s.started("y", "Read", &json!({"file_path": "/w/a"}));
        s.close();
        let seen = seen.lock().unwrap();
        let fin: Vec<_> = seen.iter().filter(|f| f["state"] == "finished").collect();
        assert_eq!(fin.len(), 2, "{seen:?}");
        assert!(fin.iter().all(|f| f["ok"] == false));
        forget_run("close-run");
    }

    /// (operator 2026-10-30, live token meter) Claude's assistant messages carry usage: the sink
    /// gets the attempt's running TOTAL (fresh + cache input; a message's repeated blocks count
    /// once, its newest numbers win), one frame per change at most every USAGE_EVERY_MS, a held
    /// total sent by the next heartbeat tick, never a tool frame (the "working" clock is untouched).
    #[test]
    fn claude_messages_send_the_running_usage_total_live() {
        use crate::execute_wrapped::{ClaudeStreamJson, OutputAdapter};
        let (s, seen) = sink("/w/repo", "usage-run");
        let mut a = ClaudeStreamJson::with_activity(Some(s));
        let hb = a.heartbeat().expect("a claude seat has a heartbeat");
        let msg = |id: &str, block: &str, input: u64, cached: u64, out: u64| {
            format!(
                r#"{{"type":"assistant","message":{{"id":"{id}","role":"assistant","content":[{block}],"usage":{{"input_tokens":{input},"cache_read_input_tokens":{cached},"cache_creation_input_tokens":0,"output_tokens":{out}}}}}}}"#
            )
        };
        let text = r#"{"type":"text","text":"Reading the routes."}"#;
        a.on_line(&msg("m1", text, 10, 1000, 5));
        // The same message's next block repeats its usage: nothing new.
        a.on_line(&msg("m1", text, 10, 1000, 5));
        let usage = |seen: &Arc<Mutex<Vec<Value>>>| -> Vec<Value> {
            seen.lock()
                .unwrap()
                .iter()
                .filter(|f| f["type"] == "usageProgress")
                .cloned()
                .collect()
        };
        let u = usage(&seen);
        assert_eq!(u.len(), 1, "{u:?}");
        assert_eq!(u[0]["session"], "usage-run");
        assert_eq!(u[0]["ord"], 3);
        assert_eq!(u[0]["attempt"], 0);
        assert_eq!(u[0]["inputTokens"], 1010);
        assert_eq!(u[0]["outputTokens"], 5);
        assert!(
            u[0]["costUsd"].is_null(),
            "claude states no per-message cost"
        );
        // A second message inside the limit is held, not dropped...
        a.on_line(&msg("m2", text, 3, 1200, 40));
        assert_eq!(usage(&seen).len(), 1, "held by the limit");
        // ...and the next tick once the limit passed sends the total of both messages.
        hb.tick_at(now_ms() + USAGE_EVERY_MS + 10, now_ms());
        let u = usage(&seen);
        assert_eq!(u.len(), 2, "{u:?}");
        assert_eq!(u[1]["inputTokens"], 1010 + 1203);
        assert_eq!(u[1]["outputTokens"], 45);
        // A usage frame is not a tool frame: the working clock still runs from the sink's start.
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .all(|f| f["type"] != "toolActivity"),
            "no tool frame from usage"
        );
        forget_run("usage-run");
    }

    /// A held total is sent when the stream closes (the turn ended inside the limit); pi's own
    /// cost rides along; a zero total is never a frame.
    #[test]
    fn a_held_usage_total_goes_out_at_close_and_pi_states_its_cost() {
        let (mut s, seen) = sink("/w/repo", "usage-close");
        s.usage(0, 0, None);
        s.usage(100, 10, Some(0.01));
        s.usage(250, 30, Some(0.02));
        let count = || {
            seen.lock()
                .unwrap()
                .iter()
                .filter(|f| f["type"] == "usageProgress")
                .count()
        };
        assert_eq!(count(), 1, "the first total at once, the second held");
        s.close();
        let seen = seen.lock().unwrap();
        let last = seen
            .iter()
            .rev()
            .find(|f| f["type"] == "usageProgress")
            .unwrap();
        assert_eq!(last["inputTokens"], 250);
        assert_eq!(last["costUsd"], 0.02);
        drop(seen);
        assert_eq!(count(), 2);
        forget_run("usage-close");
    }

    /// pi's `message_end` usage and codex's `turn.completed` usage reach the sink as running totals.
    #[test]
    fn pi_and_codex_usage_reach_the_live_meter() {
        use crate::execute_wrapped::{CodexJsonl, OutputAdapter, PiJson};
        let (s, seen) = sink("/w/repo", "usage-pi");
        let mut pi = PiJson::with_activity(Some(s));
        pi.on_line(r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"ok"}],"usage":{"input":7,"cacheRead":93,"cacheWrite":0,"output":4,"cost":{"total":0.003}}}}"#);
        {
            let seen = seen.lock().unwrap();
            let u: Vec<&Value> = seen
                .iter()
                .filter(|f| f["type"] == "usageProgress")
                .collect();
            assert_eq!(u.len(), 1, "{seen:?}");
            assert_eq!(u[0]["inputTokens"], 100);
            assert_eq!(u[0]["outputTokens"], 4);
            assert_eq!(u[0]["costUsd"], 0.003);
        }
        let (c, seen) = sink("/w/repo", "usage-codex");
        let mut codex = CodexJsonl::with_activity(Some(c));
        codex.on_line(r#"{"type":"turn.completed","usage":{"input_tokens":500,"cached_input_tokens":400,"output_tokens":20}}"#);
        let seen = seen.lock().unwrap();
        let u: Vec<&Value> = seen
            .iter()
            .filter(|f| f["type"] == "usageProgress")
            .collect();
        assert_eq!(u.len(), 1, "{seen:?}");
        assert_eq!(u[0]["inputTokens"], 500);
        assert!(u[0]["costUsd"].is_null());
        forget_run("usage-pi");
        forget_run("usage-codex");
    }

    /// (xreview on #1212) A power build runs one seat invocation per turn under one attempt, each
    /// with its own sink: the frame is the attempt's total (turn 1's plus turn 2's so far), as its
    /// `cliUsage` sums them, never a reset to the new turn's count.
    #[test]
    fn two_invocations_of_one_attempt_add_up() {
        let (mut t1, seen) = sink("/w/repo", "usage-turns");
        t1.usage_at(1_000, 1000, 10, Some(0.01));
        drop(t1);
        let s2 = Arc::clone(&seen);
        let mut t2 = ToolActivitySink::new(
            "usage-turns",
            3,
            0,
            Path::new("/w/repo"),
            Box::new(move |ev| s2.lock().unwrap().push(ev.to_json())),
        );
        t2.usage_at(1_000 + USAGE_EVERY_MS, 200, 5, Some(0.002));
        let seen = seen.lock().unwrap();
        let u: Vec<&Value> = seen
            .iter()
            .filter(|f| f["type"] == "usageProgress")
            .collect();
        assert_eq!(u.len(), 2, "{seen:?}");
        assert_eq!(u[1]["inputTokens"], 1200, "turn 1 + turn 2, not a reset");
        assert_eq!(u[1]["outputTokens"], 15);
        assert!((u[1]["costUsd"].as_f64().unwrap() - 0.012).abs() < 1e-9);
        drop(seen);
        forget_run("usage-turns");
    }

    /// (xreview on #1212) A subagent's messages are not the main loop's: `result.usage` (the unit's
    /// `cliUsage`) leaves them out, so the live total does too.
    #[test]
    fn a_claude_subagents_messages_are_not_counted() {
        use crate::execute_wrapped::{ClaudeStreamJson, OutputAdapter};
        let (s, seen) = sink("/w/repo", "usage-sub");
        let mut a = ClaudeStreamJson::with_activity(Some(s));
        a.on_line(r#"{"type":"assistant","parent_tool_use_id":"toolu_task","message":{"id":"sub1","role":"assistant","content":[{"type":"text","text":"x"}],"usage":{"input_tokens":5000,"output_tokens":50}}}"#);
        a.on_line(r#"{"type":"assistant","parent_tool_use_id":null,"message":{"id":"main1","role":"assistant","content":[{"type":"text","text":"y"}],"usage":{"input_tokens":700,"output_tokens":7}}}"#);
        let seen = seen.lock().unwrap();
        let u: Vec<&Value> = seen
            .iter()
            .filter(|f| f["type"] == "usageProgress")
            .collect();
        assert_eq!(u.len(), 1, "{seen:?}");
        assert_eq!(u[0]["inputTokens"], 700);
        drop(seen);
        forget_run("usage-sub");
    }

    /// (xreview on #1212) Totals only grow, and frames go out in the order they were decided: many
    /// streams of one attempt and a heartbeat ticking at once never publish an older total last.
    #[test]
    fn concurrent_usage_and_ticks_never_publish_an_older_total_last() {
        let (first, seen) = sink("/w/repo", "usage-race");
        let hb = first.heartbeat();
        let mut handles = Vec::new();
        for _ in 0..4 {
            let s2 = Arc::clone(&seen);
            handles.push(std::thread::spawn(move || {
                let mut s = ToolActivitySink::new(
                    "usage-race",
                    3,
                    0,
                    Path::new("/w/repo"),
                    Box::new(move |ev| s2.lock().unwrap().push(ev.to_json())),
                );
                for k in 1..=200u64 {
                    s.usage_at(k * 1_000, k * 10, k, None);
                    if k % 7 == 0 {
                        s.close();
                    }
                }
            }));
        }
        let ticker = std::thread::spawn(move || {
            for k in 0..400u64 {
                hb.tick_at(k * 1_000 + USAGE_EVERY_MS, 0);
            }
        });
        for h in handles {
            h.join().unwrap();
        }
        ticker.join().unwrap();
        let seen = seen.lock().unwrap();
        let totals: Vec<u64> = seen
            .iter()
            .filter(|f| f["type"] == "usageProgress")
            .map(|f| f["inputTokens"].as_u64().unwrap())
            .collect();
        assert!(!totals.is_empty());
        assert!(
            totals.windows(2).all(|w| w[0] <= w[1]),
            "an older total was published after a newer one: {totals:?}"
        );
        drop(seen);
        drop(first);
        forget_run("usage-race");
    }
}
