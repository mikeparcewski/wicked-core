//! Presets (DES-TEAMING-002 §8.4, seam C2): a preset is ONLY a saved phase selection — a named
//! `steps[]` over the phase catalog — stored as a row in the core estate store.
//!
//! Rows are `Node(Other("plan_preset"))` with `{name, scope, steps[], created_by, updated_at}`,
//! where `scope` is `"global"` or `"project:<id>"`. They are written through
//! `Core::{put_preset, delete_preset, list_presets}` (the actor is the single writer) and read at
//! launch by [`resolve`], which is what makes `LaunchSpec.workflow` name a preset: the campaign
//! driver, the bus launch bridge and `Core::launch_run` all reach the same actor resolver, so no
//! launcher resolves a preset itself.
//!
//! Built-in presets are code data (`crate::catalog::builtin_presets`), written to the store at
//! boot by [`seed_builtins`] (idempotent by name, `created_by: "builtin"`). A user cannot delete a
//! built-in or overwrite it globally; a project-scoped preset of the same name shadows it for that
//! project only.

use serde::{Deserialize, Serialize};
use wicked_apps_core::{
    synthetic_symbol, FromNode, GraphRead, GraphStore, Language, Location, Node, NodeKind, Span,
    ToNode, SYMBOL_SCHEME,
};

use crate::plan::PlanStep;

/// Node-kind for a preset row.
pub const PLAN_PRESET: &str = "plan_preset";
/// The scope of a preset every project sees.
pub const GLOBAL_SCOPE: &str = "global";
/// `created_by` of a seeded built-in.
pub const BUILTIN_CREATED_BY: &str = "builtin";

/// One stored preset (DES-TEAMING-002 §8.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preset {
    /// The name a launch's `workflow` field names.
    pub name: String,
    /// `"global"` or `"project:<id>"`.
    pub scope: String,
    /// The saved phase selection.
    pub steps: Vec<PlanStep>,
    /// `"builtin"` for a seeded built-in; otherwise the writing surface.
    pub created_by: String,
    /// Last write (unix millis).
    pub updated_at: i64,
    /// Delete tombstone (unix millis): the store has no node deletion, so a deleted preset is a
    /// row with this set, and it never lists or resolves. A later put clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<i64>,
    /// (X-MIG M11) The instruments a launch of this SAVED preset requires, when its writer derived it
    /// from a workflow that requires more than the defaults (`gate-phase` copies its base's). `None`
    /// = the defaults. A built-in's own come from the catalog, never from this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_instruments: Option<Vec<String>>,
    /// (DES-CHAT-FIRST-001 C2) A short display name (`"Build a feature"`). Display data only, never
    /// part of the composed def. A built-in's comes from the catalog
    /// ([`crate::catalog::builtin_preset_descriptor`]), stamped when a listing reads the row; a saved
    /// preset has none today. Absent on the wire when unset, so an older reader sees no new key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// (C2) One line on what the workflow does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// (C2) 2–4 short phrases saying when to pick it. Empty (absent on the wire) when unset.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub use_when: Vec<String>,
}

impl Preset {
    /// The row with its built-in descriptor stamped (DES-CHAT-FIRST-001 C2): only a row that IS the
    /// seeded built-in (`created_by: "builtin"`) gets one, so a saved preset that shadows a built-in's
    /// name (globally or in a project) shows its own row, undescribed, and is listed by name.
    fn with_builtin_descriptor(mut self) -> Self {
        if self.created_by == BUILTIN_CREATED_BY {
            if let Some(d) = crate::catalog::builtin_preset_descriptor(&self.name) {
                self.title = Some(d.title.to_string());
                self.summary = Some(d.summary.to_string());
                self.use_when = d.use_when.iter().map(|s| s.to_string()).collect();
            }
        }
        self
    }
}

/// What a caller asks to save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetSpec {
    pub name: String,
    /// `None` ⇒ global; `Some(id)` ⇒ `project:<id>` (the project must exist).
    pub project_id: Option<String>,
    pub steps: Vec<PlanStep>,
    /// The writing surface (`api`, `studio`, …). `"builtin"` is reserved.
    pub created_by: String,
}

/// Why a preset write was refused. Every variant has a stable [`reason`](PresetError::reason)
/// token, which leads the message so a caller across the napi string boundary can match on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresetError {
    /// The name is not `[A-Za-z0-9._-]{1,64}`.
    InvalidName(String),
    /// A global write or a delete aimed at a built-in.
    BuiltinReadonly(String),
    /// (DES-APPS-001 K0) A write, in any scope, of a name only a built-in may hold: the Apps
    /// presets run as fixed plans with their own governance, so no saved preset may shadow them.
    ReservedName(String),
    /// `created_by: "builtin"` from a caller.
    ReservedCreatedBy,
    /// The project scope names no project.
    UnknownProject(String),
    /// The steps do not compose (the named catalog refusal).
    InvalidSteps(String),
}

impl PresetError {
    pub fn reason(&self) -> &'static str {
        match self {
            PresetError::InvalidName(_) => "preset_invalid_name",
            PresetError::BuiltinReadonly(_) => "preset_builtin_readonly",
            PresetError::ReservedName(_) => "preset_reserved_name",
            PresetError::ReservedCreatedBy => "preset_reserved_created_by",
            PresetError::UnknownProject(_) => "preset_unknown_project",
            PresetError::InvalidSteps(_) => "preset_invalid_steps",
        }
    }
}

impl std::fmt::Display for PresetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let r = self.reason();
        match self {
            PresetError::InvalidName(n) => write!(
                f,
                "{r}: preset name `{n}` must be 1-64 characters of letters, digits, `.`, `_` or `-`"
            ),
            PresetError::BuiltinReadonly(n) if crate::apps::is_apps_preset(n) => write!(
                f,
                "{r}: `{n}` is a built-in Apps preset — it cannot be deleted, overwritten or \
                 shadowed in any scope"
            ),
            PresetError::BuiltinReadonly(n) => write!(
                f,
                "{r}: `{n}` is a built-in preset — it cannot be deleted or overwritten globally; \
                 save a project-scoped preset of that name to shadow it for one project"
            ),
            PresetError::ReservedName(n) => write!(
                f,
                "{r}: `{n}` is reserved for the built-in Apps preset in every scope — a saved \
                 preset cannot shadow it"
            ),
            PresetError::ReservedCreatedBy => {
                write!(
                    f,
                    "{r}: created_by `builtin` is reserved for seeded built-ins"
                )
            }
            PresetError::UnknownProject(p) => write!(f, "{r}: no project `{p}`"),
            PresetError::InvalidSteps(e) => write!(f, "{r}: {e}"),
        }
    }
}
impl std::error::Error for PresetError {}

/// The scope string for a project id (`None` ⇒ global).
pub fn scope_for(project_id: Option<&str>) -> String {
    match project_id {
        Some(p) => format!("project:{p}"),
        None => GLOBAL_SCOPE.to_string(),
    }
}

fn row_id(scope: &str, name: &str) -> String {
    format!("{scope}/{name}")
}

impl ToNode for Preset {
    fn node_kind() -> &'static str {
        PLAN_PRESET
    }
    fn to_node(&self) -> Node {
        let id = row_id(&self.scope, &self.name);
        let mut node = Node::new(
            synthetic_symbol(PLAN_PRESET, &id),
            NodeKind::Other(PLAN_PRESET.to_string()),
            self.name.clone(),
            Language::new(SYMBOL_SCHEME),
            Location::new(format!("{PLAN_PRESET}/{id}"), Span::ZERO),
        );
        if let serde_json::Value::Object(map) =
            serde_json::to_value(self).expect("Preset serializes to JSON")
        {
            node.metadata = map;
        }
        node
    }
}

impl FromNode for Preset {
    fn from_node(node: &Node) -> anyhow::Result<Self> {
        match &node.kind {
            NodeKind::Other(k) if k == PLAN_PRESET => {}
            other => anyhow::bail!("expected NodeKind::Other({PLAN_PRESET:?}), got {other:?}"),
        }
        serde_json::from_value(serde_json::Value::Object(node.metadata.clone()))
            .map_err(|e| anyhow::anyhow!("node {} is not a valid Preset: {e}", node.name))
    }
}

/// `[A-Za-z0-9._-]{1,64}` — every workflow id in use today fits, and `:` (per-run def ids) and
/// `/` (the row id separator) cannot appear.
fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// The name `gate-phase` saves a gated copy of `workflow` under: `<phase>-gated-<workflow>`, or —
/// when that would not be a valid preset name (over 64 characters) — `gated-<16 hex of
/// sha256(workflow NUL phase)>`, deterministic per pair (codex r2 on core#871).
pub fn gated_preset_name(workflow: &str, phase: &str) -> String {
    use sha2::{Digest, Sha256};
    let readable = format!("{phase}-gated-{workflow}");
    if valid_name(&readable) {
        return readable;
    }
    let digest = format!(
        "{:x}",
        Sha256::digest(format!("{workflow}\0{phase}").as_bytes())
    );
    format!("gated-{}", &digest[..16])
}

fn is_builtin_name(name: &str) -> bool {
    crate::catalog::builtin_presets()
        .iter()
        .any(|(n, _)| *n == name)
}

/// The live row at `(scope, name)`, if any.
fn get_row(store: &dyn GraphRead, scope: &str, name: &str) -> anyhow::Result<Option<Preset>> {
    let Some(node) = store.get_node(&synthetic_symbol(PLAN_PRESET, &row_id(scope, name)))? else {
        return Ok(None);
    };
    let preset = Preset::from_node(&node)?;
    Ok((preset.deleted_at.is_none()).then_some(preset))
}

/// (Test fixture, X-MIG M11) A built-in preset's def as the engine composes it on a launch — the
/// shipped def a test reads now that no built-in def or `workflows/*.json` copy remains.
#[cfg(test)]
pub(crate) fn builtin_preset_def(name: &str) -> crate::workflow::WorkflowDef {
    let preset = Preset {
        name: name.to_string(),
        scope: GLOBAL_SCOPE.to_string(),
        steps: crate::catalog::builtin_preset(name)
            .unwrap_or_else(|| panic!("`{name}` is a built-in preset")),
        created_by: BUILTIN_CREATED_BY.to_string(),
        updated_at: 0,
        deleted_at: None,
        required_instruments: None,
        title: None,
        summary: None,
        use_when: Vec::new(),
    };
    compose_preset(&preset).unwrap_or_else(|e| panic!("built-in preset `{name}` composes: {e}"))
}

/// Compose a preset's steps over the catalog into the def a launch runs. The def is named after
/// the preset, so the run reports the name it launched.
pub fn compose_preset(
    preset: &Preset,
) -> Result<crate::workflow::WorkflowDef, crate::plan::PlanRefusal> {
    let plan = crate::plan::PlanSteps {
        steps: preset.steps.clone(),
        ..crate::plan::PlanSteps::default()
    };
    let mut def = crate::plan::compose(crate::catalog::catalog(), &plan)?;
    def.id = preset.name.clone();
    Ok(def)
}

/// Write the built-in presets to the store (boot). Idempotent by name: a row that already holds
/// the built-in's steps is not rewritten. A live global row a USER saved under a name that later
/// became a built-in (e.g. `chat`, a built-in since DES-TEAMING-002 M3) is kept as saved and named
/// on stderr — seeding never destroys a user's preset. Returns the names written.
pub fn seed_builtins(store: &mut dyn GraphStore, now_ms: i64) -> anyhow::Result<Vec<String>> {
    let mut rows = Vec::new();
    for (name, steps) in crate::catalog::builtin_presets() {
        let current = get_row(store, GLOBAL_SCOPE, name)?;
        if let Some(saved) = current
            .as_ref()
            .filter(|p| p.created_by != BUILTIN_CREATED_BY)
        {
            // (DES-APPS-001 K0) An Apps name is reserved: such a row never launches as saved.
            if crate::apps::is_apps_preset(name) {
                eprintln!(
                    "wicked-core: the saved global preset `{name}` (created_by `{}`) holds a \
                     reserved Apps preset name; every launch of `{name}` is refused until it is \
                     deleted (the built-in is seeded at the next boot after that).",
                    saved.created_by
                );
                continue;
            }
            eprintln!(
                "wicked-core: the saved global preset `{name}` (created_by `{}`) holds a built-in \
                 preset's name; it is kept and launches as saved. Delete it to get the built-in \
                 at the next boot.",
                saved.created_by
            );
            continue;
        }
        if current
            .as_ref()
            .is_some_and(|p| p.created_by == BUILTIN_CREATED_BY && p.steps == steps)
        {
            continue;
        }
        rows.push(Preset {
            name: name.to_string(),
            scope: GLOBAL_SCOPE.to_string(),
            steps,
            created_by: BUILTIN_CREATED_BY.to_string(),
            updated_at: now_ms,
            deleted_at: None,
            required_instruments: None,
            title: None,
            summary: None,
            use_when: Vec::new(),
        });
    }
    if !rows.is_empty() {
        let nodes: Vec<Node> = rows.iter().map(ToNode::to_node).collect();
        crate::domain::put_nodes(store, &nodes)?;
    }
    Ok(rows.into_iter().map(|p| p.name).collect())
}

/// Save a preset (create or replace in its scope). Refused for a bad name, the reserved
/// `created_by`, an unknown project, steps that do not compose, and a global write to a built-in's
/// name (a project-scoped one shadows it instead).
pub fn put_preset(
    store: &mut dyn GraphStore,
    spec: PresetSpec,
    now_ms: i64,
) -> anyhow::Result<Preset> {
    put_preset_requiring(store, spec, None, now_ms)
}

/// [`put_preset`], saving the instruments a launch of the preset requires (`None` = the defaults):
/// what `gate-phase` uses so a gated copy of a QE-required workflow keeps its contract.
pub fn put_preset_requiring(
    store: &mut dyn GraphStore,
    spec: PresetSpec,
    required_instruments: Option<Vec<String>>,
    now_ms: i64,
) -> anyhow::Result<Preset> {
    if !valid_name(&spec.name) {
        return Err(PresetError::InvalidName(spec.name).into());
    }
    if spec.created_by == BUILTIN_CREATED_BY {
        return Err(PresetError::ReservedCreatedBy.into());
    }
    if crate::apps::is_apps_preset(&spec.name) {
        return Err(PresetError::ReservedName(spec.name).into());
    }
    match spec.project_id.as_deref() {
        None if is_builtin_name(&spec.name) => {
            return Err(PresetError::BuiltinReadonly(spec.name).into());
        }
        None => {}
        // `get_project` is always `None` for the synthesized `default`, so it is refused here too:
        // like members, a preset cannot be filed under a project that is never stored.
        Some(p) if crate::project::get_project(store, p)?.is_none() => {
            return Err(PresetError::UnknownProject(p.to_string()).into());
        }
        Some(_) => {}
    }
    let preset = Preset {
        name: spec.name,
        scope: scope_for(spec.project_id.as_deref()),
        steps: spec.steps,
        created_by: spec.created_by,
        updated_at: now_ms,
        deleted_at: None,
        required_instruments,
        title: None,
        summary: None,
        use_when: Vec::new(),
    };
    compose_preset(&preset).map_err(|e| PresetError::InvalidSteps(e.to_string()))?;
    crate::domain::put_node(store, preset.to_node())?;
    Ok(preset)
}

/// Delete a preset in its scope (a tombstone: the store has no node deletion). `Ok(false)` = no
/// such live preset there. A built-in is refused.
pub fn delete_preset(
    store: &mut dyn GraphStore,
    name: &str,
    project_id: Option<&str>,
    now_ms: i64,
) -> anyhow::Result<bool> {
    let scope = scope_for(project_id);
    let Some(mut preset) = get_row(store, &scope, name)? else {
        return Ok(false);
    };
    if preset.created_by == BUILTIN_CREATED_BY {
        return Err(PresetError::BuiltinReadonly(name.to_string()).into());
    }
    preset.deleted_at = Some(now_ms);
    preset.updated_at = now_ms;
    crate::domain::put_node(store, preset.to_node())?;
    Ok(true)
}

/// The presets a launch in `project_id` sees, sorted by name: every live global preset, with the
/// project's row replacing the global row of the same name. `None` ⇒ the global set.
pub fn list_presets(
    store: &dyn GraphRead,
    project_id: Option<&str>,
) -> anyhow::Result<Vec<Preset>> {
    let query = wicked_estate_core::SymbolQuery {
        kinds: vec![NodeKind::Other(PLAN_PRESET.to_string())],
        ..Default::default()
    };
    let project_scope = project_id.map(|p| scope_for(Some(p)));
    let mut by_name: std::collections::BTreeMap<String, Preset> = Default::default();
    let mut rows: Vec<Preset> = store
        .find_symbols(&query)?
        .iter()
        .filter_map(|n| Preset::from_node(n).ok())
        .filter(|p| p.deleted_at.is_none())
        .filter(|p| p.scope == GLOBAL_SCOPE || Some(&p.scope) == project_scope.as_ref())
        .collect();
    // Global first, so the project's row overwrites it by name.
    rows.sort_by_key(|p| p.scope != GLOBAL_SCOPE);
    for p in rows {
        by_name.insert(p.name.clone(), p);
    }
    Ok(by_name
        .into_values()
        .map(Preset::with_builtin_descriptor)
        .collect())
}

/// The preset a launch naming `name` in `project_id` runs: the project's live row, else the
/// global one. `None` ⇒ no preset of that name (the caller falls back to the registered defs).
pub fn resolve(
    store: &dyn GraphRead,
    project_id: Option<&str>,
    name: &str,
) -> anyhow::Result<Option<Preset>> {
    if let Some(p) = project_id {
        if let Some(preset) = get_row(store, &scope_for(Some(p)), name)? {
            return Ok(Some(preset.with_builtin_descriptor()));
        }
    }
    Ok(get_row(store, GLOBAL_SCOPE, name)?.map(Preset::with_builtin_descriptor))
}

/// (QE acceptance) The instruments a launch of preset `name` requires: a built-in's declaration
/// ([`crate::catalog::builtin_preset_instruments`]) when the preset that resolves IS the built-in;
/// for a saved preset, the instruments its writer saved (`None` = the defaults), including one that
/// shadows a built-in's name.
pub(crate) fn required_instruments(
    store: &dyn GraphRead,
    project_id: Option<&str>,
    name: &str,
) -> anyhow::Result<Option<Vec<String>>> {
    Ok(resolve(store, project_id, name)?.and_then(|p| {
        if p.created_by == BUILTIN_CREATED_BY {
            crate::catalog::builtin_preset_instruments(&p.name)
        } else {
            p.required_instruments
        }
    }))
}

/// Every live preset of every scope (global and each project's) — what a check over "any phase a
/// run can carry" reads, since a project preset launches in its project only.
pub fn list_all_presets(store: &dyn GraphRead) -> anyhow::Result<Vec<Preset>> {
    let query = wicked_estate_core::SymbolQuery {
        kinds: vec![NodeKind::Other(PLAN_PRESET.to_string())],
        ..Default::default()
    };
    Ok(store
        .find_symbols(&query)?
        .iter()
        .filter_map(|n| Preset::from_node(n).ok())
        .filter(|p| p.deleted_at.is_none())
        .map(Preset::with_builtin_descriptor)
        .collect())
}

#[cfg(test)]
#[path = "preset_old_domain_row.rs"]
mod old_domain_row;

#[cfg(test)]
mod tests {
    use super::*;
    use wicked_apps_core::open_store;

    /// (J6 C1b) A store seeded before J6 v3 holds the old 9-step `domain-extraction` built-in row
    /// (main's own preset, through the store's own writer: [`old_domain_row`]). The row still
    /// decodes (its `repeat_from` and `domain_coverage` step included), and the next boot's seed
    /// replaces it in place with the two-step preset. Fails if seeding skipped a built-in row whose
    /// steps changed, or if the old row stopped decoding.
    #[test]
    fn an_old_nine_step_domain_row_is_replaced_in_place_by_the_seed() {
        let mut store = mem_store();
        let old = Preset {
            name: "domain-extraction".into(),
            scope: GLOBAL_SCOPE.into(),
            steps: old_domain_row::domain_extraction_preset(),
            created_by: BUILTIN_CREATED_BY.into(),
            updated_at: 1,
            deleted_at: None,
            required_instruments: None,
            title: None,
            summary: None,
            use_when: Vec::new(),
        };
        assert_eq!(old.steps.len(), 9);
        crate::domain::put_nodes(&mut store, &[old.to_node()]).unwrap();
        let before = get_row(&store, GLOBAL_SCOPE, "domain-extraction")
            .unwrap()
            .expect("the old row decodes");
        assert_eq!(before.steps, old.steps);
        let seeded = seed_builtins(&mut store, 2).unwrap();
        assert!(
            seeded.iter().any(|n| n == "domain-extraction"),
            "{seeded:?}"
        );
        let after = get_row(&store, GLOBAL_SCOPE, "domain-extraction")
            .unwrap()
            .unwrap();
        assert_eq!(
            after
                .steps
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            [crate::catalog::DOMAIN_RUN_STEP, "domain-graph"]
        );
        assert_eq!(after.created_by, BUILTIN_CREATED_BY);
        assert_eq!(after.updated_at, 2);
        // a second boot leaves it be
        assert!(!seed_builtins(&mut store, 3)
            .unwrap()
            .iter()
            .any(|n| n == "domain-extraction"));
    }

    fn mem_store() -> wicked_apps_core::SqliteStore {
        open_store(Some(":memory:")).unwrap()
    }

    fn understand_only() -> Vec<PlanStep> {
        vec![PlanStep {
            catalog: "understand".into(),
            id: "u".into(),
            ..Default::default()
        }]
    }

    fn user(name: &str, project: Option<&str>) -> PresetSpec {
        PresetSpec {
            name: name.into(),
            project_id: project.map(str::to_string),
            steps: understand_only(),
            created_by: "api".into(),
        }
    }

    #[test]
    fn a_preset_round_trips_through_its_node() {
        let p = Preset {
            name: "my-flow".into(),
            scope: "project:proj_1".into(),
            steps: understand_only(),
            created_by: "studio".into(),
            updated_at: 7,
            deleted_at: None,
            required_instruments: None,
            title: Some("My flow".into()),
            summary: Some("Does my thing.".into()),
            use_when: vec!["when I need it".into()],
        };
        let node = p.to_node();
        assert_eq!(node.kind, NodeKind::Other("plan_preset".into()));
        assert_eq!(Preset::from_node(&node).unwrap(), p);
    }

    #[test]
    fn seeding_is_idempotent_by_name() {
        let mut store = mem_store();
        assert_eq!(
            seed_builtins(&mut store, 10).unwrap(),
            [
                "analyze",
                "analyze-codebase",
                "apps-publish",
                "apps-turn",
                "apps-turn-solo",
                "bug",
                "capture-learnings",
                "chat",
                "compliance-review",
                "decide",
                "demo",
                "demo-human-review",
                "docs",
                "domain-extraction",
                "editor-plugin",
                "feature",
                "infrastructure",
                "interactive-chat",
                "interactive-draft",
                "interactive-draft-sourced",
                "interactive-edit",
                "investigate-incident",
                "learn",
                "map-requirements",
                "mcp-server",
                "migration",
                "modernize",
                "onboarding",
                "plan",
                "privacy-review",
                "qe-author-tests",
                "reconstruct",
                "refactor",
                "release",
                "review-change",
                "risk-analysis",
                "run-cost",
                "scaffold",
                "security-review",
                "sourced-report",
                "steering-author",
                "suite-health",
                "test-analysis",
                "test-plan",
                "validate-docs",
                "workflow-author"
            ]
        );
        assert!(seed_builtins(&mut store, 20).unwrap().is_empty());
        let f = resolve(&store, None, "feature").unwrap().unwrap();
        assert_eq!((f.created_by.as_str(), f.updated_at), ("builtin", 10));
    }

    #[test]
    fn seeding_repairs_a_stale_builtin_row() {
        let mut store = mem_store();
        let stale = Preset {
            name: "feature".into(),
            scope: GLOBAL_SCOPE.into(),
            steps: understand_only(),
            created_by: BUILTIN_CREATED_BY.into(),
            updated_at: 1,
            deleted_at: None,
            required_instruments: None,
            title: None,
            summary: None,
            use_when: Vec::new(),
        };
        crate::domain::put_node(&mut store, stale.to_node()).unwrap();
        assert_eq!(
            seed_builtins(&mut store, 5).unwrap(),
            [
                "analyze",
                "analyze-codebase",
                "apps-publish",
                "apps-turn",
                "apps-turn-solo",
                "bug",
                "capture-learnings",
                "chat",
                "compliance-review",
                "decide",
                "demo",
                "demo-human-review",
                "docs",
                "domain-extraction",
                "editor-plugin",
                "feature",
                "infrastructure",
                "interactive-chat",
                "interactive-draft",
                "interactive-draft-sourced",
                "interactive-edit",
                "investigate-incident",
                "learn",
                "map-requirements",
                "mcp-server",
                "migration",
                "modernize",
                "onboarding",
                "plan",
                "privacy-review",
                "qe-author-tests",
                "reconstruct",
                "refactor",
                "release",
                "review-change",
                "risk-analysis",
                "run-cost",
                "scaffold",
                "security-review",
                "sourced-report",
                "steering-author",
                "suite-health",
                "test-analysis",
                "test-plan",
                "validate-docs",
                "workflow-author"
            ]
        );
        let f = resolve(&store, None, "feature").unwrap().unwrap();
        assert_eq!(f.steps.len(), 6);
    }

    /// Review finding (codex, #639): a global preset a user saved as `chat` before `chat` became a
    /// built-in is kept as saved, not overwritten into an undeletable built-in.
    #[test]
    fn seeding_keeps_a_saved_user_preset_under_a_new_builtin_name() {
        let mut store = mem_store();
        let saved = Preset {
            name: "chat".into(),
            scope: GLOBAL_SCOPE.into(),
            steps: understand_only(),
            created_by: "studio".into(),
            updated_at: 1,
            deleted_at: None,
            required_instruments: None,
            title: None,
            summary: None,
            use_when: Vec::new(),
        };
        crate::domain::put_node(&mut store, saved.to_node()).unwrap();
        assert_eq!(
            seed_builtins(&mut store, 5).unwrap(),
            [
                "analyze",
                "analyze-codebase",
                "apps-publish",
                "apps-turn",
                "apps-turn-solo",
                "bug",
                "capture-learnings",
                "compliance-review",
                "decide",
                "demo",
                "demo-human-review",
                "docs",
                "domain-extraction",
                "editor-plugin",
                "feature",
                "infrastructure",
                "interactive-chat",
                "interactive-draft",
                "interactive-draft-sourced",
                "interactive-edit",
                "investigate-incident",
                "learn",
                "map-requirements",
                "mcp-server",
                "migration",
                "modernize",
                "onboarding",
                "plan",
                "privacy-review",
                "qe-author-tests",
                "reconstruct",
                "refactor",
                "release",
                "review-change",
                "risk-analysis",
                "run-cost",
                "scaffold",
                "security-review",
                "sourced-report",
                "steering-author",
                "suite-health",
                "test-analysis",
                "test-plan",
                "validate-docs",
                "workflow-author"
            ]
        );
        assert_eq!(resolve(&store, None, "chat").unwrap(), Some(saved.clone()));
        assert!(
            delete_preset(&mut store, "chat", None, 6).unwrap(),
            "still the user's to delete"
        );
        assert_eq!(
            seed_builtins(&mut store, 7).unwrap(),
            ["chat"],
            "the built-in fills the freed name"
        );
        assert_eq!(
            resolve(&store, None, "chat").unwrap().unwrap().created_by,
            "builtin"
        );
    }

    #[test]
    fn names_are_checked() {
        for ok in [
            "feature",
            "domain-graph-slice",
            "qe.author_tests",
            &"a".repeat(64),
        ] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in ["", "a b", "run:plan-1", "a/b", &"a".repeat(65)] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn the_reserved_created_by_is_refused() {
        let mut store = mem_store();
        let mut spec = user("x", None);
        spec.created_by = BUILTIN_CREATED_BY.into();
        let err = put_preset(&mut store, spec, 1).unwrap_err();
        assert_eq!(
            err.downcast_ref::<PresetError>(),
            Some(&PresetError::ReservedCreatedBy)
        );
    }

    #[test]
    fn a_put_after_a_delete_revives_the_name() {
        let mut store = mem_store();
        put_preset(&mut store, user("x", None), 1).unwrap();
        assert!(delete_preset(&mut store, "x", None, 2).unwrap());
        assert!(resolve(&store, None, "x").unwrap().is_none());
        put_preset(&mut store, user("x", None), 3).unwrap();
        let x = resolve(&store, None, "x").unwrap().unwrap();
        assert_eq!((x.updated_at, x.deleted_at), (3, None));
    }

    #[test]
    fn a_preset_cannot_be_filed_under_the_synthesized_default_project() {
        let mut store = mem_store();
        let err = put_preset(
            &mut store,
            user("x", Some(crate::project::DEFAULT_PROJECT_ID)),
            1,
        )
        .unwrap_err();
        assert!(matches!(
            err.downcast_ref::<PresetError>(),
            Some(PresetError::UnknownProject(_))
        ));
        assert!(
            list_presets(&store, Some(crate::project::DEFAULT_PROJECT_ID))
                .unwrap()
                .iter()
                .all(|p| p.scope != "project:default")
        );
    }

    #[test]
    fn a_saved_preset_requires_the_instruments_its_writer_saved_and_lists_in_every_scope() {
        // codex r1 on core#871: `gate-phase` saves a gated copy of `feature`; it must keep
        // `feature`'s QE contract, and a project preset's step ids are known to the deny check.
        let mut store = mem_store();
        seed_builtins(&mut store, 1).unwrap();
        let qe = crate::catalog::builtin_preset_instruments("feature").unwrap();
        put_preset_requiring(&mut store, user("gated", None), Some(qe.clone()), 2).unwrap();
        put_preset(&mut store, user("plain", None), 2).unwrap();
        assert_eq!(
            required_instruments(&store, None, "gated").unwrap(),
            Some(qe.clone())
        );
        assert_eq!(required_instruments(&store, None, "plain").unwrap(), None);
        assert_eq!(
            required_instruments(&store, None, "feature").unwrap(),
            Some(qe)
        );

        let pid = crate::project::create_project(&mut store, "alpha", None, 1)
            .unwrap()
            .id;
        let mut spec = user("proj-only", Some(&pid));
        spec.steps[0].id = "project-audit".into();
        put_preset(&mut store, spec, 3).unwrap();
        assert!(list_presets(&store, None)
            .unwrap()
            .iter()
            .all(|p| p.name != "proj-only"));
        assert!(list_all_presets(&store)
            .unwrap()
            .iter()
            .any(|p| p.steps.iter().any(|st| st.id == "project-audit")));
    }

    #[test]
    fn a_gated_name_is_always_a_valid_preset_name() {
        assert_eq!(
            gated_preset_name("feature", "design"),
            "design-gated-feature"
        );
        let long = "a".repeat(64);
        let n = gated_preset_name(&long, "design");
        assert!(valid_name(&n), "{n}");
        assert!(n.starts_with("gated-") && n.len() == 22);
        assert_eq!(n, gated_preset_name(&long, "design"));
        assert_ne!(n, gated_preset_name(&long, "build"));
    }

    /// DES-CHAT-FIRST-001 C2: a listing carries every built-in's descriptor, read from the catalog,
    /// on an existing store whose rows were seeded without one (no rewrite needed).
    #[test]
    fn a_listing_carries_every_builtin_descriptor() {
        let mut store = mem_store();
        seed_builtins(&mut store, 1).unwrap();
        // The stored rows carry no descriptor: it is stamped on read, never seeded.
        let raw = get_row(&store, GLOBAL_SCOPE, "feature").unwrap().unwrap();
        assert_eq!((raw.title.as_deref(), raw.use_when.len()), (None, 0));
        let listed = list_presets(&store, None).unwrap();
        assert_eq!(listed.len(), crate::catalog::builtin_presets().len());
        for p in &listed {
            let d = crate::catalog::builtin_preset_descriptor(&p.name).unwrap();
            assert_eq!(p.title.as_deref(), Some(d.title), "{}", p.name);
            assert_eq!(p.summary.as_deref(), Some(d.summary), "{}", p.name);
            assert_eq!(p.use_when, d.use_when, "{}", p.name);
        }
        let feature = resolve(&store, None, "feature").unwrap().unwrap();
        assert_eq!(feature.title.as_deref(), Some("Build a feature"));
        assert!(list_all_presets(&store)
            .unwrap()
            .iter()
            .all(|p| p.title.is_some()));
        // On the wire: the three keys, beside the row's own.
        let wire = serde_json::to_value(&feature).unwrap();
        assert_eq!(wire["title"], "Build a feature");
        assert!(wire["summary"].is_string());
        assert!(wire["use_when"].as_array().is_some_and(|a| a.len() >= 2));
    }

    /// C2: a saved preset (a project row shadowing `feature`, a user's global `chat`) shows its own
    /// row, undescribed — listed by name — and its wire carries none of the three keys.
    #[test]
    fn a_saved_preset_has_no_descriptor_even_under_a_builtin_name() {
        let mut store = mem_store();
        seed_builtins(&mut store, 1).unwrap();
        let pid = crate::project::create_project(&mut store, "alpha", None, 1)
            .unwrap()
            .id;
        put_preset(&mut store, user("feature", Some(&pid)), 2).unwrap();
        put_preset(&mut store, user("mine", None), 2).unwrap();
        let in_project = list_presets(&store, Some(&pid)).unwrap();
        let shadow = in_project.iter().find(|p| p.name == "feature").unwrap();
        assert_eq!(shadow.scope, format!("project:{pid}"));
        assert_eq!(
            (
                shadow.title.as_ref(),
                shadow.summary.as_ref(),
                shadow.use_when.len()
            ),
            (None, None, 0)
        );
        let wire = serde_json::to_value(shadow).unwrap();
        for key in ["title", "summary", "use_when"] {
            assert!(wire.get(key).is_none(), "{key} on {wire}");
        }
        let mine = resolve(&store, None, "mine").unwrap().unwrap();
        assert_eq!(mine.title, None);
        assert!(resolve(&store, Some(&pid), "feature")
            .unwrap()
            .unwrap()
            .title
            .is_none());
        // Outside the project the built-in is described as usual.
        assert!(resolve(&store, None, "feature")
            .unwrap()
            .unwrap()
            .title
            .is_some());
    }

    /// C2: a row written before the fields existed reads back with none (serde defaults).
    #[test]
    fn a_row_without_descriptor_keys_still_reads() {
        let row = serde_json::json!({
            "name": "old", "scope": "global", "steps": [{"catalog": "understand", "id": "u"}],
            "created_by": "api", "updated_at": 1
        });
        let p: Preset = serde_json::from_value(row).unwrap();
        assert_eq!((p.title, p.summary, p.use_when.len()), (None, None, 0));
    }

    #[test]
    fn a_project_row_shadows_only_its_project() {
        let mut store = mem_store();
        seed_builtins(&mut store, 1).unwrap();
        let pid = crate::project::create_project(&mut store, "alpha", None, 1)
            .unwrap()
            .id;
        put_preset(&mut store, user("feature", Some(&pid)), 2).unwrap();
        assert_eq!(
            resolve(&store, Some(&pid), "feature")
                .unwrap()
                .unwrap()
                .steps
                .len(),
            1
        );
        assert_eq!(
            resolve(&store, None, "feature")
                .unwrap()
                .unwrap()
                .steps
                .len(),
            6
        );
        assert_eq!(
            resolve(&store, Some("other"), "feature")
                .unwrap()
                .unwrap()
                .steps
                .len(),
            6
        );
        let listed: Vec<_> = list_presets(&store, Some(&pid))
            .unwrap()
            .into_iter()
            .map(|p| (p.name, p.scope))
            .collect();
        assert_eq!(
            listed,
            [
                ("analyze".to_string(), GLOBAL_SCOPE.to_string()),
                ("analyze-codebase".to_string(), GLOBAL_SCOPE.to_string()),
                ("apps-publish".to_string(), GLOBAL_SCOPE.to_string()),
                ("apps-turn".to_string(), GLOBAL_SCOPE.to_string()),
                ("apps-turn-solo".to_string(), GLOBAL_SCOPE.to_string()),
                ("bug".to_string(), GLOBAL_SCOPE.to_string()),
                ("capture-learnings".to_string(), GLOBAL_SCOPE.to_string()),
                ("chat".to_string(), GLOBAL_SCOPE.to_string()),
                ("compliance-review".to_string(), GLOBAL_SCOPE.to_string()),
                ("decide".to_string(), GLOBAL_SCOPE.to_string()),
                ("demo".to_string(), GLOBAL_SCOPE.to_string()),
                ("demo-human-review".to_string(), GLOBAL_SCOPE.to_string()),
                ("docs".to_string(), GLOBAL_SCOPE.to_string()),
                ("domain-extraction".to_string(), GLOBAL_SCOPE.to_string()),
                ("editor-plugin".to_string(), GLOBAL_SCOPE.to_string()),
                ("feature".to_string(), format!("project:{pid}")),
                ("infrastructure".to_string(), GLOBAL_SCOPE.to_string()),
                ("interactive-chat".to_string(), GLOBAL_SCOPE.to_string()),
                ("interactive-draft".to_string(), GLOBAL_SCOPE.to_string()),
                (
                    "interactive-draft-sourced".to_string(),
                    GLOBAL_SCOPE.to_string()
                ),
                ("interactive-edit".to_string(), GLOBAL_SCOPE.to_string()),
                ("investigate-incident".to_string(), GLOBAL_SCOPE.to_string()),
                ("learn".to_string(), GLOBAL_SCOPE.to_string()),
                ("map-requirements".to_string(), GLOBAL_SCOPE.to_string()),
                ("mcp-server".to_string(), GLOBAL_SCOPE.to_string()),
                ("migration".to_string(), GLOBAL_SCOPE.to_string()),
                ("modernize".to_string(), GLOBAL_SCOPE.to_string()),
                ("onboarding".to_string(), GLOBAL_SCOPE.to_string()),
                ("plan".to_string(), GLOBAL_SCOPE.to_string()),
                ("privacy-review".to_string(), GLOBAL_SCOPE.to_string()),
                ("qe-author-tests".to_string(), GLOBAL_SCOPE.to_string()),
                ("reconstruct".to_string(), GLOBAL_SCOPE.to_string()),
                ("refactor".to_string(), GLOBAL_SCOPE.to_string()),
                ("release".to_string(), GLOBAL_SCOPE.to_string()),
                ("review-change".to_string(), GLOBAL_SCOPE.to_string()),
                ("risk-analysis".to_string(), GLOBAL_SCOPE.to_string()),
                ("run-cost".to_string(), GLOBAL_SCOPE.to_string()),
                ("scaffold".to_string(), GLOBAL_SCOPE.to_string()),
                ("security-review".to_string(), GLOBAL_SCOPE.to_string()),
                ("sourced-report".to_string(), GLOBAL_SCOPE.to_string()),
                ("steering-author".to_string(), GLOBAL_SCOPE.to_string()),
                ("suite-health".to_string(), GLOBAL_SCOPE.to_string()),
                ("test-analysis".to_string(), GLOBAL_SCOPE.to_string()),
                ("test-plan".to_string(), GLOBAL_SCOPE.to_string()),
                ("validate-docs".to_string(), GLOBAL_SCOPE.to_string()),
                ("workflow-author".to_string(), GLOBAL_SCOPE.to_string()),
            ]
        );
    }

    #[test]
    fn the_composed_def_is_named_after_the_preset() {
        let p = Preset {
            name: "my-flow".into(),
            scope: GLOBAL_SCOPE.into(),
            steps: understand_only(),
            created_by: "api".into(),
            updated_at: 0,
            deleted_at: None,
            required_instruments: None,
            title: None,
            summary: None,
            use_when: Vec::new(),
        };
        let def = compose_preset(&p).unwrap();
        assert_eq!(def.id, "my-flow");
        assert_eq!(def.phases.len(), 1);
    }
}
