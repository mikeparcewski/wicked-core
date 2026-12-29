//! Preserve review requirements for a project joined and left between dispatches.

use super::{member_id, ProjectMember, MEMBER_KIND_RUN, PROJECT_MEMBER};
use crate::assurance::review_policy;
use crate::domain::{put_nodes, AgentSession, SessionStatus};
use anyhow::{ensure, Context, Result};
use wicked_apps_core::{synthetic_symbol, FromNode, GraphStore, Node, NodeKind, AGENT_SESSION};
use wicked_estate_core::SymbolQuery;

/// The actor is the sole writer. Validate every affected session before opening the batch.
pub(super) fn persist(store: &mut dyn GraphStore, member: &ProjectMember, row: Node) -> Result<()> {
    let sessions = match member.member_kind.as_str() {
        MEMBER_KIND_RUN => store
            .get_node(&synthetic_symbol(AGENT_SESSION, &member.member_ref))?
            .into_iter()
            .collect(),
        "crew.repo" => {
            // repo_ref is metadata. GraphRead returns the whole kind without a page cursor.
            // Match registered IDs just as the policy reader does, including parked runs.
            let query = SymbolQuery {
                kinds: vec![NodeKind::Other(AGENT_SESSION.into())],
                ..Default::default()
            };
            let rows = store.find_symbols(&query)?;
            ensure!(
                rows.len() == store.count_symbols(&query)?,
                "incomplete session read"
            );
            rows
        }
        _ => return crate::domain::put_node(store, row),
    };
    ensure!(
        member.id == member_id(&member.project_id, &member.member_kind, &member.member_ref)
            && row.symbol == synthetic_symbol(PROJECT_MEMBER, &member.id)
            && row.name == member.id,
        "inconsistent membership identity"
    );
    let mut changes = Vec::new();
    for mut node in sessions {
        if member.member_kind == "crew.repo"
            && node.metadata.get("repo_ref").and_then(|v| v.as_str())
                != Some(member.member_ref.as_str())
        {
            continue;
        }
        let status = node
            .metadata
            .get("status")
            .context("missing session status")?;
        if matches!(
            serde_json::from_value(status.clone())?,
            SessionStatus::Completed | SessionStatus::Cancelled | SessionStatus::Failed
        ) {
            continue;
        }
        let mut run = AgentSession::from_node(&node)?;
        ensure!(
            node.symbol == synthetic_symbol(AGENT_SESSION, &run.id)
                && node.name == run.id
                && (member.member_kind != MEMBER_KIND_RUN || member.member_ref == run.id),
            "inconsistent session identity"
        );
        if !review_policy::observe_membership(store, &mut run, member)? {
            continue;
        }
        // Preserve unknown fields and avoid rewriting unrelated defaults on older sessions.
        let contract = &run.assurance;
        let snapshot = contract
            .review_snapshot
            .as_ref()
            .context("missing review policy")?;
        node.metadata
            .insert("review_snapshot".into(), serde_json::to_value(snapshot)?);
        if !contract.review_minimum.is_default() {
            if let Some(old) = node.metadata.get_mut("assurance") {
                old.as_object_mut().context("invalid assurance")?.insert(
                    "reviewMinimum".into(),
                    serde_json::to_value(contract.review_minimum)?,
                );
            } else {
                node.metadata
                    .insert("assurance".into(), serde_json::to_value(contract)?);
            }
        }
        changes.push(node);
    }
    changes.push(row);
    put_nodes(store, &changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::sessions_detail_fold_tests::session;
    use crate::assurance::ReviewMinimum;
    use crate::domain::{get_session, put_node};
    use crate::project::{attach_member, create_project, detach_member, list_members, MemberSpec};
    use wicked_apps_core::{open_store, GraphRead, ToNode};

    fn spec(project: &str, kind: &str, id: &str) -> MemberSpec {
        MemberSpec {
            project_id: project.into(),
            member_kind: kind.into(),
            member_ref: id.into(),
            meta: None,
            attached_by: "test".into(),
        }
    }

    #[test]
    fn pre_policy_run_retains_requirement_after_a_brief_attachment() -> Result<()> {
        let mut db = open_store(Some(":memory:"))?;
        let p = create_project(&mut db, "A", None, 1)?;
        review_policy::set(&mut db, Some(&p.id), true, 0, "admin")?;
        let mut row = session("old").to_node();
        row.metadata.remove("assurance");
        row.metadata.insert("opaque".into(), true.into());
        let key = row.symbol.clone();
        put_node(&mut db, row)?;
        let s = spec(&p.id, MEMBER_KIND_RUN, "old");
        let (member, _) = attach_member(&mut db, s.clone(), 2)?;
        let attached = db.get_node(&key)?.unwrap();
        review_policy::set(&mut db, Some(&p.id), false, 1, "admin")?;
        assert!(!attach_member(&mut db, s, 3)?.1);
        assert_eq!(db.get_node(&key)?.unwrap().metadata, attached.metadata);
        assert!(detach_member(&mut db, &p.id, &member.id, 4)?);
        let saved = db.get_node(&key)?.unwrap();
        assert_eq!(saved.metadata["opaque"], true);
        let mut run = AgentSession::from_node(&saved)?;
        review_policy::refresh(&db, &mut run)?;
        assert_eq!(run.assurance.review_minimum, ReviewMinimum::OtherAgent);
        Ok(())
    }

    #[test]
    fn repo_detach_samples_intervening_changes_only_for_matching_live_runs() -> Result<()> {
        let mut db = open_store(Some(":memory:"))?;
        let p = create_project(&mut db, "A", None, 1)?;
        for (id, repo, status) in [
            ("active", "r", SessionStatus::Executing),
            ("parked", "r", SessionStatus::AwaitingHuman),
            ("done", "r", SessionStatus::Completed),
            ("unrelated", "s", SessionStatus::Executing),
        ] {
            let mut run = session(id);
            run.status = status;
            run.repo_ref = Some(repo.into());
            let mut row = run.to_node();
            row.metadata.get_mut("assurance").unwrap()["opaque"] = true.into();
            put_node(&mut db, row)?;
        }
        let (m, _) = attach_member(&mut db, spec(&p.id, "crew.repo", "r"), 2)?;
        review_policy::set(&mut db, Some(&p.id), true, 0, "admin")?;
        review_policy::set(&mut db, Some(&p.id), false, 1, "admin")?;
        assert!(detach_member(&mut db, &p.id, &m.id, 3)?);
        for id in ["active", "parked"] {
            let row = db.get_node(&synthetic_symbol(AGENT_SESSION, id))?.unwrap();
            assert_eq!(row.metadata["assurance"]["opaque"], true);
            let run = AgentSession::from_node(&row)?;
            assert_eq!(run.assurance.review_minimum, ReviewMinimum::OtherAgent);
        }
        for id in ["done", "unrelated"] {
            let run = get_session(&db, id)?.unwrap();
            assert!(run.assurance.review_snapshot.is_none());
        }
        Ok(())
    }

    #[test]
    fn detached_interval_counts_only_if_another_binding_kept_the_project() -> Result<()> {
        let mut db = open_store(Some(":memory:"))?;
        let p = create_project(&mut db, "A", None, 1)?;
        for id in ["left", "filed", "launched"] {
            let mut run = session(id);
            run.repo_ref = Some("r".into());
            if id == "launched" {
                run.project_id = Some(p.id.clone());
            }
            put_node(&mut db, run.to_node())?;
        }
        attach_member(&mut db, spec(&p.id, MEMBER_KIND_RUN, "filed"), 2)?;
        let repo = spec(&p.id, "crew.repo", "r");
        let (m, _) = attach_member(&mut db, repo.clone(), 3)?;
        assert!(detach_member(&mut db, &p.id, &m.id, 4)?);
        review_policy::set(&mut db, Some(&p.id), true, 0, "admin")?;
        review_policy::set(&mut db, Some(&p.id), false, 1, "admin")?;
        attach_member(&mut db, repo, 5)?;
        for id in ["left", "filed", "launched"] {
            let run = get_session(&db, id)?.unwrap();
            assert_eq!(
                run.assurance.review_minimum == ReviewMinimum::OtherAgent,
                id != "left"
            );
        }
        Ok(())
    }

    #[test]
    fn unreadable_target_aborts_entire_repo_change_without_blocking_other_kinds() -> Result<()> {
        let mut db = open_store(Some(":memory:"))?;
        let p = create_project(&mut db, "A", None, 1)?;
        for id in ["ok", "broken"] {
            let mut row = session(id).to_node();
            row.metadata.insert("repo_ref".into(), "r".into());
            if id == "broken" {
                row.metadata.remove("id");
            }
            put_node(&mut db, row)?;
        }
        assert!(attach_member(&mut db, spec(&p.id, "crew.repo", "r"), 2).is_err());
        assert!(list_members(&db, &p.id)?.is_empty());
        let run = get_session(&db, "ok")?.unwrap();
        assert!(run.assurance.review_snapshot.is_none());
        assert!(attach_member(&mut db, spec(&p.id, "studio.chat", "r"), 3)?.1);
        Ok(())
    }
}
