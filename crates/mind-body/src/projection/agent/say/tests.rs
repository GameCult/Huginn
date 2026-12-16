//! `say`: write-ahead, the mouth's readings, room order and the resend a later start makes.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use anyhow::{Result, bail};
use chrono::{Duration, TimeZone};

use super::*;
use crate::chat_client::{ChatFetchReceipt, ChatFetchRequest, ChatOpenDirectReceipt, ChatOpenDirectRequest, ChatPending, ChatRead, ChatSendReceipt, Refusal};
use crate::persona::TraceView;

fn noon() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0).unwrap()
}

/// Her trace in memory: rows by key, rewritten in place; it refuses a write when `refuse` is set.
#[derive(Default)]
struct Rows {
    rows: RefCell<Vec<(String, Value)>>,
    refuse: Cell<bool>,
}

impl Trace for Rc<Rows> {
    fn record(&self, key: &str, record: &Value) -> anyhow::Result<()> {
        if self.refuse.get() {
            bail!("no space left on device");
        }
        let mut rows = self.rows.borrow_mut();
        match rows.iter_mut().find(|(held, _)| held == key) {
            Some(row) => row.1 = record.clone(),
            None => rows.push((key.to_owned(), record.clone())),
        }
        Ok(())
    }
}

impl TraceView for Rc<Rows> {
    fn records(&self) -> anyhow::Result<Vec<Value>> {
        Ok(self.rows.borrow().iter().map(|(_, row)| row.clone()).collect())
    }
}

/// The mouth: answers each send with the next scripted receipt (or a transport error), and records each request with what her
/// trace held when it was made.
struct Mouthpiece {
    answers: RefCell<VecDeque<Result<ChatSendReceipt>>>,
    sent: RefCell<Vec<(ChatSendRequest, Vec<Value>)>>,
    trace: Rc<Rows>,
}

fn posted(event: &str) -> Result<ChatSendReceipt> {
    Ok(ChatSendReceipt { request_id: String::new(), event_id: Some(event.into()), refusal: None, newer: vec![] })
}

fn refused(refusal: Refusal) -> Result<ChatSendReceipt> {
    Ok(ChatSendReceipt { request_id: String::new(), event_id: None, refusal: Some(refusal), newer: vec![] })
}

impl Chat for Mouthpiece {
    fn pending(&self, _: u64) -> Result<ChatPending> {
        bail!("say reads nothing")
    }
    fn send(&self, request: &ChatSendRequest) -> Result<ChatSendReceipt> {
        self.sent.borrow_mut().push((request.clone(), self.trace.records().unwrap()));
        self.answers.borrow_mut().pop_front().expect("a send past the script")
    }
    fn open_direct(&self, _: &ChatOpenDirectRequest) -> Result<ChatOpenDirectReceipt> {
        bail!("say opens nothing")
    }
    fn fetch(&self, _: &ChatFetchRequest) -> Result<ChatFetchReceipt> {
        bail!("say fetches nothing")
    }
    fn redact(&self, _: &crate::chat_client::ChatRedactRequest) -> Result<crate::chat_client::ChatRedactReceipt> {
        bail!("say redacts nothing")
    }
    fn kick(&self, _: &crate::chat_client::ChatKickRequest) -> Result<crate::chat_client::ChatKickReceipt> {
        bail!("say kicks nothing")
    }
    fn ack(&self, _: u64) -> Result<()> {
        bail!("say acks nothing")
    }
    fn read(&self, _: &ChatRead) -> Result<()> {
        bail!("say reports no read")
    }
}

struct Rig {
    trace: Rc<Rows>,
    chat: Mouthpiece,
}

impl Rig {
    fn new(answers: Vec<Result<ChatSendReceipt>>) -> Self {
        let trace = Rc::new(Rows::default());
        Self { chat: Mouthpiece { answers: RefCell::new(answers.into()), sent: RefCell::default(), trace: trace.clone() }, trace }
    }

    fn mouth(&self) -> Mouth<'_> {
        Mouth { chat: &self.chat, persona: "eureka".into(), seen: RefCell::new(BTreeMap::from([("#minds".to_owned(), "$seen".to_owned())])), since_unix_ms: 1 }
    }

    /// One say through a fresh executor at `began`.
    fn say(&self, room: &str, text: &str, began: u64) -> Receipt {
        let mouth = self.mouth();
        let clock = noon;
        let say = Say { mouth: &mouth, trace: &self.trace, wake: "n4-99", began, clock: &clock, said: Cell::new(0) };
        say.run(&ToolCall { call_id: "c".into(), name: "say".into(), arguments: json!({ "room": room, "text": text }).to_string() })
    }

    fn says(&self) -> Vec<Value> {
        self.trace.records().unwrap().into_iter().filter(|row| row["agent"] == "say").collect()
    }

    fn sent(&self) -> Vec<ChatSendRequest> {
        self.chat.sent.borrow().iter().map(|(request, _)| request.clone()).collect()
    }
}

#[test]
fn t_a2_say_write_ahead() {
    let rig = Rig::new(vec![posted("$e1")]);
    let receipt = rig.say("#minds", "hello", 0);
    assert_eq!((receipt.status(), &receipt.fields()["event"]), (Status::Ok, &json!("$e1")));
    let (request, held) = rig.chat.sent.borrow()[0].clone();
    assert_eq!((request.request_id.as_str(), request.resend), ("n4-99:c1", false), "the send id is the wake's key and the say's place");
    assert_eq!(request.basis.unwrap().seen_event_id.as_deref(), Some("$seen"), "sent against what she had seen of the room");
    assert!(held.iter().any(|row| row["agent"] == "say" && row["status"] == "handed" && row["id"] == "n4-99:c1"), "the handed row was in her trace before the mouth was called: {held:?}");
    assert_eq!(rig.says()[0]["status"], "ok", "and is settled in place");
    assert_eq!(rig.says().len(), 1);

    // A trace that refuses the row sends nothing.
    let rig = Rig::new(vec![]);
    rig.trace.refuse.set(true);
    let receipt = rig.say("#minds", "hello", 0);
    assert_eq!(receipt.status(), Status::NotSent);
    assert!(rig.sent().is_empty(), "nothing went to the mouth");
}

/// Each answer of the mouth's to a first send, as the receipt and the row read it.
#[test]
fn a_first_sends_answers_settle_by_the_mouths_reading() {
    for (answer, status, row) in [
        (refused(Refusal::NotSent), Status::NotSent, "not_sent"),
        (refused(Refusal::SendFailed), Status::Unknown, "handed"),
        (refused(Refusal::RoomMoved), Status::Refused, "refused"),
        (Err(anyhow::anyhow!("the mouth is unreachable")), Status::Unknown, "handed"),
    ] {
        let rig = Rig::new(vec![answer]);
        let receipt = rig.say("#minds", "hello", 0);
        assert_eq!(receipt.status(), status, "{receipt:?}");
        assert_eq!(rig.says()[0]["status"], row, "{receipt:?}");
    }
}

#[test]
fn t_a2_room_unsettled() {
    // A say left unknown in this wake holds the room until she is told of it.
    let rig = Rig::new(vec![refused(Refusal::ResendUnknown), posted("$e2")]);
    let mouth = rig.mouth();
    let clock = noon;
    let say = Say { mouth: &mouth, trace: &rig.trace, wake: "w", began: 0, clock: &clock, said: Cell::new(0) };
    let call = |room: &str| ToolCall { call_id: "c".into(), name: "say".into(), arguments: json!({ "room": room, "text": "x" }).to_string() };
    assert_eq!(say.run(&call("#minds")).status(), Status::Unknown);
    let again = say.run(&call("#minds"));
    assert_eq!((again.status(), &again.fields()["refusal"]), (Status::Refused, &json!("room_unsettled")), "nothing goes in after a line with no known outcome");
    assert_eq!(say.run(&call("#other")).status(), Status::Ok, "another room is not held");
    assert_eq!(rig.sent().len(), 2);
    // Settled before this wake's packet was read, she has been told: the room is free.
    let settled = rig.says()[0]["settled"].as_u64().unwrap();
    assert!(!unsettled(&rig.trace.records().unwrap(), "#minds", settled + 1));
    assert!(unsettled(&rig.trace.records().unwrap(), "#minds", settled));
    // A handed row holds its room whatever the wake.
    let rig = Rig::new(vec![refused(Refusal::SendFailed)]);
    rig.say("#minds", "x", 0);
    assert!(unsettled(&rig.trace.records().unwrap(), "#minds", u64::MAX));
}

/// A handed row that settles unknown at a start frees its room for the wake that follows: that wake's packet was read after the
/// settlement, so she has been told, and her say goes out.
#[test]
fn t_a2_a_settled_unknown_frees_its_room_for_the_next_wake() {
    let rig = Rig::new(vec![posted("$after")]);
    rig.trace.record("old", &json!({ "agent": "say", "key": "old", "id": "old:id", "room": "#minds", "text": "late", "status": "handed", "seq": 0, "at": (noon() - Duration::minutes(31)).to_rfc3339() })).unwrap();
    settle_handed(&rig.trace, &rig.mouth(), "n9", noon());
    assert_eq!(rig.says()[0]["status"], "unknown");
    let began = rig.trace.records().unwrap().len() as u64;
    let receipt = rig.say("#minds", "now", began);
    assert_eq!(receipt.status(), Status::Ok, "the room is free: {:?}", receipt.fields());
    assert_eq!(rig.sent().len(), 1);
}

#[test]
fn t_a2_resend_inside_window() {
    let handed = |minutes: i64, key: &str| json!({ "agent": "say", "key": key, "id": format!("{key}:id"), "room": "#minds", "text": "late", "status": "handed", "seq": 0, "at": (noon() - Duration::minutes(minutes)).to_rfc3339() });
    let rig = Rig::new(vec![posted("$late")]);
    rig.trace.record("young", &handed(10, "young")).unwrap();
    rig.trace.record("old", &handed(31, "old")).unwrap();
    settle_handed(&rig.trace, &rig.mouth(), "n9", noon());
    let sent = rig.sent();
    assert_eq!(sent.len(), 1, "only the send inside the window is asked again");
    assert_eq!((sent[0].request_id.as_str(), sent[0].resend), ("young:id", true), "under the same id, as a resend");
    let rows = rig.trace.records().unwrap();
    let status = |key: &str| rows.iter().find(|row| row["key"] == key).unwrap()["status"].clone();
    assert_eq!((status("young"), status("old")), (json!("ok"), json!("unknown")), "posted on resend; past the window, unknown without a send");
    let told: Vec<&Value> = rows.iter().filter(|row| row["agent"] == "receipt").collect();
    assert_eq!(told.len(), 2, "each settlement is a receipt she is told: {rows:?}");
}

/// A resend's answers: the mouth vouches only for an id it attempted, and a resend it did not attempt or got no answer to stays handed.
#[test]
fn a_resends_answers_settle_by_the_mouths_reading() {
    for (answer, status) in [(refused(Refusal::ResendUnknown), "unknown"), (refused(Refusal::NotSent), "handed"), (refused(Refusal::SendFailed), "handed"), (refused(Refusal::Brake), "unknown")] {
        let rig = Rig::new(vec![answer]);
        rig.trace.record("k", &json!({ "agent": "say", "key": "k", "id": "k:id", "room": "#minds", "text": "x", "status": "handed", "seq": 0, "at": noon().to_rfc3339() })).unwrap();
        settle_handed(&rig.trace, &rig.mouth(), "n9", noon());
        assert_eq!(rig.says()[0]["status"], status);
    }
}

/// A line shown to her is the newest she has seen of its room: her say there is sent against it, and a say in another room is not.
#[test]
fn t_w1_a_say_is_sent_against_the_newest_line_shown() {
    let rig = Rig::new(vec![posted("$e1"), posted("$e2")]);
    let mouth = rig.mouth();
    mouth.shown("#minds", "$newer");
    let say = Say { mouth: &mouth, trace: &rig.trace, wake: "n4-99", began: 0, clock: &noon, said: Cell::new(0) };
    let call = |room: &str| ToolCall { call_id: "c".into(), name: "say".into(), arguments: json!({ "room": room, "text": "hi" }).to_string() };
    say.run(&call("#minds"));
    say.run(&call("#other"));
    let seen: Vec<Option<String>> = rig.sent().iter().map(|request| request.basis.as_ref().and_then(|basis| basis.seen_event_id.clone())).collect();
    assert_eq!(seen, [Some("$newer".to_owned()), None], "the room she was shown a newer line of is sent against it; one she was shown nothing of is not");
}
