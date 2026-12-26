//! The checks floor on pods (PARITY B13, B14; k8s-swap B-3): the cluster half of
//! [`crate::checks_container::ChecksFloor`].
//!
//! * **Where.** A run's floor pods, fill pods and cache volumes live in the run's own namespace
//!   (its quota, its deny-all policy, deleted with the run). A floor with no run gets a
//!   namespace of its own, deleted when the floor is dropped ([`Place`]).
//! * **Caches are per run** (deviation from PARITY B14, which named read-only local
//!   PersistentVolumes shared across runs). The engine's account has no PersistentVolume verbs
//!   (B-1 review r1: a PV names a node path), and a claim is visible only in its own namespace.
//!   So each run fills its `node_modules` and cargo registry once, in a fill pod with the
//!   network ([`render::FILL_ROLE`], `fill-egress-internet`), and every floor pod and seat pod of
//!   the run mounts the claim read-only. The fill runs exactly what the Docker floor's install
//!   container ran (no repository code). Cross-run reuse is a measured follow-up.
//! * **Exit codes.** Every check runs under a fixed wrapper that writes its exit code to
//!   [`RC_FILE`] after ending what the check left running ([`check_argv`]); the floor takes the
//!   code only when kubectl's agrees with it, so a lost exec stream is never a check's result
//!   ([`rc_verdict`]).

use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::render::{self, FloorPod};
use super::{cluster, label_value, Kube};

/// The container every floor, fill and probe pod runs its work in.
pub(crate) const CONTAINER: &str = "checks";
/// (core#2109) An acceptance pod's second container: the QE cases run here, never in [`CONTAINER`].
pub(crate) const CASES: &str = "cases";
/// The in-memory dir the check wrapper writes its exit code to.
pub(crate) const RC_DIR: &str = "/wicked-rc";
/// How long a floor or fill pod may take to be admitted and start.
pub(crate) const POD_START: Duration = Duration::from_secs(120);

/// Floor pods whose deletion was not confirmed: (namespace, pod).
static UNREAPED: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

/// (core#1714) How long a claim about to be applied may still be terminating: the bound a
/// waited deletion had ([`Kube::delete_owned`]).
pub(crate) const CLAIM_GONE_BOUND: Duration = Duration::from_secs(180);

/// Where a floor's pods go: the run's namespace, or (no run) one of the floor's own.
#[derive(Debug)]
pub(crate) struct Place {
    pub(crate) kube: Kube,
    pub(crate) ns: String,
    pub(crate) run: String,
    /// The namespace is this floor's alone: deleted when the floor is dropped.
    pub(crate) owned: bool,
}

impl Place {
    /// The run namespace of `run_id` (created when absent), or a namespace of this floor's own.
    pub(crate) fn for_floor(kube: Kube, run_id: Option<&str>) -> Result<Place, String> {
        let (run, owned) = match run_id.filter(|r| !r.is_empty() && *r != "no-run") {
            Some(r) => (r.to_string(), false),
            None => (
                format!("floor-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
                true,
            ),
        };
        let create = || {
            cluster::ensure_run(
                &kube,
                &run,
                &render::RunBudget::default(),
                &format!("{}Gi", render::REPLICA_CLAIM_GI),
            )
        };
        let ns = if owned {
            create()
        } else {
            super::arming_with(&run, create)
        }?;
        Ok(Place {
            kube,
            ns,
            run,
            owned,
        })
    }

    /// A pinned kubectl command in this place's namespace.
    pub(crate) fn cmd(&self) -> Command {
        self.kube.cmd(Some(&self.ns))
    }

    /// `kubectl exec [-i] -c checks <pod> --` (the caller appends the argv).
    pub(crate) fn exec(&self, pod: &str, stdin: bool) -> Command {
        self.exec_in(pod, CONTAINER, stdin)
    }

    /// `kubectl exec [-i] -c <container> <pod> --` (the caller appends the argv).
    pub(crate) fn exec_in(&self, pod: &str, container: &str, stdin: bool) -> Command {
        let mut c = self.cmd();
        c.arg("exec");
        if stdin {
            c.arg("-i");
        }
        c.args(["-c", container, pod, "--"]);
        c
    }

    /// Run `argv` in `pod`, bounded: its stdout on success, else the reason.
    pub(crate) fn run(&self, pod: &str, argv: &[&str], limit: Duration) -> Result<String, String> {
        self.run_in(pod, CONTAINER, argv, limit)
    }

    /// [`Place::run`] in `container`.
    pub(crate) fn run_in(
        &self,
        pod: &str,
        container: &str,
        argv: &[&str],
        limit: Duration,
    ) -> Result<String, String> {
        self.run_coded_in(pod, container, argv, limit)
            .map_err(|(_, e)| e)
    }

    /// [`Place::run`], its failure with kubectl's own exit code: `None` when the call was cut at
    /// `limit`, `Some(-1)` when kubectl was ended by a signal (core#1887: only kubectl's own exit
    /// can carry the command's answer).
    pub(crate) fn run_coded(
        &self,
        pod: &str,
        argv: &[&str],
        limit: Duration,
    ) -> Result<String, (Option<i32>, String)> {
        self.run_coded_in(pod, CONTAINER, argv, limit)
    }

    /// [`Place::run_coded`] in `container`.
    pub(crate) fn run_coded_in(
        &self,
        pod: &str,
        container: &str,
        argv: &[&str],
        limit: Duration,
    ) -> Result<String, (Option<i32>, String)> {
        let mut a: Vec<&str> = vec!["exec", "-c", container, pod, "--"];
        a.extend(argv);
        let r = self.kube.call(Some(&self.ns), &a, None, limit);
        if r.ok() {
            Ok(String::from_utf8_lossy(&r.stdout).into_owned())
        } else {
            Err((r.code, r.err_text()))
        }
    }

    /// (core#2109) Create the ConfigMap `name` of `files` (case file name to text) in this place,
    /// owner- and run-labelled. `Err` is kubectl's own text (an admission refusal names its quota).
    pub(crate) fn config_map(
        &self,
        name: &str,
        files: &std::collections::BTreeMap<String, String>,
    ) -> Result<(), String> {
        self.kube.apply(&[render::accept_config_map(
            &self.ns,
            &self.kube.owner,
            &label_value(&self.run),
            name,
            files,
        )])
    }

    /// (core#2109) Delete the ConfigMap `name` (this daemon's only): whether the API server took
    /// the deletion (the engine's ConfigMaps carry no finalizer, so a taken deletion removes it).
    /// One it did not take goes with the run's namespace at the latest.
    pub(crate) fn delete_config_map(&self, name: &str) -> bool {
        match self
            .kube
            .delete_owned(Some(&self.ns), "configmap", name, false)
        {
            Ok(_) => true,
            Err(e) => {
                eprintln!(
                    "wicked-core: acceptance ConfigMap {name} in {} not confirmed gone: {e}",
                    self.ns
                );
                false
            }
        }
    }

    /// The pod spec's common facts for this place.
    pub(crate) fn pod(&self, name: &str, role: &str, image: &str, floor_image: &str) -> FloorPod {
        FloorPod {
            name: name.to_string(),
            namespace: self.ns.clone(),
            owner: self.kube.owner.clone(),
            run_label: label_value(&self.run),
            role: role.to_string(),
            image: image.to_string(),
            floor_image: floor_image.to_string(),
            memory_limit: "1Gi".into(),
            memory_request: "256Mi".into(),
            env: Vec::new(),
            empty: Vec::new(),
            claims: Vec::new(),
            mkdirs: Vec::new(),
            deadline_secs: 6 * 60 * 60,
            cases: None,
        }
    }

    /// Prove the running pod `name` has no network (it has no egress policy of its own): retried
    /// while the namespace's deny-all lands. `Err` = it does not hold here.
    pub(crate) fn prove_offline(&self, name: &str) -> Result<(), String> {
        let host_ip = self
            .kube
            .get_json(Some(&self.ns), "pod", name)
            .ok()
            .flatten()
            .and_then(|p| {
                p.pointer("/status/hostIP")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .filter(|ip| {
                ip.chars()
                    .all(|c| c.is_ascii_hexdigit() || c == '.' || c == ':')
            });
        // Fail closed (B-3 review r2): no node address, no proof.
        let Some(host_ip) = host_ip else {
            return Err(
                "the floor pod's node address could not be read; the checks do not run here".into(),
            );
        };
        let host_ip = Some(host_ip);
        let script = offline_script(host_ip.as_deref());
        let start = Instant::now();
        let mut last = String::new();
        while start.elapsed() < Duration::from_secs(20) {
            match self.run(
                name,
                &["/floor/busybox", "sh", "-c", &script],
                Duration::from_secs(15),
            ) {
                Ok(out)
                    if out.contains("net=closed")
                        && (host_ip.is_none() || out.contains("node=closed")) =>
                {
                    return Ok(());
                }
                Ok(out) => last = out.replace('\n', " "),
                Err(e) => last = e,
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        Err(format!(
            "the floor pod is not offline ({}); the checks do not run here",
            last.trim()
        ))
    }

    /// Create `spec`'s pod and wait until it runs. A pod that does not start is deleted, and
    /// the reason names what held it (an image, a policy, the quota).
    pub(crate) fn start(&self, spec: &FloorPod) -> Result<(), String> {
        if !test_seam::images_ready() {
            let rt = crate::container_floor::runtime().map_err(|w| w.describe().to_string())?;
            super::images::ensure_for(&self.kube, &rt, &[&spec.image, &spec.floor_image])
                .map_err(|(why, e)| format!("{}: {e}", why.as_str()))?;
        }
        self.reap_earlier()?;
        let doc = render::floor_pod(spec)?;
        let dependencies = crate::checks_container::dependency_mounts(
            &self.kube,
            &self.ns,
            spec.claims.iter().map(|(name, _, _)| name.as_str()),
        )?;
        if let Err(e) = self.kube.apply(&[doc]) {
            self.delete(&spec.name);
            return Err(format!("the {} pod was not admitted: {e}", spec.role));
        }
        let start = Instant::now();
        let mut last = String::new();
        while start.elapsed() < POD_START {
            match self.kube.get_json(Some(&self.ns), "pod", &spec.name) {
                Ok(Some(p)) => {
                    if cluster::running_pod(std::slice::from_ref(&p)).is_some() {
                        if let Some(dependencies) = &dependencies {
                            dependencies.mounted();
                        }
                        return Ok(());
                    }
                    if let Some(why) = stuck(&p) {
                        self.delete(&spec.name);
                        let fix = if why.contains("Image") {
                            format!("; {}", super::images::start_fix(&self.kube))
                        } else {
                            String::new()
                        };
                        return Err(format!("the {} pod cannot start: {why}{fix}", spec.role));
                    }
                    last = p
                        .pointer("/status/phase")
                        .and_then(Value::as_str)
                        .unwrap_or("Pending")
                        .to_string();
                }
                Ok(None) => last = "absent".into(),
                Err(e) => last = e,
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        self.delete(&spec.name);
        Err(format!(
            "the {} pod did not start within {POD_START:?} (last seen: {last})",
            spec.role
        ))
    }

    /// Delete pod `name` (this daemon's only) and wait until it is gone. A pod not confirmed
    /// gone is remembered (codex b3-floor #1): repository code may still run in it, writing the
    /// run's claims, so no further floor pod starts in this namespace until it is.
    pub(crate) fn delete(&self, name: &str) {
        // Registered before the deletion is attempted (codex r2): a floor starting while this
        // one is still being waited out sees it, and waits it out too.
        let entry = (self.ns.clone(), name.to_string());
        if let Ok(mut u) = UNREAPED.lock() {
            u.push(entry.clone());
        }
        match self.kube.delete_owned(Some(&self.ns), "pod", name, true) {
            Ok(_) => {
                if let Ok(mut u) = UNREAPED.lock() {
                    if let Some(i) = u.iter().position(|x| *x == entry) {
                        u.remove(i);
                    }
                }
            }
            Err(e) => eprintln!(
                "wicked-core: floor pod {name} in {} not confirmed gone: {e}",
                self.ns
            ),
        }
    }

    /// Every pod of this namespace an earlier floor left unconfirmed, deleted and waited out
    /// now, or `Err` (the caller starts no pod).
    pub(crate) fn reap_earlier(&self) -> Result<(), String> {
        let mine: Vec<String> = UNREAPED
            .lock()
            .map(|u| {
                u.iter()
                    .filter(|(ns, _)| *ns == self.ns)
                    .map(|(_, n)| n.clone())
                    .collect()
            })
            .unwrap_or_default();
        for name in mine {
            self.kube
                .delete_owned(Some(&self.ns), "pod", &name, true)
                .map_err(|e| {
                    format!(
                        "an earlier floor pod {name} in {} may still run and is not confirmed \
                         gone ({e}); no floor starts beside it",
                        self.ns
                    )
                })?;
            if let Ok(mut u) = UNREAPED.lock() {
                u.retain(|(ns, n)| !(*ns == self.ns && *n == name));
            }
        }
        Ok(())
    }

    /// Ensure the claim `name` exists in this place (idempotent). (core#1714) A claim of that name
    /// still terminating (a retirement marked it without waiting) is waited out first, at most
    /// [`CLAIM_GONE_BOUND`]: applied now, it would be a no-op its deletion then undoes, and the
    /// floor's pod would wait for a claim that is gone.
    pub(crate) fn claim(&self, name: &str, size: &str) -> Result<(), String> {
        self.claim_within(name, size, CLAIM_GONE_BOUND)
    }

    /// [`Self::claim`], waiting at most `gone` for a terminating claim of that name.
    fn claim_within(&self, name: &str, size: &str, gone: Duration) -> Result<(), String> {
        let _admission =
            crate::checks_container::admit_dependency_claim(&self.kube, &self.ns, name)?;
        self.kube
            .wait_not_terminating(Some(&self.ns), "pvc", name, gone)?;
        self.kube
            .apply(&[render::pvc(&self.ns, &self.kube.owner, name, size)])
            .map_err(|e| {
                if e.contains("exceeded quota") {
                    format!("admission_pending: the run's claim quota refused pvc/{name}: {e}")
                } else {
                    e
                }
            })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        if self.owned {
            if let Err(e) = cluster::delete_run(&self.kube, &self.run, false) {
                eprintln!(
                    "wicked-core: the floor namespace {} was not deleted: {e}",
                    self.ns
                );
            }
        }
    }
}

/// Why a pending pod will never start on its own (pure): an image the node does not have
/// (`imagePullPolicy: Never`), or a container that failed to be created.
pub(crate) fn stuck(pod: &Value) -> Option<String> {
    let list = |p: &str| {
        pod.pointer(p)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    // An init container that ran to exit 0 is a step done, not an ending.
    let init = list("/status/initContainerStatuses");
    let main = list("/status/containerStatuses");
    for (s, is_init) in init
        .iter()
        .map(|s| (s, true))
        .chain(main.iter().map(|s| (s, false)))
    {
        if let Some(w) = s.pointer("/state/waiting") {
            let reason = w.get("reason").and_then(Value::as_str).unwrap_or("");
            if matches!(
                reason,
                "ErrImageNeverPull"
                    | "ErrImagePull"
                    | "ImagePullBackOff"
                    | "InvalidImageName"
                    | "CreateContainerConfigError"
                    | "CreateContainerError"
                    | "RunContainerError"
            ) {
                let msg = w.get("message").and_then(Value::as_str).unwrap_or("");
                return Some(format!("{reason} {msg}").trim().to_string());
            }
        }
        if let Some(t) = s.pointer("/state/terminated") {
            let code = t.get("exitCode").and_then(Value::as_i64).unwrap_or(-1);
            if is_init && code == 0 {
                continue;
            }
            let reason = t
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("terminated");
            return Some(format!("a container ended ({reason}, exit {code})"));
        }
    }
    match pod.pointer("/status/phase").and_then(Value::as_str) {
        Some("Failed") | Some("Succeeded") => Some("the pod ended".into()),
        _ => None,
    }
}

/// The argv a check runs as inside its floor pod (pure): the fixed wrapper enters `cwd`, runs
/// `env` + `argv`, ends everything the check left running (`kill -9 -1` spares the pod's PID 1
/// and the wrapper) and writes the check's exit code to its own file, `rc-<id>` under [`RC_DIR`]
/// (review r1: one attempt's code is never read as another's). `env` rides `env(1)`'s argv
/// after `--`: the floor's environment carries no secret.
pub(crate) fn check_argv(
    id: &str,
    cwd: &str,
    env: &[(String, String)],
    argv: &[String],
) -> Vec<String> {
    let mut v: Vec<String> = [
        "/bin/sh",
        "-c",
        concat!(
            "id=$1; cd \"$2\" || exit 126; shift 2; \"$@\"; rc=$?; ",
            "kill -9 -1 2>/dev/null; echo \"$rc\" > /wicked-rc/rc-$id; exit $rc"
        ),
        "wicked-check",
    ]
    .map(String::from)
    .to_vec();
    v.push(id.to_string());
    v.push(cwd.to_string());
    v.push("/usr/bin/env".into());
    v.push("--".into());
    v.extend(env.iter().map(|(k, val)| format!("{k}={val}")));
    // A fixed program between the assignments and the repository's argv (codex b3-floor #5):
    // `env` would read an executable named `./check=fail` as one more assignment and pass.
    // A plain command, not `exec` (codex r2): `exec` takes `--` as its option in bash, and as a
    // program in dash, so an argv starting `--` could pass in one shell; as a simple command it
    // is a program in every shell.
    v.extend(["/bin/sh", "-c", "\"$@\"", "wicked-argv"].map(String::from));
    v.extend(argv.iter().cloned());
    v
}

/// A fresh id for one check's exit-code file (lowercase hex).
pub(crate) fn rc_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..16].to_string()
}

/// The in-pod script that proves a floor pod offline before any repository code runs in it
/// (pure): the internet and the pod's own node (its kubelet port, which listens on every node
/// address) must not answer (review r1: NetworkPolicy does not portably cover node traffic).
pub(crate) fn offline_script(host_ip: Option<&str>) -> String {
    let node = host_ip
        .map(|ip| format!("nc_ {ip} 10250 node & "))
        .unwrap_or_default();
    format!(
        "nc_() {{ if /floor/busybox nc -w 2 \"$1\" \"$2\" </dev/null >/dev/null 2>&1; then echo \"$3=open\"; else echo \"$3=closed\"; fi; }}; \
         nc_ 1.1.1.1 443 net & {node}wait"
    )
}

/// Whether the check's exit code as kubectl reported it (`seen`) is the check's own, given what
/// the wrapper wrote (`rc`; `None` = no file) (pure). `Some(reason)` = the stream was lost: no
/// exit code is evidence then. A check that ran past its deadline or was ended by a signal has
/// no code to compare (`seen` = `None`), and is judged by its caller.
pub(crate) fn rc_verdict(seen: Option<i32>, rc: Option<&str>) -> Option<String> {
    let seen = seen?;
    match rc.map(str::trim).and_then(|r| r.parse::<i32>().ok()) {
        Some(r) if r == seen => None,
        Some(r) => Some(format!(
            "floor infrastructure: the exec stream was lost (kubectl said {seen}, the check \
             exited {r}) — not a failure of the change"
        )),
        None => Some(format!(
            "floor infrastructure: the exec stream was lost before the check finished (kubectl \
             said {seen}, the check left no exit code) — not a failure of the change"
        )),
    }
}

/// (core#2109) A fake-kubectl test's stand-in for the node's image store: the images are there.
pub(crate) mod test_seam {
    #[cfg(test)]
    thread_local! {
        static READY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// Whether this thread's pods skip the image load (never outside a test).
    pub(crate) fn images_ready() -> bool {
        #[cfg(test)]
        return READY.with(std::cell::Cell::get);
        #[cfg(not(test))]
        false
    }

    /// Skip the image load for this thread's pods.
    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn set_images_ready(on: bool) {
        READY.with(|c| c.set(on));
    }
}

#[cfg(all(test, unix))]
mod pr_c2_claim_tests {
    use super::*;

    #[test]
    fn quota_exceeded_claim_apply_is_a_named_admission_refusal() {
        let dir = std::env::temp_dir().join(format!("claim-quota-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let kubectl = dir.join("kubectl");
        crate::test_env::install_stub(&kubectl,
            "#!/bin/sh\ncase \"$*\" in *' get '*) exit 0;; esac\ncat >/dev/null\necho 'exceeded quota: run-budget, requested: persistentvolumeclaims=1' >&2\nexit 1\n");
        let place = Place {
            kube: Kube {
                kubectl,
                kubeconfig: None,
                desktop_revision: None,
                context: "test".into(),
                owner: "me".into(),
            },
            ns: "live-run".into(),
            run: "run".into(),
            owned: false,
        };
        let err = place.claim("target", "64Gi").unwrap_err();
        assert!(err.starts_with("admission_pending:"), "{err}");
        assert!(err.contains("run-budget"), "{err}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn place_with(dir: &std::path::Path, script: &str) -> Place {
        let kubectl = dir.join("kubectl");
        crate::test_env::install_stub(&kubectl, script);
        Place {
            kube: Kube {
                kubectl,
                kubeconfig: None,
                desktop_revision: None,
                context: "test".into(),
                owner: "me".into(),
            },
            ns: "live-run".into(),
            run: "run".into(),
            owned: false,
        }
    }

    /// (core#1714) The retired base target claim is only marked for deletion; a floor claiming the
    /// same name sees it terminating, waits until it is NotFound, and only then applies it.
    #[test]
    fn a_claim_still_terminating_is_applied_only_once_it_is_gone() {
        let dir = std::env::temp_dir().join(format!("claim-gone-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let place = place_with(
            &dir,
            &format!(
                "#!/bin/sh\ncd '{0}' || exit 1\ncase \" $* \" in\n\
                 *' get pvc '*) if [ -f terminating ]; then echo get-terminating >>calls; rm terminating; \
                 echo '{{\"metadata\":{{\"name\":\"target\",\"deletionTimestamp\":\"2026-11-22T00:00:00Z\"}}}}'; \
                 else echo get-gone >>calls; fi;;\n\
                 *' apply '*) cat >/dev/null; echo apply >>calls;;\n\
                 *) exit 9;;\nesac\n",
                dir.display()
            ),
        );
        std::fs::write(dir.join("terminating"), "").unwrap();
        place.claim("target", "64Gi").unwrap();
        let calls = std::fs::read_to_string(dir.join("calls")).unwrap();
        assert_eq!(calls, "get-terminating\nget-gone\napply\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// (core#1714) A claim that stays terminating past the bound, or whose GET fails, is an error
    /// from the claim itself, never an apply.
    #[test]
    fn a_claim_terminating_past_the_bound_or_unreadable_is_not_applied() {
        let dir = std::env::temp_dir().join(format!("claim-stuck-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let place = place_with(
            &dir,
            &format!(
                "#!/bin/sh\ncd '{0}' || exit 1\ncase \" $* \" in\n\
                 *' get pvc '*) if [ -f unreadable ]; then echo 'the server is gone' >&2; exit 1; fi; \
                 echo '{{\"metadata\":{{\"deletionTimestamp\":\"2026-11-22T00:00:00Z\"}}}}';;\n\
                 *' apply '*) cat >/dev/null; echo apply >>calls;;\n\
                 *) exit 9;;\nesac\n",
                dir.display()
            ),
        );
        let err = place
            .claim_within("target", "64Gi", Duration::from_millis(300))
            .unwrap_err();
        assert!(
            err.contains("not confirmed gone or live within 300 ms"),
            "{err}"
        );
        std::fs::write(dir.join("unreadable"), "").unwrap();
        let err = place
            .claim_within("target", "64Gi", Duration::from_secs(5))
            .unwrap_err();
        assert!(err.contains("the server is gone"), "{err}");
        assert!(!dir.join("calls").exists(), "never applied");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
