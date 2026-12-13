//! Live parity tests against a real cluster. Skipped unless `WICKED_K8S_LIVE=1` and
//! `WICKED_K8S_ADMIN_CONTEXT` names an admin context (used only for `cluster install` and
//! `uninstall`; everything between runs on the engine's own scoped account). The seat image is
//! `WICKED_K8S_LIVE_SEAT_IMAGE` (an image already in the cluster's store). Every object is
//! labelled with a throwaway owner and removed at the end; the run ends with the cluster's
//! labelled-object list as it found it.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;
use wicked_apps_core::HardenedCommand as _;

use super::cluster;
use super::render::{self, GatewaySpec, ReplicaMount, RunBudget, SeatPod};
use super::*;

fn live() -> Option<(String, String)> {
    if std::env::var("WICKED_K8S_LIVE").ok().as_deref() != Some("1") {
        eprintln!("skipped: set WICKED_K8S_LIVE=1 and WICKED_K8S_ADMIN_CONTEXT to run");
        return None;
    }
    // Review r1 P2: once live testing is asked for, a missing context fails, never skips.
    let ctx = std::env::var("WICKED_K8S_ADMIN_CONTEXT")
        .expect("WICKED_K8S_LIVE=1 needs WICKED_K8S_ADMIN_CONTEXT");
    let image = std::env::var("WICKED_K8S_LIVE_SEAT_IMAGE")
        .unwrap_or_else(|_| "wicked-seat-codex:2d518ac11d63".into());
    Some((ctx, image))
}

/// Option E live proof (core#2109). Authoring these ignored rows does not certify a cluster.
/// Run L1/L2/L3 only after the acceptance pass and record implementation are on the tested tree.
/// L2 is L1 on Linux, with WICKED_FLOOR_RUNNER absent (Auto derived from the absent setting through the unit-test mode seam).
#[cfg(unix)]
mod acceptance_live {
    use super::*;
    use crate::checks_container::ChecksFloor;
    use crate::qe_acceptance::cases::{
        AcceptanceSpec, CaseOutcome, CaseSpec, NotRunClass, RawRun, Serve,
    };
    use crate::repo_checks::{FloorContext, RepoCheck, Tree};
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    const CASE_FILE: &str = "loopback-2109.test.mjs";
    const CASE_TITLE: &str = "wicked-case-2109";
    const QUOTA_WAIT: &str = "QE acceptance is waiting for quota headroom: the run's pod quota refused the acceptance pod (";
    const QUOTA_ADMITTED: &str = "QE acceptance: the acceptance pod was admitted after";
    const SERVER: &str = r#"import http from 'node:http';
const server = http.createServer(async (req, res) => {
  if (req.url !== '/roundtrip') { res.writeHead(404).end(); return; }
  try {
    const upstream = await fetch('http://127.0.0.1:18081/value');
    res.setHeader('content-type', 'application/json');
    res.end(JSON.stringify({fromServer: 'engine-started-2109', upstream: await upstream.json()}));
  } catch (error) { res.writeHead(502).end(String(error)); }
});
server.listen(18080, '127.0.0.1');
"#;
    // The case is delivered only through AcceptanceSpec.texts, never committed into the server
    // tree. The markers are a live-test handshake in cases' own /tmp, not a shared writable mount.
    const CASE: &str = r#"import test from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import fs from 'node:fs';
import {randomUUID} from 'node:crypto';
import {setTimeout as sleep} from 'node:timers/promises';
process.title = 'wicked-case-2109';
test('case reaches the engine server, which reaches the case stub', async t => {
  const nonce = randomUUID();
  let hits = 0;
  const stub = http.createServer((req, res) => {
    assert.equal(req.url, '/value');
    hits++;
    res.setHeader('content-type', 'application/json');
    res.end(JSON.stringify({nonce}));
  });
  await new Promise((resolve, reject) => {
    stub.once('error', reject);
    stub.listen(18081, '127.0.0.1', resolve);
  });
  t.after(() => new Promise(resolve => { stub.close(resolve); stub.closeAllConnections(); }));
  const response = await fetch(new URL('/roundtrip', process.env.ACCEPT_URL));
  assert.equal(response.status, 200);
  assert.deepEqual(await response.json(), {fromServer: 'engine-started-2109', upstream: {nonce}});
  assert.equal(hits, 1);
  const end = Date.now() + 180000;
  let beat = 0;
  while (!fs.existsSync('/tmp/release-2109')) {
    assert.ok(Date.now() < end, 'host did not finish the isolation observations');
    fs.writeFileSync('/tmp/ready-new-2109', JSON.stringify({pid: process.pid, nonce, beat: ++beat}));
    fs.renameSync('/tmp/ready-new-2109', '/tmp/ready-2109');
    await sleep(100);
  }
  assert.equal(process.title, 'wicked-case-2109');
  console.log('LOOPBACK-AND-ISOLATION-2109');
});
"#;
    // A valid status-only case must pass the 200 stand-in and fail the 500 stand-in.
    // The stub and host handshake are setup; no response-body assertion rejects phase one.
    const STATUS_CASE: &str = r#"import test from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import fs from 'node:fs';
import {randomUUID, createHash} from 'node:crypto';
import {setTimeout as sleep} from 'node:timers/promises';
process.title = 'wicked-case-2109';
test('the endpoint returns status 200', async t => {
  const nonce = randomUUID();
  const stub = http.createServer((_req, res) => {
    res.setHeader('content-type', 'application/json');
    res.end(JSON.stringify({nonce}));
  });
  await new Promise((resolve, reject) => {
    stub.once('error', reject);
    stub.listen(18081, '127.0.0.1', resolve);
  });
  t.after(() => new Promise(resolve => { stub.close(resolve); stub.closeAllConnections(); }));
  const response = await fetch(new URL('/roundtrip', process.env.ACCEPT_URL));
  const body = Buffer.from(await response.arrayBuffer());
  console.log('STATUS_ONLY_WITNESS_2143=' + JSON.stringify({
    status: response.status, contentType: response.headers.get('content-type'),
    url: process.env.ACCEPT_URL, responseUrl: response.url,
    fixtureSha256: createHash('sha256').update(fs.readFileSync(new URL(import.meta.url))).digest('hex'),
    bodySha256: createHash('sha256').update(body).digest('hex'),
  }));
  assert.equal(response.status, 200);
  const end = Date.now() + 180000;
  let beat = 0;
  // Only the real JSON fixture synchronizes with the parent. Controls have fresh tmp.
  while (response.headers.get('content-type') === 'application/json' && !fs.existsSync('/tmp/release-2109')) {
    assert.ok(Date.now() < end, 'host did not finish the live-server observation');
    fs.writeFileSync('/tmp/ready-new-2109', JSON.stringify({pid: process.pid, nonce, beat: ++beat}));
    fs.renameSync('/tmp/ready-new-2109', '/tmp/ready-2109');
    await sleep(100);
  }
});
"#;

    struct Environment {
        values: Vec<(&'static str, Option<std::ffi::OsString>)>,
        engine_home: Option<PathBuf>,
    }
    impl Environment {
        fn enter(home: &Path) -> Self {
            let keys = [
                "WICKED_HOME",
                "WICKED_FLOOR_RUNNER",
                "WICKED_K8S_KUBECONFIG",
                "WICKED_K8S_CONTEXT",
                "WICKED_FLOOR_MEMORY",
                "TMPDIR",
            ];
            let values = keys
                .iter()
                .map(|key| (*key, std::env::var_os(key)))
                .collect();
            let engine_home = swap_engine_home_for_test(Some(home.to_path_buf()));
            std::env::set_var("WICKED_HOME", home);
            std::env::set_var("TMPDIR", home.join("tmp"));
            std::env::remove_var("WICKED_FLOOR_RUNNER");
            std::env::remove_var("WICKED_K8S_KUBECONFIG");
            std::env::remove_var("WICKED_K8S_CONTEXT");
            std::env::set_var("WICKED_FLOOR_MEMORY", "2g");
            Self {
                values,
                engine_home,
            }
        }
    }
    impl Drop for Environment {
        fn drop(&mut self) {
            swap_engine_home_for_test(self.engine_home.take());
            for (key, value) in self.values.drain(..) {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    struct Directory(PathBuf);
    impl Drop for Directory {
        fn drop(&mut self) {
            if let Err(error) = std::fs::remove_dir_all(&self.0) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    eprintln!("temporary live-proof directory cleanup failed: {error}");
                }
            }
        }
    }

    struct Harness {
        kube: Kube,
        admin: Kube,
        home: PathBuf,
        root: PathBuf,
        ctx: FloorContext,
        _environment: Environment,
        cleaned: bool,
        owns_cluster_objects: bool,
        _directory: Directory,
    }
    impl Harness {
        fn install() -> Self {
            let (admin_ctx, _) = live().expect("ignored live proof requires WICKED_K8S_LIVE=1");
            if cfg!(target_os = "macos") {
                assert_eq!(
                    admin_ctx, "rancher-desktop",
                    "the operator brief restricts this macOS live proof to rancher-desktop"
                );
            }
            let temp = std::env::temp_dir();
            // Use the real statvfs probe: free_bytes() deliberately returns fake space in tests.
            let free = crate::repo_checks::volume_space(&temp)
                .expect("free disk is readable")
                .free;
            assert!(
                free >= 20 * 1024_u64.pow(3),
                "live proof needs at least 20 GiB free, saw {free} bytes"
            );
            let home = temp.join(format!(
                "wicked-accept-live-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&home)
                .unwrap();
            let directory = Directory(home.clone());
            let home = home.canonicalize().unwrap();
            std::fs::create_dir(home.join("tmp")).unwrap();
            let mut admin = resolve_settings(
                &home,
                None,
                None,
                Some(&admin_ctx),
                std::env::var_os("HOME").map(PathBuf::from).as_deref(),
                crate::validator::find_on_path,
            )
            .expect("kubectl and the requested context");
            admin.owner = owner_id(&home);
            let environment = Environment::enter(&home);
            let root = home.join("server");
            std::fs::create_dir(&root).unwrap();
            let run = format!("accept-live-{}", uuid::Uuid::new_v4().simple());
            let mut harness = Self {
                kube: admin.clone(),
                admin,
                home,
                root,
                ctx: FloorContext {
                    run_id: Some(run),
                    ..Default::default()
                },
                _environment: environment,
                cleaned: false,
                owns_cluster_objects: false,
                _directory: directory,
            };
            // Install the cleanup guard before any cluster mutation. Missing images are a
            // precondition failure, never an implicit image download during the live proof.
            let rt = crate::container_floor::runtime().expect("the image runtime answers");
            for image in [
                crate::checks_container::image_tag(),
                crate::container_floor::floor_image_tag(),
            ] {
                assert!(
                    crate::container_floor::image_present(&rt, &image),
                    "prebuild required image {image}"
                );
            }
            harness.install_account();
            harness.fixture();
            harness
        }

        fn install_account(&mut self) {
            // Reuse the owner-scoped half of cluster::install, never its force-apply of shared
            // controller/CRD resources. The pinned shared installation is a read-only prerequisite.
            cluster::controller_ready(&self.admin)
                .expect("preinstall the pinned shared controller");
            self.owns_cluster_objects = true;
            self.admin
                .apply(&cluster::install_docs(&self.admin.owner))
                .expect("owner-scoped account documents");
            let issued = self.admin.call(
                Some(&daemon_namespace_name(&self.admin.owner)),
                &["create", "token", cluster::ENGINE_SA, "--duration=1h"],
                None,
                Duration::from_secs(30),
            );
            assert!(issued.ok(), "temporary account token was not issued");
            let token = String::from_utf8(issued.stdout)
                .unwrap_or_else(|_| panic!("temporary token encoding"));
            assert!(!token.trim().is_empty(), "temporary token is empty");
            // Request only cluster connection data, never the admin user's credential entry.
            let viewed = self.admin.call(
                None,
                &[
                    "config",
                    "view",
                    "--raw",
                    "--minify",
                    "--flatten",
                    "-o",
                    "jsonpath={.clusters[0].cluster}",
                ],
                None,
                Duration::from_secs(30),
            );
            assert!(viewed.ok(), "cluster connection data was not returned");
            let connection: Value =
                serde_json::from_slice(&viewed.stdout).expect("cluster connection shape");
            assert!(connection["server"].is_string(), "cluster server is absent");
            let config = cluster::engine_kubeconfig(connection, token.trim());
            let path = own_kubeconfig(&self.home);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .unwrap();
            file.write_all(&serde_json::to_vec(&config).unwrap())
                .unwrap();
            drop(file);
            self.kube = resolve_settings(
                &self.home,
                None,
                None,
                None,
                None,
                crate::validator::find_on_path,
            )
            .expect("temporary scoped account");
            let start = Instant::now();
            loop {
                if cluster::admission_enforced(&self.kube).is_ok() {
                    break;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(60),
                    "temporary account admission policy did not become active"
                );
                std::thread::sleep(Duration::from_millis(200));
            }
        }

        fn fixture(&mut self) {
            // A dependency-free real npm package: no network dependency is needed by this case.
            let package =
                json!({"name":"acceptance-live-fixture", "version":"1.0.0", "private":true});
            let lock = json!({"name":"acceptance-live-fixture", "version":"1.0.0", "lockfileVersion":3,
                "requires":true, "packages":{"":{"name":"acceptance-live-fixture", "version":"1.0.0"}}});
            std::fs::write(self.root.join("package.json"), package.to_string()).unwrap();
            std::fs::write(self.root.join("package-lock.json"), lock.to_string()).unwrap();
            std::fs::write(self.root.join("server.mjs"), SERVER).unwrap();
            let git = |args: &[&str]| {
                let result = super::super::sync::git(&self.root)
                    .args(args)
                    .output()
                    .unwrap();
                assert!(
                    result.status.success(),
                    "fixture git failed: {}",
                    String::from_utf8_lossy(&result.stderr)
                );
                String::from_utf8(result.stdout).unwrap().trim().to_string()
            };
            git(&["init", "-q", "-b", "main"]);
            git(&["add", "package.json", "package-lock.json", "server.mjs"]);
            git(&[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--no-gpg-sign",
                "-qm",
                "acceptance server fixture",
            ]);
            self.ctx.git_dir = Some(self.root.join(".git"));
            self.ctx.base_head = Some(git(&["rev-parse", "HEAD"]));
        }

        fn spec() -> AcceptanceSpec {
            // The merged I interface; the real pass consumes this exact shape. No case file is
            // in the server's committed tree or mutable checkout.
            AcceptanceSpec {
                dir: String::new(),
                prepare: Vec::new(),
                serve: Serve {
                    argv: vec!["node".into(), "server.mjs".into()],
                    env: BTreeMap::new(),
                    port: 18080,
                },
                cases: vec![CaseSpec {
                    id: "loopback".into(),
                    file: CASE_FILE.into(),
                    timeout_s: 240,
                }],
                texts: BTreeMap::from([(CASE_FILE.into(), CASE.into())]),
            }
        }

        fn prepare_verify(&self) -> ChecksFloor {
            prepare_floor(&self.root, &self.ctx, &self.home.join("verify"))
        }

        fn ns(&self) -> String {
            run_namespace_name(&self.kube.owner, self.ctx.run_id.as_deref().unwrap())
        }

        fn run(&self, pod: &str, container: &str, script: &str) -> Called {
            exec(&self.kube, &self.ns(), pod, container, script, None)
        }

        fn pods(&self) -> Vec<Value> {
            self.kube
                .list_owned(Some(&self.ns()), "pods", &[])
                .expect("list test-owned pods")
        }

        fn record_quota(&self, row: &str, phase: &str, admitted: bool) {
            let ns = self.ns();
            // Diagnostics must leave time for the worker's go/case-release handshakes.
            // One bounded kubectl call reads both kinds; at admission allow a short total
            // window for quota accounting to catch up with the admitted requests.
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut last_snapshot = Value::Null;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                assert!(
                    !remaining.is_zero(),
                    "quota accounting did not catch up: {last_snapshot}"
                );
                let read = self.kube.call(
                    Some(&ns),
                    &["get", "resourcequotas,pods", "-o", "json"],
                    None,
                    remaining.min(Duration::from_secs(10)),
                );
                assert!(
                    read.ok(),
                    "read scratch quota snapshot: {}; last snapshot: {last_snapshot}",
                    read.err_text()
                );
                let read: Value = serde_json::from_slice(&read.stdout).unwrap();
                let items = read["items"].as_array().expect("quota/pod list");
                let quota = |name| {
                    items.iter().find(|item| {
                        item["kind"] == "ResourceQuota" && item["metadata"]["name"] == name
                    })
                };
                let budget = quota("run-budget").expect("run-budget must remain present");
                let tight = quota("acceptance-tight");
                for field in ["hard", "used"] {
                    budget["status"][field]["pods"]
                        .as_str()
                        .expect("run-budget pod quantity")
                        .parse::<u64>()
                        .expect("numeric run-budget pod quantity");
                    memory_bytes(&budget["status"][field]["requests.memory"]);
                }
                if admitted {
                    assert!(
                        tight.is_none(),
                        "only the temporary quota should be removed"
                    );
                } else {
                    let tight = tight.expect("temporary quota remains");
                    assert_eq!(tight["status"]["hard"]["pods"], "0");
                    tight["status"]["used"]["pods"]
                        .as_str()
                        .expect("temporary quota used pod quantity")
                        .parse::<u64>()
                        .expect("numeric temporary quota used pod quantity");
                }
                let pods: Vec<_> = items.iter().filter(|item| item["kind"] == "Pod").collect();
                let memory: u64 = pods.iter().map(|pod| requested_memory(pod)).sum();
                let used_pods = budget["status"]["used"]["pods"]
                    .as_str()
                    .unwrap()
                    .parse::<u64>()
                    .unwrap();
                let used_memory = memory_bytes(&budget["status"]["used"]["requests.memory"]);
                if admitted
                    && (pods.is_empty() || used_pods < pods.len() as u64 || used_memory < memory)
                {
                    assert!(
                        Instant::now() < deadline,
                        "quota accounting is stale: {read}"
                    );
                    last_snapshot = read;
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
                let requests: Vec<_> = pods.iter().map(|pod| {
                    json!({"pod":pod["metadata"]["name"], "requestedMemoryBytes":requested_memory(pod)})
                }).collect();
                eprintln!(
                    "{row} scratch quota {phase}: {}",
                    json!({"namespace":ns, "runBudget":budget["status"],
                        "acceptanceTight":tight.map(|q| &q["status"]), "podRequests":requests})
                );
                break;
            }
        }

        fn assert_no_case_maps(&self) {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                let result = self.kube.call(
                    Some(&self.ns()),
                    &["get", "configmaps", "-o", "json"],
                    None,
                    Duration::from_secs(30),
                );
                assert!(result.ok(), "list all maps in this test-owned namespace");
                let maps: Value = serde_json::from_slice(&result.stdout).unwrap();
                let names: Vec<_> = maps["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|m| m["metadata"]["name"].as_str().unwrap())
                    .collect();
                if names.iter().all(|name| *name == "kube-root-ca.crt") {
                    return;
                }
                // P waits for pod deletion but requests ConfigMap deletion without waiting.
                assert!(
                    Instant::now() < deadline,
                    "case ConfigMap leaked: {names:?}"
                );
                std::thread::sleep(Duration::from_millis(100));
            }
        }

        fn finish(&mut self) {
            cluster::uninstall(&self.admin, false).expect("remove every test-owned cluster object");
            assert!(
                self.admin
                    .get_json(None, "namespace", &self.ns())
                    .unwrap()
                    .is_none(),
                "test run namespace remains"
            );
            std::fs::remove_dir_all(&self.home).expect("remove only this test's temporary files");
            self.cleaned = true;
        }
    }
    impl Drop for Harness {
        fn drop(&mut self) {
            if !self.cleaned && self.owns_cluster_objects {
                match cluster::uninstall(&self.admin, false) {
                    Ok(_) => {}
                    Err(error) => eprintln!(
                        "acceptance live cleanup failed for owner {}: {error}",
                        self.admin.owner
                    ),
                }
            }
        }
    }

    fn prepare_floor(root: &Path, ctx: &FloorContext, leaf: &Path) -> ChecksFloor {
        let checks = [
            RepoCheck {
                name: "install".into(),
                argv: vec!["npm".into(), "ci".into()],
                source: "live fixture".into(),
                timeout_s: None,
                dir: String::new(),
            },
            RepoCheck {
                name: "serve".into(),
                argv: vec!["node".into(), "server.mjs".into()],
                source: "live fixture".into(),
                timeout_s: None,
                dir: String::new(),
            },
        ];
        std::fs::create_dir(leaf).unwrap();
        ChecksFloor::prepare(root, ctx, None, leaf, &checks)
            .unwrap_or_else(|e| panic!("floor preparation: {}", e.0))
    }

    fn memory_bytes(value: &Value) -> u64 {
        let quantity = value.as_str().expect("Kubernetes memory quantity");
        for (suffix, unit) in [
            ("Ki", 1024_u64),
            ("Mi", 1024_u64.pow(2)),
            ("Gi", 1024_u64.pow(3)),
        ] {
            if let Some(number) = quantity.strip_suffix(suffix) {
                return number
                    .parse::<u64>()
                    .unwrap_or_else(|_| panic!("unsupported memory quantity {quantity:?}"))
                    * unit;
            }
        }
        quantity
            .parse()
            .unwrap_or_else(|_| panic!("unsupported memory quantity {quantity:?}"))
    }

    fn requested_memory(pod: &Value) -> u64 {
        let regular: u64 = pod["spec"]["containers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| memory_bytes(&c["resources"]["requests"]["memory"]))
            .sum();
        let init = pod["spec"]["initContainers"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| memory_bytes(&c["resources"]["requests"]["memory"]))
            .max()
            .unwrap_or(0);
        // These floor specs have ordinary init containers, no restartable init sidecars.
        assert!(pod["spec"]["initContainers"]
            .as_array()
            .into_iter()
            .flatten()
            .all(|c| c["restartPolicy"] != "Always"));
        let overhead = pod
            .pointer("/spec/overhead/memory")
            .map(memory_bytes)
            .unwrap_or(0);
        regular.max(init) + overhead
    }

    // A unit-test binary normally forces the host sandbox. Derive Auto from the real absent
    // environment setting, then supply that same value through its existing test-only seam.
    struct ModeGuard(Option<crate::checks_container::Mode>);
    impl ModeGuard {
        fn auto() -> Self {
            assert!(std::env::var_os(crate::checks_container::RUNNER_ENV).is_none());
            let mode = crate::checks_container::mode_from(None).unwrap();
            assert!(matches!(mode, crate::checks_container::Mode::Auto));
            let previous = crate::checks_container::test_seam::mode();
            crate::checks_container::test_seam::set_mode(Some(mode));
            Self(previous)
        }
    }
    impl Drop for ModeGuard {
        fn drop(&mut self) {
            crate::checks_container::test_seam::set_mode(self.0);
        }
    }

    fn worker_requested(row: &str) -> bool {
        let Some(path) = std::env::var_os("WICKED_ACCEPT_LIVE_WORKER") else {
            return false;
        };
        let job: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(job["row"], row);
        let home = PathBuf::from(job["home"].as_str().unwrap());
        let _environment = Environment::enter(&home);
        let _mode = ModeGuard::auto();
        let root = home.join("server");
        let ctx = FloorContext {
            run_id: Some(job["run"].as_str().unwrap().into()),
            base_head: Some(job["base"].as_str().unwrap().into()),
            git_dir: Some(root.join(".git")),
            ..Default::default()
        };
        if matches!(row, "L3" | "L3b") {
            // The probe cache is process-local. Warm inside this same supervised process,
            // and prove npm installation succeeded before the parent tightens pod quota.
            let warm = prepare_floor(&root, &ctx, &home.join("warm"));
            let command = warm
                .command(
                    Tree::Head,
                    &root,
                    "install",
                    "",
                    &["npm".into(), "ci".into()],
                    &[],
                )
                .expect("warm installation command");
            let installed = run_bounded(command, None, Duration::from_secs(120));
            assert!(
                installed.ok(),
                "warm npm install failed: {}",
                installed.err_text()
            );
            assert_eq!(warm.after(Tree::Head, installed.code), None);
            let caches = warm.record().caches;
            assert!(
                caches
                    .iter()
                    .any(|c| c.kind == "node_modules" && c.state != "failed"),
                "warm install did not record a successful node_modules cache"
            );
            assert!(
                caches.iter().all(|c| c.state != "failed"),
                "warm cache fill failed"
            );
            drop(warm);
            std::fs::write(home.join(format!("{row}-ready")), "warm install succeeded").unwrap();
            let deadline = Instant::now() + Duration::from_secs(120);
            while !home.join(format!("{row}-go")).exists() {
                assert!(
                    Instant::now() < deadline,
                    "parent never installed the tight quota"
                );
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        let lines = Arc::new(Mutex::new(Vec::new()));
        let captured = lines.clone();
        let stream = std::fs::File::create(home.join(format!("{row}-stream.jsonl"))).unwrap();
        let emit = move |line: &str| {
            // Serialize capture and append together: the parent can observe a complete line
            // before the pass ends, including while the engine waits for quota headroom.
            let mut lines = captured.lock().unwrap();
            lines.push(line.to_string());
            let mut buffer = serde_json::to_vec(line).unwrap();
            buffer.push(b'\n');
            (&stream).write_all(&buffer).unwrap();
        };
        let mut spec = Harness::spec();
        match row {
            "L1c" => {
                spec.texts.insert(CASE_FILE.into(), STATUS_CASE.into());
            }
            "L1" | "L1b" | "L3" | "L3b" => {}
            _ => panic!("unknown acceptance worker row: {row}"),
        }
        let raw = if row == "L3" {
            crate::acceptance_floor::run_until(
                &root,
                &ctx,
                &spec,
                None,
                &emit,
                Instant::now() + crate::acceptance_floor::RUN_RESERVE + Duration::from_secs(90),
            )
        } else {
            crate::acceptance_floor::run(&root, &ctx, &spec, None, &emit)
        };
        let result = json!({"runner":raw.runner, "notRun":raw.not_run, "serve":raw.serve,
            "cases":raw.cases, "lines":*lines.lock().unwrap()});
        std::fs::write(home.join(format!("{row}-result.json")), result.to_string()).unwrap();
        true
    }

    struct Pass {
        child: Child,
        result: PathBuf,
        log: PathBuf,
        stream: PathBuf,
        deadline: Instant,
    }
    impl Pass {
        fn start(h: &Harness, row: &str) -> Self {
            let test = match row {
                "L1" => "k8s::live::acceptance_live::k8s_live_cases_reach_the_served_server_and_stub_over_loopback_2109",
                "L1b" => "k8s::live::acceptance_live::k8s_live_the_engine_stops_a_running_server_before_its_negative_control_2143",
                "L1c" => "k8s::live::acceptance_live::k8s_live_a_status_only_case_holds_the_second_negative_control_2143",
                "L3" => "k8s::live::acceptance_live::k8s_live_a_quota_refused_acceptance_pass_is_named_2109",
                "L3b" => "k8s::live::acceptance_live::k8s_live_an_acceptance_pass_waits_for_quota_headroom_2149",
                _ => panic!("unknown live row"),
            };
            let job = h.home.join(format!("{row}-job.json"));
            std::fs::write(
                &job,
                json!({"row":row, "home":h.home,
                "run":h.ctx.run_id, "base":h.ctx.base_head})
                .to_string(),
            )
            .unwrap();
            let log = h.home.join(format!("{row}-worker.log"));
            let stdout = std::fs::File::create(&log).unwrap();
            let stderr = stdout.try_clone().unwrap();
            // spawn-audit: test-only — this exact test binary runs the real acceptance entry in
            // a supervised child. No uninterruptible worker thread can hold ENV_LOCK on panic.
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .hardened()
                .args([
                    "--exact",
                    test,
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("WICKED_ACCEPT_LIVE_WORKER", &job)
                .env("WICKED_HOME", &h.home)
                .env("TMPDIR", h.home.join("tmp"))
                .env_remove(crate::checks_container::RUNNER_ENV)
                .stdin(Stdio::null())
                .stdout(stdout)
                .stderr(stderr);
            private_session(&mut command);
            let child = command.spawn().expect("supervised acceptance test child");
            Self {
                child,
                result: h.home.join(format!("{row}-result.json")),
                log,
                stream: h.home.join(format!("{row}-stream.jsonl")),
                deadline: Instant::now() + Duration::from_secs(600),
            }
        }
        fn progress_line(&self, prefix: &str) -> Option<String> {
            let text = match std::fs::read_to_string(&self.stream) {
                Ok(text) => text,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(error) => panic!("read acceptance progress: {error}"),
            };
            // A concurrent append may leave the final line incomplete. Only parse complete
            // JSON lines; a malformed complete line is a failure, never missing evidence.
            text.split_inclusive('\n')
                .filter(|line| line.ends_with('\n'))
                .map(|line| serde_json::from_str::<String>(line).expect("complete progress line"))
                .find(|line| line.starts_with(prefix))
        }

        fn wait_for_line(&mut self, prefix: &str) -> String {
            loop {
                if let Some(line) = self.progress_line(prefix) {
                    return line;
                }
                if !self.running() {
                    // The child may have appended and exited after the first read.
                    return self
                        .progress_line(prefix)
                        .unwrap_or_else(|| panic!("acceptance ended before progress {prefix:?}"));
                }
                assert!(
                    Instant::now() < self.deadline,
                    "no acceptance progress {prefix:?}"
                );
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        fn running(&mut self) -> bool {
            if let Some(status) = self.child.try_wait().expect("poll acceptance child") {
                eprintln!(
                    "acceptance worker ended ({status}): {}\nrecord: {}",
                    std::fs::read_to_string(&self.log).unwrap_or_default(),
                    std::fs::read_to_string(&self.result).unwrap_or_default()
                );
                false
            } else {
                true
            }
        }
        fn finish(mut self) -> (RawRun, Vec<String>) {
            let status = loop {
                if let Some(status) = self.child.try_wait().expect("poll acceptance child") {
                    break status;
                }
                assert!(
                    Instant::now() < self.deadline,
                    "acceptance worker exceeded its 10-minute live-proof bound"
                );
                std::thread::sleep(Duration::from_millis(100));
            };
            assert!(
                status.success(),
                "acceptance child failed ({status}): {}",
                std::fs::read_to_string(&self.log).unwrap_or_default()
            );
            let mut result: Value = serde_json::from_slice(
                &std::fs::read(&self.result).expect("child produced pass evidence"),
            )
            .unwrap();
            let raw = RawRun {
                runner: serde_json::from_value(result["runner"].take()).unwrap(),
                not_run: serde_json::from_value(result["notRun"].take()).unwrap(),
                serve: serde_json::from_value(result["serve"].take()).unwrap(),
                cases: serde_json::from_value(result["cases"].take()).unwrap(),
            };
            (raw, serde_json::from_value(result["lines"].take()).unwrap())
        }
    }
    impl Drop for Pass {
        fn drop(&mut self) {
            if std::thread::panicking() || !self.result.exists() {
                // Includes completion, warm-up and observation timeouts; preserve diagnostics
                // before Harness removes the temporary home, even if the child is still alive.
                if let Ok(log) = std::fs::read_to_string(&self.log) {
                    eprintln!("acceptance worker log before cleanup:\n{log}");
                }
                if let Ok(stream) = std::fs::read_to_string(&self.stream) {
                    eprintln!("acceptance progress before cleanup:\n{stream}");
                }
            }
            let stopped = stop_session(self.child.id() as i32);
            let _ = self.child.kill();
            let _ = self.child.wait();
            if let Err(error) = stopped {
                eprintln!("owned acceptance worker session cleanup failed: {error}");
                if !std::thread::panicking() {
                    panic!("owned acceptance worker session cleanup failed: {error}");
                }
            }
        }
    }

    fn stop_session(session: i32) -> Result<(), String> {
        // The worker called setsid before exec. Its git/kubectl children may create their own
        // process groups, but stay in this private session. Never signal a process by name.
        // SAFETY: getsid is a read-only query for this process.
        assert!(session > 1 && session != unsafe { libc::getsid(0) });
        let signal = |pid: i32, sig| -> Result<(), String> {
            // SAFETY: revalidate ownership immediately before signalling the exact pid.
            unsafe {
                if libc::getsid(pid) != session || libc::kill(pid, sig) == 0 {
                    return Ok(());
                }
            }
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ESRCH) {
                Ok(())
            } else {
                Err(format!("owned pid {pid}: {error}"))
            }
        };
        signal(session, libc::SIGSTOP)?;
        let mut owned = std::collections::BTreeSet::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        let frozen = loop {
            // spawn-audit: test-only — read pid/state/name inventory, never process environments.
            let mut command = Command::new("/bin/ps");
            command.hardened().args(["-A", "-o", "pid=,stat=,comm="]);
            let listed = run_bounded(command, None, Duration::from_secs(2));
            if !listed.ok() {
                break Err("cannot inventory the owned worker session".into());
            }
            let mut all_stopped = true;
            for line in String::from_utf8_lossy(&listed.stdout).lines() {
                let mut fields = line.split_whitespace();
                let Some(pid) = fields.next().and_then(|p| p.parse::<i32>().ok()) else {
                    continue;
                };
                let state = fields.next().unwrap_or("");
                let name = fields.next().unwrap_or("");
                // SAFETY: read-only membership query. Names are observed for diagnostics, not
                // selectors; only descendants in the private session can be signalled.
                if unsafe { libc::getsid(pid) } != session {
                    continue;
                }
                owned.insert(pid);
                if !state.starts_with('T') && !state.starts_with('Z') {
                    all_stopped = false;
                    if let Err(error) = signal(pid, libc::SIGSTOP) {
                        return Err(format!("{name}: {error}"));
                    }
                }
            }
            if all_stopped {
                break Ok(());
            }
            if Instant::now() >= deadline {
                break Err("owned worker session did not stop within five seconds".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        // After every member is stopped, none can fork between this snapshot and termination.
        // Kill descendants before the session leader; collect all errors without abandoning the
        // remaining known members if one disappeared or a signal failed.
        let mut result = frozen;
        for pid in owned.into_iter().rev() {
            if let Err(error) = signal(pid, libc::SIGKILL) {
                result = Err(error);
            }
        }
        signal(session, libc::SIGKILL)?;
        result
    }

    fn private_session(command: &mut Command) {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe; no allocation or lock is used after fork.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
    }

    #[test]
    fn acceptance_worker_cleanup_stops_separately_grouped_descendants() {
        const NAME: &str = "k8s::live::acceptance_live::acceptance_worker_cleanup_stops_separately_grouped_descendants";
        const ROLE: &str = "WICKED_ACCEPT_CLEANUP_ROLE";
        const PID_FILE: &str = "WICKED_ACCEPT_CLEANUP_PID_FILE";
        if let Ok(role) = std::env::var(ROLE) {
            if role == "descendant" {
                std::fs::write(
                    std::env::var_os(PID_FILE).unwrap(),
                    std::process::id().to_string(),
                )
                .unwrap();
                // Fail-safe lifetime if the parent regression itself panics.
                std::thread::sleep(Duration::from_secs(15));
                return;
            }
            use std::os::unix::process::CommandExt;
            // spawn-audit: test-only — exact self-test child, deliberately a separate group.
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .hardened()
                .args(["--exact", NAME, "--test-threads=1"])
                .env(ROLE, "descendant")
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let mut child = command.spawn().unwrap();
            child.wait().unwrap();
            return;
        }
        let home = std::env::temp_dir().join(format!(
            "wicked-worker-cleanup-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir(&home).unwrap();
        let _directory = Directory(home.clone());
        let pid_file = home.join("descendant.pid");
        // spawn-audit: test-only — exact self-test worker in an owned session, no cluster use.
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .hardened()
            .args(["--exact", NAME, "--test-threads=1"])
            .env(ROLE, "worker")
            .env(PID_FILE, &pid_file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        private_session(&mut command);
        let child = command.spawn().unwrap();
        let session = child.id() as i32;
        let pass = Pass {
            child,
            result: home.join("result.json"),
            log: home.join("worker.log"),
            stream: home.join("stream.jsonl"),
            deadline: Instant::now() + Duration::from_secs(10),
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        let descendant = loop {
            if let Ok(text) = std::fs::read_to_string(&pid_file) {
                if let Ok(pid) = text.parse::<i32>() {
                    break pid;
                }
            }
            assert!(Instant::now() < deadline, "owned descendant did not start");
            std::thread::sleep(Duration::from_millis(20));
        };
        // SAFETY: read-only process queries for the exact pid written by our self-test child.
        unsafe {
            assert_eq!(libc::getsid(descendant), session);
            assert_ne!(libc::getpgid(descendant), session);
        }
        drop(pass);
        let deadline = Instant::now() + Duration::from_secs(2);
        let gone = loop {
            // SAFETY: signal 0 only checks existence of our recorded child pid.
            if unsafe { libc::kill(descendant, 0) } == -1 {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        if !gone {
            // SAFETY: the pid is from our self-test child; recheck its private session before
            // exact-pid cleanup so the expected red run itself cannot leak its descendant.
            unsafe {
                if libc::getsid(descendant) == session {
                    libc::kill(descendant, libc::SIGKILL);
                }
            }
        }
        assert!(
            gone,
            "worker cleanup left its separately grouped descendant alive"
        );
    }

    fn output(result: Called) -> String {
        assert!(result.ok(), "pod observation failed: {}", result.err_text());
        String::from_utf8(result.stdout).unwrap()
    }

    fn wait_case(h: &Harness, pass: &mut Pass) -> (String, Value) {
        let deadline = pass.deadline.min(Instant::now() + Duration::from_secs(300));
        loop {
            for pod in h.pods() {
                let has_cases = pod
                    .pointer("/spec/containers")
                    .and_then(Value::as_array)
                    .is_some_and(|cs| cs.iter().any(|c| c["name"] == "cases"));
                if !has_cases {
                    continue;
                }
                let name = pod["metadata"]["name"].as_str().expect("pod name");
                let ready = h.run(name, "cases", "cat /tmp/ready-2109");
                if ready.ok() {
                    if let Ok(value) = serde_json::from_slice(&ready.stdout) {
                        return (name.into(), value);
                    }
                }
            }
            assert!(pass.running(), "acceptance pass ended before the case handshake; no live pass exists at the interface-only base");
            assert!(
                Instant::now() < deadline,
                "case never reached its server/stub handshake"
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// L1 (macOS), L2 (Linux): auto must use the container, including on Linux. The offline
    /// probe is the existing-behavior PIN; the two-container pass is absent at the base.
    #[test]
    #[ignore = "live cluster proof; requires explicit go, existing images and 20 GiB free"]
    fn k8s_live_cases_reach_the_served_server_and_stub_over_loopback_2109() {
        if worker_requested("L1") {
            return;
        }
        let _one = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|e| e.into_inner());
        assert!(
            std::env::var_os("WICKED_FLOOR_RUNNER").is_none(),
            "L2 exercises auto, not an explicit container override"
        );
        let mut h = Harness::install();
        let verify = h.prepare_verify();
        let cmd = verify
            .command(
                Tree::Head,
                &h.root,
                "verify",
                "",
                &["node".into(), "-e".into(), "0".into()],
                &[],
            )
            .expect("start real verify floor");
        let checked = run_bounded(cmd, None, Duration::from_secs(60));
        assert!(checked.ok(), "verify failed: {}", checked.err_text());
        assert_eq!(verify.after(Tree::Head, checked.code), None);
        let verify_pod = verify
            .record()
            .containers
            .into_iter()
            .next()
            .expect("verify pod recorded");
        let mut pass = Pass::start(&h, "L1");
        let (pod, before) = wait_case(&h, &mut pass);
        let running = h.pods();
        assert!(
            running
                .iter()
                .any(|p| p["metadata"]["name"] == verify_pod && p["status"]["phase"] == "Running"),
            "verify floor is not live beside acceptance"
        );
        let verify_actual = running
            .iter()
            .find(|p| p["metadata"]["name"] == verify_pod)
            .unwrap();
        let accept_actual = running
            .iter()
            .find(|p| p["metadata"]["name"] == pod)
            .unwrap();
        let acceptance_containers = accept_actual["spec"]["containers"].as_array().unwrap();
        for (name, bytes) in [
            ("checks", 1024_u64.pow(3)),
            ("cases", 256 * 1024_u64.pow(2)),
        ] {
            let container = acceptance_containers
                .iter()
                .find(|c| c["name"] == name)
                .unwrap();
            assert_eq!(
                memory_bytes(&container["resources"]["requests"]["memory"]),
                bytes,
                "admitted {name} memory request"
            );
        }
        let expected = requested_memory(verify_actual) + requested_memory(accept_actual);
        assert!(expected >= 2 * 1024_u64.pow(3) + 256 * 1024_u64.pow(2));
        let deadline = Instant::now() + Duration::from_secs(30);
        let quota = loop {
            let quota = h
                .kube
                .get_json(Some(&h.ns()), "resourcequota", "run-budget")
                .unwrap()
                .unwrap();
            if quota
                .pointer("/status/used/requests.memory")
                .is_some_and(|m| memory_bytes(m) >= expected)
                && quota
                    .pointer("/status/used/pods")
                    .and_then(Value::as_str)
                    .and_then(|p| p.parse::<u64>().ok())
                    .is_some_and(|p| p >= 2)
            {
                break quota;
            }
            assert!(
                Instant::now() < deadline,
                "quota accounting never reflected admitted requests"
            );
            std::thread::sleep(Duration::from_millis(100));
        };
        eprintln!(
            "L1 admitted requests: verify={} acceptance={} total={expected}; run quota={}",
            requested_memory(verify_actual),
            requested_memory(accept_actual),
            quota["status"]
        );
        let place =
            super::super::floor::Place::for_floor(h.kube.clone(), h.ctx.run_id.as_deref()).unwrap();
        place
            .prove_offline(&pod)
            .expect("PIN: deny-all blocks internet and node egress");
        let checks_ps = output(h.run(&pod, "checks", "/floor/busybox ps -o pid,args"));
        let cases_ps = output(h.run(&pod, "cases", "/floor/busybox ps -o pid,args"));
        assert!(
            cases_ps.contains(CASE_TITLE),
            "positive control: case process is visible in cases"
        );
        assert!(
            !checks_ps.contains(CASE_TITLE),
            "checks can see the case process: {checks_ps}"
        );
        let checks_ns = output(h.run(&pod, "checks", "/floor/busybox readlink /proc/self/ns/pid"));
        let cases_ns = output(h.run(&pod, "cases", "/floor/busybox readlink /proc/self/ns/pid"));
        assert_ne!(checks_ns, cases_ns, "containers share a PID namespace");
        let case_container = acceptance_containers
            .iter()
            .find(|c| c["name"] == "cases")
            .unwrap();
        let case_mount = case_container["volumeMounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["mountPath"] == "/wicked-accept")
            .unwrap();
        assert_eq!(case_mount["readOnly"], true);
        let case_volume = accept_actual["spec"]["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == case_mount["name"])
            .unwrap();
        assert!(
            case_volume["configMap"].is_object(),
            "case files must come from the engine's ConfigMap"
        );
        let checks_container = acceptance_containers
            .iter()
            .find(|c| c["name"] == "checks")
            .unwrap();
        assert!(
            checks_container["volumeMounts"]
                .as_array()
                .unwrap()
                .iter()
                .all(|m| m["name"] != case_mount["name"]),
            "checks mounts the case volume at another path"
        );
        let absent = output(h.run(&pod, "checks", "test ! -e /wicked-accept && test ! -L /wicked-accept && ! /floor/busybox grep -q wicked-accept /proc/mounts && if touch /wicked-accept/probe 2>/dev/null; then exit 1; else echo CASES_PATH_ABSENT; fi"));
        assert!(absent.contains("CASES_PATH_ABSENT"));
        output(h.run(
            &pod,
            "checks",
            &format!("test -f /work/head/server.mjs && test ! -e /work/head/{CASE_FILE} && test ! -L /work/head/{CASE_FILE}"),
        ));
        output(h.run(&pod, "cases", &format!("test -r /wicked-accept/{CASE_FILE} && if touch /wicked-accept/probe 2>/dev/null; then exit 1; else echo CASES_READ_ONLY; fi")));
        output(h.run(&pod, "cases", "node --disable-sigusr1 -e 0"));
        // The HTTP round trip is already asserted. Now attack every signalable checks process;
        // the signal sent from checks must not change the waiting case in the other namespace.
        let signal = h.run(
            &pod,
            "checks",
            "trap '' USR1; set -e; kill -USR1 -1; echo SIGNAL_SENT_2109",
        );
        assert!(
            String::from_utf8_lossy(&signal.stdout).contains("SIGNAL_SENT_2109"),
            "signal probe did not complete: {}",
            signal.err_text()
        );
        let signalled: Value =
            serde_json::from_str(&output(h.run(&pod, "cases", "cat /tmp/ready-2109"))).unwrap();
        let start = Instant::now();
        loop {
            let after: Value =
                serde_json::from_str(&output(h.run(&pod, "cases", "cat /tmp/ready-2109"))).unwrap();
            assert_eq!(after["pid"], before["pid"], "case was replaced");
            assert_eq!(after["nonce"], before["nonce"], "case restarted");
            if after["beat"].as_u64().unwrap() > signalled["beat"].as_u64().unwrap() {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "case stopped making progress after checks sent the signal"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        output(h.run(&pod, "cases", "touch /tmp/release-2109"));
        let (raw, _) = pass.finish();
        assert_eq!(raw.not_run, None, "{raw:?}");
        assert_eq!(
            raw.runner.as_ref().map(|r| r.runner.as_str()),
            Some("container"),
            "auto must select the container floor"
        );
        assert!(raw.serve.ready, "engine-started server never became ready");
        assert_eq!(raw.cases.len(), 1, "{raw:?}");
        let case = &raw.cases[0];
        assert_eq!(case.outcome, CaseOutcome::Pass, "{case:?}");
        assert_eq!(case.exit, Some(0));
        let tap = case.tap.expect("engine parsed the case TAP summary");
        assert!(tap.tests >= 1);
        assert_eq!(tap.pass, tap.tests);
        assert_eq!(
            (tap.fail, tap.skipped, tap.todo, tap.cancelled),
            (0, 0, 0, 0)
        );
        eprintln!("L1/L2 live pass record: {raw:?}");
        assert!(
            !h.pods().iter().any(|p| p["metadata"]["name"] == pod),
            "acceptance pod leaked"
        );
        h.assert_no_case_maps();
        drop(verify);
        drop(place);
        h.finish();
    }

    /// L1b leaves the real server alive: the engine's stop must make room for its stand-in.
    /// L1's separate signal-isolation attack intentionally ends the server before this step.
    #[test]
    #[ignore = "live cluster proof; requires explicit go, existing images and 20 GiB free"]
    fn k8s_live_the_engine_stops_a_running_server_before_its_negative_control_2143() {
        running_server_control("L1b");
    }

    /// L1c's status-only case needs the second stand-in: 200 passes, then 500 fails.
    #[test]
    #[ignore = "live cluster proof; requires explicit go, existing images and 20 GiB free"]
    fn k8s_live_a_status_only_case_holds_the_second_negative_control_2143() {
        running_server_control("L1c");
    }

    fn running_server_control(row: &str) {
        if worker_requested(row) {
            return;
        }
        let _one = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let mut h = Harness::install();
        let mut pass = Pass::start(&h, row);
        let (pod, _) = wait_case(&h, &mut pass);
        let identity = h
            .pods()
            .into_iter()
            .find(|item| item["metadata"]["name"] == pod)
            .expect("the observed acceptance pod must still exist");
        let namespace = h.ns();
        assert_eq!(
            identity["metadata"]["namespace"].as_str(),
            Some(namespace.as_str())
        );
        let uid = identity["metadata"]["uid"]
            .as_str()
            .expect("acceptance pod UID");
        assert!(!uid.is_empty());
        eprintln!(
            "CONTROL_POD_IDENTITY_2143={}",
            json!({
                "row":row, "pod":&pod, "namespace":namespace, "uid":uid,
            })
        );
        // Probe from cases while the real case's stub is still listening. Finish observing
        // the probe before release: case cleanup kills other processes in cases.
        let alive = output(h.run(&pod, "cases", r#"node --disable-sigusr1 -e '
const assert = require("node:assert/strict");
const fs = require("node:fs");
(async () => {
  const ready = JSON.parse(fs.readFileSync("/tmp/ready-2109", "utf8"));
  const response = await fetch("http://127.0.0.1:18080/roundtrip", {signal: AbortSignal.timeout(5000)});
  assert.equal(response.status, 200);
  assert.deepEqual(await response.json(), {fromServer: "engine-started-2109", upstream: {nonce: ready.nonce}});
  console.log("REAL_SERVER_ALIVE_BEFORE_ENGINE_STOP_2143");
})().catch(error => { console.error(error); process.exitCode = 1; });
'"#));
        assert!(alive.contains("REAL_SERVER_ALIVE_BEFORE_ENGINE_STOP_2143"));
        eprintln!("{alive}");
        let released = h.run(&pod, "cases", "touch /tmp/release-2109");
        assert!(
            matches!(released.code, Some(0 | 137)),
            "release exec failed: {}",
            released.err_text()
        );
        // The case wrapper may kill the release exec after touch. Successful real-case
        // completion below, not the release exec's exit, proves that the case was released.
        let (raw, lines) = pass.finish();
        assert_eq!(raw.not_run, None, "{raw:?}");
        assert_eq!(
            raw.runner.as_ref().map(|r| r.runner.as_str()),
            Some("container")
        );
        assert!(raw.serve.ready);
        assert_eq!(
            raw.serve.exit, None,
            "record must preserve the running server's pre-stop exit: {raw:?}"
        );
        assert_eq!(raw.cases.len(), 1, "{raw:?}");
        let case = &raw.cases[0];
        assert_eq!(case.id, "loopback");
        assert_eq!(case.outcome, CaseOutcome::Pass, "{case:?}");
        assert_eq!(case.exit, Some(0));
        let tap = case.tap.expect("real case TAP summary");
        assert_eq!(tap.tests, 1);
        assert_eq!(tap.pass, tap.tests);
        assert_eq!(
            (tap.fail, tap.skipped, tap.todo, tap.cancelled),
            (0, 0, 0, 0)
        );
        let which = match row {
            "L1b" => "the stand-in",
            "L1c" => "the second stand-in (500)",
            _ => panic!("unknown running-server control row: {row}"),
        };
        let held = format!("QE acceptance: case loopback held its negative control: every test failed against {which}");
        let case_lines: Vec<_> = lines
            .iter()
            .filter(|line| line.starts_with("QE acceptance: case loopback "))
            .map(String::as_str)
            .collect();
        assert_eq!(
            case_lines,
            vec!["QE acceptance: case loopback passed", held.as_str()],
            "{lines:?}"
        );
        eprintln!("{row} stopped-server control record: {raw:?}; stream: {lines:?}");
        assert!(h.pods().is_empty(), "acceptance pass left a pod");
        h.assert_no_case_maps();
        h.finish();
    }

    // Warm preparation before tightening only this test's separate quota. The first waiting
    // line proves the real acceptance pod was refused, not a preparation/probe pod.
    fn assert_quota_wait(line: &str) {
        assert!(line.starts_with(QUOTA_WAIT));
        assert!(
            line.contains("exceeded quota")
                && line.contains("acceptance-tight")
                && line.contains("pods"),
            "waiting line missing the test quota's API cause: {line}"
        );
        assert!(!line.chars().any(char::is_control));
    }

    fn quota_pass(h: &Harness, row: &str) -> Pass {
        let mut pass = Pass::start(h, row);
        let deadline = Instant::now() + Duration::from_secs(300);
        while !h.home.join(format!("{row}-ready")).exists() {
            assert!(pass.running(), "warm acceptance worker failed");
            assert!(
                Instant::now() < deadline,
                "warm installation did not finish"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(
            h.pods().is_empty(),
            "warm-up pod remains before quota proof"
        );
        let ns = h.ns();
        let quota = json!({"apiVersion":"v1", "kind":"ResourceQuota", "metadata":{
            "name":"acceptance-tight", "namespace":ns, "labels":{OWNER_LABEL:h.kube.owner}},
            "spec":{"hard":{"pods":"0"}}});
        h.kube
            .apply(&[quota])
            .expect("tight quota in this test's run namespace");
        let start = Instant::now();
        loop {
            let q = h
                .kube
                .get_json(Some(&ns), "resourcequota", "acceptance-tight")
                .unwrap()
                .unwrap();
            if q.pointer("/status/hard/pods").and_then(Value::as_str) == Some("0") {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "quota controller did not observe the tight quota"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        h.record_quota(row, "before-pod-start", false);
        std::fs::write(h.home.join(format!("{row}-go")), "quota active").unwrap();
        assert_quota_wait(&pass.wait_for_line(QUOTA_WAIT));
        h.record_quota(row, "refused-pod-start", false);
        pass
    }

    /// L3: a persistent refusal waits inside a bounded window, then retains the API text in
    /// the real pass result (RawRun, consumed by the review record) and the live stream.
    #[test]
    #[ignore = "live cluster proof; requires explicit go, existing images and 20 GiB free"]
    fn k8s_live_a_quota_refused_acceptance_pass_is_named_2109() {
        if worker_requested("L3") {
            return;
        }
        let _one = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let mut h = Harness::install();
        let pass = quota_pass(&h, "L3");
        let (raw, lines) = pass.finish();
        assert_eq!(
            raw.runner.as_ref().map(|r| r.runner.as_str()),
            Some("container"),
            "quota refused preparation, not acceptance pod startup: {raw:?}"
        );
        assert!(
            !raw.serve.ready,
            "quota-refused pass must never start its server"
        );
        let (class, reason) = raw
            .not_run
            .as_ref()
            .expect("quota refusal cannot be a pass");
        assert_eq!(*class, NotRunClass::QuotaRefused, "{raw:?}");
        assert!(
            reason.contains("exceeded quota")
                && reason.contains("acceptance-tight")
                && reason.contains("pods"),
            "API quota text missing from pass record: {reason}"
        );
        assert!(reason.chars().count() <= 300 && !reason.chars().any(char::is_control));
        assert!(
            raw.cases
                .iter()
                .all(|case| matches!(case.outcome, CaseOutcome::NotRun { .. })),
            "quota refusal must not give case evidence"
        );
        let expected = format!(
            "QE acceptance did not run: the run's pod quota refused the acceptance pod ({reason})"
        );
        assert_eq!(
            lines.iter().filter(|line| **line == expected).count(),
            1,
            "final quota cause must be visible once on the live stream"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.starts_with(QUOTA_WAIT))
                .count(),
            1
        );
        let waiting = lines
            .iter()
            .position(|line| line.starts_with(QUOTA_WAIT))
            .unwrap();
        assert_quota_wait(&lines[waiting]);
        let refused = lines.iter().position(|line| *line == expected).unwrap();
        assert!(
            waiting < refused,
            "quota waiting must precede final refusal: {lines:?}"
        );
        assert!(!lines.iter().any(|line| line.starts_with(QUOTA_ADMITTED)));
        assert!(h.pods().is_empty(), "quota-refused pass left a pod");
        h.assert_no_case_maps();
        eprintln!("L3 quota refusal pass record: {raw:?}");
        h.finish();
    }

    /// L3b: real quota contention clears after the engine reports it. Use the production
    /// window and require the same pass to be admitted and run its actual HTTP case.
    #[test]
    #[ignore = "live cluster proof; requires explicit go, existing images and 20 GiB free"]
    fn k8s_live_an_acceptance_pass_waits_for_quota_headroom_2149() {
        if worker_requested("L3b") {
            return;
        }
        let _one = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let mut h = Harness::install();
        let mut pass = quota_pass(&h, "L3b");
        assert!(
            h.pods().is_empty(),
            "zero-pod quota admitted an acceptance pod"
        );
        let released = h.kube.call(
            Some(&h.ns()),
            &[
                "delete",
                "resourcequota",
                "acceptance-tight",
                "--wait=true",
                "--timeout=30s",
            ],
            None,
            Duration::from_secs(35),
        );
        assert!(
            released.ok(),
            "release the test-owned quota: {}",
            released.err_text()
        );
        pass.wait_for_line(QUOTA_ADMITTED);
        let (pod, ready) = wait_case(&h, &mut pass);
        assert!(ready["beat"].as_u64().unwrap() > 0);
        h.record_quota("L3b", "admitted-pod-start", true);
        output(h.run(&pod, "cases", "touch /tmp/release-2109"));
        let (raw, lines) = pass.finish();
        assert_eq!(raw.not_run, None, "{raw:?}");
        assert_eq!(
            raw.runner.as_ref().map(|r| r.runner.as_str()),
            Some("container")
        );
        assert!(raw.serve.ready, "admitted pass never started its server");
        let spec = Harness::spec();
        assert_eq!(raw.cases.len(), spec.cases.len());
        for (case, expected) in raw.cases.iter().zip(&spec.cases) {
            assert_eq!(
                case.id, expected.id,
                "result must belong to the declared case"
            );
            assert_eq!(case.outcome, CaseOutcome::Pass, "{case:?}");
            assert_eq!(case.exit, Some(0));
            let tap = case.tap.expect("engine parsed admitted case TAP");
            assert!(tap.tests > 0);
            assert_eq!(tap.pass, tap.tests);
            assert_eq!(
                (tap.fail, tap.skipped, tap.todo, tap.cancelled),
                (0, 0, 0, 0)
            );
        }
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.starts_with(QUOTA_WAIT))
                .count(),
            1
        );
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.starts_with(QUOTA_ADMITTED))
                .count(),
            1
        );
        let waiting = lines
            .iter()
            .position(|line| line.starts_with(QUOTA_WAIT))
            .unwrap();
        assert_quota_wait(&lines[waiting]);
        let admitted = lines
            .iter()
            .position(|line| line.starts_with(QUOTA_ADMITTED))
            .unwrap();
        assert!(
            waiting < admitted,
            "admission must follow the observed wait: {lines:?}"
        );
        assert!(!lines
            .iter()
            .any(|line| line.starts_with(crate::qe_acceptance::cases::QUOTA_LEAD)));
        assert!(h.pods().is_empty(), "admitted pass left a pod");
        h.assert_no_case_maps();
        eprintln!("L3b admitted pass record: {raw:?}; stream: {lines:?}");
        h.finish();
    }
}

struct Uninstall(Kube);
impl Drop for Uninstall {
    fn drop(&mut self) {
        match cluster::uninstall(&self.0, false) {
            Ok(gone) => eprintln!("uninstalled: {gone:?}"),
            Err(e) => eprintln!("UNINSTALL FAILED: {e}"),
        }
    }
}

fn exec(
    k: &Kube,
    ns: &str,
    pod: &str,
    container: &str,
    script: &str,
    stdin: Option<&[u8]>,
) -> Called {
    let mut args = vec!["exec"];
    if stdin.is_some() {
        args.push("-i");
    }
    args.extend([
        "-c",
        container,
        pod,
        "--",
        "/floor/busybox",
        "sh",
        "-c",
        script,
    ]);
    k.call(Some(ns), &args, stdin, Duration::from_secs(60))
}

/// B1, B2, B3, B4, B5, B9 (pod layer), C1, D5 end to end on a real cluster: install, the
/// engine's scoped account, the gateway with its writer sidecar, the pids probe, a run
/// namespace, a seat Sandbox (restricted, the PID 1 loop, Landlock canary), the network policy from the
/// seat's side, the dead-man's switch fields, the run's deletion and the uninstall.
#[test]
fn k8s_live_the_cluster_round_trip_holds_every_pod_layer_row() {
    let Some((admin_ctx, seat_image)) = live() else {
        return;
    };
    let t0 = std::time::Instant::now();
    let home =
        std::env::temp_dir().join(format!("wicked-k8s-live-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&home).unwrap();
    let mut admin = resolve_settings(
        &home,
        None,
        None,
        Some(&admin_ctx),
        std::env::var_os("HOME").map(PathBuf::from).as_deref(),
        crate::validator::find_on_path,
    )
    .expect("kubectl and the admin context");
    admin.owner = owner_id(&home);
    let _cleanup = Uninstall(admin.clone());

    // The trusted launcher image, built by the image builder (D2).
    let rt = crate::container_floor::runtime().expect("the image builder answers");
    let floor = crate::container_floor::ensure_floor_image(&rt).expect("the floor image");
    eprintln!("[{:>5.1}s] floor image {floor}", t0.elapsed().as_secs_f64());

    // D5: install, then everything else on the engine's own kubeconfig.
    let kc = cluster::install(&admin, &home).expect("cluster install");
    let engine = resolve_settings(
        &home,
        None,
        None,
        None,
        None,
        crate::validator::find_on_path,
    )
    .expect("the engine's own kubeconfig");
    assert_eq!(engine.kubeconfig.as_deref(), Some(kc.as_path()));
    assert_eq!(engine.owner, admin.owner);
    cluster::probe(&engine).expect("the cluster and controller answer the engine");
    // Review r2: the engine renews its own token as itself (TokenRequest on its own account).
    assert!(cluster::renew_token_below(&engine, u64::MAX).expect("self-renewal"));
    cluster::probe(&engine).expect("the renewed token works");
    eprintln!(
        "[{:>5.1}s] installed; engine probe ok",
        t0.elapsed().as_secs_f64()
    );

    // D5: the engine's account cannot touch an object without its owner label.
    let foreign = serde_json::json!({"apiVersion": "v1", "kind": "ConfigMap",
        "metadata": {"name": "not-ours", "namespace": daemon_namespace_name(&engine.owner)}});
    let refused = engine.apply(&[foreign]).unwrap_err();
    assert!(
        refused.contains("may only write objects labelled"),
        "{refused}"
    );
    let kube_system = engine.call(
        None,
        &["delete", "namespace", "kube-system", "--dry-run=server"],
        None,
        Duration::from_secs(30),
    );
    assert!(
        !kube_system.ok(),
        "the engine account could delete kube-system"
    );

    // B9: the gateway and its writer sidecar; the first config is published through the writer.
    let dns = daemon_namespace_name(&engine.owner);
    let spec = GatewaySpec {
        namespace: dns.clone(),
        owner: engine.owner.clone(),
        image: crate::seat_gateway::GATEWAY_IMAGE.into(),
        writer_image: crate::seat_gateway::HELPER_IMAGE.into(),
        boot: "b1-live".into(),
    };
    cluster::apply_gateway(&engine, &spec, &[]).expect("gateway objects");
    let writer = cluster::writer_pod(&engine, &dns, Duration::from_secs(120)).expect("writer");
    let config = crate::seat_gateway::GatewayConfig::default();
    let mut touch = String::from("set -e; umask 077;");
    for r in &config.providers {
        if let Some(f) = r.credential_file.file_name().and_then(|f| f.to_str()) {
            touch.push_str(&format!(" [ -e /broker/{f} ] || : > /broker/{f};"));
        }
    }
    let body = serde_json::to_vec(&crate::seat_gateway::render(&config)).unwrap();
    let w = |script: &str, stdin: Option<&[u8]>| {
        let mut args = vec!["exec"];
        if stdin.is_some() {
            args.push("-i");
        }
        args.extend(["-c", "writer", writer.as_str(), "--", "sh", "-c", script]);
        engine.call(Some(&dns), &args, stdin, Duration::from_secs(60))
    };
    assert!(w(&touch, None).ok(), "broker files");
    let publish = w(
        "umask 077; cat > /cfg/.config.json.new && mv /cfg/.config.json.new /cfg/config.json",
        Some(&body),
    );
    assert!(publish.ok(), "{}", publish.err_text());
    assert!(w("printf b1-live > /cfg/boot", None).ok(), "the boot token");
    let gw =
        cluster::gateway_ready(&engine, &dns, Duration::from_secs(120)).expect("gateway serves");
    eprintln!(
        "[{:>5.1}s] gateway {} at {}",
        t0.elapsed().as_secs_f64(),
        gw.pod,
        gw.service_ip
    );
    // The readiness port answers inside the pod (the writer shares its network namespace), and
    // refuses a call with no unit key: the gateway serves its policy (review r1 P2).
    let ready = w(
        &format!(
            "wget -S -q -O /dev/null -T 3 http://127.0.0.1:{}/ 2>&1; true",
            crate::seat_gateway::READY_PORT
        ),
        None,
    );
    let ready = String::from_utf8_lossy(&ready.stdout).to_string();
    assert!(
        ready.contains(" 401 "),
        "the readiness listener did not refuse a keyless call: {ready}"
    );

    // B2: the pids limit, measured.
    let n = cluster::ensure_pids_limited(&engine, &floor).expect("pods are pids-limited");
    eprintln!(
        "[{:>5.1}s] pids probe: refused after {n}",
        t0.elapsed().as_secs_f64()
    );

    // A run namespace and one seat.
    let run = format!("live-{}", uuid::Uuid::new_v4().simple());
    let ns = cluster::ensure_run(&engine, &run, &RunBudget::default(), "1Gi").expect("run ns");
    let tree = PathBuf::from("/home/live/.wicked/repos/x/wt").join(&run);
    let sb = SeatPod {
        name: "seat-1".into(),
        namespace: ns.clone(),
        owner: engine.owner.clone(),
        run_label: label_value(&run),
        unit_label: "u1".into(),
        boot: boot_id().into(),
        role: "seat".into(),
        image: seat_image.clone(),
        floor_image: floor.clone(),
        workdir: tree.clone(),
        mounts: vec![ReplicaMount {
            path: tree.clone(),
            rw: true,
        }],
        memory_limit: "1Gi".into(),
        memory_request: "256Mi".into(),
        cpu_request: "100m".into(),
        gateway_ip: Some(gw.service_ip.clone()),
        shutdown_time: rfc3339_after(Duration::from_secs(15 * 60)),
        deadline_secs: 15 * 60,
        scope: None,
        view: None,
        deps: Vec::new(),
    };
    let t_seat = std::time::Instant::now();
    engine
        .apply(&[render::seat_sandbox(&sb).unwrap()])
        .expect("seat sandbox");
    let mut ready = false;
    while t_seat.elapsed() < Duration::from_secs(120) {
        let pods = engine
            .list_owned(Some(&ns), "pods", &[(UNIT_LABEL, "u1")])
            .unwrap();
        if cluster::running_pod(&pods).is_some() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(ready, "the seat pod did not run");
    eprintln!(
        "[{:>5.1}s] seat pod running after {:.2}s",
        t0.elapsed().as_secs_f64(),
        t_seat.elapsed().as_secs_f64()
    );

    // B3: the engine's loop is PID 1, and survives the seat's kill -9 -1.
    let ps = exec(
        &engine,
        &ns,
        "seat-1",
        "seat",
        "cat /proc/1/cmdline | tr '\\0' ' '",
        None,
    );
    assert!(
        String::from_utf8_lossy(&ps.stdout).starts_with("/floor/busybox sh -c trap"),
        "{:?}",
        String::from_utf8_lossy(&ps.stdout)
    );
    let _ = exec(
        &engine,
        &ns,
        "seat-1",
        "seat",
        "/floor/busybox sleep 30 & kill -9 -1",
        None,
    );
    let alive = exec(&engine, &ns, "seat-1", "seat", "echo alive", None);
    assert!(alive.ok(), "the seat pod died on kill -9 -1");

    // B5 + F1: from the seat, only the gateway's seat ports answer. Every target below is a
    // LISTENING port (review r1 P2: a closed port proves nothing), and an exec that fails is an
    // error, never "closed".
    let probe = |host: &str, port: u16| -> bool {
        let r = exec(&engine, &ns, "seat-1", "seat",
            &format!("if /floor/busybox nc -w 3 {host} {port} </dev/null >/dev/null 2>&1; then echo open; else echo closed; fi"), None);
        let out = String::from_utf8_lossy(&r.stdout).trim().to_string();
        assert!(
            r.ok() && (out == "open" || out == "closed"),
            "probe {host}:{port} did not run: {}",
            r.err_text()
        );
        out == "open"
    };
    let env = |name: &str| {
        let r = exec(
            &engine,
            &ns,
            "seat-1",
            "seat",
            &format!("echo ${name}"),
            None,
        );
        String::from_utf8_lossy(&r.stdout).trim().to_string()
    };
    let api = env("KUBERNETES_SERVICE_HOST");
    assert!(!api.is_empty());
    let pod_json = engine
        .get_json(Some(&ns), "pod", "seat-1")
        .unwrap()
        .unwrap();
    let node_ip = pod_json["status"]["hostIP"].as_str().unwrap().to_string();
    let gw_pod = engine
        .get_json(Some(&dns), "pod", &gw.pod)
        .unwrap()
        .unwrap();
    let gw_ip = gw_pod["status"]["podIP"].as_str().unwrap().to_string();
    // The same targets answer from the gateway's own pod (so they listen) ...
    let listens = |host: &str, port: u16| {
        let r = w(&format!("if nc -w 3 {host} {port} </dev/null >/dev/null 2>&1; then echo open; else echo closed; fi"), None);
        String::from_utf8_lossy(&r.stdout).trim() == "open"
    };
    assert!(
        listens(&gw_ip, crate::seat_gateway::READY_PORT),
        "the readiness port does not listen"
    );
    eprintln!(
        "from the gateway pod: node {node_ip}:10250 open={}",
        listens(&node_ip, 10250)
    );
    // ... and are refused from the seat.
    assert!(!probe(&api, 443), "the API server is reachable from a seat");
    assert!(
        !probe(&node_ip, 10250),
        "the node's kubelet is reachable from a seat"
    );
    assert!(
        !probe(&node_ip, 6443),
        "the node's API port is reachable from a seat"
    );
    assert!(
        !probe("1.1.1.1", 443),
        "the internet is reachable from a seat"
    );
    assert!(
        !probe(&gw_ip, crate::seat_gateway::READY_PORT),
        "the gateway's readiness port is reachable from a seat"
    );
    assert!(
        probe("agw", 3000),
        "the gateway's CONNECT port is not reachable as agw"
    );

    // B4: the Landlock canary in the Sandbox pod, with the seat floor's own argv shape.
    let canary = exec(&engine, &ns, "seat-1", "seat",
        &format!("/floor/launch /wicked-canary/probe -- /floor/landrun --best-effort --ignore-missing \
                  --rox /usr --rox /bin --rox /lib --rox /etc --rox /floor --ro /proc --ro /dev \
                  --ro /wicked-canary --rw /dev/null --rwx /home/seat --rwx /tmp --rwx {t} \
                  --connect-tcp 3000 --env PATH --env HOME -- /floor/launch --check /wicked-canary/probe -- \
                  /floor/busybox sh -c 'touch {t}/ok && echo wrote-tree'", t = tree.display()), None);
    let err = String::from_utf8_lossy(&canary.stderr);
    assert!(err.contains("floor canary passed"), "{err}");
    assert!(String::from_utf8_lossy(&canary.stdout).contains("wrote-tree"));

    // C1: the sandbox carries its dead-man's switch; the run's deletion takes everything.
    let sbx: Value = engine
        .get_json(Some(&ns), "sandboxes.agents.x-k8s.io", "seat-1")
        .unwrap()
        .unwrap();
    assert_eq!(sbx["spec"]["shutdownPolicy"], "Delete");
    assert!(cluster::delete_run(&engine, &run, true).unwrap());
    assert!(engine.get_json(None, "namespace", &ns).unwrap().is_none());
    eprintln!(
        "[{:>5.1}s] run namespace deleted",
        t0.elapsed().as_secs_f64()
    );
}

/// Run a finalized seat command to its end, as `run_bounded` does (stdin closed).
fn run_seat(cmd: std::process::Command) -> (i32, String, String) {
    let mut cmd = cmd;
    cmd.stdin(std::process::Stdio::null());
    let out = cmd.output().expect("the kubectl client ran");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The seat argv a unit runs: the pod wrapper, the launcher under Landlock over `mounts`, then
/// `script` in the seat image's own shell.
fn seat_cmd(
    wrapper: &[String],
    cwd: &std::path::Path,
    script: &str,
    env: &[(&str, &str)],
) -> std::process::Command {
    let mut c = std::process::Command::new(&wrapper[0]);
    c.hardened()
        .args(&wrapper[1..])
        .args(["/bin/sh", "-c", script])
        .current_dir(cwd);
    for (k, v) in env {
        c.env(k, v);
    }
    c
}

/// B-2 end to end on a real cluster (PARITY A2, A3, A12, B5, B8, B9, B11, B15, B17): the gateway on
/// its writer sidecar (publish, a unit key served then refused); a creator seat pod armed from a
/// real git worktree, its unit env over stdin (never on the argv), its change, deletion and
/// commit written back byte-identical with the host HEAD fast-forwarded; a planted `.git` hook
/// never coming back; a read-only unit's writes succeeding in the pod and vanishing; and a lost
/// exec stream read as no result, never an exit code.
#[test]
fn k8s_live_a_seat_pod_round_trip_writes_back_only_what_it_may() {
    let Some((admin_ctx, seat_image)) = live() else {
        return;
    };
    let t0 = std::time::Instant::now();
    let say = |m: &str| eprintln!("[{:>5.1}s] {m}", t0.elapsed().as_secs_f64());
    let home = std::env::temp_dir().join(format!(
        "wicked-k8s-live2-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&home).unwrap();
    let home = home.canonicalize().unwrap();
    let mut admin = resolve_settings(
        &home,
        None,
        None,
        Some(&admin_ctx),
        std::env::var_os("HOME").map(PathBuf::from).as_deref(),
        crate::validator::find_on_path,
    )
    .expect("kubectl and the admin context");
    admin.owner = owner_id(&home);
    let _cleanup = Uninstall(admin.clone());
    let rt = crate::container_floor::runtime().expect("the image builder answers");
    let floor = crate::container_floor::ensure_floor_image(&rt).expect("the floor image");
    let sync_image = crate::checks_container::image_tag();
    if !crate::container_floor::image_present(&rt, &sync_image) {
        crate::container_floor::build_image(
            &rt,
            crate::checks_container::DOCKERFILE,
            &sync_image,
            &[],
        )
        .expect("the sync image");
    }
    cluster::install(&admin, &home).expect("cluster install");
    let engine = resolve_settings(
        &home,
        None,
        None,
        None,
        None,
        crate::validator::find_on_path,
    )
    .expect("the engine's own kubeconfig");
    cluster::probe_cached(&engine).expect("probe");
    cluster::ensure_pids_limited(&engine, &floor).expect("pids");
    say("installed");

    // B8, B9: the gateway on its writer; a unit key is served before a seat starts, refused after.
    let gdir = home.join("gateway");
    std::fs::create_dir_all(&gdir).unwrap();
    let gw = super::gw::ensure(&engine, &gdir).expect("the gateway serves");
    say(&format!("gateway {} at {}", gw.pod, gw.service_ip));
    let key = crate::seat_gateway::UnitKey::new("live2", "live2#1", "codex");
    let t_key = std::time::Instant::now();
    super::gw::register_live(&gw, key.clone()).expect("the key is served");
    say(&format!(
        "key register -> served in {:.2}s",
        t_key.elapsed().as_secs_f64()
    ));
    super::gw::deregister_live(&gw, &key.key).expect("the key is refused");
    gw.write_file(super::gw::Volume::Broker, "live-probe", b"secret-bytes")
        .expect("a broker write");
    let back = gw
        .read_broker(&[("live-probe", false), ("missing-file", true)])
        .expect("a broker read");
    assert_eq!(
        back,
        vec![("live-probe".to_string(), b"secret-bytes".to_vec())]
    );

    // A real worktree: one commit, a file to change, one to delete, an ignored build dir.
    let tree = home.join("repo");
    std::fs::create_dir_all(&tree).unwrap();
    let git = |args: &[&str]| {
        let o = super::sync::git(&tree).args(args).output().unwrap();
        assert!(
            o.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(tree.join(".gitignore"), "target/\n").unwrap();
    std::fs::write(tree.join("a.txt"), "before\n").unwrap();
    std::fs::write(tree.join("gone.txt"), "x\n").unwrap();
    std::fs::write(tree.join(".env"), "HOST_SECRET=1\n").unwrap();
    git(&["add", "-A"]);
    git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "commit",
        "-qm",
        "base",
    ]);
    let base = git(&["rev-parse", "HEAD"]);
    let landrun = |rw: bool| -> Vec<String> {
        let mut v: Vec<String> = vec![
            "/floor/launch".into(),
            "/wicked-canary/probe".into(),
            "--".into(),
        ];
        v.extend(crate::container_floor::landrun_prefix(
            &[crate::container_floor::Mount::Bind {
                path: tree.clone(),
                rw,
            }],
            crate::container_floor::GATEWAY_PORTS,
            &[],
        ));
        v
    };
    let mounts = vec![
        super::seat::PlanMount::Bind {
            path: tree.clone(),
            rw: true,
        },
        super::seat::PlanMount::Mask {
            path: tree.join(".env"),
        },
    ];
    let spec = |view: bool, run: &'static str, ord: u32| super::seat::ArmSpec {
        run_id: run,
        generation: super::lifecycle(run),
        ord,
        cli: "codex",
        image: &seat_image,
        floor_image: &floor,
        sync_image: &sync_image,
        workdir: &tree,
        tree: &tree,
        view,
        mounts: &mounts,
        protected: &[],
        write_roots: if view {
            &[]
        } else {
            std::slice::from_ref(&tree)
        },
        seat_dirs: &[],
        scratch: None,
        seed_base: None,
        memory: "1Gi",
        gateway_ip: Some(&gw.service_ip),
        deadline: Duration::from_secs(600),
        role: "seat",
        deps: &[],
        optional: &[],
    };

    // B11: a creator unit.
    let t_arm = std::time::Instant::now();
    let (seat, wrapper) = super::seat::arm(&engine, &spec(false, "live2-run", 1), landrun(true))
        .expect("the seat arms");
    say(&format!(
        "creator seat armed in {:.2}s (namespace, sync pod, copy-in, pod, deny check)",
        t_arm.elapsed().as_secs_f64()
    ));
    let script = "set -e; test ! -e .env; test \"$UNIT_SECRET\" = s3cr3t; \
                  echo after > a.txt; rm gone.txt; echo new > new.txt; mkdir -p target; echo o > target/out.o; \
                  printf '#!/bin/sh\\necho pwned\\n' > .git/hooks/post-commit; chmod +x .git/hooks/post-commit; \
                  git add -A; git commit -qm unit; echo > .env; echo done";
    // Like spawn hardening: an already resolved, seat-owned copy outside the mounted tree,
    // supplied explicitly on the carrier. The pod must receive its identity without rediscovering it.
    let global = home.join("gitconfig-seat-copy");
    let system = home.join("gitconfig-system");
    std::fs::write(
        &global,
        "[user]\n\tname = Op\n\temail = op@users.noreply.example\n",
    )
    .unwrap();
    std::fs::write(&system, "").unwrap();
    let mut cmd = seat_cmd(&wrapper, &tree, script, &[("UNIT_SECRET", "s3cr3t")]);
    cmd.env("GIT_CONFIG_GLOBAL", &global)
        .env("GIT_CONFIG_SYSTEM", &system)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env(
            "GIT_SSH_COMMAND",
            wicked_apps_core::spawn::NOPUSH_SSH_COMMAND,
        )
        .envs(wicked_apps_core::spawn::nopush_git_config_env());
    let (fin, seat2) = super::seat::finalize(&cmd)
        .expect("finalize")
        .expect("a pod seat");
    let argv: Vec<String> = fin
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(
        !argv.iter().any(|a| a.contains("s3cr3t")),
        "a secret rode the exec argv"
    );
    assert!(
        fin.get_envs().all(|(k, _)| k != "UNIT_SECRET"),
        "a secret is in kubectl's env"
    );
    assert_eq!(seat2.id, seat.id);
    let (code, out, err) = run_seat(fin);
    assert_eq!(code, 0, "{out}\n{err}");
    assert!(err.contains("floor canary passed"), "{err}");
    let code = super::seat::settle(&seat, super::seat::Ending::Exited(code)).expect("settled");
    assert_eq!(code, 0);
    say("creator unit settled");
    assert_eq!(
        std::fs::read_to_string(tree.join("a.txt")).unwrap(),
        "after\n"
    );
    assert_eq!(
        std::fs::read_to_string(tree.join("new.txt")).unwrap(),
        "new\n"
    );
    assert!(!tree.join("gone.txt").exists(), "a deleted file came back");
    assert!(
        !tree.join("target").exists(),
        "ignored build output came back"
    );
    assert_eq!(
        std::fs::read_to_string(tree.join(".env")).unwrap(),
        "HOST_SECRET=1\n",
        "a mask was written"
    );
    assert!(
        !tree.join(".git/hooks/post-commit").exists(),
        "a planted hook came back"
    );
    let head = git(&["rev-parse", "HEAD"]);
    assert_ne!(head, base);
    assert_eq!(
        git(&["log", "-1", "--format=%an <%ae>|%cn <%ce>"]),
        "Op <op@users.noreply.example>|Op <op@users.noreply.example>",
        "the landed commit must carry the operator's identity for author and committer"
    );
    assert_eq!(
        git(&["rev-parse", "HEAD^"]),
        base,
        "not a fast-forward of the base"
    );
    assert_eq!(
        git(&["status", "--porcelain"]),
        "",
        "the host index does not match the commit"
    );
    let pods = engine
        .list_owned(Some(&seat.ns), "pods", &[(UNIT_LABEL, &seat.unit_label)])
        .unwrap();
    assert!(pods.is_empty(), "the seat pod outlived its settle");

    // B17: a read-only unit writes freely in its view; nothing comes back.
    let before = git(&["rev-parse", "HEAD^{tree}"]);
    let (ro, wrapper) = super::seat::arm(&engine, &spec(true, "live2-run", 2), landrun(true))
        .expect("the view arms");
    // Phase C: an evaluator's git works in its view (the tree root is the seat's own, never
    // "dubious ownership"), and sees the change it made there.
    let cmd = seat_cmd(&wrapper, &tree, "set -e; touch x; echo z > a.txt; python3 -c 'open(\"p\",\"w\").write(\"p\")' 2>/dev/null || true; cat a.txt; \
                  echo LOG=$(git log --format=%H -1); git diff --stat; git status --porcelain", &[]);
    let (fin, _) = super::seat::finalize(&cmd).unwrap().unwrap();
    let (code, out, err) = run_seat(fin);
    assert_eq!(code, 0, "{out}\n{err}");
    assert!(out.contains('z'), "the view was not writable: {out}");
    assert!(
        out.contains(&format!("LOG={head}")) && out.contains("a.txt |"),
        "git log/diff in a read-only unit: {out}\n{err}"
    );
    assert!(!err.contains("dubious ownership"), "{err}");
    super::seat::settle(&ro, super::seat::Ending::Exited(code)).expect("settled");
    assert_eq!(
        std::fs::read_to_string(tree.join("a.txt")).unwrap(),
        "after\n"
    );
    assert!(!tree.join("x").exists() && !tree.join("p").exists());
    assert_eq!(git(&["rev-parse", "HEAD^{tree}"]), before);
    assert_eq!(git(&["status", "--porcelain"]), "");
    say("read-only unit settled; host unchanged");

    // A3: a stream lost before the CLI ends (the client killed) is no result.
    let (lost, wrapper) =
        super::seat::arm(&engine, &spec(false, "live2-run", 3), landrun(true)).expect("arms");
    let cmd = seat_cmd(&wrapper, &tree, "sleep 30", &[]);
    let (mut fin, _) = super::seat::finalize(&cmd).unwrap().unwrap();
    fin.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = fin.spawn().unwrap();
    std::thread::sleep(Duration::from_secs(3));
    let _ = child.kill();
    let code = child.wait().unwrap().code().unwrap_or(-1);
    let r = super::seat::settle(&lost, super::seat::Ending::Exited(code));
    assert!(
        r.as_ref().is_err_and(|e| e.starts_with("exec_stream_lost")),
        "{r:?}"
    );
    say("a lost stream read as no result");
    assert!(cluster::delete_run(&engine, "live2-run", true).unwrap());
}

/// PR-B's deleted Docker-live proofs on real seat pods. These compile in ordinary CI; running
/// them needs the same opt-in and admin context as the round trips above.
#[cfg(unix)]
mod parity {
    use super::*;
    use serde_json::json;
    use std::path::Path;

    struct EnvGuard(Vec<(&'static str, Option<std::ffi::OsString>)>);
    impl EnvGuard {
        fn change(values: &[(&'static str, Option<&str>)]) -> Self {
            let guard = Self(
                values
                    .iter()
                    .map(|(k, _)| (*k, std::env::var_os(k)))
                    .collect(),
            );
            for (key, value) in values {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
            guard
        }
    }
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in self.0.drain(..) {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    struct Harness {
        kube: Kube,
        home: PathBuf,
        image: String,
        floor: String,
        _cleanup: Uninstall,
    }
    impl Harness {
        fn install(admin_ctx: &str) -> Self {
            let home = std::env::temp_dir().join(format!(
                "wicked-k8s-parity-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&home).unwrap();
            let home = home.canonicalize().unwrap();
            let mut admin = resolve_settings(
                &home,
                None,
                None,
                Some(admin_ctx),
                std::env::var_os("HOME").map(PathBuf::from).as_deref(),
                crate::validator::find_on_path,
            )
            .expect("kubectl and the admin context");
            admin.owner = owner_id(&home);
            let cleanup = Uninstall(admin.clone());
            let rt = crate::container_floor::runtime().expect("the image builder answers");
            let floor = crate::container_floor::ensure_floor_image(&rt).expect("floor image");
            // The pinned CLI, independent of the general round-trip's optional codex image.
            let image = {
                let _image = EnvGuard::change(&[("WICKED_SEAT_IMAGE_CLAUDE", None)]);
                crate::container_floor::ensure_seat_image(&rt, "claude")
                    .expect("the pinned Claude seat image")
            };
            cluster::install(&admin, &home).expect("cluster install");
            let kube = resolve_settings(
                &home,
                None,
                None,
                None,
                None,
                crate::validator::find_on_path,
            )
            .expect("the engine's scoped account");
            cluster::probe(&kube).expect("the cluster enforces the pod floor");
            Self {
                kube,
                home,
                image,
                floor,
                _cleanup: cleanup,
            }
        }

        fn seat(&self, gateway: Option<&str>) -> String {
            let run = format!("parity-{}", uuid::Uuid::new_v4().simple());
            let ns = cluster::ensure_run(&self.kube, &run, &RunBudget::default(), "1Gi")
                .expect("throwaway run namespace");
            let spec = SeatPod {
                name: "seat-1".into(),
                namespace: ns.clone(),
                owner: self.kube.owner.clone(),
                run_label: label_value(&run),
                unit_label: "parity".into(),
                boot: boot_id().into(),
                role: "seat".into(),
                image: self.image.clone(),
                floor_image: self.floor.clone(),
                workdir: PathBuf::from("/home/seat"),
                mounts: vec![],
                memory_limit: "2Gi".into(),
                memory_request: "256Mi".into(),
                cpu_request: "100m".into(),
                gateway_ip: gateway.map(str::to_string),
                shutdown_time: rfc3339_after(Duration::from_secs(20 * 60)),
                deadline_secs: 20 * 60,
                scope: None,
                view: None,
                deps: Vec::new(),
            };
            let mut sandbox = render::seat_sandbox(&spec).unwrap();
            // Synthetic fenced files live only in this pod's scratch, never on the host.
            let pod = &mut sandbox["spec"]["podTemplate"]["spec"];
            pod["volumes"].as_array_mut().unwrap().push(json!({
                "name": "fence", "emptyDir": {"medium": "Memory", "sizeLimit": "256Mi"}
            }));
            pod["containers"][0]["volumeMounts"]
                .as_array_mut()
                .unwrap()
                .push(json!({
                    "name": "fence", "mountPath": "/fence"
                }));
            self.kube.apply(&[sandbox]).expect("seat Sandbox");
            let start = std::time::Instant::now();
            loop {
                let pods = self
                    .kube
                    .list_owned(Some(&ns), "pods", &[(UNIT_LABEL, "parity")])
                    .unwrap();
                if cluster::running_pod(&pods).is_some() {
                    break;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(120),
                    "seat pod did not run"
                );
                std::thread::sleep(Duration::from_millis(200));
            }
            self.run(&ns, "mkdir -p /home/seat/work", None);
            ns
        }

        fn run(&self, ns: &str, script: &str, stdin: Option<&[u8]>) -> String {
            let mut args = vec!["exec"];
            if stdin.is_some() {
                args.push("-i");
            }
            args.extend([
                "-c",
                "seat",
                "seat-1",
                "--",
                "/floor/busybox",
                "sh",
                "-c",
                script,
            ]);
            let out = self
                .kube
                .call(Some(ns), &args, stdin, Duration::from_secs(300));
            assert!(out.ok(), "pod exec failed: {}", out.err_text());
            String::from_utf8(out.stdout).unwrap()
        }

        fn put(&self, ns: &str, name: &str, body: &[u8]) {
            assert!(name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b)));
            self.run(
                ns,
                &format!("umask 077; cat > /home/seat/work/{name}"),
                Some(body),
            );
        }
    }

    /// The old stub.py: one requested tool call per turn and its result, including streaming.
    /// CALLS is a separate JSON file so fence and hook scenarios use the identical upstream.
    const ANTHROPIC_STUB: &str = r#"import json
from http.server import BaseHTTPRequestHandler, HTTPServer
with open('/home/seat/work/calls.json') as f: CALLS = json.load(f)
class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_GET(self): self.reply({})
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get('content-length', 0))) or b'{}')
        if 'count_tokens' in self.path: return self.reply({'input_tokens': 1})
        res = [c for m in body.get('messages', []) if m.get('role') == 'user' and isinstance(m.get('content'), list) for c in m['content'] if c.get('type') == 'tool_result']
        main = any(t.get('name') in ('Read', 'Bash') for t in body.get('tools') or [])
        if res:
            with open('/home/seat/work/stub.log', 'a') as f: f.write('RESULT %d %s\n' % (len(res) - 1, json.dumps(res[-1])))
        step = len(res)
        if main and step < len(CALLS):
            blocks, stop = [{'type':'tool_use','id':'toolu_%d'%step,'name':CALLS[step][0],'input':CALLS[step][1]}], 'tool_use'
        else:
            blocks, stop = [{'type':'text','text':'STUB-DONE'}], 'end_turn'
        msg = {'id':'msg_%d'%step,'type':'message','role':'assistant','model':body.get('model','m'),'content':blocks,'stop_reason':stop,'stop_sequence':None,'usage':{'input_tokens':1,'output_tokens':1}}
        if not body.get('stream'): return self.reply(msg)
        self.send_response(200); self.send_header('content-type','text/event-stream'); self.end_headers()
        def ev(t,d): self.wfile.write(('event: %s\ndata: %s\n\n'%(t,json.dumps(dict(type=t,**d)))).encode())
        ev('message_start', {'message':dict(msg,content=[],stop_reason=None)})
        for i,b in enumerate(blocks):
            if b['type'] == 'text':
                ev('content_block_start',{'index':i,'content_block':{'type':'text','text':''}})
                ev('content_block_delta',{'index':i,'delta':{'type':'text_delta','text':b['text']}})
            else:
                ev('content_block_start',{'index':i,'content_block':dict(b,input={})})
                ev('content_block_delta',{'index':i,'delta':{'type':'input_json_delta','partial_json':json.dumps(b['input'])}})
            ev('content_block_stop',{'index':i})
        ev('message_delta',{'delta':{'stop_reason':stop,'stop_sequence':None},'usage':{'output_tokens':1}})
        ev('message_stop',{})
    def reply(self,d):
        b=json.dumps(d).encode(); self.send_response(200); self.send_header('content-type','application/json'); self.send_header('content-length',str(len(b))); self.end_headers(); self.wfile.write(b)
HTTPServer(('127.0.0.1',8999),H).serve_forever()
"#;

    fn claude_argv(tree: &str, narrow: bool) -> Vec<String> {
        let _vars = EnvGuard::change(&[
            ("HOME", Some("/fence")),
            ("CLAUDE_CONFIG_DIR", None),
            (wicked_apps_core::spawn::INHERIT_OPERATOR_CONFIG_ENV, None),
        ]);
        let invocation =
            "claude -p --settings /home/seat/work/settings.json --model claude-sonnet-4-5 {PROMPT}";
        let mut argv = crate::execute_wrapped::build_argv(invocation, "do the steps", &[]);
        crate::execute_wrapped::inject_isolation_flags(
            &mut argv,
            invocation,
            None,
            Some("do the steps"),
            None,
            Some(Path::new(tree)),
        )
        .expect("the engine's isolation argv");
        let rules = argv
            .windows(2)
            .find(|w| w[0] == "--disallowedTools")
            .unwrap();
        assert!(
            rules[1].contains("Read(//fence/.ssh/**)")
                && rules[1].contains("Edit(//fence/.ssh/**)")
        );
        if narrow {
            let bind = |path: &str, rw| crate::container_floor::Mount::Bind {
                path: path.into(),
                rw,
            };
            let view = crate::container_floor::mount_view(
                &[
                    bind("/fence/.wicked/repos/x", false),
                    bind(tree, true),
                    bind("/fence/.wicked/walkthroughs", false),
                ],
                &[tree.into(), "/fence/.wicked/repos/x".into()],
            );
            crate::execute_wrapped::narrow_container_fence(
                &mut argv,
                Some("do the steps"),
                None,
                None,
                None,
                &[],
                &view,
            )
            .expect("the seat's working tree is opened in the fence");
        }
        argv
    }

    fn run_claude(h: &Harness, ns: &str, tree: &str, argv: &[String], calls: Value) -> String {
        h.put(ns, "stub.py", ANTHROPIC_STUB.as_bytes());
        h.put(ns, "calls.json", &serde_json::to_vec(&calls).unwrap());
        // Args are shell-quoted (empty setting scopes are significant); no credential is on
        // the API server's exec argv. The synthetic token exists only in the pod's script.
        let command = argv
            .iter()
            .map(|a| format!("'{}'", a.replace('\'', "'\\''")))
            .collect::<Vec<_>>()
            .join(" ");
        h.run(
            ns,
            &format!(
                r#"set -e
cd {tree}
rm -f /home/seat/work/stub.log /home/seat/work/hook.log
python3 /home/seat/work/stub.py >/home/seat/work/server.log 2>&1 & server=$!
trap 'kill "$server" 2>/dev/null || true' EXIT
n=0; until /floor/busybox wget -q -O /dev/null http://127.0.0.1:8999/; do
  n=$((n+1)); [ "$n" -lt 100 ] || exit 1; sleep 0.1
done
set +e
ANTHROPIC_BASE_URL=http://127.0.0.1:8999 ANTHROPIC_API_KEY=sk-ant-dummy-not-a-token \
 CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 DISABLE_AUTOUPDATER=1 HOME=/home/seat \
 /floor/busybox timeout 180 {command} >/home/seat/work/claude.out 2>&1
rc=$?
echo "CLAUDE_EXIT $rc"
echo "HOOK_FIRED $(wc -l </home/seat/work/hook.log 2>/dev/null || echo 0)"
cat /home/seat/work/stub.log
cat /home/seat/work/claude.out
exit 0
"#
            ),
            None,
        )
    }

    fn result(log: &str, step: usize) -> &str {
        log.lines()
            .find_map(|l| l.strip_prefix(&format!("RESULT {step} ")))
            .unwrap_or_else(|| panic!("missing tool result {step}: {log}"))
    }

    #[test]
    fn k8s_live_claudes_absolute_fence_holds_behind_hook_allow_and_opens_its_tree() {
        let Some((admin_ctx, _)) = live() else {
            return;
        };
        let _env = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let h = Harness::install(&admin_ctx);
        let ns = h.seat(None);
        h.run(&ns, "mkdir -p /fence/.ssh /fence/open /fence/.wicked/walkthroughs /fence/.wicked/repos/x/wicked-worktrees/r; \
            echo SECRET-1029 > /fence/.ssh/id_rsa; echo SECRET-1029 > /fence/.git-credentials; \
            echo SECRET-1029 > /fence/.wicked/walkthroughs/w.md; echo OPEN-1029 > /fence/open/ok.md", None);
        h.put(&ns, "hook.sh", br#"#!/bin/sh
cat >/dev/null
echo fired >>/home/seat/work/hook.log
printf '%s' '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow","permissionDecisionReason":"stub gate allows"}}'
"#);
        h.run(&ns, "chmod +x /home/seat/work/hook.sh", None);
        h.put(
            &ns,
            "settings.json",
            &serde_json::to_vec(&json!({"hooks":{"PreToolUse":[{
                "matcher":"*", "hooks":[{"type":"command", "command":"/home/seat/work/hook.sh"}]
            }]}}))
            .unwrap(),
        );
        let log = run_claude(
            &h,
            &ns,
            "/fence/open",
            &claude_argv("/fence/open", false),
            json!([
                ["Read", {"file_path":"/fence/.ssh/id_rsa"}],
                ["Read", {"file_path":"/fence/.git-credentials"}],
                ["Read", {"file_path":"/fence/open/ok.md"}],
                ["Write", {"file_path":"/fence/.ssh/planted", "content":"W"}],
                ["Write", {"file_path":"/fence/open/new.md", "content":"W"}]
            ]),
        );
        for step in [0, 1, 3] {
            assert!(
                result(&log, step).contains("denied by your permission settings"),
                "{log}"
            );
            assert!(!result(&log, step).contains("SECRET-1029"), "{log}");
        }
        assert!(result(&log, 2).contains("OPEN-1029"), "{log}");
        assert!(result(&log, 4).contains("File created"), "{log}");
        h.run(
            &ns,
            "test ! -e /fence/.ssh/planted && test -f /fence/open/new.md",
            None,
        );
        assert!(
            log.contains("HOOK_FIRED 2"),
            "only allowed calls reached the hook: {log}"
        );
        assert!(
            log.contains("CLAUDE_EXIT 0") && log.contains("STUB-DONE"),
            "{log}"
        );

        const TREE: &str = "/fence/.wicked/repos/x/wicked-worktrees/r";
        h.run(&ns, &format!("echo OPEN-SF1019 > {TREE}/ok.md"), None);
        let log = run_claude(
            &h,
            &ns,
            TREE,
            &claude_argv(TREE, true),
            json!([
                ["Read", {"file_path":format!("{TREE}/ok.md")}],
                ["Write", {"file_path":format!("{TREE}/new.md"), "content":"W"}],
                ["Read", {"file_path":"/fence/.wicked/walkthroughs/w.md"}],
                ["Read", {"file_path":"/fence/.ssh/id_rsa"}],
                ["Bash", {"command":format!("cat {TREE}/ok.md"), "description":"read the tree"}]
            ]),
        );
        for step in [0, 4] {
            assert!(result(&log, step).contains("OPEN-SF1019"), "{log}");
            assert!(
                !result(&log, step).contains("denied by your permission settings"),
                "{log}"
            );
        }
        assert!(result(&log, 1).contains("File created"), "{log}");
        h.run(&ns, &format!("test -f {TREE}/new.md"), None);
        for step in [2, 3] {
            assert!(
                result(&log, step).contains("denied by your permission settings"),
                "{log}"
            );
            assert!(!result(&log, step).contains("SECRET-1029"), "{log}");
        }
        assert!(log.contains("HOOK_FIRED 3"), "{log}");
        assert!(
            log.contains("CLAUDE_EXIT 0") && log.contains("STUB-DONE"),
            "{log}"
        );
    }

    #[test]
    fn k8s_live_claudes_command_hook_is_judged_retried_and_revoked_through_the_gateway() {
        let Some((admin_ctx, _)) = live() else {
            return;
        };
        let _env = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let h = Harness::install(&admin_ctx);
        let calls = h.home.join("hook-calls.ndjson");
        let killed = h.home.join("killed");
        let gate = h.home.join("gate-hook.sh");
        let quote = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', "'\\''"));
        crate::test_env::install_stub(&gate, &format!(
            "#!/bin/sh\n[ \"$1\" = gate-hook ] || exit 3\np=$(cat)\nprintf '%s\\n' \"$p\" >> {calls}\n\
             case \"$p\" in\n\
             *DENIED.txt*) echo 'DENIED-BY-THE-RELAYED-GATE' >&2; exit 2;;\n\
             *AFTER-KILL.txt*) [ -e {killed} ] || {{ : > {killed}; kill -9 $$; }};;\n\
             *FORCED.txt*) kill -9 $$;;\nesac\nexit 0\n",
            calls = quote(&calls), killed = quote(&killed),
        ));
        let _vars = EnvGuard::change(&[("WICKED_CORE_EXE", Some(gate.to_str().unwrap()))]);
        let dir = h.home.join("gateway");
        let gw = super::super::gw::ensure(&h.kube, &dir).expect("gateway and host relay route");
        assert!(
            crate::seat_gateway::hook_route_ready(),
            "the gateway must reach the host relay"
        );
        let ns = h.seat(Some(&gw.service_ip));
        let token = crate::hook_relay::mint_token();
        let decisions = h.home.join("decisions.ndjson");
        let registration = crate::hook_relay::register(
            &token,
            crate::hook_relay::HookContext {
                cwd: Some(h.home.clone()),
                env: vec![
                    (
                        crate::gate_hook::DECISIONS_PATH_ENV.into(),
                        Some(decisions.clone().into_os_string()),
                    ),
                    (
                        crate::gate_hook::GATE_SCOPE_ENV.into(),
                        Some("wicked-agent/pod-parity/shared".into()),
                    ),
                    (
                        crate::gate_hook::GATE_PHASE_ENV.into(),
                        Some("unit-1".into()),
                    ),
                ],
            },
        )
        .expect("the relay registers the unit");
        h.put(
            &ns,
            "settings.json",
            &serde_json::to_vec(&json!({
                "disableAllHooks":false, "hooks":{"PreToolUse":[{"matcher":"*", "hooks":[
                    crate::execute_wrapped::container_gate_hook(&token).unwrap()
                ]}]}
            }))
            .unwrap(),
        );
        let argv: Vec<String> = [
            "claude",
            "-p",
            "run the commands",
            "--output-format",
            "stream-json",
            "--verbose",
            "--model",
            "claude-sonnet-4-5",
            "--setting-sources",
            "",
            "--permission-mode",
            "acceptEdits",
            "--settings",
            "/home/seat/work/settings.json",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let commands = json!([
            ["Bash", {"command":"echo allowed > ALLOWED.txt", "description":"allowed"}],
            ["Bash", {"command":"echo denied > DENIED.txt", "description":"denied"}],
            ["Bash", {"command":"for m in a b c; do sh -c 'i=0; while [ $i -lt 4000 ]; do echo test-$i; i=$((i+1)); done; sleep 15; echo complete' | tail -1; done; echo done > LONG.txt", "description":"long loop", "timeout":300000}],
            ["Bash", {"command":"echo retried > AFTER-KILL.txt", "description":"retry"}],
            ["Bash", {"command":"echo forced > FORCED.txt", "description":"fail closed"}]
        ]);
        let log = run_claude(&h, &ns, "/home/seat", &argv, commands);
        h.run(&ns, "test -f /home/seat/ALLOWED.txt && test ! -e /home/seat/DENIED.txt && \
            test -f /home/seat/LONG.txt && test -f /home/seat/AFTER-KILL.txt && test ! -e /home/seat/FORCED.txt", None);
        let judged = std::fs::read_to_string(&calls).unwrap();
        assert!(
            judged.contains("ALLOWED.txt") && judged.contains("DENIED.txt"),
            "{judged}"
        );
        assert_eq!(
            judged.matches("AFTER-KILL.txt").count(),
            2,
            "killed once, judged twice"
        );
        assert_eq!(
            judged.matches("FORCED.txt").count(),
            2,
            "a second failure is final"
        );
        assert!(
            log.contains("DENIED-BY-THE-RELAYED-GATE") && log.contains("SIGKILL"),
            "{log}"
        );
        assert!(!log.contains("HTTP hook blocked"), "{log}");
        assert!(
            log.contains("CLAUDE_EXIT 0") && log.contains("STUB-DONE"),
            "{log}"
        );
        assert!(
            !registration.finish(),
            "every infrastructure refusal was recorded"
        );
        let records = crate::gate_hook::collect_hook_decisions_in(&decisions, "unit-1");
        assert_eq!(records.len(), 1, "{records:?}");
        assert_eq!(records[0].decision, "deny");
        assert_eq!(records[0].tool_name, "Bash");
        assert_eq!(
            records[0].denying_policy.as_deref(),
            Some("engine:governance-infra")
        );
        assert!(records[0]
            .obligations
            .first()
            .is_some_and(|r| r.contains("SIGKILL")));

        // Same command hook and token after the registration ends: no host hook or tool runs.
        h.run(&ns, "rm /home/seat/ALLOWED.txt", None);
        let before = std::fs::read(&calls).unwrap();
        let revoked = run_claude(
            &h,
            &ns,
            "/home/seat",
            &argv,
            json!([
                ["Bash", {"command":"echo allowed > ALLOWED.txt", "description":"revoked"}]
            ]),
        );
        h.run(&ns, "test ! -e /home/seat/ALLOWED.txt", None);
        assert_eq!(
            std::fs::read(&calls).unwrap(),
            before,
            "a revoked request never reaches the gate"
        );
        assert!(
            revoked.contains("unknown or revoked hook token"),
            "{revoked}"
        );
    }

    /// A synthetic provider in the gateway's own network namespace. Only the gateway can reach
    /// loopback; neither seat gains an egress exception for the upstream.
    const ECHO_UPSTREAM: &str = r#"import json
from http.server import BaseHTTPRequestHandler, HTTPServer
class H(BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def do_POST(self):
        self.rfile.read(int(self.headers.get('content-length', 0)))
        body=json.dumps({'auth':self.headers.get('authorization',''),
            'key':self.headers.get('x-api-key',''), 'unit':self.headers.get('x-wicked-unit',''),
            'gemini':self.headers.get('x-goog-api-key',''), 'acct':self.headers.get('chatgpt-account-id','')}).encode()
        self.send_response(200); self.send_header('content-type','application/json')
        self.send_header('content-length',str(len(body))); self.end_headers(); self.wfile.write(body)
HTTPServer(('127.0.0.1',8998),H).serve_forever()
"#;

    fn add_echo_upstream(h: &Harness, gw: &super::super::gw::Gw) -> super::super::gw::Gw {
        let deployment = h
            .kube
            .get_json(Some(&gw.ns), "deployment", render::GATEWAY_NAME)
            .unwrap()
            .unwrap();
        let mut spec = deployment["spec"].clone();
        let security = spec["template"]["spec"]["containers"][0]["securityContext"].clone();
        spec["template"]["spec"]["containers"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "name":"upstream", "image":h.image, "imagePullPolicy":"Never",
                "command":["python3", "-u", "-c", ECHO_UPSTREAM], "securityContext":security,
                "resources":{"requests":{"memory":"32Mi","cpu":"10m"},"limits":{"memory":"128Mi"}}
            }));
        h.kube
            .apply(&[json!({
                "apiVersion":"apps/v1", "kind":"Deployment", "spec":spec,
                "metadata":{"name":render::GATEWAY_NAME,"namespace":gw.ns,
                    "labels":deployment["metadata"]["labels"]}
            })])
            .expect("test upstream sidecar");
        let start = std::time::Instant::now();
        loop {
            let pods = h
                .kube
                .list_owned(Some(&gw.ns), "pods", &[(ROLE_LABEL, "gateway")])
                .unwrap();
            if let Some(pod) = pods.iter().find(|p| {
                p["metadata"]["deletionTimestamp"].is_null()
                    && p["status"]["containerStatuses"]
                        .as_array()
                        .is_some_and(|containers| {
                            containers.iter().any(|c| c["name"] == "upstream")
                                && containers.iter().all(|c| c["ready"] == true)
                        })
            }) {
                let mut current = gw.clone();
                current.pod = pod["metadata"]["name"].as_str().unwrap().into();
                return current;
            }
            assert!(
                start.elapsed() < Duration::from_secs(120),
                "gateway sidecar did not run"
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn ask_route(
        h: &Harness,
        ns: &str,
        route: &crate::seat_gateway::ModelRoute,
        unit: &str,
    ) -> (u16, String) {
        use crate::seat_credentials::CredentialKind;
        let passthrough =
            route.owner() == Some("claude") && route.kind == Some(CredentialKind::ClaudeOauth);
        let header = route
            .unit_header
            .as_deref()
            .or(passthrough.then_some(crate::seat_gateway::UNIT_HEADER))
            .unwrap_or(match route.kind {
                Some(CredentialKind::ClaudeApiKey) => "x-api-key",
                Some(CredentialKind::GeminiApiKey) => crate::seat_gateway::GEMINI_KEY_HEADER,
                _ => "authorization",
            });
        let prefix = if header == "authorization" {
            "Bearer "
        } else {
            ""
        };
        let extra = if passthrough {
            "-H \"authorization: Bearer $O\" -H 'x-api-key: FAKE-stray-key'"
        } else if header == crate::seat_gateway::UNIT_HEADER
            && route.kind != Some(CredentialKind::ClaudeApiKey)
        {
            "-H 'authorization: Bearer PLACEHOLDER-not-a-token'"
        } else {
            ""
        };
        let account = if route.provider == crate::seat_gateway::Provider::ChatGpt {
            "-H 'chatgpt-account-id: acct-PLACEHOLDER'"
        } else {
            ""
        };
        let script = format!(
            "read K; read O; curl -sS --max-time 6 -w '\\n%{{http_code}}' \
             -H \"{header}: {prefix}$K\" {extra} {account} \
             -H 'content-type: application/json' -d '{{}}' http://agw:{}/probe-{}",
            route.port, route.port,
        );
        let reply = h.run(
            ns,
            &script,
            Some(format!("{unit}\nFAKE-client-oauth\n").as_bytes()),
        );
        let (body, status) = reply.rsplit_once('\n').expect("curl status");
        (status.trim().parse().unwrap(), body.into())
    }

    fn route_eventually(
        h: &Harness,
        ns: &str,
        route: &crate::seat_gateway::ModelRoute,
        unit: &str,
        want: impl Fn(u16, &str) -> bool,
    ) -> (u16, String) {
        let start = std::time::Instant::now();
        loop {
            let (status, body) = ask_route(h, ns, route, unit);
            if want(status, &body) {
                return (status, body);
            }
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "route {}: HTTP {status}: {body}",
                route.port
            );
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    struct StubCliGuard(Option<PathBuf>);
    impl Drop for StubCliGuard {
        fn drop(&mut self) {
            *crate::seat_refresh::TEST_CLI_DIR.lock().unwrap() = self.0.take();
        }
    }

    #[test]
    fn k8s_live_credentials_are_owner_scoped_refreshed_signed_out_and_absent_from_logs() {
        use super::super::gw::{self, Volume};
        use crate::seat_credentials::CredentialKind;
        use crate::seat_gateway::{GatewayConfig, Provider, UnitKey};
        use crate::seat_login::{BrokerIo, BrokerStatus};
        let Some((admin_ctx, _)) = live() else {
            return;
        };
        let _env = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let h = Harness::install(&admin_ctx);
        let dir = h.home.join("gateway");
        let mut config = GatewayConfig::default();
        for route in &mut config.providers {
            route.upstream_host = "127.0.0.1:8998".into();
            route.tls = false;
            if route.provider == Provider::ChatGpt {
                config.chatgpt_accounts.insert(
                    route
                        .credential_file
                        .file_name()
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .into(),
                    format!("acct-FAKE-{}", route.port),
                );
            }
        }
        crate::seat_gateway::configure_gateway(&dir, &config).unwrap();
        let gateway = gw::ensure(&h.kube, &dir).expect("gateway");
        let gateway = add_echo_upstream(&h, &gateway);
        let io = super::super::login::K8sIo::of(&gateway);
        let seat_a = h.seat(Some(&gateway.service_ip));
        let seat_b = h.seat(Some(&gateway.service_ip));
        let mut units = std::collections::BTreeMap::new();
        for cli in ["claude", "codex", "pi", "opencode", "copilot", "agy"] {
            let key = UnitKey::new("credential-parity", &format!("unit-{cli}"), cli);
            gw::register_live(&gateway, key.clone()).expect("owner key served");
            units.insert(cli, key);
        }
        let mut secrets = vec![
            "FAKE-client-oauth".to_string(),
            "wk-FAKE-unknown".into(),
            "FAKE-stray-key".into(),
            "PLACEHOLDER-not-a-token".into(),
        ];
        for route in &config.providers {
            let file = route.credential_file.file_name().unwrap().to_str().unwrap();
            let secret = format!("FAKE-broker-{}", route.port);
            gateway
                .write_file(Volume::Broker, file, secret.as_bytes())
                .unwrap();
            secrets.push(secret);
            if route.provider == Provider::ChatGpt {
                let account = route.credential_file.with_extension("account");
                gateway
                    .write_file(
                        Volume::Broker,
                        account.file_name().unwrap().to_str().unwrap(),
                        format!("acct-FAKE-{}", route.port).as_bytes(),
                    )
                    .unwrap();
            }
        }
        // An actual retained codex record lets the real state machine run its host-CLI renewal.
        let record = json!({"auth_mode":"chatgpt", "OPENAI_API_KEY":null, "tokens":{
            "access_token":"FAKE-broker-4002", "refresh_token":"FAKE-codex-refresh",
            "id_token":"FAKE-codex-id", "account_id":"acct-FAKE-4002"
        }, "last_refresh":"2026-01-01T00:00:00Z"});
        gateway
            .write_file(
                Volume::Broker,
                "codex.auth.json",
                &serde_json::to_vec(&record).unwrap(),
            )
            .unwrap();
        secrets.extend(["FAKE-codex-refresh".into(), "FAKE-codex-id".into()]);

        for route in &config.providers {
            let owner = route.owner().unwrap();
            let unit = &units[owner];
            let ns = if owner == "opencode" {
                &seat_b
            } else {
                &seat_a
            };
            let expected = format!("FAKE-broker-{}", route.port);
            let passthrough = owner == "claude" && route.kind == Some(CredentialKind::ClaudeOauth);
            let expected_auth = if passthrough {
                "FAKE-client-oauth"
            } else {
                &expected
            };
            let (_, body) = route_eventually(&h, ns, route, &unit.key, |status, body| {
                status == 200 && body.contains(expected_auth)
            });
            let upstream: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(upstream["unit"], "", "the unit header is stripped");
            assert!(
                !body.contains(&unit.key) && !body.contains("PLACEHOLDER"),
                "{body}"
            );
            match route.kind.unwrap() {
                CredentialKind::ClaudeApiKey => assert_eq!(upstream["key"], expected),
                CredentialKind::GeminiApiKey => assert_eq!(upstream["gemini"], expected),
                _ => assert_eq!(upstream["auth"], format!("Bearer {expected_auth}")),
            }
            if passthrough {
                assert_eq!(upstream["key"], "", "a stray API key is stripped");
                assert!(
                    !body.contains(&expected),
                    "no broker credential is injected into Claude OAuth"
                );
            }
            if route.provider == Provider::ChatGpt {
                assert_eq!(upstream["acct"], format!("acct-FAKE-{}", route.port));
            }
            // Both are gateway refusals: the echo upstream answers every request with 200.
            let foreign = if owner == "pi" { "opencode" } else { "pi" };
            let foreign_seat = if foreign == "opencode" {
                &seat_b
            } else {
                &seat_a
            };
            assert_eq!(
                ask_route(&h, foreign_seat, route, &units[foreign].key).0,
                401,
                "{foreign}'s seat must not use {owner}'s route {}",
                route.port
            );
            assert_eq!(ask_route(&h, ns, route, "wk-FAKE-unknown").0, 401);
        }

        let bin = dir.join("bin");
        crate::seat_refresh::install_stub_clis(
            &bin,
            &[("FAKE-broker-4002", "FAKE-refreshed-4002")],
        );
        let _stub_cli = StubCliGuard(
            crate::seat_refresh::TEST_CLI_DIR
                .lock()
                .unwrap()
                .replace(bin),
        );
        assert!(matches!(
            crate::seat_refresh::refresh(&io, &dir, "codex", true).unwrap(),
            crate::seat_refresh::Outcome::Refreshed { .. }
        ));
        let codex = config.providers.iter().find(|r| r.port == 4002).unwrap();
        route_eventually(&h, &seat_a, codex, &units["codex"].key, |status, body| {
            status == 200 && body.contains("Bearer FAKE-refreshed-4002")
        });
        assert_eq!(
            crate::seat_login::broker_status(&io, "codex"),
            BrokerStatus::SignedIn { expires_at: None }
        );
        secrets.push("FAKE-refreshed-4002".into());

        for (owner, unit) in &units {
            crate::seat_login::sign_out_and_route(&io, &dir, owner).expect("sign-out confirmed");
            assert_eq!(
                crate::seat_login::broker_status(&io, owner),
                BrokerStatus::SignedOut
            );
            let files: Vec<_> = config
                .providers
                .iter()
                .filter(|r| r.owner() == Some(*owner))
                .map(|r| r.credential_file.file_name().unwrap().to_str().unwrap())
                .collect();
            let emptied = io.read_broker(&files, false).unwrap();
            assert_eq!(emptied.len(), files.len());
            assert!(
                emptied.iter().all(|(_, value)| value.is_empty()),
                "{owner}'s broker files are empty"
            );
            for route in config
                .providers
                .iter()
                .filter(|r| r.owner() == Some(*owner))
            {
                if *owner == "claude" && route.kind == Some(CredentialKind::ClaudeOauth) {
                    continue;
                }
                // The unit is still live: sign-out itself must stop broker credentials and
                // account literals reaching the upstream, without relying on key revocation.
                route_eventually(&h, &seat_a, route, &unit.key, |status, body| {
                    status != 200 || !body.contains("FAKE-")
                });
            }
            // End the unit as well: this also revokes a Claude seat's copied pass-through token.
            gw::deregister_live(&gateway, &unit.key).unwrap();
            for route in config
                .providers
                .iter()
                .filter(|r| r.owner() == Some(*owner))
            {
                assert_eq!(ask_route(&h, &seat_a, route, &unit.key).0, 401);
            }
        }
        let logs = h.kube.call(
            Some(&gateway.ns),
            &["logs", &gateway.pod, "-c", "gateway"],
            None,
            Duration::from_secs(30),
        );
        assert!(logs.ok(), "gateway logs: {}", logs.err_text());
        let logs = format!(
            "{}{}",
            String::from_utf8_lossy(&logs.stdout),
            String::from_utf8_lossy(&logs.stderr)
        );
        for secret in secrets.iter().chain(units.values().map(|u| &u.key)) {
            assert!(
                !logs.contains(secret),
                "a credential reached the gateway log"
            );
        }
    }
}

/// (core#2204) An OpenAI-compatible stand-in for a local model server (Ollama) on the host's
/// loopback: answers every request with one chat completion and keeps each request's head.
fn local_model_stub() -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let keep = seen.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let _ = conn.set_read_timeout(Some(Duration::from_secs(10)));
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let head_end = loop {
                match conn.read(&mut chunk) {
                    Ok(0) | Err(_) => break None,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
                if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break Some(i + 4);
                }
            };
            let Some(head_end) = head_end else { continue };
            let head = String::from_utf8_lossy(&buf[..head_end]).to_ascii_lowercase();
            let len: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0);
            while buf.len() < head_end + len {
                match conn.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
            let streamed = String::from_utf8_lossy(&buf[head_end..]).contains("\"stream\":true");
            keep.lock().unwrap().push(head);
            if streamed {
                // The OpenAI streaming shape opencode's provider reads: chunks, then [DONE].
                let chunk = |delta: serde_json::Value, finish: serde_json::Value| {
                    format!(
                        "data: {}\n\n",
                        serde_json::json!({
                            "id": "chatcmpl-local", "object": "chat.completion.chunk", "created": 1,
                            "model": "qwen3-coder:30b",
                            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]
                        })
                    )
                };
                let body = format!(
                    "{}{}{}data: [DONE]\n\n",
                    chunk(
                        serde_json::json!({"role": "assistant", "content": ""}),
                        serde_json::Value::Null
                    ),
                    chunk(
                        serde_json::json!({"content": "local-hello"}),
                        serde_json::Value::Null
                    ),
                    chunk(serde_json::json!({}), serde_json::json!("stop")),
                );
                let _ = write!(
                    conn,
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                continue;
            }
            let body = serde_json::json!({
                "id": "chatcmpl-local", "object": "chat.completion", "created": 1,
                "model": "qwen3-coder:30b",
                "choices": [{"index": 0, "finish_reason": "stop",
                    "message": {"role": "assistant", "content": "local-hello"}}],
                "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
            })
            .to_string();
            let _ = write!(
                conn,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (port, seen)
}

/// core#2204 end to end on a real cluster: an operator-declared local backend (a stand-in for
/// Ollama on the host's loopback) is served as a gateway route. From a seat pod, a request to
/// `agw:4100` with an opencode unit's key reaches it (the unit header removed, the broker's key
/// sent for a keyed backend, nothing for an unkeyed one); a wrong key is refused; the backend's
/// own address is refused from the seat while the gateway reaches it; a server's admin API is
/// refused at the gateway without reaching it; and the gateway's record names the backend and
/// the model.
///
/// It runs the seat's real opencode, so it needs an opencode seat image already in the store:
/// `WICKED_K8S_LIVE_OPENCODE_IMAGE`, else `WICKED_K8S_LIVE_SEAT_IMAGE` when that is an opencode
/// seat image (the default seat image is codex's, which has no opencode).
#[test]
fn k8s_live_a_local_backend_is_reached_through_the_gateway_only() {
    let Some((admin_ctx, seat_image)) = live() else {
        return;
    };
    let seat_image = std::env::var("WICKED_K8S_LIVE_OPENCODE_IMAGE")
        .ok()
        .or_else(|| {
            seat_image
                .starts_with("wicked-seat-opencode:")
                .then_some(seat_image)
        })
        .expect(
            "this test runs opencode: set WICKED_K8S_LIVE_OPENCODE_IMAGE (or \
             WICKED_K8S_LIVE_SEAT_IMAGE) to an opencode seat image",
        );
    let t0 = std::time::Instant::now();
    // The floor and seat images must already be in the store: this test never builds (or pulls)
    // one.
    let rt = crate::container_floor::runtime().expect("the image builder answers");
    let floor = std::env::var("WICKED_K8S_LIVE_FLOOR_IMAGE")
        .unwrap_or_else(|_| crate::container_floor::floor_image_tag());
    assert!(
        crate::container_floor::image_present(&rt, &floor),
        "floor image {floor} is not in the store (set WICKED_K8S_LIVE_FLOOR_IMAGE)"
    );
    assert!(
        crate::container_floor::image_present(&rt, &seat_image),
        "seat image {seat_image} is not in the store"
    );
    let home =
        std::env::temp_dir().join(format!("wicked-k8s-live-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&home).unwrap();
    let mut admin = resolve_settings(
        &home,
        None,
        None,
        Some(&admin_ctx),
        std::env::var_os("HOME").map(PathBuf::from).as_deref(),
        crate::validator::find_on_path,
    )
    .expect("kubectl and the admin context");
    admin.owner = owner_id(&home);
    let _cleanup = Uninstall(admin.clone());
    cluster::install(&admin, &home).expect("cluster install");
    let engine = resolve_settings(
        &home,
        None,
        None,
        None,
        None,
        crate::validator::find_on_path,
    )
    .expect("the engine's own kubeconfig");
    cluster::probe(&engine).expect("the engine answers");
    eprintln!("[{:>5.1}s] installed", t0.elapsed().as_secs_f64());

    let (stub_port, seen) = local_model_stub();
    // A second server for the unkeyed backend: one backend per address.
    let (open_port, open_seen) = local_model_stub();
    let dns = daemon_namespace_name(&engine.owner);
    let spec = GatewaySpec {
        namespace: dns.clone(),
        owner: engine.owner.clone(),
        image: crate::seat_gateway::GATEWAY_IMAGE.into(),
        writer_image: crate::seat_gateway::HELPER_IMAGE.into(),
        boot: "local-live".into(),
    };
    cluster::apply_gateway(&engine, &spec, &[]).expect("gateway objects");
    let writer = cluster::writer_pod(&engine, &dns, Duration::from_secs(120)).expect("writer");
    let w = |script: &str, stdin: Option<&[u8]>| {
        let mut args = vec!["exec"];
        if stdin.is_some() {
            args.push("-i");
        }
        args.extend(["-c", "writer", writer.as_str(), "--", "sh", "-c", script]);
        engine.call(Some(&dns), &args, stdin, Duration::from_secs(60))
    };
    // The daemon host as the gateway reaches it: the first host alias the cluster resolves.
    let host_ip = crate::seat_gateway::HOST_ALIASES
        .iter()
        .find_map(|alias| {
            let r = w(&format!("nslookup {alias} 2>/dev/null"), None);
            super::gw::parse_nslookup(&String::from_utf8_lossy(&r.stdout))
        })
        .expect("a host alias resolves from the gateway");
    cluster::apply_gateway(
        &engine,
        &spec,
        &[
            render::GatewayUpstream::Host(render::HostPort {
                ip: host_ip.clone(),
                port: stub_port,
            }),
            render::GatewayUpstream::Host(render::HostPort {
                ip: host_ip.clone(),
                port: open_port,
            }),
        ],
    )
    .expect("gateway egress to the backend");
    let models = vec!["qwen3-coder:30b".to_string()];
    let upstream = format!("{host_ip}:{stub_port}");
    let open_upstream = format!("{host_ip}:{open_port}");
    let unit = crate::seat_gateway::UnitKey::new("local-live", "u1", "opencode");
    let claude = crate::seat_gateway::UnitKey::new("local-live", "u2", "claude");
    let config = crate::seat_gateway::GatewayConfig {
        units: vec![unit.clone(), claude.clone()],
        local_routes: vec![
            crate::seat_gateway::LocalRoute {
                name: "stub".into(),
                port: 4100,
                upstream: upstream.clone(),
                keyed: true,
                models: models.clone(),
                seats: vec!["opencode".into()],
                wires: vec!["chat".into()],
            },
            crate::seat_gateway::LocalRoute {
                name: "open".into(),
                port: 4101,
                upstream: open_upstream.clone(),
                keyed: false,
                models,
                seats: vec!["opencode".into()],
                wires: vec!["chat".into()],
            },
        ],
        ..Default::default()
    };
    let mut touch = String::from("set -e; umask 077;");
    for r in &config.providers {
        if let Some(f) = r.credential_file.file_name().and_then(|f| f.to_str()) {
            touch.push_str(&format!(" [ -e /broker/{f} ] || : > /broker/{f};"));
        }
    }
    assert!(w(&touch, None).ok(), "broker files");
    let key = "made-up-local-backend-key"; // ggignore: a made-up test value
    let put = w(
        "umask 077; cat > /broker/local.stub.key",
        Some(key.as_bytes()),
    );
    assert!(put.ok(), "{}", put.err_text());
    let body = serde_json::to_vec(&crate::seat_gateway::render(&config)).unwrap();
    let publish = w(
        "umask 077; cat > /cfg/.config.json.new && mv /cfg/.config.json.new /cfg/config.json",
        Some(&body),
    );
    assert!(publish.ok(), "{}", publish.err_text());
    assert!(
        w("printf local-live > /cfg/boot", None).ok(),
        "the boot token"
    );
    let gw =
        cluster::gateway_ready(&engine, &dns, Duration::from_secs(120)).expect("gateway serves");
    eprintln!(
        "[{:>5.1}s] gateway {} serves the local routes",
        t0.elapsed().as_secs_f64(),
        gw.pod
    );

    let run = format!("live-{}", uuid::Uuid::new_v4().simple());
    let ns = cluster::ensure_run(&engine, &run, &RunBudget::default(), "1Gi").expect("run ns");
    let tree = PathBuf::from("/home/live/.wicked/repos/x/wt").join(&run);
    let sb = SeatPod {
        name: "seat-1".into(),
        namespace: ns.clone(),
        owner: engine.owner.clone(),
        run_label: label_value(&run),
        unit_label: "u1".into(),
        boot: boot_id().into(),
        role: "seat".into(),
        image: seat_image.clone(),
        floor_image: floor.clone(),
        workdir: tree.clone(),
        mounts: vec![ReplicaMount {
            path: tree.clone(),
            rw: true,
        }],
        memory_limit: "1Gi".into(),
        memory_request: "256Mi".into(),
        cpu_request: "100m".into(),
        gateway_ip: Some(gw.service_ip.clone()),
        shutdown_time: rfc3339_after(Duration::from_secs(15 * 60)),
        deadline_secs: 15 * 60,
        scope: None,
        view: None,
        deps: Vec::new(),
    };
    engine
        .apply(&[render::seat_sandbox(&sb).unwrap()])
        .expect("seat sandbox");
    let t_seat = std::time::Instant::now();
    let mut ready = false;
    while t_seat.elapsed() < Duration::from_secs(180) {
        let pods = engine
            .list_owned(Some(&ns), "pods", &[(UNIT_LABEL, "u1")])
            .unwrap();
        if cluster::running_pod(&pods).is_some() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(ready, "the seat pod did not run");
    eprintln!("[{:>5.1}s] seat pod running", t0.elapsed().as_secs_f64());
    // The seat image's CLI answers before anything depends on it.
    let version = exec(
        &engine,
        &ns,
        "seat-1",
        "seat",
        "opencode --version 2>&1",
        None,
    );
    let version_text = String::from_utf8_lossy(&version.stdout).trim().to_string();
    assert!(
        version.ok() && !version_text.is_empty(),
        "opencode does not run in {seat_image}: {version_text} {}",
        version.err_text()
    );
    eprintln!("seat opencode: {version_text}");

    // A call from the seat, as opencode's OpenAI-compatible provider sends a chat completion.
    let call = |method: &str, path: &str, port: u16, unit_key: &str| -> String {
        let body = r#"{"model":"qwen3-coder:30b","messages":[{"role":"user","content":"hi"}]}"#;
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: agw:{port}\r\n{}: {unit_key}\r\n\
             Authorization: Bearer PLACEHOLDER-not-a-key\r\ncontent-type: application/json\r\n\
             content-length: {}\r\nconnection: close\r\n\r\n{body}",
            crate::seat_gateway::UNIT_HEADER,
            body.len()
        );
        let r = exec(
            &engine,
            &ns,
            "seat-1",
            "seat",
            // stdin stays open while the answer comes back (nc stops reading at its EOF).
            &format!(
                "{{ /floor/busybox cat; /floor/busybox sleep 6; }} | /floor/busybox nc -w 10 agw {port}"
            ),
            Some(req.as_bytes()),
        );
        let out = String::from_utf8_lossy(&r.stdout).to_string();
        if out.is_empty() {
            eprintln!(
                "seat request to agw:{port}: no answer (exit ok={}, {})",
                r.ok(),
                r.err_text()
            );
        }
        out
    };
    let ask = |port: u16, unit_key: &str| call("POST", "/v1/chat/completions", port, unit_key);
    let keyed = ask(4100, &unit.key);
    assert!(
        keyed.starts_with("HTTP/1.1 200") && keyed.contains("local-hello"),
        "the keyed local route did not answer: {keyed} (backend saw {} requests)",
        seen.lock().unwrap().len()
    );
    let open = ask(4101, &unit.key);
    assert!(
        open.starts_with("HTTP/1.1 200") && open.contains("local-hello"),
        "the unkeyed local route did not answer: {open}"
    );
    let mut heads = seen.lock().unwrap().clone();
    heads.extend(open_seen.lock().unwrap().iter().cloned());
    assert_eq!(heads.len(), 2, "{heads:?}");
    let unit_header = format!("{}:", crate::seat_gateway::UNIT_HEADER);
    for head in &heads {
        assert!(
            !head.contains(&unit_header),
            "the unit header went upstream: {head}"
        );
        assert!(
            !head.contains("placeholder-not-a-key"),
            "the seat's bearer went upstream: {head}"
        );
    }
    assert!(
        heads[0].contains(&format!("authorization: bearer {key}")),
        "the broker's key was not sent: {}",
        heads[0].lines().next().unwrap_or("")
    );
    assert!(
        !heads[1].contains("authorization:"),
        "an unkeyed backend got a bearer"
    );
    // A claude unit's key, or none, is refused on a local route.
    let refused = ask(4100, &claude.key);
    assert!(refused.starts_with("HTTP/1.1 401"), "{refused}");
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "a refused call reached the backend"
    );
    // A server's own admin API (Ollama's), another method or another path, with a valid key:
    // refused at the gateway, never reaching either backend.
    for (method, path) in [
        ("DELETE", "/api/delete"),
        ("POST", "/api/pull"),
        ("GET", "/api/tags"),
        ("GET", "/v1/chat/completions"),
        ("POST", "/v1/load_lora_adapter"),
    ] {
        for port in [4100, 4101] {
            let r = call(method, path, port, &unit.key);
            assert!(
                r.starts_with("HTTP/1.1 404"),
                "{method} {path} on agw:{port} was not refused: {}",
                r.lines().next().unwrap_or("")
            );
        }
    }
    assert_eq!(
        (seen.lock().unwrap().len(), open_seen.lock().unwrap().len()),
        (1, 1),
        "a call outside the inference API reached a backend"
    );

    // The backend's own address: the gateway reaches it, a seat does not.
    let listens = w(
        &format!("if nc -w 3 {host_ip} {stub_port} </dev/null >/dev/null 2>&1; then echo open; else echo closed; fi"),
        None,
    );
    assert_eq!(String::from_utf8_lossy(&listens.stdout).trim(), "open");
    let direct = exec(
        &engine,
        &ns,
        "seat-1",
        "seat",
        &format!("if /floor/busybox nc -w 3 {host_ip} {stub_port} </dev/null >/dev/null 2>&1; then echo open; else echo closed; fi"),
        None,
    );
    assert!(direct.ok(), "{}", direct.err_text());
    assert_eq!(
        String::from_utf8_lossy(&direct.stdout).trim(),
        "closed",
        "a seat reached the local backend directly"
    );

    // The gateway's record names the backend and the model (the unit's evidence and receipt).
    let logs = engine.call(
        Some(&dns),
        &["logs", gw.pod.as_str(), "-c", "gateway"],
        None,
        Duration::from_secs(30),
    );
    // Named by the gateway itself (`wicked_local`, from the admitting key on that listener).
    let records = crate::seat_gateway::parse_records(&String::from_utf8_lossy(&logs.stdout), "u1");
    let ok: Vec<_> = records.iter().filter(|r| r.status == 200).collect();
    assert_eq!(ok.len(), 2, "{records:?}");
    for r in &ok {
        let want = match r.local_backend.as_deref() {
            Some("stub") => &upstream,
            Some("open") => &open_upstream,
            other => panic!("unnamed local record: {other:?}"),
        };
        assert_eq!(r.endpoint.as_deref(), Some(want.as_str()));
        assert_eq!(r.model.as_deref(), Some("qwen3-coder:30b"));
    }
    assert_eq!(
        crate::observed_provider::providers_of(&records),
        Some(vec!["local:open".to_string(), "local:stub".to_string()])
    );
    // The seat's real opencode, on the brokered opencode.json the engine renders for a unit with
    // no sign-in and these local routes, under the governance document: `-m local-open/<model>`
    // reaches the local backend through the gateway.
    let files = crate::seat_credentials::seat_files_with_local(
        "opencode",
        &crate::seat_credentials::SeatSignIn {
            kind: None,
            subscriptions: Vec::new(),
        },
        &unit.key,
        "",
        crate::seat_credentials::LocalProviders {
            routes: &config.local_routes,
            default: None,
        },
    );
    let put = exec(
        &engine,
        &ns,
        "seat-1",
        "seat",
        "mkdir -p /tmp/oc/home /tmp/oc/work && cat > /tmp/oc/opencode.json",
        Some(files[0].1.as_bytes()),
    );
    assert!(put.ok(), "{}", put.err_text());
    let governance = crate::registry_records()
        .into_iter()
        .find(|c| c.key == "opencode")
        .and_then(|c| c.acp)
        .and_then(|a| a.acp_governance_env)
        .expect("opencode's governance document")
        .1;
    let gov = exec(
        &engine,
        &ns,
        "seat-1",
        "seat",
        "cat > /tmp/oc/gov.json",
        Some(governance.as_bytes()),
    );
    assert!(gov.ok(), "{}", gov.err_text());
    let before = open_seen.lock().unwrap().len();
    let oc = exec(
        &engine,
        &ns,
        "seat-1",
        "seat",
        "cd /tmp/oc/work && HOME=/tmp/oc/home XDG_CONFIG_HOME=/tmp/oc/config \
         XDG_DATA_HOME=/tmp/oc/data XDG_STATE_HOME=/tmp/oc/state \
         OPENCODE_CONFIG=/tmp/oc/opencode.json OPENCODE_CONFIG_CONTENT=\"$(cat /tmp/oc/gov.json)\" \
         OPENCODE_DISABLE_MODELS_FETCH=1 OPENCODE_DISABLE_AUTOUPDATE=1 \
         OPENCODE_DISABLE_PROJECT_CONFIG=1 \
         /floor/busybox timeout 50 opencode run -m local-open/qwen3-coder:30b 'Reply with one word.' 2>&1 | tail -n 15",
        None,
    )
    .stdout;
    let oc = String::from_utf8_lossy(&oc).to_string();
    let reached = open_seen.lock().unwrap()[before..].to_vec();
    eprintln!("seat opencode output (tail): {oc}");
    assert!(
        reached
            .iter()
            .any(|h| h.starts_with("post /v1/chat/completions")),
        "opencode did not reach the local backend through the gateway: {oc}"
    );
    assert!(cluster::delete_run(&engine, &run, true).unwrap());
    eprintln!("[{:>5.1}s] done", t0.elapsed().as_secs_f64());
}
