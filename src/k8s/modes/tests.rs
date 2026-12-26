//! Tests for `cluster inspect` / `cluster setup`: pure state mapping, the decision matrix, the
//! JSON shape, and (unix) a fake `kubectl` that records every argv, in the style of the other
//! k8s tests. No cluster is contacted.

use serde_json::{json, Value};

use super::*;
use crate::k8s::cli::parse;
use crate::k8s::{OWNER_LABEL, ROLE_LABEL};

const OWNER: &str = "wabc123def456";

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

fn owned(kind: &str, name: &str) -> Value {
    json!({"kind": kind, "metadata": {"name": name, "uid": "u-1", "labels": {(OWNER_LABEL): OWNER},
        "managedFields": [{"manager": "wicked-core", "operation": "Apply"}]}})
}

fn foreign(kind: &str, name: &str) -> Value {
    json!({"kind": kind, "metadata": {"name": name, "uid": "u-2", "labels": {(OWNER_LABEL): "wsomeoneelse"}}})
}

fn controller(image: &str) -> Value {
    json!({
        "metadata": {"generation": 1, "managedFields": [{"manager": "wicked-core"}]},
        "spec": {"replicas": 1, "template": {"spec": {"containers": [{"image": image}]}}},
        "status": {"observedGeneration": 1, "updatedReplicas": 1, "availableReplicas": 1, "replicas": 1}
    })
}

fn crd() -> Value {
    json!({"metadata": {"name": "sandboxes.agents.x-k8s.io"}})
}

fn inspection() -> Inspection {
    Inspection {
        host: "https://127.0.0.1:6443".into(),
        context: "ctx".into(),
        target: fingerprint("https://127.0.0.1:6443", "uid-ks-1"),
        controller: Controller::Absent,
        found: None,
        manager: None,
        namespace_name: format!("wicked-sys-{OWNER}"),
        namespace: Namespace::Absent,
        single_node: Some(true),
        image_store: Some(cluster::ImageStore::Shared),
        credential_present: false,
        credential_same_cluster: None,
        policy: Policy::Absent,
        objects: Objects::Clean,
    }
}

/// The limit `setup` enforces (`prepare_floor`) is on the inspection, by name.
#[test]
fn k8s_modes_inspect_names_the_kind_and_k3s_setup_limit() {
    let kind = json!({"spec": {"providerID": "kind://docker/c/n"},
        "status": {"nodeInfo": {"containerRuntimeVersion": "containerd://1.7"}}});
    let k3s = json!({"spec": {"providerID": "k3s://n"},
        "status": {"nodeInfo": {"containerRuntimeVersion": "containerd://1.7"}}});
    let docker = json!({"status": {"nodeInfo": {"containerRuntimeVersion": "docker://27.0.0"}}});
    for (node, nerdctl, name, allowed) in [
        (&kind, false, "kind", false),
        (&kind, true, "kind", false),
        (&k3s, false, "k3s", false),
        (&k3s, true, "shared", true),
        (&docker, false, "shared", true),
    ] {
        for (mode, state) in [
            (Mode::New, Controller::Absent),
            (Mode::Existing, Controller::Ready),
        ] {
            let mut i = inspection();
            i.controller = state;
            i.image_store = store_of(node, || nerdctl);
            let v = i.to_json();
            assert_eq!(v["imageStore"]["state"], name);
            if allowed {
                assert_eq!(v["allowedModes"], json!([mode.as_str()]));
                assert!(v["imageStore"]["setupLimit"].is_null(), "{v}");
                assert!(decide(mode, &i).is_ok());
                continue;
            }
            assert_eq!(v["allowedModes"], json!([]));
            assert!(
                v["reasons"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(format!("image_store_{name}"))),
                "{v}"
            );
            let (reason, detail) = decide(mode, &i).unwrap_err();
            assert_eq!(reason, "image_store_unsupported");
            assert!(detail.contains(name) && detail.contains("cluster install"));
            assert_eq!(v["imageStore"]["setupLimit"], detail);
        }
    }
    // A node whose store is not known is said to be unknown, never "shared".
    let mut i = inspection();
    i.image_store = store_of(&json!({}), || false);
    assert_eq!(i.to_json()["imageStore"]["state"], "unknown");
}

fn refusal(mode: Mode, i: &Inspection) -> &'static str {
    decide(mode, i).unwrap_err().0
}

#[test]
fn k8s_modes_sanitize_host_keeps_only_scheme_host_and_port() {
    assert_eq!(
        sanitize_host("https://admin:s3cr3t@127.0.0.1:6443/api?token=abc#x").as_deref(),
        Some("https://127.0.0.1:6443")
    );
    assert_eq!(
        sanitize_host("HTTPS://k8s.example.com").as_deref(),
        Some("https://k8s.example.com")
    );
    assert_eq!(
        sanitize_host("https://[::1]:6443/x").as_deref(),
        Some("https://[::1]:6443")
    );
    // Anything that cannot be proven a plain host[:port] is refused, never partly printed.
    for bad in [
        "ftp://h:1",
        "file:///etc/passwd",
        "https://u:p/w@h",
        "https://h:port",
        "https://h:1:2",
        "https://",
        "https://h:123456",
        "https://ho st",
        "no-scheme",
        "",
    ] {
        assert_eq!(sanitize_host(bad), None, "{bad}");
    }
}

#[test]
fn k8s_modes_target_context_and_flag_validation() {
    assert!(valid_target(&fingerprint("https://h", "u")));
    assert!(!valid_target("sha256:ABC"));
    assert!(!valid_target("sha1:00"));
    assert!(!valid_target(&format!("sha256:{}", "g".repeat(64))));
    assert!(valid_context("rancher-desktop"));
    assert!(valid_context("arn:aws:eks:x/y@z"));
    assert!(!valid_context("--kubeconfig=/x"));
    assert!(!valid_context(""));
    assert!(!valid_context("a b"));
    // The same server and kube-system UID always give the same target; either changing changes it.
    assert_eq!(fingerprint("https://h", "u"), fingerprint("https://h", "u"));
    assert_ne!(fingerprint("https://h", "u"), fingerprint("https://h", "v"));
    assert_ne!(fingerprint("https://h", "u"), fingerprint("https://i", "u"));
}

#[test]
fn k8s_modes_controller_state_mapping() {
    let pinned = controller(AGENT_SANDBOX_IMAGE);
    let ok = |v: Value| -> Result<Option<Value>, String> { Ok(Some(v)) };
    let none: Result<Option<Value>, String> = Ok(None);
    let err: Result<Option<Value>, String> = Err("boom".into());
    // absent: neither Deployment nor CRD
    assert_eq!(controller_from(&none, &none).0, Controller::Absent);
    // ready: pinned image, rolled out, CRD present; found/manager are reported, sanitised
    let (st, found, manager) = controller_from(&ok(pinned.clone()), &ok(crd()));
    assert_eq!(st, Controller::Ready);
    assert_eq!(found.as_deref(), Some("v1.0.10"));
    assert_eq!(manager.as_deref(), Some("wicked-core"));
    // another manager does not change readiness (existing never writes the controller)
    let mut other = pinned.clone();
    other["metadata"]["managedFields"] = json!([{"manager": "kubectl-client-side-apply"}]);
    assert_eq!(controller_from(&ok(other), &ok(crd())).0, Controller::Ready);
    // incompatible: another version, another image, a CRD without the controller, a controller
    // without its CRD
    let old = controller("registry.k8s.io/agent-sandbox/agent-sandbox-controller:v0.9.0");
    let (st, found, _) = controller_from(&ok(old), &ok(crd()));
    assert_eq!(
        (st, found.as_deref()),
        (Controller::Incompatible, Some("v0.9.0"))
    );
    let (st, found, _) = controller_from(&ok(controller("evil/x:latest")), &ok(crd()));
    assert_eq!(
        (st, found.as_deref()),
        (Controller::Incompatible, Some("other"))
    );
    assert_eq!(
        controller_from(&none, &ok(crd())).0,
        Controller::Incompatible
    );
    assert_eq!(
        controller_from(&ok(pinned.clone()), &none).0,
        Controller::Incompatible
    );
    // unknown: a failed read, or the pinned release not fully rolled out
    assert_eq!(controller_from(&err, &ok(crd())).0, Controller::Unknown);
    assert_eq!(
        controller_from(&ok(pinned.clone()), &err).0,
        Controller::Unknown
    );
    let mut rolling = pinned;
    rolling["status"]["availableReplicas"] = json!(0);
    assert_eq!(
        controller_from(&ok(rolling), &ok(crd())).0,
        Controller::Unknown
    );
    let mut unobserved = controller(AGENT_SANDBOX_IMAGE);
    unobserved["metadata"]["generation"] = json!(2);
    assert_eq!(
        controller_from(&ok(unobserved), &ok(crd())).0,
        Controller::Unknown
    );
}

#[test]
fn k8s_modes_namespace_and_object_state_mapping() {
    let ns = |v: Value| namespace_from(&Ok(Some(v)), OWNER);
    assert_eq!(namespace_from(&Ok(None), OWNER), Namespace::Absent);
    assert_eq!(ns(owned("Namespace", "n")), Namespace::Owned);
    assert_eq!(ns(foreign("Namespace", "n")), Namespace::Foreign);
    // no labels at all is foreign, not ours
    assert_eq!(ns(json!({"metadata": {"name": "n"}})), Namespace::Foreign);
    // a label that merely looks similar is foreign
    assert_eq!(
        ns(json!({"metadata": {"labels": {(ROLE_LABEL): OWNER}}})),
        Namespace::Foreign
    );
    // being deleted, or unreadable, is unknown
    let mut dying = owned("Namespace", "n");
    dying["metadata"]["deletionTimestamp"] = json!("2026-12-22T00:00:00Z");
    assert_eq!(ns(dying), Namespace::Unknown);
    assert_eq!(namespace_from(&Err("x".into()), OWNER), Namespace::Unknown);

    let r = |k: &str, v: Result<Option<Value>, String>| (k.to_string(), "n".to_string(), v);
    let none = || Ok(None);
    assert_eq!(
        objects_from(
            &[
                r("clusterrole", none()),
                r("validatingadmissionpolicy", none())
            ],
            OWNER
        ),
        (Objects::Clean, Policy::Absent)
    );
    assert_eq!(
        objects_from(
            &[
                r("clusterrole", Ok(Some(owned("ClusterRole", "r")))),
                r(
                    "validatingadmissionpolicy",
                    Ok(Some(owned("ValidatingAdmissionPolicy", "p")))
                )
            ],
            OWNER
        ),
        (Objects::Owned, Policy::Present)
    );
    assert_eq!(
        objects_from(
            &[r("clusterrole", Ok(Some(foreign("ClusterRole", "r"))))],
            OWNER
        )
        .0,
        Objects::Foreign
    );
    assert_eq!(
        objects_from(
            &[
                r("clusterrole", Err("x".into())),
                r("validatingadmissionpolicy", Err("x".into()))
            ],
            OWNER
        ),
        (Objects::Unknown, Policy::Unknown)
    );
    // foreign wins over unknown
    assert_eq!(
        objects_from(
            &[
                r("clusterrole", Err("x".into())),
                r(
                    "clusterrolebinding",
                    Ok(Some(foreign("ClusterRoleBinding", "b")))
                )
            ],
            OWNER
        )
        .0,
        Objects::Foreign
    );
}

#[test]
fn k8s_modes_the_profile_objects_follow_the_install_documents() {
    let objs = profile_cluster_objects(OWNER);
    let kinds: Vec<&str> = objs.iter().map(|(k, _)| k.as_str()).collect();
    for k in [
        "clusterrole",
        "clusterrolebinding",
        "validatingadmissionpolicy",
        "validatingadmissionpolicybinding",
    ] {
        assert!(kinds.contains(&k), "{k}");
    }
    // namespaced documents and the namespace itself are not in the cluster-scoped list
    assert!(!kinds.contains(&"namespace") && !kinds.contains(&"serviceaccount"));
    assert!(!kinds.contains(&"rolebinding"));
    // and never the controller or a CRD
    assert!(!kinds.contains(&"deployment") && !kinds.contains(&"customresourcedefinition"));
}

#[test]
fn k8s_modes_decision_matrix_fails_closed() {
    // new: needs everything absent and a single node
    let i = inspection();
    assert!(decide(Mode::New, &i).is_ok());
    assert_eq!(refusal(Mode::Existing, &i), "mode_not_allowed");
    assert_eq!(allowed_modes(&i), vec!["new"]);

    let mut i = inspection();
    i.controller = Controller::Ready;
    assert_eq!(refusal(Mode::New, &i), "controller_present");
    assert!(decide(Mode::Existing, &i).is_ok());
    assert_eq!(allowed_modes(&i), vec!["existing"]);

    i.controller = Controller::Incompatible;
    assert_eq!(refusal(Mode::New, &i), "controller_present");
    assert_eq!(refusal(Mode::Existing, &i), "controller_incompatible");
    assert!(allowed_modes(&i).is_empty());

    i.controller = Controller::Unknown;
    assert_eq!(refusal(Mode::New, &i), "controller_unknown");
    assert_eq!(refusal(Mode::Existing, &i), "controller_unknown");

    // foreign or unreadable namespace refuses both modes, before anything else
    for mode in [Mode::New, Mode::Existing] {
        let mut i = inspection();
        i.controller = if mode == Mode::New {
            Controller::Absent
        } else {
            Controller::Ready
        };
        i.namespace = Namespace::Foreign;
        assert_eq!(refusal(mode, &i), "namespace_foreign");
        i.namespace = Namespace::Unknown;
        assert_eq!(refusal(mode, &i), "namespace_unknown");
        i.namespace = Namespace::Absent;
        i.objects = Objects::Foreign;
        assert_eq!(refusal(mode, &i), "object_foreign");
        i.objects = Objects::Unknown;
        assert_eq!(refusal(mode, &i), "object_unknown");
        i.objects = Objects::Clean;
        i.single_node = Some(false);
        assert_eq!(refusal(mode, &i), "not_single_node");
        i.single_node = None;
        assert_eq!(refusal(mode, &i), "not_single_node");
    }

    // a different cluster's credential, or one that cannot be read, is a takeover: in_use
    let mut i = inspection();
    i.credential_present = true;
    i.credential_same_cluster = Some(false);
    assert_eq!(refusal(Mode::New, &i), "in_use");
    i.controller = Controller::Ready;
    assert_eq!(refusal(Mode::Existing, &i), "in_use");
    i.credential_same_cluster = None;
    assert_eq!(refusal(Mode::Existing, &i), "in_use");
    // the same cluster's credential is a resume for existing, never for new
    i.credential_same_cluster = Some(true);
    assert!(decide(Mode::Existing, &i).is_ok());
    i.controller = Controller::Absent;
    assert_eq!(refusal(Mode::New, &i), "in_use");

    // mode new refuses any pre-existing profile state, even this daemon's own
    let mut i = inspection();
    i.namespace = Namespace::Owned;
    assert_eq!(refusal(Mode::New, &i), "in_use");
    let mut i = inspection();
    i.objects = Objects::Owned;
    assert_eq!(refusal(Mode::New, &i), "in_use");
    // existing resumes over its own objects
    let mut i = inspection();
    i.controller = Controller::Ready;
    i.namespace = Namespace::Owned;
    i.objects = Objects::Owned;
    assert!(decide(Mode::Existing, &i).is_ok());
}

#[test]
fn k8s_modes_inspect_json_shape_has_no_secrets() {
    let mut i = inspection();
    i.found = Some("v1.0.10".into());
    i.manager = Some("wicked-core".into());
    i.controller = Controller::Ready;
    let v = i.to_json();
    assert_eq!(v["schema"], "wicked.cluster.inspect/1");
    assert_eq!(v["ok"], true);
    assert_eq!(v["host"], "https://127.0.0.1:6443");
    assert_eq!(v["context"], "ctx");
    assert!(valid_target(v["target"].as_str().unwrap()));
    assert_eq!(v["controller"]["state"], "ready");
    assert_eq!(v["controller"]["pinned"], "v1.0.10");
    assert_eq!(v["controller"]["found"], "v1.0.10");
    assert_eq!(v["controller"]["manager"], "wicked-core");
    assert_eq!(v["namespace"]["name"], format!("wicked-sys-{OWNER}"));
    assert_eq!(v["namespace"]["state"], "absent");
    assert_eq!(v["singleNode"], true);
    assert_eq!(v["scopedCredential"]["present"], false);
    assert_eq!(v["admission"]["policy"], "absent");
    assert_eq!(v["allowedModes"], json!(["existing"]));
    assert!(v["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .all(Value::is_string));
}

#[test]
fn k8s_modes_the_steps_of_existing_never_include_the_controller() {
    let existing = steps(Mode::Existing);
    assert!(!existing.contains(&Step::Controller));
    assert_eq!(
        existing,
        vec![Step::Profile, Step::Credential, Step::Proofs]
    );
    assert_eq!(
        steps(Mode::New),
        vec![
            Step::Controller,
            Step::Profile,
            Step::Credential,
            Step::Proofs
        ]
    );
}

#[test]
fn k8s_modes_cli_parse_is_explicit_and_the_historical_argv_is_unchanged() {
    // historical: same required flag, same fields, no new field set
    let a = parse(&s(&["install", "--admin-context", "rancher-desktop"])).unwrap();
    assert_eq!(
        (a.verb.as_str(), a.mode.clone(), a.target.clone()),
        ("install", None, None)
    );
    assert!(parse(&s(&["install"]))
        .unwrap_err()
        .contains("--admin-context is required"));
    assert!(parse(&s(&["status", "--json"])).unwrap().json);
    assert!(parse(&s(&["install", "--admin-context", "x", "--mode", "new"])).is_err());
    assert!(parse(&s(&["status", "--target", "sha256:00"])).is_err());
    assert!(crate::k8s::cli::USAGE
        .starts_with("usage: wicked-core cluster install --admin-context <ctx>"));

    let abs = std::env::temp_dir().join("h");
    let abs = abs.to_string_lossy().to_string();
    let t = fingerprint("https://h", "u");
    // inspect needs a home and a plain context name
    assert!(parse(&s(&["inspect", "--admin-context", "c"])).is_err());
    assert!(parse(&s(&["inspect", "--admin-context", "-x", "--home", &abs])).is_err());
    assert!(
        parse(&s(&[
            "inspect",
            "--admin-context",
            "c",
            "--home",
            &abs,
            "--json"
        ]))
        .unwrap()
        .json
    );
    assert!(parse(&s(&[
        "inspect",
        "--admin-context",
        "c",
        "--home",
        &abs,
        "--admin-kubeconfig",
        "rel"
    ]))
    .is_err());
    // setup needs a valid mode; the target may be absent at parse time (refused at run time:
    // there is no silent target), but a malformed one is a usage error
    assert!(parse(&s(&["setup", "--admin-context", "c", "--home", &abs])).is_err());
    assert!(parse(&s(&[
        "setup",
        "--mode",
        "both",
        "--admin-context",
        "c",
        "--home",
        &abs
    ]))
    .is_err());
    let a = parse(&s(&[
        "setup",
        "--mode",
        "new",
        "--admin-context",
        "c",
        "--home",
        &abs,
    ]))
    .unwrap();
    assert_eq!(a.target, None);
    assert!(parse(&s(&[
        "setup",
        "--mode",
        "new",
        "--admin-context",
        "c",
        "--home",
        &abs,
        "--target",
        "sha256:zz"
    ]))
    .is_err());
    let a = parse(&s(&[
        "setup",
        "--mode",
        "existing",
        "--admin-context",
        "c",
        "--home",
        &abs,
        "--target",
        &t,
        "--json",
    ]))
    .unwrap();
    assert_eq!(
        (a.mode.as_deref(), a.target.as_deref()),
        (Some("existing"), Some(t.as_str()))
    );
}

#[test]
fn k8s_modes_every_removable_profile_document_has_a_uid_bound_delete_path() {
    for d in setup_docs(OWNER) {
        let (kind, name, ns) = doc_key(&d).unwrap();
        let path = raw_path(&kind, &name, ns.as_deref());
        if kind == "namespace" {
            assert!(path.is_none());
            continue;
        }
        assert!(path.is_some(), "{kind}/{name} has no delete path");
        assert!(path.unwrap().contains(&name));
    }
    // a namespaced kind without its namespace, and any other kind, are not deletable
    assert_eq!(raw_path("serviceaccount", "x", None), None);
    assert_eq!(raw_path("clusterrole", "x", Some("n")), None);
    assert_eq!(
        raw_path("deployment", "agent-sandbox-controller", Some("n")),
        None
    );
    assert_eq!(raw_path("customresourcedefinition", "x", None), None);
}

#[test]
fn k8s_modes_only_an_object_written_by_this_tool_alone_is_ours_to_delete() {
    let mut o = owned("ClusterRole", "r");
    assert!(written_only_by_us(&o));
    // adopted: another manager created it and our apply merged our labels into it
    o["metadata"]["managedFields"] = json!([
        {"manager": "kubectl-create", "operation": "Update"},
        {"manager": "wicked-core", "operation": "Apply"}
    ]);
    assert!(!written_only_by_us(&o));
    // not proven: no managedFields at all (kubectl hides them unless asked), or an empty list
    o["metadata"]
        .as_object_mut()
        .unwrap()
        .remove("managedFields");
    assert!(!written_only_by_us(&o));
    o["metadata"]["managedFields"] = json!([]);
    assert!(!written_only_by_us(&o));
}

#[test]
fn k8s_modes_a_setup_that_left_things_behind_is_exit_1_not_a_refusal() {
    let mut f = SetupFail::new("target_changed", "x");
    assert_eq!(f.exit(), 3);
    f.left
        .push("agent-sandbox controller (left in place)".into());
    assert_eq!(f.exit(), 1);
    for reason in [
        "setup_failed",
        "setup_failed_profile",
        "setup_failed_controller",
        "setup_failed_credential",
        "setup_failed_verification",
    ] {
        let failure = SetupFail::new(reason, "x");
        assert_eq!(failure.exit(), 1);
        assert_eq!(failure.to_json()["reason"], reason);
    }
}

#[test]
fn k8s_modes_downloads_are_an_explicit_setup_option() {
    let home = std::env::temp_dir().join("worker home");
    let mut args = s(&[
        "setup",
        "--admin-context",
        "d",
        "--home",
        &home.to_string_lossy(),
        "--mode",
        "existing",
    ]);
    assert!(!parse(&args).unwrap().prepare_image);
    args.push("--prepare-image".into());
    assert!(parse(&args).unwrap().prepare_image);
    assert!(parse(&s(&[
        "inspect",
        "--admin-context",
        "d",
        "--home",
        &home.to_string_lossy(),
        "--prepare-image"
    ]))
    .is_err());
}

#[test]
fn k8s_modes_verified_transport_is_required() {
    let host = "https://127.0.0.1:6443";
    assert!(trusted_transport(&json!({"server":host})));
    for cfg in [
        json!({"server":"http://127.0.0.1:6443"}),
        json!({"server":"https://admin:secret@127.0.0.1"}),
        json!({"server":"https://127.0.0.1:6443?secret"}),
        json!({"server":host, "insecure-skip-tls-verify":true}),
        json!({"server":host, "proxy-url":"https://proxy.test"}),
    ] {
        assert!(!trusted_transport(&cfg));
    }
}

#[cfg(unix)]
#[test]
fn k8s_modes_an_existing_credential_or_link_is_never_overwritten() {
    let home = std::env::temp_dir().join(format!("wicked-modes-cred-{}", uuid::Uuid::new_v4()));
    let own = own_kubeconfig(&home);
    std::fs::create_dir_all(own.parent().unwrap()).unwrap();
    let target = home.join("elsewhere");
    std::fs::write(&target, b"saved").unwrap();
    std::os::unix::fs::symlink(&target, &own).unwrap();
    let staging = own.with_file_name("test-stage");
    cluster::write_private(&staging, b"test").unwrap();
    assert!(cluster::StagedCredential(staging.clone())
        .publish(&home)
        .is_err());
    assert!(!staging.exists());
    assert!(own.is_symlink());
    assert_eq!(std::fs::read(target).unwrap(), b"saved");
    std::fs::remove_dir_all(home).unwrap();
}

#[cfg(unix)]
mod with_kubectl {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    /// A fake `kubectl`: logs every argv, answers by substring of ` $* `.
    /// A body of `!FAIL` exits 1; `@STDIN` appends stdin to a file; anything else is printed.
    struct Fake {
        dir: PathBuf,
        kube: Kube,
    }

    impl Fake {
        fn new(rules: &[(&str, String)]) -> Fake {
            let dir = std::env::temp_dir().join(format!("wicked-modes-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&dir).unwrap();
            let log = dir.join("calls");
            let stdin = dir.join("stdin");
            let mut script = format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \" $* \" in\n",
                log.display()
            );
            for (n, (needle, body)) in rules.iter().enumerate() {
                match body.as_str() {
                    "!FAIL" => {
                        script.push_str(&format!("  *'{needle}'*) echo failed >&2; exit 1 ;;\n"))
                    }
                    e if e.starts_with("!ERR:") => script.push_str(&format!(
                        "  *'{needle}'*) echo '{}' >&2; exit 1 ;;\n",
                        &e[5..]
                    )),
                    "@CREATE" => script.push_str(&format!(
                        "  *'{needle}'*) tee -a '{}' | sed 's/\"metadata\":{{/\"metadata\":{{\"uid\":\"fixture-uid\",/' ;;\n",
                        stdin.display()
                    )),
                    "@STDIN" => script.push_str(&format!(
                        "  *'{needle}'*) cat >> '{}' ;;\n",
                        stdin.display()
                    )),
                    b => {
                        let f = dir.join(format!("body{n}"));
                        std::fs::write(&f, b).unwrap();
                        script.push_str(&format!("  *'{needle}'*) cat '{}' ;;\n", f.display()));
                    }
                }
            }
            script.push_str("  *) echo unexpected >&2; exit 1 ;;\nesac\n");
            let exe = dir.join("kubectl");
            std::fs::write(&exe, script).unwrap();
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
            Fake {
                kube: Kube {
                    kubectl: exe,
                    kubeconfig: None,
                    desktop_revision: None,
                    context: "ctx".into(),
                    owner: OWNER.into(),
                },
                dir,
            }
        }

        fn calls(&self) -> String {
            std::fs::read_to_string(self.dir.join("calls")).unwrap_or_default()
        }

        fn stdin(&self) -> String {
            std::fs::read_to_string(self.dir.join("stdin")).unwrap_or_default()
        }

        fn home(&self) -> PathBuf {
            let h = self.dir.join("home");
            std::fs::create_dir_all(&h).unwrap();
            h
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    const WRITE_VERBS: [&str; 8] = [
        " apply ",
        " create ",
        " delete ",
        " patch ",
        " replace ",
        " edit ",
        " label ",
        " rollout ",
    ];

    fn assert_no_writes(calls: &str) {
        for v in WRITE_VERBS {
            assert!(
                !calls.contains(v),
                "unexpected write verb {v:?} in:\n{calls}"
            );
        }
    }

    /// The read rules of one scenario. `uid` is the kube-system UID (the target's second half).
    fn scenario(
        dep: &str,
        crd_body: &str,
        ns: &str,
        nodes: usize,
        uid: &str,
    ) -> Vec<(&'static str, String)> {
        let node = json!({"metadata": {"name": "n", "uid": "nu"}});
        vec![
            (" version ", "{}".into()),
            (
                " config view ",
                json!({"clusters": [{"cluster": {"server":
                    "https://127.0.0.1:6443/path"}}]})
                .to_string(),
            ),
            (
                " get namespace kube-system ",
                json!({"metadata": {"uid": uid}}).to_string(),
            ),
            (" get deployment agent-sandbox-controller ", dep.into()),
            (" get crd sandboxes.agents.x-k8s.io ", crd_body.into()),
            (" get namespace wicked-sys-wabc123def456 ", ns.into()),
            (" get serviceaccount wicked-engine ", String::new()),
            (" get rolebinding wicked-engine-exec ", String::new()),
            (" get networkpolicy default-deny ", String::new()),
            (
                " get nodes ",
                json!({"items": vec![node; nodes]}).to_string(),
            ),
            (
                " get clusterrole wicked-engine-wabc123def456 ",
                String::new(),
            ),
            (
                " get clusterrole wicked-engine-exec-wabc123def456 ",
                String::new(),
            ),
            (
                " get clusterrolebinding wicked-engine-wabc123def456 ",
                String::new(),
            ),
            (
                " get validatingadmissionpolicy wicked-engine-owns-wabc123def456 ",
                String::new(),
            ),
            (
                " get validatingadmissionpolicybinding wicked-engine-owns-wabc123def456 ",
                String::new(),
            ),
            // the rest of the pinned manifest's objects (the `new` footprint): all absent
            (" get namespace agent-sandbox-system ", String::new()),
            (
                " get crd sandboxclaims.extensions.agents.x-k8s.io ",
                String::new(),
            ),
            (
                " get crd sandboxtemplates.extensions.agents.x-k8s.io ",
                String::new(),
            ),
            (
                " get crd sandboxwarmpools.extensions.agents.x-k8s.io ",
                String::new(),
            ),
            (" get clusterrole agent-sandbox-controller ", String::new()),
            (
                " get clusterrole agent-sandbox-controller-extensions ",
                String::new(),
            ),
            (
                " get clusterrolebinding agent-sandbox-controller ",
                String::new(),
            ),
            (
                " get clusterrolebinding agent-sandbox-controller-extensions ",
                String::new(),
            ),
            (
                " get serviceaccount agent-sandbox-controller ",
                String::new(),
            ),
        ]
    }

    fn ready() -> String {
        controller(AGENT_SANDBOX_IMAGE).to_string()
    }

    #[test]
    fn k8s_modes_inspect_reads_only_and_prints_no_secret_path_or_token() {
        let f = Fake::new(&scenario("", "", "", 1, "uid-ks-1"));
        let home = f.home();
        let i = inspect(&f.kube, &home).unwrap();
        let text = i.to_json().to_string();
        for leak in [
            "s3cr3t",
            "admin:",
            "token=abc",
            "/path",
            home.to_str().unwrap(),
            "kubeconfig",
        ] {
            assert!(!text.contains(leak), "{leak} leaked: {text}");
        }
        assert_eq!(i.host, "https://127.0.0.1:6443");
        assert_eq!(
            i.target,
            fingerprint("https://127.0.0.1:6443/path", "uid-ks-1")
        );
        assert_eq!(i.controller, Controller::Absent);
        assert_eq!(i.namespace, Namespace::Absent);
        assert_eq!(i.single_node, Some(true));
        assert_eq!(i.to_json()["allowedModes"], json!(["new"]));
        let calls = f.calls();
        assert_no_writes(&calls);
        assert!(!calls.contains(" token "), "no TokenRequest");
        assert!(
            !calls.contains("--raw"),
            "credentials are never unredacted:\n{calls}"
        );
        assert!(!calls.contains(" exec "), "no pod is touched");
    }

    #[test]
    fn k8s_modes_inspect_reads_the_kind_store_from_the_node() {
        let mut rules = scenario("", "", "", 1, "u");
        let node = json!({"metadata": {"name": "n", "uid": "nu"},
            "spec": {"providerID": "kind://docker/c/n"},
            "status": {"nodeInfo": {"containerRuntimeVersion": "containerd://1.7"}}});
        for r in rules.iter_mut().filter(|r| r.0 == " get nodes ") {
            r.1 = json!({"items": [node]}).to_string();
        }
        let f = Fake::new(&rules);
        let v = inspect(&f.kube, &f.home()).unwrap().to_json();
        assert_eq!(v["allowedModes"], json!([]), "{v}");
        assert!(v["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("image_store_kind")));
        let t = v["target"].as_str().unwrap();
        let (rc, v) = setup_with(&f.kube, &f.home(), Mode::New, Some(t), false, None);
        assert_eq!((rc, reason(&v)), (3, "image_store_unsupported"));
        assert_no_writes(&f.calls());
    }

    #[test]
    fn k8s_modes_inspect_state_mappings_from_the_cluster() {
        let ns_owned = owned("Namespace", "wicked-sys-wabc123def456").to_string();
        let ns_foreign = foreign("Namespace", "wicked-sys-wabc123def456").to_string();
        let f = Fake::new(&scenario(&ready(), &crd().to_string(), &ns_owned, 1, "u"));
        let i = inspect(&f.kube, &f.home()).unwrap();
        assert_eq!(
            (i.controller, i.namespace),
            (Controller::Ready, Namespace::Owned)
        );
        assert_eq!(i.to_json()["allowedModes"], json!(["existing"]));

        let f = Fake::new(&scenario(&ready(), &crd().to_string(), &ns_foreign, 1, "u"));
        let i = inspect(&f.kube, &f.home()).unwrap();
        assert_eq!(i.namespace, Namespace::Foreign);
        assert_eq!(i.to_json()["allowedModes"], json!([]));
        assert!(i.to_json()["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("namespace_foreign")));

        // a controller that is present but not rolled out is unknown, not ready
        let mut rolling = controller(AGENT_SANDBOX_IMAGE);
        rolling["status"]["availableReplicas"] = json!(0);
        let f = Fake::new(&scenario(
            &rolling.to_string(),
            &crd().to_string(),
            "",
            1,
            "u",
        ));
        let i = inspect(&f.kube, &f.home()).unwrap();
        assert_eq!(i.controller, Controller::Unknown);
        assert!(i.to_json()["allowedModes"].as_array().unwrap().is_empty());

        // multi-node: no mode
        let f = Fake::new(&scenario("", "", "", 3, "u"));
        let i = inspect(&f.kube, &f.home()).unwrap();
        assert_eq!(i.single_node, Some(false));
        assert!(i.to_json()["allowedModes"].as_array().unwrap().is_empty());
        assert!(i.to_json()["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("not_single_node")));
    }

    #[test]
    fn k8s_modes_an_unreachable_cluster_or_unknown_context_is_exit_4() {
        let mut rules = scenario("", "", "", 1, "u");
        rules[0] = (" version ", "!FAIL".into());
        let f = Fake::new(&rules);
        assert_eq!(inspect(&f.kube, &f.home()), Err(Fail::Unreachable));
        assert_eq!(inspect_main(&f.kube, &f.home(), false), 4);
        // reachable but its identity cannot be read: still no target, still exit 4
        let mut rules = scenario("", "", "", 1, "u");
        rules[2] = (" get namespace kube-system ", "!FAIL".into());
        let f = Fake::new(&rules);
        assert_eq!(inspect(&f.kube, &f.home()), Err(Fail::TargetUnreadable));
        assert_eq!(inspect_main(&f.kube, &f.home(), false), 4);
        // a server URL that is not a plain host is not a target
        let mut rules = scenario("", "", "", 1, "u");
        rules[1] = (
            " config view ",
            json!({"clusters": [{"cluster": {"server": "file:///x"}}]}).to_string(),
        );
        let f = Fake::new(&rules);
        assert_eq!(inspect(&f.kube, &f.home()), Err(Fail::TargetUnreadable));
    }

    #[test]
    fn desktop_inspection_never_contacts_a_remote_host_or_runs_a_credential_plugin() {
        for (server, user) in [
            ("https://k8s.example.org", json!({})),
            ("https://localhost.example.org:6443", json!({})),
            ("https://[::1]:65536", json!({})),
            (
                "https://127.0.0.1:6443",
                json!({"exec":{"command":"provider"}}),
            ),
            (
                "https://localhost",
                json!({"auth-provider":{"name":"oidc"}}),
            ),
        ] {
            let view = json!({"clusters":[{"cluster":{"server":server}}],"users":[{"user":user}]});
            let f = Fake::new(&[(" config view ", view.to_string())]);
            assert_eq!(
                inspect_for(&f.kube, &f.home(), true),
                Err(Fail::TargetUnreadable)
            );
            assert!(f.calls().starts_with("config view --minify "));
            assert_eq!(f.calls().lines().count(), 1);
            assert!(!f.calls().contains(" version "));
            assert!(!f.calls().contains(" get "));
            assert!(!f.calls().contains("--raw"));
        }
    }

    #[test]
    fn desktop_requires_the_reviewed_namespace_before_building_or_creating() {
        let f = Fake::new(&scenario("", "", "", 1, "uid-ks-1"));
        let i = inspect_for(&f.kube, &f.home(), true).unwrap();
        let (rc, result) = setup_with(
            &f.kube,
            &f.home(),
            Mode::New,
            Some(&i.target),
            false,
            Some(Namespace::Owned),
        );
        assert_ne!(rc, 0);
        assert_eq!(reason(&result), "namespace_changed");
        assert!(!f.calls().contains(" create "));
    }

    fn target_of(f: &Fake) -> String {
        inspect(&f.kube, &f.home()).unwrap().target
    }

    fn reason(v: &Value) -> &str {
        assert_eq!(v["schema"], "wicked.cluster.setup/1");
        assert_eq!(v["ok"], false);
        v["reason"].as_str().unwrap()
    }

    #[test]
    fn k8s_modes_setup_has_no_silent_target_and_refuses_a_changed_one() {
        let f = Fake::new(&scenario("", "", "", 1, "uid-A"));
        let home = f.home();
        let (rc, v) = setup_with(&f.kube, &home, Mode::New, None, false, None);
        assert_eq!((rc, reason(&v)), (3, "target_missing"));
        assert_eq!(f.calls(), "", "no cluster call is made without a target");

        let other = Fake::new(&scenario("", "", "", 1, "uid-B"));
        let t_other = target_of(&other);
        let (rc, v) = setup_with(&f.kube, &home, Mode::New, Some(&t_other), false, None);
        assert_eq!((rc, reason(&v)), (3, "target_changed"));
        assert_no_writes(&f.calls());
        // nothing was created in the profile on a refusal
        assert!(!home.join("k8s").exists());
        assert!(v["detail"].is_string());
    }

    #[test]
    fn k8s_modes_target_changing_mid_run_is_refused() {
        let a = Fake::new(&scenario("", "", "", 1, "uid-A"));
        let b = Fake::new(&scenario("", "", "", 1, "uid-B"));
        let t = target_of(&a);
        assert!(recheck_target(&a.kube, &t).is_ok());
        let e = recheck_target(&b.kube, &t).unwrap_err();
        assert_eq!(e.reason, "target_changed");
        let mut rules = scenario("", "", "", 1, "uid-A");
        rules[0] = (" version ", "!FAIL".into());
        let gone = Fake::new(&rules);
        assert_eq!(
            recheck_target(&gone.kube, &t).unwrap_err().reason,
            "unreachable"
        );
    }

    #[test]
    fn k8s_modes_setup_refusals_write_nothing() {
        let ns_foreign = foreign("Namespace", "wicked-sys-wabc123def456").to_string();
        let ns_owned = owned("Namespace", "wicked-sys-wabc123def456").to_string();
        let old =
            controller("registry.k8s.io/agent-sandbox/agent-sandbox-controller:v0.9.0").to_string();
        let mut rolling = controller(AGENT_SANDBOX_IMAGE);
        rolling["status"]["availableReplicas"] = json!(0);
        let rolling = rolling.to_string();
        let crd_s = crd().to_string();
        type Refusal = (Mode, Vec<(&'static str, String)>, &'static str);
        let cases: Vec<Refusal> = vec![
            // new refused when a controller is present (ready, incompatible, or half rolled out)
            (
                Mode::New,
                scenario(&ready(), &crd_s, "", 1, "u"),
                "controller_present",
            ),
            (
                Mode::New,
                scenario(&old, &crd_s, "", 1, "u"),
                "controller_present",
            ),
            (
                Mode::New,
                scenario(&rolling, &crd_s, "", 1, "u"),
                "controller_unknown",
            ),
            // an orphan CRD is somebody's: new refuses
            (
                Mode::New,
                scenario("", &crd_s, "", 1, "u"),
                "controller_present",
            ),
            // existing refused when the controller is absent, incompatible or unknown
            (
                Mode::Existing,
                scenario("", "", "", 1, "u"),
                "mode_not_allowed",
            ),
            (
                Mode::Existing,
                scenario(&old, &crd_s, "", 1, "u"),
                "controller_incompatible",
            ),
            (
                Mode::Existing,
                scenario(&rolling, &crd_s, "", 1, "u"),
                "controller_unknown",
            ),
            // a namespace labelled by a different owner refuses both modes
            (
                Mode::New,
                scenario("", "", &ns_foreign, 1, "u"),
                "namespace_foreign",
            ),
            (
                Mode::Existing,
                scenario(&ready(), &crd_s, &ns_foreign, 1, "u"),
                "namespace_foreign",
            ),
            // new refuses this daemon's own leftovers too (any pre-existing state)
            (Mode::New, scenario("", "", &ns_owned, 1, "u"), "in_use"),
            // multi-node
            (Mode::New, scenario("", "", "", 2, "u"), "not_single_node"),
            (
                Mode::Existing,
                scenario(&ready(), &crd_s, "", 2, "u"),
                "not_single_node",
            ),
        ];
        for (mode, rules, want) in cases {
            let f = Fake::new(&rules);
            let home = f.home();
            let t = target_of(&f);
            let (rc, v) = setup_with(&f.kube, &home, mode, Some(&t), false, None);
            assert_eq!((rc, reason(&v)), (3, want), "{mode:?}");
            assert_no_writes(&f.calls());
            assert!(
                !home.join("k8s").exists(),
                "no lock or credential dir on a refusal"
            );
        }
    }

    #[test]
    fn k8s_modes_a_profile_credential_for_another_cluster_is_in_use() {
        // the engine credential exists and its server differs from the admin context's
        let mut rules = scenario(&ready(), &crd().to_string(), "", 1, "u");
        rules.push((
            " --kubeconfig ",
            json!({"clusters": [{"cluster": {"server": "https://10.9.9.9:6443"}}]}).to_string(),
        ));
        // the --kubeconfig rule must win over " config view " for the engine's own file
        rules.insert(0, rules.last().cloned().unwrap());
        let f = Fake::new(&rules);
        let home = f.home();
        let own = own_kubeconfig(&home);
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::write(&own, "placeholder-not-a-credential").unwrap();
        let i = inspect(&f.kube, &home).unwrap();
        assert!(i.credential_present);
        assert_eq!(i.credential_same_cluster, Some(false));
        let t = i.target.clone();
        let (rc, v) = setup_with(&f.kube, &home, Mode::Existing, Some(&t), false, None);
        assert_eq!((rc, reason(&v)), (3, "in_use"));
        assert_no_writes(&f.calls());
        // the credential file was neither read as text by us nor removed
        assert!(own.exists());
        assert!(!f.calls().contains("--raw"));
    }

    #[test]
    fn k8s_modes_the_historical_apply_argv_is_unchanged() {
        let f = Fake::new(&[(" apply ", "@STDIN".into())]);
        f.kube
            .apply(&[json!({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": "x"}})])
            .unwrap();
        let calls = f.calls();
        assert!(
            calls
                .contains("apply --server-side --force-conflicts --field-manager wicked-core -f -"),
            "{calls}"
        );
        // and install's profile half with the historical flag keeps forcing
        let g = Fake::new(&[(" apply ", "@STDIN".into())]);
        g.kube.apply(&cluster::install_docs(&g.kube.owner)).unwrap();
        assert!(g
            .calls()
            .contains("apply --server-side --force-conflicts --field-manager wicked-core -f -"));
    }

    #[test]
    fn k8s_modes_the_ledger_plans_only_what_is_absent_and_skips_what_is_ours() {
        // the namespace exists and is ours; every other profile object is absent
        let ns = owned("Namespace", "wicked-sys-wabc123def456").to_string();
        let rules = vec![
            (" get namespace wicked-sys-wabc123def456 ", ns),
            (" get ", String::new()),
        ];
        let f = Fake::new(&rules);
        let l = Ledger::plan(&f.kube).unwrap();
        assert_eq!(
            l.skipped,
            vec!["namespace/wicked-sys-wabc123def456".to_string()]
        );
        assert!(l.planned.iter().all(|c| c.kind != "namespace"));
        assert!(l
            .planned
            .iter()
            .any(|c| c.kind == "validatingadmissionpolicy"));
        assert_no_writes(&f.calls());

        // a pre-existing object that is not ours stops the setup before any write
        let rules = vec![
            (
                " get clusterrole wicked-engine-wabc123def456 ",
                foreign("ClusterRole", "wicked-engine-wabc123def456").to_string(),
            ),
            (" get ", String::new()),
        ];
        let f = Fake::new(&rules);
        assert_eq!(Ledger::plan(&f.kube).unwrap_err().reason, "object_foreign");
        // an unreadable one does too
        let f = Fake::new(&[(" get ", "!FAIL".into())]);
        assert_eq!(Ledger::plan(&f.kube).unwrap_err().reason, "object_unknown");
    }

    #[test]
    fn k8s_modes_never_rollback_a_namespace_with_untracked_children() {
        let ns = daemon_namespace_name(OWNER);
        let f = Fake::new(&[
            (" get namespace ", owned("Namespace", &ns).to_string()),
            (" delete --raw ", "@STDIN".into()),
        ]);
        let ledger = Ledger {
            planned: vec![Created {
                uid: Some("u-1".into()),
                kind: "namespace".into(),
                name: ns.clone(),
                namespace: None,
            }],
            skipped: vec![],
        };
        assert_eq!(
            ledger.rollback(&f.kube, || true),
            vec![format!("namespace/{ns}")]
        );
        assert_eq!(raw_path("namespace", &ns, None), None);
        assert_no_writes(&f.calls());
    }

    #[test]
    fn k8s_modes_rollback_deletes_only_what_this_run_created() {
        // The run created two cluster-scoped objects. A third object (the controller, a CRD, the
        // pre-existing namespace) is not in the ledger and so is never named in any argv.
        let ledger = Ledger {
            planned: vec![
                Created {
                    uid: Some("u-1".into()),
                    kind: "clusterrole".into(),
                    name: "wicked-engine-wabc123def456".into(),
                    namespace: None,
                },
                Created {
                    uid: Some("u-1".into()),
                    kind: "validatingadmissionpolicy".into(),
                    name: "wicked-engine-owns-wabc123def456".into(),
                    namespace: None,
                },
            ],
            skipped: vec!["namespace/wicked-sys-wabc123def456".into()],
        };
        let rules = vec![
            (
                " get clusterrole wicked-engine-wabc123def456 ",
                owned("ClusterRole", "wicked-engine-wabc123def456").to_string(),
            ),
            (
                " get validatingadmissionpolicy wicked-engine-owns-wabc123def456 ",
                owned(
                    "ValidatingAdmissionPolicy",
                    "wicked-engine-owns-wabc123def456",
                )
                .to_string(),
            ),
            (" delete --raw ", "@STDIN".into()),
        ];
        let f = Fake::new(&rules);
        let left = ledger.rollback(&f.kube, || true);
        assert!(left.is_empty(), "{left:?}");
        let calls = f.calls();
        let deletes: Vec<&str> = calls.lines().filter(|l| l.contains(" delete ")).collect();
        assert_eq!(deletes.len(), 2, "{calls}");
        // newest first
        assert!(deletes[0].contains("validatingadmissionpolicies"));
        for forbidden in [
            "deployment",
            "crd",
            "customresourcedefinition",
            "agent-sandbox-system",
            "namespace",
            "controller",
        ] {
            assert!(
                !deletes.iter().any(|d| d.contains(forbidden)),
                "{forbidden} deleted:\n{calls}"
            );
        }
    }

    #[test]
    fn k8s_modes_rollback_never_deletes_an_object_that_lost_our_label() {
        // Something replaced the role after planning: it now carries another owner. The delete
        // is refused (and reported), not issued.
        let ledger = Ledger {
            planned: vec![Created {
                uid: Some("u-1".into()),
                kind: "clusterrole".into(),
                name: "wicked-engine-wabc123def456".into(),
                namespace: None,
            }],
            skipped: vec![],
        };
        let rules = vec![(
            " get clusterrole wicked-engine-wabc123def456 ",
            foreign("ClusterRole", "wicked-engine-wabc123def456").to_string(),
        )];
        let f = Fake::new(&rules);
        let left = ledger.rollback(&f.kube, || true);
        assert_eq!(
            left,
            vec!["clusterrole/wicked-engine-wabc123def456".to_string()]
        );
        assert!(!f.calls().contains(" delete "));
        // and an empty ledger touches nothing at all
        let g = Fake::new(&[]);
        assert!(Ledger::default().rollback(&g.kube, || true).is_empty());
        assert_eq!(g.calls(), "");
    }

    #[test]
    fn k8s_modes_a_held_profile_lock_is_in_use() {
        let dir = std::env::temp_dir().join(format!("wicked-modes-lock-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let first = Lock::take(&dir).unwrap();
        assert_eq!(Lock::take(&dir).unwrap_err().reason, "in_use");
        drop(first);
        assert!(Lock::take(&dir).is_ok());
        // a link where the profile's k8s directory belongs is refused
        let linked =
            std::env::temp_dir().join(format!("wicked-modes-link-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&linked).unwrap();
        std::os::unix::fs::symlink(&dir, linked.join("k8s")).unwrap();
        assert_eq!(Lock::take(&linked).unwrap_err().reason, "profile_unusable");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&linked);
    }
    #[test]
    fn k8s_modes_inspect_reads_the_controllers_field_manager_it_asks_for() {
        let f = Fake::new(&scenario(&ready(), &crd().to_string(), "", 1, "u"));
        let i = inspect(&f.kube, &f.home()).unwrap();
        // kubectl hides managedFields unless asked: the read must ask
        assert_eq!(i.manager.as_deref(), Some("wicked-core"));
        assert!(f.calls().contains("--show-managed-fields"));
        assert_no_writes(&f.calls());
    }

    #[test]
    fn k8s_modes_new_refuses_any_object_of_the_controller_manifest_that_exists() {
        // no Deployment and no sandboxes CRD, but somebody's ClusterRole of the same manifest
        // is there: a force-applied install would take its fields over
        let mut rules = scenario("", "", "", 1, "u");
        rules.insert(
            0,
            (
                " get clusterrole agent-sandbox-controller-extensions ",
                foreign("ClusterRole", "agent-sandbox-controller-extensions").to_string(),
            ),
        );
        let f = Fake::new(&rules);
        let home = f.home();
        let i = inspect(&f.kube, &home).unwrap();
        assert_eq!(i.controller, Controller::Incompatible);
        assert!(i.to_json()["allowedModes"].as_array().unwrap().is_empty());
        let (rc, v) = setup_with(&f.kube, &home, Mode::New, Some(&i.target), false, None);
        assert_eq!((rc, reason(&v)), (3, "controller_present"));
        assert_no_writes(&f.calls());
        assert!(!home.join("k8s").exists());
        // an unreadable one is unknown, never absent
        let mut rules = scenario("", "", "", 1, "u");
        rules.insert(
            0,
            (
                " get crd sandboxwarmpools.extensions.agents.x-k8s.io ",
                "!FAIL".into(),
            ),
        );
        let f = Fake::new(&rules);
        let i = inspect(&f.kube, &f.home()).unwrap();
        assert_eq!(i.controller, Controller::Unknown);
        // and the footprint check itself, as run right before the force-applied manifest
        assert_eq!(controller_footprint(&f.kube), Err("failed".to_string()));
        let g = Fake::new(&scenario("", "", "", 1, "u"));
        assert_eq!(controller_footprint(&g.kube), Ok(vec![]));
    }

    #[test]
    fn k8s_modes_rollback_deletes_by_uid_and_never_an_adopted_object() {
        let ledger = Ledger {
            planned: vec![
                Created {
                    uid: Some("u-1".into()),
                    kind: "clusterrole".into(),
                    name: "wicked-engine-wabc123def456".into(),
                    namespace: None,
                },
                Created {
                    uid: Some("u-1".into()),
                    kind: "serviceaccount".into(),
                    name: "wicked-engine".into(),
                    namespace: Some("wicked-sys-wabc123def456".into()),
                },
            ],
            skipped: vec![],
        };
        // the role is ours alone; the service account was created by someone else and our
        // apply merged the owner label into it (a foreign manager is on it)
        let mut adopted = owned("ServiceAccount", "wicked-engine");
        adopted["metadata"]["managedFields"] = json!([
            {"manager": "kubectl-create", "operation": "Update"},
            {"manager": "wicked-core", "operation": "Apply"}
        ]);
        let rules = vec![
            (
                " get clusterrole wicked-engine-wabc123def456 ",
                owned("ClusterRole", "wicked-engine-wabc123def456").to_string(),
            ),
            (" get serviceaccount wicked-engine ", adopted.to_string()),
            (" delete --raw ", "@STDIN".into()),
        ];
        let f = Fake::new(&rules);
        let left = ledger.rollback(&f.kube, || true);
        assert_eq!(left, vec!["serviceaccount/wicked-engine".to_string()]);
        let calls = f.calls();
        let deletes: Vec<&str> = calls.lines().filter(|l| l.contains(" delete ")).collect();
        // exactly one delete, of the role, by its raw path, bound to the uid that was read
        assert_eq!(deletes.len(), 1, "{calls}");
        assert!(deletes[0].contains(
            "delete --raw /apis/rbac.authorization.k8s.io/v1/clusterroles/wicked-engine-wabc123def456 -f -"
        ));
        let body: Value = serde_json::from_str(f.stdin().trim()).unwrap();
        assert_eq!(body["preconditions"]["uid"], "u-1");
        assert!(!calls.contains("delete serviceaccount"));
        assert!(calls.contains("--show-managed-fields"));
    }

    #[test]
    fn k8s_modes_rollback_deletes_nothing_when_the_cluster_is_no_longer_the_inspected_one() {
        let ledger = Ledger {
            planned: vec![Created {
                uid: Some("u-1".into()),
                kind: "clusterrole".into(),
                name: "wicked-engine-wabc123def456".into(),
                namespace: None,
            }],
            skipped: vec![],
        };
        let mut rules = scenario("", "", "", 1, "uid-B");
        rules.insert(
            0,
            (
                " get clusterrole wicked-engine-wabc123def456 ",
                owned("ClusterRole", "wicked-engine-wabc123def456").to_string(),
            ),
        );
        rules.insert(0, (" delete --raw ", "@STDIN".into()));
        // the same names exist on the new cluster with our label (an earlier install of this
        // daemon): they are not this run's to delete
        let f = Fake::new(&rules);
        let inspected = target_of(&Fake::new(&scenario("", "", "", 1, "uid-A")));
        let left = rollback_on_target(&f.kube, &ledger, &inspected);
        assert_eq!(
            left,
            vec!["clusterrole/wicked-engine-wabc123def456".to_string()]
        );
        assert!(!f.calls().contains(" delete "), "{}", f.calls());
        // the same cluster: the rollback runs
        let same = target_of(&f);
        assert!(rollback_on_target(&f.kube, &ledger, &same).is_empty());
        assert!(f.calls().contains(" delete --raw "));
    }

    #[test]
    fn k8s_modes_a_credential_that_works_is_recognised_only_by_the_admission_refusal() {
        let home = |f: &Fake| {
            let h = f.home();
            let own = own_kubeconfig(&h);
            std::fs::create_dir_all(own.parent().unwrap()).unwrap();
            std::fs::write(&own, "placeholder-not-a-credential").unwrap();
            h
        };
        let refused = "!ERR:admission: may only write objects labelled wicked.dev/owner=x";
        let f = Fake::new(&[(" create --dry-run=server ", refused.into())]);
        assert!(credential_works(&f.kube, &home(&f)));
        // an expired token, or an admitted write (no policy), is not a working credential
        let g = Fake::new(&[(" create --dry-run=server ", "!ERR:Unauthorized".into())]);
        assert!(!credential_works(&g.kube, &home(&g)));
        let h = Fake::new(&[(" create --dry-run=server ", "configmap/x".into())]);
        assert!(!credential_works(&h.kube, &home(&h)));
        // it only ever uses a server-side dry run, with the engine's own file
        for fk in [&f, &g, &h] {
            assert_no_writes(&fk.calls().replace(" create --dry-run=server ", " dry "));
            assert!(fk.calls().contains("--kubeconfig"));
        }
    }
    #[test]
    fn k8s_modes_setup_never_deletes_a_replacement_even_with_our_owner_and_manager() {
        let mut replacement = owned("ClusterRole", "wicked-engine-wabc123def456");
        replacement["metadata"]["uid"] = json!("replacement-uid");
        let f = Fake::new(&[(
            " get clusterrole wicked-engine-wabc123def456 ",
            replacement.to_string(),
        )]);
        let ledger = Ledger {
            planned: vec![Created {
                uid: Some("created-uid".into()),
                kind: "clusterrole".into(),
                name: "wicked-engine-wabc123def456".into(),
                namespace: None,
            }],
            skipped: vec![],
        };
        assert_eq!(ledger.rollback(&f.kube, || true).len(), 1);
        assert_no_writes(&f.calls());
    }

    #[test]
    fn k8s_modes_controller_create_refuses_a_collision_without_apply() {
        let f = Fake::new(&[(" create ", "!ERR:AlreadyExists".into())]);
        assert!(cluster::create_controller(&f.kube).is_err());
        let calls = f.calls();
        assert!(calls.contains(" create --field-manager wicked-core -f -"));
        assert!(
            !calls.contains(" apply ") && !calls.contains("--force") && !calls.contains(" delete ")
        );
    }

    #[test]
    fn k8s_modes_unconfirmed_create_is_never_rolled_back() {
        let mut rules = scenario("", "", "", 1, "uid-A");
        rules.insert(0, (" create ", "!ERR:AlreadyExists".into()));
        let f = Fake::new(&rules);
        let target = read_target(&f.kube).unwrap().1;
        let mut ledger = Ledger::plan(&f.kube).unwrap();
        assert!(!ledger.planned.is_empty());
        assert!(ledger.create_profile(&f.kube, &target).is_err());
        assert!(ledger.created_names().is_empty());
        assert!(ledger.rollback(&f.kube, || true).is_empty());
        let calls = f.calls();
        assert!(calls.contains(" create "));
        assert!(!calls.contains(" apply ") && !calls.contains(" delete "));
    }

    // Exercise the write sequence with a sandboxed kubectl, including actual file
    // staging and the admission denial. The container proof runs in live tests.
    fn setup_fixture(mode: Mode) -> Fake {
        let mut rules = match mode {
            Mode::Existing => scenario(&ready(), &crd().to_string(), "", 1, "uid-A"),
            Mode::New => scenario("", "", "", 1, "uid-A"),
        };
        rules.extend([
            (
                " create --field-manager wicked-core -f - -o json ",
                "@CREATE".into(),
            ),
            (" create --field-manager wicked-core -f - ", "@STDIN".into()),
            (" rollout status ", String::new()),
            (" create token wicked-engine ", "test-credential".into()),
            (
                " create --dry-run=server ",
                "!ERR:may only write objects labelled".into(),
            ),
        ]);
        Fake::new(&rules)
    }

    #[test]
    fn k8s_modes_policy_is_created_once_or_verified_never_reconciled() {
        let ns = daemon_namespace_name(OWNER);
        let policy = crate::k8s::render::default_deny(&ns, OWNER);
        let mut different = policy.clone();
        different["spec"]["egress"] = json!([{}]);
        let mut terminating = policy.clone();
        terminating["metadata"]["deletionTimestamp"] = json!("later");
        for existing in [
            different,
            terminating,
            crate::k8s::render::default_deny(&ns, "another"),
        ] {
            let f = Fake::new(&[
                (" get networkpolicy default-deny ", existing.to_string()),
                (" get ", String::new()),
            ]);
            assert_eq!(Ledger::plan(&f.kube).unwrap_err().reason, "object_foreign");
            assert_no_writes(&f.calls());
        }
        let f = Fake::new(&[
            (" get networkpolicy default-deny ", policy.to_string()),
            (" get ", String::new()),
        ]);
        let plan = Ledger::plan(&f.kube).unwrap();
        assert_eq!(plan.skipped, vec!["networkpolicy/default-deny"]);
        assert_no_writes(&f.calls());
        assert_eq!(
            raw_path("networkpolicy", "default-deny", Some(&ns)),
            Some(format!(
                "/apis/networking.k8s.io/v1/namespaces/{ns}/networkpolicies/default-deny"
            ))
        );
    }

    #[test]
    fn k8s_modes_probe_only_deletes_its_own_create_uid_even_when_read_fails() {
        let ns = daemon_namespace_name(OWNER);
        let policy = crate::k8s::render::default_deny(&ns, OWNER);
        let pod = crate::k8s::render::pids_probe_pod(&ns, OWNER, "pids-probe-foo", "floor", "n");
        for (create, after_uid, read_error, deleted) in [
            ("@CREATE", "fixture-uid", false, true),
            ("@CREATE", "fixture-uid", true, true),
            ("@CREATE", "replacement", false, false),
            ("!FAIL", "fixture-uid", false, false),
        ] {
            let mut after = pod.clone();
            after["metadata"]["uid"] = json!(after_uid);
            after["metadata"]["resourceVersion"] = json!("r42");
            after["metadata"]["managedFields"] =
                json!([{"manager":MANAGED_BY},{"manager":"kubelet","subresource":"status"}]);
            let mut rules = vec![
                (" get networkpolicy default-deny ", policy.to_string()),
                (
                    " create --field-manager wicked-core -f - -o json ",
                    create.into(),
                ),
                (" get pod pids-probe-foo ", after.to_string()),
                (" delete --raw ", "@STDIN".into()),
            ];
            rules.extend(scenario("", "", "", 1, "uid-A"));
            let f = Fake::new(&rules);
            let t = read_target(&f.kube).unwrap().1;
            let mut left = vec![];
            let result = with_setup_probe(&f.kube, &t, &pod, &mut left, |uid| {
                assert_eq!(uid, "fixture-uid");
                assert_ne!(create, "!FAIL");
                if read_error {
                    Err("test error".into())
                } else {
                    Ok(())
                }
            });
            assert_eq!(result.is_ok(), deleted && !read_error, "{result:?}");
            assert_eq!(left.is_empty(), deleted);
            let calls = f.calls();
            assert!(
                !calls.contains(" apply ")
                    && !calls.contains("--force")
                    && !calls.contains(" delete pod ")
            );
            assert_eq!(calls.contains(" delete --raw "), deleted);
            if deleted {
                assert!(calls.contains(&format!("/api/v1/namespaces/{ns}/pods/pids-probe-foo")));
                assert!(f.stdin().contains(r#""resourceVersion":"r42""#));
                assert!(f.stdin().contains(r#""uid":"fixture-uid""#));
            }
        }
    }

    #[test]
    fn k8s_modes_probe_cannot_write_without_reviewed_target_and_policy() {
        let ns = daemon_namespace_name(OWNER);
        let pod = crate::k8s::render::pids_probe_pod(&ns, OWNER, "pids-probe-foo", "floor", "n");
        let f = Fake::new(&scenario("", "", "", 1, "uid-A"));
        let target = read_target(&f.kube).unwrap().1;
        for t in ["changed", &target] {
            let result = with_setup_probe(&f.kube, t, &pod, &mut vec![], |_| Ok(()));
            assert!(result.is_err());
        }
        assert_no_writes(&f.calls());
    }

    #[test]
    fn k8s_modes_reviewed_setup_exclusively_creates_only_the_planned_resources() {
        for mode in [Mode::New, Mode::Existing] {
            let f = setup_fixture(mode);
            let t = read_target(&f.kube).unwrap().1;
            let home = f.home();
            let proof_count = std::cell::Cell::new(0);
            let result = run_setup(
                &f.kube,
                &home,
                mode,
                Some(&t),
                None,
                || Ok(false),
                |dir, identity, _| {
                    assert_eq!(identity, t);
                    let path = dir;
                    assert_ne!(path, own_kubeconfig(&home));
                    assert!(!own_kubeconfig(&home).exists());
                    assert_eq!(
                        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                        0o600
                    );
                    let k: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
                    assert_eq!(k["users"][0]["user"]["token"], "test-credential");
                    proof_count.set(proof_count.get() + 1);
                    Ok(())
                },
            )
            .unwrap_or_else(|e| panic!("{e:?}\n{}", f.calls()));
            assert_eq!(proof_count.get(), 1);
            assert!(own_kubeconfig(&home).is_file());
            assert_eq!(result["ok"], true);
            assert_eq!(result["mode"], mode.as_str());
            assert_eq!(result["target"], t);
            assert!(!result.to_string().contains("test-credential"));
            let calls = f.calls();
            assert!(
                !calls.contains(" apply ")
                    && !calls.contains("--force")
                    && !calls.contains(" delete ")
            );
            assert_eq!(calls.contains(" rollout status "), mode == Mode::New);
            assert_eq!(
                calls.matches(" create --field-manager ").count(),
                setup_docs(OWNER).len() + usize::from(mode == Mode::New)
            );
            assert!(calls.contains(" create --dry-run=server "));
            let body = f.stdin();
            assert!(body.contains("ValidatingAdmissionPolicy") && body.contains("ServiceAccount"));
            assert_eq!(body.contains("agent-sandbox-system"), mode == Mode::New);
        }
    }

    #[test]
    fn k8s_modes_failed_runtime_proof_removes_only_its_staged_credential() {
        let f = setup_fixture(Mode::Existing);
        let t = read_target(&f.kube).unwrap().1;
        let home = f.home();
        let ran = std::cell::Cell::new(false);
        let failure = run_setup(
            &f.kube,
            &home,
            Mode::Existing,
            Some(&t),
            None,
            || Ok(false),
            |dir, identity, _| {
                assert_eq!(identity, t);
                ran.set(true);
                assert!(dir.is_file());
                assert!(!own_kubeconfig(&home).exists());
                Err("fixture image unavailable".into())
            },
        )
        .unwrap_err();
        assert!(ran.get());
        assert_eq!(failure.reason, "setup_failed_verification");
        assert_eq!(failure.exit(), 1);
        assert!(!own_kubeconfig(&home).exists());
        assert!(!f.calls().contains(" delete "));
    }

    #[test]
    fn desktop_replacement_during_image_build_keeps_the_image_in_the_report() {
        for mode in [Mode::Existing, Mode::New] {
            let mut f = setup_fixture(mode);
            let cfg = f.dir.join("reviewed");
            std::fs::write(&cfg, b"original").unwrap();
            f.kube.kubeconfig = Some(cfg.clone());
            f.kube.desktop_revision = crate::k8s::desktop_revision(&cfg);
            assert!(f.kube.desktop_revision.is_some());
            let t = read_target(&f.kube).unwrap().1;
            let error = run_setup(
                &f.kube,
                &f.home(),
                mode,
                Some(&t),
                None,
                || {
                    std::fs::write(&cfg, b"changed").unwrap();
                    Ok(true)
                },
                |_, _, _| panic!("no proof on a different configuration"),
            )
            .unwrap_err();
            assert_eq!(error.reason, "configuration_changed");
            assert_eq!(error.left, ["local worker image"]);
            assert_no_writes(&f.calls());
        }
    }

    #[test]
    fn k8s_modes_refuses_unavailable_image_before_cluster_writes() {
        for mode in [Mode::New, Mode::Existing] {
            let f = setup_fixture(mode);
            let t = read_target(&f.kube).unwrap().1;
            let error = run_setup(
                &f.kube,
                &f.home(),
                mode,
                Some(&t),
                None,
                || Err(SetupFail::new("image_missing", "test")),
                |_, _, _| panic!("proof without image"),
            )
            .unwrap_err();
            assert_eq!(error.reason, "image_missing");
            assert_no_writes(&f.calls());
        }
    }

    #[test]
    fn k8s_modes_does_not_contact_an_insecure_target() {
        let f = Fake::new(&[(" config view ",json!({"clusters":[{"cluster":{"server":"https://localhost","insecure-skip-tls-verify":true}}]}).to_string())]);
        assert!(inspect(&f.kube, &f.home()).is_err());
        let calls = f.calls();
        assert!(calls.starts_with("config view --minify "));
        assert_eq!(calls.lines().count(), 1);
        assert!(!calls.contains(" version ") && !calls.contains(" get "));
    }

    #[test]
    fn k8s_modes_first_setup_keeps_a_credential_that_appears_while_issuing() {
        let f = setup_fixture(Mode::Existing);
        let home = f.home();
        let own = own_kubeconfig(&home);
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::write(&own, b"already-there").unwrap();
        let t = read_target(&f.kube).unwrap().1;
        let staged = cluster::stage_credential(&f.kube, &home, Some(&t)).unwrap();
        let file = staged.0.clone();
        assert!(staged.publish(&home).is_err());
        assert!(!file.exists());
        assert_eq!(std::fs::read(&own).unwrap(), b"already-there");
        assert_eq!(std::fs::read_dir(own.parent().unwrap()).unwrap().count(), 1);
    }
}

#[test]
fn studio_review_flags_require_a_named_config_and_a_reviewable_namespace() {
    let home = std::env::temp_dir().join("worker home");
    let config = home.join("admin config");
    let mut inspect = s(&[
        "inspect",
        "--home",
        &home.to_string_lossy(),
        "--admin-context",
        "local",
        "--desktop",
    ]);
    assert!(parse(&inspect).is_err());
    inspect.extend(s(&["--admin-kubeconfig", &config.to_string_lossy()]));
    assert!(parse(&inspect).unwrap().desktop);

    let setup = |state: &str| {
        s(&[
            "setup",
            "--mode",
            "existing",
            "--home",
            &home.to_string_lossy(),
            "--admin-context",
            "local",
            "--admin-kubeconfig",
            &config.to_string_lossy(),
            "--desktop-namespace",
            state,
        ])
    };
    for state in ["foreign", "unknown"] {
        assert!(parse(&setup(state)).is_err());
    }
    let mut duplicate = setup("absent");
    duplicate.extend(s(&["--desktop-namespace", "owned"]));
    assert!(parse(&duplicate).is_err());
    assert_eq!(
        parse(&setup("absent")).unwrap().desktop_namespace,
        Some(Namespace::Absent)
    );
    assert_eq!(
        parse(&setup("owned")).unwrap().desktop_namespace,
        Some(Namespace::Owned)
    );
}
