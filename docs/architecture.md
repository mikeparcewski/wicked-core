# How Core runs a workflow

Core coordinates work inside its host process. The host chooses the store,
the available workers and the decisions its users can make. A Rust program
can also [check a plan](../README.md#check-a-plan-in-your-own-rust-project)
without opening a store or calling a worker.

## Find the implementation

Start with the root `wicked-core` crate for an application. Keep its
[workspace members](../Cargo.toml#L22) together when using a path
dependency. They are local implementation dependencies of this checkout.

| Module | Responsibility |
|---|---|
| [Core](../src/lib.rs#L1151) | Exposes the engine handle and starts the actor that processes commands. |
| [wicked-apps-core](../crates/wicked-apps-core/src/lib.rs#L402) | Opens stores and supplies shared graph and decision types. |
| [wicked-orchestration](../crates/wicked-orchestration/src/lib.rs#L33) | Represents workflows and phases, gate outcomes and legal transitions. |
| [wicked-council](../crates/wicked-council/src/types.rs#L1769) | Defines worker, task, vote and dispatcher interfaces for council decisions. |
| [wicked-governance](../crates/wicked-governance/README.md) | Provides rule ingestion, recall, evaluation and retirement. |
| [wicked-core-ts](../crates/wicked-core-ts/README.md) | Exposes the engine to Node. Build this native package separately from the Rust workspace. |

## Follow a bug fix

1. **Resolve the plan.** The [bug preset](../src/catalog.rs#L1050) starts
   with triage, reproduction, a fix and verification. Inspect the plan that
   applies to this project. Local presets, dependencies and the selected
   launch mode can change what runs.
2. **Open the engine.** [Rust](../src/lib.rs#L1151) and the
   [Node binding](../crates/wicked-core-ts/src/lib.rs#L1144) expose the
   same engine. A [background actor](../src/lib.rs#L1278) owns the store.
   Send commands through the engine handle. An application with its own
   workers can [supply a dispatcher and a step runner](../src/lib.rs#L1160).
3. **Subscribe and launch.** Register the checkout on the worker side.
   Subscribe before launch to see live events. Keep the session ID. The
   [embedding guide](embedding-core.md#connect-your-own-workers) pairs the
   Rust calls with their Node equivalents.
4. **Inspect attempts.** A seat is a configured worker. An attempt records
   one try at a unit of work. A retry can change the worker or the result.
   Check which worker actually ran and which checks returned evidence.
   A worker saying it fixed the bug is a reason to inspect verification.
5. **Resolve decisions.** A gate can wait for a person. Read its reason
   and the current session before responding. When independent review
   matters, inspect the [observed provider](../src/observed_provider.rs#L132)
   and look for [stand-in consent](../tests/stand_in_review.rs#L241).
   A different model label alone cannot establish independence.
6. **Read the final state.** After a disconnect, read the session by ID
   before requesting more work. Check the result, required approvals and
   delivery separately. A completed local change can still need a push,
   pull request or merge.

## What the host provides

| Entry point | Responsibility |
|---|---|
| Rust or native Node binding | Your program supplies a working directory, authorized workers and caller permissions. The [stub example](embedding-core.md#try-a-run-with-a-stub-worker) exercises the lifecycle without a provider. |
| Core CLI | Each command selects its inputs. Use an explicit store path for reports. Check whether the selected command writes. |
| [Crew](https://github.com/mikeparcewski/wicked-crew) | Crew embeds Core in the job engine and supplies the HTTP service, account checks and worker setup. For shared jobs, use its [named accounts and connection guide](https://github.com/mikeparcewski/wicked-crew/blob/main/docs/auth.md). |
| [Studio](https://github.com/mikeparcewski/wicked-studio) | The browser connects to Crew. The checkouts and helper sign-ins stay on the service side. Off the service machine, connect over HTTPS or an SSH tunnel with sign-in required. |

An agent account, a Crew identity and credentials to open a pull request
are separate. See [worker setup](embedding-core.md#configure-workers-and-checks)
for an embedded host or [signing in helpers](https://github.com/mikeparcewski/wicked-crew/blob/main/docs/seats.md)
for Crew. A platform with a Node binary might still lack the runtime for
the repository’s checks.

## Store and recover work

Start with the [storage matrix](embedding-core.md#storage-and-shutdown).
Three details matter when restarting or moving an application.

- The main store holds the session. With a file, the default local
  [memory](../src/memory.rs#L256) and [knowledge](../src/knowledge.rs#L26)
  stores are siblings. With `:memory:` those default stores are temporary
  too. Agent worktrees, profile files and external effects can outlive the
  process.
- Direct Core with PostgreSQL still uses a [local base path](../src/actor.rs#L611)
  for run logs and any local companion stores. Preserve the working directory
  and configure each store deliberately. A team store for one kind of data
  does not migrate the other kinds. Crew’s `--db` accepts a local path or
  `:memory:`.
- Keep one actor responsible for the store. Close subscriptions, await
  shutdown and inspect any error before reopening it. Retain the original
  files and run ID. Look up the current state before retrying a step that
  could have an external effect.

## What a check establishes

[Steering](../crates/wicked-governance/README.md) distinguishes a rule an
agent can recall from a rule with an effect at a matching gate. Inspect
the rule, what selected it and the resulting decision. For repository
checks, look for the command, the runner and the recorded outcome.
For a release, use the [test inventory](whats-tested.md) to identify what
still needs to be exercised on the target build.

[Core overview](../README.md) · [Integration examples](embedding-core.md)
