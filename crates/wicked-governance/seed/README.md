# Ingest and check the governance examples

For a single rule store, follow the [three-rule example](../README.md#inspect-three-example-rules)
or [recall the local corpus](../STEERING.md#recall-and-score-a-corpus).
Both paths work from a Core checkout.

The full [seed driver](seed_wiki.py) also needs Estate binaries and source,
additional workspace documents and the Bus specification. It indexes code,
stages rule documents, writes stores and connects to a local Estate MCP
process. Use a fresh directory for every run. Its staging step removes any
existing staging directory under the supplied scratch path.

## Layout

| Path | What |
|---|---|
| `manifest.json` | THE SEED MANIFEST — doctrine source list with per-source `enforcement_class`, RuleSet grouping, upstream digests, lanes, and the P-4 assumption for `TARGET-ARCHITECTURE.md` |
| `corpus/*.md` | Frontmattered rule docs (seed projections of upstream doctrine that is not itself adapter-ingestable), each typed with a `steering_type:` (`architecture` for the plane/storage/engine/event/mcp docs, `development` for agent-behavior/cross-platform/universal-donts); estate's ADR-001..012 are staged verbatim beside them at run time (`adr/`), and so is the boot-seeded `governance/packs/stack-builtins` doc (POL-2101, `engineering-doctrine`), whose only copy is that pack |
| `testing/rules/testing-starter.json` | The testing starter (WT-C4): TST-1001..1003, advisory `plan.compose` rules on the `testing` page, ingested through the JSON lane (`wicked-core rules ingest crates/wicked-governance/seed/testing`). Not part of the doctrine corpus run below; see [STEERING.md § Testing rules](../STEERING.md#testing-rules--what-a-plan-must-carry-plancompose) |
| `seed_wiki.py` | The repeatable driver: stage → index → fanout → relink → drift → bulk knowledge → recall proof, scratch stores only |
| `gen_event_catalog.py` | AW-21 generated views: regenerates the event-catalog TABLES (`wicked-core/EVENTS.md` + the marker block in `wicked-bus/reqs/SPEC.md`) from the machine-readable producer seams; `--check` = staleness gate, `--drift [--json]` = declared-vs-emitted query |
| `event-catalog-annotations.json` | Curated trigger/payload prose merged into the generated catalog rows (keys must match scanned event types — unknown keys fail generation) |
| `evidence/` | Committed captures from the proof run against the INSTALLED released binaries (see below) |

## What "seeded" means (the AW-13 ACs)

1. **Doctrine recallable via BOTH tools, with citations** — `rules.recall` returns every seed
   rule with its `provenance.ref` (`<path>@<blob sha>#<RULE-ID>`), and
   `knowledge.recall {scope_prefix: "wiki:"}` returns scoped chunks each carrying a `source`
   URI. Check both through the MCP executable used for the run.
2. **RuleSets populated** — one native `NodeKind::RuleSet` node per doctrine domain
   (`plane-boundaries`, `storage-doctrine`, `mcp-surface`, `agent-behavior`, `event-grammar`,
   `cross-platform`, `engineering-doctrine`, plus `architecture-wiki` from estate ADR-011),
   membership as native `Contains` edges — what `RulesInventory` lists.
3. **The doc↔gate exemplar** — `corpus/engine-contract.md` rules carry `symbol_ref:` directives
   to the enforcing estate code; `rules relink` derives the `Governs` edges after
   `wicked-estate index` (report in `evidence/relink-report.json`).

## Running it

Use a full checkout, Python 3 and compatible `wicked-core`, `wicked-estate`
and `wicked-estate-mcp` executables. The historical example used Estate
0.15.1. Check the installed versions and available tools for your own run.
The driver checks that MCP exposes `rules.recall` and that
`knowledge.recall` accepts `scope_prefix`.

Set `ESTATE_BIN_DIR` to the directory containing both Estate binaries.
Set `ESTATE_SRC` to a Git checkout containing `docs/adr/`,
`docs/ENGINE-CONTRACT.md` and `docs/agent-behavior-rules.md`.
Set `WORKSPACE` to a root containing `scratch/TARGET-ARCHITECTURE.md`
and `CLAUDE.md`, and `BUS_SPEC` to the Bus specification file. Use only
inputs you can copy into the scratch knowledge store.

From the Core repository root, run the following in a POSIX shell.

```sh
cargo build --bin wicked-core
work=$(mktemp -d) || exit 1
printf 'Scratch run in %s\n' "$work"
python3 crates/wicked-governance/seed/seed_wiki.py \
  --core-bin target/debug/wicked-core \
  --estate-bin "${ESTATE_BIN_DIR:?Set the binary directory}/wicked-estate" \
  --mcp-bin "$ESTATE_BIN_DIR/wicked-estate-mcp" \
  --estate-src "${ESTATE_SRC:?Set the Estate checkout}" \
  --workspace "${WORKSPACE:?Set the workspace root}" \
  --bus-spec "${BUS_SPEC:?Set the specification path}" \
  --scratch "$work/scratch" \
  --evidence "$work/evidence"
```

Inspect the new evidence directory and the driver’s exit status. Look for
the fanout manifest, missing symbol references, drift, citations on recalled
rules and sources for knowledge. Keep this output separate from the
historical evidence checked in here. These scratch results apply to the
inputs and executable versions you used. For shared stores, read
[how to select and verify fanout targets](../STEERING.md#seed--fan-out).

## Assumptions this seed documents (rather than hides)

- **`TARGET-ARCHITECTURE.md` has no owned repo home yet (parked P-4).** It lives at the
  workspace root's `scratch/`, outside every git repo, so it cannot be adapter-ingested in
  place; `corpus/plane-boundaries.md` is its committed projection and `manifest.json` pins the
  upstream content digest the projection was derived from. When P-4 lands the doc in an owned
  home, frontmatter it there and retire the projection via a supersedes edge.
- **Workspace fan-out** (AW-6 replicate-to-every-repo): the scratch proof run passes ONE
  indexed repo graph (`wicked-estate`) as the discovery stand-in; production seeding
  enumerates every live repo graph as repeated `--discovery-db` flags.
- **ADR direct ingest**: estate's `docs/adr/*.md` already satisfy the frontmatter contract
  (AW-12), so they stage verbatim — only ADR-011 mints rules (POL-1101..POL-1104, RuleSet
  `architecture-wiki`); the rest are doc-only ingests whose text value arrives through the
  bulk-knowledge lane (`wiki:adr`).

## Value order (arch-R9)

TARGET-ARCHITECTURE (planes/contracts/boundaries) → root CLAUDE.md key decisions → estate
Universal Don'ts → agent-behavior R1–R7 → ENGINE-CONTRACT invariants (with `enforced_by`
Governs edges) → event grammar (grammar POL + domain whitelist; recall-valued, the bus enforces
at emit) → ADR-001..012 → bulk docs as knowledge. Rule-id blocks per source live in
`manifest.json` (`rule_id_blocks`).
