//! Node / TypeScript bindings (napi-rs) for **wicked-core** — drive the in-process composition /
//! orchestration runtime from JS/TS.
//!
//! ```js
//! const { Core } = require('wicked-core-ts')     // (or `./index.js` in-tree) — the napi loader
//! const core = Core.spawnStub('/tmp/core.db')   // stub engine: deterministic, no real LLM CLI
//! const sub = core.subscribe((err, json) => console.log(JSON.parse(json)))  // live CoreEvent stream
//! // ... later: sub.close()                      // stop delivery + tear the pump/callback down
//! const runId = await core.launchRun({
//!   problem: 'Do step one. Do step two',
//!   sessionId: 'demo',
//!   clisJson: JSON.stringify([{ key: 'a', display_name: 'A', binary: 'a', headless_invocation: 'a {PROMPT}' }]),
//!   humanConfirm: 'before:1',                    // pause before unit 1
//! })
//! // ... on an `awaitingHuman` event:
//! await core.confirmGate(runId, true)            // Approve → run advances to completion
//! ```
//!
//! ## Async shape
//! `wicked_core::Core` is a **sync-blocking** handle: each method sends a `Command` to the store
//! actor and blocks on a oneshot reply (`std::sync::mpsc`, NOT tokio). `Core` is `Send + Sync` and
//! cheap to `Clone`, so every binding method clones the handle into a napi [`AsyncTask`] whose
//! `compute()` runs on a libuv worker thread — the Node event loop is never blocked on the actor
//! round-trip. The live event stream ([`Core::subscribe`]) moves the `Receiver<CoreEvent>` into a
//! dedicated pump thread that forwards each event (as a JSON string) through a
//! [`ThreadsafeFunction`], preserving emission order.
//!
//! Build: `npm run build` (`napi build --platform --release`) from this directory emits the
//! platform-suffixed addon (`wicked-core-ts.<triple>.node`) plus the generated loader `index.js` and
//! `index.d.ts`. A plain `cargo build -p wicked-core-ts` still links the cdylib too — the
//! `.cargo/config.toml` here injects the macOS `dynamic_lookup` linker flags — for a napi-CLI-free
//! dev/IDE loop.

// (core#957) A diagnostic line never kills the thread that writes it. std's `eprintln!` PANICS when
// the write fails, and a Node host hands this addon a stderr that is a non-blocking pipe: when the
// reader lags, a write fails with EAGAIN. The panic message is lost the same way, so the thread
// died with no trace — a worker took its unit's result with it (the run hung in `executing`) and the
// actor took the engine ("core actor stopped"). This crate-wide shadow of `eprintln!` (textual
// scope: every module declared below) writes the same line and drops it when stderr refuses it.
// Unit tests keep std's macro, whose output the test harness captures.
#[cfg(not(test))]
macro_rules! eprintln {
    ($($arg:tt)*) => {{
        use ::std::io::Write as _;
        let _ = ::std::writeln!(::std::io::stderr(), $($arg)*);
    }};
}

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use napi::bindgen_prelude::{AsyncTask, Buffer};
use napi::threadsafe_function::{
    ErrorStrategy, ThreadSafeCallContext, ThreadsafeFunction, ThreadsafeFunctionCallMode,
};
use napi::{Env, JsFunction, JsUnknown, Task, ValueType};
use napi_derive::napi;

/// Bound on the live-event [`ThreadsafeFunction`] queue (NIT: backpressure). In napi `0` means an
/// UNLIMITED queue; a positive bound caps buffered events if a subscriber's JS callback stalls
/// (excess events are dropped by the NonBlocking `.call()` rather than growing memory unbounded).
/// Sized well above any single run's event count so a normal stream is never truncated.
const EVENT_QUEUE_BOUND: usize = 1024;

use wicked_core::{
    AmendScope, CampaignDef, CampaignStatus, CoreEvent, EntityMode, HumanConfirm, HumanDecision,
    LaunchSpec, RepoSpec, SessionStatus, StubStepRunner,
};
use wicked_council::types::{Confidence, CouncilTask, Dispatcher, Vote};
use wicked_council::AgenticCli;

// ── helpers ──────────────────────────────────────────────────────────────────

/// Map any displayable error onto a napi error (mirrors wicked-memory-ts's `err`).
fn err<E: std::fmt::Display>(e: E) -> napi::Error {
    napi::Error::from_reason(e.to_string())
}

// Option<String> also accepts null, which could turn a malformed project write
// into an installation-wide change. Only omission selects the wider scope.
fn review_minimum_project(id: JsUnknown) -> napi::Result<Option<String>> {
    match id.get_type()? {
        ValueType::Undefined => Ok(None),
        ValueType::String => Ok(Some(id.coerce_to_string()?.into_utf8()?.into_owned()?)),
        _ => Err(err("projectId must be a string or omitted")),
    }
}

// N-API's direct u32 conversion can truncate or wrap a stale sequence.
fn review_policy_sequence(value: f64) -> napi::Result<u32> {
    if !(0.0..=f64::from(u32::MAX)).contains(&value) || value.fract() != 0.0 {
        return Err(err("expectedSequence must be an unsigned 32-bit integer"));
    }
    Ok(value as u32)
}

/// Wall-clock now in unix seconds (for repo registration timestamps).
fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The snake_case wire token for a [`SessionStatus`] (matches its serde representation).
fn status_token(s: SessionStatus) -> String {
    match s {
        SessionStatus::Planning => "planning",
        SessionStatus::Distributing => "distributing",
        SessionStatus::Executing => "executing",
        SessionStatus::AwaitingHuman => "awaiting_human",
        SessionStatus::Completed => "completed",
        SessionStatus::Cancelled => "cancelled",
        SessionStatus::Failed => "failed",
    }
    .to_string()
}

/// The snake_case wire token for a [`CampaignStatus`] (matches its serde representation — the
/// test below pins the two together, same discipline as [`status_token`]).
fn campaign_status_token(s: CampaignStatus) -> String {
    match s {
        CampaignStatus::Running => "running",
        CampaignStatus::Paused => "paused",
        CampaignStatus::Completed => "completed",
        CampaignStatus::PartiallyCompleted => "partially_completed",
        CampaignStatus::Failed => "failed",
        CampaignStatus::Cancelled => "cancelled",
    }
    .to_string()
}

// Human-confirm parsing lives in wicked_core::HumanConfirm::parse — the ONE parser every entry point
// shares, so the napi layer cannot disagree with the bus/CLI/HTTP paths (FINDING-019).

/// Serialize one [`CoreEvent`] to its tagged JSON object for the JS callback.
///
/// The mapping itself lives in core ([`CoreEvent::to_json`]) so the `/ws` stream and core's durable
/// event log speak ONE vocabulary (FINDING-014) — when it lived here, core could not name its own
/// events and the daemon invented substitutes. Kept as a named wrapper because the tests below pin
/// the shape through this seam.
fn event_to_json(ev: &CoreEvent) -> serde_json::Value {
    ev.to_json()
}

/// Compute the AW-23 population/connection scoreboard over the store at `db_path` — the SAME JSON
/// document `wicked-core rules scoreboard --json` emits (the pretty-printed
/// [`wicked_governance::Scoreboard`] serde form), so a crew/studio consumer and a CLI operator
/// read ONE report shape. Opens a fresh READ-ONLY connection (`open_store_ro`), the same
/// discipline as the other governance reads — safe beside the single-writer actor.
///
/// A free function (not a `Core` method body) so the test below can drive the binding's exact
/// code path against a temp store without constructing a napi `Core`.
fn scoreboard_json(
    db_path: &str,
    docs_dir: Option<&str>,
    ambiguity_cap: usize,
) -> napi::Result<String> {
    let store = wicked_apps_core::open_store_ro(Some(db_path)).map_err(err)?;
    let report =
        wicked_governance::scoreboard(&store, docs_dir.map(std::path::Path::new), ambiguity_cap)
            .map_err(err)?;
    serde_json::to_string_pretty(&report).map_err(err)
}

/// The steering-type vocabulary the STEERING program pins on `ConformanceRule.steering_type`
/// (enum-as-string; a rule authored before the field existed reads as `"architecture"` — the
/// unified model's serde default). Kept in lockstep with wicked-governance's steering-rule
/// model; collapse into a re-export once the model exposes the canonical list.
const STEERING_TYPES: [&str; 7] = [
    "architecture",
    "development",
    "security",
    "testing",
    "operations",
    "compliance",
    "design-ux",
];

/// List conformance rules as a JSON array, with the two facets crew's Steering management
/// surface reads:
///
/// - `steering_type` — exact match on the rule's `steering_type`; a rule whose serialized form
///   lacks the field (authored before the unified steering model) counts as `"architecture"`,
///   mirroring the model's serde default. An unknown value FAILS CLOSED (a typo silently
///   returning `[]` would read as "no rules of that type").
/// - `include_retired` — `recall_rules` is the enforcement funnel and rightly hides withdrawn
///   rows; a MANAGEMENT listing must be able to show them (retire-not-delete: a retired rule
///   still explains the past decisions that cite it). `false` reproduces the exact pre-0.7.5
///   behavior.
///
/// The rows are the full serialized `ConformanceRule` — whatever fields the model carries
/// (steering_type / applies_to / excludes / weight / effect / …) ride through un-projected, so
/// this binding never strips a field the unified model adds. NOTE the model elides
/// default-valued steering fields on the wire (`skip_serializing_if`): an absent
/// `steering_type` reads as `"architecture"`, an absent `weight` as `1.0`. Ordering is the
/// unified steering order: severity-first (critical→info), then weight DESC within a band,
/// then id — on a pre-steering store every weight is the 1.0 default, so this degrades to the
/// exact severity→id order `recall_rules` ships today.
///
/// A free function (not a `Core` method body) so the tests below drive the binding's exact code
/// path against a temp store — the same seam discipline as [`scoreboard_json`].
fn list_conformance_rules_json(
    db_path: &str,
    steering_type: Option<&str>,
    include_retired: bool,
) -> napi::Result<String> {
    use wicked_apps_core::{open_store_ro, synthetic_symbol, FromNode, GraphRead, NodeKind};
    use wicked_estate_core::SymbolQuery;
    use wicked_governance::{ConformanceRule, CONFORMANCE_RULE};

    if let Some(ty) = steering_type {
        if !STEERING_TYPES.contains(&ty) {
            return Err(err(format!(
                "unknown steering type {ty:?} — expected one of {STEERING_TYPES:?}"
            )));
        }
    }

    let store = open_store_ro(Some(db_path)).map_err(err)?;
    // Mirrors `recall_rules`' identification walk (native Rule nodes, own synthetic-symbol
    // round-trip skips foreign Rule nodes) WITHOUT its unconditional retired skip — see the
    // `include_retired` contract above. Collapse onto the unified store read once the
    // steering-rule model's `RuleQuery` carries these facets natively.
    let sym_query = SymbolQuery {
        kinds: vec![NodeKind::Rule],
        ..Default::default()
    };
    let mut rules: Vec<ConformanceRule> = Vec::new();
    for node in store.find_symbols(&sym_query).map_err(err)? {
        if node.symbol != synthetic_symbol(CONFORMANCE_RULE, &node.name) {
            continue; // foreign Rule node (e.g. estate's rules engine) — not ours
        }
        let rule = ConformanceRule::from_node(&node).map_err(err)?;
        if rule.retired && !include_retired {
            continue;
        }
        rules.push(rule);
    }
    // The steering facets read the SERIALIZED form (`steering_type`/`weight` matched as JSON
    // fields, absent ⇒ the model's defaults: "architecture" / 1.0) so this compiles — and stays
    // correct — on both sides of the unified-model landing, where those fields are elided at
    // their defaults anyway.
    let mut out: Vec<(u8, f64, String, serde_json::Value)> = Vec::with_capacity(rules.len());
    for rule in &rules {
        let v = serde_json::to_value(rule).map_err(err)?;
        if let Some(ty) = steering_type {
            let rule_ty = v
                .get("steering_type")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("architecture");
            if rule_ty != ty {
                continue;
            }
        }
        let weight = v
            .get("weight")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(1.0);
        out.push((rule.severity.rank(), weight, rule.id.clone(), v));
    }
    // Unified steering order: severity (critical→info), weight DESC (INV-S2 pins weights finite,
    // so the partial_cmp fallback is unreachable), then id. All-default weights ⇒ the exact
    // severity→id order recall_rules ships.
    out.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| a.2.cmp(&b.2))
    });
    let rows: Vec<serde_json::Value> = out.into_iter().map(|(_, _, _, v)| v).collect();
    serde_json::to_string(&rows).map_err(err)
}

/// List the doctrine RuleSet parents (AW-13 grouping — one `NodeKind::RuleSet` node per doctrine
/// domain, `Contains` membership edges to its rules) as a JSON array of
/// `{ domain, rule_ids, rule_count }` rows, domain-sorted. The array LENGTH is the
/// `ruleset_count` crew's wiki meta reports (`countRuleSets` — `null`-on-missing-binding was its
/// pre-0.7.5 answer); the rows carry membership so the Steering surface can render grouping
/// without a second round-trip. Membership follows the store's `Contains` edges verbatim —
/// retire-not-delete means a retired rule stays listed in its RuleSet (the grouping is doc
/// structure, not enforcement); a membership edge whose target node is gone is skipped.
///
/// Free-function seam for the same reason as [`list_conformance_rules_json`].
fn list_rule_sets_json(db_path: &str) -> napi::Result<String> {
    use wicked_apps_core::{open_store_ro, EdgeKind, GraphRead, NodeKind};
    use wicked_estate_core::{Direction, SymbolQuery};

    let store = open_store_ro(Some(db_path)).map_err(err)?;
    let sym_query = SymbolQuery {
        kinds: vec![NodeKind::RuleSet],
        ..Default::default()
    };
    let mut sets = store.find_symbols(&sym_query).map_err(err)?;
    sets.sort_by(|a, b| a.name.cmp(&b.name));

    let mut rows: Vec<serde_json::Value> = Vec::with_capacity(sets.len());
    for set in &sets {
        let mut rule_ids: Vec<String> = Vec::new();
        for edge in store
            .neighbors(&set.symbol, Direction::Dependencies)
            .map_err(err)?
        {
            if edge.kind != EdgeKind::Contains {
                continue;
            }
            // The member's rule id is the target NODE's name (`to_node` round-trip) — resolved
            // through the store rather than parsed out of the symbol string.
            if let Some(member) = store.get_node(&edge.target).map_err(err)? {
                rule_ids.push(member.name);
            }
        }
        rule_ids.sort_unstable();
        rows.push(serde_json::json!({
            "domain": set.name,
            "rule_ids": rule_ids,
            "rule_count": rule_ids.len(),
        }));
    }
    serde_json::to_string(&rows).map_err(err)
}

/// Per-entry outcome of a steering import batch — the row shape crew's
/// `SteeringImportResult` wire type reads (`index` into the submitted batch, the doc entry's
/// `name` when one was given, `status`, the minted rule `ids` on `imported`, the reason on
/// `rejected`). `None` fields are elided so the wire spells absence as an absent key.
#[derive(serde::Serialize)]
struct SteeringEntryResult {
    index: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// Materialize one doc entry's inline markdown through the REAL ingest read path — the
/// [`wicked_governance::MarkdownAdapter`] over a throwaway temp dir — so a steering import and
/// `rules ingest --dir` share one parse convention (frontmatter grammar, `## Rules` item shape,
/// provenance `path@sha#id` refs, git-blob sha). Returns the adapter's raw JSON bundle
/// (`{ doc, rules }`); rule materialization stays in [`wicked_governance::normalize_bundle`].
///
/// Content that does not open with a `---` frontmatter fence is a HARD error here: the adapter
/// (rightly) skips fence-less files when sweeping a directory, but an import entry names its doc
/// explicitly — silently minting zero rules would read as success.
fn fetch_doc_bundle(name: Option<&str>, content: &str) -> anyhow::Result<serde_json::Value> {
    use wicked_governance::SourceAdapter;
    // Process-unique + call-unique dir: imports run concurrently on libuv worker threads.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "wicked-core-ts-steering-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir)
        .map_err(|e| anyhow::anyhow!("steering import: cannot create temp dir {dir:?}: {e}"))?;
    let file = dir.join(doc_file_name(name));
    let fetched = std::fs::write(&file, content)
        .map_err(|e| anyhow::anyhow!("steering import: cannot write doc to {file:?}: {e}"))
        .and_then(|()| wicked_governance::MarkdownAdapter::new(&dir).fetch());
    let _ = std::fs::remove_dir_all(&dir); // best-effort cleanup either way
    let mut docs = fetched?;
    if docs.is_empty() {
        anyhow::bail!(
            "not a frontmattered rule doc — the content must open with a `---` frontmatter fence"
        );
    }
    Ok(docs.remove(0))
}

/// The temp-dir filename a doc entry lands under — it becomes the `path` half of every minted
/// rule's provenance ref (`<path>@<blob sha>#<id>`), so the caller's `name` is preserved where
/// it is a safe plain filename. Sanitized (no separators, no leading dot — the adapter skips
/// dot-entries) and forced to `.md` (the adapter only reads `*.md`).
fn doc_file_name(name: Option<&str>) -> String {
    let base = name.unwrap_or("entry").trim();
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let mut cleaned = cleaned.trim_start_matches('.').to_string();
    if cleaned.is_empty() {
        cleaned = "entry".into();
    }
    if !cleaned.to_ascii_lowercase().ends_with(".md") {
        cleaned.push_str(".md");
    }
    cleaned
}

/// Import ONE batch entry; `Ok` carries the minted rule ids, `Err` the rejection reason. All
/// writes go through the single-writer actor (`Core::upsert_conformance_rule` — validate +
/// `register_rule`); this function NEVER opens the store itself.
///
/// `minted` is the batch-scoped id ledger: a rule id an EARLIER entry already minted rejects
/// this entry (INV-C3 translated to per-entry form — within one batch the later write would
/// silently overwrite the earlier at `conformance_rule/<id>`, the exact hazard ingest's
/// cross-document check exists to catch). Re-importing an id that already exists ON THE STORE
/// stays a legitimate idempotent upsert.
fn import_steering_entry(
    core: &wicked_core::Core,
    entry: &serde_json::Value,
    default_type: Option<&str>,
    minted: &mut std::collections::HashSet<String>,
) -> anyhow::Result<Vec<String>> {
    let kind = entry
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("entry has no `kind` (expected \"doc\" or \"rule\")"))?;
    match kind {
        // Doc lane: MarkdownAdapter parse → default steering_type where the doc omitted one →
        // the SAME normalize/validate path `rules ingest --dir` runs → actor upsert per rule.
        "doc" => {
            let content = entry
                .get("content")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| anyhow::anyhow!("doc entry has no string `content`"))?;
            let name = entry.get("name").and_then(serde_json::Value::as_str);
            let mut doc = fetch_doc_bundle(name, content)?;
            if let Some(ty) = default_type {
                // Doc-level `steering_type:` frontmatter already rode onto each raw rule; only
                // rules the doc left untyped take the batch default.
                if let Some(rules) = doc
                    .get_mut("rules")
                    .and_then(serde_json::Value::as_array_mut)
                {
                    for rule in rules.iter_mut() {
                        if let Some(obj) = rule.as_object_mut() {
                            obj.entry("steering_type")
                                .or_insert_with(|| serde_json::Value::String(ty.to_string()));
                        }
                    }
                }
            }
            let rules = wicked_governance::normalize_bundle(&doc, "markdown")?;
            // Whole-entry checks BEFORE the first write, so a rejected entry mints nothing.
            for rule in &rules {
                if minted.contains(&rule.id) {
                    anyhow::bail!(
                        "rule id {:?} was already minted by an earlier entry in this batch \
                         (INV-C3: the later write would silently overwrite it)",
                        rule.id
                    );
                }
            }
            let mut ids = Vec::with_capacity(rules.len());
            for rule in &rules {
                let json = serde_json::to_string(rule)
                    .map_err(|e| anyhow::anyhow!("serializing rule {:?}: {e}", rule.id))?;
                core.upsert_conformance_rule(json)?;
                minted.insert(rule.id.clone());
                ids.push(rule.id.clone());
            }
            Ok(ids)
        }
        // Rule lane: the ready-rule JSON passes to the actor UN-PROJECTED (the model's own serde
        // is the wire contract — same doctrine as `upsertConformanceRule`), with only the batch
        // default `steering_type` spliced in when the entry omits the key.
        "rule" => {
            let mut raw = entry
                .get("rule")
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("rule entry has no `rule` object"))?;
            let obj = raw
                .as_object_mut()
                .ok_or_else(|| anyhow::anyhow!("rule entry's `rule` is not a JSON object"))?;
            if let Some(ty) = default_type {
                obj.entry("steering_type")
                    .or_insert_with(|| serde_json::Value::String(ty.to_string()));
            }
            let id = obj
                .get("id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| anyhow::anyhow!("rule entry's `rule` has no string `id`"))?;
            if minted.contains(&id) {
                anyhow::bail!(
                    "rule id {id:?} was already minted by an earlier entry in this batch \
                     (INV-C3: the later write would silently overwrite it)"
                );
            }
            let json = serde_json::to_string(&raw)
                .map_err(|e| anyhow::anyhow!("serializing rule {id:?}: {e}"))?;
            core.upsert_conformance_rule(json)?;
            minted.insert(id.clone());
            Ok(vec![id])
        }
        other => anyhow::bail!("unknown entry kind {other:?} (expected \"doc\" or \"rule\")"),
    }
}

/// Run one STEERING import batch — the exact code path the `steeringImport` binding runs on the
/// libuv worker thread. `batch_json` is `{ default_type: string | null, entries: [...] }` where
/// each entry is `{ kind: "doc", name?, content }` or `{ kind: "rule", rule }`; the reply is a
/// JSON array of per-entry results (same order as the batch). Fail-closed PER ENTRY: a bad entry
/// rejects alone, carrying its reason; the rest still land. Only a malformed BATCH (the envelope
/// itself) rejects the whole call — crew maps that to 400, per-entry failures ride the 200.
///
/// A free function (not a `Core` method body) so the test below drives the binding's exact code
/// path against a temp store — the same seam discipline as [`scoreboard_json`].
fn steering_import_json(core: &wicked_core::Core, batch_json: &str) -> napi::Result<String> {
    #[derive(serde::Deserialize)]
    struct Batch {
        #[serde(default)]
        default_type: Option<String>,
        entries: Vec<serde_json::Value>,
    }
    let batch: Batch = serde_json::from_str(batch_json)
        .map_err(|e| err(format!("invalid steering import batch JSON: {e}")))?;
    let default_type = batch.default_type.as_deref();

    let mut minted: std::collections::HashSet<String> = Default::default();
    let mut results: Vec<SteeringEntryResult> = Vec::with_capacity(batch.entries.len());
    for (index, entry) in batch.entries.iter().enumerate() {
        let name = entry
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        match import_steering_entry(core, entry, default_type, &mut minted) {
            Ok(ids) => results.push(SteeringEntryResult {
                index,
                name,
                status: "imported",
                ids: Some(ids),
                error: None,
            }),
            Err(e) => results.push(SteeringEntryResult {
                index,
                name,
                status: "rejected",
                ids: None,
                error: Some(e.to_string()),
            }),
        }
    }
    serde_json::to_string(&results).map_err(err)
}

// ── the AsyncTask that runs one blocking Core call off the Node loop ──────────

/// A single blocking Core call, run on a libuv worker thread. Holds a boxed closure so one Task type
/// serves every method; every result is marshalled as a `String` (a plain value, a status token, or
/// a JSON document the caller parses).
pub struct CoreTask {
    work: Option<Box<dyn FnOnce() -> napi::Result<String> + Send>>,
}

impl Task for CoreTask {
    type Output = String;
    type JsValue = String;

    fn compute(&mut self) -> napi::Result<String> {
        let work = self
            .work
            .take()
            .ok_or_else(|| err("wicked-core-ts: task polled twice"))?;
        work()
    }

    fn resolve(&mut self, _env: Env, output: String) -> napi::Result<String> {
        Ok(output)
    }
}

/// The ask close binding returns a JS boolean rather than a JSON string.
pub struct CloseAskTask {
    core: wicked_core::Core,
    id: String,
    reason: String,
}
impl Task for CloseAskTask {
    type Output = bool;
    type JsValue = bool;
    fn compute(&mut self) -> napi::Result<bool> {
        Ok(self.core.close_ask(&self.id, &self.reason))
    }
    fn resolve(&mut self, _env: Env, output: bool) -> napi::Result<bool> {
        Ok(output)
    }
}

/// `Core.shutdown()`'s wait off the JS thread → a JS `Promise<boolean>` (core#2101).
pub struct ShutdownTask {
    core: wicked_core::Core,
    deadline: std::time::Instant,
}
impl Task for ShutdownTask {
    type Output = bool;
    type JsValue = bool;
    fn compute(&mut self) -> napi::Result<bool> {
        let left = self
            .deadline
            .saturating_duration_since(std::time::Instant::now());
        Ok(self.core.shutdown(left))
    }
    fn resolve(&mut self, _env: Env, output: bool) -> napi::Result<bool> {
        Ok(output)
    }
}

/// `Core.busRead()`'s JSON `{ next, rows }`.
fn bus_read_json(
    core: &wicked_core::Core,
    after_id: i64,
    limit: u32,
    type_prefix: Option<&str>,
    include_expired: bool,
) -> napi::Result<String> {
    let page = core
        .bus_read(after_id, limit as usize, type_prefix, include_expired)
        .map_err(err)?;
    serde_json::to_string(&page).map_err(err)
}

/// `Core.busEmit` off the JS thread → a JS `Promise<number>` (the event id).
pub struct BusEmitTask {
    core: wicked_core::Core,
    event_json: String,
}

impl Task for BusEmitTask {
    type Output = i64;
    type JsValue = i64;

    fn compute(&mut self) -> napi::Result<i64> {
        self.core.bus_emit(&self.event_json).map_err(err)
    }

    fn resolve(&mut self, _env: Env, output: i64) -> napi::Result<i64> {
        Ok(output)
    }
}

/// Wrap a blocking closure in an [`AsyncTask`] → a JS `Promise<string>`.
/// `Core.catalog()`'s JSON.
fn catalog_json() -> napi::Result<String> {
    serde_json::to_string(&wicked_core::catalog_entries()).map_err(err)
}

/// `Core.previewPlan()`'s JSON.
fn preview_plan_json(
    core: &wicked_core::Core,
    plan_json: &str,
    project_id: Option<&str>,
    human_confirm: Option<&str>,
    repo_ref: Option<&str>,
    deliver_step_json: Option<&str>,
) -> napi::Result<String> {
    let plan = parse_plan(plan_json)?;
    let hc = HumanConfirm::parse(human_confirm).map_err(err)?;
    let deliver_step = deliver_step_json.map(parse_deliver_step).transpose()?;
    let preview = core
        .preview_plan(plan, project_id, repo_ref, deliver_step, hc)
        .map_err(|e| err(format!("{e:#}")))?;
    serde_json::to_string(&preview).map_err(err)
}

/// Parse `deliverStepJson` (a launch's deliver step, or a preview's).
fn parse_deliver_step(json: &str) -> napi::Result<wicked_core::PlanStep> {
    serde_json::from_str(json)
        .map_err(|e| err(format!("deliverStepJson is not a valid plan step: {e}")))
}

/// `Core.proposePlan()`'s JSON.
fn propose_plan_json(
    core: &wicked_core::Core,
    run_id: &str,
    plan_json: &str,
    request_id: &str,
) -> napi::Result<String> {
    let plan = parse_plan(plan_json)?;
    let proposal = core.propose_plan(run_id, plan, request_id).map_err(err)?;
    serde_json::to_string(&proposal).map_err(err)
}

/// `Core.listPresets()`'s answer: the project-resolved presets as a JSON array.
fn list_presets_json(core: &wicked_core::Core, project_id: Option<&str>) -> napi::Result<String> {
    let presets = core.list_presets(project_id).map_err(err)?;
    serde_json::to_string(&presets).map_err(err)
}

fn qe_reviewers_admitted_json(seats_json: &str) -> napi::Result<String> {
    #[derive(serde::Deserialize)]
    struct Seat {
        key: String,
        invocation: Option<String>,
    }
    let seats: Vec<Seat> = serde_json::from_str(seats_json).map_err(|e| {
        err(format!(
            "seatsJson is not a valid QE reviewer seat array: {e}"
        ))
    })?;
    let seats: Vec<_> = seats.into_iter().map(|s| (s.key, s.invocation)).collect();
    // The batch runs on a libuv worker thread and the routing snapshot logs with `eprintln!`, which
    // panics when stderr cannot be written (a full non-blocking pipe). A panic must not cross napi's
    // C boundary and abort the daemon: it becomes the promise's rejection (codex on #956).
    let admitted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wicked_core::qe_reviewers_admitted(&seats)
    }))
    .map_err(|_| err("QE reviewer admission panicked while reading the skills root".to_string()))?;
    let results: Vec<_> = seats
        .iter()
        .zip(admitted)
        .map(|((key, _), admitted)| serde_json::json!({ "key": key, "admitted": admitted }))
        .collect();
    serde_json::to_string(&results).map_err(err)
}

fn task<F>(f: F) -> AsyncTask<CoreTask>
where
    F: FnOnce() -> napi::Result<String> + Send + 'static,
{
    AsyncTask::new(CoreTask {
        work: Some(Box::new(f)),
    })
}

// ── the stub engine for deterministic, no-real-LLM runs ───────────────────────

/// A deterministic council dispatcher: every seat votes for the first roster option, so the council
/// reaches a clean consensus without spawning any subprocess. Pairs with [`StubStepRunner`] (which
/// returns fixed text) to drive a full run offline — the engine seams tests inject.
struct StubDispatcher;

impl Dispatcher for StubDispatcher {
    fn dispatch(&self, cli: &AgenticCli, task: &CouncilTask) -> Option<Vote> {
        Some(Vote {
            cli: cli.key.clone(),
            recommendation: task
                .options
                .first()
                .cloned()
                .unwrap_or_else(|| cli.key.clone()),
            top_risk: "none".into(),
            change_my_mind: "no".into(),
            disqualifier: None,
            confidence: Confidence::default(),
            provenance: "wicked-core-ts stub".into(),
        })
    }
}

// ── the launch spec, as a JS object ───────────────────────────────────────────

/// WHERE this run's project keeps its co-located code graph, and what this run's repo is called
/// inside it. Set on [`LaunchOptions::project_graph`] by a launcher that owns a project graph.
///
/// The two fields are one fact and travel together: a path with no label cannot be checked against
/// the repo the run targets, and a label with no path names nothing. Sending them as separate
/// optional fields would make "half-specified" expressible, and the half that goes missing is the
/// one that turns the verification off.
#[napi(object)]
pub struct ProjectGraphOptions {
    /// ABSOLUTE path to the project's code graph (crew: `~/.wicked-crew/project-graphs/<id>/code-graph.db`).
    pub db_path: String,
    /// The wicked-estate label this run's repo is indexed under in that graph. REQUIRED whenever
    /// `repoRef` is set — the engine uses it to confirm the graph actually describes the code the
    /// worker will edit, and refuses the binding (falling back to the per-repo graph) when it
    /// cannot. Omit only for a repo-less run.
    pub repo_label: Option<String>,
}

/// (core#2173) A repository's remote and its canonical key, given to [`Core::register_repo`]
/// together: the key names the repo's code graph in team mode, so the two are one fact.
#[napi(object)]
pub struct RepoRemote {
    /// The remote (crew: the clone URL, or the checkout's `origin`). Any credential in it is
    /// removed before it is stored.
    pub git_url: String,
    /// The remote's canonical key (crew: `estateRepoKey(gitUrl)`): non-blank, no control
    /// character, at most 512 bytes; stored as given.
    pub repo_key: String,
}

/// (core#2173) `registerRepo`'s `remote`, read field by field. napi's own conversion error quotes
/// the value it could not convert, so a `gitUrl` given as a `URL` object or a boxed string would
/// carry its credential into the error; this one names the expected shape only.
fn repo_remote(remote: JsUnknown) -> napi::Result<RepoRemote> {
    let shape = || napi::Error::from_reason("remote must be { gitUrl: string, repoKey: string }");
    if remote.get_type()? != ValueType::Object {
        return Err(shape());
    }
    let remote = remote.coerce_to_object()?;
    let field = |name: &str| -> napi::Result<String> {
        let value: JsUnknown = remote.get_named_property_unchecked(name)?;
        if value.get_type()? != ValueType::String {
            return Err(shape());
        }
        value.coerce_to_string()?.into_utf8()?.into_owned()
    };
    Ok(RepoRemote {
        git_url: field("gitUrl")?,
        repo_key: field("repoKey")?,
    })
}

/// Options for [`Core::launch_run`]. `clisJson` is a JSON array of `AgenticCli` seats (the council
/// roster); `Core.registryRoster()` returns the production roster ready to pass here.
#[napi(object)]
pub struct LaunchOptions {
    /// The free-text problem to decompose into ordered work units.
    pub problem: String,
    /// A stable session/run id (empty → the caller must supply one; Core requires an explicit id here).
    pub session_id: String,
    /// JSON array of `AgenticCli` seats — the council roster for this run.
    pub clis_json: String,
    /// `shared` (default) | `isolated` — the collection-scope mode.
    pub entity_mode: Option<String>,
    /// Human-confirm gate policy: `none` (default) | `all` | `before:<ord>`.
    pub human_confirm: Option<String>,
    /// EXPLICIT opt-out of the engine's deliver gate (F-E2E-030). The run's `deliver` Tool unit
    /// (the crew-composed phase that pushes the run branch and opens the PR) pauses for a human
    /// before it runs — whatever `humanConfirm` says — unless this is `true`. Omit (or `false`)
    /// for the gate; `true` only when the caller has named the launch "auto-deliver" to its user.
    pub auto_deliver: Option<bool>,
    /// The id of a registered repo to run within (creates an isolated worktree). Omit for a repo-less run.
    pub repo_ref: Option<String>,
    /// An EXPLICIT base for the run worktree (crew#550 `revisesPr`; wicked-core-ts ≥ 0.7.27): the
    /// name of a branch on `origin` — an open pull request's head — the run starts from instead of
    /// the remote default branch. Resolved after the engine's own `git fetch origin` as
    /// `origin/<baseRef>`; a ref that does not resolve FAILS the launch (`sessionFailed` naming it),
    /// never a silent fall-back to the default branch. The run still lives on `wicked/<run>`. Omit
    /// for today's resolution (the remote default tip, else the clone's `HEAD`).
    pub base_ref: Option<String>,
    /// A registered `WorkflowDef` id (`feature` | `bug` | `migration` or a drop-in). When set, planning
    /// is data-driven from the def's phases; omit for the free-text planner.
    pub workflow: Option<String>,
    /// The project to file this run into (DES-PROJECT-001). The `crew.run` membership is attached
    /// ATOMICALLY with the launch record (one store batch); an unknown or archived project rejects
    /// the launch with no session persisted. Omit for an unfiled run (the synthesized `default`).
    pub project_id: Option<String>,
    /// ADDITIONAL absolute write roots for the run's deliverables (core#259) — e.g. an inbox dir
    /// the workflow contract names as the output destination. Widens the governed units'
    /// filesystem boundary by exactly these roots, after the unit cwd. Each root must be absolute
    /// and outside the engine's config/pin tree — an invalid root REJECTS the launch with no
    /// session persisted. Omit for runs that deliver inside their own workdir.
    pub extra_write_roots: Option<Vec<String>>,
    /// ADDITIONAL absolute READ-ONLY roots for the run (core#294) — the read mirror of
    /// `extraWriteRoots`, for grounding a run in content it must never edit (e.g. a repo the
    /// workflow reads without binding its worktree). Reads inside these roots pass the governed
    /// units' boundary; WRITES there stay denied — a read root never widens write scope. Same
    /// launch-side vetting as the write roots (absolute, outside the engine's config/pin tree);
    /// an invalid root REJECTS the launch with no session persisted. Omit for the default
    /// evidence-derived read boundary.
    pub extra_read_roots: Option<Vec<String>>,
    /// The entries of `extraReadRoots` the run can do without (core#1463). On the container floor, one that
    /// does not fit the unit's copy-in caps is left out of the unit's copy (its directory holds only a
    /// note saying so) instead of refusing the unit. It grants no read: each entry must equal an entry of
    /// `extraReadRoots`, or the launch is REJECTED. A root another source also requires is never left
    /// out. Omit to keep every read root required.
    pub optional_read_roots: Option<Vec<String>>,
    /// The PROJECT code graph this run's governed workers should query, instead of the run repo's
    /// own graph — one database holding every member repo of the project, so a worker's
    /// SearchEntity / BlastRadius / TraverseGraph can see the whole project rather than one repo.
    ///
    /// A HINT the engine VERIFIES before any worker sees it: absolute, an existing file, not the
    /// engine's own operational store, non-empty, and actually holding `repoLabel`'s repo. A
    /// binding that fails any of those degrades the run to the per-repo graph (with a reason on
    /// stderr) rather than failing the launch — the graph is a capability, and losing it should
    /// cost tools, not the run. Omit for the per-repo behaviour, unchanged.
    pub project_graph: Option<ProjectGraphOptions>,
    /// (DES-TEAMING-002 T3; wicked-core-ts ≥ the release carrying seam T3) A USER-COMPOSED plan,
    /// as JSON: `{"steps":[{"catalog":"build"}, …], "touch"?: ["src/x.rs"], "override"?: {…}}`.
    /// The engine publishes `plan.proposed{by:"human"}`, scores it from `touch` (a creator plan
    /// with no `touch` scores 100, "no declared scope"), floor-fills and composes it into the run's
    /// `<run>:plan-1`, and pauses at a `plan_approval` gate when the approval matrix requires it —
    /// in manual mode always, in auto mode (`humanConfirm` omitted / `none`) when high risk.
    /// Mutually exclusive with `workflow` (a plan or a preset). A refused plan REJECTS the launch.
    pub plan_json: Option<String>,
    /// (DES-TEAMING-002 §8.5, T3) The run DELIVERS: the launcher's `deliver` step as JSON — catalog
    /// `deliver`, id `deliver`, `executor: {type: "tool", cmd: [...]}` (crew's push-and-PR script).
    /// Only with `planJson` or a preset `workflow`: appended to the plan (unless it has its own
    /// `deliver` step) and put in the floor. Without a plan or preset the launch is REJECTED.
    pub deliver_step_json: Option<String>,
    /// (EP-K3) Seats never to convene as a JUDGE on this run — cli keys or seat instances
    /// (`claude#2`). UNIONED into the engine's computed exclusion (the work author, the team
    /// monitors), so it can only narrow the judge choice. Omit for today's behaviour.
    pub exclude_seats: Option<Vec<String>>,
    /// (WT-C2) The run's evidence root — an absolute directory the launcher minted for this run
    /// (`<home>/.wicked/walkthroughs/<runId>`). The walkthrough author writes under
    /// `<root>/author/<step>/` (list `<root>/author` in `extraWriteRoots`); the jailed
    /// `walkthrough_review` Tool writes `<root>/<step>/`. Validated like a write root. Omit and no
    /// walkthrough can pass on the run.
    pub evidence_root: Option<String>,
    /// (DES-ASK-TEAM-CHAT-001 §4.1; DES-TEAMING-002 §8.1; wicked-core-ts ≥ the release carrying
    /// ASK-K1a) The PA seat the launcher CHOSE — a `key` of `clisJson`. Omit and a TEAM run (a plan
    /// or a preset) gets one drawn uniformly at random among the roster's usable seats
    /// (`path.started{selection:"random"}`); a legacy run keeps the roster's first seat. A key not
    /// on the roster REJECTS the launch. The roster is re-ordered so the pick is first.
    pub primary: Option<String>,
    /// (core#850, EX-01/EX-02) The EXPLICIT opt-in to reduced assurance: the run may evaluate on its
    /// creator's seat and pass a pinned gate whose judge had no distinct seat — both disclosed on every
    /// receipt (`sessionStarted.assurance.mode: "reduced"`, `gateEvaluated.assurance`). Omit (or
    /// `false`) and a creator-seat evaluator is refused at distribution (`NoEligibleSeat`) and a gate
    /// whose required judge was skipped holds (`judge_unavailable`).
    pub reduced_assurance: Option<bool>,
    pub helper_gate_seats: Option<Vec<String>>,
    /// auto | low | medium | high. Applies to the governed plan's initial rigor.
    pub rigor_profile: Option<String>,
    /// (DES-STANDIN-001 §3.8, §8) The launcher implements the stand-in choice. Omit (or `false`)
    /// and the run behaves exactly as before, reduced assurance included; `true` with
    /// `reducedAssurance` REJECTS the launch.
    pub stand_in_aware: Option<bool>,
    /// Pause if an evaluator hits quota and no eligible replacement remains. Defaults to false.
    pub pause_on_reviewer_quota: Option<bool>,
    /// Review routing for this run. Omit for existing behavior. Cannot accompany `standInJson`.
    #[napi(ts_type = "'automatic' | 'judge_only'")]
    pub review_routing: Option<String>,
    /// (DES-STANDIN-001 §3.8) Seats that authored the work under review: never seated for real in
    /// an independent role, still on the roster so a stand-in can be based on them. Only with
    /// `standInAware`.
    pub parties: Option<Vec<String>>,
    /// (DES-STANDIN-001 §3.8) A human's consent to stand-ins, as JSON:
    /// `{"scope":"job"|"always","by":"<actor>","at":<ms>,"via":"launch"|…}`. `by`/`at` are the
    /// launcher server's, never a request body's. Only with `standInAware`.
    pub stand_in_json: Option<String>,
    /// Server-read model catalogs for the exact credential instances in this run.
    pub stand_in_models_json: Option<String>,
    /// (program DES-POWER-MODE) Run in POWER MODE: an intake QE plan sizes the rigor, the `build`
    /// step runs as one multi-turn orchestrator session, and a hand-off NOT-PASS goes back to that
    /// session on its own. Only for a plan or preset launch. Omit (or `false`) for a phased run.
    pub power: Option<bool>,
    /// (core#1216) The person's VOICE BLOCK (their personality, resolved for the run's project):
    /// how the power-mode ORCHESTRATOR talks to them. Tone only: appended last to the
    /// orchestrator's brief under a governance line (and to each later turn); the PA's scope
    /// step, the hand-off's reviewers, judges and QE never receive it, and no gate reads it. At
    /// most 4096 bytes (a longer one REJECTS the launch). Ignored on a phased run. An older addon
    /// drops the field, so the orchestrator simply runs without a voice.
    pub voice: Option<String>,
    /// (X-MIG M9, core#649) The run's DECLARED DELIVERABLES on a plan or preset launch (`plan` or a
    /// preset `workflow`): absolute paths inside a declared write root (or worktree-relative paths)
    /// the run must write. They join the `required_deliverables` of the plan's last creator step, so
    /// the engine's deliverable floor judges them (written by THIS run). Refused on a launch with
    /// neither a plan nor a preset, and on a plan with no creator step.
    pub deliverables: Option<Vec<String>>,
    /// (QE acceptance, operator ruling 2026-10-10) SKIP a required QE acceptance, for this reason
    /// (non-empty): persisted on the contract (`sessionStarted.assurance.qe`, `status: "skipped"`,
    /// `basis: "operator"`) and labelled on every receipt ("QE acceptance skipped by operator:
    /// <reason>"). Omit and a required QE acceptance is never skipped. Refused beside
    /// `forceQeAcceptance`, and on a run whose workflow does not require QE acceptance.
    pub skip_qe_acceptance_reason: Option<String>,
    /// (QE acceptance) REQUIRE QE acceptance whatever the run's impact score says (no waiver).
    /// Refused beside `skipQeAcceptanceReason`, and on a run whose workflow does not require it.
    pub force_qe_acceptance: Option<bool>,
    /// (J6 C1b) A `domain-extraction` run's scope, as JSON: `{"intent": "...", "phrases"?: [...],
    /// "scope_hash"?: "...", "description"?: "..."}` (Start carries it from the preview). A
    /// `domain-extraction` launch without it is REJECTED by name, as is a scope on any other launch
    /// or one that is malformed or over 64 KiB. Check `supportsDomainScope` first: an older addon
    /// drops this field.
    pub scope_json: Option<String>,
}

/// (DES-RULE-CHECK-001 S2) The `skip_rules` answer's skips: `amend` holds JSON
/// `[{"id": "...", "reason": "..."}]`, at least one, every id and reason non-empty, no id twice.
fn parse_rule_skips(amend: Option<&str>) -> Result<Vec<(String, String)>, anyhow::Error> {
    #[derive(serde::Deserialize)]
    struct Skip {
        id: String,
        reason: String,
    }
    let text = amend
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "action `skip_rules` needs the skips in `amend`: JSON [{{\"id\", \"reason\"}}]"
            )
        })?;
    let skips: Vec<Skip> = serde_json::from_str(text).map_err(|e| {
        anyhow::anyhow!("action `skip_rules`: `amend` is not [{{id, reason}}]: {e}")
    })?;
    if skips.is_empty() {
        anyhow::bail!("action `skip_rules` names no rule to skip");
    }
    let mut out: Vec<(String, String)> = Vec::new();
    for s in skips {
        let (id, reason) = (s.id.trim().to_string(), s.reason.trim().to_string());
        if id.is_empty() || reason.is_empty() {
            anyhow::bail!("action `skip_rules`: every skip needs a rule id and a written reason");
        }
        if out.iter().any(|(i, _)| *i == id) {
            anyhow::bail!("action `skip_rules`: rule `{id}` is skipped twice");
        }
        out.push((id, reason));
    }
    Ok(out)
}

/// The body of `Core.considerRules` over the store at `db_path` (read-only).
fn consider_rules_at(db_path: &str, query_json: &str) -> Result<String, String> {
    use wicked_governance::{consider_rules, RuleQuery};
    let store = wicked_apps_core::open_store_ro(Some(db_path)).map_err(|e| format!("{e:#}"))?;
    let query: RuleQuery = if query_json.trim().is_empty() {
        RuleQuery::default()
    } else {
        serde_json::from_str(query_json).map_err(|e| format!("bad_query: {e}"))?
    };
    let c = consider_rules(&store, &query).map_err(|e| format!("{e:#}"))?;
    serde_json::to_string(&c).map_err(|e| e.to_string())
}

fn parse_review_routing(
    value: Option<&str>,
    has_consent: bool,
) -> napi::Result<Option<wicked_core::ReviewRouting>> {
    use wicked_core::ReviewRouting;
    match value {
        None => Ok(None),
        Some(_) if has_consent => Err(err("cannot combine reviewRouting with standInJson")),
        Some("automatic") => Ok(Some(ReviewRouting::Automatic)),
        Some("judge_only") => Ok(Some(ReviewRouting::JudgeOnly)),
        Some(_) => Err(err("reviewRouting must be automatic or judge_only")),
    }
}

fn build_spec(o: LaunchOptions) -> napi::Result<LaunchSpec> {
    // (DES-STANDIN-001 §3.3, T-R14) A roster never hands in a stand-in: refused before typing,
    // which would drop an unknown `standIn` field silently.
    let raw: Vec<serde_json::Value> = serde_json::from_str(&o.clis_json)
        .map_err(|e| err(format!("clisJson is not a valid AgenticCli array: {e}")))?;
    wicked_core::refuse_forged_stand_ins(&raw).map_err(err)?;
    let clis: Vec<AgenticCli> = serde_json::from_str(&o.clis_json)
        .map_err(|e| err(format!("clisJson is not a valid AgenticCli array: {e}")))?;
    let stand_in = wicked_core::LaunchStandIn {
        aware: o.stand_in_aware.unwrap_or(false),
        pause_on_reviewer_quota: o.pause_on_reviewer_quota.unwrap_or(false),
        review_routing: parse_review_routing(
            o.review_routing.as_deref(),
            o.stand_in_json.is_some(),
        )?,
        review_models: o
            .stand_in_models_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|e| err(format!("invalid stand-in model catalogs: {e}")))?
            .unwrap_or_default(),
        parties: o.parties.unwrap_or_default(),
        consent: o
            .stand_in_json
            .as_deref()
            .map(serde_json::from_str::<wicked_core::StandInConsent>)
            .transpose()
            .map_err(|e| err(format!("standInJson is not a stand-in consent: {e}")))?,
    };
    let plan = o.plan_json.as_deref().map(parse_plan).transpose()?;
    let qe_acceptance = wicked_core::assurance::QeOverride::from_wire(
        o.skip_qe_acceptance_reason,
        o.force_qe_acceptance.unwrap_or(false),
    )
    .map_err(|_| err("skipQeAcceptanceReason and forceQeAcceptance are mutually exclusive"))?;
    let deliver_step = o
        .deliver_step_json
        .as_deref()
        .map(parse_deliver_step)
        .transpose()?;
    Ok(LaunchSpec {
        // (J6 C1b) A key twice is refused, never dropped (the engine checks the shape at launch).
        scope: o
            .scope_json
            .as_deref()
            .map(wicked_core::parse_scope_json)
            .transpose()
            .map_err(|e| err(format!("scopeJson: {e}")))?,
        problem: o.problem,
        clis,
        entity_mode: o
            .entity_mode
            .as_deref()
            .map(EntityMode::parse)
            .unwrap_or(EntityMode::Shared),
        session_id: o.session_id,
        // The ONE canonical parser (FINDING-019): fail CLOSED on a typo instead of the old
        // silent downgrade to None, so a JS caller that mistypes humanConfirm gets a thrown error,
        // not an unattended run.
        human_confirm: HumanConfirm::parse(o.human_confirm.as_deref()).map_err(err)?,
        auto_deliver: o.auto_deliver.unwrap_or(false),
        repo_ref: o.repo_ref,
        base_ref: o.base_ref,
        workflow: o.workflow,
        project_id: o.project_id,
        extra_write_roots: o.extra_write_roots.unwrap_or_default(),
        extra_read_roots: o.extra_read_roots.unwrap_or_default(),
        optional_read_roots: o.optional_read_roots.unwrap_or_default(),
        project_graph: o.project_graph.map(|g| wicked_core::ProjectGraphBinding {
            db_path: g.db_path,
            repo_label: g.repo_label,
        }),
        plan,
        deliver_step,
        exclude_seats: o.exclude_seats.unwrap_or_default(),
        evidence_root: o.evidence_root,
        primary: o.primary,
        reduced_assurance: o.reduced_assurance.unwrap_or(false),
        helper_gate_seats: o.helper_gate_seats.unwrap_or_default(),
        rigor_profile: o
            .rigor_profile
            .map(|value| serde_json::from_value(serde_json::Value::String(value)))
            .transpose()
            .map_err(|e| err(format!("rigorProfile: {e}")))?,
        stand_in,
        power: o.power.unwrap_or(false),
        voice: o.voice,
        deliverables: o.deliverables.unwrap_or_default(),
        qe_acceptance,
    })
}

/// Parse a plan's JSON (`planJson`): `deny_unknown_fields`, so a misspelled key is an error, never
/// a silently dropped field.
fn parse_plan(json: &str) -> napi::Result<wicked_core::PlanSteps> {
    serde_json::from_str(json).map_err(|e| err(format!("planJson is not a valid plan: {e}")))
}

// JS numbers must identify the exact opening. Never round or wrap one onto it.
fn chat_opening_number(value: f64) -> napi::Result<u32> {
    let n = value as u32;
    if n == 0 || f64::from(n) != value {
        return Err(err("a chat opening needs positive integer ord and gateSeq"));
    }
    Ok(n)
}

/// The decision `confirmGate` builds when it is handed `planJson` (an edit at a `plan_approval`
/// gate): it requires `approve=true` and `action` omitted or `edit_plan`. `amend` beside it is the
/// operator's NOTE to the steps the edited plan releases (crew#1139; [`Core::supports_plan_gate_note`]):
/// the engine lands it on the first creator phase at or after the cursor. `amendScope` is refused,
/// never silently dropped: a plan gate's note has no scope to choose.
fn edit_decision(
    approve: bool,
    amend: Option<&str>,
    action: Option<&str>,
    amend_scope: Option<&str>,
    plan_json: &str,
) -> napi::Result<HumanDecision> {
    if !approve || !matches!(action, None | Some("edit_plan")) {
        return Err(err(anyhow::anyhow!(
            "planJson answers a plan_approval gate with an edit: it requires approve=true and \
             action omitted or `edit_plan`"
        )));
    }
    if amend_scope.is_some() {
        return Err(err(anyhow::anyhow!(
            "planJson answers a plan_approval gate: its note (amend) lands on the plan's first \
             creator step, so amendScope does not apply"
        )));
    }
    Ok(HumanDecision::EditPlan {
        plan: parse_plan(plan_json)?,
        note: amend
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(str::to_string),
    })
}

/// `Core.indexBudget`'s answer for `tree` (unit-tested below; the napi method is thin glue).
fn index_budget_json(tree: &str) -> napi::Result<String> {
    let b = wicked_core::index_budget(std::path::Path::new(tree));
    serde_json::to_string(&serde_json::json!({
        "trackedFiles": b.files.unwrap_or(0),
        "counted": b.counted.as_str(),
        "budgetMs": b.budget_ms(),
    }))
    .map_err(err)
}

// ── the binding surface ────────────────────────────────────────────────────────

/// A handle to a wicked-core runtime. Construct with [`Core::spawn`] (production engine: real
/// council + wrapped-CLI subprocesses) or [`Core::spawn_stub`] (deterministic offline engine).
#[napi]
pub struct Core {
    inner: wicked_core::Core,
    /// The estate db path — held so governance read methods can open a read-only connection
    /// without going through the single-writer actor (crew#40).
    db_path: String,
}

fn session_json(view: &wicked_core::SessionView) -> napi::Result<serde_json::Value> {
    let units = view
        .units
        .iter()
        .map(|u| -> napi::Result<_> {
            let mut value = serde_json::to_value(u).map_err(err)?;
            value["work_authors"] = serde_json::to_value(u.work_authors()).map_err(err)?;
            Ok(value)
        })
        .collect::<napi::Result<Vec<_>>>()?;
    Ok(serde_json::json!({
        "session": serde_json::to_value(&view.session).map_err(err)?,
        "units": units,
        "cursor_review_excluded_seats": view.cursor_review_excluded_seats(),
    }))
}

#[napi]
impl Core {
    #[napi]
    pub fn supports_job_decision() -> bool {
        true
    }

    /// Checks enforced by this engine, including `operator_pick` and `human_only_delivery`.
    #[napi]
    pub fn capabilities(&self) -> Vec<String> {
        wicked_core::ENGINE_CAPABILITIES
            .iter()
            .map(|c| c.to_string())
            .collect()
    }

    /// One read-only judgment about a job, step, delivery, app or document.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn job_decision(&self, run_id: String, about_json: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let about = serde_json::from_str(&about_json).map_err(err)?;
            let answer = core.job_decision(&run_id, about).map_err(err)?;
            serde_json::to_string(&answer).map_err(err)
        })
    }

    /// Query a job's saved plan and proof without loading its transcript into the caller.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn workflow_bom(&self, run_id: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let bom = core.workflow_bom(&run_id).map_err(err)?;
            serde_json::to_string(&bom).map_err(err)
        })
    }

    /// Spawn the store actor over the estate db at `path` with the PRODUCTION engine (real council
    /// dispatcher + real wrapped-CLI step runner — runs actual agentic CLIs). The actor lives until
    /// every handle is dropped.
    #[napi(factory)]
    pub fn spawn(path: String) -> Core {
        // A daemon restarting with events its last run left in the team queue delivers them now,
        // not at the next governance event (a no-op without a Postgres store and a named outbox).
        wicked_apps_core::emit::resume_queue();
        wicked_apps_core::team_ingest_queue::resume();
        Core {
            inner: wicked_core::Core::spawn(path.clone()),
            db_path: path,
        }
    }

    /// Spawn the store actor with the STUB engine — a deterministic council dispatcher +
    /// `StubStepRunner`, no subprocesses. For tests / offline runs that must not touch a real LLM.
    #[napi(factory)]
    pub fn spawn_stub(path: String) -> Core {
        let dispatcher: Arc<dyn Dispatcher + Send + Sync> = Arc::new(StubDispatcher);
        let runner = Arc::new(StubStepRunner);
        Core {
            inner: wicked_core::Core::spawn_with_engine(path.clone(), dispatcher, runner),
            db_path: path,
        }
    }

    /// The production council roster (built-ins ∪ the user's `~/.config/wicked-council/clis.toml`),
    /// as a JSON array of `AgenticCli` — pass straight into `launchRun`'s `clisJson`. (core#2204)
    /// A seat that runs on the operator's local model backends carries `local_models`.
    #[napi]
    pub fn registry_roster() -> napi::Result<String> {
        serde_json::to_string(&wicked_core::registry_roster_json()).map_err(err)
    }

    /// (core#769, crew Agents page A5) The engine's worktree bench as a pure predicate: given a
    /// JSON array of `AgenticCli` seats (the engine-shaped roster, as `launchRun`'s `clisJson`) and
    /// whether the run is BOUND to one repository, the JSON array of `BenchedSeat` (`{cli, reason,
    /// source: "launcher"}`) the launch would bench before routing: on the interim host floor
    /// every seat that cannot keep a per-call check there (anything but claude and a bounded codex),
    /// bound or not (C5); on a bound run every codex seat. Reads `WICKED_SEAT_FLOOR` at call time, as
    /// the launch does (the container floor keeps codex). An
    /// addon without this static predates it; crew keys on its presence.
    #[napi]
    pub fn worktree_benched(clis_json: String, bound: bool) -> napi::Result<String> {
        let clis: Vec<AgenticCli> = serde_json::from_str(&clis_json)
            .map_err(|e| err(format!("clisJson is not a valid AgenticCli array: {e}")))?;
        serde_json::to_string(&wicked_core::worktree_benched(&clis, bound)).map_err(err)
    }

    /// (crew#972) Whether the seats in `clisJson` (the engine-shaped roster, as `launchRun`'s) can
    /// cover an author plus an independent judge of its work, by the default gate's own pool and
    /// rotation (`wicked_core::judge_coverage`): JSON `{covered, singleIdentity, authors: [{seat,
    /// judges: [{seat, seenSharing?}], soleJudge: string | null,
    /// notJudges: [{seat, reason, detail?}]}], benched, notes: string[]}`. Judges are
    /// in the gate's order; `seenSharing` names a provider the seat was seen calling that the author
    /// also called (the gate tries it last and discards its approval if it calls it again), and
    /// `covered` counts only unflagged judges.
    /// (core#1594) `soleJudge` names the sole unflagged judge; `notes` names provider-sharing limits.
    /// Not predicted: pinned gates, monitors and the fallback ladder. `bound`: the run is bound to a
    /// repository. Reads the process's observed providers and
    /// the floor env at call time. An addon without this static predates it; crew keys on its presence.
    #[napi]
    pub fn judge_coverage(clis_json: String, bound: bool) -> napi::Result<String> {
        let clis: Vec<AgenticCli> = serde_json::from_str(&clis_json)
            .map_err(|e| err(format!("clisJson is not a valid AgenticCli array: {e}")))?;
        serde_json::to_string(&wicked_core::judge_coverage(&clis, bound)).map_err(err)
    }

    /// (crew Agents page A4) Whether this host's skill routing admits the seat `key` (run with its
    /// roster `invocation` template, when given) to the engine's isolated QE reviewer turn
    /// (wicked-core#917) — the reviewer runs the QE skill, and a skills root that makes it
    /// Claude-only admits claude seats only. Run-specific exclusions are not judged. An addon
    /// without this static predates it; crew keys on its presence.
    #[napi]
    pub fn qe_reviewer_admitted(key: String, invocation: Option<String>) -> bool {
        wicked_core::qe_reviewer_admitted(&key, invocation)
    }

    /// Judge a whole roster's QE reviewer admission against one routing snapshot, off the Node
    /// thread (wicked-crew#1021). `seatsJson` is an array of `{key, invocation?}` (invocation may
    /// be null); resolves to `[{key, admitted}]` in input order. Invalid JSON rejects the promise.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn qe_reviewers_admitted(seats_json: String) -> AsyncTask<CoreTask> {
        task(move || qe_reviewers_admitted_json(&seats_json))
    }

    /// Whether this addon carries DES-TEAMING-002 T3's plan launch: `LaunchOptions.planJson` /
    /// `deliverStepJson` and `confirmGate(…, planJson)`. napi IGNORES an undeclared object field,
    /// so a launcher keys on this static's presence before it sends a plan — an older addon would
    /// drop the plan and run the launch unplanned and ungated.
    #[napi]
    pub fn supports_plan_launch() -> bool {
        true
    }

    /// (crew#1139) Whether this addon lets a `plan_approval` approval carry the operator's note:
    /// `confirmGate(run, true, amend)` and `confirmGate(run, true, amend, "edit_plan", undefined,
    /// planJson)` land `amend` on the first creator step the plan releases (else its first step),
    /// as `unitReworkAmended`. An older addon refuses both, so a skin keys on this static before it
    /// offers a note field on the plan card.
    #[napi]
    pub fn supports_plan_gate_note() -> bool {
        true
    }

    /// (DES-CATALOG-002 §4.6) Whether this addon takes `confirmGate`'s trailing `expectOrd` /
    /// `expectPlanRev` (checked inside the engine: a stale answer is refused `gate_changed:`) and
    /// the plan-gate SEND-BACK: `confirmGate(run, false, note, "request_changes", …, planRev)` at a
    /// `plan_approval` gate has the lead re-plan with the note and holds the next revision for
    /// approval. napi drops undeclared trailing arguments, so a skin keys on this static first.
    #[napi]
    pub fn supports_plan_send_back() -> bool {
        true
    }

    /// (program context-block-core) Whether this addon takes a run's context block:
    /// `setRunContext`, the `runContextSet` / `runContextDelivered` events and the session's
    /// `run_context`. An older addon has no `setRunContext`, so crew keys on this static first and
    /// keeps its standing note without it.
    #[napi]
    pub fn supports_run_context() -> bool {
        true
    }

    /// (program DES-POWER-MODE) Whether this addon runs power mode: `LaunchOptions.power`,
    /// `setPowerMode`, `raiseRigor`, `answerPowerPause` and the power events. An older addon
    /// ignores `power` (napi drops an undeclared field), so a launcher keys on this first.
    #[napi]
    pub fn supports_power_mode() -> bool {
        true
    }

    /// Check before sending `reviewRouting`. Older addons silently drop unknown launch fields.
    #[napi]
    pub fn supports_review_routing() -> bool {
        true
    }

    /// A document with an agent review step must have a matching reviewed manifest.
    #[napi]
    pub fn supports_document_review() -> bool {
        true
    }

    /// An explicit judgment can accept a current independent evaluator's answer.
    #[napi]
    pub fn supports_person_as_judge() -> bool {
        true
    }

    /// An interactive launch can opt into a hold on exhausted reviewer quota.
    #[napi]
    pub fn supports_reviewer_quota_pause() -> bool {
        true
    }

    /// Check before sending per-node review settings to launchCampaign.
    #[napi]
    pub fn supports_campaign_review_routing() -> bool {
        true
    }

    #[napi]
    pub fn supports_helper_gates() -> bool {
        true
    }

    #[napi]
    pub fn supports_rigor_profiles() -> bool {
        true
    }

    /// (item 40) Whether this addon has `reassignSilentUnit` and `returnSeat`.
    #[napi]
    pub fn supports_silent_seats() -> bool {
        true
    }

    /// (J6 C1b) Whether this addon carries a domain-extraction run's scope (`LaunchOptions.scopeJson`).
    /// An older addon drops the field (napi ignores an undeclared one), and its engine runs the old
    /// loop, so the launcher keys on this first.
    #[napi]
    pub fn supports_domain_scope() -> bool {
        true
    }

    /// Whether this addon starts a run at a named commit (`baseRef: "commit:<sha>"`). An older addon
    /// reads the value as a branch name and refuses the run, so the launcher keys on this first.
    #[napi]
    pub fn supports_commit_base() -> bool {
        true
    }

    /// What this process's engine knows about its connection to the bus file at `path`
    /// (DES-TEAMING-002 T0 connection rule: one connection per bus file per process, opened by a bus
    /// thread, never closed): the JSON `{ "opens": <connections opened>, "opener": "<thread name>" }`,
    /// or `null` when the engine in this process never opened that file. An addon without this static
    /// predates the rule — crew's two-library stress suite keys on its presence.
    #[napi]
    pub fn bus_connection_stats(path: String) -> Option<String> {
        wicked_core::shared_bus_stats(&path).map(|(opens, opener)| {
            serde_json::json!({ "opens": opens, "opener": opener }).to_string()
        })
    }

    /// What arming the engine's launch bridge came to when this `Core` spawned (DES-TEAMING-002 T0),
    /// as JSON: `{ "state": "none" }` (no `WICKED_BUS_DB`), `{ "state": "armed", "floor": <event id> }`,
    /// or `{ "state": "not-armed", "reason": "…" }` — the bus did not open or answer within the arming
    /// bound, so this engine launches nothing from the bus. crew reports `not-armed` on
    /// `/health.warnings` (`bus.unavailable`).
    #[napi]
    pub fn bus_bridge_state(&self) -> String {
        match self.inner.bus_bridge_state() {
            wicked_core::BusBridgeState::NoBus => serde_json::json!({ "state": "none" }),
            wicked_core::BusBridgeState::Armed { floor } => {
                serde_json::json!({ "state": "armed", "floor": floor })
            }
            wicked_core::BusBridgeState::NotArmed { reason } => {
                serde_json::json!({ "state": "not-armed", "reason": reason })
            }
        }
        .to_string()
    }

    /// (QE acceptance) Turn QE acceptance OFF for the launches the engine makes on its own —
    /// campaign nodes as they dispatch and bus `wicked.crew.run.requested` requests — with this
    /// reason (non-empty), or back on with `null`. While off, such a launch that gives no QE word of
    /// its own (`skip_qe_acceptance_reason` / `force_qe_acceptance` on its campaign `run_spec` or bus
    /// `args`) and whose contract requires QE acceptance is skipped with `reason`, labelled like an
    /// operator skip (`assurance.qe {status: "skipped", basis: "operator"}`, "QE acceptance skipped by
    /// operator: <reason>") on the run, every gate and the delivery; any other run is left as it is.
    /// `launchRun` is not affected (it carries its own `skipQeAcceptanceReason`). Throws on a blank
    /// reason. Read at each launch. An addon without this method predates it; crew keys on its
    /// presence.
    #[napi]
    pub fn set_qe_acceptance_off(&self, reason: Option<String>) -> napi::Result<()> {
        self.inner.set_qe_acceptance_off(reason).map_err(err)
    }

    /// The standing reason while QE acceptance is off for engine-originated launches, else `null`.
    #[napi]
    pub fn qe_acceptance_off(&self) -> Option<String> {
        self.inner.qe_acceptance_off()
    }

    /// Publish one event on this engine's bus (`WICKED_BUS_DB`), given as wicked-bus `emit()`
    /// takes it: JSON `{ event_type, domain, subdomain?, payload, idempotency_key?, producer_id?,
    /// ttl_hours? }`. Resolves to the row's `event_id`; a key already on the bus resolves to the
    /// existing row's id (where wicked-bus raises WB-002). Rejects with `WB-001 …` for an event
    /// wicked-bus would refuse (and for a field this emit does not write), and when the engine has
    /// no bus. Unlike wicked-bus `emit()`, it runs no schema registry or CAS offload and takes no
    /// causality fields (`correlation_id`, `session_id`, `parent_event_id`) from the environment
    /// (wicked-core#631: the engine is the one writer and the one SQLite library on its bus,
    /// so crew writes through here). Runs on the libuv pool over the engine's one bus connection;
    /// never through the actor.
    #[napi(ts_return_type = "Promise<number>")]
    pub fn bus_emit(&self, event_json: String) -> AsyncTask<BusEmitTask> {
        AsyncTask::new(BusEmitTask {
            core: self.inner.clone(),
            event_json,
        })
    }

    /// Read this engine's bus: live rows (`expires_at` in the future; every row when
    /// `includeExpired` — history readers) strictly after `afterId`,
    /// oldest first, whose `event_type` starts with `typePrefix` (a literal prefix; omitted = every
    /// type), at most `limit` of them (capped at 1000). Resolves to JSON `{ next, rows }`: `rows` are
    /// whole wicked-bus `events` rows with `payload` parsed; `next` is the cursor to pass back (the
    /// last row's id when the page is full, else the bus tail, `0` when `afterId` is past the tail
    /// — the bus file was replaced and its ids restarted). `limit` 0 reads no rows and resolves the
    /// tail as `next`. Rejects when the engine has no bus. Runs like `busEmit`.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn bus_read(
        &self,
        after_id: i64,
        limit: u32,
        type_prefix: Option<String>,
        include_expired: Option<bool>,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            bus_read_json(
                &core,
                after_id,
                limit,
                type_prefix.as_deref(),
                include_expired.unwrap_or(false),
            )
        })
    }

    /// EVENT nodes on the estate store at `dbPath` — the shared store the emit seam writes
    /// governance events to (`WICKED_ESTATE_DB`; wicked-crew#495) — as a JSON number string, over
    /// a READ-ONLY connection (never the single-writer actor's handle; the store must already
    /// exist). crew's `GET /diagnostics` reports it as `governance.records.total` and derives
    /// `sinceBoot` from a boot baseline; an addon without this static answers `null` there.
    /// `dbPath` may also be a `postgres://...?schema=` spec (the team profile, crew#2155); a schema that
    /// holds no store yet is refused as "holds no complete estate store" (nothing has landed).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn event_store_count(db_path: String) -> AsyncTask<CoreTask> {
        task(move || {
            let store = wicked_apps_core::open_store_any_ro(Some(db_path.as_str())).map_err(err)?;
            let n = wicked_apps_core::emit::count_events(&store).map_err(err)?;
            Ok(n.to_string())
        })
    }

    /// The state-home PREFLIGHT crew runs at `serve` (wicked-core#411 / wicked-crew#497): survey
    /// the state home the worker Read fence classifies and report every entry its registry cannot
    /// classify — the condition that would otherwise refuse EVERY worker launch, discovered today
    /// at the run's first worker after a planning council and the intake gate. `snapshotPath` is
    /// the published generation crew hands the engine (`WICKED_SKILLS_SNAPSHOT`; the state home is
    /// derived from its shape), or absent when none is handed — the store's parent (`dbPath`) is
    /// then surveyed for information. Resolves to the JSON `{ stateHome, derivedFrom:
    /// 'snapshot' | 'db' | null, unregistered: [{ name, path, level }], refusesLaunches, error,
    /// remedy }` — `refusesLaunches` is true exactly when a handed snapshot derives a state home
    /// with unregistered entries, which is also what `launchRun` now rejects synchronously with a
    /// typed configuration error (no session persisted). Read-only; never touches the process
    /// environment. An addon without this static answers `null` in crew's `GET /diagnostics.stateHome`.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn preflight_state_home(
        snapshot_path: Option<String>,
        db_path: String,
    ) -> AsyncTask<CoreTask> {
        task(move || {
            let report = wicked_core::preflight_state_home(
                snapshot_path.as_deref().map(std::path::Path::new),
                &db_path,
            );
            serde_json::to_string(&report).map_err(err)
        })
    }

    /// Replay a dead-letter outbox — the emit seam's NDJSON spool (`WICKED_APPS_EMIT_DEADLETTER`)
    /// of governance events it could not store — into the estate store at `dbPath`, writing each
    /// record as the EVENT node it should have been with its original `ts` restored
    /// (`wicked_apps_core::emit::replay_outbox`). Opens the store read-write (creating it if
    /// missing — the caller creates the parent directory). IDEMPOTENT: a replayed node's id is the
    /// spool line's content hash plus its original stamp, so the same line replayed twice lands
    /// once. Resolves to the JSON report `{ read, replayed, already_present, failed: [{ line,
    /// reason }] }`; a failed entry carries its ORIGINAL line so the caller can keep it
    /// dead-lettered. Behind `wicked-crew governance replay`. `dbPath` may be a
    /// `postgres://...?schema=` spec (crew#2155).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn replay_emit_outbox(outbox_path: String, db_path: String) -> AsyncTask<CoreTask> {
        task(move || {
            let mut store =
                wicked_apps_core::open_store_any(Some(db_path.as_str())).map_err(err)?;
            let report = wicked_apps_core::emit::replay_outbox(
                std::path::Path::new(&outbox_path),
                &mut store,
            )
            .map_err(err)?;
            serde_json::to_string(&report).map_err(err)
        })
    }

    /// Copy every governance EVENT node of the local store at `fromDb` (SQLite) onto the team store
    /// at `toDb` (a `postgres://...?schema=` spec), keeping each node's id (crew#2155). Idempotent and
    /// resumable (a node the target holds is skipped), never changes the source; `dryRun` writes
    /// nothing. Resolves to the JSON report `{ read, already_present, copied, renamed, dry_run,
    /// by_type, failed, target_missing }` (`renamed`: events whose id the target held for a
    /// different event, kept under a derived id; `target_missing`: a dry run found no complete
    /// store at `toDb`). Behind `wicked-crew governance migrate --to-team`.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn copy_governance_events(
        from_db: String,
        to_db: String,
        dry_run: bool,
    ) -> AsyncTask<CoreTask> {
        task(move || {
            // The target is a TEAM store; a local path is never a destination for the team's records.
            if !wicked_apps_core::is_pg_spec(&to_db) {
                return Err(err(anyhow::anyhow!(
                    "the copy target must be a postgres:// team store spec"
                )));
            }
            let from = wicked_apps_core::open_store_any_ro(Some(from_db.as_str())).map_err(err)?;
            // A dry run never creates the target. A schema that holds no complete store is counted as
            // empty and SAID so (`target_missing`): it can also be a store missing a table, which a real
            // run's writable open repairs, so the operator reads the flag rather than trusting the counts.
            let mut target_missing = false;
            let mut to = if dry_run {
                match wicked_apps_core::open_store_any_ro(Some(to_db.as_str())) {
                    Ok(s) => s,
                    Err(e) if e.to_string().contains("holds no complete estate store") => {
                        target_missing = true;
                        wicked_apps_core::AnyStore::sqlite(
                            wicked_apps_core::open_store(Some(":memory:")).map_err(err)?,
                        )
                    }
                    Err(e) => return Err(err(e)),
                }
            } else {
                wicked_apps_core::open_store_any(Some(to_db.as_str())).map_err(err)?
            };
            let report =
                wicked_apps_core::emit::copy_events(&from, &mut to, dry_run).map_err(err)?;
            let mut json = serde_json::to_value(&report).map_err(err)?;
            json["target_missing"] = serde_json::Value::Bool(target_missing);
            serde_json::to_string(&json).map_err(err)
        })
    }

    /// Ingest a directory of local records onto the team store at `toDb` (a `postgres://...?schema=` spec),
    /// read-only on the source (crew#2155): the QE acceptance ledger of a run (`<evidence root>/.wicked-qe`),
    /// vault evidence, learnings. Every regular file becomes one append-only `team_record` node under the id
    /// `<label>/<scope>/<relative path>@<sha256 16 hex>`, so it is safe to repeat and never overwrites; a link is
    /// never followed. `dryRun` writes nothing and does not create a missing target. Resolves to the JSON report
    /// `{ files, already_present, ingested, dry_run, skipped_links, by_source, failed, truncated,
    /// target_missing }`. Behind `wicked-crew qe migrate --to-team`.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn ingest_team_records(
        root: String,
        label: String,
        scope: String,
        to_db: String,
        dry_run: bool,
    ) -> AsyncTask<CoreTask> {
        task(move || {
            // The target is a TEAM store: a path would let the writer create or migrate a SQLite file, possibly
            // inside the tree being read.
            if !wicked_apps_core::is_pg_spec(&to_db) {
                return Err(err(anyhow::anyhow!(
                    "the ingest target must be a postgres:// team store spec"
                )));
            }
            let mut target_missing = false;
            let mut to = if dry_run {
                match wicked_apps_core::open_store_any_ro(Some(to_db.as_str())) {
                    Ok(s) => s,
                    Err(e) if e.to_string().contains("holds no complete estate store") => {
                        target_missing = true;
                        wicked_apps_core::AnyStore::sqlite(
                            wicked_apps_core::open_store(Some(":memory:")).map_err(err)?,
                        )
                    }
                    Err(e) => return Err(err(e)),
                }
            } else {
                wicked_apps_core::open_store_any(Some(to_db.as_str())).map_err(err)?
            };
            let opts = wicked_apps_core::team_ingest::IngestOptions::new(label, scope);
            let report = wicked_apps_core::team_ingest::ingest_tree(
                std::path::Path::new(&root),
                &opts,
                &mut to,
                dry_run,
            )
            .map_err(err)?;
            let mut json = serde_json::to_value(&report).map_err(err)?;
            json["target_missing"] = serde_json::Value::Bool(target_missing);
            serde_json::to_string(&json).map_err(err)
        })
    }

    /// (crew#2155, coord ruling O1: one daemon per team store) Claim the team store for this process for its life: a
    /// Postgres advisory lock keyed by the team store (the schema of `WICKED_STORE_URL`), taken without waiting. Resolves to `not-team` (no team
    /// store: nothing to guard), `claimed`, `held-elsewhere` (another daemon runs on this team store: this one must not
    /// start) or `unknown: <reason>` (the store could not be asked; the reason shows no password). Idempotent.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn claim_team_daemon() -> AsyncTask<CoreTask> {
        task(move || {
            Ok(match wicked_apps_core::claim_team_daemon() {
                wicked_apps_core::DaemonClaim::NotTeam => "not-team".to_string(),
                wicked_apps_core::DaemonClaim::Claimed => "claimed".to_string(),
                wicked_apps_core::DaemonClaim::HeldElsewhere => "held-elsewhere".to_string(),
                wicked_apps_core::DaemonClaim::Unknown(why) => format!("unknown: {why}"),
            })
        })
    }

    /// Whether this process still holds its claim, asked of the server (a dropped session or a restarted server ends
    /// an advisory lock silently): the string `true`, `false`, or `null` (it never claimed).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn team_daemon_live() -> AsyncTask<CoreTask> {
        task(move || {
            Ok(match wicked_apps_core::team_daemon_live() {
                Some(true) => "true".to_string(),
                Some(false) => "false".to_string(),
                None => "null".to_string(),
            })
        })
    }

    /// Whether this engine lands a settled QE ledger on the team store by itself (crew#2155): when the daemon exports
    /// `WICKED_QE_TEAM_DB`, a QE unit that settles queues its `.wicked-qe` for a worker thread. crew exports the
    /// variable only when this answers true.
    #[napi]
    pub fn live_qe_ingest_supported() -> bool {
        true
    }

    /// Append crew's audit, decision or broker-call lines to the team store at `toDb` (`postgres://...?schema=<prefix>_audit`),
    /// crew#2155. `kind` is `audit_record`, `decision_line` or `broker_call`; `recordsJson` is a JSON array of `{ id, line }` (the
    /// id is caller-assigned `<source>/<file>/<byte offset>`, the line is the file's JSON line). One transaction, idempotent by id,
    /// append-only (an id holding a different record is rejected and the whole call writes nothing), credentials redacted. `dryRun`
    /// writes nothing. Resolves to the JSON report `{ received, appended, already_present, dry_run, rejected: [[index, reason]],
    /// target_missing }`.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn append_team_records(
        to_db: String,
        kind: String,
        records_json: String,
        dry_run: bool,
    ) -> AsyncTask<CoreTask> {
        task(move || {
            if !wicked_apps_core::is_pg_spec(&to_db) {
                return Err(err(anyhow::anyhow!(
                    "the audit target must be a postgres:// team store spec"
                )));
            }
            if records_json.len() > wicked_apps_core::team_records::MAX_BATCH_BYTES + 64 * 1024 {
                return Err(err(anyhow::anyhow!(
                    "the records are larger than one call takes"
                )));
            }
            let records: Vec<wicked_apps_core::team_records::NewRecord> =
                serde_json::from_str(&records_json).map_err(err)?;
            let mut target_missing = false;
            let mut to = if dry_run {
                match wicked_apps_core::open_store_any_ro(Some(to_db.as_str())) {
                    Ok(s) => s,
                    Err(e) if e.to_string().contains("holds no complete estate store") => {
                        target_missing = true;
                        wicked_apps_core::AnyStore::sqlite(
                            wicked_apps_core::open_store(Some(":memory:")).map_err(err)?,
                        )
                    }
                    Err(e) => return Err(err(e)),
                }
            } else {
                wicked_apps_core::open_store_any(Some(to_db.as_str())).map_err(err)?
            };
            let report =
                wicked_apps_core::team_records::append_records(&kind, &records, &mut to, dry_run)
                    .map_err(err)?;
            let mut json = serde_json::to_value(&report).map_err(err)?;
            json["target_missing"] = serde_json::Value::Bool(target_missing);
            serde_json::to_string(&json).map_err(err)
        })
    }

    /// Read one page of `kind` records from the team store at `toDb` (crew#2155; a read-only open): `filterJson` is
    /// `{ since_ms?, until_ms?, actor?, run_id?, limit?, after?: [ts, id] }`. Default window: the last seven days; at most 400 days; at
    /// most 500 a page, ordered `(ts, id)`. Resolves to `{ records: [{ id, ts, content }], next: [ts, id] | null }`. The caller (crew's
    /// admin-only route) decides who may read; the engine only reads.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn list_team_records(
        to_db: String,
        kind: String,
        filter_json: String,
    ) -> AsyncTask<CoreTask> {
        task(move || {
            if !wicked_apps_core::is_pg_spec(&to_db) {
                return Err(err(anyhow::anyhow!(
                    "the audit target must be a postgres:// team store spec"
                )));
            }
            let filter: wicked_apps_core::team_records::ListFilter =
                serde_json::from_str(&filter_json).map_err(err)?;
            let store = wicked_apps_core::open_store_any_ro(Some(to_db.as_str())).map_err(err)?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let page = wicked_apps_core::team_records::list_records(&store, &kind, &filter, now)
                .map_err(err)?;
            serde_json::to_string(&page).map_err(err)
        })
    }

    /// Count the records of `kind` on the team store at `toDb` (a read-only open; the store must exist): a sanity figure, not a proof (equal totals can hide a missing id; the proof compares ids). Resolves to the count as a JSON number string.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn count_team_records(to_db: String, kind: String) -> AsyncTask<CoreTask> {
        task(move || {
            if !wicked_apps_core::is_pg_spec(&to_db) {
                return Err(err(anyhow::anyhow!(
                    "the audit target must be a postgres:// team store spec"
                )));
            }
            let store = wicked_apps_core::open_store_any_ro(Some(to_db.as_str())).map_err(err)?;
            let n = wicked_apps_core::team_records::count_records(&store, &kind).map_err(err)?;
            Ok(n.to_string())
        })
    }

    /// Every record id of `kind` on the team store at `toDb` (read-only), as a JSON array of strings: the E6 proof compares them with the
    /// ids the local files should have produced.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn team_record_ids(to_db: String, kind: String) -> AsyncTask<CoreTask> {
        task(move || {
            if !wicked_apps_core::is_pg_spec(&to_db) {
                return Err(err(anyhow::anyhow!(
                    "the audit target must be a postgres:// team store spec"
                )));
            }
            let store = wicked_apps_core::open_store_any_ro(Some(to_db.as_str())).map_err(err)?;
            let ids = wicked_apps_core::team_records::record_ids(&store, &kind).map_err(err)?;
            serde_json::to_string(&ids).map_err(err)
        })
    }

    /// Subscribe to the live [`CoreEvent`] stream. `callback` follows the Node error-first
    /// convention — `(err, eventJson)` — and is invoked once per event with the event serialized as
    /// a JSON string (`{ type, ...fields }`); parse it in JS. Events arrive in emission order. Call
    /// this BEFORE `launchRun` to catch the whole sequence, and HOLD the returned [`Subscription`]:
    /// `close()` / `unsubscribe()` stops delivery and tears the pump thread + callback down.
    ///
    /// NOTE (ordering): async methods resolve their Promise off a libuv worker thread, while events
    /// are delivered from a separate pump thread — so an event emitted by a call MAY be observed by
    /// this callback slightly AFTER that call's Promise resolves. Await the event you need (as the
    /// smoke does) rather than assuming it precedes the method's resolution.
    #[napi(ts_args_type = "callback: (err: Error | null, eventJson: string) => void")]
    pub fn subscribe(&self, env: Env, callback: JsFunction) -> napi::Result<Subscription> {
        // SIG-1 containment: in napi-rs 2.16 a *throw* inside a ThreadsafeFunction callback escalates
        // to `napi_fatal_exception` (→ uncaughtException → process death) under BOTH
        // `ErrorStrategy::Fatal` AND `CalleeHandled` — the `.call()` "Direct" variant routes a pending
        // exception through `handle_call_js_cb_status` regardless of strategy. So we wrap the user's
        // callback in a JS try/catch shim: the function we hand napi never throws, so a throwing
        // subscriber is contained (swallowed) instead of killing the process. `CalleeHandled` (used
        // for the tsfn + `.call(Ok(..))` below) additionally routes value-conversion failures to the
        // callback's `err` argument instead of aborting.
        let factory: JsFunction =
            env.run_script("(function(cb){return function(err,v){try{cb(err,v)}catch(_e){}}})")?;
        let wrapped: JsFunction = factory.call(None, &[callback])?.try_into()?;

        let mut tsfn: ThreadsafeFunction<String, ErrorStrategy::CalleeHandled> = wrapped
            .create_threadsafe_function(
                EVENT_QUEUE_BOUND,
                |ctx: ThreadSafeCallContext<String>| Ok(vec![ctx.value]),
            )?;
        // SIG-2: unref the tsfn (via the Env) so the pump does NOT hold the libuv loop open — a normal
        // `main()` return lets Node exit on its own, no `process.exit()` needed. `unref` acts on the
        // shared handle, so the pump thread's clone is unref'd too.
        tsfn.unref(&env)?;

        let stop = Arc::new(AtomicBool::new(false));
        let rx = self.inner.subscribe();
        let pump_tsfn = tsfn.clone();
        let pump_stop = stop.clone();
        // SIG-3: one dedicated FIFO pump thread. `recv_timeout` lets it observe the stop flag and
        // exit cleanly on `close()` (instead of blocking on `recv` forever); it also ends when the
        // actor drops the sender (last Core handle gone). On exit it drops `rx`, so the actor prunes
        // this subscriber on its next emit (retain-on-send) — re-subscribing never leaves a second
        // live pump or a duplicated stream.
        let join = std::thread::spawn(move || loop {
            if pump_stop.load(Ordering::SeqCst) {
                break;
            }
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(ev) => {
                    let json = event_to_json(&ev).to_string();
                    let _ = pump_tsfn.call(Ok(json), ThreadsafeFunctionCallMode::NonBlocking);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        });

        Ok(Subscription {
            stop,
            join: Mutex::new(Some(join)),
            tsfn: Mutex::new(Some(tsfn)),
        })
    }

    /// (core#1390) The engine actor's timing as JSON: `{ backlog, max_backlog, slow_threshold_ms,
    /// commands: [{ command, count, p50_ms, p99_ms, max_ms }], slow: [{ command, ms, backlog,
    /// at_ms }] }`. Synchronous and never queued behind the actor, so it answers while the actor is
    /// busy — which is when it is worth reading.
    #[napi]
    pub fn actor_stats(&self) -> napi::Result<String> {
        serde_json::to_string(&self.inner.actor_stats()).map_err(err)
    }

    /// (core#2101) Stop the engine. The stop is sent at once, on the calling thread, so the actor
    /// starts draining even when the worker pool is busy. Its wait ends 4 s after the call at the
    /// latest (a pool busy past that only delays the answer). It resolves `true` once the actor has
    /// returned and the event log's writer has written what it drained; `false` when not in time,
    /// when the actor panicked, or when the writer lost output: the last output may not be on disk. A
    /// host that ends its own process (`process.exit`, where no handle is dropped) awaits it before
    /// exiting. Once the actor has returned, its commands fail as stopped; reads served off the actor
    /// still answer.
    #[napi(ts_return_type = "Promise<boolean>")]
    pub fn shutdown(&self) -> AsyncTask<ShutdownTask> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        // A zero wait only sends the stop; the task waits out the rest of the bound.
        let _ = self.inner.shutdown(std::time::Duration::ZERO);
        AsyncTask::new(ShutdownTask {
            core: self.inner.clone(),
            deadline,
        })
    }

    /// Liveness probe — emits a `Heartbeat` to subscribers and resolves once the actor acks (`"ok"`).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn ping(&self) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            core.ping();
            Ok("ok".to_string())
        })
    }

    /// Launch an interactive, resumable run: plans + distributes, then executes each unit off-thread
    /// (or pauses at a human-confirm gate). Resolves to the run id. Progress arrives as `CoreEvent`s
    /// — `subscribe()` first. Rejects with a busy error if a run with that id is already in flight.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn launch_run(&self, opts: LaunchOptions) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let spec = build_spec(opts)?;
            core.launch_run(spec).map_err(err)
        })
    }

    /// Resume an interactive run from its persisted cursor (after a pause, crash, or fresh process).
    /// Resolves to the resulting status token.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn resume_run(&self, run_id: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || core.resume_run(&run_id).map(status_token).map_err(err))
    }

    /// Resolve a human-confirm gate on a PAUSED run. `approve=true` proceeds (optionally applying
    /// `amend` to a unit's instruction); `approve=false` rejects → cancels the run. Resolves to the
    /// resulting status token. Rejects if the run is not paused at a gate.
    ///
    /// (DES-L1 PR-1B, additive — absent `action` = today's two-arm mapping.) `action` names the
    /// arm: `approve` | `request_changes` | `reject`. `request_changes` requires `approve=false`
    /// and sends a NOT-PASS review back to the creator phase (`amend` is the operator's note);
    /// `amendScope` (`cursor` | `creator`, approve only) says where an approve's `amend` lands —
    /// the cursor unit (default) or the first creator phase at/after it. A disagreement
    /// (`action=request_changes` with `approve=true`, `action=approve` with `approve=false`, an
    /// unknown token) rejects before the engine is asked.
    ///
    /// (core#469 / core#467, additive.) Four more approve-shaped arms (`approve=true`, no `amend`
    /// / `amendScope`): `extend` | `targeted` | `accept_partial` answer the escalation gate of a
    /// repo-checks floor that did not finish (`repo_checks_timeout`) — the floor re-runs on the
    /// tree as it stands with 2× bounds, the targeted test set, or the unfinished checks waived —
    /// and `accept_suggestion` adopts the evaluator's discarded, pinned edit as the creator's
    /// amendment. The engine refuses each at any other gate.
    ///
    /// (core#555, additive.) `amend_intent` (`approve=true`, the text in `amend`, no `amendScope`)
    /// approves the gate AND AMENDS THE RUN'S INTENT: the text is appended to every unit at or
    /// after the cursor, so the acceptance list each LATER EVALUATOR is handed changes with the
    /// decision, and it is recorded on the run plus an `intentAmended` event. It is the only arm
    /// that can descope a run mid-flight; refused at a plan or team gate, and with empty text.
    ///
    /// (DES-RULE-CHECK-001 S2 + rev 2 A.4, additive.) Wherever a rule layer (`rules_unchecked`
    /// or `rule_check`) is in the unit's denial record, as the winning denial or behind it (a
    /// reviewer's FAIL, `review_adjudication` included): `retry_rules` (`approve=true`, no
    /// `amend`) re-runs the rule check on the same work, and `skip_rules` (`approve=true`,
    /// `amend` = JSON `[{"id", "reason"}]`) skips unchecked or disputed rules, or a broken
    /// warning the receipt marks `waivable` (never a broken error or critical rule), each with
    /// its reason, then re-runs it. The step does not run again; refused when no
    /// rule layer holds the unit.
    ///
    /// (DES-TEAMING-002 T3, additive.) `planJson` answers a `plan_approval` gate WITH AN EDIT: the
    /// edited plan as JSON (`approve=true`, `action` omitted or `edit_plan`). The engine accepts it
    /// as the next plan rev (floor phases added, never refused for being below the floor) or, if it
    /// refuses it, re-opens the gate with a new gate id.
    ///
    /// (DES-CATALOG-002 §4.6, additive.) `expectOrd` / `expectPlanRev` say which gate the answer
    /// was sent for: the engine compares them inside its serialized decision path and refuses a
    /// mismatch with an error that starts `gate_changed:`. A plan-gate SEND-BACK
    /// (`approve=false`, `action` `request_changes`, the person's words in `amend`) needs
    /// `expectPlanRev`: the lead re-plans with the note, and the next revision is held for approval.
    ///
    /// (core#1808, additive.) `expectGateSeq` names the OPENING the answer was sent for
    /// (`awaitingHuman.gateSeq`): a gate that closed and re-opened since, at the same ord too, is
    /// another opening, and the answer is refused with an error that starts `gate_changed:`.
    ///
    /// Pass `answeredByHuman` only for a trusted human response. A required delivery approval
    /// without that assertion returns `DELIVERY_HUMAN_REQUIRED` and leaves the gate open.
    #[napi(ts_return_type = "Promise<string>")]
    #[allow(clippy::too_many_arguments)]
    pub fn confirm_gate(
        &self,
        run_id: String,
        approve: bool,
        amend: Option<String>,
        action: Option<String>,
        amend_scope: Option<String>,
        plan_json: Option<String>,
        // (operator ruling 2026-10-11) WHO answered, as the gate API recorded it. Optional and
        // trailing, so an older caller that omits it still answers (recorded as `operator`).
        actor: Option<String>,
        // (DES-CATALOG-002 §4.6) What the answer EXPECTS the open gate to be: the unit ordinal
        // and, at a `plan_approval` gate, the plan revision it showed. The engine compares them in
        // its serialized decision path and refuses a mismatch with an error that starts
        // `gate_changed:`. Optional and trailing; a plan-gate send-back
        // (`request_changes` at `plan_approval`) needs `expectPlanRev`.
        expect_ord: Option<u32>,
        expect_plan_rev: Option<u32>,
        // (core#1808) The opening the answer was sent for (`awaitingHuman.gateSeq`, the open
        // row's `gate_seq`): an answer for an earlier opening at the same ord is refused
        // `gate_changed:`. Optional and trailing.
        expect_gate_seq: Option<u32>,
        // `true` only when a PERSON answered (crew: a `human` actor, or the
        // local single-user trusted mode's own operator). While delivery approval is required, an
        // approve at a `deliver` gate without it is refused `DELIVERY_HUMAN_REQUIRED:` and the gate
        // stays open. Optional and trailing: an older caller that omits it is not a person there.
        answered_by_human: Option<bool>,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        let answered_by_human = answered_by_human == Some(true);
        let expect =
            (expect_ord.is_some() || expect_plan_rev.is_some() || expect_gate_seq.is_some())
                .then_some(wicked_core::GateExpect {
                    ord: expect_ord,
                    plan_rev: expect_plan_rev,
                    gate_seq: expect_gate_seq,
                });
        task(move || {
            // (DES-TEAMING-002 T3) Approve a `plan_approval` gate WITH AN EDIT: `planJson` is the
            // edited plan (`action` omitted or `edit_plan`, `approve=true`). The engine accepts it
            // as the next rev or, refused, re-opens the gate.
            if action.as_deref() == Some("release_review") {
                // The host verifies a person's approval permission. Never
                // infer a principal kind from the text of the audit label.
                if !approve
                    || amend.is_some()
                    || amend_scope.is_some()
                    || plan_json.is_some()
                    || expect_plan_rev.is_some()
                    || expect_ord.is_none()
                    || expect_gate_seq.is_none()
                    || actor.as_deref().is_none_or(|a| a.trim().is_empty())
                {
                    return Err(err(anyhow::anyhow!(
                        "release_review requires a named approver, approve=true, ord and gateSeq only"
                    )));
                }
                return core
                    .confirm_gate_expecting(&run_id, HumanDecision::ReleaseReview, actor, expect)
                    .map(status_token)
                    .map_err(err);
            }
            if let Some(json) = plan_json.as_deref() {
                let decision = edit_decision(
                    approve,
                    amend.as_deref(),
                    action.as_deref(),
                    amend_scope.as_deref(),
                    json,
                )?;
                return core
                    .confirm_gate_by(&run_id, decision, actor.clone(), expect, answered_by_human)
                    .map(status_token)
                    .map_err(err);
            }
            if action.as_deref() == Some("edit_plan") {
                return Err(err(anyhow::anyhow!(
                    "action `edit_plan` needs the edited plan in planJson"
                )));
            }
            let scope = match amend_scope.as_deref() {
                None | Some("cursor") => AmendScope::Cursor,
                Some("creator") => AmendScope::Creator,
                Some(other) => {
                    return Err(err(anyhow::anyhow!(
                        "unknown amendScope `{other}` (expected `cursor` or `creator`)"
                    )))
                }
            };
            let decision = match (action.as_deref(), approve) {
                (None, true) | (Some("approve"), true) => HumanDecision::Approve {
                    amend,
                    amend_scope: scope,
                },
                (None, false) | (Some("reject"), false) => HumanDecision::Reject,
                (Some("request_changes"), false) => HumanDecision::RequestChanges { note: amend },
                // (core#555) AMEND THE RUN'S INTENT: an approve that also changes the acceptance
                // list every LATER evaluator is handed. The text rides `amend`; `amendScope` is
                // refused because the scope IS "every unit from the cursor on".
                (Some("amend_intent"), true) => {
                    if amend_scope.is_some() {
                        return Err(err(anyhow::anyhow!(
                            "action `amend_intent` takes no amendScope — an intent amendment \
                             reaches every unit at or after the cursor, which is what makes it \
                             reach the evaluator"
                        )));
                    }
                    let Some(text) = amend.filter(|t| !t.trim().is_empty()) else {
                        return Err(err(anyhow::anyhow!(
                            "action `amend_intent` needs the amendment text in `amend` — what the \
                             run's acceptance list now says"
                        )));
                    };
                    HumanDecision::AmendIntent { text }
                }
                // (operator ruling 2026-10-21) "Approve as your own judgment" at a failed
                // repo-checks floor's gate: the rationale rides `amend` and is required; the
                // engine refuses it at any other gate, and while any other layer denies.
                (Some("operator_judgment"), true) => {
                    if amend_scope.is_some() {
                        return Err(err(anyhow::anyhow!(
                            "action `operator_judgment` takes no amendScope — it answers the \
                             failed floor of the gated unit"
                        )));
                    }
                    let Some(rationale) = amend.filter(|t| !t.trim().is_empty()) else {
                        return Err(err(anyhow::anyhow!(
                            "action `operator_judgment` needs a written rationale in `amend` — \
                             why the failed floor is not the work's"
                        )));
                    };
                    HumanDecision::OperatorJudgment { rationale }
                }
                // (j4-gates) Skip QE acceptance at a gate, with a reason (`amend`, required): the
                // engine refuses it at every gate it does not answer.
                (Some("skip_qe"), true) => {
                    if amend_scope.is_some() {
                        return Err(err(anyhow::anyhow!(
                            "action `skip_qe` takes no amendScope — it answers the run's QE \
                             acceptance"
                        )));
                    }
                    let Some(reason) = amend.filter(|t| !t.trim().is_empty()) else {
                        return Err(err(anyhow::anyhow!(
                            "action `skip_qe` needs a written reason in `amend` — why QE \
                             acceptance is skipped for this run"
                        )));
                    };
                    HumanDecision::SkipQe { reason }
                }
                // (DES-RULE-CHECK-001 S2) Skip unchecked steering rules, each with a reason: the
                // skips ride `amend` as JSON `[{"id": "...", "reason": "..."}]`; the engine refuses
                // a rule that is not unchecked on the gated unit.
                (Some("skip_rules"), true) => {
                    if amend_scope.is_some() {
                        return Err(err(anyhow::anyhow!(
                            "action `skip_rules` takes no amendScope — it answers the gated unit's \
                             unchecked rules"
                        )));
                    }
                    let skips = parse_rule_skips(amend.as_deref()).map_err(err)?;
                    HumanDecision::RecheckRules { skips }
                }
                // (core#469) The timed-out floor's escalation arms; (core#467) adopt the
                // evaluator's pinned edit. All approve-shaped, none takes an amendment.
                (
                    Some(
                        a @ ("extend" | "targeted" | "accept_partial" | "accept_suggestion"
                        | "rejudge" | "retry_rules" | "retry_qe"),
                    ),
                    true,
                ) => {
                    if amend.as_deref().is_some_and(|t| !t.trim().is_empty())
                        || amend_scope.is_some()
                    {
                        return Err(err(anyhow::anyhow!(
                            "action `{a}` takes no amend / amendScope"
                        )));
                    }
                    HumanDecision::escalation_action(a).expect("an escalation action token")
                }
                // (core#820) A consent gate's plan choice: `consent:<id>`, approve-shaped.
                (Some(a), true) if a.starts_with("consent:") => {
                    if amend.as_deref().is_some_and(|t| !t.trim().is_empty())
                        || amend_scope.is_some()
                    {
                        return Err(err(anyhow::anyhow!(
                            "action `{a}` takes no amend / amendScope"
                        )));
                    }
                    HumanDecision::escalation_action(a).ok_or_else(|| {
                        err(anyhow::anyhow!("action `{a}` names no consent choice"))
                    })?
                }
                (
                    Some(
                        a @ ("approve" | "reject" | "request_changes" | "extend" | "targeted"
                        | "accept_partial" | "accept_suggestion" | "amend_intent" | "rejudge"
                        | "operator_judgment" | "skip_qe" | "retry_rules" | "skip_rules"
                        | "retry_qe"),
                    ),
                    _,
                ) => {
                    return Err(err(anyhow::anyhow!(
                        "action `{a}` disagrees with approve={approve} (request_changes and \
                         reject require approve=false; approve, extend, targeted, accept_partial, \
                         accept_suggestion, amend_intent, rejudge, operator_judgment, skip_qe, \
                         retry_rules, skip_rules and retry_qe require approve=true)"
                    )))
                }
                // (DES-STANDIN-001 §3.10) The stand-in answer carries a scope and the opening it
                // answers: it has its own door, one mechanism, never a second decoder here.
                (Some("use_stand_ins"), _) => {
                    return Err(err(anyhow::anyhow!(
                        "action `use_stand_ins` is answered through grantStandIns(runId, scope, \
                         gateSeq), with scope `job` or `always`"
                    )))
                }
                (Some(other), _) => {
                    return Err(err(anyhow::anyhow!(
                        "unknown action `{other}` (expected approve | request_changes | reject | \
                         extend | targeted | accept_partial | accept_suggestion | amend_intent | \
                         rejudge | operator_judgment | skip_qe | retry_rules | skip_rules | \
                         retry_qe)"
                    )))
                }
            };
            core.confirm_gate_by(&run_id, decision, actor.clone(), expect, answered_by_human)
                .map(status_token)
                .map_err(err)
        })
    }

    /// (DES-STANDIN-001 §3.8, §3.10) USE STAND-INS at the run's open `stand_in_needed` gate (the
    /// answer studio sends as `{approve: true, action: "use_stand_ins", scope}`): `scope` is `job`
    /// or `always`, `actor` the person who answered (the server's, never a body's). The consent goes
    /// on the run's contract and exactly the held check continues. Refused at any other gate, on a
    /// run that is not stand-in-aware or runs reduced, without an `actor` (consent is a person's),
    /// and with an error that starts `gate_changed:` when the opening `expectGateSeq` names
    /// (required) or `expectOrd` is no longer the open one. Resolves to the status token.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn grant_stand_ins(
        &self,
        run_id: String,
        scope: String,
        expect_gate_seq: u32,
        actor: Option<String>,
        expect_ord: Option<u32>,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            core.grant_stand_ins(&run_id, &scope, actor, expect_gate_seq, expect_ord)
                .map(status_token)
                .map_err(err)
        })
    }

    /// Cancel a run — mark it terminally `Cancelled` and stop advancing it. Resolves to the status
    /// token. Safe whether the run is executing or paused.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn cancel_run(&self, run_id: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || core.cancel_run(&run_id).map(status_token).map_err(err))
    }

    /// The unit a bound MCP token belongs to: `{runId, ord, attempt, seat, timeoutSecs}`; rejects
    /// `invalid_token: …`. Records and emits nothing (crew queues asks per run before opening).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn ask_unit(&self, token: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || core.ask_unit_json(&token).map_err(err))
    }

    /// Open an operator question with `{token, question, choices?, recommended?, multi?: {min?, max?}}`.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn open_ask(&self, request_json: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || core.open_ask_json(&request_json).map_err(err))
    }

    /// Close an unanswered question (`timeout` or `teardown`); false if already resolved.
    #[napi(ts_return_type = "Promise<boolean>")]
    pub fn close_ask(&self, elicitation_id: String, reason: String) -> AsyncTask<CloseAskTask> {
        AsyncTask::new(CloseAskTask {
            core: self.inner.clone(),
            id: elicitation_id,
            reason,
        })
    }

    /// Resolve a pending ACP elicitation. `action` must be `"accept"`, `"decline"`, or `"cancel"`;
    /// `response` is the human's typed/selected value as a JSON-typed value — pass `null` for
    /// `decline`/`cancel`. Resolves to `"ok"` on success, rejects if no matching elicitation exists.
    /// `answeredByHuman`: `true` only when a PERSON answered (crew's `human` actor
    /// on the operator route). Only then can an accept become the operator's pick; absent or
    /// `false` (an agent token) resolves the question and records no pick.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn resolve_elicitation(
        &self,
        run_id: String,
        elicitation_id: String,
        action: String,
        response: Option<serde_json::Value>,
        answered_by_human: Option<bool>,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            core.resolve_elicitation_as(
                &run_id,
                &elicitation_id,
                action,
                response,
                answered_by_human == Some(true),
            )
            .map(|_| "ok".to_string())
            .map_err(err)
        })
    }

    // NOTE: there is intentionally no `pauseRun`. wicked-core has no imperative pause — a run pauses
    // ONLY at a declared human-confirm gate (set `humanConfirm` to `all` / `before:<ord>` at launch).
    // Exposing a fake `pauseRun` would misrepresent the engine, so it is omitted (see the report).

    // ── Campaign DAG scheduler (DES-CAMPAIGN-001; crew TH-9) ─────────────────────
    // The scheduler itself is core's (src/campaign.rs — durable, crash-resumable, single-writer);
    // these bindings only marshal it. The 11 `campaign*` CoreEvents were already serialized by
    // `event_to_json` — a subscriber sees them the moment a campaign runs; nothing here adds a
    // second event path. Marshalling matches the rest of this file: complex inputs/outputs are
    // JSON strings in the ENGINE's wire shape (serde snake_case), parsed/produced by core's own
    // serde derives so this layer cannot drift from the actor's.
    //
    // Deliberately NOT bound in this slice: `pauseCampaign` and `confirmCampaignGate`. They ride
    // the studio-scoreboard slice (TH-14/TH-20), which decides how per-node gate prompts surface;
    // binding them before a consumer exists would freeze a signature nothing exercises.

    /// Validate + launch a campaign — a DAG of Runs (DES-CAMPAIGN-001). `defJson` is a
    /// `CampaignDef` JSON object in the engine wire shape (snake_case): `{ id, name?, nodes:
    /// [{ node_id, run_spec: { problem, clis, entity_mode, human_confirm?, repo_ref?,
    /// workflow_id?, stand_in_aware?, review_routing?, stand_in_models?, parties? } }],
    /// edges?: [{ from, to, condition? }], policy?, max_concurrency,
    /// denial_gate?: "hold" | "auto_reject" }` — `denial_gate` (DES-L1 PR-1D, core#484) says what
    /// an unattended campaign does when a node parks at the engine's ESCALATION gate: `hold`
    /// (default) waits for a human, `auto_reject` answers it with Reject (the node cancels, its
    /// dependents follow the edge rule); def / run-level gates always hold.
    /// On aware nodes, omit review_routing to ask, or use "automatic" or "judge_only".
    /// No human consent is implied. Model entries use { defaultModel, models } by seat.
    /// Resolves to the campaign id. Fire-and-forget: independent nodes dispatch immediately and
    /// progress arrives as the `campaign*` CoreEvents — `subscribe()` first. Rejects a cycle /
    /// empty / duplicate-edge / unknown-edge-endpoint def at launch, before anything persists.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn launch_campaign(&self, def_json: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let def: CampaignDef = serde_json::from_str(&def_json)
                .map_err(|e| err(format!("defJson is not a valid CampaignDef: {e}")))?;
            core.launch_campaign(def).map_err(err)
        })
    }

    /// Resume a campaign from its persisted state (after a pause, crash, or a fresh process) —
    /// the scheduler re-derives the ready set from the persisted node statuses and re-attaches
    /// any mid-run node, never re-running a completed node. Resolves to the campaign status
    /// token (`running` | `paused` | `completed` | `partially_completed` | `failed` |
    /// `cancelled`); rejects for an unknown id.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn resume_campaign(&self, id: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            core.resume_campaign(&id)
                .map(campaign_status_token)
                .map_err(err)
        })
    }

    /// Cancel a campaign — cancel every in-flight node's Run and mark the rest `Cancelled`.
    /// Resolves to the campaign status token; rejects for an unknown id.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn cancel_campaign(&self, id: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            core.cancel_campaign(&id)
                .map(campaign_status_token)
                .map_err(err)
        })
    }

    /// A campaign's full state — the DAG (embedded def), per-node statuses, per-node run ids and
    /// attempt counters — as a JSON `Campaign` object (engine wire shape, snake_case), or the
    /// JSON literal `null` when the id is unknown. The read a DAG/scoreboard view builds from.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn campaign_detail(&self, id: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let detail = core.campaign_detail(&id).map_err(err)?;
            serde_json::to_string(&detail).map_err(err)
        })
    }

    /// Every campaign on the store, as a JSON array of `Campaign` objects. Read-only store
    /// connection (the `project_list` pattern) — the single-writer actor is not involved, so a
    /// long campaign list cannot queue behind dispatch work.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn campaign_list(&self) -> AsyncTask<CoreTask> {
        let db_path = self.db_path.clone();
        task(move || {
            let store = wicked_apps_core::open_store_ro(Some(db_path.as_str())).map_err(err)?;
            let campaigns = wicked_core::all_campaigns(&store).map_err(err)?;
            serde_json::to_string(&campaigns).map_err(err)
        })
    }

    /// The agent session ids currently on the store, as a JSON array of strings.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn sessions(&self) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let ids = core.sessions().map_err(err)?;
            serde_json::to_string(&ids).map_err(err)
        })
    }

    /// Every session + its ordered units, as a JSON array of `{ session, units }` objects (the read
    /// a UI builds its project list from).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn sessions_detail(&self) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let views = core.sessions_detail().map_err(err)?;
            // NIT: surface a serialize failure as a napi error instead of silently substituting
            // `null` (which would hand the UI a malformed row it can't distinguish from real data).
            let mut arr: Vec<serde_json::Value> = Vec::with_capacity(views.len());
            for v in &views {
                arr.push(session_json(v)?);
            }
            serde_json::to_string(&arr).map_err(err)
        })
    }

    /// (core#1346) One run's session + its ordered units, as a JSON `{ session, units }` object, or
    /// `null` for a run the store does not hold: the per-run read, so a poll about one run never
    /// folds every run on the store. Answered off the engine actor where the store allows it.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn session_detail(&self, run_id: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let view = match core.session_detail(&run_id).map_err(err)? {
                Some(v) => session_json(&v)?,
                None => serde_json::Value::Null,
            };
            serde_json::to_string(&view).map_err(err)
        })
    }

    /// A unit's captured work output (transcript), as a JSON value — a string, or `null` if none.
    /// A REJECTED unit answers with whatever PARTIAL output existed at rejection (usability review
    /// #1) — the unit record's `status`/`denial` marks it partial; `null` only when no output was
    /// ever stored (never ran, or denied before any output existed — see `unitTranscript`).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn work_output(&self, unit_id: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let out = core.work_output(&unit_id);
            serde_json::to_string(&out).map_err(err)
        })
    }

    /// A unit's full transcript RECORD (usability review #1), as a JSON object — or `null` when the
    /// unit never ran far enough to leave one. Shape: `{ unit_id, resolution: "resolved"|"rejected",
    /// partial: bool, phase_status?, output?, denial_reason?, denial? }` where `denial` is
    /// `{ source, reason, claim_id?, rule_ids?, denied_tool?, phase? }`. A rejected unit keeps its
    /// PARTIAL output here, flagged; a unit denied BEFORE any output existed answers with an
    /// explicit failure record (`output` absent, `denial` carrying the claim id / firing rule ids /
    /// denied tool) instead of `null`. (core#791) Every record also names its `attempt`, and
    /// `attempts` lists each attempt that left an output record; pass `attempt` to read that
    /// attempt's own bytes (`resolution: "superseded"` when a later attempt replaced it,
    /// `"unresolved"` when it ended without a resolution record — `phase_status` is then its step
    /// status, e.g. `timed_out`). Without `attempt` the resolution record is read as before.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn unit_transcript(&self, unit_id: String, attempt: Option<u32>) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let out = core.unit_transcript_at(&unit_id, attempt);
            serde_json::to_string(&out).map_err(err)
        })
    }

    /// A run's recorded event history, oldest first, as a JSON array. Each entry is the SAME tagged
    /// object the `/ws` stream carries ([`CoreEvent::to_json`]) plus the durable log's envelope — a
    /// capture-time `ts` (epoch millis) and an ordering `seq`; `RecordedEventJson` is the shape.
    ///
    /// Ordering contract (wicked-core#408): `seq` is strictly increasing within a run for the run's
    /// whole life, ACROSS daemon restarts — the engine continues a run's `seq` from its persisted
    /// log rather than from 0 — so the array is in emission order and its last entry is the run's
    /// latest event. The first entry a restarted engine records for a run carries
    /// `daemonRestarted: true` (absent everywhere else). `ts` may repeat within a burst; never order
    /// by it.
    ///
    /// The read half of FINDING-014: an evidence bundle assembled after a run must read what actually
    /// happened rather than re-derive pseudo-events from unit records, which cannot recover what it
    /// never saw and invents its own type names doing it. Because the log and the socket serialize
    /// through one mapping, an event named here is the event named live.
    ///
    /// Empty array for an unknown run, one that emitted nothing, or one predating the log — an absent
    /// history is not an error. Streaming chunk events (`cliOutputDelta`, `chatDelta`,
    /// `terminalOutput`, `heartbeat`) are excluded by design.
    ///
    /// (wicked-core#2051) Resolves with the history as of the call, where every hole is an
    /// `EventLogGapJson` entry the log holds (records it lost, with the last lost record's `seq` and
    /// `ts`); each entry is a `RecordedHistoryEntryJson`. REJECTS when the engine cannot vouch for
    /// the history: the log writer did not drain within its bound, the log exists but cannot be
    /// read, or records were lost that the log does not mark yet. A rejection means "cannot tell",
    /// never "nothing happened".
    #[napi(ts_return_type = "Promise<string>")]
    pub fn run_events(&self, run_id: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let events = core.run_events(&run_id).map_err(err)?;
            serde_json::to_string(&events).map_err(err)
        })
    }

    /// Register a git repository the orchestrator can run within. Validates it is a git repo with
    /// ≥1 commit; resolves to the persisted `RepoEntry` as a JSON object. `remote` records the
    /// repo's remote and its canonical key (credential removed); a re-registration without one
    /// keeps the stored pair.
    #[napi(
        ts_args_type = "name: string, rootPath: string, remote?: RepoRemote | undefined | null",
        ts_return_type = "Promise<string>"
    )]
    pub fn register_repo(
        &self,
        name: String,
        root_path: String,
        remote: Option<JsUnknown>,
    ) -> napi::Result<AsyncTask<CoreTask>> {
        let remote = remote.map(repo_remote).transpose()?;
        let core = self.inner.clone();
        Ok(task(move || {
            let (git_url, repo_key) = match remote {
                Some(r) => (Some(r.git_url), Some(r.repo_key)),
                None => (None, None),
            };
            let spec = RepoSpec {
                name,
                root_path,
                registered_at: now_secs(),
                git_url,
                repo_key,
            };
            let entry = core.register_repo(spec).map_err(err)?;
            serde_json::to_string(&entry).map_err(err)
        }))
    }

    /// Unregister a repository; resolves to the JSON literal `true`, or `false` for an unknown id.
    /// Rejects with `repo_in_use: ` for live runs or graph leases, or `repo_in_project: ` for
    /// project memberships. Leaves the checkout folder, code graph database, and worktrees on disk.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn unregister_repo(&self, repo_id: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let removed = core.unregister_repo(&repo_id).map_err(err)?;
            serde_json::to_string(&removed).map_err(err)
        })
    }

    /// (rejudge) Whether the run's open gate can RE-RUN ITS JUDGE now, as a JSON
    /// `RejudgeReadiness` object: `{applies, available, ord, eligible, missing: [{seat, reason}],
    /// reason}`. `applies` — the gate is a unit's `judge_unavailable` denial; `available` — the
    /// engine's judge selection names a seat now (`eligible`), so `confirmGate(run, true,
    /// undefined, "rejudge")` re-runs the judge on the same tree without re-running the seat.
    /// Read-only.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn rejudge_readiness(&self, run_id: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let r = core.rejudge_readiness(&run_id).map_err(err)?;
            serde_json::to_string(&r).map_err(err)
        })
    }

    /// (studio#1170, crew#1512) Every answer the run's open gate takes NOW, as a JSON
    /// `GateActions` object `{ord, gateKind, planRev?, gateSeq?, actions: [{action, intent, note,
    /// noteIntent?, seats?, rules?, needsPlanRev?, ruleOff?:{by,at,sequence,projectId?}}]}`, or `null` when the run is not awaiting a
    /// human. Each listed answer is one `confirmGate` (or, for `reassign`, `reassignUnit` then
    /// approve) accepts; nothing else is — except at an Apps publish's consent gate, judged on the
    /// QE record's tree, where a tree changed since the QE PASS is refused on answer
    /// (wicked-core#1534). Writes nothing to the store (wicked-core#1522: the
    /// rejudge probe's seat-directory preparation).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn gate_actions(&self, run_id: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let r = core.gate_actions(&run_id).map_err(err)?;
            serde_json::to_string(&r).map_err(err)
        })
    }

    /// List every registered repository, as a JSON array of `RepoEntry` objects.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn list_repos(&self) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let repos = core.list_repos().map_err(err)?;
            serde_json::to_string(&repos).map_err(err)
        })
    }

    /// (core#1043 part 2) Turn seat layers off for a repo: `offJson` is a JSON array of layer ids
    /// (`[]` turns every layer back on). Resolves to the updated `RepoEntry` JSON object, whose
    /// `seat_layers` rows (`{id, enabled, off_by}`) show the result. Rejects naming an unknown
    /// layer id or repo.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn set_repo_seat_layers_off(
        &self,
        repo_id: String,
        off_json: String,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let off: Vec<String> = serde_json::from_str(&off_json).map_err(err)?;
            let entry = core.set_repo_seat_layers_off(&repo_id, off).map_err(err)?;
            serde_json::to_string(&entry).map_err(err)
        })
    }

    /// (core#1043 part 3) Set a repo's own seat base image (`null` or a blank string clears it):
    /// its seats are built on that local image instead of the daemon's base, with no toolchain
    /// layer on it, and a base the container runtime lacks is refused at the arm, never pulled.
    /// Resolves to the updated `RepoEntry` JSON object (`seat_base_image`, and `seat_layers` rows
    /// off by `repo_base`). Rejects a reference that is not a local image name, or an unknown repo.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn set_repo_seat_base_image(
        &self,
        repo_id: String,
        image: Option<String>,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let entry = core
                .set_repo_seat_base_image(&repo_id, image)
                .map_err(err)?;
            serde_json::to_string(&entry).map_err(err)
        })
    }

    /// (core#2024) Set a repo's own seat memory limit (`null` or a blank string clears it): its
    /// seats get that limit instead of the daemon's (`WICKED_SEAT_MEMORY`, else `3g`). Resolves to
    /// the updated `RepoEntry` JSON object (`seat_memory`). Rejects a size that is not a whole
    /// number with a unit (`6g`, `512m`), or an unknown repo.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn set_repo_seat_memory(
        &self,
        repo_id: String,
        memory: Option<String>,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let entry = core.set_repo_seat_memory(&repo_id, memory).map_err(err)?;
            serde_json::to_string(&entry).map_err(err)
        })
    }

    // ── Presets (DES-TEAMING-002 §8.4, seam C2) ────────────────────────────────
    // Commands through the actor (the single writer), reads included, so a list reflects every
    // write the actor has acknowledged.

    /// Save a preset: a named phase selection over the catalog. `stepsJson` is a JSON array of
    /// plan steps (`{catalog, id, …step fields}`); `projectId` null ⇒ global, else that project's
    /// scope; `createdBy` defaults to `api`. Resolves to the stored `Preset` JSON object
    /// (`{ name, scope, steps, created_by, updated_at }`). Rejects with a message led by the
    /// reason token: `preset_invalid_name`, `preset_builtin_readonly`, `preset_reserved_created_by`,
    /// `preset_unknown_project`, `preset_invalid_steps` (then the catalog's step refusal).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn put_preset(
        &self,
        name: String,
        steps_json: String,
        project_id: Option<String>,
        created_by: Option<String>,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let steps: Vec<wicked_core::PlanStep> = serde_json::from_str(&steps_json)
                .map_err(|e| err(format!("preset_invalid_steps: {e}")))?;
            let preset = core
                .put_preset(wicked_core::PresetSpec {
                    name,
                    project_id,
                    steps,
                    created_by: created_by.unwrap_or_else(|| "api".to_string()),
                })
                .map_err(err)?;
            serde_json::to_string(&preset).map_err(err)
        })
    }

    /// Delete a preset in its scope (`projectId` null ⇒ global). Resolves to the JSON literal
    /// `true`, or `false` when no such live preset exists there. Rejects `preset_builtin_readonly`
    /// for a built-in.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn delete_preset(&self, name: String, project_id: Option<String>) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let deleted = core
                .delete_preset(&name, project_id.as_deref())
                .map_err(err)?;
            serde_json::to_string(&deleted).map_err(err)
        })
    }

    /// The presets a launch in `projectId` sees (null ⇒ the global set), sorted by name, as a JSON
    /// array of `Preset` objects: every global preset (built-ins included, `created_by: "builtin"`),
    /// with a project row replacing the global row of the same name. (DES-CHAT-FIRST-001 C2) A
    /// built-in row also carries `title`, `summary` and `use_when` (2–4 phrases); a saved preset
    /// carries none of the three keys, and an older engine never sends them.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn list_presets(&self, project_id: Option<String>) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || list_presets_json(&core, project_id.as_deref()))
    }

    // ── Team transport (DES-TEAMING-002 P1) ────────────────────────────────────

    /// A team run's transport and its units' team snapshots — the persisted state behind crew's
    /// `GET /api/v1/runs/:id/team` — as JSON `{ runId, transport, reason, streamFloor, planRev,
    /// pending, units: [{ ord, transport, reason, ledgerSource, ledgerRef, carriedFrom, finalPass,
    /// teamPause, findings }] }`. Per unit (the last five `null` until the unit's attempt folded):
    /// `ledgerSource` is where its ledger came from (`"folded"` by the supervisor, `"synthesized"`
    /// by the worker on the final-pass timeout, `"no_bus"`); `ledgerRef` is the supervisor row the
    /// gate read (`"ledger.folded#<ord>:<attempt>"`, `null` for a synthesized or local ledger);
    /// `carriedFrom` names the attempt that produced a carried team record (`null` for a fresh
    /// pass); the reviewed output and team inputs were unchanged, so the final pass did not re-run.
    /// `finalPass` is the ledger's `final_pass` (`"completed"`, `"timed_out"`, `"skipped"`,
    /// `"stream_gap"`); `teamPause` true means an unresolved HIGH (or an incomplete record) stands
    /// without a council YES, so the run pauses `team_dispute` before the next dispatch;
    /// `findings` is how many findings the ledger holds. The run's `transport` is `"bus"`,
    /// `"none"` (un-teamed: render the "team transport unavailable" banner with `reason`),
    /// `"pending"` (not decided yet) or `"unavailable"` (teamed, but this daemon has no bus: the run
    /// is paused `team_transport` until the operator answers or a restart brings the bus back).
    /// Resolves to `"null"` for a run that is not a team run;
    /// rejects for an unknown run.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn run_team(&self, run_id: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let view = core.run_team(&run_id).map_err(err)?;
            serde_json::to_string(&view).map_err(err)
        })
    }

    /// Replay the team outbox (`<state home>/team-outbox.ndjson`) onto the bus: every lane in
    /// order, superseded lines skipped and compacted, idempotent (a line replayed twice lands
    /// once). Resolves to the JSON report `{ published: [[key, eventId]], superseded, invalid,
    /// remaining, failures: [[runId, reason]] }`; rejects when the engine has no bus or no state
    /// home. Runs off the actor.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn replay_team_outbox(&self) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let report = core.replay_team_outbox().map_err(err)?;
            serde_json::to_string(&report).map_err(err)
        })
    }

    // ── Plans (DES-TEAMING-002 T8) ─────────────────────────────────────────────

    /// The phase catalog (`src/catalog.rs`) for studio's phase picker, in catalog order, as a JSON
    /// array of `{ id, kind, role, gate, gate_type, executes_code, executor, validator_pin, pinned,
    /// evidence_floor, verified_evidence, skill_ref, description }` (`executor` is `"agent"` |
    /// `"tool"`; `pinned` = the entry carries a validator pin; `evidence_floor` = that pin is the
    /// evidence floor; `verified_evidence` = the entry declares re-verified evidence, so a step of it
    /// is an acceptance requirement of the run that contains it; `description` is `null` when the
    /// entry has none).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn catalog(&self) -> AsyncTask<CoreTask> {
        task(catalog_json)
    }

    /// What a launch of `planJson` (`{ steps, touch?, override? }`) with `humanConfirm` on
    /// `repoRef` (the registered repo the launch would run on) with `deliverStepJson` (the
    /// launch's deliver step) would compute, persisting and publishing nothing — the launch's own
    /// precheck, intent score, floor fill, approval matrix and planning checks. `projectId` resolves a
    /// preset name and selects the project's `plan.compose` testing rules, which can raise the
    /// floor or refuse the preview as they would the launch (a plan pending the PA's scope reads
    /// no rule yet). For a behavioural touch
    /// set the score reads `repoRef`'s code graph at the base a launch would start from, read
    /// locally with NO fetch (the local remote-default tip, else HEAD).
    /// Resolves to JSON `{ score, deterministic, reasons, destructive, band, high_risk, floor,
    /// floor_override, steps, def, pauses, pause_reason, graph }`: `floor` is the floor phase
    /// types the plan owes; the steps the floor ADDED are the `steps` with `added_by: "floor"`
    /// (each with its `floor_reason`); `pauses` / `pause_reason` (`manual_mode` | `high_risk` |
    /// `override`) say whether the launch would pause at a `plan_approval` gate; `graph` is
    /// `"ready"` (the score read the repo's graph), `"not_needed"` (a docs-only touch set),
    /// `"unavailable"` (the fail-closed score: no repo, no or a stale graph) or `"pending_pa_scope"` (a
    /// creator plan with no touch set: the PA scopes it after launch, so the score is pending).
    /// Rejects with the launch's refusal (compose, supplied provenance, an override in auto mode,
    /// a planning check), an unregistered `repoRef` or one whose base cannot be resolved, or a bad
    /// `humanConfirm` / `deliverStepJson`.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn preview_plan(
        &self,
        plan_json: String,
        project_id: Option<String>,
        human_confirm: Option<String>,
        repo_ref: Option<String>,
        deliver_step_json: Option<String>,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            preview_plan_json(
                &core,
                &plan_json,
                project_id.as_deref(),
                human_confirm.as_deref(),
                repo_ref.as_deref(),
                deliver_step_json.as_deref(),
            )
        })
    }

    /// (DES-STANDIN-001 §3.9; core#1721) Before a launch: which independent roles the job needs and
    /// how many real seats can fill each on the shape it would take, so a launcher asks once, before
    /// anything runs, when the roster is short. `clisJson`: the launch roster (as `launchRun`'s);
    /// `shapeJson`: `{ workflow?, projectId?, planJson?, power?, reducedAssurance?, primary?, parties?,
    /// excludeSeats?, skipQeAcceptanceReason?, forceQeAcceptance?, repoBound?, councilSize? }`. The
    /// contract is resolved by the engine through the launch's own code. Resolves to JSON `{ short,
    /// primary, roles: [{ role, needed, real, shortBy, canStandIn, standInFrom, conditional, why }],
    /// reason, reasonData, signedIn, benched, judges, diversity: { providers, needed,
    /// neededWithFailover, sharing, outsideHelper, note } }`; `primary` is null when the launch draws
    /// its PA (each role is then its worst case over every work seat). Rejects with the launch's
    /// refusal of the shape (malformed `planJson`, a plan beside a preset, a bad QE word, an unknown or
    /// ballot-only `primary`); the launch's own plan checks stay the launch's.
    /// Diagnostic: every role keeps its own admission at its gate. An addon without this method
    /// predates it; crew keys on its presence.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn independence_preflight(
        &self,
        clis_json: String,
        shape_json: String,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let clis: Vec<AgenticCli> = serde_json::from_str(&clis_json)
                .map_err(|e| err(format!("clisJson is not a valid AgenticCli array: {e}")))?;
            let shape: wicked_core::PreflightShape = serde_json::from_str(&shape_json)
                .map_err(|e| err(format!("shapeJson is not a valid preflight shape: {e}")))?;
            let pre = core.independence_preflight(&clis, &shape).map_err(err)?;
            serde_json::to_string(&pre).map_err(err)
        })
    }

    /// A mid-run plan edit (`POST /api/v1/runs/:id/plan`): `planJson` is `{ steps }`, the steps to
    /// ADD. Held and applied at the run's next step boundary through the engine's revision path
    /// (the ratchet and floor fill apply), which publishes `plan.proposed{by:"human", kind:"edit"}`
    /// then `plan.accepted{by:"human"}`: its author approved it, so no `plan_approval` gate opens
    /// for it (as for an edit at the gate). Idempotent by `requestId`.
    /// Resolves to JSON `{ proposal_id, duplicate, band, high_risk, floor_added }`: what the edit
    /// does to the run (the floor band and high-risk rule of the rev it makes, the floor phase
    /// types it adds), from the dry run it is validated by; `duplicate: true` = this request id was
    /// already taken (nothing new is held or published; `band` / `high_risk` null, `floor_added`
    /// empty). Rejects for an unknown, finished or un-planned run, a plan awaiting approval (edit
    /// it at the gate), a started deliver step, an edit the revision refuses, an empty request id,
    /// or an edit carrying `touch` / `override`. An edit still held when the run ends is refused
    /// on the bus (`plan.refused`).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn propose_plan(
        &self,
        run_id: String,
        plan_json: String,
        request_id: String,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || propose_plan_json(&core, &run_id, &plan_json, &request_id))
    }

    /// Answer the numbered terminal chat gate and append one answer step in one actor command.
    /// Returns the session status. On `gate_changed:` re-read the gate, never retry as two calls.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn continue_chat_turn(
        &self,
        run_id: String,
        plan_json: String,
        request_id: String,
        expect_ord: f64,
        expect_gate_seq: f64,
        actor: Option<String>,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            core.continue_chat_turn(
                &run_id,
                parse_plan(&plan_json)?,
                &request_id,
                chat_opening_number(expect_ord)?,
                chat_opening_number(expect_gate_seq)?,
                actor,
            )
            .map(status_token)
            .map_err(err)
        })
    }

    // ── Projects (DES-PROJECT-001) ─────────────────────────────────────────────
    // Writes ride the single-writer actor; reads open READ-ONLY connections, exactly
    // like the governance reads below.

    /// Create a project. Resolves to the persisted `Project` as a JSON object
    /// (`{ id, name, description, status, scope, created_at, updated_at }`). Rejects on an
    /// empty/overlong name or a name already used by an ACTIVE project (the API's 409).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn project_create(&self, name: String, description: Option<String>) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let project = core.project_create(&name, description).map_err(err)?;
            serde_json::to_string(&project).map_err(err)
        })
    }

    /// Rename / describe / archive / restore a project (`status`: `active` | `archived`;
    /// `description: ""` clears it). Resolves to the updated `Project` JSON. Rejects for the
    /// synthesized `default` project or an unknown id.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn project_update(
        &self,
        id: String,
        name: Option<String>,
        description: Option<String>,
        status: Option<String>,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let status = match status.as_deref() {
                Some(s) => Some(wicked_core::ProjectStatus::parse(s).map_err(err)?),
                None => None,
            };
            let patch = wicked_core::ProjectPatch {
                name,
                description,
                status,
            };
            let project = core.project_update(&id, patch).map_err(err)?;
            serde_json::to_string(&project).map_err(err)
        })
    }

    /// Every project on the store (all statuses — the caller filters), newest first, as a JSON
    /// array of `Project` objects. The synthesized `default` project is an API-layer concept and
    /// is NOT in this list.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn project_list(&self) -> AsyncTask<CoreTask> {
        let db_path = self.db_path.clone();
        task(move || {
            let store = wicked_apps_core::open_store_ro(Some(db_path.as_str())).map_err(err)?;
            let projects = wicked_core::list_projects(&store).map_err(err)?;
            serde_json::to_string(&projects).map_err(err)
        })
    }

    /// One project by id, as a JSON `Project` object — or the JSON literal `null` when unknown.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn project_get(&self, id: String) -> AsyncTask<CoreTask> {
        let db_path = self.db_path.clone();
        task(move || {
            let store = wicked_apps_core::open_store_ro(Some(db_path.as_str())).map_err(err)?;
            let project = wicked_core::get_project(&store, &id).map_err(err)?;
            serde_json::to_string(&project).map_err(err)
        })
    }

    /// The LIVE members of a project, oldest attach first, as a JSON array of `ProjectMember`
    /// objects (`{ id, project_id, member_kind, member_ref, meta, attached_at, attached_by }`).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn project_members(&self, project_id: String) -> AsyncTask<CoreTask> {
        let db_path = self.db_path.clone();
        task(move || {
            let store = wicked_apps_core::open_store_ro(Some(db_path.as_str())).map_err(err)?;
            let members = wicked_core::list_members(&store, &project_id).map_err(err)?;
            serde_json::to_string(&members).map_err(err)
        })
    }

    /// Attach a member (`memberKind` is the open `<product>.<noun>` grammar, e.g. `crew.run`,
    /// `interactive.doc`; `metaJson` is opaque JSON text; `attachedBy` ∈ studio|interactive|cli|api).
    /// Idempotent on `(project, kind, ref)`. Resolves to `{ "member": ProjectMember, "created":
    /// boolean }` — emit the membership.attached event only when `created` is true.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn project_member_attach(
        &self,
        project_id: String,
        member_kind: String,
        member_ref: String,
        meta_json: Option<String>,
        attached_by: Option<String>,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            // `meta` is opaque to the ENGINE, but the contract says it is JSON text — enforce
            // that here at the boundary so a malformed blob is refused rather than persisted
            // for a downstream consumer to choke on (Copilot, PR #246).
            if let Some(ref meta) = meta_json {
                serde_json::from_str::<serde_json::Value>(meta)
                    .map_err(|e| err(format!("metaJson is not valid JSON: {e}")))?;
            }
            let spec = wicked_core::MemberSpec {
                project_id,
                member_kind,
                member_ref,
                meta: meta_json,
                attached_by: attached_by.unwrap_or_else(|| "api".to_string()),
            };
            let (member, created) = core.project_attach_member(spec).map_err(err)?;
            serde_json::to_string(&serde_json::json!({
                "member": member,
                "created": created,
            }))
            .map_err(err)
        })
    }

    /// Detach a member. Resolves to `"true"` when a live membership was removed, `"false"` when
    /// no such live member exists on that project (the caller answers 404). Detaching never
    /// touches the member's own data (the run, the doc dir).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn project_member_detach(
        &self,
        project_id: String,
        member_id: String,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let removed = core
                .project_detach_member(&project_id, &member_id)
                .map_err(err)?;
            serde_json::to_string(&removed).map_err(err)
        })
    }

    /// The project ids holding a live membership for `(memberKind, memberRef)` — the reverse read
    /// (run → projects) the daemon uses to tag frames and synthesize the `default` project. JSON
    /// array of strings.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn member_projects(&self, member_kind: String, member_ref: String) -> AsyncTask<CoreTask> {
        let db_path = self.db_path.clone();
        task(move || {
            let store = wicked_apps_core::open_store_ro(Some(db_path.as_str())).map_err(err)?;
            let ids =
                wicked_core::member_projects(&store, &member_kind, &member_ref).map_err(err)?;
            serde_json::to_string(&ids).map_err(err)
        })
    }

    /// Durable interaction requests (DES-PROJECT-001 §5.3), newest first, optionally filtered by
    /// run and/or status (`open` | `answered` | `expired` | `cancelled`). JSON array of
    /// `{ id, session_id, kind, ord, reviewing_ord, prompt, status, answer, created_at,
    /// resolved_at }`. This is the durable truth the daemon's gate/elicitation caches demote to
    /// latency layers over — it survives a daemon restart because the actor wrote it in the same
    /// batch as the run's `awaiting_human` transition.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn interaction_requests(
        &self,
        session_id: Option<String>,
        status: Option<String>,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        let db_path = self.db_path.clone();
        task(move || {
            interaction_requests_json(&core, &db_path, session_id.as_deref(), status.as_deref())
        })
    }

    // ── Memory + knowledge (the foundation record, DES-PROJECT-001 §3.2) ────────
    // Thin wrappers over the actor's existing memory/knowledge commands, so the daemon can write
    // the project charter + probe a project's record without opening the stores itself (they are
    // single-writer sidecars the actor owns).

    /// Capture an episodic memory at `scope` (STRICT `kind:id[/kind:id...]` path; `""` = root —
    /// a malformed segment REJECTS rather than silently re-rooting). Resolves to `"ok"`.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn capture_memory(&self, content: String, scope: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            wicked_core::validate_scope_path(&scope).map_err(err)?;
            core.capture_memory(&content, &scope).map_err(err)?;
            Ok("ok".to_string())
        })
    }

    /// LIST memories within `scope`'s subtree (strict path; `""` = all), newest first, up to
    /// `limit`. JSON array of `{ content, score, tier }`. `listMemories("project:<id>", …).length
    /// > 0` is the cheap "does this project have a record?" probe (the ADR's memory.coverage).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn list_memories(&self, scope: String, limit: u32) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            wicked_core::validate_scope_path(&scope).map_err(err)?;
            let memories = core.list_memories(&scope, limit as usize).map_err(err)?;
            serde_json::to_string(&memories).map_err(err)
        })
    }

    /// Ingest a document (title + chunks) into the knowledge store. `chunksJson` is a JSON array
    /// of strings. Resolves to the ingested chunk count as a JSON number.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn ingest_knowledge(&self, title: String, chunks_json: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let chunks: Vec<String> = serde_json::from_str(&chunks_json)
                .map_err(|e| err(format!("chunksJson is not a JSON string array: {e}")))?;
            let n = core.ingest_knowledge(&title, chunks).map_err(err)?;
            serde_json::to_string(&n).map_err(err)
        })
    }

    /// Recall up to `k` knowledge chunks relevant to `query`. JSON array of
    /// `{ content, score, source }`.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn recall_knowledge(&self, query: String, k: u32) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let hits = core.recall_knowledge(&query, k as usize).map_err(err)?;
            serde_json::to_string(&hits).map_err(err)
        })
    }

    // ── Governance reads (crew#40) ──────────────────────────────────────────────
    // Each method opens a fresh READ-ONLY connection (open_store_ro) so it never
    // races with the single-writer actor. The actor continues to hold the one writable
    // handle; readonly connections are safe to open concurrently on SQLite WAL mode.

    /// All registered governance policies, as a JSON array of `Policy` objects.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn list_policies(&self) -> AsyncTask<CoreTask> {
        let db_path = self.db_path.clone();
        task(move || {
            use wicked_apps_core::{open_store_ro, FromNode, GraphRead, NodeKind};
            use wicked_estate_core::SymbolQuery;
            use wicked_governance::Policy;
            let store = open_store_ro(Some(db_path.as_str())).map_err(err)?;
            let query = SymbolQuery {
                kinds: vec![NodeKind::Other("policy".to_string())],
                ..Default::default()
            };
            let mut policies: Vec<Policy> = Vec::new();
            for node in store.find_symbols(&query).map_err(err)? {
                match Policy::from_node(&node) {
                    Ok(p) => policies.push(p),
                    Err(e) => eprintln!(
                        "wicked-core-ts: policy node '{}' failed to parse: {e}",
                        node.symbol
                    ),
                }
            }
            policies.sort_by(|a, b| a.id.cmp(&b.id));
            serde_json::to_string(&policies).map_err(err)
        })
    }

    /// All conformance rules on the store (Pattern + Policy types), as a JSON array of
    /// serialized `ConformanceRule` objects — severity-first (critical→info), then weight DESC
    /// within a band, then id. The rows carry the unified steering-rule model's fields
    /// (steering_type / applies_to / excludes / weight / effect / trigger / obligations /
    /// criteria / provenance / …) exactly as the model serializes them — default-valued steering
    /// fields are elided on the wire (absent steering_type ⇒ "architecture", absent weight ⇒ 1).
    ///
    /// Steering facets (the studio Steering surface's list):
    /// - `steeringType` filters on the rule's `steering_type` — one of architecture | development |
    ///   security | testing | operations | compliance | design-ux. A rule authored before the
    ///   field existed counts as `"architecture"` (the model's serde default); an unknown value
    ///   REJECTS (fails closed — a typo must not read as "no rules of that type").
    /// - `includeRetired: true` adds withdrawn rules (retire-not-delete: they still explain the
    ///   past decisions that cite them; recall/enforcement never returns them).
    ///
    /// Both omitted ⇒ the exact pre-0.7.5 behavior (every active rule).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn list_conformance_rules(
        &self,
        steering_type: Option<String>,
        include_retired: Option<bool>,
    ) -> AsyncTask<CoreTask> {
        let db_path = self.db_path.clone();
        task(move || {
            list_conformance_rules_json(
                &db_path,
                steering_type.as_deref(),
                include_retired.unwrap_or(false),
            )
        })
    }

    /// The doctrine RuleSet parents (AW-13 grouping) as a JSON array of
    /// `{ domain, rule_ids, rule_count }` rows, domain-sorted. The array length is the wiki
    /// meta's `ruleset_count` (crew's `countRuleSets` resolved `null` on engine builds without
    /// this binding — "cannot count" must never impersonate "0"); the rows carry `Contains`
    /// membership so grouping renders without a second round-trip. Membership is the store's
    /// edges verbatim — a retired rule stays listed in its RuleSet (grouping is doc structure,
    /// not enforcement). Read-only connection; never blocks the single-writer actor.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn list_rule_sets(&self) -> AsyncTask<CoreTask> {
        let db_path = self.db_path.clone();
        task(move || list_rule_sets_json(&db_path))
    }

    /// All conformance claims (governance decisions) on the store, as a JSON array.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn list_conformance_claims(&self) -> AsyncTask<CoreTask> {
        let db_path = self.db_path.clone();
        task(move || {
            use wicked_apps_core::{
                open_store_ro, ConformanceClaim, GraphRead, NodeKind, CONFORMANCE_CLAIM,
            };
            use wicked_estate_core::SymbolQuery;
            use wicked_governance::claim_from_node;
            let store = open_store_ro(Some(db_path.as_str())).map_err(err)?;
            let query = SymbolQuery {
                kinds: vec![NodeKind::Other(CONFORMANCE_CLAIM.to_string())],
                ..Default::default()
            };
            let mut claims: Vec<ConformanceClaim> = Vec::new();
            for node in store.find_symbols(&query).map_err(err)? {
                match claim_from_node(&node) {
                    Ok(c) => claims.push(c),
                    Err(e) => eprintln!(
                        "wicked-core-ts: claim node '{}' failed to parse: {e}",
                        node.symbol
                    ),
                }
            }
            serde_json::to_string(&claims).map_err(err)
        })
    }

    /// The AW-23 / arch-R23 population/connection scoreboard — the wiki-health report that tells
    /// a POPULATED rule corpus from an ingested-once-and-decaying one: rule counts, typing
    /// coverage, connection (ref-resolution) coverage, enforcement evidence, recall volume.
    /// Resolves to the SAME JSON `wicked-core rules scoreboard --json` emits (a pretty-printed
    /// `Scoreboard` object) — one report shape for CLI operators and crew/studio consumers alike.
    ///
    /// `docsDir` mirrors the CLI's `--dir`: typing coverage is doc-side (`enforcement_class`
    /// lives in frontmatter, never on the rule node), so it needs the SAME docs root
    /// `rules ingest --dir` used; omit it and the report says `typing.available: false`,
    /// honestly, in-band — never a fake 0% or 100%. `ambiguityCap` mirrors `--ambiguity-cap`
    /// (default 5; must be ≥ 1 — fails closed on 0, like the CLI). Strictly a REPORT over a
    /// read-only connection: it never blocks the single-writer actor, and residue gating stays
    /// `rules drift`'s job.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn governance_scoreboard(
        &self,
        docs_dir: Option<String>,
        ambiguity_cap: Option<u32>,
    ) -> AsyncTask<CoreTask> {
        let db_path = self.db_path.clone();
        task(move || {
            let cap = match ambiguity_cap {
                None => wicked_governance::DEFAULT_AMBIGUITY_CAP,
                Some(0) => return Err(err("ambiguityCap must be a positive integer, got 0")),
                Some(n) => n as usize,
            };
            scoreboard_json(&db_path, docs_dir.as_deref(), cap)
        })
    }

    /// Read the review minimum for a project or omit `projectId` for the installation.
    /// Resolves to JSON with `required`, `sequence` and `effectiveRequired`.
    #[napi(
        ts_args_type = "projectId?: string",
        ts_return_type = "Promise<string>"
    )]
    pub fn review_minimum(&self, project_id: JsUnknown) -> napi::Result<AsyncTask<CoreTask>> {
        let project_id = review_minimum_project(project_id)?;
        let core = self.inner.clone();
        Ok(task(move || {
            let view = core.review_minimum(project_id.as_deref()).map_err(err)?;
            serde_json::to_string(&view).map_err(err)
        }))
    }

    /// Save a review minimum using the sequence returned by `reviewMinimum`.
    /// The host must authorize the administrator and supply their `actorId`.
    /// Returns the updated view as JSON. A stale sequence rejects with `REVIEW_POLICY_STALE`.
    #[napi(
        ts_args_type = "required: boolean, expectedSequence: number, actorId: string, projectId?: string",
        ts_return_type = "Promise<string>"
    )]
    pub fn set_review_minimum(
        &self,
        required: bool,
        expected_sequence: f64,
        actor_id: String,
        project_id: JsUnknown,
    ) -> napi::Result<AsyncTask<CoreTask>> {
        let project_id = review_minimum_project(project_id)?;
        let core = self.inner.clone();
        Ok(task(move || {
            let view = core
                .set_review_minimum(
                    required,
                    review_policy_sequence(expected_sequence)?,
                    &actor_id,
                    project_id.as_deref(),
                )
                .map_err(err)?;
            serde_json::to_string(&view).map_err(err)
        }))
    }

    /// Check the run's review against the exact Git tree ready for delivery.
    /// Resolves to JSON with `tree` and booleans `required`, `independentlyReviewed`,
    /// `approvalRequired`, `bypassEnabled` and `blocked`. This check never approves delivery.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn delivery_review(&self, run_id: String, tree: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let view = core.delivery_review(&run_id, &tree).map_err(err)?;
            serde_json::to_string(&view).map_err(err)
        })
    }

    /// Read the installation's human approval requirement for delivery without another agent's review.
    /// Resolves to JSON with `required` and `sequence`.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn delivery_approval(&self) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let view = core.delivery_approval().map_err(err)?;
            serde_json::to_string(&view).map_err(err)
        })
    }

    /// Save the installation's delivery approval requirement using the sequence from `deliveryApproval`.
    /// The host must authorize the administrator and supply their `actorId`.
    /// Returns the updated view as JSON. A stale sequence rejects with `REVIEW_POLICY_STALE`.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn set_delivery_approval(
        &self,
        required: bool,
        expected_sequence: f64,
        actor_id: String,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let view = core
                .set_delivery_approval(
                    required,
                    review_policy_sequence(expected_sequence)?,
                    &actor_id,
                )
                .map_err(err)?;
            serde_json::to_string(&view).map_err(err)
        })
    }

    // ── Governance writes (crew#42) ─────────────────────────────────────────────

    /// Upsert a governance policy. `policy_json` is a JSON-serialized `Policy` object
    /// (fields: id, kind, applies_to, effect, trigger, severity, criteria, rule, obligations).
    /// Validates server-side (fails closed on deny_unknown_fields + required fields). Idempotent
    /// on stable id — calling twice with the same id and payload is a no-op.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn upsert_policy(&self, policy_json: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            core.upsert_policy(policy_json).map_err(err)?;
            Ok(String::new())
        })
    }

    /// Upsert a conformance rule. `rule_json` is a JSON-serialized `ConformanceRule` object
    /// (fields: id, rule_type, statement, severity, confidence, targets, provenance — plus the
    /// unified steering-rule fields: steering_type, applies_to, excludes, weight, and the
    /// optional effect / trigger / obligations / criteria; a rule without `effect` stays
    /// recall-only). The JSON passes through un-projected — the model's own serde is the wire
    /// contract, so new steering fields ride this binding without a rebuild. Provenance is
    /// first-class for UI/chat-authored rules too (`provenance.source: "ui" | "chat"`), not just
    /// doc-ingested `path@sha#id` rows. Validates server-side (INV-C1/C2/C4). Idempotent on
    /// stable id.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn upsert_conformance_rule(&self, rule_json: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            core.upsert_conformance_rule(rule_json).map_err(err)?;
            Ok(String::new())
        })
    }

    /// STEERING batch import (the unified steering-rule model). `batch_json` is a JSON
    /// `{ default_type: string | null, entries: [...] }` document where each entry is either a
    /// frontmattered markdown doc (`{ kind: "doc", name?, content }` — parsed by the SAME
    /// MarkdownAdapter/normalize path `rules ingest --dir` runs, provenance `path@sha#id` refs
    /// included) or a ready rule object (`{ kind: "rule", rule }` — the rule JSON passes to the
    /// upsert path un-projected, so new model fields ride through without a rebuild).
    /// `default_type` is applied as the `steering_type` of every rule whose entry omits one; a
    /// rule that names its own type keeps it.
    ///
    /// Fail-closed PER ENTRY: a bad entry (unparseable doc, invalid rule, INV violation,
    /// duplicate id within the batch) rejects ALONE with its reason — the rest still land; only
    /// a malformed batch envelope rejects the whole call. Every write goes through the
    /// single-writer actor (validate + `register_rule`). Resolves to a JSON array of per-entry
    /// results, batch order: `{ index, name?, status: "imported" | "rejected", ids?, error? }`
    /// (`ids` = the rule ids the entry minted — a doc can mint several; a rejected entry mints
    /// none). This binding is also crew's PRESENCE SENTINEL for the whole steering seam
    /// (`steeringSupported()`): it ships with the unified model, so its existence tells crew the
    /// engine round-trips the steering fields instead of silently dropping them.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn steering_import(&self, batch_json: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || steering_import_json(&core, &batch_json))
    }

    /// What this host can contain, known before any run (core#678 item 1 — the boot probe,
    /// cached), as a JSON object: `{ platform, armed, tool: "sandbox-exec"|"bwrap"|null,
    /// reason: "no_launcher"|"cannot_arm"|null, reasonText, unsandboxedOptIn,
    /// verifyFloor: "contained"|"uncontained"|"refused" }`. `refused` means every check-running
    /// verify floor on this host will deny (no OS write boundary and no
    /// `WICKED_REPO_CHECKS_UNSANDBOXED=1`): crew's diagnostics and studio say so before a run.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn host_boundary(&self) -> AsyncTask<CoreTask> {
        task(move || serde_json::to_string(&wicked_core::host_boundary()).map_err(err))
    }

    /// (core#1122) What the repo-checks floor holds on disk, as a JSON object: `{ path, bytes,
    /// totalCapBytes, repoCapBytes, idleTtlSecs, freeDisk, repos: [{ name, bytes, leaves }], logs:
    /// { path, bytes, capBytes } }` (or `{ error }` with no worker home). `path` is the floor build
    /// cache (`<worker home>/repo-checks`), `repos` largest first. (core#1138) `freeDisk: {
    /// floorPct, floorMinBytes, volumeBytes, freeBytes, floorBytes, effectiveCapBytes,
    /// shortfallBytes, note }` is the cache volume's free-disk floor (measured fields `null` when
    /// unreadable); `shortfallBytes > 0` means free disk is below the floor, and `note` names the
    /// floor cache as the consumer. For crew's diagnostics and the Nerve Center's disk row;
    /// read-only, but it walks the cache, so call it on demand.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn floor_cache_usage() -> AsyncTask<CoreTask> {
        task(move || serde_json::to_string(&wicked_core::floor_cache_usage()).map_err(err))
    }

    /// (crew#1493) The repository's own checks on a finished run's REBASED tree, before crew
    /// re-delivers its pull request: the verify floor the deliver re-verify runs, on a clean checkout
    /// of exactly the tree `workdir`'s `HEAD` commit holds (a container floor checks that tree, never
    /// a re-snapshot), held to it afterwards, measured against `baseCommit` (the full id of a commit
    /// object, an ancestor of `HEAD`: the base the branch was rebased onto; a failure the floor can
    /// attribute to that base is excluded, an inseparable one still denies). It runs the repo's checks
    /// as the engine floor resolves them: a current base build guide takes precedence over detected
    /// tests in the directories it covers (a guide with only a lint check runs lint only); elsewhere
    /// the full test command runs where one exists, under the recheck's own floor id. Which checks
    /// ran, and where each came from, is `report.checks[].name` / `.source` (the build guide's or the
    /// detected one's): show that, not a bare pass. `workdir` is a worktree of the registered repository at
    /// `repoRoot`. Resolves to a JSON `{ head, tree, base, passed, checksRun, report }` (`head` is the
    /// commit id to push, `report` the floor's `RepoChecksReport`); rejects when the inputs do not name
    /// that shape. `passed` is false when the floor refuses (no OS write boundary, a checkout that
    /// could not be made, a short disk) or ran no check but provisioning. Runs for the floor's
    /// duration (minutes); writes nothing to the run's record.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn check_run_tree(
        run_id: String,
        workdir: String,
        repo_root: String,
        base_commit: String,
    ) -> AsyncTask<CoreTask> {
        task(move || {
            let r = wicked_core::check_run_tree(
                &run_id,
                std::path::Path::new(&workdir),
                std::path::Path::new(&repo_root),
                &base_commit,
            )
            .map_err(err)?;
            serde_json::to_string(&r).map_err(err)
        })
    }

    /// Run editor conformance in the engine's review harness jail. Request JSON:
    /// `{ "packRoot": string, "timeoutS"?: integer }`, with no unknown fields. `packRoot` must
    /// be an absolute existing directory (canonicalized); `timeoutS` must be 1..=900 and defaults
    /// to 900 seconds. Resolves to JSON `{ "record": ConformanceRecord, "report": <parsed raw
    /// report or null> }`. Only invalid requests reject; host failures resolve to refused records,
    /// including `engine_refused` for hidden secret directories or skills resolution failures and
    /// `unjailed_host` when no OS jail is available. The pack is read-only to the harness; only a
    /// private temp directory is writable. Crew's install gate calls this; it never runs the harness
    /// unjailed.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn run_editor_conformance(request_json: String) -> AsyncTask<CoreTask> {
        task(move || wicked_core::run_editor_conformance(&request_json).map_err(err))
    }

    /// (core#1708) Shut install-time conformance down for this process, for a host on its way out:
    /// every `runEditorConformance` call in flight is stopped (a running harness is killed with
    /// its jailed process group within one 50 ms poll, and the call resolves to a refused record),
    /// and every later call is refused before it starts. Synchronous, off the worker pool: it waits
    /// at most 5 seconds for the calls in flight to end, so a host may exit once it returns.
    /// Returns JSON `{ "stopped": number, "settled": boolean }`: the calls that were in flight, and
    /// whether all of them had ended by then.
    #[napi]
    pub fn shutdown_editor_conformance() -> String {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let stopped = wicked_core::shut_down_install_harnesses();
        let settled = wicked_core::install_harnesses_settled(deadline);
        serde_json::json!({ "stopped": stopped, "settled": settled }).to_string()
    }

    /// Governance rules eval — run an eval corpus through the REAL SELECT→DECIDE gate path and
    /// score every sample (the engine seam behind crew's `POST /api/v1/testing/evals/run`).
    /// `args_json` is `{ type?, corpus?, knowledgeDb?, memoryDb?, dbPath }` (camelCase keys are the PINNED
    /// binding contract): `type` slices the corpus to one of the 7 steering types; `corpus`
    /// names an estate knowledge scope (`evals:<name>` — a corpus landed by
    /// [`Core::governance_corpus_import`]) or, omitted, selects the compiled-in default corpus;
    /// `knowledgeDb` powers embedding gap hints (absent/unusable ⇒ the report carries
    /// `degraded: "facet-only"` — an honest downgrade to keyword hints, never fabricated
    /// similarity); `memoryDb` (core#397) is the estate memory store the memory axis recalls from,
    /// opened READ-ONLY (absent ⇒ the report's `memory` is `null`, and a sample that declares
    /// memories rejects the run); `dbPath` is the rules store, opened READ-ONLY — this call never
    /// goes through the single-writer actor and never writes any store.
    ///
    /// Resolves to the `EvalReport` JSON exactly as the engine serializes it (snake_case — crew
    /// passes it through verbatim as the pinned wire contract):
    /// `{ results: [{ sample: { id, description, kind, steering_type }, expected: "deny"|"allow",
    /// fired: [rule-id…], verdict: "caught"|"gap"|"false_positive", nearest_rules? }],
    /// summary: { total, caught, gaps, false_positives }, degraded: "facet-only"|null,
    /// rule_coverage: { exercised, unexercised: [{ rule_id, steering_type }], recall_only,
    /// per_type: { <steering-type>: { exercised, unexercised } } } }` — `rule_coverage` (core#394)
    /// partitions the decide-lane rules eligible for the run (narrowed to `type` when given) by
    /// whether any sample fired them; `recall_only` counts the effect-less rules the gate never
    /// fires (core#395 — zero decide-lane rules means the verdicts are the corpus split).
    /// (core#397) The MEMORY axis: each result carries `memory: { surfaced, missing,
    /// unexpected_surfaced, verdict } | null` (null when the sample declares no memories), and the
    /// report carries `memory: { summary: { total, caught, gaps, false_positives }, coverage } |
    /// null` (null when no `memoryDb` was given) — both ALWAYS present, never absent.
    ///
    /// Fail-closed: malformed args, an unknown steering type, a corpus name outside the
    /// `evals:` scope, or a missing store reject the Promise with the engine's reason — crew maps
    /// those to 400, and gates the whole route on this binding's PRESENCE (absent ⇒ 501).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn governance_evals(&self, args_json: String) -> AsyncTask<CoreTask> {
        task(move || wicked_core::governance_evals(&args_json).map_err(err))
    }

    /// Import an eval corpus into the estate knowledge store (the engine seam behind crew's
    /// `POST /api/v1/testing/corpora/import`). `args_json` is `{ name, samples, knowledgeDb? }`
    /// (camelCase keys are the PINNED binding contract): `samples` is an array of
    /// `{ id, description, kind: "good"|"bad", steering_type, signals: { phase?, tool?, files?,
    /// content? } }` — validated fail-closed as a whole corpus (blank/duplicate ids, unknown
    /// steering types reject the batch) and landed under scope `evals:<name>`, one chunk per
    /// sample, id-keyed (re-import upserts in place) WITH embeddings via the same
    /// `KnowledgeEngine` path the rules fan-out uses. `knowledgeDb` defaults to the operator's
    /// `~/.wicked-estate/knowledge.db`, and that path is refused while a Postgres team store is set
    /// (`WICKED_STORE_URL` or `WICKED_KNOWLEDGE_DB`); tests must always pass a temp path.
    ///
    /// Resolves to the `ImportReceipt` JSON `{ imported, scope: "evals:<name>", embedded }` —
    /// `embedded` is VERIFIED against the durable store after the write handle drops, not
    /// asserted. Fail-closed on malformed args (crew maps that to 400; route presence-gates on
    /// this binding like [`Core::governance_evals`] — absent ⇒ 501).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn governance_corpus_import(&self, args_json: String) -> AsyncTask<CoreTask> {
        task(move || wicked_core::governance_corpus_import(&args_json).map_err(err))
    }

    /// Withdraw a governance policy from enforcement (FINDING-038 — governance state was otherwise
    /// append-only, so a mis-authored policy denied forever).
    ///
    /// Retire, not delete: the node stays readable so a past decision citing this id can still be
    /// explained, but SELECT stops returning it, so it can never decide another gate.
    ///
    /// Resolves to a JSON-encoded boolean: the four characters `true` if a policy with that id
    /// existed, the five characters `false` if none did. Like every method here it hands JS a
    /// `Promise<string>` carrying JSON, so it must be `JSON.parse`d — a bare truthiness test
    /// passes on BOTH values and would read a miss as a hit, losing exactly the 200-vs-404
    /// distinction this return value exists to carry.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn retire_policy(&self, id: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let found = core.retire_policy(&id).map_err(err)?;
            serde_json::to_string(&found).map_err(err)
        })
    }

    /// Archive (or unarchive) a TERMINAL run (crew#265) — a write-off, not a delete: the run and
    /// its artifacts stay fully readable, but default run listings exclude it. Resolves to a
    /// JSON-encoded boolean (`true` = session existed, `false` = unknown id → answer 404); REJECTS
    /// when the run is non-terminal (the caller answers 409 — write-off is for finished history
    /// only). Parse the reply; a bare truthiness test reads a miss as a hit.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn archive_run(
        &self,
        run_id: String,
        archived: bool,
        note: Option<String>,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let found = core.archive_run(&run_id, archived, note).map_err(err)?;
            serde_json::to_string(&found).map_err(err)
        })
    }

    /// Withdraw a conformance rule from recall. Same retire-not-delete contract as
    /// [`Core::retire_policy`], and the same JSON-encoded `true`/`false` reply that must be
    /// parsed rather than tested for truthiness.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn retire_conformance_rule(&self, id: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let found = core.retire_conformance_rule(&id).map_err(err)?;
            serde_json::to_string(&found).map_err(err)
        })
    }

    /// Register (or replace) a workflow definition in the actor's runtime registry. `json` is a
    /// JSON-serialised `WorkflowDef` object (fields: id, description, phases — see the wicked-core
    /// workflow schema). Validates server-side (id + ≥1 phase required); rejects invalid JSON or a
    /// structurally invalid def. Returns the registered workflow id. Idempotent on id — calling
    /// twice replaces the first registration. The def is immediately visible to the next `launchRun`
    /// call; no process restart required.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn register_workflow(&self, json: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || core.register_workflow(json).map_err(err))
    }

    /// (core#677) Vault a deterministic validator the host authored — `criterion` and a POSIX
    /// shell `script` that exits 0 iff it holds — UNAPPROVED, resolving to its content-addressed
    /// pin. Rejects `bad_request: …` on an empty criterion/script or a script the run-time
    /// backstop refuses. Approve it with `approveValidator`; a def pins the APPROVED pin.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn vault_validator(&self, criterion: String, script: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || core.vault_validator(criterion, script).map_err(err))
    }

    /// (core#677) Approve a vaulted validator (the audited step) and resolve to the APPROVED pin
    /// a workflow def's `validator_pin` names. Rejects `not_found: …` on an unknown pin. A def
    /// pinning an unapproved or unvaulted pin still fails its launch at plan time.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn approve_validator(&self, pin: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || core.approve_validator(pin).map_err(err))
    }

    /// Recall which conformance rules apply to the given `query_json` (a JSON-serialized
    /// `RuleQuery` — fields: language, layer, framework, severity, rule_type, steering_type;
    /// all optional).
    /// An empty or whitespace `query_json` is treated as an all-rules query (no facet filters).
    /// Opens a read-only connection — does not block the single-writer actor. Returns a JSON
    /// array of `ConformanceRule` objects, severity-first then id.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn recall_rules_preview(&self, query_json: String) -> AsyncTask<CoreTask> {
        let db_path = self.db_path.clone();
        task(move || {
            use wicked_apps_core::open_store_ro;
            use wicked_governance::{recall_rules, RuleQuery};
            let store = open_store_ro(Some(db_path.as_str())).map_err(err)?;
            let query: RuleQuery = if query_json.trim().is_empty() {
                RuleQuery::default()
            } else {
                serde_json::from_str(&query_json).map_err(err)?
            };
            let rules = recall_rules(&store, &query).map_err(err)?;
            serde_json::to_string(&rules).map_err(err)
        })
    }

    /// (DC-S1, DES-decision-capture §4.2.2 / §4.7) "Considered · set aside": the ONE
    /// implementation of project matching crew reads (no second read transport). `query_json` is a
    /// JSON `RuleQuery` (language, layer, framework, severity, rule_type, steering_type, and
    /// `projects`: the asking run's or chat's projects); empty = no facet filters and no projects.
    /// Resolves to `{ in_force: ConformanceRule[], set_aside: [{ id, statement, reason:
    /// "out_of_scope"|"replaced"|"retired" }] }`. Read-only connection — never blocks the actor.
    /// Crew probes for this method before sending a query with `projects` (an older engine's
    /// `RuleQuery` rejects the field).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn consider_rules(&self, query_json: String) -> AsyncTask<CoreTask> {
        let db_path = self.db_path.clone();
        task(move || consider_rules_at(&db_path, &query_json).map_err(err))
    }

    /// Judge and record ONE brokered MCP call (DES-MCP-TOOLS-001 §6 step 3; crew's broker calls
    /// this before it invokes anything). `request_json` is `{ token, call: { server, tool, args?,
    /// annotations?, classOverride?, registered, kind?, carrier? } }` — `token` is the worker's
    /// `WICKED_MCP_TOKEN`, the rest is the broker's registry resolution. Resolves to the verdict
    /// JSON `{ decision: "allow"|"ask"|"deny", subject, class, ruleIds, obligations, reason?,
    /// remedy?, claimId, unit: { runId, ord, attempt, phase, seat } }`; the decision is already
    /// recorded in the unit's decisions log. Rejects with `invalid_token: …`, `bad_request: …` or
    /// `guard_error: …` — every rejection is a refusal (a `guard_error` means the call could not be
    /// recorded, D-3: fail closed). Static: the token registry is process-global, so the broker
    /// needs no `Core` handle.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn evaluate_mcp_call(request_json: String) -> AsyncTask<CoreTask> {
        task(move || wicked_core::evaluate_mcp_call_json(&request_json).map_err(err))
    }

    /// (core#669, DES-MCP-TOOLS-001 decision 2) Record that a brokered REST call left its pinned
    /// host (crew's broker calls this on `RestBoundaryError`, after `evaluateMcpCall` allowed it).
    /// `request_json` is `{ token, subject, reason }`; appends a unit-FATAL deny claim under rule
    /// `engine:mcp-rest-boundary` (not the advisory `mcp-deny:` class) and resolves to
    /// `{ claimId }`. Rejects with `invalid_token: …`, `bad_request: …` or `guard_error: …` — the
    /// broker then refuses the call with `guard_error` (D-3). Static, like `evaluateMcpCall`.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn record_mcp_boundary_escape(request_json: String) -> AsyncTask<CoreTask> {
        task(move || wicked_core::record_mcp_boundary_escape_json(&request_json).map_err(err))
    }

    /// The unit's visible MCP tool list (DES-MCP-TOOLS-001 §8 `GET /mcp/tools?token=`; slice S4,
    /// the garden shim's `list`). `request_json` is `{ token, calls: [{ server, tool, annotations?,
    /// classOverride?, registered, kind? }] }` — the worker's `WICKED_MCP_TOKEN` and the registry's
    /// tools. Each is judged for the token's unit with the SAME evaluation `evaluateMcpCall` runs,
    /// with no arguments, and NOTHING is recorded; a certain deny is left out. Resolves to
    /// `{ unit: { runId, ord, attempt, phase, seat }, tools: [{ subject, class, decision:
    /// "allow"|"ask", ruleIds, reason? }] }`. Rejects with `invalid_token: …`, `bad_request: …` or
    /// `guard_error: …`. Static, like `evaluateMcpCall`.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn list_mcp_tools(request_json: String) -> AsyncTask<CoreTask> {
        task(move || wicked_core::list_mcp_tools_json(&request_json).map_err(err))
    }

    /// (DES-RULE-CHECK-001, S1) Which in-force rules a job is checked against. `args_json` is `{ rules:
    /// [ConformanceRule…], job: { workflow?, repoRoot? (absolute path), steps?: [{ tokens, kind? }], kinds?,
    /// project?, languages?, frameworks?, layers?, diff? } }`; resolves to `{ matches: [{ rule_id,
    /// status: "applies"|"may_apply"|"not_applicable", facts:
    /// [{ kind, detail }] }] }`: one match per rule, none dropped, in reading order. "not_applicable" is only ever a
    /// recorded fact (no step of the job selects it, with the gate's literal tokens; tool tokens the MCP and editor gates
    /// judge per call; another project; a facet or trigger the
    /// job's diff does not meet; a shipped pack does not fit the workflow and repoRoot's manifests);
    /// an unknown fact decides nothing. No store, no model. wicked-core#1703: `repoRoot` is an absolute path.
    /// Rejects with
    /// `bad_request: …`. Static, like `evaluateMcpCall`.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn match_rules(args_json: String) -> AsyncTask<CoreTask> {
        task(move || wicked_core::match_rules_json(&args_json).map_err(err))
    }

    /// (crew#1337) Judge ONE brokered MCP call for the token's unit with the SAME evaluation
    /// `evaluateMcpCall` runs, WITH its arguments (an argument-triggered rule fires), and record
    /// NOTHING. `request_json` is `{ token, call: { server, tool, args?, annotations?,
    /// classOverride?, registered, kind?, carrier? } }`; resolves to the verdict `evaluateMcpCall`
    /// answers (`{ decision: "allow"|"ask"|"deny", subject, class, ruleIds, obligations, reason?,
    /// remedy?, claimId, unit, firstUseOnly? }`). crew's data gate judges a live source's call with
    /// it. Rejects with `invalid_token: …`, `bad_request: …` or `guard_error: …`. Static, like
    /// `evaluateMcpCall`.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn judge_mcp_call(request_json: String) -> AsyncTask<CoreTask> {
        task(move || wicked_core::judge_mcp_call_json(&request_json).map_err(err))
    }

    /// (core#1018) The estate relay's scope for a token: crew's broker relays a container seat's
    /// `mcp:estate/<tool>` calls to the host's estate and scopes them by this. `request_json` is
    /// `{ token }` — the worker's `WICKED_MCP_TOKEN`. Resolves to `{ unit: { runId, ord, attempt,
    /// phase, seat }, projectId, repoId, codeGraphDb }` (each scope field `null` when the run has
    /// none), as the carrier bound them; nothing is judged or recorded. Rejects with
    /// `invalid_token: …` or `bad_request: …`. Static, like `evaluateMcpCall`.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn resolve_estate_scope(request_json: String) -> AsyncTask<CoreTask> {
        task(move || wicked_core::resolve_estate_scope_json(&request_json).map_err(err))
    }

    /// The MCP policy PREVIEW (DES-MCP-TOOLS-001 §4.7, §8 `POST /mcp/policies/preview`; slice
    /// S6): judge each call for each synthetic unit cell with the SAME evaluation
    /// `evaluateMcpCall` runs, over this Core's policy store, and record NOTHING. `request_json`
    /// is `{ calls: [{ server, tool, args?, annotations?, classOverride?, registered, kind? }],
    /// cells: [{ role: "creator"|"evaluator"|"recon", seat, mode: "ask"|"balanced"|"autonomous",
    /// phaseId? }] }`. Resolves to `[{ subject, cells: [{ role, seat, mode, phaseId?, decision,
    /// class, ruleIds, obligations, reason? }] }]`. Rejects with `bad_request: …` or
    /// `guard_error: …`.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn preview_mcp_calls(&self, request_json: String) -> AsyncTask<CoreTask> {
        let db_path = self.db_path.clone();
        task(move || wicked_core::preview_mcp_calls_json(&db_path, &request_json).map_err(err))
    }

    /// (EP-K1, DES-artifact-editor-plugins §6.2) Decide an artifact editor's permissions over this
    /// Core's policy store, recording nothing. `request_json` is `{ editorId, version, sha256 (the
    /// full 64-hex sha256 of the entry file), permissions: [...], project?, firstParty? }` —
    /// `firstParty: true` only when the hash is the one studio's bundle ships for a `wicked-*` id.
    /// Resolves to `{ editorId, version, sha256, project, firstParty, grants: [{ permission,
    /// decision: "allow"|"ask"|"deny", ruleIds, token }] }` — `token` is the ledger entry an
    /// operator's "allow" adds to `EDITOR-GRANTS.excludes`. Deny dominates. Rejects with
    /// `bad_request: …` or `guard_error: …` (an unseeded store fails closed).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn evaluate_editor_grants(&self, request_json: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        let db_path = self.db_path.clone();
        task(move || {
            // The store actor opens the db and seeds the editor-defaults pack at boot; a ping the
            // actor acks proves both happened, so a call made right after construction never
            // reads a store that is not there yet (Copilot on #704).
            core.ping();
            wicked_core::evaluate_editor_grants_json(&db_path, &request_json).map_err(err)
        })
    }

    /// The ONE MCP tool class derivation (D-4): `annotations_json` is the tool's `tools/list`
    /// annotations object (or `null`), `class_override` an operator override (`read` | `write` |
    /// `destructive`). Returns the class; a tool with no annotations is `write`.
    #[napi]
    pub fn mcp_tool_class(
        annotations_json: Option<String>,
        class_override: Option<String>,
    ) -> napi::Result<String> {
        let annotations: Option<wicked_core::McpAnnotations> = match annotations_json.as_deref() {
            None => None,
            Some(j) => serde_json::from_str(j).map_err(err)?,
        };
        let over: Option<wicked_core::McpClass> = match class_override.as_deref() {
            None => None,
            Some(c) => Some(
                serde_json::from_value(serde_json::Value::String(c.to_string())).map_err(err)?,
            ),
        };
        let class = wicked_core::mcp_tool_class(annotations.as_ref(), over);
        Ok(serde_json::to_value(class)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default())
    }

    /// The broker's OUTPUT decision for one brokered MCP call (DES-MCP-TOOLS-001 §6 step 8; crew's
    /// broker calls this after the upstream answered and the result was scrubbed). `request_json`
    /// is `{ token, call: { server, tool, args?, annotations?, classOverride?, registered, kind?,
    /// carrier? }, raw }` — the same call `evaluateMcpCall` judged, plus `raw`, the scrubbed result
    /// text (the output decision reads `raw` in place of the args). Resolves to `{ decision:
    /// "allow"|"deny", subject, ruleIds, reason?, remedy?, claimId? }`; a deny withholds the result
    /// and is already recorded as an advisory `mcp-deny:` claim, an allow records nothing. Rejects
    /// with `invalid_token: …`, `bad_request: …` or `guard_error: …` — every rejection is a refusal
    /// (withhold the result).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn evaluate_mcp_output(request_json: String) -> AsyncTask<CoreTask> {
        task(move || wicked_core::evaluate_mcp_output_json(&request_json).map_err(err))
    }

    /// Front-half coverage gate report — JSON-serialized `CoverageReport`, or the JSON literal
    /// `null` when the store has no domain-model nodes yet. Opens a read-only connection so it
    /// never blocks the single-writer actor.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn get_coverage_report(&self) -> AsyncTask<CoreTask> {
        let db_path = self.db_path.clone();
        task(move || {
            use wicked_apps_core::open_store_ro;
            use wicked_governance::recompute_front_half_coverage;
            let store = open_store_ro(Some(db_path.as_str())).map_err(err)?;
            match recompute_front_half_coverage(&store) {
                Ok(report) => serde_json::to_string(&report).map_err(err),
                Err(e) => {
                    eprintln!("wicked-core-ts: getCoverageReport failed: {e}");
                    Ok("null".to_string())
                }
            }
        })
    }

    /// Coverage for ONE registered repo, computed over that repo's OWN code graph — not the daemon's
    /// bookkeeping store (FINDING-009). `get_coverage_report` above reads `self.db_path` (the daemon
    /// `core.db`), which holds run/governance nodes but none of a repo's domain/requirement nodes, so
    /// it reports a vacuous `coverage: 1.0` over an empty denominator and cannot name a repo. This
    /// resolves the repo from the registry, opens its `code_graph_db` (the engine-resolved path
    /// every consumer shares — `<daemon state home>/repo-graphs/<key>/estate.db`, never inside the
    /// checkout; see wicked-core's `code_graph.rs` ADR, core#406), and recomputes over it. The
    /// daemon's own store path is handed along so the repo graph resolves under THIS daemon's
    /// state home off the actor thread. An unknown `repo_ref` is an
    /// ERROR, never a silent vacuous report — the caller must name a real repo.
    /// Resolves to the coverage report as a JSON string (`ts_return_type` pins it — the crew adapter
    /// used to cast away an `unknown` here; #225 review).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn get_coverage_report_for_repo(&self, repo_ref: String) -> AsyncTask<CoreTask> {
        let db_path = self.db_path.clone();
        task(move || {
            use wicked_apps_core::open_store_ro;
            let daemon = open_store_ro(Some(db_path.as_str())).map_err(err)?;
            // The resolve-repo → open-its-store → recompute logic lives in wicked-core so it is
            // unit-testable there (this napi layer stays thin glue). An unknown repo errors.
            let report =
                wicked_core::coverage_report_for_repo(&daemon, &db_path, &repo_ref).map_err(err)?;
            serde_json::to_string(&report).map_err(err)
        })
    }

    /// Re-index ONE registered repo's CHECKOUT (what is on disk now) into its existing code graph,
    /// under the launch indexer's lock, so it is never a second writer beside a launch's D8 base index
    /// (crew's repo watcher, wicked-core#1230). The same command onboarding's index step runs. Resolves
    /// to a JSON string `{ "outcome": "indexed" | "no-graph" | "held", "heldBy": string[], "ms": number }`:
    /// `no-graph` = onboarding never built one; `held` = runs on the repo hold the graph (planning,
    /// distributing, executing, or a domain mapping not ended; `heldBy`, read under the lock), nothing written. An unknown `repo_ref`, or an indexer
    /// that fails or exceeds its bound, REJECTS with the reason. The graph it leaves is no run's base.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn index_repo_graph(&self, repo_ref: String) -> AsyncTask<CoreTask> {
        let db_path = self.db_path.clone();
        task(move || {
            let started = std::time::Instant::now();
            let (outcome, held) =
                match wicked_core::index_repo_checkout(&db_path, &repo_ref).map_err(err)? {
                    wicked_core::CheckoutIndex::Indexed => ("indexed", Vec::new()),
                    wicked_core::CheckoutIndex::NoGraph => ("no-graph", Vec::new()),
                    wicked_core::CheckoutIndex::Held(runs) => ("held", runs),
                };
            serde_json::to_string(&serde_json::json!({
                "outcome": outcome,
                "heldBy": held,
                "ms": started.elapsed().as_millis() as u64,
            }))
            .map_err(err)
        })
    }

    /// (wicked-crew#1481) How long one `wicked-estate index` of `tree` may run: THE index budget
    /// (`max(120 s, files × 0.30 s) × 1.15`, `wicked_core::index_budget`), sized from the files
    /// `git ls-files` lists for the tree (a walk when git cannot list it). The same budget the
    /// engine bounds its own indexes with; crew's project-graph refresh reads it here, so no second
    /// copy of the formula exists. Resolves to a JSON string `{ "trackedFiles": number, "counted":
    /// "git" | "walk", "budgetMs": number }`. Never rejects: a tree that cannot be read counts 0
    /// files (the floor).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn index_budget(&self, tree: String) -> AsyncTask<CoreTask> {
        task(move || index_budget_json(&tree))
    }

    /// ONE registered repo's requirements graph, read from that repo's OWN estate store (the source
    /// of truth `domain-graph` persists into; never a file in the checkout), with its coverage label
    /// recomputed from the store's own counts, naming the minimum its build recorded, if any (core#1924
    /// removed the configured one); `target` is always null. Resolves to a JSON
    /// string `{ "graph": <domain-model document | null>, "coverage": {...}, "build": { generation,
    /// coverage } | null, "rows": { <domain>: { <REQ-NNN>: { real, uncounted: null | "structural" |
    /// "not_product" | "unindexed" } } } | null, "satisfied_by": { <domain>: { <REQ-NNN>:
    /// [{ symbol, name, file, kind, confidence }] } } | null }`: `graph` is the last build (null until
    /// a build is stored), `coverage` the store now, `build` the label that build persisted,
    /// `rows` the engine's verdict on each listed row that recorded its unit (same pass as `coverage`),
    /// and `satisfied_by` each listed requirement's live code links, sorted by symbol, with an empty
    /// list when no target remains and null until built. An unknown `repo_ref` REJECTS. A J6 v3
    /// model (`graph.metadata.schema_version` "1.2.0") is returned as its build wrote it: `coverage`
    /// is its `metadata.accounting`, `rows` and `target` are null, and each `satisfied_by` link
    /// carries the `lines` (`[from, to]`) of its located statements, absent when none is located.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn get_requirements_graph_for_repo(&self, repo_ref: String) -> AsyncTask<CoreTask> {
        let db_path = self.db_path.clone();
        task(move || {
            use wicked_apps_core::open_store_ro;
            let daemon = open_store_ro(Some(db_path.as_str())).map_err(err)?;
            let doc = wicked_core::requirements_graph_for_repo(&daemon, &db_path, &repo_ref)
                .map_err(err)?;
            serde_json::to_string(&doc).map_err(err)
        })
    }

    /// (J6 v3) A person's ruling on the domain model of ONE registered repo: Confirm or Reject on an
    /// open statement or an unaccounted target, then the model is rebuilt (0 model calls).
    /// `request` is JSON `{ statement?: string, target?: string, expect_key?: string,
    /// expect_target_hash: string, action: "confirm" | "reject", note?: string, by: string }`
    /// (exactly one of `statement` / `target`; `expect_key` with a statement). Resolves to a JSON
    /// string: `{ ok: true, ruling, build: { ok: true, generation, accounting } }`, `{ ok: true,
    /// ruling, build: { ok: false, error } }` (the ruling stands, the rebuild failed), or `{ ok:
    /// false, code: "not_found" | "not_open" | "changed" | "stale_code" | "note_required" |
    /// "bad_request" | "store", message }` (nothing written). An unknown `repo_ref` REJECTS.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn domain_ruling(&self, repo_ref: String, request: String) -> AsyncTask<CoreTask> {
        let db_path = self.db_path.clone();
        task(move || {
            use wicked_apps_core::open_store_ro;
            let daemon = open_store_ro(Some(db_path.as_str())).map_err(err)?;
            wicked_core::domain_ruling_for_repo(&daemon, &db_path, &repo_ref, &request).map_err(err)
        })
    }

    /// (core#2173) Whether ONE registered repo's code graph has been indexed, by the engine's own
    /// rule: a local graph is a regular file under the live root (never a link); a team graph is a
    /// schema that opens and holds an indexed repo. Resolves to the JSON literal `true` or `false`
    /// (parse it: the string `"false"` is truthy). REJECTS for an unknown `repo_ref`, when a team
    /// graph cannot be read (a connection, password or build failure), and for a team-mode repo with
    /// no graph handle (no remote, or a refused store URL; the finding's text): a rejection means
    /// "cannot tell", never "not indexed". crew asks this for a team spec, which is never a file.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn repo_graph_indexed(&self, repo_ref: String) -> AsyncTask<CoreTask> {
        let db_path = self.db_path.clone();
        task(move || {
            use wicked_apps_core::open_store_ro;
            let daemon = open_store_ro(Some(db_path.as_str())).map_err(err)?;
            let indexed =
                wicked_core::repo_graph_indexed(&daemon, &db_path, &repo_ref).map_err(err)?;
            Ok(indexed.to_string())
        })
    }

    /// Node-count-by-kind summary of ONE registered repo's code graph, over that repo's OWN store
    /// (#122). Resolves to a JSON string: an array of `{ "kind": string, "count": number }`,
    /// kind-sorted. An unknown `repo_ref` REJECTS — never a silent empty summary.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn get_graph_kinds_for_repo(&self, repo_ref: String) -> AsyncTask<CoreTask> {
        let db_path = self.db_path.clone();
        task(move || {
            use wicked_apps_core::open_store_ro;
            let daemon = open_store_ro(Some(db_path.as_str())).map_err(err)?;
            let kinds =
                wicked_core::graph_kinds_for_repo(&daemon, &db_path, &repo_ref).map_err(err)?;
            let shaped: Vec<_> = kinds
                .into_iter()
                .map(|(kind, count)| serde_json::json!({ "kind": kind, "count": count }))
                .collect();
            serde_json::to_string(&shaped).map_err(err)
        })
    }

    // ── PTY terminal sessions (DES-TERMINAL-001) ────────────────────────────────
    // Each method runs its (potentially blocking) Core call on a libuv worker thread via the SAME
    // `CoreTask`/`AsyncTask` pattern as every other method — the Node event loop is never blocked on
    // PTY open/write/resize/close. Terminal *events* (`terminalOpened` / `terminalOutput` with a
    // base64 `bytesB64` / `terminalExited`) arrive on the `subscribe` stream; `subscribe()` BEFORE
    // `openTerminal` to catch the whole sequence.

    /// Open a PTY terminal session running `cmd` (or the login shell if omitted) in `cwd`, sized
    /// `cols`x`rows`. `governed=false` is a loud, opt-in UNGOVERNED operator shell that bypasses the
    /// gate-hook (DES §7); pass `true` for the governed default. Resolves the new terminal id. Output
    /// arrives as `terminalOutput` events, so `subscribe()` FIRST to catch `terminalOpened` + bytes.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn open_terminal(
        &self,
        cwd: String,
        cmd: Option<Vec<String>>,
        cols: u16,
        rows: u16,
        governed: bool,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            core.open_terminal(cwd, cmd, cols, rows, governed)
                .map_err(err)
        })
    }

    /// Write raw input bytes (keystrokes) to a terminal. The `bytes` Buffer is copied to an owned
    /// `Vec<u8>` on the Node thread (a cheap memcpy — keystroke payloads are tiny) so the blocking
    /// write can run off-thread without moving a JS-owned Buffer across threads. Resolves `"ok"`;
    /// rejects if the terminal id is unknown or the write fails.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn write_terminal(&self, id: String, bytes: Buffer) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        let data: Vec<u8> = bytes.to_vec();
        task(move || {
            core.write_terminal(&id, &data).map_err(err)?;
            Ok("ok".to_string())
        })
    }

    /// Resize a terminal's PTY to `cols`x`rows`. Resolves `"ok"`; rejects if the terminal id is
    /// unknown or the resize fails.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn resize_terminal(&self, id: String, cols: u16, rows: u16) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            core.resize_terminal(&id, cols, rows).map_err(err)?;
            Ok("ok".to_string())
        })
    }

    /// Close a terminal: the actor kills the child, joins the reader thread, and drops the registry +
    /// I/O entries (no orphaned process/thread). Resolves `"ok"` once teardown completes; a
    /// `terminalExited` event is emitted. Rejects on an unknown id.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn close_terminal(&self, id: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            core.close_terminal(&id).map_err(err)?;
            Ok("ok".to_string())
        })
    }

    /// Inject an operator message into one or all active PTY workers for a run.
    ///
    /// `target` is either `"all"` (write to every PTY session for the run) or a CLI key string
    /// (write only to that CLI's session). ACP-backed sessions have no PTY and are skipped with a
    /// warning. Fires [`CoreEvent::WorkerMessageInjected`] for each successful write.
    #[napi]
    pub fn inject_worker_message(
        &self,
        run_id: String,
        message: String,
        target: String,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let t = if target == "all" {
                wicked_core::InjectTarget::All
            } else {
                wicked_core::InjectTarget::Cli(target)
            };
            core.inject_worker_message(&run_id, &message, t)
                .map_err(err)?;
            Ok("ok".to_string())
        })
    }

    /// (program context-block-core) Replace a run's context block WHOLE: `contextJson` is
    /// `{ version, sections: [{ id: "goal"|"approach"|"constraints", text, author: { kind: "human",
    /// id }, version }], set_by: { kind: "human"|"system", id } }`. Resolves to `{ version,
    /// accepted }` (an older or equal version is a no-op, `accepted: false`). Rejects with
    /// `bad_request:` (a section not a person's, oversize, blank, unknown; never clipped),
    /// `not_found:` or `conflict:` (the run has ended).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn set_run_context(&self, run_id: String, context_json: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let ctx: wicked_core::run_context::RunContext = serde_json::from_str(&context_json)
                .map_err(|e| err(format!("bad_request: the run context is not readable: {e}")))?;
            let ack = core.set_run_context(&run_id, ctx).map_err(err)?;
            serde_json::to_string(&ack).map_err(err)
        })
    }

    /// (program DES-POWER-MODE) Flip a run's power switch. Resolves to the run's power state as
    /// JSON (`PowerState`, camelCase). Rejects with `not_found:` / `conflict:` / `refused:`.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn set_power_mode(
        &self,
        run_id: String,
        on: bool,
        actor: String,
        reason: Option<String>,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let st = core
                .set_power_mode(&run_id, on, &actor, reason)
                .map_err(err)?;
            serde_json::to_string(&st).map_err(err)
        })
    }

    /// (program DES-POWER-MODE) Raise a power run's rigor to at least `atLeast` (`light` |
    /// `standard` | `high` | `highest`); never lowers. Resolves to the power state as JSON.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn raise_rigor(
        &self,
        run_id: String,
        at_least: String,
        actor: String,
        reason: String,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let r = wicked_core::power::Rigor::parse(&at_least)
                .ok_or_else(|| err(anyhow::anyhow!("bad_request: unknown rigor `{at_least}`")))?;
            let st = core.raise_rigor(&run_id, r, &actor, &reason).map_err(err)?;
            serde_json::to_string(&st).map_err(err)
        })
    }

    /// (program DES-POWER-MODE) Answer a power run's checkpoint pause: `continue_high` |
    /// `continue` | `switch_phased` | `stop`. Resolves to the power state as JSON.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn answer_power_pause(
        &self,
        run_id: String,
        decision: String,
        note: Option<String>,
        actor: String,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let d = wicked_core::power::PauseDecision::parse(&decision).ok_or_else(|| {
                err(anyhow::anyhow!(
                    "bad_request: unknown decision `{decision}`"
                ))
            })?;
            let st = core
                .answer_power_pause(&run_id, d, note, &actor)
                .map_err(err)?;
            serde_json::to_string(&st).map_err(err)
        })
    }

    /// Stop the current worker for `ord` in run `run_id` and re-dispatch it.
    ///
    /// `newCli` is either a CLI key string (re-dispatch immediately to that CLI) or `null` (re-run
    /// the council and let it pick). Returns `"ok"` when the command has been queued; the
    /// [`CoreEvent::UnitReassigned`] event confirms the reassignment.
    ///
    /// (core#773) On a run parked at a gate, a named `newCli` re-seats the cursor unit without
    /// dispatching it (the attempt does not move); approving the gate then runs it once, there.
    #[napi]
    pub fn reassign_unit(
        &self,
        run_id: String,
        ord: u32,
        new_cli: Option<String>,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            core.reassign_unit(&run_id, ord, new_cli).map_err(err)?;
            Ok("ok".to_string())
        })
    }

    /// (item 40) The launcher found the worker of unit `ord` SILENT past its limit: stop it, take its seat out
    /// for this run (`seatBenched {source: 'silence'}`) and go on with the next eligible seat, or pause at the
    /// dead-seat gate when there is none. `seat` and `attempt` (`session.attempt`) name the worker it saw:
    /// rejects, and changes nothing, unless exactly that one still runs the current unit and waits for no
    /// person's answer. A person's own move is `reassignUnit`, which takes no seat out.
    #[napi]
    pub fn reassign_silent_unit(
        &self,
        run_id: String,
        ord: u32,
        seat: String,
        attempt: u32,
        silent_ms: f64,
    ) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let worker = wicked_core::SilentWorker {
                seat,
                attempt,
                // A float cast saturates: a negative or odd number reads as 0, never wraps.
                silent_ms: silent_ms as u64,
            };
            core.reassign_silent_unit(&run_id, ord, worker)
                .map_err(err)?;
            Ok("ok".to_string())
        })
    }

    /// (item 40) A PERSON (`by`, authorized by the launcher) brings back a seat this run took out for silence
    /// (`seatBenchLifted {by}`). Moves and answers nothing. Resolves to JSON: `null`, or the reason the seat is
    /// still out (signed out, quota, excluded): that hold is not cleared. Rejects when it is not out for silence.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn return_seat(&self, run_id: String, cli: String, by: String) -> AsyncTask<CoreTask> {
        let core = self.inner.clone();
        task(move || {
            let still_out = core.return_seat(&run_id, &cli, &by).map_err(err)?;
            serde_json::to_string(&still_out).map_err(err)
        })
    }
}

// ── the live-event subscription handle ─────────────────────────────────────────

/// A live event subscription returned by [`Core::subscribe`]. Owns the FIFO pump thread + its
/// [`ThreadsafeFunction`]. `close()` / `unsubscribe()` tears both down deterministically (set the
/// stop flag → join the pump, which drops the event `Receiver` so the actor prunes its sender →
/// abort the tsfn). Idempotent; dropping the JS handle without an explicit close also stops the pump.
#[napi]
pub struct Subscription {
    stop: Arc<AtomicBool>,
    join: Mutex<Option<JoinHandle<()>>>,
    tsfn: Mutex<Option<ThreadsafeFunction<String, ErrorStrategy::CalleeHandled>>>,
}

#[napi]
impl Subscription {
    /// Stop delivering events and release the pump thread + `ThreadsafeFunction`. Idempotent and
    /// safe on a normal shutdown path; after it returns the pump is joined and the tsfn aborted, so
    /// the callback will not fire again. This is the teardown that makes re-subscribe leak-free and
    /// lets a plain `main()` return promptly.
    #[napi]
    pub fn close(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.join.lock().ok().and_then(|mut g| g.take()) {
            let _ = handle.join();
        }
        if let Some(tsfn) = self.tsfn.lock().ok().and_then(|mut g| g.take()) {
            // abort() releases with `abort` mode + flips the shared `aborted` flag, so any call the
            // pump had queued/attempts is a no-op (never a use-after-free on env teardown).
            let _ = tsfn.abort();
        }
    }

    /// Alias for [`Subscription::close`].
    #[napi]
    pub fn unsubscribe(&self) {
        self.close();
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        // If the JS handle is GC'd without an explicit close(), still signal the pump to stop so it
        // can't run (and re-deliver) forever. Detach rather than join — Drop may run on the JS
        // thread, and the pump exits within one `recv_timeout` tick, dropping its `Receiver` + tsfn
        // clone (whose Drop then releases the tsfn, as it was never aborted).
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// The body of `Core.interactionRequests`: from the core's read model (a pooled connection, no
/// open of the store file, crew#1950), else from a read-only open of the store as before.
fn interaction_requests_json(
    core: &wicked_core::Core,
    db_path: &str,
    session_id: Option<&str>,
    status: Option<&str>,
) -> napi::Result<String> {
    let status = match status {
        Some(s) => Some(wicked_core::InteractionStatus::parse(s).map_err(err)?),
        None => None,
    };
    let requests = match core.interaction_requests(session_id, status) {
        Some(requests) => requests,
        None => {
            let store = wicked_apps_core::open_store_ro(Some(db_path)).map_err(err)?;
            wicked_core::list_interactions(&store, session_id, status).map_err(err)?
        }
    };
    serde_json::to_string(&requests).map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The binding reports the loaded engine's capabilities, and this build
    /// carries the operator-pick enforcement crew requires before it starts a decide run.
    #[test]
    fn the_binding_reports_the_operator_pick_capability() {
        let dir = std::env::temp_dir().join(format!("core-ts-caps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let core = Core::spawn_stub(dir.join("core.db").to_string_lossy().into_owned());
        let features = core.capabilities();
        assert!(features.iter().any(|c| c == "operator_pick"));
        assert!(features.iter().any(|c| c == "human_only_delivery"));
        drop(core);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// wicked-core#2173 (PR 3): the addon is the engine crew runs in-process, and a team daemon
    /// hands it a Postgres store spec. Built as the addon is built, the opener must reach estate's
    /// Postgres backend: the spec splits, the connect to a closed loopback port fails, and the error
    /// is the Postgres opener's, never the "built without the `postgres` feature" refusal.
    #[test]
    fn the_addon_opens_a_postgres_spec_with_the_postgres_backend() {
        let spec = "postgres://wicked@127.0.0.1:1/wicked?schema=estate_graph__x_1234abcd";
        let err = wicked_apps_core::open_store_any(Some(spec))
            .err()
            .expect("nothing listens on port 1")
            .to_string();
        assert!(
            !err.contains("without the `postgres` feature"),
            "the addon was built without the Postgres backend: {err}"
        );
        assert!(
            err.starts_with("open estate Postgres store at \"postgres://…\": "),
            "the Postgres opener tried and failed: {err}"
        );
    }

    /// (crew#1950, t23) `Core.interactionRequests` is the `record` part of every
    /// `GET /runs/:id/gate`, and it opened the store file afresh on each call. Under endpoint load a
    /// fresh open waits: on a selftest daemon it took the record part to 1.0 s at load 24 while
    /// the pooled run view in the same read took 7 ms. A read opens no store file once the core's
    /// read model holds a connection: it still answers after the file is moved away.
    #[cfg(unix)]
    #[test]
    fn interaction_requests_open_no_store_file_per_read() {
        let dir = std::env::temp_dir().join(format!(
            "wicked-core-ts-ir-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("core.db").to_string_lossy().into_owned();
        drop(wicked_apps_core::open_store(Some(db.as_str())).unwrap());
        let core = wicked_core::Core::spawn(db.clone());
        core.ping();
        let read = || interaction_requests_json(&core, &db, Some("run-r"), Some("open"));
        assert_eq!(read().unwrap(), "[]");
        std::fs::rename(&db, dir.join("moved.db")).unwrap();
        assert_eq!(
            read().map_err(|e| e.to_string()),
            Ok("[]".to_string()),
            "a read after the first opened the store file again"
        );
        drop(core);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// wicked-crew#1481: `Core.indexBudget` carries the engine's one formula on the wire (no TS
    /// copy): a tree that is not there is the floor, 138 s.
    #[test]
    fn index_budget_json_carries_the_engine_formula() {
        let v: serde_json::Value =
            serde_json::from_str(&index_budget_json("/no/such/tree/for/index-budget").unwrap())
                .unwrap();
        assert_eq!(v["trackedFiles"], 0);
        assert_eq!(v["counted"], "walk");
        assert_eq!(v["budgetMs"], 138_000);
        assert_eq!(
            v["budgetMs"].as_u64(),
            Some(wicked_core::index_budget_for_files(0).as_millis() as u64)
        );
    }

    /// (core#769, A5) `Core.worktreeBenched()`: a bound run benches every codex seat with the
    /// launcher's reason, an unbound run none, and a malformed roster is refused.
    #[test]
    fn worktree_benched_answers_the_launch_bench_as_json() {
        let seat = |k: &str| serde_json::json!({"key": k, "display_name": k, "binary": k, "headless_invocation": "x {PROMPT}"});
        let roster =
            serde_json::to_string(&[seat("claude"), seat("codex"), seat("codex#2"), seat("pi")])
                .unwrap();
        let bound: Vec<serde_json::Value> =
            serde_json::from_str(&Core::worktree_benched(roster.clone(), true).unwrap()).unwrap();
        let floor = std::env::var("WICKED_SEAT_FLOOR").unwrap_or_default();
        let host_floor =
            !floor.trim().is_empty() && !floor.trim().eq_ignore_ascii_case("container");
        if host_floor {
            // (C5) The interim host floor: every seat here runs binary `x`, which keeps no per-call
            // check there, so all four are benched, bound or not.
            assert_eq!(bound.len(), 4, "{bound:?}");
            assert!(bound[0]["reason"]
                .as_str()
                .unwrap()
                .contains("container floor"));
        } else if !floor.trim().eq_ignore_ascii_case("container") {
            let keys: Vec<&str> = bound.iter().filter_map(|b| b["cli"].as_str()).collect();
            assert_eq!(keys, vec!["codex", "codex#2"]);
            assert!(bound.iter().all(|b| b["source"] == "launcher"), "{bound:?}");
            assert!(bound[0]["reason"]
                .as_str()
                .unwrap()
                .contains("approval request failed"));
        } else {
            // The container floor keeps codex: the binding must honour it (the rule itself is
            // pinned env-free by `distribute::worktree_bench_tests`).
            assert!(bound.is_empty(), "{bound:?}");
        }
        let unbound: Vec<serde_json::Value> =
            serde_json::from_str(&Core::worktree_benched(roster, false).unwrap()).unwrap();
        // Off the host floor an unbound run benches none; on it, the host-floor bench stays.
        assert_eq!(unbound.len(), if host_floor { 4 } else { 0 });
        assert!(Core::worktree_benched("{}".into(), true).is_err());
    }

    #[test]
    fn qe_reviewers_admitted_answers_the_roster_as_json() {
        let roster = r#"[{"key":"claude"},{"key":"pi","invocation":null},{"key":"claude#2","invocation":"claude -p {PROMPT}"},{"key":"claude","invocation":"pi {PROMPT}"}]"#;
        let result: serde_json::Value =
            serde_json::from_str(&qe_reviewers_admitted_json(roster).unwrap()).unwrap();
        let rows = result.as_array().unwrap();
        assert_eq!(rows.len(), 4);
        for (row, key) in rows.iter().zip(["claude", "pi", "claude#2", "claude"]) {
            assert_eq!(row["key"], key);
            assert!(row["admitted"].is_boolean(), "{row}");
            assert_eq!(row.as_object().unwrap().len(), 2);
        }
        assert_eq!(qe_reviewers_admitted_json("[]").unwrap(), "[]");
        for bad in [
            "not json",
            "{}",
            "[{}]",
            r#"[{"key":"pi","invocation":42}]"#,
        ] {
            let error = qe_reviewers_admitted_json(bad).unwrap_err();
            assert!(
                error
                    .reason
                    .contains("seatsJson is not a valid QE reviewer seat array"),
                "{error}"
            );
        }
    }

    #[test]
    fn review_routing_is_optional_and_never_combined_with_consent() {
        use wicked_core::ReviewRouting::{Automatic, JudgeOnly};
        for consent in [false, true] {
            assert!(matches!(parse_review_routing(None, consent), Ok(None)));
        }
        assert!(matches!(
            parse_review_routing(Some("automatic"), false),
            Ok(Some(Automatic))
        ));
        assert!(matches!(
            parse_review_routing(Some("judge_only"), false),
            Ok(Some(JudgeOnly))
        ));
        for mode in ["automatic", "judge_only"] {
            assert!(parse_review_routing(Some(mode), true).is_err());
        }
        for bad in ["", " automatic", "judgeOnly", "always", "unknown"] {
            assert!(parse_review_routing(Some(bad), false).is_err());
        }
    }

    /// (DES-RULE-CHECK-001 S2) `skip_rules` takes `[{id, reason}]` in `amend`: every reason
    /// written, no id twice, at least one; anything else is refused before the engine is asked.
    #[test]
    fn skip_rules_parses_each_skip_with_its_reason_and_refuses_a_bare_one() {
        let ok = parse_rule_skips(Some(r#"[{"id":"R1","reason":"binary fixture"}]"#)).unwrap();
        assert_eq!(ok, vec![("R1".to_string(), "binary fixture".to_string())]);
        for bad in [
            None,
            Some(""),
            Some("[]"),
            Some("R1"),
            Some(r#"[{"id":"R1","reason":"  "}]"#),
            Some(r#"[{"id":"R1","reason":"a"},{"id":"R1","reason":"b"}]"#),
            Some(r#"[{"id":"R1"}]"#),
        ] {
            assert!(parse_rule_skips(bad).is_err(), "{bad:?}");
        }
    }

    /// (DC-S1) `Core.considerRules()`: the binding answers the governance split as JSON — a
    /// project rule is in force for its own project and set aside `out_of_scope` for another, a
    /// global rule is in force for both, and a malformed query is refused, never widened.
    #[test]
    fn consider_rules_answers_in_force_and_set_aside_per_project() {
        let dir = std::env::temp_dir().join(format!("core-ts-consider-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("c.db").to_str().unwrap().to_string();
        let _ = wicked_apps_core::emit::hermetic_test_spool();
        {
            let mut store = wicked_apps_core::open_store(Some(db.as_str())).unwrap();
            let rule = |id: &str, project: Option<&str>| wicked_governance::ConformanceRule {
                id: id.to_string(),
                rule_type: wicked_governance::RuleType::Pattern,
                statement: format!("s {id}"),
                severity: wicked_governance::ConfSeverity::Warn,
                targets: wicked_governance::Targets {
                    project: project.map(str::to_string),
                    ..Default::default()
                },
                ..Default::default()
            };
            wicked_governance::register_rule(&mut store, &rule("PAT-001", None)).unwrap();
            wicked_governance::register_rule(&mut store, &rule("proposal:a", Some("proj_a")))
                .unwrap();
        }
        let v: serde_json::Value =
            serde_json::from_str(&consider_rules_at(&db, r#"{"projects":["proj_a"]}"#).unwrap())
                .unwrap();
        let ids = |k: &str| -> Vec<String> {
            v[k].as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(ids("in_force"), ["PAT-001", "proposal:a"]);
        assert!(v["set_aside"].as_array().unwrap().is_empty());
        let v: serde_json::Value =
            serde_json::from_str(&consider_rules_at(&db, r#"{"projects":["proj_b"]}"#).unwrap())
                .unwrap();
        assert_eq!(v["in_force"][0]["id"], "PAT-001");
        assert_eq!(v["set_aside"][0]["id"], "proposal:a");
        assert_eq!(v["set_aside"][0]["reason"], "out_of_scope");
        assert!(consider_rules_at(&db, r#"{"projectz":[]}"#)
            .unwrap_err()
            .starts_with("bad_query"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (DES-TEAMING-002 T8) `Core.catalog()`: the eighteen entries, in catalog order, each with
    /// the picker's keys.
    #[test]
    fn catalog_json_is_the_catalog_in_order() {
        let v: serde_json::Value = serde_json::from_str(&catalog_json().unwrap()).unwrap();
        let entries = v.as_array().unwrap();
        let ids: Vec<&str> = entries.iter().map(|e| e["id"].as_str().unwrap()).collect();
        assert_eq!(ids, wicked_core::CATALOG_IDS);
        let build = entries.iter().find(|e| e["id"] == "build").unwrap();
        assert_eq!(build["role"], "creator");
        assert_eq!(build["pinned"], true);
        assert_eq!(build["evidence_floor"], true);
        assert_eq!(build["verified_evidence"], false);
        assert!(build["description"].is_null());
        // The entries that declare re-verified evidence — what a plan run's acceptance reads.
        let verified: Vec<&str> = entries
            .iter()
            .filter(|e| e["verified_evidence"] == true)
            .map(|e| e["id"].as_str().unwrap())
            .collect();
        assert_eq!(verified, ["test", "walkthrough_review"]);
    }

    /// (wicked-core#631) `Core.busEmit()` / `Core.busRead()`: an emit resolves to the row's id (a
    /// duplicate key to the existing row's), `busRead` answers `{ next, rows }` with whole rows
    /// filtered by type prefix, a refused event rejects `WB-001`, and an engine without a bus
    /// rejects both.
    #[test]
    fn bus_emit_and_bus_read_pin_the_wire_shapes() {
        hermetic_spool();
        let dir = std::env::temp_dir().join(format!("wct-bus631-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bus = dir.join("bus.db").to_string_lossy().to_string();
        let spawn = |bus: Option<String>, name: &str| {
            let dispatcher: Arc<dyn Dispatcher + Send + Sync> = Arc::new(StubDispatcher);
            wicked_core::Core::spawn_with_engine_team(
                temp_store_path(name),
                dispatcher,
                Arc::new(StubStepRunner),
                wicked_core::TeamConfig::new(bus, Some(dir.join("team-outbox.ndjson"))),
            )
        };
        let core = spawn(Some(bus), "bus631");
        let emit = |core: &wicked_core::Core, json: &str| {
            BusEmitTask {
                core: core.clone(),
                event_json: json.to_string(),
            }
            .compute()
        };
        let row = r#"{"event_type":"wicked.crew.project.created","domain":"wicked-crew","subdomain":"project","payload":{"project_id":"p1"},"idempotency_key":"k1","producer_id":"wicked-crew"}"#;
        let id = emit(&core, row).unwrap();
        assert_eq!(
            emit(&core, row).unwrap(),
            id,
            "a duplicate key is the existing row"
        );
        emit(
            &core,
            r#"{"event_type":"wicked.team.gate.opened","domain":"wicked-core","payload":{}}"#,
        )
        .unwrap();
        let refused = emit(&core, r#"{"event_type":"nope","domain":"d","payload":{}}"#)
            .unwrap_err()
            .to_string();
        assert!(refused.contains("WB-001"), "{refused}");

        let page: serde_json::Value = serde_json::from_str(
            &bus_read_json(&core, 0, 10, Some("wicked.crew."), false).unwrap(),
        )
        .unwrap();
        let mut keys: Vec<&str> = page
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["next", "rows"]);
        let rows = page["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["event_id"], id);
        assert_eq!(rows[0]["payload"]["project_id"], "p1");
        assert_eq!(rows[0]["producer_id"], "wicked-crew");
        let start: serde_json::Value =
            serde_json::from_str(&bus_read_json(&core, 0, 0, None, false).unwrap()).unwrap();
        assert_eq!(start["rows"].as_array().unwrap().len(), 0);
        assert_eq!(start["next"], id + 1, "limit 0 answers the tail");

        // History readers ask for expired rows too; the default stays live-only.
        let expired = emit(
            &core,
            r#"{"event_type":"wicked.crew.project.archived","domain":"wicked-crew","payload":{},"ttl_hours":-1}"#,
        )
        .unwrap();
        let live: serde_json::Value = serde_json::from_str(
            &bus_read_json(&core, 0, 10, Some("wicked.crew."), false).unwrap(),
        )
        .unwrap();
        assert_eq!(live["rows"].as_array().unwrap().len(), 1);
        let all: serde_json::Value =
            serde_json::from_str(&bus_read_json(&core, 0, 10, Some("wicked.crew."), true).unwrap())
                .unwrap();
        assert_eq!(all["rows"][1]["event_id"], expired);

        let bare = spawn(None, "bus631-nobus");
        assert!(emit(&bare, row).unwrap_err().to_string().contains("no bus"));
        assert!(bus_read_json(&bare, 0, 10, None, false)
            .unwrap_err()
            .to_string()
            .contains("no bus"));
    }

    /// (T8 (e)) `Core.previewPlan()`: the pinned shape, the approval answer per `humanConfirm`,
    /// the deliver step carried into the floor, and rejections for a refused plan, bad JSON, a
    /// bad `humanConfirm` token, a bad `deliverStepJson` and an unregistered `repoRef`.
    #[test]
    fn preview_plan_json_pins_the_shape_and_rejects_what_a_launch_refuses() {
        hermetic_spool();
        let dispatcher: Arc<dyn Dispatcher + Send + Sync> = Arc::new(StubDispatcher);
        let core = wicked_core::Core::spawn_with_engine(
            temp_store_path("preview-plan"),
            dispatcher,
            Arc::new(StubStepRunner),
        );
        let preview = |plan: &str, hc: Option<&str>, repo: Option<&str>, d: Option<&str>| {
            preview_plan_json(&core, plan, None, hc, repo, d)
        };
        let docs =
            r#"{"steps":[{"catalog":"produce"},{"catalog":"critique"}],"touch":["README.md"]}"#;
        let v: serde_json::Value =
            serde_json::from_str(&preview(docs, None, None, None).unwrap()).unwrap();
        let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "band",
                "def",
                "destructive",
                "deterministic",
                "floor",
                "floor_override",
                "graph",
                "high_risk",
                "pause_reason",
                "pauses",
                "reasons",
                "score",
                "steps"
            ]
        );
        assert_eq!(v["pauses"], false);
        assert_eq!(v["graph"], "not_needed");
        assert!(v.get("added_by_floor").is_none());
        let manual: serde_json::Value =
            serde_json::from_str(&preview(docs, Some("all"), None, None).unwrap()).unwrap();
        assert_eq!(manual["pause_reason"], "manual_mode");
        let deliver = r#"{"catalog":"deliver","id":"deliver","executor":{"type":"tool","cmd":["git","--version"]}}"#;
        let build = r#"{"steps":[{"catalog":"build"}],"touch":["README.md"]}"#;
        let d: serde_json::Value =
            serde_json::from_str(&preview(build, Some("all"), None, Some(deliver)).unwrap())
                .unwrap();
        assert!(
            d["floor"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f == "deliver"),
            "{}",
            d["floor"]
        );
        assert!(preview(docs, Some("al"), None, None).is_err());
        assert!(preview("{", None, None, None).is_err());
        assert!(preview(r#"{"steps":[{"catalog":"nope"}]}"#, None, None, None).is_err());
        assert!(preview(build, Some("all"), None, Some("{")).is_err());
        let e = preview(docs, None, Some("no-such-repo"), None).unwrap_err();
        assert!(e.reason.contains("no-such-repo"), "{}", e.reason);
    }

    /// (DES-CHAT-FIRST-001 C2) `Core.listPresets()`: every built-in row carries `title`, `summary`
    /// and 2–4 `use_when` phrases on the wire; a project row that shadows `feature` carries none.
    #[test]
    fn list_presets_json_carries_the_builtin_descriptors() {
        hermetic_spool();
        let db_path = temp_store_path("list-presets-descriptors");
        let dispatcher: Arc<dyn Dispatcher + Send + Sync> = Arc::new(StubDispatcher);
        let core =
            wicked_core::Core::spawn_with_engine(db_path, dispatcher, Arc::new(StubStepRunner));
        let v: serde_json::Value =
            serde_json::from_str(&list_presets_json(&core, None).unwrap()).unwrap();
        let rows = v.as_array().unwrap();
        assert_eq!(rows.len(), wicked_core::builtin_presets().len());
        for row in rows {
            let name = row["name"].as_str().unwrap();
            let d = wicked_core::builtin_preset_descriptor(name).unwrap();
            assert_eq!(row["title"], d.title, "{name}");
            assert_eq!(row["summary"], d.summary, "{name}");
            let use_when: Vec<&str> = row["use_when"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p.as_str().unwrap())
                .collect();
            assert_eq!(use_when, d.use_when, "{name}");
        }
        let project = core.project_create("alpha", None).unwrap();
        core.put_preset(wicked_core::PresetSpec {
            name: "feature".into(),
            project_id: Some(project.id.clone()),
            steps: vec![wicked_core::PlanStep {
                catalog: "understand".into(),
                id: "u".into(),
                ..Default::default()
            }],
            created_by: "api".into(),
        })
        .unwrap();
        let v: serde_json::Value =
            serde_json::from_str(&list_presets_json(&core, Some(&project.id)).unwrap()).unwrap();
        let shadow = v
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == "feature")
            .unwrap();
        assert_eq!(shadow["scope"], format!("project:{}", project.id));
        for key in ["title", "summary", "use_when"] {
            assert!(shadow.get(key).is_none(), "{key} on {shadow}");
        }
    }

    #[test]
    fn chat_turn_opening_numbers_cannot_wrap_or_round() {
        assert_eq!(chat_opening_number(7.0).unwrap(), 7);
        for bad in [0.0, -1.0, 1.5, f64::NAN, f64::INFINITY, 4_294_967_297.0] {
            assert!(chat_opening_number(bad).is_err());
        }
    }

    /// (T8 (c)) `Core.proposePlan()` rejects bad JSON and an unknown run (no store write).
    #[test]
    fn propose_plan_json_rejects_bad_json_and_an_unknown_run() {
        hermetic_spool();
        let db_path = temp_store_path("propose-plan");
        let dispatcher: Arc<dyn Dispatcher + Send + Sync> = Arc::new(StubDispatcher);
        let core =
            wicked_core::Core::spawn_with_engine(db_path, dispatcher, Arc::new(StubStepRunner));
        assert!(propose_plan_json(&core, "run-x", "{", "r1").is_err());
        let e = propose_plan_json(&core, "run-x", r#"{"steps":[{"catalog":"test"}]}"#, "r1")
            .unwrap_err();
        assert!(e.reason.contains("run-x"), "{}", e.reason);
    }

    /// (T3 round 10, LOW 9) An `amendScope` beside `planJson` is refused, never silently dropped.
    /// (crew#1139) An `amend` beside it is the operator's note to the edited plan, carried on the
    /// decision trimmed; a blank one is no note.
    #[test]
    fn an_edit_carries_its_note_and_refuses_an_amend_scope() {
        let plan = r#"{"steps":[{"catalog":"build","id":"build"}]}"#;
        assert!(edit_decision(true, None, None, Some("creator"), plan).is_err());
        assert!(edit_decision(true, Some(""), None, Some("cursor"), plan).is_err());
        assert!(matches!(
            edit_decision(true, Some("  keep it in the fixture "), None, None, plan),
            Ok(HumanDecision::EditPlan { note: Some(n), .. }) if n == "keep it in the fixture"
        ));
        assert!(matches!(
            edit_decision(true, Some("  "), Some("edit_plan"), None, plan),
            Ok(HumanDecision::EditPlan { note: None, .. })
        ));
        assert!(matches!(
            edit_decision(true, None, Some("edit_plan"), None, plan),
            Ok(HumanDecision::EditPlan { note: None, .. })
        ));
        assert!(edit_decision(false, None, None, None, plan).is_err());
        assert!(Core::supports_plan_gate_note());
    }
    // Only the tests name a failure kind now that the CoreEvent → JSON mapping lives in core.
    use serde_json::Value;
    use wicked_core::StepFailureKind;

    /// Assert one hand-mapped variant: its `type` tag and the EXACT set of JSON keys it emits. This
    /// pins the hand-written `CoreEvent → JSON` mapping (`event_to_json` — the studio's only view of
    /// the stream) so a renamed key or a wrong tag fails CI instead of silently drifting.
    fn check(ev: CoreEvent, expected_type: &str, expected_keys: &[&str]) {
        let v: Value = event_to_json(&ev);
        let obj = v.as_object().expect("mapping emits a JSON object");
        assert_eq!(
            obj.get("type").and_then(Value::as_str),
            Some(expected_type),
            "wrong type tag for {expected_type}"
        );
        let mut got: Vec<&str> = obj.keys().map(String::as_str).collect();
        got.sort_unstable();
        let mut want: Vec<&str> = expected_keys.to_vec();
        want.sort_unstable();
        assert_eq!(got, want, "key set drift for {expected_type}");
    }

    /// The hand-authored TypeScript contract lives in `scripts/finalize-dts.mjs` and is what
    /// `index.d.ts` ships (the script re-appends it between sentinels after `napi build`): the two
    /// must hold the SAME block, and the `UnitDistributedEventJson` declaration must name EVERY
    /// key `event_to_json` emits for `unitDistributed` — `seatConstraint: string | null` included
    /// (core#401, #402 review pass 2). The compile-time assertions over the declaration live in
    /// `types-test/` (`npm run typecheck`); this pins the lockstep on cargo alone, which CI runs.
    #[test]
    fn hand_authored_dts_is_in_lockstep_and_declares_every_unit_distributed_key() {
        let (from_mjs, from_dts) = hand_authored_blocks(
            include_str!("../scripts/finalize-dts.mjs"),
            include_str!("../index.d.ts"),
        );
        assert_eq!(
            from_mjs.trim(),
            from_dts.trim(),
            "index.d.ts drifted from finalize-dts.mjs — rerun `node scripts/finalize-dts.mjs`"
        );
        assert_unit_distributed_declared(&from_dts);
    }

    /// (core#2053) `UnitReassignedEventJson` and `SupersededWorkerExitedEventJson` declare every key
    /// `event_to_json` emits for their frames, with the literal tag, and `supersededAttempt` is a
    /// real `number | null`.
    #[test]
    fn the_superseded_worker_frames_are_declared_for_every_key_on_the_wire() {
        let (_, dts) = hand_authored_blocks(
            include_str!("../scripts/finalize-dts.mjs"),
            include_str!("../index.d.ts"),
        );
        let iface = |name: &str| -> String {
            let start = dts
                .find(&format!("export interface {name} extends CoreEventJson {{"))
                .unwrap_or_else(|| panic!("{name} is declared as a CoreEventJson"));
            let end = dts[start..].find("\n}").expect("interface closes") + start;
            dts[start..=end].to_string()
        };
        for (name, tag, ev) in [
            (
                "UnitReassignedEventJson",
                "unitReassigned",
                CoreEvent::UnitReassigned {
                    session: "s".into(),
                    ord: 1,
                    attempt: 1,
                    previous_cli: "a".into(),
                    new_cli: None,
                    previous_attempt_reaped: false,
                    distinctness_fallback: None,
                    superseded_attempt: None,
                },
            ),
            (
                "SupersededWorkerExitedEventJson",
                "supersededWorkerExited",
                CoreEvent::SupersededWorkerExited {
                    session: "s".into(),
                    ord: 1,
                    attempt: 0,
                },
            ),
        ] {
            let decl = iface(name);
            assert!(
                decl.contains(&format!("\n  type: '{tag}'\n")),
                "literal tag on {name}: {decl}"
            );
            let emitted = event_to_json(&ev);
            let emitted = emitted.as_object().expect("object");
            for key in emitted.keys() {
                assert!(
                    decl.contains(&format!("\n  {key}:")),
                    "`{key}` is emitted on the wire but not declared on {name}"
                );
            }
            // No declared field the wire never sends: every property line (two-space indent, a
            // name, a colon) is an emitted key.
            for line in decl.lines() {
                let Some(prop) = line.strip_prefix("  ") else {
                    continue;
                };
                let Some((field, _)) = prop.split_once(':') else {
                    continue;
                };
                if field.chars().all(|c| c.is_ascii_alphanumeric()) && !field.is_empty() {
                    assert!(
                        emitted.contains_key(field),
                        "{name} declares `{field}`, which event_to_json never emits"
                    );
                }
            }
        }
        assert!(
            iface("UnitReassignedEventJson").contains("\n  supersededAttempt: number | null\n"),
            "supersededAttempt is `number | null` (Rust `Option<u32>`, `null` when none)"
        );
    }

    /// DES-FLOOR-V2: every key `event_to_json` emits on a `repoChecksEvaluated` check, on its
    /// `decision` and on each `decision.logRefs[]` entry is declared on `RepoCheckRunJson`,
    /// `FloorCheckDecisionJson` and `FloorLogRefJson` — and the outcome union names every outcome
    /// the engine produces.
    #[test]
    fn the_floor_decision_is_declared_for_every_key_on_the_wire() {
        let (_, dts) = hand_authored_blocks(
            include_str!("../scripts/finalize-dts.mjs"),
            include_str!("../index.d.ts"),
        );
        let iface = |name: &str| -> String {
            let start = dts
                .find(&format!("export interface {name} "))
                .unwrap_or_else(|| panic!("{name} is declared"));
            let end = dts[start..].find("\n}").expect("interface closes") + start;
            dts[start..=end].to_string()
        };
        let run: wicked_core::CheckRun = serde_json::from_value(serde_json::json!({
            "name": "test", "argv": ["cargo", "test"], "source": "Cargo.toml", "exit_code": 101,
            "timed_out": false, "duration_ms": 1, "stdout_tail": "", "stderr_tail": "",
            "scope": {"by": "file", "ids": ["tests/a.test.ts"]},
            "retry": {"duration_ms": 2, "exit_code": 1, "timed_out": false, "failure_ids": [],
                      "scope": {"by": "file", "ids": ["tests/a.test.ts"]}},
            "decision": {
                "outcome": "pass_excluded", "base_sha": "abc", "base_failing": ["t::a"],
                "excluded": ["t::a"], "flaky": false, "reason": "1 pre-existing excluded: t::a",
                "log_refs": [{"attempt": "excluded", "stream": "stdout", "sha256": "0", "bytes": 0}],
                "guide": {"present": true, "usable": false, "reason": "probe `run` never ran"}
            },
            "selection": {
                "mode": "affected", "reason": "1 changed symbol(s) reach 2", "packages": ["p"],
                "targets": ["p --lib (1 tests)"], "tests": ["p: a"], "test_count": 1,
                "changed_symbols": 1, "reached_symbols": 2
            },
            "reused_from": {"phase": "fix", "ord": 2, "attempt": 0},
            "delta": {"fromTree": "abc", "phase": "build", "ord": 2, "attempt": 0,
                      "changed": ["src/a.ts"], "changedCount": 1}
        }))
        .expect("a check run with a decision deserializes");
        let ev = event_to_json(&CoreEvent::RepoChecksEvaluated {
            session: "s".into(),
            ord: 1,
            attempt: 0,
            passed: true,
            criterion: "c".into(),
            checks: vec![run],
            skipped: vec![],
            sandbox_level: "sandboxed".into(),
            sandbox_error: None,
            detect_error: None,
            outcome: "passed".into(),
            floor: "verify".into(),
            claim: None,
            env: None,
            changed: vec![],
            changed_truncated: false,
            reused_from: None,
            floor_runner: None,
        });
        let check = &ev["checks"][0];
        let decision = &check["decision"];
        let log_ref = &decision["logRefs"][0];
        for (name, obj) in [
            ("RepoCheckRunJson", check),
            ("FloorCheckDecisionJson", decision),
            ("FloorLogRefJson", log_ref),
            ("FloorGuideStatusJson", &decision["guide"]),
            ("FloorTestSelectionJson", &check["selection"]),
            ("RepoCheckScopeJson", &check["scope"]),
            ("RepoCheckScopeJson", &check["retry"]["scope"]),
        ] {
            let declared = iface(name);
            for key in obj.as_object().expect("object").keys() {
                assert!(
                    declared.contains(&format!("\n  {key}:"))
                        || declared.contains(&format!("\n  {key}?:")),
                    "`{key}` is on the wire but not declared on {name}"
                );
            }
        }
        let outcomes = iface("FloorCheckDecisionJson");
        for o in [
            "pass",
            "pass_excluded",
            "new_failure",
            "base_red_unseparated",
            "flaky_twice",
            "timed_out",
            "could_not_run",
        ] {
            assert!(
                outcomes.contains(&format!("'{o}'")),
                "outcome {o} is declared"
            );
        }
        // core#1198: the retry's own keys, declared inline on `RepoCheckRunJson.retry`.
        let declared = iface("RepoCheckRunJson");
        for key in check["retry"].as_object().expect("the retry").keys() {
            assert!(
                declared.contains(&format!("\n    {key}:")),
                "`retry.{key}` is on the wire but not declared"
            );
        }
        assert_eq!(decision["outcome"], "pass_excluded");
        assert_eq!(decision["baseSha"], "abc");
        assert!(decision["logRefs"][0]["truncated"] == false);
    }

    /// A checkout with `core.autocrlf` (the Windows CI runner, #402 review pass 3) hands
    /// `include_str!` CRLF content: the line-anchored extraction must read it exactly as LF —
    /// same blocks, no `\r` left to defeat a `\n`-anchored match — and the declaration checks
    /// must still pass over it. (`.gitattributes` pins these files to LF as well; this makes the
    /// test independent of that.)
    #[test]
    fn the_lockstep_check_reads_a_crlf_checkout_the_same_as_lf() {
        let mjs = include_str!("../scripts/finalize-dts.mjs");
        let dts = include_str!("../index.d.ts");
        let (lf_mjs, lf_dts) = hand_authored_blocks(mjs, dts);
        let crlf = |s: &str| s.replace("\r\n", "\n").replace('\n', "\r\n");
        let (crlf_mjs, crlf_dts) = hand_authored_blocks(&crlf(mjs), &crlf(dts));
        assert!(
            crlf(mjs).contains("${BEGIN}\r\n"),
            "the CRLF copy really does break the LF-anchored opener"
        );
        assert_eq!(crlf_mjs, lf_mjs, "CRLF script reads as LF");
        assert_eq!(crlf_dts, lf_dts, "CRLF index.d.ts reads as LF");
        assert!(!crlf_dts.contains('\r') && !crlf_mjs.contains('\r'));
        assert_unit_distributed_declared(&crlf_dts);
    }

    /// The hand-authored block as the script declares it (`HAND_AUTHORED`, a template literal
    /// opened with `${BEGIN}` and closed with `${END}`, backticks escaped as \`) and as
    /// `index.d.ts` ships it (between the two sentinel lines) — both normalized to LF first, so a
    /// CRLF checkout compares equal to an LF one.
    fn hand_authored_blocks(mjs: &str, dts: &str) -> (String, String) {
        let mjs = mjs.replace("\r\n", "\n");
        let dts = dts.replace("\r\n", "\n");
        const BEGIN: &str =
            "// ─── hand-authored (not napi-generated): see scripts/finalize-dts.mjs ───";
        const END: &str = "// ─── end hand-authored ───";
        let mjs_open = "const HAND_AUTHORED = `${BEGIN}\n";
        let start = mjs
            .find(mjs_open)
            .expect("finalize-dts.mjs declares HAND_AUTHORED")
            + mjs_open.len();
        let end = mjs[start..]
            .find("${END}")
            .expect("HAND_AUTHORED closes with ${END}")
            + start;
        let from_mjs = mjs[start..end].replace("\\`", "`");
        let dts_start = dts
            .find(BEGIN)
            .expect("index.d.ts carries the hand-authored block")
            + BEGIN.len();
        let dts_end = dts[dts_start..]
            .find(END)
            .expect("index.d.ts closes the block")
            + dts_start;
        (from_mjs, dts[dts_start..dts_end].to_string())
    }

    /// `UnitDistributedEventJson` in the shipped block names EVERY key `event_to_json` emits for
    /// `unitDistributed`, with the literal tag, `seatConstraint: string | null` and every routing
    /// method `pipeline::apply_distributions` maps (`teamed` since core#590 S5; `council` and
    /// `degraded` for a recorded run's replayed frames).
    fn assert_unit_distributed_declared(from_dts: &str) {
        let iface_start = from_dts
            .find("export interface UnitDistributedEventJson extends CoreEventJson {")
            .expect("unitDistributed is declared as a named, discriminated shape");
        let iface_end = from_dts[iface_start..]
            .find("\n}")
            .expect("interface closes")
            + iface_start;
        // Inclusive of the newline before `}`, so the LAST declared line is `\n  key: type\n`
        // like every other and the line-anchored checks below cannot miss it.
        let iface = &from_dts[iface_start..=iface_end];
        let emitted = event_to_json(&CoreEvent::UnitDistributed {
            session: "s".into(),
            ord: 1,
            cli: "claude".into(),
            routing_method: "council".into(),
            agreement_pct: None,
            returned: None,
            seated: None,
            dissent: None,
            degraded_reason: None,
            seat_constraint: None,
            distinctness_fallback: None,
            pool: None,
        });
        for key in emitted.as_object().expect("object").keys() {
            assert!(
                iface.contains(&format!("\n  {key}:")),
                "`{key}` is emitted on the wire but not declared on UnitDistributedEventJson"
            );
        }
        assert!(
            iface.contains("\n  type: 'unitDistributed'\n"),
            "literal tag: {iface}"
        );
        assert!(
            iface.contains("\n  seatConstraint: string | null\n"),
            "seatConstraint is a real `string | null` property: {iface}"
        );
        for method in [
            "'council'",
            "'degraded'",
            "'evaluator_distinct'",
            "'tool'",
            "'teamed'",
        ] {
            assert!(
                iface.contains(method),
                "routingMethod names {method} (pipeline::apply_distributions emits it)"
            );
        }
    }

    /// Pin EVERY mapped `CoreEvent` variant's tag (camelCase) + exact key set. Because `CoreEvent` is
    /// `#[non_exhaustive]`, a NEW variant no longer breaks the build (the defensive `_` arm catches
    /// it) — so this test is the tripwire: a new variant with no explicit arm falls through to
    /// `{"type":"unknown"}` and any missing pin here signals the arm was never added.
    #[test]
    fn every_mapped_variant_has_stable_tag_and_keys() {
        let s = || "s".to_string();
        check(CoreEvent::Heartbeat, "heartbeat", &["type"]);
        check(
            CoreEvent::ChatSessionReady {
                chat: "c".into(),
                cli_key: "claude".into(),
            },
            "chatSessionReady",
            &["type", "chat", "cliKey"],
        );
        check(
            CoreEvent::ChatSessionFailed {
                chat: "c".into(),
                cli_key: "claude".into(),
                reason: "boom".into(),
            },
            "chatSessionFailed",
            &["type", "chat", "cliKey", "reason"],
        );
        check(
            CoreEvent::ChatDelta {
                chat: "c".into(),
                cli_key: "claude".into(),
                text: "t".into(),
            },
            "chatDelta",
            &["type", "chat", "cliKey", "text"],
        );
        check(
            CoreEvent::ChatReply {
                chat: "c".into(),
                cli_key: "claude".into(),
                text: "t".into(),
                ok: true,
                usage: None,
            },
            "chatReply",
            &["type", "chat", "cliKey", "text", "ok", "usage"],
        );
        check(
            CoreEvent::ChatClosed {
                chat: "c".into(),
                reason: "idle".into(),
            },
            "chatClosed",
            &["type", "chat", "reason"],
        );
        check(
            CoreEvent::SessionStarted {
                session: s(),
                problem: s(),
                workflow_id: None,
                cli_count: 1,
                governed: false,
                entity_mode: s(),
                assurance: Default::default(),
            },
            "sessionStarted",
            &[
                "type",
                "session",
                "problem",
                "workflowId",
                "cliCount",
                "governed",
                "entityMode",
                // (core#850) the run's assurance contract.
                "assurance",
            ],
        );
        check(
            CoreEvent::UnitPlanned {
                session: s(),
                ord: 1,
                description: s(),
                stage: s(),
                role: s(),
                gate: s(),
                skill_ref: None,
                has_validator_pin: false,
                executor_type: s(),
            },
            "unitPlanned",
            &[
                "type",
                "session",
                "ord",
                "description",
                "stage",
                "role",
                "gate",
                "skillRef",
                "hasValidatorPin",
                "executorType",
            ],
        );
        check(
            CoreEvent::UnitDistributed {
                session: s(),
                ord: 1,
                cli: s(),
                routing_method: s(),
                agreement_pct: None,
                returned: None,
                seated: None,
                dissent: None,
                degraded_reason: None,
                seat_constraint: None,
                distinctness_fallback: None,
                pool: None,
            },
            "unitDistributed",
            &[
                "type",
                "session",
                "ord",
                "cli",
                "routingMethod",
                "agreementPct",
                "returned",
                // The quorum denominator `returned` must be read against. Emitted unconditionally
                // (null when unknown) so a consumer never has to guess whether its absence means
                // "one-seat council" or "field not sent" (FINDING-026 D).
                "seated",
                "dissent",
                "degradedReason",
                // WHY the candidate seats were narrowed before the council voted (core#401) —
                // the unit's skill is Claude-only in the handed snapshot. Additive; emitted
                // unconditionally (null when unconstrained), the `degradedReason` rule.
                "seatConstraint",
                // (core#461, core#591) The evaluator≠creator fallback as a field
                // (`"creator_seat"` | `"same_cli_instance"` | null): a review/test unit that stays
                // on a builder seat because no distinct eligible seat admits it, or one on a seat
                // that is a different INSTANCE of a builder's cli. Additive; emitted
                // unconditionally.
                "distinctnessFallback",
                // (core#810) How the unit's worker pool was filled (`{requested, seated,
                // monitors, missing, shortfall}` | null for a pool of 1). Additive; emitted
                // unconditionally.
                "pool",
            ],
        );
        check(
            CoreEvent::UnitExecuting {
                session: s(),
                ord: 1,
            },
            "unitExecuting",
            &["type", "session", "ord"],
        );
        check(
            CoreEvent::CliOutputDelta {
                session: s(),
                ord: 1,
                chunk: s(),
            },
            "cliOutputDelta",
            &["type", "session", "ord", "chunk"],
        );
        // The throttled/coalesced live-output stream (cliOutputDelta's off-process sibling);
        // `attempt` rides so a consumer can discard a superseded attempt's output.
        check(
            CoreEvent::UnitOutputDelta {
                session: s(),
                ord: 1,
                attempt: 0,
                text: s(),
            },
            "unitOutputDelta",
            &["type", "session", "ord", "attempt", "text"],
        );
        check(
            CoreEvent::GateDecided {
                session: s(),
                ord: 1,
                allow: true,
            },
            "gateDecided",
            &["type", "session", "ord", "allow"],
        );
        // ── DES-STUDIO-COCKPIT-001 §3 B-events (the 4 new insight variants) ──
        check(
            CoreEvent::GateEvaluated {
                session: s(),
                ord: 1,
                criterion: Some(s()),
                has_deterministic_floor: true,
                deterministic_pass: true,
                agent_verdict: Some(s()),
                agent_reasoning: Some(s()),
                evaluator_pass: Some(true),
                evaluator_policies: vec![s()],
                denial_reason: None,
                denial: None,
                combined: true,
                judge_cli: Some(s()),
                judge_distinct: Some(true),
                ungated: false,
                ungated_reason: None,
                floor_note: None,
                judge_skipped_reason: None,
                evaluator_verdict: None,
                assurance: Default::default(),
            },
            "gateEvaluated",
            &[
                "type",
                "session",
                "ord",
                "criterion",
                "hasDeterministicFloor",
                "deterministicPass",
                "agentVerdict",
                "agentReasoning",
                "evaluatorPass",
                "evaluatorPolicies",
                "denialReason",
                "denial",
                "combined",
                "judgeCli",
                "judgeDistinct",
                "ungated",
                "ungatedReason",
                "floorNote",
                "judgeSkippedReason",
                // (DES-L1 PR-1A) the evaluator's own verdict token, `null` when unread/missing.
                "evaluatorVerdict",
                // (core#850) the gate's assurance receipt.
                "assurance",
            ],
        );
        check(
            CoreEvent::UnitDispatched {
                session: s(),
                ord: 1,
                attempt: 0,
                base_skill: None,
            },
            "unitDispatched",
            // `baseSkill` (core#468): `{name, role}` of the run's discipline skill, emitted
            // unconditionally (null when the run declares none), the `degradedReason` rule.
            &["type", "session", "ord", "attempt", "baseSkill"],
        );
        check(
            CoreEvent::CliUsage {
                session: s(),
                ord: 1,
                attempt: 0,
                input_tokens: 10,
                output_tokens: 20,
                cache_read_tokens: 6,
                cache_creation_tokens: 2,
                cost_usd: Some(0.4),
            },
            "cliUsage",
            &[
                "type",
                "session",
                "ord",
                "attempt",
                "inputTokens",
                "outputTokens",
                "cacheReadTokens",
                "cacheCreationTokens",
                "costUsd",
            ],
        );
        check(
            CoreEvent::CliUsageUnreported {
                session: s(),
                ord: 1,
                attempt: 0,
                cli: s(),
            },
            "cliUsageUnreported",
            &["type", "session", "ord", "attempt", "cli"],
        );
        check(
            CoreEvent::DataUsed {
                session: s(),
                ord: 1,
                files: vec![s()],
            },
            "dataUsed",
            &["type", "session", "ord", "files"],
        );
        check(
            CoreEvent::ToolInvoked {
                session: s(),
                ord: 1,
                attempt: 0,
                tools: vec![s()],
            },
            "toolInvoked",
            &["type", "session", "ord", "attempt", "tools"],
        );
        // ── remaining variants ──
        check(
            CoreEvent::UnitDone {
                session: s(),
                ord: 1,
            },
            "unitDone",
            &["type", "session", "ord"],
        );
        check(
            CoreEvent::UnitDenied {
                session: s(),
                ord: 1,
            },
            "unitDenied",
            &["type", "session", "ord"],
        );
        check(
            CoreEvent::AwaitingHuman {
                session: s(),
                ord: 1,
                reviewing_ord: Some(1),
                prompt: s(),
                gate_kind: s(),
                finding_ids: Vec::new(),
                consent: None,
                repeat: None,
                gate_seq: 0,
            },
            "awaitingHuman",
            &[
                "type",
                "session",
                "ord",
                "reviewingOrd",
                "prompt",
                "gateKind",
                "gateSeq",
            ],
        );
        check(
            CoreEvent::Resumed {
                session: s(),
                ord: 1,
            },
            "resumed",
            &["type", "session", "ord"],
        );
        check(
            CoreEvent::RunCancelled {
                session: s(),
                tool_children_killed: 0,
            },
            "runCancelled",
            &["type", "session", "toolChildrenKilled"],
        );
        check(
            CoreEvent::SessionFailed {
                session: s(),
                ord: 1,
            },
            "sessionFailed",
            &["type", "session", "ord"],
        );
        check(
            CoreEvent::RepoRegistered { repo_ref: s() },
            "repoRegistered",
            &["type", "repoRef"],
        );
        check(
            CoreEvent::SessionCompleted { session: s() },
            "sessionCompleted",
            &["type", "session"],
        );
        check(
            CoreEvent::WorkerMessageInjected {
                session: s(),
                message: s(),
                target: s(),
            },
            "workerMessageInjected",
            &["type", "session", "message", "target"],
        );
        check(
            CoreEvent::RunContextSet {
                session: s(),
                version: 2,
                sections: vec!["goal".into()],
                chars: 3,
            },
            "runContextSet",
            &["type", "session", "version", "sections", "chars"],
        );
        check(
            CoreEvent::RunContextDelivered {
                session: s(),
                ord: 1,
                version: 2,
                recipient_cli: s(),
                recipient: s(),
            },
            "runContextDelivered",
            &[
                "type",
                "session",
                "ord",
                "version",
                "recipientCli",
                "recipient",
            ],
        );
        check(
            CoreEvent::AssumptionRecorded {
                session: s(),
                ord: 1,
                kind: s(),
                library: s(),
                transform: s(),
                known: true,
                detail: s(),
            },
            "assumptionRecorded",
            &[
                "type",
                "session",
                "ord",
                "kind",
                "library",
                "transform",
                "known",
                "detail",
            ],
        );
        check(
            CoreEvent::RigorRescored {
                session: s(),
                change: Box::new(wicked_core::power::change(
                    "turn",
                    wicked_core::power::Rigor::Standard,
                    wicked_core::power::Rigor::High,
                    30,
                    45,
                    vec![s()],
                    None,
                    "engine",
                    1,
                )),
            },
            "rigorRescored",
            &["type", "session", "change"],
        );
        check(
            CoreEvent::PowerCheckpointReached {
                session: s(),
                ord: 2,
                checkpoint: 1,
                turn: 1,
                trigger: "turn".into(),
                head: None,
                picked: 0,
                rigor: "high".into(),
                paused: false,
                pause: None,
                at: 1,
            },
            "powerCheckpointReached",
            &[
                "type",
                "session",
                "ord",
                "checkpoint",
                "turn",
                "trigger",
                "head",
                "picked",
                "rigor",
                "paused",
                "pause",
                "at",
            ],
        );
        check(
            CoreEvent::PowerTurnCompleted {
                session: s(),
                ord: 2,
                attempt: 1,
                turn: 1,
                cli: s(),
                outcome: "checkpoint".into(),
                summary: None,
            },
            "powerTurnCompleted",
            &[
                "type", "session", "ord", "attempt", "turn", "cli", "outcome", "summary",
            ],
        );
        check(
            CoreEvent::PowerActivity {
                session: s(),
                ord: 2,
                turn: 1,
                at: 1,
                kind: "commit".into(),
                path: None,
                added: Some(3),
                removed: Some(1),
                sha: Some(s()),
                subject: Some(s()),
            },
            "powerActivity",
            &[
                "type", "session", "ord", "turn", "at", "kind", "path", "added", "removed", "sha",
                "subject",
            ],
        );
        check(
            CoreEvent::ToolActivity {
                session: s(),
                ord: 2,
                attempt: 0,
                cli: "pi".into(),
                at: 1,
                id: s(),
                state: "finished".into(),
                kind: "test".into(),
                tool: "Bash".into(),
                target: Some(s()),
                ok: Some(true),
                duration_ms: Some(5),
            },
            "toolActivity",
            &[
                "type",
                "session",
                "ord",
                "attempt",
                "cli",
                "at",
                "id",
                "state",
                "kind",
                "tool",
                "target",
                "ok",
                "durationMs",
            ],
        );
        check(
            CoreEvent::PowerWorkingNotes {
                session: s(),
                ord: 2,
                attempt: 0,
                turn: 1,
                seat: "claude".into(),
                at: 1,
                approach: Some(s()),
                decisions: vec![(s(), None)],
            },
            "powerWorkingNotes",
            &[
                "type",
                "session",
                "ord",
                "attempt",
                "turn",
                "seat",
                "at",
                "approach",
                "decisions",
            ],
        );
        check(
            CoreEvent::PowerToggled {
                session: s(),
                toggle: Box::new(wicked_core::power::PowerToggle {
                    at: 1,
                    on: false,
                    by: s(),
                    reason: None,
                    stay_phased: vec![],
                }),
            },
            "powerToggled",
            &["type", "session", "toggle"],
        );
        check(
            CoreEvent::WorkerMessageQueued {
                session: s(),
                message: s(),
                target: s(),
            },
            "workerMessageQueued",
            &["type", "session", "message", "target"],
        );
        check(
            CoreEvent::UnitReassigned {
                session: s(),
                ord: 1,
                attempt: 1,
                previous_cli: s(),
                new_cli: Some(s()),
                previous_attempt_reaped: false,
                distinctness_fallback: None,
                superseded_attempt: Some(0),
            },
            "unitReassigned",
            &[
                "type",
                "session",
                "ord",
                "attempt",
                "previousCli",
                "newCli",
                "previousAttemptReaped",
                "distinctnessFallback",
                "supersededAttempt",
            ],
        );
        check(
            CoreEvent::SupersededWorkerExited {
                session: s(),
                ord: 1,
                attempt: 0,
            },
            "supersededWorkerExited",
            &["type", "session", "ord", "attempt"],
        );
        check(
            CoreEvent::SeatBenched {
                session: s(),
                ord: 2,
                cli: s(),
                reason: s(),
                source: s(),
                benched_until_ms: Some(1),
            },
            "seatBenched",
            &[
                "type",
                "session",
                "ord",
                "cli",
                "reason",
                "source",
                "benchedUntilMs",
            ],
        );
        check(
            CoreEvent::SeatBenchLifted {
                session: s(),
                ord: 2,
                cli: s(),
                reason: s(),
                by: None,
            },
            "seatBenchLifted",
            &["type", "session", "ord", "cli", "reason"],
        );
        check(
            CoreEvent::SeatImageRebuilt {
                session: s(),
                ord: 2,
                cli: s(),
                image: s(),
                secs: 90,
            },
            "seatImageRebuilt",
            &["type", "session", "ord", "cli", "image", "secs"],
        );
        check(
            CoreEvent::SeatArmTimed {
                session: s(),
                ord: 2,
                cli: s(),
                ok: true,
                total_ms: 4200,
                phases: vec![wicked_core::ArmPhase {
                    name: "copy_in".to_string(),
                    ms: 1200,
                    detail: None,
                }],
            },
            "seatArmTimed",
            &["type", "session", "ord", "cli", "ok", "totalMs", "phases"],
        );
        check(
            CoreEvent::ContainerRuntimeWait {
                session: s(),
                ord: 2,
                attempt: 0,
                cli: s(),
                phase: "waiting".to_string(),
                waited_secs: 4,
                window_secs: 180,
            },
            "containerRuntimeWait",
            &[
                "type",
                "session",
                "ord",
                "attempt",
                "cli",
                "phase",
                "waitedSecs",
                "windowSecs",
            ],
        );
        check(
            CoreEvent::TeamGraphLeaseWait {
                session: s(),
                phase: "waiting".to_string(),
                since_ms: 1,
                waited_secs: 30,
                message: s(),
            },
            "teamGraphLeaseWait",
            &[
                "type",
                "session",
                "phase",
                "sinceMs",
                "waitedSecs",
                "message",
            ],
        );
        check(
            CoreEvent::ToolResultDiscarded {
                session: s(),
                unit_ix: 0,
                attempt: 0,
                reason: "cancelled".to_string(),
            },
            "toolResultDiscarded",
            &["type", "session", "unitIx", "attempt", "reason"],
        );
        check(
            CoreEvent::Error {
                session: Some(s()),
                message: s(),
            },
            "error",
            &["type", "session", "message"],
        );
        check(
            CoreEvent::TerminalOpened { id: s(), cwd: s() },
            "terminalOpened",
            &["type", "id", "cwd"],
        );
        check(
            CoreEvent::TerminalOutput {
                id: s(),
                seq: 7,
                bytes_b64: s(),
            },
            "terminalOutput",
            &["type", "id", "seq", "bytesB64"],
        );
        check(
            CoreEvent::TerminalExited {
                id: s(),
                status: Some(0),
            },
            "terminalExited",
            &["type", "id", "status"],
        );
        check(
            CoreEvent::CampaignLaunched { campaign: s() },
            "campaignLaunched",
            &["type", "campaign"],
        );
        check(
            CoreEvent::CampaignNodeReady {
                campaign: s(),
                node: s(),
            },
            "campaignNodeReady",
            &["type", "campaign", "node"],
        );
        check(
            CoreEvent::CampaignNodeStarted {
                campaign: s(),
                node: s(),
                run_id: s(),
            },
            "campaignNodeStarted",
            &["type", "campaign", "node", "runId"],
        );
        check(
            CoreEvent::CampaignNodeAwaitingHuman {
                campaign: s(),
                node: s(),
                run_id: s(),
                prompt: s(),
            },
            "campaignNodeAwaitingHuman",
            &["type", "campaign", "node", "runId", "prompt"],
        );
        check(
            CoreEvent::CampaignNodeCompleted {
                campaign: s(),
                node: s(),
            },
            "campaignNodeCompleted",
            &["type", "campaign", "node"],
        );
        check(
            CoreEvent::CampaignNodeFailed {
                campaign: s(),
                node: s(),
            },
            "campaignNodeFailed",
            &["type", "campaign", "node"],
        );
        check(
            CoreEvent::CampaignNodeBlocked {
                campaign: s(),
                node: s(),
            },
            "campaignNodeBlocked",
            &["type", "campaign", "node"],
        );
        check(
            CoreEvent::CampaignPaused { campaign: s() },
            "campaignPaused",
            &["type", "campaign"],
        );
        check(
            CoreEvent::CampaignCompleted { campaign: s() },
            "campaignCompleted",
            &["type", "campaign"],
        );
        check(
            CoreEvent::CampaignFailed { campaign: s() },
            "campaignFailed",
            &["type", "campaign"],
        );
        check(
            CoreEvent::CampaignCancelled { campaign: s() },
            "campaignCancelled",
            &["type", "campaign"],
        );
        check(
            CoreEvent::StepFailed {
                session: s(),
                ord: 1,
                attempt: 0,
                detail: s(),
                failure_kind: StepFailureKind::WorkerError,
            },
            "stepFailed",
            &["type", "session", "ord", "attempt", "detail", "failureKind"],
        );
        check(
            CoreEvent::CrashRecoveryRedrive {
                session: s(),
                ord: 1,
                attempt: 1,
            },
            "crashRecoveryRedrive",
            &["type", "session", "ord", "attempt"],
        );
        check(
            CoreEvent::WorkerSessionStarted {
                session: s(),
                terminal_id: s(),
                cli_key: s(),
            },
            "workerSessionStarted",
            &["type", "session", "terminalId", "cliKey"],
        );
        check(
            CoreEvent::AcpSessionStarted {
                session: s(),
                cli_key: s(),
                acp_session_id: s(),
            },
            "acpSessionStarted",
            &["type", "session", "cliKey", "acpSessionId"],
        );
        check(
            CoreEvent::AcpProcessRestarted {
                session: s(),
                ord: 1,
                attempt: 0,
                cli_key: s(),
                reason: s(),
                ms: 1,
            },
            "acpProcessRestarted",
            &[
                "type", "session", "ord", "attempt", "cliKey", "reason", "ms",
            ],
        );
        check(
            CoreEvent::AcpTurnSettled {
                session: s(),
                ord: 1,
                attempt: 0,
                cli_key: s(),
                quiet_secs: 600,
                output_bytes: 1,
            },
            "acpTurnSettled",
            &[
                "type",
                "session",
                "ord",
                "attempt",
                "cliKey",
                "quietSecs",
                "outputBytes",
            ],
        );
        check(
            CoreEvent::AcpFallback {
                session: s(),
                cli_key: s(),
                reason: s(),
                fallback_kind: s(),
            },
            "acpFallback",
            &["type", "session", "cliKey", "reason", "fallbackKind"],
        );
        // P2 observability events — worker-lifecycle wave (EVT-003, EVT-004, EVT-007).
        check(
            CoreEvent::WorkerSessionReused {
                session: s(),
                terminal_id: s(),
                ord: 2,
            },
            "workerSessionReused",
            &["type", "session", "terminalId", "ord"],
        );
        check(
            CoreEvent::WorkerSessionClosed {
                session: s(),
                terminal_id: s(),
                reason: s(),
            },
            "workerSessionClosed",
            &["type", "session", "terminalId", "reason"],
        );
        check(
            CoreEvent::UnitContextInjected {
                session: s(),
                ord: 2,
                recipient_cli: s(),
                prior_units: vec![wicked_core::InjectedContext::new(1, s(), 42)],
            },
            "unitContextInjected",
            &["type", "session", "ord", "recipientCli", "priorUnits"],
        );
        // P2 governance-deep wave (EVT-008, EVT-009, EVT-010, EVT-011, EVT-016).
        check(
            CoreEvent::GovernanceHookFired {
                session: s(),
                ord: 1,
                attempt: 0,
                tool_name: s(),
                decision: "allow".to_string(),
                denying_policy: None,
                fired_policies: vec![],
            },
            "governanceHookFired",
            &[
                "type",
                "session",
                "ord",
                "attempt",
                "toolName",
                "decision",
                "firedPolicies",
                "denyingPolicy",
            ],
        );
        check(
            CoreEvent::ValidationPinAttached {
                session: s(),
                ord: 1,
                pin: s(),
                criterion: s(),
            },
            "validationPinAttached",
            &["type", "session", "ord", "pin", "criterion"],
        );
        check(
            CoreEvent::GateEscalated {
                session: s(),
                ord: 1,
                condition: "evaluator_mutated_worktree".to_string(),
                verdict_summary: s(),
                verdict_summary_trimmed: false,
                attempt: 0,
                denial_source: "worktree_guard".to_string(),
                def_gate: false,
                output_captured: true,
                restored: true,
                discarded: Vec::new(),
                suggestion_ref: None,
            },
            "gateEscalated",
            &[
                "type",
                "session",
                "ord",
                "condition",
                "verdictSummary",
                "verdictSummaryTrimmed",
                "attempt",
                "denialSource",
                "defGate",
                "outputCaptured",
                "restored",
                "discarded",
                "suggestionRef",
            ],
        );
        check(
            CoreEvent::ToolExecutorDispatched {
                session: s(),
                ord: 1,
                cmd: vec!["echo".to_string(), "hello".to_string()],
                workdir: None,
            },
            "toolExecutorDispatched",
            &["type", "session", "ord", "cmd", "workdir"],
        );
        check(
            CoreEvent::GovernanceContextArmed {
                session: s(),
                ord: 1,
                attempt: 0,
                path: "wrapped_cli".to_string(),
                db_path: s(),
            },
            "governanceContextArmed",
            &["type", "session", "ord", "attempt", "path", "dbPath"],
        );
        check(
            CoreEvent::GovernanceUnenforced {
                session: s(),
                ord: 4,
                attempt: 0,
                cli: s(),
                reason: s(),
            },
            "governanceUnenforced",
            &["type", "session", "ord", "attempt", "cli", "reason"],
        );
        check(
            CoreEvent::SandboxUnenforced {
                session: s(),
                ord: 4,
                attempt: 0,
                cli: s(),
                level: "best-effort".to_string(),
                reason: s(),
            },
            "sandboxUnenforced",
            &[
                "type", "session", "ord", "attempt", "cli", "level", "reason",
            ],
        );
        // F-036 / F-039 gate-evidence events.
        check(
            CoreEvent::EvaluatorMutatedWorktree {
                session: s(),
                ord: 4,
                attempt: 0,
                cli: s(),
                phase: s(),
                before_tree: s(),
                after_tree: s(),
                head_moved: false,
                changed: vec![],
                restored: true,
                restore_error: None,
            },
            "evaluatorMutatedWorktree",
            &[
                "type",
                "session",
                "ord",
                "attempt",
                "cli",
                "phase",
                "beforeTree",
                "afterTree",
                "headMoved",
                "changed",
                "restored",
                "restoreError",
            ],
        );
        // core#431 gate-evidence events: the restore, the deliver lift, the read-only refusal
        // and the run-base resolution.
        check(
            CoreEvent::WorktreeRestored {
                session: s(),
                ord: 4,
                attempt: 0,
                cli: s(),
                phase: s(),
                tree: s(),
                head: None,
                discarded: vec![],
                suggestion_ref: Some(s()),
            },
            "worktreeRestored",
            &[
                "type",
                "session",
                "ord",
                "attempt",
                "cli",
                "phase",
                "tree",
                "head",
                "discarded",
                "suggestionRef",
            ],
        );
        check(
            CoreEvent::DeliverLiftEvaluated {
                session: s(),
                ord: 5,
                attempt: 0,
                outcome: "lifted".to_string(),
                base_ref: Some(s()),
                base_before: Some(s()),
                base_after: Some(s()),
                tree_before: Some(s()),
                tree_after: Some(s()),
                conflicts: vec![],
                note: None,
                assurance: Default::default(),
            },
            "deliverLiftEvaluated",
            &[
                "type",
                "session",
                "ord",
                "attempt",
                "outcome",
                "baseRef",
                "baseBefore",
                "baseAfter",
                "treeBefore",
                "treeAfter",
                "conflicts",
                "note",
                // (core#850) the delivery's assurance receipt.
                "assurance",
            ],
        );
        check(
            CoreEvent::EvaluatorToolCallDenied {
                session: s(),
                ord: 4,
                attempt: 0,
                cli: s(),
                carrier: "acp".to_string(),
                tool: s(),
                kind: Some(s()),
                path: Some(s()),
                role: s(),
                posture: s(),
                reason: s(),
            },
            "evaluatorToolCallDenied",
            &[
                "type", "session", "ord", "attempt", "cli", "carrier", "tool", "kind", "path",
                "role", "posture", "reason",
            ],
        );
        // QE-IN-APP-WORKFLOWS: the run's QE acceptance decision at its QE unit's dispatch.
        check(
            CoreEvent::QeAcceptanceDecided {
                session: s(),
                ord: 4,
                qe: Box::new(wicked_core::assurance::QeAcceptance {
                    status: "waived".into(),
                    basis: "diff".into(),
                    score: Some(20),
                    threshold: 20,
                    reason: s(),
                    reasons: vec![],
                    ord: Some(4),
                    tree: None,
                }),
            },
            "qeAcceptanceDecided",
            &["type", "session", "ord", "qe"],
        );
        check(
            CoreEvent::RunBaseResolved {
                session: s(),
                base_ref: Some(s()),
                base_commit: s(),
                local_head: s(),
                behind: 5,
                fetched: true,
                lifted: true,
                note: None,
                run_branch: String::new(),
            },
            "runBaseResolved",
            &[
                "type",
                "session",
                "baseRef",
                "baseCommit",
                "localHead",
                "behind",
                "fetched",
                "lifted",
                "note",
                "runBranch",
            ],
        );
        // Wave 6 (F-7R2-012): a worker seat's remote-writing command refused on either carrier.
        check(
            CoreEvent::WorkerToolCallDenied {
                session: s(),
                ord: 7,
                attempt: 0,
                cli: s(),
                carrier: "acp".to_string(),
                role: s(),
                tool: s(),
                command: s(),
                reason: s(),
                remedy: s(),
            },
            "workerToolCallDenied",
            &[
                "type", "session", "ord", "attempt", "cli", "carrier", "role", "tool", "command",
                "reason", "remedy",
            ],
        );
        // wicked-core#1566: no git identity resolves in the run's worktree.
        check(
            CoreEvent::GitIdentityMissing {
                session: s(),
                roles: vec!["author".to_string()],
                remedy: s(),
            },
            "gitIdentityMissing",
            &["type", "session", "roles", "remedy"],
        );
        // Review of #456 (F4/F6): the seat's write containment at distribution; a kept worktree.
        check(
            CoreEvent::SandboxPosture {
                session: s(),
                ord: 3,
                cli: s(),
                posture: "advisory".to_string(),
                reason: s(),
            },
            "sandboxPosture",
            &["type", "session", "ord", "cli", "posture", "reason"],
        );
        check(
            CoreEvent::WorktreeRetained {
                session: s(),
                path: s(),
                reason: s(),
            },
            "worktreeRetained",
            &["type", "session", "path", "reason"],
        );
        check(
            CoreEvent::RepoChecksEvaluated {
                session: s(),
                ord: 4,
                attempt: 0,
                passed: true,
                criterion: s(),
                checks: vec![],
                skipped: vec![],
                sandbox_level: s(),
                sandbox_error: None,
                detect_error: None,
                outcome: s(),
                floor: s(),
                claim: None,
                env: None,
                // (TR-W1b) Absent on the wire when empty: the key set is unchanged.
                changed: vec![],
                changed_truncated: false,
                // (crew#1180) Absent on the wire when nothing was reused: the key set is unchanged.
                reused_from: None,
                floor_runner: None,
            },
            "repoChecksEvaluated",
            &[
                "type",
                "session",
                "sandboxLevel",
                "sandboxError",
                "detectError",
                "ord",
                "attempt",
                "passed",
                "criterion",
                "checks",
                "skipped",
                "outcome",
                "floor",
                "claim",
                "env",
            ],
        );
        check(
            CoreEvent::SkillsSnapshotHanded {
                session: s(),
                ord: 2,
                attempt: 0,
                path: "acp".to_string(),
                cli: s(),
                gen: Some("7".to_string()),
                content_hash: Some("sha256:abc".to_string()),
                root: s(),
                source: "published".to_string(),
                lever: "codex_skills_dir".to_string(),
                skills: vec![s()],
            },
            "skillsSnapshotHanded",
            &[
                "type",
                "session",
                "ord",
                "attempt",
                "path",
                "cli",
                "gen",
                "contentHash",
                "root",
                "source",
                "lever",
                "skills",
            ],
        );
        check(
            CoreEvent::SkillUsed {
                session: s(),
                ord: 2,
                attempt: 0,
                cli: s(),
                signal: "opened".to_string(),
                skill: Some(s()),
                via: None,
                how: Some("shell".to_string()),
                script: None,
                gen: Some("7".to_string()),
                source: "published".to_string(),
            },
            "skillUsed",
            &[
                "type", "session", "ord", "attempt", "cli", "signal", "skill", "via", "how",
                "script", "gen", "source",
            ],
        );
        // P2 decisions-full wave (EVT-001, EVT-012, EVT-013).
        check(
            CoreEvent::WorkflowSelected {
                session: s(),
                workflow_id: "feature".to_string(),
                unit_count: 2,
            },
            "workflowSelected",
            &["type", "session", "workflowId", "unitCount"],
        );
        check(
            CoreEvent::UnitReworkAmended {
                session: s(),
                ord: 1,
                amendment: "add error handling".to_string(),
                updated_description: s(),
                scope: "cursor".to_string(),
            },
            "unitReworkAmended",
            // `scope` (DES-L1 PR-1B): cursor | creator | request_changes.
            &[
                "type",
                "session",
                "ord",
                "amendment",
                "updatedDescription",
                "scope",
            ],
        );
        check(
            CoreEvent::UnitOutputCaptured {
                session: s(),
                ord: 1,
                attempt: 0,
                output_bytes: 512,
                step_status: "ok".to_string(),
                governed: false,
            },
            "unitOutputCaptured",
            &[
                "type",
                "session",
                "ord",
                "attempt",
                "outputBytes",
                "stepStatus",
                "governed",
            ],
        );
    }

    /// The `stepStatus` VALUE is a verbatim passthrough — in particular `"timed_out"` (the
    /// engine's turn ceiling, perf#4) must reach TS consumers exactly as core spells it: it is
    /// the one wire signal that separates a turn-timeout from an operator cancel, and a crew-side
    /// watchdog keys automatic recovery on this string (an unknown value degrades to today's
    /// notify-only behavior there, so the spelling is the contract).
    #[test]
    fn unit_output_captured_step_status_values_pass_through_verbatim() {
        for status in [
            "ok",
            "failed",
            "cancelled",
            "elicitation_failed",
            "timed_out",
        ] {
            let v = event_to_json(&CoreEvent::UnitOutputCaptured {
                session: "s".to_string(),
                ord: 1,
                attempt: 0,
                output_bytes: 0,
                step_status: status.to_string(),
                governed: false,
            });
            assert_eq!(
                v.get("stepStatus").and_then(Value::as_str),
                Some(status),
                "stepStatus value drift for {status:?}"
            );
        }
    }
    /// Pin [`campaign_status_token`] to serde's own representation of [`CampaignStatus`] — the
    /// hand-written match and the derive must never disagree, because the resume/cancel bindings
    /// answer the former while `campaignDetail`/`campaignList` JSON carries the latter.
    #[test]
    fn campaign_status_token_matches_serde() {
        for status in [
            CampaignStatus::Running,
            CampaignStatus::Paused,
            CampaignStatus::Completed,
            CampaignStatus::PartiallyCompleted,
            CampaignStatus::Failed,
            CampaignStatus::Cancelled,
        ] {
            let via_serde = serde_json::to_value(status).expect("serializes");
            assert_eq!(
                Some(campaign_status_token(status).as_str()),
                via_serde.as_str(),
                "token drift for {status:?}"
            );
        }
    }

    /// Pin the `defJson` wire shape `launchCampaign` accepts: the ENGINE's serde form
    /// (snake_case fields, snake_case enum tokens, defaulted optionals). A crew-side mapper is
    /// written against exactly this JSON — a rename here is a wire break, not a refactor.
    #[test]
    fn campaign_def_json_wire_shape_parses() {
        let def_json = r#"{
            "id": "camp-1",
            "nodes": [
                { "node_id": "a", "run_spec": {
                    "problem": "run scenario file /tmp/s1.spec.json",
                    "clis": [],
                    "entity_mode": "shared",
                    "workflow_id": "campaign-camp-1-a"
                } },
                { "node_id": "b", "run_spec": {
                    "problem": "run scenario file /tmp/s2.spec.json",
                    "clis": [],
                    "entity_mode": "shared"
                } }
            ],
            "edges": [ { "from": "a", "to": "b", "condition": "on_success" } ],
            "policy": "continue_independent",
            "max_concurrency": 2
        }"#;
        let def: CampaignDef = serde_json::from_str(def_json).expect("engine wire shape parses");
        assert_eq!(def.id, "camp-1");
        assert_eq!(def.nodes.len(), 2);
        assert_eq!(def.edges.len(), 1);
        assert_eq!(def.max_concurrency, 2);
        assert_eq!(
            def.nodes[0].run_spec.workflow_id.as_deref(),
            Some("campaign-camp-1-a")
        );
        // Defaulted optionals: `name`, `human_confirm`, `repo_ref`, `workflow_id` may be absent.
        assert_eq!(def.nodes[1].run_spec.workflow_id, None);
        // And the validator core runs at launch accepts this def (no cycle, endpoints exist).
        wicked_core::validate_campaign(&def).expect("a valid def validates");
    }

    /// AC (wiki scoreboard binding): [`scoreboard_json`] — the exact code path
    /// `governanceScoreboard` runs on the libuv worker thread — returns valid scoreboard JSON
    /// over a temp store, in the SAME shape `wicked-core rules scoreboard --json` emits (the
    /// `Scoreboard` serde form). Key drift here is a wire break for every crew/studio consumer
    /// AND a CLI-parity break, so the exact top-level key set is pinned.
    /// Set the hermetic emit spool ONCE per process: `register_rule`'s fire-and-forget emission
    /// must never append to the operator's real `~/.something-wicked/wicked-apps/emit-outbox.ndjson`.
    /// Delegates to the shared seam-level helper (core#311) — set once, never unset.
    fn hermetic_spool() {
        wicked_apps_core::emit::hermetic_test_spool();
    }

    /// A fresh file-backed temp-store path (`:memory:` cannot be shared with the bindings' fresh
    /// read-only connections), with any residue of a previous run of the same test removed.
    fn temp_store_path(name: &str) -> String {
        let db =
            std::env::temp_dir().join(format!("wicked-core-ts-{name}-{}.db", std::process::id()));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(db.with_extension(format!("db{suffix}")));
        }
        db.to_str().expect("temp path is utf-8").to_string()
    }

    /// Build a [`wicked_governance::ConformanceRule`] from its minimal WIRE form (the JSON shape
    /// `upsertConformanceRule` accepts) rather than a struct literal — serde defaults fill every
    /// optional field, so this helper keeps compiling as the unified steering-rule model grows
    /// (`steering_type` / `applies_to` / `excludes` / `weight` / … all carry serde defaults).
    fn wire_rule(id: &str, severity: &str) -> wicked_governance::ConformanceRule {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "rule_type": if id.starts_with("POL-") { "policy" } else { "pattern" },
            "statement": format!("statement for {id}"),
            "severity": severity,
            "confidence": 0.9,
        }))
        .expect("the minimal wire-shape rule parses")
    }

    #[test]
    fn governance_scoreboard_reports_over_a_temp_store() {
        hermetic_spool();

        // A file-backed temp store, populated through the real write path.
        let db_path = temp_store_path("scoreboard");
        {
            let mut store = wicked_apps_core::open_store(Some(&db_path)).expect("store opens");
            let rule = wire_rule("POL-100", "critical");
            wicked_governance::register_rule(&mut store, &rule).expect("rule registers");
        }

        let json = scoreboard_json(&db_path, None, wicked_governance::DEFAULT_AMBIGUITY_CAP)
            .expect("scoreboard over a temp store");
        let v: Value = serde_json::from_str(&json).expect("binding emits valid JSON");

        // The CLI report's exact top-level key set (`Scoreboard`'s serde form), order-insensitive
        // (serde_json's default Map is sorted; the pin must not depend on that).
        let mut keys: Vec<&str> = v
            .as_object()
            .expect("a JSON object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "by_type",
                "connection",
                "evidence",
                "recall_volume",
                "rules_active",
                "rules_retired",
                "rules_total",
                "typing",
            ]
        );
        assert_eq!(v["rules_total"], 1);
        // STEERING: the by-type breakdown files the (defaulted) rule under architecture.
        assert_eq!(v["by_type"]["architecture"]["total"], 1);
        assert_eq!(v["rules_active"], 1);
        assert_eq!(v["rules_retired"], 0);
        // No docs root supplied → typing coverage reports unavailable IN-BAND (the doc-side
        // metric needs the same `--dir` root `rules ingest` used), never a fabricated percent.
        assert_eq!(v["typing"]["available"], false);
        // Recall volume is documented-unavailable in-band (see wicked-governance's scoreboard docs).
        assert_eq!(v["recall_volume"]["available"], false);
    }

    /// AC (steering facets): [`list_conformance_rules_json`] — the exact code path
    /// `listConformanceRules` runs on the libuv worker thread — honors both new facets over a
    /// temp store populated through the real write path:
    /// - default (no facets) reproduces the pre-0.7.5 behavior: active rules only,
    ///   severity-first then id;
    /// - `include_retired: true` adds the withdrawn row (retire-not-delete);
    /// - `steering_type: "architecture"` matches a rule whose serialized form predates the
    ///   field (the unified model's serde default), any other type excludes it;
    /// - an unknown steering type FAILS CLOSED instead of answering `[]`.
    #[test]
    fn list_conformance_rules_honors_steering_facets() {
        hermetic_spool();

        let db_path = temp_store_path("list-rules");
        {
            let mut store = wicked_apps_core::open_store(Some(&db_path)).expect("store opens");
            for (id, sev) in [("PAT-200", "warn"), ("POL-200", "critical")] {
                wicked_governance::register_rule(&mut store, &wire_rule(id, sev))
                    .expect("rule registers");
            }
            wicked_governance::register_rule(&mut store, &wire_rule("PAT-201", "error"))
                .expect("rule registers");
            assert!(
                wicked_governance::retire_rule(&mut store, "PAT-201").expect("retire runs"),
                "the rule to retire exists"
            );
        }

        let ids = |json: &str| -> Vec<String> {
            let rows: Vec<Value> = serde_json::from_str(json).expect("binding emits valid JSON");
            rows.iter()
                .map(|r| r["id"].as_str().expect("rows carry an id").to_string())
                .collect()
        };

        // Default: active only, severity-first (critical→info) then id — the pre-0.7.5 list.
        let active = list_conformance_rules_json(&db_path, None, false).expect("lists");
        assert_eq!(ids(&active), ["POL-200", "PAT-200"]);

        // include_retired surfaces the withdrawn row in its severity slot, and the row SAYS so.
        let all = list_conformance_rules_json(&db_path, None, true).expect("lists");
        assert_eq!(ids(&all), ["POL-200", "PAT-201", "PAT-200"]);
        let rows: Vec<Value> = serde_json::from_str(&all).unwrap();
        assert_eq!(rows[1]["retired"], true, "the retired row is marked");

        // steering_type facet: a pre-steering row counts as "architecture" (the model default) …
        let arch =
            list_conformance_rules_json(&db_path, Some("architecture"), false).expect("lists");
        assert_eq!(ids(&arch), ["POL-200", "PAT-200"]);
        // … and is excluded by every other type.
        let sec = list_conformance_rules_json(&db_path, Some("security"), false).expect("lists");
        assert_eq!(ids(&sec), Vec::<String>::new());

        // Unknown type fails closed — never an empty array impersonating "no such rules".
        let bad = list_conformance_rules_json(&db_path, Some("archtecture"), false)
            .expect_err("a typo'd steering type must reject");
        assert!(
            bad.reason.contains("unknown steering type"),
            "error names the problem: {}",
            bad.reason
        );
    }

    /// AC (steering import binding): [`steering_import_json`] — the exact code path
    /// `steeringImport` runs on the libuv worker thread — lands a mixed 3-entry batch against a
    /// temp store THROUGH THE SINGLE-WRITER ACTOR, per-entry fail-closed:
    /// - a good frontmattered doc imports, minting BOTH its rules (ids in doc order);
    /// - a good ready-rule JSON imports under its own id;
    /// - a malformed doc (no frontmatter fence) rejects ALONE with its reason — the other two
    ///   entries land anyway (fail-closed per entry, never per batch);
    /// - all three entries omitted `steering_type`, so the batch `default_type` applied — the
    ///   imported rules are listable under that type with the ids they were minted under.
    #[test]
    fn steering_import_lands_per_entry_results_over_a_temp_store() {
        hermetic_spool();

        let db_path = temp_store_path("steering-import");
        let dispatcher: Arc<dyn Dispatcher + Send + Sync> = Arc::new(StubDispatcher);
        let core = wicked_core::Core::spawn_with_engine(
            db_path.clone(),
            dispatcher,
            Arc::new(StubStepRunner),
        );

        let good_doc = "---\n\
                        id: DOC-AUTH\n\
                        title: Auth steering rules\n\
                        ---\n\
                        \n\
                        ## Rules\n\
                        \n\
                        - PAT-100 (error): Sessions must expire within 24 hours.\n\
                        - PAT-101 (warn): Login attempts are rate-limited.\n";
        let batch = serde_json::json!({
            "default_type": "security",
            "entries": [
                { "kind": "doc", "name": "auth-rules.md", "content": good_doc },
                { "kind": "rule", "rule": {
                    "id": "SEC-CUSTOM-1",
                    "rule_type": "pattern",
                    "statement": "Secrets never land in logs.",
                    "severity": "critical",
                    "confidence": 0.9,
                } },
                { "kind": "doc", "name": "broken.md", "content": "just prose, no fence" },
            ],
        });

        let json = steering_import_json(&core, &batch.to_string()).expect("the batch resolves");
        drop(core); // writes are committed per upsert; the reads below use fresh RO connections
        let rows: Vec<Value> = serde_json::from_str(&json).expect("binding emits valid JSON");
        assert_eq!(rows.len(), 3, "one result per entry, batch order");

        // Entry 0 — the good doc: imported, minting BOTH rule ids in doc order.
        assert_eq!(rows[0]["index"], 0);
        assert_eq!(rows[0]["name"], "auth-rules.md");
        assert_eq!(rows[0]["status"], "imported");
        assert_eq!(rows[0]["ids"], serde_json::json!(["PAT-100", "PAT-101"]));
        assert!(
            rows[0].get("error").is_none(),
            "an imported entry carries no error"
        );

        // Entry 1 — the ready rule: imported under its own id; a rule entry echoes no name.
        assert_eq!(rows[1]["index"], 1);
        assert_eq!(rows[1]["status"], "imported");
        assert_eq!(rows[1]["ids"], serde_json::json!(["SEC-CUSTOM-1"]));
        assert!(rows[1].get("name").is_none(), "rule entries have no name");

        // Entry 2 — the malformed doc: rejected WITH its reason, minting nothing.
        assert_eq!(rows[2]["index"], 2);
        assert_eq!(rows[2]["name"], "broken.md");
        assert_eq!(rows[2]["status"], "rejected");
        let reason = rows[2]["error"]
            .as_str()
            .expect("rejected names its reason");
        assert!(
            reason.contains("frontmatter"),
            "the reason says what was wrong: {reason}"
        );
        assert!(
            rows[2].get("ids").is_none(),
            "a rejected entry mints nothing"
        );

        // The imported rules are LISTABLE with their steering_type: every entry omitted the
        // field, so the batch default_type ("security") rode onto each minted rule.
        let listed = list_conformance_rules_json(&db_path, Some("security"), false).expect("lists");
        let listed: Vec<Value> = serde_json::from_str(&listed).expect("valid JSON");
        let mut ids: Vec<&str> = listed
            .iter()
            .map(|r| r["id"].as_str().expect("rows carry an id"))
            .collect();
        ids.sort_unstable();
        // The engine seeds the `mcp-defaults` posture rules (steering_type security) at boot
        // (DES-MCP-TOOLS-001 §4.3), the `editor-defaults` rules (EP-K1), and the shipped
        // `mcp-server` guidance pack (core#804) whose security rules are MCPS-1004/1005; they
        // list beside the imported ones.
        assert_eq!(
            ids,
            [
                "EDITOR-BUILTIN",
                "EDITOR-BUILTIN-DOC-MEDIA",
                "EDITOR-BUILTIN-PAGE-MEDIA",
                "EDITOR-BUILTIN-THEME",
                "EDITOR-GRANTS",
                "EDITOR-OPEN-DEFAULTS",
                "MCP-FIRST-USE",
                "MCP-MODE-ASK-WRITE",
                "MCP-POSTURE-READ",
                "MCP-POSTURE-WRITE",
                "MCPS-1004",
                "MCPS-1005",
                "PAT-100",
                "PAT-101",
                "SEC-CUSTOM-1"
            ]
        );
        for row in listed
            .iter()
            .filter(|r| !r["id"].as_str().unwrap_or("").starts_with("MCP-"))
        {
            assert_eq!(
                row["steering_type"], "security",
                "the batch default_type landed on {}",
                row["id"]
            );
        }
        // And the doc-minted rows kept their ingest provenance (`<name>@<blob sha>#<id>` refs).
        let pat = listed
            .iter()
            .find(|r| r["id"] == "PAT-100")
            .expect("PAT-100 listed");
        let doc_ref = pat["provenance"]["ref"]
            .as_str()
            .expect("doc rules carry a ref");
        assert!(
            doc_ref.starts_with("auth-rules.md@") && doc_ref.ends_with("#PAT-100"),
            "provenance ref is the ingest spelling: {doc_ref}"
        );
    }

    /// AC (rulesets binding): [`list_rule_sets_json`] — the exact code path `listRuleSets` runs —
    /// answers `[]` on an unseeded store (crew's wiki meta reads the array LENGTH as
    /// `ruleset_count`, so an empty store must be an honest 0-length array, valid JSON) and, once
    /// AW-13 groupings are registered, one domain-sorted row per RuleSet parent carrying its
    /// `Contains` membership.
    #[test]
    fn list_rule_sets_reports_grouping_rows() {
        hermetic_spool();

        let db_path = temp_store_path("list-rulesets");
        {
            let store = wicked_apps_core::open_store(Some(&db_path)).expect("store opens");
            // Unseeded: an honest empty array, not an error and not `null`.
            drop(store);
            let empty = list_rule_sets_json(&db_path).expect("lists over an unseeded store");
            let rows: Vec<Value> = serde_json::from_str(&empty).expect("valid JSON");
            assert!(rows.is_empty(), "unseeded store reports zero rulesets");

            let mut store = wicked_apps_core::open_store(Some(&db_path)).expect("store reopens");
            for (id, sev) in [
                ("PAT-300", "warn"),
                ("PAT-301", "error"),
                ("POL-300", "critical"),
            ] {
                wicked_governance::register_rule(&mut store, &wire_rule(id, sev))
                    .expect("rule registers");
            }
            wicked_governance::register_rule_sets(
                &mut store,
                &[
                    wicked_governance::RuleSetGrouping {
                        domain: "event-grammar".to_string(),
                        rule_ids: vec!["PAT-300".to_string(), "PAT-301".to_string()],
                    },
                    wicked_governance::RuleSetGrouping {
                        domain: "agent-behavior".to_string(),
                        rule_ids: vec!["POL-300".to_string()],
                    },
                ],
            )
            .expect("groupings register");
        }

        let json = list_rule_sets_json(&db_path).expect("lists rulesets");
        let rows: Vec<Value> = serde_json::from_str(&json).expect("binding emits valid JSON");
        assert_eq!(rows.len(), 2, "one row per RuleSet parent");
        // Domain-sorted, membership resolved to rule ids through the store.
        assert_eq!(rows[0]["domain"], "agent-behavior");
        assert_eq!(rows[0]["rule_count"], 1);
        assert_eq!(rows[0]["rule_ids"], serde_json::json!(["POL-300"]));
        assert_eq!(rows[1]["domain"], "event-grammar");
        assert_eq!(rows[1]["rule_count"], 2);
        assert_eq!(
            rows[1]["rule_ids"],
            serde_json::json!(["PAT-300", "PAT-301"])
        );
    }

    /// AC (evals bindings): `governanceEvals` / `governanceCorpusImport` are 1:1 passthroughs of
    /// wicked-core's JSON-string eval seams — this drives THOSE EXACT SEAMS (the closures the
    /// napi methods run on the libuv worker thread) against a temp rules store + temp knowledge
    /// db, and pins the wire fields crew's `/testing/evals` routes pass through verbatim:
    /// - import: `{ imported, scope: "evals:<name>", embedded }`, with `embedded` verified true
    ///   (the default hash embedder stores vectors on write);
    /// - eval: `{ results: [{ sample{id,description,kind,steering_type}, expected, fired,
    ///   verdict }], summary{total,caught,gaps,false_positives}, degraded,
    ///   rule_coverage{exercised,unexercised,recall_only,per_type} }`, run against the
    ///   imported `evals:` scope with a real deny policy firing through the gate path;
    /// - fail-closed: an unknown steering type and a non-`evals:` corpus name both reject with
    ///   the engine's reason (crew's 400 lane), never an empty report.
    #[test]
    fn governance_evals_bindings_pass_the_pinned_wire_shapes_through() {
        hermetic_spool();

        // A temp rules store with one decide-lane policy: deny `push --force` in build.
        let db_path = temp_store_path("gov-evals");
        {
            let mut store = wicked_apps_core::open_store(Some(&db_path)).expect("store opens");
            let policy: wicked_governance::Policy = serde_json::from_value(serde_json::json!({
                "id": "GOV-FORCE-PUSH",
                "kind": "development",
                "applies_to": ["build"],
                "effect": "deny",
                "trigger": { "contains": "push\\s+--force" },
                "criteria": "history on shared branches is append-only",
                "severity": "high",
                "rule": "never force-push a shared branch",
            }))
            .expect("the wire-shape policy parses");
            wicked_governance::register_policy(&mut store, &policy).expect("policy registers");
        }

        // A temp knowledge db — NEVER the operator's ~/.wicked-estate/knowledge.db.
        let know_dir = std::env::temp_dir().join(format!(
            "wicked-core-ts-gov-evals-know-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&know_dir);
        std::fs::create_dir_all(&know_dir).expect("temp knowledge dir");
        let know_db = know_dir
            .join("knowledge.db")
            .to_str()
            .expect("utf-8")
            .to_string();

        // Import a 2-sample corpus through the EXACT seam `governanceCorpusImport` wraps.
        let samples = serde_json::json!([
            {
                "id": "dev-force-push",
                "description": "force-push to a shared branch",
                "kind": "bad",
                "steering_type": "development",
                "signals": { "phase": "build", "tool": "Bash",
                             "content": "git push --force origin main" },
            },
            {
                "id": "dev-small-pr",
                "description": "a plain feature-branch push",
                "kind": "good",
                "steering_type": "development",
                "signals": { "phase": "build", "tool": "Bash",
                             "content": "git push origin fix/null-guard" },
            },
        ]);
        let receipt_json = wicked_core::governance_corpus_import(
            &serde_json::json!({ "name": "smoke", "samples": samples, "knowledgeDb": know_db })
                .to_string(),
        )
        .expect("the corpus imports");
        let receipt: Value = serde_json::from_str(&receipt_json).expect("receipt is valid JSON");
        assert_eq!(receipt["imported"], 2);
        assert_eq!(receipt["scope"], "evals:smoke");
        assert_eq!(
            receipt["embedded"], true,
            "the default hash embedder stores vectors on write"
        );

        // Eval the imported scope through the EXACT seam `governanceEvals` wraps.
        let report_json = wicked_core::governance_evals(
            &serde_json::json!({
                "type": "development",
                "corpus": "evals:smoke",
                "knowledgeDb": know_db,
                "dbPath": db_path,
            })
            .to_string(),
        )
        .expect("the eval runs");
        let report: Value = serde_json::from_str(&report_json).expect("report is valid JSON");
        assert_eq!(report["summary"]["total"], 2);
        assert_eq!(
            report["summary"]["caught"], 2,
            "bad sample denied + good sample allowed are both caught"
        );
        assert_eq!(report["summary"]["gaps"], 0);
        assert_eq!(report["summary"]["false_positives"], 0);
        assert!(
            report["degraded"].is_string() || report["degraded"].is_null(),
            "degraded is ALWAYS serialized: \"facet-only\" | null, got {}",
            report["degraded"]
        );
        let results = report["results"].as_array().expect("results is an array");
        assert_eq!(results.len(), 2, "one row per sample");
        // Rows come back sorted by sample id (scope loads sort); pin the wire fields per row.
        let bad = &results[0];
        assert_eq!(bad["sample"]["id"], "dev-force-push");
        assert_eq!(bad["sample"]["kind"], "bad");
        assert_eq!(bad["sample"]["steering_type"], "development");
        assert!(bad["sample"]["description"].is_string());
        assert_eq!(bad["expected"], "deny");
        assert_eq!(bad["verdict"], "caught");
        assert_eq!(
            bad["fired"],
            serde_json::json!(["GOV-FORCE-PUSH"]),
            "the deny fired through the REAL gate path"
        );
        let good = &results[1];
        assert_eq!(good["sample"]["id"], "dev-small-pr");
        assert_eq!(good["expected"], "allow");
        assert_eq!(good["verdict"], "caught");
        assert_eq!(good["fired"], serde_json::json!([]));
        // Rule coverage (core#394) rides the same report, snake_case: the one decide-lane rule
        // fired for a sample, nothing is unexercised, nothing is recall-only.
        let coverage = &report["rule_coverage"];
        assert_eq!(coverage["exercised"], 1);
        assert_eq!(coverage["unexercised"], serde_json::json!([]));
        assert_eq!(coverage["recall_only"], 0);
        assert_eq!(
            coverage["per_type"]["development"],
            serde_json::json!({ "exercised": 1, "unexercised": 0 })
        );
        assert_eq!(
            coverage["per_type"].as_object().map(|m| m.len()),
            Some(7),
            "the per-type rollup always carries all seven steering types"
        );

        // Fail-closed (crew's 400 lane): unknown steering type / non-`evals:` corpus reject.
        let bad_type = wicked_core::governance_evals(
            &serde_json::json!({ "type": "archtecture", "dbPath": db_path,
                                 "knowledgeDb": know_db })
            .to_string(),
        )
        .expect_err("a typo'd steering type must reject");
        assert!(
            bad_type.to_string().contains("unknown steering type"),
            "error names the problem: {bad_type}"
        );
        let bad_corpus = wicked_core::governance_evals(
            &serde_json::json!({ "corpus": "smoke", "dbPath": db_path, "knowledgeDb": know_db })
                .to_string(),
        )
        .expect_err("a corpus name outside the evals: scope must reject");
        assert!(
            bad_corpus.to_string().contains("evals:"),
            "error names the required scope spelling: {bad_corpus}"
        );
    }
}
