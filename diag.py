# Test only: report what the run did when the plan_approval gate does not open.
p = "src/actor/team_gate_tests.rs"
s = open(p, encoding="utf-8").read()
a = '''    wait_for("the plan_approval gate", || {
        open_gate_kinds(&e.db, "r10c") == plan_gate_kind()
    });
'''
assert s.count(a) == 1
b = '''    let deadline = Instant::now() + Duration::from_secs(60);
    while open_gate_kinds(&e.db, "r10c") != plan_gate_kind() {
        if Instant::now() >= deadline {
            panic!(
                "DIAG gates={:?} status={:?} runs={} units={:?} bus={:?} events={:?}",
                open_gate_kinds(&e.db, "r10c"),
                status(&e, "r10c"),
                runs(&e),
                unit_ids(&e, "r10c"),
                rig.types("r10c"),
                drain_events(&e)
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
'''
open(p, "w", encoding="utf-8", newline="\n").write(s.replace(a, b))
