//! P11 CODE GRAPH — graph-native recon: index a REAL repo via the wicked-estate indexer subprocess,
//! then PageRank its code graph for the most central symbols. This is the substrate the methodology
//! spine + memory cross-edges are built on. Skips cleanly if the indexer binary isn't available.

use std::sync::Mutex;

/// Both tests recon the SAME `src` into the same estate-home graph, so they must not index it
/// concurrently. The guard also serializes the env setup below.
static INDEX_GUARD: Mutex<()> = Mutex::new(());

/// Point the repo-graph root at a per-process scratch (`code_graph.rs` ADR, core#406): recon writes
/// the graph under `$WICKED_ESTATE_REPO_GRAPH_ROOT` — without the override, and with no daemon state
/// home bound on this thread, that is the developer's REAL default state home
/// (`~/.wicked-crew/repo-graphs`). Call only under INDEX_GUARD.
fn point_repo_graph_root_at_scratch() {
    std::env::set_var(
        "WICKED_ESTATE_REPO_GRAPH_ROOT",
        std::env::temp_dir().join(format!("wicked-core-p11-estate-{}", std::process::id())),
    );
}

fn indexer() -> Option<String> {
    let cand = "/tmp/wicked-tools/bin/wicked-estate";
    std::path::Path::new(cand)
        .exists()
        .then(|| cand.to_string())
}

#[test]
fn recon_indexes_and_ranks_a_real_codebase() {
    let Some(bin) = indexer() else {
        eprintln!("skipping p11: wicked-estate indexer not built (cargo install wicked-estate)");
        return;
    };
    let _g = INDEX_GUARD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    std::env::set_var("WICKED_ESTATE_BIN", &bin);
    point_repo_graph_root_at_scratch();

    // Index this crate's OWN src as a small real Rust codebase.
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let symbols = wicked_core::recon_repo(&src, &wicked_core::GraphId::local("p11-src"), 12)
        .expect("recon a real repo");

    assert!(
        !symbols.is_empty(),
        "graph-native recon surfaces ranked code symbols from a real repo"
    );
    assert_eq!(
        symbols[0].score_pct, 100,
        "the top symbol is the PageRank centrality leader (100% relative)"
    );
    assert!(
        symbols
            .iter()
            .all(|s| !s.name.is_empty() && !s.file.is_empty()),
        "every ranked symbol resolves to a real name + file, got: {symbols:?}"
    );
    // Scores are monotonically non-increasing (ranked).
    assert!(
        symbols.windows(2).all(|w| w[0].score_pct >= w[1].score_pct),
        "symbols are returned in descending centrality order"
    );
    eprintln!("recon top symbols: {symbols:?}");
}

#[test]
fn browse_and_node_detail_on_a_real_graph() {
    let Some(bin) = indexer() else {
        eprintln!("skipping p11 browse: indexer not built");
        return;
    };
    let _g = INDEX_GUARD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    std::env::set_var("WICKED_ESTATE_BIN", &bin);
    point_repo_graph_root_at_scratch();
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let _ = wicked_core::recon_repo(&src, &wicked_core::GraphId::local("p11-src"), 5)
        .expect("recon indexes the graph");
    // The graph THE RESOLVER placed — never a re-derived spelling (this line used to pin the
    // pre-FINDING-069 `.wicked/code-graph.db`, a path nothing has written for months).
    let graph = wicked_core::index_repo(&src, &wicked_core::GraphId::local("p11-src"))
        .expect("index resolves the graph path");
    let graph = graph.as_str();

    // The graph has node kinds (functions, etc.).
    let kinds = wicked_core::graph_kinds(graph).expect("kinds");
    assert!(!kinds.is_empty(), "the graph reports node kinds + counts");

    // Browse by name search.
    let hits = wicked_core::browse_nodes(graph, None, "recall", 20).expect("browse");
    let recall = hits
        .iter()
        .find(|n| n.name == "recall")
        .unwrap_or_else(|| panic!("browse finds 'recall', got: {hits:?}"));

    // Node detail resolves the node + its neighbor edges.
    let detail = wicked_core::node_detail(graph, &recall.id)
        .expect("detail ok")
        .expect("node present");
    assert_eq!(detail.node.name, "recall");
    eprintln!(
        "kinds={:?} | 'recall' neighbors={}",
        kinds,
        detail.neighbors.len()
    );
}

// ── Test-harness hygiene (core#311) — not a test ─────────────────────────────────────────────
/// Arm the hermetic emit spool BEFORE main (pre-main is single-threaded, so no test thread can
/// race it): engine paths under test fire coarse fire-and-forget `wicked.*` emissions, and with
/// no shared store configured those spool — which must land in a per-process temp file, never in
/// the operator's real `~/.something-wicked/wicked-apps/emit-outbox.ndjson` replay queue. Every
/// binary in this suite carries this block; `harness_hygiene.rs` fails the suite if one is missing.
///
/// SAFETY (`ctor(unsafe)`): runs before `main` on one thread and only sets one process env var
/// via the std API — no allocator setup, no threads, no panics across the FFI boundary.
#[ctor::ctor(unsafe)]
fn arm_hermetic_emit_spool() {
    wicked_apps_core::emit::hermetic_test_spool();
}
