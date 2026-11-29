use std::cell::RefCell;

use anyhow::{Result, bail};
use chrono::Duration;
use serde_json::{Value, json};

use super::*;
use crate::chat_client::{ChatFetchReceipt, ChatFetchRequest, ChatOpenDirectReceipt, ChatOpenDirectRequest, ChatPending, ChatRead, ChatSendReceipt, Refusal};
use crate::projection::commit::Applied;
use crate::projection::harness::fixture_request;
use crate::projection::harness::tests::{Scripted, control, harness, room};
use crate::projection::narrate::PROJECTOR_OPENING;
use crate::projection::outcome::outcome_of;
use crate::projection::select::forms;
use crate::projection::{Answer, Failed, Model, Organs, Through};

struct FailingPersona;

impl Model for FailingPersona {
    fn ask(&self, _request_id: &str, _model: &str, prompt: &str, _schema: Option<&str>) -> std::result::Result<Answer, Failed> {
        if prompt.starts_with(PROJECTOR_OPENING) { Ok(Answer { text: "The room is slow.".into(), usage: None }) } else { Err(Failed { reason: "the provider failed the call: Overloaded".into(), outage: false, usage: None }) }
    }
}

#[test]
fn t_l1_history_from_records() {
    let at = |minute: i64| (chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap() + Duration::minutes(minute)).to_rfc3339();
    let turn = |minute: i64, ids: &[&str]| json!({ "interpreter": {}, "selected": ids, "at": at(minute), "seq": minute });
    let mut records: Vec<Value> = (0..7).map(|at| turn(at, &[&format!("m{at}")])).collect();
    assert_eq!(history(&[]), Past::default());
    let past = history(&records);
    assert_eq!(past.recent, [["m2"], ["m3"], ["m4"], ["m5"], ["m6"]], "the last five selections, oldest first");
    assert_eq!(past.last_outcome.as_ref(), records.last());
    assert_eq!(past.last_wake.map(|wake| wake.to_rfc3339()), Some(at(6)));
    records.push(json!({ "failed": "Overloaded", "selected": ["m7"], "at": at(7), "seq": 7 }));
    let past = history(&records);
    assert_eq!(past.last_outcome.as_ref().map(|last| last["selected"].clone()), Some(json!(["m6"])), "her last outcome is her last real turn, whatever failed after it");
    assert_eq!(past.last_outcome.as_ref().map(|last| last["untold"].clone()), Some(json!([{ "kind": "failed" }])), "and the failed turn is told through what her trace holds untold, once");
    assert_eq!(past.last_wake.map(|wake| wake.to_rfc3339()), Some(at(6)), "a failed turn is no wake");
    assert_eq!(past.recent.last(), Some(&vec!["m6".to_owned()]), "a failed turn is not in the window, so what it selected is not remembered");
    let long: Vec<Value> = (0..60).map(|at| turn(at, &[])).collect();
    assert_eq!(history(&long).records.len(), 50);
    assert_eq!(history(&long).records[0]["at"], json!(at(10)), "her last fifty, oldest first");
}

/// An outage that fails every wake is in her trace and not in her packet's window: her real turns stay in the 50 she reads, and
/// the run of failures is what the poll backs off by. (Soul s4 outage-rewake-floods-records.)
#[test]
fn t_l2_failed_records_never_push_her_real_turns_out_of_the_window() {
    let real = |n: usize| json!({ "interpreter": {}, "posted": [], "held": [format!("$e{n}")], "selected": [format!("m{n}")], "at": format!("2026-11-27T10:00:{n:02}Z"), "seq": n });
    let failed = |n: usize| json!({ "failed": "the connector did not answer: unavailable", "outage": true, "at": format!("2026-11-27T11:{:02}:00Z", n % 60), "seq": n + 3 });
    let mut records: Vec<Value> = (0..3).map(real).collect();
    records.extend((0..200).map(failed));
    let past = history(&records);
    assert_eq!(past.records.len(), 3, "the window holds her decided turns and no failure");
    assert!(past.records.iter().all(|record| record.get("failed").is_none()));
    assert_eq!(past.recent.len(), 3, "and so do her recent selections");
    assert!(past.last_outcome.is_some_and(|last| last.get("failed").is_none() && last["selected"] == json!(["m2"]) && last["untold"] == json!([{ "kind": "failed" }])), "her last outcome is her last real turn, with the failures told once, as one item");
    assert_eq!(past.last_wake.map(|at| at.to_rfc3339()), Some("2026-11-27T10:00:02+00:00".to_owned()), "and her last wake is her last decision");
    assert_eq!(failed_run(&records).0, 200);
    assert_eq!(failed_run(&records[..3]).0, 0);
}

/// A record decides the lines it held, owed or settled; a failure decides nothing.
#[test]
fn t_l2_a_line_is_decided_by_the_record_that_holds_it() {
    let records = vec![
        json!({ "held": ["$a"], "owed": [{ "id": "l$a:s0", "room": "r", "text": "hi" }] }),
        json!({ "held": ["$b"], "posted": [] }),
        json!({ "failed": "x", "held": ["$c"] }),
        json!({ "set_aside": [{ "event": "$d" }] }),
    ];
    assert_eq!(decided(&records).into_iter().collect::<Vec<_>>(), ["$a", "$b", "$d"]);
}

/// Soul s10 outcome-rows-still-positional. What she is told of her last turn is her last real turn's record, whatever is newer in her trace: a failed
/// turn and a record that only set lines aside never hide it, and the turn that failed is told once through what her trace holds untold.
#[test]
fn t_l3_her_last_real_turns_outcome_is_told_though_a_failed_turn_or_a_set_aside_record_is_newer() {
    let real = json!({ "held": ["$e1"], "posted": [{ "event": "$p1", "room": "#a", "text": "SENTLINE" }], "refused_sends": [], "interpreter": { "said": [{ "room": "#a", "text": "SENTLINE" }], "room": "#a" }, "seq": 0 });
    let told = |records: Vec<Value>| history(&records).last_outcome.map(|last| outcome_of(&last).expect("an outcome").lines(forms(&json!({})))).unwrap_or_default().join("\n");
    let plain = told(vec![real.clone()]);
    assert!(plain.contains("SENTLINE"), "{plain}");
    for newer in [json!({ "failed": "x", "outage": true, "seq": 1 }), json!({ "set_aside": [{ "room": "#a", "event": "$s", "sender": "Nibu", "text": "hi" }], "seq": 1 })] {
        let said = told(vec![real.clone(), newer.clone()]);
        assert!(said.contains("SENTLINE"), "her last real turn's outcome is told with {newer} newer: {said}");
        let said = told(vec![real.clone(), newer.clone(), json!({ "failed": "y", "seq": 2 })]);
        assert!(said.contains("SENTLINE"), "and with a failed turn after it: {said}");
    }
    let failed = told(vec![real.clone(), json!({ "failed": "x", "seq": 1 })]);
    assert_eq!(failed.matches("broke off").count(), 1, "the failed turn is told: {failed}");
    let twice = told(vec![real, json!({ "failed": "x", "seq": 1 }), json!({ "failed": "y", "seq": 2 })]);
    assert_eq!(twice.matches("broke off").count(), 1, "however many failed, once: {twice}");
    // Before any real turn there is nothing to tell of one, and the failure is still told.
    let first = told(vec![json!({ "failed": "x", "seq": 0 })]);
    assert!(first.contains("broke off") && !first.contains("SENTLINE"), "{first}");
    assert_eq!(told(vec![]), "");
}

/// A trace that holds an owed send says so; a failed record's owed send and a settled one are not owed.
#[test]
fn t_l3_a_trace_owes_a_send_only_while_a_record_holds_it_owed() {
    let owed = json!({ "held": [], "owed": [{ "id": "b1-t0:s0", "room": "#a", "text": "hi" }] });
    assert!(owes(std::slice::from_ref(&owed)), "a beat's send holds no line and is owed all the same");
    assert!(!owes(&[json!({ "held": ["$e1"], "owed": [{ "id": "x", "room": "#a", "text": "hi" }], "failed": "x" }), json!({ "held": ["$e2"], "posted": [] })]));
}

/// The record that settled a send as unknown holds its said line with no receipt and no refusal: the line is told by `unknown`, and is
/// not also reported as a said line with nothing to show it went out.
#[test]
fn t_l3_an_unknown_sends_own_record_reports_no_line_missing_its_receipt() {
    let record = json!({ "held": ["$e1"], "posted": [], "refused_sends": [], "unknown_sends": [{ "room": "#minds", "text": "welcome aboard", "at": "2026-11-28T02:00:00Z" }], "interpreter": { "said": [{ "room": "#minds", "text": "welcome aboard" }] }, "at": "2026-11-28T00:00:00Z" });
    let outcome = outcome_of(&record).expect("an outcome");
    assert!(outcome.omitted.is_empty(), "{:?}", outcome.omitted);
}

/// What a record says became of its one send: still owed (`owed`, or `owed, handed` when the mouth may have attempted it), unknown or refused.
fn settled(record: &Value) -> String {
    let held = |field: &str| record[field].as_array().is_some_and(|held| !held.is_empty());
    match (held("owed"), held("unknown_sends"), held("refused_sends"), held("posted")) {
        (true, false, false, false) if record["owed"][0]["handed"] == true => "owed, handed".into(),
        (true, false, false, false) => "owed".into(),
        (false, true, false, false) => "unknown".into(),
        (false, false, true, false) => "refused".into(),
        (false, false, false, true) => "posted".into(),
        _ => format!("not one thing: {record}"),
    }
}

