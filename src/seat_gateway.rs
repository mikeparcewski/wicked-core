//! Shared model gateway configuration, route rendering, and credential publication state.
//!
//! [`crate::k8s::gw`] runs the gateway pod and applies the configuration. Seats receive
//! revocable unit keys; provider credentials stay in the broker. Atomic configuration files
//! and journals preserve key revocation and sign-in recovery across publication failures.

#![cfg_attr(not(unix), allow(dead_code))]
// agy lg-r1 A7: callers remain available.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::seat_credentials::CredentialKind;

/// The OSS gateway image whose config shape the fixture proves.
pub(crate) const GATEWAY_IMAGE: &str = "ghcr.io/agentgateway/agentgateway:v1.6.0";

/// A route probe whose FOUND address is kept for the process; a miss is not (agy gw-r1 F-05: a
/// transient failure, a cold helper image, must not refuse every later claude unit).
pub(crate) fn probe_once(
    cell: &Mutex<Option<String>>,
    probe: impl FnOnce() -> Option<String>,
) -> Option<String> {
    if let Some(up) = cell.lock().ok().and_then(|c| c.clone()) {
        return Some(up);
    }
    let found = probe();
    if let (Some(up), Ok(mut c)) = (&found, cell.lock()) {
        *c = Some(up.clone());
    }
    found
}

/// The host aliases the container desktops give for the host's loopback, in probe order.
pub(crate) const HOST_ALIASES: &[&str] = &[
    "host.lima.internal",
    "host.docker.internal",
    "host.containers.internal",
    "host.rancher-desktop.internal",
];

/// The daemons' gateway dirs this process has taken over or started (their keys are its own).
pub(crate) static OWNED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

static CONFIG_LOCK: Mutex<()> = Mutex::new(());

/// The engine's readiness listener: the served key list, answered by the gateway itself (no
/// upstream). Never a seat port; probed from inside the gateway's own network namespace.
pub(crate) const READY_PORT: u16 = 4999;

/// The config input, independent of the runtime CLI and agentgateway's wire representation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GatewayConfig {
    pub(crate) units: Vec<UnitKey>,
    pub(crate) providers: Vec<ModelRoute>,
    pub(crate) egress_hosts: Vec<String>,
    /// `host:port` of the engine's gate-hook relay as the gateway reaches it (the host's
    /// loopback through the runtime's host alias); `None` = no hook route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) hook_upstream: Option<String>,
    /// `host:port` of crew's MCP broker as the gateway reaches it; `None` = no MCP route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) mcp_upstream: Option<String>,
    /// The signed-in ChatGPT account of each ChatGPT route, keyed by the route's credential file
    /// (an identifier, not a credential: the broker holds the token). agentgateway v1.6.0 sets
    /// request headers from literals only, so the route carries it here; absent = signed out
    /// (the header is removed and the upstream refuses).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) chatgpt_accounts: std::collections::BTreeMap<String, String>,
    /// The Copilot API host of each Copilot route's credential, keyed by credential file (the
    /// account's plan endpoint, e.g. `api.individual.githubcopilot.com`); absent = the default.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) copilot_hosts: std::collections::BTreeMap<String, String>,
    /// The models the copilot CLI's sign-in may use, keyed by its route's credential file, as
    /// the broker read them with that credential (identifiers, never credentials). A copilot
    /// seat runs only one of these; absent = not resolved yet, and its units are refused.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) copilot_models:
        std::collections::BTreeMap<String, crate::copilot_account::CopilotAccount>,
    /// Read-only: the single ChatGPT account an earlier engine persisted (codex's route). It is
    /// folded into [`Self::chatgpt_accounts`] on load and never written again.
    #[serde(default, rename = "chatgpt_account", skip_serializing)]
    pub(crate) legacy_chatgpt_account: Option<String>,
    /// (core#2204) The operator's local model backends this daemon serves
    /// ([`crate::local_models`]), replaced on every provision like [`Self::egress_hosts`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) local_routes: Vec<LocalRoute>,
    /// (core#2204) opencode's default model among them, `<backend>/<model>`; `None` = the
    /// subscription default, else the first local model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) local_default: Option<String>,
    /// The other admitted CLIs' defaults, `cli` -> `<backend>/<model>`.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) local_cli_defaults: std::collections::BTreeMap<String, String>,
    /// What the last provision did with each declared backend.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) local_status: Vec<LocalStatus>,
}

/// (core#2204) One operator-declared local model backend as a gateway route: the listener seats
/// reach (`http://agw:<port>/v1`) and the upstream only the gateway reaches. Never a credential:
/// a keyed backend's key is in the broker file [`crate::local_models::key_file`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LocalRoute {
    pub(crate) name: String,
    pub(crate) port: u16,
    /// `ip:port` (the daemon host as the gateway resolved it) or `<service host>:port`.
    pub(crate) upstream: String,
    /// The broker holds a key for it, sent upstream as the bearer.
    pub(crate) keyed: bool,
    pub(crate) models: Vec<String>,
    /// The CLIs this route admits the unit keys of (declared, admitted by the engine and with the
    /// wire they need). An older config has none recorded: opencode, as before.
    #[serde(default = "default_local_seats")]
    pub(crate) seats: Vec<String>,
    /// The wires the backend speaks (`chat` | `responses` | `messages`).
    #[serde(default = "default_local_wires")]
    pub(crate) wires: Vec<String>,
}

fn default_local_seats() -> Vec<String> {
    vec!["opencode".to_string()]
}

fn default_local_wires() -> Vec<String> {
    vec!["chat".to_string()]
}

/// (core#2204) What the gateway did with one declared backend at its last provision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LocalStatus {
    pub(crate) name: String,
    /// `routed` (with `; cli_not_admitted:<cli>` / `wire_missing:<cli>:<wire>` notes),
    /// `host_unresolved`, `key_missing` or `not_served`. Fixed words and names only.
    pub(crate) state: String,
}

/// (core#2204) The CLIs the engine has admitted to local routes. A CLI joins only with its own
/// live proof against a local route (pi: core#2204 follow-up; codex, claude and copilot not
/// yet): a backend that enables another CLI shows `cli_not_admitted:<cli>` and mints it no key.
pub(crate) const LOCAL_ROUTE_SEATS: &[&str] = &["opencode", "pi", "codex", "claude"];

/// The admitted CLIs whose local adapter has been proven live (a scripted model through the
/// gateway under the CLI's own governance), for the roster's `local_cli_proof`. A statement about
/// the CLI's adapter, never about a backend's reachability: that is the backend's status.
pub(crate) const LOCAL_PROVEN_SEATS: &[&str] = &["opencode"];

/// (core#2204) The only calls a local route admits, `(method, exact path)`: the OpenAI API's
/// inference and model-list calls. Anything else (a server's own admin API, such as Ollama's
/// `DELETE /api/delete` or `POST /api/pull`, another method, CONNECT) matches no route and the
/// gateway answers 404 without reaching the backend.
pub(crate) const LOCAL_ROUTE_CALLS: &[(&str, &str)] = &[
    ("POST", "/v1/chat/completions"),
    ("POST", "/v1/completions"),
    ("POST", "/v1/responses"),
    ("POST", "/v1/embeddings"),
    ("GET", "/v1/models"),
];

/// (core#2204) The Anthropic Messages calls a local route admits, for a backend that speaks them
/// (claude): the message call and its token count. Served by a second route in the same listener,
/// on the `anthropic` provider (passthrough to the backend's `/v1/messages`).
pub(crate) const LOCAL_MESSAGES_CALLS: &[(&str, &str)] = &[
    ("POST", "/v1/messages"),
    ("POST", "/v1/messages/count_tokens"),
];

impl LocalRoute {
    /// The listener a seat reaches the backend at.
    pub(crate) fn gateway_url(&self) -> String {
        format!("http://agw:{}", self.port)
    }

    /// The opencode provider id (`local-<name>`).
    pub(crate) fn provider_id(&self) -> String {
        format!("{}{}", crate::local_models::PROVIDER_PREFIX, self.name)
    }

    fn render(&self, units: &[UnitKey], key_of: impl Fn(&UnitKey) -> Value) -> Value {
        // Each admitted key carries this backend's NAME (`apiKey.local`), so the gateway's own
        // record of a request names the backend that served it, whatever its upstream was then.
        let keys: Vec<Value> = units
            .iter()
            .filter(|u| {
                LOCAL_ROUTE_SEATS.contains(&u.seat.as_str()) && self.seats.contains(&u.seat)
            })
            .map(|u| {
                let mut key = key_of(u);
                key["metadata"]["local"] = Value::String(self.name.clone());
                key
            })
            .collect();
        let mut policies = json!({
            "apiKey": {
                "mode": "strict",
                "location": {"header": {"name": UNIT_HEADER}},
                "keys": keys
            },
            // Within the admitted calls only (the route's `matches`): the rest pass through as sent.
            "ai": {"routes": {
                "/v1/chat/completions": "completions",
                "/v1/responses": "responses",
                "*": "passthrough"
            }}
        });
        if self.keyed {
            // The broker's key replaces the seat's placeholder bearer (the spike's proven shape).
            policies["backendAuth"] = json!({"key": {"value": {"file": format!(
                "/broker/{}",
                crate::local_models::key_file(&self.name)
            )}}});
            policies["requestHeaderModifier"] = json!({"remove": [UNIT_HEADER, "x-api-key"]});
        } else {
            // No key: nothing the seat sent as a credential goes upstream.
            policies["requestHeaderModifier"] =
                json!({"remove": [UNIT_HEADER, "authorization", "x-api-key"]});
        }
        let matches: Vec<Value> = LOCAL_ROUTE_CALLS
            .iter()
            .map(|(method, path)| json!({"path": {"exact": path}, "method": method}))
            .collect();
        let chat_route = json!({
            "matches": matches,
            "policies": policies,
            // Plain http to the backend (no backendTLS): it is on the host or in the cluster.
            "backends": [{"ai": {
                "name": self.provider_id(),
                "provider": {"openAI": {}},
                "hostOverride": self.upstream
            }}]
        });
        let mut routes = vec![chat_route];
        if self.wires.iter().any(|w| w == "messages") {
            // Same admission and credential handling, the backend's Messages API on the `anthropic`
            // provider (shape proved through the gateway with the seat image's claude 2.1.296).
            let mut messages_policies = policies_for_messages(&routes[0]["policies"]);
            messages_policies["ai"] =
                json!({"routes": {"/v1/messages": "messages", "*": "passthrough"}});
            routes.push(json!({
                "matches": LOCAL_MESSAGES_CALLS
                    .iter()
                    .map(|(method, path)| json!({"path": {"exact": path}, "method": method}))
                    .collect::<Vec<Value>>(),
                "policies": messages_policies,
                "backends": [{"ai": {
                    "name": format!("{}-messages", self.provider_id()),
                    "provider": {"anthropic": {}},
                    "hostOverride": self.upstream
                }}]
            }));
        }
        json!({"port": self.port, "listeners": [{ "routes": routes }]})
    }
}

/// The policies of the chat route, for the Messages route beside it.
fn policies_for_messages(chat: &Value) -> Value {
    chat.clone()
}

/// The route file codex's ChatGPT sign-in is served from (the legacy account's owner).
const CODEX_CHATGPT_FILE: &str = "openai.token";
/// The header the newer agents' routes authenticate a unit by (pi, opencode): their CLIs send it
/// from a per-unit config file, so the CLI's own credential store holds only constant
/// placeholders (DES-SEAT-LOGIN-SUBSCRIPTIONS decision 3).
pub(crate) const UNIT_HEADER: &str = "x-wicked-unit";
/// The Copilot API host a Copilot route uses when its credential names none.
pub(crate) const COPILOT_DEFAULT_HOST: &str = "api.githubcopilot.com";
/// The route file of the copilot CLI's own sign-in (its GitHub token).
pub(crate) const COPILOT_CLI_FILE: &str = "copilot.token";
/// The hostnames (comma-separated) seats may reach through the gateway's CONNECT listener, by
/// TLS SNI. Egress is OPEN by default: unset or `*` (alone, or inside a list) lets a seat reach
/// any host, so crates, npm and PyPI packages fetch with no operator setting. An empty,
/// whitespace-only or `none` value is an explicit "no egress" (no route, the listener stays
/// closed). Any other value is exactly that list (e.g. `index.crates.io,static.crates.io`;
/// suffix wildcards such as `*.io` match as the gateway matches them). This daemon's value,
/// read each time it provisions the gateway: `config/gateway.json` does not keep an earlier
/// daemon's list. A host the list does not name is refused at the gateway, which logs
/// `route not found` with the host as `tls.sni`; the seat's client sees its TLS handshake cut
/// (curl and cargo: `[35] SSL connect error ... unexpected eof`). Seats gain no credential: an
/// https push to github.com still has no token. A non-Unicode value fails closed (no route)
/// with a warning naming the variable.
pub(crate) const EGRESS_HOSTS_ENV: &str = "WICKED_SEAT_EGRESS_HOSTS";

/// The in-config marker for open egress. It is never rendered as a hostname: agentgateway
/// v1.6.0 matches `hostnames: ["*"]` against nothing, while a route with no `hostnames` key
/// matches every SNI.
const EGRESS_OPEN: &str = "*";

/// The CONNECT allowlist named by [`EGRESS_HOSTS_ENV`]'s value: trimmed, blanks dropped; `*`
/// anywhere in the list = open (`["*"]`); empty or `none` = no hosts.
fn parse_egress_hosts(raw: &str) -> Vec<String> {
    if raw.trim().eq_ignore_ascii_case("none") {
        return Vec::new();
    }
    let hosts: Vec<String> = raw
        .split(',')
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .collect();
    if hosts.iter().any(|h| h == EGRESS_OPEN) {
        return vec![EGRESS_OPEN.to_string()];
    }
    hosts
}

/// This daemon's CONNECT allowlist ([`EGRESS_HOSTS_ENV`]); unset = open, non-Unicode = closed.
pub(crate) fn egress_hosts_from_env() -> Vec<String> {
    match std::env::var(EGRESS_HOSTS_ENV) {
        Ok(raw) => egress_hosts_from_value(Some(&raw)),
        Err(std::env::VarError::NotPresent) => egress_hosts_from_value(None),
        Err(std::env::VarError::NotUnicode(_)) => {
            eprintln!(
                "wicked-core: warning: {EGRESS_HOSTS_ENV} is not valid Unicode; disabling seat CONNECT egress"
            );
            Vec::new()
        }
    }
}

/// [`egress_hosts_from_env`] for an already-read value: `None` (unset) = open.
fn egress_hosts_from_value(raw: Option<&str>) -> Vec<String> {
    raw.map_or_else(|| vec![EGRESS_OPEN.to_string()], parse_egress_hosts)
}

/// The CONNECT route for an allowlist: none when empty, hostless (matches every SNI) when open,
/// else the named hostnames.
fn egress_tcp_routes(hosts: &[String]) -> Vec<serde_json::Value> {
    if hosts.is_empty() {
        return vec![];
    }
    let mut route = json!({
        "name": "egress-allowlist",
        "gateways": "secure/public-egress",
        "backends": [{"dynamic": {}}]
    });
    if !hosts.iter().any(|h| h == EGRESS_OPEN) {
        route["hostnames"] = json!(hosts);
    }
    vec![route]
}

/// A seat's revocable placeholder key and the identity authenticated requests carry.
/// Its `Debug` implementation redacts the key so diagnostics cannot print it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UnitKey {
    /// The apiKey policy's exact match value (the whole JWT for Codex ChatGPT).
    pub(crate) key: String,
    /// The credential the CLI sends; retained explicitly for the runner's credential handoff.
    #[serde(default)]
    pub(crate) bearer: String,
    pub(crate) run: String,
    pub(crate) unit: String,
    pub(crate) seat: String,
}

impl std::fmt::Debug for UnitKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UnitKey")
            .field("key", &"[redacted]")
            .field("bearer", &"[redacted]")
            .field("run", &self.run)
            .field("unit", &self.unit)
            .field("seat", &self.seat)
            .finish()
    }
}

impl UnitKey {
    /// Mint a fresh `wk-` + 32 hex key for one governed unit.
    pub(crate) fn new(run: &str, unit: &str, seat: &str) -> Self {
        let key = format!("wk-{}", uuid::Uuid::new_v4().simple());
        Self {
            bearer: key.clone(),
            key,
            run: run.into(),
            unit: unit.into(),
            seat: seat.into(),
        }
    }
}

/// One model listener and its broker-owned provider credential path inside the gateway.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ModelRoute {
    pub(crate) port: u16,
    pub(crate) provider: Provider,
    /// Empty = the provider's own endpoint (agentgateway's `ai` backend defaults it, with TLS);
    /// otherwise a `host:port` override (a stub, a regional or private endpoint).
    pub(crate) upstream_host: String,
    /// TLS to an overridden upstream (`backendTLS: {}`; agentgateway
    /// examples/traffic-cross-app-access/okta-auth0/gateway.yaml:31-35).
    pub(crate) tls: bool,
    pub(crate) credential_file: PathBuf,
    /// Absent on older configs: preserve their native API-key policy.
    #[serde(default)]
    pub(crate) kind: Option<CredentialKind>,
    /// The request header a unit's key is read from on this route; `None` = the kind's native
    /// credential header (`authorization` / `x-api-key`). The header is removed upstream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) unit_header: Option<String>,
}

impl ModelRoute {
    fn credential_kind(&self) -> CredentialKind {
        self.kind.unwrap_or(match self.provider {
            Provider::Anthropic => CredentialKind::ClaudeApiKey,
            Provider::OpenAI => CredentialKind::CodexApiKey,
            Provider::ChatGpt => CredentialKind::CodexChatgpt,
            Provider::Copilot => CredentialKind::ProviderKey,
            Provider::Gemini => CredentialKind::GeminiApiKey,
        })
    }

    /// The agent whose sign-in this route serves, from its credential file; `None` for a file
    /// no agent owns, which admits no unit (an operator's custom route names its agent's file).
    pub(crate) fn owner(&self) -> Option<&'static str> {
        route_owner(self.credential_file.file_name()?.to_str()?)
    }

    fn file_name(&self) -> &str {
        self.credential_file
            .file_name()
            .and_then(|f| f.to_str())
            .unwrap_or("")
    }
}

/// The agent that owns broker file `file` (DES-SEAT-LOGIN-SUBSCRIPTIONS decision 2): a route
/// admits only that agent's unit keys, so one agent's seat never spends another's sign-in.
pub(crate) fn route_owner(file: &str) -> Option<&'static str> {
    let stem = file.split('.').next()?;
    Some(match stem {
        "anthropic" | "claude" => "claude",
        "openai" | "codex" => "codex",
        "pi" => "pi",
        "opencode" => "opencode",
        "copilot" => "copilot",
        "agy" => "agy",
        _ => return None,
    })
}

/// The native API each model listener preserves. The seat-env helper uses the standard ports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Provider {
    Anthropic,
    OpenAI,
    ChatGpt,
    /// The GitHub Copilot API (an OpenAI-shaped wire at the account's plan host).
    Copilot,
    /// The Gemini API (`generativelanguage.googleapis.com`), agy's API-key path: its native wire,
    /// passed through, the key in `x-goog-api-key`.
    Gemini,
}

impl Provider {
    pub(crate) fn port(self) -> u16 {
        match self {
            Self::Anthropic => 4000,
            Self::OpenAI => 4001,
            Self::ChatGpt => 4002,
            Self::Copilot => 4012,
            Self::Gemini => GEMINI_PORT,
        }
    }

    /// The provider's variant name in agentgateway's config (`openAI`, not `openai`).
    fn config_key(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            // ChatGPT's backend and the Copilot API speak the OpenAI wire.
            Self::OpenAI | Self::ChatGpt | Self::Copilot => "openAI",
            Self::Gemini => "gemini",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAI => "openai",
            Self::ChatGpt => "chatgpt",
            Self::Copilot => "copilot",
            Self::Gemini => "gemini",
        }
    }
}

/// agy's Gemini API-key route: the listener its seats reach (`GOOGLE_GEMINI_BASE_URL`).
pub(crate) const GEMINI_PORT: u16 = 4013;
/// The broker file agy's Gemini API key is served from (the agent's sign-in, never a seat's).
pub(crate) const GEMINI_KEY_FILE: &str = "agy.gemini.key";
/// The Gemini API's own endpoint, the upstream of the Gemini route.
pub(crate) const GEMINI_UPSTREAM: &str = "generativelanguage.googleapis.com:443";
/// The header the Gemini API reads its key from: the seat's unit key arrives in it, and the
/// gateway sets the broker's key in it upstream.
pub(crate) const GEMINI_KEY_HEADER: &str = "x-goog-api-key";

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            units: Vec::new(),
            providers: [
                (
                    Provider::Anthropic,
                    4000,
                    CredentialKind::ClaudeApiKey,
                    "anthropic.key",
                ),
                (
                    Provider::OpenAI,
                    4001,
                    CredentialKind::CodexApiKey,
                    "openai.key",
                ),
                (
                    Provider::ChatGpt,
                    4002,
                    CredentialKind::CodexChatgpt,
                    "openai.token",
                ),
                (
                    Provider::OpenAI,
                    4003,
                    CredentialKind::ProviderKey,
                    "pi.token",
                ),
                (
                    Provider::OpenAI,
                    4004,
                    CredentialKind::ProviderKey,
                    "opencode.token",
                ),
                (
                    Provider::Anthropic,
                    4005,
                    CredentialKind::ClaudeOauth,
                    "anthropic.token",
                ),
                (
                    Provider::Gemini,
                    GEMINI_PORT,
                    CredentialKind::GeminiApiKey,
                    GEMINI_KEY_FILE,
                ),
            ]
            .into_iter()
            // opencode's key route reads the unit from its header too: a credential row in the
            // seat's shared DB wins over its config key, and a row another unit imported must not
            // turn this unit's requests into another unit's (codex review of #983).
            .map(|(provider, port, kind, file)| {
                let header =
                    matches!(file, "opencode.token" | "anthropic.token").then_some(UNIT_HEADER);
                (provider, port, kind, file, header)
            })
            .chain(
                crate::seat_credentials::SUBSCRIPTION_ROUTES
                    .iter()
                    .map(|r| (r.provider, r.port, r.kind, r.file, r.unit_header)),
            )
            .map(|(provider, port, kind, file, header)| ModelRoute {
                port,
                provider,
                upstream_host: String::new(),
                tls: true,
                credential_file: PathBuf::from(format!("/broker/{file}")),
                kind: Some(kind),
                unit_header: header.map(str::to_string),
            })
            .collect(),
            egress_hosts: egress_hosts_from_env(),
            hook_upstream: None,
            mcp_upstream: None,
            chatgpt_accounts: Default::default(),
            copilot_hosts: Default::default(),
            copilot_models: Default::default(),
            legacy_chatgpt_account: None,
            local_routes: Vec::new(),
            local_default: None,
            local_cli_defaults: Default::default(),
            local_status: Vec::new(),
        }
    }
}

/// Render JSON (also valid YAML), preserving the proven Anthropic fixture's policies and body
/// routes. Empty keys still render `strict`: no model request becomes anonymous at idle.
pub(crate) fn render(config: &GatewayConfig) -> Value {
    let key_of = |u: &UnitKey| {
        json!({
            "key": u.key,
            "metadata": {
                "name": format!("unit-{}", u.unit),
                "run": u.run, "unit": u.unit, "seat": u.seat
            }
        })
    };
    let keys: Vec<Value> = config.units.iter().map(key_of).collect();
    let mut binds: Vec<Value> = config
        .providers
        .iter()
        .map(|route| {
            let routes = match route.provider {
                Provider::Anthropic => json!({
                    "/v1/messages": "messages",
                    "/v1/messages/count_tokens": "anthropicTokenCount",
                    "*": "passthrough"
                }),
                Provider::OpenAI => json!({
                    "/v1/chat/completions": "completions",
                    "/v1/responses": "responses",
                    "*": "passthrough"
                }),
                Provider::ChatGpt | Provider::Copilot | Provider::Gemini => {
                    json!({"*": "passthrough"})
                }
            };
            let mut provider = serde_json::Map::new();
            provider.insert(route.provider.config_key().into(), json!({}));
            let kind = route.credential_kind();
            // DES-SEAT-LOGIN-SUBSCRIPTIONS decision 2: a route admits only its owner's units, and
            // a route whose credential file no agent owns admits none (fail closed).
            let route_keys: Vec<Value> = match route.owner() {
                Some(owner) => config
                    .units
                    .iter()
                    .filter(|u| u.seat == owner)
                    .map(key_of)
                    .collect(),
                None => Vec::new(),
            };
            // claude's own OAuth route passes the seat's Authorization through (core#1024): it is
            // the operator's own `claude setup-token` token, so the unit rides `x-wicked-unit`,
            // whatever an older config says. pi's Anthropic route still swaps in the broker's.
            let pass_through =
                kind == CredentialKind::ClaudeOauth && route.owner() == Some("claude");
            let unit_header = route
                .unit_header
                .as_deref()
                .or(pass_through.then_some(UNIT_HEADER));
            let location = match (unit_header, kind) {
                (Some(header), _) => json!({"header": {"name": header}}),
                (None, CredentialKind::ClaudeApiKey) => json!({"header": {"name": "x-api-key"}}),
                (None, CredentialKind::GeminiApiKey) => {
                    json!({"header": {"name": GEMINI_KEY_HEADER}})
                }
                // v1.6.0 schema/config.json: LocalAPIKeys.location / AuthorizationLocation.
                // Native OpenAI clients send Authorization: Bearer <placeholder>.
                _ => {
                    json!({"header": {"name": "authorization", "prefix": "Bearer "}})
                }
            };
            let mut policies = json!({
                "apiKey": {
                    "mode": "strict",
                    "location": location,
                    "keys": route_keys
                },
                "ai": {"routes": routes}
            });
            // The broker file always exists (created empty at gateway start); until the agent is
            // signed in it is empty, and the provider answers with its own 401.
            policies["backendAuth"] = json!({"key": {"file": route.credential_file}});
            let mut backend = json!({"name": route.provider.name(), "provider": provider});
            let broker_bearer = matches!(
                kind,
                CredentialKind::ClaudeOauth
                    | CredentialKind::CodexChatgpt
                    | CredentialKind::ProviderKey
            );
            if pass_through {
                // Pass-through (core#1024): the client's own Authorization goes upstream
                // unchanged; the gateway injects nothing and stays the seat's only egress.
                policies
                    .as_object_mut()
                    .expect("policies is an object")
                    .remove("backendAuth");
            } else if kind == CredentialKind::GeminiApiKey {
                // The Gemini API takes its key in `x-goog-api-key`, never a bearer: the broker's
                // key replaces the unit's in that header (agentgateway v1.6.0
                // `BackendAuth.key.location`).
                policies["backendAuth"] = json!({"key": {
                    "value": {"file": route.credential_file},
                    "location": {"header": {"name": GEMINI_KEY_HEADER}}
                }});
            } else if broker_bearer || route.provider == Provider::ChatGpt {
                // Preserve Authorization as proved by the broker spike. Native Anthropic ai
                // backends inject x-api-key; OAuth needs a plain host backend instead. For
                // ChatGPT the broker's access token replaces the seat's placeholder bearer.
                policies["backendAuth"] =
                    json!({"key": {"value": {"file": route.credential_file}}});
            }
            // Headers the upstream must not see (the unit's own key header, a stray API key)
            // and the literal ones it must (v1.6.0 HeaderModifier.set takes literals only).
            let mut remove: Vec<&str> = Vec::new();
            let mut set = serde_json::Map::new();
            if let Some(header) = unit_header {
                remove.push(header);
            }
            if kind == CredentialKind::ClaudeOauth {
                remove.push("x-api-key");
            }
            if route.provider == Provider::ChatGpt {
                // The account header is a literal, as the broker spike proved
                // (`linux/broker/config.yaml`); absent = signed out, the header is removed.
                match config.chatgpt_accounts.get(route.file_name()) {
                    Some(acct) => {
                        set.insert("chatgpt-account-id".into(), json!(acct));
                    }
                    None => remove.push("chatgpt-account-id"),
                }
            }
            if route.file_name() == COPILOT_CLI_FILE {
                // copilot's BYOK mode sends no Copilot client headers; the route sends the CLI's
                // own integration id, the one the broker listed the account's models with, so
                // the models a seat may run are the ones these requests may use (OD-1).
                set.insert(
                    "copilot-integration-id".into(),
                    json!(crate::copilot_account::INTEGRATION_ID),
                );
            }
            let mut modifier = serde_json::Map::new();
            if !set.is_empty() {
                modifier.insert("set".into(), Value::Object(set));
            }
            if !remove.is_empty() {
                modifier.insert("remove".into(), json!(remove));
            }
            if !modifier.is_empty() {
                policies["requestHeaderModifier"] = Value::Object(modifier);
            }
            if !route.upstream_host.is_empty() {
                backend["hostOverride"] = json!(route.upstream_host);
                if route.tls {
                    policies["backendTLS"] = json!({});
                }
            }
            let host_backend = matches!(
                route.provider,
                Provider::ChatGpt | Provider::Copilot | Provider::Gemini
            ) || kind == CredentialKind::ClaudeOauth;
            let backends = if host_backend {
                let host = if route.upstream_host.is_empty() {
                    match route.provider {
                        Provider::ChatGpt => "chatgpt.com:443".to_string(),
                        Provider::Copilot => format!(
                            "{}:443",
                            config
                                .copilot_hosts
                                .get(route.file_name())
                                .map(String::as_str)
                                .unwrap_or(COPILOT_DEFAULT_HOST)
                        ),
                        Provider::Gemini => GEMINI_UPSTREAM.to_string(),
                        _ => "api.anthropic.com:443".to_string(),
                    }
                } else {
                    route.upstream_host.clone()
                };
                if route.upstream_host.is_empty() || route.tls {
                    policies["backendTLS"] = json!({});
                }
                json!([{"host": host}])
            } else {
                json!([{"ai": backend}])
            };
            json!({
                "port": route.port,
                "listeners": [{ "routes": [{
                    "policies": policies,
                    "backends": backends
                }]}]
            })
        })
        .collect();
    binds.extend(
        config
            .local_routes
            .iter()
            .map(|route| route.render(&config.units, key_of)),
    );
    binds.push(json!({"port": 3000, "tunnelProtocol": "connect", "listeners": []}));
    // Crew's MCP broker: only the unit-token broker/ask routes (the token is the
    // credential, verified by the engine); every other broker route stays unreachable.
    if let Some(up) = &config.mcp_upstream {
        binds.push(json!({
            "port": 8700,
            "listeners": [{ "routes": [{
                "matches": [
                    {"path": {"exact": "/api/v1/mcp/call"}, "method": "POST"},
                    {"path": {"exact": "/api/v1/mcp/tools"}, "method": "POST"},
                    {"path": {"exact": "/api/v1/mcp/ask"}, "method": "POST"},
                    {"path": {"exact": "/api/v1/mcp/ask"}, "method": "GET"}
                ],
                // Ask holds response headers until the human answers. Match the CLI's budget
                // instead of inheriting a shorter HTTP deadline (agentgateway v1.6 TimeoutPolicy).
                "policies": {"timeout": {"requestTimeout": format!("{}s", crate::ask::timeout_secs() + 60),
                    "backendRequestTimeout": format!("{}s", crate::ask::timeout_secs() + 60)}},
                "backends": [{"host": up, "policies": {"http": {
                    "requestTimeout": format!("{}s", crate::ask::timeout_secs() + 60)
                }}}]
            }]}]
        }));
    }
    // Readiness: the same strict key list, answered directly (agentgateway applies apiKey before
    // directResponse, proxy/httpproxy.rs), so a 200 for a key proves the served config has it.
    binds.push(json!({
        "port": READY_PORT,
        "listeners": [{ "routes": [{ "policies": {
            "apiKey": {"mode": "strict", "location": {"header": {"name": "x-api-key"}}, "keys": keys},
            "directResponse": {"status": 200, "body": "ready"}
        }}]}]
    }));
    // The seat's gate hook: `/hook/<token>` to the engine's relay; the token in the path is the
    // relay's credential (unknown tokens are denied there). A codex ChatGPT seat's token refresh
    // (core#997) goes to the same relay, which renews the broker's sign-in for a live codex
    // unit's key and answers no token.
    if let Some(up) = &config.hook_upstream {
        binds.push(json!({
            "port": crate::hook_relay::HOOK_PORT,
            "listeners": [{ "routes": [{
                "matches": [
                    {"path": {"pathPrefix": "/hook/"}},
                    {"path": {"exact": crate::hook_relay::CODEX_REFRESH_PATH}, "method": "POST"}
                ],
                "backends": [{"host": up}]
            }]}]
        }));
    }
    json!({
        "config": {
            "adminAddr": "off",
            "sensitiveHeaders": ["x-api-key", "authorization"],
            "logging": {"level": "info", "format": "json"}
        },
        "frontendPolicies": {"accessLog": {"add": {
            "wicked_unit": "default(apiKey.unit, \"none\")",
            "wicked_run": "default(apiKey.run, \"none\")",
            "wicked_seat": "default(apiKey.seat, \"none\")",
            "wicked_local": "default(apiKey.local, \"none\")",
            "llm_model": "llm.requestModel",
            "llm_tools": "llm.toolCalls",
            "llm_text": "llm.completion",
            "llm_in": "llm.inputTokens",
            "llm_out": "llm.outputTokens"
        }}},
        "binds": binds,
        "gateways": {"secure": {"port": 443, "listeners": [{
            "name": "public-egress", "hostname": "*", "protocol": "TLS"
        }]}},
        // An empty hostname list can mean match-all to a router. Omit the route entirely when
        // nothing is allowed, keeping the idle CONNECT listener closed; open egress is the route
        // with no `hostnames` key.
        "tcpRoutes": egress_tcp_routes(&config.egress_hosts)
    })
}

/// A stable container name for the daemon's explicit state directory, without reading it.
pub(crate) fn gateway_name(state_home: &Path) -> String {
    let hash = Sha256::digest(state_home.as_os_str().as_encoded_bytes());
    let hex: String = hash[..6].iter().map(|b| format!("{b:02x}")).collect();
    format!("wicked-agw-{hex}")
}

/// Only model proxy values and the placeholder key enter the seat: 4000 (Anthropic) / 4001
/// (OpenAI).
pub(crate) fn seat_env(provider: Provider, key: &str) -> Vec<(String, String)> {
    env_at_port(provider, provider.port(), key)
}

/// The seat's `NO_PROXY`: the gateway itself, and the seat's own loopback (core#1010). curl skips
/// the proxy for loopback on its own, but not every client does: opencode's `run --server
/// http://127.0.0.1:<port>` (bun) sent its own server's `/api/info` to the gateway, got 405, and
/// every opencode unit exited 1 ("did not provide a compatible V2 health response"). Loopback is
/// the seat container's own network namespace; the floor's port pin still decides what may be
/// reached there, and nothing outside the container is.
pub(crate) const SEAT_NO_PROXY: &str = "agw,localhost,127.0.0.1,::1";

fn env_at_port(provider: Provider, port: u16, key: &str) -> Vec<(String, String)> {
    let (base, api_key, url) = match provider {
        Provider::Anthropic => (
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_API_KEY",
            format!("http://agw:{port}"),
        ),
        Provider::OpenAI => (
            "OPENAI_BASE_URL",
            "OPENAI_API_KEY",
            format!("http://agw:{port}/v1"),
        ),
        Provider::ChatGpt => (
            "OPENAI_BASE_URL",
            "OPENAI_API_KEY",
            format!("http://agw:{port}/backend-api/codex"),
        ),
        Provider::Gemini => (
            "GOOGLE_GEMINI_BASE_URL",
            "GEMINI_API_KEY",
            format!("http://agw:{port}"),
        ),
        // Copilot seats are configured by their own CLI's settings, never by this env.
        Provider::Copilot => (
            "OPENAI_BASE_URL",
            "OPENAI_API_KEY",
            format!("http://agw:{port}"),
        ),
    };
    vec![
        (base.into(), url),
        (api_key.into(), key.into()),
        ("HTTPS_PROXY".into(), "http://agw:3000".into()),
        ("HTTP_PROXY".into(), "http://agw:3000".into()),
        ("NO_PROXY".into(), SEAT_NO_PROXY.into()),
    ]
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|e| {
            // Deserializer diagnostics can contain the offending string (a unit key).
            format!(
                "invalid JSON in {} at {}:{}",
                path.display(),
                e.line(),
                e.column()
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("could not read {}: {e}", path.display())),
    }
}

/// Replace a whole file by a same-directory rename; never truncate the gateway's watched file.
pub(crate) fn atomic_json(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let parent = path.parent().ok_or("config file has no parent")?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // The gateway mounts this directory directly, so the daemon state directory may stay
        // private. A restrictive daemon umask must not deny uid 10001 the mounted config.
        fs::set_permissions(parent, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("could not make gateway config directory readable: {e}"))?;
    }
    let bytes =
        serde_json::to_vec_pretty(value).map_err(|_| "could not serialize gateway config")?;
    let temp = parent.join(format!(".gateway-{}.tmp", uuid::Uuid::new_v4().simple()));
    let replace = || -> std::io::Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        // The gateway's unprivileged uid must read the config; this directory is never mounted
        // into a seat. Broker credential modes are untouched.
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o644);
        }
        let mut f = opts.open(&temp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if path.file_name() == Some(std::ffi::OsStr::new("units.json"))
                || path.file_name() == Some(std::ffi::OsStr::new("revoking.json"))
            {
                0o600
            } else {
                0o644
            };
            f.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        f.write_all(&bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&temp, path)
    };
    let result = replace().map_err(|e| format!("could not replace {}: {e}", path.display()));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

pub(crate) fn load_config(dir: &Path) -> Result<GatewayConfig, String> {
    let mut config: GatewayConfig =
        read_json(&dir.join("config/gateway.json"))?.unwrap_or_default();
    // An earlier engine's single account was codex's: one representation from here on.
    if let Some(account) = config.legacy_chatgpt_account.take() {
        config
            .chatgpt_accounts
            .entry(CODEX_CHATGPT_FILE.to_string())
            .or_insert(account);
    }
    config.units = read_json(&dir.join("config/units.json"))?.unwrap_or_default();
    Ok(config)
}

/// `config` as served: with this process's gate-hook route when the relay was reached.
pub(crate) fn effective(config: &GatewayConfig) -> GatewayConfig {
    let mut c = config.clone();
    if c.hook_upstream.is_none() {
        c.hook_upstream = HOOK_UPSTREAM.lock().ok().and_then(|c| c.clone());
    }
    if c.mcp_upstream.is_none() {
        c.mcp_upstream = MCP_UPSTREAM.lock().ok().and_then(|c| c.clone());
    }
    c
}

/// Crew's MCP broker as this process's gateway reaches it, probed once (see [`probe_mcp`]).
pub(crate) static MCP_UPSTREAM: Mutex<Option<String>> = Mutex::new(None);

/// The MCP broker URL a container seat is handed.
pub(crate) const MCP_URL: &str = "http://agw:8700";
pub(crate) const ASK_URL: &str = "http://agw:8700/api/v1/mcp/ask";

/// The port of the daemon's broker URL (`WICKED_CREW_URL`), when it names a loopback host: the
/// gateway reaches the host's loopback only through the runtime's host alias.
pub(crate) fn crew_port(url: &str) -> Option<u16> {
    let rest = url.trim().strip_prefix("http://")?;
    let authority = rest.split('/').next()?;
    let (host, port) = authority.rsplit_once(':')?;
    matches!(host, "127.0.0.1" | "localhost" | "[::1]")
        .then(|| port.parse().ok())
        .flatten()
}

/// Whether this process's gateway carries the MCP broker route.
pub(crate) fn mcp_route_ready() -> bool {
    MCP_UPSTREAM.lock().is_ok_and(|c| c.is_some())
}

/// The relay's address as this process's gateway reaches it, probed once (see [`probe_hook`]).
pub(crate) static HOOK_UPSTREAM: Mutex<Option<String>> = Mutex::new(None);

/// Whether this process's gateway carries the gate-hook route (the relay answered).
pub(crate) fn hook_route_ready() -> bool {
    HOOK_UPSTREAM.lock().is_ok_and(|c| c.is_some())
}

pub(crate) fn persist_units(dir: &Path, config: &GatewayConfig) -> Result<(), String> {
    // Authoritative units first; a failed config replacement is reported and a retry re-renders
    // from this list. Successful deregistration guarantees the served config no longer has it.
    atomic_json(&dir.join("config/units.json"), &config.units)?;
    atomic_json(&dir.join("config/config.json"), &render(&effective(config)))
}

/// The env a seat needs to reach every model route and the CONNECT allowlist through `agw`,
/// holding only its placeholder `key` (one entry per variable).
pub(crate) fn seat_env_all(key: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for p in [Provider::Anthropic, Provider::OpenAI] {
        for (k, v) in seat_env(p, key) {
            if !out.iter().any(|(e, _)| *e == k) {
                out.push((k, v));
            }
        }
    }
    out
}

/// The per-CLI listener origin, shared by environment and credential-file renderers.
pub(crate) fn credential_gateway_url(cli: &str, kind: CredentialKind) -> String {
    let port = match (cli, kind) {
        (_, CredentialKind::ClaudeApiKey) => 4000,
        (_, CredentialKind::CodexApiKey) => 4001,
        (_, CredentialKind::CodexChatgpt) => 4002,
        ("pi", CredentialKind::ProviderKey) => 4003,
        ("opencode", CredentialKind::ProviderKey) => 4004,
        (_, CredentialKind::ClaudeOauth) => 4005,
        (_, CredentialKind::GeminiApiKey) => GEMINI_PORT,
        _ => 4001,
    };
    format!("http://agw:{port}")
}

/// OAuth/ChatGPT files select account auth; an API-key env override would change the CLI's
/// auth mode. Keep those overrides out of the seat while still routing its model requests.
pub(crate) fn seat_env_for(cli: &str, kind: CredentialKind, bearer: &str) -> Vec<(String, String)> {
    if kind == CredentialKind::GeminiApiKey {
        return gemini_seat_env(cli, bearer);
    }
    let mut env = seat_env_all(bearer);
    let url = credential_gateway_url(cli, kind);
    for (name, value) in &mut env {
        match (name.as_str(), kind) {
            ("ANTHROPIC_BASE_URL", CredentialKind::ClaudeOauth | CredentialKind::ClaudeApiKey) => {
                *value = url.clone()
            }
            ("OPENAI_BASE_URL", CredentialKind::CodexApiKey | CredentialKind::ProviderKey) => {
                *value = format!("{url}/v1")
            }
            _ => {}
        }
    }
    if matches!(
        kind,
        CredentialKind::ClaudeOauth | CredentialKind::CodexChatgpt
    ) {
        env.retain(|(name, _)| name != "ANTHROPIC_API_KEY" && name != "OPENAI_API_KEY");
    }
    // core#1823: a claude seat never fetches or applies its organization's server-managed settings
    // (`remote-settings.json`), whose `allowManagedHooksOnly` would silence the `--settings` gate
    // hook mid-unit. Claude Code (2.1.296) counts a session as eligible for that fetch only on a
    // first-party base URL: the gateway's is not one, and this pin keeps both the variable and a
    // server-delivered "assume first party" document from making it count as one.
    if cli == "claude"
        && matches!(
            kind,
            CredentialKind::ClaudeOauth | CredentialKind::ClaudeApiKey
        )
    {
        env.push((CLAUDE_ASSUME_FIRST_PARTY_ENV.into(), "0".into()));
    }
    // core#1024: a claude OAuth seat sends the operator's own token as its Authorization (the
    // arming adds it as CLAUDE_CODE_OAUTH_TOKEN), so its unit rides a header of its own, which
    // claude sends on every API request and the gateway strips before the upstream.
    if cli == "claude" && kind == CredentialKind::ClaudeOauth {
        env.push((
            "ANTHROPIC_CUSTOM_HEADERS".into(),
            format!("{UNIT_HEADER}: {bearer}"),
        ));
    }
    // codex's ChatGPT route is its own model provider ([`seat_args_for`]), never the built-in
    // OpenAI provider's base URL (core#989).
    if kind == CredentialKind::CodexChatgpt {
        env.retain(|(name, _)| name != "OPENAI_BASE_URL");
        // core#997: after an upstream 401, codex refreshes its sign-in at its token endpoint.
        // That is the relay (the broker renews; [`crate::seat_refresh::recover_codex`]), never
        // auth.openai.com, which open egress would otherwise reach with the placeholder.
        env.push((CODEX_REFRESH_URL_ENV.into(), codex_refresh_url()));
    }
    env
}

/// Claude Code's switch that makes a custom base URL count as first party, which makes the session
/// eligible for the organization's server-managed settings (core#1823). Pinned off on every claude
/// seat routed to the gateway, to "0": Claude Code 2.1.296 parses it as a boolean (probed in the
/// seat image: 0 keeps the gateway session ineligible, 1 makes it eligible), and a value that is
/// set at all also stops a server-delivered "assume first party" document from applying.
pub(crate) const CLAUDE_ASSUME_FIRST_PARTY_ENV: &str = "_CLAUDE_CODE_ASSUME_FIRST_PARTY_BASE_URL";

/// codex's override of its token endpoint (codex 0.162.1 `login/src/auth/manager.rs`
/// `REFRESH_TOKEN_URL_OVERRIDE_ENV_VAR`).
pub(crate) const CODEX_REFRESH_URL_ENV: &str = "CODEX_REFRESH_TOKEN_URL_OVERRIDE";

/// Where a codex ChatGPT seat refreshes its sign-in: the gate-hook relay's codex route.
pub(crate) fn codex_refresh_url() -> String {
    format!(
        "http://agw:{}{}",
        crate::hook_relay::HOOK_PORT,
        crate::hook_relay::CODEX_REFRESH_PATH
    )
}

/// An agy seat on its Gemini API-key route: agy takes the Gemini API when its settings say
/// `modelProvider: gemini` (the floor writes them read-only, `container_floor::agy_floor_settings`)
/// and reads `GEMINI_API_KEY` (the unit's key, sent as `x-goog-api-key`) and
/// `GOOGLE_GEMINI_BASE_URL` (the route). No Anthropic or OpenAI variable reaches it. The CONNECT
/// proxy stays: what else agy contacts (its feature flags at `antigravity-unleash.goog`, its
/// telemetry at `play.googleapis.com`) is refused there under a restrictive egress list unless
/// the operator names those hosts. With `WICKED_SEAT_EGRESS_HOSTS` unset or `*`, those CONNECTs are allowed;
/// the turn does not need either.
fn gemini_seat_env(cli: &str, bearer: &str) -> Vec<(String, String)> {
    vec![
        ("GEMINI_API_KEY".into(), bearer.into()),
        (
            "GOOGLE_GEMINI_BASE_URL".into(),
            credential_gateway_url(cli, CredentialKind::GeminiApiKey),
        ),
        ("HTTPS_PROXY".into(), "http://agw:3000".into()),
        ("HTTP_PROXY".into(), "http://agw:3000".into()),
        ("NO_PROXY".into(), SEAT_NO_PROXY.into()),
    ]
}

/// The prefix of the model provider id a codex seat signed in with ChatGPT uses (core#989); each
/// execution's id adds a fresh suffix ([`seat_args_for`]).
pub(crate) const CODEX_GATEWAY_PROVIDER: &str = "wicked-gateway";

/// The CLI arguments a seat signed in with `kind` needs to reach its route, appended to its argv
/// ([`crate::container_floor::with_seat_args`]).
///
/// codex + ChatGPT (core#989): its requests go to the ChatGPT route through a CUSTOM model
/// provider (`base_url` = the route, `requires_openai_auth`, so the placeholder ChatGPT auth is
/// what it sends), never the built-in OpenAI provider with `OPENAI_BASE_URL` at the route. On the
/// built-in provider a `…/backend-api/codex` base makes codex >= 0.162 run ChatGPT workspace
/// routing discovery first: a direct `GET https://chatgpt.com/backend-api/wham/accounts/check`
/// outside the route. A restrictive egress list refuses discovery at the gateway's CONNECT
/// listener unless the operator names its host; with `WICKED_SEAT_EGRESS_HOSTS` unset or `*`,
/// those CONNECTs are allowed. Discovery failure is fatal ("workspace routing discovery failed"),
/// and success would move every request to the discovered https origin, around the gateway.
/// A custom provider is not routed
/// (`supports_codex_backend_routes` is the built-in provider's alone), so the gateway stays the
/// only path and the broker's credential the only one upstream.
///
/// The provider id is fresh per execution (`wicked-gateway-<hex>`): codex MERGES an override
/// table into a same-named table of its config layers, so a provider table a seat left in its
/// own config home (an `env_key`, an `experimental_bearer_token`) would otherwise change how this
/// one authenticates (codex review of core#989).
///
/// Every codex container (k8s) seat also gets [`CODEX_NON_MODEL_OFF`] (core#1478); host seats
/// never reach this ([`crate::container_floor`] calls it on the online pod path only).
pub(crate) fn seat_args_for(cli: &str, kind: Option<CredentialKind>) -> Vec<String> {
    let mut args = seat_route_args(cli, kind);
    if cli == "codex" {
        for value in CODEX_NON_MODEL_OFF {
            args.extend(["-c".to_string(), value.to_string()]);
        }
    }
    args
}

/// (core#1478) codex's calls that are not model turns, switched off with codex's own config keys
/// (each read at codex 0.162.1, the seat's pin). A seat's only paths out are the gateway's model
/// routes and its CONNECT listener, so each of these was a refused CONNECT (about 335 per seat
/// on a live gateway) or, under open egress, a call around the gateway:
/// - `analytics.enabled=false`: product analytics (`<chatgpt_base_url>/codex/analytics-events`);
/// - `otel.metrics_exporter="none"`: the built-in Statsig metrics exporter
///   (`https://ab.chatgpt.com/otlp/v1/metrics`, `otel/src/config.rs`);
/// - `features.apps=false`: the ChatGPT apps MCP server (`<chatgpt_base_url>/ps/mcp`);
/// - `features.plugins=false`: codex's plugin system, the remote catalogue
///   (`<chatgpt_base_url>/ps/plugins/…`) and installed plugins alike. A seat installs none (its
///   skills come from its engine-minted `CODEX_HOME/skills`). The narrower
///   `features.remote_plugin=false` was measured and still syncs the curated catalogue
///   (chatgpt.com and github.com);
/// - `chatgpt_base_url` at a closed loopback port: the ChatGPT backend calls with no switch of
///   their own (workspace routing discovery `wham/accounts/check`, git attribution's
///   `wham/settings/user`) fail inside the seat at once, as they already failed at the gateway,
///   and never reach a route with the broker's credential. Model turns use the provider's own
///   `base_url`, and a 401 refresh uses [`CODEX_REFRESH_URL_ENV`]; neither reads this.
pub(crate) const CODEX_NON_MODEL_OFF: [&str; 5] = [
    "analytics.enabled=false",
    "otel.metrics_exporter=\"none\"",
    "features.apps=false",
    "features.plugins=false",
    "chatgpt_base_url=\"http://127.0.0.1:9/backend-api\"",
];

/// (core#2204) The env variable a codex seat's local provider reads its unit key from (codex's
/// `env_http_headers`), so the key is in no argument and no file. Its value is the unit's
/// REGISTERED key (for a ChatGPT-signed-in seat the full JWT the route authenticates by).
pub(crate) const LOCAL_UNIT_KEY_ENV: &str = "WICKED_LOCAL_UNIT_KEY";

/// (core#2204) A claude seat's env for its local default: the gateway listener's Messages API with
/// the unit's key in a header (claude's `ANTHROPIC_CUSTOM_HEADERS`) and a placeholder token, and the
/// local model for every model slot (else its background calls ask the backend for a Claude name
/// and 404); tool search off (its tool references are an Anthropic-only block). Shape proved with
/// the seat image's claude 2.1.296 against Ollama through the gateway. Empty unless the declared
/// default for claude is a served route that speaks `messages`.
pub(crate) fn local_claude_env(
    routes: &[LocalRoute],
    default: Option<&str>,
    registered_key: &str,
) -> Vec<(String, String)> {
    let Some((name, model)) = default.and_then(|d| d.split_once('/')) else {
        return Vec::new();
    };
    let Some(r) = routes
        .iter()
        .find(|r| r.name == name && r.models.iter().any(|m| m == model))
        .filter(|r| r.wires.iter().any(|w| w == "messages"))
    else {
        return Vec::new();
    };
    let mut env = vec![
        ("ANTHROPIC_BASE_URL".to_string(), r.gateway_url()),
        (
            "ANTHROPIC_CUSTOM_HEADERS".to_string(),
            format!("{UNIT_HEADER}: {registered_key}"),
        ),
        (
            "ANTHROPIC_AUTH_TOKEN".to_string(),
            "PLACEHOLDER-not-a-token".to_string(),
        ),
        ("ENABLE_TOOL_SEARCH".to_string(), "false".to_string()),
    ];
    for var in [
        "ANTHROPIC_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        "ANTHROPIC_SMALL_FAST_MODEL",
    ] {
        env.push((var.to_string(), model.to_string()));
    }
    env
}

/// (core#2204) The arguments that point a seat at its local routes (`routes`: only those enabled
/// for `cli`, as [`crate::container_floor`] filters them), and nothing for a CLI with no adapter
/// that rides arguments. They are per execution, so nothing persists in a reused seat home when a
/// declaration changes (a default removed, a backend dropped).
/// - codex: one `-c model_providers.local-<name>={...}` per route on the Responses wire (codex
///   0.162+ refuses `wire_api = "chat"`; shape proved on 0.162.1 and 0.176.0), no OpenAI sign-in
///   needed, the key read from [`LOCAL_UNIT_KEY_ENV`]; and `-c model_provider` / `-c model` only
///   when the declared default for codex is served.
/// - pi: `--provider local-<name> --model <model>` when its declared default is served (its
///   providers are in the seat's `models.json`).
pub(crate) fn local_seat_args(
    cli: &str,
    routes: &[LocalRoute],
    default: Option<&str>,
) -> Vec<String> {
    let chosen = default.and_then(|d| {
        let (name, model) = d.split_once('/')?;
        routes
            .iter()
            .find(|r| r.name == name && r.models.iter().any(|m| m == model))
            .map(|r| (r, model))
    });
    let mut args = Vec::new();
    if cli == "codex" {
        for r in routes
            .iter()
            .filter(|r| r.wires.iter().any(|w| w == "responses"))
        {
            args.extend([
                "-c".to_string(),
                format!(
                    "model_providers.{id}={{name=\"{} (local)\",base_url=\"{}/v1\",\
                     wire_api=\"responses\",requires_openai_auth=false,\
                     env_http_headers={{\"{UNIT_HEADER}\"=\"{LOCAL_UNIT_KEY_ENV}\"}}}}",
                    r.name,
                    r.gateway_url(),
                    id = r.provider_id()
                ),
            ]);
        }
        if let Some((r, model)) = chosen.filter(|(r, _)| r.wires.iter().any(|w| w == "responses")) {
            args.extend([
                "-c".to_string(),
                format!("model_provider=\"{}\"", r.provider_id()),
                "-c".to_string(),
                format!("model=\"{model}\""),
            ]);
        }
    }
    if cli == "pi" {
        if let Some((r, model)) = chosen {
            args.extend([
                "--provider".to_string(),
                r.provider_id(),
                "--model".to_string(),
                model.to_string(),
            ]);
        }
    }
    args
}

/// The arguments that point a seat signed in with `kind` at its route.
fn seat_route_args(cli: &str, kind: Option<CredentialKind>) -> Vec<String> {
    match (cli, kind) {
        ("codex", Some(CredentialKind::CodexChatgpt)) => {
            let base = format!(
                "{}/backend-api/codex",
                credential_gateway_url(cli, CredentialKind::CodexChatgpt)
            );
            let nonce = uuid::Uuid::new_v4().simple().to_string();
            let p = format!("{CODEX_GATEWAY_PROVIDER}-{}", &nonce[..12]);
            vec![
                "-c".into(),
                format!("model_provider=\"{p}\""),
                "-c".into(),
                format!(
                    "model_providers.{p}={{name=\"wicked gateway\",base_url=\"{base}\",\
                     wire_api=\"responses\",requires_openai_auth=true}}"
                ),
            ]
        }
        _ => Vec::new(),
    }
}

/// The env of a seat signed in with `sign_in`. A subscription's CLI reads its route from its own
/// config file (pi `models.json`), so a provider API-key env override (which would switch the
/// CLI into API-key mode for that provider) and the native base URLs are kept out; only the
/// CONNECT proxy stays.
pub(crate) fn seat_env_for_sign_in(
    cli: &str,
    sign_in: &crate::seat_credentials::SeatSignIn,
    bearer: &str,
) -> Vec<(String, String)> {
    let mut env = match sign_in.kind {
        Some(kind) => seat_env_for(cli, kind, bearer),
        None => seat_env_all(bearer),
    };
    if sign_in.kind.is_none() || !sign_in.subscriptions.is_empty() {
        env.retain(|(name, _)| {
            !matches!(
                name.as_str(),
                "ANTHROPIC_API_KEY" | "OPENAI_API_KEY" | "ANTHROPIC_BASE_URL" | "OPENAI_BASE_URL"
            )
        });
    }
    if cli == "copilot"
        && sign_in
            .subscriptions
            .contains(&crate::seat_credentials::Subscription::Copilot)
    {
        // The CLI's BYOK mode against the Copilot route: the bearer is the unit's key, the
        // gateway sends the broker's GitHub token upstream (DES-SEAT-LOGIN-SUBSCRIPTIONS 7).
        let url = crate::seat_credentials::Subscription::Copilot.gateway_url();
        env.extend([
            ("COPILOT_PROVIDER_BASE_URL".to_string(), url),
            ("COPILOT_PROVIDER_TYPE".to_string(), "openai".to_string()),
            (
                "COPILOT_PROVIDER_BEARER_TOKEN".to_string(),
                bearer.to_string(),
            ),
            ("COPILOT_AUTO_UPDATE".to_string(), "false".to_string()),
        ]);
    }
    if cli == "opencode" {
        // (core#1016) The seat's only egress is the gateway, which serves model routes, not
        // opencode's own services: read the catalogue snapshot bundled with the pinned CLI
        // instead of fetching (and periodically refreshing) `models.opencode.ai`, and never
        // check `opencode.ai` for an update. Its model is pinned to a brokered route in its
        // `opencode.json` (`seat_credentials::opencode_pin_to_routes`).
        env.extend(OPENCODE_SEAT_ENV.map(|(k, v)| (k.to_string(), v.to_string())));
    }
    env
}

/// (core#1016) The env an opencode seat runs with so it reaches nothing but the gateway.
pub(crate) const OPENCODE_SEAT_ENV: [(&str, &str); 2] = [
    ("OPENCODE_DISABLE_MODELS_FETCH", "1"),
    ("OPENCODE_DISABLE_AUTOUPDATE", "1"),
];

/// The model copilot's `--model X` / `--model=X` selects on `args`: the LAST one, as copilot
/// takes it, never past a `--`. A copilot seat with no selection is given one of its account's
/// allowed models ([`crate::copilot_account::seat_model`]): BYOK mode has no server catalogue and
/// refuses to start without a model (core#990).
pub(crate) fn copilot_model_flag(args: &[String]) -> Option<String> {
    let mut model = None;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--" {
            break;
        }
        if let Some(m) = a.strip_prefix("--model=") {
            model = Some(m.to_string());
        } else if a == "--model" {
            model = args.get(i + 1).cloned();
            i += 1;
        }
        i += 1;
    }
    model
}

/// The wire API copilot's BYOK mode must use for the model its seat sends, resolved as copilot
/// does: `COPILOT_PROVIDER_WIRE_MODEL`, else the last `--model X`/`--model=X`, else
/// `COPILOT_MODEL`, else `COPILOT_PROVIDER_MODEL_ID`. GPT models are served on `/responses`
/// (the CLI's own rule: GPT-5 needs it), every other model on the default chat completions.
/// `None` = the default, or an explicit `COPILOT_PROVIDER_WIRE_API` already chosen (never
/// overridden).
pub(crate) fn copilot_wire_api(
    args: &[String],
    env: impl Fn(&str) -> Option<String>,
) -> Option<&'static str> {
    if env("COPILOT_PROVIDER_WIRE_API").is_some_and(|v| !v.is_empty()) {
        return None;
    }
    let model = crate::copilot_account::selected_model(args, &env)?;
    model.starts_with("gpt-").then_some("responses")
}

// codex lg-r1 #3: seat-login is a separate process; keep publication inside this
// transaction too. All callers acquire PUBLISH_LOCK -> CONFIG_LOCK -> config/.lock.
pub(crate) struct ConfigTransaction {
    _publish: std::sync::MutexGuard<'static, ()>,
    _config: std::sync::MutexGuard<'static, ()>,
    _file: fs::File,
}

impl Drop for ConfigTransaction {
    // Unlock before the close, as `seat_refresh::MutationLock` does: a child forked meanwhile
    // shares the `flock`'d description until its exec, and would keep the lock past this owner.
    fn drop(&mut self) {
        let _ = self._file.unlock();
    }
}

pub(crate) fn config_transaction(dir: &Path) -> Result<ConfigTransaction, String> {
    let publishing = PUBLISH_LOCK
        .lock()
        .map_err(|_| "gateway publish lock poisoned")?;
    let config = CONFIG_LOCK
        .lock()
        .map_err(|_| "gateway config lock poisoned")?;
    fs::create_dir_all(dir.join("config")).map_err(|e| e.to_string())?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("config/.lock"))
        .map_err(|e| e.to_string())?;
    file.lock().map_err(|e| e.to_string())?;
    Ok(ConfigTransaction {
        _publish: publishing,
        _config: config,
        _file: file,
    })
}

/// (tests) Provision routes and allowlisted hosts without losing live registrations. Only the routes
/// and hosts from `config` are used; keys are owned by register/deregister, never provisioning.
#[cfg(test)]
pub(crate) fn configure_gateway(dir: &Path, config: &GatewayConfig) -> Result<(), String> {
    let _transaction = config_transaction(dir)?;
    let units = read_json(&dir.join("config/units.json"))?.unwrap_or_default();
    let mut settings = config.clone();
    settings.units.clear();
    atomic_json(&dir.join("config/gateway.json"), &settings)?;
    settings.units = units;
    persist_units(dir, &settings)
}

/// Add (or replace) one unit key and atomically publish the new strict auth policy.
#[cfg(test)]
pub(crate) fn register_unit(dir: &Path, unit: UnitKey) -> Result<(), String> {
    let _transaction = config_transaction(dir)?;
    register_unit_locked(dir, unit)
}

pub(crate) fn register_unit_locked(dir: &Path, unit: UnitKey) -> Result<(), String> {
    let mut config = load_config(dir)?;
    config.units.retain(|u| u.key != unit.key);
    config.units.push(unit);
    persist_units(dir, &config)
}

/// Accept only a plain identifier before it becomes a literal HTTP header value.
pub(crate) fn validate_chatgpt_account(account: Option<&str>) -> Result<(), String> {
    if account.is_some_and(|a| {
        a.is_empty()
            || a.len() > 128
            || !a
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    }) {
        return Err("the ChatGPT account id is not a plain identifier".into());
    }
    Ok(())
}

/// Accept only a Copilot API host (`api.githubcopilot.com` or `api.<plan>.githubcopilot.com`)
/// before it becomes a route's upstream: a credential never redirects the gateway elsewhere.
pub(crate) fn validate_copilot_host(host: &str) -> Result<(), String> {
    let plan_ok = |p: &str| {
        !p.is_empty()
            && p.len() <= 63
            && p.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    };
    let ok = host == COPILOT_DEFAULT_HOST
        || host
            .strip_prefix("api.")
            .and_then(|r| r.strip_suffix(".githubcopilot.com"))
            .is_some_and(plan_ok);
    if ok {
        Ok(())
    } else {
        Err("the Copilot API host is not a githubcopilot.com API host".into())
    }
}

/// The literals a sign-in publishes on its agent's routes, keyed by route credential file: each
/// ChatGPT route's account id, each Copilot route's API host, and the models the copilot CLI's
/// sign-in may use. Identifiers, never credentials.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RouteLiterals {
    pub(crate) accounts: Vec<(String, String)>,
    pub(crate) hosts: Vec<(String, String)>,
    pub(crate) models: Vec<(String, crate::copilot_account::CopilotAccount)>,
}

impl RouteLiterals {
    pub(crate) fn validate(&self, cli: &str) -> Result<(), String> {
        for (file, account) in &self.accounts {
            if route_owner(file) != Some(cli) {
                return Err(format!("{cli}: route {file} is not this agent's"));
            }
            validate_chatgpt_account(Some(account))?;
        }
        for (file, host) in &self.hosts {
            if route_owner(file) != Some(cli) {
                return Err(format!("{cli}: route {file} is not this agent's"));
            }
            validate_copilot_host(host)?;
        }
        for (file, account) in &self.models {
            if route_owner(file) != Some(cli) {
                return Err(format!("{cli}: route {file} is not this agent's"));
            }
            account.validate()?;
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) fn set_chatgpt_account(dir: &Path, account: Option<&str>) -> Result<(), String> {
    validate_chatgpt_account(account)?;
    let _transaction = config_transaction(dir)?;
    let literals = RouteLiterals {
        accounts: account
            .map(|a| vec![(CODEX_CHATGPT_FILE.to_string(), a.to_string())])
            .unwrap_or_default(),
        ..Default::default()
    };
    set_route_literals_locked(dir, "codex", &literals)
}

/// Replace every literal on `cli`'s routes with `literals` (empty = signed out).
fn set_route_literals_locked(
    dir: &Path,
    cli: &str,
    literals: &RouteLiterals,
) -> Result<(), String> {
    literals.validate(cli)?;
    let mut config = load_config(dir)?;
    config
        .chatgpt_accounts
        .retain(|file, _| route_owner(file) != Some(cli));
    config
        .copilot_hosts
        .retain(|file, _| route_owner(file) != Some(cli));
    config
        .copilot_models
        .retain(|file, _| route_owner(file) != Some(cli));
    for (file, account) in &literals.accounts {
        config
            .chatgpt_accounts
            .insert(file.clone(), account.clone());
    }
    for (file, host) in &literals.hosts {
        config.copilot_hosts.insert(file.clone(), host.clone());
    }
    for (file, account) in &literals.models {
        config.copilot_models.insert(file.clone(), account.clone());
    }
    let mut settings = config.clone();
    settings.units.clear();
    atomic_json(&dir.join("config/gateway.json"), &settings)?;
    persist_units(dir, &config)
}

/// Whether the served config already carries exactly `literals` on `cli`'s routes.
pub(crate) fn route_literals_current(
    dir: &Path,
    cli: &str,
    literals: &RouteLiterals,
) -> Result<bool, String> {
    let config = load_config(dir)?;
    let owned = |m: &std::collections::BTreeMap<String, String>| -> Vec<(String, String)> {
        m.iter()
            .filter(|(f, _)| route_owner(f) == Some(cli))
            .map(|(f, v)| (f.clone(), v.clone()))
            .collect()
    };
    let sorted = |v: &[(String, String)]| {
        let mut v = v.to_vec();
        v.sort();
        v
    };
    let mut models: Vec<_> = literals.models.clone();
    models.sort_by(|x, y| x.0.cmp(&y.0));
    let owned_models: Vec<_> = config
        .copilot_models
        .iter()
        .filter(|(f, _)| route_owner(f) == Some(cli))
        .map(|(f, v)| (f.clone(), v.clone()))
        .collect();
    Ok(
        owned(&config.chatgpt_accounts) == sorted(&literals.accounts)
            && owned(&config.copilot_hosts) == sorted(&literals.hosts)
            && owned_models == models,
    )
}

/// The models the copilot CLI's sign-in may use, as last published on its route (`None` = not
/// resolved yet, or no gateway config). Read by the unit that arms a copilot seat.
pub(crate) fn copilot_account(dir: &Path) -> Option<crate::copilot_account::CopilotAccount> {
    load_config(dir)
        .ok()?
        .copilot_models
        .remove(COPILOT_CLI_FILE)
}

/// The host half of route sign-in, for any transport (k8s-swap B-4): the route literals are
/// persisted and the config re-rendered under the config transaction, then `publish` ships it.
pub(crate) fn route_sign_in_with(
    dir: &Path,
    cli: &str,
    literals: &RouteLiterals,
    publish: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let _transaction = config_transaction(dir)?;
    set_route_literals_locked(dir, cli, literals)?;
    rerender_without_pending(dir)?; // agy lg-r1 A8: never resurrect pending revocations.
    let config = load_config(dir)?;
    persist_units(dir, &config)?;
    publish()
}

/// The host half of sign-out confirmation for a transport that answers whether a gateway serves
/// (k8s-swap B-4): `serving` = `Some(true)` serving (the generation is confirmed with a readiness
/// key), `Some(false)` none serving (published if it can be, and no pending key can be served),
/// `None` unknown (refused).
///
/// `fenced` = no gateway can start on its own (its Deployment is scaled to zero): only then are
/// the pending revocations cleared without a confirmation (codex b4-r2 #1). Otherwise a gateway
/// the cluster restarts between the state read and the publication could hold the previous
/// config, so the revocations stay pending until a serving generation confirms them.
pub(crate) fn confirm_sign_out_with(
    dir: &Path,
    cli: &str,
    serving: Option<bool>,
    fenced: bool,
    mut publish: impl FnMut() -> Result<(), String>,
    confirm: impl FnMut(&str, bool) -> Result<(), String>,
) -> Result<(), String> {
    let _transaction = config_transaction(dir)?;
    set_route_literals_locked(dir, cli, &RouteLiterals::default())?;
    rerender_without_pending(dir)?;
    match serving {
        Some(true) => confirm_generation(dir, publish, confirm)
            .map_err(|e| format!("sign-out could not confirm gateway config application: {e}")),
        Some(false) => {
            publish()?;
            if fenced {
                atomic_json(&revoking_path(dir), &Vec::<String>::new())
            } else {
                Ok(())
            }
        }
        None => Err("sign-out could not confirm gateway state".into()),
    }
}

fn confirm_generation(
    dir: &Path,
    mut publish: impl FnMut() -> Result<(), String>,
    mut confirm: impl FnMut(&str, bool) -> Result<(), String>,
) -> Result<(), String> {
    let probe = UnitKey::new("readiness", "sign-out", "broker");
    register_unit_locked(dir, probe.clone())?;
    let applied = publish().and_then(|()| confirm(&probe.key, true));
    // Remove even on failure; pending revocation preserves a failed acknowledgement.
    deregister_unit_locked(dir, &probe.key)?;
    publish()?;
    confirm(&probe.key, false)?;
    let mut pending = load_revoking(dir)?;
    pending.retain(|k| k != &probe.key);
    atomic_json(&revoking_path(dir), &pending)?;
    applied
}

/// Revoke one key. Repeating a revocation is harmless; all other keys and routes survive. The key
/// is recorded as PENDING revocation (`config/revoking.json`) before it leaves the served list,
/// and stays there until the gateway is seen refusing it ([`settle_revoking`]) or the gateway
/// container is gone (codex gw-r4 P2: a failed publish, a crash or a failed quarantine must not
/// lose the one record of a key the gateway may still accept).
#[cfg(test)]
pub(crate) fn deregister_unit(dir: &Path, key: &str) -> Result<(), String> {
    let _transaction = config_transaction(dir)?;
    deregister_unit_locked(dir, key)
}

pub(crate) fn deregister_unit_locked(dir: &Path, key: &str) -> Result<(), String> {
    let mut config = load_config(dir)?;
    mark_revoking(dir, [key.to_string()])?;
    config.units.retain(|u| u.key != key);
    persist_units(dir, &config)
}

pub(crate) fn revoking_path(dir: &Path) -> PathBuf {
    dir.join("config/revoking.json")
}

pub(crate) fn load_revoking(dir: &Path) -> Result<Vec<String>, String> {
    Ok(read_json(&revoking_path(dir))?.unwrap_or_default())
}

/// Add `keys` to the pending revocations (callers hold `CONFIG_LOCK`).
pub(crate) fn mark_revoking(
    dir: &Path,
    keys: impl IntoIterator<Item = String>,
) -> Result<(), String> {
    let mut pending = load_revoking(dir)?;
    for k in keys {
        if !pending.contains(&k) {
            pending.push(k);
        }
    }
    atomic_json(&revoking_path(dir), &pending)
}

/// Re-render the served config from the authoritative state with every pending key left out,
/// returning the pending keys (callers hold `CONFIG_LOCK`). A crash between the two writes of
/// [`persist_units`] can leave a rendered config that still authorizes a pending key (codex
/// gw-r5 P2): it is never republished as found.
pub(crate) fn rerender_without_pending(dir: &Path) -> Result<Vec<String>, String> {
    let pending = load_revoking(dir)?;
    if pending.is_empty() {
        return Ok(pending);
    }
    let mut config = load_config(dir)?;
    config.units.retain(|u| !pending.contains(&u.key));
    persist_units(dir, &config)?;
    Ok(pending)
}

/// The pinned OSS helper image that writes into the gateway's volumes from inside the runtime's
/// VM. A write from the macOS side of a bind mount never reaches the gateway's file watcher
/// (inotify does not cross virtiofs), so every config change is published from in there.
pub(crate) const HELPER_IMAGE: &str = "busybox:1.37";

// codex lg-r3 R5: a runtime client dying does not stop its daemon-owned container.
// Journal before spawn; the next lock owner must settle abandoned helpers before mutating.
pub(crate) fn unsettled_path(dir: &Path, scope: &str) -> PathBuf {
    dir.join("refresh").join(format!("{scope}.unsettled"))
}

/// Serializes register/deregister WITH their publish, so the served config is never older than
/// the last change (two units racing could otherwise publish out of order and drop a key).
pub(crate) static PUBLISH_LOCK: Mutex<()> = Mutex::new(());

/// Fill missing default routes while retaining the daemon's existing provider overrides.
// codex lg-r1 #11: preserve overrides on existing routes, fill the missing C4 routes.
pub(crate) fn reconcile_routes(config: &mut GatewayConfig) {
    for mut route in GatewayConfig::default().providers {
        if !config.providers.iter().any(|r| r.port == route.port) {
            if let Some(old) = config
                .providers
                .iter()
                .find(|r| r.provider == route.provider)
            {
                route.upstream_host = old.upstream_host.clone();
                route.tls = old.tls;
            }
            config.providers.push(route);
        }
    }
}

/// The config this daemon provisions its gateway with, `config/gateway.json` rewritten to match:
/// the persisted routes reconciled with the defaults, and `egress_hosts` as the CONNECT allowlist.
/// The allowlist is replaced, never merged: the persisted one is an earlier daemon's, and keeping
/// it froze the first daemon's (usually empty) list, so a later `WICKED_SEAT_EGRESS_HOSTS` was
/// ignored and every allowed host was refused. A host dropped from it is refused.
///
/// (core#2204) The local routes and default model are replaced the same way: a backend the
/// operator removed is no longer served. A backend still declared keeps the listener it had (an
/// insert or reorder in the file never moves a running unit's backend to another server); a new
/// one takes the lowest free listener, one a just-removed backend held only when no other is
/// free.
#[cfg(test)]
pub(crate) fn provision_config(
    dir: &Path,
    egress_hosts: Vec<String>,
    local_routes: Vec<LocalRoute>,
    local_default: Option<String>,
) -> Result<GatewayConfig, String> {
    provision_config_with(
        dir,
        egress_hosts,
        local_routes,
        local_default,
        Default::default(),
    )
}

/// [`provision_config`] with the other CLIs' local defaults.
pub(crate) fn provision_config_with(
    dir: &Path,
    egress_hosts: Vec<String>,
    local_routes: Vec<LocalRoute>,
    local_default: Option<String>,
    local_cli_defaults: std::collections::BTreeMap<String, String>,
) -> Result<GatewayConfig, String> {
    let mut config = load_config(dir)?;
    reconcile_routes(&mut config);
    config.egress_hosts = egress_hosts;
    config.local_routes = stable_ports(&config.local_routes, local_routes);
    config.local_default = local_default;
    config.local_cli_defaults = local_cli_defaults;
    let mut settings = config.clone();
    settings.units.clear();
    atomic_json(&dir.join("config/gateway.json"), &settings)?;
    Ok(config)
}

/// (core#2204) Record what the gateway did with each declared backend, AFTER the config is
/// published and the gateway answers: a failed publish leaves the last published status, so the
/// status never advertises routes the gateway does not serve.
pub(crate) fn record_local_status(dir: &Path, status: Vec<LocalStatus>) -> Result<(), String> {
    let mut config = load_config(dir)?;
    config.local_status = status;
    config.units.clear();
    atomic_json(&dir.join("config/gateway.json"), &config)
}

/// (core#2204) `routes` with each one still declared in `served` on its served port.
fn stable_ports(served: &[LocalRoute], mut routes: Vec<LocalRoute>) -> Vec<LocalRoute> {
    let block = crate::local_models::FIRST_PORT
        ..crate::local_models::FIRST_PORT + crate::local_models::MAX_BACKENDS as u16;
    let kept = |name: &str| {
        served
            .iter()
            .find(|s| s.name == name && block.contains(&s.port))
            .map(|s| s.port)
    };
    let mut taken: Vec<u16> = routes.iter().filter_map(|r| kept(&r.name)).collect();
    for r in &mut routes {
        r.port = match kept(&r.name) {
            Some(p) => p,
            None => {
                let free = |p: &u16| !taken.contains(p);
                let p = block
                    .clone()
                    .filter(free)
                    .find(|p| !served.iter().any(|s| s.port == *p))
                    .or_else(|| block.clone().find(free))
                    .expect("at most MAX_BACKENDS routes");
                taken.push(p);
                p
            }
        };
    }
    routes
}

/// A credential-free model request record (the access-log tool arguments are not retained).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct GatewayRecord {
    pub(crate) status: u16,
    pub(crate) unit: String,
    pub(crate) run: String,
    /// (core#1543) The upstream the gateway sent the request to (`endpoint`, from the gateway's
    /// own route config: `api.anthropic.com:443`, `chatgpt.com:443`…), never anything the seat
    /// sent. Absent on a request the gateway answered itself (readiness) or refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) endpoint: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) tools: Vec<String>,
    pub(crate) input_tokens: Option<u64>,
    pub(crate) output_tokens: Option<u64>,
    pub(crate) text: Vec<String>,
    /// (core#2204) The operator-declared local backend that served the request, by NAME, from the
    /// gateway's own record (`wicked_local`: the admitting key's `local` metadata on that
    /// backend's listener, as served at that moment), so the unit's evidence names the local
    /// model it ran on whatever upstream the name pointed at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) local_backend: Option<String>,
}

/// True only when the line has no provider/unit key shape. Conservatively reject even partial
/// `sk-` / `wk-` tokens followed by a key character; leaked keys must never become records.
pub(crate) fn redact_check(line: &str) -> bool {
    !["sk-", "wk-"].iter().any(|prefix| {
        line.match_indices(*prefix).any(|(at, _)| {
            line.as_bytes()
                .get(at + prefix.len())
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'-' || *c == b'_')
        })
    })
}

/// Parse request-scoped JSON lines for a unit id or its metadata name (`unit-<id>`). Unscoped,
/// malformed and unsafe envelopes are dropped; unsafe payloads keep only the envelope (core#1546).
pub(crate) fn parse_records(log: &str, unit_key_name_or_unit: &str) -> Vec<GatewayRecord> {
    log.lines()
        .filter_map(|line| {
            let v: Value = serde_json::from_str(line).ok()?;
            if v["scope"].as_str()? != "request" {
                return None;
            }
            let unit = v["wicked_unit"].as_str().unwrap_or("none");
            if unit != unit_key_name_or_unit && format!("unit-{unit}") != unit_key_name_or_unit {
                return None;
            }
            let mut record = GatewayRecord {
                status: u16::try_from(v["http.status"].as_u64()?).ok()?,
                unit: unit.into(),
                run: v["wicked_run"].as_str().unwrap_or("none").into(),
                endpoint: v["endpoint"].as_str().map(str::to_string),
                model: None,
                tools: Vec::new(),
                input_tokens: None,
                output_tokens: None,
                text: Vec::new(),
                local_backend: v["wicked_local"]
                    .as_str()
                    .filter(|n| *n != "none" && !n.is_empty())
                    .map(str::to_string),
            };
            if !redact_check(&serde_json::to_string(&record).ok()?) {
                return None;
            }
            // Check raw and decoded payloads; retain only the safe envelope on failure (core#1546).
            if !redact_check(line) || !redact_check(&v.to_string()) {
                return Some(record);
            }
            let strings = |field: &str| -> Vec<String> {
                match &v[field] {
                    Value::Array(a) => a
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect(),
                    Value::String(s) => vec![s.clone()],
                    _ => Vec::new(),
                }
            };
            record.model = v["llm_model"]
                .as_str()
                .or_else(|| v["gen_ai.request.model"].as_str())
                .map(str::to_string);
            record.tools = v["llm_tools"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|tool| tool["name"].as_str())
                .map(str::to_string)
                .collect();
            record.input_tokens = v["llm_in"]
                .as_u64()
                .or_else(|| v["gen_ai.usage.input_tokens"].as_u64());
            record.output_tokens = v["llm_out"]
                .as_u64()
                .or_else(|| v["gen_ai.usage.output_tokens"].as_u64());
            record.text = strings("llm_text");
            Some(record)
        })
        .collect()
}

/// Append `records` to the unit's gateway evidence file (one JSON object per line), best
/// effort: the evidence is a record, never a gate input that could fail the unit.
pub(crate) fn write_records(path: &Path, records: &[GatewayRecord]) {
    if records.is_empty() {
        return;
    }
    let mut body = String::new();
    for r in records {
        if let Ok(line) = serde_json::to_string(r) {
            body.push_str(&line);
            body.push('\n');
        }
    }
    let written = path
        .parent()
        .map_or(Ok(()), crate::gate_hook::create_dir_all_private)
        .and_then(|()| fs::OpenOptions::new().create(true).append(true).open(path))
        .and_then(|mut f| f.write_all(body.as_bytes()));
    if let Err(e) = written {
        eprintln!(
            "wicked-core: gateway records not written to {}: {e}",
            path.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    const PROVEN: &str = include_str!("../tests/fixtures/gateway/proven-config.yaml");
    const ACCESS_LOG: &str = include_str!("../tests/fixtures/gateway/access-log.ndjson");

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir()
                .join(format!("wicked-agw-test-{}", uuid::Uuid::new_v4().simple()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// The copilot seat's BYOK env: the Copilot route, the unit's key as the bearer (the only
    /// credential the seat holds); the wire API follows the unit's model.
    /// (core#1016) An opencode seat never fetches `models.opencode.ai` or checks `opencode.ai`
    /// for an update (the gateway is its only egress and serves neither); no other seat gets it.
    #[test]
    fn an_opencode_seat_reads_its_bundled_catalogue_and_never_self_updates() {
        let sign_in = crate::seat_credentials::SeatSignIn {
            kind: None,
            subscriptions: vec![crate::seat_credentials::Subscription::OpencodeAnthropicKey],
        };
        let env = seat_env_for_sign_in("opencode", &sign_in, "wk-test-PLACEHOLDER");
        for (k, v) in OPENCODE_SEAT_ENV {
            assert!(env.iter().any(|(a, b)| a == k && b == v), "{k}: {env:?}");
        }
        assert!(env
            .iter()
            .any(|(k, v)| k == "HTTPS_PROXY" && v == "http://agw:3000"));
        let pi = crate::seat_credentials::SeatSignIn {
            kind: None,
            subscriptions: vec![crate::seat_credentials::Subscription::PiAnthropic],
        };
        assert!(!seat_env_for_sign_in("pi", &pi, "wk-test-PLACEHOLDER")
            .iter()
            .any(|(k, _)| k.starts_with("OPENCODE_")));
    }

    #[test]
    fn copilot_seats_run_byok_on_the_copilot_route() {
        let sign_in = crate::seat_credentials::SeatSignIn {
            kind: None,
            subscriptions: vec![crate::seat_credentials::Subscription::Copilot],
        };
        let env = seat_env_for_sign_in("copilot", &sign_in, "wk-test-PLACEHOLDER");
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("COPILOT_PROVIDER_BASE_URL"), Some("http://agw:4012"));
        assert_eq!(get("COPILOT_PROVIDER_TYPE"), Some("openai"));
        assert_eq!(
            get("COPILOT_PROVIDER_BEARER_TOKEN"),
            Some("wk-test-PLACEHOLDER")
        );
        assert_eq!(get("OPENAI_API_KEY"), None);
        assert_eq!(get("HTTPS_PROXY"), Some("http://agw:3000"));
        let argv = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let none = |_: &str| None::<String>;
        // core#990: BYOK exits 1 without a model, and the seat's env names none: the runner gives
        // it one of its account's allowed models (`copilot_account::seat_model`, OD-1).
        assert_eq!(get("COPILOT_MODEL"), None);
        let seat = |k: &str| get(k).map(str::to_string);
        assert_eq!(
            crate::copilot_account::selected_model(&argv(&["copilot", "-p", "x"]), seat),
            None
        );
        let only =
            |k: &'static str, v: &'static str| move |n: &str| (n == k).then(|| v.to_string());
        // An allowed model's wire API (`gpt-*` → responses), as the seat resolves it.
        assert_eq!(
            copilot_wire_api(
                &argv(&["copilot", "-p", "x"]),
                only("COPILOT_MODEL", "gpt-4.1")
            ),
            Some("responses")
        );
        // copilot takes the LAST `--model`, in either spelling, and none past a `--`.
        assert_eq!(
            copilot_wire_api(
                &argv(&["copilot", "--model", "gpt-5.4", "--model=claude-sonnet-4"]),
                none
            ),
            None
        );
        assert_eq!(
            copilot_wire_api(
                &argv(&["copilot", "--model=claude-sonnet-4", "--model", "gpt-5.4"]),
                none
            ),
            Some("responses")
        );
        assert_eq!(
            copilot_wire_api(&argv(&["copilot", "--", "--model", "gpt-5.4"]), none),
            None
        );
        assert_eq!(
            copilot_wire_api(&argv(&["copilot", "--model", "gpt-5.5", "-p", "x"]), none),
            Some("responses")
        );
        assert_eq!(
            copilot_wire_api(&argv(&["copilot", "--model=gpt-6.1-sol"]), none),
            Some("responses")
        );
        assert_eq!(
            copilot_wire_api(&argv(&["copilot", "--model", "claude-sonnet-5"]), none),
            None
        );
        assert_eq!(copilot_wire_api(&argv(&["copilot", "-p", "x"]), none), None);
        // copilot's own precedence: the BYOK wire model, then the flag, then the env model.
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert_eq!(
            copilot_wire_api(&argv(&["copilot"]), env(&[("COPILOT_MODEL", "gpt-5.5")])),
            Some("responses")
        );
        assert_eq!(
            copilot_wire_api(
                &argv(&["copilot"]),
                env(&[("COPILOT_PROVIDER_MODEL_ID", "gpt-5.5")])
            ),
            Some("responses")
        );
        assert_eq!(
            copilot_wire_api(
                &argv(&["copilot", "--model", "gpt-5.5"]),
                env(&[("COPILOT_PROVIDER_WIRE_MODEL", "claude-sonnet-5")])
            ),
            None
        );
        assert_eq!(
            copilot_wire_api(
                &argv(&["copilot", "--model", "claude-sonnet-5"]),
                env(&[("COPILOT_MODEL", "gpt-5.5")])
            ),
            None,
            "the flag wins over the env model"
        );
        assert_eq!(
            copilot_wire_api(
                &argv(&["copilot", "--model", "gpt-5.5"]),
                env(&[("COPILOT_PROVIDER_WIRE_API", "completions")])
            ),
            None,
            "an explicit wire API is never overridden"
        );
        // copilot's route reads the unit from Authorization (its BYOK bearer) and admits only it.
        let config = GatewayConfig {
            units: vec![
                UnitKey::new("r", "r#1", "copilot"),
                UnitKey::new("r", "r#2", "pi"),
            ],
            ..Default::default()
        };
        let rendered = render(&config);
        let p = &bind(&rendered, 4012)["listeners"][0]["routes"][0]["policies"];
        assert_eq!(
            p["apiKey"]["location"],
            json!({"header": {"name": "authorization", "prefix": "Bearer "}})
        );
        assert_eq!(p["apiKey"]["keys"].as_array().unwrap().len(), 1);
        assert_eq!(p["apiKey"]["keys"][0]["metadata"]["seat"], "copilot");
    }

    fn bind(rendered: &Value, port: u16) -> &Value {
        rendered["binds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["port"] == port)
            .unwrap()
    }

    /// DES-SEAT-LOGIN-SUBSCRIPTIONS decision 2: a model route admits only its owner agent's unit
    /// keys (a pi seat can no longer spend codex's sign-in, nor codex pi's); a route no agent
    /// owns admits none; readiness keeps every key.
    #[test]
    fn each_route_admits_only_its_owner_agents_units() {
        let mut config = GatewayConfig::default();
        let pi = UnitKey::new("r", "r#1", "pi");
        let codex = UnitKey::new("r", "r#2", "codex");
        config.units = vec![pi.clone(), codex.clone()];
        config.providers.push(ModelRoute {
            port: 4999 - 1,
            provider: Provider::OpenAI,
            upstream_host: "stub:8080".into(),
            tls: false,
            credential_file: PathBuf::from("/broker/custom.key"),
            kind: Some(CredentialKind::ProviderKey),
            unit_header: None,
        });
        let rendered = render(&config);
        let keys = |port: u16| -> Vec<String> {
            bind(&rendered, port)["listeners"][0]["routes"][0]["policies"]["apiKey"]["keys"]
                .as_array()
                .unwrap()
                .iter()
                .map(|k| k["key"].as_str().unwrap().to_string())
                .collect()
        };
        for port in [4001, 4002] {
            assert_eq!(keys(port), vec![codex.key.clone()], "{port}");
        }
        for port in [4003, 4006, 4007, 4008] {
            assert_eq!(keys(port), vec![pi.key.clone()], "{port}");
        }
        for port in [4000, 4004, 4005] {
            assert!(keys(port).is_empty(), "{port}");
        }
        assert!(
            keys(4998).is_empty(),
            "a route no agent owns admits no unit"
        );
        let ready = &bind(&rendered, READY_PORT)["listeners"][0]["routes"][0]["policies"];
        assert_eq!(ready["apiKey"]["keys"].as_array().unwrap().len(), 2);
    }

    /// Decision 3/4: the subscription routes read the unit from `x-wicked-unit` and strip it,
    /// carry their own ChatGPT account and Copilot host, and inject the broker's bearer.
    #[test]
    fn subscription_routes_render_their_unit_header_account_and_host() {
        let mut config = GatewayConfig {
            units: vec![UnitKey::new("r", "r#1", "pi")],
            ..Default::default()
        };
        config
            .chatgpt_accounts
            .insert("pi.chatgpt.token".into(), "acct-FAKE-pi".into());
        config
            .chatgpt_accounts
            .insert("openai.token".into(), "acct-FAKE-codex".into());
        let rendered = render(&config);
        let policies =
            |port: u16| bind(&rendered, port)["listeners"][0]["routes"][0]["policies"].clone();
        let backends =
            |port: u16| bind(&rendered, port)["listeners"][0]["routes"][0]["backends"].clone();
        for port in [4006, 4007, 4008] {
            let p = policies(port);
            assert_eq!(
                p["apiKey"]["location"],
                json!({"header": {"name": UNIT_HEADER}})
            );
            assert!(
                p["requestHeaderModifier"]["remove"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(UNIT_HEADER)),
                "{port}"
            );
            assert!(
                p["backendAuth"]["key"]["value"]["file"].is_string(),
                "{port}"
            );
        }
        assert_eq!(
            policies(4007)["requestHeaderModifier"]["set"],
            json!({"chatgpt-account-id": "acct-FAKE-pi"})
        );
        assert_eq!(
            policies(4002)["requestHeaderModifier"],
            json!({"set": {"chatgpt-account-id": "acct-FAKE-codex"}})
        );
        assert!(policies(4006)["requestHeaderModifier"]["remove"]
            .as_array()
            .unwrap()
            .contains(&json!("x-api-key")));
        assert_eq!(backends(4006), json!([{"host": "api.anthropic.com:443"}]));
        assert_eq!(backends(4007), json!([{"host": "chatgpt.com:443"}]));
        assert_eq!(
            backends(4008),
            json!([{"host": "api.githubcopilot.com:443"}])
        );
        config.copilot_hosts.insert(
            "pi.copilot.token".into(),
            "api.business.githubcopilot.com".into(),
        );
        let rendered = render(&config);
        assert_eq!(
            bind(&rendered, 4008)["listeners"][0]["routes"][0]["backends"],
            json!([{"host": "api.business.githubcopilot.com:443"}])
        );
        // OD-1: the copilot CLI's route targets its account's own Copilot API host, and sends the
        // CLI's integration id (the one its models were listed with); pi's route sends its own.
        assert_eq!(
            backends(4012),
            json!([{"host": "api.githubcopilot.com:443"}])
        );
        assert_eq!(
            policies(4012)["requestHeaderModifier"]["set"],
            json!({"copilot-integration-id": crate::copilot_account::INTEGRATION_ID})
        );
        assert!(policies(4008)["requestHeaderModifier"]["set"]
            .get("copilot-integration-id")
            .is_none());
        config.copilot_hosts.insert(
            COPILOT_CLI_FILE.into(),
            "api.individual.githubcopilot.com".into(),
        );
        assert_eq!(
            bind(&render(&config), 4012)["listeners"][0]["routes"][0]["backends"],
            json!([{"host": "api.individual.githubcopilot.com:443"}])
        );
        // The existing routes keep their native credential headers.
        assert_eq!(
            policies(4003)["apiKey"]["location"],
            json!({"header": {"name": "authorization", "prefix": "Bearer "}})
        );
    }

    #[test]
    fn route_literals_are_per_agent_validated_and_a_legacy_account_is_folded_into_codex() {
        let temp = TempDir::new();
        fs::create_dir_all(temp.0.join("config")).unwrap();
        fs::write(
            temp.0.join("config/gateway.json"),
            r#"{"units":[],"providers":[],"egress_hosts":[],"chatgpt_account":"acct-FAKE-old"}"#,
        )
        .unwrap();
        let loaded = load_config(&temp.0).unwrap();
        assert_eq!(
            loaded
                .chatgpt_accounts
                .get("openai.token")
                .map(String::as_str),
            Some("acct-FAKE-old")
        );
        assert!(!serde_json::to_string(&loaded)
            .unwrap()
            .contains("\"chatgpt_account\""));
        let pi = RouteLiterals {
            accounts: vec![("pi.chatgpt.token".into(), "acct-FAKE-pi".into())],
            hosts: vec![(
                "pi.copilot.token".into(),
                "api.individual.githubcopilot.com".into(),
            )],
            models: Vec::new(),
        };
        set_route_literals_locked(&temp.0, "pi", &pi).unwrap();
        let after = load_config(&temp.0).unwrap();
        assert_eq!(
            after.chatgpt_accounts.len(),
            2,
            "codex's account is untouched"
        );
        set_route_literals_locked(&temp.0, "pi", &RouteLiterals::default()).unwrap();
        let after = load_config(&temp.0).unwrap();
        assert_eq!(after.chatgpt_accounts.len(), 1);
        assert!(after.copilot_hosts.is_empty());
        // copilot's account (OD-1): its host and models are published together, read back by
        // the unit that arms a copilot seat, compared as current, and cleared on sign-out.
        let account = crate::copilot_account::CopilotAccount {
            models: vec![crate::copilot_account::CopilotModel {
                id: "gpt-4.1".into(),
                endpoints: vec!["/responses".into()],
                multiplier: None,
                price: None,
            }],
            default: None,
            resolved_at: 5,
        };
        let copilot = RouteLiterals {
            hosts: vec![(
                COPILOT_CLI_FILE.into(),
                "api.individual.githubcopilot.com".into(),
            )],
            models: vec![(COPILOT_CLI_FILE.into(), account.clone())],
            ..Default::default()
        };
        assert_eq!(copilot_account(&temp.0), None);
        set_route_literals_locked(&temp.0, "copilot", &copilot).unwrap();
        assert_eq!(copilot_account(&temp.0), Some(account.clone()));
        assert!(route_literals_current(&temp.0, "copilot", &copilot).unwrap());
        assert!(!route_literals_current(&temp.0, "copilot", &RouteLiterals::default()).unwrap());
        assert!(
            set_route_literals_locked(
                &temp.0,
                "pi",
                &RouteLiterals {
                    models: vec![(COPILOT_CLI_FILE.into(), account.clone())],
                    ..Default::default()
                }
            )
            .is_err(),
            "pi can never set copilot's models"
        );
        let mut bad = account.clone();
        bad.models[0].id = "gpt 4.1".into();
        assert!(set_route_literals_locked(
            &temp.0,
            "copilot",
            &RouteLiterals {
                models: vec![(COPILOT_CLI_FILE.into(), bad)],
                ..Default::default()
            }
        )
        .is_err());
        set_route_literals_locked(&temp.0, "copilot", &RouteLiterals::default()).unwrap();
        assert_eq!(copilot_account(&temp.0), None);
        // One agent can never set another's route literal, nor an arbitrary host.
        let foreign = RouteLiterals {
            accounts: vec![("openai.token".into(), "acct-FAKE".into())],
            hosts: Vec::new(),
            models: Vec::new(),
        };
        assert!(set_route_literals_locked(&temp.0, "pi", &foreign).is_err());
        for bad in [
            "evil.example.com",
            "api.githubcopilot.com.evil.com",
            "api..githubcopilot.com",
            "api.EVIL.githubcopilot.com",
            "api.a.b.githubcopilot.com",
        ] {
            assert!(validate_copilot_host(bad).is_err(), "{bad}");
        }
        for good in ["api.githubcopilot.com", "api.individual.githubcopilot.com"] {
            assert!(validate_copilot_host(good).is_ok(), "{good}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn sign_in_rerender_excludes_pending_revocations() {
        let temp = TempDir::new();
        let revoked = UnitKey::new("FAKE-run", "FAKE-unit", "codex");
        configure_gateway(
            &temp.0,
            &GatewayConfig {
                units: vec![revoked.clone()],
                ..Default::default()
            },
        )
        .unwrap();
        register_unit(&temp.0, revoked.clone()).unwrap();
        mark_revoking(&temp.0, [revoked.key.clone()]).unwrap();
        let io = crate::seat_login::io_tests::MemIo::default();
        crate::seat_login::BrokerIo::route_sign_in(
            &io,
            &temp.0,
            "codex",
            &RouteLiterals::default(),
        )
        .unwrap();
        assert!(load_config(&temp.0).unwrap().units.is_empty());
        assert!(!fs::read_to_string(temp.0.join("config/config.json"))
            .unwrap()
            .contains(&revoked.key));
    }

    #[test]
    fn config_lock_account_child() {
        let Some(dir) = std::env::var_os("WICKED_C4_CONFIG_LOCK_TEST") else {
            return;
        };
        let dir = PathBuf::from(dir);
        fs::write(dir.join("child-started"), "").unwrap();
        set_chatgpt_account(&dir, Some("FAKE-new-account")).unwrap();
        fs::write(dir.join("child-finished"), "").unwrap();
    }

    #[test]
    fn account_update_reads_fresh_units_after_a_separate_process_revokes_a_key() {
        let temp = TempDir::new();
        configure_gateway(&temp.0, &plain_config()).unwrap();
        let key = unit("FAKE-revoked");
        register_unit(&temp.0, key.clone()).unwrap();
        let lock = fs::OpenOptions::new()
            .write(true)
            .open(temp.0.join("config/.lock"))
            .unwrap();
        lock.lock().unwrap();
        // spawn-audit: test-only — re-runs this test binary as a fake owner process; never a production spawn.
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "seat_gateway::tests::config_lock_account_child",
                "--nocapture",
            ])
            .env("WICKED_C4_CONFIG_LOCK_TEST", &temp.0)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // (core#1194) Wait on the child, not a clock: re-running this test binary took more than
        // 10 s to start in a nested floor at host load 40. The guard only stops a child that
        // ended without starting from hanging the test.
        let start = Instant::now();
        while !temp.0.join("child-started").exists()
            && start.elapsed() < crate::test_env::PATIENT
            && child.try_wait().ok().flatten().is_none()
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        let started = temp.0.join("child-started").exists();
        let blocked = !temp.0.join("child-finished").exists();
        // Simulate the daemon's revoke while holding the actual advisory lock.
        let mut config = load_config(&temp.0).unwrap();
        config.units.clear();
        persist_units(&temp.0, &config).unwrap();
        // Unlock, not only close: a child another test thread forked meanwhile shares the
        // description until its exec and would keep the lock (ConfigTransaction does the same).
        lock.unlock().unwrap();
        drop(lock);
        let status = child.wait().unwrap();
        assert!(started && blocked && status.success());
        let fresh = load_config(&temp.0).unwrap();
        assert!(
            fresh.units.is_empty(),
            "the child must not restore its old snapshot"
        );
        assert_eq!(
            fresh
                .chatgpt_accounts
                .get("openai.token")
                .map(String::as_str),
            Some("FAKE-new-account")
        );
        assert!(!fs::read_to_string(temp.0.join("config/config.json"))
            .unwrap()
            .contains(&key.key));
    }

    /// codex b4-r2 #1: with no gateway serving, the pending revocations clear without a
    /// confirmation only when no gateway can start on its own (scaled to zero).
    #[test]
    fn a_sign_out_with_no_gateway_serving_keeps_revocations_pending_unless_fenced() {
        let temp = TempDir::new();
        configure_gateway(&temp.0, &plain_config()).unwrap();
        for fenced in [false, true] {
            {
                let _t = config_transaction(&temp.0).unwrap();
                mark_revoking(&temp.0, ["FAKE-old".to_string()]).unwrap();
            }
            let mut published = 0;
            confirm_sign_out_with(
                &temp.0,
                "claude",
                Some(false),
                fenced,
                || {
                    published += 1;
                    Ok(())
                },
                |_, _| panic!("nothing serves to confirm"),
            )
            .unwrap();
            assert_eq!(published, 1);
            assert_eq!(
                load_revoking(&temp.0).unwrap().is_empty(),
                fenced,
                "fenced={fenced}"
            );
        }
    }

    #[test]
    fn sign_out_generation_requires_both_apply_and_cleanup_acknowledgements() {
        let temp = TempDir::new();
        configure_gateway(&temp.0, &plain_config()).unwrap();
        let live = unit("FAKE-live");
        register_unit(&temp.0, live.clone()).unwrap();
        let _transaction = config_transaction(&temp.0).unwrap();
        let events = std::cell::RefCell::new(Vec::new());
        confirm_generation(
            &temp.0,
            || {
                events.borrow_mut().push("publish");
                Ok(())
            },
            |key, accepted| {
                let rendered = fs::read_to_string(temp.0.join("config/config.json")).unwrap();
                assert_eq!(rendered.contains(key), accepted);
                events
                    .borrow_mut()
                    .push(if accepted { "accept" } else { "refuse" });
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(*events.borrow(), ["publish", "accept", "publish", "refuse"]);
        assert_eq!(load_config(&temp.0).unwrap().units, vec![live]);
        assert!(confirm_generation(
            &temp.0,
            || Ok(()),
            |_, accepted| {
                if accepted {
                    Err("injected unapplied generation".into())
                } else {
                    Ok(())
                }
            }
        )
        .is_err());
    }

    fn unit(id: &str) -> UnitKey {
        UnitKey::new("run-a", id, "claude")
    }

    fn plain_config() -> GatewayConfig {
        GatewayConfig {
            units: vec![UnitKey {
                key: "wk-unit-PLACEHOLDER-1".into(),
                bearer: "wk-unit-PLACEHOLDER-1".into(),
                run: "run-a".into(),
                unit: "1".into(),
                seat: "claude".into(),
            }],
            providers: vec![ModelRoute {
                port: 4000,
                provider: Provider::Anthropic,
                upstream_host: "gw1-stub:8080".into(),
                tls: false,
                credential_file: PathBuf::from("/broker/anthropic.key"),
                kind: Some(CredentialKind::ClaudeApiKey),
                unit_header: None,
            }],
            egress_hosts: vec!["registry.npmjs.org".into()],
            hook_upstream: None,
            mcp_upstream: None,
            chatgpt_accounts: Default::default(),
            copilot_hosts: Default::default(),
            copilot_models: Default::default(),
            legacy_chatgpt_account: None,
            local_routes: Vec::new(),
            local_default: None,
            local_cli_defaults: Default::default(),
            local_status: Vec::new(),
        }
    }

    /// Codex gw-r1 (P2): the MCP listener exists only with a reachable broker, and passes exactly
    /// crew's two unit-token routes (never a prefix: the operator's broker routes stay unreachable).
    #[test]
    fn the_mcp_route_passes_exactly_four_unit_token_matches() {
        assert!(!render(&plain_config())["binds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["port"] == 8700));
        let cfg = GatewayConfig {
            mcp_upstream: Some("host.lima.internal:7701".into()),
            ..plain_config()
        };
        let r = render(&cfg);
        let bind = r["binds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["port"] == 8700)
            .expect("the MCP bind");
        let route = &bind["listeners"][0]["routes"][0];
        assert_eq!(
            route["matches"],
            json!([
                {"path": {"exact": "/api/v1/mcp/call"}, "method": "POST"},
                {"path": {"exact": "/api/v1/mcp/tools"}, "method": "POST"},
                {"path": {"exact": "/api/v1/mcp/ask"}, "method": "POST"},
                {"path": {"exact": "/api/v1/mcp/ask"}, "method": "GET"}
            ])
        );
        assert_eq!(route["backends"][0]["host"], "host.lima.internal:7701");
        assert_eq!(crew_port("http://127.0.0.1:7701"), Some(7701));
        assert_eq!(crew_port("http://localhost:61771/"), Some(61771));
        assert_eq!(crew_port("http://example.com:80"), None);
        assert_eq!(crew_port("https://127.0.0.1:7701"), None);
    }

    /// Codex gw-r1 (P2): the readiness listener answers from the gateway itself for exactly the
    /// served keys, and is not a seat port.
    #[test]
    fn the_readiness_listener_holds_the_served_keys_and_is_not_a_seat_port() {
        let r = render(&plain_config());
        let bind = r["binds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["port"] == READY_PORT)
            .expect("the readiness bind");
        let policies = &bind["listeners"][0]["routes"][0]["policies"];
        assert_eq!(policies["apiKey"]["mode"], "strict");
        assert_eq!(
            policies["apiKey"]["keys"],
            r["binds"][0]["listeners"][0]["routes"][0]["policies"]["apiKey"]["keys"]
        );
        assert_eq!(policies["directResponse"]["status"], 200);
        assert!(!bind["listeners"][0]["routes"][0]
            .as_object()
            .unwrap()
            .contains_key("backends"));
        assert!(!crate::container_floor::GATEWAY_PORTS.contains(&READY_PORT));
    }

    #[test]
    fn the_hook_route_renders_only_when_the_relay_is_reachable() {
        let none = render(&plain_config());
        assert!(!none["binds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["port"] == crate::hook_relay::HOOK_PORT));
        let cfg = GatewayConfig {
            hook_upstream: Some("host.lima.internal:51234".into()),
            ..plain_config()
        };
        let r = render(&cfg);
        let hook = r["binds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["port"] == crate::hook_relay::HOOK_PORT)
            .expect("the hook bind");
        let route = &hook["listeners"][0]["routes"][0];
        assert_eq!(route["matches"][0]["path"]["pathPrefix"], "/hook/");
        assert_eq!(route["backends"][0]["host"], "host.lima.internal:51234");
    }

    fn json_file(path: &Path) -> Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn anthropic_render_matches_the_proven_fixture() {
        // serde_yaml already belongs to the root crate; it is only used here to read the
        // checked-in proof. The production model, renderer and persistence are all JSON.
        let fixture: Value = serde_yaml::from_str(PROVEN).unwrap();
        let rendered = render(&plain_config());
        assert_eq!(rendered["config"], fixture["config"]);
        let mut expected_log = fixture["frontendPolicies"].clone();
        expected_log["accessLog"]["add"]["wicked_seat"] = json!("default(apiKey.seat, \"none\")");
        expected_log["accessLog"]["add"]["wicked_local"] = json!("default(apiKey.local, \"none\")");
        assert_eq!(rendered["frontendPolicies"], expected_log);
        let mut expected_bind = fixture["binds"][0].clone();
        expected_bind["listeners"][0]["routes"][0]["policies"]["apiKey"]["keys"][0]["metadata"]
            ["seat"] = json!("claude");
        // Whole-bind equality pins the exact apiKey location/metadata, backendAuth file,
        // native messages/count_tokens/passthrough routes, provider and plain hostOverride.
        assert_eq!(rendered["binds"][0], expected_bind);
    }

    #[test]
    fn every_credential_kind_has_the_correct_strict_api_key_location() {
        let config = GatewayConfig {
            units: vec![unit("test-unit")],
            ..Default::default()
        };
        let rendered = render(&config);
        for (index, route) in config.providers.iter().enumerate() {
            let auth = &rendered["binds"][index]["listeners"][0]["routes"][0]["policies"]["apiKey"];
            let location = if let Some(header) = route.unit_header.as_deref() {
                json!({"header": {"name": header}})
            } else if route.credential_kind() == CredentialKind::ClaudeApiKey {
                json!({"header": {"name": "x-api-key"}})
            } else if route.credential_kind() == CredentialKind::GeminiApiKey {
                json!({"header": {"name": GEMINI_KEY_HEADER}})
            } else {
                json!({"header": {"name": "authorization", "prefix": "Bearer "}})
            };
            assert_eq!(auth["location"], location);
            assert_eq!(auth["mode"], "strict");
            // The unit is claude's: only claude's routes admit it.
            if route.owner() == Some("claude") {
                assert_eq!(auth["keys"][0]["key"], config.units[0].key);
            } else {
                assert_eq!(auth["keys"], json!([]), "{}", route.port);
            }
        }
    }

    /// core#1024: claude's own OAuth route passes the seat's Authorization (the operator's own
    /// `claude setup-token` token) through unchanged: no broker credential is injected, the unit
    /// is read from `x-wicked-unit` and stripped with any `x-api-key`, and the route is still a
    /// plain host backend at Anthropic (the gateway stays the only egress). An older config
    /// whose route names no unit header renders the same. pi's Anthropic route keeps the
    /// spike's broker injection.
    #[test]
    fn claudes_oauth_route_passes_the_client_auth_through_and_pis_keeps_the_broker() {
        let fixture: Value = serde_yaml::from_str(include_str!(
            "../tests/fixtures/broker/spike-broker-config.yaml"
        ))
        .unwrap();
        let mut config = GatewayConfig {
            units: vec![UnitKey::new("r", "r#1", "claude")],
            ..Default::default()
        };
        for older in [false, true] {
            if older {
                for r in &mut config.providers {
                    if r.port == 4005 {
                        r.unit_header = None;
                    }
                }
            }
            let rendered = render(&config);
            let route = &bind(&rendered, 4005)["listeners"][0]["routes"][0];
            let policies = &route["policies"];
            assert!(policies.get("backendAuth").is_none(), "{policies}");
            assert_eq!(
                policies["apiKey"]["location"],
                json!({"header": {"name": UNIT_HEADER}})
            );
            assert_eq!(policies["apiKey"]["keys"][0]["key"], config.units[0].key);
            assert_eq!(
                policies["requestHeaderModifier"],
                json!({"remove": [UNIT_HEADER, "x-api-key"]})
            );
            assert_eq!(
                route["backends"],
                json!([{"host": "api.anthropic.com:443"}])
            );
            let pi = &bind(&rendered, 4006)["listeners"][0]["routes"][0]["policies"];
            let spike = &fixture["binds"][1]["listeners"][0]["routes"][0]["policies"];
            assert!(pi["backendAuth"]["key"]["value"]["file"].is_string());
            assert_eq!(
                spike["requestHeaderModifier"]["remove"],
                json!(["x-api-key"])
            );
            assert_eq!(
                pi["requestHeaderModifier"]["remove"],
                json!([UNIT_HEADER, "x-api-key"])
            );
        }
    }

    #[test]
    fn chatgpt_route_injects_the_broker_token_and_the_signed_in_account_literal() {
        let mut config = GatewayConfig::default();
        let index = config
            .providers
            .iter()
            .position(|r| r.provider == Provider::ChatGpt)
            .unwrap();
        // Signed out: no account header reaches the upstream (the seat's own is removed).
        let rendered = render(&config);
        let route = &rendered["binds"][index]["listeners"][0]["routes"][0];
        assert_eq!(
            route["policies"]["backendAuth"],
            json!({"key": {"value": {"file": "/broker/openai.token"}}})
        );
        assert_eq!(
            route["policies"]["requestHeaderModifier"],
            json!({"remove": ["chatgpt-account-id"]})
        );
        assert_eq!(route["backends"], json!([{"host": "chatgpt.com:443"}]));
        assert_eq!(route["policies"]["backendTLS"], json!({}));
        assert_eq!(
            route["policies"]["ai"]["routes"],
            json!({"*": "passthrough"})
        );
        // Signed in: the spike's proven form (linux/broker/config.yaml, port 4002).
        config
            .chatgpt_accounts
            .insert("openai.token".into(), "acct-FAKE-0001".into());
        let rendered = render(&config);
        let route = &rendered["binds"][index]["listeners"][0]["routes"][0];
        assert_eq!(
            route["policies"]["requestHeaderModifier"],
            json!({"set": {"chatgpt-account-id": "acct-FAKE-0001"}})
        );
        assert!(!rendered.to_string().contains("acct-PLACEHOLDER"));
    }

    #[test]
    fn the_chatgpt_account_is_set_and_cleared_and_only_a_plain_identifier_is_accepted() {
        let temp = TempDir::new();
        set_chatgpt_account(&temp.0, Some("acct-FAKE_1.x")).unwrap();
        assert_eq!(
            load_config(&temp.0)
                .unwrap()
                .chatgpt_accounts
                .get("openai.token")
                .map(String::as_str),
            Some("acct-FAKE_1.x")
        );
        for bad in ["", "a b", "a\r\nx-evil: 1", "a\"b", &"x".repeat(129)] {
            assert!(set_chatgpt_account(&temp.0, Some(bad)).is_err(), "{bad:?}");
        }
        set_chatgpt_account(&temp.0, None).unwrap();
        assert!(load_config(&temp.0).unwrap().chatgpt_accounts.is_empty());
    }

    /// (core#1823) A container claude never fetches or applies its organization's server-managed
    /// settings (`remote-settings.json`), so an `allowManagedHooksOnly` there cannot silence the
    /// `--settings` gate hook mid-unit. Claude Code 2.1.296 counts a session as eligible for that
    /// fetch only on a first-party base URL; the gateway's URL is not one, and the engine pins
    /// `_CLAUDE_CODE_ASSUME_FIRST_PARTY_BASE_URL=0` so neither that variable nor a server-delivered
    /// "assume first party" document can make the gateway count as one. Probed live in the seat
    /// image (lane b7-k8s, 2026-11-25): with the gateway URL the fetch is skipped and a planted
    /// `remote-settings.json` is ignored (the gate hook fires); without it, or with the variable
    /// at 1, the same file silences the hook.
    #[test]
    fn core_1823_a_claude_seat_never_counts_as_first_party_for_server_managed_settings() {
        use crate::seat_credentials::SeatSignIn;
        for kind in [CredentialKind::ClaudeOauth, CredentialKind::ClaudeApiKey] {
            let env =
                seat_env_for_sign_in("claude", &SeatSignIn::from(kind), "wk-test-PLACEHOLDER");
            let get = |name: &str| env.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
            let base = get("ANTHROPIC_BASE_URL").expect("a claude seat is routed to the gateway");
            assert!(
                !base.contains("api.anthropic.com"),
                "{kind:?}: the base URL must not be first party: {base}"
            );
            assert_eq!(
                get("_CLAUDE_CODE_ASSUME_FIRST_PARTY_BASE_URL"),
                Some("0"),
                "{kind:?}: {env:?}"
            );
        }
        // Only claude reads it: no other seat is handed it.
        for (cli, kind) in [
            ("codex", CredentialKind::CodexApiKey),
            ("codex", CredentialKind::CodexChatgpt),
            ("pi", CredentialKind::ProviderKey),
            ("opencode", CredentialKind::ProviderKey),
        ] {
            let env = seat_env_for_sign_in(cli, &SeatSignIn::from(kind), "wk-test-PLACEHOLDER");
            assert!(
                !env.iter().any(|(k, _)| k == CLAUDE_ASSUME_FIRST_PARTY_ENV),
                "{cli} {kind:?}: {env:?}"
            );
        }
    }

    #[test]
    fn each_cli_env_and_file_url_selects_its_matching_listener() {
        let config = GatewayConfig::default();
        for (cli, kind, port, base, suffix) in [
            (
                "claude",
                CredentialKind::ClaudeApiKey,
                4000,
                "ANTHROPIC_BASE_URL",
                "",
            ),
            (
                "codex",
                CredentialKind::CodexApiKey,
                4001,
                "OPENAI_BASE_URL",
                "/v1",
            ),
            (
                "codex",
                CredentialKind::CodexChatgpt,
                4002,
                "OPENAI_BASE_URL",
                "/backend-api/codex",
            ),
            (
                "pi",
                CredentialKind::ProviderKey,
                4003,
                "OPENAI_BASE_URL",
                "/v1",
            ),
            (
                "opencode",
                CredentialKind::ProviderKey,
                4004,
                "OPENAI_BASE_URL",
                "/v1",
            ),
            (
                "claude",
                CredentialKind::ClaudeOauth,
                4005,
                "ANTHROPIC_BASE_URL",
                "",
            ),
        ] {
            let origin = credential_gateway_url(cli, kind);
            assert_eq!(origin, format!("http://agw:{port}"));
            assert!(config
                .providers
                .iter()
                .any(|r| r.port == port && r.kind == Some(kind)));
            let env = seat_env_for(cli, kind, "wk-test-PLACEHOLDER");
            let url = format!("{origin}{suffix}");
            if kind == CredentialKind::CodexChatgpt {
                // core#989: the route is codex's own provider, never the built-in one's base URL.
                assert!(!env.iter().any(|(k, _)| k == base), "{env:?}");
                let args = seat_args_for(cli, Some(kind)).join(" ");
                assert!(args.contains(&format!("base_url=\"{url}\"")), "{args}");
            } else {
                assert!(env.iter().any(|(k, v)| k == base && *v == url));
                assert!(seat_route_args(cli, Some(kind)).is_empty());
            }
            assert!(env
                .iter()
                .any(|(k, v)| k == "HTTPS_PROXY" && v == "http://agw:3000"));
        }
    }

    /// core#989 (red on main): a codex seat signed in with ChatGPT selects a CUSTOM model
    /// provider at the ChatGPT route, never the built-in OpenAI provider at a
    /// `…/backend-api/codex` base (which makes codex >= 0.162 run workspace routing discovery
    /// straight at chatgpt.com, refused at the gateway, and fatal). It sends the placeholder
    /// ChatGPT auth (`requires_openai_auth`), and no other seat gets an argument.
    #[test]
    fn a_chatgpt_codex_seat_uses_its_own_provider_at_the_route() {
        let args = seat_args_for("codex", Some(CredentialKind::CodexChatgpt));
        // A fresh provider id per execution, so no table in the seat's config layers merges in.
        let id = args[1]
            .strip_prefix("model_provider=\"")
            .and_then(|r| r.strip_suffix('"'))
            .expect("the provider selection")
            .to_string();
        let suffix = id
            .strip_prefix(&format!("{CODEX_GATEWAY_PROVIDER}-"))
            .expect("the provider id prefix");
        assert!(
            suffix.len() == 12 && suffix.chars().all(|c| c.is_ascii_hexdigit()),
            "{id}"
        );
        let again = seat_args_for("codex", Some(CredentialKind::CodexChatgpt));
        assert_ne!(args[1], again[1], "a fresh id per execution");
        assert_eq!(
            args[..4],
            vec![
                "-c".to_string(),
                format!("model_provider=\"{id}\""),
                "-c".into(),
                format!(
                    "model_providers.{id}={{name=\"wicked gateway\",\
                     base_url=\"http://agw:4002/backend-api/codex\",wire_api=\"responses\",\
                     requires_openai_auth=true}}"
                ),
            ]
        );
        // Each override is valid TOML as codex parses it (`key=value`, the value a TOML value).
        for pair in args.iter().skip(1).step_by(2) {
            let (k, v) = pair.split_once('=').unwrap();
            let doc: toml::Table = toml::from_str(&format!("x = {v}")).expect(pair);
            assert!(!k.is_empty() && doc.contains_key("x"), "{pair}");
        }
        let provider: toml::Table =
            toml::from_str(&format!("x = {}", args[3].split_once('=').unwrap().1)).unwrap();
        let p = provider["x"].as_table().unwrap();
        assert_eq!(p["requires_openai_auth"].as_bool(), Some(true));
        assert_ne!(
            p["name"].as_str(),
            Some("OpenAI"),
            "the built-in provider's name turns workspace routing back on"
        );
        let env = seat_env_for("codex", CredentialKind::CodexChatgpt, "wk-test-PLACEHOLDER");
        assert!(
            !env.iter()
                .any(|(k, _)| k == "OPENAI_BASE_URL" || k == "OPENAI_API_KEY"),
            "{env:?}"
        );
        for (cli, kind) in [
            ("codex", Some(CredentialKind::CodexApiKey)),
            ("claude", Some(CredentialKind::ClaudeOauth)),
            ("pi", Some(CredentialKind::CodexChatgpt)),
            ("codex", None),
        ] {
            assert!(seat_route_args(cli, kind).is_empty(), "{cli} {kind:?}");
        }
    }

    /// core#1478: every codex container seat switches off codex's calls that are not model
    /// turns with codex's own config keys (each a valid `-c key=value` codex parses as TOML), so
    /// none of them is a refused CONNECT to chatgpt.com / ab.chatgpt.com at the gateway. No
    /// other seat gets them.
    #[test]
    fn codex_seats_switch_off_their_non_model_calls_1478() {
        let off: Vec<String> = CODEX_NON_MODEL_OFF
            .iter()
            .flat_map(|v| ["-c".to_string(), v.to_string()])
            .collect();
        for kind in [
            Some(CredentialKind::CodexChatgpt),
            Some(CredentialKind::CodexApiKey),
            None,
        ] {
            let args = seat_args_for("codex", kind);
            assert!(args.ends_with(&off), "{kind:?}: {args:?}");
        }
        let mut doc = toml::Table::new();
        for pair in CODEX_NON_MODEL_OFF {
            let (key, value) = pair.split_once('=').unwrap();
            let parsed: toml::Table = toml::from_str(&format!("x = {value}")).expect(pair);
            let mut at = &mut doc;
            let parts: Vec<&str> = key.split('.').collect();
            for part in &parts[..parts.len() - 1] {
                at = at
                    .entry(part.to_string())
                    .or_insert_with(|| toml::Value::Table(toml::Table::new()))
                    .as_table_mut()
                    .unwrap();
            }
            at.insert(parts[parts.len() - 1].to_string(), parsed["x"].clone());
        }
        assert_eq!(doc["analytics"]["enabled"].as_bool(), Some(false));
        assert_eq!(doc["otel"]["metrics_exporter"].as_str(), Some("none"));
        assert_eq!(doc["features"]["apps"].as_bool(), Some(false));
        assert_eq!(doc["features"]["plugins"].as_bool(), Some(false));
        // The ChatGPT backend base is a closed port on the seat's own loopback: never a
        // gateway route (which would carry the broker's credential) and never chatgpt.com.
        let base = doc["chatgpt_base_url"].as_str().unwrap();
        assert!(base.starts_with("http://127.0.0.1:9/"), "{base}");
        for cli in ["claude", "pi", "opencode", "copilot", "agy"] {
            assert!(seat_args_for(cli, None).is_empty(), "{cli}");
        }
    }

    /// core#997: a codex seat signed in with ChatGPT refreshes at the gate-hook
    /// relay (codex's own token-endpoint override), never at auth.openai.com, and the gateway
    /// routes exactly that request to the relay. No other seat is pointed there.
    #[test]
    fn a_chatgpt_codex_seat_refreshes_at_the_relay_not_upstream_997() {
        let env = seat_env_for("codex", CredentialKind::CodexChatgpt, "wk-test-PLACEHOLDER");
        assert!(
            env.iter()
                .any(|(k, v)| k == "CODEX_REFRESH_TOKEN_URL_OVERRIDE"
                    && v == "http://agw:8711/codex/refresh"),
            "{env:?}"
        );
        for (cli, kind) in [
            ("codex", CredentialKind::CodexApiKey),
            ("claude", CredentialKind::ClaudeOauth),
            ("pi", CredentialKind::ProviderKey),
        ] {
            let env = seat_env_for(cli, kind, "wk-test-PLACEHOLDER");
            assert!(
                !env.iter().any(|(k, _)| k == CODEX_REFRESH_URL_ENV),
                "{cli} {kind:?}"
            );
        }
        let config = GatewayConfig {
            hook_upstream: Some("host.lima.internal:51234".into()),
            ..GatewayConfig::default()
        };
        let rendered = render(&config);
        let hook = rendered["binds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["port"] == crate::hook_relay::HOOK_PORT)
            .unwrap();
        let route = &hook["listeners"][0]["routes"][0];
        assert!(
            route["matches"]
                .as_array()
                .unwrap()
                .contains(&json!({"path": {"exact": "/codex/refresh"}, "method": "POST"})),
            "{route}"
        );
        assert_eq!(
            route["backends"],
            json!([{"host": "host.lima.internal:51234"}])
        );
    }

    /// #1439: adopting a pre-subscription persisted config fills the new listeners without
    /// sending them to a different upstream or overwriting an existing listener's override.
    #[test]
    fn reconcile_routes_adopts_an_older_persisted_config_without_losing_overrides() {
        let temp = TempDir::new();
        let defaults = GatewayConfig::default();
        let mut old = defaults.clone();
        old.providers.retain(|r| (4000..=4002).contains(&r.port));
        for route in &mut old.providers {
            route.upstream_host = format!("legacy-{:?}.example:8443", route.provider);
            route.tls = route.provider != Provider::OpenAI;
        }
        // Two existing routes of the same provider may have distinct overrides. Neither is
        // replaced, and newly added listeners inherit from the first persisted provider route.
        let mut distinct = defaults
            .providers
            .iter()
            .find(|r| r.port == 4001)
            .unwrap()
            .clone();
        distinct.port = 4990;
        distinct.upstream_host = "per-listener.example:8080".into();
        distinct.tls = true;
        old.providers.push(distinct);
        configure_gateway(&temp.0, &old).unwrap();
        let mut adopted = load_config(&temp.0).unwrap();
        assert_eq!(adopted.providers, old.providers);

        reconcile_routes(&mut adopted);
        for existing in &old.providers {
            assert_eq!(
                adopted.providers.iter().find(|r| r.port == existing.port),
                Some(existing)
            );
        }
        for default in &defaults.providers {
            let mut expected = default.clone();
            if let Some(existing) = old.providers.iter().find(|r| r.port == default.port) {
                expected = existing.clone();
            } else if let Some(provider) = old
                .providers
                .iter()
                .find(|r| r.provider == default.provider)
            {
                expected.upstream_host = provider.upstream_host.clone();
                expected.tls = provider.tls;
            }
            assert_eq!(
                adopted.providers.iter().find(|r| r.port == default.port),
                Some(&expected)
            );
        }
        let ports: std::collections::BTreeSet<_> =
            adopted.providers.iter().map(|r| r.port).collect();
        assert_eq!(
            ports.len(),
            adopted.providers.len(),
            "no listener is duplicated"
        );
        assert_eq!(
            ports.len(),
            defaults.providers.len() + 1,
            "all defaults plus the custom listener"
        );
        let once = adopted.clone();
        reconcile_routes(&mut adopted);
        assert_eq!(adopted, once, "adoption is idempotent");
    }

    #[test]
    fn older_route_configs_keep_the_proven_api_key_policy() {
        let mut legacy = serde_json::to_value(plain_config()).unwrap();
        let route = legacy["providers"][0].as_object_mut().unwrap();
        route.remove("kind");
        legacy["units"][0].as_object_mut().unwrap().remove("bearer");
        let config: GatewayConfig = serde_json::from_value(legacy).unwrap();
        assert_eq!(render(&config), render(&plain_config()));
    }

    #[test]
    fn openai_routes_and_every_units_metadata_are_rendered_per_bind() {
        let config = GatewayConfig {
            units: vec![unit("1"), unit("2")],
            ..GatewayConfig::default()
        };
        let rendered = render(&config);
        assert_eq!(rendered["binds"][1]["port"], 4001);
        let openai = &rendered["binds"][1]["listeners"][0]["routes"][0];
        assert_eq!(
            openai["policies"]["ai"]["routes"],
            json!({
                "/v1/chat/completions": "completions", "/v1/responses": "responses", "*": "passthrough"
            })
        );
        assert_eq!(
            openai["policies"]["backendAuth"],
            json!({"key": {"file": "/broker/openai.key"}})
        );
        assert_eq!(
            openai["backends"][0]["ai"]["provider"],
            json!({"openAI": {}})
        );
        assert_eq!(
            openai["policies"]["apiKey"]["location"],
            json!({"header": {"name": "authorization", "prefix": "Bearer "}})
        );
        for (route, bind) in config
            .providers
            .iter()
            .zip(&rendered["binds"].as_array().unwrap()[..config.providers.len()])
        {
            let auth = &bind["listeners"][0]["routes"][0]["policies"]["apiKey"];
            assert_eq!(auth["mode"], "strict");
            if route.owner() != Some("claude") {
                assert_eq!(auth["keys"], json!([]), "{}", route.port);
                continue;
            }
            assert_eq!(auth["keys"].as_array().unwrap().len(), 2);
            for (index, unit) in config.units.iter().enumerate() {
                assert_eq!(auth["keys"][index]["key"], unit.key);
                assert_eq!(
                    auth["keys"][index]["metadata"],
                    json!({
                        "name": format!("unit-{}", unit.unit), "unit": unit.unit,
                        "run": unit.run, "seat": unit.seat
                    })
                );
            }
        }
    }

    #[test]
    fn zero_units_stays_strict_and_empty_egress_has_no_route() {
        let config = GatewayConfig {
            egress_hosts: vec![],
            ..GatewayConfig::default()
        };
        let rendered = render(&config);
        for bind in &rendered["binds"].as_array().unwrap()[..config.providers.len()] {
            let auth = &bind["listeners"][0]["routes"][0]["policies"]["apiKey"];
            assert_eq!(auth["mode"], "strict");
            assert_eq!(auth["keys"], json!([]));
        }
        assert_eq!(rendered["tcpRoutes"], json!([]));
    }

    #[test]
    fn connect_render_matches_the_proven_allowlist_shape() {
        let rendered = render(&plain_config());
        assert_eq!(
            rendered["binds"][1],
            json!({"port": 3000, "tunnelProtocol": "connect", "listeners": []})
        );
        assert_eq!(
            rendered["gateways"],
            json!({"secure": {"port": 443, "listeners": [{
                "name": "public-egress", "hostname": "*", "protocol": "TLS"
            }]}})
        );
        assert_eq!(
            rendered["tcpRoutes"],
            json!([{
                "name": "egress-allowlist", "gateways": "secure/public-egress",
                "hostnames": ["registry.npmjs.org"], "backends": [{"dynamic": {}}]
            }])
        );
    }

    fn egress_routes_for(hosts: Vec<String>) -> Value {
        let config = GatewayConfig {
            egress_hosts: hosts,
            ..plain_config()
        };
        render(&config)["tcpRoutes"].clone()
    }

    /// Open egress (unset or `*`) renders one hostless route: agentgateway v1.6.0 matches
    /// `hostnames: ["*"]` against nothing, so the key must be absent, never `["*"]`.
    #[test]
    fn open_egress_renders_a_hostless_route_never_a_star_hostname() {
        let open = json!([{
            "name": "egress-allowlist", "gateways": "secure/public-egress",
            "backends": [{"dynamic": {}}]
        }]);
        for raw in ["*", " * ", "*,a.example", "a.example, *"] {
            let routes = egress_routes_for(parse_egress_hosts(raw));
            assert_eq!(routes, open, "value {raw:?}");
            assert!(routes[0].get("hostnames").is_none(), "value {raw:?}");
        }
        let routes = egress_routes_for(egress_hosts_from_value(None));
        assert_eq!(routes, open, "unset");
        assert!(!render(&GatewayConfig {
            egress_hosts: egress_hosts_from_value(None),
            ..plain_config()
        })
        .to_string()
        .contains(r#""hostnames":["*"]"#));
    }

    #[cfg(unix)]
    #[test]
    fn non_unicode_egress_env_fails_closed() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let _env = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        struct Restore(Option<OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                match &self.0 {
                    Some(value) => std::env::set_var(EGRESS_HOSTS_ENV, value),
                    None => std::env::remove_var(EGRESS_HOSTS_ENV),
                }
            }
        }
        let _restore = Restore(std::env::var_os(EGRESS_HOSTS_ENV));
        let invalid = OsString::from_vec(b"a.example,\xff".to_vec());
        std::env::set_var(EGRESS_HOSTS_ENV, &invalid);
        assert_eq!(std::env::var_os(EGRESS_HOSTS_ENV), Some(invalid));
        assert!(matches!(
            std::env::var(EGRESS_HOSTS_ENV),
            Err(std::env::VarError::NotUnicode(_))
        ));

        let routes = egress_routes_for(egress_hosts_from_env());
        assert!(
            routes
                .as_array()
                .unwrap()
                .iter()
                .all(|route| route.get("hostnames").is_some()),
            "invalid Unicode must never render a hostless route: {routes}"
        );
        assert_eq!(
            routes,
            json!([]),
            "invalid Unicode must disable CONNECT egress"
        );
    }

    #[test]
    fn ancillary_connect_docs_describe_restrictive_and_open_egress() {
        let source = include_str!("seat_gateway.rs");
        for (start, end) in [
            (
                "/// An agy seat on its Gemini API-key route:",
                "fn gemini_seat_env(",
            ),
            (
                "/// The CLI arguments a seat signed in with",
                "pub(crate) fn seat_args_for(",
            ),
        ] {
            let docs = source
                .split_once(start)
                .unwrap()
                .1
                .split_once(end)
                .unwrap()
                .0;
            assert!(
                docs.contains("restrictive egress list"),
                "{start}: qualify refusal"
            );
            assert!(
                docs.contains("unset or `*`"),
                "{start}: describe open default"
            );
            assert!(
                docs.contains("CONNECTs are allowed"),
                "{start}: describe allowed CONNECTs"
            );
        }
    }

    #[test]
    fn explicit_empty_or_none_egress_renders_no_route() {
        for raw in ["", "  ", "none", " None "] {
            assert!(parse_egress_hosts(raw).is_empty(), "value {raw:?}");
            assert_eq!(
                egress_routes_for(parse_egress_hosts(raw)),
                json!([]),
                "value {raw:?}"
            );
        }
    }

    #[test]
    fn a_named_egress_list_renders_exactly_those_hostnames() {
        let routes = egress_routes_for(parse_egress_hosts("a.example, b.example,,*.io"));
        assert_eq!(
            routes[0]["hostnames"],
            json!(["a.example", "b.example", "*.io"])
        );
        assert_eq!(routes.as_array().unwrap().len(), 1);
    }

    /// The CONNECT allowlist served is this daemon's `WICKED_SEAT_EGRESS_HOSTS`, not the list an
    /// earlier daemon persisted. A state directory first provisioned with no hosts kept `[]` in
    /// `gateway.json`, and a later daemon naming `index.crates.io,static.crates.io` still served
    /// no route: every seat's cargo fetch was refused (`route not found`, a TLS error in the seat).
    #[test]
    fn the_served_allowlist_is_the_daemons_egress_hosts_not_the_persisted_one() {
        let temp = TempDir::new();
        let stale = GatewayConfig {
            egress_hosts: vec![],
            ..plain_config()
        };
        configure_gateway(&temp.0, &stale).unwrap();
        let hosts = parse_egress_hosts(" index.crates.io, ,static.crates.io ");
        assert_eq!(hosts, ["index.crates.io", "static.crates.io"]);
        let config = provision_config(&temp.0, hosts.clone(), Vec::new(), None).unwrap();
        persist_units(&temp.0, &config).unwrap();
        let served = json_file(&temp.0.join("config/config.json"));
        assert_eq!(
            served["tcpRoutes"],
            json!([{
                "name": "egress-allowlist", "gateways": "secure/public-egress",
                "hostnames": ["index.crates.io", "static.crates.io"],
                "backends": [{"dynamic": {}}]
            }])
        );
        assert_eq!(
            served["gateways"],
            json!({"secure": {"port": 443, "listeners": [{
                "name": "public-egress", "hostname": "*", "protocol": "TLS"
            }]}})
        );
        assert!(served["binds"]
            .as_array()
            .unwrap()
            .contains(&json!({"port": 3000, "tunnelProtocol": "connect", "listeners": []})));
        assert_eq!(
            load_config(&temp.0).unwrap().egress_hosts,
            hosts,
            "gateway.json records the served list"
        );
        assert_eq!(
            load_config(&temp.0).unwrap().providers[0],
            stale.providers[0],
            "a persisted route override is kept"
        );
        // Only named hosts: one the daemon no longer names loses its route (none = no route).
        let config = provision_config(&temp.0, parse_egress_hosts(""), Vec::new(), None).unwrap();
        persist_units(&temp.0, &config).unwrap();
        assert_eq!(
            json_file(&temp.0.join("config/config.json"))["tcpRoutes"],
            json!([])
        );
        assert!(load_config(&temp.0).unwrap().egress_hosts.is_empty());
    }

    #[test]
    fn an_overridden_upstream_gets_backend_tls_and_the_default_endpoint_needs_none() {
        let mut config = plain_config();
        config.providers[0].tls = true;
        let r = render(&config);
        let route = &r["binds"][0]["listeners"][0]["routes"][0];
        assert_eq!(route["policies"]["backendTLS"], json!({}));
        assert!(route["backends"][0]["ai"]["hostOverride"].is_string());
        // The provider's own endpoint: no override, no explicit TLS (agentgateway defaults both).
        let d = render(&GatewayConfig::default());
        let route = &d["binds"][0]["listeners"][0]["routes"][0];
        assert!(route["backends"][0]["ai"].get("hostOverride").is_none());
        assert!(route["policies"].get("backendTLS").is_none());
        assert_eq!(
            route["backends"][0]["ai"]["provider"],
            json!({"anthropic": {}})
        );
    }

    #[test]
    fn unit_keys_are_unique_uuid_hex_and_debug_is_redacted() {
        let a = unit("1");
        let b = unit("1");
        assert_ne!(a.key, b.key);
        assert!(a.key.starts_with("wk-"));
        assert_eq!(a.key.len(), 35);
        assert!(a.key[3..].bytes().all(|c| c.is_ascii_hexdigit()));
        assert!(!format!("{a:?}").contains(&a.key));
        assert_eq!(
            (a.run.as_str(), a.unit.as_str(), a.seat.as_str()),
            ("run-a", "1", "claude")
        );
    }

    fn broker_key(dir: &Path) {
        fs::create_dir_all(dir.join("broker")).unwrap();
        fs::write(dir.join("broker/anthropic.key"), "test-only").unwrap();
    }

    /// Codex gw-r4 (P2): a revoked key stays recorded as pending (private, 0600) until the
    /// gateway is seen refusing it, so a failed publish, a crash or a failed quarantine cannot
    /// lose the one record that it must still be confirmed refused.
    #[test]
    fn a_revoked_key_stays_pending_until_the_gateway_refuses_it() {
        let _env = crate::test_env::ENV_LOCK
            .read()
            .unwrap_or_else(|p| p.into_inner());
        let temp = TempDir::new();
        broker_key(&temp.0);
        configure_gateway(&temp.0, &plain_config()).unwrap();
        let a = unit("1");
        register_unit(&temp.0, a.clone()).unwrap();
        assert!(load_revoking(&temp.0).unwrap().is_empty());
        deregister_unit(&temp.0, &a.key).unwrap();
        deregister_unit(&temp.0, &a.key).unwrap();
        assert_eq!(load_revoking(&temp.0).unwrap(), vec![a.key.clone()]);
        assert!(load_config(&temp.0).unwrap().units.is_empty());
        // Codex gw-r5 (P2): a crash between `units.json` and `config.json` leaves a rendered
        // config that still serves a pending key; the settle re-renders before publishing.
        let b = unit("2");
        register_unit(&temp.0, b.clone()).unwrap();
        mark_revoking(&temp.0, [b.key.clone()]).unwrap();
        atomic_json(&temp.0.join("config/units.json"), &Vec::<UnitKey>::new()).unwrap();
        let served = |dir: &Path| fs::read_to_string(dir.join("config/config.json")).unwrap();
        assert!(served(&temp.0).contains(&b.key), "the crash left it served");
        let pending = rerender_without_pending(&temp.0).unwrap();
        assert!(pending.contains(&b.key));
        assert!(!served(&temp.0).contains(&b.key));
        assert!(!served(&temp.0).contains(&a.key));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(revoking_path(&temp.0))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn registration_and_revocation_atomically_replace_config_and_preserve_routes() {
        // The process-wide hook route (set by the live test's probe) must not change mid-test.
        let _env = crate::test_env::ENV_LOCK
            .read()
            .unwrap_or_else(|p| p.into_inner());
        let temp = TempDir::new();
        broker_key(&temp.0);
        configure_gateway(&temp.0, &plain_config()).unwrap();
        let config_path = temp.0.join("config/config.json");
        let initial = json_file(&config_path);
        assert_eq!(
            initial["binds"][0]["listeners"][0]["routes"][0]["policies"]["apiKey"]["keys"],
            json!([])
        );
        let a = unit("1");
        let b = unit("2");
        #[cfg(unix)]
        let mut old_handle = fs::File::open(&config_path).unwrap();
        register_unit(&temp.0, a.clone()).unwrap();
        #[cfg(unix)]
        {
            use std::io::Read;
            let mut old_bytes = String::new();
            old_handle.read_to_string(&mut old_bytes).unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&old_bytes).unwrap(),
                initial,
                "an open handle still sees the complete previous inode"
            );
            use std::os::unix::fs::MetadataExt;
            assert_ne!(
                old_handle.metadata().unwrap().ino(),
                fs::metadata(&config_path).unwrap().ino()
            );
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&config_path).unwrap().permissions().mode() & 0o777,
                0o644
            );
            assert_eq!(
                fs::metadata(temp.0.join("config/units.json"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        register_unit(&temp.0, b.clone()).unwrap();
        register_unit(&temp.0, b.clone()).unwrap();
        let persisted: Vec<UnitKey> = read_json(&temp.0.join("config/units.json"))
            .unwrap()
            .unwrap();
        assert_eq!(
            persisted,
            vec![a.clone(), b.clone()],
            "registration is idempotent by key"
        );
        let mut changed_routes = plain_config();
        changed_routes.egress_hosts.push("example.com".into());
        configure_gateway(&temp.0, &changed_routes).unwrap();
        assert_eq!(
            load_config(&temp.0).unwrap().units,
            persisted,
            "provisioning preserves live keys"
        );
        deregister_unit(&temp.0, &a.key).unwrap();
        deregister_unit(&temp.0, &a.key).unwrap();
        let config = load_config(&temp.0).unwrap();
        assert_eq!(config.units, vec![b.clone()]);
        assert_eq!(config.providers, changed_routes.providers);
        assert_eq!(config.egress_hosts, changed_routes.egress_hosts);
        assert_eq!(json_file(&config_path), render(&effective(&config)));
        deregister_unit(&temp.0, &b.key).unwrap();
        assert!(load_config(&temp.0).unwrap().units.is_empty());
        assert_eq!(
            json_file(&config_path),
            initial_with_hosts(initial, &changed_routes.egress_hosts)
        );
        assert!(fs::read_dir(temp.0.join("config")).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        }));
    }

    fn initial_with_hosts(mut initial: Value, hosts: &[String]) -> Value {
        initial["tcpRoutes"][0]["hostnames"] = json!(hosts);
        initial
    }

    #[test]
    fn concurrent_registration_does_not_lose_keys() {
        // The process-wide hook route (set by the live test's probe) must not change mid-test.
        let _env = crate::test_env::ENV_LOCK
            .read()
            .unwrap_or_else(|p| p.into_inner());
        let temp = TempDir::new();
        broker_key(&temp.0);
        configure_gateway(&temp.0, &plain_config()).unwrap();
        let keys: Vec<UnitKey> = (0..8).map(|n| unit(&n.to_string())).collect();
        let handles: Vec<_> = keys
            .iter()
            .cloned()
            .map(|key| {
                let dir = temp.0.clone();
                std::thread::spawn(move || register_unit(&dir, key).unwrap())
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        let config = load_config(&temp.0).unwrap();
        assert_eq!(config.units.len(), keys.len());
        assert!(keys.iter().all(|key| config.units.contains(key)));
        assert_eq!(
            json_file(&temp.0.join("config/config.json")),
            render(&effective(&config))
        );
    }

    #[test]
    fn malformed_unit_state_is_refused_without_overwriting_served_config() {
        let temp = TempDir::new();
        configure_gateway(&temp.0, &plain_config()).unwrap();
        let config_path = temp.0.join("config/config.json");
        let original = fs::read(&config_path).unwrap();
        fs::write(temp.0.join("config/units.json"), "[broken").unwrap();
        assert!(register_unit(&temp.0, unit("1")).is_err());
        assert!(deregister_unit(&temp.0, "absent").is_err());
        assert_eq!(fs::read(config_path).unwrap(), original);
    }

    #[test]
    fn seat_env_uses_native_model_urls_and_the_connect_proxy() {
        for (provider, base, api_key, url) in [
            (
                Provider::Anthropic,
                "ANTHROPIC_BASE_URL",
                "ANTHROPIC_API_KEY",
                "http://agw:4000",
            ),
            (
                Provider::OpenAI,
                "OPENAI_BASE_URL",
                "OPENAI_API_KEY",
                "http://agw:4001/v1",
            ),
        ] {
            let env = seat_env(provider, "placeholder");
            assert_eq!(
                env,
                vec![
                    (base.into(), url.into()),
                    (api_key.into(), "placeholder".into()),
                    ("HTTPS_PROXY".into(), "http://agw:3000".into()),
                    ("HTTP_PROXY".into(), "http://agw:3000".into()),
                    ("NO_PROXY".into(), "agw,localhost,127.0.0.1,::1".into()),
                ]
            );
        }
    }

    #[test]
    fn gateway_names_are_stable_sha256_prefixes_and_distinct_by_state_directory() {
        assert_eq!(gateway_name(Path::new("")), "wicked-agw-e3b0c44298fc");
        let a = gateway_name(Path::new("/state/one"));
        assert_eq!(a, gateway_name(Path::new("/state/one")));
        assert_ne!(a, gateway_name(Path::new("/state/two")));
        assert_eq!(a.len(), "wicked-agw-".len() + 12);
        assert!(a["wicked-agw-".len()..]
            .bytes()
            .all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn real_access_log_attributes_tools_and_usage_to_the_authenticated_unit() {
        let records = parse_records(ACCESS_LOG, "1");
        assert_eq!(
            records,
            vec![GatewayRecord {
                status: 200,
                unit: "1".into(),
                run: "run-a".into(),
                endpoint: Some("gw1-stub:8080".into()),
                model: Some("claude-proof".into()),
                tools: vec!["Bash".into()],
                input_tokens: Some(14),
                output_tokens: Some(7),
                text: vec![],
                local_backend: None,
            }]
        );
        assert_eq!(parse_records(ACCESS_LOG, "unit-1"), records);
        let rejected = parse_records(ACCESS_LOG, "none");
        assert_eq!(rejected.len(), 1);
        assert_eq!(rejected[0].status, 401);
        assert_eq!(
            (rejected[0].unit.as_str(), rejected[0].run.as_str()),
            ("none", "none")
        );
        assert_eq!(rejected[0].input_tokens, None);
        assert!(parse_records(ACCESS_LOG, "2").is_empty());
    }

    #[test]
    fn write_records_recreates_a_vanished_run_dir() {
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new();
        let run_dir = dir.0.join("run/attempt-0");
        let path = run_dir.join("gateway-unit-1.ndjson");
        let records = parse_records(ACCESS_LOG, "1");
        assert!(!records.is_empty());
        let expected = records
            .iter()
            .map(|r| format!("{}\n", serde_json::to_string(r).unwrap()))
            .collect::<String>();

        assert!(!run_dir.exists());
        write_records(&path, &records);
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&run_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        // Appends preserve earlier records while the directory remains present.
        write_records(&path, &records);
        assert_eq!(fs::read_to_string(&path).unwrap(), expected.repeat(2));

        fs::remove_dir_all(dir.0.join("run")).unwrap();
        write_records(&path, &records);
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&run_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn redacted_payload_keeps_only_the_observation_envelope_1546() {
        let mut line: Value = serde_json::from_str(ACCESS_LOG.lines().next().unwrap()).unwrap();
        line["llm_text"] = json!(["leaked sk-secret"]);
        assert_eq!(
            parse_records(&line.to_string(), "1"),
            vec![GatewayRecord {
                status: 200,
                unit: "1".into(),
                run: "run-a".into(),
                endpoint: Some("gw1-stub:8080".into()),
                model: None,
                tools: vec![],
                input_tokens: None,
                output_tokens: None,
                text: vec![],
                local_backend: None,
            }]
        );
    }

    #[test]
    fn redacted_payload_never_retains_payload_or_an_unsafe_envelope_1546() {
        let clean = ACCESS_LOG.lines().next().unwrap();
        for field in ["llm_text", "llm_model", "llm_tools", "unused"] {
            let mut line: Value = serde_json::from_str(clean).unwrap();
            line[field] = match field {
                "llm_text" => json!(["safe text", "sk-secret"]),
                "llm_tools" => json!([{"name": "Bash", "arguments": {"command": "sk-secret"}}]),
                _ => json!("sk-secret"),
            };
            let records = parse_records(&line.to_string(), "1");
            assert_eq!(records.len(), 1, "{field}");
            let record = &records[0];
            assert_eq!(record.endpoint.as_deref(), Some("gw1-stub:8080"));
            assert_eq!(record.model, None);
            assert!(record.tools.is_empty());
            assert_eq!(record.input_tokens, None);
            assert_eq!(record.output_tokens, None);
            assert!(record.text.is_empty());
            assert!(parse_records(&line.to_string(), "another-unit").is_empty());
            line["scope"] = json!("startup");
            assert!(parse_records(&line.to_string(), "1").is_empty());
        }
        for field in ["wicked_unit", "wicked_run", "endpoint"] {
            let mut line: Value = serde_json::from_str(clean).unwrap();
            line[field] = json!("wk-secret");
            let unit = line["wicked_unit"].as_str().unwrap();
            assert!(parse_records(&line.to_string(), unit).is_empty(), "{field}");
            let escaped = line.to_string().replace("wk-secret", "\\u0077k-secret");
            assert!(parse_records(&escaped, unit).is_empty(), "escaped {field}");
        }
    }

    #[test]
    fn credential_bearing_payload_is_redacted_even_with_json_escapes() {
        let clean = ACCESS_LOG.lines().next().unwrap();
        assert!(redact_check(clean));
        for key in [
            "sk-ant-test-provider-key",
            "wk-0123456789abcdef0123456789abcdef",
        ] {
            let mut line: Value = serde_json::from_str(clean).unwrap();
            line["llm_text"] = json!([format!("leaked {key}")]);
            let raw = line.to_string();
            assert!(!redact_check(&raw));
            let records = parse_records(&format!("{raw}\n{clean}"), "1");
            assert_eq!(records.len(), 2);
            assert!(records[0].text.is_empty());
            assert_eq!(records[0].model, None);
            assert_eq!(records[1], parse_records(clean, "1")[0]);
        }
        let mut line: Value = serde_json::from_str(clean).unwrap();
        line["llm_text"] = json!(["sk-secret"]);
        let escaped = line.to_string().replace("sk-secret", "\\u0073k-secret");
        assert!(redact_check(&escaped), "the raw bytes have no key prefix");
        let records = parse_records(&escaped, "1");
        assert_eq!(records.len(), 1, "the safe envelope is kept");
        assert!(
            records[0].text.is_empty(),
            "the decoded value is also checked"
        );
        assert_eq!(records[0].model, None);
    }

    #[test]
    fn parser_skips_nonrequests_and_bad_lines_and_reads_native_usage_fallbacks() {
        let log = [
            "not JSON".into(), json!({"scope": "startup", "wicked_unit": "1", "http.status": 200}).to_string(),
            json!({"scope": "request", "wicked_unit": "1", "http.status": 70000}).to_string(),
            json!({"scope": "request", "wicked_unit": "1", "http.status": 200,
                "gen_ai.request.model": "model", "gen_ai.usage.input_tokens": 0,
                "gen_ai.usage.output_tokens": 9, "llm_tools": [{"name": "Read"}, {"id": "missing-name"}],
                "llm_text": ["hello", 42, "world"]
            }).to_string(),
        ].join("\n");
        assert_eq!(
            parse_records(&log, "1"),
            vec![GatewayRecord {
                status: 200,
                unit: "1".into(),
                run: "none".into(),
                endpoint: None,
                model: Some("model".into()),
                tools: vec!["Read".into()],
                input_tokens: Some(0),
                output_tokens: Some(9),
                text: vec!["hello".into(), "world".into()],
                local_backend: None,
            }]
        );
    }

    fn local_route(name: &str, port: u16, upstream: &str, keyed: bool) -> LocalRoute {
        LocalRoute {
            name: name.into(),
            port,
            upstream: upstream.into(),
            keyed,
            models: vec!["qwen3-coder:30b".into()],
            seats: vec!["opencode".into()],
            wires: vec!["chat".into()],
        }
    }

    fn local_bind(rendered: &Value, port: u16) -> Value {
        rendered["binds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["port"] == port)
            .cloned()
            .unwrap_or(Value::Null)
    }

    /// T1 (core#2204): a declared Ollama backend renders as its own listener: an OpenAI `ai`
    /// backend overridden to the backend's address over plain http, admitting only opencode
    /// units' keys (from `x-wicked-unit`), with nothing the seat sent as a credential going
    /// upstream; a keyed backend gets the broker's key file, never a value.
    /// The status is recorded only after the gateway published: provisioning replaces the routes
    /// and leaves the last published status, so a failed publish never advertises absent routes.
    #[test]
    fn the_status_is_recorded_after_the_publish_not_with_the_routes() {
        let temp = TempDir::new();
        let route = local_route("ollama", 4100, "192.168.5.2:11434", false);
        let first = vec![LocalStatus {
            name: "ollama".into(),
            state: "routed".into(),
        }];
        provision_config(&temp.0, Vec::new(), vec![route.clone()], None).unwrap();
        assert!(load_config(&temp.0).unwrap().local_status.is_empty());
        record_local_status(&temp.0, first.clone()).unwrap();
        assert_eq!(load_config(&temp.0).unwrap().local_status, first);
        // A later provision that never reaches the record step (a failed publish) keeps the last
        // published status, and a removed backend's route goes while its status waits for the record.
        provision_config(&temp.0, Vec::new(), Vec::new(), None).unwrap();
        let c = load_config(&temp.0).unwrap();
        assert!(c.local_routes.is_empty());
        assert_eq!(c.local_status, first);
        record_local_status(&temp.0, Vec::new()).unwrap();
        assert!(load_config(&temp.0).unwrap().local_status.is_empty());
    }

    /// Operator rule (a local single-person install needs ZERO new setup): with nothing declared
    /// nothing changes. No local route renders, no CLI gets a local argument, env or file, and the
    /// gateway holds no local listener.
    #[test]
    fn with_nothing_declared_nothing_local_exists() {
        for cli in ["opencode", "pi", "codex", "claude", "copilot", "agy"] {
            assert!(local_seat_args(cli, &[], None).is_empty(), "{cli}");
            assert!(local_seat_args(cli, &[], Some("x/y")).is_empty(), "{cli}");
        }
        assert!(local_claude_env(&[], None, "k").is_empty());
        assert!(local_claude_env(&[], Some("x/y"), "k").is_empty());
        let config = plain_config();
        assert!(config.local_routes.is_empty() && config.local_status.is_empty());
        let rendered = render(&config);
        let local_ports = rendered["binds"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| (4100..4116).contains(&b["port"].as_u64().unwrap_or(0)))
            .count();
        assert_eq!(local_ports, 0, "no local listener without a declaration");
        let declared = crate::local_models::parse("").unwrap();
        let (routes, keys, warnings) =
            crate::local_models::routes(&declared, Some("10.0.0.9"), |_| None);
        assert!(routes.is_empty() && keys.is_empty() && warnings.is_empty());
        assert!(crate::local_models::statuses(&declared, &routes, true, |_| None).is_empty());
    }

    /// core#2204 follow-up: a backend that speaks the Anthropic Messages API gets a second route in
    /// its listener (`/v1/messages` and the token count, provider `anthropic`, the same admission
    /// and credential handling); one that does not gets none.
    #[test]
    fn a_messages_backend_gets_a_second_route_on_the_anthropic_provider() {
        let mut config = plain_config();
        config.units.push(UnitKey::new("run-a", "7", "claude"));
        let mut r = local_route("ollama", 4100, "192.168.5.2:11434", false);
        r.seats = vec!["claude".into(), "opencode".into()];
        r.wires = vec!["chat".into(), "messages".into()];
        let plain = local_route("vllm", 4101, "192.168.5.2:8000", false);
        config.local_routes = vec![r, plain];
        let rendered = render(&config);
        let routes = local_bind(&rendered, 4100)["listeners"][0]["routes"].clone();
        let routes = routes.as_array().unwrap();
        assert_eq!(routes.len(), 2);
        let m = &routes[1];
        assert_eq!(
            m["matches"],
            json!([
                {"path": {"exact": "/v1/messages"}, "method": "POST"},
                {"path": {"exact": "/v1/messages/count_tokens"}, "method": "POST"}
            ])
        );
        assert_eq!(m["backends"][0]["ai"]["provider"], json!({"anthropic": {}}));
        assert_eq!(m["backends"][0]["ai"]["hostOverride"], "192.168.5.2:11434");
        assert_eq!(m["policies"]["ai"]["routes"]["/v1/messages"], "messages");
        // The same admission (claude's unit key) and nothing a seat sent goes upstream.
        assert_eq!(m["policies"]["apiKey"], routes[0]["policies"]["apiKey"]);
        let strip = m["policies"]["requestHeaderModifier"]["remove"].to_string();
        assert!(
            strip.contains("x-api-key") && strip.contains("authorization"),
            "{strip}"
        );
        // The chat route never carries the Messages calls, and a chat-only backend has one route.
        assert!(!routes[0]["matches"].to_string().contains("messages"));
        assert_eq!(
            local_bind(&rendered, 4101)["listeners"][0]["routes"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    /// claude's env for a local default: the listener, the key in a header, the placeholder token,
    /// the local model in every slot; nothing unless the default is served and speaks `messages`.
    #[test]
    fn claude_gets_its_local_default_through_the_listener_env() {
        let mut r = local_route("ollama", 4100, "192.168.5.2:11434", false);
        r.seats = vec!["claude".into()];
        r.wires = vec!["messages".into()];
        let env = local_claude_env(
            &[r.clone()],
            Some("ollama/qwen3-coder:30b"),
            "wk-registered",
        );
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("ANTHROPIC_BASE_URL"), Some("http://agw:4100"));
        assert_eq!(
            get("ANTHROPIC_CUSTOM_HEADERS"),
            Some("x-wicked-unit: wk-registered")
        );
        assert_eq!(get("ANTHROPIC_AUTH_TOKEN"), Some("PLACEHOLDER-not-a-token"));
        assert_eq!(get("ENABLE_TOOL_SEARCH"), Some("false"));
        for var in [
            "ANTHROPIC_MODEL",
            "ANTHROPIC_DEFAULT_SONNET_MODEL",
            "ANTHROPIC_DEFAULT_OPUS_MODEL",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL",
            "ANTHROPIC_SMALL_FAST_MODEL",
        ] {
            assert_eq!(get(var), Some("qwen3-coder:30b"), "{var}");
        }
        let all: String = env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        assert!(
            !all.contains("192.168.5.2") && !all.contains("11434"),
            "{all}"
        );
        assert!(local_claude_env(&[r.clone()], None, "k").is_empty());
        assert!(local_claude_env(&[r.clone()], Some("ollama/other"), "k").is_empty());
        r.wires = vec!["chat".into()];
        assert!(local_claude_env(&[r], Some("ollama/qwen3-coder:30b"), "k").is_empty());
    }

    #[test]
    fn a_local_route_admits_only_the_units_of_the_clis_it_serves() {
        let mut config = plain_config();
        for seat in ["opencode", "pi", "codex", "claude", "copilot"] {
            config.units.push(UnitKey::new("run-a", seat, seat));
        }
        let route = |name: &str, port: u16, seats: &[&str]| LocalRoute {
            seats: seats.iter().map(|s| s.to_string()).collect(),
            ..local_route(name, port, "192.168.5.2:11434", false)
        };
        // `claude` is declared on the route but is not an admitted CLI: it gets no key. `pi` is
        // admitted but not enabled on the second route: that route never admits it.
        config.local_routes = vec![
            route("ollama", 4100, &["opencode", "pi", "codex", "claude"]),
            route("other", 4101, &["opencode"]),
        ];
        let rendered = render(&config);
        let seats = |port: u16| -> Vec<String> {
            local_bind(&rendered, port)["listeners"][0]["routes"][0]["policies"]["apiKey"]["keys"]
                .as_array()
                .unwrap()
                .iter()
                .map(|k| k["metadata"]["seat"].as_str().unwrap().to_string())
                .collect()
        };
        // The default config also holds a claude unit; copilot is not admitted and never appears.
        assert_eq!(seats(4100), ["claude", "opencode", "pi", "codex", "claude"]);
        assert_eq!(seats(4101), ["opencode"]);
        // An older persisted route (no `seats`/`wires` recorded) still means opencode, chat.
        let old: LocalRoute = serde_json::from_value(json!({
            "name": "ollama", "port": 4100, "upstream": "1.2.3.4:11434",
            "keyed": false, "models": ["m"]
        }))
        .unwrap();
        assert_eq!(
            (old.seats, old.wires),
            (vec!["opencode".to_string()], vec!["chat".to_string()])
        );
    }

    #[test]
    fn a_declared_local_backend_renders_as_a_gateway_route() {
        let mut config = plain_config();
        config.units.push(UnitKey::new("run-a", "7", "opencode"));
        config.local_routes = vec![
            local_route("ollama", 4100, "192.168.5.2:11434", false),
            local_route("vllm", 4101, "vllm.models.svc.cluster.local:8000", true),
        ];
        let rendered = render(&config);
        let route = &local_bind(&rendered, 4100)["listeners"][0]["routes"][0];
        assert_eq!(
            route["backends"],
            json!([{"ai": {
                "name": "local-ollama",
                "provider": {"openAI": {}},
                "hostOverride": "192.168.5.2:11434"
            }}])
        );
        let policies = &route["policies"];
        assert_eq!(policies["apiKey"]["mode"], "strict");
        assert_eq!(
            policies["apiKey"]["location"],
            json!({"header": {"name": UNIT_HEADER}})
        );
        let keys = policies["apiKey"]["keys"].as_array().unwrap();
        assert_eq!(
            keys.len(),
            1,
            "only the opencode unit, never claude's: {keys:?}"
        );
        assert_eq!(keys[0]["metadata"]["seat"], "opencode");
        // The backend's NAME rides on the key it admits (the record's `wicked_local`), and no
        // other route's key carries one.
        assert_eq!(keys[0]["metadata"]["local"], "ollama");
        assert!(rendered["binds"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| !(4100..4116).contains(&b["port"].as_u64().unwrap_or(0)))
            .flat_map(|b| b["listeners"][0]["routes"]
                .as_array()
                .cloned()
                .unwrap_or_default())
            .flat_map(|r| r["policies"]["apiKey"]["keys"]
                .as_array()
                .cloned()
                .unwrap_or_default())
            .all(|k| k["metadata"].get("local").is_none()));
        assert!(policies.get("backendAuth").is_none());
        assert!(policies.get("backendTLS").is_none());
        assert_eq!(
            policies["requestHeaderModifier"]["remove"],
            json!([UNIT_HEADER, "authorization", "x-api-key"])
        );
        assert_eq!(
            policies["ai"]["routes"]["/v1/chat/completions"],
            "completions"
        );
        // Only the inference and model-list calls: no prefix, no admin path, no other method.
        assert_eq!(
            route["matches"],
            json!([
                {"path": {"exact": "/v1/chat/completions"}, "method": "POST"},
                {"path": {"exact": "/v1/completions"}, "method": "POST"},
                {"path": {"exact": "/v1/responses"}, "method": "POST"},
                {"path": {"exact": "/v1/embeddings"}, "method": "POST"},
                {"path": {"exact": "/v1/models"}, "method": "GET"}
            ])
        );
        let keyed = &local_bind(&rendered, 4101)["listeners"][0]["routes"][0];
        assert_eq!(keyed["matches"], route["matches"]);
        assert_eq!(
            keyed["policies"]["backendAuth"],
            json!({"key": {"value": {"file": "/broker/local.vllm.key"}}})
        );
        assert_eq!(
            keyed["policies"]["requestHeaderModifier"]["remove"],
            json!([UNIT_HEADER, "x-api-key"])
        );
        assert_eq!(
            keyed["backends"][0]["ai"]["hostOverride"],
            "vllm.models.svc.cluster.local:8000"
        );
        // With no local route, no listener in the block.
        let plain = render(&plain_config());
        for port in 4100..4116 {
            assert!(local_bind(&plain, port).is_null(), "{port}");
        }
    }

    /// T1: each provision serves exactly this daemon's declared backends (a removed one is no
    /// longer served), and a key read from the daemon's env reaches only the broker write list:
    /// never the persisted settings, the served config, or an opencode seat's files.
    #[test]
    fn provision_replaces_the_local_routes_and_persists_no_key() {
        let sentinel = "local-sentinel-made-up-0193"; // ggignore: made-up test value
        let declared = crate::local_models::parse(
            r#"
default = "ollama/qwen3-coder:30b"
[[backend]]
name = "ollama"
base_url = "http://127.0.0.1:11434/v1"
models = ["qwen3-coder:30b"]
[[backend]]
name = "vllm"
base_url = "http://vllm.models.svc:8000/v1"
models = ["qwen3-coder:30b"]
key_env = "VLLM_API_KEY"
"#,
        )
        .unwrap();
        let (first, keys, warnings) =
            crate::local_models::routes(&declared, Some("192.168.5.2"), |v| {
                (v == "VLLM_API_KEY").then(|| sentinel.to_string())
            });
        assert!(warnings.is_empty());
        assert_eq!(
            keys,
            vec![("local.vllm.key".to_string(), sentinel.to_string())]
        );
        assert_eq!(
            first,
            vec![
                local_route("ollama", 4100, "192.168.5.2:11434", false),
                local_route("vllm", 4101, "vllm.models.svc:8000", true),
            ]
        );
        let temp = TempDir::new();
        configure_gateway(&temp.0, &plain_config()).unwrap();
        let mut config = provision_config(
            &temp.0,
            vec![],
            first.clone(),
            Some("ollama/qwen3-coder:30b".into()),
        )
        .unwrap();
        assert_eq!(config.local_routes, first);
        let settings = fs::read_to_string(temp.0.join("config/gateway.json")).unwrap();
        assert!(settings.contains("local_routes"), "{settings}");
        assert!(!settings.contains(sentinel), "{settings}");
        config.units.push(UnitKey::new("run-a", "7", "opencode"));
        persist_units(&temp.0, &config).unwrap();
        let served = fs::read_to_string(temp.0.join("config/config.json")).unwrap();
        assert!(served.contains("/broker/local.vllm.key"), "{served}");
        assert!(!served.contains(sentinel), "the served config holds a key");
        let seat = crate::seat_credentials::seat_files_with_local(
            "opencode",
            &crate::seat_credentials::SeatSignIn {
                kind: None,
                subscriptions: Vec::new(),
            },
            "wk-unit",
            "http://agw:4000",
            crate::seat_credentials::LocalProviders {
                routes: &config.local_routes,
                default: config.local_default.as_deref(),
            },
        );
        assert!(!seat.is_empty());
        for (path, text) in &seat {
            assert!(!text.contains(sentinel), "{} holds the key", path.display());
        }
        assert_eq!(load_config(&temp.0).unwrap().local_routes, first);
        assert_eq!(
            load_config(&temp.0).unwrap().local_default.as_deref(),
            Some("ollama/qwen3-coder:30b")
        );
        let config = provision_config(&temp.0, vec![], first[..1].to_vec(), None).unwrap();
        assert_eq!(config.local_routes, first[..1]);
        persist_units(&temp.0, &config).unwrap();
        let served = json_file(&temp.0.join("config/config.json"));
        assert!(!local_bind(&served, 4100).is_null());
        assert!(
            local_bind(&served, 4101).is_null(),
            "a removed backend is no longer served"
        );
        let config = provision_config(&temp.0, vec![], Vec::new(), None).unwrap();
        assert!(config.local_routes.is_empty());
        assert!(!fs::read_to_string(temp.0.join("config/gateway.json"))
            .unwrap()
            .contains("local_routes"));
    }

    /// core#2204 review: a backend keeps its listener across provisions while it stays declared,
    /// so an insert or reorder in the operator's file never sends a running unit's requests (its
    /// opencode.json names `agw:<port>`) to another server; a new backend avoids a listener a
    /// backend removed in the same provision held.
    #[test]
    fn a_declared_backend_keeps_its_listener_across_provisions() {
        let temp = TempDir::new();
        configure_gateway(&temp.0, &plain_config()).unwrap();
        let ports = |c: &GatewayConfig| -> Vec<(String, u16)> {
            c.local_routes
                .iter()
                .map(|r| (r.name.clone(), r.port))
                .collect()
        };
        let x = local_route("x", 4100, "10.0.0.9:11434", false);
        let y = local_route("y", 4101, "10.0.0.9:1234", false);
        let z = local_route("z", 4102, "10.0.0.9:8080", false);
        // As routes() hands them over: ports by declaration order.
        let at = |r: &LocalRoute, port: u16| LocalRoute { port, ..r.clone() };
        let c = provision_config(&temp.0, vec![], vec![at(&x, 4100), at(&y, 4101)], None).unwrap();
        assert_eq!(ports(&c), [("x".into(), 4100), ("y".into(), 4101)]);
        // z is inserted first in the file: x and y stay put, z takes the next free listener.
        let c = provision_config(
            &temp.0,
            vec![],
            vec![at(&z, 4100), at(&x, 4101), at(&y, 4102)],
            None,
        )
        .unwrap();
        assert_eq!(
            ports(&c),
            [("z".into(), 4102), ("x".into(), 4100), ("y".into(), 4101)]
        );
        // x is removed and w added in one edit: w does not take x's listener.
        let w = local_route("w", 4100, "10.0.0.9:9000", false);
        let c = provision_config(
            &temp.0,
            vec![],
            vec![at(&w, 4100), at(&y, 4101), at(&z, 4102)],
            None,
        )
        .unwrap();
        assert_eq!(
            ports(&c),
            [("w".into(), 4103), ("y".into(), 4101), ("z".into(), 4102)]
        );
        persist_units(&temp.0, &c).unwrap();
        let served = json_file(&temp.0.join("config/config.json"));
        assert!(local_bind(&served, 4100).is_null());
        assert_eq!(
            local_bind(&served, 4103)["listeners"][0]["routes"][0]["backends"][0]["ai"]
                ["hostOverride"],
            "10.0.0.9:9000"
        );
        // All 16 listeners in use: a new backend takes a freed one rather than none.
        let full: Vec<LocalRoute> = (0..16u16)
            .map(|i| {
                local_route(
                    &format!("b{i}"),
                    4100 + i,
                    &format!("10.0.0.9:{}", 5000 + i),
                    false,
                )
            })
            .collect();
        provision_config(&temp.0, vec![], full.clone(), None).unwrap();
        let mut next = full[1..].to_vec();
        next.push(local_route("new", 4100, "10.0.0.9:6000", false));
        let c = provision_config(&temp.0, vec![], next, None).unwrap();
        assert_eq!(c.local_routes.last().map(|r| r.port), Some(4100));
    }

    /// T6 (core#2204): a request a local backend's listener served names that backend in the
    /// unit's evidence and its receipt (`local:<name>`), beside the model it ran.
    ///
    /// R-B: the name comes from the gateway's own record (`wicked_local`, the admitting key's
    /// metadata on that listener), never from the endpoint: a unit spanning two repoints of one
    /// backend (A, then B, then C) has every request named `local:<name>`, and the provider
    /// comparison never sees a raw local endpoint.
    #[test]
    fn a_local_backends_records_and_receipt_name_it_and_its_model() {
        let mut config = plain_config();
        config.units.push(UnitKey::new("run-a", "7", "opencode"));
        let line = |rendered: &Value, endpoint: &str, model: &str| {
            // The gateway's access log: `wicked_local` is the `add` field's expression evaluated on
            // the admitting key of the listener that served the request.
            let key = &local_bind(rendered, 4100)["listeners"][0]["routes"][0]["policies"]
                ["apiKey"]["keys"][0];
            assert_eq!(
                rendered["frontendPolicies"]["accessLog"]["add"]["wicked_local"],
                "default(apiKey.local, \"none\")"
            );
            json!({
                "scope": "request", "wicked_unit": "7", "wicked_run": "run-a",
                "wicked_local": key["metadata"]["local"],
                "endpoint": endpoint, "http.status": 200, "llm_model": model
            })
            .to_string()
        };
        let mut log = String::new();
        for upstream in ["192.168.5.2:11434", "192.168.5.2:1234", "192.168.5.2:8080"] {
            config.local_routes = vec![local_route("ollama", 4100, upstream, false)];
            let rendered = render(&config);
            log.push_str(&line(&rendered, upstream, "qwen3-coder:30b"));
            log.push('\n');
        }
        log.push_str(
            &json!({
                "scope": "request", "wicked_unit": "7", "wicked_run": "run-a",
                "wicked_local": "none",
                "endpoint": "chatgpt.com:443", "http.status": 200, "llm_model": "gpt-5.5"
            })
            .to_string(),
        );
        let records = parse_records(&log, "7");
        assert_eq!(records.len(), 4);
        for r in &records[..3] {
            assert_eq!(r.local_backend.as_deref(), Some("ollama"), "{r:?}");
            assert_eq!(r.model.as_deref(), Some("qwen3-coder:30b"));
        }
        assert_eq!(records[3].local_backend, None);
        let evidence = serde_json::to_value(&records[0]).unwrap();
        assert_eq!(evidence["local_backend"], "ollama");
        assert_eq!(evidence["model"], "qwen3-coder:30b");
        assert!(serde_json::to_value(&records[3])
            .unwrap()
            .get("local_backend")
            .is_none());
        assert_eq!(
            crate::observed_provider::providers_of(&records),
            Some(vec![
                "chatgpt.com:443".to_string(),
                "local:ollama".to_string()
            ])
        );
    }
}
