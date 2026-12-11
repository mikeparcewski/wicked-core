//! Exercise the production image-build path without a container daemon or the root unit-test
//! binary. The runtime records builds and models images surviving between CLI invocations.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

/// SAFETY: runs before main on one thread, before any test can emit an event.
#[ctor::ctor(unsafe)]
fn arm_hermetic_emit_spool() {
    wicked_apps_core::emit::hermetic_test_spool();
}

fn build(root: &Path, base: Option<&str>) -> String {
    build_with_id(root, base, 0)
}

/// core#2178: `seat-image --repo` on a credentialed Postgres store URL names it by its scheme only.
#[test]
fn seat_image_never_prints_a_store_password() {
    let out = Command::new(env!("CARGO_BIN_EXE_wicked-core"))
        .args([
            "seat-image",
            "--repo",
            "r",
            "--db",
            "postgres://wicked:s3cret@127.0.0.1:1/estate", // ggignore: made-up test value
        ])
        .output()
        .expect("seat-image runs");
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // It reached the store's open (review on #2174), not an argument error.
    assert!(
        !out.status.success() && said.contains("cannot open the store at postgres://"),
        "{}",
        said.replace("s3cret", "<password>")
    );
    assert!(
        !said.contains("s3cret"),
        "{}",
        said.replace("s3cret", "<password>")
    );
}

/// [`build`], with the runtime reporting image id `id` for every image it has.
fn build_with_id(root: &Path, base: Option<&str>, id: u32) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_wicked-core"));
    cmd.env("SEAT_TEST_IMAGE_ID", id.to_string());
    cmd.args(["seat-image", "build", "claude"])
        .env("WICKED_CONTAINER_RUNTIME", root.join("docker"))
        .env("SEAT_TEST_ROOT", root)
        .env_remove("WICKED_SEAT_BASE_IMAGE")
        .env_remove("WICKED_SEAT_BASE_DOCKERFILE")
        .env_remove("WICKED_SEAT_IMAGE_CLAUDE");
    if let Some(base) = base {
        cmd.env("WICKED_SEAT_BASE_IMAGE", base)
            .env("SEAT_TEST_OPERATOR_BASE", "1");
    } else {
        cmd.env_remove("SEAT_TEST_OPERATOR_BASE");
    }
    let out = cmd.output().expect("seat-image runs");
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn cli_builds_the_checks_base_first_reuses_it_and_recovers_after_gc() {
    let root = std::env::temp_dir().join(format!("wicked-seat-toolchain-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let runtime = root.join("docker");
    std::fs::write(
        &runtime,
        r##"#!/bin/sh
set -eu
cd "$SEAT_TEST_ROOT"
case "$1" in
  version) echo 29.5.3 ;;
  # The operator base is pinned by id for its seat build (core#1043): the tag and the listing of
  # older pins succeed and change nothing here.
  tag) ;;
  image)
    if [ "$2" = ls ]; then exit 0; fi
    test "$2" = inspect
    for tag do :; done
    test -f "$tag"
    printf 'sha256:%064d\n' "${SEAT_TEST_IMAGE_ID:-0}"
    ;;
  build)
    tag=
    while [ "$#" -gt 0 ]; do
      if [ "$1" = -t ]; then tag=$2; fi
      # Model an OCI worker: the default build cannot resolve containerd's local floor tag.
      if [ "$1" = --build-arg ] && [ "${SEAT_TEST_OPERATOR_BASE:-}" != 1 ]; then
        case "$2" in BASE=wicked-checks-floor:*) exit 42 ;; esac
      fi
      shift
    done
    test -n "$tag"
    cat > "$tag"
    echo "$tag" >> builds
    ;;
  *) exit 2 ;;
esac
"##,
    )
    .unwrap();
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o755)).unwrap();

    let first = build(&root, None);
    let builds = std::fs::read_to_string(root.join("builds")).unwrap();
    let tags: Vec<_> = builds.lines().collect();
    assert_eq!(tags.len(), 3, "launcher, checks base, seat: {builds}");
    assert!(tags[0].starts_with("wicked-floor:"), "{builds}");
    assert!(tags[1].starts_with("wicked-checks-floor:"), "{builds}");
    assert!(tags[2].starts_with("wicked-seat-claude:"), "{builds}");
    assert_eq!(
        std::fs::read_to_string(root.join(tags[1])).unwrap(),
        include_str!("../containers/checks/node22-rust.Dockerfile")
    );
    let recipe = std::fs::read_to_string(root.join(tags[2])).unwrap();
    assert_eq!(
        recipe
            .lines()
            .filter(|line| line.starts_with("FROM "))
            .collect::<Vec<_>>(),
        ["FROM ${BASE} AS wicked_toolchain", "FROM wicked_toolchain"]
    );
    assert_eq!(recipe.matches("ARG BASE=").count(), 1);
    assert_eq!(recipe.matches("ARG RUST_TOOLCHAIN=").count(), 1);
    assert_eq!(recipe.matches("https://sh.rustup.rs").count(), 1);

    // (core#1043) The same image named as an operator base is keyed by its image id: its own seat
    // tag, and a new one when the base is rebuilt under the same name. The default base's tag is
    // the one it always was.
    let seat_line = |out: &str| {
        out.lines()
            .find(|l| l.starts_with("claude: built "))
            .unwrap_or_else(|| panic!("{out}"))
            .to_string()
    };
    let operator = build(&root, Some(tags[1]));
    assert_ne!(seat_line(&first), seat_line(&operator));
    let rebuilt = build_with_id(&root, Some(tags[1]), 1);
    assert_ne!(seat_line(&operator), seat_line(&rebuilt));
    assert_eq!(first, build(&root, None));
    let reused = std::fs::read_to_string(root.join("builds")).unwrap();
    assert_eq!(reused.lines().count(), 6, "{reused}");
    assert_eq!(reused.lines().filter(|t| *t == tags[1]).count(), 1);
    assert_eq!(
        reused.lines().filter(|t| *t == tags[2]).count(),
        2,
        "{reused}"
    );

    // Retain the seat image, as a GC may remove only its base. The next build must repair it.
    std::fs::remove_file(root.join(tags[1])).unwrap();
    assert_eq!(first, build(&root, None));
    let repaired = std::fs::read_to_string(root.join("builds")).unwrap();
    assert_eq!(
        repaired.lines().skip(6).collect::<Vec<_>>(),
        [tags[1], tags[2]],
        "{repaired}"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn toolchain_ci_keeps_an_executable_tmpfs_and_the_restricted_runtime() {
    let ci: serde_yaml::Value =
        serde_yaml::from_str(include_str!("../.github/workflows/ci.yml")).unwrap();
    let job = &ci["jobs"]["seat-toolchain"];
    // Both architectures a seat runs on (core#1455): the x86_64 runner and the arm64 one.
    assert_eq!(job["runs-on"].as_str(), Some("${{ matrix.runner }}"));
    let runners: Vec<(&str, &str)> = job["strategy"]["matrix"]["include"]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|r| (r["arch"].as_str().unwrap(), r["runner"].as_str().unwrap()))
        .collect();
    assert_eq!(
        runners,
        [("x86_64", "ubuntu-latest"), ("arm64", "ubuntu-24.04-arm")]
    );
    let script = job["steps"]
        .as_sequence()
        .unwrap()
        .iter()
        .filter_map(|step| step["run"].as_str())
        .find(|script| script.contains("cargo run"))
        .unwrap();
    assert!(script.contains("--tmpfs /tmp:exec"));
    assert!(script.contains("--network none --read-only --user 1000:1000"));
    assert!(script.contains(
        "-i PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin HOME=/tmp"
    ));
    assert!(script
        .contains("cargo run && cargo clippy -- -D warnings && cargo fmt --check && cargo test"));
}

#[test]
fn cargo_lifecycle_docs_distinguish_fenced_targets_from_run_scoped_home() {
    for doc in [include_str!("../README.md"), include_str!("../AGENTS.md")] {
        let text = doc.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(text.contains("`CARGO_HOME`"));
        assert!(text.contains("per-run, per-CLI"));
        assert!(
            text.contains("a fenced unit keeps its per-unit `scratch/target`, removed at settle")
        );
    }
    let source = include_str!("../src/worker_sandbox.rs");
    let cache_docs = source
        .split("/// The per-seat cache dir")
        .nth(1)
        .unwrap()
        .split("pub(crate) fn seat_cache_dir")
        .next()
        .unwrap();
    assert!(cache_docs.contains("Non-cargo caches outlive"));
    assert!(cache_docs.contains("Cargo instead uses the run-scoped home"));
    let build_docs = source
        .split("/// Where a container seat's cargo state lives")
        .nth(1)
        .unwrap()
        .split("pub(crate) fn seat_build_dir")
        .next()
        .unwrap();
    assert!(build_docs.contains("dropped with the"));
    assert!(build_docs.contains("run namespace"));
    assert!(build_docs.contains("cargo home always stays here"));
}
