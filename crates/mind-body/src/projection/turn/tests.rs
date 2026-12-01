use chrono::Duration;
use serde_json::{Value, json};

use super::*;

fn at(minute: i64) -> String {
    (chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap() + Duration::minutes(minute)).to_rfc3339()
}

fn wake(seq: u64, ids: &[&str]) -> Value {
    json!({ "held": [format!("$e{seq}")], "selected": ids, "at": at(seq as i64), "seq": seq, "began": seq, "status": "completed" })
}

#[test]
fn t_l1_history_from_records() {
    let mut records: Vec<Value> = (0..7).map(|at| wake(at, &[&format!("m{at}")])).collect();
    assert_eq!(history(&[]), Past::default());
    let past = history(&records);
    assert_eq!(past.recent, [["m2"], ["m3"], ["m4"], ["m5"], ["m6"]], "the last five selections, oldest first");
    assert_eq!(past.last_wake.map(|wake| wake.to_rfc3339()), Some(at(6)));
    records.push(json!({ "held": ["$e7"], "failed": "Overloaded", "selected": ["m7"], "at": at(7), "seq": 7 }));
    let past = history(&records);
    assert_eq!(past.last_wake.map(|wake| wake.to_rfc3339()), Some(at(6)), "a failed wake is no wake");
    assert_eq!(past.recent.last(), Some(&vec!["m6".to_owned()]), "what a failed wake selected is not remembered");
    assert_eq!(past.told, [records[7].clone()], "the failed wake is told");
    let long: Vec<Value> = (0..260).map(|at| wake(at, &[])).collect();
    assert_eq!(history(&long).records.len(), 200);
    assert_eq!(history(&long).records[0]["at"], json!(at(60)), "her last rows, oldest first");
}

/// An outage that fails every wake is in her trace and not in her packet's window, and the run of failures is what the poll
/// backs off by. (Soul s4 outage-rewake-floods-records.) Her agent's rows between wakes are no wakes and break no run.
#[test]
fn t_l2_failed_records_never_push_her_real_turns_out_of_the_window() {
    let failed = |n: u64| json!({ "held": [], "failed": "the connector did not answer: unavailable", "outage": true, "at": format!("2026-11-27T11:{:02}:00Z", n % 60), "seq": n + 3 });
    let mut records: Vec<Value> = (0..3).map(|n| wake(n, &[&format!("m{n}")])).collect();
    records.extend((0..200).map(failed));
    records.push(json!({ "agent": "receipt", "seq": 203, "receipt": { "tool": "say", "status": "ok" } }));
    let past = history(&records);
    assert_eq!(past.records.len(), 4, "the window holds her wakes and her agent's row, and no failure");
    assert_eq!(past.recent.len(), 3);
    assert_eq!(failed_run(&records).0, 200);
    assert_eq!(failed_run(&records[..3]).0, 0);
}

/// A completed wake decides the lines it held; a failed one decides nothing; a set-aside row decides its line.
#[test]
fn t_l2_a_line_is_decided_by_the_record_that_holds_it() {
    let records = vec![
        json!({ "held": ["$a"], "seq": 0 }),
        json!({ "held": ["$b"], "failed": null, "seq": 1 }),
        json!({ "failed": "x", "held": ["$c"], "seq": 2 }),
        json!({ "set_aside": [{ "event": "$d" }], "seq": 3 }),
        json!({ "agent": "receipt", "held": "not a wake", "seq": 4 }),
    ];
    assert_eq!(decided(&records).into_iter().collect::<Vec<_>>(), ["$a", "$b", "$d"]);
}

/// A day-cap hold row counts the starts it held as failed starts in a row, none of them a strike, and a completed wake ends the run.
#[test]
fn t_h4_a_day_cap_hold_row_counts_its_held_starts_in_the_run() {
    let hold = |starts: u64, at: &str| json!({ "held_by": "day_cap", "starts": starts, "at": at, "seq": 5 });
    let failed = json!({ "held": [], "failed": "the connector did not answer: unavailable", "at": "2026-11-27T10:00:00Z", "seq": 4 });
    let done = json!({ "held": ["$a"], "at": "2026-11-27T09:00:00Z", "seq": 3 });
    assert_eq!(failed_run(&[done.clone(), hold(4, "2026-11-27T11:00:00Z")]), (4, Some("2026-11-27T11:00:00Z".parse().unwrap())));
    assert_eq!(failed_run(&[done.clone(), failed.clone(), hold(2, "2026-11-27T11:00:00Z")]).0, 3, "with the failed wake before it");
    assert_eq!(failed_run(&[hold(4, "2026-11-27T11:00:00Z"), done]), (0, None), "a completed wake after it ends the run");
}
