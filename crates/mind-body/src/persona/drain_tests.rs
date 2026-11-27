//! The drain (map 16.36.2, cut L2): one start through fake organs, each recording into one shared log so the order of
//! put, trace append and ack can be read.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use anyhow::{Result, bail};
use chrono::{Duration, TimeZone, Utc};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::chat_client::{ChatFetchReceipt, ChatFetchRequest, ChatOpenDirectReceipt, ChatOpenDirectRequest, ChatPending, ChatRead, ChatSendReceipt, ChatSendRequest, Form};
use crate::control::{ControlWriter, FileSource, SwarmWriter};
use crate::projection::harness::tests::{Scripted, control, drafted_lines};
use crate::projection::{Answer, Failed, PersonaSource};
use crate::testkit::at;

const META: &str = "@meta:gamecult.org";
const LIBBY: &str = "@libby:gamecult.org";
const MINDS: &str = "#minds:gamecult.org";
const BASE_MS: u64 = 1_795_867_200_000;

type Log = Rc<RefCell<Vec<String>>>;

fn room(n: u64) -> String {
    format!("!dm-{n}:gamecult.org")
}

/// A line the mouth holds, the `seq`th: in a direct message from the operator unless `room` is a public one.
fn line(seq: u64, room: &str, sender: &str, text: &str) -> ChatDelivery {
    ChatDelivery {
        seq,
        room_alias: room.into(),
        room_id: room.into(),
        event_id: format!("$e{seq}"),
        sender: sender.into(),
        sender_display: String::new(),
        text: text.into(),
        at_unix_ms: BASE_MS - 120_000 + seq * 1000,
        context: vec![],
        mentions: vec![],
        is_direct: room.starts_with('!'),
        image: None,
        basis: None,
        form: Form::Message,
        reply_to: Default::default(),
    }
}

/// The mouth: it holds deliveries until they are acked, records its sends and acks, and counts reads.
struct FakeMouth {
    held: RefCell<Vec<ChatDelivery>>,
    sent: RefCell<Vec<ChatSendRequest>>,
    acks: RefCell<Vec<u64>>,
    reads: Cell<usize>,
    log: Log,
}

impl Chat for Rc<FakeMouth> {
    fn pending(&self, _: u64) -> Result<ChatPending> {
        self.reads.set(self.reads.get() + 1);
        Ok(ChatPending { persona: "eureka".into(), deliveries: self.held.borrow().clone(), tail: Some(vec![]), tail_gaps: vec![] })
    }
    fn send(&self, request: &ChatSendRequest) -> Result<ChatSendReceipt> {
        self.sent.borrow_mut().push(request.clone());
        self.log.borrow_mut().push("send".into());
        Ok(ChatSendReceipt { request_id: request.request_id.clone(), event_id: Some(format!("$sent-{}", self.sent.borrow().len())), refusal: None, newer: vec![] })
    }
    fn open_direct(&self, _: &ChatOpenDirectRequest) -> Result<ChatOpenDirectReceipt> {
        bail!("a drain opens no conversation")
    }
    fn fetch(&self, _: &ChatFetchRequest) -> Result<ChatFetchReceipt> {
        bail!("a drain fetches nothing")
    }
    fn ack(&self, through_seq: u64) -> Result<()> {
        self.log.borrow_mut().push("ack".into());
        self.acks.borrow_mut().push(through_seq);
        self.held.borrow_mut().retain(|delivery| delivery.seq > through_seq);
        Ok(())
    }
    fn read(&self, _: &ChatRead) -> Result<()> {
        bail!("a drain reports no read")
    }
}

/// Her persona document as the mind holds it: a put under the stored `updatedAt` commits, any other is stale. `outside`
/// is Self or Life's put landing between her read and her put: it edits the stored document once per put, as long as it lasts.
struct FakeStore {
    stored: RefCell<Value>,
    puts: RefCell<Vec<Value>>,
    outside: Cell<usize>,
    log: Log,
}

impl PersonaSource for Rc<FakeStore> {
    fn persona(&self) -> Result<(Value, String)> {
        Ok((self.stored.borrow().clone(), "receipt".into()))
    }
}

impl PersonaStore for Rc<FakeStore> {
    fn put(&self, state: &Value, expected_updated_at: Option<&str>, _session: &str) -> Result<Put> {
        self.log.borrow_mut().push("put".into());
        if self.outside.get() > 0 {
            self.outside.set(self.outside.get() - 1);
            let mut stored = self.stored.borrow_mut();
            stored["outside"] = json!("kept");
            stored["updatedAt"] = json!(format!("2026-11-26T00:0{}:00Z", self.puts.borrow().len() + self.outside.get()));
        }
        if self.stored.borrow().get("updatedAt").and_then(Value::as_str) != expected_updated_at {
            return Ok(Put::Stale);
        }
        *self.stored.borrow_mut() = state.clone();
        self.puts.borrow_mut().push(state.clone());
        Ok(Put::Committed)
    }
}

struct MemTrace {
    rows: RefCell<Vec<(String, Value)>>,
    log: Log,
}

impl Trace for Rc<MemTrace> {
    fn record(&self, key: &str, record: &Value) -> Result<()> {
        self.log.borrow_mut().push("trace".into());
        self.rows.borrow_mut().push((key.to_owned(), record.clone()));
        Ok(())
    }
    fn records(&self) -> Result<Vec<Value>> {
        Ok(self.rows.borrow().iter().map(|(_, record)| record.clone()).collect())
    }
}

/// The recorded model, failing any call whose prompt carries `marker`: a turn that holds the marked line fails.
struct Flaky {
    inner: Scripted,
    marker: &'static str,
}

impl Model for Flaky {
    fn ask(&self, request_id: &str, model: &str, prompt: &str, schema: Option<&str>) -> std::result::Result<Answer, Failed> {
        if prompt.contains(self.marker) {
            return Err(Failed { reason: "the provider failed the call".into(), usage: None });
        }
        self.inner.ask(request_id, model, prompt, schema)
    }
}

/// She says one line, and (with `remembering`) keeps one note of it.
fn scripted(remembering: bool) -> Scripted {
    Scripted::new(|_| "He nods at the screen. <typed>Hello there, friend.</typed>".into()).interpreting(move |prompt| {
        let mut answer: Value = serde_json::from_str(&drafted_lines(prompt)).unwrap();
        if remembering {
            answer["remember"] = json!([{ "text": "He was glad to hear from Meta.", "about": [META], "importance": 0.6, "private": false }]);
        }
        answer.to_string()
    })
}

struct Rig {
    mouth: Rc<FakeMouth>,
    store: Rc<FakeStore>,
    trace: Rc<MemTrace>,
    log: Log,
    dir: TempDir,
}

impl Rig {
    fn new(deliveries: Vec<ChatDelivery>) -> Self {
        let log = Log::default();
        let dir = TempDir::new().unwrap();
        ControlWriter::open(&dir.path().join("control.cc")).unwrap().set_brake(true, at(0), "op").unwrap();
        SwarmWriter::open(&dir.path().join("swarm.cc")).unwrap().set_brake(true, at(0), "op").unwrap();
        let mouth = Rc::new(FakeMouth { held: RefCell::new(deliveries), sent: RefCell::default(), acks: RefCell::default(), reads: Cell::new(0), log: log.clone() });
        let store = Rc::new(FakeStore { stored: RefCell::new(control()), puts: RefCell::default(), outside: Cell::new(0), log: log.clone() });
        let trace = Rc::new(MemTrace { rows: RefCell::default(), log: log.clone() });
        Self { mouth, store, trace, log, dir }
    }

    fn run(&self, model: impl Model + 'static) -> Outcome {
        let ticks = Cell::new(0i64);
        let start = || {
            Ok(Start {
                config: Config { rooms: vec![MINDS.into()], operators: vec![META.into()], minds: vec!["@eureka:gamecult.org".into(), LIBBY.into()], own_sender: "@eureka:gamecult.org".into(), model: "test-model".into() },
                persona: Box::new(self.store.clone()),
                chat: self.mouth.clone(),
                trace: Box::new(self.trace.clone()),
                addressing: None,
                model: Box::new(model),
                domain: None,
                reads: None,
                tuning: self.dir.path().join("persona-tuning.toml"),
                clock: Box::new(move || {
                    ticks.set(ticks.get() + 1);
                    Utc.timestamp_millis_opt(i64::try_from(BASE_MS).unwrap()).unwrap() + Duration::seconds(ticks.get())
                }),
            })
        };
        carry(&FileSource::new(self.dir.path().join("control.cc")), &FileSource::new(self.dir.path().join("swarm.cc")), &Slug("eureka".into()), start)
    }

    fn log(&self) -> Vec<String> {
        self.log.borrow().clone()
    }

    fn held_seqs(&self) -> Vec<u64> {
        self.mouth.held.borrow().iter().map(|delivery| delivery.seq).collect()
    }
}

#[test]
fn t_l2_drain_acks_after_decision() {
    let rig = Rig::new(vec![line(1, &room(1), META, "morning"), line(2, &room(2), META, "evening"), line(3, &room(1), META, "again")]);
    assert_eq!(rig.run(scripted(false)), Outcome::Drained { turns: 2, acked_through: Some(3), put_refused: 0 });
    assert_eq!(*rig.mouth.acks.borrow(), [1, 3], "each ack stops below the first waking line of a room not yet decided");
    let log = rig.log();
    let events: Vec<&str> = log.iter().map(String::as_str).filter(|event| *event != "put").collect();
    assert_eq!(events, ["send", "trace", "ack", "send", "trace", "ack"], "each ack follows its turn's trace append: {log:?}");
    let ids: Vec<String> = rig.mouth.sent.borrow().iter().map(|request| request.request_id.clone()).collect();
    assert_eq!(ids.len(), 2);
    assert!(ids[0].ends_with("-t0:s0") && ids[1].ends_with("-t1:s0"), "one key per turn, one id per send: {ids:?}");
    let keys: Vec<String> = rig.trace.rows.borrow().iter().map(|(key, _)| key.clone()).collect();
    assert_eq!(keys.iter().map(|key| format!("{key}:s0")).collect::<Vec<_>>(), ids, "the key of the record is the key of the send");
    assert!(rig.held_seqs().is_empty());
}

/// The unit has a runtime bound: a start killed between turn 1 and turn 2 must not replay turn 1's message.
#[test]
fn t_l2_a_start_killed_between_turns_does_not_replay_the_answered_message() {
    struct Dies(Scripted);
    impl Model for Dies {
        fn ask(&self, request_id: &str, model: &str, prompt: &str, schema: Option<&str>) -> std::result::Result<Answer, Failed> {
            assert!(!prompt.contains("KILLME"), "killed");
            self.0.ask(request_id, model, prompt, schema)
        }
    }
    let rig = Rig::new(vec![line(1, &room(1), META, "alpha"), line(2, &room(2), META, "KILLME bravo")]);
    let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| rig.run(Dies(scripted(false)))));
    assert!(died.is_err(), "the start was killed in turn 2");
    assert_eq!(rig.mouth.sent.borrow().len(), 1, "turn 1 answered");
    assert_eq!(rig.held_seqs(), [2], "turn 1's message is acked and not replayed; the killed turn's stays");
}

#[test]
fn t_l2_failed_room_stays_pending() {
    let rig = Rig::new(vec![line(1, &room(1), META, "alpha is fine"), line(2, &room(2), META, "FAILME bravo"), line(3, &room(1), META, "alpha again")]);
    let model = Flaky { inner: scripted(false), marker: "FAILME" };
    assert_eq!(rig.run(model), Outcome::Drained { turns: 2, acked_through: Some(1), put_refused: 0 });
    assert_eq!(rig.held_seqs(), [2, 3], "the ack stops below the failed room's first waking line, and the later line stays with it");
    let rows = rig.trace.rows.borrow();
    assert!(rows[0].1.get("failed").is_none() && rows[1].1.get("failed").is_some(), "the failed turn is in her trace too: {rows:?}");
}

#[test]
fn t_l2_ambient_lines_acked() {
    let rig = Rig::new(vec![line(1, MINDS, LIBBY, "the deploy went fine"), line(2, &room(1), META, "hello"), line(3, MINDS, LIBBY, "lunch anyone")]);
    assert_eq!(rig.run(scripted(false)), Outcome::Drained { turns: 1, acked_through: Some(3), put_refused: 0 });
    assert!(rig.mouth.sent.borrow().iter().all(|request| request.room_alias == room(1)), "no turn in the room that only held a Mind's unaddressed lines");
    assert!(rig.held_seqs().is_empty());
}

#[test]
fn t_l2_65_mentions_do_not_storm() {
    let lines = (1..=65).map(|seq| line(seq, &room(seq % 3), META, &format!("are you there {seq}"))).collect();
    let rig = Rig::new(lines);
    assert_eq!(rig.run(scripted(false)), Outcome::Drained { turns: 3, acked_through: Some(65), put_refused: 0 });
    assert_eq!(rig.mouth.reads.get(), 4, "the drain read pending once, and each of its three turns read the room");
    assert!(Chat::pending(&rig.mouth, 0).unwrap().deliveries.is_empty(), "a poll after the start finds nothing pending");
}

#[test]
fn t_l2_stale_put_reapplies_once() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.store.outside.set(1);
    assert_eq!(rig.run(scripted(true)), Outcome::Drained { turns: 1, acked_through: Some(1), put_refused: 0 });
    let stored = rig.store.stored.borrow();
    assert_eq!(stored["outside"], "kept", "the outside value survives");
    let notes = stored["thoughtMemory"]["shortTerm"].as_array().unwrap();
    assert!(notes.iter().any(|note| note["summary"].as_str().is_some_and(|text| text.contains("glad to hear from Meta"))), "the same record is applied again to the fresh state: {notes:?}");
    assert_eq!(rig.log().iter().filter(|event| *event == "put").count(), 2, "one stale put, one retry");
    assert!(rig.trace.rows.borrow()[0].1.get("put_refused").is_none());
}

#[test]
fn t_l2_second_stale_put_is_put_refused_in_the_record() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.store.outside.set(2);
    assert_eq!(rig.run(scripted(true)), Outcome::Drained { turns: 1, acked_through: Some(1), put_refused: 1 });
    assert_eq!(rig.log().iter().filter(|event| *event == "put").count(), 2, "never a third put");
    let rows = rig.trace.rows.borrow();
    assert_eq!(rows.len(), 1, "the record is appended though the put was refused");
    assert!(rows[0].1["put_refused"].is_string(), "{:?}", rows[0].1);
    assert_eq!(rig.log().iter().position(|event| event == "trace"), Some(rig.log().len() - 2), "the append comes after the puts: {:?}", rig.log());
    assert!(rig.store.puts.borrow().is_empty(), "nothing of hers landed");
}

#[test]
fn t_l2_turn_cap() {
    let rig = Rig::new((1..=5).map(|seq| line(seq, &room(seq), META, "hello")).collect());
    assert_eq!(rig.run(scripted(false)), Outcome::Drained { turns: TURNS_PER_START, acked_through: Some(3), put_refused: 0 });
    let rooms: Vec<String> = rig.mouth.sent.borrow().iter().map(|request| request.room_alias.clone()).collect();
    assert_eq!(rooms, [room(1), room(2), room(3)], "oldest waking line first");
    assert_eq!(rig.held_seqs(), [4, 5], "the other two rooms stay pending");
}

#[test]
fn t_l2_held_brake_touches_nothing() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    SwarmWriter::open(&rig.dir.path().join("swarm.cc")).unwrap().set_brake(false, at(1), "op").unwrap();
    assert!(matches!(rig.run(scripted(true)), Outcome::Dead(_)));
    assert_eq!((rig.mouth.reads.get(), rig.log().len(), rig.store.puts.borrow().len(), rig.held_seqs()), (0, 0, 0, vec![1]), "no read, no put, no trace, no ack, no send");
}

#[test]
fn t_l2_a_start_that_cannot_build_its_organs_is_failed_and_touches_nothing() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    let outcome = carry::<Rc<FakeMouth>>(&FileSource::new(rig.dir.path().join("control.cc")), &FileSource::new(rig.dir.path().join("swarm.cc")), &Slug("eureka".into()), || bail!("MIND_PERSONA_CONNECTOR_ENDPOINT is not set"));
    assert_eq!(outcome, Outcome::Failed("MIND_PERSONA_CONNECTOR_ENDPOINT is not set".into()));
    assert_eq!((rig.log().len(), rig.held_seqs()), (0, vec![1]));
}

#[test]
fn t_l2_trace_print() {
    let dir = TempDir::new().unwrap();
    let trace = FileTrace::new(dir.path().join("persona-trace.cc"));
    for (key, at) in [("a", "2026-11-27T10:00:00Z"), ("b", "2026-11-27T11:00:00Z"), ("c", "2026-11-27T12:00:00Z")] {
        trace.record(key, &json!({ "at": at, "posted": [] })).unwrap();
    }
    let before = std::fs::read(dir.path().join("persona-trace.cc")).unwrap();
    let printed = trace_lines(&trace, 2).unwrap();
    assert_eq!(printed, [json!({ "at": "2026-11-27T11:00:00Z", "posted": [] }).to_string(), json!({ "at": "2026-11-27T12:00:00Z", "posted": [] }).to_string()]);
    assert_eq!(std::fs::read(dir.path().join("persona-trace.cc")).unwrap(), before, "printing writes nothing");
    assert_eq!(trace_lines(&trace, 10).unwrap().len(), 3);
}
