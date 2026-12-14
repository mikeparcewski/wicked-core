//! How a failed write to the team store is classified (crew#2155, wicked-estate#764).
//!
//! The team-store queues (the emit drain and the QE ingest worker) decide per failure whether to WAIT (the store is away or not
//! taking writes: no poison attempt), COUNT a repeatable timeout (bounded, so one heavy statement cannot stall the queue
//! forever), or SPEND an attempt (the store answered and refused THIS entry). That decision is structural: it reads the
//! `ErrorKind` wicked-estate attaches to every Postgres store error (carried through our `store write failed: ...` reasons as the
//! anchored `[estate:kind=<kind> sqlstate=<XXXXX>]` tag), never the human text, which is localized and changes.

use wicked_estate_core::ErrorKind;

/// What the queue does with a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureClass {
    /// The store is away or not accepting writes now (read-only interval, connection loss, serialization conflict, deadlock): wait and
    /// retry; spends no attempt.
    Outage,
    /// A statement timeout: counts toward a bound of its own ([`TIMEOUTS_PER_ATTEMPT`]) and the entry goes to the back of the queue.
    Timeout,
    /// The store answered and refused the entry (constraint/data, not found, anything else, or no tag at all: our own deterministic
    /// refusals such as a hash mismatch): spends an attempt.
    Refused,
}

/// Consecutive timeouts of one entry that count as ONE poison attempt.
pub const TIMEOUTS_PER_ATTEMPT: u64 = 3;

/// The kind a failure text carries: the estate tag, wherever our own `store ... failed: ` prefix put it. `None` when untagged.
pub fn kind_of(text: &str) -> Option<ErrorKind> {
    let at = text.find("[estate:kind=")?;
    ErrorKind::from_message(&text[at..]).map(|(k, _)| k)
}

/// Classify a failure text (see the module doc).
pub fn classify(text: &str) -> FailureClass {
    match kind_of(text) {
        Some(
            ErrorKind::ReadOnly
            | ErrorKind::Connection
            | ErrorKind::Serialization
            | ErrorKind::Deadlock,
        ) => FailureClass::Outage,
        Some(ErrorKind::Timeout) => FailureClass::Timeout,
        // Constraint, NotFound, Other, a kind a later estate adds, or no tag: the store answered, or it is our own refusal.
        _ => FailureClass::Refused,
    }
}

/// Record one timeout on a queue record (`timeouts` field) and say whether it now spends a poison attempt: every
/// [`TIMEOUTS_PER_ATTEMPT`]th consecutive timeout does. A success or any non-timeout failure resets the count (caller removes the field).
pub fn count_timeout(record: &mut serde_json::Value) -> bool {
    let n = record.get("timeouts").and_then(|t| t.as_u64()).unwrap_or(0) + 1;
    record["timeouts"] = serde_json::json!(n);
    // `is_multiple_of` is newer than this crate's rust-version.
    #[allow(clippy::manual_is_multiple_of)]
    let spend = n % TIMEOUTS_PER_ATTEMPT == 0;
    spend
}

#[cfg(test)]
mod tests {
    use super::*;
    use wicked_estate_core::Error;

    fn failed(kind: ErrorKind, state: Option<&str>, text: &str) -> String {
        format!(
            "store write failed: {}",
            Error::storage_classified(kind, state, text)
        )
    }

    /// One typed error per kind: the action follows the KIND, whatever the human text says (even localized).
    #[test]
    fn the_action_follows_the_kind_not_the_text() {
        for (kind, state, want) in [
            (ErrorKind::ReadOnly, Some("25006"), FailureClass::Outage),
            (ErrorKind::Connection, Some("08006"), FailureClass::Outage),
            (ErrorKind::Connection, None, FailureClass::Outage),
            (
                ErrorKind::Serialization,
                Some("40001"),
                FailureClass::Outage,
            ),
            (ErrorKind::Deadlock, Some("40P01"), FailureClass::Outage),
            (ErrorKind::Timeout, Some("57014"), FailureClass::Timeout),
            (ErrorKind::Constraint, Some("23505"), FailureClass::Refused),
            (ErrorKind::NotFound, None, FailureClass::Refused),
            (ErrorKind::Other, None, FailureClass::Refused),
        ] {
            // The human text is deliberately unrelated to the kind (a translation, a rewording).
            assert_eq!(
                classify(&failed(
                    kind,
                    state,
                    "transaction en lecture seule: ecriture refusee"
                )),
                want,
                "{kind:?}"
            );
        }
        // The reverse: text that LOOKS like an outage but carries a refusing kind stays a refusal.
        assert_eq!(
            classify(&failed(
                ErrorKind::Constraint,
                Some("23505"),
                "connection read-only timed out"
            )),
            FailureClass::Refused
        );
    }

    /// Untagged failures are our own deterministic refusals (a hash mismatch, a size cap) and spend an attempt.
    #[test]
    fn an_untagged_failure_is_a_refusal() {
        assert_eq!(
            classify("a different record already holds this id (hash mismatch): not ingested"),
            FailureClass::Refused
        );
        assert_eq!(
            classify("store write failed: something"),
            FailureClass::Refused
        );
        assert_eq!(kind_of("x [estate:kind=bogus sqlstate=-] y"), None);
    }

    /// A repeatable timeout is bounded: every third consecutive one spends an attempt.
    #[test]
    fn every_third_timeout_spends_an_attempt() {
        let mut rec = serde_json::json!({"root": "r"});
        let spent: Vec<bool> = (0..7).map(|_| count_timeout(&mut rec)).collect();
        assert_eq!(spent, vec![false, false, true, false, false, true, false]);
        assert_eq!(rec["timeouts"], 7);
    }
}
