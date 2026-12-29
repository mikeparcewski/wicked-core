//! A silent seat is out for this run, and only a person brings it back.
//!
//! The launcher's watchdog is the one that sees silence (no real output past its limit). It used to
//! move the unit with the same reassign a person uses, so the engine never knew why: the seat stayed
//! on the roster and the next step went to it again. [`crate::Core::reassign_silent_unit`] says what
//! happened. The move itself is the reassign's own, and the next seat is the failover's own choice
//! ([`super::reseat_off_benched_seat`]). With no seat left the run pauses at the one place it
//! already pauses for that: [`super::park_unseatable_unit`].
//!
//! The bench is an ordinary [`BenchedSeat`] with its own `source`. It never lifts by itself, and
//! [`give_back`] lifts nothing else: a seat that is also signed out, out of quota or excluded by the
//! launch stays out for that reason.

use crate::domain::{AgentSession, BenchedSeat, SessionStatus, WorkUnit};

/// The `source` of a silence bench.
pub(crate) const SOURCE: &str = "silence";

/// What the watchdog saw: which worker was silent, and for how long. The engine acts only while
/// exactly this worker is still the one it is waiting for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SilentWorker {
    /// The seat the unit ran on.
    pub seat: String,
    /// The run's attempt at that moment (`session.attempt`): a retry on the same seat is another worker.
    pub attempt: u32,
    /// How long it gave no output, in milliseconds.
    pub silent_ms: u64,
}

/// The bench of a silent seat. Stand-ins count as the seat they stand on (`bench_seat`).
pub(super) fn bench_of(w: &SilentWorker) -> BenchedSeat {
    BenchedSeat {
        cli: w.seat.clone(),
        reason: format!("silent (no output for {} min)", w.silent_ms / 60_000),
        source: SOURCE.to_string(),
        governed_only: false,
        benched_until: None,
        strikes: 0,
        replaced: None,
    }
}

/// Why the call is refused, or `None`: judged before anything is cancelled or stored. A late call
/// about a worker that has answered, was moved or was retried must never take out the new one.
pub(super) fn refusal(
    session: &AgentSession,
    cursor: Option<&WorkUnit>,
    ord: u32,
    w: &SilentWorker,
    worker_out: bool,
    question_open: bool,
) -> Option<String> {
    let no = |why: String| Some(format!("run {}: {why}; nothing was changed", session.id));
    if session.status != SessionStatus::Executing {
        return no(format!(
            "it is not executing (status: {:?})",
            session.status
        ));
    }
    let Some(unit) = cursor.filter(|u| u.ord == ord) else {
        return no(format!("unit {ord} is no longer the current one"));
    };
    if unit.tool_cmd.is_some() {
        return no(format!("unit {ord} runs a command, not a seat"));
    }
    if unit.assigned_cli.as_deref() != Some(w.seat.as_str()) || session.attempt != w.attempt {
        return no(format!(
            "unit {ord} is now on '{}', attempt {}, not on '{}', attempt {}",
            unit.assigned_cli.as_deref().unwrap_or("no seat"),
            session.attempt,
            w.seat,
            w.attempt
        ));
    }
    if question_open {
        return no(format!("'{}' waits for a person's answer", w.seat));
    }
    if !worker_out {
        return no(format!("'{}' has already answered", w.seat));
    }
    None
}

/// A person brings `cli` back. Lifts its silence bench and nothing else. `Ok(None)`: it is in again;
/// `Ok(Some(why))`: the silence is lifted, but it stays out for `why`.
/// `Err`: it was not out for silence.
pub(super) fn give_back(
    session: &mut AgentSession,
    cli: &str,
) -> anyhow::Result<(BenchedSeat, Option<String>)> {
    let Some(ix) = session.benched_seats.iter().position(|b| b.cli == cli) else {
        anyhow::bail!("'{cli}' is not out of run {}", session.id);
    };
    let held = |b: &BenchedSeat| format!("{} — {}", b.reason, b.source);
    let Some(gone) = take_silence(&mut session.benched_seats[ix]) else {
        let b = &session.benched_seats[ix];
        anyhow::bail!(
            "'{cli}' is out of run {} for another reason ({}), which this does not clear",
            session.id,
            held(b)
        );
    };
    let left = match gone {
        Taken::Only(silence) => {
            session.benched_seats.remove(ix);
            (silence, None)
        }
        Taken::Beside(silence) => {
            let why = held(&session.benched_seats[ix]);
            (silence, Some(why))
        }
    };
    Ok(left)
}

enum Taken {
    /// The silence was the seat's only bench.
    Only(BenchedSeat),
    /// Another bench stays in the slot.
    Beside(BenchedSeat),
}

/// Take the silence bench out of a seat's slot, keeping every other bench in it.
fn take_silence(slot: &mut BenchedSeat) -> Option<Taken> {
    if slot.source == SOURCE {
        return Some(match slot.replaced.take() {
            Some(under) => Taken::Beside(std::mem::replace(slot, *under)),
            None => Taken::Only(slot.clone()),
        });
    }
    match take_silence(slot.replaced.as_mut()?)? {
        Taken::Only(silence) => {
            slot.replaced = None;
            Some(Taken::Beside(silence))
        }
        beside => Some(beside),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::bench_seat;

    fn bench(reason: &str, source: &str, governed_only: bool) -> BenchedSeat {
        BenchedSeat {
            reason: reason.into(),
            source: source.into(),
            governed_only,
            ..bench_of(&worker())
        }
    }
    fn worker() -> SilentWorker {
        SilentWorker {
            seat: "codex".into(),
            attempt: 2,
            silent_ms: 600_000,
        }
    }
    fn session(benched: Vec<BenchedSeat>) -> AgentSession {
        let mut s = live("bench").1.session;
        s.benched_seats = benched;
        s
    }

    /// A seat that says nothing until the test lets it.
    struct Held(std::sync::Arc<std::sync::atomic::AtomicBool>);
    impl crate::StepRunner for Held {
        fn run_unit(&self, i: &crate::StepInput) -> crate::StepOutput {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while !self.0.load(std::sync::atomic::Ordering::SeqCst)
                && i.attempt == 0
                && std::time::Instant::now() < end
            {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            crate::StepOutput {
                run_id: i.run_id.clone(),
                unit_ix: i.unit_ix,
                attempt: i.attempt,
                output: "done".into(),
                status: crate::StepStatus::Ok,
                usage: None,
                files: vec![],
                tools: Vec::new(),
                governed: false,
            }
        }
    }
    struct Lives(crate::Core, std::sync::Arc<std::sync::atomic::AtomicBool>);
    impl Drop for Lives {
        fn drop(&mut self) {
            self.1.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// A real run whose first step is out on a silent seat, and what the engine says about it.
    fn live(tag: &str) -> (Lives, crate::SessionView) {
        let roster = crate::registry_roster();
        let seat = |k: &str| roster.iter().find(|c| c.key == k).cloned().unwrap();
        let run = format!("silent-{tag}");
        let go = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let core = crate::Core::spawn_with_engine(
            ":memory:".to_string(),
            std::sync::Arc::new(wicked_council::dispatch::RealDispatcher::default()),
            std::sync::Arc::new(Held(std::sync::Arc::clone(&go))),
        );
        core.launch_run(crate::LaunchSpec {
            scope: None,
            base_ref: None,
            project_id: None,
            problem: "Do the step.".into(),
            clis: vec![seat("codex"), seat("claude")],
            entity_mode: crate::EntityMode::Shared,
            session_id: run.clone(),
            human_confirm: crate::HumanConfirm::Before(99),
            auto_deliver: false,
            repo_ref: None,
            workflow: None,
            extra_write_roots: Vec::new(),
            extra_read_roots: Vec::new(),
            optional_read_roots: Vec::new(),
            project_graph: None,
            plan: None,
            deliver_step: None,
            exclude_seats: Vec::new(),
            evidence_root: None,
            primary: None,
            reduced_assurance: false,
            helper_gate_seats: Vec::new(),
            rigor_profile: None,
            stand_in: Default::default(),
            power: false,
            voice: None,
            deliverables: Vec::new(),
            qe_acceptance: Default::default(),
        })
        .unwrap();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let v = core.session_detail(&run).unwrap().unwrap();
            if v.session.status == SessionStatus::Executing
                && v.units.first().is_some_and(|u| u.assigned_cli.is_some())
            {
                return (Lives(core, go), v);
            }
            assert!(std::time::Instant::now() < end, "never started: {v:?}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// The agent that asked a person something is not silent: it waits. Shown or queued, its own
    /// question keeps its seat; once answered, the call works again.
    #[test]
    fn a_step_that_waits_for_a_persons_answer_is_refused() {
        let (l, v) = live("asks");
        let (core, run, unit) = (&l.0, v.session.id.clone(), &v.units[0]);
        let seat = unit.assigned_cli.clone().unwrap();
        let token = crate::mcp_gate::McpToken::mint();
        let _bound = token.bind(crate::mcp_gate::McpUnit {
            run_id: run.clone(),
            attempt: 0,
            ord: unit.ord,
            scope: "scope".into(),
            phase: "unit-1".into(),
            phase_id: "build".into(),
            catalog: String::new(),
            role: crate::workflow::PhaseRole::Creator,
            posture: crate::write_posture::WritePosture::Full,
            seat: seat.clone(),
            mode: crate::mcp_gate::McpMode::Ask,
            decisions_path: "/unused".into(),
            db_path: String::new(),
            estate: Default::default(),
            apps: None,
            recall_only: false,
        });
        let ask = || {
            let request = crate::AskRequest {
                question: "Which one?".into(),
                choices: Some(vec!["A".into(), "B".into()]),
                recommended: None,
                multi: None,
            };
            core.open_ask(token.value(), request)
                .unwrap()
                .elicitation_id
        };
        let saw = || SilentWorker {
            seat: seat.clone(),
            attempt: 0,
            silent_ms: 600_000,
        };
        for id in [ask(), ask()] {
            let e = core
                .reassign_silent_unit(&run, unit.ord, saw())
                .unwrap_err();
            assert!(e.to_string().contains("waits for a person's answer"), "{e}");
            let now = core.session_detail(&run).unwrap().unwrap().session;
            assert!(now.benched_seats.is_empty() && now.attempt == 0);
            core.resolve_elicitation(&run, &id, "accept".into(), Some(serde_json::json!("A")))
                .unwrap();
        }
        core.reassign_silent_unit(&run, unit.ord, saw()).unwrap();
        let now = core.session_detail(&run).unwrap().unwrap().session;
        assert_eq!(now.benched_seats, [bench_of(&saw())]);
    }
    fn why(b: &BenchedSeat) -> String {
        format!("{} — {}", b.reason, b.source)
    }

    /// Every other hold survives the person's return, whichever came first, and lifts only its own way.
    #[test]
    fn bringing_back_clears_the_silence_and_no_other_hold() {
        let run = session(vec![]);
        for other in [
            bench("not_logged_in", "worker", false),
            bench("quota_exhausted (no success in the run)", "judge", false),
            bench("signed out", "launcher", false),
            bench("excluded builder", "exclusion", false),
            bench("host floor", "host_floor", true),
        ] {
            for silence_first in [true, false] {
                let mut list = Vec::new();
                let silence = bench_of(&worker());
                let (a, b) = if silence_first {
                    (silence.clone(), other.clone())
                } else {
                    (other.clone(), silence.clone())
                };
                assert!(bench_seat(&mut list, a));
                assert!(bench_seat(&mut list, b), "{} is kept too", why(&other));
                assert!(!bench_seat(&mut list, silence), "the same silence twice");
                assert_eq!(list.len(), 1, "one slot for a seat");
                assert!(
                    !list[0].governed_only,
                    "out for every step, whichever came first"
                );
                let mut s = run.clone();
                s.benched_seats = list;
                let (gone, left) = give_back(&mut s, "codex").unwrap();
                assert_eq!(gone.source, SOURCE);
                assert_eq!(left, Some(why(&other)), "silence first: {silence_first}");
                assert_eq!(s.benched_seats.len(), 1);
                assert_eq!(why(&s.benched_seats[0]), why(&other));
                assert_eq!(s.benched_seats[0].governed_only, other.governed_only);
                assert!(s.benched_seats[0].replaced.is_none());
                let e = give_back(&mut s, "codex").unwrap_err().to_string();
                assert!(
                    e.contains(&why(&other)) && e.contains("does not clear"),
                    "{e}"
                );
            }
        }
    }

    /// A stale copy of the list, merged with the stored one, loses neither bench.
    #[test]
    fn merging_two_copies_of_the_list_keeps_both_benches() {
        let quota = bench("quota_exhausted (no success in the run)", "worker", false);
        let mut stored = vec![bench_of(&worker())];
        assert!(bench_seat(&mut stored, quota.clone()));
        let mut copy = vec![bench_of(&worker())];
        assert!(bench_seat(&mut copy, stored[0].clone()));
        assert_eq!(copy, stored);
        assert!(!bench_seat(&mut copy, stored[0].clone()));
        assert!(!bench_seat(&mut stored, bench_of(&worker())));
        assert_eq!(copy, stored);
    }

    /// A quota bench that lifts by its own re-probe uncovers the silence: a machine is no person.
    #[test]
    fn a_reprobe_never_brings_a_silent_seat_back() {
        let mut list = vec![bench_of(&worker())];
        assert!(bench_seat(
            &mut list,
            bench("quota_exhausted", "worker", false)
        ));
        let due = crate::seat_bench::BenchReprobe {
            seat: "codex".into(),
            prior_strikes: list[0].strikes,
            prior_benched_until: list[0].benched_until,
            returned: true,
            reason: None,
            strikes: 0,
            benched_until: None,
            ..Default::default()
        };
        assert_eq!(
            crate::seat_bench::apply_reprobes(&mut list, &[due]).len(),
            1
        );
        assert_eq!(list, [bench_of(&worker())]);
        assert!(!crate::seat_bench::lifts(&list[0].reason));
    }

    #[test]
    fn a_waiting_a_finished_and_a_tool_step_are_refused() {
        let (_live, v) = live("refused");
        let (mut s, mut u) = (v.session, v.units[0].clone());
        s.attempt = 2;
        u.ord = 3;
        u.assigned_cli = Some("codex".into());
        let ask = |s: &AgentSession, u: &WorkUnit, out, open| {
            refusal(s, Some(u), 3, &worker(), out, open)
        };
        assert_eq!(ask(&s, &u, true, false), None);
        assert!(ask(&s, &u, true, true)
            .unwrap()
            .contains("a person's answer"));
        assert!(ask(&s, &u, false, false)
            .unwrap()
            .contains("already answered"));
        assert!(refusal(&s, None, 3, &worker(), true, false).is_some());
        for status in [
            SessionStatus::AwaitingHuman,
            SessionStatus::Distributing,
            SessionStatus::Completed,
            SessionStatus::Failed,
            SessionStatus::Cancelled,
        ] {
            s.status = status;
            assert!(ask(&s, &u, true, false).unwrap().contains("not executing"));
        }
        s.status = SessionStatus::Executing;
        u.tool_cmd = Some(vec!["true".into()]);
        assert!(ask(&s, &u, true, false).unwrap().contains("runs a command"));
    }
}
