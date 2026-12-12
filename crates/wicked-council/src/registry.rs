//! The CLI registry: built-in verified records ∪ an optional user TOML.
//!
//! Discover, don't hardcode-only. We ship a built-in set of verified seats, but a TOML
//! at `~/.config/wicked-council/clis.toml` (or a path override for tests) is merged on
//! load. User records default to `ConfirmOnProbe` so the probe verifies their headless
//! flag before the council relies on them.
//!
//! The registry record is the de-drift source of truth — flags are encoded here, never
//! re-derived per call. The built-in roster uses the CLIs that actually exist in this
//! environment (**claude, agy, codex, copilot, opencode, pi**) so a real probe can detect
//! them. agy stays listed but council-disabled because no timed ballot inside the dispatch
//! budget is on record — NOT because it lacks a headless path: `agy --help` (v1.2.8)
//! documents `--print` / `-p` as "Run a single prompt non-interactively and print the
//! response", which is exactly the invocation its record below encodes. Liveness ≠
//! readiness: `agy --version` answering proves nothing about completing a ballot, and the
//! ballot path never touches ACP for any seat (see the agy record and wicked-core#572).

use std::path::{Path, PathBuf};

use crate::types::{AcpConfig, AcpTransport, AgenticCli, Category, Confidence, InputMode};
use serde::Deserialize;

/// The shape of the user TOML file: `[[cli]]` array-of-tables.
#[derive(Debug, Deserialize)]
struct TomlRegistry {
    #[serde(default)]
    cli: Vec<TomlCli>,
}

/// One `[[cli]]` table. Mirrors [`AgenticCli`] but every field beyond the four required
/// ones is optional, so a minimal record is valid.
#[derive(Debug, Deserialize)]
struct TomlCli {
    key: String,
    display_name: String,
    binary: String,
    headless_invocation: String,
    #[serde(default)]
    category: Option<Category>,
    #[serde(default)]
    input_mode: Option<InputMode>,
    #[serde(default)]
    version_probe: Option<Vec<String>>,
    #[serde(default)]
    trust_flags: Option<Vec<String>>,
    #[serde(default)]
    alt_binaries: Option<Vec<String>>,
    #[serde(default)]
    confidence: Option<Confidence>,
    #[serde(default)]
    enabled_for_council: Option<bool>,
    #[serde(default)]
    seat_eligible_for_work: Option<bool>,
    #[serde(default)]
    capabilities: Option<String>,
    #[serde(default)]
    login_invocation: Option<String>,
    #[serde(default)]
    logout_invocation: Option<String>,
    #[serde(default)]
    credential: Option<crate::types::CredentialRequirement>,
    #[serde(default)]
    free_tier: Option<String>,
    #[serde(default)]
    acp: Option<TomlAcpConfig>,
}

/// TOML-only ACP shape. The resolved [`AcpConfig`] deliberately uses a plain bool on the
/// cross-language wire; this mirror retains omission so a same-binary override can inherit an
/// already-proven built-in admission without treating an explicit `false` as omitted.
#[derive(Debug, Deserialize)]
struct TomlAcpConfig {
    binary: String,
    #[serde(default)]
    start_args: Vec<String>,
    #[serde(default)]
    transport: AcpTransport,
    #[serde(default)]
    auth_method: Option<String>,
    #[serde(default)]
    acp_input_governance: Option<bool>,
    #[serde(default)]
    os_sandbox: Option<bool>,
    /// (IG1-core-1) `false` refuses the OS-sandbox governance floor; absent = floor.
    #[serde(default)]
    governance_floor: Option<bool>,
}

impl From<TomlAcpConfig> for AcpConfig {
    fn from(t: TomlAcpConfig) -> Self {
        Self {
            binary: t.binary,
            start_args: t.start_args,
            transport: t.transport,
            auth_method: t.auth_method,
            acp_input_governance: t.acp_input_governance.unwrap_or(false),
            os_sandbox: t.os_sandbox.unwrap_or(false),
            // Neither is user-settable: both are an evidence-gated engine decision proven
            // against one specific pinned binary (DES-INPUT-GOV-006), not something an operator
            // TOML override can inherit. An override of a seat that has both built in loses them,
            // same as it already loses `acp_input_governance: true` unless restated.
            acp_governance_env: None,
            verified_version: None,
            // Already optional on the resolved record: `None` (omitted) is the floor.
            governance_floor: t.governance_floor,
        }
    }
}

impl From<TomlCli> for AgenticCli {
    fn from(t: TomlCli) -> Self {
        AgenticCli {
            key: t.key,
            display_name: t.display_name,
            binary: t.binary,
            headless_invocation: t.headless_invocation,
            category: t.category.unwrap_or_default(),
            input_mode: t.input_mode.unwrap_or_default(),
            version_probe: t.version_probe.unwrap_or_default(),
            trust_flags: t.trust_flags.unwrap_or_default(),
            alt_binaries: t.alt_binaries.unwrap_or_default(),
            // User records default to confirm-on-probe.
            confidence: t.confidence.unwrap_or(Confidence::ConfirmOnProbe),
            enabled_for_council: t.enabled_for_council.unwrap_or(true),
            seat_eligible_for_work: t.seat_eligible_for_work.unwrap_or(true),
            // A user record without [cli.acp] falls back to single-shot; note that an
            // overlay REPLACES its built-in wholesale, so overriding a CLI that has a
            // built-in ACP config requires restating [cli.acp] in the TOML — INCLUDING
            // `acp_input_governance = true` for an admitted adapter. Omitting the block does not
            // just drop multi-turn ACP: it silently drops the seat's INPUT-GOVERNANCE admission,
            // so a governed unit on that seat runs the wrapped path unchecked and discloses
            // `GovernanceUnenforced`. Verified live 2026-09-05: an opencode override without
            // [cli.acp] ran ungoverned until the block (with acp_input_governance) was restated.
            // core#379 tracks warning on this silent-drop; there is no inheritance for a missing
            // block (the wholesale-replace is the deliberate escape hatch to run a seat wrapped).
            acp: t.acp.map(Into::into),
            capabilities: t.capabilities,
            login_invocation: t.login_invocation,
            logout_invocation: t.logout_invocation,
            governance_class: None,
            credential: t.credential,
            free_tier: t.free_tier,
            health: None,
        }
    }
}

/// The built-in, hand-verified registry. These are the agentic CLIs available in this
/// environment (**claude, agy, codex, copilot, opencode, pi**; agy listed but
/// council-disabled — no timed ballot on record). The full roster is data, not logic;
/// it grows by appending records here or via the user TOML.
/// (operator ruling 2026-10-11) OPT-IN seats: never in a DEFAULT pool — launch defaults, judge and
/// council pools drawn beyond the run's own roster — only where the operator picked them (the run's
/// configured roster, a clis.toml / launch choice). opencode keeps wedging (30-minute silent ACP
/// turns, hangs in both modes).
pub const OPT_IN_SEATS: &[&str] = &["opencode"];

/// Whether `key` (any instance, `opencode#2` included) is an [`OPT_IN_SEATS`] seat.
pub fn is_opt_in(key: &str) -> bool {
    let cli = key.split('#').next().unwrap_or(key);
    OPT_IN_SEATS.contains(&cli)
}

pub fn builtin() -> Vec<AgenticCli> {
    vec![
        AgenticCli {
            key: "claude".into(),
            display_name: "Claude Code".into(),
            binary: "claude".into(),
            headless_invocation: "claude -p \"{PROMPT}\"".into(),
            category: Category::AgenticCoder,
            input_mode: InputMode::PromptArg,
            version_probe: vec!["claude".into(), "--version".into()],
            trust_flags: vec!["--dangerously-skip-permissions".into()],
            alt_binaries: vec![],
            confidence: Confidence::Verified,
            enabled_for_council: true,
            seat_eligible_for_work: true,
            acp: Some(AcpConfig {
                binary: "claude-agent-acp".into(),
                start_args: vec![],
                transport: AcpTransport::Stdio,
                auth_method: None,
                // claude-agent-acp's pinned adapter proof passed DES-INPUT-GOV-001 §3.
                acp_input_governance: true,
                os_sandbox: false,
                acp_governance_env: None,
                verified_version: None,
                governance_floor: None,
            }),
            capabilities: Some(
                "broad reasoning, architecture design, TypeScript/React/web, \
                 refactoring, API design, technical writing, multi-file edits"
                    .into(),
            ),
            login_invocation: None,
            logout_invocation: None,
            governance_class: None,
            credential: Some(crate::types::CredentialRequirement::Required),
            free_tier: None,
            health: None,
        },
        AgenticCli {
            key: "agy".into(),
            display_name: "Antigravity".into(),
            binary: "agy".into(),
            // `agy -p` is the documented non-interactive mode; `agy run` spawns the
            // bubbletea TUI and dies headless ("could not open TTY"). On the container floor the
            // engine's carrier runs it as `agy --dangerously-skip-permissions --print-timeout
            // <budget> --output-format stream-json -p=<prompt>` (wicked-core
            // `execute_wrapped::inject_agy_headless`, `worker_sandbox::agy_permissions_under_floor`):
            // the prompt glued to `-p` (agy refuses `-p --` and a `-p` value that starts with `--`),
            // stdin a closed pipe (on `/dev/null` agy waits out its 60 s sign-in prompt).
            headless_invocation: "agy -p \"{PROMPT}\"".into(),
            category: Category::AgenticCoder,
            input_mode: InputMode::PromptArg,
            version_probe: vec!["agy".into(), "--version".into()],
            trust_flags: vec![],
            alt_binaries: vec![],
            confidence: Confidence::Verified,
            // Disabled 2026-09. The original justification recorded here named a mechanism
            // this crate does not have: *"agy never establishes an ACP session, so every
            // seating costs a full dispatch-budget timeout."* A council ballot never attempts
            // an ACP session FOR ANY SEAT — `dispatch.rs`'s `run_in_isolation` tokenizes
            // `cli.headless_invocation` and spawns that argv directly, and `dispatch.rs`
            // carries no ACP reference outside one test fixture (`acp: None`). Whatever was
            // observed in 2026-09, ACP was not the ballot-path cause; `agy-acp` was not even
            // installed on the host that observed it (`which agy-acp` → not found), so
            // nothing had a bridge to spawn. What remains true is narrower and is why the
            // seat stays benched: no ballot completing inside the dispatch budget is on
            // record for agy. Re-enable on a timed round-trip, not on a bridge
            // (wicked-core#572; and note #572 separately observes that this one flag also
            // gates governed-work seating and evaluator reassignment, which is a design
            // question, not a fact this comment can settle).
            enabled_for_council: false,
            seat_eligible_for_work: false,
            // Resolved by NAME off PATH — and two different programs now ship this bin name:
            // wicked-crew's own bridge (`packages/agent-acp-bridges`, bin `agy-acp`) and a
            // community `agy-acp` published on npm (0.5.2, Apache-2.0, "ACP v1 + experimental
            // draft ACP v2", github.com/shindgew/agy-acp). The older note that "no ecosystem
            // adapter exists for Antigravity yet" is no longer true. Neither program has been
            // proven against this seat, the npm one is not wicked-maintained, and neither is
            // installed here (`which agy-acp` → not found) — so which one a spawn would get
            // is an unresolved PATH-order question, not a settled choice.
            acp: Some(AcpConfig {
                binary: "agy-acp".into(),
                start_args: vec![],
                transport: AcpTransport::Stdio,
                auth_method: None,
                // Unadmitted pending its ACP permission-round-trip proof.
                acp_input_governance: false,
                os_sandbox: false,
                acp_governance_env: None,
                verified_version: None,
                governance_floor: None,
            }),
            capabilities: Some(
                "fast iteration, multi-language code generation, open-source models, \
                 structured output, scripting"
                    .into(),
            ),
            login_invocation: None,
            logout_invocation: None,
            governance_class: None,
            credential: Some(crate::types::CredentialRequirement::Required),
            free_tier: None,
            health: None,
        },
        AgenticCli {
            key: "codex".into(),
            display_name: "Codex".into(),
            binary: "codex".into(),
            // --skip-git-repo-check: unit sandboxes/worktrees are often not git repos;
            // without it codex refuses with "Not inside a trusted directory" (headless
            // has no prompt to answer). Approvals/sandboxing are set by `trust_flags`, below.
            headless_invocation: "codex exec --skip-git-repo-check \"{PROMPT}\"".into(),
            category: Category::AgenticCoder,
            input_mode: InputMode::PromptArg,
            version_probe: vec!["codex".into(), "--version".into()],
            // BOUNDED posture, not the full bypass (crew#427). codex is the seat the
            // evaluator≠creator router moves review/test units onto, and its default sandbox is
            // READ-ONLY — every write/temp/socket the verification suite needs is refused, so the
            // reviewer defaults to "not ready". The obvious fix (`--dangerously-bypass-approvals-
            // and-sandbox`, which turns codex's OWN sandbox off) is UNSAFE on the governed-worker
            // path: wicked-core's boundary gate is claude-specific (`gate_hook` PreToolUse), so a
            // codex worker with no sandbox AND no gate would be UNBOUNDED — free to write outside
            // its worktree. `--sandbox workspace-write` is codex's native bounded mode: writes are
            // confined to the workspace (the worktree + in-boundary scratch) and DENIED outside,
            // and `codex exec` is already non-interactive so no approval flag is needed — CAVEAT
            // (core#769): an account whose signed requirements bundle forbids `never` turns exec
            // into `on-request` with no approver, every command is `Rejected("approval request
            // failed")`, and no flag passed here changes that (`--approve-for-me`, codex-cli
            // 0.160, is the candidate where a policy allows the `auto_review` reviewer — unproven
            // on such an account). The engine benches the seat instead
            // (`SeatFailureReason::in_tool_approval_refusals`). codex's
            // own workspace-write sandbox is then the boundary — aligned with path_policy's intent
            // that the worktree is the write root — which is safe WITHOUT the claude-only gate.
            // Operators overriding codex in their wicked-council clis.toml (see `default_user_path`;
            // `~/.config/...` on Unix, `%USERPROFILE%\...` on Windows) should mirror this:
            //   trust_flags = ["--sandbox", "workspace-write"]
            trust_flags: vec!["--sandbox".into(), "workspace-write".into()],
            alt_binaries: vec![],
            confidence: Confidence::Verified,
            enabled_for_council: true,
            seat_eligible_for_work: true,
            // Official ACP-org adapter (@agentclientprotocol/codex-acp) — a TS/Node bridge
            // around the `codex` CLI, not a Rust binary.
            acp: Some(AcpConfig {
                binary: "codex-acp".into(),
                start_args: vec![],
                transport: AcpTransport::Stdio,
                auth_method: None,
                // OQ-CODEX-ACP-001 resolved NOT admitted. Five live captures against the pinned
                // codex-acp@1.9.0 (gitHead 67db0d3d) driving codex-cli 0.153.3
                // (see .product/evidence/oq-codex-acp-001/) show the adapter OBSERVE an action's
                // risk and proceed anyway — worse than absent plumbing: an explicit `rm -rf` turn
                // logged codex's own internal reviewer ("Risk: medium, Authorization: high,
                // Approved") and self-deleted the directory with zero session/request_permission
                // round-trips to the client. The permission machinery (CodexApprovalHandler) exists
                // and works, but the default AgentMode's approvalsReviewer:"auto_review" resolves
                // essentially every core read/edit/bash/write intent itself before that machinery is
                // reached — confirmed across ordinary, sandbox-denied, and destructive turns, and
                // even under ReadOnly. Secondary gap: its permission requests carry no canonical
                // tool name, only a human-readable title (often the literal shell command) —
                // pretool_payload can still parse that (title becomes the name), but policy then
                // matches on free shell text instead of a canonical tool identity, a degraded
                // basis for admission. Stays disclosed-ungoverned
                // until a pinned adapter version proves per-call gating for every core intent.
                // OQ-CODEX-ACP-PROVISION-001 (see .product/DES-INPUT-GOV-007-codex-acp-provision-research.md)
                // asked the opencode-style follow-up:
                // is there a config/flag/env that routes approvals to the client instead of
                // auto_review, the way OPENCODE_CONFIG_CONTENT did for opencode (DES-INPUT-GOV-006)?
                // Source-verified across codex-acp@1.9.0 and @1.10.0 (identical on this surface):
                // NO. session/setMode, session/setConfigOption, and INITIAL_AGENT_MODE all resolve
                // to the same 3 hardcoded AgentMode presets; none pairs approvalsReviewer:"user"
                // with a sandbox that actually denies the write (ReadOnly asks but its
                // workspaceWrite sandbox lets writes through anyway, so nothing ever escalates).
                // CODEX_CONFIG only merges model_provider/mcp_servers, never approval/sandbox
                // fields. A richer app-server permission-profile surface (PermissionProfile /
                // RequestPermissionProfile / ActivePermissionProfile) is vendored in codex-acp's
                // own repo but never called from its compiled dist/index.js (zero references) —
                // the protocol capability exists, this adapter just doesn't bridge to it yet.
                // Currency re-check 2026-09-22 against codex-acp@1.12.0 (then `latest`, two
                // minors past the version this verdict was written on): the decisive markers
                // are unchanged in its compiled `dist/index.js` — `PermissionProfile`,
                // `RequestPermissionProfile` and `ActivePermissionProfile` still have ZERO
                // references, while `approvalsReviewer` and `auto_review` are still present.
                // The verdict holds; only the reviewer-preset question was re-checked, not
                // the whole surface.
                // Genuinely blocked-on-upstream, not unresearched: forward path is either an
                // upstream codex-acp release wiring up what it already vendors, or a wicked-owned
                // bridge speaking the codex app-server protocol directly. No re-proof evidence
                // directory was produced — there was no provisioning mechanism to re-prove.
                acp_input_governance: false,
                os_sandbox: false,
                acp_governance_env: None,
                verified_version: None,
                governance_floor: None,
            }),
            capabilities: Some(
                "algorithm implementation, Python/JavaScript code generation, \
                 code completion, OpenAI model family"
                    .into(),
            ),
            login_invocation: None,
            logout_invocation: None,
            governance_class: None,
            credential: Some(crate::types::CredentialRequirement::Required),
            free_tier: None,
            health: None,
        },
        AgenticCli {
            key: "pi".into(),
            display_name: "Pi CLI".into(),
            binary: "pi".into(),
            headless_invocation: "pi -p \"{PROMPT}\"".into(),
            category: Category::AgenticCoder,
            input_mode: InputMode::PromptArg,
            version_probe: vec!["pi".into(), "--version".into()],
            trust_flags: vec![],
            alt_binaries: vec![],
            confidence: Confidence::Verified,
            enabled_for_council: true,
            seat_eligible_for_work: true,
            // Community adapter (npm `pi-acp`) — sessions + resumption.
            acp: Some(AcpConfig {
                binary: "pi-acp".into(),
                start_args: vec![],
                transport: AcpTransport::Stdio,
                auth_method: None,
                // OQ-PI-ACP-001 RESOLVED ADMITTED, with the gate loaded (core#563). pi-acp's own
                // tool path is a fire-and-forget `tool_call` NOTIFICATION (a core `write` goes
                // pending -> in_progress -> completed with zero `session/request_permission`
                // round-trips; reproduced on pi-acp 0.0.32), so the seat is governed by a GATE
                // EXTENSION instead: `mikeparcewski/pi-governance` handles pi's awaited `tool_call`
                // hook for every tool and asks through `ctx.ui.confirm`, which pi-acp bridges into
                // a real `session/request_permission` (`extension_ui_request` ->
                // `requestExtensionPermission`). Only an explicit yes runs the call; a reject, a
                // cancel, a thrown dialog or a mode with no permission channel denies it.
                //
                // The gate rides `acp_governance_env` below: crew's `wicked-pi` launcher loads it
                // (`--no-extensions -e <gate>`, a sha-pinned tarball) when `WICKED_PI_GOVERNANCE`
                // is set, and refuses to start pi (exit 126) when it is requested and missing.
                // Captured offline with a scripted model (pi 0.84.2; pi-acp 0.0.32 and 0.0.34;
                // pi-governance evidence `pi-0.84.2_pi-acp-0.0.32/`): read, bash, edit and write
                // each ask once, in order; a reject fails every call with zero side effects; an
                // allow runs each after its answer; a fail-open mutant of the gate fails the
                // capture.
                //
                // No `verified_version`: `pi-acp --version` prints nothing, so a pin could never
                // match. Admission rests instead on the engine's BYPASS DETECTOR
                // (`acp_runner::pi_ungranted_completion`): on a governed pi seat, a tool call that
                // completes without a granted confirm naming its id fails the turn — a missing
                // gate (an overridden `PI_ACP_PI_COMMAND`, a pi update that changed the hook) is
                // caught on its first call, never trusted. The confirm envelope is re-shaped
                // into the tool request it stands for (`acp_permission::normalize_pi_permission_
                // request`), so the boundary and the remote-write fence read the real path and
                // command.
                acp_input_governance: true,
                os_sandbox: false,
                acp_governance_env: Some(("WICKED_PI_GOVERNANCE".into(), "1".into())),
                verified_version: None,
                governance_floor: None,
            }),
            capabilities: Some(
                "conversational reasoning, nuanced analysis, cross-language tasks, \
                 explanation and documentation"
                    .into(),
            ),
            login_invocation: None,
            logout_invocation: None,
            governance_class: None,
            credential: Some(crate::types::CredentialRequirement::Required),
            free_tier: None,
            health: None,
        },
        AgenticCli {
            key: "copilot".into(),
            display_name: "GitHub Copilot CLI".into(),
            binary: "copilot".into(),
            headless_invocation: "copilot -p \"{PROMPT}\"".into(),
            category: Category::AgenticCoder,
            input_mode: InputMode::PromptArg,
            version_probe: vec!["copilot".into(), "--version".into()],
            // (core#366) No grant here: a council ballot runs these flags with no read-only lever
            // and no MCP pin. A WORKER launch adds `--allow-all-tools` itself
            // (execute_wrapped `copilot_worker_grant`).
            trust_flags: vec![],
            alt_binaries: vec!["gh-copilot".into()],
            confidence: Confidence::Verified,
            enabled_for_council: true,
            seat_eligible_for_work: true,
            // Native ACP over stdio (`copilot --acp`, no bridge — same binary as headless mode).
            acp: Some(AcpConfig {
                binary: "copilot".into(),
                start_args: vec!["--acp".into()],
                transport: AcpTransport::Stdio,
                auth_method: None,
                // OQ-COPILOT-ACP-001 resolved NOT admitted (see .product/evidence/
                // oq-copilot-acp-001/ and .product/DES-INPUT-GOV-004-copilot-acp-admission.md).
                // Unlike pi (plumbing exists, but nothing raises an ask unless a gate
                // extension is loaded — see the pi seat above, wicked-core#571) and codex
                // (plumbing exists but is short-circuited by an internal reviewer),
                // copilot's default invocation — this
                // exact one, no extra flags — genuinely blocks on session/request_permission for
                // every edit and every bash-class call observed, including a destructive `rm -rf`
                // and a network `curl`, and a selected reject was proven to actually prevent the
                // action (the only one of pi/codex/copilot where that held). The gap: in-workspace
                // reads complete with zero permission requests (only out-of-workspace reads are
                // gated), and every request carries a free-text title, never a canonical tool
                // name. The read gap does not change worktree-boundary allow/deny outcomes (the
                // gate would allow an in-worktree read anyway) but leaves no audit claim for those
                // calls and is a standing gap the moment a content/path-pattern read policy exists.
                // A scoped (edit/execute-only) admission is possible in principle but needs a
                // capability-shape change beyond a single bool (OQ-ACP-GOV-SCOPE-001, unresolved).
                // Stays disclosed-ungoverned until either the read gap closes or scoped admission
                // ships.
                acp_input_governance: false,
                os_sandbox: false,
                acp_governance_env: None,
                verified_version: None,
                governance_floor: None,
            }),
            capabilities: Some(
                "GitHub context, pull request review, commit-level changes, \
                 popular library patterns, IDE-native suggestions"
                    .into(),
            ),
            login_invocation: None,
            logout_invocation: None,
            governance_class: None,
            credential: Some(crate::types::CredentialRequirement::Required),
            free_tier: None,
            health: None,
        },
        AgenticCli {
            key: "opencode".into(),
            display_name: "opencode".into(),
            binary: "opencode".into(),
            headless_invocation: "opencode run \"{PROMPT}\"".into(),
            category: Category::AgenticCoder,
            input_mode: InputMode::PromptArg,
            version_probe: vec!["opencode".into(), "--version".into()],
            trust_flags: vec![],
            alt_binaries: vec![],
            confidence: Confidence::Verified,
            enabled_for_council: true,
            seat_eligible_for_work: true,
            // opencode speaks NATIVE ACP over stdio (`opencode acp`) — no bridge needed.
            acp: Some(AcpConfig {
                binary: "opencode".into(),
                start_args: vec!["acp".into()],
                transport: AcpTransport::Stdio,
                auth_method: None,
                // ADMITTED. OQ-OPENCODE-ACP-001 (see .product/evidence/oq-opencode-acp-001/ and
                // .product/DES-INPUT-GOV-005-opencode-acp-admission.md) found the registry's
                // *unconfigured* invocation never emits session/request_permission for any
                // in-worktree core intent: opencode's default "build" agent ships a baked
                // "*": "allow" ruleset, so Permission.ask() returns before the client is ever
                // asked. OQ-OPENCODE-ACP-PROVISION-001 (DES-INPUT-GOV-006, oq-opencode-acp-002)
                // closed that gap: `acp_governance_env` below forces every core intent through a
                // real session/request_permission round-trip, verified live to (a) gate all four
                // of read/edit/bash/write, (b) survive a target repo shipping its OWN permissive
                // opencode.json (the env var loads strictly after project config in opencode's
                // documented precedence order, so a colliding file cannot defeat it), and
                // (c) genuinely block a destructive `rm -rf` on reject. Once asked, wicked-core's
                // own AcpGate decides allow/deny — the injected value is a forcing function, not
                // a policy (DES-INPUT-GOV-006 §1.1). Requests still carry only a free-text
                // `toolCall.title`, never a canonical name; this admission accepts title-as-name
                // as pretool_payload's identity basis (same gap codex/copilot's own verdicts
                // recorded) rather than blocking on the separate toolCall.kind-normalization
                // follow-up DES-INPUT-GOV-006 §4 files. `verified_version` below fails this
                // seat's governance closed (not the spawn) if the actual resolved binary is not
                // the exact build this was proven against — opencode's Homebrew tap auto-updates
                // with no lockfile.
                acp_input_governance: true,
                os_sandbox: false,
                // `"task":"deny"` (F-W1-002 / BC-75): opencode 1.17.18's ACP layer forwards a
                // `permission.asked` only for sessions it opened itself (`acp/permission.ts`
                // `process()` → `tryGet(sessionID)` → return when absent; the session store holds
                // only `session/new|load|resume|fork`). A `task` subagent's session is never in
                // that store, so its asks reach neither the client nor a reject — the seat sits on
                // a dead turn until the budget kills it (upstream anomalyco/opencode#48232). The
                // seat's own config denies the tool, so no subagent spawns under ACP; the root
                // session's asks are answered exactly as before.
                //
                // core#911 (opencode 2.x): `"execute":"deny"` removes Code Mode, a 2.x built-in
                // that runs model-written JavaScript with `fetch` and never reaches the permission
                // ask (`"execute":"ask"` does not gate it; an unknown key is accepted by 1.x). The
                // rules are restated on `agent.build.permission` because an agent's own rules are
                // evaluated after every document's top-level rules: a repository `opencode.json`
                // or `.opencode/agent/build.md` allowing `bash` on `build` otherwise ran `rm -rf`
                // with zero asks. The engine composes the `*_*` MCP deny, `default_agent` and the
                // selectable-agent pins onto this (`mcp_isolation::opencode_config`).
                acp_governance_env: Some((
                    "OPENCODE_CONFIG_CONTENT".into(),
                    r#"{"$schema":"https://opencode.ai/config.json","permission":{"read":"ask","edit":"ask","bash":"ask","task":"deny","execute":"deny"},"agent":{"build":{"permission":{"read":"ask","edit":"ask","bash":"ask","task":"deny","execute":"deny"}}}}"#.into(),
                )),
                // core#911: re-proved against opencode 2.0.25 (Homebrew `opencode`, tag
                // `v2.0.25` = b44eea9). 2.x prints `opencode v2.0.25` for `--version`, and the
                // pin compares the first line byte-for-byte, so the pin is that whole line. With
                // this doc every core intent asks with a canonical `toolCall.name`, a reject
                // blocks, Code Mode and `subagent` are hidden, MCP tools (config- or
                // ACP-sourced) are unreachable, and a hostile repository `opencode.json`,
                // `.opencode/agent{,s}/*.md` or `mode/*.md` (allow-all on `build`, `build`
                // demoted / hidden / disabled, `default_agent` hijacked) keeps the session on
                // `build` with every intent asked. Not closable by this doc, closed by the spawn
                // instead (core#914): opencode imports a repository's `.opencode/plugin{,s}/*.js`
                // and spawns the commands of its configured MCP servers at session start, unasked
                // — every seat spawn sets `OPENCODE_DISABLE_PROJECT_CONFIG=1`
                // (`wicked_apps_core::spawn::SeatConfig::apply`), so no repository opencode
                // configuration loads at all (1.17.18 over ACP still IMPORTS a repository plugin
                // module, which runs its top-level code, but does not call its plugin function).
                verified_version: Some("opencode v2.0.25".into()),
                governance_floor: None,
            }),
            capabilities: Some(
                "open-source models, local/private code, broad language support, \
                 configurable backends"
                    .into(),
            ),
            login_invocation: None,
            logout_invocation: None,
            governance_class: None,
            credential: Some(crate::types::CredentialRequirement::Optional),
            free_tier: Some("OpenCode Zen free models (no account needed)".into()),
            health: None,
        },
    ]
}

/// The default user-registry path: `~/.config/wicked-council/clis.toml`.
/// Returns `None` if a home directory cannot be determined.
pub fn default_user_path() -> Option<PathBuf> {
    // Cross-platform home resolution without the `dirs` crate.
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)?;
    Some(
        home.join(".config")
            .join("wicked-council")
            .join("clis.toml"),
    )
}

/// Load the merged registry: built-ins overlaid with the user TOML at `user_path`
/// (if it exists and parses). On key collision the **user** record wins (the user can
/// override a built-in). A missing file is not an error — built-ins are returned.
///
/// Returns `Err` only if the file exists but cannot be parsed (so a malformed TOML is
/// surfaced honestly rather than silently dropped).
pub fn load(user_path: Option<&Path>) -> Result<Vec<AgenticCli>, String> {
    let mut merged: Vec<AgenticCli> = builtin();

    if let Some(path) = user_path {
        if path.exists() {
            let raw = std::fs::read_to_string(path)
                .map_err(|e| format!("reading {}: {e}", path.display()))?;
            let parsed: TomlRegistry =
                toml::from_str(&raw).map_err(|e| format!("parsing {}: {e}", path.display()))?;
            for tcli in parsed.cli {
                // Whether the override OMITTED trust_flags entirely (`None`) vs. specified them
                // (`Some`, including an explicit `[]`). An omission must not silently strip a
                // built-in seat's trust posture: a hand-edited override of `codex` that drops
                // `trust_flags` otherwise runs codex in its own read-only sandbox, where every
                // governed unit REFUSES to edit/test/network (crew#419). An explicit `[]` stays
                // deliberately-untrusted.
                let omitted_trust = tcli.trust_flags.is_none();
                // Same omission-vs-specified distinction for `enabled_for_council`: the
                // `From` default is `true`, so a metadata-only override of a DISABLED
                // built-in (agy) would silently re-seat it. An omission inherits the
                // built-in's value; re-enabling takes an explicit `enabled_for_council = true`.
                let omitted_enabled = tcli.enabled_for_council.is_none();
                // (core#572) …and for `seat_eligible_for_work`, by the same rule.
                let omitted_work = tcli.seat_eligible_for_work.is_none();
                // A nested option is needed here: `AcpConfig` deliberately resolves the field to
                // bool for consumers, while merging must distinguish omission from explicit false.
                let omitted_acp_gov = tcli
                    .acp
                    .as_ref()
                    .is_some_and(|acp| acp.acp_input_governance.is_none());
                // Boundary 1 is an operator-selected per-seat capability. Preserve an opted-in
                // built-in setting for a same-binary metadata override, while an explicit false
                // remains an opt-out and a binary swap requires an explicit re-enable.
                let omitted_os_sandbox = tcli
                    .acp
                    .as_ref()
                    .is_some_and(|acp| acp.os_sandbox.is_none());
                // (IG1-core-1) The floor opt-out inherits like the two flags above: a same-binary
                // override that omits it keeps the built-in's setting; a binary swap does not.
                let omitted_governance_floor = tcli
                    .acp
                    .as_ref()
                    .is_some_and(|acp| acp.governance_floor.is_none());
                // (core#379) The override omits the WHOLE `[cli.acp]` block: the wholesale-replace
                // rule (module doc) drops the built-in's ACP config, so the seat runs wrapped and
                // ungoverned — silently, until now. Warn only; the rule itself is unchanged.
                let omitted_acp_block = tcli.acp.is_none();
                let mut cli: AgenticCli = tcli.into();
                if let Some(slot) = merged.iter_mut().find(|c| c.key == cli.key) {
                    if omitted_acp_block && slot.acp.is_some() {
                        eprintln!(
                            "wicked-council: seat '{}' overrides a built-in that carries [cli.acp] \
                             but the override omits it — the seat runs WRAPPED and UNGOVERNED \
                             (restate [cli.acp] with acp_input_governance = true to keep the \
                             admission; wicked-core#379)",
                            cli.key
                        );
                    }
                    // User record overrides a built-in with the same key.
                    if omitted_trust && !slot.trust_flags.is_empty() {
                        cli.trust_flags = slot.trust_flags.clone();
                        eprintln!(
                            "wicked-council: seat '{}' overrides a built-in that carries \
                             trust_flags but the override omits them — inheriting the built-in's \
                             {:?} (specify `trust_flags = []` to run it deliberately untrusted; \
                             crew#419)",
                            cli.key, cli.trust_flags
                        );
                    }
                    // (core#447) The credential requirement describes the CLI, not the record: a
                    // same-binary override that omits it keeps the built-in's (and its label).
                    if cli.credential.is_none() && cli.binary == slot.binary {
                        cli.credential = slot.credential;
                        if cli.free_tier.is_none() {
                            cli.free_tier = slot.free_tier.clone();
                        }
                    }
                    if omitted_enabled && !slot.enabled_for_council {
                        cli.enabled_for_council = false;
                        eprintln!(
                            "wicked-council: seat '{}' overrides a council-disabled built-in \
                             but the override omits enabled_for_council — staying disabled \
                             (set `enabled_for_council = true` to re-seat it deliberately)",
                            cli.key
                        );
                    }
                    if omitted_work && !slot.seat_eligible_for_work {
                        cli.seat_eligible_for_work = false;
                    }
                    if omitted_acp_gov {
                        if let (Some(new_acp), Some(builtin_acp)) =
                            (cli.acp.as_mut(), slot.acp.as_ref())
                        {
                            // A proof belongs to the pinned adapter, never merely its seat key.
                            // An operator who swaps the binary must explicitly re-admit it.
                            if builtin_acp.acp_input_governance
                                && !new_acp.acp_input_governance
                                && new_acp.binary == builtin_acp.binary
                            {
                                new_acp.acp_input_governance = true;
                                eprintln!(
                                    "wicked-council: seat '{}' overrides a built-in whose ACP adapter \
                                     '{}' is admitted to input governance but [cli.acp] omits \
                                     acp_input_governance — inheriting true (set \
                                     acp_input_governance = false to opt out deliberately; \
                                     wicked-core#364)",
                                    cli.key, builtin_acp.binary
                                );
                            }
                        }
                    }
                    if omitted_os_sandbox {
                        if let (Some(new_acp), Some(builtin_acp)) =
                            (cli.acp.as_mut(), slot.acp.as_ref())
                        {
                            if builtin_acp.os_sandbox && new_acp.binary == builtin_acp.binary {
                                new_acp.os_sandbox = true;
                                eprintln!(
                                    "wicked-council: seat '{}' override omits os_sandbox — \
                                     inheriting the built-in kernel write-containment setting",
                                    cli.key
                                );
                            }
                        }
                    }
                    if omitted_governance_floor {
                        if let (Some(new_acp), Some(builtin_acp)) =
                            (cli.acp.as_mut(), slot.acp.as_ref())
                        {
                            if builtin_acp.governance_floor.is_some()
                                && new_acp.binary == builtin_acp.binary
                            {
                                new_acp.governance_floor = builtin_acp.governance_floor;
                            }
                        }
                    }
                    *slot = cli;
                } else {
                    merged.push(cli);
                }
            }
        }
    }

    Ok(merged)
}

/// `registry list` payload: the merged records as JSON, plus counts.
pub fn list_json(clis: &[AgenticCli]) -> serde_json::Value {
    serde_json::json!({
        "count": clis.len(),
        "clis": clis,
    })
}

#[cfg(test)]
mod tests {
    /// core#447: each built-in declares its credential requirement — opencode answers on a free
    /// tier (`optional`, labelled), every other seat needs a sign-in — and a TOML record states
    /// `credential` / `free_tier`; the roster wire carries both, an undeclared record carries none.
    #[test]
    fn every_builtin_declares_its_credential_requirement_447() {
        use crate::types::CredentialRequirement as C;
        for c in builtin() {
            let want = if c.key == "opencode" {
                C::Optional
            } else {
                C::Required
            };
            assert_eq!(c.credential, Some(want), "{}", c.key);
            assert_eq!(c.free_tier.is_some(), c.key == "opencode", "{}", c.key);
        }
        let parsed: Vec<AgenticCli> = toml::from_str::<TomlRegistry>(
            r#"
[[cli]]
key = "freebie"
display_name = "Freebie"
binary = "freebie"
headless_invocation = "freebie {PROMPT}"
credential = "optional"
free_tier = "the vendor's free models"

[[cli]]
key = "plain"
display_name = "Plain"
binary = "plain"
headless_invocation = "plain {PROMPT}"
"#,
        )
        .unwrap()
        .cli
        .into_iter()
        .map(Into::into)
        .collect();
        assert_eq!(parsed[0].credential, Some(C::Optional));
        assert_eq!(
            parsed[0].free_tier.as_deref(),
            Some("the vendor's free models")
        );
        let wire = serde_json::to_value(&parsed[0]).unwrap();
        assert_eq!(wire["credential"], "optional");
        assert_eq!(wire["free_tier"], "the vendor's free models");
        assert_eq!(parsed[1].credential, None);
        let wire = serde_json::to_value(&parsed[1]).unwrap();
        assert!(wire.get("credential").is_none() && wire.get("free_tier").is_none());
    }

    use super::*;
    use std::io::Write;

    #[test]
    fn builtin_lists_real_clis() {
        let clis = builtin();
        let keys: Vec<&str> = clis.iter().map(|c| c.key.as_str()).collect();
        // The real CLIs available in this environment.
        assert!(keys.contains(&"claude"), "claude must be a built-in seat");
        assert!(keys.contains(&"agy"), "agy must be a built-in seat");
        assert!(keys.contains(&"pi"), "pi must be a built-in seat");
        // agy stays listed (roster completeness) but council-disabled because no ballot
        // completing inside the dispatch budget is on record — not for want of a headless
        // path (`agy -p` is documented) and not for want of a bridge (the ballot path never
        // opens an ACP session for any seat). See the seat record's note.
        let agy = clis.iter().find(|c| c.key == "agy").unwrap();
        assert!(
            !agy.enabled_for_council,
            "agy must stay council-disabled until a timed ballot round-trip is on record"
        );
        // Built-ins ship Verified confidence.
        assert!(clis.iter().all(|c| c.confidence == Confidence::Verified));
    }

    /// core#572: `seat_eligible_for_work` defaults to true, rides the TOML, and an override that
    /// omits it inherits the built-in's value (the `enabled_for_council` rule).
    #[test]
    fn the_work_flag_defaults_true_and_an_override_that_omits_it_inherits() {
        assert!(builtin()
            .iter()
            .all(|c| c.seat_eligible_for_work == c.enabled_for_council));
        let dir = std::env::temp_dir().join(format!(
            "wc-work-flag-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("clis.toml");
        std::fs::write(
            &path,
            r#"
[[cli]]
key = "voter"
display_name = "Voter"
binary = "voter"
headless_invocation = "voter {PROMPT}"
seat_eligible_for_work = false

[[cli]]
key = "agy"
display_name = "agy (override)"
binary = "agy"
headless_invocation = "agy -p {PROMPT}"
enabled_for_council = true
"#,
        )
        .unwrap();
        let clis = load(Some(&path)).unwrap();
        let voter = clis.iter().find(|c| c.key == "voter").unwrap();
        assert!(voter.enabled_for_council && !voter.seat_eligible_for_work);
        let agy = clis.iter().find(|c| c.key == "agy").unwrap();
        assert!(agy.enabled_for_council, "re-enabled for the council");
        assert!(
            !agy.seat_eligible_for_work,
            "the omitted work flag inherits the built-in's false"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_proven_acp_adapters_are_admitted_in_the_builtin_roster() {
        // claude: DES-INPUT-GOV-001 §3. opencode: DES-INPUT-GOV-006 / oq-opencode-acp-002 —
        // admitted via the harness-provisioned `acp_governance_env` forcing function, not the
        // registry's unconfigured invocation OQ-OPENCODE-ACP-001 found ungoverned. pi (core#563):
        // admitted via the pi-governance gate the `WICKED_PI_GOVERNANCE` forcing function loads,
        // backed by the engine's bypass detector.
        for cli in builtin() {
            let admitted = cli.acp.as_ref().is_some_and(|acp| acp.acp_input_governance);
            assert_eq!(
                admitted,
                cli.key == "claude" || cli.key == "opencode" || cli.key == "pi",
                "only claude, opencode and pi's gated adapters have passed ACP input-governance proof"
            );
        }
    }

    #[test]
    fn every_builtin_seat_has_its_governance_class() {
        // IG1-core-1: the class table. claude/opencode — and pi through its gate (core#563) — are
        // admitted to ACP input governance; every other built-in has no per-call permission
        // adapter and sits on the OS-sandbox floor (codex through its own
        // `--sandbox workspace-write`).
        use crate::types::{governance_class, GovernanceClass};
        let want = [
            ("claude", GovernanceClass::AcpInputGovernance),
            ("opencode", GovernanceClass::AcpInputGovernance),
            ("codex", GovernanceClass::OsSandboxFloor),
            ("pi", GovernanceClass::AcpInputGovernance),
            ("copilot", GovernanceClass::OsSandboxFloor),
            ("agy", GovernanceClass::OsSandboxFloor),
        ];
        let clis = builtin();
        for (key, class) in want {
            let cli = clis.iter().find(|c| c.key == key).expect(key);
            assert_eq!(governance_class(cli), class, "{key}");
        }
        assert_eq!(GovernanceClass::OsSandboxFloor.as_wire(), "os_sandbox");
        assert_eq!(
            GovernanceClass::AcpInputGovernance.as_wire(),
            "acp_input_governance"
        );
        assert_eq!(GovernanceClass::None.as_wire(), "none");
    }

    #[test]
    fn codex_is_on_the_floor_only_while_its_own_sandbox_is_bounded() {
        use crate::types::{governance_class, GovernanceClass};
        let base = builtin().into_iter().find(|c| c.key == "codex").unwrap();
        let with = |flags: &[&str]| {
            let mut c = base.clone();
            c.trust_flags = flags.iter().map(|f| f.to_string()).collect();
            governance_class(&c)
        };
        assert_eq!(
            with(&["--sandbox", "workspace-write"]),
            GovernanceClass::OsSandboxFloor
        );
        assert_eq!(
            with(&["--sandbox", "read-only"]),
            GovernanceClass::OsSandboxFloor
        );
        assert_eq!(
            with(&["--sandbox=workspace-write"]),
            GovernanceClass::OsSandboxFloor
        );
        assert_eq!(with(&[]), GovernanceClass::None, "no recorded sandbox mode");
        assert_eq!(
            with(&["--dangerously-bypass-approvals-and-sandbox"]),
            GovernanceClass::None
        );
        assert_eq!(
            with(&[
                "--sandbox",
                "workspace-write",
                "--dangerously-bypass-approvals-and-sandbox"
            ]),
            GovernanceClass::None,
            "the bypass flag wins over a bounded mode"
        );
        assert_eq!(
            with(&["--sandbox", "danger-full-access"]),
            GovernanceClass::None
        );
    }

    #[test]
    fn a_toml_seat_with_governance_floor_false_has_no_class_and_omission_is_the_floor() {
        use crate::types::{governance_class, GovernanceClass};
        let dir = std::env::temp_dir().join(format!(
            "wc-gov-floor-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("clis.toml");
        std::fs::write(
            &path,
            r#"
[[cli]]
key = "refuser"
display_name = "Refuser"
binary = "refuser"
headless_invocation = "refuser {PROMPT}"

[cli.acp]
binary = "refuser-acp"
governance_floor = false

[[cli]]
key = "floor"
display_name = "Floor"
binary = "floor"
headless_invocation = "floor {PROMPT}"

[cli.acp]
binary = "floor-acp"

[[cli]]
key = "bare"
display_name = "Bare"
binary = "bare"
headless_invocation = "bare {PROMPT}"

[[cli]]
key = "pi"
display_name = "pi (override)"
binary = "pi"
headless_invocation = "pi -p {PROMPT}"

[cli.acp]
binary = "pi-acp"
acp_input_governance = false
governance_floor = false
"#,
        )
        .unwrap();
        let clis = load(Some(&path)).unwrap();
        let class = |k: &str| governance_class(clis.iter().find(|c| c.key == k).unwrap());
        assert_eq!(class("refuser"), GovernanceClass::None);
        assert_eq!(
            clis.iter()
                .find(|c| c.key == "refuser")
                .and_then(|c| c.acp.as_ref())
                .and_then(|a| a.governance_floor),
            Some(false)
        );
        assert_eq!(class("floor"), GovernanceClass::OsSandboxFloor);
        assert_eq!(class("bare"), GovernanceClass::OsSandboxFloor);
        assert_eq!(
            class("pi"),
            GovernanceClass::None,
            "an override opts pi out"
        );
        // The opt-out rides the wire only when set.
        let floor = clis.iter().find(|c| c.key == "floor").unwrap();
        let v = serde_json::to_value(floor).unwrap();
        assert!(v["acp"].get("governance_floor").is_none(), "{v}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn os_write_sandbox_rollout_is_default_off_for_every_builtin_seat() {
        assert!(builtin()
            .into_iter()
            .all(|cli| { cli.acp.as_ref().is_none_or(|acp| !acp.os_sandbox) }));
    }

    #[test]
    fn opencode_admission_carries_its_governance_env_and_version_pin() {
        // Admission without the forcing-function env (or without the version pin that keeps an
        // auto-updating build from silently invalidating the proof) would be a bare, unverified
        // `acp_input_governance: true` — exactly the gap DES-INPUT-GOV-006 closes.
        let opencode = builtin()
            .into_iter()
            .find(|cli| cli.key == "opencode")
            .and_then(|cli| cli.acp)
            .expect("opencode must ship an ACP config");
        assert!(opencode.acp_input_governance);
        let (env_key, env_val) = opencode
            .acp_governance_env
            .as_ref()
            .expect("admitted opencode must carry its forcing-function env var");
        assert_eq!(env_key, "OPENCODE_CONFIG_CONTENT");
        assert!(env_val.contains("\"read\":\"ask\""));
        // F-W1-002 / BC-75: the seat's own harness denies `task` — a subagent session's asks never
        // reach an ACP client (anomalyco/opencode#48232), so the subagent must never spawn under
        // ACP. The three governed tools still ASK.
        let doc: serde_json::Value =
            serde_json::from_str(env_val).expect("governance content is a JSON object");
        assert_eq!(doc["permission"]["task"], "deny", "{env_val}");
        for tool in ["read", "edit", "bash"] {
            assert_eq!(doc["permission"][tool], "ask", "{tool}: {env_val}");
        }
        assert!(env_val.contains("\"edit\":\"ask\""));
        assert!(env_val.contains("\"bash\":\"ask\""));
        // core#911: opencode 2.x Code Mode (`execute`) never asks, so it is denied (which also
        // hides it), and every rule is restated on the governed agent, whose own rules are
        // evaluated after every document's top-level ones.
        assert_eq!(doc["permission"]["execute"], "deny", "{env_val}");
        assert_eq!(
            doc["agent"]["build"]["permission"], doc["permission"],
            "every governance rule is restated on agent.build: {env_val}"
        );
        // core#2204: the governance document is byte-for-byte the core#911 one; the local model
        // providers ride the brokered `opencode.json`, never this document.
        assert_eq!(
            env_val,
            r#"{"$schema":"https://opencode.ai/config.json","permission":{"read":"ask","edit":"ask","bash":"ask","task":"deny","execute":"deny"},"agent":{"build":{"permission":{"read":"ask","edit":"ask","bash":"ask","task":"deny","execute":"deny"}}}}"#
        );
        assert_eq!(
            opencode.verified_version.as_deref(),
            Some("opencode v2.0.25"),
            "admission is pinned to the exact `--version` first line the core#911 re-proof ran \
             against, not a range"
        );
    }

    #[test]
    fn acp_admission_inherits_only_for_an_omitted_same_binary_override() {
        let dir = std::env::temp_dir().join(format!(
            "wc-acp-admission-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("clis.toml");

        let write_override = |binary: &str, flag: Option<bool>| {
            let flag = flag
                .map(|value| format!("acp_input_governance = {value}"))
                .unwrap_or_default();
            std::fs::write(
                &path,
                format!(
                    r#"
[[cli]]
key = "claude"
display_name = "Claude (override)"
binary = "claude"
headless_invocation = "claude -p \"{{PROMPT}}\""

[cli.acp]
binary = "{binary}"
{flag}
"#
                ),
            )
            .unwrap();
        };

        let builtin_binary = builtin()
            .into_iter()
            .find(|cli| cli.key == "claude")
            .and_then(|cli| cli.acp)
            .expect("Claude must ship an ACP config")
            .binary;

        write_override(&builtin_binary, None);
        let merged = load(Some(&path)).unwrap();
        assert!(merged
            .iter()
            .find(|cli| cli.key == "claude")
            .and_then(|cli| cli.acp.as_ref())
            .is_some_and(|acp| acp.acp_input_governance));

        write_override(&builtin_binary, Some(false));
        let merged = load(Some(&path)).unwrap();
        assert!(!merged
            .iter()
            .find(|cli| cli.key == "claude")
            .and_then(|cli| cli.acp.as_ref())
            .is_some_and(|acp| acp.acp_input_governance));

        write_override("deliberately-admitted-acp", Some(true));
        let merged = load(Some(&path)).unwrap();
        assert!(merged
            .iter()
            .find(|cli| cli.key == "claude")
            .and_then(|cli| cli.acp.as_ref())
            .is_some_and(|acp| acp.acp_input_governance));

        write_override("unproven-acp", None);
        let merged = load(Some(&path)).unwrap();
        assert!(!merged
            .iter()
            .find(|cli| cli.key == "claude")
            .and_then(|cli| cli.acp.as_ref())
            .is_some_and(|acp| acp.acp_input_governance));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_merges_user_toml_entry() {
        // Write a user TOML with one extra record and one built-in override.
        let dir = std::env::temp_dir().join(format!("wc-registry-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("clis.toml");
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(
            br#"
[[cli]]
key = "myllm"
display_name = "My Local LLM"
binary = "myllm"
headless_invocation = "myllm \"{PROMPT}\""

[[cli]]
key = "claude"
display_name = "Claude (overridden)"
binary = "claude"
headless_invocation = "claude -p \"{PROMPT}\""
enabled_for_council = false
"#,
        )
        .unwrap();

        let merged = load(Some(&path)).expect("load must succeed");
        let keys: Vec<&str> = merged.iter().map(|c| c.key.as_str()).collect();
        // Built-in is still present, plus the new user record.
        assert!(keys.contains(&"agy"));
        assert!(keys.contains(&"myllm"), "user record must be merged in");

        // The user record defaults to ConfirmOnProbe.
        let myllm = merged.iter().find(|c| c.key == "myllm").unwrap();
        assert_eq!(myllm.confidence, Confidence::ConfirmOnProbe);

        // The collision override took effect (user wins).
        let claude = merged.iter().find(|c| c.key == "claude").unwrap();
        assert_eq!(claude.display_name, "Claude (overridden)");
        assert!(!claude.enabled_for_council);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn metadata_override_of_a_disabled_builtin_stays_disabled() {
        // A user TOML that tweaks agy metadata but OMITS enabled_for_council must not
        // silently re-seat it (the From default is `true`); re-enabling is explicit.
        let dir = std::env::temp_dir().join(format!("wc-registry-agy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("clis.toml");
        std::fs::write(
            &path,
            r#"
[[cli]]
key = "agy"
display_name = "Antigravity (renamed)"
binary = "agy"
headless_invocation = "agy -p \"{PROMPT}\""
"#,
        )
        .unwrap();
        let merged = load(Some(&path)).expect("load must succeed");
        let agy = merged.iter().find(|c| c.key == "agy").unwrap();
        assert_eq!(agy.display_name, "Antigravity (renamed)");
        assert!(
            !agy.enabled_for_council,
            "an omitted enabled_for_council must inherit the built-in's disabled state"
        );

        // An EXPLICIT re-enable still wins.
        std::fs::write(
            &path,
            r#"
[[cli]]
key = "agy"
display_name = "Antigravity"
binary = "agy"
headless_invocation = "agy -p \"{PROMPT}\""
enabled_for_council = true
"#,
        )
        .unwrap();
        let merged = load(Some(&path)).expect("load must succeed");
        let agy = merged.iter().find(|c| c.key == "agy").unwrap();
        assert!(
            agy.enabled_for_council,
            "an explicit true must re-seat the CLI"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn override_omitting_trust_flags_inherits_the_builtin_posture() {
        // crew#419: a hand-edited override of `codex` (a built-in that carries a bounded
        // `--sandbox workspace-write` posture) that OMITS trust_flags must not silently run under
        // codex's default read-only sandbox — it inherits the built-in's. An explicit `[]` stays
        // untrusted. Asserted against `builtin()` codex's actual flags, so it holds whatever the
        // built-in posture is.
        let dir = std::env::temp_dir().join(format!(
            "wc-trust-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("clis.toml");
        let mut f = std::fs::File::create(&path).unwrap();
        write!(
            f,
            r#"
[[cli]]
key = "codex"
display_name = "Codex (override, trust omitted)"
binary = "codex"
headless_invocation = "codex exec {{PROMPT}}"

[[cli]]
key = "claude"
display_name = "Claude (override, trust explicitly empty)"
binary = "claude"
headless_invocation = "claude -p {{PROMPT}}"
trust_flags = []
"#,
        )
        .unwrap();

        let merged = load(Some(&path)).expect("load must succeed");
        // Assert INHERITANCE against the built-in's actual posture, not a hard-coded string —
        // the point is that the override adopts whatever the built-in codex carries.
        let builtin_codex_trust = builtin()
            .into_iter()
            .find(|c| c.key == "codex")
            .expect("built-in codex seat")
            .trust_flags;
        assert!(
            !builtin_codex_trust.is_empty(),
            "precondition: the built-in codex seat must carry trust_flags for this test to mean anything"
        );
        let codex = merged.iter().find(|c| c.key == "codex").unwrap();
        assert_eq!(
            codex.trust_flags, builtin_codex_trust,
            "an override that OMITS trust_flags inherits the built-in's posture"
        );
        assert_eq!(codex.display_name, "Codex (override, trust omitted)");
        let claude = merged.iter().find(|c| c.key == "claude").unwrap();
        assert!(
            claude.trust_flags.is_empty(),
            "an explicit `trust_flags = []` stays deliberately untrusted"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_returns_builtins() {
        let merged = load(Some(Path::new("/nonexistent/path/clis.toml"))).unwrap();
        assert_eq!(merged.len(), builtin().len());
    }

    /// A user record can carry a `[cli.acp]` table, and an override WITHOUT one strips
    /// the built-in's ACP config (wholesale replacement — the documented semantic).
    #[test]
    fn load_merges_user_toml_acp_config() {
        let dir = std::env::temp_dir().join(format!("wc-registry-acp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("clis.toml");
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(
            br#"
[[cli]]
key = "claude"
display_name = "Claude (overridden)"
binary = "claude"
headless_invocation = "claude -p \"{PROMPT}\""

[cli.acp]
binary = "my-claude-acp"
start_args = ["--flag"]
transport = "stdio"
auth_method = "gateway"

[[cli]]
key = "codex"
display_name = "Codex (overridden, no acp)"
binary = "codex"
headless_invocation = "codex exec \"{PROMPT}\""
"#,
        )
        .unwrap();

        let merged = load(Some(&path)).expect("load must succeed");

        // The [cli.acp] table parses and rides the override.
        let claude = merged.iter().find(|c| c.key == "claude").unwrap();
        let acp = claude.acp.as_ref().expect("overlay acp must survive merge");
        assert_eq!(acp.binary, "my-claude-acp");
        assert_eq!(acp.start_args, vec!["--flag".to_string()]);
        assert_eq!(acp.transport, AcpTransport::Stdio);
        // FINDING-015: an operator can pin the `authenticate` methodId per ACP server.
        assert_eq!(acp.auth_method.as_deref(), Some("gateway"));
        // …and the built-ins ship WITHOUT one — the default is the agent's own first
        // advertised method, not a hardcoded guess about someone else's auth surface.
        assert!(builtin()
            .iter()
            .filter_map(|c| c.acp.as_ref())
            .all(|a| a.auth_method.is_none()));

        // An override without [cli.acp] replaces the built-in wholesale — ACP stripped.
        let codex = merged.iter().find(|c| c.key == "codex").unwrap();
        assert!(
            codex.acp.is_none(),
            "override without [cli.acp] strips the built-in ACP config"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod opt_in_tests {
    use super::*;

    /// (operator ruling 2026-10-11) opencode — every instance — is opt-in; nothing else is.
    #[test]
    fn opencode_is_the_one_opt_in_seat() {
        assert!(is_opt_in("opencode"));
        assert!(is_opt_in("opencode#2"));
        for k in ["claude", "codex", "pi", "copilot", "claude-eval"] {
            assert!(!is_opt_in(k), "{k}");
        }
    }
}
