//! (core#2204) Operator-declared local model backends: OpenAI-compatible servers (Ollama, LM
//! Studio, vLLM, a llama.cpp server) that governed seats reach as gateway routes.
//!
//! The daemon reads the TOML file [`LOCAL_MODELS_ENV`] names each time it provisions its gateway
//! (like `WICKED_SEAT_EGRESS_HOSTS`: replaced, never merged):
//!
//! ```toml
//! [[backend]]
//! name = "ollama"                          # opencode provider id `local-ollama`
//! base_url = "http://127.0.0.1:11434/v1"   # the URL that works ON THE HOST
//! models = ["qwen3-coder:30b"]
//! # key_env = "VLLM_API_KEY"               # optional: the NAME of a daemon env variable
//!
//! # default = "ollama/qwen3-coder:30b"     # optional: opencode's default model
//! ```
//!
//! A seat never reaches the backend itself: the gateway proxies `http://agw:<port>/v1` to it, and
//! the backend's address is only in the gateway's own egress policy. A loopback or host-alias base
//! URL means a port on the daemon's host, which the gateway reaches at the address it resolves
//! for the host ([`crate::seat_gateway::HOST_ALIASES`]); no alias is ever assumed. A key is named
//! by reference only: a file that writes one inline is refused whole, and no error names a value.

use std::path::Path;

/// The env variable naming the operator's local-backends file.
pub(crate) const LOCAL_MODELS_ENV: &str = "WICKED_LOCAL_MODELS_FILE";
/// The gateway listener of the first declared backend; the N-th declared backend (0-based)
/// listens on `FIRST_PORT + N`. The whole block is a seat port (`container_floor::GATEWAY_PORTS`).
pub(crate) const FIRST_PORT: u16 = 4100;
/// At most this many backends (the port block 4100-4115).
pub(crate) const MAX_BACKENDS: usize = 16;
/// The opencode provider id of backend `name` is `local-<name>`.
pub(crate) const PROVIDER_PREFIX: &str = "local-";
/// The only API path a backend's base URL may name (every OpenAI-compatible server serves it).
const API_PATH: &str = "/v1";

/// Where a backend listens, as the operator declared it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    /// A port on the daemon's host (a loopback or host-alias base URL).
    Host { port: u16 },
    /// An in-cluster Service: `<svc>.<namespace>.svc[.cluster.local]:<port>`.
    Service {
        host: String,
        namespace: String,
        port: u16,
    },
}

/// One declared backend, validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Backend {
    pub(crate) name: String,
    pub(crate) target: Target,
    pub(crate) models: Vec<String>,
    /// The NAME of the daemon env variable holding its key; `None` = no key.
    pub(crate) key_env: Option<String>,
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
    /// `(backend name, model)`, both declared.
    pub(crate) default: Option<(String, String)>,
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

/// Validate the file's text. Errors name a backend by its position (and its name once that is
/// valid) and a field by its name; they never repeat a value, since a mistyped file may hold a
/// key where a name was meant.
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
            _ => {
                return Err(refused(
                    "it has an unknown top-level setting (allowed: [[backend]] and default)",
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
        if out.backends[..i].iter().any(|o| o.name == b.name) {
            return Err(refused(format!(
                "backend {} repeats the name \"{}\"",
                i + 1,
                b.name
            )));
        }
        // One backend per server: the gateway's record names a backend by the address it sent
        // the request to, so two names for one address could not be told apart.
        if let Some(o) = out.backends[..i].iter().find(|o| o.target == b.target) {
            return Err(refused(format!(
                "backend \"{}\" has the same base_url as backend \"{}\"; declare one server once",
                b.name, o.name
            )));
        }
    }
    if let Some(d) = default {
        let found = d.split_once('/').and_then(|(name, model)| {
            out.backends
                .iter()
                .find(|b| b.name == name && b.models.iter().any(|m| m == model))
                .map(|_| (name.to_string(), model.to_string()))
        });
        out.default = Some(found.ok_or_else(|| {
            refused("`default` must be \"<backend name>/<model>\" naming a declared model")
        })?);
    }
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
        if !matches!(field.as_str(), "name" | "base_url" | "models" | "key_env") {
            return Err(at(
                "it has an unknown setting (allowed: name, base_url, models, key_env)".into(),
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
    let at = |why: String| refused(format!("backend {i} (\"{name}\"): {why}"));
    let url = string("base_url")?.ok_or_else(|| at("`base_url` is missing".into()))?;
    let target = target(url).map_err(at)?;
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
    Ok(Backend {
        name: name.to_string(),
        target,
        models,
        key_env,
    })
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
            namespace: ns.to_string(),
            port,
        }),
        _ => Err(SHAPE.into()),
    }
}

/// The gateway route of each declared backend that can be served now, the keys to place in the
/// broker (`(file, value)`, held in memory only) and one warning per backend left out. `host_ip`:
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
                    "{LOCAL_MODELS_ENV}: backend \"{}\" is not served: the gateway could not \
                     resolve the daemon's host",
                    b.name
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
                        "{LOCAL_MODELS_ENV}: backend \"{}\" is not served: its key variable \
                         {var} is unset or empty",
                        b.name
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
        });
    }
    (routes, keys, warnings)
}

/// The in-cluster services the declared backends name, `(namespace, port)`: the gateway's egress
/// policy admits each.
pub(crate) fn service_ports(models: &LocalModels) -> Vec<(String, u16)> {
    let mut out: Vec<(String, u16)> = Vec::new();
    for b in &models.backends {
        if let Target::Service {
            namespace, port, ..
        } = &b.target
        {
            if !out.iter().any(|(n, p)| n == namespace && p == port) {
                out.push((namespace.clone(), *port));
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

/// The roster's view of opencode's local models: `local-<backend>/<model>`, as `-m` takes them.
pub(crate) fn opencode_model_ids(models: &LocalModels) -> Vec<String> {
    models
        .backends
        .iter()
        .flat_map(|b| {
            b.models
                .iter()
                .map(move |m| format!("{PROVIDER_PREFIX}{}/{m}", b.name))
        })
        .collect()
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
            }]
        );
        assert_eq!(m.default, None);
        assert_eq!(
            opencode_model_ids(&m),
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
        // Unresolved host: the backend is left out, with a warning naming it.
        let (served, _, warnings) = routes(&parse(OLLAMA).unwrap(), None, |_| None);
        assert!(served.is_empty());
        assert!(warnings[0].contains("\"ollama\""), "{warnings:?}");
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
                namespace: "models".into(),
                port: 8000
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
        assert!(warnings[0].contains("VLLM_API_KEY"), "{warnings:?}");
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
        assert!(parse(&twice).unwrap_err().contains("same base_url"));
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
}
