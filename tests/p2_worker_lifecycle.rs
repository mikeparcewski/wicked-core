//! P2 worker-lifecycle event integration tests (EVT-003, EVT-004).
//!
//! Verifies that `WorkerSessionReused` fires when a run dispatches multiple units through
//! the same PTY session, and that `WorkerSessionClosed` fires at the correct lifecycle points.
//!
//! Pattern: same Core + subscribe-before-launch structure as `events_foundation.rs`.

#[cfg(unix)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use wicked_core::{
        Core, CoreEvent, GateSpec, PhaseRole, StageKind, StepInput, StepRunner, StepStatus,
        UnitStatus, WorkUnit,
    };

    static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn unique_db() -> String {
        let seq = DB_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("wicked-core-p2wl-{}-{}", std::process::id(), seq));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("estate.db").to_string_lossy().into_owned()
    }

    /// Fake interactive CLI script: reads one line per turn, emits the minimum NDJSON that
    /// `ClaudeStreamJson` parses (assistant delta + result sentinel). Shared across test invocations
    /// via a process-scoped `OnceLock`.
    fn fake_cli_invocation() -> String {
        use std::os::unix::fs::PermissionsExt;
        static PATH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let p = PATH.get_or_init(|| {
            let mut path = std::env::temp_dir();
            path.push(format!("wicked-core-p2wl-fake-cli-{}.sh", std::process::id()));
            let script = "#!/bin/sh\n\
                while IFS= read -r line; do\n\
                  printf '{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"WKRTURN:%s\"}]}}\\n' \"$line\"\n\
                  printf '{\"type\":\"result\",\"result\":\"ok\",\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}\\n' \"$line\"\n\
                done\n";
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path.to_string_lossy().into_owned()
        });
        format!("sh {p}")
    }

    /// One-shot fake CLI: handles a single turn then exits. Used to simulate a CLI crash that
    /// makes the PTY write fail on the next unit (triggering EVT-004 with reason="error").
    fn one_shot_cli_invocation() -> String {
        use std::os::unix::fs::PermissionsExt;
        static PATH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let p = PATH.get_or_init(|| {
            let mut path = std::env::temp_dir();
            path.push(format!(
                "wicked-core-p2wl-oneshot-cli-{}.sh",
                std::process::id()
            ));
            // Read exactly one line, respond, then exit — the PTY slave closes, so the next
            // write to the PTY master returns EIO.
            let script = "#!/bin/sh\n\
                IFS= read -r line\n\
                printf '{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"WKRTURN:%s\"}]}}\\n' \"$line\"\n\
                printf '{\"type\":\"result\",\"result\":\"ok\",\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}\\n' \"$line\"\n";
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path.to_string_lossy().into_owned()
        });
        format!("sh {p}")
    }

    fn make_unit(ord: u32, description: &str, invocation: &str) -> WorkUnit {
        WorkUnit {
            pass_started_ms: None,
            write_set: Vec::new(),
            requires_capture_report: false,
            answer_only: false,
            prompt_only: false,
            rework_on_review_fail: false,
            auto_rework_on_fail: false,
            reviewer_seat: None,
            capture_report: None,
            base_skill_ref: None,
            id: format!("u-test-{ord}"),
            session_id: "sess-p2wl".to_string(),
            parent_run_id: None,
            parent_scope: None,
            ord,
            description: description.to_string(),
            stage: StageKind::Build,
            assigned_cli: Some("sh".to_string()),
            assigned_invocation: Some(invocation.to_string()),
            council_task_ref: None,
            routing: None,
            denial_reason: None,
            denial: None,
            denials_behind: None,
            phase_ref: None,
            conformance_ref: None,
            phase_status: None,
            collection_scope: None,
            skill_ref: None,
            allowed_skills: Vec::new(),
            gate: GateSpec::default(),
            role: PhaseRole::default(),
            owner: Default::default(),
            budget_secs: None,
            pool: None,
            pool_seating: None,
            consent_choice: None,
            repeat_from: None,
            repeat_passes: 0,
            repeat_choice: None,
            carried_deferred: Vec::new(),
            validator: None,
            required_deliverables: Vec::new(),
            executes_code: false,
            tool_cmd: None,
            worker_failed_clis: Vec::new(),
            content_refused_clis: Vec::new(),
            authored_by: Vec::new(),
            review_edits: Vec::new(),
            document_review: None,
            authored_binaries: Vec::new(),
            observed_providers: Vec::new(),
            providers_unobserved: false,
            observation_pending: false,
            observation_reset: false,
            provider_shared_seats: Vec::new(),
            author_probe: None,
            team_run: false,
            team: None,
            member_step: None,
            depends_on: Vec::new(),
            status: UnitStatus::Pending,
            pre_build_scope: false,
            tests_only_scope: false,
            tests_only_run: false,
            scope_warnings: Vec::new(),
            worktree_guarded: false,
            worktree_baseline: None,
            worktree_mutation: None,
            notes_root: None,
            qe_ledger_root: None,
            run_base_commit: None,
            repo_checks_floor: false,
            default_floor: false,
            repo_checks: None,
            last_attempt: None,
            plan_rev: None,
            rework_of: None,
            rework_amendment: None,
            advice_scope: None,
            review_rounds: Vec::new(),
            operator_rulings: Vec::new(),
            requested_rejudge: None,
            carried_items: Vec::new(),
            carried_keys: Vec::new(),
            carried_tree: None,
            floor_auto_retries: 0,
            instructions: None,
            amendments: Vec::new(),
            structured_description: false,
            catalog: None,
            rubric: None,
            gathered_by: Vec::new(),
            exclude_seats: Vec::new(),
            assurance: None,
            qe_acceptance: None,
            qe_reviewer_seats: Vec::new(),
            qe_floor_note: None,
            qe_review_session: None,
            qe_evidence_dir: None,
            qe_review: None,
            qe_redos: Vec::new(),
            rule_steps: Vec::new(),
            rule_check: None,
            rule_skips: Vec::new(),
            changed_code: None,
            rule_carried_skips: Vec::new(),
            rule_councils: 0,
            editor_conformance: None,
            draft_render: None,
            rule_settled: Vec::new(),
            rule_instructions: None,
            rule_deliver_tokens: Vec::new(),
            read_view: None,
            run_context: None,
        }
    }

    fn make_input(run_id: &str, unit_ix: usize, unit: WorkUnit) -> StepInput {
        use wicked_core::EntityMode;
        StepInput {
            base_commit: None,
            run_id: run_id.to_string(),
            unit_ix,
            attempt: 0,
            unit,
            workflow_id: "wf-p2wl".to_string(),
            entity_mode: EntityMode::Shared,
            workdir: Some(std::env::temp_dir()),
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        }
    }

    /// Block until an event matches `pred` or fail the test after 5 s.
    fn wait_for(
        rx: &std::sync::mpsc::Receiver<CoreEvent>,
        label: &str,
        pred: impl Fn(&CoreEvent) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(ev) if pred(&ev) => return,
                Ok(_) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => break,
            }
        }
        panic!("timed out waiting for: {label}");
    }

    /// Drain all buffered events without blocking.
    fn drain_buffered(rx: &std::sync::mpsc::Receiver<CoreEvent>) -> Vec<CoreEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            out.push(ev);
        }
        out
    }

    /// A two-unit run sharing the same `run_id` on a `PersistentStepRunner` MUST emit
    /// `WorkerSessionReused` on the second unit (the session was already open).
    ///
    /// This verifies the EVT-003 invariant: if this event fires zero times for a multi-unit run,
    /// every unit paid cold-start cost (or the session silently failed).
    #[test]
    fn worker_session_reused_fires_on_second_unit() {
        std::env::set_var("WICKED_MEMORY_EMBEDDER", "hash");
        let (core, runner) = Core::spawn_with_pty_sessions(unique_db());
        let events = core.subscribe();

        let inv = fake_cli_invocation();
        let unit1 = make_unit(1, "first unit", &inv);
        let unit2 = make_unit(2, "second unit", &inv);
        let input1 = make_input("run-p2wl-reuse", 0, unit1);
        let input2 = make_input("run-p2wl-reuse", 1, unit2);

        // Turn 1 — opens a new session (emits WorkerSessionStarted).
        let out1 = runner.run_unit(&input1);
        assert_eq!(
            out1.status,
            StepStatus::Ok,
            "turn 1 must succeed; got: {:?}",
            out1.output
        );

        // Drain events after turn 1 — zero WorkerSessionReused expected (session just opened).
        let after_turn1 = drain_buffered(&events);
        let reused_count_turn1 = after_turn1
            .iter()
            .filter(|e| matches!(e, CoreEvent::WorkerSessionReused { .. }))
            .count();
        assert_eq!(
            reused_count_turn1, 0,
            "no WorkerSessionReused on the first unit (session just opened)"
        );

        // Turn 2 — reuses the open session; must emit WorkerSessionReused.
        let out2 = runner.run_unit(&input2);
        assert_eq!(
            out2.status,
            StepStatus::Ok,
            "turn 2 must succeed; got: {:?}",
            out2.output
        );

        // WorkerSessionReused must have been emitted for turn 2.
        let after_turn2 = drain_buffered(&events);
        let reused_events: Vec<_> = after_turn2
            .iter()
            .filter_map(|e| {
                if let CoreEvent::WorkerSessionReused { session, ord, .. } = e {
                    Some((session.clone(), *ord))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            reused_events.len(),
            1,
            "exactly one WorkerSessionReused after the second unit; got events: {:?}",
            after_turn2
        );
        let (session, ord) = &reused_events[0];
        assert_eq!(session, "run-p2wl-reuse", "session id matches the run id");
        assert_eq!(*ord, 2, "ord matches the second unit's ord");

        // Explicit teardown.
        runner.drop_session("run-p2wl-reuse");
        wait_for(&events, "TerminalExited after drop_session", |e| {
            matches!(e, CoreEvent::TerminalExited { .. })
        });
    }

    /// `WorkerSessionClosed` with `reason="run_complete"` fires when `on_run_complete` is called.
    #[test]
    fn worker_session_closed_fires_on_run_complete() {
        std::env::set_var("WICKED_MEMORY_EMBEDDER", "hash");
        let (core, runner) = Core::spawn_with_pty_sessions(unique_db());
        let events = core.subscribe();

        let inv = fake_cli_invocation();
        let unit1 = make_unit(1, "the work", &inv);
        let input1 = make_input("run-p2wl-close", 0, unit1);

        // Run one unit to open the session.
        let out = runner.run_unit(&input1);
        assert_eq!(
            out.status,
            StepStatus::Ok,
            "unit must succeed; got: {:?}",
            out.output
        );

        // Drop buffered events before the teardown.
        let _ = drain_buffered(&events);

        // Trigger normal close.
        runner.on_run_complete("run-p2wl-close");

        // WorkerSessionClosed with reason="run_complete" must arrive.
        wait_for(
            &events,
            "WorkerSessionClosed(reason=run_complete)",
            |e| matches!(e, CoreEvent::WorkerSessionClosed { reason, .. } if reason == "run_complete"),
        );

        // Also verify the terminal eventually exits.
        wait_for(&events, "TerminalExited after run_complete", |e| {
            matches!(e, CoreEvent::TerminalExited { .. })
        });
    }

    /// `WorkerSessionClosed` with `reason="error"` fires when the PTY write fails.
    ///
    /// A one-shot CLI exits after the first turn. When the second unit tries to write to the
    /// PTY, the slave side is already closed, so the write returns `EIO`. The runner emits
    /// EVT-004 with `reason="error"` before dropping the stale session entry.
    #[test]
    fn worker_session_closed_fires_on_write_error() {
        std::env::set_var("WICKED_MEMORY_EMBEDDER", "hash");
        let (core, runner) = Core::spawn_with_pty_sessions(unique_db());
        let events = core.subscribe();

        let inv = one_shot_cli_invocation();
        let unit1 = make_unit(1, "first unit (succeeds)", &inv);
        let unit2 = make_unit(2, "second unit (write fails)", &inv);
        let input1 = make_input("run-p2wl-wrerr", 0, unit1);
        let input2 = make_input("run-p2wl-wrerr", 1, unit2);

        // Turn 1 — opens the session; CLI exits after responding.
        let out1 = runner.run_unit(&input1);
        assert_eq!(
            out1.status,
            StepStatus::Ok,
            "turn 1 must succeed; got: {:?}",
            out1.output
        );

        // Wait for the TerminalExited event: this tells us the one-shot CLI's PTY process has
        // fully exited and the slave side is closed, so the next write will deterministically
        // fail with EIO rather than relying on a fixed sleep.
        wait_for(&events, "TerminalExited after one-shot CLI", |e| {
            matches!(e, CoreEvent::TerminalExited { .. })
        });

        // Clear any remaining buffered events from turn 1.
        let _ = drain_buffered(&events);

        // Turn 2 — PTY write fails because the CLI has exited.
        let out2 = runner.run_unit(&input2);
        assert_ne!(
            out2.status,
            StepStatus::Ok,
            "turn 2 must fail (write error); got status {:?} output: {:?}",
            out2.status,
            out2.output
        );

        // EVT-004 with reason="error" must arrive.
        wait_for(
            &events,
            "WorkerSessionClosed(reason=error)",
            |e| matches!(e, CoreEvent::WorkerSessionClosed { reason, .. } if reason == "error"),
        );
    }

    // ── StepRunner adapter for the PersistentStepRunner (needed to satisfy the StepRunner bound) ──
    // PersistentStepRunner implements StepRunner directly, but we're calling it manually above.
    // This is fine — the tests call runner.run_unit() directly via the Arc<PersistentStepRunner>.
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
