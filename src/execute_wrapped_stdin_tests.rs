//! (DES-j6-build C0a) A prompt handed on stdin: the argv form ([`stdin_prompt_argv`]); a 150 KB
//! prompt to a tool-less claude and a read-only (evaluator) codex through the real wrapped runner
//! on the host floor; a feed the seat does not read whole; and the same prompt through a seat
//! pod's `kubectl exec -i` client on the container floor.

use super::*;
use wicked_apps_core::spawn::SeatCli;

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

/// A prompt of `size` bytes or a little more, with newlines, quotes, a leading dash, shell
/// metacharacters, non-ASCII and leading and trailing whitespace, so a byte that is re-quoted,
/// split, trimmed or dropped shows.
#[cfg(unix)]
fn prompt_of(size: usize) -> String {
    let mut p = String::from("  -not an option\n\"quoted\" 'single' $HOME `tick` \\ back\n");
    while p.len() < size {
        p.push_str("IF PAY-HOURS > 40 MOVE 'Y' TO WS-OVERTIME. é\n");
    }
    p.push_str("\n\n");
    p
}

/// J6 v3's largest writer calls are about 150 KB.
#[cfg(unix)]
fn big_prompt() -> String {
    prompt_of(150 * 1024)
}

#[test]
fn a_stdin_prompt_leaves_no_prompt_argument_for_claude_and_a_dash_for_codex() {
    let conv = |template: &str, seat| {
        let mut argv = build_argv(template, STDIN_PROMPT_SLOT, &[]);
        stdin_prompt_argv(&mut argv, seat).map(|p| (argv, p))
    };
    assert_eq!(
        conv("claude -p {PROMPT}", SeatCli::Claude),
        Ok((s(&["claude", "-p"]), None))
    );
    // An option guard left last goes with the prompt (a variadic flag before it eats nothing).
    assert_eq!(
        conv("claude --add-dir /x {PROMPT}", SeatCli::Claude),
        Ok((s(&["claude", "--add-dir", "/x"]), None))
    );
    // A template with no placeholder (an `InputMode::Stdin` seat) gets no prompt argument either.
    assert_eq!(
        conv("claude -p --model m", SeatCli::Claude),
        Ok((s(&["claude", "-p", "--model", "m"]), None))
    );
    let dash = Some("-".to_string());
    assert_eq!(
        conv("codex exec --skip-git-repo-check {PROMPT}", SeatCli::Codex),
        Ok((
            s(&["codex", "exec", "--skip-git-repo-check", "-"]),
            dash.clone()
        ))
    );
    // Past an option guard, `-` is still the positional prompt (stdin).
    assert_eq!(
        conv("codex exec {PROMPT}", SeatCli::Codex),
        Ok((s(&["codex", "exec", "--", "-"]), dash.clone()))
    );
    // A codex template that already reads stdin keeps its one `-`.
    assert_eq!(
        conv("codex exec -", SeatCli::Codex),
        Ok((s(&["codex", "exec", "-"]), dash))
    );
    // ... and so does one that states its `-` after the placeholder (never two positionals).
    let (argv, _) = conv("codex exec {PROMPT} -", SeatCli::Codex).unwrap();
    assert_eq!(argv.iter().filter(|a| *a == "-").count(), 1, "{argv:?}");
    assert_eq!(argv.last().map(String::as_str), Some("-"), "{argv:?}");
    // Refused: a prompt joined to other text, a prompt placed twice, and every other seat.
    let refused = |template: &str, seat| conv(template, seat).unwrap_err();
    assert!(refused("claude --prompt={PROMPT}", SeatCli::Claude).contains("own argument"));
    assert!(refused("claude -p {PROMPT} {PROMPT}", SeatCli::Claude).contains("2 times"));
    assert!(refused("codex exec {PROMPT} {PROMPT}", SeatCli::Codex).contains("2 times"));
    // (core#2058) pi, like claude: no message argument, so `pi -p` reads its message from stdin.
    assert_eq!(
        conv("pi -p {PROMPT}", SeatCli::Pi),
        Ok((s(&["pi", "-p"]), None))
    );
    for (template, seat) in [
        ("agy -p {PROMPT}", SeatCli::Agy),
        ("mycli --ask {PROMPT}", SeatCli::Other),
    ] {
        assert!(
            refused(template, seat).contains("only claude, codex, pi, copilot and opencode"),
            "{template}"
        );
    }
}

/// The argv [`stdin_prompt_argv`] leaves for `template`, built as the wrapped runner builds it.
fn on_stdin(template: &str, seat: SeatCli) -> Result<(Vec<String>, Option<String>), String> {
    let mut argv = build_argv(template, STDIN_PROMPT_SLOT, &[]);
    stdin_prompt_argv(&mut argv, seat).map(|p| (argv, p))
}

/// (core#2058, fold C) copilot reads a piped stdin as its prompt only with no `-p`: the prompt
/// and the bare `-p`/`--prompt` that takes it as its value both go, and every other flag stays. A
/// template whose prompt is not that flag's value is refused, never launched with a dangling flag.
#[test]
fn a_stdin_prompt_drops_copilots_prompt_flag_with_the_prompt() {
    assert_eq!(
        on_stdin("copilot -p \"{PROMPT}\"", SeatCli::Copilot),
        Ok((s(&["copilot"]), None))
    );
    assert_eq!(
        on_stdin(
            "copilot --model m --prompt {PROMPT} --no-color",
            SeatCli::Copilot
        ),
        Ok((s(&["copilot", "--model", "m", "--no-color"]), None))
    );
    for template in [
        "copilot {PROMPT}",
        "copilot --model m -- {PROMPT}",
        "copilot --prompt={PROMPT}",
    ] {
        assert!(on_stdin(template, SeatCli::Copilot).is_err(), "{template}");
    }
    assert!(on_stdin("copilot {PROMPT}", SeatCli::Copilot)
        .unwrap_err()
        .contains("bare `-p` or `--prompt`"));
}

/// (core#2058, fold C) opencode, like claude: `opencode run` with no message words makes its piped
/// stdin the message, so the prompt and the option guard `build_argv` put before it go.
#[test]
fn a_stdin_prompt_leaves_opencode_run_with_no_message_argument() {
    assert_eq!(
        on_stdin("opencode run \"{PROMPT}\"", SeatCli::Opencode),
        Ok((s(&["opencode", "run"]), None))
    );
    assert_eq!(
        on_stdin("opencode run --model m {PROMPT}", SeatCli::Opencode),
        Ok((s(&["opencode", "run", "--model", "m"]), None))
    );
    assert!(
        on_stdin("opencode run {PROMPT} {PROMPT}", SeatCli::Opencode)
            .unwrap_err()
            .contains("2 times")
    );
}

/// The stand-in recognizes the synthetic task from `prompt_of` even in a short argument.
/// `--disallowedTools` can itself exceed 4 KB with a long scratch path. Keep its exact
/// bytes in the argv comparison instead of mistaking it for the prompt.
/// Write the prompt to `<dir>/<cli>.argv-prompt` and piped stdin to `<dir>/<cli>.stdin`, then print
/// its argv as `ARGV [a][b]…` and `STDIN pipe|none`.
#[cfg(unix)]
fn stand_in(dir: &Path, cli: &str) -> String {
    format!(
        r#"#!/bin/sh
d='{d}'
out=""
for a in "$@"; do
  case "$a" in
    *"WS-OVERTIME."*) printf '%s' "$a" > "$d/{cli}.argv-prompt"; a="<task>";;
  esac
  out="$out[$a]"
done
if [ -p /dev/stdin ]; then cat > "$d/{cli}.stdin"; i=pipe; else i=none; fi
printf 'ARGV %s\nSTDIN %s\n' "$out" "$i"
"#,
        d = dir.display()
    )
}

#[cfg(unix)]
fn line<'a>(out: &'a str, tag: &str) -> &'a str {
    out.lines()
        .find_map(|l| l.strip_prefix(tag))
        .unwrap_or_else(|| panic!("no {tag} line in {out}"))
}

/// `b` with every run of 13 or more ASCII digits as `#`: a read-only codex's check scratch is
/// named with a nanosecond clock, the only part of a launch that differs between two launches of
/// the same unit. Nothing else is normalized.
#[cfg(unix)]
fn unclocked(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let run = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
        if run >= 13 {
            out.push(b'#');
            i += run;
        } else if run > 0 {
            out.extend_from_slice(&b[i..i + run]);
            i += run;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

/// Host floor, through the real wrapped runner with stand-in `claude` and `codex` binaries, tool
/// free as a model call runs (claude answer-only, codex a read-only evaluator):
/// - the same unit with an 8 KB prompt, launched with it on argv and then on stdin: the seat
///   reads on stdin exactly the bytes argv carried, and its argv is the argv launch's with only
///   the prompt gone (claude, keeping `--tools ""`) or `-` in its place (codex, keeping its
///   sandbox);
/// - a 150 KB prompt (over Linux's 128 KiB argument limit) on stdin: the seat reads exactly the
///   launch's prompt, the 8 KB launch's bytes with the 150 KB task in place of the 8 KB one.
#[cfg(unix)]
#[test]
fn a_150_kb_prompt_reaches_a_tool_less_claude_and_a_read_only_codex_on_stdin_byte_exact() {
    struct Var(&'static str, Option<std::ffi::OsString>);
    impl Drop for Var {
        fn drop(&mut self) {
            match &self.1 {
                Some(v) => std::env::set_var(self.0, v),
                None => std::env::remove_var(self.0),
            }
        }
    }
    let set = |k: &'static str, v: Option<&std::ffi::OsStr>| {
        let prev = std::env::var_os(k);
        match v {
            Some(v) => std::env::set_var(k, v),
            None => std::env::remove_var(k),
        }
        Var(k, prev)
    };
    let _env = crate::test_env::ENV_LOCK
        .write()
        .unwrap_or_else(|p| p.into_inner());
    let dir = std::env::temp_dir().join(format!(
        "wicked-stdin-prompt-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(dir.join("config")).unwrap();
    let dir = dir.canonicalize().unwrap();
    let _snapshot = set(crate::skills_snapshot::SKILLS_SNAPSHOT_ENV, None);
    let _floor = set(
        crate::container_floor::SEAT_FLOOR_ENV,
        Some(std::ffi::OsStr::new("host")),
    );
    // No live plugin cache: the skills fallback reads an empty config home.
    let _config = set(
        crate::acp_runner::CLAUDE_CONFIG_DIR_ENV,
        Some(dir.join("config").as_os_str()),
    );
    // One launch: (its printed answer, the prompt argument, its stdin), both read back and
    // removed.
    let run = |cli: &str, task: &str, on_stdin: bool| {
        let bin = dir.join(cli);
        if !bin.exists() {
            crate::test_env::install_stub(&bin, &stand_in(&dir, cli));
        }
        let mut unit = WorkUnit::pending(COUNCIL_BALLOT_UNIT, "council", 1, task);
        unit.assigned_cli = Some(cli.to_string());
        let flags = if cli == "claude" {
            "-p"
        } else {
            "exec --skip-git-repo-check"
        };
        unit.assigned_invocation = Some(format!("{} {flags} {{PROMPT}}", bin.display()));
        if cli == "claude" {
            unit.answer_only = true;
        } else {
            unit.role = crate::workflow::PhaseRole::Evaluator;
            unit.worktree_guarded = true;
        }
        let input = StepInput {
            base_commit: None,
            // One run id for every launch, so their sandbox paths match.
            run_id: format!("stdin-{cli}-{}", std::process::id()),
            unit_ix: 0,
            attempt: 0,
            unit,
            workflow_id: "wf-council".to_string(),
            entity_mode: crate::scope::EntityMode::Isolated,
            workdir: None,
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        let (tx, _rx) = std::sync::mpsc::channel();
        let runner = WrappedCliStepRunner::with_tx(tx);
        let out = if on_stdin {
            with_prompt_on_stdin(true, || runner.run_unit(&input))
        } else {
            runner.run_unit(&input)
        };
        let _ = std::fs::remove_dir_all(sandbox_for(&input));
        assert_eq!(
            out.status,
            StepStatus::Ok,
            "{cli} {on_stdin}: {}",
            out.output
        );
        let take = |ext: &str| {
            let p = dir.join(format!("{cli}.{ext}"));
            let b = std::fs::read(&p).ok();
            let _ = std::fs::remove_file(&p);
            b
        };
        (out.output, take("argv-prompt"), take("stdin"))
    };
    let small = prompt_of(8 * 1024);
    let big = big_prompt();
    for cli in ["claude", "codex"] {
        let (out_a, argv_prompt, none) = run(cli, &small, false);
        let (out_b, no_arg, fed) = run(cli, &small, true);
        let argv_prompt = argv_prompt.unwrap_or_else(|| panic!("{cli}: no prompt argument"));
        assert!(none.is_none(), "{cli}: an argv launch was fed stdin");
        assert_eq!(line(&out_a, "STDIN "), "none", "{cli}");
        assert!(
            no_arg.is_none(),
            "{cli}: a stdin launch kept the task in an argument"
        );
        assert_eq!(line(&out_b, "STDIN "), "pipe", "{cli}");
        let fed = fed.unwrap_or_else(|| panic!("{cli}: nothing on stdin"));
        assert!(
            unclocked(&fed) == unclocked(&argv_prompt),
            "{cli}: stdin is not the argv prompt byte for byte"
        );
        if cli == "claude" {
            assert!(
                fed == argv_prompt,
                "claude: stdin differs from its argv prompt"
            );
        }
        let (argv_a, argv_b) = (line(&out_a, "ARGV "), line(&out_b, "ARGV "));
        let expected = match cli {
            "claude" => argv_a.replace("[<task>]", ""),
            _ => argv_a.replace("[<task>]", "[-]"),
        };
        assert_eq!(
            unclocked(argv_b.as_bytes()),
            unclocked(expected.as_bytes()),
            "{cli}: the stdin launch's argv"
        );
        if cli == "claude" {
            assert!(argv_b.contains("[--tools][]"), "{argv_b}");
        } else {
            // The read-only evaluator's own codex sandbox (its check scratch, the tree denied).
            assert!(argv_b.contains("[-][--json][--sandbox]"), "{argv_b}");
        }
        // 150 KB on stdin: the same launch with the big task in place of the small one.
        let (_, no_arg, fed) = run(cli, &big, true);
        assert!(no_arg.is_none(), "{cli}: the 150 KB prompt rode argv");
        let fed = fed.unwrap_or_else(|| panic!("{cli}: nothing on stdin"));
        let small_at = argv_prompt
            .windows(small.len())
            .position(|w| w == small.as_bytes())
            .unwrap_or_else(|| panic!("{cli}: the task is not in its prompt"));
        let mut want = argv_prompt[..small_at].to_vec();
        want.extend_from_slice(big.as_bytes());
        want.extend_from_slice(&argv_prompt[small_at + small.len()..]);
        assert!(fed.len() > 150 * 1024, "{cli}: {} bytes", fed.len());
        assert!(
            unclocked(&fed) == unclocked(&want),
            "{cli}: the 150 KB stdin is not the launch's prompt byte for byte"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// (core#2058) The rule judge's whole-change prompt (here 200 KB, past the 128 KiB one Linux argv
/// argument holds) reaches a pi seat through the real judge call and the wrapped runner on stdin:
/// `pi -p` keeps no message argument (pi reads a piped stdin as its message), the prompt arrives
/// whole, and the judge's `RULE` line comes back through pi's JSON adapter.
#[cfg(unix)]
#[test]
fn a_200_kb_rule_judge_prompt_reaches_a_pi_seat_on_stdin() {
    struct Var(&'static str, Option<std::ffi::OsString>);
    impl Drop for Var {
        fn drop(&mut self) {
            match &self.1 {
                Some(v) => std::env::set_var(self.0, v),
                None => std::env::remove_var(self.0),
            }
        }
    }
    let set = |k: &'static str, v: Option<&std::ffi::OsStr>| {
        let prev = std::env::var_os(k);
        match v {
            Some(v) => std::env::set_var(k, v),
            None => std::env::remove_var(k),
        }
        Var(k, prev)
    };
    let _env = crate::test_env::ENV_LOCK
        .write()
        .unwrap_or_else(|p| p.into_inner());
    let dir = std::env::temp_dir().join(format!(
        "wicked-stdin-pi-judge-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(dir.join("config")).unwrap();
    let dir = dir.canonicalize().unwrap();
    let _snapshot = set(crate::skills_snapshot::SKILLS_SNAPSHOT_ENV, None);
    let _floor = set(
        crate::container_floor::SEAT_FLOOR_ENV,
        Some(std::ffi::OsStr::new("host")),
    );
    let _config = set(
        crate::acp_runner::CLAUDE_CONFIG_DIR_ENV,
        Some(dir.join("config").as_os_str()),
    );
    // A stand-in pi: its argv (a long argument shown as `<long>`) and its piped stdin to files,
    // then pi's own JSON stream for one answered turn.
    let bin = dir.join("pi");
    crate::test_env::install_stub(
        &bin,
        &format!(
            r#"#!/bin/sh
d='{d}'
out=""
for a in "$@"; do
  n=$(printf '%s' "$a" | wc -c | tr -d ' ')
  if [ "$n" -gt 4096 ]; then a="<long>"; fi
  out="$out[$a]"
done
printf '%s' "$out" > "$d/pi.argv"
if [ -p /dev/stdin ]; then cat > "$d/pi.stdin"; fi
printf '%s\n' '{{"type":"session","id":"s1"}}'
printf '%s\n' '{{"type":"message_end","message":{{"role":"assistant","content":[{{"type":"text","text":"RULE R1: KEPT - src/a.rs:1"}}]}}}}'
printf '%s\n' '{{"type":"agent_end","messages":[{{"role":"assistant","content":[],"stopReason":"stop"}}]}}'
"#,
            d = dir.display()
        ),
    );
    let mut seat = wicked_council::registry::builtin()
        .into_iter()
        .find(|c| c.key == "pi")
        .expect("pi is built in");
    // The built-in template, with only its binary at the stand-in.
    let template = seat.headless_invocation.clone();
    assert!(template.starts_with("pi "), "{template}");
    seat.headless_invocation = format!("{}{}", bin.display(), &template[2..]);
    let prompt = prompt_of(200 * 1024);
    let (tx, _rx) = std::sync::mpsc::channel();
    let runner = WrappedCliStepRunner::with_tx(tx);
    let answer = crate::validator::run_rule_judge(&prompt, &seat, &runner, None);
    let argv = std::fs::read_to_string(dir.join("pi.argv")).unwrap_or_default();
    let fed = std::fs::read(dir.join("pi.stdin")).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    let crate::rule_check::JudgeAnswer::Answered(out) = answer else {
        panic!("{answer:?}")
    };
    assert!(out.contains("RULE R1: KEPT - src/a.rs:1"), "{out}");
    assert!(argv.starts_with("[-p]"), "{argv}");
    assert!(argv.contains("[--mode][json]"), "pi's JSON mode: {argv}");
    assert!(
        !argv.contains("[-]") && !argv.contains("[--]"),
        "no prompt token left: {argv}"
    );
    assert!(!argv.contains("<long>"), "the prompt rode argv: {argv}");
    assert!(fed.len() >= 200 * 1024, "{} bytes on stdin", fed.len());
    assert!(
        memchr::memmem::find(&fed, prompt.as_bytes()).is_some(),
        "the judge's prompt is on stdin whole"
    );
}

/// (core#2058, fold C) The rule judge's 200 KB whole-change prompt through the real judge call and
/// the wrapped runner on the host floor, to a stand-in of the built-in `key` seat (its built-in
/// template, only the binary moved): returns the judge's answer, the seat's argv (a long argument
/// shown as `<long>`), its piped stdin and the prompt.
#[cfg(unix)]
fn judge_200_kb_on_a_stand_in(
    key: &str,
) -> (crate::rule_check::JudgeAnswer, String, Vec<u8>, String) {
    struct Var(&'static str, Option<std::ffi::OsString>);
    impl Drop for Var {
        fn drop(&mut self) {
            match &self.1 {
                Some(v) => std::env::set_var(self.0, v),
                None => std::env::remove_var(self.0),
            }
        }
    }
    let set = |k: &'static str, v: Option<&std::ffi::OsStr>| {
        let prev = std::env::var_os(k);
        match v {
            Some(v) => std::env::set_var(k, v),
            None => std::env::remove_var(k),
        }
        Var(k, prev)
    };
    let _env = crate::test_env::ENV_LOCK
        .write()
        .unwrap_or_else(|p| p.into_inner());
    let dir = std::env::temp_dir().join(format!(
        "wicked-stdin-{key}-judge-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(dir.join("config")).unwrap();
    let dir = dir.canonicalize().unwrap();
    let _snapshot = set(crate::skills_snapshot::SKILLS_SNAPSHOT_ENV, None);
    let _floor = set(
        crate::container_floor::SEAT_FLOOR_ENV,
        Some(std::ffi::OsStr::new("host")),
    );
    let _config = set(
        crate::acp_runner::CLAUDE_CONFIG_DIR_ENV,
        Some(dir.join("config").as_os_str()),
    );
    let bin = dir.join(key);
    crate::test_env::install_stub(
        &bin,
        &format!(
            r#"#!/bin/sh
d='{d}'
out=""
for a in "$@"; do
  n=$(printf '%s' "$a" | wc -c | tr -d ' ')
  if [ "$n" -gt 4096 ]; then a="<long>"; fi
  out="$out[$a]"
done
printf '%s' "$out" > "$d/seat.argv"
if [ -p /dev/stdin ]; then cat > "$d/seat.stdin"; fi
printf '%s\n' 'RULE R1: KEPT - src/a.rs:1'
"#,
            d = dir.display()
        ),
    );
    let mut seat = wicked_council::registry::builtin()
        .into_iter()
        .find(|c| c.key == key)
        .unwrap_or_else(|| panic!("{key} is built in"));
    let template = seat.headless_invocation.clone();
    let rest = template
        .strip_prefix(key)
        .unwrap_or_else(|| panic!("{template}"));
    seat.headless_invocation = format!("{}{rest}", bin.display());
    let prompt = prompt_of(200 * 1024);
    let (tx, _rx) = std::sync::mpsc::channel();
    let runner = WrappedCliStepRunner::with_tx(tx);
    let answer = crate::validator::run_rule_judge(&prompt, &seat, &runner, None);
    let argv = std::fs::read_to_string(dir.join("seat.argv")).unwrap_or_default();
    let fed = std::fs::read(dir.join("seat.stdin")).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    (answer, argv, fed, prompt)
}

/// (core#2058, fold C) A 200 KB rule judge prompt (past Linux's 128 KiB argument) reaches a copilot
/// seat on stdin: the built-in `copilot -p {PROMPT}` launches as `copilot` with neither the prompt
/// nor its `-p`, the prompt arrives whole, and the judge's `RULE` line comes back.
#[cfg(unix)]
#[test]
fn a_200_kb_rule_judge_prompt_reaches_a_copilot_seat_on_stdin() {
    let (answer, argv, fed, prompt) = judge_200_kb_on_a_stand_in("copilot");
    let crate::rule_check::JudgeAnswer::Answered(out) = answer else {
        panic!("{answer:?}")
    };
    assert!(out.contains("RULE R1: KEPT - src/a.rs:1"), "{out}");
    assert!(
        !argv.contains("[-p]") && !argv.contains("[--prompt]"),
        "{argv}"
    );
    assert!(!argv.contains("[--]"), "no option guard left: {argv}");
    assert!(!argv.contains("<long>"), "the prompt rode argv: {argv}");
    assert!(fed.len() >= 200 * 1024, "{} bytes on stdin", fed.len());
    assert!(
        memchr::memmem::find(&fed, prompt.as_bytes()).is_some(),
        "the judge's prompt is on stdin whole"
    );
}

/// (core#2058, fold C) The same 200 KB prompt reaches an opencode seat on stdin: the built-in
/// `opencode run {PROMPT}` launches as `opencode run` with no message argument and no guard.
#[cfg(unix)]
#[test]
fn a_200_kb_rule_judge_prompt_reaches_an_opencode_seat_on_stdin() {
    let (answer, argv, fed, prompt) = judge_200_kb_on_a_stand_in("opencode");
    let crate::rule_check::JudgeAnswer::Answered(out) = answer else {
        panic!("{answer:?}")
    };
    assert!(out.contains("RULE R1: KEPT - src/a.rs:1"), "{out}");
    assert!(argv.starts_with("[run]"), "{argv}");
    assert!(!argv.contains("[--]"), "no option guard left: {argv}");
    assert!(!argv.contains("<long>"), "the prompt rode argv: {argv}");
    assert!(fed.len() >= 200 * 1024, "{} bytes on stdin", fed.len());
    assert!(
        memchr::memmem::find(&fed, prompt.as_bytes()).is_some(),
        "the judge's prompt is on stdin whole"
    );
}

/// A seat that exits 0 without reading its whole prompt has not answered it: the launch reports
/// the short feed and fails. A descendant that holds stdin open without reading (in a session of
/// its own, so the group kill misses it) does not keep the feed, or the launch, alive.
#[cfg(unix)]
#[test]
fn a_seat_that_does_not_read_its_whole_prompt_fails_and_the_feed_ends_with_it() {
    let emit = |_: &str| {};
    let feed = |script: &str| {
        // spawn-audit: test-only — a shell that reads part of its stdin.
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script]);
        let start = Instant::now();
        let r = run_bounded_fed(
            cmd,
            Some(big_prompt().into_bytes()),
            crate::test_env::PATIENT,
            &emit,
            Box::new(Passthrough),
            None,
        )
        .expect("ran");
        (r.0, r.2, start.elapsed())
    };
    let (code, err, _) = feed("head -c 100 >/dev/null; echo answered; exit 0");
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("before it took its whole prompt"), "{err}");
    let (code, err, took) = feed(
        // The parent exits only once the descendant is in its own session with stdout and stderr
        // let go (a handshake on a pipe), so the group kill cannot be what ends the feed.
        "python3 -c 'import os,sys,time\nr,w=os.pipe()\nif os.fork():\n    os.close(w)\n\
         \x20   os.read(r,1)\n    sys.exit(0)\nos.setsid()\nn=os.open(os.devnull,os.O_WRONLY)\n\
         os.dup2(n,1)\nos.dup2(n,2)\nos.write(w,b\"k\")\ntime.sleep(30)'",
    );
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("before it took its whole prompt"), "{err}");
    assert!(
        took < Duration::from_secs(20),
        "the feed outlived its seat: {took:?}"
    );
    // A seat that reads it all answers as usual.
    let (code, err, _) = feed("cat >/dev/null; echo answered");
    assert_eq!(code, 0, "{err}");
}

/// Container floor: a seat pod's CLI argv rides the unit env file and the CLI runs under
/// `kubectl exec -i`, whose stdin the pod's wrapper (`"$@"`) and launcher (`exec "$@"`) hand to the
/// CLI. A tool-less claude's 150 KB prompt is fed on that client's stdin, byte for byte, and is in
/// neither the unit file nor any kubectl argument (no file pointer, nothing over an exec argument).
#[cfg(unix)]
#[test]
fn a_150_kb_prompt_rides_a_seat_pods_exec_stdin_byte_exact() {
    if crate::validator::skip_when_nested("a_150_kb_prompt_rides_a_seat_pods_exec_stdin_byte_exact")
    {
        return;
    }
    // The wrapper hands its stdin on: nothing in it redirects or closes the CLI's stdin.
    for closes in ["</dev/null", "< /dev/null", "<&-", "0<"] {
        assert!(!crate::k8s::seat::WRAPPER.contains(closes), "{closes}");
    }
    let dir = std::env::temp_dir().join(format!(
        "wicked-k8s-stdin-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let kubectl = dir.join("kubectl");
    crate::test_env::install_stub(
        &kubectl,
        &format!(
            "#!/bin/sh\nd={d}\necho \"$@\" >> $d/calls\n\
             case \"$*\" in\n\
             *'cat > /wicked-unit/env.tmp'*) cat > $d/env;;\n\
             *'cat /wicked-unit/rc'*) echo 0;;\n\
             *'get sandboxes.agents.x-k8s.io'*) echo '{{\"metadata\":{{\"labels\":{{\"wicked.dev/owner\":\"o\"}}}}}}';;\n\
             *' get pod '*) :;;\n\
             *' delete '*) :;;\n\
             *' exec -i -c seat '*) cat > $d/seat-stdin; echo seat-ran;;\n\
             esac\nexit 0\n",
            d = dir.display()
        ),
    );
    let kube = crate::k8s::Kube {
        kubectl: kubectl.clone(),
        kubeconfig: None,
        desktop_revision: None,
        context: "t".into(),
        owner: "o".into(),
    };
    let _seat = crate::k8s::seat::register_for_test(&kube, "stdinseat1", &dir, "claude");
    // The seat CLI's argv as the runner builds it for a tool-less claude with its prompt on stdin.
    let mut cli = build_argv("claude -p {PROMPT}", STDIN_PROMPT_SLOT, &[]);
    assert_eq!(stdin_prompt_argv(&mut cli, SeatCli::Claude), Ok(None));
    apply_tool_less_posture(&mut cli, Vec::new(), true, true).unwrap();
    inject_claude_stream_flags(&mut cli);
    let mut wrapper = kube.head(Some("ns"));
    wrapper.extend(
        [
            "exec",
            "-i",
            "-c",
            "seat",
            "seat-1",
            "--",
            "/floor/busybox",
            "sh",
            "-c",
            crate::k8s::seat::WRAPPER,
            "wicked-unit-stdinseat1",
            "/floor/launch",
            "/wicked-canary/probe",
            "--",
            "/floor/landrun",
            "--rox",
            "/usr",
            "--",
            "/floor/launch",
            "--check",
            "/wicked-canary/probe",
            "--",
        ]
        .map(str::to_string),
    );
    // spawn-audit: test-only — a fake kubectl script; proves the pod seat's stdin wiring.
    let mut cmd = Command::new(&wrapper[0]);
    cmd.args(&wrapper[1..]).args(&cli).current_dir(&dir);
    // (coord round 2 on garden#1557) A model call's answer cap, as the runner sets it on the
    // seat's command: the pod's unit file exports it and hands it to the CLI through landrun.
    cmd.env(CLAUDE_MAX_OUTPUT_ENV, "64000");
    let prompt = big_prompt();
    let emit = |_: &str| {};
    let (code, out, ..) = run_bounded_fed(
        cmd,
        Some(prompt.clone().into_bytes()),
        crate::test_env::PATIENT,
        &emit,
        Box::new(Passthrough),
        None,
    )
    .expect("ran");
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("seat-ran"), "{out}");
    let fed = std::fs::read(dir.join("seat-stdin")).unwrap();
    assert!(
        fed == prompt.as_bytes(),
        "the pod's exec stdin is not the prompt ({} bytes)",
        fed.len()
    );
    let env = std::fs::read_to_string(dir.join("env")).unwrap();
    assert!(
        env.contains("'claude' '-p'") && env.contains("'--tools' ''"),
        "{env}"
    );
    assert!(
        env.contains("export CLAUDE_CODE_MAX_OUTPUT_TOKENS='64000'")
            && env.contains("'--env' 'CLAUDE_CODE_MAX_OUTPUT_TOKENS'"),
        "{env}"
    );
    let calls = std::fs::read_to_string(dir.join("calls")).unwrap();
    for text in [&env, &calls] {
        assert!(
            !text.contains("PAY-HOURS"),
            "the prompt rode a file or an argument"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A feed ended by a drop (every early return of the launch, a settlement failure among them) is
/// stopped there, never left polling a pipe that a process holds open without reading.
#[cfg(unix)]
#[test]
fn a_dropped_feed_stops_on_a_pipe_held_unread() {
    // spawn-audit: test-only — a process that holds its stdin open and never reads it.
    let mut child = Command::new("/bin/sh")
        .args(["-c", "sleep 30"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn");
    let feed = PromptFeed::start(child.stdin.take().expect("pipe"), big_prompt().into_bytes());
    std::thread::sleep(Duration::from_millis(100));
    let (stop, start) = (feed.stop.clone(), Instant::now());
    drop(feed);
    let took = start.elapsed();
    let _ = child.kill();
    let _ = child.wait();
    assert!(stop.load(std::sync::atomic::Ordering::SeqCst));
    // Under the grace: the thread saw the stop and was joined, not waited out and left behind.
    assert!(
        took < FEED_GRACE,
        "the dropped feed was not stopped: {took:?}"
    );
}

/// (coord round 2 on garden#1557, W24) Host floor, through the real wrapped runner with stand-in
/// seats: a claude launch on a thread capped by [`with_answer_cap`] runs with
/// `CLAUDE_CODE_MAX_OUTPUT_TOKENS` set to the cap (the J6 v3 proof's 64000), and one without a cap,
/// or a codex launch under one, runs with no such variable.
#[cfg(unix)]
#[test]
fn a_claude_answer_cap_reaches_the_claude_process_and_nothing_else() {
    struct Var(&'static str, Option<std::ffi::OsString>);
    impl Drop for Var {
        fn drop(&mut self) {
            match &self.1 {
                Some(v) => std::env::set_var(self.0, v),
                None => std::env::remove_var(self.0),
            }
        }
    }
    let set = |k: &'static str, v: Option<&std::ffi::OsStr>| {
        let prev = std::env::var_os(k);
        match v {
            Some(v) => std::env::set_var(k, v),
            None => std::env::remove_var(k),
        }
        Var(k, prev)
    };
    let _env = crate::test_env::ENV_LOCK
        .write()
        .unwrap_or_else(|p| p.into_inner());
    let dir = std::env::temp_dir().join(format!(
        "wicked-answer-cap-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(dir.join("config")).unwrap();
    let dir = dir.canonicalize().unwrap();
    let _snapshot = set(crate::skills_snapshot::SKILLS_SNAPSHOT_ENV, None);
    let _floor = set(
        crate::container_floor::SEAT_FLOOR_ENV,
        Some(std::ffi::OsStr::new("host")),
    );
    let _config = set(
        crate::acp_runner::CLAUDE_CONFIG_DIR_ENV,
        Some(dir.join("config").as_os_str()),
    );
    // Not inherited from the test's own environment: only the launch may set it.
    let _cap = set(CLAUDE_MAX_OUTPUT_ENV, None);
    let run = |cli: &str, cap: Option<u32>| {
        let bin = dir.join(cli);
        if !bin.exists() {
            crate::test_env::install_stub(
                &bin,
                "#!/bin/sh\ncat >/dev/null\nprintf 'CAP %s\\n' \"${CLAUDE_CODE_MAX_OUTPUT_TOKENS:-none}\"\n",
            );
        }
        let mut unit = WorkUnit::pending(COUNCIL_BALLOT_UNIT, "council", 1, "answer");
        unit.assigned_cli = Some(cli.to_string());
        let flags = if cli == "claude" {
            "-p"
        } else {
            "exec --skip-git-repo-check"
        };
        unit.assigned_invocation = Some(format!("{} {flags} {{PROMPT}}", bin.display()));
        crate::model_call::tool_free(&mut unit, cli);
        let input = StepInput {
            base_commit: None,
            run_id: format!("cap-{cli}-{}", std::process::id()),
            unit_ix: 0,
            attempt: 0,
            unit,
            workflow_id: "wf-council".to_string(),
            entity_mode: crate::scope::EntityMode::Isolated,
            workdir: None,
            governance: None,
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        let (tx, _rx) = std::sync::mpsc::channel();
        let runner = WrappedCliStepRunner::with_tx(tx);
        let out = with_prompt_on_stdin(true, || with_answer_cap(cap, || runner.run_unit(&input)));
        let _ = std::fs::remove_dir_all(sandbox_for(&input));
        assert_eq!(out.status, StepStatus::Ok, "{cli}: {}", out.output);
        line(&out.output, "CAP ").to_string()
    };
    assert_eq!(run("claude", Some(64000)), "64000");
    assert_eq!(run("claude", None), "none");
    assert_eq!(run("codex", Some(64000)), "none");
    assert_eq!(answer_cap(), None);
    let _ = std::fs::remove_dir_all(&dir);
}
