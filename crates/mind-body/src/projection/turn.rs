//! What her records say of her (map 16.38). Her trace is the only place a line is decided, a failure counted or a wake
//! remembered: each start appends one wake record (`persona::carry`), and her agent, her Interpreter and her sends append their
//! rows beside it. What she last showed and when she last woke are read back from the records (`history`), what she is told
//! from them (`outcome::told`), and none of it is kept anywhere else.
//!
//! A wake record is the row that holds lines (`held`). A line is decided, for whoever asks (`decided`), when a wake record that
//! did not fail holds it, or a row set it aside.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use eureka_pipeline::Slug;
use serde_json::Value;

use super::commit::{Deltas, Heard};
use super::outcome;

/// How many of her earlier projections freshness remembers, and how many of her rows a packet reads.
const RECENT: usize = 5;
const RECORDS: usize = 200;

/// One wake taken as the Interpreter's deltas will put it: the deltas, what the wake heard and whose state it is. The seam
/// `persona::put_applied` puts through: on a stale put it applies the same deltas to her state as it then stands.
pub(crate) struct Taken<'a> {
    pub deltas: &'a Deltas,
    pub heard: &'a Heard,
    pub instance: &'a Slug,
}

/// Whether `record` is a wake record: the one row a start writes for the lines it held.
pub(crate) fn is_wake(record: &Value) -> bool {
    record["held"].is_array()
}

/// Whether `record` says it failed.
pub(crate) fn failed(record: &Value) -> bool {
    record.get("failed").is_some_and(|failed| !failed.is_null())
}

/// A wake that completed: a wake record that did not fail.
pub(crate) fn completed(record: &Value) -> bool {
    is_wake(record) && !failed(record)
}

/// The events her trace shows she has decided: every line a completed wake held and every line set aside. A decision is made
/// once, when it is written. The one reader of "was this line decided", for the drain and the poll alike.
pub(crate) fn decided(records: &[Value]) -> BTreeSet<&str> {
    let mut done = BTreeSet::new();
    for record in records {
        if completed(record) {
            done.extend(record["held"].as_array().into_iter().flatten().filter_map(Value::as_str));
        }
        done.extend(record["set_aside"].as_array().into_iter().flatten().filter_map(|aside| aside["event"].as_str()));
    }
    done
}

/// How many of her last wake records failed in a row, and when the last of them was made: what the poll backs off by.
pub(crate) fn failed_run(records: &[Value]) -> (u32, Option<DateTime<Utc>>) {
    let wakes: Vec<&Value> = records.iter().filter(|record| is_wake(record)).collect();
    let run = wakes.iter().rev().take_while(|record| failed(record)).count();
    let at = wakes.last().filter(|_| run > 0).and_then(|record| record["at"].as_str()).and_then(|at| DateTime::parse_from_rfc3339(at).ok()).map(|at| at.with_timezone(&Utc));
    (u32::try_from(run).unwrap_or(u32::MAX), at)
}

/// The `held_by` of the row a start writes when her agent has spent its day's cap and she is not woken (`persona::drain`).
pub(crate) const DAY_CAP_HOLD: &str = "day_cap";

/// When her trace says the day cap holds her until: the `until` of her newest `DAY_CAP_HOLD` row. The one reader, for the drain (one row
/// a day) and the poll (she is not started while it lies ahead).
pub(crate) fn day_held_until(records: &[Value]) -> Option<DateTime<Utc>> {
    let row = records.iter().rev().find(|record| record["held_by"] == DAY_CAP_HOLD)?;
    DateTime::parse_from_rfc3339(row["until"].as_str()?).ok().map(|until| until.with_timezone(&Utc))
}

/// What her records say of her: what she is to be told (`outcome::told`), the ids her last projections selected, her last rows
/// and when she last woke. The one reader, over a run's list or her trace.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Past {
    pub told: Vec<Value>,
    pub recent: Vec<Vec<String>>,
    pub records: Vec<Value>,
    pub last_wake: Option<DateTime<Utc>>,
}

/// Her `records`, oldest first, read.
pub(crate) fn history(records: &[Value]) -> Past {
    let selected = |record: &Value| record["selected"].as_array().map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>());
    let mut recent: Vec<Vec<String>> = records.iter().filter(|record| completed(record)).filter_map(selected).collect();
    recent.drain(..recent.len().saturating_sub(RECENT));
    // A failed wake is in her trace and not in her packet's window: an outage that fails every wake for an hour must not push
    // what she did out of it.
    let kept: Vec<&Value> = records.iter().filter(|record| !(is_wake(record) && failed(record))).collect();
    Past { told: outcome::told(records), recent, records: kept[kept.len().saturating_sub(RECORDS)..].iter().map(|record| (*record).clone()).collect(), last_wake: last_wake(records) }
}

/// When she last woke: her last completed wake.
pub(crate) fn last_wake(records: &[Value]) -> Option<DateTime<Utc>> {
    records.iter().rev().find(|record| completed(record)).and_then(|record| record["at"].as_str()).and_then(|at| DateTime::parse_from_rfc3339(at).ok()).map(|at| at.with_timezone(&Utc))
}

#[cfg(test)]
mod tests;
