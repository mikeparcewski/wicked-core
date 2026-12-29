# Governance policy packs

A pack groups rules for one area of work. Inspect the documents in a
pack to see when each rule applies. To try the review rules in isolation,
use a fresh local store from the Core repository root.

```sh
cargo build --bin wicked-core
work=$(mktemp -d) || exit 1
rules_db="$work/rules.db"
target/debug/wicked-core rules ingest governance/packs/review-loop --db "$rules_db"
target/debug/wicked-core rules recall --db "$rules_db" --json
```

Look for `RVWL-1001` through `RVWL-1004` and their source references.
Recall shows guidance available to a worker. Whether a gate can block a
step depends on the rule, its effect and the implementation. See
[Steering](../../crates/wicked-governance/STEERING.md) for selection and
[Evaluate](../../crates/wicked-governance/TESTING.md) for example actions.

Use a separate store for experiments. [Actor startup](../../src/actor.rs#L1205)
loads editor and MCP defaults and attempts to seed the
[shipped packs](../../src/steering_packs.rs#L333). Check the stored rules
before relying on them. For a shared service, use the authorized
administration path in Crew.

## Conventions

- **Git is the source of truth for a pack** (arch-R8): a pack changes only by doc PR — there is
  deliberately no `rules.write` MCP tool, and no agent-side promotion path. The graph copy is a
  rebuildable projection; `rules ingest` is idempotent and id-keyed, so re-ingest on merge is a
  non-event. (Steering's other authoring lane — governed UI/chat writes through wicked-crew's
  API — is first-class for daemon-held rules, but a PACK rule's home is its doc: provenance
  `path@sha#id` says so. See `crates/wicked-governance/STEERING.md`.)
- **One doc = one doctrine area**, frontmatter carries `id`, `title`, `status`,
  `enforcement_class` (policy | validator | guidance, arch-R4), `steering_type` (one of the
  seven steering types — architecture | development | security | testing | operations |
  compliance | design-ux; omitted defaults to `architecture`) and optional `applies_to`
  phase ids. Rule items live under a `## Rules` section: `` - `POL-NNNN` (severity): statement ``.
  Prose everywhere else is rationale — ignored by the rule parser, ingestable into the knowledge
  lane via garden mem-ingest.
- **Enforcement class is honest**: `policy` marks rules whose enforcement is deterministic —
  either a `wicked-governance` Policy trigger or a named engine gate. A pack rule NEVER claims an
  enforcement that no gate holds (the core#296 lesson: a prompt that says "(enforced)" and isn't
  is worse than silence). When the enforcing gate is engine-owned, the rule statement names the
  engine rule id (e.g. `engine:pre-build-scope`) so a denial's record and the doctrine doc
  cross-reference each other.

## Packs

| Pack | Steering type | Doctrine | Enforcing gate |
|---|---|---|---|
| [`editor-defaults/`](editor-defaults/editor-defaults.md) | `security` | What an artifact editor may change or access | Editor grants and defaults |
| [`mcp-defaults/`](mcp-defaults/mcp-defaults.md) | `security` | Default policy for MCP calls | MCP gate defaults |
| [`ops-watch/`](ops-watch/ops-watch.md) | `operations` | Shell actions that merit operator attention | Advisory |
| [`phase-scope/`](phase-scope/phase-scope.md) | `operations` | Pre-build phases write documentation only (phase-scope write-denies) | `engine:pre-build-scope` (`gate_hook::phase_scope_denial`, core#306) + completion-path `phase_scope_warning` backstop |
| [`mcp-server/`](mcp-server/mcp-server-language.md) | `architecture` · `operations` · `security` · `testing` · `compliance` | Defaults for MCP servers the `mcp-server` workflow builds (MCPS-1001..1007: TypeScript + fastmcp, OpenTelemetry, loglayer, authentication with one secret, input validation and egress pinning, contract tests, license and default egress) | none (`guidance`; the workflow's design and review phases recall it) |
| [`review-loop/`](review-loop/review-loop-stateful-verdicts.md) | `testing` · `development` · `operations` | How governed review loops converge (RVWL-1001..1004: stateful verdicts with prior verdicts and human rulings, foreground pasted evidence, rework bounded at two send-backs then a human adjudication, one slice per intent) | none (`guidance`; the planned gate for RVWL-1003 is `engine:review-adjudication`) |
| [`stack-builtins/`](stack-builtins/stack-builtins.md) | `development` | Use what the chosen stack already provides (POL-2101: the user and policies choose the framework; check its built-ins at the pinned version before writing code, record the check, justify any duplicate; reviewers flag every duplicate). Groups under `engineering-doctrine`; the AW-13 seed run stages this doc beside the corpus | none (`guidance`; build and review phases recall it) |

**A pack's scope decides which runs its rules are in force on** (core#1414). The engine's
shipped-pack table (`src/steering_packs.rs`) gives each boot-seeded pack one. `review-loop` and
`stack-builtins` fit every run. `mcp-server` fits a run launched from the `mcp-server` preset, or a
change in a codebase that builds an MCP server: a manifest at the worktree root or in a directory
above a changed file depends on an MCP server SDK (`@modelcontextprotocol/*`, `fastmcp`,
`mcp-framework`, Python `mcp`/`fastmcp`, Rust `rmcp`, Go `mcp-go` or the go-sdk), or an added
line imports one. When a pack does not fit, its rules are not in the run's rule set at all: never
judged, never skipped, and the rule check's note names them. A fact the engine cannot read (the
run's session, an unreadable manifest) removes nothing, and a pack rule the operator edited is
judged from its stored meaning wherever it is.

`mcp-server`, `review-loop` and `stack-builtins` are **boot-seeded**: the daemon embeds their docs
(`src/steering_packs.rs`) and writes their rules into the store at start, insert-only, so
`rules.recall` finds them without a `rules ingest` and a retired rule stays retired. A newer doc
reaches an existing store through `rules ingest governance/packs/<pack>`. `phase-scope` is
enforcing and stays an explicit ingest; `mcp-defaults` and `editor-defaults` are seeded by their
gates.
