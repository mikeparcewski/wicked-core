//! Optional identity from a single wrapped Claude response. Never fall back to a
//! requested model, the init frame, the provider cache, or the answer's wording.
use super::LaunchReceipt;
use crate::workflow::{PhaseRole, StepInput, StepOutput, StepStatus};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use uuid::Uuid;

/// Exact family + major + minor. Dated builds of one release are the same model.
/// Unknown spellings (including aliases and major-only selectors) prove nothing.
pub(crate) fn release_name(id: &str) -> Option<&str> {
    let mut parts = id.strip_prefix("claude-")?.split('-');
    if !matches!(parts.next()?, "opus" | "sonnet" | "haiku") {
        return None;
    }
    for zero_ok in [false, true] {
        let n = parts.next()?;
        if !(1..=2).contains(&n.len())
            || !n.bytes().all(|b| b.is_ascii_digit())
            || n.starts_with('0') && !(zero_ok && n == "0")
        {
            return None;
        }
    }
    let Some(date) = parts.next() else {
        return Some(id);
    };
    if parts.next().is_some() || date.len() != 8 || !date.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: u32 = date[..4].parse().ok()?;
    let day: u32 = date[6..].parse().ok()?;
    let last = match &date[4..6] {
        "02" if year.is_multiple_of(4) => 29,
        "02" => 28,
        "04" | "06" | "09" | "11" => 30,
        "01" | "03" | "05" | "07" | "08" | "10" | "12" => 31,
        _ => return None,
    };
    ((2023..2100).contains(&year) && (1..=last).contains(&day)).then(|| &id[..id.len() - 9])
}

/// Supply *every* relevant author, including an explicit None for unknowns.
/// The caller must separately establish eligibility, scope, role and independence.
pub(crate) fn different_confirmed<'a>(
    reviewer: Option<&str>,
    authors: impl IntoIterator<Item = Option<&'a str>>,
) -> bool {
    let Some(review) = reviewer.and_then(release_name) else {
        return false;
    };
    let mut authors = authors.into_iter().peekable();
    authors.peek().is_some()
        && authors.all(|id| {
            id.and_then(release_name)
                .is_some_and(|author| author != review)
        })
}

#[derive(Default)]
pub(crate) struct Stream {
    session: Option<Uuid>,
    model: Option<String>,
    messages: BTreeSet<String>,
    answer: Option<[u8; 32]>,
    complete: bool,
    invalid: bool,
}

fn hash(s: &str) -> [u8; 32] {
    Sha256::digest(s.as_bytes()).into()
}

impl Stream {
    /// Consume the adapter's already parsed frames. One ambiguous frame invalidates
    /// the observation for the entire launch, without changing the CLI outcome.
    pub(crate) fn observe(&mut self, parsed: Option<&Value>) {
        if !self.invalid {
            self.invalid = self.complete || parsed.and_then(|v| self.accept(v)).is_none();
        }
    }

    fn accept(&mut self, v: &Value) -> Option<()> {
        let sid = Uuid::parse_str(v.get("session_id")?.as_str()?).ok()?;
        if sid.is_nil()
            || self.session.is_some_and(|prior| prior != sid)
            || !v["parent_tool_use_id"].is_null()
            || !v["error"].is_null()
        {
            return None;
        }
        let kind = v.get("type")?.as_str()?;
        if self.session.is_none() {
            if kind != "system" || v["subtype"] != "init" {
                return None;
            }
            self.session = Some(sid);
            return Some(());
        }
        match kind {
            "system" if v["subtype"] == "vcs_state_changed" => Some(()),
            "user" if self.answer.is_none() => Some(()),
            "assistant" if self.answer.is_none() => {
                let m = v.get("message")?;
                let id = m.get("id")?.as_str()?;
                let model = m.get("model")?.as_str()?;
                release_name(model)?;
                if !v.get("parent_tool_use_id")?.is_null()
                    || m["role"] != "assistant"
                    || m["type"] != "message"
                    || !m["error"].is_null()
                    || !id.starts_with("msg_")
                    || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    || !(5..=128).contains(&id.len())
                    || self.messages.len() >= 256
                    || !self.messages.insert(id.to_owned())
                    || self.model.as_deref().is_some_and(|prior| prior != model)
                {
                    return None;
                }
                self.model.get_or_insert_with(|| model.to_owned());
                let [block] = m.get("content")?.as_array()?.as_slice() else {
                    return None;
                };
                match block.get("type")?.as_str()? {
                    "tool_use" => {
                        let name = block.get("name")?.as_str()?;
                        (!matches!(name, "" | "Task" | "Agent")).then_some(())
                    }
                    "text" => {
                        let text = block.get("text")?.as_str()?;
                        self.answer = Some(hash(text));
                        (!text.trim().is_empty()).then_some(())
                    }
                    _ => None,
                }
            }
            "result" => {
                let model = self.model.as_deref()?;
                let usage = v.get("modelUsage")?.as_object()?;
                let entry = usage.get(model)?;
                self.complete = v["subtype"] == "success"
                    && v["is_error"] == false
                    && v["terminal_reason"] == "completed"
                    && v["stop_reason"] == "end_turn"
                    && v["subagent_stats"]["spawned"].as_u64()? == 0
                    && v["num_turns"].as_u64()? == self.messages.len() as u64
                    && usage.len() == 1
                    && entry["canonicalModel"] == model
                    && entry["provider"] == "firstParty"
                    && entry["outputTokens"].as_u64()? > 0
                    && self.answer? == hash(v["result"].as_str()?);
                self.complete.then_some(())
            }
            _ => None,
        }
    }

    /// No transcript, session or message id goes into the persisted evidence.
    pub(crate) fn launch(&self, input: &StepInput, expected: Option<&str>) -> Option<Launch> {
        if self.invalid || !self.complete {
            return None;
        }
        if let Some(id) = expected {
            if Uuid::parse_str(id).ok()? != self.session? {
                return None;
            }
        }
        Some(Launch {
            key: key(input)?,
            model: self.model.clone()?,
            answer: self.answer?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Key {
    run: String,
    unit: String,
    ord: u32,
    index: usize,
    attempt: u32,
    generation: Uuid,
    sequence: u64,
}

fn key(input: &StepInput) -> Option<Key> {
    let u = &input.unit;
    let generation = input.process_gen?;
    if generation.is_nil()
        || input.launch_seq == 0
        || input.run_id != u.session_id
        || input.run_id.is_empty()
        || u.id.is_empty()
        || wicked_apps_core::spawn::seat_id::family(u.assigned_cli.as_deref()?) != "claude"
        || u.tool_cmd.is_some()
        || u.parent_run_id.is_some()
        || u.member_step.is_some()
        || u.qe_review_session.is_some()
        || crate::execute_wrapped::is_engine_internal(u)
        // A guarded report can supply review material without writing the tree.
        // Measure this answer only. Review credit stays in assurance::review.
        || !(u.role == PhaseRole::Evaluator
            || crate::pipeline::authors_by_dispatch(u)
            || (u.phase_id().is_some()
                && crate::pipeline::is_report_gatherer(u)
                && crate::pipeline::is_guarded_read_step(u)))
    {
        return None;
    }
    Some(Key {
        run: input.run_id.clone(),
        unit: u.id.clone(),
        ord: u.ord,
        index: input.unit_ix,
        attempt: input.attempt,
        generation,
        sequence: input.launch_seq,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Launch {
    key: Key,
    model: String,
    answer: [u8; 32],
}

/// A single current launch, its actual seat and the complete answer returned by
/// the same attempt. The bounded reader appends one newline per text block.
pub(crate) fn executed(
    receipts: &[LaunchReceipt],
    input: &StepInput,
    output: &StepOutput,
) -> Option<String> {
    let [receipt] = receipts else { return None };
    let launch = receipt.model.as_ref()?;
    (launch.key == key(input)?
        && input.unit.assigned_cli.as_ref()? == &receipt.seat
        && input.run_id == output.run_id
        && input.unit_ix == output.unit_ix
        && input.attempt == output.attempt
        && output.status == StepStatus::Ok
        && hash(output.output.strip_suffix('\n')?) == launch.answer)
        .then(|| launch.model.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_complete_releases_against_every_known_author() {
        let a = Some("claude-sonnet-4-5");
        let b = Some("claude-sonnet-4-5-20250929");
        let c = Some("claude-opus-4-5-20251101");
        let d = Some("claude-sonnet-4-6");
        assert!(different_confirmed(c, [a, b]));
        assert!(different_confirmed(d, [a]));
        assert!(!different_confirmed(a, [b]));
        assert!(!different_confirmed(b, [a]));
        assert!(!different_confirmed(
            b,
            [Some("claude-sonnet-4-5-20251220")]
        ));
        assert!(!different_confirmed(c, [a, None]));
        assert!(!different_confirmed(c, [a, c]));
        assert!(!different_confirmed(None, [a]));
        assert!(!different_confirmed(c, []));
        for bad in [
            "sonnet",
            "claude-sonnet-4",
            "claude-sonnet-latest",
            "claude-sonnet-04-5",
            "claude-sonnet-4-5-20250229",
            "claude-sonnet-4-5-20250000",
            "claude-sonnet-4-5-20250929-context",
            "codex-5-3",
            " claude-sonnet-4-5",
        ] {
            assert!(!different_confirmed(Some(bad), [c]));
            assert!(!different_confirmed(c, [Some(bad)]));
        }
    }
}
