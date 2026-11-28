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

/// A mouth that records each send and answers it as `answer` says; it does nothing else.
struct FakeChat {
    sent: RefCell<Vec<ChatSendRequest>>,
    refusal: Option<Refusal>,
    /// Answers with neither an event nor a refusal.
    bare: bool,
}

impl FakeChat {
    fn new(refusal: Option<Refusal>) -> Self {
        Self { sent: RefCell::default(), refusal, bare: false }
    }
}

impl Chat for FakeChat {
    fn pending(&self, _: u64) -> Result<ChatPending> {
        bail!("a turn reads the room through its organs, not the actuator")
    }
    fn send(&self, request: &ChatSendRequest) -> Result<ChatSendReceipt> {
        self.sent.borrow_mut().push(request.clone());
        let event_id = (self.refusal.is_none() && !self.bare).then(|| format!("$sent-{}", self.sent.borrow().len()));
        Ok(ChatSendReceipt { request_id: request.request_id.clone(), event_id, refusal: self.refusal, newer: vec![] })
    }
    fn open_direct(&self, _: &ChatOpenDirectRequest) -> Result<ChatOpenDirectReceipt> {
        bail!("a turn opens no conversation")
    }
    fn fetch(&self, _: &ChatFetchRequest) -> Result<ChatFetchReceipt> {
        bail!("a turn fetches nothing")
    }
    fn ack(&self, _: u64) -> Result<()> {
        bail!("a turn acks nothing")
    }
    fn read(&self, _: &ChatRead) -> Result<()> {
        bail!("a turn reports no read")
    }
}

fn mouth(chat: &FakeChat) -> Mouth<'_> {
    Mouth { chat, persona: "eureka".into(), seen: BTreeMap::new(), since_unix_ms: 7 }
}

/// One turn from the operator-warm fixture, she saying one line in reply, through `actuator`.
fn warm_turn(actuator: &dyn Actuator) -> Taken {
    warm_turn_ahead(actuator, &mut |_| true)
}

/// The same, with the write ahead of each send handed to `ahead`.
fn warm_turn_ahead(actuator: &dyn Actuator, ahead: &mut dyn FnMut(&Value) -> bool) -> Taken {
    let dir = tempfile::tempdir().unwrap();
    let model = Scripted::new(move |_| "He smiles at the screen, then types. <typed>Missed you too, friend.</typed>".into());
    let fixture = room("operator-warm.toml");
    let harness = harness(dir.path(), None, Some(&model));
    let organs = Organs { persona: None, chat: Some(&fixture), addressing: fixture.addressee(), model: harness.model, domain: None, reads: None };
    let request = fixture_request(&harness, &fixture, Some(control()), 3, Some(1), Through::Interpreter);
    let mut taken = decide(&organs, &request, "run-t1", fixture.now);
    deliver(actuator, &mut taken.record, Pass::Within, 1, &mut BTreeSet::new(), ahead);
    taken
}

/// The same turn, her prose being `prose`.
fn warm_turn_saying(prose: &'static str, actuator: &dyn Actuator) -> Taken {
    let dir = tempfile::tempdir().unwrap();
    let model = Scripted::new(move |_| prose.into());
    let fixture = room("operator-warm.toml");
    let harness = harness(dir.path(), None, Some(&model));
    let organs = Organs { persona: None, chat: Some(&fixture), addressing: fixture.addressee(), model: harness.model, domain: None, reads: None };
    let request = fixture_request(&harness, &fixture, Some(control()), 3, Some(1), Through::Interpreter);
    take(&organs, &request, actuator, "run-t1", fixture.now, 0)
}

#[test]
fn t_l1_mouth_sends_the_text_that_went_and_records_the_receipt() {
    let chat = FakeChat::new(None);
    let taken = warm_turn(&mouth(&chat));
    let sent = chat.sent.borrow();
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0].request_id.as_str(), sent[0].persona.as_str(), sent[0].room_alias.as_str(), sent[0].text.as_str()), ("run-t1:s0", "eureka", "!dm-meta:gamecult.org", "Missed you too, friend."));
    assert_eq!(taken.record["posted"], json!([{ "event": "$sent-1", "room": "!dm-meta:gamecult.org", "text": "Missed you too, friend." }]));
}

#[test]
fn t_l2_each_send_of_a_turn_has_its_own_id_and_its_own_rooms_basis() {
    let chat = FakeChat::new(None);
    let mouth_in_dm = Mouth { seen: BTreeMap::from([("!dm-meta:gamecult.org".to_owned(), "$newest".to_owned())]), ..mouth(&chat) };
    let taken = warm_turn_saying("He types. <typed>First thing.</typed> Then more. <typed>Second, and different.</typed>", &mouth_in_dm);
    let sent = chat.sent.borrow();
    let ids: Vec<String> = sent.iter().map(|request| request.request_id.clone()).collect();
    assert_eq!(ids, ["run-t1:s0", "run-t1:s1"], "one id per said line, named by the turn's key and the line's place");
    assert_eq!(taken.record["posted"].as_array().unwrap().len(), 2);
    let basis = |request: &ChatSendRequest| request.basis.clone().unwrap();
    assert_eq!(basis(&sent[0]), SendBasis { seen_event_id: Some("$newest".into()), since_unix_ms: 7 }, "the basis is the room's own newest event");
    let elsewhere = Mouth { seen: BTreeMap::from([("#other:gamecult.org".to_owned(), "$elsewhere".to_owned())]), ..mouth(&chat) };
    drop(sent);
    chat.sent.borrow_mut().clear();
    let _ = elsewhere.send("k:s0", "!dm-meta:gamecult.org", "hi", None, &[], false);
    assert_eq!(basis(&chat.sent.borrow()[0]), SendBasis { seen_event_id: None, since_unix_ms: 7 }, "another room's newest event is not this room's basis");
}

#[test]
fn t_l1_mouth_refusal_is_a_refused_send_and_no_posted_row() {
    let chat = FakeChat::new(Some(Refusal::RoomMoved));
    let taken = warm_turn(&mouth(&chat));
    assert_eq!(taken.record["posted"], json!([]));
    assert_eq!(taken.record["refused_sends"][0]["refusal"], "RoomMoved");
    assert_eq!(taken.record["refused_sends"][0]["text"], "Missed you too, friend.");
}

#[test]
fn t_l1_mouth_edit_told() {
    assert_eq!(mouth(&FakeChat::new(None)).edit("$sent-1", "I could not."), Some("no_edit_at_the_mouth"));
    let record = json!({
        "interpreter": { "said": [{ "room": "!r:x", "text": "I will send it." }], "amended": [{ "event": "$sent-1", "added": "I could not.", "room": "!r:x" }] },
        "posted": [{ "event": "$sent-1", "room": "!r:x", "text": "I will send it." }],
        "edited": [{ "event": "$sent-1", "refusal": "no_edit_at_the_mouth" }],
        "refused_sends": [],
    });
    let told = outcome_of(&record).expect("a record she can be told of");
    let told = told.lines(forms(&control())).join("\n");
    assert!(told.contains("a line cannot be added to once it is said here"), "{told}");
    assert!(told.contains("Nothing changed"), "{told}");
}

struct FailingPersona;

impl Model for FailingPersona {
    fn ask(&self, _request_id: &str, _model: &str, prompt: &str, _schema: Option<&str>) -> std::result::Result<Answer, Failed> {
        if prompt.starts_with(PROJECTOR_OPENING) { Ok(Answer { text: "The room is slow.".into(), usage: None }) } else { Err(Failed { reason: "the provider failed the call: Overloaded".into(), outage: false, usage: None }) }
    }
}

#[test]
fn t_l1_failed_turn_record() {
    let dir = tempfile::tempdir().unwrap();
    let chat = FakeChat::new(None);
    let fixture = room("operator-warm.toml");
    let harness = harness(dir.path(), None, Some(&FailingPersona));
    let organs = Organs { persona: None, chat: Some(&fixture), addressing: fixture.addressee(), model: harness.model, domain: None, reads: None };
    let state = control();
    let request = fixture_request(&harness, &fixture, Some(state.clone()), 3, Some(1), Through::Interpreter);
    let taken = take(&organs, &request, &mouth(&chat), "run-t1", fixture.now, 0);
    assert!(chat.sent.borrow().is_empty(), "a failed turn sends nothing");
    assert_eq!(taken.record["failed"].as_str(), Some("the provider failed the call: Overloaded"));
    let mut keys: Vec<&str> = taken.record.as_object().unwrap().keys().map(String::as_str).collect();
    keys.retain(|key| !matches!(*key, "selected" | "at" | "committed" | "seq"));
    assert_eq!(keys, ["failed"], "the record holds the failure alone beside what every record carries");
    assert_eq!(taken.state, state, "a failed turn applies nothing");
    assert_eq!(taken.record["committed"], json!(Applied::default()));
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

/// A send whose answer never came, past the time a repeat is safe, is told to her at her next real turn as a line that may or may not
/// have gone out, by room and her words, whether or not its record is her newest. A failed turn, a record that only set lines aside and
/// the rewrite that settled the send are no turn of hers; once a real turn follows, it is told no more.
#[test]
fn t_l3_an_unknown_send_is_told_at_her_next_real_turn_and_once() {
    let wake = |seq: u64| json!({ "held": ["$e9"], "posted": [], "refused_sends": [], "interpreter": { "said": [] }, "seq": seq });
    let unknown = json!({ "held": ["$e1"], "posted": [], "interpreter": { "said": [] }, "unknown_sends": [{ "room": "#minds", "text": "welcome aboard", "seq": 3 }], "seq": 0 });
    let told_at = |records: Vec<Value>| history(&records).last_outcome.map(|last| (last.get("untold").cloned(), outcome_of(&last).expect("an outcome").lines(forms(&json!({})))));
    let (list, told) = told_at(vec![unknown.clone(), wake(1)]).expect("her last record");
    assert!(list.is_some() && told.iter().any(|line| line.contains("welcome aboard") && line.contains("may or may not have gone out")), "{told:?}");
    assert!(!told.iter().any(|line| line.contains("did not go out")), "never told as unsent: {told:?}");
    for (name, between) in [("a failed turn", json!({ "failed": "x", "seq": 4 })), ("a record that set a line aside", json!({ "set_aside": [{ "room": "#a", "event": "$s", "sender": "Nibu", "text": "hi" }], "seq": 4 }))] {
        let (list, _) = told_at(vec![unknown.clone(), wake(1), between]).expect("her last record");
        assert!(list.is_some(), "{name} is no turn of hers: she is still to be told");
    }
    let (list, _) = told_at(vec![unknown, wake(1), wake(3)]).expect("her last record");
    assert!(list.is_none(), "a real turn after it has told it");
}

/// Everything her trace holds that she has not been told is told at her next real turn, once, whichever record holds it: an unknown send, a send
/// refused or never made, a line set aside, a put refused, a failed turn. A send carries the length her trace had when it was settled; the others
/// are stamped by their record's place. A real turn whose place is at or after the stamp has told it, whatever the record's place in the trace, and
/// an earlier turn has not.
#[test]
fn t_l3_every_untold_item_is_told_at_her_next_real_turn_once_from_whichever_record_holds_it() {
    let wake = |seq: u64| json!({ "held": ["$w"], "posted": [], "refused_sends": [], "interpreter": { "said": [] }, "seq": seq });
    let sent = |text: &str, stamp: u64| json!({ "room": "#a", "text": text, "refusal": "not_sent_past_the_window", "seq": stamp });
    // One old record (place 2), rewritten later, holds an unknown, a refusal and a put refused: the sends settled at length 5, the put refused with
    // the record. A record that set a line aside sits at place 3, and a failed turn at place 6.
    let old = json!({ "held": ["$e1"], "posted": [], "interpreter": { "said": [] }, "seq": 2,
        "unknown_sends": [{ "room": "#a", "text": "ZULU unknown", "seq": 5 }], "refused_sends": [sent("YANKEE refused", 5)], "put_refused": "stale" });
    let aside = json!({ "set_aside": [{ "room": "#a", "event": "$s", "sender": "Nibu", "text": "XRAY aside" }], "seq": 3 });
    let failed = json!({ "failed": "x", "seq": 6 });
    let told = |records: Vec<Value>| history(&records).last_outcome.map(|last| outcome_of(&last).expect("an outcome").lines(forms(&json!({})))).unwrap_or_default().join("\n");
    // Her later turns began before the stamps: every item is still to be told.
    let said = told(vec![wake(1), old.clone(), aside.clone(), failed.clone()]);
    for word in ["ZULU", "YANKEE", "XRAY", "not kept", "broke off"] {
        assert!(said.contains(word), "{word} is told at her next real turn though its record is not her last: {said}");
    }
    // A real turn that began after every stamp has told them all, and tells nothing again.
    let after = told(vec![wake(1), aside, old.clone(), failed, wake(7)]);
    for word in ["ZULU", "YANKEE", "XRAY", "not kept", "broke off"] {
        assert!(!after.contains(word), "{word} was told once: {after}");
    }
    // A rewrite keeps the stamp it was given, so a told unknown does not hold its room again.
    assert!(untold_rooms(&[old, wake(7)]).is_empty(), "a told unknown does not hold its room again");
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

/// Soul s10 clock-step-back-loses-untold. What is untold is ordered by her trace's length, never by the wall clock: a clock that steps back leaves an
/// item untold until a real turn follows it in her trace.
#[test]
fn t_l3_an_untold_item_survives_a_clock_stepped_back_between_starts() {
    // The real turn at place 0 is stamped 12:00; the clock then steps back an hour, and the next start settles a send unknown on that record.
    let wake = json!({ "held": ["$e1"], "posted": [], "interpreter": { "said": [] }, "at": "2026-11-28T12:00:00Z", "seq": 0,
        "unknown_sends": [{ "room": "#a", "text": "ZULU unknown", "seq": 1 }] });
    let back = json!({ "failed": "x", "outage": true, "at": "2026-11-28T11:00:00Z", "seq": 1 });
    let records = vec![wake.clone(), back.clone()];
    assert_eq!(untold_rooms(&records), BTreeSet::from(["#a".to_owned()]), "the unknown holds its room");
    assert!(history(&records).last_outcome.is_some_and(|last| last["untold"][0]["text"] == "ZULU unknown"), "and she is told it");
    // Her next real turn is stamped 11:05, still before the old record's 12:00: it follows in her trace, so it tells it.
    let next = json!({ "held": ["$e2"], "posted": [], "interpreter": { "said": [] }, "at": "2026-11-28T11:05:00Z", "seq": 2 });
    let records = vec![wake, back, next];
    assert!(untold_rooms(&records).is_empty() && history(&records).last_outcome.is_some_and(|last| last.get("untold").is_none()), "told once, by that turn");
}

/// Soul s10 untold-on-failed-last-unpinned (T5). Only a send that may have gone out holds its room: a refused send is known not to have, and holds nothing.
#[test]
fn t_l3_only_an_unknown_send_holds_its_room_a_refused_one_does_not() {
    let record = json!({ "interpreter": {}, "seq": 0, "unknown_sends": [{ "room": "#u", "text": "a", "seq": 1 }], "refused_sends": [{ "room": "#r", "text": "b", "refusal": "no_event", "seq": 1 }] });
    assert_eq!(untold_rooms(&[record]), BTreeSet::from(["#u".to_owned()]));
}

/// A trace that holds an owed send says so; a failed record's owed send and a settled one are not owed.
#[test]
fn t_l3_a_trace_owes_a_send_only_while_a_record_holds_it_owed() {
    let owed = json!({ "held": [], "owed": [{ "id": "b1-t0:s0", "room": "#a", "text": "hi" }] });
    assert!(owes(std::slice::from_ref(&owed)), "a beat's send holds no line and is owed all the same");
    assert!(!owes(&[json!({ "held": ["$e1"], "owed": [{ "id": "x", "room": "#a", "text": "hi" }], "failed": "x" }), json!({ "held": ["$e2"], "posted": [] })]));
}

/// An owed record holds its lines decided; the ack alone reads `owing`.
#[test]
fn t_l3_an_owed_record_decides_its_lines_and_owes_them_to_the_ack() {
    let records = vec![json!({ "held": ["$e1"], "owed": [{ "id": "l$e1:s0", "room": "#a", "text": "hi" }] }), json!({ "held": ["$e2"], "failed": "x" })];
    assert_eq!(decided(&records).into_iter().collect::<Vec<_>>(), ["$e1"]);
    assert_eq!(owing(&records).into_iter().collect::<Vec<_>>(), ["$e1"]);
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

/// Every refusal kind the mouth names is placed, for a first send and for a repeat of a send already handed to the mouth. `SendFailed` says the PUT
/// was attempted and not answered, so the send stays owed, handed over. `NotSent` says no PUT was attempted: a first send is owed again as not handed
/// over, so it goes out as a first send later; a repeat keeps its mark, since the earlier try is no less unknown. `ResendUnknown` is unknown. Each other
/// kind is the mouth declining before it put anything: a first send is refused, and a repeat is unknown, since the earlier try may have posted.
#[test]
fn t_l3_every_refusal_kind_is_placed_for_a_first_send_and_for_a_repeat() {
    let kinds = [
        (Refusal::SendFailed, "owed, handed", "owed, handed"),
        (Refusal::NotSent, "owed", "owed, handed"),
        (Refusal::ResendUnknown, "unknown", "unknown"),
        (Refusal::Brake, "refused", "unknown"),
        (Refusal::PersonaMismatch, "refused", "unknown"),
        (Refusal::UnknownRoom, "refused", "unknown"),
        (Refusal::EmptyText, "refused", "unknown"),
        (Refusal::UnknownPersona, "refused", "unknown"),
        (Refusal::RoomMoved, "refused", "unknown"),
        (Refusal::UnknownKind, "refused", "unknown"),
    ];
    assert!(Refusal::ALL.iter().all(|each| kinds.iter().any(|(refusal, ..)| refusal == each)) && kinds.len() == Refusal::ALL.len(), "every kind the mouth names is in the table, once");
    for (refusal, first, repeat) in kinds {
        let chat = FakeChat::new(Some(refusal));
        let mut taken = warm_turn(&mouth(&chat));
        assert_eq!(settled(&taken.record), first, "{} to a first send: {}", refusal.name(), taken.record);
        if first == "refused" {
            assert_eq!(taken.record["refused_sends"][0]["refusal"], refusal.name());
        }
        // The repeat of a send handed over: the record of one the mouth did not answer.
        let handed = FakeChat::new(Some(Refusal::SendFailed));
        taken = warm_turn(&mouth(&handed));
        let again = FakeChat::new(Some(refusal));
        deliver(&mouth(&again), &mut taken.record, Pass::Within, 1, &mut BTreeSet::new(), &mut |_| true);
        assert_eq!(again.sent.borrow().iter().map(|request| request.resend).collect::<Vec<_>>(), [true], "{}: a repeat says resend", refusal.name());
        assert_eq!(settled(&taken.record), repeat, "{} to a repeat: {}", refusal.name(), taken.record);
    }
}

/// A send the turn makes is a first try and says so, and is written ahead as handed over before the mouth hears it. One owed that was handed over is
/// repeated under its recorded id and says resend, so the mouth does not hold it to the basis of the first try; one never handed over (held back in a
/// stalled room, or a start killed before its first send) goes out as a first send, with its basis. A record that cannot be written ahead hands nothing over.
#[test]
fn t_l3_a_send_never_handed_over_goes_out_as_a_first_send_and_only_a_handed_one_is_repeated() {
    let first = FakeChat::new(Some(Refusal::SendFailed));
    let mut writes: Vec<Value> = Vec::new();
    let mut taken = warm_turn_ahead(&mouth(&first), &mut |record| {
        writes.push(record.clone());
        true
    });
    assert_eq!(first.sent.borrow().iter().map(|request| request.resend).collect::<Vec<_>>(), [false], "a first send");
    assert_eq!(writes.len(), 1, "one write ahead of the one attempt");
    assert!(writes[0]["owed"][0]["handed"] == true && writes[0]["posted"] == json!([]), "the mark is durable before the mouth is called: {}", writes[0]);
    let id = first.sent.borrow()[0].request_id.clone();
    let again = FakeChat::new(None);
    deliver(&mouth(&again), &mut taken.record, Pass::Within, 1, &mut BTreeSet::new(), &mut |_| panic!("a repeat is already marked, and writes nothing ahead"));
    assert_eq!(again.sent.borrow().iter().map(|request| (request.request_id.clone(), request.resend)).collect::<Vec<_>>(), [(id.clone(), true)], "the repeat is under the recorded id and says so");
    assert!(taken.record.get("owed").is_none() && taken.record["posted"][0]["event"] == "$sent-1", "{}", taken.record);

    // A send never handed over, as a start killed before its first send leaves it: a first send, with its basis.
    let never = FakeChat::new(None);
    let mut record = json!({ "owed": [{ "id": id, "room": "!a:b", "text": "hi" }], "posted": [], "refused_sends": [], "edited": [] });
    let mut marked = 0;
    deliver(&mouth(&never), &mut record, Pass::Within, 1, &mut BTreeSet::new(), &mut |_| {
        marked += 1;
        true
    });
    let sent = never.sent.borrow();
    assert_eq!(sent.iter().map(|request| (request.resend, request.basis.is_some())).collect::<Vec<_>>(), [(false, true)], "first send, v2 with its basis");
    assert_eq!(marked, 1);

    // The write ahead fails: nothing is handed over, the send stays owed and unmarked, and its room is held.
    let silent = FakeChat::new(None);
    let mut record = json!({ "owed": [{ "id": "k:s0", "room": "!a:b", "text": "one" }, { "id": "k:s1", "room": "!a:b", "text": "two" }], "posted": [], "refused_sends": [], "edited": [] });
    let mut stalled = BTreeSet::new();
    deliver(&mouth(&silent), &mut record, Pass::Within, 1, &mut stalled, &mut |_| false);
    assert!(silent.sent.borrow().is_empty() && stalled.contains("!a:b"), "a send whose mark cannot be written is not made");
    assert_eq!(record["owed"].as_array().map(Vec::len), Some(2));
    assert!(record["owed"].as_array().unwrap().iter().all(|send| send.get("handed").is_none()), "{record}");
}

/// A mouth that answers with neither an event nor a refusal made no post a first send can lean on: a first send is refused `no_event`, and a repeat, which
/// may have posted on its first try, is unknown.
#[test]
fn t_l3_an_answer_with_neither_event_nor_refusal_is_refused_for_a_first_send_and_unknown_for_a_repeat() {
    let mut chat = FakeChat::new(None);
    chat.bare = true;
    let mut first = json!({ "owed": [{ "id": "k:s0", "room": "!a:b", "text": "one" }], "posted": [], "refused_sends": [], "edited": [] });
    deliver(&mouth(&chat), &mut first, Pass::Within, 1, &mut BTreeSet::new(), &mut |_| true);
    assert_eq!(settled(&first), "refused", "{first}");
    let mut repeat = json!({ "owed": [{ "id": "k:s0", "room": "!a:b", "text": "one", "handed": true }], "posted": [], "refused_sends": [], "edited": [] });
    deliver(&mouth(&chat), &mut repeat, Pass::Within, 1, &mut BTreeSet::new(), &mut |_| true);
    assert_eq!(settled(&repeat), "unknown", "{repeat}");
}

/// A send of a record past the window is unknown when it was handed over and refused as not sent when it was not: the first may have posted, the second
/// cannot have.
#[test]
fn t_l3_past_the_window_a_handed_send_is_unknown_and_one_never_handed_is_refused_as_not_sent() {
    let chat = FakeChat::new(None);
    let mut record = json!({ "owed": [{ "id": "k:s0", "room": "!a:b", "text": "handed", "handed": true }, { "id": "k:s1", "room": "!c:d", "text": "never" }], "posted": [], "refused_sends": [], "edited": [] });
    deliver(&mouth(&chat), &mut record, Pass::Past, 1, &mut BTreeSet::new(), &mut |_| true);
    assert!(chat.sent.borrow().is_empty(), "nothing is made past the window");
    assert_eq!(record["unknown_sends"].as_array().map(|sends| sends.iter().map(|sent| (sent["room"].clone(), sent["text"].clone())).collect::<Vec<_>>()), Some(vec![(json!("!a:b"), json!("handed"))]));
    assert!(record["unknown_sends"][0]["seq"] == 1 && record["refused_sends"][0]["seq"] == 1, "each is stamped with the length her trace had when it is made: {record}");
    assert_eq!(record["refused_sends"][0]["refusal"], "not_sent_past_the_window");
    assert!(record.get("owed").is_none());
}

/// Soul s7 owed-predicate-split. One predicate says a record owes a send, and the poll's `owes`, the ack's `owing` and the drain's owed list
/// all read it: a failed record never owes, whatever it carries, and an empty `owed` owes nothing.
#[test]
fn t_l3_one_predicate_says_a_record_owes_a_send_for_the_poll_the_ack_and_the_drain() {
    let owed = json!([{ "id": "l$e1:s0", "room": "!a", "text": "hi" }]);
    let records = [
        json!({ "held": ["$failed"], "failed": "Overloaded", "owed": owed }),
        json!({ "held": ["$empty"], "owed": [] }),
        json!({ "held": ["$settled"], "posted": [] }),
        json!({ "held": ["$owing"], "owed": owed }),
        json!({ "held": ["$sibling"], "owed": owed, "unknown_sends": [{ "room": "!a", "text": "one" }] }),
    ];
    let each: Vec<bool> = records.iter().map(owes_send).collect();
    assert_eq!(each, [false, false, false, true, true], "a record that holds an unknown send and a send still owed owes it");
    assert_eq!(owes(&records), each.contains(&true));
    assert_eq!(owing(&records), BTreeSet::from(["$owing", "$sibling"]));
    assert!(!owes(&records[..3]) && owing(&records[..3]).is_empty());
}
