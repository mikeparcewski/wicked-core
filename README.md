# wicked-core

Core runs workflows inside your application. Give it a plan, a set of workers and the decisions that need approval. It assigns work, records attempts and can pause before the next step until a person decides. For a bug fix, you can follow the work from reproducing the problem to checking the fix.

You can use the Rust library, the command line or the native Node binding on their own. [Crew](https://github.com/mikeparcewski/wicked-crew) embeds the binding when you want a service that several people can use. [Studio](https://github.com/mikeparcewski/wicked-studio) provides the interface for that service.

[Embed Core in your application](docs/embedding-core.md) · [How a workflow runs](docs/architecture.md) · [Runtime storage](#runtime-storage) · [Tests and limits](docs/whats-tested.md)

## Check a plan in your own Rust project

Suppose your build system generates a workflow. You want to catch a test scheduled before the change it needs. Core can check that plan before opening a database or starting a worker.

Use stable Rust, Cargo and a native C toolchain. The first build needs access to the dependencies or a populated Cargo cache. Keep this whole checkout, including the four crates under [`crates/`](crates) that the [Rust manifest](Cargo.toml#L52) uses by path. Cargo also resolves [Estate crates](Cargo.toml#L59-L65) from the registry. You can use the planning API without installing Estate’s CLI or running its MCP server.

From the directory containing `wicked-core/`, run `cargo new --bin check-plan`. Add this line under `[dependencies]` in `check-plan/Cargo.toml`.

```toml
wicked-core = { path = "../wicked-core" }
```

Replace `check-plan/src/main.rs` with this program.

```rust
use wicked_core::{catalog, compose, PlanStep, PlanSteps};

fn main() {
    let step = |id: &str| PlanStep {
        id: id.into(),
        catalog: id.into(),
        ..Default::default()
    };
    let mut plan = PlanSteps {
        steps: vec![step("build"), step("test")],
        ..Default::default()
    };

    let workflow = compose(catalog(), &plan).expect("build before test");
    println!("test depends on {:?}", workflow.phases[1].depends_on);

    plan.steps.reverse();
    let refusal = compose(catalog(), &plan).expect_err("test before build");
    println!("{}", refusal.reason());
}
```

Run `cargo run --manifest-path check-plan/Cargo.toml` from the same parent directory. Expect two lines.

```text
test depends on ["build"]
evaluator_precedes_creator
```

Here the plan leaves dependencies unspecified, so Core [infers them](src/plan.rs#L1318). Explicit dependencies change that behavior. This example checks the plan only. To try a run that waits for approval, follow the [Node example with a stub worker](docs/embedding-core.md#try-a-run-with-a-stub-worker).

## Choose an entry point

| Your goal | Start here |
|---|---|
| Check a plan or run work in a Rust process | `wicked-core` **0.4.0** exports [`compose`](src/plan.rs#L1284), [`Core::spawn`](src/lib.rs#L1151) and [`Core::spawn_with_engine`](src/lib.rs#L1160) for your own dispatcher and runner. |
| Integrate with a Node application | [`wicked-core-ts` **0.21.1**](crates/wicked-core-ts/package.json#L2) needs Node 20 or newer and a native binary for the host. See the [TypeScript declarations](crates/wicked-core-ts/index.d.ts#L243). |
| Inspect a repository from a shell | [Build the Rust CLI](docs/embedding-core.md#use-the-command-line) and preview which Cargo tests a change affects. |

These versions identify the source in this checkout. The Rust crate and Node package have separate version numbers.

## Built-in workflows

The [preset catalog](src/catalog.rs#L172) includes `analyze`, `bug`, `feature` and `migration`. The [bug preset](src/catalog.rs#L1050) moves through triage, reproduction, a fix and verification. A project can [override a preset locally](tests/presets.rs#L431), so inspect the resolved plan before you approve it.

A workflow can require a separate reviewer. Changing a model name alone does not establish independence. Core [compares worker identities and observed providers](src/observed_provider.rs#L132). In a run that permits a stand-in, the operator can consent to another session of the same worker. The [run record identifies that review as a stand-in](tests/stand_in_review.rs#L241). In power mode, [three failed handoff rounds](src/actor/power_tests.rs#L593) leave the next decision to a person. See [approval, retries and recovery](docs/whats-tested.md#approval-and-recovery).

## Runtime storage

| Configuration | Where the records go |
|---|---|
| `Core::spawn("core.db")` or `Core.spawn("core.db")` | The actor owns a local SQLite store. By default, memory and knowledge can create `core.db.mem` and `core.db.knowledge`. Per-run event logs go under `core.db.events/`. |
| `:memory:` | The main store and the default local memory and knowledge stores are temporary. Core omits the persistent run log. Choose a file if you need to resume across restarts. |
| A PostgreSQL specification passed directly to Core | Rust needs the `postgres` feature. The Node binding enables it. The main store uses PostgreSQL. Event logs and any local memory or knowledge stores still use a local base path. |
| Crew as the host | Crew’s [`--db` option](https://github.com/mikeparcewski/wicked-crew/blob/228ad3aa92963341661adb55bc453d9ddaadcf66/packages/crew/src/cli/index.ts#L637) accepts a local file or `:memory:`. A team can configure separate stores for governance and repository graphs while each service keeps its own job history. |

For a wrapped CLI worker that uses the [input gate hook](src/actor.rs#L190-L216), pass Core a file-backed SQLite path that the hook can open. See [storage and shutdown](docs/embedding-core.md#storage-and-shutdown) before moving data or choosing a shared backend.

## Platform support

The [Node package](crates/wicked-core-ts/package.json#L21) lists macOS and GNU/Linux for x64 and arm64, plus Windows x64 with MSVC. Verify a matching native binary for your build. Worker containers, local models and live database connections have their own requirements.

Choose the host before you start a job. A native package can load on a host that cannot run governed work.

| Host | Repository checks and workers |
|---|---|
| macOS | The default runner tries a local Linux pod first. If it falls back to `sandbox-exec`, inspect the recorded reason. |
| Linux | Install `bwrap` with `apt install bubblewrap` or `dnf install bubblewrap`. Without it the default host runner denies the check. |
| WSL2 | Run the daemon inside the Linux distribution and clone there, for example under `~/src`. Container workers refuse checkouts under `/mnt/<drive>`. WSL2 still needs testing on a Windows host. |
| Native Windows, including Git Bash | Governed runs that require repository checks are unsupported. The host denies those checks by default and cannot start container workers. |

**Keep repository checks isolated.** The host setting `WICKED_REPO_CHECKS_UNSANDBOXED=1`
allows repository code to run without containment when the host sandbox is unavailable.
It has the permissions of the service user. Leave it unset on shared hosts and for
untrusted code. A result marked `sandbox_level: "none"` provides test evidence only.
This setting does not enable Windows container workers.

**Check the worker cluster.** On the machine running Core, use the native
`wicked-core` executable. Replace `/absolute/path/to/state` with the daemon’s
state directory.

```sh
wicked-core cluster --help
wicked-core cluster status --home /absolute/path/to/state --json
```

The [status command](src/k8s/cli.rs#L271) reports whether the cluster is
configured and reachable. If both values are false, read `detail` first. For
example, a missing `kubectl` produces `no_cluster` and exit code 1. Run these
checks before you plan a job. Installation changes the cluster and requires
an administrator.

The [worker checks](docs/embedding-core.md#configure-workers-and-checks)
expect a local single-node cluster. On Linux, [image handling](src/k8s/modes.rs#L438)
matters. The setup command expects the worker and builder to share an image
store. For kind, use the administrator’s `cluster install` path. For k3s,
use nerdctl with the k3s containerd store or have the administrator use
`cluster install`. Check a real job separately on your platform.

Set a positive per-pod process limit of at most 4096. For kind, include
`podPidsLimit: 4096` in the kubelet configuration before cluster creation and
use a network plugin that enforces NetworkPolicy. For k3s, start the server
with `--kubelet-arg=pod-max-pids=4096` and keep network policy enforcement
enabled. Verify the effective limit before starting workers.

Core builds a missing managed image when you first use that helper. A compatible image you already have or a custom image you select may use a different version.

For container workers, `CARGO_HOME` uses a per-run, per-CLI directory. A full worker also builds there, while a fenced unit keeps its per-unit `scratch/target`, removed at settle. See [worker storage](src/worker_sandbox.rs#L1630) and [execution settings](docs/embedding-core.md#configure-workers-and-checks).

**Local models for governed seats.** For a container worker, point `WICKED_LOCAL_MODELS_FILE` to a TOML file. This example assumes the host can reach an OpenAI-compatible chat endpoint serving the named model. Adjust the model and host port for your server.

```toml
# default = "ollama/qwen3-coder:30b"

[[backend]]
name = "ollama"
base_url = "http://127.0.0.1:11434/v1"
models = ["qwen3-coder:30b"]
# key_env = "VLLM_API_KEY"
# seats = ["opencode", "pi"]
# wires = ["chat"]
```

If a Kubernetes Service forwards to a different pod port, set `target_port`
to that pod port. The gateway needs the actual destination for its egress policy.
For a host URL omit `target_port`. The host port is used directly.

The [gateway](src/seat_gateway.rs#L147) supports `opencode` and `pi` over chat. The [default seat](src/local_models.rs#L422) is `opencode`. To use an API key, set `key_env` to the name of its environment variable and keep the value out of the file. The [parser test](src/local_models.rs#L962) reads this example with the optional default both off and on.

## Further reading

- [Steering rules](crates/wicked-governance/README.md) and [repository coverage](docs/embedding-core.md#inspect-rules-and-requirements)
- [Tests and limits](docs/whats-tested.md), [changelog](CHANGELOG.md), [contribution notes](changelog.d/README.md) and [MIT license](LICENSE)
- [Historical design](DESIGN.md) and [earlier dashboard proposal](ORCHESTRATOR.md)

**Tested** means a named automated test covers the behavior. **Not tried yet** means the full setup still needs a run. **Beta** marks known rough edges. **Checked on this release** requires a passing check on the exact build you install.
