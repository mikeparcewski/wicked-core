//! Public review settings on a disposable installation with no runnable agents.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use wicked_core::assurance::ReviewMinimumView;
use wicked_core::{Core, StepInput, StepOutput, StepRunner, TeamConfig};
use wicked_council::types::{Dispatcher, Vote};
use wicked_council::{AgenticCli, CouncilTask};

// Before test threads start, isolate the actor's home, sidecars, governance and bus.
#[ctor::ctor(unsafe)]
fn isolate() {
    let home = std::env::temp_dir().join(format!(
        "wicked-review-policy-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::env::set_var("HOME", &home);
    std::env::set_var("XDG_CONFIG_HOME", home.join("config"));
    std::env::set_var("WICKED_HOME", home.join("state"));
    std::env::set_var("WICKED_KUBECTL", home.join("absent-kubectl"));
    std::env::set_var("WICKED_GOV_ROOT", home.join("governance"));
    std::env::set_var("WICKED_MEMORY_EMBEDDER", "hash");
    for name in [
        "WICKED_K8S_CONTEXT",
        "WICKED_K8S_KUBECONFIG",
        "KUBECONFIG",
        "WICKED_BUS_DB",
        "WICKED_BUS_EXEC",
        "WICKED_ESTATE_DB",
        "WICKED_MEMORY_DB",
        "WICKED_KNOWLEDGE_DB",
    ] {
        std::env::remove_var(name);
    }
    wicked_apps_core::emit::hermetic_test_spool();
}

struct NoAgents;

impl Dispatcher for NoAgents {
    fn dispatch(&self, _: &AgenticCli, _: &CouncilTask) -> Option<Vote> {
        panic!("settings must never dispatch a vote")
    }
}

impl StepRunner for NoAgents {
    fn run_unit(&self, _: &StepInput) -> StepOutput {
        panic!("settings must never execute a unit")
    }
}

struct Fixture {
    dir: PathBuf,
    core: Core,
}

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "wicked-review-db-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&dir).unwrap();
        let core = Self::open(&dir);
        Self { dir, core }
    }

    fn open(dir: &Path) -> Core {
        Core::spawn_with_engine_team(
            dir.join("estate.db").to_str().unwrap(),
            Arc::new(NoAgents),
            Arc::new(NoAgents),
            TeamConfig::new(None, None),
        )
    }

    fn restart(&mut self) {
        assert!(self.core.shutdown(Duration::from_secs(10)));
        self.core = Self::open(&self.dir);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if self.core.shutdown(Duration::from_secs(10)) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

const ADMIN: &str = "fixture-admin";

fn view(required: bool, sequence: u32, effective_required: bool) -> ReviewMinimumView {
    ReviewMinimumView {
        required,
        sequence,
        effective_required,
    }
}

#[test]
fn approval_defaults_on_and_is_separate_from_the_non_waivable_minimum() -> anyhow::Result<()> {
    let mut f = Fixture::new();
    let approval = f.core.delivery_approval()?;
    assert!(approval.required);
    assert_eq!(approval.sequence, 0);
    assert!(f.core.set_delivery_approval(false, 0, " ").is_err());
    f.core.set_review_minimum(true, 0, ADMIN, None)?;
    let bypass = f.core.set_delivery_approval(false, 0, ADMIN)?;
    assert!(!bypass.required);
    assert_eq!(bypass.sequence, 1);
    assert!(f.core.set_delivery_approval(false, 0, ADMIN).is_err());
    f.restart();
    assert_eq!(f.core.delivery_approval()?, bypass);
    assert!(f.core.review_minimum(None)?.effective_required);
    assert!(f.core.set_delivery_approval(true, 1, ADMIN)?.required);
    Ok(())
}

#[test]
fn a_project_setting_is_local_and_the_installation_floor_survives_restart() -> anyhow::Result<()> {
    let mut f = Fixture::new();
    let p = f.core.project_create("Guide", None)?;
    let q = f.core.project_create("Other", None)?;
    let scope = Some(p.id.as_str());
    assert_eq!(f.core.review_minimum(None)?, view(false, 0, false));
    assert_eq!(f.core.review_minimum(scope)?, view(false, 0, false));
    let on = f.core.set_review_minimum(true, 0, ADMIN, scope)?;
    assert_eq!(on, view(true, 1, true));
    assert_eq!(f.core.review_minimum(Some(&q.id))?, view(false, 0, false));
    assert_eq!(f.core.set_review_minimum(true, 0, ADMIN, None)?, on);
    let inherited = f.core.set_review_minimum(false, 1, ADMIN, scope)?;
    assert_eq!(inherited, view(false, 2, true));
    assert_eq!(f.core.review_minimum(Some(&q.id))?, view(false, 0, true));

    f.restart();
    assert_eq!(f.core.review_minimum(None)?, on);
    assert_eq!(f.core.review_minimum(scope)?, inherited);
    let wire = serde_json::to_value(inherited)?;
    assert_eq!(
        wire,
        serde_json::json!({"required":false, "sequence":2, "effectiveRequired":true})
    );
    assert_eq!(
        serde_json::from_value::<ReviewMinimumView>(wire)?,
        inherited
    );
    f.core.set_review_minimum(false, 1, ADMIN, None)?;
    assert_eq!(f.core.review_minimum(scope)?, view(false, 2, false));
    Ok(())
}

#[test]
fn stale_edits_including_replays_cannot_replace_newer_settings() -> anyhow::Result<()> {
    let f = Fixture::new();
    let p = f.core.project_create("Review", None)?;
    for scope in [Some(p.id.as_str()), None] {
        let on = f.core.set_review_minimum(true, 0, ADMIN, scope)?;
        assert_eq!(f.core.set_review_minimum(true, 1, ADMIN, scope)?, on);
        for required in [false, true] {
            let error = f
                .core
                .set_review_minimum(required, 0, ADMIN, scope)
                .unwrap_err();
            assert!(
                error.to_string().starts_with("REVIEW_POLICY_STALE"),
                "{error}"
            );
            assert_eq!(f.core.review_minimum(scope)?, on);
        }
    }
    Ok(())
}

#[test]
fn archived_project_retains_its_protection_without_edits() -> anyhow::Result<()> {
    let f = Fixture::new();
    let p = f.core.project_create("Archived", None)?;
    f.core.set_review_minimum(true, 0, ADMIN, Some(&p.id))?;
    f.core.project_update(
        &p.id,
        wicked_core::ProjectPatch {
            name: None,
            description: None,
            status: Some(wicked_core::ProjectStatus::Archived),
        },
    )?;
    let refusal = f
        .core
        .set_review_minimum(false, 1, ADMIN, Some(&p.id))
        .unwrap_err();
    assert!(refusal.to_string().starts_with("REVIEW_PROJECT_ARCHIVED"));
    assert_eq!(f.core.review_minimum(Some(&p.id))?, view(true, 1, true));
    Ok(())
}

#[test]
fn unknown_projects_and_empty_actors_never_write() -> anyhow::Result<()> {
    let f = Fixture::new();
    let p = f.core.project_create("Guide", None)?;
    for unknown in ["", "proj_missing"] {
        assert!(f.core.review_minimum(Some(unknown)).is_err());
        assert!(f
            .core
            .set_review_minimum(true, 0, ADMIN, Some(unknown))
            .is_err());
    }
    for scope in [None, Some(p.id.as_str())] {
        for actor in ["", " "] {
            assert!(f.core.set_review_minimum(true, 0, actor, scope).is_err());
        }
        assert_eq!(f.core.review_minimum(scope)?, view(false, 0, false));
    }
    Ok(())
}
