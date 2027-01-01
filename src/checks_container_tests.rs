use super::*;

#[cfg(unix)]
mod dependency_claim_admission {
    use super::*;
    use serde_json::json;

    struct Claims {
        dir: PathBuf,
        place: crate::k8s::floor::Place,
    }

    impl Claims {
        fn new(count: u64) -> Self {
            let id = uuid::Uuid::new_v4();
            let dir = std::env::temp_dir().join(format!("nm-admission-{id}"));
            std::fs::create_dir_all(&dir).unwrap();
            let kubectl = dir.join("kubectl");
            crate::test_env::install_stub(
                &kubectl,
                r#"#!/bin/sh
dir=${0%/*}
while [ "$#" -gt 0 ]; do
    case "$1" in get|delete|apply) break ;; esac
    shift
done
printf '%s\n' "$*" >> "$dir/calls"
case "$1 $2 $3" in
    'get pvc -l') cat "$dir/claims.json" ;;
    'get pods -o')
        cat "$dir/pods.json"
        if [ -f "$dir/pause-pod-list" ]; then
            touch "$dir/pods-listed"
            while [ -f "$dir/pause-pod-list" ]; do sleep 0.01; done
        fi
        ;;
    get\ pvc\ *) if [ -f "$dir/$3.json" ]; then cat "$dir/$3.json"; fi ;;
    delete\ pvc\ *) printf '%s\n' "$3" >> "$dir/deleted" ;;
    apply\ *) cat > "$dir/applied.json" ;;
    *) echo "unexpected kubectl: $*" >&2; exit 1 ;;
esac
"#,
            );
            let mut items = Vec::new();
            for i in 0..count {
                let name = format!("wfloor-nm-{i:02}");
                let claim = json!({"metadata": {
                    "name": name, "labels": {"wicked.dev/owner": "me"}
                }});
                std::fs::write(dir.join(format!("{name}.json")), claim.to_string()).unwrap();
                items.push(claim);
            }
            // Neither another owner's nm claim nor our target claims consume this budget.
            items.push(json!({"metadata": {
                "name": "wfloor-nm-foreign", "labels": {"wicked.dev/owner": "other"}
            }}));
            items.push(json!({"metadata": {
                "name": "wfloor-target", "labels": {"wicked.dev/owner": "me"}
            }}));
            std::fs::write(dir.join("claims.json"), json!({"items": items}).to_string()).unwrap();
            std::fs::write(dir.join("pods.json"), r#"{"items":[]}"#).unwrap();
            Self {
                place: crate::k8s::floor::Place {
                    kube: crate::k8s::Kube {
                        kubectl,
                        kubeconfig: None,
                        desktop_revision: None,
                        context: "test".into(),
                        owner: "me".into(),
                    },
                    ns: format!("nm-{id}"),
                    run: "run".into(),
                    owned: false,
                },
                dir,
            }
        }

        fn mounted(&self, count: u64) {
            let volumes: Vec<_> = (0..count)
                .map(|i| {
                    json!({"persistentVolumeClaim": {
                        "claimName": format!("wfloor-nm-{i:02}")
                    }})
                })
                .collect();
            // Mounts by every live pod count, regardless of its owner label or readiness.
            let pods = json!({"items": [{
                "metadata": {"labels": {"wicked.dev/owner": "other"}},
                "status": {"phase": "Pending"}, "spec": {"volumes": volumes}
            }]});
            std::fs::write(self.dir.join("pods.json"), pods.to_string()).unwrap();
        }

        fn allocate(&self) -> Result<(), String> {
            self.place.claim("wfloor-nm-new", "16Gi")
        }

        fn deleted(&self) -> Vec<String> {
            std::fs::read_to_string(self.dir.join("deleted"))
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect()
        }
    }

    impl Drop for Claims {
        fn drop(&mut self) {
            forget_namespace(&self.place.ns);
            std::fs::remove_dir_all(&self.dir).unwrap();
        }
    }

    #[test]
    fn nm_at_bound_evicts_lru_idle_claim_before_creating_and_forgets_fill() {
        let claims = Claims::new(MAX_DEPENDENCY_CLAIMS);
        for i in 0..MAX_DEPENDENCY_CLAIMS {
            mark_filled(&format!("{}/wfloor-nm-{i:02}", claims.place.ns));
        }
        // A fill hit refreshes claim 00, making 01 the least recently used.
        let filler = Filler {
            place: &claims.place,
            tag: "image",
            floor_image: "floor",
            memory: "6g",
            git_dir: Path::new("unused.git"),
        };
        assert!(matches!(
            filler.fill_nm("tree", &[], "", "wfloor-nm-00", &[], None),
            Ok(Fill::Hit)
        ));
        claims.allocate().unwrap();
        assert_eq!(claims.deleted(), ["wfloor-nm-01"]);
        assert!(!filled(&format!("{}/wfloor-nm-01", claims.place.ns)));
        let calls = std::fs::read_to_string(claims.dir.join("calls")).unwrap();
        assert!(calls.contains("wicked.dev/owner=me"), "{calls}");
        assert!(calls.find("delete pvc").unwrap() < calls.find("apply").unwrap());
        let applied = std::fs::read_to_string(claims.dir.join("applied.json")).unwrap();
        assert!(applied.contains("wfloor-nm-new"), "{applied}");
    }

    #[test]
    fn nm_mounted_by_live_pod_is_never_evicted() {
        let claims = Claims::new(MAX_DEPENDENCY_CLAIMS);
        claims.mounted(1);
        claims.allocate().unwrap();
        assert_eq!(claims.deleted(), ["wfloor-nm-01"]);
    }

    #[test]
    fn nm_pending_mount_allows_another_mount_and_allocation_without_eviction() {
        let claims = Claims::new(MAX_DEPENDENCY_CLAIMS);
        let mount = dependency_mounts(&claims.place.kube, &claims.place.ns, ["wfloor-nm-00"])
            .unwrap()
            .unwrap();
        // No pod is visible yet. Both operations must finish while the first guard lives.
        let result = std::thread::scope(|scope| {
            let (tx, rx) = std::sync::mpsc::channel();
            let claims = &claims;
            let worker = scope.spawn(move || {
                let result =
                    dependency_mounts(&claims.place.kube, &claims.place.ns, ["wfloor-nm-00"])
                        .and_then(|second| {
                            drop(second);
                            claims.allocate()
                        });
                tx.send(result).unwrap();
            });
            let result = rx.recv_timeout(Duration::from_secs(2));
            // Release before joining even on timeout, so a lock regression fails cleanly.
            drop(mount);
            worker.join().unwrap();
            result
        });
        result
            .expect("pending mount blocked namespace admission")
            .unwrap();
        assert_eq!(claims.deleted(), ["wfloor-nm-01"]);
    }

    #[test]
    fn nm_pending_mount_counts_last_until_the_final_guard_drops() {
        let claims = Claims::new(MAX_DEPENDENCY_CLAIMS);
        let first = dependency_mounts(&claims.place.kube, &claims.place.ns, ["wfloor-nm-00"])
            .unwrap()
            .unwrap();
        let second = dependency_mounts(&claims.place.kube, &claims.place.ns, ["wfloor-nm-00"])
            .unwrap()
            .unwrap();
        drop(first);
        claims.allocate().unwrap();
        assert_eq!(claims.deleted(), ["wfloor-nm-01"]);
        // A failed pod start drops its guard without ever calling mounted().
        drop(second);
        claims.allocate().unwrap();
        assert_eq!(claims.deleted(), ["wfloor-nm-01", "wfloor-nm-00"]);
    }

    #[test]
    fn nm_mount_completing_during_pod_inventory_is_still_protected() {
        let claims = Claims::new(MAX_DEPENDENCY_CLAIMS);
        let mount = dependency_mounts(&claims.place.kube, &claims.place.ns, ["wfloor-nm-00"])
            .unwrap()
            .unwrap();
        let pause = claims.dir.join("pause-pod-list");
        std::fs::write(&pause, "").unwrap();
        let listed = std::thread::scope(|scope| {
            let worker = scope.spawn(|| claims.allocate());
            let listed = claims.dir.join("pods-listed");
            let deadline = Instant::now() + Duration::from_secs(2);
            while !listed.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            let listed = listed.exists();
            // Complete the mount after the API captured an empty pod list, but before
            // eviction receives that stale reply. Release both barriers even on timeout.
            mount.mounted();
            drop(mount);
            std::fs::remove_file(&pause).unwrap();
            worker.join().unwrap().unwrap();
            listed
        });
        assert!(listed, "pending mount blocked the pod inventory");
        assert_eq!(claims.deleted(), ["wfloor-nm-01"]);
    }

    #[test]
    fn nm_all_claims_pending_refuses_until_the_mount_guard_drops() {
        let claims = Claims::new(MAX_DEPENDENCY_CLAIMS);
        let names: Vec<_> = (0..MAX_DEPENDENCY_CLAIMS)
            .map(|i| format!("wfloor-nm-{i:02}"))
            .collect();
        let mount = dependency_mounts(
            &claims.place.kube,
            &claims.place.ns,
            names.iter().map(String::as_str),
        )
        .unwrap()
        .unwrap();
        let error = claims.allocate().unwrap_err();
        assert!(error.starts_with("admission_pending:"), "{error}");
        assert!(claims.deleted().is_empty());
        assert!(!claims.dir.join("applied.json").exists());
        drop(mount);
        claims.allocate().unwrap();
        assert_eq!(claims.deleted(), ["wfloor-nm-00"]);
    }

    #[test]
    fn nm_invalid_mount_claim_leaves_no_pending_counts() {
        let claims = Claims::new(MAX_DEPENDENCY_CLAIMS);
        for metadata in [
            json!({"labels": {"wicked.dev/owner": "other"}}),
            json!({"labels": {"wicked.dev/owner": "me"},
                "deletionTimestamp": "2026-11-21T00:00:00Z"}),
        ] {
            std::fs::write(
                claims.dir.join("wfloor-nm-invalid.json"),
                json!({"metadata": metadata}).to_string(),
            )
            .unwrap();
            let result = dependency_mounts(
                &claims.place.kube,
                &claims.place.ns,
                ["wfloor-nm-00", "wfloor-nm-invalid"],
            );
            let Err(error) = result else {
                panic!("an invalid claim was admitted");
            };
            assert!(error.starts_with("admission_pending:"), "{error}");
        }
        claims.allocate().unwrap();
        assert_eq!(claims.deleted(), ["wfloor-nm-00"]);
    }

    #[test]
    fn nm_in_flight_fill_is_never_evicted() {
        let claims = Claims::new(MAX_DEPENDENCY_CLAIMS);
        let _fill = lock_volume(&format!("{}-wfloor-nm-00", claims.place.ns)).unwrap();
        claims.allocate().unwrap();
        assert_eq!(claims.deleted(), ["wfloor-nm-01"]);
    }

    #[test]
    fn nm_all_claims_in_use_refuses_as_admission_pending_without_creating() {
        let claims = Claims::new(MAX_DEPENDENCY_CLAIMS);
        claims.mounted(MAX_DEPENDENCY_CLAIMS);
        let error = claims.allocate().unwrap_err();
        assert!(error.starts_with("admission_pending:"), "{error}");
        assert!(claims.deleted().is_empty());
        assert!(!claims.dir.join("applied.json").exists());
    }

    #[test]
    fn nm_upgraded_namespace_evicts_to_bound_including_new_allocation() {
        let count = MAX_DEPENDENCY_CLAIMS + 3;
        let claims = Claims::new(count);
        claims.allocate().unwrap();
        assert_eq!(
            claims.deleted(),
            [
                "wfloor-nm-00",
                "wfloor-nm-01",
                "wfloor-nm-02",
                "wfloor-nm-03"
            ]
        );
        assert_eq!(
            count - claims.deleted().len() as u64 + 1,
            MAX_DEPENDENCY_CLAIMS
        );
    }

    #[test]
    fn nm_unknown_last_use_is_older_than_a_recorded_fill() {
        let claims = Claims::new(MAX_DEPENDENCY_CLAIMS);
        for i in 0..MAX_DEPENDENCY_CLAIMS - 1 {
            mark_filled(&format!("{}/wfloor-nm-{i:02}", claims.place.ns));
        }
        claims.allocate().unwrap();
        assert_eq!(claims.deleted(), ["wfloor-nm-31"]);
    }

    #[test]
    fn nm_mount_refreshes_last_use_after_the_pod_finishes() {
        let claims = Claims::new(MAX_DEPENDENCY_CLAIMS);
        for i in 0..MAX_DEPENDENCY_CLAIMS {
            mark_filled(&format!("{}/wfloor-nm-{i:02}", claims.place.ns));
        }
        let mount = dependency_mounts(&claims.place.kube, &claims.place.ns, ["wfloor-nm-00"])
            .unwrap()
            .unwrap();
        mount.mounted();
        drop(mount);
        claims.allocate().unwrap();
        assert_eq!(claims.deleted(), ["wfloor-nm-01"]);
    }

    #[test]
    fn nm_existing_claim_at_bound_needs_no_free_slot() {
        let claims = Claims::new(MAX_DEPENDENCY_CLAIMS);
        claims.mounted(MAX_DEPENDENCY_CLAIMS);
        claims.place.claim("wfloor-nm-00", "16Gi").unwrap();
        assert!(claims.deleted().is_empty());
        assert!(claims.dir.join("applied.json").exists());
    }

    #[test]
    fn nm_upgraded_namespace_reusing_a_claim_evicts_only_the_excess() {
        let claims = Claims::new(MAX_DEPENDENCY_CLAIMS + 3);
        claims.place.claim("wfloor-nm-00", "16Gi").unwrap();
        assert_eq!(
            claims.deleted(),
            ["wfloor-nm-01", "wfloor-nm-02", "wfloor-nm-03"]
        );
    }
}

#[test]
fn the_floor_image_trusts_both_copied_sides_in_system_git_config() {
    for dir in ["/work/head", "/work/base"] {
        assert!(DOCKERFILE.contains(&format!("git config --system --add safe.directory {dir}")));
    }
}

#[test]
fn host_git_disables_transports_lazy_fetch_hooks_and_host_configuration() {
    let c = git_cmd(Path::new("pinned.git"), &["rev-parse", "HEAD"]);
    let args: Vec<_> = c.get_args().map(|a| a.to_str().unwrap()).collect();
    for setting in [
        "core.hooksPath=/dev/null",
        "core.fsmonitor=false",
        "protocol.allow=never",
    ] {
        assert!(args.windows(2).any(|a| a == ["-c", setting]));
    }
    let env: std::collections::BTreeMap<_, _> = c.get_envs().collect();
    for (key, value) in [
        ("GIT_NO_LAZY_FETCH", "1"),
        ("GIT_ALLOW_PROTOCOL", "none"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_OPTIONAL_LOCKS", "0"),
    ] {
        assert_eq!(
            env.get(std::ffi::OsStr::new(key)),
            Some(&Some(std::ffi::OsStr::new(value)))
        );
    }
}

#[test]
fn the_runner_switch_reads_auto_container_and_sandbox_and_refuses_a_typo() {
    assert_eq!(mode_from(None), Ok(Mode::Auto));
    assert_eq!(mode_from(Some(" ")), Ok(Mode::Auto));
    assert_eq!(mode_from(Some("auto")), Ok(Mode::Auto));
    assert_eq!(mode_from(Some("container")), Ok(Mode::Container));
    assert_eq!(mode_from(Some("sandbox")), Ok(Mode::Sandbox));
    assert!(mode_from(Some("contianer"))
        .unwrap_err()
        .contains(RUNNER_ENV));
}

#[test]
fn the_memory_cap_sizes_the_cargo_jobs_one_per_two_gigabytes() {
    assert_eq!(memory_and_jobs(None, 8).unwrap(), ("6g".into(), 6 << 30, 3));
    assert_eq!(memory_and_jobs(Some("8g"), 8).unwrap().2, 4);
    assert_eq!(memory_and_jobs(Some("3072m"), 8).unwrap().2, 1);
    assert_eq!(
        memory_and_jobs(Some("24g"), 4).unwrap().2,
        4,
        "never past the VM's CPUs"
    );
    assert!(memory_and_jobs(Some("512m"), 8).is_err());
    assert!(memory_and_jobs(Some("6x"), 8).is_err());
}

#[test]
fn a_node_modules_volume_is_keyed_by_every_install_input() {
    let a = nm_volume("img:1", "", b"lock-a", b"in", &[]);
    assert_eq!(a, nm_volume("img:1", "", b"lock-a", b"in", &[]));
    assert_ne!(a, nm_volume("img:1", "", b"lock-b", b"in", &[]));
    assert_ne!(a, nm_volume("img:2", "", b"lock-a", b"in", &[]));
    assert_ne!(a, nm_volume("img:1", "pkg", b"lock-a", b"in", &[]));
    assert_ne!(a, nm_volume("img:1", "", b"lock-a", b"other", &[]));
    // (core#1393) A volume whose addons were built is never the one without.
    assert_ne!(
        a,
        nm_volume("img:1", "", b"lock-a", b"in", &["better-sqlite3"])
    );
    assert!(a.starts_with("wfloor-nm-") && a.len() == "wfloor-nm-".len() + 16);
}

/// (xreview) A head whose lockfile matches the base's but whose manifests, npm configuration or
/// local `file:` package differ never shares the base's node_modules.
#[test]
fn the_install_inputs_hold_every_manifest_npmrc_and_a_local_package_s_tree() {
    let e = |p: &str, o: &str| Entry {
        mode: 0o100644,
        oid: o.into(),
        path: p.into(),
    };
    let base = vec![
        e("package.json", "1"),
        e("packages/a/package.json", "2"),
        e(".npmrc", "3"),
        e("src/index.ts", "4"),
    ];
    let lock = br#"{"packages":{"node_modules/x":{"resolved":"https://registry/x.tgz"}}}"#;
    let inputs = npm_inputs(&base, lock, "tree-1");
    // A source file is not an install input; a manifest and an .npmrc are.
    let mut src = base.clone();
    src[3].oid = "9".into();
    assert_eq!(npm_inputs(&src, lock, "tree-2"), inputs);
    let mut member = base.clone();
    member[1].oid = "9".into();
    assert_ne!(npm_inputs(&member, lock, "tree-1"), inputs);
    let mut rc = base.clone();
    rc[2].oid = "9".into();
    assert_ne!(npm_inputs(&rc, lock, "tree-1"), inputs);
    // (xreview) Read structurally: any JSON spelling, and a v1 `version: file:` too.
    assert!(installs_local_bytes(
        br#"{"packages":{"x":{"resolved" : "file:vendor/dep"}}}"#
    ));
    assert!(installs_local_bytes(
        br#"{"dependencies":{"x":{"version":"file:../x"}}}"#
    ));
    assert!(!installs_local_bytes(
        br#"{"packages":{"x":{"resolved":"https://r/x.tgz"}}}"#
    ));
    assert!(
        installs_local_bytes(b"not json"),
        "unknown is assumed local"
    );
    // A local `file:` package's bytes are the tree's: the tree is an input then.
    let local = br#"{"packages":{"node_modules/dep":{"resolved": "file:vendor/dep"}}}"#;
    assert_ne!(
        npm_inputs(&base, local, "tree-1"),
        npm_inputs(&base, local, "tree-2")
    );
}

/// (xreview) A fetch marker holds every manifest: a head that changes only a `Cargo.toml` (a
/// feature, a `[patch]`) is fetched again.
#[test]
fn the_cargo_fetch_inputs_hold_every_manifest() {
    let e = |p: &str, o: &str| Entry {
        mode: 0o100644,
        oid: o.into(),
        path: p.into(),
    };
    let a = cargo_inputs(
        &[
            e("Cargo.toml", "1"),
            e("crates/x/Cargo.toml", "2"),
            e("src/lib.rs", "3"),
        ],
        "t1",
    );
    let b = cargo_inputs(
        &[
            e("Cargo.toml", "1"),
            e("crates/x/Cargo.toml", "9"),
            e("src/lib.rs", "3"),
        ],
        "t1",
    );
    let c = cargo_inputs(
        &[
            e("Cargo.toml", "1"),
            e("crates/x/Cargo.toml", "2"),
            e("src/lib.rs", "8"),
        ],
        "t2",
    );
    assert_ne!(a, b);
    assert_eq!(a, c, "a source file is not a fetch input");
    // (xreview round 4) A linked manifest puts the tree in the marker.
    let mut l = e("Cargo.lock", "5");
    l.mode = 0o120000;
    assert_ne!(cargo_inputs(&[l.clone()], "t1"), cargo_inputs(&[l], "t2"));
}

/// (xreview) The cargo fetch's copy has no `.cargo` configuration (a `build.rustc` there would
/// run with the network and the shared cargo home) and no toolchain file.
#[test]
fn the_cargo_fetch_copy_leaves_out_cargo_configuration() {
    let e = |p: &str| Entry {
        mode: 0o100644,
        oid: "1".into(),
        path: p.into(),
    };
    let kept: Vec<String> = cargo_fill_entries(&[
        e("Cargo.toml"),
        e("Cargo.lock"),
        e(".cargo/config.toml"),
        e("crates/x/.cargo/config"),
        e("rust-toolchain.toml"),
        e("src/lib.rs"),
    ])
    .into_iter()
    .map(|e| e.path)
    .collect();
    assert_eq!(kept, vec!["Cargo.toml", "Cargo.lock", "src/lib.rs"]);
}

#[test]
fn a_nested_package_s_mount_point_parents_are_listed_outermost_first() {
    let m = |dir: &str| NmMount {
        dir: dir.into(),
        volume: "v".into(),
        failed: None,
        native: Vec::new(),
        resolved_lock: None,
    };
    assert_eq!(
        nested_parents(
            "/work/head",
            &[m(""), m("crates/core-ts"), m("crates/other")]
        ),
        vec![
            "/work/head/crates",
            "/work/head/crates/core-ts",
            "/work/head/crates/other"
        ]
    );
    assert!(nested_parents("/work/head", &[m("")]).is_empty());
}

#[test]
fn a_target_volume_is_per_run_leaf_and_side() {
    let l = Path::new("/c/repo-checks/r/run-a");
    assert_ne!(target_volume(l, Tree::Head), target_volume(l, Tree::Base));
    assert_ne!(
        target_volume(l, Tree::Head),
        target_volume(Path::new("/c/repo-checks/r/run-b"), Tree::Head)
    );
}

#[test]
fn only_an_npm_ci_install_can_be_filled_from_a_lockfile() {
    let c = |argv: &[&str]| RepoCheck {
        name: "install".into(),
        argv: argv.iter().map(|s| s.to_string()).collect(),
        source: String::new(),
        timeout_s: None,
        dir: String::new(),
    };
    assert!(npm_ci(&c(&["npm", "ci", "--ignore-scripts"])).is_some());
    assert!(npm_ci(&c(&["npm", "install", "--ignore-scripts"])).is_none());
    assert!(npm_ci(&c(&["pnpm", "install", "--frozen-lockfile"])).is_none());
}

#[test]
fn ls_tree_records_keep_blobs_and_links_skip_submodules_and_refuse_escapes() {
    let raw = b"100644 blob aaa\tsrc/a.rs\x00100755 blob bbb\tbin/run\x00120000 blob ccc\tlink\x00160000 commit ddd\tvendor/sub\x00";
    let e = parse_ls_tree(raw).unwrap();
    assert_eq!(e.len(), 3);
    assert_eq!(e[1].mode, 0o100755);
    assert_eq!(e[2].mode, 0o120000);
    assert!(parse_ls_tree(b"100644 blob aaa\t../x\0").is_err());
    assert!(parse_ls_tree(b"100644 blob aaa\t/etc/x\0").is_err());
    // (xreview) A newline in a path would forge a PAX record in the copy: refused.
    assert!(parse_ls_tree(b"100644 blob aaa\tx\n27 path=/wicked/vol/evil\0").is_err());
}

/// (xreview round 3) A git dependency (whose `prepare` npm runs even with scripts off) is found
/// in any lockfile spelling; a registry one is not.
#[test]
fn a_git_dependency_is_found_in_the_lockfile() {
    assert!(git_dependency(
        br#"{"packages":{"node_modules/x":{"resolved":"git+ssh://git@github.com/a/x.git#abc"}}}"#
    )
    .is_some());
    assert!(git_dependency(br#"{"dependencies":{"x":{"version":"github:a/x#abc"}}}"#).is_some());
    // (xreview round 4) Any case, a gist, a byte-order mark, and an unparsable lockfile.
    assert!(git_dependency(br#"{"packages":{"x":{"resolved":"GIT+https://h/x.git"}}}"#).is_some());
    assert!(git_dependency(br#"{"packages":{"x":{"resolved":"gist:abc"}}}"#).is_some());
    let mut bom = vec![0xEF, 0xBB, 0xBF];
    bom.extend_from_slice(br#"{"packages":{"x":{"resolved":"git+ssh://h/x.git"}}}"#);
    assert!(git_dependency(&bom).is_some());
    assert!(git_dependency(b"{not json").is_some(), "fails closed");
    assert!(git_dependency(
        br#"{"packages":{"node_modules/x":{"resolved":"https://registry.npmjs.org/x/-/x-1.tgz"}}}"#
    )
    .is_none());
}

/// (xreview round 3) A linked npm input's bytes are its referent's: the whole tree joins the key.
#[test]
fn a_linked_npm_input_puts_the_tree_in_the_key() {
    let e = |p: &str, mode: u32| Entry {
        mode,
        oid: "1".into(),
        path: p.into(),
    };
    let lock = br#"{"packages":{}}"#;
    let plain = vec![e("package.json", 0o100644), e(".npmrc", 0o100644)];
    let linked = vec![e("package.json", 0o100644), e(".npmrc", 0o120000)];
    assert_eq!(
        npm_inputs(&plain, lock, "t1"),
        npm_inputs(&plain, lock, "t2")
    );
    assert_ne!(
        npm_inputs(&linked, lock, "t1"),
        npm_inputs(&linked, lock, "t2")
    );
}

/// (xreview round 3) A link target that is not UTF-8 is refused, never rewritten lossily.
#[test]
fn a_non_utf8_link_target_is_refused() {
    let mut out = Vec::new();
    assert!(tar_member(&mut out, "l", 0o120000, 1, b"target\xff").is_err());
}

/// (xreview) A link whose target holds a control character is refused, never written into a PAX
/// record.
#[test]
fn a_link_target_with_a_control_character_is_refused() {
    let mut out = Vec::new();
    let long = format!("{}\n27 path=/etc/x\n", "a".repeat(120));
    assert!(tar_member(&mut out, "l", 0o120000, 1, long.as_bytes()).is_err());
    assert!(tar_member(&mut out, "l", 0o120000, 1, b"ok/target").is_ok());
}

#[test]
fn an_unchanged_blob_keeps_its_mtime_and_a_changed_or_new_one_is_stamped_now() {
    let e = |p: &str, o: &str| Entry {
        mode: 0o100644,
        oid: o.into(),
        path: p.into(),
    };
    let first = Mtimes::default();
    // A changed file is stamped past the copy: later than any build an earlier copy ran, even in
    // the same second (xreview: whole-second stamps let cargo keep a stale artifact).
    let m = MTIME_MARGIN_S;
    let (t1, m1) = first.assign(&[e("a", "1"), e("b", "2")], 100);
    assert_eq!(t1, vec![100 + m, 100 + m]);
    let (t2, m2) = m1.assign(&[e("a", "1"), e("b", "3"), e("c", "4")], 100);
    assert_eq!(
        t2,
        vec![100 + m, 101 + m, 100 + m],
        "same second: changed b strictly later than the mtime its old bytes had"
    );
    let (t2, m2b) = m2.assign(&[e("a", "1"), e("b", "3"), e("c", "4")], 200);
    assert_eq!(t2, vec![100 + m, 101 + m, 100 + m], "unchanged: kept");
    // Reverting a file is a change too.
    let (t3, _) = m2b.assign(&[e("a", "1"), e("b", "2")], 300);
    assert_eq!(t3, vec![100 + m, 300 + m]);
    // A recorded time in the future (a clock step back) is never kept.
    let (t4, _) = m2b.assign(&[e("a", "1")], 50);
    assert_eq!(t4, vec![50 + m]);
}

/// The tar the engine writes extracts with the system `tar` to the same files, modes, links
/// and mtimes, long names included.
#[cfg(unix)]
#[test]
fn the_engine_written_tar_extracts_to_the_same_tree() {
    let root = std::env::temp_dir().join(format!("wfc-tar-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    struct Gone(PathBuf);
    impl Drop for Gone {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _gone = Gone(root.clone());
    let tar = root.join("t.tar");
    let long = format!("{}/file.txt", "d".repeat(120));
    let long_link = "x".repeat(150);
    {
        let mut f = std::fs::File::create(&tar).unwrap();
        tar_member(&mut f, "a.txt", 0o100644, 1_000_000, b"hello").unwrap();
        tar_member(&mut f, "bin/run", 0o100755, 1_000_001, b"#!/bin/sh\n").unwrap();
        tar_member(&mut f, "ln", 0o120000, 1_000_002, b"a.txt").unwrap();
        tar_member(&mut f, &long, 0o100644, 1_000_003, &vec![b'z'; 1300]).unwrap();
        tar_member(&mut f, "lnlong", 0o120000, 1_000_004, long_link.as_bytes()).unwrap();
        f.write_all(&[0u8; 1024]).unwrap();
    }
    let out = root.join("out");
    std::fs::create_dir(&out).unwrap();
    // spawn-audit: test-only — the system tar reads the engine's archive.
    let st = Command::new("tar")
        .hardened()
        .args(["-x", "-f"])
        .arg(&tar)
        .arg("-C")
        .arg(&out)
        .status()
        .unwrap();
    assert!(st.success());
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    assert_eq!(std::fs::read(out.join("a.txt")).unwrap(), b"hello");
    let m = std::fs::metadata(out.join("bin/run")).unwrap();
    assert_ne!(m.permissions().mode() & 0o111, 0, "executable bit kept");
    assert_eq!(
        std::fs::metadata(out.join("a.txt")).unwrap().mtime(),
        1_000_000
    );
    assert_eq!(
        std::fs::read_link(out.join("ln")).unwrap(),
        Path::new("a.txt")
    );
    assert_eq!(std::fs::read(out.join(&long)).unwrap().len(), 1300);
    assert_eq!(
        std::fs::read_link(out.join("lnlong")).unwrap(),
        Path::new(&long_link)
    );
}

#[cfg(unix)]
mod private_git {
    use super::*;

    struct Fixture {
        root: PathBuf,
        repo: PathBuf,
        git_dir: PathBuf,
        base: String,
        head_tree: String,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let mut c = git_cmd(&dir.join(".git"), &[]);
        c.args(["-c", "safe.directory=*"])
            .args(args)
            .current_dir(dir)
            .env("HOME", dir)
            .env("GIT_AUTHOR_NAME", "floor test")
            .env("GIT_AUTHOR_EMAIL", "test@wicked.invalid")
            .env("GIT_COMMITTER_NAME", "floor test")
            .env("GIT_COMMITTER_EMAIL", "test@wicked.invalid")
            .env("GIT_AUTHOR_DATE", "2000-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2000-01-01T00:00:00Z")
            .stdin(Stdio::null());
        let o = output_within(c, PROBE).expect("fixture git timed out");
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8(o.stdout).unwrap().trim().to_string()
    }

    fn assert_object_absent(dir: &Path, id: &str) {
        let mut c = git_cmd(&dir.join(".git"), &["cat-file", "-e", id]);
        c.current_dir(dir).stdin(Stdio::null());
        let o = output_within(c, PROBE).expect("cat-file timed out");
        assert!(!o.status.success(), "exported unrelated object {id}");
    }

    fn fixture() -> Fixture {
        let root = std::env::temp_dir().join(format!(
            "wicked-floor-git-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main", "--template="]);
        std::fs::write(repo.join("tracked.txt"), "older\n").unwrap();
        std::fs::write(repo.join("ancestor-only.txt"), "pre-base secret\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "older than base"]);
        git(&repo, &["rm", "-q", "ancestor-only.txt"]);
        std::fs::write(repo.join("tracked.txt"), "A\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "A"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["update-ref", "refs/remotes/origin/main", &base]);
        git(
            &repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        git(&repo, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(repo.join("committed.txt"), "B\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "B"]);
        std::fs::write(repo.join("tracked.txt"), "C\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "C"]);
        std::fs::write(repo.join("tracked.txt"), "uncommitted\n").unwrap();
        std::fs::write(repo.join("untracked-new.txt"), "new\n").unwrap();
        let git_dir = repo.join(".git");
        let head_tree = crate::worktree_guard::snapshot_through(&repo, &git_dir)
            .unwrap()
            .tree;
        Fixture {
            root,
            repo,
            git_dir,
            base,
            head_tree,
        }
    }

    fn extract(f: &Fixture, id: &str, files: Option<&GitFiles>, name: &str) -> PathBuf {
        let entries = ls_tree(&f.git_dir, id).unwrap();
        let mut archive = Vec::new();
        let held = write_side_tar(
            &f.git_dir,
            id,
            &entries,
            &vec![0; entries.len()],
            files,
            &mut archive,
        )
        .unwrap();
        assert_eq!(held.len(), entries.len());
        assert!(held.iter().all(|(p, _)| !p.starts_with(".git/")));
        extract_archive(f, name, &archive)
    }

    fn extract_archive(f: &Fixture, name: &str, archive: &[u8]) -> PathBuf {
        let out = f.root.join(name);
        std::fs::create_dir(&out).unwrap();
        // spawn-audit: test-only — extracts the exact floor copy-in stream into a private dir.
        let mut c = Command::new("tar");
        c.hardened().args(["-x", "-f", "-", "-C"]).arg(&out);
        let result = run_fed(c, PROBE, |w| {
            w.write_all(archive).map_err(|e| e.to_string())
        })
        .unwrap();
        assert!(
            result.status.is_some_and(|s| s.success()),
            "{}",
            tail(&result.err, 6)
        );
        result.fed.unwrap();
        out
    }

    #[test]
    fn the_pod_copy_in_matches_a_checkout_byte_for_byte() {
        use sha2::{Digest, Sha256};

        if !crate::repo_checks::git_has_attr_source() {
            eprintln!("SKIP: this git has no --attr-source (< 2.40); the floor writes raw blobs");
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "wicked-floor-eol-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        // Own the directory before any assertion, so failures also clean up the fixture.
        let mut f = Fixture {
            git_dir: repo.join(".git"),
            root,
            repo,
            base: String::new(),
            head_tree: String::new(),
        };
        git(&f.repo, &["init", "-q", "-b", "main", "--template="]);
        git(&f.repo, &["config", "core.autocrlf", "false"]);
        std::fs::write(
            f.repo.join(".gitattributes"),
            "*.cmd text eol=crlf filter=evil\n*.bin binary\n",
        )
        .unwrap();
        std::fs::write(f.repo.join("run.cmd"), b"echo ok\n").unwrap();
        std::fs::create_dir(f.repo.join("sub")).unwrap();
        std::fs::write(f.repo.join("sub/b.cmd"), b"a\nb\n").unwrap();
        std::fs::write(f.repo.join("plain.txt"), b"keep\n").unwrap();
        let binary = b"\x00\x01\r\nraw\n\xff";
        std::fs::write(f.repo.join("data.bin"), binary).unwrap();
        std::os::unix::fs::symlink("run.cmd", f.repo.join("link.cmd")).unwrap();
        git(&f.repo, &["add", "-A"]);
        git(&f.repo, &["commit", "-q", "-m", "checkout conversion"]);
        f.base = git(&f.repo, &["rev-parse", "HEAD"]);
        f.head_tree = git(&f.repo, &["rev-parse", "HEAD^{tree}"]);
        assert_eq!(
            read_blob(&f.git_dir, &f.base, "run.cmd").unwrap(),
            b"echo ok\n"
        );
        assert_eq!(read_blob(&f.git_dir, &f.base, "data.bin").unwrap(), binary);

        // Build the reference before configuring the driver: an unconfigured filter is ignored.
        let checkout = f.root.join("checkout");
        git(
            &f.repo,
            &[
                "worktree",
                "add",
                "--detach",
                checkout.to_str().unwrap(),
                &f.base,
            ],
        );
        assert_eq!(
            std::fs::read(checkout.join("run.cmd")).unwrap(),
            b"echo ok\r\n"
        );
        assert_eq!(
            std::fs::read(checkout.join("sub/b.cmd")).unwrap(),
            b"a\r\nb\r\n"
        );
        assert_eq!(
            std::fs::read(checkout.join("plain.txt")).unwrap(),
            b"keep\n"
        );
        assert_eq!(std::fs::read(checkout.join("data.bin")).unwrap(), binary);

        let marker = f.root.join("evil-filter-ran");
        let smudge = format!(
            "touch '{}'; exit 1",
            marker.to_str().unwrap().replace('\'', "'\\''")
        );
        git(&f.repo, &["config", "filter.evil.smudge", &smudge]);
        git(&f.repo, &["config", "filter.evil.required", "true"]);

        // Neither writer may consult the source worktree's uncommitted attributes.
        std::fs::write(f.repo.join(".gitattributes"), "*.cmd -text\n").unwrap();
        for (side, id) in [("commit", &f.base), ("tree", &f.head_tree)] {
            let entries = ls_tree(&f.git_dir, id).unwrap();
            let times = vec![0; entries.len()];
            for fill in [false, true] {
                let mut archive = Vec::new();
                let held = if fill {
                    write_tree_tar(&f.git_dir, id, &entries, &times, &mut archive)
                } else {
                    write_side_tar(&f.git_dir, id, &entries, &times, None, &mut archive)
                }
                .unwrap();
                assert!(!marker.exists(), "a repository filter driver ran");
                let out = extract_archive(&f, &format!("{side}-{fill}"), &archive);
                assert_eq!(held.len(), entries.len());
                for ((path, expect), entry) in held.iter().zip(&entries) {
                    assert_eq!(path, &entry.path, "hold order must match ls-tree");
                    if entry.is_link() {
                        assert_eq!(
                            std::fs::read_link(out.join(path)).unwrap(),
                            Path::new("run.cmd")
                        );
                        assert_eq!(expect, &Expect::Link("run.cmd".into()));
                    } else {
                        let expected = std::fs::read(checkout.join(path)).unwrap();
                        assert_eq!(std::fs::read(out.join(path)).unwrap(), expected, "{path}");
                        let digest: String = Sha256::digest(&expected)
                            .iter()
                            .map(|b| format!("{b:02x}"))
                            .collect();
                        assert_eq!(expect, &Expect::File(digest, entry.mode & 0o111 != 0));
                    }
                }
            }
        }
    }

    #[test]
    fn floor_git_head_snapshot_survives_removing_the_source() {
        let f = fixture();
        let pinned_head = git(&f.repo, &["rev-parse", "HEAD"]);
        let intermediate_blob = git(&f.repo, &["rev-parse", "HEAD:tracked.txt"]);
        let older_blob = git(
            &f.repo,
            &["rev-parse", &format!("{}^:ancestor-only.txt", f.base)],
        );
        let files = floor_git(&f.git_dir, &f.head_tree, Tree::Head, Some(&f.base)).unwrap();
        let again = floor_git(&f.git_dir, &f.head_tree, Tree::Head, Some(&f.base)).unwrap();
        let file = |files: &GitFiles, rel: &str| {
            files.iter().find(|(p, _, _)| p == rel).unwrap().2.clone()
        };
        assert_eq!(
            file(&files, "refs/heads/feature"),
            file(&again, "refs/heads/feature")
        );
        let out = extract(&f, &f.head_tree, Some(&files), "head");
        std::fs::remove_dir_all(&f.repo).unwrap();
        assert_eq!(
            git(&out, &["ls-files"]),
            "committed.txt\ntracked.txt\nuntracked-new.txt"
        );
        assert_eq!(git(&out, &["merge-base", "HEAD", "origin/main"]), f.base);
        assert_eq!(
            git(&out, &["symbolic-ref", "refs/remotes/origin/HEAD"]),
            "refs/remotes/origin/main"
        );
        assert_eq!(
            git(&out, &["diff", "--name-only", &f.base]),
            "committed.txt\ntracked.txt\nuntracked-new.txt"
        );
        assert_eq!(
            git(&out, &["show", &format!("{}:tracked.txt", f.base)]),
            "A"
        );
        assert_eq!(git(&out, &["status", "--porcelain"]), "");
        assert_eq!(git(&out, &["rev-parse", "--abbrev-ref", "HEAD"]), "feature");
        let head = git(&out, &["rev-parse", "HEAD"]);
        assert_eq!(
            git(&out, &["rev-list", "HEAD"]),
            format!("{head}\n{}", f.base)
        );
        assert_eq!(
            git(&out, &["log", "--format=%s", "-1"]),
            "wicked floor snapshot"
        );
        assert_eq!(
            std::fs::read_to_string(out.join(".git/shallow")).unwrap(),
            format!("{}\n", f.base)
        );
        for id in [&pinned_head, &intermediate_blob, &older_blob] {
            assert_object_absent(&out, id);
        }
        assert!(!out.join(".git/objects/info/alternates").exists());
        assert!(!out.join(".git/hooks").exists());
        for dir in [
            "refs",
            "refs/heads",
            "refs/tags",
            "objects",
            "objects/info",
            "objects/pack",
        ] {
            assert!(out.join(".git").join(dir).is_dir(), "missing {dir}");
        }
    }

    #[test]
    fn floor_git_base_has_the_base_commit_and_index() {
        let f = fixture();
        let files = floor_git(&f.git_dir, &f.base, Tree::Base, Some(&f.base)).unwrap();
        let out = extract(&f, &f.base, Some(&files), "base");
        std::fs::remove_dir_all(&f.repo).unwrap();
        assert_eq!(git(&out, &["rev-parse", "HEAD"]), f.base);
        assert_eq!(git(&out, &["ls-files"]), "tracked.txt");
        assert_eq!(git(&out, &["status", "--porcelain"]), "");
        assert_eq!(git(&out, &["rev-list", "HEAD"]), f.base);
        assert_eq!(
            std::fs::read_to_string(out.join(".git/shallow")).unwrap(),
            format!("{}\n", f.base)
        );
    }

    #[test]
    fn floor_git_plain_git_discovers_the_copy_from_a_subdirectory() {
        let f = fixture();
        std::fs::create_dir(f.repo.join("nested")).unwrap();
        std::fs::write(f.repo.join("nested/from-subdir.txt"), "nested\n").unwrap();
        let tree = crate::worktree_guard::snapshot_through(&f.repo, &f.git_dir)
            .unwrap()
            .tree;
        let files = floor_git(&f.git_dir, &tree, Tree::Head, Some(&f.base)).unwrap();
        let out = extract(&f, &tree, Some(&files), "plain");
        std::fs::remove_dir_all(&f.repo).unwrap();
        let plain = |args: &[&str]| {
            // spawn-audit: test-only — ordinary discovery, no GIT_DIR or safe.directory override.
            let mut c = Command::new("git");
            c.hardened()
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", &out)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .current_dir(out.join("nested"))
                .args(args)
                .stdin(Stdio::null());
            let o = output_within(c, PROBE).expect("plain git timed out");
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
            String::from_utf8(o.stdout).unwrap().trim().to_string()
        };
        assert_eq!(plain(&["ls-files"]), "from-subdir.txt");
        assert_eq!(plain(&["merge-base", "HEAD", "origin/main"]), f.base);
    }

    #[test]
    fn floor_git_diverged_head_uses_the_base_without_exporting_the_common_ancestor() {
        let f = fixture();
        let ancestor = git(&f.repo, &["rev-parse", &format!("{}^", f.base)]);
        let blob = git(
            &f.repo,
            &["rev-parse", &format!("{ancestor}:ancestor-only.txt")],
        );
        git(&f.repo, &["clean", "-fd"]);
        git(
            &f.repo,
            &["checkout", "-q", "-f", "-B", "feature", &ancestor],
        );
        git(&f.repo, &["rm", "-q", "ancestor-only.txt"]);
        std::fs::write(f.repo.join("tracked.txt"), "diverged\n").unwrap();
        git(&f.repo, &["add", "-A"]);
        git(&f.repo, &["commit", "-q", "-m", "sibling of base"]);
        assert_eq!(git(&f.repo, &["merge-base", "HEAD", &f.base]), ancestor);
        let pinned_head = git(&f.repo, &["rev-parse", "HEAD"]);
        let tree = git(&f.repo, &["rev-parse", "HEAD^{tree}"]);
        let files = floor_git(&f.git_dir, &tree, Tree::Head, Some(&f.base)).unwrap();
        let out = extract(&f, &tree, Some(&files), "diverged");
        std::fs::remove_dir_all(&f.repo).unwrap();
        assert_eq!(git(&out, &["merge-base", "HEAD", "origin/main"]), f.base);
        assert_eq!(git(&out, &["rev-list", "--count", "HEAD"]), "2");
        assert_eq!(
            git(&out, &["show", &format!("{}:tracked.txt", f.base)]),
            "A"
        );
        for id in [&ancestor, &blob, &pinned_head] {
            assert_object_absent(&out, id);
        }
    }

    #[test]
    fn floor_git_alternates_chain_does_not_export_an_unrelated_blob() {
        let f = fixture();
        let other = f.root.join("other");
        std::fs::create_dir(&other).unwrap();
        git(&other, &["init", "-q", "--template="]);
        std::fs::write(other.join("unrelated.txt"), "alternate-only secret\n").unwrap();
        let blob = git(&other, &["hash-object", "-w", "unrelated.txt"]);
        std::fs::write(
            f.git_dir.join("objects/info/alternates"),
            format!("{}\n", other.join(".git/objects").display()),
        )
        .unwrap();
        git(&f.repo, &["cat-file", "-e", &blob]);
        let files = floor_git(&f.git_dir, &f.head_tree, Tree::Head, Some(&f.base)).unwrap();
        let out = extract(&f, &f.head_tree, Some(&files), "alternates-chain");
        std::fs::remove_dir_all(&f.repo).unwrap();
        std::fs::remove_dir_all(&other).unwrap();
        assert_eq!(git(&out, &["merge-base", "HEAD", "origin/main"]), f.base);
        assert_object_absent(&out, &blob);
        assert!(!out.join(".git/objects/info/alternates").exists());
    }

    #[test]
    fn the_copy_in_writer_refuses_only_exact_dot_git_components() {
        let f = fixture();
        let oid = git(&f.repo, &["rev-parse", "HEAD:tracked.txt"]);
        for path in [".git", ".git/config", "nested/.git/HEAD"] {
            let entries = vec![Entry {
                mode: 0o100644,
                oid: oid.clone(),
                path: path.into(),
            }];
            assert!(write_side_tar(
                &f.git_dir,
                &f.head_tree,
                &entries,
                &[0],
                None,
                &mut Vec::new(),
            )
            .is_err());
        }
        for path in [
            "git~1/HEAD",
            "nested/GIT~1/config",
            ".GiT/config",
            "nested/.gitignore",
        ] {
            let entries = vec![Entry {
                mode: 0o100644,
                oid: oid.clone(),
                path: path.into(),
            }];
            let held = write_side_tar(
                &f.git_dir,
                &f.head_tree,
                &entries,
                &[0],
                None,
                &mut Vec::new(),
            )
            .unwrap();
            assert_eq!(held[0].0, path);
        }
    }

    #[test]
    fn floor_git_failure_still_copies_the_complete_tree() {
        let f = fixture();
        let missing = "0000000000000000000000000000000000000001";
        let error = floor_git(&f.git_dir, &f.head_tree, Tree::Head, Some(missing)).unwrap_err();
        assert!(error.starts_with("rev-parse: exit status: "), "{error}");
        assert!(
            !error.contains(missing),
            "only the step and exit status are reported"
        );
        let files = optional_floor_git(&f.git_dir, &f.head_tree, Tree::Head, Some(missing));
        assert!(files.is_none());
        let out = extract(&f, &f.head_tree, files.as_deref(), "without-git");
        assert!(!out.join(".git").exists());
        for name in ["committed.txt", "tracked.txt", "untracked-new.txt"] {
            assert_eq!(
                std::fs::read(out.join(name)).unwrap(),
                std::fs::read(f.repo.join(name)).unwrap()
            );
        }
    }

    #[test]
    fn floor_git_unborn_head_gets_a_parentless_snapshot_without_origin() {
        let f = fixture();
        git(&f.repo, &["symbolic-ref", "HEAD", "refs/heads/unborn"]);
        let files = floor_git(&f.git_dir, &f.head_tree, Tree::Head, None).unwrap();
        let out = extract(&f, &f.head_tree, Some(&files), "unborn");
        std::fs::remove_dir_all(&f.repo).unwrap();
        assert_eq!(git(&out, &["rev-list", "--count", "HEAD"]), "1");
        assert_eq!(git(&out, &["rev-parse", "--abbrev-ref", "HEAD"]), "unborn");
        assert_eq!(git(&out, &["for-each-ref", "refs/remotes"]), "");
        assert_eq!(git(&out, &["status", "--porcelain"]), "");
        assert!(!git(&out, &["cat-file", "-p", "HEAD"])
            .lines()
            .any(|l| l.starts_with("parent ")));
    }

    #[test]
    fn floor_git_without_a_run_base_ignores_the_pinned_history() {
        let f = fixture();
        let pinned_head = git(&f.repo, &["rev-parse", "HEAD"]);
        let files = floor_git(&f.git_dir, &f.head_tree, Tree::Head, None).unwrap();
        let out = extract(&f, &f.head_tree, Some(&files), "no-base");
        std::fs::remove_dir_all(&f.repo).unwrap();
        let head = git(&out, &["rev-parse", "HEAD"]);
        assert_eq!(git(&out, &["rev-list", "HEAD"]), head);
        assert_eq!(git(&out, &["for-each-ref", "refs/remotes"]), "");
        assert_eq!(
            std::fs::read_to_string(out.join(".git/shallow")).unwrap(),
            format!("{head}\n")
        );
        assert!(!git(&out, &["cat-file", "-p", "HEAD"])
            .lines()
            .any(|l| l.starts_with("parent ")));
        assert_object_absent(&out, &pinned_head);
    }

    #[test]
    fn floor_git_detached_head_gets_a_snapshot_and_defaults_to_origin_main() {
        let f = fixture();
        let head = git(&f.repo, &["rev-parse", "HEAD"]);
        let tree = git(&f.repo, &["rev-parse", "HEAD^{tree}"]);
        git(&f.repo, &["checkout", "-q", "--detach", &head]);
        git(
            &f.repo,
            &["update-ref", "--no-deref", "-d", "refs/remotes/origin/HEAD"],
        );
        let files = floor_git(&f.git_dir, &tree, Tree::Head, Some(&f.base)).unwrap();
        let out = extract(&f, &tree, Some(&files), "detached");
        std::fs::remove_dir_all(&f.repo).unwrap();
        assert_ne!(git(&out, &["rev-parse", "HEAD"]), head);
        assert_eq!(git(&out, &["rev-list", "--count", "HEAD"]), "2");
        assert_eq!(
            git(&out, &["log", "--format=%s", "-1"]),
            "wicked floor snapshot"
        );
        assert_eq!(
            git(&out, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "wicked-floor"
        );
        assert_eq!(git(&out, &["merge-base", "HEAD", "origin/main"]), f.base);
        assert_eq!(git(&out, &["status", "--porcelain"]), "");
    }

    #[test]
    fn floor_git_uses_the_pinned_common_dir_after_worktree_git_redirection() {
        let f = fixture();
        let linked = f.root.join("linked");
        git(
            &f.repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "linked",
                linked.to_str().unwrap(),
                "HEAD",
            ],
        );
        let pinned = crate::worktree_guard::pinned_git_dir(&linked, &f.repo).unwrap();
        std::fs::write(linked.join("tracked.txt"), "linked snapshot\n").unwrap();
        let snapshot = crate::worktree_guard::snapshot_through(&linked, &pinned).unwrap();
        std::fs::write(linked.join(".git"), "gitdir: missing-redirected-git\n").unwrap();
        git(
            &f.repo,
            &["update-ref", "refs/remotes/origin/trunk", &f.base],
        );
        git(
            &f.repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/trunk",
            ],
        );
        let files = floor_git(&pinned, &snapshot.tree, Tree::Head, Some(&f.base)).unwrap();
        let out = extract(&f, &snapshot.tree, Some(&files), "linked-copy");
        std::fs::remove_dir_all(&f.repo).unwrap();
        std::fs::remove_dir_all(&linked).unwrap();
        assert_eq!(git(&out, &["rev-parse", "--abbrev-ref", "HEAD"]), "linked");
        assert_eq!(git(&out, &["merge-base", "HEAD", "origin/trunk"]), f.base);
        assert_eq!(git(&out, &["status", "--porcelain"]), "");
    }
}

/// The fill pod's install is fixed, with every lifecycle script off (B-6 review: the Kubernetes
/// fill runs exactly this argv).
#[test]
fn the_fill_install_is_fixed_with_scripts_off() {
    assert_eq!(
        NPM_FILL,
        ["npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund"]
    );
    assert!(!NPM_FILL.iter().any(|a| a.contains("=false")));
}

#[test]
fn an_oom_kill_is_read_from_the_cgroup_events() {
    assert_eq!(
        oom_kills("low 0\nhigh 0\nmax 37\noom 1\noom_kill 2\noom_group_kill 0\n"),
        2
    );
    assert_eq!(oom_kills(""), 0);
}

#[test]
fn a_runtime_error_line_is_the_launcher_not_the_check() {
    assert!(launcher_failure("OCI runtime exec failed: exec failed: chdir", Some(127)).is_some());
    assert!(launcher_failure(
        "Error response from daemon: No such container: x",
        Some(126)
    )
    .is_some());
    assert!(launcher_failure("error[E0425]: cannot find value", Some(127)).is_none());
    // (xreview) The line alone is the check's to print: with the check's own exit code it is the
    // check's failure.
    assert!(launcher_failure("OCI runtime exec failed: forged", Some(1)).is_none());
    assert!(launcher_failure("Error response from daemon: forged", Some(101)).is_none());
}

/// `repoChecksEvaluated` says which floor ran (`floorRunner`), and a frame without one reads
/// as before the field.
#[test]
fn the_event_carries_which_floor_ran() {
    let frame = |runner: Option<FloorRunner>| {
        crate::event::CoreEvent::RepoChecksEvaluated {
            session: "s".into(),
            ord: 2,
            attempt: 0,
            passed: true,
            criterion: "c".into(),
            checks: Vec::new(),
            skipped: Vec::new(),
            sandbox_level: "sandboxed".into(),
            sandbox_error: None,
            detect_error: None,
            outcome: "passed".into(),
            floor: "creator".into(),
            claim: None,
            env: None,
            changed: Vec::new(),
            changed_truncated: false,
            reused_from: None,
            floor_runner: runner.map(Box::new),
        }
        .to_json()
    };
    assert!(frame(None).get("floorRunner").is_none());
    let c = frame(Some(FloorRunner {
        runner: "container".into(),
        memory_cap: Some("6g".into()),
        network: "none".into(),
        ..Default::default()
    }));
    assert_eq!(c["floorRunner"]["runner"], "container");
    assert_eq!(c["floorRunner"]["memoryCap"], "6g");
    assert_eq!(c["floorRunner"]["network"], "none");
    assert_eq!(c["floor"], "creator", "the stage keeps its own field");
    let h = frame(Some(FloorRunner::host(
        "sandboxed",
        &["sandbox-exec".into()],
        Some("the container runtime does not answer".into()),
    )));
    assert_eq!(h["floorRunner"]["runner"], "macos-sandbox");
    assert_eq!(
        h["floorRunner"]["fallbackReason"],
        "the container runtime does not answer"
    );
}

#[test]
fn the_host_record_names_the_launcher() {
    assert_eq!(
        FloorRunner::host("sandboxed", &["/usr/bin/sandbox-exec".into()], None).runner,
        "macos-sandbox"
    );
    assert_eq!(
        FloorRunner::host("sandboxed", &["bwrap".into()], None).runner,
        "linux-bwrap"
    );
    assert_eq!(FloorRunner::host("none", &[], None).runner, "none");
    let r = FloorRunner::host(
        "sandboxed",
        &["sandbox-exec".into()],
        Some("docker is down".into()),
    );
    assert_eq!(r.fallback_reason.as_deref(), Some("docker is down"));
    // (xreview) A refused runner ran nothing: `none`, never `container`.
    let refused = FloorRunner::refused("WICKED_FLOOR_RUNNER=container and no runtime".into());
    assert_eq!(refused.runner, "none");
    assert!(refused.fallback_reason.unwrap().contains("no runtime"));
}

#[test]
fn a_pax_record_counts_its_own_length() {
    let r = pax_record("path", "abc");
    let s = String::from_utf8(r.clone()).unwrap();
    let n: usize = s.split(' ').next().unwrap().parse().unwrap();
    assert_eq!(n, r.len());
    let r = pax_record("path", &"p".repeat(95));
    let s = String::from_utf8(r.clone()).unwrap();
    let n: usize = s.split(' ').next().unwrap().parse().unwrap();
    assert_eq!(n, r.len());
}

/// The container floor end to end, against the real runtime and image (opt-in: it needs a
/// container runtime and builds the checks image on first use, so CI's default suite leaves it to
/// this env switch; run it with `WICKED_TEST_CONTAINER_FLOOR=1 cargo test --lib
/// checks_container::tests::live::` with `WICKED_K8S_ADMIN_CONTEXT` set — one test). One fixture repository per case: a package with no
/// dependencies (its `npm ci` makes no node_modules), whose scripts are the checks.
#[cfg(unix)]
mod live {
    use super::super::{test_seam, Mode};
    use crate::repo_checks::{run_floor, FloorContext, FloorStage};
    use std::path::{Path, PathBuf};

    fn enabled(test: &str) -> bool {
        let on = std::env::var("WICKED_TEST_CONTAINER_FLOOR").is_ok_and(|v| v == "1");
        if !on {
            eprintln!(
                "SKIP {test}: set WICKED_TEST_CONTAINER_FLOOR=1 to run the live container floor"
            );
        }
        on
    }

    fn git(dir: &Path, args: &[&str]) {
        // spawn-audit: test-only — builds the fixture repository.
        let st = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?}");
    }

    /// A committed fixture repository whose package scripts are `scripts`; returns (dir, commit).
    fn fixture(name: &str, scripts: &[(&str, &str)], extra: &[(&str, &str)]) -> (PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("wfc-live-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let scripts: serde_json::Map<String, serde_json::Value> = scripts
            .iter()
            .map(|(k, v)| (k.to_string(), serde_json::Value::String(v.to_string())))
            .collect();
        let pkg = serde_json::json!({"name": "fx", "version": "1.0.0", "scripts": scripts});
        std::fs::write(
            dir.join("package.json"),
            serde_json::to_vec_pretty(&pkg).unwrap(),
        )
        .unwrap();
        let lock = serde_json::json!({
            "name": "fx", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
            "packages": {"": {"name": "fx", "version": "1.0.0"}}
        });
        std::fs::write(
            dir.join("package-lock.json"),
            serde_json::to_vec_pretty(&lock).unwrap(),
        )
        .unwrap();
        for (p, body) in extra {
            std::fs::write(dir.join(p), body).unwrap();
        }
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["add", "-A"]);
        git(
            &dir,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                "fx",
            ],
        );
        // spawn-audit: test-only — reads the fixture's head commit.
        let head = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&dir)
            .output()
            .unwrap();
        (
            dir,
            String::from_utf8_lossy(&head.stdout).trim().to_string(),
        )
    }

    /// The live tests run one at a time: they share the runtime and one of them sets the
    /// process-wide memory cap.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn floor(dir: &Path, base: &str) -> crate::repo_checks::RepoChecksReport {
        test_seam::set_mode(Some(Mode::Container));
        let run = format!(
            "live-{}-{}",
            dir.file_name().unwrap().to_string_lossy(),
            std::process::id()
        );
        let ctx = FloorContext {
            stage: FloorStage::Creator,
            base_head: Some(base.to_string()),
            git_dir: Some(dir.join(".git")),
            run_id: Some(run.clone()),
            ..Default::default()
        };
        let r = run_floor(dir, &ctx);
        test_seam::set_mode(None);
        crate::repo_checks::remove_check_scratch(dir, &run);
        r
    }

    /// The cluster the floor's pods run on for these tests: installed into a throwaway home with
    /// the admin context `WICKED_K8S_ADMIN_CONTEXT` (B-1 `cluster install`), the floor then on
    /// the engine's own account; uninstalled on drop.
    struct Cluster(crate::k8s::Kube);
    impl Drop for Cluster {
        fn drop(&mut self) {
            match crate::k8s::cluster::uninstall(&self.0, false) {
                Ok(gone) => eprintln!("uninstalled: {gone:?}"),
                Err(e) => eprintln!("UNINSTALL FAILED: {e}"),
            }
        }
    }

    fn cluster() -> Cluster {
        let ctx = std::env::var("WICKED_K8S_ADMIN_CONTEXT")
            .expect("the live floor needs WICKED_K8S_ADMIN_CONTEXT");
        let home = std::env::temp_dir().join(format!(
            "wicked-k8s-floor-live-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&home).unwrap();
        let mut admin = crate::k8s::resolve_settings(
            &home,
            None,
            None,
            Some(&ctx),
            std::env::var_os("HOME").map(PathBuf::from).as_deref(),
            crate::validator::find_on_path,
        )
        .expect("kubectl and the admin context");
        admin.owner = crate::k8s::owner_id(&home);
        let guard = Cluster(admin.clone());
        crate::k8s::cluster::install(&admin, &home).expect("cluster install");
        // Each live test its own home: the first noted would otherwise win for the process.
        crate::k8s::forget_engine_home_for_test();
        crate::k8s::note_engine_home(&home);
        guard
    }

    #[test]
    fn k8s_live_studios_vitest_runs_in_a_floor_pod() {
        // core#1424: Vite writes node_modules/.vite-temp (its config bundle) and .vite; on a
        // read-only node_modules claim it could not start. A clean, committed studio checkout at
        // WICKED_K8S_LIVE_STUDIO; its own `test` script (vitest run) must pass in a floor pod.
        if !enabled("k8s_live_studios_vitest_runs_in_a_floor_pod") {
            return;
        }
        let Some(dir) = std::env::var_os("WICKED_K8S_LIVE_STUDIO").map(PathBuf::from) else {
            eprintln!("SKIP: set WICKED_K8S_LIVE_STUDIO to a studio checkout");
            return;
        };
        let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
        let _cluster = cluster();
        // spawn-audit: test-only — reads the checkout's head commit.
        let head = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&dir)
            .output()
            .unwrap();
        let head = String::from_utf8_lossy(&head.stdout).trim().to_string();
        // The full suite (a power run's hand-off): the whole `vitest run`, not only the tests
        // related to a change.
        test_seam::set_mode(Some(Mode::Container));
        let run = format!("live-studio-{}", std::process::id());
        crate::power::set_full_suite(&run, true);
        let ctx = FloorContext {
            stage: FloorStage::Creator,
            base_head: Some(head.clone()),
            git_dir: Some(dir.join(".git")),
            run_id: Some(run.clone()),
            ..Default::default()
        };
        let r = run_floor(&dir, &ctx);
        crate::power::set_full_suite(&run, false);
        test_seam::set_mode(None);
        crate::repo_checks::remove_check_scratch(&dir, &run);
        let names: Vec<&str> = r.checks.iter().map(|c| c.name.as_str()).collect();
        let test = r
            .checks
            .iter()
            // The package's own `test` script (`npm run test` -> `vitest run`).
            .find(|c| {
                c.argv.first().is_some_and(|a| a == "npm") && c.argv.iter().any(|a| a == "test")
            })
            .unwrap_or_else(|| panic!("no vitest run among {names:?}: {:?}", r.sandbox_error));
        // Vite bundled its config and the workers started. The private .git also lets Studio's
        // inventory and tracked-file tests use git just as they do in a host worktree.
        let all = format!("{}{}", test.stdout_tail, test.stderr_tail);
        assert!(all.contains("Test Files"), "{test:#?}");
        for bad in ["EROFS", "read-only file system", ".vite-temp"] {
            assert!(!all.contains(bad), "{bad}: {test:#?}");
        }
        assert_eq!(test.exit_code, Some(0), "{test:#?}");
    }

    /// PARITY B13 on pods, one install for every case: a passing floor runs with no network in
    /// its copy (a private `.git`, the marker set); a check that rewrites the tree stands for
    /// nothing; an OOM kill is floor infrastructure whatever the exit code; a check's own exit
    /// code survives the exec transport. Run: `WICKED_TEST_CONTAINER_FLOOR=1 WICKED_K8S_ADMIN_CONTEXT=<ctx>
    /// cargo test --lib checks_container::tests::live:: -- --test-threads 1`.
    #[test]
    fn k8s_live_the_checks_floor_runs_on_pods() {
        if !enabled("k8s_live_the_checks_floor_runs_on_pods") {
            return;
        }
        let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
        let _cluster = cluster();

        // 1. Passing, offline, in the copy, as the checks.
        let (dir, head) = fixture(
            "pass",
            &[("test", "node t.js")],
            &[(
                "t.js",
                "const net=require('net');const fs=require('fs');\
                 if(process.env.WICKED_CHECKS_FLOOR!=='container'||!fs.existsSync('.git')){process.exit(2)}\
                 const cp=require('child_process');\
                 const files=cp.execFileSync('git',['ls-files'],{encoding:'utf8'});\
                 if(!files.split('\\n').includes('t.js')){process.exit(5)}\
                 const base=cp.execFileSync('git',['merge-base','HEAD','origin/main'],{encoding:'utf8'}).trim();\
                 const origin=cp.execFileSync('git',['rev-parse','origin/main'],{encoding:'utf8'}).trim();\
                 if(base!==origin){process.exit(6)}\
                 const s=net.connect(443,'1.1.1.1');s.setTimeout(3000,()=>process.exit(3));\
                 s.on('error',()=>process.exit(0));s.on('connect',()=>process.exit(4));",
            )],
        );
        let r = floor(&dir, &head);
        let runner = r.runner.clone().unwrap();
        assert_eq!(
            runner.runner, "container",
            "{runner:?} {:?}",
            r.sandbox_error
        );
        assert!(r.passed, "{:#?}", r.checks);
        assert_eq!(runner.network, "none");
        assert!(runner.containers.len() == 1, "{runner:?}");
        let _ = std::fs::remove_dir_all(&dir);

        // 2. A check that rewrites the tree.
        let (dir, head) = fixture(
            "mutate",
            &[
                (
                    "lint",
                    "node -e \"require('fs').writeFileSync('src.js','fixed')\"",
                ),
                ("test", "node src.js"),
            ],
            &[("src.js", "process.exit(1)")],
        );
        let r = floor(&dir, &head);
        let lint = r
            .checks
            .iter()
            .find(|c| c.name == "lint")
            .unwrap_or_else(|| {
                panic!(
                    "lint ran: {:#?} {:?} {:?}",
                    r.checks, r.sandbox_error, r.runner
                )
            });
        assert!(
            lint.spawn_error
                .as_deref()
                .is_some_and(|e| e.contains("changed tracked files") && e.contains("src.js")),
            "{lint:#?}"
        );
        assert!(!r.passed);
        assert!(
            !r.checks.iter().any(|c| c.name == "test" && c.passed()),
            "the test never passes on the rewritten copy"
        );
        let _ = std::fs::remove_dir_all(&dir);

        // 3. The exit code is the check's own, through the exec transport (B13).
        let (dir, head) = fixture("rc", &[("test", "node -e \"process.exit(7)\"")], &[]);
        let r = floor(&dir, &head);
        let t = r
            .checks
            .iter()
            .find(|c| c.name == "test")
            .unwrap_or_else(|| panic!("test ran: {:#?} {:?}", r.checks, r.sandbox_error));
        assert_eq!(t.exit_code, Some(7), "{t:#?}");
        assert!(t.spawn_error.is_none(), "{t:#?}");
        let _ = std::fs::remove_dir_all(&dir);

        // 4. An OOM kill under a check that exits 0.
        std::env::set_var(super::super::MEMORY_ENV, "1g");
        let (dir, head) = fixture(
            "oom",
            &[(
                "test",
                "node -e \"const r=require('child_process').spawnSync('node',['-e','const a=[];for(;;)a.push(Buffer.alloc(64<<20,1))']);process.exit(0)\"",
            )],
            &[],
        );
        let r = floor(&dir, &head);
        std::env::remove_var(super::super::MEMORY_ENV);
        let t = r
            .checks
            .iter()
            .find(|c| c.name == "test")
            .unwrap_or_else(|| {
                panic!(
                    "test ran: {:#?} {:?} {:?}",
                    r.checks, r.sandbox_error, r.runner
                )
            });
        assert_eq!(t.exit_code, Some(0));
        assert!(
            t.spawn_error
                .as_deref()
                .is_some_and(|e| e.contains("ran out of memory")),
            "{t:#?}"
        );
        assert!(!r.passed);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn the_floor_path_has_no_rustup_proxies_and_the_image_links_the_pinned_toolchain() {
    assert!(!PATH_IN.contains("/usr/local/cargo/bin"), "{PATH_IN}");
    assert!(PATH_IN.split(':').any(|d| d == "/usr/local/bin"));
    assert!(DOCKERFILE.contains("ln -sf \"$f\" /usr/local/bin/"));
    assert!(!DOCKERFILE
        .lines()
        .any(|l| l.starts_with("ENV PATH=") && l.contains("/usr/local/cargo/bin")));
    assert!(PLATFORM_SCOPE.contains(
        "built with the floor's pinned Rust toolchain; a repository rust-toolchain file is not applied"
    ));
}

/// core#1406: a tree that declares no native addon keeps sharing the floor's own claim; one that
/// declares some gets the seat's own claim beside the floor's (filled as the floor's, then built
/// in place), so nothing the repository's build writes reaches the floor's shared claim.
#[test]
fn a_seat_claim_with_native_addons_is_its_own_beside_the_floors() {
    let (tag, lock, inputs) = (
        "wicked-checks-floor:abc",
        b"lock".as_slice(),
        b"in".as_slice(),
    );
    let plain = seat_nm_volume(tag, "", lock, inputs, &[]);
    assert_eq!(plain, nm_volume(tag, "", lock, inputs, &[]));
    let native = seat_nm_volume(tag, "", lock, inputs, &["better-sqlite3"]);
    let floor = nm_volume(tag, "", lock, inputs, &["better-sqlite3"]);
    assert_eq!(native, format!("{floor}-seat"));
    assert_ne!(native, plain);
    assert!(native.starts_with(DEPENDENCY_PREFIX), "{native}");
    assert!(
        format!("build-{native}").len() <= 63,
        "a pod name of it fits: build-{native}"
    );
}

/// core#1406: the seat claim's offline build is the floor's own native-build step, verbatim, run
/// under the floor's landrun with ONLY each addon's `build/`, the scratch and the home writable
/// (the claim itself read-only to it, and no best effort: a kernel without Landlock builds
/// nothing). The engine empties each `build/` before (a shipped binding is never reused) and after
/// a failed build, and marks the claim only after success; a marked claim is a hit.
#[cfg(unix)]
#[test]
fn the_seat_claims_native_build_is_the_floors_step_confined_and_marked_only_on_success() {
    let script = native_build_script(&["better-sqlite3"]);
    let argv = crate::repo_checks::native_build_argv(&["better-sqlite3"]);
    assert!(
        script.contains(&format!("-- /bin/sh -c {}; then", sh_quote(&argv[2]))),
        "{script}"
    );
    let policy = script
        .split("if /floor/landrun ")
        .nth(1)
        .and_then(|r| r.split(" -- /bin/sh").next())
        .unwrap_or_else(|| panic!("{script}"));
    // The launcher takes the ABI the kernel has, so the jail is proven in force first, under the
    // same policy, against a canary the engine wrote: a scratch write succeeds, and a write-open
    // and a truncate of the canary are refused (EACCES) and leave it unchanged.
    assert!(
        policy.starts_with("--best-effort --ignore-missing "),
        "{policy}"
    );
    let canary = format!("{FILL_DIR}/{JAIL_PROBE}");
    let prove = format!(
        "printf x > {canary} || {{ if [ -w {FILL_DIR} ]; then \
         echo 'wicked-core: the jail proof canary could not be written; nothing is built' >&2; \
         exit 1; fi; echo 'wicked-core: the claim is not writable; nothing is built' >&2; \
         exit {NATIVE_REFUSED}; }}; jail=0; /floor/landrun {policy} -- /bin/sh -c {} || jail=$?; \
         if [ \"$jail\" = 0 ]; then seen=$(cat {canary}) ||",
        sh_quote(&format!(
            "touch /tmp/wicked-native/.jail-granted && python3 -I -c {} {canary}",
            sh_quote(JAIL_PROOF)
        ))
    );
    assert!(
        script.find(&prove).unwrap_or_else(|| panic!("{script}"))
            < script.find("if /floor/landrun ").unwrap()
    );
    assert!(JAIL_PROOF.contains("os.truncate(p, 0)") && JAIL_PROOF.contains("errno.EACCES"));
    assert!(policy.contains(&format!("--rox {FILL_DIR} ")), "{policy}");
    assert!(policy.contains(&format!("--rwx '{FILL_DIR}/better-sqlite3/build'")));
    let writable: Vec<&str> = policy
        .split(" --")
        .filter_map(|g| g.strip_prefix("rwx ").or_else(|| g.strip_prefix("rw ")))
        .collect();
    assert_eq!(
        writable,
        [
            "/dev/null",
            "/tmp",
            HOME,
            format!("'{FILL_DIR}/better-sqlite3/build'").as_str()
        ],
        "{policy}"
    );
    // The clean comes before the build, under the engine (outside landrun).
    let clean = format!(
        "rm -rf '{FILL_DIR}/better-sqlite3/build' && mkdir '{FILL_DIR}/better-sqlite3/build';"
    );
    assert!(script.find(&clean).unwrap() < script.find("/floor/landrun").unwrap());

    // Run it for real against a stand-in claim: FILL_DIR and /tmp are re-pointed into a scratch
    // dir, landrun is a stand-in that runs the command, and `node`/`npm` are stubs that "build"
    // when asked (or leave a partial binding and fail).
    let root = std::env::temp_dir().join(format!("native-claim-{}", uuid::Uuid::new_v4()));
    let claim = root.join("vol");
    let bin = root.join("bin");
    let gyp = root.join("lib/node_modules/npm/node_modules/node-gyp/bin/node-gyp.js");
    std::fs::create_dir_all(claim.join("better-sqlite3/build/Release")).unwrap();
    std::fs::write(claim.join("better-sqlite3/build/Release/shipped.node"), "").unwrap();
    std::fs::write(claim.join("better-sqlite3/package.json"), "{}").unwrap();
    std::fs::create_dir_all(gyp.parent().unwrap()).unwrap();
    std::fs::write(&gyp, "").unwrap();
    std::fs::create_dir_all(root.join("lib/node_modules/npm/bin")).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let npm = root.join("lib/node_modules/npm/bin/npm-cli.js");
    crate::test_env::install_stub(&npm, "#!/bin/sh\nexit 0\n");
    std::os::unix::fs::symlink(&npm, bin.join("npm")).unwrap();
    // With JAIL_ABI2 set, the jail proof answers as on a Landlock ABI v1/v2 kernel (core#1886):
    // the open refused, the truncate allowed. With JAIL_CRASH set, it does not run to an answer;
    // with JAIL_UNSURE set, it met an error that is not a denial.
    crate::test_env::install_stub(
        &bin.join("python3"),
        "#!/bin/sh\n[ -z \"$JAIL_ABI2\" ] || exit 5\n[ -z \"$JAIL_CRASH\" ] || exit 9\n\
         [ -z \"$JAIL_UNSURE\" ] || exit 6\nPATH=/usr/bin:/bin exec python3 \"$@\"\n",
    );
    crate::test_env::install_stub(
        &bin.join("node"),
        "#!/bin/sh\nif [ -n \"$GYP_FAILS\" ]; then mkdir -p build/Release && : > build/Release/partial.node; exit 7; fi\nif [ \"$2\" = build ]; then mkdir -p build/Release && : > build/Release/x.node; fi\nexit 0\n",
    );
    // The stand-in launcher "enforces" by making the claim's top and the canary unwritable while
    // its command runs (each addon's build/ stays writable). With JAIL_OPEN set it confines
    // nothing, as a kernel without Landlock under `--best-effort` would; with CANARY_OPEN only the
    // top is closed (new files refused, an existing one still truncatable), as an ABI that does
    // not cover truncation would leave it. With CANARY_LOCKED the canary is left unreadable.
    let landrun = root.join("landrun");
    crate::test_env::install_stub(
        &landrun,
        "#!/bin/sh\nwhile [ \"$1\" != -- ]; do shift; done\nshift\n\
         if [ -n \"$JAIL_OPEN\" ]; then exec \"$@\"; fi\n\
         c=\"$CLAIM/.wicked-jail-probe\"; [ -n \"$CANARY_OPEN\" ] || ! [ -e \"$c\" ] || chmod a-w \"$c\"\n\
         chmod a-w \"$CLAIM\"; \"$@\"; rc=$?; chmod u+w \"$CLAIM\"\n\
         if [ -n \"$CANARY_LOCKED\" ] && [ -e \"$c\" ]; then chmod 000 \"$c\"; \
         else ! [ -e \"$c\" ] || chmod u+w \"$c\"; fi; exit $rc\n",
    );
    let local = script
        .replace(FILL_DIR, &claim.display().to_string())
        .replace("/tmp/wicked-native", &root.join("t").display().to_string())
        .replace("/floor/landrun", &landrun.display().to_string());
    let run_script = |local: &str, env: &[(&str, &str)]| {
        // spawn-audit: test-only — runs the engine's build script against a stand-in claim, with
        // the environment cleared and only the stand-ins' variables set.
        let mut c = std::process::Command::new("sh");
        c.hardened()
            .args(["-c", local])
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("CLAIM", &claim);
        for (k, v) in env {
            c.env(k, v);
        }
        let o = c.output().unwrap();
        (
            o.status.code(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
        )
    };
    let run_code = |env: &[(&str, &str)]| run_script(&local, env);
    let run = |env: &[(&str, &str)]| {
        let (code, out) = run_code(env);
        (code == Some(0), out)
    };
    let build = claim.join("better-sqlite3/build");
    // A jail not in force: nothing is built (the stub node never runs), no marker, no probe left.
    let refused = |env: &[(&str, &str)], why: &str| {
        // A refusal no retry within the run changes has its own exit code (core#1887).
        let (code, out) = run_code(env);
        assert!(
            code == Some(NATIVE_REFUSED) && out.contains(why),
            "{env:?}: {code:?} {out}"
        );
        assert!(!claim.join(NATIVE_BUILT).exists(), "{env:?}");
        assert!(
            !claim.join(JAIL_PROBE).exists(),
            "{env:?}: the canary is left"
        );
        assert_eq!(
            std::fs::read_dir(&build).unwrap().count(),
            0,
            "{env:?}: {out}"
        );
    };
    refused(&[("JAIL_OPEN", "1")], "Landlock is not in force");
    // An existing file at the claim's top still truncatable under the jail: refused.
    refused(&[("CANARY_OPEN", "1")], "Landlock is not in force");
    // A kernel whose Landlock cannot deny truncation says so (core#1886).
    refused(
        &[("JAIL_ABI2", "1")],
        "Landlock on this kernel is too old to confine truncation (it needs ABI v3, Linux 6.2 or newer)",
    );
    // A claim the engine cannot write (full, read-only): the confined refusal would prove nothing.
    let mut ro = std::fs::metadata(&claim).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut ro, 0o555);
    std::fs::set_permissions(&claim, ro).unwrap();
    refused(&[("JAIL_OPEN", "1")], "the claim is not writable");
    let mut rw = std::fs::metadata(&claim).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut rw, 0o755);
    std::fs::set_permissions(&claim, rw).unwrap();
    // A failed build is no refusal: a later unit may build again.
    let (code, _) = run_code(&[("GYP_FAILS", "1")]);
    assert_eq!(code, Some(1));
    // So is a proof that gave no answer (review r1, r2): it did not run, it met an error that is
    // not a denial, or its canary cannot be read back. Nothing is built, and a later unit may try
    // again.
    let (code, out) = run_code(&[("JAIL_CRASH", "1")]);
    assert!(
        code == Some(1) && out.contains("the jail proof gave no answer (exit 9)"),
        "{code:?} {out}"
    );
    let (code, out) = run_code(&[("JAIL_UNSURE", "1")]);
    assert!(
        code == Some(1) && out.contains("the jail proof gave no answer (exit 6)"),
        "{code:?} {out}"
    );
    let (code, out) = run_code(&[("CANARY_LOCKED", "1")]);
    assert!(
        code == Some(1) && out.contains("the jail proof canary could not be read back"),
        "{code:?} {out}"
    );
    assert!(!claim.join(JAIL_PROBE).exists(), "the canary is left");
    // And a canary write that failed on a claim the engine may write (here its folder is gone;
    // a full claim fails the same way): space freed later lets a later unit build (review r2).
    let probe = format!("{}/{JAIL_PROBE}", claim.display());
    let (code, out) = run_script(
        &local.replace(&probe, &format!("{}/gone/{JAIL_PROBE}", claim.display())),
        &[],
    );
    assert!(
        code == Some(1) && out.contains("the jail proof canary could not be written"),
        "{code:?} {out}"
    );
    assert!(!claim.join(NATIVE_BUILT).exists());
    assert!(
        !claim.join(NATIVE_BUILT).exists(),
        "a failed build leaves no marker"
    );
    assert_eq!(
        std::fs::read_dir(&build).unwrap().count(),
        0,
        "nor any output"
    );
    let (ok, out) = run(&[]);
    assert!(ok, "{out}");
    assert!(build.join("Release/x.node").is_file());
    assert!(!build.join("Release/shipped.node").exists());
    assert!(claim.join(NATIVE_BUILT).is_file());
    let (ok, out) = run(&[("GYP_FAILS", "1")]);
    assert!(ok && out.contains("WICKED-HIT"), "{out}");
    let _ = std::fs::remove_dir_all(&root);
}

/// core#1406: the confined half of the jail proof passes only when a write-open AND a
/// `truncate(2)` of the canary each fail with `EACCES`. Landlock ABI v1/v2 deny the open but not
/// the truncate, and another error (a full claim) is no denial; both must fail the proof. The
/// denials are injected into the proof's own code (an interpreter prelude) so each is exercised
/// on its own, which a filesystem stand-in cannot do.
#[cfg(unix)]
#[test]
fn the_jail_proof_needs_both_the_open_and_the_truncate_refused_with_eacces() {
    let root = std::env::temp_dir().join(format!("jail-proof-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let canary = root.join(JAIL_PROBE);
    let proof = |open: &str, truncate: &str| -> (i32, u64) {
        std::fs::write(&canary, "x").unwrap();
        let prelude = format!(
            "import builtins, errno, os\n\
             real_open, real_truncate = builtins.open, os.truncate\n\
             def fail(e):\n    raise OSError(e, os.strerror(e))\n\
             builtins.open = lambda *a, **k: fail({open}) if {open} else real_open(*a, **k)\n\
             os.truncate = lambda p, n: fail({truncate}) if {truncate} else real_truncate(p, n)\n\
             exec(compile({:?}, \"proof\", \"exec\"))\n",
            JAIL_PROOF
        );
        // spawn-audit: test-only — runs the jail proof's own code with injected denials.
        let o = std::process::Command::new("python3")
            .hardened()
            .args(["-I", "-c", &prelude])
            .arg(&canary)
            .output()
            .unwrap();
        (
            o.status.code().unwrap_or(-1),
            std::fs::metadata(&canary).unwrap().len(),
        )
    };
    let (eacces, enospc) = ("errno.EACCES", "errno.ENOSPC");
    assert_eq!(
        proof(eacces, eacces),
        (0, 1),
        "both refused by Landlock: proven"
    );
    // ABI v1/v2: the open refused, the truncate allowed (it ran: the canary is empty). Its own
    // code (core#1886), so the script says the kernel's Landlock is too old, not absent.
    assert_eq!(proof(eacces, "0"), (5, 0));
    assert_eq!(proof("0", eacces).0, 4, "a writable canary");
    // Another error is no denial and no answer either (review r2): a later unit may ask again.
    assert_eq!(proof(enospc, eacces).0, 6, "a full claim is no denial");
    assert_eq!(proof(eacces, enospc).0, 6);
    assert_eq!(proof("errno.EIO", eacces).0, 6);
    let _ = std::fs::remove_dir_all(&root);
}

/// core#1886, core#1887: the note and the refusal read from the build pod's `kubectl exec`
/// stderr, shaped as kubectl writes it: the script's stderr, then kubectl's own last line.
#[test]
fn a_native_build_note_is_the_scripts_reason_and_only_its_refusals_are_kept() {
    let exec =
        |stderr: &str, code: i32| format!("{stderr}\ncommand terminated with exit code {code}");
    let jail = exec(
        "wicked-core: Landlock is not in force in the build pod; nothing is built",
        NATIVE_REFUSED,
    );
    assert_eq!(
        native_build_note(&jail),
        "Landlock is not in force in the build pod; nothing is built"
    );
    assert!(native_build_refused(Some(NATIVE_REFUSED), &jail));
    // Cut at its deadline, kubectl has no exit code, whatever the build printed last (review r1).
    assert!(!native_build_refused(None, &jail));
    // node-gyp's own failure: its last line, never kubectl's; and a build may be tried again.
    let gyp = exec(
        "gyp ERR! build error\ngyp ERR! stack Error: `make` failed with exit code: 2\n",
        1,
    );
    assert_eq!(
        native_build_note(&gyp),
        "gyp ERR! stack Error: `make` failed with exit code: 2"
    );
    assert!(!native_build_refused(Some(1), &gyp));
    // The script's last `wicked-core:` line wins over output after it.
    let built = exec(
        "wicked-core: no node-gyp beside npm (/usr/bin/npm)\nls: cannot access 'x': No such file",
        1,
    );
    assert_eq!(
        native_build_note(&built),
        "no node-gyp beside npm (/usr/bin/npm)"
    );
    // Only kubectl's line: it is all there is to say.
    assert_eq!(
        native_build_note("command terminated with exit code 137"),
        "command terminated with exit code 137"
    );
    // A refusal code in the build's own output is not kubectl's line.
    let spoof = exec(
        &format!("command terminated with exit code {NATIVE_REFUSED}"),
        1,
    );
    assert!(!native_build_refused(Some(1), &spoof));
    assert!(!native_build_refused(None, "kubectl timed out"));
}

/// core#1886, core#1887: a seat claim's native build through `build_native`, against a stand-in
/// cluster whose `kubectl exec` runs the engine's own build script (its paths re-pointed into a
/// scratch dir, a stand-in launcher, and a `python3` that answers the jail proof as a Landlock ABI
/// v1/v2 kernel does: the open refused, the truncate allowed). kubectl's stderr is then the
/// script's own, ended by kubectl's `command terminated with exit code N` line, as a real
/// `kubectl exec` writes it (src/k8s/seat_tests.rs pins that line for a write-back error).
#[cfg(unix)]
mod native_build_refusals {
    use super::*;

    struct RuntimeChoice(Option<std::ffi::OsString>);

    impl Drop for RuntimeChoice {
        fn drop(&mut self) {
            match self.0.take() {
                Some(v) => std::env::set_var(crate::container_floor::RUNTIME_ENV, v),
                None => std::env::remove_var(crate::container_floor::RUNTIME_ENV),
            }
        }
    }

    const KUBECTL: &str = r#"#!/usr/bin/env python3
import json, pathlib, subprocess, sys
base = pathlib.Path(__file__).parent
args = sys.argv[1:]
args = args[next(i for i, v in enumerate(args) if v in ('apply', 'get', 'exec', 'delete')):]
with (base / 'calls').open('a') as f: f.write(json.dumps(args) + '\n')
statefile = base / 'state.json'
state = json.loads(statefile.read_text()) if statefile.exists() else {}
def save(): statefile.write_text(json.dumps(state))
if args[0] == 'apply':
    body = json.load(sys.stdin)
    if (base / 'refuse-apply').exists():
        sys.stderr.write('Error from server (Forbidden): exceeded quota\n')
        sys.exit(1)
    for d in body['items']:
        d['status'] = {'phase': 'Running', 'hostIP': '10.0.0.2',
            'conditions': [{'type': 'Ready', 'status': 'True'}],
            'containerStatuses': [{'name': 'floor', 'ready': True}]}
        state[d['metadata']['name']] = d
    save()
elif args[0] == 'get':
    if args[1] == 'nodes':
        print(json.dumps({'items': [{'metadata': {'name': 'n', 'uid': 'n-uid'}, 'spec': {},
            'status': {'nodeInfo': {'containerRuntimeVersion': 'docker://27.0.0'}}}]}))
    elif args[1] == 'pvc':
        print(json.dumps({'metadata': {'name': args[2], 'labels': {'wicked.dev/owner': 'me'}}}))
    elif args[1] == 'pod' and args[2] in state:
        print(json.dumps(state[args[2]]))
elif args[0] == 'delete':
    state.pop(args[2], None)
    save()
elif args[0] == 'exec':
    script = args[-1]
    if 'nc_()' in script:
        print('net=closed node=closed')
        sys.exit(0)
    with (base / 'builds').open('a') as f: f.write('build\n')
    for k, v in json.loads((base / 'paths.json').read_text()).items():
        script = script.replace(k, v)
    if (base / 'canary-fails').exists():
        script = script.replace('/.wicked-jail-probe', '/gone/.wicked-jail-probe')
    p = subprocess.run(['/bin/sh', '-c', script], capture_output=True,
        env={'PATH': str(base / 'bin') + ':/usr/bin:/bin'})
    sys.stdout.buffer.write(p.stdout)
    sys.stderr.buffer.write(p.stderr)
    if p.returncode:
        sys.stderr.write('command terminated with exit code %d\n' % p.returncode)
        sys.exit(p.returncode)
else:
    sys.stderr.write('unexpected kubectl: %s\n' % args)
    sys.exit(1)
"#;

    fn lines(path: &Path) -> usize {
        std::fs::read_to_string(path)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    #[test]
    fn a_build_the_kernel_refuses_says_why_and_is_not_retried_by_the_next_unit() {
        let _env = crate::test_env::ENV_LOCK
            .write()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::env::temp_dir().join(format!("native-refused-{}", uuid::Uuid::new_v4()));
        let claim = dir.join("vol");
        std::fs::create_dir_all(claim.join("better-sqlite3")).unwrap();
        std::fs::write(claim.join("better-sqlite3/package.json"), "{}").unwrap();
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::create_dir_all(dir.join("t")).unwrap();
        // A docker-runtime node shares the builder's image store: no load runs, and the stand-in
        // runtime only answers `version`.
        let runtime = RuntimeChoice(std::env::var_os(crate::container_floor::RUNTIME_ENV));
        let docker = dir.join("docker");
        crate::test_env::install_stub(
            &docker,
            "#!/bin/sh\ncase \"$1\" in version) echo 27;; *) exit 98;; esac\n",
        );
        std::env::set_var(crate::container_floor::RUNTIME_ENV, &docker);
        let landrun = dir.join("landrun");
        crate::test_env::install_stub(
            &landrun,
            "#!/bin/sh\nwhile [ \"$1\" != -- ]; do shift; done\nshift\nexec \"$@\"\n",
        );
        // Landlock ABI v1/v2: the write-open of the canary is refused, its truncate is not.
        crate::test_env::install_stub(&dir.join("bin/python3"), "#!/bin/sh\nexit 5\n");
        let paths = std::collections::BTreeMap::from([
            (FILL_DIR.to_string(), claim.display().to_string()),
            (
                "/tmp/wicked-native".into(),
                dir.join("t").display().to_string(),
            ),
            ("/floor/landrun".into(), landrun.display().to_string()),
        ]);
        std::fs::write(
            dir.join("paths.json"),
            serde_json::to_string(&paths).unwrap(),
        )
        .unwrap();
        let kubectl = dir.join("kubectl");
        crate::test_env::install_stub(&kubectl, KUBECTL);
        let place = crate::k8s::floor::Place {
            kube: crate::k8s::Kube {
                kubectl,
                kubeconfig: None,
                desktop_revision: None,
                context: "test".into(),
                owner: "me".into(),
            },
            ns: format!("nb-{}", uuid::Uuid::new_v4()),
            run: "run".into(),
            owned: false,
        };
        let filler = Filler {
            place: &place,
            tag: "image",
            floor_image: "floor",
            memory: "6g",
            git_dir: Path::new("unused.git"),
        };
        let volume = seat_nm_volume("image", "", b"{}", b"", &["better-sqlite3"]);
        let (calls, builds) = (dir.join("calls"), dir.join("builds"));

        // A pod the cluster does not admit is transient: the next unit tries again.
        std::fs::write(dir.join("refuse-apply"), "").unwrap();
        let first = filler.build_native(&volume, &["better-sqlite3"]);
        assert!(
            first.as_ref().is_err_and(|e| e.contains("not admitted")),
            "{first:?}"
        );
        std::fs::remove_file(dir.join("refuse-apply")).unwrap();

        // A canary write that failed on a claim the engine may write (a full claim, say) is
        // transient too (review r2): space freed elsewhere lets the next unit build.
        std::fs::write(dir.join("canary-fails"), "").unwrap();
        let full = filler
            .build_native(&volume, &["better-sqlite3"])
            .expect_err("a canary that cannot be written builds nothing");
        assert_eq!(
            full,
            "the jail proof canary could not be written; nothing is built"
        );
        assert_eq!(lines(&builds), 1);
        std::fs::remove_file(dir.join("canary-fails")).unwrap();

        // core#1886: the note is the script's own reason, never kubectl's exit line; and on a
        // kernel whose Landlock cannot deny truncation it says so (not "not in force").
        let refused = filler
            .build_native(&volume, &["better-sqlite3"])
            .expect_err("the jail proof fails on this kernel");
        assert_eq!(lines(&builds), 2, "the retry reached the build");
        assert!(
            refused.contains("Landlock on this kernel is too old to confine truncation")
                && refused.contains("ABI v3, Linux 6.2 or newer"),
            "{refused}"
        );
        assert!(!refused.contains("command terminated"), "{refused}");
        assert!(!refused.contains("not in force"), "{refused}");
        assert!(
            place
                .kube
                .get_json(Some(&place.ns), "pod", &format!("build-{volume}"))
                .unwrap()
                .is_none(),
            "the build pod is gone"
        );

        // core#1887: the jail proof cannot pass in this run, so a later unit starts no pod (no
        // kubectl call at all) and gets the same note.
        let before = lines(&calls);
        let again = filler.build_native(&volume, &["better-sqlite3"]);
        assert_eq!(again.as_ref().err(), Some(&refused), "{again:?}");
        assert_eq!(lines(&calls), before, "no build pod, no kubectl call");
        assert_eq!(lines(&builds), 2);

        forget_namespace(&place.ns);
        drop(runtime);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// core#1887 (review r2): a build that began before its namespace was deleted publishes no
/// refusal: a namespace of the same name later is new storage, which that build never saw.
#[test]
fn a_refusal_from_before_its_namespace_was_deleted_is_not_kept() {
    let ns = format!("nr-{}", uuid::Uuid::new_v4());
    let key = format!("{ns}/claim/run");
    let began = native_generation(&ns);
    forget_namespace(&ns);
    remember_native_refusal(&key, "Landlock is not in force", began);
    assert_eq!(native_refusal(&key), None);
    // A build that began after the deletion is kept; so is one that began before another
    // namespace was deleted.
    let began = native_generation(&ns);
    forget_namespace(&format!("{ns}-other"));
    // And one that began before another claim of its namespace was evicted (review r2): that
    // claim's storage is not this one's.
    forget_claim_refusals(&format!("{ns}/other/"));
    remember_native_refusal(&key, "Landlock is not in force", began);
    assert_eq!(
        native_refusal(&key).as_deref(),
        Some("Landlock is not in force")
    );
    forget_namespace(&ns);
    assert_eq!(native_refusal(&key), None);
}

/// core#1406: the native addons a seat's claim is built for come from the snapshot tree's own
/// `.wicked/checks.json` blob (never the worktree's file), validated as the floor validates them.
#[cfg(unix)]
#[test]
fn a_seat_reads_its_declared_native_addons_from_the_snapshot_tree() {
    let root = std::env::temp_dir().join(format!("native-decl-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join(".wicked")).unwrap();
    let git = |args: &[&str]| -> String {
        // spawn-audit: test-only — builds the fixture repository.
        let o = std::process::Command::new("git")
            .hardened()
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q"]);
    std::fs::write(root.join("README.md"), "x\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "none"]);
    let gd = root.join(".git");
    let none = git(&["rev-parse", "HEAD^{tree}"]);
    assert_eq!(
        declared_native_at(&gd, &none, "").unwrap(),
        Vec::<&str>::new()
    );
    std::fs::write(
        root.join(crate::repo_checks::CONFIG_PATH),
        r#"{"native_rebuild":["better-sqlite3"]}"#,
    )
    .unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "declares"]);
    let declares = git(&["rev-parse", "HEAD^{tree}"]);
    assert_eq!(
        declared_native_at(&gd, &declares, "").unwrap(),
        ["better-sqlite3"]
    );
    // The worktree's own edit is not the snapshot's.
    std::fs::write(
        root.join(crate::repo_checks::CONFIG_PATH),
        r#"{"native_rebuild":["leftpad"]}"#,
    )
    .unwrap();
    assert_eq!(
        declared_native_at(&gd, &declares, "").unwrap(),
        ["better-sqlite3"]
    );
    git(&["add", "-A"]);
    git(&["commit", "-qm", "bad"]);
    let bad = git(&["rev-parse", "HEAD^{tree}"]);
    assert!(declared_native_at(&gd, &bad, "")
        .unwrap_err()
        .contains("leftpad"));
    let _ = std::fs::remove_dir_all(&root);
}

/// core#1970: a tree whose npm package is a subfolder one (a step built `notes/`, with its own
/// lockfile, in a repository with no root package) is a node tree for the seats: its package is
/// seen, never "not node". This tree does not ignore node_modules, so the fill is refused before
/// any pod starts, and the reason is the one the stream shows.
#[cfg(unix)]
#[test]
fn a_subfolder_package_with_its_own_lockfile_is_provisioned_for_the_seats_1970() {
    let root = std::env::temp_dir().join(format!("seat-subpkg-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("notes/src")).unwrap();
    let git = |args: &[&str]| {
        // spawn-audit: test-only — builds the fixture repository.
        let o = std::process::Command::new("git")
            .hardened()
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    };
    git(&["init", "-q"]);
    std::fs::write(root.join("README.md"), "x\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "base"]);
    // The step's new package, untracked as a seat leaves it (the issue's shape: it locks its own
    // `@opentelemetry/api`).
    std::fs::write(
        root.join("notes/package.json"),
        r#"{"name":"notes","dependencies":{"@opentelemetry/api":"1.10.0"}}"#,
    )
    .unwrap();
    std::fs::write(
        root.join("notes/package-lock.json"),
        r#"{"name":"notes","lockfileVersion":3,"packages":{}}"#,
    )
    .unwrap();
    std::fs::write(root.join("notes/src/index.ts"), "export {};\n").unwrap();
    let p = provision_seat_node_modules("run-1970", &root, Some(&root.join(".git")));
    assert_ne!(
        p,
        crate::seat_deps::Provisioned::NotNode,
        "notes/ is an npm package with a lockfile"
    );
    match &p {
        crate::seat_deps::Provisioned::Skipped(why) => {
            assert!(why.contains("does not ignore node_modules"), "{why}")
        }
        other => panic!("refused before any pod, with the reason: {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// (core#2162) A tree whose npm package has a `package.json` and no lockfile (a `/new mcp` into a
/// fresh folder), in a subfolder or at the root, is a node tree for the seats: its package is
/// seen, never "not node" or "no lockfile". This tree does not ignore node_modules, so the fill
/// is refused before any pod starts, with that reason.
#[cfg(unix)]
#[test]
fn a_package_with_no_lockfile_is_provisioned_for_the_seats_2162() {
    for at in ["notes/", ""] {
        let root = std::env::temp_dir().join(format!("seat-nolock-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(format!("{at}src"))).unwrap();
        let git = |args: &[&str]| {
            // spawn-audit: test-only — builds the fixture repository.
            let o = std::process::Command::new("git")
                .hardened()
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .current_dir(&root)
                .output()
                .unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        };
        git(&["init", "-q"]);
        std::fs::write(root.join("README.md"), "x\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "base"]);
        // The step's new package, untracked as a seat leaves it, with no lockfile.
        std::fs::write(
            root.join(format!("{at}package.json")),
            r#"{"name":"notes","dependencies":{"@modelcontextprotocol/sdk":"^1.0.0"}}"#,
        )
        .unwrap();
        std::fs::write(root.join(format!("{at}src/index.ts")), "export {};\n").unwrap();
        let p = provision_seat_node_modules("run-2162", &root, Some(&root.join(".git")));
        match &p {
            crate::seat_deps::Provisioned::Skipped(why) => {
                assert!(
                    why.contains("does not ignore node_modules"),
                    "{at:?}: {why}"
                )
            }
            other => panic!("{at:?}: refused before any pod, with the reason: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// core#1970: the seat package set, read through the product's own route (the worktree guard's
/// snapshot, then `ls_tree`): the root, and each subfolder package with its own npm lockfile that
/// the root's workspaces do not hold. A step's new package (untracked) is in it.
#[cfg(unix)]
#[test]
fn the_seat_package_set_is_the_root_and_each_locked_subfolder_package_1970() {
    let root = std::env::temp_dir().join(format!("seat-set-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let w = |rel: &str, body: &str| {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    };
    let git = |args: &[&str]| {
        // spawn-audit: test-only — builds the fixture repository.
        let o = std::process::Command::new("git")
            .hardened()
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    };
    let lock = r#"{"lockfileVersion":3,"packages":{}}"#;
    w(".gitignore", "node_modules/\n");
    w(
        "package.json",
        r#"{"name":"srv","workspaces":["packages/*"]}"#,
    );
    w("package-lock.json", lock);
    // A workspace member: the root's install holds it.
    w("packages/a/package.json", r#"{"name":"a"}"#);
    w("packages/a/package-lock.json", lock);
    // (core#2162) No lockfile: the engine resolves one (after the locked packages).
    w("docs/package.json", r#"{"name":"docs"}"#);
    // Yarn's.
    w("y/package.json", r#"{"name":"y"}"#);
    w("y/package-lock.json", lock);
    w("y/yarn.lock", "");
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    git(&["commit", "-qm", "base"]);
    // The step's new package, and one inside it (its parent's install owns it).
    w("notes/package.json", r#"{"name":"notes"}"#);
    w("notes/package-lock.json", lock);
    w("notes/inner/package.json", r#"{"name":"inner"}"#);
    w("notes/inner/package-lock.json", lock);
    // Ignored, so never in the snapshot either way.
    w("node_modules/x/package.json", r#"{"name":"x"}"#);
    w("node_modules/x/package-lock.json", lock);
    let gd = root.join(".git");
    let snap = crate::worktree_guard::snapshot_through(&root, &gd).unwrap();
    let entries = ls_tree(&gd, &snap.tree).unwrap();
    let covered = |d: &str| crate::repo_checks::root_covers(&root, "package.json", d);
    assert_eq!(
        seat_package_dirs(&entries, &covered),
        (
            vec![String::new(), "notes".to_string(), "docs".to_string()],
            Vec::<String>::new()
        )
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// core#1970: no root package, a glob-spelled dir, and the cap.
#[test]
fn the_seat_package_set_needs_no_root_package_and_is_capped_1970() {
    let e = |p: &str| Entry {
        mode: 0o100644,
        oid: "1".into(),
        path: p.into(),
    };
    let none = |_: &str| false;
    let mut entries = vec![
        e("notes/package.json"),
        e("notes/package-lock.json"),
        e("we*rd/package.json"),
        e("we*rd/package-lock.json"),
    ];
    assert_eq!(
        seat_package_dirs(&entries, &none),
        (vec!["notes".to_string()], Vec::<String>::new())
    );
    for i in 0..9 {
        entries.push(e(&format!("p{i}/package.json")));
        entries.push(e(&format!("p{i}/npm-shrinkwrap.json")));
    }
    let (kept, left) = seat_package_dirs(&entries, &none);
    assert_eq!(kept.len(), SEAT_PACKAGES_MAX);
    assert_eq!(left, vec!["p7".to_string(), "p8".to_string()]);
    assert_eq!(kept[0], "notes");
    // A linked lockfile is no lockfile here.
    let linked = vec![
        e("l/package.json"),
        Entry {
            mode: 0o120000,
            oid: "1".into(),
            path: "l/package-lock.json".into(),
        },
    ];
    assert_eq!(seat_package_dirs(&linked, &none).0, Vec::<String>::new());
}

/// core#1970: the fills as one provisioning result. One package reads as before; a subfolder
/// package's claim is mounted beside the root's and named; a package not filled is said.
#[test]
fn a_seat_trees_fills_read_as_one_provisioning_1970() {
    use crate::seat_deps::Provisioned;
    let claim = |c: &str, hit: bool| SeatNm::Claim {
        claim: c.into(),
        hit,
        native: None,
        resolved: false,
    };
    // As before core#1970.
    let (p, c) = seat_provisioned(SeatTree::default(), 0);
    assert_eq!((p, c), (Provisioned::NotNode, Vec::new()));
    let (p, c) = seat_provisioned(
        SeatTree {
            packages: vec![(String::new(), SeatNm::Skip("no package-lock.json".into()))],
            left_out: Vec::new(),
        },
        0,
    );
    assert_eq!(p, Provisioned::Skipped("no package-lock.json".into()));
    assert!(c.is_empty());
    let (p, c) = seat_provisioned(
        SeatTree {
            packages: vec![(String::new(), claim("wfloor-nm-r", true))],
            left_out: Vec::new(),
        },
        0,
    );
    assert_eq!(
        p,
        Provisioned::AlreadyFor("linux pods, the run's read-only cache wfloor-nm-r".into())
    );
    assert_eq!(c, vec![(String::new(), "wfloor-nm-r".to_string())]);
    // The root's claim reused, notes' filled now, another package not filled, one left out.
    let (p, c) = seat_provisioned(
        SeatTree {
            packages: vec![
                (String::new(), claim("wfloor-nm-r", true)),
                ("notes".into(), claim("wfloor-nm-n", false)),
                ("tools".into(), SeatNm::Skip("no package-lock.json".into())),
            ],
            left_out: vec!["more".into()],
        },
        7_000,
    );
    let Provisioned::Installed { platform, .. } = &p else {
        panic!("notes was filled now: {p:?}");
    };
    assert!(
        platform.starts_with("linux pods, the run's read-only cache wfloor-nm-r; "),
        "{platform}"
    );
    assert!(
        platform.contains(
            "notes/node_modules from its own lockfile, the run's read-only cache wfloor-nm-n"
        ),
        "{platform}"
    );
    assert!(
        platform.contains("tools/ not filled (no package-lock.json)"),
        "{platform}"
    );
    assert!(
        platform.contains("1 more package(s) not filled"),
        "{platform}"
    );
    assert_eq!(
        c,
        vec![
            (String::new(), "wfloor-nm-r".to_string()),
            ("notes".to_string(), "wfloor-nm-n".to_string()),
        ]
    );
    // (round 1) A failed install is a failure whatever else was filled: the root's here, and
    // notes' claim is still mounted.
    let (p, c) = seat_provisioned(
        SeatTree {
            packages: vec![
                (String::new(), SeatNm::Failed("E404".into())),
                ("notes".into(), claim("wfloor-nm-n", true)),
            ],
            left_out: Vec::new(),
        },
        0,
    );
    let Provisioned::PartialFailure { why, .. } = &p else {
        panic!("the root's install failed: {p:?}");
    };
    assert!(
        why.starts_with("the root package install failed (E404); "),
        "{why}"
    );
    assert!(why.contains("notes/node_modules"), "{why}");
    assert_eq!(c, vec![("notes".to_string(), "wfloor-nm-n".to_string())]);
    // Only a subfolder package: it is still the seats' install.
    let (p, c) = seat_provisioned(
        SeatTree {
            packages: vec![("notes".into(), claim("wfloor-nm-n", true))],
            left_out: Vec::new(),
        },
        0,
    );
    assert_eq!(
        p,
        Provisioned::AlreadyFor(
            "linux pods; notes/node_modules from its own lockfile, the run's read-only cache \
             wfloor-nm-n"
                .into()
        )
    );
    assert_eq!(c.len(), 1);
    // Each package's claim is its own, even on the same lockfile bytes, and it is the floor's
    // own claim for that dir.
    let (tag, lock, inputs) = (
        "wicked-checks-floor:abc",
        b"lock".as_slice(),
        b"in".as_slice(),
    );
    assert_ne!(
        seat_nm_volume(tag, "", lock, inputs, &[]),
        seat_nm_volume(tag, "notes", lock, inputs, &[])
    );
    assert_eq!(
        seat_nm_volume(tag, "notes", lock, inputs, &[]),
        nm_volume(tag, "notes", lock, inputs, &[])
    );
}

#[test]
fn seat_context_names_mounted_packages_when_a_subfolder_install_fails() {
    let (provisioned, claims) = seat_provisioned(
        SeatTree {
            packages: vec![
                (
                    String::new(),
                    SeatNm::Claim {
                        claim: "wfloor-nm-root".into(),
                        hit: false,
                        native: None,
                        resolved: false,
                    },
                ),
                ("tools".into(), SeatNm::Failed("broken lockfile".into())),
            ],
            left_out: Vec::new(),
        },
        0,
    );

    assert_eq!(claims, vec![(String::new(), "wfloor-nm-root".into())]);
    let context = provisioned
        .seat_context()
        .expect("mounted package guidance");
    assert!(context.contains("the root package's node_modules"));
    assert!(context.contains("The install failed for tools/"));
    assert!(!context.contains("broken lockfile"));
    assert!(context.contains("Do not run `npm ci` or `npm install` in those packages"));
    assert!(provisioned
        .note()
        .unwrap()
        .contains("tools/ install failed"));
}

/// core#1970 round 1: the cheap read before the snapshot, and a subfolder package's own ignore.
/// A pnpm root with no subfolder npm lockfile is skipped as before; a lockfile in the engine
/// scratch is no package; a subfolder package whose own `.gitignore` ignores its node_modules
/// passes the ignore check (here the next check refuses: a force-tracked file under one).
#[cfg(unix)]
#[test]
fn the_seat_precheck_and_a_packages_own_ignore_1970() {
    use crate::seat_deps::Provisioned;
    let repo = |files: &[(&str, &str)], forced: &[&str]| {
        let root = std::env::temp_dir().join(format!("seat-pre-{}", uuid::Uuid::new_v4()));
        for (rel, body) in files {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
        let git = |args: &[&str]| {
            // spawn-audit: test-only — builds the fixture repository.
            let o = std::process::Command::new("git")
                .hardened()
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .current_dir(&root)
                .output()
                .unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        };
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        for f in forced {
            git(&["add", "-f", f]);
        }
        git(&["commit", "-qm", "base"]);
        root
    };
    let lock = r#"{"lockfileVersion":3,"packages":{}}"#;
    let pnpm = repo(
        &[("package.json", r#"{"name":"p"}"#), ("pnpm-lock.yaml", "")],
        &[],
    );
    assert_eq!(
        provision_seat_node_modules("run-pre", &pnpm, Some(&pnpm.join(".git"))),
        Provisioned::Skipped(PNPM_OR_YARN.into())
    );
    let scratch = repo(
        &[
            ("Cargo.toml", "[package]\n"),
            ("tmp/x/package.json", r#"{"name":"x"}"#),
            ("tmp/x/package-lock.json", lock),
        ],
        &[],
    );
    assert_eq!(
        provision_seat_node_modules("run-pre", &scratch, Some(&scratch.join(".git"))),
        Provisioned::NotNode
    );
    let own = repo(
        &[
            ("Cargo.toml", "[package]\n"),
            ("notes/.gitignore", "node_modules/\n"),
            ("notes/package.json", r#"{"name":"notes"}"#),
            ("notes/package-lock.json", lock),
            ("notes/node_modules/x/kept.js", "x"),
        ],
        &["notes/node_modules/x/kept.js"],
    );
    match provision_seat_node_modules("run-pre", &own, Some(&own.join(".git"))) {
        Provisioned::Skipped(why) => assert!(
            why.contains("tracks files under a node_modules"),
            "notes' own ignore passed the ignore check: {why}"
        ),
        other => panic!("{other:?}"),
    }
    for r in [pnpm, scratch, own] {
        let _ = std::fs::remove_dir_all(r);
    }
}

/// core#2092: nerdctl's `version` has no server os, arch or version (its dockercompat
/// `ServerVersion` holds components only), so the docker template is an error there and the
/// container floor never started on nerdctl. The stub answers as nerdctl does.
#[cfg(unix)]
#[test]
fn the_floor_reads_a_nerdctl_servers_platform_2092() {
    let dir = std::env::temp_dir().join(format!("floor-nerdctl-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let cli = dir.join("nerdctl");
    crate::test_env::install_stub(
        &cli,
        "#!/bin/sh\n[ \"$1\" = --namespace ] && shift 2\n\
         case \"$*\" in\n\
           *Server.Os*|*Server.Arch*|*Server.Version*) echo 'template: can'\\''t evaluate field \
         Os in type *dockercompat.ServerVersion' >&2; exit 1 ;;\n\
           *Client.Os*) echo 'linux/amd64 [{\"Name\":\"containerd\",\"Version\":\"v2.2.1\"}]' ;;\n\
           *) exit 1 ;;\n\
         esac\n",
    );
    let server = server_version(&Runtime::answering(cli));
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(
        server
            .as_deref()
            .is_ok_and(|s| s.starts_with("linux/amd64")),
        "{server:?}"
    );
}

/// (core#2109, option E) The acceptance pass against a fake kubectl: a real git tree, the real
/// floor code from the pod start on (the node's image store stands in as loaded), and a kubectl
/// that answers as the cluster would and logs every call. Files in the fake's dir steer it.
#[cfg(unix)]
pub(crate) mod acceptance_fake {
    use super::*;
    use crate::qe_acceptance::cases::{AcceptanceSpec, CaseSpec, RawRun, Serve};

    pub(crate) const PORT: u16 = 8123;
    /// The case text's marker: it reaches the pod only on the ConfigMap, never in an argv.
    pub(crate) const TEXT_MARK: &str = "case-text-marker";
    /// A `serve.env` value: it rides only the serve exec's argv.
    pub(crate) const SERVE_MARK: &str = "serve-env-marker";

    const KUBECTL: &str = r#"#!/bin/sh
d=${0%/*}
while [ "$#" -gt 0 ]; do
    case "$1" in --context|--namespace|--kubeconfig) shift 2 ;; *) break ;; esac
done
verb=$1; shift
case "$verb" in
apply)
    cat > "$d/body"
    if grep -q '"kind":"Pod"' "$d/body"; then kind=Pod
    elif grep -q '"kind":"PersistentVolumeClaim"' "$d/body"; then kind=Claim
    else kind=ConfigMap; fi
    n=$(ls "$d" | grep -c '^applied-')
    mv "$d/body" "$d/applied-$n-$kind.json"
    echo "apply $kind" >> "$d/calls"
    # (core#2149) Refuse this many pod applies, then admit (headroom came back).
    if [ "$kind" = Pod ] && [ -s "$d/quota-times" ]; then
        k=$(cat "$d/quota-times")
        if [ "$k" -gt 0 ]; then
            echo $((k - 1)) > "$d/quota-times"
            echo 'Error from server (Forbidden): error when creating "STDIN": pods "wfloor-x" is forbidden: exceeded quota: run-budget, requested: requests.memory=1280Mi, used: requests.memory=7424Mi, limited: requests.memory=8Gi' >&2
            exit 1
        fi
    fi
    if [ "$kind" = Pod ] && [ -s "$d/quota" ]; then cat "$d/quota" >&2; exit 1; fi
    if [ "$kind" = Pod ] && [ -f "$d/quota" ]; then
        echo 'Error from server (Forbidden): error when creating "STDIN": pods "wfloor-x" is forbidden: exceeded quota: run-budget, requested: requests.memory=1280Mi, used: requests.memory=7424Mi, limited: requests.memory=8Gi' >&2
        exit 1
    fi
    exit 0 ;;
get)
    case "$1" in
    pod) printf '{"metadata":{"name":"%s","labels":{"wicked.dev/owner":"me"}},"status":{"phase":"Running","hostIP":"10.0.0.1","conditions":[{"type":"Ready","status":"True"}],"containerStatuses":[{"ready":true},{"ready":true}]}}' "$2" ;;
    configmap) echo "get configmap $2" >> "$d/calls"; printf '{"metadata":{"name":"%s","labels":{"wicked.dev/owner":"me"}}}' "$2" ;;
    # (core#2159) A node_modules claim the run's fill made (the pod mounts it read-only).
    pvc) case "$2" in wfloor-nm-*) printf '{"metadata":{"name":"%s","labels":{"wicked.dev/owner":"me"}}}' "$2" ;;
        -l) printf '{"items":[]}' ;;
        *) echo "get $*" >> "$d/calls"; echo "unexpected get $*" >&2; exit 1 ;; esac ;;
    *) echo "get $*" >> "$d/calls"; echo "unexpected get $*" >&2; exit 1 ;;
    esac ;;
delete)
    # (core#2149) Fail this many ConfigMap deletions (the API server blinked): logged apart.
    if [ "$1" = configmap ] && [ -s "$d/cmdel-fails" ]; then
        k=$(cat "$d/cmdel-fails")
        if [ "$k" -gt 0 ]; then
            echo $((k - 1)) > "$d/cmdel-fails"; echo "delete-failed $1 $2" >> "$d/calls"
            echo 'Unable to connect to the server' >&2; exit 1
        fi
    fi
    echo "delete $1 $2" >> "$d/calls" ;;
exec)
    [ "$1" = -i ] && shift
    [ "$1" = -c ] || { echo "exec without -c" >&2; exit 1; }
    c=$2; shift 3; [ "$1" = -- ] && shift
    printf '%s\n' "exec $c $*" >> "$d/calls"
    case "$1" in
    /floor/busybox) [ -f "$d/offline-open" ] && { echo net=open; echo node=closed; exit 0; }
        echo net=closed; echo node=closed ;;
    python3) cat >/dev/null
        # (core#2159) The read of the nested node_modules a mounted volume unpacked: none here.
        case "$*" in *wicked-nested*) echo '{"dirs":[],"files":[]}'; exit 0 ;; esac
        if [ -f "$d/changed" ]; then echo '{"n":1,"paths":["pkg/serve.js"]}'; else echo '{"n":0,"paths":[]}'; fi ;;
    node)
        # (core#2159) The fill pod's registry probe: the registry answers.
        case "$3" in *AbortSignal.timeout*) exit 0 ;; esac
        # (core#2143) The engine's emptying of HOME and tmp before a negative control: the case
        # files' fixed paths (`tmp/<file>`) go with it.
        case "$4" in *rmSync*)
            # Once steered: its exec lost (kubectl killed by a signal, no exit code).
            [ -f "$d/fresh-lost" ] && { rm -f "$d/fresh-lost"; kill -9 $$; }
            rm -rf "$d/tmp"; exit "$(cat "$d/fresh-exit" 2>/dev/null || echo 0)" ;;
        esac
        # (core#2143) A stand-in's probe (`$6`: the status it expects), once the server is stopped.
        case "$4" in *'negative control'*)
            [ "$6" = 500 ] && exit "$(cat "$d/standin2-probe" 2>/dev/null || echo 0)"
            exit "$(cat "$d/standin-probe" 2>/dev/null || echo 0)" ;;
        esac
        if [ "$4" = 0 ]; then
            [ -f "$d/selfcheckhang" ] && sleep 30
            exit "$(cat "$d/selfcheck" 2>/dev/null || echo 0)"
        fi
        # The probe answers only once the server's exec has started (as a real port would).
        i=0
        until grep -q 'wicked-argv node serve.js$' "$d/calls"; do
            i=$((i + 1)); [ "$i" -gt 300 ] && exit 3; sleep 0.1
        done
        [ -f "$d/readyhang" ] && sleep 30
        sleep 0.5
        exit "$(cat "$d/ready" 2>/dev/null || echo 0)" ;;
    sh)
        case "$3" in
        *kill\ -9\ -1*)
            # (core#2143) After-reads that hang once the second stand-in is in place.
            if [ -f "$d/reapsleep2" ] && [ "$(grep -c ' wicked-argv true$' "$d/calls")" -ge 2 ]; then
                : > "$d/reaping2"; sleep "$(cat "$d/reapsleep2")"
            fi
            exit 0 ;;
        f=/wicked-rc/*) cat "$d/rc-$c-$5" 2>/dev/null; rm -f "$d/rc-$c-$5"; exit 0 ;;
        # (core#2159) The engine's resolve pod: npm's lockfile is the test's `resolved-lock`.
        *package-lock-only*) cat >/dev/null; echo WICKED-FILL-START
            [ -f "$d/resolve-fail" ] && { cat "$d/resolve-fail"; exit 3; }
            echo WICKED-LOCK; cat "$d/resolved-lock"; echo; echo WICKED-LOCK-END
            echo 'WICKED-OOM 0'; exit 0 ;;
        # (core#2159) A node_modules fill: its copy is kept for the test to read.
        *"if ! npm ci"*) cat > "$d/fill-stdin"; echo 'WICKED-OOM 0'; exit 0 ;;
        *memory.events*) cat "$d/oom-$c" 2>/dev/null || echo 'oom_kill 0'; exit 0 ;;
        *tar\ -x*) cat >/dev/null; exit 0 ;;
        esac
        echo "unexpected sh $*" >&2; exit 1 ;;
    /bin/sh)
        id=$5
        # (core#2143) A case run after the engine stopped the server (its no-op check) is a
        # negative control, against the engine's first stand-in (`ctl`-prefixed steering files) or,
        # after its second stop, the second (`ct2`); by default it prints its passing run's output
        # with every test failed.
        p=; dcode=0
        case "$(grep -c ' wicked-argv true$' "$d/calls")" in
        0) ;;
        1) p=ctl; dcode=1 ;;
        *) p=ct2; dcode=1 ;;
        esac
        while [ "$#" -gt 0 ] && [ "$1" != wicked-argv ]; do shift; done
        shift
        what="$*"
        case "$c:$what" in
        cases:*)
            f=${what##*/}
            [ -f "$d/${p}sleep-$f" ] && sleep "$(cat "$d/${p}sleep-$f")"
            # (core#2143) A case whose module makes a fixed path in tmp: a run that finds it there
            # dies before its tests (`EEXIST`).
            if [ -f "$d/eexist-$f" ]; then
                if [ -e "$d/tmp/$f" ]; then
                    cat "$d/eexist-$f"; echo 1 > "$d/rc-$c-$id"; exit 1
                fi
                mkdir -p "$d/tmp/$f"
            fi
            if [ -f "$d/${p}tap-$f" ]; then cat "$d/${p}tap-$f"
            elif [ -n "$p" ] && [ -f "$d/tap-$f" ]; then
                # The passing run's output with every test failed.
                n=$(sed -n 's/^# tests //p' "$d/tap-$f" | tail -n 1)
                sed -e 's/^ok /not ok /' -e 's/^# pass .*/# pass 0/' -e "s/^# fail .*/# fail $n/" "$d/tap-$f"
            fi
            code=$(cat "$d/${p}exit-$f" 2>/dev/null || echo "$dcode")
            [ -f "$d/${p}oomin-$f" ] && echo 'oom_kill 1' > "$d/oom-$(cat "$d/${p}oomin-$f")"
            [ -f "$d/${p}oomjunk-$f" ] && echo 'oom_kill' > "$d/oom-$(cat "$d/${p}oomjunk-$f")"
            if [ -f "$d/${p}rcmismatch-$f" ]; then cat "$d/${p}rcmismatch-$f" > "$d/rc-$c-$id"
            elif [ ! -f "$d/${p}lose-$f" ]; then echo "$code" > "$d/rc-$c-$id"; fi
            exit "$code" ;;
        "checks:node -e "*)
            # (core#2143) The engine's stand-ins, held until the pass ends (or gone early): the
            # second (status 500), or the first, which the engine's second stop ends unless steered
            # to survive it.
            case "$what" in *' 500')
                if [ -f "$d/standin2-gone" ]; then sleep "$(cat "$d/standin2-gone")"; exit 1; fi
                sleep 300; exit 0 ;;
            esac
            if [ -f "$d/standin-gone" ]; then sleep "$(cat "$d/standin-gone")"; exit 1; fi
            i=0
            until [ -f "$d/stopped-2" ]; do
                i=$((i + 1)); [ "$i" -gt 3000 ] && exit 0; sleep 0.1
            done
            [ -f "$d/standin-survives" ] && sleep 30
            exit 137 ;;
        "checks:node serve.js")
            [ -f "$d/serve-lost" ] && exit 1
            if [ -f "$d/serve-exit" ]; then
                code=$(cat "$d/serve-exit"); echo "$code" > "$d/rc-$c-$id"; exit "$code"
            fi
            echo serving
            # Gone after it listened: its exec lost (no rc of its own), or a crash of its own.
            if [ -f "$d/serve-gone" ]; then sleep "$(cat "$d/serve-gone")"; exit 1; fi
            if [ -f "$d/serve-crash" ]; then
                sleep "$(cat "$d/serve-crash")"; echo 7 > "$d/rc-$c-$id"; exit 7
            fi
            # (core#2143) The engine's stop (`kill -9 -1` in `checks`) ends it, unless steered to
            # survive.
            i=0
            until [ -f "$d/stopped-1" ]; do
                i=$((i + 1)); [ "$i" -gt 300 ] && exit 0; sleep 0.1
            done
            [ -f "$d/serve-survives" ] && sleep 30
            exit 137 ;;
        "checks:true")
            # (core#2143) The engine's stops (the server's, then the first stand-in's): a
            # `kill -9 -1` that ran only when it exits 0.
            n=$(grep -c ' wicked-argv true$' "$d/calls")
            if [ "$n" = 1 ]; then sf=stop-exit; else sf=stop2-exit; fi
            code=$(cat "$d/$sf" 2>/dev/null || echo 0)
            [ "$code" = 0 ] && : > "$d/stopped-$n"
            echo "$code" > "$d/rc-$c-$id"
            exit "$code" ;;
        checks:*)
            code=$(cat "$d/exit-checks" 2>/dev/null || echo 0)
            # (core#2159) npm itself in the pod, over a package dir with no lockfile.
            case "$what" in "npm ci"*) if [ -f "$d/no-lockfile" ]; then
                echo 'npm error The `npm ci` command can only install with an existing package-lock.json or' >&2
                code=1
            fi ;; esac
            echo "$code" > "$d/rc-$c-$id"
            exit "$code" ;;
        esac ;;
    *) echo "unexpected exec $*" >&2; exit 1 ;;
    esac ;;
*) echo "unexpected kubectl $verb $*" >&2; exit 1 ;;
esac
"#;

    /// A TAP summary as node's reporter ends one.
    pub(crate) fn tap(tests: u32, pass: u32, skipped: u32, todo: u32) -> String {
        format!(
            "TAP version 13\n# Subtest: x\nok 1 - x\n1..{tests}\n# tests {tests}\n# suites 0\n\
             # pass {pass}\n# fail {}\n# cancelled 0\n# skipped {skipped}\n# todo {todo}\n\
             # duration_ms 12.5\n",
            tests - pass - skipped - todo
        )
    }

    /// (core#2159) A lockfile as `npm install --package-lock-only` writes one for the fixture's
    /// `pkg/package.json` (no dependencies).
    pub(crate) const RESOLVED_LOCK: &str = "{\n  \"name\": \"pkg\",\n  \"lockfileVersion\": 3,\n  \
        \"requires\": true,\n  \"packages\": {\n    \"\": {\n      \"name\": \"pkg\"\n    }\n  }\n}\n";

    /// The `node_modules` volume of the fixture's `pkg` over `lock`.
    pub(crate) fn pkg_volume(entries: &[Entry], tree: &str, lock: &[u8]) -> String {
        nm_volume(
            "wicked-checks:test",
            "pkg",
            lock,
            &npm_inputs(entries, lock, tree),
            &[],
        )
    }

    pub(crate) fn spec(files: &[&str]) -> AcceptanceSpec {
        AcceptanceSpec {
            dir: "pkg".into(),
            prepare: vec![vec!["npm".into(), "run".into(), "build".into()]],
            serve: Serve {
                argv: vec!["node".into(), "serve.js".into()],
                env: [
                    ("MCP_PORT".to_string(), PORT.to_string()),
                    ("UPSTREAM_TOKEN".to_string(), SERVE_MARK.to_string()),
                ]
                .into_iter()
                .collect(),
                port: PORT,
            },
            cases: files
                .iter()
                .map(|f| CaseSpec {
                    id: f.trim_end_matches(".mjs").to_string(),
                    file: f.to_string(),
                    timeout_s: 60,
                })
                .collect(),
            texts: files
                .iter()
                .map(|f| {
                    (
                        f.to_string(),
                        format!("// {TEXT_MARK} {f}\nimport {{ test }} from 'node:test';\n"),
                    )
                })
                .collect(),
        }
    }

    pub(crate) struct Fake {
        pub(crate) dir: PathBuf,
        pub(crate) repo: PathBuf,
        pub(crate) floor: Option<ChecksFloor>,
        pub(crate) emitted: Arc<Mutex<Vec<String>>>,
    }

    impl Fake {
        /// A fake over a tree holding `pkg/package.json`, `pkg/serve.js` and `extra`, whose floor
        /// carries `spec`'s case files.
        pub(crate) fn new(spec: &AcceptanceSpec, extra: &[(&str, &str)]) -> Self {
            crate::k8s::floor::test_seam::set_images_ready(true);
            let id = uuid::Uuid::new_v4().simple().to_string();
            let dir = std::env::temp_dir().join(format!("acc-fake-{id}"));
            let repo = dir.join("repo");
            std::fs::create_dir_all(repo.join("pkg")).unwrap();
            let mut files = vec![
                (
                    "pkg/package.json",
                    r#"{"name":"pkg","scripts":{"build":"true"}}"#,
                ),
                (
                    "pkg/serve.js",
                    "require('node:http').createServer().listen(8123);\n",
                ),
            ];
            files.extend_from_slice(extra);
            for (p, body) in &files {
                let f = repo.join(p);
                std::fs::create_dir_all(f.parent().unwrap()).unwrap();
                std::fs::write(f, body).unwrap();
            }
            let git = |args: &[&str]| {
                let o = std::process::Command::new("git")
                    .hardened()
                    .arg("-C")
                    .arg(&repo)
                    .args([
                        "-c",
                        "user.name=t",
                        "-c",
                        "user.email=t@t",
                        "-c",
                        "core.fsmonitor=false",
                    ])
                    .args(args)
                    .output()
                    .unwrap();
                assert!(o.status.success(), "git {args:?}: {o:?}");
                String::from_utf8(o.stdout).unwrap().trim().to_string()
            };
            git(&["init", "-q"]);
            git(&["add", "-A"]);
            git(&["commit", "-q", "-m", "fixture"]);
            let tree = git(&["rev-parse", "HEAD^{tree}"]);
            let git_dir = repo.join(".git");
            let ns = format!("acc-{}", &id[..12]);
            if let Some((_, lock)) = files.iter().find(|(p, _)| *p == "pkg/Cargo.lock") {
                // The run's cargo registry already holds this lockfile's crates.
                let entries = ls_tree(&git_dir, &tree).unwrap();
                let marker = key16(&[
                    b"wicked-checks:test",
                    b"pkg",
                    lock.as_bytes(),
                    &cargo_inputs(&entries, &tree),
                ]);
                mark_filled_for_test(&format!("{ns}/{CARGO_HOME_VOLUME}/{marker}"));
            }
            // (core#2159) `pkg`'s lockfile (the tree's, or else the one the engine resolved for it
            // earlier in the run) and the run's claim its fill already holds.
            let entries = ls_tree(&git_dir, &tree).unwrap();
            let lock = match files.iter().find(|(p, _)| *p == "pkg/package-lock.json") {
                Some((_, lock)) => lock.as_bytes().to_vec(),
                None => {
                    let key = resolve_key(&ns, "wicked-checks:test", "pkg", &entries, &tree);
                    mark_resolved_for_test(&key, RESOLVED_LOCK.as_bytes());
                    RESOLVED_LOCK.as_bytes().to_vec()
                }
            };
            mark_filled_for_test(&format!("{ns}/{}", pkg_volume(&entries, &tree, &lock)));
            let kubectl = dir.join("kubectl");
            crate::test_env::install_stub(&kubectl, KUBECTL);
            let place = crate::k8s::floor::Place {
                kube: crate::k8s::Kube {
                    kubectl,
                    kubeconfig: None,
                    desktop_revision: None,
                    context: "test".into(),
                    owner: "me".into(),
                },
                ns,
                run: "run".into(),
                owned: false,
            };
            let leaf = dir.join("leaf");
            std::fs::create_dir_all(&leaf).unwrap();
            let mut floor = ChecksFloor::for_test(
                place,
                &git_dir,
                &repo,
                &tree,
                &leaf,
                vec![String::new(), "pkg".into()],
                // The acceptance floor's install: `npm ci` at the manifest's dir.
                vec![spec.dir.clone()],
            )
            .unwrap();
            floor.set_acceptance(spec.texts.clone());
            Fake {
                dir,
                repo,
                floor: Some(floor),
                emitted: Arc::new(Mutex::new(Vec::new())),
            }
        }

        /// Steer the fake: write `body` to its control file `name`.
        pub(crate) fn set(&self, name: &str, body: &str) {
            std::fs::write(self.dir.join(name), body).unwrap();
        }

        /// The pass, ending at `deadline`; then the floor is dropped (its teardown).
        pub(crate) fn pass_until(&mut self, spec: &AcceptanceSpec, deadline: Instant) -> RawRun {
            self.pass_with(spec, deadline, None)
        }

        /// [`Self::pass_until`] under the run's `stop`.
        pub(crate) fn pass_with(
            &mut self,
            spec: &AcceptanceSpec,
            deadline: Instant,
            stop: Option<&crate::repo_checks::FloorStop>,
        ) -> RawRun {
            let emitted = self.emitted.clone();
            let emit = move |l: &str| emitted.lock().unwrap().push(l.to_string());
            let raw = crate::acceptance_floor::pass(
                self.floor.as_ref().unwrap(),
                &self.repo,
                spec,
                stop,
                &emit,
                deadline,
            );
            drop(self.floor.take());
            raw
        }

        pub(crate) fn pass(&mut self, spec: &AcceptanceSpec) -> RawRun {
            self.pass_until(spec, Instant::now() + Duration::from_secs(1800))
        }

        pub(crate) fn calls(&self) -> Vec<String> {
            std::fs::read_to_string(self.dir.join("calls"))
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect()
        }

        /// The index of the first call containing every one of `parts`.
        pub(crate) fn at(&self, parts: &[&str]) -> usize {
            let calls = self.calls();
            calls
                .iter()
                .position(|c| parts.iter().all(|p| c.contains(p)))
                .unwrap_or_else(|| panic!("no call with {parts:?} in {calls:#?}"))
        }

        /// The calls that ran case `file` against the server.
        pub(crate) fn case_runs(&self, file: &str) -> usize {
            self.runs(file, 0)
        }

        /// (core#2143) The calls that ran case `file`'s negative control against the first
        /// stand-in: after the engine's no-op check that stops the server, before its second.
        pub(crate) fn control_runs(&self, file: &str) -> usize {
            self.runs(file, 1)
        }

        /// (core#2143) The calls that ran case `file` against the second stand-in.
        pub(crate) fn control2_runs(&self, file: &str) -> usize {
            self.runs(file, 2)
        }

        /// The runs of `file` in a phase: 0 against the server, then after each stop.
        fn runs(&self, file: &str, phase: usize) -> usize {
            let end = format!("wicked-argv {}", case_argv(file).join(" "));
            let mut seen = 0;
            let mut n = 0;
            for c in self.calls() {
                if c.ends_with(" wicked-argv true") {
                    seen += 1;
                } else if seen == phase && c.starts_with("exec cases ") && c.ends_with(&end) {
                    n += 1;
                }
            }
            n
        }

        pub(crate) fn applied(&self, kind: &str) -> serde_json::Value {
            let name = std::fs::read_dir(&self.dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .find(|n| n.starts_with("applied-") && n.ends_with(&format!("-{kind}.json")))
                .unwrap_or_else(|| panic!("no {kind} applied"));
            let list: serde_json::Value =
                serde_json::from_slice(&std::fs::read(self.dir.join(name)).unwrap()).unwrap();
            list["items"][0].clone()
        }

        /// (core#2159) The applied Pod whose name starts with `prefix`.
        pub(crate) fn applied_named(&self, prefix: &str) -> serde_json::Value {
            std::fs::read_dir(&self.dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| {
                    let n = e.file_name().to_string_lossy().into_owned();
                    n.starts_with("applied-") && n.ends_with("-Pod.json")
                })
                .map(|e| {
                    let list: serde_json::Value =
                        serde_json::from_slice(&std::fs::read(e.path()).unwrap()).unwrap();
                    list["items"][0].clone()
                })
                .find(|p| {
                    p["metadata"]["name"]
                        .as_str()
                        .is_some_and(|n| n.starts_with(prefix))
                })
                .unwrap_or_else(|| panic!("no Pod {prefix}* applied"))
        }

        /// The fake's own id (its dir's suffix): a namespace name no other fake shares.
        pub(crate) fn id(&self) -> String {
            let name = self.dir.file_name().unwrap().to_string_lossy().into_owned();
            name.trim_start_matches("acc-fake-")[..12].to_string()
        }

        /// `git <args>` in the fixture's checkout: its trimmed output.
        pub(crate) fn git(&self, args: &[&str]) -> String {
            let o = std::process::Command::new("git")
                .hardened()
                .arg("-C")
                .arg(&self.repo)
                .args(["-c", "core.fsmonitor=false"])
                .args(args)
                .output()
                .unwrap();
            assert!(o.status.success(), "git {args:?}: {o:?}");
            String::from_utf8(o.stdout).unwrap().trim().to_string()
        }

        /// The fixture's tree: its entries and id.
        pub(crate) fn tree(&self) -> (Vec<Entry>, String) {
            let tree = self.git(&["rev-parse", "HEAD^{tree}"]);
            (ls_tree(&self.repo.join(".git"), &tree).unwrap(), tree)
        }

        /// (core#2159) Another floor over the fixture's tree, in namespace `ns`, whose declared
        /// `npm ci` installs are at `resolve_dirs`.
        pub(crate) fn floor_in(
            &self,
            ns: &str,
            resolve_dirs: &[&str],
        ) -> Result<ChecksFloor, String> {
            let place = crate::k8s::floor::Place {
                kube: crate::k8s::Kube {
                    kubectl: self.dir.join("kubectl"),
                    kubeconfig: None,
                    desktop_revision: None,
                    context: "test".into(),
                    owner: "me".into(),
                },
                ns: ns.to_string(),
                run: "run".into(),
                owned: false,
            };
            let leaf = self.dir.join(format!("leaf-{ns}"));
            std::fs::create_dir_all(&leaf).unwrap();
            ChecksFloor::for_test(
                place,
                &self.repo.join(".git"),
                &self.repo,
                &self.tree().1,
                &leaf,
                vec![String::new(), "pkg".into()],
                resolve_dirs.iter().map(|d| d.to_string()).collect(),
            )
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            drop(self.floor.take());
            crate::k8s::floor::test_seam::set_images_ready(false);
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// The engine's fixed argv for one case.
    pub(crate) fn case_argv(file: &str) -> Vec<String> {
        [
            "node",
            "--disable-sigusr1",
            "--test",
            "--test-reporter=tap",
            &format!("/wicked-accept/{file}"),
        ]
        .map(String::from)
        .to_vec()
    }

    pub(crate) fn not_run(
        o: &crate::qe_acceptance::cases::CaseOutcome,
    ) -> Option<(crate::qe_acceptance::cases::NotRunClass, String)> {
        match o {
            crate::qe_acceptance::cases::CaseOutcome::NotRun { class, reason } => {
                Some((*class, reason.clone()))
            }
            _ => None,
        }
    }
}

/// (core#2159) A package with a `package.json` and no lockfile (row 24's generated `notes/`): its
/// declared case runs. The install is the fill's `npm ci` from the lockfile the engine resolved,
/// mounted read-only at `pkg/node_modules`; `npm ci` never runs in the pod (where npm refuses with
/// no lockfile, and the case was `not_run`, infra). The tree and its checkout stay as they were.
#[cfg(unix)]
#[test]
fn a_package_with_no_lockfile_runs_its_declared_cases_2159() {
    use crate::qe_acceptance::cases::CaseOutcome;
    use acceptance_fake::*;
    let spec = spec(&["a.mjs"]);
    let mut f = Fake::new(&spec, &[]);
    f.set("no-lockfile", "");
    f.set("tap-a.mjs", &tap(1, 1, 0, 0));
    let raw = f.pass(&spec);
    let calls = f.calls();
    assert_eq!(raw.not_run, None, "{raw:?}\n{calls:#?}");
    assert_eq!(raw.cases.len(), 1);
    assert_eq!(
        raw.cases[0].outcome,
        CaseOutcome::Pass,
        "{:?}",
        raw.cases[0]
    );
    assert!(
        calls.iter().all(|c| !c.contains("wicked-argv npm ci")),
        "{calls:#?}"
    );
    let install = f.at(&[
        "exec checks /bin/sh",
        "/work/head/pkg",
        "the floor cache volume wfloor-nm-",
        "(filled by `npm ci --ignore-scripts --no-audit --no-fund` from the lockfile the engine \
         resolved with `npm install --package-lock-only --ignore-scripts --allow-git=none \
         --no-audit --no-fund` in an install container",
    ]);
    assert!(install < f.at(&["wicked-argv npm run build"]), "{calls:#?}");
    let pod = f.applied("Pod");
    let mounts = pod["spec"]["containers"][0]["volumeMounts"]
        .as_array()
        .unwrap();
    assert!(
        mounts
            .iter()
            .any(|m| m["mountPath"] == "/work/head/pkg/node_modules" && m["readOnly"] == true),
        "{pod}"
    );
    assert_eq!(f.git(&["status", "--porcelain", "--ignored"]), "");
}

/// (core#2159) Cold, with nothing of the run cached: the engine resolves the lockfile in a
/// networked pod with no claim and the fixed argv, reads it back, keys the volume on it as on a
/// tree's own, and fills that volume with `npm ci` from a copy holding the lockfile at
/// `pkg/package-lock.json`. The second floor over the tree starts neither again. Nothing is
/// written into the tree or the checkout.
#[cfg(unix)]
#[test]
fn the_engine_resolves_then_fills_from_the_lockfile_once_per_tree_2159() {
    use acceptance_fake::*;
    let spec = spec(&["a.mjs"]);
    let f = Fake::new(&spec, &[]);
    f.set("resolved-lock", RESOLVED_LOCK);
    let (entries, tree) = f.tree();
    let volume = pkg_volume(&entries, &tree, RESOLVED_LOCK.as_bytes());
    let ns = format!("acc-r2159-{}", f.id());
    let count = |part: &str| f.calls().iter().filter(|c| c.contains(part)).count();
    assert_eq!(
        count("package-lock-only"),
        0,
        "the fake's own floor reused its run's lockfile"
    );
    let floor = f.floor_in(&ns, &["pkg"]).unwrap();
    let plan = floor.plan(Tree::Head).unwrap();
    assert_eq!(
        plan.nm
            .iter()
            .map(|m| (
                m.dir.as_str(),
                m.resolved_lock.is_some(),
                m.volume.as_str(),
                m.failed.is_none()
            ))
            .collect::<Vec<_>>(),
        [("pkg", true, volume.as_str(), true)]
    );
    let resolve = f.at(&[
        "sh -c",
        "cd '/work/t/pkg'",
        "npm install --package-lock-only --ignore-scripts --allow-git=none --no-audit --no-fund \
         > /tmp/resolve.log",
        "echo WICKED-LOCK; cat package-lock.json; echo; echo WICKED-LOCK-END",
    ]);
    let fill = f.at(&[
        "sh -c",
        "if ! npm ci --ignore-scripts --no-audit --no-fund >",
    ]);
    assert!(resolve < fill, "{:#?}", f.calls());
    assert!(filled_for_test(&format!("{ns}/{volume}")));
    let resolve_pod = f.applied_named("resolve-");
    assert!(
        resolve_pod["spec"]["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v.get("persistentVolumeClaim").is_none()),
        "the resolve mounts no claim: {resolve_pod}"
    );
    let env: Vec<(String, String)> = resolve_pod["spec"]["containers"][0]["env"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["name"].as_str().unwrap().to_string(),
                e["value"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    for (k, v) in RESOLVE_ENV {
        assert!(
            env.contains(&(k.to_string(), v.to_string())),
            "{k}={v}: {env:?}"
        );
    }
    // The fill's copy: the engine's lockfile first, then the tree's own files.
    let out = f.dir.join("fill-unpacked");
    std::fs::create_dir_all(&out).unwrap();
    let st = std::process::Command::new("tar")
        .hardened()
        .arg("-x")
        .arg("-f")
        .arg(f.dir.join("fill-stdin"))
        .arg("-C")
        .arg(&out)
        .status()
        .unwrap();
    assert!(st.success());
    assert_eq!(
        std::fs::read_to_string(out.join("pkg/package-lock.json")).unwrap(),
        RESOLVED_LOCK
    );
    assert!(out.join("pkg/package.json").is_file());
    drop(floor);
    let again = f.floor_in(&ns, &["pkg"]).unwrap();
    assert_eq!(again.plan(Tree::Head).unwrap().nm[0].volume, volume);
    assert_eq!(
        count("package-lock-only"),
        1,
        "the same inputs reuse the lockfile"
    );
    assert_eq!(count("if ! npm ci"), 1, "and the filled volume");
    assert!(!f.repo.join("pkg/package-lock.json").exists());
    assert_eq!(f.git(&["status", "--porcelain", "--ignored"]), "");
}

/// (core#2159) A resolve npm could not finish, or a lockfile that does not parse, refuses the
/// floor with its reason; nothing is filled.
#[cfg(unix)]
#[test]
fn a_resolve_that_fails_refuses_the_floor_by_name_2159() {
    use acceptance_fake::*;
    let spec = spec(&["a.mjs"]);
    let f = Fake::new(&spec, &[]);
    f.set(
        "resolve-fail",
        "npm error 404 Not Found - GET https://registry.npmjs.org/nope\n",
    );
    let err = f
        .floor_in(&format!("acc-f2159-{}", f.id()), &["pkg"])
        .err()
        .unwrap();
    assert!(
        err.starts_with(
            "`npm install --package-lock-only --ignore-scripts --allow-git=none --no-audit \
             --no-fund` could not resolve a lockfile for `pkg/package.json`: npm error 404"
        ),
        "{err}"
    );
    std::fs::remove_file(f.dir.join("resolve-fail")).unwrap();
    f.set("resolved-lock", "not json");
    let err = f
        .floor_in(&format!("acc-j2159-{}", f.id()), &["pkg"])
        .err()
        .unwrap();
    assert!(
        err.contains("printed a lockfile that does not parse"),
        "{err}"
    );
    assert_eq!(
        f.calls()
            .iter()
            .filter(|c| c.contains("if ! npm ci"))
            .count(),
        0
    );
}

/// (core#2159) Only the acceptance floor's install opts in: a repository floor's `npm ci` (over
/// a lockfile its host checkout has) never resolves. The memo is per namespace and tree, and goes
/// with its namespace.
#[test]
fn only_the_acceptance_install_opts_in_and_the_memo_is_per_tree_2159() {
    let check = |argv: &[&str], source: &str| RepoCheck {
        name: "install".into(),
        argv: argv.iter().map(|a| a.to_string()).collect(),
        source: source.into(),
        timeout_s: None,
        dir: "pkg".into(),
    };
    let mut detected = vec![
        check(
            &["npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund"],
            "package-lock.json (node_modules absent)",
        ),
        check(&["npm", "ci"], "package.json"),
    ];
    assert!(resolve_dirs(&detected).is_empty());
    detected.push(check(
        &["npm", "ci"],
        crate::acceptance_floor::INSTALL_SOURCE,
    ));
    assert_eq!(resolve_dirs(&detected), ["pkg"]);
    let e = |oid: &str| Entry {
        mode: 0o100644,
        oid: oid.into(),
        path: "pkg/package.json".into(),
    };
    let a = resolve_key("ns-a", "img", "pkg", &[e("1")], "t1");
    assert_ne!(a, resolve_key("ns-a", "img", "pkg", &[e("1")], "t2"));
    assert_ne!(a, resolve_key("ns-a", "img", "pkg", &[e("2")], "t1"));
    assert_ne!(a, resolve_key("ns-b", "img", "pkg", &[e("1")], "t1"));
    mark_resolved_for_test(&a, b"{}");
    assert_eq!(resolved_lock(&a), Some(b"{}".to_vec()));
    forget_namespace("ns-a");
    assert_eq!(resolved_lock(&a), None);
}

/// (core#2159) The lockfile the engine resolved is vetted as a tree's own: one that installs a git
/// dependency (whose `prepare` npm runs even with scripts off) refuses the floor, by name, and
/// nothing is filled from it.
#[cfg(unix)]
#[test]
fn a_resolved_lockfile_with_a_git_dependency_is_refused_2159() {
    use acceptance_fake::*;
    let spec = spec(&["a.mjs"]);
    let f = Fake::new(&spec, &[]);
    f.set(
        "resolved-lock",
        r#"{"name":"pkg","lockfileVersion":3,"packages":{"":{"name":"pkg"},"node_modules/x":{"version":"1.0.0","resolved":"git+ssh://git@github.com/a/x.git#abc"}}}"#,
    );
    let err = f
        .floor_in(&format!("acc-g2159-{}", f.id()), &["pkg"])
        .err()
        .unwrap();
    assert_eq!(
        err,
        "the lockfile `npm install --package-lock-only --ignore-scripts --allow-git=none --no-audit \
         --no-fund` resolved for `pkg/package.json` installs a git dependency \
         (git+ssh://git@github.com/a/x.git#abc), whose `prepare` script npm runs even with \
         scripts off; the container floor's networked installer does not run repository-chosen \
         code"
    );
    assert!(
        f.calls()
            .iter()
            .all(|c| !c.contains("WICKED-FILL-START; if ! npm ci")),
        "no fill ran"
    );
}

/// (core#2159) Plan rows: a dir with its own lockfile installs from it (no resolve); a dir with
/// no lockfile and no declared `npm ci` (the repository floor over a complete host
/// `node_modules`) mounts nothing there and starts no pod.
#[cfg(unix)]
#[test]
fn only_a_declared_npm_ci_with_no_lockfile_resolves_one_2159() {
    use acceptance_fake::*;
    let spec = spec(&["a.mjs"]);
    let locked = Fake::new(&spec, &[("pkg/package-lock.json", RESOLVED_LOCK)]);
    let (entries, tree) = locked.tree();
    let plan = locked.floor.as_ref().unwrap().plan(Tree::Head).unwrap();
    assert_eq!(
        plan.nm
            .iter()
            .map(|m| (m.dir.as_str(), m.resolved_lock.is_some(), m.volume.clone()))
            .collect::<Vec<_>>(),
        [(
            "pkg",
            false,
            pkg_volume(&entries, &tree, RESOLVED_LOCK.as_bytes())
        )]
    );
    assert!(locked
        .calls()
        .iter()
        .all(|c| !c.contains("package-lock-only")));
    let f = Fake::new(&spec, &[]);
    let before = f.calls().len();
    let undeclared = f.floor_in(&format!("acc-u2159-{}", f.id()), &[]).unwrap();
    assert!(undeclared.plan(Tree::Head).unwrap().nm.is_empty());
    assert_eq!(f.calls().len(), before, "no pod ran");
}

/// (core#2162) A seat's fill of the fake's package `dir`, in namespace `ns`, through the seat's
/// own route: [`seat_package`] (a package it may not fill is its `Skip`, as
/// [`seat_node_modules`] records it), then [`fill_seat_package`].
#[cfg(unix)]
fn seat_fill(f: &acceptance_fake::Fake, ns: &str, dir: &str) -> Result<SeatNm, String> {
    let place = fake_place(f, ns);
    let git_dir = f.repo.join(".git");
    let filler = fake_filler(&place, &git_dir);
    let (entries, tree) = f.tree();
    match seat_package(&git_dir, &tree, &entries, dir)? {
        Ok(p) => fill_seat_package(&filler, &tree, &entries, &p),
        Err(why) => Ok(SeatNm::Skip(why)),
    }
}

/// (core#2162) The fake's cluster, in namespace `ns`.
#[cfg(unix)]
fn fake_place(f: &acceptance_fake::Fake, ns: &str) -> crate::k8s::floor::Place {
    crate::k8s::floor::Place {
        kube: crate::k8s::Kube {
            kubectl: f.dir.join("kubectl"),
            kubeconfig: None,
            desktop_revision: None,
            context: "test".into(),
            owner: "me".into(),
        },
        ns: ns.to_string(),
        run: "run".into(),
        owned: false,
    }
}

/// (core#2162) A seat's filler over `place`, with the fake floor's images.
#[cfg(unix)]
fn fake_filler<'a>(place: &'a crate::k8s::floor::Place, git_dir: &'a Path) -> Filler<'a> {
    Filler {
        place,
        tag: "wicked-checks:test",
        floor_image: "wicked-floor:test",
        memory: "6g",
        git_dir,
    }
}

/// (core#2162) The text of `rel` in the copy the fake's last fill pod read.
#[cfg(unix)]
fn fill_copy_file(f: &acceptance_fake::Fake, rel: &str) -> Option<String> {
    let out = f
        .dir
        .join(format!("fill-unpacked-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&out).unwrap();
    let st = std::process::Command::new("tar")
        .hardened()
        .arg("-x")
        .arg("-f")
        .arg(f.dir.join("fill-stdin"))
        .arg("-C")
        .arg(&out)
        .status()
        .unwrap();
    assert!(st.success());
    std::fs::read_to_string(out.join(rel)).ok()
}

/// (core#2162) A seat package with a `package.json` and no lockfile (row 24's generated `notes/`)
/// gets the floor's own claim: the engine resolves the lockfile as for the acceptance floor (the
/// same resolve, memo and key), keys the claim on it and fills it from a copy holding it at
/// `pkg/package-lock.json`. The acceptance floor of the same run and tree then reuses both.
/// Nothing is written into the tree or the checkout.
#[cfg(unix)]
#[test]
fn a_seat_package_with_no_lockfile_gets_the_resolved_claim_2162() {
    use acceptance_fake::*;
    let spec = spec(&["a.mjs"]);
    let f = Fake::new(&spec, &[]);
    f.set("resolved-lock", RESOLVED_LOCK);
    let (entries, tree) = f.tree();
    let volume = pkg_volume(&entries, &tree, RESOLVED_LOCK.as_bytes());
    let ns = format!("seat-r2162-{}", f.id());
    let count = |part: &str| f.calls().iter().filter(|c| c.contains(part)).count();
    assert_eq!(count("package-lock-only"), 0);
    let got = seat_fill(&f, &ns, "pkg").unwrap();
    let SeatNm::Claim {
        claim,
        hit,
        resolved,
        ..
    } = &got
    else {
        panic!("the seat gets a claim: {got:?}");
    };
    assert_eq!(
        (claim.as_str(), *hit, *resolved),
        (volume.as_str(), false, true)
    );
    assert_eq!(count("package-lock-only"), 1);
    assert_eq!(count("if ! npm ci"), 1);
    assert_eq!(
        fill_copy_file(&f, "pkg/package-lock.json").as_deref(),
        Some(RESOLVED_LOCK)
    );
    let floor = f.floor_in(&ns, &["pkg"]).unwrap();
    assert_eq!(floor.plan(Tree::Head).unwrap().nm[0].volume, volume);
    assert_eq!(
        count("package-lock-only"),
        1,
        "the floor reuses the lockfile"
    );
    assert_eq!(count("if ! npm ci"), 1, "and the filled claim");
    drop(floor);
    assert!(!f.repo.join("pkg/package-lock.json").exists());
    assert_eq!(f.git(&["status", "--porcelain", "--ignored"]), "");
}

/// (core#2162) Through the seat's own route over a worktree that ignores node_modules: the tree's
/// snapshot, the package set and its gates ([`seat_ready`]), the fills ([`fill_ready`]) and the
/// provisioning the seat is told and mounts ([`seat_provisioned`]): a lockless package's claim is
/// the seat's, named as resolved. A lockless root is resolved at the root.
#[cfg(unix)]
#[test]
fn a_lockless_package_reaches_the_seats_mounts_2162() {
    use acceptance_fake::*;
    let spec = spec(&["a.mjs"]);
    let f = Fake::new(&spec, &[(".gitignore", "node_modules/\n")]);
    f.set("resolved-lock", RESOLVED_LOCK);
    let git_dir = f.repo.join(".git");
    let snap = crate::worktree_guard::snapshot_through(&f.repo, &git_dir).unwrap();
    let entries = ls_tree(&git_dir, &snap.tree).unwrap();
    let (ready, t) = seat_ready(&f.repo, &git_dir, &snap.tree, &entries).unwrap();
    assert_eq!(
        ready.iter().map(|p| p.dir.as_str()).collect::<Vec<_>>(),
        ["pkg"]
    );
    let place = fake_place(&f, &format!("seat-m2162-{}", f.id()));
    let t = fill_ready(
        &fake_filler(&place, &git_dir),
        &snap.tree,
        &entries,
        ready,
        t,
    )
    .unwrap();
    let (p, claims) = seat_provisioned(t, 0);
    let volume = pkg_volume(&entries, &snap.tree, RESOLVED_LOCK.as_bytes());
    assert_eq!(claims, vec![("pkg".to_string(), volume.clone())]);
    assert_eq!(
        p,
        crate::seat_deps::Provisioned::Installed {
            platform: format!(
                "linux pods; pkg/node_modules from a lockfile the engine resolved (the tree has \
                 none), the run's read-only cache {volume}"
            ),
            argv: NPM_FILL.iter().map(|s| s.to_string()).collect(),
            duration_ms: 0,
            restored: Vec::new(),
        }
    );
    assert_eq!(f.git(&["status", "--porcelain", "--ignored"]), "");

    // The root, with no lockfile: resolved and filled at the root.
    let root = Fake::new(&spec, &[("package.json", r#"{"name":"root"}"#)]);
    root.set("resolved-lock", RESOLVED_LOCK);
    let got = seat_fill(&root, &format!("seat-root2162-{}", root.id()), "").unwrap();
    let SeatNm::Claim {
        claim,
        resolved: true,
        ..
    } = &got
    else {
        panic!("the root gets a resolved claim: {got:?}");
    };
    let claim = claim.clone();
    assert!(root
        .calls()
        .iter()
        .any(|c| c.contains("cd '/work/t';") && c.contains("--package-lock-only")));
    assert_eq!(
        fill_copy_file(&root, "package-lock.json").as_deref(),
        Some(RESOLVED_LOCK)
    );
    let (p, _) = seat_provisioned(
        SeatTree {
            packages: vec![(String::new(), got)],
            left_out: Vec::new(),
        },
        0,
    );
    let crate::seat_deps::Provisioned::Installed { platform, .. } = &p else {
        panic!("{p:?}");
    };
    assert_eq!(
        platform,
        &format!(
            "linux pods, the run's read-only cache {claim}, from a lockfile the engine resolved \
             (the tree has none)"
        )
    );
}

/// (core#2162) The gates before any pod, in a tree that mixes packages with and without a
/// lockfile: a lockless package that its repository does not ignore is its own skip, and the
/// locked package beside it is still filled (before, the lockless one was no package); a lockless
/// root whose `.wicked/checks.json` does not parse is its own skip too, never the tree's error.
#[cfg(unix)]
#[test]
fn a_lockless_packages_refusal_is_its_own_2162() {
    let repo = |files: &[(&str, &str)]| {
        let root = std::env::temp_dir().join(format!("seat-mix-{}", uuid::Uuid::new_v4()));
        for (rel, body) in files {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
        let git = |args: &[&str]| {
            // spawn-audit: test-only — builds the fixture repository.
            let o = std::process::Command::new("git")
                .hardened()
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .current_dir(&root)
                .output()
                .unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        };
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        git(&["commit", "-qm", "base"]);
        root
    };
    let ready_of = |root: &Path| {
        let gd = root.join(".git");
        let snap = crate::worktree_guard::snapshot_through(root, &gd).unwrap();
        let entries = ls_tree(&gd, &snap.tree).unwrap();
        match seat_ready(root, &gd, &snap.tree, &entries) {
            Ok((ready, t)) if !ready.is_empty() => (
                ready.into_iter().map(|p| p.dir).collect::<Vec<_>>(),
                t.packages
                    .into_iter()
                    .map(|(d, nm)| match nm {
                        SeatNm::Skip(why) => (d, why),
                        other => panic!("{other:?}"),
                    })
                    .collect::<Vec<_>>(),
            ),
            Ok((_, t)) => panic!("nothing to fill: {t:?}"),
            Err(e) => panic!("{e}"),
        }
    };
    let lock = r#"{"lockfileVersion":3,"packages":{}}"#;
    let mixed = repo(&[
        ("Cargo.toml", "[package]\n"),
        ("app/.gitignore", "node_modules/\n"),
        ("app/package.json", r#"{"name":"app"}"#),
        ("app/package-lock.json", lock),
        ("fixtures/example/package.json", r#"{"name":"example"}"#),
    ]);
    assert_eq!(
        ready_of(&mixed),
        (
            vec!["app".to_string()],
            vec![(
                "fixtures/example".to_string(),
                "the repository does not ignore node_modules (the seat's would be written back)"
                    .to_string()
            )]
        )
    );
    let bad_root = repo(&[
        (".gitignore", "node_modules/\n"),
        ("package.json", r#"{"name":"root"}"#),
        (crate::repo_checks::CONFIG_PATH, "{not json"),
        ("app/package.json", r#"{"name":"app"}"#),
        ("app/package-lock.json", lock),
    ]);
    let (ready, skipped) = ready_of(&bad_root);
    assert_eq!(ready, vec!["app".to_string()]);
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].0, "");
    for r in [mixed, bad_root] {
        let _ = std::fs::remove_dir_all(r);
    }
}

/// (core#2162) A seat package with its own lockfile is filled from it, unchanged: no resolve, the
/// claim keyed on the tree's lockfile, and the fill's copy holds the tree's bytes.
#[cfg(unix)]
#[test]
fn a_seat_package_with_its_own_lockfile_is_filled_from_it_unchanged_2162() {
    use acceptance_fake::*;
    let own = r#"{"name":"pkg","lockfileVersion":3,"requires":true,"packages":{"":{"name":"pkg","version":"1.0.0"}}}"#;
    let spec = spec(&["a.mjs"]);
    let f = Fake::new(&spec, &[("pkg/package-lock.json", own)]);
    f.set("resolved-lock", RESOLVED_LOCK);
    let (entries, tree) = f.tree();
    let got = seat_fill(&f, &format!("seat-o2162-{}", f.id()), "pkg").unwrap();
    let SeatNm::Claim {
        claim, resolved, ..
    } = &got
    else {
        panic!("the seat gets a claim: {got:?}");
    };
    assert_eq!(claim, &pkg_volume(&entries, &tree, own.as_bytes()));
    assert!(!resolved);
    assert!(f.calls().iter().all(|c| !c.contains("package-lock-only")));
    assert_eq!(
        fill_copy_file(&f, "pkg/package-lock.json").as_deref(),
        Some(own)
    );
}

/// (core#2162) A resolve npm could not finish, or a resolved lockfile that installs a git
/// dependency, is the seat package's named skip (never an error of the tree, never a crash), and
/// nothing is filled.
#[cfg(unix)]
#[test]
fn a_seat_resolve_or_vet_that_fails_is_a_named_skip_2162() {
    use acceptance_fake::*;
    let spec = spec(&["a.mjs"]);
    let f = Fake::new(&spec, &[]);
    f.set(
        "resolve-fail",
        "npm error 404 Not Found - GET https://registry.npmjs.org/nope\n",
    );
    let got = seat_fill(&f, &format!("seat-f2162-{}", f.id()), "pkg").unwrap();
    let SeatNm::Skip(why) = &got else {
        panic!("a named skip: {got:?}");
    };
    assert!(
        why.starts_with(
            "`npm install --package-lock-only --ignore-scripts --allow-git=none --no-audit \
             --no-fund` could not resolve a lockfile for `pkg/package.json`: npm error 404"
        ),
        "{why}"
    );
    // A failed resolve is not remembered: the next attempt of the run resolves again.
    std::fs::remove_file(f.dir.join("resolve-fail")).unwrap();
    f.set("resolved-lock", RESOLVED_LOCK);
    let again = seat_fill(&f, &format!("seat-f2162-{}", f.id()), "pkg").unwrap();
    assert!(
        matches!(again, SeatNm::Claim { resolved: true, .. }),
        "{again:?}"
    );
    f.set(
        "resolved-lock",
        r#"{"name":"pkg","lockfileVersion":3,"packages":{"":{"name":"pkg"},"node_modules/x":{"version":"1.0.0","resolved":"git+ssh://git@github.com/a/x.git#abc"}}}"#,
    );
    let got = seat_fill(&f, &format!("seat-g2162-{}", f.id()), "pkg").unwrap();
    let SeatNm::Skip(why) = &got else {
        panic!("a named skip: {got:?}");
    };
    assert_eq!(
        why,
        "the lockfile `npm install --package-lock-only --ignore-scripts --allow-git=none \
         --no-audit --no-fund` resolved for `pkg/package.json` installs a git dependency \
         (git+ssh://git@github.com/a/x.git#abc), whose `prepare` npm runs even with scripts off"
    );
    // As the provisioning says it, beside a filled package.
    let (p, _) = seat_provisioned(
        SeatTree {
            packages: vec![
                (
                    String::new(),
                    SeatNm::Claim {
                        claim: "wfloor-nm-r".into(),
                        hit: true,
                        native: None,
                        resolved: false,
                    },
                ),
                ("pkg".into(), got),
            ],
            left_out: Vec::new(),
        },
        0,
    );
    let crate::seat_deps::Provisioned::AlreadyFor(platform) = &p else {
        panic!("{p:?}");
    };
    assert!(
        platform.contains("pkg/ not filled (the lockfile `npm install --package-lock-only"),
        "{platform}"
    );
    assert_eq!(
        f.calls()
            .iter()
            .filter(|c| c.contains("if ! npm ci"))
            .count(),
        1,
        "only the retried resolve filled"
    );
}

/// (core#2162) The seat package set with packages that have no lockfile: each is a package, after
/// the locked ones (the cap leaves them out first); one never displaces a locked package it holds
/// or lies in, and one inside another package is that package's.
#[test]
fn a_package_with_no_lockfile_never_displaces_a_locked_one_2162() {
    let e = |p: &str| Entry {
        mode: 0o100644,
        oid: "1".into(),
        path: p.into(),
    };
    let none = |_: &str| false;
    let entries = vec![
        e("a/package.json"),
        // A lockless package holding a locked one: the locked one is the package.
        e("tools/package.json"),
        e("tools/x/package.json"),
        e("tools/x/package-lock.json"),
        // Inside a locked package, or inside a lockless one: the outer one's.
        e("notes/package.json"),
        e("notes/package-lock.json"),
        e("notes/fixture/package.json"),
        e("srv/package.json"),
        e("srv/test/fixture/package.json"),
        // pnpm's, and a member of it with no lockfile: neither is npm's.
        e("p/package.json"),
        e("p/pnpm-lock.yaml"),
        e("p/packages/ui/package.json"),
    ];
    assert_eq!(
        seat_package_dirs(&entries, &none),
        (
            ["notes", "tools/x", "a", "srv"].map(String::from).to_vec(),
            Vec::<String>::new()
        )
    );
    // Under a pnpm or yarn root no lockless package is npm's; a locked one still is (as before).
    for root_lock in ["pnpm-lock.yaml", "yarn.lock"] {
        let rooted = vec![
            e("package.json"),
            e(root_lock),
            e("apps/a/package.json"),
            e("examples/demo/package.json"),
            e("examples/demo/package-lock.json"),
        ];
        assert_eq!(
            seat_package_dirs(&rooted, &none).0,
            ["", "examples/demo"].map(String::from).to_vec(),
            "{root_lock}"
        );
    }
    let mut capped: Vec<Entry> = (0..8).map(|i| e(&format!("l{i}/package.json"))).collect();
    capped.push(e("z/package.json"));
    capped.push(e("z/npm-shrinkwrap.json"));
    let (kept, left) = seat_package_dirs(&capped, &none);
    assert_eq!(kept[0], "z", "the locked package is kept under the cap");
    assert_eq!(left, vec!["l7".to_string()]);
    // A resolved claim reads as one.
    let (p, _) = seat_provisioned(
        SeatTree {
            packages: vec![(
                "notes".into(),
                SeatNm::Claim {
                    claim: "wfloor-nm-n".into(),
                    hit: false,
                    native: None,
                    resolved: true,
                },
            )],
            left_out: Vec::new(),
        },
        0,
    );
    let crate::seat_deps::Provisioned::Installed { platform, .. } = &p else {
        panic!("{p:?}");
    };
    assert_eq!(
        platform,
        "linux pods; notes/node_modules from a lockfile the engine resolved (the tree has none), \
         the run's read-only cache wfloor-nm-n"
    );
}

/// (core#2109, T5) The pass in order: the ConfigMap, the pod, its offline proof, the tree copied in
/// (no overlay), the `cases` self-check, install, prepare and serve in `checks`, the ready probe
/// from `cases`, then each case in `cases` with exactly the engine's argv. The case text reaches
/// the pod only on the ConfigMap; a `serve.env` value only on the serve exec. Teardown deletes the
/// pod, then the ConfigMap.
#[cfg(unix)]
#[test]
fn an_acceptance_pass_serves_in_checks_and_runs_cases_in_cases_2109() {
    use crate::qe_acceptance::cases::CaseOutcome;
    use acceptance_fake::*;
    let spec = spec(&["a.mjs", "b.mjs"]);
    let mut f = Fake::new(&spec, &[]);
    f.set("tap-a.mjs", &tap(2, 2, 0, 0));
    f.set("tap-b.mjs", &tap(1, 1, 0, 0));
    let raw = f.pass(&spec);
    let calls = f.calls();
    assert_eq!(raw.not_run, None, "{raw:?}\n{calls:#?}");
    assert!(raw.serve.ready, "{raw:?}");
    assert_eq!(
        raw.runner.as_ref().map(|r| r.runner.as_str()),
        Some("container")
    );
    assert_eq!(raw.cases.len(), 2);
    for c in &raw.cases {
        assert_eq!(c.outcome, CaseOutcome::Pass, "{c:?}");
        assert_eq!(c.exit, Some(0));
    }
    assert_eq!(raw.cases[0].tap.map(|t| (t.tests, t.pass)), Some((2, 2)));
    let order = [
        f.at(&["apply ConfigMap"]),
        f.at(&["apply Pod"]),
        f.at(&["exec checks /floor/busybox sh -c"]),
        f.at(&["exec checks sh -c set -e; tar -x"]),
        f.at(&["exec cases node --disable-sigusr1 -e 0"]),
        // (core#2159) The fixture has no lockfile: the install is the fill the floor resolved.
        f.at(&["exec checks /bin/sh", "the floor cache volume wfloor-nm-"]),
        f.at(&[
            "exec checks /bin/sh",
            "/work/head/pkg",
            "wicked-argv npm run build",
        ]),
        f.at(&["exec cases node --disable-sigusr1 -e ", &format!(" {PORT}")]),
        f.at(&[
            "exec cases /bin/sh",
            "wicked-argv node --disable-sigusr1 --test --test-reporter=tap /wicked-accept/a.mjs",
        ]),
        f.at(&[
            "exec cases /bin/sh",
            "wicked-argv node --disable-sigusr1 --test --test-reporter=tap /wicked-accept/b.mjs",
        ]),
        f.at(&["delete pod "]),
        f.at(&["delete configmap acc-"]),
    ];
    assert!(
        order.windows(2).all(|w| w[0] < w[1]),
        "{order:?}\n{calls:#?}"
    );
    // The server is held, so its exec's line may land beside the probe's: it starts after the
    // last prepare and before the first case, and the probe answers only once it has started.
    let serve = f.at(&[
        "exec checks /bin/sh",
        "/work/head/pkg",
        "wicked-argv node serve.js",
    ]);
    assert!(order[6] < serve && serve < order[8], "{serve} {order:?}");
    // Each case: the cases container's own /tmp, the server's URL, the engine's argv after the
    // wrapper's fixed program, run once.
    let a = &calls[order[8]];
    assert!(a.contains(" /tmp /usr/bin/env -- "), "{a}");
    assert!(
        a.contains(&format!("ACCEPT_URL=http://127.0.0.1:{PORT} ")),
        "{a}"
    );
    assert!(
        a.ends_with(&format!("wicked-argv {}", case_argv("a.mjs").join(" "))),
        "{a}"
    );
    assert_eq!(f.case_runs("a.mjs"), 1);
    // No manifest string in any argv but `prepare` and `serve`'s own elements.
    assert!(calls.iter().all(|c| !c.contains(TEXT_MARK)), "{calls:#?}");
    let serve_env: Vec<&String> = calls.iter().filter(|c| c.contains(SERVE_MARK)).collect();
    assert_eq!(serve_env.len(), 1, "{serve_env:?}");
    assert!(
        serve_env[0].ends_with("wicked-argv node serve.js"),
        "{serve_env:?}"
    );
    // The ConfigMap holds the case files and is the engine's.
    let cm = f.applied("ConfigMap");
    assert_eq!(cm["kind"], "ConfigMap");
    assert_eq!(cm["immutable"], true);
    assert_eq!(cm["metadata"]["labels"]["wicked.dev/owner"], "me");
    assert_eq!(cm["data"]["a.mjs"], spec.texts["a.mjs"]);
    let pod = f.applied("Pod");
    assert_eq!(pod["spec"]["shareProcessNamespace"], false);
    let cases = pod["spec"]["containers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "cases")
        .cloned()
        .expect("the cases container");
    assert_eq!(cases["securityContext"]["runAsUser"], 10002);
    let vols = pod["spec"]["volumes"].as_array().unwrap();
    assert!(vols
        .iter()
        .any(|v| v["configMap"]["name"] == cm["metadata"]["name"]));
}

/// (core#2109, T6) A server that never listens fails every case, and no case runs; an OOM in
/// `checks` (the server's container) during a case is no evidence: that case and every later one
/// are `not_run`.
#[cfg(unix)]
#[test]
fn a_server_that_never_listens_fails_every_case_2109() {
    use crate::qe_acceptance::cases::{CaseOutcome, NotRunClass};
    use acceptance_fake::*;
    let spec = spec(&["a.mjs", "b.mjs"]);
    let mut f = Fake::new(&spec, &[]);
    f.set("ready", "3");
    let raw = f.pass(&spec);
    assert_eq!(raw.not_run, None, "{raw:?}");
    assert!(!raw.serve.ready);
    let ids: Vec<&str> = raw.cases.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["a", "b"], "every declared case has its row");
    for c in &raw.cases {
        assert_eq!(c.outcome, CaseOutcome::Fail, "{c:?}");
        assert!(
            c.stderr_tail.contains(&format!(
                "the server did not listen on 127.0.0.1:{PORT} within 60 s"
            )),
            "{c:?}"
        );
    }
    assert_eq!(f.case_runs("a.mjs") + f.case_runs("b.mjs"), 0);

    // A server that exits on its own (its wrapper's rc agrees) is the work's: every case fails.
    let mut f = Fake::new(&spec, &[]);
    f.set("ready", "3");
    f.set("serve-exit", "2");
    let raw = f.pass(&spec);
    assert_eq!(raw.not_run, None, "{raw:?}");
    assert_eq!(raw.cases.len(), 2);
    assert!(
        raw.cases
            .iter()
            .all(|c| c.outcome == CaseOutcome::Fail && c.stderr_tail.contains("(it exited 2)")),
        "{raw:?}"
    );
    // A server exec that failed or lost its stream (no rc of its own) is no evidence.
    let mut f = Fake::new(&spec, &[]);
    f.set("ready", "3");
    f.set("serve-lost", "");
    let raw = f.pass(&spec);
    let (class, why) = raw.not_run.clone().unwrap_or_else(|| panic!("{raw:?}"));
    assert_eq!(class, NotRunClass::Infra);
    assert!(why.contains("exec stream was lost"), "{why}");

    let mut f = Fake::new(&spec, &[]);
    f.set("tap-a.mjs", &tap(1, 1, 0, 0));
    f.set("tap-b.mjs", &tap(1, 1, 0, 0));
    f.set("oomin-a.mjs", "checks");
    let raw = f.pass(&spec);
    assert_eq!(raw.cases.len(), 2, "{raw:?}");
    for c in &raw.cases {
        let (class, why) = not_run(&c.outcome).unwrap_or_else(|| panic!("{c:?}"));
        assert_eq!(class, NotRunClass::Infra);
        assert!(!why.is_empty());
    }
    assert!(not_run(&raw.cases[0].outcome)
        .unwrap()
        .1
        .contains("ran out of memory"));
    assert_eq!(
        f.case_runs("b.mjs"),
        0,
        "nothing runs against a server that may be gone"
    );

    // (R-A r2) A server that listened, then lost its exec: the failures after it are the floor's.
    let mut f = Fake::new(&spec, &[]);
    f.set("serve-gone", "1");
    f.set("sleep-a.mjs", "3");
    for id in ["a", "b"] {
        f.set(&format!("tap-{id}.mjs"), "TAP version 13\nnot ok 1 - x\n");
        f.set(&format!("exit-{id}.mjs"), "1");
    }
    let raw = f.pass(&spec);
    assert!(raw.serve.ready, "{raw:?}");
    assert_eq!(raw.cases.len(), 2, "{raw:?}");
    for c in &raw.cases {
        let (class, why) = not_run(&c.outcome).unwrap_or_else(|| panic!("{c:?}"));
        assert_eq!(class, NotRunClass::Infra, "{c:?}");
        assert!(why.contains("exec stream was lost"), "{why}");
    }
    // One that crashed on its own (its rc agrees) leaves the failures the work's.
    let mut f = Fake::new(&spec, &[]);
    f.set("serve-crash", "1");
    f.set("sleep-a.mjs", "3");
    f.set("tap-a.mjs", "TAP version 13\nnot ok 1 - x\n");
    f.set("exit-a.mjs", "1");
    f.set("tap-b.mjs", &tap(1, 1, 0, 0));
    let raw = f.pass(&spec);
    assert_eq!(raw.cases[0].outcome, CaseOutcome::Fail, "{raw:?}");
    assert_eq!(raw.serve.exit, Some(7), "{raw:?}");
}

/// (core#2109, T7) An image whose node refuses `--disable-sigusr1` runs no case: every case is
/// `not_run`, never `fail`, and nothing of the tree runs.
#[cfg(unix)]
#[test]
fn a_missing_sigusr1_flag_is_not_run_2109() {
    use crate::qe_acceptance::cases::NotRunClass;
    use acceptance_fake::*;
    let spec = spec(&["a.mjs", "b.mjs"]);
    let mut f = Fake::new(&spec, &[]);
    f.set("selfcheck", "9");
    let raw = f.pass(&spec);
    let calls = f.calls();
    let (class, why) = raw.not_run.clone().unwrap_or_else(|| panic!("{raw:?}"));
    assert_eq!(class, NotRunClass::Infra);
    assert!(why.contains("--disable-sigusr1"), "{why}");
    assert!(raw.cases.is_empty(), "{raw:?}");
    assert!(
        calls.iter().all(|c| !c.contains("wicked-argv")),
        "{calls:#?}"
    );
    assert!(f.at(&["delete configmap acc-"]) > f.at(&["delete pod "]));
    // A pod that fails its offline proof is torn down the same way, the ConfigMap last.
    let mut f = Fake::new(&spec, &[]);
    f.set("offline-open", "");
    let raw = f.pass(&spec);
    let calls = f.calls();
    let (class, _) = raw.not_run.clone().unwrap_or_else(|| panic!("{raw:?}"));
    assert_eq!(class, NotRunClass::Infra);
    assert!(raw.cases.is_empty(), "{raw:?}");
    assert!(
        calls.iter().all(|c| !c.contains("wicked-argv")),
        "{calls:#?}"
    );
    assert!(f.at(&["delete configmap acc-"]) > f.at(&["delete pod "]));
}

/// (core#2109, T8) A planned dir with `Cargo.lock`: the acceptance pod never mounts the run
/// leaf's target claim. Its target is a pod-local emptyDir; the cargo home stays read-only.
#[cfg(unix)]
#[test]
fn the_acceptance_pod_mounts_no_run_target_claim_2109() {
    use acceptance_fake::*;
    let spec = spec(&["a.mjs"]);
    let mut f = Fake::new(
        &spec,
        &[
            (
                "pkg/Cargo.toml",
                "[package]\nname = \"pkg\"\nversion = \"0.1.0\"\n",
            ),
            ("pkg/Cargo.lock", "version = 3\n"),
        ],
    );
    f.set("tap-a.mjs", &tap(1, 1, 0, 0));
    let raw = f.pass(&spec);
    let calls = f.calls();
    assert_eq!(raw.not_run, None, "{raw:?}\n{calls:#?}");
    assert!(
        calls.iter().all(|c| !c.contains("pvc")),
        "no claim is made: {calls:#?}"
    );
    let pod = f.applied("Pod");
    let vols = pod["spec"]["volumes"].as_array().unwrap();
    let checks = &pod["spec"]["containers"][0];
    assert_eq!(checks["name"], "checks");
    let mount = |path: &str| {
        checks["volumeMounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["mountPath"] == path)
            .cloned()
            .unwrap_or_else(|| panic!("no mount at {path}: {pod}"))
    };
    let vol = |m: &serde_json::Value| {
        vols.iter()
            .find(|v| v["name"] == m["name"])
            .cloned()
            .unwrap()
    };
    let target = mount(TARGET_DIR);
    assert!(vol(&target).get("emptyDir").is_some(), "{target}");
    let home = mount(CARGO_HOME_DIR);
    assert_eq!(home["readOnly"], true);
    assert_eq!(
        vol(&home)["persistentVolumeClaim"]["claimName"],
        CARGO_HOME_VOLUME
    );
    assert!(
        vols.iter().all(|v| !v["persistentVolumeClaim"]["claimName"]
            .as_str()
            .is_some_and(|c| c.starts_with("wfloor-target"))),
        "{pod}"
    );
}

/// (core#2109, T18, the floor's half) A pod the run's quota refuses: class `quota_refused` with
/// the API server's own text (control-stripped, at most 300 chars), one live-stream line with the
/// fixed sentence, no case run, and the ConfigMap made for it deleted.
#[cfg(unix)]
#[test]
fn a_quota_refused_acceptance_pod_is_named_on_the_stream_and_the_gate_2109() {
    use crate::qe_acceptance::cases::NotRunClass;
    use acceptance_fake::*;
    let spec = spec(&["a.mjs"]);
    let mut f = Fake::new(&spec, &[]);
    // The API server's text with controls inside and longer than the record keeps.
    let long = format!(
        "Error from server (Forbidden): pods \"w\" is forbidden: exceeded quota: run-budget,\t\x1b[31m \
         requested: requests.memory=1280Mi,\r\nused: requests.memory=7424Mi, {}",
        "limité: requests.memory=8Gi; ".repeat(20)
    );
    f.set("quota", &long);
    // (core#2149) Less than the pass's reserve is left: no wait for headroom, refused at once.
    let raw = f.pass_until(&spec, Instant::now() + Duration::from_secs(60));
    let calls = f.calls();
    // Each refused run deletes its own ConfigMap and runs nothing.
    assert!(calls.iter().all(|c| !c.starts_with("exec ")), "{calls:#?}");
    assert!(
        calls.iter().any(|c| c.starts_with("delete configmap acc-")),
        "{calls:#?}"
    );
    let (class, text) = raw.not_run.clone().unwrap_or_else(|| panic!("{raw:?}"));
    assert_eq!(class, NotRunClass::QuotaRefused);
    let i = long.find("exceeded quota").unwrap();
    let want: String = long[i..]
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(300)
        .collect();
    assert_eq!(text, want);
    assert_eq!(text.chars().count(), 300);
    assert_eq!(
        f.emitted
            .lock()
            .unwrap()
            .iter()
            .filter(|l| **l
                == format!(
                "QE acceptance did not run: the run's pod quota refused the acceptance pod ({want})"
            ))
            .count(),
        1
    );
    let mut f = Fake::new(&spec, &[]);
    f.set("quota", "");
    let raw = f.pass_until(&spec, Instant::now() + Duration::from_secs(60));
    let calls = f.calls();
    let (class, text) = raw.not_run.clone().unwrap_or_else(|| panic!("{raw:?}"));
    assert_eq!(class, NotRunClass::QuotaRefused);
    assert!(
        text.starts_with("exceeded quota: run-budget, requested: requests.memory=1280Mi"),
        "{text}"
    );
    assert!(
        text.chars().count() <= 300 && !text.chars().any(char::is_control),
        "{text}"
    );
    let lines = f.emitted.lock().unwrap().clone();
    let named: Vec<&String> = lines
        .iter()
        .filter(|l| {
            l.starts_with(
                "QE acceptance did not run: the run's pod quota refused the acceptance pod (",
            )
        })
        .collect();
    assert_eq!(named.len(), 1, "{lines:?}");
    assert!(named[0].contains("exceeded quota: run-budget"), "{named:?}");
    // (core#2149) No window, so no wait is named.
    assert!(
        lines
            .iter()
            .all(|l| !l.starts_with("QE acceptance is waiting")),
        "{lines:?}"
    );
    assert!(calls.iter().all(|c| !c.starts_with("exec ")), "{calls:#?}");
    assert!(
        calls.iter().any(|c| c.starts_with("delete configmap acc-")),
        "{calls:#?}"
    );
}

/// The live-stream line a quota refusal that is waited out starts with (core#2149).
#[cfg(unix)]
const WAITING: &str =
    "QE acceptance is waiting for quota headroom: the run's pod quota refused the acceptance pod (";
#[cfg(unix)]
const REFUSED: &str = "QE acceptance did not run: the run's pod quota refused the acceptance pod (";
#[cfg(unix)]
const ADMITTED: &str = "QE acceptance: the acceptance pod was admitted after ";

/// (core#2149) The fake's lines that start with `lead`.
#[cfg(unix)]
fn lines_with(f: &acceptance_fake::Fake, lead: &str) -> Vec<String> {
    f.emitted
        .lock()
        .unwrap()
        .iter()
        .filter(|l| l.starts_with(lead))
        .cloned()
        .collect()
}

/// (core#2149) Every ConfigMap and every pod an admission attempt applied, by name, has a delete
/// the fake answered: nothing is left.
#[cfg(unix)]
fn assert_nothing_left(f: &acceptance_fake::Fake) {
    let calls = f.calls();
    let names = |kind: &str| -> Vec<String> {
        std::fs::read_dir(&f.dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("applied-") && n.ends_with(&format!("-{kind}.json")))
            .map(|n| {
                let list: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(f.dir.join(n)).unwrap()).unwrap();
                list["items"][0]["metadata"]["name"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect()
    };
    for (kind, verb) in [("ConfigMap", "configmap"), ("Pod", "pod")] {
        let applied = names(kind);
        assert!(!applied.is_empty(), "{kind}: {calls:#?}");
        for n in &applied {
            assert!(
                calls.contains(&format!("delete {verb} {n}")),
                "{n}: {calls:#?}"
            );
        }
    }
}

/// (core#2149) A quota refusal of the acceptance pod that clears within the window is waited
/// out: the pod is admitted on a later attempt and the pass runs, named on the stream as waiting
/// and then admitted, never as not run.
#[cfg(unix)]
#[test]
fn a_quota_refusal_that_clears_within_the_window_runs_the_pass_2149() {
    use crate::qe_acceptance::cases::CaseOutcome;
    use acceptance_fake::*;
    let spec = spec(&["a.mjs"]);
    let mut f = Fake::new(&spec, &[]);
    f.set("tap-a.mjs", &tap(1, 1, 0, 0));
    f.set("quota-times", "1");
    let raw = f.pass(&spec);
    let calls = f.calls();
    assert_eq!(raw.not_run, None, "{raw:?}\n{calls:#?}");
    assert_eq!(raw.cases.len(), 1);
    assert_eq!(raw.cases[0].outcome, CaseOutcome::Pass, "{raw:?}");
    assert_eq!(f.case_runs("a.mjs"), 1);
    assert_eq!(
        calls.iter().filter(|c| *c == "apply Pod").count(),
        2,
        "{calls:#?}"
    );
    let lines = f.emitted.lock().unwrap().clone();
    let at = |lead: &str| -> Vec<usize> {
        (0..lines.len())
            .filter(|&i| lines[i].starts_with(lead))
            .collect()
    };
    let (waiting, admitted) = (at(WAITING), at(ADMITTED));
    assert_eq!((waiting.len(), admitted.len()), (1, 1), "{lines:?}");
    assert!(waiting[0] < admitted[0], "{lines:?}");
    assert!(
        lines[waiting[0]].ends_with(
            "exceeded quota: run-budget, requested: requests.memory=1280Mi, used: \
             requests.memory=7424Mi, limited: requests.memory=8Gi); it retries for up to 15 min"
        ),
        "{lines:?}"
    );
    assert!(at(REFUSED).is_empty(), "{lines:?}");
    assert_nothing_left(&f);
}

/// (core#2149) A quota refusal that outlasts the window still ends the pass `quota_refused` with
/// the API server's text: named as waiting once, then as not run once. The gap between attempts
/// doubles and the last attempt is at the window's end (at most one stop slice past it); nothing
/// runs and nothing is left.
#[cfg(unix)]
#[test]
fn a_quota_refusal_that_persists_ends_quota_refused_after_the_window_2149() {
    use crate::qe_acceptance::cases::NotRunClass;
    use acceptance_fake::*;
    let spec = spec(&["a.mjs"]);
    let mut f = Fake::new(&spec, &[]);
    f.set("quota", "");
    let t0 = Instant::now();
    // The window ends 9 s in (the budget less the pass's 15-minute reserve): attempts at 0, 2, 6
    // and 9 s. A gap that never grew would make 6; a gap not cut at the window's end would make
    // its 4th at 14 s.
    let raw = f.pass_until(&spec, t0 + Duration::from_secs(15 * 60 + 9));
    let took = t0.elapsed();
    let calls = f.calls();
    let (class, text) = raw.not_run.clone().unwrap_or_else(|| panic!("{raw:?}"));
    assert_eq!(class, NotRunClass::QuotaRefused);
    assert!(
        text.starts_with("exceeded quota: run-budget, requested: requests.memory=1280Mi"),
        "{text}"
    );
    assert!(
        text.chars().count() <= 300 && !text.chars().any(char::is_control),
        "{text}"
    );
    let applies = calls.iter().filter(|c| *c == "apply Pod").count();
    assert!((3..=4).contains(&applies), "{applies}: {calls:#?}");
    assert!(
        took >= Duration::from_secs(9) && took < Duration::from_secs(12),
        "{took:?}"
    );
    let lines = f.emitted.lock().unwrap().clone();
    let at = |line: &dyn Fn(&str) -> bool| -> Vec<usize> {
        (0..lines.len()).filter(|&i| line(&lines[i])).collect()
    };
    let waiting = at(&|l| l.starts_with(WAITING));
    let refused = at(&|l| l == format!("{REFUSED}{text})"));
    assert_eq!((waiting.len(), refused.len()), (1, 1), "{lines:?}");
    assert!(waiting[0] < refused[0], "{lines:?}");
    assert!(
        lines[waiting[0]].ends_with("; it retries for up to 1 min"),
        "{lines:?}"
    );
    assert!(lines_with(&f, ADMITTED).is_empty(), "{lines:?}");
    assert!(calls.iter().all(|c| !c.starts_with("exec ")), "{calls:#?}");
    assert_nothing_left(&f);
}

/// (core#2149) The run's stop ends a wait for quota headroom within a slice of the wait, not at
/// the next attempt: the pass is `cancelled`, never `quota_refused`, with nothing run and nothing
/// left.
#[cfg(unix)]
#[test]
fn a_stop_while_waiting_for_quota_headroom_is_cancelled_2149() {
    use crate::qe_acceptance::cases::NotRunClass;
    use acceptance_fake::*;
    let spec = spec(&["a.mjs"]);
    let mut f = Fake::new(&spec, &[]);
    f.set("quota", "");
    let log = f.dir.join("calls");
    // The stop comes 1 s into the 4 s gap after the second refusal.
    let fire = Arc::new(Mutex::new(None::<Instant>));
    let at = fire.clone();
    let stop = crate::repo_checks::FloorStop::new(move || {
        let mut at = at.lock().unwrap();
        if at.is_none()
            && std::fs::read_to_string(&log)
                .unwrap_or_default()
                .matches("apply Pod\n")
                .count()
                >= 2
        {
            *at = Some(Instant::now() + Duration::from_secs(1));
        }
        at.is_some_and(|t| Instant::now() >= t)
            .then_some("cancelled")
    });
    let raw = f.pass_with(
        &spec,
        Instant::now() + Duration::from_secs(1800),
        Some(&stop),
    );
    let ended = Instant::now();
    let (class, _) = raw.not_run.clone().unwrap_or_else(|| panic!("{raw:?}"));
    assert_eq!(class, NotRunClass::Cancelled, "{raw:?}");
    let fired = fire.lock().unwrap().expect("the stop was armed");
    assert!(
        ended.saturating_duration_since(fired) < Duration::from_secs(1),
        "{:?} after the stop",
        ended.saturating_duration_since(fired)
    );
    let calls = f.calls();
    assert_eq!(
        calls.iter().filter(|c| *c == "apply Pod").count(),
        2,
        "{calls:#?}"
    );
    assert_eq!(lines_with(&f, WAITING).len(), 1);
    assert!(lines_with(&f, REFUSED).is_empty());
    assert!(lines_with(&f, ADMITTED).is_empty());
    assert!(calls.iter().all(|c| !c.starts_with("exec ")), "{calls:#?}");
    assert_nothing_left(&f);

    // A stop that comes while a refused start is in flight is seen before any line: no wait is
    // named and the quota is not blamed.
    let mut f = Fake::new(&spec, &[]);
    f.set("quota", "");
    let log = f.dir.join("calls");
    let stop = crate::repo_checks::FloorStop::new(move || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .contains("apply Pod\n")
            .then_some("cancelled")
    });
    let raw = f.pass_with(
        &spec,
        Instant::now() + Duration::from_secs(1800),
        Some(&stop),
    );
    let (class, _) = raw.not_run.clone().unwrap_or_else(|| panic!("{raw:?}"));
    assert_eq!(class, NotRunClass::Cancelled, "{raw:?}");
    assert!(f.emitted.lock().unwrap().is_empty(), "{:?}", f.emitted);
    assert_nothing_left(&f);
}

/// (core#2149, R-A) A retry is looked at again when it is due, not only when its gap began: a
/// waiting line that holds the pass past the window starts no further attempt (the last
/// refusal ends it), and a stop that comes during that line is honoured.
#[cfg(unix)]
#[test]
fn a_retry_due_after_the_window_or_a_stop_does_not_start_2149() {
    use crate::qe_acceptance::cases::NotRunClass;
    use acceptance_fake::*;
    let spec = spec(&["a.mjs"]);
    for stop_in_line in [false, true] {
        let mut f = Fake::new(&spec, &[]);
        f.set("quota", "");
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let set = stopped.clone();
        let emitted = f.emitted.clone();
        // The waiting line takes 3 s to be taken (a slow stream), past the 2 s window.
        let emit = move |l: &str| {
            if l.starts_with(WAITING) {
                std::thread::sleep(Duration::from_secs(3));
                set.store(stop_in_line, std::sync::atomic::Ordering::SeqCst);
            }
            emitted.lock().unwrap().push(l.to_string());
        };
        let seen = stopped.clone();
        let stop = crate::repo_checks::FloorStop::new(move || {
            seen.load(std::sync::atomic::Ordering::SeqCst)
                .then_some("cancelled")
        });
        let raw = crate::acceptance_floor::pass(
            f.floor.as_ref().unwrap(),
            &f.repo,
            &spec,
            Some(&stop),
            &emit,
            Instant::now() + Duration::from_secs(15 * 60 + 2),
        );
        drop(f.floor.take());
        let calls = f.calls();
        let (class, _) = raw.not_run.clone().unwrap_or_else(|| panic!("{raw:?}"));
        let want = if stop_in_line {
            NotRunClass::Cancelled
        } else {
            NotRunClass::QuotaRefused
        };
        assert_eq!(class, want, "{raw:?}");
        assert_eq!(
            calls.iter().filter(|c| *c == "apply Pod").count(),
            1,
            "stop in line {stop_in_line}: {calls:#?}"
        );
        assert_nothing_left(&f);
    }
}

/// (core#2149) A refused start whose ConfigMap the API server would not delete ends the wait (a
/// retry would leave one each), and that ConfigMap is not forgotten: the floor deletes it again
/// when it is dropped.
#[cfg(unix)]
#[test]
fn a_refused_starts_configmap_not_deleted_ends_the_wait_and_is_deleted_at_teardown_2149() {
    use crate::qe_acceptance::cases::NotRunClass;
    use acceptance_fake::*;
    let spec = spec(&["a.mjs"]);
    let mut f = Fake::new(&spec, &[]);
    f.set("quota", "");
    f.set("cmdel-fails", "1");
    let raw = f.pass(&spec);
    let calls = f.calls();
    let (class, _) = raw.not_run.clone().unwrap_or_else(|| panic!("{raw:?}"));
    assert_eq!(class, NotRunClass::QuotaRefused, "{raw:?}");
    assert_eq!(
        calls.iter().filter(|c| *c == "apply Pod").count(),
        1,
        "{calls:#?}"
    );
    let maps: Vec<&String> = calls
        .iter()
        .filter(|c| c.contains("configmap acc-") && c.starts_with("delete"))
        .collect();
    assert_eq!(maps.len(), 2, "{calls:#?}");
    assert!(maps[0].starts_with("delete-failed configmap "), "{maps:?}");
    assert_eq!(
        maps[1].trim_start_matches("delete "),
        maps[0].trim_start_matches("delete-failed "),
        "{maps:?}"
    );
    assert!(lines_with(&f, WAITING).is_empty());
    assert_eq!(lines_with(&f, REFUSED).len(), 1);
    assert_nothing_left(&f);
}

/// (core#2109, T19) The TAP gate: exit 0 with no test, a skip or a todo is a defective case
/// (`not_run`), never a pass; exit 0 with `tests 2, pass 2` passes.
#[cfg(unix)]
#[test]
fn a_passing_exit_with_no_test_or_a_skip_is_a_defective_case_2109() {
    use crate::qe_acceptance::cases::{CaseOutcome, NotRunClass};
    use acceptance_fake::*;
    let spec = spec(&[
        "none.mjs",
        "wrap.mjs",
        "skip.mjs",
        "todo.mjs",
        "nosum.mjs",
        "part.mjs",
        "canc.mjs",
        "half.mjs",
        "ok.mjs",
        "big.mjs",
    ]);
    let mut f = Fake::new(&spec, &[]);
    f.set("tap-none.mjs", &tap(0, 0, 0, 0));
    // A file that registered no test: node 24's reporter counts the file itself as one passing
    // test (the shape `node --test --test-reporter=tap` prints for a file of imports only).
    f.set(
        "tap-wrap.mjs",
        "TAP version 13\n# Subtest: /wicked-accept/wrap.mjs\nok 1 - /wicked-accept/wrap.mjs\n  ---\n  \
         duration_ms: 66.0\n  type: 'test'\n  ...\n1..1\n# tests 1\n# suites 0\n# pass 1\n# fail 0\n\
         # cancelled 0\n# skipped 0\n# todo 0\n# duration_ms 71.0\n",
    );
    // A summary cut short: no skipped, todo or cancelled count to check.
    f.set(
        "tap-part.mjs",
        "TAP version 13\nok 1 - x\n1..1\n# tests 1\n# pass 1\n",
    );
    f.set("tap-skip.mjs", &tap(2, 1, 1, 0));
    f.set("tap-todo.mjs", &tap(2, 1, 0, 1));
    f.set("tap-nosum.mjs", "TAP version 13\nok 1 - x\n");
    f.set(
        "tap-canc.mjs",
        &tap(2, 1, 0, 0)
            .replace("# fail 1", "# fail 0")
            .replace("# cancelled 0", "# cancelled 1"),
    );
    f.set("tap-half.mjs", &tap(2, 1, 0, 0));
    f.set("tap-ok.mjs", &tap(2, 2, 0, 0));
    // (R-A r2) A passing test whose diagnostics after its point run past the kept stdout tail.
    let big = tap(1, 1, 0, 0);
    let (head, summary) = big.split_at(big.find("1..1").unwrap());
    f.set(
        "tap-big.mjs",
        &format!("{head}{}{summary}", "# diagnostic line\n".repeat(8 * 1024)),
    );
    let raw = f.pass(&spec);
    assert_eq!(raw.not_run, None, "{raw:?}");
    let by = |id: &str| raw.cases.iter().find(|c| c.id == id).unwrap().clone();
    for (id, rule) in [
        ("none", "no test ran"),
        ("skip", "skipped"),
        ("todo", "todo"),
        ("wrap", "no test ran"),
        ("nosum", "TAP summary"),
        ("part", "TAP summary"),
        ("canc", "cancelled"),
        ("half", "not every test passed"),
    ] {
        let c = by(id);
        assert_eq!(c.exit, Some(0), "{c:?}");
        let (class, why) = not_run(&c.outcome).unwrap_or_else(|| panic!("{c:?}"));
        assert_eq!(class, NotRunClass::Defective, "{c:?}");
        assert!(
            why.starts_with("case defective: ") && why.contains(rule),
            "{why}"
        );
    }
    assert_eq!(by("big").outcome, CaseOutcome::Pass, "{:?}", by("big"));
    let ok = by("ok");
    assert_eq!(ok.outcome, CaseOutcome::Pass);
    assert_eq!(ok.tap.map(|t| (t.tests, t.pass)), Some((2, 2)));
}

/// (core#2109, R-A r1) A run cancelled while the server starts is `not_run` (cancelled), never a
/// fail of every case: the ready probe is ended by the run's stop.
#[cfg(unix)]
#[test]
fn a_cancel_while_the_server_starts_is_not_run_2109() {
    use crate::qe_acceptance::cases::NotRunClass;
    use acceptance_fake::*;
    let spec = spec(&["a.mjs"]);
    let mut f = Fake::new(&spec, &[]);
    f.set("readyhang", "");
    let calls = f.dir.join("calls");
    let stop = crate::repo_checks::FloorStop::new(move || {
        std::fs::read_to_string(&calls)
            .unwrap_or_default()
            .contains(&format!(" {PORT}\n"))
            .then_some("cancelled")
    });
    let t0 = Instant::now();
    let raw = f.pass_with(
        &spec,
        Instant::now() + Duration::from_secs(1800),
        Some(&stop),
    );
    let (class, _) = raw.not_run.clone().unwrap_or_else(|| panic!("{raw:?}"));
    assert_eq!(class, NotRunClass::Cancelled);
    assert!(
        t0.elapsed() < Duration::from_secs(25),
        "the probe was not left to run"
    );
    assert_eq!(f.case_runs("a.mjs"), 0);

    // (R-A r2) The same while the self-check runs.
    let mut f = Fake::new(&spec, &[]);
    f.set("selfcheckhang", "");
    let calls = f.dir.join("calls");
    let stop = crate::repo_checks::FloorStop::new(move || {
        std::fs::read_to_string(&calls)
            .unwrap_or_default()
            .contains("--disable-sigusr1 -e 0\n")
            .then_some("cancelled")
    });
    let t0 = Instant::now();
    let raw = f.pass_with(
        &spec,
        Instant::now() + Duration::from_secs(1800),
        Some(&stop),
    );
    let (class, _) = raw.not_run.clone().unwrap_or_else(|| panic!("{raw:?}"));
    assert_eq!(class, NotRunClass::Cancelled);
    assert!(t0.elapsed() < Duration::from_secs(25), "{:?}", t0.elapsed());
    assert!(f.calls().iter().all(|c| !c.contains("wicked-argv")));

    // (R-A r2) A stop seen once the pod is up runs no self-check; one seen as the last prepare's
    // `after` reads the tree (its second read) starts no server.
    for (seen, n, never) in [
        ("exec checks /floor/busybox", 1, "--disable-sigusr1 -e 0"),
        ("exec checks python3", 2, "wicked-argv node serve.js"),
    ] {
        let mut f = Fake::new(&spec, &[]);
        let calls = f.dir.join("calls");
        let stop = crate::repo_checks::FloorStop::new(move || {
            (std::fs::read_to_string(&calls)
                .unwrap_or_default()
                .matches(seen)
                .count()
                >= n)
                .then_some("cancelled")
        });
        let raw = f.pass_with(
            &spec,
            Instant::now() + Duration::from_secs(1800),
            Some(&stop),
        );
        let (class, _) = raw
            .not_run
            .clone()
            .unwrap_or_else(|| panic!("{seen}: {raw:?}"));
        assert_eq!(class, NotRunClass::Cancelled, "{seen}");
        let calls = f.calls();
        assert!(
            calls.iter().all(|c| !c.contains(never)),
            "{seen}: {calls:#?}"
        );
    }
}

/// (core#2109 R-A r2) The rc read is bounded where it runs: a link to a device, or a huge file,
/// left in the rc dir by the check's own processes, gives at most 16 bytes, never a stream.
#[cfg(unix)]
#[test]
fn the_rc_read_takes_a_regular_file_and_at_most_16_bytes_2109() {
    let dir = std::env::temp_dir().join(format!("wfc-rc-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = super::RC_READ.replace("/wicked-rc", dir.to_str().unwrap());
    // At most 64 KiB of what the read prints is looked at: an unbounded read fails this row
    // instead of filling the host's memory.
    let read = |id: &str| {
        use std::io::Read as _;
        // spawn-audit: test-only — the system sh runs the engine's own rc read.
        let mut child = Command::new("sh")
            .args(["-c", &script, "rc", id])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = Vec::new();
        let pipe = child.stdout.take().unwrap();
        pipe.take(1 << 16).read_to_end(&mut out).unwrap();
        let _ = child.kill();
        let _ = child.wait();
        out
    };
    std::fs::write(dir.join("rc-ok"), "3\n").unwrap();
    assert_eq!(read("ok"), b"3\n");
    std::os::unix::fs::symlink("/dev/zero", dir.join("rc-zero")).unwrap();
    assert_eq!(read("zero"), b"", "a link is no exit code");
    std::fs::write(dir.join("rc-big"), vec![b'1'; 1 << 20]).unwrap();
    assert_eq!(read("big").len(), 16);
    assert!(
        std::fs::read_dir(&dir).unwrap().next().is_none(),
        "each read removes its file"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
