use std::cell::RefCell;

use anyhow::{Result, bail};
use chrono::Duration;
use serde_json::json;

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
}

impl FakeChat {
    fn new(refusal: Option<Refusal>) -> Self {
        Self { sent: RefCell::default(), refusal }
    }
}

impl Chat for FakeChat {
    fn pending(&self, _: u64) -> Result<ChatPending> {
        bail!("a turn reads the room through its organs, not the actuator")
    }
    fn send(&self, request: &ChatSendRequest) -> Result<ChatSendReceipt> {
        self.sent.borrow_mut().push(request.clone());
        let event_id = self.refusal.is_none().then(|| format!("$sent-{}", self.sent.borrow().len()));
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
    warm_turn_saying("He smiles at the screen, then types. <typed>Missed you too, friend.</typed>", actuator)
}

/// The same turn, her prose being `prose`.
fn warm_turn_saying(prose: &'static str, actuator: &dyn Actuator) -> Taken {
    let dir = tempfile::tempdir().unwrap();
    let model = Scripted::new(move |_| prose.into());
    let fixture = room("operator-warm.toml");
    let harness = harness(dir.path(), None, Some(&model));
    let organs = Organs { persona: None, chat: Some(&fixture), addressing: fixture.addressee(), model: harness.model, domain: None, reads: None };
    let request = fixture_request(&harness, &fixture, Some(control()), 3, Some(1), Through::Interpreter);
    take(&organs, &request, actuator, "run-t1", fixture.now)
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
    let taken = take(&organs, &request, &mouth(&chat), "run-t1", fixture.now);
    assert!(chat.sent.borrow().is_empty(), "a failed turn sends nothing");
    assert_eq!(taken.record["failed"].as_str(), Some("the provider failed the call: Overloaded"));
    let mut keys: Vec<&str> = taken.record.as_object().unwrap().keys().map(String::as_str).collect();
    keys.retain(|key| !matches!(*key, "selected" | "at" | "committed"));
    assert_eq!(keys, ["failed"], "the record holds the failure alone beside what every record carries");
    assert_eq!(taken.state, state, "a failed turn applies nothing");
    assert_eq!(taken.record["committed"], json!(Applied::default()));
}

#[test]
fn t_l1_history_from_records() {
    let at = |minute: i64| (chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap() + Duration::minutes(minute)).to_rfc3339();
    let turn = |minute: i64, ids: &[&str]| json!({ "interpreter": {}, "selected": ids, "at": at(minute) });
    let mut records: Vec<Value> = (0..7).map(|at| turn(at, &[&format!("m{at}")])).collect();
    assert_eq!(history(&[]), Past::default());
    let past = history(&records);
    assert_eq!(past.recent, [["m2"], ["m3"], ["m4"], ["m5"], ["m6"]], "the last five selections, oldest first");
    assert_eq!(past.last_outcome.as_ref(), records.last());
    assert_eq!(past.last_wake.map(|wake| wake.to_rfc3339()), Some(at(6)));
    records.push(json!({ "failed": "Overloaded", "selected": ["m7"], "at": at(7) }));
    let past = history(&records);
    assert_eq!(past.last_outcome.as_ref().map(|last| last["failed"].clone()), Some(json!("Overloaded")), "her last outcome is the failure");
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
    let real = |n: usize| json!({ "interpreter": {}, "posted": [], "held": [format!("$e{n}")], "selected": [format!("m{n}")], "at": format!("2026-11-27T10:00:{n:02}Z") });
    let failed = |n: usize| json!({ "failed": "the connector did not answer: unavailable", "outage": true, "at": format!("2026-11-27T11:{:02}:00Z", n % 60) });
    let mut records: Vec<Value> = (0..3).map(real).collect();
    records.extend((0..200).map(failed));
    let past = history(&records);
    assert_eq!(past.records.len(), 3, "the window holds her decided turns and no failure");
    assert!(past.records.iter().all(|record| record.get("failed").is_none()));
    assert_eq!(past.recent.len(), 3, "and so do her recent selections");
    assert!(past.last_outcome.is_some_and(|last| last.get("failed").is_some()), "her last outcome may be the failure: she is told once");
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
    let wake = |at: &str| json!({ "held": ["$e9"], "posted": [], "refused_sends": [], "interpreter": { "said": [] }, "at": at });
    let unknown = json!({ "held": ["$e1"], "posted": [], "interpreter": { "said": [] }, "unknown_sends": [{ "room": "#minds", "text": "welcome aboard" }], "at": "2026-11-28T00:00:00Z", "unknown_at": "2026-11-28T02:00:00Z" });
    let told_at = |records: Vec<Value>| history(&records).last_outcome.map(|last| (last.get("unknown").cloned(), outcome_of(&last).expect("an outcome").lines(forms(&json!({})))));
    let (list, told) = told_at(vec![unknown.clone(), wake("2026-11-28T00:30:00Z")]).expect("her last record");
    assert!(list.is_some() && told.iter().any(|line| line.contains("welcome aboard") && line.contains("may or may not have gone out")), "{told:?}");
    assert!(!told.iter().any(|line| line.contains("did not go out")), "never told as unsent: {told:?}");
    for (name, between) in [("a failed turn", json!({ "failed": "x", "at": "2026-11-28T03:00:00Z" })), ("a record that set a line aside", json!({ "set_aside": [{ "room": "#a", "event": "$s", "sender": "Nibu", "text": "hi" }], "at": "2026-11-28T03:00:00Z" }))] {
        let (list, _) = told_at(vec![unknown.clone(), wake("2026-11-28T00:30:00Z"), between]).expect("her last record");
        assert!(list.is_some(), "{name} is no turn of hers: she is still to be told");
    }
    let (list, _) = told_at(vec![unknown, wake("2026-11-28T00:30:00Z"), wake("2026-11-28T03:00:00Z")]).expect("her last record");
    assert!(list.is_none(), "a real turn after it has told it");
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
    let record = json!({ "held": ["$e1"], "posted": [], "refused_sends": [], "unknown_sends": [{ "room": "#minds", "text": "welcome aboard" }], "interpreter": { "said": [{ "room": "#minds", "text": "welcome aboard" }] }, "at": "2026-11-28T00:00:00Z", "unknown_at": "2026-11-28T02:00:00Z" });
    let outcome = outcome_of(&record).expect("an outcome");
    assert!(outcome.omitted.is_empty(), "{:?}", outcome.omitted);
}

/// Soul s7 mouth-no-answer-recorded-refused. Every refusal kind the mouth names is placed: `SendFailed` says the homeserver was not heard
/// (the PUT timed out or was answered 5xx), so the event may exist and the send stays owed; each other kind is the mouth declining before it
/// put anything, which settles the send as refused.
#[test]
fn t_l3_a_refusal_is_no_answer_only_when_the_homeserver_was_not_heard() {
    use crate::chat_client::Reading::{Declined, NoAnswer, Unknown};
    let kinds = [
        (Refusal::SendFailed, NoAnswer),
        (Refusal::ResendUnknown, Unknown),
        (Refusal::Brake, Declined),
        (Refusal::PersonaMismatch, Declined),
        (Refusal::UnknownRoom, Declined),
        (Refusal::EmptyText, Declined),
        (Refusal::UnknownPersona, Declined),
        (Refusal::RoomMoved, Declined),
        (Refusal::UnknownKind, Declined),
    ];
    for (refusal, reading) in kinds {
        let chat = FakeChat::new(Some(refusal));
        let taken = warm_turn(&mouth(&chat));
        let has = |field: &str| taken.record[field].as_array().is_some_and(|held| !held.is_empty());
        assert_eq!((has("owed"), has("unknown_sends"), has("refused_sends")), (reading == NoAnswer, reading == Unknown, reading == Declined), "{}: {}", refusal.name(), taken.record);
        if reading == Declined {
            assert_eq!(taken.record["refused_sends"][0]["refusal"], refusal.name());
        }
    }
}

/// A send the turn makes is a first try and says so; one repeated from the record under its id is a resend and says that, so the mouth does
/// not hold it to the basis of the first try. The second try of a send whose first got no answer is answered with the event.
#[test]
fn t_l3_a_first_send_carries_no_resend_flag_and_every_repeat_does() {
    let first = FakeChat::new(Some(Refusal::SendFailed));
    let mut taken = warm_turn(&mouth(&first));
    assert_eq!(first.sent.borrow().iter().map(|request| request.resend).collect::<Vec<_>>(), [false], "a first send");
    let id = first.sent.borrow()[0].request_id.clone();
    let again = FakeChat::new(None);
    deliver(&mouth(&again), &mut taken.record, Pass::Retry, &mut BTreeSet::new());
    let repeats = again.sent.borrow();
    assert_eq!(repeats.iter().map(|request| (request.request_id.clone(), request.resend)).collect::<Vec<_>>(), [(id, true)], "the repeat is under the recorded id and says so");
    assert!(taken.record.get("owed").is_none() && taken.record["posted"][0]["event"] == "$sent-1", "{}", taken.record);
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
    ];
    let each: Vec<bool> = records.iter().map(owes_send).collect();
    assert_eq!(each, [false, false, false, true]);
    assert_eq!(owes(&records), each.contains(&true));
    assert_eq!(owing(&records), BTreeSet::from(["$owing"]));
    assert!(!owes(&records[..3]) && owing(&records[..3]).is_empty());
}
