//! The strongest review requirement observed during a job.
//!
//! Start with `strongest` and save the result. Before each later decision, combine
//! the saved minimum with the current one using `strengthen` and retain the result.
//! Only a missing setting may default. A failed read or parse must remain an error.

use super::review::ReviewMethod;
use serde::{Deserialize, Serialize};

/// Declaration order is policy order. An independent agent outranks a different
/// model on the same agent, even when the independent agent uses the writer's model.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", try_from = "String")]
pub enum ReviewMinimum {
    #[default]
    NoExtraRequirement,
    FreshSession,
    DifferentModel,
    OtherAgent,
}

// Require a scalar string. Serde's ordinary unit-enum reader also accepts a
// single-key object such as `{"no_extra_requirement": null}`.
impl TryFrom<String> for ReviewMinimum {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "no_extra_requirement" => Ok(Self::NoExtraRequirement),
            "fresh_session" => Ok(Self::FreshSession),
            "different_model" => Ok(Self::DifferentModel),
            "other_agent" => Ok(Self::OtherAgent),
            _ => {
                Err("expected no_extra_requirement, fresh_session, different_model or other_agent")
            }
        }
    }
}

impl ReviewMinimum {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::NoExtraRequirement
    }

    pub fn strongest(org: Self, project: Self, job: Self) -> Self {
        org.max(project).max(job)
    }

    /// Keep every increase for the rest of this job, including across retries.
    #[must_use]
    pub fn strengthen(self, current: Self) -> Self {
        self.max(current)
    }

    /// Compare the observed method of an already established PASS. The caller
    /// still checks the verdict, output identity, required reviewers and rules.
    pub fn allows(self, method: ReviewMethod) -> bool {
        let observed = match method {
            ReviewMethod::Unverified => Self::NoExtraRequirement,
            ReviewMethod::FreshSession => Self::FreshSession,
            ReviewMethod::DifferentModel => Self::DifferentModel,
            ReviewMethod::OtherAgent => Self::OtherAgent,
        };
        observed >= self
    }
}

#[cfg(test)]
mod tests {
    use super::ReviewMethod;
    use super::ReviewMinimum::{self, *};

    const LEVELS: [ReviewMinimum; 4] =
        [NoExtraRequirement, FreshSession, DifferentModel, OtherAgent];

    #[test]
    fn strongest_wins_in_every_scope() {
        for (i, org) in LEVELS.into_iter().enumerate() {
            for (j, project) in LEVELS.into_iter().enumerate() {
                for (k, job) in LEVELS.into_iter().enumerate() {
                    let current = ReviewMinimum::strongest(org, project, job);
                    assert_eq!(current, LEVELS[i.max(j).max(k)]);
                    for (l, saved) in LEVELS.into_iter().enumerate() {
                        assert_eq!(saved.strengthen(current), LEVELS[i.max(j).max(k).max(l)]);
                    }
                }
            }
        }
    }

    #[test]
    fn later_increase_survives_restart_and_relaxation_for_this_job_only() {
        let started =
            ReviewMinimum::strongest(NoExtraRequirement, FreshSession, NoExtraRequirement);
        let raised = started.strengthen(DifferentModel);
        let bytes = serde_json::to_vec(&raised).unwrap();
        let resumed: ReviewMinimum = serde_json::from_slice(&bytes).unwrap();
        let now = ReviewMinimum::strongest(NoExtraRequirement, NoExtraRequirement, FreshSession);
        assert_eq!(resumed.strengthen(now), DifferentModel);
        assert_eq!(now, FreshSession);
    }

    #[test]
    fn only_the_default_accepts_an_unverified_pass() {
        for (floor, expected) in [
            (NoExtraRequirement, [true, true, true, true]),
            (FreshSession, [false, true, true, true]),
            (DifferentModel, [false, false, true, true]),
            (OtherAgent, [false, false, false, true]),
        ] {
            let actual = [
                floor.allows(ReviewMethod::Unverified),
                floor.allows(ReviewMethod::FreshSession),
                floor.allows(ReviewMethod::DifferentModel),
                floor.allows(ReviewMethod::OtherAgent),
            ];
            assert_eq!(actual, expected, "{floor:?}");
        }
    }

    #[test]
    fn round_trip_preserves_exact_wire_names() {
        assert_eq!(ReviewMinimum::default(), NoExtraRequirement);
        for (level, name) in [
            (NoExtraRequirement, "no_extra_requirement"),
            (FreshSession, "fresh_session"),
            (DifferentModel, "different_model"),
            (OtherAgent, "other_agent"),
        ] {
            let value = serde_json::to_value(level).unwrap();
            assert_eq!(value, name);
            assert_eq!(
                serde_json::from_value::<ReviewMinimum>(value).unwrap(),
                level
            );
        }
    }

    #[test]
    fn malformed_settings_never_default() {
        #[derive(serde::Deserialize)]
        struct Settings {
            #[serde(default)]
            minimum: ReviewMinimum,
        }

        let empty: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(empty.minimum, NoExtraRequirement);
        for bad in [
            "null",
            "false",
            "0",
            r#""""#,
            r#""unverified""#,
            r#""OtherAgent""#,
            r#""fresh_session ""#,
            r#"["other_agent"]"#,
            r#"{"no_extra_requirement":null}"#,
        ] {
            let input = format!(r#"{{"minimum":{bad}}}"#);
            assert!(serde_json::from_str::<Settings>(&input).is_err(), "{bad}");
        }
    }
}
