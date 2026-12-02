//! What her records say of her (map 16.38). Her trace is the only place a line is decided, a failure counted or a wake
//! remembered: each start appends one wake record (`persona::carry`), and her agent, her Interpreter and her sends append their
//! rows beside it. What she last showed and when she last woke are read back from the records (`history`), what she is told
//! from them (`outcome::told`), and none of it is kept anywhere else.
//!
//! Two kinds of row hold lines (`held`): a turn row, one per agent turn (`persona::drain`), and the wake record a start writes
//! when it closes. A line is decided, for whoever asks (`decided`), when a row that did not fail holds it, or a row set it aside.
//! Only the wake record is a wake (`is_wake`): wakes are what the poll, the window and her last-woke time count, turns are not.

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

/// Whether `record` is a wake record: the row a start writes when it closes, the only row that names its `rooms`. A turn row
/// holds lines too, and is no wake.
pub(crate) fn is_wake(record: &Value) -> bool {
    record["rooms"].is_array()
}

/// Whether `record` says it failed.
pub(crate) fn failed(record: &Value) -> bool {
    record.get("failed").is_some_and(|failed| !failed.is_null())
}

/// A wake that completed: a wake record that did not fail.
pub(crate) fn completed(record: &Value) -> bool {
    is_wake(record) && !failed(record)
}

/// The events her trace shows she has decided: every line a row that did not fail holds, turn row and wake record alike, and
/// every line set aside. A decision is made once, when it is written. The one reader of "was this line decided", for the drain
/// and the poll alike.
pub(crate) fn decided(records: &[Value]) -> BTreeSet<&str> {
    let mut done = BTreeSet::new();
    for record in records {
        if !failed(record) {
            done.extend(record["held"].as_array().into_iter().flatten().filter_map(Value::as_str));
        }
        done.extend(record["set_aside"].as_array().into_iter().flatten().filter_map(|aside| aside["event"].as_str()));
    }
    done
}

/// How many starts of hers failed in a row, and when the last was made: what the poll backs off by. A failed wake is one; so is
/// each day-cap hold row (`persona::drain` appends one per held start), none of them a strike. A completed wake ends the run. The day
/// cap resets at the UTC midnight, so a hold row dated before `now`'s day is no evidence of today and is not counted.
pub(crate) fn failed_run(records: &[Value], now: DateTime<Utc>) -> (u32, Option<DateTime<Utc>>) {
    let at_of = |record: &Value| record["at"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok()).map(|at| at.with_timezone(&Utc));
    let starts: Vec<&Value> = records.iter().filter(|record| is_wake(record) || (is_hold(record) && at_of(record).is_some_and(|at| at.date_naive() == now.date_naive()))).collect();
    let mut run = 0u32;
    for record in starts.iter().rev() {
        if is_hold(record) || failed(record) {
            run = run.saturating_add(1);
        } else {
            break;
        }
    }
    (run, starts.last().filter(|_| run > 0).and_then(|record| at_of(record)))
}

/// Whether `record` is the row a start appended because her agent had spent its day's cap (`persona::drain`).
pub(crate) fn is_hold(record: &Value) -> bool {
    record["held_by"] == DAY_CAP_HOLD
}

/// The `held_by` of the row a start writes when her agent has spent its day's cap and she is not woken (`persona::drain`).
pub(crate) const DAY_CAP_HOLD: &str = "day_cap";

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
    // A failed wake or a day-cap hold row is in her trace and not in her packet's window: an outage that fails every wake for an hour must not push
    // what she did out of it.
    let kept: Vec<&Value> = records.iter().filter(|record| !(is_wake(record) && failed(record)) && !is_hold(record)).collect();
    Past { told: outcome::told(records), recent, records: kept[kept.len().saturating_sub(RECORDS)..].iter().map(|record| (*record).clone()).collect(), last_wake: last_wake(records) }
}

/// When she last woke: her last completed wake.
pub(crate) fn last_wake(records: &[Value]) -> Option<DateTime<Utc>> {
    records.iter().rev().find(|record| completed(record)).and_then(|record| record["at"].as_str()).and_then(|at| DateTime::parse_from_rfc3339(at).ok()).map(|at| at.with_timezone(&Utc))
}

#[cfg(test)]
mod tests;
