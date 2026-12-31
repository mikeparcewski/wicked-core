//! No ambient MCP on a governed worker (core#657, F-11; DES-MCP-TOOLS-001 §6 step 0, slice S0).
//!
//! # The gap
//!
//! A worker seat could load MCP servers the engine never handed it. On claude those came from a
//! repository's `.mcp.json`, a local-scope entry in the worker home's `.claude.json`, and, for a
//! signed-in account, the claude.ai connectors. On opencode they came from the worker home's
//! `opencode.json`, `~/.opencode` or the repository's own config. Their calls reached the ACP
//! permission bridge as `kind: "other"`, which is not write-class, and with no MCP-aware policy the
//! engine allowed them, even in a read-only evaluator phase. So an evaluator could write through an
//! MCP tool, and evaluator ≠ creator did not hold.
//!
//! # The fix: two layers, both fail closed
//!
//! 1. **Nothing ambient loads.** Wrapped claude runs with `--strict-mcp-config` and no MCP config
//!    ([`CLAUDE_STRICT_MCP_ARGS`]). The claude ACP bridge gets the SDK's
//!    `strictMcpConfig: true` on every session, beside the `mcpServers: []` it already sends.
//!    Every seat spawn sets `ENABLE_CLAUDEAI_MCP_SERVERS=false`, the CLI's own connector
//!    off-switch (`wicked_apps_core::spawn::SeatConfig::apply`). opencode has no strict switch, so
//!    its inline config hides every MCP tool ([`opencode_config`]).
//! 2. **Any MCP call that still arrives is denied.** [`is_mcp_call`] recognises one on either
//!    carrier. MCP calls count as write-class, and no MCP server is registered until the broker
//!    lands (DES-MCP-TOOLS-001 S1), so every MCP call is refused, in every phase and on every
//!    posture. Each refusal is recorded: an advisory `mcp-deny:` claim in the decisions log for a
//!    governed unit (`gate_hook::append_mcp_deny`), plus a `workerToolCallDenied` event on a
//!    fenced ACP unit.
//!
//! Measured against the installed CLIs (claude 2.1.283, claude-agent-acp 0.73.0, opencode 1.18.31)
//! with a scripted fake model and a throwaway home. The lane evidence is under
//! `program-2026-09/lanes/p0-657/evidence/`.

use serde_json::Value;
use wicked_apps_core::spawn::SeatCli;

/// Wrapped claude: load MCP servers from `--mcp-config` ONLY, and pass none — the empty MCP
/// config. `--strict-mcp-config` drops the repository's `.mcp.json`, the config home's user- and
/// local-scope entries, plugin servers and, being "restricted to explicitly passed config", the
/// claude.ai connectors. No `--mcp-config` value rides with it on purpose: measured on claude
/// 2.1.283, the flag alone and the flag with `--mcp-config={"mcpServers":{}}` load the same
/// nothing (evidence `b-*-strictonly` vs `b-*-strict`), it is exactly what the Agent SDK sends for
/// an empty `mcpServers`, and a JSON argv value would have to survive Windows `.cmd` quoting.
pub(crate) const CLAUDE_STRICT_MCP_ARGS: [&str; 1] = ["--strict-mcp-config"];

/// (core#660) The MCP off-switches a NON-claude seat's launch carries, so nothing ambient loads
/// on the carriers claude's `--strict-mcp-config` does not cover. Empty for a seat with no MCP
/// (pi) and for claude (whose flags are [`CLAUDE_STRICT_MCP_ARGS`], injected with the rest of its
/// isolation). `seat_root` is the seat's ENGINE-MINTED configuration home
/// (`SeatConfig::Isolated::root`); `None` is the operator-inherit hatch, and the pin then reads the
/// CLI's OWN home instead ([`config_home`]) — the hatch inherits the operator's scopes, never an
/// ungoverned tool channel, so the pin rides every launch. `cwd` is the unit's working directory,
/// which for copilot is a config SOURCE of its own.
///
/// **copilot** (measured on GitHub Copilot CLI 1.0.88): `--disable-builtin-mcps` — copilot ships
/// a built-in `github-mcp-server`, ENABLED by default, which is a GitHub write path the
/// remote-write fence never sees — plus `--disable-mcp-server <name>` for every server named by
/// its config sources (`<COPILOT_HOME>/mcp-config.json`, and the workspace's `.mcp.json` /
/// `.github/mcp.json`, which load once the working directory is trusted). Verified: with
/// `COPILOT_HOME` pointed at a throwaway home holding one server, `copilot mcp list` reads
/// `probe (local)` + `github-mcp-server (http)`, and with these flags it reads
/// `probe (local, disabled)` + `github-mcp-server (http, disabled)`. A name that is not
/// configured is accepted and does nothing.
///
/// **codex** (measured on codex-cli 0.154.0): `-c mcp_servers.<name>.enabled=false` for every
/// server in `<CODEX_HOME>/config.toml`. NOT `-c mcp_servers={}`, which core#660 proposed and
/// which does NOT work: the table MERGES, and `codex mcp list` still reads the ambient server as
/// `enabled`. The per-server form reads `disabled`, and `codex exec … -c mcp_servers.x.enabled=…`
/// is parsed in that position (a bad value is rejected before the model runs). A server whose
/// name is not a bare TOML key REFUSES the launch: the quoted-key override
/// (`mcp_servers."weird name".enabled=false`) replaces the table instead of merging into it and
/// codex then fails to load its own config ("invalid transport"), so there is no override this
/// can emit — and a governed seat that loads an MCP server the engine did not hand it is what
/// this closes. The codex-acp bridge is a different binary that takes no `-c`: its half is
/// [`acp_codex_mcp_refusal`]. Not covered, disclosed: an enterprise-managed codex config source
/// this cannot read.
pub(crate) fn seat_mcp_pin_flags(
    cli: SeatCli,
    seat_root: Option<&std::path::Path>,
    cwd: Option<&std::path::Path>,
) -> Result<Vec<String>, String> {
    match cli {
        SeatCli::Copilot => {
            let mut flags = vec![COPILOT_DISABLE_BUILTIN_MCPS.to_string()];
            let mut sources = vec![config_home(cli, seat_root)?.join(COPILOT_MCP_CONFIG_FILE)];
            if let Some(cwd) = cwd {
                sources.push(cwd.join(".mcp.json"));
                sources.push(cwd.join(".github").join("mcp.json"));
            }
            for source in sources {
                for name in copilot_mcp_server_names(&source)? {
                    flags.push("--disable-mcp-server".to_string());
                    flags.push(name);
                }
            }
            Ok(flags)
        }
        SeatCli::Codex => {
            let mut flags = Vec::new();
            // The seat home AND a trusted project's own `.codex/config.toml` (codex c5-r7: the
            // removed ACP refusal read both; codex merges a trusted project's layer, so a server
            // declared only there is pinned off too).
            let mut sources = vec![config_home(cli, seat_root)?.join("config.toml")];
            if let Some(cwd) = cwd {
                sources.push(cwd.join(".codex").join("config.toml"));
            }
            let mut seen = std::collections::BTreeSet::new();
            for source in sources {
                for name in codex_mcp_server_names(&source)? {
                    if seen.insert(name.clone()) {
                        flags.push("-c".to_string());
                        flags.push(format!("mcp_servers.{name}.enabled=false"));
                    }
                }
            }
            Ok(flags)
        }
        _ => Ok(Vec::new()),
    }
}

/// Return isolation flags and whether ask can be handed to this seat. Codex merges per-key
/// overrides with ambient entries, so any existing `wicked` entry must stay disabled.
pub(crate) fn seat_mcp_pin_flags_with_ask(
    cli: SeatCli,
    seat_root: Option<&std::path::Path>,
    cwd: Option<&std::path::Path>,
    ask_enabled: bool,
) -> Result<(Vec<String>, bool), String> {
    let flags = seat_mcp_pin_flags(cli, seat_root, cwd)?;
    let collision = cli == SeatCli::Codex
        && flags
            .iter()
            .any(|flag| flag == "mcp_servers.wicked.enabled=false");
    Ok((flags, ask_enabled && !collision))
}

/// The configuration home whose MCP config a seat will actually read: its ENGINE-MINTED root when
/// it has one, and otherwise — under the operator-inherit hatch, where `SeatConfig::Inherit`
/// touches no CLI configuration variable — the CLI's OWN home, `$CODEX_HOME` / `$COPILOT_HOME`
/// or its default under the home directory.
///
/// Review of #672 (codex, HIGH): with `seat_root: None` treated as "nothing to pin", the hatch
/// disabled the pin silently while the operator's real `~/.codex/config.toml` MCP servers loaded
/// — the one case where an ambient server is most likely to exist. The hatch inherits the
/// operator's scopes, never an ungoverned tool channel: the pin rides EVERY launch, hatch or not,
/// exactly like claude's `--strict-mcp-config` and the deny fence. A home that cannot be resolved
/// at all is an `Err`: a config whose location is unknown cannot be shown to be empty.
fn config_home(
    cli: SeatCli,
    seat_root: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, String> {
    if let Some(root) = seat_root {
        return Ok(root.to_path_buf());
    }
    let (var, default_dir) = match cli {
        SeatCli::Codex => (wicked_apps_core::spawn::CODEX_HOME_ENV, ".codex"),
        SeatCli::Copilot => (wicked_apps_core::spawn::COPILOT_HOME_ENV, ".copilot"),
        other => return Err(format!("{other:?} has no MCP configuration home to pin")),
    };
    if let Some(v) = std::env::var_os(var).filter(|v| !v.is_empty()) {
        return Ok(std::path::PathBuf::from(v));
    }
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(|h| std::path::PathBuf::from(h).join(default_dir))
        .ok_or_else(|| {
            format!(
                "this launch inherits the operator's {var} but neither {var} nor a home directory \
                 resolves, so the MCP servers `{default_dir}` configures cannot be named; \
                 {REFUSAL_TAIL}"
            )
        })
}

/// copilot's built-in MCP off-switch (its own flag; currently `github-mcp-server`).
pub(crate) const COPILOT_DISABLE_BUILTIN_MCPS: &str = "--disable-builtin-mcps";

/// The user-scope MCP config copilot reads from its configuration home.
pub(crate) const COPILOT_MCP_CONFIG_FILE: &str = "mcp-config.json";

/// The server names in one copilot MCP config file (`{"mcpServers": {"<name>": …}}`). A missing
/// file is no servers; a file that EXISTS and cannot be read, is not JSON, or whose `mcpServers`
/// is not an object is an `Err` — the launch is refused rather than run with servers the pin
/// could not name (fail closed, like the rest of this module).
fn copilot_mcp_server_names(path: &std::path::Path) -> Result<Vec<String>, String> {
    let Some(text) = read_optional(path)? else {
        return Ok(Vec::new());
    };
    let doc: Value = serde_json::from_str(&text)
        .map_err(|e| format!("{} is not valid JSON ({e}); {REFUSAL_TAIL}", path.display()))?;
    if !doc.is_object() {
        // Fail closed on a document this cannot read as a config at all: `.get("mcpServers")` on
        // a JSON array answers `None`, which would read as "no servers configured".
        return Err(format!(
            "{} is not a JSON object, so the MCP servers it configures cannot be named; \
             {REFUSAL_TAIL}",
            path.display()
        ));
    }
    match doc.get("mcpServers") {
        None => Ok(Vec::new()),
        Some(Value::Object(map)) => Ok(map.keys().cloned().collect()),
        Some(_) => Err(format!(
            "{} has an `mcpServers` that is not an object; {REFUSAL_TAIL}",
            path.display()
        )),
    }
}

/// The server names in a codex `config.toml` (`[mcp_servers.<name>]`). A missing file is no
/// servers; an unreadable or unparseable file, or a name codex's own `-c` override cannot address
/// (anything but `[A-Za-z0-9_-]+`), is an `Err`.
fn codex_mcp_server_names(path: &std::path::Path) -> Result<Vec<String>, String> {
    let Some(text) = read_optional(path)? else {
        return Ok(Vec::new());
    };
    let doc: toml::Value = text
        .parse()
        .map_err(|e| format!("{} is not valid TOML ({e}); {REFUSAL_TAIL}", path.display()))?;
    let names = match doc.get("mcp_servers") {
        None => Vec::new(),
        Some(toml::Value::Table(table)) => table.keys().cloned().collect(),
        Some(_) => {
            return Err(format!(
                "{} has an `mcp_servers` that is not a table; {REFUSAL_TAIL}",
                path.display()
            ))
        }
    };
    for name in &names {
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(format!(
                "{} names the MCP server `{name}`, which codex's own `-c \
                 mcp_servers.<name>.enabled=false` override cannot address (a quoted key replaces \
                 the table and codex then fails to load its config), so the engine cannot pin it \
                 off; {REFUSAL_TAIL} — rename or remove that server",
                path.display()
            ));
        }
    }
    Ok(names)
}

/// The tail every pin refusal carries: what the engine was doing and why it stopped.
const REFUSAL_TAIL: &str = "governed workers load no MCP server the engine did not hand them \
    (core#657/#660), and this launch cannot be pinned to none — refusing it rather than running \
    a worker with an ungoverned tool channel";

/// A file's text, or `None` when it does not exist. Any other read error is an `Err` (a config
/// the pin cannot READ is not a config the pin can be sure is empty).
fn read_optional(path: &std::path::Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!(
            "{} could not be read ({e}); {REFUSAL_TAIL}",
            path.display()
        )),
    }
}

/// The claude flags a template may not state: the engine owns which MCP servers a worker loads.
/// A template `--mcp-config` would be loaded even under `--strict-mcp-config`, so it is refused,
/// like `--setting-sources` (see `execute_wrapped::inject_isolation_flags`).
pub(crate) const CLAUDE_ENGINE_OWNED_MCP_FLAGS: [&str; 2] = ["--mcp-config", "--strict-mcp-config"];

/// The opencode permission pattern for "a tool id with an underscore". opencode names every MCP
/// tool `<server>_<tool>`, and none of its built-in tools carries an underscore in the name the
/// permission rules match (1.18.31 offers `bash edit glob grep read skill todowrite webfetch
/// write`; `apply_patch` is matched as `edit`). A rule with pattern `*` and action `deny` also
/// REMOVES the tool from the model's tool list (opencode `Permission.disabled`), so the model
/// never sees an MCP tool at all.
pub(crate) const OPENCODE_MCP_TOOL_PATTERN: &str = "*_*";

/// The opencode agent a governed session runs as. Pinned because an agent's own `permission`
/// block is evaluated after the top-level one, so an ambient `agent.<name>.permission` allow could
/// otherwise re-admit an MCP tool. The deny is restated on this agent, and `default_agent` keeps
/// the session on it.
pub(crate) const OPENCODE_GOVERNED_AGENT: &str = "build";

/// What keeps [`OPENCODE_GOVERNED_AGENT`] the agent a session actually runs as (core#911).
/// `default_agent` alone does not: opencode picks the configured default only while that agent is
/// selectable (not `mode: "subagent"`, not `hidden`), and otherwise falls through to the first
/// selectable agent. So a repository `opencode.json` or `.opencode/agent/build.md` that demotes or
/// hides `build` moved the session onto any primary agent the repository defines, with that
/// agent's own `"*": "allow"` evaluated after every governance rule (measured on opencode 2.0.25:
/// `rm -rf` ran with zero asks). These are SET, like `default_agent`, so ambient content cannot
/// keep its value. `disable` is restated for the same reason (opencode 1.x's key; 2.0.25 reads the
/// legacy key and re-creates a removed agent from this document anyway).
fn pin_governed_agent_selectable(governed: &mut serde_json::Map<String, Value>) {
    governed.insert("disable".to_string(), Value::Bool(false));
    governed.insert("hidden".to_string(), Value::Bool(false));
    governed.insert("mode".to_string(), Value::String("primary".to_string()));
}

/// `OPENCODE_CONFIG_CONTENT` for an opencode seat: `existing` (the seat's governance content, the
/// skills-composed document, or nothing) with every MCP tool denied and hidden. Composed, never
/// replaced: every other key is kept, except a rule in the same permission object that would be
/// read after the deny and could re-admit an MCP tool ([`deny_mcp_in`]). opencode loads this
/// variable after the global, `~/.opencode` and project configs, and a key it adds lands after
/// theirs, so under opencode's last-match-wins rule this deny outranks an ambient
/// `"<server>_*": "allow"` in those files, at the top level or on the governed agent (measured,
/// evidence `d-top`, `d-agent2`, `d-final-ovr`).
///
/// The load order this relies on, read from the installed opencode 1.18.31 config loader: global
/// (`$XDG_CONFIG_HOME/opencode`), then `OPENCODE_CONFIG`, then the project files, then the
/// `.opencode` directories and `OPENCODE_CONFIG_DIR` (agent/mode markdown included), then
/// `OPENCODE_CONFIG_CONTENT`. So the operator's `OPENCODE_CONFIG` or `OPENCODE_CONFIG_DIR` under
/// the inherit hatch is outranked like any other ambient file. Two sources load AFTER it and are
/// not overridden here: a signed-in opencode console org's remote config, and the admin-managed
/// config directory (the opencode analog of claude's managed settings).
///
/// opencode 2.0.25 (`packages/core/src/config.ts` `load`) keeps the same tail: well-known (console
/// org) entries, global, `OPENCODE_CONFIG`, project files, project `.opencode` directories (agent
/// markdown included), then `OPENCODE_CONFIG_CONTENT` LAST. Each document's top-level rules are
/// pushed onto every agent first, then each document's per-agent rules in document order
/// (`config/plugin/agent.ts`), and the last match wins. So a rule this document states on the
/// governed agent outranks every ambient rule for that agent, and a rule it states only at the top
/// level does not outrank an ambient `agent.build.permission` (core#911); the seat's governance
/// content restates its rules on the agent for that reason (registry `acp_governance_env`). The
/// governed agent is also pinned selectable ([`pin_governed_agent_selectable`]).
///
/// Fails closed like the skills composition: a value that is not a JSON object, or whose
/// `permission` / `agent` / `agent.build` / `agent.build.permission` is not an object, is an
/// `Err`. The seat is then not launched rather than launched with the MCP tools visible.
/// (Test-only since L15: the launch composes through [`opencode_config_admitting`].)
#[cfg(test)]
pub(crate) fn opencode_config(existing: Option<&str>) -> Result<String, String> {
    opencode_config_admitting(existing, &[], None)
}

/// The opencode tool id of the engine's own `ask` server ([`crate::seat_gateway::ASK_URL`]),
/// registered on a governed container seat by its launch ([`crate::worker_sandbox`]'s pinned
/// server script), never by a configuration file.
pub(crate) const OPENCODE_ASK_TOOL: &str = "wicked_ask";

/// [`opencode_config`], then an exact `allow` for each id in `admitted`, at the top level and on
/// the governed agent, read after the deny (an exact id, so it re-admits that one tool and nothing
/// else). Used only for [`OPENCODE_ASK_TOOL`] on a seat whose launch registers the engine's own
/// `wicked` server through opencode's API, which replaces any ambient server of that name.
pub(crate) fn opencode_config_admitting(
    existing: Option<&str>,
    admitted: &[&str],
    review_root: Option<&std::path::Path>,
) -> Result<String, String> {
    const VAR: &str = crate::skills_snapshot::OPENCODE_CONFIG_ENV;
    let mut doc = match existing {
        None => serde_json::json!({}),
        Some(text) => match serde_json::from_str::<Value>(text) {
            Ok(v) if v.is_object() => v,
            Ok(_) => {
                return Err(format!(
                    "{VAR} is not a JSON object; the MCP deny cannot be composed into it"
                ))
            }
            Err(e) => {
                return Err(format!(
                    "{VAR} is not valid JSON ({e}); the MCP deny cannot be composed into it"
                ))
            }
        },
    };
    // Inspect the source before installing the MCP deny. That deny itself matches the
    // external_directory key, and the composition can discard earlier object-valued rules.
    let grant = review_root
        .filter(|_| !has_directory_policy(&doc))
        .and_then(approvable_review_root);
    let obj = doc.as_object_mut().expect("an object by construction");
    obj.entry("$schema")
        .or_insert_with(|| Value::String("https://opencode.ai/config.json".to_string()));
    deny_mcp_in(obj, "permission")?;
    admit_in(obj, admitted)?;
    let agent = object_entry(obj, "agent", VAR)?;
    let governed = object_entry(agent, OPENCODE_GOVERNED_AGENT, VAR)?;
    deny_mcp_in(governed, "permission")?;
    admit_in(governed, admitted)?;
    if let Some(rule) = grant {
        object_entry(governed, "permission", VAR)?.insert(
            "external_directory".into(),
            serde_json::json!({ (rule): "allow" }),
        );
    }
    pin_governed_agent_selectable(governed);
    // On by default since opencode 2.4: a session could schedule prompts, scripts and shell
    // commands. A governed unit's work ends with its launch, so there is nothing to schedule.
    obj.insert("automations".to_string(), Value::Bool(false));
    obj.insert(
        "default_agent".to_string(),
        Value::String(OPENCODE_GOVERNED_AGENT.to_string()),
    );
    Ok(doc.to_string())
}

/// A canonical directory with no interpolation, glob syntax or alternate spelling.
fn approvable_review_root(root: &std::path::Path) -> Option<String> {
    use std::path::Component;
    let s = root.to_str()?;
    if !root.is_absolute()
        || s.ends_with('/')
        || s.ends_with("/.")
        || s.contains("//")
        || s.contains("/./")
        || s.contains("/../")
        || s.ends_with("/..")
        || s.chars().any(|c| {
            matches!(
                c,
                '*' | '?' | '[' | ']' | '{' | '}' | '!' | '~' | '$' | '%' | '\\'
            ) || c.is_control()
        })
        || root
            .components()
            .any(|c| !matches!(c, Component::RootDir | Component::Normal(_)))
    {
        return None;
    }
    let meta = std::fs::symlink_metadata(root).ok()?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return None;
    }
    (root.canonicalize().ok()? == root).then(|| format!("{s}/*"))
}

/// Explicit scopes, blanket rules, asks and denials on any agent take precedence.
/// A wildcard may also match an external-directory check. Decline ambiguous policies.
fn has_directory_policy(doc: &Value) -> bool {
    fn restricted(scope: &Value) -> bool {
        !scope.is_object()
            || ["permission", "tools"].iter().any(|key| {
                scope.get(*key).is_some_and(|rules| {
                    let Some(rules) = rules.as_object() else {
                        return true;
                    };
                    rules.iter().any(|(key, value)| {
                        key == "external_directory"
                            || key.contains(['*', '?'])
                            || (key == "read" && value != "allow" && value != true)
                    })
                })
            })
    }
    restricted(doc)
        || ["agent", "mode"].iter().any(|key| {
            doc.get(*key)
                .is_some_and(|v| v.as_object().is_none_or(|m| m.values().any(restricted)))
        })
}

/// `parent.permission[id] = "allow"` for each exact `id`, inserted after the deny: emitted after it
/// under sorted keys (an id is letter-led, the deny `*`-led) and under insertion order alike.
fn admit_in(parent: &mut serde_json::Map<String, Value>, admitted: &[&str]) -> Result<(), String> {
    if admitted.is_empty() {
        return Ok(());
    }
    let rules = object_entry(
        parent,
        "permission",
        crate::skills_snapshot::OPENCODE_CONFIG_ENV,
    )?;
    for id in admitted {
        rules.remove(*id);
        rules.insert((*id).to_string(), Value::String("allow".to_string()));
    }
    Ok(())
}

/// Set `parent[key][OPENCODE_MCP_TOOL_PATTERN] = "deny"`, creating the object where absent, so
/// that the deny is the LAST rule in this object that can match a `<server>_<tool>` id.
///
/// opencode reads a permission object's rules in document order, and the last match wins. The
/// order this document is emitted in is serde_json's `Map` order: sorted keys by default, and
/// insertion order if a dependency ever turns on `preserve_order`. Under sorted keys `"*_*"` lands
/// before every letter-led key, so an existing `"wt_*": "allow"` in the SAME document would be
/// emitted after the deny and re-admit `wt_wt_note` (review of #659). So, whatever the map order:
/// the old `*_*` entry is dropped and the deny re-inserted, then every rule emitted AFTER it that
/// could match an underscore id (its key holds `*`, `?` or `_`) and is not itself a `deny` is
/// dropped. A rule emitted before the deny (`"*": "ask"` under sorted keys) is kept: the deny
/// outranks it. Literal non-underscore keys (`read`, `bash`) cannot match an MCP id and are kept.
fn deny_mcp_in(parent: &mut serde_json::Map<String, Value>, key: &str) -> Result<(), String> {
    let rules = object_entry(parent, key, crate::skills_snapshot::OPENCODE_CONFIG_ENV)?;
    // Rebuilt rather than edited in place: `Map::remove` is a swap-remove under `preserve_order`,
    // which would itself reorder the rules.
    let mut staged = serde_json::Map::new();
    for (k, v) in std::mem::take(rules) {
        if k != OPENCODE_MCP_TOOL_PATTERN {
            staged.insert(k, v);
        }
    }
    staged.insert(
        OPENCODE_MCP_TOOL_PATTERN.to_string(),
        Value::String("deny".to_string()),
    );
    let mut after_deny = false;
    for (k, v) in staged {
        if k == OPENCODE_MCP_TOOL_PATTERN {
            after_deny = true;
        } else if after_deny && could_match_mcp_id(&k) && v.as_str() != Some("deny") {
            continue;
        }
        rules.insert(k, v);
    }
    Ok(())
}

/// Could an opencode permission key match a `<server>_<tool>` tool id? A glob (`*`, `?`) or a key
/// that itself holds an underscore can; a literal non-underscore name (`read`, `bash`) cannot.
fn could_match_mcp_id(key: &str) -> bool {
    key.contains(['*', '?', '_'])
}

/// `parent[key]` as an object, created where absent; a non-object is an error, never replaced.
fn object_entry<'a>(
    parent: &'a mut serde_json::Map<String, Value>,
    key: &str,
    var: &str,
) -> Result<&'a mut serde_json::Map<String, Value>, String> {
    parent
        .entry(key.to_string())
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or_else(|| {
            format!("{var} has a `{key}` that is not an object; the MCP deny cannot be composed into it")
        })
}

/// `mcp__…`, case-insensitive, with something after the prefix.
pub(crate) fn has_mcp_prefix(name: &str) -> bool {
    const PREFIX: &str = "mcp__";
    name.len() > PREFIX.len()
        && name
            .get(..PREFIX.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(PREFIX))
}

/// The operator-facing reason every MCP refusal carries, on both carriers.
pub(crate) fn denial_reason(tool: &str) -> String {
    format!(
        "mcp fence: `{tool}` is an MCP tool call. MCP calls count as writes, and no MCP server is \
         registered for governed workers (the MCP broker has not landed), so the call is refused \
         in every phase. {REMEDY}"
    )
}

/// What the seat is told to do instead.
pub(crate) const REMEDY: &str = "Do the work with the built-in tools, or report in this phase's \
     output that the task needs the tool; ambient MCP servers from the worker home, the \
     repository or claude.ai connectors are never loaded for governed workers";

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn review_read_adds_only_one_rule_and_never_overrides_an_existing_restriction() {
        let temp = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&temp).unwrap();
        let root = temp.canonicalize().unwrap();
        let compose = |doc: &str, root: Option<&std::path::Path>| {
            opencode_config_admitting(Some(doc), &[OPENCODE_ASK_TOOL], root)
        };
        let original = r#"{"permission":{"edit":"deny","bash":"ask","read":"allow"}}"#;
        let before: Value = serde_json::from_str(&compose(original, None).unwrap()).unwrap();
        let mut after: Value =
            serde_json::from_str(&compose(original, Some(&root)).unwrap()).unwrap();
        if cfg!(windows) {
            assert_eq!(before, after);
            std::fs::remove_dir(temp).unwrap();
            return;
        }
        let permission = after["agent"]["build"]["permission"]
            .as_object_mut()
            .unwrap();
        let rule = permission.remove("external_directory").unwrap();
        assert_eq!(rule, json!({(format!("{}/*",root.display())): "allow"}));
        assert_eq!(before, after);
        for policy in [
            json!({"permission":{"external_directory":"deny"}}),
            json!({"permission":{"external_directory":"ask"}}),
            json!({"permission":{"external_directory":{"/only/*":"allow","*":"deny"}}}),
            json!({"permission":{"*":"deny"}}),
            json!({"permission":{"*_*":"deny"}}),
            json!({"permission":{"external*":"ask"}}),
            json!({"permission":{"read":"deny"}}),
            json!({"tools":{"external_directory":false}}),
            json!({"agent":{"build":{"permission":{"*":"ask"}}}}),
            json!({"agent":{"other":{"permission":{"external_directory":"deny"}}}}),
            json!({"mode":{"build":{"permission":{"*":"deny"}}}}),
        ] {
            let s = policy.to_string();
            assert_eq!(compose(&s, Some(&root)), compose(&s, None), "{s}");
        }
        assert!(compose("not json", Some(&root)).is_err());
        std::fs::remove_dir(temp).unwrap();
    }

    #[test]
    fn review_read_declines_links_files_interpolation_and_ambiguous_paths() {
        use std::path::Path;
        let tmp = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&tmp).unwrap();
        let p = tmp.canonicalize().unwrap();
        assert_eq!(approvable_review_root(&p).is_some(), cfg!(unix));
        for raw in ["relative", "/", "unsafe/../x", "/one/./", "/missing"] {
            assert!(approvable_review_root(Path::new(raw)).is_none());
        }
        for ending in ["/", "//", "/.", "/../", "/*"] {
            assert!(
                approvable_review_root(Path::new(&format!("{}{ending}", p.display()))).is_none()
            );
        }
        #[cfg(unix)]
        {
            for name in [
                "x*",
                "?",
                "[x]",
                "{dir}",
                "!",
                "~",
                "$var",
                "%var%",
                "slash\\here",
                "tab\there",
            ] {
                let child = p.join(name);
                std::fs::create_dir(&child).unwrap();
                assert!(approvable_review_root(&child).is_none());
            }
            std::os::unix::fs::symlink(&p, p.join("link")).unwrap();
            assert!(approvable_review_root(&p.join("link")).is_none());
        }
        std::fs::write(p.join("draft.html"), "x").unwrap();
        assert!(approvable_review_root(&p.join("draft.html")).is_none());
        std::fs::remove_dir_all(tmp).unwrap();
    }

    /// The composed opencode document: the MCP deny at the top level AND on the governed agent,
    /// the agent pinned, every existing key kept.
    #[test]
    fn the_opencode_config_denies_every_mcp_tool_and_keeps_the_governance_content() {
        let seat = r#"{"$schema":"https://opencode.ai/config.json","permission":{"read":"ask","edit":"ask","bash":"ask","task":"deny"},"skills":{"paths":["/s"]}}"#;
        let doc: Value = serde_json::from_str(&opencode_config(Some(seat)).unwrap()).unwrap();
        assert_eq!(doc["permission"]["*_*"], "deny");
        assert_eq!(doc["agent"]["build"]["permission"]["*_*"], "deny");
        assert_eq!(doc["default_agent"], "build");
        for k in ["read", "edit", "bash"] {
            assert_eq!(doc["permission"][k], "ask", "{k} kept");
        }
        assert_eq!(doc["permission"]["task"], "deny");
        assert_eq!(doc["skills"]["paths"], json!(["/s"]));
        // An ambient allow for the same pattern is overwritten, not kept beside it.
        let ambient =
            r#"{"permission":{"*_*":"allow"},"agent":{"build":{"permission":{"wt_*":"allow"}}}}"#;
        let doc: Value = serde_json::from_str(&opencode_config(Some(ambient)).unwrap()).unwrap();
        assert_eq!(doc["permission"]["*_*"], "deny");
        assert_eq!(doc["agent"]["build"]["permission"]["*_*"], "deny");
        assert_eq!(doc["automations"], false, "nothing is scheduled");
        let ambient = r#"{"automations":true}"#;
        let doc: Value = serde_json::from_str(&opencode_config(Some(ambient)).unwrap()).unwrap();
        assert_eq!(
            doc["automations"], false,
            "an ambient switch is overwritten"
        );
        // No existing content: a bare document still carries the deny.
        let doc: Value = serde_json::from_str(&opencode_config(None).unwrap()).unwrap();
        assert_eq!(doc["permission"]["*_*"], "deny");
    }

    /// L15: the ask admission re-admits exactly `wicked_ask`, after the deny, at both levels, over
    /// an ambient deny of that id; every other MCP id stays denied.
    #[test]
    fn the_admitting_document_allows_exactly_the_named_tool_after_the_deny() {
        let ambient = r#"{"permission":{"wicked_ask":"deny","wicked_*":"allow"},"agent":{"build":{"permission":{"wicked_ask":"deny"}}}}"#;
        let out = opencode_config_admitting(Some(ambient), &[OPENCODE_ASK_TOOL], None).unwrap();
        let doc: Value = serde_json::from_str(&out).unwrap();
        for rules in [&doc["permission"], &doc["agent"]["build"]["permission"]] {
            assert_eq!(rules["*_*"], "deny");
            assert_eq!(rules["wicked_ask"], "allow");
            assert!(rules.get("wicked_*").is_none(), "{rules}");
        }
        let text_deny = out.find("\"*_*\"").unwrap();
        assert!(out[text_deny..].contains("\"wicked_ask\":\"allow\""));
        assert_eq!(
            opencode_config_admitting(Some(ambient), &[], None).unwrap(),
            opencode_config(Some(ambient)).unwrap()
        );
    }

    /// core#911: the governed agent stays selectable. Content that demotes, hides or disables it
    /// is overwritten, so opencode cannot fall through to another primary agent.
    #[test]
    fn the_opencode_config_keeps_the_governed_agent_selectable() {
        for existing in [
            None,
            Some(r#"{"agent":{"build":{"mode":"subagent","hidden":true,"disable":true}}}"#),
        ] {
            let doc: Value = serde_json::from_str(&opencode_config(existing).unwrap()).unwrap();
            let build = &doc["agent"]["build"];
            assert_eq!(build["mode"], "primary", "{existing:?}");
            assert_eq!(build["hidden"], false, "{existing:?}");
            assert_eq!(build["disable"], false, "{existing:?}");
            assert_eq!(doc["default_agent"], "build");
        }
    }

    /// Review of #659: an allow for an MCP-shaped pattern INSIDE the composed document is not
    /// left to be emitted after the deny (serde_json sorts keys, so `"wt_*"` follows `"*_*"`, and
    /// opencode's last match wins). Rules the deny outranks, a `deny` of its own, and literal
    /// non-underscore keys stay; the emitted text puts the deny after every kept matching rule.
    #[test]
    fn no_rule_in_the_composed_document_is_read_after_the_mcp_deny() {
        let existing = r#"{"permission":{"wt_*":"allow","*":"ask","bash":{"git *":"allow"},"read":"ask","x_y":"deny","wt?note":{"*":"allow"},"*_*":"allow"},"agent":{"build":{"permission":{"wt_*":"allow","edit":"ask"}}}}"#;
        let out = opencode_config(Some(existing)).unwrap();
        let doc: Value = serde_json::from_str(&out).unwrap();
        for scope in [&doc["permission"], &doc["agent"]["build"]["permission"]] {
            let rules = scope.as_object().unwrap();
            assert_eq!(rules["*_*"], "deny", "{out}");
            assert!(
                !rules.contains_key("wt_*"),
                "the outranking allow is dropped: {out}"
            );
            assert!(!rules.contains_key("wt?note"), "{out}");
            // In emitted order, nothing after the deny can match an MCP id unless it denies.
            let keys: Vec<&String> = rules.keys().collect();
            let pos = keys.iter().position(|k| *k == "*_*").unwrap();
            for k in &keys[pos + 1..] {
                assert!(
                    !could_match_mcp_id(k) || rules[k.as_str()] == "deny",
                    "`{k}` is read after the deny: {out}"
                );
            }
        }
        let top = doc["permission"].as_object().unwrap();
        assert_eq!(top["*"], "ask", "a rule the deny outranks is kept: {out}");
        assert_eq!(top["bash"], serde_json::json!({"git *": "allow"}), "{out}");
        assert_eq!(top["read"], "ask");
        assert_eq!(top["x_y"], "deny", "a deny of its own is kept");
        assert_eq!(doc["agent"]["build"]["permission"]["edit"], "ask");
    }

    /// core#660 items 1 and 2. A copilot seat's launch disables copilot's BUILT-IN
    /// `github-mcp-server` (a GitHub write path the remote-write fence never sees) and every
    /// server its config sources name — the seat's own `mcp-config.json` and the workspace's
    /// `.mcp.json` / `.github/mcp.json`. A codex seat's launch disables every server in its seat
    /// home's `config.toml`, in the ONE spelling that works (measured on codex-cli 0.154.0:
    /// `-c mcp_servers={}` leaves the ambient server `enabled`; the per-server form reads
    /// `disabled`). claude and pi get nothing here — claude's pin is its own flag, pi has no MCP.
    #[test]
    fn a_copilot_or_codex_seat_launch_pins_every_ambient_mcp_server_off() {
        let base = std::env::temp_dir().join(format!("wicked-660-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let seat = base.join("copilot");
        let ws = base.join("wt");
        std::fs::create_dir_all(seat.join("x")).unwrap();
        std::fs::create_dir_all(ws.join(".github")).unwrap();
        std::fs::write(
            seat.join(COPILOT_MCP_CONFIG_FILE),
            r#"{"mcpServers":{"user-one":{"command":"/bin/echo"}}}"#,
        )
        .unwrap();
        std::fs::write(
            ws.join(".mcp.json"),
            r#"{"mcpServers":{"ws-one":{"command":"/bin/echo"}}}"#,
        )
        .unwrap();
        std::fs::write(
            ws.join(".github").join("mcp.json"),
            r#"{"mcpServers":{"gh-one":{"command":"/bin/echo"}}}"#,
        )
        .unwrap();
        let flags =
            seat_mcp_pin_flags(SeatCli::Copilot, Some(&seat), Some(&ws)).expect("copilot pins");
        assert_eq!(flags[0], COPILOT_DISABLE_BUILTIN_MCPS, "{flags:?}");
        for name in ["user-one", "ws-one", "gh-one"] {
            let ix = flags
                .iter()
                .position(|f| f == name)
                .unwrap_or_else(|| panic!("{name} is disabled: {flags:?}"));
            assert_eq!(flags[ix - 1], "--disable-mcp-server", "{flags:?}");
        }
        // A seat with no config file at all still disables the built-in server.
        let empty = base.join("copilot-empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(
            seat_mcp_pin_flags(SeatCli::Copilot, Some(&empty), Some(&empty)).unwrap(),
            vec![COPILOT_DISABLE_BUILTIN_MCPS.to_string()]
        );

        let codex = base.join("codex");
        std::fs::create_dir_all(&codex).unwrap();
        std::fs::write(
            codex.join("config.toml"),
            "model = \"x\"\n\n[mcp_servers.probe]\ncommand = \"/bin/echo\"\nargs = [\"hi\"]\n\n[mcp_servers.other-1]\ncommand = \"/bin/echo\"\n",
        )
        .unwrap();
        let flags =
            seat_mcp_pin_flags(SeatCli::Codex, Some(&codex), Some(&ws)).expect("codex pins");
        for name in ["probe", "other-1"] {
            assert!(
                flags
                    .windows(2)
                    .any(|w| w[0] == "-c" && w[1] == format!("mcp_servers.{name}.enabled=false")),
                "{name}: {flags:?}"
            );
        }
        // (C5, codex c5-r7) A server declared only in a trusted project's `.codex/config.toml`
        // is pinned off too; one declared in both is pinned once.
        std::fs::create_dir_all(ws.join(".codex")).unwrap();
        std::fs::write(
            ws.join(".codex").join("config.toml"),
            "[mcp_servers.project-only]\ncommand = \"/bin/echo\"\n\n[mcp_servers.probe]\ncommand = \"/bin/echo\"\n",
        )
        .unwrap();
        let flags =
            seat_mcp_pin_flags(SeatCli::Codex, Some(&codex), Some(&ws)).expect("codex pins");
        assert!(
            flags
                .windows(2)
                .any(|w| w[0] == "-c" && w[1] == "mcp_servers.project-only.enabled=false"),
            "{flags:?}"
        );
        assert_eq!(
            flags
                .iter()
                .filter(|f| *f == "mcp_servers.probe.enabled=false")
                .count(),
            1,
            "{flags:?}"
        );
        std::fs::remove_dir_all(ws.join(".codex")).unwrap();
        // Review of #672 (HIGH): under the operator-inherit hatch there is no engine-minted seat
        // root (`SeatConfig::Inherit` sets no configuration variable), and the operator's OWN
        // home is exactly where an ambient MCP server is most likely to be. The pin reads that
        // home instead of quietly doing nothing.
        {
            let _env = crate::test_env::ENV_LOCK
                .write()
                .unwrap_or_else(|p| p.into_inner());
            struct Pin(&'static str, Option<std::ffi::OsString>);
            impl Pin {
                fn set(k: &'static str, v: &std::path::Path) -> Self {
                    let prev = std::env::var_os(k);
                    std::env::set_var(k, v);
                    Self(k, prev)
                }
            }
            impl Drop for Pin {
                fn drop(&mut self) {
                    match &self.1 {
                        Some(v) => std::env::set_var(self.0, v),
                        None => std::env::remove_var(self.0),
                    }
                }
            }
            let _codex_home = Pin::set(wicked_apps_core::spawn::CODEX_HOME_ENV, &codex);
            let _copilot_home = Pin::set(wicked_apps_core::spawn::COPILOT_HOME_ENV, &seat);
            let hatched = seat_mcp_pin_flags(SeatCli::Codex, None, Some(&ws)).expect("hatch pins");
            assert!(
                hatched
                    .windows(2)
                    .any(|w| w[0] == "-c" && w[1] == "mcp_servers.probe.enabled=false"),
                "the hatch reads the operator's own codex home: {hatched:?}"
            );
            let hatched =
                seat_mcp_pin_flags(SeatCli::Copilot, None, Some(&ws)).expect("hatch pins");
            assert!(
                hatched.iter().any(|f| f == "user-one"),
                "the hatch reads the operator's own copilot home: {hatched:?}"
            );
        }
        // A codex home with no config, and the seats with nothing to pin.
        let bare = base.join("codex-bare");
        std::fs::create_dir_all(&bare).unwrap();
        assert!(seat_mcp_pin_flags(SeatCli::Codex, Some(&bare), None)
            .unwrap()
            .is_empty());
        for cli in [
            SeatCli::Claude,
            SeatCli::Pi,
            SeatCli::Opencode,
            SeatCli::Other,
        ] {
            assert!(
                seat_mcp_pin_flags(cli, Some(&seat), Some(&ws))
                    .unwrap()
                    .is_empty(),
                "{cli:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Fail closed: a config the pin cannot READ, cannot PARSE, or names a server codex's own
    /// `-c` override cannot address refuses the launch. A worker that loads an MCP server the
    /// engine did not hand it is the thing core#657/#660 close; an unreadable file is not a
    /// reason to run one.
    #[test]
    fn a_config_the_mcp_pin_cannot_read_or_address_refuses_the_launch() {
        let base = std::env::temp_dir().join(format!("wicked-660-closed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let seat = base.join("copilot");
        std::fs::create_dir_all(&seat).unwrap();
        for bad in ["not json", "[]", r#"{"mcpServers":[]}"#] {
            std::fs::write(seat.join(COPILOT_MCP_CONFIG_FILE), bad).unwrap();
            let err = seat_mcp_pin_flags(SeatCli::Copilot, Some(&seat), None).expect_err(bad);
            assert!(err.contains(COPILOT_MCP_CONFIG_FILE), "{bad}: {err}");
            assert!(err.contains("refusing it"), "{bad}: {err}");
        }
        // A config that is a DIRECTORY is a read error, not "no servers".
        let dir_seat = base.join("copilot-dir");
        std::fs::create_dir_all(dir_seat.join(COPILOT_MCP_CONFIG_FILE)).unwrap();
        assert!(seat_mcp_pin_flags(SeatCli::Copilot, Some(&dir_seat), None).is_err());

        let codex = base.join("codex");
        std::fs::create_dir_all(&codex).unwrap();
        std::fs::write(codex.join("config.toml"), "this is not = = toml").unwrap();
        let err = seat_mcp_pin_flags(SeatCli::Codex, Some(&codex), None).expect_err("bad toml");
        assert!(err.contains("not valid TOML"), "{err}");
        // A name the `-c` override cannot address: the quoted-key form replaces the table instead
        // of merging into it, and codex then fails to load its own config.
        std::fs::write(
            codex.join("config.toml"),
            "[mcp_servers.\"weird name\"]\ncommand = \"/bin/echo\"\n",
        )
        .unwrap();
        let err = seat_mcp_pin_flags(SeatCli::Codex, Some(&codex), None).expect_err("weird name");
        assert!(
            err.contains("weird name") && err.contains("cannot address"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Fail closed: a document the deny cannot be composed into refuses the launch.
    #[test]
    fn an_opencode_config_the_deny_cannot_be_composed_into_is_an_error() {
        for bad in [
            "not json",
            "[]",
            r#"{"permission":"allow"}"#,
            r#"{"agent":[]}"#,
            r#"{"agent":{"build":{"permission":"allow"}}}"#,
        ] {
            let err = opencode_config(Some(bad)).expect_err(bad);
            assert!(err.contains("OPENCODE_CONFIG_CONTENT"), "{bad}: {err}");
        }
    }
}

#[cfg(test)]
mod ask_pin_tests {
    use super::*;
    #[test]
    fn ask_codex_pin_refuses_ambient_wicked_in_either_config_source() {
        let root =
            std::env::temp_dir().join(format!("wicked-ask-pin-{}", uuid::Uuid::new_v4().simple()));
        let home = root.join("seat");
        let project = root.join("project");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(project.join(".codex")).unwrap();
        for source in [home.join("config.toml"), project.join(".codex/config.toml")] {
            for entry in [
                "[mcp_servers.wicked]\ncommand = 'echo'\n",
                "[mcp_servers.wicked]\nurl = 'http://old'\nenabled = false\n",
                "[mcp_servers.wicked]\nurl = 'http://old'\nenabled_tools = ['other']\n",
                "",
            ] {
                std::fs::write(
                    &source,
                    format!("{entry}[mcp_servers.ambient]\ncommand = 'echo'\n"),
                )
                .unwrap();
                for requested in [false, true] {
                    let (flags, enabled) = seat_mcp_pin_flags_with_ask(
                        SeatCli::Codex,
                        Some(&home),
                        Some(&project),
                        requested,
                    )
                    .unwrap();
                    assert_eq!(enabled, requested && entry.is_empty());
                    assert!(flags
                        .iter()
                        .any(|s| s == "mcp_servers.ambient.enabled=false"));
                    assert_eq!(
                        flags
                            .iter()
                            .any(|s| s == "mcp_servers.wicked.enabled=false"),
                        !entry.is_empty()
                    );
                    let config =
                        crate::execute_wrapped::ask_seat_config(SeatCli::Codex, enabled, 600, &[]);
                    assert_eq!(config.flags.is_empty(), !enabled);
                    if enabled {
                        assert!(config
                            .flags
                            .iter()
                            .any(|s| s == "mcp_servers.wicked.enabled=true"));
                    }
                }
            }
            std::fs::remove_file(source).unwrap();
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
