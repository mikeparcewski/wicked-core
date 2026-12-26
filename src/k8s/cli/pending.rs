//! Scheduling pressure for cluster status. Only Pending pods affect these counts.
//! Keep the separate namespace-scoped gateway read: it also needs Running pods.
use std::collections::HashSet;
use std::time::{Duration, Instant};

use super::super::{is_owned_by, owner_selector, Called, Kube};
use serde_json::Value;

const POD_CAP: u64 = 16 * 1024 * 1024;
const FANOUT: usize = 6;

pub(super) fn read(
    kube: &Kube,
    daemon: &str,
    runs: &[Value],
    started: Instant,
) -> Result<Vec<Value>, String> {
    let deadline =
        (started + Duration::from_millis(5250)).min(Instant::now() + Duration::from_secs(4));
    collect(
        &kube.owner,
        daemon,
        runs,
        deadline,
        |ns, args, remaining| kube.call_capped(ns, args, None, remaining, POD_CAP),
    )
}

fn collect(
    owner: &str,
    daemon: &str,
    runs: &[Value],
    deadline: Instant,
    call: impl Fn(Option<&str>, &[&str], Duration) -> Called + Sync,
) -> Result<Vec<Value>, String> {
    let mut names = vec![daemon];
    for run in runs {
        let name = run
            .pointer("/metadata/name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .ok_or("An owned run namespace has no name")?;
        names.push(name);
    }
    let allowed: HashSet<_> = names.iter().copied().collect();
    let selector = owner_selector(owner, &[]);
    let fetch = |ns: Option<&str>| {
        let mut args = vec![
            "get",
            "pods",
            "-l",
            &selector,
            "--field-selector=status.phase=Pending",
            "-o",
            "json",
        ];
        if ns.is_none() {
            args.push("--all-namespaces");
        }
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or("Pod status timed out")?;
        Ok::<_, String>(call(ns, &args, remaining))
    };
    let forbidden = |reply: &Called| {
        if reply.ok() || reply.code.is_none() {
            return false;
        }
        let reason = reply.err_text().to_ascii_lowercase();
        reason.contains("forbidden") || reason.contains("cannot list resource")
    };
    let parse = |reply: Called, ns: Option<&str>| -> Result<Vec<Value>, String> {
        if !reply.ok() {
            return Err(if forbidden(&reply) {
                "Pod status access denied"
            } else if reply.err_text().contains("-byte cap") {
                "Pod status exceeded its size limit"
            } else if reply.code.is_none() {
                "Pod status timed out"
            } else {
                "Pod status could not be read"
            }
            .into());
        }
        let mut doc: Value =
            serde_json::from_slice(&reply.stdout).map_err(|_| "Invalid pod status response")?;
        if doc
            .pointer("/metadata/continue")
            .is_some_and(|v| !v.is_null() && v != "")
        {
            return Err("Incomplete pod status response".into());
        }
        let Some(Value::Array(items)) = doc.get_mut("items").map(Value::take) else {
            return Err("Missing pod status list".into());
        };
        let mut pods = Vec::new();
        for pod in items {
            // Defend both boundaries independently of the API's selectors. A stale pod
            // with our label in an unlisted namespace must not change the counts.
            if !is_owned_by(&pod, owner) {
                continue;
            }
            let name = pod
                .pointer("/metadata/namespace")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .ok_or("Missing pod namespace")?;
            if allowed.contains(name) && ns.is_none_or(|scope| name == scope) {
                pods.push(pod);
            }
        }
        Ok(pods)
    };

    // Small installations can stay entirely namespace scoped. With many runs the
    // installed engine's existing list privilege saves one kubectl startup per run.
    if runs.len() > 2 {
        let result = fetch(None)?;
        if !forbidden(&result) {
            return parse(result, None);
        }
    }

    // Restricted clusters can allow namespaced reads only. Never turn a missed
    // namespace into a healthy zero or multiply the timeout by the number of runs.
    let mut pods = Vec::new();
    let mut unread = 0;
    let mut first_error = None;
    for (index, group) in names.chunks(FANOUT).enumerate() {
        std::thread::scope(|scope| {
            let reads: Vec<_> = group
                .iter()
                .map(|&name| {
                    let get = &fetch;
                    scope.spawn(move || get(Some(name)))
                })
                .collect();
            for (job, name) in reads.into_iter().zip(group) {
                let read = job
                    .join()
                    .unwrap_or_else(|_| Err("Pod status worker failed".to_string()))
                    .and_then(|reply| parse(reply, Some(name)));
                match read {
                    Ok(batch) => pods.extend(batch),
                    Err(e) => {
                        unread += 1;
                        first_error.get_or_insert(e);
                    }
                }
            }
        });
        if Instant::now() >= deadline {
            // A late reply cannot start another group of kubectl processes.
            let seen = index * FANOUT + group.len();
            unread += names.len() - seen;
            if unread > 0 {
                first_error.get_or_insert_with(|| "Pod status timed out".to_string());
            }
            break;
        }
    }
    if let Some(reason) = first_error {
        return Err(format!(
            "{reason} ({unread} of {} namespaces unread)",
            names.len()
        ));
    }
    Ok(pods)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    fn runs(n: usize) -> Vec<Value> {
        (0..n)
            .map(|i| json!({"metadata":{"name":format!("job-{i}")}}))
            .collect()
    }
    fn response(doc: Value) -> Called {
        Called {
            code: Some(0),
            stdout: doc.to_string().into_bytes(),
            stderr: vec![],
        }
    }
    fn denied() -> Called {
        Called {
            code: Some(1),
            stdout: vec![],
            stderr: b"Error from server (Forbidden): cannot list resource pods".to_vec(),
        }
    }
    fn pressure(owner: &str, ns: &str, reason: &str) -> Value {
        json!({"metadata":{"namespace":ns, "labels":{"wicked.dev/owner":owner}},
            "status":{"phase":"Pending","conditions":[{"type":"PodScheduled","status":"False","reason":"Unschedulable","message":reason}]}})
    }
    fn until() -> Instant {
        Instant::now() + Duration::from_secs(4)
    }

    #[test]
    fn one_five_and_hundred_runs_match_scoped_counts_and_never_scan_another_owner() {
        for n in [1, 5, 100] {
            let runs = runs(n);
            let wanted = vec![
                pressure("me", "studio", "Insufficient memory"),
                pressure("me", "job-0", "Insufficient cpu"),
            ];
            let count = AtomicUsize::new(0);
            let pods = collect("me", "studio", &runs, until(), |ns, args, limit| {
                count.fetch_add(1, Relaxed);
                assert_eq!(
                    &args[..7],
                    &[
                        "get",
                        "pods",
                        "-l",
                        "wicked.dev/owner=me",
                        "--field-selector=status.phase=Pending",
                        "-o",
                        "json"
                    ]
                );
                assert!(limit <= Duration::from_secs(4));
                assert_eq!(args.contains(&"--all-namespaces"), n > 2);
                assert_eq!(ns.is_none(), n > 2);
                let mut all = wanted.clone();
                all.push(pressure("other", "job-0", "Insufficient memory"));
                all.push(pressure("me", "retired", "Insufficient memory"));
                response(json!({"items":all}))
            })
            .unwrap();
            assert_eq!(count.load(Relaxed), if n == 1 { 2 } else { 1 });
            assert_eq!(pods, wanted);
            let doc = super::super::status_doc("local", Ok(()), None, &[], &runs, &pods);
            assert_eq!(doc["runNamespaces"], n);
            assert_eq!(doc["pendingPods"], 2);
            assert_eq!(doc["unschedulablePods"], 2);
            assert_eq!(doc["insufficientMemoryPods"], 1);
        }
    }

    #[test]
    fn restricted_reader_uses_bounded_pinned_namespaces_and_propagates_partial_failure() {
        for fail in [false, true] {
            let count = AtomicUsize::new(0);
            let peak = AtomicUsize::new(0);
            let active = AtomicUsize::new(0);
            let result = collect("me", "studio", &runs(15), until(), |ns, args, _| {
                assert!(args.contains(&"wicked.dev/owner=me"));
                count.fetch_add(1, Relaxed);
                let Some(name) = ns else { return denied() };
                assert!(!args.contains(&"--all-namespaces"));
                assert!(name == "studio" || name.starts_with("job-"));
                peak.fetch_max(active.fetch_add(1, Relaxed) + 1, Relaxed);
                std::thread::sleep(Duration::from_millis(2));
                active.fetch_sub(1, Relaxed);
                if fail && name == "job-9" {
                    return denied();
                }
                response(json!({"items":[pressure("me",name,"Insufficient memory")]}))
            });
            assert!(peak.load(Relaxed) <= FANOUT);
            if fail {
                assert_eq!(count.load(Relaxed), 17);
                assert_eq!(
                    result.unwrap_err(),
                    "Pod status access denied (1 of 16 namespaces unread)"
                );
            } else {
                assert_eq!(count.load(Relaxed), 17);
                assert_eq!(result.unwrap().len(), 16);
            }
        }
    }

    #[test]
    fn partial_malformed_or_timed_out_lists_never_count_as_zero_and_never_retry_broadly() {
        for doc in [
            json!({"items":[], "metadata":{"continue":"next"}}),
            json!({}),
            json!([]),
            json!({"items":"bad"}),
            json!({"items":[pressure("me","","")]}),
        ] {
            assert!(collect("me", "studio", &runs(10), until(), |ns, _, _| {
                assert!(ns.is_none());
                response(doc.clone())
            })
            .is_err());
        }
        for code in [None, Some(1)] {
            assert!(collect("me", "studio", &runs(4), until(), |ns, _, _| {
                assert!(ns.is_none());
                Called {
                    code,
                    stdout: vec![],
                    stderr: b"the output passed its cap".to_vec(),
                }
            })
            .is_err());
        }
        assert!(collect(
            "me",
            "studio",
            &runs(4),
            Instant::now() - Duration::from_millis(1),
            |_, _, _| panic!("no budget")
        )
        .is_err());
        assert!(
            collect("me", "studio", &[json!({})], until(), |_, _, _| panic!(
                "no namespace"
            ))
            .is_err()
        );
    }

    #[test]
    fn deadline_limits_the_entire_fallback_and_unauthorized_does_not_trigger_it() {
        let before = Instant::now();
        let reads = AtomicUsize::new(0);
        let result = collect(
            "me",
            "studio",
            &runs(99),
            before + Duration::from_millis(125),
            |ns, _, remaining| {
                if ns.is_none() {
                    return denied();
                }
                reads.fetch_add(1, Relaxed);
                std::thread::sleep(remaining);
                Called {
                    code: None,
                    stdout: vec![],
                    stderr: vec![],
                }
            },
        );
        assert!(result.unwrap_err().contains("100 of 100 namespaces unread"));
        assert!(reads.load(Relaxed) <= FANOUT);
        assert!(before.elapsed() < Duration::from_secs(2));
        let response = collect("me", "studio", &runs(10), until(), |ns, _, _| {
            assert!(ns.is_none());
            Called {
                code: Some(1),
                stdout: vec![],
                stderr: b"Error from server (Unauthorized)".to_vec(),
            }
        });
        assert!(response.is_err());
    }
}
