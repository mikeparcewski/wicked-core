//! `AnyStore` — the runtime-selected estate backend, as ONE concrete type.
//!
//! The engine (wicked-core) programs against `&dyn GraphStore` / `&dyn GraphRead`, but the actor
//! that OWNS the store must hold a single concrete value it can lend under EVERY store param style
//! the codebase uses — `&dyn GraphRead`, `&impl GraphRead` (anonymous generic), and
//! `&mut dyn GraphStore`. A trait object (`Box<dyn GraphStore>`) satisfies none of the read-generic
//! ones (`Box<dyn GraphStore>` does not implement `GraphRead`, and `&dyn GraphStore → &dyn GraphRead`
//! would need trait-upcasting at every call). `AnyStore` is a CONCRETE enum over the compiled
//! backends that forwards the whole `GraphRead`/`GraphWrite` surface to whichever backend it holds,
//! so `&AnyStore` / `&mut AnyStore` coerce cleanly to every param style, and it satisfies any
//! `S: GraphRead + GraphWrite` bound directly. `GraphStore` comes free via estate's blanket impl.
//!
//! Backends are added here as one enum arm + one `on_backend!` line — the same "one module + one
//! factory arm, zero caller changes" shape estate's own `open_store` factory uses.

#[cfg(feature = "postgres")]
use wicked_estate_store::PostgresStore;
use wicked_estate_store::{SqliteStore, WalCheckpointStats};

use wicked_estate_core::{
    Annotation, Change, ChangeOp, Direction, Edge, EdgeKind, EdgeSupport, GraphRead, GraphStats,
    GraphWrite, HistoricalEdge, Node, NodeSemantics, RepoInfo, Result, StoreCapabilities, Subgraph,
    SupportFact, SupportOwner, SupportOwnerState, SupportReplacement, SymbolId, SymbolQuery,
    TraversalSpec, UnresolvedRef,
};

/// The estate graph backend chosen at runtime, as one concrete type. See the module docs.
pub enum AnyStore {
    /// The zero-infra default: estate's embedded SQLite backend.
    Sqlite(SqliteStore),
    /// estate's Postgres backend — compiled ONLY under the `postgres` feature.
    #[cfg(feature = "postgres")]
    Postgres(PostgresStore),
}

impl AnyStore {
    /// Wrap an already-open SQLite backend.
    pub fn sqlite(store: SqliteStore) -> Self {
        AnyStore::Sqlite(store)
    }

    /// Wrap an already-open Postgres backend.
    #[cfg(feature = "postgres")]
    pub fn postgres(store: PostgresStore) -> Self {
        AnyStore::Postgres(store)
    }

    /// (core#2173) Read a graph meta key on either backend (estate's `GraphStoreMutExt`), so the
    /// engine reads a repo graph's `indexed_root` the same way on a team graph.
    pub fn meta_get_key(&self, key: &str) -> Option<String> {
        use wicked_estate_store::GraphStoreMutExt;
        match self {
            AnyStore::Sqlite(s) => s.meta_get_key(key),
            #[cfg(feature = "postgres")]
            AnyStore::Postgres(s) => s.meta_get_key(key),
        }
    }

    /// (core#2173) Write a graph meta key on either backend; the error is the backend's.
    pub fn meta_set(&mut self, key: &str, value: &str) -> Result<()> {
        match self {
            AnyStore::Sqlite(s) => s.meta_set(key, value),
            #[cfg(feature = "postgres")]
            AnyStore::Postgres(s) => s.meta_set(key, value),
        }
    }

    /// TRUNCATE-checkpoint the backend's WAL (`SqliteStore::checkpoint_truncate`: busy-tolerant,
    /// never blocking — a concurrent `open_readonly` holder yields `busy: true` and the checkpoint
    /// simply defers to a later call). The Postgres backend has no SQLite WAL, so that arm is a
    /// no-op returning the `-1` no-WAL sentinel stats (`WalCheckpointStats::default`). Like `compact`, an operational method — deliberately NOT part
    /// of the `GraphWrite` contract.
    pub fn checkpoint_truncate(&mut self) -> Result<WalCheckpointStats> {
        match self {
            AnyStore::Sqlite(s) => s.checkpoint_truncate(),
            #[cfg(feature = "postgres")]
            AnyStore::Postgres(_) => Ok(WalCheckpointStats::default()),
        }
    }
}

/// Dispatch a call to whichever backend this `AnyStore` currently holds. The `postgres` arm is
/// compiled only under the feature, so the default build is a trivial single-arm match.
macro_rules! on_backend {
    ($self:ident, $s:ident => $call:expr) => {
        match $self {
            AnyStore::Sqlite($s) => $call,
            #[cfg(feature = "postgres")]
            AnyStore::Postgres($s) => $call,
        }
    };
}

impl GraphRead for AnyStore {
    fn capabilities(&self) -> StoreCapabilities {
        on_backend!(self, s => s.capabilities())
    }
    fn get_node(&self, id: &SymbolId) -> Result<Option<Node>> {
        on_backend!(self, s => s.get_node(id))
    }
    fn find_symbols(&self, query: &SymbolQuery) -> Result<Vec<Node>> {
        on_backend!(self, s => s.find_symbols(query))
    }
    // estate 0.22.0 (#177 / #218): provided methods a backend may override with a store-side
    // query (`SqliteStore` pushes the COUNT down) — forwarded so the override is not bypassed.
    fn count_symbols(&self, query: &SymbolQuery) -> Result<usize> {
        on_backend!(self, s => s.count_symbols(query))
    }
    fn find_structural_symbols(&self, query: &SymbolQuery) -> Result<Vec<Node>> {
        on_backend!(self, s => s.find_structural_symbols(query))
    }
    // estate 0.35 (#358): both backends answer from a name index; the default scans every symbol.
    fn find_symbols_by_name_prefix(&self, prefix: &str, limit: Option<usize>) -> Result<Vec<Node>> {
        on_backend!(self, s => s.find_symbols_by_name_prefix(prefix, limit))
    }
    fn neighbors(&self, id: &SymbolId, dir: Direction) -> Result<Vec<Edge>> {
        on_backend!(self, s => s.neighbors(id, dir))
    }
    fn traverse(&self, start: &SymbolId, spec: &TraversalSpec) -> Result<Subgraph> {
        on_backend!(self, s => s.traverse(start, spec))
    }
    fn traverse_multi(&self, starts: &[SymbolId], spec: &TraversalSpec) -> Result<Subgraph> {
        on_backend!(self, s => s.traverse_multi(starts, spec))
    }
    fn all_nodes(&self) -> Result<Vec<Node>> {
        on_backend!(self, s => s.all_nodes())
    }
    fn all_edges(&self) -> Result<Vec<Edge>> {
        on_backend!(self, s => s.all_edges())
    }
    fn unresolved_refs_for_name(&self, name: &str) -> Result<Vec<UnresolvedRef>> {
        on_backend!(self, s => s.unresolved_refs_for_name(name))
    }
    // The trait default answers `None` (count unknown), so an unforwarded wrapper would turn
    // every proven absence into "unknown".
    fn count_unresolved_refs_from(&self, from: &[SymbolId]) -> Result<Option<u64>> {
        on_backend!(self, s => s.count_unresolved_refs_from(from))
    }
    fn indexed_files(&self) -> Result<Vec<String>> {
        on_backend!(self, s => s.indexed_files())
    }
    fn file_digest(&self, file: &str) -> Result<Option<String>> {
        on_backend!(self, s => s.file_digest(file))
    }
    fn file_git_sha(&self, file: &str) -> Result<Option<String>> {
        on_backend!(self, s => s.file_git_sha(file))
    }
    fn repo_info(&self) -> Result<Option<RepoInfo>> {
        on_backend!(self, s => s.repo_info())
    }
    fn edge_history(&self, file: &str) -> Result<Vec<HistoricalEdge>> {
        on_backend!(self, s => s.edge_history(file))
    }
    fn file_content(&self, file: &str) -> Result<Option<String>> {
        on_backend!(self, s => s.file_content(file))
    }
    // estate 0.23.0 (#220): the per-file value-flow call refs the incremental index replays.
    // The trait default records nothing, so an unforwarded wrapper would silently keep every
    // caller on the re-extract path.
    fn file_call_refs(&self, file: &str) -> Result<Option<String>> {
        on_backend!(self, s => s.file_call_refs(file))
    }
    fn symbol_source(&self, node: &Node) -> Result<Option<String>> {
        on_backend!(self, s => s.symbol_source(node))
    }
    fn changes_since(&self, cursor: u64) -> Result<Vec<Change>> {
        on_backend!(self, s => s.changes_since(cursor))
    }
    fn node_semantics(&self, symbol: &SymbolId) -> Result<Option<NodeSemantics>> {
        on_backend!(self, s => s.node_semantics(symbol))
    }
    // core#1668 (estate#438/#460): the re-extract snapshot. Both backends answer with one query
    // and serialize it with `set_node_semantics` inside the batch (estate#463).
    fn semantics_in_files(&self, files: &[&str]) -> Result<Vec<(String, SymbolId, NodeSemantics)>> {
        on_backend!(self, s => s.semantics_in_files(files))
    }
    fn find_by_requirement(&self, requirement: &str) -> Result<Vec<Node>> {
        on_backend!(self, s => s.find_by_requirement(requirement))
    }
    fn annotations(&self, symbol: &SymbolId) -> Result<Vec<Annotation>> {
        on_backend!(self, s => s.annotations(symbol))
    }
    fn annotations_by_type(&self, ty: &str) -> Result<Vec<(SymbolId, Annotation)>> {
        on_backend!(self, s => s.annotations_by_type(ty))
    }
    fn annotations_stale_since(&self, cutoff: i64) -> Result<Vec<(SymbolId, Annotation)>> {
        on_backend!(self, s => s.annotations_stale_since(cutoff))
    }
    fn symbol_epoch(&self, id: &SymbolId) -> Result<Option<u64>> {
        on_backend!(self, s => s.symbol_epoch(id))
    }
    // TS-S2A support plane (estate 0.21.0, ENGINE-CONTRACT §3.4) — forwarded, never interpreted.
    fn edge_supports(
        &self,
        source: &SymbolId,
        target: &SymbolId,
        kind: &EdgeKind,
    ) -> Result<Vec<EdgeSupport>> {
        on_backend!(self, s => s.edge_supports(source, target, kind))
    }
    fn support_generation(&self, owner: &SupportOwner) -> Result<Option<u64>> {
        on_backend!(self, s => s.support_generation(owner))
    }
    fn support_owners(&self) -> Result<Vec<SupportOwnerState>> {
        on_backend!(self, s => s.support_owners())
    }
    fn stats(&self) -> Result<GraphStats> {
        on_backend!(self, s => s.stats())
    }
}

impl GraphWrite for AnyStore {
    fn begin_batch(&mut self) -> Result<()> {
        on_backend!(self, s => s.begin_batch())
    }
    fn commit_batch(&mut self) -> Result<()> {
        on_backend!(self, s => s.commit_batch())
    }
    fn upsert_nodes(&mut self, nodes: &[Node]) -> Result<()> {
        on_backend!(self, s => s.upsert_nodes(nodes))
    }
    fn upsert_edges(&mut self, edges: &[Edge]) -> Result<()> {
        on_backend!(self, s => s.upsert_edges(edges))
    }
    fn upsert_unresolved_refs(&mut self, refs: &[UnresolvedRef]) -> Result<()> {
        on_backend!(self, s => s.upsert_unresolved_refs(refs))
    }
    fn remove_file(&mut self, file: &str) -> Result<()> {
        on_backend!(self, s => s.remove_file(file))
    }
    fn set_file_digest(&mut self, file: &str, digest: &str) -> Result<()> {
        on_backend!(self, s => s.set_file_digest(file, digest))
    }
    fn set_repo_info(&mut self, info: &RepoInfo) -> Result<()> {
        on_backend!(self, s => s.set_repo_info(info))
    }
    fn set_file_content(&mut self, file: &str, text: &str) -> Result<()> {
        on_backend!(self, s => s.set_file_content(file, text))
    }
    fn set_file_call_refs(&mut self, file: &str, refs_json: &str) -> Result<()> {
        on_backend!(self, s => s.set_file_call_refs(file, refs_json))
    }
    fn prune_dangling_edges(&mut self) -> Result<usize> {
        on_backend!(self, s => s.prune_dangling_edges())
    }
    fn log_change(&mut self, op: ChangeOp, target: &str) -> Result<()> {
        on_backend!(self, s => s.log_change(op, target))
    }
    fn set_node_semantics(
        &mut self,
        symbol: &SymbolId,
        description: Option<&str>,
        requirement: Option<&str>,
        validation: Option<&wicked_estate_core::ValidationClaim>,
    ) -> Result<()> {
        on_backend!(self, s => s.set_node_semantics(symbol, description, requirement, validation))
    }
    // core#1668: the trait defaults say "cannot restore" and refuse the write, so an unforwarded
    // wrapper makes a re-extract drop every description, requirement and validation claim in
    // the re-extracted files.
    fn can_restore_node_semantics(&self) -> bool {
        on_backend!(self, s => s.can_restore_node_semantics())
    }
    fn restore_node_semantics(
        &mut self,
        symbol: &SymbolId,
        semantics: &NodeSemantics,
    ) -> Result<()> {
        on_backend!(self, s => s.restore_node_semantics(symbol, semantics))
    }
    // estate 0.35: SQLite keeps a search-miss log; the default records nothing.
    fn record_search_miss(
        &mut self,
        query: &str,
        searched_at: i64,
        session_id: Option<&str>,
    ) -> Result<()> {
        on_backend!(self, s => s.record_search_miss(query, searched_at, session_id))
    }
    fn annotate(&mut self, symbol: &SymbolId, annotation: Annotation) -> Result<()> {
        on_backend!(self, s => s.annotate(symbol, annotation))
    }
    fn delete_annotations(
        &mut self,
        symbol: &SymbolId,
        ty: Option<&str>,
        key: &str,
    ) -> Result<usize> {
        on_backend!(self, s => s.delete_annotations(symbol, ty, key))
    }
    fn replace_edge_supports(
        &mut self,
        owner: &SupportOwner,
        generation: u64,
        facts: &[SupportFact],
    ) -> Result<SupportReplacement> {
        on_backend!(self, s => s.replace_edge_supports(owner, generation, facts))
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        open_store_any, synthetic_symbol, GraphRead, GraphStore, GraphWrite, Language, Location,
        Node, NodeKind, Span, SYMBOL_SCHEME,
    };

    fn seed_via_generic<S: GraphRead + GraphWrite>(store: &mut S, tag: &str) {
        let sym = synthetic_symbol("anystore_test", tag);
        let node = Node::new(
            sym,
            NodeKind::Other("anystore_test".to_string()),
            tag.to_string(),
            Language::new(SYMBOL_SCHEME),
            Location::new(format!("anystore_test/{tag}"), Span::ZERO),
        );
        store.begin_batch().unwrap();
        store.upsert_nodes(&[node]).unwrap();
        store.commit_batch().unwrap();
    }

    fn reads_back_via_dyn(store: &dyn GraphStore, tag: &str) -> bool {
        store
            .get_node(&synthetic_symbol("anystore_test", tag))
            .unwrap()
            .is_some()
    }

    /// The TS-S2A support plane through the SAME two call styles (core#742): one owner replaces
    /// its support set through an `S: GraphRead + GraphWrite` bound, and every one of the four
    /// forwarded methods answers through `&dyn GraphStore` — `edge_supports` (the rows behind the
    /// public edge), `support_generation` (the owner's last generation), `support_owners` (the
    /// owner listed with it), and a same-generation `replace_edge_supports` replay (idempotent,
    /// nothing written). Endpoints are two `tag`-unique nodes; the owner's snapshot is `tag` too,
    /// so re-runs on a shared backend never read another run's rows.
    fn support_plane_round_trip<S: GraphRead + GraphWrite>(store: &mut S, tag: &str) {
        use wicked_estate_core::{Edge, EdgeKind, ResolutionTier, SupportFact, SupportOwner};
        let (from, to) = (format!("{tag}-from"), format!("{tag}-to"));
        seed_via_generic(store, &from);
        seed_via_generic(store, &to);
        let (source, target) = (
            synthetic_symbol("anystore_test", &from),
            synthetic_symbol("anystore_test", &to),
        );
        let owner = SupportOwner::new("anystore_test", tag).unwrap();
        assert_eq!(store.support_generation(&owner).unwrap(), None);
        assert!(store
            .support_owners()
            .unwrap()
            .iter()
            .all(|o| o.owner != owner));
        let fact = SupportFact::new(
            format!("{tag} fact 1"),
            Edge::new(
                source.clone(),
                target.clone(),
                EdgeKind::Calls,
                ResolutionTier::Scip,
                "anystore_test",
            ),
        )
        .unwrap();
        let applied = store
            .replace_edge_supports(&owner, 1, std::slice::from_ref(&fact))
            .unwrap();
        assert!(
            !applied.replayed && applied.asserted == 1 && applied.generation == 1,
            "{applied:?}"
        );
        let replay = store
            .replace_edge_supports(&owner, 1, std::slice::from_ref(&fact))
            .unwrap();
        assert!(replay.replayed && replay.asserted == 0, "{replay:?}");

        let read: &dyn GraphStore = &*store;
        let rows = read
            .edge_supports(&source, &target, &EdgeKind::Calls)
            .unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].owner, owner);
        assert_eq!(rows[0].generation, 1);
        assert_eq!(rows[0].fact_id, format!("{tag} fact 1"));
        assert_eq!(read.support_generation(&owner).unwrap(), Some(1));
        let owners = read.support_owners().unwrap();
        assert!(
            owners.iter().any(|o| o.owner == owner && o.generation == 1),
            "{owners:?}"
        );
        assert!(
            read.neighbors(&source, super::Direction::Dependencies)
                .unwrap()
                .iter()
                .any(|e| e.target == target && e.kind == EdgeKind::Calls),
            "the replaced support projects a public edge"
        );
    }

    #[test]
    fn any_store_sqlite_bridges_generic_bound_and_dyn_object() {
        // The whole point: ONE concrete `AnyStore` value written through an `S: GraphRead +
        // GraphWrite` bound reads back through a `&dyn GraphStore` object — the two call styles the
        // engine mixes. If AnyStore's forwarding were wrong, the read would miss.
        let mut store = open_store_any(Some(":memory:")).expect("open in-memory AnyStore");
        seed_via_generic(&mut store, "n1");
        assert!(
            reads_back_via_dyn(&store, "n1"),
            "node written via a generic S bound must read back via &dyn GraphStore"
        );
    }

    /// core#742: the four TS-S2A methods estate 0.21.0 added are forwarded, not stubbed — a
    /// support set replaced through the generic bound is what `&dyn GraphStore` reads back.
    #[test]
    fn any_store_sqlite_forwards_the_support_plane_742() {
        let mut store = open_store_any(Some(":memory:")).expect("open in-memory AnyStore");
        support_plane_round_trip(&mut store, "s2a");
    }

    /// core#1668: a re-extract keeps a file's semantic fields. The indexer's own order (estate
    /// `index_path_inner`): inside one batch, snapshot the file's fields with
    /// `semantics_in_files`, `remove_file`, re-upsert the re-extracted node, then
    /// `restore_node_semantics` when the store says it can. Driven through `&mut dyn GraphStore`,
    /// the type the engine lends, so an unforwarded default ("cannot restore") drops the
    /// requirement and the validation claim.
    fn re_extract_keeps_semantics(store: &mut dyn GraphStore, tag: &str) {
        use wicked_estate_core::ValidationClaim;
        let file = format!("anystore_test/{tag}");
        let sym = synthetic_symbol("anystore_test", tag);
        let node = Node::new(
            sym.clone(),
            NodeKind::Other("anystore_test".to_string()),
            tag.to_string(),
            Language::new(SYMBOL_SCHEME),
            Location::new(file.clone(), Span::ZERO),
        );
        store.begin_batch().unwrap();
        store.upsert_nodes(std::slice::from_ref(&node)).unwrap();
        store
            .set_node_semantics(
                &sym,
                Some("totals the ledger"),
                Some("REQ-1668"),
                Some(&ValidationClaim::new(true, "reviewer-1668").unwrap()),
            )
            .unwrap();
        store.commit_batch().unwrap();
        let before = store
            .node_semantics(&sym)
            .unwrap()
            .expect("seeded semantics");
        assert_eq!(before.requirement.as_deref(), Some("REQ-1668"));

        assert!(
            store.can_restore_node_semantics(),
            "AnyStore must report its backend's restore support"
        );
        store.begin_batch().unwrap();
        let snapshot = store.semantics_in_files(&[file.as_str()]).unwrap();
        assert_eq!(snapshot.len(), 1, "{snapshot:?}");
        assert_eq!(
            (snapshot[0].0.as_str(), &snapshot[0].1),
            (file.as_str(), &sym)
        );
        store.remove_file(&file).unwrap();
        store.upsert_nodes(std::slice::from_ref(&node)).unwrap();
        for (_, symbol, semantics) in &snapshot {
            store.restore_node_semantics(symbol, semantics).unwrap();
        }
        store.commit_batch().unwrap();
        assert_eq!(
            store.node_semantics(&sym).unwrap(),
            Some(before),
            "re-extract must keep the requirement and the original validation claim"
        );
    }

    #[test]
    fn any_store_sqlite_re_extract_keeps_requirements_1668() {
        let mut store = open_store_any(Some(":memory:")).expect("open in-memory AnyStore");
        re_extract_keeps_semantics(&mut store, "re-extract");
    }

    /// core#1668: estate's own store contract, run on the wrapper. It asserts the restore
    /// capability first and covers the snapshot/restore, redaction and name-prefix cases, so a
    /// defaulted method AnyStore fails to forward shows up here, not in a re-index.
    #[test]
    fn any_store_sqlite_passes_estate_graph_store_suite_1668() {
        // History on, as estate's own SQLite conformance run sets it: the suite asserts that
        // `remove_file` archives edges into `edge_history`.
        let mut sqlite = crate::SqliteStore::in_memory().expect("open in-memory sqlite");
        sqlite
            .set_history_enabled(true)
            .expect("enable edge history");
        let mut store = super::AnyStore::sqlite(sqlite);
        wicked_estate_core::conformance::graph_store_suite(&mut store);
    }

    // §5 backend-parity: AnyStore must bridge the SAME generic→dyn call styles through Postgres.
    // Skips when TEST_POSTGRES_URL is absent (local dev without a running Postgres); the CI
    // `postgres-parity` job always sets it so this is a hard runtime assertion there (core#30).
    // Uses a per-process unique tag so re-runs on a shared Postgres never mask write failures by
    // reading a node a prior run inserted.
    #[cfg(feature = "postgres")]
    #[test]
    fn postgres_open_store_any_round_trip() {
        let url = match std::env::var("TEST_POSTGRES_URL") {
            Ok(u) if !u.is_empty() => u,
            _ => {
                eprintln!(
                    "TEST_POSTGRES_URL not set — postgres round-trip not run (counted as passed)"
                );
                return;
            }
        };
        // Every row this run writes must be NEW to the shared database, so the tags carry the
        // clock beside the pid (pids recycle): a stale row from an earlier run can never satisfy
        // the read-back.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let tag = format!("n1-pid{}-{nanos}", std::process::id());
        // Estate refuses a Postgres spec without `?schema=` before it connects (one team database
        // holds a schema per store and repo); this test's store gets its own.
        let sep = if url.contains('?') { '&' } else { '?' };
        let spec = format!("{url}{sep}schema=estate_graph__core_parity");
        let mut store =
            open_store_any(Some(&spec)).expect("open postgres AnyStore via TEST_POSTGRES_URL");
        seed_via_generic(&mut store, &tag);
        assert!(
            reads_back_via_dyn(&store, &tag),
            "node written via generic S bound must read back via &dyn GraphStore on Postgres backend"
        );
        // core#742: the support plane forwards through the Postgres arm too.
        support_plane_round_trip(
            &mut store,
            &format!("s2a-pid{}-{nanos}", std::process::id()),
        );
        // core#1668: the semantics restore forwards through the Postgres arm too.
        re_extract_keeps_semantics(
            &mut store,
            &format!("re-extract-pid{}-{nanos}", std::process::id()),
        );
    }

    // §5 backend-parity note: the DEFAULT build (no `postgres` feature) must REJECT a postgres spec
    // loudly — never silently open SQLite instead (deny-dominates). Real parity runs only under
    // `--features postgres` against a provisioned Postgres, so this asserts the rejection path.
    #[test]
    #[cfg(not(feature = "postgres"))]
    fn postgres_spec_fails_closed_without_feature() {
        for spec in [
            "postgres://localhost/estate",
            "postgresql://localhost/estate",
        ] {
            let result = open_store_any(Some(spec));
            assert!(
                result.is_err(),
                "a postgres spec must be refused when built without the feature"
            );
            // `.err().unwrap()` (not `expect_err`) avoids requiring `AnyStore: Debug`.
            let err = result.err().unwrap().to_string();
            assert!(
                err.contains("postgres` feature"),
                "expected a loud fail-closed error naming the feature, got: {err}"
            );
        }
    }
}
