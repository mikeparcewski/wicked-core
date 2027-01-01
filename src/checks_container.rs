//! The repository checks floor on Kubernetes pods ([`crate::k8s::floor`]).
//!
//! Each floor side runs in a fresh pod in the run's namespace. The engine streams a verified
//! copy of the pinned tree into it, executes checks through `kubectl exec`, and verifies the
//! tree after each check. Copies are converted as a checkout of that tree converts: its own
//! `.gitattributes` text/eol rules and the source repository's `core.autocrlf`/`eol`, with no
//! filter driver, hook, or host configuration. Conversion needs git >= 2.40 (`--attr-source`);
//! older git writes raw blobs, as the host floor export does. The pod's rc file must agree with
//! the command's exit status.
//! Each side carries a private `.git`: HEAD names its copied snapshot, `origin/<default>` names
//! the run base, and no other history is exported. If rebuilding `.git` fails, the tree still
//! runs and the engine logs the failed step. Host hooks and repository configuration are never
//! copied.
//!
//! Fill pods prepare dependency caches on claims in the run's namespace; checks run offline
//! with a read-only root and a memory cap. OOM kills are infrastructure failures, never
//! failures of the change. Cache keys, tree serialization, and floor reports live here.
//!
//! The container CLI builds the checks image; the engine loads it into the node's image store
//! before use (`imagePullPolicy: Never`). Install the local Rancher Desktop or Docker Desktop Kubernetes
//! cluster once with `wicked-core cluster install --admin-context <ctx> --home <state home>`.
//!
//! [`RUNNER_ENV`] selects `auto|container|sandbox`: auto tries pods on macOS, with the host
//! sandbox as fallback; Linux auto keeps bwrap. Explicit container mode fails closed.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use wicked_apps_core::HardenedCommand;

use crate::container_floor::{output_within, Runtime};
use crate::draft_render::sha256_hex;
use crate::repo_checks::{RepoCheck, Tree, NPM_LOCKLESS};

/// Which floor runs the checks: `auto` (default), `container` or `sandbox`.
pub(crate) const RUNNER_ENV: &str = "WICKED_FLOOR_RUNNER";
/// The floor container's memory cap (a runtime size: `6g`, `8192m`); default [`DEFAULT_MEMORY`].
pub(crate) const MEMORY_ENV: &str = "WICKED_FLOOR_MEMORY";
/// Set to `container` inside the floor container, so a check can tell where it runs.
pub(crate) const MARKER_ENV: &str = "WICKED_CHECKS_FLOOR";
/// The checks floor image, built by the engine from this file alone.
pub(crate) const DOCKERFILE: &str = include_str!("../containers/checks/node22-rust.Dockerfile");
/// The default memory cap.
pub(crate) const DEFAULT_MEMORY: &str = "6g";
/// The disclosure every container floor report carries.
pub(crate) const PLATFORM_SCOPE: &str = "the checks ran in a Linux container with no network: \
     macOS-only code paths did not run here, and tests that need an OS write boundary or the \
     network inside the floor leave themselves out (WICKED_CHECKS_FLOOR=container); the \
     repository's CI covers them on its own platforms; built with the floor's pinned Rust \
     toolchain; a repository rust-toolchain file is not applied";

const HOME: &str = "/home/floor";
const TARGET_DIR: &str = "/wicked/target";
const CARGO_HOME_DIR: &str = "/wicked/cargo-home";
const FILL_DIR: &str = "/wicked/vol";
const CARGO_HOME_VOLUME: &str = "wfloor-cargo-home";
/// (core#2109) An acceptance pod's own cargo target (in memory, charged to its cap): never the
/// run leaf's claim.
const ACCEPT_TARGET_SIZE: &str = "2Gi";
/// Admission maxima shared by allocation and the run's ResourceQuota.
pub(crate) const MAX_TARGET_LEAVES: usize = 16;
pub(crate) const TARGET_CLAIMS_PER_LEAF: u64 = 2;
pub(crate) const TARGET_CLAIM_GI: u64 = 64;
pub(crate) const CARGO_HOME_CLAIM_GI: u64 = 32;
pub(crate) const MAX_DEPENDENCY_CLAIMS: u64 = 32;
pub(crate) const DEPENDENCY_CLAIM_GI: u64 = 16;
const DEPENDENCY_PREFIX: &str = "wfloor-nm-";
const COMPLETE: &str = ".wicked-complete";
pub(crate) const NESTED_TAR: &str = ".wicked-nested.tar";
const INSTALL_LOG: &str = ".wicked-install.log";
/// The install every `node_modules` volume is filled with, whatever argv the repository detected:
/// a fixed, trusted command (a repository argv like `--ignore-scripts=false` never reaches it).
const NPM_FILL: &[&str] = &["npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund"];
/// (core#2159) How the engine makes the lockfile of a package dir whose tree has a `package.json`,
/// the acceptance floor's `npm ci` and no lockfile (a generated project), in a pod with the
/// network. npm reads package metadata; it may also download and unpack, without running them,
/// packages that bundle dependencies or ship a shrinkwrap, and URL tarball dependencies. No
/// lifecycle script runs, and git is refused before any fetch (`--allow-git=none`, also pinned in
/// [`RESOLVE_ENV`]): a git dependency's `prepare` is never reached. The lockfile is the engine's:
/// vetted like a tree's own, then copied into the fill's tree only.
const NPM_RESOLVE: &[&str] = &[
    "npm",
    "install",
    "--package-lock-only",
    "--ignore-scripts",
    "--allow-git=none",
    "--no-audit",
    "--no-fund",
];
/// The resolve's npm settings, over any the repository's `.npmrc` names (environment values win):
/// scripts off, git refused and its binary `/bin/false`, the programs npm may start pinned to the
/// image's own, child `NODE_OPTIONS` fixed (an empty value would not override), and the lockfile
/// written whatever `save` / `package-lock` say.
const RESOLVE_ENV: &[(&str, &str)] = &[
    ("npm_config_ignore_scripts", "true"),
    ("npm_config_allow_git", "none"),
    ("npm_config_git", "/bin/false"),
    ("npm_config_script_shell", "/bin/sh"),
    ("npm_config_shell", "/bin/sh"),
    ("npm_config_node_options", "--no-deprecation"),
    ("npm_config_save", "true"),
    ("npm_config_package_lock", "true"),
];
/// The lines around the lockfile a resolve prints.
const LOCK_MARK: &str = "WICKED-LOCK";
const LOCK_END: &str = "WICKED-LOCK-END";
/// No cargo bin dir (it holds only rustup's proxies): the image links the pinned toolchain's own
/// binaries into the default PATH, so a repository's `rust-toolchain` file is never applied.
pub(crate) const PATH_IN: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const PROBE: Duration = Duration::from_secs(15);
const START: Duration = Duration::from_secs(120);
const COPY: Duration = Duration::from_secs(300);
const VERIFY: Duration = Duration::from_secs(120);
const FILL: Duration = crate::repo_checks::INSTALL_TIMEOUT;
const REAP: Duration = Duration::from_secs(20);
/// A changed file's mtime is stamped this far past the copy, so it is later than any build an
/// earlier copy of the leaf could have run (the VM's clock may trail the host's a little).
const MTIME_MARGIN_S: u64 = 2;
/// Refuse oversized git metadata before reading it into the copy-in archive.
const FLOOR_GIT_BYTES: u64 = 256 * 1024 * 1024;

type GitFiles = Vec<(String, u32, Vec<u8>)>;

/// The operator's choice of floor ([`RUNNER_ENV`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Auto,
    Container,
    Sandbox,
}

/// Parse [`RUNNER_ENV`]. Unset or empty is `auto`; an unknown value is an error (a typo must not
/// silently pick a floor).
pub(crate) fn mode_from(v: Option<&str>) -> Result<Mode, String> {
    match v.map(str::trim).unwrap_or("") {
        "" | "auto" => Ok(Mode::Auto),
        "container" => Ok(Mode::Container),
        "sandbox" | "host" => Ok(Mode::Sandbox),
        other => Err(format!(
            "{RUNNER_ENV}={other} is not one of auto, container, sandbox"
        )),
    }
}

/// The floor mode for this process. This crate's own unit tests run the host floor unless a test
/// asks for the container (`test_seam`), and so does any test binary that armed the hermetic emit
/// spool (every integration test of this crate does) unless [`RUNNER_ENV`] is set: the floor
/// tests are about the floor's decisions, not the runtime, and a developer host or CI runner with
/// a container runtime must not change what they exercise.
pub(crate) fn mode() -> Result<Mode, String> {
    #[cfg(test)]
    {
        return Ok(test_seam::mode().unwrap_or(Mode::Sandbox));
    }
    #[allow(unreachable_code)]
    let set = std::env::var(RUNNER_ENV).ok();
    if set.is_none() && test_harness() {
        return Ok(Mode::Sandbox);
    }
    mode_from(set.as_deref())
}

/// Whether this process is a test harness: the hermetic emit spool is armed (its outbox path).
fn test_harness() -> bool {
    std::env::var(wicked_apps_core::emit::DEADLETTER_ENV)
        .is_ok_and(|p| p.contains("wicked-apps-test-outbox-"))
}

/// Whether `auto` tries the container on this host: macOS only (see the module doc).
pub(crate) fn auto_tries_container() -> bool {
    cfg!(target_os = "macos")
}

/// The wire record of which floor ran ([`crate::repo_checks::RepoChecksReport::runner`], the
/// `floorRunner` of `repoChecksEvaluated`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FloorRunner {
    /// `container` | `macos-sandbox` | `linux-bwrap` | `none` (no boundary: the operator's opt-in,
    /// none could be armed, or the runner was refused and nothing ran).
    pub runner: String,
    /// Why the container floor did not run, when it was wanted: `auto` fell back to the host floor,
    /// or (`runner: none`) `container` was asked for and refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    /// The image the checks ran in (`tag@id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// The runtime CLI and its server version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    /// `os/arch` the checks ran on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// The container's memory cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_cap: Option<String>,
    /// `CARGO_BUILD_JOBS` inside, sized to the memory cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_jobs: Option<u32>,
    /// The checks' network: `none` in the container, `open` on the host floors.
    pub network: String,
    /// The tree copied in for the head (a git tree id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
    /// Each cache the floor used and whether it was already filled.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caches: Vec<CacheUse>,
    /// The containers this floor started (head, then one per base export).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub containers: Vec<String>,
    /// Time spent preparing (image, volumes, fills) before the first check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepare_ms: Option<u64>,
    /// Time spent starting containers and copying trees in, all sides together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_in_ms: Option<u64>,
    /// What the container floor leaves to CI ([`PLATFORM_SCOPE`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform_scope: Option<String>,
}

/// One cache volume a container floor used.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheUse {
    /// `node_modules` | `cargo-registry` | `cargo-target`.
    pub kind: String,
    pub volume: String,
    /// `hit` | `filled` (an install container filled it for this floor) | `failed` (the install
    /// failed on the repository's own inputs; its log is the install check's output).
    pub state: String,
    /// The fill's duration, when this floor filled it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_ms: Option<u64>,
    /// Digest of the exact engine-resolved lock used to populate this volume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_sha256: Option<String>,
    /// Resolver, input manifest and tree. Absent for checked-in lockfiles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_origin: Option<String>,
}

impl FloorRunner {
    /// The record of a host floor: `level` is the report's `sandbox_level`, `wrapper` the launcher.
    pub(crate) fn host(level: &str, wrapper: &[String], fallback: Option<String>) -> Self {
        let runner = if level == "sandboxed" {
            match wrapper.first().map(|w| {
                Path::new(w)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            }) {
                Some(n) if n == "sandbox-exec" => "macos-sandbox",
                Some(n) if n == "bwrap" => "linux-bwrap",
                _ => "host-sandbox",
            }
        } else {
            "none"
        };
        FloorRunner {
            runner: runner.to_string(),
            fallback_reason: fallback,
            network: "open".to_string(),
            ..Default::default()
        }
    }

    /// The record of a floor whose runner was refused: nothing ran.
    pub(crate) fn refused(why: String) -> Self {
        FloorRunner {
            runner: "none".to_string(),
            fallback_reason: Some(why),
            network: "none".to_string(),
            ..Default::default()
        }
    }
}

/// The memory cap and the cargo jobs that fit it: one job per 2 GB, at least one.
pub(crate) fn memory_and_jobs(v: Option<&str>, cpus: usize) -> Result<(String, u64, u32), String> {
    let spelled = v
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_MEMORY)
        .to_ascii_lowercase();
    let (num, unit) = spelled.split_at(
        spelled
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(spelled.len()),
    );
    let n: u64 = num
        .parse()
        .map_err(|_| format!("{MEMORY_ENV}={spelled} is not a size like 6g"))?;
    let bytes = match unit {
        "g" | "gb" => n << 30,
        "m" | "mb" => n << 20,
        _ => return Err(format!("{MEMORY_ENV}={spelled} is not a size like 6g")),
    };
    if bytes < (1 << 30) {
        return Err(format!("{MEMORY_ENV}={spelled} is under 1g"));
    }
    let jobs = ((bytes >> 30) / 2).clamp(1, cpus.max(1) as u64) as u32;
    Ok((spelled, bytes, jobs))
}

/// 16 hex of sha256 over `parts`, NUL-separated.
pub(crate) fn key16(parts: &[&[u8]]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
        h.update([0u8]);
    }
    h.finalize()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The image's tag: `wicked-checks-floor:<12 hex of sha256(Dockerfile)>`.
pub(crate) fn image_tag() -> String {
    format!(
        "wicked-checks-floor:{}",
        &key16(&[DOCKERFILE.as_bytes()])[..12]
    )
}

/// What an `npm ci` in a package dir of a tree installs from, beyond its lockfile: every manifest
/// and npm configuration file of the tree (a workspace member's `package.json` decides its links,
/// an `.npmrc` the registry and install mode), and — when the lockfile installs a local `file:`
/// package, whose bytes are the tree's — the tree itself.
pub(crate) fn npm_inputs(entries: &[Entry], lock: &[u8], tree: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut linked = false;
    for e in entries {
        let base = e.path.rsplit('/').next().unwrap_or("");
        if matches!(
            base,
            "package.json" | ".npmrc" | "npm-shrinkwrap.json" | "package-lock.json"
        ) {
            out.extend_from_slice(e.path.as_bytes());
            out.push(0);
            out.extend_from_slice(e.oid.as_bytes());
            out.push(0);
            // A linked input's bytes are its referent's, which npm follows: the tree decides.
            linked |= e.is_link();
        }
    }
    if linked || installs_local_bytes(lock) {
        out.extend_from_slice(b"tree\0");
        out.extend_from_slice(tree.as_bytes());
    }
    out
}

/// Whether a lockfile installs bytes from the tree itself: any package whose `resolved` or (v1)
/// `version` is a `file:` spec, read structurally (any JSON spelling), or a lockfile that does not
/// parse (unknown: assume it does).
pub(crate) fn installs_local_bytes(lock: &[u8]) -> bool {
    let lock = lock.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(lock);
    fn walk(v: &serde_json::Value) -> bool {
        match v {
            serde_json::Value::Object(m) => m.iter().any(|(k, v)| {
                (matches!(k.as_str(), "resolved" | "version")
                    && v.as_str()
                        .is_some_and(|s| s.trim_start().starts_with("file:")))
                    || walk(v)
            }),
            serde_json::Value::Array(a) => a.iter().any(walk),
            _ => false,
        }
    }
    serde_json::from_slice::<serde_json::Value>(lock).map_or(true, |v| walk(&v))
}

/// The first git dependency a lockfile installs (`resolved` / v1 `version` naming a git source),
/// read structurally; a lockfile that does not parse names none here (npm refuses it anyway).
pub(crate) fn git_dependency(lock: &[u8]) -> Option<String> {
    fn walk(v: &serde_json::Value) -> Option<String> {
        match v {
            serde_json::Value::Object(m) => m.iter().find_map(|(k, v)| {
                v.as_str()
                    .filter(|s| {
                        let s = s.trim_start().to_ascii_lowercase();
                        matches!(k.as_str(), "resolved" | "version")
                            && ["git+", "git:", "github:", "gitlab:", "bitbucket:", "gist:"]
                                .iter()
                                .any(|p| s.starts_with(p))
                    })
                    .map(str::to_string)
                    .or_else(|| walk(v))
            }),
            serde_json::Value::Array(a) => a.iter().find_map(walk),
            _ => None,
        }
    }
    // npm strips a byte-order mark before parsing; a lockfile that still does not parse is not
    // read as "no git dependency" (it fails closed).
    let lock = lock.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(lock);
    match serde_json::from_slice::<serde_json::Value>(lock) {
        Ok(v) => walk(&v),
        Err(_) => Some("a lockfile that does not parse".to_string()),
    }
}

/// The cargo inputs a fetch resolves from beyond its lockfile: every `Cargo.toml` of the tree (a
/// manifest decides which locked packages are reachable, and a `[patch]` adds sources).
pub(crate) fn cargo_inputs(entries: &[Entry], tree: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut linked = false;
    for e in entries.iter().filter(|e| {
        matches!(
            e.path.rsplit('/').next(),
            Some("Cargo.toml") | Some("Cargo.lock")
        )
    }) {
        out.extend_from_slice(e.path.as_bytes());
        out.push(0);
        out.extend_from_slice(e.oid.as_bytes());
        out.push(0);
        // A linked manifest or lockfile reads as its referent: the tree decides.
        linked |= e.is_link();
    }
    if linked {
        out.extend_from_slice(b"tree\0");
        out.extend_from_slice(tree.as_bytes());
    }
    out
}

/// The `node_modules` volume for an `npm ci` in `dir` over `lock` and the tree's `inputs`
/// ([`npm_inputs`]).
///
/// (core#1393) The declared native addons are part of the key when there are any (a volume with
/// built bindings is never the one without), and leave it as it was when there are none.
pub(crate) fn nm_volume(
    image: &str,
    dir: &str,
    lock: &[u8],
    inputs: &[u8],
    native: &[&str],
) -> String {
    let mut argv = NPM_FILL.join("\u{1f}");
    if !native.is_empty() {
        argv.push('\u{1e}');
        argv.push_str("native_rebuild");
        for n in native {
            argv.push('\u{1f}');
            argv.push_str(n);
        }
    }
    format!(
        "wfloor-nm-{}",
        key16(&[
            image.as_bytes(),
            dir.as_bytes(),
            argv.as_bytes(),
            lock,
            inputs
        ])
    )
}

/// The cargo target volume of one run leaf and side.
pub(crate) fn target_volume(leaf: &Path, tree: Tree) -> String {
    format!("wfloor-target-{}-{}", leaf_key(leaf), side(tree))
}

struct TargetClaim {
    kube: crate::k8s::Kube,
    namespace: String,
    name: String,
}

/// Retirement owns these claims, rather than the lifetime of any individual floor.
static TARGET_CLAIMS: Mutex<Option<HashMap<PathBuf, TargetLeaf>>> = Mutex::new(None);

struct TargetLeaf {
    used: Instant,
    claims: Vec<TargetClaim>,
}

/// Serialize admission, while letting retirement drain the registry under its own leaf lease.
static TARGET_ADMISSION: Mutex<()> = Mutex::new(());

pub(crate) fn admit_target_claim(
    leaf: &Path,
    kube: &crate::k8s::Kube,
    ns: &str,
    name: &str,
    limit: usize,
) -> Result<(), String> {
    let _admission = TARGET_ADMISSION.lock().unwrap_or_else(|p| p.into_inner());
    let (known, mut candidates) = {
        let registry = TARGET_CLAIMS.lock().unwrap_or_else(|p| p.into_inner());
        let mut candidates = Vec::new();
        let mut known = false;
        if let Some(registry) = registry.as_ref() {
            for (path, record) in registry {
                if record.claims.iter().any(|c| c.namespace == ns) {
                    known |= path == leaf;
                    candidates.push((record.used, path.clone()));
                }
            }
        }
        (known, candidates)
    };
    if !known {
        candidates.sort_by_key(|(used, _)| *used);
        let mut count = candidates.len();
        for (_, victim) in candidates {
            if count < limit {
                break;
            }
            if crate::repo_checks::evict_target_leaf(&victim) {
                count -= 1;
            }
        }
        if count >= limit {
            return Err("admission_pending: the run's target claim budget is held by active or unremovable leaves".into());
        }
    }
    remember_target_claim(leaf, kube, ns, name);
    Ok(())
}

fn remember_target_claim(leaf: &Path, kube: &crate::k8s::Kube, ns: &str, name: &str) {
    let mut registry = TARGET_CLAIMS.lock().unwrap_or_else(|p| p.into_inner());
    let record = registry
        .get_or_insert_with(HashMap::new)
        .entry(leaf.to_path_buf())
        .or_insert_with(|| TargetLeaf {
            used: Instant::now(),
            claims: Vec::new(),
        });
    record.used = Instant::now();
    if !record
        .claims
        .iter()
        .any(|c| c.namespace == ns && c.name == name)
    {
        record.claims.push(TargetClaim {
            kube: kube.clone(),
            namespace: ns.into(),
            name: name.into(),
        });
    }
}

/// Called only under the leaf's exclusive retirement lease. Failures remain retryable.
pub(crate) fn retire_target_claims(leaf: &Path) -> Result<(), String> {
    let mut registry = TARGET_CLAIMS.lock().unwrap_or_else(|p| p.into_inner());
    let Some(registry) = registry.as_mut() else {
        return Ok(());
    };
    if let Some(record) = registry.get_mut(leaf) {
        while let Some(claim) = record.claims.last() {
            claim
                .kube
                .delete_owned(Some(&claim.namespace), "pvc", &claim.name, false)?;
            record.claims.pop();
        }
    }
    registry.remove(leaf);
    Ok(())
}

/// (core#1542) The run's last floor out of `leaf` deletes the leaf's BASE target claim: the base
/// pass is over and its results are in the run's log store, while the head claim stays warm for
/// the next floor's incremental build. Called under the leaf's EXCLUSIVE lock, so no floor of the
/// run mounts the claim meanwhile. (core#1714) The deletion is only MARKED (`--wait=false`): the
/// run's next floor waits at its shared lease for the ownership GET and the DELETE call, never for
/// the claim to finish terminating, and a floor that claims the same name waits for the
/// terminating claim to be gone before it applies it ([`crate::k8s::floor::Place::claim`]). A
/// leaf with no base claim registered (a
/// host floor) has nothing to do. A failure keeps the claim registered: it goes with the leaf or
/// the run's namespace, as before.
pub(crate) fn retire_base_target_claim(leaf: &Path) -> Result<(), String> {
    let name = target_volume(leaf, Tree::Base);
    let (kube, namespace) = {
        let registry = TARGET_CLAIMS.lock().unwrap_or_else(|p| p.into_inner());
        let Some(claim) = registry
            .as_ref()
            .and_then(|r| r.get(leaf))
            .and_then(|record| record.claims.iter().find(|c| c.name == name))
        else {
            return Ok(());
        };
        (claim.kube.clone(), claim.namespace.clone())
    };
    kube.delete_owned(Some(&namespace), "pvc", &name, false)?;
    let mut registry = TARGET_CLAIMS.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(registry) = registry.as_mut() {
        if let Some(record) = registry.get_mut(leaf) {
            record
                .claims
                .retain(|c| !(c.name == name && c.namespace == namespace));
            if record.claims.is_empty() {
                registry.remove(leaf);
            }
        }
    }
    Ok(())
}

fn leaf_key(leaf: &Path) -> String {
    key16(&[leaf.to_string_lossy().as_bytes()])
}

fn side(tree: Tree) -> &'static str {
    match tree {
        Tree::Head => "head",
        Tree::Base => "base",
    }
}

/// Only the engine's own installs may resolve a missing lockfile.
pub(crate) fn resolve_dirs(detected: &[RepoCheck]) -> Vec<String> {
    detected
        .iter()
        .filter(|c| {
            (c.name == "install"
                && c.source == crate::acceptance_floor::INSTALL_SOURCE
                && npm_ci(c).is_some())
                || engine_lockless_npm(c)
        })
        .map(|c| c.dir.clone())
        .collect()
}

/// A declared npm ci already expects a lockfile.
pub(crate) fn npm_ci(check: &RepoCheck) -> Option<&[String]> {
    let a = &check.argv;
    (a.len() >= 2 && a[0] == "npm" && a[1] == "ci").then_some(a.as_slice())
}

fn lockless_argv(argv: &[String]) -> bool {
    argv == NPM_LOCKLESS
}

/// A guide can supply its own commands. Require the manifest detector's
/// provenance as well as its exact argv before replacing an install.
fn engine_lockless_npm(check: &RepoCheck) -> bool {
    check.name == "install"
        && lockless_argv(&check.argv)
        && check
            .source
            .strip_prefix(&rel_in(&check.dir, "package.json ("))
            .is_some_and(|why| why.ends_with(", no lockfile)"))
}

fn install_unavailable(detected: &[RepoCheck]) -> Option<String> {
    detected
        .iter()
        .find(|c| c.name == "install" && npm_ci(c).is_none() && !engine_lockless_npm(c))
        .map(|c| {
            format!(
                "the container floor fills node_modules only from an npm lockfile (`npm ci`); \
                 this install is `{}`",
                c.argv.join(" ")
            )
        })
}

/// npm prefers a shrinkwrap. Never replace it with a resolution from package.json.
fn shrinkwrap_lockless(detected: &[RepoCheck], has: impl Fn(&str) -> bool) -> Option<String> {
    detected
        .iter()
        .filter(|c| engine_lockless_npm(c))
        .find_map(|c| {
            let sw = rel_in(&c.dir, "npm-shrinkwrap.json");
            has(&sw).then(|| {
                format!("`{sw}` with no package-lock.json prevents automatic lock resolution")
            })
        })
}

/// A restart can resolve different versions for the same tree and image.
/// Include the package path so swapping two locks also invalidates reuse.
fn deps_identity_of(pairs: &[(String, String)]) -> Option<String> {
    if pairs.is_empty() {
        return None;
    }
    let mut v: Vec<&(String, String)> = pairs.iter().collect();
    v.sort();
    let body: String = v.iter().map(|(d, s)| format!("{d}\0{s}\n")).collect();
    Some(format!("deps:{}", sha256_hex(body.as_bytes())))
}

fn posture_of(image_id: &str, deps: Option<&str>) -> String {
    match deps {
        Some(d) => format!("container:{image_id}+{d}"),
        None => format!("container:{image_id}"),
    }
}

// ---------------------------------------------------------------------------------------------
// The tree copy: converted as a checkout under the tree's .gitattributes text/eol rules and
// the source core.autocrlf/eol, with no filter driver, hook, or host configuration.
// Conversion needs git >= 2.40 (--attr-source); older git writes raw blobs, as the host floor
// export does.
// ---------------------------------------------------------------------------------------------

/// One entry of a tree to copy in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) mode: u32,
    pub(crate) oid: String,
    pub(crate) path: String,
}

impl Entry {
    fn is_link(&self) -> bool {
        self.mode & 0o170000 == 0o120000
    }
}

/// Parse `git ls-tree -r -z --full-tree` output: blobs and links (submodules are skipped: the
/// floor never fetches them, as the macOS floor's worktree has none checked out by the engine). A
/// path that could leave the tree (absolute, `..`) or that holds a control character (a newline
/// would forge a PAX record) refuses the copy.
pub(crate) fn parse_ls_tree(raw: &[u8]) -> Result<Vec<Entry>, String> {
    let mut out = Vec::new();
    for rec in raw.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let tab = rec
            .iter()
            .position(|b| *b == b'\t')
            .ok_or("a `git ls-tree` record has no path")?;
        let head = std::str::from_utf8(&rec[..tab]).map_err(|e| e.to_string())?;
        let path = String::from_utf8(rec[tab + 1..].to_vec())
            .map_err(|_| "a path in the tree is not UTF-8".to_string())?;
        let mut f = head.split(' ');
        let (Some(mode), Some(kind), Some(oid)) = (f.next(), f.next(), f.next()) else {
            return Err(format!("a `git ls-tree` record is malformed: {head}"));
        };
        if kind != "blob" {
            continue;
        }
        let mode = u32::from_str_radix(mode, 8).map_err(|e| e.to_string())?;
        if path.starts_with('/')
            || path.split('/').any(|c| c == ".." || c.is_empty())
            || path.chars().any(char::is_control)
        {
            return Err(format!("the tree holds an unsafe path {path:?}"));
        }
        out.push(Entry {
            mode,
            oid: oid.to_string(),
            path,
        });
    }
    Ok(out)
}

/// The mtimes a side's copies used, per path: `(blob id, mtime)`. A blob unchanged since the
/// leaf's last copy keeps its mtime; anything else is stamped [`MTIME_MARGIN_S`] past now, later
/// than any build an earlier copy could have run. Kept in the run's check-scratch leaf.
#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Mtimes(pub(crate) std::collections::BTreeMap<String, (String, u64)>);

impl Mtimes {
    pub(crate) fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// The mtimes for `entries` copied at `now`, and the map to keep for the next copy.
    pub(crate) fn assign(&self, entries: &[Entry], now: u64) -> (Vec<u64>, Mtimes) {
        let stamp = now + MTIME_MARGIN_S;
        let mut next = std::collections::BTreeMap::new();
        let times = entries
            .iter()
            .map(|e| {
                let t = match self.0.get(&e.path) {
                    Some((oid, t)) if *oid == e.oid && *t <= stamp => *t,
                    // Unchanged bytes with a recorded time ahead of now (the clock stepped back).
                    Some((oid, _)) if *oid == e.oid => stamp,
                    // Changed: strictly later than the mtime cargo recorded for the old bytes.
                    Some((_, t)) => stamp.max(t.saturating_add(1)),
                    None => stamp,
                };
                next.insert(e.path.clone(), (e.oid.clone(), t));
                t
            })
            .collect();
        (times, Mtimes(next))
    }

    pub(crate) fn save(&self, path: &Path) {
        if let Ok(b) = serde_json::to_vec(self) {
            let tmp = path.with_extension("tmp");
            if std::fs::write(&tmp, b).is_ok() {
                let _ = std::fs::rename(&tmp, path);
            }
        }
    }
}

/// A PAX record `"<len> <key>=<value>\n"`, `len` counting itself.
fn pax_record(key: &str, value: &str) -> Vec<u8> {
    let body = format!(" {key}={value}\n");
    let mut len = body.len() + 1;
    loop {
        let candidate = format!("{len}{body}");
        if candidate.len() == len {
            return candidate.into_bytes();
        }
        len = candidate.len();
    }
}

fn octal(field: &mut [u8], v: u64) {
    let s = format!("{:0width$o}", v, width = field.len() - 1);
    let b = s.as_bytes();
    let b = &b[b.len().saturating_sub(field.len() - 1)..];
    field[..b.len()].copy_from_slice(b);
    field[field.len() - 1] = 0;
}

/// One ustar header block.
fn ustar(name: &str, kind: u8, mode: u32, size: u64, mtime: u64, link: &str) -> [u8; 512] {
    let mut h = [0u8; 512];
    let n = name.as_bytes();
    h[..n.len().min(100)].copy_from_slice(&n[..n.len().min(100)]);
    octal(&mut h[100..108], u64::from(mode & 0o7777));
    octal(&mut h[108..116], 1000);
    octal(&mut h[116..124], 1000);
    octal(&mut h[124..136], size);
    octal(&mut h[136..148], mtime);
    h[156] = kind;
    let l = link.as_bytes();
    h[157..157 + l.len().min(100)].copy_from_slice(&l[..l.len().min(100)]);
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[148..156].copy_from_slice(b"        ");
    let sum: u64 = h.iter().map(|b| u64::from(*b)).sum();
    let s = format!("{sum:06o}\0 ");
    h[148..156].copy_from_slice(s.as_bytes());
    h
}

/// Write one tar member (a PAX header first when a name or link does not fit ustar). A link
/// target with a control character is refused (it would forge a PAX record).
pub(crate) fn tar_member(
    out: &mut impl Write,
    path: &str,
    mode: u32,
    mtime: u64,
    body: &[u8],
) -> std::io::Result<()> {
    let link = mode & 0o170000 == 0o120000;
    let link_target = if link {
        String::from_utf8(body.to_vec()).map_err(|_| {
            std::io::Error::other(format!(
                "the link `{path}` names a target that is not UTF-8"
            ))
        })?
    } else {
        String::new()
    };
    if link_target.chars().any(char::is_control) {
        return Err(std::io::Error::other(format!(
            "the link `{path}` names a target with a control character"
        )));
    }
    let needs_pax = path.len() > 100 || link_target.len() > 100;
    if needs_pax {
        let mut rec = pax_record("path", path);
        if link_target.len() > 100 {
            rec.extend(pax_record("linkpath", &link_target));
        }
        out.write_all(&ustar(
            "././@PaxHeader",
            b'x',
            0o644,
            rec.len() as u64,
            mtime,
            "",
        ))?;
        out.write_all(&rec)?;
        pad(out, rec.len())?;
    }
    let short: String = path.chars().take(100).collect();
    if link {
        out.write_all(&ustar(&short, b'2', 0o777, 0, mtime, &link_target))
    } else if mode & 0o170000 == 0o040000 {
        out.write_all(&ustar(&short, b'5', 0o755, 0, mtime, ""))
    } else {
        let m = if mode & 0o111 != 0 { 0o755 } else { 0o644 };
        out.write_all(&ustar(&short, b'0', m, body.len() as u64, mtime, ""))?;
        out.write_all(body)?;
        pad(out, body.len())
    }
}

fn pad(out: &mut impl Write, len: usize) -> std::io::Result<()> {
    let rem = len % 512;
    if rem != 0 {
        out.write_all(&[0u8; 512][..512 - rem])?;
    }
    Ok(())
}

/// A git command over an explicit git dir, with no hooks, fsmonitor or host configuration.
pub(crate) fn git_cmd(git_dir: &Path, args: &[&str]) -> Command {
    // spawn-audit: hardened — pinned object reads or plumbing in an engine-owned temporary repo.
    let mut c = Command::new("git");
    c.hardened()
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "protocol.allow=never",
        ])
        .args(args)
        .env("GIT_DIR", git_dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "none")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_NAMESPACE")
        .env_remove("GIT_SHALLOW_FILE")
        .env_remove("GIT_DEFAULT_REF_FORMAT")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .current_dir(std::env::temp_dir());
    c
}

/// The entries of `tree` (a tree or commit id) in `git_dir`.
pub(crate) fn ls_tree(git_dir: &Path, tree: &str) -> Result<Vec<Entry>, String> {
    let mut c = git_cmd(git_dir, &["ls-tree", "-r", "-z", "--full-tree", tree]);
    c.stdin(Stdio::null());
    let out = output_within(c, COPY).ok_or("`git ls-tree` did not finish")?;
    if !out.status.success() {
        return Err(format!(
            "`git ls-tree {tree}` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    parse_ls_tree(&out.stdout)
}

/// One blob of `id` at `rel`, or `None` when it is not there.
fn read_blob(git_dir: &Path, id: &str, rel: &str) -> Option<Vec<u8>> {
    let spec = format!("{id}:{rel}");
    let mut c = git_cmd(git_dir, &["cat-file", "blob", &spec]);
    c.stdin(Stdio::null());
    output_within(c, PROBE)
        .filter(|o| o.status.success())
        .map(|o| o.stdout)
}

/// Rebuild a side's git dir using only the pinned object store, never the worktree's `.git`.
/// The alternate exists only during construction; every reachable object is packed locally.
fn floor_git(
    git_dir: &Path,
    side_tree: &str,
    side: Tree,
    base: Option<&str>,
) -> Result<GitFiles, String> {
    let tmp = std::env::temp_dir().join(format!(
        "wicked-floor-git-{}",
        uuid::Uuid::new_v4().simple()
    ));
    struct Rm(PathBuf);
    impl Drop for Rm {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    std::fs::create_dir(&tmp).map_err(|_| "create directory: no exit status")?;
    let _rm = Rm(tmp.clone());
    let run = |dir: &Path, args: &[&str]| -> Result<String, String> {
        let mut c = git_cmd(dir, args);
        c.current_dir(&tmp)
            .env("HOME", &tmp)
            .env("GIT_AUTHOR_NAME", "wicked floor")
            .env("GIT_AUTHOR_EMAIL", "floor@wicked.invalid")
            .env("GIT_COMMITTER_NAME", "wicked floor")
            .env("GIT_COMMITTER_EMAIL", "floor@wicked.invalid")
            .env("GIT_AUTHOR_DATE", "2000-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2000-01-01T00:00:00Z")
            .stdin(Stdio::null());
        // Only the engine-generated command name and exit status may reach the diagnostic.
        // Arguments and stderr can contain repository configuration, credentials or host paths.
        let step = args[0];
        let o = output_within(c, COPY).ok_or_else(|| format!("{step}: no exit status"))?;
        if !o.status.success() {
            return Err(format!("{step}: {}", o.status));
        }
        String::from_utf8(o.stdout)
            .map(|s| s.trim().to_string())
            .map_err(|_| format!("{step}: {}", o.status))
    };
    let common = run(
        git_dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let objects = Path::new(&common)
        .join("objects")
        .canonicalize()
        .map_err(|_| "objects path: no exit status")?;
    let objects = objects.to_str().ok_or("objects path: no exit status")?;
    if objects.chars().any(char::is_control) {
        return Err("objects path: no exit status".into());
    }
    let format = run(git_dir, &["rev-parse", "--show-object-format"])?;
    let branch = run(git_dir, &["symbolic-ref", "-q", "HEAD"])
        .ok()
        .filter(|r| r.starts_with("refs/heads/"))
        .unwrap_or_else(|| "refs/heads/wicked-floor".into());
    let default = run(git_dir, &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"])
        .ok()
        .filter(|r| r.starts_with("refs/remotes/origin/"))
        .unwrap_or_else(|| "refs/remotes/origin/main".into());
    let built = tmp.join(".git");
    let git = |args: &[&str]| run(&built, args);
    git(&[
        "init",
        "-q",
        "--template=",
        &format!("--object-format={format}"),
    ])?;
    git(&["config", "core.fsmonitor", "false"])?;
    let alternate = built.join("objects/info/alternates");
    std::fs::write(&alternate, format!("{objects}\n"))
        .map_err(|_| "write alternate: no exit status")?;
    let base = base
        .map(|base| git(&["rev-parse", "--verify", &format!("{base}^{{commit}}")]))
        .transpose()?;
    let head = match side {
        Tree::Base => base.clone().ok_or("run base: no exit status")?,
        Tree::Head => {
            let mut args = vec!["commit-tree", side_tree];
            if let Some(base) = base.as_deref() {
                args.extend(["-p", base]);
            }
            args.extend(["-m", "wicked floor snapshot"]);
            git(&args)?
        }
    };
    git(&["update-ref", &branch, &head])?;
    git(&["symbolic-ref", "HEAD", &branch])?;
    if let Some(base) = base.as_deref() {
        git(&["update-ref", &default, base])?;
        git(&["symbolic-ref", "refs/remotes/origin/HEAD", &default])?;
    }
    std::fs::write(
        built.join("shallow"),
        format!("{}\n", base.as_deref().unwrap_or(&head)),
    )
    .map_err(|_| "write shallow: no exit status")?;
    git(&["read-tree", side_tree])?;
    // No -l: reachable objects borrowed through the alternate must enter our own pack.
    git(&["repack", "-a", "-d", "-q"])?;
    std::fs::remove_file(alternate).map_err(|_| "remove alternate: no exit status")?;
    git(&["prune-packed"])?;
    git(&["rev-parse", "--verify", "HEAD"])?;
    if let Some(base) = base.as_deref() {
        git(&["cat-file", "-e", base])?;
    }
    git(&["rev-list", "HEAD"])?;
    for rel in ["FETCH_HEAD", "ORIG_HEAD"] {
        let _ = std::fs::remove_file(built.join(rel));
    }
    let _ = std::fs::remove_dir_all(built.join("logs"));
    floor_git_files(&built)
}

/// Size the entire private git dir from metadata before reading any of its file contents.
fn floor_git_files(root: &Path) -> Result<GitFiles, String> {
    let mut dirs = vec![root.to_path_buf()];
    let mut listed = Vec::new();
    let mut size = 0u64;
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).map_err(|_| "list metadata: no exit status")? {
            let entry = entry.map_err(|_| "list metadata: no exit status")?;
            let path = entry.path();
            let metadata =
                std::fs::symlink_metadata(&path).map_err(|_| "size bound: no exit status")?;
            let rel = path
                .strip_prefix(root)
                .map_err(|_| "metadata path: no exit status")?;
            let rel = rel
                .to_str()
                .ok_or("metadata path: no exit status")?
                .replace('\\', "/");
            if metadata.is_dir() {
                if rel != "hooks" {
                    dirs.push(path);
                }
            } else if metadata.is_file() {
                if rel == "description" {
                    continue;
                }
                size = size
                    .saturating_add(metadata.len())
                    .saturating_add(rel.len() as u64);
                if size > FLOOR_GIT_BYTES {
                    return Err("size bound: no exit status".into());
                }
                #[cfg(unix)]
                let mode = {
                    use std::os::unix::fs::PermissionsExt;
                    metadata.permissions().mode()
                };
                #[cfg(not(unix))]
                let mode = 0o100644;
                listed.push((path, rel, mode));
            } else {
                return Err("metadata type: no exit status".into());
            }
        }
    }
    listed.sort_by(|a, b| a.1.cmp(&b.1));
    listed
        .into_iter()
        .map(|(path, rel, mode)| {
            std::fs::read(path)
                .map(|bytes| (rel, mode, bytes))
                .map_err(|_| "read metadata: no exit status".into())
        })
        .collect()
}

/// Git support is best effort: a failed rebuild must never prevent the original tree copy.
fn optional_floor_git(
    git_dir: &Path,
    side_tree: &str,
    tree: Tree,
    base: Option<&str>,
) -> Option<Arc<GitFiles>> {
    match floor_git(git_dir, side_tree, tree, base) {
        Ok(files) => Some(Arc::new(files)),
        Err(reason) => {
            eprintln!(
                "wicked-core: checks floor {} has no .git: {reason}",
                side(tree)
            );
            None
        }
    }
}

/// What a copied file must still hold after a check: its bytes' sha256, or its link target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) enum Expect {
    /// The bytes' sha256 and whether the file is executable.
    #[serde(rename = "f")]
    File(String, bool),
    #[serde(rename = "l")]
    Link(String),
}

/// Write `entries` of `tree` (with `mtimes`) as a tar to `out`. Regular files are converted
/// exactly as a checkout of `tree` converts: its own `.gitattributes` text/eol rules and the
/// source repository's `core.autocrlf`/`eol`, with no filter driver, hook, or host configuration.
/// Conversion needs git >= 2.40 (`--attr-source`); older git writes raw blobs, as the host floor
/// export does.
/// Symlink targets stay raw. Returns what each copied path holds for the after-check comparison.
pub(crate) fn write_tree_tar(
    git_dir: &Path,
    tree: &str,
    entries: &[Entry],
    mtimes: &[u64],
    out: &mut dyn Write,
) -> Result<Vec<(String, Expect)>, String> {
    write_side_tar(git_dir, tree, entries, mtimes, None, out)
}

/// A fill pod's copy of `tree`: `extra` (`(path, bytes)`, an engine-made file such as a resolved
/// lockfile, core#2159) first, then the tree's own archive.
fn fill_copy(
    git_dir: &Path,
    tree: &str,
    entries: &[Entry],
    mtimes: &[u64],
    extra: Option<(&str, &[u8])>,
    mut out: &mut dyn Write,
) -> Result<(), String> {
    if let Some((path, body)) = extra {
        tar_member(&mut out, path, 0o100644, 0, body).map_err(|e| e.to_string())?;
    }
    write_tree_tar(git_dir, tree, entries, mtimes, out).map(drop)
}

/// The exact copy-in archive, converted as a checkout of `tree` under its own `.gitattributes`
/// text/eol rules and the source repository's `core.autocrlf`/`eol`, with no filter driver, hook,
/// or host configuration. Git metadata is outside the verified tree's `held`; link targets stay
/// raw. Tar members group files before links, but `held` retains the input order for verification.
/// Conversion needs git >= 2.40 (`--attr-source`); older git writes raw blobs, as the host floor
/// export does.
fn write_side_tar(
    git_dir: &Path,
    tree: &str,
    entries: &[Entry],
    mtimes: &[u64],
    git: Option<&GitFiles>,
    mut out: &mut dyn Write,
) -> Result<Vec<(String, Expect)>, String> {
    use sha2::{Digest, Sha256};
    // Refuse metadata paths before reading any object or writing any part of the archive.
    for e in entries {
        if e.path.split('/').any(|c| c == ".git") {
            return Err(format!("the tree holds a git metadata path {:?}", e.path));
        }
    }
    let mut held = Vec::with_capacity(entries.len());
    let files: Vec<_> = entries
        .iter()
        .zip(mtimes)
        .enumerate()
        .filter(|(_, (e, _))| !e.is_link())
        .collect();
    let blobs = files
        .iter()
        .map(|(_, (e, _))| (e.oid.clone(), e.path.clone()))
        .collect();
    crate::repo_checks::checkout_bytes(git_dir, tree, blobs, true, |i, body| {
        let (index, (e, t)) = files[i];
        tar_member(&mut out, &e.path, e.mode, *t, &body)
            .map_err(|err| format!("writing `{}` into the container: {err}", e.path))?;
        let expect = Expect::File(
            Sha256::digest(&body)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
            e.mode & 0o111 != 0,
        );
        held.push((index, (e.path.clone(), expect)));
        Ok(())
    })?;
    let links: Vec<_> = entries
        .iter()
        .zip(mtimes)
        .enumerate()
        .filter(|(_, (e, _))| e.is_link())
        .collect();
    let blobs = links
        .iter()
        .map(|(_, (e, _))| (e.oid.clone(), e.path.clone()))
        .collect();
    crate::repo_checks::checkout_bytes(git_dir, tree, blobs, false, |i, body| {
        let (index, (e, t)) = links[i];
        tar_member(&mut out, &e.path, e.mode, *t, &body)
            .map_err(|err| format!("writing `{}` into the container: {err}", e.path))?;
        let expect = Expect::Link(String::from_utf8_lossy(&body).into_owned());
        held.push((index, (e.path.clone(), expect)));
        Ok(())
    })?;
    if let Some(files) = git {
        for dir in [
            ".git",
            ".git/refs",
            ".git/refs/heads",
            ".git/refs/tags",
            ".git/objects",
            ".git/objects/info",
            ".git/objects/pack",
        ] {
            tar_member(&mut out, dir, 0o040755, 0, &[]).map_err(|e| e.to_string())?;
        }
        for (rel, mode, bytes) in files {
            tar_member(&mut out, &format!(".git/{rel}"), *mode, 0, bytes)
                .map_err(|e| e.to_string())?;
        }
    }
    out.write_all(&[0u8; 1024]).map_err(|e| e.to_string())?;
    out.flush().map_err(|e| e.to_string())?;
    held.sort_by_key(|(i, _)| *i);
    Ok(held.into_iter().map(|(_, entry)| entry).collect())
}

// ---------------------------------------------------------------------------------------------
// Running the runtime's CLI: bounded, streamed both ways.
// ---------------------------------------------------------------------------------------------

/// What [`run_fed`] observed.
struct Fed {
    /// `None` when the command ran past its deadline (it was killed).
    status: Option<ExitStatus>,
    out: Vec<u8>,
    err: Vec<u8>,
    /// The feeder's own result (a broken pipe when the command died early).
    fed: Result<(), String>,
}

/// Run `cmd` to completion within `limit` while `feed` writes its stdin: stdout and stderr are
/// drained on their own threads (a full pipe never stalls it) and a watchdog kills its process
/// group at the deadline, so neither the feed nor the wait can block past it.
fn run_fed(
    mut cmd: Command,
    limit: Duration,
    feed: impl FnOnce(&mut dyn Write) -> Result<(), String>,
) -> Result<Fed, String> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(|e| format!("could not start: {e}"))?;
    let drain = |p: Option<Box<dyn Read + Send>>| {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = p {
                let _ = p.read_to_end(&mut buf);
            }
            let _ = tx.send(buf);
        });
        rx
    };
    let out = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let err = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let done = Arc::new(AtomicBool::new(false));
    let fired = Arc::new(AtomicBool::new(false));
    {
        let (done, fired, pid) = (done.clone(), fired.clone(), child.id());
        std::thread::spawn(move || {
            let start = Instant::now();
            while !done.load(Ordering::Relaxed) {
                if start.elapsed() >= limit {
                    fired.store(true, Ordering::Relaxed);
                    #[cfg(unix)]
                    // SAFETY: killpg on the child's own process group (pgid == its pid).
                    unsafe {
                        libc::killpg(pid as libc::pid_t, libc::SIGKILL);
                    }
                    #[cfg(not(unix))]
                    let _ = pid;
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
    }
    let fed = match child.stdin.take() {
        Some(s) => {
            let mut w = std::io::BufWriter::with_capacity(1 << 20, s);
            let r = feed(&mut w);
            r.and_then(|()| w.flush().map_err(|e| e.to_string()))
        }
        None => Err("no stdin".into()),
    };
    let waited = child.wait();
    done.store(true, Ordering::Relaxed);
    let grace = Duration::from_secs(5);
    let out = out.recv_timeout(grace).unwrap_or_default();
    let err = err.recv_timeout(grace).unwrap_or_default();
    let status = if fired.load(Ordering::Relaxed) {
        None
    } else {
        waited.ok()
    };
    Ok(Fed {
        status,
        out,
        err,
        fed,
    })
}

/// Run a runtime command bounded; `Ok(stdout)` on success.
/// The runtime's server as `<os>/<arch> <version>`, retried (e2e-1105 09:02Z): one slow answer
/// on a loaded host refused the whole floor.
fn server_version(rt: &Runtime) -> Result<String, String> {
    // (core#2092) nerdctl's server reports components only (its dockercompat `ServerVersion`), so
    // the docker template is an error there. nerdctl reaches containerd through a local socket,
    // so it runs where containerd runs and its client's platform is the server's; the components
    // stand for the version.
    // An engine that does not answer leaves `Server` empty, which the template refuses.
    let format = if rt.cli.file_name().is_some_and(|n| n == "nerdctl") {
        "{{.Client.Os}}/{{.Client.Arch}} {{json .Server.Components}}"
    } else {
        "{{.Server.Os}}/{{.Server.Arch}} {{.Server.Version}}"
    };
    crate::container_floor::retrying(&mut || rt_run(rt, &["version", "--format", format], PROBE))
}

fn rt_run(rt: &Runtime, args: &[&str], limit: Duration) -> Result<String, String> {
    let mut c = rt.cmd();
    c.args(args);
    let o = output_within(c, rt.bound(limit))
        .ok_or_else(|| format!("`{} {}` did not answer", rt.cli.display(), args[0]))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
    } else {
        Err(format!(
            "`{} {}` failed: {}",
            rt.cli.display(),
            args.join(" "),
            String::from_utf8_lossy(&o.stderr).trim()
        ))
    }
}

fn tail(bytes: &[u8], lines: usize) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut t: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .rev()
        .take(lines)
        .collect();
    t.reverse();
    t.join(" | ")
}

// ---------------------------------------------------------------------------------------------
// Claim fill locks.
// ---------------------------------------------------------------------------------------------

/// Where engines on this host serialize fills of the same claim.
fn lock_dir() -> PathBuf {
    std::env::temp_dir().join("wicked-checks-floor-locks")
}

/// An exclusive lock on a claim fill for this process.
struct VolumeLock {
    _file: std::fs::File,
}

fn open_volume_lock(volume: &str) -> Result<std::fs::File, String> {
    let dir = lock_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(format!("{volume}.lock")))
        .map_err(|e| e.to_string())
}

fn lock_volume(volume: &str) -> Result<VolumeLock, String> {
    let f = open_volume_lock(volume)?;
    f.lock().map_err(|e| e.to_string())?;
    Ok(VolumeLock { _file: f })
}

fn try_lock_volume(volume: &str) -> Result<Option<VolumeLock>, String> {
    let f = open_volume_lock(volume)?;
    match f.try_lock() {
        Ok(()) => Ok(Some(VolumeLock { _file: f })),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e.to_string()),
    }
}

/// Namespace admission serializes list/evict/create with pending mount registration. Fill
/// locks are only tried during eviction: waiting here would deadlock a fill awaiting admission.
pub(crate) struct DependencyAdmission {
    _lock: VolumeLock,
}

fn dependency_admission(ns: &str) -> Result<DependencyAdmission, String> {
    lock_volume(&format!("{ns}-nm-admission")).map(|lock| DependencyAdmission { _lock: lock })
}

static DEPENDENCY_USED: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);

// Pending pods are not necessarily visible in the API inventory yet. Admission serializes
// registration with eviction; the registry lock itself never spans an API call or pod wait.
static PENDING_MOUNTS: LazyLock<Mutex<HashMap<String, usize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn note_dependency_use(ns: &str, name: &str) {
    if name.starts_with(DEPENDENCY_PREFIX) {
        DEPENDENCY_USED
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get_or_insert_with(HashMap::new)
            .insert(format!("{ns}/{name}"), Instant::now());
    }
}

/// Reserve room for a dependency claim, keeping admission locked until its apply completes.
/// The API inventory also covers claims left by earlier daemon versions or processes.
pub(crate) fn admit_dependency_claim(
    kube: &crate::k8s::Kube,
    ns: &str,
    name: &str,
) -> Result<Option<DependencyAdmission>, String> {
    if !name.starts_with(DEPENDENCY_PREFIX) {
        return Ok(None);
    }
    let admission = dependency_admission(ns)?;
    let claims: HashSet<String> = kube
        .list_owned(Some(ns), "pvc", &[])?
        .iter()
        .filter(|c| crate::k8s::is_owned_by(c, &kube.owner))
        .filter_map(|c| {
            c.pointer("/metadata/name")
                .and_then(serde_json::Value::as_str)
        })
        .filter(|n| n.starts_with(DEPENDENCY_PREFIX))
        .map(str::to_string)
        .collect();
    let existing = claims.contains(name);
    let mut count = claims.len() as u64;
    let desired = MAX_DEPENDENCY_CLAIMS - u64::from(!existing);
    let mut candidates = {
        let mut used = DEPENDENCY_USED.lock().unwrap_or_else(|p| p.into_inner());
        let used = used.get_or_insert_with(HashMap::new);
        let prefix = format!("{ns}/");
        used.retain(|key, _| {
            key.strip_prefix(&prefix)
                .is_none_or(|claim| claims.contains(claim))
        });
        claims
            .iter()
            .filter(|c| c.as_str() != name)
            .map(|c| (used.get(&format!("{ns}/{c}")).copied(), c.clone()))
            .collect::<Vec<_>>()
    };
    // None sorts first: after a restart, claims we have never seen used are the oldest.
    candidates.sort();
    if count > desired {
        // Snapshot pending protection before listing pods: a guard can drop after its pod
        // starts while that listing is in flight. Admission prevents new registrations.
        {
            let pending = PENDING_MOUNTS.lock().unwrap_or_else(|p| p.into_inner());
            candidates.retain(|(_, claim)| {
                pending
                    .get(&format!("{ns}/{claim}"))
                    .is_none_or(|count| *count == 0)
            });
        }
        // All pods count, including foreign, Pending and terminating pods. Only a terminal
        // pod is known to have stopped using its claims.
        let result = kube.call(Some(ns), &["get", "pods", "-o", "json"], None, PROBE);
        if !result.ok() {
            return Err(result.err_text());
        }
        let pods: serde_json::Value =
            serde_json::from_slice(&result.stdout).map_err(|e| e.to_string())?;
        let pods = pods["items"]
            .as_array()
            .ok_or("the namespace's pod inventory has no items")?;
        let mut mounted = HashSet::new();
        for pod in pods {
            if matches!(
                pod.pointer("/status/phase")
                    .and_then(serde_json::Value::as_str),
                Some("Succeeded" | "Failed")
            ) {
                continue;
            }
            if let Some(volumes) = pod
                .pointer("/spec/volumes")
                .and_then(serde_json::Value::as_array)
            {
                for volume in volumes {
                    if let Some(claim) = volume
                        .pointer("/persistentVolumeClaim/claimName")
                        .and_then(serde_json::Value::as_str)
                    {
                        mounted.insert(claim.to_string());
                    }
                }
            }
        }
        for (_, victim) in candidates {
            if count <= desired {
                break;
            }
            if mounted.contains(&victim) {
                continue;
            }
            let Some(_fill) = try_lock_volume(&format!("{ns}-{victim}"))? else {
                continue;
            };
            // Wait for deletion: a terminating PVC still counts against ResourceQuota.
            if kube.delete_owned(Some(ns), "pvc", &victim, true).is_ok() {
                count -= 1;
                let key = format!("{ns}/{victim}");
                // Its native build's completion too (core#1406): a claim filled again is unbuilt.
                let under = format!("{key}/");
                FILLED
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .retain(|k| k != &key && !k.starts_with(&under));
                // And a refusal of its build (core#1887): a claim made again is new storage.
                forget_claim_refusals(&under);
                if let Some(used) = DEPENDENCY_USED
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .as_mut()
                {
                    used.remove(&key);
                }
            }
        }
    }
    if count > desired {
        return Err(
            "admission_pending: the run's dependency claim budget is held by active or \
             unremovable claims"
                .into(),
        );
    }
    Ok(Some(admission))
}

/// Protect claims until the pod exists without holding admission during pod startup.
/// Dropping the guard releases its pending counts on both success and failure paths.
pub(crate) struct DependencyMount {
    namespace: String,
    claims: Vec<String>,
}

impl DependencyMount {
    pub(crate) fn mounted(&self) {
        for claim in &self.claims {
            note_dependency_use(&self.namespace, claim);
        }
    }
}

impl Drop for DependencyMount {
    fn drop(&mut self) {
        let mut pending = PENDING_MOUNTS.lock().unwrap_or_else(|p| p.into_inner());
        for claim in &self.claims {
            let key = format!("{}/{claim}", self.namespace);
            if let Some(count) = pending.get_mut(&key) {
                *count -= 1;
                if *count == 0 {
                    pending.remove(&key);
                }
            }
        }
    }
}

pub(crate) fn dependency_mounts<'a>(
    kube: &crate::k8s::Kube,
    ns: &str,
    names: impl IntoIterator<Item = &'a str>,
) -> Result<Option<DependencyMount>, String> {
    let claims: Vec<String> = names
        .into_iter()
        .filter(|n| n.starts_with(DEPENDENCY_PREFIX))
        .map(str::to_string)
        .collect();
    if claims.is_empty() {
        return Ok(None);
    }
    let _admission = dependency_admission(ns)?;
    for claim in &claims {
        let exists = kube.get_json(Some(ns), "pvc", claim)?.is_some_and(|c| {
            crate::k8s::is_owned_by(&c, &kube.owner)
                && c.pointer("/metadata/deletionTimestamp")
                    .is_none_or(|t| t.is_null())
        });
        if !exists {
            return Err(format!(
                "admission_pending: dependency claim pvc/{claim} was retired; retry its fill"
            ));
        }
    }
    // Validate the entire set first so a failed check leaves no pending registrations.
    {
        let mut pending = PENDING_MOUNTS.lock().unwrap_or_else(|p| p.into_inner());
        for claim in &claims {
            *pending.entry(format!("{ns}/{claim}")).or_default() += 1;
        }
    }
    Ok(Some(DependencyMount {
        namespace: ns.into(),
        claims,
    }))
}

// ---------------------------------------------------------------------------------------------
// The floor.
// ---------------------------------------------------------------------------------------------

/// One `node_modules` volume and where it goes in a side's tree.
#[derive(Debug, Clone)]
struct NmMount {
    dir: String,
    volume: String,
    /// The install failed on the repository's own inputs: its log, shown by the install check.
    failed: Option<String>,
    /// (core#1393) The declared native addons (`native_rebuild`) installed at its top: each gets a
    /// private tmpfs on its `build/` in the checks container, where the `native-build` check builds it.
    native: Vec<&'static str>,
    /// Present only for volumes built from engine-resolved lock bytes.
    resolved_lock: Option<String>,
}

/// What one side's container is made from.
#[derive(Debug, Clone)]
struct SidePlan {
    tree: String,
    entries: Vec<Entry>,
    git: Option<Arc<GitFiles>>,
    nm: Vec<NmMount>,
    cargo: bool,
}

/// One side's running container.
#[derive(Debug)]
struct Live {
    name: String,
    /// The `oom_kill` count read after the last check.
    oom_kills: u64,
    /// Which base export this container holds (the export directory's identity).
    export: Option<(u64, u64)>,
    /// Set when the container can no longer give evidence (it stopped answering, or a check
    /// rewrote the copied tree): every later check there could not run.
    dead: Option<String>,
    /// What every copied path holds, for the after-check comparison.
    expect: Vec<(String, Expect)>,
    /// The exit-code file id of the check last handed out ([`crate::k8s::floor::check_argv`]).
    rc: Option<String>,
    /// (core#2109) The acceptance pod's ConfigMap of case files: deleted after the pod.
    config_map: Option<String>,
    /// (core#2109) The `cases` container's `oom_kill` count read after its last case.
    cases_oom_kills: u64,
    /// (core#2109) The exit-code file id of the case last handed out in `cases`.
    cases_rc: Option<String>,
}

/// Why a container floor could not be prepared: `auto` falls back on these only.
#[derive(Debug)]
pub(crate) struct Unavailable(pub(crate) String);

/// What a fill did.
#[derive(Debug)]
enum Fill {
    Hit,
    Filled,
    /// The repository's own install failed (its log).
    Failed(String),
}

impl Fill {
    fn state(&self) -> &'static str {
        match self {
            Fill::Hit => "hit",
            Fill::Filled => "filled",
            Fill::Failed(_) => "failed",
        }
    }
}

/// One checks floor run: the head prepared, pods started on first use.
#[derive(Debug)]
pub(crate) struct ChecksFloor {
    /// The image builder (D2: the container CLI builds images only; it runs no check).
    rt: Runtime,
    /// Where this floor's pods run (PARITY B13).
    place: crate::k8s::floor::Place,
    /// The seat floor image: the pods' PID 1 loop.
    floor_image: String,
    tag: String,
    image_id: String,
    /// Derived once from the head plan used for the checks.
    deps_identity: Option<String>,
    git_dir: PathBuf,
    head_root: PathBuf,
    head_tree: String,
    base_commit: Option<String>,
    memory: String,
    jobs: u32,
    run_label: String,
    leaf: PathBuf,
    dirs: Vec<String>,
    /// Package directories in which the engine may resolve a missing lock.
    resolve_dirs: Vec<String>,
    plans: Mutex<[Option<Result<SidePlan, String>>; 2]>,
    seq: AtomicU32,
    live: Mutex<[Option<Live>; 2]>,
    record: Arc<Mutex<FloorRunner>>,
    /// (core#2109) The acceptance pass's case files (name to text): the head pod then carries the
    /// `cases` container and the engine's ConfigMap of these files ([`Self::set_acceptance`]).
    accept: Option<std::collections::BTreeMap<String, String>>,
    /// (core#2149) The ConfigMap of a refused start whose deletion the API server did not take:
    /// deleted again on drop (a start the quota refuses is retried, each with a ConfigMap of its
    /// own, but not once one is here).
    stray_maps: Mutex<Vec<String>>,
}

fn idx(tree: Tree) -> usize {
    match tree {
        Tree::Head => 0,
        Tree::Base => 1,
    }
}

impl ChecksFloor {
    /// Prepare a container floor for `worktree`: the runtime answers, the image is there (built on
    /// first use), the head's tree is known (`tree`: a guarded checkout's tree id; else the
    /// worktree's content snapshot), the image holds every tool the checks name, and every cache
    /// volume the HEAD needs is filled. The base is prepared only when a base check first needs
    /// it. `Err` is what the container cannot do here (`auto` falls back with it).
    pub(crate) fn prepare(
        worktree: &Path,
        ctx: &crate::repo_checks::FloorContext,
        tree: Option<&str>,
        leaf: &Path,
        detected: &[RepoCheck],
    ) -> Result<Self, Unavailable> {
        let no = Unavailable;
        let started = Instant::now();
        let git_dir = ctx
            .git_dir
            .clone()
            .ok_or_else(|| no("the floor has no pinned git dir to copy the tree from".into()))?;
        // What the container cannot do, decided from the inputs before anything starts.
        if let Some(why) = install_unavailable(detected) {
            return Err(no(why));
        }
        if let Some(Ok(Some(guide))) = ctx
            .base_head
            .as_deref()
            .map(|base| crate::floor_guide::load_base(worktree, &git_dir, base))
        {
            if let Some(g) = guide.checks.iter().find(|g| g.results.how.path.is_some()) {
                return Err(no(format!(
                    "the build guide's `{}` reads its results from a file; the container floor \
                     reads results from the output only",
                    g.name
                )));
            }
        }
        let rt = crate::container_floor::runtime().map_err(|e| no(e.describe().to_string()))?;
        let server = server_version(&rt).map_err(no)?;
        let platform = server.split(' ').next().unwrap_or("").to_string();
        if !platform.starts_with("linux/") {
            return Err(no(format!(
                "the container runtime's server is `{server}`, not linux"
            )));
        }
        let cpus = crate::container_floor::seat_cpus();
        let (memory, _, jobs) =
            memory_and_jobs(std::env::var(MEMORY_ENV).ok().as_deref(), cpus).map_err(no)?;
        let tag = image_tag();
        if !crate::container_floor::image_present(&rt, &tag) {
            static BUILD: Mutex<()> = Mutex::new(());
            let _one = BUILD.lock();
            if !crate::container_floor::image_present(&rt, &tag) {
                eprintln!("wicked-core: building the checks floor image {tag} (first use)");
                crate::container_floor::build_image(&rt, DOCKERFILE, &tag, &[]).map_err(no)?;
            }
        }
        let image_id = rt_run(
            &rt,
            &["image", "inspect", "--format", "{{.Id}}", &tag],
            PROBE,
        )
        .map_err(no)?;
        // Every tool a check names by bare name must be in the image (a repository whose checks
        // run `pytest` or `go` keeps the host floor under `auto`), and the runtime must count OOM
        // kills (cgroup v2 `memory.events` or v1 `memory.oom_control`): without that count an OOM
        // kill under a check that exits 0 could not be told from a pass.
        let mut tools: Vec<&str> = detected
            .iter()
            .filter_map(|c| c.argv.first().map(String::as_str))
            .filter(|b| !b.contains('/') && !b.is_empty())
            .collect();
        tools.sort_unstable();
        tools.dedup();
        let mut cmd: Vec<&str> = vec![
            "sh",
            "-c",
            "[ -r /sys/fs/cgroup/memory.events ] || [ -r /sys/fs/cgroup/memory/memory.oom_control ] \
             || echo '<no OOM accounting>'; for b do command -v \"$b\" >/dev/null 2>&1 || echo \"$b\"; done",
            "sh",
        ];
        cmd.extend(tools.iter().copied());
        // The cluster the floor's pods run on: the daemon's own (its state home holds the
        // kubeconfig `cluster install` wrote), answering, with a pod pids limit (B2).
        let floor_image =
            crate::container_floor::ensure_floor_image(&rt).map_err(|e| no(e.to_string()))?;
        let home = crate::k8s::engine_home()
            .ok_or_else(|| no("no state home for the cluster settings".into()))?;
        let kube = crate::k8s::kube_for(&home).map_err(|(_, e)| no(e))?;
        crate::k8s::cluster::probe_cached(&kube).map_err(|(_, e)| no(e))?;
        crate::k8s::cluster::ensure_pids_limited(&kube, &floor_image).map_err(|(_, e)| no(e))?;
        let place = crate::k8s::floor::Place::for_floor(kube, ctx.run_id.as_deref())
            .map_err(|e| no(format!("the run's namespace: {e}")))?;
        let missing = probe_tools(&place, &tag, &floor_image, &image_id, &cmd).map_err(no)?;
        if missing.contains("<no OOM accounting>") {
            return Err(no(
                "the container runtime exposes no OOM kill count (cgroup memory events)".into(),
            ));
        }
        if !missing.trim().is_empty() {
            return Err(no(format!(
                "the checks floor image has no {}",
                missing.split_whitespace().collect::<Vec<_>>().join(", ")
            )));
        }
        let head_tree = match tree {
            Some(t) if !t.is_empty() => t.to_string(),
            _ => {
                crate::worktree_guard::snapshot_through(worktree, &git_dir)
                    .map_err(|e| no(format!("the head tree could not be snapshotted: {e}")))?
                    .tree
            }
        };
        // Check the pinned tree even if the working copy has since changed.
        if detected.iter().any(engine_lockless_npm) {
            let entries = ls_tree(&git_dir, &head_tree).map_err(no)?;
            if let Some(why) =
                shrinkwrap_lockless(detected, |rel| entries.iter().any(|e| e.path == rel))
            {
                return Err(no(why));
            }
        }
        let run_label = ctx.run_id.clone().unwrap_or_else(|| "no-run".to_string());
        // The package dirs whose lockfile the floor mounts a node_modules for, and the cargo
        // workspaces it fetches: the root and every detected check's directory.
        let mut dirs: Vec<String> = vec![String::new()];
        for c in detected {
            if !dirs.contains(&c.dir) {
                dirs.push(c.dir.clone());
            }
        }
        let resolve_dirs = resolve_dirs(detected);
        let runtime = format!(
            "kubernetes {} (images built by {} {server})",
            place.kube.context,
            rt.cli.display()
        );
        let mut floor = ChecksFloor {
            rt,
            place,
            floor_image,
            tag: tag.clone(),
            image_id: image_id.clone(),
            deps_identity: None,
            git_dir,
            head_root: worktree.to_path_buf(),
            head_tree: head_tree.clone(),
            base_commit: ctx.base_head.clone(),
            memory: memory.clone(),
            jobs,
            run_label,
            leaf: leaf.to_path_buf(),
            dirs,
            resolve_dirs,
            plans: Mutex::new([None, None]),
            seq: AtomicU32::new(0),
            live: Mutex::new([None, None]),
            record: Arc::new(Mutex::new(FloorRunner {
                runner: "container".into(),
                fallback_reason: None,
                image: Some(format!("{tag}@{image_id}")),
                runtime: Some(runtime),
                platform: Some(platform),
                memory_cap: Some(memory),
                build_jobs: None,
                network: "none".into(),
                tree: Some(head_tree),
                caches: Vec::new(),
                containers: Vec::new(),
                prepare_ms: None,
                copy_in_ms: Some(0),
                platform_scope: Some(PLATFORM_SCOPE.to_string()),
            })),
            accept: None,
            stray_maps: Mutex::new(Vec::new()),
        };
        // The head's caches now: what the container cannot fill is a reason to fall back; what
        // fails on the repository's own inputs is the floor's evidence (`SidePlan` keeps it).
        floor.prepare_head().map_err(no)?;
        if let Ok(mut r) = floor.record.lock() {
            r.prepare_ms = Some(started.elapsed().as_millis() as u64);
        }
        Ok(floor)
    }

    /// (core#2109) Make this floor's head pod an acceptance pod for `files` (case file name to
    /// text). Set before the first check.
    pub(crate) fn set_acceptance(&mut self, files: std::collections::BTreeMap<String, String>) {
        self.accept = Some(files);
    }

    /// (core#2109) A floor over a prepared tree with no runtime, image or cluster probe: the fake
    /// kubectl rows of the acceptance pass.
    #[cfg(test)]
    // Its callers are the Unix-only fake-kubectl rows (Windows clippy).
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn for_test(
        place: crate::k8s::floor::Place,
        git_dir: &Path,
        head_root: &Path,
        head_tree: &str,
        leaf: &Path,
        dirs: Vec<String>,
        resolve_dirs: Vec<String>,
    ) -> Result<Self, String> {
        let mut floor = ChecksFloor {
            rt: Runtime::answering(PathBuf::from("/nonexistent/docker")),
            place,
            floor_image: "wicked-floor:test".into(),
            tag: "wicked-checks:test".into(),
            image_id: "sha256:test".into(),
            deps_identity: None,
            git_dir: git_dir.to_path_buf(),
            head_root: head_root.to_path_buf(),
            head_tree: head_tree.to_string(),
            base_commit: None,
            memory: "6g".into(),
            jobs: 1,
            run_label: "run".into(),
            leaf: leaf.to_path_buf(),
            dirs,
            resolve_dirs,
            plans: Mutex::new([None, None]),
            seq: AtomicU32::new(0),
            live: Mutex::new([None, None]),
            record: Arc::new(Mutex::new(FloorRunner {
                runner: "container".into(),
                network: "none".into(),
                ..FloorRunner::default()
            })),
            accept: None,
            stray_maps: Mutex::new(Vec::new()),
        };
        floor.prepare_head()?;
        Ok(floor)
    }

    // Establish the reuse key and the cached inputs together before any
    // journal, creator or base comparison can read the runner's identity.
    fn prepare_head(&mut self) -> Result<(), String> {
        let head = self.plan_side(Tree::Head)?;
        let pairs: Vec<_> = head
            .nm
            .iter()
            .filter_map(|m| {
                m.resolved_lock
                    .as_ref()
                    .map(|digest| (m.dir.clone(), digest.clone()))
            })
            .collect();
        self.deps_identity = deps_identity_of(&pairs);
        self.plans
            .get_mut()
            .map_err(|_| "the container floor's plan cache is poisoned".to_string())?[0] =
            Some(Ok(head));
        Ok(())
    }

    /// The runtime CLI (the report's launcher).
    pub(crate) fn cli(&self) -> String {
        self.rt.cli.to_string_lossy().into_owned()
    }

    /// The report's record of this floor.
    pub(crate) fn record(&self) -> FloorRunner {
        self.record.lock().map(|r| r.clone()).unwrap_or_default()
    }

    /// The record, readable after the floor is gone (the scratch that owns the floor drops it,
    /// with its pods, before its leaf can be retired).
    pub(crate) fn record_handle(&self) -> Arc<Mutex<FloorRunner>> {
        self.record.clone()
    }

    /// The identity a reusable result of this floor carries (creator records, journals, base
    /// records): a result taken in this image is never stood on by another runner, nor the reverse.
    pub(crate) fn posture(&self) -> String {
        posture_of(&self.image_id, self.deps_identity.as_deref())
    }

    /// The side's plan, made (and its caches filled) on first use.
    fn plan(&self, tree: Tree) -> Result<SidePlan, String> {
        if let Some(p) = self.plans.lock().ok().and_then(|p| p[idx(tree)].clone()) {
            return p;
        }
        let made = self.plan_side(tree);
        if let Ok(mut p) = self.plans.lock() {
            p[idx(tree)] = Some(made.clone());
        }
        made
    }

    /// Read `tree`'s entries and fill every cache volume it needs. `Err` is infrastructure (the
    /// runtime, the network, the object store), never the repository's own install failing.
    fn plan_side(&self, tree: Tree) -> Result<SidePlan, String> {
        let id = match tree {
            Tree::Head => self.head_tree.clone(),
            Tree::Base => self
                .base_commit
                .clone()
                .ok_or("the floor has no run base to copy in")?,
        };
        let entries = ls_tree(&self.git_dir, &id)?;
        let has = |rel: &str| entries.iter().any(|e| e.path == rel);
        let rel = |dir: &str, f: &str| {
            if dir.is_empty() {
                f.to_string()
            } else {
                format!("{dir}/{f}")
            }
        };
        let mut nm = Vec::new();
        let mut cargo = false;
        let mut caches = Vec::new();
        for dir in &self.dirs {
            // A lockfile with no manifest beside it is no npm package (the host floor's detection
            // reads the manifest too): nothing to install there.
            // npm's own choice of lockfile: a shrinkwrap wins over package-lock.json.
            let lock_name = ["npm-shrinkwrap.json", "package-lock.json"]
                .into_iter()
                .find(|f| has(&rel(dir, f)));
            let manifest = has(&rel(dir, "package.json"));
            let locked = match lock_name.filter(|_| manifest) {
                Some(lock_name) => {
                    if entries
                        .iter()
                        .any(|e| e.path == rel(dir, lock_name) && e.is_link())
                    {
                        // Its bytes are its referent's, which the floor would have to resolve the
                        // way npm does before it could vet them.
                        return Err(format!(
                            "`{}` is a link; the container floor reads only a lockfile it can vet",
                            rel(dir, lock_name)
                        ));
                    }
                    let lock = read_blob(&self.git_dir, &id, &rel(dir, lock_name))
                        .ok_or("the lockfile could not be read")?;
                    Some((lock, rel(dir, lock_name), false))
                }
                // (core#2159) A declared `npm ci` over a manifest with no lockfile in the tree the
                // pod copies: the engine resolves one, which the vet below reads as the tree's own.
                None if manifest && tree == Tree::Head && self.resolve_dirs.contains(dir) => {
                    Some((
                        self.filler().lock_for(&id, &entries, dir)?,
                        format!(
                            "the lockfile `{}` resolved for `{}`",
                            NPM_RESOLVE.join(" "),
                            rel(dir, "package.json")
                        ),
                        true,
                    ))
                }
                None => None,
            };
            if let Some((lock, named, resolved)) = locked {
                if let Some(dep) = git_dependency(&lock) {
                    // npm runs a git dependency's `prepare` even with scripts off, and the
                    // installer has the network: not something the container floor runs.
                    return Err(format!(
                        "{} installs a git dependency ({dep}), whose `prepare` script npm runs \
                         even with scripts off; the container floor's networked installer does not \
                         run repository-chosen code",
                        if resolved {
                            named
                        } else {
                            format!("`{named}`")
                        }
                    ));
                }
                // (core#1393) The addons the package's own `.wicked/checks.json` declares, read from
                // the tree the floor judges (validated against the allowlist, as the host floor's
                // detection does; a config that does not parse is not "none").
                let native = match read_blob(
                    &self.git_dir,
                    &id,
                    &rel(dir, crate::repo_checks::CONFIG_PATH),
                ) {
                    Some(raw) => {
                        crate::repo_checks::native_rebuild_in(&String::from_utf8_lossy(&raw))?
                    }
                    None => Vec::new(),
                };
                let volume = nm_volume(
                    &self.tag,
                    dir,
                    &lock,
                    &npm_inputs(&entries, &lock, &id),
                    &native,
                );
                let t = Instant::now();
                let filled = self.fill_nm(
                    &id,
                    &entries,
                    dir,
                    &volume,
                    &native,
                    resolved.then_some(lock.as_slice()),
                )?;
                let resolved_lock = resolved.then(|| sha256_hex(&lock));
                caches.push(CacheUse {
                    kind: "node_modules".into(),
                    volume: volume.clone(),
                    state: filled.state().into(),
                    fill_ms: (!matches!(filled, Fill::Hit)).then(|| t.elapsed().as_millis() as u64),
                    lock_sha256: resolved_lock.clone(),
                    lock_origin: resolved.then(|| {
                        format!(
                            "engine-resolved: `{}` in a resolve pod (scripts off, git refused) for \
                             `{}` at git tree {id}; copied only into the fill pod's tree, never \
                             into the worktree",
                            NPM_RESOLVE.join(" "),
                            rel(dir, "package.json")
                        )
                    }),
                });
                nm.push(NmMount {
                    dir: dir.clone(),
                    native: native.clone(),
                    volume,
                    resolved_lock,
                    failed: match filled {
                        Fill::Failed(log) => Some(log),
                        _ => None,
                    },
                });
            }
            let locked_here = has(&rel(dir, "Cargo.lock"));
            if !locked_here && has(&rel(dir, "Cargo.toml")) && !has("Cargo.lock") {
                // A cargo package with no lockfile resolves on the network, which the checks do
                // not have.
                return Err(format!(
                    "`{}` has no Cargo.lock to fetch from; the container floor's checks have no \
                     network to resolve one",
                    rel(dir, "Cargo.toml")
                ));
            }
            if locked_here {
                cargo = true;
                let lock = read_blob(&self.git_dir, &id, &rel(dir, "Cargo.lock"))
                    .ok_or("Cargo.lock could not be read")?;
                let marker = key16(&[
                    self.tag.as_bytes(),
                    dir.as_bytes(),
                    &lock,
                    &cargo_inputs(&entries, &id),
                ]);
                let t = Instant::now();
                let filled = self.fill_cargo(&id, &entries, dir, &marker)?;
                let ms = (!matches!(filled, Fill::Hit)).then(|| t.elapsed().as_millis() as u64);
                // One registry entry per side: the worst state of its workspaces' fetches.
                match caches
                    .iter_mut()
                    .find(|c: &&mut CacheUse| c.kind == "cargo-registry")
                {
                    Some(c) => {
                        if c.state == "hit" || filled.state() == "failed" {
                            c.state = filled.state().into();
                        }
                        if let Some(ms) = ms {
                            c.fill_ms = Some(c.fill_ms.unwrap_or(0) + ms);
                        }
                    }
                    None => caches.push(CacheUse {
                        kind: "cargo-registry".into(),
                        volume: CARGO_HOME_VOLUME.into(),
                        state: filled.state().into(),
                        fill_ms: ms,
                        lock_sha256: None,
                        lock_origin: None,
                    }),
                }
            }
        }
        if let Ok(mut r) = self.record.lock() {
            r.caches.extend(caches);
            if cargo {
                // What the checks really get: an operator's own value wins, as for the seats.
                r.build_jobs = Some(
                    std::env::var("CARGO_BUILD_JOBS")
                        .ok()
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(self.jobs),
                );
            }
        }
        let git = optional_floor_git(&self.git_dir, &id, tree, self.base_commit.as_deref());
        Ok(SidePlan {
            tree: id,
            entries,
            git,
            nm,
            cargo,
        })
    }

    /// The environment every check of a side sees inside, before a guide's own.
    fn env(&self, cargo: bool) -> Vec<(String, String)> {
        let mut env: Vec<(String, String)> = [
            ("PATH", PATH_IN),
            ("HOME", HOME),
            ("TMPDIR", "/tmp"),
            ("TMP", "/tmp"),
            ("TEMP", "/tmp"),
            ("XDG_CONFIG_HOME", "/home/floor/.config"),
            ("XDG_CACHE_HOME", "/home/floor/.cache"),
            ("npm_config_cache", "/home/floor/.npm"),
            ("npm_config_update_notifier", "false"),
            ("npm_config_fund", "false"),
            ("npm_config_audit", "false"),
            ("npm_config_offline", "true"),
            ("CI", "1"),
            ("NO_COLOR", "1"),
            ("FORCE_COLOR", "0"),
            ("PYTHONDONTWRITEBYTECODE", "1"),
            ("LANG", "C.UTF-8"),
            ("USER", "node"),
            ("LOGNAME", "node"),
            (MARKER_ENV, "container"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        if cargo {
            for (k, v) in [
                ("CARGO_HOME", CARGO_HOME_DIR),
                ("CARGO_TARGET_DIR", TARGET_DIR),
                ("CARGO_NET_OFFLINE", "true"),
            ] {
                env.push((k.into(), v.into()));
            }
            // The seat build table (debuginfo 0, incremental off) with jobs sized to the memory
            // cap; an operator's own value in the daemon's environment wins, as for the seats.
            let jobs = self.jobs as usize;
            for (k, v) in crate::worker_sandbox::floor_build_env(|| jobs, |k| std::env::var(k).ok())
            {
                let v = if k == "CARGO_BUILD_JOBS" && std::env::var(k).is_err() {
                    jobs.to_string()
                } else {
                    v
                };
                env.push((k.to_string(), v));
            }
        }
        env
    }

    fn work(tree: Tree) -> String {
        format!("/work/{}", side(tree))
    }

    /// Start `tree`'s container and copy its tree in.
    fn start(&self, tree: Tree, export: Option<(u64, u64)>) -> Result<Live, String> {
        let plan = self.plan(tree).map_err(|e| match tree {
            Tree::Head => e,
            Tree::Base => format!("the base could not be prepared: {e}"),
        })?;
        let t0 = Instant::now();
        let n = self.seq.fetch_add(1, Ordering::Relaxed);
        let run8: String = self
            .run_label
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
            .take(8)
            .collect();
        // A pod name: lowercase, digits and `-` only.
        let name = format!(
            "wfloor-{run8}-{}-{}-{n}",
            side(tree),
            &key16(&[
                self.leaf.to_string_lossy().as_bytes(),
                format!("{:?}{}", SystemTime::now(), std::process::id()).as_bytes()
            ])[..6]
        );
        let work = Self::work(tree);
        let mut pod = self.place.pod(&name, "floor", &self.tag, &self.floor_image);
        pod.memory_limit = crate::container_floor::k8s_memory(&self.memory);
        pod.memory_request = "1Gi".into();
        pod.env = self.env(plan.cargo);
        pod.empty = vec![
            (work.clone(), "8Gi".into()),
            ("/tmp".into(), "8Gi".into()),
            (HOME.into(), "2Gi".into()),
        ];
        // Every node_modules in place, read-only (relative workspace links resolve against its
        // package); the parents of a nested one are made as the checks' user first.
        for m in plan.nm.iter().filter(|m| m.failed.is_none()) {
            pod.claims
                .push((m.volume.clone(), nm_path(&work, &m.dir), true));
        }
        pod.mkdirs = nested_parents(&work, &plan.nm);
        // (core#1393) A declared native addon's `build/` (made empty by the fill) is this pod's
        // own scratch: the addon is built there by the `native-build` check and goes with the
        // pod. The claim stays read-only and unbuilt.
        for m in plan.nm.iter().filter(|m| m.failed.is_none()) {
            // (core#1424) The tool caches inside the read-only claim are this pod's own.
            for d in crate::k8s::render::NM_WRITABLE {
                pod.empty.push((
                    format!("{}/{d}", nm_path(&work, &m.dir)),
                    crate::k8s::render::NM_WRITABLE_SIZE.into(),
                ));
            }
            for n in &m.native {
                pod.empty.push((
                    format!("{}/{n}/build", nm_path(&work, &m.dir)),
                    "1Gi".into(),
                ));
            }
        }
        if plan.cargo && self.accept.is_some() {
            // (core#2109) Never the run leaf's target claim, which the verify floor builds into:
            // this pod's own, cold, and gone with it.
            pod.empty
                .push((TARGET_DIR.into(), ACCEPT_TARGET_SIZE.into()));
            pod.claims
                .push((CARGO_HOME_VOLUME.into(), CARGO_HOME_DIR.into(), true));
        } else if plan.cargo {
            // The run's target claim for this leaf and side: warm across the leaf's floors.
            let target = target_volume(&self.leaf, tree);
            admit_target_claim(
                &self.leaf,
                &self.place.kube,
                &self.place.ns,
                &target,
                MAX_TARGET_LEAVES,
            )?;
            // A claim still terminating (core#1714) is not warm: `claim` waits it out and
            // creates it afresh.
            let warm = self
                .place
                .kube
                .get_json(Some(&self.place.ns), "pvc", &target)
                .ok()
                .flatten()
                .is_some_and(|o| {
                    o.pointer("/metadata/deletionTimestamp")
                        .is_none_or(serde_json::Value::is_null)
                });
            self.place
                .claim(&target, &format!("{TARGET_CLAIM_GI}Gi"))
                .map_err(|e| format!("the cargo target claim: {e}"))?;
            if let Ok(mut r) = self.record.lock() {
                r.caches.push(CacheUse {
                    kind: "cargo-target".into(),
                    volume: target.clone(),
                    state: if warm { "hit" } else { "created" }.into(),
                    fill_ms: None,
                    lock_sha256: None,
                    lock_origin: None,
                });
            }
            pod.claims
                .push((CARGO_HOME_VOLUME.into(), CARGO_HOME_DIR.into(), true));
            pod.claims.push((target, TARGET_DIR.into(), false));
        }
        // (core#2109) An acceptance pod: the case files on a ConfigMap made before the pod, and
        // mounted only in its own `cases` container.
        let config_map = match &self.accept {
            Some(files) => {
                let cm = format!("acc-{name}");
                self.place.config_map(&cm, files).map_err(|e| {
                    self.drop_map(&cm);
                    format!("the acceptance case files were not admitted: {e}")
                })?;
                pod.cases = Some(crate::k8s::render::CasesContainer {
                    config_map: cm.clone(),
                    home: HOME.into(),
                    env: self.env(false),
                });
                Some(cm)
            }
            None => None,
        };
        let drop_config_map = || {
            if let Some(cm) = &config_map {
                self.drop_map(cm);
            }
        };
        if let Err(e) = self.place.start(&pod) {
            drop_config_map();
            return Err(format!("the floor pod did not start: {e}"));
        }
        // No repository code runs in a pod not proven offline, its node included (review r1).
        if let Err(e) = self.place.prove_offline(&name) {
            self.remove(&name);
            drop_config_map();
            return Err(e);
        }
        // From here on the pod is ours to remove, whatever fails.
        let expect = match self.copy_in(tree, &name, &plan) {
            Ok(x) => x,
            Err(e) => {
                self.remove(&name);
                drop_config_map();
                return Err(e);
            }
        };
        if let Ok(mut r) = self.record.lock() {
            r.containers.push(name.clone());
            r.copy_in_ms = Some(r.copy_in_ms.unwrap_or(0) + t0.elapsed().as_millis() as u64);
        }
        Ok(Live {
            name,
            oom_kills: 0,
            export,
            dead: None,
            expect,
            rc: None,
            config_map,
            cases_oom_kills: 0,
            cases_rc: None,
        })
    }

    /// Stream the side's files into `name` (every path under a mounted node_modules left out),
    /// then unpack each node_modules volume's nested tar. Returns what the copy holds.
    fn copy_in(
        &self,
        tree: Tree,
        name: &str,
        plan: &SidePlan,
    ) -> Result<Vec<(String, Expect)>, String> {
        let live_nm: Vec<&NmMount> = plan.nm.iter().filter(|m| m.failed.is_none()).collect();
        let mounted: Vec<String> = live_nm.iter().map(|m| nm_rel(&m.dir)).collect();
        // Nothing of the tree is written where a node_modules volume is mounted (read-only): not
        // a file under it, nor a tracked link in its place.
        let under = |p: &str, m: &str| p == m || p.starts_with(&format!("{m}/"));
        let entries: Vec<Entry> = plan
            .entries
            .iter()
            .filter(|e| !mounted.iter().any(|m| under(&e.path, m)))
            .cloned()
            .collect();
        let manifest = self
            .leaf
            .join(format!("container-mtimes-{}.json", side(tree)));
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let (times, next) = Mtimes::load(&manifest).assign(&entries, now);
        let work = Self::work(tree);
        let mut script = format!("set -e; tar -x -f - -C {work}");
        for m in &live_nm {
            let d = if m.dir.is_empty() {
                work.clone()
            } else {
                format!("{work}/{}", m.dir)
            };
            let nested = sh_quote(&format!("{d}/node_modules/{NESTED_TAR}"));
            // Another package's mounted node_modules below this one is never overwritten.
            let mut excludes = String::new();
            for o in live_nm.iter().filter(|o| o.dir != m.dir) {
                let rel = if m.dir.is_empty() {
                    Some(o.dir.as_str())
                } else {
                    o.dir.strip_prefix(&format!("{}/", m.dir))
                };
                if let Some(rel) = rel {
                    excludes.push_str(&format!(
                        " --exclude={} --exclude={}",
                        sh_quote(&format!("./{rel}/node_modules")),
                        sh_quote(&format!("./{rel}/node_modules/*"))
                    ));
                }
            }
            script.push_str(&format!(
                "; if [ -f {nested} ]; then tar -x -f {nested}{excludes} -C {}; fi",
                sh_quote(&d)
            ));
        }
        let mut c = self.place.exec(name, true);
        c.args(["sh", "-c", &script]);
        let mut held = Vec::new();
        let fed = run_fed(c, COPY, |w| {
            held = write_side_tar(
                &self.git_dir,
                &plan.tree,
                &entries,
                &times,
                plan.git.as_deref(),
                w,
            )?;
            Ok(())
        })
        .map_err(|e| format!("the tree copy-in: {e}"))?;
        match fed.status {
            Some(s) if s.success() && fed.fed.is_ok() => {}
            None => return Err(format!("the tree copy-in ran past {COPY:?}")),
            Some(s) => {
                return Err(format!(
                    "the tree copy-in failed ({s}{}): {}",
                    fed.fed.err().map(|e| format!("; {e}")).unwrap_or_default(),
                    tail(&fed.err, 6)
                ))
            }
        }
        next.save(&manifest);
        // The nested node_modules the volumes unpacked are writable by the checks' user like the
        // tree, so they are compared after every check too: what they hold now joins the copy's
        // record, in place of any tracked file they replaced.
        if !live_nm.is_empty() {
            let (dirs, files) = self.hash_nested(name, tree, &live_nm)?;
            held.retain(|(p, _)| !dirs.iter().any(|d| under(p, d)));
            held.extend(files);
        }
        Ok(held)
    }

    /// The nested node_modules directories the volumes' archives unpacked (relative to the side's
    /// root) and what every file under them holds, read inside the container.
    #[allow(clippy::type_complexity)]
    fn hash_nested(
        &self,
        name: &str,
        tree: Tree,
        nm: &[&NmMount],
    ) -> Result<(Vec<String>, Vec<(String, Expect)>), String> {
        const SCRIPT: &str = r#"import sys,json,hashlib,os,stat,tarfile
root=sys.argv[1]; dirs=[]; files=[]
for pkg in sys.argv[2:]:
    base=os.path.join(root,pkg) if pkg else root
    t=os.path.join(base,'node_modules','.wicked-nested.tar')
    if not os.path.isfile(t):
        continue
    with tarfile.open(t) as tf:
        for n in tf.getnames():
            parts=[x for x in n.split('/') if x not in ('','.')]
            if 'node_modules' in parts:
                d='/'.join(parts[:parts.index('node_modules')+1])
                d=(pkg+'/'+d) if pkg else d
                if d not in dirs:
                    dirs.append(d)
for d in dirs:
    top=os.path.join(root,d)
    if os.path.ismount(top) or not os.path.isdir(top) or os.path.islink(top):
        continue
    for cur,subs,names in os.walk(top):
        subs[:]=[s for s in subs if not os.path.ismount(os.path.join(cur,s))]
        for x in names+[s for s in subs if os.path.islink(os.path.join(cur,s))]:
            f=os.path.join(cur,x); rel=os.path.relpath(f,root); st=os.lstat(f)
            if stat.S_ISLNK(st.st_mode):
                files.append([rel,{'l':os.readlink(f)}])
            elif stat.S_ISREG(st.st_mode):
                h=hashlib.sha256()
                with open(f,'rb') as fh:
                    for b in iter(lambda: fh.read(1<<20), b''):
                        h.update(b)
                files.append([rel,{'f':[h.hexdigest(),bool(st.st_mode & 0o111)]}])
print(json.dumps({'dirs':dirs,'files':files}))
"#;
        let work = Self::work(tree);
        let mut c = self.place.exec(name, true);
        c.args(["python3", "-I", "-c", SCRIPT, &work]);
        c.args(nm.iter().map(|m| m.dir.as_str()));
        let fed = run_fed(c, VERIFY, |_| Ok(()))?;
        if !fed.status.is_some_and(|s| s.success()) {
            return Err(format!(
                "the unpacked node_modules could not be read: {}",
                tail(&fed.err, 4)
            ));
        }
        #[derive(Deserialize)]
        struct Out {
            dirs: Vec<String>,
            files: Vec<(String, serde_json::Value)>,
        }
        let out: Out = serde_json::from_slice(&fed.out).map_err(|e| e.to_string())?;
        let files = out
            .files
            .into_iter()
            .filter_map(|(p, v)| {
                if let Some(l) = v.get("l").and_then(|l| l.as_str()) {
                    return Some((p, Expect::Link(l.to_string())));
                }
                let f = v.get("f")?.as_array()?;
                Some((
                    p,
                    Expect::File(f.first()?.as_str()?.to_string(), f.get(1)?.as_bool()?),
                ))
            })
            .collect();
        Ok((out.dirs, files))
    }

    fn remove(&self, name: &str) {
        self.place.delete(name);
    }

    /// (core#2149) The ConfigMap `cm` of a start that failed, deleted; kept for the drop to delete
    /// again when the API server did not take the deletion.
    fn drop_map(&self, cm: &str) {
        if !self.place.delete_config_map(cm) {
            if let Ok(mut s) = self.stray_maps.lock() {
                s.push(cm.to_string());
            }
        }
    }

    /// (core#2149) Whether a failed start left a ConfigMap the API server would not delete: the
    /// acceptance pass then stops waiting for quota headroom, so at most one is left to the drop.
    pub(crate) fn has_stray_maps(&self) -> bool {
        self.stray_maps.lock().map_or(true, |s| !s.is_empty())
    }

    /// A side's pod gone, then (core#2109) its ConfigMap of case files.
    fn retire(&self, l: &Live) {
        self.remove(&l.name);
        if let Some(cm) = &l.config_map {
            self.place.delete_config_map(cm);
        }
    }

    /// (core#2109) Start the head pod now, when no check has yet: the acceptance pass orders its
    /// steps around the pod. Answers its name.
    pub(crate) fn start_head(&self) -> Result<String, String> {
        let mut live = self
            .live
            .lock()
            .map_err(|_| "the container floor's state is poisoned".to_string())?;
        let slot = &mut live[idx(Tree::Head)];
        if slot.is_none() {
            *slot = Some(self.start(Tree::Head, None)?);
        }
        Ok(slot.as_ref().expect("started above").name.clone())
    }

    /// The head pod's name, while it can still give evidence.
    fn head_alive(live: &[Option<Live>; 2]) -> Result<&Live, String> {
        let l = live[idx(Tree::Head)]
            .as_ref()
            .ok_or("the acceptance pod was not started")?;
        match &l.dead {
            Some(why) => Err(why.clone()),
            None => Ok(l),
        }
    }

    /// (core#2109) The exec of `argv` in the head pod's `cases` container, outside the check
    /// wrapper (the self-check and the ready probe; the caller bounds it).
    pub(crate) fn cases_exec(&self, argv: &[&str]) -> Result<Command, String> {
        let live = self
            .live
            .lock()
            .map_err(|_| "the container floor's state is poisoned".to_string())?;
        let l = Self::head_alive(&live)?;
        let mut c = self.place.exec_in(&l.name, crate::k8s::floor::CASES, false);
        c.args(argv);
        Ok(c)
    }

    /// (core#2109) Whether the exec of the check last handed out in `checks` (the held server)
    /// ended with its own exit code: `Some(reason)` when kubectl's `seen` has no matching rc file
    /// (the exec failed or its stream was lost), so the server's end is no evidence.
    pub(crate) fn served_exit_lost(&self, seen: Option<i32>) -> Option<String> {
        let Ok(mut live) = self.live.lock() else {
            return Some("floor infrastructure: the container floor's state is poisoned".into());
        };
        let l = live[idx(Tree::Head)].as_mut()?;
        let Some(seen) = seen else {
            return Some(
                "floor infrastructure: the server's exec ended with no exit code — not a failure \
                 of the change"
                    .into(),
            );
        };
        let rc = l.rc.take().and_then(|id| {
            self.place
                .run(&l.name, &["sh", "-c", RC_READ, "rc", &id], REAP)
                .ok()
        });
        crate::k8s::floor::rc_verdict(Some(seen), rc.as_deref().filter(|r| !r.trim().is_empty()))
    }

    /// (core#2109) The exec of one case in the head pod's `cases` container: `argv` under the fixed
    /// wrapper in `cwd`, with `extra_env`, writing its exit code to the container's own rc dir.
    pub(crate) fn case_command(
        &self,
        cwd: &str,
        extra_env: &[(String, String)],
        argv: &[String],
    ) -> Result<Command, String> {
        let mut live = self
            .live
            .lock()
            .map_err(|_| "the container floor's state is poisoned".to_string())?;
        Self::head_alive(&live)?;
        let l = live[idx(Tree::Head)].as_mut().expect("alive above");
        let rc_id = crate::k8s::floor::rc_id();
        l.cases_rc = Some(rc_id.clone());
        let mut c = self.place.exec_in(&l.name, crate::k8s::floor::CASES, false);
        c.args(crate::k8s::floor::check_argv(&rc_id, cwd, extra_env, argv));
        Ok(c)
    }

    /// (core#2109) After a case: end what it left running in `cases` only (the served process in
    /// `checks` lives on), then say whether its exit can stand: its own rc file agrees with
    /// kubectl's, and neither container saw an OOM kill. An OOM kill in `checks` may have taken
    /// the server, so the pod is then dead: no later case stands on it.
    pub(crate) fn after_case(&self, seen: Option<i32>) -> Option<String> {
        use crate::k8s::floor::{CASES, CONTAINER};
        let Ok(mut live) = self.live.lock() else {
            return Some("floor infrastructure: the container floor's state is poisoned".into());
        };
        let l = live[idx(Tree::Head)].as_mut()?;
        if let Some(why) = &l.dead {
            return Some(why.clone());
        }
        let _ = self.place.run_in(
            &l.name,
            CASES,
            &["sh", "-c", "kill -9 -1 2>/dev/null; exit 0"],
            REAP,
        );
        let rc = match l.cases_rc.take() {
            Some(id) => self
                .place
                .run_in(&l.name, CASES, &["sh", "-c", RC_READ, "rc", &id], REAP)
                .ok(),
            None => None,
        };
        let lost =
            crate::k8s::floor::rc_verdict(seen, rc.as_deref().filter(|r| !r.trim().is_empty()));
        let mut counts = [0u64; 2];
        for (i, c) in [CONTAINER, CASES].into_iter().enumerate() {
            match self.place.run_in(&l.name, c, &["sh", "-c", OOM_READ], REAP) {
                // A count that cannot be read is no proof that no process was killed.
                Ok(e) => match oom_count(&e) {
                    Some(n) => counts[i] = n,
                    None => {
                        let why = format!(
                            "floor infrastructure: the acceptance pod's {c} container gave no OOM \
                             kill count — not a failure of the change"
                        );
                        l.dead = Some(why.clone());
                        return Some(why);
                    }
                },
                Err(e) => {
                    let why = format!(
                        "floor infrastructure: the acceptance pod's {c} container stopped \
                         answering ({e}) — not a failure of the change"
                    );
                    l.dead = Some(why.clone());
                    return Some(why);
                }
            }
        }
        let server_oom = counts[0] > l.oom_kills;
        let case_oom = counts[1] > l.cases_oom_kills;
        l.oom_kills = counts[0];
        l.cases_oom_kills = counts[1];
        if server_oom {
            let why = format!(
                "floor infrastructure: the served code's container (checks) ran out of memory \
                 (cap {}, {MEMORY_ENV}) during the acceptance pass — not a failure of the change",
                self.memory
            );
            l.dead = Some(why.clone());
            return Some(why);
        }
        if case_oom {
            return Some(
                "floor infrastructure: the cases container ran out of memory (cap 1Gi) and the \
                 kernel killed a process of this case — not a failure of the change"
                    .into(),
            );
        }
        lost
    }

    /// The pod exec for one check: `root` must be the floor's head worktree (a head check) or the
    /// base export (a base check, whose identity picks the base pod: a fresh export is a fresh
    /// pod). `Err` is a reason the check could not run.
    pub(crate) fn command(
        &self,
        tree: Tree,
        root: &Path,
        check: &str,
        dir: &str,
        argv: &[String],
        extra_env: &[(String, String)],
    ) -> Result<Command, String> {
        if argv.is_empty() {
            return Err("empty argv".into());
        }
        let export = match tree {
            Tree::Head => {
                if !same_dir(root, &self.head_root) {
                    return Err(format!(
                        "the container floor runs head checks only in the floor's worktree, not \
                         `{}`",
                        root.display()
                    ));
                }
                None
            }
            Tree::Base => Some(dir_identity(root)?),
        };
        let mut live = self
            .live
            .lock()
            .map_err(|_| "the container floor's state is poisoned".to_string())?;
        let slot = &mut live[idx(tree)];
        let stale = slot.as_ref().is_some_and(|l| l.export != export);
        if stale {
            if let Some(old) = slot.take() {
                self.retire(&old);
            }
        }
        if slot.is_none() {
            *slot = Some(self.start(tree, export)?);
        }
        let l = slot.as_mut().expect("started above");
        let rc_id = crate::k8s::floor::rc_id();
        l.rc = Some(rc_id.clone());
        let l = &*l;
        if let Some(why) = &l.dead {
            return Err(why.clone());
        }
        let cwd = if dir.is_empty() {
            Self::work(tree)
        } else {
            format!("{}/{dir}", Self::work(tree))
        };
        // The floor's own install step is the cache volume an install container filled for this
        // side: the checks have no network and node_modules is mounted read-only, so the step
        // checks the fill is complete and shows its log (or the failed install's), instead of
        // running npm again.
        let lockless = check == "install" && lockless_argv(argv);
        let fill = (check == "install"
            && ((argv.len() >= 2 && argv[0] == "npm" && argv[1] == "ci") || lockless))
            .then(|| {
                self.plan(tree)
                    .ok()
                    .and_then(|p| p.nm.into_iter().find(|m| m.dir == dir))
            })
            .flatten();
        // (core#1393) The native build of a package whose fill FAILED says so and fails, whatever
        // the copied tree holds: its addon was never mounted from a fill that met the declaration.
        let failed_fill = (check == crate::repo_checks::NATIVE_BUILD_CHECK)
            .then(|| {
                self.plan(tree)
                    .ok()
                    .and_then(|p| p.nm.into_iter().find(|m| m.dir == dir))
                    .and_then(|m| m.failed)
            })
            .flatten();
        if let Some(log) = failed_fill {
            let argv = vec![
                "sh".to_string(),
                "-c".into(),
                "printf '%s\\n' \"$1\"; exit 1".into(),
                "native-build".into(),
                format!(
                    "wicked-core: the dependency fill this native build needs failed in the \
                     install container:\n{log}"
                ),
            ];
            let mut c = self.place.exec(&l.name, false);
            c.args(crate::k8s::floor::check_argv(&rc_id, &cwd, &[], &argv));
            return Ok(c);
        }
        let argv: Vec<String> = match fill {
            Some(NmMount {
                failed: Some(log),
                resolved_lock,
                ..
            }) => vec![
                "sh".into(),
                "-c".into(),
                "printf '%s\\n' \"$1\"; exit 1".into(),
                "install".into(),
                format!(
                    "wicked-core: `{}`{} failed in the install container:\n{log}",
                    NPM_FILL.join(" "),
                    from_resolved(resolved_lock.is_some())
                ),
            ],
            Some(m) => vec![
                "sh".into(),
                "-c".into(),
                format!(
                    "echo 'wicked-core: node_modules is the floor cache volume {vol} (filled by \
                     `{cmd}`{from} in an install container with the network; mounted read-only \
                     here)'; test -f node_modules/{COMPLETE} && cat node_modules/{INSTALL_LOG}",
                    vol = m.volume,
                    cmd = NPM_FILL.join(" "),
                    from = from_resolved(m.resolved_lock.is_some()),
                ),
            ],
            // A second, independent base resolution would make the comparison unreliable.
            None if lockless => vec![
                "sh".into(),
                "-c".into(),
                "printf '%s\\n' \"$1\"; exit 1".into(),
                "install".into(),
                "wicked-core: no prepared dependencies for this package. The engine resolves a missing lockfile only for the head tree.".into(),
            ],
            None => argv.to_vec(),
        };
        // The fixed wrapper enters `cwd`, sets the guide's environment, ends what the check left
        // running and writes its exit code for [`ChecksFloor::after`] (B13).
        let mut c = self.place.exec(&l.name, false);
        c.args(crate::k8s::floor::check_argv(
            &rc_id, &cwd, extra_env, &argv,
        ));
        Ok(c)
    }

    /// (core#1157) `git <args>` in the head side's pod, at the copy's root (no hooks, no optional
    /// locks): what a check left outside the tree is listed where it ran. Starts the side's pod
    /// when no check has yet, as the first check would. `Err` when the pod is gone or git fails
    /// there (the copy's `.git` is best effort): the caller treats that as "cannot be listed".
    pub(crate) fn git_at_head(&self, args: &[&str]) -> Result<Vec<u8>, String> {
        let mut live = self
            .live
            .lock()
            .map_err(|_| "the container floor's state is poisoned".to_string())?;
        let slot = &mut live[idx(Tree::Head)];
        if slot.is_none() {
            *slot = Some(self.start(Tree::Head, None)?);
        }
        let l = slot.as_ref().expect("started above");
        if let Some(why) = &l.dead {
            return Err(why.clone());
        }
        let work = Self::work(Tree::Head);
        let mut argv = vec![
            "env",
            "GIT_OPTIONAL_LOCKS=0",
            "git",
            "-C",
            work.as_str(),
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
        ];
        argv.extend(args);
        self.place.run(&l.name, &argv, REAP).map(String::into_bytes)
    }

    /// After a check in `tree`'s container: end everything it left running, then say whether it
    /// can stand as evidence. `Some(reason)` when the container ran out of memory during it,
    /// stopped answering, or the copied tree no longer holds what was copied in — whatever the
    /// check's exit code.
    /// `seen` = the exit code kubectl reported for the check (`None`: it ran past its deadline
    /// or was ended by a signal); it stands only when the check's own exit-code file agrees.
    pub(crate) fn after(&self, tree: Tree, seen: Option<i32>) -> Option<String> {
        let Ok(mut live) = self.live.lock() else {
            return Some("floor infrastructure: the container floor's state is poisoned".into());
        };
        let l = live[idx(tree)].as_mut()?;
        if let Some(why) = &l.dead {
            return Some(why.clone());
        }
        // A client killed at the deadline leaves the check running in the pod: ended here.
        let _ = self.place.run(
            &l.name,
            &["sh", "-c", "kill -9 -1 2>/dev/null; exit 0"],
            REAP,
        );
        // This check's own file only (review r1): a file an earlier check left can never stand
        // for one whose exec never started.
        let rc = match l.rc.take() {
            Some(id) => self
                .place
                .run(&l.name, &["sh", "-c", RC_READ, "rc", &id], REAP)
                .ok(),
            None => None,
        };
        let lost =
            crate::k8s::floor::rc_verdict(seen, rc.as_deref().filter(|r| !r.trim().is_empty()));
        // The OOM counter (cgroup v2 `memory.events`, else v1 `memory.oom_control`; preparing the
        // floor refused a runtime with neither); an exec that fails is a container that stopped
        // answering.
        let events = match self.place.run(&l.name, &["sh", "-c", OOM_READ], REAP) {
            Ok(e) => e,
            Err(e) => {
                let why = format!(
                    "floor infrastructure: the checks container stopped answering ({e}) — not \
                     a failure of the change"
                );
                l.dead = Some(why.clone());
                return Some(why);
            }
        };
        let kills = oom_kills(&events);
        let oom = (kills > l.oom_kills).then(|| {
            format!(
                "floor infrastructure: the checks container ran out of memory (cap {}, \
                 {MEMORY_ENV}) and the kernel killed a process of this check — not a failure of \
                 the change",
                self.memory
            )
        });
        l.oom_kills = kills;
        // The copy is compared whatever else happened: a later check never runs on a rewritten
        // tree, and a rewrite is never blamed on the next check.
        let changed = match self.verify(&l.name, tree, &l.expect) {
            Ok(changed) if changed.is_empty() => None,
            Ok(changed) => Some(format!(
                "the check changed tracked files of the tree it was judging ({}): what ran after \
                 it ran on another tree, so the floor stands on nothing here",
                changed.join(", ")
            )),
            Err(e) => Some(format!(
                "floor infrastructure: the copied tree could not be compared after the check ({e})"
            )),
        };
        if let Some(why) = &changed {
            l.dead = Some(why.clone());
        }
        changed.or(oom).or(lost)
    }

    /// The paths of the copy that no longer hold what was copied in (at most 20 named, then a
    /// count), compared inside the container by its own python, isolated (`-I`).
    fn verify(
        &self,
        name: &str,
        tree: Tree,
        expect: &[(String, Expect)],
    ) -> Result<Vec<String>, String> {
        // A raw string: a `\` line continuation would strip the indentation python needs.
        const SCRIPT: &str = r#"import sys,json,hashlib,os,stat
root=sys.argv[1]; m=json.load(sys.stdin); bad=[]; dirs={}
def real_dir(d):
    # Every parent is walked without following a link: a check that swapped a directory for a
    # link to a copy elsewhere is a change even when the bytes there match.
    if d in dirs:
        return dirs[d]
    try:
        st=os.lstat(os.path.join(root,d)) if d else os.lstat(root)
        ok=stat.S_ISDIR(st.st_mode)
    except OSError:
        ok=False
    if ok and d:
        ok=real_dir(os.path.dirname(d))
    dirs[d]=ok
    return ok
for p,e in m:
    k,v=next(iter(e.items()))
    f=os.path.join(root,p)
    try:
        if not real_dir(os.path.dirname(p)):
            ok=False
        elif k=='l':
            ok=os.path.islink(f) and os.readlink(f)==v
        else:
            st=os.lstat(f)
            ok=stat.S_ISREG(st.st_mode) and bool(st.st_mode & 0o111)==v[1]
            if ok:
                h=hashlib.sha256()
                with open(f,'rb') as fh:
                    for b in iter(lambda: fh.read(1<<20), b''):
                        h.update(b)
                ok=h.hexdigest()==v[0]
    except OSError:
        ok=False
    if not ok:
        bad.append(p)
print(json.dumps({'n':len(bad),'paths':bad[:20]}))
"#;
        let body = serde_json::to_vec(expect).map_err(|e| e.to_string())?;
        let work = Self::work(tree);
        let mut c = self.place.exec(name, true);
        c.args(["python3", "-I", "-c", SCRIPT, &work]);
        let fed = run_fed(c, VERIFY, |w| w.write_all(&body).map_err(|e| e.to_string()))?;
        if !fed.status.is_some_and(|s| s.success()) {
            return Err(format!(
                "the comparison did not finish: {}",
                tail(&fed.err, 4)
            ));
        }
        let v: serde_json::Value = serde_json::from_slice(&fed.out).map_err(|e| e.to_string())?;
        let n = v["n"].as_u64().unwrap_or(0) as usize;
        let mut paths: Vec<String> = v["paths"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|p| p.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if n > paths.len() {
            paths.push(format!("{} more", n - paths.len()));
        }
        Ok(paths)
    }

    /// The fill side of this floor (B14).
    fn filler(&self) -> Filler<'_> {
        Filler {
            place: &self.place,
            tag: &self.tag,
            floor_image: &self.floor_image,
            memory: &self.memory,
            git_dir: &self.git_dir,
        }
    }

    fn fill_nm(
        &self,
        tree: &str,
        entries: &[Entry],
        dir: &str,
        volume: &str,
        native: &[&str],
        lock: Option<&[u8]>,
    ) -> Result<Fill, String> {
        self.filler()
            .fill_nm(tree, entries, dir, volume, native, lock)
    }

    fn fill_cargo(
        &self,
        tree: &str,
        entries: &[Entry],
        dir: &str,
        marker: &str,
    ) -> Result<Fill, String> {
        self.filler().fill_cargo(tree, entries, dir, marker)
    }
}

/// What a cache fill needs (B14): the place, the images, the memory cap and the git dir the
/// tree is read from. A floor's ([`ChecksFloor::filler`]) or a seat's ([`seat_node_modules`]).
pub(crate) struct Filler<'a> {
    pub(crate) place: &'a crate::k8s::floor::Place,
    pub(crate) tag: &'a str,
    pub(crate) floor_image: &'a str,
    pub(crate) memory: &'a str,
    pub(crate) git_dir: &'a Path,
}

impl Filler<'_> {
    /// Fill the run's claim `volume` with the `node_modules` of [`NPM_FILL`] in `dir` (once per
    /// key and run, in a fill pod: B14), from `lock` when the engine resolved it (core#2159: then
    /// `<dir>/package-lock.json` in the fill's copy only).
    fn fill_nm(
        &self,
        tree: &str,
        entries: &[Entry],
        dir: &str,
        volume: &str,
        native: &[&str],
        lock: Option<&[u8]>,
    ) -> Result<Fill, String> {
        let key = format!("{}/{volume}", self.place.ns);
        let _lock = lock_volume(&format!("{}-{volume}", self.place.ns))?;
        if filled(&key) {
            note_dependency_use(&self.place.ns, volume);
            return Ok(Fill::Hit);
        }
        self.place
            .claim(volume, &format!("{DEPENDENCY_CLAIM_GI}Gi"))
            .map_err(|e| format!("the node_modules claim: {e}"))?;
        let pkg = sh_quote(&if dir.is_empty() {
            "/work/t".to_string()
        } else {
            format!("/work/t/{dir}")
        });
        let cmd = NPM_FILL.join(" ");
        // (core#1393) Each declared native addon must be installed at the top of this
        // `node_modules`; its empty `build/` is made here, the mount point the checks container
        // puts a private tmpfs on, where the addon is built per floor (the `native-build` check).
        // Nothing is built in this (shared) volume, and nothing of the repository runs.
        let addons: String = native
            .iter()
            .map(|n| {
                let n = sh_quote(n);
                // A link (a workspace or `file:` package) is refused: its `build/` is not the
                // installed dependency's, and a mount there would follow the link.
                format!(
                    "if test -L node_modules/{n} || ! test -f node_modules/{n}/package.json; then \
                     echo \"wicked-core: native_rebuild names {n}, which this lockfile does not \
                     install as a dependency at the top of node_modules\"; exit 3; fi; \
                     mkdir -p node_modules/{n}/build; "
                )
            })
            .collect();
        // (core#1424) The mount points of the floor's and seats' writable tool caches.
        let writable: String = crate::k8s::render::NM_WRITABLE
            .iter()
            .map(|d| format!("node_modules/{d}"))
            .collect::<Vec<_>>()
            .join(" ");
        let mark = format!("{OOM_BEFORE_MARK} touch {FILL_DIR}/{COMPLETE}");
        // A claim already complete is a hit; one without its marker is a fill that died, emptied
        // and filled again. A node_modules the tree tracks is not the install's: removed before
        // it, so the nested archive holds npm's output only.
        let script = format!(
            "set -e; if [ -f {FILL_DIR}/{COMPLETE} ]; then echo WICKED-HIT; exit 0; fi; \
             find {FILL_DIR} -mindepth 1 -delete; \
             mkdir -p /work/t; tar -x -f - -C /work/t; cd {pkg}; \
             find . -mindepth 1 -name node_modules -prune -exec rm -rf {{}} +; \
             echo WICKED-FILL-START; \
             if ! {cmd} > {FILL_DIR}/{INSTALL_LOG} 2>&1; then tail -n 60 {FILL_DIR}/{INSTALL_LOG}; exit 3; fi; \
             mkdir -p node_modules {writable}; {addons}\
             find node_modules -mindepth 1 -maxdepth 1 -exec cp -a -t {FILL_DIR} {{}} + ; \
             find . -path ./node_modules -prune -o -type d -name node_modules -prune -print0 \
               | tar --null -T - -c -f {FILL_DIR}/{NESTED_TAR}; \
             {mark}"
        );
        let lock_at = if dir.is_empty() {
            "package-lock.json".to_string()
        } else {
            format!("{dir}/package-lock.json")
        };
        let (got, _) = self.run_install(
            tree,
            entries,
            &format!("fill-{volume}"),
            Some(volume),
            lock.map(|l| (lock_at.as_str(), l)),
            &[
                // Nothing the repository's `.npmrc` names runs here: scripts off, and the programs
                // npm may start pinned to the image's own (environment values win over `.npmrc`).
                // A git dependency (whose `prepare` npm runs regardless) was refused above.
                ("npm_config_ignore_scripts", "true"),
                ("npm_config_git", "/usr/bin/git"),
                ("npm_config_script_shell", "/bin/sh"),
                ("npm_config_shell", "/bin/sh"),
            ],
            &script,
            "https://registry.npmjs.org/",
            "the npm registry",
        )?;
        if matches!(got, Fill::Hit | Fill::Filled) {
            mark_filled(&key);
        }
        Ok(got)
    }

    /// (core#2159) [`Self::resolve_lock`], once per run namespace and npm inputs (the tree
    /// included: a manifest can install the tree's own bytes): a later floor or seat of the run
    /// over the same tree reuses the lockfile, and with it the filled volume (core#2162: the
    /// acceptance floor and the seats share it).
    fn lock_for(&self, tree: &str, entries: &[Entry], dir: &str) -> Result<Vec<u8>, String> {
        let key = resolve_key(&self.place.ns, self.tag, dir, entries, tree);
        // One resolve per key at a time: a second caller waits, then reuses the first's lockfile
        // (its pod name is the key's: never two at once).
        let _one = lock_volume(&key.replace('/', "-"))?;
        if let Some(lock) = resolved_lock(&key) {
            return Ok(lock);
        }
        let lock = self.resolve_lock(tree, entries, dir, &key)?;
        if let Ok(mut r) = RESOLVED.lock() {
            r.push((key, lock.clone()));
        }
        Ok(lock)
    }

    /// (core#2159) The lockfile [`NPM_RESOLVE`] writes for `dir`'s manifest, in a fill pod with
    /// no claim (`resolve-<key>`): the registry's package metadata only, read under the fill's
    /// own pinned npm settings. `Err` when npm cannot resolve it (its log) or the pod fails.
    fn resolve_lock(
        &self,
        tree: &str,
        entries: &[Entry],
        dir: &str,
        key: &str,
    ) -> Result<Vec<u8>, String> {
        let pkg = sh_quote(&if dir.is_empty() {
            "/work/t".to_string()
        } else {
            format!("/work/t/{dir}")
        });
        let cmd = NPM_RESOLVE.join(" ");
        let script = format!(
            "set -e; mkdir -p /work/t; tar -x -f - -C /work/t; cd {pkg}; \
             find . -mindepth 1 -name node_modules -prune -exec rm -rf {{}} +; \
             echo WICKED-FILL-START; \
             if ! {cmd} > /tmp/resolve.log 2>&1; then tail -n 60 /tmp/resolve.log; exit 3; fi; \
             if [ ! -f package-lock.json ]; then echo 'wicked-core: npm wrote no package-lock.json \
             in this dir (a workspace member is resolved at its workspace root, which this floor \
             does not do)'; exit 4; fi; \
             echo {LOCK_MARK}; cat package-lock.json; echo; echo {LOCK_END}"
        );
        let name = format!("resolve-{}", key.rsplit('/').next().unwrap_or(key));
        let (got, out) = self.run_install(
            tree,
            entries,
            &name,
            None,
            None,
            RESOLVE_ENV,
            &script,
            "https://registry.npmjs.org/",
            "the npm registry",
        )?;
        if let Fill::Failed(log) = got {
            return Err(format!(
                "`{cmd}` could not resolve a lockfile for `{}`: {}",
                if dir.is_empty() {
                    "package.json".to_string()
                } else {
                    format!("{dir}/package.json")
                },
                tail(log.as_bytes(), 12)
            ));
        }
        // The lockfile is what `cat` printed between the marker lines (the `echo` before the end
        // line is the separator), and must be a JSON object.
        let lock = out
            .split_once(&format!("{LOCK_MARK}\n"))
            .and_then(|(_, rest)| rest.rsplit_once(&format!("\n{LOCK_END}\n")))
            .map(|(lock, _)| lock.as_bytes().to_vec())
            .ok_or_else(|| format!("`{cmd}` printed no lockfile"))?;
        serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&lock)
            .map_err(|e| format!("`{cmd}` printed a lockfile that does not parse: {e}"))?;
        Ok(lock)
    }

    /// Fetch `dir`'s Cargo.lock into the run's cargo home claim (once per lockfile, `marker`).
    /// The copy leaves out every `.cargo` directory and `rust-toolchain` file, and every compiler
    /// wrapper is overridden, so cargo runs no repository-configured program while it has the
    /// network.
    fn fill_cargo(
        &self,
        tree: &str,
        entries: &[Entry],
        dir: &str,
        marker: &str,
    ) -> Result<Fill, String> {
        let key = format!("{}/{CARGO_HOME_VOLUME}/{marker}", self.place.ns);
        let _lock = lock_volume(&format!("{}-{CARGO_HOME_VOLUME}", self.place.ns))?;
        if filled(&key) {
            return Ok(Fill::Hit);
        }
        self.place
            .claim(CARGO_HOME_VOLUME, &format!("{CARGO_HOME_CLAIM_GI}Gi"))
            .map_err(|e| format!("the cargo home claim: {e}"))?;
        let file = format!(".wicked-fetched/{marker}");
        let pkg = sh_quote(&if dir.is_empty() {
            "/work/t".to_string()
        } else {
            format!("/work/t/{dir}")
        });
        let script = format!(
            "set -e; if [ -f {FILL_DIR}/{file} ]; then echo WICKED-HIT; exit 0; fi; \
             mkdir -p /work/t; tar -x -f - -C /work/t; cd {pkg}; echo WICKED-FILL-START; \
             if ! cargo fetch --locked --config 'build.rustc=\"rustc\"' \
               --config 'build.rustc-wrapper=\"\"' --config 'build.rustc-workspace-wrapper=\"\"' \
               > /tmp/fetch.log 2>&1; then tail -n 60 /tmp/fetch.log; exit 3; fi; \
             {OOM_BEFORE_MARK} mkdir -p {FILL_DIR}/.wicked-fetched; touch {FILL_DIR}/{file}"
        );
        let filtered = cargo_fill_entries(entries);
        let (got, _) = self.run_install(
            tree,
            &filtered,
            &format!("fill-{CARGO_HOME_VOLUME}"),
            Some(CARGO_HOME_VOLUME),
            None,
            &[("CARGO_HOME", FILL_DIR)],
            &script,
            "https://index.crates.io/config.json",
            "the cargo registry",
        )?;
        if matches!(got, Fill::Hit | Fill::Filled) {
            mark_filled(&key);
        }
        Ok(got)
    }

    /// (core#1406) Build `native` in the seat claim `volume` (filled, each addon's `build/` empty):
    /// in a pod with NO network (a floor pod, proven offline before anything runs), the claim
    /// read-write, running [`native_build_script`] in the checks image, whose node is the default
    /// seat image's own. The build runs repository-installed code with exactly the trust the
    /// floor's own native-build step gives it, confined to the addons' `build/` in the seat's claim.
    /// Once per claim and run; the pod goes on every path. `Ok(true)` = built now, `Ok(false)` =
    /// built before; `Err` (failed, cut short, or its pod not confirmed gone) = the claim must not
    /// reach a seat.
    fn build_native(&self, volume: &str, native: &[&str]) -> Result<bool, String> {
        let key = format!("{}/{volume}/{NATIVE_BUILT}", self.place.ns);
        let _lock = lock_volume(&format!("{}-{volume}", self.place.ns))?;
        if filled(&key) {
            return Ok(false);
        }
        // core#1887: a refusal that cannot change within the run starts no pod again.
        let refusal_key = format!("{}/{volume}/{}", self.place.ns, self.place.run);
        if let Some(note) = native_refusal(&refusal_key) {
            return Err(note);
        }
        // Taken before any storage is touched: a namespace deleted while this build runs is new
        // storage, which this build's refusal does not describe.
        let generation = native_generation(&self.place.ns);
        let name = format!("build-{volume}");
        // An earlier build of this claim that outlived its client may still write it: confirmed
        // gone first, or no build now (the seat then starts without the binding).
        self.place
            .kube
            .delete_owned(Some(&self.place.ns), "pod", &name, true)
            .map_err(|e| format!("an earlier build of {volume} could not be ended: {e}"))?;
        let mut pod = self.place.pod(&name, "floor", self.tag, self.floor_image);
        pod.memory_limit = crate::container_floor::k8s_memory(self.memory);
        pod.memory_request = "512Mi".into();
        pod.empty = vec![("/tmp".into(), "4Gi".into()), (HOME.into(), "2Gi".into())];
        pod.claims = vec![(volume.to_string(), FILL_DIR.into(), false)];
        pod.env = [("HOME", HOME), ("TMPDIR", "/tmp"), ("CI", "1")]
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        self.place
            .start(&pod)
            .map_err(|e| format!("the build pod: {e}"))?;
        struct Gone<'a>(&'a crate::k8s::floor::Place, &'a str);
        impl Drop for Gone<'_> {
            fn drop(&mut self) {
                self.0.delete(self.1);
            }
        }
        let gone = Gone(self.place, &name);
        self.place.prove_offline(&name)?;
        let script = native_build_script(native);
        let out = self
            .place
            .run_coded(&name, &["sh", "-c", &script], FILL)
            .map_err(|(code, e)| {
                let note = native_build_note(&e);
                if native_build_refused(code, &e) {
                    remember_native_refusal(&refusal_key, &note, generation);
                }
                note
            })?;
        // Published only once the pod (and anything the build left running in it) is confirmed
        // gone: until then the claim is not handed to a seat as built.
        std::mem::forget(gone);
        self.place
            .kube
            .delete_owned(Some(&self.place.ns), "pod", &name, true)
            .map_err(|e| {
                self.place.delete(&name);
                format!("the build pod is not confirmed gone: {e}")
            })?;
        mark_filled(&key);
        Ok(!out.lines().any(|l| l.trim() == "WICKED-HIT"))
    }

    /// Run a fill pod `name` (the network, the claim `claim` read-write at [`FILL_DIR`]) over
    /// `entries` with `script`, the tree streamed in (with `extra`, `(path, bytes)`, before it):
    /// `Hit` when the claim was already complete, `Filled` on success, `Failed(log)` when the
    /// install itself failed (the script's exit 3, after its `WICKED-FILL-START` line) and `reach`
    /// answers from the pod, `Err` for anything else (the cluster, the copy, the deadline, an
    /// unreachable registry), with the pod's output. The pod goes on every path.
    #[allow(clippy::too_many_arguments)]
    fn run_install(
        &self,
        tree: &str,
        entries: &[Entry],
        name: &str,
        claim: Option<&str>,
        extra: Option<(&str, &[u8])>,
        env: &[(&str, &str)],
        script: &str,
        reach: &str,
        what: &str,
    ) -> Result<(Fill, String), String> {
        // One fill pod per claim, named for it (review r1): an earlier fill of the claim that
        // outlived its client is deleted and waited out before this one writes.
        if let Err(e) = self
            .place
            .kube
            .delete_owned(Some(&self.place.ns), "pod", name, true)
        {
            return Err(format!("an earlier {name} could not be ended: {e}"));
        }
        let mut pod = self.place.pod(
            name,
            crate::k8s::render::FILL_ROLE,
            self.tag,
            self.floor_image,
        );
        pod.memory_limit = crate::container_floor::k8s_memory(self.memory);
        pod.memory_request = "512Mi".into();
        pod.empty = vec![
            ("/work".into(), "8Gi".into()),
            ("/tmp".into(), "4Gi".into()),
            ("/home/floor".into(), "2Gi".into()),
        ];
        pod.claims = claim
            .map(|c| (c.to_string(), FILL_DIR.into(), false))
            .into_iter()
            .collect();
        pod.env = [
            ("HOME", "/home/floor"),
            ("TMPDIR", "/tmp"),
            ("CI", "1"),
            ("NO_COLOR", "1"),
            ("npm_config_cache", "/home/floor/.npm"),
            ("npm_config_update_notifier", "false"),
        ]
        .iter()
        .chain(env.iter())
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        self.place
            .start(&pod)
            .map_err(|e| format!("the install pod: {e}"))?;
        struct Gone<'a>(&'a crate::k8s::floor::Place, &'a str);
        impl Drop for Gone<'_> {
            fn drop(&mut self) {
                self.0.delete(self.1);
            }
        }
        let _gone = Gone(self.place, name);
        // The installer's own OOM count, read before it exits: an install that ran out of memory
        // is infrastructure whether npm then exited 0 or not.
        let wrapped = format!(
            "( {script} ); rc=$?; echo \"WICKED-OOM $( (cat /sys/fs/cgroup/memory.events \
             || cat /sys/fs/cgroup/memory/memory.oom_control) 2>/dev/null | sed -n 's/^oom_kill //p')\"; \
             exit $rc"
        );
        let times = vec![0u64; entries.len()];
        let mut c = self.place.exec(name, true);
        c.args(["sh", "-c", &wrapped]);
        let fed = run_fed(c, FILL, |w| {
            fill_copy(self.git_dir, tree, entries, &times, extra, w)
        })
        .map_err(|e| format!("the install pod: {e}"))?;
        let out = String::from_utf8_lossy(&fed.out).into_owned();
        let oom = out
            .lines()
            .rev()
            .find_map(|l| l.strip_prefix("WICKED-OOM "))
            .and_then(|n| n.trim().parse::<u64>().ok())
            .unwrap_or(0);
        if oom > 0 {
            return Err(format!(
                "the install pod ran out of memory (cap {}, {MEMORY_ENV})",
                self.memory
            ));
        }
        let got = match fed.status {
            // A complete claim answers before it reads the tree (the feed then sees a closed pipe).
            Some(s) if s.success() && out.lines().any(|l| l.trim() == "WICKED-HIT") => {
                Ok(Fill::Hit)
            }
            Some(s) if s.success() => fed.fed.map(|()| Fill::Filled),
            Some(s) if s.code() == Some(3) && out.contains("WICKED-FILL-START") => {
                let log = out
                    .split_once("WICKED-FILL-START")
                    .map(|(_, l)| l.trim().to_string())
                    .unwrap_or_default();
                // Whether the network failed is asked of the network, never read from the
                // install's log (repository-controlled text).
                if self.reachable(name, reach) {
                    Ok(Fill::Failed(log))
                } else {
                    Err(format!(
                        "{what} could not be reached from the install pod: {}",
                        tail(log.as_bytes(), 6)
                    ))
                }
            }
            None => Err(format!("the install pod ran past {FILL:?}")),
            Some(s) => Err(format!(
                "the install pod failed ({s}): {}",
                tail(
                    format!("{out}\n{}", String::from_utf8_lossy(&fed.err)).as_bytes(),
                    8
                )
            )),
        };
        got.map(|f| (f, out))
    }

    /// Whether `url` answers over HTTPS from the fill pod `pod` (its network is the install's).
    fn reachable(&self, pod: &str, url: &str) -> bool {
        let probe = format!(
            "fetch({url:?},{{signal:AbortSignal.timeout(15000)}}).then(r=>process.exit(r.status<500?0:1),()=>process.exit(1))"
        );
        self.place.run(pod, &["node", "-e", &probe], START).is_ok()
    }
}

/// The seats' `node_modules` (core#1155 on pods, PARITY B14): `(run id, tree, [(dir, claim)])`
/// of every tree whose run claims [`provision_seat_node_modules`] filled, read by the seat arm
/// ([`seat_claims`]) to mount each read-only at `<tree>/<dir>/node_modules` (core#1970: the root's
/// and each subfolder package's).
static SEAT_NM: Mutex<Vec<SeatClaims>> = Mutex::new(Vec::new());

/// One tree's claims in [`SEAT_NM`].
struct SeatClaims {
    run_id: String,
    tree: PathBuf,
    /// `(package dir, claim)`, the root's dir `""` first.
    claims: Vec<(String, String)>,
}

/// The run's `node_modules` claims for `tree`, `(package dir, claim)` with the root's dir `""`
/// first, as this unit's provisioning filled them (none when it filled none).
pub(crate) fn seat_claims(run_id: &str, tree: &Path) -> Vec<(String, String)> {
    let tree = tree.canonicalize().unwrap_or_else(|_| tree.to_path_buf());
    SEAT_NM
        .lock()
        .ok()
        .and_then(|m| {
            m.iter()
                .find(|c| c.run_id == run_id && c.tree == tree)
                .map(|c| c.claims.clone())
        })
        .unwrap_or_default()
}

fn remember_seat_claims(run_id: &str, tree: &Path, claims: Vec<(String, String)>) {
    let tree = tree.canonicalize().unwrap_or_else(|_| tree.to_path_buf());
    if let Ok(mut m) = SEAT_NM.lock() {
        m.retain(|c| !(c.run_id == run_id && c.tree == tree));
        if !claims.is_empty() {
            m.push(SeatClaims {
                run_id: run_id.to_string(),
                tree,
                claims,
            });
        }
    }
}

/// What a seat tree's `node_modules` fill decided, for one package dir.
#[derive(Debug)]
pub(crate) enum SeatNm {
    /// The run's claim holds this package's install (`hit`: already filled), and, when the
    /// package declares native addons, what their build said (`native`, core#1406). `resolved`:
    /// installed from the lockfile the engine resolved, the tree having none (core#2162).
    Claim {
        claim: String,
        hit: bool,
        native: Option<String>,
        resolved: bool,
    },
    /// Not filled, on purpose (the reason).
    Skip(String),
    /// The repository's own install failed (its log).
    Failed(String),
}

/// (core#1970) A seat tree's fills: each package dir's outcome (root `""` first), and the package
/// dirs left out over [`SEAT_PACKAGES_MAX`].
#[derive(Debug, Default)]
pub(crate) struct SeatTree {
    pub(crate) packages: Vec<(String, SeatNm)>,
    pub(crate) left_out: Vec<String>,
}

/// (core#1970) The most packages one seat tree's provisioning fills, the root included.
pub(crate) const SEAT_PACKAGES_MAX: usize = 8;

fn rel_in(dir: &str, file: &str) -> String {
    if dir.is_empty() {
        file.to_string()
    } else {
        format!("{dir}/{file}")
    }
}

/// (core#1970) The package dirs of a seat tree whose `node_modules` the engine fills, the root
/// (`""`) first: the root when it has a `package.json` (as before), and every other dir that
/// holds a `package.json` and either an npm lockfile (`npm-shrinkwrap.json` or
/// `package-lock.json`, not links) or (core#2162) no npm lockfile at all (the engine resolves
/// one), has no pnpm or yarn lockfile, lies under no `node_modules` and outside the engine
/// scratch, spells no glob or quote character, is not a member of the root's workspaces
/// (`covered`: the root's install and its nested archive hold those), and is inside no other such
/// dir (that package's install owns its tree, and two archives never unpack over one mount). A
/// dir with no lockfile never displaces one with its own: it is left out when it holds or lies
/// inside another such dir or inside a pnpm or yarn project (the root's included), and after the
/// root the locked dirs come first (each set sorted), so the cap leaves lockless subfolders out
/// first. The floor installs the same packages in their own dirs. Over [`SEAT_PACKAGES_MAX`], the
/// rest come back apart, to be named.
pub(crate) fn seat_package_dirs(
    entries: &[Entry],
    covered: &dyn Fn(&str) -> bool,
) -> (Vec<String>, Vec<String>) {
    let files: HashSet<&str> = entries
        .iter()
        .filter(|e| !e.is_link())
        .map(|e| e.path.as_str())
        .collect();
    let has = |dir: &str, f: &str| files.contains(rel_in(dir, f).as_str());
    let paths: HashSet<&str> = entries.iter().map(|e| e.path.as_str()).collect();
    const LOCKS: [&str; 2] = ["npm-shrinkwrap.json", "package-lock.json"];
    let locked = |d: &str| LOCKS.iter().any(|f| has(d, f));
    let under = |d: &str, p: &str| p.is_empty() || d.starts_with(&format!("{p}/"));
    // (core#2162) The dirs pnpm or yarn manage (the root included): no package inside one is
    // resolved with npm.
    let other_pm: Vec<&str> = entries
        .iter()
        .filter_map(|e| {
            let (d, f) = e.path.rsplit_once('/').unwrap_or(("", e.path.as_str()));
            matches!(f, "pnpm-lock.yaml" | "yarn.lock").then_some(d)
        })
        .collect();
    // (core#2162) No lockfile entry at all (a linked one is still no package here), and no pnpm or
    // yarn project around it.
    let lockless = |d: &str| {
        LOCKS.iter().all(|f| !paths.contains(rel_in(d, f).as_str()))
            && !other_pm.iter().any(|p| under(d, p))
    };
    let scratch = crate::worktree_guard::ENGINE_SCRATCH_DIR;
    let mut dirs: Vec<&str> = entries
        .iter()
        .filter_map(|e| e.path.strip_suffix("/package.json"))
        .filter(|d| {
            !d.split('/')
                .any(|seg| seg.eq_ignore_ascii_case("node_modules"))
        })
        .filter(|d| *d != scratch && !d.starts_with(&format!("{scratch}/")))
        // A glob or quote character would widen the seat's own `find -path` of the mount.
        .filter(|d| !d.contains(&['*', '?', '[', ']', '\\', '\''][..]))
        .filter(|d| has(d, "package.json"))
        .filter(|d| locked(d) || lockless(d))
        .filter(|d| !has(d, "pnpm-lock.yaml") && !has(d, "yarn.lock"))
        .filter(|d| !covered(d))
        .collect();
    dirs.sort_unstable();
    dirs.dedup();
    let mut all: Vec<String> = Vec::new();
    if has("", "package.json") {
        all.push(String::new());
    }
    let kept = dirs.iter().filter(|d| {
        if locked(d) {
            !dirs.iter().any(|p| under(d, p) && locked(p))
        } else {
            !dirs
                .iter()
                .any(|o| under(d, o) || (under(o, d) && locked(o)))
        }
    });
    let (own, resolved): (Vec<&&str>, Vec<&&str>) = kept.partition(|d| locked(d));
    all.extend(own.into_iter().chain(resolved).map(|d| d.to_string()));
    let left_out = if all.len() > SEAT_PACKAGES_MAX {
        all.split_off(SEAT_PACKAGES_MAX)
    } else {
        Vec::new()
    };
    (all, left_out)
}

/// (core#1970) What one package dir's fill reads from the tree, once it may be filled.
struct SeatPackage {
    dir: String,
    /// The tree's lockfile, or `None` when it has none: the engine resolves one (core#2162).
    lock: Option<Vec<u8>>,
    native: Vec<&'static str>,
}

/// (core#1970) Whether package `dir` of the snapshot `tree` may be filled (the reason it may not),
/// before any pod is started.
fn seat_package(
    git_dir: &Path,
    tree: &str,
    entries: &[Entry],
    dir: &str,
) -> Result<Result<SeatPackage, String>, String> {
    let has = |f: &str| entries.iter().any(|e| e.path == rel_in(dir, f));
    if dir.is_empty() && (has("pnpm-lock.yaml") || has("yarn.lock")) {
        return Ok(Err(PNPM_OR_YARN.into()));
    }
    // npm's own choice of lockfile, as the floor makes it (review r1): a shrinkwrap wins.
    let lock = match ["npm-shrinkwrap.json", "package-lock.json"]
        .into_iter()
        .find_map(|f| entries.iter().find(|e| e.path == rel_in(dir, f)))
    {
        Some(lock) if lock.is_link() => return Ok(Err(format!("{} is a link", lock.path))),
        Some(lock) => {
            Some(read_blob(git_dir, tree, &lock.path).ok_or("the lockfile could not be read")?)
        }
        // (core#2162) No lockfile: the engine resolves one at the fill, as for the acceptance
        // floor, and vets it there.
        None => None,
    };
    let native = match declared_native_at(git_dir, tree, dir) {
        Ok(native) => native,
        // (core#2162) A package with no lockfile was skipped before it read its config: a config
        // that does not parse is its own skip, never the tree's error.
        Err(e) if lock.is_none() => return Ok(Err(e)),
        Err(e) => return Err(e),
    };
    if let Some(dep) = lock.as_deref().and_then(git_dependency) {
        return Ok(Err(format!(
            "the lockfile installs a git dependency ({dep}), whose `prepare` npm runs even with \
             scripts off"
        )));
    }
    Ok(Ok(SeatPackage {
        dir: dir.to_string(),
        lock,
        native,
    }))
}

/// Fill the run's read-only `node_modules` claims for a seat's `tree` (B14), one per package dir
/// ([`seat_package_dirs`], core#1970), each keyed exactly as the floor's (the checks image, the
/// dir, its lockfile and every manifest of the tree's content snapshot), in a fill pod that runs
/// no repository code. Instead of an `npm ci` into the host worktree: the pod seat's copy of the
/// tree leaves git-ignored files out.
pub(crate) fn seat_node_modules(
    run_id: &str,
    tree: &Path,
    git_dir: &Path,
) -> Result<SeatTree, String> {
    let snap = crate::worktree_guard::snapshot_through(tree, git_dir)
        .map_err(|e| format!("the tree could not be snapshotted: {e}"))?;
    let entries = ls_tree(git_dir, &snap.tree)?;
    let (ready, t) = seat_ready(tree, git_dir, &snap.tree, &entries)?;
    if ready.is_empty() {
        return Ok(t);
    }
    let tag = image_tag();
    let rt = crate::container_floor::runtime().map_err(|e| e.describe().to_string())?;
    if !crate::container_floor::image_present(&rt, &tag) {
        crate::container_floor::build_image(&rt, DOCKERFILE, &tag, &[])?;
    }
    let floor_image = crate::container_floor::ensure_floor_image(&rt)?;
    let home = crate::k8s::engine_home().ok_or("no state home for the cluster settings")?;
    let kube = crate::k8s::kube_for(&home).map_err(|(_, e)| e)?;
    let (ns, _, run) = crate::k8s::seat::place(&kube, run_id);
    crate::k8s::cluster::ensure_run(
        &kube,
        &run,
        &crate::k8s::render::RunBudget::default(),
        &format!("{}Gi", crate::k8s::render::REPLICA_CLAIM_GI),
    )?;
    let place = crate::k8s::floor::Place {
        kube,
        ns,
        run,
        owned: false,
    };
    let (memory, _, _) = memory_and_jobs(
        std::env::var(MEMORY_ENV).ok().as_deref(),
        crate::container_floor::seat_cpus(),
    )?;
    let filler = Filler {
        place: &place,
        tag: &tag,
        floor_image: &floor_image,
        memory: &memory,
        git_dir,
    };
    fill_ready(&filler, &snap.tree, &entries, ready, t)
}

/// The packages of a seat's snapshot `tree` (its `entries`, of the worktree `worktree`) that may
/// be filled, beside the outcomes of those that may not (the tree's whole outcome when none is to
/// be filled), before any pod starts.
fn seat_ready(
    worktree: &Path,
    git_dir: &Path,
    tree: &str,
    entries: &[Entry],
) -> Result<(Vec<SeatPackage>, SeatTree), String> {
    let covered = |d: &str| crate::repo_checks::root_covers(worktree, "package.json", d);
    let (dirs, left_out) = seat_package_dirs(entries, &covered);
    let whole = |why: String| SeatTree {
        packages: vec![(String::new(), SeatNm::Skip(why))],
        left_out: Vec::new(),
    };
    if dirs.is_empty() {
        return Ok((Vec::new(), SeatTree::default()));
    }
    let mut ready: Vec<SeatPackage> = Vec::new();
    let mut packages: Vec<(String, SeatNm)> = Vec::new();
    for dir in &dirs {
        match seat_package(git_dir, tree, entries, dir) {
            Ok(Ok(p)) => ready.push(p),
            Ok(Err(why)) => packages.push((dir.clone(), SeatNm::Skip(why))),
            // The root's error is the tree's (as before core#1970); another dir's is its own.
            Err(e) if dir.is_empty() => return Err(e),
            Err(e) => packages.push((dir.clone(), SeatNm::Skip(e))),
        }
    }
    if ready.is_empty() {
        return Ok((Vec::new(), SeatTree { packages, left_out }));
    }
    // The engine's node_modules never ride the write-back (review r1): only where the
    // repository ignores them, at each package's root and nested (core#1970: a subfolder
    // package's own `.gitignore` counts).
    let probe = |p: &SeatPackage| {
        [
            rel_in(&p.dir, "node_modules/.wicked"),
            rel_in(&p.dir, "a/node_modules/.wicked"),
        ]
    };
    let all: Vec<String> = ready.iter().flat_map(probe).collect();
    let ignored = crate::k8s::seat::host_ignored(worktree, &all)?;
    let unignored = |p: &SeatPackage| !probe(p).iter().all(|x| ignored.contains(x));
    const NOT_IGNORED: &str =
        "the repository does not ignore node_modules (the seat's would be written back)";
    // A package with its own lockfile decides for the tree, as before; (core#2162) one with none
    // only for itself, so it never takes a locked package's install away.
    if ready.iter().any(|p| p.lock.is_some() && unignored(p)) {
        return Ok((Vec::new(), whole(NOT_IGNORED.into())));
    }
    let (ready, refused): (Vec<SeatPackage>, Vec<SeatPackage>) =
        ready.into_iter().partition(|p| !unignored(p));
    packages.extend(
        refused
            .into_iter()
            .map(|p| (p.dir, SeatNm::Skip(NOT_IGNORED.into()))),
    );
    if ready.is_empty() {
        return Ok((Vec::new(), SeatTree { packages, left_out }));
    }
    // Every node_modules of the seat's tree is the engine's (B-3 review r2): one the repository
    // tracks, at any depth, would be emptied before the seat starts.
    if entries
        .iter()
        .any(|e| crate::k8s::seat::in_node_modules(&e.path))
    {
        return Ok((
            Vec::new(),
            whole("the repository tracks files under a node_modules".into()),
        ));
    }
    Ok((ready, SeatTree { packages, left_out }))
}

/// Fill each of `ready` with `filler`, beside the outcomes `t` holds: the seat tree's fills.
fn fill_ready(
    filler: &Filler<'_>,
    tree: &str,
    entries: &[Entry],
    ready: Vec<SeatPackage>,
    mut t: SeatTree,
) -> Result<SeatTree, String> {
    for p in ready {
        match fill_seat_package(filler, tree, entries, &p) {
            Ok(nm) => t.packages.push((p.dir, nm)),
            Err(e) if p.dir.is_empty() => return Err(e),
            Err(e) => t.packages.push((
                p.dir,
                SeatNm::Skip(format!(
                    "the run's node_modules cache could not be filled: {e}"
                )),
            )),
        }
    }
    // The root first, then the dirs in order: the order the seat mounts and unpacks them.
    t.packages.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(t)
}

/// (core#1970) One package's claim for a seat: the floor's own claim for that dir, or (with
/// native addons, core#1406) the seat's beside it, built natively. (core#2162) A package with no
/// lockfile is filled from the one the engine resolves for the tree ([`Filler::lock_for`], the
/// acceptance floor's resolve, memo and key), vetted as a tree's own; a resolve or vet that fails
/// is the package's named skip.
fn fill_seat_package(
    filler: &Filler<'_>,
    tree: &str,
    entries: &[Entry],
    p: &SeatPackage,
) -> Result<SeatNm, String> {
    let (dir, native) = (p.dir.as_str(), &p.native);
    let resolved = p.lock.is_none();
    let lock = match &p.lock {
        Some(lock) => lock.clone(),
        None => match filler.lock_for(tree, entries, dir) {
            Ok(lock) => lock,
            Err(e) => return Ok(SeatNm::Skip(e)),
        },
    };
    // The tree's own was vetted by [`seat_package`].
    if let Some(dep) = resolved.then(|| git_dependency(&lock)).flatten() {
        return Ok(SeatNm::Skip(format!(
            "the lockfile `{}` resolved for `{}` installs a git dependency ({dep}), whose \
             `prepare` npm runs even with scripts off",
            NPM_RESOLVE.join(" "),
            rel_in(dir, "package.json")
        )));
    }
    // The fill's copy holds the engine's lockfile; the tree and the worktree never do.
    let extra = resolved.then_some(lock.as_slice());
    let inputs = npm_inputs(entries, &lock, tree);
    let volume = seat_nm_volume(filler.tag, dir, &lock, &inputs, native);
    let hit = match filler.fill_nm(tree, entries, dir, &volume, native, extra)? {
        Fill::Hit => true,
        Fill::Filled => false,
        Fill::Failed(log) => return Ok(SeatNm::Failed(log)),
    };
    if native.is_empty() {
        return Ok(SeatNm::Claim {
            claim: volume,
            hit,
            native: None,
            resolved,
        });
    }
    let names = native.join(", ");
    match filler.build_native(&volume, native) {
        Ok(now) => Ok(SeatNm::Claim {
            claim: volume,
            hit: hit && !now,
            resolved,
            native: Some(if now {
                format!("{names} built natively just now")
            } else {
                format!("{names} built natively")
            }),
        }),
        // A build that failed, was cut short or whose pod is not confirmed gone: its claim is
        // never handed to the seat. The seat gets the plain install instead (the addon unbuilt,
        // as before core#1406), so it still starts.
        Err(e) => {
            let plain = nm_volume(filler.tag, dir, &lock, &inputs, &[]);
            let hit = match filler.fill_nm(tree, entries, dir, &plain, &[], extra)? {
                Fill::Hit => true,
                Fill::Filled => false,
                Fill::Failed(log) => return Ok(SeatNm::Failed(log)),
            };
            Ok(SeatNm::Claim {
                claim: plain,
                hit,
                resolved,
                native: Some(format!(
                    "{names} did not build natively ({e}), so a test that loads it fails in this \
                     seat"
                )),
            })
        }
    }
}

/// (core#1406) The native addons the tree `tree` (a snapshot) declares for the package at `dir`
/// (`""` = the root; core#1970, a subfolder package's own, as the floor reads it) in its
/// `.wicked/checks.json`, read from the blob as the floor reads its tree: validated against the
/// floor's allowlist, so the names are the engine's own spelling; a config that does not parse is
/// an error, never "none".
fn declared_native_at(git_dir: &Path, tree: &str, dir: &str) -> Result<Vec<&'static str>, String> {
    match read_blob(git_dir, tree, &rel_in(dir, crate::repo_checks::CONFIG_PATH)) {
        Some(raw) => crate::repo_checks::native_rebuild_in(&String::from_utf8_lossy(&raw)),
        None => Ok(Vec::new()),
    }
}

/// The seats' `node_modules` claim for a package dir of a tree (B14). With no native addon declared
/// it IS the floor's own claim for that dir (one install, shared). With some (core#1406) it is the seat's
/// own, beside it: filled as the floor's (each addon's `build/` made empty) and then built in
/// place by an offline pod, so the floor's shared claim never holds anything the repository's
/// build wrote, and the seat's read-only claim holds the bindings.
pub(crate) fn seat_nm_volume(
    tag: &str,
    dir: &str,
    lock: &[u8],
    inputs: &[u8],
    native: &[&str],
) -> String {
    let floor = nm_volume(tag, dir, lock, inputs, native);
    if native.is_empty() {
        floor
    } else {
        format!("{floor}-seat")
    }
}

/// (core#1406) The marker a seat claim's native build leaves at its top once every binding built.
const NATIVE_BUILT: &str = ".wicked-native-built";

/// (core#1406) The canary the engine writes at a claim's top for a native build's jail proof.
const JAIL_PROBE: &str = ".wicked-jail-probe";

/// (core#1406) The confined half of a native build's jail proof (`python3 -I -c`, the canary as
/// its argument): a write-open and a `truncate(2)` of the canary must each fail with `EACCES`,
/// Landlock's denial. An open that succeeds is no Landlock (exit 4); the open refused and the
/// truncate done is Landlock below ABI v3 (core#1886, exit 5). Any other error (a full claim, an
/// I/O error) proves neither: exit 6, an answer a later unit may ask for again.
const JAIL_PROOF: &str = "import errno, os, sys
def attempt(f):
    try:
        f()
    except OSError as e:
        return \"denied\" if e.errno == errno.EACCES else \"unsure\"
    return \"done\"
p = sys.argv[1]
opened = attempt(lambda: open(p, \"a\").close())
if opened != \"denied\":
    sys.exit(4 if opened == \"done\" else 6)
sys.exit({\"denied\": 0, \"done\": 5, \"unsure\": 6}[attempt(lambda: os.truncate(p, 0))])";

/// (core#1887) The exit code of a native build script's refusals that no retry within the run
/// changes: the claim is not writable, or the jail proof ran and showed no confinement (no
/// Landlock, or one too old to confine truncation). A canary write that failed on a writable
/// claim, a proof that gave no answer (its launcher or interpreter failed, or an error that is
/// not a denial), a canary that cannot be read back, and a build that failed exit 1.
const NATIVE_REFUSED: i32 = 87;

/// (core#1886) The note for a native build that failed, from the build pod's `kubectl exec`
/// stderr: the script's own reason (its last `wicked-core:` line, without the prefix), else the
/// last line that is not kubectl's own `command terminated with exit code N`.
fn native_build_note(err: &str) -> String {
    let lines: Vec<&str> = err
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let note = lines
        .iter()
        .rev()
        .find_map(|l| l.strip_prefix("wicked-core: "))
        .or_else(|| {
            lines
                .iter()
                .rev()
                .find(|l| !l.starts_with("command terminated with exit code "))
                .copied()
        })
        .or_else(|| lines.last().copied())
        .unwrap_or("");
    note.chars().take(300).collect()
}

/// (core#1887) Whether the build pod's script refused for a reason no retry within the run
/// changes ([`NATIVE_REFUSED`]): kubectl exited with that code (`code`; a call cut at its
/// deadline has none, whatever the build printed) and its own last line names it.
fn native_build_refused(code: Option<i32>, err: &str) -> bool {
    code == Some(NATIVE_REFUSED)
        && err.lines().rev().map(str::trim).find(|l| !l.is_empty())
            == Some(format!("command terminated with exit code {NATIVE_REFUSED}").as_str())
}

/// (core#1406) The script an offline build pod runs over a seat claim mounted at [`FILL_DIR`].
/// Trusted engine steps first: a claim already marked answers `WICKED-HIT`; otherwise each
/// addon's `build/` is emptied (nothing a package shipped there, or an earlier attempt left, is
/// reused). Then the floor's own native-build step ([`crate::repo_checks::native_build_argv`]:
/// node-gyp beside the image's npm, its own node's headers, no download, no npm lifecycle) runs
/// under the floor's landrun: the claim and the system are read-only to it, and only each addon's
/// `build/`, the scratch and the home are writable, so the repository-installed build (gyp
/// actions) can change nothing else in the claim (the installed packages, the nested archive, the
/// marker). The launcher runs `--best-effort` (the ABI the kernel has; without it landrun refuses
/// any kernel below its newest ABI) and, like the sync pod's jail, the jail is PROVEN in force
/// before the build ([`JAIL_PROOF`]): the engine writes a canary at the claim's top (so the
/// claim is writable outside the jail), and under the same policy a scratch write succeeds while
/// opening the canary for writing and truncating it both fail with `EACCES` (truncation is
/// Landlock ABI v3, so an older kernel builds nothing), and the canary is unchanged after. Any
/// other outcome (no Landlock, a launcher that cannot start, a full or read-only claim) builds
/// nothing. The engine marks the claim only after the build succeeded, and empties the build
/// dirs again when it failed.
pub(crate) fn native_build_script(native: &[&str]) -> String {
    let argv = crate::repo_checks::native_build_argv(native);
    let builds: Vec<String> = native
        .iter()
        .map(|n| sh_quote(&format!("{FILL_DIR}/{n}/build")))
        .collect();
    let clean = builds
        .iter()
        .map(|b| format!("rm -rf {b} && mkdir {b}; "))
        .collect::<String>();
    let mut policy: Vec<String> = vec![
        "/floor/landrun".into(),
        "--best-effort".into(),
        "--ignore-missing".into(),
    ];
    for d in [
        "/usr", "/bin", "/lib", "/lib64", "/sbin", "/opt", "/etc", FILL_DIR,
    ] {
        policy.extend(["--rox".into(), d.into()]);
    }
    for d in ["/proc", "/dev"] {
        policy.extend(["--ro".into(), d.into()]);
    }
    policy.extend(["--rw".into(), "/dev/null".into()]);
    for d in ["/tmp", HOME] {
        policy.extend(["--rwx".into(), d.into()]);
    }
    for b in &builds {
        policy.extend(["--rwx".into(), b.clone()]);
    }
    for v in ["PATH", "HOME", "TMPDIR"] {
        policy.extend(["--env".into(), v.into()]);
    }
    let policy = policy.join(" ");
    let probe = format!("{FILL_DIR}/{JAIL_PROBE}");
    let prove = sh_quote(&format!(
        "touch /tmp/wicked-native/.jail-granted && python3 -I -c {} {probe}",
        sh_quote(JAIL_PROOF)
    ));
    format!(
        "set -e; if [ -f {FILL_DIR}/{NATIVE_BUILT} ]; then echo WICKED-HIT; exit 0; fi; \
         {clean}rm -rf /tmp/wicked-native; mkdir -p /tmp/wicked-native; \
         ln -s {FILL_DIR} /tmp/wicked-native/node_modules; cd /tmp/wicked-native; \
         trap 'rm -f {probe}' EXIT; rm -f {probe}; \
         printf x > {probe} || {{ if [ -w {FILL_DIR} ]; then \
         echo 'wicked-core: the jail proof canary could not be written; nothing is built' >&2; \
         exit 1; fi; echo 'wicked-core: the claim is not writable; nothing is built' >&2; \
         exit {NATIVE_REFUSED}; }}; \
         jail=0; {policy} -- /bin/sh -c {prove} || jail=$?; \
         if [ \"$jail\" = 0 ]; then seen=$(cat {probe}) || {{ echo 'wicked-core: the jail proof \
         canary could not be read back; nothing is built' >&2; exit 1; }}; \
         [ \"$seen\" = x ] || jail=4; fi; \
         if [ \"$jail\" = 5 ]; then echo 'wicked-core: Landlock on this kernel is too old to confine \
         truncation (it needs ABI v3, Linux 6.2 or newer); nothing is built' >&2; \
         exit {NATIVE_REFUSED}; fi; \
         if [ \"$jail\" = 4 ]; then \
         echo 'wicked-core: Landlock is not in force in the build pod; nothing is built' >&2; \
         exit {NATIVE_REFUSED}; fi; \
         if [ \"$jail\" != 0 ]; then \
         echo \"wicked-core: the jail proof gave no answer (exit $jail); nothing is built\" >&2; \
         exit 1; fi; rm -f {probe}; trap - EXIT; \
         if {policy} -- /bin/sh -c {}; then touch {FILL_DIR}/{NATIVE_BUILT}; \
         else {clean}exit 1; fi",
        sh_quote(&argv[2])
    )
}

/// [`seat_node_modules`] as the seats' dependency provisioning ([`crate::seat_deps`]'s result
/// shape), remembered for the seat arm.
pub(crate) fn provision_seat_node_modules(
    run_id: &str,
    tree: &Path,
    git_dir: Option<&Path>,
) -> crate::seat_deps::Provisioned {
    use crate::seat_deps::Provisioned;
    remember_seat_claims(run_id, tree, Vec::new());
    let root_package =
        std::fs::symlink_metadata(tree.join("package.json")).is_ok_and(|m| m.is_file());
    let root_other = tree.join("pnpm-lock.yaml").exists() || tree.join("yarn.lock").exists();
    let Some(git_dir) = git_dir else {
        return if !root_package {
            Provisioned::NotNode
        } else if root_other {
            Provisioned::Skipped(PNPM_OR_YARN.into())
        } else {
            Provisioned::Skipped("the unit carries no pinned git dir to read the tree from".into())
        };
    };
    // (core#1970) Before the snapshot (a full re-hash): a tree with no subfolder npm package
    // ends here as it always did, at its root (core#2162: one with no lockfile counts, unless the
    // root is pnpm's or yarn's).
    if !subfolder_npm_package(tree, git_dir, !root_other) {
        if !root_package {
            return Provisioned::NotNode;
        }
        if root_other {
            return Provisioned::Skipped(PNPM_OR_YARN.into());
        }
    }
    let started = Instant::now();
    match seat_node_modules(run_id, tree, git_dir) {
        Ok(t) => {
            let (provisioned, claims) = seat_provisioned(t, started.elapsed().as_millis() as u64);
            remember_seat_claims(run_id, tree, claims);
            provisioned
        }
        Err(e) => Provisioned::Skipped(format!(
            "the run's node_modules cache could not be filled: {e}"
        )),
    }
}

/// The reason a root pnpm or yarn repository's seats get no engine install.
const PNPM_OR_YARN: &str =
    "the repository uses pnpm or yarn; the engine installs npm lockfiles only";

/// (core#1970) Whether git lists an npm lockfile below the root of `tree` (tracked, or new and
/// not ignored), or (core#2162, `lockless`) a `package.json` there, outside any `node_modules`
/// and the engine scratch: read cheaply, before the snapshot. A git error answers yes (the
/// snapshot decides).
fn subfolder_npm_package(tree: &Path, git_dir: &Path, lockless: bool) -> bool {
    let env: [(&str, &Path); 2] = [("GIT_DIR", git_dir), ("GIT_WORK_TREE", tree)];
    let mut args = vec![
        "ls-files",
        "-z",
        "-c",
        "-o",
        "--exclude-standard",
        "--",
        ":(glob)**/package-lock.json",
        ":(glob)**/npm-shrinkwrap.json",
    ];
    if lockless {
        args.push(":(glob)**/package.json");
    }
    crate::worktree_guard::git(tree, &args, &env)
        .map(|out| {
            let scratch = format!("{}/", crate::worktree_guard::ENGINE_SCRATCH_DIR);
            out.split(|b| *b == 0)
                .map(String::from_utf8_lossy)
                .any(|p| {
                    p.contains('/')
                        && !p.starts_with(&scratch)
                        && !p
                            .split('/')
                            .any(|seg| seg.eq_ignore_ascii_case("node_modules"))
                })
        })
        .unwrap_or(true)
}

/// (core#1970) A seat tree's fills as one provisioning result, and the claims the seat mounts
/// (`(dir, claim)`, root first). One package reads exactly as before; with more, the platform
/// label names each subfolder package's claim and every package not filled.
pub(crate) fn seat_provisioned(
    t: SeatTree,
    duration_ms: u64,
) -> (crate::seat_deps::Provisioned, Vec<(String, String)>) {
    use crate::seat_deps::Provisioned;
    if t.packages.is_empty() {
        return (Provisioned::NotNode, Vec::new());
    }
    let single = t.packages.len() == 1 && t.left_out.is_empty();
    let mut claims: Vec<(String, String)> = Vec::new();
    let mut parts: Vec<String> = Vec::new();
    let mut problems: Vec<String> = Vec::new();
    let mut filled = false;
    let mut failed = Vec::new();
    for (dir, nm) in t.packages {
        let at = if dir.is_empty() {
            "the root package".to_string()
        } else {
            format!("{dir}/")
        };
        match nm {
            SeatNm::Claim {
                claim,
                hit,
                native,
                resolved,
            } => {
                filled |= !hit;
                let mut part = match (dir.is_empty(), resolved) {
                    (true, false) => format!("linux pods, the run's read-only cache {claim}"),
                    (true, true) => format!(
                        "linux pods, the run's read-only cache {claim}, from a lockfile the engine \
                         resolved (the tree has none)"
                    ),
                    (false, false) => format!(
                        "{dir}/node_modules from its own lockfile, the run's read-only cache {claim}"
                    ),
                    (false, true) => format!(
                        "{dir}/node_modules from a lockfile the engine resolved (the tree has \
                         none), the run's read-only cache {claim}"
                    ),
                };
                if let Some(n) = native {
                    part.push_str(&if dir.is_empty() {
                        format!("; {n}")
                    } else {
                        format!(" ({n})")
                    });
                }
                if dir.is_empty() {
                    parts.insert(0, part);
                } else {
                    parts.push(part);
                }
                claims.push((dir, claim));
            }
            SeatNm::Skip(why) if single => problems.push(why),
            SeatNm::Skip(why) => problems.push(format!("{at} not filled ({why})")),
            SeatNm::Failed(log) => {
                problems.push(if single {
                    log
                } else {
                    format!("{at} install failed ({log})")
                });
                failed.push(at);
            }
        }
    }
    if !t.left_out.is_empty() {
        problems.push(format!(
            "{} more package(s) not filled (at most {SEAT_PACKAGES_MAX}): {}",
            t.left_out.len(),
            t.left_out.join(", ")
        ));
    }
    if claims.is_empty() {
        let why = problems.join("; ");
        return (
            if failed.is_empty() {
                Provisioned::Skipped(why)
            } else {
                Provisioned::Failed(why)
            },
            Vec::new(),
        );
    }
    if !failed.is_empty() {
        problems.extend(parts);
        let mounted = claims
            .iter()
            .map(|(dir, _)| {
                if dir.is_empty() {
                    "the root package's node_modules".to_string()
                } else {
                    format!("{dir}/node_modules")
                }
            })
            .collect();
        return (
            Provisioned::PartialFailure {
                why: problems.join("; "),
                mounted,
                failed,
            },
            claims,
        );
    }
    if !claims[0].0.is_empty() {
        parts.insert(0, "linux pods".into());
    }
    parts.extend(problems);
    let platform = parts.join("; ");
    let provisioned = if filled {
        Provisioned::Installed {
            platform,
            argv: NPM_FILL.iter().map(|s| s.to_string()).collect(),
            duration_ms,
            restored: Vec::new(),
        }
    } else {
        Provisioned::AlreadyFor(platform)
    };
    (provisioned, claims)
}

/// The run claims this process has seen complete (`<ns>/<claim>[/<marker>]`): a later floor of
/// the run mounts them without a fill pod. A claim deleted with its namespace goes with the run.
static FILLED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// (core#2159) The lockfiles this process resolved, `(<ns>/<key>, lockfile)`
/// ([`Filler::lock_for`]); forgotten with their namespace.
static RESOLVED: Mutex<Vec<(String, Vec<u8>)>> = Mutex::new(Vec::new());

/// The [`RESOLVED`] key of `dir`'s lockfile in namespace `ns`.
fn resolve_key(ns: &str, tag: &str, dir: &str, entries: &[Entry], tree: &str) -> String {
    let inputs = npm_inputs(entries, &[], tree);
    let argv = NPM_RESOLVE.join("\u{1f}");
    format!(
        "{ns}/{}",
        key16(&[
            tag.as_bytes(),
            dir.as_bytes(),
            argv.as_bytes(),
            tree.as_bytes(),
            &inputs
        ])
    )
}

#[cfg(test)]
// Its callers are the Unix-only fake-kubectl rows (Windows clippy).
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn mark_resolved_for_test(key: &str, lock: &[u8]) {
    if let Ok(mut r) = RESOLVED.lock() {
        r.push((key.to_string(), lock.to_vec()));
    }
}

fn resolved_lock(key: &str) -> Option<Vec<u8>> {
    RESOLVED
        .lock()
        .ok()
        .and_then(|r| r.iter().find(|(k, _)| k == key).map(|(_, l)| l.clone()))
}

/// What the install check adds after the fill's command when the engine resolved its lockfile
/// (inside a single-quoted `echo`: no `'`).
fn from_resolved(resolved: bool) -> String {
    if resolved {
        format!(
            " from the lockfile the engine resolved with `{}`",
            NPM_RESOLVE.join(" ")
        )
    } else {
        String::new()
    }
}

/// (core#1887) The seat claims whose native build this process saw refused for a reason no retry
/// within the run changes (`<ns>/<claim>/<run>`), with the note it gave: a later unit of the run
/// gets the plain claim with that note, and starts no build pod. `cleared` counts, per namespace,
/// how often it was deleted ([`forget_namespace`]): a build that began before that publishes
/// nothing.
struct NativeRefusals {
    notes: Vec<(String, String)>,
    cleared: std::collections::BTreeMap<String, u64>,
}

static NATIVE_REFUSALS: Mutex<NativeRefusals> = Mutex::new(NativeRefusals {
    notes: Vec::new(),
    cleared: std::collections::BTreeMap::new(),
});

fn native_refusals() -> std::sync::MutexGuard<'static, NativeRefusals> {
    NATIVE_REFUSALS.lock().unwrap_or_else(|p| p.into_inner())
}

fn native_refusal(key: &str) -> Option<String> {
    native_refusals()
        .notes
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, note)| note.clone())
}

/// How often namespace `ns` was deleted so far.
fn native_generation(ns: &str) -> u64 {
    native_refusals().cleared.get(ns).copied().unwrap_or(0)
}

/// Remember `key`'s refusal, unless its namespace was deleted since `generation`.
fn remember_native_refusal(key: &str, note: &str, generation: u64) {
    let ns = key.split('/').next().unwrap_or(key);
    let mut r = native_refusals();
    if r.cleared.get(ns).copied().unwrap_or(0) == generation
        && !r.notes.iter().any(|(k, _)| k == key)
    {
        r.notes.push((key.to_string(), note.to_string()));
    }
}

/// Forget the refusals whose keys start with `prefix`: one claim's (`<ns>/<claim>/`), deleted under
/// its volume lock, which a build of it holds throughout, so no build of it is in flight.
fn forget_claim_refusals(prefix: &str) {
    native_refusals()
        .notes
        .retain(|(k, _)| !k.starts_with(prefix));
}

fn filled(key: &str) -> bool {
    FILLED.lock().is_ok_and(|f| f.iter().any(|k| k == key))
}

/// Forget every completed claim of namespace `ns` (codex b3-floor #10): it was deleted, and a
/// namespace of the same name later is new storage.
pub(crate) fn forget_namespace(ns: &str) {
    if let Some(used) = DEPENDENCY_USED
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_mut()
    {
        let prefix = format!("{ns}/");
        used.retain(|key, _| !key.starts_with(&prefix));
    }
    if let Some(registry) = TARGET_CLAIMS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_mut()
    {
        registry.retain(|_, record| {
            record.claims.retain(|c| c.namespace != ns);
            !record.claims.is_empty()
        });
    }
    if let Ok(mut f) = FILLED.lock() {
        let pre = format!("{ns}/");
        f.retain(|k| !k.starts_with(&pre));
    }
    if let Ok(mut r) = RESOLVED.lock() {
        let pre = format!("{ns}/");
        r.retain(|(k, _)| !k.starts_with(&pre));
    }
    let mut r = native_refusals();
    let pre = format!("{ns}/");
    r.notes.retain(|(k, _)| !k.starts_with(&pre));
    *r.cleared.entry(ns.to_string()).or_default() += 1;
}

#[cfg(test)]
pub(crate) fn mark_filled_for_test(key: &str) {
    mark_filled(key)
}

#[cfg(test)]
pub(crate) fn filled_for_test(key: &str) -> bool {
    filled(key)
}

fn mark_filled(key: &str) {
    if let Ok(mut f) = FILLED.lock() {
        if !f.iter().any(|k| k == key) {
            f.push(key.to_string());
        }
    }
    if let Some((ns, name)) = key.split_once('/') {
        note_dependency_use(ns, name);
    }
}

/// The tools of `cmd`'s probe the checks image lacks (and `<no OOM accounting>` when its pods
/// count no OOM kill), asked once per image in a probe pod with no network.
fn probe_tools(
    place: &crate::k8s::floor::Place,
    tag: &str,
    floor_image: &str,
    image_id: &str,
    cmd: &[&str],
) -> Result<String, String> {
    static SEEN: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
    let key = format!("{image_id}\u{1f}{}", cmd.join("\u{1f}"));
    if let Some(m) = SEEN
        .lock()
        .ok()
        .and_then(|s| s.iter().find(|(k, _)| *k == key).map(|(_, m)| m.clone()))
    {
        return Ok(m);
    }
    let name = unique_name("probe");
    let mut pod = place.pod(&name, "probe", tag, floor_image);
    pod.empty = vec![("/tmp".into(), "64Mi".into())];
    place
        .start(&pod)
        .map_err(|e| format!("the checks image probe: {e}"))?;
    let out = place.run(&name, cmd, PROBE * 2);
    place.delete(&name);
    let missing = out.map_err(|e| format!("the checks image probe: {e}"))?;
    if let Ok(mut s) = SEEN.lock() {
        s.push((key, missing.clone()));
    }
    Ok(missing)
}

impl Drop for ChecksFloor {
    fn drop(&mut self) {
        if let Ok(mut live) = self.live.lock() {
            for l in live.iter_mut().filter_map(Option::take) {
                self.retire(&l);
            }
        }
        if let Ok(mut stray) = self.stray_maps.lock() {
            for cm in stray.drain(..) {
                self.place.delete_config_map(&cm);
            }
        }
    }
}

/// The entries a cargo fetch is given: no `.cargo` directory (its `config.toml` can name a
/// `build.rustc` or wrapper that cargo would run) and no `rust-toolchain` file.
pub(crate) fn cargo_fill_entries(entries: &[Entry]) -> Vec<Entry> {
    entries
        .iter()
        .filter(|e| {
            !e.path.split('/').any(|c| c == ".cargo")
                && !e
                    .path
                    .rsplit('/')
                    .next()
                    .is_some_and(|b| b.starts_with("rust-toolchain"))
        })
        .cloned()
        .collect()
}

/// A package's node_modules, relative to the side's root.
fn nm_rel(dir: &str) -> String {
    if dir.is_empty() {
        "node_modules".to_string()
    } else {
        format!("{dir}/node_modules")
    }
}

/// The path a package's node_modules is mounted at in a side's tree.
fn nm_path(work: &str, dir: &str) -> String {
    if dir.is_empty() {
        format!("{work}/node_modules")
    } else {
        format!("{work}/{dir}/node_modules")
    }
}

/// The directories the runtime creates (as root) for the subdirectory packages' mount points:
/// every parent of each mount point below the side's root, outermost first.
fn nested_parents(work: &str, nm: &[NmMount]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for m in nm
        .iter()
        .filter(|m| m.failed.is_none() && !m.dir.is_empty())
    {
        let mut acc = work.to_string();
        for c in m.dir.split('/') {
            acc = format!("{acc}/{c}");
            if !out.contains(&acc) {
                out.push(acc.clone());
            }
        }
    }
    out
}

/// In a fill script, before its completion marker: an install that saw an OOM kill marks
/// nothing complete (exit 4: infrastructure), even when npm or cargo exited 0.
const OOM_BEFORE_MARK: &str = "n=$( (cat /sys/fs/cgroup/memory.events \
     || cat /sys/fs/cgroup/memory/memory.oom_control) 2>/dev/null | sed -n 's/^oom_kill //p'); \
     [ \"${n:-0}\" = 0 ] || { echo 'the install ran out of memory'; exit 4; };";

/// Reads (and removes) one check's exit-code file, `rc-$1`: a regular file only, at most 16 bytes.
/// The check's own processes can write the rc dir, so a link to a device or a huge file there
/// never reaches the engine as an unbounded read (core#2109 R-A r2).
const RC_READ: &str = "f=/wicked-rc/rc-$1; [ -f \"$f\" ] && [ ! -L \"$f\" ] && head -c 16 \"$f\" \
     2>/dev/null; rm -f \"$f\"; exit 0";

/// Reads the container's OOM counter: cgroup v2 `memory.events`, else v1 `memory.oom_control`.
const OOM_READ: &str = "cat /sys/fs/cgroup/memory.events 2>/dev/null \
     || cat /sys/fs/cgroup/memory/memory.oom_control 2>/dev/null; exit 0";

/// (core#2109) The `oom_kill` count of a cgroup's events, `None` when they carry none.
pub(crate) fn oom_count(events: &str) -> Option<u64> {
    events
        .lines()
        .find_map(|l| l.strip_prefix("oom_kill "))
        .and_then(|n| n.trim().parse().ok())
}

/// The `oom_kill` count of a cgroup v2 `memory.events` (or a v1 `memory.oom_control`, which
/// spells it the same way).
pub(crate) fn oom_kills(events: &str) -> u64 {
    oom_count(events).unwrap_or(0)
}

/// Whether a check's run is the runtime's failure, not the check's: the runtime's own exec exit
/// codes (125 its own error, 126 not executable, 127 not found) together with its own first line.
/// A check that prints such a line and exits so can only turn its result into a `could_not_run`
/// denial, never into a pass.
pub(crate) fn launcher_failure(first_line: &str, exit: Option<i32>) -> Option<String> {
    let l = first_line.trim_end();
    (matches!(exit, Some(125..=127))
        && (l.starts_with("OCI runtime exec failed")
            || l.starts_with("Error response from daemon")))
    .then(|| format!("the floor container could not run the check: {l}"))
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

#[cfg(unix)]
fn dir_identity(p: &Path) -> Result<(u64, u64), String> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(p)
        .map_err(|e| format!("the base export `{}`: {e}", p.display()))?;
    Ok((m.dev(), m.ino()))
}

#[cfg(not(unix))]
fn dir_identity(p: &Path) -> Result<(u64, u64), String> {
    let m = std::fs::symlink_metadata(p)
        .map_err(|e| format!("the base export `{}`: {e}", p.display()))?;
    Ok((
        0,
        m.modified()
            .ok()
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as u64),
    ))
}

/// A unique name for a container this process starts (process-wide, never reused).
fn unique_name(kind: &str) -> String {
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!(
        "wfloor-{kind}-{}-{}-{nanos:08x}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// `wicked-core floor run --repo <worktree> --base <commit> [--stage creator|verify] [--run <id>]
/// [--full]`: run the repository-checks floor once over a checkout, with whichever runner
/// [`RUNNER_ENV`] picks, and print the report as JSON (stdout). For an operator or a timing run;
/// a governed run's floor is the engine's own. Exit 0 when the floor passed, 1 when it did not,
/// 2 on a usage error. A run id it makes up itself (no `--run`) has its check scratch and target
/// volumes removed at the end.
pub fn run_cli(args: &[String]) -> i32 {
    let arg = |k: &str| {
        args.iter()
            .position(|a| a == k)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let (Some(repo), Some(base)) = (arg("--repo"), arg("--base")) else {
        eprintln!(
            "usage: wicked-core floor run --repo <worktree> --base <commit> \
             [--stage creator|verify] [--run <id>] [--full]"
        );
        return 2;
    };
    let worktree = PathBuf::from(&repo);
    let git_dir =
        match crate::worktree_guard::git(&worktree, &["rev-parse", "--absolute-git-dir"], &[]) {
            Ok(o) => PathBuf::from(String::from_utf8_lossy(&o).trim()),
            Err(e) => {
                eprintln!("{e}");
                return 2;
            }
        };
    let stage = match arg("--stage").as_deref() {
        None | Some("creator") => crate::repo_checks::FloorStage::Creator,
        Some("verify") => crate::repo_checks::FloorStage::Verify,
        Some(o) => {
            eprintln!("--stage {o}: creator or verify");
            return 2;
        }
    };
    let made_up = arg("--run").is_none();
    let run_id = arg("--run").unwrap_or_else(|| format!("floor-run-{}", std::process::id()));
    let ctx = crate::repo_checks::FloorContext {
        stage,
        base_head: Some(base),
        git_dir: Some(git_dir),
        run_id: Some(run_id.clone()),
        ..Default::default()
    };
    // `--full`: the full suite, as a power run at high rigor hands off (DES-POWER-MODE).
    let full = args.iter().any(|a| a == "--full");
    if full {
        crate::power::set_full_suite(&run_id, true);
    }
    let t = Instant::now();
    let report = crate::repo_checks::run_floor(&worktree, &ctx);
    // The made-up namespace goes before any output is written (codex r2): a closed stdout
    // cannot skip it.
    if made_up {
        crate::repo_checks::remove_check_scratch(&worktree, &run_id);
        // The namespace this invocation made up goes with it (codex b3-floor #3): nothing else
        // ever ends a run of that id.
        if let Some(kube) = crate::k8s::engine_home().and_then(|h| crate::k8s::kube_for(&h).ok()) {
            if let Err(e) = crate::k8s::cluster::delete_run(&kube, &run_id, false) {
                eprintln!("wicked-core floor run: the run namespace was not deleted: {e}");
            }
            forget_namespace(&crate::k8s::run_namespace_name(&kube.owner, &run_id));
        }
    }
    eprintln!(
        "wicked-core floor run: {} in {:.1}s",
        if report.passed { "PASSED" } else { "FAILED" },
        t.elapsed().as_secs_f64()
    );
    println!(
        "{}",
        serde_json::to_string_pretty(&report).unwrap_or_default()
    );
    if full {
        crate::power::set_full_suite(&run_id, false);
    }
    if report.passed {
        0
    } else {
        1
    }
}

#[cfg(test)]
pub(crate) mod test_seam {
    use super::Mode;
    use std::cell::Cell;
    thread_local! {
        static MODE: Cell<Option<Mode>> = const { Cell::new(None) };
    }
    pub(crate) fn mode() -> Option<Mode> {
        MODE.with(Cell::get)
    }
    // Its callers are the Unix-only live tests (B-6 review r2: Windows clippy).
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn set_mode(m: Option<Mode>) {
        MODE.with(|c| c.set(m));
    }
}

#[cfg(test)]
#[path = "checks_container_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "checks_container_lockless_tests.rs"]
mod lockless_tests;
