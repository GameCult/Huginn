//! One wake's record and what her records say of her (map 16.38). The drain writes one record per wake (`persona::carry`) and her
//! trace is the only place a line is decided, a failure counted or a wake remembered: what she last did, what she showed lately
//! and when she last woke are read back from the records (`history`), and kept nowhere else.
//!
//! A line is decided, for whoever asks (`decided`), when her trace holds a completed wake that held it.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

/// How many of her earlier projections freshness remembers, and how many of her records a packet reads.
const RECENT: usize = 5;
const RECORDS: usize = 50;

/// One wake taken as the Interpreter will put it: her record of it and her state after it. The seam `persona::put_applied` puts through;
/// nothing fills it until the Interpreter's deltas attach (P2).
#[allow(dead_code, reason = "the Interpreter's deltas attach here (P2): its first caller removes this allow")]
pub(crate) struct Taken {
    pub record: Value,
    pub state: Value,
}

/// The events her trace shows she has decided: every line a record that did not fail held (`held`, the room's event ids the drain
/// read for it), whether its sends went out or are still owed, and every line set aside (`set_aside`). A decision is made once, when
/// it is written; a send owed from it is delivered as recorded and the line is never decided again. The one reader of "was this
/// line decided", for the drain and the poll alike.
pub(crate) fn decided(records: &[Value]) -> BTreeSet<&str> {
    let mut done = BTreeSet::new();
    for record in records.iter().filter(|record| record.get("failed").is_none()) {
        done.extend(record["held"].as_array().into_iter().flatten().filter_map(Value::as_str));
        done.extend(record["set_aside"].as_array().into_iter().flatten().filter_map(|aside| aside["event"].as_str()));
    }
    done
}

/// How many records at the end of her trace are failures in a row, and when the last of them was made: what the poll backs off by.
pub(crate) fn failed_run(records: &[Value]) -> (u32, Option<DateTime<Utc>>) {
    let run = records.iter().rev().take_while(|record| record.get("failed").is_some()).count();
    let at = records.last().filter(|_| run > 0).and_then(|record| record["at"].as_str()).and_then(|at| DateTime::parse_from_rfc3339(at).ok()).map(|at| at.with_timezone(&Utc));
    (u32::try_from(run).unwrap_or(u32::MAX), at)
}

/// What her records say of her: her last turn's record, the ids her last projections selected, her last records and
/// when she last woke. The one reader, over a run's list or her trace. A failed turn is in her trace and not in her packet's
/// window: an outage that fails every wake for an hour must not push her real turns out of it, so only her last outcome may be
/// one.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Past {
    pub last_outcome: Option<Value>,
    pub recent: Vec<Vec<String>>,
    pub records: Vec<Value>,
    pub last_wake: Option<DateTime<Utc>>,
}

/// Whether `record` owes a send: a record that did not fail and still holds a send in `owed`. The one place that says so, for the drain, the
/// ack and the poll alike.
pub(crate) fn owes_send(record: &Value) -> bool {
    record.get("failed").is_none() && record["owed"].as_array().is_some_and(|owed| !owed.is_empty())
}

/// Whether any record of hers still owes a send.
pub(crate) fn owes(records: &[Value]) -> bool {
    records.iter().any(owes_send)
}

/// A real turn: a record that decided something. A failed turn decided nothing, and a record that only set lines aside is no turn. The one
/// definition, for what she is told of her last turn (`history`) and for what her trace holds untold (`untold`).
pub(crate) fn is_real(record: &Value) -> bool {
    record.get("failed").is_none() && record.get("set_aside").is_none()
}

/// What her trace holds that she has not been told, from whichever record holds it: each line set aside, each put refused and a failed
/// wake (once, whatever the number), as `{kind, ..}` rows. The one derivation of it. An item is told at her next real turn, once. Time is no
/// part of it: a record's place in her trace is `seq`, the length the trace had when it was appended. An item is untold while no real turn
/// has `seq` at or after its stamp; a set-aside line, a failed wake and a put refused have the stamp one past their record's own place.
fn untold(records: &[Value]) -> Vec<Value> {
    let last_start = records.iter().filter(|record| is_real(record)).filter_map(|record| record["seq"].as_u64()).max();
    let fresh = |stamp: Option<u64>| stamp.is_some_and(|made| last_start.is_none_or(|start| start < made));
    let after = |record: &Value| record["seq"].as_u64().map(|place| place + 1);
    let mut told = Vec::new();
    let mut failed = false;
    for record in records {
        if record.get("failed").is_some() {
            failed |= fresh(after(record));
            continue;
        }
        if fresh(after(record)) {
            told.extend(record["set_aside"].as_array().into_iter().flatten().map(|line| json!({ "kind": "set_aside", "room": line["room"], "sender": line["sender"], "text": line["text"] })));
            if record.get("put_refused").is_some() {
                told.push(json!({ "kind": "not_kept" }));
            }
        }
    }
    if failed {
        told.push(json!({ "kind": "failed" }));
    }
    told
}

/// Her `records`, oldest first, read.
pub(crate) fn history(records: &[Value]) -> Past {
    let selected = |record: &Value| record["selected"].as_array().map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>());
    let real: Vec<&Value> = records.iter().filter(|record| record.get("failed").is_none()).collect();
    let mut recent: Vec<Vec<String>> = real.iter().copied().filter_map(selected).collect();
    recent.drain(..recent.len().saturating_sub(RECENT));
    Past {
        last_outcome: {
            // What she is told of her last turn is her last real turn's record, whatever lies after it, with what her trace holds untold. When she
            // has had no real turn, what is untold is told alone.
            let untold = untold(records);
            match records.iter().rev().find(|record| is_real(record)).cloned() {
                Some(mut last) => {
                    if !untold.is_empty() {
                        last["untold"] = json!(untold);
                    }
                    Some(last)
                }
                None => (!untold.is_empty()).then(|| json!({ "untold": untold })),
            }
        },
        recent,
        records: real[real.len().saturating_sub(RECORDS)..].iter().map(|record| (*record).clone()).collect(),
        last_wake: last_wake(records),
    }
}

/// When she last woke: the last record that is no failure. A wake is a turn whose record carries a decision.
pub(crate) fn last_wake(records: &[Value]) -> Option<DateTime<Utc>> {
    records.iter().rev().find(|record| record.get("failed").is_none()).and_then(|record| record["at"].as_str()).and_then(|at| DateTime::parse_from_rfc3339(at).ok()).map(|at| at.with_timezone(&Utc))
}

#[cfg(test)]
mod tests;
