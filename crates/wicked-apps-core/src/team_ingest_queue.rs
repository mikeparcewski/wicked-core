//! Land a settled QE ledger on the team store without making the engine wait (crew#2155).
//!
//! When a QE unit settles, the engine calls [`schedule`] with the run's ledger root (`<evidence root>/.wicked-qe`) and
//! the crew run id. That only appends one line to `ingest-queue.ndjson` beside the dead-letter outbox and wakes a worker
//! thread: no network on the calling thread. The worker walks each queued root with [`crate::team_ingest::ingest_tree`]
//! onto the store named by `WICKED_QE_TEAM_DB` and removes the entry once every file landed.
//!
//! Same file protocol as the emit queue (`emit::drain_with`): a pass renames the queue to a name of its own, finishes
//! leftovers of an interrupted pass first, puts every unfinished entry back BEFORE deleting its file, and stops at the
//! first store error. An entry that fails 8 times moves to `ingest-dead.ndjson` for an operator. Ingest is idempotent
//! (content-addressed ids), so a retry, a crash mid-way or two daemons can never duplicate a record. A ledger written
//! after settle is picked up by the next run's ingest of the same root or by `wicked-crew qe migrate --to-team`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::emit::{queue_path, redact_userinfo, DrainOutcome};
use crate::team_ingest::{ingest_tree, IngestOptions};
use crate::{is_pg_spec, open_store_any, AnyStore};

/// The team store the settled ledgers land on (a `postgres://...?schema=<prefix>_qe` spec): exported by the daemon, read
/// here, and stripped from every spawn ([`crate::spawn::ENGINE_INTERNAL_ENV`]) because it carries the credential.
pub const QE_TEAM_DB_ENV: &str = "WICKED_QE_TEAM_DB";
pub const INGEST_QUEUE_FILE: &str = "ingest-queue.ndjson";
pub const INGEST_DEAD_FILE: &str = "ingest-dead.ndjson";
/// The label every live-ingested ledger carries (the same one `wicked-crew qe migrate` uses, so both land one record).
pub const QE_LABEL: &str = "qe-ledger";
const DRAINING_INFIX: &str = ".draining.";
const MAX_ATTEMPTS: u64 = 8;

static FILE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static PASS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn lock<'a>(m: &'a std::sync::Mutex<()>) -> std::sync::MutexGuard<'a, ()> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// The queue file beside the outbox, when this process owns an outbox.
pub fn ingest_queue_path() -> Option<PathBuf> {
    queue_path().map(|q| q.with_file_name(INGEST_QUEUE_FILE))
}

/// Queue the ledger at `ledger_root` (run `scope`) for the team store. Best effort and never blocking: `false` when
/// there is nothing to do (no team QE store configured, no outbox to hold a queue) or the line could not be written.
pub fn schedule(ledger_root: &Path, scope: &str) -> bool {
    let Ok(spec) = std::env::var(QE_TEAM_DB_ENV) else {
        return false;
    };
    let Some(queue) = ingest_queue_path() else {
        return false;
    };
    if !is_pg_spec(&spec) {
        return false;
    }
    let line = serde_json::json!({"root": ledger_root.to_string_lossy(), "scope": scope, "label": QE_LABEL});
    let ok = {
        let _g = lock(&FILE_LOCK);
        crate::emit::append_record(&queue, &line).is_ok()
    };
    if ok {
        wake();
    } else {
        eprintln!("EMIT-DEADLETTER: could not queue the QE ledger {} for the team store; `wicked-crew qe migrate --to-team` lands it later", ledger_root.display());
    }
    ok
}

static WAKE: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>> = std::sync::Mutex::new(None);
#[cfg(test)]
static PAUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn wake() {
    #[cfg(test)]
    if PAUSED.load(std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let mut slot = WAKE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(tx) = slot.as_ref() {
        if tx.send(()).is_ok() {
            return;
        }
    }
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    if std::thread::Builder::new()
        .name("wicked-qe-ingest".to_string())
        .spawn(move || worker(rx))
        .is_ok()
    {
        let _ = tx.send(());
        *slot = Some(tx);
    } else {
        *slot = None;
    }
}

/// Whether the queue or a moved-aside file an interrupted pass left holds anything to do.
pub fn has_work(queue: &Path) -> bool {
    queue.exists() || next_draining(queue).is_some()
}

/// Start the worker for entries an earlier run left (a daemon restart), including a moved-aside file a crash left.
pub fn resume() {
    if let (Ok(spec), Some(q)) = (std::env::var(QE_TEAM_DB_ENV), ingest_queue_path()) {
        if is_pg_spec(&spec) && has_work(&q) {
            wake();
        }
    }
}

fn worker(rx: std::sync::mpsc::Receiver<()>) {
    let mut pause = Duration::from_secs(1);
    loop {
        if let Err(std::sync::mpsc::RecvTimeoutError::Disconnected) =
            rx.recv_timeout(Duration::from_secs(60))
        {
            return;
        }
        while rx.try_recv().is_ok() {}
        loop {
            let outcome = std::panic::catch_unwind(drain_once).unwrap_or(DrainOutcome::Unavailable);
            match outcome {
                DrainOutcome::Empty | DrainOutcome::Landed => {
                    pause = Duration::from_secs(1);
                    break;
                }
                DrainOutcome::Unavailable => {
                    std::thread::sleep(pause);
                    pause = (pause * 2).min(Duration::from_secs(60));
                    while rx.try_recv().is_ok() {}
                }
            }
        }
    }
}

/// One pass over the queue against the configured store.
pub fn drain_once() -> DrainOutcome {
    let (Ok(spec), Some(queue)) = (std::env::var(QE_TEAM_DB_ENV), ingest_queue_path()) else {
        return DrainOutcome::Empty;
    };
    if !is_pg_spec(&spec) {
        return DrainOutcome::Empty;
    }
    let dead = queue.with_file_name(INGEST_DEAD_FILE);
    drain_with(&queue, &dead, &mut || open_store_any(Some(&spec)))
}

/// One pass (see the module doc). `open` reaches the store; entries that cannot be finished go back to `queue`.
pub fn drain_with(
    queue: &Path,
    dead: &Path,
    open: &mut dyn FnMut() -> anyhow::Result<AnyStore>,
) -> DrainOutcome {
    drain_with_probe(queue, dead, open, &|store| {
        use wicked_estate_core::GraphRead;
        store
            .get_node(&crate::synthetic_symbol(crate::EVENT, "drain-probe"))
            .is_ok()
    })
}

/// [`drain_with`] with the liveness probe injected. A failure counts as an attempt against its entry only while the store
/// still answers the probe (the database said no to THIS entry); while it does not answer (a dropped connection, a pooler up
/// with the database down) it is an outage and leaves the counter alone, so a flapping link never dead-letters a healthy entry.
pub fn drain_with_probe(
    queue: &Path,
    dead: &Path,
    open: &mut dyn FnMut() -> anyhow::Result<AnyStore>,
    probe: &dyn Fn(&mut AnyStore) -> bool,
) -> DrainOutcome {
    let _pass = lock(&PASS_LOCK);
    let mut landed = false;
    loop {
        let work = match next_draining(queue) {
            Some(f) => f,
            None => {
                let aside = queue.with_file_name(format!(
                    "{}{DRAINING_INFIX}{}",
                    queue
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(INGEST_QUEUE_FILE),
                    uuid::Uuid::new_v4().simple()
                ));
                let moved = {
                    let _g = lock(&FILE_LOCK);
                    matches!(std::fs::metadata(queue), Ok(m) if m.len() > 0)
                        && std::fs::rename(queue, &aside).is_ok()
                };
                if !moved {
                    return if landed {
                        DrainOutcome::Landed
                    } else {
                        DrainOutcome::Empty
                    };
                }
                aside
            }
        };
        let mut store = match open() {
            Ok(s) => s,
            Err(e) => {
                eprintln!(
                    "EMIT-DEADLETTER: the team QE store is unreachable ({}); {} stays queued",
                    redact_userinfo(&e.to_string()),
                    work.display()
                );
                return DrainOutcome::Unavailable;
            }
        };
        let text = match std::fs::read(&work) {
            Ok(b) => String::from_utf8_lossy(&b).into_owned(),
            Err(_) => return DrainOutcome::Unavailable,
        };
        let mut back: Vec<(PathBuf, serde_json::Value)> = Vec::new();
        let mut trouble = false;
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let mut rec: serde_json::Value = match serde_json::from_str(line) {
                Ok(v) => v,
                Err(_) => {
                    back.push((
                        dead.to_path_buf(),
                        serde_json::json!({"raw": line, "reason": "not a queue entry"}),
                    ));
                    continue;
                }
            };
            if trouble {
                back.push((queue.to_path_buf(), rec));
                continue;
            }
            let (Some(root), Some(scope)) = (
                rec["root"].as_str().map(PathBuf::from),
                rec["scope"].as_str().map(str::to_owned),
            ) else {
                back.push((
                    dead.to_path_buf(),
                    serde_json::json!({"raw": line, "reason": "entry has no root or scope"}),
                ));
                continue;
            };
            // Only a QE ledger root: the engine queues `<evidence root>/.wicked-qe`; anything else in the queue is not ours.
            if root.file_name().and_then(|n| n.to_str()) != Some(".wicked-qe") {
                back.push((dead.to_path_buf(), serde_json::json!({"raw": line, "reason": "entry root is not a .wicked-qe directory"})));
                continue;
            }
            let label = rec["label"].as_str().unwrap_or(QE_LABEL).to_owned();
            // (why, outage): `outage` is true when the failure says the STORE is away or not accepting writes right now.
            let outcome: Result<(), (String, bool)> = match std::fs::symlink_metadata(&root) {
                // A ledger that is gone is nothing to ingest, not a retry forever (stated limit: a root that vanished
                // before its ingest, or a walk the caps truncated, is accepted as done).
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                _ => {
                    // A panic in one entry's ingest is a deterministic failure of THAT entry (it spends an attempt), so a
                    // poison entry dead-letters instead of wedging the queue behind it.
                    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        ingest_tree(&root, &IngestOptions::new(label, scope), &mut store, false)
                    }));
                    match run {
                        Ok(Ok(r)) if r.failed.is_empty() => Ok(()),
                        Ok(Ok(r)) => {
                            let outage = r.failed.iter().any(|(_, why)| is_outage(why));
                            Err((format!("{} file(s) did not land", r.failed.len()), outage))
                        }
                        Ok(Err(e)) => {
                            let why = redact_userinfo(&e.to_string());
                            let outage = is_outage(&why);
                            Err((why, outage))
                        }
                        Err(_) => Err(("the ingest panicked".to_string(), false)),
                    }
                }
            };
            if let Err((why, outage)) = outcome {
                trouble = true;
                // An attempt is spent only by a DETERMINISTIC per-entry failure: the store answers the probe and the failure
                // is not the kind a failover, a read-only interval, a dropped connection or a serialization conflict
                // produces. Those are an outage: no attempt, back off, the entry waits.
                let spend = !outage && probe(&mut store);
                let attempts = rec["attempts"].as_u64().unwrap_or(0) + u64::from(spend);
                rec["attempts"] = serde_json::json!(attempts);
                if attempts >= MAX_ATTEMPTS {
                    rec["reason"] = serde_json::json!(why);
                    back.push((dead.to_path_buf(), rec));
                } else {
                    back.push((queue.to_path_buf(), rec));
                }
            }
        }
        let mut safe = true;
        {
            let _g = lock(&FILE_LOCK);
            for (target, rec) in &back {
                if crate::emit::append_record(target, rec).is_err() {
                    safe = false;
                }
            }
        }
        if !safe {
            return DrainOutcome::Unavailable;
        }
        if let Err(e) = std::fs::remove_file(&work) {
            if e.kind() != std::io::ErrorKind::NotFound {
                // The file stays (its entries are already back in the queue or landed: a retry is idempotent) and the pass
                // backs off instead of spinning on it.
                eprintln!(
                    "EMIT-DEADLETTER: could not remove {} after its entries were handled: {}",
                    work.display(),
                    e.kind()
                );
                return DrainOutcome::Unavailable;
            }
        }
        landed = true;
        if trouble {
            return DrainOutcome::Unavailable;
        }
    }
}

/// Whether a failure's text says the STORE is away or not taking writes right now, as opposed to refusing this entry: a read-only
/// interval (failover, replica promotion: SQLSTATE 25006), a dropped or timed-out connection, a server starting up or shutting
/// down (57P01/57P03, in recovery), a serialization failure or deadlock (40001/40P01), SQLite's read-only database.
pub fn is_outage(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    [
        "read-only",
        "read only",
        "readonly",
        "25006",
        "connection",
        "timed out",
        "timeout",
        "pool ",
        "broken pipe",
        "terminating",
        "shutting down",
        "starting up",
        "in recovery",
        "could not serialize",
        "serialization",
        "40001",
        "deadlock",
        "40p01",
        "57p01",
        "57p03",
        "i/o error",
        "io error",
    ]
    .iter()
    .any(|p| t.contains(p))
}

fn next_draining(queue: &Path) -> Option<PathBuf> {
    let dir = queue.parent().filter(|p| !p.as_os_str().is_empty())?;
    let prefix = format!("{}{DRAINING_INFIX}", queue.file_name()?.to_str()?);
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .map(|e| e.path())
        .collect();
    found.sort();
    found.into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::team_ingest::count_records;
    use std::sync::{Mutex, MutexGuard};

    static ENV_LOCK: Mutex<()> = Mutex::new(());
    fn env() -> MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "wicked-qeq-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A ledger in the shape wicked-core writes (`qe_acceptance/review.rs` record_reply_verdict), paths scrubbed.
    fn ledger(root: &Path) {
        std::fs::create_dir_all(root.join("verdicts")).unwrap();
        std::fs::write(
            root.join("verdicts/v1.json"),
            br#"{"id":"v1","run_id":"r1","verdict":"PASS","recorded_by":"wicked-core"}"#,
        )
        .unwrap();
        std::fs::write(root.join("config.json"), br#"{"version":"1.0"}"#).unwrap();
    }

    fn entry(root: &Path, scope: &str) -> String {
        serde_json::json!({"root": root.to_string_lossy(), "scope": scope, "label": QE_LABEL})
            .to_string()
    }

    fn sqlite(db: PathBuf) -> impl FnMut() -> anyhow::Result<AnyStore> {
        move || crate::open_store(Some(db.to_str().unwrap())).map(AnyStore::sqlite)
    }

    #[test]
    fn a_settled_ledger_is_ingested_once_and_the_queue_is_left_empty() {
        let dir = scratch("a");
        let root = dir.join(".wicked-qe");
        ledger(&root);
        let q = dir.join(INGEST_QUEUE_FILE);
        let dead = dir.join(INGEST_DEAD_FILE);
        // The same ledger queued twice (a redo settles twice): still two records, not four.
        std::fs::write(
            &q,
            format!("{}\n{}\n", entry(&root, "run1"), entry(&root, "run1")),
        )
        .unwrap();
        let db = dir.join("t.db");
        assert_eq!(
            drain_with(&q, &dead, &mut sqlite(db.clone())),
            DrainOutcome::Landed
        );
        let store = crate::open_store(Some(db.to_str().unwrap())).unwrap();
        assert_eq!(count_records(&store).unwrap(), 2);
        assert!(!q.exists() && !dead.exists());
        assert_eq!(
            drain_with(&q, &dead, &mut || unreachable!()),
            DrainOutcome::Empty
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreachable_store_keeps_every_entry_and_a_poison_one_goes_to_dead() {
        let dir = scratch("b");
        let root = dir.join(".wicked-qe");
        ledger(&root);
        let q = dir.join(INGEST_QUEUE_FILE);
        let dead = dir.join(INGEST_DEAD_FILE);
        std::fs::write(&q, format!("{}\n", entry(&root, "run1"))).unwrap();
        let mut down = || -> anyhow::Result<AnyStore> {
            Err(anyhow::anyhow!("postgres://u:Zx9Qv7Lm2Rt@h:5432/d is down"))
        };
        assert_eq!(drain_with(&q, &dead, &mut down), DrainOutcome::Unavailable);
        assert_eq!(
            drain_with(&q, &dead, &mut down),
            DrainOutcome::Unavailable,
            "a second pass resumes the file the first moved aside"
        );
        let left: usize = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(INGEST_QUEUE_FILE)
            })
            .count();
        assert_eq!(left, 1, "exactly one file holds the entry");
        // A DETERMINISTIC per-entry failure (the store holds a different record under this entry's id: a hash mismatch) spends an
        // attempt each pass; after the limit the entry is dead-lettered instead of wedging the queue.
        let db = dir.join("poison.db");
        {
            let mut st = crate::open_store(Some(db.to_str().unwrap())).unwrap();
            ingest_tree(&root, &IngestOptions::new(QE_LABEL, "run1"), &mut st, false).unwrap();
            use wicked_estate_core::{GraphRead, GraphWrite, SymbolQuery};
            let nodes = st
                .find_symbols(&SymbolQuery {
                    kinds: vec![crate::NodeKind::Other(
                        crate::team_ingest::TEAM_RECORD.to_string(),
                    )],
                    ..Default::default()
                })
                .unwrap();
            for mut n in nodes {
                n.metadata
                    .insert("sha256".to_string(), "0".repeat(64).into());
                st.upsert_nodes(&[n]).unwrap();
            }
        }
        let mut rw = || crate::open_store(Some(db.to_str().unwrap())).map(AnyStore::sqlite);
        for _ in 0..MAX_ATTEMPTS {
            let _ = drain_with(&q, &dead, &mut rw);
        }
        let dead_text = std::fs::read_to_string(&dead).unwrap();
        assert!(
            dead_text.contains("did not land") && !dead_text.contains("Zx9Qv7Lm2Rt"),
            "{dead_text}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// R-B (W16): a restart after a crash finds only a moved-aside file; it counts as work, so `resume` wakes the worker.
    #[test]
    fn a_leftover_moved_aside_file_counts_as_work_after_a_restart() {
        let dir = scratch("resume");
        let q = dir.join(INGEST_QUEUE_FILE);
        assert!(!has_work(&q));
        std::fs::write(
            dir.join(format!("{INGEST_QUEUE_FILE}.draining.crashed")),
            "x\n",
        )
        .unwrap();
        assert!(has_work(&q), "a leftover file the crash left is not seen");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// R-B: a disconnect (the store fails the write AND the probe) never spends a poison attempt, however many passes; the entry
    /// lands once the store answers.
    #[test]
    fn an_outage_never_spends_an_attempt_and_the_entry_lands_after() {
        let dir = scratch("outage");
        let root = dir.join(".wicked-qe");
        ledger(&root);
        let q = dir.join(INGEST_QUEUE_FILE);
        let dead = dir.join(INGEST_DEAD_FILE);
        std::fs::write(&q, format!("{}\n", entry(&root, "run1"))).unwrap();
        let db = dir.join("ro.db");
        drop(crate::open_store(Some(db.to_str().unwrap())).unwrap());
        let mut ro = || crate::open_store_ro(Some(db.to_str().unwrap())).map(AnyStore::sqlite);
        for _ in 0..(MAX_ATTEMPTS * 2) {
            assert_eq!(
                drain_with_probe(&q, &dead, &mut ro, &|_| false),
                DrainOutcome::Unavailable
            );
        }
        assert!(!dead.exists(), "an outage dead-lettered a healthy entry");
        let ok = dir.join("ok.db");
        assert_eq!(
            drain_with(&q, &dead, &mut sqlite(ok.clone())),
            DrainOutcome::Landed
        );
        assert_eq!(
            count_records(&crate::open_store(Some(ok.to_str().unwrap())).unwrap()).unwrap(),
            2
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// R-B (W12): a read-only interval (failover, replica promotion) makes WRITES fail while the READ probe succeeds. That is an
    /// outage: sixteen passes spend no attempt, nothing is dead-lettered, and the ledger lands once writes are accepted again.
    /// (A SQLite store opened read-only fails writes with "attempt to write a readonly database" and answers reads: the same shape.)
    #[test]
    fn a_read_only_interval_is_an_outage_not_a_poison_entry() {
        let dir = scratch("rointerval");
        let root = dir.join(".wicked-qe");
        ledger(&root);
        let q = dir.join(INGEST_QUEUE_FILE);
        let dead = dir.join(INGEST_DEAD_FILE);
        std::fs::write(&q, format!("{}\n", entry(&root, "run1"))).unwrap();
        let db = dir.join("ro.db");
        drop(crate::open_store(Some(db.to_str().unwrap())).unwrap());
        let mut ro = || crate::open_store_ro(Some(db.to_str().unwrap())).map(AnyStore::sqlite);
        for _ in 0..(MAX_ATTEMPTS * 2) {
            // The default probe (a read) succeeds on this store.
            assert_eq!(drain_with(&q, &dead, &mut ro), DrainOutcome::Unavailable);
        }
        assert!(
            !dead.exists(),
            "a healthy ledger was dead-lettered during a read-only interval"
        );
        let back = std::fs::read_to_string(&q).unwrap_or_default()
            + &std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().contains(".draining."))
                .map(|e| std::fs::read_to_string(e.path()).unwrap_or_default())
                .collect::<String>();
        for line in back.lines().filter(|l| !l.trim().is_empty()) {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(
                v["attempts"].as_u64().unwrap_or(0),
                0,
                "an attempt was spent: {line}"
            );
        }
        let ok = dir.join("ok.db");
        assert_eq!(
            drain_with(&q, &dead, &mut sqlite(ok.clone())),
            DrainOutcome::Landed
        );
        assert_eq!(
            count_records(&crate::open_store(Some(ok.to_str().unwrap())).unwrap()).unwrap(),
            2
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_outage_classifier_knows_failover_and_serialization_but_not_a_deterministic_refusal() {
        for t in [
            "store write failed: cannot execute INSERT in a read-only transaction",
            "store write failed: error returned from database: 25006",
            "store write failed: pool timed out while waiting for an open connection",
            "terminating connection due to administrator command",
            "could not serialize access due to concurrent update",
            "deadlock detected",
            "the database system is starting up",
        ] {
            assert!(is_outage(t), "{t}");
        }
        for t in [
            "a different record already holds this id (hash mismatch): not ingested",
            "larger than 67108864 bytes: not ingested",
            "store write failed: value too long for type",
        ] {
            assert!(!is_outage(t), "{t}");
        }
    }

    /// R-B: an entry whose root is not a `.wicked-qe` directory is not ours: dead-lettered, never walked.
    #[test]
    fn an_entry_that_is_not_a_qe_ledger_root_is_never_walked() {
        let dir = scratch("notqe");
        let other = dir.join("secrets");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("k.txt"), "not a ledger").unwrap();
        let q = dir.join(INGEST_QUEUE_FILE);
        let dead = dir.join(INGEST_DEAD_FILE);
        std::fs::write(&q, format!("{}\n", entry(&other, "run1"))).unwrap();
        let db = dir.join("t.db");
        assert_eq!(
            drain_with(&q, &dead, &mut sqlite(db.clone())),
            DrainOutcome::Landed
        );
        assert_eq!(
            count_records(&crate::open_store(Some(db.to_str().unwrap())).unwrap()).unwrap(),
            0
        );
        assert!(std::fs::read_to_string(&dead)
            .unwrap()
            .contains("not a .wicked-qe"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_vanished_ledger_and_a_malformed_line_do_not_wedge_the_queue() {
        let dir = scratch("c");
        let q = dir.join(INGEST_QUEUE_FILE);
        let dead = dir.join(INGEST_DEAD_FILE);
        std::fs::write(
            &q,
            format!(
                "{}\nnot json\n",
                entry(&dir.join("gone").join(".wicked-qe"), "run1")
            ),
        )
        .unwrap();
        let db = dir.join("t.db");
        assert_eq!(drain_with(&q, &dead, &mut sqlite(db)), DrainOutcome::Landed);
        assert_eq!(std::fs::read_to_string(&dead).unwrap().lines().count(), 1);
        assert!(!q.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `schedule` only appends: with a team QE store and an outbox it queues one line and returns; without either it
    /// does nothing (a local daemon is unchanged).
    #[test]
    fn schedule_queues_one_line_and_is_inert_without_a_team_store() {
        let _g = env();
        PAUSED.store(true, std::sync::atomic::Ordering::SeqCst);
        let dir = scratch("d");
        let root = dir.join(".wicked-qe");
        ledger(&root);
        let prior = (
            std::env::var_os(crate::emit::DEADLETTER_ENV),
            std::env::var_os(QE_TEAM_DB_ENV),
        );
        unsafe {
            std::env::set_var(crate::emit::DEADLETTER_ENV, dir.join("emit-outbox.ndjson"));
            std::env::remove_var(QE_TEAM_DB_ENV);
        }
        assert!(!schedule(&root, "run1"), "no team QE store: inert");
        assert!(!dir.join(INGEST_QUEUE_FILE).exists());
        unsafe {
            std::env::set_var(
                QE_TEAM_DB_ENV,
                "postgres://u:Zx9Qv7Lm2Rt@127.0.0.1:1/d?schema=q",
            )
        };
        assert!(schedule(&root, "run1"));
        let text = std::fs::read_to_string(dir.join(INGEST_QUEUE_FILE)).unwrap();
        assert_eq!(text.lines().count(), 1);
        assert!(
            !text.contains("Zx9Qv7Lm2Rt"),
            "the credential never enters the queue"
        );
        unsafe {
            match prior.0 {
                Some(v) => std::env::set_var(crate::emit::DEADLETTER_ENV, v),
                None => std::env::remove_var(crate::emit::DEADLETTER_ENV),
            }
            match prior.1 {
                Some(v) => std::env::set_var(QE_TEAM_DB_ENV, v),
                None => std::env::remove_var(QE_TEAM_DB_ENV),
            }
        }
        PAUSED.store(false, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
