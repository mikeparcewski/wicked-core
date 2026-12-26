//! `wicked-core cluster inspect` and `cluster setup --mode new|existing`: explicit, fail-closed
//! worker-runtime setup next to the historical `cluster install` (which is unchanged).
//!
//! - `inspect` is a read-only preflight: `kubectl get`, `version` and `config view` (never
//!   `--raw`) only, and on k3s the image builder's `version`. It prints ONE JSON object
//!   ([`INSPECT_SCHEMA`]) with no secret, path, token or kubeconfig content: the API server
//!   as `scheme://host[:port]`, a fingerprint of the target (API server URL + the `kube-system`
//!   namespace UID) and the states that decide which modes are allowed.
//! - `setup` re-runs the same inspection immediately before any write and refuses (exit 3, JSON
//!   [`SETUP_SCHEMA`]) on anything unknown or pre-existing it cannot prove to be its own.
//!   `new` needs the controller ABSENT and nothing of this daemon on the cluster; it installs the
//!   pinned controller and the profile. `existing` needs a compatible READY controller and
//!   writes ONLY this daemon's profile, never the controller or its CRDs, and never with
//!   `--force-conflicts`.
//! - Every object a setup creates is written to a [`Ledger`] first; a failed setup deletes only
//!   what the ledger says THIS run created (and only while it still carries this daemon's owner
//!   label). Existing objects, namespaces, the controller and CRDs are never rolled back.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::cli::Args;
use super::{
    cluster, daemon_namespace_name, is_owned_by, own_kubeconfig, Kube, AGENT_SANDBOX_IMAGE,
    AGENT_SANDBOX_NAMESPACE, AGENT_SANDBOX_VERSION, CALL_TIMEOUT, MANAGED_BY, OWN_CONTEXT,
};

pub(crate) const INSPECT_SCHEMA: &str = "wicked.cluster.inspect/1";
pub(crate) const SETUP_SCHEMA: &str = "wicked.cluster.setup/1";

/// The controller image repository a pinned release is recognised by.
const CONTROLLER_IMAGE_PREFIX: &str = "registry.k8s.io/agent-sandbox/agent-sandbox-controller:";
/// Every read of `inspect` is bounded by this (a kubectl call is killed past it).
const READ_TIMEOUT: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------------------------------------
// States
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Controller {
    Absent,
    Ready,
    Incompatible,
    Unknown,
}

impl Controller {
    fn as_str(self) -> &'static str {
        match self {
            Controller::Absent => "absent",
            Controller::Ready => "ready",
            Controller::Incompatible => "incompatible",
            Controller::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Namespace {
    Absent,
    Owned,
    Foreign,
    Unknown,
}

impl Namespace {
    fn as_str(self) -> &'static str {
        match self {
            Namespace::Absent => "absent",
            Namespace::Owned => "owned",
            Namespace::Foreign => "foreign",
            Namespace::Unknown => "unknown",
        }
    }
}

/// This daemon's cluster-scoped profile objects (roles, binding, admission policy and binding).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Objects {
    /// None of them exists.
    Clean,
    /// Some exist and every one carries this daemon's owner label.
    Owned,
    /// One exists without this daemon's owner label.
    Foreign,
    Unknown,
}

impl Objects {
    fn as_str(self) -> &'static str {
        match self {
            Objects::Clean => "clean",
            Objects::Owned => "owned",
            Objects::Foreign => "foreign",
            Objects::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Policy {
    Present,
    Absent,
    Unknown,
}

impl Policy {
    fn as_str(self) -> &'static str {
        match self {
            Policy::Present => "present",
            Policy::Absent => "absent",
            Policy::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    New,
    Existing,
}

impl Mode {
    pub(crate) fn parse(s: &str) -> Option<Mode> {
        match s {
            "new" => Some(Mode::New),
            "existing" => Some(Mode::Existing),
            _ => None,
        }
    }
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Mode::New => "new",
            Mode::Existing => "existing",
        }
    }
}

/// Why no inspection exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fail {
    /// The API server did not answer, or the context is not in the kubeconfig.
    Unreachable,
    /// The cluster answers but its server URL or `kube-system` UID cannot be read: no target.
    TargetUnreadable,
}

impl Fail {
    fn code(self) -> &'static str {
        match self {
            Fail::Unreachable => "unreachable",
            Fail::TargetUnreadable => "target_unreadable",
        }
    }
    fn detail(self) -> &'static str {
        match self {
            Fail::Unreachable => "the cluster did not answer, or the context is unknown",
            Fail::TargetUnreadable => {
                "the cluster's identity (API server URL and kube-system UID) could not be read"
            }
        }
    }
}

/// Everything `inspect` learned, as plain data (the only input of [`decide`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Inspection {
    /// `scheme://host[:port]`, nothing else.
    pub(crate) host: String,
    pub(crate) context: String,
    /// `sha256:<hex>` of the API server URL and the `kube-system` namespace UID.
    pub(crate) target: String,
    pub(crate) controller: Controller,
    /// The controller's version tag, `other` for an unrecognised image, `None` when absent.
    pub(crate) found: Option<String>,
    /// The controller Deployment's first field manager (informational).
    pub(crate) manager: Option<String>,
    pub(crate) namespace_name: String,
    pub(crate) namespace: Namespace,
    pub(crate) single_node: Option<bool>,
    /// The one node's image store; `None` when it is not one node or its store is not known.
    pub(crate) image_store: Option<cluster::ImageStore>,
    /// The daemon's own scoped credential file exists (its content is never read).
    pub(crate) credential_present: bool,
    /// Whether that credential points at the same API server as the admin context.
    pub(crate) credential_same_cluster: Option<bool>,
    pub(crate) policy: Policy,
    pub(crate) objects: Objects,
}

// ---------------------------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------------------------

/// `server` reduced to `scheme://host[:port]`; `None` when it is not a plain http(s) API server
/// URL (anything that cannot be proven free of userinfo, path and query is refused).
pub(crate) fn sanitize_host(server: &str) -> Option<String> {
    let (scheme, rest) = server.trim().split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let hostport = authority.rsplit('@').next().unwrap_or("");
    if hostport.is_empty() || hostport.len() > 255 || !valid_hostport(hostport) {
        return None;
    }
    Some(format!("{scheme}://{hostport}"))
}

fn valid_hostport(h: &str) -> bool {
    let (host, port): (&str, Option<&str>) = if let Some(r) = h.strip_prefix('[') {
        let Some((inner, after)) = r.split_once(']') else {
            return false;
        };
        if inner.is_empty()
            || !inner
                .chars()
                .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
        {
            return false;
        }
        match after {
            "" => (inner, None),
            a => match a.strip_prefix(':') {
                Some(p) => (inner, Some(p)),
                None => return false,
            },
        }
    } else {
        let (a, p) = match h.split_once(':') {
            Some((a, p)) => (a, Some(p)),
            None => (h, None),
        };
        if a.is_empty()
            || !a
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        {
            return false;
        }
        (a, p)
    };
    if host.is_empty() {
        return false;
    }
    match port {
        None => true,
        Some(p) => !p.is_empty() && p.len() <= 5 && p.chars().all(|c| c.is_ascii_digit()),
    }
}

/// The target fingerprint: the full server URL and the `kube-system` UID, hashed (neither is
/// ever printed).
pub(crate) fn fingerprint(server: &str, kube_system_uid: &str) -> String {
    let d =
        Sha256::digest(format!("wicked.cluster.target/1\n{server}\n{kube_system_uid}").as_bytes());
    format!("sha256:{}", super::hex(&d))
}

/// `sha256:` followed by 64 lowercase hex digits.
pub(crate) fn valid_target(t: &str) -> bool {
    t.strip_prefix("sha256:")
        .is_some_and(|h| h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// A kube context name as kubectl spells one; never a flag.
pub(crate) fn valid_context(c: &str) -> bool {
    let mut it = c.chars();
    c.len() <= 128
        && it.next().is_some_and(|f| f.is_ascii_alphanumeric())
        && it
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | ':' | '@' | '/' | '-'))
}

fn token_safe(s: &str) -> Option<String> {
    let t: String = s.chars().take(41).collect();
    (!t.is_empty()
        && t.len() <= 40
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
    .then_some(t)
}

fn images_of(dep: &Value) -> Vec<&str> {
    dep.pointer("/spec/template/spec/containers")
        .and_then(Value::as_array)
        .map(|cs| {
            cs.iter()
                .filter_map(|c| c.get("image").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default()
}

fn found_of(dep: &Value) -> Option<String> {
    let images = images_of(dep);
    if let Some(tag) = images
        .iter()
        .find_map(|i| i.strip_prefix(CONTROLLER_IMAGE_PREFIX))
    {
        return Some(token_safe(tag).unwrap_or_else(|| "other".into()));
    }
    Some("other".into())
}

fn manager_of(dep: &Value) -> Option<String> {
    dep.pointer("/metadata/managedFields")
        .and_then(Value::as_array)
        .and_then(|f| {
            f.iter()
                .find_map(|m| m.get("manager").and_then(Value::as_str))
        })
        .and_then(token_safe)
}

/// The controller state from the Deployment and CRD reads (pure). `incompatible` = a controller
/// or CRD is there but it is not the pinned release with its CRD; `unknown` = a read failed or
/// the pinned release is not (yet) fully rolled out. The Deployment's field manager is reported
/// but does not decide: `existing` never writes the controller, so who installed it is
/// irrelevant to safety, and `new` refuses any controller at all.
pub(crate) fn controller_from(
    dep: &Result<Option<Value>, String>,
    crd: &Result<Option<Value>, String>,
) -> (Controller, Option<String>, Option<String>) {
    let (dep, crd) = match (dep, crd) {
        (Ok(d), Ok(c)) => (d, c),
        _ => return (Controller::Unknown, None, None),
    };
    match (dep, crd) {
        (None, None) => (Controller::Absent, None, None),
        (None, Some(_)) => (Controller::Incompatible, None, None),
        (Some(d), c) => {
            let found = found_of(d);
            let manager = manager_of(d);
            if !images_of(d).contains(&AGENT_SANDBOX_IMAGE) || c.is_none() {
                return (Controller::Incompatible, found, manager);
            }
            match cluster::judge_controller(d) {
                Ok(()) => (Controller::Ready, found, manager),
                Err(_) => (Controller::Unknown, found, manager),
            }
        }
    }
}

/// The daemon namespace's state (pure). A namespace being deleted is `unknown`.
pub(crate) fn namespace_from(r: &Result<Option<Value>, String>, owner: &str) -> Namespace {
    match r {
        Err(_) => Namespace::Unknown,
        Ok(None) => Namespace::Absent,
        Ok(Some(o)) => {
            if o.pointer("/metadata/deletionTimestamp")
                .is_some_and(|t| !t.is_null())
            {
                Namespace::Unknown
            } else if is_owned_by(o, owner) {
                Namespace::Owned
            } else {
                Namespace::Foreign
            }
        }
    }
}

/// The cluster-scoped profile objects `cluster install` would write for `owner`, as
/// `(kubectl kind, name)`: derived from [`cluster::install_docs`], so the two cannot drift.
pub(crate) fn profile_cluster_objects(owner: &str) -> Vec<(String, String)> {
    cluster::install_docs(owner)
        .iter()
        .filter(|d| d.pointer("/metadata/namespace").is_none())
        .filter_map(doc_key)
        .filter(|(kind, _, _)| kind != "namespace")
        .map(|(kind, name, _)| (kind, name))
        .collect()
}

/// `(kubectl kind, name, namespace)` of a manifest document.
pub(crate) fn doc_key(d: &Value) -> Option<(String, String, Option<String>)> {
    let kind = d.get("kind")?.as_str()?.to_ascii_lowercase();
    let name = d.pointer("/metadata/name")?.as_str()?.to_string();
    let ns = d
        .pointer("/metadata/namespace")
        .and_then(Value::as_str)
        .map(str::to_string);
    Some((kind, name, ns))
}

type ObjectRead = (String, String, Result<Option<Value>, String>);

/// Fold the profile-object reads into [`Objects`] and the admission-policy [`Policy`] (pure).
pub(crate) fn objects_from(reads: &[ObjectRead], owner: &str) -> (Objects, Policy) {
    let mut foreign = false;
    let mut unknown = false;
    let mut present = false;
    let mut policy = Policy::Absent;
    for (kind, _, r) in reads {
        match r {
            Err(_) => {
                unknown = true;
                if kind == "validatingadmissionpolicy" {
                    policy = Policy::Unknown;
                }
            }
            Ok(None) => {}
            Ok(Some(o)) => {
                present = true;
                if !is_owned_by(o, owner) {
                    foreign = true;
                }
                if kind == "validatingadmissionpolicy" && policy != Policy::Unknown {
                    policy = Policy::Present;
                }
            }
        }
    }
    let objects = if foreign {
        Objects::Foreign
    } else if unknown {
        Objects::Unknown
    } else if present {
        Objects::Owned
    } else {
        Objects::Clean
    };
    (objects, policy)
}

// ---------------------------------------------------------------------------------------------
// Decision (pure)
// ---------------------------------------------------------------------------------------------

const KIND_LIMIT: &str = "kind keeps its own image store, and cluster setup needs one shared with \
    the image builder; use `wicked-core cluster install`, which loads the images into kind";
const K3S_LIMIT: &str = "k3s keeps its own image store unless the image builder is nerdctl, and \
    cluster setup needs a shared one; select nerdctl on the k3s containerd, or use `wicked-core \
    cluster install`, which loads the images into k3s";

/// Reasons the profile on this cluster blocks `mode`, in refusal priority order. Stable codes.
/// Empty = the mode is allowed.
pub(crate) fn blockers(i: &Inspection, mode: Mode) -> Vec<&'static str> {
    let mut b: Vec<&'static str> = Vec::new();
    match i.namespace {
        Namespace::Foreign => b.push("namespace_foreign"),
        Namespace::Unknown => b.push("namespace_unknown"),
        Namespace::Owned if mode == Mode::New => b.push("profile_present"),
        _ => {}
    }
    match i.objects {
        Objects::Foreign => b.push("object_foreign"),
        Objects::Unknown => b.push("object_unknown"),
        Objects::Owned if mode == Mode::New => b.push("profile_present"),
        _ => {}
    }
    if i.credential_present {
        match i.credential_same_cluster {
            Some(true) if mode == Mode::Existing => {}
            Some(true) => b.push("profile_present"),
            Some(false) => b.push("profile_attached_elsewhere"),
            None => b.push("profile_attachment_unknown"),
        }
    }
    match (mode, i.controller) {
        (Mode::New, Controller::Absent) | (Mode::Existing, Controller::Ready) => {}
        (Mode::New, Controller::Unknown) | (Mode::Existing, Controller::Unknown) => {
            b.push("controller_unknown")
        }
        (Mode::New, _) => b.push("controller_present"),
        (Mode::Existing, Controller::Absent) => b.push("controller_absent"),
        (Mode::Existing, _) => b.push("controller_incompatible"),
    }
    match i.single_node {
        Some(true) => {}
        Some(false) => b.push("not_single_node"),
        None => b.push("single_node_unknown"),
    }
    // The limit [`prepare_floor`] enforces: setup loads no image into a separate node store.
    match i.image_store {
        Some(cluster::ImageStore::Kind { .. }) => b.push("image_store_kind"),
        Some(cluster::ImageStore::K3s) => b.push("image_store_k3s"),
        Some(cluster::ImageStore::Shared) | None => {}
    }
    let mut seen: Vec<&'static str> = Vec::new();
    b.retain(|x| {
        if seen.contains(x) {
            false
        } else {
            seen.push(*x);
            true
        }
    });
    b
}

pub(crate) fn allowed_modes(i: &Inspection) -> Vec<&'static str> {
    [Mode::New, Mode::Existing]
        .into_iter()
        .filter(|m| blockers(i, *m).is_empty())
        .map(Mode::as_str)
        .collect()
}

/// Every blocker of either mode, sorted and unique: why a mode is not on the list.
pub(crate) fn reasons(i: &Inspection) -> Vec<&'static str> {
    let mut r: Vec<&'static str> = blockers(i, Mode::New);
    r.extend(blockers(i, Mode::Existing));
    r.sort_unstable();
    r.dedup();
    r
}

/// Refusal code and detail for the first blocker of `mode`, or `Ok`. Fails closed: an unknown
/// state is a refusal, and a mode that is not on [`allowed_modes`] is `mode_not_allowed`.
pub(crate) fn decide(mode: Mode, i: &Inspection) -> Result<(), (&'static str, String)> {
    let Some(first) = blockers(i, mode).first().copied() else {
        return Ok(());
    };
    let (reason, detail): (&'static str, &str) = match first {
        "namespace_foreign" => (
            "namespace_foreign",
            "the daemon namespace exists without this daemon's owner label",
        ),
        "namespace_unknown" => (
            "namespace_unknown",
            "the daemon namespace could not be read, or is being deleted",
        ),
        "object_foreign" => (
            "object_foreign",
            "a cluster-scoped object this setup would write exists without this daemon's owner label",
        ),
        "object_unknown" => (
            "object_unknown",
            "a cluster-scoped object this setup would write could not be read",
        ),
        "profile_present" => (
            "in_use",
            "this daemon already has objects or a credential on the cluster; mode new needs a clean cluster for it",
        ),
        "profile_attached_elsewhere" => (
            "in_use",
            "this profile's credential points at a different cluster; switching or taking over is refused",
        ),
        "profile_attachment_unknown" => (
            "in_use",
            "this profile's credential exists and its cluster could not be read; refusing to take it over",
        ),
        "controller_present" => (
            "controller_present",
            "an agent-sandbox controller or its CRDs already exist; mode new never replaces them",
        ),
        "controller_unknown" => (
            "controller_unknown",
            "the controller's state could not be proven (read failed, or the pinned release is not fully rolled out)",
        ),
        "controller_incompatible" => (
            "controller_incompatible",
            "the controller or its CRDs are not the pinned compatible release",
        ),
        "controller_absent" => (
            "mode_not_allowed",
            "mode existing needs a ready compatible controller; none is installed",
        ),
        "not_single_node" | "single_node_unknown" => (
            "not_single_node",
            "the runtime certifies a single-node cluster; this one is not, or its nodes could not be read",
        ),
        "image_store_kind" => ("image_store_unsupported", KIND_LIMIT),
        "image_store_k3s" => ("image_store_unsupported", K3S_LIMIT),
        _ => ("mode_not_allowed", "the mode is not allowed for this cluster"),
    };
    Err((reason, detail.to_string()))
}

// ---------------------------------------------------------------------------------------------
// Reads (kubectl get / version / config view only)
// ---------------------------------------------------------------------------------------------

/// `kind/name` as JSON (`Ok(None)` when absent), bounded by [`READ_TIMEOUT`].
fn get(kube: &Kube, ns: Option<&str>, kind: &str, name: &str) -> Result<Option<Value>, String> {
    let r = kube.call(
        ns,
        &["get", kind, name, "--ignore-not-found", "-o", "json"],
        None,
        READ_TIMEOUT,
    );
    if !r.ok() {
        return Err(r.err_text());
    }
    if r.stdout.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    serde_json::from_slice(&r.stdout)
        .map(Some)
        .map_err(|e| e.to_string())
}

/// [`get`] with `metadata.managedFields` included (kubectl hides them unless asked). Only used to
/// decide who wrote an object; the fields themselves are never printed.
fn get_with_managers(
    kube: &Kube,
    ns: Option<&str>,
    kind: &str,
    name: &str,
) -> Result<Option<Value>, String> {
    let r = kube.call(
        ns,
        &[
            "get",
            kind,
            name,
            "--ignore-not-found",
            "--show-managed-fields",
            "-o",
            "json",
        ],
        None,
        READ_TIMEOUT,
    );
    if !r.ok() {
        return Err(r.err_text());
    }
    if r.stdout.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    serde_json::from_slice(&r.stdout)
        .map(Some)
        .map_err(|e| e.to_string())
}

/// Every object of the pinned agent-sandbox manifest, as `(kubectl kind, name, namespace)`.
/// `cluster setup --mode new` only creates objects and first requires ALL of
/// these absent, not only the Deployment and the `sandboxes` CRD.
pub(crate) const CONTROLLER_FOOTPRINT: [(&str, &str, Option<&str>); 11] = [
    ("namespace", AGENT_SANDBOX_NAMESPACE, None),
    ("crd", "sandboxes.agents.x-k8s.io", None),
    ("crd", "sandboxclaims.extensions.agents.x-k8s.io", None),
    ("crd", "sandboxtemplates.extensions.agents.x-k8s.io", None),
    ("crd", "sandboxwarmpools.extensions.agents.x-k8s.io", None),
    ("clusterrole", "agent-sandbox-controller", None),
    ("clusterrole", "agent-sandbox-controller-extensions", None),
    ("clusterrolebinding", "agent-sandbox-controller", None),
    (
        "clusterrolebinding",
        "agent-sandbox-controller-extensions",
        None,
    ),
    (
        "serviceaccount",
        "agent-sandbox-controller",
        Some(AGENT_SANDBOX_NAMESPACE),
    ),
    (
        "deployment",
        "agent-sandbox-controller",
        Some(AGENT_SANDBOX_NAMESPACE),
    ),
];

/// The footprint objects that exist now (`kind/name`); `Err` when any read failed (unknown).
pub(crate) fn controller_footprint(kube: &Kube) -> Result<Vec<String>, String> {
    let mut present = Vec::new();
    for (kind, name, ns) in CONTROLLER_FOOTPRINT {
        if get(kube, ns, kind, name)?.is_some() {
            present.push(format!("{kind}/{name}"));
        }
    }
    Ok(present)
}

/// Do not send the worker credential over plaintext, through an explicit
/// proxy, or to a server that disables certificate checks. Reject embedded
/// credentials and query strings even when the displayed host looks local.
pub(super) fn trusted_transport(cluster: &Value) -> bool {
    let Some(server) = cluster.get("server").and_then(Value::as_str) else {
        return false;
    };
    server.starts_with("https://")
        && !server.contains(['@', '?', '#', '\\'])
        && !server.chars().any(char::is_whitespace)
        && sanitize_host(server).is_some()
        && cluster
            .get("insecure-skip-tls-verify")
            .is_none_or(|v| v == false)
        && cluster.get("proxy-url").is_none_or(|v| v == "")
}

/// Only a minified client config is checked here. No API request or
/// credential plugin may run until the desktop transport has been checked.
/// The desktop workflow uses the shared local image store. A managed cluster
/// is a planning target, even if the selected host answers over valid HTTPS.
fn desktop_context(view: &Value, server: &str) -> bool {
    let Some(host) = sanitize_host(server) else {
        return false;
    };
    let Some(authority) = host.strip_prefix("https://") else {
        return false;
    };
    let local = [
        "localhost",
        "127.0.0.1",
        "[::1]",
        "kubernetes.docker.internal",
    ]
    .into_iter()
    .any(|name| {
        let address = authority.to_ascii_lowercase();
        address == name
            || address
                .strip_prefix(name)
                .and_then(|s| s.strip_prefix(':'))
                .and_then(|p| p.parse::<u16>().ok())
                .is_some_and(|p| p > 0)
    });
    if !local
        || !view
            .get("clusters")
            .and_then(Value::as_array)
            .is_some_and(|c| c.len() == 1)
    {
        return false;
    }
    // Only static credentials are supported. An exec or OIDC provider
    // could otherwise run a program or contact an identity service.
    match view.get("users") {
        None | Some(Value::Null) => true,
        Some(Value::Array(users)) => users.iter().all(|entry| {
            entry
                .get("user")
                .and_then(Value::as_object)
                .is_some_and(|user| {
                    !user.contains_key("exec") && !user.contains_key("auth-provider")
                })
        }),
        _ => false,
    }
}

/// The server URL of `kube`'s context, from `config view --minify` (never `--raw`: credentials
/// stay redacted, only the connection settings are checked).
fn server_of(kube: &Kube, desktop: bool) -> Result<String, Fail> {
    let r = kube.call(
        None,
        &["config", "view", "--minify", "-o", "json"],
        None,
        READ_TIMEOUT,
    );
    if !r.ok() {
        return Err(Fail::Unreachable);
    }
    let v: Value = serde_json::from_slice(&r.stdout).map_err(|_| Fail::TargetUnreadable)?;
    let cluster = v
        .pointer("/clusters/0/cluster")
        .ok_or(Fail::TargetUnreadable)?;
    if !trusted_transport(cluster) {
        return Err(Fail::TargetUnreadable);
    }
    let server = cluster
        .get("server")
        .and_then(Value::as_str)
        .ok_or(Fail::TargetUnreadable)?;
    if desktop && !desktop_context(&v, server) {
        return Err(Fail::TargetUnreadable);
    }
    Ok(server.to_owned())
}

/// `(sanitised host, target fingerprint)` of the cluster `kube` names.
pub(crate) fn read_target(kube: &Kube) -> Result<(String, String), Fail> {
    target_for(kube, false)
}

fn target_for(kube: &Kube, desktop: bool) -> Result<(String, String), Fail> {
    let server = server_of(kube, desktop)?;
    if !kube.answers() {
        return Err(Fail::Unreachable);
    }
    let host = sanitize_host(&server).ok_or(Fail::TargetUnreadable)?;
    let uid = match get(kube, None, "namespace", "kube-system") {
        Ok(Some(ns)) => ns
            .pointer("/metadata/uid")
            .and_then(Value::as_str)
            .filter(|u| !u.is_empty())
            .map(str::to_string),
        _ => None,
    }
    .ok_or(Fail::TargetUnreadable)?;
    Ok((host, fingerprint(&server, &uid)))
}

/// Whether the cluster is one node, and that node's image store when it is known.
fn read_nodes(kube: &Kube) -> (Option<bool>, Option<cluster::ImageStore>) {
    let r = kube.call(None, &["get", "nodes", "-o", "json"], None, READ_TIMEOUT);
    if !r.ok() {
        return (None, None);
    }
    let v: Value = serde_json::from_slice(&r.stdout).unwrap_or_default();
    match v.get("items").and_then(Value::as_array).map(Vec::as_slice) {
        Some([node]) => (Some(true), store_of(node, nerdctl_builds)),
        Some(_) => (Some(false), None),
        None => (None, None),
    }
}

/// The node's image store, as `setup` classifies it. The builder is asked for only on k3s, the
/// one store it decides.
fn store_of(node: &Value, nerdctl: impl FnOnce() -> bool) -> Option<cluster::ImageStore> {
    match cluster::ImageStore::classify(node, false).ok()? {
        cluster::ImageStore::K3s if nerdctl() => Some(cluster::ImageStore::Shared),
        store => Some(store),
    }
}

fn nerdctl_builds() -> bool {
    crate::container_floor::runtime()
        .is_ok_and(|rt| rt.cli.file_name().is_some_and(|n| n == "nerdctl"))
}

/// The host of the daemon's own scoped credential (a local read of one non-secret field).
fn credential_host(kube: &Kube, own: &Path) -> Option<String> {
    if !std::fs::symlink_metadata(own).ok()?.is_file() {
        return None;
    }
    let engine = Kube {
        kubectl: kube.kubectl.clone(),
        kubeconfig: Some(own.to_path_buf()),
        desktop_revision: None,
        context: OWN_CONTEXT.to_string(),
        owner: kube.owner.clone(),
    };
    server_of(&engine, false)
        .ok()
        .and_then(|s| sanitize_host(&s))
}

/// Read-only inspection of the cluster `kube` names for the daemon whose home is `home`.
#[cfg(all(test, unix))]
fn inspect(kube: &Kube, home: &Path) -> Result<Inspection, Fail> {
    inspect_for(kube, home, false)
}

fn inspect_for(kube: &Kube, home: &Path, desktop: bool) -> Result<Inspection, Fail> {
    let (host, target) = target_for(kube, desktop)?;
    let owner = kube.owner.as_str();
    let dep = get_with_managers(
        kube,
        Some(AGENT_SANDBOX_NAMESPACE),
        "deployment",
        "agent-sandbox-controller",
    );
    let crd = get(kube, None, "crd", "sandboxes.agents.x-k8s.io");
    let (mut controller, found, manager) = controller_from(&dep, &crd);
    if controller == Controller::Absent {
        // No Deployment and no `sandboxes` CRD is not yet "absent": any other object of the
        // pinned manifest belongs to somebody, and `new` would collide with it.
        controller = match controller_footprint(kube) {
            Ok(p) if p.is_empty() => Controller::Absent,
            Ok(_) => Controller::Incompatible,
            Err(_) => Controller::Unknown,
        };
    }
    let namespace_name = daemon_namespace_name(owner);
    let namespace = namespace_from(&get(kube, None, "namespace", &namespace_name), owner);
    let reads: Vec<ObjectRead> = profile_cluster_objects(owner)
        .into_iter()
        .map(|(kind, name)| {
            let r = get(kube, None, &kind, &name);
            (kind, name, r)
        })
        .collect();
    let (objects, policy) = objects_from(&reads, owner);
    let own = own_kubeconfig(home);
    let credential_present = std::fs::symlink_metadata(&own).is_ok();
    let credential_same_cluster = if credential_present {
        credential_host(kube, &own).map(|h| h == host)
    } else {
        None
    };
    let (single_node, image_store) = read_nodes(kube);
    Ok(Inspection {
        host,
        context: kube.context.clone(),
        target,
        controller,
        found,
        manager,
        namespace_name,
        namespace,
        single_node,
        image_store,
        credential_present,
        credential_same_cluster,
        policy,
        objects,
    })
}

impl Inspection {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "schema": INSPECT_SCHEMA,
            "ok": true,
            "host": self.host,
            "context": self.context,
            "target": self.target,
            "controller": {
                "state": self.controller.as_str(),
                "pinned": AGENT_SANDBOX_VERSION,
                "found": self.found,
                "manager": self.manager,
            },
            "namespace": {"name": self.namespace_name, "state": self.namespace.as_str()},
            "singleNode": self.single_node,
            "imageStore": {
                "state": match self.image_store {
                    Some(cluster::ImageStore::Shared) => "shared",
                    Some(cluster::ImageStore::Kind { .. }) => "kind",
                    Some(cluster::ImageStore::K3s) => "k3s",
                    None => "unknown",
                },
                "setupLimit": match self.image_store {
                    Some(cluster::ImageStore::Kind { .. }) => Some(KIND_LIMIT),
                    Some(cluster::ImageStore::K3s) => Some(K3S_LIMIT),
                    _ => None,
                },
            },
            "scopedCredential": {
                "present": self.credential_present,
                "sameCluster": self.credential_same_cluster,
            },
            "admission": {"policy": self.policy.as_str()},
            "profileObjects": self.objects.as_str(),
            "allowedModes": allowed_modes(self),
            "reasons": reasons(self),
        })
    }
}

fn failure_json(schema: &str, reason: &str, detail: &str) -> Value {
    json!({"schema": schema, "ok": false, "reason": reason, "detail": detail})
}

/// `cluster inspect`: exit 0 inspected, 4 unreachable or unknown context (2 = usage, in `cli`).
pub(crate) fn inspect_main(kube: &Kube, home: &Path, desktop: bool) -> i32 {
    match inspect_for(kube, home, desktop) {
        Ok(i) => {
            println!("{}", i.to_json());
            0
        }
        Err(f) => {
            let failure = SetupFail::from_read(kube, f);
            println!(
                "{}",
                failure_json(INSPECT_SCHEMA, failure.reason, &failure.detail)
            );
            4
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Setup
// ---------------------------------------------------------------------------------------------

/// A write phase of a setup, in order. `existing` has no `Controller` step and its profile step
/// never forces conflicts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Controller,
    Profile,
    Credential,
    Proofs,
}

pub(crate) fn steps(mode: Mode) -> Vec<Step> {
    let profile = Step::Profile;
    match mode {
        Mode::New => vec![Step::Controller, profile, Step::Credential, Step::Proofs],
        Mode::Existing => vec![profile, Step::Credential, Step::Proofs],
    }
}

/// One object this run decided to create (it did not exist, per a read made just before).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Created {
    /// Bound only after an exclusive create returned an object UID.
    pub(crate) uid: Option<String>,
    pub(crate) kind: String,
    pub(crate) name: String,
    pub(crate) namespace: Option<String>,
}

/// The objects THIS run created. Rollback deletes these and nothing else: never the controller,
/// the CRDs, a pre-existing object, or an object whose owner label is not this daemon's.
#[derive(Debug, Default)]
pub(crate) struct Ledger {
    pub(crate) planned: Vec<Created>,
    pub(crate) skipped: Vec<String>,
}

// Reviewed setup must never force-apply policy in an existing namespace.
// The normal daemon reconciles its own policy separately after setup.
fn setup_docs(owner: &str) -> Vec<Value> {
    let mut docs = cluster::install_docs(owner);
    docs.push(super::render::default_deny(
        &daemon_namespace_name(owner),
        owner,
    ));
    docs
}

fn matches_deny(policy: &Value, owner: &str) -> bool {
    let expected = super::render::default_deny(&daemon_namespace_name(owner), owner);
    is_owned_by(policy, owner)
        && doc_key(policy) == doc_key(&expected)
        && policy.pointer("/metadata/deletionTimestamp").is_none()
        && policy.get("spec") == expected.get("spec")
}

impl Ledger {
    /// Read each profile document now: absent = this run will create it; present and ours =
    /// skipped (never rolled back); anything else = `Err` (fail closed, nothing written).
    pub(crate) fn plan(kube: &Kube) -> Result<Ledger, SetupFail> {
        let mut l = Ledger::default();
        for d in setup_docs(&kube.owner) {
            let Some((kind, name, ns)) = doc_key(&d) else {
                return Err(SetupFail::new(
                    "object_unknown",
                    "a profile document has no kind or name",
                ));
            };
            match get(kube, ns.as_deref(), &kind, &name) {
                Err(_) => {
                    return Err(SetupFail::new(
                        "object_unknown",
                        format!("{kind}/{name} could not be read"),
                    ))
                }
                Ok(None) => l.planned.push(Created {
                    uid: None,
                    kind,
                    name,
                    namespace: ns,
                }),
                Ok(Some(o)) if kind == "networkpolicy" && !matches_deny(&o, &kube.owner) => {
                    return Err(SetupFail::new(
                        "object_foreign",
                        "the namespace already has a different default-deny policy",
                    ))
                }
                Ok(Some(o)) if is_owned_by(&o, &kube.owner) => {
                    l.skipped.push(format!("{kind}/{name}"))
                }
                Ok(Some(_)) => {
                    return Err(SetupFail::new(
                        "object_foreign",
                        format!("{kind}/{name} exists and is not this daemon's"),
                    ))
                }
            }
        }
        Ok(l)
    }

    /// Use CREATE, never APPLY. A resource that appeared after inspection belongs
    /// to somebody else even if it has this profile's name and manager.
    fn create_profile(&mut self, kube: &Kube, target: &str) -> Result<(), SetupFail> {
        let docs = setup_docs(&kube.owner);
        for entry in &mut self.planned {
            let doc = docs
                .iter()
                .find(|doc| {
                    doc_key(doc).is_some_and(|(kind, name, ns)| {
                        entry.kind == kind && entry.name == name && entry.namespace == ns
                    })
                })
                .ok_or_else(|| SetupFail::new("object_unknown", "unexpected profile object"))?;
            recheck_target(kube, target)?;
            let what = format!("{}/{}", entry.kind, entry.name);
            entry.uid = Some(create_exclusive(kube, doc, &what)?);
        }
        Ok(())
    }

    /// Remove individual creations, newest first. A namespace UID proves
    /// nothing about concurrent additions to it. A namespace delete would
    /// also erase those resources, so keep it and report it for review.
    fn rollback(&self, kube: &Kube, still_same: impl Fn() -> bool) -> Vec<String> {
        let mut left = Vec::new();
        for c in self.planned.iter().rev().filter(|item| item.uid.is_some()) {
            if c.kind == "namespace" || !still_same() || delete_created(kube, c).is_err() {
                left.push(format!("{}/{}", c.kind, c.name));
            }
        }
        left
    }

    fn created_names(&self) -> Vec<String> {
        self.planned
            .iter()
            .filter(|c| c.uid.is_some())
            .map(|c| format!("{}/{}", c.kind, c.name))
            .collect()
    }
}

fn create_exclusive(kube: &Kube, doc: &Value, what: &str) -> Result<String, SetupFail> {
    let body = serde_json::to_vec(doc)
        .map_err(|_| SetupFail::new("object_unknown", "unreadable profile document"))?;
    let r = kube.call(
        doc.pointer("/metadata/namespace").and_then(Value::as_str),
        &[
            "create",
            "--field-manager",
            MANAGED_BY,
            "-f",
            "-",
            "-o",
            "json",
        ],
        Some(&body),
        CALL_TIMEOUT,
    );
    let obj = serde_json::from_slice::<Value>(&r.stdout).ok();
    let uid = obj
        .as_ref()
        .filter(|o| r.ok() && is_owned_by(o, &kube.owner) && doc_key(o) == doc_key(doc))
        .and_then(|o| o.pointer("/metadata/uid"))
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty());
    let Some(uid) = uid else {
        // A timeout can follow a successful server-side create. Leave
        // that unconfirmed object for review. No UID means no delete.
        return Err(SetupFail {
            reason: "setup_failed_profile",
            detail: "a profile object could not be created exclusively".into(),
            left: vec![what.to_owned()],
        });
    };
    Ok(uid.to_owned())
}

/// The scoped engine runs the proof. It may create a disposable pod, but
/// never adopt, apply over or delete a pod left by another invocation.
pub(super) fn with_setup_probe<T>(
    kube: &Kube,
    target: &str,
    doc: &Value,
    left: &mut Vec<String>,
    read: impl FnOnce(&str) -> Result<T, String>,
) -> Result<T, String> {
    let ns = daemon_namespace_name(&kube.owner);
    let (kind, name, namespace) = doc_key(doc).ok_or("missing probe identity")?;
    if kind != "pod"
        || namespace.as_deref() != Some(ns.as_str())
        || !name.starts_with("pids-probe-")
        || !is_owned_by(doc, &kube.owner)
    {
        return Err("unexpected probe identity".into());
    }
    let check = || recheck_target(kube, target).map_err(|f| f.detail);
    check()?;
    let deny = get(kube, Some(&ns), "networkpolicy", "default-deny")?;
    if !deny.as_ref().is_some_and(|v| matches_deny(v, &kube.owner)) {
        return Err("the reviewed default-deny policy is missing or has changed".into());
    }
    check()?;
    // A timeout might follow a successful create. Record even an
    // unconfirmed pod for review until its UID-bound removal succeeds.
    left.push(format!("pod/{name}"));
    let uid = create_exclusive(kube, doc, &format!("pod/{name}")).map_err(|f| f.detail)?;
    let result = read(&uid);
    check()?;
    delete_created(
        kube,
        &Created {
            kind,
            name,
            namespace,
            uid: Some(uid),
        },
    )?;
    left.pop();
    result
}

/// The delete path of an object kind the profile writes (`None` = not a kind this setup writes,
/// so nothing is deleted).
fn raw_path(kind: &str, name: &str, ns: Option<&str>) -> Option<String> {
    let rbac = "/apis/rbac.authorization.k8s.io/v1";
    let adm = "/apis/admissionregistration.k8s.io/v1";
    Some(match (kind, ns) {
        ("networkpolicy", Some(n)) => {
            format!("/apis/networking.k8s.io/v1/namespaces/{n}/networkpolicies/{name}")
        }
        ("pod", Some(n)) => format!("/api/v1/namespaces/{n}/pods/{name}"),
        ("serviceaccount", Some(n)) => format!("/api/v1/namespaces/{n}/serviceaccounts/{name}"),
        ("rolebinding", Some(n)) => format!("{rbac}/namespaces/{n}/rolebindings/{name}"),
        ("clusterrole", None) => format!("{rbac}/clusterroles/{name}"),
        ("clusterrolebinding", None) => format!("{rbac}/clusterrolebindings/{name}"),
        ("validatingadmissionpolicy", None) => {
            format!("{adm}/validatingadmissionpolicies/{name}")
        }
        ("validatingadmissionpolicybinding", None) => {
            format!("{adm}/validatingadmissionpolicybindings/{name}")
        }
        _ => return None,
    })
}

/// Whether every field manager on `obj` is this tool's: an object another party created and our
/// apply merely adopted (labels added to it) has a foreign manager and is NOT ours to delete.
/// Missing or empty `managedFields` is "not proven".
pub(crate) fn written_only_by_us(obj: &Value) -> bool {
    obj.pointer("/metadata/managedFields")
        .and_then(Value::as_array)
        .is_some_and(|f| {
            !f.is_empty()
                && f.iter()
                    .all(|m| m.get("manager").and_then(Value::as_str) == Some(MANAGED_BY))
        })
}

/// Delete one object of the ledger, and only if it is provably what this run created: it carries
/// this daemon's owner label AND was written only by this tool, and the delete itself is bound to
/// the original UID and current resource version. A replacement or later edit blocks the delete.
fn delete_created(kube: &Kube, c: &Created) -> Result<(), String> {
    let what = format!("{}/{}", c.kind, c.name);
    let ns = c.namespace.as_deref();
    let Some(path) = raw_path(&c.kind, &c.name, ns) else {
        return Err(format!("{what}: no delete path; not deleted"));
    };
    let Some(mut obj) = get_with_managers(kube, ns, &c.kind, &c.name)? else {
        return Ok(());
    };
    // Kubelet writes the disposable probe's status. Still require proof
    // of exclusive authorship of the pod itself, and its exact create UID.
    if c.kind == "pod" {
        if let Some(fields) = obj
            .pointer_mut("/metadata/managedFields")
            .and_then(Value::as_array_mut)
        {
            fields.retain(|m| m["subresource"] != "status");
        }
    }
    if !is_owned_by(&obj, &kube.owner) || !written_only_by_us(&obj) {
        return Err(format!(
            "{what} is not provably created by this run; not deleted"
        ));
    }
    let uid = obj
        .pointer("/metadata/uid")
        .and_then(Value::as_str)
        .ok_or("the object has no uid")?
        .to_string();
    if c.uid.as_deref() != Some(uid.as_str()) {
        return Err(format!("{what} was replaced after setup; not deleted"));
    }
    let mut guard = json!({"uid":uid});
    if let Some(rv) = obj
        .pointer("/metadata/resourceVersion")
        .and_then(Value::as_str)
    {
        guard["resourceVersion"] = json!(rv);
    }
    let body = serde_json::to_vec(&json!({
        "apiVersion": "v1", "kind": "DeleteOptions", "preconditions": guard
    }))
    .map_err(|e| e.to_string())?;
    let r = kube.call(
        None,
        &["delete", "--raw", &path, "-f", "-"],
        Some(&body),
        CALL_TIMEOUT,
    );
    if !r.ok() {
        let e = r.err_text();
        if e.contains("NotFound") || e.contains("not found") {
            return Ok(());
        }
        return Err(e);
    }
    Ok(())
}

/// A failed or refused setup.
#[derive(Debug)]
pub(crate) struct SetupFail {
    pub(crate) reason: &'static str,
    pub(crate) detail: String,
    /// Things this run created and could not remove, or deliberately left (the controller).
    pub(crate) left: Vec<String>,
}

impl SetupFail {
    fn changed_source() -> Self {
        Self::new(
            "configuration_changed",
            "the reviewed administrator configuration changed",
        )
    }
    fn from_read(kube: &Kube, failure: Fail) -> Self {
        if kube.source_matches() {
            Self::new(failure.code(), failure.detail())
        } else {
            Self::changed_source()
        }
    }
    fn new(reason: &'static str, detail: impl Into<String>) -> SetupFail {
        SetupFail {
            reason,
            detail: detail.into(),
            left: Vec::new(),
        }
    }
    fn exit(&self) -> i32 {
        // Anything left behind means writes began: that is a failure (1), not a refusal (3).
        // Report the failed stage even when rollback removed every object.
        if self.reason.starts_with("setup_failed") || !self.left.is_empty() {
            1
        } else {
            3
        }
    }
    fn to_json(&self) -> Value {
        let mut v = failure_json(SETUP_SCHEMA, self.reason, &self.detail);
        if !self.left.is_empty() {
            v["left"] = json!(self.left);
        }
        v
    }
}

/// A lock file in the profile dir: one setup per profile at a time (`in_use`). A lock left by a
/// crashed run must be removed by hand, which is the fail-closed side.
#[derive(Debug)]
struct Lock(PathBuf);

impl Lock {
    fn take(home: &Path) -> Result<Lock, SetupFail> {
        let dir = home.join("k8s");
        if std::fs::symlink_metadata(&dir).is_ok_and(|m| !m.file_type().is_dir()) {
            return Err(SetupFail::new(
                "profile_unusable",
                "the profile's k8s entry is not a directory (a link is refused)",
            ));
        }
        std::fs::create_dir_all(&dir).map_err(|_| {
            SetupFail::new("profile_unusable", "the profile directory is not writable")
        })?;
        let path = dir.join(".setup.lock");
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => Ok(Lock(path)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(SetupFail::new(
                "in_use",
                "another setup holds this profile's lock (remove k8s/.setup.lock if none is running)",
            )),
            Err(_) => Err(SetupFail::new(
                "profile_unusable",
                "the profile lock could not be created",
            )),
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Inspect again and require the same target and an allowed mode.
fn check_now(
    kube: &Kube,
    home: &Path,
    mode: Mode,
    target: &str,
    reviewed: Option<Namespace>,
) -> Result<Inspection, SetupFail> {
    if !kube.source_matches() {
        return Err(SetupFail::changed_source());
    }
    let i =
        inspect_for(kube, home, reviewed.is_some()).map_err(|f| SetupFail::from_read(kube, f))?;
    if i.target != target {
        return Err(SetupFail::new(
            "target_changed",
            "the cluster is not the one that was inspected (its identity changed)",
        ));
    }
    if reviewed.is_some_and(|expected| expected != i.namespace) {
        return Err(SetupFail::new(
            "namespace_changed",
            "the reviewed namespace changed. Check the context again",
        ));
    }
    decide(mode, &i).map_err(|(r, d)| SetupFail::new(r, d))?;
    Ok(i)
}

/// Only the target (two cheap reads): the cluster must still be the inspected one.
pub(super) fn recheck_target(kube: &Kube, target: &str) -> Result<(), SetupFail> {
    match read_target(kube) {
        Ok((_, t)) if t == target => Ok(()),
        Ok(_) => Err(SetupFail::new(
            "target_changed",
            "the cluster changed while setup was running",
        )),
        Err(f) => Err(SetupFail::from_read(kube, f)),
    }
}

/// The whole setup against `kube` (the ADMIN context). Returns the exit code and the one JSON
/// object to print.
pub(crate) fn setup_with(
    kube: &Kube,
    home: &Path,
    mode: Mode,
    target: Option<&str>,
    prepare_image: bool,
    reviewed: Option<Namespace>,
) -> (i32, Value) {
    match run_setup(
        kube,
        home,
        mode,
        target,
        reviewed,
        || prepare_floor(kube, prepare_image),
        |path, target, left| prove(home, path, target, left),
    ) {
        Ok(v) => (0, v),
        Err(f) => (f.exit(), f.to_json()),
    }
}

fn run_setup(
    kube: &Kube,
    home: &Path,
    mode: Mode,
    target: Option<&str>,
    reviewed: Option<Namespace>,
    prepare: impl FnOnce() -> Result<bool, SetupFail>,
    runtime_proof: impl Fn(&Path, &str, &mut Vec<String>) -> Result<(), String>,
) -> Result<Value, SetupFail> {
    // No silent target: the caller names the cluster it inspected.
    let target = target.ok_or_else(|| {
        SetupFail::new(
            "target_missing",
            "--target is required: run `cluster inspect` and pass its target",
        )
    })?;
    // Read-only pre-check first, so a refusal leaves nothing on disk.
    check_now(kube, home, mode, target, reviewed)?;
    // The lock, then the SAME inspection again immediately before any write.
    let _lock = Lock::take(home)?;
    let before = check_now(kube, home, mode, target, reviewed)?;
    // Host strings cannot distinguish two clusters behind one proxy or
    // a recreated cluster on the same port. Recheck the existing credential's
    // full target before resuming. The Studio entry point permits fresh profiles only.
    if before.credential_present {
        let engine = Kube {
            kubectl: kube.kubectl.clone(),
            kubeconfig: Some(own_kubeconfig(home)),
            desktop_revision: None,
            context: OWN_CONTEXT.to_string(),
            owner: kube.owner.clone(),
        };
        recheck_target(&engine, target).map_err(|_| {
            SetupFail::new(
                "in_use",
                "the existing profile could not prove it belongs to this cluster",
            )
        })?;
    }
    let mut ledger = Ledger::plan(kube)?;
    // The daemon may renew its own credential at any time. Reviewed
    // setup never overwrites, restores or removes a pre-existing file.
    let keep_credential = before.credential_present;
    if keep_credential && !credential_works(kube, home) {
        return Err(SetupFail::new(
            "in_use",
            "the profile already has a credential that needs attention",
        ));
    }
    let prepared = prepare()?;
    let mut controller = "untouched";
    let mut left: Vec<String> = Vec::new();
    if prepared {
        left.push("local worker image".into());
    }
    let mut staged: Option<cluster::StagedCredential> = None;

    // Undo what THIS run did. Nothing is deleted unless the cluster is still the inspected one:
    // the same names on another cluster (a switched context) are not ours to remove.
    let fail = |ledger: &Ledger,
                mut left: Vec<String>,
                reason: &'static str,
                detail: String|
     -> SetupFail {
        left.extend(rollback_on_target(kube, ledger, target));
        SetupFail {
            reason,
            detail,
            left,
        }
    };

    for step in steps(mode) {
        match step {
            Step::Controller => {
                if let Err(f) = recheck_target(kube, target) {
                    return Err(SetupFail { left, ..f });
                }
                // Immediately before creating the controller: not one object of it may
                // exist (somebody else's controller, CRD or role installed since the check).
                match controller_footprint(kube) {
                    Ok(p) if p.is_empty() => {}
                    Ok(_) => {
                        return Err(SetupFail { left, ..SetupFail::new("controller_present", "objects of the agent-sandbox manifest appeared; mode new never replaces them") });
                    }
                    Err(_) => {
                        return Err(SetupFail {
                            left,
                            ..SetupFail::new(
                                "controller_unknown",
                                "the controller's objects could not be read",
                            )
                        });
                    }
                }
                // The controller is shared and is never rolled back, even though this run
                // installed it: removing CRDs would delete every Sandbox on the cluster.
                if let Err(e) = cluster::create_controller(kube) {
                    eprintln!("wicked-core cluster setup: {e}");
                    left.push("agent-sandbox controller".into());
                    return Err(SetupFail {
                        reason: "setup_failed_controller",
                        detail: "the controller did not install".into(),
                        left,
                    });
                }
                controller = "installed";
                left.push("agent-sandbox controller".into());
            }
            Step::Profile => {
                if let Err(f) = recheck_target(kube, target) {
                    return Err(SetupFail {
                        left: left.clone(),
                        ..f
                    });
                }
                if let Err(f) = ledger.create_profile(kube, target) {
                    left.extend(f.left);
                    return Err(fail(&ledger, left, f.reason, f.detail));
                }
            }
            Step::Credential => {
                if let Err(f) = recheck_target(kube, target) {
                    return Err(fail(&ledger, left, f.reason, f.detail));
                }
                if keep_credential {
                    continue;
                }
                match cluster::stage_credential(kube, home, Some(target)) {
                    Ok(cred) => staged = Some(cred),
                    Err(e) => {
                        eprintln!("wicked-core cluster setup: {e}");
                        return Err(fail(
                            &ledger,
                            left,
                            "setup_failed_credential",
                            "the scoped credential was not issued".into(),
                        ));
                    }
                }
            }
            Step::Proofs => {
                if let Err(f) = recheck_target(kube, target) {
                    return Err(fail(&ledger, left, f.reason, f.detail));
                }
                let own = own_kubeconfig(home);
                let path = staged.as_ref().map_or(own.as_path(), |c| c.0.as_path());
                if let Err(e) = runtime_proof(path, target, &mut left) {
                    eprintln!("wicked-core cluster setup: {e}");
                    return Err(fail(
                        &ledger,
                        left,
                        "setup_failed_verification",
                        "the cluster did not pass the runtime checks (pids limit, network policy, image)"
                            .into(),
                    ));
                }
            }
        }
    }

    if let Some(credential) = staged {
        if let Err(f) = recheck_target(kube, target) {
            return Err(fail(&ledger, left, f.reason, f.detail));
        }
        if credential.publish(home).is_err() {
            return Err(fail(
                &ledger,
                left,
                "in_use",
                "could not save the scoped credential without replacing an existing file".into(),
            ));
        }
    }

    let mut created = ledger.created_names();
    if prepared {
        created.insert(0, "local worker image".into());
    }
    let mut skipped = ledger.skipped.clone();
    if mode == Mode::New {
        created.insert(0, "agent-sandbox controller".into());
    }
    if !keep_credential {
        created.push("scoped credential".into());
    } else {
        skipped.push("scoped credential".into());
    }
    Ok(json!({
        "schema": SETUP_SCHEMA,
        "ok": true,
        "mode": mode.as_str(),
        "target": target,
        "created": created,
        "skipped": skipped,
        "controller": controller,
    }))
}

/// [`Ledger::rollback`], but only while the cluster is still the inspected one; otherwise nothing
/// is deleted and everything this run meant to create is reported as left.
pub(crate) fn rollback_on_target(kube: &Kube, ledger: &Ledger, target: &str) -> Vec<String> {
    ledger.rollback(kube, || recheck_target(kube, target).is_ok())
}

/// Whether the daemon's existing credential works now: the engine account's unlabelled write is
/// refused BY THE ADMISSION POLICY (the same proof the credential is issued under). Any other
/// answer (expired token, wrong cluster, no policy) is "does not work".
fn credential_works(kube: &Kube, home: &Path) -> bool {
    let engine = Kube {
        kubectl: kube.kubectl.clone(),
        kubeconfig: Some(own_kubeconfig(home)),
        desktop_revision: None,
        context: OWN_CONTEXT.to_string(),
        owner: kube.owner.clone(),
    };
    cluster::admission_enforced(&engine).is_ok()
}

/// Check the builder before touching cluster resources. A transfer to a
/// separate kind/k3s image store is not part of reviewed setup. A local
/// build needs an explicit opt-in because it can fetch dependencies.
fn prepare_floor(kube: &Kube, allow_build: bool) -> Result<bool, SetupFail> {
    let rt = crate::container_floor::runtime().map_err(|_| {
        SetupFail::new(
            "builder_unavailable",
            "a running local image builder is required",
        )
    })?;
    let node = cluster::single_node(kube, &rt).map_err(|_| {
        SetupFail::new(
            "image_store_unsupported",
            "could not verify a shared image store",
        )
    })?;
    if node.store != cluster::ImageStore::Shared {
        return Err(SetupFail::new(
            "image_store_unsupported",
            "the worker and builder must share their image store",
        ));
    }
    let floor = crate::container_floor::floor_image_tag();
    if crate::container_floor::image_present(&rt, &floor) {
        return Ok(false);
    }
    if !allow_build {
        return Err(SetupFail::new(
            "image_missing",
            "prepare the worker image first or opt in with --prepare-image",
        ));
    }
    crate::container_floor::ensure_floor_image(&rt).map_err(|_| {
        SetupFail::new(
            "image_build_failed",
            "the local worker image could not be prepared",
        )
    })?;
    Ok(true)
}

/// The cluster's own proof that it can hold seats, run on the credential just written: the same
/// checks `cluster install` ends with (pids limit, enforced NetworkPolicy, floor image).
fn prove(home: &Path, path: &Path, target: &str, left: &mut Vec<String>) -> Result<(), String> {
    let engine = super::resolve_settings(
        home,
        std::env::var(super::KUBECTL_ENV).ok().as_deref(),
        Some(&path.to_string_lossy()),
        Some(OWN_CONTEXT),
        std::env::var_os("HOME").map(PathBuf::from).as_deref(),
        crate::validator::find_on_path,
    )
    .map_err(|(_, e)| e)?;
    let rt = crate::container_floor::runtime()
        .map_err(|w| format!("an image builder is required: {}", w.describe()))?;
    let floor = crate::container_floor::floor_image_tag();
    if !crate::container_floor::image_present(&rt, &floor) {
        return Err("the prepared worker image is no longer available".into());
    }
    cluster::probe_limits(&engine, &floor, Some((target, left)))
        .map(|_| ())
        .map_err(|(why, e)| format!("{}: {e}", why.as_str()))
}

/// `cluster setup` entry: resolves the admin context, runs [`setup_with`], prints the JSON.
pub(crate) fn setup_main(a: &Args, admin: Result<Kube, String>, home: &Path) -> i32 {
    let Some(mode) = a.mode.as_deref().and_then(Mode::parse) else {
        eprintln!("{}", super::cli::USAGE);
        return 2;
    };
    let kube = match admin {
        Ok(k) => k,
        Err(e) => {
            eprintln!("wicked-core cluster setup: {e}");
            // A missing target is reported first, so a caller sees the cheaper mistake.
            let f = if a.target.is_none() {
                SetupFail::new("target_missing", "--target is required")
            } else {
                SetupFail::new("unreachable", Fail::Unreachable.detail())
            };
            println!("{}", f.to_json());
            return 3;
        }
    };
    let (rc, v) = setup_with(
        &kube,
        home,
        mode,
        a.target.as_deref(),
        a.prepare_image,
        a.desktop_namespace,
    );
    println!("{v}");
    rc
}

#[cfg(test)]
mod tests;
