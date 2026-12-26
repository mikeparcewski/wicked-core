//! Give release preparation's isolated reviewer a bounded record of the run's delivery activity.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

use crate::workflow::{PriorUnitOutput, StepInput};

pub(crate) const LABEL: &str = "[engine release action record]";
pub(crate) const EDITOR_DELIVERY_LABEL: &str = "[engine editor delivery record]";
pub(crate) const LOCAL_FIDELITY_LABEL: &str = "[engine local release source]";
pub(crate) const LOCAL_FIDELITY: &str = "FIDELITY for a local release checkout without a Git remote. \
    Verify every new or edited changelog entry against the exact local commit range scoped in the \
    release brief, and check for any in-scope commit the new notes miss. Verify preserved changelog \
    entries against the baseline checkout. Check every version file and lockfile against the bump, \
    and flag any change outside the scoped release files. There is no configured Git remote. \
    Use any pull-request evidence the brief supplies, state the source boundary, and flag claims \
    that would need missing external evidence.";

pub(crate) fn local_fidelity_instructions(instructions: Option<&str>) -> String {
    match instructions {
        Some(own) => format!(
            "{} {}",
            own.replace(
                "the merged history (its pull request and its commits)",
                "the release history selected for this local checkout"
            )
            .replace(
                "a merged change the changelog misses",
                "an in-scope change the changelog misses"
            ),
            LOCAL_FIDELITY
        ),
        None => LOCAL_FIDELITY.into(),
    }
}

pub(super) fn for_review(input: &StepInput) -> Option<PriorUnitOutput> {
    if input.workflow_id == "editor-plugin" {
        let workdir = input.workdir.as_deref()?.to_str()?;
        if !crate::repo::has_no_git_remote(workdir) {
            return None;
        }
        let root = crate::actor::event_log_root(&input.governance.as_ref()?.db_path)?;
        let events = crate::event_log::read_run(&root, &input.run_id).ok()?;
        return Some(PriorUnitOutput {
            label: EDITOR_DELIVERY_LABEL.into(),
            output: summarize_editor_delivery(&input.run_id, &events)?,
        });
    }
    if input.workflow_id != "release"
        && !input.prior_outputs.iter().any(|block| block.label == LABEL)
    {
        return None;
    }
    let root = crate::actor::event_log_root(&input.governance.as_ref()?.db_path)?;
    for_run(&root, &input.run_id)
}

pub(crate) fn for_run(root: &Path, run_id: &str) -> Option<PriorUnitOutput> {
    let events = crate::event_log::read_run(root, run_id).ok()?;
    Some(PriorUnitOutput {
        label: LABEL.into(),
        output: summarize(run_id, &events)?,
    })
}

fn summarize(run_id: &str, events: &[Value]) -> Option<String> {
    let mut last_seq = None;
    let mut started = false;
    let mut planned_units = BTreeMap::new();
    let mut tool_dispatches = 0;
    let mut delivery_lifts = 0;
    for event in events {
        if crate::event_log::run_key(event) != Some(run_id) {
            return None;
        }
        let seq = event["seq"].as_u64()?;
        if last_seq.is_some_and(|last| last >= seq) {
            return None;
        }
        last_seq = Some(seq);
        match event["type"].as_str()? {
            "eventLogGap" => return None,
            "sessionStarted" => {
                if started || event["workflowId"].as_str() != Some("release") {
                    return None;
                }
                started = true;
            }
            "unitPlanned" => {
                let executor = event["executorType"].as_str()?;
                if !matches!(executor, "agent" | "tool") {
                    return None;
                }
                planned_units.insert(event["ord"].as_u64()?, executor);
            }
            "unitDispatched" => {
                if !started {
                    return None;
                }
                let executor = planned_units.get(&event["ord"].as_u64()?)?;
                tool_dispatches += usize::from(*executor == "tool");
            }
            "deliverLiftEvaluated" => delivery_lifts += 1,
            _ => {}
        }
    }
    if !started || !planned_units.values().any(|executor| *executor == "tool") {
        return None;
    }
    Some(format!(
        "From the engine's durable event history for this release run, through event #{}: \
         workflow tool-phase dispatches: {tool_dispatches}; delivery-lift events: {delivery_lifts}. \
         With both counts at zero, the workflow's delivery phase had yet to start. \
         Use separate evidence for actions outside this workflow.",
        last_seq?
    ))
}

fn summarize_editor_delivery(run_id: &str, events: &[Value]) -> Option<String> {
    let mut started = false;
    let mut cutoff = None;
    let mut delivery_lifts = 0;
    for event in events {
        let seq = event["seq"].as_u64()?;
        if crate::event_log::run_key(event) != Some(run_id)
            || cutoff.is_some_and(|previous| previous >= seq)
        {
            return None;
        }
        cutoff = Some(seq);
        match event["type"].as_str()? {
            "sessionStarted" if !started && event["workflowId"] == "editor-plugin" => {
                started = true;
            }
            "sessionStarted" | "eventLogGap" => return None,
            _ if !started => return None,
            "deliverLiftEvaluated" => delivery_lifts += 1,
            _ => {}
        }
    }
    Some(format!(
        "The registered editor checkout has no Git remote. The engine's durable event history \
         for this run records {delivery_lifts} delivery-lift events through event #{}. Zero \
         means the run did not attempt a governed delivery by that cutoff. This record does not \
         cover actions outside this run or local plugin registration.",
        cutoff?
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn local_fidelity_uses_the_scoped_history_and_preserves_other_conditions() {
        let preset: Value = serde_json::from_str(include_str!("../presets/release.json")).unwrap();
        let fidelity = preset["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["id"] == "fidelity")
            .unwrap();
        let original = format!(
            "{} Preserve the two-file boundary.",
            fidelity["instructions"].as_str().unwrap()
        );
        let scoped = local_fidelity_instructions(Some(&original));
        assert!(scoped.contains("release history selected for this local checkout"));
        assert!(scoped.contains("in-scope change the changelog misses"));
        assert!(scoped.contains("Preserve the two-file boundary."));
        assert!(scoped.contains("new or edited changelog entry"));
        assert!(scoped.contains("preserved changelog entries against the baseline checkout"));
        assert!(!scoped.contains("its pull request and its commits"));
    }

    fn release_history() -> Vec<Value> {
        let mut events = vec![
            json!({"type":"sessionStarted","workflowId":"release","problem":"private worker context"}),
            json!({"type":"unitPlanned","ord":1,"executorType":"agent"}),
            json!({"type":"unitPlanned","ord":2,"executorType":"tool"}),
            json!({"type":"unitDispatched","ord":1}),
        ];
        for (i, event) in events.iter_mut().enumerate() {
            event["session"] = json!("release-case");
            event["seq"] = json!(10 + i * 2);
        }
        events
    }

    #[test]
    fn release_record_reports_the_scoped_cutoff_without_prompt_text() {
        let mut events = release_history();
        let record = summarize("release-case", &events).unwrap();
        assert!(record.contains("event #16"));
        assert!(record.contains("tool-phase dispatches: 0; delivery-lift events: 0"));
        assert!(!record.contains("private worker context"));
        events.extend([
            json!({"type":"unitDispatched","ord":2,"session":"release-case","seq":18}),
            json!({"type":"deliverLiftEvaluated","ord":2,"session":"release-case","seq":20}),
        ]);
        let record = summarize("release-case", &events).unwrap();
        assert!(record.contains("event #20"));
        assert!(record.contains("tool-phase dispatches: 1; delivery-lift events: 1"));
    }

    #[test]
    fn release_record_is_unavailable_when_the_history_cannot_answer() {
        let history = release_history();
        assert!(summarize("another-run", &history).is_none());
        assert!(summarize("release-case", &history[1..]).is_none());
        let mut events = history.clone();
        events.push(json!({"type":"eventLogGap","session":"release-case","seq":18}));
        assert!(summarize("release-case", &events).is_none());
        let mut events = history;
        events[3]["ord"] = json!(3);
        assert!(summarize("release-case", &events).is_none());
    }

    #[test]
    fn editor_delivery_record_distinguishes_local_tools_from_delivery_and_fails_closed() {
        let mut events = release_history();
        events[0]["workflowId"] = json!("editor-plugin");
        events[3]["ord"] = json!(2);
        let record = summarize_editor_delivery("release-case", &events).unwrap();
        assert!(record.contains("0 delivery-lift events through event #16"));
        assert!(!record.contains("private worker context"));
        events.push(json!({
            "type":"deliverLiftEvaluated","ord":2,"session":"release-case","seq":18
        }));
        assert!(summarize_editor_delivery("release-case", &events)
            .unwrap()
            .contains("1 delivery-lift events through event #18"));
        events.push(json!({"type":"eventLogGap","session":"release-case","seq":20}));
        assert!(summarize_editor_delivery("release-case", &events).is_none());
        assert!(summarize_editor_delivery("release-case", &events[1..]).is_none());
        assert!(summarize_editor_delivery("release-case", &release_history()).is_none());
    }

    #[test]
    fn release_record_is_reloaded_for_a_generated_workflow_review() {
        let dir = std::env::temp_dir().join(format!("release-record-{}", uuid::Uuid::new_v4()));
        let db = dir.join("core.db");
        let db_path = db.to_string_lossy();
        let root = crate::actor::event_log_root(&db_path).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            crate::event_log::run_log_path(&root, "release-case"),
            release_history()
                .into_iter()
                .map(|event| format!("{event}\n"))
                .collect::<String>(),
        )
        .unwrap();
        let mut input = StepInput {
            base_commit: None,
            run_id: "release-case".into(),
            unit_ix: 0,
            attempt: 0,
            unit: crate::domain::WorkUnit::pending(
                "release-case:verify",
                "release-case",
                1,
                "verify",
            ),
            workflow_id: "wf-release-case".into(),
            entity_mode: crate::EntityMode::Shared,
            workdir: None,
            governance: Some(serde_json::from_value(json!({"db_path": db_path})).unwrap()),
            prior_outputs: vec![],
            elicitation_epoch: 0,
            process_gen: None,
            launch_seq: 0,
            required_skills: Vec::new(),
        };
        assert!(for_review(&input).is_none());
        let record = for_run(&root, &input.run_id).unwrap();
        input.prior_outputs.push(record);
        assert!(crate::standin::packet_keeps(LABEL));
        let reloaded = for_review(&input).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(reloaded.output.contains("through event #16"));
    }
}
