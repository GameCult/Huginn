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
    ack_fails: Cell<bool>,
    /// How many deliveries one page of `pending` holds.
    page: Cell<usize>,
    /// The room tail: every line she sent, as the mouth would show it.
    tail: RefCell<Vec<crate::chat_client::TailLine>>,
    log: Log,
}

impl Chat for Rc<FakeMouth> {
    fn pending(&self, after: u64) -> Result<ChatPending> {
        self.reads.set(self.reads.get() + 1);
        Ok(ChatPending { persona: "eureka".into(), deliveries: self.held.borrow().iter().filter(|delivery| delivery.seq > after).take(self.page.get()).cloned().collect(), tail: Some(self.tail.borrow().clone()), tail_gaps: vec![] })
    }
    fn send(&self, request: &ChatSendRequest) -> Result<ChatSendReceipt> {
        self.sent.borrow_mut().push(request.clone());
        self.log.borrow_mut().push("send".into());
        let event = format!("$sent-{}", self.sent.borrow().len());
        self.tail.borrow_mut().push(crate::chat_client::TailLine { room: request.room_alias.clone(), event_id: event, at_unix_ms: BASE_MS + 500 * self.sent.borrow().len() as u64, sender: "@eureka:gamecult.org".into(), form: Form::Message, basis: None, body: request.text.clone(), reply_to: Default::default() });
        Ok(ChatSendReceipt { request_id: request.request_id.clone(), event_id: Some(format!("$sent-{}", self.sent.borrow().len())), refusal: None, newer: vec![] })
    }
    fn open_direct(&self, _: &ChatOpenDirectRequest) -> Result<ChatOpenDirectReceipt> {
        bail!("a drain opens no conversation")
    }
    fn fetch(&self, _: &ChatFetchRequest) -> Result<ChatFetchReceipt> {
        bail!("a drain fetches nothing")
    }
    fn ack(&self, through_seq: u64) -> Result<()> {
        if self.ack_fails.get() {
            bail!("the mouth is unreachable");
        }
        self.log.borrow_mut().push("ack".into());
        self.acks.borrow_mut().push(through_seq);
        self.held.borrow_mut().retain(|delivery| delivery.seq > through_seq);
        Ok(())
    }
    fn read(&self, _: &ChatRead) -> Result<()> {
        bail!("a drain reports no read")
    }
}

/// Her persona document as the mind holds it: a put under the stored `updatedAt` commits, any other is stale, and one not
/// stamped later than the stored `updatedAt` is refused (the daemon's P5). `outside` is Self or Life's put landing between
/// her read and her put, stamped 2.5 s after the rig's start (after her turn began, before she puts, as a real one is): it
/// edits the stored document once per put, as long as it lasts.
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
            stored["updatedAt"] = json!((Utc.timestamp_millis_opt(i64::try_from(BASE_MS).unwrap() + 2500 + i64::try_from(self.puts.borrow().len() + self.outside.get()).unwrap()).unwrap()).to_rfc3339());
        }
        if self.stored.borrow().get("updatedAt").and_then(Value::as_str) != expected_updated_at {
            return Ok(Put::Stale);
        }
        let stamp = |value: &Value| value.get("updatedAt").and_then(Value::as_str).and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok());
        if stamp(&self.stored.borrow()).is_some_and(|stored| stamp(state).is_none_or(|put| put <= stored)) {
            return Ok(Put::Refused("updatedAt must be later than the stored one".into()));
        }
        *self.stored.borrow_mut() = state.clone();
        self.puts.borrow_mut().push(state.clone());
        Ok(Put::Committed)
    }
}

struct MemTrace {
    rows: RefCell<Vec<(String, Value)>>,
    /// The trace cannot be written (the state directory is full).
    fail: Cell<bool>,
    log: Log,
}

impl Trace for Rc<MemTrace> {
    fn record(&self, key: &str, record: &Value) -> Result<()> {
        if self.fail.get() {
            bail!("no space left on device");
        }
        self.log.borrow_mut().push("trace".into());
        self.rows.borrow_mut().push((key.to_owned(), record.clone()));
        Ok(())
    }
    fn records(&self) -> Result<Vec<Value>> {
        Ok(self.rows.borrow().iter().map(|(_, record)| record.clone()).collect())
    }
}

/// A failure that is the line's: the model answered, and refused it.
const REFUSED: &str = "the model's turn ended early: Refusal";
/// A failure that is the body's: no answer came.
const OUTAGE: &str = "the connector did not answer: unavailable";

/// The recorded model, failing any call whose prompt carries `marker`: a turn that holds the marked line fails.
struct Flaky {
    inner: Scripted,
    marker: &'static str,
    reason: &'static str,
}

impl Model for Flaky {
    fn ask(&self, request_id: &str, model: &str, prompt: &str, schema: Option<&str>) -> std::result::Result<Answer, Failed> {
        if prompt.contains(self.marker) {
            return Err(Failed { reason: self.reason.into(), outage: self.reason == OUTAGE, usage: None });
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

/// The heartbeat as a start reads it: no table, and these lines recorded as the ones it woke her for.
struct Woken(Vec<String>);

impl HeartbeatView for Woken {
    fn addressing(&self) -> Result<Option<crate::heartbeat::Addressing>> {
        Ok(None)
    }

    fn woken_for(&self, _: &str) -> Result<Vec<String>> {
        Ok(self.0.clone())
    }
}

struct Rig {
    mouth: Rc<FakeMouth>,
    store: Rc<FakeStore>,
    trace: Rc<MemTrace>,
    log: Log,
    dir: TempDir,
    /// The clock's ticks, kept across starts as a real clock is.
    ticks: Rc<Cell<i64>>,
}

impl Rig {
    fn new(deliveries: Vec<ChatDelivery>) -> Self {
        let log = Log::default();
        let dir = TempDir::new().unwrap();
        ControlWriter::open(dir.path().join("control.cc")).unwrap().set_brake(true, at(0), "op").unwrap();
        SwarmWriter::open(dir.path().join("swarm.cc")).unwrap().set_brake(true, at(0), "op").unwrap();
        let mouth = Rc::new(FakeMouth { held: RefCell::new(deliveries), sent: RefCell::default(), acks: RefCell::default(), reads: Cell::new(0), ack_fails: Cell::new(false), page: Cell::new(usize::MAX), tail: RefCell::default(), log: log.clone() });
        let store = Rc::new(FakeStore { stored: RefCell::new(control()), puts: RefCell::default(), outside: Cell::new(0), log: log.clone() });
        let trace = Rc::new(MemTrace { rows: RefCell::default(), fail: Cell::new(false), log: log.clone() });
        Self { mouth, store, trace, log, dir, ticks: Rc::default() }
    }

    fn run(&self, model: impl Model + 'static) -> Outcome {
        self.run_as(model, None)
    }

    /// A start whose heartbeat state holds `woken` as the lines it woke her for.
    fn run_woken(&self, model: impl Model + 'static, woken: &[&str]) -> Outcome {
        self.run_as(model, Some(Box::new(Woken(woken.iter().map(|event| (*event).to_owned()).collect()))))
    }

    fn run_as(&self, model: impl Model + 'static, addressing: Option<Box<dyn HeartbeatView>>) -> Outcome {
        let ticks = self.ticks.clone();
        let start = || {
            Ok(Start {
                config: Config { rooms: vec![MINDS.into()], operators: vec![META.into()], minds: vec!["@eureka:gamecult.org".into(), LIBBY.into()], own_sender: "@eureka:gamecult.org".into(), model: "test-model".into() },
                persona: Box::new(self.store.clone()),
                chat: self.mouth.clone(),
                trace: Box::new(self.trace.clone()),
                addressing,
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
    let ids: Vec<String> = rig.mouth.sent.borrow().iter().map(|request| base(&request.request_id)).collect();
    assert_eq!(ids.len(), 2);
    assert_eq!(ids, ["l$e1:s0", "l$e2:s0"], "a send is named by the line it answers");
    let keys: Vec<String> = rig.trace.rows.borrow().iter().map(|(key, _)| key.clone()).collect();
    assert_eq!(keys, ["n0-t0", "n0-t1"], "a record is named by her trace's length and the turn's place");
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
    let model = Flaky { inner: scripted(false), marker: "FAILME", reason: REFUSED };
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
    assert_eq!(rig.mouth.reads.get(), 5, "the drain read pending to its empty second page, and each of its three turns read the room");
    assert!(Chat::pending(&rig.mouth, 0).unwrap().deliveries.is_empty(), "a poll after the start finds nothing pending");
}

#[test]
fn t_l2_stale_put_reapplies_once() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.store.outside.set(1);
    assert_eq!(rig.run(scripted(true)), Outcome::Drained { turns: 1, acked_through: Some(1), put_refused: 0 });
    let stored = rig.store.stored.borrow();
    assert_eq!(stored["outside"], "kept", "the outside value survives");
    let landed = chrono::DateTime::parse_from_rfc3339(stored["updatedAt"].as_str().unwrap()).unwrap();
    assert!(landed.timestamp_millis() > i64::try_from(BASE_MS).unwrap() + 2500, "her put is stamped at the put, later than the outside write it merged over: {landed}");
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
    SwarmWriter::open(rig.dir.path().join("swarm.cc")).unwrap().set_brake(false, at(1), "op").unwrap();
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

/// A model that keeps every prompt it is asked.
struct Spy {
    inner: Scripted,
    prompts: Rc<RefCell<Vec<String>>>,
}

impl Model for Spy {
    fn ask(&self, request_id: &str, model: &str, prompt: &str, schema: Option<&str>) -> std::result::Result<Answer, Failed> {
        self.prompts.borrow_mut().push(prompt.to_owned());
        self.inner.ask(request_id, model, prompt, schema)
    }
}

fn sends_to(rig: &Rig, room: &str) -> usize {
    rig.mouth.sent.borrow().iter().filter(|request| request.room_alias == room).count()
}

/// Soul's probe: one room whose turn fails every time must not hold the ack below lines she already answered in another room.
#[test]
fn t_l2_a_poison_room_does_not_take_the_answered_rooms_again_and_is_set_aside_after_two_failures() {
    let rig = Rig::new(vec![line(1, &room(1), META, "alpha is fine"), line(2, &room(2), META, "FAILME bravo"), line(3, &room(1), META, "alpha again")]);
    let failing = || Flaky { inner: scripted(false), marker: "FAILME", reason: REFUSED };
    rig.run(failing());
    assert_eq!(rig.held_seqs(), [2, 3], "start 1: room 1 answered, room 2 failed once");
    rig.run(failing());
    assert_eq!(sends_to(&rig, &room(1)), 1, "start 2 took room 2 only: the answered room's line 3 is decided, not waking");
    assert_eq!(rig.held_seqs(), [2, 3]);
    let outcome = rig.run(failing());
    assert_eq!(outcome, Outcome::Drained { turns: 0, acked_through: Some(3), put_refused: 0 }, "start 3 takes no third turn on the line: it is set aside and acked past");
    assert_eq!(sends_to(&rig, &room(1)), 1, "room 1 was never taken again");
    assert!(rig.held_seqs().is_empty(), "the other rooms stop re-waking");
    let rows = rig.trace.rows.borrow();
    assert_eq!(rows.iter().filter(|(_, record)| record.get("failed").is_some()).count(), 2, "exactly two failed turns, never a third");
    let (_, aside) = rows.last().unwrap();
    assert_eq!(aside["set_aside"], json!([{ "room": room(2), "event": "$e2", "sender": META, "text": "FAILME bravo" }]), "the line set aside is in her trace: {aside}");
}

/// The line is not dropped silently: her next turn is told, in the outcome's own words, that it failed and was set aside.
#[test]
fn t_l2_she_is_told_the_next_wake_that_her_turn_on_the_line_failed_and_it_was_set_aside() {
    let rig = Rig::new(vec![line(1, &room(2), META, "FAILME bravo")]);
    rig.mouth.held.borrow_mut()[0].sender_display = "Meta".into();
    for _ in 0..3 {
        rig.run(Flaky { inner: scripted(false), marker: "FAILME", reason: REFUSED });
    }
    assert!(rig.held_seqs().is_empty());
    rig.mouth.held.borrow_mut().push(line(2, &room(1), META, "hello again"));
    let prompts = Rc::new(RefCell::new(Vec::new()));
    rig.run(Spy { inner: scripted(false), prompts: prompts.clone() });
    let told = prompts.borrow().iter().any(|prompt| prompt.contains("turn on Meta's line \"FAILME bravo\" failed twice, so it was set aside"));
    assert!(told, "her next wake says so: {:?}", prompts.borrow());
}

/// Her lines went out; the trace could not keep the record. The ack is the decision, and the line is not answered again.
#[test]
fn t_l2_a_trace_that_cannot_be_written_does_not_make_her_answer_the_line_again() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.trace.fail.set(true);
    assert_eq!(rig.run(scripted(false)), Outcome::Drained { turns: 1, acked_through: Some(1), put_refused: 0 });
    assert_eq!(sends_to(&rig, &room(1)), 1);
    assert!(rig.held_seqs().is_empty(), "the line is acked: the next start has nothing to answer");
}

#[test]
fn t_l2_a_refused_put_is_told_the_next_wake() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.store.outside.set(2);
    assert_eq!(rig.run(scripted(true)), Outcome::Drained { turns: 1, acked_through: Some(1), put_refused: 1 });
    rig.mouth.held.borrow_mut().push(line(2, &room(1), META, "and again"));
    let prompts = Rc::new(RefCell::new(Vec::new()));
    rig.run(Spy { inner: scripted(false), prompts: prompts.clone() });
    let told = prompts.borrow().iter().any(|prompt| prompt.contains("meant to keep from that turn was not kept"));
    assert!(told, "her next wake says her notes did not land: {:?}", prompts.borrow());
}

#[test]
fn t_l2_each_rooms_send_basis_is_its_newest_event() {
    let rig = Rig::new(vec![line(1, &room(1), META, "first"), line(2, &room(2), META, "elsewhere"), line(3, &room(1), META, "second")]);
    rig.run(scripted(false));
    let sent = rig.mouth.sent.borrow();
    let basis = |room: &str| sent.iter().find(|request| request.room_alias == room).and_then(|request| request.basis.as_ref()).and_then(|basis| basis.seen_event_id.clone());
    assert_eq!(basis(&room(1)).as_deref(), Some("$e3"), "the newest line of the room, not its first");
    assert_eq!(basis(&room(2)).as_deref(), Some("$e2"), "never another room's event");
}

#[test]
fn t_l2_a_beat_start_speaks_in_the_room_of_the_newest_pending_line() {
    let ops = "#ops:gamecult.org";
    let rig = Rig::new(vec![line(1, MINDS, LIBBY, "the deploy went fine"), line(2, ops, LIBBY, "lunch anyone")]);
    assert_eq!(rig.run(scripted(false)), Outcome::Drained { turns: 1, acked_through: Some(2), put_refused: 0 });
    let rooms: Vec<String> = rig.mouth.sent.borrow().iter().map(|request| request.room_alias.clone()).collect();
    assert_eq!(rooms, [ops], "the beat's one turn is in the newest pending line's room");
}

#[test]
fn t_l2_a_turn_that_changed_nothing_puts_nothing_and_one_that_did_puts_once() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.run(scripted(false));
    assert!(rig.store.puts.borrow().is_empty() && !rig.log().contains(&"put".to_owned()), "no put for an unchanged state: {:?}", rig.log());
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.run(scripted(true));
    assert_eq!(rig.store.puts.borrow().len(), 1);
}

#[test]
fn t_l2_an_ack_goes_through_a_seq_once_and_a_failed_ack_is_not_reported_as_acked() {
    let rig = Rig::new(vec![line(1, &room(1), META, "alpha is fine"), line(2, &room(2), META, "FAILME bravo")]);
    rig.run(Flaky { inner: scripted(false), marker: "FAILME", reason: REFUSED });
    assert_eq!(*rig.mouth.acks.borrow(), [1], "the failed turn's settling does not ack through 1 a second time");
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.mouth.ack_fails.set(true);
    assert_eq!(rig.run(scripted(false)), Outcome::Drained { turns: 1, acked_through: None, put_refused: 0 }, "the ack did not happen, and the outcome says so");
    assert_eq!(rig.held_seqs(), [1]);
}

/// Every record of a start has its own key, and a start that finds her trace longer is under other keys: no wall clock names one.
#[test]
fn t_l2_a_records_key_comes_from_her_trace_not_the_clock() {
    let rig = Rig::new(vec![line(7, &room(1), META, "alpha"), line(9, &room(2), META, "bravo")]);
    rig.run(scripted(false));
    let first: Vec<String> = rig.trace.rows.borrow().iter().map(|(key, _)| key.clone()).collect();
    assert_eq!(first, ["n0-t0", "n0-t1"]);
    rig.mouth.held.borrow_mut().push(line(10, &room(1), META, "again"));
    rig.run(scripted(false));
    let keys: Vec<String> = rig.trace.rows.borrow().iter().map(|(key, _)| key.clone()).collect();
    assert_eq!(keys.len(), 3);
    assert_eq!(keys[2], "n2-t0", "the key follows the trace's length");
}

/// The mouth pages what is pending; the drain reads to the end of it, as the heartbeat does, so the wake rule and the ack see one queue.
#[test]
fn t_l2_the_drain_reads_every_page_of_what_is_pending() {
    let rig = Rig::new((1..=5).map(|seq| line(seq, &room(seq), META, "hello")).collect());
    rig.mouth.page.set(2);
    assert_eq!(rig.run(scripted(false)), Outcome::Drained { turns: 3, acked_through: Some(3), put_refused: 0 });
    assert_eq!(rig.held_seqs(), [4, 5], "three turns from five lines on three pages: a first page alone would hold two rooms");
}

fn failing(reason: &'static str) -> Flaky {
    Flaky { inner: scripted(false), marker: "FAILME", reason }
}

fn set_aside(rig: &Rig) -> bool {
    rig.trace.rows.borrow().iter().any(|(_, record)| record.get("set_aside").is_some())
}

/// A provider outage, quota stop or connector failure is the body's: the line stays pending and is tried on every start.
#[test]
fn t_l2_two_starts_that_fail_on_an_outage_set_nothing_aside() {
    let rig = Rig::new(vec![line(1, &room(1), META, "FAILME hello")]);
    for _ in 0..4 {
        rig.run(failing(OUTAGE));
    }
    assert!(!set_aside(&rig), "an outage is no strike, however many starts it lasts");
    assert_eq!(rig.held_seqs(), [1], "the line is still pending");
    assert_eq!(rig.trace.rows.borrow().iter().filter(|(_, record)| record.get("failed").is_some()).count(), 4, "each start took its turn");
    rig.run(scripted(false));
    assert_eq!(sends_to(&rig, &room(1)), 1, "when the outage ends she answers it");
}

#[test]
fn t_l2_two_starts_that_fail_on_a_refused_answer_set_the_line_aside() {
    let rig = Rig::new(vec![line(1, &room(1), META, "FAILME hello")]);
    rig.run(failing(REFUSED));
    rig.run(failing("the answer is not the speech contract"));
    assert!(!set_aside(&rig) && rig.held_seqs() == [1]);
    rig.run(failing(REFUSED));
    assert!(set_aside(&rig) && rig.held_seqs().is_empty(), "two strikes, and the third start sets it aside");
}

#[test]
fn t_l2_an_outage_and_a_refusal_are_one_strike() {
    let rig = Rig::new(vec![line(1, &room(1), META, "FAILME hello")]);
    rig.run(failing(OUTAGE));
    rig.run(failing(REFUSED));
    rig.run(failing(OUTAGE));
    assert!(!set_aside(&rig) && rig.held_seqs() == [1], "one strike so far");
    rig.run(failing(REFUSED));
    rig.run(failing(OUTAGE));
    assert!(set_aside(&rig) && rig.held_seqs().is_empty(), "the second refusal is the second strike");
}

/// A turn is an outage by the typed kind the failure carries, not by what its reason reads like: a connector refusal of the
/// request itself (`PayloadBound`, `Malformed`, `ModelNotAllowed`) is the line's, and two of them set it aside.
#[test]
fn t_l2_a_connector_refusal_of_the_request_is_a_strike_whatever_its_reason_reads_like() {
    let rig = Rig::new(vec![line(1, &room(1), META, "FAILME hello")]);
    rig.run(failing("the connector refused the call: PayloadBound"));
    assert!(!set_aside(&rig) && rig.held_seqs() == [1], "one strike so far");
    rig.run(failing("the connector refused the call: Malformed"));
    assert!(!set_aside(&rig) && rig.held_seqs() == [1], "two strikes, set aside by the next start");
    rig.run(failing(OUTAGE));
    assert!(set_aside(&rig) && rig.held_seqs().is_empty(), "the third start sets it aside");
}

/// A tuning file that cannot be read is the body's fault, not a member's line: the start fails loudly on it, sets nothing
/// aside however many starts it lasts, and answers the line once the file is mended.
#[test]
fn t_l2_a_bad_tuning_file_fails_the_start_and_strikes_no_line() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    std::fs::write(rig.dir.path().join("persona-tuning.toml"), "this is = not [valid").unwrap();
    for _ in 0..4 {
        assert!(matches!(rig.run(scripted(false)), Outcome::Failed(why) if why.contains("could not be set up")));
    }
    assert!(!set_aside(&rig) && rig.held_seqs() == [1] && rig.mouth.sent.borrow().is_empty(), "nothing set aside, acked or sent");
    assert!(rig.trace.rows.borrow().iter().all(|(_, record)| record.get("strike").is_none()), "no strike was charged");
    std::fs::remove_file(rig.dir.path().join("persona-tuning.toml")).unwrap();
    rig.run(scripted(false));
    assert_eq!(sends_to(&rig, &room(1)), 1, "mended, she answers it");
}

/// The model refusing a turn whose input holds the poison line. Her being told of a line set aside quotes it, which is not
/// the line in her input.
struct RefusesThePoisonLine(Scripted);

impl Model for RefusesThePoisonLine {
    fn ask(&self, request_id: &str, model: &str, prompt: &str, schema: Option<&str>) -> std::result::Result<Answer, Failed> {
        if prompt.contains("FAILME") && !prompt.contains("so it was set aside") {
            return Err(Failed { reason: REFUSED.into(), outage: false, usage: None });
        }
        self.0.ask(request_id, model, prompt, schema)
    }
}

/// Soul's probe: a later line that shares the room with a poison line is not struck for it.
#[test]
fn t_l2_a_line_that_arrived_after_the_poison_line_is_not_set_aside_for_sharing_its_room() {
    let rig = Rig::new(vec![line(1, &room(1), META, "FAILME one")]);
    rig.run(RefusesThePoisonLine(scripted(false)));
    rig.mouth.held.borrow_mut().push(line(2, &room(1), META, "two"));
    rig.run(RefusesThePoisonLine(scripted(false)));
    rig.run(RefusesThePoisonLine(scripted(false)));
    let aside: Vec<Value> = rig.trace.rows.borrow().iter().filter_map(|(_, record)| record.get("set_aside").cloned()).collect();
    assert_eq!(aside.len(), 1, "one set-aside record: {aside:?}");
    assert_eq!(aside[0][0]["event"], "$e1", "the poison line, and only it");
    assert_eq!(sends_to(&rig, &room(1)), 1, "start 3 answered the second line, which no longer reads the first");
    assert!(rig.held_seqs().is_empty());
}

/// A room of poison lines is peeled one at a time, two failed turns each, oldest first; a good line behind them is answered.
#[test]
fn t_l2_a_room_of_poison_lines_is_peeled_one_at_a_time_oldest_first() {
    let rig = Rig::new(vec![line(1, &room(1), META, "FAILME one"), line(2, &room(1), META, "FAILME two"), line(3, &room(1), META, "FAILME three")]);
    for _ in 0..7 {
        rig.run(failing(REFUSED));
    }
    let aside: Vec<Value> = rig.trace.rows.borrow().iter().filter_map(|(_, record)| record.get("set_aside").map(|lines| lines[0]["event"].clone())).collect();
    assert_eq!(aside, [json!("$e1"), json!("$e2"), json!("$e3")]);
    assert_eq!(rig.trace.rows.borrow().iter().filter(|(_, record)| record.get("failed").is_some()).count(), 6, "two failed turns for each line, never more");
    assert!(rig.held_seqs().is_empty());
}

/// A failure nobody has named is a strike too: a room that fails for a reason of its own cannot hold the ack forever.
#[test]
fn t_l2_a_failure_nobody_named_cannot_hold_the_ack_forever() {
    let rig = Rig::new(vec![line(1, &room(1), META, "FAILME one"), line(2, &room(2), META, "fine")]);
    for _ in 0..3 {
        rig.run(failing("her room could not be read"));
    }
    assert!(set_aside(&rig));
    assert!(rig.held_seqs().is_empty(), "the ack passed the line: {:?}", rig.held_seqs());
}

/// Soul's probe: her trace stops being writable once the oldest room's failed turn has landed, so the room-1 answer goes out
/// with no record, while the failed turn holds the ack below it.
struct TraceDiesAfterTheFailedTurn {
    inner: Flaky,
    trace: Rc<MemTrace>,
}

impl Model for TraceDiesAfterTheFailedTurn {
    fn ask(&self, request_id: &str, model: &str, prompt: &str, schema: Option<&str>) -> std::result::Result<Answer, Failed> {
        if !prompt.contains("FAILME") {
            self.trace.fail.set(true);
        }
        self.inner.ask(request_id, model, prompt, schema)
    }
}

/// A reply whose record did not land is the answer to the line it answered: the next start, finding the line still pending
/// because the ack is held below it, sends it under the id it already went out under, never a second id.
#[test]
fn t_l2_a_reply_whose_record_did_not_land_goes_out_again_under_the_same_id() {
    let rig = Rig::new(vec![line(1, &room(2), META, "FAILME bravo"), line(2, &room(1), META, "alpha")]);
    rig.run(TraceDiesAfterTheFailedTurn { inner: failing(OUTAGE), trace: rig.trace.clone() });
    rig.trace.fail.set(false);
    rig.run(failing(OUTAGE));
    let ids: std::collections::BTreeSet<String> = rig.mouth.sent.borrow().iter().filter(|request| request.room_alias == room(1)).map(|request| base(&request.request_id)).collect();
    assert_eq!(ids.len(), 1, "one id for the one line: {ids:?}");
    assert_eq!(rig.held_seqs(), [1, 2], "the outage holds the ack, as it should");
}

/// Soul's probe: two beats, and no record lands for either; the second speech is not swallowed as the first.
#[test]
fn t_l2_two_beats_with_no_trace_record_do_not_share_a_send_id() {
    let rig = Rig::new(vec![]);
    rig.trace.fail.set(true);
    rig.run(scripted(false));
    rig.run(scripted(false));
    let ids: std::collections::BTreeSet<String> = rig.mouth.sent.borrow().iter().map(|request| base(&request.request_id)).collect();
    assert_eq!(rig.mouth.sent.borrow().len(), 2, "each beat spoke");
    assert_eq!(ids.len(), 2, "under two ids: {ids:?}");
}

/// A line set aside is done: while the mouth cannot take the ack, the next starts neither set it aside again nor tell her twice.
#[test]
fn t_l2_a_line_set_aside_is_done_even_while_its_ack_fails() {
    let rig = Rig::new(vec![line(1, &room(1), META, "FAILME one")]);
    rig.run(failing(REFUSED));
    rig.run(failing(REFUSED));
    rig.mouth.ack_fails.set(true);
    rig.run(failing(REFUSED));
    rig.run(failing(REFUSED));
    let asides = rig.trace.rows.borrow().iter().filter(|(_, record)| record.get("set_aside").is_some()).count();
    assert_eq!(asides, 1, "set aside once, however many acks fail");
    assert_eq!(rig.held_seqs(), [1]);
    assert_eq!(rig.trace.rows.borrow().iter().filter(|(_, record)| record.get("failed").is_some()).count(), 2, "and no third turn on it");
}

/// Her put is stamped at the put: later than the turn's start, which a write by Self or Life
/// during the turn would overtake.
#[test]
fn t_l2_her_put_is_stamped_at_the_put() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.run(scripted(true));
    let landed = chrono::DateTime::parse_from_rfc3339(rig.store.stored.borrow()["updatedAt"].as_str().unwrap()).unwrap();
    let at = chrono::DateTime::parse_from_rfc3339(rig.trace.rows.borrow()[0].1["at"].as_str().unwrap()).unwrap();
    assert!(landed > at, "the stamp is the clock at the put, later than the turn's start {at}: {landed}");
}

/// Her put is stamped after the one stored even when the clock reads earlier than it (a stored `updatedAt` ahead of this
/// host's clock), which the daemon requires.
#[test]
fn t_l2_her_put_is_stamped_after_a_stored_updated_at_that_is_ahead_of_the_clock() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    let ahead = (Utc.timestamp_millis_opt(i64::try_from(BASE_MS).unwrap() + 3_600_000).unwrap()).to_rfc3339();
    rig.store.stored.borrow_mut()["updatedAt"] = json!(ahead);
    assert_eq!(rig.run(scripted(true)), Outcome::Drained { turns: 1, acked_through: Some(1), put_refused: 0 });
    let landed = chrono::DateTime::parse_from_rfc3339(rig.store.stored.borrow()["updatedAt"].as_str().unwrap()).unwrap();
    assert!(landed.timestamp_millis() > i64::try_from(BASE_MS).unwrap() + 3_600_000, "later than the stored stamp: {landed}");
}

/// The open floor is hers only on the lines the heartbeat woke her for, which it recorded before it started her unit: a beat's
/// start does not answer a hello the poll gave to another Mind, and one the poll gave her it does.
#[test]
fn t_l2_the_open_floor_is_hers_only_on_the_lines_the_heartbeat_woke_her_for() {
    let hello = || vec![line(1, MINDS, "@newcomer:gamecult.org", "hello everyone!")];
    let rig = Rig::new(hello());
    assert_eq!(rig.run_woken(scripted(false), &[]), Outcome::Drained { turns: 1, acked_through: Some(1), put_refused: 0 });
    assert!(rig.mouth.sent.borrow().iter().all(|request| request.request_id.starts_with('b')), "no line woke her: the beat's turn, answering none");
    let rig = Rig::new(hello());
    assert_eq!(rig.run_woken(scripted(false), &["$e1"]), Outcome::Drained { turns: 1, acked_through: Some(1), put_refused: 0 });
    assert_eq!(rig.mouth.sent.borrow().iter().map(|request| base(&request.request_id)).collect::<Vec<_>>(), ["l$e1:s0"], "the heartbeat woke her for the hello: she answers it");
}

/// Her stewardships, as the drain reads them: read, or the mind did not answer.
struct Stewards(bool);

impl crate::projection::DomainSource for Stewards {
    fn read(&self, _: chrono::DateTime<Utc>, _: chrono::DateTime<Utc>) -> Result<crate::projection::DomainFacts> {
        Ok(crate::projection::DomainFacts::default())
    }
    fn stewarded(&self) -> Result<Vec<String>> {
        if self.0 { bail!("the mind did not answer") } else { Ok(vec!["GameCult/Huginn".into()]) }
    }
}

/// A start whose heartbeat view is `view` and whose stewardships are `down` (unread) or read.
fn run_with(rig: &Rig, view: Box<dyn HeartbeatView>, down: bool) -> Outcome {
    let ticks = rig.ticks.clone();
    let start = || {
        Ok(Start {
            config: Config { rooms: vec![MINDS.into()], operators: vec![META.into()], minds: vec!["@eureka:gamecult.org".into(), LIBBY.into()], own_sender: "@eureka:gamecult.org".into(), model: "test-model".into() },
            persona: Box::new(rig.store.clone()),
            chat: rig.mouth.clone(),
            trace: Box::new(rig.trace.clone()),
            addressing: Some(view),
            model: Box::new(scripted(false)),
            domain: Some(Box::new(Stewards(down)) as Box<dyn crate::projection::DomainSource>),
            reads: None,
            tuning: rig.dir.path().join("persona-tuning.toml"),
            clock: Box::new(move || {
                ticks.set(ticks.get() + 1);
                Utc.timestamp_millis_opt(i64::try_from(BASE_MS).unwrap()).unwrap() + Duration::seconds(ticks.get())
            }),
        })
    };
    carry(&FileSource::new(rig.dir.path().join("control.cc")), &FileSource::new(rig.dir.path().join("swarm.cc")), &Slug("eureka".into()), start)
}

fn sent_ids(rig: &Rig) -> Vec<String> {
    rig.mouth.sent.borrow().iter().map(|request| base(&request.request_id)).collect()
}

/// Soul R21 p2: a member's untagged line in her own room, the floor closed by a Mind's line just before it; the heartbeat woke her
/// for it. With her stewardships read she answers it under its id; with them unread the start fails, and the line is neither taken
/// as a beat nor acked past as no one's.
#[test]
fn t_l2_an_unread_stewardship_fails_the_start_and_does_not_turn_her_own_room_line_into_a_beat() {
    const OWN: &str = "#huginn:gamecult.org";
    let lines = || vec![line(1, OWN, LIBBY, "the build went red on main"), line(2, OWN, "@deru:gamecult.org", "is anyone looking at the red build?")];
    let up = Rig::new(lines());
    run_with(&up, Box::new(Woken(vec!["$e2".into()])), false);
    assert_eq!(sent_ids(&up), ["l$e2:s0"], "read: she answers the line the heartbeat woke her for");
    let down = Rig::new(lines());
    assert!(matches!(run_with(&down, Box::new(Woken(vec!["$e2".into()])), true), Outcome::Failed(why) if why.contains("stewardships were not read")));
    assert!(sent_ids(&down).is_empty() && down.held_seqs() == [1, 2] && down.mouth.acks.borrow().is_empty(), "unread: nothing sent, nothing acked as no one's");
}

/// A line the heartbeat woke her for is the line this start answers, whatever the start derives for itself: here her stewardships
/// are none and the line is a member's in a room that is not hers, which no derived rule wakes her for.
#[test]
fn t_l2_a_line_the_heartbeat_woke_her_for_is_answered_by_the_start_it_woke() {
    let lines = || vec![line(1, MINDS, "@deru:gamecult.org", "does anyone know how the ledger ages?")];
    let derived = Rig::new(lines());
    run_with(&derived, Box::new(Woken(vec![])), false);
    assert!(sent_ids(&derived).iter().all(|id| id.starts_with('b')), "derived alone, it is not hers: {:?}", sent_ids(&derived));
    let woken = Rig::new(lines());
    run_with(&woken, Box::new(Woken(vec!["$e1".into()])), false);
    assert_eq!(sent_ids(&woken), ["l$e1:s0"], "claimed, she answers it under its id");
}

/// A heartbeat state that cannot be read fails the start: her claimed lines are not guessed to be none.
#[test]
fn t_l2_an_unread_heartbeat_state_fails_the_start() {
    struct Unread;
    impl HeartbeatView for Unread {
        fn addressing(&self) -> Result<Option<crate::heartbeat::Addressing>> {
            Ok(None)
        }
        fn woken_for(&self, _: &str) -> Result<Vec<String>> {
            bail!("the state file is unreadable")
        }
    }
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    assert!(matches!(run_with(&rig, Box::new(Unread), false), Outcome::Failed(why) if why.contains("heartbeat state was not read")));
    assert!(sent_ids(&rig).is_empty() && rig.held_seqs() == [1] && rig.mouth.acks.borrow().is_empty(), "nothing sent or acked");
}

/// A send's id as the turn names it: the transaction id the mouth sent, without the digest of the words.
fn base(id: &str) -> String {
    id.rsplit_once('.').map_or(id, |(base, _)| base).to_owned()
}

/// A start that posted her line and then lost its record and its ack (the process died, the mouth went down) leaves the line
/// pending; the next start is the same turn again. The homeserver forgets a transaction id after 30 to 60 minutes, so the id
/// alone cannot keep that start from posting twice: her line in the room's tail is the receipt, and it is that send.
#[test]
fn t_l2_a_turn_whose_record_was_lost_posts_nothing_twice_even_when_the_homeserver_forgot() {
    let rig = Rig::new(vec![line(1, &room(1), META, "hello")]);
    rig.mouth.ack_fails.set(true);
    rig.trace.fail.set(true);
    rig.run(scripted(false));
    assert_eq!(rig.mouth.sent.borrow().len(), 1);
    rig.mouth.ack_fails.set(false);
    rig.trace.fail.set(false);
    rig.run(scripted(false));
    assert_eq!(rig.mouth.sent.borrow().len(), 1, "her line is already in the room: counted as sent, not posted again");
    assert!(rig.held_seqs().is_empty(), "and the line is decided and acked");
    let record = rig.trace.rows.borrow().last().cloned().unwrap().1;
    assert_eq!(record["posted"][0]["event"], "$sent-1", "the record keeps the event that is in the room");
}

/// Other words are another transaction: a turn rendered again, whose first post went out under the same line, never gets the old
/// event back for its new words.
#[test]
fn t_l2_a_line_rendered_again_goes_out_under_another_transaction_id() {
    let one = crate::projection::wire_id("l$e1:s0", "Hello there, friend.");
    assert_eq!(one, crate::projection::wire_id("l$e1:s0", "Hello there, friend."), "the same words are the same send");
    assert_ne!(one, crate::projection::wire_id("l$e1:s0", "Hello again, friend."), "other words are another");
    assert_ne!(one, crate::projection::wire_id("l$e1:s1", "Hello there, friend."), "and another place is another");
}
