# Wicked governance

Use a small rule set to find out what guidance a worker can recall, which
actions a gate could block and which exceptions need attention. The
`wicked-core` binary exposes these operations from the repository root.

## Inspect three example rules

Use a full checkout and a Rust build environment. From the root, in a
POSIX shell, create a fresh directory and point each command at the same
local database. Keep existing services on their own stores.

```sh
cargo build --bin wicked-core
work=$(mktemp -d) || exit 1
rules_db="$work/rules.db"
target/debug/wicked-core rules ingest crates/wicked-governance/seed/testing --db "$rules_db"
target/debug/wicked-core rules list --db "$rules_db" --json
target/debug/wicked-core rules recall --db "$rules_db" --type testing
```

Find the [starter rules](seed/testing/rules/testing-starter.json) with IDs
`TST-1001` through `TST-1003`. Check the conditions that apply when Core
composes a plan. The starter rules lack a blocking effect. To see which
sample actions your rules actually catch, follow the [evaluation guide](TESTING.md#run-it--cli).

## Choose the right operation

| Goal | Read first |
|---|---|
| Write guidance or require a decision | [Steering and rule selection](STEERING.md) |
| Compare what the engine loads at startup with an explicit import | [Policy packs](../../governance/packs/README.md) |
| Integrate a consumer | [Four JSON schemas and their versions](schemas/README.md) |
| Reproduce the larger example across stores | [Seed driver and inputs](seed/README.md) |
| Withdraw a bad rule | [Identify the import manifest and verify each copy](docs/break-glass-kill-switch.md) |

Use [the read-only list](../../src/bin/wicked-core.rs#L2597) to inspect a
store. Ingest changes it. Fanout can change several stores and produce
pending requests for a Crew administrator. Keep the original manifest.
On a running Crew service use its authenticated governance API for changes.

[Core architecture](../../docs/architecture.md) · [Test scope](../../docs/whats-tested.md)
