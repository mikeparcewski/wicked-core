# Embed Core in your application

Use [the Rust planning example](../README.md#check-a-plan-in-your-own-rust-project) if you only need to validate a proposed order. To run work, your application can host Core in its own process, subscribe to events and ask a person to resolve a gate. Crew and Studio are optional for these integrations.

## Try a run with a stub worker

From the root of a full checkout, use Node 20 or newer, npm, stable Rust, Cargo and a native C toolchain. The Node add-on has its own [Cargo manifest](../crates/wicked-core-ts/Cargo.toml#L15) and [npm scripts](../crates/wicked-core-ts/package.json#L35). It sits outside the root Rust workspace, so build it separately.

```sh
cd crates/wicked-core-ts
npm ci --ignore-scripts
npm run build:debug
npm run smoke
```

The [smoke example](../crates/wicked-core-ts/smoke.mjs#L70) creates a temporary SQLite database and prints its location. It starts a stub worker, subscribes to events, launches `smoke-1` and waits for `awaitingHuman` before the first unit. The script approves that gate itself. Look for `stub-output`, a completed session and `[smoke] PASS`. This exercises the local binding and actor. It needs no model account. It leaves the temporary directory for inspection.

### Load the binding in another build

For a source build, keep the generated native binary beside [`index.js`](../crates/wicked-core-ts/index.js#L306). If your application lives in `my-app/` beside `wicked-core/`, save the following as `my-app/presets.cjs` and run `node my-app/presets.cjs` from their parent directory.

```js
process.env.WICKED_MEMORY_EMBEDDER = "hash"
const { Core } = require("../wicked-core/crates/wicked-core-ts")

async function main() {
  const core = Core.spawnStub(":memory:")
  try {
    const presets = JSON.parse(await core.listPresets())
    const bug = presets.find(p => p.name === "bug")
    if (!bug) throw new Error("Missing bug preset")
    console.log(bug.title)
  } finally {
    if (!(await core.shutdown())) throw new Error("Core shutdown incomplete")
  }
}

main().catch(error => {
  console.error(error.message)
  process.exitCode = 1
})
```

Like the smoke script, this example [uses hash-based memory lookup](../src/memory.rs#L214) to avoid loading an embedding model. The expected title is [`Fix a bug`](../src/catalog.rs#L435). [`listPresets`](../crates/wicked-core-ts/src/lib.rs#L2565) returns JSON text. Pass a project ID to inspect that project’s choices. For a packaged dependency, require `wicked-core-ts` and keep the matching platform package at the [same binding version](../crates/wicked-core-ts/package.json#L46). Check availability for your target. TypeScript uses [`index.d.ts`](../crates/wicked-core-ts/index.d.ts#L243).

## Connect your own workers

A seat is a configured worker that can take a role in a run. A gate is a point where the engine waits for a decision. For real work, supply the worker configuration and access your workflow needs. Keep each run’s ID so that a disconnected client can find it again.

| Action | Rust | Node |
|---|---|---|
| Open the engine | [`Core::spawn(path)`](../src/lib.rs#L1151) | [`Core.spawn(path)`](../crates/wicked-core-ts/src/lib.rs#L1144) |
| Subscribe before launching | [`core.subscribe()`](../src/lib.rs#L1514) returns a receiver of `CoreEvent` | [`core.subscribe(callback)`](../crates/wicked-core-ts/index.d.ts#L516) supplies an error or JSON event text. Keep the returned subscription. |
| Register a checkout | [`core.register_repo(spec)`](../src/lib.rs#L1872) returns a repository entry. | [`JSON.parse(await core.registerRepo(name, rootPath))`](../crates/wicked-core-ts/src/lib.rs#L2377) returns the entry. Keep its `id`. |
| Launch | [`core.launch_run(spec)`](../src/lib.rs#L1623) | [`await core.launchRun(options)`](../crates/wicked-core-ts/src/lib.rs#L1814) |
| Inspect progress | [`core.session_detail(id)`](../src/lib.rs#L2702) | [`JSON.parse(await core.sessionDetail(id))`](../crates/wicked-core-ts/src/lib.rs#L2286) |
| Resolve a simple approval | [`core.confirm_gate(id, decision)`](../src/lib.rs#L1650) | [`await core.confirmGate(id, approve)`](../crates/wicked-core-ts/index.d.ts#L598) |
| Resume an existing run | [`core.resume_run(id)`](../src/lib.rs#L1635) | [`await core.resumeRun(id)`](../crates/wicked-core-ts/index.d.ts#L547) |
| Request cancellation | [`core.cancel_run(id)`](../src/lib.rs#L1777) | [`await core.cancelRun(id)`](../crates/wicked-core-ts/index.d.ts#L613) |

**Rust.** For a custom integration, [`Core::spawn_with_engine`](../src/lib.rs#L1160) takes a store path, a shared `wicked_council::types::Dispatcher` and a shared `wicked_core::StepRunner`. Add `wicked-council = { path = "../wicked-core/crates/wicked-council" }` to the same dependencies as Core if you implement that trait. The [test dispatcher and runner](../tests/presets.rs#L32) show the two roles. The dispatcher returns a vote. The runner receives a unit and returns its output and status. The example [builds a launch specification](../tests/presets.rs#L144) separately.

**Node.** [`Core.spawnStub`](../crates/wicked-core-ts/src/lib.rs#L1158) supplies a fixed dispatcher and runner. For a real run, `Core.spawn` uses the engine’s worker implementation. Supply `problem`, a unique `sessionId` and `clisJson` in [`LaunchOptions`](../crates/wicked-core-ts/index.d.ts#L46). [`Core.registryRoster()`](../crates/wicked-core-ts/src/lib.rs#L1171) returns JSON text. Use `JSON.parse(Core.registryRoster())`, select the worker records you have configured by `key` and pass `JSON.stringify(selected)` as [`clisJson`](../crates/wicked-core-ts/src/lib.rs#L991). Check the provider’s sign-in separately. Set `workflow` to a preset ID and `repoRef` to the registered repository ID when needed.

**Decisions.** A successful launch returns a run ID. Follow the run to its terminal status. When it pauses, show the current prompt and available decisions. In a multi-user client, send the expected unit, plan revision and gate sequence with the decision where applicable. Rust exposes [`confirm_gate_expecting`](../src/lib.rs#L1676). If the gate changed, refresh the session before asking again. After a restart, inspect the stored session first. A [paused plan can still require approval](../tests/plan_approval_gate.rs#L981) after you reopen the store.

**Delivery and decisions in the 0.21 binding.** Check the running engine with `core.capabilities()`. For a required human delivery approval (`human_only_delivery`), Rust hosts call `confirm_gate_by` with the current gate sequence. Node hosts send the sequence as `expectGateSeq` and the human assertion as the final argument to `confirmGate`. An omitted assertion keeps the gate open. The standalone CLI accepts a local operator's interactive terminal response for the current delivery. A piped answer cannot approve a delivery that needs a person.

For a decision job (`operator_pick`), record the operator's choice with `resolve_elicitation_as` in Rust or `resolveElicitation` in Node. Only a choice offered by the current decision attempt counts. In either API the host derives the human assertion from the authenticated principal or a trusted single-user interaction. An agent's message and an earlier plan approval cannot supply it. Where the loaded engine lacks the relevant capability, hold the action and upgrade the binding and its matching platform package.

## Use the command line

For a locked build, check that the [Estate version in the manifest](../Cargo.toml#L59) matches the [resolved version](../Cargo.lock#L3610-L3611). Use the corresponding release checkout once the dependencies are available in your registry.

Run this example at the release tag, after the required Estate packages are available and the lockfile resolves Estate 0.40.1. A preparation branch can still point to an older version and fail the locked build. Use a checkout with at least one previous commit so the preview can compare changes.

```sh
cargo build --locked -p wicked-core --bin wicked-core
./target/debug/wicked-core floor affected --repo . --base HEAD~1
```

The [preview](../src/floor_affected.rs#L920) reads the Git diff and non-ignored untracked files. It can also request [offline Cargo metadata](../src/floor_affected.rs#L777). It prints JSON containing `selection` and `argv`. It does not run the tests. Without a usable code graph for the base, expect `selection.mode` to be `full`, a reason and a null `argv`. Keep the full check in that case. To preview a smaller set, use an Estate graph indexed at the clean base commit. Set `graph` to the path of that database. Use the full commit ID because Core [compares the two IDs directly](../src/review_scale.rs#L584-L594). A shorthand like `HEAD~1` can make a current graph look stale.

```sh
base=$(git rev-parse --verify HEAD~1) &&
  ./target/debug/wicked-core floor affected --repo . --base "$base" --graph "${graph:?Set graph to the base graph file}"
```

For a supported change inside a module, look for `selection.mode` of `affected` and check the package and test names. Editing a [crate root](../src/floor_affected.rs#L1300) can still require the full suite. Read the reason before deciding what to run.

For a real run, use the [CLI commands](../src/bin/wicked-core.rs#L609) with a dedicated local database. Keep the path the same across commands. A command that opens the actor can initialize state, even when you are only inspecting status.

1. Run `wicked-core register-repo --path <checkout> --db <file>` and keep the returned repository ID. Use `wicked-core repos --db <file>` to list registrations.
2. After configuring the [worker environment](#configure-workers-and-checks), use `wicked-core run --problem "<request>" --workflow bug --repo <id> --session <new-id> --confirm before:1 --db <file>`. This starts real work. It can use provider credits and change files. By default the [command](../src/bin/wicked-core.rs#L959) supplies the full registry roster. To limit it to configured workers, add `--clis <key1>,<key2>` with your chosen registry keys. The command stops before launch if none match.
3. Read the prompt before deciding. [Leaving it unanswered](../src/bin/wicked-core.rs#L1065) leaves the gate open. Use `wicked-core reattach --session <id> --db <file>` to resume and follow the events.

The executable is under `target/debug/` by default. Use that path if it is outside your `PATH`. Replace angle-bracket placeholders before running any command.

## Configure workers and checks

The plan example and stub run do not require live workers. Production workers and repository checks have separate settings.

- The [CLI](../src/bin/wicked-core.rs#L600) calls [`default_seat_floor`](../src/container_floor.rs#L234) before starting the actor. It defaults an unset or blank `WICKED_SEAT_FLOOR` to `container`. Set the environment explicitly before starting your own application. The direct spawn functions do not call this CLI helper. For host execution, check the [local sandbox launcher](../src/worker_sandbox.rs#L726) and operating system support.
- For the Kubernetes worker path, configure a container image builder and `kubectl`. Use [`WICKED_K8S_CONTEXT` and `WICKED_K8S_KUBECONFIG`](../src/k8s/mod.rs#L227) for your chosen context and file, or the managed configuration. Core does not silently select your current context. Its [cluster check](../src/k8s/cluster.rs#L1193) expects a single node, [enforced network policies and a pod process limit](../src/k8s/render.rs#L1304). Check that your selected worker and model are available there. See the [local model example](../README.md#platform-support).
- [`WICKED_FLOOR_RUNNER`](../src/checks_container.rs#L139) selects how repository checks run. The options are `auto`, `container` and `sandbox`. Check the recorded runner and platform before relying on the result. A Linux container cannot exercise a macOS-only path.

## Storage and shutdown

Choose the main store when spawning Core. For a restart or a move, see [what to preserve](architecture.md#store-and-recover-work). The [CLI resolves its path](../src/bin/wicked-core.rs#L338) from `--db`, then `WICKED_COVERAGE_DB`, then `WICKED_ESTATE_DB`, then `wicked-estate.db` in the working directory. Give a running actor its own store and use its command API for changes.

| Record | Configuration and limits |
|---|---|
| Input gate hook for wrapped CLI workers | Choose a file-backed SQLite path for the main store. The hook runs in another process and needs to open the same file. The [actor](../src/actor.rs#L190-L216) requires a file path for this hook even when the binding supports PostgreSQL for sessions. |
| Sessions and units | The [actor](../src/actor.rs#L1144) opens SQLite for a local path. For PostgreSQL, enable `features = ["postgres"]` on the Rust dependency and pass a valid [Estate store specification](../crates/wicked-apps-core/src/lib.rs#L402) with one schema. The [binding](../crates/wicked-core-ts/Cargo.toml#L23) already enables that feature. |
| Memory and knowledge | By default, local files use the main path plus [`.mem`](../src/memory.rs#L256) and [`.knowledge`](../src/knowledge.rs#L26). If `WICKED_MEMORY_DB` or `WICKED_KNOWLEDGE_DB` points to PostgreSQL, Core [skips that local store](../src/actor.rs#L1225). A local override in either variable does not redirect this actor’s [default companion path](../src/actor.rs#L629). Its corresponding direct operations report the team store as unavailable. A host must provide a separate route to that data. |
| Event history | A file-backed run uses [`<store>.events/`](../src/event_log.rs#L153) with a [per-run NDJSON file](../src/event_log.rs#L226). `:memory:` has no persistent log. When the main store is a URL, the [local base](../src/actor.rs#L611) for events and any local companion stores is `.wicked-estate/graph.db` under the working directory. |
| Repository code graphs | Separate from job history. With a valid `WICKED_STORE_URL`, [team graph selection](../src/code_graph.rs#L597) derives a schema from the repository’s remote key. A registration without that key needs a remote before it can use this route. |
| Crew governance | With a compatible engine, `WICKED_RUNTIME=team` and a suitable `WICKED_STORE_URL`, [Crew can derive a governance schema](https://github.com/mikeparcewski/wicked-crew/blob/228ad3aa92963341661adb55bc453d9ddaadcf66/packages/crew/src/core/governance-store.ts#L369). Its local job store remains separate. |

Plan storage for each record type independently. Changing a connection setting does not migrate existing jobs. For the Node host, [close subscriptions](../crates/wicked-core-ts/src/lib.rs#L3937) and [await shutdown](../crates/wicked-core-ts/src/lib.rs#L1790). In Rust call [`core.shutdown(timeout)`](../src/lib.rs#L1579). A false return can mean [the deadline elapsed](../src/actor.rs#L47220) or [the event log could not be written](../src/actor.rs#L47284). Inspect the run and its log before continuing.

## Inspect rules and requirements

- [`wicked-core rules list --db <rules-file> --json`](../src/bin/wicked-core.rs#L2597) opens a local rules store read-only. Add `--include-retired` to include retired rules.
- [`wicked-core domain-graph --db <graph> --repo-root <checkout>`](../src/bin/wicked-core.rs#L1288) builds and **writes** the domain model from the repository’s existing graph data. Use `--out <file>` for an additional JSON export.
- [`wicked-core domain-ruling`](../src/bin/wicked-core.rs#L174-L178) records a person’s confirmation or rejection of an open statement or unaccounted target and rebuilds the model. Supply the repository root, expected target hash and author. For a statement, also supply its expected key. Inspect the current model before making this change.
- [`wicked-core coverage --db <graph> --json`](../src/bin/wicked-core.rs#L1410) reports how much behavior maps to requirements in that graph. It measures mapping, separate from which tests ran.

[Back to the README](../README.md) · [Tests and limits](whats-tested.md)

**Tested** means a named automated test covers the behavior. **Not tried yet** means the full setup still needs a run. **Beta** marks known rough edges. **Checked on this release** requires a passing check on the exact build you install.
