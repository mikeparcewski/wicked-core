//! Council domain types + the seam traits — ported from the standalone `council-core`
//! crate onto the wicked-apps spine.
//!
//! Types + traits only. **No behavior, no I/O, no subprocess, no SQLite, no bus.**
//! In the original repo these lived in a locked `council-core` crate; here they fold
//! into the `wicked-council` lib (the wicked-apps workspace already locks its spine in
//! `wicked-apps-core`). Fields use only `String`/`Vec`/`Option` + small enums so the types
//! carry no premature runtime dependency.
//!
//! The three bus events this app produces are mirrored in `wicked-apps-core`
//! (`EV_COUNCIL_REQUESTED` / `EV_COUNCIL_DELIBERATED` / `EV_COUNCIL_SEAT_FAILED` /
//! `EV_COUNCIL_VOTED` / `EV_CLI_RANKED`); [`COUNCIL_EVENTS`] re-states them here so the engine
//! can enumerate its own contract.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The bus events this app **produces**, per the shared catalog in `wicked-apps-core`.
///
/// This is the crate's published contract, so it has to list what `worker.rs` actually emits —
/// not a subset. It had already drifted once (`EV_COUNCIL_DELIBERATED` shipped without being
/// declared here) because the test below only restated the same literals back, which no amount
/// of drift can fail. `council_events_are_the_events_the_crate_emits` now checks the list
/// against the emitting source instead.
pub const COUNCIL_EVENTS: [&str; 5] = [
    wicked_apps_core::EV_COUNCIL_REQUESTED,
    wicked_apps_core::EV_COUNCIL_DELIBERATED,
    wicked_apps_core::EV_COUNCIL_SEAT_FAILED,
    wicked_apps_core::EV_COUNCIL_VOTED,
    wicked_apps_core::EV_CLI_RANKED,
];

// ---------------------------------------------------------------------------
// Enums (small, serde-friendly classifiers)
// ---------------------------------------------------------------------------

/// What kind of CLI seat this is. Local runners get a longer dispatch timeout
/// (cold model load).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Category {
    /// An agentic coding CLI (claude, codex, gemini, …).
    #[default]
    AgenticCoder,
    /// A chat-style CLI (llm, aichat, mods, …).
    Chat,
    /// A local model runner (ollama, …) — slower cold start.
    LocalRunner,
}

/// Wire transport for an ACP (Agent Client Protocol) server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AcpTransport {
    /// JSON-RPC 2.0 ndjson over stdin/stdout — spawn the binary, pipe I/O.
    #[default]
    Stdio,
    /// JSON-RPC 2.0 via HTTP POST + SSE — spawn the binary with port args, connect via HTTP.
    Http,
}

/// ACP server configuration for a CLI seat.
///
/// When set on an [`AgenticCli`], the engine attempts an ACP multi-turn session
/// before falling back to single-shot invocation. A startup failure (binary not found,
/// handshake error) emits a warning in the step output and triggers the fallback.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcpConfig {
    /// The binary that implements the ACP server protocol.
    /// May differ from the CLI binary itself (e.g. `"claude-agent-acp"` for claude,
    /// `"codex-acp"` for codex). For HTTP-mode CLIs this is the CLI binary itself.
    pub binary: String,
    /// Extra args passed to start the ACP server. Empty for stdio-based servers.
    /// For HTTP-transport CLIs: e.g. `["--acp", "--port", "3001"]`.
    #[serde(default)]
    pub start_args: Vec<String>,
    /// Wire transport to use when connecting to this ACP server.
    #[serde(default)]
    pub transport: AcpTransport,
    /// The `methodId` to send in the ACP `authenticate` call when the agent's `initialize`
    /// response advertises a non-empty `authMethods` list. When unset, the first advertised
    /// method is used (the agent's own preference order). Ignored when the agent advertises
    /// no methods — `authenticate` is never sent unsolicited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
    /// Whether this ACP adapter has passed the evidence proof required to route every
    /// `session/request_permission` through wicked-core's shared policy and audit gate.
    ///
    /// Defaults to `false`: an adapter remains explicitly input-ungoverned until its pinned
    /// version has proved that every tool action blocks on a request with canonical tool identity
    /// and raw input, honours rejection, and has its auto-approval surface disabled. This admits
    /// an adapter to the core ACP gate; it does not claim a sandbox.
    #[serde(default)]
    pub acp_input_governance: bool,
    /// Enable wicked-core's OS write-containment floor for this worker, defaulting to off for
    /// staged rollout. This is a kernel write jail where supported, not an audit trail, read jail,
    /// or exfiltration/DLP control: model egress and non-curated reads remain available.
    #[serde(default)]
    pub os_sandbox: bool,
    /// An environment variable `(name, value)` the engine sets on this seat's ACP child process,
    /// UNCONDITIONALLY, at every spawn — never gated on whether the particular unit being run is
    /// itself governed. A cached, already-spawned session cannot retroactively gain an env var
    /// once a later turn turns out to need it, so conditioning this on a per-turn governance
    /// decision would leave a governed turn running against a process spawned before governance
    /// was known to apply (DES-INPUT-GOV-006 §3.3). Exists so an adapter whose default ruleset
    /// resolves every core intent to "allow" (opencode: OQ-OPENCODE-ACP-001) can be forced to
    /// route every intent through `session/request_permission` instead, where wicked-core's own
    /// `AcpGate` answers for real. The injected value is a FORCING FUNCTION, not a policy
    /// statement: it does not need to match wicked-core's own allow/deny verdict, only to keep
    /// the adapter from resolving any core intent to "allow" before ever asking
    /// (DES-INPUT-GOV-006 §1.1). `None` for a seat needing no such injection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_governance_env: Option<(String, String)>,
    /// The exact `--version` output this seat's `acp_input_governance` admission was proven
    /// against (e.g. opencode: oq-opencode-acp-002). `None` for a seat admitted without a version
    /// dependency. When set, the engine re-probes the ACTUAL binary about to be spawned
    /// immediately before spawn and refuses to treat the resulting session as governed —
    /// falling back to the same disclosed-ungoverned path as `acp_input_governance: false` —
    /// if the live output does not match byte-for-byte (trimmed). Guards against an unpinned,
    /// auto-updating distribution (opencode's Homebrew tap has no lockfile) silently reopening a
    /// gap this admission closed against one specific build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_version: Option<String>,
    /// (IG1-core-1) The operator's explicit opt-out of the OS-sandbox governance floor for a seat
    /// with no per-call permission adapter. `None` (the default, absent on the wire) and
    /// `Some(true)` leave the seat in [`GovernanceClass::OsSandboxFloor`]; `Some(false)` refuses
    /// the floor and the seat's class is [`GovernanceClass::None`]. Ignored for a seat admitted to
    /// ACP input governance — its class is decided by `acp_input_governance`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub governance_floor: Option<bool>,
}

/// (IG1-core-1) How a seat's tool calls are governed — the admission class the engine records.
///
/// - `AcpInputGovernance`: the seat's ACP adapter routes every tool action through
///   `session/request_permission`, so wicked-core's own gate answers each call
///   ([`AcpConfig::acp_input_governance`]).
/// - `OsSandboxFloor`: no per-call permission adapter, so the seat is governed by the OS write
///   boundary the engine (or, for codex, the seat's own `--sandbox` mode) arms around the worker
///   process tree. This is REPOSITORY containment — the clone, its `.git` and sibling worktrees —
///   not a per-call gate and not a read or network jail.
/// - `None`: the operator refused the floor (`governance_floor = false`), or the seat runs with its
///   own sandbox switched off (codex without `--sandbox workspace-write|read-only`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GovernanceClass {
    AcpInputGovernance,
    OsSandboxFloor,
    None,
}

impl GovernanceClass {
    /// The wire spelling: `acp_input_governance` | `os_sandbox` | `none`.
    pub fn as_wire(self) -> &'static str {
        match self {
            GovernanceClass::AcpInputGovernance => "acp_input_governance",
            GovernanceClass::OsSandboxFloor => "os_sandbox",
            GovernanceClass::None => "none",
        }
    }
}

/// Whether `seat` is codex (by key, CLI binary, or a `codex:<n>` / `codex#<n>` instance key).
fn is_codex_seat(seat: &AgenticCli) -> bool {
    let base = |s: &str| -> bool {
        let stem = std::path::Path::new(s)
            .file_stem()
            .and_then(|x| x.to_str())
            .unwrap_or(s)
            .to_string();
        stem == "codex" || stem.starts_with("codex:") || stem.starts_with("codex#")
    };
    base(&seat.key) || base(&seat.binary)
}

/// Whether codex's trust flags keep its OWN OS sandbox on in a bounded mode
/// (`--sandbox workspace-write` | `--sandbox read-only`, or the `--sandbox=<mode>` spelling) and
/// carry no bypass flag. `trust_flags = []` leaves codex on its default read-only sandbox but that
/// is not the engine-recorded posture, so it is not accepted as the floor (IG1 Risk 3). The engine
/// also applies it to the LAUNCHED argv, so a record whose invocation drops the mode is not trusted.
pub fn codex_sandbox_is_bounded(trust_flags: &[String]) -> bool {
    const BOUNDED: [&str; 2] = ["workspace-write", "read-only"];
    if trust_flags
        .iter()
        .any(|f| f == "--dangerously-bypass-approvals-and-sandbox" || f == "--yolo")
    {
        return false;
    }
    trust_flags.iter().enumerate().any(|(i, f)| {
        if let Some(mode) = f.strip_prefix("--sandbox=") {
            return BOUNDED.contains(&mode);
        }
        (f == "--sandbox" || f == "-s")
            && trust_flags
                .get(i + 1)
                .is_some_and(|m| BOUNDED.contains(&m.as_str()))
    })
}

/// (IG1-core-1) The governance class of `seat` — derived from the seat record, never read from
/// input. `AcpInputGovernance` when its ACP adapter is admitted; otherwise `OsSandboxFloor` unless
/// the operator refused the floor (`[cli.acp] governance_floor = false`). Codex is on the floor only
/// while its own sandbox is on in a bounded mode: its trust flags must carry
/// `--sandbox workspace-write|read-only` and no bypass flag, else `None`.
pub fn governance_class(seat: &AgenticCli) -> GovernanceClass {
    if seat.acp.as_ref().is_some_and(|a| a.acp_input_governance) {
        return GovernanceClass::AcpInputGovernance;
    }
    if seat.acp.as_ref().and_then(|a| a.governance_floor) == Some(false) {
        return GovernanceClass::None;
    }
    if is_codex_seat(seat) && !codex_sandbox_is_bounded(&seat.trust_flags) {
        return GovernanceClass::None;
    }
    GovernanceClass::OsSandboxFloor
}

/// (core#447) A CLI's declared credential requirement ([`AgenticCli::credential`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialRequirement {
    /// The CLI answers nothing without a sign-in.
    Required,
    /// A provider free tier answers with no sign-in.
    Optional,
}

/// How the scaffold prompt is delivered to the CLI process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InputMode {
    /// Substitute the prompt into `{PROMPT}` in `headless_invocation`.
    #[default]
    PromptArg,
    /// Pipe the prompt on stdin (template should read stdin).
    Stdin,
    /// Attach the prompt as a file referenced by `{PROMPT}` (path substituted).
    AtFile,
    /// Attach the prompt as a message file referenced by `{PROMPT}` (path substituted).
    MessageFile,
    /// Keep the CLI process alive as a persistent PTY session; write each turn's prompt to stdin
    /// and detect completion via NDJSON `{"type":"result"}` parsing. Enables prompt-cache reuse
    /// across governance-gated turns within the same run (wicked-core#13).
    PtySession,
}

/// How much we trust the record's `headless_invocation` before relying on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Confidence {
    /// Shipped + hand-verified flags.
    Verified,
    /// User-supplied or uncertain — the probe must confirm the headless flag first.
    #[default]
    ConfirmOnProbe,
}

/// Why a detected CLI is **not** a usable seat. Ordered roughly by how the probe
/// classifies combined stdout+stderr.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UnusableReason {
    /// 401/403, "not logged in", "invalid api key", "re-authenticate".
    Auth,
    /// "no provider configured", "set …_API_KEY", "run … configure".
    NoProvider,
    /// "connection refused", "is the server running", "no such model".
    DaemonDown,
    /// "rate limit", 429, "insufficient credits", 402.
    Quota,
    /// The per-CLI deadline elapsed.
    Timeout,
    /// Not detected on PATH at all.
    NotFound,
    /// Non-zero exit / unrecognised signature (never silently trusted).
    Error,
}

/// The lifecycle state of a queued council, mirrored in the durable store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TaskState {
    /// Persisted, not yet picked up by the worker.
    Queued,
    /// The detached worker is dispatching CLIs.
    Running,
    /// A verdict was synthesized.
    Voted,
    /// The deadline elapsed before enough votes landed.
    TimedOut,
    /// The council could not run (e.g. no usable CLIs).
    Failed,
}

impl TaskState {
    /// The lowercase wire string for this state (used in node metadata).
    pub fn as_str(self) -> &'static str {
        match self {
            TaskState::Queued => "queued",
            TaskState::Running => "running",
            TaskState::Voted => "voted",
            TaskState::TimedOut => "timed-out",
            TaskState::Failed => "failed",
        }
    }

    /// Parse a state from its wire string.
    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s {
            "queued" => Some(TaskState::Queued),
            "running" => Some(TaskState::Running),
            "voted" => Some(TaskState::Voted),
            "timed-out" => Some(TaskState::TimedOut),
            "failed" => Some(TaskState::Failed),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// A registry record for one agentic/chat/local-LLM CLI seat.
///
/// This is the de-drift source of truth: flags are encoded here, never re-derived
/// per call. Built-in records ship `Verified`; user TOML records default to
/// `ConfirmOnProbe`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgenticCli {
    /// Stable registry key (e.g. "claude", "agy").
    pub key: String,
    /// Human-facing name.
    pub display_name: String,
    /// The binary name resolved on `PATH`.
    pub binary: String,
    /// Headless invocation template (contains `{PROMPT}`).
    pub headless_invocation: String,
    /// What kind of seat this is.
    #[serde(default)]
    pub category: Category,
    /// How the prompt is delivered.
    #[serde(default)]
    pub input_mode: InputMode,
    /// argv that prints a version (collision disambiguation). Empty = skip probe.
    #[serde(default)]
    pub version_probe: Vec<String>,
    /// Flags appended for headless runs so the CLI never blocks on a prompt.
    #[serde(default)]
    pub trust_flags: Vec<String>,
    /// Alternate binary names to also scan on PATH.
    #[serde(default)]
    pub alt_binaries: Vec<String>,
    /// Trust level for the headless flag before the council relies on it.
    #[serde(default)]
    pub confidence: Confidence,
    /// Whether this seat may be convened — cast a council BALLOT (core#572: that and nothing
    /// else; being seated for work is [`Self::seat_eligible_for_work`]).
    #[serde(default = "default_true")]
    pub enabled_for_council: bool,
    /// (core#572) Whether this seat may be SEATED FOR WORK: routed a governed unit, moved onto a
    /// review/test unit as the distinct evaluator, failed over or reassigned onto. Separate from
    /// [`Self::enabled_for_council`], so a seat fit for one role is not lost to the other: a
    /// ballot-only seat never runs a unit, and a work-only seat never votes. Default `true`.
    #[serde(default = "default_true")]
    pub seat_eligible_for_work: bool,
    /// ACP multi-turn session config. When present, the engine tries ACP first and falls
    /// back to single-shot invocation if the ACP server is unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp: Option<AcpConfig>,
    /// Human-readable capability profile for this seat — what kinds of tasks it excels at.
    /// Used by the council as the option label voters see; CLI names are never exposed.
    /// Example: "broad reasoning, TypeScript/React, refactoring, API design"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<String>,
    /// The INTERACTIVE command that signs this seat in — the CLI's OWN login flow, meant to be
    /// hosted in a PTY (the studio's sign-in terminal). The platform never implements provider
    /// auth itself: it runs this command, the operator completes the CLI's URL/paste flow, and
    /// the CLI writes its own credential store. `None` ⇒ fall back to the registry's built-in
    /// default for the seat key ([`default_login_invocation`]), else no sign-in surface.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_invocation: Option<String>,
    /// (crew#615) The command that signs this seat OUT — the CLI's own logout, run in the
    /// seat's configuration root exactly as [`Self::login_invocation`] signs it in. `None` ⇒ the
    /// registry's built-in default for the seat key ([`default_logout_invocation`]), else the CLI
    /// has no logout command and no Log out surface is offered (the daemon never invents one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logout_invocation: Option<String>,
    /// (IG1-core-3) The seat's governance class (`acp_input_governance` | `os_sandbox` | `none`,
    /// [`governance_class`]) — DERIVED by `wicked_core::registry_roster()` per call, as it fills
    /// `login_invocation`, so a launcher can show how each seat's writes are held. Computed, so
    /// never read from input (`skip_deserializing`): a roster handed back through `clisJson`
    /// carries none, and no predicate reads it — the engine recomputes the class from `acp.*`.
    #[serde(default, skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub governance_class: Option<String>,
    /// (core#447) Whether the CLI needs a credential to answer at all: `required` (a signed-out
    /// seat is benched) or `optional` (a provider free tier answers with no sign-in). DECLARED on
    /// the `[cli]` record (`credential = "required" | "optional"`) and carried on the roster wire
    /// so a launcher's seat auth reads the record instead of guessing. `None` = not declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<CredentialRequirement>,
    /// (core#447) The free tier a `credential = "optional"` seat falls back to, as a label
    /// (`free_tier = "…"` on the record). Meaningful only with `optional`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_tier: Option<String>,
    /// (c-xmodel-review) The models a STAND-IN on this seat may be pinned to, canonical ids, in preference order.
    /// Declared by the launcher or the operator's record; empty (the default) = the engine does not manage the
    /// stand-in's model and it runs the template as written. When set, a stand-in picks the first model that
    /// differs from the model the template pins (the builder's), or is REFUSED when there is none or the builder's
    /// model is not known: it never silently runs the builder's model. Additive: absent on the wire when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_models: Vec<String>,
    /// (F-7R2-006, wave 6) The LAUNCHER's health verdict for this seat — the result of its
    /// sign-in / usability probe (wicked-crew's `GET /roster` `auth` + `council_eligible`), carried
    /// on the roster it hands the engine so routing can act on it. `Some(usable: false)` BENCHES
    /// the seat for the run: it is never convened on a council, never picked by the
    /// evaluator≠creator reassignment, never handed a triage or judge session, and
    /// `unitDistributed.degradedReason` names it. `Some(usable: true)` is a seat the launcher
    /// found signed in (or whose CLI declares a no-auth free tier); `None` (the wire default —
    /// a launcher that predates this field, a TOML registry record) means UNKNOWN and the seat
    /// is treated as eligible until it fails authentication in the run. Additive: absent on the
    /// wire when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<SeatHealth>,
}

/// The launcher's usability verdict for one seat ([`AgenticCli::health`], F-7R2-006).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatHealth {
    /// Whether the seat can take work: its CLI is signed in, or declares a no-auth free tier.
    pub usable: bool,
    /// Why not, when `usable: false` — the launcher's own words (`signed out`, `dispatch budget
    /// exhausted`, …), rendered into `degradedReason`. `None` when usable or unstated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl SeatHealth {
    /// A seat the launcher found usable.
    pub fn usable() -> Self {
        SeatHealth {
            usable: true,
            reason: None,
        }
    }

    /// A seat the launcher benched, with its reason.
    pub fn unusable(reason: impl Into<String>) -> Self {
        SeatHealth {
            usable: false,
            reason: Some(reason.into()),
        }
    }
}

/// Built-in sign-in commands for the known seat keys — used when a registry entry does not
/// override `login_invocation`. Most are the seat's OWN documented interactive flow (URL+paste or
/// device-code), so they work inside a PTY with no localhost-callback assumptions. Codex defaults
/// to its browser OAuth flow (`codex login`); the device-code flow (headless-safe — no browser
/// needed) stays available for headless contexts by adding `--device-auth` manually. This is only
/// what the roster / System page SUGGESTS for sign-in — it does NOT change how a seat RUNS (the
/// headless worker invocation is resolved separately).
///
/// Every command is DERIVED, not a literal: it is prefixed with the seat's RESOLVED configuration
/// root (`wicked_apps_core::spawn::seat_config_for` — the same resolver the ballot spawn, the ACP
/// worker spawn and the wrapped worker set the seat's environment from), so what the studio tells
/// an operator to sign in is exactly the directory the seats run under. F-013: the claude command
/// used to hard-code `$HOME/.wicked-worker/claude`; with `WICKED_WORKER_HOME` pointing elsewhere
/// the operator signed in the wrong directory, the UI said "signed in" and every ballot still
/// exited "Not logged in". core#410 (F-010): the other seats' commands used to carry no root at
/// all, so `codex login` signed in the OPERATOR's `~/.codex` while the seats (now) run under
/// `<worker home>/codex` — the same mismatch, four more times. Under the operator's inherit hatch
/// every seat runs on the operator's own configuration, so the commands are the plain ones. When
/// a seat root cannot be resolved or validated (no home directory, a relative
/// `WICKED_WORKER_HOME`, a planted symlink) there is NO sign-in command — `None`, fail closed,
/// exactly as the spawns then refuse (codex, PR#413: a fallback to a default spelling would send
/// the operator to sign in a directory no seat will run under). Resolved on every call — a roster
/// read after the environment changed reads the environment, not a cached spelling.
#[must_use]
pub fn default_login_invocation(key: &str) -> Option<String> {
    use wicked_apps_core::spawn::{seat_cli_key, SeatCli};
    // (core#591) `key` is a seat INSTANCE key. WHICH command signs a seat in is a property of its
    // CLI (`claude#2` signs in with `claude`), but WHERE it writes is a property of the instance
    // (`<worker home>/claude-2`) — so the arm is chosen on the cli key and the root is resolved on
    // the whole key. Choosing both on the whole key would leave every second instance with no
    // sign-in surface at all; resolving the root on the cli key would send the operator to sign in
    // a directory no second instance runs under, which is exactly the F-013/F-010 mismatch this
    // function exists to prevent.
    let (cli, login) = match seat_cli_key(key) {
        // The worker home (crew#267 option 3): sign in the ENGINE-owned config dir, not the
        // operator's — inside the REPL, `/login` runs the URL+paste flow.
        "claude" => (SeatCli::Claude, "claude"),
        "codex" => (SeatCli::Codex, "codex login"),
        "copilot" => (SeatCli::Copilot, "copilot login"),
        "opencode" => (SeatCli::Opencode, "opencode auth login"),
        "pi" => (SeatCli::Pi, "pi"),
        // agy publishes no configuration-home variable, so its seat root is pulled through the
        // process home (`HOME`, `wicked_apps_core::spawn::HOME_ENV`) and `~/.gemini/…` resolves
        // inside it. The derived command therefore signs in the SEAT's home, not the operator's —
        // the same F-010 mismatch a plain `agy` here would re-introduce, now that an agy seat no
        // longer reads the operator's `~/.gemini/antigravity-cli/antigravity-oauth-token`.
        "agy" => (SeatCli::Agy, "agy login --no-browser"),
        _ => return None,
    };
    in_seat_root(cli, key, login)
}

/// (crew#615) Built-in sign-OUT commands for the known seat keys, prefixed with the seat's
/// resolved configuration root exactly like [`default_login_invocation`] (an isolated seat signs
/// out of ITS directory, never the operator's). Only the spellings each CLI documents
/// (checked against its own `--help`): `claude auth logout`, `codex logout`, `opencode auth
/// logout`. `copilot`, `pi` and `agy` document no logout command, so they have none — `None`, and
/// the System page offers no Log out for them rather than a command the daemon made up.
#[must_use]
pub fn default_logout_invocation(key: &str) -> Option<String> {
    use wicked_apps_core::spawn::{seat_cli_key, SeatCli};
    let (cli, logout) = match seat_cli_key(key) {
        "claude" => (SeatCli::Claude, "claude auth logout"),
        "codex" => (SeatCli::Codex, "codex logout"),
        "opencode" => (SeatCli::Opencode, "opencode auth logout"),
        _ => return None,
    };
    in_seat_root(cli, key, logout)
}

/// `command` prefixed with the seat's configuration-root variables (`VAR="<dir>" … command`), or
/// plain under the operator's inherit hatch; `None` when the root cannot be resolved or prepared
/// (fail closed, as the spawns refuse).
fn in_seat_root(cli: wicked_apps_core::spawn::SeatCli, key: &str, command: &str) -> Option<String> {
    use wicked_apps_core::spawn::{seat_config_for_seat, SeatConfig};
    let login = command;
    match seat_config_for_seat(cli, key) {
        Ok(SeatConfig::Inherit) => Some(login.to_string()),
        Ok(cfg @ SeatConfig::Isolated { .. }) => {
            // The sign-in command writes CREDENTIALS into the seat's directories, before any engine
            // spawn has prepared them (Copilot, #426): prepare them here — created private, every
            // owned directory (opencode's `<xdg>/opencode` app dirs included) no-follow checked —
            // and fail CLOSED (no sign-in surface) on a planted link, exactly as the spawns refuse.
            if cfg.ensure_dirs().is_err() {
                return None;
            }
            let SeatConfig::Isolated { set, .. } = &cfg else {
                unreachable!("matched Isolated above");
            };
            let mut out = String::new();
            for (var, dir) in set {
                out.push_str(var);
                out.push('=');
                out.push_str(&shell_double_quote(&dir.display().to_string()));
                out.push(' ');
            }
            out.push_str(login);
            Some(out)
        }
        Err(_) => None,
    }
}

/// Wrap `s` in POSIX double quotes so a path with a space or a `$` survives the studio's sign-in
/// terminal verbatim. Inside double quotes `"`, `$` and `` ` `` are always special; a backslash is
/// special ONLY before one of those, another backslash, or the closing quote — so a Windows path
/// (`C:\Users\op\...`) passes through unchanged rather than doubled. The sign-in commands are
/// POSIX-shell spellings already (`$HOME` in the old literal) — this keeps that contract.
fn shell_double_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        let escape = match c {
            '"' | '$' | '`' => true,
            '\\' => matches!(chars.peek(), Some('"' | '$' | '`' | '\\') | None),
            _ => false,
        };
        if escape {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

fn default_true() -> bool {
    true
}

/// A council request: a topic, the options under consideration, and the criteria.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CouncilTask {
    /// Task identifier (sortable id string assigned by the engine).
    pub id: String,
    /// The decision topic.
    pub topic: String,
    /// The options being weighed.
    pub options: Vec<String>,
    /// The evaluation criteria (e.g. "blast-radius", "operational-cost").
    pub criteria: Vec<String>,
    /// The requesting agent's session id.
    pub session_id: String,
}

/// The outcome of a two-stage probe of one CLI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeOutcome {
    /// The CLI key probed.
    pub cli: String,
    /// Whether the CLI is a usable council seat (detected AND answered).
    pub usable: bool,
    /// Why it is unusable, if it is not.
    pub reason: Option<UnusableReason>,
    /// The resolved path on PATH, if detected.
    pub resolved_path: Option<String>,
    /// The captured version string, if a version probe ran.
    pub version: Option<String>,
}

/// One CLI's answer to the fixed 4-question scaffold.
///
/// Confidence is **never** an averaged model number — consensus is measured by risk
/// convergence. `provenance` records which CLI/version/isolation produced it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Vote {
    /// The CLI that produced this vote.
    pub cli: String,
    /// The recommended option + trade-offs.
    pub recommendation: String,
    /// The single biggest risk in the recommendation.
    pub top_risk: String,
    /// The evidence/condition that would reverse it.
    pub change_my_mind: String,
    /// Any option deemed fundamentally unviable (None = all viable).
    pub disqualifier: Option<String>,
    /// The CLI's self-reported confidence label (carried, never averaged into the verdict).
    #[serde(default)]
    pub confidence: Confidence,
    /// Which CLI, which version, run under what isolation.
    pub provenance: String,
}

/// The synthesized council verdict for a task.
///
/// `kind` is the copy-pasteable summary string ("Consensus: A (2/2)" /
/// "NoConsensus: A vs B"); structured fields carry the machine-readable shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    /// The task this verdict belongs to.
    pub task_id: String,
    /// Human/machine summary: "Consensus" | "NoConsensus" prefix.
    pub kind: String,
    /// `true` when a strict majority of the **seated** council converges on one recommendation.
    ///
    /// The denominator is [`Verdict::seated`], not the votes cast. A council of three that hears
    /// back from one is not unanimous — it is quorate-failed, and saying otherwise puts a
    /// three-seat agreement in the audit trail that never happened (FINDING-026 D).
    pub consensus: bool,
    /// Seats CONVENED for this council — the quorum denominator.
    ///
    /// Distinct from the number of votes cast: a seat that timed out is seated and did not
    /// return. Carried on the verdict so a reader never has to reconstruct the quorum by
    /// comparing a separate `returned` field against the session's roster length.
    ///
    /// `#[serde(default)]` because a `Verdict` round-trips through the estate store: records
    /// written before this field existed must still load, and 0 reads as "not recorded", which
    /// the arithmetic below treats as "no better information than the cast count".
    #[serde(default)]
    pub seated: u32,
    /// The recommendation the most votes converged on (the winner), if any.
    pub winning_recommendation: Option<String>,
    /// Agreement ratio in `[0.0, 1.0]`: winning vote count / votes that **answered** (cast a
    /// non-empty recommendation — a tolerant parse of a hollow exit-0 return is not an answer).
    ///
    /// Deliberately NOT quorum-adjusted — it answers "of the seats that answered, how many
    /// agreed?". Observability only: the runoff loop's exit is measured separately, as the
    /// winner's share of the LIVE council (`synthesis::live_agreement`, winner / seated −
    /// benched), and quorum is a third axis again, living on `consensus` + `seated`. Three
    /// denominators, three questions — this one is the conversation among those who spoke,
    /// and folding either of the others into it would misstate that.
    /// Emitted on `wicked.council.voted`. Counts agreement, NOT averaged confidence.
    pub agreement_ratio: f32,
    /// Risk convergence: each distinct `top_risk` and how many CLIs cited it,
    /// most-cited first. The high-signal axis.
    pub risk_convergence: Vec<(String, u32)>,
    /// Recommendations cited by a minority (the dissent / fault lines).
    pub dissent: Vec<String>,
}

/// A per-`(cli × work-kind)` ranking entry returned by [`RankStore::best_for`].
///
/// Carries a score **and provenance** — never a bare number.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ranking {
    /// The CLI key.
    pub cli: String,
    /// The work-kind this ranking is for.
    pub work_kind: String,
    /// Score in `[0.0, 1.0]` — a success-rate signal, not a model confidence.
    pub score: f32,
    /// Number of observations behind the score (cold-start honesty).
    pub n: u32,
    /// Human-readable provenance ("agreement_with_consensus↑, latency↓").
    pub provenance: String,
}

/// One outcome observation recorded after a council, per participating CLI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RankSignal {
    /// Did the CLI produce a usable vote?
    pub success: bool,
    /// Did the CLI's recommendation agree with the eventual consensus?
    pub agreement_with_consensus: bool,
    /// How long the dispatch took.
    pub latency_ms: u64,
}

// ---------------------------------------------------------------------------
// Traits (the seams — real impls live in the engine; tests inject fakes)
// ---------------------------------------------------------------------------

/// Stage-2 usability probe: does this CLI actually answer (not merely exist)?
///
/// The real implementor shells a subprocess; tests inject a fake so `cargo test`
/// stays offline + deterministic.
pub trait Prober {
    /// Probe one CLI; returns the classified outcome.
    fn probe(&self, cli: &AgenticCli) -> ProbeOutcome;
}

/// A council seat's deliberation identity — the unique lens a voter evaluates through,
/// like a named chair on a real review board. Assigned deterministically per convened
/// CLI so re-runs are reproducible; the voter is told its seat, never its CLI identity.
/// Prompt-rendering input only — never persisted or serialized (hence no serde derives;
/// `&'static str` fields cannot meaningfully round-trip through deserialization).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seat {
    /// Short seat name shown in the prompt (e.g. "Capability Fit").
    pub name: &'static str,
    /// The evaluation lens the seat is asked to prioritize.
    pub lens: &'static str,
}

/// The built-in seat rotation. Extra convened CLIs wrap around (two "Capability Fit"
/// seats on a 5+-seat council is fine — perspectives bias, they don't partition).
pub const SEATS: &[Seat] = &[
    Seat {
        name: "Capability Fit",
        lens: "Does the profile's core strength actually match the primary work in this task? Weigh demonstrated fit over generality.",
    },
    Seat {
        name: "Risk & Failure Modes",
        lens: "Which profile is least likely to fail, stall, or produce something unusable on this task? Weigh downside over upside.",
    },
    Seat {
        name: "Efficiency",
        lens: "Which profile completes this task with the least wasted time and cost? Weigh directness and turnaround.",
    },
    Seat {
        name: "Output Quality",
        lens: "Which profile produces the most correct, reviewable, and complete artifact for this task? Weigh craft over speed.",
    },
];

/// Context for one deliberation ballot: which seat the voter holds, which ballot round
/// this is, the approval bar, and — on runoff rounds — the prior tally + dissent so the
/// council can converge like a real deliberating body instead of re-rolling blind.
#[derive(Debug, Clone)]
pub struct BallotContext {
    /// The seat this voter holds (None = unassigned / legacy single-shot path).
    pub seat: Option<Seat>,
    /// 1-based ballot number (1 = first ballot, >1 = runoff).
    pub ballot: u32,
    /// The approval share the council must reach in `[0.0, 1.0]` (e.g. `0.75`).
    /// `0.0` means no bar is stated in the prompt (legacy scaffold).
    pub approval_threshold: f32,
    /// Runoff only: the prior ballot's tally lines, most-voted first (display, count).
    pub prior_tally: Vec<(String, u32)>,
    /// Runoff only: anonymized dissent arguments (top risks cited by non-winning votes).
    pub dissent_arguments: Vec<String>,
    /// (DES-RULE-CHECK-001 rev 2) What the ballot is for: a routing pick (every team council,
    /// byte-unchanged) or a disputed steering-rule verdict (nonce-framed, bounded).
    pub frame: BallotFrame,
    /// The council's ABSOLUTE deadline, when it has one: no ballot starts after it, and a
    /// ballot's budget is never longer than the time left before it.
    pub deadline: Option<std::time::Instant>,
    /// The most bytes this ballot's whole rendered prompt may hold; a ballot over it is never
    /// sent (it rides one argv argument).
    pub prompt_budget: Option<usize>,
}

/// (DES-RULE-CHECK-001 rev 2) The kind of question a ballot asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BallotFrame {
    /// The routing scaffold (`dispatch::render_ballot`), unchanged: team councils.
    #[default]
    Routing,
    /// One disputed steering-rule verdict: the answer counts only inside a fresh
    /// `BEGIN BALLOT <nonce>` … `END BALLOT <nonce>` block (`dispatch::parse_vote_framed`),
    /// every retained field and the captured output are bounded.
    Dispute,
}

/// The legacy plain-scaffold context: no seat, first ballot, no approval bar. `ballot`
/// is 1 (the field is documented 1-based; a derived `Default` would set the invalid 0).
impl Default for BallotContext {
    fn default() -> Self {
        BallotContext {
            seat: None,
            ballot: 1,
            approval_threshold: 0.0,
            prior_tally: Vec::new(),
            dissent_arguments: Vec::new(),
            frame: BallotFrame::Routing,
            deadline: None,
            prompt_budget: None,
        }
    }
}

/// Why one seat produced no vote.
///
/// The dispatch path has ten distinct ways to yield no vote and used to collapse all of them
/// into a bare `None`, which `distribute.rs` then rendered as the single string "council did not
/// reach a vote". That string is the same whether the binary is missing, the CLI exited non-zero,
/// or the seat was skipped outright — so a 92.6% degradation rate was undiagnosable by
/// construction. Naming the branch is what makes it diagnosable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeatFailureKind {
    /// `headless_invocation` tokenized to nothing, or yielded no program token.
    InvocationEmpty,
    /// `InputMode::PtySession`: the council dispatcher does not manage PTY sessions, so the
    /// seat is skipped before any process is spawned. Structurally incapable of voting.
    PtyUnsupported,
    /// The per-dispatch isolation tempdir could not be created.
    WorkdirUnavailable,
    /// The prompt file could not be written into the isolation dir.
    PromptWriteFailed,
    /// The process could not be spawned — missing binary, not executable, permissions.
    SpawnFailed,
    /// The process outlived the dispatch budget and was killed.
    TimedOut,
    /// Waiting on the process failed.
    WaitFailed,
    /// The process ran to completion and exited non-zero.
    NonZeroExit,
    /// The dispatcher reported no vote without saying why. Test stubs and any implementation
    /// that has not adopted [`Dispatcher::dispatch_ballot_detailed`] land here — it records
    /// "not reported", which is honest, rather than inventing a cause.
    Unreported,
    /// The dispatch itself panicked.
    ///
    /// Seats are dispatched on their own threads, so one that unwinds is caught and recorded as
    /// that seat's failure rather than propagated. The alternative — letting it reach the council
    /// thread — turns one bad seat into a failed distribution, which is the opposite of what a
    /// quorum is for.
    Panicked,
    /// The seat is benched by the dispatcher's health gate: it failed consecutively and is
    /// sitting out its backoff, so the dispatch short-circuited before spawning anything.
    ///
    /// This is an ABSTENTION, not an error: the seat was seated, was asked, and cost the ballot
    /// nothing. The council counts it separately from the failure kinds above — a benched seat
    /// shrinks the *live* majority denominator, while a timed-out seat is an answer that was
    /// lost and still counts against it. Recovery is a real ballot round-trip (a probationary
    /// dispatch on bench expiry), never a `--version` probe: a binary that prints its version is
    /// alive, not ready.
    Benched,
    /// (DES-RULE-CHECK-001 rev 2) The rendered ballot is larger than its prompt budget, so it was
    /// never sent. Not the seat's failure: its health is untouched.
    PromptTooLarge,
    /// (DES-RULE-CHECK-001 rev 2) The council's absolute deadline had passed (or no permit came
    /// before it), so the ballot never started. Not the seat's failure: its health is untouched.
    DeadlinePassed,
}

impl SeatFailureKind {
    /// Stable snake_case token for events and degrade reasons.
    pub fn as_str(self) -> &'static str {
        match self {
            SeatFailureKind::InvocationEmpty => "invocation_empty",
            SeatFailureKind::PtyUnsupported => "pty_unsupported",
            SeatFailureKind::WorkdirUnavailable => "workdir_unavailable",
            SeatFailureKind::PromptWriteFailed => "prompt_write_failed",
            SeatFailureKind::SpawnFailed => "spawn_failed",
            SeatFailureKind::TimedOut => "timed_out",
            SeatFailureKind::WaitFailed => "wait_failed",
            SeatFailureKind::NonZeroExit => "non_zero_exit",
            SeatFailureKind::Unreported => "unreported",
            SeatFailureKind::Panicked => "panicked",
            SeatFailureKind::Benched => "benched",
            SeatFailureKind::PromptTooLarge => "prompt_too_large",
            SeatFailureKind::DeadlinePassed => "deadline_passed",
        }
    }
}

/// WHY a seat failed, read off the CLI's own words — the classification an operator acts on.
///
/// [`SeatFailureKind`] names the dispatch BRANCH (the process exited non-zero); this names the
/// CAUSE when the output matches a signature the engine knows the fix for. `None` on the record
/// means nothing recognisable was said, not that nothing went wrong. Serialized snake_case; rides
/// the `councilSeatFailed` event as `reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeatFailureReason {
    /// The seat's configuration directory holds no login, so the CLI refused before doing any
    /// work (`Not logged in · Please run /login`, `Authentication required`, `not
    /// authenticated`, …). The fix is a sign-in of THAT directory — the roster's
    /// `login_invocation` names it. F-030/F-031: this was every claude ballot on a fresh install,
    /// recorded as a bare `non_zero_exit` with an empty stderr.
    NotLoggedIn,
    /// (F-7R3-001) The seat's account has no capacity left, so the CLI refused the work
    /// (`exceeded your monthly quota` — copilot; `rate limit` / `rate_limit_error`; `usage
    /// limit`; `insufficient credits` / `credit balance is too low`; `check your plan and
    /// billing details`; `payment required`). Nothing the run can do re-fills it: a seat that
    /// answered every ballot this way is benched for the run rather than seated as the reviewer
    /// (run c7e42297 routed the review unit to copilot via `evaluator_distinct` after copilot had
    /// failed every ballot with exactly this refusal).
    QuotaExhausted,
    /// (F-7R3-001) The seat's binary could not be spawned at all — `ENOENT` / `NotFound` on
    /// `Command::spawn` (not installed, not on the daemon's PATH). Judged STRUCTURALLY from the
    /// spawn error ([`SeatFailure::spawn_failed`], [`Self::classify_spawn_detail`]), never from
    /// a transcript: `No such file or directory` in a worker's output is more often the worker's
    /// own `cat` than the seat's absence.
    NotInstalled,
    /// (core#670) The HOST forces an approval policy the headless launch cannot satisfy, so the
    /// seat could not run a command at all. Seen on an enterprise-managed codex account whose
    /// requirements forbid `approval_policy = Never`: `codex exec` falls back to `OnRequest`,
    /// there is no approver in exec mode, and the first command that wants one dies with
    /// `Rejected("approval request failed")` — the run's unit failed with that opaque line and no
    /// cause. Nothing the run can do grants the approval: the policy is signed, account-wide and
    /// outside wicked's reach, so the seat is benched for the run and the work fails over to a
    /// seat that CAN run.
    ApprovalUnavailable,
}

impl SeatFailureReason {
    /// Stable snake_case token for events and degrade strings.
    pub fn as_str(self) -> &'static str {
        match self {
            SeatFailureReason::NotLoggedIn => "not_logged_in",
            SeatFailureReason::QuotaExhausted => "quota_exhausted",
            SeatFailureReason::NotInstalled => "not_installed",
            SeatFailureReason::ApprovalUnavailable => "approval_unavailable",
        }
    }

    /// The seat's refusal, in the words a bench reason / degrade string uses: `failed
    /// authentication`, `exhausted its quota`, `is not installed`.
    pub fn verb(self) -> &'static str {
        match self {
            SeatFailureReason::NotLoggedIn => "failed authentication",
            SeatFailureReason::QuotaExhausted => "exhausted its quota",
            SeatFailureReason::NotInstalled => "is not installed",
            SeatFailureReason::ApprovalUnavailable => {
                "cannot run a command on this host (its approval policy is forced)"
            }
        }
    }

    /// Classify a failed seat's output. ASCII-case-insensitive substring match over BOTH streams —
    /// claude prints its refusal on STDOUT (`Not logged in · Please run /login`, exit 1, stderr
    /// empty), other CLIs on stderr. Deliberately narrow: an unrecognised failure stays
    /// unclassified rather than mislabelled. Scans each stream in place — no combined or
    /// lowercased copy — because it runs over the UNTRUNCATED output of `wait_with_output`, which
    /// a pathological seat can make large (Copilot, PR#413). `nonzero_exit` is the exit evidence
    /// the GENERIC quota rule needs (r2-N2 on #452): the process ran to completion and exited
    /// non-zero — [`SeatFailure::exited_nonzero`] for a ballot record; a provider sentence and an
    /// authentication refusal need none.
    pub fn classify(stdout: &str, stderr: &str, nonzero_exit: bool) -> Option<Self> {
        // AUTHENTICATION first: it is the more specific fix (sign THAT directory in), and a
        // sign-in refusal that also mentions a plan is still a sign-in refusal.
        if [stdout, stderr]
            .iter()
            .any(|s| matches_any(s, NOT_LOGGED_IN))
        {
            return Some(SeatFailureReason::NotLoggedIn);
        }
        // (core#670) A HOST-forced approval policy next: it is more specific than the quota
        // rule and cannot be confused with it. A ballot's streams are judged WHOLE, like the
        // authentication rule above — a ballot's output is the seat's own answer, not a file it
        // was reading.
        if [stdout, stderr].iter().any(|s| approval_refusal_frame(s)) {
            return Some(SeatFailureReason::ApprovalUnavailable);
        }
        if [stdout, stderr]
            .iter()
            .any(|s| quota_refusal_frame(s, nonzero_exit))
        {
            return Some(SeatFailureReason::QuotaExhausted);
        }
        None
    }

    /// (F-7R3-001) Classify a WORKER's or JUDGE's failed transcript — the engine's single output
    /// string, not a ballot's two streams. Every rule is judged over the transcript's last
    /// [`REFUSAL_TAIL_BYTES`] only — a CLI states its final refusal last, and the body of a long
    /// transcript is the unit's subject matter, not the seat's condition. A refusal straddling
    /// the tail cut is missed by design: a real refusal is terminal, so it never does (review
    /// F4). A ballot's output goes through [`Self::classify`] whole.
    /// (core#1479) A sign-in refusal counts only in the CLI's own frame
    /// ([`sign_in_refusal_frame`]): a worker's REPORT that says another tool "is not logged in"
    /// is the unit's subject matter, and matching it over the whole text benched a signed-in
    /// claude seat for the run (runs 1bae451d, fd897d8a).
    /// `nonzero_exit` — the runner's own failure marker (`(cli … exited N)`, N ≠ 0) — is the
    /// exit evidence the generic quota rule needs (r2-N2); a carrier that hands the engine no
    /// exit status classifies provider sentences only.
    pub fn classify_refusal(output: &str, nonzero_exit: bool) -> Option<Self> {
        if sign_in_refusal_frame(tail_bytes(output, REFUSAL_TAIL_BYTES)) {
            return Some(SeatFailureReason::NotLoggedIn);
        }
        // (core#670) Judged over the TAIL only, by the same reasoning the quota rule uses: the
        // launcher's refusal is terminal (codex exits on it), while the body of a long transcript
        // is the unit's subject matter — and this repository's subject matter includes the phrase.
        if approval_refusal_frame(tail_bytes(output, REFUSAL_TAIL_BYTES)) {
            return Some(SeatFailureReason::ApprovalUnavailable);
        }
        if quota_refusal_frame(tail_bytes(output, REFUSAL_TAIL_BYTES), nonzero_exit) {
            return Some(SeatFailureReason::QuotaExhausted);
        }
        None
    }

    /// (core#769) The IN-TOOL shape of [`Self::ApprovalUnavailable`]: a seat that did not exit on
    /// the refusal but kept going, every command it issued answered by the tool router's own
    /// `exec_command failed: CreateProcess { message: "Rejected(\"approval request failed\")" }`
    /// line, and finished the unit with prose saying so (wicked-crew#856). `Some(n)` — the
    /// refused-command count — when at least [`IN_TOOL_REFUSAL_MIN`] such FRAMED lines appear
    /// (phrase + `exec_command failed` + `CreateProcess`, all on one line, so prose that merely
    /// quotes the phrase stays innocent) AND not one command ran: no codex execution record
    /// (`succeeded in …` / `exited N in …`). Judged over the whole transcript — unlike the
    /// terminal refusal, this one is spread through the body by construction.
    pub fn in_tool_approval_refusals(output: &str) -> Option<usize> {
        let refused = output
            .lines()
            .filter(|l| {
                [
                    "approval request failed",
                    "exec_command failed",
                    "createprocess",
                ]
                .iter()
                .all(|p| contains_ignore_ascii_case(l, p))
            })
            .count();
        let ran = output.lines().any(|l| {
            let t = l.trim_start();
            t.starts_with("succeeded in ")
                || (t.starts_with("exited ") && t.contains(" in ") && t.trim_end().ends_with(':'))
        });
        (refused >= IN_TOOL_REFUSAL_MIN && !ran).then_some(refused)
    }

    /// (core#2210) The IN-TOOL shape for copilot: a headless launch with no allow policy answers
    /// every edit and shell write with its own gate's block ("Permission denied because no
    /// interactive user response was available ... Denied, no one to approve") while its READS
    /// still run, so there is no "ran nothing" test here: `Some(n)` when the complete framed block
    /// ([`COPILOT_DENIAL_PARTS`], in order, close together) appears at least
    /// [`IN_TOOL_REFUSAL_MIN`] times, so prose quoting one half stays innocent. The count cannot
    /// tell a seat that recovered by another path from one that never could write: the cost of
    /// that doubt is one attempt redone on another seat, against a human gate for a seat limit.
    pub fn in_tool_copilot_denials(output: &str) -> Option<usize> {
        let lower = output.to_ascii_lowercase();
        let mut n = 0;
        let mut at = 0;
        while let Some(i) = lower[at..].find(COPILOT_DENIAL_PARTS[0]).map(|i| i + at) {
            let window_end = lower
                .char_indices()
                .map(|(j, _)| j)
                .find(|j| *j >= i + COPILOT_DENIAL_SPAN)
                .unwrap_or(lower.len());
            let window = &lower[i..window_end];
            let mut from = 0;
            let framed = COPILOT_DENIAL_PARTS.iter().all(|part| {
                window[from..].find(part).is_some_and(|k| {
                    from += k + part.len();
                    true
                })
            });
            if framed {
                n += 1;
            }
            at = i + COPILOT_DENIAL_PARTS[0].len();
        }
        (n >= IN_TOOL_REFUSAL_MIN).then_some(n)
    }

    /// The reason for a stable wire token ([`Self::as_str`]), `None` for anything else — the
    /// fold reads a judge refusal back off `UnitEvidence.judge_refusals` by its token.
    pub fn from_token(token: &str) -> Option<Self> {
        [
            SeatFailureReason::NotLoggedIn,
            SeatFailureReason::QuotaExhausted,
            SeatFailureReason::NotInstalled,
            SeatFailureReason::ApprovalUnavailable,
        ]
        .into_iter()
        .find(|r| r.as_str() == token)
    }

    /// (F-7R3-001) Classify the OS error a `Command::spawn` returned: `NotFound` (ENOENT — the
    /// binary is not installed or not on PATH) is [`Self::NotInstalled`]; any other spawn error
    /// (permissions, a broken interpreter line, resource limits) stays unclassified, because
    /// nothing says it will fail the same way next time.
    pub fn classify_spawn_error(err: &std::io::Error) -> Option<Self> {
        (err.kind() == std::io::ErrorKind::NotFound).then_some(SeatFailureReason::NotInstalled)
    }

    /// (F-7R3-001) [`Self::classify_spawn_error`] over the error's TEXT — for a carrier that
    /// hands the engine the spawn failure as a string (the wrapped runner's
    /// `(could not run <program>: No such file or directory (os error 2))`). The caller must already
    /// know the text IS a spawn error; this only decides whether it is the missing-binary one.
    /// Spellings: the Unix and Windows `os error 2` renderings, and the shells' own words.
    pub fn classify_spawn_detail(detail: &str) -> Option<Self> {
        const NOT_INSTALLED: &[&str] = &[
            "os error 2)",
            "no such file or directory",
            "cannot find the file specified",
            "program not found",
            "command not found",
            "executable file not found",
            "not found on path",
            "enoent",
        ];
        matches_any(detail, NOT_INSTALLED).then_some(SeatFailureReason::NotInstalled)
    }
}

/// (core#769) How many framed in-tool approval refusals, with no command run, make a seat
/// [`SeatFailureReason::ApprovalUnavailable`] — one or two could be a single risky command the
/// policy refused; a seat that cannot run three in a row and ran none cannot work here.
pub const IN_TOOL_REFUSAL_MIN: usize = 3;

/// The sign-in refusals the seats print — ASCII-case-insensitive substrings.
const NOT_LOGGED_IN: &[&str] = &[
    "not logged in",
    "run /login",
    "authentication required",
    "authentication_error",
    "not authenticated",
    "unauthenticated",
    "please log in",
    "please login",
    "please sign in",
    "login required",
    "not signed in",
];

/// (core#1479) Sign-in tokens that are complete in themselves — no prose about a sign-on system
/// phrases them this way: claude's own login instruction (`Not logged in · Please run /login`,
/// `Invalid API key · Please run /login`), the Anthropic API's error type (`API Error: 401
/// {"type":"error","error":{"type":"authentication_error",…}}`), and the engine's own floor token
/// for an agent with no usable sign-in in its broker (`worker_sandbox::floor_refusal_text`).
/// ASCII-case-insensitive substrings, counted on a terminal line only.
const SIGN_IN_SELF_FRAMED: &[&str] = &["run /login", "authentication_error", "agent_signed_out:"];

/// (core#1479) The labels a CLI prints before its error words (`error: Not logged in`, `API
/// Error: …`, `✗ Not signed in`), stripped before a [`NOT_LOGGED_IN`] phrase must lead the line.
/// A markdown bullet or a quote mark is NOT one: a report's list item or a quoted harness answer is
/// prose.
const ERROR_LABELS: &[&str] = &["api error:", "error:", "fatal:", "[error]", "✗", "×"];

/// (core#1479) Is there a sign-in refusal in the CLI's own frame in `text` (a transcript's tail)?
/// Judged on the last [`REFUSAL_FRAME_LINES`] non-empty lines — a CLI that cannot sign in stops
/// there, and the launcher's few lines under it are noise. A line counts when it carries a
/// [`SIGN_IN_SELF_FRAMED`] token, or when a [`NOT_LOGGED_IN`] phrase LEADS it once the wrapped
/// runner's `(cli `<key>` exited N)` marker and an [`ERROR_LABELS`] label are stripped. A sentence
/// that merely uses the phrase (`the rule model in this seat is not logged in, so …`, `it returned
/// "Not logged in"`) is the unit's subject matter.
fn sign_in_refusal_frame(text: &str) -> bool {
    text.lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(REFUSAL_FRAME_LINES)
        .any(|line| {
            SIGN_IN_SELF_FRAMED
                .iter()
                .any(|p| contains_ignore_ascii_case(line, p))
                || {
                    let head = refusal_line_head(line).as_bytes();
                    NOT_LOGGED_IN.iter().any(|p| {
                        head.len() >= p.len() && head[..p.len()].eq_ignore_ascii_case(p.as_bytes())
                    })
                }
        })
}

/// (core#1612) A content refusal in the CLI's own error frame, inside the caller's tail.
/// codex: after the runner's exit marker and the error labels, the line OPENS with codex's
/// refusal opening, `This request ...` / `This content ...`, whose first sentence says `flagged for
/// possible` or `policy violation`. codex 0.166.0's own sentences are only its fallback when the
/// server sends no message; a server's wording keeps that opening.
/// Claude Code: the line starts with its own `API Error:` label and carries one of its refusal
/// stems. 2.1.311 assembles `<model>'s safeguards flagged this message` and `... flagged this
/// session` from one template, plus `can't help with this. Start a new session to continue`;
/// older builds say `appears to violate our Usage Policy`. The API's output filter reaches the
/// same frame as `API Error: 400 Output blocked by content filtering policy` (core#1718).
/// Quoted source, Markdown bullets and prose about refusals lead neither frame.
/// ASCII-case-insensitive; a content refusal concerns this unit, not the seat's run-wide health.
pub fn content_refusal_frame(tail: &str) -> bool {
    const CODEX_OPENINGS: &[&str] = &["this request ", "this content "];
    const CODEX_STEMS: &[&str] = &["flagged for possible", "policy violation"];
    const CLAUDE: &[&str] = &[
        "safeguards flagged this",
        "can't help with this. start a new session to continue",
        "appears to violate our usage policy",
        // (core#1718) The API's output filter, as Claude Code names it in its error table
        // (claude-code 2.1.323: `Output blocked by content filtering policy`).
        "output blocked by content filtering policy",
    ];
    tail.lines().any(|line| {
        let head = refusal_line_head(line);
        let first = head.split('.').next().unwrap_or(head);
        let codex = CODEX_OPENINGS.iter().any(|p| {
            first.len() >= p.len() && first.as_bytes()[..p.len()].eq_ignore_ascii_case(p.as_bytes())
        }) && CODEX_STEMS
            .iter()
            .any(|p| contains_ignore_ascii_case(first, p));
        codex || {
            let framed = wrapped_line_head(line);
            let label = b"api error:";
            framed.len() >= label.len()
                && framed.as_bytes()[..label.len()].eq_ignore_ascii_case(label)
                && CLAUDE
                    .iter()
                    .any(|p| contains_ignore_ascii_case(&framed[label.len()..], p))
        }
    })
}

/// A line after the wrapped runner's exit marker, shared by the refusal frame readers.
fn wrapped_line_head(line: &str) -> &str {
    let s = line.trim_start();
    if let Some(rest) = s.strip_prefix("(cli `") {
        if let Some((_, after)) = rest
            .split_once("` exited ")
            .and_then(|(_, r)| r.split_once(')'))
        {
            return after.trim_start();
        }
    }
    s
}

/// (core#1479) `line` with the wrapped runner's exit marker (`(cli `claude` exited 1) `) and any
/// [`ERROR_LABELS`] stripped from its front: what the CLI itself led its line with.
fn refusal_line_head(line: &str) -> &str {
    let mut s = wrapped_line_head(line);
    loop {
        let before = s.len();
        for label in ERROR_LABELS {
            let b = s.as_bytes();
            if b.len() >= label.len() && b[..label.len()].eq_ignore_ascii_case(label.as_bytes()) {
                s = s[label.len()..].trim_start();
            }
        }
        if s.len() == before {
            return s;
        }
    }
}

/// (core#670) The launcher's own words when a HOST-forced approval policy stops it running a
/// command, each paired with the FRAME it arrives in — ASCII-case-insensitive substrings, all of
/// which must be in the judged text.
///
/// The phrase alone was not enough (review of PR #673, HIGH): this repository's own prose contains
/// it — a changelog entry, an issue body, this very comment — so a codex unit that read such a file
/// and then failed for an unrelated reason would have benched a healthy seat. `exec_command failed`
/// is the tool router's own wrapper; `codex_app_server` is the process that emits the JSON-RPC
/// error. Neither appears in prose that is merely ABOUT approvals.
const APPROVAL_UNAVAILABLE: &[&[&str]] = &[
    &["approval request failed", "exec_command failed"],
    &["approval is not supported in exec mode", "codex_app_server"],
    // (core#2210) The ENGINE's own marker, appended after it counted copilot's framed headless
    // denials ([`SeatFailureReason::in_tool_copilot_denials`]). The raw denial words are never a
    // refusal here: one denied operation is not a seat failure, and prose can quote them.
    &["(wicked-core: the seat could not act", "core#2210)"],
];

/// (core#2210) copilot's headless approval-gate denial, as its tool-result block prints it:
/// `Permission denied because no interactive user response was available. ... Approval check
/// └ ✗ Denied, no one to approve`. The three parts, in this order, within [`COPILOT_DENIAL_SPAN`]
/// bytes: that frame is the tool router's, not a sentence a review quotes.
const COPILOT_DENIAL_PARTS: [&str; 3] = [
    "permission denied because no interactive user response was available",
    "approval check",
    "denied, no one to approve",
];
const COPILOT_DENIAL_SPAN: usize = 700;

/// (core#670) A HOST-forced approval refusal in the judged text: one of [`APPROVAL_UNAVAILABLE`]'s
/// phrase+frame pairs, every part present.
///
/// The CALLER decides how much text to judge, and the two callers differ for the same reason they
/// differ on quota: a ballot's two streams are judged whole, a transcript only over its tail
/// ([`REFUSAL_TAIL_BYTES`]) — a launcher's refusal is terminal, while the body of a long transcript
/// is the unit's subject matter. That is the second guard against a unit that quoted the launcher's
/// line out of a file it was reviewing.
fn approval_refusal_frame(text: &str) -> bool {
    APPROVAL_UNAVAILABLE
        .iter()
        .any(|parts| parts.iter().all(|p| contains_ignore_ascii_case(text, p)))
}

/// (F-7R3-001, review F1 / r2-N1) Quota-class refusals that are complete in themselves — a
/// provider's own sentence, an API error code, or a phrase no code identifier and no prose about
/// limiting produces. Matched as WHOLE tokens (no letter, digit or `_` on either side) ANYWHERE in
/// the judged output — a refusal followed by a stack trace is still a refusal — and with no exit
/// evidence required.
const QUOTA_SELF_FRAMED: &[&str] = &[
    // The providers' own sentences: copilot, OpenAI, codex, claude, Anthropic, Gemini.
    "exceeded your monthly quota",
    "exceeded your current quota",
    "hit your usage limit",
    "usage limit reached",
    "exceed your account's rate limit",
    "resource has been exhausted",
    // Anthropic: "You're out of extra usage. Add more at claude.ai/settings/usage ..." (core#1069).
    "out of extra usage",
    "out of usage",
    // API / RPC error codes (Anthropic, OpenAI, gRPC).
    "insufficient_quota",
    "quota_exceeded",
    "rate_limit_error",
    "rate_limit_exceeded",
    "resource_exhausted",
    // HTTP 429's own phrase.
    "too many requests",
    // Credits / billing — Anthropic "Your credit balance is too low … Plans & Billing", OpenAI
    // "check your plan and billing details", 402's phrase.
    "insufficient credits",
    "insufficient_credits",
    "out of credits",
    "no credits remaining",
    "credit balance is too low",
    "plan and billing",
    "plans & billing",
    "billing details",
    "billing hard limit",
    "payment required",
];

/// (F-7R3-001, review F1 / r2-N2) The GENERIC quota words — which classify only inside a REFUSAL
/// FRAME: as whole words (a plural `s` allowed; never `rate limiting`, `RateLimiter`,
/// `rate_limiter`, `ratelimit_bucket`) on a terminal line that also carries one of
/// [`REFUSAL_VERBS`], and only under a NON-ZERO exit. `the rate limit middleware has no tests` is
/// subject matter; `✗ rate limit > returns 429 when exceeded` on an exit-0 / parse-only failure
/// is test output; `You have exceeded your monthly quota` is the seat's condition.
const QUOTA_GENERIC: &[&str] = &["quota", "rate limit", "usage limit"];

/// (F-7R3-001, review F1) The refusal phrasing the seats' real messages carry beside a generic
/// quota word — copilot `You have exceeded your monthly quota`, claude `usage limit reached`,
/// codex `You've hit your usage limit`, OpenAI `You exceeded your current quota`, Anthropic
/// `would exceed your account's rate limit`, Gemini `Resource has been exhausted (e.g. check
/// quota)`. `exceed` / `exhaust` match as word PREFIXES (exceeded, exceeds, exhausted); the rest
/// as whole tokens or phrases. `429` / `402` count as a frame only here, next to a quota word,
/// never on their own — `too_many_requests_returns_429` is a test name, not a status.
const REFUSAL_VERBS: &[&str] = &[
    "exceed",
    "exhaust",
    "reached",
    "hit your",
    "hit the",
    "insufficient",
    "out of",
    "too low",
    "used up",
    "run out",
    "ran out",
    "no remaining",
    "429",
    "402",
];

/// How many terminal non-empty lines the GENERIC quota rule is judged over — a refusal and the
/// hint lines a CLI prints under it, never the body of the work. (A self-framed provider
/// sentence is judged over the whole tail: a stack trace under it does not hide it — r2-N1.)
pub const REFUSAL_FRAME_LINES: usize = 6;

/// How much of a worker's / judge's transcript tail [`SeatFailureReason::classify_refusal`]
/// judges the quota refusal frame over.
pub const REFUSAL_TAIL_BYTES: usize = 2048;

/// (F-7R3-001, review F1 / r2-N1 / r2-N2) Is `text` a quota refusal? Two rules. A SELF-FRAMED
/// phrase ([`QUOTA_SELF_FRAMED`] — a provider's own sentence or an API code) counts anywhere in
/// `text` and needs no exit evidence: copilot's refusal followed by a Node stack trace is still
/// a refusal. A GENERIC quota word ([`QUOTA_GENERIC`]) counts only beside refusal phrasing
/// ([`REFUSAL_VERBS`]) on the same line, only on the last [`REFUSAL_FRAME_LINES`] non-empty lines
/// — a CLI prints its refusal last, the same words earlier are the work's subject — and only
/// when `nonzero_exit` says the process failed: on an exit-0 / parse-only failure the line is
/// test output, not the seat's condition. ASCII-case-insensitive; the whole-word rule keeps code
/// identifiers and adjacent words (`rate_limiter`, `RateLimiter`, `rate limiting`) out.
pub fn quota_refusal_frame(text: &str, nonzero_exit: bool) -> bool {
    if QUOTA_SELF_FRAMED
        .iter()
        .any(|p| has_whole_phrase(text, p, false))
    {
        return true;
    }
    nonzero_exit
        && text
            .lines()
            .rev()
            .filter(|l| !l.trim().is_empty())
            .take(REFUSAL_FRAME_LINES)
            .any(|line| {
                QUOTA_GENERIC
                    .iter()
                    .any(|w| has_whole_phrase(line, w, true))
                    && REFUSAL_VERBS.iter().any(|v| match *v {
                        "exceed" | "exhaust" => has_word_prefix(line, v),
                        _ => has_whole_phrase(line, v, false),
                    })
            })
}

/// A byte that continues an identifier or a word: a letter, a digit or `_`. Any other byte —
/// space, punctuation, a quote, a UTF-8 continuation byte — is a boundary.
fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// `needle` in `line` as a whole phrase, ASCII-case-insensitively: no word byte immediately
/// before it and none immediately after it (one plural `s` allowed after when `plural_ok`).
/// `rate limit` in `the rate limit middleware`, but not in `rate limiting`, `rate_limiter` or
/// `RateLimiter`.
fn has_whole_phrase(line: &str, needle: &str, plural_ok: bool) -> bool {
    let (h, n) = (line.as_bytes(), needle.as_bytes());
    if n.is_empty() || h.len() < n.len() {
        return false;
    }
    (0..=h.len() - n.len()).any(|i| {
        if !h[i..i + n.len()].eq_ignore_ascii_case(n) || (i > 0 && is_word_byte(h[i - 1])) {
            return false;
        }
        let mut j = i + n.len();
        if plural_ok && j < h.len() && h[j].eq_ignore_ascii_case(&b's') {
            j += 1;
        }
        j >= h.len() || !is_word_byte(h[j])
    })
}

/// `prefix` starts a word in `line`, ASCII-case-insensitively — `exceed` in `exceeded` and
/// `exceeds`, never in `unexceeded`.
fn has_word_prefix(line: &str, prefix: &str) -> bool {
    let (h, n) = (line.as_bytes(), prefix.as_bytes());
    if n.is_empty() || h.len() < n.len() {
        return false;
    }
    (0..=h.len() - n.len())
        .any(|i| h[i..i + n.len()].eq_ignore_ascii_case(n) && (i == 0 || !is_word_byte(h[i - 1])))
}

/// Any of `needles` in `haystack`, ASCII-case-insensitively.
fn matches_any(haystack: &str, needles: &[&str]) -> bool {
    needles
        .iter()
        .any(|sig| contains_ignore_ascii_case(haystack, sig))
}

/// The last `n` bytes of `s`, cut forward to a char boundary (whole characters only).
fn tail_bytes(s: &str, n: usize) -> &str {
    if s.len() <= n {
        return s;
    }
    let mut start = s.len() - n;
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

/// `haystack.to_lowercase().contains(needle)` for an ASCII-lowercase `needle`, without the copy:
/// a byte-window scan with `eq_ignore_ascii_case`. Non-ASCII bytes in the haystack never equal an
/// ASCII needle byte, so UTF-8 multi-byte sequences simply fail to match — no boundary handling
/// needed.
fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    let (h, n) = (haystack.as_bytes(), needle.as_bytes());
    if n.is_empty() {
        return true;
    }
    if h.len() < n.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// The captured diagnostics for one seat that failed to vote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatFailure {
    /// Which of the dispatch branches was taken.
    pub kind: SeatFailureKind,
    /// The process exit code, when the process ran to completion.
    pub exit_code: Option<i32>,
    /// Captured stderr within [`STDERR_CAPTURE_LIMIT`]: the whole text when it fits, else its HEAD
    /// and TAIL around an elision marker — a usage message or a stack trace's head, AND the final
    /// error line (codex, PR#413: a head-only cut lost a `Not logged in` printed last). `run_in_isolation`
    /// already piped stderr and then dropped it on the floor; this is that artifact, kept.
    pub stderr: String,
    /// The TAIL of captured stdout, truncated to [`STDERR_CAPTURE_LIMIT`] — kept only when the seat
    /// FAILED (a vote is parsed from stdout, never stored here). F-031: claude prints `Not logged
    /// in · Please run /login` on STDOUT and exits 1 with stderr EMPTY, so a record keeping stderr
    /// alone said nothing about why. The tail rather than the head: a CLI states its final error
    /// last. `#[serde(default)]`: records persisted before this field read as empty.
    #[serde(default)]
    pub stdout: String,
    /// The OS/IO error text, where the branch has one.
    pub detail: String,
    /// The classified cause, when the seat's own words match a known signature. Judged over the
    /// UNTRUNCATED streams as they are attached ([`Self::with_output`] over both at once;
    /// [`Self::with_stdout`] / [`Self::with_stderr`] over the full text given plus whatever the
    /// other field holds, never downgrading an earlier positive) — so a signature past the storage
    /// cap still classifies even where the stored text no longer shows it. Never set by hand.
    #[serde(default)]
    pub reason: Option<SeatFailureReason>,
}

/// Cap on retained stderr per seat. Enough to carry a usage message or a stack trace's head,
/// bounded so a runaway CLI cannot balloon an event payload or the task record.
pub const STDERR_CAPTURE_LIMIT: usize = 4096;

/// The marker stored between the kept head and tail of an over-cap stderr.
const ELISION_MARKER: &str = "\n…[truncated]…\n";

/// The last [`STDERR_CAPTURE_LIMIT`] bytes of `s`, cut forward to a char boundary (whole
/// characters only; at most one partial character dropped from the front).
fn tail_within_cap(s: &str) -> String {
    if s.len() <= STDERR_CAPTURE_LIMIT {
        return s.to_string();
    }
    let mut start = s.len() - STDERR_CAPTURE_LIMIT;
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    s[start..].to_string()
}

/// `s` whole when it fits [`STDERR_CAPTURE_LIMIT`]; else its head and tail around
/// [`ELISION_MARKER`], the two halves cut on char boundaries so the total stays valid UTF-8 and
/// within the cap.
fn head_and_tail_within_cap(s: &str) -> String {
    if s.len() <= STDERR_CAPTURE_LIMIT {
        return s.to_string();
    }
    let budget = STDERR_CAPTURE_LIMIT - ELISION_MARKER.len();
    // Head: walk BACK to a boundary (never past the budget).
    let mut head_end = budget / 2;
    while head_end > 0 && !s.is_char_boundary(head_end) {
        head_end -= 1;
    }
    // Tail: walk FORWARD to a boundary (never past the budget).
    let mut tail_start = s.len() - (budget - head_end);
    while tail_start < s.len() && !s.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    let mut out = String::with_capacity(STDERR_CAPTURE_LIMIT);
    out.push_str(&s[..head_end]);
    out.push_str(ELISION_MARKER);
    out.push_str(&s[tail_start..]);
    out
}

/// (core#466 / F-RC2-031) What a persisted seat-failure text goes through AFTER classification
/// and BEFORE the cap: URL credentials and the operator's home / worker-home / temp prefixes are
/// redacted (`wicked_apps_core::emit::{redact_userinfo, redact_paths}`). Classification runs on
/// the RAW text first so a signature is never hidden by a token.
fn scrub(text: &str) -> String {
    wicked_apps_core::emit::redact_paths(&wicked_apps_core::emit::redact_userinfo(text))
}

impl SeatFailure {
    /// A failure with no captured process output — the pre-spawn branches. `detail` is scrubbed
    /// (core#466): a spawn error names the program's path.
    pub fn new(kind: SeatFailureKind, detail: impl Into<String>) -> Self {
        SeatFailure {
            kind,
            exit_code: None,
            stderr: String::new(),
            stdout: String::new(),
            detail: scrub(&detail.into()),
            reason: None,
        }
    }

    /// (F-7R3-001) The `Command::spawn` branch: [`SeatFailureKind::SpawnFailed`] naming the
    /// program and the OS error, classified [`SeatFailureReason::NotInstalled`] when the error
    /// is `NotFound` — judged from the error KIND, never from text, so a seat whose binary is
    /// absent is benched for the run while a permissions or resource failure stays unclassified.
    pub fn spawn_failed(program: &str, err: &std::io::Error) -> Self {
        SeatFailure {
            reason: SeatFailureReason::classify_spawn_error(err),
            ..SeatFailure::new(SeatFailureKind::SpawnFailed, format!("{program}: {err}"))
        }
    }

    /// Attach BOTH captured streams of a completed process: classified over the full text of each
    /// FIRST (codex, PR#413: classifying after the cut missed a signature past 4096 bytes), then
    /// stored within the cap — stderr as head+tail, stdout as tail.
    pub fn with_output(mut self, stdout: &str, stderr: &str) -> Self {
        self.reason = SeatFailureReason::classify(stdout, stderr, self.exited_nonzero());
        self.stdout = tail_within_cap(&scrub(stdout));
        self.stderr = head_and_tail_within_cap(&scrub(stderr));
        self
    }

    /// Attach captured stderr: classified over its FULL text (with whatever stdout is already
    /// attached; an earlier positive classification is kept), then stored as head+tail within
    /// [`STDERR_CAPTURE_LIMIT`], cut on char boundaries so the result stays valid UTF-8.
    pub fn with_stderr(mut self, stderr: &str) -> Self {
        self.reason = SeatFailureReason::classify(&self.stdout, stderr, self.exited_nonzero())
            .or(self.reason);
        self.stderr = head_and_tail_within_cap(&scrub(stderr));
        self
    }

    /// Attach captured stdout: classified over its FULL text (with whatever stderr is already
    /// attached; an earlier positive classification is kept), then stored as its TAIL within
    /// [`STDERR_CAPTURE_LIMIT`] — a CLI states its final error last.
    pub fn with_stdout(mut self, stdout: &str) -> Self {
        self.reason = SeatFailureReason::classify(stdout, &self.stderr, self.exited_nonzero())
            .or(self.reason);
        self.stdout = tail_within_cap(&scrub(stdout));
        self
    }

    /// (r2-N2 on #452) The exit evidence the generic quota rule needs: this record's process ran
    /// to completion and exited non-zero — the [`SeatFailureKind::NonZeroExit`] branch, or a
    /// recorded non-zero code. A timeout, a spawn failure or a panic has no exit to speak of.
    pub fn exited_nonzero(&self) -> bool {
        self.kind == SeatFailureKind::NonZeroExit || self.exit_code.is_some_and(|c| c != 0)
    }

    /// One-line summary suitable for a degrade string: the branch, the exit code, the classified
    /// cause when there is one, plus the most specific evidence available.
    pub fn summary(&self) -> String {
        let mut s = self.kind.as_str().to_string();
        if let Some(code) = self.exit_code {
            s.push_str(&format!(" (exit {code})"));
        }
        if let Some(reason) = self.reason {
            s.push_str(&format!(" [{}]", reason.as_str()));
        }
        // stderr is the more specific artifact when both are present — it is the CLI's own words;
        // stdout is next (F-031: claude's refusal lives there); the OS error text is last.
        let evidence = if !self.stderr.is_empty() {
            self.stderr.trim()
        } else if !self.stdout.is_empty() {
            self.stdout.trim()
        } else {
            self.detail.trim()
        };
        if !evidence.is_empty() {
            // Degrade strings land in single-line contexts (events, logs, the studio).
            let flat: String = evidence.split_whitespace().collect::<Vec<_>>().join(" ");
            s.push_str(": ");
            s.push_str(&flat);
        }
        s
    }
}

/// One seat's dispatch result: a vote, or the named reason there is none.
///
/// An enum, not a struct with two `Option`s: the whole point of this type is that a no-vote
/// always carries a reason — even if only [`SeatFailureKind::Unreported`] — and a pair of
/// public `Option` fields would let a caller construct the exact state the type exists to
/// forbid (both empty), reintroducing the silent no-vote through the back door.
#[derive(Debug, Clone)]
pub enum DispatchOutcome {
    /// The seat voted.
    Voted(Vote),
    /// The seat did not vote, and this is why.
    Failed(SeatFailure),
}

/// A seat's outcome with its wall clock split into the part the budget governs and the part it
/// does not.
///
/// The two must stay separate. A seat that waited two minutes for a concurrency permit and then
/// ran for sixty seconds has a two-minute wall clock, but its dispatch budget was never exceeded;
/// reporting the sum next to "exceeded 60s dispatch budget" reproduces exactly the contradiction
/// FINDING-026 was about. Queue time is also a property of how loaded the council is, not of the
/// CLI, so folding it into the ranking signal would penalise whichever seat happened to queue.
#[derive(Debug, Clone)]
pub struct TimedOutcome {
    /// What the seat returned.
    pub outcome: DispatchOutcome,
    /// Time spent waiting for a dispatch slot before the process started. Not budgeted.
    pub queued_ms: u64,
    /// Time the seat's process actually ran. This is what the dispatch budget bounds.
    pub ran_ms: u64,
}

impl DispatchOutcome {
    /// Lift a legacy `Option<Vote>`. A bare `None` becomes [`SeatFailureKind::Unreported`]
    /// rather than an empty failure, so the "no vote ⇒ some reason" invariant holds even for
    /// dispatchers that never adopted the detailed path.
    pub fn from_option(vote: Option<Vote>) -> Self {
        match vote {
            Some(v) => DispatchOutcome::Voted(v),
            None => DispatchOutcome::Failed(SeatFailure::new(
                SeatFailureKind::Unreported,
                "dispatcher returned no vote and reported no reason",
            )),
        }
    }

    /// The vote, discarding the reason — for the legacy `Option<Vote>` callers.
    pub fn into_vote(self) -> Option<Vote> {
        match self {
            DispatchOutcome::Voted(v) => Some(v),
            DispatchOutcome::Failed(_) => None,
        }
    }

    /// Whether the seat voted, without consuming the outcome.
    pub fn is_voted(&self) -> bool {
        matches!(self, DispatchOutcome::Voted(_))
    }

    /// Whether the seat cast a USABLE vote — parsed, with a non-empty recommendation.
    ///
    /// The one predicate health, ranking and telemetry share, so they cannot drift:
    /// [`DispatchOutcome::is_voted`] says a `Vote` value exists, which tolerant parsing
    /// guarantees for ANY exit-0 (a help screen, an auth banner), while this says the vote can
    /// actually count — synthesis tallies exactly the votes this accepts. A seat must never be
    /// penalized by seat health for a hollow return and simultaneously credited for it in the
    /// ranking store; that inconsistency biases future seat selection toward CLIs that exit 0
    /// without answering.
    pub fn is_usable_vote(&self) -> bool {
        matches!(self, DispatchOutcome::Voted(v) if !v.recommendation.trim().is_empty())
    }
}

/// One ballot that ran to completion on its carrier: how the CLI exited and what it wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BallotRun {
    pub exit_ok: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Where a ballot runs when it is NOT the host CLI subprocess
/// ([`crate::dispatch::RealDispatcher`]'s own isolated tempdir run). The engine hands one under
/// the container seat floor, so a ballot runs in the seat's container like the run's workers and
/// judges, on the sign-in that seat has there.
pub trait BallotCarrier: Send + Sync + std::fmt::Debug {
    /// Run `prompt` on `cli`'s seat for council task `task_id`, bounded by `timeout`. A run that
    /// outlives `timeout` is stopped and reported [`SeatFailureKind::TimedOut`] (with
    /// `timeout_note` when given), exactly as the host path reports it. (core#1290) `stdout_cap`
    /// is the most stdout the ballot keeps (a dispute ballot's is far below a routing ballot's):
    /// the carrier bounds its read by it, as the host path bounds its pipe read.
    fn run_ballot(
        &self,
        cli: &AgenticCli,
        task_id: &str,
        prompt: &str,
        timeout: std::time::Duration,
        timeout_note: Option<&str>,
        stdout_cap: usize,
    ) -> Result<BallotRun, SeatFailure>;

    /// Where the ballot ran, as the vote's provenance names it (`"seat container"`).
    fn ran_in(&self) -> &str;
}

/// Isolated, timeboxed dispatch of the 4-question scaffold to one CLI.
pub trait Dispatcher {
    /// Dispatch the scaffold to one CLI and collect its vote (`None` on failure/timeout).
    fn dispatch(&self, cli: &AgenticCli, task: &CouncilTask) -> Option<Vote>;

    /// Dispatch one deliberation ballot with seat + round context. The default ignores
    /// the context and delegates to [`Dispatcher::dispatch`], so existing implementations
    /// (test stubs, fakes) keep working unchanged; the real dispatcher overrides this to
    /// render the seat lens, approval bar, and runoff tally into the prompt.
    fn dispatch_ballot(
        &self,
        cli: &AgenticCli,
        task: &CouncilTask,
        _ctx: &BallotContext,
    ) -> Option<Vote> {
        self.dispatch(cli, task)
    }

    /// Dispatch one ballot and report *why* on failure.
    ///
    /// Extension point, added the same way `dispatch_ballot` was: the default delegates to
    /// [`Dispatcher::dispatch_ballot`] and labels a bare `None` as
    /// [`SeatFailureKind::Unreported`], so every existing implementation keeps compiling
    /// unchanged. The real dispatcher overrides it to name the branch and carry the CLI's
    /// stderr out.
    fn dispatch_ballot_detailed(
        &self,
        cli: &AgenticCli,
        task: &CouncilTask,
        ctx: &BallotContext,
    ) -> DispatchOutcome {
        DispatchOutcome::from_option(self.dispatch_ballot(cli, task, ctx))
    }

    /// Dispatch one ballot and report how long the seat *ran* separately from how long it
    /// *waited for a slot*.
    ///
    /// The default is right for every dispatcher that does not queue: nothing waits, so the whole
    /// wall clock is run time. Only [`crate::dispatch::RealDispatcher`], which holds a
    /// process-wide concurrency permit, overrides it.
    fn dispatch_ballot_timed(
        &self,
        cli: &AgenticCli,
        task: &CouncilTask,
        ctx: &BallotContext,
    ) -> TimedOutcome {
        let started = std::time::Instant::now();
        let outcome = self.dispatch_ballot_detailed(cli, task, ctx);
        TimedOutcome {
            outcome,
            queued_ms: 0,
            ran_ms: started.elapsed().as_millis() as u64,
        }
    }

    /// Whether this dispatcher would abstain the seat right now without dispatching (its
    /// consecutive-failure bench, or a probation ballot already in flight). The council draw
    /// (`crate::pick`) leaves such a seat out instead of spending a chair on a certain abstention.
    /// The default — a dispatcher with no health gate — benches nothing.
    fn seat_benched(&self, _key: &str) -> bool {
        false
    }

    /// This dispatcher with its ballots run by `carrier` instead of host CLI subprocesses, sharing
    /// its seat health (a seat's failure streak stays one streak). `None` for a dispatcher that
    /// runs no CLI of its own (a test stub): there is nothing to move.
    fn with_ballot_carrier(
        &self,
        _carrier: std::sync::Arc<dyn BallotCarrier>,
    ) -> Option<std::sync::Arc<dyn Dispatcher + Send + Sync>> {
        None
    }
}

/// Per-`(cli × work-kind)` ranking memory.
///
/// Here the impl is an estate-store projection (one `CLI_RANKING` node per pair).
pub trait RankStore {
    /// Record an outcome signal for a CLI on a kind of work.
    fn record(&self, cli: &str, work_kind: &str, signal: &RankSignal);
    /// Return the top-N rankings for a kind of work, best first.
    fn best_for(&self, work_kind: &str, top: usize) -> Vec<Ranking>;
}

/// Event emission seam (the `wicked-bus` adapter); **degrades to no-op if absent**.
pub trait EventSink {
    /// Emit an event by name with a JSON payload. Fire-and-forget.
    fn emit(&self, event: &str, payload: &serde_json::Value);
}

/// A trivial no-op [`EventSink`] used when the bus is absent (degrade cleanly).
#[derive(Debug, Default, Clone)]
pub struct NoopEventSink;

impl EventSink for NoopEventSink {
    fn emit(&self, _event: &str, _payload: &serde_json::Value) {}
}

/// Helper kept on the spine so install-hints round-trip in the registry record
/// without forcing the engine to know the map shape. Empty by default.
pub type InstallHints = BTreeMap<String, String>;

#[cfg(test)]
mod login_tests {
    use super::*;

    /// (crew#615) The sign-OUT command is the CLI's own documented logout, run in the SAME seat
    /// root the sign-in command names; the CLIs that document no logout have none.
    #[test]
    fn the_default_logout_invocation_mirrors_the_login_root_and_names_only_real_commands() {
        let _env = crate::test_env::ENV_LOCK
            .read()
            .unwrap_or_else(|p| p.into_inner());
        for (key, login, logout) in [
            ("claude", "claude", "claude auth logout"),
            ("codex", "codex login", "codex logout"),
            ("opencode", "opencode auth login", "opencode auth logout"),
            ("codex#2", "codex login", "codex logout"),
        ] {
            let (Some(li), Some(lo)) = (
                default_login_invocation(key),
                default_logout_invocation(key),
            ) else {
                // An unresolvable seat root (no home) has neither: fail closed together.
                assert_eq!(default_logout_invocation(key), None, "{key}");
                continue;
            };
            assert!(
                li.ends_with(login) && lo.ends_with(logout),
                "{key}: {li} / {lo}"
            );
            assert_eq!(
                li.strip_suffix(login),
                lo.strip_suffix(logout),
                "{key}: the logout runs in the login's seat root"
            );
        }
        for key in ["copilot", "pi", "agy", "unknown-seat"] {
            assert_eq!(
                default_logout_invocation(key),
                None,
                "{key} documents no logout"
            );
        }
    }

    /// Every built-in seat key has a sign-in command, each the CLI's OWN interactive flow —
    /// the platform hosts them in a PTY and never implements provider auth itself.
    #[test]
    fn every_builtin_seat_has_a_default_login_invocation() {
        // READ side of the crate-wide env lock: the claude sign-in command below RESOLVES
        // `WICKED_WORKER_HOME`, which the env-mutating tests in this binary pin to fixtures.
        let _env = crate::test_env::ENV_LOCK
            .read()
            .unwrap_or_else(|p| p.into_inner());
        // Iterated off the REAL registry so a newly added seat without a sign-in command
        // fails here (Copilot, PR#278) — a hardcoded key list can't catch new seats.
        let builtins = crate::registry::builtin();
        assert!(!builtins.is_empty());
        for seat in &builtins {
            assert!(
                seat.login_invocation.is_some() || default_login_invocation(&seat.key).is_some(),
                "built-in seat {} has no sign-in command — add it to default_login_invocation \
                 or the registry entry",
                seat.key
            );
        }
        assert_eq!(default_login_invocation("unknown-seat"), None);
        // The claude entry signs in the WORKER home — the resolved seat dir, never the operator's
        // own config. (Under the operator's inherit hatch the seats DO run on the operator's
        // config, and the sign-in is plain `claude`; a host with the hatch set is a supported
        // configuration, not a failure of this test.)
        let claude = default_login_invocation("claude").unwrap_or_else(|| {
            panic!(
                "claude has no sign-in command on this host — the seat dir did not resolve: {:?}",
                wicked_apps_core::spawn::seat_claude_config_dir()
            )
        });
        match wicked_apps_core::spawn::seat_claude_config_dir() {
            None => assert_eq!(claude, "claude"),
            Some(dir) => {
                let dir = dir.expect("this process has a home directory");
                assert_eq!(
                    claude,
                    format!(
                        "CLAUDE_CONFIG_DIR={} claude",
                        shell_double_quote(&dir.display().to_string())
                    ),
                    "the sign-in names EXACTLY the directory the seats run under (F-013)"
                );
                assert!(claude.starts_with("CLAUDE_CONFIG_DIR=\""), "{claude}");
                assert!(claude.ends_with("claude\" claude"), "{claude}");
                assert!(
                    !claude.contains("$HOME"),
                    "resolved, not the default spelling"
                );
            }
        }
    }

    /// codex, PR#413: when the seat dir cannot be resolved there is NO sign-in command — the ballot
    /// refuses to spawn on that value, so a fallback spelling would send the operator to sign in a
    /// directory no seat runs under. A relative `WICKED_WORKER_HOME` is the reproducible case.
    #[test]
    fn no_sign_in_command_when_the_seat_dir_is_unresolvable() {
        if wicked_apps_core::spawn::inherits_operator_config() {
            // Under the hatch the sign-in is plain `claude` regardless of the worker home.
            return;
        }
        // WRITE side of the crate-wide env lock: this test MUTATES `WICKED_WORKER_HOME`, which the
        // dispatch module's tests also pin (Copilot, PR#413: one lock, not one per module).
        let _g = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let prior = std::env::var_os(wicked_apps_core::spawn::WORKER_HOME_ENV);
        std::env::set_var(wicked_apps_core::spawn::WORKER_HOME_ENV, "relative/worker");
        let login = default_login_invocation("claude");
        // core#410: read under the SAME unresolvable override — every other seat resolves through
        // the same base and must fail closed the same way, agy (whose root is its `HOME`) included.
        let codex = default_login_invocation("codex");
        let agy = default_login_invocation("agy");
        match &prior {
            Some(v) => std::env::set_var(wicked_apps_core::spawn::WORKER_HOME_ENV, v),
            None => std::env::remove_var(wicked_apps_core::spawn::WORKER_HOME_ENV),
        }
        assert_eq!(
            login, None,
            "fail closed: no sign-in surface for an unresolvable seat dir"
        );
        assert_eq!(
            codex, None,
            "codex signs in ITS seat root, which is unresolvable here too"
        );
        assert_eq!(
            agy, None,
            "agy signs in ITS seat root (its HOME), which is unresolvable here too"
        );
    }

    /// core#410 (F-010): every seat's sign-in command names the SEAT ROOT the spawns run under —
    /// the CLI's own configuration-home variable(s), the same resolver, the same base — so the
    /// operator signs in the directory a ballot/worker/chat seat will actually read credentials
    /// from. Without this the studio's Sign-in signed in `~/.codex` while the seat ran under
    /// `<worker home>/codex`, and the roster read the operator's login as the seat's.
    #[test]
    fn every_seats_sign_in_command_names_its_own_root_under_the_worker_home() {
        if wicked_apps_core::spawn::inherits_operator_config() {
            for (key, plain) in [
                ("codex", "codex login"),
                ("pi", "pi"),
                ("copilot", "copilot login"),
                ("opencode", "opencode auth login"),
                ("agy", "agy"),
            ] {
                assert_eq!(default_login_invocation(key).as_deref(), Some(plain));
            }
            return;
        }
        let _g = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let base = std::env::temp_dir().join(format!("wc-login-roots-{}", std::process::id()));
        let prior = std::env::var_os(wicked_apps_core::spawn::WORKER_HOME_ENV);
        std::env::set_var(wicked_apps_core::spawn::WORKER_HOME_ENV, &base);
        let got: Vec<(&str, Option<String>)> =
            ["codex", "pi", "copilot", "opencode", "claude", "agy"]
                .into_iter()
                .map(|k| (k, default_login_invocation(k)))
                .collect();
        match &prior {
            Some(v) => std::env::set_var(wicked_apps_core::spawn::WORKER_HOME_ENV, v),
            None => std::env::remove_var(wicked_apps_core::spawn::WORKER_HOME_ENV),
        }
        let q = |p: std::path::PathBuf| shell_double_quote(&p.display().to_string());
        let expect = |key: &str| got.iter().find(|(k, _)| *k == key).unwrap().1.clone();
        assert_eq!(
            expect("codex"),
            Some(format!("CODEX_HOME={} codex login", q(base.join("codex"))))
        );
        assert_eq!(
            expect("pi"),
            Some(format!("PI_CODING_AGENT_DIR={} pi", q(base.join("pi"))))
        );
        assert_eq!(
            expect("copilot"),
            Some(format!(
                "COPILOT_HOME={} copilot login",
                q(base.join("copilot"))
            ))
        );
        assert_eq!(
            expect("opencode"),
            Some(format!(
                "XDG_CONFIG_HOME={} XDG_DATA_HOME={} XDG_STATE_HOME={} opencode auth login",
                q(base.join("opencode").join("config")),
                q(base.join("opencode").join("data")),
                q(base.join("opencode").join("state"))
            ))
        );
        assert_eq!(
            expect("claude"),
            Some(format!(
                "CLAUDE_CONFIG_DIR={} claude",
                q(base.join("claude"))
            )),
            "the claude spelling is unchanged by the generalisation"
        );
        // agy publishes no configuration-home variable of its own: its root is its HOME, so the
        // sign-in writes `~/.gemini/antigravity-cli/antigravity-oauth-token` INSIDE the seat root.
        assert_eq!(
            expect("agy"),
            Some(format!(
                "HOME={} agy login --no-browser",
                q(base.join("agy"))
            ))
        );
        // Copilot, #426: the directories the sign-in command will write credentials into are
        // prepared (private) by the roster read itself — opencode's app dirs included.
        for d in [
            base.join("codex"),
            base.join("pi"),
            base.join("copilot"),
            base.join("opencode").join("data").join("opencode"),
            // agy's CREDENTIAL directory, not merely its root: `agy` writes the
            // `antigravity-oauth-token` here, and asserting only `base.join("agy")` would pass
            // while the directory the sign-in actually fills went unowned and unchecked.
            base.join("agy").join(".gemini").join("antigravity-cli"),
        ] {
            assert!(d.is_dir(), "{} is prepared before sign-in", d.display());
        }
        #[cfg(unix)]
        {
            // A planted link where a seat root should be: NO sign-in command (fail closed), never
            // a command that would write the operator's credentials through the link.
            let base2 = std::env::temp_dir().join(format!("wc-login-link-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&base2);
            std::fs::create_dir_all(&base2).unwrap();
            let operator = base2.join("operator-pi");
            std::fs::create_dir_all(&operator).unwrap();
            std::os::unix::fs::symlink(&operator, base2.join("pi")).unwrap();
            std::env::set_var(wicked_apps_core::spawn::WORKER_HOME_ENV, &base2);
            let pi = default_login_invocation("pi");
            match &prior {
                Some(v) => std::env::set_var(wicked_apps_core::spawn::WORKER_HOME_ENV, v),
                None => std::env::remove_var(wicked_apps_core::spawn::WORKER_HOME_ENV),
            }
            assert_eq!(
                pi, None,
                "a planted seat-root link yields no sign-in command"
            );
            let _ = std::fs::remove_dir_all(&base2);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// (core#591) A SECOND instance of a cli has a sign-in command of its own, and it names that
    /// instance's OWN root — the command is the cli's, the directory is the instance's.
    ///
    /// The failure this pins is not "no command": it is a command that signs in the FIRST
    /// instance's directory while the second instance runs elsewhere — the same F-013/F-010 shape
    /// (roster says signed in, every ballot says Not logged in) that this derivation exists for.
    /// Deriving the arm on the whole key instead would be the other failure: no sign-in surface at
    /// all for every second instance.
    ///
    /// This derives a STRING and prepares directories. It signs nothing in and reads no credential.
    #[test]
    fn a_second_instance_signs_in_its_own_root() {
        if wicked_apps_core::spawn::inherits_operator_config() {
            // Under the hatch every seat runs on the operator's own configuration, so the command
            // is the plain one for the cli behind the instance.
            assert_eq!(
                default_login_invocation("codex#2").as_deref(),
                Some("codex login")
            );
            return;
        }
        let _g = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let base = std::env::temp_dir().join(format!("wc-login-inst-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let prior = std::env::var_os(wicked_apps_core::spawn::WORKER_HOME_ENV);
        std::env::set_var(wicked_apps_core::spawn::WORKER_HOME_ENV, &base);
        let got: Vec<Option<String>> = ["claude", "claude#2", "codex#2", "claude#"]
            .into_iter()
            .map(default_login_invocation)
            .collect();
        match &prior {
            Some(v) => std::env::set_var(wicked_apps_core::spawn::WORKER_HOME_ENV, v),
            None => std::env::remove_var(wicked_apps_core::spawn::WORKER_HOME_ENV),
        }
        let q = |p: std::path::PathBuf| shell_double_quote(&p.display().to_string());
        // The expected strings are written out from the rule (cli's command, instance's root),
        // never read back from the resolver under test.
        assert_eq!(
            got[0],
            Some(format!(
                "CLAUDE_CONFIG_DIR={} claude",
                q(base.join("claude"))
            )),
            "instance one is unchanged"
        );
        assert_eq!(
            got[1],
            Some(format!(
                "CLAUDE_CONFIG_DIR={} claude",
                q(base.join("claude-2"))
            )),
            "instance two signs in ITS OWN directory with the cli's own command"
        );
        assert_ne!(got[0], got[1], "two instances, two sign-in directories");
        assert_eq!(
            got[2],
            Some(format!(
                "CODEX_HOME={} codex login",
                q(base.join("codex-2"))
            )),
            "the same rule for a cli whose command is not its bare name"
        );
        assert_eq!(
            got[3], None,
            "an unacceptable instance suffix has NO sign-in surface — fail closed, exactly as an \
             unresolvable seat root does, never a fallback onto instance one's directory"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A path with shell-special characters survives the sign-in terminal verbatim; a Windows
    /// path's backslashes (not special before an ordinary character) pass through unchanged.
    #[test]
    fn the_sign_in_path_is_double_quoted_with_the_specials_escaped() {
        assert_eq!(shell_double_quote("/plain/path"), r#""/plain/path""#);
        assert_eq!(
            shell_double_quote(r#"/with space/$var/"q"/`tick`"#),
            r#""/with space/\$var/\"q\"/\`tick\`""#
        );
        assert_eq!(
            shell_double_quote(r"C:\Users\op\.wicked-worker\claude"),
            r#""C:\Users\op\.wicked-worker\claude""#,
            "a lone backslash before an ordinary char is literal inside double quotes"
        );
        // A RUN of backslashes before an ordinary char: only the ones followed by another backslash
        // are escaped — the shell collapses `\\` to `\` and keeps the final `\b` verbatim, so
        // `"a\\\b"` evaluates to `a\\b` (the minimal correct form, not `\\\\`).
        assert_eq!(shell_double_quote(r"a\\b"), r#""a\\\b""#);
        assert_eq!(shell_double_quote(r"a\$b"), r#""a\\\$b""#);
        assert_eq!(shell_double_quote(r"trailing\"), r#""trailing\\""#);
    }
}

#[cfg(test)]
mod failure_reason_tests {
    use super::*;

    /// F-031: claude's refusal is on STDOUT with stderr empty — the classification must read both
    /// streams, and the record must keep the stdout tail so the event says WHY.
    #[test]
    fn a_not_logged_in_refusal_on_stdout_is_classified_and_kept() {
        let f = SeatFailure {
            kind: SeatFailureKind::NonZeroExit,
            exit_code: Some(1),
            stderr: String::new(),
            stdout: String::new(),
            detail: String::new(),
            reason: None,
        }
        .with_stderr("")
        .with_stdout("Not logged in · Please run /login\n");
        assert_eq!(f.reason, Some(SeatFailureReason::NotLoggedIn));
        assert_eq!(f.reason.unwrap().as_str(), "not_logged_in");
        assert!(f.stdout.contains("Not logged in"), "{f:?}");
        let summary = f.summary();
        assert!(
            summary.contains("non_zero_exit (exit 1) [not_logged_in]"),
            "{summary}"
        );
        assert!(
            summary.contains("Not logged in · Please run /login"),
            "{summary}"
        );
    }

    /// The same refusal on stderr (other CLIs) classifies too; the order the streams are attached
    /// in does not matter, because each attach re-classifies over both.
    #[test]
    fn classification_reads_either_stream_in_either_order() {
        let f = SeatFailure::new(SeatFailureKind::NonZeroExit, "")
            .with_stdout("")
            .with_stderr("error: Authentication required — run `codex login`");
        assert_eq!(f.reason, Some(SeatFailureReason::NotLoggedIn));
        assert_eq!(
            SeatFailureReason::classify("NOT LOGGED IN", "", false),
            Some(SeatFailureReason::NotLoggedIn),
            "case-insensitive"
        );
    }

    /// An unrecognised failure stays UNCLASSIFIED — never mislabelled as a login problem.
    #[test]
    fn an_unrelated_failure_is_not_classified() {
        let f = SeatFailure::new(SeatFailureKind::NonZeroExit, "")
            .with_stderr("agy: unknown flag --headless")
            .with_stdout("usage: agy [options]");
        assert_eq!(f.reason, None);
        assert!(!f.summary().contains('['), "{}", f.summary());
        assert_eq!(SeatFailureReason::classify("", "", true), None);
    }

    /// (core#769) The IN-TOOL shape (wicked-crew#856): the seat did not exit on the refusal —
    /// every `exec_command` came back refused as TOOL OUTPUT, the model wrote files with its
    /// patch tool and ended with prose. Three or more framed refusal lines and no command that
    /// ran ⇒ `Some(count)`; one ran (`succeeded in` / `exited N in`) ⇒ `None`; fewer than the
    /// minimum ⇒ `None`; the phrase in prose (no `exec_command failed` / `CreateProcess` frame on
    /// the same line) ⇒ `None`.
    #[test]
    fn in_tool_approval_refusals_need_the_frame_a_count_and_no_command_that_ran() {
        let refused = "ERROR codex_core::tools::router: error=exec_command failed: CreateProcess { message: \"Rejected(\\\"approval request failed\\\")\" }";
        let body = |n: usize, extra: &str| {
            let mut t = String::from("codex\nI'll look at the skill first.\nexec\nrg --files\n");
            for _ in 0..n {
                t.push_str(refused);
                t.push('\n');
            }
            t.push_str(extra);
            t.push_str("\nAll commands were refused; I wrote the files with the patch tool.");
            t
        };
        assert_eq!(
            SeatFailureReason::in_tool_approval_refusals(&body(4, "")),
            Some(4)
        );
        assert_eq!(
            SeatFailureReason::in_tool_approval_refusals(&body(IN_TOOL_REFUSAL_MIN - 1, "")),
            None,
            "below the minimum"
        );
        assert_eq!(
            SeatFailureReason::in_tool_approval_refusals(&body(4, " succeeded in 12ms:\nok")),
            None,
            "a command ran"
        );
        assert_eq!(
            SeatFailureReason::in_tool_approval_refusals(&body(4, " exited 1 in 40ms:\nfail")),
            None,
            "a command ran (and failed on its own)"
        );
        let prose =
            "core#769: every exec_command was refused with approval request failed.\n".repeat(5);
        assert_eq!(SeatFailureReason::in_tool_approval_refusals(&prose), None);
        // The engine's appended marker then classifies through the ordinary transcript path.
        assert_eq!(
            SeatFailureReason::classify_refusal(
                "…\n(wicked-core: the seat ran no command — 4 exec_command failed: approval request failed; core#769)",
                false
            ),
            Some(SeatFailureReason::ApprovalUnavailable)
        );
    }

    /// core#2210: copilot's own headless approval gate, in the shape the real run printed (the
    /// published RC set, run 20171756: every edit and shell write, reads fine). It is a SEAT
    /// failure (`approval_unavailable`: benched for the run, the unit fails over), never a
    /// failed review round or a three-attempt human gate.
    #[test]
    fn copilots_headless_approval_denials_are_an_in_tool_seat_failure() {
        let block =
            "\u{2717} Edit domain-store.mjs  \u{2502} lib/domain-store.mjs  \u{2514} Permission \
            denied because no interactive user response was available. Retry in an interactive    \
            session so the user can approve it, or try an alternative that does not require this \
            permission.  Approval check    \u{2514} \u{2717} Denied, no one to approve";
        let read = "\u{25cf} Read domain-store.mjs  \u{2502} lib/domain-store.mjs  \u{2514} L190:215 (26 lines read)";
        let body = |n: usize| format!("{read}{}", block.repeat(n));
        assert_eq!(
            SeatFailureReason::in_tool_copilot_denials(&body(3)),
            Some(3)
        );
        assert_eq!(
            SeatFailureReason::in_tool_copilot_denials(&body(IN_TOOL_REFUSAL_MIN - 1)),
            None,
            "one or two refusals could be one risky command"
        );
        // Reads that ran are no counter-example (copilot reads fine; only writes are denied).
        assert_eq!(
            SeatFailureReason::in_tool_copilot_denials(&format!(
                "{} succeeded in 12ms:\nok",
                body(4)
            )),
            Some(4)
        );
        // Prose quoting one half, however often, is innocent.
        let prose = "the seat said Denied, no one to approve\n".repeat(5);
        assert_eq!(SeatFailureReason::in_tool_copilot_denials(&prose), None);
        let prose2 = "no interactive user response was available\n".repeat(5);
        assert_eq!(SeatFailureReason::in_tool_copilot_denials(&prose2), None);
        // The raw denial words never classify on their own (one denial, or prose): only the
        // engine's marker, appended after it counted the framed blocks, does.
        assert_eq!(
            SeatFailureReason::classify_refusal(&format!("...\n{block}"), true),
            None
        );
        assert_eq!(
            SeatFailureReason::classify_refusal(
                "...\n(wicked-core: the seat could not act: 4 tool calls denied; core#2210)",
                false
            ),
            Some(SeatFailureReason::ApprovalUnavailable)
        );
        // Both halves, repeated but not framed together (a review quoting them): innocent.
        let spread = format!(
            "{}{}",
            "Permission denied because no interactive user response was available. ".repeat(4),
            format!("{}Denied, no one to approve. ", "x".repeat(900)).repeat(4)
        );
        assert_eq!(SeatFailureReason::in_tool_copilot_denials(&spread), None);
    }

    /// (core#670) The MCP S8 dogfood's F-1, verbatim: on a host whose enterprise-managed codex
    /// requirements forbid `approval_policy = Never`, headless `codex exec` cannot approve the
    /// first command it wants to run, so the unit died with an OPAQUE
    /// `Rejected("approval request failed")`. It must classify as `approval_unavailable` — the
    /// engine's own words for "this seat cannot run a command on this host" — on either stream
    /// and through the transcript path, and an ordinary sentence about approvals must not.
    #[test]
    fn a_forced_approval_policy_classifies_as_approval_unavailable() {
        for words in [
            // The line the run actually recorded (codex's tool router, debug-escaped).
            "ERROR codex_core::tools::router: error=exec_command failed: CreateProcess { message: \"Rejected(\\\"approval request failed\\\")\" }",
            // The cause, as codex's app-server states it.
            "ERROR codex_app_server: request failed with client error: JSONRPCErrorError { code: -32000, message: \"command execution approval is not supported in exec mode for thread 019\" }",
        ] {
            let f = SeatFailure::new(SeatFailureKind::NonZeroExit, "exit 1").with_output(words, "");
            assert_eq!(
                f.reason,
                Some(SeatFailureReason::ApprovalUnavailable),
                "{words:?} must classify as approval_unavailable"
            );
            assert_eq!(f.reason.unwrap().as_str(), "approval_unavailable");
            assert_eq!(
                SeatFailureReason::classify("", words, true),
                Some(SeatFailureReason::ApprovalUnavailable),
                "either stream: {words:?}"
            );
            assert_eq!(
                SeatFailureReason::classify_refusal(words, true),
                Some(SeatFailureReason::ApprovalUnavailable),
                "transcript: {words:?}"
            );
        }
        assert_eq!(
            SeatFailureReason::from_token("approval_unavailable"),
            Some(SeatFailureReason::ApprovalUnavailable)
        );
        // Prose ABOUT approvals — the subject matter of this very repository — is not a refusal.
        for innocent in [
            "the plan_approval gate holds the plan until a human answers",
            "I reviewed src/plan_gate.rs: the approval matrix refuses a floor override in auto",
            "the deliver gate's approval was denied by the evaluator",
            // The phrase WITHOUT the launcher's frame: an issue body, a changelog entry, a
            // summary of this very change (review of PR #673, HIGH).
            "core#670 says a codex unit dies with Rejected(\"approval request failed\") on such a host",
            "the app-server answers \"command execution approval is not supported in exec mode\"",
        ] {
            assert_eq!(
                SeatFailureReason::classify_refusal(innocent, true),
                None,
                "prose about approvals is not an approval refusal: {innocent:?}"
            );
            assert_eq!(
                SeatFailureReason::classify(innocent, "", true),
                None,
                "ballot path too: {innocent:?}"
            );
        }
        // …and a transcript that QUOTED the launcher's whole line out of a file it was reviewing,
        // then failed for an unrelated reason, keeps the seat: the refusal is judged over the tail
        // only, because a launcher's refusal is terminal (the quota rule's reasoning, review F4).
        let quoted = format!(
            "I read CHANGELOG.md. It says: ERROR codex_core::tools::router: error=exec_command \
             failed: CreateProcess {{ message: \"Rejected(\\\"approval request failed\\\")\" }}\n{}\n\
             error: the test suite failed (cli codex exited 1)",
            "x".repeat(REFUSAL_TAIL_BYTES)
        );
        assert_eq!(
            SeatFailureReason::classify_refusal(&quoted, true),
            None,
            "a quote in the BODY is the unit's subject matter, not the seat's condition"
        );
        // The dogfood's real transcript — the same line, TERMINAL — still classifies.
        let real = format!(
            "{}\nERROR codex_core::tools::router: error=exec_command failed: CreateProcess \
             {{ message: \"Rejected(\\\"approval request failed\\\")\" }}",
            "x".repeat(REFUSAL_TAIL_BYTES)
        );
        assert_eq!(
            SeatFailureReason::classify_refusal(&real, true),
            Some(SeatFailureReason::ApprovalUnavailable)
        );
    }

    /// (F-7R3-001) The seats' REAL quota refusals classify `quota_exhausted` — the copilot string
    /// from run c7e42297 first, then the other seats' and providers' spellings — and the wire
    /// token is stable.
    #[test]
    fn quota_refusals_are_classified_as_quota_exhausted() {
        for words in [
            "Error: You have exceeded your monthly quota for premium requests.",
            "rate_limit_error: This request would exceed your account's rate limit",
            "You've hit your usage limit. Try again at 3pm.",
            "Your credit balance is too low to access the API. Please go to Plans & Billing.",
            "You exceeded your current quota, please check your plan and billing details.",
            "HTTP 429 Too Many Requests",
            "insufficient credits",
            // claude CLI's own line, codex's, Gemini's, Anthropic's 429 JSON blob, gRPC's status.
            "Claude AI usage limit reached|1757600000",
            "You have used up your monthly quota. Upgrade to continue.",
            "Error: Resource has been exhausted (e.g. check quota).",
            "API Error: 429 {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"This request would exceed your account's rate limit.\"}}",
            "status: RESOURCE_EXHAUSTED",
            "rate limit exceeded",
            "rate limit reached, retrying in 60s",
            "Error: rate limit: 429",
            "You have exceeded your usage limits for this billing period.",
        ] {
            let f = SeatFailure::new(SeatFailureKind::NonZeroExit, "exit 1").with_output(words, "");
            assert_eq!(
                f.reason,
                Some(SeatFailureReason::QuotaExhausted),
                "{words:?} must classify as quota_exhausted"
            );
            assert_eq!(f.reason.unwrap().as_str(), "quota_exhausted");
            assert_eq!(
                SeatFailureReason::classify("", words, true),
                Some(SeatFailureReason::QuotaExhausted),
                "either stream: {words:?}"
            );
        }
        assert_eq!(
            SeatFailureReason::classify("EXCEEDED YOUR MONTHLY QUOTA", "", false),
            Some(SeatFailureReason::QuotaExhausted),
            "case-insensitive"
        );
    }

    /// (F-7R3-001) Authentication wins over quota when a refusal says both (the sign-in is the
    /// more specific fix) — in either order, on either path, across the two streams — and an
    /// unrelated failure that merely exits non-zero stays unclassified.
    #[test]
    fn authentication_outranks_quota_and_unrelated_output_stays_unclassified() {
        assert_eq!(
            SeatFailureReason::classify(
                "Not logged in · Please run /login (your plan's rate limit also applies)",
                "",
                true
            ),
            Some(SeatFailureReason::NotLoggedIn)
        );
        for s in [
            "You've hit your usage limit.\nNot logged in · Please run /login",
            "Not logged in · Please run /login\nYou've hit your usage limit.",
        ] {
            assert_eq!(
                SeatFailureReason::classify(s, "", true),
                Some(SeatFailureReason::NotLoggedIn),
                "ballot: {s:?}"
            );
            assert_eq!(
                SeatFailureReason::classify_refusal(s, true),
                Some(SeatFailureReason::NotLoggedIn),
                "transcript: {s:?}"
            );
        }
        assert_eq!(
            SeatFailureReason::classify("rate limit reached", "authentication required", true),
            Some(SeatFailureReason::NotLoggedIn)
        );
        assert_eq!(
            SeatFailureReason::classify("error: compile failed: expected `;`", "exit 101", true),
            None
        );
        assert_eq!(
            SeatFailureReason::QuotaExhausted.verb(),
            "exhausted its quota"
        );
        assert_eq!(SeatFailureReason::NotInstalled.as_str(), "not_installed");
        for r in [
            SeatFailureReason::NotLoggedIn,
            SeatFailureReason::QuotaExhausted,
            SeatFailureReason::NotInstalled,
        ] {
            assert_eq!(SeatFailureReason::from_token(r.as_str()), Some(r));
        }
        assert_eq!(SeatFailureReason::from_token("signed out"), None);
    }

    /// (F-7R3-001, review F1) SUBJECT MATTER is never the seat's condition: a short failed
    /// transcript about a rate limiter, a failed ballot whose vote names the rate limit
    /// middleware, code identifiers and adjacent words that contain a quota word, a bare quota
    /// word with no refusal phrasing, and bare status numbers all stay UNCLASSIFIED — on both
    /// paths. These are the reviewer's probes on #452.
    #[test]
    fn subject_matter_identifiers_and_bare_words_are_not_quota_refusals() {
        let short_transcript = "(cli `codex` exited 1) error[E0308]: mismatched types in \
                                src/rate_limit.rs:42 while wiring the rate limit middleware; test \
                                too_many_requests_returns_429 failed";
        assert!(short_transcript.len() < REFUSAL_TAIL_BYTES);
        let cases = [
            short_transcript,
            "Option 1 — fit. Top risk: the rate limit middleware has no tests.",
            "fn rate_limiter()",
            "the RateLimiter type",
            "ratelimit_bucket.rs",
            "rate limiting is out of scope",
            "see the usage limits section",
            "rate limit",
            "usage limit",
            "monthly quota",
            "rate_limit",
            "ratelimit",
            "the quota module owns quota.rs",
            "429",
            "402",
            "HTTP 429",
            "status 402",
            "server returned 429 after 3 retries",
            "error 402",
            "sh: copilot: command not found",
            "cat: x: No such file or directory",
        ];
        let mut hits = Vec::new();
        for s in cases {
            if SeatFailureReason::classify(s, "", true).is_some()
                || SeatFailureReason::classify("", s, true).is_some()
                || SeatFailureReason::classify_refusal(s, true).is_some()
            {
                hits.push(s);
            }
        }
        assert!(hits.is_empty(), "classified as a quota refusal: {hits:?}");
        // A quota word beside a refusal verb on the same line IS the frame; the same verb on
        // another line is not.
        assert!(quota_refusal_frame(
            "Error: quota exceeded for this project",
            true
        ));
        assert!(!quota_refusal_frame(
            "the quota module\nlimits were exceeded by the test",
            true
        ));
    }

    /// (review F1 / r2-N1 / r2-N2 on #452) The GENERIC rule is terminal and exit-gated: a quota
    /// word beside a refusal verb classifies on one of the last lines of a NON-ZERO exit — not
    /// buried under later output, not on an exit-0 / parse-only failure. A SELF-FRAMED provider
    /// sentence classifies anywhere in the judged text — copilot's refusal followed by a Node
    /// stack trace is still a refusal — and needs no exit evidence.
    #[test]
    fn the_generic_rule_is_terminal_and_exit_gated_while_provider_sentences_are_not() {
        let stack = (0..8)
            .map(|i| {
                format!("    at Object.<anonymous> (/usr/lib/node_modules/copilot/index.js:{i}:1)")
            })
            .collect::<Vec<_>>()
            .join("\n");
        // r2-N1: the copilot refusal followed by eight stack lines — on both paths, either
        // stream, with or without exit evidence.
        let copilot =
            format!("Error: You have exceeded your monthly quota for premium requests.\n{stack}");
        assert!(quota_refusal_frame(&copilot, false));
        assert_eq!(
            SeatFailureReason::classify(&copilot, "", true),
            Some(SeatFailureReason::QuotaExhausted)
        );
        assert_eq!(
            SeatFailureReason::classify("", &copilot, false),
            Some(SeatFailureReason::QuotaExhausted)
        );
        assert_eq!(
            SeatFailureReason::classify_refusal(
                &format!("(cli `copilot` exited 1) {copilot}"),
                true
            ),
            Some(SeatFailureReason::QuotaExhausted)
        );
        // The generic rule: the terminal lines only (blank lines do not count against the window)…
        let generic = "Error: rate limit reached, retrying in 60s";
        assert!(quota_refusal_frame(generic, true));
        assert!(quota_refusal_frame(
            &format!("{generic}\nPlease wait.\n\n\n\n\n"),
            true
        ));
        let buried = format!("{generic}\n{stack}");
        assert!(!quota_refusal_frame(&buried, true), "{buried}");
        assert_eq!(SeatFailureReason::classify(&buried, "", true), None);
        assert_eq!(SeatFailureReason::classify_refusal(&buried, true), None);
        // …and only under a non-zero exit (r2-N2): the reviewer's test-output lines. An exit-0
        // ballot is never a `SeatFailure` (a tolerant parse yields a hollow vote), so the flag
        // models the wrapped runner's `(cli … exited 0)` and any carrier without exit evidence.
        let prose = [
            "✗ rate limit > returns 429 when exceeded",
            "FAIL rate limit exceeded test (expected 429, got 200)",
            "the rate limit is out of scope for this PR",
            "we reached the quota module refactor",
            "quota.rs exceeded 80 columns (rustfmt)",
        ];
        for line in prose {
            assert_eq!(
                SeatFailureReason::classify(line, "", false),
                None,
                "exit 0 / parse-only failure: {line:?}"
            );
            assert_eq!(
                SeatFailureReason::classify_refusal(line, false),
                None,
                "{line:?}"
            );
        }
        assert_eq!(
            SeatFailureReason::classify(prose[0], "", true),
            Some(SeatFailureReason::QuotaExhausted),
            "exit != 0: the frame's precondition holds"
        );
        assert_eq!(
            SeatFailureReason::classify_refusal(prose[0], true),
            Some(SeatFailureReason::QuotaExhausted)
        );
        // At the record level the exit evidence is the dispatch branch: a `NonZeroExit` record
        // classifies the generic line, a timed-out record (no exit) does not — while a provider
        // sentence classifies on either.
        assert_eq!(
            SeatFailure::new(SeatFailureKind::NonZeroExit, "exit 1")
                .with_output(prose[0], "")
                .reason,
            Some(SeatFailureReason::QuotaExhausted)
        );
        let timed_out =
            || SeatFailure::new(SeatFailureKind::TimedOut, "exceeded 60s dispatch budget");
        assert!(!timed_out().exited_nonzero());
        assert_eq!(timed_out().with_stderr(generic).reason, None);
        assert_eq!(
            timed_out()
                .with_stderr("You've hit your usage limit.")
                .reason,
            Some(SeatFailureReason::QuotaExhausted)
        );
    }

    /// (F-7R3-001) A worker's / judge's transcript is judged over its TAIL only: the same words
    /// deep in a long body (the unit's subject matter) do not bench the seat, while the refusal a
    /// CLI prints last does. (core#1479) That holds for a sign-in refusal too.
    #[test]
    fn a_transcript_refusal_is_judged_over_its_tail() {
        let filler = "x".repeat(REFUSAL_TAIL_BYTES * 2);
        let body_mentions_it = format!("implementing the rate limit middleware\n{filler}\nexit 1");
        assert_eq!(
            SeatFailureReason::classify_refusal(&body_mentions_it, true),
            None
        );
        let refused_last = format!("{filler}\nError: You have exceeded your monthly quota.");
        assert_eq!(
            SeatFailureReason::classify_refusal(&refused_last, true),
            Some(SeatFailureReason::QuotaExhausted)
        );
        let auth_first = format!("Not logged in · Please run /login\n{filler}");
        assert_eq!(
            SeatFailureReason::classify_refusal(&auth_first, false),
            None,
            "a sign-in line deep in the body is subject matter (core#1479)"
        );
        let auth_last = format!("{filler}\nNot logged in · Please run /login");
        assert_eq!(
            SeatFailureReason::classify_refusal(&auth_last, false),
            Some(SeatFailureReason::NotLoggedIn)
        );
        // The tail cut lands on a char boundary — 2-, 3- and 4-byte text does not panic, and
        // the refusal at the very end still classifies.
        for ch in ["é", "€", "😀"] {
            for n in [
                REFUSAL_TAIL_BYTES / 4,
                REFUSAL_TAIL_BYTES,
                REFUSAL_TAIL_BYTES * 3 + 1,
            ] {
                let wide = ch.repeat(n) + "\nError: exceeded your monthly quota";
                assert_eq!(
                    SeatFailureReason::classify_refusal(&wide, true),
                    Some(SeatFailureReason::QuotaExhausted),
                    "{ch} x {n}"
                );
                assert_eq!(
                    SeatFailureReason::classify_refusal(&ch.repeat(n), true),
                    None,
                    "{ch} x {n} plain"
                );
            }
        }
    }

    /// (F-7R3-001) A spawn that fails `NotFound` is `spawn_failed [not_installed]`, naming the
    /// program; any other spawn error stays unclassified. The text form recognises both the Unix
    /// and the Windows rendering of `os error 2`.
    #[test]
    fn a_not_found_spawn_is_classified_not_installed_and_other_spawn_errors_are_not() {
        let missing =
            std::io::Error::new(std::io::ErrorKind::NotFound, "No such file or directory");
        let f = SeatFailure::spawn_failed("copilot", &missing);
        assert_eq!(f.kind, SeatFailureKind::SpawnFailed);
        assert_eq!(f.reason, Some(SeatFailureReason::NotInstalled));
        assert!(f.detail.starts_with("copilot: "), "{f:?}");
        assert!(
            f.summary().contains("spawn_failed [not_installed]"),
            "{}",
            f.summary()
        );

        let denied = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");
        assert_eq!(SeatFailure::spawn_failed("copilot", &denied).reason, None);

        assert_eq!(
            SeatFailureReason::classify_spawn_detail("No such file or directory (os error 2)"),
            Some(SeatFailureReason::NotInstalled)
        );
        assert_eq!(
            SeatFailureReason::classify_spawn_detail(
                "The system cannot find the file specified. (os error 2)"
            ),
            Some(SeatFailureReason::NotInstalled)
        );
        assert_eq!(
            SeatFailureReason::classify_spawn_detail("Permission denied (os error 13)"),
            None
        );
    }

    /// stdout keeps the TAIL (a CLI states its final error last), cut on a char boundary.
    /// core#466: a ballot's stderr that lists the operator's home is classified from the RAW text
    /// (the signature survives) and persisted with the home prefix redacted, within the cap.
    #[test]
    fn seat_failure_text_is_classified_raw_then_redacted_then_capped() {
        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .expect("HOME or USERPROFILE");
        let listing: String = (0..200)
            .map(|i| format!("{home}/Documents/file-{i}.txt\n"))
            .collect();
        let stderr = format!("{listing}Not logged in · Please run /login\n");
        let f = SeatFailure::new(SeatFailureKind::NonZeroExit, "exit 1").with_output("", &stderr);
        assert_eq!(
            f.reason,
            Some(SeatFailureReason::NotLoggedIn),
            "classified on the raw text"
        );
        assert!(
            !f.stderr.contains(&home),
            "home prefix redacted: {}",
            &f.stderr[..80]
        );
        assert!(
            f.stderr.contains("<home>/Documents/file-"),
            "{}",
            &f.stderr[..80]
        );
        assert!(
            f.stderr.len() <= STDERR_CAPTURE_LIMIT + 8,
            "{}",
            f.stderr.len()
        );
        // `detail` too — a spawn error names the program's path.
        let d = SeatFailure::new(
            SeatFailureKind::SpawnFailed,
            format!("{home}/bin/codex: ENOENT"),
        );
        assert_eq!(d.detail, "<home>/bin/codex: ENOENT");
    }

    #[test]
    fn stdout_keeps_the_tail_within_the_cap_on_a_char_boundary() {
        let head = "x".repeat(STDERR_CAPTURE_LIMIT * 2);
        let out = format!("{head}éé Not logged in");
        let f = SeatFailure::new(SeatFailureKind::NonZeroExit, "").with_stdout(&out);
        assert!(f.stdout.len() <= STDERR_CAPTURE_LIMIT, "{}", f.stdout.len());
        assert!(f.stdout.ends_with("éé Not logged in"), "the tail survives");
        assert_eq!(f.reason, Some(SeatFailureReason::NotLoggedIn));
        // A multi-byte char straddling the cut is dropped whole, never split.
        let straddle = format!("{}é{}", "a".repeat(STDERR_CAPTURE_LIMIT + 1), "b");
        let cut = SeatFailure::new(SeatFailureKind::NonZeroExit, "").with_stdout(&straddle);
        assert!(std::str::from_utf8(cut.stdout.as_bytes()).is_ok());
        assert!(cut.stdout.len() <= STDERR_CAPTURE_LIMIT);
    }

    /// codex, PR#413: an auth signature BEYOND the 4096-byte storage cap must still classify, and
    /// the stored stderr must still SHOW it (head + tail, not head only). Both streams.
    #[test]
    fn an_auth_signature_beyond_the_cap_is_classified_and_the_tail_is_kept() {
        let noise = "x".repeat(STDERR_CAPTURE_LIMIT + 500);
        let stderr =
            format!("usage: seat [options]\n{noise}\nerror: Not logged in · Please run /login");
        let f = SeatFailure::new(SeatFailureKind::NonZeroExit, "").with_output("", &stderr);
        assert_eq!(
            f.reason,
            Some(SeatFailureReason::NotLoggedIn),
            "classified past the cap"
        );
        assert!(f.stderr.len() <= STDERR_CAPTURE_LIMIT, "{}", f.stderr.len());
        assert!(
            f.stderr.starts_with("usage: seat [options]"),
            "the head survives"
        );
        assert!(
            f.stderr
                .ends_with("error: Not logged in · Please run /login"),
            "the tail survives: {:?}",
            &f.stderr[f.stderr.len().saturating_sub(80)..]
        );
        assert!(f.stderr.contains("…[truncated]…"), "the cut is visible");
        // The same through the single-stream setter.
        let g = SeatFailure::new(SeatFailureKind::NonZeroExit, "").with_stderr(&stderr);
        assert_eq!(g.reason, Some(SeatFailureReason::NotLoggedIn));
        assert!(g.stderr.ends_with("Please run /login"));
        // A signature at the HEAD of an over-cap stdout: the stored tail no longer shows it, but
        // the classification — judged over the full text — does.
        let stdout = format!("Not logged in\n{noise}\n{noise}");
        let h = SeatFailure::new(SeatFailureKind::NonZeroExit, "").with_output(&stdout, "");
        assert_eq!(h.reason, Some(SeatFailureReason::NotLoggedIn));
        assert!(h.stdout.len() <= STDERR_CAPTURE_LIMIT);
        // Attaching the other (empty) stream afterwards never downgrades the classification.
        let h = h.with_stderr("");
        assert_eq!(h.reason, Some(SeatFailureReason::NotLoggedIn));
        // Head+tail cuts land on char boundaries.
        let wide = "é".repeat(STDERR_CAPTURE_LIMIT);
        let w = SeatFailure::new(SeatFailureKind::NonZeroExit, "").with_stderr(&wide);
        assert!(w.stderr.len() <= STDERR_CAPTURE_LIMIT);
        assert!(w.stderr.starts_with('é') && w.stderr.ends_with('é'));
    }

    /// Records persisted before `stdout`/`reason` existed still read (both default).
    /// (core#1479) A worker's REPORT that says another component "is not logged in" is the unit's
    /// subject matter: it never classifies as the seat's sign-in refusal, even as the last line of
    /// a failed transcript with a non-zero exit. The two report sentences are verbatim from runs
    /// 1bae451d and fd897d8a, where they benched a signed-in claude seat for the run.
    #[test]
    fn a_report_that_mentions_a_sign_in_is_not_the_seats_refusal() {
        for prose in [
            "The rule model in this seat is not logged in, so I stated the rules myself.",
            "the rule model in this seat returned \"Not logged in\", so the harness stated nothing (exit 2)",
            "- Not logged in: the harness's rule model (the seat's own claude is fine)",
            "> Not logged in",
            "Implemented the auth guard: a user who is not signed in is redirected.",
            "The handler accepts unauthenticated requests.",
            "the login page says please sign in when the session expires",
        ] {
            for text in [
                prose.to_string(),
                format!("(cli `claude` exited 1) Report:\n500/500 units stated.\n{prose}"),
                format!("{prose}\nwicked-seat-launch: floor canary passed"),
            ] {
                assert_eq!(
                    SeatFailureReason::classify_refusal(&text, true),
                    None,
                    "{text:?}"
                );
            }
        }
    }

    /// (core#1479) The CLIs' real sign-in refusals still classify in their own frame: claude's
    /// login instruction (bare, under the wrapped runner's exit marker, after an error label), the
    /// API's `authentication_error`, a phrase that leads an error line, and the engine's own floor
    /// token — each with the launcher's few noise lines under it.
    #[test]
    fn a_sign_in_refusal_in_the_clis_own_frame_still_classifies() {
        for refusal in [
            "Not logged in · Please run /login",
            "(cli `claude` exited 1) Not logged in · Please run /login",
            "error: Not logged in · Please run /login",
            "Invalid API key · Please run /login",
            "API Error: 401 {\"type\":\"error\",\"error\":{\"type\":\"authentication_error\",\"message\":\"OAuth token has expired.\"}}",
            "Error: not signed in",
            "(cli `pi` exited 1) error: authentication required",
            "fatal: not authenticated",
            "✗ Not logged in",
            "(claude is signed out: sign it in (Agents → Sign in), then retry — its seat 'claude' could not run this unit: agent_signed_out: this agent is not signed in for container seats)",
        ] {
            for text in [
                refusal.to_string(),
                format!("{}\n{refusal}", "work output\n".repeat(400)),
                format!("{refusal}\nwicked-seat-launch: floor canary passed\n"),
            ] {
                assert_eq!(
                    SeatFailureReason::classify_refusal(&text, true),
                    Some(SeatFailureReason::NotLoggedIn),
                    "{text:?}"
                );
            }
        }
        // A refusal followed by more than the frame's lines of output is not terminal.
        let buried = format!(
            "Error: not signed in\n{}",
            "more work\n".repeat(REFUSAL_FRAME_LINES)
        );
        assert_eq!(SeatFailureReason::classify_refusal(&buried, true), None);
    }

    #[test]
    fn a_record_without_the_new_fields_deserializes() {
        let legacy = r#"{"kind":"non_zero_exit","exit_code":1,"stderr":"","detail":""}"#;
        let f: SeatFailure = serde_json::from_str(legacy).unwrap();
        assert_eq!(f.stdout, "");
        assert_eq!(f.reason, None);
        let round: SeatFailure =
            serde_json::from_str(&serde_json::to_string(&f.with_stdout("Not logged in")).unwrap())
                .unwrap();
        assert_eq!(round.reason, Some(SeatFailureReason::NotLoggedIn));
    }

    /// (core#1069) Anthropic's usage-exhaustion refusal (run 290a7fee, pi seat) benches the seat.
    #[test]
    fn anthropic_out_of_usage_is_quota_exhausted() {
        let pi = r#"400 {"type":"error","error":{"type":"invalid_request_error","message":"You're out of extra usage. Add more at claude.ai/settings/usage and keep going."}}"#;
        for line in [pi, "You're out of usage."] {
            let q = Some(SeatFailureReason::QuotaExhausted);
            assert_eq!(SeatFailureReason::classify(line, "", true), q, "{line}");
            assert_eq!(SeatFailureReason::classify("", line, true), q, "{line}");
            assert_eq!(SeatFailureReason::classify_refusal(line, true), q, "{line}");
        }
    }

    /// (core#1069) The same words inside a long transcript body, with a normal ending, are the
    /// unit's subject matter; identifier-adjacent variants and a CLI usage line do not classify.
    #[test]
    fn out_of_usage_phrases_as_subject_matter_do_not_classify() {
        let filler = "x".repeat(REFUSAL_TAIL_BYTES * 2);
        let body = format!(
            "the error said \"You're out of extra usage\" and also \"out of usage\"\n{filler}\nAll done."
        );
        assert_eq!(SeatFailureReason::classify_refusal(&body, true), None);
        for text in [
            "fooout of usage",
            "out of usages",
            "out of extra usage_x",
            "usage: agy [options]",
        ] {
            assert_eq!(
                SeatFailureReason::classify_refusal(text, true),
                None,
                "{text}"
            );
        }
    }
}
