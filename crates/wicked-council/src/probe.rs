//! Two-stage detection: PATH scan + optional version probe, with error-signature
//! classification.
//!
//! Stage 1 (`which`-equivalent over `binary` ∪ `alt_binaries`) is pure — no subprocess —
//! and yields `detected`. Stage 2 runs the `version_probe` argv bounded + isolated and
//! classifies stdout+stderr into `usable` or `unusable: <reason>`. A binary on PATH is
//! **not** a usable seat until stage 2.
//!
//! Full headless probing of every agentic CLI ("reply with the single word: pong") needs
//! a real LLM CLI logged in; the version probe is the testable stand-in that still
//! exercises subprocess + classification on a real binary (`sh`, `echo`). The seam
//! ([`crate::types::Prober`]) is what tests inject.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::types::{AgenticCli, ProbeOutcome, Prober, UnusableReason};
use wicked_apps_core::HardenedCommand;

/// The real, subprocess-backed prober.
#[derive(Debug, Clone)]
pub struct RealProber {
    /// Per-CLI version-probe timeout.
    pub timeout: Duration,
}

/// Default per-CLI version-probe budget.
///
/// A version probe is a trivial command, so this bounds one thing: how long the OS takes to hand
/// the child a CPU. That is not small on a busy machine. Measured here, the previous 10 s budget
/// timed out `sh -c "echo ok"` in 4 of 19 runs with every core saturated — and a timed-out probe
/// does not report slowness, it reports the CLI as UNUSABLE and drops the seat from the roster.
/// A misjudged budget therefore reads downstream as capability loss (the FINDING-026 symptom),
/// which is worth far more than the seconds a generous bound costs on the failure path.
const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(30);

impl Default for RealProber {
    fn default() -> Self {
        RealProber {
            timeout: DEFAULT_PROBE_TIMEOUT,
        }
    }
}

/// Stage 1: resolve a binary on `PATH` by scanning `$PATH` entries directly (a
/// `shutil.which` equivalent, no `which` crate). On Windows also tries the `PATHEXT`
/// extensions. Returns the first hit.
pub fn which(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".into())
            .split(';')
            .map(|s| s.to_string())
            .collect()
    } else {
        vec![String::new()]
    };

    for dir in std::env::split_paths(&path_var) {
        for ext in &exts {
            let candidate = if ext.is_empty() {
                dir.join(binary)
            } else {
                dir.join(format!("{binary}{ext}"))
            };
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Resolve `binary` then any `alt_binaries`, returning the first that exists.
fn resolve_any(cli: &AgenticCli) -> Option<PathBuf> {
    which(&cli.binary).or_else(|| cli.alt_binaries.iter().find_map(|b| which(b)))
}

/// True when `code` appears as a standalone number, not inside a longer number or a dotted
/// version (`10.0.26100.4013`, `1.4.401`). A Windows `ver` build number can contain `401`/`403`;
/// matching it as a substring misread a healthy `cmd` as an auth failure.
fn has_status_code(hay: &str, code: &str) -> bool {
    let b = hay.as_bytes();
    hay.match_indices(code).any(|(i, _)| {
        let end = i + code.len();
        let dot_digit_before = i >= 2 && b[i - 1] == b'.' && b[i - 2].is_ascii_digit();
        let dot_digit_after = end + 1 < b.len() && b[end] == b'.' && b[end + 1].is_ascii_digit();
        !(i > 0 && b[i - 1].is_ascii_digit())
            && !(end < b.len() && b[end].is_ascii_digit())
            && !dot_digit_before
            && !dot_digit_after
    })
}

/// Classify combined process output into an [`UnusableReason`], in priority order.
/// Returns `None` when the output shows no failure signature (i.e. looks usable).
pub fn classify(exit_ok: bool, combined_lower: &str) -> Option<UnusableReason> {
    // Ordered signatures. Most-specific auth/provider first.
    if has_status_code(combined_lower, "401")
        || has_status_code(combined_lower, "403")
        || combined_lower.contains("not logged in")
        || combined_lower.contains("invalid api key")
        || combined_lower.contains("re-authenticate")
        || combined_lower.contains("unauthorized")
    {
        return Some(UnusableReason::Auth);
    }
    if combined_lower.contains("no provider configured")
        || combined_lower.contains("set api key")
        || combined_lower.contains("_api_key")
        || combined_lower.contains("run configure")
        || combined_lower.contains("no api key")
    {
        return Some(UnusableReason::NoProvider);
    }
    if combined_lower.contains("connection refused")
        || combined_lower.contains("is the server running")
        || combined_lower.contains("no such model")
        || combined_lower.contains("could not connect")
    {
        return Some(UnusableReason::DaemonDown);
    }
    if combined_lower.contains("rate limit")
        || has_status_code(combined_lower, "429")
        || combined_lower.contains("insufficient credits")
        || has_status_code(combined_lower, "402")
        || combined_lower.contains("quota")
    {
        return Some(UnusableReason::Quota);
    }
    // No recognised signature: usable iff the process exited cleanly.
    if exit_ok {
        None
    } else {
        Some(UnusableReason::Error)
    }
}

impl Prober for RealProber {
    fn probe(&self, cli: &AgenticCli) -> ProbeOutcome {
        // Stage 1: PATH scan.
        let resolved = resolve_any(cli);
        let Some(path) = resolved else {
            return ProbeOutcome {
                cli: cli.key.clone(),
                usable: false,
                reason: Some(UnusableReason::NotFound),
                resolved_path: None,
                version: None,
            };
        };
        let resolved_path = Some(path.display().to_string());

        // No version-probe argv → detected but unprobed; treat as usable on PATH
        // presence alone (the record asserts nothing else to verify).
        if cli.version_probe.is_empty() {
            return ProbeOutcome {
                cli: cli.key.clone(),
                usable: true,
                reason: None,
                resolved_path,
                version: None,
            };
        }

        // Stage 2: run the version-probe argv, bounded + isolated.
        let (program, args) = cli
            .version_probe
            .split_first()
            .expect("non-empty checked above");

        match run_bounded(program, args, self.timeout) {
            Ok((exit_ok, combined)) => {
                let lower = combined.to_lowercase();
                let reason = classify(exit_ok, &lower);
                let version = combined
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .map(str::to_string);
                ProbeOutcome {
                    cli: cli.key.clone(),
                    usable: reason.is_none(),
                    reason,
                    resolved_path,
                    version,
                }
            }
            Err(ProbeError::Timeout) => ProbeOutcome {
                cli: cli.key.clone(),
                usable: false,
                reason: Some(UnusableReason::Timeout),
                resolved_path,
                version: None,
            },
            Err(ProbeError::Spawn) => ProbeOutcome {
                cli: cli.key.clone(),
                usable: false,
                reason: Some(UnusableReason::Error),
                resolved_path,
                version: None,
            },
        }
    }
}

/// `pub` alongside `run_bounded` — both cross the crate boundary for the same reason.
/// Derives `Debug`/`Clone`/`Copy`/`PartialEq`/`Eq` so cross-crate callers can `unwrap`/`expect`
/// and match on the variant when diagnosing a failed bounded probe (#377 review).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeError {
    Timeout,
    Spawn,
}

/// Run `program args…` with stdin from null, capturing stdout+stderr, bounded by
/// `timeout`. Returns `(exit_success, combined_output)`.
///
/// The bound is enforced by a watcher loop that kills the child if it overruns;
/// std-only (no tokio). `pub` so `wicked-core`'s ACP runner can reuse this exact bounded
/// probe for its own spawn-time version-pin check (`AcpConfig::verified_version`,
/// DES-INPUT-GOV-006 §3.4) instead of re-implementing a watcher loop.
pub fn run_bounded(
    program: &str,
    args: &[String],
    timeout: Duration,
) -> Result<(bool, String), ProbeError> {
    let mut child = Command::new(program)
        .hardened()
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| ProbeError::Spawn)?;

    // Watcher: poll for completion until the deadline, then kill.
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_status)) => break,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ProbeError::Timeout);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return Err(ProbeError::Spawn),
        }
    }

    let output = child.wait_with_output().map_err(|_| ProbeError::Spawn)?;
    let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
    combined.push_str(&String::from_utf8_lossy(&output.stderr));
    Ok((output.status.success(), combined))
}

/// `probe` payload: usable/unusable/collisions partition over the registry.
pub fn probe_all_json(prober: &dyn Prober, clis: &[AgenticCli]) -> serde_json::Value {
    let outcomes: Vec<ProbeOutcome> = clis.iter().map(|c| prober.probe(c)).collect();

    let usable: Vec<&str> = outcomes
        .iter()
        .filter(|o| o.usable)
        .map(|o| o.cli.as_str())
        .collect();
    let unusable: Vec<serde_json::Value> = outcomes
        .iter()
        .filter(|o| !o.usable)
        .map(|o| serde_json::json!({ "cli": o.cli, "reason": o.reason }))
        .collect();

    serde_json::json!({
        "detected": outcomes,
        "usable": usable,
        "unusable": unusable,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Category;

    fn cli(key: &str, binary: &str, version_probe: Vec<String>) -> AgenticCli {
        AgenticCli {
            key: key.into(),
            display_name: key.into(),
            binary: binary.into(),
            headless_invocation: format!("{binary} \"{{PROMPT}}\""),
            category: Category::AgenticCoder,
            input_mode: crate::types::InputMode::PromptArg,
            version_probe,
            trust_flags: vec![],
            alt_binaries: vec![],
            confidence: crate::types::Confidence::Verified,
            enabled_for_council: true,
            seat_eligible_for_work: true,
            acp: None,
            capabilities: None,
            login_invocation: None,
            logout_invocation: None,
            governance_class: None,
            credential: None,
            free_tier: None,
            review_models: vec![],
            health: None,
        }
    }

    #[test]
    fn probe_detects_real_binary_as_usable() {
        // `sh` exists on every unix; `cmd` on Windows. Probe with a harmless arg.
        //
        // The budget is set explicitly and generously rather than taken from `Default`: this test
        // is about stage 2 CLASSIFYING a real binary as usable, and a budget in the assertion path
        // makes it a measurement of how quickly a loaded machine schedules a subprocess instead.
        // At the old 10 s default it failed 4 of 19 runs with every core busy, always as
        // `reason: Some(Timeout)`.
        let prober = RealProber {
            timeout: Duration::from_secs(120),
        };
        let (bin, probe_argv) = if cfg!(windows) {
            ("cmd", vec!["cmd".to_string(), "/C".into(), "ver".into()])
        } else {
            ("sh", vec!["sh".to_string(), "-c".into(), "echo ok".into()])
        };
        let outcome = prober.probe(&cli("shell", bin, probe_argv));
        assert!(
            outcome.usable,
            "a real shell binary must probe usable, got {outcome:?}"
        );
        assert!(outcome.resolved_path.is_some(), "PATH must resolve {bin}");
        assert!(outcome.reason.is_none());
    }

    #[test]
    fn probe_reports_not_found_for_absent_binary() {
        let prober = RealProber::default();
        let outcome = prober.probe(&cli(
            "ghost",
            "wicked-council-no-such-binary-xyzzy",
            vec!["wicked-council-no-such-binary-xyzzy".into()],
        ));
        assert!(!outcome.usable);
        assert_eq!(outcome.reason, Some(UnusableReason::NotFound));
    }

    #[test]
    fn classify_flags_auth_and_quota() {
        assert_eq!(
            classify(false, "error: not logged in"),
            Some(UnusableReason::Auth)
        );
        assert_eq!(
            classify(false, "http 429 rate limit"),
            Some(UnusableReason::Quota)
        );
        assert_eq!(classify(true, "v1.2.3"), None);
        // Windows `ver` build numbers contain 401/403/429; they are versions, not HTTP codes.
        for v in [
            "microsoft windows [version 10.0.26100.401]",
            "10.0.20348.4013",
            "version 1.403.2",
            "build 4290",
        ] {
            assert_eq!(classify(true, v), None, "{v}");
        }
        assert_eq!(classify(false, "http 401"), Some(UnusableReason::Auth));
        assert_eq!(
            classify(false, "error 403: forbidden"),
            Some(UnusableReason::Auth)
        );
        assert_eq!(classify(false, "boom"), Some(UnusableReason::Error));
    }
}
