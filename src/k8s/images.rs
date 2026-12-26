//! Engine-built images enter the node's store at use time. Never pull from a registry.

use std::collections::HashSet;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::Value;
use wicked_apps_core::HardenedCommand;

use super::{cluster::NodeInfo, Kube};
use crate::container_floor::{image_id, RemoveOnDrop, Runtime};
use crate::worker_sandbox::FloorUnarmed;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ImageStore {
    Shared,
    Kind { cluster: String },
    K3s,
}

/// A save or a load of a multi-GiB seat image on a loaded host (once per image id per node).
pub(crate) const IMAGE_TRANSFER_TIMEOUT: Duration = Duration::from_secs(15 * 60);

const UNKNOWN_FIX: &str = "select nerdctl on the node's containerd (in namespace k8s.io); \
    the builder's image store is not known to be shared with this node";

impl ImageStore {
    /// Only node facts and the selected builder determine the store. Missing facts refuse.
    pub(crate) fn classify(node: &Value, nerdctl: bool) -> Result<Self, (FloorUnarmed, String)> {
        let provider = node
            .pointer("/spec/providerID")
            .and_then(Value::as_str)
            .unwrap_or("");
        let info = &node["status"]["nodeInfo"];
        let runtime = info["containerRuntimeVersion"].as_str().unwrap_or("");
        if let Some(kind) = provider.strip_prefix("kind://") {
            let parts: Vec<_> = kind.split('/').collect();
            return match parts.as_slice() {
                [provider, cluster, node]
                    if [provider, cluster, node].iter().all(|s| !s.is_empty()) =>
                {
                    Ok(Self::Kind {
                        cluster: cluster.to_string(),
                    })
                }
                _ => Err((
                    FloorUnarmed::ImageUnavailable,
                    format!("invalid kind providerID {provider:?}; {UNKNOWN_FIX}"),
                )),
            };
        }
        if runtime.starts_with("docker://") || (runtime.starts_with("containerd://") && nerdctl) {
            return Ok(Self::Shared);
        }
        if runtime.starts_with("containerd://")
            && (provider.starts_with("k3s://")
                || info["kubeletVersion"]
                    .as_str()
                    .unwrap_or("")
                    .contains("+k3s"))
        {
            return Ok(Self::K3s);
        }
        Err((
            FloorUnarmed::ImageUnavailable,
            format!("unsupported node image store ({runtime:?}); {UNKNOWN_FIX}"),
        ))
    }

    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Kind { .. } => "kind load",
            Self::K3s => "k3s import",
        }
    }

    pub(crate) fn fix(&self) -> String {
        match self {
            Self::Shared => "rebuild the image in the node's shared store; select nerdctl on \
                the node's containerd when using containerd (namespace k8s.io)"
                .into(),
            Self::Kind { cluster } => format!(
                "install kind on the daemon's PATH and make \
                 `kind load image-archive <archive> --name {cluster}` work for this cluster"
            ),
            Self::K3s => "install k3s on the daemon's PATH; the daemon needs access to the k3s \
                containerd socket for `k3s ctr --namespace k8s.io images import <archive>`, or \
                select nerdctl with CONTAINERD_ADDRESS=/run/k3s/containerd/containerd.sock"
                .into(),
        }
    }
}

/// Delete the export before releasing its shared lock. A subsequent process
/// may reclaim abandoned exports only while no process has one in use.
pub(crate) struct ArchiveDir {
    directory: RemoveOnDrop,
    _lease: Option<std::fs::File>,
}

impl ArchiveDir {
    pub(crate) fn path(&self) -> &std::path::Path {
        &self.directory.0
    }
}

/// A private, uniquely-created directory. All archives disappear on success and refusal.
pub(crate) fn archive_dir() -> Result<ArchiveDir, String> {
    static SWEPT: Mutex<Option<HashSet<std::path::PathBuf>>> = Mutex::new(None);
    archive_dir_with(&SWEPT)
}

fn archive_dir_with(
    seen: &Mutex<Option<HashSet<std::path::PathBuf>>>,
) -> Result<ArchiveDir, String> {
    // Keep multi-GiB exports off tmpfs when a daemon/worker state home is available.
    let home = super::engine_home();
    // Only the engine's own home is swept: the temp fallback may be shared by other processes.
    let sweep = home.is_some();
    let base = home
        .map(|home| home.join("image-archives"))
        .unwrap_or_else(|| std::env::temp_dir().join("wicked-image-archives"));
    let mut swept = seen.lock().map_err(|_| "image archive lock is poisoned")?;
    let swept = swept.get_or_insert_with(HashSet::new);
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .recursive(true)
        .create(&base)
        .map_err(|e| format!("cannot create image archive base directory: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("cannot make image archive directory private: {e}"))?;
    }
    // This process's once-only memo cannot tell whether an export belongs to
    // another running daemon, login or updater. The parent lock survives the
    // short directory setup and stays shared for the entire export and read.
    let lease = if sweep {
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW).mode(0o600);
        }
        Some(
            options
                .open(base.join(".active.lock"))
                .map_err(|e| format!("cannot open image archive lock: {e}"))?,
        )
    } else {
        None
    };
    if !swept.contains(&base) && lease.as_ref().is_some_and(|f| f.try_lock().is_ok()) {
        for entry in std::fs::read_dir(&base)
            .map_err(|e| format!("cannot list stale image archives: {e}"))?
        {
            let entry = entry.map_err(|e| format!("cannot read stale image archive entry: {e}"))?;
            if !entry
                .file_name()
                .to_string_lossy()
                .starts_with("wicked-image-")
            {
                continue;
            }
            let result = entry.file_type().and_then(|kind| {
                if kind.is_dir() {
                    std::fs::remove_dir_all(entry.path())
                } else {
                    std::fs::remove_file(entry.path())
                }
            });
            if let Err(e) = result {
                eprintln!(
                    "wicked-core: cannot remove stale archive {}: {e}",
                    entry.path().display()
                );
            }
        }
        swept.insert(base.clone());
        // Unlock before taking the shared lock on platforms without atomic
        // downgrades. No directory exists yet for another sweep to remove.
        if let Some(f) = &lease {
            f.unlock()
                .map_err(|e| format!("cannot release image archive lock: {e}"))?;
        }
    }
    if let Some(f) = &lease {
        f.lock_shared()
            .map_err(|e| format!("cannot protect active image export: {e}"))?;
    }
    let dir = base.join(format!("wicked-image-{}", uuid::Uuid::new_v4().simple()));
    builder
        .recursive(false)
        .create(&dir)
        .map_err(|e| format!("cannot create image archive directory: {e}"))?;
    Ok(ArchiveDir {
        directory: RemoveOnDrop(dir),
        _lease: lease,
    })
}

/// Serialize imports and remember only successful loads, once per cluster/node incarnation/id.
/// The memo is read under its own short lock, so a start whose images are already loaded never
/// waits behind another seat's save+load (core#2149 R-B K6).
pub(crate) fn ensure_loaded(
    kube: &Kube,
    rt: &Runtime,
    node: &NodeInfo,
    tags: &[&str],
) -> Result<(), (FloorUnarmed, String)> {
    if node.store == ImageStore::Shared {
        return Ok(());
    }
    // (kube head, node uid, image id) of every load done.
    type Loaded = HashSet<(Vec<String>, String, String)>;
    static LOADED: Mutex<Option<Loaded>> = Mutex::new(None);
    // Held only across one save+load; never while reading the memo.
    static LOADER: Mutex<()> = Mutex::new(());
    let refuse = |e: String| {
        (
            FloorUnarmed::ImageUnavailable,
            format!("{e}; {}", node.store.fix()),
        )
    };
    let memo = || {
        LOADED
            .lock()
            .map_err(|_| refuse("image load lock is poisoned".into()))
    };
    // A transfer that panicked refuses every later start, memoized or not, as one lock did.
    if LOADED.is_poisoned() || LOADER.is_poisoned() {
        return Err(refuse("image load lock is poisoned".into()));
    }
    let done = |key: &(Vec<String>, String, String)| {
        memo().map(|m| m.as_ref().is_some_and(|l| l.contains(key)))
    };
    let key_of = |tag: &str| {
        image_id(rt, tag)
            .map(|id| (kube.head(None), node.uid.clone(), id))
            .ok_or_else(|| refuse(format!("cannot inspect image {tag} before loading it")))
    };
    for tag in tags {
        if done(&key_of(tag)?)? {
            continue;
        }
        let _loader = LOADER
            .lock()
            .map_err(|_| refuse("image load lock is poisoned".into()))?;
        // Resolved again under the loader: the tag may have moved while this start waited.
        let key = key_of(tag)?;
        if done(&key)? {
            continue;
        }
        let dir = archive_dir().map_err(refuse)?;
        let path = dir.path().join("image.tar");
        let path_arg = path.to_string_lossy().into_owned();
        let mut save = rt.cmd();
        save.args(["save", "-o", &path_arg, tag]);
        let r = super::run_bounded(save, None, rt.bound(IMAGE_TRANSFER_TIMEOUT));
        if !r.ok() {
            return Err(refuse(format!(
                "image save -o {path_arg} {tag} failed: {}",
                r.err_text()
            )));
        }
        std::fs::File::open(&path)
            .map_err(|e| refuse(format!("cannot read saved image archive: {e}")))?;
        let (binary, args): (&str, Vec<&str>) = match &node.store {
            ImageStore::Kind { cluster } => (
                "kind",
                vec!["load", "image-archive", &path_arg, "--name", cluster],
            ),
            ImageStore::K3s => (
                "k3s",
                vec![
                    "ctr",
                    "--namespace",
                    "k8s.io",
                    "images",
                    "import",
                    &path_arg,
                ],
            ),
            ImageStore::Shared => unreachable!(),
        };
        let local = rt
            .cli
            .parent()
            .map(|d| d.join(binary))
            .filter(|p| p.is_file());
        let executable = local
            .or_else(|| crate::validator::find_on_path(binary))
            .ok_or_else(|| refuse(format!("{binary} image loader was not found")))?;
        let mut load = Command::new(executable);
        load.hardened().stdin(Stdio::null()).args(&args);
        let r = super::run_bounded(load, None, rt.bound(IMAGE_TRANSFER_TIMEOUT));
        if !r.ok() {
            return Err(refuse(format!(
                "{binary} {} failed: {}",
                args.join(" "),
                r.err_text()
            )));
        }
        memo()?.get_or_insert_with(HashSet::new).insert(key);
    }
    Ok(())
}

/// Resolve the node anew before an arm, including when its image loads are already memoized.
pub(crate) fn ensure_for(
    kube: &Kube,
    rt: &Runtime,
    tags: &[&str],
) -> Result<(), (FloorUnarmed, String)> {
    let node = super::cluster::single_node(kube, rt)?;
    ensure_loaded(kube, rt, &node, tags)
}

/// Used only on an image-start refusal; failed classification keeps its own named fix.
pub(crate) fn start_fix(kube: &Kube) -> String {
    match crate::container_floor::runtime()
        .map_err(|w| (w, w.describe().to_string()))
        .and_then(|rt| super::cluster::single_node(kube, &rt))
    {
        Ok(node) => node.store.fix(),
        Err((_, e)) => format!("{e}; {UNKNOWN_FIX}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn archives_use_engine_home_and_sweep_only_stale_image_entries_once() {
        let _env = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        struct Restore(Option<std::path::PathBuf>);
        impl Drop for Restore {
            fn drop(&mut self) {
                let _ = super::super::swap_engine_home_for_test(self.0.take());
            }
        }
        let _restore = Restore(super::super::swap_engine_home_for_test(None));
        let home = std::env::temp_dir().join(format!("archive-home-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&home).unwrap();
        let _home = RemoveOnDrop(home.clone());
        super::super::note_engine_home(&home);
        let base = home.join("image-archives");
        std::fs::create_dir_all(base.join("wicked-image-old")).unwrap();
        std::fs::write(base.join("wicked-image-old/file"), b"leftover").unwrap();
        std::fs::write(base.join("wicked-image-file"), b"leftover").unwrap();
        std::fs::write(base.join("keep"), b"keep").unwrap();
        let first = archive_dir().unwrap();
        assert_eq!(first.path().parent(), Some(base.as_path()));
        assert!(!base.join("wicked-image-old").exists());
        assert!(!base.join("wicked-image-file").exists());
        assert!(base.join("keep").exists());
        let second = archive_dir().unwrap();
        assert!(first.path().is_dir() && second.path().is_dir());
        // Each seat-image process starts with a fresh sweep memo. Its first
        // inspection must never remove an export a different process still owns.
        let live = first.path().join("seat.tar");
        std::fs::write(&live, b"still exporting").unwrap();
        let third = archive_dir_with(&Mutex::new(None)).unwrap();
        assert!(live.is_file(), "another process removed an active archive");
        assert!(second.path().is_dir());
        assert!(third.path().is_dir());
        drop(third);
        // Check stale recovery when no other process holds an export.
        let abandoned = base.join("wicked-image-abandoned");
        std::fs::create_dir(&abandoned).unwrap();
        let independent = Mutex::new(None);
        drop(archive_dir_with(&independent).unwrap());
        assert!(abandoned.is_dir() && live.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [base.as_path(), first.path()] {
                assert_eq!(
                    std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                    0o700
                );
            }
        }
        drop(first);
        drop(second);
        drop(archive_dir_with(&independent).unwrap());
        assert!(!abandoned.exists() && !live.exists());
    }

    #[test]
    fn node_store_classification_is_explicit() {
        for (provider, runtime, kubelet, nerdctl, expected) in [
            (
                "kind://docker/c/c-control-plane",
                "containerd://1.7",
                "v1.31",
                false,
                Some(ImageStore::Kind {
                    cluster: "c".into(),
                }),
            ),
            (
                "",
                "docker://27.0.0",
                "v1.31",
                false,
                Some(ImageStore::Shared),
            ),
            (
                "",
                "containerd://1.7",
                "v1.31",
                true,
                Some(ImageStore::Shared),
            ),
            (
                "k3s://node",
                "containerd://1.7",
                "v1.31",
                false,
                Some(ImageStore::K3s),
            ),
            (
                "",
                "containerd://1.7",
                "v1.31+k3s1",
                false,
                Some(ImageStore::K3s),
            ),
            ("", "containerd://1.7", "v1.31", false, None),
            ("", "", "", false, None),
            ("", "cri-o://1.31", "v1.31", false, None),
            ("kind://broken", "docker://27", "v1.31", false, None),
        ] {
            let n = json!({"spec": {"providerID": provider}, "status": {"nodeInfo": {
                "containerRuntimeVersion": runtime, "kubeletVersion": kubelet
            }}});
            let got = ImageStore::classify(&n, nerdctl);
            match expected {
                Some(want) => assert_eq!(got.unwrap(), want),
                None => {
                    let (why, fix) = got.unwrap_err();
                    assert_eq!(why, FloorUnarmed::ImageUnavailable);
                    assert!(fix.contains("select nerdctl"), "{fix}");
                }
            }
        }
    }

    #[cfg(unix)]
    fn fixture(
        store: ImageStore,
        fail: bool,
    ) -> (
        crate::container_floor::RemoveOnDrop,
        Kube,
        Runtime,
        NodeInfo,
        std::path::PathBuf,
    ) {
        let dir = std::env::temp_dir().join(format!("wicked-images-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("calls");
        let cli = dir.join("docker");
        crate::test_env::install_stub(&cli, &format!(
            "#!/bin/sh\necho \"docker $*\" >> '{}'\ncase \"$1\" in\nimage) echo sha256:{};;\nsave) : > \"$3\";;\n*) exit 99;;\nesac\n", log.display(), "a".repeat(64)));
        for name in ["kind", "k3s"] {
            crate::test_env::install_stub(
                &dir.join(name),
                &format!(
                    "#!/bin/sh\necho \"{name} $*\" >> '{}'\n{}\n",
                    log.display(),
                    if fail {
                        "echo load-broke >&2; exit 3"
                    } else {
                        "exit 0"
                    }
                ),
            );
        }
        let kubectl = dir.join("kubectl");
        crate::test_env::install_stub(&kubectl, &format!(
            "#!/bin/sh\necho \"kubectl $*\" >> '{}'\ncase \"$*\" in\n*'get nodes -o json'*) echo '{{\"items\":[{{\"metadata\":{{\"name\":\"n\",\"uid\":\"u\"}},\"status\":{{\"nodeInfo\":{{\"containerRuntimeVersion\":\"containerd://1.7\"}}}}}}]}}';;\n*) exit 99;;\nesac\n", log.display()));
        let kube = Kube {
            kubectl,
            kubeconfig: None,
            desktop_revision: None,
            context: dir.display().to_string(),
            owner: "wtest".into(),
        };
        let node = NodeInfo {
            name: "n".into(),
            uid: dir.display().to_string(),
            store,
        };
        (
            crate::container_floor::RemoveOnDrop(dir),
            kube,
            Runtime::answering(cli),
            node,
            log,
        )
    }

    #[cfg(unix)]
    #[test]
    fn kind_loads_once_per_node_and_image_and_cleans_the_archive() {
        let _env = crate::test_env::ENV_LOCK
            .read()
            .unwrap_or_else(|p| p.into_inner());
        let (_dir, kube, rt, node, log) = fixture(
            ImageStore::Kind {
                cluster: "c".into(),
            },
            false,
        );
        for _ in 0..2 {
            ensure_loaded(&kube, &rt, &node, &["seat:stable"]).unwrap();
        }
        let calls = std::fs::read_to_string(&log).unwrap();
        assert_eq!(calls.matches("docker save -o ").count(), 1, "{calls}");
        assert_eq!(
            calls.matches("kind load image-archive ").count(),
            1,
            "{calls}"
        );
        assert!(calls.contains("--name c"), "{calls}");
        let save = calls
            .lines()
            .find(|l| l.starts_with("docker save"))
            .unwrap();
        assert!(!std::path::Path::new(save.split_whitespace().nth(3).unwrap()).exists());
        let mut replacement = node.clone();
        replacement.uid.push_str("-new");
        ensure_loaded(&kube, &rt, &replacement, &["seat:stable"]).unwrap();
        assert_eq!(
            std::fs::read_to_string(&log)
                .unwrap()
                .matches("kind load")
                .count(),
            2
        );
    }

    /// Replace `dir`'s kind stub with one that logs, then holds until `release` exists. It exits 7
    /// if never released, so a load that answered Ok was held until the test released it.
    #[cfg(unix)]
    fn gate_kind(dir: &std::path::Path, log: &std::path::Path) -> std::path::PathBuf {
        let release = dir.join("release");
        crate::test_env::install_stub(
            &dir.join("kind"),
            &format!(
                "#!/bin/sh\necho \"kind $*\" >> '{}'\ni=0\nwhile [ ! -f '{}' ]; do\n  i=$((i+1)); [ $i -gt 600 ] && exit 7\n  sleep 1\ndone\n",
                log.display(),
                release.display()
            ),
        );
        release
    }

    /// Whether `log` shows `pat` `n` times before `holder` ends or the bound passes. Never
    /// panics, so a caller always releases and joins its threads before it asserts.
    #[cfg(unix)]
    fn logged<T>(
        log: &std::path::Path,
        pat: &str,
        n: usize,
        holder: &std::thread::JoinHandle<T>,
    ) -> bool {
        let t = std::time::Instant::now();
        loop {
            let seen = std::fs::read_to_string(log).unwrap_or_default();
            if seen.matches(pat).count() >= n {
                return true;
            }
            if holder.is_finished() || t.elapsed() > Duration::from_secs(120) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// core#2149 R-B K6: a start whose image is already loaded on its node never waits behind
    /// another seat's save+load, which may hold the loader for up to two transfer timeouts.
    #[cfg(unix)]
    #[test]
    fn a_memoized_load_returns_while_another_seat_holds_the_loader_2149() {
        let _env = crate::test_env::ENV_LOCK
            .read()
            .unwrap_or_else(|p| p.into_inner());
        let kind = || ImageStore::Kind {
            cluster: "c".into(),
        };
        let (_done_dir, kube, rt, node, done_log) = fixture(kind(), false);
        ensure_loaded(&kube, &rt, &node, &["seat:stable"]).unwrap();
        let (slow_dir, slow_kube, slow_rt, slow_node, slow_log) = fixture(kind(), false);
        let release = gate_kind(&slow_dir.0, &slow_log);
        let holder = std::thread::spawn(move || {
            ensure_loaded(&slow_kube, &slow_rt, &slow_node, &["seat:other"])
        });
        let ready = logged(&slow_log, "kind load", 1, &holder);
        let (tx, rx) = std::sync::mpsc::channel();
        let memoized = std::thread::spawn(move || {
            let _ = tx.send(ensure_loaded(&kube, &rt, &node, &["seat:stable"]));
        });
        // The gate opens only after this answer (or the bound), so the other load is still held.
        let answer = ready.then(|| rx.recv_timeout(Duration::from_secs(120)));
        let _ = std::fs::write(&release, "");
        let held = holder.join().unwrap();
        memoized.join().unwrap();
        assert!(ready, "the other seat's load never started: {held:?}");
        assert!(
            matches!(answer, Some(Ok(Ok(())))),
            "a memoized start waited on another seat's load: {answer:?}"
        );
        assert!(
            held.is_ok(),
            "the other load was not held to the release: {held:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&done_log)
                .unwrap()
                .matches("docker save -o ")
                .count(),
            1
        );
    }

    /// core#2149 R-B K6: a second seat that misses the memo while the first loads the same image
    /// re-checks it under the loader and does not transfer the image again.
    #[cfg(unix)]
    #[test]
    fn two_seats_loading_one_image_transfer_it_once_2149() {
        let _env = crate::test_env::ENV_LOCK
            .read()
            .unwrap_or_else(|p| p.into_inner());
        let (dir, kube, rt, node, log) = fixture(
            ImageStore::Kind {
                cluster: "c".into(),
            },
            false,
        );
        let release = gate_kind(&dir.0, &log);
        let seat = |kube: Kube, rt: Runtime, node: NodeInfo| {
            std::thread::spawn(move || ensure_loaded(&kube, &rt, &node, &["seat:stable"]))
        };
        let first = seat(kube.clone(), rt.clone(), node.clone());
        let loading = logged(&log, "kind load", 1, &first);
        let inspected = log_count(&log, "docker image ");
        let second = seat(kube, rt, node);
        // The second seat's own inspect: it has missed the memo and waits on the loader.
        let missed = loading && logged(&log, "docker image ", inspected + 1, &second);
        let _ = std::fs::write(&release, "");
        let (first, second) = (first.join().unwrap(), second.join().unwrap());
        assert!(
            loading && missed,
            "the seats never overlapped: {first:?} {second:?}"
        );
        assert!(first.is_ok() && second.is_ok(), "{first:?} {second:?}");
        assert_eq!(log_count(&log, "docker save -o "), 1);
        assert_eq!(log_count(&log, "kind load "), 1);
    }

    #[cfg(unix)]
    fn log_count(log: &std::path::Path, pat: &str) -> usize {
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .matches(pat)
            .count()
    }

    #[cfg(unix)]
    #[test]
    fn shared_store_runs_no_load_or_save() {
        let (_dir, kube, rt, node, log) = fixture(ImageStore::Shared, false);
        ensure_loaded(&kube, &rt, &node, &["seat:stable"]).unwrap();
        assert!(!log.exists());
    }

    #[cfg(unix)]
    #[test]
    fn failed_kind_load_refuses_with_the_command_and_fix_and_is_retried() {
        let _env = crate::test_env::ENV_LOCK
            .read()
            .unwrap_or_else(|p| p.into_inner());
        let (_dir, kube, rt, node, log) = fixture(
            ImageStore::Kind {
                cluster: "c".into(),
            },
            true,
        );
        for _ in 0..2 {
            let (why, text) = ensure_loaded(&kube, &rt, &node, &["seat:stable"]).unwrap_err();
            assert_eq!(why, FloorUnarmed::ImageUnavailable);
            assert!(
                text.contains("load-broke") && text.contains("kind load image-archive"),
                "{text}"
            );
        }
        assert_eq!(
            std::fs::read_to_string(log)
                .unwrap()
                .matches("kind load")
                .count(),
            2
        );
    }

    #[cfg(unix)]
    #[test]
    fn k3s_import_uses_the_kubelet_namespace_and_names_the_socket_fix() {
        let _env = crate::test_env::ENV_LOCK
            .read()
            .unwrap_or_else(|p| p.into_inner());
        let (_dir, kube, rt, node, log) = fixture(ImageStore::K3s, true);
        let (why, text) = ensure_loaded(&kube, &rt, &node, &["seat:x"]).unwrap_err();
        assert_eq!(why, FloorUnarmed::ImageUnavailable);
        assert!(
            text.contains("CONTAINERD_ADDRESS=/run/k3s/containerd/containerd.sock"),
            "{text}"
        );
        assert!(std::fs::read_to_string(log)
            .unwrap()
            .contains("k3s ctr --namespace k8s.io images import"));
    }

    #[cfg(unix)]
    #[test]
    fn unknown_containerd_refuses_before_a_pod_is_applied() {
        let (_dir, kube, rt, _node, log) = fixture(ImageStore::Shared, false);
        let (why, text) = super::super::cluster::single_node(&kube, &rt).unwrap_err();
        assert_eq!(why, FloorUnarmed::ImageUnavailable);
        assert!(text.contains("select nerdctl"));
        assert!(!std::fs::read_to_string(log).unwrap().contains("apply"));
    }
}
