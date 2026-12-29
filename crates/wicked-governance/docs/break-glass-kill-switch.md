# Retire a bad rule and verify every copy

Use this procedure when a rule imported by `wicked-core rules fanout`
needs to stop applying. Retiring a rule preserves its history. It can
still appear in the audit record or in knowledge with a retirement marker.

Have an authorized person identify the exact rule, affected scope and
original manifest. Review each target before changing it. The local CLI
uses the invoking account’s file access. For a running Crew service,
governance writes require **admin** trust with sign-in required. Use
a personal token and [HTTPS or an SSH tunnel](https://github.com/mikeparcewski/wicked-crew/blob/main/docs/auth.md#give-a-teammate-access)
from another computer.

The [retirement command](../../../src/bin/wicked-core.rs#L3055) can write
a receipt while an API change is still pending. Keep the manifest, receipt
and subsequent service response together. Verify each store named in the
manifest before resuming affected work.

## Why one command must touch three stores

A rule imported through `wicked-core rules fanout` lives as **three copies** (deliberate,
post-FINDING-067 — enforcement and discovery read DIFFERENT stores in the same governed run):

| lane | store | consumer read path |
|---|---|---|
| enforcement | the gate hook's `--db` (`WICKED_GATE_DB`) | `recall_rules` → gate obligations/denials |
| discovery | every repo/project code graph the manifest row names | worker's estate MCP `rules.recall` |
| knowledge | the guidance store | `knowledge.recall` (cited rationale) |

Retiring only the copy in front of you leaves the others silently serving a withdrawn rule.
The fan-out **manifest** (keyed on the stable `PAT-`/`POL-` ids) is the map of where every copy
landed — so retirement is manifest-keyed too, and ONE op reaches every lane.

## Procedure

### 1. Confirm the manifest and targets

Use the manifest from the import that populated **these** stores. A seed
example or [past drill](../evidence/aw24-kill-switch-drill/transcript.md)
is useful for comparison only. Work in a separate directory and keep
sensitive store paths private. The examples use `fanout-manifest.json`
and a fresh `retire-receipt.json`. Check the target paths in the manifest
as well as the IDs.

```sh
python3 -c 'import json
m = json.load(open("fanout-manifest.json"))
print(sorted(m["rules"]), sorted(m["policies"]))'
```

### 2. Check current recall

On local stores, set `RULES_DB` to each enforcement and discovery path in
turn and inspect the response. Set `RULE_ID` to the exact identifier.

```sh
wicked-core rules recall --db "${RULES_DB:?Set the store path}" --json
```

On Crew use `GET /api/v1/governance/rules/preview`. If you cannot confirm
the rule or the target, reconcile the manifest before proceeding.

### 3. Pull the switch

```sh
wicked-core rules retire --id "${RULE_ID:?Set the rule ID}" --manifest fanout-manifest.json --out retire-receipt.json
```

- Multiple `--id` flags retire several rules in one op.
- A deny policy id (from the manifest's `policies` map) rides the same command; its only copy is
  the enforcement lane.
- **Deleted/superseded wiki doc** → retire its derived rules explicitly, never orphan them:
  `wicked-core rules drift --dir <docs> --db <store>` reports the orphans
  (`doc_missing`), then

  ```sh
  wicked-core rules retire --doc "${DOC_PATH:?Set the source path from the manifest}" --manifest fanout-manifest.json --out "${RECEIPT:?Set a new receipt path}"
  ```

  selects every rule the manifest derived from that doc (path component only — the `@sha` /
  `#anchor` parts of the recorded ref don't participate). Re-running drift afterwards shows the
  orphans cleared (drift's orphan scan skips retired rules — retirement IS the healed
  state).

What the one op does per id:

1. **enforcement** — cli store: retired here, then re-opened FRESH (read-only, the gate hook's
   own open) and verified gone from `recall_rules`. Daemon-held store: NEVER CLI-written
   (single-writer invariant) — the receipt records the pending action:
   `DELETE /api/v1/governance/rules/:id`. Replace `:id` with the selected ID.
   The [legacy policy endpoint](https://github.com/mikeparcewski/wicked-crew/blob/main/packages/crew/src/api/routes.ts#L11332)
   can return `410` and direct you to the rules endpoint. Verify via
   `GET /api/v1/governance/rules/preview`.
2. **discovery** — every graph db the manifest ROW names (a `scope: workspace` rule retires in
   every repo replica), each verified gone from recall the same way.
3. **knowledge** — the rationale chunk (`rule-rationale/<ID>`) is re-written with a
   `[RETIRED at unix:<ts> — non-normative; withdrawn by operator kill-switch]` prefix, original
   text preserved. Verified on a fresh open. Idempotent (no double markers).

Each graph-lane retire also **bumps the store's graph version**: the estate MCP version-caches
`rules.recall` responses inside the store itself, and without the bump a worker could keep
recalling the PRE-retire cached response indefinitely (the first drill rehearsal caught exactly
this). A failed bump fails the lane.

Each graph-store state change emits `wicked.estate.rule.retired` on the bus seam (AW-22) — the
propagation trail observers (studio, catalog regen) key on.

### 4. Read the receipt — the op is not done until it verifies

`retire-receipt.json` is the retirement twin of the fan-out manifest: one row per id per lane,
with `status` (`retired` / `already_retired` / `absent` / `pending` / `failed`) and `verified`.

- **exit 0, `pending: 0`, `all_cli_lanes_verified: true`** — fully propagated.
- **`pending > 0`** — a crew-api lane awaits your DELETE; the kill switch is NOT fully
  propagated until you complete it and check `rules/preview`.
- **exit 1 / any `failed` lane** — the rule may still be recallable somewhere a governed run
  reads. Fix the named lane and re-run (the op is idempotent); treat the estate as UNGOVERNED
  for this rule until the receipt verifies.
- **`absent`** — the manifest names a store the copy isn't in. Recall serves nothing (the end
  state you wanted holds), but audit the disagreement: the live copy may sit in a store this
  manifest does not know (wrong manifest? a later re-import?).

### 5. Confirm through the consumer read path

Repeat the read on each affected local store. The following check should
print `False` for the ID you selected. A read error needs investigation.

```sh
wicked-core rules recall --db "${RULES_DB:?Set the store path}" --json |
  python3 -c 'import json,sys
rules = json.load(sys.stdin)["rules"]
print(any(r["id"] == sys.argv[1] for r in rules))' "${RULE_ID:?Set the rule ID}"
```

Check the service’s preview and the worker’s `rules.recall` as well.
If `knowledge.recall` returns the rationale, look for the retirement
marker. Recheck the next governed run for an obsolete decision.

## Failure modes this design refuses

- **Unknown id** → the WHOLE op refuses before any store is touched (typo or wrong manifest —
  never a partial guess).
- **`--doc` matching nothing** → refuses ("I retired the deleted doc's rules" must never be
  claimable when zero rules were selected).
- **Daemon-held path in any cli lane** → refuses (single-writer invariant), naming the crew API
  route to use instead.
- **Mid-op lane fault** → does NOT bail (a mid-way bail leaves earlier lanes retired and later
  ones unknown — the exact silent partial state a kill switch exists to prevent); the fault is
  collected into the receipt, the exit code goes non-zero, and re-running is safe.
- **Node deleted instead of retired** → verification FAILS the lane ("retire-not-delete
  violated") — past decisions citing the id must stay explicable.

## Rehearsal policy

After changing retirement or fanout, review [the rehearsal script](../evidence/aw24-kill-switch-drill/drill.sh)
before using it. It starts an MCP process and writes scratch stores.
From the Core repository root, use a built CLI, Python 3 and a compatible
`wicked-estate-mcp` on `PATH`.

```sh
work=$(mktemp -d) || exit 1
DRILL_DIR="$work" WICKED_CORE_BIN="$PWD/target/debug/wicked-core" \
  bash crates/wicked-governance/evidence/aw24-kill-switch-drill/drill.sh
```

Review that rehearsal’s receipt and readbacks. The committed transcript
records a previous exercise.
