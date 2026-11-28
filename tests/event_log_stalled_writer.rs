//! (core#2051) A read behind a stalled log writer is an ERROR, never a prefix that looks complete.
//!
//! The run log is written by one process-global writer thread, and every read first waits for it to
//! drain (a barrier with a bound). Before core#2051 a barrier that was not reached was ignored: the
//! read returned whatever the file held, so a reader could get a silent prefix of the history.
//!
//! This stalls the REAL writer: a FIFO at one run's log path blocks the writer thread in `open`
//! until something opens the read end. A read of ANOTHER run then has to report the stall through
//! the production barrier and `Core::run_events`. Its own test binary (one test), because stalling
//! the process-global writer would time out every other test's reads in a shared binary.
#![cfg(unix)]

use std::ffi::CString;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

use wicked_core::{event_log, Core, CoreEvent};

fn done(run: &str, ord: u32) -> CoreEvent {
    CoreEvent::UnitDone {
        session: run.to_string(),
        ord,
    }
}

#[test]
fn a_read_behind_a_stalled_writer_is_an_error_not_a_prefix() {
    let dir = std::env::temp_dir().join(format!("wicked-core-2051-stall-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = dir.join("store.db");
    let store = store.to_str().unwrap();
    let core = Core::spawn(store);
    let root = event_log::log_root(store);

    // The run that is read: one record that landed.
    event_log::append(&root, &done("victim", 0));
    // The run that stalls the writer. Its first record lands while its log is a plain file, so this
    // process's first-touch seed read (on the calling thread) never meets the FIFO.
    event_log::append(&root, &done("stall", 0));
    assert!(event_log::flush(), "a live writer answers its barrier");
    assert_eq!(
        core.run_events("victim").expect("a readable log").len(),
        1,
        "before the stall the read resolves"
    );

    let fifo = event_log::run_log_path(&root, "stall");
    std::fs::remove_file(&fifo).unwrap();
    let c_path = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: a valid NUL-terminated path; mkfifo reads it and keeps no pointer.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0, "mkfifo");

    // Turn the writer's handle cache over (its cap is 64 paths), so its next record for `stall`
    // opens the path again instead of writing to the cached handle of the removed file.
    for i in 0..64 {
        event_log::append(&root, &done(&format!("filler-{i}"), 0));
    }
    // The writer now blocks opening the FIFO for writing: nothing has its read end open.
    event_log::append(&root, &done("stall", 1));

    let started = Instant::now();
    let err = core
        .run_events("victim")
        .expect_err("a read behind a stalled writer must not resolve as a complete history");
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut, "{err}");
    assert!(
        started.elapsed() >= Duration::from_secs(4),
        "the read waited for the bound before giving up: {:?}",
        started.elapsed()
    );

    // Release the writer: open the read end WITHOUT blocking (so this test cannot hang if the writer
    // were stuck anywhere else), which lets the writer's open complete; then wait, bounded, for the
    // record it was holding.
    let mut pipe = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&fifo)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut got_bytes = Vec::new();
    while !got_bytes.contains(&b'\n') {
        assert!(
            Instant::now() < deadline,
            "the writer never reached the FIFO"
        );
        let mut buf = [0u8; 4096];
        match pipe.read(&mut buf) {
            Ok(n) if n > 0 => got_bytes.extend_from_slice(&buf[..n]),
            // 0: the writer has not opened its end yet. WouldBlock: open, nothing written yet.
            Ok(_) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20))
            }
            Err(e) => panic!("reading the FIFO: {e}"),
        }
    }
    let line = String::from_utf8_lossy(&got_bytes);
    assert!(line.contains("\"ord\":1"), "the stalled record: {line}");
    drop(pipe);

    // The writer drained, so the same read resolves again, with the victim's one record.
    let got = core.run_events("victim").expect("the writer drained");
    assert_eq!(got.len(), 1, "{got:#?}");
    assert_eq!(got[0]["type"], "unitDone");

    drop(core);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Keep every emission this binary triggers inside the per-process test outbox (core#311, core#749).
/// SAFETY (`ctor(unsafe)`): runs before `main` on one thread and only sets one process env var
/// via the std API — no allocator setup, no threads, no panics across the FFI boundary.
#[ctor::ctor(unsafe)]
fn arm_hermetic_emit_spool() {
    wicked_apps_core::emit::hermetic_test_spool();
}
