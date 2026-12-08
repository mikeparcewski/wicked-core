//! (core#2109, option E) Listener acceptance cases the ENGINE runs, not the QE seat.
//!
//! The QE executor declares the cases (`{EVIDENCE_DIR}/acceptance/acceptance.json` and its case
//! files). The engine reads them into an [`AcceptanceSpec`], runs them once per executor attempt
//! in the checks-floor pod's own `cases` container against the server it starts in `checks`
//! ([`crate::acceptance_floor::run`], which returns a [`RawRun`]), and hands the reviewer a
//! bounded record of what ran.
//!
//! This file is the interface both build lanes code against: the floor pass fills a [`RawRun`],
//! the review folds it.

// The types land before their reader and writer (the floor pass and the review fold, core#2109
// lanes P and Q); the allow goes when they are wired.
#![allow(dead_code)]

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The vetted acceptance declaration, held in engine memory: the manifest's fields plus the case
/// files' text, read once from the evidence dir and never re-read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AcceptanceSpec {
    /// The package directory, relative to the tree (no `..`, not absolute).
    pub dir: String,
    /// Argv lists run in `checks` after the install, in order.
    pub prepare: Vec<Vec<String>>,
    /// The server under test, started by the engine in `checks`.
    pub serve: Serve,
    /// The cases, in manifest order.
    pub cases: Vec<CaseSpec>,
    /// Case file name to its full text (the ConfigMap's keys and values).
    pub texts: BTreeMap<String, String>,
}

/// How the engine starts the server under test in `checks`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Serve {
    pub argv: Vec<String>,
    /// Literal values, added to the pod's allow-listed env.
    pub env: BTreeMap<String, String>,
    /// The loopback port the server listens on (`127.0.0.1:<port>`).
    pub port: u16,
}

/// One declared case: a node:test file run in `cases` as an HTTP client of `ACCEPT_URL`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CaseSpec {
    pub id: String,
    /// One of the vetted case file names (a key of [`AcceptanceSpec::texts`]).
    pub file: String,
    pub timeout_s: u64,
}

/// What the floor pass observed, before the review turns it into a record.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RawRun {
    /// The floor that ran the pass (`None` when none was started).
    pub runner: Option<crate::checks_container::FloorRunner>,
    /// Set when the pass as a whole did not run: no case then counts, whatever [`Self::cases`] holds.
    pub not_run: Option<(NotRunClass, String)>,
    pub serve: ServeRaw,
    pub cases: Vec<CaseRaw>,
}

/// The served process, as the pass saw it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ServeRaw {
    /// It accepted a TCP connection on its port from `cases` within the ready bound.
    pub ready: bool,
    /// Its exit code, when it exited before teardown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
    #[serde(default)]
    pub stdout_tail: String,
    #[serde(default)]
    pub stderr_tail: String,
}

/// One case, as the pass ran it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CaseRaw {
    pub id: String,
    pub outcome: CaseOutcome,
    /// The exit code, when kubectl and the `cases` rc file agree on one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
    pub duration_ms: u64,
    /// The last TAP summary in the case's full stdout, when it printed one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tap: Option<TapSummary>,
    #[serde(default)]
    pub stdout_tail: String,
    #[serde(default)]
    pub stderr_tail: String,
    /// Where the case's full output was logged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub log_refs: Vec<String>,
}

/// A case's outcome. Only `Pass` can stand behind a reviewer's PASS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CaseOutcome {
    /// Exit 0, and the TAP gate held (at least one test; none skipped, todo or cancelled).
    Pass,
    /// A non-zero exit, or the server never became ready.
    Fail,
    /// The per-case bound passed.
    TimedOut,
    /// No evidence either way.
    NotRun { class: NotRunClass, reason: String },
}

/// Why a case or the whole pass did not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NotRunClass {
    /// The run's pod quota refused the ConfigMap or the acceptance pod.
    QuotaRefused,
    /// OOM, a lost stream, another admission refusal, the self-check: the floor, not the case.
    Infra,
    /// The case ran but proved nothing (TAP gate), or the case text does not fit the reviewer.
    Defective,
    /// The pass's wall budget ran out before this case.
    Budget,
    /// The run was cancelled, superseded or shut down.
    Cancelled,
    /// Only a host floor was available; cases run only in a pod.
    HostFloor,
    /// The declaration was refused (the reason names the field and the rule).
    Refused,
}

/// The counts in a node:test TAP summary (`# tests`, `# pass`, ...).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TapSummary {
    pub tests: u32,
    pub pass: u32,
    pub fail: u32,
    pub skipped: u32,
    pub todo: u32,
    pub cancelled: u32,
}
