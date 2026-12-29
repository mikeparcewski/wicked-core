//! The worker Read fence over crew's state home as an EXPLICIT, tested denylist (skills keystone
//! design v3.1 §1; core#396 review passes 2 and 3).
//!
//! # Why a registry and not a blanket
//!
//! Every worker is fenced off from the daemon's state home — the operational store, the event
//! log, the audit log, the project graphs: `Read(<state home>/**)` for the file tools. The
//! published skills snapshot a worker is handed (`WICKED_SKILLS_SNAPSHOT`) lives under that SAME
//! root — `<state home>/skills/snapshots/<gen>/` — because the skills root is one of crew's stores
//! and the operator keeps ONE storage root. Claude's deny rules win over any allow, so no allow
//! rule can open the snapshot under a blanket deny: the deny itself must not cover it.
//!
//! Pass 1 solved that by ENUMERATING the state home's siblings at launch and denying each one —
//! which fails open: an entry created after the listing is unfenced, a listing error leaves a
//! level unfenced, and an unspellable name is skipped. So the rule list is STATIC — this module's
//! registry, embedded from [`REGISTRY_JSON`] (the same file crew mirrors and audits against its
//! own stores) — and the launch-time listing only ever REFUSES: an entry the registry does not
//! classify fails the launch by name ([`read_rules_around_snapshot`]). Fail closed, never widen;
//! no runtime enumeration builds a rule.
//!
//! # Which directory IS the state home (pass 3; design v3.4 §2)
//!
//! Pass 2 recognized the state home by its default basename, `~/.wicked-crew` — so a daemon
//! running on a custom state home (`crewStateHome()` is the `--db` parent: a scratch daemon on
//! `/private/tmp/crew-state`, say) handed a snapshot from `/private/tmp/crew-state/skills/
//! snapshots/1` that passed the fence without that daemon's sibling stores ever being classified
//! or denied. The state home is DERIVED from the snapshot itself, and from NOTHING else: a
//! published generation is `<state home>/skills/snapshots/<gen>` by contract (the parent literally
//! `snapshots`, the grandparent literally `skills`), so the state home is three components up from
//! the resolved (canonical) root ([`of_snapshot`]) — and a snapshot whose ancestors do not have
//! that shape is a config error naming the path, never "not under the fence". The engine reads
//! exactly ONE skills input, `WICKED_SKILLS_SNAPSHOT`; the round-4 companion variable
//! (`WICKED_CREW_STATE_HOME`, "passed alongside") is RETIRED as an engine input (v3.4 §2) and is
//! not read anywhere — crew's engine-env stops exporting it. The default `~/.wicked-crew` keeps
//! its blanket rule whenever it is not the state home in play. Residual, stated: a CUSTOM state
//! home is fenced only through a snapshot handed from it — with no snapshot handed (the live-cache
//! rung) nothing derives it, and only the default directory is fenced.
//!
//! Every classified top-level entry is also checked for its ACTUAL kind (codex round 6): the
//! registry declares each entry `file`, `dir` or `file-with-sidecars`, and the launch-time listing
//! `lstat`s each entry it classified — a symlink of any name, a directory named `audit.log`, a
//! file named `daemon-x` — refuses the launch naming the entry. The rule emitted for an entry
//! follows its DECLARED kind (`/**` for anything that can have children), so an entry whose kind
//! on disk disagrees would otherwise pass admission and receive a rule that does not cover it.
//!
//! The only non-denied path under the state home is the HANDED `skills/snapshots/<gen>/` — and
//! only that one (design v3.3 §1; codex round 4). `skills/snapshots/` is the ONE directory listed
//! at launch to BUILD rules: one deny per sibling entry — every older and newer generation, every
//! staging and temp entry mid-publish — in addition to the static registry rules, and it fails
//! closed: an unlistable slot refuses the launch, and so does an entry that is neither a
//! generation directory nor a recognised staging name. A worker handed generation 7 cannot read
//! generation 6 (nor the skills a later publish disabled) — round 3 left every sibling readable,
//! which exceeded the single-generation exception v3.1 grants.
//!
//! # Every name the store can create under `skills/` is registered, with its kind (v3.5 §2)
//!
//! A launch admitted WHILE a crew mutation is parked sees the store's transient names — a
//! `.staging-*` park-and-place directory at the skills root, a `manifest.json.tmp-*` commit
//! file, a `snapshots/.staging-*` generation being written, a `snapshots/.tmp-current-*` link
//! before its rename — beside the settled ones (`baseline/`, `effective/`, `manifest.json`,
//! `current`, `.uv-cache/`, `refused/`, the read slot). The registry lists EVERY one of them
//! (`denied_children`; a trailing `*` is a prefix pattern), and `denied_children_kinds` declares
//! each name's on-disk kind (`dir` / `file` / `link`) and whether it is transient — crew's
//! `src/skills/root-names.ts` is the source of truth, its tests assert equality with the fixture,
//! and core mirrors the fixture byte-for-byte. The launch-time listing of the skills root and of
//! the read slot classifies each child by NAME (pattern) and by KIND (`lstat`): a name no pattern
//! covers refuses the launch (a transient name missing from the registry would be a live race
//! between a publish and a launch — codex round 9), and so does a kind that disagrees with the
//! declaration (a `current` that is a directory, a `.staging-*` that is a file, a
//! `.tmp-current-*` that is not a link). A recognised transient present at launch is admitted
//! and denied like everything else under the skills root: the static pattern rule covers it, and
//! a read-slot sibling gets its own rule pair.
//!
//! Residuals, stated: a top-level entry created WHILE a session runs is fenced at the next launch
//! (crew is the only writer of that directory, and the listing refuses it then); a generation
//! published while a session runs is readable by that session until its next launch —
//! generations are immutable and hold only the enabled skills of a newer publish.
//!
//! # An unregistered entry is a CONFIGURATION error, said at boot and at intake (core#411)
//!
//! Fail-closed-by-name is right, but WHERE it fired was wrong: at the run's first worker launch —
//! after a planning council and the intake gate — as a `SkillsError::Config` the runner turned into
//! a failed unit, which the failure-triage judge then labelled "triage judge errored" and escalated
//! with an "Approve to retry" that could only fail again (wicked-crew#497, F-032/F-033). The daemon
//! booted green throughout. Twice in one day that shape cost every governed run on a host: the
//! acceptance rig's `WICKED_WORKFLOWS_DIR=<state home>/workflows` (F-RC1-011) and a
//! `skills.fixture-debris-…` directory left in the operator's live state home (F-RC2-020). So the
//! same classification now has two EARLIER, TYPED surfaces beside the launch-time refusal, which
//! stays as the last line: [`survey`] lists EVERY unregistered entry at once (the fence stops at the
//! first, and removing `interactive` only moved the rig's refusal to `workflows`);
//! [`intake_fence`] runs it in `Core::launch_run`'s synchronous fast path and refuses with
//! [`StateHomeConfigError`] — no session persisted, nothing planned, no judge; and
//! [`preflight_state_home`] is the engine call crew makes at `serve` so the daemon reports the
//! blocker before anyone launches. Every message is in operator terms — the entry, the state
//! home, the variable, what to do — and none cites a repository fixture path. Entries an OPERATOR
//! variable can place under the state home (`workflows`, `steering-inbox`) are
//! registered so a pre-existing placement is fenced rather than refusing every launch; crew
//! refuses to boot with such a variable pointed inside the state home. Debris is deliberately NOT
//! patterned: a quarantine-by-rename inside the state home is what the fence must refuse.

use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use serde_json::Value;

/// The DEFAULT state home's directory name under `$HOME` — always a fenced entry
/// (`execute_wrapped::DENIED_HOME_SUBDIRS` lists it), and the state home in play only when the
/// handed snapshot's derived state home is that very directory.
pub(crate) const DEFAULT_STATE_HOME_DIRNAME: &str = ".wicked-crew";

/// The OPERATIONAL state home of the engine's own database (codex round 8; design v3.4 §2 stands —
/// no new environment input): crew's `stateHomeOfDb` is `dirname(resolve(dbPath))`, the `--db`
/// parent, `~/.wicked-crew` without `--db` — so the canonical parent directory of the store the
/// engine was spawned on IS the daemon's state home, and it is fenced on EVERY launch (registry
/// rules when a handed snapshot derives it, the blanket otherwise), whether or not a snapshot is
/// handed. `None` for a store that is not a file (`:memory:`, a `postgres://` URL). A parent that
/// cannot be canonicalized yet is spelled absolute, unresolved.
pub(crate) fn operational_home_of_db(db_path: &str) -> Option<PathBuf> {
    if db_path.is_empty() || db_path == ":memory:" || db_path.contains("://") {
        return None;
    }
    let db = PathBuf::from(db_path);
    let parent = db.parent()?;
    let abs = if parent.as_os_str().is_empty() {
        std::env::current_dir().ok()?
    } else if parent.is_absolute() {
        parent.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(parent)
    };
    Some(
        std::fs::canonicalize(&abs)
            .map(crate::skills_snapshot::simplify_verbatim)
            .unwrap_or(abs),
    )
}

/// The registry, embedded so the binary and the fixture crew mirrors cannot drift: the test
/// suite parses this same text, and `tests/fixtures/state-home-subtrees.json` is the file crew
/// copies into `packages/crew/tests/fixtures/`.
pub(crate) const REGISTRY_JSON: &str = include_str!("../tests/fixtures/state-home-subtrees.json");

/// How an entry claims a top-level name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Claim {
    /// The exact name.
    Name(String),
    /// The name and every sidecar sharing its prefix (`core.db`, `core.db-wal`, `core.db.events`).
    Prefix(String),
}

/// The on-disk kind the registry declares for a denied child of the skills root (v3.5 §2),
/// judged by `lstat`: a `link` IS a symlink (crew's `current` pointer, a `snapshots/
/// .tmp-current-*` link before its rename); a `dir` or `file` is never one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChildKind {
    Dir,
    File,
    Link,
}

impl ChildKind {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "dir" => Some(Self::Dir),
            "file" => Some(Self::File),
            "link" => Some(Self::Link),
            _ => None,
        }
    }

    fn spelled(self) -> &'static str {
        match self {
            Self::Dir => "dir",
            Self::File => "file",
            Self::Link => "link",
        }
    }
}

/// What the registry declares about one denied child: its kind, and whether the name is a
/// TRANSIENT one a parked crew mutation leaves behind (`.staging-*`, `manifest.json.tmp-*`,
/// `snapshots/.staging-*`, `snapshots/.tmp-current-*`) rather than a settled store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChildSpec {
    pub kind: ChildKind,
    pub transient: bool,
}

/// One registered top-level entry of the state home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub claim: Claim,
    /// `file`, `dir` or `file-with-sidecars` — decides whether a `/**` rule is emitted.
    pub kind: String,
    /// The skills root only: the child directory whose generations are the read slot
    /// (`snapshots`), and the children denied beneath the entry. A child spelled with a `/` is a
    /// PATTERN below the slot (`snapshots/.staging-*`); a trailing `*` matches any suffix, at the
    /// root (`.staging-*`, `manifest.json.tmp-*`) as below the slot.
    pub read_slot: Option<String>,
    pub denied_children: Vec<String>,
    /// Every denied child's declared kind and transience (v3.5 §2) — keyed by the child's exact
    /// spelling in `denied_children`; the parser requires the two to cover each other exactly.
    pub denied_children_kinds: std::collections::BTreeMap<String, ChildSpec>,
}

impl Entry {
    /// The top-level name this entry is spelled by in a rule (`core.db*` for a prefix).
    fn rule_name(&self) -> String {
        match &self.claim {
            Claim::Name(n) => n.clone(),
            Claim::Prefix(p) => format!("{p}*"),
        }
    }

    fn claims(&self, top_level: &str) -> bool {
        match &self.claim {
            Claim::Name(n) => n == top_level,
            Claim::Prefix(p) => top_level.starts_with(p.as_str()),
        }
    }
}

/// The parsed registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Registry {
    pub version: u64,
    pub entries: Vec<Entry>,
}

impl Registry {
    /// The entry that classifies `top_level`, or `None` — the launch is then refused.
    pub(crate) fn classify(&self, top_level: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.claims(top_level))
    }

    /// The entry carrying the read slot (the skills root).
    pub(crate) fn skills_entry(&self) -> Option<&Entry> {
        self.entries.iter().find(|e| e.read_slot.is_some())
    }

    /// `(skills root name, read slot name)` — the two components that, with a generation, make
    /// the shape `<state home>/skills/snapshots/<gen>`. `None` when the registry names no slot.
    fn slot_shape(&self) -> Option<(&str, &str)> {
        let skills = self.skills_entry()?;
        let Claim::Name(name) = &skills.claim else {
            return None;
        };
        Some((name.as_str(), skills.read_slot.as_deref()?))
    }
}

/// Parse a registry document. Strict: every entry has exactly one of `name`/`prefix`, a `kind`,
/// and at most one entry carries a `read_slot`; a malformed registry is a reason to keep the
/// blanket fence, never to guess.
pub(crate) fn parse_registry(json: &str) -> Result<Registry, String> {
    let doc: Value = serde_json::from_str(json).map_err(|e| format!("not valid JSON: {e}"))?;
    let version = doc
        .get("version")
        .and_then(Value::as_u64)
        .ok_or("no numeric `version`")?;
    let raw = doc
        .get("entries")
        .and_then(Value::as_array)
        .ok_or("no `entries` array")?;
    let mut entries = Vec::with_capacity(raw.len());
    let mut slots = 0usize;
    for (i, e) in raw.iter().enumerate() {
        let name = e.get("name").and_then(Value::as_str);
        let prefix = e.get("prefix").and_then(Value::as_str);
        let claim = match (name, prefix) {
            (Some(n), None) if !n.is_empty() => Claim::Name(n.to_string()),
            (None, Some(p)) if !p.is_empty() => Claim::Prefix(p.to_string()),
            _ => {
                return Err(format!(
                    "entries[{i}] must have exactly one of `name`/`prefix`"
                ))
            }
        };
        let kind = e
            .get("kind")
            .and_then(Value::as_str)
            .filter(|k| ["file", "dir", "file-with-sidecars"].contains(k))
            .ok_or_else(|| format!("entries[{i}] has no `kind` of file/dir/file-with-sidecars"))?
            .to_string();
        let read_slot = e
            .get("read_slot")
            .and_then(Value::as_str)
            .map(str::to_string);
        if read_slot.is_some() {
            slots += 1;
        }
        // Strict (Copilot, review pass 7): a `denied_children` that is not an array, or an entry
        // that is not a string, is a parse error — never silently dropped, which would change the
        // fence without an obvious failure.
        let denied_children: Vec<String> = match e.get("denied_children") {
            None => Vec::new(),
            Some(Value::Array(a)) => a
                .iter()
                .enumerate()
                .map(|(j, c)| {
                    c.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| format!("entries[{i}] denied_children[{j}] is not a string"))
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(format!("entries[{i}] `denied_children` is not an array")),
        };
        if read_slot.is_none() && !denied_children.is_empty() {
            return Err(format!(
                "entries[{i}] lists `denied_children` without a `read_slot`"
            ));
        }
        for child in &denied_children {
            if child.is_empty()
                || child
                    .split('/')
                    .any(|c| c.is_empty() || c == "." || c == "..")
                || child.contains('\\')
                || child
                    .strip_suffix('*')
                    .is_some_and(|stem| stem.contains('*'))
            {
                return Err(format!(
                    "entries[{i}] denied child `{child}` is not a clean relative `/`-path (with at \
                     most one trailing `*`)"
                ));
            }
        }
        // v3.5 §2: every denied child declares its on-disk kind and transience, and the kinds
        // block names nothing else — a name added to one list and not the other is a parse
        // error, never a child the launch-time listing cannot classify.
        let mut denied_children_kinds = std::collections::BTreeMap::new();
        match e.get("denied_children_kinds") {
            None if denied_children.is_empty() => {}
            None => {
                return Err(format!(
                    "entries[{i}] lists `denied_children` without `denied_children_kinds` (v3.5 \
                     §2: every denied child declares its kind)"
                ))
            }
            Some(Value::Object(kinds)) => {
                for (child, spec) in kinds {
                    if !denied_children.iter().any(|c| c == child) {
                        return Err(format!(
                            "entries[{i}] denied_children_kinds names `{child}`, which is not a \
                             denied child"
                        ));
                    }
                    let kind = spec
                        .get("kind")
                        .and_then(Value::as_str)
                        .and_then(ChildKind::parse)
                        .ok_or_else(|| {
                            format!(
                                "entries[{i}] denied_children_kinds[`{child}`] has no `kind` of \
                                 dir/file/link"
                            )
                        })?;
                    let transient =
                        spec.get("transient")
                            .and_then(Value::as_bool)
                            .ok_or_else(|| {
                                format!(
                                    "entries[{i}] denied_children_kinds[`{child}`] has no boolean \
                                 `transient`"
                                )
                            })?;
                    denied_children_kinds.insert(child.clone(), ChildSpec { kind, transient });
                }
                for child in &denied_children {
                    if !denied_children_kinds.contains_key(child) {
                        return Err(format!(
                            "entries[{i}] denied child `{child}` has no entry in \
                             `denied_children_kinds`"
                        ));
                    }
                }
            }
            Some(_) => {
                return Err(format!(
                    "entries[{i}] `denied_children_kinds` is not an object"
                ))
            }
        }
        entries.push(Entry {
            claim,
            kind,
            read_slot,
            denied_children,
            denied_children_kinds,
        });
    }
    if slots > 1 {
        return Err("more than one entry carries a `read_slot`".to_string());
    }
    Ok(Registry { version, entries })
}

/// The embedded registry, parsed once. `Err` ⇒ the fence stays a blanket (fail closed) and the
/// reason is logged by the caller; the test suite makes this unreachable for a shipped binary.
pub(crate) fn registry() -> Result<&'static Registry, &'static str> {
    static PARSED: OnceLock<Result<Registry, String>> = OnceLock::new();
    PARSED
        .get_or_init(|| parse_registry(REGISTRY_JSON))
        .as_ref()
        .map_err(String::as_str)
}

fn normal(c: Component<'_>) -> Option<&str> {
    match c {
        Component::Normal(s) => s.to_str(),
        _ => None,
    }
}

/// The state home a snapshot root sits in, by SHAPE alone (pure — nothing on disk is consulted):
/// `root` is `<state home>/skills/snapshots/<gen>` — the registry's skills root, its read slot,
/// then one generation whose name does not start with `.` (staging and temp dirs are not
/// generations) — and the state home is the ancestor three components up. `None` for any other
/// spelling, the filesystem root included. The root is expected canonical (a published snapshot
/// is pinned to its real path at load), so the derived state home is canonical too.
pub(crate) fn of_snapshot(root: &Path) -> Option<PathBuf> {
    let (skills_name, slot) = registry().ok()?.slot_shape()?;
    let mut back = root.components().rev();
    let gen = normal(back.next()?)?;
    if gen.starts_with('.') {
        return None;
    }
    if normal(back.next()?)? != slot || normal(back.next()?)? != skills_name {
        return None;
    }
    let home = root.ancestors().nth(3)?;
    // The filesystem root (or a bare Windows prefix) is not anyone's state home.
    home.parent()?;
    Some(home.to_path_buf())
}

/// The state home of a published snapshot at `root` (canonical), derived from its shape alone
/// ([`of_snapshot`]; design v3.4 §2): `<state home>/skills/snapshots/<gen>` — the parent literally
/// the registry's read slot (`snapshots`), the grandparent literally the skills root (`skills`).
/// Any other spelling is a config error naming the path. Nothing else is consulted — the engine
/// reads one skills input and no companion variable.
pub(crate) fn derive(root: &Path) -> Result<PathBuf, String> {
    of_snapshot(root).ok_or_else(|| {
        format!(
            "its path `{}` does not have the shape `<state home>/{}/{}/<gen>` that crew publishes \
             generations in (the parent must be `{}`, the grandparent `{}`) — the worker Read \
             fence over the daemon's state home is derived from that shape and from nothing else, \
             so a snapshot anywhere else cannot be fenced around; publish it under the state \
             home's skills root and pass that concrete generation path",
            root.display(),
            skills_name_or_default(),
            slot_or_default(),
            slot_or_default(),
            skills_name_or_default()
        )
    })
}

fn skills_name_or_default() -> String {
    registry()
        .ok()
        .and_then(|r| r.slot_shape())
        .map_or_else(|| "skills".to_string(), |(n, _)| n.to_string())
}

fn slot_or_default() -> String {
    registry()
        .ok()
        .and_then(|r| r.slot_shape())
        .map_or_else(|| "snapshots".to_string(), |(_, s)| s.to_string())
}

/// The ONE canonical spelling every containment and identity comparison in the fence uses:
/// `canonicalize` (every link resolved) with the Windows `\\?\` verbatim prefix dropped
/// (`skills_snapshot::simplify_verbatim`) — the same normalization a snapshot root gets at load
/// (`canonical_root`), the live cache at discovery, and the operational home at spawn
/// (`operational_home_of_db`). Comparing a SIMPLIFIED root against an UNSIMPLIFIED canonical
/// directory let `base_under` miss a root that sits under a denied directory on Windows (Copilot,
/// review pass 12 — fail-open on that OS only, `fence_check` did not refuse); both sides of every
/// such comparison now come through here. `None` when `p` cannot be resolved.
pub(crate) fn canonical_spelling(p: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(p)
        .ok()
        .map(crate::skills_snapshot::simplify_verbatim)
}

/// Is `root` `dir` itself or below it — judged on SPELLINGS, both sides stripped of any verbatim
/// prefix first (`\\?\C:\x` and `C:\x` are one directory), with `dir` a WHOLE-component prefix
/// (`C:\u\.claude2` is not under `C:\u\.claude`). `seps` are the characters that end a component:
/// `MAIN_SEPARATOR` in production; a test passes the other OS's separator to exercise a
/// Windows-shaped case on every OS. Pure — touches no filesystem; the callers canonicalize first.
pub(crate) fn under_spelled(root: &str, dir: &str, seps: &[char]) -> bool {
    let root = crate::skills_snapshot::simplify_verbatim_str(root);
    let dir = crate::skills_snapshot::simplify_verbatim_str(dir);
    let dir = dir.trim_end_matches(seps);
    if dir.is_empty() {
        return true; // the filesystem root: everything absolute is under it
    }
    match root.strip_prefix(dir) {
        Some(rest) => rest.is_empty() || rest.starts_with(seps),
        None => false,
    }
}

/// Do `a` and `b` name the same directory — spelled identically, or resolving to the same real
/// path (a home directory that is a symlink; a `\\?\`-prefixed spelling)? Judged on
/// [`canonical_spelling`]s. A path that cannot be resolved is compared by spelling only.
pub(crate) fn same_dir(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (canonical_spelling(a), canonical_spelling(b)) {
        (Some(ra), Some(rb)) => ra == rb,
        _ => false,
    }
}

/// The spelling of `dir` that `root` sits under — `dir` itself, else its canonical spelling (a
/// home directory that is a symlink) — or `None` when `root` is not under `dir` at all. Both
/// sides are compared as spelled first, then as [`canonical_spelling`]s (review pass 12): a root
/// that IS under a denied directory cannot escape by a prefix the two spellings do not share.
pub(crate) fn base_under(dir: &Path, root: &Path) -> Option<PathBuf> {
    let seps = [std::path::MAIN_SEPARATOR];
    let under = |r: &Path, d: &Path| match (r.to_str(), d.to_str()) {
        (Some(r), Some(d)) => under_spelled(r, d, &seps),
        _ => r.starts_with(d),
    };
    if under(root, dir) {
        return Some(dir.to_path_buf());
    }
    let canonical_dir = canonical_spelling(dir)?;
    let canonical_root = canonical_spelling(root).unwrap_or_else(|| root.to_path_buf());
    under(&canonical_root, &canonical_dir).then_some(canonical_dir)
}

/// The Read rules for `state_home` with the HANDED generation (`handed_gen`, the final component
/// of the snapshot root) in its read slot as the ONLY non-denied path: one rule per registered
/// top-level entry (plus `/**` for anything that can have children); for the skills root one rule
/// per denied child (`baseline/**`, `effective/**`, `manifest.json`, `current`, `.uv-cache/**`,
/// `snapshots/.staging-*/**`, …); and — design v3.3 §1 — one rule per SIBLING entry of the read
/// slot, every entry of `skills/snapshots/` but `handed_gen`: older and newer generations,
/// staging and temp dirs mid-publish. `spell` renders a path in the permission-rule syntax
/// (`execute_wrapped::rule_path`).
///
/// FAILS CLOSED — `Err` names the reason and the caller keeps the blanket rule — when: the
/// registry does not parse; the state home, its skills root or the read slot cannot be listed; a
/// top-level entry, or a child of the skills root other than the read slot, is not classified by
/// the registry; an entry of the read slot is neither a GENERATION DIRECTORY (a real directory —
/// not a link, not a file — named by decimal digits, as crew publishes them: `000007`) nor a
/// recognised STAGING/TEMP name (the registry's `snapshots/<pattern>` denied children: `.staging-*`
/// and `.tmp-*`); or a rule path cannot be spelled. The read-slot listing is the ONE runtime
/// listing that BUILDS rules, and it only ever ADDS denies — an entry it cannot classify refuses
/// the launch rather than being left readable. Residual (accepted, documented): a generation
/// published WHILE a session runs is readable by that session until its next launch —
/// generations are immutable and contain only the enabled skills of a newer publish.
pub(crate) fn read_rules_around_snapshot(
    state_home: &Path,
    handed_gen: &str,
    spell: &dyn Fn(&Path) -> Option<String>,
) -> Result<Vec<String>, String> {
    read_rules_with_lstat(state_home, handed_gen, spell, |p| {
        std::fs::symlink_metadata(p)
    })
}

fn read_rules_with_lstat(
    state_home: &Path,
    handed_gen: &str,
    spell: &dyn Fn(&Path) -> Option<String>,
    lstat: impl Fn(&Path) -> std::io::Result<std::fs::Metadata>,
) -> Result<Vec<String>, String> {
    let registry = registry().map_err(|e| format!("the state-home registry is unusable ({e})"))?;
    let skills = registry
        .skills_entry()
        .ok_or("the state-home registry names no skills root (no entry with a `read_slot`)")?;
    let Claim::Name(skills_name) = &skills.claim else {
        return Err("the skills root must be claimed by exact `name`".to_string());
    };
    let slot = skills
        .read_slot
        .as_deref()
        .ok_or("the skills root has no `read_slot`")?;

    // A rename between listing and lstat can retire a registered temporary
    // name. Only an independently emitted static deny can cover that race.
    let inspect = |dir: &Path, name: &str, may_vanish: bool| {
        let path = dir.join(name);
        let gone = |e: &std::io::Error| may_vanish && e.kind() == std::io::ErrorKind::NotFound;
        // Recheck once. A replacement already visible must pass the same kind
        // check as any other entry, including the prohibition on unexpected links.
        let observed = match lstat(&path) {
            Err(e) if gone(&e) => lstat(&path),
            other => other,
        };
        match observed {
            Ok(meta) => Ok(Some(meta)),
            Err(e) if gone(&e) => Ok(None),
            Err(e) => Err(format!(
                "cannot inspect `{name}` under {} to check the Read fence ({e})",
                dir.display()
            )),
        }
    };

    // (a) Every top-level entry must be classified — fail closed on anything else — AND must be
    // on disk what the registry declares it to be (codex round 6): the rule emitted below follows
    // the DECLARED kind, so a directory named like a registered file (or a symlink of any name)
    // would pass admission and receive a rule that does not cover it.
    for name in list_names(state_home)? {
        if is_os_metadata(&name) {
            continue;
        }
        let Some(entry) = registry.classify(&name) else {
            return Err(unclassified(state_home, &name));
        };
        // Registered files and sidecars are denied even if absent. Never
        // apply this exception to directories or the root carrying the read slot.
        let replaceable = entry.read_slot.is_none()
            && matches!(entry.kind.as_str(), "file" | "file-with-sidecars");
        if let Some(meta) = inspect(state_home, &name, replaceable)? {
            check_entry_kind(state_home, &name, entry, &meta)?;
        }
    }
    // (b) Every child of the skills root must be the read slot itself or a denied child — by
    // NAME (an exact name, or a registered `<stem>*` pattern: `.staging-*`, `manifest.json.tmp-*`)
    // AND by KIND (v3.5 §2; codex rounds 8 and 9): `lstat` must agree with the registry's
    // declaration. `current` is the one child declared a `link` (crew's pointer), so any other
    // symlink refuses — a linked `baseline` would be walked through by a worker whose `.venv`
    // resolves into it — and a `current` that is a directory refuses too. The read slot must be a
    // real directory (a linked one would list another tree's generations). A recognised TRANSIENT
    // name present at launch — a parked crew mutation — is admitted and denied by its pattern.
    let skills_dir = state_home.join(skills_name);
    // Listing this directory is mandatory, even if it just disappeared.
    {
        let root_children = root_patterns(skills);
        for name in list_names(&skills_dir)? {
            if is_os_metadata(&name) {
                continue;
            }
            let pattern = root_children.iter().find(|p| p.matches(&name));
            let transient = name != slot && pattern.is_some_and(|p| p.spec.transient);
            let Some(meta) = inspect(&skills_dir, &name, transient)? else {
                continue;
            };
            if name == slot {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(format!(
                        "`{name}` under {} is {}, not a directory where the read slot is \
                         expected; the worker Read fence cannot classify it — the launch is \
                         refused; remove it",
                        skills_dir.display(),
                        actual_kind(&meta)
                    ));
                }
                continue;
            }
            let Some(pattern) = pattern else {
                return Err(unclassified(&skills_dir, &name));
            };
            check_child_kind(&skills_dir, &name, &meta, pattern)?;
        }
    }
    // (c) v3.3 §1: the read slot itself — the ONE listing that builds rules. Every entry but the
    // handed generation is denied by name; an entry that is neither a generation directory nor a
    // recognised staging/temp name refuses the launch, and so does an unlistable slot.
    let slot_dir = skills_dir.join(slot);
    let patterns = slot_patterns(skills, slot);
    let mut siblings: Vec<PathBuf> = Vec::new();
    for name in list_names(&slot_dir)? {
        if name == handed_gen || is_os_metadata(&name) {
            continue;
        }
        let path = slot_dir.join(&name);
        if let Some(pattern) = patterns.iter().find(|p| p.matches(&name)) {
            // (codex round 7; v3.5 §2) a recognised staging/temp NAME must be on disk what the
            // registry declares it — a `.staging-*` generation being written is a real directory,
            // a `.tmp-current-*` pointer before its rename is a link — judged by lstat; anything
            // else of that name is refused by name rather than denied as if it were what crew
            // writes.
            if let Some(meta) = inspect(&slot_dir, &name, pattern.spec.transient)? {
                check_child_kind(&slot_dir, &name, &meta, pattern)?;
            }
            // Even a vanished staging entry gets both exact denies by its listed name.
            siblings.push(path);
            continue;
        }
        if is_generation_name(&name) {
            match lstat(&path) {
                Ok(m) if m.file_type().is_symlink() => {
                    return Err(format!(
                        "`{name}` under {} is a symlink where a generation directory is expected; \
                         the worker Read fence cannot classify it — the launch is refused rather \
                         than leaving it readable; remove it (a generation is a real, immutable \
                         directory)",
                        slot_dir.display()
                    ))
                }
                Ok(m) if m.is_dir() => {
                    siblings.push(path);
                    continue;
                }
                Ok(_) => {
                    return Err(format!(
                        "`{name}` under {} is not a directory where a generation directory is \
                         expected; the worker Read fence cannot classify it — the launch is \
                         refused rather than leaving it readable; remove it",
                        slot_dir.display()
                    ))
                }
                Err(e) => {
                    return Err(format!(
                        "cannot inspect `{name}` under {} to check the Read fence ({e})",
                        slot_dir.display()
                    ))
                }
            }
        }
        return Err(format!(
            "`{name}` under {} is neither a generation directory (decimal digits) nor a \
             staging/temp entry ({}); the worker Read fence cannot classify it — the launch is \
             refused rather than leaving it readable; remove it, or publish it as a generation",
            slot_dir.display(),
            patterns
                .iter()
                .map(ChildPattern::spelled)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    // The static rules. Deterministic order: registry order, then the skills children in order,
    // then (v3.3) the read slot's siblings in listing (sorted) order.
    let mut rules = Vec::new();
    let mut push = |path: PathBuf, tree: bool| -> Result<(), String> {
        let p = spell(&path).ok_or_else(|| {
            format!(
                "the fence cannot express a deny rule for {} (non-UTF8, or it contains a \
                 backslash or a comma)",
                path.display()
            )
        })?;
        rules.push(format!("Read({p})"));
        if tree {
            rules.push(format!("Read({p}/**)"));
        }
        Ok(())
    };
    for entry in &registry.entries {
        if std::ptr::eq(entry, skills) {
            for child in &skills.denied_children {
                push(join_slashed(&skills_dir, child), true)?;
            }
            continue;
        }
        let tree = entry.kind != "file";
        push(state_home.join(entry.rule_name()), tree)?;
    }
    for sibling in siblings {
        push(sibling, true)?;
    }
    // OS metadata is ignored by the listings above, never opened: deny it at every checked level
    // (so one created after launch is fenced too) and at any depth below the read slot, handed
    // generation included, WITHOUT naming it — the ordinary snapshot files stay readable.
    let slot_dir = skills_dir.join(slot);
    for level in [state_home, skills_dir.as_path(), slot_dir.as_path()] {
        for pat in OS_METADATA_PATTERNS {
            push_metadata(&mut rules, spell, level, pat, false)?;
        }
    }
    for pat in OS_METADATA_PATTERNS {
        push_metadata(&mut rules, spell, &slot_dir, pat, true)?;
    }
    Ok(rules)
}

/// OS-generated metadata names (macOS Finder, Spotlight, Trash, FSEvents, AppleDouble; Windows
/// Explorer). Never stores and never data a worker may read: the registry listings skip them,
/// the Read fence denies them. A trailing `*` matches any suffix, else the exact name.
pub(crate) const OS_METADATA_PATTERNS: &[&str] = &[
    ".DS_Store",
    "._*",
    ".Spotlight-V100",
    ".Trashes",
    ".fseventsd",
    "Thumbs.db",
    "desktop.ini",
    "Icon\r",
];

/// Whether `name` is OS metadata ([`OS_METADATA_PATTERNS`]).
pub(crate) fn is_os_metadata(name: &str) -> bool {
    OS_METADATA_PATTERNS
        .iter()
        .any(|p| match p.strip_suffix('*') {
            Some(stem) => name.starts_with(stem),
            None => name == *p,
        })
}

/// Deny `pattern` (and its tree) under `dir`; `deep` also matches below it at any depth. The rule
/// syntax has no spelling for a control character, so `\r` is `?` there (a wider deny — safe).
fn push_metadata(
    rules: &mut Vec<String>,
    spell: &dyn Fn(&Path) -> Option<String>,
    dir: &Path,
    pattern: &str,
    deep: bool,
) -> Result<(), String> {
    let p = spell(dir).ok_or_else(|| {
        format!(
            "the fence cannot express a deny rule for {} (non-UTF8, or it contains a backslash \
             or a comma)",
            dir.display()
        )
    })?;
    let pattern = pattern.replace('\r', "?");
    let at = if deep { "**/" } else { "" };
    rules.push(format!("Read({p}/{at}{pattern})"));
    rules.push(format!("Read({p}/{at}{pattern}/**)"));
    Ok(())
}

/// The ACTUAL kind of a classified top-level entry must be the registry's DECLARED kind (codex
/// round 6), judged by `lstat` — never a following stat: `file` ⇒ a regular file; `dir` ⇒ a
/// directory; `file-with-sidecars` ⇒ a regular file or a directory (`core.db` is a file, its
/// `core.db.events/` sidecar a directory — both covered by the `/**` rule such an entry gets); a
/// SYMLINK of any classified name is refused whatever it points at — the rule would name the
/// link, and the worker would read through it. Fail closed, naming the entry.
fn check_entry_kind(
    state_home: &Path,
    name: &str,
    entry: &Entry,
    meta: &std::fs::Metadata,
) -> Result<(), String> {
    let ft = meta.file_type();
    let refuse = |actual: &str| {
        format!(
            "`{name}` under {} is {actual} where the state-home registry declares a `{}`; the \
             worker Read fence would emit a rule for the declared kind and leave the actual entry \
             uncovered, so the launch is refused rather than fenced wrongly — move the entry out of \
             the state home, or fix what wrote it, and restart the daemon",
            state_home.display(),
            entry.kind
        )
    };
    if ft.is_symlink() {
        return Err(refuse("a symlink"));
    }
    let ok = match entry.kind.as_str() {
        "file" => ft.is_file(),
        "dir" => ft.is_dir(),
        // `file-with-sidecars`: the prefix covers a file and its sidecars, one of which is a
        // directory (`core.db.events/`).
        _ => ft.is_file() || ft.is_dir(),
    };
    if ok {
        Ok(())
    } else if ft.is_dir() {
        Err(refuse("a directory"))
    } else if ft.is_file() {
        Err(refuse("a regular file"))
    } else {
        Err(refuse("neither a regular file nor a directory"))
    }
}

/// A generation directory's name as crew publishes it — decimal digits (`000007`, zero-padded so a
/// lexical listing is the generation order; core accepts any non-empty run of ASCII digits). The
/// read-slot listing denies such an entry as a sibling generation and refuses anything else it
/// cannot recognise ([`read_rules_around_snapshot`]); the snapshot loader requires the handed
/// generation's directory to be one (`skills_snapshot::load_published`).
pub(crate) fn is_generation_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit())
}

/// A denied child's ACTUAL kind must be the registry's DECLARED kind (v3.5 §2; codex rounds 6–9),
/// judged by `lstat` — never a following stat: `link` ⇒ a symlink, whatever it points at (the
/// rule names the link); `dir` ⇒ a directory that is not a link; `file` ⇒ a regular file that is
/// not a link. Fail closed, naming the entry and both kinds: the rule emitted follows the
/// declaration, so an entry of another kind would pass admission and sit uncovered.
fn check_child_kind(
    dir: &Path,
    name: &str,
    meta: &std::fs::Metadata,
    pattern: &ChildPattern,
) -> Result<(), String> {
    let ft = meta.file_type();
    let ok = match pattern.spec.kind {
        ChildKind::Link => ft.is_symlink(),
        ChildKind::Dir => ft.is_dir(),
        ChildKind::File => ft.is_file(),
    };
    if ok {
        return Ok(());
    }
    Err(format!(
        "`{name}` under {} is {} where the state-home registry declares `{}` a {}{}; the worker \
         Read fence would fence the declared kind and leave the actual entry uncovered, so the \
         launch is refused rather than fenced wrongly — move it out of the state home, or fix what \
         wrote it, and restart the daemon",
        dir.display(),
        actual_kind(meta),
        pattern.spelled(),
        pattern.spec.kind.spelled(),
        if pattern.spec.transient {
            " (a transient name of a parked crew mutation)"
        } else {
            ""
        }
    ))
}

/// What an `lstat` result IS, for a refusal message.
fn actual_kind(meta: &std::fs::Metadata) -> &'static str {
    let ft = meta.file_type();
    if ft.is_symlink() {
        "a symlink"
    } else if ft.is_dir() {
        "a directory"
    } else if ft.is_file() {
        "a regular file"
    } else {
        "neither a regular file nor a directory"
    }
}

/// One denied child of the skills root as the launch-time listing recognises it — at the root
/// (`baseline`, `.staging-*`, `manifest.json.tmp-*`) or below the read slot
/// (`snapshots/.staging-*`, `snapshots/.tmp-current-*`): a trailing `*` matches any suffix, else
/// the exact name; with the kind and transience the registry declares for it (v3.5 §2).
struct ChildPattern {
    stem: String,
    glob: bool,
    spec: ChildSpec,
}

impl ChildPattern {
    fn matches(&self, name: &str) -> bool {
        if self.glob {
            name.starts_with(self.stem.as_str())
        } else {
            name == self.stem
        }
    }

    fn spelled(&self) -> String {
        if self.glob {
            format!("{}*", self.stem)
        } else {
            self.stem.clone()
        }
    }
}

/// The skills entry's denied children at one level — the root (`below = None`: children spelled
/// without a `/`) or the read slot (`below = Some(slot)`: children spelled `<slot>/<pattern>` with
/// nothing deeper) — each with its declared kind (the parser guarantees every child has one).
fn child_patterns(skills: &Entry, below: Option<&str>) -> Vec<ChildPattern> {
    skills
        .denied_children
        .iter()
        .filter_map(|c| {
            let rest = match below {
                Some(slot) => c.strip_prefix(slot)?.strip_prefix('/')?,
                None => c.as_str(),
            };
            if rest.is_empty() || rest.contains('/') {
                return None;
            }
            let spec = skills.denied_children_kinds.get(c).cloned()?;
            Some(match rest.strip_suffix('*') {
                Some(stem) => ChildPattern {
                    stem: stem.to_string(),
                    glob: true,
                    spec,
                },
                None => ChildPattern {
                    stem: rest.to_string(),
                    glob: false,
                    spec,
                },
            })
        })
        .collect()
}

/// The skills root's own children (settled and transient), as the root listing classifies them.
fn root_patterns(skills: &Entry) -> Vec<ChildPattern> {
    child_patterns(skills, None)
}

/// The read slot's staging/temp patterns.
fn slot_patterns(skills: &Entry, slot: &str) -> Vec<ChildPattern> {
    child_patterns(skills, Some(slot))
}

/// `base` joined with a `/`-separated relative spelling, component by component (a `/` inside a
/// single `join` argument yields a mixed-separator path on Windows).
fn join_slashed(base: &Path, rel: &str) -> PathBuf {
    rel.split('/').fold(base.to_path_buf(), |p, c| p.join(c))
}

/// The top-level names in `dir`, sorted (so the first unclassified entry named is the same on
/// every platform). A dir that cannot be listed, or a name that is not UTF-8, is an `Err`.
fn list_names(dir: &Path) -> Result<Vec<String>, String> {
    let entries = std::fs::read_dir(dir).map_err(|e| {
        format!(
            "cannot list {} to check the Read fence ({e})",
            dir.display()
        )
    })?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| {
            format!(
                "cannot list {} to check the Read fence ({e})",
                dir.display()
            )
        })?;
        let name = entry.file_name();
        let name = name.to_str().ok_or_else(|| {
            format!(
                "{} holds an entry whose name is not UTF-8 ({}); the Read fence cannot classify it",
                dir.display(),
                name.to_string_lossy()
            )
        })?;
        names.push(name.to_string());
    }
    names.sort();
    Ok(names)
}

fn unclassified(dir: &Path, name: &str) -> String {
    format!(
        "`{name}` under {} is not in the state-home registry, so the worker Read fence cannot \
         classify it; the launch is refused rather than leaving it unfenced — {REMEDY}",
        dir.display()
    )
}

// ── core#411 / wicked-crew#497: unregistered entries are a CONFIGURATION error ───────────────
//
// The fence above stops at the FIRST entry it cannot classify — right for a launch (fail closed,
// cheap) and wrong for an operator: on the acceptance rig, removing `interactive` only moved the
// refusal to `workflows` (F-RC1-011), and the refusal surfaced at the run's first worker, after a
// planning council and the intake gate, labelled "triage judge errored" with an "Approve to retry"
// offer for a retry that could only fail (F-032/F-033, F-RC2-020 on the live daemon: three runs,
// two seats, zero governed runs possible while the daemon booted GREEN). The helpers below give
// the same classification two earlier, typed surfaces: a boot-time SURVEY crew reports before the
// first launch, and an INTAKE refusal `Core::launch_run` returns synchronously — no session
// persisted, nothing planned, no judge — naming every entry and the remedy in operator terms.

/// The remedy every unregistered-entry message ends with — operator terms, no repository paths.
pub(crate) const REMEDY: &str = "move each entry out of the state home (or point the WICKED_* \
     variable that created it at a directory OUTSIDE the state home) and restart the daemon; a \
     store crew or the engine is meant to keep there must first be added to the state-home \
     registry that wicked-core and wicked-crew ship, in a release of both";

/// One entry the registry cannot classify, as [`survey`] reports it (core#411).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct UnregisteredEntry {
    /// The entry's name as listed.
    pub name: String,
    /// Its absolute path.
    pub path: String,
    /// Where it sits: `state-home` (a top-level entry) or `skills-root` (a child of the skills root
    /// that is neither the read slot nor a registered denied child).
    pub level: &'static str,
}

/// EVERY entry of `state_home` the launch-time fence would refuse BY NAME — the top level and the
/// skills root's children — sorted as listed, all at once (core#411). Kind mismatches and read-slot
/// entries stay launch-time refusals (a different, rarer class than the two incidents this exists
/// for). `Err` when the state home or its skills root cannot be listed.
pub(crate) fn survey(state_home: &Path) -> Result<Vec<UnregisteredEntry>, String> {
    let registry = registry().map_err(|e| format!("the state-home registry is unusable ({e})"))?;
    let mut out = Vec::new();
    for name in list_names(state_home)? {
        if !is_os_metadata(&name) && registry.classify(&name).is_none() {
            out.push(UnregisteredEntry {
                path: state_home.join(&name).display().to_string(),
                name,
                level: "state-home",
            });
        }
    }
    if let Some(skills) = registry.skills_entry() {
        if let Claim::Name(skills_name) = &skills.claim {
            let skills_dir = state_home.join(skills_name);
            // A skills root that is not a real directory (absent, or a symlink) has no children
            // to classify here — the launch refuses a linked one as a kind mismatch.
            if std::fs::symlink_metadata(&skills_dir).is_ok_and(|m| m.is_dir()) {
                let slot = skills.read_slot.as_deref();
                let patterns = root_patterns(skills);
                for name in list_names(&skills_dir)? {
                    if Some(name.as_str()) == slot
                        || is_os_metadata(&name)
                        || patterns.iter().any(|p| p.matches(&name))
                    {
                        continue;
                    }
                    out.push(UnregisteredEntry {
                        path: skills_dir.join(&name).display().to_string(),
                        name,
                        level: "skills-root",
                    });
                }
            }
        }
    }
    Ok(out)
}

/// The daemon's state home holds entries the worker Read fence cannot classify (core#411 /
/// wicked-crew#497). A CONFIGURATION error: [`crate::Core::launch_run`] returns it SYNCHRONOUSLY
/// from intake — no session is persisted, nothing is planned, no council convenes, no triage judge
/// is asked — and crew reports the same survey at boot ([`preflight_state_home`]). Typed (not a
/// bare string) so crew can answer `POST /runs` 409 with the entries and the remedy as fields, and
/// so the message is spelled ONCE, in operator terms: which entries, under which state home, and
/// what to do — never a repository test-fixture path.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateHomeConfigError {
    /// The variable whose snapshot derived the state home (`WICKED_SKILLS_SNAPSHOT`).
    pub var: &'static str,
    /// The snapshot that variable names (canonical spelling).
    pub snapshot: String,
    /// The state home derived from it — the directory the fence classifies.
    pub state_home: String,
    /// Every entry the registry cannot classify, top level first, then the skills root's children.
    pub unregistered: Vec<UnregisteredEntry>,
    /// What to do about it, in operator terms.
    pub remedy: String,
}

impl std::fmt::Display for StateHomeConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let named: Vec<String> = self
            .unregistered
            .iter()
            .map(|u| {
                if u.level == "skills-root" {
                    format!("`{}` (under the skills root)", u.name)
                } else {
                    format!("`{}`", u.name)
                }
            })
            .collect();
        write!(
            f,
            "configuration error: the daemon's state home {} (derived from {}={}) holds {} {} the \
             worker Read fence cannot classify — {} — so every worker launch from this daemon would \
             be refused; the run was not started. Remedy: {}",
            self.state_home,
            self.var,
            self.snapshot,
            self.unregistered.len(),
            if self.unregistered.len() == 1 {
                "entry"
            } else {
                "entries"
            },
            named.join(", "),
            self.remedy
        )
    }
}

impl std::error::Error for StateHomeConfigError {}

/// The INTAKE fence (core#411): before a run is persisted, classify the state home the handed
/// snapshot derives and refuse — typed, synchronously — when it holds an unregistered entry, so
/// the refusal never waits for the first worker. Reads the ONE skills input the engine has
/// (`WICKED_SKILLS_SNAPSHOT`, v3.4 §2). Everything that is NOT this class is left to the
/// launch-time admission it already has, unchanged: an unset or empty variable, a path that does
/// not resolve, a snapshot without the `<state home>/skills/snapshots/<gen>` shape, an unlistable
/// state home, a kind mismatch.
pub(crate) fn intake_fence() -> Result<(), StateHomeConfigError> {
    let explicit = std::env::var_os(crate::skills_snapshot::SKILLS_SNAPSHOT_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    intake_fence_for(explicit.as_deref())
}

/// [`intake_fence`] with its input explicit, so the refusal is testable without the process
/// environment.
pub(crate) fn intake_fence_for(snapshot: Option<&Path>) -> Result<(), StateHomeConfigError> {
    let Some(named) = snapshot else {
        return Ok(());
    };
    let Some(root) = canonical_spelling(named) else {
        return Ok(());
    };
    let Some(state_home) = of_snapshot(&root) else {
        return Ok(());
    };
    let Ok(unregistered) = survey(&state_home) else {
        return Ok(());
    };
    if unregistered.is_empty() {
        return Ok(());
    }
    Err(StateHomeConfigError {
        var: crate::skills_snapshot::SKILLS_SNAPSHOT_ENV,
        snapshot: root.display().to_string(),
        state_home: state_home.display().to_string(),
        unregistered,
        remedy: REMEDY.to_string(),
    })
}

/// The boot-time answer crew asks for before the first launch (core#411; core-ts
/// `Core.preflightStateHome`): which state home the fence would open around, and what it cannot
/// classify there.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateHomePreflight {
    /// The state home surveyed, or `None` when neither input yields one.
    pub state_home: Option<String>,
    /// `snapshot` — derived from the handed snapshot's shape (the directory the fence classifies);
    /// `db` — the engine's own store parent, surveyed when no snapshot is handed (informational:
    /// with no snapshot the fence is a blanket and refuses nothing by name).
    pub derived_from: Option<&'static str>,
    /// Every entry the registry cannot classify.
    pub unregistered: Vec<UnregisteredEntry>,
    /// `true` exactly when a HANDED snapshot derives a state home with unregistered entries — the
    /// condition [`intake_fence`] refuses every launch on.
    pub refuses_launches: bool,
    /// Why the survey could not run (an unresolvable snapshot, a shapeless path, an unlistable
    /// directory), or `None`.
    pub error: Option<String>,
    /// The remedy, spelled once.
    pub remedy: &'static str,
}

/// Survey the state home for crew's boot (core#411). `snapshot` is the published generation crew
/// hands the engine (`WICKED_SKILLS_SNAPSHOT`), or `None` when none is handed; `db_path` is the
/// engine's own store, whose canonical parent is the operational state home
/// ([`operational_home_of_db`]). Never panics, never touches the process environment.
pub fn preflight_state_home(snapshot: Option<&Path>, db_path: &str) -> StateHomePreflight {
    let remedy = REMEDY;
    let none = |error: Option<String>| StateHomePreflight {
        state_home: None,
        derived_from: None,
        unregistered: Vec::new(),
        refuses_launches: false,
        error,
        remedy,
    };
    let (state_home, derived_from) = match snapshot {
        Some(named) => {
            let Some(root) = canonical_spelling(named) else {
                return none(Some(format!(
                    "the handed snapshot `{}` does not resolve to a real path",
                    named.display()
                )));
            };
            match of_snapshot(&root) {
                Some(sh) => (sh, "snapshot"),
                None => {
                    return none(Some(format!(
                        "the handed snapshot `{}` does not have the shape `<state \
                         home>/skills/snapshots/<gen>`, so no state home derives from it",
                        root.display()
                    )))
                }
            }
        }
        None => match operational_home_of_db(db_path) {
            Some(home) => (home, "db"),
            None => return none(None),
        },
    };
    match survey(&state_home) {
        Ok(unregistered) => StateHomePreflight {
            refuses_launches: derived_from == "snapshot" && !unregistered.is_empty(),
            state_home: Some(state_home.display().to_string()),
            derived_from: Some(derived_from),
            unregistered,
            error: None,
            remedy,
        },
        Err(why) => StateHomePreflight {
            state_home: Some(state_home.display().to_string()),
            derived_from: Some(derived_from),
            unregistered: Vec::new(),
            refuses_launches: false,
            error: Some(why),
            remedy,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spell(p: &Path) -> Option<String> {
        p.to_str().map(str::to_string)
    }

    /// core#1699: tripwire for engine-created state-home children missing from the registry.
    /// This lexical scan sees home-like identifiers (plus `h` and `sh`), literal/constant joins,
    /// and no dynamic paths. A differently named receiver is invisible; this is not a proof.
    #[test]
    fn every_state_home_child_the_engine_joins_is_registered() {
        use std::collections::{BTreeMap, BTreeSet};

        const NOT_THE_STATE_HOME: &[(&str, &str, &str)] = &[
            ("bin/wicked-core.rs", ".wicked-crew", "the user's HOME"),
            ("gate_hook.rs", ".claude", "the user's HOME (Claude state)"),
            (
                "gate_hook.rs",
                ".wicked",
                "the user's HOME (governance root)",
            ),
            (
                "gate_hook.rs",
                ".wicked-crew",
                "the user's HOME (default state home)",
            ),
            (
                "skills_snapshot.rs",
                ".claude",
                "the user's HOME (Claude skills fallback)",
            ),
            (
                "path_policy.rs",
                ".config",
                "the user's HOME (configuration root)",
            ),
            (
                "k8s/mod.rs",
                ".rd/bin/kubectl",
                "the user's HOME (Rancher Desktop)",
            ),
            (
                "container_floor.rs",
                "opencode",
                "the seat's XDG configuration home",
            ),
            (
                "container_floor.rs",
                "settings.json",
                "the Pi seat's private PI_CODING_AGENT_DIR from write_seat_files",
            ),
            (
                "seat_refresh.rs",
                "codex/auth.json",
                "the renewal seat's throwaway home",
            ),
            (
                "seat_refresh.rs",
                "pi/auth.json",
                "the renewal seat's throwaway home",
            ),
            (
                "codex_skills.rs",
                ".wicked-skills.lock",
                "CODEX_HOME (the seat's skill lock)",
            ),
        ];

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut sources = BTreeMap::new();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let rel = path
                        .strip_prefix(&root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    sources.insert(rel, std::fs::read_to_string(path).unwrap());
                }
            }
        }

        // Discover out-of-line test modules before stripping their declarations. In particular,
        // k8s/live.rs is test-only despite its filename. Honor #[path] after the cfg attribute.
        let test_module = regex::Regex::new(concat!(
            r"(?m)^[ \t]*#\[cfg\(\s*(?:test\b|all\(\s*test\b)[^\]]*\)\]",
            r"(?:\s*#\[[^\]]*\])*\s*",
            r"(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;",
        ))
        .unwrap();
        let path_attr = regex::Regex::new(r#"#\[path\s*=\s*"([^"]+)"\]"#).unwrap();
        let string_const = regex::Regex::new(concat!(
            r"\bconst\s+([A-Z][A-Z0-9_]*)\s*:\s*&\s*(?:'static\s+)?str\s*=\s*",
            r#""([^"]*)"\s*;"#,
        ))
        .unwrap();
        let mut excluded = BTreeSet::new();
        let mut constants: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (rel, source) in &sources {
            let path = root.join(rel);
            for module in test_module.captures_iter(source) {
                if let Some(attr) = path_attr.captures(&module[0]) {
                    excluded.insert(path.parent().unwrap().join(&attr[1]));
                } else {
                    let base = match path.file_name().unwrap().to_str().unwrap() {
                        "mod.rs" | "lib.rs" | "main.rs" => path.parent().unwrap().to_path_buf(),
                        _ => path.with_extension(""),
                    };
                    excluded.insert(base.join(format!("{}.rs", &module[1])));
                    excluded.insert(base.join(&module[1]).join("mod.rs"));
                }
            }
            for constant in string_const.captures_iter(source) {
                constants
                    .entry(constant[1].to_string())
                    .or_default()
                    .insert(constant[2].to_string());
            }
        }

        let join = regex::Regex::new(concat!(
            r"\b([A-Za-z_][A-Za-z0-9_]*)\s*(?:\(\s*\))?\s*\.\s*join\s*\(\s*",
            r#"(?:"([^"]*)"|(?:[A-Za-z_][A-Za-z0-9_]*::)*([A-Z][A-Z0-9_]*)\b)"#,
            r"\s*\)",
        ))
        .unwrap();
        let registry = registry().unwrap();
        let mut found = BTreeSet::new();
        let mut failures = Vec::new();
        for (rel, source) in &sources {
            if rel.ends_with("tests.rs") || excluded.contains(&root.join(rel)) {
                continue;
            }
            let lines = crate::run_context::tests::production(rel);
            // Keep diagnostics at their original source lines after test-only items are removed.
            let mut original = source.lines().enumerate();
            let numbers: Vec<_> = lines
                .iter()
                .map(|kept| original.find(|(_, line)| *line == kept.as_str()).unwrap().0 + 1)
                .collect();
            let production = lines.join("\n");
            for site in join.captures_iter(&production) {
                let receiver = &site[1];
                if !receiver.contains("home") && receiver != "h" && receiver != "sh" {
                    continue;
                }
                let index = production[..site.get(0).unwrap().start()]
                    .bytes()
                    .filter(|b| *b == b'\n')
                    .count();
                if lines[index].trim_start().starts_with("//") {
                    continue;
                }
                let line = numbers[index];
                let value = if let Some(literal) = site.get(2) {
                    literal.as_str()
                } else {
                    let name = &site[3];
                    match constants.get(name) {
                        Some(values) if values.len() == 1 => values.first().unwrap().as_str(),
                        values => {
                            failures.push(format!(
                                "{rel}:{line}: cannot resolve constant {name}: {values:?}; \
                                 extend the scanner"
                            ));
                            continue;
                        }
                    }
                };
                found.insert((rel.clone(), value.to_string()));
                let segment = value.split('/').next().unwrap();
                if registry.classify(segment).is_none()
                    && !NOT_THE_STATE_HOME
                        .iter()
                        .any(|(file, literal, _)| *file == rel.as_str() && *literal == value)
                {
                    failures.push(format!("{rel}:{line}: {receiver}.join({value:?})"));
                }
            }
        }
        for (file, literal, why) in NOT_THE_STATE_HOME {
            if !found.contains(&(file.to_string(), literal.to_string())) {
                failures.push(format!(
                    "dead NOT_THE_STATE_HOME row: {file} {literal:?} ({why})"
                ));
            }
        }
        for (file, literal) in [
            ("k8s/seat.rs", "k8s-replica-git"),
            ("k8s/mod.rs", "k8s"),
            ("team/publish.rs", "team-outbox.ndjson"),
            ("code_graph.rs", "repo-graphs"),
            ("actor.rs", "gateway"),
        ] {
            if !found.contains(&(file.to_string(), literal.to_string()))
                || registry.classify(literal).is_none()
            {
                failures.push(format!(
                    "required registered site missing: {file} {literal:?}"
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "engine home joins must be classified:\n{}\nRegister each state-home child in \
             tests/fixtures/state-home-subtrees.json (and crew's mirror + \
             packages/crew/src/projects/state-home-registry.ts, released together), or, when \
             the receiver is not the state home, add a NOT_THE_STATE_HOME row saying whose \
             home it is.",
            failures.join("\n")
        );
    }

    /// The embedded registry is the fixture crew mirrors: it parses, carries exactly one read
    /// slot (the skills root, `snapshots`), and classifies every top-level entry the live
    /// daemon's state home holds today plus every store crew's own audit names.
    #[test]
    fn the_embedded_registry_is_well_formed_and_classifies_every_known_store() {
        let r = registry().expect("the embedded fixture parses");
        assert_eq!(r.version, 1);
        let skills = r.skills_entry().expect("a skills root");
        assert_eq!(skills.claim, Claim::Name("skills".into()));
        assert_eq!(skills.read_slot.as_deref(), Some("snapshots"));
        assert_eq!(r.slot_shape(), Some(("skills", "snapshots")));
        // v3.5 §2: EVERY name the store can create under `skills/` — settled and transient — with
        // its declared kind and transience (the fixture is crew's, byte for byte).
        let expected = [
            ("baseline", ChildKind::Dir, false),
            ("effective", ChildKind::Dir, false),
            ("manifest.json", ChildKind::File, false),
            ("manifest.json.tmp-*", ChildKind::File, true),
            ("current", ChildKind::Link, false),
            (".uv-cache", ChildKind::Dir, false),
            (".staging-*", ChildKind::Dir, true),
            ("refused", ChildKind::Dir, false),
            ("snapshots/.staging-*", ChildKind::Dir, true),
            ("snapshots/.tmp-current-*", ChildKind::Link, true),
        ];
        assert_eq!(skills.denied_children.len(), expected.len());
        for (child, kind, transient) in expected {
            assert!(
                skills.denied_children.iter().any(|c| c == child),
                "{child} must be a denied child of the skills root"
            );
            assert_eq!(
                skills.denied_children_kinds.get(child),
                Some(&ChildSpec { kind, transient }),
                "{child}"
            );
        }
        // The root listing classifies by pattern: a transient park-and-place dir and a commit
        // file match their `<stem>*`; a near miss, an unknown name and the read slot do not.
        let roots = root_patterns(skills);
        assert_eq!(
            roots.len(),
            8,
            "the eight root children, none below the slot"
        );
        for (name, transient) in [
            (".staging-ab12", true),
            ("manifest.json.tmp-17", true),
            ("manifest.json", false),
            ("current", false),
            ("refused", false),
        ] {
            let p = roots
                .iter()
                .find(|p| p.matches(name))
                .unwrap_or_else(|| panic!("{name} is a registered root child"));
            assert_eq!(p.spec.transient, transient, "{name}");
        }
        for not in [
            "manifest.json.tmp",
            "manifest.json.bak",
            "junk",
            "snapshots",
            ".staging",
        ] {
            assert!(!roots.iter().any(|p| p.matches(not)), "{not}");
        }
        for live in [
            "audit.log",
            "core.db",
            "core.db-shm",
            "core.db-wal",
            "core.db.events",
            "core.db.knowledge",
            "core.db.knowledge-wal",
            "core.db.mem",
            "core.db.mem.embedder",
            "core.db.mem.memext",
            "bus.db",
            "bus.db-wal",
            "daemon-local.log",
            "daemon-stdout.log",
            "evals",
            // crew#720: each run's final-codebase zip (crew `src/api/codebase-archive.ts`).
            "artifacts",
            "interactive-demos",
            "interactive-drafts",
            "interactive-chats",
            "interactive-edits",
            "interactive-chat-ledger.json",
            "project-graphs",
            "project-settings.json",
            "learn-schedules.json",
            // crew's repo watcher record and its transient tmp (wicked-core#1230).
            "repo-watch.json",
            "repo-watch.json.tmp-4242",
            "repo-graphs",
            // core#1699: the k8s seats' replica .git builders (src/k8s/seat.rs GitBuild::build).
            "k8s-replica-git",
            // core#1102/#1398: the k8s seat image facts cache and the transient image exports.
            "seat-image-facts",
            "image-archives",
            "skills",
            // crew-placed by a `join(<state home>, …)`: the chat transcripts (`chats`) and the
            // interactive bridge's docs root + recorder browser (`interactive`).
            "chats",
            // DC-S1 (DES-decision-capture §4.2.1): crew's decision ledger — the operator's own
            // words, fenced from every worker.
            "decisions",
            "interactive",
            // crew's MCP tools registry (`join(<state home>, 'mcp')`): fenced, never read by a
            // worker — a worker reaches MCP tools only through the broker.
            "mcp",
            // core#411 / wicked-crew#497: the two entries an OPERATOR variable can place under
            // the state home (`WICKED_WORKFLOWS_DIR`, `WICKED_STEERING_INBOX_DIR`) — fenced when
            // present, never a reason to refuse every launch; crew refuses to boot with the
            // variable pointed there.
            "workflows",
            "steering-inbox",
        ] {
            assert!(r.classify(live).is_some(), "{live} must be classified");
        }
        assert!(r.classify("scratch.txt").is_none());
        assert!(r.classify(".DS_Store").is_none());
        // Debris is deliberately unpatterned (core#411): a quarantine-by-rename INSIDE the state
        // home is exactly what the fence must refuse — the live daemon's F-RC2-020 entry.
        assert!(r.classify("skills.fixture-debris-20260909").is_none());
        assert!(r.classify("workflows.bak").is_none());
        // v3.3: what the read-slot listing recognises — generation names are decimal digits; the
        // staging/temp patterns are the registry's `snapshots/<pattern>` denied children.
        for gen in ["000007", "1", "42"] {
            assert!(is_generation_name(gen), "{gen}");
        }
        for not in ["", ".staging-x", "7a", "gen-7", "-1"] {
            assert!(!is_generation_name(not), "{not}");
        }
        let patterns = slot_patterns(skills, "snapshots");
        assert_eq!(
            patterns
                .iter()
                .map(ChildPattern::spelled)
                .collect::<Vec<_>>(),
            vec![".staging-*".to_string(), ".tmp-current-*".to_string()]
        );
        assert!(patterns
            .iter()
            .any(|p| p.matches(".staging-ab12") && p.spec.kind == ChildKind::Dir));
        assert!(patterns
            .iter()
            .any(|p| p.matches(".tmp-current-x") && p.spec.kind == ChildKind::Link));
        assert!(
            !patterns.iter().any(|p| p.matches(".tmp-x")),
            "v3.5: the pre-rename link is `.tmp-current-*`, not any `.tmp-*`"
        );
        assert!(!patterns.iter().any(|p| p.matches("000001")));
        assert!(!patterns.iter().any(|p| p.matches("staging-x")));
        // Parse strictness.
        assert!(parse_registry("{\"version\":1,\"entries\":[{\"kind\":\"dir\"}]}").is_err());
        // (review pass 7) a non-string denied child, or a non-array `denied_children`, is a parse
        // error — never a silently narrower fence.
        let err = parse_registry(
            "{\"version\":1,\"entries\":[{\"name\":\"a\",\"kind\":\"dir\",\"read_slot\":\"s\",\
             \"denied_children\":[\"x\",7]}]}",
        )
        .expect_err("a non-string denied child");
        assert!(err.contains("denied_children[1] is not a string"), "{err}");
        let err = parse_registry(
            "{\"version\":1,\"entries\":[{\"name\":\"a\",\"kind\":\"dir\",\"read_slot\":\"s\",\
             \"denied_children\":\"x\"}]}",
        )
        .expect_err("a non-array denied_children");
        assert!(err.contains("`denied_children` is not an array"), "{err}");
        assert!(parse_registry(
            "{\"version\":1,\"entries\":[{\"name\":\"a\",\"kind\":\"dir\",\"denied_children\":[\"x\"]}]}"
        )
        .is_err());
        assert!(parse_registry(
            "{\"version\":1,\"entries\":[{\"name\":\"a\",\"kind\":\"dir\",\"read_slot\":\"s\"},\
             {\"name\":\"b\",\"kind\":\"dir\",\"read_slot\":\"t\"}]}"
        )
        .is_err());
        // v3.5 §2: the kinds block and the children must cover each other EXACTLY — a name added
        // to one list and not the other, an unknown kind, a missing `transient`, a malformed
        // pattern: each a parse error, never a child the launch-time listing cannot classify.
        let with = |children: &str, kinds: &str| {
            parse_registry(&format!(
                "{{\"version\":1,\"entries\":[{{\"name\":\"a\",\"kind\":\"dir\",\"read_slot\":\
                 \"s\",\"denied_children\":{children}{kinds}}}]}}"
            ))
        };
        let err = with("[\"x\"]", "").expect_err("no kinds block");
        assert!(err.contains("without `denied_children_kinds`"), "{err}");
        let err = with(
            "[\"x\"]",
            ",\"denied_children_kinds\":{\"x\":{\"kind\":\"dir\",\"transient\":false},\
             \"y\":{\"kind\":\"dir\",\"transient\":false}}",
        )
        .expect_err("a kind for a name that is not a child");
        assert!(err.contains("names `y`"), "{err}");
        let err = with(
            "[\"x\",\"z\"]",
            ",\"denied_children_kinds\":{\"x\":{\"kind\":\"dir\",\"transient\":false}}",
        )
        .expect_err("a child without a kind");
        assert!(err.contains("`z` has no entry"), "{err}");
        let err = with(
            "[\"x\"]",
            ",\"denied_children_kinds\":{\"x\":{\"kind\":\"socket\",\"transient\":false}}",
        )
        .expect_err("an unknown kind");
        assert!(err.contains("no `kind` of dir/file/link"), "{err}");
        let err = with(
            "[\"x\"]",
            ",\"denied_children_kinds\":{\"x\":{\"kind\":\"link\"}}",
        )
        .expect_err("no transient flag");
        assert!(err.contains("no boolean `transient`"), "{err}");
        let err = with("[\"x\"]", ",\"denied_children_kinds\":[]").expect_err("not an object");
        assert!(err.contains("is not an object"), "{err}");
        let err = with(
            "[\"a*b*\"]",
            ",\"denied_children_kinds\":{\"a*b*\":{\"kind\":\"dir\",\"transient\":true}}",
        )
        .expect_err("a `*` that is not the trailing one");
        assert!(err.contains("at most one trailing `*`"), "{err}");
        let ok = with(
            "[\"x\",\"t-*\",\"s/.p-*\"]",
            ",\"denied_children_kinds\":{\"x\":{\"kind\":\"file\",\"transient\":false},\
             \"t-*\":{\"kind\":\"dir\",\"transient\":true},\
             \"s/.p-*\":{\"kind\":\"link\",\"transient\":true}}",
        )
        .expect("a covering kinds block parses");
        let e = &ok.entries[0];
        assert_eq!(root_patterns(e).len(), 2);
        assert_eq!(slot_patterns(e, "s").len(), 1);
        assert_eq!(
            e.denied_children_kinds.get("s/.p-*"),
            Some(&ChildSpec {
                kind: ChildKind::Link,
                transient: true
            })
        );
    }

    /// The state home is DERIVED from the snapshot's shape — `<state home>/skills/snapshots/<gen>`
    /// — whatever the state home is called and wherever it is: the default `~/.wicked-crew`, a
    /// scratch daemon's `/private/tmp/crew-state`, anything. Not the snapshots dir, not a file
    /// inside a generation, not a staging dir, not another store, not a bare filesystem root.
    #[test]
    fn the_state_home_is_derived_from_the_snapshot_shape_wherever_it_lives() {
        let of = |p: &str| of_snapshot(Path::new(p));
        assert_eq!(
            of("/h/.wicked-crew/skills/snapshots/000007"),
            Some(PathBuf::from("/h/.wicked-crew"))
        );
        assert_eq!(
            of("/private/tmp/crew-state/skills/snapshots/1"),
            Some(PathBuf::from("/private/tmp/crew-state")),
            "a custom state home is derived exactly like the default one"
        );
        assert_eq!(of("/h/.wicked-crew/skills/snapshots"), None);
        assert_eq!(of("/h/.wicked-crew/skills/snapshots/000007/skills"), None);
        assert_eq!(of("/h/.wicked-crew/skills/snapshots/.staging-ab"), None);
        assert_eq!(of("/h/.wicked-crew/skills/effective"), None);
        assert_eq!(of("/h/.wicked-crew/evals/7"), None);
        assert_eq!(of("/h/elsewhere/snapshots/7"), None, "no skills component");
        assert_eq!(
            of("/skills/snapshots/7"),
            None,
            "the filesystem root is no state home"
        );
        assert_eq!(
            of("/h/.claude/plugins/cache/wicked-garden/wicked-garden/12.32.0"),
            None,
            "the live cache has no state home"
        );
        // Derivation is by shape ALONE (v3.4 §2): the shaped root derives its state home, and a
        // shapeless root fails naming the path and the shape — including a parent that is not
        // literally `snapshots` and a grandparent that is not literally `skills`.
        let root = Path::new("/h/.wicked-crew/skills/snapshots/000007");
        assert_eq!(derive(root), Ok(PathBuf::from("/h/.wicked-crew")));
        for shapeless in [
            "/h/elsewhere/7",
            "/h/.wicked-crew/skills/generations/000007",
            "/h/.wicked-crew/plugins/snapshots/000007",
        ] {
            let err = derive(Path::new(shapeless)).expect_err("shapeless");
            assert!(
                err.contains(shapeless)
                    && err.contains("skills/snapshots/<gen>")
                    && err.contains("parent must be `snapshots`")
                    && err.contains("grandparent `skills`"),
                "{shapeless}: {err}"
            );
        }
    }

    /// Fail closed: an unclassified top-level entry (or an unclassified child of the skills
    /// root) refuses by name; a classified tree yields the static rules — one per entry, the
    /// skills root per denied child, nothing enumerated at those levels, nothing for the handed
    /// generation — plus (v3.3 §1) one deny per SIBLING entry of the read slot: the older
    /// generation and the staging dir each get their own rule pair, an entry that is neither a
    /// generation nor a staging name refuses by name, a FILE named like a generation refuses,
    /// and an unlistable slot refuses. Exercised on a state home that is NOT called
    /// `.wicked-crew`: the fence follows the directory, not its name.
    #[test]
    fn rules_are_static_and_an_unclassified_entry_refuses_by_name() {
        let base = std::env::temp_dir().join(format!(
            "wstate-home-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let home = base.join("crew-state");
        let skills = home.join("skills");
        std::fs::create_dir_all(skills.join("snapshots").join("000007")).unwrap();
        std::fs::create_dir_all(skills.join("snapshots").join("000006")).unwrap();
        std::fs::create_dir_all(skills.join("snapshots").join(".staging-x")).unwrap();
        std::fs::create_dir_all(skills.join("effective")).unwrap();
        std::fs::create_dir_all(skills.join("baseline")).unwrap();
        std::fs::write(skills.join("manifest.json"), "{}").unwrap();
        std::fs::create_dir_all(home.join("core.db.events")).unwrap();
        std::fs::write(home.join("core.db"), "db").unwrap();
        std::fs::write(home.join("core.db-wal"), "").unwrap();
        std::fs::write(home.join("daemon-stdout.log"), "").unwrap();
        std::fs::create_dir_all(home.join("evals")).unwrap();

        assert_eq!(
            of_snapshot(&skills.join("snapshots").join("000007")),
            Some(home.clone())
        );
        let rules = read_rules_around_snapshot(&home, "000007", &spell).expect("classified tree");
        let s = |p: &Path| p.to_str().unwrap().to_string();
        assert!(rules.contains(&format!("Read({}/**)", s(&skills.join("effective")))));
        assert!(rules.contains(&format!("Read({})", s(&skills.join("manifest.json")))));
        assert!(rules.contains(&format!("Read({}/**)", s(&skills.join("current")))));
        assert!(rules.contains(&format!(
            "Read({}/**)",
            s(&skills.join("snapshots").join(".staging-*"))
        )));
        // v3.3 §1: the read slot's SIBLINGS are denied by name — the older generation and the
        // staging dir each get their own rule pair (the staging dir on top of the static pattern).
        let gen6 = skills.join("snapshots").join("000006");
        assert!(rules.contains(&format!("Read({})", s(&gen6))), "{rules:?}");
        assert!(
            rules.contains(&format!("Read({}/**)", s(&gen6))),
            "{rules:?}"
        );
        assert!(
            rules.contains(&format!(
                "Read({}/**)",
                s(&skills.join("snapshots").join(".staging-x"))
            )),
            "{rules:?}"
        );
        assert!(rules.contains(&format!("Read({}*)", s(&home.join("core.db")))));
        assert!(rules.contains(&format!("Read({}*/**)", s(&home.join("core.db")))));
        assert!(rules.contains(&format!("Read({}*)", s(&home.join("daemon-")))));
        assert!(rules.contains(&format!("Read({}/**)", s(&home.join("evals")))));
        // Static: a registered entry that is ABSENT on disk is still denied (nothing enumerated).
        assert!(rules.contains(&format!("Read({}/**)", s(&home.join("project-graphs")))));
        // core#406: the engine's own per-repo graphs live under the state home too, and the file
        // tools are denied the whole subtree — a worker reaches its OWN graph through the estate
        // MCP, never by reading a sibling repo's `estate.db` off disk.
        assert!(rules.contains(&format!("Read({}/**)", s(&home.join("repo-graphs")))));
        // Nothing names the read slot or the generation.
        assert!(
            !rules.iter().any(|r| r.contains("snapshots/000007")
                || r == &format!("Read({}/**)", s(&skills.join("snapshots")))
                || r == &format!("Read({}/**)", s(&skills))
                || r == &format!("Read({}/**)", s(&home))),
            "{rules:?}"
        );
        let n = rules.len();
        // Deterministic and enumeration-free at the top level: adding a CLASSIFIED sidecar
        // changes nothing …
        std::fs::write(home.join("core.db.mem"), "").unwrap();
        assert_eq!(
            read_rules_around_snapshot(&home, "000007", &spell)
                .unwrap()
                .len(),
            n
        );
        // … while a new sibling generation in the read slot adds exactly its own pair (v3.3), and
        // handing THAT generation instead denies 000007 and not 000005.
        std::fs::create_dir_all(skills.join("snapshots").join("000005")).unwrap();
        let more = read_rules_around_snapshot(&home, "000007", &spell).unwrap();
        assert_eq!(more.len(), n + 2, "{more:?}");
        let other = read_rules_around_snapshot(&home, "000005", &spell).unwrap();
        assert!(
            other.contains(&format!(
                "Read({}/**)",
                s(&skills.join("snapshots").join("000007"))
            )) && !other
                .iter()
                .any(|r| r.contains(&s(&skills.join("snapshots").join("000005")))),
            "{other:?}"
        );
        std::fs::remove_dir_all(skills.join("snapshots").join("000005")).unwrap();

        // An unclassified top-level entry refuses, naming it.
        std::fs::write(home.join("stray.txt"), "").unwrap();
        let err = read_rules_around_snapshot(&home, "000007", &spell).expect_err("unclassified");
        assert!(
            err.contains("`stray.txt`") && err.contains("refused"),
            "{err}"
        );
        std::fs::remove_file(home.join("stray.txt")).unwrap();
        // (codex round 6) A CLASSIFIED entry whose kind on disk is not the declared one refuses
        // by name too: a DIRECTORY named `audit.log` (declared `file`) or `daemon-x` (declared
        // `file`, the `daemon-` prefix), a FILE named `evals` (declared `dir`). The rule emitted
        // for a `file` has no `/**`, so a directory of that name would pass admission unfenced.
        // A regular file named `daemon-x` is exactly what the registry declares and is admitted.
        let kind_err = |what: &str| {
            let err = read_rules_around_snapshot(&home, "000007", &spell)
                .expect_err("a kind mismatch refuses");
            assert!(
                err.contains(&format!("`{what}`"))
                    && err.contains("state-home registry declares")
                    && err.contains("refused"),
                "{what}: {err}"
            );
        };
        std::fs::create_dir_all(home.join("audit.log")).unwrap();
        kind_err("audit.log");
        std::fs::remove_dir_all(home.join("audit.log")).unwrap();
        std::fs::create_dir_all(home.join("daemon-x")).unwrap();
        kind_err("daemon-x");
        std::fs::remove_dir_all(home.join("daemon-x")).unwrap();
        std::fs::write(home.join("daemon-x"), "log").unwrap();
        assert_eq!(
            read_rules_around_snapshot(&home, "000007", &spell).unwrap(),
            rules,
            "a regular file named daemon-x is what the registry declares"
        );
        std::fs::remove_file(home.join("daemon-x")).unwrap();
        std::fs::remove_dir_all(home.join("evals")).unwrap();
        std::fs::write(home.join("evals"), "not a dir").unwrap();
        kind_err("evals");
        std::fs::remove_file(home.join("evals")).unwrap();
        std::fs::create_dir_all(home.join("evals")).unwrap();
        // A SYMLINK of a classified name — `skills` (declared `dir`) aimed at a real directory,
        // `audit.log` (declared `file`) aimed at a real file — is refused whatever it points at:
        // the worker would read through the link.
        #[cfg(unix)]
        {
            let real_skills = base.join("real-skills");
            std::fs::rename(&skills, &real_skills).unwrap();
            std::os::unix::fs::symlink(&real_skills, &skills).unwrap();
            let err = read_rules_around_snapshot(&home, "000007", &spell)
                .expect_err("a linked skills root");
            assert!(
                err.contains("`skills`") && err.contains("a symlink"),
                "{err}"
            );
            std::fs::remove_file(&skills).unwrap();
            std::fs::rename(&real_skills, &skills).unwrap();
            let real_log = base.join("real-audit.log");
            std::fs::write(&real_log, "").unwrap();
            std::os::unix::fs::symlink(&real_log, home.join("audit.log")).unwrap();
            let err = read_rules_around_snapshot(&home, "000007", &spell)
                .expect_err("a linked audit.log");
            assert!(
                err.contains("`audit.log`") && err.contains("a symlink"),
                "{err}"
            );
            std::fs::remove_file(home.join("audit.log")).unwrap();
        }
        assert_eq!(
            read_rules_around_snapshot(&home, "000007", &spell).unwrap(),
            rules,
            "the classified tree yields the same rules once the mismatches are gone"
        );
        // …and so does an unclassified child of the skills root.
        std::fs::create_dir_all(skills.join("scratch")).unwrap();
        let err =
            read_rules_around_snapshot(&home, "000007", &spell).expect_err("unclassified child");
        assert!(err.contains("`scratch`"), "{err}");
        std::fs::remove_dir_all(skills.join("scratch")).unwrap();
        // …and (v3.3) an entry of the read slot that is neither a generation nor a staging name,
        // and a FILE where a generation directory is expected.
        std::fs::write(skills.join("snapshots").join("junk.txt"), "").unwrap();
        let err = read_rules_around_snapshot(&home, "000007", &spell)
            .expect_err("unclassified read-slot entry");
        assert!(
            err.contains("`junk.txt`")
                && err.contains("neither a generation")
                && err.contains(".staging-*"),
            "{err}"
        );
        std::fs::remove_file(skills.join("snapshots").join("junk.txt")).unwrap();
        std::fs::write(skills.join("snapshots").join("000004"), "").unwrap();
        let err = read_rules_around_snapshot(&home, "000007", &spell)
            .expect_err("a file where a generation is expected");
        assert!(
            err.contains("`000004`") && err.contains("not a directory"),
            "{err}"
        );
        std::fs::remove_file(skills.join("snapshots").join("000004")).unwrap();
        // (codex round 7) a recognised staging/temp NAME must be a real directory too: a FILE
        // named `.staging-file` and (unix) a SYMLINK named `.tmp-link` are refused by name.
        // (codex round 8) a child of the skills root may not be a symlink — `current` excepted
        // (crew's pointer) — and the read slot must be a real directory.
        #[cfg(unix)]
        {
            let real_baseline = base.join("real-baseline");
            std::fs::rename(skills.join("baseline"), &real_baseline).unwrap();
            std::os::unix::fs::symlink(&real_baseline, skills.join("baseline")).unwrap();
            let err =
                read_rules_around_snapshot(&home, "000007", &spell).expect_err("a linked baseline");
            assert!(
                err.contains("`baseline`") && err.contains("is a symlink"),
                "{err}"
            );
            std::fs::remove_file(skills.join("baseline")).unwrap();
            std::fs::rename(&real_baseline, skills.join("baseline")).unwrap();
            std::os::unix::fs::symlink("snapshots/000007", skills.join("current")).unwrap();
            assert_eq!(
                read_rules_around_snapshot(&home, "000007", &spell).unwrap(),
                rules,
                "`current` is the one link the skills root may hold"
            );
            std::fs::remove_file(skills.join("current")).unwrap();
        }
        // The operational home of a database: its canonical parent; none for a non-file store.
        // Compared by identity (`same_dir`), not by spelling: on Windows `canonicalize` yields the
        // `\\?\` verbatim form while the helper reports the verbatim-free canonical path.
        let op_home = operational_home_of_db(&home.join("core.db").display().to_string())
            .expect("a file-backed store has an operational home");
        assert!(
            same_dir(&op_home, &home),
            "operational home {} is not the db's parent {}",
            op_home.display(),
            home.display()
        );
        assert_eq!(operational_home_of_db(":memory:"), None);
        assert_eq!(operational_home_of_db("postgres://h/db"), None);
        assert_eq!(operational_home_of_db(""), None);
        std::fs::write(skills.join("snapshots").join(".staging-file"), "").unwrap();
        let err = read_rules_around_snapshot(&home, "000007", &spell)
            .expect_err("a file where a staging directory is expected");
        assert!(
            err.contains("`.staging-file`")
                && err.contains("a regular file")
                && err.contains("declares `.staging-*` a dir"),
            "{err}"
        );
        std::fs::remove_file(skills.join("snapshots").join(".staging-file")).unwrap();
        // (v3.5 §2) a `.tmp-current-*` entry is the pre-rename LINK crew writes: a directory of
        // that name is refused by name; a name that matches no pattern (`.tmp-x`, the pre-v3.5
        // spelling) is refused as unrecognised.
        std::fs::create_dir_all(skills.join("snapshots").join(".tmp-current-dir")).unwrap();
        let err = read_rules_around_snapshot(&home, "000007", &spell)
            .expect_err("a directory where the pre-rename link is expected");
        assert!(
            err.contains("`.tmp-current-dir`")
                && err.contains("a directory")
                && err.contains("declares `.tmp-current-*` a link"),
            "{err}"
        );
        std::fs::remove_dir_all(skills.join("snapshots").join(".tmp-current-dir")).unwrap();
        std::fs::create_dir_all(skills.join("snapshots").join(".tmp-x")).unwrap();
        let err = read_rules_around_snapshot(&home, "000007", &spell)
            .expect_err("`.tmp-*` is no longer a registered pattern");
        assert!(
            err.contains("`.tmp-x`") && err.contains("neither a generation"),
            "{err}"
        );
        std::fs::remove_dir_all(skills.join("snapshots").join(".tmp-x")).unwrap();
        #[cfg(unix)]
        {
            let target = base.join("real-tmp");
            std::fs::create_dir_all(&target).unwrap();
            std::os::unix::fs::symlink(&target, skills.join("snapshots").join(".staging-link"))
                .unwrap();
            let err = read_rules_around_snapshot(&home, "000007", &spell)
                .expect_err("a symlink where a staging directory is expected");
            assert!(
                err.contains("`.staging-link`") && err.contains("a symlink"),
                "{err}"
            );
            std::fs::remove_file(skills.join("snapshots").join(".staging-link")).unwrap();
            // …while the pre-rename `.tmp-current-*` LINK is exactly what the registry declares:
            // admitted, and denied by its own rule pair like any read-slot sibling.
            std::os::unix::fs::symlink("000007", skills.join("snapshots").join(".tmp-current-ab"))
                .unwrap();
            let with_link = read_rules_around_snapshot(&home, "000007", &spell)
                .expect("a pre-rename current link is a registered transient");
            assert_eq!(with_link.len(), rules.len() + 2, "{with_link:?}");
            assert!(
                with_link.contains(&format!(
                    "Read({}/**)",
                    s(&skills.join("snapshots").join(".tmp-current-ab"))
                )),
                "{with_link:?}"
            );
            std::fs::remove_file(skills.join("snapshots").join(".tmp-current-ab")).unwrap();
        }
        assert_eq!(
            read_rules_around_snapshot(&home, "000007", &spell).unwrap(),
            rules
        );
        // A state home that cannot be listed refuses too — and so does an unlistable read slot.
        assert!(read_rules_around_snapshot(&base.join("absent"), "1", &spell).is_err());
        let slotless = base.join("slotless");
        std::fs::create_dir_all(slotless.join("skills")).unwrap();
        let err =
            read_rules_around_snapshot(&slotless, "1", &spell).expect_err("no read slot to list");
        assert!(err.contains("cannot list"), "{err}");
        // `same_dir`: identical spellings agree; a real path and its own spelling agree; two
        // distinct directories do not.
        assert!(same_dir(&home, &home));
        assert!(same_dir(&home, &std::fs::canonicalize(&home).unwrap()));
        assert!(!same_dir(&home, &skills));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// v3.5 §2 / codex round 9 (H1): a launch admitted WHILE a crew mutation is parked sees every
    /// transient name the store can leave under `skills/` — a root `.staging-*` park-and-place
    /// directory, a `manifest.json.tmp-*` commit file, a `snapshots/.staging-*` generation being
    /// written, a `snapshots/.tmp-current-*` link before its rename — beside the settled
    /// `refused/` sentinel. All present at once, every one is classified by name AND kind:
    /// admitted, and denied (the static pattern rule at the root; its own rule pair in the read
    /// slot). A kind that disagrees with the declaration refuses by name — a `current` that is a
    /// directory, a `.staging-*` that is a file, a `manifest.json.tmp-*` that is a directory, a
    /// `.tmp-current-*` that is a directory — and so does a non-transient unknown name, at the
    /// root and in the slot.
    /// OS metadata (Finder's `.DS_Store`, AppleDouble `._*`, …) is never a store: the survey, the
    /// intake fence and the launch-time admission all skip it at the state home, the skills root
    /// and the read slot — while every other unknown entry (a near miss included) still refuses.
    #[test]
    fn os_metadata_is_ignored_at_every_checked_level_and_other_unknowns_still_refuse() {
        let base = std::env::temp_dir().join(format!(
            "wstate-osmeta-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let home = base.join("crew-state");
        let skills = home.join("skills");
        let slot = skills.join("snapshots");
        let gen7 = slot.join("000007");
        std::fs::create_dir_all(&gen7).unwrap();
        std::fs::write(home.join("core.db"), "db").unwrap();
        let mut names: Vec<String> = OS_METADATA_PATTERNS
            .iter()
            .map(|p| p.replace('*', "foo"))
            .collect();
        // `Icon\r` cannot be created on every filesystem (Windows refuses control characters).
        if cfg!(windows) {
            names.retain(|n| !n.contains('\r'));
        }
        for level in [&home, &skills, &slot] {
            for n in &names {
                // Files for most; directories for the macOS directory-shaped names.
                if n.starts_with('.') && !n.starts_with("._") && n != ".DS_Store" {
                    std::fs::create_dir_all(level.join(n)).unwrap();
                } else {
                    std::fs::write(level.join(n), "").unwrap();
                }
            }
        }
        assert_eq!(survey(&home).unwrap(), Vec::<UnregisteredEntry>::new());
        assert_eq!(intake_fence_for(Some(&gen7)), Ok(()));
        let rules = read_rules_around_snapshot(&home, "000007", &spell)
            .expect("OS metadata never refuses the launch");
        let s = |p: &Path| p.to_str().unwrap().to_string();
        // Denied at every level, and below the read slot; the handed generation is not named.
        for level in [&home, &skills, &slot] {
            assert!(
                rules.contains(&format!("Read({}/.DS_Store)", s(level))),
                "{rules:?}"
            );
            assert!(
                rules.contains(&format!("Read({}/._*/**)", s(level))),
                "{rules:?}"
            );
        }
        assert!(
            rules.contains(&format!("Read({}/**/.DS_Store)", s(&slot))),
            "{rules:?}"
        );
        assert!(!rules.iter().any(|r| r.contains("000007")), "{rules:?}");

        // Near misses and real unknowns are NOT metadata: they refuse, as before.
        assert!(!is_os_metadata(".DS_Store-extra"));
        assert!(!is_os_metadata("x.DS_Store"));
        assert!(!is_os_metadata("_foo"));
        for unknown in [".DS_Store-extra", "scratch"] {
            std::fs::create_dir_all(home.join(unknown)).unwrap();
            let found = survey(&home).unwrap();
            assert_eq!(
                found.iter().map(|u| u.name.as_str()).collect::<Vec<_>>(),
                vec![unknown]
            );
            assert!(intake_fence_for(Some(&gen7)).is_err());
            let err = read_rules_around_snapshot(&home, "000007", &spell)
                .expect_err("an unknown entry still refuses");
            assert!(err.contains(unknown), "{err}");
            std::fs::remove_dir_all(home.join(unknown)).unwrap();
        }
        std::fs::create_dir_all(skills.join("scratch")).unwrap();
        assert_eq!(survey(&home).unwrap().len(), 1);
        assert!(read_rules_around_snapshot(&home, "000007", &spell).is_err());
        std::fs::remove_dir_all(skills.join("scratch")).unwrap();
        std::fs::create_dir_all(slot.join("scratch")).unwrap();
        assert!(read_rules_around_snapshot(&home, "000007", &spell).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_launch_admitted_while_a_crew_mutation_is_parked_classifies_every_transient_name() {
        let base = std::env::temp_dir().join(format!(
            "wstate-parked-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let home = base.join("crew-state");
        let skills = home.join("skills");
        let slot = skills.join("snapshots");
        std::fs::create_dir_all(slot.join("000007")).unwrap();
        std::fs::create_dir_all(slot.join(".staging-2")).unwrap();
        std::fs::create_dir_all(skills.join(".staging-x")).unwrap();
        std::fs::write(skills.join("manifest.json.tmp-1"), "{}").unwrap();
        std::fs::create_dir_all(skills.join("refused")).unwrap();
        std::fs::create_dir_all(skills.join("effective")).unwrap();
        std::fs::create_dir_all(skills.join("baseline")).unwrap();
        std::fs::write(skills.join("manifest.json"), "{}").unwrap();
        std::fs::write(home.join("core.db"), "db").unwrap();
        for name in [
            "daemon-launch.tmp",
            "daemon-chat-advisories.json",
            "repo-watch.json",
            "repo-watch.json.tmp-1",
        ] {
            std::fs::write(home.join(name), "").unwrap();
        }
        std::fs::create_dir(home.join("evals")).unwrap();
        std::fs::write(home.join("core.db-wal"), "").unwrap();
        std::fs::create_dir(slot.join("000006")).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("snapshots/000007", skills.join("current")).unwrap();
            std::os::unix::fs::symlink("000007", slot.join(".tmp-current-ab")).unwrap();
        }
        let s = |p: &Path| p.to_str().unwrap().to_string();
        let rules = read_rules_around_snapshot(&home, "000007", &spell)
            .expect("every transient name a parked mutation leaves is registered");
        // The static pattern rules cover the root transients and the sentinel …
        for rule in [
            format!("Read({}/**)", s(&skills.join(".staging-*"))),
            format!("Read({})", s(&skills.join("manifest.json.tmp-*"))),
            format!("Read({}/**)", s(&skills.join("refused"))),
            format!("Read({}/**)", s(&slot.join(".staging-*"))),
            format!("Read({}/**)", s(&slot.join(".tmp-current-*"))),
        ] {
            assert!(rules.contains(&rule), "{rule} in {rules:?}");
        }
        // … the read-slot siblings get their own rule pair …
        assert!(
            rules.contains(&format!("Read({}/**)", s(&slot.join(".staging-2")))),
            "{rules:?}"
        );
        #[cfg(unix)]
        assert!(
            rules.contains(&format!("Read({}/**)", s(&slot.join(".tmp-current-ab")))),
            "{rules:?}"
        );
        // … and nothing names the handed generation.
        assert!(!rules.iter().any(|r| r.contains("000007")), "{rules:?}");

        // Use real listings but control the lstat result deterministically,
        // including a name that vanished and returned as a different kind.
        use std::io::ErrorKind::{NotFound, Other, PermissionDenied};
        let scan = |victim: &Path, error: std::io::ErrorKind, replacement: Option<&Path>| {
            let first = std::cell::Cell::new(true);
            read_rules_with_lstat(&home, "000007", &spell, |path| {
                if path != victim {
                    return std::fs::symlink_metadata(path);
                }
                if !first.replace(false) {
                    if let Some(new) = replacement {
                        return std::fs::symlink_metadata(new);
                    }
                }
                Err(error.into())
            })
        };
        for rule in [
            "daemon-*",
            "daemon-chat-advisories.json",
            "repo-watch.json*",
            "core.db*",
        ] {
            assert!(rules.contains(&format!("Read({})", s(&home.join(rule)))));
        }
        for path in [
            home.join("daemon-launch.tmp"),
            home.join("daemon-chat-advisories.json"),
            home.join("repo-watch.json"),
            home.join("repo-watch.json.tmp-1"),
            home.join("core.db"),
            home.join("core.db-wal"),
            skills.join("manifest.json.tmp-1"),
            skills.join(".staging-x"),
            slot.join(".staging-2"),
            #[cfg(unix)]
            slot.join(".tmp-current-ab"),
        ] {
            assert_eq!(scan(&path, NotFound, None).unwrap(), rules, "{path:?}");
            assert!(
                scan(&path, PermissionDenied, Some(&path)).is_err(),
                "{path:?}"
            );
            assert!(scan(&path, Other, Some(&path)).is_err(), "{path:?}");
        }
        assert!(rules.contains(&format!("Read({})", s(&slot.join(".staging-2")))));
        let file = home.join("daemon-launch.tmp");
        assert_eq!(scan(&file, NotFound, Some(&file)).unwrap(), rules);
        assert!(scan(&file, NotFound, Some(&skills)).is_err());
        assert!(scan(&slot.join(".staging-2"), NotFound, Some(&file)).is_err());
        #[cfg(unix)]
        assert!(scan(&file, NotFound, Some(&skills.join("current"))).is_err());
        for path in [
            home.join("evals"),
            skills.clone(),
            skills.join("manifest.json"),
            skills.join("baseline"),
            slot.clone(),
            slot.join("000006"),
            #[cfg(unix)]
            skills.join("current"),
        ] {
            assert!(scan(&path, NotFound, Some(&path)).is_err(), "{path:?}");
        }
        let unknown = home.join("interactive-chat-ledger.json.tmp-123");
        std::fs::write(&unknown, "").unwrap();
        assert!(scan(&unknown, NotFound, None)
            .unwrap_err()
            .contains("not in the state-home registry"));
        std::fs::remove_file(unknown).unwrap();

        // Kind mismatches refuse by name, naming the actual and the declared kind.
        let kind_err = |what: &str, actual: &str| {
            let err = read_rules_around_snapshot(&home, "000007", &spell)
                .expect_err("a kind mismatch refuses");
            assert!(
                err.contains(&format!("`{what}`"))
                    && err.contains(actual)
                    && err.contains("state-home registry declares")
                    && err.contains("refused"),
                "{what}: {err}"
            );
        };
        #[cfg(unix)]
        std::fs::remove_file(skills.join("current")).unwrap();
        std::fs::create_dir_all(skills.join("current")).unwrap();
        kind_err("current", "a directory");
        std::fs::remove_dir_all(skills.join("current")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("snapshots/000007", skills.join("current")).unwrap();
        std::fs::remove_dir_all(skills.join(".staging-x")).unwrap();
        std::fs::write(skills.join(".staging-x"), "").unwrap();
        kind_err(".staging-x", "a regular file");
        std::fs::remove_file(skills.join(".staging-x")).unwrap();
        std::fs::create_dir_all(skills.join(".staging-x")).unwrap();
        std::fs::remove_file(skills.join("manifest.json.tmp-1")).unwrap();
        std::fs::create_dir_all(skills.join("manifest.json.tmp-1")).unwrap();
        kind_err("manifest.json.tmp-1", "a directory");
        std::fs::remove_dir_all(skills.join("manifest.json.tmp-1")).unwrap();
        std::fs::write(skills.join("manifest.json.tmp-1"), "{}").unwrap();
        std::fs::create_dir_all(slot.join(".tmp-current-zz")).unwrap();
        kind_err(".tmp-current-zz", "a directory");
        std::fs::remove_dir_all(slot.join(".tmp-current-zz")).unwrap();

        // A non-transient unknown name refuses by name — an unknown directory, a near miss of a
        // pattern, and an unrecognised read-slot entry.
        std::fs::create_dir_all(skills.join("junk")).unwrap();
        let err = read_rules_around_snapshot(&home, "000007", &spell).expect_err("unknown");
        assert!(
            err.contains("`junk`") && err.contains("not in the state-home registry"),
            "{err}"
        );
        std::fs::remove_dir_all(skills.join("junk")).unwrap();
        std::fs::write(skills.join("manifest.json.bak"), "").unwrap();
        let err = read_rules_around_snapshot(&home, "000007", &spell).expect_err("near miss");
        assert!(err.contains("`manifest.json.bak`"), "{err}");
        std::fs::remove_file(skills.join("manifest.json.bak")).unwrap();
        std::fs::create_dir_all(slot.join(".tmp-x")).unwrap();
        let err = read_rules_around_snapshot(&home, "000007", &spell).expect_err("unrecognised");
        assert!(
            err.contains("`.tmp-x`") && err.contains("neither a generation"),
            "{err}"
        );
        std::fs::remove_dir_all(slot.join(".tmp-x")).unwrap();

        // With the mismatches gone the classification is the same rule set as before.
        assert_eq!(
            read_rules_around_snapshot(&home, "000007", &spell).unwrap(),
            rules
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Copilot (review pass 12): containment is judged on IDENTICAL spellings. On Windows
    /// `canonicalize` adds the `\\?\` verbatim prefix while a snapshot root is pinned WITHOUT it
    /// (`canonical_root` simplifies), so a prefix check between the two spellings of ONE directory
    /// silently failed: a root under a denied directory escaped `base_under`, and `fence_check`
    /// did not refuse it. `under_spelled` drops the prefix from both sides and requires a whole
    /// component — exercised with Windows-shaped inputs on every OS by passing the separator —
    /// and `base_under`/`same_dir` go through the one canonical spelling on the real filesystem.
    #[test]
    fn containment_drops_the_verbatim_prefix_from_both_sides_before_the_prefix_check() {
        let win = ['\\'];
        // The Copilot case: an UNSIMPLIFIED canonical denied dir vs a SIMPLIFIED canonical root —
        // and the other way round.
        assert!(under_spelled(
            r"C:\Users\me\.claude\plugins\x",
            r"\\?\C:\Users\me\.claude",
            &win
        ));
        assert!(under_spelled(
            r"\\?\C:\Users\me\.claude\plugins\x",
            r"C:\Users\me\.claude",
            &win
        ));
        assert!(under_spelled(
            r"\\?\C:\Users\me\.claude",
            r"\\?\C:\Users\me\.claude",
            &win
        ));
        assert!(
            under_spelled(r"C:\Users\me\.claude\x", r"C:\Users\me\.claude\", &win),
            "a trailing separator on the directory"
        );
        // UNC: `\\?\UNC\srv\share\…` is `\\srv\share\…`.
        assert!(under_spelled(
            r"\\srv\share\home\.claude\x",
            r"\\?\UNC\srv\share\home\.claude",
            &win
        ));
        // Whole components only: a sibling that shares the prefix as TEXT is not under it.
        assert!(!under_spelled(
            r"C:\Users\me\.claude2\x",
            r"C:\Users\me\.claude",
            &win
        ));
        assert!(!under_spelled(
            r"C:\Users\me\.claud",
            r"C:\Users\me\.claude",
            &win
        ));
        assert!(!under_spelled(
            r"D:\Users\me\.claude\x",
            r"C:\Users\me\.claude",
            &win
        ));
        // POSIX spellings: the prefix is a no-op and a backslash is a plain character.
        let posix = ['/'];
        assert!(under_spelled(
            "/home/me/.claude/plugins/x",
            "/home/me/.claude",
            &posix
        ));
        assert!(under_spelled(
            "/home/me/.claude",
            "/home/me/.claude/",
            &posix
        ));
        assert!(!under_spelled(
            "/home/me/.claudex/y",
            "/home/me/.claude",
            &posix
        ));
        assert!(
            !under_spelled("/home/me/.claude\\x", "/home/me/.claude", &posix),
            "a POSIX backslash does not end a component"
        );
        assert!(
            under_spelled("/home/me/.claude", "/", &posix),
            "everything absolute is under the filesystem root"
        );

        // On the real filesystem: `base_under` names the spelling the root sits under whichever
        // side is spelled and whichever is canonical (macOS: `/var` vs `/private/var`; Windows:
        // the verbatim prefix), and `same_dir` agrees through the canonical spelling.
        let base = std::env::temp_dir().join(format!(
            "wstate-under-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let denied = base.join("denied");
        let root = denied.join("skills").join("snapshots").join("000003");
        std::fs::create_dir_all(&root).unwrap();
        assert_eq!(base_under(&denied, &root), Some(denied.clone()));
        let canon_denied = canonical_spelling(&denied).expect("exists");
        let canon_root = canonical_spelling(&root).expect("exists");
        let canon = |p: Option<PathBuf>| p.map(|p| canonical_spelling(&p).unwrap());
        assert_eq!(
            canon(base_under(&denied, &canon_root)),
            Some(canon_denied.clone()),
            "spelled dir, canonical root"
        );
        assert_eq!(
            canon(base_under(&canon_denied, &root)),
            Some(canon_denied.clone()),
            "canonical dir, spelled root"
        );
        assert_eq!(
            base_under(&canon_denied, &canon_root),
            Some(canon_denied.clone())
        );
        assert_eq!(base_under(&base.join("other"), &root), None);
        assert_eq!(base_under(&denied, &base.join("elsewhere")), None);
        assert!(same_dir(&denied, &canon_denied));
        assert!(!same_dir(&denied, &root));
        #[cfg(unix)]
        {
            let alias = base.join("alias");
            std::os::unix::fs::symlink(&denied, &alias).unwrap();
            assert_eq!(
                canon(base_under(&alias, &canon_root)),
                Some(canon_denied.clone()),
                "a linked spelling of the denied directory still contains the root"
            );
            assert!(same_dir(&alias, &denied));
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// core#411 / wicked-crew#497: an unregistered entry is a CONFIGURATION error with two typed
    /// surfaces ahead of the launch-time refusal. The SURVEY names EVERY unclassified entry at
    /// once — top level and skills root — where the fence stops at the first (the rig removed
    /// `interactive` and was refused on `workflows` next); the INTAKE fence refuses a launch whose
    /// handed snapshot derives such a state home with a typed error naming the entries, the state
    /// home, the variable and the remedy — in operator terms, never a repository fixture path —
    /// and admits the same tree once the entries are gone (the three env-placed names included);
    /// the boot PREFLIGHT reports the same survey, says which input derived the state home, and
    /// says `refuses_launches` only when a HANDED snapshot derives it. Inputs the intake fence does
    /// NOT judge (unset, unresolvable, shapeless) fall through to the launch-time admission, unchanged.
    #[test]
    fn an_unregistered_entry_is_surveyed_all_at_once_and_refused_at_intake_in_operator_terms() {
        // Spelled through `canonical_spelling` — the module's ONE spelling for every path it
        // reports (on Windows `canonicalize` keeps the `\\?\` verbatim prefix; the module drops
        // it) — so the expectations below compare equal on every OS: the windows CI job failed
        // this test on the two spellings of one directory.
        let base = canonical_spelling(&std::env::temp_dir())
            .expect("the temp dir resolves")
            .join(format!(
                "wstate-intake-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        let home = base.join("crew-state");
        let skills = home.join("skills");
        let gen7 = skills.join("snapshots").join("000007");
        std::fs::create_dir_all(&gen7).unwrap();
        std::fs::create_dir_all(skills.join("effective")).unwrap();
        std::fs::write(home.join("core.db"), "db").unwrap();
        // The three env-placed entries are REGISTERED: fenced when present, never a refusal.
        for registered in ["workflows", "steering-inbox", "interactive"] {
            std::fs::create_dir_all(home.join(registered)).unwrap();
        }
        assert_eq!(survey(&home).unwrap(), Vec::<UnregisteredEntry>::new());
        assert_eq!(intake_fence_for(Some(&gen7)), Ok(()));
        let clean = preflight_state_home(Some(&gen7), &home.join("core.db").display().to_string());
        assert_eq!(
            (
                clean.state_home.as_deref(),
                clean.derived_from,
                clean.refuses_launches,
                clean.error.as_deref()
            ),
            (Some(home.to_str().unwrap()), Some("snapshot"), false, None),
            "{clean:?}"
        );
        assert!(clean.unregistered.is_empty());

        // Two unregistered entries at the top level (the rig's debris shapes) and one under the
        // skills root: the survey names ALL of them, sorted as listed, with their level.
        std::fs::create_dir_all(home.join("skills.fixture-debris-20260909")).unwrap();
        std::fs::write(home.join("stray.txt"), "").unwrap();
        std::fs::create_dir_all(skills.join("scratch")).unwrap();
        let found = survey(&home).unwrap();
        assert_eq!(
            found
                .iter()
                .map(|u| (u.name.as_str(), u.level))
                .collect::<Vec<_>>(),
            vec![
                ("skills.fixture-debris-20260909", "state-home"),
                ("stray.txt", "state-home"),
                ("scratch", "skills-root"),
            ],
            "{found:?}"
        );
        assert_eq!(found[2].path, skills.join("scratch").display().to_string());

        // The intake fence refuses the launch with the TYPED error: the entries (all of them), the
        // state home, the variable and the snapshot, and the remedy — operator terms only.
        let err =
            intake_fence_for(Some(&gen7)).expect_err("an unregistered entry refuses at intake");
        assert_eq!(err.var, crate::skills_snapshot::SKILLS_SNAPSHOT_ENV);
        assert_eq!(err.snapshot, gen7.display().to_string());
        assert_eq!(err.state_home, home.display().to_string());
        assert_eq!(err.unregistered, found);
        assert_eq!(err.remedy, REMEDY);
        let text = err.to_string();
        for needle in [
            "configuration error",
            "`skills.fixture-debris-20260909`",
            "`stray.txt`",
            "`scratch` (under the skills root)",
            "3 entries",
            "WICKED_SKILLS_SNAPSHOT=",
            "the run was not started",
            "move each entry out of the state home",
            "WICKED_*",
        ] {
            assert!(text.contains(needle), "missing `{needle}` in: {text}");
        }
        for banned in [
            "tests/fixtures",
            "state-home-subtrees.json",
            "triage",
            "judge",
        ] {
            assert!(
                !text.contains(banned),
                "`{banned}` must not appear in: {text}"
            );
        }
        // The launch-time refusal wording (the last line) also names no fixture path any more, and
        // keeps the substrings its own tests and the runner's tests assert.
        let launch = read_rules_around_snapshot(&home, "000007", &spell).expect_err("refused");
        assert!(
            launch.contains("not in the state-home registry")
                && launch.contains("refused")
                && launch.contains("move each entry out of the state home")
                && !launch.contains("tests/fixtures"),
            "{launch}"
        );
        // …and it is serializable for the wire (crew's 409 body / preflight JSON).
        let json = serde_json::to_value(&err).unwrap();
        assert_eq!(
            json["unregistered"][0]["name"],
            "skills.fixture-debris-20260909"
        );
        assert_eq!(json["unregistered"][2]["level"], "skills-root");
        assert_eq!(json["var"], "WICKED_SKILLS_SNAPSHOT");

        // The boot preflight: the same survey, derived from the handed snapshot, refusing launches.
        let dirty = preflight_state_home(Some(&gen7), &home.join("core.db").display().to_string());
        assert_eq!(dirty.unregistered, found);
        assert!(dirty.refuses_launches && dirty.error.is_none(), "{dirty:?}");
        assert_eq!(dirty.derived_from, Some("snapshot"));
        // No snapshot handed: the db's parent is surveyed for information, and NOT said to refuse
        // launches (with no snapshot the fence is a blanket and refuses nothing by name).
        let by_db = preflight_state_home(None, &home.join("core.db").display().to_string());
        assert_eq!(by_db.derived_from, Some("db"));
        assert_eq!(by_db.state_home.as_deref(), Some(home.to_str().unwrap()));
        assert_eq!(by_db.unregistered, found);
        assert!(!by_db.refuses_launches, "{by_db:?}");
        // Inputs the intake fence leaves to the launch-time admission: unset, unresolvable, and a
        // resolvable path without the snapshot shape — all admitted here, refused later as today.
        assert_eq!(intake_fence_for(None), Ok(()));
        assert_eq!(intake_fence_for(Some(&base.join("absent"))), Ok(()));
        assert_eq!(intake_fence_for(Some(&skills.join("effective"))), Ok(()));
        let shapeless = preflight_state_home(Some(&skills.join("effective")), ":memory:");
        assert!(
            shapeless.state_home.is_none()
                && !shapeless.refuses_launches
                && shapeless
                    .error
                    .as_deref()
                    .is_some_and(|e| e.contains("skills/snapshots/<gen>")),
            "{shapeless:?}"
        );
        let unresolvable = preflight_state_home(Some(&base.join("absent")), ":memory:");
        assert!(
            unresolvable
                .error
                .as_deref()
                .is_some_and(|e| e.contains("does not resolve")),
            "{unresolvable:?}"
        );
        assert_eq!(preflight_state_home(None, ":memory:").state_home, None);
        // Remove the entries: the same tree is admitted again.
        std::fs::remove_dir_all(home.join("skills.fixture-debris-20260909")).unwrap();
        std::fs::remove_file(home.join("stray.txt")).unwrap();
        std::fs::remove_dir_all(skills.join("scratch")).unwrap();
        assert_eq!(intake_fence_for(Some(&gen7)), Ok(()));
        let _ = std::fs::remove_dir_all(&base);
    }
}
