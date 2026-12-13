//! (core#2204) Operator-declared local model backends: OpenAI-compatible servers (Ollama, LM
//! Studio, vLLM, a llama.cpp server) that governed seats reach as gateway routes.
//!
//! The daemon reads the TOML file [`LOCAL_MODELS_ENV`] names each time it provisions its gateway
//! (like `WICKED_SEAT_EGRESS_HOSTS`: replaced, never merged):
//!
//! ```toml
//! # default = "ollama/qwen3-coder:30b"     # optional: opencode's default model (top level,
//!                                          # so before the first [[backend]])
//! [[backend]]
//! name = "ollama"                          # opencode provider id `local-ollama`
//! base_url = "http://127.0.0.1:11434/v1"   # the URL that works ON THE HOST
//! models = ["qwen3-coder:30b"]
//! # key_env = "VLLM_API_KEY"               # optional: the NAME of a daemon env variable
//! # target_port = 8000                     # a service base_url only: the pods' port when
//!                                          # the Service maps its port to another one
//! ```
//!
//! A seat never reaches the backend itself: the gateway proxies `http://agw:<port>/v1` to it, and
//! the backend's address is only in the gateway's own egress policy. A loopback or host-alias base
//! URL means a port on the daemon's host, which the gateway reaches at the address it resolves
//! for the host ([`crate::seat_gateway::HOST_ALIASES`]); no alias is ever assumed. A key is named
//! by reference only: a file that writes one inline is refused whole, and no error or warning
//! repeats a value from the file (a backend is named by its position).
//!
//! A seat reaches only the inference and discovery calls of the OpenAI API on a backend
//! ([`crate::seat_gateway::LOCAL_ROUTE_CALLS`]): a server's own admin API (Ollama's
//! `/api/delete`, `/api/pull`, ...) is refused at the gateway.

use std::path::Path;

/// The env variable naming the operator's local-backends file.
pub(crate) const LOCAL_MODELS_ENV: &str = "WICKED_LOCAL_MODELS_FILE";
/// The first gateway listener of the block local backends listen on. A backend keeps its port
/// while it stays declared (`seat_gateway::provision_config`); the whole block is a seat port
/// (`container_floor::GATEWAY_PORTS`).
pub(crate) const FIRST_PORT: u16 = 4100;
/// At most this many backends (the port block 4100-4115).
pub(crate) const MAX_BACKENDS: usize = 16;
/// The opencode provider id of backend `name` is `local-<name>`.
pub(crate) const PROVIDER_PREFIX: &str = "local-";
/// The CLIs a backend may be enabled for (`seats = [...]`): the engine's seat keys that have an
/// adapter for local backends. A CLI the engine has not admitted yet
/// ([`crate::seat_gateway::LOCAL_ROUTE_SEATS`]) is declared but unserved: its status says so.
pub(crate) const KNOWN_SEATS: &[&str] = &["opencode", "pi", "codex", "claude", "copilot"];
/// The wires a backend may declare it speaks (`wires = [...]`): OpenAI chat completions, the
/// OpenAI Responses API, the Anthropic Messages API. Default: chat only.
pub(crate) const KNOWN_WIRES: &[&str] = &["chat", "responses", "messages"];
/// The wire a CLI needs of a backend (codex 0.162+ speaks `responses` only, and refuses
/// `wire_api = "chat"`; claude speaks Messages; opencode and pi speak chat completions).
pub(crate) fn wire_needed(cli: &str) -> Option<&'static str> {
    match cli {
        "codex" => Some("responses"),
        "claude" => Some("messages"),
        // opencode and pi speak OpenAI chat completions to a local backend.
        "opencode" | "pi" => Some("chat"),
        _ => None,
    }
}
/// The only API path a backend's base URL may name (every OpenAI-compatible server serves it).
const API_PATH: &str = "/v1";

/// Where a backend listens, as the operator declared it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    /// A port on the daemon's host (a loopback or host-alias base URL).
    Host { port: u16 },
    /// An in-cluster Service: `<svc>.<namespace>.svc[.cluster.local]:<port>`.
    Service {
        /// The host as the operator wrote it (the gateway's upstream).
        host: String,
        service: String,
        namespace: String,
        port: u16,
        /// The port the Service's pods listen on (its `targetPort`; `port` when not declared):
        /// the gateway's egress policy admits this one, since it applies after the Service's
        /// address is translated to a pod's.
        target_port: u16,
    },
}

impl Target {
    /// Two targets name one server: one host port, or one Service port however its host is
    /// spelled (`svc.ns.svc` and `svc.ns.svc.cluster.local` are one Service).
    fn same_server(&self, other: &Target) -> bool {
        match (self, other) {
            (Target::Host { port: a }, Target::Host { port: b }) => a == b,
            (
                Target::Service {
                    service: s1,
                    namespace: n1,
                    port: p1,
                    ..
                },
                Target::Service {
                    service: s2,
                    namespace: n2,
                    port: p2,
                    ..
                },
            ) => (s1, n1, p1) == (s2, n2, p2),
            _ => false,
        }
    }
}

/// One declared backend, validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Backend {
    pub(crate) name: String,
    pub(crate) target: Target,
    pub(crate) models: Vec<String>,
    /// The NAME of the daemon env variable holding its key; `None` = no key.
    pub(crate) key_env: Option<String>,
    /// The CLIs it is enabled for (default: opencode, what core#2207 files meant).
    pub(crate) seats: Vec<String>,
    /// The wires it speaks (default: chat).
    pub(crate) wires: Vec<String>,
}

impl Backend {
    /// The broker file the backend's key is served from (inside the gateway only).
    pub(crate) fn key_file(&self) -> String {
        key_file(&self.name)
    }
}

/// The broker file name of backend `name`'s key.
pub(crate) fn key_file(name: &str) -> String {
    format!("local.{name}.key")
}

/// The operator's declared backends (declaration order) and default model.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct LocalModels {
    pub(crate) backends: Vec<Backend>,
    /// `(backend name, model)`, both declared: opencode's default (the top-level `default`).
    pub(crate) default: Option<(String, String)>,
    /// The other CLIs' defaults (`[defaults]`: `pi = "<backend>/<model>"`), `(cli, backend, model)`.
    pub(crate) cli_defaults: Vec<(String, String, String)>,
}

/// Field names that can only hold a credential: any of them, at any level, refuses the file.
/// Compared lowercased with `_` and `-` removed.
const INLINE_KEY_FIELDS: &[&str] = &[
    "key",
    "apikey",
    "token",
    "accesstoken",
    "secret",
    "password",
    "passwd",
    "bearer",
    "authorization",
    "auth",
    "credential",
    "credentials",
];

fn is_inline_key_field(field: &str) -> bool {
    let norm: String = field
        .chars()
        .filter(|c| *c != '_' && *c != '-')
        .flat_map(char::to_lowercase)
        .collect();
    INLINE_KEY_FIELDS.contains(&norm.as_str())
}

/// An inline credential field's name, to repeat in an error: only names [`is_inline_key_field`]
/// matched are shown (a short known word); an unknown field is never named, since a mistyped
/// file may hold a key where a field name belongs.
fn shown(field: &str) -> String {
    if field.len() <= 20 && is_inline_key_field(field) {
        format!("`{field}`")
    } else {
        "a credential field".to_string()
    }
}

fn refused(why: impl std::fmt::Display) -> String {
    format!("{LOCAL_MODELS_ENV}: the file was refused and no backend from it is used: {why}")
}

/// The declared backends of this daemon: none when [`LOCAL_MODELS_ENV`] is unset or empty.
pub(crate) fn from_env() -> Result<LocalModels, String> {
    match std::env::var_os(LOCAL_MODELS_ENV) {
        None => Ok(LocalModels::default()),
        Some(v) if v.is_empty() => Ok(LocalModels::default()),
        Some(v) => from_file(Path::new(&v)),
    }
}

/// [`parse`] of the file at `path`.
pub(crate) fn from_file(path: &Path) -> Result<LocalModels, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| refused(format!("it could not be read ({})", e.kind())))?;
    parse(&text)
}

/// Validate the file's text. Errors name a backend by its position and a field by its name; they
/// never repeat a value (not even a valid-looking name), since a mistyped file may hold a key
/// where a name was meant.
pub(crate) fn parse(text: &str) -> Result<LocalModels, String> {
    // toml's own error text quotes the source line; only the line number is kept.
    let table: toml::Table = toml::from_str(text).map_err(|e| {
        let line = e
            .span()
            .map(|s| text[..s.start.min(text.len())].matches('\n').count() + 1);
        refused(match line {
            Some(n) => format!("it is not valid TOML (line {n})"),
            None => "it is not valid TOML".to_string(),
        })
    })?;
    // A key written inline anywhere refuses the whole file, before anything else is read.
    for (field, value) in &table {
        if is_inline_key_field(field) {
            return Err(inline(None, field));
        }
        if let toml::Value::Table(t) = value {
            if let Some(f) = t.keys().find(|f| is_inline_key_field(f)) {
                return Err(inline(None, f));
            }
        }
        if let toml::Value::Array(items) = value {
            for (i, item) in items.iter().enumerate() {
                if let toml::Value::Table(t) = item {
                    if let Some(f) = t.keys().find(|f| is_inline_key_field(f)) {
                        return Err(inline(Some(i + 1), f));
                    }
                }
            }
        }
    }
    let mut out = LocalModels::default();
    let mut default = None;
    let mut cli_defaults: Vec<(String, String)> = Vec::new();
    for (field, value) in &table {
        match (field.as_str(), value) {
            ("backend", toml::Value::Array(items)) => {
                for (i, item) in items.iter().enumerate() {
                    let toml::Value::Table(t) = item else {
                        return Err(refused(format!("backend {} is not a table", i + 1)));
                    };
                    out.backends.push(backend(i + 1, t)?);
                }
            }
            ("backend", _) => {
                return Err(refused("`backend` must be a list of tables ([[backend]])"))
            }
            ("default", toml::Value::String(s)) => default = Some(s.clone()),
            ("default", _) => return Err(refused("`default` must be a string")),
            ("defaults", toml::Value::Table(t)) => {
                for (cli, v) in t {
                    match v {
                        toml::Value::String(s) if KNOWN_SEATS.contains(&cli.as_str()) => {
                            cli_defaults.push((cli.clone(), s.clone()))
                        }
                        _ => {
                            return Err(refused(format!(
                                "`defaults` takes one \"<backend name>/<model>\" string per CLI \
                                 (one of {})",
                                KNOWN_SEATS.join(", ")
                            )))
                        }
                    }
                }
            }
            ("defaults", _) => return Err(refused("`defaults` must be a table")),
            _ => {
                return Err(refused(
                    "it has an unknown top-level setting (allowed: [[backend]], default and \
                     [defaults])",
                ))
            }
        }
    }
    if out.backends.len() > MAX_BACKENDS {
        return Err(refused(format!(
            "{} backends are declared; at most {MAX_BACKENDS} are served",
            out.backends.len()
        )));
    }
    for (i, b) in out.backends.iter().enumerate() {
        if let Some(j) = out.backends[..i].iter().position(|o| o.name == b.name) {
            return Err(refused(format!(
                "backend {} repeats the name of backend {}",
                i + 1,
                j + 1
            )));
        }
        // One backend per server: the gateway's record names a backend by the address it sent
        // the request to, so two names for one server could not be told apart.
        if let Some(j) = out.backends[..i]
            .iter()
            .position(|o| o.target.same_server(&b.target))
        {
            return Err(refused(format!(
                "backend {} has the same server as backend {} (base_url); declare one server once",
                i + 1,
                j + 1
            )));
        }
    }
    let find = |d: &str| {
        d.split_once('/').and_then(|(name, model)| {
            out.backends
                .iter()
                .find(|b| b.name == name && b.models.iter().any(|m| m == model))
                .map(|_| (name.to_string(), model.to_string()))
        })
    };
    let bad_default =
        || refused("a default must be \"<backend name>/<model>\" naming a declared model");
    let default = default
        .map(|d| find(&d).ok_or_else(bad_default))
        .transpose()?;
    let mut resolved = Vec::new();
    for (cli, d) in cli_defaults {
        let (name, model) = find(&d).ok_or_else(bad_default)?;
        if cli == "opencode" && default.is_some() {
            return Err(refused(
                "opencode's default is set twice (`default` and `[defaults] opencode`)",
            ));
        }
        resolved.push((cli, name, model));
    }
    out.default = default;
    // `[defaults] opencode` is the same setting as the top-level `default`.
    if let Some(i) = resolved.iter().position(|(c, _, _)| c == "opencode") {
        let (_, name, model) = resolved.remove(i);
        out.default = Some((name, model));
    }
    out.cli_defaults = resolved;
    Ok(out)
}

fn inline(backend: Option<usize>, field: &str) -> String {
    let at = match backend {
        Some(i) => format!("backend {i} sets {} inline", shown(field)),
        None => format!("it sets {} inline", shown(field)),
    };
    refused(format!(
        "{at}; a key is named by reference only (key_env = \"<ENV VARIABLE NAME>\")"
    ))
}

fn backend(i: usize, t: &toml::Table) -> Result<Backend, String> {
    let at = |why: String| refused(format!("backend {i}: {why}"));
    for field in t.keys() {
        if !matches!(
            field.as_str(),
            "name" | "base_url" | "models" | "key_env" | "target_port" | "seats" | "wires"
        ) {
            return Err(at(
                "it has an unknown setting (allowed: name, base_url, models, key_env, \
                 target_port, seats, wires)"
                    .into(),
            ));
        }
    }
    let string = |field: &str| -> Result<Option<&str>, String> {
        match t.get(field) {
            None => Ok(None),
            Some(toml::Value::String(s)) => Ok(Some(s.as_str())),
            Some(_) => Err(at(format!("`{field}` must be a string"))),
        }
    };
    let name = string("name")?.ok_or_else(|| at("`name` is missing".into()))?;
    if !valid_name(name) {
        return Err(at(
            "`name` must be 1-31 lowercase letters, digits or '-', starting with a letter or digit"
                .into(),
        ));
    }
    let url = string("base_url")?.ok_or_else(|| at("`base_url` is missing".into()))?;
    let mut target = target(url).map_err(at)?;
    match (t.get("target_port"), &mut target) {
        (None, _) => {}
        (Some(toml::Value::Integer(p)), Target::Service { target_port, .. }) => {
            *target_port = u16::try_from(*p)
                .ok()
                .filter(|p| *p != 0)
                .ok_or_else(|| at("`target_port` must be a port (1-65535)".into()))?;
        }
        (Some(toml::Value::Integer(_)), Target::Host { .. }) => {
            return Err(at(
                "`target_port` applies to a service base_url only (a host port is reached as is)"
                    .into(),
            ))
        }
        (Some(_), _) => return Err(at("`target_port` must be a port (1-65535)".into())),
    }
    let models = match t.get("models") {
        Some(toml::Value::Array(items)) if !items.is_empty() => items
            .iter()
            .map(|m| match m {
                toml::Value::String(s) if valid_model(s) => Ok(s.clone()),
                _ => Err(at(
                    "each model must be a model id (1-128 characters: letters, \
                     digits and . _ : - / @ +)"
                        .into(),
                )),
            })
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Err(at("`models` must be a non-empty list of model ids".into())),
    };
    for (j, m) in models.iter().enumerate() {
        if models[..j].contains(m) {
            return Err(at(format!("model {} is listed twice", j + 1)));
        }
    }
    let key_env = match string("key_env")? {
        None => None,
        Some(v) if valid_env_name(v) => Some(v.to_string()),
        // A key pasted where its variable's name belongs: refused, never repeated.
        Some(_) => {
            return Err(at("`key_env` must be the NAME of an environment variable \
                 (A-Z, 0-9 and _, not starting with a digit), never a key"
                .into()))
        }
    };
    let seats = word_list(t, "seats", KNOWN_SEATS, &["opencode"]).map_err(at)?;
    let wires = word_list(t, "wires", KNOWN_WIRES, &["chat"]).map_err(at)?;
    Ok(Backend {
        name: name.to_string(),
        target,
        models,
        key_env,
        seats,
        wires,
    })
}

/// A list of words from `allowed` (no repeats), or `default` when the field is absent. An
/// unknown word is refused without repeating it.
fn word_list(
    t: &toml::Table,
    field: &str,
    allowed: &[&str],
    default: &[&str],
) -> Result<Vec<String>, String> {
    let bad = || {
        format!(
            "`{field}` must be a non-empty list of: {}",
            allowed.join(", ")
        )
    };
    let Some(v) = t.get(field) else {
        return Ok(default.iter().map(|s| s.to_string()).collect());
    };
    let toml::Value::Array(items) = v else {
        return Err(bad());
    };
    if items.is_empty() {
        return Err(bad());
    }
    let mut out: Vec<String> = Vec::new();
    for item in items {
        match item {
            toml::Value::String(s) if allowed.contains(&s.as_str()) && !out.contains(s) => {
                out.push(s.clone())
            }
            _ => return Err(bad()),
        }
    }
    Ok(out)
}

fn valid_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 31
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

fn valid_model(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._:-/@+".contains(c))
        && !key_shaped(s)
}

/// A model id that has the shape of a credential: it would reach a seat file and the roster, so a
/// key pasted where a model name belongs is refused (the file is refused whole, the value never
/// repeated). Known key prefixes with a body, or a long run of mixed-case letters and digits (real
/// model ids are lowercase).
fn key_shaped(s: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "sk-",
        "sk_",
        "ghp_",
        "gho_",
        "ghs_",
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "AKIA",
        "AIza",
        "wk-",
    ];
    if PREFIXES.iter().any(|p| s.starts_with(p)) && s.len() >= 16 {
        return true;
    }
    s.len() >= 32
        && s.chars().any(|c| c.is_ascii_uppercase())
        && s.chars().any(|c| c.is_ascii_lowercase())
        && s.chars().any(|c| c.is_ascii_digit())
        && !s.contains([':', '.', '/', '@'])
}

fn valid_env_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_uppercase() || b[0] == b'_')
        && b.iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_')
}

fn dns_label(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 63
        && b[0].is_ascii_alphanumeric()
        && b[b.len() - 1].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// The backend a base URL names. Only `http://<host>:<port>/v1`, where host is the daemon host's
/// loopback, one of its aliases, or an in-cluster Service name.
fn target(url: &str) -> Result<Target, String> {
    const SHAPE: &str = "`base_url` must be http://<host>:<port>/v1, where <host> is 127.0.0.1, \
        localhost or a host alias (a port on the daemon's host) or <service>.<namespace>.svc \
        (an in-cluster service)";
    let rest = url.strip_prefix("http://").ok_or(SHAPE)?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if path.trim_end_matches('/') != API_PATH {
        return Err(SHAPE.into());
    }
    if authority.contains('@') {
        return Err("`base_url` must not carry credentials; name a key with key_env".into());
    }
    let (host, port) = authority.rsplit_once(':').ok_or(SHAPE)?;
    let port: u16 = port.parse().ok().filter(|p| *p != 0).ok_or(SHAPE)?;
    let host = host.to_ascii_lowercase();
    if matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]")
        || crate::seat_gateway::HOST_ALIASES.contains(&host.as_str())
    {
        return Ok(Target::Host { port });
    }
    let labels: Vec<&str> = host.split('.').collect();
    let service = match labels.as_slice() {
        [svc, ns, "svc"] | [svc, ns, "svc", "cluster", "local"] => Some((*svc, *ns)),
        _ => None,
    };
    match service {
        Some((svc, ns)) if dns_label(svc) && dns_label(ns) => Ok(Target::Service {
            host: host.clone(),
            service: svc.to_string(),
            namespace: ns.to_string(),
            port,
            target_port: port,
        }),
        _ => Err(SHAPE.into()),
    }
}

/// The gateway route of each declared backend that can be served now, the keys to place in the
/// broker (`(file, value)`, held in memory only) and one warning per backend left out (naming it
/// by position, never by a value from the file). `host_ip`:
/// the daemon host as the gateway reaches it (`None`: unresolved, so host backends are left out).
/// `env`: the daemon's env lookup (a key variable that is unset or empty leaves its backend out).
pub(crate) fn routes(
    models: &LocalModels,
    host_ip: Option<&str>,
    env: impl Fn(&str) -> Option<String>,
) -> (
    Vec<crate::seat_gateway::LocalRoute>,
    Vec<(String, String)>,
    Vec<String>,
) {
    let mut routes = Vec::new();
    let mut keys = Vec::new();
    let mut warnings = Vec::new();
    for (i, b) in models.backends.iter().enumerate() {
        let upstream = match (&b.target, host_ip) {
            (Target::Host { port }, Some(ip)) => format!("{ip}:{port}"),
            (Target::Host { .. }, None) => {
                warnings.push(format!(
                    "{LOCAL_MODELS_ENV}: backend {} is not served: the gateway could not \
                     resolve the daemon's host",
                    i + 1
                ));
                continue;
            }
            (Target::Service { host, port, .. }, _) => format!("{host}:{port}"),
        };
        let key = match &b.key_env {
            None => None,
            Some(var) => match env(var).filter(|v| !v.trim().is_empty()) {
                Some(v) => Some(v.trim().to_string()),
                None => {
                    warnings.push(format!(
                        "{LOCAL_MODELS_ENV}: backend {} is not served: the variable its \
                         key_env names is unset or empty in the daemon's environment",
                        i + 1
                    ));
                    continue;
                }
            },
        };
        if let Some(k) = key {
            keys.push((b.key_file(), k));
        }
        routes.push(crate::seat_gateway::LocalRoute {
            name: b.name.clone(),
            port: FIRST_PORT + i as u16,
            upstream,
            keyed: b.key_env.is_some(),
            models: b.models.clone(),
            seats: served_seats(b).0,
            wires: b.wires.clone(),
        });
    }
    (routes, keys, warnings)
}

/// The CLIs a backend serves now, and a note for each declared CLI it does not: the engine has
/// not admitted it ([`crate::seat_gateway::LOCAL_ROUTE_SEATS`]), or the backend lacks the wire it
/// needs ([`wire_needed`]). Never silent: the notes reach the status.
pub(crate) fn served_seats(b: &Backend) -> (Vec<String>, Vec<String>) {
    let (mut served, mut notes) = (Vec::new(), Vec::new());
    for cli in &b.seats {
        if !crate::seat_gateway::LOCAL_ROUTE_SEATS.contains(&cli.as_str()) {
            notes.push(format!("cli_not_admitted:{cli}"));
        } else if let Some(w) = wire_needed(cli).filter(|w| !b.wires.iter().any(|x| x == w)) {
            notes.push(format!("wire_missing:{cli}:{w}"));
        } else {
            served.push(cli.clone());
        }
    }
    (served, notes)
}

/// What the gateway did with each declared backend at its last provision, for the roster and
/// Settings (names and fixed words only, never a value from the file or a key).
pub(crate) fn statuses(
    models: &LocalModels,
    served: &[crate::seat_gateway::LocalRoute],
    host_resolved: bool,
    env: impl Fn(&str) -> Option<String>,
) -> Vec<crate::seat_gateway::LocalStatus> {
    models
        .backends
        .iter()
        .map(|b| {
            let state = if served.iter().any(|r| r.name == b.name) {
                let (seats, notes) = served_seats(b);
                // A route no admitted CLI can use (every declared CLI is unadmitted or lacks its
                // wire) is not "routed": it serves nobody.
                match (seats.is_empty(), notes.is_empty()) {
                    (true, _) => format!("not_served; {}", notes.join(", ")),
                    (false, true) => "routed".to_string(),
                    (false, false) => format!("routed; {}", notes.join(", ")),
                }
            } else if matches!(b.target, Target::Host { .. }) && !host_resolved {
                "host_unresolved".to_string()
            } else if b
                .key_env
                .as_deref()
                .is_some_and(|v| env(v).filter(|x| !x.trim().is_empty()).is_none())
            {
                "key_missing".to_string()
            } else {
                "not_served".to_string()
            };
            crate::seat_gateway::LocalStatus {
                name: b.name.clone(),
                state,
            }
        })
        .collect()
}

/// The roster's view of the local models of one CLI: `<provider id>/<model>` as the CLI takes
/// them (opencode `-m local-x/m`, pi `--provider local-x --model m`, codex `-m m` with provider
/// `local-x`), for each backend that is enabled for it and served.
pub(crate) fn model_ids_for(models: &LocalModels, cli: &str) -> Vec<String> {
    models
        .backends
        .iter()
        .filter(|b| served_seats(b).0.iter().any(|s| s == cli))
        .flat_map(|b| {
            b.models
                .iter()
                .map(move |m| format!("{PROVIDER_PREFIX}{}/{m}", b.name))
        })
        .collect()
}

/// The in-cluster services the declared backends name, `(namespace, pod port)`: the gateway's
/// egress policy admits each (the Service's `targetPort`, which the policy sees).
pub(crate) fn service_ports(models: &LocalModels) -> Vec<(String, u16)> {
    let mut out: Vec<(String, u16)> = Vec::new();
    for b in &models.backends {
        if let Target::Service {
            namespace,
            target_port,
            ..
        } = &b.target
        {
            if !out.iter().any(|(n, p)| n == namespace && p == target_port) {
                out.push((namespace.clone(), *target_port));
            }
        }
    }
    out
}

/// The host ports the declared backends name: the gateway's egress policy admits each on the
/// daemon host's address.
pub(crate) fn host_ports(models: &LocalModels) -> Vec<u16> {
    let mut out: Vec<u16> = Vec::new();
    for b in &models.backends {
        if let Target::Host { port } = b.target {
            if !out.contains(&port) {
                out.push(port);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLLAMA: &str = r#"
[[backend]]
name = "ollama"
base_url = "http://127.0.0.1:11434/v1"
models = ["qwen3-coder:30b", "llama3.3"]
"#;

    #[test]
    fn the_reference_ollama_backend_is_a_port_on_the_daemon_host() {
        let m = parse(OLLAMA).unwrap();
        assert_eq!(
            m.backends,
            vec![Backend {
                name: "ollama".into(),
                target: Target::Host { port: 11434 },
                models: vec!["qwen3-coder:30b".into(), "llama3.3".into()],
                key_env: None,
                seats: vec!["opencode".into()],
                wires: vec!["chat".into()],
            }]
        );
        assert_eq!(m.default, None);
        assert_eq!(
            model_ids_for(&m, "opencode"),
            vec!["local-ollama/qwen3-coder:30b", "local-ollama/llama3.3"]
        );
    }

    /// Every loopback spelling and every host alias means the daemon host: the alias the operator
    /// happened to write is never used, the gateway's resolved address is.
    #[test]
    fn loopback_and_host_aliases_all_mean_the_daemon_host() {
        for host in ["localhost", "[::1]", "LOCALHOST"]
            .into_iter()
            .chain(crate::seat_gateway::HOST_ALIASES.iter().copied())
        {
            let text = OLLAMA.replace("127.0.0.1", host);
            assert_eq!(
                parse(&text).unwrap().backends[0].target,
                Target::Host { port: 11434 },
                "{host}"
            );
        }
        let (served, _, warnings) = routes(&parse(OLLAMA).unwrap(), Some("192.168.5.2"), |_| None);
        assert!(warnings.is_empty());
        assert_eq!(served[0].upstream, "192.168.5.2:11434");
        assert_eq!(served[0].port, 4100);
        assert!(!served[0].keyed);
        // Unresolved host: the backend is left out, with a warning naming its position.
        let (served, _, warnings) = routes(&parse(OLLAMA).unwrap(), None, |_| None);
        assert!(served.is_empty());
        assert!(
            warnings[0].contains("backend 1 is not served"),
            "{warnings:?}"
        );
        assert!(!warnings[0].contains("ollama"), "{warnings:?}");
    }

    #[test]
    fn a_service_backend_and_the_default_model() {
        let text = r#"
default = "vllm/qwen3"
[[backend]]
name = "ollama"
base_url = "http://localhost:11434/v1/"
models = ["llama3.3"]
[[backend]]
name = "vllm"
base_url = "http://vllm.models.svc.cluster.local:8000/v1"
models = ["qwen3"]
key_env = "VLLM_API_KEY"
"#;
        let m = parse(text).unwrap();
        assert_eq!(
            m.backends[1].target,
            Target::Service {
                host: "vllm.models.svc.cluster.local".into(),
                service: "vllm".into(),
                namespace: "models".into(),
                port: 8000,
                target_port: 8000,
            }
        );
        assert_eq!(m.default, Some(("vllm".into(), "qwen3".into())));
        assert_eq!(service_ports(&m), vec![("models".to_string(), 8000)]);
        assert_eq!(host_ports(&m), vec![11434]);
        let (served, keys, warnings) = routes(&m, Some("10.0.0.9"), |v| {
            (v == "VLLM_API_KEY").then(|| "made-up-test-value".to_string()) // ggignore: test value
        });
        assert!(warnings.is_empty());
        assert_eq!(served[1].port, 4101);
        assert_eq!(served[1].upstream, "vllm.models.svc.cluster.local:8000");
        assert!(served[1].keyed);
        assert_eq!(
            keys,
            vec![(
                "local.vllm.key".to_string(),
                "made-up-test-value".to_string()
            )]
        );
        // An unset key variable leaves that backend out and keeps the others (ports stay put).
        let (served, keys, warnings) = routes(&m, Some("10.0.0.9"), |_| None);
        assert_eq!(served.len(), 1);
        assert_eq!(served[0].port, 4100);
        assert!(keys.is_empty());
        assert!(
            warnings[0].contains("backend 2 is not served"),
            "{warnings:?}"
        );
        assert!(warnings[0].contains("key_env"), "{warnings:?}");
        assert!(!warnings[0].contains("VLLM_API_KEY"), "{warnings:?}");
    }

    /// core#2204 review: a Service whose port maps to another pod port declares it, and the
    /// gateway's egress admits the pod port (the policy applies after the Service's translation).
    #[test]
    fn a_service_target_port_is_what_the_gateway_egress_admits() {
        let svc = |extra: &str| {
            format!(
                "[[backend]]\nname = \"vllm\"\nbase_url = \"http://vllm.models.svc:80/v1\"\n\
                 models = [\"qwen3\"]\n{extra}"
            )
        };
        let m = parse(&svc("target_port = 8000\n")).unwrap();
        assert_eq!(service_ports(&m), vec![("models".to_string(), 8000)]);
        let (served, _, _) = routes(&m, None, |_| None);
        // The gateway still sends to the Service's own port; only its egress names the pod's.
        assert_eq!(served[0].upstream, "vllm.models.svc:80");
        // Not declared: the Service's port.
        let m = parse(&svc("")).unwrap();
        assert_eq!(service_ports(&m), vec![("models".to_string(), 80)]);
        for bad in [
            "target_port = 0",
            "target_port = 70000",
            "target_port = \"8000\"",
        ] {
            let e = parse(&svc(&format!("{bad}\n"))).unwrap_err();
            assert!(e.contains("`target_port`"), "{bad}: {e}");
        }
        let e = parse(&format!("{OLLAMA}target_port = 8000\n")).unwrap_err();
        assert!(e.contains("service base_url only"), "{e}");
    }

    /// core#2204 review: one Service is one server however its host is spelled, so a second name
    /// for it is refused like a repeated host port.
    #[test]
    fn a_service_short_and_full_name_are_one_server() {
        let text = r#"
[[backend]]
name = "a"
base_url = "http://vllm.models.svc:8000/v1"
models = ["qwen3"]
[[backend]]
name = "b"
base_url = "http://vllm.models.svc.cluster.local:8000/v1"
models = ["qwen3"]
"#;
        let e = parse(text).unwrap_err();
        assert!(
            e.contains("backend 2 has the same server as backend 1"),
            "{e}"
        );
        // Another port or another namespace is another server.
        assert!(parse(&text.replace("cluster.local:8000", "cluster.local:8001")).is_ok());
        assert!(parse(&text.replace("vllm.models.svc.cluster", "vllm.other.svc.cluster")).is_ok());
    }

    /// core#2204 review: a key can be made only of the characters a name or a variable name
    /// allows; pasted there, it is still never repeated by an error or a warning.
    #[test]
    fn a_key_that_looks_like_a_name_or_variable_is_never_repeated() {
        let lower = "q7xk2mv9ab3n"; // ggignore: made-up test value
        let upper = "Q7XK2MV9AB3NZT"; // ggignore: made-up test value
                                      // As a name, with every later check failing in turn.
        for rest in [
            "",
            "base_url = \"http://127.0.0.1:11434\"\n",
            "base_url = \"http://127.0.0.1:11434/v1\"\n",
            "base_url = \"http://127.0.0.1:11434/v1\"\nmodels = [\"a b\"]\n",
            "base_url = \"http://127.0.0.1:11434/v1\"\nmodels = [\"a\", \"a\"]\n",
            "base_url = \"http://127.0.0.1:11434/v1\"\nmodels = [\"a\"]\nkey_env = \"x\"\n",
        ] {
            let text = format!("[[backend]]\nname = \"{lower}\"\n{rest}");
            let e = parse(&text).unwrap_err();
            assert!(!e.contains(lower), "the value leaked: {e}");
        }
        // A repeated name, and a second name for one server.
        let one = format!(
            "[[backend]]\nname = \"{lower}\"\nbase_url = \"http://127.0.0.1:11434/v1\"\n\
             models = [\"a\"]\n"
        );
        for text in [
            format!("{one}{one}"),
            format!("{one}{}", one.replace(lower, "other")),
            format!("{}{one}", one.replace(lower, "other")),
        ] {
            let e = parse(&text).unwrap_err();
            assert!(!e.contains(lower), "the value leaked: {e}");
        }
        // As a key_env whose variable is unset, and as a name with no resolved host.
        let m = parse(&format!("{one}key_env = \"{upper}\"\n")).unwrap();
        let (_, keys, warnings) = routes(&m, Some("10.0.0.9"), |_| None);
        assert!(keys.is_empty());
        let (_, _, unresolved) = routes(&m, None, |_| None);
        for w in warnings.iter().chain(&unresolved) {
            assert!(
                !w.contains(upper) && !w.contains(lower),
                "the value leaked: {w}"
            );
        }
        assert_eq!(warnings.len() + unresolved.len(), 2);
    }

    /// core#2204 review: the README's example parses, with its optional lines enabled too (the
    /// top-level `default` must come before the first `[[backend]]`).
    #[test]
    fn the_documented_example_parses_with_its_options_enabled() {
        // A Windows checkout may turn the README's line endings into CRLF.
        let readme = include_str!("../README.md").replace("\r\n", "\n");
        let section = readme
            .split("**Local models for governed seats.**")
            .nth(1)
            .expect("the README section");
        let toml_block = section
            .split("```toml\n")
            .nth(1)
            .and_then(|b| b.split("```").next())
            .expect("the README example");
        let plain = parse(toml_block).unwrap();
        assert_eq!(plain.default, None);
        let enabled: String = toml_block
            .lines()
            .map(|l| match l.strip_prefix("# ") {
                Some(rest) if rest.starts_with("default") => rest,
                _ => l,
            })
            .map(|l| format!("{l}\n"))
            .collect();
        assert_ne!(enabled, toml_block, "the example shows an optional default");
        let m = parse(&enabled).unwrap();
        assert!(m.default.is_some(), "{enabled}");
    }

    /// T4 (core#2204): a key written inline, under any credential field name, refuses the whole
    /// file, and the error never carries the value.
    #[test]
    fn an_inline_key_refuses_the_whole_file_and_is_never_repeated() {
        let secret = "sk-local-made-up-test-value-0001"; // ggignore: made-up test value
        for field in [
            "key",
            "api_key",
            "apiKey",
            "API-KEY",
            "token",
            "access_token",
            "secret",
            "password",
            "bearer",
            "Authorization",
        ] {
            for text in [
                format!("{OLLAMA}{field} = \"{secret}\"\n"),
                format!("{field} = \"{secret}\"\n{OLLAMA}"),
            ] {
                let e = parse(&text).unwrap_err();
                assert!(e.contains("refused"), "{field}: {e}");
                assert!(e.contains("inline"), "{field}: {e}");
                assert!(e.contains("key_env"), "{field}: {e}");
                assert!(!e.contains(secret), "{field}: the value leaked: {e}");
                assert!(!e.contains("sk-"), "{field}: {e}");
            }
        }
    }

    /// T4: a key pasted where its variable's NAME belongs, in a base URL's userinfo, or on a line
    /// that is not valid TOML, is refused without being repeated.
    #[test]
    fn a_key_shaped_reference_is_refused_without_its_value() {
        let secret = "sk-local-made-up-test-value-0002"; // ggignore: made-up test value
        let cases = [
            format!("{OLLAMA}key_env = \"{secret}\"\n"),
            format!("{OLLAMA}key_env = \"Bearer {secret}\"\n"),
            OLLAMA.replace("127.0.0.1", &format!("user:{secret}@127.0.0.1")),
            format!("{OLLAMA}key_env = {secret}\n"),
            format!("{OLLAMA}{secret} = 1\n"),
            format!("{OLLAMA}models2 = \"{secret}\"\n"),
        ];
        for text in &cases {
            let e = parse(text).unwrap_err();
            assert!(e.contains("refused"), "{e}");
            assert!(!e.contains(secret), "the value leaked: {e}");
        }
    }

    #[test]
    fn other_base_urls_names_and_models_are_refused() {
        for url in [
            "https://127.0.0.1:11434/v1",
            "http://127.0.0.1:11434",
            "http://127.0.0.1:11434/api",
            "http://127.0.0.1/v1",
            "http://127.0.0.1:0/v1",
            "http://api.example.com:443/v1",
            "http://10.0.0.5:11434/v1",
            "http://vllm.svc:8000/v1",
            "http://Bad_Name.ns.svc:8000/v1",
        ] {
            let e = parse(&OLLAMA.replace("http://127.0.0.1:11434/v1", url)).unwrap_err();
            assert!(e.contains("base_url"), "{url}: {e}");
        }
        for name in ["", "Ollama", "-x", "a_b", &"a".repeat(32)] {
            let e = parse(&OLLAMA.replace("\"ollama\"", &format!("\"{name}\""))).unwrap_err();
            assert!(e.contains("`name`"), "{name}: {e}");
        }
        assert!(parse(&OLLAMA.replace("\"llama3.3\"", "\"bad model\"")).is_err());
        assert!(parse(&OLLAMA.replace("\"llama3.3\"", "\"qwen3-coder:30b\"")).is_err());
        assert!(
            parse(&format!("{OLLAMA}{}", OLLAMA)).is_err(),
            "repeated name"
        );
        let twice = format!("{OLLAMA}{}", OLLAMA.replace("\"ollama\"", "\"again\""));
        assert!(parse(&twice).unwrap_err().contains("same server"));
        assert!(parse(&format!("default = \"ollama/nope\"\n{OLLAMA}")).is_err());
        let many: String = (0..17)
            .map(|i| OLLAMA.replace("\"ollama\"", &format!("\"b{i}\"")))
            .collect();
        assert!(parse(&many).unwrap_err().contains("at most 16"));
    }

    #[test]
    fn unset_or_empty_env_declares_nothing() {
        let _env = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        std::env::remove_var(LOCAL_MODELS_ENV);
        assert_eq!(from_env().unwrap(), LocalModels::default());
        std::env::set_var(LOCAL_MODELS_ENV, "");
        assert_eq!(from_env().unwrap(), LocalModels::default());
        std::env::set_var(LOCAL_MODELS_ENV, "/nonexistent/wicked-local-models.toml");
        assert!(from_env().unwrap_err().contains("could not be read"));
        std::env::remove_var(LOCAL_MODELS_ENV);
    }

    const MULTI: &str = r#"
[defaults]
pi = "ollama/qwen3-coder:30b"
codex = "ollama/llama3.3"

[[backend]]
name = "ollama"
base_url = "http://127.0.0.1:11434/v1"
models = ["qwen3-coder:30b", "llama3.3"]
seats = ["opencode", "pi", "codex", "claude"]
wires = ["chat", "responses"]
"#;

    /// core#2204 follow-up: `seats`, `wires` and `[defaults]` parse; a file written for #2207
    /// (none of them) still means opencode on the chat wire.
    #[test]
    fn seats_wires_and_per_cli_defaults() {
        let m = parse(MULTI).unwrap();
        assert_eq!(m.backends[0].seats, ["opencode", "pi", "codex", "claude"]);
        assert_eq!(m.backends[0].wires, ["chat", "responses"]);
        assert_eq!(
            m.cli_defaults,
            vec![
                (
                    "codex".to_string(),
                    "ollama".to_string(),
                    "llama3.3".to_string()
                ),
                (
                    "pi".to_string(),
                    "ollama".to_string(),
                    "qwen3-coder:30b".to_string()
                ),
            ]
        );
        let old = parse(OLLAMA).unwrap();
        assert_eq!(old.backends[0].seats, ["opencode"]);
        assert_eq!(old.backends[0].wires, ["chat"]);
        assert!(old.cli_defaults.is_empty());
        // `[defaults] opencode` is the top-level `default`; naming both is refused.
        let m = parse(&MULTI.replace("pi = ", "opencode = ")).unwrap();
        assert_eq!(m.default, Some(("ollama".into(), "qwen3-coder:30b".into())));
        let e = parse(&format!(
            "default = \"ollama/llama3.3\"\n{}",
            MULTI.replace("pi = ", "opencode = ")
        ))
        .unwrap_err();
        assert!(e.contains("set twice"), "{e}");
    }

    #[test]
    fn bad_seats_wires_and_defaults_are_refused_without_repeating_them() {
        for (bad, why) in [
            ("seats = [\"vim\"]", "`seats`"),
            ("seats = []", "`seats`"),
            ("seats = \"pi\"", "`seats`"),
            ("seats = [\"pi\", \"pi\"]", "`seats`"),
            ("wires = [\"grpc\"]", "`wires`"),
        ] {
            let text = OLLAMA.to_string() + bad + "\n";
            let e = parse(&text).unwrap_err();
            assert!(e.contains(why), "{bad}: {e}");
            assert!(!e.contains("vim") && !e.contains("grpc"), "{e}");
        }
        for bad in [
            "[defaults]\nvim = \"ollama/llama3.3\"\n",
            "[defaults]\npi = \"nope/llama3.3\"\n",
            "[defaults]\npi = 3\n",
        ] {
            assert!(parse(&format!("{bad}{OLLAMA}")).is_err(), "{bad}");
        }
        // An inline key inside the new tables still refuses the file.
        let e = parse(&format!("{OLLAMA}\n[defaults]\napikey = \"x\"\n")).unwrap_err();
        assert!(e.contains("inline") && e.contains("key_env"), "{e}");
    }

    /// The admission table: a CLI the engine has not admitted (codex, claude) and one whose wire the
    /// backend lacks (opencode or pi without `chat`) are named, never silently dropped, and mint no
    /// key; the rest are served.
    #[test]
    fn a_cli_is_served_only_when_admitted_and_its_wire_is_there() {
        let m = parse(MULTI).unwrap();
        let (served, notes) = served_seats(&m.backends[0]);
        assert_eq!(served, ["opencode", "pi"]);
        assert_eq!(notes, ["cli_not_admitted:codex", "cli_not_admitted:claude"]);
        let chat_only = parse(&MULTI.replace("wires = [\"chat\", \"responses\"]", "")).unwrap();
        let (served, notes) = served_seats(&chat_only.backends[0]);
        assert_eq!(served, ["opencode", "pi"]);
        assert_eq!(notes, ["cli_not_admitted:codex", "cli_not_admitted:claude"]);
        // A Responses-only backend serves neither opencode nor pi (both speak chat completions),
        // and a Messages-only one serves no admitted CLI at all.
        let responses_only = parse(&MULTI.replace(
            "wires = [\"chat\", \"responses\"]",
            "wires = [\"responses\"]",
        ))
        .unwrap();
        let (served, notes) = served_seats(&responses_only.backends[0]);
        assert!(served.is_empty());
        assert_eq!(
            notes,
            [
                "wire_missing:opencode:chat",
                "wire_missing:pi:chat",
                "cli_not_admitted:codex",
                "cli_not_admitted:claude"
            ]
        );
        let messages_only = parse(&MULTI.replace(
            "wires = [\"chat\", \"responses\"]",
            "wires = [\"messages\"]",
        ))
        .unwrap();
        assert!(served_seats(&messages_only.backends[0]).0.is_empty());
        assert_eq!(
            model_ids_for(&m, "pi"),
            ["local-ollama/qwen3-coder:30b", "local-ollama/llama3.3"]
        );
        assert!(model_ids_for(&m, "claude").is_empty());
        let (routes, _, _) = routes(&m, Some("192.168.5.2"), |_| None);
        assert_eq!(routes[0].seats, ["opencode", "pi"]);
        assert_eq!(routes[0].wires, ["chat", "responses"]);
    }

    /// The status of each backend: what the gateway did, in fixed words and names only.
    #[test]
    fn status_names_what_happened_to_each_backend() {
        let text = format!(
            "{MULTI}\n[[backend]]\nname = \"vllm\"\nbase_url = \"http://127.0.0.1:8000/v1\"\n\
             models = [\"q\"]\nkey_env = \"VLLM_API_KEY\"\n"
        );
        let m = parse(&text).unwrap();
        let (served, _, _) = routes(&m, Some("10.0.0.9"), |_| None);
        let st = statuses(&m, &served, true, |_| None);
        assert_eq!(
            st[0].state,
            "routed; cli_not_admitted:codex, cli_not_admitted:claude"
        );
        assert_eq!(
            (st[1].name.as_str(), st[1].state.as_str()),
            ("vllm", "key_missing")
        );
        let (served, _, _) = routes(&m, None, |_| None);
        let st = statuses(&m, &served, false, |_| None);
        assert!(st.iter().all(|s| s.state == "host_unresolved"), "{st:?}");
        let (served, _, _) = routes(&parse(OLLAMA).unwrap(), Some("10.0.0.9"), |_| None);
        let st = statuses(&parse(OLLAMA).unwrap(), &served, true, |_| None);
        assert_eq!(st[0].state, "routed");
    }

    /// A backend no admitted CLI can use serves nobody: it is `not_served`, never `routed`.
    #[test]
    fn a_backend_that_serves_no_cli_is_not_routed() {
        let text = format!("{OLLAMA}seats = [\"codex\", \"claude\"]\n");
        let m = parse(&text).unwrap();
        let (served, _, _) = routes(&m, Some("10.0.0.9"), |_| None);
        let st = statuses(&m, &served, true, |_| None);
        assert_eq!(
            st[0].state,
            "not_served; cli_not_admitted:codex, cli_not_admitted:claude"
        );
        // opencode on a Responses-only backend: no seat can use it either.
        let text = format!("{OLLAMA}wires = [\"responses\"]\n");
        let m = parse(&text).unwrap();
        let (served, _, _) = routes(&m, Some("10.0.0.9"), |_| None);
        assert_eq!(
            statuses(&m, &served, true, |_| None)[0].state,
            "not_served; wire_missing:opencode:chat"
        );
    }

    /// A credential pasted where a model id belongs is refused whole (it would reach a seat file
    /// and the roster), without repeating it; real model ids are unaffected.
    #[test]
    fn a_key_shaped_model_id_is_refused() {
        for bad in [
            "sk-proj-abcdefghijklmnopqrstuvwx", // ggignore: made-up test value
            "ghp_abcdefghijklmnopqrstuvwxyz0123", // ggignore: made-up test value
            "wk-0123456789abcdef0123456789abcdef", // ggignore: made-up test value
            "AbCdEfGh0123456789AbCdEfGh0123456789", // ggignore: made-up test value
        ] {
            let text = OLLAMA.replace("\"llama3.3\"", &format!("\"{bad}\""));
            let e = parse(&text).unwrap_err();
            assert!(e.contains("model id"), "{bad}: {e}");
            assert!(!e.contains(bad), "{e}");
        }
        for ok in [
            "meta-llama/Llama-3.3-70B-Instruct",
            "llama3.3",
            "gemma4:26b",
            "hf.co/org/model-Q4_K_M",
        ] {
            assert!(
                parse(&OLLAMA.replace("\"llama3.3\"", &format!("\"{ok}\""))).is_ok(),
                "{ok}"
            );
        }
    }
}
