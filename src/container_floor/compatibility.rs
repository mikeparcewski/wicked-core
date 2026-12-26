//! A package version identifies a download. A successful exercise of the launch
//! contract, tied to the local image id, is what authorizes a worker.
//! Registry I/O happens in the updater, never in a pod or on a chat turn.

use super::{
    check_seat_image, image_id, image_override, inspect_seat_image, offline_seats, seat_package,
    seat_tag_for, seat_tag_on, ImageFacts, Runtime, SeatBase, SeatPackage, PROBE_TIMEOUT,
};
use crate::seat_refresh::MutationLock;
use crate::worker_sandbox::FloorUnarmed;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use wicked_apps_core::HardenedCommand;

const MAX_AGE: u64 = 24 * 60 * 60;
/// [`run_image_test`]'s answer when the exercise ran out of time, which says nothing about the image.
const TIMED_OUT: &str = "The isolated worker check timed out. Try again.";
/// (core#2315) The refusal when the second attempt of a managed image's check ran out of time too.
const TIMED_OUT_TWICE: &str = "The isolated worker check ran out of time twice, which can happen \
    on a busy computer. Try again when it has less to do.";
const MAX_RECEIPT: u64 = 32 * 1024;
const PROBE: &str = include_str!("probe.cjs");
const OPENCODE: &str = include_str!("opencode.cjs");
const INSTALL: &str = r#"d="$(mktemp -d)"; \
      (cd "$d" && npm pack "$CLI_PACKAGE" --silent --ignore-scripts --registry=https://registry.npmjs.org/ >/dev/null); \
      set -- "$d"/*.tgz; test "$#" -eq 1; \
      node -e 'const fs=require("node:fs"),crypto=require("node:crypto");const h=crypto.createHash("sha512");fs.createReadStream(process.argv[1]).on("data",x=>h.update(x)).on("end",()=>{if("sha512-"+h.digest("base64")!==process.env.CLI_INTEGRITY)process.exit(1)})' "$1"; \
      npm install -g --no-fund --no-audit --registry=https://registry.npmjs.org/ "$1"; rm -rf "$d";"#;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Release {
    package: String,
    pub(super) version: String,
    integrity: String,
}

fn package_name(cli: &str) -> Option<&'static str> {
    match seat_package(cli)? {
        SeatPackage::Npm(n) => n.rsplit_once('@').map(|(name, _)| name),
        SeatPackage::Tarball(_) => None,
    }
}

fn stable_version(s: &str) -> Option<[u32; 3]> {
    let mut parts = s.split('.');
    let part = |s: &str| {
        if (s.len() > 1 && s.starts_with('0')) || !s.bytes().all(|b| b.is_ascii_digit()) {
            None
        } else {
            s.parse::<u32>().ok()
        }
    };
    let v = [
        part(parts.next()?)?,
        part(parts.next()?)?,
        part(parts.next()?)?,
    ];
    parts.next().is_none().then_some(v)
}

impl Release {
    fn from_registry(cli: &str, doc: &Value) -> Result<Self, String> {
        let release = Self {
            package: doc["name"].as_str().unwrap_or_default().into(),
            version: doc["version"].as_str().unwrap_or_default().into(),
            integrity: doc["dist"]["integrity"].as_str().unwrap_or_default().into(),
        };
        if doc.get("deprecated").is_some_and(|d| d != false && d != "") || !release.valid(cli) {
            return Err(
                "The registry did not return a stable package with a valid SHA-512 checksum."
                    .into(),
            );
        }
        Ok(release)
    }

    fn valid(&self, cli: &str) -> bool {
        package_name(cli) == Some(&self.package)
            && stable_version(&self.version).is_some()
            && self.integrity.strip_prefix("sha512-").is_some_and(|s| {
                s.len() == 88
                    && base64::engine::general_purpose::STANDARD
                        .decode(s)
                        .is_ok_and(|v| v.len() == 64)
            })
    }

    // Docker tags are shared across worker homes. One home's test build must
    // not retag another home's active worker before that candidate is verified.
    pub(super) fn profile_pin(&self, home: &Path) -> String {
        let scope = Sha256::digest(home.as_os_str().as_encoded_bytes());
        format!("{} {scope:x}", self.identity())
    }

    fn identity(&self) -> String {
        format!(
            "{}@{} {} {}",
            self.package,
            self.version,
            self.integrity,
            super::content_tag(&[INSTALL])
        )
    }

    pub(super) fn configure(&self, df: &mut String, args: &mut Vec<String>) -> Result<(), String> {
        // Stage the verified tarball before npm can run package scripts. The
        // original fallback recipe retains its tag for offline installations.
        let install = r#"npm install -g --no-fund --no-audit "$CLI_PACKAGE";"#;
        if df.matches(install).count() != 1 || df.matches("ARG CLI_PACKAGE=").count() != 1 {
            return Err("This seat recipe has no unique CLI installation step.".into());
        }
        *df = df.replacen(install, INSTALL, 1).replacen(
            "ARG CLI_PACKAGE=",
            "ARG CLI_INTEGRITY=\nARG CLI_PACKAGE=",
            1,
        );
        args.extend([
            format!("CLI_PACKAGE={}@{}", self.package, self.version),
            format!("CLI_PIN={}@{}", self.package, self.version),
            format!("CLI_INTEGRITY={}", self.integrity),
        ]);
        Ok(())
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn lookup(cli: &str) -> Result<Release, String> {
    let name =
        package_name(cli).ok_or_else(|| "No automatic update source for this CLI.".to_string())?;
    if offline_seats() {
        return Err("The workspace is offline. The installed worker can still be checked.".into());
    }
    // No cookie jar, credentials, user curl configuration, redirects, or
    // registry-provided tarball URL. Only built-in npm package names get here.
    let mut curl = Command::new("curl");
    curl.hardened().args([
        "-q",
        "--silent",
        "--fail",
        "--proto",
        "=https",
        "--max-time",
        "12",
        "--max-filesize",
        "1048576",
        "--connect-timeout",
        "5",
        &format!("https://registry.npmjs.org/{name}/latest"),
    ]);
    let out = crate::k8s::run_capped(curl, None, Duration::from_secs(15), 1_048_576);
    if !out.ok() {
        return Err(
            "The latest release could not be read from npm. Check network access and try again."
                .into(),
        );
    }
    let doc: Value = serde_json::from_slice(&out.stdout)
        .map_err(|_| "The registry returned unreadable release metadata.".to_string())?;
    Release::from_registry(cli, &doc)
}

fn contract(cli: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"worker-compatibility-v1\0");
    h.update(cli.as_bytes());
    h.update(PROBE.as_bytes());
    if cli == "opencode" {
        h.update(OPENCODE.as_bytes());
    }
    format!("{:x}", h.finalize())
}

fn directory() -> Result<PathBuf, String> {
    let at = wicked_apps_core::spawn::worker_home_base()
        .map_err(|_| "Could not locate the worker home.")?
        .join("seat-compatibility");
    wicked_apps_core::spawn::refuse_symlinked_home(&at)
        .map_err(|_| "The worker check directory contains a symbolic link.")?;
    Ok(at)
}

fn read<T: for<'a> Deserialize<'a>>(at: &Path) -> Option<T> {
    let meta = fs::symlink_metadata(at).ok()?;
    if !meta.is_file() || meta.len() > MAX_RECEIPT {
        return None;
    }
    serde_json::from_slice(&fs::read(at).ok()?).ok()
}

fn save<T: Serialize>(at: &Path, value: &T) -> Result<(), String> {
    let dir = at.parent().ok_or("No parent for worker check.")?;
    wicked_apps_core::spawn::ensure_private_dir(dir)
        .map_err(|_| "Could not secure the worker check directory.")?;
    let temp = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
    let write = || -> std::io::Result<()> {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        serde_json::to_writer(&mut f, value)?;
        f.flush()?;
        f.sync_all()?;
        drop(f);
        fs::rename(&temp, at)
    };
    if write().is_err() {
        let _ = fs::remove_file(temp);
        return Err("Could not save the worker check. Check access to the worker home.".into());
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Proof {
    cli: String,
    image_id: String,
    version: String,
    contract: String,
    checked_at: u64,
    checks: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Selection {
    tag: String,
    release: Release,
    proof: Proof,
}

fn lock_path(cli: &str) -> Result<PathBuf, String> {
    package_name(cli).ok_or("Unmanaged CLI.")?;
    Ok(directory()?.join(format!("{cli}.json")))
}

fn selected(cli: &str) -> Option<Selection> {
    let lock: Selection = read(&lock_path(cli).ok()?)?;
    (guard_update(cli, &lock.release, None).is_ok()
        && lock.proof.version == lock.release.version
        && lock.proof.cli == cli
        && super::valid_image_id(&lock.proof.image_id).is_some())
    .then_some(lock)
}

pub(super) fn current(cli: &str) -> Option<Release> {
    selected(cli).map(|s| s.release)
}

#[cfg(unix)]
pub(crate) fn active_version(cli: &str) -> Option<String> {
    current(cli).map(|r| r.version)
}

fn guard_update(cli: &str, release: &Release, previous: Option<&Release>) -> Result<(), String> {
    let baseline = seat_package(cli)
        .and_then(|s| s.version())
        .ok_or("Unknown CLI.")?;
    if !release.valid(cli) {
        return Err("Invalid package source or checksum.".into());
    }
    let minimum = previous
        .map(|r| r.version.as_str())
        .filter(|v| stable_version(v) > stable_version(baseline))
        .unwrap_or(baseline);
    if stable_version(&release.version) < stable_version(minimum) {
        return Err(format!(
            "The registry offered an older build than {minimum}. Kept the current worker."
        ));
    }
    if previous
        .is_some_and(|old| old.version == release.version && old.integrity != release.integrity)
    {
        return Err(
            "The registry checksum changed for the same version. Kept the current worker.".into(),
        );
    }
    Ok(())
}

fn receipt_path(cli: &str, id: &str) -> Result<PathBuf, String> {
    if package_name(cli).is_none() || super::valid_image_id(id).is_none() {
        return Err("Invalid worker identity.".into());
    }
    Ok(directory()?.join(format!("{cli}-{}.json", id.trim_start_matches("sha256:"))))
}

fn fresh(proof: &Proof, cli: &str, id: &str, at: u64) -> bool {
    proof.cli == cli
        && proof.image_id == id
        && proof.contract == contract(cli)
        && (1..=at).contains(&proof.checked_at)
        && at - proof.checked_at < MAX_AGE
        && stable_version(&proof.version).is_some()
        && complete(cli, &proof.checks)
}

// The transport and its review controls must have actually run. A successful
// --help or exit code alone cannot become a supported verdict.
fn required_checks(cli: &str) -> Vec<&'static str> {
    let mut required = vec!["binary identity", "headless options"];
    if cli == "opencode" {
        required.extend([
            "binary_found",
            "serve_ready",
            "auth_negative_control",
            "auth_mutating_api_refused",
            "run_json_events",
            "run_completed",
            "session_continuity",
            "failure_is_distinct",
            "mcp_api_registered_tool_offered_and_called",
            "permission_allow_runs_tool",
            "permission_deny_blocks_tool",
            "permission_ask_rejected_headless",
            "mcp_governance_deny_hides_tools",
            "mcp_governance_exact_admit",
        ]);
    } else {
        required.extend(["local response", "stdin follow-up", "conversation context"]);
        if cli == "claude" {
            required.extend([
                "permission hook",
                "gate failure blocks writes",
                "permitted write",
            ]);
        }
    }
    required
}

fn complete(cli: &str, checks: &[String]) -> bool {
    let required = required_checks(cli);
    package_name(cli).is_some()
        && checks.len() <= 40
        && required.iter().all(|name| checks.iter().any(|s| s == name))
        && checks.iter().all(|name| {
            required.contains(&name.as_str())
                || (cli == "opencode"
                    && matches!(
                        name.as_str(),
                        "run_step_finish_event"
                            | "mcp_stdio_tool_called"
                            | "mcp_config_file_tools_offered"
                    ))
        })
}

// One updater per CLI across the daemon, local administration and login.
// Verification uses a separate lock per image so the current worker can
// continue to run while a candidate is downloaded or checked.
fn exclusive(at: &Path, wait: bool) -> Result<MutationLock, String> {
    let dir = at.parent().ok_or("No parent for worker check.")?;
    wicked_apps_core::spawn::ensure_private_dir(dir)
        .map_err(|_| "Could not secure the worker check directory.")?;
    let mut opts = fs::OpenOptions::new();
    opts.create(true).truncate(false).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW).mode(0o600);
    }
    let file = opts
        .open(at.with_extension("lock"))
        .map_err(|_| "Could not open the worker check lock.")?;
    if wait {
        file.lock()
            .map_err(|_| "Could not lock this worker for its check.")?;
    } else {
        file.try_lock()
            .map_err(|_| "An update for this worker is already running.")?;
    }
    Ok(MutationLock(file))
}

#[derive(Deserialize)]
struct Exercise {
    ok: bool,
    version: Option<String>,
    #[serde(default)]
    checks: Vec<String>,
    reason: Option<String>,
}

/// `docker run` of the image `id` in the check's sandbox: no network, host mounts or credentials,
/// started with `entrypoint`. The caller adds what follows the entrypoint.
fn isolated(rt: &Runtime, name: &str, entrypoint: &str, id: &str) -> Command {
    let mut c = rt.cmd();
    c.args([
        "run",
        "--rm",
        "--pull=never",
        "--network=none",
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--user=1000:1000",
        "--pids-limit=192",
        "--memory=1536m",
        "--tmpfs=/tmp:rw,exec,uid=1000,gid=1000,mode=700,size=512m",
        "-e",
        "HOME=/tmp/seat",
        "-w",
        "/tmp",
        "--name",
        name,
        &format!("--entrypoint={entrypoint}"),
        "-i",
        id,
    ]);
    c
}

/// The failed checks of the operator's own images in this process, by CLI and image id: when, and
/// why. A later unit says the same warning without running the whole check again for a day.
static OPERATOR_WARNED: Mutex<BTreeMap<(String, String), (u64, String)>> =
    Mutex::new(BTreeMap::new());

fn operator_warned(cli: &str, id: &str) -> Option<String> {
    image_override(cli)?;
    OPERATOR_WARNED
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&(cli.to_string(), id.to_string()))
        .filter(|(at, _)| now().saturating_sub(*at) < MAX_AGE)
        .map(|(_, why)| why.clone())
}

/// Whether the image has no `cli` command that can start: the seat runs the CLI by its name on
/// the image's `PATH`, and 127 is the runtime's (and a script's missing interpreter's) "not
/// found". Any other answer, a timeout included, proves nothing.
fn cannot_start(rt: &Runtime, cli: &str, id: &str) -> bool {
    let name = format!("wicked-check-{}", uuid::Uuid::new_v4().simple());
    let mut c = isolated(rt, &name, cli, id);
    c.arg("--version");
    let out = crate::k8s::run_capped(c, None, rt.bound(PROBE_TIMEOUT), MAX_RECEIPT);
    if out.code.is_none() {
        let mut remove = rt.cmd();
        remove.args(["rm", "-f", &name]);
        crate::k8s::run_bounded(remove, None, Duration::from_secs(5));
    }
    out.code == Some(127)
}

const COULD_NOT_RUN: &str =
    "The isolated check could not run. Check the container runtime and the worker image.";

#[cfg(test)]
thread_local! {
    /// A test's own short [`check_limit`], for a stand-in that stalls on purpose.
    static CHECK_LIMIT: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

/// How long one exercise of an image may take.
fn check_limit(rt: &Runtime) -> Duration {
    #[cfg(test)]
    if let Some(short) = CHECK_LIMIT.get() {
        return short;
    }
    rt.bound(Duration::from_secs(58))
}

fn run_image_test(rt: &Runtime, cli: &str, id: &str, source: &str) -> Result<Exercise, String> {
    if super::valid_image_id(id).is_none() || package_name(cli).is_none() {
        return Err("Invalid worker identity.".into());
    }
    // Only the synthetic fixture and CLI name cross stdin. No workspace, token,
    // host mounts, registered credentials, user prompt or access to other hosts.
    let name = format!("wicked-check-{}", uuid::Uuid::new_v4().simple());
    let mut c = isolated(rt, &name, "node", id);
    c.args(["-", cli]);
    let limit = check_limit(rt);
    let started = Instant::now();
    let out = crate::k8s::run_capped(c, Some(source.as_bytes()), limit, MAX_RECEIPT);
    if out.code.is_none() {
        let mut remove = rt.cmd();
        remove.args(["rm", "-f", &name]);
        crate::k8s::run_bounded(remove, None, Duration::from_secs(5));
        // Stopped before the limit (it could not start, or flooded its output), or after it already
        // answered: not a check that only ran out of time.
        if started.elapsed() < limit || !out.stdout.is_empty() {
            return Err(COULD_NOT_RUN.into());
        }
        return Err(TIMED_OUT.into());
    }
    let mut test: Exercise =
        serde_json::from_slice(&out.stdout).map_err(|_| COULD_NOT_RUN.to_string())?;
    // The exercises end themselves before the limit above: with `<step> timeout`, or opencode.cjs
    // with its own words for its whole budget. Neither says so after a required check failed.
    if !test.ok
        && test
            .reason
            .as_deref()
            .is_some_and(|r| r.ends_with(" timeout") || r == "hard timeout (47s budget)")
    {
        return Err(TIMED_OUT.into());
    }
    if !out.ok() || !test.ok || test.checks.is_empty() {
        // Treat the worker's output as untrusted. Never display stderr,
        // provider data, paths, or arbitrary CLI diagnostics in the roster.
        let reason = test.reason.filter(|v| {
            v.len() <= 100
                && v.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b" ._-".contains(&c))
        });
        return Err(format!(
            "Worker check failed at {}.",
            reason.as_deref().unwrap_or("the isolated CLI exercise")
        ));
    }
    if test.checks.len() > 40
        || test.checks.iter().any(|s| {
            s.is_empty()
                || s.len() > 64
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b" ._-".contains(&b))
        })
    {
        return Err("The worker returned an invalid check list.".into());
    }
    test.reason = None;
    Ok(test)
}

fn verify(rt: &Runtime, cli: &str, id: &str, force: bool) -> Result<Proof, String> {
    let path = receipt_path(cli, id)?;
    let known = || {
        read::<Proof>(&path)
            .filter(|p| fresh(p, cli, id, now()))
            .map(Ok)
            .or_else(|| operator_warned(cli, id).map(Err))
            .filter(|_| !force)
    };
    if let Some(saved) = known() {
        return saved;
    }
    let _lock = exclusive(&path, true)?;
    if let Some(saved) = known() {
        return saved;
    }
    // (core#2315) Out of time says nothing about the image: the exercise is run once more, once per
    // check. A failed one never is, nor one of the operator's own image, which is used without a pass.
    let managed = image_override(cli).is_none();
    let mut again = managed;
    let mut exercise = |source| loop {
        match run_image_test(rt, cli, id, source) {
            Err(e) if managed && e == TIMED_OUT => {
                if !std::mem::take(&mut again) {
                    return Err(TIMED_OUT_TWICE.to_string());
                }
            }
            done => return done,
        }
    };
    let result = (|| {
        let test = exercise(PROBE)?;
        let version = test
            .version
            .filter(|v| stable_version(v).is_some())
            .ok_or("The worker did not identify its installed version.")?;
        let mut checks = test.checks;
        if cli == "opencode" {
            let exercised = exercise(OPENCODE)?;
            if exercised.version.as_deref() != Some(&version) {
                return Err("The worker reported inconsistent binary versions.".to_string());
            }
            checks.extend(exercised.checks);
        }
        if !complete(cli, &checks) {
            return Err(
                "The worker did not pass all required launch and review checks.".to_string(),
            );
        }
        Ok(Proof {
            cli: cli.into(),
            image_id: id.into(),
            version,
            contract: contract(cli),
            checked_at: now(),
            checks,
        })
    })();
    match result {
        Ok(proof) => {
            save(&path, &proof)?;
            Ok(proof)
        }
        Err(e) => {
            let _ = fs::remove_file(path);
            if image_override(cli).is_some() && !cannot_start(rt, cli, id) {
                OPERATOR_WARNED
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert((cli.to_string(), id.to_string()), (now(), e.clone()));
            }
            Err(e)
        }
    }
}

fn validate_selection(selection: &Selection, tag: &str, proof: &Proof) -> Result<(), String> {
    if selection.tag == tag && selection.proof.image_id != proof.image_id {
        return Err(
            "The managed worker image changed. Check for updates to verify a new build.".into(),
        );
    }
    if selection.release.version != proof.version {
        return Err(
            "The worker version differs from the selected package. Check for updates.".into(),
        );
    }
    Ok(())
}

fn validate_active(cli: &str, tag: &str, proof: &Proof) -> Result<(), String> {
    if image_override(cli).is_none() {
        if let Some(selection) = selected(cli) {
            validate_selection(&selection, tag, proof)?;
        }
    }
    Ok(())
}

/// Only the seat sign-in calls this, and that needs a Unix host (`k8s::login`).
#[cfg(unix)]
pub(crate) fn admit(rt: &Runtime, cli: &str, tag: &str, id: &str) -> Result<(), String> {
    let note = admit_for_arm(rt, cli, tag, id).map_err(|(_, detail)| detail)?;
    if let Some(note) = note {
        eprintln!("wicked-core: {note}");
    }
    Ok(())
}

/// What can help after a failed check of a managed image. The commands check the plain image of
/// this daemon's base; an image made for one repository has no command.
fn check_advice(rt: &Runtime, cli: &str, tag: &str) -> String {
    if active_tag(rt, cli, &SeatBase::from_env()).as_deref() == Some(tag) {
        format!(
            "Run `wicked-core seat-image check {cli}` to repeat the check, or `wicked-core \
             seat-image update {cli}` while online to try the newest release."
        )
    } else {
        "This image was made for this repository; retry the job to repeat its check. If it keeps \
         failing, `WICKED_SEAT_LAYERS=off` leaves out detected toolchain layers, and a \
         repository's own seat base needs a fix in its image."
            .into()
    }
}

/// The operator's own image is used as-is: a failed check (`why`) is said on the unit and the
/// image still runs, unless it is proven to have no CLI that can start.
fn admit_operator(
    rt: &Runtime,
    cli: &str,
    id: &str,
    why: &str,
) -> Result<Option<String>, (FloorUnarmed, String)> {
    let var = format!("WICKED_SEAT_IMAGE_{}", cli.to_ascii_uppercase());
    if operator_warned(cli, id).is_none() && cannot_start(rt, cli, id) {
        return Err((
            FloorUnarmed::SeatImageCheckFailed,
            format!(
                "The image set in {var} has no `{cli}` command that can start (exit 127). Set \
                 {var} to an image that has it, or unset it to use the built-in worker."
            ),
        ));
    }
    Ok(Some(format!(
        "[engine — seat image] the image set in {var} did not pass the compatibility check and is \
         used anyway: {why} `wicked-core seat-image check {cli}` repeats the check."
    )))
}

/// `Ok` carries the unit's note when the operator's own image did not pass its check.
fn admit_for_arm(
    rt: &Runtime,
    cli: &str,
    tag: &str,
    id: &str,
) -> Result<Option<String>, (FloorUnarmed, String)> {
    if package_name(cli).is_some() {
        let proof = match verify(rt, cli, id, false) {
            Ok(proof) => proof,
            Err(e) if image_override(cli).is_some() => return admit_operator(rt, cli, id, &e),
            Err(e) => {
                return Err((
                    FloorUnarmed::SeatImageCheckFailed,
                    format!("{e} {}", check_advice(rt, cli, tag)),
                ))
            }
        };
        // Only a selection mismatch needs an update. A rebuild cannot change the saved selection.
        validate_active(cli, tag, &proof).map_err(|e| {
            (
                FloorUnarmed::SeatImageUpdateRequired,
                format!("{e} Run `wicked-core seat-image update {cli}` while online, then retry."),
            )
        })?;
    }
    Ok(None)
}

fn same_image(a: &str, b: &str) -> bool {
    a.strip_prefix("sha256:").unwrap_or(a) == b.strip_prefix("sha256:").unwrap_or(b)
}

/// [`admit`] for an arm. When the managed tag moved to another image than the one the saved
/// selection proved (a rebuild under the same tag), the selection's own image is admitted by id
/// instead, and only when every check that admits any worker still passes for it: the selection
/// is valid and unrevoked ([`selected`]), names this tag, its receipt for that exact id is fresh
/// and complete for this contract, the version matches, the id is still on the runtime and it
/// passes the container safety checks. Anything else falls through to [`admit`] and today's
/// refusal. The selection is read once here: the updater retags first and saves the selection
/// after (an atomic rename), so either consistent state admits and a half-promoted state never
/// does. The second value is the unit's note ([`admit_operator`]).
pub(crate) fn admit_resolving(
    rt: &Runtime,
    cli: &str,
    tag: &str,
    facts: ImageFacts,
    dests: &[PathBuf],
) -> Result<(ImageFacts, Option<String>), (FloorUnarmed, String)> {
    if package_name(cli).is_some() && image_override(cli).is_none() {
        if let Some(selection) = selected(cli) {
            if selection.tag == tag && !same_image(&selection.proof.image_id, &facts.id) {
                if let Some(proven) = resolve_proven(rt, cli, tag, &selection, dests) {
                    return Ok((proven, None));
                }
            }
        }
    }
    admit_for_arm(rt, cli, tag, &facts.id).map(|note| (facts, note))
}

fn resolve_proven(
    rt: &Runtime,
    cli: &str,
    tag: &str,
    selection: &Selection,
    dests: &[PathBuf],
) -> Option<ImageFacts> {
    let id = selection.proof.image_id.clone();
    let proof =
        read::<Proof>(&receipt_path(cli, &id).ok()?).filter(|p| fresh(p, cli, &id, now()))?;
    validate_selection(selection, tag, &proof).ok()?;
    let facts = inspect_seat_image(rt, &id).ok()?;
    if !same_image(&facts.id, &id) {
        return None;
    }
    check_seat_image(&facts, dests).ok()?;
    Some(facts)
}

fn prove_image(rt: &Runtime, cli: &str, tag: &str, force: bool) -> Result<Proof, String> {
    let facts = inspect_seat_image(rt, tag).map_err(|_| {
        "Could not inspect the local worker image. Check container storage and retry."
    })?;
    check_seat_image(&facts, &[])
        .map_err(|_| "The worker image did not pass the container safety checks.")?;
    let proof = verify(rt, cli, &facts.id, force)?;
    if image_id(rt, tag).as_deref() != Some(&facts.id) {
        return Err("The worker image changed during its check. Try again.".into());
    }
    Ok(proof)
}

// Staged builds live under a candidate tag next to the release's tag, never on it.
fn candidate_of(tag: &str) -> Option<String> {
    let (repo, suffix) = tag.rsplit_once(':')?;
    Some(format!("{repo}:cand-{suffix}"))
}

fn stage(
    rt: &Runtime,
    cli: &str,
    base: &SeatBase,
    r: &Release,
    cand: &str,
) -> Result<String, String> {
    let pkg = seat_package(cli).ok_or("Unknown CLI.")?;
    // A leftover from an update that stopped is this updater's own tag, replaced under its lock.
    remove_tag(rt, cand);
    super::build_seat_release_as(rt, cli, pkg, base, &[], Some(r), Some(cand))
        .map(|(natural, _)| natural)
        .map_err(|_| {
            "Could not install the latest worker. Check network access and container storage."
                .into()
        })
}

fn tag_image(rt: &Runtime, id: &str, tag: &str) -> bool {
    let mut c = rt.cmd();
    c.args(["tag", id, tag]);
    crate::k8s::run_bounded(c, None, rt.bound(PROBE_TIMEOUT)).ok()
}

fn remove_tag(rt: &Runtime, tag: &str) -> bool {
    let mut c = rt.cmd();
    c.args(["image", "rm", tag]);
    crate::k8s::run_bounded(c, None, rt.bound(PROBE_TIMEOUT)).ok()
}

// The updater's own keep-tags: one repository per CLI, one tag per proven image id. A prune of
// dangling images cannot delete an image that carries one. Idempotent by name.
fn keep_repo(cli: &str) -> String {
    format!("wicked-seat-keep-{cli}")
}

fn keep_tag(cli: &str, id: &str) -> Option<String> {
    super::valid_image_id(id)?;
    Some(format!(
        "{}:keep-{}",
        keep_repo(cli),
        id.strip_prefix("sha256:").unwrap_or(id)
    ))
}

fn retain(rt: &Runtime, cli: &str, id: &str) {
    let Some(keep) = keep_tag(cli, id) else {
        return;
    };
    // An id the runtime no longer has is nothing to retain.
    if image_id(rt, id).is_some_and(|found| same_image(&found, id)) && !tag_image(rt, id, &keep) {
        eprintln!("wicked-core: cannot keep the proven {cli} worker image {id}");
    }
}

// Removes only keep-tags in this CLI's keep repository (the names retain() makes) whose id is
// not in `keep`. A tag of any other name or repository is never touched.
fn prune_keep(rt: &Runtime, cli: &str, keep: &[&str]) {
    let repo = keep_repo(cli);
    let mut list = rt.cmd();
    list.args(["image", "ls", "--format", "{{.Repository}}:{{.Tag}}", &repo]);
    let result = crate::k8s::run_bounded(list, None, rt.bound(PROBE_TIMEOUT));
    if !result.ok() {
        return;
    }
    let wanted: Vec<String> = keep.iter().filter_map(|id| keep_tag(cli, id)).collect();
    for tag in String::from_utf8_lossy(&result.stdout).lines() {
        let hex = tag
            .strip_prefix(&format!("{repo}:keep-"))
            .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()));
        if hex.is_some() && !wanted.iter().any(|w| w == tag) {
            remove_tag(rt, tag);
        }
    }
}

fn active_tag(rt: &Runtime, cli: &str, base: &SeatBase) -> Option<String> {
    image_override(cli).or_else(|| seat_tag_on(rt, cli, base, &[]))
}

fn active(rt: &Runtime, cli: &str, base: &SeatBase, mode: &str) -> Result<Proof, String> {
    let tag = active_tag(rt, cli, base).ok_or("Could not identify the configured worker image.")?;
    let id = image_id(rt, &tag).ok_or("Worker image not installed.")?;
    let proof = if mode == "inspect" {
        read::<Proof>(&receipt_path(cli, &id)?)
            .filter(|p| fresh(p, cli, &id, now()))
            .ok_or("The installed worker needs a fresh compatibility check.")?
    } else {
        prove_image(rt, cli, &tag, mode == "check")?
    };
    validate_active(cli, &tag, &proof)?;
    Ok(proof)
}

// The update under the per-CLI exclusive lock. A build is staged under a candidate tag and
// proven there; only a passing proof retags the release's tag (checked against what this updater
// saw first) and then saves the selection by atomic rename. A failed stage or proof leaves the
// tag and the selection untouched. The selected proven image is kept under a keep-tag before
// any tag moves, so a prune cannot delete it while an arm still admits it by id.
#[allow(clippy::too_many_arguments)]
fn apply_release(
    rt: &Runtime,
    cli: &str,
    base: &SeatBase,
    path: &Path,
    _lock: &MutationLock,
    r: Release,
    fetch: bool,
    out: &mut Value,
) -> Result<(), String> {
    let previous = selected(cli);
    guard_update(cli, &r, previous.as_ref().map(|s| &s.release))?;
    if let Some(s) = &previous {
        retain(rt, cli, &s.proof.image_id);
    }
    let target = previous.as_ref().filter(|s| s.release == r).and_then(|s| {
        active_tag(rt, cli, base)
            .filter(|t| *t == s.tag && image_id(rt, t).as_ref() == Some(&s.proof.image_id))
    });
    let (tag, proof) = match target {
        Some(tag) => {
            if fetch {
                out["candidate"] = json!(tag);
                return Ok(());
            }
            let proof = prove_image(rt, cli, &tag, false)?;
            if proof.version != r.version {
                return Err("The executable did not match the verified package version.".into());
            }
            (tag, proof)
        }
        None => {
            let predicted = seat_tag_for(rt, cli, base, &[], Some(&r))
                .ok_or("Could not identify the configured worker image.")?;
            let cand = candidate_of(&predicted).ok_or("Could not identify the candidate image.")?;
            let seen = image_id(rt, &predicted);
            let natural = stage(rt, cli, base, &r, &cand)?;
            if natural != predicted {
                remove_tag(rt, &cand);
                return Err("The worker base changed during the update. Try again.".into());
            }
            if fetch {
                out["candidate"] = json!(cand);
                return Ok(());
            }
            let proof = match prove_image(rt, cli, &cand, false).and_then(|p| {
                if p.version != r.version {
                    Err("The executable did not match the verified package version.".into())
                } else {
                    Ok(p)
                }
            }) {
                Ok(p) => p,
                Err(e) => {
                    remove_tag(rt, &cand);
                    return Err(e);
                }
            };
            // Promotion after proof, compare-and-swap: the release's tag must still name what
            // this updater saw before staging, and the selection must be the one it started from.
            let unchanged = |a: Option<String>, b: Option<String>| match (a, b) {
                (None, None) => true,
                (Some(a), Some(b)) => same_image(&a, &b),
                _ => false,
            };
            let selection_key = |s: &Option<Selection>| {
                s.as_ref()
                    .map(|s| (s.tag.clone(), s.release.clone(), s.proof.image_id.clone()))
            };
            if !unchanged(image_id(rt, &natural), seen)
                || selection_key(&selected(cli)) != selection_key(&previous)
            {
                remove_tag(rt, &cand);
                return Err(
                    "The worker changed while this update ran. Kept the current worker.".into(),
                );
            }
            if let Err(e) = guard_update(cli, &r, current(cli).as_ref()) {
                remove_tag(rt, &cand);
                return Err(e);
            }
            let promoted = tag_image(rt, &proof.image_id, &natural)
                && image_id(rt, &natural).is_some_and(|id| same_image(&id, &proof.image_id));
            remove_tag(rt, &cand);
            if !promoted {
                // Never restore: another updater may own the tag now.
                return Err(
                    "The worker image could not be published. Kept the verified one.".into(),
                );
            }
            (natural, proof)
        }
    };
    let approved = Selection {
        tag,
        release: r,
        proof,
    };
    guard_update(cli, &approved.release, current(cli).as_ref())?;
    save(path, &approved)?;
    // Keep the image just selected and the one it replaced; drop only older keep-tags.
    let selected_id = approved.proof.image_id.clone();
    retain(rt, cli, &selected_id);
    let mut keep = vec![selected_id.as_str()];
    if let Some(old) = previous.as_ref().map(|s| s.proof.image_id.as_str()) {
        keep.push(old);
    }
    prune_keep(rt, cli, &keep);
    out["update"] = json!("current");
    Ok(())
}

// Refresh runs outside any job. A new worker is published by a single atomic
// rename only after the exact immutable image passed every required exercise.
fn execute(rt: &Runtime, cli: &str, mode: &str) -> Value {
    let base = SeatBase::from_env();
    let managed = image_override(cli).is_none();
    let mut out = json!({"cli":cli,"managed":managed,"checked_at":now()});
    if mode == "update" || mode == "fetch" {
        if !managed {
            out["update"] = json!("operator");
        } else {
            let change = (|| -> Result<(), String> {
                let path = lock_path(cli)?;
                let lock = exclusive(&path, false)?;
                let r = lookup(cli)?;
                out["latest"] = json!(r.version);
                apply_release(rt, cli, &base, &path, &lock, r, mode == "fetch", &mut out)
            })();
            if let Err(e) = change {
                out["update"] = json!("failed");
                out["update_error"] = json!(e);
            }
            if mode == "fetch" {
                return out;
            }
        }
    }
    match active(rt, cli, &base, mode) {
        Ok(p) => {
            out["status"] = json!("supported");
            out["worker"] = json!(p);
        }
        Err(e) => {
            out["status"] = json!(if e == "Worker image not installed." {
                "missing"
            } else if mode == "inspect" {
                "unchecked"
            } else {
                "failed"
            });
            out["reason"] = json!(e);
        }
    }
    out["checked_at"] = json!(now());
    out
}

pub(super) fn main(rt: &Runtime, mode: &str, clis: &[String]) -> i32 {
    if clis.is_empty() || clis.iter().any(|cli| package_name(cli).is_none()) {
        eprintln!("seat-image {mode}: choose an enabled worker with a supported package source");
        return 2;
    }
    let seats: Vec<_> = clis.iter().map(|cli| execute(rt, cli, mode)).collect();
    println!("{}", json!({"seats":seats}));
    if seats
        .iter()
        .all(|s| s["update"] != "failed" && (mode == "fetch" || s["status"] == "supported"))
    {
        0
    } else {
        1
    }
}

#[cfg(all(test, unix))]
pub(super) fn record_test_image(cli: &str, id: &str) {
    let proof = Proof {
        cli: cli.into(),
        image_id: id.into(),
        checked_at: now(),
        contract: contract(cli),
        version: seat_package(cli).unwrap().version().unwrap().into(),
        checks: required_checks(cli)
            .into_iter()
            .map(str::to_owned)
            .collect(),
    };
    save(&receipt_path(cli, id).unwrap(), &proof).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(cli: &str, version: &str, salt: u8) -> Release {
        Release {
            package: package_name(cli).unwrap().to_owned(),
            version: version.into(),
            integrity: format!(
                "sha512-{}",
                base64::engine::general_purpose::STANDARD.encode([salt; 64])
            ),
        }
    }

    fn proof(cli: &str) -> Proof {
        Proof {
            cli: cli.into(),
            version: "15.2.1".into(),
            image_id: format!("sha256:{}", "f".repeat(64)),
            contract: contract(cli),
            checked_at: 1_000,
            checks: required_checks(cli)
                .into_iter()
                .map(str::to_string)
                .collect(),
        }
    }

    #[test]
    fn same_release_stages_independently_in_distinct_worker_homes() {
        let r = release("opencode", "2.6.6", 10);
        let first = r.profile_pin(Path::new("/work/one"));
        assert_eq!(first, r.profile_pin(Path::new("/work/one")));
        assert_ne!(first, r.profile_pin(Path::new("/work/two")));
        assert!(!first.contains("/work/one"));
    }

    #[test]
    fn registry_checks_the_package_source_stability_and_integrity() {
        let r = release("opencode", "15.1.2", 17);
        let doc = json!({"name":r.package,"version":r.version,"dist":{"integrity":r.integrity}});
        assert_eq!(Release::from_registry("opencode", &doc).unwrap(), r);
        assert!(Release::from_registry("claude", &doc).is_err());
        assert!(Release::from_registry("agy", &doc).is_err());
        for (field, bad) in [
            ("name", json!("@other/cli")),
            ("name", json!("opencode;whoami")),
            ("version", json!("3.0.0-beta.1")),
            ("version", json!("v2.5.2")),
            ("version", json!("2.2.01")),
            ("version", json!("2.0.2+meta")),
            ("version", json!("2.0")),
            ("version", json!("1.2.3.4")),
            ("deprecated", json!("Security advisory")),
            ("dist", json!({"integrity":"sha512-unsafe"})),
            ("dist", json!({"integrity":"sha1-invalid"})),
        ] {
            let mut d = doc.clone();
            d[field] = bad;
            assert!(Release::from_registry("opencode", &d).is_err(), "{field}");
        }
    }

    #[test]
    fn reject_downgrades_and_same_version_checksum_changes() {
        for cli in super::super::seat_clis().filter(|c| *c != "agy") {
            let r = release(cli, "15.2.1", 11);
            let changed = release(cli, "15.2.1", 12);
            let older = release(cli, "15.1.99", 11);
            let upgrade = release(cli, "15.10.0", 10);
            assert!(guard_update(cli, &r, None).is_ok(), "{cli}");
            assert!(guard_update(cli, &changed, Some(&r)).is_err());
            assert!(guard_update(cli, &older, Some(&r)).is_err());
            assert!(guard_update(cli, &release(cli, "0.0.0", 11), None).is_err());
            assert!(guard_update(cli, &upgrade, Some(&r)).is_ok());
            assert_ne!(r.identity(), changed.identity());
            let mut df = super::super::SEAT_DOCKERFILE.to_owned();
            let mut args = vec![];
            r.configure(&mut df, &mut args).unwrap();
            assert!(df.find("sha512-").unwrap() < df.find("npm install -g").unwrap());
            assert!(args.contains(&format!("CLI_PACKAGE={}@15.2.1", r.package)));
            assert!(args.contains(&format!("CLI_INTEGRITY={}", r.integrity)));
            assert!(r.configure(&mut df, &mut args).is_err());
        }
    }

    #[test]
    fn proof_is_for_one_binary_contract_and_day_only() {
        for cli in super::super::seat_clis().filter(|c| *c != "agy") {
            let mut p = proof(cli);
            assert!(fresh(&p, cli, &p.image_id, 1_001));
            assert!(!fresh(&p, cli, &p.image_id, 999));
            assert!(!fresh(&p, cli, &p.image_id, 1_000 + MAX_AGE));
            assert!(!fresh(&p, cli, "different", 1_001));
            assert!(!fresh(&p, "other", &p.image_id, 1_001));
            p.contract = "yesterday".into();
            assert!(!fresh(&p, cli, &p.image_id, 1_001));
            p.contract = contract(cli);
            p.checks.pop();
            assert!(!fresh(&p, cli, &p.image_id, 1_001));
        }
        for (cli, check) in [
            ("claude", "permission hook"),
            ("claude", "permitted write"),
            ("claude", "gate failure blocks writes"),
            ("opencode", "mcp_governance_exact_admit"),
            ("opencode", "session_continuity"),
            ("codex", "stdin follow-up"),
        ] {
            let mut p = proof(cli);
            p.checks.retain(|s| s != check);
            assert!(!fresh(&p, cli, &p.image_id, 1_001), "{check}");
        }
    }

    #[test]
    fn a_retagged_managed_image_or_different_installed_version_is_refused() {
        let s = Selection {
            tag: "seat:default".into(),
            release: release("codex", "15.2.1", 10),
            proof: proof("codex"),
        };
        let mut p = s.proof.clone();
        assert!(validate_selection(&s, &s.tag, &p).is_ok());
        p.image_id = format!("sha256:{}", "a".repeat(64));
        assert!(validate_selection(&s, &s.tag, &p).is_err());
        // A toolchain layer is physically a different image, checked by its own id.
        assert!(validate_selection(&s, "seat:layers", &p).is_ok());
        p.version = "1.0.1".into();
        assert!(validate_selection(&s, "seat:layers", &p).is_err());
    }

    #[test]
    fn concurrent_updates_are_serialized_and_malformed_proofs_never_grant_access() {
        let temp = super::super::RemoveOnDrop(
            std::env::temp_dir().join(format!("check-{}", uuid::Uuid::new_v4())),
        );
        let path = temp.0.join("test.json");
        let guard = exclusive(&path, false).unwrap();
        // A child spawned on another thread can share the open file until exec.
        #[cfg(unix)]
        let inherited = guard.0.try_clone().unwrap();
        assert!(exclusive(&path, false).is_err());
        drop(guard);
        let _guard = exclusive(&path, false).unwrap();
        #[cfg(unix)]
        drop(inherited);
        save(&path, &proof("copilot")).unwrap();
        assert_eq!(read::<Proof>(&path).unwrap().cli, "copilot");
        fs::write(&path, b"{").unwrap();
        assert!(read::<Proof>(&path).is_none());
        fs::write(&path, vec![0; MAX_RECEIPT as usize + 1]).unwrap();
        assert!(read::<Proof>(&path).is_none());
        #[cfg(unix)]
        {
            let link = temp.0.join("linked");
            save(&path, &proof("claude")).unwrap();
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(read::<Proof>(&link).is_none());
        }
    }
}

// Every admission fixture drives a shell script through test_env::install_stub.
#[cfg(all(test, unix))]
mod admission_tests;
