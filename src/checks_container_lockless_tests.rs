//! Repository installs for generated npm projects.

use super::*;
use crate::repo_checks::RepoCheck;

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

fn check(name: &str, argv: &[&str], source: &str, dir: &str) -> RepoCheck {
    RepoCheck {
        name: name.into(),
        argv: s(argv),
        source: source.into(),
        timeout_s: None,
        dir: dir.into(),
    }
}

const LOCKLESS: &[&str] = &[
    "npm",
    "install",
    "--ignore-scripts",
    "--no-package-lock",
    "--no-audit",
    "--no-fund",
];
const CI: &[&str] = &["npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund"];
const OLD_REFUSAL: &str = "the container floor fills node_modules only from an npm lockfile (`npm ci`); this install is `";

fn engine_root() -> RepoCheck {
    check(
        "install",
        LOCKLESS,
        "package.json (node_modules absent, no lockfile)",
        "",
    )
}

// --- what counts as the engine's own default lockless detection -------------------------------

#[test]
fn the_constant_is_the_detections_argv() {
    assert_eq!(NPM_LOCKLESS, LOCKLESS);
}

#[test]
fn the_root_and_a_subdirectory_detection_are_the_engines_own() {
    assert!(engine_lockless_npm(&engine_root()));
    assert!(engine_lockless_npm(&check(
        "install",
        LOCKLESS,
        "package.json (forced: lockfile drift, no lockfile)",
        ""
    )));
    assert!(engine_lockless_npm(&check(
        "install",
        LOCKLESS,
        "srv/package.json (node_modules absent, no lockfile)",
        "srv"
    )));
}

#[test]
fn anything_else_with_the_same_argv_is_not_the_engines_own() {
    // a build guide's or configured check, a wrong name, a dir/source mismatch
    for c in [
        check("install", LOCKLESS, "build guide install", ""),
        check("install", LOCKLESS, ".wicked/checks.json test", ""),
        check(
            "test",
            LOCKLESS,
            "package.json (node_modules absent, no lockfile)",
            "",
        ),
        check(
            "install",
            LOCKLESS,
            "package.json (node_modules absent, no lockfile)",
            "srv",
        ),
        check(
            "install",
            LOCKLESS,
            "srv/package.json (node_modules absent, no lockfile)",
            "",
        ),
        check(
            "install",
            LOCKLESS,
            "package.json (node_modules absent)",
            "",
        ),
        check(
            "install",
            LOCKLESS,
            crate::acceptance_floor::INSTALL_SOURCE,
            "",
        ),
    ] {
        assert!(!engine_lockless_npm(&c), "{c:?}");
    }
}

#[test]
fn other_argvs_are_not_the_engines_lockless_install() {
    let src = "package.json (node_modules absent, no lockfile)";
    for argv in [
        &["npm", "install"][..],
        &[
            "npm",
            "install",
            "--ignore-scripts",
            "--no-package-lock",
            "--no-audit",
        ][..],
        &[
            "npm",
            "install",
            "--ignore-scripts",
            "--no-package-lock",
            "--no-audit",
            "--no-fund",
            "--registry=x",
        ][..],
        &[
            "npm",
            "install",
            "--ignore-scripts=false",
            "--no-package-lock",
            "--no-audit",
            "--no-fund",
        ][..],
        &["pnpm", "install", "--frozen-lockfile", "--ignore-scripts"][..],
        &["yarn", "install", "--frozen-lockfile", "--ignore-scripts"][..],
    ] {
        assert!(
            !engine_lockless_npm(&check("install", argv, src, "")),
            "{argv:?}"
        );
        assert!(!lockless_argv(&s(argv)), "{argv:?}");
    }
}

// --- the prepare-time refusal: unchanged except for the engine's own lockless install ----------

#[test]
fn the_existing_refusals_stand_with_their_exact_text() {
    for (argv, src) in [
        (
            &["pnpm", "install", "--frozen-lockfile", "--ignore-scripts"][..],
            "pnpm-lock.yaml (node_modules absent)",
        ),
        (
            &["yarn", "install", "--frozen-lockfile", "--ignore-scripts"][..],
            "yarn.lock (node_modules absent)",
        ),
        (LOCKLESS, "build guide install"),
        (
            &["npm", "install"][..],
            "package.json (node_modules absent, no lockfile)",
        ),
    ] {
        let why = install_unavailable(&[check("install", argv, src, "")]).expect("still refused");
        assert_eq!(why, format!("{OLD_REFUSAL}{}`", argv.join(" ")));
    }
}

#[test]
fn npm_ci_and_the_engines_lockless_install_are_not_refused() {
    assert!(install_unavailable(&[check(
        "install",
        CI,
        "package-lock.json (node_modules absent)",
        ""
    )])
    .is_none());
    assert!(install_unavailable(&[engine_root()]).is_none());
    assert!(install_unavailable(&[]).is_none());
}

#[test]
fn one_refused_install_still_refuses_the_whole_floor() {
    let mixed = [
        engine_root(),
        check("install", &["pnpm", "install"], "pnpm-lock.yaml (x)", "web"),
    ];
    assert!(install_unavailable(&mixed).is_some());
}

// --- which dirs the engine resolves --------------------------------------------------------------

#[test]
fn resolve_dirs_adds_only_the_engines_lockless_dirs() {
    let acceptance = check("install", CI, crate::acceptance_floor::INSTALL_SOURCE, "a");
    let repo_ci = check(
        "install",
        CI,
        "package-lock.json (node_modules absent)",
        "b",
    );
    let lockless = check(
        "install",
        LOCKLESS,
        "c/package.json (node_modules absent, no lockfile)",
        "c",
    );
    let guide = check("install", LOCKLESS, "build guide install", "d");
    let pnpm = check("install", &["pnpm", "install"], "pnpm-lock.yaml (x)", "e");
    let got = resolve_dirs(&[acceptance, repo_ci, lockless, guide, pnpm]);
    assert_eq!(got, vec!["a".to_string(), "c".to_string()]);
}

// --- Auto / host selection is untouched ----------------------------------------------------------

#[test]
fn runner_selection_is_unchanged() {
    assert_eq!(mode_from(None).unwrap(), Mode::Auto);
    assert_eq!(mode_from(Some("")).unwrap(), Mode::Auto);
    assert_eq!(mode_from(Some("auto")).unwrap(), Mode::Auto);
    assert_eq!(mode_from(Some("container")).unwrap(), Mode::Container);
    assert_eq!(mode_from(Some("sandbox")).unwrap(), Mode::Sandbox);
    assert_eq!(mode_from(Some("host")).unwrap(), Mode::Sandbox);
    assert!(mode_from(Some("contianer")).is_err());
    assert_eq!(auto_tries_container(), cfg!(target_os = "macos"));
}

#[test]
fn a_host_floor_record_is_unchanged() {
    let r = FloorRunner::host(
        "sandboxed",
        &s(&["/usr/bin/sandbox-exec"]),
        Some("why".into()),
    );
    assert_eq!(r.runner, "macos-sandbox");
    assert_eq!(r.network, "open");
    assert_eq!(r.fallback_reason.as_deref(), Some("why"));
    assert!(r.caches.is_empty());
}

// --- provenance on the wire ------------------------------------------------------------------------

#[test]
fn provenance_is_additive_on_the_wire() {
    let plain = CacheUse {
        kind: "node_modules".into(),
        volume: "wfloor-nm-0123456789abcdef".into(),
        state: "hit".into(),
        fill_ms: None,
        lock_sha256: None,
        lock_origin: None,
    };
    let v = serde_json::to_value(&plain).unwrap();
    assert!(
        v.get("lockSha256").is_none() && v.get("lockOrigin").is_none(),
        "{v}"
    );
    let resolved = CacheUse {
        lock_sha256: Some(sha256_hex(b"{}")),
        lock_origin: Some("engine-resolved: ...".into()),
        ..plain
    };
    let v = serde_json::to_value(&resolved).unwrap();
    assert_eq!(
        v["lockSha256"],
        "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"
    );
    assert!(v["lockOrigin"]
        .as_str()
        .unwrap()
        .starts_with("engine-resolved"));
    // an older reader's record (no provenance keys) still parses
    let old: CacheUse =
        serde_json::from_str(r#"{"kind":"node_modules","volume":"v","state":"filled","fillMs":5}"#)
            .unwrap();
    assert!(old.lock_sha256.is_none());
}

#[test]
fn a_root_shrinkwrap_with_the_lockless_detection_is_refused() {
    let why =
        shrinkwrap_lockless(&[engine_root()], |p| p == "npm-shrinkwrap.json").expect("refused");
    assert!(
        why.starts_with("`npm-shrinkwrap.json` with no package-lock.json"),
        "{why}"
    );
}

#[test]
fn a_subdirectory_shrinkwrap_is_refused_only_in_its_own_dir() {
    let sub = check(
        "install",
        LOCKLESS,
        "srv/package.json (node_modules absent, no lockfile)",
        "srv",
    );
    let sw = "srv/npm-shrinkwrap.json";
    assert!(shrinkwrap_lockless(std::slice::from_ref(&sub), |p| p == sw).is_some());
    assert!(shrinkwrap_lockless(&[sub], |p| p == "npm-shrinkwrap.json").is_none());
}

#[test]
fn no_shrinkwrap_or_no_lockless_detection_is_not_refused() {
    assert!(shrinkwrap_lockless(&[engine_root()], |_| false).is_none());
    let ci = check("install", CI, "package-lock.json (node_modules absent)", "");
    assert!(shrinkwrap_lockless(&[ci], |_| true).is_none());
    let guide = check("install", LOCKLESS, "build guide install", "");
    assert!(shrinkwrap_lockless(&[guide], |_| true).is_none());
}

fn s2(d: &str, h: &str) -> (String, String) {
    (d.to_string(), h.to_string())
}

const A: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const B: &str = "2222222222222222222222222222222222222222222222222222222222222222";
const IMG: &str = "sha256:0123456789abcdef";

#[test]
fn two_differing_resolver_outcomes_on_the_same_tree_and_image_do_not_share_a_posture() {
    // same tree, same image, same dir: only the resolved lock bytes differ
    let first = posture_of(IMG, deps_identity_of(&[s2("", A)]).as_deref());
    let second = posture_of(IMG, deps_identity_of(&[s2("", B)]).as_deref());
    assert_ne!(
        first, second,
        "a journal (repo_checks.rs:1864) or creator record (:1657) would reuse"
    );
}

#[test]
fn the_same_outcome_in_another_order_is_the_same_posture() {
    let one = deps_identity_of(&[s2("", A), s2("srv", B)]);
    let two = deps_identity_of(&[s2("srv", B), s2("", A)]);
    assert_eq!(one, two);
    assert_eq!(
        posture_of(IMG, one.as_deref()),
        posture_of(IMG, two.as_deref())
    );
}

#[test]
fn the_identity_binds_each_lock_to_its_dir() {
    assert_ne!(
        deps_identity_of(&[s2("a", A), s2("b", B)]),
        deps_identity_of(&[s2("a", B), s2("b", A)])
    );
    assert_ne!(
        deps_identity_of(&[s2("a", A)]),
        deps_identity_of(&[s2("b", A)])
    );
    assert_ne!(
        deps_identity_of(&[s2("a", A)]),
        deps_identity_of(&[s2("a", A), s2("b", A)])
    );
}

#[test]
fn an_ordinary_locked_build_keeps_its_posture_byte_for_byte() {
    assert_eq!(deps_identity_of(&[]), None);
    assert_eq!(posture_of(IMG, None), format!("container:{IMG}"));
}

#[test]
fn the_identity_is_a_digest_not_a_display_string() {
    let id = deps_identity_of(&[s2("", A)]).unwrap();
    let hex = id.strip_prefix("deps:").expect("prefixed");
    assert_eq!(hex.len(), 64);
    assert!(hex.chars().all(|c| c.is_ascii_hexdigit()));
    assert!(
        !id.contains(A),
        "the lock digest itself is hashed, not shown"
    );
}

#[cfg(unix)]
#[test]
fn a_lockless_base_cannot_excuse_a_failure_on_the_head() {
    use super::tests::acceptance_fake::{spec, Fake, RESOLVED_LOCK};
    let _load = crate::repo_checks::test_seam::pin(0.0, 8);
    let f = Fake::new(&spec(&["a.mjs"]), &[]);
    f.set("resolved-lock", RESOLVED_LOCK);
    let mut floor = f.floor_in(&format!("base-{}", f.id()), &["pkg"]).unwrap();
    floor.base_commit = Some(f.git(&["rev-parse", "HEAD"]));
    assert_eq!(floor.plan(Tree::Head).unwrap().nm.len(), 1);
    assert!(floor.plan(Tree::Base).unwrap().nm.is_empty());

    let cmd = floor
        .command(Tree::Base, &f.repo, "install", "pkg", &s(LOCKLESS), &[])
        .unwrap();
    // Only the innermost install command. The outer wrapper belongs in the pod.
    let mut wrapped = cmd.get_args();
    assert!(wrapped.any(|arg| arg == "wicked-argv"));
    let args: Vec<_> = wrapped.map(|a| a.to_str().unwrap()).collect();
    assert_eq!(args.len(), 5);
    assert_eq!(
        &args[..4],
        ["sh", "-c", "printf '%s\\n' \"$1\"; exit 1", "install"]
    );
    let out = Command::new("/bin/sh")
        .hardened()
        .args(&args[1..])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8(out.stdout).unwrap().contains("head tree"));
    let resolves = f
        .calls()
        .iter()
        .filter(|c| c.contains("package-lock-only"))
        .count();
    assert_eq!(resolves, 1);
}

#[cfg(unix)]
#[test]
fn fresh_npm_project_uses_a_read_only_fill_and_keys_reuse_on_the_resolved_lock() {
    use super::tests::acceptance_fake::{spec, Fake, RESOLVED_LOCK};
    let _load = crate::repo_checks::test_seam::pin(0.0, 8);
    let manifest = r#"{
        "name": "pkg",
        "scripts": { "typecheck": "tsc --noEmit", "lint": "eslint src", "test": "vitest run" },
        "dependencies": { "example": "^1.0.0" }
    }"#;
    let mut fixture = Fake::new(&spec(&["a.mjs"]), &[("package.json", manifest)]);
    drop(fixture.floor.take());
    let checks = crate::repo_checks::detect(&fixture.repo).unwrap();
    let dirs = resolve_dirs(&checks);
    assert_eq!(dirs, [""]);
    assert_eq!(
        checks.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
        ["install", "typecheck", "lint", "test"]
    );
    assert_eq!(install_unavailable(&checks), None);
    let inputs: Vec<_> = dirs.iter().map(String::as_str).collect();
    let mut identities = Vec::new();
    // Fresh namespaces force independent resolutions of the same Git tree.
    for (n, version) in ["1.0.0", "1.0.1", "1.0.0"].iter().enumerate() {
        let mut lock: serde_json::Value = serde_json::from_str(RESOLVED_LOCK).unwrap();
        lock["packages"]["node_modules/example"] = serde_json::json!({ "version": version });
        let bytes = format!("{lock}\n");
        fixture.set("resolved-lock", &bytes);
        let floor = fixture
            .floor_in(&format!("new-npm-{n}-{}", fixture.id()), &inputs)
            .unwrap();
        identities.push(floor.posture());
        let record = floor.record();
        let cache = record
            .caches
            .iter()
            .find(|c| c.lock_sha256.is_some())
            .unwrap();
        assert_eq!(cache.lock_sha256, Some(sha256_hex(bytes.as_bytes())));
        if n != 0 {
            continue;
        }
        for c in &checks {
            let out = floor
                .command(Tree::Head, &fixture.repo, &c.name, &c.dir, &c.argv, &[])
                .unwrap()
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            assert_eq!(floor.after(Tree::Head, out.status.code()), None);
        }
        let resolve =
            fixture.at(&["npm install --package-lock-only --ignore-scripts --allow-git=none"]);
        let fill = fixture.at(&["if ! npm ci --ignore-scripts"]);
        let install = fixture.at(&[
            "exec checks /bin/sh",
            "the floor cache volume",
            "mounted read-only",
        ]);
        let test = fixture.at(&["wicked-argv npm run test"]);
        assert!(resolve < fill && fill < install && install < test);
        assert!(fixture
            .calls()
            .iter()
            .all(|c| !c.contains("wicked-argv npm install") && !c.contains("wicked-argv npm ci")));
        let pod = fixture.applied_named("wfloor-");
        assert!(pod["spec"]["containers"][0]["volumeMounts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["mountPath"] == "/work/head/node_modules" && v["readOnly"] == true));
    }
    assert_ne!(identities[0], identities[1]);
    assert_eq!(identities[0], identities[2]);
    assert_eq!(fixture.git(&["status", "--porcelain", "--ignored"]), "");
}
