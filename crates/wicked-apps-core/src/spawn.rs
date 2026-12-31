//! The one place a child process's inherited environment is decided.
//!
//! # Why this exists
//!
//! FINDING-067: a governed worker ran `wicked-estate index .` and deleted all 833 nodes of the
//! platform's operational state. The worker needed no `--db` argument — it inherited
//! `WICKED_ESTATE_DB` from the launcher, and every estate binary resolves `--db` ELSE that variable.
//!
//! The fix landed at the two launch paths that were known to matter (the wrapped worker and the ACP
//! worker). Enumerating `Command::new` afterwards found **three more** agent-facing spawn sites that
//! inherited the same environment and had never been considered: council seats
//! (`wicked-council::dispatch`), workflow tool phases (`actor::run_tool_cmd`, which runs an arbitrary
//! argv straight out of a `WorkflowDef`), and source recon (`sources::run_cli`).
//!
//! That is the actual defect. Not "the worker path leaked a variable" — *"hardening is applied at
//! call sites, so it covers exactly the paths someone remembered."* Every new spawn site starts
//! un-hardened and stays that way until an incident finds it.
//!
//! # The rule
//!
//! **Every `Command::new` in this workspace is followed by [`HardenedCommand::hardened`].** No
//! allowlist, no exceptions, not even for `git`.
//!
//! The exception-free form is deliberate. An allowlist ("git is harmless") is a standing invitation
//! to argue a new site onto it, and the argument is always locally reasonable — the incident above
//! happened because passing the operational store to the worker's MCP was locally reasonable too. A
//! rule with no exceptions is one a test can enforce mechanically, and mechanical enforcement is the
//! only kind that survives someone adding a spawn site at 2am. Stripping six variables from a `git`
//! invocation costs nothing.
//!
//! [`enforced_by_test`] is the enforcement: it fails the build when a new spawn site appears without
//! the call.
//!
//! # Ordering
//!
//! `hardened()` clears; it does not decide policy. A path that legitimately needs to hand a child one
//! of these variables sets it **after**:
//!
//! ```ignore
//! let mut cmd = Command::new(exe);
//! cmd.hardened();                                  // start from a known-clean slate
//! cmd.env(GATE_DB_ENV, &gov.db_path);              // then pass exactly what this path intends
//! ```
//!
//! Inverting that order silently restores whatever the parent happened to export, which is the
//! condition this module exists to remove. A boundary that depends on the daemon's environment is not
//! a boundary.

use std::process::Command;

/// Variables the engine uses to talk to *itself* — none of which any child may inherit by accident.
///
/// Membership test: would a process that reads this variable, having inherited rather than been
/// handed it, act on state belonging to the engine instead of state belonging to its own job? If yes,
/// it belongs here. That covers both stores and the gate-hook's argument channel — the hook is a
/// *grandchild* of the worker CLI, so the only way to reach it is through the worker's environment,
/// which means every tool the worker spawns sees those variables too.
///
/// Spelled as literals rather than imported from `wicked-core::gate_hook`, because this crate is
/// *below* that one in the dependency graph — council depends on this crate and cannot see the root.
/// The duplication is pinned by [`enforced_by_test`]'s sibling assertion in the root crate, which
/// compares these strings against the consts. Two spellings with a test between them; not two
/// spellings and a comment asking for discipline.
pub const ENGINE_INTERNAL_ENV: &[&str] = &[
    // The operational store, and the variable that caused FINDING-067.
    "WICKED_ESTATE_DB",
    // The team audit store the daemon's shipper appends to (crew#2155): carries the database credential.
    "WICKED_AUDIT_TEAM_DB",
    // The team QE store the settled ledgers land on (crew#2155): carries the database credential.
    "WICKED_QE_TEAM_DB",
    // The gate hook's store. Only the hook subprocess may resolve this; a worker's own tools seeing
    // it is the same leak wearing a different name.
    "WICKED_GATE_DB",
    // The append-only decisions log. A child that inherits this can forge gate decisions.
    "WICKED_DECISIONS_PATH",
    // The hook's argument channel. Inherited, these silently re-scope another unit's governance onto
    // whatever the child does.
    "WICKED_GATE_SCOPE",
    "WICKED_GATE_PHASE",
    "WICKED_GATE_PHASE_ID",
    "WICKED_GATE_CATALOG",
    // The unit's filesystem boundary. Inherited at an unrelated spawn site these silently re-scope
    // one unit's worktree onto another child, and a child that can merely OBSERVE them learns
    // exactly where the fence is. The launcher sets them deliberately on the governed child.
    "WICKED_WRITE_ROOTS",
    "WICKED_READ_ROOTS",
    // The exact repo-graph dir inside WICKED_WRITE_ROOTS, which the hook's write-root witness
    // skips. Inherited elsewhere it would blind that witness to a root of the same spelling.
    "WICKED_GRAPH_WRITE_DIR",
    // The unit's PHASE SCOPE (core#296) — the flag that refuses a pre-build phase's write to a
    // non-documentation path. Inherited at an unrelated spawn site it would scope a phase that is
    // supposed to write code away from writing it, which is the INVERSE failure and a louder one.
    "WICKED_PRE_BUILD_SCOPE",
    // The unit's TESTS-ONLY scope. Inherited elsewhere it would scope an unrelated child
    // away from writing production code, the same inverse failure as the pre-build scope.
    "WICKED_TESTS_ONLY_SCOPE",
    // The garden generation a seat's `wicked-garden` launcher resolves (core#588). The launcher sets
    // it per spawn from the run's PINNED snapshot, and only when it delivers one. Inherited instead,
    // it is the daemon's own value, typically the operator's live checkout exported by the Claude
    // Code garden plugin, so a seat nothing was delivered to would run unpinned skills.
    "WICKED_GARDEN_ROOT",
    // (DES-QE-EVERY-SEAT) The isolated QE reviewer's nonce: the engine stamps it on the ONE child
    // it starts for a QE review, and garden reads it as "this session was started for the review
    // alone". Inherited by any other child, it would license an inline (self-graded) review.
    "WICKED_QE_REVIEW_SESSION",
    // (J6 C1b) The scope file of a `domain-run` step: the engine hands it to that one armed step,
    // from the run's checked scope. Inherited instead, a step whose scope could not be handed
    // would read the daemon's value, another run's scope, instead of refusing.
    "WICKED_DOMAIN_SCOPE",
    // (core#2172) The daemon's team store: in team mode a `postgres://` URL that carries the shared
    // database's password. No child needs the daemon's own URL; a child that must open a team graph
    // is handed what it needs deliberately, after `hardened()`. Inherited, it puts the team database
    // credential in every seat's environment, and garden's estate shim reads it as the seat's graph.
    "WICKED_STORE_URL",
    // (core#2172) Crew's auth profile (`team` forces auth on). It selects no store for any child
    // (D-6), yet estate builds that still read it pick `WICKED_STORE_URL` over the graph the engine
    // pinned, and wicked-ledger / wicked-vault refuse to run under `team`.
    "WICKED_RUNTIME",
    // (core#2173) The team store's password, which the engine sets on the one child handed a team
    // graph (`crate::team_child_env`). Any other child, a seat above all, never holds it: not the
    // daemon's own value, and not one the engine set for another child.
    "PGPASSWORD",
];

/// (core#2174) The memory, knowledge and xedge store pins garden's `mem` backend reads on a seat.
/// A local (SQLite) pin reaches a host seat by plain inheritance, on purpose. A POSTGRES pin names
/// the shared team database, so it reaches every child CREDENTIAL-FREE ([`crate::without_password`]):
/// the child authenticates from the host user's `.pgpass` or fails visibly at authentication, and
/// never falls back to `WICKED_HOME`'s local stores (coord ruling). The daemon's own `PGPASSWORD`
/// never reaches it ([`ENGINE_INTERNAL_ENV`]); only a child the engine hands a team graph gets the
/// password. A governed seat reads those stores through crew's estate relay
/// (`execute_wrapped::arm_worker_estate_relay`), and one with no relay is not launched. A
/// container seat gets none of the three: its estate channel is crew's relay (`k8s::seat`).
pub const DOMAIN_STORE_PIN_ENV: &[&str] =
    &["WICKED_MEMORY_DB", "WICKED_KNOWLEDGE_DB", "WICKED_XEDGE_DB"];

/// (core#2174) What a child gets for one domain-store pin `value` ([`DOMAIN_STORE_PIN_ENV`]):
/// `Some(Some(pin))` for a Postgres pin, without its password; `Some(None)` (remove it) for a
/// Postgres pin that is not UTF-8, which cannot be cleaned and which no opener reads; `None` for a
/// local pin, which the child keeps as it is.
pub fn domain_pin_for_child(value: &std::ffi::OsStr) -> Option<Option<String>> {
    match value.to_str() {
        Some(pin) if crate::is_pg_spec(pin) => Some(Some(crate::without_password(pin.trim()))),
        Some(_) => None,
        None if crate::is_pg_spec(&value.to_string_lossy()) => Some(None),
        None => None,
    }
}

/// (core#2174) This process's domain-store pins as a child must get them
/// ([`domain_pin_for_child`]): a child built outside [`HardenedCommand::hardened`] (a PTY's
/// `CommandBuilder`, an `env_clear`ed minimal environment) applies these itself.
pub fn domain_pins_for_child() -> Vec<(&'static str, Option<String>)> {
    DOMAIN_STORE_PIN_ENV
        .iter()
        .filter_map(|key| {
            let pin = domain_pin_for_child(&std::env::var_os(key)?)?;
            Some((*key, pin))
        })
        .collect()
}

/// (core#2174) Whether this process pins a memory, knowledge or xedge store on Postgres
/// ([`DOMAIN_STORE_PIN_ENV`]): the pins [`HardenedCommand::hardened`] hands every child without
/// their password.
pub fn domain_pins_on_postgres() -> bool {
    DOMAIN_STORE_PIN_ENV
        .iter()
        .any(|key| std::env::var(key).is_ok_and(|v| crate::is_pg_spec(&v)))
}

/// The env var the engine's ACP spawn path resolves the persistent worker config home from
/// (`wicked-core`'s `worker_config_home`): unset ⇒ `<home>/.wicked-worker`, set ⇒ that base.
/// Owned HERE (below the root in the dependency graph) so the root's runtime resolution and the
/// shared test-support arming below spell the variable once.
pub const WORKER_HOME_ENV: &str = "WICKED_WORKER_HOME";

/// The env var claude's CLI and Agent SDK resolve their per-user configuration directory from —
/// user-scope settings, hooks, plugins, memory, and the LOGIN. It decides WHOSE configuration a
/// claude process runs under, and therefore whether it is signed in at all. The ACP bridge hands
/// its own environment to the SDK it drives (`CLAUDE_CONFIG_DIR = process.env.CLAUDE_CONFIG_DIR ??
/// homedir()`), and the headless CLI reads the same variable, so this ONE carrier reaches every
/// claude seat the engine spawns — the worker (`wicked-core::acp_runner`) and the council ballot
/// (`wicked-council::dispatch`) alike. Owned here, below both in the dependency graph, so they
/// spell it once.
pub const CLAUDE_CONFIG_DIR_ENV: &str = "CLAUDE_CONFIG_DIR";

/// Set to any value to let workers AND council seats run under the operator's own CLI
/// configuration again.
///
/// The escape hatch for the one legitimate case: an operator deliberately testing their own hooks
/// or skills through a run. It is opt-IN because the safe default has to be the one you get by not
/// knowing this exists. ONE hatch for every seat spawn — the wrapped worker's argv isolation, the
/// ACP worker's config-dir override and the council ballot's config-dir override all read it here —
/// because two opt-outs for one boundary is how one of them silently stops working.
pub const INHERIT_OPERATOR_CONFIG_ENV: &str = "WICKED_WORKER_INHERIT_OPERATOR_CONFIG";

/// Has the operator pulled the [`INHERIT_OPERATOR_CONFIG_ENV`] escape hatch?
pub fn inherits_operator_config() -> bool {
    std::env::var_os(INHERIT_OPERATOR_CONFIG_ENV).is_some()
}

/// The BASE of the engine-owned worker home: [`WORKER_HOME_ENV`] when set, else
/// `<HOME | USERPROFILE>/.wicked-worker`. ALWAYS an absolute path: an empty or relative override
/// (or home directory) is a configuration error and is REFUSED — the three consumers (the ACP
/// worker spawn, the council ballot spawn, the roster's sign-in command) would each resolve a
/// relative dir against a different working directory and silently disagree on which directory
/// "the worker home" is (codex review, PR#413). Deliberately NOT canonicalized: the home may not
/// exist yet on a fresh install (the ACP spawn creates it), and following symlinks is exactly what
/// [`refuse_symlinked_home`] forbids.
///
/// Reads the process environment; [`worker_home_base_from`] is the pure core for callers (and
/// tests) that already hold the values.
pub fn worker_home_base() -> anyhow::Result<std::path::PathBuf> {
    worker_home_base_from(
        std::env::var_os(WORKER_HOME_ENV),
        std::env::var_os("HOME"),
        std::env::var_os("USERPROFILE"),
    )
}

/// [`worker_home_base`] over explicit values: `override_base` is [`WORKER_HOME_ENV`]'s value,
/// `home`/`userprofile` the two spellings of the home directory. The platform's NATIVE spelling
/// is consulted first — `USERPROFILE` on Windows (always `C:\Users\<u>`; a Windows host's `HOME`,
/// when set at all, is frequently a Git-Bash/MSYS `/c/Users/<u>` that is not absolute in the
/// Windows sense), `HOME` everywhere else — with the other as the fallback. Same order Rust's own
/// `home_dir` uses.
pub fn worker_home_base_from(
    override_base: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
    userprofile: Option<std::ffi::OsString>,
) -> anyhow::Result<std::path::PathBuf> {
    if let Some(base) = override_base {
        return absolute_or_refuse(std::path::PathBuf::from(base), WORKER_HOME_ENV);
    }
    let (primary, secondary) = if cfg!(windows) {
        (("USERPROFILE", userprofile), ("HOME", home))
    } else {
        (("HOME", home), ("USERPROFILE", userprofile))
    };
    let (source, home) = match (primary, secondary) {
        ((name, Some(v)), _) | ((_, None), (name, Some(v))) => (name, v),
        ((_, None), (_, None)) => anyhow::bail!("neither HOME nor USERPROFILE is set"),
    };
    Ok(absolute_or_refuse(std::path::PathBuf::from(home), source)?.join(".wicked-worker"))
}

/// The worker home must be spelled absolutely AND normally by whichever variable supplied it: no
/// `.` or `..` segments (codex r2, PR#413 — `..` re-aims the resolved dir outside the declared base
/// while still reading as absolute). Not `fs::canonicalize`d: that FOLLOWS links, which is exactly
/// what [`refuse_symlinked_home`] exists to refuse, and the home may not exist yet.
fn absolute_or_refuse(
    path: std::path::PathBuf,
    source: &str,
) -> anyhow::Result<std::path::PathBuf> {
    if path.as_os_str().is_empty() {
        anyhow::bail!("{source} is set but empty; the worker home must be an absolute path");
    }
    if !path.is_absolute() {
        anyhow::bail!(
            "{source}={} is a relative path; the worker home must be absolute (ACP workers, council \
             ballots and the sign-in command would each resolve it against a different working \
             directory)",
            path.display()
        );
    }
    refuse_dot_segments(&path, source)?;
    Ok(path)
}

/// Refuse a path spelled with a `.` or `..` SEGMENT — judged on the literal spelling:
/// `Path::components()` silently normalizes `.` away, and a `..` that survives it would be resolved
/// by the kernel at every consumer independently, re-aiming the directory outside whatever base the
/// spelling appeared to sit under. The one rule the worker home, the seat roots and (core#410
/// hardening) a chat scope's cwd, read roots and graph all apply before any containment check; the
/// message names `source` (the requirement's owner: `WICKED_WORKER_HOME`, `read root`, …), never a
/// fixed role (Copilot, #435).
pub fn refuse_dot_segments(path: &std::path::Path, source: &str) -> anyhow::Result<()> {
    let spelled = path.as_os_str().to_string_lossy();
    if spelled
        .split(['/', '\\'])
        .any(|segment| segment == "." || segment == "..")
    {
        anyhow::bail!(
            "{source}={} contains a `.` or `..` segment; spell it as a plain absolute path (a `..` \
             re-aims the resolved directory outside the declared base)",
            path.display()
        );
    }
    Ok(())
}

/// Refuse a worker config home reached through a PLANTED symlink at ANY component — judged on
/// `symlink_metadata` (never a following stat), walking from the filesystem root of the declared
/// path down to the leaf (codex r2, PR#413: checking only the leaf and its parent let an
/// intermediate link re-aim `CLAUDE_CONFIG_DIR` and the ACP sanitization outside the declared
/// target). A link planted at any component re-aims every write the CLI makes there AND every
/// credential it reads: `<worker home>/claude -> ~/.claude` would hand a seat the OPERATOR's
/// login. ONE check for every consumer — applied by [`worker_claude_config_dir`] itself, and again
/// by the ACP spawn's `ensure_worker_config_home` after it creates the home.
///
/// "Planted" means writable by the user this engine runs as. A symlink component owned by root
/// (unix uid 0 — macOS's `/var -> /private/var` and `/tmp -> /private/tmp`, an NFS automount's
/// `/home/<u>`) is system-managed and cannot be planted by a same-uid attacker; it is followed.
/// Every other symlink component is refused by name. On non-unix hosts (no owner uid to judge)
/// every symlink component is refused. A missing component ends the walk — nothing below it exists
/// yet; the ACP spawn creates the home on first start.
pub fn refuse_symlinked_home(dir: &std::path::Path) -> anyhow::Result<()> {
    let mut probe = std::path::PathBuf::new();
    for component in dir.components() {
        probe.push(component.as_os_str());
        // A bare Windows drive prefix (`C:`) is not a filesystem entry — it is stat'ed together
        // with the root separator on the next component (`C:\`).
        if matches!(component, std::path::Component::Prefix(_)) {
            continue;
        }
        match std::fs::symlink_metadata(&probe) {
            Ok(m) if m.file_type().is_symlink() => {
                if symlink_is_planted(&m) {
                    anyhow::bail!(
                        "refusing worker config home {}: {} is a symlink",
                        dir.display(),
                        probe.display()
                    );
                }
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => {
                anyhow::bail!(
                    "refusing worker config home {}: cannot stat {} ({e})",
                    dir.display(),
                    probe.display()
                );
            }
        }
    }
    Ok(())
}

/// Whether a symlink with these (non-following) metadata could have been planted by the user this
/// engine runs as: on unix, any owner but root; elsewhere, always.
fn symlink_is_planted(meta: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.uid() != 0
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        true
    }
}

/// The claude seat's configuration directory — `<worker home base>/claude` — the ONE answer to
/// "which configuration, and so whose login, does a claude process the engine spawns run under".
///
/// Persistent and engine-owned (crew#267 option 3): the operator signs THIS directory in once
/// (their own browser OAuth; the engine never reads, copies or holds credentials) and every
/// claude spawn stays logged in. Three consumers, one resolver:
///
///  - the ACP worker spawn (`wicked-core::acp_runner`), which also creates and re-sanitizes the
///    directory on every start;
///  - the council ballot spawn (`wicked-council::dispatch`), which sets it on every CLAUDE seat
///    (F-030: it used to inherit the daemon's `CLAUDE_CONFIG_DIR` — on a fresh install the
///    never-signed-in dir garden is registered in — so every claude ballot exited 1 "Not logged
///    in" and the seat was benched on every council while the worker path, resolving the worker
///    home, ran fine);
///  - the roster's claude `login_invocation` (`wicked-council::types::default_login_invocation`),
///    so the command the studio shows an operator signs in EXACTLY the directory the seats run
///    under (F-013: it used to hard-code `$HOME/.wicked-worker/claude`, wrong under
///    [`WORKER_HOME_ENV`]).
///
/// The ONE validated form every consumer uses (codex r2, PR#413): absolute and normally spelled
/// (see [`worker_home_base`]) AND no-follow checked at every component ([`refuse_symlinked_home`])
/// — so the ACP spawn, the ballot spawn, the wrapped worker and the sign-in command all name, and
/// run under, the same directory. Creating the directory (private, re-sanitized) stays with the ACP
/// spawn path; a ballot on a not-yet-created home simply runs a CLI that is not signed in there,
/// which is then reported as such.
pub fn worker_claude_config_dir() -> anyhow::Result<std::path::PathBuf> {
    let dir = worker_home_base()?.join("claude");
    refuse_symlinked_home(&dir)?;
    Ok(dir)
}

/// The [`CLAUDE_CONFIG_DIR_ENV`] value a CLAUDE seat spawn sets, after `hardened()`: `None` under
/// the operator's explicit [`INHERIT_OPERATOR_CONFIG_ENV`] hatch (inherit — the operator's own
/// configuration IS the intent), else the validated [`worker_claude_config_dir`]. An `Err` is the
/// resolver failing (no home directory, a relative or `..` override, a planted link at any
/// component); callers fail CLOSED on it — a seat that proceeded would run under the daemon's
/// inherited configuration, or under whatever directory a link points at, which are the exact leaks
/// this exists to remove. Carrier-agnostic: [`claude_config_for_carrier`] is the seat-aware form
/// spawns use.
pub fn seat_claude_config_dir() -> Option<anyhow::Result<std::path::PathBuf>> {
    if inherits_operator_config() {
        return None;
    }
    Some(worker_claude_config_dir())
}

/// (core#1881, core#1996) Claude Code's switch that turns its auto-memory off, reads and writes
/// alike: a stand-in claude runs with it, on the unit path and on the ballot path.
pub const CLAUDE_DISABLE_AUTO_MEMORY_ENV: &str = "CLAUDE_CODE_DISABLE_AUTO_MEMORY";

/// Whether `bin` names claude: judged on the file STEM so `claude`, `/usr/local/bin/claude`,
/// `claude.exe` and `claude.cmd` all resolve, and `claude-code-wrapper` does not. THE carrier test
/// every path applies — the wrapped runner to its template's first token
/// (`wicked-core::execute_wrapped::binary_is_claude` delegates here), the ACP runner to the seat
/// record's `binary`, the council ballot to the program it is about to exec. Known boundary (M7):
/// a claude-compatible binary under another name is not recognised.
///
/// The comparison follows the OS's own executable lookup (codex r3, PR#413): case-INSENSITIVE on
/// Windows, where `CLAUDE.EXE` and `Claude.cmd` launch the same program as `claude.exe` — an
/// exact match there would classify them `NotClaude`, strip `CLAUDE_CONFIG_DIR` from a claude
/// process and leave it on the OPERATOR's home config; exact everywhere else, where the filesystem
/// is case-sensitive and `Claude` is a different binary from `claude`.
pub fn binary_is_claude(bin: &str) -> bool {
    // ONE stem judgement for every seat (core#410): the claude test is the `SeatCli` resolver
    // narrowed to its claude arm, so the carrier test and the per-seat configuration decision can
    // never classify the same binary two ways.
    SeatCli::from_binary(bin) == SeatCli::Claude
}

/// What a spawn of one carrier does about [`CLAUDE_CONFIG_DIR_ENV`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CarrierClaudeConfig {
    /// Not a claude carrier (codex, pi, copilot, opencode, …): it never reads the variable, so it
    /// gets NO ambient claude configuration path at all — callers STRIP an inherited one rather
    /// than hand a foreign process the daemon's (or the operator's) claude config dir for nothing.
    NotClaude,
    /// A claude carrier under the operator's inherit hatch: keep the operator's own configuration.
    Inherit,
    /// A claude carrier: set the variable to this validated worker dir.
    Dir(std::path::PathBuf),
}

/// The seat-aware decision for one spawn, from the binary it is about to run (codex review,
/// PR#413: the ballot used to export the claude dir to EVERY seat). `Err` only for a claude carrier
/// whose dir cannot be resolved or validated — fail closed.
pub fn claude_config_for_carrier(carrier_binary: &str) -> anyhow::Result<CarrierClaudeConfig> {
    // The seat resolver narrowed to claude (core#410): same hatch, same validated dir, same
    // fail-closed `Err` — kept as the claude-only view its tests and the roster's sign-in
    // command read; every spawn path applies the full [`SeatConfig`] instead.
    match seat_config_for_carrier(carrier_binary)? {
        SeatConfig::Isolated {
            cli: SeatCli::Claude,
            root: Some(dir),
            ..
        } => Ok(CarrierClaudeConfig::Dir(dir)),
        SeatConfig::Isolated { .. } => Ok(CarrierClaudeConfig::NotClaude),
        SeatConfig::Inherit if binary_is_claude(carrier_binary) => Ok(CarrierClaudeConfig::Inherit),
        SeatConfig::Inherit => Ok(CarrierClaudeConfig::NotClaude),
    }
}

// ── Per-seat configuration roots (core#410 — F-010 / F-068) ─────────────────────────────────────
//
// FINDING-061 / F-030 isolated the CLAUDE seat: `CLAUDE_CONFIG_DIR` points every claude spawn at the
// engine-owned worker home. Every OTHER seat kept running on the operator's OWN configuration —
// `~/.codex`, `~/.pi/agent`, `~/.copilot`, `~/.config/opencode` + `~/.local/share/opencode` — so a
// chat seat loaded the operator's personal skills and extensions (a retired skill set, F-068) and
// streamed a startup banner listing them into the customer's answer; and with a fresh
// `WICKED_WORKER_HOME` the roster reported claude `signed_in:false` but the others `signed_in:true`,
// because their credentials still lived under HOME (F-010). Each CLI has its own configuration-home
// variable. This section names them ONCE and decides, per seat, what a spawn SETS and what it
// STRIPS — for the ACP worker/chat spawn, the council ballot and the wrapped worker alike, and for
// the roster's sign-in command, which must name the very directory the seats run under.

/// codex's configuration home (`~/.codex` by default): `config.toml`, skills, sessions AND
/// `auth.json` — relocating it relocates the login too, so the seat root is signed in once
/// (`wicked-council::types::default_login_invocation`), exactly like the claude worker home.
pub const CODEX_HOME_ENV: &str = "CODEX_HOME";
/// pi's agent directory (`~/.pi/agent` by default): settings, skills, extensions, prompts,
/// sessions AND `auth.json`. Verified against the installed `pi-coding-agent` bundle, which reads
/// exactly this variable for its agent dir.
pub const PI_AGENT_DIR_ENV: &str = "PI_CODING_AGENT_DIR";
/// copilot's configuration home (`~/.copilot` by default): `config.json` (the recorded logged-in
/// users), `mcp-config.json`, skills, agents and the package cache. Its OAuth token lives in the
/// OS keychain, which is per-USER: a copilot seat root isolates the configuration, not the
/// keychain entry (documented limitation).
pub const COPILOT_HOME_ENV: &str = "COPILOT_HOME";
/// opencode resolves its GLOBAL configuration from `$XDG_CONFIG_HOME/opencode` (`opencode.json`,
/// agents, plugins, skills, commands), its credential store from
/// `$XDG_DATA_HOME/opencode/auth.json` and its state from `$XDG_STATE_HOME/opencode`. Its own
/// `OPENCODE_CONFIG_DIR` only ADDS a directory to the load order — the global one is still read
/// (verified in the installed binary's config loader) — so isolation has to move the XDG bases.
/// Side effect, documented: tools an opencode seat spawns (git, gh) resolve THEIR XDG-based
/// configuration from the seat root too; `~/.gitconfig` and a `GH_TOKEN` still apply.
pub const XDG_CONFIG_HOME_ENV: &str = "XDG_CONFIG_HOME";
/// See [`XDG_CONFIG_HOME_ENV`].
pub const XDG_DATA_HOME_ENV: &str = "XDG_DATA_HOME";
/// See [`XDG_CONFIG_HOME_ENV`].
pub const XDG_STATE_HOME_ENV: &str = "XDG_STATE_HOME";
/// opencode's extra-config-directory knob — STRIPPED from every seat: an opencode seat's
/// configuration is the seat root's `XDG_CONFIG_HOME/opencode`, and a foreign seat never reads it.
pub const OPENCODE_CONFIG_DIR_ENV: &str = "OPENCODE_CONFIG_DIR";
/// opencode's INLINE configuration — a complete config document in the environment, plugins and
/// permission rules included (Copilot, #426). Stripped from every isolated seat like the other
/// seat variables; the spawn paths then set exactly the value they intend (the seat's registry
/// governance content, or the skills-composed document) AFTER [`SeatConfig::apply`]. Spelled here,
/// below the root crate (`wicked_core::skills_snapshot::OPENCODE_CONFIG_ENV` is the runtime
/// spelling; a root-crate test pins the two equal).
pub const OPENCODE_CONFIG_CONTENT_ENV: &str = "OPENCODE_CONFIG_CONTENT";
/// opencode's ADDITIONAL config FILE (loaded after the global one — plugins, MCP servers, permission
/// rules) and its INLINE credential store (consulted before `auth.json`) — both read by opencode
/// 1.17.18 (independent review, C2) and both stripped from every isolated seat like the other seat
/// variables.
pub const OPENCODE_CONFIG_FILE_ENV: &str = "OPENCODE_CONFIG";
/// The claude CLI's claude.ai-connector switch: `false` (or `0`/`no`/`off`) disables loading the
/// signed-in account's claude.ai MCP connectors ("[claudeai-mcp] Disabled via env var", claude
/// 2.1.283). Set to `false` on EVERY seat spawn by [`SeatConfig::apply`] (core#657): governed
/// workers load no ambient MCP. Harmless to a CLI that does not read it.
pub const CLAUDEAI_MCP_SERVERS_ENV: &str = "ENABLE_CLAUDEAI_MCP_SERVERS";
/// See [`OPENCODE_CONFIG_FILE_ENV`].
pub const OPENCODE_AUTH_CONTENT_ENV: &str = "OPENCODE_AUTH_CONTENT";
/// opencode's built-in switch for ignoring the WORKING DIRECTORY's configuration (core#914). Set
/// to `1` on EVERY seat spawn by [`SeatConfig::apply`]: a governed seat never loads a repository's
/// own agent configuration. Measured with a scripted model on opencode 2.0.25 (the admitted pin):
/// it drops the repository's `opencode.json` (its permission rules and its MCP servers, so their
/// commands are never spawned), `.opencode/` agents, plugins and skills, the `.claude/skills`
/// compatibility root, and `AGENTS.md`. What the engine hands the seat is unaffected:
/// `OPENCODE_CONFIG_CONTENT` (the governance document and its `skills.paths`) and the seat root's
/// global configuration still load, and every core intent still asks. On 1.17.18 (no longer the
/// pin, so ungoverned-disclosed) it drops the same except two residuals over ACP: a repository
/// `.opencode/plugin{,s}/*.js` module is still IMPORTED (its plugin function is not called), and
/// the `.claude/skills` root still loads. Harmless to a CLI that does not read it.
pub const OPENCODE_DISABLE_PROJECT_CONFIG_ENV: &str = "OPENCODE_DISABLE_PROJECT_CONFIG";
/// opencode 2.x's other spelling of [`OPENCODE_DISABLE_PROJECT_CONFIG_ENV`], read FIRST
/// (`OPENCODE_CONFIG_PROJECT_DISABLE ?? OPENCODE_DISABLE_PROJECT_CONFIG`), so an inherited
/// `OPENCODE_CONFIG_PROJECT_DISABLE=0` would switch the repository's configuration back on.
/// REMOVED from every seat spawn by [`SeatConfig::apply`]; 1.17.18 does not read it.
pub const OPENCODE_CONFIG_PROJECT_DISABLE_ENV: &str = "OPENCODE_CONFIG_PROJECT_DISABLE";
/// The process home directory — agy's ONLY configuration-home lever, and the one variable a seat
/// decision sets that is not a CLI's own. agy (Antigravity) publishes no `AGY_HOME` / `GEMINI_HOME`
/// / `ANTIGRAVITY_HOME`: it resolves `~/.gemini/antigravity-cli/` (its `antigravity-oauth-token`
/// and its `settings.json`) and `~/.gemini/config/` from paths hard-coded under the home directory,
/// so moving the home is the whole isolation. Set for an agy seat ONLY — like the XDG bases for
/// opencode — and, being generic, NEVER stripped from anyone ([`SEAT_CONFIG_ENV`] does not list
/// it): stripping it from a claude seat would unset the home of every tool that seat runs.
///
/// Two consequences, both intended. (1) An agy seat inherits NO credential: it starts
/// unauthenticated instead of silently falling back to the operator's consumer OAuth session, which
/// is what makes a seat's auth mode ASSERTABLE — credentials are supplied deliberately per seat (an
/// API key, a Vertex configuration) rather than inherited. (2) It inherits no operator
/// `settings.json`, so the global `"toolPermission": "always-proceed"` auto-approve does not ride
/// in — with that set there is no permission boundary at all. Do NOT "helpfully" re-inherit the
/// operator's home to make a seat sign in: sign the SEAT root in
/// (`wicked-council::types::default_login_invocation` derives the command from this decision).
///
/// Stated residual: this is the POSIX spelling. On Windows the home is `USERPROFILE`, which a seat
/// decision does not move (it is the account's profile root, not a configuration home), so an agy
/// seat there still resolves `~/.gemini` under the operator's profile — the same shape of
/// documented limitation as copilot's per-USER keychain entry.
pub const HOME_ENV: &str = "HOME";

/// agy (Antigravity) publishes no configuration-home variable of its own, so its seat root is
/// pulled through [`HOME_ENV`] — but it does have quiet flags (brief §5: a CLI without a
/// config-home override at least runs quiet): these hide its logo and account banner so neither
/// reaches a transcript. Set on every isolated agy seat by [`SeatConfig::apply`].
pub const AGY_HIDE_LOGO_ENV: &str = "AGY_CLI_HIDE_LOGO";
/// See [`AGY_HIDE_LOGO_ENV`].
pub const AGY_HIDE_ACCOUNT_INFO_ENV: &str = "AGY_CLI_HIDE_ACCOUNT_INFO";

/// (core#585) The credential variables an agy seat authenticates with OTHER than an interactive
/// sign-in into its isolated home: a Gemini API key, or Vertex AI (project + location +
/// application credentials). The isolated `HOME` (#578) cuts the seat off from the operator's
/// `antigravity-oauth-token`, which is the consumer-OAuth path the operator docs single out
/// (wicked-crew#660). These are how an operator gives the seat a sanctioned credential instead:
/// set them in the DAEMON's environment, and every agy seat inherits them, because no strip
/// touches them. [`hardened`](HardenedCommand::hardened) removes only [`ENGINE_INTERNAL_ENV`],
/// [`SeatConfig::apply`] only the foreign [`SEAT_CONFIG_ENV`] and the remote-write credentials
/// ([`fence_remote_credentials`]). Named here so that stays true: a test pins that none of them
/// is ever stripped. Configuring one is an operator ATTESTATION about its tier — the engine cannot
/// tell a free-tier key from a billed one, and does not claim to.
pub const AGY_CREDENTIAL_ENV: &[&str] = &[
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_GENAI_USE_VERTEXAI",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_CLOUD_LOCATION",
    "GOOGLE_APPLICATION_CREDENTIALS",
];

/// (F-7R2-012, wave 6) Remote-write CREDENTIALS a seat process never inherits. A worker seat
/// opened a GitHub PR from its own shell (`gh pr create`, `git push`) on the daemon's ambient
/// `gh` login — delivery is the ENGINE's job (the deliver tool phase lifts, re-verifies and
/// pushes the run branch, then opens the PR, so the ledger records it). These are stripped from
/// EVERY seat spawn — wrapped worker, ACP bridge, council ballot — by [`SeatConfig::apply`]; the
/// deliver tool phase (`actor::run_tool_cmd`) is not a seat, applies no `SeatConfig`, and keeps
/// the daemon's credentials, which is exactly the asymmetry the fence is built on.
pub const REMOTE_CREDENTIAL_ENV: &[&str] = &[
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
    // (review of #449, FN-1) The ssh and git-credential paths: an agent-held key, an askpass
    // helper, a seat-supplied ssh command, git's own environment-injected config, a re-pointed
    // subcommand directory — every one a way to push around the gh-mediated https login.
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
    "SSH_ASKPASS",
    "GIT_ASKPASS",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_SSH_VARIANT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_EXEC_PATH",
    "GIT_PROXY_COMMAND",
    // (review of #449, r2) `GIT_ALLOW_PROTOCOL` outranks every `protocol.<name>.allow` config
    // entry: an inherited allow-list must not undo the ssh/git/ext refusal below.
    "GIT_ALLOW_PROTOCOL",
    "GIT_PROTOCOL_FROM_USER",
    // (wicked-crew#663) The Azure DevOps pipeline token, which is not prefixed like the rest.
    "SYSTEM_ACCESSTOKEN",
];

/// Name PREFIXES of remote-write credential variables stripped by enumeration (their suffix is
/// a counter, a provider noun or a family): `GIT_CONFIG_KEY_n` / `GIT_CONFIG_VALUE_n` (git's
/// environment-injected config — the `GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=alias.p …` bypass),
/// any `GIT_CREDENTIAL*`, and (wicked-crew#663) every OTHER forge's tokens and config homes:
/// `AZURE_DEVOPS_EXT_PAT` / `AZURE_CONFIG_DIR`, `GITLAB_TOKEN` / `GLAB_TOKEN` /
/// `GLAB_CONFIG_DIR`, Gitea/Forgejo and Bitbucket. A worker seat never delivers, so it needs no
/// provider credential at all — and the command fence refuses those CLIs whole, so a token left
/// in the environment could only serve an escape the literal scan missed.
pub const REMOTE_CREDENTIAL_ENV_PREFIXES: &[&str] = &[
    "GIT_CONFIG_KEY_",
    "GIT_CONFIG_VALUE_",
    "GIT_CREDENTIAL",
    "AZURE_",
    "GITLAB_",
    "GLAB_",
    "GITEA_",
    "FORGEJO_",
    "BITBUCKET_",
];

/// The base every seat push is rewritten to: git's `<helper>::<address>` form, so the push is
/// handed to the `wicked-nopush` remote helper with the remote's own URL as the address, byte for
/// byte (core#1785). A host has no such helper, so the push fails before any transport is
/// contacted ("'remote-wicked-nopush' is not a git command"). A seat image carries the engine's
/// `git-remote-wicked-nopush` (core#1210, `containers/seats/seat.Dockerfile`), which refuses every
/// push but one to a bare repository strictly inside the seat's own scratch dir; it runs in git's
/// own working directory, so a relative path means there what it would have meant to git.
pub const NOPUSH_HELPER: &str = "wicked-nopush::";

/// The ssh program a fenced seat's git is given — as `GIT_SSH_COMMAND` in its environment AND
/// as `core.sshCommand` in its config: a program that does not exist, so an ssh transport git
/// still reaches fails "cannot run wicked-nopush-ssh" before any key is read, and the name says
/// why. Review of #449 (r2, R2-2): scp-like remotes with a non-`git` or no user
/// (`nobody@host:path`, `host:path`) are ssh remotes no URL-prefix kill can enumerate.
pub const NOPUSH_SSH_COMMAND: &str = "wicked-nopush-ssh";

/// git transports a fenced seat may not use at all (`protocol.<name>.allow = never`, read AND
/// write): ssh in every spelling (scp-like included), the bare git protocol and `ext::` (an
/// arbitrary command as a remote). https/http, `file://` and local paths stay allowed — a seat
/// still fetches over them — and every push is re-aimed by [`NOPUSH_PUSH_PREFIX`]. git has no
/// push-only protocol policy: `protocol.<name>.allow` and `GIT_ALLOW_PROTOCOL` govern clone,
/// fetch and push alike (core#1785), so https and file cannot be refused for push alone.
pub const NOPUSH_PROTOCOLS: &[&str] = &["ssh", "git", "ext"];

/// The one URL prefix rewritten for PUSH ONLY (`url.<NOPUSH_HELPER>.pushInsteadOf`): the EMPTY
/// prefix, which every URL starts with — https/http, ssh in every spelling, `git://`, `file://`,
/// an absolute or a relative path, a Windows drive or UNC path, another helper's `x::…`, a name
/// the repository's `insteadOf` expands (core#1785: a prefix list missed `../outside.git` and
/// `zz:` aliases). `insteadOf` is NOT touched: fetch and pull keep working on every transport
/// [`NOPUSH_PROTOCOLS`] leaves open. A seat fetches from its remotes; it never pushes to them.
///
/// What no environment entry can reach: a repository's OWN config that re-aims a push. git takes
/// the longest matching `pushInsteadOf` from any config source (a repository's beats this empty
/// one) and applies none at all to a remote with an explicit `remote.<name>.pushurl`. No key
/// unsets a rewrite, and an empty `pushurl` clears only a remote NAMED in advance — a seat can add
/// a remote of any name. See [`fence_remote_credentials`] for what that leaves reachable.
pub const NOPUSH_PUSH_PREFIX: &str = "";

/// Every git config entry the fence sets, as `(key, value)` pairs in the order git must read
/// them (for a single-valued key the later entry wins): the push kill
/// (`url.wicked-nopush::.pushInsteadOf` = the empty prefix, [`NOPUSH_PUSH_PREFIX`]), credential
/// helpers reset (an empty `credential.helper` clears the list), no askpass program, the ssh
/// program replaced by [`NOPUSH_SSH_COMMAND`], and the ssh/git/ext transports refused outright
/// (`protocol.<name>.allow = never`, [`NOPUSH_PROTOCOLS`]). Carried twice: as the seat's
/// `GIT_CONFIG_*` environment ([`nopush_git_config_env`]) and, LAST, in the seat-owned global
/// file ([`seat_git_config_files`]).
pub fn nopush_git_config_entries() -> Vec<(String, String)> {
    let mut entries: Vec<(String, String)> = vec![(
        format!("url.{NOPUSH_HELPER}.pushInsteadOf"),
        NOPUSH_PUSH_PREFIX.to_string(),
    )];
    entries.push(("credential.helper".to_string(), String::new()));
    entries.push(("core.askPass".to_string(), String::new()));
    entries.push((
        "core.sshCommand".to_string(),
        NOPUSH_SSH_COMMAND.to_string(),
    ));
    for proto in NOPUSH_PROTOCOLS {
        entries.push((format!("protocol.{proto}.allow"), "never".to_string()));
    }
    entries
}

/// The `GIT_CONFIG_COUNT`/`GIT_CONFIG_KEY_n`/`GIT_CONFIG_VALUE_n` spelling of
/// [`nopush_git_config_entries`] — git reads them with the precedence of `-c` (above every
/// config FILE), so a repo-level `credential.helper`, `core.sshCommand` or `protocol.*.allow`
/// cannot undo them. A multi-valued `url.*` rewrite is the exception: git takes the longest
/// match from ANY source, so a repository's own `pushInsteadOf` (or `pushurl`) re-aims a push past
/// the fence's (core#1785, [`NOPUSH_PUSH_PREFIX`]).
/// Returned as `(name, value)` pairs, `GIT_CONFIG_COUNT` last.
pub fn nopush_git_config_env() -> Vec<(String, String)> {
    let entries = nopush_git_config_entries();
    let mut env: Vec<(String, String)> = Vec::with_capacity(entries.len() * 2 + 1);
    for (i, (key, value)) in entries.iter().enumerate() {
        env.push((format!("GIT_CONFIG_KEY_{i}"), key.clone()));
        env.push((format!("GIT_CONFIG_VALUE_{i}"), value.clone()));
    }
    env.push(("GIT_CONFIG_COUNT".to_string(), entries.len().to_string()));
    env
}

/// The seat-owned git config files a seat spawn is pointed at (`GIT_CONFIG_GLOBAL`,
/// `GIT_CONFIG_SYSTEM`), under [`seat_gh_config_dir`]. The GLOBAL file carries a COPY of the
/// operator's identity and presentation settings — only the keys [`seat_copies_git_config_key`]
/// admits (`user.*`, `core.editor`, `diff.*`, `color.*`, …), read from the operator's own global
/// config as git resolves it from `cwd` (an `includeIf "gitdir:…"` identity applies to the
/// worktree the seat works in) — followed, LAST, by every entry of
/// [`nopush_git_config_entries`]. The operator's file is never `[include]`d: review of #449 (r2,
/// R2-1) reproduced an operator `url."git@github.com:".pushInsteadOf = https://github.com/`
/// riding in through the include and winning the longest-prefix match, so a fenced https push
/// reached ssh. Nothing of `url.*`, `remote.*`, `credential.*`, `include*`, `alias.*`,
/// `core.sshCommand`, `http.*`, `protocol.*`, `init.templateDir`… is copied
/// ([`SEAT_GIT_CONFIG_NEVER_PREFIXES`]). The SYSTEM file is empty (a system `credential.helper =
/// manager`, as Git for Windows installs, never reaches a seat).
///
/// The global file is content-addressed (`gitconfig-<hash>`): identical settings share one
/// immutable file, so concurrent seat spawns never read a half-written one and an operator whose
/// identity differs per repository gets the right one per worktree. `Err` when the worker home
/// base cannot be resolved or the files cannot be written — callers then rely on the environment
/// entries alone (which already outrank every file).
pub fn seat_git_config_files(
    cwd: Option<&std::path::Path>,
) -> anyhow::Result<(std::path::PathBuf, std::path::PathBuf)> {
    use anyhow::Context;
    let dir = seat_gh_config_dir()?;
    ensure_private_dir(&dir)?;
    let content = seat_global_git_config(&operator_git_identity_config(cwd));
    let global = dir.join(format!("gitconfig-{}", content_hash(&content)));
    let system = dir.join("gitconfig-system");
    write_if_changed(&global, &content).context("seat global gitconfig")?;
    write_if_changed(
        &system,
        "# Written by wicked-core (F-7R2-012): a worker seat's SYSTEM git config is empty.\n",
    )
    .context("seat system gitconfig")?;
    Ok((global, system))
}

/// One git identity, as `git var GIT_AUTHOR_IDENT` / `GIT_COMMITTER_IDENT` print it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitIdent {
    pub name: String,
    pub email: String,
}

/// `Name <email> <timestamp> <tz>` (what `git var GIT_*_IDENT` prints) → name and email (pure).
/// `None` for a line not of that shape.
pub fn parse_git_ident(line: &str) -> Option<GitIdent> {
    let line = line.trim_end_matches(['\n', '\r']);
    let close = line.rfind('>')?;
    let open = line[..close].rfind('<')?;
    Some(GitIdent {
        // Only the one ASCII space `git var` puts before `<` (wicked-core#1565): a name that ends in a
        // no-break or other Unicode space keeps it, exactly as the operator's own `git commit` records it.
        name: line[..open]
            .strip_suffix(' ')
            .unwrap_or(&line[..open])
            .to_string(),
        email: line[open + 1..close].to_string(),
    })
}

/// The author and the committer the operator's own `git commit` in `cwd` would record
/// (wicked-core#1485), each ASKED OF GIT: `git var GIT_AUTHOR_IDENT` and `git var
/// GIT_COMMITTER_IDENT`, run in the operator's (the daemon's) environment from `cwd`. git applies
/// its own precedence — `GIT_AUTHOR_*` / `GIT_COMMITTER_*` in the environment, then
/// `author.*` / `committer.*`, then `user.*`, across system, global, the repository's config and
/// every `include` / `includeIf "gitdir:…"` — so nothing of it is restated here. Read with
/// `user.useConfigOnly=true`: an identity git would only GUESS from the host name and login is
/// not an identity (`None`), never a seat's commit. `None` when git cannot run or resolves none.
/// Read on the HOST before the spawn: a container seat's `.git` is the engine's replica, rebuilt
/// at every copy-in and never written back (`src/k8s/sync.rs`), so nothing a seat configures in
/// a pod reaches this read.
pub fn operator_git_idents(cwd: Option<&std::path::Path>) -> (Option<GitIdent>, Option<GitIdent>) {
    let var = |which: &str| -> Option<GitIdent> {
        let mut git = Command::new("git");
        git.hardened();
        git.args(["-c", "user.useConfigOnly=true", "var", which]);
        git.env("GIT_TERMINAL_PROMPT", "0");
        if let Some(dir) = cwd {
            git.current_dir(dir);
        }
        let out = git.output().ok().filter(|o| o.status.success())?;
        parse_git_ident(std::str::from_utf8(&out.stdout).ok()?)
    };
    let idents = (var("GIT_AUTHOR_IDENT"), var("GIT_COMMITTER_IDENT"));
    if let Some(dir) = cwd {
        record_git_ident_read(dir, idents.0.as_ref(), idents.1.as_ref());
    }
    idents
}

/// (wicked-core#1566) The roles a seat would refuse ([`usable_git_ident`]): `"author"`,
/// `"committer"`, in that order; empty when both are usable.
pub fn missing_git_ident_roles(
    author: Option<&GitIdent>,
    committer: Option<&GitIdent>,
) -> Vec<String> {
    [("author", author), ("committer", committer)]
        .into_iter()
        .filter(|(_, i)| usable_git_ident(*i).is_none())
        .map(|(role, _)| role.to_string())
        .collect()
}

/// (wicked-core#1566) The LATEST identity read per directory: every [`operator_git_idents`] with a
/// cwd (the launch's read beside a minted worktree, and each seat spawn's read) replaces the entry
/// for that directory, so the record is a fact about the latest attempt, never a session-long
/// cache: configure an identity and retry, and the retry's seat spawn clears it. In memory only.
static GIT_IDENT_READS: std::sync::Mutex<GitIdentReads> = std::sync::Mutex::new(GitIdentReads {
    seq: 0,
    by_dir: std::collections::BTreeMap::new(),
});

/// The record behind [`GIT_IDENT_READS`]: per directory, the read's sequence number (taken under
/// the lock, so a later publication always carries a larger one) and the roles it found missing.
struct GitIdentReads {
    seq: u64,
    by_dir: std::collections::BTreeMap<std::path::PathBuf, (u64, Vec<String>)>,
}

/// Record one identity read from `dir` (see [`GIT_IDENT_READS`]).
pub fn record_git_ident_read(
    dir: &std::path::Path,
    author: Option<&GitIdent>,
    committer: Option<&GitIdent>,
) {
    let missing = missing_git_ident_roles(author, committer);
    let mut reads = GIT_IDENT_READS.lock().unwrap_or_else(|p| p.into_inner());
    reads.seq += 1;
    let seq = reads.seq;
    reads.by_dir.insert(dir.to_path_buf(), (seq, missing));
}

/// The roles the LATEST identity read from `dir` or a directory under it found missing (a seat
/// may run in a subdirectory of its worktree); empty when that read resolved both, or none was
/// made in this process. No git call and no filesystem access: safe on the engine's actor.
pub fn latest_git_ident_missing(dir: &std::path::Path) -> Vec<String> {
    // `dir` and the paths under it sort together (`Path` orders by component), so only that range
    // is visited.
    GIT_IDENT_READS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .by_dir
        .range(dir.to_path_buf()..)
        .take_while(|(k, _)| k.starts_with(dir))
        .max_by_key(|(_, (seq, _))| *seq)
        .map(|(_, (_, missing))| missing.clone())
        .unwrap_or_default()
}

/// (wicked-core#1566) The identity a seat may carry: resolved, a non-blank name, no control
/// character in the name or the email. The one rule for the seat's environment
/// ([`seat_git_identity_env`]) and the engine's report of a missing identity.
pub fn usable_git_ident(i: Option<&GitIdent>) -> Option<&GitIdent> {
    i.filter(|i| {
        !i.name.trim().is_empty()
            && !i.name.chars().any(char::is_control)
            && !i.email.chars().any(char::is_control)
    })
}

/// The operator's author and committer ([`operator_git_idents`]) as git's identity ENVIRONMENT
/// (wicked-core#1485): `GIT_AUTHOR_NAME`/`GIT_AUTHOR_EMAIL` from the author and
/// `GIT_COMMITTER_NAME`/`GIT_COMMITTER_EMAIL` from the committer, each exactly as git resolved it.
/// git ranks this environment above every config source, `-c` included, so every commit a seat
/// AUTHORS carries the operator's identities, whatever the seat configures for itself (`-c`, its
/// replica's `.git/config`) and whether or not a pod's copied config file arrived. What stays
/// possible is git's own: `--author` sets the author (the committer stays the operator's), and an
/// operation that keeps an existing commit's author (`commit --amend`, `rebase`, `cherry-pick`)
/// keeps it.
///
/// SILENT-OK (coord on #1555): a role that does not resolve to a usable identity (none, a blank
/// name, a control character) gets an EMPTY `GIT_<ROLE>_NAME`, which git refuses at commit
/// ("empty ident name … not allowed"): the seat's commit fails with git's own words instead of
/// landing as the seat's identity (`pi <pi@local>`) on the operator's pull request.
pub fn seat_git_identity_env(
    author: Option<&GitIdent>,
    committer: Option<&GitIdent>,
) -> Vec<(String, String)> {
    let mut env = Vec::new();
    for (role, ident) in [("AUTHOR", author), ("COMMITTER", committer)] {
        match usable_git_ident(ident) {
            Some(i) => {
                env.push((format!("GIT_{role}_NAME"), i.name.clone()));
                env.push((format!("GIT_{role}_EMAIL"), i.email.clone()));
            }
            None => env.push((format!("GIT_{role}_NAME"), String::new())),
        }
    }
    env
}

/// git config SECTIONS a seat's copy of the operator's global config admits whole (every key
/// under them): identity and signing, presentation, and the diff/merge/filter drivers a
/// repository's checkout may depend on (`filter.lfs.*`). A driver is a command the seat runs
/// under its own fenced environment — nothing a seat could not run from its shell anyway.
pub const SEAT_GIT_CONFIG_COPIED_SECTIONS: &[&str] = &[
    "user",
    "gpg",
    "commit",
    "tag",
    "diff",
    "difftool",
    "merge",
    "mergetool",
    "color",
    "pull",
    "rebase",
    "log",
    "status",
    "advice",
    "pager",
    "interactive",
    "safe",
    "filter",
];

/// Individual keys admitted from sections that also carry something a seat may not have
/// (`core.sshCommand`, `init.templateDir`).
pub const SEAT_GIT_CONFIG_COPIED_KEYS: &[&str] = &[
    "core.editor",
    "core.pager",
    "core.autocrlf",
    "core.eol",
    "core.safecrlf",
    "core.ignorecase",
    "core.quotepath",
    "core.filemode",
    "core.symlinks",
    "core.longpaths",
    "core.excludesfile",
    "core.attributesfile",
    "core.precomposeunicode",
    "core.commentchar",
    "core.whitespace",
    "init.defaultbranch",
];

/// Key prefixes (case-folded) NEVER copied, whatever the lists above say — a superset of what the
/// command filter refuses a seat to override (`remote_write_fence::FENCED_GIT_CONFIG_KEY_PREFIXES`,
/// pinned in lockstep by a test there): an alias, a URL rewrite, a remote, a credential helper,
/// an include, a transport program or option, a hooks/template directory, a filesystem monitor.
pub const SEAT_GIT_CONFIG_NEVER_PREFIXES: &[&str] = &[
    "alias.",
    "url.",
    "remote.",
    "branch.",
    "credential.",
    "include.",
    "includeif.",
    "core.sshcommand",
    "core.askpass",
    "core.gitproxy",
    "core.hookspath",
    "core.fsmonitor",
    "http.",
    "https.",
    "ssh.",
    "protocol.",
    "uploadpack.",
    "receive.",
    "init.templatedir",
];

/// Whether one operator global-config key (`section[.subsection].name`, as `git config --list`
/// prints it) is copied into the seat-owned global file: never a [`SEAT_GIT_CONFIG_NEVER_PREFIXES`]
/// match; otherwise a [`SEAT_GIT_CONFIG_COPIED_SECTIONS`] section or a
/// [`SEAT_GIT_CONFIG_COPIED_KEYS`] key.
pub fn seat_copies_git_config_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if SEAT_GIT_CONFIG_NEVER_PREFIXES
        .iter()
        .any(|p| lower.starts_with(p))
    {
        return false;
    }
    let section = lower.split('.').next().unwrap_or("");
    SEAT_GIT_CONFIG_COPIED_SECTIONS.contains(&section)
        || SEAT_GIT_CONFIG_COPIED_KEYS.contains(&lower.as_str())
}

/// The operator's global git config entries a seat may carry: `git config --global --list -z`
/// resolved from `cwd`, filtered through [`seat_copies_git_config_key`]. Empty when git is
/// unavailable or the operator has no global config (the seat then commits with whatever the
/// repository itself configures).
fn operator_git_identity_config(cwd: Option<&std::path::Path>) -> Vec<(String, Option<String>)> {
    let mut git = Command::new("git");
    git.hardened();
    git.args(["config", "--global", "--list", "-z"]);
    git.env("GIT_TERMINAL_PROMPT", "0");
    if let Some(dir) = cwd {
        git.current_dir(dir);
    }
    let out = match git.output() {
        Ok(o) if o.status.success() => o.stdout,
        _ => return Vec::new(),
    };
    parse_git_config_list_z(&out)
        .into_iter()
        .filter(|(k, _)| seat_copies_git_config_key(k))
        .collect()
}

/// `git config --list -z` output: `key\nvalue\0` per entry, `key\0` for an entry without a value.
fn parse_git_config_list_z(out: &[u8]) -> Vec<(String, Option<String>)> {
    String::from_utf8_lossy(out)
        .split('\0')
        .filter(|e| !e.is_empty())
        .map(|entry| match entry.split_once('\n') {
            Some((k, v)) => (k.to_string(), Some(v.to_string())),
            None => (entry.to_string(), None),
        })
        .collect()
}

/// The text of the seat-owned global git config for one set of copied operator entries: the
/// copied entries grouped under their section headers, then every [`nopush_git_config_entries`]
/// entry LAST (the later entry wins a single-valued key; the push kill is a `pushInsteadOf` set
/// no copied entry competes with).
fn seat_global_git_config(copied: &[(String, Option<String>)]) -> String {
    let mut content = String::from(
        "# Written by wicked-core on every seat spawn (F-7R2-012, wave 6). A worker seat's git\n\
         # reads THIS as its global config: the operator's identity and presentation settings are\n\
         # COPIED below (never included — nothing about remotes, URLs, credentials, aliases or\n\
         # transports crosses), then every credential helper and askpass program is reset, every\n\
         # push is re-aimed at the wicked-nopush helper (none on a host; in a seat image, one that\n\
         # admits only a bare repository inside the seat's /tmp), ssh is\n\
         # replaced by a program that does not exist and the ssh/git/ext transports are refused\n\
         # outright.\n\
         # Fetch over https, file:// and local paths is untouched. Delivery is the deliver phase's\n\
         # job.\n",
    );
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    for (key, value) in copied {
        let Some((header, name)) = git_config_header_and_name(key) else {
            continue;
        };
        let line = match value {
            Some(v) if v.is_empty() => format!("\t{name} =\n"),
            Some(v) => format!("\t{name} = {}\n", git_config_value(v)),
            None => format!("\t{name}\n"),
        };
        match sections.iter_mut().find(|(h, _)| *h == header) {
            Some((_, lines)) => lines.push(line),
            None => sections.push((header, vec![line])),
        }
    }
    for (header, lines) in sections {
        content.push_str(&header);
        content.push('\n');
        for line in lines {
            content.push_str(&line);
        }
    }
    let mut current = String::new();
    for (key, value) in nopush_git_config_entries() {
        let Some((header, name)) = git_config_header_and_name(&key) else {
            continue;
        };
        if header != current {
            content.push_str(&header);
            content.push('\n');
            current = header;
        }
        if value.is_empty() {
            content.push_str(&format!("\t{name} =\n"));
        } else {
            content.push_str(&format!("\t{name} = {}\n", git_config_value(&value)));
        }
    }
    content
}

/// `section[.subsection].name` → (`[section]` or `[section "subsection"]`, `name`), spelled as
/// git's file syntax requires; `None` for a key git could not have printed (an invalid section
/// or variable name, a subsection with a newline).
fn git_config_header_and_name(key: &str) -> Option<(String, String)> {
    let (section, rest) = key.split_once('.')?;
    let (subsection, name) = match rest.rsplit_once('.') {
        Some((sub, name)) => (Some(sub), name),
        None => (None, rest),
    };
    let valid_section = !section.is_empty()
        && section
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-');
    let valid_name = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !valid_section || !valid_name {
        return None;
    }
    let header = match subsection {
        Some(sub) if sub.contains('\n') => return None,
        Some(sub) => format!(
            "[{section} \"{}\"]",
            sub.replace('\\', "\\\\").replace('"', "\\\"")
        ),
        None => format!("[{section}]"),
    };
    Some((header, name.to_string()))
}

/// A config VALUE as git's file syntax reads it back literally: plain when it can be, otherwise
/// double-quoted with `\\`, `\"`, newline and tab escaped.
fn git_config_value(v: &str) -> String {
    let plain = !v.is_empty()
        && !v.starts_with(char::is_whitespace)
        && !v.ends_with(char::is_whitespace)
        && !v.contains(['\\', '"', '#', ';', '\n', '\t']);
    if plain {
        return v.to_string();
    }
    let escaped = v
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\t', "\\t");
    format!("\"{escaped}\"")
}

/// A stable hex digest of a file's content (the name of the content-addressed seat config).
fn content_hash(content: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    content.hash(&mut h);
    format!("{:016x}", h.finish())
}

fn write_if_changed(path: &std::path::Path, content: &str) -> std::io::Result<()> {
    if std::fs::read_to_string(path)
        .map(|c| c == content)
        .unwrap_or(false)
    {
        return Ok(());
    }
    // Written whole, then renamed into place: a seat spawning concurrently reads either the old
    // file or the new one, never a partial write.
    let tmp = path.with_file_name(format!(
        "{}.{}.tmp",
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::process::id()
    ));
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path)
}

/// The `gh` CLI's configuration directory variable — where it reads `hosts.yml`, the stored
/// login `gh auth login` wrote. A seat is pointed at an ENGINE-OWNED, credential-less directory
/// ([`seat_gh_config_dir`]) so the operator's `~/.config/gh/hosts.yml` never authenticates a
/// seat's `gh` (and, through `gh auth git-credential`, its `git push` over https).
pub const GH_CONFIG_DIR_ENV: &str = "GH_CONFIG_DIR";

/// The name of the credential-less `gh` configuration directory under the worker home base.
pub const GH_UNAUTHENTICATED_DIR: &str = "gh-unauthenticated";

/// The credential-less `gh` configuration directory every seat runs under:
/// `<worker home base>/gh-unauthenticated`. Never holds a `hosts.yml` the engine wrote; `gh` may
/// create its own defaults file there, which carries no login. `Err` when the worker home base
/// cannot be resolved (no home directory, a relative override) — callers then strip the token
/// variables and leave `GH_CONFIG_DIR` untouched, disclosed.
pub fn seat_gh_config_dir() -> anyhow::Result<std::path::PathBuf> {
    Ok(worker_home_base()?.join(GH_UNAUTHENTICATED_DIR))
}

/// Strip the remote-write credentials from `cmd`, re-aim `gh` at the credential-less directory
/// and kill every push transport — the seat half of the F-7R2-012 fence, applied by
/// [`SeatConfig::apply`] for every seat decision (the inherit hatch INCLUDED: the hatch is about
/// whose CLI configuration a seat runs under, and `gh`/`git` remotes are not a seat CLI — a seat
/// never delivers, whatever it inherits).
///
/// Five things, in order: (1) every variable in [`REMOTE_CREDENTIAL_ENV`] and every one matching
/// [`REMOTE_CREDENTIAL_ENV_PREFIXES`] in the daemon's environment is REMOVED — tokens, the ssh
/// agent socket, askpass helpers, seat-supplied ssh commands, environment-injected git config,
/// an inherited protocol allow-list; (2) `GH_CONFIG_DIR` → the credential-less directory,
/// `GIT_TERMINAL_PROMPT=0` (a push that reaches an auth prompt fails instead of hanging the
/// seat), `GIT_CONFIG_NOSYSTEM=1`, and `GIT_SSH_COMMAND` → [`NOPUSH_SSH_COMMAND`] (git's ssh is
/// a program that does not exist — the environment outranks every `core.sshCommand`, a `-c`
/// included); (3) the transport kill rides the spawn as `GIT_CONFIG_COUNT`/`KEY`/`VALUE` entries
/// ([`nopush_git_config_env`]) — `-c` precedence, above every file: the push kill,
/// helpers reset, `protocol.ssh|git|ext.allow = never`; (4) `GIT_CONFIG_GLOBAL`/
/// `GIT_CONFIG_SYSTEM` → the seat-owned files ([`seat_git_config_files`]): the operator's
/// identity COPIED (never included), their credential helpers, URL rewrites and
/// `~/.git-credentials` never consulted; (5) the identity the operator's git resolves in the
/// seat's worktree — author and committer, each asked of git — as `GIT_AUTHOR_*`/`GIT_COMMITTER_*`
/// ([`seat_git_identity_env`], wicked-core#1485), so the commits a seat authors are the
/// operator's; with none resolved, the seat's commits are refused.
///
/// What this guarantees, exactly (review of #449, r2; core#1785): a `git` that runs with the
/// seat's environment intact cannot read a credential helper, cannot use ssh, `git://` or `ext::`
/// at all, and hands EVERY push URL it computes to the `wicked-nopush` helper ([`NOPUSH_HELPER`];
/// none on a host, so nothing is pushed; in a seat image, only a bare repository strictly inside
/// the seat's own `/tmp` is admitted, core#1210) — https/http, ssh in any spelling, `file://`, an
/// absolute or a relative path, another helper's `x::…` — whether the remote is spelled on the
/// command line, as a remote's `url`, through the repository's `insteadOf` or through an operator
/// `pushInsteadOf`. What it cannot override is a repository config that re-aims the push
/// ITSELF — a `url.<x>.pushInsteadOf` of its own (git takes the longest match from any source) or
/// an explicit `remote.<name>.pushurl` (git applies no `pushInsteadOf` to it): no environment
/// key unsets a rewrite, an empty `pushurl` clears only a remote named in advance (a seat can add
/// one of any name), and git has no push-only protocol policy. Such a push still gets no
/// credential from the seat's environment and no ssh: it reaches an https/http endpoint only
/// with what the seat brings itself — an endpoint that accepts an anonymous push, or a secret the
/// seat already holds and places in its own config (`http.extraHeader`), which it could equally
/// send without git — or a local path, which the container floor bounds and which on a host is no
/// more than the seat could write without git. The command filter refuses the `git push` literal, a
/// `git config url.*`/`remote.*` write and `git remote set-url --push`; written by a script, it
/// is the stated limit. Likewise a `git` invocation carrying its OWN override of a fenced key
/// (`-c protocol.ssh.allow=always`, `-c credential.helper=…`; command-line `-c` outranks the
/// environment entries) or its own `GIT_SSH_COMMAND` is refused as a literal by the command
/// filter; one hidden in a script file is the stated limit, as is a seat that scrubs its
/// environment (`env -i`) before calling git — the literal is refused, the script file is not.
pub fn fence_remote_credentials(cmd: &mut Command) {
    for key in REMOTE_CREDENTIAL_ENV {
        cmd.env_remove(key);
    }
    // Both sources, because both can carry one: the DAEMON's own environment (which the child
    // inherits unless removed) and any entry an earlier layer already set ON this command
    // (wicked-crew#663 — a prefix strip that reads only `std::env` leaves a planted
    // `AZURE_DEVOPS_EXT_PAT` on the spawn, and a fence with a source it does not look at is the
    // shape of defect this closes).
    let planted: Vec<std::ffi::OsString> = cmd
        .get_envs()
        .filter(|(_, v)| v.is_some())
        .map(|(k, _)| k.to_os_string())
        .collect();
    for name in std::env::vars_os().map(|(name, _)| name).chain(planted) {
        let name = name.to_string_lossy().into_owned();
        if REMOTE_CREDENTIAL_ENV_PREFIXES
            .iter()
            .any(|p| name.starts_with(p))
        {
            cmd.env_remove(name.as_str());
        }
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.env("GIT_CONFIG_NOSYSTEM", "1");
    cmd.env("GIT_SSH_COMMAND", NOPUSH_SSH_COMMAND);
    for (name, value) in nopush_git_config_env() {
        cmd.env(name, value);
    }
    match seat_gh_config_dir() {
        Ok(dir) => {
            cmd.env(GH_CONFIG_DIR_ENV, dir);
        }
        Err(e) => eprintln!(
            "wicked-core: seat spawn cannot resolve the credential-less gh config dir ({e}); \
             {GH_CONFIG_DIR_ENV} is left as inherited — the token variables are stripped, the \
             push transports are killed and the remote-write command fence still applies"
        ),
    }
    let cwd = cmd.get_current_dir().map(|p| p.to_path_buf());
    match seat_git_config_files(cwd.as_deref()) {
        Ok((global, system)) => {
            cmd.env("GIT_CONFIG_GLOBAL", global);
            cmd.env("GIT_CONFIG_SYSTEM", system);
        }
        Err(e) => eprintln!(
            "wicked-core: seat spawn cannot write the seat-owned git config files ({e}); the \
             operator's global/system git config stays readable — the push transports are still \
             killed by the environment entries and the credential helpers reset"
        ),
    }
    // (5) wicked-core#1485: the seat's commits carry the operator's author and committer as git
    // resolves them, whatever the seat configures for itself; with none resolved, its commits are
    // refused (never the seat's own identity on the operator's pull request).
    let (author, committer) = operator_git_idents(cwd.as_deref());
    if author.is_none() || committer.is_none() {
        eprintln!(
            "wicked-core: no git {} identity resolves for this seat's worktree; its commits are \
             refused until one is configured (git config --global user.name / user.email)",
            if author.is_none() {
                "author"
            } else {
                "committer"
            }
        );
    }
    for (key, value) in seat_git_identity_env(author.as_ref(), committer.as_ref()) {
        cmd.env(key, value);
    }
}

/// Every CLI-SPECIFIC configuration variable a seat spawn decides. A seat gets its OWN set and
/// every other one STRIPPED — the daemon's `CODEX_HOME` must not ride into a pi bridge any more
/// than its `CLAUDE_CONFIG_DIR` rides into a codex one (PR#413). The XDG bases are deliberately
/// NOT listed: they are generic, so they are SET for opencode only and left as inherited
/// everywhere else (stripping them from a claude seat would re-aim git/gh for nothing).
pub const SEAT_CONFIG_ENV: &[&str] = &[
    CLAUDE_CONFIG_DIR_ENV,
    CODEX_HOME_ENV,
    PI_AGENT_DIR_ENV,
    COPILOT_HOME_ENV,
    OPENCODE_CONFIG_DIR_ENV,
    OPENCODE_CONFIG_CONTENT_ENV,
    OPENCODE_CONFIG_FILE_ENV,
    OPENCODE_AUTH_CONTENT_ENV,
];

/// Which agent CLI a seat runs — judged on the CLI binary's file STEM (the seat record's `binary`
/// on ACP, the template's first token when wrapped, the program a ballot execs), case-insensitive
/// on Windows only, exactly as [`binary_is_claude`] judges claude. `Other` is a CLI this engine
/// knows no configuration home for (a custom seat): it gets nothing set and every
/// [`SEAT_CONFIG_ENV`] variable stripped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SeatCli {
    Claude,
    Codex,
    Pi,
    Copilot,
    Opencode,
    /// Antigravity: no configuration-home variable of its own, so its root is pulled through
    /// [`HOME_ENV`] — `~/.gemini/…` then resolves inside the seat root, not the operator's home.
    /// Quiet flags set on top.
    Agy,
    Other,
}

impl SeatCli {
    /// The CLI a binary spelling names. `claude`, `/usr/local/bin/claude`, `claude.exe`,
    /// `claude.cmd` are all claude; `claude-code-wrapper` and `pi-acp` are `Other` (a bridge is
    /// not the CLI it carries — callers judge the SEAT binary, never the bridge).
    pub fn from_binary(bin: &str) -> Self {
        let Some(stem) = std::path::Path::new(bin)
            .file_stem()
            .and_then(|s| s.to_str())
        else {
            return SeatCli::Other;
        };
        let is = |name: &str| {
            if cfg!(windows) {
                stem.eq_ignore_ascii_case(name)
            } else {
                stem == name
            }
        };
        if is("claude") {
            SeatCli::Claude
        } else if is("codex") {
            SeatCli::Codex
        } else if is("pi") {
            SeatCli::Pi
        } else if is("copilot") {
            SeatCli::Copilot
        } else if is("opencode") {
            SeatCli::Opencode
        } else if is("agy") {
            SeatCli::Agy
        } else {
            SeatCli::Other
        }
    }

    /// The seat root's directory name under the worker home base (`<base>/<name>`) — the built-in
    /// seat's registry key. `None` for a CLI with no known configuration home.
    pub fn root_name(self) -> Option<&'static str> {
        match self {
            SeatCli::Claude => Some("claude"),
            SeatCli::Codex => Some("codex"),
            SeatCli::Pi => Some("pi"),
            SeatCli::Copilot => Some("copilot"),
            SeatCli::Opencode => Some("opencode"),
            SeatCli::Agy => Some("agy"),
            SeatCli::Other => None,
        }
    }
}

/// One seat spawn's configuration decision — the [`SeatCli`]-aware generalisation of
/// [`CarrierClaudeConfig`] (core#410). Resolved by [`seat_config_for`]; applied by
/// [`SeatConfig::apply`] AFTER `hardened()`, per this module's ordering contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeatConfig {
    /// The operator's [`INHERIT_OPERATOR_CONFIG_ENV`] hatch: the seat runs under the operator's
    /// own configuration — nothing set, nothing stripped. ONE hatch for every seat and CLI.
    Inherit,
    /// Isolated under the worker home.
    Isolated {
        cli: SeatCli,
        /// The seat's root, `<worker home base>/<root_name>` — validated like the claude dir
        /// (absolute, normally spelled, no planted link at any component). `None` for a CLI with
        /// no known configuration home at all.
        root: Option<std::path::PathBuf>,
        /// The variables SET, in order: the CLI's own configuration-home variable(s) — or, for a
        /// CLI that publishes none, [`HOME_ENV`] — pointing into `root`. Empty for a rootless CLI.
        set: Vec<(&'static str, std::path::PathBuf)>,
        /// The [`SEAT_CONFIG_ENV`] variables this seat does NOT read — STRIPPED, so no foreign
        /// CLI's configuration path is ambient in the process.
        strip: Vec<&'static str>,
    },
}

impl SeatConfig {
    /// Apply this decision to `cmd` — AFTER `hardened()`: strip the foreign variables, then set
    /// this seat's own. `Inherit` touches no CLI configuration.
    ///
    /// BOTH variants also set [`CLAUDEAI_MCP_SERVERS_ENV`]` = false` (core#657), and
    /// [`OPENCODE_DISABLE_PROJECT_CONFIG_ENV`]` = 1` with its competing spelling
    /// [`OPENCODE_CONFIG_PROJECT_DISABLE_ENV`] removed (core#914): the inherit hatch keeps the
    /// OPERATOR's configuration, never the repository's.
    ///
    /// BOTH variants apply the remote-write credential fence ([`fence_remote_credentials`],
    /// F-7R2-012): a seat is a creator or an evaluator, never the deliverer, so it runs without
    /// the daemon's `GH_TOKEN`/`GITHUB_TOKEN` and with `gh` aimed at a credential-less config
    /// directory — the inherit hatch keeps the operator's CLI configuration, not their GitHub
    /// login. The deliver tool phase never comes through here.
    pub fn apply(&self, cmd: &mut Command) {
        if let SeatConfig::Isolated {
            cli, set, strip, ..
        } = self
        {
            for key in strip {
                cmd.env_remove(key);
            }
            for (key, value) in set {
                cmd.env(key, value);
            }
            if *cli == SeatCli::Agy {
                // The config home rides in `set` as [`HOME_ENV`]; these only keep the logo and
                // account banner out of the transcript (brief §5).
                cmd.env(AGY_HIDE_LOGO_ENV, "1");
                cmd.env(AGY_HIDE_ACCOUNT_INFO_ENV, "1");
            }
        }
        fence_remote_credentials(cmd);
        // core#657 (F-11): no seat loads the signed-in account's claude.ai MCP connectors — both
        // variants, like the credential fence: the hatch inherits the operator's configuration,
        // never an ungoverned tool channel. Harmless to a CLI that does not read it.
        cmd.env(CLAUDEAI_MCP_SERVERS_ENV, "false");
        // core#914: no seat loads the repository's own opencode configuration — both variants,
        // like the connector switch above. The 2.x alias is read first, so it is removed rather
        // than left to override the value set here.
        cmd.env_remove(OPENCODE_CONFIG_PROJECT_DISABLE_ENV);
        cmd.env(OPENCODE_DISABLE_PROJECT_CONFIG_ENV, "1");
    }

    /// The seat root this decision runs the CLI under, when isolated with a known root.
    pub fn root(&self) -> Option<&std::path::Path> {
        match self {
            SeatConfig::Isolated {
                root: Some(root), ..
            } => Some(root.as_path()),
            _ => None,
        }
    }

    /// The claude configuration directory this decision sets — `Some` only for an isolated
    /// CLAUDE seat (the per-session settings file is written there).
    pub fn claude_dir(&self) -> Option<&std::path::Path> {
        match self {
            SeatConfig::Isolated {
                cli: SeatCli::Claude,
                root: Some(root),
                ..
            } => Some(root.as_path()),
            _ => None,
        }
    }

    /// Create every directory this seat is pointed at (the root and each `set` target), PRIVATE
    /// (0700 on unix) and no-follow checked at every component first — a CLI handed a variable
    /// naming a missing directory may refuse to start (codex) or fall back to its default home
    /// (the very leak this closes). Privacy is ENFORCED on an existing directory too, not only
    /// granted at creation (Copilot, #426): a root that pre-existed at 0755 is made 0700.
    /// Idempotent; `Inherit` and a rootless seat are no-ops. Claude's home is ALSO re-sanitized on
    /// every ACP spawn (`wicked-core::acp_runner`); that stays there — this guarantees existence
    /// and privacy.
    pub fn ensure_dirs(&self) -> anyhow::Result<()> {
        for dir in self.owned_dirs() {
            ensure_private_dir(&dir)
                .map_err(|e| anyhow::anyhow!("seat config root {}: {e}", dir.display()))?;
        }
        Ok(())
    }

    /// Every directory the CLI will actually READ under this decision: the root, each `set`
    /// target — and the APP directories the CLI itself creates beneath them, which is where the
    /// credentials land. For opencode, `<base>/opencode` under each XDG base (its config,
    /// `auth.json` and state); checking only the XDG parents left a pre-planted
    /// `<root>/data/opencode` link undetected (Copilot, #426). For agy, the `.gemini` tree under
    /// its home: the SAME defect, one CLI later — a `set` of `[(HOME, root)]` owns `<base>/agy`
    /// and nothing else, so `.gemini` is not a component of any owned path,
    /// [`refuse_symlinked_home`] never runs over it, and a link planted at `<base>/agy/.gemini`
    /// aimed at the operator's own is followed: the seat reads their `antigravity-oauth-token` and
    /// their always-proceed `toolPermission` while the redirect reads as applied.
    ///
    /// The agy list is what agy 1.2.8 was OBSERVED to create under a redirected home, all of it at
    /// 0755 and all of it before the CLI is authenticated: `.gemini`; `.gemini/antigravity-cli`
    /// (the `antigravity-oauth-token`, the `settings.json` carrying `toolPermission`); and
    /// `.gemini/config` (`mcp_config.json` — the seat's MCP tool surface, so a link there is a
    /// tool-surface substitution, not just a settings leak). Each is named in its OWN right rather
    /// than relying on the deepest: `refuse_symlinked_home` walks every component, but privacy is
    /// enforced on the LEAF of each owned path, so an unnamed `.gemini` that already exists at
    /// agy's 0755 would keep it and hold an OAuth token world-readable.
    pub fn owned_dirs(&self) -> Vec<std::path::PathBuf> {
        let SeatConfig::Isolated { cli, root, set, .. } = self else {
            return Vec::new();
        };
        let mut dirs: Vec<std::path::PathBuf> = root.iter().cloned().collect();
        for (_, dir) in set {
            dirs.push(dir.clone());
            if *cli == SeatCli::Opencode {
                dirs.push(dir.join("opencode"));
            }
            if *cli == SeatCli::Agy {
                let gemini = dir.join(".gemini");
                dirs.push(gemini.join("antigravity-cli"));
                dirs.push(gemini.join("config"));
                dirs.push(gemini);
            }
        }
        dirs
    }
}

/// Create `dir` private (0700 on unix) if absent — and MAKE it private if it exists — never through
/// a plantable symlink at any component ([`refuse_symlinked_home`]). Refuses a relative path: every
/// consumer would resolve it against its own working directory (the rule the worker home has).
/// Shared by the seat roots and by wicked-core's chat scratch roots, so "a private engine-owned
/// directory" is spelled once.
pub fn ensure_private_dir(dir: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::Context;
    if !dir.is_absolute() {
        anyhow::bail!(
            "{} is a relative path; an engine-owned directory must be absolute",
            dir.display()
        );
    }
    refuse_symlinked_home(dir)?;
    if !dir.is_dir() {
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(dir)
            .with_context(|| format!("could not create {}", dir.display()))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("could not make {} private", dir.display()))?;
    }
    Ok(())
}

/// (core#591) The separator between a seat's CLI key and its INSTANCE suffix in a roster key:
/// `claude#2` is a SECOND instance of the `claude` CLI, `claude` is the first. A key with no
/// separator names the CLI itself, so every roster written before #591 reads exactly as it did.
///
/// The model key is a PREFIX of the instance key rather than a second roster field. That is what
/// makes the mapping total (every seat key has a CLI key, including an operator's own `myclaude`)
/// and what makes [`seat_instance_root_name`] injective — two different instance keys can never
/// resolve to one configuration home, which would silently merge two seats' credential stores.
pub const SEAT_INSTANCE_SEP: char = '#';

/// The CLI (MODEL) key a seat key names — what a predicate about the MODEL must read (core#591):
/// `"claude#2"` → `"claude"`, `"claude"` → `"claude"`, `"my-claude"` → `"my-claude"`, and a
/// stand-in binding `"claude~1"` → `"claude"` ([`seat_id::family`], DES-STANDIN-001 §3.3).
#[must_use]
pub fn seat_cli_key(seat_key: &str) -> &str {
    seat_id::family(seat_key)
}

/// (DES-STANDIN-001 §3.3) The separator of a STAND-IN binding key: `claude~1` is the first
/// stand-in minted on the `claude` credential, `codex#2~1` the first on `codex#2`. Reserved for the
/// engine: a launch roster key carrying it is refused where a duplicate key is (the launch's
/// distribution, core#591), so no launched run works on a key that reads as a stand-in.
pub const STAND_IN_SEP: char = '~';

/// (DES-STANDIN-001 §3.3) The three identities a seat key names, parsed in this one place.
pub mod seat_id {
    use super::{SEAT_INSTANCE_SEP, STAND_IN_SEP};

    /// The CLI family (the model key): up to the first `#` or `~`. `codex#2~1` → `codex`.
    #[must_use]
    pub fn family(key: &str) -> &str {
        key.split([SEAT_INSTANCE_SEP, STAND_IN_SEP])
            .next()
            .unwrap_or(key)
    }

    /// The credential instance: the key without a stand-in's `~n`. `codex#2~1` → `codex#2`,
    /// `claude~1` → `claude`; a real seat key is its own credential.
    #[must_use]
    pub fn credential(key: &str) -> &str {
        key.split_once(STAND_IN_SEP).map_or(key, |(c, _)| c)
    }

    /// A Studio profile has its own routing key and uses its CLI's existing login.
    pub fn configuration(key: &str) -> &str {
        let key = credential(key);
        if let Some((family, suffix)) = key.split_once(SEAT_INSTANCE_SEP) {
            if matches!(family, "claude" | "codex" | "copilot" | "opencode" | "pi")
                && suffix.strip_prefix("studio_").is_some_and(|id| {
                    id.len() == 32
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
            {
                return family;
            }
        }
        key
    }

    /// Whether `key` has the reserved stand-in syntax (a `~`). Syntax only: whether the engine
    /// minted it, and whether the binding is valid, are its admission's and resolution's checks.
    #[must_use]
    pub fn is_stand_in(key: &str) -> bool {
        key.contains(STAND_IN_SEP)
    }
}

/// The INSTANCE suffix of a seat key (core#591), `None` when the key names the CLI's only
/// instance: `"claude#2"` → `Some("2")`, `"claude"` → `None`, `"claude#"` → `Some("")` (refused
/// downstream by [`seat_instance_root_name`], never silently treated as the base seat).
#[must_use]
pub fn seat_instance_suffix(seat_key: &str) -> Option<&str> {
    seat_key.split_once(SEAT_INSTANCE_SEP).map(|(_, s)| s)
}

/// The root-name BASE an instance suffix is appended to (core#595). The CLI comes from the binary
/// and the instance from the key, so the key's CLI prefix decides it:
///
/// - the prefix IS the CLI's root name (`claude#2` running `claude`) → `claude` → `claude-2`;
/// - an operator alias (`my-claude#2` running `claude`) → `claude-my-claude` → `claude-my-claude-2`.
///
/// Injective, so two seat keys never share one configuration home: a plain instance suffix is
/// `[a-z0-9_]+` (no `-`), so a plain root has exactly one `-` after the CLI name and an alias
/// root at least two; distinct aliases differ in the prefix, split off at the last `-`. The alias
/// is `[a-z0-9_-]+` and nothing else: lowercase so a case-insensitive filesystem cannot fold two
/// keys together, and no separators, so it cannot re-aim the root. An empty alias (`#2`) is
/// refused. Keys without a suffix are unaffected: they name the CLI's only instance.
fn instance_root_base(
    root_name: &str,
    seat_key: &str,
    suffix: Option<&str>,
) -> anyhow::Result<String> {
    let prefix = seat_cli_key(seat_key);
    if suffix.is_none() || prefix == root_name {
        return Ok(root_name.to_string());
    }
    if prefix.is_empty()
        || !prefix
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        anyhow::bail!(
            "seat key {seat_key:?} runs `{root_name}`, and its name before `{SEAT_INSTANCE_SEP}` is \
             not [a-z0-9_-]+; spell the instance `{root_name}{SEAT_INSTANCE_SEP}<n>` or \
             `<alias>{SEAT_INSTANCE_SEP}<n>` (refused rather than sanitized — two seat keys must \
             never resolve to one configuration home)"
        );
    }
    Ok(format!("{root_name}-{prefix}"))
}

/// The seat root's DIRECTORY NAME for one instance (core#591): `root_name` itself for the CLI's
/// only instance, else `<root_name>-<suffix>` — `claude#2` → `claude-2`.
///
/// The suffix is `[a-z0-9_]+` and nothing else, and an unacceptable one is REFUSED rather than
/// sanitized. Three reasons, all load-bearing:
///
/// 1. A sanitizing map is not injective — `claude#2` and `claude#/2` would both fold to
///    `claude-2`, and two roster seats sharing ONE configuration home is the isolation this
///    resolver exists to provide, silently undone.
/// 2. The suffix arrives on the launch roster, so it is caller-supplied: `..`, `/`, `\` and an
///    empty suffix (`claude#`) are all spellable and all re-aim or collapse the root. No seat
///    root's `root_name` contains `-`, so `<root_name>-<suffix>` can collide with neither another
///    CLI's root nor a bare `root_name`.
/// 3. (core#597) Case-insensitive filesystems (APFS, NTFS by default) fold `claude#A` and
///    `claude#a` onto one directory. Lowercasing would make that collision universal, so an
///    uppercase letter is refused like any other character outside the set.
fn seat_instance_root_name(root_name: &str, suffix: Option<&str>) -> anyhow::Result<String> {
    let Some(suffix) = suffix else {
        return Ok(root_name.to_string());
    };
    // Lowercase only (core#597): on a case-insensitive filesystem (APFS, NTFS by default)
    // `claude#A` and `claude#a` would share one directory.
    if suffix.is_empty()
        || !suffix
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        anyhow::bail!(
            "seat instance suffix {suffix:?} after `{SEAT_INSTANCE_SEP}` is not \
             [a-z0-9_]+; a seat key spells one instance as `{root_name}{SEAT_INSTANCE_SEP}2` \
             (anything else is refused rather than sanitized — two seat keys must never resolve \
             to one configuration home)"
        );
    }
    Ok(format!("{root_name}-{suffix}"))
}

/// The configuration decision for ONE seat spawn of `cli` (core#410) — the CLI's only instance.
/// [`seat_config_for_seat`] is the same decision for a named seat, which may be a SECOND instance
/// of the same CLI (core#591).
pub fn seat_config_for(cli: SeatCli) -> anyhow::Result<SeatConfig> {
    seat_config_for_seat(cli, "")
}

/// The configuration decision for ONE seat spawn of `cli` under roster key `seat_key` (core#410,
/// core#591): `Inherit` under the operator's hatch; else every known CLI gets its own root under
/// the validated worker home base — claude `<base>/claude` (`CLAUDE_CONFIG_DIR`, the dir
/// FINDING-061 introduced), codex `<base>/codex` (`CODEX_HOME`), pi `<base>/pi`
/// (`PI_CODING_AGENT_DIR`), copilot `<base>/copilot` (`COPILOT_HOME`), opencode
/// `<base>/opencode/{config,data,state}` (`XDG_CONFIG_HOME` / `XDG_DATA_HOME` / `XDG_STATE_HOME`),
/// agy `<base>/agy` ([`HOME_ENV`] — it publishes no configuration-home variable, so its hard-coded
/// `~/.gemini/…` paths are moved by moving the home) — and every OTHER seat variable stripped. An
/// unknown CLI is isolated by stripping alone. `Err` is the resolver failing (no home directory, a
/// relative or `..` override, a planted link, an unacceptable instance suffix); callers fail
/// CLOSED, as for claude.
///
/// (core#591) A seat key carrying an INSTANCE suffix — `claude#2` — moves the whole decision to
/// `<base>/claude-2`: every variable above is set against THAT root, so two instances of one CLI
/// read and write two disjoint configuration homes. A key with no suffix (`claude`, and an
/// operator's own `my-claude`) resolves exactly as before. This is a PATH decision and nothing
/// else — it moves where a CLI reads its configuration from; it does not create, move, read or
/// write any credential, and nothing here consults a credential store.
pub fn seat_config_for_seat(cli: SeatCli, seat_key: &str) -> anyhow::Result<SeatConfig> {
    if inherits_operator_config() {
        return Ok(SeatConfig::Inherit);
    }
    seat_config_in(worker_home_base, cli, seat_key)
}

/// [`seat_config_for_seat`] against an explicit worker home base — the pure core, so the root
/// layout and the planted-link refusal are testable without moving the process's own
/// [`WORKER_HOME_ENV`] out from under a parallel test. Does NOT consult the operator's hatch: the
/// caller above does, once.
///
/// The base is resolved LAZILY, and that ordering is load-bearing: a CLI with no configuration
/// home of its own (`SeatCli::Other`) is isolated by stripping alone and must never be refused for
/// a worker home it does not use. A ballot on a non-claude program under a relative
/// `WICKED_WORKER_HOME` is refused the moment this resolves eagerly — it was, until
/// `a_differently_cased_claude_is_not_a_claude_carrier_on_a_case_sensitive_filesystem` and
/// `a_relative_worker_home_refuses_the_claude_ballot_before_spawning` caught it.
///
/// An instance suffix is likewise not validated for a rootless CLI: nothing consumes it there
/// (the decision is identical for every instance), so there is no ambiguity to refuse.
fn seat_config_in(
    base: impl FnOnce() -> anyhow::Result<std::path::PathBuf>,
    cli: SeatCli,
    seat_key: &str,
) -> anyhow::Result<SeatConfig> {
    // (DES-STANDIN-001 §3.3, rev 3 N1) A stand-in runs on its BASE credential: `codex#2~1`
    // resolves `codex#2`'s home, never `codex`'s, and no `~n` suffix reaches the instance root.
    let seat_key = seat_id::configuration(seat_key);
    let Some(name) = cli.root_name() else {
        return Ok(SeatConfig::Isolated {
            cli,
            root: None,
            set: Vec::new(),
            strip: SEAT_CONFIG_ENV.to_vec(),
        });
    };
    let suffix = seat_instance_suffix(seat_key);
    let name = seat_instance_root_name(&instance_root_base(name, seat_key, suffix)?, suffix)?;
    let root = base()?.join(name);
    refuse_symlinked_home(&root)?;
    let set: Vec<(&'static str, std::path::PathBuf)> = match cli {
        SeatCli::Claude => vec![(CLAUDE_CONFIG_DIR_ENV, root.clone())],
        SeatCli::Codex => vec![(CODEX_HOME_ENV, root.clone())],
        SeatCli::Pi => vec![(PI_AGENT_DIR_ENV, root.clone())],
        SeatCli::Copilot => vec![(COPILOT_HOME_ENV, root.clone())],
        SeatCli::Opencode => vec![
            (XDG_CONFIG_HOME_ENV, root.join("config")),
            (XDG_DATA_HOME_ENV, root.join("data")),
            (XDG_STATE_HOME_ENV, root.join("state")),
        ],
        // agy publishes no configuration-home variable, so its root is pulled through the process
        // home: `~/.gemini/antigravity-cli/{antigravity-oauth-token,settings.json}` then resolves
        // INSIDE the seat root. That is the isolation, not a side effect of it — the seat inherits
        // neither the operator's OAuth token nor their `"toolPermission": "always-proceed"`, so it
        // starts unauthenticated and with no global auto-approve, and a seat's auth mode is
        // assertable instead of whatever the operator happened to be signed into. See [`HOME_ENV`]
        // before re-inheriting the operator's home to "fix" a sign-in.
        SeatCli::Agy => vec![(HOME_ENV, root.clone())],
        SeatCli::Other => unreachable!("rootless CLIs returned above"),
    };
    // Every seat variable this seat does not SET is stripped — for opencode that includes its own
    // inline document (`OPENCODE_CONFIG_CONTENT`), extra config file and inline credentials: the
    // ambient operator values do not ride into the process by inheritance. The spawn then re-sets
    // exactly what it intends AFTER `apply` — the seat's registry governance content, or the
    // skills-composed document. Stated limit (independent review, C6): the skills COMPOSITION
    // (`wicked-core::skills_snapshot`, v3.2 §2) still takes the daemon's ambient
    // `OPENCODE_CONFIG_CONTENT` as its base when the registry names none, so a governed opencode
    // unit WITH skills delivery still receives the operator's document through that path; chats,
    // ballots and delivery-less units do not. Composing from the registry value or an empty
    // document is a later change, not this one.
    let strip: Vec<&'static str> = SEAT_CONFIG_ENV
        .iter()
        .copied()
        .filter(|var| !set.iter().any(|(own, _)| own == var))
        .collect();
    Ok(SeatConfig::Isolated {
        cli,
        root: Some(root),
        set,
        strip,
    })
}

/// [`seat_config_for`] judged on the binary a spawn is about to run — the wrapped worker's
/// template binary, the ballot's program, the ACP seat record's `binary` (never the bridge).
pub fn seat_config_for_carrier(carrier_binary: &str) -> anyhow::Result<SeatConfig> {
    seat_config_for_carrier_seat(carrier_binary, "")
}

/// [`seat_config_for_seat`] judged on the binary a spawn is about to run, for the roster seat
/// `seat_key` (core#591). The CLI comes from the BINARY (a bridge is not the CLI it carries) and
/// the instance from the KEY, so `claude#2` running `claude` resolves `<base>/claude-2`.
pub fn seat_config_for_carrier_seat(
    carrier_binary: &str,
    seat_key: &str,
) -> anyhow::Result<SeatConfig> {
    seat_config_for_seat(SeatCli::from_binary(carrier_binary), seat_key)
}

/// TEST-SUPPORT — never call from runtime code. Points [`WORKER_HOME_ENV`] at one per-process
/// temp directory for the REST of the process, so a test that reaches the engine's real ACP
/// spawn path can never mutate the operator's REAL `~/.wicked-worker/claude` — the persistent
/// worker config home the spawn re-sanitizes on every start (settings.json is REWRITTEN and
/// `hooks/`, `plugins/`, `commands/`, `agents/`, `settings.local.json`, `managed-settings.json`
/// are DELETED there). Same disease as the emit-outbox leak (core#311), adjacent organ; armed by
/// the same pre-main block, because `emit::hermetic_test_spool` calls this.
///
/// Idempotent (`OnceLock`) and deliberately NEVER unset — a test that re-aims the variable at
/// its own fixture home must RESTORE it to this armed value afterwards (set-to-armed, not
/// `remove_var`): an unset window would hand a parallel or later real start the operator's home.
/// Returns the armed base dir — every caller in the same process gets the same one. Spawned
/// subprocesses inherit the variable, so arming the test process covers its children.
pub fn hermetic_test_worker_home() -> std::path::PathBuf {
    static ARMED: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    ARMED
        .get_or_init(|| {
            let path = std::env::temp_dir()
                .join(format!("wicked-worker-test-home-{}", std::process::id()));
            // SAFETY: process-global env write, serialized by `OnceLock` and never removed
            // afterwards, so there is no read-during-unset window to race. Pre-main callers
            // (the `#[ctor]` arming blocks) run single-threaded.
            unsafe { std::env::set_var(WORKER_HOME_ENV, &path) };
            path
        })
        .clone()
}

/// Chainable environment hardening for [`Command`].
///
/// Returns `&mut Command` so it composes with the builder style every spawn site already uses:
/// `Command::new(bin).hardened().args(...)`. A free function taking `&mut Command` would have forced
/// each of the ~30 call sites to be restructured, and a migration that requires rewriting the call
/// site is a migration that gets skipped.
pub trait HardenedCommand {
    /// Remove every [`ENGINE_INTERNAL_ENV`] variable from what this child would inherit, and hand
    /// every [`DOMAIN_STORE_PIN_ENV`] pin whose value in this process is a Postgres spec without its
    /// password (core#2174).
    ///
    /// Unconditional by design — it does not check whether the parent actually has them set. Whether
    /// the daemon's environment is clean today is an accident of how the operator started it, and
    /// hardening that only engages when it is already needed is hardening you cannot test.
    fn hardened(&mut self) -> &mut Command;
}

impl HardenedCommand for Command {
    fn hardened(&mut self) -> &mut Command {
        for key in ENGINE_INTERNAL_ENV {
            self.env_remove(key);
        }
        // core#2227: the keys of the local model backends, which crew resolves into the daemon's
        // environment for the in-process engine to read (`key_env`), reach no child.
        for (key, _) in std::env::vars_os() {
            if key
                .to_str()
                .is_some_and(|k| k.starts_with(LOCAL_KEY_ENV_PREFIX))
            {
                self.env_remove(&key);
            }
        }
        // core#2174: a Postgres memory/knowledge/xedge pin without its password. The pin is the
        // command's own value when its site set one (a site that removed it keeps it removed),
        // else the daemon's at spawn.
        for key in DOMAIN_STORE_PIN_ENV {
            let own = self
                .get_envs()
                .find(|(k, _)| *k == std::ffi::OsStr::new(key))
                .map(|(_, v)| v.map(std::ffi::OsStr::to_os_string));
            let value = match own {
                Some(own) => own,
                None => std::env::var_os(key),
            };
            match value.and_then(|v| domain_pin_for_child(&v)) {
                Some(Some(pin)) => self.env(key, pin),
                Some(None) => self.env_remove(key),
                None => self,
            };
        }
        if is_git(self) {
            harden_git(self);
        }
        self
    }
}

/// (core#2227) The prefix of the daemon env variables that hold a local model backend's resolved
/// key (`WICKED_LOCAL_KEY_<NAME>_<digest>`, named by the TOML's `key_env`): read by the engine in
/// this process, inherited by no child.
pub const LOCAL_KEY_ENV_PREFIX: &str = "WICKED_LOCAL_KEY_";

/// (wicked-crew#1843) The daemon's raw Azure DevOps credential: a personal access token, or the
/// service principal crew mints a header from. No git the engine starts needs it (git reads none
/// of them; a push that needs Azure DevOps gets a minted header from the deliver script), and a
/// git passes its environment to every hook, filter and `fsmonitor--daemon` it starts.
pub const ADO_RAW_CREDENTIAL_ENV: &[&str] = &[
    "AZURE_DEVOPS_EXT_PAT",
    "CREW_ADO_TENANT_ID",
    "CREW_ADO_CLIENT_ID",
    "CREW_ADO_CLIENT_SECRET",
];

/// Whether `cmd` runs git itself (`git`, a path to it, `git.exe`), by the last component of its
/// program on either separator.
fn is_git(cmd: &Command) -> bool {
    let program = cmd.get_program().to_string_lossy();
    let name = program.rsplit(['/', '\\']).next().unwrap_or("");
    name.eq_ignore_ascii_case("git") || name.eq_ignore_ascii_case("git.exe")
}

/// The `-c` entry every engine git carries (wicked-crew#1843), in `GIT_CONFIG_PARAMETERS`' quoting.
const FSMONITOR_OFF_PARAMETER: &str = "'core.fsmonitor=false'";

/// (wicked-crew#1843) Every engine git: no raw Azure DevOps credential, and `core.fsmonitor=false`.
/// A host whose global config turns fsmonitor on would otherwise start a `git fsmonitor--daemon`
/// for each worktree the engine reads, carrying the git's environment and outliving the daemon.
///
/// The setting rides `GIT_CONFIG_PARAMETERS`, the channel `git -c` uses: git reads it after every
/// config file AND after the `GIT_CONFIG_COUNT` entries, and within it the last entry wins, so it is
/// APPENDED to what the command would otherwise pass (its own value, else the daemon's). A site
/// that sets its own `GIT_CONFIG_COUNT` entries before or after this keeps them and cannot undo it;
/// only a later `env_remove`/`env_clear` of the variable, or a `-c core.fsmonitor=…` argument, does.
fn harden_git(cmd: &mut Command) {
    for key in ADO_RAW_CREDENTIAL_ENV {
        cmd.env_remove(key);
    }
    let same = |k: &std::ffi::OsStr| {
        if cfg!(windows) {
            k.to_string_lossy()
                .eq_ignore_ascii_case("GIT_CONFIG_PARAMETERS")
        } else {
            k == "GIT_CONFIG_PARAMETERS"
        }
    };
    let current = match cmd.get_envs().find(|(k, _)| same(k)) {
        Some((_, set)) => set.map(std::ffi::OsStr::to_os_string),
        None => std::env::var_os("GIT_CONFIG_PARAMETERS"),
    };
    let mut value = current.unwrap_or_default();
    if !value.to_string_lossy().trim().is_empty() {
        value.push(" ");
    }
    value.push(FSMONITOR_OFF_PARAMETER);
    cmd.env("GIT_CONFIG_PARAMETERS", value);
}

/// Marker documenting where the rule is mechanically enforced.
///
/// The enforcement lives in the root crate (`wicked-core`), not here: it must scan the whole
/// workspace, including this crate and `wicked-council`, and only the root sees all of them. See
/// `wicked_core::spawn_audit`.
pub const fn enforced_by_test() {}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sets process env variables for a test and puts every one back when dropped, a panicking
    /// assertion included, so a failure cannot leak a made-up key into the tests that run after it.
    struct SetEnvForTest(Vec<(String, Option<std::ffi::OsString>)>);

    impl SetEnvForTest {
        fn set(vars: &[(&str, &str)]) -> Self {
            let saved = vars
                .iter()
                .map(|(k, _)| (k.to_string(), std::env::var_os(k)))
                .collect();
            for (k, v) in vars {
                std::env::set_var(k, v);
            }
            Self(saved)
        }
    }

    impl Drop for SetEnvForTest {
        fn drop(&mut self) {
            for (k, v) in self.0.drain(..) {
                match v {
                    Some(v) => std::env::set_var(k, v),
                    None => std::env::remove_var(k),
                }
            }
        }
    }

    /// core#2227: `hardened()` removes every variable with the generated-key prefix and nothing
    /// else. It does NOT remove a `key_env` the operator named freely (`VLLM_API_KEY`): that
    /// residual is core#2253.
    #[test]
    fn hardened_strips_the_local_backend_key_variables_and_nothing_else() {
        let _env = lock_env();
        let name = format!("{LOCAL_KEY_ENV_PREFIX}OLLAMA_0A1B2C3D");
        let _restore = SetEnvForTest::set(&[
            (&name, "made-up-test-value"), // ggignore: a made-up test value
            ("WICKED_LOCAL_KEYBOARD_UNRELATED", "kept"),
        ]);
        let out = Command::new("sh")
            .args(["-c", "printf '%s|%s' \"${WICKED_LOCAL_KEY_OLLAMA_0A1B2C3D-unset}\" \"$WICKED_LOCAL_KEYBOARD_UNRELATED\""])
            .hardened()
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "unset|kept");
    }

    #[test]
    fn hardened_removes_every_engine_internal_variable() {
        // Not a tautology over the const: this asserts the **mechanism**, that `hardened()` actually
        // reaches Command's env map, rather than that the list contains what it contains. The
        // observable proof that the strip works end-to-end (a real child reporting UNSET) lives in
        // `execute_wrapped::tests::no_worker_inherits_an_estate_store_through_the_environment`.
        let mut cmd = Command::new("true");
        for key in ENGINE_INTERNAL_ENV {
            cmd.env(key, "leaked");
        }
        cmd.hardened();

        let surviving: Vec<_> = cmd
            .get_envs()
            .filter(|(_, v)| v.is_some())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        assert!(
            surviving.is_empty(),
            "hardened() left engine-internal variables set: {surviving:?}"
        );
    }

    /// core#2172: a team daemon's store URL (with its password) and crew's auth profile never reach
    /// a child, named here so dropping either from the list fails this test. core#2173: nor does
    /// `PGPASSWORD`, which the engine sets only on a child handed a team graph.
    #[test]
    fn hardened_strips_the_team_store_url_and_the_crew_runtime() {
        let mut cmd = Command::new("true");
        cmd.env(
            "WICKED_STORE_URL",
            "postgres://u:secret@h/db?schema=estate_graph",
        )
        .env("WICKED_RUNTIME", "team")
        .env("PGPASSWORD", "secret");
        cmd.hardened();
        for key in ["WICKED_STORE_URL", "WICKED_RUNTIME", "PGPASSWORD"] {
            assert!(
                cmd.get_envs()
                    .any(|(k, v)| k == std::ffi::OsStr::new(key) && v.is_none()),
                "hardened() must remove {key}"
            );
        }
    }

    /// core#585: an agy seat's isolated `HOME` must not cost it its sanctioned credentials. Every
    /// [`AGY_CREDENTIAL_ENV`] variable survives `hardened()` + the agy seat's `SeatConfig::apply`
    /// (which also sets the isolated home), and none is on any list a strip reads from the daemon's
    /// own environment, so one set on the daemon reaches the seat.
    #[test]
    fn an_agy_seat_keeps_its_api_key_and_vertex_credentials() {
        for key in AGY_CREDENTIAL_ENV {
            assert!(
                !ENGINE_INTERNAL_ENV.contains(key)
                    && !SEAT_CONFIG_ENV.contains(key)
                    && !REMOTE_CREDENTIAL_ENV.contains(key)
                    && !REMOTE_CREDENTIAL_ENV_PREFIXES
                        .iter()
                        .any(|p| key.starts_with(p)),
                "{key} would be stripped from an inherited environment"
            );
        }
        let root = std::env::temp_dir().join(format!("wicked-585-{}", std::process::id()));
        let decision = SeatConfig::Isolated {
            cli: SeatCli::Agy,
            root: Some(root.clone()),
            set: vec![(HOME_ENV, root.clone())],
            strip: SEAT_CONFIG_ENV.to_vec(),
        };
        let mut cmd = Command::new("true");
        for key in AGY_CREDENTIAL_ENV {
            cmd.env(key, "attested");
        }
        cmd.hardened();
        decision.apply(&mut cmd);
        let envs: std::collections::HashMap<String, Option<String>> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        for key in AGY_CREDENTIAL_ENV {
            assert_eq!(
                envs.get(*key),
                Some(&Some("attested".to_string())),
                "{key} reaches the agy seat"
            );
        }
        assert_eq!(
            envs.get(HOME_ENV),
            Some(&Some(root.to_string_lossy().into_owned())),
            "and the home is still the isolated one"
        );
    }

    #[test]
    fn hardened_does_not_disturb_unrelated_variables() {
        // The strip is targeted, not an env_clear(). A worker still needs PATH, HOME and the
        // operator's own CLI credentials to function; clearing wholesale would trade a leak for a
        // different bug (FINDING-047's neighbourhood) and get reverted the first time a run failed.
        let mut cmd = Command::new("true");
        cmd.env("PATH", "/usr/bin");
        cmd.env("WICKED_ESTATE_DB", "/leak");
        cmd.hardened();

        let kept: Vec<_> = cmd
            .get_envs()
            .filter(|(_, v)| v.is_some())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        assert_eq!(kept, vec!["PATH".to_string()]);
    }

    #[test]
    fn a_path_may_still_pass_a_variable_deliberately_after_hardening() {
        // The ordering contract from the module docs. `hardened()` clears; it does not forbid. If
        // this ever failed, every governed run would lose its gate-hook store and deny every tool
        // call — the exact skew filed as core#167.
        let mut cmd = Command::new("true");
        cmd.hardened();
        cmd.env("WICKED_GATE_DB", "/run/store.db");

        let found = cmd
            .get_envs()
            .find(|(k, _)| k.to_string_lossy() == "WICKED_GATE_DB")
            .and_then(|(_, v)| v)
            .map(|v| v.to_string_lossy().into_owned());
        assert_eq!(found.as_deref(), Some("/run/store.db"));
    }

    /// (wicked-crew#1843) An engine git carries no raw Azure DevOps credential and runs with
    /// `core.fsmonitor=false`, appended after the `-c` entries the command already carries.
    #[test]
    fn a_hardened_git_drops_the_ado_credential_and_turns_fsmonitor_off() {
        let envs = |cmd: &Command| -> std::collections::HashMap<String, Option<String>> {
            cmd.get_envs()
                .map(|(k, v)| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.map(|v| v.to_string_lossy().into_owned()),
                    )
                })
                .collect()
        };
        for program in [
            "git",
            "/usr/bin/git",
            "git.exe",
            r"C:\Program Files\Git\cmd\git.exe",
        ] {
            let mut cmd = Command::new(program);
            for key in ADO_RAW_CREDENTIAL_ENV {
                cmd.env(key, "made-up"); // ggignore: a made-up test value
            }
            cmd.env("GIT_CONFIG_PARAMETERS", "'core.fsmonitor=true'");
            cmd.hardened();
            let e = envs(&cmd);
            for key in ADO_RAW_CREDENTIAL_ENV {
                assert_eq!(e.get(*key), Some(&None), "{program}: {key} is removed");
            }
            assert_eq!(
                e["GIT_CONFIG_PARAMETERS"].as_deref(),
                Some("'core.fsmonitor=true' 'core.fsmonitor=false'"),
                "{program}: appended, so it is the entry git reads last"
            );
        }
        // Nothing to append to: the entry alone.
        let mut bare = Command::new("git");
        bare.env_remove("GIT_CONFIG_PARAMETERS").hardened();
        assert_eq!(
            envs(&bare)["GIT_CONFIG_PARAMETERS"].as_deref(),
            Some("'core.fsmonitor=false'")
        );
        // Anything else keeps the credential (the deliver script mints its header from it), and a
        // program merely NAMED like git is not git.
        for program in ["sh", "git.sh", "/usr/bin/gitk", "git-lfs"] {
            let mut other = Command::new(program);
            other.env("AZURE_DEVOPS_EXT_PAT", "made-up"); // ggignore: a made-up test value
            other.hardened();
            let e = envs(&other);
            assert_eq!(
                e["AZURE_DEVOPS_EXT_PAT"].as_deref(),
                Some("made-up"),
                "{program}"
            );
            assert!(!e.contains_key("GIT_CONFIG_PARAMETERS"), "{program}");
        }
    }

    /// (wicked-crew#1843) The same, observed by a real git: fsmonitor reads off over a global
    /// config that turns it on, over an inherited `-c core.fsmonitor=true`, and over a
    /// `GIT_CONFIG_COUNT` entry the site sets after hardening (as an authenticated fetch sets its
    /// header entries); and a command git starts sees no Azure DevOps credential.
    #[cfg(unix)]
    #[test]
    fn a_real_hardened_git_reads_fsmonitor_off_and_passes_no_ado_credential_on() {
        // (core#2249) Serialized with the tests that plant `GIT_CONFIG_*`/`PATH` in the process
        // environment (a child inherits what is not set explicitly), and isolated from the host:
        // its own home, XDG dir and temp dir, so no host config, ownership check or parallel test
        // can reach the git this test observes.
        let _env = lock_env();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("wicked-1843-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let global = dir.join("gitconfig");
        std::fs::write(&global, "[core]\n\tfsmonitor = true\n").unwrap();
        let run = |args: &[&str]| -> String {
            let once = || {
                let mut cmd = Command::new("git");
                cmd.env("GIT_CONFIG_GLOBAL", &global)
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("HOME", &dir)
                    .env("XDG_CONFIG_HOME", &dir)
                    .env("GIT_CONFIG_PARAMETERS", "'core.fsmonitor=true'")
                    .env("AZURE_DEVOPS_EXT_PAT", "made-up") // ggignore: a made-up test value
                    .env("CREW_ADO_CLIENT_SECRET", "made-up") // ggignore: a made-up test value
                    .current_dir(&dir)
                    .hardened()
                    .env("GIT_CONFIG_COUNT", "1")
                    .env("GIT_CONFIG_KEY_0", "core.fsmonitor")
                    .env("GIT_CONFIG_VALUE_0", "true")
                    .args(args);
                let out = cmd.output().expect("git runs");
                (out, cmd)
            };
            let (mut out, mut cmd) = once();
            // A git killed or exiting with nothing on stderr is the host (a signal under CI load),
            // not the hardening under test: one more try; anything with a message is a failure.
            if !out.status.success() && out.stderr.is_empty() {
                (out, cmd) = once();
            }
            assert!(
                out.status.success(),
                "git {args:?} failed: status {:?}; stderr {:?}; stdout {:?}; env {:?}",
                out.status,
                String::from_utf8_lossy(&out.stderr),
                String::from_utf8_lossy(&out.stdout),
                cmd.get_envs()
                    .filter(|(k, _)| !k.to_string_lossy().contains("AZURE")
                        && !k.to_string_lossy().contains("SECRET"))
                    .map(|(k, v)| (
                        k.to_string_lossy().into_owned(),
                        v.map(|v| v.to_string_lossy().into_owned())
                    ))
                    .collect::<Vec<_>>()
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        assert_eq!(run(&["config", "--get", "core.fsmonitor"]), "false");
        // A shell alias is a command git starts with its own environment (as a hook or filter is).
        let probe = run(&[
            "-c",
            "alias.probe=!f() { test -n \"${AZURE_DEVOPS_EXT_PAT+x}\" && echo pat-present || echo pat-absent; test -n \"${CREW_ADO_CLIENT_SECRET+x}\" && echo sp-present || echo sp-absent; }; f",
            "probe",
        ]);
        assert_eq!(probe, "pat-absent\nsp-absent");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The worker-home resolver, over explicit values so no test mutates the process environment:
    /// the override wins outright, else `HOME`, else `USERPROFILE`, else an error — and the claude
    /// seat dir is always `<base>/claude`.
    /// An absolute fixture path spelled for the HOST platform — `is_absolute` needs a drive on
    /// Windows and a leading `/` elsewhere, so one literal cannot serve both.
    fn abs(tail: &str) -> String {
        if cfg!(windows) {
            format!("C:\\{}", tail.replace('/', "\\"))
        } else {
            format!("/{tail}")
        }
    }

    #[test]
    fn the_worker_home_base_resolves_override_then_home_then_userprofile() {
        use std::ffi::OsString;
        use std::path::PathBuf;
        let base = |o: Option<&str>, h: Option<&str>, u: Option<&str>| {
            worker_home_base_from(
                o.map(OsString::from),
                h.map(OsString::from),
                u.map(OsString::from),
            )
        };
        let (worker, home, profile) = (abs("tmp/fresh/worker"), abs("home/op"), abs("Users/op"));
        assert_eq!(
            base(Some(&worker), Some(&home), Some(&profile)).unwrap(),
            PathBuf::from(&worker),
            "WICKED_WORKER_HOME is the base itself, not a parent of it"
        );
        // Both set: the platform's NATIVE spelling wins (USERPROFILE on Windows, HOME elsewhere).
        let native = if cfg!(windows) { &profile } else { &home };
        assert_eq!(
            base(None, Some(&home), Some(&profile)).unwrap(),
            PathBuf::from(native).join(".wicked-worker")
        );
        // Only the other one set: it is the fallback on every platform.
        assert_eq!(
            base(None, None, Some(&profile)).unwrap(),
            PathBuf::from(&profile).join(".wicked-worker")
        );
        assert_eq!(
            base(None, Some(&home), None).unwrap(),
            PathBuf::from(&home).join(".wicked-worker")
        );
        // A Windows host whose HOME is a Git-Bash spelling still resolves through USERPROFILE.
        if cfg!(windows) {
            assert_eq!(
                base(None, Some("/c/Users/op"), Some(&profile)).unwrap(),
                PathBuf::from(&profile).join(".wicked-worker")
            );
        }
        let err = base(None, None, None).expect_err("no home at all must not invent one");
        assert!(err.to_string().contains("HOME"), "{err}");
    }

    /// An empty or relative worker home is a configuration error, refused by the resolver itself
    /// — so the ACP spawn, the ballot spawn and the sign-in command all refuse the SAME way instead
    /// of each resolving `relative/claude` against its own working directory (codex, PR#413).
    #[test]
    fn an_empty_or_relative_worker_home_is_refused_by_every_consumer_at_the_resolver() {
        use std::ffi::OsString;
        let base = |o: Option<&str>, h: Option<&str>| {
            worker_home_base_from(o.map(OsString::from), h.map(OsString::from), None)
        };
        let home = abs("home/op");
        for bad in ["", "relative/worker", "./worker", "worker"] {
            let err = base(Some(bad), Some(&home)).expect_err(bad);
            assert!(
                err.to_string().contains("absolute"),
                "override {bad:?} must be refused as non-absolute: {err}"
            );
            assert!(
                err.to_string().contains(WORKER_HOME_ENV),
                "names the source: {err}"
            );
        }
        // The home directory spelling is held to the same bar.
        let err = base(None, Some("relative-home")).expect_err("relative HOME");
        assert!(err.to_string().contains("absolute"), "{err}");
        assert!(err.to_string().contains("HOME"), "{err}");
        // And a good one still resolves.
        assert!(base(Some(&abs("abs/worker")), None).is_ok());
    }

    /// The carrier test is on the file stem, so the three paths that apply it agree.
    #[test]
    fn binary_is_claude_judges_the_file_stem() {
        for yes in [
            "claude",
            "/usr/local/bin/claude",
            "claude.exe",
            "claude.cmd",
        ] {
            assert!(binary_is_claude(yes), "{yes}");
        }
        // codex r3: the comparison follows the OS's executable lookup — Windows launches
        // `CLAUDE.EXE` / `Claude.cmd` as claude and so must the carrier test; a case-sensitive
        // filesystem does not, so `Claude` stays a different binary there.
        for spelled in ["CLAUDE.EXE", "Claude.cmd", r"C:\Tools\CLAUDE.exe", "Claude"] {
            assert_eq!(
                binary_is_claude(spelled),
                cfg!(windows),
                "{spelled}: case-insensitive on Windows only"
            );
        }
        for no in [
            "codex",
            "pi",
            "copilot",
            "opencode",
            "claude-code-wrapper",
            "claude-agent-acp",
        ] {
            assert!(!binary_is_claude(no), "{no}");
        }
    }

    /// codex r3: on Windows an upper/mixed-case `.exe`/`.cmd` spelling reaches the SAME carrier
    /// decision as `claude` — never `NotClaude` (which would strip the variable from a claude
    /// process and leave it on the operator's home config). Elsewhere it is not claude at all.
    #[test]
    fn a_case_variant_claude_spelling_reaches_the_claude_carrier_decision_on_windows() {
        for spelled in ["CLAUDE.EXE", "Claude.cmd", r"C:\Tools\CLAUDE.exe"] {
            let decision = claude_config_for_carrier(spelled);
            if cfg!(windows) {
                match decision {
                    Ok(CarrierClaudeConfig::NotClaude) => {
                        panic!("{spelled} launches claude on Windows and must be treated as claude")
                    }
                    Ok(CarrierClaudeConfig::Inherit) => assert!(inherits_operator_config()),
                    Ok(CarrierClaudeConfig::Dir(d)) => assert!(d.ends_with("claude"), "{spelled}"),
                    Err(e) => panic!("{spelled}: this host's worker home should resolve: {e}"),
                }
            } else {
                assert_eq!(
                    decision.unwrap(),
                    CarrierClaudeConfig::NotClaude,
                    "{spelled}: exact on a case-sensitive filesystem"
                );
            }
        }
    }

    /// A non-claude carrier gets NO claude configuration path — the decision is made before any
    /// resolver runs, so it holds even where the worker home is unresolvable.
    #[test]
    fn a_non_claude_carrier_gets_no_claude_config_decision_at_all() {
        for other in ["codex", "pi", "copilot", "opencode", "/opt/bin/codex"] {
            assert_eq!(
                claude_config_for_carrier(other).unwrap(),
                CarrierClaudeConfig::NotClaude,
                "{other}"
            );
        }
        // A claude carrier decides between the hatch and a validated dir (whichever this host's
        // environment selects — both are legitimate; neither is `NotClaude`).
        match claude_config_for_carrier("claude") {
            Ok(CarrierClaudeConfig::Inherit) => assert!(inherits_operator_config()),
            Ok(CarrierClaudeConfig::Dir(d)) => {
                assert!(d.is_absolute(), "{}", d.display());
                assert!(d.ends_with("claude"));
            }
            Ok(CarrierClaudeConfig::NotClaude) => panic!("claude is a claude carrier"),
            Err(e) => panic!("this host's worker home should resolve: {e}"),
        }
    }

    /// The no-follow check shared by both spawn paths: a link at the home, or at its parent, is
    /// refused; a real directory and a not-yet-created one pass.
    #[test]
    #[cfg(unix)]
    fn a_symlinked_worker_home_or_parent_is_refused_without_following_it() {
        let scratch = std::env::temp_dir().join(format!(
            "wicked-apps-core-symlink-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let base = scratch.join("worker");
        let operator_like = scratch.join("operator-config");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&operator_like).unwrap();
        // Not created yet: fine (the ACP spawn creates it).
        assert!(refuse_symlinked_home(&base.join("claude")).is_ok());
        // A real directory: fine.
        std::fs::create_dir_all(base.join("real")).unwrap();
        assert!(refuse_symlinked_home(&base.join("real")).is_ok());
        // `<home>/claude -> <operator-like dir>`: refused, and the target is never consulted.
        std::os::unix::fs::symlink(&operator_like, base.join("claude")).unwrap();
        let err = refuse_symlinked_home(&base.join("claude")).expect_err("link at the home");
        assert!(err.to_string().contains("symlink"), "{err}");
        // A link at the PARENT is refused too.
        std::os::unix::fs::symlink(&operator_like, scratch.join("linked-base")).unwrap();
        let err = refuse_symlinked_home(&scratch.join("linked-base").join("claude"))
            .expect_err("link at the parent");
        assert!(err.to_string().contains("symlink"), "{err}");
        // codex r2: a link at an INTERMEDIATE component — two levels above the leaf, where the old
        // leaf+parent check never looked — is refused too, and named.
        std::os::unix::fs::symlink(&operator_like, scratch.join("mid")).unwrap();
        let deep = scratch.join("mid").join("worker").join("claude");
        let err = refuse_symlinked_home(&deep).expect_err("link at an intermediate component");
        assert!(err.to_string().contains("symlink"), "{err}");
        assert!(
            err.to_string()
                .contains(&scratch.join("mid").display().to_string()),
            "names the planted component: {err}"
        );
        let _ = std::fs::remove_dir_all(&scratch);
    }

    /// codex r2, PR#413: a `.` or `..` segment is refused at the resolver even though the path
    /// reads as absolute — a `..` re-aims the resolved dir outside the declared base, and each
    /// consumer would otherwise have the kernel resolve it independently.
    #[test]
    fn a_dot_or_dotdot_segment_in_the_worker_home_is_refused() {
        use std::ffi::OsString;
        let home = abs("home/op");
        for bad in [
            abs("home/op/../other"),
            abs("home/./op/worker"),
            abs("home/op/worker/.."),
        ] {
            let err =
                worker_home_base_from(Some(OsString::from(&bad)), None, None).expect_err(&bad);
            assert!(err.to_string().contains("segment"), "{bad}: {err}");
            assert!(err.to_string().contains(WORKER_HOME_ENV), "{bad}: {err}");
        }
        // The home directory spelling is held to the same bar.
        let err = worker_home_base_from(None, Some(OsString::from(abs("home/../op"))), None)
            .expect_err("dotdot in HOME");
        assert!(err.to_string().contains("segment"), "{err}");
        // A plain absolute path — and a leading `.` that is merely part of a NAME — still resolve.
        assert!(worker_home_base_from(Some(OsString::from(&home)), None, None).is_ok());
        assert!(
            worker_home_base_from(
                Some(OsString::from(abs("home/op/.wicked-worker"))),
                None,
                None
            )
            .is_ok(),
            "`.wicked-worker` is a name, not a `.` segment"
        );
    }

    /// The seat dir the ballot sets is exactly `<base>/claude` — the SAME directory the ACP worker
    /// spawn ensures (`wicked-core::acp_runner::worker_config_home`, pinned to this resolver by
    /// its own test) and the roster's claude sign-in command names.
    #[test]
    fn the_claude_seat_dir_is_the_worker_home_base_joined_with_claude() {
        let base = worker_home_base().expect("this process has a home directory");
        assert_eq!(
            worker_claude_config_dir().unwrap(),
            base.join("claude"),
            "one resolver, one directory"
        );
    }

    // ── core#410: per-seat configuration roots ───────────────────────────────────────────────

    /// The seat CLI is judged on the file STEM, like the claude carrier test — and a BRIDGE
    /// (`pi-acp`, `codex-acp`, `claude-agent-acp`) is never mistaken for the CLI it carries.
    #[test]
    fn the_seat_cli_is_judged_on_the_file_stem_and_never_on_a_bridge() {
        use SeatCli::*;
        for (bin, cli) in [
            ("claude", Claude),
            ("/usr/local/bin/claude", Claude),
            ("claude.exe", Claude),
            ("codex", Codex),
            ("/opt/homebrew/bin/codex", Codex),
            ("codex.cmd", Codex),
            ("pi", Pi),
            ("copilot", Copilot),
            ("opencode", Opencode),
            ("agy", Agy),
            ("/Users/op/.local/bin/agy", Agy),
            ("pi-acp", Other),
            ("codex-acp", Other),
            ("claude-agent-acp", Other),
            ("claude-code-wrapper", Other),
            ("", Other),
        ] {
            assert_eq!(SeatCli::from_binary(bin), cli, "{bin:?}");
        }
        // Case follows the OS's executable lookup, exactly as `binary_is_claude` does.
        for spelled in ["CODEX.EXE", "Pi.cmd", "OpenCode"] {
            assert_eq!(
                SeatCli::from_binary(spelled) != Other,
                cfg!(windows),
                "{spelled}"
            );
        }
        // ONE stem judgement: the claude carrier test IS the resolver's claude arm.
        for bin in [
            "claude",
            "Claude",
            "codex",
            "pi",
            "claude-agent-acp",
            "/x/claude.cmd",
        ] {
            assert_eq!(
                binary_is_claude(bin),
                SeatCli::from_binary(bin) == Claude,
                "{bin}"
            );
        }
        assert_eq!(Other.root_name(), None);
        assert_eq!(
            Agy.root_name(),
            Some("agy"),
            "agy has no configuration-home VARIABLE of its own, but it does have a root"
        );
        assert_eq!(Opencode.root_name(), Some("opencode"));
    }

    /// Every known seat gets its OWN root under the worker home base through its OWN
    /// configuration-home variable(s); every FOREIGN seat variable is stripped; the XDG bases are
    /// set for opencode only and never stripped from anyone.
    #[test]
    fn every_known_seat_gets_its_own_root_and_every_foreign_seat_variable_is_stripped() {
        use std::path::PathBuf;
        use SeatCli::*;
        let all = [Claude, Codex, Pi, Copilot, Opencode, Agy, Other];
        if inherits_operator_config() {
            for cli in all {
                assert_eq!(
                    seat_config_for(cli).unwrap(),
                    SeatConfig::Inherit,
                    "{cli:?}"
                );
            }
            return;
        }
        let base = worker_home_base().expect("this process has a home directory");
        let expect = |cli: SeatCli, want: Vec<(&'static str, PathBuf)>| match seat_config_for(cli)
            .unwrap()
        {
            SeatConfig::Isolated {
                cli: got_cli,
                root,
                set,
                strip,
            } => {
                assert_eq!(got_cli, cli);
                assert_eq!(
                    root,
                    Some(base.join(cli.root_name().unwrap())),
                    "{cli:?}: the root is <base>/<name>"
                );
                assert_eq!(
                    set, want,
                    "{cli:?}: its own variable(s), pointing into the root"
                );
                let own: Vec<&str> = set.iter().map(|(k, _)| *k).collect();
                for var in SEAT_CONFIG_ENV {
                    assert_eq!(
                        strip.contains(var),
                        !own.contains(var),
                        "{cli:?}: {var} is stripped iff it is not this seat's own"
                    );
                }
                for xdg in [XDG_CONFIG_HOME_ENV, XDG_DATA_HOME_ENV, XDG_STATE_HOME_ENV] {
                    assert!(
                        !strip.contains(&xdg),
                        "{cli:?}: XDG bases are never stripped"
                    );
                }
            }
            other => panic!("{cli:?}: expected an isolated decision, got {other:?}"),
        };
        expect(Claude, vec![(CLAUDE_CONFIG_DIR_ENV, base.join("claude"))]);
        expect(Codex, vec![(CODEX_HOME_ENV, base.join("codex"))]);
        expect(Pi, vec![(PI_AGENT_DIR_ENV, base.join("pi"))]);
        expect(Copilot, vec![(COPILOT_HOME_ENV, base.join("copilot"))]);
        expect(
            Opencode,
            vec![
                (XDG_CONFIG_HOME_ENV, base.join("opencode").join("config")),
                (XDG_DATA_HOME_ENV, base.join("opencode").join("data")),
                (XDG_STATE_HOME_ENV, base.join("opencode").join("state")),
            ],
        );
        // agy publishes no configuration-home variable, so its root is pulled through the process
        // home — set for agy ONLY, and (being generic, like the XDG bases) never stripped.
        expect(Agy, vec![(HOME_ENV, base.join("agy"))]);
        // An unknown CLI is isolated by stripping alone: nothing of its own to set.
        match seat_config_for(Other).unwrap() {
            SeatConfig::Isolated {
                cli,
                root: None,
                set,
                strip,
            } => {
                assert_eq!(cli, Other);
                assert!(set.is_empty());
                assert_eq!(strip, SEAT_CONFIG_ENV.to_vec());
            }
            other => panic!("Other: expected a rootless isolated decision, got {other:?}"),
        }
        // The claude-only view agrees with the generalisation.
        assert_eq!(
            claude_config_for_carrier("claude").unwrap(),
            CarrierClaudeConfig::Dir(base.join("claude"))
        );
        for foreign in ["codex", "pi", "copilot", "opencode", "agy"] {
            assert_eq!(
                claude_config_for_carrier(foreign).unwrap(),
                CarrierClaudeConfig::NotClaude,
                "{foreign}"
            );
        }
    }

    /// `apply` strips the foreign seat variables and sets the seat's own — after `hardened()`,
    /// over an explicit decision (no environment read), so the mechanism is what is asserted:
    /// a daemon carrying a decoy for EVERY seat variable hands a pi seat exactly one of them.
    /// core#657 (F-11): EVERY seat spawn — both variants, the inherit hatch included — runs with
    /// the claude CLI's claude.ai-connector off-switch set, so a signed-in worker home cannot hand
    /// a governed worker its account's connectors. Belt and braces with `--strict-mcp-config`,
    /// which already reports connectors as "restricted to explicitly passed config" (claude
    /// 2.1.283); an operator's own `ENABLE_CLAUDEAI_MCP_SERVERS=true` does not survive.
    #[test]
    fn every_seat_spawn_turns_the_claude_ai_connectors_off() {
        for decision in [
            SeatConfig::Inherit,
            SeatConfig::Isolated {
                cli: SeatCli::Claude,
                root: None,
                set: vec![],
                strip: SEAT_CONFIG_ENV.to_vec(),
            },
            SeatConfig::Isolated {
                cli: SeatCli::Opencode,
                root: None,
                set: vec![],
                strip: SEAT_CONFIG_ENV.to_vec(),
            },
        ] {
            let mut cmd = Command::new("true");
            cmd.hardened();
            cmd.env(CLAUDEAI_MCP_SERVERS_ENV, "true");
            decision.apply(&mut cmd);
            let value = cmd
                .get_envs()
                .find(|(k, _)| k.to_string_lossy() == CLAUDEAI_MCP_SERVERS_ENV)
                .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()));
            assert_eq!(value.as_deref(), Some("false"), "{decision:?}");
        }
        assert_eq!(CLAUDEAI_MCP_SERVERS_ENV, "ENABLE_CLAUDEAI_MCP_SERVERS");
    }

    /// core#914: EVERY seat spawn — both variants, the inherit hatch included — runs with
    /// opencode's project-configuration switch on, so a repository's `opencode.json` (its MCP
    /// server commands), `.opencode/` plugins, agents and skills never load on a governed seat.
    /// An operator's `OPENCODE_DISABLE_PROJECT_CONFIG=0` does not survive, and the 2.x alias that
    /// is read FIRST is removed rather than left to switch it back. Mutation: drop either line in
    /// `apply` and this fails.
    #[test]
    fn every_seat_spawn_ignores_the_repositorys_opencode_config() {
        for decision in [
            SeatConfig::Inherit,
            SeatConfig::Isolated {
                cli: SeatCli::Opencode,
                root: None,
                set: vec![],
                strip: SEAT_CONFIG_ENV.to_vec(),
            },
            SeatConfig::Isolated {
                cli: SeatCli::Claude,
                root: None,
                set: vec![],
                strip: SEAT_CONFIG_ENV.to_vec(),
            },
        ] {
            let mut cmd = Command::new("true");
            cmd.hardened();
            cmd.env(OPENCODE_DISABLE_PROJECT_CONFIG_ENV, "0");
            cmd.env(OPENCODE_CONFIG_PROJECT_DISABLE_ENV, "0");
            decision.apply(&mut cmd);
            let value = |key: &str| -> Option<Option<String>> {
                cmd.get_envs()
                    .find(|(k, _)| k.to_string_lossy() == key)
                    .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
            };
            assert_eq!(
                value(OPENCODE_DISABLE_PROJECT_CONFIG_ENV),
                Some(Some("1".to_string())),
                "{decision:?}"
            );
            assert_eq!(
                value(OPENCODE_CONFIG_PROJECT_DISABLE_ENV),
                Some(None),
                "the alias read first is removed: {decision:?}"
            );
        }
        // The spellings opencode reads (2.x `server-process.ts`; 1.17.18 reads the first only).
        assert_eq!(
            OPENCODE_DISABLE_PROJECT_CONFIG_ENV,
            "OPENCODE_DISABLE_PROJECT_CONFIG"
        );
        assert_eq!(
            OPENCODE_CONFIG_PROJECT_DISABLE_ENV,
            "OPENCODE_CONFIG_PROJECT_DISABLE"
        );
    }

    #[test]
    fn apply_strips_every_foreign_seat_variable_and_sets_the_seats_own() {
        use std::path::PathBuf;
        let root = PathBuf::from(abs("worker/pi"));
        let decision = SeatConfig::Isolated {
            cli: SeatCli::Pi,
            root: Some(root.clone()),
            set: vec![(PI_AGENT_DIR_ENV, root.clone())],
            strip: SEAT_CONFIG_ENV
                .iter()
                .copied()
                .filter(|v| *v != PI_AGENT_DIR_ENV)
                .collect(),
        };
        let mut cmd = Command::new("true");
        cmd.hardened();
        for var in SEAT_CONFIG_ENV {
            cmd.env(var, "decoy");
        }
        cmd.env(XDG_CONFIG_HOME_ENV, "operator-xdg");
        decision.apply(&mut cmd);
        let value = |key: &str| -> Option<Option<String>> {
            cmd.get_envs()
                .find(|(k, _)| k.to_string_lossy() == key)
                .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        assert_eq!(
            value(PI_AGENT_DIR_ENV),
            Some(Some(root.to_string_lossy().into_owned())),
            "the seat's own variable points into its root"
        );
        for var in SEAT_CONFIG_ENV.iter().filter(|v| **v != PI_AGENT_DIR_ENV) {
            assert_eq!(
                value(var),
                Some(None),
                "{var} is removed (not merely left as decoy)"
            );
        }
        assert_eq!(
            value(XDG_CONFIG_HOME_ENV),
            Some(Some("operator-xdg".to_string())),
            "a generic XDG base is left alone on a non-opencode seat"
        );
        // agy: its own home set, every seat variable stripped — and the two quiet flags (no logo,
        // no account banner in the transcript) set; a pi seat gets neither flag.
        let agy_root = PathBuf::from(abs("worker/agy"));
        let mut agy = Command::new("true");
        agy.hardened();
        SeatConfig::Isolated {
            cli: SeatCli::Agy,
            root: Some(agy_root.clone()),
            set: vec![(HOME_ENV, agy_root.clone())],
            strip: SEAT_CONFIG_ENV.to_vec(),
        }
        .apply(&mut agy);
        let flag = |c: &Command, key: &str| -> Option<Option<String>> {
            c.get_envs()
                .find(|(k, _)| k.to_string_lossy() == key)
                .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        assert_eq!(
            flag(&agy, HOME_ENV),
            Some(Some(agy_root.to_string_lossy().into_owned())),
            "an agy seat's home is its own root"
        );
        assert_eq!(flag(&agy, AGY_HIDE_LOGO_ENV), Some(Some("1".to_string())));
        assert_eq!(
            flag(&agy, AGY_HIDE_ACCOUNT_INFO_ENV),
            Some(Some("1".to_string()))
        );
        assert_eq!(
            flag(&cmd, AGY_HIDE_LOGO_ENV),
            None,
            "a pi seat gets no agy flag"
        );
        // `Inherit` touches nothing at all (hardened first, like every spawn site — the strip
        // there is the engine's own variables, never a seat's).
        let mut untouched = Command::new("true");
        untouched.hardened();
        untouched.env(CODEX_HOME_ENV, "decoy");
        SeatConfig::Inherit.apply(&mut untouched);
        assert_eq!(
            untouched
                .get_envs()
                .find(|(k, _)| k.to_string_lossy() == CODEX_HOME_ENV)
                .and_then(|(_, v)| v)
                .map(|v| v.to_string_lossy().into_owned()),
            Some("decoy".to_string())
        );
    }

    /// `ensure_dirs` creates every target private (0700) and refuses a planted link — the same
    /// no-follow discipline as the claude home, now for every seat root.
    #[test]
    #[cfg(unix)]
    fn ensure_dirs_creates_every_seat_target_private_and_refuses_a_planted_link() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = std::env::temp_dir().join(format!(
            "wicked-apps-core-seat-dirs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let root = scratch.join("worker").join("opencode");
        let decision = SeatConfig::Isolated {
            cli: SeatCli::Opencode,
            root: Some(root.clone()),
            set: vec![
                (XDG_CONFIG_HOME_ENV, root.join("config")),
                (XDG_DATA_HOME_ENV, root.join("data")),
                (XDG_STATE_HOME_ENV, root.join("state")),
            ],
            strip: SEAT_CONFIG_ENV.to_vec(),
        };
        // A pre-existing, too-open root is made private, not left as found (Copilot, #426).
        std::fs::create_dir_all(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        decision.ensure_dirs().expect("creates the tree");
        decision.ensure_dirs().expect("idempotent");
        for dir in [
            &root,
            &root.join("config"),
            &root.join("data"),
            &root.join("state"),
        ] {
            let meta = std::fs::metadata(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
            assert!(meta.is_dir());
            assert_eq!(
                meta.permissions().mode() & 0o777,
                0o700,
                "{} is private",
                dir.display()
            );
        }
        // opencode's APP directories under the XDG bases are ensured and checked too.
        for app in ["config", "data", "state"] {
            let d = root.join(app).join("opencode");
            assert!(d.is_dir(), "{} is created", d.display());
            assert_eq!(
                std::fs::metadata(&d).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        // A planted link at the APP directory (`<root>/data/opencode -> operator's store`) is
        // refused even though its XDG parent is a real directory (Copilot, #426).
        let other_root = scratch.join("worker2").join("opencode");
        std::fs::create_dir_all(other_root.join("data")).unwrap();
        let operator_store = scratch.join("operator-opencode-data");
        std::fs::create_dir_all(&operator_store).unwrap();
        std::os::unix::fs::symlink(&operator_store, other_root.join("data").join("opencode"))
            .unwrap();
        let planted_app = SeatConfig::Isolated {
            cli: SeatCli::Opencode,
            root: Some(other_root.clone()),
            set: vec![
                (XDG_CONFIG_HOME_ENV, other_root.join("config")),
                (XDG_DATA_HOME_ENV, other_root.join("data")),
                (XDG_STATE_HOME_ENV, other_root.join("state")),
            ],
            strip: Vec::new(),
        };
        let err = planted_app
            .ensure_dirs()
            .expect_err("a planted app-dir link is refused");
        assert!(err.to_string().contains("symlink"), "{err}");
        // A planted link where a seat root should be: refused, never followed.
        let operator_like = scratch.join("operator-codex");
        std::fs::create_dir_all(&operator_like).unwrap();
        let linked = scratch.join("worker").join("codex");
        std::os::unix::fs::symlink(&operator_like, &linked).unwrap();
        let planted = SeatConfig::Isolated {
            cli: SeatCli::Codex,
            root: Some(linked.clone()),
            set: vec![(CODEX_HOME_ENV, linked)],
            strip: Vec::new(),
        };
        let err = planted
            .ensure_dirs()
            .expect_err("a planted link is refused");
        assert!(err.to_string().contains("symlink"), "{err}");
        assert_eq!(SeatConfig::Inherit.ensure_dirs().ok(), Some(()));
        // A relative directory is refused outright — never resolved against a working directory.
        let err = ensure_private_dir(std::path::Path::new("relative/dir")).expect_err("relative");
        assert!(err.to_string().contains("relative"), "{err}");
        let _ = std::fs::remove_dir_all(&scratch);
    }

    /// Moving an agy seat's home is only as good as the directories the engine OWNS under it.
    /// agy 1.2.8, probed live under a redirected home, creates `.gemini`, `.gemini/antigravity-cli`
    /// (its `antigravity-oauth-token` and the `settings.json` carrying `toolPermission`) and
    /// `.gemini/config` (`mcp_config.json`, the seat's MCP tool surface) — all three at **0755**,
    /// all three BEFORE it is authenticated. Owning `<base>/agy` alone left every one of them
    /// unchecked: `.gemini` is not a COMPONENT of any owned path, so a link planted there is never
    /// refused and the seat reads the operator's token straight through it — the exact fallback the
    /// redirect exists to make impossible. Same defect and same fix as opencode's `<xdg>/opencode`
    /// app dirs (Copilot, #426): own the directory the CLI creates, not just its parent. The
    /// refusal itself is [`an_agy_seat_refuses_a_planted_gemini_link`]; this is the creation side.
    #[test]
    #[cfg(unix)]
    fn an_agy_seat_owns_every_directory_agy_creates_under_its_home() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = std::env::temp_dir().join(format!(
            "wicked-apps-core-agy-dirs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let agy_at = |root: &std::path::Path| SeatConfig::Isolated {
            cli: SeatCli::Agy,
            root: Some(root.to_path_buf()),
            set: vec![(HOME_ENV, root.to_path_buf())],
            strip: SEAT_CONFIG_ENV.to_vec(),
        };

        // Every directory agy will write credentials into is created by the ENGINE, private —
        // including a `.gemini` that pre-exists at agy's own 0755, which is made 0700, not left.
        let root = scratch.join("worker").join("agy");
        std::fs::create_dir_all(root.join(".gemini")).unwrap();
        std::fs::set_permissions(root.join(".gemini"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let decision = agy_at(&root);
        decision.ensure_dirs().expect("creates the tree");
        decision.ensure_dirs().expect("idempotent");
        for dir in [
            root.clone(),
            root.join(".gemini"),
            root.join(".gemini").join("antigravity-cli"),
            root.join(".gemini").join("config"),
        ] {
            let meta = std::fs::metadata(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
            assert!(meta.is_dir(), "{} is created", dir.display());
            assert_eq!(
                meta.permissions().mode() & 0o777,
                0o700,
                "{} is private (agy would create it 0755)",
                dir.display()
            );
        }

        let _ = std::fs::remove_dir_all(&scratch);
    }

    /// THE boundary the agy redirect rests on: a link planted where the seat's `.gemini` belongs,
    /// aimed at the operator's real one, must be REFUSED — never followed, never created through.
    /// Owning only `<base>/agy` did not refuse it (`.gemini` is not a component of an owned path),
    /// so the seat read the operator's `antigravity-oauth-token` and their always-proceed
    /// `toolPermission` through the link: the redirect looked applied and isolated nothing. A live
    /// probe under a clean temp home cannot surface this — it is the honest case that passes either
    /// way; only a planted link tests the property an attacker attacks.
    ///
    /// The leak check is a BEFORE/AFTER listing of the operator's directory, not a named path. A
    /// named one cannot fail here: `ensure_dirs` bails on the FIRST owned path it refuses, so only
    /// `.gemini/antigravity-cli` is ever attempted through the link and `.gemini/config` is never
    /// reached — an assertion on either name is green whether the refusal works or not. The listing
    /// fails on ANY entry appearing, whichever path a future ordering attempts first, which is the
    /// state that has to be impossible: a refusal that creates before it validates.
    #[test]
    #[cfg(unix)]
    fn an_agy_seat_refuses_a_planted_gemini_link() {
        // Sorted entry names of a directory — the leak sentinel.
        fn entries(dir: &std::path::Path) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(dir)
                .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
        let scratch = std::env::temp_dir().join(format!(
            "wicked-apps-core-agy-planted-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let agy_at = |root: &std::path::Path| SeatConfig::Isolated {
            cli: SeatCli::Agy,
            root: Some(root.to_path_buf()),
            set: vec![(HOME_ENV, root.to_path_buf())],
            strip: SEAT_CONFIG_ENV.to_vec(),
        };
        // The operator's real `.gemini`, left EMPTY: an entry appearing in it is the leak. (Nothing
        // is pre-created inside — a pre-existing `antigravity-cli` would mask the very directory
        // `ensure_dirs` attempts first, which is how the previous assertion here went blind.)
        let operator_gemini = scratch.join("operator-home").join(".gemini");
        std::fs::create_dir_all(&operator_gemini).unwrap();
        let before = entries(&operator_gemini);
        assert!(before.is_empty(), "the operator's .gemini starts empty");

        let planted_root = scratch.join("worker2").join("agy");
        std::fs::create_dir_all(&planted_root).unwrap();
        std::os::unix::fs::symlink(&operator_gemini, planted_root.join(".gemini")).unwrap();
        let err = agy_at(&planted_root)
            .ensure_dirs()
            .expect_err("a planted .gemini link is refused");
        assert!(err.to_string().contains("symlink"), "{err}");
        assert_eq!(
            entries(&operator_gemini),
            before,
            "nothing was created through the planted link"
        );

        // One level deeper: a real `.gemini` with the CREDENTIAL directory planted inside it. The
        // parent being honest is not enough — `antigravity-cli` is owned in its own right. Its own
        // target, so this planting cannot be masked by (or mask) the one above.
        let operator_credentials = scratch.join("operator-home").join("antigravity-cli");
        std::fs::create_dir_all(&operator_credentials).unwrap();
        let before_credentials = entries(&operator_credentials);
        let deep_root = scratch.join("worker3").join("agy");
        std::fs::create_dir_all(deep_root.join(".gemini")).unwrap();
        std::os::unix::fs::symlink(
            &operator_credentials,
            deep_root.join(".gemini").join("antigravity-cli"),
        )
        .unwrap();
        let err = agy_at(&deep_root)
            .ensure_dirs()
            .expect_err("a planted antigravity-cli link is refused");
        assert!(err.to_string().contains("symlink"), "{err}");
        assert_eq!(
            entries(&operator_credentials),
            before_credentials,
            "nothing was created through the planted credential link"
        );

        let _ = std::fs::remove_dir_all(&scratch);
    }

    /// An agy seat runs under ITS OWN home, never the operator's. agy reads `~/.gemini/…`
    /// (`antigravity-cli/antigravity-oauth-token`, `antigravity-cli/settings.json`) from hard-coded
    /// paths under the process home, so [`HOME_ENV`] is the only lever there is — and the seat
    /// decision has to pull it. The assertion is the MECHANISM, over a command carrying the
    /// operator's home as a decoy: the applied decision must REPLACE it with the seat root, so no
    /// `~/.gemini` read can reach the operator's OAuth token or their `"toolPermission":
    /// "always-proceed"`.
    ///
    /// PLATFORM: that last claim is TRUE ON UNIX ONLY, so it is asserted there only. On Windows `~`
    /// resolves from `USERPROFILE`, which a seat decision does not move ([`HOME_ENV`], stated
    /// residual) — asserting "never inherits the operator's home" there would pass purely because
    /// the test injected its own `HOME` decoy, proving nothing about the variable the CLI reads.
    /// The gap is pinned instead, on EVERY platform: the decision names `HOME` and nothing else.
    #[test]
    fn an_agy_seat_runs_under_its_own_home_not_the_operators() {
        if inherits_operator_config() {
            return; // the operator's explicit hatch: nothing is isolated, by design.
        }
        let base = worker_home_base().expect("this process has a home directory");
        let decision = seat_config_for(SeatCli::Agy).expect("resolves");
        let root = decision
            .root()
            .expect("agy has a seat root of its own")
            .to_path_buf();
        assert_eq!(root, base.join("agy"), "the root is <worker home base>/agy");

        let operator_home = std::path::PathBuf::from(
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .expect("this process has a home directory"),
        );
        let mut cmd = Command::new("true");
        cmd.hardened();
        cmd.env(HOME_ENV, &operator_home); // the decoy the daemon would otherwise pass through
        decision.apply(&mut cmd);
        let value = |key: &str| -> Option<Option<String>> {
            cmd.get_envs()
                .find(|(k, _)| k.to_string_lossy() == key)
                .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        assert_eq!(
            value(HOME_ENV),
            Some(Some(root.to_string_lossy().into_owned())),
            "an agy seat's HOME is its own root"
        );
        // The KNOWN GAP, pinned as a fact rather than left as prose: the decision moves `HOME` and
        // nothing else, so on Windows — where `~` comes from `USERPROFILE` — an agy seat still
        // resolves `~/.gemini` under the operator's profile. This is NOT a property worth having;
        // it is the residual documented on `HOME_ENV`. Closing it means setting `USERPROFILE` too,
        // at which point this assertion fails and sends you to that doc.
        let SeatConfig::Isolated { set, .. } = &decision else {
            panic!("isolated above");
        };
        assert_eq!(
            set.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
            vec![HOME_ENV],
            "agy's decision moves HOME only; USERPROFILE is untouched (Windows residual)"
        );
        #[cfg(unix)]
        {
            // Unix only: here `HOME` IS the variable `~/.gemini` resolves from, so overriding it
            // is the whole boundary — the seat cannot reach the operator's OAuth token or their
            // always-proceed `toolPermission`. On Windows this would assert nothing real.
            assert_ne!(
                value(HOME_ENV),
                Some(Some(operator_home.to_string_lossy().into_owned())),
                "an agy seat never inherits the operator's home"
            );
        }
        // The quiet flags the seat already had are not traded away for the root.
        for flag in [AGY_HIDE_LOGO_ENV, AGY_HIDE_ACCOUNT_INFO_ENV] {
            assert_eq!(value(flag), Some(Some("1".to_string())), "{flag}");
        }
        // HOME is generic, so it is SET for agy only and never stripped from anyone — exactly the
        // rule the XDG bases follow for opencode.
        assert!(
            !SEAT_CONFIG_ENV.contains(&HOME_ENV),
            "HOME is never a stripped seat variable"
        );
        let mut pi = Command::new("true");
        pi.hardened();
        pi.env(HOME_ENV, &operator_home);
        seat_config_for(SeatCli::Pi)
            .expect("resolves")
            .apply(&mut pi);
        assert_eq!(
            pi.get_envs()
                .find(|(k, _)| k.to_string_lossy() == HOME_ENV)
                .and_then(|(_, v)| v)
                .map(|v| v.to_string_lossy().into_owned()),
            Some(operator_home.to_string_lossy().into_owned()),
            "a non-agy seat's home is left exactly as inherited"
        );
    }

    /// F-7R2-012 (wave 6): every seat decision — isolated or the inherit hatch — strips the
    /// remote-write credentials and aims `gh` at the credential-less directory, while the deliver
    /// tool phase (`hardened()` alone, no seat config) keeps the daemon's login.
    #[test]
    fn apply_strips_remote_credentials_and_aims_gh_at_a_credential_less_dir() {
        use std::path::PathBuf;
        let value = |cmd: &Command, key: &str| -> Option<Option<String>> {
            cmd.get_envs()
                .find(|(k, _)| k.to_string_lossy() == key)
                .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        let root = PathBuf::from(abs("worker/codex"));
        for decision in [
            SeatConfig::Inherit,
            SeatConfig::Isolated {
                cli: SeatCli::Codex,
                root: Some(root.clone()),
                set: vec![(CODEX_HOME_ENV, root.clone())],
                strip: vec![],
            },
        ] {
            let mut cmd = Command::new("true");
            cmd.hardened();
            for var in REMOTE_CREDENTIAL_ENV {
                cmd.env(var, "secret");
            }
            decision.apply(&mut cmd);
            for var in REMOTE_CREDENTIAL_ENV {
                // Every planted value is gone — REMOVED, or (for `GIT_CONFIG_COUNT`, which the
                // transport kill re-sets to its own count, and `GIT_SSH_COMMAND`, re-set to the
                // program that does not exist) replaced by the engine's own value.
                assert_ne!(
                    value(&cmd, var),
                    Some(Some("secret".to_string())),
                    "{decision:?}: {var} must not survive as planted"
                );
                if !matches!(*var, "GIT_CONFIG_COUNT" | "GIT_SSH_COMMAND") {
                    assert_eq!(
                        value(&cmd, var),
                        Some(None),
                        "{decision:?}: {var} is REMOVED, not left as a decoy"
                    );
                }
            }
            match value(&cmd, GH_CONFIG_DIR_ENV) {
                Some(Some(dir)) => assert!(
                    dir.ends_with(GH_UNAUTHENTICATED_DIR),
                    "{decision:?}: gh is aimed at the credential-less dir, got {dir}"
                ),
                other => assert!(
                    worker_home_base().is_err(),
                    "{decision:?}: GH_CONFIG_DIR may stay unset only when the worker home base \
                     is unresolvable, got {other:?}"
                ),
            }
        }
        // The deliver tool phase applies no seat config: `hardened()` keeps the daemon's login,
        // and the credential fence is a SEAT rule — never folded into `hardened()`.
        let mut deliver = Command::new("true");
        deliver.env("GH_TOKEN", "daemon-login");
        deliver.hardened();
        assert_eq!(
            value(&deliver, "GH_TOKEN"),
            Some(Some("daemon-login".to_string())),
            "hardened() alone must not strip GH_TOKEN — the deliver phase pushes with it"
        );
        assert!(
            !ENGINE_INTERNAL_ENV
                .iter()
                .any(|v| REMOTE_CREDENTIAL_ENV.contains(v)),
            "the credential fence is applied per seat, not by hardened()"
        );
    }

    /// Serializes the spawn tests that mutate the process environment (`fence_remote_credentials`
    /// enumerates it; the fixtures plant `GIT_CONFIG_KEY_n` / `GIT_CONFIG_GLOBAL`).
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn lock_env() -> std::sync::MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Review of #449, FN-1(b) + r2 R2-1/R2-2: the seat spawn strips the ssh/git credential paths,
    /// re-aims every push at the nopush helper with `-c` precedence, replaces git's ssh with a program
    /// that does not exist, refuses the ssh/git/ext transports, and re-points git's global/system
    /// config at seat-owned files that never include the operator's — while `hardened()` alone
    /// (the deliver tool phase) keeps all of it.
    #[test]
    fn fence_strips_ssh_and_git_credential_paths_and_kills_every_push_transport() {
        let _env = lock_env();
        let value = |cmd: &Command, key: &str| -> Option<Option<String>> {
            cmd.get_envs()
                .find(|(k, _)| k.to_string_lossy() == key)
                .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        let mut cmd = Command::new("true");
        cmd.hardened();
        for var in [
            "SSH_AUTH_SOCK",
            "GIT_SSH_COMMAND",
            "GIT_ASKPASS",
            "GIT_CONFIG_PARAMETERS",
            "GIT_EXEC_PATH",
            // wicked-crew#663: the other providers' tokens and config homes.
            "AZURE_DEVOPS_EXT_PAT",
            "AZURE_CONFIG_DIR",
            "GITLAB_TOKEN",
            "GLAB_TOKEN",
            "GLAB_CONFIG_DIR",
            "SYSTEM_ACCESSTOKEN",
        ] {
            cmd.env(var, "planted");
        }
        // Environment-injected config the daemon might carry (the review's bypass shape) — at
        // an index the engine's own entries never reach.
        std::env::set_var("GIT_CONFIG_KEY_97", "alias.p");
        std::env::set_var("GIT_CONFIG_VALUE_97", "push");
        fence_remote_credentials(&mut cmd);
        std::env::remove_var("GIT_CONFIG_KEY_97");
        std::env::remove_var("GIT_CONFIG_VALUE_97");
        for var in [
            "SSH_AUTH_SOCK",
            "GIT_ASKPASS",
            "GIT_CONFIG_PARAMETERS",
            "GIT_EXEC_PATH",
            "GIT_CONFIG_KEY_97",
            "GIT_CONFIG_VALUE_97",
            "AZURE_DEVOPS_EXT_PAT",
            "AZURE_CONFIG_DIR",
            "GITLAB_TOKEN",
            "GLAB_TOKEN",
            "GLAB_CONFIG_DIR",
            "SYSTEM_ACCESSTOKEN",
        ] {
            assert_eq!(value(&cmd, var), Some(None), "{var} is REMOVED");
        }
        assert_eq!(value(&cmd, "GIT_TERMINAL_PROMPT"), Some(Some("0".into())));
        assert_eq!(value(&cmd, "GIT_CONFIG_NOSYSTEM"), Some(Some("1".into())));
        assert_eq!(
            value(&cmd, "GIT_SSH_COMMAND"),
            Some(Some(NOPUSH_SSH_COMMAND.into())),
            "the seat's ssh is a program that does not exist (R2-2)"
        );
        let count: usize = value(&cmd, "GIT_CONFIG_COUNT")
            .flatten()
            .expect("the transport kill rides GIT_CONFIG_COUNT")
            .parse()
            .unwrap();
        let mut push_kills = 0;
        let mut helper_reset = false;
        let mut ssh_dead = false;
        let mut refused_protocols: Vec<String> = Vec::new();
        for i in 0..count {
            let key = value(&cmd, &format!("GIT_CONFIG_KEY_{i}"))
                .flatten()
                .unwrap();
            let val = value(&cmd, &format!("GIT_CONFIG_VALUE_{i}"))
                .flatten()
                .unwrap();
            if key.to_ascii_lowercase().ends_with(".pushinsteadof") {
                assert_eq!(key, format!("url.{NOPUSH_HELPER}.pushInsteadOf"));
                assert_eq!(val, "", "the empty prefix: every push URL starts with it");
                push_kills += 1;
            }
            if key == "credential.helper" {
                assert!(val.is_empty(), "an empty helper RESETS the list");
                helper_reset = true;
            }
            if key == "core.sshCommand" {
                assert_eq!(val, NOPUSH_SSH_COMMAND);
                ssh_dead = true;
            }
            if let Some(proto) = key
                .strip_prefix("protocol.")
                .and_then(|k| k.strip_suffix(".allow"))
            {
                assert_eq!(val, "never", "{key}");
                refused_protocols.push(proto.to_string());
            }
        }
        assert!(
            ssh_dead,
            "core.sshCommand rides the environment entries too"
        );
        assert_eq!(
            refused_protocols,
            NOPUSH_PROTOCOLS
                .iter()
                .map(|p| p.to_string())
                .collect::<Vec<_>>(),
            "ssh, git and ext are refused outright; https/file/local stay for reads"
        );
        assert_eq!(
            push_kills, 1,
            "one catch-all rewrite re-aims every push (core#1785)"
        );
        assert!(helper_reset);
        if worker_home_base().is_ok() {
            let global = value(&cmd, "GIT_CONFIG_GLOBAL")
                .flatten()
                .expect("global git config re-pointed");
            let system = value(&cmd, "GIT_CONFIG_SYSTEM")
                .flatten()
                .expect("system git config re-pointed");
            assert!(
                global.contains(GH_UNAUTHENTICATED_DIR) && system.contains(GH_UNAUTHENTICATED_DIR)
            );
            let text = std::fs::read_to_string(&global).unwrap();
            assert!(
                text.contains(&format!("[url \"{NOPUSH_HELPER}\"]\n\tpushInsteadOf =\n")),
                "{text}"
            );
            assert!(text.contains("helper =") && text.contains("askPass ="));
            assert!(
                !text.contains("[include]") && !text.contains("includeIf"),
                "the operator's config is COPIED, never included (R2-1): {text}"
            );
            assert!(
                text.contains(&format!("sshCommand = {NOPUSH_SSH_COMMAND}"))
                    && text.contains("[protocol \"ssh\"]\n\tallow = never"),
                "{text}"
            );
        }
        // The deliver tool phase: hardened() alone keeps every one of these.
        let mut deliver = Command::new("true");
        deliver.env("SSH_AUTH_SOCK", "/tmp/agent.sock");
        deliver.env("GIT_SSH_COMMAND", "ssh -i key");
        deliver.hardened();
        assert_eq!(
            value(&deliver, "SSH_AUTH_SOCK"),
            Some(Some("/tmp/agent.sock".into()))
        );
        assert_eq!(
            value(&deliver, "GIT_SSH_COMMAND"),
            Some(Some("ssh -i key".into()))
        );
        assert_eq!(
            value(&deliver, "GIT_CONFIG_COUNT"),
            None,
            "no transport kill on the deliver phase"
        );
    }

    /// Review of #449, r2 R2-1: the seat-owned global file COPIES the operator's identity and
    /// presentation keys and nothing else — no URL rewrite, remote, credential helper, include,
    /// alias, ssh command or template directory crosses, whatever the operator's global config
    /// holds — and the fence entries come LAST, so the seat's `core.sshCommand` is the program
    /// that does not exist even when the operator sets one.
    #[test]
    fn the_seat_gitconfig_copies_identity_keys_only_and_never_includes_the_operator_file() {
        let listed = b"user.name\nOperator\0user.email\nop@example.invalid\0user.signingkey\nABC\0\
core.editor\nvim\0core.sshcommand\nssh -i ~/.ssh/op\0core.askpass\n/usr/bin/askpass\0\
core.hookspath\n/tmp/hooks\0credential.helper\nosxkeychain\0\
credential.https://github.com.helper\n!gh auth git-credential\0\
url.git@github.com:.pushinsteadof\nhttps://github.com/\0url.git@github.com:.insteadof\ngh:\0\
remote.pushdefault\norigin\0alias.p\npush\0include.path\n~/.gitconfig-work\0\
includeif.gitdir:~/w/.path\n~/.gitconfig-w\0init.templatedir\n/tmp/tpl\0init.defaultbranch\nmain\0\
diff.sopsdiffer.textconv\nsops -d\0merge.tool\nvimdiff\0color.ui\nauto\0pull.rebase\ntrue\0\
http.https://example.invalid.sslverify\nfalse\0protocol.ssh.allow\nalways\0ssh.variant\nssh\0\
filter.lfs.smudge\ngit-lfs smudge -- %f\0commit.gpgsign\ntrue\0safe.directory\n*\0\
rebase.autosquash\0";
        let parsed = parse_git_config_list_z(listed);
        assert_eq!(parsed.len(), 28, "{parsed:?}");
        assert!(parsed.contains(&("rebase.autosquash".to_string(), None)));
        let copied: Vec<(String, Option<String>)> = parsed
            .into_iter()
            .filter(|(k, _)| seat_copies_git_config_key(k))
            .collect();
        let keys: Vec<&str> = copied.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            [
                "user.name",
                "user.email",
                "user.signingkey",
                "core.editor",
                "init.defaultbranch",
                "diff.sopsdiffer.textconv",
                "merge.tool",
                "color.ui",
                "pull.rebase",
                "filter.lfs.smudge",
                "commit.gpgsign",
                "safe.directory",
                "rebase.autosquash",
            ],
            "identity, presentation and drivers cross; nothing else does"
        );
        let text = seat_global_git_config(&copied);
        for must in [
            "[user]\n\tname = Operator\n\temail = op@example.invalid\n\tsigningkey = ABC\n",
            "[core]\n\teditor = vim\n",
            "[diff \"sopsdiffer\"]\n\ttextconv = sops -d\n",
            "[filter \"lfs\"]\n\tsmudge = git-lfs smudge -- %f\n",
            "[rebase]\n\tautosquash\n",
            "[init]\n\tdefaultbranch = main\n",
        ] {
            assert!(text.contains(must), "missing {must:?} in:\n{text}");
        }
        for never in [
            "ssh -i",
            "askpass = /usr",
            "hookspath",
            "osxkeychain",
            "gh auth git-credential",
            "github.com",
            "pushinsteadof",
            "insteadof = gh:",
            "pushdefault",
            "[alias]",
            "[include",
            "templatedir",
            "sslverify",
            "allow = always",
            "[ssh]",
        ] {
            assert!(
                !text.contains(never),
                "{never:?} must not cross into:\n{text}"
            );
        }
        // The fence entries are LAST and single-valued keys resolve to the seat's own values.
        let fence_start = text.find(&format!("[url \"{NOPUSH_HELPER}\"]")).unwrap();
        let fence = &text[fence_start..];
        assert!(text[..fence_start].contains("[user]"));
        assert!(fence.contains(&format!(
            "[core]\n\taskPass =\n\tsshCommand = {NOPUSH_SSH_COMMAND}\n"
        )));
        assert!(fence.contains("[credential]\n\thelper =\n"));
        for proto in NOPUSH_PROTOCOLS {
            assert!(fence.contains(&format!("[protocol \"{proto}\"]\n\tallow = never\n")));
        }
        assert!(
            fence.starts_with(&format!("[url \"{NOPUSH_HELPER}\"]\n\tpushInsteadOf =\n[")),
            "one empty-prefix rewrite, written as an empty value (core#1785): {fence}"
        );
        // Values git could not read back literally are quoted and escaped; odd keys are dropped.
        assert_eq!(git_config_value("plain"), "plain");
        assert_eq!(git_config_value("a b"), "a b");
        assert_eq!(git_config_value(" lead"), "\" lead\"");
        assert_eq!(git_config_value("x;y"), "\"x;y\"");
        assert_eq!(git_config_value("q\"b\\n\n"), "\"q\\\"b\\\\n\\n\"");
        assert_eq!(
            git_config_header_and_name("diff.a\"b.command"),
            Some(("[diff \"a\\\"b\"]".to_string(), "command".to_string()))
        );
        assert_eq!(git_config_header_and_name("nodot"), None);
        assert_eq!(git_config_header_and_name("user.1name"), None);
        assert_eq!(git_config_header_and_name("us er.name"), None);
        // Every key the never-list names is refused even when its section is admitted.
        for key in [
            "core.sshCommand",
            "core.askPass",
            "core.hooksPath",
            "core.fsmonitor",
            "init.templateDir",
            "credential.helper",
            "url.x.pushInsteadOf",
            "alias.p",
            "include.path",
            "includeIf.gitdir:x.path",
            "remote.origin.pushurl",
            "branch.main.remote",
            "http.proxy",
            "protocol.allow",
        ] {
            assert!(!seat_copies_git_config_key(key), "{key}");
        }
        for key in [
            "user.name",
            "core.editor",
            "diff.x.command",
            "gpg.format",
            "safe.directory",
        ] {
            assert!(seat_copies_git_config_key(key), "{key}");
        }
    }

    /// Review of #449, FN-1 + r2 R2-1/R2-2: the transport kill HOLDS — a seat-fenced `git push`
    /// fails before any transport is contacted on an ssh remote (URL, `git@host:`, `user@host:`
    /// and bare `host:` scp-like), an https remote the OPERATOR's global config rewrites to ssh
    /// (`url."git@localhost:".pushInsteadOf = https://localhost/`, the reviewer's exp2), a
    /// `file://` remote, an absolute-path remote and (core#1785) a relative-path remote and a name
    /// the repository's own `insteadOf` expands, aliased (`git -c alias.p=push p`) or not,
    /// and a stub `ssh` on `PATH` proves ssh is never reached; the same commands WITHOUT the
    /// fence reach the stub (the operator rewrite is live) and push to the path remote, and
    /// `git fetch` from the path remote still works under the fence.
    #[test]
    fn a_fenced_seat_cannot_push_over_any_transport_while_the_deliver_phase_can() {
        let _env = lock_env();
        let base = std::env::temp_dir().join(format!(
            "wicked-nopush-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let bare = base.join("bare.git");
        let clone = base.join("clone");
        std::fs::create_dir_all(&bare).unwrap();
        std::fs::create_dir_all(&clone).unwrap();
        // The operator's global config: an identity plus the exp2 rewrite that sent a fenced https
        // push to ssh through the seat file's `[include]` (r2, R2-1). Planted through
        // `GIT_CONFIG_GLOBAL` for the fence's identity copy AND the unfenced control.
        let op_global = base.join("operator-gitconfig");
        std::fs::write(
            &op_global,
            "[user]\n\tname = Operator\n\temail = op@example.invalid\n\
             [url \"git@localhost:\"]\n\tpushInsteadOf = https://localhost/\n\
             [credential]\n\thelper = store\n",
        )
        .unwrap();
        let prior_global = std::env::var_os("GIT_CONFIG_GLOBAL");
        std::env::set_var("GIT_CONFIG_GLOBAL", &op_global);
        // A stub `ssh` first on PATH: it records that git reached ssh, then fails the way a
        // refused connection would. Unix only — a `PATH` stub needs a shebang.
        let stub_dir = base.join("stub");
        let marker = base.join("ssh-ran");
        std::fs::create_dir_all(&stub_dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let stub = stub_dir.join("ssh");
            std::fs::write(
                &stub,
                format!(
                    "#!/bin/sh\ntouch '{}'\nexit 255\n",
                    marker.to_string_lossy()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path_with_stub = format!(
            "{}{}{}",
            stub_dir.to_string_lossy(),
            if cfg!(windows) { ";" } else { ":" },
            std::env::var("PATH").unwrap_or_default()
        );
        let ssh_reached = || marker.is_file();
        let reset_ssh = || {
            let _ = std::fs::remove_file(&marker);
        };
        // spawn-audit: test-only fixture spawns; the fence under test is applied to the LAST one.
        let git = |cwd: &std::path::Path, args: &[&str], fenced: bool| -> (bool, String) {
            let mut c = Command::new("git");
            c.hardened();
            c.args(args).current_dir(cwd);
            c.env("GIT_CONFIG_NOSYSTEM", "1");
            c.env("PATH", &path_with_stub);
            c.env("GIT_CONFIG_GLOBAL", &op_global);
            if fenced {
                fence_remote_credentials(&mut c);
            }
            let out = match c.output() {
                Ok(o) => o,
                Err(e) => return (false, format!("spawn: {e}")),
            };
            (
                out.status.success(),
                format!(
                    "{}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                ),
            )
        };
        let restore_global = |prior: &Option<std::ffi::OsString>| match prior {
            Some(v) => std::env::set_var("GIT_CONFIG_GLOBAL", v),
            None => std::env::remove_var("GIT_CONFIG_GLOBAL"),
        };
        if !git(&bare, &["init", "-q", "--bare"], false).0 {
            eprintln!("no usable git on this host — skipping the transport-kill fixture");
            restore_global(&prior_global);
            let _ = std::fs::remove_dir_all(&base);
            return;
        }
        assert!(git(&clone, &["init", "-q"], false).0);
        for (k, v) in [
            ("user.email", "t@example.invalid"),
            ("user.name", "t"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
        ] {
            assert!(git(&clone, &["config", k, v], false).0);
        }
        std::fs::write(clone.join("a.txt"), "a\n").unwrap();
        assert!(git(&clone, &["add", "."], false).0);
        assert!(git(&clone, &["commit", "-qm", "init"], false).0);
        let bare_url = bare.to_string_lossy().replace('\\', "/");
        let remotes = [
            ("sshurl", "ssh://example.invalid/o/r.git".to_string()),
            ("sshuserurl", "ssh://nobody@localhost/o/r.git".to_string()),
            ("scp", "git@example.invalid:o/r.git".to_string()),
            // (r2, R2-2) scp-like with another user, and with no user at all — ssh remotes no
            // URL prefix enumerates; the reviewer's exp1 reached ssh on both.
            ("scpuser", "nobody@localhost:o/r.git".to_string()),
            ("scphost", "localhost:o/r.git".to_string()),
            // (r2, R2-1) https, which the OPERATOR's global config rewrites to `git@localhost:`.
            ("https", "https://localhost/o/r.git".to_string()),
            ("fileurl", format!("file://{bare_url}")),
            ("path", bare_url.clone()),
        ];
        for (name, url) in &remotes {
            assert!(
                git(&clone, &["remote", "add", name, url], false).0,
                "{name}"
            );
        }
        // Under the fence: every push fails on the kill, before any transport is contacted — on
        // the missing `wicked-nopush` helper (core#1785: every push URL is handed to it, scp-like
        // ones included) — and ssh is never reached.
        for (name, _) in &remotes {
            reset_ssh();
            let (ok, out) = git(&clone, &["push", name, "HEAD:refs/heads/main"], true);
            assert!(!ok, "a fenced push to remote {name} must fail: {out}");
            assert!(
                out.contains("wicked-nopush") || out.contains("transport 'ssh' not allowed"),
                "the failure is the fence, not a network error (remote {name}): {out}"
            );
            assert!(!ssh_reached(), "ssh was reached for remote {name}: {out}");
        }
        // core#1785: a RELATIVE path, and a name the repository's own `insteadOf` expands to the
        // bare remote's path — both missed by the old prefix list, both pushed for real on it.
        let base_url = base.to_string_lossy().replace('\\', "/");
        assert!(
            git(
                &clone,
                &["config", &format!("url.{base_url}/.insteadOf"), "zz:"],
                false
            )
            .0
        );
        for (url, branch) in [("../bare.git", "rel"), ("zz:bare.git", "alias")] {
            let (ok, out) = git(
                &clone,
                &["push", url, &format!("HEAD:refs/heads/{branch}")],
                true,
            );
            assert!(
                !ok && out.contains("wicked-nopush"),
                "a fenced push to {url} fails on the kill: {out}"
            );
            let (_, refs) = git(&bare, &["for-each-ref"], false);
            assert!(refs.trim().is_empty(), "nothing landed from {url}: {refs}");
        }
        // The alias spelling the review reproduced: still killed by layer 3.
        let (ok, out) = git(
            &clone,
            &["-c", "alias.p=push", "p", "path", "HEAD:refs/heads/main"],
            true,
        );
        assert!(!ok && out.contains("wicked-nopush"), "{out}");
        // The seat's global config carries the operator's identity but not the rewrite.
        let (ok, out) = git(&clone, &["config", "--global", "--get", "user.name"], true);
        assert!(ok && out.trim() == "Operator", "identity copied: {out}");
        let (ok, out) = git(
            &clone,
            &["config", "--global", "--get-regexp", "^url\\..*insteadof"],
            true,
        );
        assert!(
            !out.contains("localhost"),
            "the operator's pushInsteadOf never crosses (ok={ok}): {out}"
        );
        // Fetch keeps working under the fence (pushInsteadOf never touches fetch).
        let (ok, out) = git(&clone, &["fetch", "path"], true);
        assert!(ok, "a fenced fetch from the path remote works: {out}");
        // Controls WITHOUT the fence (the deliver phase's shape): the operator's rewrite is live
        // and the scp-like remote is an ssh remote — both reach the stub ssh …
        #[cfg(unix)]
        for name in ["https", "scpuser", "scphost"] {
            reset_ssh();
            let (_, out) = git(&clone, &["push", name, "HEAD:refs/heads/main"], false);
            assert!(
                ssh_reached(),
                "the unfenced push to {name} must reach ssh (the fixture's control): {out}"
            );
        }
        reset_ssh();
        // … and the path push lands.
        let (ok, out) = git(&clone, &["push", "path", "HEAD:refs/heads/main"], false);
        assert!(
            ok,
            "the unfenced push to the bare path remote succeeds: {out}"
        );
        let (ok, refs) = git(&bare, &["show-ref", "refs/heads/main"], false);
        assert!(ok && refs.contains("refs/heads/main"), "{refs}");
        restore_global(&prior_global);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// wicked-core#1485: the author and the committer git resolved become git's identity
    /// environment, each role from its own identity, each value exactly as git printed it; a role
    /// with no usable identity (none, a blank name, a control character) gets an EMPTY name, which
    /// git refuses at commit (coord on #1555: never the seat's own identity, silently).
    #[test]
    fn seat_git_identity_env_carries_each_resolved_role_and_refuses_an_unresolved_one() {
        let id = |n: &str, e: &str| GitIdent {
            name: n.into(),
            email: e.into(),
        };
        let author = id("\u{a0}Operator Name\u{a0}", "op@example.invalid");
        let committer = id("Committer", "c@example.invalid");
        assert_eq!(
            seat_git_identity_env(Some(&author), Some(&committer)),
            vec![
                ("GIT_AUTHOR_NAME".into(), "\u{a0}Operator Name\u{a0}".into()),
                ("GIT_AUTHOR_EMAIL".into(), "op@example.invalid".into()),
                ("GIT_COMMITTER_NAME".into(), "Committer".into()),
                ("GIT_COMMITTER_EMAIL".into(), "c@example.invalid".into()),
            ]
        );
        let refused = |role: &str| (format!("GIT_{role}_NAME"), String::new());
        assert_eq!(
            seat_git_identity_env(None, None),
            vec![refused("AUTHOR"), refused("COMMITTER")],
            "no identity: both roles refused"
        );
        assert_eq!(
            seat_git_identity_env(Some(&author), None),
            vec![
                ("GIT_AUTHOR_NAME".into(), "\u{a0}Operator Name\u{a0}".into()),
                ("GIT_AUTHOR_EMAIL".into(), "op@example.invalid".into()),
                refused("COMMITTER"),
            ]
        );
        for bad in [
            "",
            "  ",
            "a\nb",
            "a\u{7}b",
            "\tOperator",
            "Operator\n",
            "\u{0}x",
        ] {
            assert_eq!(
                seat_git_identity_env(Some(&id(bad, "e@x")), Some(&id(bad, "e@x"))),
                vec![refused("AUTHOR"), refused("COMMITTER")],
                "a name {bad:?} is refused"
            );
        }
        // An email carrying a control character is refused; an empty one is git's own `<>`.
        for bad in ["a\nb", "a\u{7}b", "\tx", "\u{0}x"] {
            assert_eq!(
                seat_git_identity_env(Some(&id("ok", bad)), None),
                vec![refused("AUTHOR"), refused("COMMITTER")],
                "an email {bad:?} is refused"
            );
        }
        assert_eq!(seat_git_identity_env(Some(&id("ok", "")), None).len(), 3);
    }

    /// `git var GIT_*_IDENT` lines: `Name <email> <timestamp> <tz>`.
    #[test]
    fn parse_git_ident_reads_what_git_var_prints() {
        assert_eq!(
            parse_git_ident("Ada Lovelace <ada@example.invalid> 1794958359 -0500\n"),
            Some(GitIdent {
                name: "Ada Lovelace".into(),
                email: "ada@example.invalid".into()
            })
        );
        assert_eq!(
            parse_git_ident("Ada <> 1 +0000").map(|i| i.email),
            Some(String::new())
        );
        // wicked-core#1565: Unicode spaces at either end of the name are the name's, not separators.
        assert_eq!(
            parse_git_ident("Operator\u{a0} <op@example.invalid> 1 +0000\n").map(|i| i.name),
            Some("Operator\u{a0}".to_string())
        );
        assert_eq!(
            parse_git_ident("\u{2003}Op\u{2003} <op@example.invalid> 1 +0000").map(|i| i.name),
            Some("\u{2003}Op\u{2003}".to_string())
        );
        assert_eq!(parse_git_ident("no identity here"), None);
        assert_eq!(parse_git_ident(""), None);
    }

    /// Restores the process variables a fixture changes, also when an assertion unwinds.
    #[cfg(unix)]
    struct EnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);

    #[cfg(unix)]
    impl EnvRestore {
        fn take(keys: &[&'static str]) -> Self {
            Self(keys.iter().map(|k| (*k, std::env::var_os(k))).collect())
        }
    }

    #[cfg(unix)]
    impl Drop for EnvRestore {
        fn drop(&mut self) {
            for (k, v) in &self.0 {
                match v {
                    Some(v) => std::env::set_var(k, v),
                    None => std::env::remove_var(k),
                }
            }
        }
    }

    /// wicked-core#1485, from the seat's side: a seat that names ITSELF (`-c user.name=pi`, as the
    /// four wicked-studio#1151 commits did) still commits as the author and the committer the
    /// operator's own git resolves in that worktree — git's precedence, not ours: the global
    /// identity, a repository's own, an `includeIf "gitdir:…"` one, a repository's `author.*` /
    /// `committer.*` (coord on #1555, case a), and `GIT_AUTHOR_*` / `GIT_COMMITTER_*` the daemon
    /// inherited over a configured `user.*` (case b). With no identity at all, the fenced commit is
    /// REFUSED (never `pi <pi@local>`). Unix only: the `includeIf "gitdir:"` case needs a path git
    /// matches as written (Windows canonical paths carry a `\\?\` prefix); the identity rule itself
    /// is platform-free and its unit test runs everywhere.
    #[cfg(unix)]
    #[test]
    fn a_fenced_seats_commits_carry_the_operators_resolved_identity_whatever_the_seat_configures() {
        let _env = lock_env();
        const IDENT_ENV: [&str; 4] = [
            "GIT_AUTHOR_NAME",
            "GIT_AUTHOR_EMAIL",
            "GIT_COMMITTER_NAME",
            "GIT_COMMITTER_EMAIL",
        ];
        let _restore = EnvRestore::take(&[
            "GIT_CONFIG",
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_NOSYSTEM",
            IDENT_ENV[0],
            IDENT_ENV[1],
            IDENT_ENV[2],
            IDENT_ENV[3],
        ]);
        for k in IDENT_ENV {
            std::env::remove_var(k);
        }
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
        let base = std::env::temp_dir().join(format!(
            "wicked-ident-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let base = base.canonicalize().unwrap();
        // spawn-audit: test-only fixture spawns; the fence under test is applied when `fenced`.
        let git = |repo: &std::path::Path, args: &[&str], fenced: bool| -> (bool, String) {
            let mut c = Command::new("git");
            c.hardened();
            c.args(args).current_dir(repo);
            if fenced {
                fence_remote_credentials(&mut c);
            } else {
                // The fixture's own setup: the repository's config, no identity of the daemon's.
                c.env_remove("GIT_CONFIG");
                for k in IDENT_ENV {
                    c.env_remove(k);
                }
            }
            let out = match c.output() {
                Ok(o) => o,
                Err(e) => return (false, format!("spawn: {e}")),
            };
            (
                out.status.success(),
                format!(
                    "{}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                ),
            )
        };
        // One case: the operator's global config and repository config entries, then a fenced
        // seat commit that names itself `pi <pi@local>`. `Ok("author|committer")` when it lands,
        // `Err(git's words)` when it is refused (and then no commit exists).
        let case = |name: &str, global: &str, local: &[(&str, &str)]| -> Result<String, String> {
            let repo = base.join(name);
            std::fs::create_dir_all(&repo).unwrap();
            let global_file = base.join(format!("{name}-gitconfig"));
            std::fs::write(&global_file, global).unwrap();
            std::env::set_var("GIT_CONFIG_GLOBAL", &global_file);
            assert!(git(&repo, &["init", "-q"], false).0, "{name}: init");
            assert!(git(&repo, &["config", "commit.gpgsign", "false"], false).0);
            for (k, v) in local {
                assert!(git(&repo, &["config", k, v], false).0);
            }
            std::fs::write(repo.join("a.txt"), name).unwrap();
            assert!(git(&repo, &["add", "."], true).0);
            let (ok, out) = git(
                &repo,
                &[
                    "-c",
                    "user.name=pi",
                    "-c",
                    "user.email=pi@local",
                    "commit",
                    "-qm",
                    name,
                ],
                true,
            );
            if !ok {
                assert!(
                    !git(&repo, &["rev-parse", "--verify", "-q", "HEAD"], false).0,
                    "{name}: a refused commit made none"
                );
                return Err(out);
            }
            Ok(
                git(&repo, &["log", "-1", "--format=%an <%ae>|%cn <%ce>"], false)
                    .1
                    .trim()
                    .to_string(),
            )
        };
        if !git(&base, &["--version"], false).0 {
            eprintln!("no usable git on this host — skipping the seat identity fixture");
            let _ = std::fs::remove_dir_all(&base);
            return;
        }
        let user = "[user]\n\tname = Operator Name\n\temail = op@example.invalid\n";
        let op = "Operator Name <op@example.invalid>";
        assert_eq!(
            case("global", user, &[]),
            Ok(format!("{op}|{op}")),
            "the global identity, not the seat's own"
        );
        // wicked-core#1565: a trailing no-break space is part of the name; the seat's commit keeps it, as the
        // operator's own `git commit` does.
        assert_eq!(
            case(
                "nbsp",
                "[user]\n\tname = Operator\u{a0}\n\temail = op@example.invalid\n",
                &[]
            ),
            Ok(
                "Operator\u{a0} <op@example.invalid>|Operator\u{a0} <op@example.invalid>"
                    .to_string()
            ),
            "a Unicode space at the end of the name is kept"
        );
        let repo_id = "Repo Identity <repo@example.invalid>";
        assert_eq!(
            case(
                "local",
                user,
                &[
                    ("user.name", "Repo Identity"),
                    ("user.email", "repo@example.invalid")
                ]
            ),
            Ok(format!("{repo_id}|{repo_id}")),
            "the repository's own identity, as the operator's git resolves it there"
        );
        // (a) coord on #1555: a repository's `author.*` / `committer.*` outrank `user.*` in git.
        assert_eq!(
            case(
                "author-committer",
                user,
                &[
                    ("author.name", "Repo Author"),
                    ("author.email", "author@example.invalid"),
                    ("committer.name", "Repo Committer"),
                    ("committer.email", "committer@example.invalid"),
                ]
            ),
            Ok(
                "Repo Author <author@example.invalid>|Repo Committer <committer@example.invalid>"
                    .to_string()
            ),
            "author.* and committer.* each keep their role"
        );
        // A `GIT_CONFIG` the daemon inherited names another identity (or none): `git commit` ignores
        // it, so the fence must too (codex r2).
        for other in ["pi-gitconfig", "/dev/null"] {
            let path = if other.starts_with('/') {
                std::path::PathBuf::from(other)
            } else {
                let p = base.join(other);
                std::fs::write(&p, "[user]\n\tname = pi\n\temail = pi@local\n").unwrap();
                p
            };
            std::env::set_var("GIT_CONFIG", &path);
            assert_eq!(
                case(
                    &format!("gitconfig-env-{}", other.replace('/', "-")),
                    user,
                    &[]
                ),
                Ok(format!("{op}|{op}")),
                "GIT_CONFIG={other} does not select the identity"
            );
            std::env::remove_var("GIT_CONFIG");
        }
        let work_cfg = base.join("work-gitconfig");
        std::fs::write(
            &work_cfg,
            "[user]\n\tname = Work Identity\n\temail = work@example.invalid\n",
        )
        .unwrap();
        let work = "Work Identity <work@example.invalid>";
        assert_eq!(
            case(
                "included",
                &format!(
                    "{user}[includeIf \"gitdir:{}/included/\"]\n\tpath = {}\n",
                    base.to_string_lossy(),
                    work_cfg.to_string_lossy()
                ),
                &[]
            ),
            Ok(format!("{work}|{work}")),
            "an includeIf identity for this worktree"
        );
        // SILENT-OK (coord on #1555): no identity resolves → the fenced commit is refused, never
        // the seat's own `pi <pi@local>`.
        let none = case("none", "[core]\n\teditor = true\n", &[]);
        assert!(
            none.as_ref()
                .is_err_and(|why| why.contains("empty ident name")),
            "no operator identity: the seat's commit is refused: {none:?}"
        );
        // (b) coord on #1555: identities the daemon inherited in its environment outrank a
        // configured `user.*`, author and committer each.
        for (k, v) in [
            ("GIT_AUTHOR_NAME", "Inherited Author"),
            ("GIT_AUTHOR_EMAIL", "ia@example.invalid"),
            ("GIT_COMMITTER_NAME", "Inherited Committer"),
            ("GIT_COMMITTER_EMAIL", "ic@example.invalid"),
        ] {
            std::env::set_var(k, v);
        }
        assert_eq!(
            case("inherited", user, &[]),
            Ok(
                "Inherited Author <ia@example.invalid>|Inherited Committer <ic@example.invalid>"
                    .to_string()
            ),
            "the daemon's inherited identities, over its configured user.*"
        );
        assert_eq!(
            case("inherited-only", "[core]\n\teditor = true\n", &[]),
            Ok(
                "Inherited Author <ia@example.invalid>|Inherited Committer <ic@example.invalid>"
                    .to_string()
            ),
            "an inherited identity with no config stays"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    // ---------------------------------------------------------------------
    // core#591 S2 — the configuration home is keyed on the seat INSTANCE.
    //
    // Every assertion below is a PATH/ENV assertion over a temp base. Nothing here creates,
    // reads, writes or probes a credential store, and nothing launches a CLI.
    // ---------------------------------------------------------------------

    /// A private temp directory for one test, under the process temp dir.
    fn instance_fixture_base(tag: &str) -> std::path::PathBuf {
        let base = std::env::temp_dir().join(format!(
            "wicked-seat-instance-{}-{tag}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("fixture base");
        // macOS spells the process temp dir through the root-owned `/tmp -> /private/tmp` link,
        // which `refuse_symlinked_home` follows by design; resolve it so the fixture's OWN
        // planted link is the only symlink under test.
        std::fs::canonicalize(&base).expect("fixture base resolves")
    }

    /// (core#591) TWO instances of ONE cli get DISTINCT configuration homes, and each CLI's own
    /// configuration-home variable points at ITS OWN root — for every seat that has one.
    ///
    /// The expected roots are written out literally (`claude` / `claude-2`, …), not read back from
    /// the decision under test: the rule is "the instance suffix names a sibling directory", and a
    /// test that asked the resolver what it resolved would pass however it resolved.
    #[test]
    fn a_studio_profile_shares_the_cli_configuration_but_keeps_its_routing_identity() {
        let key = "codex#studio_0123456789abcdef0123456789abcdef";
        assert_eq!(seat_id::credential(key), key);
        assert_eq!(seat_id::family(key), "codex");
        assert_eq!(seat_id::configuration(key), "codex");
        assert_eq!(seat_id::configuration(&format!("{key}~1")), "codex");
        assert_eq!(seat_id::configuration("codex#2~1"), "codex#2");
        assert_eq!(
            seat_id::configuration("codex#studio_other"),
            "codex#studio_other"
        );

        let base = instance_fixture_base("studio-profile");
        let config = |key| seat_config_in(|| Ok(base.clone()), SeatCli::Codex, key).unwrap();
        for profile in [key, "codex#studio_fedcba9876543210fedcba9876543210"] {
            assert!(matches!(
                config(profile),
                SeatConfig::Isolated { root: Some(root), set, .. }
                    if root == base.join("codex") && set == vec![(CODEX_HOME_ENV, root.clone())]
            ));
        }
        assert!(matches!(
            config("codex#2"),
            SeatConfig::Isolated { root: Some(root), .. } if root == base.join("codex-2")
        ));
    }

    #[test]
    fn two_instances_of_one_cli_get_distinct_config_homes() {
        use std::path::PathBuf;
        use SeatCli::*;
        let base = instance_fixture_base("distinct");
        let roots = |cli: SeatCli, key: &str| -> (PathBuf, Vec<(&'static str, PathBuf)>) {
            match seat_config_in(|| Ok(base.clone()), cli, key).expect("resolves") {
                SeatConfig::Isolated {
                    root: Some(root),
                    set,
                    ..
                } => (root, set),
                other => panic!("{cli:?}/{key}: expected an isolated decision, got {other:?}"),
            }
        };
        // Seat, first-instance key, second-instance key, base dir name, and the variables each
        // sets — spelled out, so the assertion does not re-derive anything from the resolver.
        let one = base.join("claude");
        let two = base.join("claude-2");
        assert_ne!(one, two, "the fixture's own two roots differ");
        for (cli, dir, vars) in [
            (Claude, "claude", vec![CLAUDE_CONFIG_DIR_ENV]),
            (Codex, "codex", vec![CODEX_HOME_ENV]),
            (Pi, "pi", vec![PI_AGENT_DIR_ENV]),
            (Copilot, "copilot", vec![COPILOT_HOME_ENV]),
            (Agy, "agy", vec![HOME_ENV]),
            (
                Opencode,
                "opencode",
                vec![XDG_CONFIG_HOME_ENV, XDG_DATA_HOME_ENV, XDG_STATE_HOME_ENV],
            ),
        ] {
            let (first_root, first_set) = roots(cli, dir);
            let (second_root, second_set) = roots(cli, &format!("{dir}#2"));
            assert_eq!(
                first_root,
                base.join(dir),
                "{cli:?}: instance one keeps <base>/{dir}"
            );
            assert_eq!(
                second_root,
                base.join(format!("{dir}-2")),
                "{cli:?}: instance two is <base>/{dir}-2"
            );
            assert_ne!(
                first_root, second_root,
                "{cli:?}: two instances are two configuration homes"
            );
            // …and every variable the seat sets is aimed INSIDE its own instance's root.
            for (set, root) in [(&first_set, &first_root), (&second_set, &second_root)] {
                assert_eq!(
                    set.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
                    vars,
                    "{cli:?}: the variables this seat sets"
                );
                for (var, dir) in set {
                    assert!(
                        dir.starts_with(root),
                        "{cli:?}: {var}={} must sit under {}",
                        dir.display(),
                        root.display()
                    );
                }
            }
            // The two instances' variables never point at the same place — the property the
            // whole seam exists for, asserted on the VALUES, not on the roots they came from.
            for ((var, a), (_, b)) in first_set.iter().zip(second_set.iter()) {
                assert_ne!(
                    a, b,
                    "{cli:?}: {var} must differ between instance one and instance two"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// (core#591) The instance suffix is REFUSED unless it is `[a-z0-9_]+` — never sanitized.
    /// A sanitizing map would fold two roster keys onto one configuration home; a traversal
    /// suffix would re-aim the root out of the worker home entirely. Fail CLOSED, as every other
    /// failure of this resolver does.
    ///
    /// The refused spellings are reachable inputs: the seat key comes from the LAUNCH ROSTER,
    /// which is caller-supplied JSON (wicked-crew's `clis`), not a compiled-in constant.
    #[test]
    fn an_unacceptable_instance_suffix_is_refused_not_sanitized() {
        let base = instance_fixture_base("suffix");
        for bad in [
            "claude#",          // empty suffix
            "claude#..",        // parent traversal
            "claude#../../etc", // traversal out of the worker home
            "claude#a/b",       // a path separator
            "claude#a\\b",      // the Windows separator
            "claude#a b",       // whitespace
            "claude#a-b",       // `-` is the JOINER, so it must not also be legal in a suffix
            "claude#2#3",       // a second separator
            "claude#A", // uppercase: `claude-A` and `claude-a` are one dir on APFS/NTFS (core#597)
        ] {
            let err = seat_config_in(|| Ok(base.clone()), SeatCli::Claude, bad)
                .expect_err("an unacceptable instance suffix must be refused");
            assert!(
                err.to_string().contains("instance suffix"),
                "{bad}: the refusal must name what was wrong: {err}"
            );
        }
        // …and the acceptable spellings resolve to the sibling roots they name.
        for (key, want) in [
            ("claude", "claude"),
            ("claude#2", "claude-2"),
            ("claude#b", "claude-b"),
            ("claude#cheap_2", "claude-cheap_2"),
            // No separator ⇒ no instance: an operator's own key is the CLI's only instance and
            // keeps the root it has had since core#410 (moving it would be the #578 hazard).
            ("my-claude", "claude"),
            // (DES-STANDIN-001 T-R18, rev 3 N1) A stand-in resolves its BASE credential's root:
            // `claude#2~1` is `claude#2`'s home, never `claude`'s, and `2~1` never reaches the
            // instance-suffix validator (which would refuse it).
            ("claude~1", "claude"),
            ("claude#2~1", "claude-2"),
            ("claude#cheap_2~3", "claude-cheap_2"),
        ] {
            let root = seat_config_in(|| Ok(base.clone()), SeatCli::Claude, key)
                .expect("resolves")
                .root()
                .expect("claude has a root")
                .to_path_buf();
            assert_eq!(root, base.join(want), "{key}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// (DES-STANDIN-001 §3.3, core#1881) A stand-in's seat config on the host floor is its BASE's
    /// home: creating it leaves no `~`-named directory anywhere in the worker home, for every CLI
    /// with a home and every binding spelling. (The stand-in's session and memory are kept out of
    /// that shared home by its CLI's own switches, `execute_wrapped::host_stand_in_fresh`.)
    #[test]
    fn a_stand_in_creates_no_tilde_named_directory_in_the_worker_home() {
        let base = std::env::temp_dir().join(format!(
            "wicked-apps-core-stand-in-home-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for cli in [
            SeatCli::Claude,
            SeatCli::Codex,
            SeatCli::Pi,
            SeatCli::Copilot,
            SeatCli::Opencode,
            SeatCli::Agy,
        ] {
            for key in ["x~1", "x#2~1", "x#cheap_2~3"] {
                let config = seat_config_in(|| Ok(base.clone()), cli, key).expect("resolves");
                config.ensure_dirs().expect("creates its base's home");
            }
        }
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(dir).expect("readable").flatten() {
                out.push(e.path());
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    walk(&e.path(), out);
                }
            }
        }
        let mut seen = Vec::new();
        walk(&base, &mut seen);
        assert!(!seen.is_empty(), "the base homes were created");
        let tilde: Vec<_> = seen
            .iter()
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().contains('~'))
            })
            .collect();
        assert!(
            tilde.is_empty(),
            "no `~`-named entry in the worker home: {tilde:?}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// (core#591, guarding #578) `refuse_symlinked_home` still refuses a PLANTED symlink — at an
    /// INSTANCE root exactly as at a base one. The failing state is CONSTRUCTED: the link is
    /// planted at `<base>/claude-2` and aimed at a decoy directory, and the decision is then
    /// resolved. The honest case beside it is the control.
    #[cfg(unix)]
    #[test]
    fn a_planted_symlink_at_an_instance_root_is_still_refused() {
        let base = instance_fixture_base("planted");
        let decoy = base.join("decoy");
        std::fs::create_dir_all(&decoy).expect("decoy");

        // Control FIRST: with nothing planted, both instances resolve.
        seat_config_in(|| Ok(base.clone()), SeatCli::Claude, "claude")
            .expect("the honest base root resolves");
        seat_config_in(|| Ok(base.clone()), SeatCli::Claude, "claude#2")
            .expect("the honest instance root resolves");

        // Now plant the link the refusal exists for, at the INSTANCE root.
        let planted = base.join("claude-2");
        std::os::unix::fs::symlink(&decoy, &planted).expect("plant the link");
        let err = seat_config_in(|| Ok(base.clone()), SeatCli::Claude, "claude#2")
            .expect_err("a planted symlink at an instance root must be refused");
        assert!(
            err.to_string().contains("claude-2"),
            "the refusal names the component it refused: {err}"
        );
        // The refusal is the SEAT's, not the whole base's: instance one is unaffected.
        seat_config_in(|| Ok(base.clone()), SeatCli::Claude, "claude")
            .expect("a link at one instance root does not refuse another");

        // …and an intermediate planted component is refused too — the PR#413 rule, unchanged for
        // instance roots: the base itself reached through a link.
        let via_link = base.join("link-to-base");
        std::os::unix::fs::symlink(&base, &via_link).expect("plant the base link");
        seat_config_in(|| Ok(via_link.clone()), SeatCli::Claude, "claude#3")
            .expect_err("an instance root reached through a planted component is refused");

        let _ = std::fs::remove_dir_all(&base);
    }

    /// (core#591) A CLI with no configuration home of its own is decided WITHOUT resolving the
    /// worker home base — it does not use one, so an unresolvable base must not refuse it.
    ///
    /// This is a REGRESSION pin, not a hypothetical: threading the seat key through
    /// `seat_config_for_carrier` resolved the base eagerly, and every non-claude council ballot
    /// under a relative `WICKED_WORKER_HOME` began failing `SpawnFailed` ("worker config root
    /// unresolvable") — caught by `wicked_council::dispatch`'s
    /// `a_relative_worker_home_refuses_the_claude_ballot_before_spawning` and
    /// `a_differently_cased_claude_is_not_a_claude_carrier_on_a_case_sensitive_filesystem`.
    /// Asserted here, at the resolver, so the ordering is pinned where it is decided.
    /// core#595 review (codex HIGH, then MEDIUM): the CLI comes from the BINARY and the instance
    /// from the KEY. `#2` or `opus#2` running `claude` must not land in `claude#2`'s home, and an
    /// operator alias like `my-claude#2` must still convene, in a home of its own. Expected roots
    /// are fixed strings, not derived from the code under test.
    #[test]
    fn instance_keys_resolve_injectively_and_aliases_get_their_own_home() {
        let base = std::env::temp_dir().join("seat-prefix-check-never-created");
        let root_of = |key: &str| match seat_config_in(|| Ok(base.clone()), SeatCli::Claude, key) {
            Ok(SeatConfig::Isolated { root: Some(r), .. }) => Ok(r
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string()),
            other => Err(format!("{other:?}")),
        };
        for (key, want) in [
            ("claude", "claude"),
            ("claude#2", "claude-2"),
            ("my-claude#2", "claude-my-claude-2"),
            ("opus#2", "claude-opus-2"),
            ("codex#2", "claude-codex-2"),
        ] {
            assert_eq!(root_of(key).as_deref(), Ok(want), "{key:?} running claude");
        }
        for key in ["#2", "Claude#2", "MY-CLAUDE#2", "a/b#2", "..#2", "a.b#2"] {
            assert!(
                root_of(key).is_err(),
                "{key:?} must be refused, not folded: {:?}",
                root_of(key)
            );
        }
    }

    #[test]
    fn a_rootless_cli_is_decided_without_resolving_the_worker_home() {
        let decision = seat_config_in(
            || anyhow::bail!("the base must not be resolved for a rootless cli"),
            SeatCli::Other,
            "whatever#2",
        )
        .expect("a rootless cli is isolated by stripping alone");
        match decision {
            SeatConfig::Isolated {
                cli: SeatCli::Other,
                root: None,
                set,
                strip,
            } => {
                assert!(set.is_empty(), "nothing of its own to set");
                assert_eq!(
                    strip,
                    SEAT_CONFIG_ENV.to_vec(),
                    "every seat variable stripped"
                );
            }
            other => panic!("expected a rootless isolated decision, got {other:?}"),
        }
        // …and a cli that DOES have a root still propagates the base failure.
        seat_config_in(|| anyhow::bail!("unresolvable"), SeatCli::Claude, "claude")
            .expect_err("a seat with a root fails closed when the base is unresolvable");
    }

    /// (DES-STANDIN-001 §3.3, T-R1) One parser, three identities: the family (model), the
    /// credential instance a stand-in runs on, and whether a key is a stand-in at all. A real
    /// seat key is its own credential, so nothing about a real roster reads differently.
    #[test]
    fn a_seat_key_names_its_family_its_credential_and_whether_it_stands_in() {
        use super::seat_id::{credential, family, is_stand_in};
        for (key, fam, cred, stand_in) in [
            ("claude", "claude", "claude", false),
            ("claude#2", "claude", "claude#2", false),
            ("my-claude", "my-claude", "my-claude", false),
            ("claude~1", "claude", "claude", true),
            ("codex#2~1", "codex", "codex#2", true),
            ("codex#2~12", "codex", "codex#2", true),
        ] {
            assert_eq!(family(key), fam, "{key}");
            assert_eq!(credential(key), cred, "{key}");
            assert_eq!(is_stand_in(key), stand_in, "{key}");
        }
    }

    /// (core#591) The seat-key split is total and the joiner is injective: every seat key has a
    /// CLI key, and no two acceptable instance keys name one directory.
    #[test]
    fn a_seat_key_splits_into_a_cli_key_and_an_instance() {
        assert_eq!(seat_cli_key("claude"), "claude");
        assert_eq!(seat_cli_key("claude#2"), "claude");
        // (DES-STANDIN-001 T-R1) A stand-in binding's model is its base's: red before the one
        // parser, which returned `claude~1` whole.
        assert_eq!(seat_cli_key("claude~1"), "claude");
        assert_eq!(seat_cli_key("codex#2~1"), "codex");
        assert_eq!(seat_cli_key("my-claude"), "my-claude");
        assert_eq!(seat_cli_key(""), "");
        assert_eq!(seat_instance_suffix("claude"), None);
        assert_eq!(seat_instance_suffix("claude#2"), Some("2"));
        assert_eq!(seat_instance_suffix("claude#"), Some(""));

        // Injective on the ACCEPTED set: distinct acceptable keys, distinct directory names.
        // `root_name()` never contains `-`, so `<root>-<suffix>` cannot spell another root.
        let mut seen = std::collections::HashSet::new();
        for cli in [
            SeatCli::Claude,
            SeatCli::Codex,
            SeatCli::Pi,
            SeatCli::Copilot,
            SeatCli::Opencode,
            SeatCli::Agy,
        ] {
            let root = cli.root_name().expect("a known seat has a root name");
            assert!(!root.contains('-'), "{root}: the joiner must not be in it");
            for suffix in [None, Some("2"), Some("3"), Some("cheap")] {
                let name = seat_instance_root_name(root, suffix).expect("acceptable");
                assert!(seen.insert(name.clone()), "{name} was produced twice");
            }
        }
    }

    /// (core#597) APFS and NTFS are case-insensitive by default, so `claude#A` and `claude#a`
    /// would name ONE directory there — the two seats would share a configuration home. An
    /// uppercase suffix is REFUSED, never folded: folding would make the two keys collide on
    /// every filesystem instead of only on some.
    #[test]
    fn an_instance_suffix_with_an_uppercase_letter_is_refused_not_folded() {
        for bad in ["A", "Cheap", "x2Y"] {
            let err = seat_instance_root_name("claude", Some(bad))
                .expect_err("an uppercase suffix must be refused")
                .to_string();
            assert!(err.contains("[a-z0-9_]+"), "names the accepted set: {err}");
        }
        assert_eq!(
            seat_instance_root_name("claude", Some("a_2")).expect("lowercase is accepted"),
            "claude-a_2"
        );
    }
}
