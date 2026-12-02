use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

use super::*;

fn at(minute: i64) -> String {
    (chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap() + Duration::minutes(minute)).to_rfc3339()
}

fn wake(seq: u64, ids: &[&str]) -> Value {
    json!({ "rooms": [], "held": [format!("$e{seq}")], "selected": ids, "at": at(seq as i64), "seq": seq, "began": seq, "status": "completed" })
}

#[test]
fn t_l1_history_from_records() {
    let mut records: Vec<Value> = (0..7).map(|at| wake(at, &[&format!("m{at}")])).collect();
    assert_eq!(history(&[]), Past::default());
    let past = history(&records);
    assert_eq!(past.recent, [["m2"], ["m3"], ["m4"], ["m5"], ["m6"]], "the last five selections, oldest first");
    assert_eq!(past.last_wake.map(|wake| wake.to_rfc3339()), Some(at(6)));
    records.push(json!({ "rooms": [], "held": ["$e7"], "failed": "Overloaded", "selected": ["m7"], "at": at(7), "seq": 7 }));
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
    let failed = |n: u64| json!({ "rooms": [], "held": [], "failed": "the connector did not answer: unavailable", "outage": true, "at": format!("2026-11-27T11:{:02}:00Z", n % 60), "seq": n + 3 });
    let mut records: Vec<Value> = (0..3).map(|n| wake(n, &[&format!("m{n}")])).collect();
    records.extend((0..200).map(failed));
    records.push(json!({ "agent": "receipt", "seq": 203, "receipt": { "tool": "say", "status": "ok" } }));
    let past = history(&records);
    assert_eq!(past.records.len(), 4, "the window holds her wakes and her agent's row, and no failure");
    assert_eq!(past.recent.len(), 3);
    assert_eq!(failed_run(&records, "2026-11-27T12:00:00Z".parse().unwrap()).0, 200);
    assert_eq!(failed_run(&records[..3], "2026-11-27T12:00:00Z".parse().unwrap()).0, 0);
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

/// Each day-cap hold row is one failed start in a row, none of them a strike, and a completed wake after it ends the run. A hold row
/// dated before the current UTC day is no evidence of today and is not counted (Soul s4 rollover-delayed-by-old-hold).
#[test]
fn t_h4_a_day_cap_hold_row_counts_as_a_failed_start_in_the_run() {
    let hold = |at: &str, seq: u64| json!({ "held_by": "day_cap", "at": at, "seq": seq });
    let failed = json!({ "rooms": [], "held": [], "failed": "the connector did not answer: unavailable", "at": "2026-11-27T10:00:00Z", "seq": 4 });
    let done = json!({ "rooms": [], "held": ["$a"], "at": "2026-11-27T09:00:00Z", "seq": 3 });
    let now: DateTime<Utc> = "2026-11-27T12:00:00Z".parse().unwrap();
    let holds = [hold("2026-11-27T11:00:00Z", 5), hold("2026-11-27T11:00:20Z", 6), hold("2026-11-27T11:01:00Z", 7)];
    assert_eq!(failed_run(&[vec![done.clone()], holds.to_vec()].concat(), now), (3, Some("2026-11-27T11:01:00Z".parse().unwrap())));
    assert_eq!(failed_run(&[vec![done.clone(), failed.clone()], holds[..2].to_vec()].concat(), now).0, 3, "with the failed wake before them");
    assert_eq!(failed_run(&[holds.to_vec(), vec![done.clone()]].concat(), now), (0, None), "a completed wake after them ends the run");
    let yesterday = [hold("2026-11-26T23:58:00Z", 5), hold("2026-11-26T23:59:00Z", 6)];
    assert_eq!(failed_run(&[vec![done.clone()], yesterday.to_vec()].concat(), now), (0, None), "yesterday's holds are no evidence today");
    assert_eq!(failed_run(&[vec![done, failed], yesterday.to_vec(), holds[..1].to_vec()].concat(), now).0, 2, "today's hold and the failed wake count; yesterday's do not");
}

/// Her packet's window holds her turns: a day's hold rows are in her trace and not in it, as failed wakes are not.
#[test]
fn t_h5_hold_rows_never_enter_her_packets_window() {
    let mut records: Vec<Value> = (0..3).map(|n| wake(n, &[&format!("m{n}")])).collect();
    records.extend((0..150).map(|n| json!({ "held_by": "day_cap", "at": "2026-11-27T11:00:00Z", "seq": n + 3 })));
    assert_eq!(history(&records).records.len(), 3);
}

/// A turn row: what a start writes after each of her agent's turns.
fn turn_row(seq: u64, held: &[&str]) -> Value {
    json!({ "wake": "n0-1", "turn": 1, "held": held, "status": "completed", "at": at(seq as i64), "seq": seq })
}

/// W1-I1: a line is decided by the one row that holds it, turn row or wake record, when that row did not fail; a failed turn row decides
/// nothing, and a wake record from before turn rows (`held`, `rooms`) decides its lines as it always did.
#[test]
fn t_w1_a_turn_row_that_did_not_fail_decides_its_lines() {
    let mut failed = turn_row(1, &["$failed"]);
    failed["status"] = json!("failed");
    failed["failed"] = json!("the agent's turn ended early: Refusal");
    let old = json!({ "rooms": ["#a"], "room": "#a", "held": ["$old"], "kind": "chat", "status": "completed", "at": at(3), "seq": 3, "began": 3 });
    let records = vec![turn_row(0, &["$turn"]), failed, json!({ "rooms": ["#a"], "held": [], "status": "completed", "at": at(2), "seq": 2 }), old];
    assert_eq!(decided(&records).into_iter().collect::<Vec<_>>(), ["$old", "$turn"]);
}

/// W1: a turn row is no wake. Wakes are what the poll's backoff, her window and her last-woke time count, and a turn is part of one.
#[test]
fn t_w1_a_turn_row_is_never_a_wake() {
    let turn = turn_row(1, &["$a"]);
    assert!(!is_wake(&turn) && !completed(&turn));
    assert!(is_wake(&wake(0, &["m0"])), "the wake record names its rooms");

    // A turn row between wakes breaks no run of failures and is no last wake.
    let failed_wake = json!({ "rooms": ["#a"], "held": [], "failed": "x", "at": "2026-11-27T11:00:00Z", "seq": 3 });
    let records = vec![wake(0, &["m0"]), failed_wake.clone(), json!({ "wake": "n3-1", "turn": 1, "held": ["$a"], "status": "completed", "at": "2026-11-27T11:01:00Z", "seq": 4 })];
    let now: DateTime<Utc> = "2026-11-27T12:00:00Z".parse().unwrap();
    assert_eq!(failed_run(&records, now), (1, Some("2026-11-27T11:00:00Z".parse().unwrap())), "a completed turn row does not end the run: only a completed wake does");
    assert_eq!(last_wake(&records).map(|at| at.to_rfc3339()), Some(at(0)), "and is not when she last woke");
    let past = history(&records);
    assert_eq!(past.recent, [["m0"]], "nor what her last wakes selected");
    assert_eq!(past.told, [failed_wake], "nor does it tell her anything: the failed wake is told, the turn is not");
}
