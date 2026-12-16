//! Cross-artifact constants, pinned by tests that read both artifacts.
//!
//! # The pattern this deletes
//!
//! A value has to be identical in two files. The files are different formats, owned by different
//! parts of the build, and nothing connects them — so the author writes a comment:
//!
//! ```yaml
//! # Keep in lockstep with napi-release.yml's WICKED_ESTATE_REF.
//! WICKED_ESTATE_REF: v0.13.2
//! ```
//!
//! The comment is not a mechanism. It is visible only to someone editing *this* file, and the way
//! these drift is that someone edits the *other* one. Every instance found in this workspace had a
//! correct, well-written comment, and the comment had never once been the thing that caught a change.
//!
//! # The rule
//!
//! **A value that must be identical in two artifacts is either derived from one source, or asserted
//! equal by a test that reads both.** A comment is neither, and adding one is not a fix.
//!
//! Deriving is better where the build allows it. Where it does not — a YAML `env:` block cannot read
//! a Rust `const`, and `Cargo.toml` cannot read `package.json` — the assertion goes here. This module
//! is the home for those: new cross-artifact constant, new `#[test]`, not a new comment.
//!
//! # Why the tests read files rather than pinning literals
//!
//! Each test names one value and locates it in each artifact by key, then asserts the values agree —
//! it never states what the value *should be*. Pinning the literal (`assert_eq!(reference, "v0.13.2")`)
//! would turn every legitimate bump into a test edit, and a test that must be edited on every routine
//! change gets edited without being read. These tests stay silent through a correct bump and fail only
//! on a partial one, which is the only event worth interrupting anybody for.
//!
//! # Scope
//!
//! In-repo pairs only. The same pattern spans repos — wicked-core's bus TTL defaults must equal
//! wicked-bus `lib/config.js`'s, and crew re-spells core's artifact paths in five places (core#170) —
//! and no test in this repo can read a file that is not in it. Those need a shared artifact or a
//! derived value, not an assertion; they are tracked separately.

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    /// Read a repo-relative artifact, panicking with the full path if it is missing.
    ///
    /// Deliberately not `Option`: if one of these files is renamed, a test that quietly skips is a
    /// test that reports success for a pin it no longer checks. Loud is correct here — the fix is to
    /// update the path, which takes a second and is exactly the moment to notice the pin exists.
    fn read(rel: &str) -> String {
        let path = repo_root().join(rel);
        std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("lockstep pin reads {} — {e}", path.display()))
    }

    /// The value of a top-level-ish YAML scalar `key: value`, first occurrence.
    ///
    /// Comment lines are skipped: the workflows *discuss* these keys in prose right above setting
    /// them, and a scanner that matched the prose would compare a sentence against a version string.
    /// Trailing `# ...` comments on the value line are stripped for the same reason.
    fn yaml_scalar(text: &str, key: &str) -> Option<String> {
        let needle = format!("{key}:");
        text.lines()
            .map(str::trim)
            .filter(|l| !l.starts_with('#'))
            .find_map(|l| l.strip_prefix(&needle))
            .map(|v| {
                let v = v.split('#').next().unwrap_or(v);
                v.trim().trim_matches(['"', '\'']).to_string()
            })
    }

    /// Every value of a repeated YAML list entry `- key: value` (a build matrix leg).
    fn yaml_list_values(text: &str, key: &str) -> BTreeSet<String> {
        let needle = format!("- {key}:");
        text.lines()
            .map(str::trim)
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| l.strip_prefix(&needle))
            .map(|v| {
                let v = v.split('#').next().unwrap_or(v);
                v.trim().trim_matches(['"', '\'']).to_string()
            })
            .collect()
    }

    /// The build-matrix targets in `napi-release.yml`. The matrix is DATA: the `select` job writes the
    /// legs as a JSON document (`{"target": "...", "runner": "..."}`) so it can drop the macOS legs when
    /// the Mac mini built them, and `build` reads it with `fromJSON`. A matrix still written as YAML
    /// `- target:` lines is read too, so either spelling is checked; a workflow that names no target in
    /// either form yields an empty set and fails the comparison below, never a silent pass.
    fn workflow_matrix_targets(text: &str) -> BTreeSet<String> {
        let mut out = yaml_list_values(text, "target");
        let needle = "\"target\":";
        for line in text.lines().map(str::trim).filter(|l| !l.starts_with('#')) {
            let mut rest = line;
            while let Some(i) = rest.find(needle) {
                rest = &rest[i + needle.len()..];
                if let Some(v) = rest.trim_start().strip_prefix('"') {
                    if let Some(end) = v.find('"') {
                        out.insert(v[..end].to_string());
                    }
                }
            }
        }
        out
    }

    /// The `version` of the `[package]` section of a Cargo manifest.
    ///
    /// Scoped to `[package]` on purpose — `version` also appears under `[dependencies]`, and the
    /// first match in the file is only the package's own by convention.
    fn cargo_package_version(manifest: &Path) -> String {
        let text = std::fs::read_to_string(manifest)
            .unwrap_or_else(|e| panic!("lockstep pin reads {} — {e}", manifest.display()));
        let mut in_package = false;
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                in_package = line == "[package]";
                continue;
            }
            if !in_package {
                continue;
            }
            if let Some(v) = line.strip_prefix("version") {
                return v
                    .trim_start()
                    .strip_prefix('=')
                    .unwrap_or(v)
                    .trim()
                    .trim_matches('"')
                    .to_string();
            }
        }
        panic!("no [package] version in {}", manifest.display())
    }

    fn core_ts_package_json() -> serde_json::Value {
        let raw = read("crates/wicked-core-ts/package.json");
        serde_json::from_str(&raw).expect("crates/wicked-core-ts/package.json is valid JSON")
    }

    /// wicked-core once resolved wicked-estate through relative PATH deps, so both CI and the napi
    /// release build had to check estate out as a sibling and pin the SAME `WICKED_ESTATE_REF` — a
    /// skew there shipped a `.node` bundling an estate no test in this repo exercised. That coupling
    /// is gone: estate is an ordinary versioned crates.io dependency now, so CI, local, and the
    /// release all resolve the identical published release with nothing left to keep in sync.
    ///
    /// This pin guards the kill. A `WICKED_ESTATE_REF` reappearing in either workflow means the
    /// sibling-checkout coupling — and its silent artifact-drift class — is being reintroduced.
    #[test]
    fn no_workflow_pins_a_raw_estate_ref() {
        const KEY: &str = "WICKED_ESTATE_REF";
        for wf in [
            ".github/workflows/ci.yml",
            ".github/workflows/napi-release.yml",
        ] {
            assert!(
                yaml_scalar(&read(wf), KEY).is_none(),
                "{wf} pins {KEY} — estate is a versioned crates.io dependency now, not a sibling \
                 checkout. Remove the ref pin; there is nothing to keep in lockstep."
            );
        }
    }

    /// wicked-estate is pinned in SIX manifests (the root, apps-core, governance, council, the
    /// napi crate outside the workspace) and resolved in TWO lockfiles (the workspace's and the
    /// napi crate's). One pin left behind on a bump resolves a second estate release beside the
    /// first: either a type mismatch at the AnyStore seam, or — for the napi crate, which the
    /// workspace build never compiles — a `.node` bundling an estate no test in this repo
    /// exercised (core#742 moved 0.16.7 → 0.21.0 across all of them). Every `wicked-estate-*`
    /// requirement in every manifest, and every `wicked-estate-*` package in both lockfiles, names
    /// the same version; the test never says which.
    #[test]
    fn every_manifest_and_lockfile_names_one_estate_release() {
        let root = repo_root();
        let mut manifests = vec![root.join("Cargo.toml")];
        for entry in std::fs::read_dir(root.join("crates")).expect("crates/ is readable") {
            let m = entry.unwrap().path().join("Cargo.toml");
            if m.is_file() {
                manifests.push(m);
            }
        }
        let mut pins: BTreeSet<(String, String)> = BTreeSet::new();
        for m in &manifests {
            let text = std::fs::read_to_string(m).unwrap();
            // Only the dependency tables are pins: `[dependencies]`, `[dev-dependencies]`,
            // `[build-dependencies]`, `[workspace.dependencies]`, `[target.'cfg(..)'.dependencies]`.
            // A `wicked-estate-*` key under `[features]` (`wicked-estate-store = []`) or a
            // comment is not one.
            let mut in_deps = false;
            for line in text.lines() {
                let line = line.trim();
                if line.starts_with('#') {
                    continue;
                }
                if let Some(section) = line.strip_prefix('[') {
                    let section = section.trim_end_matches(']').trim_start_matches('[');
                    in_deps = section.ends_with("dependencies");
                    continue;
                }
                if !in_deps {
                    continue;
                }
                let Some((dep, spec)) = line.split_once('=') else {
                    continue;
                };
                let dep = dep.trim();
                if !dep.starts_with("wicked-estate-") {
                    continue;
                }
                let spec = spec.trim();
                let version = if let Some(inner) = spec.strip_prefix('{') {
                    inner
                        .split(',')
                        .map(str::trim)
                        .find_map(|kv| kv.strip_prefix("version"))
                        .and_then(|v| v.trim().strip_prefix('='))
                        .map(|v| v.trim().trim_matches(|c| c == '"' || c == '}').to_string())
                } else {
                    Some(spec.trim_matches('"').to_string())
                };
                let version = version.unwrap_or_else(|| {
                    panic!(
                        "{}: `{line}` pins no version",
                        m.strip_prefix(&root).unwrap().display()
                    )
                });
                pins.insert((
                    format!("{}: {dep}", m.strip_prefix(&root).unwrap().display()),
                    version,
                ));
            }
        }
        assert!(
            pins.len() >= 6,
            "expected the estate pins across the manifests, found {pins:?}"
        );
        let versions: BTreeSet<&str> = pins.iter().map(|(_, v)| v.as_str()).collect();
        assert_eq!(
            versions.len(),
            1,
            "the manifests pin more than one wicked-estate release — a bump left one behind:\n{}",
            pins.iter()
                .map(|(k, v)| format!("  {k} = {v}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        let pinned = versions.into_iter().next().unwrap();
        for lock in ["Cargo.lock", "crates/wicked-core-ts/Cargo.lock"] {
            let text = read(lock);
            let mut name: Option<&str> = None;
            let mut seen = 0;
            for line in text.lines() {
                if let Some(n) = line.strip_prefix("name = ") {
                    let n = n.trim_matches('"');
                    name = n.starts_with("wicked-estate-").then_some(n);
                } else if let (Some(n), Some(v)) = (name, line.strip_prefix("version = ")) {
                    let v = v.trim_matches('"');
                    assert_eq!(
                        v, pinned,
                        "{lock} resolves {n} {v} while the manifests pin {pinned} — run `cargo \
                         update -p {n}` in that lockfile's directory"
                    );
                    seen += 1;
                    name = None;
                }
            }
            assert!(seen >= 6, "{lock} lists no wicked-estate packages ({seen})");
        }
    }

    /// The addon's version is written in three places: the crate manifest napi compiles, the
    /// package.json npm publishes, and one entry per platform in `optionalDependencies` — the
    /// per-target packages that carry the actual `.node`.
    ///
    /// npm resolves those optional deps at their pinned version, not the parent's. Publish a `0.3.1`
    /// shim whose optionalDependencies still say `0.3.0` and `npm install` succeeds, downloads the
    /// previous release's binary, and the caller runs new JS against an old addon. There is no error
    /// at install time and no error at load time — only whatever the ABI mismatch does later.
    #[test]
    fn the_addon_ships_one_version_everywhere_it_is_written() {
        let crate_version =
            cargo_package_version(&repo_root().join("crates/wicked-core-ts/Cargo.toml"));
        let pkg = core_ts_package_json();
        let pkg_version = pkg["version"].as_str().expect("package.json has a version");

        assert_eq!(
            crate_version, pkg_version,
            "Cargo.toml is {crate_version} and package.json is {pkg_version}. napi builds the addon \
             from the crate and publishes it under the package version; they name the same artifact."
        );

        let optional = pkg["optionalDependencies"]
            .as_object()
            .expect("package.json has optionalDependencies");
        assert!(
            !optional.is_empty(),
            "no optionalDependencies — the platform packages that carry the .node are how the addon \
             is delivered, and this pin cannot check a list that is not there"
        );
        for (name, version) in optional {
            assert_eq!(
                version.as_str(),
                Some(pkg_version),
                "optionalDependencies[{name}] is {version} but the package is {pkg_version}; npm \
                 would install that platform's PREVIOUS binary alongside the new JS"
            );
        }
    }

    /// The set of targets the addon supports is written three times: the napi `triples` the CLI
    /// assembles platform packages from, the `optionalDependencies` npm installs them by, and the
    /// release workflow's build matrix that produces the `.node` for each.
    ///
    /// Drop a target from the matrix but leave it in the other two and the release still succeeds:
    /// npm gets a platform package for a binary that was never built. Users on that platform install
    /// cleanly and fail at `require`. Add one to the matrix only, and it is built and thrown away.
    #[test]
    fn every_supported_target_is_built_published_and_installable() {
        /// napi's triple → platform-package suffix convention, spelled once.
        ///
        /// This mapping is the one thing here that IS a hard-coded correspondence, because it is
        /// npm's and napi's, not ours — `x86_64-pc-windows-msvc` is `win32-x64-msvc` no matter what
        /// this repo does. An unmapped triple fails loudly below rather than being skipped.
        const SUFFIX: &[(&str, &str)] = &[
            ("x86_64-apple-darwin", "darwin-x64"),
            ("aarch64-apple-darwin", "darwin-arm64"),
            ("x86_64-unknown-linux-gnu", "linux-x64-gnu"),
            ("aarch64-unknown-linux-gnu", "linux-arm64-gnu"),
            ("x86_64-pc-windows-msvc", "win32-x64-msvc"),
        ];

        let pkg = core_ts_package_json();
        let pkg_name = pkg["name"].as_str().expect("package.json has a name");

        let triples: BTreeSet<String> = pkg["napi"]["triples"]["additional"]
            .as_array()
            .expect("package.json napi.triples.additional")
            .iter()
            .map(|t| t.as_str().expect("a triple is a string").to_string())
            .collect();
        assert!(!triples.is_empty(), "napi.triples.additional is empty");

        let matrix = workflow_matrix_targets(&read(".github/workflows/napi-release.yml"));
        assert_eq!(
            triples,
            matrix,
            "napi.triples.additional and the napi-release.yml build matrix disagree.\n  \
             declared but never built: {:?}\n  built but never published: {:?}",
            triples.difference(&matrix).collect::<Vec<_>>(),
            matrix.difference(&triples).collect::<Vec<_>>()
        );

        let optional: BTreeSet<String> = pkg["optionalDependencies"]
            .as_object()
            .expect("package.json has optionalDependencies")
            .keys()
            .cloned()
            .collect();
        let expected: BTreeSet<String> = triples
            .iter()
            .map(|t| {
                let suffix = SUFFIX
                    .iter()
                    .find(|(triple, _)| triple == t)
                    .unwrap_or_else(|| {
                        panic!(
                            "triple {t} has no npm platform suffix in this test's mapping — add it \
                             (see napi's `platform` naming) so the pin covers the new target"
                        )
                    })
                    .1;
                format!("{pkg_name}-{suffix}")
            })
            .collect();
        assert_eq!(
            optional,
            expected,
            "optionalDependencies does not match the supported triples.\n  \
             missing (built, but npm cannot install it): {:?}\n  \
             extra (npm installs it, but nothing builds it): {:?}",
            expected.difference(&optional).collect::<Vec<_>>(),
            optional.difference(&expected).collect::<Vec<_>>()
        );
    }

    /// (core#1109) An engine before core#1109 checked a run on this repo out at
    /// `<clone>/wicked-worktrees/<id>`, INSIDE the main clone, and such trees keep running there.
    /// Cargo finds a package's workspace by walking up to the first `[workspace]` that does not
    /// exclude it: from the worktree's `crates/wicked-core-ts` it passes the worktree's own root (which excludes
    /// core-ts) and reaches the main clone's manifest. Unless that manifest excludes the worktrees
    /// directory, it claims core-ts and cargo refuses the package ("believes it's in a workspace
    /// when it's not"). The fixture lays out that nesting with this repo's real `[workspace]`
    /// table at both levels and asks cargo itself.
    #[test]
    fn a_run_worktree_core_ts_is_outside_the_clone_workspace_1109() {
        let manifest = read("Cargo.toml");
        let mut table = String::new();
        let mut inside = false;
        for line in manifest.lines() {
            if line.starts_with('[') {
                inside = line.trim() == "[workspace]";
            }
            if inside {
                table.push_str(line);
                table.push('\n');
            }
        }
        assert!(
            table.contains("exclude"),
            "the root [workspace] table: {table}"
        );
        let fixture = std::env::temp_dir().join(format!(
            "wicked-1109-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let clone = fixture.join("clone");
        // The in-clone layout: new run trees sit beside the clone (core#1109), but trees an engine
        // minted before that keep running inside it, so the manifest's exclude still matters.
        let tree = clone.join("wicked-worktrees").join("run-1");
        let core_ts = tree.join("crates").join("wicked-core-ts");
        std::fs::create_dir_all(&core_ts).unwrap();
        std::fs::write(clone.join("Cargo.toml"), &table).unwrap();
        std::fs::write(tree.join("Cargo.toml"), &table).unwrap();
        std::fs::write(
            core_ts.join("Cargo.toml"),
            "[package]\nname = \"wicked-core-ts\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n\
             [lib]\npath = \"lib.rs\"\n",
        )
        .unwrap();
        std::fs::write(core_ts.join("lib.rs"), "").unwrap();
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        // spawn-audit: test-only (cargo itself, on a fixture manifest; it reads no engine state).
        let out = std::process::Command::new(cargo)
            .args([
                "metadata",
                "--no-deps",
                "--offline",
                "--format-version",
                "1",
            ])
            .arg("--manifest-path")
            .arg(core_ts.join("Cargo.toml"))
            // Cargo never walks above `CARGO_HOME` looking for a workspace root: bounding it at the
            // fixture keeps a cargo workspace around the host temp dir out of the answer (a
            // governed seat's TMPDIR is `<worktree>/tmp`, inside this repo's own workspace).
            .env("CARGO_HOME", &fixture)
            .current_dir(&fixture)
            .output()
            .expect("cargo runs");
        let _ = std::fs::remove_dir_all(&fixture);
        assert!(
            out.status.success(),
            "cargo refused core-ts in a run worktree nested in the clone: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// The matrix reader sees both spellings and ignores comments, and the shipped workflow names all five.
    #[test]
    fn the_matrix_reader_sees_yaml_and_json_legs() {
        let yaml = "        include:\n          - target: a-apple-darwin  # c\n          # - target: commented\n";
        let json = "{\"include\": [{\"target\": \"b-linux\", \"runner\": \"x\"}, {\"target\":\"c-win\"}]}\n";
        let got = workflow_matrix_targets(&format!("{yaml}{json}"));
        assert_eq!(
            got.into_iter().collect::<Vec<_>>(),
            vec!["a-apple-darwin", "b-linux", "c-win"]
        );
        let real = workflow_matrix_targets(&read(".github/workflows/napi-release.yml"));
        assert_eq!(real.len(), 5, "napi-release.yml legs: {real:?}");
    }
}
